//! roll secrets (docs/secrets.md): the secrets and environment variables of workspace projects.
//!
//! A project has environments, an environment has folders, a folder has secrets; every write is
//! a change that makes versions, so an environment rolls back to any point. Values are encrypted
//! with the project's data key, sealed by the deployment key ([`crypto`]). Values can reference
//! other values ([`refs`]) and come from roll resources ([`links`]).
//!
//! The data is one `code_sql` database: SQLite at `<home>/secrets.db` on one node, or the system
//! database's `secrets` schema shared by every node. Every read-then-write is one [`Db::write`]
//! closure that only touches the database; providers (issuing and revoking credentials) are
//! called outside it. [`api::router`] serves it under `/v1/secrets`.

pub mod folder_policy;
pub mod access;
pub mod acme;
pub mod est;
pub mod est_proxy;
pub mod adopt;
mod alerts;
pub mod decoys;
pub mod elevations;
pub use elevations::{ElevationChange, Ended};
pub mod dismissals;
pub mod deleted;
pub mod api;
pub mod health;
pub mod outside;
pub mod directories;
pub mod snowflake;
pub mod atlas;
pub mod gateways;
mod turns;
pub mod github_app;
pub mod aws;
pub mod aws_identity;
pub mod iam;
pub mod rotators;
pub mod saas;
mod cognito;
mod strength;
mod audit;
pub mod audit_key;
pub use roll_secrets_chain as chain;
pub mod backup;
mod backup_rows;
pub mod crypto;
pub mod data_keys;
pub mod dotenv;
mod envs;
pub mod deleted_envs;
pub mod events;
pub mod exports;
pub mod find;
pub mod guardrails;
mod found;
pub mod identities;
pub mod insights;
pub mod leaks;
pub mod leak_alerts;
pub mod moves;
pub mod links;
pub mod names;
pub mod transit;
mod transit_asym;
pub mod ocsp;
pub mod pki;
pub mod public_certs;
pub mod intercept;
pub mod placeholders;
pub mod proxy;
pub mod ssh;
pub mod clouds;
pub mod issuer;
pub mod kubernetes;
mod oidc;
mod read;
mod rekey;
mod metrics;
pub mod backup_schedule;
pub mod reach;
pub mod region;
mod spool_drain;
pub mod cutoff;
pub mod refs;
mod notices;
mod never;
pub mod notifications;
mod purge;
mod requests;
pub mod reveal_requests;
pub mod lasting;
mod gated_links;
mod required;
mod stand;
mod shares;
pub mod value_requests;
pub mod sinks;
pub mod suggestions;
mod sweep;
pub mod totp;
pub mod window;
pub mod syncs;
mod caller;
mod members;
pub mod consumers;
pub mod kms;
mod write;
pub mod unseal;
pub mod validity;

pub use access::{Action, Approval, Caller, ChainState, Chained, Minted, People, Person, Scope, Step, ThroughMcp, Workloads, PREVIEWS};
pub use api::router;
pub use crypto::{Keyring, Value};
pub use audit::{AuditEntry, AuditFilter, VerifyQuery};
pub use chain::Verification;
pub use consumers::{Maker, Reference, Refusal, Resolved, ResourceRef};
pub use events::{EventPage, EventsQuery, FeedEvent};
pub use envs::{Branch, EnvChange, Ensure, Ensured, Environment, Folder, FolderDeleted, FolderKept, Import, Kept, Kind as EnvironmentKind, NewEnvironment, Policy};
pub use leaks::Leak;
pub use found::{FoundStored, FoundTarget};
pub use links::{Link, LinkProvider, Links, Mode, Planted, ReadMemo, ResourceAsks};
pub use metrics::Metrics;
pub use read::{Delta, Followed, Grid, Held, Linked, Problem, Secret, Source, Values, Version};
pub use requests::{Request, RequestPage, RequestValue, Review, Verdict};
pub use exports::Export;
pub use decoys::{Decoy, NewDecoy};
pub use identities::{Identity, IdentityKind, Login, MachineSecret, NewBootstrap, NewIdentity, Proof};
pub use issuer::Subject;
pub use required::Required;
pub use shares::{NewShare, Peek, Share};
pub use value_requests::{Answer, NewValueRequest, ValuePeek, ValueRequest};
pub use sweep::{Lease, Pending, Retired, Sweep, Swept};
pub use sinks::{Deliver, NewSink, Sink};
pub use notifications::{Channel, NewNotification, Notification, Notifier};
pub use syncs::{NewSync, Push, SecretSync, SyncEdit, SyncField, SyncKind, SyncTarget, Syncs};
pub use write::{Applied, Batch, Change, ItemDiff, Op, Promote, Rollback, SecretType, SlotNow, Written};

use code_sql::{Db, OptionalExtension, Target};
use std::sync::Arc;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects (
    project_id TEXT PRIMARY KEY,
    dek TEXT NOT NULL,
    seq INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS environments (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    slug TEXT NOT NULL,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    kind TEXT NOT NULL,
    base_id TEXT,
    labels TEXT NOT NULL,
    expires_at INTEGER,
    protected INTEGER NOT NULL,
    approvals INTEGER NOT NULL,
    approvers TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (project_id, slug)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS environments_expiry ON environments (expires_at);
CREATE TABLE IF NOT EXISTS folders (
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (env_id, path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS imports (
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    position INTEGER NOT NULL,
    from_env_id TEXT NOT NULL,
    from_path TEXT NOT NULL,
    PRIMARY KEY (env_id, path, position)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS imports_from ON imports (from_env_id);
CREATE TABLE IF NOT EXISTS secrets (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    key TEXT NOT NULL,
    owner TEXT NOT NULL,
    version INTEGER NOT NULL,
    value BLOB,
    fp TEXT NOT NULL,
    comment TEXT NOT NULL,
    tags TEXT NOT NULL,
    link TEXT,
    link_state TEXT,
    updated_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    UNIQUE (env_id, path, key, owner)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS secrets_project ON secrets (project_id);
-- The keys linked to something, by project (public certificates' keys and their checks).
CREATE INDEX IF NOT EXISTS secrets_linked ON secrets (project_id) WHERE link IS NOT NULL;
-- The projects with a key linked to a product's resource, by link kind and ref: a product's
-- change to it (a password reset, a restore) marks their syncs due (syncs::due_for_source) by key,
-- not by scanning every project's secrets. Written in each link's write; gone only at the
-- project's purge, so a row it no longer needs only marks its syncs due once more.
CREATE TABLE IF NOT EXISTS link_refs (
    link_kind TEXT NOT NULL,
    link_ref TEXT NOT NULL,
    project_id TEXT NOT NULL,
    PRIMARY KEY (link_kind, link_ref, project_id)
) WITHOUT ROWID;
-- The same value elsewhere in a project (insights' exposed_in), and a key in every project (find).
CREATE INDEX IF NOT EXISTS secrets_fp ON secrets (project_id, fp);
CREATE INDEX IF NOT EXISTS secrets_key ON secrets (key, project_id);
-- A key or a prefix in the projects a caller may read (find): a range per project, never every
-- tenant's rows.
CREATE INDEX IF NOT EXISTS secrets_project_key ON secrets (project_id, key);
CREATE TABLE IF NOT EXISTS versions (
    secret_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    key TEXT NOT NULL,
    owner TEXT NOT NULL,
    op TEXT NOT NULL,
    what TEXT NOT NULL,
    value BLOB,
    fp TEXT,
    comment TEXT NOT NULL,
    tags TEXT NOT NULL,
    link TEXT,
    at INTEGER NOT NULL,
    by TEXT NOT NULL,
    PRIMARY KEY (secret_id, version)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS versions_env ON versions (env_id, seq);
CREATE INDEX IF NOT EXISTS versions_key ON versions (env_id, path, key, owner);
CREATE INDEX IF NOT EXISTS versions_change ON versions (project_id, seq);
CREATE TABLE IF NOT EXISTS changes (
    project_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    keys INTEGER NOT NULL,
    PRIMARY KEY (project_id, seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS changes_env ON changes (env_id, seq);
CREATE TABLE IF NOT EXISTS requests (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    message TEXT NOT NULL,
    by TEXT NOT NULL,
    at INTEGER NOT NULL,
    base_seq INTEGER NOT NULL,
    state TEXT NOT NULL,
    ops BLOB NOT NULL,
    items TEXT NOT NULL,
    reviews TEXT NOT NULL,
    applied_seq INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS requests_env ON requests (env_id, at);
-- How many times roll rotated a resource's own credential (a live link's): every digest of a
-- folder that links it live moves with it, so watches, syncs and deploys pick the new one up.
CREATE TABLE IF NOT EXISTS source_generations (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY (kind, ref)
) WITHOUT ROWID;
-- A live link's rotation of its resource's own credential running now, one per resource: claimed
-- before the product is asked, so asking again meanwhile answers it instead of rotating twice.
CREATE TABLE IF NOT EXISTS live_rotations (
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    by TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    PRIMARY KEY (kind, ref)
) WITHOUT ROWID;
-- A live link's value's fingerprint as a digest last read it from its product, with the resource's
-- generation then: a live link stores no value, so this is what leak matching compares text with.
-- Written only when it changes, and taken only at the resource's current generation.
CREATE TABLE IF NOT EXISTS live_fingerprints (
    project_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    ref TEXT NOT NULL,
    field TEXT NOT NULL,
    options TEXT NOT NULL,
    generation INTEGER NOT NULL,
    fp TEXT NOT NULL,
    PRIMARY KEY (project_id, kind, ref, field, options)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS leases (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    key TEXT NOT NULL,
    kind TEXT NOT NULL,
    link TEXT NOT NULL,
    handle TEXT NOT NULL,
    consumer TEXT NOT NULL,
    issued_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS leases_due ON leases (revoked_at, expires_at);
CREATE INDEX IF NOT EXISTS leases_project ON leases (project_id, issued_at);
CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    env TEXT,
    path TEXT,
    keys TEXT NOT NULL,
    summary TEXT NOT NULL,
    ip TEXT
);
CREATE INDEX IF NOT EXISTS audit_project ON audit (project_id, id);
CREATE INDEX IF NOT EXISTS audit_at ON audit (at);
-- A conditional read's once-a-day row (read.rs, `unchanged`) is looked up on every 304.
CREATE INDEX IF NOT EXISTS audit_revalidate ON audit (project_id, actor, env, path, at) WHERE action = 'secrets.revalidate';
CREATE TABLE IF NOT EXISTS required (
    project_id TEXT NOT NULL,
    path TEXT NOT NULL,
    key TEXT NOT NULL,
    comment TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, path, key)
) WITHOUT ROWID;
";

/// The environments a project starts with, in order. `production` starts protected with no
/// approvals ([`PRODUCTION`]).
pub const DEFAULT_ENVIRONMENTS: [(&str, &str); 3] = [("development", "Development"), ("staging", "Staging"), ("production", "Production")];

/// The slug of the environment a new project protects (with `approvals: 0`: whoever may write
/// still writes directly), and that a rule's `unprotected` never reaches (roll-auth's
/// `scope::PRODUCTION`, docs/members.md D3).
pub const PRODUCTION: &str = roll_auth::scope::PRODUCTION;

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// A refusal that waits on another person's approval, as another product answers it (roll
    /// search, roll code, roll's MCP gateway): its code and, a lasting one's, what to ask with.
    pub fn approval(&self) -> Option<roll_auth::approval::Approval> {
        let (code, why, fields) = match self {
            Error::RevealApprovalRequired(why) => ("reveal_approval_required", why, serde_json::Map::new()),
            Error::LastingApprovalRequired(why, ask) => ("lasting_approval_required", why, ask.fields()),
            _ => return None,
        };
        Some(roll_auth::approval::Approval { code, why: why.clone(), fields })
    }
}

/// Errors name keys, environments and paths, never values.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    /// 400 with a code: `placement_required`.
    #[error("{1}")]
    Invalid(&'static str, String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    /// 403 `maker_unreachable`: whoever set up placeholders or chose a reference can no longer
    /// reveal there, or sign in. A product falls back on it (a preview resolves without
    /// placeholders); any other 403 is `forbidden`.
    #[error("{0}")]
    MakerUnreachable(String),
    /// 403 `needs_session`: a person's own call (applying or rolling back without approval) that
    /// only their signed-in session or the operator's token makes, never a token, as the gate
    /// answers its `session_only` rows.
    #[error("{0}")]
    NeedsSession(String),
    /// 403 `policy_never`: a guardrail of roll's policy (docs/permissions.md, "Guardrails") is about
    /// something the call takes in, which only roll secrets could tell. The body and code are the
    /// gate's for the same guardrail.
    #[error("{0}")]
    PolicyNever(String, Box<serde_json::Value>),
    /// 403 `step_up_required`: a signed-in person's session that hasn't proved who it is lately
    /// (sudo mode, docs/accounts.md), on what an environment's step-up guards (docs/secrets.md,
    /// "Step-up"). Confirming it's them (`POST /v1/accounts/me/reauth`) and asking again does it.
    #[error("{0}")]
    StepUpRequired(String),
    /// 403 `reveal_approval_required`: a person (their session or a token of theirs) revealing a
    /// value in an environment whose protection asks another person to approve each reveal first
    /// (docs/secrets.md, "Approved reveals"). Opening a reveal request, and its approval, does it.
    #[error("{0}")]
    RevealApprovalRequired(String),
    /// 403 `lasting_approval_required`: a person registering something that reads an environment
    /// whose protection asks for approved reveals as them later (a sync, a bound reference, an
    /// identity's rule, a key's hosts, a share, a gateway): it needs a `lasting` reveal request
    /// for exactly that registration, approved (docs/secrets.md, "Approved reveals"). The answer
    /// carries the registration (`lasting`) and its project to open one with.
    #[error("{0}")]
    LastingApprovalRequired(String, Box<reveal_requests::LastingAsk>),
    /// 403 `author_lasting_approval_required`: applying a change request would add a link into an
    /// environment that asks for approved reveals, and its author holds no lasting approval for
    /// it. Only the author asks for one, so it carries nothing to ask with.
    #[error("{0}")]
    AuthorLastingApprovalRequired(String),
    #[error("{0}")]
    NotFound(String),
    /// 409 with a code: `conflict`, `approval_required`, `stale`, `last_environment`.
    #[error("{1}")]
    Conflict(&'static str, String),
    /// 503: no deployment key, or a KMS that didn't answer.
    #[error("{0}")]
    Unavailable(String),
    /// 503 `unavailable`: whether someone may still use a resource couldn't be looked up just now
    /// (roll-access or the workspace didn't answer). It's no "no": nothing was given and nothing
    /// ended for good on it, and asking again is all it takes.
    #[error("{0}: try again")]
    Unread(String),
    /// 423 `kms_denied`: a customer-managed key refused (revoked, disabled, deleted). Never an
    /// outage: `roll run --fallback` doesn't start from its file on it.
    #[error("{0}")]
    KeyDenied(String),
    /// 410 `gone`: a secret request already answered, expired or cancelled.
    #[error("{0}")]
    Gone(String),
    /// 423 `frozen`: an admin froze the folder during an incident (`…/reach/cut-off`); only its
    /// admins (people and tokens, never roll's own readers: `Caller::reads_frozen`) read it until
    /// one unfreezes it. Never an outage either.
    #[error("{0}")]
    Frozen(String),
    /// 429: too many attempts (`rate_limited`).
    #[error("{0}")]
    TooMany(String),
    /// A product behind a link failed (502).
    #[error("{0}")]
    Link(String),
    /// [`Error::Link`] from an endpoint that answered 429 or 503 with `Retry-After`: how long it
    /// asked for, in milliseconds, already bounded ([`sinks::retry_after`]).
    #[error("{0}")]
    Throttled(String, i64),
    #[error("secrets database: {0}")]
    Db(#[from] code_sql::Error),
    #[error("{0}")]
    Internal(String),
}

impl Error {
    /// The database couldn't be asked: nothing is known of what was looked for.
    pub(crate) fn unread(&self) -> bool {
        matches!(self, Error::Unavailable(_)) || matches!(self, Error::Db(e) if e.is_unavailable())
    }

    /// `what` isn't there, unless that can't be told just now.
    pub(crate) fn or_missing(self, what: impl FnOnce() -> String) -> Error {
        if self.unread() { self } else { Error::NotFound(what()) }
    }
}

impl From<crypto::CryptoError> for Error {
    fn from(e: crypto::CryptoError) -> Self {
        Error::Internal(e.to_string())
    }
}

/// Whether this is a FIPS build (docs/secrets.md, "A FIPS build"): the deployment key's, data keys'
/// and values' cryptography on aws-lc's FIPS module, and rolld started only once it was in FIPS mode.
pub const FIPS: bool = cfg!(feature = "fips");

/// Where the deployment key came from (`/v1/secrets/health`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum KeySource {
    Env,
    /// `ROLL_SECRET_KEY_KMS`: decrypted by AWS KMS at startup.
    Kms,
    /// `ROLL_SECRET_KEY_GCP_KMS`: decrypted by Google Cloud KMS at startup.
    #[serde(rename = "gcp-kms")]
    GcpKms,
    /// `ROLL_SECRET_KEY_AZURE_KV`: unwrapped by Azure Key Vault (or a Managed HSM) at startup.
    #[serde(rename = "azure-kv")]
    AzureKv,
    /// `ROLL_SECRET_KEY_VAULT_TRANSIT`: decrypted by Vault's (or OpenBao's) Transit at startup.
    #[serde(rename = "vault-transit")]
    VaultTransit,
    /// `ROLL_SECRET_KEY_PKCS11`: unwrapped by a PKCS#11 HSM at startup.
    Pkcs11,
    File,
    /// `ROLL_SECRET_KEY_SEALED`: combined from shares posted to a sealed node (unseal.rs).
    Shares,
    Missing,
}

pub struct Options {
    /// The deployment key, or why there is none (every route then answers 503).
    pub keyring: std::result::Result<Keyring, String>,
    pub key_source: KeySource,
    pub links: Links,
    /// The kinds of outside platforms syncs push to (docs/secrets.md, "Syncs").
    pub syncs: Syncs,
    /// Posts audit rows to sinks (docs/secrets.md, "Audit log"), and calls rotators, OIDC issuers
    /// Snowflake accounts' SQL API and MongoDB Atlas's Admin API through rolld's guarded client; `None`: none of them.
    pub deliver: Option<std::sync::Arc<dyn sinks::Deliver>>,
    /// roll-access's grants, looked up when a sync made by one pushes (never cached).
    pub grants: Option<std::sync::Arc<dyn roll_auth::Grants>>,
    /// People's accounts, looked up when what a person made acts (never cached). `None`: nothing a
    /// person made acts later.
    pub people: Option<std::sync::Arc<dyn access::People>>,
    /// The customers' KMS, for projects whose data key they wrap with their own key; `None`: no
    /// project can.
    pub kms: Option<std::sync::Arc<dyn kms::ProjectKms>>,
    /// STS, for dynamic AWS credentials from roles projects register (aws.rs); `None`: none.
    pub sts: Option<std::sync::Arc<dyn aws::Sts>>,
    /// Mints workload identities' short-lived tokens (roll-access); `None`: identities can't log in.
    pub workloads: Option<std::sync::Arc<dyn access::Workloads>>,
    /// rolld has no operator token (loopback development): a request without a token is the
    /// operator's.
    pub open: bool,
    /// Record the first X-Forwarded-For address in the audit log, not the peer's (behind a proxy
    /// that sets it: `ROLL_CODE_TRUST_FORWARDED_FOR`).
    pub trust_forwarded_for: bool,
    /// The dashboard's address (`ROLL_WEB_URL`): a share's link is `<it>/share/<id>#<key>`.
    pub web_url: Option<String>,
    /// roll's OIDC issuer and the clouds' token endpoints, for dynamic GCP and Azure credentials
    /// (clouds.rs); `None` without a public URL for the issuer.
    pub clouds: Option<clouds::Clouds>,
    /// Sets passwords on Postgres servers outside roll (outside.rs); `None`: not on this server.
    pub outside: Option<std::sync::Arc<dyn outside::OutsideDb>>,
    /// Sets passwords and makes users on LDAP and Active Directory servers outside roll
    /// (directories.rs); `None`: not on this server.
    pub directory: Option<std::sync::Arc<dyn directories::Directory>>,
    /// Gateways' links (rolld), re-checked at once when a gateway is deleted or a credential that
    /// may open one is revoked here; `None`: no links on this server.
    pub gateways: Option<std::sync::Arc<dyn gateways::Links>>,
    /// Calls GitHub for the installation tokens of Apps projects register (github_app.rs); `None`:
    /// not on this server.
    pub github: Option<std::sync::Arc<dyn github_app::GitHubApps>>,
}

/// The store's database (a sealed start reads it before roll secrets opens: unseal.rs).
pub fn open_db(target: &Target, pg: code_sql::PgOptions) -> Result<Db> {
    Ok(match target {
        Target::Sqlite(path) => Db::open_sqlite(path, code_sql::SqliteOptions { readers: 4, cache_kib: 4 << 10 })?,
        Target::Postgres { url, schema } => Db::connect(url, schema, pg)?,
    })
}

/// The secrets store.
pub struct Secrets {
    db: Db,
    keys: std::result::Result<Keyring, String>,
    /// The same keys, shared with each person's [`reveal_requests::RevealGate`], which audits the
    /// use of an approved reveal request in the write that marks it used.
    gate_keys: Option<Arc<Keyring>>,
    /// Why the deployment key given opens none of the store's data keys (unseal.rs,
    /// `KeyCheck::Wrong`): every route answers 503 with it, and nothing is sealed or minted.
    key_refused: Option<String>,
    /// `ROLL_SECRETS_AUDIT_REQUIRED`: a read of values answers only once its audit row is
    /// committed (audit.rs, `Secrets::audit_read`).
    audit_required: std::sync::atomic::AtomicBool,
    key_source: KeySource,
    workspace: Arc<roll_workspace::Workspace>,
    links: Links,
    syncs: Syncs,
    deliver: Option<Arc<dyn sinks::Deliver>>,
    grants: Option<Arc<dyn roll_auth::Grants>>,
    people: Option<Arc<dyn access::People>>,
    /// The database, roll-access, the people directory and the workspace again: whether someone
    /// still stands, which each person's reveal gate asks too.
    stand: stand::Stand,
    unwrap: kms::Unwrapper,
    sts: Option<Arc<dyn aws::Sts>>,
    workloads: Option<Arc<dyn access::Workloads>>,
    gateway_links: Option<Arc<dyn gateways::Links>>,
    open: bool,
    trust_forwarded_for: bool,
    /// Something ends rolld's connections before they reach it (roll's edge, `ROLL_EDGE`; a CDN or
    /// load balancer rolld trusts X-Forwarded-For from): a connection's source address proves no
    /// EST proxy ([`Secrets::set_behind_proxy`]).
    behind_proxy: std::sync::atomic::AtomicBool,
    web_url: Option<String>,
    clouds: Option<clouds::Clouds>,
    outside: Option<Arc<dyn outside::OutsideDb>>,
    directory: Option<Arc<dyn directories::Directory>>,
    github: Option<Arc<dyn github_app::GitHubApps>>,
    /// OIDC issuers' public keys (identities.rs).
    oidc: oidc::Keys,
    /// Logins per identity and per client address in the last minute.
    logins: oidc::Window,
    /// Answers to secret requests per request and per client address in the last minute.
    answers: oidc::Window,
    /// How many reads of values a principal may make a minute (read.rs, `read_quota`; 0: no limit).
    reads_per_minute: std::sync::atomic::AtomicU32,
    /// roll code's search, once rolld has it (health's `code` check).
    code_refs: std::sync::OnceLock<Arc<dyn health::CodeRefs>>,
    /// Which services and sandboxes hold a project's secrets, for reach (rolld, once roll apps and
    /// roll code are open).
    reach_holders: std::sync::OnceLock<Arc<dyn reach::Holders>>,
    /// Where clients reach rolld's API, once rolld says (certificates' CRL distribution point).
    public_api: Arc<std::sync::OnceLock<String>>,
    /// What AWS identities' logins must name in `X-Roll-Server-ID` (`ROLL_SECRETS_AWS_SERVER_ID`,
    /// or the configured public URL); unset, one derived from the deployment key.
    aws_server_id: std::sync::OnceLock<String>,
    /// Signed CRLs by CA, with when they were made (pki.rs): the public route signs one a minute.
    crls: pki::Crls,
    /// What rolld's metrics count (metrics.rs).
    counters: metrics::Counters,
    /// Live links' fingerprints as last read (read.rs): what digests count.
    live_fps: read::LiveFps,
    /// Which issuer key rows are roll's, as last checked (issuer.rs).
    issuer_keys: issuer::Checked,
    /// Days between the issuer key's scheduled rotations (issuer.rs).
    issuer_rotate_days: std::sync::atomic::AtomicU32,
    /// Which audit digest key rows are roll's, as last checked (audit_key.rs).
    audit_keys: audit_key::Checked,
    /// Days between the digest key's scheduled rotations (audit_key.rs).
    audit_rotate_days: std::sync::atomic::AtomicU32,
    /// Folders' digests as last computed, each with the database state it came from (read.rs).
    digests: read::Digests,
    /// Projects' Health as last worked out on this node, for Home (health.rs).
    health_cache: health::HealthCache,
    /// ACME's challenge checks and nonce key (acme.rs).
    acme: acme::State,
    /// The operator's validity settings (validity.rs): live AWS checks, canaries.
    validity: std::sync::RwLock<validity::Settings>,
    /// Placeholders' swaps counted between audit rows (placeholders.rs).
    uses: placeholders::Uses,
    /// Reads waiting for their audit rows (audit.rs).
    recorder: audit::Recorder,
    /// A read region's spool: its reads' audit rows go there, for the home to merge (audit.rs).
    spool: std::sync::OnceLock<Arc<roll_region::spool::Writer>>,
    /// The home: each read region's merges of its spool, and whether it's drained (spool_drain.rs).
    spool_home: spool_drain::SpoolHome,
    /// A read region: reads of values counted this minute by principal, on this node (read.rs,
    /// `read_quota`): its replica takes no count.
    region_reads: std::sync::Mutex<(i64, std::collections::HashMap<String, u32>)>,
    /// Another source of interception CAs' hosts than placeholders' bindings (intercept.rs).
    bound_hosts: std::sync::OnceLock<Arc<dyn intercept::BoundHosts>>,
    /// Days a deleted project's secrets are kept to be recovered (deleted.rs).
    delete_window_days: std::sync::atomic::AtomicU32,
    /// How long after a data key rotation its older keys may be destroyed at the earliest (data_keys.rs).
    rekey_grace_ms: std::sync::atomic::AtomicI64,
    /// How long a push holds its sync (syncs.rs, `HOLD_MS`; renewed while it runs).
    sync_hold_ms: std::sync::atomic::AtomicI64,
    /// Lasting access's uses not yet written (lasting.rs, [`lasting::Uses`]).
    lasting_uses: Arc<lasting::Uses>,
    /// Machines one machine identity has at once (identities.rs).
    machines_max: std::sync::atomic::AtomicI64,
    /// A token's scanner budget in candidates (leaks.rs).
    scan_candidates: std::sync::Mutex<leaks::Candidates>,
    /// Hours the purge waits for an audit sink behind on a closed project (deleted.rs).
    purge_sink_grace_hours: std::sync::atomic::AtomicU32,
    /// When this node last looked for what a resource's move left open (moves.rs).
    moved_at: std::sync::atomic::AtomicI64,
    /// rolld's ACME client for publicly trusted certificates (public_certs.rs), once it says.
    public_ca: std::sync::OnceLock<Arc<dyn public_certs::PublicCa>>,
    /// Where people's notifications go, once rolld says (notifications.rs).
    notifier: std::sync::OnceLock<Arc<dyn notifications::Notifier>>,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets").field("links", &self.links).finish_non_exhaustive()
    }
}

impl Secrets {
    pub fn open(target: &Target, pg: code_sql::PgOptions, workspace: Arc<roll_workspace::Workspace>, opts: Options) -> Result<Secrets> {
        Secrets::new(open_db(target, pg)?, workspace, opts)
    }

    pub fn new(db: Db, workspace: Arc<roll_workspace::Workspace>, opts: Options) -> Result<Secrets> {
        db.ensure_schema(SCHEMA)?;
        db.ensure_schema(region::SCHEMA)?;
        db.ensure_schema(audit::SPOOL_SCHEMA)?;
        db.ensure_schema(spool_drain::SCHEMA)?;
        db.ensure_schema(shares::SCHEMA)?;
        db.ensure_schema(value_requests::SCHEMA)?;
        // Secret requests' answer tokens (value_requests.rs), by digest; requests made before
        // them have none and can't be answered.
        db.add_column("value_requests", "token_hash", "TEXT")?;
        db.ensure_schema("CREATE UNIQUE INDEX IF NOT EXISTS value_requests_token ON value_requests (token_hash);")?;
        db.ensure_schema(read::READS_SCHEMA)?;
        db.ensure_schema(syncs::SCHEMA)?;
        db.ensure_schema(sinks::SCHEMA)?;
        db.ensure_schema(folder_policy::SCHEMA)?;
        db.ensure_schema(elevations::SCHEMA)?;
        // The references in a value (`staging.DB_URL`), so listings decrypt nothing; NULL for rows
        // written before it, which are decrypted to find them.
        db.add_column("secrets", "refs", "TEXT")?;
        db.add_column("environments", "max_age_days", "INTEGER")?;
        // Purge and retention (purge.rs): a purged version's time, a project's retention.
        db.add_column("versions", "purged_at", "INTEGER")?;
        db.add_column("projects", "history_days", "INTEGER")?;
        // Approval notifications (notices.rs): the sealed URL, its host to show, and the outbox.
        db.add_column("environments", "notify_url", "BLOB")?;
        db.add_column("environments", "notify_host", "TEXT")?;
        // Who set the notify URL: it's announced to only while they may manage the project.
        db.add_column("environments", "notify_by", "TEXT")?;
        db.add_column("syncs", "checked_at", "INTEGER")?;
        // What a certificate sync's target calls what it pushed (syncs.rs).
        db.add_column("syncs", "remote_id", "TEXT")?;
        // A push's claim (syncs.rs, `Claim`): its generation fences what it records; a push that
        // lost its claim after sending counts in `lost`, and the next push sends everything again
        // until one records having seen it (`lost_seen`).
        db.add_column("syncs", "generation", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("syncs", "lost", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("syncs", "lost_seen", "INTEGER NOT NULL DEFAULT 0")?;
        // A sync's names at the target (`{{prefix}}{{key}}` when NULL), and whether a key removed
        // in roll stays at the target (syncs.rs).
        db.add_column("syncs", "template", "TEXT")?;
        db.add_column("syncs", "keep_removed", "INTEGER NOT NULL DEFAULT 0")?;
        // The names a sync made at its target (JSON; NULL: a sync from before, whose stamps count).
        db.add_column("syncs", "made", "TEXT")?;
        // Every kind keeps the record now, not only GitHub: another kind's sync made since has an
        // empty one it never filled, so its stamps count, as an older sync's do.
        db.migrate("secrets-syncs-made-every-kind", |c| {
            c.execute("UPDATE syncs SET made = NULL WHERE kind <> 'github' AND made = '[]' AND state <> '{}'", ())?;
            Ok(())
        })?;
        // A kind's notes about its target (JSON; syncs.rs, `Owned::note`), and what deleted syncs
        // made, for a sync made again to the same place to adopt (`sync_tombstones`).
        db.add_column("syncs", "notes", "TEXT")?;
        db.ensure_schema(syncs::TOMBSTONES)?;
        // Change requests (requests.rs): how long an approval counts (NULL: 7 days), who may apply
        // without approval (JSON; NULL: the environment's standing admins), the round a request's
        // approvers were last mailed for, and the mails themselves.
        db.add_column("environments", "approval_ttl_days", "INTEGER")?;
        db.add_column("environments", "bypass", "TEXT")?;
        // Step-up (docs/secrets.md, "Step-up"): a protected environment that asks a person's session
        // for a recent proof (NULL or 0: it doesn't).
        db.add_column("environments", "step_up", "INTEGER")?;
        db.add_column("folder_policies", "approval_ttl_days", "INTEGER")?;
        db.add_column("requests", "round", "INTEGER NOT NULL DEFAULT 0")?;
        // Who set a protected folder's imports (`Secrets::set_imports`; NULL: nobody had to
        // decide them), re-checked on every read (`Secrets::dead`).
        db.add_column("imports", "created_by", "TEXT")?;
        db.ensure_schema(crate::requests::MAILS)?;
        // Approved reveals (docs/secrets.md, "Approved reveals"): a protected environment whose
        // reveals by people wait on another person's approval (NULL or 0: they don't), and the
        // requests to reveal.
        db.add_column("environments", "reveal_approval", "INTEGER")?;
        db.ensure_schema(reveal_requests::SCHEMA)?;
        // A lasting-access request (`kind = 'lasting'`; NULL: a look), the registration it's for
        // and that definition's digest, which the registration must match when it's made.
        db.add_column("reveal_requests", "kind", "TEXT")?;
        db.add_column("reveal_requests", "lasting", "TEXT")?;
        db.add_column("reveal_requests", "digest", "TEXT")?;
        // The change request a lasting approval is held for (reveal_requests.rs, `HELD`): its
        // author's, used when it's applied, past the hour.
        db.add_column("reveal_requests", "held_by", "TEXT")?;
        // The lasting approval each registration was made under (lasting.rs).
        db.ensure_schema(lasting::SCHEMA)?;
        // Where an environment asks for approved reveals, a lasting approval may end, and each
        // row's end is mailed once and audited once when it passes (lasting.rs, "Ends").
        db.add_column("lasting_approvals", "ends_at", "INTEGER")?;
        db.add_column("lasting_approvals", "warned_end", "INTEGER")?;
        db.add_column("lasting_approvals", "lapsed_end", "INTEGER")?;
        db.add_column("environments", "lasting_days", "INTEGER")?;
        db.add_column("environments", "unused_after_days", "INTEGER")?;
        // When roll began keeping lasting access's last use: no row reads as unused before
        // `unused_after_days` have passed since (lasting.rs, `USES_SINCE`).
        if !db.is_read_only() {
            db.migrate(lasting::USES_SINCE, |_| Ok(()))?;
        }
        // Value references and imports into an environment that asks for approved reveals
        // (gated_links.rs); those already there are recorded below, once every column is.
        db.ensure_schema(gated_links::SCHEMA)?;
        // Syncs a change marked due (checked_at NULL), found every couple of seconds (syncs.rs).
        db.ensure_schema("CREATE INDEX IF NOT EXISTS syncs_due ON syncs (retry_at) WHERE checked_at IS NULL;")?;
        db.add_column("leases", "path", "TEXT")?;
        // The key versions that held a retired credential (JSON; write.rs, `retire`).
        db.add_column("leases", "held", "TEXT")?;
        db.add_column("audit", "approval", "TEXT")?;
        // The audit log's hash chain and signed digests (roll-secrets-chain): rows before it have none.
        db.add_column("audit", "seq", "INTEGER")?;
        db.add_column("audit", "hash", "TEXT")?;
        db.add_column("audit", "digest", "TEXT")?;
        db.ensure_schema(audit::SCHEMA)?;
        // The head's MAC (audit.rs, `head_msg`): a head without one isn't roll's.
        db.add_column("audit_heads", "mac", "TEXT")?;
        // `GET …/audit?key=` reads `audit_key_rows`: the rows written before it, once.
        db.migrate("secrets-audit-key-rows", audit::backfill_key_rows)?;
        // The events feed (events.rs): a row's event, written with it.
        db.add_column("audit", "event", "TEXT")?;
        db.add_column("audit", "event_data", "TEXT")?;
        // Who took a backup or ran a verify from an admin's session, on rows from when the actor
        // said `operator` (audit.rs, `New`): read for those rows, no longer written.
        db.add_column("audit", "taken_by", "TEXT")?;
        // Whose personal value a write's row is about (audit.rs, `Row::personal_of`).
        db.add_column("audit", "personal_of", "TEXT")?;
        // An admin account's session did it: the actor is its person (audit.rs, `entry`; hashed
        // in the chain's v2 form). Absent on every other row.
        db.add_column("audit", "as_operator", "INTEGER")?;
        // The read region a row comes from, merged from its spool (audit.rs; hashed in the chain's
        // v3 form). Absent on the home's own rows.
        db.add_column("audit", "region", "TEXT")?;
        db.ensure_schema(events::SCHEMA)?;
        db.ensure_schema(notifications::SCHEMA)?;
        // When a subscription was last taken (or retries): a pass takes the oldest first.
        db.add_column("notifications", "due_at", "INTEGER NOT NULL DEFAULT 0")?;
        // The newest row with an event (audit.rs, `append`): a subscription is due when it moves,
        // not on every read. Heads from before it start at their newest row, so nothing waiting is
        // missed.
        db.add_column("audit_heads", "event_seq", "INTEGER")?;
        db.migrate("audit-heads-event-seq", |c| c.execute_batch("UPDATE audit_heads SET event_seq = seq WHERE event_seq IS NULL"))?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS notifications_due ON notifications (due_at) WHERE state = 'active';")?;
        // A feed filtered by kind reads an index range, not every event since its cursor (#793 made
        // every write an event).
        db.migrate("secrets-audit-event-kinds", |c| c.execute_batch("CREATE INDEX IF NOT EXISTS audit_event_kinds ON audit (project_id, event, seq) WHERE event IS NOT NULL"))?;
        // Workload identities (identities.rs); their logins' tokens are roll-access's.
        db.ensure_schema(identities::SCHEMA)?;
        // Secrets' own `rlst_` tokens are gone (roll-access's grants instead); never on main.
        db.migrate("secrets-drop-own-tokens", |c| c.execute_batch("DROP TABLE IF EXISTS tokens"))?;
        db.ensure_schema(exports::SCHEMA)?;
        // An identity's pinned keys: a JWKS, for an issuer roll doesn't fetch (identities.rs).
        db.add_column("identities", "jwks", "TEXT")?;
        // An identity's kind: NULL is OIDC, `aws` takes a signed GetCallerIdentity (aws_identity.rs).
        db.add_column("identities", "kind", "TEXT")?;
        // Typed keys (required.rs).
        db.add_column("required", "type", "TEXT")?;
        db.add_column("required", "pattern", "TEXT")?;
        // Rotation reminders (notices.rs): when an environment was last reminded.
        db.add_column("environments", "reminded_at", "INTEGER")?;
        // An ephemeral environment running vetted code may read a protected base (envs.rs).
        db.add_column("environments", "trusted", "INTEGER")?;
        // The resources an ephemeral environment's preview branched: links to them aren't followed.
        db.add_column("environments", "branches", "TEXT")?;
        // Client addresses identities log in from (identities.rs).
        db.add_column("identities", "allowed_ips", "TEXT")?;
        // When a value stops working outside roll (a vendor's key, a certificate): ms, or null.
        db.add_column("secrets", "expires_at", "INTEGER")?;
        db.add_column("versions", "expires_at", "INTEGER")?;
        // Why a credential's value is easy to guess (strength.rs), judged when it was written.
        db.add_column("secrets", "weak", "TEXT")?;
        // Why a key would put a server's credential in a browser bundle (strength.rs), as weak's.
        db.add_column("secrets", "public", "TEXT")?;
        // Who supplies a required key (health and the daily notice name them).
        db.add_column("required", "owner", "TEXT")?;
        db.add_column("required", "password", "TEXT")?;
        // Scheduled rotations and revocations that fail, for health (health.rs).
        db.add_column("secrets", "rotation_error", "TEXT")?;
        db.add_column("secrets", "rotation_failed_at", "INTEGER")?;
        // Only a linked key is rotated: one unlinked after a failed rotation has nothing failing
        // (write.rs clears it as the value or the link changes).
        db.migrate("secrets-rotation-error-unlinked", |c| c.execute_batch("UPDATE secrets SET rotation_error = NULL, rotation_failed_at = NULL WHERE rotation_error IS NOT NULL AND link IS NULL"))?;
        // When a key was last read, wherever it was read through (its own folder, an import, a
        // folder shared with another project, an ephemeral environment's base): health's `unread`
        // and insights' last read (`Secrets::note_read`). It starts from what the audit log says of
        // the last 90 days, the reads in each key's own folder, as health counted them before.
        db.add_column("secrets", "last_read_at", "INTEGER")?;
        db.add_column("secrets", "last_read_by", "TEXT")?;
        db.migrate("secrets-last-read", health::backfill_last_read)?;
        // Who wrote a key's link (write.rs): whose rights a CA's link issues under, through later
        // changes and rotations that keep it. Rows from before it take their last writer, as
        // `updated_by` was read until then (readers fall back to it too, for an older node's write).
        db.add_column("secrets", "linked_by", "TEXT")?;
        db.migrate("secrets-linked-by", |c| c.execute_batch("UPDATE secrets SET linked_by = updated_by WHERE link IS NOT NULL AND linked_by IS NULL"))?;
        // link_refs from the links made before it (syncs::due_for_source).
        db.migrate("secrets-link-refs", |c| {
            let links: Vec<(String, String)> = c.query("SELECT project_id, link FROM secrets WHERE link IS NOT NULL", code_sql::params![], |r| Ok((r.get(0)?, r.get(1)?)))?;
            for (project, link) in links {
                if let Some((kind, r#ref)) = write::link_ref(&link) {
                    c.execute("INSERT INTO link_refs (link_kind, link_ref, project_id) VALUES (?, ?, ?) ON CONFLICT (link_kind, link_ref, project_id) DO NOTHING", code_sql::params![kind, r#ref, project])?;
                }
            }
            Ok(())
        })?;
        db.add_column("leases", "revoke_error", "TEXT")?;
        // Who a dynamic lease was issued to (the caller's principal; `consumer` is a name it chose):
        // a reader may end its own leases, not another's.
        db.add_column("leases", "issued_by", "TEXT")?;
        // 1: made while its resource was at home in the project whose key it is, so another home
        // ends it (moves.rs). 0: made otherwise. Null: before roll kept it.
        db.add_column("leases", "homed", "INTEGER")?;
        // Until when a node has it for ending its credential, and how often its product didn't
        // ([`Secrets::revoke_one`]).
        db.add_column("leases", "claimed_until", "INTEGER")?;
        db.add_column("leases", "revoke_failures", "INTEGER")?;
        // A deleted project (deleted.rs): when, by whom, its recovery window's end, its closing
        // digest, and its purge (then only its key and registries wait for revocations).
        db.add_column("projects", "forgotten_at", "INTEGER")?;
        db.add_column("projects", "forgotten_by", "TEXT")?;
        db.add_column("projects", "purge_at", "INTEGER")?;
        db.add_column("projects", "closed_at", "INTEGER")?;
        db.add_column("projects", "purged_at", "INTEGER")?;
        // A deleted standard environment (envs.rs, `forget_environment`): when, by whom, and its
        // recovery window's end. Its slug stays taken until the purge.
        db.add_column("environments", "forgotten_at", "INTEGER")?;
        db.add_column("environments", "forgotten_by", "TEXT")?;
        db.add_column("environments", "purge_at", "INTEGER")?;
        // What a change request does besides changing keys: `delete_environment` (requests.rs).
        db.add_column("requests", "action", "TEXT")?;
        // A request's sealed values go when it's applied, closed or stale (requests.rs,
        // `drop_values`): those already so, once.
        db.migrate("secrets-request-values-dropped", |c| {
            let ids: Vec<String> = c.query("SELECT id FROM requests WHERE state IN ('applied', 'closed', 'stale')", (), |r| r.get(0))?;
            for id in ids {
                requests::drop_values(c, &id).map_err(|e| code_sql::Error::Other(e.to_string()))?;
            }
            Ok(())
        })?;
        // Listing requests by state (`GET …/requests?state=`) pages in SQL, newest first.
        db.ensure_schema("CREATE INDEX IF NOT EXISTS requests_env_state ON requests (env_id, state, at, id);")?;
        // Deleted before the window: already erased, waiting only for revocations.
        db.migrate("secrets-deleted-before-the-window", |c| {
            c.execute("UPDATE projects SET closed_at = forgotten_at, purged_at = forgotten_at WHERE forgotten_at IS NOT NULL AND purge_at IS NULL", ())?;
            Ok(())
        })?;
        db.ensure_schema(notices::SCHEMA)?;
        // Validity checks of credentials found in code (validity.rs): a project's switch, the answers.
        db.ensure_schema(validity::SCHEMA)?;
        // What erasing a deleted project before the window left behind: audit heads (their rows
        // went; the signer kept signing them) and validity answers, of those projects and of ones
        // whose row is gone too.
        db.migrate("secrets-deleted-before-the-window-leftovers", |c| {
            c.execute(
                "DELETE FROM audit_heads WHERE project_id IN (SELECT project_id FROM projects WHERE purged_at IS NOT NULL)
                 OR (NOT EXISTS (SELECT 1 FROM projects p WHERE p.project_id = audit_heads.project_id) AND NOT EXISTS (SELECT 1 FROM audit a WHERE a.project_id = audit_heads.project_id))",
                (),
            )?;
            c.execute("DELETE FROM validity WHERE project_id IN (SELECT project_id FROM projects WHERE purged_at IS NOT NULL) OR NOT EXISTS (SELECT 1 FROM projects p WHERE p.project_id = validity.project_id)", ())?;
            Ok(())
        })?;
        db.add_column("projects", "validity_checks", "INTEGER")?;
        // What a leaked managed key does (leaks.rs): `managed` rotates it, `off` (NULL) reports it.
        db.add_column("projects", "leak_rotate", "TEXT")?;
        db.ensure_schema(leaks::SCHEMA)?;
        db.ensure_schema(leak_alerts::SCHEMA)?;
        db.ensure_schema(dismissals::SCHEMA)?;
        db.ensure_schema(leaks::SCAN_COUNTS_SCHEMA)?;
        // Once the name of the scan-only token (a hook's) that last named the pusher; no longer
        // read or written (break glass asks the token's grant as it is now), kept so a node still
        // on an older version can write it during an upgrade.
        db.add_column("scan_pushers", "hook", "TEXT")?;
        db.ensure_schema(guardrails::SCHEMA)?;
        // Who may push past a pre-receive hook (`breakglass`, leaks.rs): a JSON list; NULL is no one.
        db.add_column("projects", "breakglass", "TEXT")?;
        // The backup a restore is loading (`<its project>@<its time>`), from its first write until
        // its last: a restore cut off part-way resumes when that backup is restored again (backup.rs).
        db.add_column("projects", "restoring", "TEXT")?;
        // The key a leak rotation was found by (at most one an hour per key), and a rotation
        // request's leaked credential and what applying it did instead of rotating.
        db.add_column("leak_rotations", "path", "TEXT")?;
        db.add_column("leak_rotations", "key", "TEXT")?;
        // Who reported a leak whose rotation waits in the queue (`Caller::made_by`; NULL: roll
        // code's own find, or a row from before it), asked again when the sweeper takes it; how
        // many times it was claimed; and why it rotated nothing, when it didn't.
        db.add_column("leak_rotations", "by", "TEXT")?;
        db.add_column("leak_rotations", "attempts", "INTEGER")?;
        db.add_column("leak_rotations", "outcome", "TEXT")?;
        // Where a live rotation was asked (project, environment slug, folder, key): what a claim
        // its node never finished is recorded on. NULL on claims from before it.
        for column in ["project_id", "env", "path", "key"] {
            db.add_column("live_rotations", column, "TEXT")?;
        }
        // When the node running a live rotation last said it still is (`sweep.rs`, its heartbeat):
        // a claim lapses only that long after it went quiet, however slow its product.
        db.add_column("live_rotations", "seen_at", "INTEGER")?;
        db.add_column("requests", "credential", "TEXT")?;
        db.add_column("requests", "outcome", "TEXT")?;
        // The person behind a request's author (`Secrets::approver_of`): approvals are kept from them
        // and counted once per person. NULL on rows from before it: the author is `by`.
        db.add_column("requests", "person", "TEXT")?;
        db.ensure_schema(alerts::SCHEMA)?;
        db.ensure_schema(decoys::SCHEMA)?;
        db.ensure_schema(intercept::SCHEMA)?;
        // When a CA's hosts were last checked against the bindings, when one of the placeholders
        // they come from ends, and when the consumer gained a host it doesn't name (intercept.rs).
        db.add_column("intercept_cas", "checked_at", "INTEGER")?;
        db.add_column("intercept_cas", "bound_until", "INTEGER")?;
        db.add_column("intercept_cas", "stale_at", "INTEGER")?;
        db.ensure_schema(placeholders::SCHEMA)?;
        db.ensure_schema(rotators::SCHEMA)?;
        db.ensure_schema(totp::SCHEMA)?;
        // The seed its checks count against (its value's fingerprint; `version` before): a new
        // seed starts with none, a new comment or tag doesn't.
        db.add_column("totp_checks", "version", "INTEGER")?;
        db.add_column("totp_checks", "fp", "TEXT")?;
        db.add_column("rotators", "test", "INTEGER NOT NULL DEFAULT 0")?;
        db.ensure_schema(saas::SCHEMA)?;
        db.add_column("saas_rotators", "credential_expires_at", "INTEGER")?;
        // A self-rotating vendor's rotation in progress (saas.rs, `Provider::self_rotate`).
        db.add_column("saas_rotators", "rotating_at", "INTEGER")?;
        // Cognito's opt-in to delete the client's original secret (saas.rs, `Provider::retire_other`).
        db.add_column("saas_rotators", "retire_original", "INTEGER NOT NULL DEFAULT 0")?;
        db.ensure_schema(transit::SCHEMA)?;
        // Transit keys' type (NULL: AES, every key made before types were) and schedule
        // (transit.rs): seconds between rotations, when the next is due, and a sweeper's claim.
        db.add_column("transit_keys", "key_type", "TEXT")?;
        db.add_column("transit_keys", "auto_rotate_period", "INTEGER")?;
        db.add_column("transit_keys", "next_rotation", "INTEGER")?;
        db.add_column("transit_keys", "rotate_claim", "INTEGER")?;
        // A scheduled rotation that failed: how many in a row, and why (health), while it backs off.
        db.add_column("transit_keys", "rotate_failures", "INTEGER")?;
        db.add_column("transit_keys", "rotate_error", "TEXT")?;
        db.ensure_schema(pki::SCHEMA)?;
        // A root renewed with a new key (pki.rs, `renew_ca`): which key it is now (NULL: the
        // first), and its certificate signed by the key before it, while that one is valid.
        db.add_column("cas", "generation", "INTEGER")?;
        db.add_column("cas", "cross_signed", "TEXT")?;
        // A root's older keys' project, so a data key rotation re-encrypts them (data_keys.rs):
        // rows from before it (or a node not yet upgraded) take their CA's.
        db.add_column("ca_previous", "project_id", "TEXT")?;
        if !db.is_read_only() {
            db.write(|c| c.execute("UPDATE ca_previous SET project_id = (SELECT project_id FROM cas WHERE cas.id = ca_previous.ca_id) WHERE project_id IS NULL", ()))?;
        }
        // A revocation's RFC 5280 reason code, for the CRL and OCSP (acme/mod.rs's revokeCert).
        db.add_column("ca_certs", "reason", "INTEGER")?;
        // An intermediate CA (pki.rs): its CSR while it's pending, then the certificates above it.
        db.add_column("cas", "csr", "TEXT")?;
        db.add_column("cas", "chain", "TEXT")?;
        // An intermediate installed without name constraints within its domains (pki.rs).
        db.add_column("cas", "unconstrained", "INTEGER")?;
        // ACME on a CA (acme.rs): whether its bindings' names are pre-authorized.
        db.ensure_schema(acme::SCHEMA)?;
        db.ensure_schema(est::SCHEMA)?;
        // When a certificate was reenrolled: it's renewed at most once.
        db.add_column("est_certs", "renewed_at", "INTEGER")?;
        // A binding that renews onto the same key only, and the key each certificate it issued
        // carries (est.rs): bindings made before keep renewing onto a new key; certificates
        // issued before have no key kept, so a same-key binding doesn't renew them.
        db.add_column("est_bindings", "renew_same_key", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("est_certs", "key_hash", "TEXT")?;
        // The batch a one-time binding was made in (est.rs): bindings made one at a time have none.
        db.add_column("est_bindings", "batch", "TEXT")?;
        // A binding's device certificates (est_proxy.rs): whether an enrolment needs one, and the
        // CA certificates (PEM) it's from. The TLS proxies a CA trusts to pass one on.
        db.add_column("est_bindings", "client_cert", "TEXT")?;
        db.add_column("est_bindings", "client_issuer", "TEXT")?;
        // A binding that takes requests only through a TLS proxy the CA trusts (est.rs): on from
        // its first one through a proxy, or an admin's choice. Bindings made before are off.
        db.add_column("est_bindings", "proxied_only", "INTEGER")?;
        db.ensure_schema(est_proxy::SCHEMA)?;
        db.add_column("cas", "acme_preauthorize", "INTEGER")?;
        // The device attestations a CA's ACME server takes, and what a device's attestation proved
        // (acme/attest.rs).
        db.add_column("cas", "acme_device_attest", "TEXT")?;
        db.add_column("acme_authz", "attested", "TEXT")?;
        // Accounts without a binding (acme/devices.rs): the client address an account and its
        // orders came from (counted per hour), and the device a certificate went to through the
        // CA's inventory (revoked when it's taken off).
        db.add_column("acme_accounts", "ip", "TEXT")?;
        // When an account without a binding last made an order: one that never did goes after a day.
        db.add_column("acme_accounts", "ordered_at", "INTEGER")?;
        db.add_column("acme_orders", "ip", "TEXT")?;
        db.add_column("acme_certs", "device", "TEXT")?;
        db.ensure_schema(acme::INDEXES)?;
        db.ensure_schema(ssh::SCHEMA)?;
        db.ensure_schema(public_certs::SCHEMA)?;
        // A leak's revocation held for an admin (public_certs.rs): why; the job doesn't send it.
        db.add_column("public_cert_revocations", "held", "TEXT")?;
        // The certificate a renewal replaced, the renewals asked for, and the sweep's marks
        // (public_certs.rs).
        for (column, decl) in public_certs::ADDED {
            db.add_column("public_certs", column, decl)?;
        }
        db.ensure_schema(public_certs::INDEXES)?;
        // Route 53 claims are by hosted zone and name: a same-named zone in another account is
        // another record set (public_certs.rs).
        db.migrate("secrets-public-cert-dns-claims-by-zone", |c| c.execute_batch("DROP TABLE IF EXISTS public_cert_dns_claims"))?;
        db.ensure_schema(public_certs::DNS_CLAIMS)?;
        db.ensure_schema(aws::SCHEMA)?;
        // An audit sink's format and its SIEM's token, sealed (sinks.rs): absent is roll's own.
        db.add_column("audit_sinks", "format", "TEXT")?;
        db.add_column("audit_sinks", "token", "BLOB")?;
        // Whether a sink gets the rows that say which keys are decoys: its maker's
        // `Secrets::sees_decoys` (sinks.rs). Older sinks: when a session or the operator made them.
        db.add_column("audit_sinks", "decoys", "INTEGER")?;
        // A deleted or paused sink takes the rows up to the one that says so (`stop_at`), until
        // `stop_by`; failures in a row back off, and health names one failing a while (sinks.rs).
        db.add_column("audit_sinks", "stop", "TEXT")?;
        db.add_column("audit_sinks", "stop_at", "INTEGER")?;
        db.add_column("audit_sinks", "stop_by", "INTEGER")?;
        db.add_column("audit_sinks", "failures", "INTEGER")?;
        db.add_column("audit_sinks", "failing_since", "INTEGER")?;
        db.migrate("secrets-sinks-decoys", |c| {
            c.execute("UPDATE audit_sinks SET decoys = CASE WHEN created_by = 'operator' OR substr(created_by, 1, 4) = 'usr_' THEN 1 ELSE 0 END WHERE decoys IS NULL", ())?;
            Ok(())
        })?;
        // Whether an environment's notify URL may hear a decoy was used: set by a session or the
        // operator (`Secrets::sees_decoys`; notices.rs). Who set an older one isn't recorded: only
        // when every policy change the audit log still holds for it was by the operator or a person.
        db.add_column("environments", "notify_set_by_session", "INTEGER")?;
        db.migrate("secrets-notify-set-by-session", |c| {
            c.execute(
                "UPDATE environments SET notify_set_by_session = CASE
                   WHEN EXISTS (SELECT 1 FROM audit a WHERE a.project_id = environments.project_id AND a.env = environments.slug AND a.action = 'environment.policy')
                    AND NOT EXISTS (SELECT 1 FROM audit a WHERE a.project_id = environments.project_id AND a.env = environments.slug AND a.action = 'environment.policy'
                                    AND a.actor <> 'operator' AND substr(a.actor, 1, 4) <> 'usr_')
                   THEN 1 ELSE 0 END
                 WHERE notify_url IS NOT NULL AND notify_set_by_session IS NULL",
                (),
            )?;
            Ok(())
        })?;
        // How a role trusts roll (aws.rs): absent is the ExternalId, as before there were two.
        db.add_column("aws_roles", "trust", "TEXT")?;
        db.ensure_schema(issuer::SCHEMA)?;
        db.ensure_schema(audit_key::SCHEMA)?;
        // The issuer key's rotation (issuer.rs): when a key signs from, and when it left the JWKS.
        db.add_column("oidc_keys", "signs_from", "INTEGER")?;
        db.add_column("oidc_keys", "retired_at", "INTEGER")?;
        // An emergency rotation pulled it out of the JWKS at once (health names it a while).
        db.add_column("oidc_keys", "pulled_at", "INTEGER")?;
        db.ensure_schema(clouds::SCHEMA)?;
        db.ensure_schema(iam::SCHEMA)?;
        // An incident's cut-off (cutoff.rs): frozen folders, disabled identities, paused syncs,
        // and where a one-time share's value came from.
        db.ensure_schema(cutoff::SCHEMA)?;
        db.add_column("identities", "disabled_at", "INTEGER")?;
        db.add_column("identities", "disabled_why", "TEXT")?;
        db.add_column("syncs", "paused_at", "INTEGER")?;
        db.add_column("syncs", "paused_why", "TEXT")?;
        // A target's URLs (deploy hooks', chats'), sealed (syncs.rs, `open_urls`): `target` keeps
        // them by host only.
        db.add_column("syncs", "urls", "BLOB")?;
        // Which version of each credential key a sync pushes with (syncs.rs, `sync_credentials`):
        // `{key: "<secret id>:<version>"}`, pinned when it's made, edited or resumed by whoever may
        // make it. A failing sync's run of failures and since when (its backoff and pause), and a
        // run `POST …/syncs/{id}/run` queued (`forced`: the next push sends every key).
        db.add_column("syncs", "cred_pins", "TEXT")?;
        db.add_column("syncs", "failures", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("syncs", "failing_since", "INTEGER")?;
        db.add_column("syncs", "forced", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("shares", "env_id", "TEXT")?;
        db.add_column("shares", "path", "TEXT")?;
        db.add_column("shares", "key", "TEXT")?;
        // The deployment key's id and check, for a sealed start's check (unseal.rs).
        unseal::ensure_schema(&db)?;
        // Which deployment key sealed a project's data key inside (its id, as kms: rows carry it):
        // health counts a rotation's progress by it, and the sweeper reseals what isn't the
        // current key's. NULL: not known yet (written before it, or unwrapped from a customer's
        // key); the sweeper opens those once.
        db.add_column("projects", "kek_id", "TEXT")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS projects_kek ON projects (kek_id);")?;
        // Data key rotation (data_keys.rs): when the current key was made, and while older keys
        // are held, since when, which node re-encrypts (its claim) and where it is.
        db.add_column("projects", "dek_rotated_at", "INTEGER")?;
        db.add_column("projects", "rekey_since", "INTEGER")?;
        db.add_column("projects", "rekey_claim", "TEXT")?;
        db.add_column("projects", "rekey_claimed_at", "INTEGER")?;
        db.add_column("projects", "rekey_cursor", "TEXT")?;
        // Turns between projects re-encrypting: when its last ended, and one that got nowhere's
        // backoff (how many in a row, when it's tried again, why).
        db.add_column("projects", "rekey_turn_at", "INTEGER")?;
        db.add_column("projects", "rekey_failures", "INTEGER")?;
        db.add_column("projects", "rekey_retry_at", "INTEGER")?;
        db.add_column("projects", "rekey_stuck", "TEXT")?;
        // When a node took a project's data key to reseal it (sweep.rs, `reseal_keys`).
        db.add_column("projects", "resealing_at", "INTEGER")?;
        // A deployment key that opens none of the store's data keys (a typo, a rotation without
        // ROLL_SECRET_KEY_PREVIOUS) serves nothing: every route answers 503 with why, and no
        // digest or issuer key is made under it.
        let mut opts = opts;
        let mut key_refused = None;
        if let Ok(keys) = &opts.keyring
            && let Some(why) = unseal::record_key(&db, keys)?
        {
            key_refused = Some(why.clone());
            opts.keyring = Err(why);
        }
        // Every project's audit log starts with a head roll MACed (audit.rs): one whose head and
        // rows were deleted then can't start again as a new log. Projects from before have theirs
        // made once, at the first start with the deployment key.
        if let Ok(keys) = &opts.keyring {
            db.migrate("secrets-audit-head-per-project", |c| audit::head_every_project(c, keys).map_err(|e| code_sql::Error::Other(e.to_string())))?;
        }
        // Rotators are a link kind of roll secrets' own: they call out through rolld.
        let mut links = opts.links;
        let unwrap = kms::Unwrapper::new(opts.kms.clone());
        if let Some(sts) = &opts.sts {
            let issuing = match (&opts.clouds, &opts.keyring) {
                (Some(c), Ok(keys)) => Some(aws::Issuing { url: c.issuer.clone(), keys: keys.clone() }),
                _ => None,
            };
            links.register(Arc::new(aws::Provider { db: db.clone(), sts: sts.clone(), issuing }));
            links.register(Arc::new(iam::Provider { db: db.clone(), sts: sts.clone() }));
        }
        let (audit_keys, issuer_keys) = (audit_key::Checked::default(), issuer::Checked::default());
        // The audit log's digest key first: a deployment's first issuer key then never counts as
        // one that signed digests before it (audit_key.rs, `legacy`). A read region's replica
        // makes no key: the home's arrive with the rest.
        if let Ok(keys) = &opts.keyring
            && !db.is_read_only()
        {
            audit_key::ensure_key(&db, keys, &audit_keys, &issuer_keys)?;
        }
        // Before #688, a protected environment with `approvals: 0` took change requests with one
        // approval (the gates count 0 as 1); since, 0 means direct writes (`EnvRow::needs_request`).
        // Every such environment from before keeps its requests: 0 becomes 1, once, before this
        // store serves anything (so before any new project's production is made with 0). Each
        // change is in the project's audit log, when the deployment key is open (a sealed start
        // logs it instead).
        db.migrate("secrets-protected-approvals-zero-kept", |c| {
            let rows: Vec<(String, String)> = c.query("SELECT project_id, slug FROM environments WHERE protected = 1 AND approvals = 0 ORDER BY project_id, position", (), |r| Ok((r.get(0)?, r.get(1)?)))?;
            c.execute("UPDATE environments SET approvals = 1 WHERE protected = 1 AND approvals = 0", ())?;
            let now = code_sql::now_ms();
            for (project, slug) in &rows {
                match &opts.keyring {
                    Ok(keys) => audit::record(c, keys, project, &Caller::operator(), "environment.policy", Some(slug), None, &[], "approvals 0 → 1: kept requests as before (#688)", now).map_err(|e| code_sql::Error::Other(e.to_string()))?,
                    Err(_) => tracing::warn!(project, environment = slug.as_str(), "approvals 0 → 1: kept requests as before (#688); not in the audit log (the deployment key is sealed)"),
                }
            }
            Ok(())
        })?;
        // `proxied_only` is three-way since the 95th review (est.rs): NULL undecided (it turns on at
        // a binding's first request through a TLS proxy), 0 an admin's off (it stays off), 1 on.
        // Before, every binding was made with 0, which read as undecided. An admin's off is the one
        // `ca.est.edit` row that says the binding "is no longer proxy-only" (the only way 0 was
        // written by a person: the CLI and the dashboard never sent `false` when making one), so
        // a 0 with no such row in its project's audit log is undecided again. A `false` sent when
        // making one by hand left no row, and reads as undecided: the first request through a
        // proxy turns it on, as it did before that binding existed.
        db.migrate("secrets-est-proxied-only-undecided", |c| {
            c.execute_batch(
                "UPDATE est_bindings SET proxied_only = NULL WHERE proxied_only = 0 AND NOT EXISTS (
                    SELECT 1 FROM audit a WHERE a.project_id = est_bindings.project_id AND a.action = 'ca.est.edit'
                    AND a.summary LIKE '%EST binding ' || est_bindings.id || ' is no longer proxy-only%')",
            )
        })?;
        // References and imports into an environment that already asked for approved reveals
        // when roll began recording them, links nodes from before it wrote while a rolling deploy
        // put it on, values from before references were kept, and trusted ephemeral environments'
        // bases: recorded as made before, so they keep resolving, project by project
        // (`gated_links::record_before_projects`). Once it's marked, nothing is read or opened. A
        // project whose data key doesn't open (a sealed start, a customer's KMS refusing for now)
        // leaves only its own values from before references were kept for a later start. A read
        // region doesn't wait for its home's: it changes rows, not what a node reads.
        //
        // `-3`: where `-2` ran before a deleted project in its recovery window counted, the projects
        // it passed over for that (deleted before it ran, and still in their window or recovered
        // since): the same per-project logic, for them only, and in them only the environments that
        // already asked when `-2` ran (`gated_links::turned_on_since`). A `-3` from before that
        // check (roll.sh ran one on 2026-12-20) also recorded, in an environment recovered and then
        // turned on, links that went after it was turned on. Its rows can't be told apart exactly:
        // a reference's keeps its value's time and maker, an import's its maker, a base's the
        // ephemeral environment's time, as the turning on's own do. Where it matters, the
        // candidates are the rows of `gated_links` with no `lasting_approvals` row in the projects
        // whose `gated_links_before.at` is after `-2`'s `code_migrations.at`, into environments
        // with a "reveal approval on" `environment.policy` audit row between the two.
        const GATED_LINKS_BEFORE: &str = "secrets-gated-links-before-2";
        const GATED_LINKS_BEFORE_3: &str = "secrets-gated-links-before-3";
        let ran = |name: &str| db.read(|c| c.query_row("SELECT at FROM code_migrations WHERE name = ?", [name], |r| r.get::<_, i64>(0)).optional());
        if !db.is_read_only() {
            let open = |project: &str, sealed: String| -> Result<crypto::Dek> {
                let keys = opts.keyring.as_ref().map_err(|e| Error::Unavailable(e.clone()))?;
                Ok(keys.open_dek(project, &unwrap.inner(project, &sealed)?)?.0)
            };
            let open: Option<&gated_links::OpenDek<'_>> = if opts.keyring.is_ok() { Some(&open) } else { None };
            match ran(GATED_LINKS_BEFORE)? {
                // Not run here yet: it counts every project in its window already, so -3 has nothing left.
                None => {
                    if gated_links::record_before_projects(&db, open, gated_links::Before::All)? {
                        db.migrate(GATED_LINKS_BEFORE, |_| Ok(()))?;
                        db.migrate(GATED_LINKS_BEFORE_3, |_| Ok(()))?;
                    }
                }
                Some(at) if ran(GATED_LINKS_BEFORE_3)?.is_none() => {
                    if gated_links::record_before_projects(&db, open, gated_links::Before::PassedOverBy(at))? {
                        db.migrate(GATED_LINKS_BEFORE_3, |_| Ok(()))?;
                    }
                }
                Some(_) => {}
            }
        }
        if let (Some(c), Ok(keys)) = (&opts.clouds, &opts.keyring) {
            // The issuer's key exists before anyone asks for its public half (the home's, in a
            // read region).
            if !db.is_read_only() {
                issuer::ensure_key(&db, keys)?;
            }
            for kind in [clouds::GCP, clouds::AZURE] {
                links.register(Arc::new(clouds::Provider { kind, db: db.clone(), keys: keys.clone(), clouds: c.clone() }));
            }
        }
        db.ensure_schema(kubernetes::SCHEMA)?;
        for (column, decl) in kubernetes::COLUMNS {
            db.add_column("kubernetes_clusters", column, decl)?;
        }
        if let (Some(deliver), Ok(keys)) = (&opts.deliver, &opts.keyring) {
            links.register(Arc::new(rotators::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), deliver: deliver.clone() }));
            let aws = opts.sts.clone().map(|sts| aws::Aws {
                sts,
                issuing: match (&opts.clouds, &opts.keyring) {
                    (Some(c), Ok(keys)) => Some(aws::Issuing { url: c.issuer.clone(), keys: keys.clone() }),
                    _ => None,
                },
            });
            links.register(Arc::new(saas::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), deliver: deliver.clone(), aws }));
            links.register(Arc::new(kubernetes::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), deliver: deliver.clone() }));
        }
        // A project's CAs are roll secrets' own: nothing to reach outside.
        let public_api: Arc<std::sync::OnceLock<String>> = Default::default();
        let crls = pki::Crls::default();
        if let Ok(keys) = &opts.keyring {
            links.register(Arc::new(pki::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), public_api: public_api.clone(), crls: crls.clone() }));
            links.register(Arc::new(ssh::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone() }));
            // What the background job ordered from a public CA (it orders once rolld sets its client).
            links.register(Arc::new(public_certs::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone() }));
        }
        db.ensure_schema(outside::SCHEMA)?;
        db.ensure_schema(backup_schedule::SCHEMA)?;
        // Whether a schedule's backups carry registrations' keys (its maker isn't a token), and an
        // incident's pause (backup_schedule.rs).
        db.add_column("backup_schedules", "registrations", "INTEGER NOT NULL DEFAULT 1")?;
        db.add_column("backup_schedules", "paused_at", "INTEGER")?;
        db.add_column("backup_schedules", "paused_why", "TEXT")?;
        // A rotation's new admin URL, kept until the server took it (outside.rs).
        db.add_column("outside_dbs", "url_next", "BLOB")?;
        db.add_column("outside_dbs", "url_next_at", "INTEGER")?;
        if let (Some(outside), Ok(keys)) = (&opts.outside, &opts.keyring) {
            links.register(Arc::new(outside::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), outside: outside.clone() }));
        }
        db.ensure_schema(directories::SCHEMA)?;
        // Gateways into private networks (gateways.rs), and what goes through one.
        db.ensure_schema(gateways::SCHEMA)?;
        db.add_column("outside_dbs", "gateway", "TEXT")?;
        db.add_column("directories", "gateway", "TEXT")?;
        db.add_column("identities", "gateway", "TEXT")?;
        // When a machine chain's newest credential ends (identities.rs, `CHAINS_MAX` counts the chains
        // not past it); NULL until the sweeper reads it from roll-access.
        db.add_column("machine_chains", "live_until", "INTEGER")?;
        // The CAs a login kept for certificates signs under, and nothing else (identities.rs, `sign_cas`).
        db.add_column("identities", "sign_cas", "TEXT")?;
        if let (Some(directory), Ok(keys)) = (&opts.directory, &opts.keyring) {
            links.register(Arc::new(directories::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), directory: directory.clone() }));
        }
        db.ensure_schema(snowflake::SCHEMA)?;
        if let (Some(deliver), Ok(keys)) = (&opts.deliver, &opts.keyring) {
            links.register(Arc::new(snowflake::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), deliver: deliver.clone() }));
        }
        db.ensure_schema(atlas::SCHEMA)?;
        if let (Some(deliver), Ok(keys)) = (&opts.deliver, &opts.keyring) {
            links.register(Arc::new(atlas::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), deliver: deliver.clone(), tokens: Default::default() }));
        }
        db.ensure_schema(github_app::SCHEMA)?;
        // An App's ceiling: the repositories and permissions its tokens may reach at most.
        db.add_column("github_apps", "repositories", "TEXT")?;
        db.add_column("github_apps", "permissions", "TEXT")?;
        if let (Some(github), Ok(keys)) = (&opts.github, &opts.keyring) {
            links.register(Arc::new(github_app::Provider { db: db.clone(), keys: keys.clone(), unwrap: unwrap.clone(), github: github.clone() }));
        }
        let gate_keys = opts.keyring.as_ref().ok().map(|k| Arc::new(k.clone()));
        let stand = stand::Stand { db: db.clone(), grants: opts.grants.clone(), people: opts.people.clone(), workspace: workspace.clone() };
        // Deleting a sync, an identity, a gateway, a key's hosts, a share or a backup schedule
        // left its lasting approvals and uses behind until the 95th review (each delete now takes
        // them in its own write, lasting.rs `forget`): what they name is gone, so they go, once.
        // (Here, after every table it reads is made.)
        db.migrate("secrets-lasting-orphans", |c| {
            for t in ["lasting_approvals", "lasting_uses"] {
                c.execute_batch(&format!(
                    "DELETE FROM {t} WHERE
                        (registration = 'sync' AND NOT EXISTS (SELECT 1 FROM syncs x WHERE x.id = {t}.registration_id))
                     OR (registration = 'identity' AND NOT EXISTS (SELECT 1 FROM identities x WHERE x.id = {t}.registration_id))
                     OR (registration = 'gateway' AND NOT EXISTS (SELECT 1 FROM gateways x WHERE x.id = {t}.registration_id))
                     OR (registration = 'hosts' AND NOT EXISTS (SELECT 1 FROM key_hosts x WHERE x.secret_id = {t}.registration_id))
                     OR (registration = 'export' AND NOT EXISTS (SELECT 1 FROM exports x WHERE x.env_id = {t}.env_id AND x.to_project || ':' || x.path = {t}.registration_id))
                     OR (registration = 'backup' AND NOT EXISTS (SELECT 1 FROM backup_schedules x WHERE x.project_id = {t}.registration_id))"
                ))?;
            }
            Ok(())
        })?;
        Ok(Secrets { db, stand, keys: opts.keyring, gate_keys, key_refused, audit_required: Default::default(), key_source: opts.key_source, workspace, links, syncs: opts.syncs, deliver: opts.deliver, grants: opts.grants, people: opts.people, workloads: opts.workloads, gateway_links: opts.gateways, unwrap: unwrap.clone(), open: opts.open, trust_forwarded_for: opts.trust_forwarded_for, web_url: opts.web_url, outside: opts.outside, directory: opts.directory, github: opts.github, oidc: Default::default(), logins: Default::default(), answers: Default::default(), reads_per_minute: read::READS_PER_MINUTE.into(), code_refs: Default::default(), reach_holders: Default::default(), sts: opts.sts.clone(), clouds: opts.clouds, public_api, aws_server_id: Default::default(), crls, live_fps: Default::default(), issuer_keys: Default::default(), issuer_rotate_days: issuer::ROTATE_DAYS.into(), audit_keys: Default::default(), audit_rotate_days: audit_key::ROTATE_DAYS.into(), digests: Default::default(), health_cache: Default::default(), counters: Default::default(), acme: Default::default(), recorder: Default::default(), spool: Default::default(), spool_home: Default::default(), region_reads: Default::default(), validity: Default::default(), bound_hosts: Default::default(), uses: Default::default(), delete_window_days: deleted::WINDOW_DAYS.into(), rekey_grace_ms: data_keys::GRACE_MS.into(), sync_hold_ms: syncs::HOLD_MS.into(), lasting_uses: Default::default(), machines_max: identities::CHAINS_MAX.into(), scan_candidates: std::sync::Mutex::new(leaks::Candidates { minute: leaks::TOKEN_SCAN_CANDIDATES_PER_MINUTE, hour: leaks::TOKEN_SCAN_CANDIDATES_PER_HOUR }), purge_sink_grace_hours: deleted::SINK_GRACE_HOURS.into(), moved_at: Default::default(), notifier: Default::default(), public_ca: Default::default(), behind_proxy: opts.trust_forwarded_for.into() })
    }

    pub fn links(&self) -> &Links {
        &self.links
    }

    fn keys(&self) -> Result<&Keyring> {
        self.keys.as_ref().map_err(|why| Error::Unavailable(why.clone()))
    }

    /// Why this node serves nothing: its deployment key opens none of the store's data keys.
    pub fn key_refused(&self) -> Option<&str> {
        self.key_refused.as_deref()
    }

    /// The project's data key, creating the project's secrets (its key and default
    /// environments) the first time. 404 if the workspace has no such project, or its secrets
    /// are a deleted project's (deleted.rs): every value goes through here, so none is read.
    fn project(&self, project: &str) -> Result<crypto::Dek> {
        let keys = self.keys()?;
        self.workspace.get(roll_workspace::Scope::All, project).map_err(|e| match e {
            roll_workspace::Error::NotFound(m) => Error::NotFound(m),
            e => Error::Internal(e.to_string()),
        })?;
        let stored = self.db.read(|c| c.query_row("SELECT dek, forgotten_at FROM projects WHERE project_id = ?", [project], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))).optional())?;
        let sealed = match stored {
            Some((_, Some(_))) => return Err(Error::NotFound(format!("no project {project}"))),
            Some((s, None)) => s,
            None => {
                let (_, sealed) = keys.new_dek(project);
                let now = self.db.now_ms()?;
                self.db.write(|c| {
                    let n = c.execute(
                        "INSERT INTO projects (project_id, dek, kek_id, seq, created_at) VALUES (?, ?, ?, 0, ?) ON CONFLICT (project_id) DO NOTHING",
                        code_sql::params![project, sealed, keys.current_id(), now],
                    )?;
                    if n == 1 {
                        // Its audit log's head, MACed, before any row (audit.rs, `append`).
                        audit::start_head(c, keys, project, now)?;
                        // Born at roll secrets' policy (guardrails.rs).
                        let floors = guardrails::read(c)?;
                        for (i, (slug, name)) in DEFAULT_ENVIRONMENTS.iter().enumerate() {
                            let e = envs::insert(c, project, slug, name, i as i64, envs::Kind::Standard, None, &Default::default(), None, now)?;
                            // Protected from the start, so developers' default, checks, sandboxes
                            // and untrusted previews never reach it; no approvals unless the
                            // policy asks, so writes stay direct for whoever may write until
                            // someone asks for them.
                            if *slug == PRODUCTION {
                                let approvals = floors.born_approvals().unwrap_or(0);
                                c.execute("UPDATE environments SET protected = 1, approvals = ? WHERE id = ?", code_sql::params![approvals, e.id])?;
                            }
                        }
                        if floors.leaks_rotate == Some(leaks::LeakRotate::Managed) {
                            c.execute("UPDATE projects SET leak_rotate = 'managed' WHERE project_id = ?", [project])?;
                        }
                    }
                    Ok::<_, Error>(c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get::<_, String>(0))?)
                })?
            }
        };
        self.open_key(project, sealed)
    }

    /// The data key of a project roll secrets holds, deleted or not, without asking the workspace:
    /// only for what a deleted project's window still does (its audit sinks' deliveries).
    fn stored_key(&self, project: &str) -> Result<crypto::Dek> {
        let sealed = self.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get::<_, String>(0)).optional())?;
        self.open_key(project, sealed.ok_or_else(|| Error::NotFound(format!("no project {project}")))?)
    }

    /// Open a project's sealed data key, resealing it with the current deployment key when an
    /// older one sealed it.
    fn open_key(&self, project: &str, sealed: String) -> Result<crypto::Dek> {
        let keys = self.keys()?;
        let inner = self.unwrap.inner(project, &sealed).inspect_err(|e| {
            if matches!(e, Error::KeyDenied(_)) {
                metrics::Counters::add(&self.counters.kms_refusals, 1);
            }
        })?;
        let (dek, resealed) = keys.open_dek(project, &inner)?;
        // Sealed by the previous deployment key (a rotation): resealed with the current one. A
        // wrapped key stays wrapped by the same customer key; if KMS won't wrap it now, the key
        // still opened, so the read goes on and the sweeper tries again.
        // One the next key sealed (a node already on it) isn't: it would only be labelled back.
        let stale_wrap = kms::sealed_by(&sealed).is_some_and(|id| id != keys.current_id() && Some(id.as_str()) != keys.next_id());
        if let Some(new) = resealed.or_else(|| stale_wrap.then(|| inner.clone())) {
            let new = match kms::wrapped_by(&sealed) {
                Some(key) => match self.unwrap.rewrap(&key, project, keys.current_id(), &new) {
                    Ok(w) => Some(w),
                    Err(e) => {
                        tracing::warn!(%project, "resealing a customer-wrapped data key: {e}");
                        None
                    }
                },
                None => Some(new),
            };
            if let Some(new) = new {
                self.db.write(|c| c.execute("UPDATE projects SET dek = ?, kek_id = ? WHERE project_id = ? AND dek = ?", [new.as_str(), keys.current_id(), project, sealed.as_str()]))?;
                self.unwrap.forget(&sealed);
            }
        }
        Ok(dek)
    }

    /// The deployment key's state: where it came from, and whether every project's data key is
    /// sealed with it (after a key rotation). Counted by the key id written with each seal
    /// (`projects.kek_id`): nothing is opened, and nothing written. A key the sweeper hasn't seen
    /// since it was written without one counts as not resealed until it has.
    pub fn health(&self) -> Result<serde_json::Value> {
        // Several regions: what a read region's spool still holds under another key needs it too.
        let (spool, drained) = self.spool_health()?;
        let resealed = match &self.keys {
            Ok(keys) => {
                let (all, old) = self.db.read(|c| c.query_row("SELECT COUNT(*), COALESCE(SUM(CASE WHEN kek_id IS NULL OR kek_id <> ? THEN 1 ELSE 0 END), 0) FROM projects", [keys.current_id()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))))?;
                // The issuer's signing key and the audit log's digest keys are sealed with the
                // deployment key too (a handful of rows): the previous key isn't "done with" while
                // one still needs it. The sweeper reseals them.
                let issuer_old = if self.clouds.is_some() { issuer::reseal(&self.db, keys, false)? } else { 0 } + audit_key::reseal(&self.db, keys, false)?;
                if old == 0 && issuer_old == 0 && drained { serde_json::json!("all") } else { serde_json::json!(all - old) }
            }
            Err(_) => serde_json::Value::Null,
        };
        let customer_managed = self.db.read(|c| c.query_row("SELECT COUNT(*) FROM projects WHERE dek LIKE 'kms:%'", (), |r| r.get::<_, i64>(0)))?;
        // Issuer keys an emergency rotation pulled: what still trusted them needs to know.
        let pulled: Vec<serde_json::Value> = issuer::pulled(&self.db)?
            .into_iter()
            .map(|(kid, at)| serde_json::json!({ "kid": kid, "pulled_at": at, "detail": format!("roll's issuer key {kid} was pulled: tokens it signed no longer verify, and a cloud trust or verifier that pinned it (not roll's JWKS) needs the new key") }))
            .collect();
        // Projects whose data key rotation got nowhere on their last turn (a customer's key revoked
        // mid-rotation, rows that open with no key): they wait, and never hold back the others.
        let rekey_stuck: Vec<serde_json::Value> = self.rekey_stuck()?.into_iter().map(|(project, s)| serde_json::json!({ "project": project, "why": s.why, "retry_at": s.retry_at })).collect();
        let mut out = serde_json::json!({ "ok": self.keys.is_ok(), "error": self.key_refused, "key": self.key_source, "fips": FIPS, "resealed": resealed, "customer_managed": customer_managed, "rekeying": self.rekeying()?, "rekey_stuck": rekey_stuck, "issuer_pulled": pulled, "links": self.links.kinds().map(|p| p.kind().to_string()).collect::<Vec<_>>(), "syncs": self.syncs.kinds().map(|t| t.kind().to_string()).collect::<Vec<_>>() });
        // Several regions (docs/secrets/multi-region.md): a read region's spool, the home's merges
        // of every region's, and whether they're drained. Absent with one region.
        if let Some(spool) = spool {
            out["region"] = serde_json::json!({ "spool": spool });
        }
        Ok(out)
    }
}

fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("JSON")
}

fn from_json<T: serde::de::DeserializeOwned + Default>(s: &str) -> T {
    serde_json::from_str(s).unwrap_or_default()
}
