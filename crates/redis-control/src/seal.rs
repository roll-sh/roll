//! Whom databases follow, at rest (it holds another server's password): sealed with the deployment key,
//! each bound to its database. A database seals its own again at each load
//! (`redis_server::persist::Shipper::attach`), so after a rotation nothing but time is needed: each
//! release loads them all.

use redis_server::follows::Seal;
use roll_crypto::aead::Aes256Gcm;
use roll_crypto::sha2::{Digest, Sha256};
use roll_keyring::{DeploymentKeys, Ring};

const MARK: &str = "v1:";

/// The current key seals, every one opens.
pub struct Sealer(Ring<Aes256Gcm>);

impl Sealer {
    pub fn new(keys: &DeploymentKeys) -> Sealer {
        let ring = keys.ring(|k| Ok::<_, std::convert::Infallible>(Aes256Gcm::new(&Sha256::digest(format!("roll-redis-follows:{}", k.trim()).as_bytes()).into())));
        match ring {
            Ok(r) => Sealer(r),
            Err(e) => match e {},
        }
    }
}

fn bound(db: &str) -> String {
    format!("redis:{db}:follows")
}

impl Seal for Sealer {
    fn seal(&self, db: &str, plain: &[u8]) -> String {
        format!("{MARK}{}", hex::encode(self.0.sealing().seal(bound(db).as_bytes(), plain)))
    }

    fn open(&self, db: &str, sealed: &str) -> Option<Vec<u8>> {
        let bytes = hex::decode(sealed.strip_prefix(MARK)?).ok()?;
        self.0.open(|k| k.open(bound(db).as_bytes(), &bytes).map(|p| p.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    #[test]
    fn opens_with_the_key_before_and_only_for_its_database() {
        let z = |s: &str| Zeroizing::new(s.repeat(32));
        let old = Sealer::new(&DeploymentKeys::new(z("a"), None, None).unwrap());
        let new = Sealer::new(&DeploymentKeys::new(z("b"), Some(z("a")), None).unwrap());
        let after = Sealer::new(&DeploymentKeys::new(z("b"), None, None).unwrap());
        let sealed = old.seal("db1", b"a password");
        assert_eq!(new.open("db1", &sealed).as_deref(), Some(&b"a password"[..]));
        assert_eq!((new.open("db2", &sealed), after.open("db1", &sealed)), (None, None));
        assert_eq!(after.open("db1", &new.seal("db1", b"a password")).as_deref(), Some(&b"a password"[..]));
    }
}
