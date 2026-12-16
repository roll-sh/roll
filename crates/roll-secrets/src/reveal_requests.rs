//! Approved reveals (docs/secrets.md, "Approved reveals"), as Vault's control groups: a protected
//! environment whose protection says `reveal_approval` makes each reveal a person makes there wait
//! on another person's approval. The person opens a reveal request naming a folder and its keys
//! (or every key in it and below), someone who may approve the environment's changes approves it,
//! and the person's next call that reveals any of them uses it up: one call, within
//! [`USE_MS`] of the approval, by the session or token that opened it (a request opened in their
//! session is never spent by a token of theirs, nor one a token opened by another), and never a
//! call through roll's MCP server: an approval lets a person look, not their agent.
//!
//! Who waits: a person, through their session, an admin account's session, or a token of theirs
//! (one they made, `roll login`'s connection), as step-up's maker rules count a person's token as
//! them. Never a machine, which can't wait on anyone: roll's runtimes (roll apps' injection,
//! previews), syncs and what else runs as its maker, a workload identity's login (`roll run` in CI),
//! a token made with no person behind it, and the deployment's own operator token, which is how
//! the deployment's operator turns the protection off anyway.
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
/// How long an approval waits for its one use: an hour.
pub const USE_MS: i64 = 3_600_000;
/// The most keys one request names.
const KEYS_MAX: usize = 100;
/// The most requests one person has waiting in one environment.
const OPEN_MAX: i64 = 10;
/// The longest reason.
const REASON_MAX: usize = 500;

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

/// A person's approved reveals, asked by [`Caller::need`] and the resolver for every reveal they
/// make (one per request). Which environments ask is read once per call; an approval is looked up
/// and used on every reveal, never cached across calls.
pub struct RevealGate {
    db: Db,
    keys: Option<Arc<crate::Keyring>>,
    person: String,
    /// `(project, environment)` → its id when it asks for approved reveals.
    gated: Mutex<HashMap<(String, String), Option<String>>>,
    /// The requests this call used: each counts for the rest of the call (a reveal is checked at
    /// the route and again per value), and for nothing after it.
    used: Mutex<Vec<String>>,
}

impl std::fmt::Debug for RevealGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealGate").field("person", &self.person).finish_non_exhaustive()
    }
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

impl RevealGate {
    /// The person whose reveals wait (`usr_…`).
    pub(crate) fn person(&self) -> &str {
        &self.person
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

    /// Passes a reveal at `at`, using an approved request of this person's that covers it, or
    /// refuses it with 403 `reveal_approval_required` (naming no value). A whole-project reveal (a
    /// backup, a rule over every environment) is refused while any of its environments asks: no
    /// request covers a project.
    pub(crate) fn pass(&self, caller: &Caller, at: &Scope<'_>) -> Result<()> {
        match at.env {
            Some(env) => self.pass_at(caller, at.project, env, at.path, at.key),
            None if !at.whole => Ok(()),
            None => {
                let asks: Option<String> = self.db.read(|c| {
                    c.query_row("SELECT slug FROM environments WHERE project_id = ? AND forgotten_at IS NULL AND protected = 1 AND COALESCE(reveal_approval, 0) = 1 LIMIT 1", [at.project], |r| r.get(0)).optional()
                })?;
                match asks {
                    Some(slug) => Err(Error::RevealApprovalRequired(format!(
                        "this reveals over the whole project, and {slug} asks another person to approve each reveal: a reveal request covers one environment's folder, so do this with the deployment's operator token, or name the environments (leaving {slug} out)"
                    ))),
                    None => Ok(()),
                }
            }
        }
    }

    /// [`RevealGate::pass`] of `key` (or the folder) at `path` (or the whole environment) of `env`.
    pub(crate) fn pass_at(&self, caller: &Caller, project: &str, env: &str, path: Option<&str>, key: Option<&str>) -> Result<()> {
        let Some(env_id) = self.gated(project, env)? else { return Ok(()) };
        // An agent's tool call never spends a person's approval, whoever's session or token it rides.
        if caller.through_mcp_server() {
            return Err(Error::RevealApprovalRequired(format!(
                "revealing {} in {env} needs another person's approval ({env}'s protection asks for approved reveals), and a call through roll's MCP server never uses one: a person asks for this in the dashboard and reveals it there: tell the user",
                what(path, key)
            )));
        }
        let now = self.db.now_ms()?;
        // Only what this session or token asked for: a request is spent by whoever opened it.
        let rows: Vec<(String, String, Option<String>, String)> = self.db.read(|c| {
            c.query(
                "SELECT id, path, keys, state FROM reveal_requests WHERE env_id = ? AND person = ? AND requested_by = ? AND state IN ('approved', 'used') AND decided_at > ? ORDER BY decided_at",
                params![env_id, self.person, caller.did(), now - USE_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
        })?;
        let covering: Vec<(String, String, Option<Vec<String>>, String)> = rows
            .into_iter()
            .map(|(id, p, k, state)| (id, p, k.map(|k| from_json::<Vec<String>>(&k)), state))
            .filter(|(_, p, k, _)| covers(p, k.as_deref(), path, key))
            .collect();
        {
            let used = self.used.lock().unwrap_or_else(|e| e.into_inner());
            if covering.iter().any(|(id, ..)| used.contains(id)) {
                return Ok(());
            }
        }
        for (id, p, k, _) in covering.iter().filter(|r| r.3 == "approved") {
            let mac = self.keys.as_deref().ok_or_else(|| Error::Unavailable("roll secrets is sealed".into()))?;
            let named = k.clone().unwrap_or_default();
            // Used once: whichever call marks it first has it.
            let won = self.db.write(|c| {
                let n = c.execute("UPDATE reveal_requests SET state = 'used', used_at = ? WHERE id = ? AND state = 'approved'", params![now, id])?;
                if n == 1 {
                    audit::record(c, mac, project, caller, "reveal_request.use", Some(env), Some(p), &named, &format!("revealed under {id}"), now)?;
                }
                Ok::<_, Error>(n == 1)
            })?;
            if won {
                self.used.lock().unwrap_or_else(|e| e.into_inner()).push(id.clone());
                return Ok(());
            }
        }
        let what = what(path, key);
        Err(Error::RevealApprovalRequired(format!(
            "revealing {what} in {env} needs another person's approval first ({env}'s protection asks for approved reveals): ask for it (`roll secrets -e {env} reveal-requests open KEY…`, the dashboard, or POST /v1/secrets/projects/{project}/environments/{env}/reveal-requests {{path, keys, reason}}) and reveal once it's approved: an approval is good for one reveal, within an hour"
        )))
    }
}

/// Asking to reveal (`POST …/reveal-requests`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRevealRequest {
    /// The folder (`/` by default).
    #[serde(default)]
    pub path: Option<String>,
    /// The keys; absent: every key in the folder and the folders under it.
    #[serde(default)]
    pub keys: Option<Vec<String>>,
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
    pub environment: String,
    pub path: String,
    /// Absent: every key in the folder and under it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    pub reason: String,
    /// Who asked, as the audit log names them (a token as itself).
    pub by: String,
    /// The person it's for (`usr_…`): their reveals use it.
    pub person: String,
    /// `open`, `approved`, `denied`, `used` or `expired`.
    pub state: String,
    pub created_at: i64,
    /// Until when it waits: for a decision while `open`, for its use once `approved`.
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_at: Option<i64>,
    /// The caller asked for it (they never decide it).
    pub yours: bool,
    /// The caller may approve or deny it now, as `…/approve` decides.
    pub may_decide: bool,
}

struct Row {
    id: String,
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
}

const COLUMNS: &str = "id, path, keys, reason, requested_by, person, created_at, expires_at, state, decided_by, decided_at, note, used_at";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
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
    })
}

impl Row {
    /// Its state now: an open one past its day, or an approval past its hour, is `expired`.
    fn state(&self, now: i64) -> &str {
        match self.state.as_str() {
            "open" if self.expires_at <= now => "expired",
            "approved" if self.decided_at.is_some_and(|d| d + USE_MS <= now) => "expired",
            s => s,
        }
    }

    fn what(&self) -> String {
        match &self.keys {
            Some(k) => format!("{} in {}", k.join(", "), self.path),
            None if self.path == "/" => "every key".into(),
            None => format!("every key in {}", self.path),
        }
    }
}

fn load(c: &Conn<'_>, env: &EnvRow, id: &str) -> Result<Row> {
    c.query_row(&format!("SELECT {COLUMNS} FROM reveal_requests WHERE id = ? AND env_id = ?"), [id, &env.id], row).optional()?.ok_or_else(|| Error::NotFound(format!("no reveal request {id}")))
}

impl Secrets {
    /// The gate a person's reveals pass ([`Caller::with_reveal_gate`]).
    pub(crate) fn reveal_gate(&self, person: &str) -> Arc<RevealGate> {
        Arc::new(RevealGate { db: self.db.clone(), keys: self.gate_keys.clone(), person: person.to_string(), gated: Default::default(), used: Default::default() })
    }

    /// `r` as `caller` sees it, with what they may do with it.
    fn reveal_view(&self, project: &str, env: &EnvRow, r: Row, deciders: &Deciders, caller: &Caller, now: i64) -> RevealRequest {
        let yours = r.person == deciders.me;
        let state = r.state(now).to_string();
        let may_decide = !yours && state == "open" && deciders.may(self, project, &env.slug, &r.path, caller);
        let expires_at = match (state.as_str(), r.decided_at) {
            ("approved", Some(d)) | ("expired", Some(d)) => d + USE_MS,
            _ => r.expires_at,
        };
        RevealRequest {
            id: r.id,
            environment: env.slug.clone(),
            path: r.path,
            keys: r.keys,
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
            yours,
            may_decide,
        }
    }

    /// Ask another person to approve revealing `n.keys` (or every key) of folder `n.path` in
    /// `slug`, which must ask for approved reveals. Only a person's reveals wait, and only on what
    /// they may reveal already: an approval never widens it. Who may approve is mailed, as for a
    /// change request.
    pub fn open_reveal_request(&self, project: &str, slug: &str, n: NewRevealRequest, caller: &Caller) -> Result<RevealRequest> {
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        let Some(gate) = caller.reveal_gate() else {
            return Err(Error::BadRequest(format!("{} reveals without waiting on anyone: only a person's reveals (their session, or a token of theirs) wait on an approval", caller.principal)));
        };
        let person = gate.person().to_string();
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
        let reason = n.reason.trim().to_string();
        if reason.is_empty() || reason.chars().count() > REASON_MAX || reason.chars().any(|c| c.is_control() && c != '\n') {
            return Err(Error::BadRequest(format!("a reason is 1–{REASON_MAX} characters: say why, for whoever approves it")));
        }
        let at = Scope::at(project, slug, &path);
        let may = match &keys {
            Some(ks) => ks.iter().all(|k| caller.allows(Action::Reveal, &at.key(k))),
            None => caller.allows(Action::Reveal, &at),
        };
        if !may {
            return Err(Error::Forbidden(format!("you may not reveal {} in {slug}, and an approval never widens what you may reveal", keys.as_ref().map_or_else(|| format!("the values of {path}"), |k| k.join(", ")))));
        }
        self.project(project)?;
        let st = self.standing(project, slug, None);
        let now = self.db.now_ms()?;
        let id = names::new_id("rvr", 16);
        let by = caller.did().to_string();
        let shown = Row { id: id.clone(), path: path.clone(), keys: keys.clone(), reason: reason.clone(), by: by.clone(), person: person.clone(), created_at: now, expires_at: now + OPEN_MS, state: "open".into(), decided_by: None, decided_at: None, note: None, used_at: None };
        let what = shown.what();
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
                "INSERT INTO reveal_requests (id, project_id, env_id, path, keys, reason, requested_by, person, created_at, expires_at, state) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'open')",
                params![id, project, env.id, path, keys.as_ref().map(json), reason, by, person, now, now + OPEN_MS],
            )?;
            let gates = crate::folder_policy::gates(c, &env, &[path.as_str()])?;
            crate::requests::queue_mails(c, &env, &id, 0, &crate::requests::mailed(&gates, &person, &st), now)?;
            audit::record(c, self.keys()?, project, caller, "reveal_request.open", Some(slug), Some(&path), keys.as_deref().unwrap_or_default(), &format!("asked to reveal {what} ({id})"), now)?;
            Ok(env)
        })?;
        let deciders = self.deciders(project, slug, caller)?;
        Ok(self.reveal_view(project, &env, shown, &deciders, caller, now))
    }

    /// An environment's reveal requests the caller may see, newest first (200 at most): their own,
    /// and every one they may decide (an admin of its folder). `state` filters them.
    pub fn reveal_requests(&self, project: &str, slug: &str, state: Option<&str>, caller: &Caller) -> Result<Vec<RevealRequest>> {
        if let Some(s) = state
            && !["open", "approved", "denied", "used", "expired"].contains(&s)
        {
            return Err(Error::BadRequest("state is open, approved, denied, used or expired".into()));
        }
        if !caller.grants.sees(project) {
            return Err(Error::NotFound(format!("no project {project}")));
        }
        self.project(project)?;
        let deciders = self.deciders(project, slug, caller)?;
        let now = self.db.now_ms()?;
        let (env, rows) = self.db.read(|c| {
            let env = envs::by_slug(c, project, slug)?;
            let rows = c.query(&format!("SELECT {COLUMNS} FROM reveal_requests WHERE env_id = ? ORDER BY created_at DESC, id DESC LIMIT 200"), [&env.id], row)?;
            Ok::<_, Error>((env, rows))
        })?;
        Ok(rows
            .into_iter()
            .filter(|r| r.person == deciders.me || deciders.admin(project, slug, &r.path))
            .map(|r| self.reveal_view(project, &env, r, &deciders, caller, now))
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
        Ok(self.reveal_view(project, &env, r, &deciders, caller, now))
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
        if !deciders.may(self, project, slug, &r.path, caller) {
            return Err(Error::Forbidden(format!("{who} isn't an approver of reveals in {slug}:{}", r.path)));
        }
        let state = if approve { "approved" } else { "denied" };
        let action = format!("reveal_request.{}", if approve { "approve" } else { "deny" });
        let summary = format!("{state} {id}: revealing {} for {}", r.what(), r.person);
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
        Ok(self.reveal_view(project, &env, r, &deciders, caller, now))
    }

    /// Who may decide `slug`'s reveal requests, for `caller`: looked up once per call.
    fn deciders(&self, project: &str, slug: &str, caller: &Caller) -> Result<Deciders> {
        Ok(Deciders { me: self.approver_of(caller), standing: self.standing_caller(caller)?, st: self.standing(project, slug, None) })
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
        Ok(Some((
            format!("Revealing secrets in {} of {project_name} waits on your approval", env.slug),
            format!("{} asks to reveal {} in {project_name}, {} (\"{reason}\"). {link} It waits a day; an approval is good for one reveal within an hour.\n", r.person, r.what(), env.slug),
        )))
    }
}

/// Who may decide reveal requests in one environment, as `caller` is now.
struct Deciders {
    /// The caller's person (or itself), as a request's `person` is recorded.
    me: String,
    /// The caller on their standing rules (D16: an elevation never decides for others).
    standing: Caller,
    st: crate::folder_policy::Standing,
}

impl Deciders {
    /// An admin of folder `path` on their standing role: they see its requests.
    fn admin(&self, project: &str, slug: &str, path: &str) -> bool {
        self.standing.allows(Action::Admin, &Scope::at(project, slug, path))
    }

    /// May decide a request on folder `path`: an admin there, and an approver of the
    /// environment's (or a folder policy's) changes there, from their own session.
    fn may(&self, s: &Secrets, project: &str, slug: &str, path: &str, caller: &Caller) -> bool {
        caller.in_session()
            && self.admin(project, slug, path)
            && s.db
                .read(|c| {
                    let env = envs::by_slug(c, project, slug)?;
                    crate::folder_policy::gates(c, &env, &[path])
                })
                .is_ok_and(|gates| crate::folder_policy::may_review(&gates, caller.did(), &self.st))
    }
}

#[cfg(test)]
mod tests {
    use super::covers;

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
