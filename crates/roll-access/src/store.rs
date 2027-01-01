//! Grants, their secrets, approvals, the audit log and OAuth clients and codes, in one `code_sql`
//! database (docs/permissions.md, "Storage"). Every read-then-write is one [`Db::write`]
//! closure, so nodes sharing the system database need no leases. Tokens are stored as their
//! SHA-256 only, and looked up on every request: nothing here caches who a token is.

use crate::{Error, Result, hash, new_id, new_secret};
use code_sql::{Db, OptionalExtension, params};
use roll_auth::GrantKind;
use roll_auth::scope::Scope;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use serde_json::{Value, json};

mod device;
pub use device::{DEVICE_TTL_MS, DeviceRequest, normalize_user_code, show_user_code};
mod tasks;
mod machine;
mod bootstrap;
mod reach;
mod exchange;
mod elevations;
pub use elevations::{CLAIM_MS, ELEVATE, ELEVATION_STATES, UNCONFIRMED_MS, ELEVATION_WAIT_MS, ELEVATIONS_PER_PERSON, ELEVATIONS_ROUTE, ElevationAsk, ElevationRow, session_of};
mod sponsors;
pub use sponsors::{Reviewed, review_due_at};
mod people;
pub use people::PersonRevoked;
mod quota;
mod usage;
mod list;
pub use list::{Cursor, LIST_LIMIT, LIST_LIMIT_MAX, ListQuery, Status};
pub use quota::{Over, Settled, day_of, resets_at, rule_key};
pub use exchange::{CHILD_MAX_MS, EXCHANGED, MAX_EXCHANGE_DEPTH, MAX_LIVE_CHILDREN, parent_of};
pub(crate) use exchange::{end_approvals, revoke_children};
pub use exchange::{ENDED_CUT_OFF, ENDED_PERSON, ENDED_REVOKED, ENDED_SUSPENDED};
pub use bootstrap::{BOOTSTRAP_MINUTES, BOOTSTRAP_PREFIX, ChainSecret, ChainState, Issued, MACHINE_HOURS, MACHINE_PREFIX, Machine, Presented};
pub use machine::{CLIENT_SECRET_PREFIX, ClientKey, ListedClient, MAX_TRUSTING, MachineClient, TrustedIdentity};
pub use tasks::{McpTask, TASK_STALE_MS, TASK_TTL_MS, TASKS_PER_OWNER, TaskUpdate, iso};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS grants (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    rules TEXT NOT NULL,
    expires_at INTEGER,
    ip_allow TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER,
    last_used_ip TEXT,
    revoked_at INTEGER,
    client_id TEXT,
    rate_per_minute INTEGER,
    user_id TEXT,
    revoked_why TEXT,
    temp_rules TEXT,
    ask_otherwise INTEGER,
    not_before INTEGER,
    pending INTEGER,
    approved_at INTEGER,
    decided_by TEXT,
    hint TEXT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS grant_secrets (
    hash TEXT PRIMARY KEY,
    grant_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    expires_at INTEGER,
    created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS grant_secrets_grant ON grant_secrets (grant_id);
CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    grant_id TEXT NOT NULL,
    grant_name TEXT NOT NULL,
    product TEXT NOT NULL,
    action TEXT NOT NULL,
    resource TEXT,
    method TEXT NOT NULL,
    route TEXT NOT NULL,
    path TEXT NOT NULL,
    summary TEXT NOT NULL,
    args TEXT,
    tool TEXT,
    request_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    reason TEXT,
    created_at INTEGER NOT NULL,
    decided_at INTEGER,
    decided_by TEXT,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS approvals_state ON approvals (state, created_at);
CREATE INDEX IF NOT EXISTS approvals_request ON approvals (grant_id, request_hash);
CREATE TABLE IF NOT EXISTS grant_networks (
    grant_id TEXT NOT NULL,
    network TEXT NOT NULL,
    first_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL,
    PRIMARY KEY (grant_id, network)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS audit (
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    grant_id TEXT,
    grant_name TEXT,
    source TEXT NOT NULL,
    tool TEXT,
    method TEXT NOT NULL,
    route TEXT NOT NULL,
    product TEXT,
    action TEXT,
    resource TEXT,
    decision TEXT NOT NULL,
    approval TEXT,
    status INTEGER NOT NULL,
    args TEXT,
    ip TEXT,
    duration_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS audit_at ON audit (at);
CREATE INDEX IF NOT EXISTS audit_grant ON audit (grant_id, at);
CREATE INDEX IF NOT EXISTS audit_resource ON audit (resource, at);
CREATE TABLE IF NOT EXISTS oauth_clients (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    uri TEXT,
    redirect_uris TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS oauth_client_logos (
    client_id TEXT PRIMARY KEY,
    logo TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS access_alerts (
    seq INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS oauth_step_ups (
    id TEXT PRIMARY KEY,
    grant_id TEXT NOT NULL,
    rule TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS oauth_step_ups_grant ON oauth_step_ups (grant_id, expires_at);
CREATE TABLE IF NOT EXISTS oauth_codes (
    hash TEXT PRIMARY KEY,
    client_id TEXT NOT NULL,
    grant_id TEXT NOT NULL,
    redirect_uri TEXT NOT NULL,
    challenge TEXT NOT NULL,
    resource TEXT,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS oauth_devices (
    hash TEXT PRIMARY KEY,
    user_code TEXT NOT NULL UNIQUE,
    client_id TEXT NOT NULL,
    scope TEXT,
    network TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    polled_at INTEGER,
    grant_id TEXT,
    denied INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
-- MCP tasks (store/tasks.rs): a tool call that outlasts its request, polled from any node.
CREATE TABLE IF NOT EXISTS mcp_tasks (
    id_hash TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    tool TEXT NOT NULL,
    status TEXT NOT NULL,
    status_message TEXT,
    input TEXT,
    result TEXT,
    error TEXT,
    cancel INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS mcp_tasks_owner ON mcp_tasks (owner, status);
-- Machine clients' JWT assertion ids, refused when seen again (store/machine.rs).
CREATE TABLE IF NOT EXISTS client_jtis (
    client_id TEXT NOT NULL,
    jti TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (client_id, jti)
) WITHOUT ROWID;
";

/// A grant's secret prefixes: scoped tokens, OAuth access and refresh tokens.
pub const TOKEN_PREFIX: &str = "rlt_";
/// Live workload grants at most (an identity's logins: a CI job each), apart from tokens' caps.
pub const MAX_WORKLOADS: usize = 10_000;
/// Live workload grants one owner's identities hold at most, so one busy pipeline doesn't take
/// everyone's room.
pub const OWNER_MAX_WORKLOADS: usize = 1_000;
/// The workload grants those two caps count: live ones outside any machine's chain. A chain's
/// bootstrap token and credentials live until their machine is gone, and a fleet's machines log in
/// for good, so they'd fill the room every CI login shares: their caller caps the chains per
/// identity (roll secrets' `machine_chains`, store/bootstrap.rs), and a chain's logins are capped
/// per chain ([`CHAIN_MAX_LOGINS`]), so a maker's 900 machines leave their own CI its 1,000.
const COUNTED_WORKLOADS: &str = "kind = 'workload' AND revoked_at IS NULL AND expires_at > ? AND chain IS NULL";
/// Login tokens one machine (a chain) holds at most that are live now (not revoked, not yet ended:
/// an ended one frees its place at once): one, the next it logs in for before that one ends, and a
/// few lost answers retried. Not one per process: roll's CLI keeps the machine's login beside its
/// credential, and every process on the machine reuses it until a quarter of its life is left.
pub const CHAIN_MAX_LOGINS: usize = 5;
/// How long a workload grant lives, in minutes.
pub const WORKLOAD_MINUTES: std::ops::RangeInclusive<u32> = 5..=60;
pub const ACCESS_PREFIX: &str = "rlo_";
pub const REFRESH_PREFIX: &str = "rlf_";

/// An OAuth access token lives an hour; a refresh token 30 days from its last use.
pub const ACCESS_TTL_MS: i64 = 3600 * 1000;
pub const REFRESH_TTL_MS: i64 = 30 * 24 * 3600 * 1000;
/// A spent refresh token presented again this soon after its use is a client retrying (a lost
/// answer), not a stolen copy: refused, without revoking the connection.
pub const REFRESH_GRACE_MS: i64 = 30 * 1000;
/// An authorization code is good for one minute, once.
pub const CODE_TTL_MS: i64 = 60 * 1000;
/// A step-up waits this long for the person to allow it on the consent screen.
pub const STEP_UP_TTL_MS: i64 = 10 * 60 * 1000;
/// `last_used_at` is written at most this often per grant.
const TOUCH_MS: i64 = 60 * 1000;
/// Live grants kept at most, and per person.
pub const MAX_GRANTS: usize = 10_000;
pub const USER_MAX_GRANTS: usize = 100;
/// The grants those two caps count (`?` is now): every one not revoked but workloads, and an
/// exchanged child ([`Store::create_child`]) only until it ends, since it ends within the hour and
/// nothing else would ever free its place.
const COUNTED_GRANTS: &str = "revoked_at IS NULL AND kind <> 'workload' AND (parent IS NULL OR expires_at > ?)";

/// The setting that says which repos the policy's guardrails name (follow.rs).
const POLICY_REPOS: &str = "policy_repos";

/// The policy and which repos its guardrails name, as they're stored: one read, so they belong together.
fn policy_texts(c: &code_sql::Conn<'_>) -> Result<(Option<String>, Option<String>)> {
    let mut all: std::collections::HashMap<String, String> =
        c.query("SELECT key, value FROM settings WHERE key IN (?, ?)", ["policy", POLICY_REPOS], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect();
    Ok((all.remove("policy"), all.remove(POLICY_REPOS)))
}

/// Room for one more grant of `user`'s (`None`: no person's), inside the write that makes it:
/// everyone's [`MAX_GRANTS`], and a person's [`USER_MAX_GRANTS`] or the policy's
/// `max_tokens_per_person` when it's lower (docs/permissions.md, "Caps per person"), the policy
/// read in the same transaction as the count.
pub(crate) fn check_room(c: &code_sql::Conn<'_>, user: Option<&str>, now: i64) -> Result<()> {
    // Live ones: a revoked token doesn't keep a place.
    let count: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE {COUNTED_GRANTS}"), [now], |r| r.get(0))?;
    if count as usize >= MAX_GRANTS {
        return Err(Error::Conflict(format!("at most {MAX_GRANTS} tokens: revoke some first")));
    }
    // One person never fills everyone's room.
    let Some(u) = user else { return Ok(()) };
    let theirs: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE user_id = ? AND {COUNTED_GRANTS}"), params![u, now], |r| r.get(0))?;
    let policy: Option<String> = c.query_row("SELECT value FROM settings WHERE key = 'policy'", (), |r| r.get(0)).optional()?;
    // Its one field, so a policy a newer roll stored (which this one can't read whole) still caps.
    let policy = policy.map(|v| serde_json::from_str::<Value>(&v)).transpose().map_err(|_| crate::guardrails::unsure())?;
    let cap = policy.and_then(|p| p["max_tokens_per_person"].as_u64()).and_then(|n| u32::try_from(n).ok());
    if let Some(cap) = cap.filter(|n| (*n as usize) < USER_MAX_GRANTS)
        && theirs >= i64::from(cap)
    {
        return Err(Error::Conflict(format!(
            "roll's policy: a person holds at most {cap} live tokens and connections, and you have {theirs}: revoke ones you don't use first (on the Connections page, or with roll token revoke <id>)"
        )));
    }
    if theirs as usize >= USER_MAX_GRANTS {
        return Err(Error::Conflict(format!("a person has at most {USER_MAX_GRANTS} live tokens and connections: revoke some first")));
    }
    Ok(())
}

/// A registered client's id prefix: the client itself, signed (`Store::register_client`).
pub const CLIENT_PREFIX: &str = "rlc_";
/// roll's own CLI (`roll login`): the one first-party client, built into every deployment and
/// never registered, so no registration (`rlc_…`) or metadata document (a URL) can be it. Its
/// redirects are loopback IP literals only, on any port (RFC 8252 7.3; never `localhost`, 8.3), and
/// it signs devices in too (RFC 8628).
pub const CLI_CLIENT_ID: &str = "roll-cli";

/// [`CLI_CLIENT_ID`]'s client.
pub fn cli_client() -> Client {
    let redirect_uris = ["http://127.0.0.1/callback", "http://[::1]/callback"].map(String::from).to_vec();
    Client { id: CLI_CLIENT_ID.into(), name: "roll CLI".into(), uri: None, redirect_uris, created_at: 0, last_used_at: None, facts: None }
}

/// Whether `c` is roll's own CLI: only it is offered, or may be given, the `developer` preset's
/// rules (limited to environments that aren't protected, revealing there without asking; #354).
pub fn first_party(c: &Client) -> bool {
    c.id == CLI_CLIENT_ID
}
/// How long a registered client's id works before a person consents to it: long, because clients
/// keep their registration and only register again when told it's gone.
pub const UNCONSENTED_CLIENT_MS: i64 = 90 * 24 * 3600 * 1000;
/// A registered client's name, URI and redirect URIs together, at most (its id carries them, and
/// is kept as a key once consented: under Postgres's index row limit).
pub const MAX_CLIENT_PAYLOAD: usize = 1500;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Grant {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub rules: Scope,
    pub expires_at: Option<i64>,
    /// It works only from then on (unix ms); before, it's refused as an unknown token is.
    pub not_before: Option<i64>,
    pub ip_allow: Vec<String>,
    pub created_by: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub last_used_ip: Option<String>,
    pub revoked_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<Client>,
    /// Requests a minute it may make, per node (`None`: no limit).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_per_minute: Option<u32>,
    /// A signed-in user's own token (`usr_…`): it acts as them. `None`: the operator's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Why roll revoked it ("found in acme/site: .env"), when roll did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_why: Option<String>,
    /// Rules a person allowed for a while when approving one of its requests, each until a time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub temporary: Vec<TempRule>,
    /// What its rules don't allow asks a person instead of being refused ("ask for anything else").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ask_otherwise: bool,
    /// A person's token an admin hasn't approved yet: it doesn't work until they do.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// When an admin approved it (none: never asked, e.g. made before the policy asked).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<i64>,
    /// Who approved or denied it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// What its secret looks like (`rlt_…a1b2`: its prefix and last four), to match a token found
    /// in a config or a leak report to its row, as Stripe lists keys. A scoped token's only: an
    /// OAuth connection's tokens change every hour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The access token it was looked up by is for roll's MCP server only (its audience, RFC 8707):
    /// the gate honours it at `/v1/mcp` and for the calls that server makes, never on the API
    /// directly. Set by [`Store::by_secret`]; never stored on the grant.
    #[serde(skip)]
    pub mcp_only: bool,
    /// The access token it was looked up by is bound to this DPoP key (its SHA-256 JWK
    /// thumbprint, RFC 9449's `cnf.jkt`): the gate honours it only with a proof by that key
    /// (`crate::dpop`). Set by [`Store::by_secret`]; never stored on the grant.
    #[serde(skip)]
    pub dpop_jkt: Option<String>,
    /// The access token it was looked up by: what [`Store::opened_with`] tells it by later. None
    /// for a plain token's secret. Set by [`Store::by_secret`]; never stored on the grant.
    #[serde(skip)]
    pub access: Option<roll_auth::AccessToken>,
    /// A decoy: never allows; any use is reported (docs/permissions.md, "Decoy tokens").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub decoy: bool,
    /// Narrowed to reading for this request (`scope=read-only`): never asks.
    #[serde(skip)]
    pub read_only: bool,
    /// Narrowed so ([`Grant::read_only`]): where each of `rules` is in the stored rules, and those
    /// rules' hash, for naming the one that decided ([`Grant::decided`]).
    #[serde(skip)]
    pub narrowed: Option<(Vec<usize>, String)>,
    /// Its person signed the client in themselves, on the consent screen or by approving its
    /// device code ([`roll_auth::Grant::consented`]). Written once, when the grant is made:
    /// nothing a client sends later (a refresh, a step-up, an assertion) changes it.
    #[serde(skip)]
    pub consented: bool,
    /// What it read lately that the flow guard weighs (docs/mcp.md, "Flow guard"): outside text
    /// and private data, each with when and what. Read with the grant, never cached.
    #[serde(skip)]
    pub taint: crate::flow::Taint,
    /// An OAuth connection whose client changed since its person consented: held until they decide
    /// (docs/permissions.md, "When a client changes"). Read with the grant, never cached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_changed: Option<crate::client_change::Change>,
    /// The person (`usr_…`) who answers for a grant no person owns (docs/permissions.md,
    /// "Sponsors"): an operator's token, machine client or connection. A person's own grant has
    /// none ([`Grant::sponsorable`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sponsor: Option<String>,
    /// Stopped for now, everything kept ("Suspending a grant"): refused at the gate with 401
    /// `suspended` until someone resumes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suspended: Option<Suspension>,
    /// When its sponsor last confirmed it (or it was given one, or resumed): an access review's
    /// clock ("Access reviews").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<i64>,
}

/// Why and since when a grant is suspended ([`Grant::suspended`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Suspension {
    pub at: i64,
    /// [`SUSPENDED_ADMIN`], [`SUSPENDED_PERSON`], [`SUSPENDED_REVIEW`], [`SUSPENDED_OFFBOARDED`] or
    /// [`SUSPENDED_ORG`].
    pub why: String,
    /// Who: `operator`, a person (`usr_…`), a token (`tok_…`), or `roll`.
    pub by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// An admin (the operator, an admin's session, a token of no person's with `admin` on `access`)
/// suspended it: only an admin resumes it.
pub const SUSPENDED_ADMIN: &str = "admin";
/// Its owner or sponsor suspended it (themselves, or with a token of theirs): they may resume it.
pub const SUSPENDED_PERSON: &str = "person";
/// Its sponsor didn't confirm it in time (an access review's grace ran out): they, or an admin,
/// resume it, and confirming it resumes it too.
pub const SUSPENDED_REVIEW: &str = "review_missed";
/// Its sponsor was offboarded: an admin gives it a new sponsor (which resumes it) or resumes it.
pub const SUSPENDED_OFFBOARDED: &str = "sponsor_offboarded";
/// One of the owners or admins of the org it stays inside suspended it (docs/permissions.md, "Org
/// admins"): its owner or sponsor may resume it, as a roll admin may; the org admin never does.
pub const SUSPENDED_ORG: &str = "org_admin";

/// Who an access token is for (`grant_secrets.audience`): `None`, roll's whole API.
pub const AUDIENCE_MCP: &str = "mcp";

/// Why a live token isn't honoured yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotYet {
    /// An admin hasn't approved it.
    Pending,
    /// It starts at this time (unix ms).
    Starts(i64),
}

/// A rule allowed for a while (an approval's "for an hour").
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TempRule {
    pub rule: roll_auth::scope::Rule,
    /// Unix ms.
    pub until: i64,
    /// The approval that allowed it (it can be taken back by this id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    /// Its approval met roll's policy's approval rules (an access request two people approved):
    /// those gates don't make it ask again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gated: bool,
}

impl Grant {
    /// What it may do at `now`: its rules, and the temporary ones still live, each rule's hours
    /// decided for `now` ([`Scope::at`]). Decisions use this; making tokens (`check_within`) uses
    /// `rules` alone, so a while never becomes for good, nor a window all day.
    ///
    /// `asks_again`: a rule for a while that roll's policy now asks several people for (a gate
    /// covers it) asks again instead of allowing, so a gate added later isn't skipped.
    pub fn effective_rules(&self, now: i64, asks_again: impl Fn(&roll_auth::scope::Rule) -> bool) -> Scope {
        self.effective(now, asks_again).0
    }

    /// [`Grant::effective_rules`], and the approval of each temporary rule after the grant's own,
    /// in order: what [`Grant::decided`] names.
    pub fn effective(&self, now: i64, asks_again: impl Fn(&roll_auth::scope::Rule) -> bool) -> (Scope, Vec<Option<String>>) {
        let mut s = self.rules.clone();
        let mut approvals = Vec::new();
        s.0.extend(self.temporary.iter().filter(|t| t.until > now).filter_map(|t| {
            let mut r = t.rule.clone();
            if !t.gated && asks_again(&r) {
                // A read-only token never asks: the rule just doesn't apply.
                if self.read_only {
                    return None;
                }
                r.actions.values_mut().for_each(|e| *e = roll_auth::scope::Effect::Ask);
            }
            approvals.push(t.approval.clone());
            Some(r)
        }));
        (s.at(now), approvals)
    }

    /// What rule `i` of `scope` is, `scope` and `temporary` being what [`Grant::effective`] made
    /// of this grant (with rules added after it, such as a person's own, named as the session's).
    pub fn decided(&self, scope: &Scope, temporary: &[Option<String>], i: usize) -> Option<crate::decided::Decided> {
        use crate::decided::Decided;
        let text = scope.0.get(i)?.clone();
        let own = self.rules.0.len();
        if self.kind == "session" {
            // Past its standing rules: a time-boxed elevation's (docs/members-v1-1.md).
            if i >= own {
                return Some(Decided::Elevation { approval: temporary.get(i - own)?.clone(), text });
            }
            return Some(Decided::Session { text });
        }
        if i < own {
            let (index, hash) = match &self.narrowed {
                Some((at, hash)) => (*at.get(i)?, hash.clone()),
                None => (i, crate::decided::rules_hash(&self.rules)),
            };
            return Some(Decided::Rule { index, hash, text });
        }
        Some(Decided::Temporary { approval: temporary.get(i - own)?.clone(), text })
    }

    pub fn kind(&self) -> GrantKind {
        match self.kind {
            "oauth" => GrantKind::Oauth,
            "session" => GrantKind::Session,
            _ => GrantKind::Token,
        }
    }

    /// Not revoked, not expired (it may not have started: [`Grant::usable`]).
    pub fn live(&self, now: i64) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|e| e > now)
    }

    /// Narrowed to reading: every rule (and every rule an approval allowed for a while) keeps only
    /// `read`, and nothing asks. A read-only access token's grant, as the evaluator sees it.
    pub fn read_only(&mut self) {
        let narrow = |r: &mut roll_auth::scope::Rule| r.actions.retain(|a, e| *a == roll_auth::scope::Action::Read && *e == roll_auth::scope::Effect::Allow);
        let hash = crate::decided::rules_hash(&self.rules);
        self.rules.0.iter_mut().for_each(narrow);
        let at = self.rules.0.iter().enumerate().filter(|(_, r)| !r.actions.is_empty()).map(|(i, _)| i).collect();
        self.narrowed = Some((at, hash));
        self.rules.0.retain(|r| !r.actions.is_empty());
        self.temporary.iter_mut().for_each(|t| narrow(&mut t.rule));
        self.temporary.retain(|t| !t.rule.actions.is_empty());
        self.ask_otherwise = false;
        self.read_only = true;
    }

    /// Honoured now: live, past its `not_before`, and not suspended.
    pub fn usable(&self, now: i64) -> bool {
        self.started(now) && self.suspended.is_none()
    }

    /// Live, approved and past its `not_before`: [`Grant::usable`] but for a suspension, which the
    /// gate answers as its own refusal (`crate::Standing::Suspended`).
    pub fn started(&self, now: i64) -> bool {
        self.live(now) && !self.pending && self.not_before.is_none_or(|b| b <= now)
    }

    /// No person owns it, so a person answers for it as its sponsor: not a person's own (they
    /// answer for it already, and offboarding ends it), not a workload's (minutes long, fixed),
    /// not a decoy (it never works).
    pub fn sponsorable(&self) -> bool {
        self.user.is_none() && self.kind != "workload" && !self.decoy
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Client {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    pub redirect_uris: Vec<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// What it says it is, as kept (JSON; `crate::client_change`): a connection remembers this
    /// when its person consents, and is held when the client says something else. `None`: roll's
    /// CLI and machine clients, which no person consents to as a third party.
    #[serde(skip)]
    pub facts: Option<String>,
}

/// Who connects an OAuth client: who consented, and whose own grant it is (`None`: the operator's).
#[derive(Clone, Copy, Debug)]
pub struct Issuer<'a> {
    pub created_by: &'a str,
    pub user: Option<&'a str>,
}

/// What a consent's grant must be, checked before its write.
fn check_oauth_grant(new: &NewGrant) -> Result<()> {
    check_name(&new.name)?;
    check_rules(&new.rules)?;
    parse_ip_allow(&new.ip_allow)?;
    check_rate(new.rate_per_minute)
}

/// How an OAuth client's grant came to be ([`Grant::consented`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignedIn {
    /// Its person allowed it themselves: the consent screen, or a device code they approved.
    ByPerson,
    /// Made for automation with a credential of its own (a machine client): nobody signs in.
    Machine,
}

/// An OAuth client's grant, inside a write: unusable (no secret) until its code or device
/// request is exchanged (or, a machine client's, until it asks for a token). The client is kept
/// from then on (its signed id stops working after a day, a kept client doesn't).
fn insert_oauth_grant(c: &code_sql::Conn<'_>, grant_id: &str, client: &Client, new: &NewGrant, by: Issuer<'_>, signed_in: SignedIn, now: i64) -> Result<()> {
    let Issuer { created_by, user } = by;
    // Only a person consents: the operator's own connection (no `user`) has no personal anything.
    let consented = signed_in == SignedIn::ByPerson && user.is_some();
    // The same room a token takes: everyone's, and its person's.
    check_room(c, user, now)?;
    let uris = serde_json::to_string(&client.redirect_uris).unwrap_or_default();
    c.execute("INSERT INTO oauth_clients (id, name, uri, redirect_uris, created_at, facts) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING", params![client.id, client.name, client.uri, uris, now, client.facts])?;
    let rules = serde_json::to_string(&new.rules).unwrap_or_default();
    let ip = serde_json::to_string(&new.ip_allow).unwrap_or_default();
    // The client as its person saw it when they consented (docs/permissions.md, "When a client
    // changes"): a machine client's is nobody's to consent to.
    let seen = client.facts.as_deref().filter(|_| signed_in == SignedIn::ByPerson);
    c.execute(
        "INSERT INTO grants (id, name, kind, rules, expires_at, not_before, ip_allow, created_by, created_at, client_id, rate_per_minute, user_id, ask_otherwise, pending, consented, client_facts) VALUES (?, ?, 'oauth', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![grant_id, new.name.trim(), rules, new.expires_at, new.not_before, ip, created_by, now, client.id, new.rate_per_minute.map(i64::from), user, new.ask_otherwise, new.pending, consented, seen],
    )?;
    name_rules(c, grant_id)?;
    Ok(())
}

/// A connection's first access and refresh tokens, inside a write.
fn insert_oauth_secrets(c: &code_sql::Conn<'_>, grant_id: &str, client_id: &str, access: &str, refresh: &str, audience: Option<&str>, now: i64) -> Result<()> {
    c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience) VALUES (?, ?, 'access', ?, ?, ?)", params![hash(access), grant_id, now + ACCESS_TTL_MS, now, audience])?;
    c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience) VALUES (?, ?, 'refresh', ?, ?, ?)", params![hash(refresh), grant_id, now + REFRESH_TTL_MS, now, audience])?;
    c.execute("UPDATE oauth_clients SET last_used_at = ? WHERE id = ?", params![now, client_id])?;
    Ok(())
}

/// What a token is made from. Code outside this crate builds it with `..Default::default()`, so
/// a field added here (a start, an approval) doesn't break it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewGrant {
    pub name: String,
    pub rules: Scope,
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// It works only from then on (unix ms).
    #[serde(default)]
    pub not_before: Option<i64>,
    #[serde(default)]
    pub ip_allow: Vec<String>,
    #[serde(default)]
    pub rate_per_minute: Option<u32>,
    /// What the rules don't allow asks a person instead of being refused.
    #[serde(default)]
    pub ask_otherwise: bool,
    /// Set by roll, never by the caller: it waits for an admin's approval.
    #[serde(skip)]
    pub pending: bool,
    /// A decoy (a honeytoken, docs/permissions.md "Decoy tokens"): it never allows anything, and
    /// any use tells its owner and the admins, so one planted where only an intruder would look
    /// (a repo, a config, a wiki) gives them away.
    #[serde(default)]
    pub decoy: bool,
    /// Set by roll, never by the caller: who answers for it (a grant no person owns made by a
    /// token: that token's sponsor). An admin names one with `PUT …/sponsor`.
    #[serde(skip)]
    pub sponsor: Option<String>,
}

/// A change to a grant: only the fields it has.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantChange {
    pub name: Option<String>,
    pub rules: Option<Scope>,
    #[serde(default, deserialize_with = "some")]
    pub expires_at: Option<Option<i64>>,
    #[serde(default, deserialize_with = "some")]
    pub not_before: Option<Option<i64>>,
    pub ip_allow: Option<Vec<String>>,
    /// `null` takes the limit off.
    #[serde(default, deserialize_with = "some")]
    pub rate_per_minute: Option<Option<u32>>,
    pub ask_otherwise: Option<bool>,
    /// Set by roll, never by the caller: the change makes it wait for an admin again (written in
    /// the same transaction, so widened rules are never live unapproved).
    #[serde(skip)]
    pub pending: Option<bool>,
}

fn some<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Approval {
    pub id: String,
    pub grant_id: String,
    pub grant_name: String,
    pub product: String,
    pub action: String,
    pub resource: Option<String>,
    pub method: String,
    pub route: String,
    pub path: String,
    /// The request's query string (without `?`), which the approval is bound to as its path is:
    /// the approver sees it (`?force=true` changes what runs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub summary: String,
    pub args: Value,
    pub tool: Option<String>,
    pub state: String,
    pub reason: Option<String>,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub decided_by: Option<String>,
    pub expires_at: i64,
    #[serde(skip)]
    pub request_hash: String,
    /// The environment, path and indices the request was about (a remembered approval keeps to them).
    pub environment: Option<String>,
    pub scope_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_index: Option<String>,
    /// The one secret key it was about, when the path doesn't say it (a lend's: apps' DNS token):
    /// remembering it reaches that key only (`keys`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_key: Option<String>,
    /// Who approved it so far, in order: one name once it's approved, more when roll's policy asks
    /// for several people ("Two-person approvals"; it stays pending until they're enough).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub approved_by: Vec<String>,
    /// While it's pending: what roll's policy asks of it, one gate per rule covering it (filled
    /// when it's answered, from the policy as it is then; not stored).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<Gate>,
    /// What the request needs besides that asked as well (its other actions, a linked resource, a
    /// copy's source), as the gate asked for it, each as its exact rule: shown beside the first,
    /// decided by whoever the policy names for any of them, and remembered with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub also: Option<roll_auth::scope::Rule>,
    /// The rest of them, when there are several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_more: Vec<roll_auth::scope::Rule>,
    /// Asked by the flow guard (docs/mcp.md, "Flow guard"), not by the token's rules: why. Its
    /// approval lets the same destination through for the guard's hour, and is never remembered
    /// as a rule (the rules allow it already).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    /// Asked because the request is unusual for its grant (crate::unusual), not by its rules: why.
    /// Approving lets it through for the rest of the day; never remembered as a rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unusual: Option<String>,
    /// The fresh second factor each approver proved (`usr_…` → `passkey` | `totp`; docs/permissions.md,
    /// "A fresh second factor"). Never a code.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fresh_factors: std::collections::BTreeMap<String, String>,
    /// While it's pending: approving it takes a fresh second factor (filled when it's answered;
    /// not stored).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh_factor_required: bool,
    /// Why it asked (docs/permissions.md, "Why it asked"): none on approvals made before roll kept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_because: Option<crate::decided::AskedBecause>,
    /// The headers that change what it does ([`crate::carries`]), which it's bound to too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carries: Vec<crate::carries::Carried>,
}

/// One action an approval is for, on one resource.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part<'a> {
    pub product: &'a str,
    pub action: &'a str,
    /// The product's own id, without the part of it (an index) the request was about.
    pub resource: Option<&'a str>,
    pub environment: Option<&'a str>,
}

/// `resource` without the part of it (an index) an approval names with it.
pub fn whole_of<'a>(resource: &'a str, part: Option<&str>) -> &'a str {
    part.and_then(|ix| resource.strip_suffix(ix)?.strip_suffix('/')).unwrap_or(resource)
}

/// What a rule recorded with an approval ([`Approval::also`]) allows, one action at a time.
pub fn parts_of(rule: &roll_auth::scope::Rule) -> Vec<Part<'_>> {
    use roll_auth::scope::{Resources, Selector};
    let resource = match &rule.resources {
        Resources::Some(l) => l.iter().find_map(|s| match s {
            Selector::Id { id, .. } => Some(id.as_str()),
            _ => None,
        }),
        Resources::All => None,
    };
    let environment = rule.environments.as_ref().and_then(|l| l.first()).map(String::as_str);
    rule.actions.keys().map(|a| Part { product: &rule.product, action: a.as_str(), resource, environment }).collect()
}

impl Approval {
    /// What it covers besides what it's about.
    pub fn others(&self) -> impl Iterator<Item = &roll_auth::scope::Rule> {
        self.also.iter().chain(&self.also_more)
    }

    /// Everything it's for: what it's about, then the others.
    pub fn parts(&self) -> Vec<Part<'_>> {
        let resource = self.resource.as_deref().map(|r| whole_of(r, self.scope_index.as_deref()));
        std::iter::once(Part { product: &self.product, action: &self.action, resource, environment: self.environment.as_deref() }).chain(self.others().flat_map(parts_of)).collect()
    }

    /// Every action it's for, by product: `deploy in apps`, `deploy and admin in apps, and reveal
    /// in secrets`.
    pub fn in_words(&self) -> String {
        let mut by: Vec<(&str, Vec<&str>)> = Vec::new();
        for p in self.parts() {
            match by.iter_mut().find(|(product, _)| *product == p.product) {
                Some((_, actions)) if actions.contains(&p.action) => {}
                Some((_, actions)) => actions.push(p.action),
                None => by.push((p.product, vec![p.action])),
            }
        }
        by.iter().map(|(product, actions)| format!("{} in {product}", actions.join(" and "))).collect::<Vec<_>>().join(", and ")
    }
}

/// What deciding reads of an approval: state, expiry, approvers so far, grant, factors proved.
type Pending = (String, i64, Option<String>, String, Option<String>);

/// One rule an approval must pass: how many approvals from whom, and how many it has.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Gate {
    pub approvals: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approvers: Option<Vec<String>>,
    pub approved: usize,
}

/// A new approval, before it's stored.
pub struct Ask<'a> {
    pub grant: &'a Grant,
    pub product: &'a str,
    pub action: &'a str,
    pub resource: Option<&'a str>,
    pub method: &'a str,
    pub route: &'a str,
    pub path: &'a str,
    /// The request's query string, when it had one ([`Approval::query`]).
    pub query: Option<&'a str>,
    pub summary: String,
    pub args: Value,
    pub tool: Option<&'a str>,
    pub request_hash: String,
    pub environment: Option<&'a str>,
    pub scope_path: Option<&'a str>,
    pub scope_index: Option<&'a str>,
    pub scope_key: Option<&'a str>,
    /// How long it waits for its people (the policy's `approval_wait_ms`).
    pub wait_ms: i64,
    /// What it covers besides ([`Approval::also`]).
    pub also: &'a [roll_auth::scope::Rule],
    /// Why the flow guard asks, when it's the one asking ([`Approval::flow`]).
    pub flow: Option<&'a str>,
    /// What the flow guard's yes lets through for its hour (`flow_passes`): the call it asked about.
    pub flow_pass: Option<&'a str>,
    /// Why it's unusual, when that's what asks ([`Approval::unusual`]).
    pub unusual: Option<&'a str>,
    /// Why it asks ([`Approval::asked_because`]).
    pub asked_because: crate::decided::AskedBecause,
    /// What it carries ([`Approval::carries`]).
    pub carries: &'a [crate::carries::Carried],
}

/// An approved request runs within this long (and a decided one is shown this long).
pub const APPROVAL_TTL_MS: i64 = 10 * 60 * 1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: String,
    pub at: i64,
    pub grant_id: Option<String>,
    pub grant_name: Option<String>,
    pub source: String,
    pub tool: Option<String>,
    pub method: String,
    pub route: String,
    pub product: Option<String>,
    pub action: Option<String>,
    pub resource: Option<String>,
    pub decision: String,
    pub approval: Option<String>,
    pub status: u16,
    pub args: Option<Value>,
    pub ip: Option<String>,
    pub duration_ms: i64,
    /// What made the request: an MCP client's name and version, else its User-Agent (one line,
    /// at most 120 characters; what the client says, so a hint, never a proof).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The person who did it (`usr_…`), when a person did: their session's request, their own
    /// token's, a product's event for either, a change they made to tokens or accounts. What
    /// `?user=` finds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The MCP connection that made it (`conn_…`, docs/mcp.md "Sessions"): every row one agent
    /// session's calls wrote shares it, the gateway's upstream calls and products' events for them
    /// included. What `?connection=` finds. An opaque label the client sends back, never a
    /// credential; a row still says which token made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// The rule that allowed it or asked (docs/permissions.md, "Which rule decided"): a request's
    /// allow or ask. A denial has one only for a guardrail's refusal, or for a call whose
    /// arguments missed a rule's constraint set (`Decided::Unmet`); other kinds of row have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<crate::decided::Decided>,
    /// How the request ended, when its status doesn't say: roll's own short code
    /// ([`roll_auth::Outcome`]), never what an upstream wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

/// The window [`Store::failure_jumps`] looks at, and how many server errors in it count.
pub const JUMP_WINDOW_MS: i64 = 15 * 60_000;
pub const JUMP_MIN_ERRORS: i64 = 10;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct AuditQuery {
    /// Answer format (`jsonl`), read by the route; not a filter.
    pub format: Option<String>,
    pub grant: Option<String>,
    pub product: Option<String>,
    pub decision: Option<String>,
    pub source: Option<String>,
    /// The person who did it (`usr_…`): their sessions' requests and their own tokens'.
    pub user: Option<String>,
    /// The MCP connection that made it (`conn_…`): one agent session's rows.
    pub connection: Option<String>,
    /// What it was about: this resource, or anything under it (`cl_1` finds `cl_1/logs-a`).
    pub resource: Option<String>,
    pub action: Option<String>,
    pub before: Option<i64>,
    /// Rows at or after this time (unix ms).
    pub since: Option<i64>,
    /// The chain from after this row's place on (`seq`), in the chain's order, up to 10,000 at a
    /// time: what `roll mcp audit verify` reads (docs/permissions.md, "Tamper evidence").
    pub after: Option<i64>,
    pub limit: Option<usize>,
    /// Only these grants' rows (a user's own tokens); set by the route, never from the query.
    #[serde(skip)]
    pub grants: Option<Vec<String>>,
    /// With `grants`: this person's own rows too (what they did signed in). Set by the route.
    #[serde(skip)]
    pub mine: Option<String>,
}

/// An approval's states: waiting for a person, decided either way, past its time, or spent on the
/// request it was for (one use).
pub const APPROVAL_STATES: &[&str] = &["pending", "approved", "denied", "expired", "used"];

pub struct Store {
    pub(crate) db: Db,
    /// When each grant's use from each network was last written by this node ([`use_key`]).
    touched: std::sync::Mutex<std::collections::HashMap<String, i64>>,
    /// The audit writer ([`Store::queue_audit`]); its thread ends with the store.
    audit_writer: code_sql::batch::Batcher<AuditEvent>,
    /// What chains the audit log (crate::audit_chain), from `ROLL_SECRET_KEY`; without it rows
    /// aren't chained.
    pub(crate) audit_key: Option<crate::audit_chain::AuditKey>,
    /// A read region's spool: the gate's rows and grants' uses go there, for the home to merge
    /// (crate::spool).
    pub(crate) spool: std::sync::OnceLock<Arc<roll_region::spool::Writer>>,
    /// The home: each read region's spool state after the last merge here (crate::spool).
    pub(crate) spool_home: crate::spool::Home,
}

/// A token used from this many networks roams (CI runners, phones): new ones aren't news.
pub const ROAMING: i64 = 5;

/// A token used from a network it hasn't been before ([`Store::record_use`]).
#[derive(Clone, Debug)]
pub struct NewNetwork {
    pub network: String,
    /// How many it's been used from now.
    pub networks: i64,
}

/// The network an address is in, as a token's uses are told apart: its /24 (IPv4) or /48 (IPv6).
pub fn network_of(ip: &str) -> Option<String> {
    // An IPv4 client on a dual-stack listener arrives as `::ffff:a.b.c.d`: it's that IPv4 address.
    match ip.parse::<std::net::IpAddr>().ok()?.to_canonical() {
        std::net::IpAddr::V4(v) => {
            let o = v.octets();
            Some(format!("{}.{}.{}.0/24", o[0], o[1], o[2]))
        }
        std::net::IpAddr::V6(v) => {
            let s = v.segments();
            Some(format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2]))
        }
    }
}

/// What a use is claimed by: the grant and the network (a new network is noticed at once).
pub fn use_key(id: &str, ip: Option<&str>) -> String {
    format!("{id} {}", ip.and_then(network_of).unwrap_or_default())
}

/// Audit rows deleted per transaction when pruning.
const PRUNE_BATCH: i64 = 5_000;
/// Rows [`Store::used`] begins with at a time, and how long such a piece should take.
const USED_PIECE: i64 = 500;
const USED_TAKES: std::time::Duration = std::time::Duration::from_millis(100);
/// Kinds of use it keeps while it reads; with more, the rarest half goes.
const MOST_KINDS: usize = 100_000;

/// Audit rows queued at most, and written per statement at most. A node holds at most both in
/// memory (4,608 rows): a queue that's full (the database refused the writer's batch for long
/// enough) has its callers write their own row, and one that isn't written either waits for room
/// ([`Store::audit`]): the request waits, and no row is dropped.
const AUDIT_QUEUE: usize = 4_096;
const AUDIT_BATCH: usize = 512;

pub(crate) const AUDIT_FIELDS: &str = "id, at, grant_id, grant_name, source, tool, method, route, product, action, resource, decision, approval, status, args, ip, duration_ms, client, user_id, connection, rule, outcome";

/// Text as a row may hold it: Postgres refuses a NUL (a path can carry `%00`).
fn text(s: &str) -> code_sql::Value {
    code_sql::Value::Text(s.replace('\0', ""))
}

fn opt(s: &Option<String>) -> code_sql::Value {
    s.as_deref().map_or(code_sql::Value::Null, text)
}

pub(crate) fn audit_values(e: &AuditEvent) -> [code_sql::Value; 22] {
    use code_sql::Value::{Int, Null};
    [
        text(&e.id),
        Int(e.at),
        opt(&e.grant_id),
        opt(&e.grant_name),
        text(&e.source),
        opt(&e.tool),
        text(&e.method),
        text(&e.route),
        opt(&e.product),
        opt(&e.action),
        opt(&e.resource),
        text(&e.decision),
        opt(&e.approval),
        Int(e.status as i64),
        e.args.as_ref().and_then(|a| serde_json::to_string(a).ok()).map_or(Null, |a| text(&a)),
        opt(&e.ip),
        Int(e.duration_ms),
        opt(&e.client),
        opt(&e.user),
        opt(&e.connection),
        e.rule.as_ref().and_then(|r| serde_json::to_string(r).ok()).map_or(Null, code_sql::Value::Text),
        opt(&e.outcome),
    ]
}

/// Rows in one statement (a round trip per row held a slow database's queue). The positions of
/// the rows not written, for the caller to keep and try again: a batch that fails is tried one
/// row at a time once its first row alone goes in (the database answers, so a row it refuses is
/// that row's doing), else every row waits (the database isn't answering).
/// With `key`, the rows join the chain in the same transaction (crate::audit_chain): on Postgres
/// read committed, so batches from several nodes queue on the chain's claim rather than re-run.
fn write_audit(db: &Db, key: Option<&crate::audit_chain::AuditKey>, events: &[AuditEvent]) -> Vec<usize> {
    let insert = |rows: &[AuditEvent]| -> Result<()> {
        if let Some(key) = key {
            let rows: Vec<(&AuditEvent, Option<&str>)> = rows.iter().map(|e| (e, None)).collect();
            let append = |c: &code_sql::Conn<'_>| crate::audit_chain::append(c, key, &rows, None).map(drop);
            return if db.pg_schema().is_some() { db.write_with(code_sql::Isolation::ReadCommitted, append) } else { db.write_unsynced(append) };
        }
        let marks = format!("({})", vec!["?"; 22].join(", "));
        let sql = format!("INSERT INTO audit ({AUDIT_FIELDS}) VALUES {}", vec![marks.as_str(); rows.len()].join(", "));
        let args: Vec<code_sql::Value> = rows.iter().flat_map(audit_values).collect();
        db.write_unsynced(|c| {
            c.wake("roll_access_sinks");
            c.execute(&sql, args.as_slice())?;
            Ok(())
        })
    };
    let failed: Vec<usize> = match insert(events) {
        Ok(()) => Vec::new(),
        Err(err) if events.len() == 1 || insert(&events[..1]).is_err() => {
            tracing::warn!(error = %err, rows = events.len(), "writing audit rows");
            (0..events.len()).collect()
        }
        Err(_) => (1..events.len())
            .filter(|&i| match insert(std::slice::from_ref(&events[i])) {
                Ok(()) => false,
                Err(err) => {
                    tracing::warn!(error = %err, id = %events[i].id, "writing an audit row");
                    true
                }
            })
            .collect(),
    };
    // Grants' months (crate::unusual), from the rows just written: in this writer, never on a
    // request's own path.
    if failed.is_empty() {
        usage::count(db, events);
    } else {
        let written: Vec<AuditEvent> = events.iter().enumerate().filter(|(i, _)| !failed.contains(i)).map(|(_, e)| e.clone()).collect();
        usage::count(db, &written);
    }
    failed
}

/// The longest an old secret keeps working after a rotation (Stripe's limit too).
pub const MAX_KEEP_OLD_MS: i64 = 7 * 86_400_000;

/// What clocks between nodes may be apart, when a secret that's gone is told from one that ran out.
const CLOCKS_MS: i64 = 30_000;

/// Client `client_id` (a machine client's, an app's) has a new credential, inside the write that
/// gives it: what its OAuth grants' access tokens opened ends with the old one
/// ([`Store::opened_with`]). `old_until`: that one still works until then, and the tokens it got
/// keep their hour. `None`: it stopped now, with every token it got.
///
/// Counted, not timed: a stream was opened with one credential or the other, whatever the clocks
/// of the nodes between say, and what the new one opens a second later is never taken for the old
/// one's.
pub(crate) fn new_credential(c: &code_sql::Conn<'_>, client_id: &str, old_until: Option<i64>) -> Result<()> {
    let grants = "SELECT id FROM grants WHERE client_id = ? AND kind = 'oauth'";
    match old_until {
        Some(_) => c.execute(
            &format!("UPDATE grant_secrets SET generation = (SELECT g.generation FROM grants g WHERE g.id = grant_secrets.grant_id) WHERE kind = 'access' AND generation IS NULL AND grant_id IN ({grants})"),
            [client_id],
        )?,
        None => c.execute(&format!("DELETE FROM grant_secrets WHERE kind = 'access' AND grant_id IN ({grants})"), [client_id])?,
    };
    c.execute(&format!("UPDATE grants SET generation = generation + 1, old_until = ? WHERE id IN ({grants})"), params![old_until, client_id])?;
    Ok(())
}

/// The access token `hash` was got with the credential its client had before the current one
/// ([`new_credential`]), inside the write that makes it.
pub(crate) fn with_the_old_credential(c: &code_sql::Conn<'_>, hash: &str, now: i64) -> Result<()> {
    c.execute("UPDATE grant_secrets SET generation = (SELECT CASE WHEN g.old_until > ? THEN g.generation - 1 END FROM grants g WHERE g.id = grant_secrets.grant_id) WHERE hash = ?", params![now, hash])?;
    Ok(())
}

/// A grant's columns, as `grant_row` reads them (42 of them: a query may add its own after).
const GRANT_COLUMNS: &str = "g.id, g.name, g.kind, g.rules, g.expires_at, g.ip_allow, g.created_by, g.created_at, g.last_used_at, g.last_used_ip, g.revoked_at, \
     c.id, c.name, c.uri, c.redirect_uris, c.created_at, c.last_used_at, g.rate_per_minute, g.user_id, g.revoked_why, g.temp_rules, g.ask_otherwise, g.not_before, g.pending, g.approved_at, g.decided_by, g.hint, g.decoy, g.consented, \
     g.untrusted_at, g.untrusted_what, g.private_at, g.private_what, c.facts, g.client_facts, \
     g.sponsor, g.suspended_at, g.suspended_why, g.suspended_by, g.suspended_note, g.reviewed_at, g.private_from";
const GRANT_FROM: &str = "grants g LEFT JOIN oauth_clients c ON c.id = g.client_id";

/// A secret as a list may show it: its prefix and its last four characters (`rlt_…a1b2`). The last
/// six are a checksum of the rest (`checksum_ok`), so this tells nothing about the secret.
pub fn hint(secret: &str) -> String {
    let prefix = secret.find('_').map_or("", |i| &secret[..=i]);
    let last: String = secret.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{prefix}…{last}")
}

/// The position of the `n`th column a query selects after [`GRANT_COLUMNS`]: counted from the list,
/// so adding a grant column never shifts what another query reads.
fn after_grant(n: usize) -> usize {
    GRANT_COLUMNS.split(',').count() + n
}

/// A flow mark's two columns from `at` on: when, and what.
fn mark(r: &code_sql::Row<'_>, at: usize) -> code_sql::Result<Option<(i64, String)>> {
    Ok(match r.get::<_, Option<i64>>(at)? {
        Some(when) => Some((when, r.get::<_, Option<String>>(at + 1)?.unwrap_or_default())),
        None => None,
    })
}

fn grant_row(r: &code_sql::Row<'_>) -> code_sql::Result<Grant> {
    let rules: String = r.get(3)?;
    // An address list that can't be read restricts to nowhere: the grant fails to load, never
    // loads as one without a list.
    let ip_allow: Vec<String> = serde_json::from_str(&r.get::<_, String>(5)?).map_err(|_| code_sql::Error::Conversion(format!("grant {}'s address list (ip_allow) can't be read", r.get::<_, String>(0).unwrap_or_default())))?;
    let client = match r.get::<_, Option<String>>(11)? {
        Some(id) => Some(Client {
            id,
            name: r.get(12)?,
            uri: r.get(13)?,
            redirect_uris: serde_json::from_str(&r.get::<_, String>(14)?).unwrap_or_default(),
            created_at: r.get(15)?,
            last_used_at: r.get(16)?,
            facts: r.get(33)?,
        }),
        None => None,
    };
    // Held: its client says something other than what its person consented to.
    let client_changed = crate::client_change::change(r.get::<_, Option<String>>(34)?.as_deref(), client.as_ref().and_then(|c| c.facts.as_deref()));
    Ok(Grant {
        read_only: false,
        narrowed: None,
        id: r.get(0)?,
        name: r.get(1)?,
        kind: match r.get::<_, String>(2)?.as_str() {
            "oauth" => "oauth",
            "workload" => "workload",
            _ => "token",
        },
        rules: serde_json::from_str(&rules).unwrap_or_default(),
        expires_at: r.get(4)?,
        not_before: r.get(22)?,
        pending: r.get::<_, Option<bool>>(23)?.unwrap_or(false),
        approved_at: r.get(24)?,
        decided_by: r.get(25)?,
        hint: r.get(26)?,
        decoy: r.get::<_, Option<bool>>(27)?.unwrap_or(false),
        ip_allow,
        created_by: r.get(6)?,
        created_at: r.get(7)?,
        last_used_at: r.get(8)?,
        last_used_ip: r.get(9)?,
        revoked_at: r.get(10)?,
        client,
        rate_per_minute: r.get::<_, Option<i64>>(17)?.and_then(|n| u32::try_from(n).ok()),
        user: r.get(18)?,
        revoked_why: r.get(19)?,
        temporary: r.get::<_, Option<String>>(20)?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default(),
        ask_otherwise: r.get::<_, Option<bool>>(21)?.unwrap_or(false),
        mcp_only: false,
        dpop_jkt: None,
        access: None,
        consented: r.get::<_, Option<bool>>(28)?.unwrap_or(false),
        taint: crate::flow::Taint { untrusted: mark(r, 29)?, private: mark(r, 31)?, from: crate::flow::Sources::from_column(r.get::<_, Option<String>>(41)?.as_deref()) },
        client_changed,
        sponsor: r.get(35)?,
        suspended: match r.get::<_, Option<i64>>(36)? {
            Some(at) => Some(Suspension { at, why: r.get::<_, Option<String>>(37)?.unwrap_or_default(), by: r.get::<_, Option<String>>(38)?.unwrap_or_default(), note: r.get(39)? }),
            None => None,
        },
        reviewed_at: r.get(40)?,
    })
}

pub(crate) const AUDIT_COLUMNS: &str = "id, at, grant_id, grant_name, source, tool, method, route, product, action, resource, decision, approval, status, args, ip, duration_ms, client, user_id, connection, rule, outcome";

pub(crate) fn audit_row(r: &code_sql::Row<'_>) -> code_sql::Result<AuditEvent> {
    let a: Option<String> = r.get(14)?;
    Ok(AuditEvent {
        id: r.get(0)?,
        at: r.get(1)?,
        grant_id: r.get(2)?,
        grant_name: r.get(3)?,
        source: r.get(4)?,
        tool: r.get(5)?,
        method: r.get(6)?,
        route: r.get(7)?,
        product: r.get(8)?,
        action: r.get(9)?,
        resource: r.get(10)?,
        decision: r.get(11)?,
        approval: r.get(12)?,
        status: r.get::<_, i64>(13)? as u16,
        args: a.and_then(|a| serde_json::from_str(&a).ok()),
        ip: r.get(15)?,
        duration_ms: r.get(16)?,
        client: r.get(17)?,
        user: r.get(18)?,
        connection: r.get(19)?,
        // A row this version can't read names no rule, rather than failing the page.
        rule: r.get::<_, Option<String>>(20)?.and_then(|j| serde_json::from_str(&j).ok()),
        outcome: r.get(21)?,
    })
}

/// A rule for a while added to a grant's temporary ones (the lapsed ones, and an older copy of the
/// same rule, dropped), inside a write.
fn push_temp(c: &code_sql::Conn<'_>, grant: &str, temp: Option<String>, add: TempRule, now: i64) -> code_sql::Result<()> {
    let mut list: Vec<TempRule> = temp.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    list.retain(|t| t.until > now && t.rule != add.rule);
    list.push(add);
    set_temp_rules(c, grant, &serde_json::to_string(&list).unwrap_or_default())
}

/// A grant's rules replaced, inside a write: the only way `rules` changes, so `grant_names` follows.
pub(crate) fn set_rules(c: &code_sql::Conn<'_>, id: &str, rules: &str) -> code_sql::Result<()> {
    c.execute("UPDATE grants SET rules = ? WHERE id = ?", params![rules, id])?;
    name_rules(c, id)
}

/// A grant's temporary rules replaced, inside a write, as [`set_rules`].
fn set_temp_rules(c: &code_sql::Conn<'_>, id: &str, temp: &str) -> code_sql::Result<()> {
    c.execute("UPDATE grants SET temp_rules = ? WHERE id = ?", params![temp, id])?;
    name_rules(c, id)
}

/// What `named` holds: which `rules` and `temp_rules` a grant's `grant_names` came from.
fn names_stamp(rules: &str, temp: Option<&str>) -> String {
    use roll_crypto::sha2::Digest;
    let mut h = roll_crypto::sha2::Sha256::new();
    h.update(rules.as_bytes());
    h.update([0]);
    h.update(temp.unwrap_or("").as_bytes());
    hex::encode(&h.finalize()[..12])
}

/// A token's stored checkup findings ([`Store::checkup_findings`]): what the scan found, for the
/// rules it was worked out from, and when.
#[derive(Clone, Debug)]
pub struct StoredCheck {
    /// [`rules_stamp`] of the rules it was checked with.
    pub stamp: String,
    /// Its requests needed less than its rules allow.
    pub narrower: bool,
    pub computed_at: i64,
}

/// A stamp of a grant's rules: a stored checkup finding counts only while its grant's rules are
/// still the ones it was worked out from (a tighten or any edit since drops it at once).
pub(crate) fn rules_stamp(rules: &roll_auth::scope::Scope) -> String {
    names_stamp(&serde_json::to_string(rules).unwrap_or_default(), None)
}

/// Grant `id`'s `grant_names` derived again from its row, inside the write that changed its rules
/// (or made it): each rule's and temporary rule's product, and each project it names (`*`: every
/// project). Workloads have none: [`Store::naming`] never returns them.
pub(crate) fn name_rules(c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
    use roll_auth::scope::{Resources, Selector};
    c.execute("DELETE FROM grant_names WHERE grant_id = ?", [id])?;
    let row: Option<(String, String, Option<String>)> = c.query_row("SELECT kind, rules, temp_rules FROM grants WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let Some((kind, rules, temp)) = row else { return Ok(()) };
    if kind == "workload" {
        return Ok(());
    }
    let scope: Scope = serde_json::from_str(&rules).unwrap_or_default();
    let temporary: Vec<TempRule> = temp.as_deref().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
    let mut names = std::collections::BTreeSet::new();
    for rule in scope.0.iter().chain(temporary.iter().map(|t| &t.rule)) {
        match &rule.resources {
            Resources::All => {
                names.insert((rule.product.as_str(), "*"));
            }
            Resources::Some(sel) => names.extend(sel.iter().map(|s| match s {
                Selector::Project { project } => (rule.product.as_str(), project.as_str()),
                Selector::Id { id, .. } => (rule.product.as_str(), id.as_str()),
            })),
        }
    }
    for (product, name) in names {
        c.execute("INSERT INTO grant_names (product, name, grant_id) VALUES (?, ?, ?)", params![product, name, id])?;
    }
    c.execute("UPDATE grants SET named = ? WHERE id = ?", params![names_stamp(&rules, temp.as_deref()), id])?;
    Ok(())
}

/// The `also` column: a list, or the one rule a server from before the list kept.
fn also_kept(s: &str) -> Vec<roll_auth::scope::Rule> {
    serde_json::from_str(s).or_else(|_| serde_json::from_str(s).map(|r| vec![r])).unwrap_or_default()
}

const APPROVAL_COLUMNS: &str =
    "id, grant_id, grant_name, product, action, resource, method, route, path, summary, args, tool, state, reason, created_at, decided_at, decided_by, expires_at, request_hash, environment, scope_path, scope_index, approved_by, also, scope_key, flow, fresh_factors, unusual, asked_because, query, carries";

fn approval_row(r: &code_sql::Row<'_>) -> code_sql::Result<Approval> {
    let args: Option<String> = r.get(10)?;
    let mut also = r.get::<_, Option<String>>(23)?.map(|s| also_kept(&s)).unwrap_or_default().into_iter();
    Ok(Approval {
        id: r.get(0)?,
        grant_id: r.get(1)?,
        grant_name: r.get(2)?,
        product: r.get(3)?,
        action: r.get(4)?,
        resource: r.get(5)?,
        method: r.get(6)?,
        route: r.get(7)?,
        path: r.get(8)?,
        summary: r.get(9)?,
        args: args.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or(Value::Null),
        tool: r.get(11)?,
        state: r.get(12)?,
        reason: r.get(13)?,
        created_at: r.get(14)?,
        decided_at: r.get(15)?,
        decided_by: r.get(16)?,
        expires_at: r.get(17)?,
        request_hash: r.get(18)?,
        environment: r.get(19)?,
        scope_path: r.get(20)?,
        scope_index: r.get(21)?,
        approved_by: r.get::<_, Option<String>>(22)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        gates: Vec::new(),
        also: also.next(),
        also_more: also.collect(),
        scope_key: r.get(24)?,
        flow: r.get(25)?,
        fresh_factors: r.get::<_, Option<String>>(26)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
        fresh_factor_required: false,
        unusual: r.get(27)?,
        asked_because: r.get::<_, Option<String>>(28)?.and_then(|s| serde_json::from_str(&s).ok()),
        query: r.get(29)?,
        carries: r.get::<_, Option<String>>(30)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
    })
}

/// Checked CIDRs (a bare address is its /32 or /128).
pub fn parse_ip_allow(list: &[String]) -> Result<Vec<ipnet::IpNet>> {
    if list.len() > 64 {
        return Err(Error::BadRequest("at most 64 addresses in ip_allow".into()));
    }
    list.iter()
        .map(|s| {
            let s = s.trim();
            s.parse::<ipnet::IpNet>()
                .or_else(|_| s.parse::<std::net::IpAddr>().map(ipnet::IpNet::from))
                .map_err(|_| Error::BadRequest(format!("{s:?} isn't an address or CIDR")))
        })
        .collect()
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    match name.trim().chars().count() {
        // Agents read names (`roll://access/me`, approvals): one line of plain text.
        // Invisible characters too: a name reaches consent screens and agents' instructions.
        _ if name.chars().any(|c| c.is_control() || c == '`' || matches!(c as u32, 0x00AD | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFE00..=0xFE0F | 0xFEFF | 0xE0000..=0xE007F | 0xE0100..=0xE01EF)) => {
            Err(Error::BadRequest("a token's name is one line, without control characters, invisible characters or backticks".into()))
        }
        1..=64 => Ok(()),
        _ => Err(Error::BadRequest("a token's name is 1-64 characters".into())),
    }
}

fn check_rate(rate: Option<u32>) -> Result<()> {
    match rate {
        Some(r) if r == 0 || r > crate::rate::MAX_RATE => Err(Error::BadRequest(format!("rate_per_minute is 1 to {}", crate::rate::MAX_RATE))),
        _ => Ok(()),
    }
}

pub(crate) fn check_rules(rules: &Scope) -> Result<()> {
    let problems = rules.problems();
    if problems.is_empty() { Ok(()) } else { Err(Error::BadRequest(problems.join("; "))) }
}

impl Store {
    pub fn new(db: Db) -> Result<Store> {
        Store::with_audit_key(db, None)
    }

    /// The database itself (tests: rows as an older release or another key left them).
    #[doc(hidden)]
    pub fn db_for_tests(&self) -> &Db {
        &self.db
    }

    /// A store whose audit log is chained with `audit_key` (crate::audit_chain).
    pub fn with_audit_key(db: Db, audit_key: Option<crate::audit_chain::AuditKey>) -> Result<Store> {
        db.ensure_schema(SCHEMA)?;
        db.ensure_schema(crate::sinks::SCHEMA)?;
        crate::sinks::migrate(&db)?;
        db.ensure_schema(crate::event_subs::SCHEMA)?;
        db.ensure_schema(crate::events_key::SCHEMA)?;
        db.ensure_schema(crate::upstreams::SCHEMA)?;
        db.ensure_schema(crate::recordings::SCHEMA)?;
        db.ensure_schema(crate::reseal::SCHEMA)?;
        crate::recordings::migrate(&db)?;
        db.ensure_schema(elevations::SCHEMA)?;
        // What follows an elevation's start and end (roll secrets' chain rows): its outbox flags.
        db.add_column("elevations", "told_start", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("elevations", "told_end", "INTEGER NOT NULL DEFAULT 0")?;
        // A node's claim on telling them, retaken once stale (a node that stopped meanwhile).
        db.add_column("elevations", "claim_start", "INTEGER")?;
        db.add_column("elevations", "claim_end", "INTEGER")?;
        crate::upstreams::migrate(&db)?;
        // Machine clients (client credentials): a confidential client's secret hash or key.
        // `add_column` checks for itself, so every database gets them, however old.
        db.add_column("oauth_clients", "confidential", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("oauth_clients", "secret_hash", "TEXT")?;
        db.add_column("oauth_clients", "jwk", "TEXT")?;
        // Its previous credential, still accepted until `old_until` after a rotation.
        db.add_column("oauth_clients", "old_secret_hash", "TEXT")?;
        db.add_column("oauth_clients", "old_jwk", "TEXT")?;
        db.add_column("oauth_clients", "old_until", "INTEGER")?;
        // A trusted identity (CI's own OIDC tokens), and the one before a rotation.
        db.add_column("oauth_clients", "oidc", "TEXT")?;
        db.add_column("oauth_clients", "old_oidc", "TEXT")?;
        // A machine client's own grant (its queries never take another grant on the same id), and
        // how many times its credential was rotated (a token is issued only if it still matches).
        db.add_column("oauth_clients", "grant_id", "TEXT")?;
        db.add_column("oauth_clients", "generation", "INTEGER NOT NULL DEFAULT 0")?;
        // What a client says it is, and what each connection's person consented to
        // (docs/permissions.md, "When a client changes").
        db.add_column("oauth_clients", "facts", "TEXT")?;
        db.add_column("grants", "client_facts", "TEXT")?;
        // An unattended agent's grant (a bot's routine turn): its asks are parked (docs/permissions.md,
        // "Parked asks"). Set only in process (`Store::set_parks`), never from a request.
        db.add_column("grants", "parks", "INTEGER NOT NULL DEFAULT 0")?;
        // A bot turn's routine's standing approvals (`flow::Standing`, JSON). In process only.
        db.add_column("grants", "standing", "TEXT")?;
        // An access token a machine client asked to be read-only (`scope=read-only`): its grant's
        // rules narrowed to reading wherever the secret is looked up.
        db.add_column("grant_secrets", "read_only", "INTEGER NOT NULL DEFAULT 0")?;
        // Who an access token is for (RFC 8707): `mcp` for an MCP client's (it asked for the MCP
        // server), none for roll's whole API. A refresh token's is what its access tokens get.
        if !db.has_column("grant_secrets", "audience")? {
            db.add_column("grant_secrets", "audience", "TEXT")?;
        }
        // The DPoP key an access or refresh token is bound to (RFC 9449: its JWK's SHA-256
        // thumbprint), none for a bearer token. A refresh token's is what its access tokens get.
        if !db.has_column("grant_secrets", "jkt")? {
            db.add_column("grant_secrets", "jkt", "TEXT")?;
        }
        // How many times the client of an OAuth grant was given a new credential since this column,
        // and until when the one before still works, if it does ([`new_credential`]).
        db.add_column("grants", "generation", "INTEGER NOT NULL DEFAULT 0")?;
        db.add_column("grants", "old_until", "INTEGER")?;
        // Which of them an access token was got with. None: the one its client has now.
        db.add_column("grant_secrets", "generation", "INTEGER")?;
        // Where an approval's chat card is (`{install, channel, ts}`), once posted.
        if !db.has_column("approvals", "chat")? {
            db.add_column("approvals", "chat", "TEXT")?;
        }
        if !db.has_column("audit", "client")? {
            db.add_column("audit", "client", "TEXT")?;
        }
        // The person who did it (`?user=`): only rows a person made pay for the index.
        if !db.has_column("audit", "user_id")? {
            db.add_column("audit", "user_id", "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS audit_user ON audit (user_id, at) WHERE user_id IS NOT NULL;")?;
        // The MCP connection that made it (`?connection=`): older rows have none.
        if !db.has_column("audit", "connection")? {
            db.add_column("audit", "connection", "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS audit_connection ON audit (connection, at) WHERE connection IS NOT NULL;")?;
        // The rule that allowed or asked ([`crate::decided::Decided`], JSON): older rows have none.
        if !db.has_column("audit", "rule")? {
            db.add_column("audit", "rule", "TEXT")?;
        }
        // How it ended, when its status doesn't say (`AuditEvent::outcome`): older rows have none.
        if !db.has_column("audit", "outcome")? {
            db.add_column("audit", "outcome", "TEXT")?;
        }
        // What environment and path a request was about (a remembered approval keeps to them), and
        // who approved it so far (a policy can ask for several people).
        // ...and the route's own rule a lend's approval covers too (`also`).
        // ...and the one secret key a lend's approval is about (`scope_key`).
        // ...and why the flow guard asked, when it did (`flow`).
        // ...and the fresh factor each approver proved, by approver (`fresh_factors`).
        // ...and why it asked (`asked_because`, JSON).
        // ...and the request's query string (`query`), which it was asked for too.
        // ...and the headers that change what it does (`carries`, JSON).
        // ...and what a flow guard's yes lets through for the guard's hour (`flow_pass`: the call
        // it was asked for, kept when it asked, so spending it never decides what passes).
        for col in ["environment", "scope_path", "scope_index", "approved_by", "also", "scope_key", "flow", "fresh_factors", "asked_because", "query", "carries", "flow_pass"] {
            if !db.has_column("approvals", col)? {
                db.add_column("approvals", col, "TEXT")?;
            }
        }
        // Decisions in the order they were made (MCP Events' `access.approval` reads after one):
        // given in the deciding write, so a reader past one never misses an earlier one.
        if !db.has_column("approvals", "decided_seq")? {
            db.add_column("approvals", "decided_seq", "INTEGER")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS approvals_decided ON approvals (decided_seq);")?;
        if !db.has_column("grants", "rate_per_minute")? {
            db.add_column("grants", "rate_per_minute", "INTEGER")?;
        }
        if !db.has_column("grants", "user_id")? {
            db.add_column("grants", "user_id", "TEXT")?;
        }
        // Whose an alert is (a person's token's decoy, revocation or finding); none: the operator's.
        if !db.has_column("access_alerts", "user_id")? {
            db.add_column("access_alerts", "user_id", "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS access_alerts_user ON access_alerts (user_id, seq);")?;
        // MCP calls by tool (agent activity, failure jumps): only rows that name a tool, so the
        // rest of the audit log's writes don't pay for it.
        db.ensure_schema("CREATE INDEX IF NOT EXISTS audit_tool ON audit (tool, at) WHERE tool IS NOT NULL;")?;
        db.ensure_schema("CREATE INDEX IF NOT EXISTS grants_user ON grants (user_id);")?;
        // The token list's order, a page at a time (`Store::grants_page`).
        db.ensure_schema("CREATE INDEX IF NOT EXISTS grants_created ON grants (created_at, id);")?;
        // Why it was revoked, when roll did it (a leaked secret).
        if !db.has_column("grants", "decoy")? {
            db.add_column("grants", "decoy", "INTEGER")?;
        }
        if !db.has_column("grants", "revoked_why")? {
            db.add_column("grants", "revoked_why", "TEXT")?;
        }
        // Rules a person allowed for a while when approving ("for an hour").
        if !db.has_column("grants", "temp_rules")? {
            db.add_column("grants", "temp_rules", "TEXT")?;
        }
        if !db.has_column("grants", "ask_otherwise")? {
            db.add_column("grants", "ask_otherwise", "INTEGER")?;
        }
        // A token that works only from a time on (Cloudflare's TTL start).
        if !db.has_column("grants", "not_before")? {
            db.add_column("grants", "not_before", "INTEGER")?;
        }
        // A person's token waiting for an admin's approval (the policy's `approve_people`).
        if !db.has_column("grants", "pending")? {
            db.add_column("grants", "pending", "INTEGER")?;
        }
        // When an admin approved a person's token (a token made before the policy has none).
        if !db.has_column("grants", "approved_at")? {
            db.add_column("grants", "approved_at", "INTEGER")?;
        }
        // Who approved or denied a person's token (an admin's id, or "operator").
        if !db.has_column("grants", "decided_by")? {
            db.add_column("grants", "decided_by", "TEXT")?;
        }
        // What a token's secret looks like, to tell it apart (`rlt_…a1b2`, as Stripe lists keys).
        if !db.has_column("grants", "hint")? {
            db.add_column("grants", "hint", "TEXT")?;
        }
        // What each token's rules can name, by product (`*`: any) and project (a slug or an id;
        // `*`: every project), so a product asks for the few that can reach one project
        // ([`Store::naming`]) instead of reading every token. Kept by [`name_rules`] in every write
        // of `rules` or `temp_rules`; `named` is the rules it was derived from ([`names_stamp`]).
        db.ensure_schema(
            "CREATE TABLE IF NOT EXISTS grant_names (product TEXT NOT NULL, name TEXT NOT NULL, grant_id TEXT NOT NULL, PRIMARY KEY (product, name, grant_id)) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS grant_names_grant ON grant_names (grant_id);",
        )?;
        if !db.has_column("grants", "named")? {
            db.add_column("grants", "named", "TEXT")?;
        }
        // A bootstrap token's id on it, every machine credential from it and every token their
        // logins got (store/bootstrap.rs): a spent secret used again revokes them all at once.
        if !db.has_column("grants", "chain")? {
            db.add_column("grants", "chain", "TEXT")?;
        }
        // A bot's turn's grant: the namespace of the turn's space (crate::turns, `space`).
        if !db.has_column("grants", "space")? {
            db.add_column("grants", "space", "TEXT")?;
        }
        // A bot's turn's grant: the grant that asked its turn, which it's never wider than
        // (crate::turns, `asked_within`; read on every request).
        if !db.has_column("grants", "asked_within")? {
            db.add_column("grants", "asked_within", "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS grants_chain ON grants (chain) WHERE chain IS NOT NULL;")?;
        // Whether its person signed the client in themselves ([`Grant::consented`]). No default:
        // an OAuth grant without an answer is one [`Store::backfill_consented`] hasn't seen.
        if !db.has_column("grants", "consented")? {
            db.add_column("grants", "consented", "INTEGER")?;
        }
        // An exchanged child's parent (store/exchange.rs): revoking a grant finds its children.
        if !db.has_column("grants", "parent")? {
            db.add_column("grants", "parent", "TEXT")?;
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS grants_parent ON grants (parent) WHERE parent IS NOT NULL;")?;
        // The flow guard's marks (crate::flow): when the grant last read outside text and private
        // data, and what. On the grant's row, so the gate reads them in the lookup it does anyway.
        // `private_from`: where the private data came from (flow::Sources, JSON).
        for (col, ty) in [("untrusted_at", "INTEGER"), ("untrusted_what", "TEXT"), ("private_at", "INTEGER"), ("private_what", "TEXT"), ("private_from", "TEXT")] {
            if !db.has_column("grants", col)? {
                db.add_column("grants", col, ty)?;
            }
        }
        // Sponsors, suspensions and access reviews (docs/permissions.md, "Sponsors").
        for (col, ty) in [("sponsor", "TEXT"), ("suspended_at", "INTEGER"), ("suspended_why", "TEXT"), ("suspended_by", "TEXT"), ("suspended_note", "TEXT"), ("reviewed_at", "INTEGER"), ("review_told", "INTEGER")] {
            if !db.has_column("grants", col)? {
                db.add_column("grants", col, ty)?;
            }
        }
        db.ensure_schema("CREATE INDEX IF NOT EXISTS grants_sponsor ON grants (sponsor) WHERE sponsor IS NOT NULL;")?;
        // A person's yes to one destination of a marked grant, for the guard's hour.
        // Daily quotas' counts (store/quota.rs).
        db.ensure_schema(quota::SCHEMA)?;
        // The checkup's stored findings (docs/permissions.md, "Stored findings"): one row per token
        // the hourly scan checked, with the stamp of the rules it was worked out from
        // ([`rules_stamp`]) and when.
        db.ensure_schema("CREATE TABLE IF NOT EXISTS checkup_findings (grant_id TEXT PRIMARY KEY, stamp TEXT NOT NULL, narrower INTEGER NOT NULL, computed_at INTEGER NOT NULL) WITHOUT ROWID;")?;
        db.ensure_schema("CREATE TABLE IF NOT EXISTS flow_passes (grant_id TEXT NOT NULL, target TEXT NOT NULL, until INTEGER NOT NULL, approval TEXT NOT NULL, PRIMARY KEY (grant_id, target));")?;
        // When each person was last cut off (`revoke_person`, kept a day): what products hold
        // open of theirs on any node ends if it was opened before (`Store::cut_offs_since`).
        db.ensure_schema("CREATE TABLE IF NOT EXISTS person_cut_offs (user_id TEXT PRIMARY KEY, at INTEGER NOT NULL) WITHOUT ROWID;")?;
        db.ensure_schema(crate::audit_chain::SCHEMA)?;
        crate::audit_chain::migrate(&db)?;
        // The audit writer (code_sql::batch): rows the database refuses are kept and tried again.
        let (writer, key) = (db.clone(), audit_key.clone());
        let audit_writer = code_sql::batch::Batcher::spawn("roll-access-audit", AUDIT_QUEUE, AUDIT_BATCH, move |rows| write_audit(&writer, key.as_ref(), rows))
            .map_err(|e| Error::Internal(e.to_string()))?;
        db.ensure_schema(crate::spool::SCHEMA)?;
        let store = Store { db, touched: Default::default(), audit_writer, audit_key, spool: Default::default(), spool_home: Default::default() };
        // A read region's replica (docs/secrets/multi-region.md) writes nothing: the home's nodes
        // fill these in, and the rows replicate.
        if store.db.is_read_only() {
            return Ok(store);
        }
        // Grants' months for unusual behaviour (store/usage.rs).
        store.start_usage()?;
        store.backfill_names()?;
        store.backfill_consented()?;
        Ok(store)
    }

    /// OAuth grants with no answer yet for `consented` (made before the column, or by a node
    /// that didn't write it during an upgrade) get theirs from how each was made: a person's, by
    /// the consent screen or a device code, which is every OAuth grant that isn't an enterprise
    /// app's sign-in (`created_by` `enterprise:<issuer>`) or a machine client's own (`mcl_…`, the
    /// confidential client its row names). Every start checks, so one that stopped halfway is
    /// finished; a grant that has its answer is never touched again.
    fn backfill_consented(&self) -> Result<()> {
        self.db.write(|c| {
            c.execute(
                "UPDATE grants SET consented = CASE WHEN user_id IS NOT NULL AND created_by NOT LIKE 'enterprise:%' AND COALESCE(substr(client_id, 1, 4), '') <> 'mcl_' \
                 AND id NOT IN (SELECT grant_id FROM oauth_clients WHERE confidential = 1 AND grant_id IS NOT NULL) THEN 1 ELSE 0 END \
                 WHERE kind = 'oauth' AND consented IS NULL",
                (),
            )?;
            Ok::<_, Error>(())
        })
    }

    /// Tokens whose `grant_names` don't match their rules (made before the table, or written by a
    /// node that didn't keep it during an upgrade) get theirs, one write for all of them; every
    /// start checks, so it runs once and again only if something was missed.
    fn backfill_names(&self) -> Result<()> {
        let rows: Vec<(String, String, Option<String>, Option<String>)> =
            self.db.read(|c| c.query("SELECT id, rules, temp_rules, named FROM grants WHERE kind <> 'workload'", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))))?;
        let stale: Vec<String> = rows.into_iter().filter(|(_, rules, temp, named)| named.as_deref() != Some(names_stamp(rules, temp.as_deref()).as_str())).map(|(id, ..)| id).collect();
        if !stale.is_empty() {
            // `name_rules` reads each row again inside the write: a change since the read wins.
            self.db.write(|c| stale.iter().try_for_each(|id| name_rules(c, id)))?;
        }
        Ok(())
    }

    /// Live tokens and connections (not workloads), newest first, with a rule (or a rule allowed
    /// for a while) that can name `project` for `product`: a rule for `product` or `*`, naming it
    /// by slug or id or naming every project. One indexed read of `grant_names`, whatever the
    /// number of tokens; a superset (environments, paths, lapsed temporary rules aren't
    /// considered), so the caller still judges each grant.
    pub fn naming(&self, product: &str, project: &str) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.id IN (SELECT grant_id FROM grant_names WHERE product IN (?, '*') AND name IN (?, '*')) \
                     AND g.kind <> 'workload' AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id"
                ),
                params![product, project],
                grant_row,
            )
        })?)
    }

    /// Live tokens and connections (not workloads), newest first, with a rule (or a rule allowed
    /// for a while) for `product` or `*` that names `name` itself, as a resource's id or a
    /// project's: never the ones that name every resource. The same indexed read as
    /// [`Store::naming`], and a superset as it is.
    pub fn naming_only(&self, product: &str, name: &str) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| {
            c.query(
                &format!(
                    "SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.id IN (SELECT grant_id FROM grant_names WHERE product IN (?, '*') AND name = ?) \
                     AND g.kind <> 'workload' AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id"
                ),
                params![product, name],
                grant_row,
            )
        })?)
    }

    /// A setting (JSON), by key: `notify` (where approvals are posted).
    pub fn setting(&self, key: &str) -> Result<Option<Value>> {
        Ok(self.setting_text(key)?.and_then(|v| serde_json::from_str(&v).ok()))
    }

    /// [`Store::setting`] as it's stored, for one whose value nobody may take for none when it
    /// can't be understood (the policy).
    pub fn setting_text(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional())?)
    }

    /// The policy as it's stored, and which repos its guardrails name (follow.rs), read together.
    pub fn policy(&self) -> Result<(Option<String>, Option<String>)> {
        self.db.read(policy_texts)
    }

    /// Store the policy and which repos its guardrails name, in one write. With `seen`, only while
    /// both are stored as they were read then: what somebody wrote meanwhile stays.
    pub fn set_policy(&self, p: &crate::Policy, seen: Option<(&str, Option<&str>)>) -> Result<()> {
        let (policy, repos) = (json!(p).to_string(), json!(*p.repos).to_string());
        self.db.write(|c| {
            if let Some((policy, repos)) = seen {
                let stored = policy_texts(c)?;
                if (stored.0.as_deref(), stored.1.as_deref()) != (Some(policy), repos) {
                    return Ok::<_, Error>(());
                }
            }
            for (key, value) in [("policy", &policy), (POLICY_REPOS, &repos)] {
                c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, value])?;
            }
            Ok(())
        })
    }

    /// Claim `day` for a once-a-day job named `key`: true for the first caller of the day, on any
    /// node (read and written in one transaction).
    pub fn claim_day(&self, key: &str, day: i64) -> Result<bool> {
        self.db.write(|c| {
            let last: Option<String> = c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional()?;
            if last.and_then(|v| v.parse::<i64>().ok()) == Some(day) {
                return Ok::<_, Error>(false);
            }
            c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, day.to_string()])?;
            Ok(true)
        })
    }

    pub fn set_setting(&self, key: &str, value: &Value) -> Result<()> {
        let v = value.to_string();
        self.db.write(|c| {
            c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, v])?;
            Ok::<_, Error>(())
        })
    }

    /// Where an approval's chat card was posted.
    pub fn set_approval_chat(&self, id: &str, chat: &Value) -> Result<()> {
        let v = chat.to_string();
        self.db.write(|c| c.execute("UPDATE approvals SET chat = ? WHERE id = ?", params![v, id]))?;
        Ok(())
    }

    pub fn approval_chat(&self, id: &str) -> Result<Option<Value>> {
        let v: Option<Option<String>> = self.db.read(|c| c.query_row("SELECT chat FROM approvals WHERE id = ?", [id], |r| r.get(0)).optional())?;
        Ok(v.flatten().and_then(|v| serde_json::from_str(&v).ok()))
    }

    // ── grants ──

    /// Store a new grant; the token is returned this once.
    /// The ids of the grants `user` owns (live or not).
    pub fn grant_ids_of(&self, user: &str) -> Result<std::collections::HashSet<String>> {
        Ok(self.db.read(|c| c.query("SELECT id FROM grants WHERE user_id = ?", [user], |r| r.get::<_, String>(0)))?.into_iter().collect())
    }

    /// A new grant; `user`: whose own token it is (it acts as them), `None` for the operator's.
    /// Never a consented one ([`Grant::consented`]): a person's own sign-in goes through
    /// [`Store::issue_code`] or [`Store::approve_device`].
    pub fn create(&self, new: &NewGrant, kind: GrantKind, created_by: &str, client_id: Option<&str>, user: Option<&str>) -> Result<(Grant, String)> {
        check_name(&new.name)?;
        check_rules(&new.rules)?;
        parse_ip_allow(&new.ip_allow)?;
        check_rate(new.rate_per_minute)?;
        let now = code_sql::now_ms();
        if new.expires_at.is_some_and(|e| e <= now) {
            return Err(Error::BadRequest("expires_at is in the past".into()));
        }
        if let (Some(b), Some(e)) = (new.not_before, new.expires_at)
            && b >= e
        {
            return Err(Error::BadRequest("not_before must come before expires_at".into()));
        }
        let id = new_id("tok");
        let (prefix, secret_kind, secret_expiry) = match kind {
            GrantKind::Token => (TOKEN_PREFIX, "token", None),
            GrantKind::Oauth => (ACCESS_PREFIX, "access", Some(now + ACCESS_TTL_MS)),
            // A session's grant is built per request from memberships, never stored.
            GrantKind::Session => return Err(Error::BadRequest("a session's grant isn't stored".into())),
        };
        let token = new_secret(prefix);
        let rules = serde_json::to_string(&new.rules).map_err(|e| Error::Internal(e.to_string()))?;
        let ip = serde_json::to_string(&new.ip_allow).map_err(|e| Error::Internal(e.to_string()))?;
        let kind_s = if kind == GrantKind::Oauth { "oauth" } else { "token" };
        // Only a grant no person owns has a sponsor (`Grant::sponsorable`).
        let sponsor = new.sponsor.as_deref().filter(|_| user.is_none() && !new.decoy);
        self.db.write(|c| {
            check_room(c, user, now)?;
            let shown = (kind == GrantKind::Token).then(|| hint(&token));
            c.execute(
                "INSERT INTO grants (id, name, kind, rules, expires_at, ip_allow, created_by, created_at, client_id, rate_per_minute, user_id, ask_otherwise, not_before, pending, hint, decoy, consented, sponsor, reviewed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
                params![id, new.name.trim(), kind_s, rules, new.expires_at, ip, created_by, now, client_id, new.rate_per_minute.map(i64::from), user, new.ask_otherwise, new.not_before, new.pending, shown, new.decoy, sponsor, sponsor.map(|_| now)],
            )?;
            name_rules(c, &id)?;
            c.execute(
                "INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at) VALUES (?, ?, ?, ?, ?)",
                params![hash(&token), id, secret_kind, secret_expiry, now],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((self.get(&id)?, token))
    }

    /// A decoy was used from `ip`: when and where, as a token's use is shown.
    pub fn tripped(&self, id: &str, ip: Option<&str>) -> Result<()> {
        let now = code_sql::now_ms();
        self.db.write(|c| c.execute("UPDATE grants SET last_used_at = ?, last_used_ip = ? WHERE id = ? AND decoy = 1", params![now, ip, id]))?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Grant> {
        self.db
            .read(|c| c.query_row(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.id = ?"), [id], grant_row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no token {id}")))
    }

    /// Every token and connection, newest first (revoked ones too), not workloads
    /// ([`Store::workloads`]): they come and go by the minute. Only for roll's own sweeps that must
    /// see each one (the checkup, expiry reminders); an answer's list pages ([`Store::grants_page`]).
    pub fn list(&self) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.kind <> 'workload' ORDER BY g.created_at DESC, g.id"), (), grant_row))?)
    }

    /// `user`'s tokens and connections that aren't revoked (one indexed read, `grants_user`).
    pub fn live_of_user(&self, user: &str) -> Result<Vec<Grant>> {
        Ok(self.db.read(|c| c.query(&format!("SELECT {GRANT_COLUMNS} FROM {GRANT_FROM} WHERE g.user_id = ? AND g.kind <> 'workload' AND g.revoked_at IS NULL ORDER BY g.created_at DESC, g.id"), [user], grant_row))?)
    }

    /// Revoke workload grant `id` (and only a workload grant), with why. Whether it was live.
    pub fn revoke_workload(&self, id: &str, why: &str) -> Result<bool> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let n = c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND kind = 'workload' AND revoked_at IS NULL", params![now, why, id])?;
            if n > 0 {
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id])?;
                end_approvals(c, id, now, ENDED_REVOKED)?;
            }
            Ok::<_, Error>(n > 0)
        })
    }

    /// Revoke decoy grant `id` (and only a decoy), with why. Whether it was live.
    pub fn revoke_decoy(&self, id: &str, why: &str) -> Result<bool> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let n = c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND decoy = 1 AND revoked_at IS NULL", params![now, why, id])?;
            if n > 0 {
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id])?;
                end_approvals(c, id, now, ENDED_REVOKED)?;
            }
            Ok::<_, Error>(n > 0)
        })
    }

    /// A workload grant (`Access::mint_workload`): a token for `minutes`, whose secret dies with it.
    /// `via`: the live machine credential whose login it is, whose chain it joins: it counts toward
    /// that chain's [`CHAIN_MAX_LOGINS`], not the shared [`MAX_WORKLOADS`] and
    /// [`OWNER_MAX_WORKLOADS`], in the same write.
    pub fn create_workload(&self, new: &NewGrant, minutes: u32, created_by: &str, user: Option<&str>, via: Option<&str>) -> Result<(Grant, String)> {
        check_name(&new.name)?;
        check_rules(&new.rules)?;
        parse_ip_allow(&new.ip_allow)?;
        if !WORKLOAD_MINUTES.contains(&minutes) {
            return Err(Error::BadRequest(format!("a workload lives {} to {} minutes", WORKLOAD_MINUTES.start(), WORKLOAD_MINUTES.end())));
        }
        let now = code_sql::now_ms();
        let until = now + i64::from(minutes) * 60_000;
        let id = new_id("tok");
        let token = new_secret(TOKEN_PREFIX);
        let rules = serde_json::to_string(&new.rules).map_err(|e| Error::Internal(e.to_string()))?;
        let ip = serde_json::to_string(&new.ip_allow).map_err(|e| Error::Internal(e.to_string()))?;
        self.db.write(|c| {
            // A machine's login counts toward its chain below, not the room CI logins share.
            if via.is_none() {
                let live: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE {COUNTED_WORKLOADS}"), [now], |r| r.get(0))?;
                if live as usize >= MAX_WORKLOADS {
                    return Err(Error::Conflict(format!("at most {MAX_WORKLOADS} live workload tokens")));
                }
                let theirs: i64 = c.query_row(&format!("SELECT COUNT(*) FROM grants WHERE {COUNTED_WORKLOADS} AND created_by = ?"), params![now, created_by], |r| r.get(0))?;
                if theirs as usize >= OWNER_MAX_WORKLOADS {
                    return Err(Error::Conflict(format!("at most {OWNER_MAX_WORKLOADS} live workload tokens for one owner's identities")));
                }
            }
            let chain = via.map(|v| bootstrap::chain_via(c, v, now)).transpose()?;
            if let Some(chain) = &chain {
                let logins: i64 = c.query_row("SELECT COUNT(*) FROM grants WHERE chain = ? AND kind = 'workload' AND revoked_at IS NULL AND expires_at > ? AND rules <> '[]'", params![chain, now], |r| r.get(0))?;
                if logins as usize >= CHAIN_MAX_LOGINS {
                    return Err(Error::Conflict(format!("at most {CHAIN_MAX_LOGINS} live login tokens for one machine: its processes share the one it has (roll's CLI keeps it beside the machine credential), or log in again once one ends (each within {} minutes)", WORKLOAD_MINUTES.end())));
                }
            }
            c.execute(
                "INSERT INTO grants (id, name, kind, rules, expires_at, ip_allow, created_by, created_at, client_id, rate_per_minute, user_id, ask_otherwise, chain) VALUES (?, ?, 'workload', ?, ?, ?, ?, ?, NULL, ?, ?, 0, ?)",
                params![id, new.name.trim(), rules, until, ip, created_by, now, new.rate_per_minute.map(i64::from), user, chain],
            )?;
            c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at) VALUES (?, ?, 'token', ?, ?)", params![hash(&token), id, until, now])?;
            Ok(())
        })?;
        Ok((self.get(&id)?, token))
    }

    /// The grant a presented secret belongs to, when both are live. Looked up every time.
    /// Why a live token `secret` isn't honoured yet, so its refusal can say so (only asked once
    /// [`Store::by_secret`] found nothing): it waits for an admin, or starts later.
    pub fn not_yet(&self, secret: &str) -> Result<Option<NotYet>> {
        let now = code_sql::now_ms();
        let h = hash(secret);
        let row = self.db.read(|c| {
            c.query_row(
                &format!("SELECT {GRANT_COLUMNS}, s.kind, s.expires_at FROM grant_secrets s JOIN grants g ON g.id = s.grant_id LEFT JOIN oauth_clients c ON c.id = g.client_id WHERE s.hash = ?"),
                [&h],
                |r| Ok((grant_row(r)?, r.get::<_, String>(after_grant(0))?, r.get::<_, Option<i64>>(after_grant(1))?)),
            )
            .optional()
        })?;
        Ok(row.filter(|(g, kind, exp)| kind == "token" && exp.is_none_or(|e| e > now) && g.live(now)).and_then(|(g, ..)| {
            if g.pending {
                Some(NotYet::Pending)
            } else {
                g.not_before.filter(|b| *b > now).map(NotYet::Starts)
            }
        }))
    }

    /// An admin's decision on a pending token: approved, it works (from its start); denied, it's
    /// revoked, saying so.
    pub fn decide_pending(&self, id: &str, approve: bool, by: &str) -> Result<Grant> {
        let now = code_sql::now_ms();
        let changed = self.db.write(|c| {
            // Waiting, or a person's that was never asked (made before the policy asked).
            let waits = "(pending = 1 OR (user_id IS NOT NULL AND approved_at IS NULL)) AND revoked_at IS NULL";
            if approve {
                c.execute(&format!("UPDATE grants SET pending = 0, approved_at = ?, decided_by = ? WHERE id = ? AND {waits}"), params![now, by, id])
            } else {
                c.execute(&format!("UPDATE grants SET pending = 0, revoked_at = ?, revoked_why = 'an admin denied it', decided_by = ? WHERE id = ? AND {waits}"), params![now, by, id])
            }
        })?;
        if changed == 0 {
            return Err(Error::Conflict("the token isn't waiting for approval".into()));
        }
        self.get(id)
    }

    /// Whether `secret` is a token's old one a rotation left working for a while (only those carry
    /// an end: OAuth access tokens are their own kind, and a workload's token ends with its grant).
    pub fn in_grace(&self, secret: &str) -> Result<bool> {
        let h = hash(secret);
        let end: Option<Option<i64>> = self.db.read(|c| {
            c.query_row("SELECT s.expires_at FROM grant_secrets s JOIN grants g ON g.id = s.grant_id WHERE s.hash = ? AND s.kind = 'token' AND g.kind <> 'workload'", [&h], |r| r.get(0)).optional()
        })?;
        Ok(end.flatten().is_some())
    }

    /// Bind tokens just made, before their client has them, to a DPoP key (`jkt`, its JWK's
    /// thumbprint): from then on each works only with a proof by that key. Unshown, an unbound
    /// one left by a failure here is never used.
    pub fn bind_dpop(&self, secrets: &[&str], jkt: &str) -> Result<()> {
        self.db.write(|c| {
            for s in secrets {
                c.execute("UPDATE grant_secrets SET jkt = ? WHERE hash = ?", params![jkt, hash(s)])?;
            }
            Ok::<_, Error>(())
        })
    }

    pub fn by_secret(&self, secret: &str) -> Result<Option<Grant>> {
        let now = code_sql::now_ms();
        let h = hash(secret);
        let row = self.db.read(|c| {
            c.query_row(                &format!("SELECT {GRANT_COLUMNS}, s.kind, s.expires_at, s.read_only, s.audience, s.jkt, COALESCE(s.generation, g.generation) FROM grant_secrets s JOIN grants g ON g.id = s.grant_id LEFT JOIN oauth_clients c ON c.id = g.client_id WHERE s.hash = ?"),
                [&h],
                |r| {
                    let mut g = grant_row(r)?;
                    if r.get::<_, i64>(after_grant(2))? != 0 {
                        g.read_only();
                    }
                    g.mcp_only = r.get::<_, Option<String>>(after_grant(3))?.as_deref() == Some(AUDIENCE_MCP);
                    g.dpop_jkt = r.get(after_grant(4))?;
                    let (kind, until) = (r.get::<_, String>(after_grant(0))?, r.get::<_, Option<i64>>(after_grant(1))?);
                    if kind == "access" {
                        g.access = Some(roll_auth::AccessToken { until: until.unwrap_or(i64::MAX), generation: r.get(after_grant(5))? });
                    }
                    Ok((g, kind, until))
                },
            )
            .optional()
        })?;
        // A refresh token opens nothing but the token endpoint.
        // Only what signs a request in: a token's secret or an access token (never a refresh
        // token, spent or not).
        // An exchanged child only while its ancestors hold it.
        // A suspended one is found: the gate answers it as suspended (`Access::standing`).
        match row.filter(|(g, kind, exp)| matches!(kind.as_str(), "token" | "access") && exp.is_none_or(|e| e > now) && g.started(now)) {
            Some((g, ..)) if self.lineage_holds(&g, now)? => Ok(Some(g)),
            _ => Ok(None),
        }
    }

    /// Grant `id` as whatever was opened with it is asked about later, and when that runs out by
    /// itself (unix ms): at the grant's end, or at the end a rotation left what it was opened with
    /// (`secret`). `None`: that was rotated away, or went with the grant.
    ///
    /// An access token's own hour ends nothing. What does is its client getting a new credential
    /// ([`new_credential`]), or the token being revoked by itself (RFC 7009): then it's gone before
    /// its hour is over.
    pub fn opened_with(&self, id: &str, secret: Option<&roll_auth::TokenSecret>) -> Result<Option<(Grant, Option<i64>)>> {
        type Row = (Grant, i64, Option<i64>, Option<String>, Option<i64>);
        let hash = secret.map(|s| s.hash.to_string());
        let (grant, generation, old_until, kept, end): Row = self
            .db
            .read(|c| {
                c.query_row(
                    &format!("SELECT {GRANT_COLUMNS}, g.generation, g.old_until, s.hash, s.expires_at FROM {GRANT_FROM} LEFT JOIN grant_secrets s ON s.grant_id = g.id AND s.hash = ? WHERE g.id = ?"),
                    params![hash, id],
                    |r| Ok((grant_row(r)?, r.get(after_grant(0))?, r.get(after_grant(1))?, r.get(after_grant(2))?, r.get(after_grant(3))?)),
                )
                .optional()
            })?
            .ok_or_else(|| Error::NotFound(format!("no token {id}")))?;
        let its_end = match secret.map(|s| s.access) {
            None => None,
            Some(None) if kept.is_none() => return Ok(None),
            Some(None) => end,
            Some(Some(t)) if kept.is_none() && code_sql::now_ms() + CLOCKS_MS < t.until => return Ok(None),
            Some(Some(t)) if t.generation >= generation => None,
            // Its client has the next credential, and this one works on for now.
            Some(Some(t)) if t.generation + 1 == generation && old_until.is_some() => old_until,
            Some(Some(_)) => return Ok(None),
        };
        let ends = grant.expires_at.into_iter().chain(its_end).min();
        Ok(Some((grant, ends)))
    }

    /// A workload token is fixed (minutes, within its identity's scope): never edited, rotated or
    /// grown by a remembered approval, only revoked or left to end.
    fn changeable(&self, id: &str) -> Result<()> {
        if self.get(id)?.kind == "workload" {
            return Err(Error::Conflict("a workload token can't be changed: it ends in minutes; revoke it instead".into()));
        }
        Ok(())
    }

    pub fn update(&self, id: &str, change: &GrantChange) -> Result<Grant> {
        self.changeable(id)?;
        if let Some(n) = &change.name {
            check_name(n)?;
        }
        if let Some(r) = &change.rules {
            check_rules(r)?;
        }
        if let Some(ip) = &change.ip_allow {
            parse_ip_allow(ip)?;
        }
        if let Some(rate) = change.rate_per_minute {
            check_rate(rate)?;
        }
        self.db.write(|c| {
            let revoked: Option<Option<i64>> = c.query_row("SELECT revoked_at FROM grants WHERE id = ?", [id], |r| r.get(0)).optional()?;
            match revoked {
                None => return Err(Error::NotFound(format!("no token {id}"))),
                Some(Some(_)) => return Err(Error::Conflict("the token is revoked".into())),
                Some(None) => {}
            }
            if let Some(n) = &change.name {
                c.execute("UPDATE grants SET name = ? WHERE id = ?", params![n.trim(), id])?;
            }
            if let Some(r) = &change.rules {
                set_rules(c, id, &serde_json::to_string(r).unwrap_or_default())?;
            }
            if let Some(e) = &change.expires_at {
                c.execute("UPDATE grants SET expires_at = ? WHERE id = ?", params![*e, id])?;
            }
            if let Some(b) = &change.not_before {
                c.execute("UPDATE grants SET not_before = ? WHERE id = ?", params![*b, id])?;
            }
            if let Some(ip) = &change.ip_allow {
                c.execute("UPDATE grants SET ip_allow = ? WHERE id = ?", params![serde_json::to_string(ip).unwrap_or_default(), id])?;
            }
            if let Some(rate) = &change.rate_per_minute {
                c.execute("UPDATE grants SET rate_per_minute = ? WHERE id = ?", params![rate.map(i64::from), id])?;
            }
            if let Some(ask) = change.ask_otherwise {
                c.execute("UPDATE grants SET ask_otherwise = ? WHERE id = ?", params![ask, id])?;
            }
            if let Some(p) = change.pending {
                c.execute("UPDATE grants SET pending = ? WHERE id = ?", params![p, id])?;
            }
            Ok(())
        })?;
        self.get(id)
    }

    /// Revoke a grant and forget its secrets: every one of them stops working on its next use.
    pub fn revoke(&self, id: &str) -> Result<Grant> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let n = c.execute("UPDATE grants SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL", params![now, id])?;
            if n == 0 && c.query_row("SELECT 1 FROM grants WHERE id = ?", [id], |_| Ok(())).optional()?.is_none() {
                return Err(Error::NotFound(format!("no token {id}")));
            }
            c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id])?;
            revoke_children(c, id, now, "the token it was made from was revoked")?;
            Ok(())
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        self.get(id)
    }

    /// Revoke every grant in `ids` at once, with why (an incident's cut-off): all or none, an
    /// unknown id refuses the lot. One already revoked keeps its first time and why. The grants as
    /// they are now, in `ids`' order.
    pub fn revoke_many(&self, ids: &[String], why: &str) -> Result<Vec<Grant>> {
        if ids.is_empty() || ids.len() > MAX_REVOKE {
            return Err(Error::BadRequest(format!("1 to {MAX_REVOKE} token ids")));
        }
        let why: String = why.chars().filter(|c| !c.is_control()).take(300).collect();
        let now = code_sql::now_ms();
        self.db.write(|c| {
            for id in ids {
                if c.query_row("SELECT 1 FROM grants WHERE id = ?", [id.as_str()], |_| Ok(())).optional()?.is_none() {
                    return Err(Error::NotFound(format!("no token {id}: nothing was revoked")));
                }
            }
            for id in ids {
                c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, why, id])?;
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id.as_str()])?;
                revoke_children(c, id, now, &why)?;
            }
            Ok(())
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        ids.iter().map(|id| self.get(id)).collect()
    }

    /// Allow `rule` on a grant: for good (`until: None`, added to its rules unless they hold it), or
    /// until a time (its temporary rules, the lapsed ones dropped).
    /// `rules` remembered on grant `id` in one write (an approval's: a lend's and its route's own).
    pub fn remember(&self, id: &str, rules: &[roll_auth::scope::Rule], until: Option<i64>, approval: &str) -> Result<Grant> {
        let new = rules;
        self.changeable(id)?;
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let row: Option<(String, Option<String>, Option<i64>)> =
                c.query_row("SELECT rules, temp_rules, revoked_at FROM grants WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((rules, temp, revoked)) = row else { return Err(Error::NotFound(format!("no token {id}"))) };
            if revoked.is_some() {
                return Err(Error::Conflict("the token is revoked".into()));
            }
            match until {
                None => {
                    let mut kept: Scope = serde_json::from_str(&rules).unwrap_or_default();
                    for rule in new {
                        if !kept.0.contains(rule) {
                            kept.0.push(rule.clone());
                        }
                    }
                    set_rules(c, id, &serde_json::to_string(&kept).unwrap_or_default())?;
                }
                Some(until) => {
                    let mut temp = temp;
                    for rule in new {
                        push_temp(c, id, temp.take(), TempRule { rule: rule.clone(), until, approval: Some(approval.to_string()), gated: false }, now)?;
                        temp = c.query_row("SELECT temp_rules FROM grants WHERE id = ?", [id], |r| r.get(0)).optional()?.flatten();
                    }
                }
            }
            Ok(())
        })?;
        self.get(id)
    }

    /// A grant's rules replaced, only if they're still `from` (a proposal made from them).
    pub fn swap_rules(&self, id: &str, from: &Scope, to: &Scope) -> Result<Grant> {
        check_rules(to)?;
        self.db.write(|c| {
            let rules: Option<String> = c.query_row("SELECT rules FROM grants WHERE id = ? AND revoked_at IS NULL", [id], |r| r.get(0)).optional()?;
            let Some(rules) = rules else { return Err(Error::NotFound(format!("no live token {id}"))) };
            if serde_json::from_str::<Scope>(&rules).ok().as_ref() != Some(from) {
                return Err(Error::Conflict("its rules changed since this was proposed: look again".into()));
            }
            set_rules(c, id, &serde_json::to_string(to).unwrap_or_default())?;
            Ok(())
        })?;
        self.get(id)
    }

    /// Take back what an approval allowed a grant for a while (before it lapses), and the
    /// approval itself if its request hasn't used it (the rule may have run it instead).
    pub fn forget(&self, id: &str, approval: &str) -> Result<Grant> {
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let temp: Option<Option<String>> = c.query_row("SELECT temp_rules FROM grants WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let Some(temp) = temp else { return Err(Error::NotFound(format!("no token {id}"))) };
            let mut temp: Vec<TempRule> = temp.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            // Only a live rule this approval made counts (a lapsed one pruned is no match).
            if !temp.iter().any(|t| t.until > now && t.approval.as_deref() == Some(approval)) {
                return Err(Error::NotFound(format!("{approval} allows this token nothing now")));
            }
            temp.retain(|t| t.until > now && t.approval.as_deref() != Some(approval));
            set_temp_rules(c, id, &serde_json::to_string(&temp).unwrap_or_default())?;
            c.execute("UPDATE approvals SET state = 'expired' WHERE id = ? AND grant_id = ? AND state = 'approved'", params![approval, id])?;
            Ok(())
        })?;
        self.get(id)
    }

    /// A leaked secret: the grant it opens, revoked (every secret of it), with why. `None` when
    /// it opens nothing live (already revoked, expired, never ours), or it's a decoy's: a decoy
    /// allows nothing, and being found is what it's for, so it stays armed.
    pub fn revoke_leaked(&self, secret: &str, why: &str) -> Result<Option<Grant>> {
        let h = hash(secret);
        let now = code_sql::now_ms();
        let why: String = why.chars().take(300).collect();
        let id = self.db.write(|c| {
            let id: Option<String> = c
                .query_row(
                    "SELECT s.grant_id FROM grant_secrets s JOIN grants g ON g.id = s.grant_id WHERE s.hash = ? AND (s.expires_at IS NULL OR s.expires_at > ?) AND COALESCE(g.decoy, 0) = 0",
                    params![h, now],
                    |r| r.get(0),
                )
                .optional()?;
            // A machine client's secret: its grant, and so every token it got.
            let id = match id {
                Some(id) => Some(id),
                None => c
                    .query_row(
                        "SELECT o.grant_id FROM oauth_clients o WHERE o.confidential = 1 AND o.grant_id IS NOT NULL AND (o.secret_hash = ? OR (o.old_secret_hash = ? AND o.old_until > ?))",
                        params![h, h, now],
                        |r| r.get(0),
                    )
                    .optional()?,
            };
            let Some(id) = id else { return Ok::<_, Error>(None) };
            let mut n = c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, why, id])?;
            c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [&id])?;
            // The children made from it: whoever has the secret could have made them too.
            n += revoke_children(c, &id, now, &format!("the token it was made from leaked: {why}"))?;
            // A bootstrap token's or machine credential's: its whole chain, spent or not.
            let chain: Option<Option<String>> = c.query_row("SELECT chain FROM grants WHERE id = ?", [&id], |r| r.get(0)).optional()?;
            if let Some(chain) = chain.flatten() {
                for link in c.query("SELECT id FROM grants WHERE chain = ? AND revoked_at IS NULL", [chain.as_str()], |r| r.get::<_, String>(0))? {
                    end_approvals(c, &link, now, ENDED_REVOKED)?;
                }
                n += c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE chain = ? AND revoked_at IS NULL", params![now, why, chain])?;
            }
            Ok((n > 0).then_some(id))
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        id.map(|id| self.get(&id)).transpose()
    }

    /// A new secret for a token, the same rules (the old secret stops working at once). OAuth
    /// connections rotate through their refresh tokens instead.
    /// A new secret for a token; the old ones stop now, or keep working for `keep_old_ms` (at most
    /// a week) so deployments can switch over first (Stripe's "roll key").
    pub fn rotate(&self, id: &str, keep_old_ms: Option<i64>) -> Result<(Grant, String)> {
        self.changeable(id)?;
        let grant = self.get(id)?;
        if grant.kind() != GrantKind::Token {
            return Err(Error::Conflict("an OAuth connection rotates its own tokens: revoke it and connect again".into()));
        }
        if !grant.live(code_sql::now_ms()) {
            return Err(Error::Conflict("the token is revoked or expired".into()));
        }
        let token = new_secret(TOKEN_PREFIX);
        let now = code_sql::now_ms();
        let keep = keep_old_ms.filter(|ms| *ms > 0).map(|ms| ms.min(MAX_KEEP_OLD_MS));
        self.db.write(|c| {
            match keep {
                // The old secrets end then (sooner if they already did), and the spent ones go,
                // a day after their end as in the clean-up.
                Some(ms) => {
                    c.execute("UPDATE grant_secrets SET expires_at = ? WHERE grant_id = ? AND (expires_at IS NULL OR expires_at > ?)", params![now + ms, id, now + ms])?;
                    c.execute("DELETE FROM grant_secrets WHERE grant_id = ? AND expires_at < ?", params![id, now - 24 * 3600 * 1000])?;
                }
                None => {
                    c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [id])?;
                }
            }
            c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at) VALUES (?, ?, 'token', NULL, ?)", params![hash(&token), id, now])?;
            c.execute("UPDATE grants SET hint = ? WHERE id = ?", params![hint(&token), id])?;
            Ok::<_, Error>(())
        })?;
        Ok((self.get(id)?, token))
    }

    /// The grant was used now, from `ip`: written at most once a minute per grant per node.
    pub fn touch(&self, id: &str, ip: Option<&str>) {
        if self.touch_due(&use_key(id, ip)) {
            self.record_use(id, ip);
        }
    }

    /// Whether this node should write a use now (at most once a minute per grant and network:
    /// [`use_key`]), claiming it if so: in memory, so the request that isn't due costs nothing more.
    pub fn touch_due(&self, key: &str) -> bool {
        let now = code_sql::now_ms();
        let mut t = self.touched.lock().unwrap_or_else(|e| e.into_inner());
        if t.get(key).is_some_and(|last| now - last < TOUCH_MS) {
            return false;
        }
        if t.len() > 4 * MAX_GRANTS {
            t.clear();
        }
        t.insert(key.to_string(), now);
        true
    }

    /// Whether `key` was written in the last minute on this node ([`Store::touched_now`]), without
    /// claiming it: a write that fails, or hasn't finished, leaves it due.
    pub fn touched_lately(&self, key: &str) -> bool {
        let now = code_sql::now_ms();
        self.touched.lock().unwrap_or_else(|e| e.into_inner()).get(key).is_some_and(|last| now - last < TOUCH_MS)
    }

    /// `key` was written now (after its write is in): [`Store::touched_lately`] for a minute.
    pub fn touched_now(&self, key: &str) {
        let now = code_sql::now_ms();
        let mut t = self.touched.lock().unwrap_or_else(|e| e.into_inner());
        if t.len() > 4 * MAX_GRANTS {
            t.clear();
        }
        t.insert(key.to_string(), now);
    }

    /// A use claimed by [`Store::touch_due`] that wasn't written after all (a read region sent its
    /// request home): due again at once.
    pub fn untouch(&self, key: &str) {
        self.touched.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }

    /// Whether the grant has been used from `ip`'s network (an address with none: yes).
    pub fn knows_network(&self, id: &str, ip: Option<&str>) -> Result<bool> {
        let Some(net) = ip.and_then(network_of) else { return Ok(true) };
        Ok(self.db.read(|c| c.query_row("SELECT 1 FROM grant_networks WHERE grant_id = ? AND network = ?", params![id, net], |_| Ok(())).optional())?.is_some())
    }

    /// Write a grant's last use (after [`Store::touch_due`]) and the network it came from: a
    /// network it hasn't been used from before, while it's used from few ([`ROAMING`]), comes back
    /// for a person to hear of.
    pub fn record_use(&self, id: &str, ip: Option<&str>) -> Option<NewNetwork> {
        // A read region's replica: the use goes to the spool, and the home writes it (a new
        // network isn't told from there).
        if self.db.is_read_only() {
            self.spool_use(id, ip);
            return None;
        }
        let now = code_sql::now_ms();
        let network = ip.and_then(network_of);
        let r = self.db.write_unsynced(|c| {
            c.execute("UPDATE grants SET last_used_at = ?, last_used_ip = ? WHERE id = ?", params![now, ip, id])?;
            let Some(net) = network.as_deref() else { return Ok::<_, code_sql::Error>(None) };
            // The insert decides what's new: two nodes seeing one new network tell it once.
            let new = c.execute("INSERT INTO grant_networks (grant_id, network, first_at, last_at) VALUES (?, ?, ?, ?) ON CONFLICT (grant_id, network) DO NOTHING", params![id, net, now, now])? > 0;
            if !new {
                c.execute("UPDATE grant_networks SET last_at = ? WHERE grant_id = ? AND network = ?", params![now, id, net])?;
                return Ok(None);
            }
            let known: i64 = c.query_row("SELECT COUNT(*) FROM grant_networks WHERE grant_id = ?", [id], |r| r.get::<_, i64>(0))? - 1;
            // Its first network is where it starts; a token that has roamed isn't news any more.
            Ok((known > 0 && known < ROAMING).then(|| NewNetwork { network: net.to_string(), networks: known + 1 }))
        });
        r.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "recording a token's last use");
            None
        })
    }

    /// How many tokens and connections each person holds, as the write that makes one counts them
    /// ([`check_room`]): the checkup names who is past the policy's `max_tokens_per_person`.
    pub fn counted_per_person(&self) -> Result<std::collections::HashMap<String, i64>> {
        let sql = format!("SELECT user_id, COUNT(*) FROM grants WHERE user_id IS NOT NULL AND {COUNTED_GRANTS} GROUP BY user_id");
        let rows: Vec<(String, i64)> = self.db.read(|c| c.query(&sql, [code_sql::now_ms()], |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().collect())
    }

    /// How many networks each grant has been used from.
    pub fn network_counts(&self) -> Result<std::collections::HashMap<String, i64>> {
        let rows: Vec<(String, i64)> = self.db.read(|c| c.query("SELECT grant_id, COUNT(*) FROM grant_networks GROUP BY grant_id", (), |r| Ok((r.get(0)?, r.get(1)?))))?;
        Ok(rows.into_iter().collect())
    }

    /// The networks a grant has been used from: `(network, first_at, last_at)`, newest first.
    pub fn networks(&self, id: &str) -> Result<Vec<(String, i64, i64)>> {
        Ok(self.db.read(|c| c.query("SELECT network, first_at, last_at FROM grant_networks WHERE grant_id = ? ORDER BY last_at DESC LIMIT 100", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?)
    }

    // ── approvals ──

    /// Whether a grant's asks are parked (docs/permissions.md, "Parked asks"): an unattended
    /// agent's, which no one is watching when it asks.
    pub fn parks(&self, grant: &str) -> Result<bool> {
        Ok(self.db.read(|c| c.query_row("SELECT parks FROM grants WHERE id = ?", [grant], |r| r.get::<_, i64>(0)).optional())?.unwrap_or(0) != 0)
    }

    /// Mark a grant as an unattended agent's (in process only: roll code's bot turns, for a turn no
    /// person waits on): its asks wait [`crate::flow::PARKED_WAIT_MS`] for their person, and an
    /// approved one runs within [`crate::flow::PARKED_RUN_MS`].
    pub fn set_parks(&self, grant: &str) -> Result<()> {
        self.db.write(|c| c.execute("UPDATE grants SET parks = 1 WHERE id = ?", [grant]).map(|_| ()))?;
        Ok(())
    }

    /// A bot turn's grant's standing approvals (in process only: roll code, as it mints the grant
    /// of a routine's turn; docs/code/bots.md §5.12).
    pub fn set_standing(&self, grant: &str, standing: &[crate::flow::Standing]) -> Result<()> {
        let v = serde_json::to_string(standing).unwrap_or_else(|_| "[]".into());
        self.db.write(|c| c.execute("UPDATE grants SET standing = ? WHERE id = ?", params![v, grant]).map(|_| ()))?;
        Ok(())
    }

    /// A grant's standing approvals ([`Store::set_standing`]); none for any other grant.
    pub fn standing_of(&self, grant: &str) -> Result<Vec<crate::flow::Standing>> {
        let v: Option<Option<String>> = self.db.read(|c| c.query_row("SELECT standing FROM grants WHERE id = ? AND revoked_at IS NULL", [grant], |r| r.get(0)).optional())?;
        Ok(v.flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default())
    }

    pub fn ask(&self, a: Ask<'_>) -> Result<Approval> {
        let id = new_id("apr");
        self.db.write(|c| insert_approval(c, &id, &a, code_sql::now_ms()))?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        self.approval(&id)
    }

    /// [`Store::ask`], unless the grant has an approval for this very request waiting already:
    /// that one, read and written in one transaction, so two nodes ask once. `true`: it's new.
    pub fn ask_once(&self, a: Ask<'_>) -> Result<(Approval, bool)> {
        let id = new_id("apr");
        let now = code_sql::now_ms();
        let found = self.db.write(|c| {
            let open: Option<String> = c
                .query_row("SELECT id FROM approvals WHERE grant_id = ? AND request_hash = ? AND state = 'pending' AND expires_at > ? ORDER BY created_at DESC LIMIT 1", params![a.grant.id, a.request_hash, now], |r| r.get(0))
                .optional()?;
            if open.is_some() {
                return Ok(open);
            }
            insert_approval(c, &id, &a, now)?;
            Ok::<_, Error>(None)
        })?;
        match found {
            Some(open) => Ok((self.approval(&open)?, false)),
            None => {
                self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
                Ok((self.approval(&id)?, true))
            }
        }
    }

    /// A person's decision on a held connection's client change (`crate::client_change`), in one
    /// transaction: approving takes the client as it is now into the connection (refused when it
    /// changed again since it was asked: that change asks on its own), denying revokes it.
    pub fn decide_client_change(&self, id: &str, approve: bool, by: &str, reason: Option<&str>) -> Result<Approval> {
        let now = code_sql::now_ms();
        let moved = self.db.write(|c| {
            let row: Option<(String, i64, String, String, Option<String>)> = c
                .query_row("SELECT state, expires_at, grant_id, method, args FROM approvals WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .optional()?;
            let Some((state, expires_at, grant_id, method, args)) = row else { return Err(Error::NotFound(format!("no approval {id}"))) };
            if method != crate::client_change::CLIENT_CHANGED {
                return Err(Error::BadRequest(format!("{id} isn't about a client's change")));
            }
            if state != "pending" || expires_at <= now {
                return Err(Error::Conflict(format!("the approval is {}", if state == "pending" { "expired" } else { state.as_str() })));
            }
            let seq = "decided_seq = (SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals)";
            if !approve {
                c.execute(&format!("UPDATE approvals SET state = 'denied', decided_at = ?, decided_by = ?, reason = ?, {seq} WHERE id = ?"), params![now, by, reason, id])?;
                c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, "its person declined its client's change", grant_id])?;
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [&grant_id])?;
                revoke_children(c, &grant_id, now, "the connection it was made from was revoked")?;
                return Ok(false);
            }
            let asked = args.and_then(|a| serde_json::from_str::<Value>(&a).ok()).and_then(|a| a["fingerprint"].as_str().map(str::to_string));
            let facts: Option<String> = c.query_row("SELECT k.facts FROM grants g JOIN oauth_clients k ON k.id = g.client_id WHERE g.id = ?", [&grant_id], |r| r.get(0)).optional()?.flatten();
            let Some(facts) = facts.filter(|f| asked.as_deref() == Some(crate::client_change::fingerprint(f).as_str())) else {
                // It changed again: this one is over, and the next time roll sees it, it asks anew.
                c.execute("UPDATE approvals SET expires_at = ? WHERE id = ?", params![now, id])?;
                return Ok(true);
            };
            // Approved and applied at once: nothing runs with it later.
            c.execute(&format!("UPDATE approvals SET state = 'used', decided_at = ?, decided_by = ?, approved_by = ?, {seq} WHERE id = ?"), params![now, by, serde_json::to_string(&[by]).unwrap_or_default(), id])?;
            c.execute("UPDATE grants SET client_facts = ? WHERE id = ?", params![facts, grant_id])?;
            Ok::<_, Error>(false)
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        if moved {
            return Err(Error::Conflict("the client changed again since this was asked: approve what it says now (its connection asks again the next time it's used)".into()));
        }
        self.approval(id)
    }

    /// An approval, with `pending` past its expiry shown as `expired`.
    pub fn approval(&self, id: &str) -> Result<Approval> {
        let mut a = self
            .db
            .read(|c| c.query_row(&format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE id = ?"), [id], approval_row).optional())?
            .ok_or_else(|| Error::NotFound(format!("no approval {id}")))?;
        if matches!(a.state.as_str(), "pending" | "approved" | "unconfirmed") && a.expires_at <= code_sql::now_ms() {
            a.state = "expired".into();
        }
        Ok(a)
    }

    /// The approval a grant already has for exactly this request, still pending, approved and
    /// unused, or denied (within its time): sending the request again waits on it, runs with it,
    /// or is refused with the person's reason, as `X-Roll-Approval` would. Never asked again.
    pub fn open_approval(&self, grant: &str, request_hash: &str) -> Result<Option<Approval>> {
        let now = code_sql::now_ms();
        Ok(self.db.read(|c| {
            c.query_row(
                &format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE grant_id = ? AND request_hash = ? AND state IN ('pending', 'approved', 'denied') AND expires_at > ? ORDER BY created_at DESC LIMIT 1"),
                params![grant, request_hash, now],
                approval_row,
            )
            .optional()
        })?)
    }

    /// The newest approvals, in a state and of some grants when given (`Some(&[])`: none).
    /// `state` is one of [`APPROVAL_STATES`].
    pub fn approvals(&self, state: Option<&str>, grants: Option<&[String]>, limit: usize) -> Result<Vec<Approval>> {
        let now = code_sql::now_ms();
        let limit = limit.clamp(1, 500) as i64;
        let mut wheres = Vec::new();
        let mut args: Vec<code_sql::Value> = Vec::new();
        match state {
            Some("pending") => {
                wheres.push("state = 'pending' AND expires_at > ?");
                args.push(code_sql::Value::Int(now));
            }
            Some(s) => {
                wheres.push("state = ?");
                args.push(code_sql::Value::Text(s.to_string()));
            }
            None => {}
        }
        let marks;
        if let Some(gs) = grants {
            if gs.is_empty() {
                return Ok(Vec::new());
            }
            marks = format!("grant_id IN ({})", vec!["?"; gs.len()].join(", "));
            wheres.push(&marks);
            args.extend(gs.iter().map(|g| code_sql::Value::Text(g.clone())));
        }
        args.push(code_sql::Value::Int(limit));
        let filter = if wheres.is_empty() { String::new() } else { format!("WHERE {}", wheres.join(" AND ")) };
        let sql = format!("SELECT {APPROVAL_COLUMNS} FROM approvals {filter} ORDER BY created_at DESC LIMIT ?");
        let rows = self.db.read(|c| c.query(&sql, args.as_slice(), approval_row))?;
        Ok(rows
            .into_iter()
            .map(|mut a| {
                if a.state == "pending" && a.expires_at <= now {
                    a.state = "expired".into();
                }
                a
            })
            .collect())
    }

    /// Decisions after `after` (their `decided_seq`), oldest first, for these grants (all: `None`),
    /// with each one's place.
    pub fn decided_after(&self, after: i64, limit: usize, grants: Option<&[String]>) -> Result<Vec<(i64, Approval)>> {
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Int(after)];
        let only = match grants {
            Some([]) => return Ok(Vec::new()),
            Some(gs) => {
                args.extend(gs.iter().map(|g| code_sql::Value::Text(g.clone())));
                format!(" AND grant_id IN ({})", vec!["?"; gs.len()].join(", "))
            }
            None => String::new(),
        };
        args.push(code_sql::Value::Int(limit.clamp(1, 500) as i64));
        let sql = format!("SELECT {APPROVAL_COLUMNS}, decided_seq FROM approvals WHERE decided_seq > ?{only} ORDER BY decided_seq LIMIT ?");
        let width = APPROVAL_COLUMNS.split(',').count();
        Ok(self.db.read(|c| c.query(&sql, args.as_slice(), |r| Ok((r.get::<_, i64>(width)?, approval_row(r)?))))?)
    }

    /// The newest decision's place (0: none yet).
    pub fn latest_decided(&self) -> Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT COALESCE(MAX(decided_seq), 0) FROM approvals", (), |r| r.get(0)))?)
    }

    /// Decide a pending approval. Approving adds `by` to who approved it; it's approved once
    /// `enough` says they are (one person when no policy rule covers it), and stays pending until
    /// then. A person approves once. Denying decides at once.
    ///
    /// `grants`: an access request's rule, for how long, and whether gates covered it: added to the
    /// token's rules for a while in the same write that approves it, however it was decided.
    ///
    /// `factor`: the fresh second factor `by` proved for it, kept beside their name.
    ///
    /// `before`: the approvals the caller counted over; another landed since is "moved" (409), and
    /// the caller counts again (`crate::counted_again`).
    #[allow(clippy::too_many_arguments)]
    pub fn decide(&self, id: &str, approve: bool, by: &str, reason: Option<&str>, before: &[String], enough: &dyn Fn(&[String]) -> bool, grants: Option<(&roll_auth::scope::Rule, i64, bool)>, factor: Option<&str>) -> Result<Approval> {
        let now = code_sql::now_ms();
        let changed = self.db.write(|c| {
            let row: Option<Pending> = c
                .query_row("SELECT state, expires_at, approved_by, grant_id, fresh_factors FROM approvals WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .optional()?;
            let Some((state, expires_at, so_far, grant_id, factors)) = row else { return Err(Error::NotFound(format!("no approval {id}"))) };
            if state != "pending" || expires_at <= now {
                return Ok(false);
            }
            if !approve {
                c.execute(
                    "UPDATE approvals SET state = 'denied', decided_at = ?, decided_by = ?, reason = ?, expires_at = ?, decided_seq = (SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals) WHERE id = ?",
                    params![now, by, reason, now + APPROVAL_TTL_MS, id],
                )?;
                return Ok(true);
            }
            let mut who: Vec<String> = so_far.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            if who.iter().any(|w| w == by) {
                return Err(Error::Conflict("you've approved this already: it needs someone else too".into()));
            }
            if who != before {
                return Err(Error::Code(409, "moved", "another approval landed meanwhile".into()));
            }
            who.push(by.to_string());
            let list = serde_json::to_string(&who).unwrap_or_default();
            let mut proved: std::collections::BTreeMap<String, String> = factors.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            if let Some(f) = factor {
                proved.insert(by.to_string(), f.to_string());
            }
            let proved = (!proved.is_empty()).then(|| serde_json::to_string(&proved).unwrap_or_default());
            if enough(&who) {
                // An approved request may run within the next ten minutes, once; a parked one (an
                // unattended agent's) within the hour its carry-on needs to start.
                let parks: i64 = c.query_row("SELECT parks FROM grants WHERE id = ?", [&grant_id], |r| r.get(0)).optional()?.unwrap_or(0);
                let ttl = if parks != 0 { crate::flow::PARKED_RUN_MS } else { APPROVAL_TTL_MS };
                c.execute(
                    "UPDATE approvals SET state = 'approved', decided_at = ?, decided_by = ?, approved_by = ?, fresh_factors = ?, expires_at = ?, decided_seq = (SELECT COALESCE(MAX(decided_seq), 0) + 1 FROM approvals) WHERE id = ?",
                    params![now, by, list, proved, now + ttl, id],
                )?;
                if let Some((rule, for_ms, gated)) = grants {
                    let temp: Option<Option<String>> = c.query_row("SELECT temp_rules FROM grants WHERE id = ? AND revoked_at IS NULL", [&grant_id], |r| r.get(0)).optional()?;
                    if let Some(temp) = temp {
                        push_temp(c, &grant_id, temp, TempRule { rule: rule.clone(), until: now + for_ms, approval: Some(id.to_string()), gated }, now)?;
                    }
                }
            } else {
                c.execute("UPDATE approvals SET approved_by = ?, fresh_factors = ? WHERE id = ?", params![list, proved, id])?;
            }
            Ok(true)
        })?;
        self.db.notify_after_commit(crate::APPROVALS_CHANNEL);
        let a = self.approval(id)?;
        if !changed {
            return Err(Error::Conflict(format!("the approval is {}", a.state)));
        }
        Ok(a)
    }

    /// Use an approved approval for the request it was made for: true once. A flow guard's lets the
    /// call it was asked for through for the guard's hour (`flow_pass`, kept when it asked), and an
    /// unusual request's (`passes`: whose, what, until when) the same for the rest of the day, in
    /// the same write.
    pub fn consume(&self, id: &str, grant_id: &str, request_hash: &str, passes: &[(&str, &str, i64)]) -> Result<bool> {
        let n = self.db.write(|c| {
            let now = code_sql::now_ms();
            let n = c.execute(
                "UPDATE approvals SET state = 'used' WHERE id = ? AND grant_id = ? AND request_hash = ? AND state = 'approved' AND expires_at > ?",
                params![id, grant_id, request_hash, now],
            )?;
            let flow: Option<String> = if n == 1 { c.query_row("SELECT flow_pass FROM approvals WHERE id = ?", [id], |r| r.get(0))? } else { None };
            let flow = flow.map(|k| (grant_id, k, now + crate::flow::WINDOW_MS));
            let passes = passes.iter().filter(|_| n == 1).map(|(w, t, u)| (*w, t.to_string(), *u)).chain(flow);
            for (whose, target, until) in passes {
                c.execute(
                    "INSERT INTO flow_passes (grant_id, target, until, approval) VALUES (?, ?, ?, ?) ON CONFLICT (grant_id, target) DO UPDATE SET until = excluded.until, approval = excluded.approval",
                    params![whose, target, until, id],
                )?;
            }
            Ok::<_, Error>(n)
        })?;
        Ok(n == 1)
    }

    // ── the flow guard (crate::flow) ──

    /// Set a grant's mark: now, by `what`. The caller throttles ([`Store::touch_due`]). A private
    /// mark adds its source to the grant's (`flow::Sources`), read and written in the one write.
    ///
    /// An exchanged token (store/exchange.rs) and the tokens of its family share their marks: a
    /// child is a sub-agent whose answers reach its parent's agent, and a parent the guard asked
    /// could otherwise send the data out through a fresh child. The family is the root's tree, at
    /// most [`MAX_EXCHANGE_DEPTH`] deep, all marked in the one write.
    pub fn mark(&self, grant_id: &str, mark: crate::flow::Mark<'_>, what: &str) -> Result<()> {
        let what: String = what.chars().take(200).collect();
        let now = code_sql::now_ms();
        self.db.write(|c| {
            let mut root = grant_id.to_string();
            for _ in 0..MAX_EXCHANGE_DEPTH {
                match c.query_row("SELECT parent FROM grants WHERE id = ?", [root.as_str()], |r| r.get::<_, Option<String>>(0)).optional()?.flatten() {
                    Some(p) => root = p,
                    None => break,
                }
            }
            let (mut family, mut level) = (vec![root.clone()], vec![root]);
            for _ in 0..MAX_EXCHANGE_DEPTH {
                let mut next = Vec::new();
                for p in &level {
                    next.extend(c.query("SELECT id FROM grants WHERE parent = ?", [p.as_str()], |r| r.get::<_, String>(0))?);
                }
                family.extend(next.iter().cloned());
                level = next;
            }
            for id in &family {
                match mark {
                    crate::flow::Mark::Untrusted => c.execute("UPDATE grants SET untrusted_at = ?, untrusted_what = ? WHERE id = ?", params![now, what, id])?,
                    crate::flow::Mark::Private(source) => {
                        let had = c.query_row("SELECT private_from FROM grants WHERE id = ?", [id.as_str()], |r| r.get::<_, Option<String>>(0)).optional()?.flatten();
                        let mut from = crate::flow::Sources::from_column(had.as_deref());
                        from.add(source, now);
                        c.execute("UPDATE grants SET private_at = ?, private_what = ?, private_from = ? WHERE id = ?", params![now, what, from.to_column(), id])?
                    }
                };
            }
            Ok::<_, Error>(())
        })?;
        Ok(())
    }

    /// The approval a person let `target` through with for this grant, while it lasts.
    pub fn flow_pass(&self, grant_id: &str, target: &str) -> Result<Option<(String, i64)>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT approval, until FROM flow_passes WHERE grant_id = ? AND target = ? AND until > ?", params![grant_id, target, code_sql::now_ms()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
        })?)
    }

    // ── audit ──

    /// Write an audit row now. One the database refuses goes to this node's writer, which keeps it
    /// until it's written; when its queue is full, this waits for room (never drops the row).
    ///
    /// In a read region the row goes to the region's spool instead, without waiting: one the spool
    /// refuses (past its rows held, or too large) is counted into its next batch and merged as a
    /// gap, and rows held in memory when the process dies are lost (docs/secrets.md, "In several
    /// regions"). A read region with no spool keeps none: its gate sends every request home.
    pub fn audit(&self, e: &AuditEvent) {
        if self.db.is_read_only() {
            return self.spool_audit(e);
        }
        if write_audit(&self.db, self.audit_key.as_ref(), std::slice::from_ref(e)).is_empty() {
            return;
        }
        if self.audit_writer.send(e.clone()).is_err() {
            tracing::error!(id = %e.id, "an audit row wasn't written: the store's writer is gone");
        }
    }

    /// Whether the audit log is chained (crate::audit_chain): `ROLL_SECRET_KEY` is set.
    pub fn chained(&self) -> bool {
        self.audit_key.is_some()
    }

    /// Hand an audit row to this node's writer, which writes what's queued in one transaction:
    /// a write each, serialized, held a gate to ~9k requests a second; batched, it's the gate's
    /// own cost. A full queue hands the row back for the caller to write ([`Store::audit`], which
    /// waits for room if the database refuses it too): nothing is dropped.
    pub fn queue_audit(&self, e: AuditEvent) -> Option<AuditEvent> {
        if self.db.is_read_only() {
            self.spool_audit(&e);
            return None;
        }
        self.audit_writer.queue(e)
    }

    /// Wait (at most `max`) for the queued audit rows to be written: at shutdown, so a rolling
    /// restart keeps them. Whether they all were.
    pub fn flush_audit(&self, max: std::time::Duration) -> bool {
        self.audit_writer.flush(max)
    }

    pub fn audit_log(&self, q: &AuditQuery) -> Result<Vec<AuditEvent>> {
        Ok(self.audit_log_chained(q)?.into_iter().map(|r| r.event).collect())
    }

    /// [`Store::audit_log`] with each row's place in the chain (crate::audit_chain).
    pub fn audit_log_chained(&self, q: &AuditQuery) -> Result<Vec<crate::audit_chain::ChainRow>> {
        use crate::audit_chain::{CHAIN_COLUMNS, chain_row};
        let limit = q.limit.unwrap_or(100).clamp(1, if q.after.is_some() { 10_000 } else { 1000 }) as i64;
        let mut sql = format!("SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS} FROM audit WHERE at < ?");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Int(q.before.unwrap_or(i64::MAX))];
        if let Some(since) = q.since {
            sql.push_str(" AND at >= ?");
            args.push(code_sql::Value::Int(since));
        }
        // The chain from a place on, from where the log starts (rows before it are retention's to
        // remove).
        if let Some(after) = q.after {
            sql.push_str(" AND seq > ? AND seq >= COALESCE((SELECT start_seq FROM audit_head WHERE id = 'access'), 1)");
            args.push(code_sql::Value::Int(after));
        }
        for (col, v) in [("grant_id", &q.grant), ("product", &q.product), ("decision", &q.decision), ("source", &q.source), ("action", &q.action), ("user_id", &q.user), ("connection", &q.connection)] {
            if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
                sql.push_str(&format!(" AND {col} = ?"));
                args.push(code_sql::Value::Text(v.to_string()));
            }
        }
        if let Some(ids) = &q.grants {
            // A person's own: their tokens' rows, and what they did themselves.
            let mut own: Vec<String> = Vec::new();
            if !ids.is_empty() {
                own.push(format!("grant_id IN ({})", vec!["?"; ids.len()].join(", ")));
                args.extend(ids.iter().map(|i| code_sql::Value::Text(i.clone())));
            }
            if let Some(me) = &q.mine {
                own.push("user_id = ?".into());
                args.push(code_sql::Value::Text(me.clone()));
            }
            if own.is_empty() {
                return Ok(Vec::new());
            }
            sql.push_str(&format!(" AND ({})", own.join(" OR ")));
        }
        // "Who touched this?": the resource, or what's under it (its indices, its objects).
        // As a range (`x/` up to `x0`, the character after `/`): exact in both databases (SQLite's
        // LIKE ignores ASCII case) and on `audit_resource`.
        if let Some(r) = q.resource.as_deref().filter(|r| !r.is_empty()) {
            sql.push_str(" AND (resource = ? OR (resource >= ? AND resource < ?))");
            args.push(code_sql::Value::Text(r.to_string()));
            args.push(code_sql::Value::Text(format!("{r}/")));
            args.push(code_sql::Value::Text(format!("{r}0")));
        }
        sql.push_str(if q.after.is_some() { " ORDER BY seq LIMIT ?" } else { " ORDER BY at DESC, id DESC LIMIT ?" });
        args.push(code_sql::Value::Int(limit));
        Ok(self.db.read(|c| c.query(&sql, args.as_slice(), chain_row))?)
    }

    /// How agents used roll's MCP server since `since` (audit rows that name a tool): per tool
    /// (calls, refused, failed, average, median, 95th percentile and longest duration, the last
    /// call), per connection (the
    /// operator's own as `grant: null`) and per day (UTC). `grants`: only these connections' (a
    /// person's own); `None`, everyone's.
    pub fn tool_activity(&self, since: i64, grants: Option<&[String]>) -> Result<Value> {
        if grants.is_some_and(<[String]>::is_empty) {
            return Ok(json!({ "since": since, "calls": 0, "tools": [], "connections": [], "days": [] }));
        }
        let mut filter = String::from("at >= ? AND tool IS NOT NULL");
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Int(since)];
        if let Some(ids) = grants {
            filter.push_str(&format!(" AND grant_id IN ({})", vec!["?"; ids.len()].join(", ")));
            args.extend(ids.iter().map(|i| code_sql::Value::Text(i.clone())));
        }
        let counts = "COUNT(*), SUM(CASE WHEN decision = 'deny' THEN 1 ELSE 0 END), SUM(CASE WHEN decision <> 'deny' AND status >= 400 THEN 1 ELSE 0 END)";
        self.db.read(|c| {
            let tools = c.query(
                &format!("SELECT tool, {counts}, CAST(AVG(duration_ms) AS INTEGER), MAX(duration_ms), MAX(at) FROM audit WHERE {filter} GROUP BY tool ORDER BY COUNT(*) DESC, tool LIMIT 200"),
                args.as_slice(),
                |r| Ok(json!({ "tool": r.get::<_, String>(0)?, "calls": r.get::<_, i64>(1)?, "denied": r.get::<_, i64>(2)?, "failed": r.get::<_, i64>(3)?, "avg_ms": r.get::<_, i64>(4)?, "max_ms": r.get::<_, i64>(5)?, "last_at": r.get::<_, i64>(6)? })),
            )?;
            // Median and 95th percentile per tool: each call's rank among its tool's (window
            // functions, in both databases), the first duration at or past the share.
            let ranks: std::collections::HashMap<String, (i64, i64)> = c
                .query(
                    &format!(
                        "SELECT tool, MIN(CASE WHEN rn * 100 >= n * 50 THEN duration_ms END), MIN(CASE WHEN rn * 100 >= n * 95 THEN duration_ms END) FROM \
                         (SELECT tool, duration_ms, ROW_NUMBER() OVER (PARTITION BY tool ORDER BY duration_ms) AS rn, COUNT(*) OVER (PARTITION BY tool) AS n FROM audit WHERE {filter}) ranked GROUP BY tool"
                    ),
                    args.as_slice(),
                    |r| Ok((r.get::<_, String>(0)?, (r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0)))),
                )?
                .into_iter()
                .collect();
            let tools: Vec<Value> = tools
                .into_iter()
                .map(|mut t| {
                    if let Some((p50, p95)) = t["tool"].as_str().and_then(|n| ranks.get(n)) {
                        t["p50_ms"] = json!(p50);
                        t["p95_ms"] = json!(p95);
                    }
                    t
                })
                .collect();
            let connections = c.query(
                &format!("SELECT grant_id, MAX(grant_name), {counts}, COUNT(DISTINCT tool), MAX(at) FROM audit WHERE {filter} GROUP BY grant_id ORDER BY COUNT(*) DESC LIMIT 100"),
                args.as_slice(),
                |r| Ok(json!({ "grant": r.get::<_, Option<String>>(0)?, "name": r.get::<_, Option<String>>(1)?, "calls": r.get::<_, i64>(2)?, "denied": r.get::<_, i64>(3)?, "failed": r.get::<_, i64>(4)?, "tools": r.get::<_, i64>(5)?, "last_at": r.get::<_, i64>(6)? })),
            )?;
            let days = c.query(
                &format!("SELECT at / 86400000, {counts} FROM audit WHERE {filter} GROUP BY at / 86400000 ORDER BY at / 86400000"),
                args.as_slice(),
                |r| Ok(json!({ "day": r.get::<_, i64>(0)? * 86_400_000, "calls": r.get::<_, i64>(1)?, "denied": r.get::<_, i64>(2)?, "failed": r.get::<_, i64>(3)? })),
            )?;
            // The days hold every call (the tool and connection lists are cut at 200 and 100).
            let calls: i64 = days.iter().filter_map(|d| d["calls"].as_i64()).sum();
            Ok::<_, code_sql::Error>(json!({ "since": since, "calls": calls, "tools": tools, "connections": connections, "days": days }))
        })
        .map_err(Into::into)
    }

    /// Tools whose server errors jumped: at least [`JUMP_MIN_ERRORS`] 5xx answers in the last
    /// [`JUMP_WINDOW_MS`], a quarter or more of their calls there, and three times (or more) their
    /// rate over the day before. Each with its counts and its usual rate.
    /// `skip`: tools not to look at (alerted on lately), before their day is read.
    pub fn failure_jumps(&self, now: i64, skip: &dyn Fn(&str) -> bool) -> Result<Vec<Value>> {
        let recent_from = now - JUMP_WINDOW_MS;
        let errors = "SUM(CASE WHEN status >= 500 THEN 1 ELSE 0 END)";
        let recent = self.db.read(|c| {
            c.query(
                &format!("SELECT tool, COUNT(*), {errors} FROM audit WHERE at >= ? AND tool IS NOT NULL GROUP BY tool HAVING {errors} >= ?"),
                params![recent_from, JUMP_MIN_ERRORS],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
            )
        })?;
        // `skip` reads the store too: asked between reads, never inside one (a pool with one reader
        // would wait on itself).
        let mut out = Vec::new();
        for (tool, calls, failed) in recent.into_iter().filter(|(t, ..)| !skip(t)) {
            let (before, before_failed): (i64, i64) = self.db.read(|c| {
                c.query_row(
                    &format!("SELECT COUNT(*), COALESCE({errors}, 0) FROM audit WHERE tool = ? AND at >= ? AND at < ?"),
                    params![tool, now - 86_400_000, recent_from],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })?;
            let rate = failed as f64 / calls as f64;
            let usual = if before > 0 { before_failed as f64 / before as f64 } else { 0.0 };
            if rate >= 0.25 && rate >= 3.0 * usual {
                out.push(json!({ "tool": tool, "calls": calls, "failed": failed, "rate": rate, "usual": usual }));
            }
        }
        Ok(out)
    }

    /// Keep an alert for the operator's feed (`GET /v1/access/alerts`, MCP Events' `access.alert`):
    /// its place is the next after the newest, taken in the same write. Its place.
    /// `user`: the person it's about (their token's), who sees it on their own feed too.
    pub fn record_alert(&self, kind: &str, data: &Value, user: Option<&str>) -> Result<i64> {
        let (now, data) = (code_sql::now_ms(), data.to_string());
        self.db.write(|c| {
            let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM access_alerts", (), |r| r.get(0))?;
            c.execute("INSERT INTO access_alerts (seq, at, kind, data, user_id) VALUES (?, ?, ?, ?, ?)", params![seq, now, kind, data, user])?;
            Ok::<_, Error>(seq)
        })
    }

    /// Alerts after `after`, oldest first (at most `limit`), each its data with `seq`, `at` and
    /// `kind`.
    /// `user`: only that person's (their own feed); `None`, every alert.
    pub fn alerts_after(&self, after: i64, limit: usize, user: Option<&str>) -> Result<Vec<Value>> {
        let rows = self.db.read(|c| {
            c.query("SELECT seq, at, kind, data FROM access_alerts WHERE seq > ?1 AND (CAST(?2 AS TEXT) IS NULL OR user_id = ?2) ORDER BY seq LIMIT ?3", params![after, user, limit.clamp(1, 500) as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
            })
        })?;
        Ok(rows
            .into_iter()
            .map(|(seq, at, kind, data)| {
                let mut v: Value = serde_json::from_str(&data).unwrap_or_else(|_| json!({}));
                v["seq"] = json!(seq);
                v["at"] = json!(at);
                v["kind"] = json!(kind);
                v
            })
            .collect())
    }

    /// The newest alert's place (0: none yet); `user`: that person's newest (so a person's cursor
    /// says nothing about how often others' alerts come).
    pub fn alerts_head(&self, user: Option<&str>) -> Result<i64> {
        Ok(self.db.read(|c| c.query_row("SELECT COALESCE(MAX(seq), 0) FROM access_alerts WHERE CAST(?1 AS TEXT) IS NULL OR user_id = ?1", params![user], |r| r.get(0)))?)
    }

    /// The newest `n` alerts (`user`: that person's), oldest first.
    pub fn alerts_last(&self, n: usize, user: Option<&str>) -> Result<Vec<Value>> {
        let from: i64 = self.db.read(|c| {
            c.query_row(
                "SELECT COALESCE(MIN(seq), 1) - 1 FROM (SELECT seq FROM access_alerts WHERE CAST(?1 AS TEXT) IS NULL OR user_id = ?1 ORDER BY seq DESC LIMIT ?2) newest",
                params![user, n.clamp(1, 100) as i64],
                |r| r.get(0),
            )
        })?;
        self.alerts_after(from, n.clamp(1, 100), user)
    }

    /// Count one use of `key` this hour (`hour`: the hour's number), on any node: false once
    /// `max` were counted this hour (one row per key, reset when the hour moves on).
    pub fn bump_hourly(&self, key: &str, hour: i64, max: i64) -> Result<bool> {
        self.db.write(|c| {
            let had: Option<String> = c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional()?;
            let n = had.and_then(|v| v.split_once(':').filter(|(h, _)| h.parse::<i64>().ok() == Some(hour)).and_then(|(_, n)| n.parse::<i64>().ok())).unwrap_or(0);
            if n >= max {
                return Ok::<_, Error>(false);
            }
            c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, format!("{hour}:{}", n + 1)])?;
            Ok(true)
        })
    }

    /// Whether the alert `key` went out within `ms` (a read: no write when it did).
    pub fn alerted_within(&self, key: &str, now: i64, ms: i64) -> Result<bool> {
        Ok(self.setting_raw(key)?.and_then(|v| v.parse::<i64>().ok()).is_some_and(|at| now - at < ms))
    }

    fn setting_raw(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional())?)
    }

    /// Claim an alert named `key` if it hasn't gone out in `every_ms`: true for one caller on any
    /// node (read and written in one transaction).
    pub fn claim_alert(&self, key: &str, now: i64, every_ms: i64) -> Result<bool> {
        self.db.write(|c| {
            let last: Option<String> = c.query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional()?;
            if last.and_then(|v| v.parse::<i64>().ok()).is_some_and(|at| now - at < every_ms) {
                return Ok::<_, Error>(false);
            }
            c.execute("INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", params![key, now.to_string()])?;
            Ok(true)
        })
    }

    /// Keep a checkup scan (docs/permissions.md, "Stored findings") in one write: the tokens it
    /// checked (`(grant, rules stamp, narrower)`) replace their own rows, every other row stays,
    /// and the rows of tokens no longer live (`gone`) go. When it ran is kept too.
    pub fn keep_checkup(&self, computed_at: i64, checked: &[(String, String, bool)], gone: &[String]) -> Result<()> {
        self.db.write(|c| {
            for (grant, stamp, narrower) in checked {
                c.execute(
                    "INSERT INTO checkup_findings (grant_id, stamp, narrower, computed_at) VALUES (?, ?, ?, ?) \
                     ON CONFLICT (grant_id) DO UPDATE SET stamp = excluded.stamp, narrower = excluded.narrower, computed_at = excluded.computed_at",
                    params![grant, stamp, i64::from(*narrower), computed_at],
                )?;
            }
            for grant in gone {
                c.execute("DELETE FROM checkup_findings WHERE grant_id = ?", [grant.as_str()])?;
            }
            c.execute("INSERT INTO settings (key, value) VALUES ('checkup_computed_at', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [computed_at.to_string()])?;
            Ok::<_, Error>(())
        })
    }

    /// The checkup's stored findings: when a scan last ran (`None`: none has yet), and each checked
    /// token's, by grant.
    pub fn checkup_findings(&self) -> Result<(Option<i64>, std::collections::HashMap<String, StoredCheck>)> {
        let (at, rows) = self.db.read(|c| {
            let at: Option<String> = c.query_row("SELECT value FROM settings WHERE key = 'checkup_computed_at'", (), |r| r.get(0)).optional()?;
            let rows: Vec<(String, String, i64, i64)> = c.query("SELECT grant_id, stamp, narrower, computed_at FROM checkup_findings", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok::<_, Error>((at, rows))
        })?;
        let found = rows.into_iter().map(|(grant, stamp, narrower, computed_at)| (grant, StoredCheck { stamp, narrower: narrower != 0, computed_at })).collect();
        Ok((at.and_then(|v| v.parse().ok()), found))
    }

    /// What a grant's requests that ran since `since` were about, by product, action and resource
    /// (most used first; at most 5,000 kinds): allowed ones, and ones that ran on an approval (a
    /// pending one is the gate's 403).
    /// Read a piece at a time, each a question of its own, with the connection free in between.
    pub fn used(&self, grant: &str, since: i64) -> Result<Vec<crate::tighten::Used>> {
        type Kind = (String, String, Option<String>);
        let Some(last) = self.db.read(|c| c.query_row("SELECT MAX(at) FROM audit WHERE grant_id = ?", [grant], |r| r.get::<_, Option<i64>>(0)))? else { return Ok(Vec::new()) };
        let mut kinds: std::collections::HashMap<Kind, (i64, i64)> = Default::default();
        let (mut from, mut piece) = (since, USED_PIECE);
        while from <= last {
            let (rows, end, took) = self.db.read(|c| {
                let began = std::time::Instant::now();
                // (All of one millisecond goes together.)
                let end = c.query_row("SELECT at FROM audit WHERE grant_id = ? AND at >= ? ORDER BY at LIMIT 1 OFFSET ?", params![grant, from, piece], |r| r.get::<_, i64>(0)).optional()?;
                let end = end.map_or(last + 1, |at| at.max(from + 1));
                let rows: Vec<(Kind, i64, i64)> = c.query(
                    "SELECT product, action, resource, COUNT(*), MAX(at) FROM audit WHERE grant_id = ? AND at >= ? AND at < ? AND (decision = 'allow' OR (decision IN ('ask', 'ask (flow guard)', 'ask (unusual)') AND approval IS NOT NULL AND status <> 403)) AND product IS NOT NULL AND action IS NOT NULL GROUP BY product, action, resource",
                    params![grant, from, end],
                    |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?, r.get(4)?)),
                )?;
                Ok::<_, Error>((rows, end, began.elapsed()))
            })?;
            for (kind, count, at) in rows {
                let its = kinds.entry(kind).or_insert((0, at));
                *its = (its.0 + count, its.1.max(at));
            }
            if kinds.len() > MOST_KINDS {
                let mut all: Vec<_> = std::mem::take(&mut kinds).into_iter().collect();
                all.sort_unstable_by_key(|(_, its)| std::cmp::Reverse(*its));
                all.truncate(MOST_KINDS / 2);
                kinds = all.into_iter().collect();
            }
            from = end;
            if from <= last {
                // About a tenth of a second each, whatever the database is like; and whoever waited gets the connection first.
                piece = if took < USED_TAKES / 2 { (piece * 2).min(USED_PIECE * 20) } else if took > USED_TAKES * 2 { (piece / 2).max(USED_PIECE / 5) } else { piece };
                std::thread::sleep((took / 4).clamp(std::time::Duration::from_millis(1), USED_TAKES));
            }
        }
        let mut rows: Vec<_> = kinds.into_iter().map(|((product, action, resource), (count, at))| (product, action, resource, count, at)).collect();
        rows.sort_unstable_by(|a, b| (b.3, b.4).cmp(&(a.3, a.4)).then_with(|| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2))));
        rows.truncate(5000);
        Ok(rows
            .into_iter()
            .filter_map(|(product, action, resource, count, last_at)| {
                let action = serde_json::from_value(Value::String(action)).ok()?;
                Some(crate::tighten::Used { product, action, resource, count, last_at })
            })
            .collect())
    }

    /// The requests a what-if replays ([`crate::simulate`]): every token's and person's own
    /// request since `since` that a rule decided (not roll's own rows about tokens, nor a product's
    /// events), newest first, at most `limit`. `grants`: only these grants' rows; `route`: only
    /// this route's, about `resource` or what's under it (after `sep`).
    pub fn replay_rows(&self, since: i64, grants: Option<&[String]>, route: Option<(&str, &str, char)>, limit: usize) -> Result<Vec<crate::simulate::Replayed>> {
        let mut sql = String::from(
            "SELECT id, at, grant_id, user_id, source, method, route, product, action, resource, decision, CASE WHEN route LIKE '%/v1/tasks/batch' THEN args END FROM audit WHERE at >= ? AND source IN ('api', 'mcp', 'session') AND method <> '' AND product IS NOT NULL AND action IS NOT NULL",
        );
        let mut args: Vec<code_sql::Value> = vec![code_sql::Value::Int(since)];
        if let Some(ids) = grants {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            sql.push_str(&format!(" AND grant_id IN ({})", vec!["?"; ids.len()].join(", ")));
            args.extend(ids.iter().map(|i| code_sql::Value::Text(i.clone())));
        }
        // `sep`: what follows the resource in what's under it (`/`, or a tool's `:` before its value),
        // as a range up to the character after it.
        if let Some((route, resource, sep)) = route {
            sql.push_str(" AND route = ? AND (resource = ? OR (resource >= ? AND resource < ?))");
            args.push(code_sql::Value::Text(route.to_string()));
            args.push(code_sql::Value::Text(resource.to_string()));
            args.push(code_sql::Value::Text(format!("{resource}{sep}")));
            args.push(code_sql::Value::Text(format!("{resource}{}", char::from_u32(sep as u32 + 1).unwrap_or(sep))));
        }
        sql.push_str(" ORDER BY at DESC, id DESC LIMIT ?");
        args.push(code_sql::Value::Int(limit as i64));
        Ok(self.db.read(|c| {
            c.query(&sql, args.as_slice(), |r| {
                let args: Value = r.get::<_, Option<String>>(11)?.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_default();
                Ok(crate::simulate::Replayed {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    grant: r.get(2)?,
                    user: r.get(3)?,
                    source: r.get(4)?,
                    method: r.get(5)?,
                    route: r.get(6)?,
                    product: r.get(7)?,
                    action: r.get(8)?,
                    resource: r.get(9)?,
                    decision: r.get(10)?,
                    names: args["names"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
                    more: args["more"].as_u64().is_some(),
                })
            })
        })?)
    }

    /// The MCP tools a grant ran since `since` (allowed, or run on an approval; not roll's own labels
    /// such as `events/poll:<feed>` or `roll_find:<tool>`), most used first, at
    /// most `limit`: search mode lists them beside its own (Atlassian's "primary" tools, from what
    /// this token does rather than a fixed list).
    pub fn tools_used(&self, grant: &str, since: i64, limit: usize) -> Result<Vec<String>> {
        Ok(self.db.read(|c| {
            c.query(
                "SELECT tool FROM audit WHERE grant_id = ? AND at >= ? AND tool IS NOT NULL AND tool NOT LIKE '%:%' AND tool NOT LIKE '%/%' AND (decision = 'allow' OR (decision IN ('ask', 'ask (flow guard)', 'ask (unusual)') AND approval IS NOT NULL AND status <> 403)) GROUP BY tool ORDER BY COUNT(*) DESC, tool LIMIT ?",
                params![grant, since, limit as i64],
                |r| r.get::<_, String>(0),
            )
        })?)
    }


    /// Drop audit rows older than `days`, approvals decided or expired a day ago, spent codes and
    /// expired secrets, OAuth connections and exchanged children that ended `days` ago (each `roll
    /// login` and MCP client connection is one; scoped tokens stay listed), and kept clients no
    /// grant names any more.
    pub fn prune(&self, days: i64) -> Result<()> {
        let now = code_sql::now_ms();
        self.prune_quotas(now)?;
        self.prune_usage(now)?;
        // The audit log in bounded batches, oldest first: one huge delete would hold the write
        // lock (every grant, approval and audit write) for as long as it runs. A chained row goes
        // only where retention cut the chain, at a signed digest (`sweep_audit_chain`); rows from
        // before the chain go by age.
        let before = now - days * 24 * 3600 * 1000;
        let which = if self.audit_key.is_some() { "seq IS NULL AND at < ?" } else { "at < ?" };
        loop {
            let n = self.db.write(|c| {
                Ok::<_, Error>(c.execute(
                    &format!("DELETE FROM audit WHERE id IN (SELECT id FROM audit WHERE {which} ORDER BY at LIMIT ?)"),
                    params![before, PRUNE_BATCH],
                )?)
            })?;
            if (n as i64) < PRUNE_BATCH {
                break;
            }
        }
        // Alerts as long as the audit log, the newest always kept: places are never reused.
        self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM access_alerts WHERE at < ? AND seq < (SELECT MAX(seq) FROM access_alerts)", [before])?))?;
        self.db.write(|c| {
            c.execute("DELETE FROM approvals WHERE expires_at < ?", [now - 24 * 3600 * 1000])?;
            // Keyed mails' claims (`Access::tell`: an hour at most) a day on.
            c.execute("DELETE FROM settings WHERE key LIKE 'mail:%' AND CASE WHEN key LIKE 'mail:%' THEN CAST(value AS BIGINT) END < ?", [now - 24 * 3600 * 1000])?;
            // A network unused for the log's days is forgotten (used again, it's news again).
            c.execute("DELETE FROM grant_networks WHERE last_at < ?", [before])?;
            c.execute("DELETE FROM oauth_codes WHERE expires_at < ?", [now])?;
            c.execute("DELETE FROM mcp_tasks WHERE expires_at < ?", [now])?;
            // An MCP upstream's recorded calls past their retention (crate::recordings).
            c.execute("DELETE FROM mcp_upstream_recordings WHERE expires_at <= ?", [now])?;
            c.execute("DELETE FROM flow_passes WHERE until < ?", [now])?;
            // A token's old secret a day after its grace: until then what was opened with it can
            // tell it from one that was rotated away at once ([`Store::opened_with`]).
            c.execute("DELETE FROM grant_secrets WHERE expires_at < ? AND (kind <> 'token' OR expires_at < ?)", [now, now - 24 * 3600 * 1000])?;
            // A chain's spent secrets are kept until they'd have ended: one used again until then
            // revokes the chain.
            let ended = "SELECT id FROM grants WHERE kind = 'workload' AND (CASE WHEN chain IS NULL THEN COALESCE(revoked_at, expires_at) ELSE expires_at END) < ?";
            let day = now - 24 * 3600 * 1000;
            for table in ["grant_secrets", "grant_networks", "approvals", "grant_names"] {
                c.execute(&format!("DELETE FROM {table} WHERE grant_id IN ({ended})"), [day])?;
            }
            c.execute(&format!("DELETE FROM grants WHERE id IN ({ended})"), [day])?;
            // A connection that ended as long ago as the log keeps: nothing still points at it.
            let gone = "SELECT id FROM grants WHERE (kind = 'oauth' OR parent IS NOT NULL) AND COALESCE(revoked_at, expires_at) < ?";
            for table in ["grant_secrets", "grant_networks", "approvals", "grant_names"] {
                c.execute(&format!("DELETE FROM {table} WHERE grant_id IN ({gone})"), [before])?;
            }
            c.execute(&format!("DELETE FROM grants WHERE id IN ({gone})"), [before])?;
            c.execute(
                "DELETE FROM oauth_clients WHERE COALESCE(last_used_at, created_at) < ? AND id NOT IN (SELECT client_id FROM grants WHERE client_id IS NOT NULL)",
                [before],
            )?;
            c.execute("DELETE FROM oauth_client_logos WHERE client_id NOT IN (SELECT id FROM oauth_clients)", ())?;
            Ok::<_, Error>(())
        })
    }

    // ── OAuth ──

    /// A registered client (RFC 7591), stored nowhere: its id is the client, signed
    /// (`rlc_<payload>.<mac>`), so open registration can't fill anything. It's kept (in
    /// `oauth_clients`) once a person consents to it; until then the id works for a day.
    pub fn register_client(&self, name: &str, uri: Option<&str>, redirect_uris: &[String]) -> Result<Client> {
        self.register_software(name, uri, redirect_uris, None)
    }

    /// [`Store::register_client`] with the software it says it is (RFC 7591's `software_id` and
    /// `software_version`), carried in its id like the rest.
    pub fn register_software(&self, name: &str, uri: Option<&str>, redirect_uris: &[String], software: Option<(Option<&str>, Option<&str>)>) -> Result<Client> {
        use base64::Engine;
        let now = code_sql::now_ms();
        let (sid, sver) = software.unwrap_or_default();
        let mut payload = serde_json::json!({ "n": name, "u": uri, "r": redirect_uris, "t": now });
        if let Some(v) = sid {
            payload["si"] = serde_json::json!(v);
        }
        if let Some(v) = sver {
            payload["sv"] = serde_json::json!(v);
        }
        let payload = serde_json::to_vec(&payload).map_err(|e| Error::Internal(e.to_string()))?;
        if payload.len() > MAX_CLIENT_PAYLOAD {
            return Err(Error::BadRequest(format!("the client's name, URI and redirect URIs are at most {MAX_CLIENT_PAYLOAD} bytes together")));
        }
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let body = b64.encode(&payload);
        let id = format!("{CLIENT_PREFIX}{body}.{}", b64.encode(self.client_mac(body.as_bytes())?));
        let mut c = Client { id, name: name.to_string(), uri: uri.map(str::to_string), redirect_uris: redirect_uris.to_vec(), created_at: now, last_used_at: None, facts: None };
        c.facts = Some(crate::client_change::of_registration(&c, sid, sver));
        Ok(c)
    }

    /// A registered client's registration access token (RFC 7592): derived from its id under the
    /// client key, so registration still stores nothing. All it lets anyone do is change what the
    /// client says it is, which holds its connections for their people (`crate::client_change`).
    pub fn registration_token(&self, client_id: &str) -> Result<String> {
        use base64::Engine;
        let mac = self.client_mac(format!("registration\n{client_id}").as_bytes())?;
        Ok(format!("rlcr_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac)))
    }

    /// Whether `token` is `client_id`'s registration access token, compared in constant time.
    pub fn registration_token_ok(&self, client_id: &str, token: &str) -> Result<bool> {
        use base64::Engine;
        let Some(mac) = token.strip_prefix("rlcr_").and_then(|m| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(m).ok()) else { return Ok(false) };
        self.client_mac_ok(format!("registration\n{client_id}").as_bytes(), &mac)
    }

    /// The MAC of a registered client's payload, under this deployment's client key (made once,
    /// the same on every node).
    fn client_mac(&self, body: &[u8]) -> Result<Vec<u8>> {
        use roll_crypto::hmac::Mac;
        let mut mac = self.client_hmac()?;
        mac.update(body);
        Ok(mac.finalize().into_bytes().to_vec())
    }

    /// Whether `mac` is `body`'s, compared in constant time.
    fn client_mac_ok(&self, body: &[u8], mac: &[u8]) -> Result<bool> {
        use roll_crypto::hmac::Mac;
        let mut m = self.client_hmac()?;
        m.update(body);
        Ok(m.verify_slice(mac).is_ok())
    }

    fn client_hmac(&self) -> Result<roll_crypto::hmac::Hmac<roll_crypto::sha2::Sha256>> {
        use roll_crypto::hmac::Mac;
        let key = match self.setting("oauth_client_key")?.and_then(|v| v.as_str().map(str::to_string)) {
            Some(k) => k,
            None => {
                let fresh = crate::new_secret("ck_");
                self.db.write(|c| {
                    c.execute("INSERT INTO settings (key, value) VALUES ('oauth_client_key', ?) ON CONFLICT (key) DO NOTHING", [serde_json::Value::String(fresh.clone()).to_string()])?;
                    Ok::<_, Error>(())
                })?;
                // Whichever node wrote first: every node signs with the same key.
                self.setting("oauth_client_key")?.and_then(|v| v.as_str().map(str::to_string)).ok_or_else(|| Error::Internal("no client key".into()))?
            }
        };
        roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(key.as_bytes()).map_err(|e| Error::Internal(e.to_string()))
    }

    /// A registered client from its signed id, while it may still be consented to (a day).
    fn signed_client(&self, id: &str) -> Result<Option<Client>> {
        use base64::Engine;
        let Some(rest) = id.strip_prefix(CLIENT_PREFIX) else { return Ok(None) };
        let Some((body, mac)) = rest.split_once('.') else { return Ok(None) };
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let (Ok(mac), Ok(payload)) = (b64.decode(mac), b64.decode(body)) else { return Ok(None) };
        if !self.client_mac_ok(body.as_bytes(), &mac)? {
            return Ok(None);
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&payload) else { return Ok(None) };
        let t = v["t"].as_i64().unwrap_or(0);
        if code_sql::now_ms() - t > UNCONSENTED_CLIENT_MS {
            return Ok(None);
        }
        let redirect_uris = v["r"].as_array().map(|a| a.iter().filter_map(|u| u.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let mut c = Client { id: id.to_string(), name: v["n"].as_str().unwrap_or("MCP client").to_string(), uri: v["u"].as_str().map(str::to_string), redirect_uris, created_at: t, last_used_at: None, facts: None };
        c.facts = Some(crate::client_change::of_registration(&c, v["si"].as_str(), v["sv"].as_str()));
        Ok(Some(c))
    }

    pub fn client(&self, id: &str) -> Result<Option<Client>> {
        if id == CLI_CLIENT_ID {
            return Ok(Some(cli_client()));
        }
        let kept = self.kept_client(id)?;
        if kept.is_some() {
            return Ok(kept);
        }
        self.signed_client(id)
    }

    /// The clients kept (consented to at least once), by id.
    pub fn list_clients(&self) -> Result<Vec<String>> {
        Ok(self.db.read(|c| c.query("SELECT id FROM oauth_clients ORDER BY id", (), |r| r.get(0)))?)
    }

    /// A client's picture as its own address serves it, for the consent screen.
    pub fn client_logo(&self, id: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT logo FROM oauth_client_logos WHERE client_id = ?", [id], |r| r.get(0)).optional())?)
    }

    fn kept_client(&self, id: &str) -> Result<Option<Client>> {
        Ok(self.db.read(|c| {
            // A machine client is never an ordinary client: no consent or device flow may name it
            // (that would hang a second grant, someone else's, on its id).
            c.query_row("SELECT id, name, uri, redirect_uris, created_at, last_used_at, facts FROM oauth_clients WHERE id = ? AND confidential = 0", [id], |r| {
                Ok(Client {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    uri: r.get(2)?,
                    redirect_uris: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                    created_at: r.get(4)?,
                    last_used_at: r.get(5)?,
                    facts: r.get(6)?,
                })
            })
            .optional()
        })?)
    }

    /// A client known by its metadata document (its id is the document's URL): stored or
    /// refreshed as fetched. Answers the live connections of it that are held now: its document
    /// says something other than what their people consented to (`crate::client_change`). `logo` is
    /// its picture (a `data:` URL), or `None` to leave the one it had.
    pub fn put_metadata_client(&self, c: &Client, logo: Option<&str>) -> Result<Vec<String>> {
        let now = code_sql::now_ms();
        let uris = serde_json::to_string(&c.redirect_uris).unwrap_or_default();
        self.db.write(|db| {
            baseline(db, &c.id, now)?;
            db.execute(
                "INSERT INTO oauth_clients (id, name, uri, redirect_uris, created_at, facts) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name, uri = excluded.uri, redirect_uris = excluded.redirect_uris, created_at = excluded.created_at, facts = excluded.facts",
                params![c.id, c.name, c.uri, uris, now, c.facts],
            )?;
            if let Some(logo) = logo {
                db.execute("INSERT INTO oauth_client_logos (client_id, logo) VALUES (?, ?) ON CONFLICT (client_id) DO UPDATE SET logo = excluded.logo", params![c.id, logo])?;
            }
            held_by(db, &c.id, c.facts.as_deref(), now)
        })
    }

    /// A registered client's update (RFC 7592), once a person has consented to it (it's kept):
    /// what it says it is now. `None`: it isn't kept (nobody consented to it: it registers again).
    /// Answers its live connections held now, as [`Store::put_metadata_client`] does.
    pub fn update_registered_client(&self, c: &Client) -> Result<Option<Vec<String>>> {
        let now = code_sql::now_ms();
        let uris = serde_json::to_string(&c.redirect_uris).unwrap_or_default();
        self.db.write(|db| {
            baseline(db, &c.id, now)?;
            let n = db.execute("UPDATE oauth_clients SET name = ?, uri = ?, redirect_uris = ?, facts = ? WHERE id = ? AND confidential = 0", params![c.name, c.uri, uris, c.facts, c.id])?;
            if n == 0 {
                return Ok(None);
            }
            held_by(db, &c.id, c.facts.as_deref(), now).map(Some)
        })
    }

    /// The consent screen's grant, waiting for its code to be exchanged: stored without secrets.
    /// A code for `new`, and the grant it will be (pending, if a person's past the policy).
    pub fn issue_code(&self, client: &Client, new: &NewGrant, by: Issuer<'_>, redirect_uri: &str, challenge: &str, resource: Option<&str>) -> Result<(String, String)> {
        let grant_id = new_id("tok");
        let code = new_secret("rlz_");
        let now = code_sql::now_ms();
        check_oauth_grant(new)?;
        self.db.write(|c| {
            insert_oauth_grant(c, &grant_id, client, new, by, SignedIn::ByPerson, now)?;
            c.execute(
                "INSERT INTO oauth_codes (hash, client_id, grant_id, redirect_uri, challenge, resource, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![hash(&code), client.id, grant_id, redirect_uri, challenge, resource, now + CODE_TTL_MS],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok((code, grant_id))
    }

    /// A step-up (MCP's `insufficient_scope` challenge) for an OAuth connection's refused call: the
    /// one rule the gate refused, kept for 10 minutes for the consent screen to propose. A client
    /// never chooses it; its challenge carries only the id. At most 10 live per connection.
    pub fn create_step_up(&self, grant_id: &str, rule: &roll_auth::scope::Rule) -> Result<String> {
        let id = new_id("stp");
        let now = code_sql::now_ms();
        let json = serde_json::to_string(rule).unwrap_or_default();
        self.db.write(|c| {
            c.execute("DELETE FROM oauth_step_ups WHERE expires_at <= ?", [now])?;
            c.execute(
                "DELETE FROM oauth_step_ups WHERE grant_id = ? AND id NOT IN (SELECT id FROM oauth_step_ups WHERE grant_id = ? ORDER BY expires_at DESC LIMIT 9)",
                params![grant_id, grant_id],
            )?;
            c.execute("INSERT INTO oauth_step_ups (id, grant_id, rule, expires_at) VALUES (?, ?, ?, ?)", params![id, grant_id, json, now + STEP_UP_TTL_MS])?;
            Ok::<_, Error>(())
        })?;
        Ok(id)
    }

    /// A live step-up: its connection's id and the rule it proposes.
    pub fn step_up(&self, id: &str) -> Result<Option<(String, roll_auth::scope::Rule)>> {
        let now = code_sql::now_ms();
        let row: Option<(String, String)> = self
            .db
            .read(|c| c.query_row("SELECT grant_id, rule FROM oauth_step_ups WHERE id = ? AND expires_at > ?", params![id, now], |r| Ok((r.get(0)?, r.get(1)?))).optional())?;
        Ok(row.and_then(|(g, r)| serde_json::from_str(&r).ok().map(|rule| (g, rule))))
    }

    /// Use a step-up, once: its rule joins its connection's rules (unless one the same is there),
    /// all in one transaction that rechecks the connection (live, not waiting on an admin) and
    /// decides on the merged rules whether it waits for an admin now (`needs_approval`), so a change
    /// made meanwhile is never lost or approved unseen. Nothing else about it changes. Answers the
    /// connection and whether the rule was new.
    /// `ends`: the connection's end with the rule added (a product's cap may bring it forward;
    /// never later than it is). `rate`: its requests a minute (the policy's cap may bring it down;
    /// never higher than it is).
    pub fn apply_step_up(&self, id: &str, grant_id: &str, ends: Option<i64>, rate: Option<u32>, needs_approval: &dyn Fn(&Scope, bool) -> bool) -> Result<(Grant, bool)> {
        let now = code_sql::now_ms();
        let added = self.db.write(|c| {
            let rule: Option<String> = c.query_row("SELECT rule FROM oauth_step_ups WHERE id = ? AND grant_id = ? AND expires_at > ?", params![id, grant_id, now], |r| r.get(0)).optional()?;
            c.execute("DELETE FROM oauth_step_ups WHERE id = ?", [id])?;
            let rule: roll_auth::scope::Rule = rule.and_then(|r| serde_json::from_str(&r).ok()).ok_or_else(|| Error::BadRequest("that step-up is used or expired: retry the call".into()))?;
            let (rules, revoked, expires, pending, ask, was_rate): (String, Option<i64>, Option<i64>, bool, bool, Option<i64>) = c.query_row(
                "SELECT rules, revoked_at, expires_at, pending, ask_otherwise, rate_per_minute FROM grants WHERE id = ?",
                [grant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )?;
            if revoked.is_some() || expires.is_some_and(|e| e <= now) {
                return Err(Error::BadRequest("no such step-up of yours: retry the call that was refused".into()));
            }
            if pending {
                return Err(Error::Conflict("that connection waits for an admin's approval: its rules can't change until they decide".into()));
            }
            let mut scope: Scope = serde_json::from_str(&rules).unwrap_or_default();
            if scope.0.contains(&rule) {
                return Ok(false);
            }
            scope.0.push(rule);
            check_rules(&scope)?;
            let waits = needs_approval(&scope, ask);
            c.execute("UPDATE grants SET pending = ? WHERE id = ?", params![waits, grant_id])?;
            if let Some(t) = ends.filter(|t| expires.is_none_or(|e| e > *t)) {
                c.execute("UPDATE grants SET expires_at = ? WHERE id = ?", params![t, grant_id])?;
            }
            // The policy's rate cap, as `ends` is a product's lifetime cap: only ever lower.
            if let Some(r) = rate.map(i64::from).filter(|r| was_rate.is_none_or(|w| w > *r)) {
                c.execute("UPDATE grants SET rate_per_minute = ? WHERE id = ?", params![r, grant_id])?;
            }
            set_rules(c, grant_id, &serde_json::to_string(&scope).unwrap_or_default())?;
            Ok::<_, Error>(true)
        })?;
        Ok((self.get(grant_id)?, added))
    }

    /// A code for an existing connection (step-up: the person widened it on the consent screen),
    /// so the client's next tokens are that connection's and nothing new is made.
    pub fn issue_code_for(&self, client_id: &str, grant_id: &str, redirect_uri: &str, challenge: &str, resource: Option<&str>) -> Result<String> {
        let code = new_secret("rlz_");
        let now = code_sql::now_ms();
        self.db.write(|c| {
            c.execute(
                "INSERT INTO oauth_codes (hash, client_id, grant_id, redirect_uri, challenge, resource, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![hash(&code), client_id, grant_id, redirect_uri, challenge, resource, now + CODE_TTL_MS],
            )?;
            Ok::<_, Error>(())
        })?;
        Ok(code)
    }

    /// Exchange a code (once) for an access and a refresh token. `verify(challenge)` checks PKCE.
    pub fn exchange_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        resource: Option<&str>,
        verify: impl Fn(&str) -> bool,
    ) -> Result<(Grant, String, String)> {
        let now = code_sql::now_ms();
        let h = hash(code);
        let (access, refresh) = (new_secret(ACCESS_PREFIX), new_secret(REFRESH_PREFIX));
        let grant_id = self.db.write(|c| {
            let row = c
                .query_row("SELECT client_id, grant_id, redirect_uri, challenge, resource, expires_at FROM oauth_codes WHERE hash = ?", [&h], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, i64>(5)?))
                })
                .optional()?;
            // A code works once: it's gone whatever happens next.
            c.execute("DELETE FROM oauth_codes WHERE hash = ?", [&h])?;
            let Some((cid, grant_id, uri, challenge, res, exp)) = row else { return Err(Error::OAuth("invalid_grant", "unknown or used code".into())) };
            if exp <= now {
                return Err(Error::OAuth("invalid_grant", "the code expired".into()));
            }
            if cid != client_id || uri != redirect_uri {
                return Err(Error::OAuth("invalid_grant", "the code was issued to another client or redirect_uri".into()));
            }
            if !verify(&challenge) {
                return Err(Error::OAuth("invalid_grant", "code_verifier doesn't match the code_challenge".into()));
            }
            if let (Some(asked), Some(issued)) = (resource, res.as_deref())
                && asked.trim_end_matches('/') != issued.trim_end_matches('/')
            {
                return Err(Error::OAuth("invalid_target", "the code was issued for another resource".into()));
            }
            // Asked for roll's MCP server (at authorization or now, RFC 8707): its tokens are for
            // that server only. Neither (`roll login`): roll's API.
            let audience = (res.is_some() || resource.is_some()).then_some(AUDIENCE_MCP);
            insert_oauth_secrets(c, &grant_id, client_id, &access, &refresh, audience, now)?;
            Ok(grant_id)
        })?;
        Ok((self.get(&grant_id)?, access, refresh))
    }

    /// A refresh token for a new access token and a new refresh token (the old one stops working).
    ///
    /// The old one is kept as spent until it would have expired: presented again, someone else has
    /// a copy (OAuth 2.1, §4.3.1), so the whole connection is revoked. Within [`REFRESH_GRACE_MS`]
    /// of its use it's only refused: a client retrying after a lost answer keeps its connection.
    ///
    /// `proof` is the DPoP key the request proved it holds (RFC 9449 5): a refresh token bound to
    /// a key is spent only with a proof by that key (checked before anything changes, so a copy
    /// without the key can't burn the connection), and the new pair is bound to it. An unbound
    /// one refreshed with a proof binds the new pair: once bound, always bound.
    pub fn refresh(&self, refresh_token: &str, client_id: &str, grace_ms: i64, proof: Option<&str>) -> Result<(Grant, String, String)> {
        enum Outcome {
            Fresh(String),
            Unproven(&'static str),
            Retry(String),
            Reused(String),
            Held(String),
            Bad(&'static str),
        }
        let now = code_sql::now_ms();
        let h = hash(refresh_token);
        let (access, refresh) = (new_secret(ACCESS_PREFIX), new_secret(REFRESH_PREFIX));
        let outcome = self.db.write(|c| {
            let row = c
                .query_row(
                    "SELECT s.grant_id, s.expires_at, g.client_id, g.revoked_at, g.expires_at, s.kind, s.created_at, s.audience, s.jkt FROM grant_secrets s JOIN grants g ON g.id = s.grant_id WHERE s.hash = ? AND s.kind IN ('refresh', 'spent_refresh')",
                    [&h],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<i64>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, Option<i64>>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, i64>(6)?,
                            r.get::<_, Option<String>>(7)?,
                            r.get::<_, Option<String>>(8)?,
                        ))
                    },
                )
                .optional()?;
            let Some((grant_id, exp, cid, revoked, grant_exp, kind, at, audience, jkt)) = row else { return Ok(Outcome::Bad("unknown refresh token")) };
            if cid.as_deref() != Some(client_id) {
                return Ok(Outcome::Bad("the refresh token belongs to another client"));
            }
            match (&jkt, proof) {
                (Some(_), None) => return Ok(Outcome::Unproven("this refresh token is bound to a DPoP key: send a DPoP proof made with it")),
                (Some(bound), Some(p)) if bound != p => return Ok(Outcome::Unproven("the DPoP proof's key isn't the one this refresh token is bound to")),
                _ => {}
            }
            let jkt = jkt.as_deref().or(proof);
            if kind == "spent_refresh" {
                if now - at < grace_ms {
                    return Ok(Outcome::Retry(grant_id));
                }
                c.execute(
                    "UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL",
                    params![now, "its refresh token was used again after it was spent: someone else may have a copy", grant_id],
                )?;
                c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [&grant_id])?;
                revoke_children(c, &grant_id, now, "the connection it was made from was revoked")?;
                return Ok(Outcome::Reused(grant_id));
            }
            if exp.is_some_and(|e| e <= now) || revoked.is_some() || grant_exp.is_some_and(|e| e <= now) {
                return Ok(Outcome::Bad("the connection expired or was revoked: connect again"));
            }
            // Held for its person (its client changed since they consented): the refresh token
            // isn't spent, so it works again once they approve.
            let facts: Option<(Option<String>, Option<String>)> =
                c.query_row("SELECT g.client_facts, k.facts FROM grants g LEFT JOIN oauth_clients k ON k.id = g.client_id WHERE g.id = ?", [&grant_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if facts.is_some_and(|(was, now)| crate::client_change::change(was.as_deref(), now.as_deref()).is_some()) {
                return Ok(Outcome::Held(grant_id));
            }
            c.execute("UPDATE grant_secrets SET kind = 'spent_refresh', created_at = ? WHERE hash = ?", params![now, h])?;
            // The new pair is for whom the old one was.
            c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience, jkt) VALUES (?, ?, 'access', ?, ?, ?, ?)", params![hash(&access), grant_id, now + ACCESS_TTL_MS, now, audience, jkt])?;
            c.execute("INSERT INTO grant_secrets (hash, grant_id, kind, expires_at, created_at, audience, jkt) VALUES (?, ?, 'refresh', ?, ?, ?, ?)", params![hash(&refresh), grant_id, now + REFRESH_TTL_MS, now, audience, jkt])?;
            c.execute("UPDATE oauth_clients SET last_used_at = ? WHERE id = ?", params![now, client_id])?;
            Ok::<_, Error>(Outcome::Fresh(grant_id))
        })?;
        match outcome {
            Outcome::Fresh(grant_id) => Ok((self.get(&grant_id)?, access, refresh)),
            // Refused, not revoked (a client's own retry), but on the record: a copy used inside the
            // grace looks the same, and the token's page should show it.
            Outcome::Retry(grant_id) => {
                let g = self.get(&grant_id).ok();
                self.audit(&AuditEvent {
                    id: crate::new_id("aud"),
                    at: now,
                    grant_id: Some(grant_id),
                    grant_name: g.map(|g| g.name),
                    source: "oauth".into(),
                    tool: None,
                    method: "POST".into(),
                    route: "/v1/access/oauth/token".into(),
                    product: Some("access".into()),
                    action: Some("admin".into()),
                    resource: Some("a refresh token used again within its grace".into()),
                    decision: "deny".into(),
                    approval: None,
                    status: 400,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                Err(Error::OAuth("invalid_grant", "this refresh token was just used: use the tokens that answer gave".into()))
            }
            Outcome::Bad(why) => Err(Error::OAuth("invalid_grant", why.into())),
            Outcome::Held(grant_id) => Err(Error::ClientChanged(grant_id)),
            Outcome::Unproven(why) => Err(Error::OAuth("invalid_dpop_proof", why.into())),
            Outcome::Reused(grant_id) => {
                tracing::warn!(grant = %grant_id, "a spent refresh token was used again: the connection was revoked");
                let g = self.get(&grant_id).ok();
                self.audit(&AuditEvent {
                    id: crate::new_id("aud"),
                    at: now,
                    grant_id: Some(grant_id),
                    grant_name: g.map(|g| g.name),
                    source: "oauth".into(),
                    tool: None,
                    method: "POST".into(),
                    route: "/v1/access/oauth/token".into(),
                    product: Some("access".into()),
                    action: Some("admin".into()),
                    resource: None,
                    decision: "revoke".into(),
                    approval: None,
                    status: 400,
                    args: None,
                    ip: None,
                    duration_ms: 0,
                    client: None,
                    user: None,
                    connection: None,
                    rule: None,
                    outcome: None,
                });
                Err(Error::OAuth("invalid_grant", "this refresh token was already used, so the connection was revoked: connect again".into()))
            }
        }
    }

    /// RFC 7009: revoke an access token, or a refresh token and with it its connection (the answer
    /// is the same whatever the token was). Answers the connection a refresh token revoked.
    pub fn revoke_secret(&self, token: &str) -> Result<Option<String>> {
        let h = hash(token);
        let now = code_sql::now_ms();
        self.db.write(|c| {
            // A refresh token is the connection: revoking it ends the grant and every access token
            // it gave (RFC 7009 2.1), so a client's sign-out leaves nothing listed as live.
            let grant: Option<String> = c.query_row("SELECT grant_id FROM grant_secrets WHERE hash = ? AND kind = 'refresh'", [&h], |r| r.get(0)).optional()?;
            // An exchanged child's own token is the child, as a refresh token is its connection:
            // whoever handed it to a sub-agent ends it when the sub-agent is done.
            let grant = match grant {
                Some(g) => Some(g),
                None => c.query_row("SELECT s.grant_id FROM grant_secrets s JOIN grants g ON g.id = s.grant_id WHERE s.hash = ? AND s.kind = 'token' AND g.parent IS NOT NULL", [&h], |r| r.get(0)).optional()?,
            };
            match &grant {
                Some(g) => {
                    c.execute("UPDATE grants SET revoked_at = ?, revoked_why = ? WHERE id = ? AND revoked_at IS NULL", params![now, "its client revoked it", g])?;
                    c.execute("DELETE FROM grant_secrets WHERE grant_id = ?", [g])?;
                    revoke_children(c, g, now, "the token it was made from was revoked")?;
                }
                None => {
                    c.execute("DELETE FROM grant_secrets WHERE hash = ? AND kind = 'access'", [&h])?;
                }
            }
            Ok::<_, Error>(grant)
        })
    }
}

/// The most tokens one bulk revoke takes (`Store::revoke_many`).
pub const MAX_REVOKE: usize = 500;

/// A new approval, inside a write: at most 50 waiting per grant.
fn insert_approval(c: &code_sql::Conn<'_>, id: &str, a: &Ask<'_>, now: i64) -> Result<()> {
    let args = serde_json::to_string(&a.args).ok();
    let pending: i64 = c.query_row("SELECT COUNT(*) FROM approvals WHERE grant_id = ? AND state = 'pending'", [&a.grant.id], |r| r.get(0))?;
    if pending >= 50 {
        return Err(Error::TooMany("this token has 50 approvals waiting: decide some first".into()));
    }
    c.execute(
        &format!("INSERT INTO approvals ({APPROVAL_COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', NULL, ?, NULL, NULL, ?, ?, ?, ?, ?, NULL, ?, ?, ?, NULL, ?, ?, ?, ?)"),
        params![
            id,
            a.grant.id,
            a.grant.name,
            a.product,
            a.action,
            a.resource,
            a.method,
            a.route,
            a.path,
            a.summary,
            args,
            a.tool,
            now,
            now + a.wait_ms,
            a.request_hash,
            a.environment,
            a.scope_path,
            a.scope_index,
            // Always a list, which a server from before it reads as nothing: it then remembers only
            // what the approval is about, never a rule it doesn't know to leave out.
            (!a.also.is_empty()).then(|| serde_json::to_string(a.also).ok()).flatten(),
            a.scope_key,
            a.flow,
            a.unusual,
            serde_json::to_string(&a.asked_because).ok(),
            a.query,
            (!a.carries.is_empty()).then(|| serde_json::to_string(a.carries).ok()).flatten()
        ],
    )?;
    if let Some(pass) = a.flow_pass {
        c.execute("UPDATE approvals SET flow_pass = ? WHERE id = ?", params![pass, id])?;
    }
    Ok(())
}

/// Connections of client `id` made before roll kept what clients say they are remember what roll
/// had of it (its name, URI and redirects, or what it says now when roll had that), inside the
/// write that changes it: so a change from here on still asks. Only live ones (a machine client's
/// row is confidential, so its own grant never takes one).
fn baseline(c: &code_sql::Conn<'_>, id: &str, now: i64) -> Result<()> {
    let old: Option<(String, Option<String>, String, Option<String>)> =
        c.query_row("SELECT name, uri, redirect_uris, facts FROM oauth_clients WHERE id = ? AND confidential = 0", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional()?;
    let Some((name, uri, uris, facts)) = old else { return Ok(()) };
    let facts = facts.unwrap_or_else(|| {
        let kept = Client { id: id.to_string(), name, uri, redirect_uris: serde_json::from_str(&uris).unwrap_or_default(), created_at: 0, last_used_at: None, facts: None };
        crate::client_change::kept_before(&kept)
    });
    c.execute(
        "UPDATE grants SET client_facts = ? WHERE client_id = ? AND client_facts IS NULL AND kind = 'oauth' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?)",
        params![facts, id, now],
    )?;
    Ok(())
}

/// The live connections of client `id` held now that it says `facts`, inside the write that stored
/// them. One whose remembered client was only what roll kept before (`kept_before`) and still
/// matches takes the rest now, so its next change asks too.
fn held_by(c: &code_sql::Conn<'_>, id: &str, facts: Option<&str>, now: i64) -> Result<Vec<String>> {
    let rows: Vec<(String, String)> = c.query(
        "SELECT id, client_facts FROM grants WHERE client_id = ? AND client_facts IS NOT NULL AND kind = 'oauth' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?)",
        params![id, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut held = Vec::new();
    for (grant, was) in rows {
        match crate::client_change::change(Some(&was), facts) {
            Some(_) => held.push(grant),
            None if facts.is_some_and(|f| f != was) && crate::client_change::is_partial(&was) => {
                c.execute("UPDATE grants SET client_facts = ? WHERE id = ?", params![facts, grant])?;
            }
            None => {}
        }
    }
    Ok(held)
}
