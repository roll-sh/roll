//! roll's own accounts and sign-in (docs/accounts.md): invites, one-time codes by email, GitHub
//! and Google, TOTP with recovery codes, and the sessions rolld's gate resolves on every request.
//!
//! - Every piece of state is a row in one `code_sql` database (SQLite under `--home`, or the
//!   system database's `accounts` schema shared by every node), and every read-then-write is one
//!   [`Db::write`] closure: nodes need no leases, and nothing that matters lives on a node.
//! - Tokens and codes are stored only as hashes (email codes as password hashes, since six digits are
//!   easy to guess offline); TOTP seeds are sealed with `ROLL_SECRET_KEY`. None is ever logged.
//! - [`api::router`] serves `/v1/accounts`. [`Accounts::sessions`] is what rolld's gate
//!   (`roll_auth::check`) resolves session cookies with.

pub mod agents;
mod alerts;
pub mod api;
pub mod audit;
pub mod beta;
mod deletion;
pub mod domains;
pub mod ema;
mod email_change;
mod mail;
mod oauth;
pub mod offboarding;
pub mod passkeys;
mod export;
pub mod attestation;
pub mod networks;
mod places;
pub mod policy;
pub mod recovery;
mod reseal;
mod sudo;
pub mod ssh_keys;
pub mod sshsig;
pub mod scim;
pub mod scim_groups;
pub mod sso;
mod twofactor;

use code_sql::{Db, OptionalExtension, Target, params};
use serde::Serialize;
use roll_crypto::sha2::{Digest, Sha256};
use std::sync::Arc;

pub use api::router;
pub use mail::{Mail, MailConfig, Mailer};
pub use oauth::{OAuthApp, Provider, ProviderConfig, VisitGate, Visitor};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS account_deletions (
    user_id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    claimed_at INTEGER,
    done INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS account_offboardings (
    user_id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    claimed_at INTEGER,
    done INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS account_offboarding_hooks (
    user_id TEXT NOT NULL,
    hook TEXT NOT NULL,
    PRIMARY KEY (user_id, hook)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    handle TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    admin INTEGER NOT NULL,
    disabled INTEGER NOT NULL,
    code_owner_id TEXT,
    invited_by TEXT NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS identities (
    provider TEXT NOT NULL,
    subject TEXT NOT NULL,
    user_id TEXT NOT NULL,
    email TEXT NOT NULL,
    login TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (provider, subject)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS identities_user ON identities (user_id);
CREATE INDEX IF NOT EXISTS identities_email ON identities (email);
CREATE UNIQUE INDEX IF NOT EXISTS users_code_owner ON users (code_owner_id);
CREATE TABLE IF NOT EXISTS invites (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    email TEXT NOT NULL,
    admin INTEGER NOT NULL,
    handle TEXT,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at INTEGER,
    used_by TEXT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL,
    level TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    seen_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    user_agent TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS sessions_user ON sessions (user_id);
CREATE TABLE IF NOT EXISTS email_codes (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL,
    user_id TEXT,
    invite_id TEXT,
    code_hash TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS oauth_states (
    state_hash TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    intent TEXT NOT NULL,
    user_id TEXT,
    invite_id TEXT,
    verifier TEXT NOT NULL,
    nonce TEXT NOT NULL,
    browser_hash TEXT NOT NULL,
    return_to TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS totp (
    user_id TEXT PRIMARY KEY,
    seed TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    last_step INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS recovery_codes (
    user_id TEXT NOT NULL,
    code_hash TEXT NOT NULL,
    PRIMARY KEY (user_id, code_hash)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS passkeys (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    credential_id TEXT NOT NULL UNIQUE,
    public_key TEXT NOT NULL,
    sign_count INTEGER NOT NULL,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS ssh_keys (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL UNIQUE,
    public_key TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS ssh_keys_user ON ssh_keys (user_id);
CREATE TABLE IF NOT EXISTS ssh_key_challenges (
    nonce_sha256 TEXT PRIMARY KEY,
    nonce_sha512 TEXT NOT NULL,
    user_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS reset_requests (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    ip TEXT,
    user_agent TEXT,
    created_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    decided_by TEXT,
    decided_at INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sign_in_places (
    user_id TEXT NOT NULL,
    place TEXT NOT NULL,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, place)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS passkey_policy (
    id INTEGER PRIMARY KEY,
    policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS account_policy (
    id INTEGER PRIMARY KEY,
    policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS network_policy (
    id INTEGER PRIMARY KEY,
    policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS domain_policy (
    id INTEGER PRIMARY KEY,
    policy TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS beta_requests (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    name TEXT,
    login TEXT,
    via TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    decided_by TEXT,
    decided_at INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS passkey_challenges (
    id TEXT PRIMARY KEY,
    user_id TEXT,
    purpose TEXT NOT NULL,
    challenge TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS throttle (
    key TEXT PRIMARY KEY,
    n INTEGER NOT NULL,
    since INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS logout_tokens (
    jti_hash TEXT PRIMARY KEY,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sso_connections (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_secret TEXT NOT NULL,
    domains TEXT NOT NULL,
    verified TEXT NOT NULL,
    enforce INTEGER NOT NULL,
    provision INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    challenge TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS email_changes (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    email TEXT NOT NULL,
    code_hash TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scim_tokens (
    connection_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scim_users (
    connection_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    external_id TEXT,
    user_name TEXT,
    PRIMARY KEY (connection_id, user_id)
) WITHOUT ROWID;
";

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;
/// A full session's absolute lifetime.
pub const SESSION_TTL_MS: i64 = 30 * DAY;
/// A full session ends after this long unused.
pub const SESSION_IDLE_MS: i64 = 7 * DAY;
/// A session that owes its second factor.
pub const SECOND_FACTOR_TTL_MS: i64 = 10 * MINUTE;
/// `seen_at` is written at most this often.
const SEEN_EVERY_MS: i64 = 5 * MINUTE;
pub const INVITE_TTL_MS: i64 = 7 * DAY;
pub const CODE_TTL_MS: i64 = 10 * MINUTE;
/// Codes mailed to one address per hour.
const SENDS_PER_HOUR: i64 = 5;
/// Wrong email codes one user (or invite) gets per 15 minutes, across codes.
const CODE_FAILS: i64 = 10;
/// Tries one email code gets.
const CODE_TRIES: i64 = 5;
/// Sign-in mails an hour to addresses with no account and no invite, all together (people
/// joining by their domain): a made-up address costs a mail, so they're few.
const JOIN_MAILS_PER_HOUR: i64 = 60;
/// The same while the beta lets anyone ask to join (`beta.rs`), and how many of them one network
/// (`places::network_of`) may ask for.
const BETA_MAILS_PER_HOUR: i64 = 300;
const BETA_MAILS_PER_NETWORK: i64 = 20;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A 400, with the `code` the dashboard branches on.
    #[error("{0}")]
    BadRequest(String, Option<&'static str>),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String, &'static str),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    /// A 409 with the `code` the dashboard and CLI branch on.
    #[error("{0}")]
    ConflictCode(String, &'static str),
    #[error("{0}")]
    Unavailable(String, &'static str),
    #[error("accounts database: {0}")]
    Db(#[from] code_sql::Error),
    #[error("{0}")]
    Internal(String),
}

impl Error {
    pub(crate) fn bad_code() -> Error {
        Error::BadRequest("the code is wrong or expired".into(), Some("bad_code"))
    }

    pub(crate) fn signed_out() -> Error {
        Error::Unauthorized("sign in first".into())
    }

    /// The `code` a sign-in redirect carries in `?error=`.
    pub(crate) fn redirect_code(&self) -> &'static str {
        match self {
            Error::BadRequest(_, Some(c)) | Error::Forbidden(_, c) | Error::ConflictCode(_, c) => c,
            _ => "provider",
        }
    }
}

/// A secret from the environment. `Debug` never shows it.
#[derive(Clone)]
pub struct Secret(Arc<str>);

impl Secret {
    pub fn new(s: &str) -> Secret {
        Secret(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// An owner roll code has under a name: its id, and whether it's an org's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundOwner {
    pub id: String,
    pub org: bool,
}

/// roll code's owners, from rolld: every user gets a user owner named after their handle.
pub trait Owners: Send + Sync + 'static {
    /// Whether `handle` could be a new owner's name (valid, not reserved, not taken).
    fn available(&self, handle: &str) -> Result<bool, String>;
    /// The owner named `handle` now, if there is one (an invite that claims it, docs/accounts.md
    /// "Claiming an owner").
    fn find(&self, _handle: &str) -> Result<Option<FoundOwner>, String> {
        Ok(None)
    }
    /// A new user owner: its id, or `None` if the name was taken meanwhile.
    fn create(&self, handle: &str, name: &str) -> Result<Option<String>, String>;
    /// Cut owner `owner_id` off (its user was disabled): its tokens and machine links stop now.
    fn suspend(&self, _owner_id: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Where browsers reach the API (`https://api.roll.sh`): OAuth callbacks, and whether the
    /// cookies are `Secure` (`https://`).
    pub api_url: String,
    /// The dashboard (`https://roll.sh`): invite links and where sign-ins land.
    pub web_url: String,
    pub mail: MailConfig,
    pub github: Option<ProviderConfig>,
    pub google: Option<ProviderConfig>,
    /// The deployment key rolld holds (`ROLL_SECRET_KEY`, or a wrapped or sealed one): seals TOTP
    /// seeds and SSO secrets, and its previous and next keys open them too while a rotation runs.
    /// Without it TOTP can't be turned on.
    pub secret_key: Option<roll_keyring::DeploymentKeys>,
    /// The gate checks nothing (a daemon on loopback without `ROLL_ADMIN_TOKEN`): anyone may use
    /// the admin routes, as every other route.
    pub open: bool,
    /// `ROLL_ACCOUNTS_SSO_ALLOW_PRIVATE`: SSO providers on private addresses and plain http
    /// (local development and tests only; never on by itself).
    pub sso_allow_private: bool,
}

impl Config {
    /// The settings from the environment (docs/accounts.md, "Settings").
    pub fn from_env(api_url: &str, web_url: &str, open: bool) -> Config {
        let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let app = |id: &str, secret: &str| Some(OAuthApp { client_id: var(id)?, client_secret: Secret::new(&var(secret)?) });
        let mail = match (var("ROLL_ACCOUNTS_OUTBOX"), var("ROLL_ACCOUNTS_MAIL_FROM")) {
            (Some(dir), _) => MailConfig::Outbox(dir.into()),
            (None, Some(from)) => MailConfig::Ses { from },
            (None, None) => MailConfig::Off,
        };
        Config {
            api_url: api_url.trim_end_matches('/').to_string(),
            web_url: web_url.trim_end_matches('/').to_string(),
            mail,
            github: app("ROLL_ACCOUNTS_GITHUB_CLIENT_ID", "ROLL_ACCOUNTS_GITHUB_CLIENT_SECRET").map(|a| ProviderConfig::new(Provider::Github, a)),
            google: app("ROLL_ACCOUNTS_GOOGLE_CLIENT_ID", "ROLL_ACCOUNTS_GOOGLE_CLIENT_SECRET").map(|a| ProviderConfig::new(Provider::Google, a)),
            // rolld hands it over (it may be wrapped by a key service or come from a sealed start).
            secret_key: None,
            open,
            sso_allow_private: var("ROLL_ACCOUNTS_SSO_ALLOW_PRIVATE").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        }
    }

    fn secure(&self) -> bool {
        self.api_url.starts_with("https://")
    }

    /// The session cookie's name: `__Host-` (no `Domain`, `Secure`, `Path=/`) over HTTPS.
    pub fn session_cookie(&self) -> &'static str {
        if self.secure() { "__Host-roll_session" } else { "roll_session" }
    }

    pub(crate) fn oauth_cookie(&self) -> &'static str {
        if self.secure() { "__Host-roll_oauth" } else { "roll_oauth" }
    }

    /// The browser that asked for a sign-in mail: its link signs that browser in at once.
    pub(crate) fn email_cookie(&self) -> &'static str {
        if self.secure() { "__Host-roll_email" } else { "roll_email" }
    }

    /// A visitor's sign-in's own browser-binding cookie: a visit and a sign-in to roll in two
    /// tabs don't undo each other, and a callback knows a visit before it reads its state.
    pub(crate) fn visit_cookie(&self) -> &'static str {
        if self.secure() { "__Host-roll_visit_oauth" } else { "roll_visit_oauth" }
    }

    pub(crate) fn provider(&self, p: Provider) -> Option<&ProviderConfig> {
        match p {
            Provider::Github => self.github.as_ref(),
            Provider::Google => self.google.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Identity {
    pub provider: String,
    pub login: String,
    pub email: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub handle: String,
    pub name: String,
    pub admin: bool,
    pub disabled: bool,
    pub created_at: i64,
    /// When they last used roll: a sign-in, or a session's use (noted every five minutes).
    /// `None`: not since roll began keeping it.
    pub last_active_at: Option<i64>,
    pub totp: bool,
    /// How many passkeys they have (with `totp`: whether they have a second factor).
    pub passkeys: u32,
    pub identities: Vec<Identity>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionInfo {
    pub id: String,
    pub created_at: i64,
    pub seen_at: i64,
    pub expires_at: i64,
    pub user_agent: String,
    pub current: bool,
    /// How it signed in: `email`, `github`, `google`, `sso` or `passkey` (absent: older sessions).
    pub method: Option<String>,
    /// Whether a passkey was used in it (to sign in, as its second factor, or to confirm it's
    /// you): with `sso`, what phishing-resistant sign-in counts.
    pub passkey: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Invite {
    pub id: String,
    pub email: String,
    pub admin: bool,
    pub handle: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    pub used_by: Option<String>,
    /// Its account holds the existing roll code owner `handle` names instead of getting a new one
    /// (docs/accounts.md, "Claiming an owner").
    pub claims: bool,
}

/// A session just issued: its cookie's token (the only copy) and whether it owes a second
/// factor. `Debug` never shows the token.
pub struct Issued {
    pub token: String,
    pub id: String,
    pub second_factor: bool,
}

impl std::fmt::Debug for Issued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Issued").field("id", &self.id).field("second_factor", &self.second_factor).finish_non_exhaustive()
    }
}

/// A new account: the invite it uses and what we know of the person.
pub(crate) struct NewUser<'a> {
    pub invite_id: &'a str,
    pub email: &'a str,
    /// A handle to try first (a GitHub login).
    pub hint: Option<&'a str>,
    pub name: Option<&'a str>,
    /// `(provider, subject, login)` to link in the same write.
    pub identity: Option<(&'a str, &'a str, &'a str)>,
}

pub struct Accounts {
    db: Db,
    config: Config,
    mailer: Mailer,
    http: reqwest::Client,
    /// SSO providers' URLs are the operator's choice: never a private address, never a redirect.
    sso_http: reqwest::Client,
    /// SSO providers' endpoints and keys (or that they didn't answer), by issuer, with when.
    sso_discovery: std::sync::Mutex<std::collections::HashMap<String, (sso::Discovered, std::time::Instant)>>,
    /// TXT records, for proving SSO domains (DNS over HTTPS; a table in tests).
    txt: std::sync::RwLock<Arc<dyn sso::TxtLookup>>,
    /// Where account events go (rolld: roll-access's audit log); none until it's set.
    audit: std::sync::RwLock<Option<Arc<dyn audit::Audit>>>,
    owners: Option<Arc<dyn Owners>>,
    /// What other products do when an account is deleted (rolld: the workspace removes its
    /// memberships), run after the deletion's write from its outbox row until each succeeds.
    on_deleted: std::sync::RwLock<Vec<deletion::OnDeleted>>,
    /// What other products do when someone loses rights (disabled, no longer an admin, deleted):
    /// rolld ends their leases, shares and sandboxes' copied values, from the outbox.
    on_offboarded: std::sync::RwLock<Vec<(String, offboarding::OnOffboarded)>>,
    /// What other products do when enterprise sign-ins end (rolld: the MCP gateway drops the
    /// tokens they gave); best effort, since those are checked on every use as well.
    on_sso_ended: std::sync::RwLock<Vec<ema::OnSsoEnded>>,
    /// One ID-JAG exchange per session at a time on this node (`ema.rs`).
    sso_grant_locks: std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Sudo mode's window (`sudo::SUDO_MS`; shorter in tests).
    sudo_ms: std::sync::atomic::AtomicI64,
    /// How long a run holds an offboarding without renewing it (`offboarding::CLAIM_MS`).
    offboarding_claim_ms: std::sync::atomic::AtomicI64,
    /// Sign-ins with a provider started by network, on this node ([`Accounts::may_start`]).
    starts: roll_oidc::Window,
    /// When [`Accounts::ssh_failed`] last removed stale SSH throttle rows (unix ms).
    ssh_pruned: std::sync::atomic::AtomicI64,
    /// When unverified SSH keys stop signing in ([`ssh_keys::UNVERIFIED_UNTIL_MS`]).
    ssh_unverified_until: std::sync::atomic::AtomicI64,
    /// Where SCIM's groups are kept (rolld: the workspace); none until it's set, and `/Groups`
    /// stays a SCIM 404 until then.
    directory: std::sync::RwLock<Option<Arc<dyn scim_groups::Directory>>>,
    /// Where visitors' sign-ins go (rolld: roll apps' `access.sso`); none: there are none.
    visit_gate: std::sync::RwLock<Option<Arc<dyn oauth::VisitGate>>>,
    /// Where an agent that signed its person up is let in (rolld: roll-access); none: none can.
    devices: std::sync::RwLock<Option<Arc<dyn agents::Devices>>>,
    /// This node's reseal heartbeat (`reseal.rs`), while accounts runs.
    reseal_heartbeat: std::sync::OnceLock<roll_keyring::reseal::Heartbeat>,
}

impl Accounts {
    /// Open `target` and create the tables if they're missing (every node may do this at once).
    pub async fn open(target: &Target, pg: code_sql::PgOptions, config: Config, owners: Option<Arc<dyn Owners>>) -> anyhow::Result<Accounts> {
        let db = match target {
            Target::Sqlite(path) => Db::open_sqlite(path, code_sql::SqliteOptions { readers: 2, cache_kib: 2 << 10 })?,
            Target::Postgres { url, schema } => Db::connect(url, schema, pg)?,
        };
        Accounts::new(db, config, owners).await
    }

    pub async fn new(db: Db, config: Config, owners: Option<Arc<dyn Owners>>) -> anyhow::Result<Accounts> {
        db.ensure_schema(SCHEMA)?;
        db.ensure_schema(reseal::SCHEMA)?;
        let mailer = Mailer::new(&config.mail).await?;
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).user_agent("roll").build()?;
        // No proxy: a proxy would resolve names itself, past the private-address guard.
        let mut sso = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).user_agent("roll").no_proxy();
        if !config.sso_allow_private {
            sso = sso.dns_resolver(Arc::new(roll_net::PublicOnly));
        }
        let sso_http = sso.build()?;
        // Who disabled an account (`admin`, `scim:<connection>`): SCIM lifts only its own.
        if !db.has_column("users", "disabled_by")? {
            db.add_column("users", "disabled_by", "TEXT")?;
        }
        if !db.has_column("scim_users", "user_name")? {
            db.add_column("scim_users", "user_name", "TEXT")?;
        }
        // A SCIM token found leaked: where, and it no longer opens anything.
        if !db.has_column("scim_tokens", "leaked")? {
            db.add_column("scim_tokens", "leaked", "TEXT")?;
        }
        // A passkey's model, when a verified attestation proved it (hardware keys only).
        if !db.has_column("passkeys", "aaguid")? {
            db.add_column("passkeys", "aaguid", "TEXT")?;
            db.add_column("passkeys", "model", "TEXT")?;
        }
        // Whether a passkey is synced to the person's other devices (its authenticator says so).
        if !db.has_column("passkeys", "synced")? {
            db.add_column("passkeys", "synced", "INTEGER")?;
        }
        // When a session last proved who it is (sudo mode): its sign-in until then.
        if !db.has_column("sessions", "verified_at")? {
            db.add_column("sessions", "verified_at", "INTEGER")?;
        }
        // An SSO connection's session length, and the cap a session of it carries.
        if !db.has_column("sso_connections", "session_hours")? {
            db.add_column("sso_connections", "session_hours", "INTEGER")?;
        }
        // Whether a connection's provider keeps groups over SCIM (members v1.1; off when unset).
        if !db.has_column("sso_connections", "groups")? {
            db.add_column("sso_connections", "groups", "INTEGER")?;
        }
        if !db.has_column("sessions", "cap_ms")? {
            db.add_column("sessions", "cap_ms", "INTEGER")?;
        }
        // Which SSO connection signed a session in, and the provider's session (back-channel logout).
        if !db.has_column("sessions", "sso_sid")? {
            db.add_column("sessions", "sso_connection", "TEXT")?;
            db.add_column("sessions", "sso_sid", "TEXT")?;
        }
        // When a session last used a passkey: phishing-resistant sign-in counts it.
        if !db.has_column("sessions", "passkey_at")? {
            db.add_column("sessions", "passkey_at", "INTEGER")?;
        }
        // A person deleted their own account: the row is a tombstone from then on.
        if !db.has_column("users", "deleted_at")? {
            db.add_column("users", "deleted_at", "INTEGER")?;
        }
        // When each person last used roll (a sign-in, or a session's use): GitHub Enterprise's
        // dormant users. Started from the sessions still open; unknown (null) for the rest.
        if !db.has_column("users", "last_active_at")? {
            db.add_column("users", "last_active_at", "INTEGER")?;
            db.write(|c| c.execute("UPDATE users SET last_active_at = (SELECT MAX(seen_at) FROM sessions WHERE sessions.user_id = users.id)", ()))?;
        }
        // How each session began (`sso`, or not): enforcing SSO ends the others.
        if !db.has_column("sessions", "method")? {
            db.add_column("sessions", "method", "TEXT")?;
        }
        // Enterprise-managed authorization (`ema.rs`): a connection's toggle, and what a sign-in
        // through it keeps, sealed on its session's row (so it ends with the session).
        if !db.has_column("sso_connections", "ema")? {
            db.add_column("sso_connections", "ema", "INTEGER")?;
        }
        if !db.has_column("sessions", "sso_grant")? {
            db.add_column("sessions", "sso_grant", "TEXT")?;
        }
        // A sign-in mail's link (its hash), the browser that asked for it, and where it was going.
        if !db.has_column("email_codes", "link_hash")? {
            db.add_column("email_codes", "link_hash", "TEXT")?;
            db.add_column("email_codes", "browser_hash", "TEXT")?;
            db.add_column("email_codes", "return_to", "TEXT")?;
        }
        // The device request a code lets in, when an agent asked for it (`agents.rs`): it's no
        // browser's sign-in code, and theirs isn't one of these.
        if !db.has_column("email_codes", "device")? {
            db.add_column("email_codes", "device", "TEXT")?;
        }
        // Which run holds an offboarding (renewed while its hooks run).
        if !db.has_column("account_offboardings", "claim")? {
            db.add_column("account_offboardings", "claim", "TEXT")?;
        }
        // Whether an SSH key was added with a signature by its private half (null: before the
        // proof existed).
        if !db.has_column("ssh_keys", "verified")? {
            db.add_column("ssh_keys", "verified", "INTEGER")?;
        }
        // An invite whose account holds an existing roll code owner (its id) instead of a new one.
        if !db.has_column("invites", "claim_owner_id")? {
            db.add_column("invites", "claim_owner_id", "TEXT")?;
        }
        let doh = std::env::var("ROLL_ACCOUNTS_DOH").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| "https://cloudflare-dns.com/dns-query".into());
        let txt: Arc<dyn sso::TxtLookup> = Arc::new(sso::Doh { client: sso_http.clone(), url: doh });
        let accounts = Accounts { db, config, mailer, http, sso_http, sso_discovery: Default::default(), txt: std::sync::RwLock::new(txt), audit: Default::default(), owners, on_deleted: Default::default(), on_offboarded: Default::default(), on_sso_ended: Default::default(), sso_grant_locks: Default::default(), sudo_ms: std::sync::atomic::AtomicI64::new(sudo::SUDO_MS), offboarding_claim_ms: std::sync::atomic::AtomicI64::new(offboarding::CLAIM_MS), starts: Default::default(), ssh_pruned: Default::default(), ssh_unverified_until: std::sync::atomic::AtomicI64::new(ssh_keys::UNVERIFIED_UNTIL_MS), directory: Default::default(), visit_gate: Default::default(), devices: Default::default(), reseal_heartbeat: Default::default() };
        // Every node says which key it seals with, rotating or not.
        if let Some(h) = accounts.start_heartbeat() {
            let _ = accounts.reseal_heartbeat.set(h);
        }
        Ok(accounts)
    }

    /// Where SSO domains' TXT records are read (tests answer from a table).
    pub fn set_txt_lookup(&self, lookup: Arc<dyn sso::TxtLookup>) {
        *self.txt.write().unwrap_or_else(|e| e.into_inner()) = lookup;
    }

    /// Where visitors' sign-ins (`intent: visit`) go once a provider vouches for them.
    pub fn set_visit_gate(&self, gate: Arc<dyn oauth::VisitGate>) {
        *self.visit_gate.write().unwrap_or_else(|e| e.into_inner()) = Some(gate);
    }

    pub(crate) fn visit_gate(&self) -> Option<Arc<dyn oauth::VisitGate>> {
        self.visit_gate.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Where a visitor's browser starts signing in with `provider` for a product's `request`
    /// (`orgs`: GitHub reads their organisations too). None: that provider isn't set up.
    pub fn visit_url(&self, provider: &str, request: &str, orgs: bool) -> Option<String> {
        let q = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
        // An organisation's own SSO: the visitor's email picks the connection (`sso_visit`).
        if provider == "sso" {
            return Some(format!("{}/v1/accounts/sso/visit?r={}", self.config.api_url.trim_end_matches('/'), q(request)));
        }
        let p = Provider::parse(provider)?;
        self.config.provider(p)?;
        Some(format!("{}/v1/accounts/oauth/{}/visit?r={}{}", self.config.api_url.trim_end_matches('/'), p.as_str(), q(request), if orgs { "&orgs=1" } else { "" }))
    }

    /// The values of `host`'s TXT records, as SSO's domains are looked up.
    pub async fn txt(&self, host: &str) -> Vec<String> {
        let lookup = self.txt_lookup();
        lookup.txt(host).await
    }

    pub(crate) fn txt_lookup(&self) -> Arc<dyn sso::TxtLookup> {
        self.txt.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// What rolld's gate resolves session cookies with.
    pub fn sessions(self: &Arc<Self>) -> Arc<dyn roll_auth::Sessions> {
        Arc::new(Resolver(self.clone()))
    }

    // ── sessions ──

    /// The session behind a cookie's token: one read joined with its user, and a write of
    /// `seen_at` at most every few minutes. Nothing is cached.
    pub fn resolve(&self, token: &str) -> Result<Option<roll_auth::Session>> {
        if !token.starts_with("rls_") || token.len() > 100 {
            return Ok(None);
        }
        let hash = sha256_hex(token);
        let now = self.db.now_ms()?;
        let row = self.db.read(|c| {
            c.query_row(
                "SELECT s.id, s.user_id, s.level, s.seen_at, s.expires_at, u.handle, u.admin, u.disabled, u.code_owner_id, s.created_at, u.email, COALESCE(s.verified_at, s.created_at)
                 FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?",
                [hash.as_str()],
                |r| {
                    Ok((
                        (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?),
                        (r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(9)?, r.get::<_, i64>(11)?),
                        (r.get::<_, String>(5)?, r.get::<_, bool>(6)?, r.get::<_, bool>(7)?, r.get::<_, Option<String>>(8)?, r.get::<_, String>(10)?),
                    ))
                },
            )
            .optional()
        })?;
        let Some(((id, user, level), (seen_at, expires_at, created_at, proved_at), (handle, admin, disabled, code_owner, email))) = row else { return Ok(None) };
        // An address outside the allowed domains is as a disabled account while the list stands.
        let disabled = disabled || !self.domain_policy()?.allows(&email);
        let full = level == "full";
        // A company's idle timeout and longest session (its account policy), else roll's week and
        // 30 days. Read on every use: a shorter policy ends sessions already open.
        let policy = self.account_policy()?;
        if disabled || expires_at <= now || (full && (seen_at + policy.idle_ms() <= now || created_at + policy.max_session_ms() <= now)) {
            return Ok(None);
        }
        if !full {
            return Ok(Some(roll_auth::Session::SecondFactor(roll_auth::SecondFactorOwed { user, session: id })));
        }
        if now - seen_at >= SEEN_EVERY_MS {
            self.db.write(|c| {
                c.execute("UPDATE sessions SET seen_at = ? WHERE token_hash = ?", params![now, hash])?;
                c.execute("UPDATE users SET last_active_at = ? WHERE id = ?", params![now, user])
            })?;
        }
        // Sudo mode's window, read with the session (as `fresh_until` in sudo.rs decides it):
        // products that ask for a recent proof (roll secrets' step-up) read it from here.
        let fresh_until = proved_at + self.sudo_ms();
        Ok(Some(roll_auth::Session::Full(roll_auth::SignedIn { user, handle, admin, code_owner, fresh_until, session: id })))
    }

    /// Whether session `id` (`ses_…`, not its token) still signs `user` in, as [`Accounts::resolve`]
    /// would decide for its cookie: full, not expired or idle, its user not disabled. Signing out,
    /// revoking it and disabling the user all end it. Nothing is cached, and nothing is written.
    pub fn session_live(&self, user: &str, id: &str) -> Result<bool> {
        let now = self.db.now_ms()?;
        let row = self.db.read(|c| {
            c.query_row(
                "SELECT s.seen_at, s.expires_at, u.disabled, u.email FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.id = ? AND s.user_id = ? AND s.level = 'full'",
                [id, user],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?, r.get::<_, String>(3)?)),
            )
            .optional()
        })?;
        let Some((seen_at, expires_at, disabled, email)) = row else { return Ok(false) };
        Ok(!disabled && expires_at > now && seen_at + SESSION_IDLE_MS > now && self.domain_policy()?.allows(&email))
    }

    /// A user as they are now, for a token of theirs (roll-access): `None` once disabled or gone.
    /// `user` used roll just now (a token's use): noted at most every five minutes, as a session's is.
    pub fn note_active(&self, user: &str) -> Result<()> {
        let now = self.db.now_ms()?;
        let last = self.db.read(|c| c.query_row("SELECT last_active_at FROM users WHERE id = ?", [user], |r| r.get::<_, Option<i64>>(0)).optional())?.flatten();
        if last.is_none_or(|t| now - t >= SEEN_EVERY_MS) {
            self.db.write(|c| c.execute("UPDATE users SET last_active_at = ? WHERE id = ?", params![now, user]))?;
        }
        Ok(())
    }

    pub fn person(&self, user: &str) -> Result<Option<roll_auth::SignedIn>> {
        let row = self.db.read(|c| {
            c.query_row("SELECT handle, admin, disabled, code_owner_id, email FROM users WHERE id = ?", [user], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?))
            })
            .optional()
        })?;
        // Their tokens stop with their sessions while their address is outside the allowed domains.
        let Some((handle, admin, false, code_owner, email)) = row else { return Ok(None) };
        if !self.domain_policy()?.allows(&email) {
            return Ok(None);
        }
        Ok(Some(roll_auth::SignedIn { user: user.to_string(), handle, admin, code_owner, fresh_until: 0, session: String::new() }))
    }

    /// A new session for `user`: full, or owing a second factor when they have one on. Refused
    /// for a person whose domain's SSO connection enforces it ([`Accounts::issue_sso`] signs them
    /// in).
    /// A session for a person signed in by `method` (`email`, `github`, `google`).
    pub fn issue(&self, user: &str, user_agent: &str, method: &str) -> Result<Issued> {
        self.sso_not_enforced(user)?;
        self.issue_session(user, user_agent, Some(method), false)
    }

    /// A session for a person their company's SSO provider (connection `connection`) just signed
    /// in: no longer than the connection's session length.
    /// `grant`: what a connection doing enterprise-managed authorization keeps (`ema.rs`), sealed
    /// on the session.
    pub(crate) fn issue_sso(&self, user: &str, user_agent: &str, connection: &str, sid: Option<&str>, grant: Option<&ema::SsoGrant>) -> Result<Issued> {
        let cap = self.db.read(|c| c.query_row("SELECT session_hours FROM sso_connections WHERE id = ?", [connection], |r| r.get::<_, Option<i64>>(0)).optional())?.flatten().filter(|h| *h > 0);
        let issued = self.issue_capped(user, user_agent, Some("sso"), false, cap.map(|h| h * 3_600_000))?;
        // Which connection, and the provider's own session: its back-channel logout ends this one.
        self.db.write(|c| c.execute("UPDATE sessions SET sso_connection = ?, sso_sid = ? WHERE id = ?", params![connection, sid, issued.id]))?;
        if let Some(g) = grant {
            self.keep_sso_grant(&issued.id, user, connection, g)?;
        }
        Ok(issued)
    }

    /// A session for a person a passkey signed in on its own: the authenticator verified them
    /// (a PIN or biometric) and holds the key, so it's both factors, as GitHub counts it.
    pub(crate) fn issue_passkey(&self, user: &str, user_agent: &str) -> Result<Issued> {
        self.sso_not_enforced(user)?;
        let issued = self.issue_session(user, user_agent, Some("passkey"), true)?;
        self.mark_passkey(&issued.id)?;
        Ok(issued)
    }

    fn issue_session(&self, user: &str, user_agent: &str, method: Option<&str>, both_factors: bool) -> Result<Issued> {
        self.issue_capped(user, user_agent, method, both_factors, None)
    }

    /// [`Self::issue_session`], its whole session lasting at most `cap_ms` (an SSO connection's
    /// session length), kept on the session so finishing a second factor keeps it.
    fn issue_capped(&self, user: &str, user_agent: &str, method: Option<&str>, both_factors: bool, cap_ms: Option<i64>) -> Result<Issued> {
        // Every way in ends here: an address outside the allowed domains gets no session.
        if let Some(email) = self.db.read(|c| c.query_row("SELECT email FROM users WHERE id = ?", [user], |r| r.get::<_, String>(0)).optional())? {
            self.domain_ok(&email)?;
        }
        self.provision_owner(user);
        let now = self.db.now_ms()?;
        let token = new_token("rls");
        let id = new_id("ses");
        let second_factor = self.db.write(|c| {
            let disabled = c.query_row("SELECT disabled FROM users WHERE id = ?", [user], |r| r.get::<_, bool>(0)).optional()?;
            match disabled {
                None => return Err(Error::NotFound("no such user".into())),
                Some(true) => return Err(Error::Forbidden("this account is disabled".into(), "disabled")),
                Some(false) => {}
            }
            let mfa = !both_factors && c.query_row("SELECT 1 FROM totp WHERE user_id = ? AND enabled = 1", [user], |_| Ok(())).optional()?.is_some();
            let (level, ttl) = if mfa { ("mfa", SECOND_FACTOR_TTL_MS) } else { ("full", cap_ms.map_or(SESSION_TTL_MS, |c| c.min(SESSION_TTL_MS))) };
            // The user's sessions that ended go with each new one: no sweeper needed.
            c.execute("DELETE FROM sessions WHERE user_id = ? AND (expires_at <= ? OR (level = 'full' AND seen_at <= ?))", params![user, now, now - SESSION_IDLE_MS])?;
            c.execute(
                "INSERT INTO sessions (token_hash, id, user_id, level, created_at, seen_at, expires_at, user_agent, method, cap_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![sha256_hex(&token), id, user, level, now, now, now + ttl, user_agent, method, cap_ms],
            )?;
            c.execute("UPDATE users SET last_active_at = ? WHERE id = ?", params![now, user])?;
            Ok(mfa)
        })?;
        Ok(Issued { token, id, second_factor })
    }

    /// The second factor passed: the owing session is replaced by a new, full one.
    pub(crate) fn complete(&self, owed: &roll_auth::SecondFactorOwed, user_agent: &str) -> Result<Issued> {
        // A sign-in that began some other way while SSO was enforced (or before it was) doesn't
        // finish: the provider signs those people in.
        let row = self.db.read(|c| {
            c.query_row("SELECT method, cap_ms, sso_connection, sso_sid, sso_grant FROM sessions WHERE id = ?", [owed.session.as_str()], |r| {
                Ok(((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?), (r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?)))
            })
            .optional()
        })?;
        let ((method, cap_ms), (sso_connection, sso_sid, sso_grant)) = row.unwrap_or(((None, None), (None, None, None)));
        // An SSO connection's session length holds past the second factor too.
        let ttl = cap_ms.map_or(SESSION_TTL_MS, |c| c.min(SESSION_TTL_MS));
        if method.as_deref() != Some("sso") {
            self.sso_not_enforced(&owed.user)?;
        }
        let now = self.db.now_ms()?;
        let token = new_token("rls");
        let id = new_id("ses");
        // What an enterprise sign-in kept is sealed to its session: sealed again for this one.
        let sso_grant = match (&sso_grant, &sso_connection) {
            (Some(g), Some(conn)) => self.reseal_sso_grant(&owed.session, &id, &owed.user, conn, g),
            _ => None,
        };
        self.db.write(|c| {
            let n = c.execute("DELETE FROM sessions WHERE id = ? AND user_id = ? AND level = 'mfa'", [owed.session.as_str(), owed.user.as_str()])?;
            if n == 0 {
                return Err(Error::signed_out());
            }
            c.execute(
                "INSERT INTO sessions (token_hash, id, user_id, level, created_at, seen_at, expires_at, user_agent, method, cap_ms, sso_connection, sso_sid, sso_grant) VALUES (?, ?, ?, 'full', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![sha256_hex(&token), id, owed.user, now, now, now + ttl, user_agent, method, cap_ms, sso_connection, sso_sid, sso_grant],
            )?;
            Ok(())
        })?;
        Ok(Issued { token, id, second_factor: false })
    }

    pub fn sign_out(&self, session: &str) -> Result<()> {
        let sso = self.db.write(|c| {
            let sso: Option<String> = c.query_row("SELECT user_id FROM sessions WHERE id = ? AND sso_grant IS NOT NULL", [session], |r| r.get(0)).optional()?;
            c.execute("DELETE FROM sessions WHERE id = ?", [session])?;
            Ok::<_, Error>(sso)
        })?;
        // An enterprise sign-in ended: what was made from it goes (docs/accounts.md, "Enterprise-managed authorization").
        if let Some(user) = sso {
            self.sso_ended(ema::SsoEnded::Person(user));
        }
        Ok(())
    }

    pub fn sessions_of(&self, user: &str, current: &str) -> Result<Vec<SessionInfo>> {
        let now = self.db.now_ms()?;
        let all = self.db.read(|c| {
            c.query(
                &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE user_id = ? AND level = 'full' AND expires_at > ? ORDER BY created_at DESC, id"),
                params![user, now],
                |r| session_row(r, current),
            )
        })?;
        // As `resolve` sees them: the company's idle timeout and longest session end some early.
        let policy = self.account_policy()?;
        let (max, idle) = (policy.max_session_ms(), policy.idle_ms());
        Ok(all
            .into_iter()
            .filter(|s| s.created_at + max > now && s.seen_at + idle > now)
            .map(|mut s| {
                s.expires_at = s.expires_at.min(s.created_at + max);
                s
            })
            .collect())
    }

    pub(crate) fn session_info(&self, id: &str) -> Result<SessionInfo> {
        let row = self.db.read(|c| {
            c.query_row(&format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?"), [id], |r| session_row(r, id)).optional()
        })?;
        row.ok_or_else(Error::signed_out)
    }

    /// End all of `user`'s sessions but `keep`: how many ended.
    pub fn end_other_sessions(&self, user: &str, keep: &str) -> Result<usize> {
        Ok(self.db.write(|c| c.execute("DELETE FROM sessions WHERE user_id = ? AND id <> ?", [user, keep]))?)
    }

    pub fn revoke_session(&self, user: &str, id: &str) -> Result<()> {
        match self.db.write(|c| c.execute("DELETE FROM sessions WHERE id = ? AND user_id = ?", [id, user]))? {
            0 => Err(Error::NotFound(format!("no session {id}"))),
            _ => {
                self.sso_ended(ema::SsoEnded::Person(user.to_string()));
                Ok(())
            }
        }
    }

    // ── users ──

    /// The account a roll handle names (`usr_…`), if any.
    pub fn user_by_handle(&self, handle: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT id FROM users WHERE handle = ?", [handle], |r| r.get(0)).optional())?)
    }

    /// The enabled account that linked GitHub user `github_id` (GitHub's numeric id, never a login,
    /// which a rename frees for someone else), if any.
    pub fn user_by_github(&self, github_id: u64) -> Result<Option<String>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT u.id FROM identities i JOIN users u ON u.id = i.user_id WHERE i.provider = 'github' AND i.subject = ? AND u.disabled = 0", [github_id.to_string()], |r| r.get(0)).optional()
        })?)
    }

    /// The enabled account that linked a GitHub account whose login (as GitHub last said at a
    /// sign-in) is `login`, compared ignoring ASCII case; none when two accounts claim it. A
    /// login is what a pull request names, and a rename GitHub hasn't told roll of since still
    /// names its old holder: only for addressing mail whose sending checks the person again
    /// (roll previews' failed-preview mail), never for access.
    pub fn user_by_github_login(&self, login: &str) -> Result<Option<String>> {
        let ids: Vec<String> = self.db.read(|c| {
            c.query("SELECT u.id FROM identities i JOIN users u ON u.id = i.user_id WHERE i.provider = 'github' AND LOWER(i.login) = LOWER(?) AND u.disabled = 0", [login], |r| r.get(0))
        })?;
        Ok(match ids.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        })
    }

    pub fn user(&self, id: &str) -> Result<User> {
        self.db.read(|c| load_user(c, id))?.ok_or_else(|| Error::NotFound(format!("no user {id}")))
    }

    /// The roll code owner a user has (its id), if any.
    pub fn code_owner_id(&self, user: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT code_owner_id FROM users WHERE id = ?", [user], |r| r.get::<_, Option<String>>(0)).optional())?.flatten())
    }

    /// The user whose own roll code owner `owner_id` is, if any (whose namespace that owner's
    /// sandboxes bill).
    pub fn user_of_code_owner(&self, owner_id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT id FROM users WHERE code_owner_id = ?", [owner_id], |r| r.get::<_, String>(0)).optional())?)
    }

    /// The roll code owner of the enabled account each of `emails` belongs to, by the address as it
    /// was asked: the account's own, its linked GitHub or Google account's (verified there), or
    /// GitHub's private one (`<id>+<login>@users.noreply.github.com`, by the id: a login can go to
    /// someone else). None where two accounts have it only through a link. It says whose an
    /// address in a commit is, which anyone can write there: never for access.
    pub fn code_owners_by_email(&self, emails: &[String]) -> Result<std::collections::HashMap<String, String>> {
        use std::collections::HashMap;
        let kept: Vec<(&String, String)> = emails.iter().filter_map(|e| Some((e, normalize_email(e).ok().filter(|k| k.is_ascii())?))).collect();
        let mut out = HashMap::new();
        for some in kept.chunks(500) {
            let ids: Vec<(&str, &str)> = some.iter().filter_map(|(_, k)| Some((github_id_of(k)?, k.as_str()))).collect();
            let addresses: Vec<&str> = some.iter().map(|(_, k)| k.as_str()).collect();
            let marks = |n: usize| vec!["?"; n].join(", ");
            let pair = |r: &code_sql::Row<'_>| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
            let (own, linked, github) = self.db.read(|c| {
                let own = c.query(&format!("SELECT email, code_owner_id FROM users WHERE disabled = 0 AND code_owner_id IS NOT NULL AND email IN ({})", marks(addresses.len())), &addresses, pair)?;
                let linked = c.query(
                    &format!(
                        "SELECT i.email, u.code_owner_id FROM identities i JOIN users u ON u.id = i.user_id \
                         WHERE i.provider IN ('github', 'google') AND u.disabled = 0 AND u.code_owner_id IS NOT NULL AND i.email IN ({})",
                        marks(addresses.len())
                    ),
                    &addresses,
                    pair,
                )?;
                let github = match ids.is_empty() {
                    true => Vec::new(),
                    false => c.query(
                        &format!(
                            "SELECT i.subject, u.code_owner_id FROM identities i JOIN users u ON u.id = i.user_id \
                             WHERE i.provider = 'github' AND u.disabled = 0 AND u.code_owner_id IS NOT NULL AND i.subject IN ({})",
                            marks(ids.len())
                        ),
                        ids.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                        pair,
                    )?,
                };
                Ok::<_, code_sql::Error>((own, linked, github))
            })?;
            let mut owners: HashMap<String, Option<String>> = HashMap::new();
            for (email, owner) in linked {
                owners.entry(email).and_modify(|o| if o.as_ref() != Some(&owner) { *o = None }).or_insert(Some(owner.clone()));
            }
            owners.extend(own.into_iter().map(|(email, owner)| (email, Some(owner))));
            let github: HashMap<String, String> = github.into_iter().collect();
            owners.extend(ids.iter().filter_map(|(id, k)| Some((k.to_string(), Some(github.get(*id)?.clone())))));
            out.extend(some.iter().filter_map(|(asked, k)| Some((asked.to_string(), owners.get(k)?.clone()?))));
        }
        Ok(out)
    }

    /// The addresses [`Accounts::code_owners_by_email`] knows the account behind roll code owner
    /// `owner_id` by.
    pub fn emails_of_code_owner(&self, owner_id: &str) -> Result<Vec<String>> {
        let Some(user) = self.user_of_code_owner(owner_id)? else { return Ok(Vec::new()) };
        let (own, linked) = self.db.read(|c| {
            let own = c.query("SELECT email FROM users WHERE id = ?", [user.as_str()], |r| r.get::<_, String>(0))?;
            let linked = c.query("SELECT provider, subject, login, email FROM identities WHERE provider IN ('github', 'google') AND user_id = ?", [user.as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })?;
            Ok::<_, code_sql::Error>((own, linked))
        })?;
        let mut all = own;
        for (provider, subject, login, email) in linked {
            all.push(email);
            if provider == "github" {
                all.push(format!("{subject}+{login}{GITHUB_PRIVATE}"));
            }
        }
        let theirs = self.code_owners_by_email(&all)?;
        all.retain(|e| theirs.get(e).is_some_and(|o| o == owner_id));
        Ok(all)
    }

    /// The handles of the people `ids` name (at most 500), whatever their state.
    pub fn handles(&self, ids: &[String]) -> Result<Vec<(String, String)>> {
        let ids = &ids[..ids.len().min(500)];
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; ids.len()].join(", ");
        Ok(self.db.read(|c| c.query(&format!("SELECT id, handle FROM users WHERE id IN ({marks})"), ids, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))))?)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        let ids = self.db.read(|c| c.query("SELECT id FROM users WHERE deleted_at IS NULL ORDER BY created_at, id", (), |r| r.get::<_, String>(0)))?;
        ids.iter().map(|id| self.user(id)).collect()
    }

    pub fn rename(&self, user: &str, name: &str) -> Result<User> {
        let name = name.trim();
        if !(1..=100).contains(&name.chars().count()) {
            return Err(Error::BadRequest("a name is 1–100 characters".into(), None));
        }
        self.db.write(|c| c.execute("UPDATE users SET name = ? WHERE id = ?", [name, user]))?;
        self.user(user)
    }

    /// An admin's change to a user. Disabling one signs them out everywhere, in the same write.
    pub fn update_user(&self, id: &str, admin: Option<bool>, disabled: Option<bool>) -> Result<User> {
        self.update_user_by(id, admin, disabled, "admin")
    }

    /// As [`Accounts::update_user`], saying who disables (`admin`, or `scim:<connection>`): SCIM
    /// lifts only a disable of its own, never an admin's.
    pub(crate) fn update_user_by(&self, id: &str, admin: Option<bool>, disabled: Option<bool>, by: &str) -> Result<User> {
        let now = self.db.now_ms()?;
        let offboarded = self.db.write(|c| {
            // A deleted account is gone for good: no admin turns it back on.
            let Some(was_admin) = c.query_row("SELECT admin FROM users WHERE id = ? AND deleted_at IS NULL", [id], |r| r.get::<_, bool>(0)).optional()? else {
                return Err(Error::NotFound(format!("no user {id}")));
            };
            if let Some(a) = admin {
                c.execute("UPDATE users SET admin = ? WHERE id = ?", params![a, id])?;
            }
            if let Some(d) = disabled {
                c.execute("UPDATE users SET disabled = ?, disabled_by = ? WHERE id = ?", params![d, d.then_some(by), id])?;
                if d {
                    c.execute("DELETE FROM sessions WHERE user_id = ?", [id])?;
                }
            }
            // Disabled (every time: a retry finishes what a failure left), or no longer an admin:
            // other products end what they handed out on the person's say.
            let offboarded = disabled == Some(true) || (was_admin && admin == Some(false));
            if offboarded {
                offboarding::record(c, id, now)?;
            }
            Ok(offboarded)
        })?;
        if offboarded {
            self.run_offboardings();
        }
        // A session isn't the only way in: the roll code owner's own tokens and machine links
        // go too (another database, so after the write; an admin who sees the error retries).
        if disabled == Some(true)
            && let Some(owners) = &self.owners
            && let Some(owner) = self.db.read(|c| c.query_row("SELECT code_owner_id FROM users WHERE id = ?", [id], |r| r.get::<_, Option<String>>(0)))?
        {
            owners.suspend(&owner).map_err(|e| Error::Internal(format!("the account is disabled, but cutting off its roll code owner failed: {e}")))?;
        }
        self.user(id)
    }

    /// Every session of `user` ended (sign out everywhere): how many.
    pub fn revoke_sessions(&self, user: &str) -> Result<usize> {
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM users WHERE id = ?", [user], |_| Ok(())).optional()?.is_none() {
                return Err(Error::NotFound(format!("no user {user}")));
            }
            Ok(c.execute("DELETE FROM sessions WHERE user_id = ?", [user])?)
        })
    }

    pub fn unlink(&self, user: &str, provider: &str) -> Result<()> {
        match self.db.write(|c| c.execute("DELETE FROM identities WHERE user_id = ? AND provider = ?", [user, provider]))? {
            0 => Err(Error::NotFound(format!("no {provider} identity is linked"))),
            _ => Ok(()),
        }
    }

    /// A user owner in roll code for `user`, if they don't have one yet and roll code runs here.
    /// Failures are logged: the next sign-in tries again.
    fn provision_owner(&self, user: &str) {
        let Some(owners) = &self.owners else { return };
        let row = self.db.read(|c| {
            c.query_row("SELECT handle, name, code_owner_id FROM users WHERE id = ?", [user], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
            })
            .optional()
        });
        let (handle, name) = match row {
            Ok(Some((h, n, None))) => (h, n),
            Ok(_) => return,
            Err(e) => return tracing::warn!(user, error = %e, "accounts: reading a user for their roll code owner"),
        };
        match owners.create(&handle, &name) {
            Ok(Some(owner)) => {
                if let Err(e) = self.db.write(|c| c.execute("UPDATE users SET code_owner_id = ? WHERE id = ? AND code_owner_id IS NULL", [owner.as_str(), user])) {
                    tracing::warn!(user, error = %e, "accounts: recording the roll code owner");
                }
            }
            Ok(None) => tracing::warn!(user, handle, "accounts: the user's handle is taken in roll code; no owner made"),
            Err(e) => tracing::warn!(user, error = %e, "accounts: making the user's roll code owner"),
        }
    }

    /// The first free handle from `hint` (else the email's local part): an owner name, unique
    /// among users and roll code's owners.
    pub(crate) fn pick_handle(&self, hint: Option<&str>, email: &str) -> Result<String> {
        let base = hint.map(slug).filter(|s| !s.is_empty()).unwrap_or_else(|| slug(email.split('@').next().unwrap_or_default()));
        let base = if base.is_empty() { "user".to_string() } else { base };
        for n in 1..=50 {
            let suffix = if n == 1 { String::new() } else { format!("-{n}") };
            let candidate = format!("{}{suffix}", base[..base.len().min(39 - suffix.len())].trim_end_matches('-'));
            let taken = self.db.read(|c| c.query_row("SELECT 1 FROM users WHERE handle = ?", [candidate.as_str()], |_| Ok(())).optional())?.is_some();
            let free = match &self.owners {
                Some(o) => o.available(&candidate).map_err(Error::Internal)?,
                None => true,
            };
            if !taken && free {
                return Ok(candidate);
            }
        }
        Err(Error::Conflict(format!("no free handle like {base}")))
    }

    /// A new user from a valid invite, in one write that uses the invite up. An invite that claims
    /// an owner gives the account that owner, checked again here: still a person's, still named
    /// its handle, and no account holds it (in the same write).
    pub(crate) fn create_user(&self, new: NewUser<'_>) -> Result<String> {
        self.domain_ok(new.email)?;
        let row = self.db.read(|c| {
            c.query_row("SELECT handle, claim_owner_id FROM invites WHERE id = ?", [new.invite_id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))).optional()
        })?;
        let (invite_handle, claim) = row.unwrap_or((None, None));
        let handle = match (&claim, &invite_handle) {
            (Some(owner), Some(h)) => {
                self.claimable(h)?.filter(|o| o == owner).ok_or_else(|| Error::ConflictCode(format!("the roll code owner {h} changed since the invite was made: make a new one"), "owner_changed"))?;
                h.clone()
            }
            _ => self.pick_handle(invite_handle.as_deref().or(new.hint), new.email)?,
        };
        let id = new_id("usr");
        let now = self.db.now_ms()?;
        let name: String = new.name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&handle).chars().take(100).collect();
        self.db.write(|c| {
            let invite = c
                .query_row("SELECT email, admin, created_by, used_at, expires_at FROM invites WHERE id = ?", [new.invite_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, i64>(4)?))
                })
                .optional()?;
            let Some((email, admin, by, None, _)) = invite.filter(|i| i.4 > now) else {
                return Err(Error::BadRequest("the invite is used, revoked or expired".into(), Some("invite_invalid")));
            };
            if email != new.email {
                return Err(Error::BadRequest("the invite is for another email address".into(), Some("invite_email")));
            }
            if let Some(owner) = &claim {
                held_check(c, owner, &handle)?;
            }
            if c.query_row("SELECT 1 FROM users WHERE email = ? OR handle = ?", [email.as_str(), handle.as_str()], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("an account has this email or handle; try again".into()));
            }
            c.execute(
                "INSERT INTO users (id, email, handle, name, admin, disabled, code_owner_id, invited_by, created_at) VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?)",
                params![id, email, handle, name, admin, claim, by, now],
            )?;
            c.execute("UPDATE invites SET used_at = ?, used_by = ? WHERE id = ?", params![now, id, new.invite_id])?;
            beta::joined(c, &email)?;
            if let Some((provider, subject, login)) = new.identity {
                c.execute(
                    "INSERT INTO identities (provider, subject, user_id, email, login, created_at) VALUES (?, ?, ?, ?, ?, ?)",
                    params![provider, subject, id, email, login, now],
                )?;
            }
            Ok(())
        })?;
        match &claim {
            Some(owner) => tracing::info!(user = %id, owner = %owner, "accounts: user created from an invite, holding an existing roll code owner"),
            None => tracing::info!(user = %id, "accounts: user created from an invite"),
        }
        Ok(id)
    }

    /// The roll code owner `handle` names, when an invite may claim it: `Some(id)` for a person's
    /// owner no account holds; `None` when there's no such owner (or roll code doesn't run here);
    /// a 409 for an org's (`owner_org`), or one an account holds (`owner_held`, or
    /// `owner_suspended` when that account is off or deleted).
    pub(crate) fn claimable(&self, handle: &str) -> Result<Option<String>> {
        let Some(owners) = &self.owners else { return Ok(None) };
        let Some(found) = owners.find(handle).map_err(Error::Internal)? else { return Ok(None) };
        if found.org {
            return Err(Error::ConflictCode(format!("{handle} is a team's owner: an invite claims only a person's"), "owner_org"));
        }
        self.db.read(|c| held_check(c, &found.id, handle))?;
        Ok(Some(found.id))
    }

    /// Whose account `user`'s invite gave them an existing roll code owner: `(owner id, handle)`.
    pub(crate) fn claimed_owner(&self, user: &str) -> Result<Option<(String, String)>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT claim_owner_id, handle FROM invites WHERE used_by = ? AND claim_owner_id IS NOT NULL", [user], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional()
        })?)
    }

    /// A new account for a person an SSO connection vouched for (its sign-in with `provision`, or
    /// its SCIM), one who joined by their address's domain (`by` `domain`), or one an admin let into
    /// the beta (`beta`): never an admin, invited by `by`, linked to `identity` (`(provider,
    /// subject, login)`) when there is one. `hint`: a handle to try first (a GitHub login).
    pub(crate) fn provision_user(&self, email: &str, name: Option<&str>, identity: Option<(&str, &str, &str)>, by: &str, hint: Option<&str>) -> Result<String> {
        self.domain_ok(email)?;
        let handle = self.pick_handle(hint, email)?;
        let id = new_id("usr");
        let now = self.db.now_ms()?;
        let name: String = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&handle).chars().take(100).collect();
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM users WHERE email = ? OR handle = ?", [email, handle.as_str()], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("an account has this email or handle; try again".into()));
            }
            c.execute(
                "INSERT INTO users (id, email, handle, name, admin, disabled, code_owner_id, invited_by, created_at) VALUES (?, ?, ?, ?, 0, 0, NULL, ?, ?)",
                params![id, email, handle, name, by, now],
            )?;
            beta::joined(c, email)?;
            if let Some((provider, subject, login)) = identity {
                c.execute("INSERT INTO identities (provider, subject, user_id, email, login, created_at) VALUES (?, ?, ?, ?, ?, ?)", params![provider, subject, id, email, login, now])?;
            }
            Ok(())
        })?;
        tracing::info!(user = %id, by = %by, "accounts: user provisioned");
        Ok(id)
    }

    // ── invites ──

    /// A new invite for `email`: it, its token (the only copy) and its link. A `handle` naming a
    /// person's roll code owner that no account holds makes it claim that owner ([`Invite::claims`]):
    /// only the admin routes call this.
    pub fn invite(&self, by: &str, email: &str, admin: bool, handle: Option<&str>) -> Result<(Invite, String, String)> {
        let email = normalize_email(email)?;
        self.domain_ok_naming(&email)?;
        let handle = match handle.map(str::trim).filter(|h| !h.is_empty()) {
            Some(h) if slug(h) == h => Some(h.to_string()),
            Some(_) => return Err(Error::BadRequest("a handle is 1–39 characters of a-z, 0-9 and single hyphens".into(), None)),
            None => None,
        };
        let claim = match &handle {
            Some(h) => self.claimable(h)?,
            None => None,
        };
        let token = new_token("rli");
        let now = self.db.now_ms()?;
        let invite = Invite {
            id: new_id("inv"),
            email: email.clone(),
            admin,
            handle,
            created_by: by.to_string(),
            created_at: now,
            expires_at: now + INVITE_TTL_MS,
            used_at: None,
            used_by: None,
            claims: claim.is_some(),
        };
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM users WHERE email = ?", [email.as_str()], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict(format!("an account has {email}")));
            }
            if let (Some(owner), Some(h)) = (&claim, &invite.handle) {
                held_check(c, owner, h)?;
            }
            c.execute(
                "INSERT INTO invites (id, token_hash, email, admin, handle, created_by, created_at, expires_at, claim_owner_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![invite.id, sha256_hex(&token), invite.email, invite.admin, invite.handle, invite.created_by, invite.created_at, invite.expires_at, claim],
            )?;
            Ok(())
        })?;
        let url = format!("{}/signin?invite={token}", self.config.web_url);
        Ok((invite, token, url))
    }

    pub fn invites(&self) -> Result<Vec<Invite>> {
        Ok(self.db.read(|c| c.query("SELECT id, email, admin, handle, created_by, created_at, expires_at, used_at, used_by, claim_owner_id IS NOT NULL FROM invites ORDER BY created_at DESC, id", (), invite_row))?)
    }

    /// A fresh link for unused invite `id`, valid another 7 days; the old link stops at once (its
    /// hash is replaced in the same write).
    pub fn resend_invite(&self, id: &str) -> Result<(Invite, String, String)> {
        if let Some(email) = self.db.read(|c| c.query_row("SELECT email FROM invites WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional())? {
            self.domain_ok_naming(&email)?;
        }
        let token = new_token("rli");
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let used = c.query_row("SELECT used_at FROM invites WHERE id = ?", [id], |r| r.get::<_, Option<i64>>(0)).optional()?;
            match used {
                None => Err(Error::NotFound(format!("no invite {id}"))),
                Some(Some(_)) => Err(Error::Conflict("the invite is used".into())),
                Some(None) => {
                    let email: String = c.query_row("SELECT email FROM invites WHERE id = ?", [id], |r| r.get(0))?;
                    if c.query_row("SELECT 1 FROM users WHERE email = ?", [email.as_str()], |_| Ok(())).optional()?.is_some() {
                        return Err(Error::Conflict(format!("an account has {email}")));
                    }
                    c.execute("UPDATE invites SET token_hash = ?, expires_at = ? WHERE id = ? AND used_at IS NULL", params![sha256_hex(&token), now + INVITE_TTL_MS, id])?;
                    // Sign-ins already started with the old link stop too: they hold the invite's id.
                    c.execute("DELETE FROM email_codes WHERE invite_id = ?", [id])?;
                    c.execute("DELETE FROM oauth_states WHERE invite_id = ?", [id])?;
                    Ok(())
                }
            }
        })?;
        let invite = self.invites()?.into_iter().find(|i| i.id == id).ok_or_else(|| Error::NotFound(format!("no invite {id}")))?;
        let url = format!("{}/signin?invite={token}", self.config.web_url);
        Ok((invite, token, url))
    }

    pub fn revoke_invite(&self, id: &str) -> Result<()> {
        self.db.write(|c| {
            let used = c.query_row("SELECT used_at FROM invites WHERE id = ?", [id], |r| r.get::<_, Option<i64>>(0)).optional()?;
            match used {
                None => Err(Error::NotFound(format!("no invite {id}"))),
                Some(Some(_)) => Err(Error::Conflict("the invite is used".into())),
                Some(None) => {
                    c.execute("DELETE FROM invites WHERE id = ?", [id])?;
                    Ok(())
                }
            }
        })
    }

    /// The valid (unused, unexpired) invite a token stands for: its id, email and expiry.
    pub(crate) fn valid_invite(&self, token: &str) -> Result<Option<(String, String, i64)>> {
        let now = self.db.now_ms()?;
        let row = self.db.read(|c| {
            c.query_row("SELECT id, email, expires_at, used_at FROM invites WHERE token_hash = ?", [sha256_hex(token.trim()).as_str()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?))
            })
            .optional()
        })?;
        Ok(row.filter(|r| r.3.is_none() && r.2 > now).map(|(id, email, expires, _)| (id, email, expires)))
    }

    /// The newest valid invite for `email`, if an admin added that address: proving the address
    /// (a mail that reached it, a provider that verified it) is what an invite asks, so its
    /// person needn't open the invite's own link first.
    pub(crate) fn invite_for(&self, email: &str) -> Result<Option<String>> {
        let now = self.db.now_ms()?;
        Ok(self.db.read(|c| {
            c.query_row("SELECT id FROM invites WHERE email = ? AND used_at IS NULL AND expires_at > ? ORDER BY created_at DESC, id LIMIT 1", params![email, now], |r| r.get::<_, String>(0)).optional()
        })?)
    }

    pub fn peek_invite(&self, token: &str) -> Result<(String, i64)> {
        self.valid_invite(token)?.map(|(_, email, expires)| (email, expires)).ok_or_else(|| Error::NotFound("no such invite (used, revoked or expired?)".into()))
    }

    // ── throttles: durable, and only for things that exist ──

    /// Count one attempt at `key` and say whether it's within `max` per `window_ms`. Counting
    /// and checking are one write, so attempts made in parallel (on any node) can't all slip in
    /// under the limit before any of them is counted.
    pub(crate) fn attempt(&self, key: &str, max: i64, window_ms: i64) -> Result<bool> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let row = c.query_row("SELECT n, since FROM throttle WHERE key = ?", [key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).optional()?;
            let (n, since) = match row {
                Some((n, since)) if now - since < window_ms => (n + 1, since),
                _ => (1, now),
            };
            c.execute("INSERT INTO throttle (key, n, since) VALUES (?, ?, ?) ON CONFLICT (key) DO UPDATE SET n = excluded.n, since = excluded.since", params![key, n, since])?;
            Ok(n <= max)
        })
    }

    pub(crate) fn forget(&self, key: &str) -> Result<()> {
        if self.db.read(|c| c.query_row("SELECT 1 FROM throttle WHERE key = ?", [key], |_| Ok(())).optional())?.is_some() {
            self.db.write(|c| c.execute("DELETE FROM throttle WHERE key = ?", [key]))?;
        }
        Ok(())
    }

    // ── email sign-in: a link and a code in one mail ──

    /// Start email sign-in `challenge`: the mail to send (a link and a code, either of which
    /// signs in) if the address has an account, an admin added it (`invite`'s token, or an invite
    /// waiting for that address), or its domain lets people join, and it hasn't had too many
    /// lately. The caller answers before running this, so neither the answer nor its timing says
    /// which it was. `browser` is the asking browser's binding cookie (kept as its hash): the link
    /// signs that browser in at once, and asks any other first. `return_to` is where the link lands.
    pub fn email_start(&self, challenge: &str, email: &str, invite: Option<&str>, browser: Option<&str>, return_to: Option<&str>) -> Result<Option<Mail>> {
        self.email_start_from(challenge, email, invite, browser, return_to, None)
    }

    /// [`Self::email_start`], asked for from `ip`: someone new asking to join the beta is counted
    /// against their network.
    pub(crate) fn email_start_from(&self, challenge: &str, email: &str, invite: Option<&str>, browser: Option<&str>, return_to: Option<&str>, ip: Option<std::net::IpAddr>) -> Result<Option<Mail>> {
        self.email_challenge(challenge, email, invite, Some((browser, return_to)), ip)
    }

    /// A code alone, to a person's own address, to confirm it's them (sudo mode): no link, since
    /// nothing is signing in.
    pub(crate) fn email_code(&self, challenge: &str, email: &str) -> Result<Option<Mail>> {
        self.email_challenge(challenge, email, None, None, None)
    }

    /// Whether a mail may go to someone new at `email` now: `None` when nothing lets that address
    /// in or too many went out lately, else whether they're asking to join the beta. Nobody added
    /// them (their domain alone lets them in, or the beta takes anyone's name), so made-up addresses
    /// cost mails: few an hour go out, and the counters such addresses leave are swept.
    pub(crate) fn newcomer(&self, email: &str, policy: &domains::DomainPolicy, ip: Option<std::net::IpAddr>) -> Result<Option<bool>> {
        if !policy.joins(email) && !policy.beta {
            return Ok(None);
        }
        let hour_ago = self.db.now_ms()? - 60 * MINUTE;
        self.db.write(|c| c.execute("DELETE FROM throttle WHERE (key LIKE 'send:%' OR key LIKE 'beta-from:%') AND since <= ?", [hour_ago]))?;
        if policy.joins(email) {
            return Ok(self.attempt("join-mails", JOIN_MAILS_PER_HOUR, 60 * MINUTE)?.then_some(false));
        }
        if self.beta_approved(email)? {
            // An admin let this address in: it's as good as an invite.
            return Ok(Some(false));
        }
        let from = ip.map(places::network_of);
        // The network first: one that's past its own share uses up nobody else's.
        let within = from.map_or(Ok(true), |n| self.attempt(&format!("beta-from:{n}"), BETA_MAILS_PER_NETWORK, 60 * MINUTE))? && self.attempt("beta-mails", BETA_MAILS_PER_HOUR, 60 * MINUTE)?;
        Ok(within.then_some(true))
    }

    /// `link`: the mail carries a sign-in link too, for the browser and the way back given.
    fn email_challenge(&self, challenge: &str, email: &str, invite: Option<&str>, link: Option<(Option<&str>, Option<&str>)>, ip: Option<std::net::IpAddr>) -> Result<Option<Mail>> {
        let email = normalize_email(email)?;
        let policy = self.domain_policy()?;
        if !policy.allows(&email) {
            return Ok(None);
        }
        let user = self.db.read(|c| c.query_row("SELECT id, disabled FROM users WHERE email = ?", [email.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?))).optional())?;
        // Someone new asking to join the beta: their mail says so.
        let mut asking = false;
        let (user_id, invite_id) = match (user, invite.map(str::trim).filter(|t| !t.is_empty())) {
            (Some((_, true)), _) => return Ok(None),
            (Some((u, false)), _) => (Some(u), None),
            (None, Some(token)) => match self.valid_invite(token)? {
                Some((inv, inv_email, _)) if inv_email == email => (None, Some(inv)),
                _ => return Ok(None),
            },
            (None, None) => match self.invite_for(&email)? {
                Some(inv) => (None, Some(inv)),
                None => match self.newcomer(&email, &policy, ip)? {
                    Some(new) => {
                        asking = new;
                        (None, None)
                    }
                    None => return Ok(None),
                },
            },
        };
        if !self.attempt(&format!("send:{email}"), SENDS_PER_HOUR, 60 * MINUTE)? {
            return Ok(None);
        }
        let code = zeroize::Zeroizing::new(six_digits());
        let hash = twofactor::hash_code(&code)?;
        let token = link.map(|_| zeroize::Zeroizing::new(new_token("rll")));
        let (browser, return_to) = link.unwrap_or_default();
        let return_to = return_to.map(|r| oauth::safe_return(Some(r), "/dashboard"));
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            // Codes that expired go with each new one.
            c.execute("DELETE FROM email_codes WHERE expires_at <= ?", [now])?;
            c.execute(
                "INSERT INTO email_codes (id, email, user_id, invite_id, code_hash, attempts, created_at, expires_at, link_hash, browser_hash, return_to) VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?)",
                params![challenge, email, user_id, invite_id, hash, now, now + CODE_TTL_MS, token.as_ref().map(|t| sha256_hex(t)), browser.map(sha256_hex), return_to],
            )
        })?;
        let foot = "Both work once, for the next 10 minutes. If you didn't ask to sign in, ignore this mail: nobody gets in without it.";
        let (text, html) = match &token {
            Some(t) => {
                let url = zeroize::Zeroizing::new(format!("{}/signin?link={}", self.config.web_url, **t));
                let (heading, does, lead, foot) = if asking {
                    ("Join the roll beta", "Confirm your address", format!("Press the button to confirm {email} and get on the list."), "Both work once, for the next 10 minutes. If you didn't ask to join roll, ignore this mail: nothing happens without it.")
                } else {
                    ("Sign in to roll", "Sign in to roll", format!("Press the button to sign in as {email}."), foot)
                };
                let text = format!("{does} with this link:\n\n{}\n\nOr enter this code where you asked for it: {}\n\n{foot}\n", *url, *code);
                let html = mail::page(&mail::Page { web: &self.config.web_url, heading, lead: &lead, button: Some((does, url.as_str())), code: Some((code.as_str(), "Or enter this code where you asked for it:")), foot });
                (text, Some(html))
            }
            None => {
                let foot = "It works once, for the next 10 minutes. If you didn't ask for it, ignore this mail.";
                let html = mail::page(&mail::Page { web: &self.config.web_url, heading: "Confirm it's you", lead: "Your roll account asks for a code before this change goes through.", button: None, code: Some((code.as_str(), "Enter it where you asked for it:")), foot });
                (format!("Your roll code is {}.\n\n{foot}\n", *code), Some(html))
            }
        };
        let subject = if asking { format!("{} is your code to join the roll beta", *code) } else { format!("{} is your roll sign-in code", *code) };
        Ok(Some(Mail { to: email, subject, text, html }))
    }

    /// Whose account an email code was sent to (`None`: a sign-up's, or no such code): a wrong
    /// code for it goes in that person's security log.
    pub(crate) fn code_owner(&self, challenge: &str) -> Option<String> {
        self.db.read(|c| c.query_row("SELECT user_id FROM email_codes WHERE id = ?", [challenge], |r| r.get::<_, Option<String>>(0)).optional()).ok().flatten().flatten()
    }

    /// Check a challenge's code: the person it signs in, and how their account was made if it
    /// was made now (`invite`: an admin added them; `joined`: their domain let them in; `beta`: an
    /// admin let them into the beta).
    pub fn email_verify(&self, challenge: &str, code: &str) -> Result<(String, Option<&'static str>)> {
        let p = self.spend_code(challenge, code, false)?;
        self.proved_address(&p.email, p.user, p.invite)
    }

    /// Check a challenge's code and use it up: what it proved. `agent`: a code an agent asked for
    /// (`agents.rs`), or one a browser did; neither works as the other.
    pub(crate) fn spend_code(&self, challenge: &str, code: &str, agent: bool) -> Result<Proved> {
        let whose = if agent { "device IS NOT NULL" } else { "device IS NULL" };
        let now = self.db.now_ms()?;
        // A try is used up before the code is checked, in one write: guesses sent in parallel
        // can't share one.
        let row = self.db.write(|c| {
            if c.execute(&format!("UPDATE email_codes SET attempts = attempts + 1 WHERE id = ? AND attempts < ? AND expires_at > ? AND {whose}"), params![challenge, CODE_TRIES, now])? == 0 {
                return Ok(None);
            }
            c.query_row("SELECT email, user_id, invite_id, code_hash, device FROM email_codes WHERE id = ?", [challenge], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
            })
            .optional()
        });
        let Some((email, user, invite, hash, device)) = row.known()?.flatten() else { return Err(Error::bad_code()) };
        // Counted against the person, the invite, or (someone joining by their domain) the
        // challenge itself: each exists.
        let key = format!("code:{}", user.as_deref().or(invite.as_deref()).unwrap_or(challenge));
        if !self.attempt(&key, CODE_FAILS, 15 * MINUTE)? || !twofactor::verify_code(code.trim(), &hash) {
            return Err(Error::bad_code());
        }
        // Single use: whoever deletes it signs in.
        if self.db.write(|c| c.execute("DELETE FROM email_codes WHERE id = ?", [challenge]))? == 0 {
            return Err(Error::bad_code());
        }
        self.forget(&key)?;
        Ok(Proved { email, user, invite, device })
    }

    /// Open a sign-in mail's link. In the browser that asked for the mail (`browser`: its binding
    /// cookie) it signs in at once. In any other it first answers whose sign-in it is and uses
    /// nothing up, and signs in once that person says so (`confirm`): a link someone else sent
    /// never signs a browser in to their account unseen, and a mail scanner that opens links
    /// doesn't spend it. The link is 256 random bits, so a wrong one isn't counted.
    pub fn email_link(&self, link: &str, browser: Option<&str>, confirm: bool) -> Result<LinkOpened> {
        let bad = || Error::BadRequest("that link was used or ran out: ask for a new one".into(), Some("bad_link"));
        let link = link.trim();
        if !link.starts_with("rll_") || link.len() > 100 {
            return Err(bad());
        }
        let hash = sha256_hex(link);
        let now = self.db.now_ms()?;
        let row = self.db.read(|c| {
            c.query_row("SELECT id, email, user_id, invite_id, browser_hash, return_to FROM email_codes WHERE link_hash = ? AND expires_at > ?", params![hash, now], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?))
            })
            .optional()
        })?;
        let Some((challenge, email, user, invite, asked_from, return_to)) = row else { return Err(bad()) };
        let same_browser = match (browser, asked_from) {
            (Some(b), Some(a)) => roll_auth::constant_eq(sha256_hex(b).as_bytes(), a.as_bytes()),
            _ => false,
        };
        if !same_browser && !confirm {
            return Ok(LinkOpened::Confirm { email });
        }
        // Single use, and the code goes with it: whoever deletes the row signs in.
        if self.db.write(|c| c.execute("DELETE FROM email_codes WHERE id = ? AND link_hash = ?", [challenge.as_str(), hash.as_str()]))? == 0 {
            return Err(bad());
        }
        let (user, made) = self.proved_address(&email, user, invite)?;
        Ok(LinkOpened::SignedIn { user, made, return_to: return_to.unwrap_or_else(|| "/dashboard".into()) })
    }

    /// `email` just proved itself (its code or link came back): the account it signs in, made now
    /// from the invite waiting for it, because its domain lets people join, or because an admin let
    /// it into the beta (`Err` `beta_requested`: it's on the list instead).
    fn proved_address(&self, email: &str, user: Option<String>, invite: Option<String>) -> Result<(String, Option<&'static str>)> {
        match (user, invite) {
            (Some(u), _) => Ok((u, None)),
            (None, Some(inv)) => self.create_user(NewUser { invite_id: &inv, email, hint: None, name: None, identity: None }).map(|u| (u, Some("invite"))),
            // Asked again now: the policy may have closed since the mail went out.
            (None, None) => match self.domain_policy()? {
                p if p.joins(email) => self.provision_user(email, None, None, "domain", None).map(|u| (u, Some("joined"))),
                p if p.beta => self.beta_join(email, None, None).map(|u| (u, Some("beta"))),
                _ => Err(Error::bad_code()),
            },
        }
    }
}

/// What a code that came back proved: the address, and whose or which invite's it was.
pub(crate) struct Proved {
    pub email: String,
    pub user: Option<String>,
    pub invite: Option<String>,
    /// The device request it lets in, for an agent's.
    pub device: Option<String>,
}

/// What opening a sign-in mail's link came to.
#[derive(Debug)]
pub enum LinkOpened {
    /// Another browser than the one that asked: whose sign-in it is, to confirm first.
    Confirm { email: String },
    /// Signed in: the person, how their account was made if just now, and where they were going.
    SignedIn { user: String, made: Option<&'static str>, return_to: String },
}

/// The session resolver rolld's gate holds.
struct Resolver(Arc<Accounts>);

impl roll_auth::Sessions for Resolver {
    fn cookie(&self) -> &str {
        self.0.config.session_cookie()
    }

    fn replica(&self) -> bool {
        self.0.db.is_read_only()
    }

    fn resolve<'a>(&'a self, token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
        let accounts = self.0.clone();
        let token = zeroize::Zeroizing::new(token.to_string());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.resolve(&token).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        let (accounts, user) = (self.0.clone(), user.to_string());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.person(&user).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn person_now(&self, user: &str) -> Result<Option<roll_auth::SignedIn>, String> {
        self.0.person(user).map_err(|e| e.to_string())
    }

    fn used(&self, user: &str) {
        if let Err(e) = self.0.note_active(user) {
            tracing::warn!(error = %e, "accounts: noting a person's activity");
        }
    }

    fn handles(&self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        self.0.handles(ids).map_err(|e| e.to_string())
    }

    fn sso_trust<'a>(&'a self, id: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SsoTrust>, String>> {
        let (accounts, id) = (self.0.clone(), id.to_string());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let all = accounts.sso_connections().map_err(|e| e.to_string())?;
                Ok(all.into_iter().find(|c| c.id == id).map(|c| roll_auth::SsoTrust { name: c.name, issuer: c.issuer, verified: c.verified }))
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn fresh<'a>(&'a self, user: &'a str, session: &'a str) -> roll_auth::BoxFuture<'a, Result<bool, String>> {
        let (accounts, user, session) = (self.0.clone(), user.to_string(), session.to_string());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || accounts.fresh_for(&user, &session).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())?
        })
    }

    fn fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str) -> roll_auth::BoxFuture<'a, Result<roll_auth::FreshFactor, String>> {
        let (accounts, user, binding) = (self.0.clone(), user.to_string(), binding.to_string());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.fresh_factor(&user, &binding).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn check_fresh_factor<'a>(&'a self, user: &'a str, binding: &'a str, proof: &'a roll_auth::FactorProof) -> roll_auth::BoxFuture<'a, Result<Result<roll_auth::Factor, String>, String>> {
        let (accounts, user, binding, proof) = (self.0.clone(), user.to_string(), binding.to_string(), proof.clone());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.check_fresh_factor(&user, &binding, &proof).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn missing<'a>(&'a self, user: &'a str, session: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Missing>, String>> {
        let (accounts, user, session) = (self.0.clone(), user.to_string(), session.to_string());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.missing(&user, &session).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn acting_lacks<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Missing>, String>> {
        let (accounts, user) = (self.0.clone(), user.to_string());
        Box::pin(async move { tokio::task::spawn_blocking(move || accounts.acting_lacks(&user).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())? })
    }

    fn network_ok<'a>(&'a self, _user: &'a str, ip: Option<std::net::IpAddr>) -> roll_auth::BoxFuture<'a, Result<bool, String>> {
        let accounts = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || accounts.network_policy().map(|p| p.allows(ip)).map_err(|e| e.to_string())).await.map_err(|e| e.to_string())?
        })
    }

    fn person_by_email<'a>(&'a self, email: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        // As addresses are kept (ASCII, lower-cased): a look-alike letter never folds into one.
        let (accounts, email) = (self.0.clone(), normalize_email(email).ok().filter(|e| e.is_ascii()));
        Box::pin(async move {
            let Some(email) = email else { return Ok(None) };
            tokio::task::spawn_blocking(move || {
                let id: Option<String> = accounts.db.read(|c| c.query_row("SELECT id FROM users WHERE email = ?", [email.as_str()], |r| r.get(0)).optional()).map_err(|e| e.to_string())?;
                match id {
                    Some(id) => accounts.person(&id).map_err(|e| e.to_string()),
                    None => Ok(None),
                }
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn tell<'a>(&'a self, user: &'a str, subject: &'a str, text: &'a str) -> roll_auth::BoxFuture<'a, Result<(), String>> {
        let (accounts, id) = (self.0.clone(), user.to_string());
        Box::pin(async move {
            if !accounts.mail_on() {
                return Ok(());
            }
            let found = tokio::task::spawn_blocking({
                let accounts = accounts.clone();
                move || accounts.db.read(|c| load_user(c, &id)).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            let Some(user) = found.filter(|u| !u.disabled) else { return Ok(()) };
            accounts.mailer.send(&Mail { html: None, to: user.email, subject: subject.to_string(), text: text.to_string() }).await.map_err(|e| e.to_string())
        })
    }

    fn admins(&self) -> roll_auth::BoxFuture<'_, Result<Vec<String>, String>> {
        let accounts = self.0.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || accounts.db.read(|c| c.query("SELECT id FROM users WHERE admin = 1 AND disabled = 0 ORDER BY created_at LIMIT 50", (), |r| r.get::<_, String>(0))).map_err(|e| e.to_string()))
                .await
                .map_err(|e| e.to_string())?
        })
    }
}

/// A session as people see it: [`SessionInfo`]'s columns, in [`session_row`]'s order.
const SESSION_COLUMNS: &str = "id, created_at, seen_at, expires_at, user_agent, method, passkey_at";

fn session_row(r: &code_sql::Row<'_>, current: &str) -> code_sql::Result<SessionInfo> {
    let id: String = r.get(0)?;
    Ok(SessionInfo {
        current: id == current,
        id,
        created_at: r.get(1)?,
        seen_at: r.get(2)?,
        expires_at: r.get(3)?,
        user_agent: r.get(4)?,
        // An SSO session's method names its connection (`sso`); others say how they began.
        method: r.get(5)?,
        passkey: r.get::<_, Option<i64>>(6)?.is_some(),
    })
}

fn load_user(c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<Option<User>> {
    let user = c
        .query_row("SELECT id, email, handle, name, admin, disabled, created_at, last_active_at FROM users WHERE id = ?", [id], |r| {
            Ok(User {
                id: r.get(0)?,
                email: r.get(1)?,
                handle: r.get(2)?,
                name: r.get(3)?,
                admin: r.get(4)?,
                disabled: r.get(5)?,
                created_at: r.get(6)?,
                last_active_at: r.get(7)?,
                totp: false,
                passkeys: 0,
                identities: Vec::new(),
            })
        })
        .optional()?;
    let Some(mut user) = user else { return Ok(None) };
    user.totp = c.query_row("SELECT 1 FROM totp WHERE user_id = ? AND enabled = 1", [id], |_| Ok(())).optional()?.is_some();
    user.passkeys = c.query_row("SELECT COUNT(*) FROM passkeys WHERE user_id = ?", [id], |r| r.get::<_, i64>(0))?.clamp(0, u32::MAX as i64) as u32;
    user.identities = c.query("SELECT provider, login, email FROM identities WHERE user_id = ? ORDER BY provider", [id], |r| {
        Ok(Identity { provider: r.get(0)?, login: r.get(1)?, email: r.get(2)? })
    })?;
    Ok(Some(user))
}

fn invite_row(r: &code_sql::Row<'_>) -> code_sql::Result<Invite> {
    Ok(Invite {
        id: r.get(0)?,
        email: r.get(1)?,
        admin: r.get(2)?,
        handle: r.get(3)?,
        created_by: r.get(4)?,
        created_at: r.get(5)?,
        expires_at: r.get(6)?,
        used_at: r.get(7)?,
        used_by: r.get(8)?,
        claims: r.get(9)?,
    })
}

/// Refused when an account holds roll code owner `owner` or has handle `handle` already: 409
/// `owner_suspended` when that account is off or deleted, else `owner_held`.
fn held_check(c: &code_sql::Conn<'_>, owner: &str, handle: &str) -> Result<()> {
    let holder = c
        .query_row("SELECT handle, disabled FROM users WHERE code_owner_id = ? OR handle = ? LIMIT 1", [owner, handle], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))
        .optional()?;
    match holder {
        None => Ok(()),
        Some((who, true)) => Err(Error::ConflictCode(format!("{handle} belongs to {who}'s account, which is turned off: an invite can't claim it"), "owner_suspended")),
        Some((who, false)) => Err(Error::ConflictCode(format!("{handle} is already {who}'s: an account holds it"), "owner_held")),
    }
}

/// Where GitHub makes the addresses of people who keep theirs private.
const GITHUB_PRIVATE: &str = "@users.noreply.github.com";

/// GitHub's numeric user id in the address it gives someone who keeps theirs private.
fn github_id_of(email: &str) -> Option<&str> {
    let (id, _) = email.strip_suffix(GITHUB_PRIVATE)?.split_once('+')?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// An email address as we keep it: trimmed and lowercased, one `@`, at most 254 characters.
pub fn normalize_email(email: &str) -> Result<String> {
    let e = email.trim().to_ascii_lowercase();
    let ok = e.len() <= 254
        && e.split('@').count() == 2
        && e.split_once('@').is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.'))
        && !e.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b"<>,;\"()[]\\".contains(&b));
    if ok { Ok(e) } else { Err(Error::BadRequest("that isn't an email address".into(), None)) }
}

/// `text` as an owner name: lowercase `a-z0-9`, single hyphens, at most 39 characters.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 39 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

pub(crate) fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    roll_crypto::random(&mut b);
    b
}

/// `prefix_` and 14 random characters of `[0-9a-z]`.
pub(crate) fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let s: String = random::<14>().iter().map(|x| ALPHABET[(*x as usize) % ALPHABET.len()] as char).collect();
    format!("{prefix}_{s}")
}

/// `prefix_` and 32 random bytes in hex.
pub(crate) fn new_token(prefix: &str) -> String {
    format!("{prefix}_{}", hex::encode(random::<32>()))
}

/// Six uniformly random digits.
fn six_digits() -> String {
    loop {
        let n = u32::from_le_bytes(random::<4>());
        // Reject the tail that would bias the modulo.
        if n < u32::MAX - (u32::MAX % 1_000_000) {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_handles_and_codes() {
        assert_eq!(normalize_email(" Ada@Example.COM ").unwrap(), "ada@example.com");
        for bad in ["", "ada", "a@b", "a@@b.c", "a b@c.d", "a@.c", "<a@b.c>"] {
            assert!(normalize_email(bad).is_err(), "{bad}");
        }
        assert_eq!(slug("Ada.Lovelace_99"), "ada-lovelace-99");
        assert_eq!(slug("--x--"), "x");
        assert_eq!(slug(&"a".repeat(60)).len(), 39);
        let c = six_digits();
        assert!(c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()));
        assert!(new_token("rls").starts_with("rls_") && new_id("usr").len() == 18);
        // A read region sends home only a cookie of a session's shape (roll-auth).
        assert!(roll_auth::session_shaped(&new_token("rls")) && !roll_auth::session_shaped(&new_token("rli")));
        assert!(!format!("{:?}", Secret::new("hunter2")).contains("hunter2"));
    }
}
