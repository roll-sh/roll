//! Workload identities (docs/secrets.md, "Workload identities"): a CI job or a cluster logs in
//! with its own short-lived OpenID Connect token and gets a short-lived roll token, so no
//! long-lived token sits in a CI system's settings.
//!
//! An identity names an issuer, an audience, a subject pattern and other claims a token must
//! carry, and the scope of the token it gets (environments, folders, actions; at most what its
//! creator has) for 5 to 60 minutes. `POST /v1/secrets/login` checks a token against one
//! identity, then roll-access mints a `workload` grant with that scope ([`crate::Workloads`]).
//! `identity_logins` remembers which grant each login got: its requests are the identity's in the
//! audit log, and deleting the identity revokes them.
//!
//! An `aws` identity takes a signed `sts:GetCallerIdentity` instead of a token: a role or user of
//! one AWS account ([`crate::aws_identity`]).
//!
//! A `machine` identity is for a machine with no platform identity (bare metal, on premises): an
//! admin makes a bootstrap token for it (`…/identities/{id}/bootstrap`), the machine exchanges it
//! once for a machine credential (`POST /v1/secrets/login/bootstrap`), logs in with that, and
//! replaces it at half its life (`POST /v1/secrets/login/refresh`). The secrets are roll-access's
//! chains ([`crate::Workloads::bootstrap`]); `machine_chains` only says which identity a chain is
//! for, and until when its newest credential lives (`live_until`). A spent one used again revokes
//! its chain, so a chain's row is kept, and counted, until its last credential would have ended
//! (revoked or not); the sweeper forgets it a day after, and an admin may sooner.

use crate::access::{Action, Caller, Scope};
use crate::issuer::Subject;
use crate::oidc::Jwt;
use crate::reveal_requests::Trust;
use crate::{Error, Result, Secrets, audit, from_json, json, names};
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS identities (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    issuer TEXT NOT NULL,
    audience TEXT NOT NULL,
    subject TEXT NOT NULL,
    claims TEXT NOT NULL,
    environments TEXT,
    paths TEXT,
    actions TEXT NOT NULL,
    ttl_minutes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    last_used_at INTEGER,
    last_subject TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS identities_project ON identities (project_id);
-- The workload tokens identities' logins got (roll-access grants): named in the audit log as
-- their identity, revoked with it, dropped a day after they end.
CREATE TABLE IF NOT EXISTS identity_logins (
    grant_id TEXT PRIMARY KEY,
    identity TEXT NOT NULL,
    project_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS identity_logins_identity ON identity_logins (identity);
-- AWS logins' signatures (a SHA-256 of each), kept while the signed request could still be taken
-- (aws_identity.rs): a signed GetCallerIdentity logs in once, on any node.
CREATE TABLE IF NOT EXISTS aws_logins (
    signature TEXT PRIMARY KEY,
    at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS aws_logins_at ON aws_logins (at);
-- Machine identities' chains (roll-access's: a bootstrap token, the machine credentials it led
-- to): the identity each is for, and how long its credentials live (`live_until`, lib.rs: when
-- its newest one ends).
CREATE TABLE IF NOT EXISTS machine_chains (
    chain TEXT PRIMARY KEY,
    identity TEXT NOT NULL,
    project_id TEXT NOT NULL,
    hours INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS machine_chains_identity ON machine_chains (identity);
";

pub(crate) const IDENTITIES_MAX: i64 = 50;
pub const TTL_MIN: i64 = 5;
pub const TTL_MAX: i64 = 60;
/// Machines an identity has at once, at most: chains whose newest bootstrap token or machine
/// credential hasn't ended yet, revoked or not (a spent secret is kept until then, to catch its
/// reuse). With [`IDENTITIES_MAX`], a project's cap on machine chains: roll-access doesn't count
/// them toward the workload token caps every project's logins share, so this is all that bounds
/// them.
pub(crate) const CHAINS_MAX: i64 = 1000;
/// How long after its last credential ended a chain's row is kept (its machine shows as ended).
const CHAIN_KEEP_MS: i64 = 86_400_000;
/// Chains the sweeper reads from roll-access in one pass, at most.
const CHAIN_SWEEP: i64 = 500;
/// The chains [`CHAINS_MAX`] counts: not past their newest credential's end (NULL: not read yet).
const HELD: &str = "(live_until IS NULL OR live_until > ?)";
/// Bootstrap tokens a project makes a minute, at most.
const BOOTSTRAPS_PER_PROJECT: u32 = 60;
/// A bootstrap token's minutes, and its machine credentials' hours, unless the admin says.
const BOOTSTRAP_MINUTES: u32 = 10;
const CREDENTIAL_HOURS: u32 = 24;
/// Logins a minute per identity and per client address (a CI matrix logs in many times at once).
const LOGINS_PER_IDENTITY: u32 = 120;
const LOGINS_PER_IP: u32 = 240;

/// What a login proves itself with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdentityKind {
    /// An OpenID Connect token.
    #[default]
    Oidc,
    /// A signed `sts:GetCallerIdentity` (aws_identity.rs).
    Aws,
    /// A machine credential, from a bootstrap token an admin made.
    Machine,
}

impl IdentityKind {
    /// As `identities.kind` holds it (`None`: OIDC); [`IdentityKind::stored`]'s inverse.
    pub(crate) fn from_stored(kind: Option<&str>) -> Option<IdentityKind> {
        match kind {
            None | Some("") => Some(IdentityKind::Oidc),
            Some("aws") => Some(IdentityKind::Aws),
            Some("machine") => Some(IdentityKind::Machine),
            Some(_) => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            IdentityKind::Oidc => "oidc",
            IdentityKind::Aws => "aws",
            IdentityKind::Machine => "machine",
        }
    }

    pub(crate) fn stored(self) -> Option<&'static str> {
        match self {
            IdentityKind::Oidc => None,
            IdentityKind::Aws => Some("aws"),
            IdentityKind::Machine => Some("machine"),
        }
    }
}

/// A login's proof: an OIDC token, a signed `GetCallerIdentity`, or a machine credential.
pub enum Proof {
    Oidc(String),
    Aws(crate::aws_identity::SignedRequest),
    Machine(String),
}

/// A machine identity's bootstrap token (`POST …/identities/{id}/bootstrap`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBootstrap {
    /// How long it may wait to be exchanged: 1–60 minutes (default 10).
    pub minutes: Option<u32>,
    /// The addresses (CIDRs) it, and the machine credentials it leads to, work from.
    #[serde(default)]
    pub allowed_ips: Option<Vec<String>>,
    /// How long each machine credential lives: 1–720 hours (default 24); the machine replaces it at
    /// half that.
    pub credential_hours: Option<u32>,
}

/// One of a machine identity's machines (`GET …/identities/{id}/machines`): never a secret.
#[derive(Serialize)]
pub struct MachineChain {
    /// The bootstrap token's id, which every credential and login of the machine carries.
    pub chain: String,
    /// `waiting` (its bootstrap token not exchanged yet), `live`, `ended` or `revoked`.
    pub state: &'static str,
    pub credential_hours: i64,
    pub created_at: i64,
    pub created_by: String,
    /// When its machine credential was last made (the exchange, or the last replacement).
    pub refreshed_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revoked_why: Option<String>,
}

/// A bootstrap token (shown once), or a machine credential (only ever to its machine).
#[derive(Serialize)]
pub struct MachineSecret {
    pub identity: String,
    pub chain: String,
    /// `rlbt_…` or `rlmc_…`.
    pub secret: String,
    pub expires_at: i64,
    /// A machine credential's half-life: when its machine replaces it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_at: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Identity {
    pub id: String,
    pub name: String,
    pub kind: IdentityKind,
    /// An `aws` identity's role or user (also its `subject`; its `issuer` is `aws`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arn: Option<String>,
    /// What an `aws` identity's signed requests name in `X-Roll-Server-ID`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    pub issuer: String,
    pub audience: String,
    /// `sub` must match this (`*` stands for any run of characters).
    pub subject: String,
    /// Other string claims that must match (`ref`, `environment`, `repository_owner_id`…).
    pub claims: BTreeMap<String, String>,
    pub environments: Option<Vec<String>>,
    pub paths: Option<Vec<String>>,
    pub actions: Vec<Action>,
    pub ttl_minutes: i64,
    pub created_at: i64,
    pub created_by: String,
    pub last_used_at: Option<i64>,
    /// The `sub` of the last login.
    pub last_subject: Option<String>,
    /// The client addresses (CIDRs) a login, and the token it gets, work from; `None`: any.
    pub allowed_ips: Option<Vec<String>>,
    /// How many keys it pins, when it carries its issuer's keys instead of fetching them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_keys: Option<usize>,
    /// The gateway it logs in (docs/secrets.md, "Gateways"): its tokens open that gateway's link
    /// and nothing else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// When an incident's cut-off disabled it (`…/reach/cut-off`): it doesn't log in until an admin
    /// enables it again (`PATCH …/identities/{id}`).
    pub disabled_at: Option<i64>,
    pub disabled_why: Option<String>,
    /// The CAs (ids) its logins sign CSRs under (`access::sign_rule`), in its environments,
    /// beside what its `actions` allow (none: it signs and reads or writes no value).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_cas: Option<Vec<String>>,
}

impl Identity {
    /// Who may log in as it (its lasting access names it): `jwks` its pinned keys as stored.
    pub(crate) fn trust(&self, jwks: Option<&str>) -> Trust {
        Trust::of(self.kind.as_str(), &self.issuer, &self.audience, &self.subject, &self.claims, jwks, self.allowed_ips.as_deref())
    }

    /// The rules its logins get: a gateway's; or its environments, folders and actions, and
    /// signing under its CAs in those environments (`sign_cas`).
    pub(crate) fn rules(&self, project: &str) -> roll_auth::scope::Scope {
        if let Some(g) = &self.gateway {
            return roll_auth::scope::Scope(vec![crate::gateways::rule(g)]);
        }
        let values = (!self.actions.is_empty()).then(|| crate::access::rule(project, self.environments.clone(), self.paths.clone(), &self.actions));
        let signs = self.sign_cas.as_deref().map(|cas| crate::access::sign_rule(project, self.environments.clone(), cas));
        roll_auth::scope::Scope(values.into_iter().chain(signs).collect())
    }
}

/// An identity's environments, folders and actions, checked as [`crate::caller::scope`] does, and,
/// with `sign_cas`, `write` where it signs (its maker holds it, as for linking the CA there). A
/// signer may have no actions of its own, and then no folders.
#[allow(clippy::too_many_arguments)]
fn identity_scope(project: &str, name: &str, environments: Option<Vec<String>>, paths: Option<Vec<String>>, actions: Vec<Action>, signs: bool, trust: &Trust, caller: &Caller) -> Result<crate::caller::Scoped> {
    if !signs {
        return crate::caller::scope(project, name, environments, paths, actions, trust, caller);
    }
    // `write` alone reveals nothing: no lasting approval.
    let (environments, _, _, _) = crate::caller::scope(project, name, environments, None, vec![Action::Write], trust, caller)?;
    if actions.is_empty() {
        if paths.is_some() {
            return Err(bad("an identity that only signs (sign_cas, no actions) has no folders"));
        }
        return Ok((environments, None, vec![], Default::default()));
    }
    crate::caller::scope(project, name, environments, paths, actions, trust, caller)
}

/// A session's recent proof for what lets a workload log in, or lets one more in (`what`), in every
/// environment: a login lasts until somebody ends it, as a token does (docs/secrets.md, "Step-up").
/// Asked last, so only what's about to happen asks; stopping and deleting never do.
fn need_proof(caller: &Caller, what: &str) -> Result<()> {
    caller.need_fresh_at(what, "in this project")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityChange {
    /// `false` enables a disabled identity again; `true` disables it (no reason given).
    pub disabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewIdentity {
    pub name: String,
    #[serde(default)]
    pub kind: IdentityKind,
    /// `aws`: the role or user (aws_identity.rs), instead of an issuer, audience and subject.
    #[serde(default)]
    pub arn: Option<String>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub audience: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub claims: BTreeMap<String, String>,
    pub environments: Option<Vec<String>>,
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub actions: Vec<Action>,
    pub ttl_minutes: Option<i64>,
    #[serde(default)]
    pub allowed_ips: Option<Vec<String>>,
    /// The issuer's public keys (a JWKS document, as text), for an issuer roll can't or shouldn't
    /// fetch: a cluster's own. Then `issuer` is only compared with the token's `iss`.
    #[serde(default)]
    pub jwks: Option<String>,
    /// Log a gateway in (`gw_…`, one of the project's) instead of reading secrets: no
    /// environments, folders or actions.
    #[serde(default)]
    pub gateway: Option<String>,
    /// Its logins also sign CSRs under these CAs (1–10 ids, `ca_…`, of the project's), in its
    /// environments, with no `write` on values: a login kept for certificates (the local agent's
    /// `--cert`, the injector's `cert.NAME`). With no actions, that's all it does (and no folders).
    #[serde(default)]
    pub sign_cas: Option<Vec<String>>,
}

/// What a login gets: the token (shown once) and when it ends.
#[derive(Serialize)]
pub struct Login {
    pub token: String,
    pub expires_at: i64,
    pub project: String,
    pub identity: String,
}

/// Never the login's token.
impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").field("token", &"<redacted>").field("expires_at", &self.expires_at).field("project", &self.project).field("identity", &self.identity).finish()
    }
}

/// Whether the rules making an OIDC identity checks of what it trusts ([`roll_oidc::check_identity`]:
/// shared issuers', then claims') refuse it now. A row saved before a rule, or before the rule knew
/// a spelling of an issuer (Google's scheme-less `accounts.google.com`), would otherwise verify
/// every tenant's tokens: login refuses it, and health lists it while it's enabled. `Some((what,
/// why))`: what to do, naming only the identity (a login is public), and the rule's reason.
pub(crate) fn refused_now(i: &Identity) -> Option<(String, String)> {
    if i.kind != IdentityKind::Oidc {
        return None;
    }
    let why = roll_oidc::check_identity(&i.issuer, &i.subject, &i.claims).err()?;
    let what = match roll_oidc::open_to_others(&i.issuer, &i.subject) {
        Some(_) => format!("identity {}'s subject is too broad for a shared issuer: an admin of its project makes it again with a subject that names one repo or account", i.name),
        None => format!("identity {}'s claims don't pass roll's rules any more: an admin of its project makes it again", i.name),
    };
    Some((what, why))
}

const COLUMNS: &str = "id, project_id, name, issuer, audience, subject, claims, environments, paths, actions, ttl_minutes, created_at, created_by, last_used_at, last_subject, allowed_ips, jwks, kind, gateway, disabled_at, disabled_why, sign_cas";

/// An identity, its project, and its pinned keys.
fn identity_row(r: &code_sql::Row<'_>) -> code_sql::Result<(Identity, String, Option<String>)> {
    let jwks: Option<String> = r.get(16)?;
    let kind = match r.get::<_, Option<String>>(17)?.as_deref() {
        Some("aws") => IdentityKind::Aws,
        Some("machine") => IdentityKind::Machine,
        _ => IdentityKind::Oidc,
    };
    let subject: String = r.get(5)?;
    Ok((
        Identity {
            id: r.get(0)?,
            name: r.get(2)?,
            kind,
            arn: (kind == IdentityKind::Aws).then(|| subject.clone()),
            server_id: None,
            issuer: r.get(3)?,
            audience: r.get(4)?,
            subject,
            claims: from_json(&r.get::<_, String>(6)?),
            environments: r.get::<_, Option<String>>(7)?.map(|s| from_json(&s)),
            paths: r.get::<_, Option<String>>(8)?.map(|s| from_json(&s)),
            actions: from_json(&r.get::<_, String>(9)?),
            ttl_minutes: r.get(10)?,
            created_at: r.get(11)?,
            created_by: r.get(12)?,
            last_used_at: r.get(13)?,
            last_subject: r.get(14)?,
            // A list that can't be read restricts to nowhere: the identity fails to load, never
            // loads as one that logs in from anywhere.
            allowed_ips: match r.get::<_, Option<String>>(15)? {
                None => None,
                Some(s) => Some(serde_json::from_str(&s).map_err(|_| code_sql::Error::Conversion(format!("identity {}'s address list (allowed_ips) can't be read", r.get::<_, String>(0).unwrap_or_default())))?),
            },
            pinned_keys: jwks.as_deref().and_then(|d| crate::oidc::pinned_keys(d).ok()),
            gateway: r.get(18)?,
            disabled_at: r.get(19)?,
            disabled_why: r.get(20)?,
            sign_cas: r.get::<_, Option<String>>(21)?.map(|s| from_json(&s)),
        },
        r.get(1)?,
        jwks,
    ))
}

/// Whose logins end ([`logins_to_end`]).
pub(crate) enum Of<'a> {
    Identity(&'a str),
    Project(&'a str),
}

/// The tokens to revoke when `of` ends, and how many of them still work. The others ran out so
/// lately that what they began may go on ([`roll_auth::stay::GOES_ON`]: an upload, a command):
/// revoked, it doesn't.
pub(crate) fn logins_to_end(c: &code_sql::Conn<'_>, of: Of<'_>, now: i64) -> Result<(Vec<String>, usize)> {
    let (whose, id) = match of {
        Of::Identity(id) => ("identity", id),
        Of::Project(id) => ("project_id", id),
    };
    let since = now - roll_auth::stay::GOES_ON.as_millis() as i64;
    let found: Vec<(String, i64)> = c.query(&format!("SELECT grant_id, expires_at FROM identity_logins WHERE {whose} = ? AND expires_at > ?"), params![id, since], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let live = found.iter().filter(|(_, end)| *end > now).count();
    Ok((found.into_iter().map(|(id, _)| id).collect(), live))
}

/// `project`'s identities, newest first (at most `limit`), each with its pinned keys.
pub(crate) fn of_project(c: &code_sql::Conn<'_>, project: &str, limit: i64) -> Result<Vec<(Identity, Option<String>)>> {
    Ok(c.query(&format!("SELECT {COLUMNS} FROM identities WHERE project_id = ? ORDER BY created_at DESC LIMIT ?"), params![project, limit], identity_row)?.into_iter().map(|(i, _, jwks)| (i, jwks)).collect())
}

/// An identity's issuer, audience, subject, pinned keys (a JWKS) and how many.
pub(crate) type Checked = (String, String, String, Option<String>, Option<usize>);

fn bad(m: impl Into<String>) -> Error {
    Error::BadRequest(m.into())
}

impl Secrets {
    /// What AWS identities' signed requests must name in `X-Roll-Server-ID`, when rolld was given
    /// one (`ROLL_SECRETS_AWS_SERVER_ID`, or its configured public URL).
    pub fn set_aws_server_id(&self, id: String) {
        let _ = self.aws_server_id.set(id.trim().trim_end_matches('/').to_string());
    }

    /// The ID set, else one derived from the deployment key. Never a URL made up from a host and
    /// port: two deployments can share one, and each would take the other's signed requests.
    fn aws_server_id(&self) -> Option<String> {
        let set = self.aws_server_id.get().map(|s| s.trim_end_matches('/').to_string()).filter(|s| !s.is_empty());
        set.or_else(|| self.keys.as_ref().ok().map(|k| k.aws_server_id().to_string()))
    }

    /// An identity as answered: an AWS one with the server ID its requests name.
    fn dressed(&self, mut i: Identity) -> Identity {
        if i.kind == IdentityKind::Aws {
            i.server_id = self.aws_server_id();
        }
        i
    }

    pub fn identities(&self, project: &str, caller: &Caller) -> Result<Vec<Identity>> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let list: Vec<Identity> = self.db.read(|c| Ok::<_, Error>(c.query(&format!("SELECT {COLUMNS} FROM identities WHERE project_id = ? ORDER BY created_at"), [project], identity_row)?.into_iter().map(|(i, ..)| i).collect()))?;
        Ok(list.into_iter().map(|i| self.dressed(i)).collect())
    }

    pub fn create_identity(&self, project: &str, n: NewIdentity, caller: &Caller) -> Result<Identity> {
        caller.need(Action::Admin, &Scope::project(project))?;
        // An identity mints tokens for as long as it exists: made by a person (or the operator),
        // never by a token or a login that could outlive its own revocation through it.
        if caller.principal.starts_with("identity:") || caller.principal.starts_with("token:") {
            return Err(Error::Forbidden("identities are made by people, not tokens or logins".into()));
        }
        let name = n.name.trim().to_string();
        if name.is_empty() || name.chars().count() > 64 {
            return Err(bad("an identity's name is 1–64 characters"));
        }
        let ttl = n.ttl_minutes.unwrap_or(15);
        // What it trusts, as its kind takes it (the request's shape), then the checks every
        // identity passes, restored or enabled again too ([`Secrets::admit_identity`]).
        let (issuer, audience, subject) = match n.kind {
            IdentityKind::Aws => {
                if n.issuer.is_some() || n.audience.is_some() || n.subject.is_some() || n.jwks.is_some() || !n.claims.is_empty() {
                    return Err(bad("an AWS identity takes arn, not an issuer, audience, subject, claims or keys"));
                }
                ("aws".to_string(), String::new(), n.arn.clone().unwrap_or_default())
            }
            IdentityKind::Machine => {
                if n.issuer.is_some() || n.audience.is_some() || n.subject.is_some() || n.jwks.is_some() || n.arn.is_some() || !n.claims.is_empty() {
                    return Err(bad("a machine identity logs in with the bootstrap tokens made for it: no issuer, audience, subject, claims, keys or arn"));
                }
                ("roll".to_string(), String::new(), "machine".to_string())
            }
            IdentityKind::Oidc => {
                if n.arn.is_some() {
                    return Err(bad("arn is an AWS identity's (kind: aws)"));
                }
                (n.issuer.clone().unwrap_or_default(), n.audience.clone().unwrap_or_default(), n.subject.clone().unwrap_or_default())
            }
        };
        let (issuer, audience, subject, jwks, pinned_keys) = self.admit_identity(project, n.kind, issuer, audience, subject, &n.claims, n.jwks, ttl)?;
        let gateway = self.check_gateway(project, n.gateway)?;
        let sign_cas = self.check_sign_cas(project, n.sign_cas)?;
        let allowed_ips = crate::caller::allowed(n.allowed_ips)?;
        let trust = Trust::of(n.kind.as_str(), &issuer, &audience, &subject, &n.claims, jwks.as_deref(), allowed_ips.as_deref());
        let (environments, paths, actions, lasted) = match &gateway {
            // Its rule is the gateway's own (gateways::rule), whatever the identity's scope says.
            Some(_) if n.environments.is_some() || n.paths.is_some() || !n.actions.is_empty() || sign_cas.is_some() => return Err(bad("an identity that logs a gateway in has no environments, paths, actions or sign_cas")),
            Some(g) => (None, None, vec![], crate::caller::gateway_identity_lasting(project, &name, g, &trust, "making an identity that logs a gateway in", caller)?),
            None => identity_scope(project, &name, n.environments, n.paths, n.actions, sign_cas.is_some(), &trust, caller)?,
        };
        self.project(project)?;
        need_proof(caller, "making a workload identity")?;
        let now = self.db.now_ms()?;
        let kind = n.kind;
        let i = Identity { id: names::new_id("idn", 12), name, kind, arn: (kind == IdentityKind::Aws).then(|| subject.clone()), server_id: None, issuer, audience, subject, claims: n.claims, environments, paths, actions, ttl_minutes: ttl, created_at: now, created_by: self.maker_of(caller)?, last_used_at: None, last_subject: None, allowed_ips, pinned_keys, gateway, disabled_at: None, disabled_why: None, sign_cas };
        self.db.write(|c| {
            let count: i64 = c.query_row("SELECT COUNT(*) FROM identities WHERE project_id = ?", [project], |r| r.get(0))?;
            if count >= IDENTITIES_MAX {
                return Err(bad(format!("a project has at most {IDENTITIES_MAX} identities")));
            }
            if let Some(envs) = &i.environments {
                // `preview` stands for every preview's own environment, there now or not.
                for e in envs.iter().filter(|e| *e != crate::access::PREVIEW) {
                    if crate::envs::by_slug(c, project, e)?.kind == crate::envs::Kind::Ephemeral {
                        return Err(bad(format!("{e} is a preview's environment, and a rule naming it matches nothing: name \"preview\", which stands for all of them")));
                    }
                }
            }
            let kind = i.kind.stored();
            c.execute(
                &format!("INSERT INTO identities ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, NULL, NULL, ?)"),
                params![i.id, project, i.name, i.issuer, i.audience, i.subject, json(&i.claims), i.environments.as_ref().map(json), i.paths.as_ref().map(json), json(&i.actions), i.ttl_minutes, now, i.created_by, i.allowed_ips.as_ref().map(json), jwks, kind, i.gateway, i.sign_cas.as_ref().map(json)],
            )?;
            lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "identity", &i.id, None)?;
            let keys = i.pinned_keys.map(|n| format!(", {n} pinned key{}", if n == 1 { "" } else { "s" })).unwrap_or_default();
            let what = match i.kind {
                IdentityKind::Aws => format!("AWS {}", i.subject),
                IdentityKind::Machine => "machines with bootstrap tokens".to_string(),
                IdentityKind::Oidc => format!("{} ({}{keys})", i.issuer, i.subject),
            };
            audit::record(c, self.keys()?, project, caller, "identity.create", None, None, &[], &format!("created identity {} for {what}", i.name), now)
        })?;
        Ok(self.dressed(i))
    }

    /// What making an identity checks of what it trusts, whatever made the row: its TTL, an AWS
    /// one's role pattern, a machine one's empty fields, an OIDC one's issuer URL, audience,
    /// subject, pinned keys and the shared-issuer rule ([`roll_oidc::check_identity`]). Making one,
    /// restoring one from a backup (backup.rs) and enabling one again all ask it, so a row from an
    /// archive or from before a rule existed never logs in past the rule. An AWS identity's
    /// `subject` is its ARN; a machine one's issuer is `roll` and its subject `machine`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_identity(&self, project: &str, kind: IdentityKind, issuer: String, audience: String, subject: String, claims: &BTreeMap<String, String>, jwks: Option<String>, ttl: i64) -> Result<Checked> {
        if !(TTL_MIN..=TTL_MAX).contains(&ttl) {
            return Err(bad(format!("ttl_minutes is {TTL_MIN}–{TTL_MAX}")));
        }
        match kind {
            IdentityKind::Aws => {
                if issuer != "aws" || !audience.is_empty() || jwks.is_some() || !claims.is_empty() {
                    return Err(bad("an AWS identity takes arn, not an issuer, audience, subject, claims or keys"));
                }
                if self.deliver.is_none() {
                    return Err(bad("AWS logins aren't on this server"));
                }
                let arn = subject.trim().to_string();
                crate::aws_identity::Pattern::parse(&arn).map_err(bad)?;
                Ok((issuer, audience, arn, None, None))
            }
            IdentityKind::Machine => {
                if issuer != "roll" || subject != "machine" || !audience.is_empty() || jwks.is_some() || !claims.is_empty() {
                    return Err(bad("a machine identity logs in with the bootstrap tokens made for it: no issuer, audience, subject, claims, keys or arn"));
                }
                if self.workloads.is_none() {
                    return Err(bad("machine identities aren't on this server"));
                }
                Ok((issuer, audience, subject, None, None))
            }
            IdentityKind::Oidc => self.oidc_identity(project, issuer, audience, subject, claims, jwks),
        }
    }

    /// An OIDC identity's issuer, audience, subject, pinned keys and how many, checked.
    fn oidc_identity(&self, project: &str, issuer: String, audience: String, subject: String, claims: &BTreeMap<String, String>, jwks: Option<String>) -> Result<Checked> {
        let issuer = issuer.trim().trim_end_matches('/').to_string();
        let jwks = jwks.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        let ours = self.is_rolls_issuer(&issuer);
        let pinned_keys = match &jwks {
            // roll's own tokens are checked against roll's keys, in process.
            Some(_) if ours => return Err(bad("roll's own issuer needs no keys: its tokens are checked against roll's")),
            None if ours => None,
            // Never fetched: the issuer is only the `iss` a token must carry.
            Some(doc) => {
                if issuer.is_empty() || issuer.len() > 512 {
                    return Err(bad("issuer is the token's iss, 1–512 characters"));
                }
                Some(crate::oidc::pinned_keys(doc).map_err(bad)?)
            }
            None => {
                let deliver = self.deliver.as_ref().ok_or_else(|| bad("workload identities aren't on this server"))?;
                deliver.check(&issuer).map_err(|_| bad("issuer is a public https:// URL (the token's iss), or pin its keys with jwks"))?;
                None
            }
        };
        let audience = audience.trim().to_string();
        if audience.is_empty() || audience.len() > 256 {
            return Err(bad("audience is the token's aud, 1–256 characters"));
        }
        let subject = subject.trim().to_string();
        if subject.is_empty() || subject.len() > 512 || subject.chars().all(|c| c == '*') {
            return Err(bad("subject is the token's sub, or a pattern of it with * (never * alone)"));
        }
        // Shared issuers' rule, then the claim rules (roll-oidc's, as roll-access's trusted
        // clients have them).
        roll_oidc::check_identity(&issuer, &subject, claims).map_err(bad)?;
        // roll signs for every project: an identity of its names one apps environment of this one.
        if ours && Subject::parse(&subject).is_none_or(|s| s.project() != project) {
            return Err(bad(format!("an identity for roll's own issuer names one environment of a service of this project: roll-apps:{project}:<service>:<environment>")));
        }
        Ok((issuer, audience, subject, jwks, pinned_keys))
    }

    /// Replace an identity's pinned keys (a cluster rotated its signing key): its id, and so every
    /// workload's `ROLL_IDENTITY`, stays. During a rotation, give the old and the new keys together.
    /// Choosing which keys it trusts is making it: it then acts only while the caller can sign in
    /// and reach the project (`created_by`), and what it gave out under the old keys is revoked
    /// (a rotation is often for a key that leaked; workloads log in again).
    pub fn set_identity_keys(&self, project: &str, id: &str, jwks: &str, caller: &Caller) -> Result<Identity> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if caller.principal.starts_with("identity:") || caller.principal.starts_with("token:") {
            return Err(Error::Forbidden("an identity's keys are set by people, not tokens or logins".into()));
        }
        let jwks = jwks.trim();
        let n = crate::oidc::pinned_keys(jwks).map_err(bad)?;
        self.project(project)?;
        let by = self.maker_of(caller)?;
        // Its keys say who logs in as it, so a rule that reveals asks again for lasting access, for
        // exactly it with these keys, wherever that's asked: an approval of who logged in before
        // doesn't cover who will.
        let found: Option<(Identity, String, Option<String>)> = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ? AND project_id = ?"), [id, project], identity_row).optional())?;
        let (before, ..) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
        let lasted = match (&before.kind, &before.gateway) {
            (IdentityKind::Oidc, None) => crate::caller::identity_lasting(project, &before.name, &before.environments, &before.paths, &before.actions, &before.trust(Some(jwks)), caller)?,
            (IdentityKind::Oidc, Some(g)) => crate::caller::gateway_identity_lasting(project, &before.name, g, &before.trust(Some(jwks)), "giving an identity that logs a gateway in new keys", caller)?,
            _ => Default::default(),
        };
        need_proof(caller, "replacing a workload identity's keys")?;
        let now = self.db.now_ms()?;
        let (identity, live) = self.db.write(|c| {
            let found: Option<(String, Option<String>)> = c.query_row("SELECT name, kind FROM identities WHERE id = ? AND project_id = ?", [id, project], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (name, kind) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
            if kind.as_deref() == Some("aws") {
                return Err(bad(format!("{name} is an AWS identity: STS checks its logins, it pins no keys")));
            }
            if kind.as_deref() == Some("machine") {
                return Err(bad(format!("{name} is a machine identity: its machines log in with bootstrap tokens, it pins no keys")));
            }
            c.execute("UPDATE identities SET jwks = ?, created_by = ? WHERE id = ?", params![jwks, by, id])?;
            lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "identity", id, None)?;
            let (live, revoked) = logins_to_end(c, Of::Identity(id), now)?;
            audit::record(c, self.keys()?, project, caller, "identity.keys", None, None, &[], &format!("identity {name} now pins {n} key{} ({revoked} live token{} revoked)", if n == 1 { "" } else { "s" }, if revoked == 1 { "" } else { "s" }), now)?;
            Ok::<_, Error>((c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ?"), [id], identity_row)?.0, live))
        })?;
        let identity = self.dressed(identity);
        // What it gave out under the old keys ends (outside the transaction: roll-access's store).
        if let Some(w) = &self.workloads {
            for g in &live {
                if let Err(e) = w.revoke(g) {
                    tracing::warn!(identity = %id, grant = %g, "revoking a re-keyed identity's token failed: {e}");
                }
            }
        }
        // A gateway it logs in closes its link now if one of those opened it.
        if let Some(g) = identity.gateway.as_deref().filter(|_| !live.is_empty()) {
            self.recheck_gateway(g);
        }
        Ok(identity)
    }

    /// Enable a disabled identity again, or disable one (`PATCH …/identities/{id}`). Enabling lets
    /// it mint tokens again, so it's a person's, as making it is.
    pub fn update_identity(&self, project: &str, id: &str, change: IdentityChange, caller: &Caller) -> Result<Identity> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if caller.principal.starts_with("identity:") || caller.principal.starts_with("token:") {
            return Err(Error::Forbidden("identities are enabled by people, not tokens or logins".into()));
        }
        self.project(project)?;
        // One restored from a backup has no maker: whoever enables it becomes it (backup.rs).
        let maker = self.maker_of(caller)?;
        let mut lasted = None;
        if !change.disabled {
            // Logging in again passes what making it would now: a row from an archive or from
            // before a rule existed (the shared-issuer rule, the TTL range) stays off. One with no
            // maker reaches only what its enabler may grant.
            let found: Option<(Identity, String, Option<String>)> = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ? AND project_id = ?"), [id, project], identity_row).optional())?;
            let (i, _, jwks) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
            self.admit_identity(project, i.kind, i.issuer.clone(), i.audience.clone(), i.subject.clone(), &i.claims, jwks.clone(), i.ttl_minutes).map_err(|e| bad(format!("{} can't be enabled: {e}; make it again", i.name)))?;
            if i.created_by.is_empty() && i.gateway.is_none() {
                let trust = i.trust(jwks.as_deref());
                lasted = Some(identity_scope(project, &i.name, i.environments, i.paths, i.actions, i.sign_cas.is_some(), &trust, caller)?.3);
            } else if let Some(g) = &i.gateway {
                lasted = Some(crate::caller::gateway_identity_lasting(project, &i.name, g, &i.trust(jwks.as_deref()), "enabling an identity that logs a gateway in", caller)?);
            } else {
                // Enabled again, it reveals as its maker once more: lasting access, as making it.
                lasted = Some(crate::caller::identity_lasting(project, &i.name, &i.environments, &i.paths, &i.actions, &i.trust(jwks.as_deref()), caller)?);
            }
            need_proof(caller, "turning a workload identity on")?;
        }
        let now = self.db.now_ms()?;
        let (identity, live) = self.db.write(|c| {
            let name: Option<String> = c.query_row("SELECT name FROM identities WHERE id = ? AND project_id = ?", [id, project], |r| r.get(0)).optional()?;
            let name = name.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
            let live: Vec<String> = match change.disabled {
                true => {
                    c.execute("UPDATE identities SET disabled_at = ?, disabled_why = NULL WHERE id = ? AND disabled_at IS NULL", params![now, id])?;
                    logins_to_end(c, Of::Identity(id), now)?.0
                }
                false => {
                    c.execute("UPDATE identities SET disabled_at = NULL, disabled_why = NULL, created_by = CASE WHEN created_by = '' THEN ? ELSE created_by END WHERE id = ?", params![maker, id])?;
                    if let Some(lasted) = &lasted {
                        lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "identity", id, None)?;
                    }
                    vec![]
                }
            };
            let what = if change.disabled { "disabled" } else { "enabled" };
            audit::record(c, self.keys()?, project, caller, "identity.update", None, None, &[], &format!("{what} identity {name}"), now)?;
            Ok::<_, Error>((c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ?"), [id], identity_row)?.0, live))
        })?;
        if let Some(w) = &self.workloads {
            for g in &live {
                if let Err(e) = w.revoke(g) {
                    tracing::warn!(identity = %id, grant = %g, "revoking a disabled identity's token failed: {e}");
                }
            }
        }
        if change.disabled {
            self.end_chains(&[id], "its identity was disabled");
        }
        Ok(identity)
    }

    /// Delete an identity and revoke the tokens it gave out.
    pub fn delete_identity(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        let (live, gateway, chains): (Vec<String>, Option<String>, Vec<String>) = self.db.write(|c| {
            let found: Option<(String, Option<String>)> = c.query_row("SELECT name, gateway FROM identities WHERE id = ? AND project_id = ?", [id, project], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let (name, gateway) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
            c.execute("DELETE FROM identities WHERE id = ?", [id])?;
            let (live, n) = logins_to_end(c, Of::Identity(id), now)?;
            let chains: Vec<String> = c.query("SELECT chain FROM machine_chains WHERE identity = ?", [id], |r| r.get(0))?;
            crate::lasting::forget(c, "identity", id, None)?;
            for chain in &chains {
                crate::lasting::forget(c, "bootstrap", chain, None)?;
            }
            audit::record(c, self.keys()?, project, caller, "identity.delete", None, None, &[], &format!("deleted identity {name} ({n} live token{} revoked)", if n == 1 { "" } else { "s" }), now)?;
            Ok::<_, Error>((live, gateway, chains))
        })?;
        // Its machines' credentials end with it; the rows go once they're revoked.
        if !chains.is_empty() {
            self.end_chains(&[id], "its identity was deleted");
            self.db.write(|c| c.execute("DELETE FROM machine_chains WHERE identity = ?", [id]))?;
        }
        // What it gave out ends with it (outside the transaction: roll-access's own store).
        if let Some(w) = &self.workloads {
            for g in &live {
                if let Err(e) = w.revoke(g) {
                    tracing::warn!(identity = %id, grant = %g, "revoking a deleted identity's token failed: {e}");
                }
            }
        }
        // A gateway it logged in closes its link now if one of those opened it.
        if let Some(g) = gateway.as_deref().filter(|_| !live.is_empty()) {
            self.recheck_gateway(g);
        }
        Ok(())
    }

    /// A project's enabled identities that [`refused_now`] refuses: `(id, what and why)`, for health.
    pub(crate) fn refused_identities(&self, project: &str) -> Result<Vec<(String, String)>> {
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM identities WHERE project_id = ? AND disabled_at IS NULL ORDER BY id"), [project], identity_row))?;
        Ok(rows.into_iter().filter_map(|(i, ..)| refused_now(&i).map(|(what, why)| (i.id, format!("{what} ({why})")))).collect())
    }

    /// Enabled GitHub Actions identities that trust repositories by name only (health's
    /// `identity_by_name`): (id, what to add). Ones refused anyway are `identity_refused` only.
    pub(crate) fn identities_by_name(&self, project: &str) -> Result<Vec<(String, String)>> {
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM identities WHERE project_id = ? AND disabled_at IS NULL ORDER BY id"), [project], identity_row))?;
        let by_name = |i: &Identity| i.kind == IdentityKind::Oidc && refused_now(i).is_none() && roll_oidc::github_names_only(&i.issuer, &i.subject, &i.claims);
        Ok(rows
            .into_iter()
            .filter(|(i, ..)| by_name(i))
            .map(|(i, ..)| {
                let detail = format!(
                    "identity {} trusts GitHub repositories by name only: if the owner is renamed or deleted, whoever registers the name next logs in. Add the claim repository_owner_id (the owner's numeric id, from the GitHub API) or repository_id to its claims, or to a customized subject",
                    i.name
                );
                (i.id, detail)
            })
            .collect())
    }

    /// Enabled GitHub Actions and GitLab CI identities that name one repository but take any of
    /// its refs (health's `identity_any_ref`, [`roll_oidc::any_ref`]): (id, what to narrow). Ones
    /// refused anyway are `identity_refused` only.
    pub(crate) fn identities_any_ref(&self, project: &str) -> Result<Vec<(String, String)>> {
        let rows = self.db.read(|c| c.query(&format!("SELECT {COLUMNS} FROM identities WHERE project_id = ? AND disabled_at IS NULL ORDER BY id"), [project], identity_row))?;
        Ok(rows
            .into_iter()
            .filter(|(i, ..)| i.kind == IdentityKind::Oidc && refused_now(i).is_none())
            .filter_map(|(i, ..)| {
                let pins = roll_oidc::any_ref(&i.issuer, &i.subject, &i.claims)?;
                let detail = format!(
                    "identity {} takes any branch, tag or environment of its repository ({}): a job on any branch anyone who may push there makes logs in. Narrow its subject to one ref or environment, or add a claim rule on {}",
                    i.name,
                    i.subject,
                    pins.join(", ")
                );
                Some((i.id, detail))
            })
            .collect())
    }

    /// Counts a login for `identity` from `ip`, before anything is looked up. The address first: what else is counted is what the caller
    /// says it is.
    fn login_counted(&self, identity: &str, ip: Option<&str>) -> Result<()> {
        let many = || Error::TooMany("too many logins: try again in a minute".into());
        if ip.is_some_and(|ip| !self.logins.allow(&format!("ip:{}", crate::acme::rate_key(Some(ip))), LOGINS_PER_IP)) {
            return Err(many());
        }
        // (An id has 16 characters.)
        if identity.len() > 64 {
            return Err(Error::Unauthorized("no identity has that id".into()));
        }
        if self.logins.allow(&format!("identity:{identity}"), LOGINS_PER_IDENTITY) { Ok(()) } else { Err(many()) }
    }

    /// `POST /v1/secrets/login` (public): an OIDC token or a signed `GetCallerIdentity` for
    /// `identity` in, a scoped token out.
    pub fn login(&self, identity: &str, proof: Proof, ip: Option<String>) -> Result<Login> {
        // Before any work: a login is public, and verifying one can mean fetching keys.
        self.login_counted(identity, ip.as_deref())?;
        let denied = || Error::Unauthorized(format!("no identity {identity} takes this token"));
        let found = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ?"), [identity], identity_row).known())?;
        let (i, project, jwks) = found.ok_or_else(denied)?;
        // Disabled by an incident's cut-off. Why is the admins' (the login is public).
        if i.disabled_at.is_some() {
            return Err(Error::Forbidden(format!("identity {} is disabled: an admin of its project enables it again", i.name)));
        }
        // Never more than its maker holds now: every action of its rule, in each of its
        // environments and folders (a gateway's identity: its maker still the project's admin).
        if !self.maker_reaches(&i.created_by, &identity_needs(&i, &project))? {
            return Err(denied());
        }
        // Its lasting approval in an environment it reads ended (lasting.rs): no login until its
        // maker renews it. Why is the admins' (the login is public).
        if let Some(why) = self.lasting_lapsed("identity", &i.id, None)? {
            tracing::info!(identity = %i.id, "a login refused: {why}");
            return Err(Error::Forbidden(format!("identity {}'s lasting approval ended: its maker renews it", i.name)));
        }
        if let Some(list) = &i.allowed_ips
            && !crate::caller::ip_allowed(list, ip.as_deref())
        {
            return Err(Error::Forbidden(format!("identity {} doesn't log in from this address", i.name)));
        }
        // What making it checks, again before its token is verified: a row from before a rule
        // never logs in past it.
        if let Some((what, _)) = refused_now(&i) {
            return Err(Error::Forbidden(what));
        }
        let now = self.db.now_ms()?;
        // Who logged in: the token's `sub`, the ARN STS answered, or the machine's chain (and the
        // credential's grant, whose chain the token joins).
        let mut via = None;
        let mut run = String::new();
        let sub = match (i.kind, proof) {
            (IdentityKind::Oidc, Proof::Oidc(token)) => {
                let jwt = Jwt::parse(&token)?;
                if self.is_rolls_issuer(&i.issuer) {
                    // roll's own keys, in process: its JWKS is never fetched over HTTP.
                    let doc = crate::issuer::jwks(&self.db, self.keys()?, &self.issuer_keys)?.to_string();
                    self.oidc.verify(None, Some(&doc), &jwt, &i.issuer, &i.audience, now / 1000)?;
                    // The token, and the identity, are this project's: never another's subject.
                    let named = |sub: Option<&str>| sub.and_then(Subject::parse).is_some_and(|s| s.project() == project);
                    if !named(jwt.str("sub")) || !named(Some(&i.subject)) || jwt.str("project") != Some(project.as_str()) {
                        return Err(Error::Forbidden(format!("roll's token isn't for identity {}'s project", i.name)));
                    }
                } else {
                    let via = self.deliver.as_deref().map(crate::oidc::Via);
                    self.oidc.verify(via.as_ref().map(|v| v as &dyn roll_oidc::Fetch), jwks.as_deref(), &jwt, &i.issuer, &i.audience, now / 1000)?;
                }
                let sub = jwt.str("sub").unwrap_or_default().to_string();
                match roll_oidc::admits(&i.issuer, &i.subject, &i.claims, &jwt) {
                    Ok(()) => {}
                    Err(roll_oidc::Unadmitted::Subject) => return Err(Error::Forbidden(format!("{sub} doesn't match identity {}'s subject", i.name))),
                    Err(roll_oidc::Unadmitted::Claim(k)) => return Err(Error::Forbidden(format!("the identity token's {k} doesn't match identity {}", i.name))),
                    Err(roll_oidc::Unadmitted::Event(e)) => {
                        return Err(Error::Forbidden(format!("the identity token is a {e} run's (the base repository's workflow, started from a pull request): identity {} takes one only with a claim rule on event_name", i.name)));
                    }
                }
                // Which run it was, for the audit row: listed claims only, never the token.
                run = roll_oidc::run_claims(&jwt).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                sub
            }
            (IdentityKind::Aws, Proof::Aws(signed)) => self.aws_caller(&i, &signed, now / 1000)?,
            (IdentityKind::Machine, Proof::Machine(secret)) => {
                let workloads = self.workloads.clone().ok_or_else(denied)?;
                self.chain_for(&*workloads, &i.id, &secret)?;
                match workloads.machine(&secret, ip.as_deref())? {
                    crate::Step::Live((grant, chain)) => {
                        via = Some(grant);
                        format!("machine {chain}")
                    }
                    crate::Step::Reused { chain } => return Err(self.reused(&project, &i, &chain, ip.clone())),
                }
            }
            (want, _) => {
                let takes = match want {
                    IdentityKind::Oidc => "an OIDC token",
                    IdentityKind::Aws => "a signed AWS request (GetCallerIdentity)",
                    IdentityKind::Machine => "a machine credential",
                };
                return Err(Error::Unauthorized(format!("identity {} takes {takes}", i.name)));
            }
        };
        self.project(&project)?;
        let workloads = self.workloads.clone().ok_or_else(|| Error::NotFound("workload identities aren't on this server".into()))?;
        // A roll-access workload token: the identity's scope, its addresses, owned by whoever made
        // the identity (roll-access refuses one whose owner can't sign in any more).
        if let Some(g) = &i.gateway
            && self.gateway_project(g)?.as_deref() != Some(project.as_str())
        {
            return Err(denied());
        }
        let rules = i.rules(&project);
        // Owned by the person behind whoever made it (a person's token is that person).
        let owner = match self.maker(&i.created_by)? {
            crate::caller::Origin::Person(user) => Some(user),
            crate::caller::Origin::Operator => None,
            crate::caller::Origin::Gone => return Err(denied()),
        };
        let m = match &via {
            Some(v) => workloads.mint_via(&i.name, rules, i.allowed_ips.clone(), i.ttl_minutes as u32, owner.as_deref(), v)?,
            None => workloads.mint(&i.name, rules, i.allowed_ips.clone(), i.ttl_minutes as u32, owner.as_deref())?,
        };
        let mut caller = Caller::acting(format!("identity:{}", i.id), std::sync::Arc::new(crate::access::Everything));
        caller.ip = ip;
        let kept = self.db.write(|c| {
            // Deleted or disabled meanwhile, or its keys replaced (and so its maker changed): the
            // token goes too (a cut-off revokes only the logins it saw). A login verified against the old keys mustn't keep one after the replacement
            // revoked theirs.
            let changed = c.execute(
                "UPDATE identities SET last_used_at = ?, last_subject = ? WHERE id = ? AND COALESCE(jwks, '') = ? AND created_by = ? AND disabled_at IS NULL",
                params![now, sub, i.id, jwks.clone().unwrap_or_default(), i.created_by],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            c.execute("INSERT INTO identity_logins (grant_id, identity, project_id, expires_at) VALUES (?, ?, ?, ?)", params![m.id, i.id, project, m.expires_at])?;
            audit::record(c, self.keys()?, &project, &caller, "identity.login", None, None, &[], &format!("{sub} logged in as {} for {} min (token {}){}", i.name, i.ttl_minutes, m.id, if run.is_empty() { String::new() } else { format!("; run: {run}") }), now)?;
            Ok::<_, Error>(true)
        })?;
        if !kept {
            let _ = workloads.revoke(&m.id);
            return Err(denied());
        }
        Ok(Login { token: m.secret, expires_at: m.expires_at, project, identity: i.id })
    }

    /// Who signed an AWS identity's login, when it's the identity's role or user: the request is
    /// checked before anything is sent, then STS itself answers.
    fn aws_caller(&self, i: &Identity, signed: &crate::aws_identity::SignedRequest, now: i64) -> Result<String> {
        use crate::aws_identity as aws;
        let server_id = self.aws_server_id().ok_or_else(|| Error::NotFound("AWS logins need this server's ID (ROLL_SECRETS_AWS_SERVER_ID)".into()))?;
        let call = aws::check(signed, &server_id, now)?;
        let deliver = self.deliver.as_ref().ok_or_else(|| Error::NotFound("AWS logins aren't on this server".into()))?;
        let (status, answer) = deliver.sts(&call.host, &call.headers, aws::BODY, aws::ANSWER_MAX)?;
        let caller = aws::answer(status, &answer)?;
        let pattern = aws::Pattern::parse(&i.subject).map_err(Error::Internal)?;
        if !pattern.matches(&caller) {
            return Err(Error::Forbidden(format!("{} doesn't match identity {}'s ARN", caller.arn, i.name)));
        }
        // Once: the signed request is a credential for as long as its date is in the window, so its
        // signature is kept (in the database every node shares) until it's out of it.
        let now_ms = self.db.now_ms()?;
        let first = self.db.write(|c| c.execute("INSERT INTO aws_logins (signature, at) VALUES (?, ?) ON CONFLICT (signature) DO NOTHING", params![call.replay_key, now_ms]))? == 1;
        if !first {
            return Err(Error::Unauthorized("this signed request has already logged in: sign a new one".into()));
        }
        Ok(caller.arn)
    }

    /// A bootstrap token for a machine identity (`POST …/identities/{id}/bootstrap`, admin): what
    /// one machine exchanges, once, for its first machine credential. Made by people, as identities
    /// are; owned, as its logins' tokens are, by whoever made the identity.
    pub fn create_bootstrap(&self, project: &str, id: &str, n: NewBootstrap, caller: &Caller) -> Result<MachineSecret> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if caller.principal.starts_with("identity:") || caller.principal.starts_with("token:") {
            return Err(Error::Forbidden("bootstrap tokens are made by people, not tokens or logins".into()));
        }
        let minutes = n.minutes.unwrap_or(BOOTSTRAP_MINUTES);
        let hours = n.credential_hours.unwrap_or(CREDENTIAL_HOURS);
        if !(1..=60).contains(&minutes) || !(1..=720).contains(&hours) {
            return Err(bad("minutes is 1–60 and credential_hours 1–720"));
        }
        let allowed = crate::caller::allowed(n.allowed_ips)?;
        self.project(project)?;
        if !self.logins.allow(&format!("bootstrap:{project}"), BOOTSTRAPS_PER_PROJECT) {
            return Err(Error::TooMany(format!("at most {BOOTSTRAPS_PER_PROJECT} bootstrap tokens a minute for one project: try again in a minute")));
        }
        let found = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ? AND project_id = ?"), [id, project], identity_row).optional())?;
        let (i, ..) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
        if i.kind != IdentityKind::Machine {
            return Err(bad(format!("{} isn't a machine identity: its workloads log in with their own platform's proof", i.name)));
        }
        if i.disabled_at.is_some() {
            return Err(Error::Forbidden(format!("identity {} is disabled: enable it first", i.name)));
        }
        // One more machine reads as the identity, whoever made it: lasting access of its own where
        // the identity reveals in an environment that asks (docs/secrets.md, "Approved reveals").
        // One that logs a gateway in: one more way to log in as the gateway, in every environment.
        let token = format!("a bootstrap token of {minutes} min, credentials of {hours} h");
        let trust = Trust { allowed_ips: allowed.clone(), ..Trust::of("machine", "", "", "", &BTreeMap::new(), None, None) };
        let lasted = match (&i.gateway, i.actions.contains(&Action::Reveal)) {
            (Some(g), _) => {
                let l = crate::reveal_requests::Lasting::new("bootstrap", i.name.clone(), "", ["/".to_string()], None, format!("gateway {g}; {token}")).trusting(trust);
                crate::caller::lasting_in(project, &None, "making a bootstrap token for an identity that logs a gateway in", l, caller)?
            }
            (None, true) => {
                let l = crate::reveal_requests::Lasting::new("bootstrap", i.name.clone(), "", i.paths.clone().unwrap_or_else(|| vec!["/".into()]), None, token).trusting(trust);
                crate::caller::lasting_in(project, &i.environments, "making a bootstrap token for a workload identity that reveals", l, caller)?
            }
            (None, false) => Default::default(),
        };
        need_proof(caller, "making a bootstrap token")?;
        let workloads = self.workloads.clone().ok_or_else(|| bad("machine identities aren't on this server"))?;
        let owner = match self.maker(&i.created_by)? {
            crate::caller::Origin::Person(user) => Some(user),
            crate::caller::Origin::Operator => None,
            crate::caller::Origin::Gone => return Err(Error::Forbidden(format!("whoever made identity {} can't sign in any more: make it again", i.name))),
        };
        let max = self.machines_max.load(std::sync::atomic::Ordering::Relaxed);
        let full = || bad(format!("identity {} has {max} machines whose credentials haven't ended: revoke the ones it doesn't have any more, and each frees its place once its last credential would have ended", i.name));
        let count = |c: &code_sql::Conn<'_>, now: i64| c.query_row(&format!("SELECT COUNT(*) FROM machine_chains WHERE identity = ? AND {HELD}"), params![id, now], |r| r.get::<_, i64>(0));
        let now = self.db.now_ms()?;
        if self.db.read(|c| count(c, now))? >= max {
            return Err(full());
        }
        // Outside the write (roll-access's store), then the row, counted again in its write (it
        // decides); a refused or failed write ends the chain.
        let made = workloads.bootstrap(&i.name, allowed, minutes, owner.as_deref())?;
        let now = self.db.now_ms()?;
        let by = self.maker_of(caller)?;
        let kept = self.db.write(|c| {
            // Deleted or disabled meanwhile: no chain for it.
            let there: Option<i64> = c.query_row("SELECT 1 FROM identities WHERE id = ? AND project_id = ? AND disabled_at IS NULL", [id, project], |r| r.get(0)).optional()?;
            if there.is_none() {
                return Ok(false);
            }
            if count(c, now)? >= max {
                return Err(full());
            }
            crate::guardrails::read(c)?.machine_hours(hours)?;
            c.execute("INSERT INTO machine_chains (chain, identity, project_id, hours, created_at, created_by, live_until) VALUES (?, ?, ?, ?, ?, ?, ?)", params![made.chain, id, project, hours, now, by, made.expires_at])?;
            lasted.record(c, &crate::lasting::Recording { project, caller, mac: self.keys()?, now }, "bootstrap", &made.chain, None)?;
            audit::record(c, self.keys()?, project, caller, "identity.bootstrap", None, None, &[], &format!("made a bootstrap token for identity {} (chain {}, {minutes} min, credentials of {hours} h)", i.name, made.chain), now)?;
            Ok::<_, Error>(true)
        });
        if !matches!(kept, Ok(true)) {
            let _ = workloads.revoke_chain(&made.chain, "it wasn't kept for its identity (changed meanwhile, full, or past the policy's floor)");
            kept?;
            return Err(Error::NotFound(format!("no identity {id}")));
        }
        Ok(MachineSecret { identity: i.id, chain: made.chain, secret: made.secret, expires_at: made.expires_at, refresh_at: None })
    }

    /// `GET …/identities/{id}/machines` (admin): a machine identity's machines, newest first, each
    /// its chain (the bootstrap token's id) and where it stands now (roll-access's: never a secret).
    pub fn identity_machines(&self, project: &str, id: &str, caller: &Caller) -> Result<Vec<MachineChain>> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        type Row = (String, i64, i64, String);
        let rows: Vec<Row> = self.db.read(|c| {
            if c.query_row("SELECT 1 FROM identities WHERE id = ? AND project_id = ?", [id, project], |r| r.get::<_, i64>(0)).optional()?.is_none() {
                return Err(Error::NotFound(format!("no identity {id}")));
            }
            Ok::<_, Error>(c.query("SELECT chain, hours, created_at, created_by FROM machine_chains WHERE identity = ? AND project_id = ? ORDER BY created_at DESC, chain", [id, project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?)
        })?;
        let chains: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        let mut states: BTreeMap<String, crate::ChainState> = match &self.workloads {
            Some(w) if !chains.is_empty() => w.chains(&chains)?.into_iter().map(|s| (s.chain.clone(), s)).collect(),
            _ => BTreeMap::new(),
        };
        Ok(rows
            .into_iter()
            .map(|(chain, hours, created_at, created_by)| {
                let s = states.remove(&chain);
                MachineChain {
                    state: s.as_ref().map_or("ended", |s| s.state),
                    refreshed_at: s.as_ref().and_then(|s| s.refreshed_at),
                    expires_at: s.as_ref().and_then(|s| s.expires_at),
                    revoked_at: s.as_ref().and_then(|s| s.revoked_at),
                    revoked_why: s.and_then(|s| s.revoked_why),
                    chain,
                    credential_hours: hours,
                    created_at,
                    created_by,
                }
            })
            .collect())
    }

    /// `DELETE …/identities/{id}/machines/{chain}` (admin): end one machine, its credential and
    /// every token its logins got, at once (audited). The machine needs a new bootstrap token.
    pub fn revoke_machine(&self, project: &str, id: &str, chain: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let name: Option<String> = self.db.read(|c| c.query_row("SELECT i.name FROM machine_chains m JOIN identities i ON i.id = m.identity WHERE m.chain = ? AND m.identity = ? AND m.project_id = ?", [chain, id, project], |r| r.get(0)).optional())?;
        let name = name.ok_or_else(|| Error::NotFound(format!("identity {id} has no machine {chain}")))?;
        let workloads = self.workloads.clone().ok_or_else(|| bad("machine identities aren't on this server"))?;
        workloads.revoke_chain(chain, "an admin revoked the machine")?;
        let now = self.db.now_ms()?;
        self.db.write(|c| audit::record(c, self.keys()?, project, caller, "identity.machine.revoke", None, None, &[], &format!("revoked machine {chain} of identity {name}: its credential and its logins' tokens"), now))?;
        Ok(())
    }

    /// `POST …/identities/{id}/machines/prune` (admin): forget the identity's machines whose last
    /// credential has ended, revoked or not (the sweeper does a day after). How many, audited.
    pub fn prune_machines(&self, project: &str, id: &str, caller: &Caller) -> Result<usize> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        let found: Option<(String, Vec<String>)> = self.db.read(|c| {
            let Some(name) = c.query_row("SELECT name FROM identities WHERE id = ? AND project_id = ?", [id, project], |r| r.get::<_, String>(0)).optional()? else { return Ok::<_, Error>(None) };
            let chains = c.query("SELECT chain FROM machine_chains WHERE identity = ? AND project_id = ? AND (live_until IS NULL OR live_until <= ?)", params![id, project, now], |r| r.get(0))?;
            Ok(Some((name, chains)))
        })?;
        let (name, chains) = found.ok_or_else(|| Error::NotFound(format!("no identity {id}")))?;
        self.settle_chains(&chains)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let n = c.execute("DELETE FROM machine_chains WHERE identity = ? AND project_id = ? AND live_until <= ?", params![id, project, now])?;
            if n > 0 {
                audit::record(c, self.keys()?, project, caller, "identity.machine.prune", None, None, &[], &format!("forgot {n} ended machine{} of identity {name}", if n == 1 { "" } else { "s" }), now)?;
            }
            Ok::<_, Error>(n)
        })
    }

    /// Write each chain's `live_until` as roll-access has it now: its newest credential's end,
    /// revoked or not. One roll-access no longer holds has ended (now, when it was never read).
    fn settle_chains(&self, chains: &[String]) -> Result<()> {
        let Some(w) = &self.workloads else { return Ok(()) };
        if chains.is_empty() {
            return Ok(());
        }
        let states: BTreeMap<String, crate::ChainState> = w.chains(chains)?.into_iter().map(|s| (s.chain.clone(), s)).collect();
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            for chain in chains {
                match states.get(chain).and_then(|s| s.expires_at) {
                    // Never earlier than a refresh wrote meanwhile.
                    Some(until) => c.execute("UPDATE machine_chains SET live_until = ? WHERE chain = ? AND (live_until IS NULL OR live_until < ?)", params![until, chain, until])?,
                    None => c.execute("UPDATE machine_chains SET live_until = ? WHERE chain = ? AND live_until IS NULL", params![now, chain])?,
                };
            }
            Ok::<_, Error>(())
        })
    }

    /// The sweeper: forget machines a day after their last credential ended (read again from
    /// roll-access first, so a refresh whose row write was lost isn't taken for an end).
    pub(crate) fn sweep_machine_chains(&self) -> Result<usize> {
        if self.workloads.is_none() {
            return Ok(0);
        }
        let now = self.db.now_ms()?;
        let chains: Vec<String> = self.db.read(|c| c.query("SELECT chain FROM machine_chains WHERE live_until IS NULL OR live_until <= ? ORDER BY live_until IS NOT NULL, live_until LIMIT ?", params![now, CHAIN_SWEEP], |r| r.get(0)))?;
        self.settle_chains(&chains)?;
        let old = self.db.now_ms()? - CHAIN_KEEP_MS;
        Ok(self.db.write(|c| c.execute("DELETE FROM machine_chains WHERE live_until < ?", [old]))?)
    }

    /// Machines one machine identity has at once, at most (a test's lower cap).
    pub fn set_machines_max(&self, n: i64) {
        self.machines_max.store(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// `POST /v1/secrets/login/bootstrap` (`from_bootstrap`) and `…/login/refresh` (public): a
    /// machine identity's bootstrap token, or its current machine credential, for the next machine
    /// credential. The one presented is spent; a spent one presented again revokes its chain.
    pub fn machine_credential(&self, identity: &str, secret: &str, from_bootstrap: bool, ip: Option<String>) -> Result<MachineSecret> {
        self.login_counted(identity, ip.as_deref())?;
        let denied = || Error::Unauthorized(format!("no identity {identity} takes this credential"));
        let found = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ?"), [identity], identity_row).known())?;
        let (i, project, _) = found.ok_or_else(denied)?;
        if i.kind != IdentityKind::Machine {
            return Err(denied());
        }
        if i.disabled_at.is_some() {
            return Err(Error::Forbidden(format!("identity {} is disabled: an admin of its project enables it again", i.name)));
        }
        if !self.maker_reaches(&i.created_by, &identity_needs(&i, &project))? {
            return Err(denied());
        }
        // Its lasting approval in an environment it reads ended (lasting.rs): no login until its
        // maker renews it. Why is the admins' (the login is public).
        if let Some(why) = self.lasting_lapsed("identity", &i.id, None)? {
            tracing::info!(identity = %i.id, "a login refused: {why}");
            return Err(Error::Forbidden(format!("identity {}'s lasting approval ended: its maker renews it", i.name)));
        }
        if let Some(list) = &i.allowed_ips
            && !crate::caller::ip_allowed(list, ip.as_deref())
        {
            return Err(Error::Forbidden(format!("identity {} doesn't log in from this address", i.name)));
        }
        let workloads = self.workloads.clone().ok_or_else(denied)?;
        let hours = self.floors()?.cap_hours(self.chain_for(&*workloads, &i.id, secret)?);
        let next = match workloads.redeem(secret, from_bootstrap, ip.as_deref(), hours)? {
            crate::Step::Live(next) => next,
            crate::Step::Reused { chain } => return Err(self.reused(&project, &i, &chain, ip)),
        };
        let now = self.db.now_ms()?;
        let mut caller = Caller::acting(format!("identity:{}", i.id), std::sync::Arc::new(crate::access::Everything));
        caller.ip = ip;
        let (what, step) = if from_bootstrap { ("exchanged a bootstrap token", "identity.bootstrap.exchange") } else { ("replaced its machine credential", "identity.machine.refresh") };
        self.db.write(|c| {
            // Its place is held until the new credential ends (`CHAINS_MAX`).
            c.execute("UPDATE machine_chains SET live_until = ? WHERE chain = ? AND identity = ? AND (live_until IS NULL OR live_until < ?)", params![next.expires_at, next.chain, i.id, next.expires_at])?;
            audit::record(c, self.keys()?, &project, &caller, step, None, None, &[], &format!("machine {} {what} for identity {}", next.chain, i.name), now)
        })?;
        let refresh_at = next.issued_at + (next.expires_at - next.issued_at) / 2;
        Ok(MachineSecret { identity: i.id, chain: next.chain, secret: next.secret, expires_at: next.expires_at, refresh_at: Some(refresh_at) })
    }

    /// The hours a machine credential of `secret`'s chain lives, when that chain is `identity`'s.
    fn chain_for(&self, workloads: &dyn crate::Workloads, identity: &str, secret: &str) -> Result<u32> {
        let denied = || Error::Unauthorized(format!("no identity {identity} takes this credential"));
        let chain = workloads.chain_of(secret)?.ok_or_else(denied)?;
        let hours: Option<i64> = self.db.read(|c| c.query_row("SELECT hours FROM machine_chains WHERE chain = ? AND identity = ?", [&chain, identity], |r| r.get(0)).optional())?;
        hours.and_then(|h| u32::try_from(h).ok()).ok_or_else(denied)
    }

    /// A spent bootstrap token or machine credential came back (roll-access revoked its chain):
    /// the audit log says so, and the caller gets a 401.
    fn reused(&self, project: &str, i: &Identity, chain: &str, ip: Option<String>) -> Error {
        let mut caller = Caller::acting(format!("identity:{}", i.id), std::sync::Arc::new(crate::access::Everything));
        caller.ip = ip;
        let summary = format!("a spent bootstrap token or machine credential of machine {chain} was used again: every credential of the machine is revoked");
        if let Err(e) = self.db.now_ms().map_err(Error::from).and_then(|now| self.db.write(|c| audit::record(c, self.keys()?, project, &caller, "identity.machine.reused", None, None, &[], &summary, now))) {
            tracing::warn!(identity = %i.id, chain = %chain, "auditing a reused machine credential failed: {e}");
        }
        Error::Unauthorized("this was already used, so every credential of this machine is revoked: the machine needs a new bootstrap token".into())
    }

    /// Revoke every machine chain of these identities (deleted, disabled, cut off).
    pub(crate) fn end_chains(&self, identities: &[&str], why: &str) {
        let Some(w) = &self.workloads else { return };
        for id in identities {
            let chains: Vec<String> = match self.db.read(|c| c.query("SELECT chain FROM machine_chains WHERE identity = ?", [id], |r| r.get(0))) {
                Ok(list) => list,
                Err(e) => {
                    tracing::warn!(identity = %id, "listing an identity's machines failed: {e}");
                    continue;
                }
            };
            for chain in chains {
                if let Err(e) = w.revoke_chain(&chain, why) {
                    tracing::warn!(identity = %id, chain = %chain, "revoking a machine's credentials failed: {e}");
                }
            }
        }
    }

    /// Whether `issuer` is roll's own (`<public URL>/v1/secrets/oidc`).
    fn is_rolls_issuer(&self, issuer: &str) -> bool {
        self.clouds.as_ref().is_some_and(|c| c.issuer.trim_end_matches('/') == issuer)
    }

    /// The identity a workload token came from, when it did: requests made with it are the
    /// identity's in the audit log.
    pub(crate) fn login_of(&self, grant: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| c.query_row("SELECT identity FROM identity_logins WHERE grant_id = ?", [grant], |r| r.get(0)).optional())?)
    }

    /// The sweeper: forget logins a day after they ended.
    pub(crate) fn sweep_identity_logins(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        let old = now - 86_400_000;
        // A signature is out of the ±SKEW_SECS window at most 2 × SKEW_SECS after it was taken.
        let stale = now - 2 * crate::aws_identity::SKEW_SECS * 1000;
        Ok(self.db.write(|c| {
            c.execute("DELETE FROM aws_logins WHERE at < ?", [stale])?;
            c.execute("DELETE FROM identity_logins WHERE expires_at < ?", [old])
        })?)
    }

}

impl Secrets {
    /// Whether identity `id`'s own rule, as it is now, allows `action` at `at`: none once it's
    /// deleted or disabled, or its project isn't `at`'s (an approval it gave counts only while
    /// this and its maker both say so, `Secrets::admin_now`).
    pub(crate) fn identity_allows(&self, id: &str, action: Action, at: &Scope<'_>) -> bool {
        let Ok(Some((i, project, _))) = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM identities WHERE id = ?"), [id], identity_row).optional()) else { return false };
        if i.disabled_at.is_some() || project != at.project {
            return false;
        }
        let rules = i.rules(&project);
        let grant = roll_auth::Grant { id: format!("identity:{id}").into(), name: i.name.as_str().into(), kind: roll_auth::GrantKind::Token, scope: std::sync::Arc::new(rules), user: None, ask_otherwise: false, consented: false };
        crate::access::Grants::allows(&crate::access::GrantGrants(grant, self.protected()), action, at)
    }
}

/// What an identity's login gives, as checks on its maker (`Secrets::maker_reaches`): each of its
/// actions in each of its environments and folders, every environment where it names none. A
/// gateway's identity opens that gateway's link, which is its project admin's.
fn identity_needs<'a>(i: &'a Identity, project: &'a str) -> Vec<(Action, Scope<'a>)> {
    if i.gateway.is_some() {
        return vec![(Action::Admin, Scope::whole(project))];
    }
    let envs: Vec<Option<&str>> = i.environments.as_ref().map_or(vec![None], |e| e.iter().map(|x| Some(x.as_str())).collect());
    let paths: Vec<Option<&str>> = i.paths.as_ref().map_or(vec![None], |p| p.iter().map(|x| Some(x.as_str())).collect());
    let mut out = Vec::new();
    for a in &i.actions {
        for env in &envs {
            for path in &paths {
                out.push((*a, Scope { project, env: *env, path: *path, whole: env.is_none(), key: None, by_key: false, takes: Default::default() }));
            }
        }
    }
    // Signing under its CAs: `write` where it signs, as making it asked.
    if i.sign_cas.is_some() {
        out.extend(envs.iter().map(|env| (Action::Write, Scope { project, env: *env, path: None, whole: env.is_none(), key: None, by_key: false, takes: Default::default() })));
    }
    out
}
