//! A request that its client names (`Idempotency-Key`) is the same one each time it's sent.
//!
//! What a landing writes is decided once: the revision it's based on, and its author with the time. They're kept with the key before
//! anything is written, so the same request makes the same changeset again, on any node and whatever became of the first; and the store
//! knows a changeset that landed ([`code_store::Store::landing_of`]).

use crate::model::RepoRow;
use crate::{Caller, Code, Error, Result};
use axum::http::HeaderMap;
use code_sql::{OptionalExtension, params};
use code_store::{ChangesetId, Landed, Signature};
use serde_json::Value;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS named_requests (
    repo_id TEXT NOT NULL,
    caller TEXT NOT NULL,
    name TEXT NOT NULL,
    -- SHA-256 of the request: another one under the same name is refused.
    request BLOB NOT NULL,
    base TEXT,
    author BLOB NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, caller, name)
);
CREATE INDEX IF NOT EXISTS named_requests_at ON named_requests (repo_id, at);
";

/// How long a name is kept: a client sends its request again within minutes.
const KEPT_MS: i64 = 86_400_000;

/// What a named request writes with, each time it's sent.
pub(crate) struct First {
    pub base: Option<ChangesetId>,
    pub author: Signature,
}

/// The request's `Idempotency-Key`.
pub(crate) fn name(headers: &HeaderMap) -> Result<Option<String>> {
    let Some(v) = headers.get("idempotency-key") else { return Ok(None) };
    match v.to_str() {
        Ok(k) if (1..=200).contains(&k.len()) => Ok(Some(k.to_string())),
        _ => Err(Error::Invalid("Idempotency-Key is 1–200 printable ASCII characters".into())),
    }
}

/// A request's own hash, whatever order its fields came in.
fn hash(body: &Value) -> Vec<u8> {
    use roll_crypto::sha2::{Digest, Sha256};
    // (What it is and its length first: no two requests read the same.)
    fn part(h: &mut Sha256, what: u8, bytes: &[u8]) {
        h.update([what]);
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    }
    fn feed(h: &mut Sha256, v: &Value) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                h.update(b"{");
                for k in keys {
                    part(h, b's', k.as_bytes());
                    feed(h, &m[k]);
                }
                h.update(b"}");
            }
            Value::Array(a) => {
                h.update(b"[");
                a.iter().for_each(|v| feed(h, v));
                h.update(b"]");
            }
            Value::String(s) => part(h, b's', s.as_bytes()),
            v => part(h, b'v', v.to_string().as_bytes()),
        }
    }
    let mut h = Sha256::new();
    feed(&mut h, body);
    h.finalize().to_vec()
}

/// Whose names they are: by id, which stays when a name changes.
fn whose(caller: &Caller) -> String {
    match caller {
        Caller::Admin => "admin".into(),
        Caller::Owner { bot: Some(b), .. } => format!("bot:{}", b.bot.id),
        Caller::Owner { id, .. } => format!("owner:{id}"),
        Caller::App { id, .. } => format!("app:{id}"),
        Caller::Anonymous => "anonymous".into(),
    }
}

impl Code {
    /// What the request `name` of `caller` writes with: `now`, or what it was when it first came.
    pub(crate) fn first(&self, r: &RepoRow, caller: &Caller, name: &str, body: &Value, now: First) -> Result<First> {
        let (whose, request, at) = (whose(caller), hash(body), code_store::now_ms());
        let base = now.base.as_ref().map(crate::cs_id);
        let (known, base, author) = self.db.sql().write(|c| {
            c.execute("DELETE FROM named_requests WHERE repo_id = ? AND at < ?", params![r.id, at - KEPT_MS])?;
            c.execute(
                "INSERT INTO named_requests (repo_id, caller, name, request, base, author, at) VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (repo_id, caller, name) DO NOTHING",
                params![r.id, whose, name, &request[..], base, &now.author.0[..], at],
            )?;
            c.query_row("SELECT request, base, author FROM named_requests WHERE repo_id = ? AND caller = ? AND name = ?", params![r.id, whose, name], |r| {
                Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Vec<u8>>(2)?))
            })
        })?;
        if known != request {
            return Err(Error::Coded(422, "idempotency_key_reused", format!("Idempotency-Key {name} was used for another request: give each request a key of its own")));
        }
        let base = base.map(|b| self.store.resolve_or_404(&r.id, &b)).transpose()?;
        Ok(First { base, author: Signature(author.into()) })
    }

    /// The landing of `cs` on `branch`, if it landed: by itself, or (on the default branch) as the change it became.
    pub(crate) fn landing_of(&self, r: &RepoRow, branch: &str, cs: &ChangesetId) -> Result<Option<Landed>> {
        if let Some(l) = self.store.landing_of(&r.id, branch, cs)? {
            return Ok(Some(l));
        }
        if branch != r.default_branch {
            return Ok(None);
        }
        let as_change: Option<String> = self
            .db
            .sql()
            .query_row(
                "SELECT landed_as FROM changes WHERE repo_id = ? AND head = ? AND state = 'landed' AND landed_as IS NOT NULL ORDER BY number DESC LIMIT 1",
                params![r.id, crate::cs_id(cs)],
                |r| r.get(0),
            )
            .optional()?;
        let Some(landed) = as_change.map(|l| self.store.resolve(&r.id, &l)).transpose()?.flatten() else { return Ok(None) };
        Ok(self.store.landing_of(&r.id, branch, &landed)?)
    }

    /// Held while a named request lands: the same one sent twice at once goes one after the other.
    pub(crate) fn named_lock(&self, r: &RepoRow, name: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.named_locks.lock();
        locks.retain(|_, l| std::sync::Arc::strong_count(l) > 1);
        locks.entry(format!("{}/{name}", r.id)).or_default().clone()
    }
}
