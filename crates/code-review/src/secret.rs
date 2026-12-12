//! Bring-your-own provider keys at rest: AES-256-GCM under a key derived from the server's
//! deployment key (`ROLL_SECRET_KEY`, or a wrapped or sealed one), with the owner's id as
//! associated data (a ciphertext copied to another owner doesn't decrypt). Stored as `v1:` +
//! base64(nonce ‖ ciphertext). Sealed with the current deployment key; opened with the previous and
//! next ones too, while a rotation runs (docs/secrets.md, "Key rotation"), and moved onto the
//! current key by roll code's reseal (`code_control::reseal`, through [`roll_keyring::Resealer`]).

use roll_crypto::aead::Aes256Gcm;
use base64::Engine as _;
use roll_crypto::sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct Sealer {
    ciphers: roll_keyring::Ring<Key>,
}

/// One derived key, and its id: a hash under its own label, never the key.
#[derive(Clone)]
struct Key {
    aead: Aes256Gcm,
    id: String,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("ROLL_SECRET_KEY must be at least 32 characters")]
    WeakKey,
    #[error("the stored key can't be decrypted (wrong ROLL_SECRET_KEY, or it belongs to another owner)")]
    Open,
}

impl Sealer {
    /// One deployment key alone.
    pub fn new(secret: &str) -> Result<Sealer, SecretError> {
        Ok(Sealer { ciphers: roll_keyring::Ring::of(Sealer::cipher(secret)?) })
    }

    /// The deployment key rolld holds: its current key seals, every one opens.
    pub fn with_keys(keys: &roll_keyring::DeploymentKeys) -> Result<Sealer, SecretError> {
        Ok(Sealer { ciphers: keys.ring(Sealer::cipher)? })
    }

    fn cipher(secret: &str) -> Result<Key, SecretError> {
        if secret.trim().len() < 32 {
            return Err(SecretError::WeakKey);
        }
        let key = Sha256::digest(format!("roll-review-keys:{}", secret.trim()).as_bytes());
        let id = Sha256::digest([b"roll-review-key-id:".as_slice(), key.as_slice()].concat());
        Ok(Key { aead: Aes256Gcm::new(&key.into()), id: id[..6].iter().map(|b| format!("{b:02x}")).collect() })
    }

    pub fn seal(&self, owner_id: &str, plaintext: &str) -> String {
        self.seal_bytes(owner_id, plaintext.as_bytes())
    }

    pub fn open(&self, owner_id: &str, sealed: &str) -> Result<String, SecretError> {
        String::from_utf8(self.open_bytes(owner_id, sealed)?).map_err(|_| SecretError::Open)
    }

    /// Bytes sealed as text is: `v1:` + base64(nonce ‖ ciphertext).
    pub fn seal_bytes(&self, owner_id: &str, plain: &[u8]) -> String {
        let out = self.ciphers.sealing().aead.seal(owner_id.as_bytes(), plain);
        format!("v1:{}", base64::engine::general_purpose::STANDARD.encode(out))
    }

    pub fn open_bytes(&self, owner_id: &str, sealed: &str) -> Result<Vec<u8>, SecretError> {
        let raw = raw(sealed).ok_or(SecretError::Open)?;
        self.ciphers.open(|c| c.aead.open(owner_id.as_bytes(), &raw).map(|p| p.to_vec())).ok_or(SecretError::Open)
    }
}

fn raw(sealed: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(sealed.strip_prefix("v1:")?).ok()
}

/// What roll code's reseal moves: anything sealed here is bound to its own associated data
/// (an owner's id, or a row and field), which is what [`Sealer::open`] calls `owner_id`.
impl roll_keyring::Resealer for Sealer {
    type Which = ();

    fn key_id(&self) -> String {
        self.ciphers.sealing().id.clone()
    }

    fn opening_ids(&self) -> Vec<String> {
        self.ciphers.iter().map(|k| k.id.clone()).collect()
    }

    fn rotating(&self) -> bool {
        self.ciphers.rotating()
    }

    fn reseal(&self, _: (), aad: &str, sealed: &str) -> roll_keyring::Reseal {
        let Some(raw) = raw(sealed) else { return roll_keyring::Reseal::Unopened };
        self.ciphers.reseal(
            |k| k.aead.open(aad.as_bytes(), &raw),
            |k, plain| format!("v1:{}", base64::engine::general_purpose::STANDARD.encode(k.aead.seal(aad.as_bytes(), &plain))),
        )
    }
}

/// The last 4 characters of a key, for display; nothing for a key so short that 4 characters
/// would give most of it away.
pub fn last4(key: &str) -> String {
    let k: Vec<char> = key.trim().chars().collect();
    if k.len() < 16 {
        return String::new();
    }
    k[k.len() - 4..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_binding() {
        assert!(Sealer::new("short").is_err());
        let s = Sealer::new("0123456789abcdef0123456789abcdef").unwrap();
        let sealed = s.seal("own_a", "sk-ant-api03-secret-value");
        assert!(sealed.starts_with("v1:") && !sealed.contains("secret-value"));
        assert_eq!(s.open("own_a", &sealed).unwrap(), "sk-ant-api03-secret-value");
        // Another owner, another server key, tampering: all fail.
        assert!(s.open("own_b", &sealed).is_err());
        let other = Sealer::new("ffffffffffffffffffffffffffffffff").unwrap();
        assert!(other.open("own_a", &sealed).is_err());
        let mut t = sealed.clone();
        t.pop();
        t.push('A');
        assert!(s.open("own_a", &t).is_err() || s.open("own_a", &t).unwrap() != "sk-ant-api03-secret-value");
        assert!(s.open("own_a", "garbage").is_err());
        // Two seals of the same key differ (random nonce).
        assert_ne!(s.seal("own_a", "k"), s.seal("own_a", "k"));
        assert_eq!(last4("sk-ant-api03-abcd1234"), "1234");
        assert_eq!(last4("sk-abcd1234"), "", "short keys show nothing");
        assert_eq!(last4("ab"), "");
        assert_eq!(format!("{s:?}"), "Sealer");
    }
}
