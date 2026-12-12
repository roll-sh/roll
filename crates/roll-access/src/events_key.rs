//! MCP Events' webhook signing key (SEP-3415, "Server identity"; docs/mcp.md, "Events"): beside
//! each delivery's `v1,` HMAC (the subscription's secret, which its receiver holds too) roll adds
//! `v1a,`, an Ed25519 signature only roll can make, so a gateway can tell a delivery is roll's.
//! The public halves are on the server card (`roll_mcp::card`), the origin the client already
//! connects to.
//!
//! - **A key of its own:** never the audit digests' key (audit_chain.rs) nor roll secrets'
//!   issuer's, so a leak of one forges nothing the others sign. Sealed (AES-256-GCM) under a key
//!   derived from `ROLL_SECRET_KEY` with its own label, bound to its kid and public half; a row a
//!   database writer added doesn't open and is never used or published.
//! - **Made on first use** (rolld's sweep at start, or the first delivery), shared by every node
//!   through the database.
//! - **Rotated as roll's other signing keys are**, on the audit key's schedule
//!   (`ROLL_SECRETS_AUDIT_KEY_ROTATE_DAYS`, 90 days), the issuer's way: the next key is published
//!   [`PUBLISH_AHEAD_MS`] before it signs (receivers cache the card), and the one it replaces stays
//!   published [`RETIRE_AFTER_MS`] after that.
//!
//! Without `ROLL_SECRET_KEY` there's no key: deliveries carry the HMAC only.

use crate::{Access, Error, Result};
use base64::Engine as _;
use code_sql::{Conn, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mcp_events_keys (
    kid TEXT PRIMARY KEY,
    sealed TEXT NOT NULL,
    x TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    signs_from INTEGER NOT NULL,
    retired_at INTEGER
) WITHOUT ROWID;
";

/// Days between scheduled rotations: the audit digests' key's.
pub const ROTATE_DAYS: i64 = crate::audit_chain::ROTATE_DAYS;
/// How long the next key is on the card before it signs: the card is cached (an hour), and a
/// receiver may keep it longer.
pub const PUBLISH_AHEAD_MS: i64 = 2 * 86_400_000;
/// How long a replaced key stays on the card after the next one starts signing: past a delivery's
/// 5-minute freshness window, with a day's margin for receivers that check later.
pub const RETIRE_AFTER_MS: i64 = 86_400_000;

/// What sealing the signing keys needs of the deployment key: the current one's seals, the
/// previous and next ones' open too, while a rotation runs. Never printed.
#[derive(Clone)]
pub struct EventsKey(Arc<roll_keyring::Ring<roll_crypto::ring::aead::LessSafeKey>>);

impl std::fmt::Debug for EventsKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventsKey(..)")
    }
}

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

impl EventsKey {
    /// From the deployment key (`ROLL_SECRET_KEY`, at least 32 characters, as the audit key's).
    pub fn new(secret: &str) -> Option<EventsKey> {
        Some(EventsKey(Arc::new(roll_keyring::Ring::of(EventsKey::derive(secret)?))))
    }

    /// From the deployment key rolld holds (`ROLL_SECRET_KEY`, a wrapped or a sealed one).
    pub fn with_keys(keys: &roll_keyring::DeploymentKeys) -> Option<EventsKey> {
        Some(EventsKey(Arc::new(keys.ring(|k| EventsKey::derive(k).ok_or(())).ok()?)))
    }

    fn derive(secret: &str) -> Option<roll_crypto::ring::aead::LessSafeKey> {
        let secret = secret.trim();
        if secret.len() < 32 {
            return None;
        }
        let root = roll_crypto::ring::hmac::Key::new(roll_crypto::ring::hmac::HMAC_SHA256, secret.as_bytes());
        let seal = roll_crypto::ring::hmac::sign(&root, b"roll-access:mcp-events-key:v1");
        Some(roll_crypto::ring::aead::LessSafeKey::new(roll_crypto::ring::aead::UnboundKey::new(&roll_crypto::ring::aead::AES_256_GCM, seal.as_ref()).ok()?))
    }

    fn seal(&self, aad: &str, plain: &[u8]) -> Result<String> {
        use roll_crypto::ring::rand::SecureRandom as _;
        let failed = || Error::Internal("sealing the MCP Events signing key failed".into());
        let mut nonce = [0u8; 12];
        roll_crypto::ring::rand::SystemRandom::new().fill(&mut nonce).map_err(|_| failed())?;
        let mut buf = plain.to_vec();
        self.0.sealing().seal_in_place_append_tag(roll_crypto::ring::aead::Nonce::assume_unique_for_key(nonce), roll_crypto::ring::aead::Aad::from(aad.as_bytes()), &mut buf).map_err(|_| failed())?;
        Ok(format!("v1:{}", b64(&[&nonce[..], &buf].concat())))
    }

    fn open(&self, aad: &str, sealed: &str) -> Option<Vec<u8>> {
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(sealed.strip_prefix("v1:")?).ok()?;
        if raw.len() < 12 + 16 {
            return None;
        }
        let (nonce, ct) = raw.split_at(12);
        self.0.open(|k| {
            let mut buf = ct.to_vec();
            k.open_in_place(roll_crypto::ring::aead::Nonce::try_assume_unique_for_key(nonce).ok()?, roll_crypto::ring::aead::Aad::from(aad.as_bytes()), &mut buf).ok().map(|p| p.to_vec())
        })
    }
}

/// The key that signs deliveries now: its kid and pair. Prints its kid only.
#[derive(Clone)]
pub struct Signer {
    pub kid: String,
    pair: Arc<roll_crypto::ring::signature::Ed25519KeyPair>,
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Signer({})", self.kid)
    }
}

impl Signer {
    /// Standard Webhooks' asymmetric signature (`v1a,<base64 Ed25519>`) over what `v1,` signs:
    /// `id.timestamp.body`.
    pub fn sign(&self, msg_id: &str, timestamp: i64, body: &[u8]) -> String {
        let mut msg = format!("{msg_id}.{timestamp}.").into_bytes();
        msg.extend_from_slice(body);
        format!("v1a,{}", base64::engine::general_purpose::STANDARD.encode(self.pair.sign(&msg).as_ref()))
    }
}

struct KeyRow {
    kid: String,
    sealed: String,
    x: String,
    signs_from: i64,
}

fn aad(kid: &str, x: &str) -> String {
    format!("roll-access:mcp-events-key:{kid}:{x}")
}

/// Live rows (not retired), the latest to sign first.
fn live_rows(c: &Conn<'_>) -> code_sql::Result<Vec<KeyRow>> {
    c.query("SELECT kid, sealed, x, signs_from FROM mcp_events_keys WHERE retired_at IS NULL ORDER BY signs_from DESC, created_at DESC, kid", (), |r| Ok(KeyRow { kid: r.get(0)?, sealed: r.get(1)?, x: r.get(2)?, signs_from: r.get(3)? }))
}

/// The row's pair when the row is roll's: it opens with the deployment key, bound to its kid and
/// public half, and is the private half of `x`.
fn open_row(key: &EventsKey, r: &KeyRow) -> Option<roll_crypto::ring::signature::Ed25519KeyPair> {
    use roll_crypto::ring::signature::KeyPair as _;
    let pair = roll_crypto::ring::signature::Ed25519KeyPair::from_pkcs8(&key.open(&aad(&r.kid, &r.x), &r.sealed)?).ok()?;
    (b64(pair.public_key().as_ref()) == r.x).then_some(pair)
}

/// roll's live rows; one that isn't roll's is left out with a warning naming its kid.
fn rolls(key: &EventsKey, rows: Vec<KeyRow>) -> Vec<(KeyRow, roll_crypto::ring::signature::Ed25519KeyPair)> {
    rows.into_iter()
        .filter_map(|r| match open_row(key, &r) {
            Some(p) => Some((r, p)),
            None => {
                tracing::warn!(kid = %r.kid, "an MCP Events signing key row isn't roll's (its private key doesn't open with the deployment key, or isn't the row's public key): it's not used or published");
                None
            }
        })
        .collect()
}

fn new_row(key: &EventsKey, signs_from: i64) -> Result<KeyRow> {
    use roll_crypto::ring::signature::KeyPair as _;
    let failed = || Error::Internal("making the MCP Events signing key failed".into());
    let der = roll_crypto::ring::signature::Ed25519KeyPair::generate_pkcs8(&roll_crypto::ring::rand::SystemRandom::new()).map_err(|_| failed())?;
    let pair = roll_crypto::ring::signature::Ed25519KeyPair::from_pkcs8(der.as_ref()).map_err(|_| failed())?;
    let (kid, x) = (crate::new_id("mek"), b64(pair.public_key().as_ref()));
    Ok(KeyRow { sealed: key.seal(&aad(&kid, &x), der.as_ref())?, kid, x, signs_from })
}

fn insert(c: &Conn<'_>, r: &KeyRow, now: i64) -> code_sql::Result<usize> {
    c.execute("INSERT INTO mcp_events_keys (kid, sealed, x, created_at, signs_from, retired_at) VALUES (?, ?, ?, ?, ?, NULL)", params![r.kid, r.sealed, r.x, now, r.signs_from])
}

impl Access {
    /// The key that signs deliveries at `now` (the database's clock): the latest of roll's live
    /// keys whose time has come, made (signing at once) when roll has none. `None` without
    /// `ROLL_SECRET_KEY`.
    pub fn events_signer(&self) -> Result<Option<Signer>> {
        let Some(key) = &self.config.events_key else { return Ok(None) };
        let now = self.store.db.now_ms()?;
        if let Some((r, pair)) = rolls(key, self.store.db.read(live_rows)?).into_iter().find(|(r, _)| r.signs_from <= now) {
            return Ok(Some(Signer { kid: r.kid, pair: Arc::new(pair) }));
        }
        let row = new_row(key, now)?;
        // Another node may make one too: both are published, the latest signs, and the next
        // rotation retires the other.
        self.store.db.write(|c| insert(c, &row, now))?;
        tracing::info!(kid = %row.kid, "the MCP Events signing key is made");
        let pair = open_row(key, &row).ok_or_else(|| Error::Internal("the new MCP Events signing key doesn't open".into()))?;
        Ok(Some(Signer { kid: row.kid, pair: Arc::new(pair) }))
    }

    /// The server card's `signingKeys`: a JWK Set of roll's live keys (the one signing, the next
    /// before it signs, the one it replaced during its grace). `None` without `ROLL_SECRET_KEY`.
    pub fn events_signing_keys(&self) -> Result<Option<Value>> {
        let Some(key) = &self.config.events_key else { return Ok(None) };
        let keys: Vec<Value> = rolls(key, self.store.db.read(live_rows)?).into_iter().map(|(r, _)| json!({ "kty": "OKP", "crv": "Ed25519", "x": r.x, "kid": r.kid, "alg": "EdDSA", "use": "sig" })).collect();
        Ok(Some(json!({ "keys": keys })))
    }

    /// [`Self::sweep_events_key_at`] now, rotating every `rotate_days`.
    pub fn sweep_events_key(&self, rotate_days: i64) -> Result<()> {
        self.sweep_events_key_at(self.store.db.now_ms()?, rotate_days * 86_400_000)
    }

    /// The key's schedule at `now` (tests move the clock): made when there's none; the next one
    /// published once the one signing is `rotate_ms` old less [`PUBLISH_AHEAD_MS`], signing from
    /// that much later; a replaced one retired [`RETIRE_AFTER_MS`] after its successor signs. The
    /// insert is the claim, in a write that finds no key waiting: a second node keeps its own out.
    pub fn sweep_events_key_at(&self, now: i64, rotate_ms: i64) -> Result<()> {
        let Some(key) = self.config.events_key.clone() else { return Ok(()) };
        let live = rolls(&key, self.store.db.read(live_rows)?);
        let current = live.iter().find(|(r, _)| r.signs_from <= now).map(|(r, _)| r.signs_from);
        let waiting = live.iter().any(|(r, _)| r.signs_from > now);
        let signs_from = match current {
            None if !waiting => Some(now),
            Some(at) if !waiting && at + rotate_ms - PUBLISH_AHEAD_MS <= now => Some(now + PUBLISH_AHEAD_MS),
            _ => None,
        };
        if let Some(from) = signs_from {
            let row = new_row(&key, from)?;
            let made = self.store.db.write(|c| {
                if rolls(&key, live_rows(c)?).iter().any(|(r, _)| r.signs_from > now || (current.is_none() && r.signs_from <= now)) {
                    return Ok::<_, Error>(false);
                }
                insert(c, &row, now)?;
                Ok(true)
            })?;
            if made {
                tracing::info!(kid = %row.kid, signs_from = from, "the MCP Events signing key: the next key is published");
            }
        }
        // Every key older than the latest one that has signed past the grace leaves the card.
        let live = rolls(&key, self.store.db.read(live_rows)?);
        if let Some((newest, _)) = live.iter().find(|(r, _)| r.signs_from + RETIRE_AFTER_MS <= now) {
            let cutoff = newest.signs_from;
            let n = self.store.db.write(|c| c.execute("UPDATE mcp_events_keys SET retired_at = ? WHERE retired_at IS NULL AND signs_from < ?", params![now, cutoff]))?;
            if n > 0 {
                tracing::info!(retired = n, "the MCP Events signing key: replaced keys left the server card");
            }
        }
        Ok(())
    }
}
