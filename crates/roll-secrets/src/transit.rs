//! Encryption as a service (docs/secrets.md, "Encryption keys"), as Vault's Transit engine and
//! Infisical's KMS give: an app sends data and gets ciphertext back under a named key that never
//! leaves roll, so it can keep encrypted fields in its own database without holding a key.
//!
//! - A key is versioned: each version is 32 random bytes, sealed with the project's data key
//!   (bound to the key and version), so customer-managed keys cover it too. `rotate` adds a
//!   version that new encryptions use; older versions keep decrypting until `min_decrypt_version`
//!   retires them, and `rewrap` moves a ciphertext to the newest without showing its plaintext.
//! - A ciphertext is `roll:v<version>:<base64url(nonce ‖ AES-256-GCM)>`, with an optional
//!   `context` bound in (a row's id, say): the same ciphertext under another context won't open.
//! - `datakey` hands out a fresh data key and its ciphertext, for encrypting large data locally.
//! - Encrypting and rewrapping are `write`; decrypting and data keys are `reveal`, and audited.
//! - A key can be brought from outside (`key`, 32 bytes, on making or rotating: admin and reveal,
//!   since whoever knows a version computes everything encrypted, signed or HMACed under it), and
//!   brought again only into a key every version of which was brought, as Vault and AWS KMS take
//!   imported material only into imported keys. One from
//!   Vault's transit (`aes256-gcm96`, exported) names its Vault version, and Vault's own
//!   ciphertexts, `vault:v<n>:<base64>`, then decrypt under it (no context: Vault's AAD is empty)
//!   and rewrap into roll's form, so data encrypted before roll moves over without its plaintext
//!   leaving.
//! - Every version also signs (Ed25519) and computes HMAC-SHA256, each with its own key derived
//!   from the version's bytes (HKDF-SHA256, one label per use), so no use's output says anything
//!   about another's key. A signature is `roll:v<version>:<base64url>` over the input as given (no
//!   framing), so anyone with the public key (`…/public`: raw, PEM, JWK) verifies it with a stock
//!   Ed25519 library. Signing and HMAC are `write`; checking a signature is `read` (a public
//!   key's job); checking an HMAC is `write`, since it answers guesses about the input.

use crate::access::{Action, Caller, Scope};
use crate::crypto::{open_with, seal_with};
use crate::{Error, Result, Secrets, Value, audit, names};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS transit_keys (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    name TEXT NOT NULL,
    versions TEXT NOT NULL,
    min_decrypt_version INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (project_id, name)
) WITHOUT ROWID;
";

/// The most of one plaintext, and of one batch.
const ITEM_MAX: usize = 64 * 1024;
const BATCH_MAX: usize = 1000;
const BATCH_BYTES: usize = 4 << 20;

/// One version as stored: its key sealed with the project's data key.
#[derive(Serialize, Deserialize, Clone)]
struct Stored {
    v: u32,
    key: String,
    at: i64,
    /// Brought from outside rather than made here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    imported: bool,
    /// The Vault version it was, whose `vault:v<n>:` ciphertexts it opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault: Option<u32>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct KeyVersion {
    pub version: u32,
    pub created_at: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_version: Option<u32>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct TransitKey {
    pub id: String,
    pub name: String,
    pub latest_version: u32,
    pub min_decrypt_version: u32,
    pub versions: Vec<KeyVersion>,
    pub created_at: i64,
    pub created_by: String,
}

/// A key brought from outside: 32 bytes (base64), and the Vault version it was, if any.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BringKey {
    pub key: String,
    #[serde(default)]
    pub vault_version: Option<u32>,
}

/// A checked [`BringKey`]: never in a `Debug` or a log.
pub struct Brought {
    key: zeroize::Zeroizing<[u8; 32]>,
    vault: Option<u32>,
}

impl BringKey {
    pub fn check(self) -> Result<Brought> {
        let raw = zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(self.key.trim()).map_err(|_| Error::BadRequest("key is base64".into()))?);
        let key: [u8; 32] = raw.as_slice().try_into().map_err(|_| Error::BadRequest("key is 32 bytes (AES-256), base64".into()))?;
        if self.vault_version == Some(0) {
            return Err(Error::BadRequest("Vault's versions start at 1".into()));
        }
        Ok(Brought { key: zeroize::Zeroizing::new(key), vault: self.vault_version })
    }
}

fn vault_note(v: Option<u32>) -> String {
    v.map(|n| format!(" (Vault's version {n})")).unwrap_or_default()
}

/// One item to encrypt: base64 plaintext, and the context bound to it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plain {
    pub plaintext: String,
    #[serde(default)]
    pub context: Option<String>,
}

/// Never the plaintext.
impl std::fmt::Debug for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plain").field("plaintext", &"<redacted>").field("context", &self.context).finish()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cipher {
    pub ciphertext: String,
    #[serde(default)]
    pub context: Option<String>,
}

pub(crate) fn version_aad(project: &str, id: &str, v: u32) -> String {
    format!("roll-secrets:transit:{project}:{id}:{v}")
}

/// What a ciphertext is bound to besides its key: the context. Not the key's id, which a restore
/// into another project changes (the key's bytes, random per version, keep keys apart).
fn data_aad(context: Option<&str>) -> String {
    format!("roll-transit:v1:{}", context.unwrap_or(""))
}

fn check_name(n: &str) -> Result<()> {
    // Not `-…` nor `_all`: names a permission rule can list as written (docs/permissions.md).
    if n.is_empty() || n.len() > 64 || !n.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c)) || n.starts_with('-') || n == "_all" {
        return Err(Error::BadRequest("a key's name is letters, digits, - and _ (64 at most), not starting with - and not _all".into()));
    }
    Ok(())
}

fn check_context(c: Option<&str>) -> Result<()> {
    if c.is_some_and(|c| c.len() > 512) {
        return Err(Error::BadRequest("a context is 512 bytes at most".into()));
    }
    Ok(())
}

/// A ciphertext's version and bytes.
fn parse(ct: &str) -> Result<(u32, Vec<u8>)> {
    let bad = || Error::BadRequest("a ciphertext is roll:v<version>:<base64url>".into());
    let rest = ct.trim().strip_prefix("roll:v").ok_or_else(bad)?;
    let (v, b) = rest.split_once(':').ok_or_else(bad)?;
    Ok((v.parse().map_err(|_| bad())?, URL_SAFE_NO_PAD.decode(b).map_err(|_| bad())?))
}

/// One batch item's answer, or why it failed: a 400's words, which never hold an input.
pub type Item<T> = std::result::Result<T, String>;

/// A 400 fails one item of a batch; anything else (a damaged key, the store) fails the call.
fn item<T>(r: Result<T>) -> Result<Item<T>> {
    match r {
        Ok(t) => Ok(Ok(t)),
        Err(Error::BadRequest(m)) => Ok(Err(m)),
        Err(e) => Err(e),
    }
}

fn failed<T>(out: &Result<Vec<Item<T>>>, given: usize) -> usize {
    out.as_ref().map_or(given, |v| v.iter().filter(|r| r.is_err()).count())
}

/// A key's id, its versions as stored, and the oldest version that still decrypts. A version is
/// opened when a call first needs it (the newest to encrypt, the one a ciphertext names to
/// decrypt), not all of them on every call.
struct Opened {
    id: String,
    project: String,
    dek: crate::crypto::Dek,
    stored: Vec<Stored>,
    min: u32,
    /// (Vault version, roll version) for keys brought from Vault.
    vault: Vec<(u32, u32)>,
    open: std::cell::RefCell<Vec<(u32, zeroize::Zeroizing<[u8; 32]>)>>,
}

impl Opened {
    fn latest_version(&self) -> u32 {
        self.stored.last().expect("a key has a version").v
    }

    /// A version's key, opened once per call.
    fn open(&self, v: u32) -> Result<zeroize::Zeroizing<[u8; 32]>> {
        if let Some((_, k)) = self.open.borrow().iter().find(|(n, _)| *n == v) {
            return Ok(k.clone());
        }
        let damaged = || Error::Internal("a key version is damaged".into());
        let s = self.stored.iter().find(|s| s.v == v).ok_or_else(|| Error::BadRequest(format!("no version {v}")))?;
        let sealed = URL_SAFE_NO_PAD.decode(&s.key).map_err(|_| damaged())?;
        let raw = zeroize::Zeroizing::new(URL_SAFE_NO_PAD.decode(self.dek.open(&version_aad(&self.project, &self.id, v), &sealed)?.expose()).map_err(|_| damaged())?);
        let key: [u8; 32] = raw.as_slice().try_into().map_err(|_| damaged())?;
        let key = zeroize::Zeroizing::new(key);
        self.open.borrow_mut().push((v, key.clone()));
        Ok(key)
    }

    fn latest(&self) -> Result<(u32, zeroize::Zeroizing<[u8; 32]>)> {
        let v = self.latest_version();
        Ok((v, self.open(v)?))
    }

    /// Every version, opened (a backup, the public keys).
    fn all(&self) -> Result<Vec<(u32, zeroize::Zeroizing<[u8; 32]>)>> {
        self.stored.iter().map(|s| Ok((s.v, self.open(s.v)?))).collect()
    }

    /// Whether a version still decrypts and checks signatures.
    fn usable(&self, v: u32) -> bool {
        v >= self.min && self.stored.iter().any(|s| s.v == v)
    }

    fn version(&self, v: u32) -> Result<zeroize::Zeroizing<[u8; 32]>> {
        if v < self.min {
            return Err(Error::BadRequest(format!("version {v} is retired (the oldest that decrypts is {})", self.min)));
        }
        self.open(v)
    }

    fn encrypt(&self, plain: &[u8], context: Option<&str>) -> Result<String> {
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(seal_with(&key, &data_aad(context), plain))))
    }

    fn decrypt(&self, ct: &str, context: Option<&str>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        if let Some(rest) = ct.trim().strip_prefix("vault:v") {
            return self.decrypt_vault(rest, context);
        }
        let (v, raw) = parse(ct)?;
        let key = self.version(v)?;
        open_with(&key, &data_aad(context), &raw).map_err(|_| Error::BadRequest("the ciphertext doesn't open under this key and context".into()))
    }

    /// Vault's `vault:v<n>:<base64>` (aes256-gcm96: nonce, then ciphertext and tag; no AAD).
    fn decrypt_vault(&self, rest: &str, context: Option<&str>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let bad = || Error::BadRequest("a Vault ciphertext is vault:v<version>:<base64>".into());
        if context.is_some_and(|c| !c.is_empty()) {
            return Err(Error::BadRequest("Vault's derived keys (a context) aren't brought over: only its plain aes256-gcm96 keys".into()));
        }
        let (n, b) = rest.split_once(':').ok_or_else(bad)?;
        let n: u32 = n.parse().map_err(|_| bad())?;
        let raw = base64::engine::general_purpose::STANDARD.decode(b).map_err(|_| bad())?;
        let v = self.vault.iter().find(|(vv, _)| *vv == n).map(|(_, v)| *v).ok_or_else(|| Error::BadRequest(format!("no version of this key was Vault's version {n}: bring it with vault_version {n}")))?;
        let key = self.version(v)?;
        open_with(&key, "", &raw).map_err(|_| Error::BadRequest("the ciphertext doesn't open under this key".into()))
    }

    fn sign(&self, input: &[u8]) -> Result<String> {
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(signer(&key)?.sign(input).as_ref())))
    }

    /// Whether `sig` is this key's signature of `input`. A malformed one is an error; one by a
    /// retired or unknown version doesn't verify.
    fn verify(&self, input: &[u8], sig: &str) -> Result<bool> {
        let (v, raw) = parse(sig)?;
        if !self.usable(v) {
            return Ok(false);
        }
        let key = self.open(v)?;
        let public = ring::signature::KeyPair::public_key(&signer(&key)?).as_ref().to_vec();
        Ok(ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public).verify(input, &raw).is_ok())
    }

    fn hmac(&self, input: &[u8]) -> Result<String> {
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(ring::hmac::sign(&mac_key(&key), input).as_ref())))
    }

    fn hmac_verify(&self, input: &[u8], mac: &str) -> Result<bool> {
        let (v, raw) = parse(mac)?;
        if !self.usable(v) {
            return Ok(false);
        }
        let key = self.open(v)?;
        Ok(ring::hmac::verify(&mac_key(&key), input, &raw).is_ok())
    }
}

/// A use's own key, derived from a version's bytes.
fn derive(key: &[u8; 32], label: &str) -> zeroize::Zeroizing<[u8; 32]> {
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<sha2::Sha256>::new(None, key).expand(label.as_bytes(), out.as_mut()).expect("32 bytes is a valid HKDF-SHA256 length");
    out
}

fn signer(key: &[u8; 32]) -> Result<ring::signature::Ed25519KeyPair> {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(derive(key, "roll-transit:v1:ed25519").as_ref()).map_err(|_| Error::Internal("a signing key didn't derive".into()))
}

fn mac_key(key: &[u8; 32]) -> ring::hmac::Key {
    ring::hmac::Key::new(ring::hmac::HMAC_SHA256, derive(key, "roll-transit:v1:hmac-sha256").as_ref())
}

/// One input to sign or HMAC (base64).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub input: String,
}

/// An input and the signature (or HMAC) to check against it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    pub input: String,
    #[serde(alias = "hmac")]
    pub signature: String,
}

/// A version's public signing key, as raw base64, SPKI PEM and a JWK (`kid`: `<name>:v<version>`).
#[derive(Debug, Serialize)]
pub struct PublicKey {
    pub version: u32,
    pub public_key: String,
    pub pem: String,
    pub jwk: Json,
}

fn decode_input(i: &str) -> Result<Vec<u8>> {
    let raw = base64::engine::general_purpose::STANDARD.decode(i).map_err(|_| Error::BadRequest("input is base64".into()))?;
    if raw.len() > ITEM_MAX {
        return Err(Error::BadRequest(format!("an input is {} KiB at most", ITEM_MAX / 1024)));
    }
    Ok(raw)
}

impl Secrets {
    fn transit_open(&self, project: &str, name: &str) -> Result<Opened> {
        let dek = self.project(project)?;
        let row: Option<(String, String, i64)> = self.db.read(|c| c.query_row("SELECT id, versions, min_decrypt_version FROM transit_keys WHERE project_id = ? AND name = ?", [project, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
        let (id, versions, min) = row.ok_or_else(|| Error::NotFound(format!("no key {name}")))?;
        let stored: Vec<Stored> = serde_json::from_str(&versions).map_err(|_| Error::Internal("a key's versions aren't JSON".into()))?;
        if stored.is_empty() {
            return Err(Error::Internal("a key has no version".into()));
        }
        let vault = stored.iter().filter_map(|s| Some((s.vault?, s.v))).collect();
        Ok(Opened { id, project: project.to_string(), dek, stored, min: min as u32, vault, open: Default::default() })
    }

    /// One key as listed, read from its row (an admin call's answer).
    fn transit_key(&self, project: &str, name: &str) -> Result<TransitKey> {
        let row = self.db.read(|c| {
            c.query_row("SELECT id, versions, min_decrypt_version, created_at, created_by FROM transit_keys WHERE project_id = ? AND name = ?", [project, name], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()
        })?;
        let (id, versions, min, created_at, created_by) = row.ok_or_else(|| Error::NotFound(format!("no key {name}")))?;
        Ok(listed(id, name.to_string(), &versions, min, created_at, created_by))
    }

    /// A new version's key, sealed for the store: random, or the one brought.
    fn transit_version(&self, project: &str, id: &str, v: u32, brought: Option<&Brought>) -> Result<Stored> {
        let dek = self.project(project)?;
        let mut key = zeroize::Zeroizing::new([0u8; 32]);
        match brought {
            Some(b) => key.copy_from_slice(b.key.as_ref()),
            None => getrandom::fill(key.as_mut()).map_err(|e| Error::Internal(e.to_string()))?,
        }
        let sealed = dek.seal(&version_aad(project, id, v), &Value::new(URL_SAFE_NO_PAD.encode(key.as_ref())));
        Ok(Stored { v, key: URL_SAFE_NO_PAD.encode(sealed), at: self.db.now_ms()?, imported: brought.is_some(), vault: brought.and_then(|b| b.vault) })
    }

    /// The project's keys the caller may read: all of them with read on the project, else those
    /// its grant names (403 when that's none).
    pub fn transit_keys(&self, project: &str, caller: &Caller) -> Result<Vec<TransitKey>> {
        let whole = caller.allows(Action::Read, &Scope::project(project));
        if !whole && !caller.grants.sees(project) {
            caller.need(Action::Read, &Scope::project(project))?;
        }
        self.project(project)?;
        let keys: Vec<TransitKey> = self.db.read(|c| -> Result<Vec<TransitKey>> {
            Ok(c.query("SELECT id, name, versions, min_decrypt_version, created_at, created_by FROM transit_keys WHERE project_id = ? ORDER BY name", [project], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get(4)?, r.get(5)?))
            })?
            .into_iter()
            .map(|(id, name, versions, min, created_at, created_by)| listed(id, name, &versions, min, created_at, created_by))
            .collect())
        })?;
        if whole {
            return Ok(keys);
        }
        let keys: Vec<TransitKey> = keys.into_iter().filter(|k| caller.grants.reaches_key(Action::Read, project, &k.name)).collect();
        if keys.is_empty() {
            caller.need(Action::Read, &Scope::project(project))?;
        }
        Ok(keys)
    }

    pub fn add_transit_key(&self, project: &str, name: &str, brought: Option<Brought>, caller: &Caller) -> Result<TransitKey> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if brought.is_some() {
            caller.need_key(Action::Reveal, project, name)?;
        }
        check_name(name)?;
        self.project(project)?;
        let id = names::new_id("tk", 16);
        let first = self.transit_version(project, &id, 1, brought.as_ref())?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM transit_keys WHERE project_id = ? AND name = ?", [project, name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("a key named {name} exists")));
            }
            c.execute(
                "INSERT INTO transit_keys (id, project_id, name, versions, min_decrypt_version, created_at, created_by) VALUES (?, ?, ?, ?, 1, ?, ?)",
                params![id, project, name, serde_json::to_string(&[&first]).expect("JSON"), now, caller.did()],
            )?;
            let what = if first.imported { "brought" } else { "made" };
            audit::record(c, self.keys()?, project, caller, "transit.add", None, None, &[], &format!("{what} encryption key {name}{}", vault_note(first.vault)), now)
        })?;
        self.transit_key(project, name)
    }

    /// A new version that encryptions use from now on.
    pub fn rotate_transit_key(&self, project: &str, name: &str, brought: Option<Brought>, caller: &Caller) -> Result<TransitKey> {
        caller.need_key(Action::Admin, project, name)?;
        if brought.is_some() {
            caller.need_key(Action::Reveal, project, name)?;
        }
        let (id, latest, vault) = self.transit_open(project, name).map(|o| (o.id.clone(), o.latest_version(), o.vault))?;
        if let Some(n) = brought.as_ref().and_then(|b| b.vault)
            && vault.iter().any(|(vv, _)| *vv == n)
        {
            return Err(Error::Conflict("exists", format!("{name} already has Vault's version {n}")));
        }
        let next = self.transit_version(project, &id, latest + 1, brought.as_ref())?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let versions: String = c.query_row("SELECT versions FROM transit_keys WHERE id = ?", [&id], |r| r.get(0))?;
            let mut stored: Vec<Stored> = serde_json::from_str(&versions).map_err(|_| Error::Internal("a key's versions aren't JSON".into()))?;
            // Another rotation got there first: keep its version, not two of the same number.
            if stored.last().map(|s| s.v) != Some(latest) {
                return Err(Error::Conflict("stale", format!("{name} was rotated meanwhile")));
            }
            // A version roll made is one nobody outside knows: bringing one in after it would let
            // whoever brought it compute everything encrypted from then on.
            if next.imported && !stored.iter().all(|s| s.imported) {
                return Err(Error::Conflict("conflict", format!("{name} has a version roll made: bring a key as a new key, not into this one")));
            }
            stored.push(next.clone());
            c.execute("UPDATE transit_keys SET versions = ? WHERE id = ?", params![serde_json::to_string(&stored).expect("JSON"), id])?;
            let how = if next.imported { "brought a key for" } else { "rotated" };
            audit::record(c, self.keys()?, project, caller, "transit.rotate", None, None, &[], &format!("{how} encryption key {name}, version {}{}", next.v, vault_note(next.vault)), now)
        })?;
        self.transit_key(project, name)
    }

    /// Retire every version older than `min` (it no longer decrypts; ciphertexts under it should
    /// be rewrapped first).
    pub fn set_min_decrypt_version(&self, project: &str, name: &str, min: u32, caller: &Caller) -> Result<TransitKey> {
        caller.need_key(Action::Admin, project, name)?;
        let latest = self.transit_open(project, name)?.latest_version();
        if !(1..=latest).contains(&min) {
            return Err(Error::BadRequest(format!("min_decrypt_version is 1–{latest}")));
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            c.execute("UPDATE transit_keys SET min_decrypt_version = ? WHERE project_id = ? AND name = ?", params![min, project, name])?;
            audit::record(c, self.keys()?, project, caller, "transit.config", None, None, &[], &format!("encryption key {name} decrypts from version {min}"), now)
        })?;
        self.transit_key(project, name)
    }

    /// Delete a key for good: what it encrypted can't be decrypted again. `confirm` repeats its name.
    pub fn delete_transit_key(&self, project: &str, name: &str, confirm: &str, caller: &Caller) -> Result<()> {
        caller.need_key(Action::Admin, project, name)?;
        if confirm != name {
            return Err(Error::BadRequest(format!("deleting {name} makes everything it encrypted unreadable for good: confirm with its name")));
        }
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if c.execute("DELETE FROM transit_keys WHERE project_id = ? AND name = ?", [project, name])? == 0 {
                return Err(Error::NotFound(format!("no key {name}")));
            }
            audit::record(c, self.keys()?, project, caller, "transit.delete", None, None, &[], &format!("deleted encryption key {name}"), now)
        })
    }

    /// Each item's ciphertext, or why that item failed (a batch answers per item).
    pub fn transit_encrypt(&self, project: &str, name: &str, items: Vec<Plain>, caller: &Caller) -> Result<Vec<Item<String>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.plaintext.len()))?;
        let key = self.transit_open(project, name)?;
        let one = |i: &Plain| {
            check_context(i.context.as_deref())?;
            let plain = zeroize::Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(&i.plaintext).map_err(|_| Error::BadRequest("plaintext is base64".into()))?);
            if plain.len() > ITEM_MAX {
                return Err(Error::BadRequest(format!("a plaintext is {} KiB at most", ITEM_MAX / 1024)));
            }
            key.encrypt(&plain, i.context.as_deref())
        };
        items.iter().map(|i| item(one(i))).collect()
    }

    pub fn transit_decrypt(&self, project: &str, name: &str, items: Vec<Cipher>, caller: &Caller) -> Result<Vec<Item<Value>>> {
        caller.need_key(Action::Reveal, project, name)?;
        batch_limits(items.iter().map(|i| i.ciphertext.len()))?;
        let key = self.transit_open(project, name)?;
        let one = |i: &Cipher| {
            check_context(i.context.as_deref())?;
            let plain = key.decrypt(&i.ciphertext, i.context.as_deref())?;
            Ok(Value::new(base64::engine::general_purpose::STANDARD.encode(plain.as_slice())))
        };
        let out: Result<Vec<Item<Value>>> = items.iter().map(|i| item(one(i))).collect();
        // A failure is audited too: probing contexts or ciphertexts leaves a trace.
        let (given, failed) = (items.len(), failed(&out, items.len()));
        let summary = match failed {
            0 => format!("decrypted {} with {name}", crate::write::plural(given, "ciphertext")),
            f if f == given => format!("failed to decrypt with {name} ({} given)", crate::write::plural(given, "ciphertext")),
            f => format!("decrypted {} of {} with {name}; {f} failed", given - f, crate::write::plural(given, "ciphertext")),
        };
        self.audit_now(project, caller, "transit.decrypt", None, None, &[], &summary);
        out
    }

    /// Re-encrypt under the newest version, without the plaintext leaving roll.
    pub fn transit_rewrap(&self, project: &str, name: &str, items: Vec<Cipher>, caller: &Caller) -> Result<Vec<Item<String>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.ciphertext.len()))?;
        let key = self.transit_open(project, name)?;
        let one = |i: &Cipher| {
            check_context(i.context.as_deref())?;
            let plain = key.decrypt(&i.ciphertext, i.context.as_deref())?;
            key.encrypt(&plain, i.context.as_deref())
        };
        let out: Result<Vec<Item<String>>> = items.iter().map(|i| item(one(i))).collect();
        let (given, failed) = (items.len(), failed(&out, items.len()));
        if failed > 0 {
            let what = if failed == given { crate::write::plural(given, "ciphertext") } else { format!("{failed} of {}", crate::write::plural(given, "ciphertext")) };
            self.audit_now(project, caller, "transit.rewrap", None, None, &[], &format!("failed to rewrap {what} with {name}"));
        }
        out
    }

    /// A fresh 256-bit data key and its ciphertext under this key, for envelope encryption done
    /// locally: keep the ciphertext, decrypt it when the data must be read.
    pub fn transit_datakey(&self, project: &str, name: &str, context: Option<String>, caller: &Caller) -> Result<Json> {
        caller.need_key(Action::Reveal, project, name)?;
        check_context(context.as_deref())?;
        let key = self.transit_open(project, name)?;
        let mut data = zeroize::Zeroizing::new([0u8; 32]);
        getrandom::fill(data.as_mut()).map_err(|e| Error::Internal(e.to_string()))?;
        let ciphertext = key.encrypt(data.as_ref(), context.as_deref())?;
        self.audit_now(project, caller, "transit.datakey", None, None, &[], &format!("made a data key with {name}"));
        Ok(json!({ "plaintext": base64::engine::general_purpose::STANDARD.encode(data.as_ref()), "ciphertext": ciphertext }))
    }
}

impl Secrets {
    pub fn transit_sign(&self, project: &str, name: &str, items: Vec<Input>, caller: &Caller) -> Result<Vec<Item<String>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.sign(&b)))).collect()
    }

    pub fn transit_verify(&self, project: &str, name: &str, items: Vec<Signed>, caller: &Caller) -> Result<Vec<Item<bool>>> {
        caller.need_key(Action::Read, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len() + i.signature.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.verify(&b, &i.signature)))).collect()
    }

    pub fn transit_hmac(&self, project: &str, name: &str, items: Vec<Input>, caller: &Caller) -> Result<Vec<Item<String>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.hmac(&b)))).collect()
    }

    pub fn transit_hmac_verify(&self, project: &str, name: &str, items: Vec<Signed>, caller: &Caller) -> Result<Vec<Item<bool>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len() + i.signature.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.hmac_verify(&b, &i.signature)))).collect()
    }

    /// Every version's public signing key, retired ones too (old signatures may still need
    /// checking elsewhere).
    pub fn transit_public(&self, project: &str, name: &str, caller: &Caller) -> Result<Vec<PublicKey>> {
        caller.need_key(Action::Read, project, name)?;
        let key = self.transit_open(project, name)?;
        key.all()?
            .iter()
            .map(|(v, k)| {
                let raw = ring::signature::KeyPair::public_key(&signer(k)?).as_ref().to_vec();
                // SPKI for Ed25519 (RFC 8410): a fixed 12-byte header, then the key.
                let mut der = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
                der.extend_from_slice(&raw);
                let b64 = base64::engine::general_purpose::STANDARD.encode(&der);
                Ok(PublicKey {
                    version: *v,
                    public_key: base64::engine::general_purpose::STANDARD.encode(&raw),
                    pem: format!("-----BEGIN PUBLIC KEY-----\n{b64}\n-----END PUBLIC KEY-----\n"),
                    jwk: json!({ "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(&raw), "kid": format!("{name}:v{v}"), "alg": "EdDSA", "use": "sig" }),
                })
            })
            .collect()
    }
}

/// A key in a backup (backup.rs): its versions' bytes, in an archive sealed to its taker's key, so
/// a restore opens what it encrypted. Its `Debug` names versions, never their bytes.
#[derive(Serialize, Deserialize)]
pub struct ArchivedKey {
    pub name: String,
    pub min_decrypt_version: u32,
    /// (version, key as base64url, made at)
    pub versions: Vec<(u32, String, i64)>,
    /// (version, Vault version) for versions brought from Vault.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vault: Vec<(u32, u32)>,
    /// Versions brought from outside (Vault's or not).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported: Vec<u32>,
}

impl std::fmt::Debug for ArchivedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchivedKey")
            .field("name", &self.name)
            .field("min_decrypt_version", &self.min_decrypt_version)
            .field("versions", &self.versions.iter().map(|(v, _, at)| (v, "[redacted]", at)).collect::<Vec<_>>())
            .field("vault", &self.vault)
            .field("imported", &self.imported)
            .finish()
    }
}

impl Secrets {
    pub(crate) fn transit_export(&self, project: &str) -> Result<Vec<ArchivedKey>> {
        let names: Vec<String> = self.db.read(|c| c.query("SELECT name FROM transit_keys WHERE project_id = ? ORDER BY name", [project], |r| r.get(0)))?;
        let mut out = vec![];
        for name in names {
            let o = self.transit_open(project, &name)?;
            let imported = o.stored.iter().filter(|s| s.imported).map(|s| s.v).collect();
            let versions = o.all()?.iter().zip(&o.stored).map(|((v, k), s)| (*v, URL_SAFE_NO_PAD.encode(k.as_ref()), s.at)).collect();
            out.push(ArchivedKey { name, min_decrypt_version: o.min, versions, vault: o.vault.iter().map(|(vv, v)| (*v, *vv)).collect(), imported });
        }
        Ok(out)
    }

    /// Load archived keys; a name the project already has is a warning, not a second key.
    pub(crate) fn transit_import(&self, project: &str, keys: Vec<ArchivedKey>, caller: &Caller) -> Result<Vec<String>> {
        let dek = self.project(project)?;
        let now = self.db.now_ms()?;
        let mut warnings = vec![];
        for k in keys {
            // As if made here: a name a rule can list as written.
            if check_name(&k.name).is_err() {
                warnings.push(format!("encryption key {:?}: not a name roll takes, left out", k.name));
                continue;
            }
            let id = names::new_id("tk", 16);
            let mut stored = vec![];
            for (v, key, at) in &k.versions {
                let sealed = dek.seal(&version_aad(project, &id, *v), &Value::new(key.clone()));
                let vault = k.vault.iter().find(|(rv, _)| rv == v).map(|(_, vv)| *vv);
                stored.push(Stored { v: *v, key: URL_SAFE_NO_PAD.encode(sealed), at: *at, imported: vault.is_some() || k.imported.contains(v), vault });
            }
            if stored.is_empty() {
                continue;
            }
            let done = self.db.write(|c| {
                if c.query_row("SELECT 1 FROM transit_keys WHERE project_id = ? AND name = ?", [project, k.name.as_str()], |_| Ok(())).optional()?.is_some() {
                    return Ok::<_, Error>(false);
                }
                c.execute(
                    "INSERT INTO transit_keys (id, project_id, name, versions, min_decrypt_version, created_at, created_by) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![id, project, k.name, serde_json::to_string(&stored).expect("JSON"), k.min_decrypt_version, now, caller.did()],
                )?;
                Ok(true)
            })?;
            if !done {
                warnings.push(format!("encryption key {}: the project has one by that name", k.name));
            }
        }
        Ok(warnings)
    }
}

/// A key as listed: its versions' numbers and dates, never their bytes.
fn listed(id: String, name: String, versions: &str, min: i64, created_at: i64, created_by: String) -> TransitKey {
    let versions: Vec<KeyVersion> = serde_json::from_str::<Vec<Stored>>(versions).unwrap_or_default().into_iter().map(|s| KeyVersion { version: s.v, created_at: s.at, imported: s.imported, vault_version: s.vault }).collect();
    TransitKey { id, name, latest_version: versions.last().map_or(0, |v| v.version), min_decrypt_version: min as u32, versions, created_at, created_by }
}

fn batch_limits(sizes: impl Iterator<Item = usize>) -> Result<()> {
    let sizes: Vec<usize> = sizes.collect();
    if sizes.is_empty() || sizes.len() > BATCH_MAX || sizes.iter().sum::<usize>() > BATCH_BYTES {
        return Err(Error::BadRequest(format!("1–{BATCH_MAX} items, {} MiB at most in all", BATCH_BYTES >> 20)));
    }
    Ok(())
}
