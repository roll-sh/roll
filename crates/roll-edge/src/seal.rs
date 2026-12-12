//! Certificates' private keys and the ACME account key at rest: AES-256-GCM under a key derived
//! from the deployment key (`ROLL_SECRET_KEY`, or a wrapped or sealed one), with the object's key as associated data (a sealed object copied under
//! another key doesn't open). Stored as `rse1` ‖ nonce ‖ ciphertext. After a deployment-key
//! rotation, certificates are sealed again at renewal and the ACME account key by its reseal
//! ([`crate::acme::AcmeAccount::reseal`]): nothing else is ever written again.

use roll_crypto::aead::Aes256Gcm;
use roll_crypto::sha2::{Digest, Sha256};

const MAGIC: &[u8; 4] = b"rse1";

/// Seals with the current deployment key; opens with the previous and next ones too, while a
/// rotation runs (a renewal reseals a certificate with the current one).
#[derive(Clone)]
pub struct Sealer {
    ciphers: roll_keyring::Ring<Key>,
}

/// One deployment key's cipher, with its id: a hash under the edge's own label, never the key.
#[derive(Clone)]
struct Key {
    aead: Aes256Gcm,
    id: String,
}

/// What one sealed object becomes in a reseal ([`Sealer::reseal`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Resealed {
    /// It opens with the current key already.
    Current,
    /// Sealed again with the current key: write this back.
    New(Vec<u8>),
    /// No key opens it (one dropped too soon): it stays as it is.
    Unopened,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

impl Sealer {
    /// `secret`: one deployment key, at least 32 characters.
    pub fn new(secret: &str) -> anyhow::Result<Self> {
        Ok(Self { ciphers: roll_keyring::Ring::of(Self::cipher(secret)?) })
    }

    /// The deployment key: its current key seals, every one opens.
    pub fn with_keys(keys: &roll_keyring::DeploymentKeys) -> anyhow::Result<Self> {
        Ok(Self { ciphers: keys.ring(Self::cipher)? })
    }

    fn cipher(secret: &str) -> anyhow::Result<Key> {
        anyhow::ensure!(secret.trim().len() >= 32, "ROLL_SECRET_KEY must be at least 32 characters");
        let key = Sha256::digest(format!("roll-edge-certs:{}", secret.trim()).as_bytes());
        let id = Sha256::digest([b"roll-edge-key-id:".as_slice(), key.as_slice()].concat());
        Ok(Key { aead: Aes256Gcm::new(&key.into()), id: id[..6].iter().map(|b| format!("{b:02x}")).collect() })
    }

    /// The current deployment key's id (a hash, never the key).
    pub fn key_id(&self) -> String {
        self.ciphers.sealing().id.clone()
    }

    /// Whether this node moves what an older key sealed onto the current one: a rotation's previous
    /// key opens here and no next key is set ([`roll_keyring::Ring::rotating`]).
    pub fn rotating(&self) -> bool {
        self.ciphers.rotating()
    }

    /// What `sealed` (object `object_key`) becomes under the current key.
    pub fn reseal(&self, object_key: &str, sealed: &[u8]) -> Resealed {
        let Some(rest) = sealed.strip_prefix(MAGIC).filter(|r| r.len() >= 12 + 16) else { return Resealed::Unopened };
        let open = |k: &Key| k.aead.open(object_key.as_bytes(), rest).map(|p| p.to_vec());
        if open(self.ciphers.sealing()).is_some() {
            return Resealed::Current;
        }
        match self.ciphers.iter().skip(1).find_map(open) {
            Some(plain) => Resealed::New(self.seal(object_key, &plain)),
            None => Resealed::Unopened,
        }
    }

    pub fn seal(&self, object_key: &str, plaintext: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(self.ciphers.sealing().aead.seal(object_key.as_bytes(), plaintext));
        out
    }

    pub fn open(&self, object_key: &str, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        let rest = sealed.strip_prefix(MAGIC).ok_or_else(|| anyhow::anyhow!("{object_key} isn't sealed"))?;
        anyhow::ensure!(rest.len() >= 12 + 16, "{object_key} is truncated");
        self.ciphers
            .open(|c| c.aead.open(object_key.as_bytes(), rest).map(|p| p.to_vec()))
            .ok_or_else(|| anyhow::anyhow!("{object_key} doesn't open with this deployment key"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_binding() {
        assert!(Sealer::new("short").is_err());
        let s = Sealer::new("0123456789abcdef0123456789abcdef").unwrap();
        let sealed = s.seal("system/certs/cloud.sealed", b"-----BEGIN PRIVATE KEY-----");
        assert!(!sealed.windows(5).any(|w| w == b"BEGIN"));
        assert_eq!(s.open("system/certs/cloud.sealed", &sealed).unwrap(), b"-----BEGIN PRIVATE KEY-----");
        assert!(s.open("system/certs/site.sealed", &sealed).is_err(), "bound to its object key");
        assert!(Sealer::new("fedcba9876543210fedcba9876543210").unwrap().open("system/certs/cloud.sealed", &sealed).is_err());
    }
}
