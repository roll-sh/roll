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
//! - A key can instead be RSA (2048, 3072, 4096) or ECDSA P-256 (`type`, as Vault's transit names
//!   them; transit_asym.rs): each version a private key made here, signing RS256/PS256 or ES256
//!   (and RSA encrypting with OAEP), on aws-lc (its FIPS module in a FIPS build).
//! - `auto_rotate_period` rotates a key on a schedule (an hour at least, as Vault's): the sweeper
//!   claims a due key in a write, makes the version, then adds it in a second write, audited.

use crate::access::{Action, Caller, Scope};
use crate::crypto::{open_with, seal_with};
pub use crate::transit_asym::{KeyType, SignOptions};
use crate::transit_asym as asym;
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
    #[serde(rename = "type")]
    pub key_type: KeyType,
    /// Seconds between automatic rotations; 0 when it rotates only by hand.
    pub auto_rotate_period: u64,
    /// When the sweeper next rotates it (unix ms), with a period.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_rotation: Option<i64>,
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
    kind: KeyType,
    dek: crate::crypto::Dek,
    stored: Vec<Stored>,
    min: u32,
    /// (Vault version, roll version) for keys brought from Vault.
    vault: Vec<(u32, u32)>,
    open: std::cell::RefCell<Vec<(u32, zeroize::Zeroizing<Vec<u8>>)>>,
}

impl Opened {
    fn latest_version(&self) -> u32 {
        self.stored.last().expect("a key has a version").v
    }

    /// A version's bytes, opened once per call: 32 for AES, a PKCS#8 private key otherwise.
    fn open_bytes(&self, v: u32) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        if let Some((_, k)) = self.open.borrow().iter().find(|(n, _)| *n == v) {
            return Ok(k.clone());
        }
        let damaged = || Error::Internal("a key version is damaged".into());
        let s = self.stored.iter().find(|s| s.v == v).ok_or_else(|| Error::BadRequest(format!("no version {v}")))?;
        let sealed = URL_SAFE_NO_PAD.decode(&s.key).map_err(|_| damaged())?;
        let raw = zeroize::Zeroizing::new(URL_SAFE_NO_PAD.decode(self.dek.open(&version_aad(&self.project, &self.id, v), &sealed)?.expose()).map_err(|_| damaged())?);
        self.open.borrow_mut().push((v, raw.clone()));
        Ok(raw)
    }

    /// An AES version's 32 bytes.
    fn open(&self, v: u32) -> Result<zeroize::Zeroizing<[u8; 32]>> {
        let raw = self.open_bytes(v)?;
        let key: [u8; 32] = raw.as_slice().try_into().map_err(|_| Error::Internal("a key version is damaged".into()))?;
        Ok(zeroize::Zeroizing::new(key))
    }

    fn aes(&self) -> bool {
        self.kind == KeyType::Aes256Gcm96
    }

    fn latest(&self) -> Result<(u32, zeroize::Zeroizing<[u8; 32]>)> {
        let v = self.latest_version();
        Ok((v, self.open(v)?))
    }

    /// Every version's bytes, opened (a backup, the public keys).
    fn all(&self) -> Result<Vec<(u32, zeroize::Zeroizing<Vec<u8>>)>> {
        self.stored.iter().map(|s| Ok((s.v, self.open_bytes(s.v)?))).collect()
    }

    /// Whether a version still decrypts and checks signatures.
    fn usable(&self, v: u32) -> bool {
        v >= self.min && self.stored.iter().any(|s| s.v == v)
    }

    fn check_version(&self, v: u32) -> Result<()> {
        if v < self.min {
            return Err(Error::BadRequest(format!("version {v} is retired (the oldest that decrypts is {})", self.min)));
        }
        Ok(())
    }

    fn version(&self, v: u32) -> Result<zeroize::Zeroizing<[u8; 32]>> {
        self.check_version(v)?;
        self.open(v)
    }

    fn encrypt(&self, plain: &[u8], context: Option<&str>) -> Result<String> {
        if !self.aes() {
            let v = self.latest_version();
            return Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(asym::encrypt(self.kind, &self.open_bytes(v)?, plain, context)?)));
        }
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(seal_with(&key, &data_aad(context), plain))))
    }

    fn decrypt(&self, ct: &str, context: Option<&str>) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        if let Some(rest) = ct.trim().strip_prefix("vault:v") {
            return self.decrypt_vault(rest, context);
        }
        let (v, raw) = parse(ct)?;
        if !self.aes() {
            self.check_version(v)?;
            return asym::decrypt(self.kind, &self.open_bytes(v)?, &raw, context);
        }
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

    fn sign(&self, input: &[u8], o: &SignOptions) -> Result<String> {
        if !self.aes() {
            let v = self.latest_version();
            return Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(asym::sign(self.kind, &self.open_bytes(v)?, o, input)?)));
        }
        asym::no_options(o)?;
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(signer(&key)?.sign(input).as_ref())))
    }

    /// Whether `sig` is this key's signature of `input`. A malformed one is an error; one by a
    /// retired or unknown version doesn't verify.
    fn verify(&self, input: &[u8], sig: &str, o: &SignOptions) -> Result<bool> {
        if self.aes() {
            asym::no_options(o)?;
        }
        let (v, raw) = parse(sig)?;
        if !self.usable(v) {
            return Ok(false);
        }
        if !self.aes() {
            return asym::verify(self.kind, &self.open_bytes(v)?, o, input, &raw);
        }
        let key = self.open(v)?;
        let public = roll_crypto::ring::signature::KeyPair::public_key(&signer(&key)?).as_ref().to_vec();
        Ok(roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ED25519, public).verify(input, &raw).is_ok())
    }

    fn hmac_only(&self) -> Result<()> {
        if !self.aes() {
            return Err(Error::BadRequest(format!("HMACs are an aes256-gcm96 key's: a {} key signs (…/sign)", self.kind.name())));
        }
        Ok(())
    }

    fn hmac(&self, input: &[u8]) -> Result<String> {
        self.hmac_only()?;
        let (v, key) = self.latest()?;
        Ok(format!("roll:v{v}:{}", URL_SAFE_NO_PAD.encode(roll_crypto::ring::hmac::sign(&mac_key(&key), input).as_ref())))
    }

    fn hmac_verify(&self, input: &[u8], mac: &str) -> Result<bool> {
        self.hmac_only()?;
        let (v, raw) = parse(mac)?;
        if !self.usable(v) {
            return Ok(false);
        }
        let key = self.open(v)?;
        Ok(roll_crypto::ring::hmac::verify(&mac_key(&key), input, &raw).is_ok())
    }
}

/// A use's own key, derived from a version's bytes.
fn derive(key: &[u8; 32], label: &str) -> zeroize::Zeroizing<[u8; 32]> {
    let mut out = zeroize::Zeroizing::new([0u8; 32]);
    roll_crypto::kdf::hkdf_sha256(None, key, label.as_bytes(), out.as_mut());
    out
}

fn signer(key: &[u8; 32]) -> Result<roll_crypto::ring::signature::Ed25519KeyPair> {
    roll_crypto::ring::signature::Ed25519KeyPair::from_seed_unchecked(derive(key, "roll-transit:v1:ed25519").as_ref()).map_err(|_| Error::Internal("a signing key didn't derive".into()))
}

fn mac_key(key: &[u8; 32]) -> roll_crypto::ring::hmac::Key {
    roll_crypto::ring::hmac::Key::new(roll_crypto::ring::hmac::HMAC_SHA256, derive(key, "roll-transit:v1:hmac-sha256").as_ref())
}

/// One input to sign or HMAC (base64).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub input: String,
    #[serde(default)]
    pub hash_algorithm: Option<String>,
    #[serde(default)]
    pub signature_algorithm: Option<String>,
    #[serde(default)]
    pub marshaling_algorithm: Option<String>,
}

impl Input {
    fn options(&self) -> SignOptions {
        SignOptions { hash_algorithm: self.hash_algorithm.clone(), signature_algorithm: self.signature_algorithm.clone(), marshaling_algorithm: self.marshaling_algorithm.clone() }
    }
}

/// An input and the signature (or HMAC) to check against it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed {
    pub input: String,
    #[serde(alias = "hmac")]
    pub signature: String,
    #[serde(default)]
    pub hash_algorithm: Option<String>,
    #[serde(default)]
    pub signature_algorithm: Option<String>,
    #[serde(default)]
    pub marshaling_algorithm: Option<String>,
}

impl Signed {
    fn options(&self) -> SignOptions {
        SignOptions { hash_algorithm: self.hash_algorithm.clone(), signature_algorithm: self.signature_algorithm.clone(), marshaling_algorithm: self.marshaling_algorithm.clone() }
    }
}

/// HMACs take no signing options.
fn no_hmac_options(o: &SignOptions) -> Result<()> {
    if o.hash_algorithm.is_some() || o.signature_algorithm.is_some() || o.marshaling_algorithm.is_some() {
        return Err(Error::BadRequest("an HMAC is HMAC-SHA256: it takes no hash_algorithm, signature_algorithm or marshaling_algorithm".into()));
    }
    Ok(())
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

/// The shortest `auto_rotate_period`, Vault's: an hour.
const PERIOD_MIN: u64 = 3600;
/// The longest: Vault sets none; a century keeps every date in range.
const PERIOD_MAX: u64 = 100 * 365 * 86_400;
/// How long the sweeper's claim on a due key holds before another node may take it (an RSA-4096
/// version takes seconds to make).
const ROTATE_CLAIM_MS: i64 = 10 * 60_000;
/// A scheduled rotation that failed is tried again after an hour, doubling, never later than the
/// key's period.
const ROTATE_RETRY_MS: i64 = 3_600_000;
/// Who rotates a key on its schedule, in the audit log.
const AUTO_ROTATION: &str = "roll:transit-auto-rotate";

/// Vault's `auto_rotate_period`: seconds, or a duration such as `24h` or `30d` (`s`, `m`, `h`,
/// `d`); 0 rotates only by hand.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Period {
    Seconds(u64),
    Text(String),
}

impl Period {
    pub fn seconds(&self) -> Result<u64> {
        let bad = || Error::BadRequest("auto_rotate_period is seconds, or a duration such as 24h or 30d; 0 turns it off".into());
        let s = match self {
            Period::Seconds(n) => *n,
            Period::Text(t) => {
                let t = t.trim();
                let (n, unit) = t.find(|c: char| !c.is_ascii_digit()).map_or((t, "s"), |i| t.split_at(i));
                let n: u64 = n.parse().map_err(|_| bad())?;
                n.checked_mul(match unit {
                    "s" => 1,
                    "m" => 60,
                    "h" => 3600,
                    "d" => 86_400,
                    _ => return Err(bad()),
                })
                .ok_or_else(bad)?
            }
        };
        if s != 0 && !(PERIOD_MIN..=PERIOD_MAX).contains(&s) {
            return Err(Error::BadRequest("auto_rotate_period is an hour at least (as Vault's), a century at most, or 0 to turn it off".into()));
        }
        Ok(s)
    }
}

/// What a new key is: its type and schedule (Vault's `type` and `auto_rotate_period`).
#[derive(Debug, Default)]
pub struct NewKey {
    pub key_type: KeyType,
    pub auto_rotate_period: u64,
}

/// A key's settings to change: either or both.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyConfig {
    #[serde(default)]
    pub min_decrypt_version: Option<u32>,
    #[serde(default)]
    pub auto_rotate_period: Option<Period>,
}

const LISTED: &str = "id, name, versions, min_decrypt_version, created_at, created_by, key_type, auto_rotate_period, next_rotation";

fn listed_row(r: &code_sql::Row<'_>) -> code_sql::Result<TransitKey> {
    let versions: String = r.get(2)?;
    let min: i64 = r.get(3)?;
    let key_type = KeyType::from_column(r.get::<_, Option<String>>(6)?.as_deref()).unwrap_or_default();
    let versions: Vec<KeyVersion> = serde_json::from_str::<Vec<Stored>>(&versions).unwrap_or_default().into_iter().map(|s| KeyVersion { version: s.v, created_at: s.at, imported: s.imported, vault_version: s.vault }).collect();
    Ok(TransitKey {
        id: r.get(0)?,
        name: r.get(1)?,
        key_type,
        auto_rotate_period: r.get::<_, Option<i64>>(7)?.unwrap_or(0).max(0) as u64,
        next_rotation: r.get(8)?,
        latest_version: versions.last().map_or(0, |v| v.version),
        min_decrypt_version: min as u32,
        versions,
        created_at: r.get(4)?,
        created_by: r.get(5)?,
    })
}

/// When a key with `period` (seconds) rotates next after a version made at `at`; none without one.
fn next_rotation(period: u64, at: i64) -> Option<i64> {
    (period > 0).then(|| at.saturating_add(period as i64 * 1000))
}

impl Secrets {
    fn transit_open(&self, project: &str, name: &str) -> Result<Opened> {
        let dek = self.project(project)?;
        let row: Option<(String, String, i64, Option<String>)> =
            self.db.read(|c| c.query_row("SELECT id, versions, min_decrypt_version, key_type FROM transit_keys WHERE project_id = ? AND name = ?", [project, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())?;
        let (id, versions, min, kind) = row.ok_or_else(|| Error::NotFound(format!("no key {name}")))?;
        let stored: Vec<Stored> = serde_json::from_str(&versions).map_err(|_| Error::Internal("a key's versions aren't JSON".into()))?;
        if stored.is_empty() {
            return Err(Error::Internal("a key has no version".into()));
        }
        let vault = stored.iter().filter_map(|s| Some((s.vault?, s.v))).collect();
        Ok(Opened { id, project: project.to_string(), kind: KeyType::from_column(kind.as_deref())?, dek, stored, min: min as u32, vault, open: Default::default() })
    }

    /// One key as listed, read from its row (an admin call's answer).
    fn transit_key(&self, project: &str, name: &str) -> Result<TransitKey> {
        let row = self.db.read(|c| c.query_row(&format!("SELECT {LISTED} FROM transit_keys WHERE project_id = ? AND name = ?"), [project, name], listed_row).optional())?;
        row.ok_or_else(|| Error::NotFound(format!("no key {name}")))
    }

    /// A new version's key, sealed for the store: random (AES), a fresh private key (RSA, ECDSA),
    /// or the one brought.
    fn transit_version(&self, project: &str, id: &str, v: u32, kind: KeyType, brought: Option<&Brought>) -> Result<Stored> {
        let dek = self.project(project)?;
        let key: zeroize::Zeroizing<Vec<u8>> = match (brought, kind) {
            (Some(b), KeyType::Aes256Gcm96) => zeroize::Zeroizing::new(b.key.to_vec()),
            (Some(_), k) => return Err(Error::BadRequest(format!("a key is brought only into an aes256-gcm96 key, not a {} one", k.name()))),
            (None, KeyType::Aes256Gcm96) => {
                let mut key = zeroize::Zeroizing::new(vec![0u8; 32]);
                getrandom::fill(key.as_mut_slice()).map_err(|e| Error::Internal(e.to_string()))?;
                key
            }
            (None, k) => asym::generate(k)?,
        };
        let sealed = dek.seal(&version_aad(project, id, v), &Value::new(URL_SAFE_NO_PAD.encode(key.as_slice())));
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
        let keys: Vec<TransitKey> = self.db.read(|c| c.query(&format!("SELECT {LISTED} FROM transit_keys WHERE project_id = ? ORDER BY name"), [project], listed_row))?;
        if whole {
            return Ok(keys);
        }
        let keys: Vec<TransitKey> = keys.into_iter().filter(|k| caller.grants.reaches_key(Action::Read, project, &k.name)).collect();
        if keys.is_empty() {
            caller.need(Action::Read, &Scope::project(project))?;
        }
        Ok(keys)
    }

    pub fn add_transit_key(&self, project: &str, name: &str, new: NewKey, brought: Option<Brought>, caller: &Caller) -> Result<TransitKey> {
        caller.need(Action::Admin, &Scope::project(project))?;
        if brought.is_some() {
            caller.need_key(Action::Reveal, project, name)?;
        }
        check_name(name)?;
        self.project(project)?;
        let id = names::new_id("tk", 16);
        let first = self.transit_version(project, &id, 1, new.key_type, brought.as_ref())?;
        let now = self.db.now_ms()?;
        let next = next_rotation(new.auto_rotate_period, first.at);
        self.db.write(|c| {
            if c.query_row("SELECT 1 FROM transit_keys WHERE project_id = ? AND name = ?", [project, name], |_| Ok(())).optional()?.is_some() {
                return Err(Error::Conflict("exists", format!("a key named {name} exists")));
            }
            c.execute(
                "INSERT INTO transit_keys (id, project_id, name, versions, min_decrypt_version, created_at, created_by, key_type, auto_rotate_period, next_rotation) VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?)",
                params![id, project, name, serde_json::to_string(&[&first]).expect("JSON"), now, caller.did(), new.key_type.column(), (new.auto_rotate_period > 0).then_some(new.auto_rotate_period as i64), next],
            )?;
            let what = if first.imported { "brought" } else { "made" };
            let schedule = if new.auto_rotate_period > 0 { format!(", rotating every {}", period_words(new.auto_rotate_period)) } else { String::new() };
            audit::record(c, self.keys()?, project, caller, "transit.add", None, None, &[], &format!("{what} {} key {name}{}{schedule}", new.key_type.name(), vault_note(first.vault)), now)
        })?;
        self.transit_key(project, name)
    }

    /// A new version that encryptions and signatures use from now on.
    pub fn rotate_transit_key(&self, project: &str, name: &str, brought: Option<Brought>, caller: &Caller) -> Result<TransitKey> {
        caller.need_key(Action::Admin, project, name)?;
        if brought.is_some() {
            caller.need_key(Action::Reveal, project, name)?;
        }
        let (id, latest, vault, kind) = self.transit_open(project, name).map(|o| (o.id.clone(), o.latest_version(), o.vault, o.kind))?;
        if let Some(n) = brought.as_ref().and_then(|b| b.vault)
            && vault.iter().any(|(vv, _)| *vv == n)
        {
            return Err(Error::Conflict("exists", format!("{name} already has Vault's version {n}")));
        }
        let next = self.transit_version(project, &id, latest + 1, kind, brought.as_ref())?;
        let how = if next.imported { "brought a key for" } else { "rotated" };
        let summary = format!("{how} encryption key {name}, version {}{}", next.v, vault_note(next.vault));
        if !self.transit_push(project, &id, name, latest, &next, None, caller, &summary)? {
            return Err(Error::Conflict("stale", format!("{name} was rotated meanwhile")));
        }
        self.transit_key(project, name)
    }

    /// Add `next` to key `id` if its newest version is still `latest` (false when another
    /// rotation got there first, or `claim` was taken over), moving its schedule on. Audited.
    #[allow(clippy::too_many_arguments)]
    fn transit_push(&self, project: &str, id: &str, name: &str, latest: u32, next: &Stored, claim: Option<i64>, caller: &Caller, summary: &str) -> Result<bool> {
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let row: Option<(String, Option<i64>, Option<i64>)> = c.query_row("SELECT versions, auto_rotate_period, rotate_claim FROM transit_keys WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
            let Some((versions, period, held)) = row else { return Err(Error::NotFound(format!("no key {name}"))) };
            if claim.is_some() && held != claim {
                return Ok(false);
            }
            let mut stored: Vec<Stored> = serde_json::from_str(&versions).map_err(|_| Error::Internal("a key's versions aren't JSON".into()))?;
            // Another rotation got there first: keep its version, not two of the same number.
            if stored.last().map(|s| s.v) != Some(latest) {
                return Ok(false);
            }
            // A version roll made is one nobody outside knows: bringing one in after it would let
            // whoever brought it compute everything encrypted from then on.
            if next.imported && !stored.iter().all(|s| s.imported) {
                return Err(Error::Conflict("conflict", format!("{name} has a version roll made: bring a key as a new key, not into this one")));
            }
            stored.push(next.clone());
            let next_at = next_rotation(period.unwrap_or(0).max(0) as u64, now);
            c.execute("UPDATE transit_keys SET versions = ?, next_rotation = ?, rotate_claim = NULL, rotate_failures = 0, rotate_error = NULL WHERE id = ?", params![serde_json::to_string(&stored).expect("JSON"), next_at, id])?;
            audit::record(c, self.keys()?, project, caller, "transit.rotate", None, None, &[], summary, now)?;
            Ok(true)
        })
    }

    /// Retire every version older than `min` (it no longer decrypts; ciphertexts under it should
    /// be rewrapped first).
    pub fn set_min_decrypt_version(&self, project: &str, name: &str, min: u32, caller: &Caller) -> Result<TransitKey> {
        self.configure_transit_key(project, name, KeyConfig { min_decrypt_version: Some(min), auto_rotate_period: None }, caller)
    }

    /// Change a key's oldest decrypting version, its rotation schedule, or both (admin, audited).
    /// A schedule counts from the newest version: one older than the period rotates at the
    /// sweeper's next pass.
    pub fn configure_transit_key(&self, project: &str, name: &str, cfg: KeyConfig, caller: &Caller) -> Result<TransitKey> {
        caller.need_key(Action::Admin, project, name)?;
        let period = cfg.auto_rotate_period.as_ref().map(Period::seconds).transpose()?;
        if cfg.min_decrypt_version.is_none() && period.is_none() {
            return Err(Error::BadRequest("give min_decrypt_version, auto_rotate_period or both".into()));
        }
        let key = self.transit_open(project, name)?;
        let latest = key.latest_version();
        if let Some(min) = cfg.min_decrypt_version
            && !(1..=latest).contains(&min)
        {
            return Err(Error::BadRequest(format!("min_decrypt_version is 1–{latest}")));
        }
        let newest_at = key.stored.last().map_or(0, |s| s.at);
        let id = key.id.clone();
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            let mut said = vec![];
            if let Some(min) = cfg.min_decrypt_version {
                c.execute("UPDATE transit_keys SET min_decrypt_version = ? WHERE id = ?", params![min, id])?;
                said.push(format!("decrypts from version {min}"));
            }
            if let Some(p) = period {
                c.execute("UPDATE transit_keys SET auto_rotate_period = ?, next_rotation = ? WHERE id = ?", params![(p > 0).then_some(p as i64), next_rotation(p, newest_at), id])?;
                said.push(if p > 0 { format!("rotates every {}", period_words(p)) } else { "rotates only by hand".to_string() });
            }
            audit::record(c, self.keys()?, project, caller, "transit.config", None, None, &[], &format!("encryption key {name} {}", said.join(" and ")), now)
        })?;
        self.transit_key(project, name)
    }

    /// Rotate every key whose `auto_rotate_period` is due: each claimed in a write first (one
    /// node rotates it), its version made outside any write, then added if nothing rotated it
    /// meanwhile. Answers how many rotated.
    pub fn sweep_transit_rotations(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        let due: Vec<String> = self.db.read(|c| {
            c.query("SELECT id FROM transit_keys WHERE next_rotation <= ? AND (rotate_claim IS NULL OR rotate_claim < ?) ORDER BY next_rotation LIMIT 50", params![now, now - ROTATE_CLAIM_MS], |r| r.get(0))
        })?;
        let mut rotated = 0;
        for id in due {
            match self.auto_rotate(&id) {
                Ok(true) => rotated += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(key = %id, "rotating an encryption key on its schedule failed: {e}"),
            }
        }
        Ok(rotated)
    }

    fn auto_rotate(&self, id: &str) -> Result<bool> {
        let now = self.db.now_ms()?;
        let claimed: Option<(String, String, i64)> = self.db.write(|c| {
            let n = c.execute("UPDATE transit_keys SET rotate_claim = ? WHERE id = ? AND next_rotation <= ? AND (rotate_claim IS NULL OR rotate_claim < ?)", params![now, id, now, now - ROTATE_CLAIM_MS])?;
            if n == 0 {
                return Ok::<_, Error>(None);
            }
            Ok(Some(c.query_row("SELECT project_id, name, auto_rotate_period FROM transit_keys WHERE id = ?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.unwrap_or(0))))?))
        })?;
        let Some((project, name, period)) = claimed else { return Ok(false) };
        let rotated = (|| {
            let (latest, kind) = self.transit_open(&project, &name).map(|o| (o.latest_version(), o.kind))?;
            let next = self.transit_version(&project, id, latest + 1, kind, None)?;
            let summary = format!("rotated encryption key {name} on its schedule (every {}), version {}", period_words(period.max(0) as u64), next.v);
            self.transit_push(&project, id, &name, latest, &next, Some(now), &Caller::consumer(AUTO_ROTATION), &summary)
        })();
        if let Err(e) = &rotated {
            self.rotation_failed(id, now, period, e)?;
        }
        rotated
    }

    /// A scheduled rotation that failed (its project gone, the customer's key refused, a damaged
    /// version): it's tried again after a backoff, said in health, rather than at every pass.
    /// Only while this pass still holds the claim.
    fn rotation_failed(&self, id: &str, claim: i64, period: i64, e: &Error) -> Result<()> {
        let at = self.db.now_ms()?;
        let why: String = e.to_string().chars().take(300).collect();
        self.db.write(|c| {
            let failures: i64 = c.query_row("SELECT COALESCE(rotate_failures, 0) FROM transit_keys WHERE id = ? AND rotate_claim = ?", params![id, claim], |r| r.get(0)).optional()?.unwrap_or(0);
            let wait = ROTATE_RETRY_MS.saturating_mul(1 << failures.clamp(0, 20)).min(period.max(1).saturating_mul(1000)).max(ROTATE_RETRY_MS);
            c.execute(
                "UPDATE transit_keys SET rotate_claim = NULL, rotate_failures = ?, rotate_error = ?, next_rotation = ? WHERE id = ? AND rotate_claim = ?",
                params![failures + 1, why, at + wait, id, claim],
            )
        })?;
        Ok(())
    }

    /// The project's keys whose scheduled rotation failed last time and still rotate on a schedule
    /// (health): `(name, why, next try)`.
    pub(crate) fn transit_rotations_failing(&self, project: &str) -> Result<Vec<(String, String, i64)>> {
        Ok(self.db.read(|c| {
            c.query("SELECT name, rotate_error, COALESCE(next_rotation, 0) FROM transit_keys WHERE project_id = ? AND rotate_error IS NOT NULL AND next_rotation IS NOT NULL ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        })?)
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
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.sign(&b, &i.options())))).collect()
    }

    pub fn transit_verify(&self, project: &str, name: &str, items: Vec<Signed>, caller: &Caller) -> Result<Vec<Item<bool>>> {
        caller.need_key(Action::Read, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len() + i.signature.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(decode_input(&i.input).and_then(|b| key.verify(&b, &i.signature, &i.options())))).collect()
    }

    pub fn transit_hmac(&self, project: &str, name: &str, items: Vec<Input>, caller: &Caller) -> Result<Vec<Item<String>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(no_hmac_options(&i.options()).and_then(|_| decode_input(&i.input)).and_then(|b| key.hmac(&b)))).collect()
    }

    pub fn transit_hmac_verify(&self, project: &str, name: &str, items: Vec<Signed>, caller: &Caller) -> Result<Vec<Item<bool>>> {
        caller.need_key(Action::Write, project, name)?;
        batch_limits(items.iter().map(|i| i.input.len() + i.signature.len()))?;
        let key = self.transit_open(project, name)?;
        items.iter().map(|i| item(no_hmac_options(&i.options()).and_then(|_| decode_input(&i.input)).and_then(|b| key.hmac_verify(&b, &i.signature)))).collect()
    }

    /// Every version's public signing key, retired ones too (old signatures may still need
    /// checking elsewhere).
    pub fn transit_public(&self, project: &str, name: &str, caller: &Caller) -> Result<Vec<PublicKey>> {
        caller.need_key(Action::Read, project, name)?;
        let key = self.transit_open(project, name)?;
        key.all()?
            .iter()
            .map(|(v, k)| {
                if !key.aes() {
                    let (public_key, pem, jwk) = asym::public(key.kind, k, &format!("{name}:v{v}"))?;
                    return Ok(PublicKey { version: *v, public_key, pem, jwk });
                }
                let k: &[u8; 32] = k.as_slice().try_into().map_err(|_| Error::Internal("a key version is damaged".into()))?;
                let raw = roll_crypto::ring::signature::KeyPair::public_key(&signer(k)?).as_ref().to_vec();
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
    /// Its type (archives from before types were hold AES keys).
    #[serde(default, rename = "type")]
    pub key_type: KeyType,
    /// Seconds between automatic rotations; 0 for none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_rotate_period: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl std::fmt::Debug for ArchivedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchivedKey")
            .field("name", &self.name)
            .field("min_decrypt_version", &self.min_decrypt_version)
            .field("versions", &self.versions.iter().map(|(v, _, at)| (v, "[redacted]", at)).collect::<Vec<_>>())
            .field("vault", &self.vault)
            .field("imported", &self.imported)
            .field("type", &self.key_type)
            .field("auto_rotate_period", &self.auto_rotate_period)
            .finish()
    }
}

impl Secrets {
    pub(crate) fn transit_export(&self, project: &str) -> Result<Vec<ArchivedKey>> {
        let names: Vec<(String, Option<i64>)> = self.db.read(|c| c.query("SELECT name, auto_rotate_period FROM transit_keys WHERE project_id = ? ORDER BY name", [project], |r| Ok((r.get(0)?, r.get(1)?))))?;
        let mut out = vec![];
        for (name, period) in names {
            let o = self.transit_open(project, &name)?;
            let imported = o.stored.iter().filter(|s| s.imported).map(|s| s.v).collect();
            let versions = o.all()?.iter().zip(&o.stored).map(|((v, k), s)| (*v, URL_SAFE_NO_PAD.encode(k.as_slice()), s.at)).collect();
            out.push(ArchivedKey { name, min_decrypt_version: o.min, versions, vault: o.vault.iter().map(|(vv, v)| (*v, *vv)).collect(), imported, key_type: o.kind, auto_rotate_period: period.unwrap_or(0).max(0) as u64 });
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
            // A schedule as it was, counted from the newest version; a period roll no longer takes
            // rotates by hand.
            let period = Some(k.auto_rotate_period).filter(|p| Period::Seconds(*p).seconds().is_ok_and(|p| p > 0));
            let next = period.and_then(|p| next_rotation(p, stored.iter().map(|s| s.at).max().unwrap_or(now)));
            let done = self.db.write(|c| {
                if c.query_row("SELECT 1 FROM transit_keys WHERE project_id = ? AND name = ?", [project, k.name.as_str()], |_| Ok(())).optional()?.is_some() {
                    return Ok::<_, Error>(false);
                }
                c.execute(
                    "INSERT INTO transit_keys (id, project_id, name, versions, min_decrypt_version, created_at, created_by, key_type, auto_rotate_period, next_rotation) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![id, project, k.name, serde_json::to_string(&stored).expect("JSON"), k.min_decrypt_version, now, caller.did(), k.key_type.column(), period.map(|p| p as i64), next],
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

/// A period as people say it: 30 days, 24 hours, 90 minutes.
fn period_words(s: u64) -> String {
    let (n, unit) = if s.is_multiple_of(86_400) { (s / 86_400, "day") } else if s.is_multiple_of(3600) { (s / 3600, "hour") } else if s.is_multiple_of(60) { (s / 60, "minute") } else { (s, "second") };
    crate::write::plural(n as usize, unit)
}

fn batch_limits(sizes: impl Iterator<Item = usize>) -> Result<()> {
    let sizes: Vec<usize> = sizes.collect();
    if sizes.is_empty() || sizes.len() > BATCH_MAX || sizes.iter().sum::<usize>() > BATCH_BYTES {
        return Err(Error::BadRequest(format!("1–{BATCH_MAX} items, {} MiB at most in all", BATCH_BYTES >> 20)));
    }
    Ok(())
}
