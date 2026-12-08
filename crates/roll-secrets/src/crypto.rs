//! Envelope encryption (docs/secrets.md, "Encryption"): the deployment key (`ROLL_SECRET_KEY`)
//! derives a key-encryption key, which seals each project's random data key; the data key
//! encrypts every value with the row it belongs to as associated data.
//!
//! The deployment key's, data keys' and values' cryptography goes through [`prim`]: RustCrypto in
//! an ordinary build, aws-lc's FIPS 140-3 module in a FIPS build (docs/secrets.md, "A FIPS
//! build"). The X25519 sealed box (`seal_to`) isn't part of it yet: whether a FIPS build keeps it
//! is an open decision.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use sha2::Sha256;
use zeroize::Zeroizing;

/// A secret value: redacted in `Debug`, zeroized on drop. Only [`Value::expose`] reads it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Value(Zeroizing<String>);

impl Value {
    pub fn new(s: impl Into<String>) -> Value {
        Value(Zeroizing::new(s.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// What a `Debug` shows for a field that holds a value or a credential: whether it's set, never
/// what it is.
pub(crate) fn redacted<T>(o: &Option<T>) -> Option<&'static str> {
    o.as_ref().map(|_| "<redacted>")
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Value(<redacted>)")
    }
}

impl serde::Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.expose())
    }
}

/// Straight into a `Value` (a restored archive's values): redacted and zeroized from the start.
impl<'de> serde::Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Value::new)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("ROLL_SECRET_KEY must be at least 32 characters")]
    WeakKey,
    #[error("a project's data key doesn't open with ROLL_SECRET_KEY (or ROLL_SECRET_KEY_PREVIOUS)")]
    Dek,
    #[error("a stored value doesn't decrypt")]
    Open,
}

/// The sealed box's AES-256-GCM (RustCrypto in every build, for now).
fn box_cipher(key: &[u8]) -> Aes256Gcm {
    Aes256Gcm::new_from_slice(key).expect("a 32-byte key")
}

fn cipher(key: &[u8]) -> prim::Aead {
    prim::Aead::new(key)
}

/// A fresh nonce, then the ciphertext and its tag.
fn seal_raw(c: &prim::Aead, aad: &str, msg: &[u8]) -> Vec<u8> {
    c.seal(aad.as_bytes(), msg)
}

fn open_raw(c: &prim::Aead, aad: &str, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if raw.len() < 12 + 16 {
        return Err(CryptoError::Open);
    }
    c.open(aad.as_bytes(), raw).ok_or(CryptoError::Open)
}

/// AES-256-GCM with a key of the caller's (transit.rs): a random nonce first, `aad` bound in.
pub(crate) fn seal_with(key: &[u8; 32], aad: &str, msg: &[u8]) -> Vec<u8> {
    seal_raw(&cipher(key), aad, msg)
}

pub(crate) fn open_with(key: &[u8; 32], aad: &str, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    open_raw(&cipher(key), aad, raw)
}

/// The key-encryption keys: the current one, the previous one while data keys are resealed, and
/// the next one while a fleet moves to it (opened, never sealed with: docs/secrets.md, "Key
/// rotation").
#[derive(Clone)]
pub struct Keyring {
    current: prim::Aead,
    previous: Option<prim::Aead>,
    next: Option<prim::Aead>,
    /// What tells the current key from others without revealing it (a customer-wrapped data key
    /// records which deployment key sealed it inside: kms.rs).
    current_id: String,
    previous_id: Option<String>,
    next_id: Option<String>,
    /// The keys' 128-bit checks ([`roll_keyshares::deployment_key_check`]): what a sealed start
    /// compares, since another key with a given 48-bit id can be found.
    current_check: String,
    previous_check: Option<String>,
    next_check: Option<String>,
    /// The audit chain's head MAC keys (audit.rs), current, previous and next: a database writer
    /// without the deployment key can't move the head.
    audit: Zeroizing<[u8; 32]>,
    audit_others: Vec<Zeroizing<[u8; 32]>>,
    /// This deployment's AWS login server ID, when no other is configured (identities.rs).
    aws_server_id: String,
}

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keyring")
    }
}

/// A deployment key's id: 12 hex characters derived from it (it reveals nothing of the key).
fn kek_id(secret: &str) -> String {
    derived_hex::<6>(secret, b"kek:id:v1")
}

/// `N` bytes derived from a deployment key under `label`, as hex.
fn derived_hex<const N: usize>(secret: &str, label: &[u8]) -> String {
    let mut id = [0u8; N];
    prim::hkdf(Some(b"roll-secrets"), secret.trim().as_bytes(), label, &mut id);
    id.iter().map(|b| format!("{b:02x}")).collect()
}

fn kek(secret: &str) -> Result<prim::Aead, CryptoError> {
    let secret = secret.trim();
    if secret.len() < 32 {
        return Err(CryptoError::WeakKey);
    }
    let mut okm = Zeroizing::new([0u8; 32]);
    prim::hkdf(Some(b"roll-secrets"), secret.as_bytes(), b"kek:v1", okm.as_mut());
    Ok(cipher(okm.as_ref()))
}

/// The audit chain's MAC key: its own label, so it's no other key.
fn audit_key(secret: &str) -> Zeroizing<[u8; 32]> {
    let mut okm = Zeroizing::new([0u8; 32]);
    prim::hkdf(Some(b"roll-secrets"), secret.trim().as_bytes(), b"audit:head:v1", okm.as_mut());
    okm
}

impl Keyring {
    pub fn new(current: &str, previous: Option<&str>) -> Result<Keyring, CryptoError> {
        let previous = previous.filter(|p| !p.trim().is_empty());
        Ok(Keyring {
            current: kek(current)?,
            previous: previous.map(kek).transpose()?,
            next: None,
            current_id: kek_id(current),
            previous_id: previous.map(kek_id),
            next_id: None,
            current_check: roll_keyshares::deployment_key_check(current),
            previous_check: previous.map(roll_keyshares::deployment_key_check),
            next_check: None,
            audit: audit_key(current),
            audit_others: previous.map(audit_key).into_iter().collect(),
            aws_server_id: derived_hex::<16>(current, b"aws:server-id:v1"),
        })
    }

    /// With the next deployment key (`ROLL_SECRET_KEY_NEXT`): what it seals opens here, and a head
    /// it MACed checks, but nothing is sealed with it, so a node opens what nodes already on it
    /// write before any node writes with it.
    pub fn with_next(mut self, next: Option<&str>) -> Result<Keyring, CryptoError> {
        if let Some(next) = next.filter(|n| !n.trim().is_empty()) {
            self.next = Some(kek(next)?);
            self.next_id = Some(kek_id(next));
            self.next_check = Some(roll_keyshares::deployment_key_check(next));
            self.audit_others.push(audit_key(next));
        }
        Ok(self)
    }

    /// The audit chain's head MAC of `msg` (audit.rs), with the current deployment key.
    pub(crate) fn audit_mac(&self, msg: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(prim::hmac(self.audit.as_ref(), msg))
    }

    /// Whether `tag` is the current, previous or next deployment key's [`Keyring::audit_mac`] of `msg`.
    pub(crate) fn audit_mac_ok(&self, msg: &[u8], tag: &str) -> bool {
        let Ok(tag) = URL_SAFE_NO_PAD.decode(tag) else { return false };
        std::iter::once(&self.audit).chain(&self.audit_others).any(|k| prim::hmac_verify(k.as_ref(), msg, &tag))
    }

    /// The current deployment key's id.
    pub fn current_id(&self) -> &str {
        &self.current_id
    }

    /// The previous deployment key's id, during a rotation.
    pub fn previous_id(&self) -> Option<&str> {
        self.previous_id.as_deref()
    }

    /// The current deployment key's check ([`roll_keyshares::deployment_key_check`]).
    pub fn current_check(&self) -> &str {
        &self.current_check
    }

    /// The previous deployment key's check, during a rotation.
    pub fn previous_check(&self) -> Option<&str> {
        self.previous_check.as_deref()
    }

    /// The next deployment key's id and check, while a fleet moves to it.
    pub fn next_id(&self) -> Option<&str> {
        self.next_id.as_deref()
    }

    pub fn next_check(&self) -> Option<&str> {
        self.next_check.as_deref()
    }

    /// An AWS login server ID unique to this deployment: 32 hex characters derived from the
    /// current deployment key under its own label (it reveals nothing of the key).
    pub fn aws_server_id(&self) -> &str {
        &self.aws_server_id
    }

    /// A fresh data key for `project`, and its sealed form to store.
    pub fn new_dek(&self, project: &str) -> (Dek, String) {
        let mut raw = Zeroizing::new([0u8; 32]);
        prim::random(raw.as_mut());
        let sealed = self.seal_dek(project, raw.as_ref());
        (Dek::from_raw(raw.as_ref()), sealed)
    }

    fn seal_dek(&self, project: &str, raw: &[u8]) -> String {
        format!("v1:{}", STANDARD.encode(seal_raw(&self.current, &dek_aad(project), raw)))
    }

    /// A project's key ring sealed to store: `v2:`, every data key it holds (the current one first)
    /// and its fingerprint key, under its own associated data. A node from before rotation
    /// (which opens `v1:` only) refuses it rather than sealing anything under a key it doesn't know.
    pub(crate) fn seal_ring(&self, project: &str, dek: &Dek) -> String {
        format!("v2:{}", STANDARD.encode(seal_raw(&self.current, &ring_aad(project), &dek.ring_bytes())))
    }

    /// Open a stored data key (a project's first key, `v1:`, or its key ring, `v2:`). The second
    /// value is the same sealed with the current key, when it only opened with the previous one
    /// (store it). One the next key sealed (a node already moved to it) stays as it is.
    pub fn open_dek(&self, project: &str, sealed: &str) -> Result<(Dek, Option<String>), CryptoError> {
        let (ring, body) = match (sealed.strip_prefix("v1:"), sealed.strip_prefix("v2:")) {
            (Some(b), _) => (false, b),
            (_, Some(b)) => (true, b),
            _ => return Err(CryptoError::Dek),
        };
        let raw = STANDARD.decode(body).map_err(|_| CryptoError::Dek)?;
        let aad = if ring { ring_aad(project) } else { dek_aad(project) };
        let read = |k: &[u8]| if ring { Dek::from_ring(k) } else { Ok(Dek::from_raw(k)) };
        if let Ok(k) = open_raw(&self.current, &aad, &raw) {
            return Ok((read(&k)?, None));
        }
        if let Some(k) = self.next.as_ref().and_then(|n| open_raw(n, &aad, &raw).ok()) {
            return Ok((read(&k)?, None));
        }
        let prev = self.previous.as_ref().ok_or(CryptoError::Dek)?;
        let k = open_raw(prev, &aad, &raw).map_err(|_| CryptoError::Dek)?;
        let dek = read(&k)?;
        let resealed = if ring { self.seal_ring(project, &dek) } else { self.seal_dek(project, &k) };
        Ok((dek, Some(resealed)))
    }
}

impl Keyring {
    /// Seal what one node hands another for a moment (a provider call forwarded to the node that
    /// holds a gateway's link): every node has the deployment key. `context` is bound in.
    pub fn seal_hop(&self, context: &str, msg: &[u8]) -> Vec<u8> {
        seal_raw(&self.current, &format!("roll-secrets:hop:{context}"), msg)
    }

    /// Open [`Keyring::seal_hop`]'s output (with the previous and next keys too, while rotating).
    pub fn open_hop(&self, context: &str, raw: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let aad = format!("roll-secrets:hop:{context}");
        let mut last = open_raw(&self.current, &aad, raw);
        for k in self.previous.iter().chain(&self.next) {
            if last.is_ok() {
                break;
            }
            last = open_raw(k, &aad, raw);
        }
        last
    }
}

fn dek_aad(project: &str) -> String {
    format!("roll-secrets:dek:{project}")
}

fn ring_aad(project: &str) -> String {
    format!("roll-secrets:dek:v2:{project}")
}

/// What starts a value sealed by a data key other than the project's first: these two bytes, then
/// the key's id (4 bytes, big-endian), then the nonce, ciphertext and tag. The first key's (id 0)
/// carry no id, as every value did before data keys rotated, so a node from before then reads
/// what nodes after it write until a project's first rotation.
const KEY_TAG: [u8; 2] = [0xd4, 0x6b];
const TAG_LEN: usize = 6;

/// The data key id a sealed value names, if it names one.
fn tagged(sealed: &[u8]) -> Option<u32> {
    (sealed.len() >= TAG_LEN + 12 + 16 && sealed[..2] == KEY_TAG).then(|| u32::from_be_bytes(sealed[2..TAG_LEN].try_into().expect("4 bytes")))
}

/// One of a project's data keys.
#[derive(Clone)]
struct DataKey {
    id: u32,
    raw: Zeroizing<[u8; 32]>,
    cipher: prim::Aead,
}

impl DataKey {
    fn new(id: u32, raw: &[u8]) -> DataKey {
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(raw);
        DataKey { id, cipher: cipher(raw), raw: k }
    }
}

/// A project's data keys (docs/secrets.md, "Rotating a project's data key"): the current one, which
/// seals, and older ones kept only until nothing is sealed under them, which open. The
/// fingerprint key was derived from the project's first data key and stays the same through
/// rotations, so fingerprints compare across them (it opens nothing).
#[derive(Clone)]
pub struct Dek {
    /// The current key first.
    keys: Vec<DataKey>,
    fp_key: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for Dek {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dek")
    }
}

/// What [`Dek::rekey`] found a sealed value to be.
pub(crate) enum Rekeyed {
    /// Sealed by the current key already.
    Current,
    /// Sealed again by the current key, to store in its place.
    New(Vec<u8>),
}

impl Dek {
    /// A project's first data key (`v1:`), id 0.
    fn from_raw(raw: &[u8]) -> Dek {
        let mut fp_key = Zeroizing::new([0u8; 32]);
        prim::hkdf(None, raw, b"roll-secrets:fp:v1", fp_key.as_mut());
        Dek { keys: vec![DataKey::new(0, raw)], fp_key }
    }

    /// A key ring's bytes: the fingerprint key, how many keys, then each key's id and bytes, the
    /// current one first.
    fn ring_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(33 + self.keys.len() * 36));
        out.extend_from_slice(self.fp_key.as_ref());
        out.push(self.keys.len() as u8);
        for k in &self.keys {
            out.extend_from_slice(&k.id.to_be_bytes());
            out.extend_from_slice(k.raw.as_ref());
        }
        out
    }

    fn from_ring(b: &[u8]) -> Result<Dek, CryptoError> {
        let n = *b.get(32).ok_or(CryptoError::Dek)? as usize;
        if n == 0 || b.len() != 33 + n * 36 {
            return Err(CryptoError::Dek);
        }
        let mut fp_key = Zeroizing::new([0u8; 32]);
        fp_key.copy_from_slice(&b[..32]);
        let keys = b[33..].as_chunks::<36>().0.iter().map(|c| DataKey::new(u32::from_be_bytes(c[..4].try_into().expect("4 bytes")), &c[4..])).collect();
        Ok(Dek { keys, fp_key })
    }

    /// The current key's id (0: the project's first key).
    pub fn current_id(&self) -> u32 {
        self.keys[0].id
    }

    /// The ids of the older keys still held.
    pub fn old_ids(&self) -> Vec<u32> {
        self.keys[1..].iter().map(|k| k.id).collect()
    }

    /// A ring with a fresh current key (the next id), every key held now kept to open with.
    pub(crate) fn rotated(&self) -> Dek {
        let mut raw = Zeroizing::new([0u8; 32]);
        prim::random(raw.as_mut());
        let id = self.keys.iter().map(|k| k.id).max().unwrap_or(0) + 1;
        let mut keys = vec![DataKey::new(id, raw.as_ref())];
        keys.extend(self.keys.iter().cloned());
        Dek { keys, fp_key: self.fp_key.clone() }
    }

    /// The ring with its current key only: the older ones destroyed.
    pub(crate) fn current_only(&self) -> Dek {
        Dek { keys: vec![self.keys[0].clone()], fp_key: self.fp_key.clone() }
    }

    pub fn seal(&self, aad: &str, value: &Value) -> Vec<u8> {
        self.seal_bytes(aad, value.expose().as_bytes())
    }

    fn seal_bytes(&self, aad: &str, msg: &[u8]) -> Vec<u8> {
        let k = &self.keys[0];
        let ct = seal_raw(&k.cipher, aad, msg);
        if k.id == 0 {
            return ct;
        }
        let mut out = Vec::with_capacity(TAG_LEN + ct.len());
        out.extend_from_slice(&KEY_TAG);
        out.extend_from_slice(&k.id.to_be_bytes());
        out.extend(ct);
        out
    }

    pub fn open(&self, aad: &str, sealed: &[u8]) -> Result<Value, CryptoError> {
        let pt = self.open_bytes(aad, sealed)?;
        String::from_utf8(pt.to_vec()).map(Value::new).map_err(|_| CryptoError::Open)
    }

    /// With the key its id names; else as the first key sealed it (no id), while the ring holds
    /// that key. A first key's value whose nonce happens to start like an id still opens.
    fn open_bytes(&self, aad: &str, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        if let Some(k) = tagged(sealed).and_then(|id| self.keys.iter().find(|k| k.id == id))
            && let Ok(pt) = open_raw(&k.cipher, aad, &sealed[TAG_LEN..])
        {
            return Ok(pt);
        }
        match self.keys.iter().find(|k| k.id == 0) {
            Some(k) => open_raw(&k.cipher, aad, sealed),
            None => Err(CryptoError::Open),
        }
    }

    /// Whether the current key's id is in front of `sealed` (nothing opened: a count's guess, which
    /// [`Dek::rekey`] checks).
    pub(crate) fn is_current(&self, sealed: &[u8]) -> bool {
        let id = self.keys[0].id;
        if id == 0 { tagged(sealed).is_none() || self.keys.len() == 1 } else { tagged(sealed) == Some(id) }
    }

    /// `sealed` (bound to `aad`) under the current key: as it is when the current key sealed it,
    /// else opened with the key that did and sealed again. An error when nothing held opens it.
    pub(crate) fn rekey(&self, aad: &str, sealed: &[u8]) -> Result<Rekeyed, CryptoError> {
        let k = &self.keys[0];
        if tagged(sealed) == Some(k.id) && open_raw(&k.cipher, aad, &sealed[TAG_LEN..]).is_ok() {
            return Ok(Rekeyed::Current);
        }
        if k.id == 0 && self.keys.len() == 1 {
            return Ok(Rekeyed::Current);
        }
        let pt = self.open_bytes(aad, sealed)?;
        Ok(Rekeyed::New(self.seal_bytes(aad, &pt)))
    }

    /// The first 8 bytes of HMAC-SHA256(fingerprint key, value), as hex: equal values have equal
    /// fingerprints inside one project, and nothing else can be learnt from one.
    pub fn fingerprint(&self, value: &str) -> String {
        prim::hmac(self.fp_key.as_ref(), value.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The associated data of a value: its project, secret and version.
pub fn value_aad(project: &str, secret: &str, version: i64) -> String {
    format!("roll-secrets:v1:{project}:{secret}:{version}")
}

/// The associated data of a value pending in a change request.
pub fn request_aad(request: &str, n: usize) -> String {
    format!("roll-secrets:request:{request}:{n}")
}

/// A `roll-seal-v1` box (docs/code/agents.md, "Endpoints"): X25519 with a fresh key pair, HKDF
/// with salt `epk ‖ recipient`, AES-256-GCM with `context` as the associated data. The recipient
/// is a base64url X25519 public key.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sealed {
    pub v: u8,
    pub epk: String,
    pub nonce: String,
    pub ct: String,
}

pub fn seal_to(recipient: &str, context: &str, plain: &[u8]) -> Result<Sealed, String> {
    use curve25519_dalek::montgomery::MontgomeryPoint;
    let public: [u8; 32] = URL_SAFE_NO_PAD
        .decode(recipient.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or("seal_to is a base64url X25519 public key (32 bytes)")?;
    let mut esk = Zeroizing::new([0u8; 32]);
    getrandom::fill(esk.as_mut()).expect("system randomness");
    let epk = MontgomeryPoint::mul_base_clamped(*esk).to_bytes();
    let shared = Zeroizing::new(MontgomeryPoint(public).mul_clamped(*esk).to_bytes());
    if shared.iter().all(|b| *b == 0) {
        return Err("seal_to isn't a usable public key".into());
    }
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(&epk);
    salt[32..].copy_from_slice(&public);
    let mut okm = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(Some(&salt), shared.as_ref()).expand(b"roll-seal-v1", okm.as_mut()).expect("32 bytes");
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).expect("system randomness");
    let ct = box_cipher(okm.as_ref()).encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad: context.as_bytes() }).expect("encrypt");
    Ok(Sealed { v: 1, epk: URL_SAFE_NO_PAD.encode(epk), nonce: URL_SAFE_NO_PAD.encode(nonce), ct: URL_SAFE_NO_PAD.encode(ct) })
}

/// Open a `roll-seal-v1` box with the recipient's secret key (tests and in-process consumers).
/// Only version 1 opens: `v` is outside the box, so any other value is a box nobody made.
pub fn open_sealed(secret: &[u8; 32], context: &str, b: &Sealed) -> Result<Zeroizing<Vec<u8>>, String> {
    use curve25519_dalek::montgomery::MontgomeryPoint;
    let bad = || "the box doesn't open".to_string();
    if b.v != 1 {
        return Err(bad());
    }
    let epk = sealed_epk(b).ok_or_else(bad)?;
    let nonce: [u8; 12] = URL_SAFE_NO_PAD.decode(&b.nonce).ok().and_then(|v| v.try_into().ok()).ok_or_else(bad)?;
    let ct = URL_SAFE_NO_PAD.decode(&b.ct).map_err(|_| bad())?;
    let public = MontgomeryPoint::mul_base_clamped(*secret).to_bytes();
    let shared = Zeroizing::new(MontgomeryPoint(epk).mul_clamped(*secret).to_bytes());
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(&epk);
    salt[32..].copy_from_slice(&public);
    let mut okm = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(Some(&salt), shared.as_ref()).expand(b"roll-seal-v1", okm.as_mut()).expect("32 bytes");
    box_cipher(okm.as_ref()).decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: context.as_bytes() }).map(Zeroizing::new).map_err(|_| bad())
}

/// A box's ephemeral public key, decoded: fresh for every box and bound into its key, so it names
/// the box whatever else a sender changes around it.
pub fn sealed_epk(b: &Sealed) -> Option<[u8; 32]> {
    URL_SAFE_NO_PAD.decode(&b.epk).ok().and_then(|v| v.try_into().ok())
}

/// A fresh X25519 key pair: the secret key (zeroized on drop) and its public key, base64url.
pub fn keypair() -> (Zeroizing<[u8; 32]>, String) {
    let mut secret = Zeroizing::new([0u8; 32]);
    getrandom::fill(secret.as_mut()).expect("system randomness");
    let public = public_key(&secret);
    (secret, public)
}

/// The public key of an X25519 secret key, base64url (tests and in-process consumers).
pub fn public_key(secret: &[u8; 32]) -> String {
    URL_SAFE_NO_PAD.encode(curve25519_dalek::montgomery::MontgomeryPoint::mul_base_clamped(*secret).to_bytes())
}

/// The primitives the deployment key, data keys and values use: AES-256-GCM (a nonce the module
/// makes, then the ciphertext and tag), HKDF-SHA256, HMAC-SHA256 and randomness. RustCrypto in an
/// ordinary build; aws-lc's FIPS 140-3 module in a FIPS build, where AES-GCM's nonce is made
/// inside the module (FIPS 140-3 IG C.H). The same algorithms and layout: either build opens what
/// the other sealed.
mod prim {
    use zeroize::Zeroizing;

    #[cfg(not(feature = "fips"))]
    #[derive(Clone)]
    pub struct Aead(aes_gcm::Aes256Gcm);

    #[cfg(feature = "fips")]
    #[derive(Clone)]
    pub struct Aead(std::sync::Arc<aws_lc_rs::aead::RandomizedNonceKey>);

    #[cfg(not(feature = "fips"))]
    impl Aead {
        pub fn new(key: &[u8]) -> Aead {
            use aes_gcm::KeyInit as _;
            Aead(aes_gcm::Aes256Gcm::new_from_slice(key).expect("a 32-byte key"))
        }

        pub fn seal(&self, aad: &[u8], msg: &[u8]) -> Vec<u8> {
            use aes_gcm::aead::{Aead as _, Payload};
            let mut nonce = [0u8; 12];
            random(&mut nonce);
            let ct = self.0.encrypt(aes_gcm::Nonce::from_slice(&nonce), Payload { msg, aad }).expect("encrypt");
            let mut out = nonce.to_vec();
            out.extend(ct);
            out
        }

        /// `raw`: the nonce, then the ciphertext and tag (at least 28 bytes).
        pub fn open(&self, aad: &[u8], raw: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
            use aes_gcm::aead::{Aead as _, Payload};
            let (nonce, ct) = raw.split_at(12);
            self.0.decrypt(aes_gcm::Nonce::from_slice(nonce), Payload { msg: ct, aad }).ok().map(Zeroizing::new)
        }
    }

    #[cfg(feature = "fips")]
    impl Aead {
        pub fn new(key: &[u8]) -> Aead {
            Aead(std::sync::Arc::new(aws_lc_rs::aead::RandomizedNonceKey::new(&aws_lc_rs::aead::AES_256_GCM, key).expect("a 32-byte key")))
        }

        pub fn seal(&self, aad: &[u8], msg: &[u8]) -> Vec<u8> {
            let mut ct = msg.to_vec();
            let nonce = self.0.seal_in_place_append_tag(aws_lc_rs::aead::Aad::from(aad), &mut ct).expect("encrypt");
            let mut out = nonce.as_ref().to_vec();
            out.extend(ct);
            out
        }

        pub fn open(&self, aad: &[u8], raw: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
            let (nonce, ct) = raw.split_at(12);
            let nonce = aws_lc_rs::aead::Nonce::try_assume_unique_for_key(nonce).ok()?;
            let mut buf = Zeroizing::new(ct.to_vec());
            let len = self.0.open_in_place(nonce, aws_lc_rs::aead::Aad::from(aad), buf.as_mut_slice()).ok()?.len();
            buf.truncate(len);
            Some(buf)
        }
    }

    /// HKDF-SHA256 into `out`; no salt is RFC 5869's (a hash length of zeros).
    pub fn hkdf(salt: Option<&[u8]>, ikm: &[u8], info: &[u8], out: &mut [u8]) {
        #[cfg(not(feature = "fips"))]
        hkdf::Hkdf::<sha2::Sha256>::new(salt, ikm).expand(info, out).expect("at most 8160 bytes");
        #[cfg(feature = "fips")]
        {
            use aws_lc_rs::hkdf;
            struct Len(usize);
            impl hkdf::KeyType for Len {
                fn len(&self) -> usize {
                    self.0
                }
            }
            let zeros = [0u8; 32];
            let info = [info];
            hkdf::Salt::new(hkdf::HKDF_SHA256, salt.unwrap_or(&zeros)).extract(ikm).expand(&info, Len(out.len())).and_then(|okm| okm.fill(out)).expect("at most 8160 bytes");
        }
    }

    pub fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
        #[cfg(not(feature = "fips"))]
        {
            use hmac::Mac as _;
            let mut m = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(key).expect("any key length");
            m.update(msg);
            m.finalize().into_bytes().into()
        }
        #[cfg(feature = "fips")]
        {
            let tag = aws_lc_rs::hmac::sign(&aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key), msg);
            tag.as_ref().try_into().expect("32 bytes")
        }
    }

    /// Whether `tag` is `key`'s HMAC-SHA256 of `msg`, in constant time.
    pub fn hmac_verify(key: &[u8], msg: &[u8], tag: &[u8]) -> bool {
        #[cfg(not(feature = "fips"))]
        {
            use hmac::Mac as _;
            let mut m = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(key).expect("any key length");
            m.update(msg);
            m.verify_slice(tag).is_ok()
        }
        #[cfg(feature = "fips")]
        aws_lc_rs::hmac::verify(&aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, key), msg, tag).is_ok()
    }

    pub fn random(out: &mut [u8]) {
        #[cfg(not(feature = "fips"))]
        getrandom::fill(out).expect("system randomness");
        #[cfg(feature = "fips")]
        aws_lc_rs::rand::fill(out).expect("system randomness");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No request or answer type prints a value or a credential through `Debug` (AGENTS.md). A
    /// type that holds one gets a line here ([`every_debug_type_with_a_credential_is_checked`]
    /// finds those with a credential's name).
    #[test]
    fn no_debug_prints_a_credential() {
        use serde_json::json;
        const CANARY: &str = "fake-canary-credential-0f3a";
        let url = format!("postgres://admin:{CANARY}@db.example/main");
        let (mut headers, mut query) = (vec![("authorization".to_string(), format!("Bearer {CANARY}"))], format!("api_key={CANARY}"));
        let printed = [
            format!("{:?}", crate::transit::ArchivedKey { name: "payments".into(), min_decrypt_version: 1, versions: vec![(1, CANARY.into(), 0)], vault: vec![], imported: vec![], key_type: Default::default(), auto_rotate_period: 0 }),
            format!("{:?}", crate::proxy::Outgoing { host: "api.example", path: "/", headers: &mut headers, query: Some(&mut query) }),
            format!("{:?}", crate::aws_identity::StsCall { host: "sts.amazonaws.com".into(), headers: vec![("x-amz-security-token".into(), CANARY.into())], replay_key: "fake".into() }),
            format!("{:?}", serde_json::from_value::<crate::Op>(json!({ "op": "set", "key": "K", "value": CANARY })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::Batch>(json!({ "ops": [{ "op": "set", "key": "K", "value": CANARY }] })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::transit::Plain>(json!({ "plaintext": CANARY })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::sinks::NewSink>(json!({ "url": "https://sink.example", "token": CANARY })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::github_app::NewGitHubApp>(json!({ "name": "a", "app_id": 1, "installation_id": 2, "private_key": CANARY, "repositories": [], "permissions": {} })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::outside::NewOutsideDatabase>(json!({ "name": "a", "url": url })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::outside::OutsideDatabaseChange>(json!({ "url": url })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::rotators::NewRotator>(json!({ "name": "a", "url": format!("https://rotate.example/?token={CANARY}") })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::rotators::RotatorChange>(json!({ "url": format!("https://rotate.example/?token={CANARY}") })).unwrap()),
            format!("{:?}", serde_json::from_value::<crate::Policy>(json!({ "protected": true, "notify_url": format!("https://hooks.example/{CANARY}") })).unwrap()),
            format!("{:?}", crate::identities::Login { token: CANARY.into(), expires_at: 0, project: "p".into(), identity: "i".into() }),
            format!("{:?}", serde_json::from_value::<crate::aws_identity::SignedRequest>(json!({ "method": "POST", "url": "https://sts.amazonaws.com/", "headers": { "authorization": CANARY, "x-amz-security-token": CANARY }, "body": CANARY })).unwrap()),
            format!("{:?}", crate::acme::NewKey { binding: crate::acme::Binding { id: "eab_1".into(), label: String::new(), names: None, expires_at: None, created_at: 0, created_by: "operator".into(), revoked_at: None, revoked_by: None, used_at: None, accounts: 0 }, key_id: "eab_1".into(), hmac_key: Value::new(CANARY), directory: "https://acme.example/directory".into() }),
        ];
        for p in printed {
            assert!(!p.contains(CANARY), "{p}");
        }
    }

    /// Every struct or enum in this crate's sources that derives `Debug` with a field named like a
    /// credential is printed in [`no_debug_prints_a_credential`] or has a line in
    /// `debug-no-credential.txt` saying why it holds none (roll-debug-scan, shared with rolld,
    /// roll-edge and apps-control).
    #[test]
    fn every_debug_type_with_a_credential_is_checked() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let me = std::fs::read_to_string(src.join("crypto.rs")).unwrap();
        let from = me.find("fn no_debug_prints_a_credential").unwrap();
        let canary = &me[from..from + me[from..].find("for p in printed").unwrap()];
        roll_debug_scan::check(&src, "debug-no-credential.txt", include_str!("debug-no-credential.txt"), canary);
    }

    #[test]
    fn an_ordinary_and_a_fips_build_open_each_others_keys_and_values() {
        // Sealed by an ordinary build (RustCrypto) under a fake deployment key: a FIPS build
        // (aws-lc's module) derives the same key id and audit MAC, opens the data key and the value,
        // and fingerprints the value the same; what it seals opens again.
        let keys = Keyring::new("fake-deployment-key-for-vectors-0123456789", None).unwrap();
        assert_eq!((keys.current_id(), keys.audit_mac(b"head").as_str()), ("64bcd3529c36", "yyaf1jhFXBO4HNL6O8BHFx-ktrNHJR_eefPBJWDhhWA"));
        let (dek, resealed) = keys.open_dek("prj_vector", "v1:SFhD9Tf5tslM82s2qqzoxGhF7uj172OHZ6ehhM9n+/ykN2wdXCbN4MOzuHifhXsTETKSf0FnAqP5mVae").unwrap();
        assert!(resealed.is_none());
        let aad = value_aad("prj_vector", "sec_vector", 1);
        let sealed = STANDARD.decode("YL57p90wcpBA5Bjw8TDg30wZFqnKR9YtiwdHqkGgkZqYMK6VEwDz+IpzxaBY").unwrap();
        assert_eq!(dek.open(&aad, &sealed).unwrap().expose(), "fake-vector-value");
        assert_eq!(dek.fingerprint("fake-vector-value"), "8a3418cb879f4a95");
        assert!(dek.open(&value_aad("prj_vector", "sec_vector", 2), &sealed).is_err());
        let again = dek.seal(&aad, &Value::new("fake-vector-value"));
        assert_ne!(again, sealed, "a fresh nonce every time");
        assert_eq!(dek.open(&aad, &again).unwrap().expose(), "fake-vector-value");
        assert!(keys.audit_mac_ok(b"head", "yyaf1jhFXBO4HNL6O8BHFx-ktrNHJR_eefPBJWDhhWA"));
    }

    #[test]
    fn values_are_bound_to_their_row_and_keys_rotate() {
        assert!(Keyring::new("short", None).is_err());
        let old = Keyring::new(&"a".repeat(32), None).unwrap();
        let (dek, sealed) = old.new_dek("prj_a");
        let ct = dek.seal(&value_aad("prj_a", "sec_1", 1), &Value::new("hunter2"));
        assert_eq!(dek.open(&value_aad("prj_a", "sec_1", 1), &ct).unwrap().expose(), "hunter2");
        assert!(dek.open(&value_aad("prj_a", "sec_1", 2), &ct).is_err(), "another version");
        assert!(dek.open(&value_aad("prj_b", "sec_1", 1), &ct).is_err(), "another project");
        assert!(old.open_dek("prj_b", &sealed).is_err(), "a data key is bound to its project");
        // A new deployment key opens the data key through the previous one and reseals it.
        let new = Keyring::new(&"b".repeat(32), Some(&"a".repeat(32))).unwrap();
        let (dek2, resealed) = new.open_dek("prj_a", &sealed).unwrap();
        let resealed = resealed.expect("resealed with the new key");
        assert_eq!(dek2.open(&value_aad("prj_a", "sec_1", 1), &ct).unwrap().expose(), "hunter2");
        assert!(Keyring::new(&"b".repeat(32), None).unwrap().open_dek("prj_a", &resealed).unwrap().1.is_none());
        assert_eq!(dek.fingerprint("x"), dek2.fingerprint("x"));
        assert_ne!(dek.fingerprint("x"), dek.fingerprint("y"));
        assert_eq!(format!("{:?}", Value::new("hunter2")), "Value(<redacted>)");
    }

    #[test]
    fn a_rotated_ring_opens_what_older_keys_sealed_until_they_are_destroyed() {
        let keys = Keyring::new(&"a".repeat(32), None).unwrap();
        let (first, _) = keys.new_dek("prj_a");
        let aad = value_aad("prj_a", "sec_1", 1);
        let old = first.seal(&aad, &Value::new("fake-old"));
        let stored = keys.seal_ring("prj_a", &first.rotated());
        assert!(keys.open_dek("prj_b", &stored).is_err(), "bound to its project");
        let (ring, _) = keys.open_dek("prj_a", &stored).unwrap();
        assert_eq!((ring.current_id(), ring.old_ids()), (1, vec![0]));
        assert_eq!(ring.open(&aad, &old).unwrap().expose(), "fake-old");
        assert!(first.open(&aad, &ring.seal(&aad, &Value::new("fake-new"))).is_err(), "the first key alone doesn't open the new one's");
        assert_eq!(ring.fingerprint("x"), first.fingerprint("x"), "fingerprints compare across rotations");
        let Rekeyed::New(moved) = ring.rekey(&aad, &old).unwrap() else { panic!("the first key sealed it") };
        assert!(matches!(ring.rekey(&aad, &moved).unwrap(), Rekeyed::Current));
        assert!(ring.rekey(&value_aad("prj_a", "sec_1", 2), &old).is_err(), "still bound to its row");
        let only = ring.current_only();
        assert_eq!(only.open(&aad, &moved).unwrap().expose(), "fake-old");
        assert!(only.open(&aad, &old).is_err(), "the first key destroyed");
        // A deployment key rotation reseals the ring as a ring.
        let next = Keyring::new(&"b".repeat(32), Some(&"a".repeat(32))).unwrap();
        let (again, resealed) = next.open_dek("prj_a", &stored).unwrap();
        assert!(resealed.unwrap().starts_with("v2:") && again.open(&aad, &old).is_ok());
    }

    #[test]
    fn sealed_boxes_open_only_for_their_recipient_and_context() {
        let sk = [7u8; 32];
        let b = seal_to(&public_key(&sk), "ctx", b"A=1").unwrap();
        assert_eq!(&*open_sealed(&sk, "ctx", &b).unwrap(), b"A=1");
        assert!(open_sealed(&sk, "other", &b).is_err());
        assert!(open_sealed(&[8u8; 32], "ctx", &b).is_err());
        assert!(open_sealed(&sk, "ctx", &Sealed { v: 2, ..b }).is_err(), "only version 1 opens");
    }
}
