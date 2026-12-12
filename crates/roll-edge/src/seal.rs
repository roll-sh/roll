//! Certificates' private keys and the ACME account key at rest: AES-256-GCM under a key derived
//! from the deployment key (`ROLL_SECRET_KEY`, or a wrapped or sealed one), with the object's key as associated data (a sealed object copied under
//! another key doesn't open). Stored as `rse1` ‖ nonce ‖ ciphertext.

use roll_crypto::aead::Aes256Gcm;
use roll_crypto::sha2::{Digest, Sha256};

const MAGIC: &[u8; 4] = b"rse1";

/// Seals with the current deployment key; opens with the previous and next ones too, while a
/// rotation runs (a renewal reseals a certificate with the current one).
#[derive(Clone)]
pub struct Sealer {
    ciphers: roll_keyring::Ring<Aes256Gcm>,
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

    fn cipher(secret: &str) -> anyhow::Result<Aes256Gcm> {
        anyhow::ensure!(secret.trim().len() >= 32, "ROLL_SECRET_KEY must be at least 32 characters");
        let key = Sha256::digest(format!("roll-edge-certs:{}", secret.trim()).as_bytes());
        Ok(Aes256Gcm::new(&key.into()))
    }

    pub fn seal(&self, object_key: &str, plaintext: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend(self.ciphers.sealing().seal(object_key.as_bytes(), plaintext));
        out
    }

    pub fn open(&self, object_key: &str, sealed: &[u8]) -> anyhow::Result<Vec<u8>> {
        let rest = sealed.strip_prefix(MAGIC).ok_or_else(|| anyhow::anyhow!("{object_key} isn't sealed"))?;
        anyhow::ensure!(rest.len() >= 12 + 16, "{object_key} is truncated");
        self.ciphers
            .open(|c| c.open(object_key.as_bytes(), rest).map(|p| p.to_vec()))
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
