//! The audit log as a hash chain with signed digests (docs/permissions.md, "Tamper evidence"), as
//! CloudTrail's log file integrity validation: without them, someone who can write the database
//! could edit or delete rows and leave no trace. It's roll secrets' chain (`roll-secrets-chain`):
//! the same hash construction, digests, keys and walk, over rows of roll-access's own shape.
//!
//! - **One chain for the deployment** (named [`CHAIN`]): every node's rows are numbered `seq` 1, 2,
//!   3… and each stores `hash = H(previous hash, canonical(row))`, written in the row's own
//!   transaction. The number comes from the head (`audit_head`), taken in that transaction: on
//!   Postgres a batch first claims the chain (an advisory lock) and then the head's row lock,
//!   reading committed, so batches from several nodes queue rather than fork or re-run; SQLite has
//!   one writer. As roll secrets orders a project's chain across nodes.
//! - **The head's MAC**: an HMAC of `{seq, hash, start}` under a key derived from
//!   `ROLL_SECRET_KEY`, checked before the head moves and remade after: a database writer can
//!   recompute every hash, but can't move the head to match. A head that fails stays broken.
//! - **Digests**: every hour a digest row (`source: "audit"`, `decision: "digest"`) holds a JWS of
//!   the chain's head before it, signed with roll-access's own digest key (Ed25519, sealed with
//!   `ROLL_SECRET_KEY`; never roll secrets', so a leak of either forges nothing the other signs).
//!   Sinks get it like any other row.
//! - **Retention** cuts the chain only at a digest older than the log's days: the digest written in
//!   the cut's transaction signs where the log now starts, and the rows before it go afterwards, in
//!   batches.
//!
//! Without `ROLL_SECRET_KEY` nothing is chained (a chain with no key proves nothing to a database
//! writer): rows are written and pruned by age as before.

use crate::store::{AUDIT_COLUMNS, AuditEvent, audit_row};
use crate::{Error, Result};
use base64::Engine as _;
use code_sql::{Conn, Db, OptionalExtension, params};
use roll_secrets_chain::{self as chain, Digest, Gap, Keys, Linked, Verification, Walk};
use serde_json::{Value, json};
use std::sync::Arc;

/// The chain's name: what its digests sign as their `project`.
pub const CHAIN: &str = "access";
/// What a digest row's `source` is: no request writes it.
pub const DIGEST_SOURCE: &str = "audit";
/// How old the newest digest may be before `verify` calls the log `stale` (as roll secrets').
pub const STALE_MS: i64 = 2 * chain::DIGEST_EVERY_MS;
/// Days between scheduled rotations of the digest key: roll secrets' schedule
/// (`ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS`).
pub const ROTATE_DAYS: i64 = 90;
/// Rows removed per transaction below where the log starts.
const PRUNE_BATCH: i64 = 5_000;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS audit_head (
    id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    hash TEXT NOT NULL,
    at INTEGER NOT NULL,
    digest_seq INTEGER NOT NULL,
    digest_at INTEGER NOT NULL,
    start_seq INTEGER NOT NULL,
    mac TEXT
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS audit_keys (
    kid TEXT PRIMARY KEY,
    sealed TEXT NOT NULL,
    x TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    retired_at INTEGER
) WITHOUT ROWID;
";

/// The chain's columns on `audit` (older rows have none: they're unchained).
pub(crate) fn migrate(db: &Db) -> code_sql::Result<()> {
    for (col, ty) in [("seq", "INTEGER"), ("hash", "TEXT"), ("digest", "TEXT")] {
        if !db.has_column("audit", col)? {
            db.add_column("audit", col, ty)?;
        }
    }
    db.ensure_schema("CREATE UNIQUE INDEX IF NOT EXISTS audit_seq ON audit (seq);")
}

/// What the chain needs of `ROLL_SECRET_KEY`: the head's MAC key and the key the digest key is
/// sealed with, each derived under its own label. Never printed.
#[derive(Clone)]
pub struct AuditKey(Arc<Derived>);

struct Derived {
    mac: ring::hmac::Key,
    seal: ring::aead::LessSafeKey,
}

impl std::fmt::Debug for AuditKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuditKey(..)")
    }
}

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()
}

impl AuditKey {
    /// From the deployment key (`ROLL_SECRET_KEY`, at least 32 characters).
    pub fn new(secret: &str) -> Option<AuditKey> {
        let secret = secret.trim();
        if secret.len() < 32 {
            return None;
        }
        let root = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let derive = |label: &str| ring::hmac::sign(&root, label.as_bytes());
        let mac = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, derive("roll-access:audit-head:v1").as_ref());
        let seal = ring::aead::LessSafeKey::new(ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, derive("roll-access:audit-key:v1").as_ref()).ok()?);
        Some(AuditKey(Arc::new(Derived { mac, seal })))
    }

    fn mac(&self, msg: &[u8]) -> String {
        b64(ring::hmac::sign(&self.0.mac, msg).as_ref())
    }

    fn mac_ok(&self, msg: &[u8], tag: &str) -> bool {
        unb64(tag).is_some_and(|t| ring::hmac::verify(&self.0.mac, msg, &t).is_ok())
    }

    fn seal(&self, aad: &str, plain: &[u8]) -> String {
        use ring::rand::SecureRandom as _;
        let mut nonce = [0u8; 12];
        ring::rand::SystemRandom::new().fill(&mut nonce).expect("system randomness");
        let mut buf = plain.to_vec();
        self.0.seal.seal_in_place_append_tag(ring::aead::Nonce::assume_unique_for_key(nonce), ring::aead::Aad::from(aad.as_bytes()), &mut buf).expect("sealing");
        let mut out = nonce.to_vec();
        out.extend(buf);
        format!("v1:{}", b64(&out))
    }

    fn open(&self, aad: &str, sealed: &str) -> Option<Vec<u8>> {
        let raw = unb64(sealed.strip_prefix("v1:")?)?;
        if raw.len() < 12 + 16 {
            return None;
        }
        let (nonce, ct) = raw.split_at(12);
        let mut buf = ct.to_vec();
        let nonce = ring::aead::Nonce::try_assume_unique_for_key(nonce).ok()?;
        let plain = self.0.seal.open_in_place(nonce, ring::aead::Aad::from(aad.as_bytes()), &mut buf).ok()?;
        Some(plain.to_vec())
    }
}

/// What the head's MAC covers: the chain's last row, its hash and where the log starts. Its own
/// label, so a MAC of anything else never passes.
fn head_msg(seq: i64, hash: &str, start: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    chain::put(&mut out, "roll-access:audit-head:v1");
    chain::put(&mut out, hash);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&start.to_be_bytes());
    out
}

/// JSON as one text whatever order its objects were built or parsed in: keys sorted, at every
/// level, so a row's `args` and `rule` hash the same from the writer, the database and an export.
pub fn canon_json(v: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(&m[k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            scalar => out.push_str(&scalar.to_string()),
        }
    }
    let mut out = String::new();
    write(v, &mut out);
    out
}

/// Text as the row holds it: Postgres refuses a NUL, so the writer drops them (store.rs `text`).
fn clean(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\0') { s.replace('\0', "").into() } else { s.into() }
}

/// The bytes a row's hash covers: every field the API shows, as stored, each length-prefixed
/// (`roll_secrets_chain::put`), under the label `roll-access:audit:v1`, so neither chain's rows
/// pass as the other's. `rule` is the row's rule as JSON (an export's as it reads, so a newer
/// roll's rule hashes as written).
pub fn canonical(e: &AuditEvent, rule: Option<&Value>, seq: i64, digest: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    let s = |out: &mut Vec<u8>, v: &str| chain::put(out, &clean(v));
    let o = |out: &mut Vec<u8>, v: Option<&str>| chain::put_opt(out, v.map(clean).as_deref());
    chain::put(&mut out, "roll-access:audit:v1");
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&e.at.to_be_bytes());
    s(&mut out, &e.id);
    o(&mut out, e.grant_id.as_deref());
    o(&mut out, e.grant_name.as_deref());
    s(&mut out, &e.source);
    o(&mut out, e.tool.as_deref());
    s(&mut out, &e.method);
    s(&mut out, &e.route);
    o(&mut out, e.product.as_deref());
    o(&mut out, e.action.as_deref());
    o(&mut out, e.resource.as_deref());
    s(&mut out, &e.decision);
    o(&mut out, e.approval.as_deref());
    out.extend_from_slice(&i64::from(e.status).to_be_bytes());
    chain::put_opt(&mut out, e.args.as_ref().map(canon_json).as_deref());
    o(&mut out, e.ip.as_deref());
    out.extend_from_slice(&e.duration_ms.to_be_bytes());
    o(&mut out, e.client.as_deref());
    o(&mut out, e.user.as_deref());
    o(&mut out, e.connection.as_deref());
    chain::put_opt(&mut out, rule.map(canon_json).as_deref());
    chain::put_opt(&mut out, digest);
    out
}

/// A row's rule as JSON, as the writer hashes it.
fn rule_json(e: &AuditEvent) -> Option<Value> {
    e.rule.as_ref().and_then(|r| serde_json::to_value(r).ok())
}

/// A row with its place in the chain, as the chain reads it: from the database, or one line of an
/// export (`GET /v1/access/audit?format=jsonl`).
#[derive(Clone, Debug)]
pub struct ChainRow {
    pub event: AuditEvent,
    /// The rule as JSON, as stored (or as the export has it).
    pub rule: Option<Value>,
    pub seq: Option<i64>,
    pub hash: Option<String>,
    pub digest: Option<String>,
}

/// Every field an export's row has: [`ChainRow::from_export`] refuses a row with any other.
const FIELDS: &[&str] = &[
    "id", "at", "grant_id", "grant_name", "source", "tool", "method", "route", "product", "action", "resource", "decision", "approval", "status", "args", "ip", "duration_ms", "client", "user", "connection", "rule", "seq",
    "hash", "digest", "actor_handle", "resource_handle",
];

impl ChainRow {
    /// One line of an export, for checking offline. A field this version doesn't know is refused,
    /// never hashed without it: a newer roll may hash it, and leaving it out would call an honest
    /// row `edited`.
    pub fn from_export(line: &str) -> std::result::Result<ChainRow, String> {
        let mut v: Value = serde_json::from_str(line).map_err(|e| format!("not an audit row: {e}"))?;
        let Some(o) = v.as_object_mut() else { return Err("not an audit row".into()) };
        if let Some(k) = o.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("it has a field this roll doesn't know (`{k}`): the export is from a newer roll, so verify it with an up-to-date roll"));
        }
        let rule = o.remove("rule").filter(|r| !r.is_null());
        let seq = o.get("seq").and_then(Value::as_i64);
        let hash = o.get("hash").and_then(Value::as_str).map(String::from);
        let digest = o.get("digest").and_then(Value::as_str).map(String::from);
        let event: AuditEvent = serde_json::from_value(v).map_err(|e| format!("not an audit row: {e}"))?;
        Ok(ChainRow { event, rule, seq, hash, digest })
    }

    /// Whether it's a digest row: only roll writes the source.
    pub fn is_digest(&self) -> bool {
        self.event.source == DIGEST_SOURCE
    }

    /// Walk it: `false` once the walk is broken.
    pub fn push(&self, walk: &mut Walk<'_>, keys: &Keys) -> bool {
        let row = Linked { seq: self.seq, hash: self.hash.as_deref(), is_digest: self.is_digest(), digest: self.digest.as_deref() };
        let seq = self.seq.unwrap_or(0);
        walk.push_linked(row, |prev| chain::link_bytes(prev, &canonical(&self.event, self.rule.as_ref(), seq, self.digest.as_deref())), keys)
    }

    /// As an export's line has it: the row as the API shows it, with its place in the chain.
    pub fn to_json(&self) -> Value {
        let mut v = json!(self.event);
        if let Some(seq) = self.seq {
            v["seq"] = json!(seq);
            v["hash"] = json!(self.hash);
        }
        if let Some(d) = &self.digest {
            v["digest"] = json!(d);
        }
        v
    }
}

pub(crate) const CHAIN_COLUMNS: &str = "seq, hash, digest";

/// A row read with `SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS}`.
pub(crate) fn chain_row(r: &code_sql::Row<'_>) -> code_sql::Result<ChainRow> {
    let event = audit_row(r)?;
    let rule = r.get::<_, Option<String>>(20)?.and_then(|j| serde_json::from_str(&j).ok());
    Ok(ChainRow { event, rule, seq: r.get(21)?, hash: r.get(22)?, digest: r.get(23)? })
}

/// The head: (seq, hash, start, mac).
type Head = (i64, String, i64, Option<String>);

/// Add `rows` (each with its digest, if it's a digest row) to the end of the chain in the caller's
/// transaction, computed from the head as the database has it now (a write that re-runs computes
/// them again). `start` moves where the log starts (retention's cut). The last row's `seq`.
pub(crate) fn append(c: &Conn<'_>, key: &AuditKey, rows: &[(&AuditEvent, Option<&str>)], start: Option<i64>) -> Result<i64> {
    let n = rows.len() as i64;
    let at = rows.last().map_or(0, |(e, _)| e.at);
    // Batches from every node queue here (Postgres; SQLite has one writer anyway).
    c.claim("roll-access:audit-chain")?;
    let take = |c: &Conn<'_>| -> Result<Option<Head>> {
        Ok(c.query("UPDATE audit_head SET seq = seq + ?, at = ? WHERE id = ? RETURNING seq, hash, start_seq, mac", params![n, at, CHAIN], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.pop())
    };
    let (last, prev, was_start, tag) = match take(c)? {
        Some(h) => h,
        None => {
            // The chain's first row: rows from before it stay unchained.
            let tag = key.mac(&head_msg(0, "", 1));
            c.execute("INSERT OR IGNORE INTO audit_head (id, seq, hash, at, digest_seq, digest_at, start_seq, mac) VALUES (?, 0, '', ?, 0, 0, 1, ?)", params![CHAIN, at, tag])?;
            take(c)?.ok_or_else(|| Error::Internal("the audit chain's head vanished".into()))?
        }
    };
    let first = last - n + 1;
    let intact = tag.is_some_and(|t| key.mac_ok(&head_msg(first - 1, &prev, was_start), &t));
    if !intact {
        tracing::warn!("the access audit chain's head isn't one roll wrote (changed in the database): it stays broken and unsigned");
    }
    let start = start.unwrap_or(was_start);
    let mut hash = prev;
    let mut args: Vec<code_sql::Value> = Vec::with_capacity(rows.len() * 24);
    for ((e, digest), seq) in rows.iter().zip(first..) {
        hash = chain::link_bytes(&hash, &canonical(e, rule_json(e).as_ref(), seq, *digest));
        args.extend(crate::store::audit_values(e));
        args.extend([code_sql::Value::Int(seq), code_sql::Value::Text(hash.clone()), digest.map_or(code_sql::Value::Null, |d| code_sql::Value::Text(d.into()))]);
    }
    let marks = format!("({})", vec!["?"; 24].join(", "));
    c.execute(&format!("INSERT INTO audit ({}, {CHAIN_COLUMNS}) VALUES {}", crate::store::AUDIT_FIELDS, vec![marks.as_str(); rows.len()].join(", ")), args.as_slice())?;
    let tag = intact.then(|| key.mac(&head_msg(last, &hash, start)));
    c.execute("UPDATE audit_head SET hash = ?, start_seq = ?, mac = ? WHERE id = ?", params![hash, start, tag, CHAIN])?;
    Ok(last)
}

// ── the digest key ──

fn key_aad(kid: &str, x: &str) -> String {
    format!("roll-access:audit-key:{kid}:{x}")
}

struct KeyRow {
    kid: String,
    sealed: String,
    x: String,
    created_at: i64,
    retired_at: Option<i64>,
}

fn key_rows(c: &Conn<'_>) -> code_sql::Result<Vec<KeyRow>> {
    c.query("SELECT kid, sealed, x, created_at, retired_at FROM audit_keys ORDER BY created_at DESC, kid", (), |r| Ok(KeyRow { kid: r.get(0)?, sealed: r.get(1)?, x: r.get(2)?, created_at: r.get(3)?, retired_at: r.get(4)? }))
}

/// The row's key pair when the row is roll's: its private key opens with the deployment key, bound
/// to its kid and public half, and is the private half of `x`. A row a database writer added isn't.
fn open_key(key: &AuditKey, r: &KeyRow) -> Option<ring::signature::Ed25519KeyPair> {
    use ring::signature::KeyPair as _;
    let der = key.open(&key_aad(&r.kid, &r.x), &r.sealed)?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(&der).ok()?;
    (b64(pair.public_key().as_ref()) == r.x).then_some(pair)
}

fn new_key(key: &AuditKey, now: i64) -> Result<KeyRow> {
    use ring::signature::KeyPair as _;
    let failed = || Error::Internal("making the audit log's digest key failed".into());
    let der = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| failed())?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(der.as_ref()).map_err(|_| failed())?;
    let (kid, x) = (crate::new_id("adk"), b64(pair.public_key().as_ref()));
    Ok(KeyRow { sealed: key.seal(&key_aad(&kid, &x), der.as_ref()), kid, x, created_at: now, retired_at: None })
}

/// The key that signs now: the newest of roll's live keys, made when there's none, and replaced
/// (the old one retired, still published) once it's `rotate_ms` old. The write is the claim: two
/// nodes don't both rotate.
fn signer(db: &Db, key: &AuditKey, now: i64, rotate_ms: i64) -> Result<(String, ring::signature::Ed25519KeyPair)> {
    let rows = db.read(key_rows)?;
    let current = rows.iter().filter(|r| r.retired_at.is_none()).find_map(|r| open_key(key, r).map(|p| (r, p)));
    let was = current.as_ref().map(|(r, _)| r.kid.clone());
    if let Some((r, pair)) = current
        && r.created_at + rotate_ms > now
    {
        return Ok((r.kid.clone(), pair));
    }
    let row = new_key(key, now)?;
    let made = db.write(|c| {
        let newest = key_rows(c)?.into_iter().filter(|r| r.retired_at.is_none()).find(|r| open_key(key, r).is_some()).map(|r| r.kid);
        if newest != was {
            return Ok::<_, Error>(false);
        }
        c.execute("UPDATE audit_keys SET retired_at = ? WHERE retired_at IS NULL", [now])?;
        c.execute("INSERT INTO audit_keys (kid, sealed, x, created_at, retired_at) VALUES (?, ?, ?, ?, NULL)", params![row.kid, row.sealed, row.x, row.created_at])?;
        Ok(true)
    })?;
    if made {
        tracing::info!(kid = %row.kid, retired = ?was, "the access audit log's digest key is made");
        let pair = open_key(key, &row).ok_or_else(|| Error::Internal("the audit log's new digest key doesn't open".into()))?;
        return Ok((row.kid, pair));
    }
    // Another node rotated first: its key signs.
    let rows = db.read(key_rows)?;
    rows.iter().filter(|r| r.retired_at.is_none()).find_map(|r| open_key(key, r).map(|p| (r.kid.clone(), p))).ok_or_else(|| Error::Internal("no digest key opens".into()))
}

/// The digest JWKS: roll's digest keys (live and retired: their digests stay in the log), as
/// `roll_secrets_chain::Keys::from_jwks` reads them. A row that doesn't open isn't roll's.
fn jwks(db: &Db, key: &AuditKey) -> Result<Value> {
    let keys: Vec<Value> = db
        .read(key_rows)?
        .into_iter()
        .filter(|r| {
            let ok = open_key(key, r).is_some();
            if !ok {
                tracing::warn!(kid = %r.kid, "an access audit digest key row isn't roll's (its private key doesn't open with the deployment key, or isn't the row's public key): it's not trusted or published");
            }
            ok
        })
        .map(|r| json!({ "kty": "OKP", "crv": "Ed25519", "use": "sig", "alg": "EdDSA", "kid": r.kid, "x": r.x, "created_at": r.created_at, "retired_at": r.retired_at }))
        .collect();
    Ok(json!({ "keys": keys, "pulled": [] }))
}

// ── digests and retention ──

/// A digest row: roll's, about the chain itself.
fn digest_event(now: i64, through: i64, gap: bool) -> AuditEvent {
    AuditEvent {
        id: crate::new_id("aud"),
        at: now,
        grant_id: None,
        grant_name: None,
        source: DIGEST_SOURCE.into(),
        tool: None,
        method: "-".into(),
        route: chain::DIGEST.into(),
        product: Some("access".into()),
        action: None,
        resource: None,
        decision: "digest".into(),
        approval: None,
        status: 200,
        args: Some(if gap { json!({ "through": through, "gap": true }) } else { json!({ "through": through }) }),
        ip: None,
        duration_ms: 0,
        client: None,
        user: None,
        connection: None,
        rule: None,
    }
}

/// Sign a digest of the chain at `now` in the caller's transaction when one is due (hourly, or a
/// cut is due), cutting where the log starts at the newest digest older than `cutoff`. Whether one
/// was written.
fn write_digest(c: &Conn<'_>, key: &AuditKey, now: i64, cutoff: i64, sign: &dyn Fn(&Digest) -> String) -> Result<bool> {
    c.claim("roll-access:audit-chain")?;
    type Row = (i64, String, i64, i64, i64, i64, Option<String>);
    let Some((seq, hash, last_at, digest_seq, digest_at, start, tag)): Option<Row> =
        c.query_row("SELECT seq, hash, at, digest_seq, digest_at, start_seq, mac FROM audit_head WHERE id = ?", [CHAIN], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))).optional()?
    else {
        return Ok(false);
    };
    let cut: Option<i64> = c.query_row("SELECT MAX(seq) FROM audit WHERE source = ? AND at < ? AND seq > ?", params![DIGEST_SOURCE, cutoff, start], |r| r.get(0))?;
    if cut.is_none() && digest_at > now - chain::DIGEST_EVERY_MS {
        return Ok(false);
    }
    // Never sign a head changed outside roll: a sink would get roll's word for it.
    if !tag.is_some_and(|t| key.mac_ok(&head_msg(seq, &hash, start), &t)) {
        tracing::warn!("not signing the access audit log: its head isn't one roll wrote");
        c.execute("UPDATE audit_head SET digest_at = ? WHERE id = ?", params![now, CHAIN])?;
        return Ok(false);
    }
    // The newest digest the chain holds (with none, its first row): older than `verify` allows, or
    // not the one the head says roll last wrote, and the rows after it can't be vouched for.
    let last: Option<(i64, i64)> = c.query("SELECT seq, at FROM audit WHERE source = ? AND seq IS NOT NULL AND seq <= ? ORDER BY seq DESC LIMIT 1", params![DIGEST_SOURCE, seq], |r| Ok((r.get(0)?, r.get(1)?)))?.pop();
    let (after, since) = match last {
        Some(d) => d,
        None => (0, c.query_row("SELECT MIN(at) FROM audit WHERE seq IS NOT NULL", (), |r| r.get::<_, Option<i64>>(0))?.unwrap_or(now)),
    };
    let gap = (now - since > STALE_MS || after != digest_seq).then_some(Gap { after, since });
    if gap.is_some() {
        tracing::warn!(after, "the access audit log went unsigned past the stale limit, or its last digest is gone: the next digest records the gap");
    }
    let start = cut.unwrap_or(start);
    let e = digest_event(now, seq, gap.is_some());
    let jws = sign(&Digest { project: CHAIN.into(), seq, hash, last_at, at: now, start, gap });
    let own = append(c, key, &[(&e, Some(&jws))], Some(start))?;
    c.execute("UPDATE audit_head SET digest_seq = ?, digest_at = ? WHERE id = ?", params![own, now, CHAIN])?;
    Ok(true)
}

impl crate::Store {
    /// The sweeper (every node, every few minutes): a signed digest when one is due, and the cut
    /// retention makes at a digest older than `keep_days`; then the rows before where the log
    /// starts, in batches. Whether a digest was written.
    pub fn sweep_audit_chain(&self, keep_days: i64, rotate_days: i64) -> Result<bool> {
        self.sweep_audit_chain_at(self.db.now_ms()?, keep_days * 86_400_000, rotate_days * 86_400_000)
    }

    /// [`crate::Store::sweep_audit_chain`] at `now`, keeping `keep_ms` (tests move the clock).
    #[doc(hidden)]
    pub fn sweep_audit_chain_at(&self, now: i64, keep_ms: i64, rotate_ms: i64) -> Result<bool> {
        let Some(key) = self.audit_key.clone() else { return Ok(false) };
        let due: bool = self.db.read(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM audit_head h WHERE h.id = ? AND (h.digest_at <= ? OR EXISTS (SELECT 1 FROM audit a WHERE a.source = ? AND a.at < ? AND a.seq > h.start_seq))",
                params![CHAIN, now - chain::DIGEST_EVERY_MS, DIGEST_SOURCE, now - keep_ms],
                |r| r.get::<_, i64>(0),
            )
        })? > 0;
        let wrote = if due {
            let (kid, pair) = signer(&self.db, &key, now, rotate_ms)?;
            let sign = |d: &Digest| chain::sign(&kid, &pair, d);
            self.db.write_with(code_sql::Isolation::ReadCommitted, |c| write_digest(c, &key, now, now - keep_ms, &sign))?
        } else {
            false
        };
        self.prune_below_start()?;
        Ok(wrote)
    }

    /// Rows before where the log starts (retention cut there), a batch at a time.
    fn prune_below_start(&self) -> Result<()> {
        let Some(start) = self.db.read(|c| c.query_row("SELECT start_seq FROM audit_head WHERE id = ?", [CHAIN], |r| r.get::<_, i64>(0)).optional())? else { return Ok(()) };
        loop {
            let n = self.db.write(|c| Ok::<_, Error>(c.execute("DELETE FROM audit WHERE id IN (SELECT id FROM audit WHERE seq < ? ORDER BY seq LIMIT ?)", params![start, PRUNE_BATCH])?))?;
            if (n as i64) < PRUNE_BATCH {
                return Ok(());
            }
        }
    }

    /// `GET /v1/access/audit/digests`: the head, the digest JWKS and the newest digests (at most
    /// `limit`), what `roll mcp audit verify` checks an export with. `chained: false` without
    /// `ROLL_SECRET_KEY`.
    pub fn audit_digests(&self, limit: i64) -> Result<Value> {
        let Some(key) = self.audit_key.clone() else {
            return Ok(json!({ "chain": CHAIN, "chained": false, "head": null, "jwks": { "keys": [], "pulled": [] }, "digests": [] }));
        };
        type Row = (i64, String, i64, i64, i64, Option<String>);
        let head: Option<Row> = self.db.read(|c| c.query_row("SELECT seq, hash, at, start_seq, digest_at, mac FROM audit_head WHERE id = ?", [CHAIN], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).optional())?;
        let head = head.map(|(seq, hash, at, start, digest_at, mac)| {
            let intact = mac.is_some_and(|t| key.mac_ok(&head_msg(seq, &hash, start), &t));
            json!({ "seq": seq, "hash": hash, "at": at, "start": start, "signed_at": digest_at, "intact": intact })
        });
        let digests: Vec<Value> = self.db.read(|c| {
            c.query(
                &format!("SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS} FROM audit WHERE source = ? AND seq IS NOT NULL ORDER BY seq DESC LIMIT ?"),
                params![DIGEST_SOURCE, limit.clamp(1, 1000)],
                chain_row,
            )
        })?
        .iter()
        .map(|r| json!({ "seq": r.seq, "at": r.event.at, "digest": r.digest, "hash": r.hash }))
        .collect();
        Ok(json!({ "chain": CHAIN, "chained": true, "head": head, "jwks": jwks(&self.db, &key)?, "digests": digests }))
    }

    /// Walk the chain as stored and check its digests, its head and its age: where it breaks, if it
    /// does. What `roll mcp audit verify` checks against an export, with the head's MAC and the
    /// unchained rows only the server can see.
    pub fn verify_audit_chain(&self) -> Result<Verification> {
        let Some(key) = self.audit_key.clone() else { return Err(Error::BadRequest("the audit log isn't chained on this server (it needs ROLL_SECRET_KEY)".into())) };
        let keys = Keys::from_jwks(&[jwks(&self.db, &key)?]);
        let head: Option<Head> = self.db.read(|c| c.query_row("SELECT seq, hash, start_seq, mac FROM audit_head WHERE id = ?", [CHAIN], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        let (upto, start) = head.as_ref().map_or((0, 1), |h| (h.0, h.2));
        let mut walk = Walk::new(CHAIN, true);
        let mut after = start - 1;
        loop {
            let rows = self.db.read(|c| c.query(&format!("SELECT {AUDIT_COLUMNS}, {CHAIN_COLUMNS} FROM audit WHERE seq > ? AND seq <= ? ORDER BY seq LIMIT ?"), params![after, upto, PRUNE_BATCH], chain_row))?;
            for r in &rows {
                if !r.push(&mut walk, &keys) {
                    return Ok(walk.finish());
                }
                after = r.seq.unwrap_or(after);
            }
            if (rows.len() as i64) < PRUNE_BATCH {
                break;
            }
        }
        if let Some((seq, hash, start, tag)) = head {
            if !tag.is_some_and(|t| key.mac_ok(&head_msg(seq, &hash, start), &t)) {
                walk.broken(Some(seq), "head", "the chain's head isn't one roll wrote: rows were cut from the end or rewritten, and the head moved to match".into());
            }
            check_head(&mut walk, seq, &hash);
        }
        // A row without a place written after the chain began was added outside it.
        let late: i64 = self.db.read(|c| c.query_row("SELECT COUNT(*) FROM audit WHERE seq IS NULL AND at > (SELECT COALESCE(MIN(at), 0) FROM audit WHERE seq IS NOT NULL) AND EXISTS (SELECT 1 FROM audit WHERE seq IS NOT NULL)", (), |r| r.get(0)))?;
        if late > 0 {
            walk.broken(None, "unchained", format!("{late} rows written after the chain began outside it"));
        }
        let now = self.db.now_ms()?;
        let signed = match walk.v.signed_at {
            Some(at) => Some(at),
            None => self.db.read(|c| c.query_row("SELECT MIN(at) FROM audit WHERE seq IS NOT NULL", (), |r| r.get::<_, Option<i64>>(0)))?,
        };
        if let Some(at) = signed.filter(|at| now - at > STALE_MS) {
            walk.broken(None, "stale", format!("roll last signed the log {} hours ago (it signs hourly): what's after #{} isn't vouched for", (now - at) / 3_600_000, walk.v.through.unwrap_or(0)));
        }
        Ok(walk.finish())
    }
}

/// After a walk to the head: rows gone from the end (the head still counts them), or a chain
/// that doesn't end in the head's hash.
pub fn check_head(walk: &mut Walk<'_>, seq: i64, hash: &str) {
    let walked = walk.v.head.unwrap_or(0);
    if walked < seq {
        walk.broken(Some(walked + 1), "truncated", format!("rows #{}–#{seq} are missing from the end", walked + 1));
    } else if walked == seq && walk.last_hash() != Some(hash) {
        walk.broken(Some(seq), "rewritten", format!("the log through #{seq} isn't the one roll wrote"));
    }
}
