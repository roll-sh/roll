//! Secret requests (docs/secrets.md, "Asking for a value"): a link that asks someone outside roll
//! (a vendor, a contractor) to send a value in, as Infisical's secret requests do. The other way
//! round from a share.
//!
//! A request has an id (`vrq_…`), for listing and cancelling, and an answer token (`rlq_…`, a
//! checksummed roll secret, so the credential guard and leak scanning know it): the token is the
//! link's capability, returned once by `create` and never stored (only its SHA-256) or listed, so
//! reading a project's requests can't answer one. A leaked token cancels its request
//! ([`Secrets::cancel_leaked_value_request`]). Boxes are bound to the id, not the token.
//!
//! Each request has its own X25519 key pair, made here. The public key is on the request's public
//! page; the secret key is kept sealed with the project's data key (as every value is) and dropped
//! when the request closes. The answerer's browser seals each value to the public key
//! (`roll-seal-v1`, with `roll-secret-request:<id>:<KEY>` as associated data), so what travels and
//! what any proxy or log in between could see is a box. roll opens the boxes only inside the write
//! that lands them: as a change on the folder (by `request:<id>`, naming who asked), or as a change
//! request where the folder needs approval (by whoever asked, so they can't approve it themselves).
//! Either way the answer is claimed in that same transaction, so a request answered once never
//! lands twice, and a refused answer uses nothing up.
//!
//! An answer is stored as it was typed: a `${` in it is kept with the references' escape (`$${`),
//! so an outsider can't point a key at another value (`${production.DB_PASSWORD}`) for a broad
//! reader to resolve. Each request counts its answers a minute in its row (shared by every node,
//! and untouched by attempts at other requests), and keeps a digest of every box it has landed:
//! sending the same boxes again is refused, so a box seen on the way can't use up the answers left.
//!
//! The answer's destination is roll itself, so unlike a share's value roll must be able to open it
//! in the end; a key only the requester's browser held would add a step (they'd have to open it and
//! write it) without keeping it from roll.

use crate::access::{Action, Caller, Everything, Scope, Takes};
use crate::crypto::{self, Sealed};
use crate::write::{Item, ItemAction};
use crate::{Error, Result, Secrets, Value, audit, from_json, json, names};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::sync::Arc;
use zeroize::Zeroizing;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS value_requests (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    path TEXT NOT NULL,
    keys TEXT NOT NULL,
    note TEXT NOT NULL,
    public_key TEXT NOT NULL,
    seal_key BLOB,
    answers_left INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    answered_at INTEGER,
    cancelled_at INTEGER,
    outcome TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    attempts_from INTEGER NOT NULL DEFAULT 0,
    boxes TEXT NOT NULL DEFAULT '[]',
    token_hash TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS value_requests_project ON value_requests (project_id, created_at);
CREATE INDEX IF NOT EXISTS value_requests_expiry ON value_requests (expires_at);
";

/// A request's answer token starts with this (`roll_auth::credentials::SECRET_PREFIXES`).
pub const TOKEN_PREFIX: &str = "rlq_";

/// The answer token's digest, the only form of it kept. The token is 170 random bits, so looking
/// the digest up by index leaks nothing a constant-time compare would keep.
fn token_hash(token: &str) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// Not a live token's request: the same 404 for an unknown token, a request's id, or text that
/// isn't shaped like a token, naming none of them.
fn unknown() -> Error {
    Error::NotFound("no such secret request".into())
}

/// The digest to look `token` up by, or the 404 when it isn't shaped like an answer token.
fn lookup(token: &str) -> Result<String> {
    if token.starts_with(TOKEN_PREFIX) && roll_auth::credentials::checksum_ok(token) { Ok(token_hash(token)) } else { Err(unknown()) }
}

/// Keys one request asks for.
const KEYS_MAX: usize = 20;
/// Requests a project may have open at once (as shares).
const OPEN_MAX: i64 = 200;
/// Answers a minute from one address (in memory, per node), and to one request (in its row).
const ANSWERS_PER_IP: u32 = 10;
const ANSWERS_PER_REQUEST: i64 = 5;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewValueRequest {
    /// The keys to send (1–20), in the folder the request is made on.
    pub keys: Vec<String>,
    /// Shown on the answer page ("the Stripe live key for the shop"); never a value.
    #[serde(default)]
    pub note: String,
    /// 5 minutes to 30 days (default 7 days).
    pub ttl_minutes: Option<i64>,
    /// How many times it may be answered, 1–10 (default 1); each answer is its own change.
    pub answers: Option<i64>,
}

#[derive(Serialize)]
pub struct ValueRequest {
    pub id: String,
    /// The environment's slug (empty once it's deleted).
    pub environment: String,
    pub path: String,
    pub keys: Vec<String>,
    pub note: String,
    pub answers_left: i64,
    pub created_by: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub answered_at: Option<i64>,
    pub cancelled_at: Option<i64>,
    /// Whether it can still be answered.
    pub open: bool,
    /// What the last answer became: `{"change": seq}` or `{"request": id}`.
    pub outcome: Option<Json>,
    /// The answer token (`rlq_…`): only in `create`'s answer, never listed. Whoever holds it can
    /// answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `<dashboard>/request/<token>` when the server knows the dashboard's address
    /// (`ROLL_WEB_URL`); only in `create`'s answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Never the request's token, nor its link (which carries the token).
impl std::fmt::Debug for ValueRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValueRequest")
            .field("id", &self.id)
            .field("environment", &self.environment)
            .field("path", &self.path)
            .field("keys", &self.keys)
            .field("note", &self.note)
            .field("answers_left", &self.answers_left)
            .field("created_by", &self.created_by)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("answered_at", &self.answered_at)
            .field("cancelled_at", &self.cancelled_at)
            .field("open", &self.open)
            .field("outcome", &self.outcome)
            .field("token", &crate::crypto::redacted(&self.token))
            .field("link", &crate::crypto::redacted(&self.link))
            .finish()
    }
}

/// What a request's public page shows: the note, the key names, and the key to seal to.
#[derive(Debug, Serialize)]
pub struct ValuePeek {
    /// The request's id: what each box is bound to ([`answer_context`]).
    pub id: String,
    pub note: String,
    pub keys: Vec<String>,
    pub expires_at: i64,
    /// The request's seal key (base64url): seal each value to it, `roll-seal-v1` to an X25519 key,
    /// `roll-seal-v2-p256` to a P-256 one (what a FIPS build makes).
    pub public_key: String,
    /// Who asked, as roll knows them now (never what the note says): a person's handle (a token's
    /// person's), or `the operator`.
    #[serde(default)]
    pub asked_by: String,
    /// The project it's for, by its name.
    #[serde(default)]
    pub project: String,
}

/// An answer: one `roll-seal-v1` box per key asked for, each sealed with
/// [`answer_context`] as its associated data.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub values: BTreeMap<String, Sealed>,
}

/// The associated data of an answer's box for `key`: it opens only as that key of that request.
pub fn answer_context(id: &str, key: &str) -> String {
    format!("roll-secret-request:{id}:{key}")
}

/// The associated data of a request's sealed secret key.
pub(crate) fn key_aad(project: &str, id: &str) -> String {
    format!("roll-secrets:value-request:{project}:{id}")
}

/// A box's digest, kept on its request once it lands. It's taken over the decoded ephemeral key
/// alone: each box has its own, bound into the box's key, so an answer sealed afresh never repeats
/// one, and nothing else a sender changes (`v`, an encoding) makes a replay look new. Only called
/// on boxes that opened.
fn box_digest(b: &Sealed) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(&Sha256::digest(crypto::sealed_epk(b).unwrap_or_default())[..16])
}

/// A value as an answer stores it: literal, with every `${` escaped (refs.rs), so it holds no
/// reference and resolves to exactly what was sent.
fn literal(value: &str) -> String {
    value.replace("${", "$${")
}

fn gone() -> Error {
    Error::Gone("this request was already answered, expired or was cancelled".into())
}

const COLUMNS: &str = "r.id, COALESCE(e.slug, ''), r.path, r.keys, r.note, r.answers_left, r.created_by, r.created_at, r.expires_at, r.answered_at, r.cancelled_at, r.seal_key IS NOT NULL, r.outcome";

fn row(r: &code_sql::Row<'_>, now: i64) -> code_sql::Result<ValueRequest> {
    let (expires_at, left, live): (i64, i64, bool) = (r.get(8)?, r.get(5)?, r.get::<_, i64>(11)? != 0);
    let environment: String = r.get(1)?;
    Ok(ValueRequest {
        id: r.get(0)?,
        open: live && left > 0 && expires_at > now && !environment.is_empty(),
        environment,
        path: r.get(2)?,
        keys: from_json(&r.get::<_, String>(3)?),
        note: r.get(4)?,
        answers_left: left,
        created_by: r.get(6)?,
        created_at: r.get(7)?,
        expires_at,
        answered_at: r.get(9)?,
        cancelled_at: r.get(10)?,
        outcome: r.get::<_, Option<String>>(12)?.and_then(|o| serde_json::from_str(&o).ok()),
        token: None,
        link: None,
    })
}

impl Secrets {
    /// Ask for `keys` in `slug`'s `path` (`write` there: the answer is written as the asker).
    pub fn create_value_request(&self, project: &str, slug: &str, path: &str, n: NewValueRequest, caller: &Caller) -> Result<ValueRequest> {
        let path = names::path(path)?;
        caller.need(Action::Write, &Scope::at(project, slug, &path))?;
        // Its answer is written later as the asker, with no session to ask then.
        caller.need_registration(&Scope::at(project, slug, &path), "asking for values that are written as you when they're answered")?;
        let mut keys: Vec<String> = Vec::new();
        for k in n.keys.iter().map(|k| k.trim()) {
            names::key(k)?;
            if !keys.iter().any(|x| x == k) {
                keys.push(k.to_string());
            }
        }
        if keys.is_empty() || keys.len() > KEYS_MAX {
            return Err(Error::BadRequest(format!("a request asks for 1–{KEYS_MAX} keys")));
        }
        for k in &keys {
            caller.kept(Action::Write, &Scope::at(project, slug, &path).key(k))?;
        }
        names::comment(&n.note)?;
        let ttl = n.ttl_minutes.unwrap_or(7 * 24 * 60);
        let answers = n.answers.unwrap_or(1);
        if !(5..=30 * 24 * 60).contains(&ttl) || !(1..=10).contains(&answers) {
            return Err(Error::BadRequest("ttl_minutes is 5–43200 (30 days) and answers 1–10".into()));
        }
        // Answered later as whoever asked, as they are then (`maker_caller`): an admin's session
        // as its person, never the operator account.
        let by = caller.did().to_string();
        // Nor a workload identity's login, which ends with its token: nothing answers as it
        // later (as `maker_of` refuses what acts later), so its link would be dead on arrival.
        if by.starts_with("identity:") {
            return Err(Error::Forbidden(format!("{by} is a workload identity's login: a secret request is answered later as whoever asked, so a person, a token or the operator asks")));
        }
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let id = names::new_id("vrq", 24);
        let token = roll_auth::credentials::new_secret(TOKEN_PREFIX);
        let (secret, public_key) = crypto::keypair();
        let sealed = dek.seal(&key_aad(project, &id), &Value::new(URL_SAFE_NO_PAD.encode(*secret)));
        let expires_at = now + ttl * 60_000;
        self.db.write(|c| {
            let env = crate::envs::by_slug(c, project, slug)?;
            let open: i64 = c.query_row("SELECT COUNT(*) FROM value_requests WHERE project_id = ? AND seal_key IS NOT NULL AND expires_at > ?", params![project, now], |r| r.get(0))?;
            if open >= OPEN_MAX {
                return Err(Error::Conflict("conflict", format!("{OPEN_MAX} secret requests are open: cancel some first")));
            }
            c.execute(
                "INSERT INTO value_requests (id, project_id, env_id, path, keys, note, public_key, seal_key, answers_left, created_by, created_at, expires_at, answered_at, cancelled_at, outcome, token_hash)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL, ?)",
                params![id, project, env.id, path, json(&keys), n.note, public_key, sealed, answers, by, now, expires_at, token_hash(&token)],
            )?;
            let note = if n.note.is_empty() { String::new() } else { format!(": {}", n.note) };
            let event = crate::events::Event::new(crate::events::Kind::RequestPending, serde_json::json!({ "request": id, "type": "value", "expires_at": expires_at }));
            audit::record_event(c, self.keys()?, project, caller, "value_request.create", Some(slug), Some(&path), &keys, &format!("asked for {} from outside roll ({answers} answer{}, {ttl} min){note}", keys.join(", "), if answers == 1 { "" } else { "s" }), now, event)?;
            Ok(())
        })?;
        Ok(ValueRequest {
            link: self.web_url.as_ref().map(|w| format!("{}/request/{token}", w.trim_end_matches('/'))),
            token: Some(token),
            id,
            environment: slug.to_string(),
            path,
            keys,
            note: n.note,
            answers_left: answers,
            created_by: by,
            created_at: now,
            expires_at,
            answered_at: None,
            cancelled_at: None,
            open: true,
            outcome: None,
        })
    }

    /// The project's secret requests, newest first (never a key).
    pub fn value_requests(&self, project: &str, caller: &Caller) -> Result<Vec<ValueRequest>> {
        caller.need(Action::Read, &Scope::whole(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        Ok(self.db.read(|c| {
            c.query(
                &format!("SELECT {COLUMNS} FROM value_requests r LEFT JOIN environments e ON e.id = r.env_id WHERE r.project_id = ? ORDER BY r.created_at DESC LIMIT 200"),
                [project],
                |r| row(r, now),
            )
        })?)
    }

    /// Cancel a request: its key goes now, and its link answers 410. Its asker's, or an admin's of
    /// its folder.
    pub fn cancel_value_request(&self, project: &str, id: &str, caller: &Caller) -> Result<()> {
        caller.need(Action::Read, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        // Who asked, and where, never change: decided before the write, which only touches the
        // database. Its asker is the person, however they asked (`Secrets::yours`).
        let found = self.db.read(|c| c.query_row(&format!("SELECT {COLUMNS} FROM value_requests r LEFT JOIN environments e ON e.id = r.env_id WHERE r.id = ? AND r.project_id = ?"), [id, project], |r| row(r, now)).optional())?;
        let r = found.ok_or_else(|| Error::NotFound(format!("no secret request {id}")))?;
        // Ending one is never a guardrail's to stop.
        let at = if r.environment.is_empty() { Scope::project(project) } else { Scope::at(project, &r.environment, &r.path) };
        let admin = caller.allows(Action::Admin, &at.takes(Takes::Nothing));
        if !admin && !self.yours(&r.created_by, caller)? {
            return Err(Error::Forbidden("only whoever asked (from any of their sessions and tokens), or an admin, cancels a secret request".into()));
        }
        self.db.write(|c| {
            if c.execute("UPDATE value_requests SET seal_key = NULL, answers_left = 0, cancelled_at = ? WHERE id = ? AND seal_key IS NOT NULL", params![now, id])? == 1 {
                let env = (!r.environment.is_empty()).then_some(r.environment.as_str());
                let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "value", "state": "cancelled" }));
                audit::record_event(c, self.keys()?, project, caller, "value_request.cancel", env, Some(&r.path), &r.keys, &format!("cancelled secret request {id}"), now, event)?;
            }
            Ok(())
        })
    }

    /// What a request's page shows (public, by its answer token): 404 for none, 410 once it can't
    /// be answered, whoever asked no longer writing there included, before anyone seals a value.
    pub fn peek_value_request(&self, token: &str) -> Result<ValuePeek> {
        let hash = lookup(token)?;
        let now = self.db.now_ms()?;
        type Found = (ValuePeek, bool, String, String, String, Option<String>);
        let found: Option<Found> = self.db.read(|c| {
            c.query_row(
                "SELECT r.id, r.note, r.keys, r.expires_at, r.public_key, r.seal_key IS NOT NULL AND r.answers_left > 0 AND e.id IS NOT NULL, r.project_id, r.path, r.created_by, e.slug FROM value_requests r LEFT JOIN environments e ON e.id = r.env_id WHERE r.token_hash = ?",
                [&hash],
                |r| Ok((ValuePeek { id: r.get(0)?, note: r.get(1)?, keys: from_json(&r.get::<_, String>(2)?), expires_at: r.get(3)?, public_key: r.get(4)?, asked_by: String::new(), project: String::new() }, r.get::<_, i64>(5)? != 0, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )
            .optional()
        })?;
        let (mut peek, live, project, path, requester, slug) = found.ok_or_else(unknown)?;
        let Some(slug) = slug.filter(|_| live && peek.expires_at > now) else { return Err(gone()) };
        let items: Vec<Item> = peek.keys.iter().map(|k| Item { path: path.clone(), key: k.clone(), owner: String::new(), action: ItemAction::set_value(Value::new("")) }).collect();
        self.asker_writes(&project, &slug, &peek.id, &requester, &items)?;
        // Who asked and for what, from roll's own records: the page shows them beside the note,
        // which anyone with the link reads as written by them.
        peek.asked_by = match self.maker(&requester)? {
            crate::caller::Origin::Person(user) => self
                .workspace
                .members(roll_workspace::Scope::All, &project, false)
                .ok()
                .and_then(|m| m.into_iter().find(|m| m.user == user && !m.inactive).map(|m| m.handle))
                .unwrap_or(user),
            crate::caller::Origin::Operator => "the operator".into(),
            crate::caller::Origin::Gone => return Err(gone()),
        };
        peek.project = self.workspace.get(roll_workspace::Scope::All, &project).map(|p| p.name).unwrap_or_default();
        Ok(peek)
    }

    /// Whoever asked for request `id`, as they are now, if they may still write `items` there; else
    /// the request is closed (audited) and this is a 410 naming nothing of the project or of them
    /// to whoever has the link. Only an asker who's really gone or can't write closes it: when
    /// roll-access couldn't be asked (`maker_caller`'s lookups fail as errors of their own), the
    /// request stays open and the link is tried again.
    fn asker_writes(&self, project: &str, slug: &str, id: &str, requester: &str, items: &[Item]) -> Result<Caller> {
        let asker = self.maker_caller(requester, &format!("request:{id}")).and_then(|c| self.check_items(project, slug, items, &c).map(|_| c));
        match asker {
            Err(Error::Forbidden(_) | Error::NotFound(_)) => {
                let now = self.db.now_ms()?;
                let roll = Caller::consumer("roll:requests");
                self.db.write(|c| {
                    if c.execute("UPDATE value_requests SET seal_key = NULL, answers_left = 0, cancelled_at = ? WHERE id = ? AND seal_key IS NOT NULL", params![now, id])? == 1 {
                        let keys: Vec<String> = items.iter().map(|i| i.key.clone()).collect();
                        let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "value", "state": "cancelled" }));
                        let summary = format!("closed secret request {id}: {requester}, who asked, can't write it here any more");
                        audit::record_event(c, self.keys()?, project, &roll, "value_request.cancel", Some(slug), items.first().map(|i| i.path.as_str()), &keys, &summary, now, event)?;
                    }
                    Ok::<_, Error>(())
                })?;
                Err(Error::Gone("whoever asked for this can't write it here any more: this request can't be answered".into()))
            }
            r => r,
        }
    }

    /// Answer a request (public, by its answer token): every key it asks for, each in a box sealed
    /// to its key. It lands as a change, or a change request where the folder needs approval, with
    /// the answer claimed in that transaction.
    pub fn answer_value_request(&self, token: &str, a: Answer, ip: Option<String>) -> Result<()> {
        // Before any work: answering is public.
        if ip.as_deref().is_some_and(|ip| !self.answers.allow(&format!("ip:{}", crate::acme::rate_key(Some(ip))), ANSWERS_PER_IP)) {
            return Err(Error::TooMany("too many answers: try again in a minute".into()));
        }
        let hash = lookup(token)?;
        let now = self.db.now_ms()?;
        type Found = (String, String, String, String, String, String, Option<Vec<u8>>, i64, i64, Option<String>);
        let found: Option<Found> = self.db.read(|c| {
            c.query_row(
                "SELECT r.id, r.project_id, r.env_id, r.path, r.keys, r.created_by, r.seal_key, r.answers_left, r.expires_at, e.slug FROM value_requests r LEFT JOIN environments e ON e.id = r.env_id WHERE r.token_hash = ?",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )
            .optional()
        })?;
        let (id, project, env_id, path, keys, requester, sealed_key, left, expires_at, slug) = found.ok_or_else(unknown)?;
        let id = id.as_str();
        let (Some(sealed_key), Some(slug)) = (sealed_key, slug) else { return Err(gone()) };
        if left <= 0 || expires_at <= now {
            return Err(gone());
        }
        // The request's own count, in its row: shared by every node, and only an open request's.
        let attempts: i64 = self.db.write(|c| {
            c.execute(
                "UPDATE value_requests SET attempts = CASE WHEN attempts_from > ? THEN attempts + 1 ELSE 1 END, attempts_from = CASE WHEN attempts_from > ? THEN attempts_from ELSE ? END WHERE id = ?",
                params![now - 60_000, now - 60_000, now, id],
            )?;
            c.query_row("SELECT attempts FROM value_requests WHERE id = ?", [id], |r| r.get(0))
        })?;
        if attempts > ANSWERS_PER_REQUEST {
            return Err(Error::TooMany("too many answers: try again in a minute".into()));
        }
        let keys: Vec<String> = from_json(&keys);
        let mut asked = keys.clone();
        asked.sort();
        if !a.values.keys().eq(asked.iter()) {
            return Err(Error::BadRequest(format!("an answer has a value for each key asked for: {}", keys.join(", "))));
        }
        if a.values.values().any(|b| b.ct.len() > crate::shares::CIPHERTEXT_MAX) {
            return Err(Error::BadRequest(format!("a value is at most {} KiB", names::VALUE_MAX / 1024)));
        }
        let dek = self.project(&project)?;
        let secret = dek.open(&key_aad(&project, id), &sealed_key)?;
        let secret: Zeroizing<[u8; 32]> = Zeroizing::new(URL_SAFE_NO_PAD.decode(secret.expose()).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| Error::Internal(format!("{id}'s key doesn't decode")))?);
        let mut items = Vec::with_capacity(keys.len());
        for key in &keys {
            let plain = crypto::open_sealed(&secret, &answer_context(id, key), &a.values[key]).map_err(|_| Error::BadRequest(format!("the value for {key} doesn't open: seal it to this request's public key")))?;
            let value = std::str::from_utf8(&plain).map_err(|_| Error::BadRequest(format!("the value for {key} isn't UTF-8 text")))?;
            if value.is_empty() {
                return Err(Error::BadRequest(format!("the value for {key} is empty")));
            }
            let value = literal(value);
            names::value(&value)?;
            items.push(Item { path: path.clone(), key: key.clone(), owner: String::new(), action: ItemAction::set_value(Value::new(value)) });
        }
        let digests: Vec<String> = a.values.values().map(box_digest).collect();
        // As whoever asked, as they are now: no answer lands where they couldn't write (a demoted
        // admin, a member removed).
        let mut landing = self.asker_writes(&project, &slug, id, &requester, &items)?;
        landing.ip = ip.clone();
        let mut answerer = Caller::acting("request-link".into(), Arc::new(Everything));
        answerer.ip = ip;
        let claim = |c: &Conn<'_>, outcome: Json, summary: String| -> Result<()> {
            let landed: Option<String> = c.query_row("SELECT boxes FROM value_requests WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let mut boxes: Vec<String> = landed.map(|b| from_json(&b)).unwrap_or_default();
            if digests.iter().any(|d| boxes.contains(d)) {
                return Err(Error::Conflict("conflict", "this answer was already sent: seal each value afresh to answer again".into()));
            }
            boxes.extend(digests.iter().cloned());
            let n = c.execute(
                "UPDATE value_requests SET answers_left = answers_left - 1, answered_at = ?, outcome = ?, boxes = ?, seal_key = CASE WHEN answers_left <= 1 THEN NULL ELSE seal_key END
                 WHERE id = ? AND seal_key IS NOT NULL AND answers_left > 0 AND expires_at > ?",
                params![now, outcome.to_string(), json(&boxes), id, now],
            )?;
            if n != 1 {
                return Err(gone());
            }
            let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "value", "state": "answered" }));
            audit::record_event(c, self.keys()?, &project, &answerer, "value_request.answer", Some(&slug), Some(&path), &keys, &summary, now, event)
        };
        let message = format!("answer to secret request {id}, asked by {requester}");
        let landed = self.commit_then(&project, &slug, items.clone(), &[], crate::write::Via::Answer, &message, None, false, &landing, &|c, _, change, _| {
            claim(c, serde_json::json!({ "change": change.seq }), format!("answered secret request {id}: change #{} in {slug}", change.seq))?;
            notify_landed(c, self.web_url.as_deref(), &project, &env_id, &slug, &path, id, &requester, &keys, change.seq, now)
        });
        match landed {
            Ok(_) => Ok(()),
            // The folder needs approval: a change request instead, by whoever asked (an approver
            // other than them approves it); its own notice tells the approvers.
            Err(Error::Conflict("approval_required", _)) => {
                let mut asker = landing.clone();
                asker.principal = requester.clone();
                self.open_request_hooked(&project, &slug, &path, message, items, &[], None, &Default::default(), &asker, &|c, request| claim(c, serde_json::json!({ "request": request }), format!("answered secret request {id}: change request {request} in {slug}")))?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// A leaked answer token (found in a landing, or reported by GitHub's secret scanning): its
    /// request is cancelled, as a leaked grant is revoked. Says which request, if one was open.
    pub fn cancel_leaked_value_request(&self, token: &str, why: &str) -> Option<String> {
        let hash = lookup(token).ok()?;
        let now = self.db.now_ms().ok()?;
        let leak = Caller::acting("leak".into(), Arc::new(Everything));
        let r = self.db.write(|c| {
            let found: Option<(String, String, String, String, Option<String>)> = c
                .query_row(
                    "SELECT r.id, r.project_id, r.path, r.keys, e.slug FROM value_requests r LEFT JOIN environments e ON e.id = r.env_id WHERE r.token_hash = ? AND r.seal_key IS NOT NULL",
                    [&hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((id, project, path, keys, slug)) = found else { return Ok(None) };
            if c.execute("UPDATE value_requests SET seal_key = NULL, answers_left = 0, cancelled_at = ? WHERE id = ? AND seal_key IS NOT NULL", params![now, id])? != 1 {
                return Ok(None);
            }
            let keys: Vec<String> = from_json(&keys);
            let event = crate::events::Event::new(crate::events::Kind::RequestDecided, serde_json::json!({ "request": id, "type": "value", "state": "cancelled" }));
            audit::record_event(c, self.keys()?, &project, &leak, "value_request.cancel", slug.as_deref(), Some(&path), &keys, &format!("cancelled secret request {id}: its link was {why}"), now, event)?;
            Ok::<_, Error>(Some(format!("secret request {id}")))
        });
        r.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "cancelling a leaked secret request");
            None
        })
    }

    /// Drop the keys of expired requests (the sweeper).
    pub(crate) fn expire_value_requests(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        Ok(self.db.write(|c| c.execute("UPDATE value_requests SET seal_key = NULL WHERE seal_key IS NOT NULL AND expires_at <= ?", [now]))?)
    }
}

/// The environment's notice (its `notify_url`, when it has one) that an answer landed: key names
/// and the change, never a value.
#[allow(clippy::too_many_arguments)]
fn notify_landed(c: &Conn<'_>, web: Option<&str>, project: &str, env_id: &str, slug: &str, path: &str, id: &str, requester: &str, keys: &[String], seq: i64, now: i64) -> Result<()> {
    let notify: Option<i64> = c.query_row("SELECT 1 FROM environments WHERE id = ? AND notify_url IS NOT NULL", [env_id], |r| r.get(0)).optional()?;
    if notify.is_none() {
        return Ok(());
    }
    let link = web.map(|w| format!("{}/dashboard/projects/{project}/secrets?env={slug}", w.trim_end_matches('/')));
    let at = if path == "/" { slug.to_string() } else { format!("{slug}{path}") };
    let mut text = format!("roll secrets: secret request {id}, asked by {requester}, was answered: {} set in {at} (change #{seq}).", keys.join(", "));
    if let Some(l) = &link {
        text.push_str(&format!(" {l}"));
    }
    let slack = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body = serde_json::json!({ "text": slack, "content": text, "allowed_mentions": { "parse": [] }, "project": project, "environment": slug, "secret_request": { "id": id, "by": requester, "keys": keys, "path": path, "change": seq }, "link": link });
    crate::notices::queue_body(c, project, env_id, &body, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_the_answer_pages_box() {
        // `apps/dashboard/src/lib/secrets-ask.test.ts`: a fixed ephemeral key and nonce, sealed to
        // the request key whose secret is the bytes 1…32.
        let secret: [u8; 32] = std::array::from_fn(|i| i as u8 + 1);
        let b = Sealed { v: 1, epk: "E75P6uryBMf9M1j8nAByGIHRdCeBKCJ-xnTzf3_pe20".into(), nonce: "CQkJCQkJCQkJCQkJ".into(), ct: "1HuLapmEhhMzGSncJaIeQhH3fUE_nFEU".into() };
        assert_eq!(&*crypto::open_sealed(&secret, &answer_context("vrq_test", "VENDOR_KEY"), &b).unwrap(), b"fake-key");
        assert!(crypto::open_sealed(&secret, &answer_context("vrq_test", "OTHER"), &b).is_err());
    }
}
