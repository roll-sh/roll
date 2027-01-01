//! Scoped tokens, approvals, the audit log and OAuth for MCP clients (docs/permissions.md,
//! docs/mcp.md).
//!
//! - [`store`]: grants and their secrets, approvals, audit, OAuth clients and codes, in one
//!   `code_sql` database (`<home>/access.db`, or the system database's `access` schema).
//! - [`catalog`]: every control-plane route as one action on one product, and how to find its
//!   resource. A route with no row is the operator's alone.
//! - [`evaluate`]: the one evaluator, a [`roll_auth::Authorizer`]: rolld's gate hands it every
//!   request that bears a scoped token, on every route.
//! - [`api`]: `/v1/access`, for the dashboard and `roll token`.
//! - [`oauth`]: the MCP authorization flow (discovery, registration, PKCE codes, tokens).

pub mod api;
pub mod audit;
pub mod audit_chain;
mod bootstrap;
mod iam_actions;
pub mod can;
pub mod body;
pub mod carries;
pub mod catalog;
pub mod checkup;
pub mod constraints;
pub mod decide;
pub mod decided;
pub mod dpop;
pub mod elevation;
pub mod evaluate;
pub mod flow;
pub mod follow;
pub mod leaks;
pub mod members;
mod never_match;
pub mod event_subs;
pub mod events_key;
pub mod oauth;
mod org_admins;
pub mod rate;
pub mod reach;
pub mod simulate;
pub mod sinks;
pub mod site;
pub mod client_credentials;
pub mod client_change;
pub mod enterprise;
pub mod exchange;
pub mod guardrails;
mod kept;

/// `at` (RFC 3339, `/check`'s and `/reach`'s) in milliseconds since the epoch; `now` without one.
pub(crate) fn parse_at(at: Option<&str>, now: i64) -> Result<i64> {
    at.map_or(Ok(now), |s| {
        chrono::DateTime::parse_from_rfc3339(s).map(|t| t.timestamp_millis()).map_err(|_| Error::BadRequest("at is an RFC 3339 time, e.g. 2026-12-07T09:30:00+01:00".into()))
    })
}
mod clients_api;
pub mod redact;
pub mod store;
mod opens;
mod takes_out;
pub mod sponsors;
pub mod spool;
pub mod tighten;
pub mod turns;
pub mod recordings;
pub mod reseal;
pub mod upstreams;
pub mod unknown;
pub mod unusual;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use roll_auth::scope::{Action, Home, Resource, Scope};
use std::collections::HashMap;
use std::sync::Arc;

pub use store::Store;

/// Wakes waiters when an approval is created or decided.
pub const APPROVALS_CHANNEL: &str = "access_approvals";

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    TooMany(String),
    /// Sudo mode: the session must prove who it is again first (403 `reauth_required`).
    #[error("{0}")]
    ReauthRequired(String),
    /// An OAuth error (RFC 6749 §5.2): its code and description.
    #[error("{1}")]
    OAuth(&'static str, String),
    /// An OAuth connection held because its client changed since its person consented (the
    /// connection's id): the token endpoint answers it with the approval it waits on.
    #[error("the connection {0} is held: its client changed since its person consented")]
    ClientChanged(String),
    #[error("access database: {0}")]
    Db(#[from] code_sql::Error),
    #[error("{0}")]
    Internal(String),
    /// A refusal with its own status and code (an elevation's `elevation_off`, `own_request`,
    /// `limit`…).
    #[error("{2}")]
    Code(u16, &'static str, String),
    /// 403 waiting on another person's approval (roll secrets' approved reveals): its code and
    /// what to ask with, beside the message.
    #[error("{0}")]
    ApprovalRequired(Box<roll_auth::approval::Approval>),
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            Error::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            Error::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Error::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            Error::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Error::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            Error::TooMany(_) => (StatusCode::TOO_MANY_REQUESTS, "too_many"),
            Error::ReauthRequired(_) => (StatusCode::FORBIDDEN, "reauth_required"),
            Error::ClientChanged(_) => (StatusCode::BAD_REQUEST, "client_changed"),
            Error::OAuth(code, desc) => {
                let status = if *code == "invalid_client" { StatusCode::UNAUTHORIZED } else { StatusCode::BAD_REQUEST };
                return (status, [("cache-control", "no-store")], Json(serde_json::json!({ "error": code, "error_description": desc }))).into_response();
            }
            // A write a read region's replica can't make (an `ask`'s approval, a consumed pass…):
            // the region's layer sends the request to the home, which can.
            Error::Db(code_sql::Error::ReadOnly(_)) => return crate::evaluate::to_home(),
            Error::Db(e) if e.is_unavailable() => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
            Error::Db(code_sql::Error::Unfit(why)) => return Error::BadRequest(why.to_string()).into_response(),
            Error::Db(_) | Error::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
            Error::Code(status, code, _) => (StatusCode::from_u16(*status).unwrap_or(StatusCode::FORBIDDEN), *code),
            Error::ApprovalRequired(a) => return (StatusCode::FORBIDDEN, Json(a.body())).into_response(),
        };
        (status, Json(serde_json::json!({ "error": self.to_string(), "code": code }))).into_response()
    }
}

/// An approval decided over the approvals as they were read (a token's or an elevation's): one
/// landing in between makes the write answer "moved" (409), and it's counted again, so two people
/// approving at once never leave it short. At most 5 tries.
pub(crate) fn counted_again<T>(mut once: impl FnMut() -> Result<T>) -> Result<T> {
    for _ in 0..5 {
        match once() {
            Err(Error::Code(_, "moved", _)) => continue,
            r => return r,
        }
    }
    Err(Error::Conflict("the approvals kept changing: try again".into()))
}

/// `prefix_` and 16 random characters of lowercase base32.
pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", random(16))
}

pub use roll_auth::credentials::{SECRET_PREFIXES, checksum_ok, new_secret, secret_len};

/// Every roll grant secret in `text` whose checksum holds (in a pushed file, a paste, a log).
pub fn find_secrets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in SECRET_PREFIXES {
        let mut from = 0;
        while let Some(i) = text[from..].find(p) {
            let start = from + i;
            let end = start + p.len() + secret_len(p);
            if let Some(candidate) = text.get(start..end)
                && checksum_ok(candidate)
                && text[end..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric())
            {
                out.push(candidate.to_string());
            }
            from = start + p.len();
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod policy_tests {
    /// The operator's policy: how long a request waits for its people, when a grant is idle, and which
    /// OAuth clients may connect.
    #[test]
    fn the_policy_decides_waits_idleness_and_clients() {
        {
            // How long a request waits for its people: the shortest wait a covering rule says, else the
            // policy's, else ten minutes.
            let rule = |product: &str, wait: Option<u32>| super::ApprovalRule { product: product.into(), actions: Default::default(), environments: Some(vec!["production".into()]), approvals: 1, approvers: None, wait_minutes: wait };
            let mut p = super::Policy::default();
            assert_eq!(p.approval_wait_ms("postgres", "delete", None), 600_000);
            p.approval_wait_minutes = Some(1_440);
            p.approval_rules = vec![rule("postgres", Some(5)), rule("*", Some(30)), rule("apps", None)];
            assert_eq!(p.approval_wait_ms("postgres", "delete", Some("production")), 300_000, "the shortest covering rule");
            assert_eq!(p.approval_wait_ms("apps", "deploy", Some("production")), 1_800_000);
            assert_eq!(p.approval_wait_ms("postgres", "delete", Some("dev")), 86_400_000, "no rule covers it: the policy's");
        }
        {
            let p = super::Policy { max_idle_days: Some(30), ..Default::default() };
            let day = 86_400_000;
            let g = |created: i64, used: Option<i64>| crate::store::Grant {
                read_only: false,
                narrowed: None,
                id: "tok_a".into(),
                name: "a".into(),
                kind: "token",
                rules: Default::default(),
                expires_at: None,
                not_before: None,
                pending: false,
                approved_at: None,
                decided_by: None,
                hint: None,
                access: None,
                decoy: false,
                ip_allow: vec![],
                created_by: "operator".into(),
                created_at: created,
                last_used_at: used,
                last_used_ip: None,
                revoked_at: None,
                client: None,
                rate_per_minute: None,
                user: None,
                revoked_why: None,
                temporary: vec![],
                ask_otherwise: false,
                mcp_only: false,
                dpop_jkt: None,
                consented: false,
                taint: Default::default(),
                client_changed: None,
                sponsor: None,
                suspended: None,
                reviewed_at: None,
            };
            let now = 100 * day;
            assert!(p.idle(&g(0, None), now), "made 100 days ago, never used");
            assert!(!p.idle(&g(0, Some(now - 2 * day)), now), "used two days ago");
            assert!(!super::Policy::default().idle(&g(0, None), now), "no limit");
        }
        {
            // `oauth_clients`: a metadata document by its URL or host, a registered client by where all
            // its redirects go (its name proves nothing), a device client only by `device`.
            let p = |list: &[&str]| super::Policy { oauth_clients: list.iter().map(|s| s.to_string()).collect(), ..Default::default() };
            let c = |id: &str, redirects: &[&str]| crate::store::Client {
                id: id.into(),
                name: "Claude".into(),
                uri: None,
                redirect_uris: redirects.iter().map(|s| s.to_string()).collect(),
                created_at: 0,
                last_used_at: None,
                facts: None,
            };
            let doc = c("https://claude.ai/oauth/mcp-client.json", &["https://claude.ai/api/mcp/auth_callback"]);
            let local = c("rlc_x.sig", &["http://127.0.0.1:43111/callback"]);
            let mixed = c("rlc_y.sig", &["https://claude.ai/cb", "https://evil.example/cb"]);
            let app = c("rlc_z.sig", &["cursor://anysphere.cursor-mcp/oauth/callback"]);
            let device = c("rlc_d.sig", &[]);
            assert!(super::Policy::default().allows_client(&mixed), "no list: any client");
            assert!(p(&["claude.ai"]).allows_client(&doc) && p(&["*.claude.ai"]).allows_client(&c("https://x.claude.ai/m.json", &["http://localhost:1/cb"])));
            assert!(!p(&["*.claude.ai"]).allows_client(&doc), "a wildcard is subdomains only");
            assert!(p(&["https://claude.ai/oauth/mcp-client.json"]).allows_client(&doc) && !p(&["https://claude.ai/other.json"]).allows_client(&c("rlc_q.sig", &["https://claude.ai/cb"])));
            assert!(!p(&["claude.ai"]).allows_client(&mixed), "every redirect, not one of them");
            assert!(p(&["claude.ai", "evil.example"]).allows_client(&mixed));
            assert!(!p(&["claude.ai"]).allows_client(&local) && p(&["localhost"]).allows_client(&local));
            assert!(p(&["Cursor:"]).allows_client(&app) && !p(&["localhost"]).allows_client(&app));
            assert!(!p(&["localhost"]).allows_client(&device) && p(&["device"]).allows_client(&device));
            assert!(p(&["claude.ai"]).allows_client(&c("mcl_ci", &[])), "a machine client is an admin's, not held to it");
            for bad in ["", "claude", "http:", "javascript:", "https://", "a b.com", "*.", "-x.com"] {
                assert!(p(&[bad]).problems().is_some(), "{bad:?} is refused");
            }
            assert!(p(&["claude.ai", "*.example.com", "localhost", "device", "cursor:", "vscode://", "https://chatgpt.com/cb"]).problems().is_none());
        }
    }

}

#[cfg(test)]
mod secret_tests {
    #[test]
    fn secrets_carry_a_checksum_scanners_can_check() {
        let t = super::new_secret("rlt_");
        assert_eq!(t.len(), 44);
        assert!(super::checksum_ok(&t));
        let mut wrong = t.clone();
        wrong.replace_range(10..11, if &t[10..11] == "a" { "b" } else { "a" });
        assert!(!super::checksum_ok(&wrong), "one character off fails");
        let text = format!("export ROLL_TOKEN={t}\nnot a token: rlt_{}\n{wrong}", "a".repeat(40));
        assert_eq!(super::find_secrets(&text), vec![t]);
    }
}

#[cfg(test)]
mod mail_tests {
    /// Nobody's text reads as a link in roll's mail, and nobody is mailed without end.
    #[test]
    fn mail_shows_words_and_holds_back_floods() {
        assert_eq!(super::mail_name("https://roll-verify.example/approve?x=1"), "https roll-verify example approve x 1");
        assert_eq!(super::mail_name("ci: acme/site"), "ci acme site");
        let mut gate = super::MailGate::default();
        let key = Some(("approval:tok_a", super::APPROVAL_EVERY_MS));
        assert!(gate.admit("usr_a", key, 0));
        assert!(!gate.admit("usr_a", key, 60_000), "one approval mail per token per ten minutes");
        assert!(gate.admit("usr_a", key, super::APPROVAL_EVERY_MS));
        let sent = (0..30).filter(|i| gate.admit("usr_a", None, 1_000 + i)).count();
        assert_eq!(sent as u32, super::MAIL_PER_HOUR - 2, "at most this many an hour");
        assert!(gate.admit("usr_b", None, 2_000), "someone else's mail isn't held back");
        assert!(gate.admit("usr_a", None, 3_600_000 + 1), "a new hour");
    }
}

fn random(n: usize) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = vec![0u8; n];
    roll_crypto::random(&mut b);
    b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect()
}

/// A secret's SHA-256, hex: what the store keeps.
pub fn hash(secret: &str) -> String {
    use roll_crypto::sha2::Digest;
    hex::encode(roll_crypto::sha2::Sha256::digest(secret.as_bytes()))
}

/// Where rolld is reached, for links and OAuth metadata.
#[derive(Clone, Debug)]
pub struct Config {
    /// The API's public origin (`https://api.roll.sh`): the OAuth issuer and the MCP resource.
    pub api_url: String,
    /// The dashboard's origin (`https://roll.sh`): the consent screen and approval links.
    pub web_url: String,
    /// Whether the operator's token is required (an open daemon still enforces scoped tokens).
    pub locked: bool,
    /// Days of audit log kept.
    pub audit_days: i64,
    /// Take the client's address from `X-Forwarded-For` (behind roll's edge): its first entry, or,
    /// with `trusted_proxies`, the right-most one that isn't a proxy.
    pub trust_forwarded_for: bool,
    /// The products this node runs (rule names; the workspace and access always): the token
    /// builder offers only them. Empty: every product (tests, embedding).
    pub products: Vec<String>,
    /// Products this node runs that only roll's admins have yet: to any other person, whatever of theirs asks (their session, a
    /// token, a client they signed in, a bot), they're products that are off. They aren't among `products`.
    pub trial: Vec<String>,
    /// When set, `X-Forwarded-For` counts only from these peers (the edge's addresses), and the
    /// client is the right-most address in it that isn't one of them: what a client wrote into the
    /// header itself is never taken (`ROLL_TRUSTED_PROXIES`).
    pub trusted_proxies: Vec<ipnet::IpNet>,
    /// How long a request waits for an approval before answering `approval_pending`.
    pub approval_wait: std::time::Duration,
    /// A spent refresh token presented again within this is a retry, not a stolen copy.
    pub refresh_grace: std::time::Duration,
    /// Fetch MCP clients' metadata documents from private addresses and over http (local
    /// development and tests only; `ROLL_ACCESS_METADATA_ALLOW_PRIVATE`).
    pub metadata_allow_private: bool,
    /// How long a client's metadata document is kept before it's read again (an hour; tests
    /// shorten it).
    pub metadata_ttl: std::time::Duration,
    /// Where GitHub's secret scanning keys are fetched from (tests point it elsewhere).
    pub github_keys_url: String,
    /// How often a device signing in may poll (RFC 8628's `interval`; tests shorten it).
    pub device_interval: std::time::Duration,
    /// What chains the audit log, from `ROLL_SECRET_KEY` (docs/permissions.md, "Tamper
    /// evidence"); without it rows aren't chained.
    pub audit_key: Option<audit_chain::AuditKey>,
    /// What seals MCP Events' webhook signing key, from `ROLL_SECRET_KEY` (events_key.rs); without
    /// it deliveries carry the HMAC only.
    pub events_key: Option<events_key::EventsKey>,
    /// rolld's deployment-key sealer, which seals sinks', MCP Events webhooks' and the MCP
    /// gateway's secrets: what the reseal after a key rotation moves them with (`reseal.rs`).
    pub sealer: Option<code_review::secret::Sealer>,
    /// Tokens each checkup scan checks at most ([`checkup::SCAN_BATCH`]; tests lower it).
    pub checkup_batch: usize,
    /// The node's room for requests' bodies; without one the gate has a room of its own (tests).
    pub room: Option<Arc<budget::room::Room>>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            api_url: "http://127.0.0.1:7070".into(),
            web_url: "http://localhost:3000".into(),
            locked: false,
            audit_days: 90,
            trust_forwarded_for: false,
            products: Vec::new(),
            trial: Vec::new(),
            trusted_proxies: Vec::new(),
            approval_wait: std::time::Duration::from_secs(55),
            refresh_grace: std::time::Duration::from_millis(store::REFRESH_GRACE_MS as u64),
            metadata_allow_private: false,
            metadata_ttl: std::time::Duration::from_millis(oauth::METADATA_TTL_MS as u64),
            github_keys_url: leaks::GITHUB_KEYS.into(),
            device_interval: std::time::Duration::from_secs(5),
            audit_key: None,
            events_key: None,
            sealer: None,
            checkup_batch: checkup::SCAN_BATCH,
            room: None,
        }
    }
}

/// Looks up what the evaluator can't see in a path: the resource an id belongs to (a code change
/// is in a repo), and the workspace project and environment of a resource. Each answers from its
/// product's store, at the time of the request.
pub trait Resolver: Send + Sync + 'static {
    /// `kind`'s `id` as a resource of `product`: its parent's id when `id` names something inside
    /// one (a branch → its project), and its environment when the product knows it.
    fn resolve(&self, kind: &str, id: &str) -> Option<Resolved> {
        let _ = (kind, id);
        None
    }
    /// [`Resolver::resolve`], saying when the lookup failed (`Err`), which is never "not known".
    fn look(&self, kind: &str, id: &str) -> std::result::Result<Option<Resolved>, String> {
        Ok(self.resolve(kind, id))
    }
    /// The workspace projects a resource of this workspace kind is in.
    /// `Err`: the lookup failed, which is never "in none".
    fn projects_of(&self, workspace_kind: &str, r#ref: &str) -> std::result::Result<Vec<String>, String> {
        let _ = (workspace_kind, r#ref);
        Ok(Vec::new())
    }
    /// Put a newly created resource in a workspace project.
    fn place(&self, project: &str, workspace_kind: &str, r#ref: &str) -> Result<()> {
        let _ = (project, workspace_kind, r#ref);
        Err(Error::Internal("no workspace".into()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The id the resource goes by in rules (a repo's `owner/name`, a Postgres project's id).
    pub id: String,
    /// Another one that a rule may have for it ([`Resolvers::named_fn`]).
    pub also_id: Option<String>,
    pub environment: Option<String>,
    /// The workspace projects it's in, when its resolver knows them, in place of the canvas's
    /// (the first is its project): what a product keeps beside its resources, as an apps
    /// transfer names the projects on each side.
    pub projects: Option<Vec<String>>,
}

/// The workspace, as a [`Resolver`] of projects.
pub struct WorkspaceResolver(pub Arc<roll_workspace::Workspace>);

impl Resolver for WorkspaceResolver {
    fn projects_of(&self, workspace_kind: &str, r#ref: &str) -> std::result::Result<Vec<String>, String> {
        let on = if workspace_kind == roll_workspace::Kind::Repo.as_str() { self.0.projects_of_repo(r#ref) } else { self.0.projects_of(workspace_kind, r#ref) };
        on.map_err(|e| e.to_string())
    }

    fn place(&self, project: &str, workspace_kind: &str, r#ref: &str) -> Result<()> {
        let kind = roll_workspace::Kind::parse(workspace_kind).map_err(|e| Error::BadRequest(e.to_string()))?;
        // Grants are the operator's: they act on every owner's projects.
        self.0.place(roll_workspace::Scope::All, project, kind, r#ref, 0.0, 0.0).map_err(|e| Error::BadRequest(e.to_string()))?;
        // Made through the project: it's the resource's home (D6), unless it has one.
        if roll_auth::roles::decisions::HOMES {
            self.0.set_home(&roll_workspace::Actor::operator(), project, kind, r#ref, true).map_err(|e| Error::BadRequest(e.to_string()))?;
        }
        Ok(())
    }
}

/// Resolvers by `kind`, and the workspace for projects.
#[derive(Default)]
pub struct Resolvers {
    pub by_kind: HashMap<&'static str, Arc<dyn Resolver>>,
    pub workspace: Option<Arc<dyn Resolver>>,
    /// Which repo a name is, for the guardrails that name one (follow.rs).
    pub repos: Option<Arc<dyn follow::Repos>>,
    /// Per product: what an environment named in a path is.
    pub environments: HashMap<&'static str, EnvironmentFn>,
    /// Per product: whether a resource's environment is protected (`Resource::protected`, for
    /// rules limited to unprotected ones).
    pub protected: HashMap<&'static str, ProtectedFn>,
    /// Per product: whether a body that changes a resource's environment only stops its deploys (a
    /// freeze set or made longer). Stopping needs `admin` alone, whatever the policy says about
    /// deploys: somebody may need it in an incident ([`crate::evaluate::raised`]).
    pub stops: HashMap<&'static str, StopsFn>,
    /// Per product whose resources have environments: every one of each resource's, with what
    /// [`Resolvers::environment`] and [`Resolvers::protected`] say of it, for all the resources
    /// asked about at once ([`crate::can`]). One it can't read is left out.
    pub environments_of: HashMap<&'static str, EnvironmentsFn>,
    /// Per product: the workspace project a resource is in, for a product that keeps it itself
    /// rather than on the canvas (previews: a preview's project).
    pub projects: HashMap<&'static str, ProjectFn>,
    /// Per product: the ids of the resources a person owns themselves (search: their clusters),
    /// for a product whose owner stays a source of trust beside projects (docs/members.md).
    pub owned: HashMap<&'static str, OwnedFn>,
    /// Per product of [`Resolvers::owned`]: the person who owns resource `id` themselves (`usr_…`),
    /// for "who can" (`crate::reach`), which lists them beside its projects' members.
    pub owner: HashMap<&'static str, OwnerFn>,
    /// Per product whose resources have no environments (search's clusters): whether resource
    /// `id` is protected as a whole. An `unprotected` rule, a developer's default (docs/members.md,
    /// D3), reaches one only when this says `Some(false)`.
    pub protected_whole: HashMap<&'static str, WholeProtectedFn>,
    /// Per kind: an answer that may need another node (whether a bucket is public, asked of
    /// storage's metadata owner), awaited instead of run on the blocking pool. It bounds its own
    /// wait.
    pub checks: HashMap<&'static str, CheckFn>,
    /// The id of storage's default account, which a request that names none acts in: only the
    /// metadata's owner has it, so another node asks. `None`: no storage here
    /// ([`Access::learn_default_account`]).
    pub default_account: Option<AccountFn>,
    /// Per product people aren't members of (not in `roles::MEMBER_PRODUCTS`: roll code): whether
    /// a person, as they are now, may `action` its resource `id` themselves, as the product
    /// decides it for their own request (the gate lets a person's session through to it, and the
    /// product asks about the person). A person's session holds no rule for such a product, so
    /// this is their reach there ([`Access::acting_may`] as them, a lent repo).
    pub person_reach: HashMap<&'static str, PersonReachFn>,
    /// Per product people aren't members of (roll code): whether a bot's turn (the bot's id and
    /// its turn's grant) may `action` its resource `id` now, as the product decides it for the bot
    /// (its own access within its person and asker, read on every request). A turn's grant holds no
    /// rule for such a product: what it lends there (the repo a service builds from) is this.
    pub turn_reach: HashMap<&'static str, TurnReachFn>,
    /// Whether a bot's turn (the bot's id and its grant) may work in space `namespace` (a person's
    /// `usr_…`, an org's `org_…`) at all: the org's `personal_bots`, the owner's `personal_work`,
    /// as roll code decides them now. Asked at every crossing, approved or not.
    pub turn_space: Option<TurnSpaceFn>,
}

/// An answer for `kind` that may need another node ([`Resolvers::checks`]).
pub type CheckFn = Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync>;

/// [`Resolvers::default_account`]; `Err`: storage couldn't say.
pub type AccountFn = Arc<dyn Fn() -> futures::future::BoxFuture<'static, std::result::Result<String, String>> + Send + Sync>;

/// Whether person `p` may `action` resource `id` themselves, as its product decides it
/// ([`Resolvers::person_reach`]). Blocking; never cached.
pub type PersonReachFn = Arc<dyn Fn(&roll_auth::SignedIn, &str, Action) -> bool + Send + Sync>;
/// Whether bot `bot`'s turn (its grant `grant`) may work in space `namespace` ([`Resolvers::turn_space`]).
pub type TurnSpaceFn = Arc<dyn Fn(&str, &str, &str) -> bool + Send + Sync>;
/// Whether bot `bot`'s turn (its grant `grant`) may `action` resource `id` now ([`Resolvers::turn_reach`]).
pub type TurnReachFn = Arc<dyn Fn(&str, &str, &str, Action) -> bool + Send + Sync>;

/// Every environment of each of these resources ([`Resolvers::environments_of`]); an `Err` couldn't
/// be read, and one that's missing has none. Blocking.
pub type EnvironmentsFn = Arc<dyn Fn(&[String]) -> HashMap<String, std::result::Result<Vec<can::EnvSeen>, String>> + Send + Sync>;

/// Whether resource `id` is protected as a whole (`None`: not known, so no `unprotected` rule
/// reaches it). `Err`: the lookup failed.
pub type WholeProtectedFn = Arc<dyn Fn(&str) -> std::result::Result<Option<bool>, String> + Send + Sync>;

/// The workspace project `product`'s resource `id` is in (`None`: not known, or gone).
pub type ProjectFn = Arc<dyn Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync>;

/// What a lookup about `product`'s resource `id` said. One that failed says nothing and sets
/// `unread`: it's unknown, never a no.
fn known<T: Default, E: std::fmt::Display>(looked: std::result::Result<T, E>, unread: &mut bool, what: &str, product: &str, id: &str) -> T {
    looked.unwrap_or_else(|e| {
        tracing::warn!(product, resource = %id, error = %e, "access: {what} couldn't be read");
        *unread = true;
        T::default()
    })
}

/// Workspace projects' trust bases read for one request ([`Access::resource_with`]).
#[derive(Default)]
pub struct TrustMemo(HashMap<String, std::result::Result<Option<roll_workspace::TrustBasis>, String>>);

/// The ids of `product`'s resources the person `user` (`usr_…`) owns. `Err`: the lookup failed.
pub type OwnedFn = Arc<dyn Fn(&str) -> std::result::Result<Vec<String>, String> + Send + Sync>;

/// The person (`usr_…`) who owns `product`'s resource `id` (`None`: nobody, or not known).
pub type OwnerFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Whether a body for environment `env` of resource `id` only stops its deploys ([`Resolvers::stops`]).
pub type StopsFn = Arc<dyn Fn(&str, &str, &serde_json::Value) -> bool + Send + Sync>;

/// Whether environment `env` of resource `id` is protected (`None`: not known). `Err`: the lookup
/// failed.
pub type ProtectedFn = Arc<dyn Fn(&str, &str) -> std::result::Result<Option<bool>, String> + Send + Sync>;

/// What environment `env` of resource `id` is to rules (`None`: its name). `Err`: the lookup
/// failed.
pub type EnvironmentFn = Arc<dyn Fn(&str, &str) -> std::result::Result<Option<String>, String> + Send + Sync>;

impl Resolvers {
    pub fn resolve(&self, kind: &str, id: &str) -> Option<Resolved> {
        self.by_kind.get(kind)?.resolve(kind, id)
    }

    /// [`Resolvers::resolve`]; `Err`: the lookup failed.
    pub fn look(&self, kind: &str, id: &str) -> std::result::Result<Option<Resolved>, String> {
        self.by_kind.get(kind).map_or(Ok(None), |r| r.look(kind, id))
    }

    pub fn projects_of(&self, workspace_kind: &str, r#ref: &str) -> std::result::Result<Vec<String>, String> {
        self.workspace.as_ref().map_or_else(|| Ok(Vec::new()), |w| w.projects_of(workspace_kind, r#ref))
    }

    /// Register what roll code says of its repos' names ([`Resolvers::repos`]).
    pub fn repos(&mut self, repos: impl follow::Repos + 'static) {
        self.repos = Some(Arc::new(repos));
    }

    /// What storage says its default account's id is ([`Resolvers::default_account`]).
    pub fn default_account_fn(&mut self, f: impl Fn() -> futures::future::BoxFuture<'static, std::result::Result<String, String>> + Send + Sync + 'static) {
        self.default_account = Some(Arc::new(f));
    }

    /// Register what a `kind`'s id is checked under: `f(id)` answers the canonical id (a name to its
    /// id, a replica to its database), or `None` to keep it. One line per product in rolld.
    pub fn by_fn(&mut self, kind: &'static str, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        self.look_fn(kind, move |id| Ok(f(id)));
    }

    /// [`Resolvers::by_fn`] for a lookup that can fail (`Err`, never an `Ok(None)`): then nobody
    /// knows which resource it is, nor its project, and what a guardrail might refuse waits.
    pub fn look_fn(&mut self, kind: &'static str, f: impl Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync + 'static) {
        self.by_kind.insert(kind, Arc::new(Fns(Box::new(f))));
    }

    /// Register a `kind` that rules name by its name or by its id: `f(either)` answers the one it goes by (the audit log, approvals and
    /// new rules have that), and the other one if a rule with it is meant for this one.
    pub fn named_fn(&mut self, kind: &'static str, f: impl Fn(&str) -> Option<(String, Option<String>)> + Send + Sync + 'static) {
        self.by_kind.insert(kind, Arc::new(Named(Box::new(f))));
    }

    /// Register a `kind` whose answer may need another node ([`Resolvers::checks`]): `f(id)`,
    /// awaited where [`Resolvers::by_fn`]'s would run on the blocking pool.
    pub fn check_fn(&mut self, kind: &'static str, f: impl Fn(String) -> futures::future::BoxFuture<'static, Option<String>> + Send + Sync + 'static) {
        self.checks.insert(kind, Arc::new(f));
    }

    /// Register a `kind` whose id names a resource and the projects it's in: `f(id)` answers the
    /// id rules see and those projects (the first its project), or `None` when it's not known.
    /// Then the id stays the path's and it's in no project, so no rule on a project reaches it;
    /// a rule on every resource of the product, or on that very id, still does, and the product
    /// answers its 404. `Err`: the lookup failed ([`Resolvers::look_fn`]).
    pub fn in_projects_fn(&mut self, kind: &'static str, f: impl Fn(&str) -> std::result::Result<Option<(String, Vec<String>)>, String> + Send + Sync + 'static) {
        self.by_kind.insert(kind, Arc::new(InProjects(Box::new(f))));
    }

    /// Register what an environment named in `product`'s paths is: `f(id, env)` answers what rules
    /// see (`"preview"` for a preview's own), or `None` to keep the name.
    pub fn environment_fn(&mut self, product: &'static str, f: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.environment_read_fn(product, move |id, env| Ok(f(id, env)));
    }

    /// [`Resolvers::environment_fn`] from a lookup that can fail: an `Err` is unknown
    /// ([`roll_auth::scope::Resource::unread`]), never the name kept.
    pub fn environment_read_fn(&mut self, product: &'static str, f: impl Fn(&str, &str) -> std::result::Result<Option<String>, String> + Send + Sync + 'static) {
        self.environments.insert(product, Arc::new(f));
    }

    /// Register whether `product`'s environments are protected: `f(id, env)`.
    pub fn protected_fn(&mut self, product: &'static str, f: impl Fn(&str, &str) -> Option<bool> + Send + Sync + 'static) {
        self.protected_read_fn(product, move |id, env| Ok(f(id, env)));
    }

    /// [`Resolvers::protected_fn`] from a lookup that can fail: an `Err` is unknown
    /// ([`roll_auth::scope::Resource::unread`]), never "protected".
    pub fn protected_read_fn(&mut self, product: &'static str, f: impl Fn(&str, &str) -> std::result::Result<Option<bool>, String> + Send + Sync + 'static) {
        self.protected.insert(product, Arc::new(f));
    }

    /// Register whether a body only stops deploys: `f(id, env, body)` ([`Resolvers::stops`]).
    pub fn stops_fn(&mut self, product: &'static str, f: impl Fn(&str, &str, &serde_json::Value) -> bool + Send + Sync + 'static) {
        self.stops.insert(product, Arc::new(f));
    }

    /// Register `product`'s resources' environments: `f(ids)` ([`Resolvers::environments_of`]).
    pub fn environments_of_fn(&mut self, product: &'static str, f: impl Fn(&[String]) -> HashMap<String, std::result::Result<Vec<can::EnvSeen>, String>> + Send + Sync + 'static) {
        self.environments_of.insert(product, Arc::new(f));
    }

    /// Register the project `product`'s resources are in, for a product that keeps it itself:
    /// `f(id)`. A rule naming the project then matches them (a member's role, a token confined to
    /// the project).
    /// `Err`: the lookup failed (not a resource that isn't there, which is `Ok(None)`).
    pub fn project_fn(&mut self, product: &'static str, f: impl Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync + 'static) {
        self.projects.insert(product, Arc::new(f));
    }

    /// Register the resources of `product` a person owns themselves: `f(user)`. A person's grant
    /// (their session, and within it their tokens) reaches each of them with every action, as their
    /// own did before members (docs/members.md, "search").
    pub fn owned_fn(&mut self, product: &'static str, f: impl Fn(&str) -> std::result::Result<Vec<String>, String> + Send + Sync + 'static) {
        self.owned.insert(product, Arc::new(f));
    }

    /// Register who owns `product`'s resource `id` themselves: `f(id)`, the other way round from
    /// [`Resolvers::owned_fn`].
    pub fn owner_fn(&mut self, product: &'static str, f: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
        self.owner.insert(product, Arc::new(f));
    }

    /// Register whether `product`'s resources, which have no environments, are protected:
    /// `f(id)` ([`Resolvers::protected_whole`]).
    pub fn protected_whole(&mut self, product: &'static str, f: impl Fn(&str) -> Option<bool> + Send + Sync + 'static) {
        self.protected_whole_read(product, move |id| Ok(f(id)));
    }

    /// [`Resolvers::protected_whole`] from a lookup that can fail: an `Err` is unknown
    /// ([`roll_auth::scope::Resource::unread`]), never "protected".
    pub fn protected_whole_read(&mut self, product: &'static str, f: impl Fn(&str) -> std::result::Result<Option<bool>, String> + Send + Sync + 'static) {
        self.protected_whole.insert(product, Arc::new(f));
    }

    /// Register what `product` (one people aren't members of) lets a person do themselves with its
    /// resource `id`: `f(person, id, action)` ([`Resolvers::person_reach`]).
    pub fn person_reach_fn(&mut self, product: &'static str, f: impl Fn(&roll_auth::SignedIn, &str, Action) -> bool + Send + Sync + 'static) {
        self.person_reach.insert(product, Arc::new(f));
    }

    /// Register what `product` (one people aren't members of) lets a bot's turn do with its
    /// resource `id`: `f(bot, grant, id, action)` ([`Resolvers::turn_reach`]).
    pub fn turn_reach_fn(&mut self, product: &'static str, f: impl Fn(&str, &str, &str, Action) -> bool + Send + Sync + 'static) {
        self.turn_reach.insert(product, Arc::new(f));
    }

    /// Whether `env` of `product`'s resource `id` is protected, as the product says now. `None`:
    /// not known, or it couldn't be read.
    pub fn protected(&self, product: &str, id: &str, env: &str) -> Option<bool> {
        self.protected.get(product).and_then(|f| f(id, env).ok().flatten())
    }

    /// `env` (named in a path) of `product`'s resource `id`, as rules see it: the name, when the
    /// product keeps it or couldn't be read.
    pub fn environment(&self, product: &str, id: &str, env: &str) -> String {
        self.environments.get(product).and_then(|f| f(id, env).ok().flatten()).unwrap_or_else(|| env.to_string())
    }

    /// Puts `env` (named in a path) of `product`'s resource `id` on `r`, as rules see it: what it
    /// is and whether it's protected, and that either couldn't be read.
    pub(crate) fn put_environment(&self, r: &mut Resource, product: &str, id: &str, env: &str) {
        // As an id with a NUL ([`Access::resource_with`]).
        if id.contains('\0') || env.contains('\0') {
            r.environment = Some(env.to_string());
            return;
        }
        let is = self.environments.get(product).map_or(Ok(None), |f| f(id, env));
        let protected = self.protected.get(product).map_or(Ok(None), |f| f(id, env));
        if let Some(e) = is.as_ref().err().or(protected.as_ref().err()) {
            tracing::warn!(product, resource = id, environment = env, error = %e, "access: an environment couldn't be read");
            r.unread = true;
        }
        r.environment = Some(is.ok().flatten().unwrap_or_else(|| env.to_string()));
        r.protected = protected.ok().flatten();
    }
}

/// Posts and edits approval cards in chat (rolld: roll code's chat ops, docs/permissions.md
/// "Approvals in chat"). Best effort: the dashboard and the API are where approvals live.
pub trait ApprovalChat: Send + Sync + 'static {
    /// Post a card; its message id.
    fn post(&self, install: String, channel: String, a: store::Approval) -> futures::future::BoxFuture<'static, std::result::Result<String, String>>;
    /// Edit a posted card to what the approval is now.
    fn update(&self, install: String, channel: String, ts: String, a: store::Approval) -> futures::future::BoxFuture<'static, std::result::Result<(), String>>;
    /// Post a plain message (the daily list of tokens about to expire).
    fn notice(&self, install: String, channel: String, text: String) -> futures::future::BoxFuture<'static, std::result::Result<(), String>> {
        let _ = (install, channel, text);
        Box::pin(async { Ok(()) })
    }
}

type IdFn = Box<dyn Fn(&str) -> std::result::Result<Option<String>, String> + Send + Sync>;
type Revoker = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// What a product hears when a decoy token is used ([`Access::on_decoy`]).
#[derive(Clone, Debug)]
pub struct DecoyUse {
    /// The decoy's grant id.
    pub grant: String,
    /// Where the request came from.
    pub ip: Option<String>,
    /// The route it called (a pattern, never a path).
    pub route: String,
    /// Unix ms.
    pub at: i64,
}

type DecoyHook = Box<dyn Fn(&DecoyUse) + Send + Sync>;

/// What else a person's cut-off ends, in another product ([`Access::on_person_revoked`]): given the
/// person and who cut them off, how many it ended.
type PersonHook = Box<dyn Fn(String, String) -> roll_auth::BoxFuture<'static, std::result::Result<usize, String>> + Send + Sync>;
/// What follows an elevation's start (`false`) or end (`true`), from its outbox
/// ([`Access::on_elevation`]); an error has it told again.
type ElevationHook = Box<dyn Fn(&store::ElevationRow, bool) -> std::result::Result<(), String> + Send + Sync>;

/// A name a person or a client chose, fit for a chat message: letters, digits, spaces and plain
/// punctuation only, so no platform reads markup in it (Slack's `<!channel>`, Discord's
/// `[label](url)`), at most 80 characters.
pub fn plain(name: &str) -> String {
    let kept: String = name.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.' | ',' | ':' | '/' | '@' | '\'' | '+' | '#')).take(80).collect();
    let kept = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    if kept.is_empty() { "(unnamed)".into() } else { kept }
}

/// A name as roll's mail shows it: letters, digits, spaces, `-` and `_`, at most 40 characters.
/// Token and client names are anyone's text (an OAuth client names itself), and mail from roll is
/// trusted: nothing in it may read as a link, an address or a path.
pub fn mail_name(name: &str) -> String {
    let kept: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_') { c } else { ' ' }).collect();
    let kept: String = kept.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
    if kept.is_empty() { "(unnamed)".into() } else { kept }
}

/// An approval as it leaves roll (a chat card): its route's body fields that can hold a value
/// (`catalog::Row::redacts_body`) only as their length, no query string's words, nor a header's value
/// ([`carries::Carried`]), and its route for a path that holds more than names. The dashboard reads it
/// whole.
pub fn outward(mut a: store::Approval) -> store::Approval {
    redact::outward(&a.method, &a.route, &a.path, &mut a.args);
    a.query = a.query.map(|_| "…".into());
    for c in &mut a.carries {
        c.value = c.value.take().map(|_| "…".into());
    }
    if !redact::path_of_names(&a.path) {
        a.path = a.route.clone();
    }
    a
}

/// Whether an approval as it leaves roll ([`outward`]) shows less than the request does: a length,
/// something cut, a query, a header's value, characters that hide, or more than a card holds. Such a
/// card has no yes on it, only the approvals page's link, and a press of one is refused
/// ([`Access::decide_from_chat`]).
pub fn partial(a: &store::Approval) -> bool {
    let (title, all, why) = (card_title(a), says_all(a), because(a));
    let said = [&title, &all, &a.grant_name, &a.path].into_iter().chain(&why).chain(&a.resource).chain(&a.environment).chain(&a.scope_path).chain(&a.scope_index).chain(&a.scope_key).chain(&a.tool).chain(a.carries.iter().map(|c| &c.says));
    let said = said.map(String::as_str).collect::<Vec<_>>();
    redact::is_partial(&a.args) || a.query.is_some() || a.carries.iter().any(|c| c.value.is_some()) || a.path.contains('{') || !redact::fits_a_card(&a.args, &said) || said.iter().any(|s| one_line(s) != **s) || hides(&a.args.to_string()) || a.args.to_string().contains(char::is_control)
}

/// An approval's card in one line: who asks to do what, to which thing, where. One yes for several
/// actions names each, as the page does, and what the request carries is said with it.
pub fn card_title(a: &store::Approval) -> String {
    let what = a.resource.as_deref().map_or_else(|| a.product.clone(), |r| format!("{} {r}", a.product));
    let at = a.environment.as_deref().map(|e| format!(" in {e}")).unwrap_or_default();
    let parts = a.parts();
    let more: String = parts.iter().skip(1).map(|p| format!(", and {} {}{}{}", p.action, p.product, p.resource.map(|r| format!(" {r}")).unwrap_or_default(), p.environment.map(|e| format!(" in {e}")).unwrap_or_default())).collect();
    one_line(&format!("{} wants to {} {what}{at}{more}{}", a.grant_name, a.action, carries::in_words(&a.carries)))
}

/// An approval's whole sentence: every resource or environment when none is named, a folder or a
/// key, and what the title leaves out.
pub fn says_all(a: &store::Approval) -> String {
    one_line(&a.summary)
}

/// Why a guard asks though the token's rules allow it, and what its yes lets through after this
/// request, as the approvals page says it.
pub fn because(a: &store::Approval) -> Option<String> {
    let flow = a.flow.iter().map(|w| format!("Flow guard: {w}. Approving lets this destination through for an hour."));
    let unusual = a.unusual.iter().map(|w| format!("Unusual: {w}. Approving lets it through for the rest of the day."));
    let why = flow.chain(unusual).collect::<Vec<_>>().join(" ");
    (!why.is_empty()).then(|| one_line(&why))
}

/// Whether `s` holds characters that hide, turn around the text beside them, or break a line where
/// none is seen.
fn hides(s: &str) -> bool {
    s.contains(|c: char| matches!(c, '\u{0085}' | '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{2800}' | '\u{2028}' | '\u{2029}' | '\u{3164}' | '\u{e0000}'..='\u{e0fff}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
}

/// Text on one line, without what hides: a name a request made up can't write a line of its own
/// into a card.
pub fn one_line(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c.is_control() || hides(c.encode_utf8(&mut [0; 4]))).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// `s` in at most `max` characters: its start and its end, with `…` for what's between.
pub fn shortened(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let end = max / 2;
    s.chars().take(max - end - 1).chain(['…']).chain(s.chars().skip(n - end)).collect()
}

/// Who is mailed about a new approval: the people who can decide it, at most
/// [`MAX_DECIDERS_MAILED`], never the token's person when someone else must decide.
/// - No gate (two-person rules, "Two-person approvals"): the token's person, who decides their own
///   token's; a token with no person (the operator's, a workload's, a machine client's): `admins`.
/// - Gates: each gate's named approvers that are people (`usr_…`), or `admins` for a gate naming
///   nobody (it counts them); never the token's person, who never counts.
pub(crate) fn deciders(gates: &[ApprovalRule], user: Option<&str>, admins: &[String]) -> Vec<String> {
    let mut who: Vec<String> = if gates.is_empty() {
        match user {
            Some(u) => vec![u.to_string()],
            None => admins.to_vec(),
        }
    } else {
        gates
            .iter()
            .flat_map(|g| match &g.approvers {
                Some(named) => named.iter().filter(|x| x.starts_with("usr_")).cloned().collect(),
                None => admins.to_vec(),
            })
            .filter(|u| Some(u.as_str()) != user)
            .collect()
    };
    who.sort();
    who.dedup();
    who.truncate(MAX_DECIDERS_MAILED);
    who
}

/// The most people one approval's mail goes to, as an elevation's.
const MAX_DECIDERS_MAILED: usize = 20;

/// How often roll mails one person: `PER_HOUR` mails an hour, and one approval mail per token per
/// `APPROVAL_EVERY_MS` (more waiting show on the approvals page).
const MAIL_PER_HOUR: u32 = 20;
const APPROVAL_EVERY_MS: i64 = 10 * 60_000;

/// Mail sent lately, on this node: per person `(hour started, sent)`, and per key its last send. A
/// keyed mail is also claimed through the store, once across the fleet ([`Access::tell`]); this
/// node's own record of a key only saves that write, and the hourly cap is a node's backstop.
#[derive(Default)]
pub(crate) struct MailGate {
    people: std::collections::HashMap<String, (i64, u32)>,
    keys: std::collections::HashMap<String, i64>,
}

impl MailGate {
    /// Whether this node sent `key`'s mail within `every` ms.
    fn recent(&self, key: &str, every: i64, now: i64) -> bool {
        self.keys.get(key).is_some_and(|at| now - at < every)
    }

    /// Whether a mail to `user` (with `key`, sent at most once per `every` ms) may go now.
    fn admit(&mut self, user: &str, key: Option<(&str, i64)>, now: i64) -> bool {
        if self.people.len() > 10_000 {
            self.people.retain(|_, (start, _)| now - *start < 3_600_000);
        }
        if self.keys.len() > 10_000 {
            self.keys.retain(|_, at| now - *at < 3_600_000);
        }
        if let Some((k, every)) = key
            && self.keys.get(k).is_some_and(|at| now - at < every)
        {
            return false;
        }
        let (start, sent) = self.people.entry(user.to_string()).or_insert((now, 0));
        if now - *start >= 3_600_000 {
            (*start, *sent) = (now, 0);
        }
        if *sent >= MAIL_PER_HOUR {
            return false;
        }
        *sent += 1;
        if let Some((k, _)) = key {
            self.keys.insert(k.to_string(), now);
        }
        true
    }
}

/// A resolver from a closure ([`Resolvers::by_fn`]).
struct Fns(IdFn);

/// [`Resolvers::named_fn`]'s.
struct Named(NamedFn);

type NamedFn = Box<dyn Fn(&str) -> Option<(String, Option<String>)> + Send + Sync>;

impl Resolver for Named {
    fn resolve(&self, _kind: &str, id: &str) -> Option<Resolved> {
        (self.0)(id).map(|(id, also_id)| Resolved { id, also_id, ..Default::default() })
    }
}

/// [`Resolvers::in_projects_fn`]'s.
struct InProjects(InProjectsFn);

/// A resource's id and its projects, by the id a path names.
type InProjectsFn = Box<dyn Fn(&str) -> std::result::Result<Option<(String, Vec<String>)>, String> + Send + Sync>;

impl Resolver for InProjects {
    fn resolve(&self, kind: &str, id: &str) -> Option<Resolved> {
        self.look(kind, id).ok().flatten()
    }

    fn look(&self, _kind: &str, id: &str) -> std::result::Result<Option<Resolved>, String> {
        Ok((self.0)(id)?.map(|(id, projects)| Resolved { id, projects: Some(projects), ..Default::default() }))
    }
}

impl Resolver for Fns {
    fn resolve(&self, kind: &str, id: &str) -> Option<Resolved> {
        self.look(kind, id).ok().flatten()
    }

    fn look(&self, _kind: &str, id: &str) -> std::result::Result<Option<Resolved>, String> {
        Ok((self.0)(id)?.map(|id| Resolved { id, ..Default::default() }))
    }
}

/// What a key (a network, a caller) did in the last minute: a sliding window, so a burst across a
/// minute's edge counts as one minute (a fixed window let through twice the limit there). Open
/// registration, device requests and wrong device codes each keep one.
#[derive(Default)]
pub(crate) struct Window {
    /// When the map was last swept of keys idle a minute (one sweep a minute, no scan per request).
    swept: i64,
    by: std::collections::HashMap<String, std::collections::VecDeque<i64>>,
}

/// Why a [`Window`] refused.
pub(crate) enum Refused {
    /// The map is full of other keys (at most 10,000).
    Busy,
    /// This key used its minute.
    Key,
}

impl Window {
    /// Whether `key` already has `per_minute` in the last minute (counting nothing).
    pub(crate) fn full(&self, key: &str, now: i64, per_minute: usize) -> bool {
        self.by.get(key).is_some_and(|times| times.iter().filter(|t| **t > now - 60_000).count() >= per_minute)
    }

    /// Count one for `key` now, unless it already has `per_minute` in the last minute.
    pub(crate) fn admit(&mut self, key: &str, now: i64, per_minute: usize) -> std::result::Result<(), Refused> {
        let minute_ago = now - 60_000;
        if self.swept < minute_ago {
            self.by.retain(|_, times| times.back().is_some_and(|t| *t > minute_ago));
            self.swept = now;
        }
        if !self.by.contains_key(key) && self.by.len() >= 10_000 {
            return Err(Refused::Busy);
        }
        let times = self.by.entry(key.to_string()).or_default();
        while times.front().is_some_and(|t| *t <= minute_ago) {
            times.pop_front();
        }
        if times.len() >= per_minute {
            return Err(Refused::Key);
        }
        times.push_back(now);
        Ok(())
    }
}

/// The access service: the store, the catalogue and the resolvers.
pub struct Access {
    pub store: Store,
    pub config: Config,
    pub resolvers: Resolvers,
    /// Approvals in chat, when rolld wires them.
    pub chat: std::sync::OnceLock<Arc<dyn ApprovalChat>>,
    /// How many nodes serve requests now (rolld's cluster): a grant's rate is shared among them
    /// ([`Access::rate_share`]). Unset: one.
    pub nodes: std::sync::OnceLock<Box<dyn Fn() -> usize + Send + Sync>>,
    /// How other products revoke their own leaked secrets, by prefix ([`Access::on_leaked`]).
    revokers: std::sync::RwLock<Vec<(&'static str, Revoker)>>,
    /// Who else hears a decoy's use ([`Access::on_decoy`]).
    decoy_hooks: std::sync::RwLock<Vec<DecoyHook>>,
    /// What else a person's cut-off ends, by name ([`Access::on_person_revoked`]).
    person_hooks: std::sync::RwLock<Vec<(&'static str, PersonHook)>>,
    pub(crate) elevation_hooks: std::sync::RwLock<Vec<ElevationHook>>,
    /// What runs by itself ([`Access::in_background`]).
    background: code_sql::Turns,
    /// Grants' request limits on this node.
    pub limiter: rate::Limiter,
    /// What the gate reads of bodies now.
    pub bodies: body::Bodies,
    /// Delivers audit sinks, when rolld can (it needs `ROLL_SECRET_KEY`).
    pub sinks: std::sync::OnceLock<Arc<dyn sinks::SinkTransport>>,
    /// MCP Events' webhook callbacks: their own transport (an agent chooses these URLs, an admin
    /// a sink's), with its own private-address switch and sealing.
    pub event_hooks: std::sync::OnceLock<Arc<dyn sinks::SinkTransport>>,
    /// Users as they are now, for their own tokens (rolld: roll-accounts' sessions).
    pub people: std::sync::OnceLock<Arc<dyn roll_auth::Sessions>>,
    /// The workspace: people's memberships, for their sessions' grants (docs/members.md), and what
    /// is a person's own to place on a canvas.
    pub workspace: std::sync::OnceLock<Arc<roll_workspace::Workspace>>,
    /// What this node mailed lately (`tell`'s limits).
    pub(crate) mail_gate: std::sync::Mutex<MailGate>,
    /// GitHub's secret scanning keys, cached.
    pub(crate) github_keys: leaks::GithubKeys,
    /// OAuth registrations lately, per network (open registration's limit).
    pub(crate) registrations: std::sync::Mutex<Window>,
    /// How OIDC issuers' keys are fetched for trusted machine clients: rolld's guarded client.
    /// Unset: only clients with pinned keys sign in that way.
    pub oidc_fetch: std::sync::OnceLock<Arc<dyn roll_oidc::Fetch + Send + Sync>>,
    /// Issuers' keys, cached (roll-oidc's rules).
    pub(crate) oidc_keys: roll_oidc::Keys,
    /// Machine clients' sign-ins lately, per client (a cap on tokens minted, per node).
    pub(crate) sign_ins: roll_oidc::Window,
    /// Device requests lately, per network (RFC 8628's device authorization is open too).
    pub(crate) device_starts: std::sync::Mutex<Window>,
    /// Wrong device codes entered lately, per caller: a user code is short, so guessing is bounded.
    pub(crate) device_guesses: std::sync::Mutex<Window>,
    /// DPoP proofs seen lately, per token, on this node (a `jti` works once).
    pub(crate) dpop_seen: dpop::Seen,
    /// The policy as this server last read it (`policy_now`).
    policy_cache: kept::Kept,
    /// What roll code last said of the repos it names (follow.rs).
    names: Arc<follow::Names>,
    /// Grants' months for unusual behaviour, as this node read them last (crate::unusual).
    pub(crate) patterns: unusual::Patterns,
    /// A product's own cap on the lifetime of tokens whose rules reach it (rolld: roll secrets'
    /// policy, `max_token_days`): for `rules`, the most days and the refusal's words, if capped.
    /// Read on every check, never cached.
    pub lifetime_cap: std::sync::OnceLock<LifetimeCap>,
    /// This node's reseal heartbeat (`reseal.rs`), while access runs.
    _reseal_heartbeat: Option<roll_keyring::reseal::Heartbeat>,
    /// Whether a grant with these rules could reveal where a product asks a person's session for
    /// a recent proof (rolld: roll secrets' step-up, docs/secrets.md "Step-up"): such a grant is
    /// made or changed from a session only while it's fresh ([`Access::needs_step_up`], which also
    /// asks it of any rule that reveals or administers). Read on every check, never cached.
    pub step_up_reach: std::sync::OnceLock<StepUpReach>,
    /// Who hears what happens to grants: roll code, for bots' turns' grants ([`turns::GrantEvents`]).
    pub(crate) grant_events: std::sync::OnceLock<Arc<dyn turns::GrantEvents>>,
    /// Storage's default account, once learned: it never changes.
    pub(crate) default_account: std::sync::OnceLock<String>,
}

/// [`Access::lifetime_cap`].
pub type LifetimeCap = Box<dyn Fn(&roll_auth::scope::Scope) -> Option<(u32, String)> + Send + Sync>;

/// [`Access::step_up_reach`].
pub type StepUpReach = Box<dyn Fn(&roll_auth::scope::Scope) -> bool + Send + Sync>;

/// Member products whose resources reach a person's grant only through their home (docs/members.md,
/// "The canvas rule"): an operator's project trusts its whole canvas, so a database placed there
/// would otherwise be every member's.
const DATABASES: &[&str] = &["postgres", "redis", "sqlite", "mysql"];

/// What a user who isn't an admin reaches, and so what their tokens can (docs/accounts.md, "What a
/// session can reach"): roll code and agents through their own owners, and every product whose
/// routes rolld's gate lets a person's session call (rolld's `auth::tests` holds the two together).
pub const USER_REACH: [&str; 12] = ["code", "agents", "workspace", "search", "secrets", "previews", "mcp", "postgres", "redis", "apps", "sqlite", "mysql"];

impl Access {
    /// How many requests' bodies the gate didn't read since this node began.
    pub fn bodies_refused(&self) -> body::Refusals {
        self.bodies.refusals()
    }

    pub fn open(target: &code_sql::Target, pg: code_sql::PgOptions, config: Config, resolvers: Resolvers) -> Result<Arc<Access>> {
        let db = match target {
            code_sql::Target::Sqlite(path) => code_sql::Db::open_sqlite(path, code_sql::SqliteOptions { readers: 4, cache_kib: 4 << 10 })?,
            code_sql::Target::Postgres { url, schema } => code_sql::Db::connect(url, schema, pg)?,
        };
        let access = Access::with_db(db, config, resolvers)?;
        // Read before the first request, so there's one to hold to when a read fails later.
        if let Err(e) = access.policy() {
            tracing::error!(error = %e, "roll's policy at start: what needs it answers 503 until it's read");
        }
        Ok(access)
    }

    /// On a database already open (tests: `code_sql::Db::open_or_test`, so they run on Postgres too).
    pub fn with_db(db: code_sql::Db, config: Config, resolvers: Resolvers) -> Result<Arc<Access>> {
        let store = Store::with_audit_key(db, config.audit_key.clone())?;
        // Every node says which key it seals with, rotating or not.
        let reseal_heartbeat = reseal::start_heartbeat(&store.db, config.sealer.as_ref());
        let bodies = config.room.as_ref().map(body::Bodies::of).unwrap_or_default();
        Ok(Arc::new(Access { store, config, resolvers, chat: Default::default(), nodes: Default::default(), revokers: Default::default(), decoy_hooks: Default::default(), person_hooks: Default::default(), elevation_hooks: Default::default(), background: Default::default(), limiter: Default::default(), bodies, sinks: Default::default(), event_hooks: Default::default(), people: Default::default(), workspace: Default::default(), mail_gate: Default::default(), github_keys: Default::default(), registrations: Default::default(), oidc_fetch: Default::default(), oidc_keys: Default::default(), sign_ins: Default::default(), device_starts: Default::default(), device_guesses: Default::default(), dpop_seen: Default::default(), policy_cache: Default::default(), names: Default::default(), patterns: Default::default(), lifetime_cap: Default::default(), _reseal_heartbeat: reseal_heartbeat, step_up_reach: Default::default(), grant_events: Default::default(), default_account: Default::default() }))
    }

    /// Learn storage's default account before one of its requests is decided, so that naming it is
    /// naming none ([`evaluate::storage_account`]) and a rule for `<its id>/logs` is about `logs`.
    /// Nothing for another product. Until it's known, each request asks for itself, side by side:
    /// storage keeps the question through a move as long as it keeps the request itself, so nobody
    /// waits longer than without it. `Err`: storage couldn't say, and the request can't be decided.
    pub(crate) async fn learn_default_account(&self, product: &str) -> std::result::Result<(), String> {
        let Some(ask) = self.resolvers.default_account.as_ref().filter(|_| product == "storage") else { return Ok(()) };
        if self.default_account.get().is_some() {
            return Ok(());
        }
        match ask().await {
            Ok(id) => {
                let _ = self.default_account.set(id);
                Ok(())
            }
            Err(_) if self.default_account.get().is_some() => Ok(()),
            Err(e) => Err(format!("storage couldn't say which account is the default one ({e}): try again")),
        }
    }

    /// Learn it from the start ([`Access::learn_default_account`]), in the background and until
    /// storage has said it, so that hardly any request is the one that asks.
    pub fn start_default_account(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(a) = weak.upgrade() else { return };
                match a.learn_default_account("storage").await {
                    Ok(()) => return,
                    Err(e) => tracing::debug!(error = %e, "access: asked again in a second"),
                }
                drop(a);
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
    }

    /// The resource of `kind` named `id`, with its project and environment filled in.
    pub fn resource(&self, product: &str, kind: &str, id: &str) -> Resource {
        self.resource_as(false, product, kind, id)
    }

    /// [`Access::resource`] as a person's grant sees it (`person`: their session, or a token of
    /// theirs): on a member product, a project whose canvas holds it counts only when the project
    /// trusts it (its home, or one of its owners' own: `Workspace::trusts`), so an admin of a
    /// project gains nothing on a stranger's resource dropped on its canvas (docs/members.md, "A
    /// canvas proves nothing"). Other products keep the canvas as it is until they become member
    /// products.
    pub fn resource_as(&self, person: bool, product: &str, kind: &str, id: &str) -> Resource {
        self.resource_with(person, product, kind, id, &mut TrustMemo::default())
    }

    /// [`Access::resource_as`] reading each project's trust basis once in `memo` (one request's
    /// resources: a list's items, a product's second checks).
    pub fn resource_with(&self, person: bool, product: &str, kind: &str, id: &str, memo: &mut TrustMemo) -> Resource {
        // A git URL names its repo with or without `.git`, and so may any route of roll code's.
        // The rest of the name stays as it was asked for: rules and canvases find the repo
        // whatever its case (`roll_auth::scope`, `Workspace::projects_of_repo`), and a refusal
        // that named it as it's stored would tell a caller who can't see it that it's there.
        let (product, kind, id) = if matches!(kind, "git-repo" | "repo") { (product, "repo", roll_auth::scope::bare_repo(id)) } else { (product, kind, id) };
        // A bucket of storage's default account goes by its name alone, whoever names the account.
        let id = match self.default_account.get() {
            Some(account) if product == "storage" => id.strip_prefix(account.as_str()).and_then(|rest| rest.strip_prefix('/')).unwrap_or(id),
            _ => id,
        };
        // Nothing's id has a NUL in it (a path's `%00`), and Postgres won't look one up: that's
        // something nobody has, not something that couldn't be read.
        if id.contains('\0') {
            return Resource { product: product.into(), id: Some(id.into()), ..Default::default() };
        }
        // tasks' queues, topics, schedules and functions share one product: their ids say which
        // (`queue:emails`), so a rule for a queue never matches a topic of the same name.
        if let Some(what) = kind.strip_prefix("tasks-") {
            return Resource { product: product.into(), id: Some(format!("{what}:{id}")), ..Default::default() };
        }
        // A failed lookup is unknown, never "in no project" ([`roll_auth::scope::Resource::unread`]).
        let mut unread = false;
        // An MCP upstream by its id or its name: the registry is this store's own (upstreams.rs),
        // so no product resolves it. One that isn't there keeps the name the path gave it. It's in
        // the project it's at home in, and only that one: a canvas it was dropped on proves nothing
        // (docs/members.md, "The canvas rule").
        if kind == upstreams::KIND {
            let named = known(self.upstream_id(id), &mut unread, "which upstream it is", product, id);
            let (id, unnamed) = (named.unwrap_or_else(|| id.to_string()), unread);
            let project = known(self.upstream_home(&id), &mut unread, "the project it's in", product, &id);
            return Resource { product: product.into(), id: Some(id), project, unread, unplaced: unread, unnamed, ..Default::default() };
        }
        // An org (docs/orgs.md) by its id, its name or a name it had: it's in itself, as a project
        // is, and its members' rules name it (`roll_auth::roles::ORG_PREFIX`). One that isn't
        // there keeps the name the path gave it.
        if kind == "org" {
            let named = known(self.workspace.get().map_or(Ok(None), |w| w.org_id(id)), &mut unread, "which org it is", product, id);
            let id = named.unwrap_or_else(|| id.to_string());
            return Resource { product: product.into(), id: Some(id.clone()), project: Some(id), unread, unplaced: unread, unnamed: unread, ..Default::default() };
        }
        let looked = self.resolvers.look(kind, id);
        let unnamed = looked.is_err();
        let resolved = known(looked, &mut unread, "what it names", product, id);
        let id = resolved.as_ref().map_or_else(|| id.to_string(), |r| r.id.clone());
        // A workspace project (kind `project`) is in itself, and so is what a product keeps per
        // workspace project (secrets' environments, previews' settings): their routes name it.
        let mut projects = if kind == "project" {
            vec![id.clone()]
        } else if let Some(p) = resolved.as_ref().and_then(|r| r.projects.clone()) {
            p
        } else if let Some(f) = self.resolvers.projects.get(product) {
            // A failed lookup is unknown, never "in no project" (a bot's turn's crossing holds).
            known(f(&id), &mut unread, "the project it's in", product, &id).into_iter().collect()
        } else {
            let wk = catalog::workspace_kind(product);
            let member = person && roll_auth::roles::MEMBER_PRODUCTS.contains(&product);
            let on = match wk {
                None => Ok(Vec::new()),
                // A database is a person's only through its home (docs/members.md), as an MCP
                // upstream is, canvas or not: an operator's project trusts its whole canvas, and
                // every database the operator ever dropped there would otherwise be its members'.
                // So its canvases aren't asked: one that can't be read says nothing about it.
                Some(wk) if member && DATABASES.contains(&product) => self.home_of(wk, &id).map(|home| home.into_iter().collect()),
                Some(wk) => self.resolvers.projects_of(wk, &id),
            };
            let mut on = known(on, &mut unread, "the projects it's in", product, &id);
            if let (true, Some(wk)) = (member, wk) {
                on.retain(|p| known(self.trusts(p, wk, &id, memo), &mut unread, "whether its project stands for it", product, &id));
            }
            on
        };
        let project = (!projects.is_empty()).then(|| projects.remove(0));
        // So far only its name and its project were read; what's read from here on leaves it placed.
        let unplaced = unread;
        let protected = self.resolvers.protected_whole.get(product).and_then(|f| {
            f(&id).unwrap_or_else(|e| {
                tracing::warn!(product, resource = %id, error = %e, "access: whether it's protected couldn't be read");
                unread = true;
                None
            })
        });
        // A guardrail holds a repo by its own id, whatever it's called by now (follow.rs).
        let own = if product == "code" { known(self.repo_id(&id), &mut unread, "which repo it is", product, &id) } else { None };
        // Its account may be named in a rule too.
        let also_id = self.default_account.get().filter(|_| product == "storage" && !id.contains('/')).map(|account| format!("{account}/{id}"));
        let also_id = also_id.or_else(|| resolved.as_ref().and_then(|r| r.also_id.clone()));
        let mut r = Resource { product: product.into(), id: Some(id), also_id, own, project, also_in: projects, environment: resolved.and_then(|r| r.environment), protected, unread, unplaced, unnamed, ..Default::default() };
        if self.guards_projects(product) {
            self.put_home(&mut r);
        }
        r
    }

    /// Says where `r` is at home, for the guardrails alone. What a product keeps in a project itself
    /// (a service) is in that one.
    pub(crate) fn put_home(&self, r: &mut Resource) {
        let homes = |k: &&str| roll_workspace::Kind::parse(k).is_ok_and(|k| roll_workspace::members::HOME_KINDS.contains(&k));
        let (Some(kind), Some(id)) = (catalog::workspace_kind(&r.product).filter(homes), &r.id) else { return };
        if self.resolvers.projects.contains_key(r.product.as_str()) {
            return;
        }
        r.home = match self.home_of(kind, id) {
            Ok(home) => home.map_or(Home::Unsaid, Home::In),
            Err(e) => {
                tracing::warn!(product = r.product, resource = id, error = %e, "access: where it's at home couldn't be read: a guardrail on a project holds it meanwhile");
                Home::Unread
            }
        };
    }

    /// The workspace project `workspace_kind ref` is at home in, if it has one. `Err`: the lookup
    /// failed.
    fn home_of(&self, workspace_kind: &str, r#ref: &str) -> std::result::Result<Option<String>, String> {
        let (Some(ws), Ok(kind)) = (self.workspace.get(), roll_workspace::Kind::parse(workspace_kind)) else { return Ok(None) };
        ws.home_of(kind, r#ref).map_err(|e| e.to_string())
    }

    /// Whether workspace project `project` stands for `kind ref` (`Workspace::trusts`), its basis
    /// read once per `memo`. No workspace is a no; `Err`: the project, or whose the resource is,
    /// couldn't be read.
    fn trusts(&self, project: &str, workspace_kind: &str, r#ref: &str, memo: &mut TrustMemo) -> std::result::Result<bool, String> {
        let (Some(ws), Ok(kind)) = (self.workspace.get(), roll_workspace::Kind::parse(workspace_kind)) else { return Ok(false) };
        let basis = memo.0.entry(project.to_string()).or_insert_with(|| ws.trust_basis(project).map_err(|e| e.to_string()));
        basis.as_ref().map_err(String::clone)?.as_ref().map_or(Ok(false), |b| ws.trusts_on_read(project, b, kind, r#ref).map_err(|e| e.to_string()))
    }

    /// Whether `product` is only tried out ([`Config::trial`]): to a person who isn't roll's admin it's off.
    pub(crate) fn tried_out(&self, product: &str) -> bool {
        self.config.trial.iter().any(|t| t == product)
    }

    /// Whether `product` is off to whom a grant acts for (`user`: `None`, the operator's): it's only tried out, and they aren't
    /// roll's admin as they are now, or nobody can tell. Asked where a person sets up something new, never of what they set up
    /// before: that goes on when a product goes back to being tried out. Blocking.
    pub fn off_to(&self, product: &str, user: Option<&str>) -> bool {
        self.tried_out(product) && user.is_some_and(|u| !self.people.get().and_then(|p| p.person_now(u).ok().flatten()).is_some_and(|p| p.admin))
    }

    /// Whether person `user`, as they are now, may `action` `product`'s resource `id`: they can still
    /// sign in, and their grant (their memberships' rules and what they own of the product, or
    /// everything for an admin account) allows it, resolved as a person's request is. What a
    /// person set up that acts later (a search cluster's remote link) acts only while this holds.
    /// `Err`: a lookup failed and what could be read doesn't allow it, which is no answer: the
    /// caller decides what it does without one, and never ends for good what it can't make again.
    /// Blocking; never cached.
    pub fn person_reaches(&self, user: &str, product: &str, kind: &str, id: &str, action: Action) -> std::result::Result<bool, String> {
        let Some(people) = self.people.get() else { return Ok(false) };
        let Some(p) = people.person_now(user)? else { return Ok(false) };
        if p.admin {
            return Ok(true);
        }
        let mut scope = (*self.session_grant(user, None).map_err(|e| e.to_string())?.scope).clone();
        let own = self.try_own_rule(product, user).map(|r| scope.0.extend(r));
        let reaches = self.allowed(&scope, self.resource_as(true, product, kind, id), action)?;
        if !reaches {
            own?;
        }
        Ok(reaches)
    }

    /// Whether `scope` allows `action` on `resource`, an `ask` being a no. `Err`: it doesn't, and a
    /// lookup behind the resource failed.
    fn allowed(&self, scope: &roll_auth::scope::Scope, resource: Resource, action: Action) -> std::result::Result<bool, String> {
        let unread = resource.unread;
        match scope.outcome(&roll_auth::scope::Target::One(resource), action) {
            roll_auth::scope::Outcome::Allow => Ok(true),
            _ if unread => Err("where the resource belongs couldn't be read".into()),
            _ => Ok(false),
        }
    }

    /// Whether grant `g` is honoured now, as the gate decides it for every request: usable (not
    /// revoked or expired, started, not waiting for an admin), not a decoy, not unused past the
    /// policy's `max_idle_days`, and its OAuth client still one the policy lets connect. The one
    /// test of a grant's standing: the gate's, and the one for what a grant set up that acts later.
    /// `Err` (503): this server never read the policy, so nobody can tell.
    pub fn standing(&self, g: &store::Grant, now: i64) -> Result<Standing> {
        standing_with(g, now, || self.policy_now())
    }

    /// Whether grant `grant` (an operator's scoped token: no person behind it), as it is now, may
    /// `action` `product`'s resource `id`: the gate would honour it ([`Access::standing`]) and its
    /// rules allow it, an `ask` being a no. What such a token set up that acts later (a search
    /// alert rule) acts only while this holds, so a token revoked, expired or idle stops it at
    /// once. `Err`: as [`Access::person_reaches`]. Blocking; never cached.
    pub fn grant_reaches(&self, grant: &str, product: &str, kind: &str, id: &str, action: Action) -> std::result::Result<bool, String> {
        let g = match self.store.get(grant) {
            Ok(g) => g,
            Err(Error::NotFound(_)) => return Ok(false),
            Err(e) => return Err(e.to_string()),
        };
        let now = code_sql::now_ms();
        if g.user.is_some() || self.standing(&g, now).map_err(|e| e.to_string())? != Standing::Honoured {
            return Ok(false);
        }
        self.allowed(&g.rules.at(now), self.resource_as(false, product, kind, id), action)
    }

    /// Whether who roll acts for in process may make `method path` now, as the gate would decide
    /// that request: `acting` is a person (`usr_…`, as their session is now: `ActAsPerson`) or a
    /// grant's id (`ActAs`: a token or a connection, and for a person's own token the person
    /// too). The catalogue's row for the route says the action and the resource, resolved as the
    /// gate resolves it; an `ask` is a no, and so is a route with no row of its own resource.
    /// What a product asks before it acts on another product's resources for someone, so a
    /// refusal comes before anything changes (roll apps' rollback with its data asks it of each
    /// database's restore route). `agent`: the request it acts for was an agent's (the gate put
    /// [`roll_auth::AgentCall`] on it), so the policy's agent rules (`agents_ask`, an agents-only
    /// `never`) hold this too, as they would the agent calling the route itself. The call itself
    /// still goes through the gate. Decided by [`Access::decide_as_gate`] (as `/check` and the
    /// simulator decide); never cached. What couldn't be decided is a no here
    /// ([`Access::try_acting_may`] tells the two apart).
    pub async fn acting_may(self: &Arc<Self>, acting: &str, agent: bool, method: &str, path: &str, body: Option<&serde_json::Value>) -> bool {
        self.try_acting_may(acting, agent, method, path, body).await.unwrap_or(false)
    }

    /// [`Access::acting_may`], for whoever would keep a no. `Err`: it couldn't be decided now (a
    /// lookup failed), which is no refusal.
    pub async fn try_acting_may(self: &Arc<Self>, acting: &str, agent: bool, method: &str, path: &str, body: Option<&serde_json::Value>) -> Result<bool> {
        // As the gate decides it (`decide_as_gate`): a person's session as it is now, or a stored
        // grant with its standing, lineage, temporary rules and the policy's guardrails.
        let subject = if acting.starts_with("usr_") { decide::Subject::Session(acting.to_string()) } else { decide::Subject::Grant(acting.to_string()) };
        let headers = axum::http::HeaderMap::new();
        let req = decide::GateRequest { method, path, headers: &headers, body, raw: None, agent };
        Ok(self.decide_as_gate(subject, req, code_sql::now_ms()).await?.outcome == roll_auth::scope::Outcome::Allow)
    }

    /// Whether `acting` (as in [`Access::acting_may`]) would still be let in on `GET path` from
    /// `ip`: what a product asks about somebody whose stream there is open (roll apps' shells,
    /// commands and tunnels). A token revoked, expired, narrowed, or from an address its list
    /// doesn't have now isn't. What only holds a request at the door is no reason to end what's
    /// open: a quota used up since, something unusual about the token, and (`on_a_yes`: a person
    /// was asked when it opened) a rule that asks. An error is no answer, never a no: a lookup
    /// that failed is one ([`roll_auth::scope::Resource::unread`]). A token past its own end is
    /// told apart, and only when it would be let in but for that ([`LetIn::RanOut`]). `secret`: the
    /// one the token came with ([`roll_auth::TokenSecret`]), which a rotation ends at once or after
    /// a while.
    pub async fn would_let_in(self: &Arc<Self>, acting: &str, secret: Option<&roll_auth::TokenSecret>, on_a_yes: bool, ip: Option<std::net::IpAddr>, path: &str) -> Result<LetIn> {
        let req = decide::GateRequest { method: "GET", path, headers: &axum::http::HeaderMap::new(), body: None, raw: None, agent: false };
        Ok(self.lets_in(acting, secret, on_a_yes, ip, req, code_sql::now_ms()).await?.0)
    }

    /// Whether `acting` (as in [`Access::would_let_in`]) would still be let in with `req`, whose
    /// body took a while (roll apps' and previews' uploads), and their rules as they are now for
    /// what the product asks itself. What's limited in time counts as at `at`: the token's end, a
    /// rule's hours, a temporary rule, an elevation. What was taken away since counts at once.
    pub async fn still_lets_in(self: &Arc<Self>, acting: &str, secret: Option<&roll_auth::TokenSecret>, on_a_yes: bool, ip: Option<std::net::IpAddr>, req: decide::GateRequest<'_>, at: i64) -> Result<Still> {
        let (answer, held) = self.lets_in(acting, secret, on_a_yes, ip, req, at).await?;
        if let LetIn::Yes(_) = answer {
            return Ok(Still::Yes(match &held {
                Some(h) => self.rules_of(h, req.method, req.path, at).await?,
                None => None,
            }));
        }
        if acting.starts_with("usr_") {
            return Ok(Still::No);
        }
        let (a, id, secret) = (self.clone(), acting.to_string(), secret.cloned());
        let gone = move || match a.store.opened_with(&id, secret.as_ref()) {
            Ok(Some((g, ends))) => Ok(ends.is_some_and(|end| end <= at) || !matches!(a.standing(&g, at)?, Standing::Honoured | Standing::ClientChanged)),
            Ok(None) | Err(Error::NotFound(_)) => Ok(true),
            Err(e) => Err(e),
        };
        Ok(match tokio::task::spawn_blocking(gone).await.map_err(|e| Error::Internal(e.to_string()))?? {
            true => Still::Gone,
            false => Still::No,
        })
    }

    /// [`Access::would_let_in`] for `req` as at `now`, and who `acting` was found to be.
    async fn lets_in(self: &Arc<Self>, acting: &str, secret: Option<&roll_auth::TokenSecret>, on_a_yes: bool, ip: Option<std::net::IpAddr>, req: decide::GateRequest<'_>, now: i64) -> Result<(LetIn, Option<decide::Held>)> {
        // One moment for all of it: a token that runs out while it's asked about is as it was.
        let mut ends = None;
        let mut subjects = Vec::new();
        if acting.starts_with("usr_") {
            subjects.push(decide::Subject::Session(acting.to_string()));
        } else {
            let (a, id, secret) = (self.clone(), acting.to_string(), secret.cloned());
            let found = move || -> Result<_> {
                let Some((g, ends)) = a.store.opened_with(&id, secret.as_ref())? else { return Ok(None) };
                let asked = if turns::is_turn(&g.created_by) { a.store.asked_within(&g.id)? } else { None };
                Ok(Some((g, ends, asked)))
            };
            let (g, its_end, asked) = match tokio::task::spawn_blocking(found).await.map_err(|e| Error::Internal(e.to_string()))? {
                Ok(Some(found)) => found,
                Ok(None) | Err(Error::NotFound(_)) => return Ok((LetIn::No, None)),
                Err(e) => return Err(e),
            };
            ends = its_end;
            // As the gate reads the list: one that doesn't parse matches no address.
            let nets = g.ip_allow;
            if !nets.is_empty() && !ip.is_some_and(|ip| store::parse_ip_allow(&nets).unwrap_or_default().iter().any(|n| n.contains(&ip))) {
                return Ok((LetIn::No, None));
            }
            subjects.push(if g.expires_at.is_some_and(|at| at <= now) { decide::Subject::PastEnd(g.id) } else { decide::Subject::Grant(g.id) });
            // A bot's turn's is never wider than the token that asked for the turn, as at the gate.
            match asked {
                Some(asked) if asked.revoked_at.is_some() => return Ok((LetIn::No, None)),
                asked => subjects.extend(asked.map(|asked| decide::Subject::Grant(asked.id))),
            }
        }
        let mut whose = None;
        for subject in subjects {
            let (d, held) = self.decide_and_hold(subject, req, now).await?;
            let stays = match d.outcome {
                roll_auth::scope::Outcome::Allow => true,
                roll_auth::scope::Outcome::Deny => false,
                // A quota and something unusual are asked about only where the rules allow. An ask
                // that no route decided is about the token itself: held until its person says so.
                roll_auth::scope::Outcome::Ask => d.quota.is_some() || d.unusual.is_some() || (on_a_yes && d.route.is_some()),
            };
            if !stays {
                return Ok((LetIn::No, None));
            }
            // The first: a bot's turn's own, not the one that asked for it.
            whose = whose.or(held);
        }
        Ok((ends.filter(|at| *at <= now).map_or(LetIn::Yes(ends), LetIn::RanOut), whose))
    }

    /// The rule a person's grant gets for what they own of `product` (`Resolvers::owned_fn`):
    /// every action on each, by id. `None`: the product registers none, they own nothing, or it
    /// couldn't be read.
    pub fn own_rule(&self, product: &str, user: &str) -> Option<roll_auth::scope::Rule> {
        self.try_own_rule(product, user).ok().flatten()
    }

    /// [`Access::own_rule`]. `Err`: what they own couldn't be read.
    fn try_own_rule(&self, product: &str, user: &str) -> std::result::Result<Option<roll_auth::scope::Rule>, String> {
        use roll_auth::scope::{Action, Effect, Resources, Rule, Selector};
        if product == "mcp" {
            return self.open_upstreams_rule(user).map_err(|e| e.to_string());
        }
        let ids = self.resolvers.owned.get(product).map_or_else(|| Ok(Vec::new()), |f| f(user))?;
        if ids.is_empty() {
            return Ok(None);
        }
        let resources = Resources::Some(ids.into_iter().map(|id| Selector::Id { id, index: None }).collect());
        Ok(Some(Rule { product: product.into(), resources, environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: Action::ALL.iter().map(|a| (*a, Effect::Allow)).collect() }))
    }
}

impl Access {
    /// Whether a person's grant has a rule of their own for `product` ([`Access::own_rule`]).
    pub fn has_own(&self, product: &str) -> bool {
        product == "mcp" || self.resolvers.owned.contains_key(product)
    }

    /// What every signed-in person reaches of the MCP gateway without a project: each
    /// deployment-wide upstream that takes their own sign-in (docs/mcp.md, "A person's own
    /// sign-in"), to read and to call its tools at whatever action they were pinned with. Never
    /// `admin` (the registry is the operator's) and never a `shared` one (its credential is the
    /// operator's). And `user`'s own upstreams (docs/mcp.md, "A person's own connections"), the
    /// same way: theirs alone. `None`: there's none.
    fn open_upstreams_rule(&self, user: &str) -> Result<Option<roll_auth::scope::Rule>> {
        use roll_auth::scope::{Action, Effect, Resources, Rule, Selector};
        let ids: Vec<String> = self.upstreams()?.into_iter().filter(|u| u.auth == upstreams::Auth::Oauth && (u.deployment_wide() || (!user.is_empty() && u.personal_to(user)))).map(|u| u.id).collect();
        if ids.is_empty() {
            return Ok(None);
        }
        let resources = Resources::Some(ids.into_iter().map(|id| Selector::Id { id, index: None }).collect());
        let actions = [Action::Read, Action::Write, Action::Delete].into_iter().map(|a| (a, Effect::Allow)).collect();
        Ok(Some(Rule { product: "mcp".into(), resources, environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions }))
    }

    /// The live tokens and connections with a rule that names `product`'s resource `id` by its
    /// id (rules an approval allowed for a while too). A rule on an id matches the resource in
    /// whatever project it's in (`roll_auth::scope`), so such a grant follows it when it goes to
    /// another owner: a product asks before one does (apps' transfers). Decoys allow nothing,
    /// and workload grants last minutes on an identity's rule: neither counts. One indexed read
    /// of the unrevoked grants whose rules name `id` at all ([`store::Store::naming_only`]: a
    /// superset, a project of that name among them), judged here. Blocking.
    pub fn naming(&self, product: &str, id: &str) -> Result<Vec<store::Grant>> {
        use roll_auth::scope::{Resources, Rule, Selector};
        let now = code_sql::now_ms();
        let names = |r: &Rule| (r.product == product || r.product == "*") && matches!(&r.resources, Resources::Some(some) if some.iter().any(|s| matches!(s, Selector::Id { id: named, .. } if named == id)));
        Ok(self.store.naming_only(product, id)?.into_iter().filter(|g| g.live(now) && !g.decoy && (g.rules.0.iter().any(names) || g.temporary.iter().any(|t| t.until > now && names(&t.rule)))).collect())
    }

    /// Revoke each of them ([`Access::naming`]), with why and an audit row each: the resource
    /// went to another owner, and they'd still reach it there. What was revoked. Blocking.
    pub fn revoke_naming(&self, product: &str, id: &str, why: &str) -> Result<Vec<store::Grant>> {
        let ids: Vec<String> = self.naming(product, id)?.into_iter().map(|g| g.id).collect();
        let mut out = Vec::new();
        for ids in ids.chunks(store::MAX_REVOKE) {
            for g in self.store.revoke_many(ids, why)? {
                self.store.audit(&store::AuditEvent {
                    id: new_id("aud"),
                    at: code_sql::now_ms(),
                    grant_id: Some(g.id.clone()),
                    grant_name: Some(g.name.clone()),
                    source: product.into(),
                    tool: None,
                    method: String::new(),
                    route: String::new(),
                    product: Some("access".into()),
                    action: Some("admin".into()),
                    resource: Some(plain(why).chars().take(200).collect()),
                    decision: "revoke".into(),
                    approval: None,
                    status: 200,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                out.push(g);
            }
        }
        Ok(out)
    }

    /// This node's share of a grant's `rate_per_minute`: the rate over the nodes serving requests,
    /// rounded up (at least one a minute). Counted in memory on each node, so the fleet as a whole
    /// allows about the rate, with no shared write per request; a client whose requests all reach
    /// one node gets that node's share.
    pub fn rate_share(&self, rate: u32) -> u32 {
        let nodes = self.nodes.get().map_or(1, |n| n()).max(1) as u32;
        rate.div_ceil(nodes).max(1)
    }

    /// A product's own leaked secrets (apps' deploy hooks, `rlk_`; previews', `rlb_` and `rpb_`): found wherever roll's are
    /// (roll code's landings, GitHub's secret scanning), revoked by `revoke`, which says what it
    /// revoked (`None`: nothing live).
    pub fn on_leaked(&self, prefix: &'static str, revoke: impl Fn(&str, &str) -> Option<String> + Send + Sync + 'static) {
        self.revokers.write().unwrap_or_else(|e| e.into_inner()).push((prefix, Box::new(revoke)));
    }

    /// Run `f` after every elevation's start (`false`) and end (`true`), from a durable outbox
    /// (rolld: roll secrets' chain rows and its member re-check): at least once each, so `f` is
    /// idempotent. A row is marked told only after every hook returned `Ok`; an `Err`, or a node
    /// that stopped first, has it run again (`store::CLAIM_MS`).
    pub fn on_elevation(&self, f: impl Fn(&store::ElevationRow, bool) -> std::result::Result<(), String> + Send + Sync + 'static) {
        self.elevation_hooks.write().unwrap_or_else(|e| e.into_inner()).push(Box::new(f));
    }

    /// Something else a person's cut-off ends ([`Access::revoke_person`]), named for its answer's
    /// counts (`sessions`: roll accounts' sign-ins; `upstream_sign_ins`: their own sign-ins to the
    /// MCP gateway's upstreams). `f` gets the person and who cut them off, says how many it ended,
    /// and is idempotent: a cut-off that failed part way is called again.
    pub fn on_person_revoked(&self, name: &'static str, f: impl Fn(String, String) -> roll_auth::BoxFuture<'static, std::result::Result<usize, String>> + Send + Sync + 'static) {
        self.person_hooks.write().unwrap_or_else(|e| e.into_inner()).push((name, Box::new(f)));
    }

    /// The hooks' names, in the order they run.
    pub(crate) fn person_hook_names(&self) -> Vec<&'static str> {
        self.person_hooks.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(n, _)| *n).collect()
    }

    /// Run the cut-off hook `name` for `user`, by `by` (none registered: `None`).
    pub(crate) fn person_hook(&self, name: &str, user: &str, by: &str) -> Option<roll_auth::BoxFuture<'static, std::result::Result<usize, String>>> {
        let hooks = self.person_hooks.read().unwrap_or_else(|e| e.into_inner());
        hooks.iter().find(|(n, _)| *n == name).map(|(_, f)| f(user.to_string(), by.to_string()))
    }

    /// A product that plants decoys of its own (roll secrets' decoy keys) hears each use, after the
    /// audit row and the mail. `f` is called on the request's task: it hands any blocking work off.
    pub fn on_decoy(&self, f: impl Fn(&DecoyUse) + Send + Sync + 'static) {
        self.decoy_hooks.write().unwrap_or_else(|e| e.into_inner()).push(Box::new(f));
    }

    /// A decoy made in process (roll secrets' decoy keys, docs/secrets.md "Decoys"): a token that
    /// allows nothing whatever `rules` say, so nobody approves it and the token policy's limits
    /// for working tokens don't apply. `user`: whose it is (they're mailed on its use), `None`
    /// for the operator's. The secret is returned this once. Blocking.
    pub fn mint_decoy(&self, name: &str, rules: Scope, created_by: &str, user: Option<&str>) -> Result<(store::Grant, String)> {
        let new = store::NewGrant { name: name.chars().take(64).collect(), rules, decoy: true, ..Default::default() };
        let made = self.store.create(&new, roll_auth::GrantKind::Token, created_by, None, user)?;
        self.store.audit(&store::AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(made.0.id.clone()),
            grant_name: Some(made.0.name.clone()),
            source: "decoy".into(),
            tool: None,
            method: "-".into(),
            route: "minted".into(),
            product: Some("access".into()),
            action: Some("write".into()),
            resource: Some(plain(created_by).chars().take(200).collect()),
            decision: "allow".into(),
            approval: None,
            status: 201,
            args: None,
            ip: None,
            duration_ms: 0,
            client: None,
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        });
        Ok(made)
    }

    /// End decoy `id` (and only a decoy), with why and an audit row: what planted it is gone.
    /// Whether it was live.
    pub fn revoke_decoy(&self, id: &str, why: &str) -> Result<bool> {
        let why: String = plain(why).chars().take(200).collect();
        let revoked = self.store.revoke_decoy(id, &why)?;
        if revoked {
            let g = self.store.get(id).ok();
            self.store.audit(&store::AuditEvent {
                id: new_id("aud"),
                at: code_sql::now_ms(),
                grant_id: Some(id.to_string()),
                grant_name: g.map(|g| g.name),
                source: "decoy".into(),
                tool: None,
                method: "-".into(),
                route: "revoked".into(),
                product: Some("access".into()),
                action: Some("write".into()),
                resource: Some(why),
                decision: "revoke".into(),
                approval: None,
                status: 200,
                args: None,
                ip: None,
                duration_ms: 0,
                client: None,
                user: None,
                connection: None,
                rule: None,
                outcome: None,
            });
        }
        Ok(revoked)
    }

    /// Secrets found where they shouldn't be (a pushed file, a public repo, a report from GitHub's
    /// secret scanning): each live grant they open is revoked at once, with why, logged, and its
    /// person (if it has one) mailed.
    /// Returns the grants revoked.
    pub fn revoke_leaked(&self, secrets: &[String], found_at: &str) -> Result<Vec<store::Grant>> {
        let mut out = Vec::new();
        for s in secrets.iter().filter(|s| checksum_ok(s)) {
            // Another product's: its revoker, and the audit log says so.
            let foreign = self.revokers.read().unwrap_or_else(|e| e.into_inner()).iter().find(|(p, _)| s.starts_with(p)).map(|(_, r)| r(s, &format!("found in {found_at}")));
            if let Some(revoked) = foreign {
                if let Some(what) = revoked {
                    tracing::warn!(what = %what, at = %found_at, "a leaked secret was revoked");
                    self.alert("secret_revoked", serde_json::json!({ "what": what, "found_at": found_at }));
                    self.store.audit(&store::AuditEvent {
                        id: new_id("aud"),
                        at: code_sql::now_ms(),
                        grant_id: None,
                        grant_name: None,
                        source: "leak".into(),
                        tool: None,
                        method: "-".into(),
                        route: "leaked".into(),
                        product: s.get(..4).and_then(|p| match p {
                            "rlk_" => Some("apps".to_string()),
                            "rlb_" | "rpb_" => Some("previews".to_string()),
                            "rlp_" => Some("accounts".to_string()),
                            "rlq_" => Some("secrets".to_string()),
                            "rlph" => Some("secrets".to_string()),
                            "rgk_" | "rgl_" => Some("agents".to_string()),
                            _ => None,
                        }),
                        action: Some("admin".into()),
                        resource: Some(format!("{what}, found in {found_at}").chars().take(300).collect()),
                        decision: "revoke".into(),
                        approval: None,
                        status: 200,
                        args: None,
                        ip: None,
                        duration_ms: 0,
                        client: None,
                        user: None,
                        connection: None,
                        rule: None,
                        outcome: None,
                    });
                }
                continue;
            }
            // An enterprise app's secret: dropped with its tokens until the operator rotates it.
            if let Some(app) = self.revoke_leaked_app(s, &format!("found in {found_at}"))? {
                tracing::warn!(app = %app.client_id, at = %found_at, "a leaked enterprise app secret was revoked");
                self.alert("secret_revoked", serde_json::json!({ "what": format!("enterprise app {} ({})", app.name, app.client_id), "found_at": found_at }));
                self.store.audit(&store::AuditEvent {
                    id: new_id("aud"),
                    at: code_sql::now_ms(),
                    grant_id: None,
                    grant_name: None,
                    source: "leak".into(),
                    tool: None,
                    method: "-".into(),
                    route: "leaked".into(),
                    product: None,
                    action: Some("admin".into()),
                    resource: Some(format!("enterprise app {} ({}), found in {found_at}", app.name, app.client_id).chars().take(300).collect()),
                    decision: "revoke".into(),
                    approval: None,
                    status: 200,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                continue;
            }
            // A decoy (docs/permissions.md, "Decoy tokens") is made to be found: it allows nothing,
            // so revoking it would only disarm it. Its use still answers as an unknown token's and
            // tells its owner and the admins; that it was seen here is on the audit log.
            if let Some(g) = self.store.by_secret(s)?.filter(|g| g.decoy && g.revoked_at.is_none()) {
                tracing::info!(grant = %g.id, at = %found_at, "a decoy token was found where it leaked: left armed");
                self.store.audit(&store::AuditEvent {
                    id: new_id("aud"),
                    at: code_sql::now_ms(),
                    grant_id: Some(g.id.clone()),
                    grant_name: Some(g.name.clone()),
                    source: "leak".into(),
                    tool: None,
                    method: "-".into(),
                    route: "leaked".into(),
                    product: Some("access".into()),
                    action: Some("admin".into()),
                    resource: Some(format!("found in {found_at}; a decoy, left armed").chars().take(300).collect()),
                    decision: "decoy".into(),
                    approval: None,
                    status: 200,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                continue;
            }
            if let Some(g) = self.store.revoke_leaked(s, &format!("found in {found_at}"))? {
                tracing::warn!(grant = %g.id, name = %g.name, at = %found_at, "a leaked token was revoked");
                self.alert_for("token_revoked", serde_json::json!({ "grant": g.id, "name": g.name, "found_at": found_at }), g.user.as_deref());
                self.tell(
                    g.user.as_deref(),
                    None,
                    format!("roll revoked your token \"{}\"", mail_name(&g.name)),
                    format!(
                        "roll revoked your token \"{}\" ({}): its secret was found where others could read it. Its page says where: {}/dashboard/access/tokens/{}\n\nMake a new one if you still need it, and keep it out of code and logs.\n",
                        mail_name(&g.name),
                        g.id,
                        self.web_url(),
                        g.id,
                    ),
                );
                self.store.audit(&store::AuditEvent {
                    id: new_id("aud"),
                    at: code_sql::now_ms(),
                    grant_id: Some(g.id.clone()),
                    grant_name: Some(g.name.clone()),
                    source: "leak".into(),
                    tool: None,
                    method: "-".into(),
                    route: "leaked".into(),
                    product: Some("access".into()),
                    action: Some("admin".into()),
                    resource: Some(found_at.chars().take(300).collect()),
                    decision: "revoke".into(),
                    approval: None,
                    status: 200,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                out.push(g);
            }
        }
        Ok(out)
    }

    /// Where approvals are posted (`notify.chat`: `{install, channel}`), if anywhere.
    fn chat_target(&self) -> Option<(String, String)> {
        let n = self.store.setting("notify").ok()??;
        let (i, c) = (n["chat"]["install"].as_str()?, n["chat"]["channel"].as_str()?);
        Some((i.to_string(), c.to_string()))
    }

    /// Keep an alert for the operator's feed (`access.alert`); a failure to keep it is logged, never
    /// the caller's error (what it alerts about already happened).
    fn alert(&self, kind: &str, data: serde_json::Value) {
        self.alert_for(kind, data, None);
    }

    /// [`Access::alert`], about a person's own token: on their feed too.
    fn alert_for(&self, kind: &str, data: serde_json::Value, user: Option<&str>) {
        if let Err(e) = self.store.record_alert(kind, &data, user) {
            tracing::warn!(error = %e, kind, "keeping an alert for the operator's feed");
        }
    }

    /// The checkup's findings that cost an audit query per token, kept for its route to answer
    /// (docs/permissions.md, "Stored findings"): `narrower` (its last 30 days needed less than its
    /// rules). Each scan checks `checkup_batch` of the recently used live tokens: never-checked
    /// ones (or checked with other rules) first, the most recently used of them first, then the
    /// longest since checked. One write keeps what it checked and drops rows of tokens no longer
    /// live; every other token keeps its last check.
    pub fn checkup_scan(&self) -> Result<()> {
        let now = code_sql::now_ms();
        let since = now - checkup::UNUSED_DAYS * 86_400_000;
        let (_, stored) = self.store.checkup_findings()?;
        let live: Vec<store::Grant> = self.store.list()?.into_iter().filter(|g| g.live(now)).collect();
        let live_ids: std::collections::HashSet<&str> = live.iter().map(|g| g.id.as_str()).collect();
        let gone: Vec<String> = stored.keys().filter(|id| !live_ids.contains(id.as_str())).cloned().collect();
        let mut recent: Vec<(&store::Grant, String)> = live.iter().filter(|g| g.last_used_at.is_some_and(|t| t >= since)).map(|g| (g, store::rules_stamp(&g.rules))).collect();
        // `None` (never checked with these rules) sorts first.
        recent.sort_by_key(|(g, stamp)| (stored.get(&g.id).filter(|c| c.stamp == *stamp).map(|c| c.computed_at), std::cmp::Reverse(g.last_used_at)));
        let mut checked = Vec::new();
        for (g, stamp) in recent.into_iter().take(self.config.checkup_batch) {
            let used = self.store.used(&g.id, since)?;
            checked.push((g.id.clone(), stamp, !used.is_empty() && tighten::tighten(&g.rules, &used) != g.rules));
        }
        self.store.keep_checkup(now, &checked, &gone)
    }

    /// Work that nobody waits for, on a thread of its own. All of it together has one database connection at a time: requests find another
    /// beside it, however long it takes.
    pub async fn in_background<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Arc<Access>) -> Result<T> + Send + 'static) -> Result<T> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.background.with(|| f(&me))).await.map_err(|e| Error::Internal(e.to_string()))?
    }

    /// The checkup's new findings since its last look (a token gone broad, unused, roaming…), kept
    /// for the operator's feed as `checkup_finding`: one node an hour (claimed in the store) scans
    /// ([`Access::checkup_scan`]: that node alone writes the stored findings), runs the operator's
    /// checkup and compares it with the set it kept last time. The first look only
    /// keeps the set (what was already there isn't news). At most 20 a look. How many.
    pub fn checkup_alerts(&self) -> Result<usize> {
        self.checkup_alerts_every(50 * 60_000)
    }

    /// [`Access::checkup_alerts`], looking again only after `every_ms` (on any node).
    pub fn checkup_alerts_every(&self, every_ms: i64) -> Result<usize> {
        const KEY: &str = "checkup_seen";
        let now = code_sql::now_ms();
        if !self.store.claim_alert("checkup_scan", now, every_ms)? {
            return Ok(0);
        }
        self.checkup_scan()?;
        let rows = api::checkup_rows(self, &api::Who::Operator)?.rows;
        let mut current = std::collections::BTreeSet::new();
        let mut found = Vec::new();
        for r in &rows {
            for f in r["findings"].as_array().into_iter().flatten().filter(|f| !checkup::NOT_NEWS.contains(&f["kind"].as_str().unwrap_or_default())) {
                let key = format!("{}:{}", r["grant"]["id"].as_str().unwrap_or_default(), f["kind"].as_str().unwrap_or_default());
                current.insert(key.clone());
                found.push((key, r, f));
            }
        }
        let before = self.store.setting(KEY)?;
        self.store.set_setting(KEY, &serde_json::json!(current))?;
        let Some(before) = before else { return Ok(0) };
        let before: std::collections::BTreeSet<String> = before.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
        let mut sent = 0;
        for (_, r, f) in found.into_iter().filter(|(k, ..)| !before.contains(k)).take(20) {
            let user = r["grant"]["id"].as_str().and_then(|id| self.store.get(id).ok()).and_then(|g| g.user);
            self.alert_for("checkup_finding", serde_json::json!({ "grant": r["grant"]["id"], "name": r["grant"]["name"], "finding": f["kind"], "why": f["why"], "fix": f["fix"] }), user.as_deref());
            sent += 1;
        }
        Ok(sent)
    }

    /// Tools whose server errors jumped lately ([`store::Store::failure_jumps`]): each kept for the
    /// operator's feed (`access.alert`), mailed to every admin and posted where approvals go. One
    /// node sends each (claimed in the store), at most once every six hours per tool. How many.
    pub async fn activity_alerts(self: &Arc<Self>) -> Result<usize> {
        // The store's reads and writes off the async workers; the mail and the chat post after.
        let due = self.in_background(|me| -> Result<Vec<(String, String, String)>> {
            let now = code_sql::now_ms();
            let every = 6 * 3_600_000;
            let recent = |tool: &str| me.store.alerted_within(&format!("activity_alert:{tool}"), now, every).unwrap_or(false);
            let mut due = Vec::new();
            for j in me.store.failure_jumps(now, &recent)? {
                let tool = j["tool"].as_str().unwrap_or_default().to_string();
                if !me.store.claim_alert(&format!("activity_alert:{tool}"), now, every)? {
                    continue;
                }
                let pct = |r: &serde_json::Value| (r.as_f64().unwrap_or(0.0) * 100.0).round() as i64;
                let (rate, usual) = (pct(&j["rate"]), pct(&j["usual"]));
                me.alert("tool_failing", serde_json::json!({ "tool": tool, "calls": j["calls"], "failed": j["failed"], "rate_pct": rate, "usual_pct": usual }));
                let line = format!("{tool} answered {} of its {} calls in the last 15 minutes with a server error ({rate}%; usually {usual}%).", j["failed"], j["calls"]);
                let subject = format!("roll MCP: {tool} is failing ({rate}% of calls)");
                due.push((tool, subject, line));
            }
            Ok(due)
        })
        .await?;
        let link = format!("Agent activity: {}/dashboard/access/audit", self.web_url());
        for (tool, subject, line) in &due {
            self.tell_admins(&format!("activity_alert:{tool}"), subject.clone(), format!("{line}\n\n{link}"));
            if let Some((chat, (install, channel))) = self.chat.get().cloned().zip(self.chat_target())
                && let Err(e) = chat.notice(install, channel, format!("roll MCP: {line} {link}")).await
            {
                tracing::warn!(error = %e, "posting a failing tool where approvals go");
            }
        }
        Ok(due.len())
    }

    /// Once a day, where approvals go: the live tokens that expire within a week (GitHub mails a
    /// week before a token expires). One node posts it (the day is claimed in the store). Whether
    /// it posted.
    pub async fn expiry_digest(self: &Arc<Self>) -> Result<bool> {
        let chat = self.chat.get().cloned().zip(self.chat_target());
        if chat.is_none() && self.people.get().is_none() {
            return Ok(false);
        }
        let now = code_sql::now_ms();
        let week = now + 7 * 86_400_000;
        // A token made to last a day or less (one a workload made for its job) knows its end.
        let mut soon: Vec<store::Grant> = self.store.list()?.into_iter().filter(|g| g.live(now) && g.expires_at.is_some_and(|e| e <= week && e - g.created_at > 86_400_000)).collect();
        if soon.is_empty() {
            return Ok(false);
        }
        if !self.store.claim_day("expiry_notice", now / 86_400_000)? {
            return Ok(false);
        }
        soon.sort_by_key(|g| g.expires_at);
        let digest = |grants: &[&store::Grant], name: fn(&str) -> String| {
            let names: Vec<String> = grants
                .iter()
                .take(20)
                .map(|g| {
                    let days = (g.expires_at.unwrap_or(now) - now).max(0) / 86_400_000;
                    format!("{} ({})", name(&g.name), if days == 0 { "today".to_string() } else if days == 1 { "tomorrow".to_string() } else { format!("in {days} days") })
                })
                .collect();
            let count = if grants.len() == 1 { "One roll token expires".to_string() } else { format!("{} roll tokens expire", grants.len()) };
            format!("{count} within a week: {}. Give one longer at {}/dashboard/access, or let it go.", names.join(", "), self.web_url())
        };
        // Each person hears of their own tokens only.
        let mut people: std::collections::BTreeMap<&str, Vec<&store::Grant>> = Default::default();
        for g in &soon {
            if let Some(u) = g.user.as_deref() {
                people.entry(u).or_default().push(g);
            }
        }
        for (user, grants) in people {
            let subject = if grants.len() == 1 { format!("Your roll token \"{}\" expires within a week", mail_name(&grants[0].name)) } else { format!("{} of your roll tokens expire within a week", grants.len()) };
            self.tell(Some(user), None, subject, format!("{}\n", digest(&grants, mail_name)));
        }
        if let Some((chat, (install, channel))) = chat {
            chat.notice(install, channel, digest(&soon.iter().collect::<Vec<_>>(), plain)).await.map_err(Error::Internal)?;
        }
        Ok(true)
    }

    /// Stop a workload token now (its identity deleted or changed): only a workload grant, with
    /// why, and an audit row. Whether it was live; an unknown or other grant is left alone.
    pub fn revoke_workload(&self, id: &str, why: &str) -> Result<bool> {
        let why: String = plain(why).chars().take(200).collect();
        let revoked = self.store.revoke_workload(id, &why)?;
        if revoked {
            let g = self.store.get(id).ok();
            self.store.audit(&store::AuditEvent {
                id: new_id("aud"),
                at: code_sql::now_ms(),
                grant_id: Some(id.to_string()),
                grant_name: g.map(|g| g.name),
                source: "workload".into(),
                tool: None,
                method: "-".into(),
                route: "revoked".into(),
                product: Some("access".into()),
                action: Some("write".into()),
                resource: Some(why),
                decision: "revoke".into(),
                approval: None,
                status: 200,
                args: None,
                ip: None,
                duration_ms: 0,
                client: None,
                user: None,
                connection: None,
                rule: None,
                outcome: None,
            });
        }
        Ok(revoked)
    }

    /// A short-lived token for a workload that proved who it is (roll secrets' identity logins: a
    /// CI job's OIDC token): `rules` within `within` (the identity's scope), for `minutes`
    /// ([`store::WORKLOAD_MINUTES`]), owned by whoever set the identity up (`user`, or the
    /// operator). The login is the authentication, so there's no caller to gate; a person who
    /// can't sign in any more gets none. Left out of the token list and the checkup, outside the
    /// tokens' caps, and pruned a day after it ends; what it does is audited as any token's, and
    /// each mint is a row.
    pub async fn mint_workload(self: &Arc<Self>, new: store::NewGrant, within: &roll_auth::scope::Scope, minutes: u32, user: Option<&str>) -> Result<(store::Grant, String)> {
        self.mint_workload_via(new, within, minutes, user, None).await
    }

    /// [`Access::mint_workload`] for a machine credential's login (`via`: its grant, which must be
    /// live): the token joins the credential's chain, and goes with it (store/bootstrap.rs).
    pub async fn mint_workload_via(self: &Arc<Self>, new: store::NewGrant, within: &roll_auth::scope::Scope, minutes: u32, user: Option<&str>, via: Option<&str>) -> Result<(store::Grant, String)> {
        if !within.covers(&new.rules) {
            return Err(Error::Forbidden("a workload's rules must be within its identity's".into()));
        }
        if let Some(u) = user {
            let people = self.people.get().cloned().ok_or_else(|| Error::Forbidden("no accounts here".into()))?;
            if people.person(u).await.map_err(Error::Internal)?.is_none() {
                return Err(Error::Forbidden("the identity's owner can't sign in".into()));
            }
        }
        let a = self.clone();
        let by = user.unwrap_or("operator").to_string();
        let (user, via) = (user.map(str::to_string), via.map(str::to_string));
        let (g, secret) = tokio::task::spawn_blocking(move || {
            let made = a.store.create_workload(&new, minutes, &by, user.as_deref(), via.as_deref())?;
            a.store.audit(&store::AuditEvent {
                id: new_id("aud"),
                at: code_sql::now_ms(),
                grant_id: Some(made.0.id.clone()),
                grant_name: Some(made.0.name.clone()),
                source: "workload".into(),
                tool: None,
                method: "-".into(),
                route: "minted".into(),
                product: Some("access".into()),
                action: Some("write".into()),
                resource: None,
                decision: "allow".into(),
                approval: None,
                status: 201,
                args: None,
                ip: None,
                duration_ms: 0,
                client: None,
                user: None,
                connection: None,
                rule: None,
                outcome: None,
            });
            Ok::<_, Error>(made)
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))??;
        Ok((g, secret))
    }

    pub(crate) fn web_url(&self) -> &str {
        self.config.web_url.trim_end_matches('/')
    }

    /// Tell every admin (a person's token waits for one), each held back by the same mail gate.
    pub(crate) fn tell_admins(self: &Arc<Self>, key: &str, subject: String, text: String) {
        let (Some(people), Ok(rt)) = (self.people.get().cloned(), tokio::runtime::Handle::try_current()) else { return };
        let (me, key) = (self.clone(), key.to_string());
        rt.spawn(async move {
            match people.admins().await {
                Ok(admins) => {
                    // Once an hour per token and admin: editing a waiting token doesn't flood them.
                    for admin in admins {
                        me.tell(Some(&admin), Some((&format!("{key}:{admin}"), 3_600_000)), subject.clone(), text.clone());
                    }
                }
                Err(e) => tracing::warn!(error = %e, "listing admins to tell"),
            }
        });
    }

    /// Mail a grant's person (a user's own token; an operator's has none), off the caller's path.
    /// Nothing without accounts or a runtime. `key`'s mail goes at most once per its interval
    /// across the fleet: claimed through the store before it's sent (no claim, no mail). At most
    /// [`MAIL_PER_HOUR`] mails a person an hour on a node besides. What's held back is on roll's
    /// pages.
    fn tell(&self, user: Option<&str>, key: Option<(&str, i64)>, subject: String, text: String) {
        let (Some(user), Some(people), Ok(rt)) = (user, self.people.get().cloned(), tokio::runtime::Handle::try_current()) else { return };
        let now = code_sql::now_ms();
        if let Some((k, every)) = key {
            // Sent from this node lately: no write needed to know.
            if self.mail_gate.lock().unwrap_or_else(|e| e.into_inner()).recent(k, every, now) {
                return;
            }
            match self.store.claim_alert(&format!("mail:{k}"), now, every) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!("a keyed mail held back (it went out lately, from some node)");
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "claiming a keyed mail: not sent");
                    return;
                }
            }
        }
        if !self.mail_gate.lock().unwrap_or_else(|e| e.into_inner()).admit(user, key, now) {
            tracing::info!("a person's mail held back (they've been mailed enough lately)");
            return;
        }
        let user = user.to_string();
        rt.spawn(async move {
            if let Err(e) = people.tell(&user, &subject, &text).await {
                tracing::warn!(error = %e, "mailing a token's person");
            }
        });
    }

    /// A decoy token was used (docs/permissions.md, "Decoy tokens"): when and from where on the
    /// token, an audit row, and its owner and the admins told (once an hour per decoy and person).
    pub fn decoy_tripped(self: &Arc<Self>, g: &store::Grant, ip: Option<String>, route: &str, client: Option<String>) {
        tracing::warn!(grant = %g.id, route = %route, "a decoy token was used");
        if let Err(e) = self.store.tripped(&g.id, ip.as_deref()) {
            tracing::warn!(error = %e, "noting a decoy's use");
        }
        self.store.audit(&store::AuditEvent {
            id: new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(g.id.clone()),
            grant_name: Some(g.name.clone()),
            source: "decoy".into(),
            tool: None,
            method: "-".into(),
            route: route.chars().take(200).collect(),
            product: None,
            action: None,
            resource: None,
            decision: "decoy".into(),
            approval: None,
            status: 401,
            args: None,
            ip: ip.clone(),
            duration_ms: 0,
            client: client.clone(),
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        });
        let name = mail_name(&g.name);
        let from = ip.as_deref().map(|i| format!(" from {i}")).unwrap_or_default();
        let subject = format!("A decoy token was used: \"{name}\"");
        let text = format!(
            "Someone used roll's decoy token \"{name}\" ({}){from}, calling {route}. Nobody should ever use it: whoever did found it where it was planted. Nothing was allowed, and they were told it isn't a valid token.\n\nIts page has when and from where: {}/dashboard/access/tokens/{}\n",
            g.id,
            self.web_url(),
            g.id,
        );
        let key = format!("decoy:{}", g.id);
        // Kept for the operator's feed at most once an hour per decoy (on any node): one prober
        // can trip it many times.
        let (now, alert_key) = (code_sql::now_ms(), format!("alert_{key}"));
        // A read first: a flood of tries costs no write each once it's been kept this hour.
        if !self.store.alerted_within(&alert_key, now, 3_600_000).unwrap_or(true) && self.store.claim_alert(&alert_key, now, 3_600_000).unwrap_or(false) {
            self.alert_for("decoy_used", serde_json::json!({ "grant": g.id, "name": g.name, "route": route.chars().take(200).collect::<String>(), "ip": ip }), g.user.as_deref());
        }
        self.tell(g.user.as_deref(), Some((&key, 3_600_000)), subject.clone(), text.clone());
        self.tell_admins(&key, subject, text);
        let used = DecoyUse { grant: g.id.clone(), ip, route: route.chars().take(200).collect(), at: code_sql::now_ms() };
        for hook in self.decoy_hooks.read().unwrap_or_else(|e| e.into_inner()).iter() {
            hook(&used);
        }
    }

    /// A token used from a network it hasn't been before, told where approvals go (GitHub and
    /// Google mail a new sign-in's place): a leaked token is used from somewhere new.
    pub fn network_notice(self: &Arc<Self>, name: &str, id: &str, user: Option<&str>, new: &store::NewNetwork) {
        let name = plain(name);
        let roams = if new.networks >= store::ROAMING { " It's used from many networks now, so this is the last message like this about it." } else { "" };
        let text = format!(
            "roll token \"{name}\" was used from a new network, {} (it's been used from {} now). Not you? Revoke it: {}/dashboard/access/tokens/{id}.{roams}",
            new.network,
            new.networks,
            self.web_url(),
        );
        if user.is_some() {
            let name = mail_name(&name);
            let mail = format!(
                "Your roll token \"{name}\" ({id}) was used from a new network, {} (it's been used from {} now). Not you? Revoke it: {}/dashboard/access/tokens/{id}\n",
                new.network,
                new.networks,
                self.web_url(),
            );
            self.tell(user, None, format!("Your roll token \"{name}\" was used from a new network"), mail);
        }
        let (Some(chat), Some((install, channel))) = (self.chat.get().cloned(), self.chat_target()) else { return };
        tokio::spawn(async move {
            if let Err(e) = chat.notice(install, channel, text).await {
                tracing::warn!(error = %e, "telling chat of a token's new network");
            }
        });
    }

    /// A new approval: posted to chat, when approvals go there, and mailed to whoever can decide it
    /// ([`deciders`]), in the background. The mail names the token, the product, the action and why
    /// it asked in roll's fixed words (`AskKind::words`), never the resource, the request's arguments
    /// or the rule (a request can name anything, and a rule's text is anyone's); one per token per
    /// ten minutes per person. A link, never a button: deciding stays in a signed-in session.
    /// Elevations mail their own approvers, and a client's change its own person.
    pub fn announce(self: &Arc<Self>, a: &store::Approval, user: Option<&str>) {
        // A bot's turn's ask is a card in its chat too (docs/code/bots.md §5.14).
        if a.state == "pending" && a.method != client_change::CLIENT_CHANGED && a.method != store::ELEVATE {
            self.told_asked(a);
        }
        if a.method != client_change::CLIENT_CHANGED && a.method != store::ELEVATE {
            self.mail_deciders(a, user);
        }
        let (Some(chat), Some((install, channel))) = (self.chat.get().cloned(), self.chat_target()) else { return };
        let (me, a) = (self.clone(), self.gated(a.clone()));
        tokio::spawn(async move {
            match chat.post(install.clone(), channel.clone(), outward(a.clone())).await {
                Ok(ts) => {
                    // A change while the post was on its way found no card to edit ([`Access::changed`]
                    // reads the reference stored here): once it's stored, the card catches up.
                    let (m, id) = (me.clone(), a.id.clone());
                    let now = tokio::task::spawn_blocking(move || {
                        m.store.set_approval_chat(&id, &serde_json::json!({ "install": install, "channel": channel, "ts": ts }))?;
                        m.store.approval(&id)
                    })
                    .await;
                    match now {
                        Ok(Ok(now)) if (&now.state, &now.approved_by) != (&a.state, &a.approved_by) => me.changed(&now),
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => tracing::warn!(error = %e, "keeping an approval's chat card"),
                        Err(e) => tracing::warn!(error = %e, "keeping an approval's chat card"),
                    }
                }
                Err(e) => tracing::warn!(error = %e, "posting an approval to chat"),
            }
        });
    }

    /// [`Access::announce`]'s mail: to each of [`deciders`], once per token per ten minutes each.
    fn mail_deciders(self: &Arc<Self>, a: &store::Approval, user: Option<&str>) {
        let (Some(people), Ok(rt)) = (self.people.get().cloned(), tokio::runtime::Handle::try_current()) else { return };
        // Only who's mailed: who decides is read again when they do.
        let gates = self.policy_now().map(|p| p.gates(a)).unwrap_or_default();
        let (me, a, user) = (self.clone(), a.clone(), user.map(str::to_string));
        rt.spawn(async move {
            // Admins only when they're who decides: a gate naming nobody counts them, and a token
            // with no person and no gate is the operator's to decide, which the admins act as.
            let admins = if gates.iter().any(|g| g.approvers.is_none()) || (gates.is_empty() && user.is_none()) {
                people.admins().await.unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "listing admins to tell of an approval");
                    Vec::new()
                })
            } else {
                Vec::new()
            };
            let name = mail_name(&a.grant_name);
            let asks = a.in_words();
            let because = a.asked_because.as_ref().map(|b| format!(" It asked because {}.", b.kind.words())).unwrap_or_default();
            let url = format!("{}/dashboard/access/approvals?id={}", me.web_url(), a.id);
            // A bot's turn's grant ("bot @rollie · btn_…"): its person asked the bot, which asks on a
            // card in their chat with it. Not a token of theirs to revoke.
            let (m, g) = (me.clone(), a.grant_id.clone());
            let turn = tokio::task::spawn_blocking(move || m.store.get(&g).is_ok_and(|g| turns::is_turn(&g.created_by))).await.unwrap_or(false);
            let bot = turn.then(|| mail_name(a.grant_name.strip_prefix("bot @").and_then(|r| r.split_whitespace().next()).unwrap_or("bot")));
            for to in deciders(&gates, user.as_deref(), &admins) {
                let own = user.as_deref() == Some(to.as_str());
                let (subject, text) = if let (true, Some(bot)) = (own, &bot) {
                    (
                        format!("@{bot} waits on your yes"),
                        format!(
                            "@{bot} asks to {asks}.{because} Its card is in your chat with @{bot}; you can also see what it asks and approve or deny it at {url}. It waits until it expires.\n",
                        ),
                    )
                } else if own {
                    (
                        format!("Your roll token \"{name}\" waits on your approval"),
                        format!(
                            "Your roll token \"{name}\" ({}) asks to {asks}.{because} See what it asks and approve or deny it at {url}; it waits until it expires.\n\nNot something you're running? Revoke the token at {}/dashboard/access/tokens/{}\n",
                            a.grant_id,
                            me.web_url(),
                            a.grant_id,
                        ),
                    )
                } else {
                    (
                        format!("roll token \"{name}\" waits on your approval"),
                        format!(
                            "roll token \"{name}\" ({}) asks to {asks}.{because} You're one of the people who can decide it. Sign in to see what it asks, and approve or deny it, at {url}; it waits until it expires.\n",
                            a.grant_id,
                        ),
                    )
                };
                me.tell(Some(&to), Some((&format!("approval:{}:{to}", a.grant_id), APPROVAL_EVERY_MS)), subject, text);
            }
        });
    }

    /// An approval changed (decided, used, expired): its chat card follows.
    pub fn changed(self: &Arc<Self>, a: &store::Approval) {
        let Some(chat) = self.chat.get().cloned() else { return };
        let (me, a) = (self.clone(), a.clone());
        tokio::spawn(async move {
            let id = a.id.clone();
            let Ok(Ok(Some(at))) = tokio::task::spawn_blocking(move || me.store.approval_chat(&id)).await else { return };
            let (Some(i), Some(c), Some(ts)) = (at["install"].as_str(), at["channel"].as_str(), at["ts"].as_str()) else { return };
            if let Err(e) = chat.update(i.into(), c.into(), ts.into(), outward(a)).await {
                tracing::warn!(error = %e, "editing an approval's chat card");
            }
        });
    }

    /// The approval cards a suspend or revoke of `g` ended ([`store::end_approvals`]: its pending
    /// approvals and its exchanged children's, decided by roll at the moment it stopped), brought
    /// up to date in chat, in the background.
    pub fn ended_cards(self: &Arc<Self>, g: &store::Grant) {
        let Some(at) = g.suspended.as_ref().map(|s| s.at).or(g.revoked_at) else { return };
        if self.chat.get().is_none() {
            return;
        }
        let (me, id) = (self.clone(), g.id.clone());
        tokio::task::spawn_blocking(move || {
            let mut family = me.store.descendants(&id).unwrap_or_default();
            family.push(id);
            for a in me.store.approvals(Some("expired"), Some(&family), 500).unwrap_or_default() {
                if a.decided_by.as_deref() == Some("roll") && a.decided_at == Some(at) {
                    me.changed(&a);
                }
            }
        });
    }

    /// Whether the policy names `user` as an approver of this pending approval (they see and
    /// decide it though it isn't their token's).
    pub fn names_approver(&self, a: &store::Approval, user: &str) -> Result<bool> {
        if a.method == client_change::CLIENT_CHANGED || a.state != "pending" {
            return Ok(false);
        }
        if a.method == store::ELEVATE {
            return self.may_approve_elevation(a, user);
        }
        Ok(self.policy_now()?.gates(a).iter().any(|g| g.approvers.as_ref().is_some_and(|l| l.iter().any(|x| x == user))))
    }

    /// A pending approval with what the policy asks of it (`gates`), for whoever reads it.
    pub fn gated(&self, mut a: store::Approval) -> store::Approval {
        if a.method == client_change::CLIENT_CHANGED {
            return a;
        }
        if a.state == "pending" && a.method == store::ELEVATE {
            a.gates = self.elevation_gated(&a);
        } else if a.state == "pending" {
            // Only what's shown: deciding reads the policy again, and doesn't go on without it.
            a.gates = self
                .policy_now()
                .map(|p| p.gates(&a))
                .unwrap_or_default()
                .into_iter()
                .map(|g| store::Gate { approved: a.approved_by.iter().filter(|b| self.rule_counts(&g, b)).count(), approvals: g.approvals, approvers: g.approvers })
                .collect();
            a.fresh_factor_required = self.needs_fresh_factor(&a);
        }
        a
    }

    /// Whether approving `a` takes a fresh second factor (docs/permissions.md, "A fresh second
    /// factor"): an `ask` for one of `FRESH_FACTOR_ACTIONS` in a protected environment. Protected
    /// is what the product says now: an environment it can't say about, or a request naming no
    /// resource or environment (it reaches every one), counts as protected; a product with no
    /// protected environments at all has none. An elevation is decided by its own policy. One yes
    /// for several actions takes it when any of them does.
    pub fn needs_fresh_factor(&self, a: &store::Approval) -> bool {
        if a.method == store::ELEVATE || a.method == client_change::CLIENT_CHANGED {
            return false;
        }
        a.parts().iter().filter(|p| roll_auth::roles::decisions::FRESH_FACTOR_ACTIONS.iter().any(|x| x.as_str() == p.action)).any(|p| {
            if let Some(f) = self.resolvers.protected.get(p.product) {
                return match (p.resource, p.environment) {
                    (Some(id), Some(env)) => f(id, env) != Ok(Some(false)),
                    _ => true,
                };
            }
            match self.resolvers.protected_whole.get(p.product) {
                Some(f) => p.resource.is_none_or(|id| f(id) != Ok(Some(false))),
                None => false,
            }
        })
    }

    /// What a fresh proof for `a` is bound to: its id and the hash of the request it decides, so
    /// a proof made for one approval never decides another.
    pub fn fresh_binding(a: &store::Approval) -> String {
        hash(&format!("roll approval\n{}\n{}", a.id, a.request_hash))
    }

    /// Where a person approves `a` on the dashboard.
    pub fn approval_url(&self, id: &str) -> String {
        format!("{}/dashboard/access/approvals?id={id}", self.web_url())
    }

    /// Decide an approval as `by`, under the policy's approval rules: when rules cover it, `by`
    /// must be an approver of one of them and never the person whose token asked, and it's approved
    /// once every rule has its approvals. Without one, one person decides.
    ///
    /// `factor`: the fresh second factor `by` proved for this approval, when it takes one (the
    /// caller checked it, bound to this approval); without one such an approval isn't approved.
    pub fn decide(&self, id: &str, approve: bool, by: &str, reason: Option<&str>, factor: Option<roll_auth::Factor>) -> Result<store::Approval> {
        counted_again(|| self.decide_once(id, approve, by, reason, factor)).inspect(|a| {
            if a.state != "pending" {
                self.told_decided(a);
            }
        })
    }

    fn decide_once(&self, id: &str, approve: bool, by: &str, reason: Option<&str>, factor: Option<roll_auth::Factor>) -> Result<store::Approval> {
        let found = self.store.approval(id)?;
        // A client's change is its connection's person's consent again, not a request.
        if found.method == client_change::CLIENT_CHANGED {
            return self.decide_client_change(&found, approve, by, reason);
        }
        if approve && factor.is_none() && self.needs_fresh_factor(&found) {
            return Err(Error::Code(403, "fresh_factor_required", format!("approving this takes a fresh passkey or authenticator code: approve it at {}", self.approval_url(id))));
        }
        // An elevation is decided by its project's policy and the approval rules covering it.
        if found.method == store::ELEVATE {
            return self.decide_elevation(id, approve, by, reason);
        }
        // Approving takes the policy as it's stored now: one that can't be read leaves the request
        // waiting. Denying asks nothing of it.
        let gates = if approve { self.policy_stored()?.gates(&found) } else { Vec::new() };
        if approve && !gates.is_empty() {
            let owner = self.store.get(&found.grant_id)?.user;
            if owner.as_deref() == Some(by) {
                return Err(Error::Forbidden("this was asked with your own token: someone else approves it".into()));
            }
            if !gates.iter().any(|g| self.rule_counts(g, by)) {
                let names: Vec<&str> = gates.iter().filter_map(|g| g.approvers.as_ref()).flatten().map(String::as_str).collect();
                return Err(Error::Forbidden(if names.is_empty() {
                    "roll's policy asks roll's admin accounts to approve this (it names nobody else): the operator's token and other people don't count".into()
                } else {
                    format!("roll's policy names who approves this: {}", names.join(", "))
                }));
            }
        }
        // An access request becomes its rule in the same write that approves it, decided anywhere.
        let rule = match crate::api::asked_for(&found) {
            Some(for_ms) if approve => Some((crate::api::rule_of(&found)?, for_ms)),
            _ => None,
        };
        let grants = rule.as_ref().map(|(r, ms)| (r, *ms, !gates.is_empty()));
        // Who counts is read now, outside the write (it asks the accounts), for everyone who has
        // approved and `by`; the write takes them only over the same approvals (else "moved", and
        // `decide` counts again: 59th review, item 3).
        let mut known: Vec<String> = found.approved_by.clone();
        known.push(by.to_string());
        let counted: std::collections::HashMap<String, Vec<bool>> = known.iter().map(|w| (w.clone(), gates.iter().map(|g| self.rule_counts(g, w)).collect())).collect();
        let enough = |who: &[String]| gates.iter().enumerate().all(|(i, g)| who.iter().filter(|w| counted.get(*w).is_some_and(|c| c[i])).count() >= usize::from(g.approvals));
        self.store.decide(id, approve, by, reason, &found.approved_by, &enough, grants, factor.map(|f| f.as_str())).map(|a| self.gated(a))
    }

    /// Whether `by` counts toward roll's approval rule `r` (docs/permissions.md, "Two-person
    /// approvals"): the one decision, for a token's approval and a person's elevation alike. A rule
    /// that names its approvers counts the names it lists (a person while they can sign in); one
    /// that names none counts the people the operator chose: roll's admin accounts, and the
    /// accounts the operator linked to chat approvers (`/v1/access/notify`); never any signed-in
    /// person, who may be another tenant's. The operator's token and chat ids count only where a
    /// rule names them: they aren't one person each (anyone may hold the token; a chat id isn't
    /// tied to an account).
    pub fn rule_counts(&self, r: &ApprovalRule, by: &str) -> bool {
        let person = |u: &str| self.people.get().and_then(|p| p.person_now(u).ok().flatten());
        match &r.approvers {
            Some(l) => l.iter().any(|x| x == by) && (!by.starts_with("usr_") || person(by).is_some()),
            None => {
                let linked = || self.store.setting("notify").ok().flatten().is_some_and(|n| n["chat"]["people"].as_object().is_some_and(|m| m.values().any(|v| v == by)));
                by.starts_with("usr_") && person(by).is_some_and(|p| p.admin || linked())
            }
        }
    }

    /// Whether `by` are enough for rule `r` ([`Access::rule_counts`] each).
    pub fn rule_met(&self, r: &ApprovalRule, by: &[String]) -> bool {
        by.iter().filter(|b| self.rule_counts(r, b)).count() >= usize::from(r.approvals)
    }

    /// A press in chat: decide, when it came from the install approvals go to and from one of the
    /// approvers the operator named. `Err` is what the person who pressed is told.
    pub async fn decide_from_chat(self: &Arc<Self>, approval: String, approve: bool, by: String, install: String) -> std::result::Result<(), String> {
        let me = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            if me.chat_target().is_none_or(|(i, _)| i != install) {
                return Err(Error::Forbidden("approvals aren't decided from this workspace".into()));
            }
            // Only the people the operator named: not everyone who can see the channel.
            let user = by.split_once(':').map_or(by.as_str(), |(_, u)| u);
            let notify = me.store.setting("notify").ok().flatten().unwrap_or_default();
            let named = notify["chat"]["approvers"].as_array().is_some_and(|a| a.iter().any(|v| v == user));
            if !named {
                return Err(Error::Forbidden("you aren't one of the people roll's operator lets approve these".into()));
            }
            // An approver the operator linked to their roll account decides as that person.
            let by = notify["chat"]["people"][user].as_str().map_or(by, str::to_string);
            // A press proves no second factor: approving what takes one is the dashboard's.
            if approve && !roll_auth::roles::decisions::FRESH_FACTOR_FROM_CHAT && me.store.approval(&approval).is_ok_and(|a| a.state == "pending" && me.needs_fresh_factor(&a)) {
                return Err(Error::Forbidden(format!("approving this takes a fresh passkey or authenticator code, which a chat button can't prove: approve it at {}", me.approval_url(&approval))));
            }
            // Nor does it confirm a recent sign-in: an access request or an elevation whose rules
            // take step-up is approved on the dashboard too.
            if approve
                && let Ok(a) = me.store.approval(&approval)
                && a.state == "pending"
                && me.widens(&a)?.is_some_and(|r| me.needs_step_up(&r))
            {
                return Err(Error::Forbidden(format!("approving this gives rules that could reveal or administer something, which takes a recent sign-in a chat button can't confirm: approve it at {}", me.approval_url(&approval))));
            }
            // Nor can someone approve what their card couldn't show them.
            if approve
                && let a = me.store.approval(&approval)?
                && a.state == "pending"
                && partial(&outward(a))
            {
                return Err(Error::Forbidden(format!("a chat card can't show all of what this does: open it in roll to see, and approve it there: {}", me.approval_url(&approval))));
            }
            let r = me.decide(&approval, approve, &by, None, None);
            // Already decided or expired: bring the card up to date as well.
            if r.is_err()
                && let Ok(a) = me.store.approval(&approval)
            {
                me.changed(&a);
            }
            r
        })
        .await
        .map_err(|e| e.to_string())?;
        match result {
            Ok(a) => {
                self.changed(&a);
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }
}

/// [`Access::standing`] with the policy read only if it's needed (`policy`: read once for a whole
/// list of grants, `crate::reach`).
pub(crate) fn standing_with<P: std::borrow::Borrow<Policy>>(g: &store::Grant, now: i64, policy: impl FnOnce() -> Result<P>) -> Result<Standing> {
    if !g.started(now) {
        return Ok(Standing::Unusable);
    }
    if g.decoy {
        return Ok(Standing::Decoy);
    }
    // Before every rule (docs/permissions.md, "Suspending a grant"): kept whole, refused.
    if g.suspended.is_some() {
        return Ok(Standing::Suspended);
    }
    let policy = policy()?;
    let policy = policy.borrow();
    Ok(if policy.idle(g, now) {
        Standing::Idle
    } else if !policy.allows_grant(g) {
        Standing::ClientNotAllowed
    } else if g.client_changed.is_some() {
        Standing::ClientChanged
    } else {
        Standing::Honoured
    })
}

/// Whether somebody with a stream open would still be let in ([`Access::would_let_in`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetIn {
    /// And when the token runs out by itself (unix ms), if it does.
    Yes(Option<i64>),
    No,
    /// The token reached its own end, then (unix ms), and that's all: but for that it would be let
    /// in.
    RanOut(i64),
}

/// Whether somebody would still be let in with a request that took a while
/// ([`Access::still_lets_in`]).
#[derive(Clone, Debug)]
pub enum Still {
    /// And their rules now. `None`: no rules decide for them (an admin's session).
    Yes(Option<decide::Rules>),
    /// They're still somebody, but not for this any more.
    No,
    /// Their token is gone: revoked, rotated away, or past its end at the moment asked about.
    Gone,
}

/// A grant's standing now ([`Access::standing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Honoured,
    /// Revoked, expired, not started yet, or waiting for an admin.
    Unusable,
    /// A decoy token: never honoured, and its use is reported.
    Decoy,
    /// Suspended (by a person, a missed access review, or its sponsor's offboarding): refused with
    /// 401 `suspended` until someone resumes it.
    Suspended,
    /// Unused longer than the policy's `max_idle_days`.
    Idle,
    /// An OAuth connection whose client the policy no longer lets connect.
    ClientNotAllowed,
    /// An OAuth connection held for its person: its client changed since they consented
    /// (docs/permissions.md, "When a client changes").
    ClientChanged,
}

/// The operator's rules for every grant (`PUT /v1/access/policy`): how long one may live, whether
/// it must expire at all, and what needs more than one person to approve.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// At most this many days from when it's made or changed (`None`: no limit).
    #[serde(default)]
    pub max_days: Option<u32>,
    /// Every grant expires (`expires_at` is required).
    #[serde(default)]
    pub require_expiry: bool,
    /// A grant not used for this many days stops working (`None`: never), as unused credentials
    /// are a risk with nothing to show for it.
    #[serde(default)]
    pub max_idle_days: Option<u32>,
    /// The most requests a minute a grant made or changed from now on may make: its
    /// `rate_per_minute` must be at or below it (`None`: no cap). A token or machine client asked
    /// for without one, or with more, is refused; a consent's connection, a step-up, an exchanged
    /// child and a product's own token get it set instead ([`Access::within_rate`]). Rate limits
    /// are per grant, so this and `max_tokens_per_person` bound what one person's grants make in
    /// all (docs/permissions.md, "Caps per person").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rate_per_minute: Option<u32>,
    /// The most live tokens and connections one person holds (1 to [`store::USER_MAX_GRANTS`],
    /// roll's own cap, which applies when it's `None`), counted in the write that makes one: past
    /// it, a 409 naming the cap and how many they have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens_per_person: Option<u32>,
    /// A person's token whose rules reach any of these (or ask for anything else) waits for an
    /// admin's approval, as GitHub's organizations approve fine-grained tokens.
    #[serde(default)]
    pub approve_people: Actions,
    /// What needs more than one approver, and whose ("Two-person approvals"): each rule covering a
    /// request is a gate it must pass.
    #[serde(default)]
    pub approval_rules: Vec<ApprovalRule>,
    /// What an agent asks a person for first, whatever its token allows: requests made through
    /// roll's MCP server that one of these covers (Stripe asks before refunds and money movement
    /// whatever the key may do). CI and scripts calling the API aren't agents here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents_ask: Vec<AskRule>,
    /// Every MCP connection made with a token or OAuth is in lockdown (`?lockdown=1`, whatever the
    /// client asks): what people who can't push wrote never reaches the model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp_lockdown: bool,
    /// Every MCP connection made with a token or OAuth sees and runs only tools that read
    /// (`?readonly=1`, whatever the client asks).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp_read_only: bool,
    /// roll's MCP server takes only grants (a token, an OAuth connection): the admin token, an
    /// admin's session and an open daemon are answered with OAuth's challenge, so every agent is
    /// held by the controls above.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp_require_grant: bool,
    /// The OAuth clients that may connect (empty: any), as Atlassian's admins list the AI clients
    /// their site allows. Each is a host (`claude.ai`, `*.example.com`: a client whose metadata
    /// document is there, or whose redirects all go there), an exact `https://` URL (a metadata
    /// document or a redirect), `localhost` (apps on a person's computer: their redirect is
    /// loopback, `roll login` too), an app's scheme (`cursor:`), or `device` (clients that sign in
    /// with a code). Checked at consent, at every token and on every request, so a connection
    /// made before stops at once and comes back if the list allows it again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oauth_clients: Vec<String>,
    /// How long a request that asks a person waits for one, in minutes (1 to 1,440; 10 when left
    /// out), as Stripe's confirmations wait a day: a background agent's (a task, a webhook
    /// subscription) needs longer than someone watching. An approval rule covering it can say its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_wait_minutes: Option<u32>,
    /// The flow guard (docs/mcp.md, "Flow guard"): an agent's call that sends data out, once its
    /// token read outside text and private data in the last hour, asks a person (`ask`, the
    /// default), is refused (`refuse`), or goes on (`off`). Calls of the API itself are never
    /// guarded: a script's flow is the code a person wrote.
    #[serde(default, skip_serializing_if = "flow::FlowGuard::is_ask")]
    pub flow_guard: flow::FlowGuard,
    /// What else the flow guard holds (docs/mcp.md, "Flow guard", "Acting on outside text"): an
    /// agent's call at one of these actions, once its token read outside text in the last hour
    /// (private data or not), asks a person as `flow_guard` says (`refuse` refuses it, `off` lets
    /// it go). `["delete"]` when left out; `[]` holds nothing more. `read` and `scan` aren't taken.
    #[serde(default, skip_serializing_if = "flow::Acts::is_default")]
    pub flow_guard_acts: flow::Acts,
    /// Unusual behaviour (docs/permissions.md, "Unusual behaviour"): a token's or agent's first use
    /// in 30 days of a product, an action or an upstream tool, or a spike against its own month, is
    /// an `unusual` alert (`alert`, the default), and asks a person first (`ask`). People's sessions
    /// and the operator's own token are never held.
    #[serde(default, skip_serializing_if = "unusual::Unusual::is_alert")]
    pub unusual: unusual::Unusual,
    /// Guardrails (docs/permissions.md, "Guardrails"): what nobody may do, whatever their grant or
    /// role allows. Checked after the grant's rules on every request the gate decides, admins'
    /// sessions and tokens included; only the operator's own token passes, as break-glass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never: Vec<guardrails::Never>,
    /// The repos `never` names, by their own ids (follow.rs): roll's to say, never in the policy.
    #[serde(skip)]
    pub repos: Arc<follow::Named>,
    /// `Some`: these of the names no server has looked up yet, so nobody knows which repo they are
    /// (follow.rs).
    #[serde(skip)]
    pub repos_unread: Option<Arc<Vec<String>>>,
    /// Admins (their sessions and their tokens) pass `never` too, as the operator's token does.
    /// Off: guardrails bind admins (decided 2026-12-01, reversible).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub exempt_admins: bool,
    /// Access reviews (docs/permissions.md, "Access reviews"): each sponsor confirms the grants
    /// they sponsor every `every_days`; one not confirmed within a quarter of that after it's due
    /// is suspended. Off when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<Reviews>,
}

/// The policy's access reviews ([`Policy::reviews`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reviews {
    /// 1 to 365 days between confirmations.
    pub every_days: u32,
    /// When reviews were turned on (unix ms; set by roll, whatever is sent): no clock starts
    /// before it, so turning reviews on finds nothing overdue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

impl Reviews {
    pub fn every_ms(&self) -> i64 {
        i64::from(self.every_days) * 86_400_000
    }

    /// A review missed: suspended once this long past due (a quarter of the period).
    pub fn grace_ms(&self) -> i64 {
        self.every_ms() / 4
    }
}

/// The longest a request waits for its people: a day.
pub const MAX_WAIT_MINUTES: u32 = 1_440;

/// Whether an `oauth_clients` host entry (`claude.ai`, `*.example.com`) names `host`.
fn host_entry_covers(entry: &str, host: &str) -> bool {
    let (host, entry) = (host.trim_end_matches('.').to_ascii_lowercase(), entry.to_ascii_lowercase());
    match entry.strip_prefix("*.") {
        // A subdomain of it, never the base itself.
        Some(base) => host.strip_suffix(base).is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => entry == host,
    }
}

/// Whether an `oauth_clients` entry covers a redirect URI (one `oauth::redirect_ok` let through).
fn entry_covers_redirect(entry: &str, redirect: &str) -> bool {
    let Ok(u) = url::Url::parse(redirect) else { return false };
    match u.scheme() {
        "https" if entry.starts_with("https://") => entry == redirect,
        "https" => u.host_str().is_some_and(|h| host_entry_covers(entry, h)),
        // Only loopback is let through over http (RFC 8252).
        "http" => entry == "localhost",
        scheme => entry.trim_end_matches("//").strip_suffix(':').is_some_and(|s| s.eq_ignore_ascii_case(scheme)),
    }
}

/// What's wrong with one `oauth_clients` entry, if anything.
fn client_entry_problem(e: &str) -> Option<&'static str> {
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') && !l.starts_with('-') && !l.ends_with('-');
    let domain = |d: &str| d.contains('.') && d.split('.').all(label);
    if e.is_empty() || e.len() > 200 || e.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Some("each is 1-200 characters with no spaces")
    } else if e == "localhost" || e == "device" {
        None
    } else if e.starts_with("https://") {
        url::Url::parse(e).ok().filter(|u| u.host_str().is_some() && u.fragment().is_none()).map_or(Some("an https URL needs a host and no fragment"), |_| None)
    } else if let Some(s) = e.trim_end_matches("//").strip_suffix(':') {
        let ok = s.len() >= 3 && s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
        let browser = matches!(s.to_ascii_lowercase().as_str(), "http" | "https" | "javascript" | "data" | "file" | "blob" | "about" | "vbscript" | "ftp" | "ws" | "wss");
        (!ok || browser).then_some("an app scheme is like cursor: (not http, https or one a browser runs)")
    } else if domain(e.strip_prefix("*.").unwrap_or(e)) {
        None
    } else {
        Some("each is a host (claude.ai, *.example.com), an https:// URL, localhost, device, or an app scheme (cursor:)")
    }
}

/// One of the policy's `agents_ask`: a product (or `*`), its actions (all when left out) and
/// environments (`prod*`; all when left out). A request about no one environment is covered.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskRule {
    pub product: String,
    #[serde(default, skip_serializing_if = "no_actions")]
    pub actions: Actions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<String>>,
    /// Only during this window, as a rule's ([`roll_auth::scope::Hours`]): "ask agents outside
    /// working hours" is the window of the night.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours: Option<roll_auth::scope::Hours>,
}

impl AskRule {
    /// Whether it covers a request: this product, action and environment, at `now` (`None`: at
    /// some time, its hours aside).
    pub fn covers(&self, product: &str, action: Action, environment: Option<&str>, now: Option<i64>) -> bool {
        (self.product == "*" || self.product == product)
            && (self.actions.is_empty() || self.actions.has(action))
            && self.hours.as_ref().zip(now).is_none_or(|(h, now)| h.holds(now))
            && match (&self.environments, environment) {
                (Some(list), Some(env)) => list.iter().any(|p| roll_auth::scope::env_covers(p, env)),
                _ => true,
            }
    }

    fn problems(&self, at: &str) -> Option<String> {
        if self.product != "*" && !roll_auth::scope::PRODUCTS.contains(&self.product.as_str()) {
            Some(format!("{at}: no product {:?}", self.product))
        } else if self.environments.as_ref().is_some_and(|l| l.is_empty() || l.len() > 20 || l.iter().any(|s| s.trim().is_empty() || s.len() > 100)) {
            Some(format!("{at}: environments are 1 to 20 names (or left out)"))
        } else {
            self.hours.as_ref().and_then(|h| h.problem()).map(|why| format!("{at}: {why}"))
        }
    }
}

/// A rule of the policy's `approval_rules`, as roll secrets' protected environments name theirs:
/// requests it covers need `approvals` approvals from `approvers` (anyone who may decide when
/// left out), never from the person whose token asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRule {
    /// A product, or `*` for every one.
    pub product: String,
    /// The actions it's about (every action when left out).
    #[serde(default, skip_serializing_if = "no_actions")]
    pub actions: Actions,
    /// The environments it's about (`eu-*` covers `eu-1`; all when left out). A request about no
    /// one environment is covered: the stricter reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<String>>,
    /// How many people must approve: 1 to 10.
    pub approvals: u8,
    /// Who may (`operator`, a person's `usr_…`, a chat approver's `slack:U…` or `discord:…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvers: Option<Vec<String>>,
    /// How long a request it covers waits for its people, in minutes (1 to 1,440): shorter for
    /// what must be decided now, longer for an agent that works unwatched. The policy's
    /// `approval_wait_minutes` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_minutes: Option<u32>,
}

fn no_actions(a: &Actions) -> bool {
    a.is_empty()
}

impl ApprovalRule {
    /// Whether it's about a request for this product, action and environment (before there's an
    /// approval to ask [`ApprovalRule::covers`] about).
    pub fn covers_request(&self, product: &str, action: &str, environment: Option<&str>) -> bool {
        (self.product == "*" || self.product == product)
            && (self.actions.is_empty() || Action::parse(action).is_some_and(|x| self.actions.has(x)))
            && match (&self.environments, environment) {
                (Some(list), Some(env)) => list.iter().any(|p| roll_auth::scope::env_covers(p, env)),
                _ => true,
            }
    }

    /// Whether it's about this approval's request: any part of it, so one yes for two actions is
    /// decided by the people of both.
    pub fn covers(&self, a: &store::Approval) -> bool {
        a.parts().iter().any(|p| self.covers_request(p.product, p.action, p.environment))
    }

    /// Whether it covers what `rule` allows (some of its actions, in some of its environments): a
    /// rule an approval remembered for a while that a gate now covers asks again.
    pub fn covers_rule(&self, rule: &roll_auth::scope::Rule) -> bool {
        (self.product == "*" || rule.product == "*" || self.product == rule.product)
            && (self.actions.is_empty() || rule.actions.keys().any(|a| self.actions.has(*a)))
            && match (&self.environments, &rule.environments) {
                (Some(gate), Some(envs)) => envs.iter().any(|e| gate.iter().any(|p| roll_auth::scope::env_covers(p, e) || roll_auth::scope::env_covers(e, p))),
                _ => true,
            }
    }

    fn problems(&self, at: &str) -> Option<String> {
        let names = |l: &Option<Vec<String>>| l.as_ref().is_some_and(|l| l.is_empty() || l.len() > 20 || l.iter().any(|s| s.trim().is_empty() || s.len() > 100 || s.contains(char::is_control)));
        if self.product != "*" && !roll_auth::scope::PRODUCTS.contains(&self.product.as_str()) {
            Some(format!("{at}: no product {:?}", self.product))
        } else if !(1..=10).contains(&self.approvals) {
            Some(format!("{at}: approvals is 1 to 10"))
        } else if self.wait_minutes.is_some_and(|m| !(1..=MAX_WAIT_MINUTES).contains(&m)) {
            Some(format!("{at}: wait_minutes is 1 to {MAX_WAIT_MINUTES}"))
        } else if names(&self.environments) || names(&self.approvers) {
            Some(format!("{at}: environments and approvers are 1 to 20 names (or left out)"))
        } else if self.approvers.as_ref().is_some_and(|l| l.len() < usize::from(self.approvals)) {
            Some(format!("{at}: it needs {} approvals but names fewer approvers", self.approvals))
        } else {
            None
        }
    }
}

/// Some actions: a list on the wire (`["reveal", "admin"]`), bits inside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Actions(u8);

impl Actions {
    pub const fn of(actions: &[Action]) -> Actions {
        let (mut bits, mut i) = (0u8, 0);
        while i < actions.len() {
            bits |= 1 << actions[i] as u8;
            i += 1;
        }
        Actions(bits)
    }
    pub fn has(self, a: Action) -> bool {
        self.0 & (1 << a as u8) != 0
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// These and `other`'s.
    pub const fn union(self, other: Actions) -> Actions {
        Actions(self.0 | other.0)
    }
}

impl serde::Serialize for Actions {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        Action::ALL.iter().filter(|a| self.has(**a)).collect::<Vec<_>>().serialize(s)
    }
}

impl<'de> serde::Deserialize<'de> for Actions {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(Actions(Vec::<Action>::deserialize(d)?.into_iter().fold(0, |bits, a| bits | (1 << a as u8))))
    }
}

impl Policy {
    /// Whether a gate covers a rule remembered for a while (it asks again).
    pub fn asks_again(&self, rule: &roll_auth::scope::Rule) -> bool {
        self.approval_rules.iter().any(|gate| gate.covers_rule(rule))
    }

    /// How long a request for this product, action and environment waits for its people: the
    /// shortest wait an approval rule covering it says, else the policy's, else 10 minutes.
    pub fn approval_wait_ms(&self, product: &str, action: &str, environment: Option<&str>) -> i64 {
        let minutes = self
            .approval_rules
            .iter()
            .filter(|r| r.covers_request(product, action, environment))
            .filter_map(|r| r.wait_minutes)
            .min()
            .or(self.approval_wait_minutes)
            .unwrap_or(10);
        i64::from(minutes.clamp(1, MAX_WAIT_MINUTES)) * 60_000
    }

    /// Whether an approval rule covers this request: its ask needs that rule's approvers, never
    /// a routine's standing approval (docs/code/bots.md §5.12).
    pub fn gated(&self, product: &str, action: &str, environment: Option<&str>) -> bool {
        self.approval_rules.iter().any(|r| r.covers_request(product, action, environment))
    }

    /// The shortest wait an approval rule covering this request says, if one does (a parked ask
    /// waits that long instead of a day: docs/permissions.md, "Parked asks").
    pub fn covering_wait_ms(&self, product: &str, action: &str, environment: Option<&str>) -> Option<i64> {
        let minutes = self.approval_rules.iter().filter(|r| r.covers_request(product, action, environment)).filter_map(|r| r.wait_minutes).min()?;
        Some(i64::from(minutes.clamp(1, MAX_WAIT_MINUTES)) * 60_000)
    }

    /// What's wrong with it, if anything.
    pub fn problems(&self) -> Option<String> {
        if self.max_days == Some(0) || self.max_idle_days == Some(0) {
            return Some("max_days and max_idle_days are at least 1 (or null for no limit)".into());
        }
        if self.reviews.as_ref().is_some_and(|r| !(1..=365).contains(&r.every_days)) {
            return Some("reviews.every_days is 1 to 365".into());
        }
        if self.max_rate_per_minute.is_some_and(|r| !(1..=rate::MAX_RATE).contains(&r)) {
            return Some(format!("max_rate_per_minute is 1 to {} (or null for no cap)", rate::MAX_RATE));
        }
        if self.max_tokens_per_person.is_some_and(|n| n == 0 || n as usize > store::USER_MAX_GRANTS) {
            return Some(format!("max_tokens_per_person is 1 to {} (or null for roll's own cap, {})", store::USER_MAX_GRANTS, store::USER_MAX_GRANTS));
        }
        if self.approval_wait_minutes.is_some_and(|m| !(1..=MAX_WAIT_MINUTES).contains(&m)) {
            return Some(format!("approval_wait_minutes is 1 to {MAX_WAIT_MINUTES}"));
        }
        if self.approval_rules.len() > 50 || self.agents_ask.len() > 50 || self.oauth_clients.len() > 50 || self.never.len() > 50 {
            return Some("at most 50 approval rules, 50 agent rules, 50 OAuth clients and 50 guardrails".into());
        }
        if self.flow_guard_acts.0.has(Action::Read) || self.flow_guard_acts.0.has(Action::Scan) {
            return Some("flow_guard_acts lists write, delete, reveal, deploy or admin (never read or scan)".into());
        }
        if let Some((e, why)) = self.oauth_clients.iter().find_map(|e| client_entry_problem(e).map(|w| (e, w))) {
            return Some(format!("oauth_clients: {e:?}: {why}"));
        }
        self.approval_rules
            .iter()
            .enumerate()
            .find_map(|(i, r)| r.problems(&format!("approval_rules[{i}]")))
            .or_else(|| self.agents_ask.iter().enumerate().find_map(|(i, r)| r.problems(&format!("agents_ask[{i}]"))))
            .or_else(|| self.never.iter().enumerate().find_map(|(i, n)| n.problems(&format!("never[{i}]"))))
    }

    /// Why a guardrail someone adds to `was` can't be: roll can't tell what it's limited to. One
    /// that was there stays and holds whatever it might be about: only the operator's own token takes
    /// a guardrail away, so an admin's other changes would be stuck behind it.
    pub fn untold_guardrail(&self, was: &Policy) -> Option<String> {
        self.never.iter().enumerate().filter(|(_, n)| !was.never.contains(n)).find_map(|(i, n)| n.untold_problem(&format!("never[{i}]")))
    }

    /// Whether `self` loosens `was`'s guardrails: an entry of `was` is gone or changed, or admins
    /// newly pass them. Only the operator's own token may (an admin, or whoever holds their session,
    /// can add guardrails, never take one away).
    pub fn loosens_guardrails(&self, was: &Policy) -> bool {
        (self.exempt_admins && !was.exempt_admins) || was.never.iter().any(|n| !self.never.contains(n))
    }

    /// The approval rules covering a request: each is a gate its approvers must pass.
    pub fn gates(&self, a: &store::Approval) -> Vec<ApprovalRule> {
        self.approval_rules.iter().filter(|r| r.covers(a)).cloned().collect()
    }

    /// Whether an agent's request about this product, action and environment asks a person first,
    /// at `now` (`None`: at some time).
    pub fn agent_asks(&self, product: &str, action: Action, environment: Option<&str>, now: Option<i64>) -> bool {
        self.agents_ask.iter().any(|r| r.covers(product, action, environment, now))
    }

    /// Whether a person's token with these rules waits for an admin.
    pub fn needs_approval(&self, rules: &Scope, ask_otherwise: bool) -> bool {
        !self.approve_people.is_empty() && (ask_otherwise || rules.0.iter().any(|r| r.actions.keys().any(|a| self.approve_people.has(*a))))
    }

    /// Whether `g` has gone unused too long: since its last use, or since it was made.
    pub fn idle(&self, g: &store::Grant, now: i64) -> bool {
        self.max_idle_days.is_some_and(|d| now - g.last_used_at.unwrap_or(g.created_at) > i64::from(d) * 86_400_000)
    }

    /// Whether `oauth_clients` lets this client connect: by its metadata document's URL or host,
    /// or (a registered client, whose name anyone may choose) by where every one of its redirects
    /// goes, since that's where its codes go; one with no redirect signs in with a code.
    pub fn allows_client(&self, c: &store::Client) -> bool {
        let list = &self.oauth_clients;
        // Machine clients (`mcl_`, store/machine.rs) and enterprise apps (`ent_`, enterprise.rs)
        // are an admin's own setup, never a client a person consents to.
        if list.is_empty() || c.id.starts_with("mcl_") || c.id.starts_with("ent_") {
            return true;
        }
        let document = url::Url::parse(&c.id).ok().filter(|u| matches!(u.scheme(), "https" | "http"));
        if let Some(u) = document
            && list.iter().any(|e| *e == c.id || (!e.contains(':') && u.host_str().is_some_and(|h| host_entry_covers(e, h))))
        {
            return true;
        }
        if c.redirect_uris.is_empty() {
            return list.iter().any(|e| e == "device");
        }
        c.redirect_uris.iter().all(|r| list.iter().any(|e| entry_covers_redirect(e, r)))
    }

    /// `allows_client` for a grant: only an OAuth connection has a client to hold to the list.
    pub fn allows_grant(&self, g: &store::Grant) -> bool {
        g.kind != "oauth" || g.client.as_ref().is_none_or(|c| self.allows_client(c))
    }
}

/// The code of a stored policy this server can't understand (one a newer roll wrote, or a damaged
/// one). Only the operator's own token writes over it.
pub const POLICY_UNREADABLE: &str = "policy_unreadable";

impl Access {
    /// The policy as it's stored now; none stored is the default one. `Err` (503): it couldn't be
    /// read, or this server can't understand it. That's never "no policy", and never kept.
    /// Approving, and changing the policy, go by this one.
    pub fn policy_stored(&self) -> Result<Policy> {
        self.stored(false)
    }

    /// [`Access::policy_stored`], its guardrails' repos as they're called now: for what is about the
    /// names themselves, since it waits for roll code (follow.rs).
    pub(crate) fn policy_followed(&self) -> Result<Policy> {
        self.stored(true)
    }

    fn stored(&self, wait: bool) -> Result<Policy> {
        let began = std::time::Instant::now();
        let (text, repos) = self.store.policy().map_err(|e| {
            tracing::warn!(error = %e, "reading roll's policy");
            guardrails::unsure()
        })?;
        let mut p: Policy = match &text {
            None => Policy::default(),
            Some(t) => serde_json::from_str(t).map_err(|e| {
                tracing::error!(error = %e, "roll's stored policy can't be understood by this server");
                Error::Code(503, POLICY_UNREADABLE, "roll can't understand the policy it has stored (a newer roll may have written it): try again in a few minutes, or set it again with the operator's own token (ROLL_ADMIN_TOKEN)".into())
            })?,
        };
        if let Some(t) = &text {
            p = self.followed(p, t, repos.as_deref(), wait);
        }
        self.policy_cache.keep_read(p.clone(), began);
        Ok(p)
    }

    /// Whether a guardrail names a repo, in the policy as this server last read it.
    pub(crate) fn names_repos(&self) -> bool {
        self.policy_cache.last(std::time::Instant::now()).is_ok_and(|p| *p.repos != Default::default() || p.repos_unread.is_some())
    }

    /// Whether a guardrail about `product` names a project, in the policy as this server last read
    /// it.
    fn guards_projects(&self, product: &str) -> bool {
        use roll_auth::scope::{Resources, Selector};
        let names = |n: &guardrails::Never| matches!(&n.resources, Resources::Some(l) if l.iter().any(|s| matches!(s, Selector::Project { .. })));
        self.policy_cache.last(std::time::Instant::now()).is_ok_and(|p| p.never.iter().any(|n| (n.product == "*" || n.product == product) && names(n)))
    }

    /// `p` is the policy as it's stored now.
    pub(crate) fn keep_policy(&self, p: Policy) {
        self.policy_cache.keep(p);
    }

    /// The policy, read now. While it can't be read the last one this server read stays in force,
    /// for an hour; `Err` (503 `unavailable`): there's none.
    pub fn policy(&self) -> Result<Policy> {
        self.policy_cache.read(|| self.policy_stored())
    }

    /// A grant read something the flow guard weighs (crate::flow): its mark, written at once the
    /// first time and then at most once a minute per node ([`store::Store::touch_due`]), so the
    /// next call sees it and a busy agent costs a write a minute. A private mark is throttled per
    /// source, so a source the grant hasn't read from in the last minute is always written. A
    /// mark's hour may end that much early. A failed write is logged: the call it follows has
    /// answered already.
    /// Whether the mark is in (written now, or recently enough): `false` when its write failed, and
    /// the answer that set it is held.
    pub async fn mark(self: &Arc<Self>, grant_id: &str, mark: flow::Mark<'_>, what: &str) -> bool {
        let key = match mark {
            flow::Mark::Untrusted => format!("flow:untrusted:{grant_id}"),
            flow::Mark::Private(source) => format!("flow:private:{grant_id}:{source}"),
        };
        // Only a mark that's in counts: a first write that failed, or one still being written by a
        // call beside this one, is written again here.
        // (With roll lowering bots' turns; off, claimed before the write, as it always was.)
        let durable = self.turn_lowering();
        if if durable { self.store.touched_lately(&key) } else { !self.store.touch_due(&key) } {
            return true;
        }
        let (a, g, w, m) = (self.clone(), grant_id.to_string(), what.to_string(), mark.as_str());
        let source = match mark {
            flow::Mark::Private(s) => Some(s.to_string()),
            flow::Mark::Untrusted => None,
        };
        let r = tokio::task::spawn_blocking(move || {
            let mark = source.as_deref().map_or(flow::Mark::Untrusted, flow::Mark::Private);
            a.store.mark(&g, mark, &w)?;
            // A bot's turn's roll code token, and the turn itself for good, marked the same before
            // the answer that set it goes out (docs/code/bots.md §5.14).
            if !a.told_marked(&g, m == "untrusted", &w) {
                return Err(crate::Error::Internal("a turn couldn't be marked as its grant is".into()));
            }
            Ok::<(), crate::Error>(())
        })
        .await;
        match r {
            Ok(Ok(())) => {
                if durable {
                    self.store.touched_now(&key);
                }
                true
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, grant = %grant_id, mark = m, "writing a flow mark");
                false
            }
            Err(e) => {
                tracing::warn!(error = %e, grant = %grant_id, mark = m, "writing a flow mark");
                false
            }
        }
    }

    /// [`Access::policy`], read at most every few seconds and by one request at a time (for the
    /// evaluator, on every request).
    pub fn policy_now(&self) -> Result<Policy> {
        // (Requests go by it: whoever of the background work is the one to read it doesn't wait for a turn first.)
        self.policy_cache.now(|| code_sql::Turns::aside(|| self.policy_stored()))
    }

    /// Whether a grant with `rules` expiring at `expires_at`, limited to `rate` requests a minute,
    /// meets the policy as it is now: roll's token policy (`max_days`, `require_expiry`,
    /// `max_rate_per_minute`; a 400) and each product's own cap on grants that reach it
    /// ([`Access::lifetime_cap`]; a 403 naming that product's policy). Every path that writes a
    /// grant's rules or lifetime, or issues a grant a new secret, asks this
    /// (tests/policy_callers.rs lists them). The policy's other cap, `max_tokens_per_person`, is a
    /// count, so the store's write that makes a grant checks it (`store::check_room`).
    pub fn meets_policy(&self, rules: &roll_auth::scope::Scope, expires_at: Option<i64>, rate: Option<u32>) -> Result<()> {
        self.check_policy(expires_at, rate)?;
        self.check_lifetime_cap(rules, expires_at)
    }

    /// Whether the policy refuses such a grant ([`Access::meets_policy`]). `Err`: that couldn't be
    /// told, so nothing ends for it.
    pub(crate) fn past_policy(&self, rules: &roll_auth::scope::Scope, expires_at: Option<i64>, rate: Option<u32>) -> Result<bool> {
        match self.meets_policy(rules, expires_at, rate) {
            Ok(()) => Ok(false),
            Err(Error::BadRequest(_) | Error::Forbidden(_)) => Ok(true),
            Err(e) => Err(e),
        }
    }

    /// Step-up (docs/permissions.md, "Step-up"): a person's session (not a token's request, which
    /// is within that token) makes or changes a grant whose `rules` need it
    /// ([`Access::needs_step_up`]) only while it proved who it is lately (`SignedIn::fresh_until`,
    /// resolved by the gate with the request). 403 `reauth_required` otherwise, as making a token
    /// is: the dashboard asks and tries again. Asked by a token's change, a consent (a device's
    /// too, and an MCP client's), an OAuth step-up, an admin's approval of a waiting token, an approval
    /// remembered, approving an access request or an elevation ([`Access::widens`]), and a new
    /// secret for existing rules (a token's or a machine client's rotation, a machine client's
    /// making); a
    /// token's making asks for a recent proof whatever its rules.
    pub(crate) fn step_up_for(&self, ext: &axum::http::Extensions, rules: &roll_auth::scope::Scope) -> Result<()> {
        let Some(u) = ext.get::<roll_auth::SignedIn>() else { return Ok(()) };
        if roll_auth::Grant::on(ext).is_some_and(|g| g.kind != roll_auth::GrantKind::Session) || u.fresh_at(code_sql::now_ms()) {
            return Ok(());
        }
        if self.needs_step_up(rules) {
            return Err(Error::ReauthRequired(
                "confirm it's you first (on your account page, or GET /v1/accounts/me/reauth): these rules could reveal or administer something (or reach a protected environment that asks for a recent sign-in), so giving them needs a sign-in or a confirmation in the last two hours".into(),
            ));
        }
        Ok(())
    }

    /// Whether giving a grant `rules` takes a fresh session ([`Access::step_up_for`]): any rule
    /// that may `reveal` or `admin` on any product, an `ask` as much as an `allow` (one approval
    /// and the token reads, and whoever approves may not be who connects it), or rules a product
    /// says reach where it asks for a recent sign-in ([`Access::step_up_reach`]: roll secrets'
    /// step-up environments). One condition for every product; `deploy` acts, it doesn't read
    /// values, so it isn't one.
    /// The rules approving `a` adds to a grant for a while: an access request's one rule, or the
    /// role an elevation asks for (`None` for an approval of one request, which adds no rule).
    /// Approving one asks step-up of them as a token's change does ([`Access::step_up_for`]).
    pub(crate) fn widens(&self, a: &store::Approval) -> Result<Option<roll_auth::scope::Scope>> {
        if a.method == store::ELEVATE {
            let role = roll_auth::roles::Role::parse(&a.action).unwrap_or(roll_auth::roles::Role::Admin);
            return Ok(Some(roll_auth::scope::Scope(roll_auth::roles::elevation_rules(a.resource.as_deref().unwrap_or_default(), role, a.environment.as_deref()))));
        }
        Ok(match crate::api::asked_for(a) {
            Some(_) => Some(roll_auth::scope::Scope(vec![crate::api::rule_of(a)?])),
            None => None,
        })
    }

    pub fn needs_step_up(&self, rules: &roll_auth::scope::Scope) -> bool {
        use roll_auth::scope::Action;
        rules.0.iter().any(|r| r.actions.contains_key(&Action::Reveal) || r.actions.contains_key(&Action::Admin)) || self.step_up_reach.get().is_some_and(|reach| reach(rules))
    }

    /// `rate` brought within the policy's `max_rate_per_minute`: what a person connects (a
    /// consent, a step-up), an exchanged child and a product's own token get the cap instead of
    /// being refused, as [`Access::within_cap`] does for lifetimes. Unchanged when there's no cap.
    pub fn within_rate(&self, rate: Option<u32>) -> Result<Option<u32>> {
        Ok(match self.policy()?.max_rate_per_minute {
            Some(cap) => Some(rate.map_or(cap, |r| r.min(cap))),
            None => rate,
        })
    }

    /// `expires_at` brought within each product's own cap on grants with `rules`
    /// ([`Access::lifetime_cap`]): a person's connection (a consent, a step-up) ends when that
    /// policy says instead of being refused. Unchanged when no cap applies.
    pub fn within_cap(&self, rules: &roll_auth::scope::Scope, expires_at: Option<i64>) -> Option<i64> {
        match self.lifetime_cap.get().and_then(|cap| cap(rules)) {
            Some((d, _)) => {
                let end = code_sql::now_ms() + i64::from(d) * 86_400_000;
                Some(expires_at.map_or(end, |e| e.min(end)))
            }
            None => expires_at,
        }
    }

    /// Each product whose own cap binds grants reaching it now, with the most days and the cap's
    /// words (the consent screen says a connection ends then). A product's grants are those with a
    /// rule on it, or on `*`.
    pub fn lifetime_caps(&self) -> Vec<(&'static str, u32, String)> {
        let Some(cap) = self.lifetime_cap.get() else { return vec![] };
        roll_auth::scope::PRODUCTS
            .iter()
            .filter_map(|p| {
                let rule = roll_auth::scope::Rule { product: (*p).to_string(), resources: roll_auth::scope::Resources::All, environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: [(roll_auth::scope::Action::Read, roll_auth::scope::Effect::Allow)].into_iter().collect() };
                cap(&roll_auth::scope::Scope(vec![rule])).map(|(d, why)| (*p, d, why))
            })
            .collect()
    }

    /// The most days a grant with `rules` may live now (roll's `max_days` and each product's cap,
    /// the shorter), for a grant made with no lifetime asked for (an enterprise app's connection).
    pub(crate) fn lifetime_days(&self, rules: &roll_auth::scope::Scope) -> Result<Option<u32>> {
        let cap = self.lifetime_cap.get().and_then(|cap| cap(rules)).map(|(d, _)| d);
        Ok([self.policy()?.max_days, cap].into_iter().flatten().min())
    }

    fn check_lifetime_cap(&self, rules: &roll_auth::scope::Scope, expires_at: Option<i64>) -> Result<()> {
        let Some((days, why)) = self.lifetime_cap.get().and_then(|cap| cap(rules)) else { return Ok(()) };
        match expires_at {
            None => Err(Error::Forbidden(format!("{why} (set expires_at)"))),
            Some(e) if e > code_sql::now_ms() + i64::from(days) * 86_400_000 => Err(Error::Forbidden(why)),
            _ => Ok(()),
        }
    }

    fn check_policy(&self, expires_at: Option<i64>, rate: Option<u32>) -> Result<()> {
        let p = self.policy()?;
        if let Some(cap) = p.max_rate_per_minute
            && rate.is_none_or(|r| r > cap)
        {
            return Err(Error::BadRequest(format!("roll's policy: a token makes at most {cap} requests a minute; set rate_per_minute to {cap} or less")));
        }
        match (expires_at, p.max_days) {
            (None, Some(d)) => Err(Error::BadRequest(format!("roll's policy: a token lives at most {d} days; set expires_at"))),
            (None, None) if p.require_expiry => Err(Error::BadRequest("roll's policy: every token expires; set expires_at".into())),
            (Some(e), Some(d)) if e > code_sql::now_ms() + i64::from(d) * 86_400_000 => {
                Err(Error::BadRequest(format!("roll's policy: a token lives at most {d} days")))
            }
            _ => Ok(()),
        }
    }
}

impl roll_auth::Grants for Access {
    /// A grant as it is now, for a product's background work (a sync a token made): `None` once
    /// it's revoked or expired, or (a person's own) once its person can't sign in, as the
    /// evaluator answers their requests. Blocking; looked up on every call.
    fn grant(&self, id: &str) -> Option<roll_auth::Grant> {
        self.try_grant(id).ok().flatten()
    }

    /// [`roll_auth::Grants::grant`], with a read that failed (the store's, or the accounts') as an
    /// error: only a grant that's really gone is `Ok(None)`.
    fn try_grant(&self, id: &str) -> std::result::Result<Option<roll_auth::Grant>, String> {
        let g = match self.store.get(id) {
            Ok(g) => g,
            Err(Error::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        // Honoured as the evaluator answers its requests ([`Access::standing`]): a decoy reaches
        // nothing, and an idle token or an OAuth client the policy no longer lists stops.
        if self.standing(&g, code_sql::now_ms()).map_err(|e| e.to_string())? != Standing::Honoured {
            return Ok(None);
        }
        if let Some(user) = g.user.as_deref() {
            let Some(people) = self.people.get() else { return Ok(None) };
            if people.person_now(user)?.is_none() {
                return Ok(None);
            }
        }
        let policy = self.policy_now().map_err(|e| e.to_string())?;
        Ok(Some(roll_auth::Grant { id: g.id.as_str().into(), name: g.name.as_str().into(), kind: g.kind(), scope: Arc::new(g.effective_rules(code_sql::now_ms(), |r| policy.asks_again(r))), user: g.user.as_deref().map(Into::into), ask_otherwise: g.ask_otherwise, consented: g.consented }))
    }

    /// A person's session grant now (their memberships), for what they made that acts later:
    /// `None` once they can't sign in. Blocking; never cached.
    fn owner(&self, id: &str) -> Option<Option<String>> {
        self.try_owner(id).ok().flatten()
    }

    fn try_owner(&self, id: &str) -> std::result::Result<Option<Option<String>>, String> {
        match self.store.get(id) {
            Ok(g) => Ok(Some(g.user)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn try_grants_of(&self, user: &str) -> std::result::Result<Vec<String>, String> {
        self.store.grant_ids_of(user).map(|ids| ids.into_iter().collect()).map_err(|e| e.to_string())
    }

    fn session(&self, user: &str) -> Option<roll_auth::Grant> {
        self.try_session(user).ok().flatten()
    }

    /// [`roll_auth::Grants::session`], with a read that failed (the accounts', or the
    /// memberships') as an error: only someone who can't sign in is `Ok(None)`.
    fn try_session(&self, user: &str) -> std::result::Result<Option<roll_auth::Grant>, String> {
        let Some(people) = self.people.get() else { return Ok(None) };
        if people.person_now(user)?.is_none() {
            return Ok(None);
        }
        self.session_grant(user, None).map(Some).map_err(|e| e.to_string())
    }

    /// [`roll_auth::Grants::try_session`] for a person's token (D19): elevated only for `roll
    /// login`'s connection.
    fn try_within(&self, grant: &roll_auth::Grant) -> std::result::Result<Option<roll_auth::Grant>, String> {
        let Some(user) = grant.user.as_deref() else { return Ok(None) };
        let Some(people) = self.people.get() else { return Ok(None) };
        if people.person_now(user)?.is_none() {
            return Ok(None);
        }
        self.within_grant(&grant.id, user).map(Some).map_err(|e| e.to_string())
    }

    /// [`roll_auth::Grants::try_elevations`]: `user`'s live elevations now, with their rules.
    fn try_elevations(&self, user: &str) -> std::result::Result<Vec<roll_auth::Elevated>, String> {
        let s = self.session(user, None).map_err(|e| e.to_string())?;
        let mut out: Vec<roll_auth::Elevated> = Vec::new();
        for t in s.elevations {
            let Some(id) = t.approval else { continue };
            match out.iter_mut().find(|e| e.approval == id) {
                Some(e) => e.rules.push(t.rule),
                None => {
                    let by = self.store.elevation_row(&id).ok().flatten().map(|r| r.approved_by).unwrap_or_default();
                    out.push(roll_auth::Elevated { rules: vec![t.rule], until: t.until, approval: id, by });
                }
            }
        }
        Ok(out)
    }

    /// [`roll_auth::Grants::try_session`] without time-boxed elevations (D16).
    fn try_standing(&self, user: &str) -> std::result::Result<Option<roll_auth::Grant>, String> {
        let Some(people) = self.people.get() else { return Ok(None) };
        if people.person_now(user)?.is_none() {
            return Ok(None);
        }
        self.standing_grant(user).map(Some).map_err(|e| e.to_string())
    }
}

/// Whether `maker` may hand out `scope` (it never makes a token stronger than itself).
pub fn may_grant(maker: Option<&roll_auth::Grant>, scope: &Scope) -> bool {
    maker.is_none_or(|g| g.scope.covers(scope))
}
