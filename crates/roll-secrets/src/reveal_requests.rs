//! Approved reveals (docs/secrets.md, "Approved reveals"), as Vault's control groups: a protected
//! environment whose protection says `reveal_approval` makes each reveal a person makes there wait
//! on another person's approval. The person opens a reveal request naming a folder and its keys
//! (or every key in it and below), someone who may approve the environment's changes approves it,
//! and the person's next call that reveals any of them uses it up: one call, within
//! [`USE_MS`] of the approval.
//!
//! A registration that reads the environment as its maker later (a sync, a bound reference, a
//! workload identity's rule, hosts a key is sent to, a share with another project, a gateway) is
//! lasting access, which a look never pays for: it waits on a request of its own kind
//! (`kind: "lasting"`), naming that one registration ([`Lasting`]) and bound to it by a digest
//! computed the same way when it's opened and when the registration is made
//! ([`Caller::need_lasting`]). Neither kind ever stands in for the other.
//!
//! Who waits: a person, through their session, an admin account's session, or a token of theirs
//! (one they made, `roll login`'s connection), as step-up's maker rules count a person's token as
//! them. Never a machine, which can't wait on anyone: roll's runtimes (roll apps' injection,
//! previews), syncs and what else runs as its maker, a workload identity's login (`roll run` in CI),
//! a token made with no person behind it, and the deployment's own operator token, which is how
//! the deployment's operator turns the protection off anyway. An approval is used only by the
//! credential that asked for it: one asked from a session by that person's sessions, one asked by a
//! token by that token alone. Never by a call through roll's MCP server, whatever session or token
//! it rides: an approval lets a person look, not their agent ([`mcp_refusal`]).
//!
//! The gate ([`RevealGate`]) rides on the caller ([`Caller::reveal_gate`]): [`Caller::need`] asks
//! it of every reveal at an environment (a folder, a key, the whole environment), and the resolver
//! of every value it hands out (`read.rs`, `Resolver::entry`), so a value reached through an
//! import, a base or a reference from an environment that asks is gated where it lives.

use crate::access::{Action, Caller, Scope};
use crate::envs::{self, EnvRow};
use crate::{Error, Result, Secrets, audit, from_json, json, names};
use code_sql::{Conn, Db, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reveal_requests (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    keys TEXT,
    reason TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    person TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    state TEXT NOT NULL,
    decided_by TEXT,
    decided_at INTEGER,
    note TEXT,
    used_at INTEGER
);
CREATE INDEX IF NOT EXISTS reveal_requests_env ON reveal_requests (env_id, created_at);
CREATE INDEX IF NOT EXISTS reveal_requests_person ON reveal_requests (env_id, person, state);
";

/// How long a request waits for a decision: a day.
pub const OPEN_MS: i64 = 24 * 3_600_000;
/// How long an approval waits for its one use: an hour. A lasting approval a change request holds
/// for its author ([`RevealGate::hold_in`]) waits for that request instead, up to [`HOLD_MS`].
pub const USE_MS: i64 = 3_600_000;
/// How long a held lasting approval waits for its change request, from when it was approved: 14
/// days. Past that, applying the request refuses it (`author_lasting_approval_required`).
pub const HOLD_MS: i64 = 14 * 24 * 3_600_000;
/// A lasting approval is held (`held_by`) while the change request holding it can still be
/// applied: open or approved. Closing, rejecting it or its going stale lets go of it with no
/// write here; reopening a rejected one lets go of it for good (`requests::reopen_request`):
/// a hold is made only when the request is opened, by its author's own write.
const HELD: &str = "(reveal_requests.held_by IS NOT NULL AND EXISTS (SELECT 1 FROM requests q WHERE q.id = reveal_requests.held_by AND q.state IN ('open', 'approved')))";
/// The most keys one request names.
const KEYS_MAX: usize = 100;
/// The most requests one person has waiting in one environment.
const OPEN_MAX: i64 = 10;
/// The longest reason.
const REASON_MAX: usize = 500;
/// The most folders a lasting request names, and the longest name or destination it says (a
/// longer one is shown shortened, and bound whole by [`Lasting::bound`]).
const LASTING_PATHS_MAX: usize = 50;
const LASTING_TEXT_MAX: usize = 300;
/// The longest of a [`Trust`]'s texts, and the most claims or addresses it names.
const TRUST_TEXT_MAX: usize = 512;
const TRUST_LIST_MAX: usize = 50;

/// Whether a request for folder `req_path` (its `req_keys`, or with none every key in it and in the
/// folders under it) covers revealing `key` of folder `path` (`None`: the folder as a whole;
/// `path` `None`: the whole environment).
pub(crate) fn covers(req_path: &str, req_keys: Option<&[String]>, path: Option<&str>, key: Option<&str>) -> bool {
    let under = |p: &str| req_path == "/" || p == req_path || p.starts_with(&format!("{req_path}/"));
    match (req_keys, path, key) {
        (None, None, _) => req_path == "/",
        (None, Some(p), _) => under(p),
        (Some(keys), Some(p), Some(k)) => p == req_path && keys.iter().any(|x| x == k),
        (Some(_), _, _) => false,
    }
}

/// How narrow a request is, for using the narrowest of several that cover one reveal first: named
/// keys before a folder, a deeper folder before a shallower one.
fn breadth(path: &str, keys: Option<&[String]>) -> (u8, std::cmp::Reverse<usize>) {
    (keys.is_none() as u8, std::cmp::Reverse(path.split('/').filter(|s| !s.is_empty()).count()))
}

/// The registrations a lasting-access approval is for (docs/secrets.md, "Approved reveals"). A
/// `bootstrap` (one more machine logs in as a workload identity) and a `promote` (a gated
/// environment's values copied into another) are made once; a `backup` schedule is the project's;
/// a `preview` is one of roll previews' rules that a trusted preview reads the environment by
/// (`crate::lasting::PreviewRead`); a `value-reference` (a value's `${env.KEY}` into it) and an
/// `import` (a folder importing one of its folders) let another environment's readers read it, and
/// a `base` (a trusted ephemeral environment on it) lets that one's readers read all of it
/// (`crate::gated_links`).
pub const REGISTRATIONS: &[&str] = &["sync", "identity", "reference", "hosts", "export", "gateway", "bootstrap", "backup", "promote", "preview", "value-reference", "import", "base"];

/// Who may log in as a workload identity (an identity's lasting access, a bootstrap token's): its
/// kind and what a login must show, as the identity holds them. Public parts only: the pinned keys
/// by a digest, never a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    /// `oidc`, `aws` or `machine`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub issuer: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub audience: String,
    /// `sub` (`*` for any run of characters), an AWS role's ARN.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub claims: std::collections::BTreeMap<String, String>,
    /// SHA-256 (hex) of the issuer keys it pins; absent: fetched from the issuer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
    /// The client addresses (CIDRs) a login works from; absent: any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_ips: Option<Vec<String>>,
}

impl Trust {
    /// An identity's, from its row: `jwks` its pinned keys as stored.
    pub(crate) fn of(kind: &str, issuer: &str, audience: &str, subject: &str, claims: &std::collections::BTreeMap<String, String>, jwks: Option<&str>, allowed_ips: Option<&[String]>) -> Trust {
        let keys = jwks.map(|d| hex_sha256(&[b"roll-lasting-jwks-v1", d.trim().as_bytes()]));
        let mut ips = allowed_ips.map(<[String]>::to_vec);
        if let Some(i) = &mut ips {
            i.sort();
            i.dedup();
        }
        Trust { kind: kind.into(), issuer: issuer.into(), audience: audience.into(), subject: subject.into(), claims: claims.clone(), keys, allowed_ips: ips }
    }

    /// Who it lets log in, in roll's words.
    pub fn what(&self) -> String {
        let from = self.allowed_ips.as_ref().map_or_else(String::new, |i| format!(", from {}", i.join(", ")));
        match self.kind.as_str() {
            "aws" => format!("AWS {}{from}", self.subject),
            "machine" => format!("machines with the bootstrap tokens made for it{from}"),
            _ => {
                let claims = if self.claims.is_empty() { String::new() } else { format!(", {}", self.claims.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")) };
                let keys = self.keys.as_ref().map_or_else(String::new, |k| format!(", pinned keys {}", &k[..k.len().min(12)]));
                format!("tokens from {} for {} with subject {}{claims}{keys}{from}", self.issuer, self.audience, self.subject)
            }
        }
    }

    fn checked(&self) -> Result<()> {
        let bad = || Error::BadRequest("lasting.trust: send it as roll's refusal gave it".into());
        if !["oidc", "aws", "machine"].contains(&self.kind.as_str()) {
            return Err(bad());
        }
        let texts = [&self.issuer, &self.audience, &self.subject].into_iter().chain(self.claims.iter().flat_map(|(k, v)| [k, v])).chain(self.allowed_ips.iter().flatten());
        if self.claims.len() > TRUST_LIST_MAX || self.allowed_ips.as_ref().is_some_and(|i| i.len() > TRUST_LIST_MAX) {
            return Err(bad());
        }
        for t in texts {
            if t.chars().count() > TRUST_TEXT_MAX || t.chars().any(char::is_control) {
                return Err(bad());
            }
        }
        if self.keys.as_ref().is_some_and(|k| !is_digest(k)) {
            return Err(bad());
        }
        Ok(())
    }
}

/// Lowercase hex SHA-256 of `parts`, each ended by a NUL.
fn hex_sha256(parts: &[&[u8]]) -> String {
    use roll_crypto::sha2::Digest as _;
    let mut h = roll_crypto::sha2::Sha256::new();
    for p in parts {
        h.update(p);
        h.update(b"\0");
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn is_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `s` cut to `max` characters, ending in `…` when it was longer.
fn shortened(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// What a lasting-access approval is for: one registration that reads `environment` as its maker
/// until it's removed. Names and places only, never a credential: a refusal hands it to the person,
/// who opens a `lasting` reveal request with it as it is; the approver sees [`Lasting::what`]; and
/// the registration, made again, must build the same one ([`Lasting::digest`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lasting {
    /// One of [`REGISTRATIONS`].
    pub registration: String,
    /// Which one: a sync's kind, an identity's name, the resource a reference is bound to, a
    /// gateway's name, a key (hosts), the folder (a share).
    pub name: String,
    pub environment: String,
    /// The folders it reads, sorted.
    pub paths: Vec<String>,
    /// Only these keys of them; absent: every key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// Where the values go or what it may do: a sync's target, the hosts, the projects shared with,
    /// an identity's actions, a reference's reader.
    pub to: String,
    /// Who may log in as it: an identity's, a bootstrap token's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<Trust>,
    /// A digest (hex) of what the definition holds beyond what's shown: a sync's whole target (it's
    /// shown by host) and a backup's recipient key, keyed by the deployment ([`Lasting::binding`]),
    /// and a name or destination too long to show whole. Bound by the digest like every other
    /// field, so the approval is for exactly that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound: Option<String>,
}

impl Lasting {
    pub(crate) fn new(registration: &str, name: impl Into<String>, environment: &str, paths: impl IntoIterator<Item = String>, keys: Option<Vec<String>>, to: impl Into<String>) -> Lasting {
        let mut paths: Vec<String> = paths.into_iter().collect();
        paths.sort();
        paths.dedup();
        let keys = keys.map(|mut k| {
            k.sort();
            k.dedup();
            k
        });
        let (name, to): (String, String) = (name.into(), to.into());
        let mut l = Lasting { registration: registration.into(), name: shortened(&name, LASTING_TEXT_MAX), environment: environment.into(), paths, keys, to: shortened(&to, LASTING_TEXT_MAX), trust: None, bound: None };
        // Too long to show whole: shown shortened, bound whole. A name and a destination are
        // names and places (never a credential), so a plain digest of them gives nothing away.
        if l.name != name || l.to != to {
            l.bound = Some(hex_sha256(&[b"roll-lasting-bound-v1", b"", format!("{name}\0{to}").as_bytes()]));
        }
        l
    }

    /// This, also bound to `part` (never shown: [`Lasting::bound`]), by a digest keyed by the
    /// deployment ([`crate::Keyring::lasting_mac`]): `part` can hold a credential (a sync's target,
    /// a webhook's token in its URL), which a plain digest would let anyone holding the definition
    /// guess offline. A request opened before binding was keyed (or before a deployment key's
    /// rotation) names another digest, so it pays for nothing: the refusal carries the definition
    /// to ask again with.
    pub(crate) fn binding(mut self, keys: &crate::Keyring, part: &str) -> Lasting {
        let before = self.bound.take().unwrap_or_default();
        self.bound = Some(keys.lasting_mac(&[b"roll-lasting-bound-v2", before.as_bytes(), part.as_bytes()]));
        self
    }

    /// This, with who may log in as it.
    pub(crate) fn trusting(mut self, trust: Trust) -> Lasting {
        self.trust = Some(trust);
        self
    }

    /// What it is, for whoever approves it: roll's words, made from the definition alone.
    pub fn what(&self) -> String {
        let at = format!("{}:{}", self.environment, self.paths.join(", "));
        let keys = self.keys.as_ref().map_or_else(String::new, |k| format!(" ({})", k.join(", ")));
        match self.registration.as_str() {
            "sync" => format!("a {} sync pushes {at}{keys} to {} until it's removed", self.name, self.to),
            "identity" => {
                let who = self.trust.as_ref().map_or_else(String::new, |t| format!(", logged in as by {}", t.what()));
                format!("workload identity {} may {} {at}{keys} until it's removed{who}", self.name, self.to)
            }
            "bootstrap" => {
                let who = self.trust.as_ref().and_then(|t| t.allowed_ips.as_ref()).map_or_else(String::new, |i| format!(" from {}", i.join(", ")));
                format!("one more machine{who} logs in as workload identity {} ({}) and reads {at}{keys} as it until its credentials end", self.name, self.to)
            }
            "backup" => format!("scheduled backups seal every value of {} to {} until they're stopped", self.environment, self.to),
            "promote" => format!("{at}{keys} is copied into {} once, where it stays", self.to),
            "reference" => format!("{} reads {at}{keys} as you at every use until it's removed", self.to),
            "hosts" => format!("{} in {at} goes to {} through placeholders until it's unbound", self.name, self.to),
            "export" => format!("{at} is shared with {} until it's unshared", self.to),
            "gateway" => format!("gateway {} relays {}'s credentials as you until it's removed", self.name, self.environment),
            "preview" => format!("{} reads {at}{keys} by its rule {} until it's turned off", self.to, self.name),
            "value-reference" => format!("{} in {} references {at}{keys}: everyone who reads {} reads it until the reference is removed", self.name, self.to, self.to),
            "import" => format!("{} imports {at}: everyone who reads {} reads it until the import is removed", self.to, self.to),
            "base" => format!("{} is a trusted ephemeral environment on {}: everyone who reads it reads every value of {} until it's deleted", self.name, self.environment, self.environment),
            other => format!("{other} {} reads {at}{keys} for {} until it's removed", self.name, self.to),
        }
    }

    /// The digest that binds an approval to this definition in `project`: the same at open and at
    /// use, over the definition as JSON (its fields in their fixed order).
    pub(crate) fn digest(&self, project: &str) -> String {
        use roll_crypto::sha2::Digest as _;
        let mut h = roll_crypto::sha2::Sha256::new();
        h.update(b"roll-lasting-v1\0");
        h.update(project.as_bytes());
        h.update(b"\0");
        h.update(json(self).as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// One a person sent to open a request with, checked as a registration would build it.
    fn checked(&self, slug: &str) -> Result<()> {
        if !REGISTRATIONS.contains(&self.registration.as_str()) {
            return Err(Error::BadRequest(format!("lasting.registration is one of {}", REGISTRATIONS.join(", "))));
        }
        if self.environment != slug {
            return Err(Error::BadRequest(format!("lasting.environment is {slug}: a lasting request is opened in the environment it reads")));
        }
        if self.paths.is_empty() || self.paths.len() > LASTING_PATHS_MAX {
            return Err(Error::BadRequest(format!("lasting.paths names 1–{LASTING_PATHS_MAX} folders")));
        }
        for p in &self.paths {
            if names::path(p)? != *p {
                return Err(Error::BadRequest(format!("lasting.paths: {p} isn't a folder as roll writes it")));
            }
        }
        let mut sorted = self.paths.clone();
        sorted.sort();
        sorted.dedup();
        if sorted != self.paths {
            return Err(Error::BadRequest("lasting.paths is sorted, each once: send it as roll's refusal gave it".into()));
        }
        if let Some(keys) = &self.keys {
            if keys.is_empty() || keys.len() > KEYS_MAX {
                return Err(Error::BadRequest(format!("lasting.keys names 1–{KEYS_MAX} keys")));
            }
            keys.iter().try_for_each(|k| names::key(k))?;
        }
        for (field, v) in [("name", &self.name), ("to", &self.to)] {
            if v.chars().count() > LASTING_TEXT_MAX || v.chars().any(char::is_control) {
                return Err(Error::BadRequest(format!("lasting.{field} is at most {LASTING_TEXT_MAX} characters: send it as roll's refusal gave it")));
            }
        }
        if let Some(t) = &self.trust {
            t.checked()?;
        }
        if self.bound.as_ref().is_some_and(|b| !is_digest(b)) {
            return Err(Error::BadRequest("lasting.bound is a digest: send it as roll's refusal gave it".into()));
        }
        Ok(())
    }

    /// The one folder its request is decided at: the deepest one holding all its folders.
    pub(crate) fn folder(&self) -> String {
        let split = |p: &str| p.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
        let mut common = self.paths.first().map(|p| split(p)).unwrap_or_default();
        for p in self.paths.iter().skip(1) {
            let s = split(p);
            let n = common.iter().zip(&s).take_while(|(a, b)| a == b).count();
            common.truncate(n);
        }
        format!("/{}", common.join("/"))
    }
}

/// An approved (or, this call, used) look request of the gate's person and credential, loaded
/// once per call and environment.
struct Approved {
    id: String,
    path: String,
    keys: Option<Vec<String>>,
    /// Who approved it: it's used only while they still could ([`crate::stand::Stand::approver_stands`]).
    by: String,
    /// Marked used by this call, or by another one (it lost the race), or its approver no longer
    /// stands.
    spent: bool,
}

/// A person's approved reveals, asked by [`Caller::need`] and the resolver for every reveal they
/// make (one per request). Which environments ask, and each one's approvals, are read once per
/// call; an approval is used by the one call that marks it, never cached across calls.
pub struct RevealGate {
    db: Db,
    keys: Option<Arc<crate::Keyring>>,
    /// Whether an approval's approver still stands, asked at each use.
    stand: crate::stand::Stand,
    person: String,
    /// The credential that asks: the person (any session of theirs) or `token:<id>`. Only
    /// requests it opened count.
    credential: String,
    /// `(project, environment)` → its id when it asks for approved reveals.
    gated: Mutex<HashMap<(String, String), Option<String>>>,
    /// Each gated environment's approvals for this call, narrowest first.
    approved: Mutex<HashMap<String, Vec<Approved>>>,
    /// The requests this call used: each counts for the rest of the call (a reveal is checked at
    /// the route and again per value), and for nothing after it.
    used: Mutex<Vec<String>>,
    /// By project, this person's approved lasting requests looked up before a write that may spend
    /// one ([`RevealGate::prime_lasting`]), each with whether its approver still stands: the write
    /// spends only one that does, never asking roll access or the workspace inside it.
    standing: Mutex<HashMap<String, HashMap<String, bool>>>,
}

/// The most approved lasting requests of one person [`RevealGate::prime_lasting`] asks about.
const PRIMED_MAX: i64 = 50;

impl std::fmt::Debug for RevealGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealGate").field("person", &self.person).field("credential", &self.credential).finish_non_exhaustive()
    }
}

/// Why a call through roll's MCP server is refused where `env` asks for approved reveals: it never
/// uses an approval, whose credential it rides (the person's session, a token of theirs), so the
/// person does `what` themselves.
fn mcp_refusal(what: &str, env: &str) -> Error {
    Error::RevealApprovalRequired(format!(
        "{what} needs another person's approval ({env}'s protection asks for approved reveals), and a call through roll's MCP server never uses one: tell the user; they ask for it themselves, in the dashboard or with `roll secrets reveal-requests open` from their own terminal, and do it there"
    ))
}

/// What a reveal at `path` (`None`: the whole environment) of `key` (`None`: the folder) is, said
/// in a refusal.
fn what(path: Option<&str>, key: Option<&str>) -> String {
    match (path, key) {
        (Some(p), Some(k)) => format!("{k} in {p}"),
        (Some(p), None) => format!("the values of {p}"),
        (None, _) => "the whole environment".into(),
    }
}

/// Whether a gated reveal spends the approval that covers it, or only asks that one does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spend {
    /// Used up by this call (a reveal handing values out).
    Use,
    /// Only asked (a check before the call's last refusals, a plan that shows fingerprints).
    Ask,
}

impl RevealGate {
    /// The person whose reveals wait (`usr_…`).
    pub(crate) fn person(&self) -> &str {
        &self.person
    }

    /// The credential whose requests count ([`RevealGate::credential`]).
    pub(crate) fn credential(&self) -> &str {
        &self.credential
    }

    /// `env` of `project`'s id when it asks for approved reveals.
    fn gated(&self, project: &str, env: &str) -> Result<Option<String>> {
        let k = (project.to_string(), env.to_string());
        if let Some(found) = self.gated.lock().unwrap_or_else(|e| e.into_inner()).get(&k) {
            return Ok(found.clone());
        }
        let found: Option<String> = self.db.read(|c| {
            c.query_row(
                "SELECT id FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1",
                [project, env],
                |r| r.get(0),
            )
            .optional()
        })?;
        self.gated.lock().unwrap_or_else(|e| e.into_inner()).insert(k, found.clone());
        Ok(found)
    }

    /// Whether `env` of `project` asks for approved reveals.
    pub(crate) fn asks(&self, project: &str, env: &str) -> Result<bool> {
        Ok(self.gated(project, env)?.is_some())
    }

    /// Passes a reveal at `at`, using an approved request of this person's that covers it, or
    /// refuses it with 403 `reveal_approval_required` (naming no value). A whole-project reveal (a
    /// backup, a rule over every environment) is refused while any of its environments asks: no
    /// request covers a project.
    pub(crate) fn pass(&self, caller: &Caller, at: &Scope<'_>, spend: Spend) -> Result<()> {
        match at.env {
            Some(env) => self.pass_at(caller, at.project, env, at.path, at.key, spend),
            None if !at.whole => Ok(()),
            None => match self.first_gated(at.project)? {
                Some(slug) => Err(Error::RevealApprovalRequired(format!(
                    "this reveals over the whole project, and {slug} asks another person to approve each reveal: a reveal request covers one environment's folder, so do this with the deployment's operator token, or name the environments (leaving {slug} out)"
                ))),
                None => Ok(()),
            },
        }
    }

    /// A slug of `project`'s that asks for approved reveals, if any.
    fn first_gated(&self, project: &str) -> Result<Option<String>> {
        Ok(self.db.read(|c| {
            c.query_row("SELECT slug FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1 ORDER BY slug LIMIT 1", [project], |r| r.get(0)).optional()
        })?)
    }

    /// Whether a reveal of `key` of `path` in `env` passes now ([`RevealGate::pass_at`]): a refusal
    /// is `false`, anything else that failed an error.
    pub(crate) fn passes(&self, caller: &Caller, project: &str, env: &str, path: &str, key: &str) -> Result<bool> {
        match self.pass_at(caller, project, env, Some(path), Some(key), Spend::Use) {
            Ok(()) => Ok(true),
            Err(Error::RevealApprovalRequired(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// [`RevealGate::pass`] of `key` (or the folder) at `path` (or the whole environment) of `env`:
    /// the narrowest approval that covers it is used first, one this call used already before
    /// any.
    pub(crate) fn pass_at(&self, caller: &Caller, project: &str, env: &str, path: Option<&str>, key: Option<&str>, spend: Spend) -> Result<()> {
        let Some(env_id) = self.gated(project, env)? else { return Ok(()) };
        if caller.through_mcp_server() {
            return Err(mcp_refusal(&format!("revealing {} in {env}", what(path, key)), env));
        }
        let mut approved = self.approved.lock().unwrap_or_else(|e| e.into_inner());
        if !approved.contains_key(&env_id) {
            let now = self.db.now_ms()?;
            // (id, path, keys, state, decided_by)
            type Look = (String, String, Option<String>, String, Option<String>);
            let rows: Vec<Look> = self.db.read(|c| {
                c.query(
                    "SELECT id, path, keys, state, decided_by FROM reveal_requests WHERE env_id = ? AND person = ? AND requested_by = ? AND COALESCE(kind, 'look') = 'look' AND state IN ('approved', 'used') AND decided_at > ? ORDER BY decided_at",
                    params![env_id, self.person, self.credential, now - USE_MS],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })?;
            let used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            let mut rows: Vec<Approved> = rows
                .into_iter()
                // A used one counts only for the call that used it.
                .filter(|(id, _, _, state, _)| state == "approved" || used.contains(id))
                .map(|(id, path, keys, state, by)| Approved { spent: state == "used", id, path, keys: keys.map(|k| from_json(&k)), by: by.unwrap_or_default() })
                .collect();
            rows.sort_by_key(|r| breadth(&r.path, r.keys.as_deref()));
            approved.insert(env_id.clone(), rows);
        }
        let rows = approved.get_mut(&env_id).expect("loaded above");
        let covering = |r: &Approved| covers(&r.path, r.keys.as_deref(), path, key);
        {
            let used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            if rows.iter().any(|r| covering(r) && used.contains(&r.id)) {
                return Ok(());
            }
        }
        if spend == Spend::Ask && rows.iter().any(|r| covering(r) && !r.spent) {
            return Ok(());
        }
        let mut gone = None;
        if spend == Spend::Use {
            for r in rows.iter_mut().filter(|r| !r.spent && covering(r)) {
                // Counts as its approver is now: one who can no longer decide it is never spent.
                if !self.stand.approver_stands(project, env, &r.path, &r.by)? {
                    r.spent = true;
                    gone = Some((r.id.clone(), r.by.clone()));
                    continue;
                }
                let mac = self.keys.as_deref().ok_or_else(|| Error::Unavailable("roll secrets is sealed".into()))?;
                let named = r.keys.clone().unwrap_or_default();
                let now = self.db.now_ms()?;
                // Used once: whichever call marks it first has it.
                let won = self.db.write(|c| {
                    let n = c.execute("UPDATE reveal_requests SET state = 'used', used_at = ? WHERE id = ? AND state = 'approved'", params![now, r.id])?;
                    if n == 1 {
                        audit::record(c, mac, project, caller, "reveal_request.use", Some(env), Some(&r.path), &named, &format!("revealed under {}", r.id), now)?;
                    }
                    Ok::<_, Error>(n == 1)
                })?;
                r.spent = true;
                if won {
                    self.used.lock().unwrap_or_else(|e| e.into_inner()).push(r.id.clone());
                    return Ok(());
                }
            }
        }
        let what = what(path, key);
        let gone = gone.map(|(id, by)| format!("{by}, who approved {id}, can no longer approve reveals there, so it isn't used. ")).unwrap_or_default();
        Err(Error::RevealApprovalRequired(format!(
            "{gone}revealing {what} in {env} needs another person's approval first ({env}'s protection asks for approved reveals): ask for it (`roll secrets -e {env} reveal-requests open KEY…`, the dashboard, or POST /v1/secrets/projects/{project}/environments/{env}/reveal-requests {{path, keys, reason}}) and reveal once it's approved: an approval is good for one reveal, within an hour, from the session or token that asked"
        )))
    }

    /// Passes registration `l` (lasting access to its environment, docs/secrets.md "Approved
    /// reveals") where that environment asks for approved reveals, using an approved `lasting`
    /// request of this person's credential for exactly that definition; or refuses it with 403
    /// `lasting_approval_required`, carrying `l` to open one with. A look approval never pays for
    /// it. `l.environment` empty: every environment of the project that asks, each its own.
    /// Answers the approvals it used ([`crate::lasting::Lasted`]), for the registration's own write
    /// to record.
    pub(crate) fn lasting(&self, caller: &Caller, project: &str, l: &Lasting) -> Result<crate::lasting::Lasted> {
        self.lasting_spent(caller, project, l, Spend::Use)
    }

    /// [`RevealGate::lasting`] that only asks that an approval for `l` is there, using none: a plan
    /// that shows fingerprints of what the registration would do (a promote's).
    pub(crate) fn lasting_asked(&self, caller: &Caller, project: &str, l: &Lasting) -> Result<()> {
        self.lasting_spent(caller, project, l, Spend::Ask).map(crate::lasting::Lasted::not_kept)
    }

    fn lasting_spent(&self, caller: &Caller, project: &str, l: &Lasting, spend: Spend) -> Result<crate::lasting::Lasted> {
        if l.environment.is_empty() {
            let slugs: Vec<String> = self.db.read(|c| {
                c.query("SELECT slug FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1 ORDER BY slug", [project], |r| r.get(0))
            })?;
            let mut lasted = crate::lasting::Lasted::default();
            for slug in slugs {
                lasted.extend(self.lasting_spent(caller, project, &Lasting { environment: slug, ..l.clone() }, spend)?);
            }
            return Ok(lasted);
        }
        let Some(env_id) = self.gated(project, &l.environment)? else { return Ok(Default::default()) };
        if caller.through_mcp_server() {
            return Err(mcp_refusal(&format!("this registration ({})", l.what()), &l.environment));
        }
        let digest = l.digest(project);
        let now = self.db.now_ms()?;
        let rows: Vec<(String, String, String, Option<String>)> = self.db.read(|c| {
            c.query(
                &format!("SELECT id, state, path, decided_by FROM reveal_requests WHERE env_id = ? AND person = ? AND requested_by = ? AND kind = 'lasting' AND digest = ? AND state IN ('approved', 'used') AND decided_at > ? AND NOT {HELD} ORDER BY decided_at"),
                params![env_id, self.person, self.credential, digest, now - USE_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        if let Some((id, ..)) = rows.iter().find(|(id, ..)| self.used.lock().unwrap_or_else(|e| e.into_inner()).contains(id)) {
            return Ok(crate::lasting::Lasted::one(env_id, id.clone()));
        }
        let what = l.what();
        if spend == Spend::Ask {
            // Asked before the write that spends it: whose approvers stand is looked up here, and
            // the write spends only one of those.
            self.prime_lasting(project)?;
            let standing = self.standing.lock().unwrap_or_else(|e| e.into_inner());
            if rows.iter().any(|(id, state, ..)| state == "approved" && standing.get(project).is_some_and(|s| s.get(id) == Some(&true))) {
                return Ok(Default::default());
            }
            return Err(lasting_refusal(project, l));
        }
        for (id, _, path, by) in rows.iter().filter(|(_, state, ..)| state == "approved" && spend == Spend::Use) {
            // Counts as its approver is now: one who can no longer decide it is never spent.
            if !self.stand.approver_stands(project, &l.environment, path, by.as_deref().unwrap_or_default())? {
                continue;
            }
            let mac = self.keys.as_deref().ok_or_else(|| Error::Unavailable("roll secrets is sealed".into()))?;
            let won = self.db.write(|c| {
                let n = c.execute("UPDATE reveal_requests SET state = 'used', used_at = ? WHERE id = ? AND state = 'approved'", params![now, id])?;
                if n == 1 {
                    audit::record(c, mac, project, caller, "reveal_request.use", Some(&l.environment), Some(&l.folder()), l.keys.as_deref().unwrap_or_default(), &format!("lasting access under {id}: {what}"), now)?;
                }
                Ok::<_, Error>(n == 1)
            })?;
            if won {
                self.used.lock().unwrap_or_else(|e| e.into_inner()).push(id.clone());
                return Ok(crate::lasting::Lasted::one(env_id, id.clone()));
            }
        }
        Err(lasting_refusal(project, l))
    }

    /// Before a write that may spend one of this person's lasting approvals in `project`
    /// ([`RevealGate::lasting_held_in`]): which of their approved lasting requests' approvers can
    /// still decide them, looked up now, outside the write (roll access, the workspace), newest
    /// [`PRIMED_MAX`] (one approver looked up once). The write spends only one of those, through
    /// its compare-and-swap on `state = 'approved'`. Each approval's approver is asked once per
    /// call: the call's writes follow at once.
    pub(crate) fn prime_lasting(&self, project: &str) -> Result<()> {
        let now = self.db.now_ms()?;
        let rows: Vec<(String, String, String, Option<String>)> = self.db.read(|c| {
            c.query(
                "SELECT r.id, e.slug, r.path, r.decided_by FROM reveal_requests r JOIN environments e ON e.id = r.env_id
                 WHERE r.project_id = ? AND r.person = ? AND r.requested_by = ? AND r.kind = 'lasting' AND r.state = 'approved' AND r.decided_at > ? ORDER BY r.decided_at DESC LIMIT ?",
                params![project, self.person, self.credential, now - HOLD_MS, PRIMED_MAX],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        let known: std::collections::HashSet<String> = self.standing.lock().unwrap_or_else(|e| e.into_inner()).get(project).map(|m| m.keys().cloned().collect()).unwrap_or_default();
        let mut asked: HashMap<(String, String, String), bool> = HashMap::new();
        let mut standing = HashMap::new();
        for (id, slug, path, by) in rows.into_iter().filter(|(id, ..)| !known.contains(id)) {
            let key = (slug, path, by.unwrap_or_default());
            let stands = match asked.get(&key) {
                Some(s) => *s,
                None => {
                    let s = self.stand.approver_stands(project, &key.0, &key.1, &key.2)?;
                    asked.insert(key, s);
                    s
                }
            };
            standing.insert(id, stands);
        }
        self.standing.lock().unwrap_or_else(|e| e.into_inner()).entry(project.to_string()).or_default().extend(standing);
        Ok(())
    }

    /// [`RevealGate::lasting`] inside the write that makes registration `l` (`l.environment` one
    /// environment): its approval used there, so the registration and every approval it uses
    /// happen together or not at all (a promote's change, or the change request it opens). Only
    /// the database: the write may run it again. A tool call through roll's MCP server is refused
    /// where an approval would be spent, as [`RevealGate::lasting`] refuses it. Answers the
    /// approval it used, for the registration's own write to record (none where `l.environment`
    /// doesn't ask).
    pub(crate) fn lasting_in(&self, c: &Conn<'_>, caller: &Caller, project: &str, l: &Lasting, now: i64) -> Result<crate::lasting::Lasted> {
        self.lasting_held_in(c, caller, project, l, None, now)
    }

    /// [`RevealGate::lasting_in`] for an applied change request's author (`held`: the request):
    /// the approval the request holds for exactly `l` ([`RevealGate::hold_in`]) is used first,
    /// within [`HOLD_MS`] of its approval, else one of theirs that's free and within the hour, else
    /// 403 `author_lasting_approval_required`, naming the author: the applier can't ask for it.
    pub(crate) fn lasting_held_in(&self, c: &Conn<'_>, caller: &Caller, project: &str, l: &Lasting, held: Option<&str>, now: i64) -> Result<crate::lasting::Lasted> {
        let Some(env_id) = gated_in(c, project, &l.environment)? else { return Ok(Default::default()) };
        // An approval is the person's to spend, never their agent's: refused here as
        // [`RevealGate::lasting`] refuses it, whatever its callers checked first.
        if caller.through_mcp_server() {
            return Err(mcp_refusal(&format!("this registration ({})", l.what()), &l.environment));
        }
        let held_by = held.unwrap_or_default();
        let refusal = || match held {
            Some(request) => author_refusal(&self.person, request, l),
            None => lasting_refusal(project, l),
        };
        let found: Vec<(String, String, Option<String>, i64)> = c.query(
            &format!(
                "SELECT id, path, decided_by, CASE WHEN held_by = ? AND {HELD} THEN 1 ELSE 0 END FROM reveal_requests WHERE env_id = ? AND person = ? AND requested_by = ? AND kind = 'lasting' AND digest = ? AND state = 'approved'
                 AND ((held_by = ? AND {HELD} AND decided_at > ?) OR (NOT {HELD} AND decided_at > ?)) ORDER BY CASE WHEN held_by = ? THEN 0 ELSE 1 END, decided_at"
            ),
            params![held_by, env_id, self.person, self.credential, l.digest(project), held_by, now - HOLD_MS, now - USE_MS, held_by],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        // The first whose approver still stands: one who can no longer decide it is never spent.
        // Who stands was looked up before this write ([`RevealGate::prime_lasting`]): roll access
        // and the workspace are never asked inside it, so a write that runs again asks nothing
        // twice. It counts as its approver was then, moments ago, as an apply's author's rights
        // do. The one the request holds was asked just before the apply's write
        // (`Secrets::held_approvers_gone`, which marks the request stale).
        let mut id = None;
        {
            let standing = self.standing.lock().unwrap_or_else(|e| e.into_inner());
            let Some(standing) = standing.get(project) else {
                return Err(Error::Internal("a lasting approval would be spent in a write whose approvers weren't looked up first".into()));
            };
            for (candidate, _, _, held_here) in found {
                if held_here == 1 || standing.get(&candidate) == Some(&true) {
                    id = Some(candidate);
                    break;
                }
            }
        }
        let Some(id) = id else { return Err(refusal()) };
        let mac = self.keys.as_deref().ok_or_else(|| Error::Unavailable("roll secrets is sealed".into()))?;
        // Used here, exactly once: a write that marks none (another took it meanwhile) uses nothing.
        if c.execute("UPDATE reveal_requests SET state = 'used', used_at = ? WHERE id = ? AND state = 'approved'", params![now, id])? != 1 {
            return Err(refusal());
        }
        let made = if caller.made_by() == self.person { String::new() } else { format!(" for {}", self.person) };
        audit::record(c, mac, project, caller, "reveal_request.use", Some(&l.environment), Some(&l.folder()), l.keys.as_deref().unwrap_or_default(), &format!("lasting access under {id}{made}: {}", l.what()), now)?;
        Ok(crate::lasting::Lasted::one(env_id, id))
    }

    /// Change request `request`, being opened in this write by this gate's person, adds
    /// registration `l` (a link into an environment that asks): one of their approved lasting
    /// requests for exactly it, free and within the hour, is held for the request until it's
    /// applied (used then) or can't be any more (closed, rejected, stale: let go). The hour stops
    /// counting for it. None: 403 `lasting_approval_required`, carrying `l` to ask with. Two
    /// requests racing for one approval: one write wins, the other is retried and finds it held.
    /// Only the database: the write may run it again.
    pub(crate) fn hold_in(&self, c: &Conn<'_>, caller: &Caller, project: &str, l: &Lasting, request: &str, now: i64) -> Result<()> {
        let Some(env_id) = gated_in(c, project, &l.environment)? else { return Ok(()) };
        if caller.through_mcp_server() {
            return Err(mcp_refusal(&format!("this registration ({})", l.what()), &l.environment));
        }
        let id: Option<String> = c
            .query_row(
                &format!(
                    "SELECT id FROM reveal_requests WHERE env_id = ? AND person = ? AND requested_by = ? AND kind = 'lasting' AND digest = ? AND state = 'approved' AND decided_at > ? AND NOT {HELD} ORDER BY decided_at LIMIT 1"
                ),
                params![env_id, self.person, self.credential, l.digest(project), now - USE_MS],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else { return Err(lasting_refusal(project, l)) };
        c.execute("UPDATE reveal_requests SET held_by = ? WHERE id = ? AND state = 'approved'", params![request, id])?;
        Ok(())
    }
}

/// Every approval change request `request` holds goes back to unheld (a reopened request), in the
/// caller's write: free again within its hour, else expired.
pub(crate) fn let_go(c: &Conn<'_>, request: &str) -> Result<()> {
    c.execute("UPDATE reveal_requests SET held_by = NULL WHERE held_by = ? AND state = 'approved'", [request])?;
    Ok(())
}

/// `slug` of `project`'s id when it asks for approved reveals, read in the caller's transaction.
fn gated_in(c: &Conn<'_>, project: &str, slug: &str) -> Result<Option<String>> {
    Ok(c
        .query_row(
            "SELECT id FROM environments WHERE project_id = ? AND slug = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1",
            [project, slug],
            |r| r.get(0),
        )
        .optional()?)
}

/// 403 `author_lasting_approval_required`: applying change request `request` would add `l`, a link
/// its author `person` makes, and no approval of theirs for it is held or free. Only the author can
/// ask for one, so it carries nothing to ask with.
fn author_refusal(person: &str, request: &str, l: &Lasting) -> Error {
    Error::AuthorLastingApprovalRequired(format!(
        "{request} adds a link that's its author's lasting access ({}), and {person}, who opened it, holds no approval for it now: they ask for one (a lasting reveal request in {}) and open the request again; applying it never uses yours",
        l.what(),
        l.environment
    ))
}

/// 403 `lasting_approval_required` for registration `l`, carrying it to open a request with.
fn lasting_refusal(project: &str, l: &Lasting) -> Error {
    let (what, env) = (l.what(), &l.environment);
    Error::LastingApprovalRequired(
        format!(
            "{what}: that's lasting access to {env}, whose protection asks for approved reveals, so it needs another person's approval for exactly this first (a look approval never pays for it): ask for it (POST /v1/secrets/projects/{project}/environments/{env}/reveal-requests {{\"kind\": \"lasting\", \"lasting\": <this answer's lasting>, \"reason\"}}, `roll secrets -e {env} reveal-requests open --lasting '<it>'`, or the dashboard) and make it again once it's approved: an approval is good for this one, once, within an hour, from the session or token that asked"
        ),
        Box::new(LastingAsk { project: project.to_string(), lasting: l.clone() }),
    )
}

/// What a `lasting_approval_required` refusal hands back: the registration as it is (sent back
/// whole as a request's `lasting`) and the project whose environment asks, which another product's
/// refusal doesn't say by its path.
#[derive(Debug, Clone)]
pub struct LastingAsk {
    pub project: String,
    pub lasting: Lasting,
}

impl LastingAsk {
    /// The refusal's fields: `lasting` and `project`.
    pub fn fields(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        m.insert("lasting".into(), serde_json::to_value(&self.lasting).unwrap_or_default());
        m.insert("project".into(), serde_json::Value::String(self.project.clone()));
        m
    }
}

/// Asking to reveal (`POST …/reveal-requests`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRevealRequest {
    /// `look` (the default: one reveal call) or `lasting` (one registration, `lasting`).
    #[serde(default)]
    pub kind: Option<String>,
    /// The folder (`/` by default); a look's only.
    #[serde(default)]
    pub path: Option<String>,
    /// The keys; absent: every key in the folder and the folders under it. A look's only.
    #[serde(default)]
    pub keys: Option<Vec<String>>,
    /// The registration a lasting request is for, as roll's `lasting_approval_required` gave it.
    #[serde(default)]
    pub lasting: Option<Lasting>,
    /// Why, for whoever approves it.
    pub reason: String,
}

/// Approving or denying one (`POST …/reveal-requests/{id}/approve|deny`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    #[serde(default)]
    pub note: Option<String>,
}

/// A reveal request as the API shows it: names, never a value.
#[derive(Debug, Serialize)]
pub struct RevealRequest {
    pub id: String,
    /// `look` (one reveal call) or `lasting` (one registration).
    pub kind: &'static str,
    pub environment: String,
    pub path: String,
    /// Absent: every key in the folder and under it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// A lasting request's registration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lasting: Option<Lasting>,
    /// What it lets happen, in roll's words.
    pub what: String,
    pub reason: String,
    /// Who asked, and the only credential that uses it: the person (any session of theirs) or the
    /// token (`token:<id>`) that asked.
    pub by: String,
    /// The person it's for (`usr_…`): their reveals use it.
    pub person: String,
    /// `open`, `approved`, `denied`, `used`, `expired` or `withdrawn` (an approval taken back
    /// before it was used).
    pub state: String,
    pub created_at: i64,
    /// Until when it waits: for a decision while `open`, for its use once `approved` (a held one:
    /// the hold's end, [`HOLD_MS`] after its approval).
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_at: Option<i64>,
    /// A lasting approval held for its person's change request (`req_…`) that adds the link it's
    /// for: used when that's applied, whenever that is, and by nothing else meanwhile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// The caller asked for it (they never decide it).
    pub yours: bool,
    /// The caller may approve or deny it now, as `…/approve` decides.
    pub may_decide: bool,
    /// The caller may withdraw its approval now (`…/withdraw`): approved, unused, and theirs to decide.
    pub may_withdraw: bool,
}

struct Row {
    id: String,
    lasting: Option<Lasting>,
    path: String,
    keys: Option<Vec<String>>,
    reason: String,
    by: String,
    person: String,
    created_at: i64,
    expires_at: i64,
    state: String,
    decided_by: Option<String>,
    decided_at: Option<i64>,
    note: Option<String>,
    used_at: Option<i64>,
    held_by: Option<String>,
}

/// `held_by` only while the change request holding it can still be applied ([`HELD`]).
fn columns() -> String {
    format!("id, path, keys, reason, requested_by, person, created_at, expires_at, state, decided_by, decided_at, note, used_at, lasting, CASE WHEN {HELD} THEN held_by END")
}

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        lasting: r.get::<_, Option<String>>(13)?.and_then(|l| serde_json::from_str(&l).ok()),
        path: r.get(1)?,
        keys: r.get::<_, Option<String>>(2)?.map(|k| from_json(&k)),
        reason: r.get(3)?,
        by: r.get(4)?,
        person: r.get(5)?,
        created_at: r.get(6)?,
        expires_at: r.get(7)?,
        state: r.get(8)?,
        decided_by: r.get(9)?,
        decided_at: r.get(10)?,
        note: r.get(11)?,
        used_at: r.get(12)?,
        held_by: r.get(14)?,
    })
}

impl Row {
    /// Its state now: an open one past its day, or an approval past its hour, is `expired`.
    fn state(&self, now: i64) -> &str {
        match self.state.as_str() {
            "open" if self.expires_at <= now => "expired",
            "approved" if self.decided_at.is_some_and(|d| d + if self.held_by.is_some() { HOLD_MS } else { USE_MS } <= now) => "expired",
            s => s,
        }
    }

    fn what(&self) -> String {
        if let Some(l) = &self.lasting {
            return l.what();
        }
        match &self.keys {
            Some(k) => format!("{} in {}", k.join(", "), self.path),
            None if self.path == "/" => "every key".into(),
            None => format!("every key in {}", self.path),
        }
    }
}

fn load(c: &Conn<'_>, env: &EnvRow, id: &str) -> Result<Row> {
    c.query_row(&format!("SELECT {} FROM reveal_requests WHERE id = ? AND env_id = ?", columns()), [id, &env.id], row).optional()?.ok_or_else(|| Error::NotFound(format!("no reveal request {id}")))
}

impl Secrets {
    /// The gate a person's reveals pass ([`Caller::with_reveal_gate`]): `credential` is the person
    /// for any session of theirs, or `token:<id>` for a token of theirs.
    pub(crate) fn reveal_gate(&self, person: &str, credential: &str) -> Arc<RevealGate> {
        Arc::new(RevealGate { db: self.db.clone(), keys: self.gate_keys.clone(), stand: self.stand.clone(), person: person.to_string(), credential: credential.to_string(), gated: Default::default(), approved: Default::default(), used: Default::default(), standing: Default::default() })
    }

    /// `r` as `caller` sees it, with what they may do with it.
    fn reveal_view(&self, env: &EnvRow, r: Row, deciders: &Deciders, caller: &Caller, now: i64) -> RevealRequest {
        let yours = r.person == deciders.me;
        let state = r.state(now).to_string();
        let may_decide = !yours && state == "open" && deciders.may(self, env, &r.path, caller);
        let may_withdraw = !yours && state == "approved" && deciders.may(self, env, &r.path, caller);
        let expires_at = match (state.as_str(), r.decided_at) {
            // Held for a change request: until the hold ends, whenever the request is applied.
            ("approved", Some(d)) | ("expired", Some(d)) if r.held_by.is_some() => d + HOLD_MS,
            ("approved", Some(d)) | ("expired", Some(d)) => d + USE_MS,
            _ => r.expires_at,
        };
        let what = r.what();
        RevealRequest {
            id: r.id,
            kind: if r.lasting.is_some() { "lasting" } else { "look" },
            environment: env.slug.clone(),
            path: r.path,
            keys: r.keys,
            lasting: r.lasting,
            what,
            reason: r.reason,
            by: r.by,
            person: r.person,
            state,
            created_at: r.created_at,
            expires_at,
            decided_by: r.decided_by,
            decided_at: r.decided_at,
            note: r.note,
            used_at: r.used_at,
            held_by: r.held_by,
            yours,
            may_decide,
            may_withdraw,
        }
    }

    /// Ask another person to approve revealing `n.keys` (or every key) of folder `n.path` in
    /// `slug` once (`look`), or one registration's lasting access there (`lasting`): `slug` must
    /// ask for approved reveals. Only a person's reveals wait, and only on what they may do
    /// already: an approval never widens it. Who may approve is mailed, as for a change request.
    pub fn open_reveal_request(&self, project: &str, slug: &str, n: NewRevealRequest, caller: &Caller) -> Result<RevealRequest> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let Some(gate) = caller.reveal_gate() else {
            return Err(Error::BadRequest(format!("{} reveals without waiting on anyone: only a person's reveals (their session, or a token of theirs) wait on an approval", caller.principal)));
        };
        let (person, by) = (gate.person().to_string(), gate.credential().to_string());
        let lasting = match (n.kind.as_deref().unwrap_or("look"), n.lasting) {
            ("look", None) => None,
            ("lasting", Some(l)) if n.path.is_none() && n.keys.is_none() => {
                l.checked(slug)?;
                Some(l)
            }
            ("lasting", _) => return Err(Error::BadRequest("a lasting request names its registration in lasting (as roll's lasting_approval_required gave it), and no path or keys".into())),
            ("look", Some(_)) => return Err(Error::BadRequest("lasting is a lasting request's (\"kind\": \"lasting\")".into())),
            _ => return Err(Error::BadRequest("kind is look or lasting".into())),
        };
        let (path, keys) = match &lasting {
            Some(l) => (l.folder(), l.keys.clone()),
            None => {
                let path = names::path(n.path.as_deref().unwrap_or("/"))?;
                let keys = match n.keys {
                    Some(mut ks) => {
                        for k in &ks {
                            names::key(k)?;
                        }
                        ks.sort();
                        ks.dedup();
                        if ks.is_empty() || ks.len() > KEYS_MAX {
                            return Err(Error::BadRequest(format!("keys names 1–{KEYS_MAX} keys (leave it out for every key in the folder)")));
                        }
                        Some(ks)
                    }
                    None => None,
                };
                (path, keys)
            }
        };
        let reason = n.reason.trim().to_string();
        if reason.is_empty() || reason.chars().count() > REASON_MAX || reason.chars().any(|c| c.is_control() && c != '\n') {
            return Err(Error::BadRequest(format!("a reason is 1–{REASON_MAX} characters: say why, for whoever approves it")));
        }
        // Never more than they may do now: reveal there (a registration of a kind only an admin
        // makes, an admin there will do).
        let may = match &lasting {
            Some(l) => l.paths.iter().all(|p| {
                let at = Scope::at(project, slug, p);
                caller.allows(Action::Reveal, &at) || caller.allows(Action::Admin, &at) || l.keys.as_ref().is_some_and(|ks| ks.iter().all(|k| caller.allows(Action::Reveal, &at.key(k))))
            }),
            None => {
                let at = Scope::at(project, slug, &path);
                match &keys {
                    Some(ks) => ks.iter().all(|k| caller.allows(Action::Reveal, &at.key(k))),
                    None => caller.allows(Action::Reveal, &at),
                }
            }
        };
        if !may {
            let named = match (&lasting, &keys) {
                (Some(l), _) => l.paths.join(", "),
                (None, Some(k)) => k.join(", "),
                (None, None) => format!("the values of {path}"),
            };
            return Err(Error::Forbidden(format!("you may not reveal {named} in {slug}, and an approval never widens what you may reveal")));
        }
        self.project(project)?;
        let st = self.standing(project, slug, None);
        let now = self.db.now_ms()?;
        let id = names::new_id("rvr", 16);
        let shown = Row { id: id.clone(), lasting: lasting.clone(), path: path.clone(), keys: keys.clone(), reason: reason.clone(), by: by.clone(), person: person.clone(), created_at: now, expires_at: now + OPEN_MS, state: "open".into(), decided_by: None, decided_at: None, note: None, used_at: None, held_by: None };
        let what = shown.what();
        let (kind, digest) = match &lasting {
            Some(l) => (Some("lasting"), Some(l.digest(project))),
            None => (None, None),
        };
        let env = self.db.write(|c| {
            let env = envs::by_slug(c, project, slug)?;
            if !(env.protected && env.reveal_approval) {
                return Err(Error::BadRequest(format!("{slug} doesn't ask for approved reveals: reveal directly")));
            }
            let waiting: i64 = c.query_row("SELECT COUNT(*) FROM reveal_requests WHERE env_id = ? AND person = ? AND state = 'open' AND expires_at > ?", params![env.id, person, now], |r| r.get(0))?;
            if waiting >= OPEN_MAX {
                return Err(Error::TooMany(format!("you have {OPEN_MAX} reveal requests waiting in {slug}: each ends by itself a day after it's opened")));
            }
            c.execute(
                "INSERT INTO reveal_requests (id, project_id, env_id, path, keys, reason, requested_by, person, created_at, expires_at, state, kind, lasting, digest) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'open', ?, ?, ?)",
                params![id, project, env.id, path, keys.as_ref().map(json), reason, by, person, now, now + OPEN_MS, kind, lasting.as_ref().map(json), digest],
            )?;
            let gates = crate::folder_policy::gates(c, &env, &[path.as_str()])?;
            crate::requests::queue_mails(c, &env, &id, 0, &crate::requests::mailed(&gates, &person, &st), now)?;
            let asked = if lasting.is_some() { "asked for lasting access" } else { "asked to reveal" };
            audit::record(c, self.keys()?, project, caller, "reveal_request.open", Some(slug), Some(&path), keys.as_deref().unwrap_or_default(), &format!("{asked}: {what} ({id})"), now)?;
            Ok(env)
        })?;
        let deciders = self.deciders(project, slug, caller)?;
        Ok(self.reveal_view(&env, shown, &deciders, caller, now))
    }

    /// An environment's reveal requests the caller may see, newest first (200 at most): their own,
    /// and every one they may decide (an admin of its folder). `state` filters them.
    pub fn reveal_requests(&self, project: &str, slug: &str, state: Option<&str>, caller: &Caller) -> Result<Vec<RevealRequest>> {
        if let Some(s) = state
            && !["open", "approved", "denied", "used", "expired", "withdrawn"].contains(&s)
        {
            return Err(Error::BadRequest("state is open, approved, denied, used, expired or withdrawn".into()));
        }
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        self.project(project)?;
        let deciders = self.deciders(project, slug, caller)?;
        let now = self.db.now_ms()?;
        let (env, rows) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let rows = c.query(&format!("SELECT {} FROM reveal_requests WHERE env_id = ? ORDER BY created_at DESC, id DESC LIMIT 200", columns()), [&env.id], row)?;
            Ok::<_, Error>((env, rows))
        })?;
        Ok(rows
            .into_iter()
            .filter(|r| r.person == deciders.me || deciders.admin(project, slug, &r.path))
            .map(|r| self.reveal_view(&env, r, &deciders, caller, now))
            .filter(|r| state.is_none_or(|s| r.state == s))
            .collect())
    }

    /// One reveal request, to its person or someone who may decide it (404 to anyone else).
    pub fn reveal_request(&self, project: &str, slug: &str, id: &str, caller: &Caller) -> Result<RevealRequest> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let deciders = self.deciders(project, slug, caller)?;
        let now = self.db.now_ms()?;
        let (env, r) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            Ok::<_, Error>((env, r))
        })?;
        if r.person != deciders.me && !deciders.admin(project, slug, &r.path) {
            return Err(Error::NotFound(format!("no reveal request {id}")));
        }
        Ok(self.reveal_view(&env, r, &deciders, caller, now))
    }

    /// Approve or deny an open reveal request: a person's own call for another person (their
    /// signed-in session or the operator's token, never a token or a call through roll MCP), an
    /// approver of the environment's changes who is an admin of the request's folder on their
    /// standing role, never the person it's for.
    pub fn decide_reveal_request(&self, project: &str, slug: &str, id: &str, approve: bool, d: Decision, caller: &Caller) -> Result<RevealRequest> {
        self.needs_session(caller, project, slug, if approve { "approving a reveal request" } else { "denying a reveal request" })?;
        if let Some(n) = &d.note {
            names::comment(n)?;
        }
        self.project(project)?;
        let deciders = self.deciders(project, slug, caller)?;
        let now = self.db.now_ms()?;
        let who = caller.did().to_string();
        // Who may decide it, before the write (a read of the workspace and the gates).
        let (env, r) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            Ok::<_, Error>((env, r))
        })?;
        let mine = r.person == deciders.me;
        if !mine && !deciders.admin(project, slug, &r.path) {
            return Err(Error::NotFound(format!("no reveal request {id}")));
        }
        if mine {
            return Err(Error::Forbidden("the person a reveal request is for can't decide it: another person does (an open one ends by itself after a day)".into()));
        }
        if !deciders.may(self, &env, &r.path, caller) {
            return Err(Error::Forbidden(format!("{who} isn't an approver of reveals in {slug}:{}", r.path)));
        }
        let state = if approve { "approved" } else { "denied" };
        let action = format!("reveal_request.{}", if approve { "approve" } else { "deny" });
        let summary = format!("{state} {id}: {} for {}", r.what(), r.person);
        let r = self.db.write(|c| {
            // Still open, and not past its day: decided once.
            let n = c.execute("UPDATE reveal_requests SET state = ?, decided_by = ?, decided_at = ?, note = ? WHERE id = ? AND env_id = ? AND state = 'open' AND expires_at > ?", params![state, who, now, d.note, id, env.id, now])?;
            if n != 1 {
                let now_is = load(c, &env, id)?;
                return Err(Error::Conflict("conflict", format!("{id} is {}", now_is.state(now))));
            }
            audit::record(c, self.keys()?, project, caller, &action, Some(slug), Some(&r.path), r.keys.as_deref().unwrap_or_default(), &summary, now)?;
            load(c, &env, id)
        })?;
        Ok(self.reveal_view(&env, r, &deciders, caller, now))
    }

    /// Take back an approval that isn't used yet (`POST …/reveal-requests/{id}/withdraw`): a
    /// decider of it, as [`Secrets::decide_reveal_request`] asks, from their signed-in session.
    /// It's `withdrawn` then, and nothing spends it: a held one (a change request's author's)
    /// with it, so applying that request refuses it (`author_lasting_approval_required`). Audited
    /// as `reveal_request.withdraw`.
    pub fn withdraw_reveal_request(&self, project: &str, slug: &str, id: &str, d: Decision, caller: &Caller) -> Result<RevealRequest> {
        self.needs_session(caller, project, slug, "withdrawing a reveal request's approval")?;
        if let Some(n) = &d.note {
            names::comment(n)?;
        }
        self.project(project)?;
        let deciders = self.deciders(project, slug, caller)?;
        let now = self.db.now_ms()?;
        let who = caller.did().to_string();
        let (env, r) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let r = load(c, &env, id)?;
            Ok::<_, Error>((env, r))
        })?;
        let mine = r.person == deciders.me;
        if !mine && !deciders.admin(project, slug, &r.path) {
            return Err(Error::NotFound(format!("no reveal request {id}")));
        }
        if mine || !deciders.may(self, &env, &r.path, caller) {
            return Err(Error::Forbidden(format!("{who} isn't an approver of reveals in {slug}:{}: only one withdraws an approval", r.path)));
        }
        let note = d.note.as_deref().map(|n| format!(" ({n})")).unwrap_or_default();
        let summary = format!("withdrew the approval of {id}: {} for {}{note}", r.what(), r.person);
        let r = self.db.write(|c| {
            // Approved, not used and not past its hour (a held one's, its hold): once spent,
            // expired, denied or already withdrawn, there's nothing to take back.
            let now_is = load(c, &env, id)?;
            if now_is.state(now) != "approved" || c.execute("UPDATE reveal_requests SET state = 'withdrawn' WHERE id = ? AND env_id = ? AND state = 'approved'", params![id, env.id])? != 1 {
                return Err(Error::Conflict("conflict", format!("{id} is {}: only an approval that isn't used yet is withdrawn", now_is.state(now))));
            }
            audit::record(c, self.keys()?, project, caller, "reveal_request.withdraw", Some(slug), Some(&r.path), r.keys.as_deref().unwrap_or_default(), &summary, now)?;
            // Its person hears of it, as approvers hear of a request: one mail.
            crate::requests::queue_mails(c, &env, &withdrawn_id(id, &who), 0, std::slice::from_ref(&r.person), now)?;
            load(c, &env, id)
        })?;
        Ok(self.reveal_view(&env, r, &deciders, caller, now))
    }

    /// The approvals change request `request` holds for its author whose approver can no longer
    /// decide them (no longer an admin of the folder on their standing role, or an approver of the
    /// environment's changes there, as [`Secrets::decide_reveal_request`] asks): each `(approval,
    /// approver)`. An approval counts as its approver is now, as a change request's approvals do.
    pub(crate) fn held_approvers_gone(&self, project: &str, request: &str) -> Result<Vec<(String, String)>> {
        // Only holds that still last: one past its end is expired, not its approver's to lose.
        let now = self.db.now_ms()?;
        let rows: Vec<(String, String, String, Option<String>)> = self.db.read(|c| {
            c.query(
                &format!("SELECT reveal_requests.id, e.slug, reveal_requests.path, reveal_requests.decided_by FROM reveal_requests JOIN environments e ON e.id = reveal_requests.env_id
                  WHERE reveal_requests.project_id = ? AND reveal_requests.held_by = ? AND reveal_requests.state = 'approved' AND reveal_requests.decided_at > ? AND {HELD}"),
                params![project, request, now - HOLD_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        let mut gone = vec![];
        for (id, slug, path, by) in rows {
            let by = by.unwrap_or_default();
            if !self.stand.approver_stands(project, &slug, &path, &by)? {
                gone.push((id, by));
            }
        }
        Ok(gone)
    }

    /// Who may decide `slug`'s reveal requests, for `caller`: looked up once per call.
    fn deciders(&self, project: &str, slug: &str, caller: &Caller) -> Result<Deciders> {
        Ok(Deciders { me: self.approver_of(caller), standing: self.standing_caller(caller, project)?, st: self.standing(project, slug, None), reviews: Default::default() })
    }

    /// How a mail names `who` (`usr_…`, or a token): their roll code name beside the id when they
    /// have one.
    fn mail_name(&self, who: &str) -> String {
        match self.person(who) {
            Ok(Some(crate::access::Person { code_owner: Some(name), .. })) => format!("{name} ({who})"),
            _ => who.to_string(),
        }
    }

    /// The mail to approver `reader` about reveal request `id`, while it's open and they may read
    /// its folder: names, the reason, a link, never a value. Queued with change requests' mails
    /// (`request_mails`) and sent by the same worker.
    pub(crate) fn reveal_request_mail(&self, id: &str, env_id: &str, project: &str, reader: &Caller) -> Result<Option<(String, String)>> {
        let now = self.db.now_ms()?;
        let Some((env, r)) = self.db.read(|c| {
            let Ok(env) = envs::by_id(c, env_id) else { return Ok::<_, Error>(None) };
            Ok(load(c, &env, id).ok().map(|r| (env, r)))
        })?
        else {
            return Ok(None);
        };
        if r.state(now) != "open" || !reader.allows(Action::Read, &Scope::at(project, &env.slug, &r.path)) {
            return Ok(None);
        }
        let project_name = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.name).unwrap_or_else(|_| project.to_string());
        let reason: String = r.reason.chars().filter(|c| !c.is_control()).take(200).collect();
        let link = match &self.web_url {
            Some(w) => format!("Decide at {}/dashboard/projects/{project}/secrets?env={}&tab=requests&reveal={id}.", w.trim_end_matches('/'), env.slug),
            None => "Decide in the dashboard's Requests.".into(),
        };
        let asker = self.mail_name(&r.person);
        let through = if r.by.starts_with("token:") { format!(", through their token {}", r.by.trim_start_matches("token:")) } else { String::new() };
        Ok(Some(match &r.lasting {
            Some(l) => (
                format!("Lasting access to {} of {project_name} waits on your approval", env.slug),
                format!("{asker}{through} asks for lasting access in {project_name}, {}: {} (\"{reason}\"). {link} It waits a day; an approval is good for that one registration, once, within an hour.\n", env.slug, l.what()),
            ),
            None => (
                format!("Revealing secrets in {} of {project_name} waits on your approval", env.slug),
                format!("{asker}{through} asks to reveal {} in {project_name}, {} (\"{reason}\"). {link} It waits a day; an approval is good for one reveal within an hour.\n", r.what(), env.slug),
            ),
        }))
    }

    /// The mail to `reader`, the person reveal request `id` is for, that its approval was withdrawn
    /// ([`withdrawn_id`]), while they may read its folder: names and who withdrew it, never a value.
    pub(crate) fn reveal_withdrawn_mail(&self, notice: &str, env_id: &str, project: &str, reader: &Caller) -> Result<Option<(String, String)>> {
        let Some((id, who)) = notice.strip_prefix("rvw:").and_then(|n| n.split_once(':')) else { return Ok(None) };
        let Some((env, r)) = self.db.read(|c| {
            let Ok(env) = envs::by_id(c, env_id) else { return Ok::<_, Error>(None) };
            Ok(load(c, &env, id).ok().map(|r| (env, r)))
        })?
        else {
            return Ok(None);
        };
        if r.state != "withdrawn" || !reader.allows(Action::Read, &Scope::at(project, &env.slug, &r.path)) {
            return Ok(None);
        }
        let project_name = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.name).unwrap_or_else(|_| project.to_string());
        let who = self.mail_name(who);
        let held = match &r.held_by {
            Some(req) => format!(" It was held for your change request {req}, which can't be applied with it now: ask for a new approval and open the request again."),
            None => String::new(),
        };
        let link = match &self.web_url {
            Some(w) => format!(" See {}/dashboard/projects/{project}/secrets?env={}&tab=requests&reveal={id}.", w.trim_end_matches('/'), env.slug),
            None => String::new(),
        };
        Ok(Some((
            format!("Your approval in {} of {project_name} was withdrawn", env.slug),
            format!("{who} withdrew the approval of your reveal request {id} in {project_name}, {}: {}. Nothing uses it now.{held}{link}\n", env.slug, r.what()),
        )))
    }

    /// The mail to approver `reader` that approved reveals in `env_id` ended (`off`: turned off;
    /// else unprotected) by `who`, sent at once ([`notice_id`]): while they may read the
    /// environment.
    pub(crate) fn reveal_approval_off_mail(&self, notice: &str, env_id: &str, project: &str, reader: &Caller) -> Result<Option<(String, String)>> {
        let Some((how, who)) = parse_notice(notice) else { return Ok(None) };
        let Some(env) = self.db.read(|c| Ok::<_, Error>(envs::by_id(c, env_id).ok()))? else { return Ok(None) };
        if !reader.allows(Action::Read, &Scope::env(project, &env.slug)) {
            return Ok(None);
        }
        let project_name = self.workspace.get(roll_workspace::Scope::All, project).map(|p| p.name).unwrap_or_else(|_| project.to_string());
        let who = self.mail_name(who);
        let did = if how == "off" { "turned approved reveals off".to_string() } else { "unprotected it, which ends approved reveals there".to_string() };
        let link = match &self.web_url {
            Some(w) => format!(" See {}/dashboard/projects/{project}/secrets?env={}.", w.trim_end_matches('/'), env.slug),
            None => String::new(),
        };
        Ok(Some((
            format!("Approved reveals ended in {} of {project_name}", env.slug),
            format!("{who} {did} in {project_name}, {}: people's reveals there no longer wait on anyone's approval.{link} If you didn't expect it, look at the audit log.\n", env.slug),
        )))
    }
}

/// The mail queue's id for "approved reveals ended in an environment" (`off`, or `unprotected`) by
/// `who` (a person or `operator`), queued with change requests' mails.
pub(crate) fn notice_id(how: &str, who: &str) -> String {
    format!("rvo:{how}:{who}:{}", names::new_id("n", 8))
}

/// The mail queue's id for "the approval of reveal request `id` was withdrawn by `who`", to its
/// person.
pub(crate) fn withdrawn_id(id: &str, who: &str) -> String {
    format!("rvw:{id}:{who}")
}

/// `(how, who)` of a [`notice_id`].
fn parse_notice(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix("rvo:")?;
    let (how, rest) = rest.split_once(':')?;
    let (who, _) = rest.rsplit_once(':')?;
    Some((how, who))
}

/// Who may decide reveal requests in one environment, as `caller` is now.
struct Deciders {
    /// The caller's person (or itself), as a request's `person` is recorded.
    me: String,
    /// The caller on their standing rules (D16: an elevation never decides for others).
    standing: Caller,
    st: crate::folder_policy::Standing,
    /// Whether the caller approves changes at each folder asked so far: read once per folder.
    reviews: Mutex<HashMap<String, bool>>,
}

impl Deciders {
    /// An admin of folder `path` on their standing role: they see its requests.
    fn admin(&self, project: &str, slug: &str, path: &str) -> bool {
        self.standing.allows(Action::Admin, &Scope::at(project, slug, path))
    }

    /// May decide a request on folder `path`: an admin there, and an approver of the
    /// environment's (or a folder policy's) changes there, from their own session.
    fn may(&self, s: &Secrets, env: &EnvRow, path: &str, caller: &Caller) -> bool {
        if !caller.in_session() || !self.admin(&env.project_id, &env.slug, path) {
            return false;
        }
        let mut reviews = self.reviews.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(may) = reviews.get(path) {
            return *may;
        }
        let may = s.db.read(|c| crate::folder_policy::gates(c, env, &[path])).is_ok_and(|gates| crate::folder_policy::may_review(&gates, caller.did(), &self.st));
        reviews.insert(path.to_string(), may);
        may
    }
}

#[cfg(test)]
mod tests {
    use super::covers;

    /// A sync's whole target is bound under the deployment's key: the same under one key (an
    /// approval matches its registration), another under another, never a plain digest that a
    /// guessed webhook token could be checked against.
    #[test]
    fn a_bound_target_is_keyed_by_the_deployment() {
        use super::{Lasting, hex_sha256, is_digest};
        let ring = |k: char| crate::Keyring::new(&k.to_string().repeat(32), None).unwrap();
        let (a, b) = (ring('a'), ring('b'));
        let target = r#"{"url":"https://hooks.example/T0K3N"}"#;
        let bound = |r: &crate::Keyring| Lasting::new("sync", "webhook", "production", ["/".to_string()], None, "hooks.example").binding(r, target).bound.unwrap();
        assert_eq!(bound(&a), bound(&a));
        assert_ne!(bound(&a), bound(&b));
        assert_ne!(bound(&a), hex_sha256(&[&b"roll-lasting-bound-v1"[..], b"", target.as_bytes()]));
        assert!(is_digest(&bound(&a)));
    }

    #[test]
    fn a_request_covers_its_keys_or_its_folders() {
        let ks = vec!["A".to_string()];
        // Named keys: those keys of that folder alone.
        assert!(covers("/p", Some(&ks), Some("/p"), Some("A")));
        assert!(!covers("/p", Some(&ks), Some("/p"), Some("B")));
        assert!(!covers("/p", Some(&ks), Some("/p/q"), Some("A")));
        assert!(!covers("/p", Some(&ks), Some("/p"), None));
        assert!(!covers("/", Some(&ks), None, None));
        // Every key: the folder and those under it, never a sibling that shares a prefix.
        assert!(covers("/p", None, Some("/p"), None));
        assert!(covers("/p", None, Some("/p/q"), Some("B")));
        assert!(!covers("/p", None, Some("/pq"), Some("B")));
        assert!(!covers("/p", None, None, None));
        assert!(covers("/", None, None, None));
        assert!(covers("/", None, Some("/x"), Some("K")));
    }
}
