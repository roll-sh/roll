//! Places' addresses and keys at rest (a Slack address is a credential): sealed with the
//! deployment key, each bound to its place, and sealed again after a rotation
//! ([`roll_keyring::reseal`]). Unsubscribe links are signed with a key of their own from it.

use code_sql::Db;
use roll_crypto::aead::Aes256Gcm;
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::{Digest, Sha256};
use roll_keyring::reseal::{Column, Heartbeat, Sweep};
use roll_keyring::{DeploymentKeys, Reseal, Resealer, Ring};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const TABLE: &str = "notify_state";
const PREFIX: &str = "notify:reseal";
const MARK: &str = "v1:";

const COLUMNS: &[Column<()>] = &[
    Column::new("notify_places", &["id"], "url_sealed", (), |v| url(&v[0])),
    Column::new("notify_places", &["id"], "secret_sealed", (), |v| secret(&v[0])),
];

/// What a place's address is bound to.
pub fn url(place: &str) -> String {
    format!("place:{place}:url")
}

/// What a place's signing secret or key is bound to.
pub fn secret(place: &str) -> String {
    format!("place:{place}:secret")
}

#[derive(Clone)]
struct Key {
    seal: Aes256Gcm,
    links: [u8; 32],
}

/// The current key seals and signs, every one opens and checks.
#[derive(Clone)]
pub struct Sealer(Arc<Ring<Key>>);

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer")
    }
}

impl Sealer {
    pub fn new(keys: &DeploymentKeys) -> Sealer {
        let derive = |label: &str, k: &str| -> [u8; 32] { Sha256::digest(format!("{label}:{}", k.trim()).as_bytes()).into() };
        let ring = keys.ring(|k| Ok::<_, std::convert::Infallible>(Key { seal: Aes256Gcm::new(&derive("roll-notify-places", k)), links: derive("roll-notify-unsubscribe", k) }));
        match ring {
            Ok(r) => Sealer(Arc::new(r)),
            Err(e) => match e {},
        }
    }

    pub fn seal(&self, aad: &str, value: &str) -> String {
        format!("{MARK}{}", hex::encode(self.0.sealing().seal.seal(aad.as_bytes(), value.as_bytes())))
    }

    pub fn open(&self, aad: &str, sealed: &str) -> Option<Zeroizing<String>> {
        let bytes = hex::decode(sealed.strip_prefix(MARK)?).ok()?;
        self.0.open(|k| open(k, aad, &bytes))
    }

    pub fn sign(&self, what: &str) -> String {
        hex::encode(mac(self.0.sealing(), what).finalize().into_bytes())
    }

    pub fn signed(&self, what: &str, signature: &str) -> bool {
        let Ok(sig) = hex::decode(signature) else { return false };
        self.0.any(|k| mac(k, what).verify_slice(&sig).is_ok())
    }
}

fn mac(k: &Key, what: &str) -> Hmac<Sha256> {
    let mut m = Hmac::<Sha256>::new_from_slice(&k.links).expect("any key");
    m.update(what.as_bytes());
    m
}

fn open(k: &Key, aad: &str, bytes: &[u8]) -> Option<Zeroizing<String>> {
    let plain = k.seal.open(aad.as_bytes(), bytes)?;
    String::from_utf8(plain.to_vec()).ok().map(Zeroizing::new)
}

fn id(k: &Key) -> String {
    hex::encode(&Sha256::digest([b"roll-notify-key-id:".as_slice(), &k.links].concat())[..6])
}

impl Resealer for Sealer {
    type Which = ();

    fn key_id(&self) -> String {
        id(self.0.sealing())
    }

    fn opening_ids(&self) -> Vec<String> {
        self.0.iter().map(id).collect()
    }

    fn rotating(&self) -> bool {
        self.0.rotating()
    }

    fn reseal(&self, _: (), aad: &str, sealed: &str) -> Reseal {
        let Some(bytes) = sealed.strip_prefix(MARK).and_then(|s| hex::decode(s).ok()) else { return Reseal::Unopened };
        if open(self.0.sealing(), aad, &bytes).is_some() {
            return Reseal::Current;
        }
        self.open(aad, sealed).map_or(Reseal::Unopened, |v| Reseal::New(self.seal(aad, &v)))
    }
}

/// This node's heartbeat for the rotation, and after one a page a minute of what's left.
pub fn spawn(db: Db, sealer: Sealer) {
    tokio::spawn(async move {
        let _beat = Heartbeat::start(db.clone(), TABLE, PREFIX, &sealer);
        loop {
            let sweep = Sweep { sealer: &sealer, columns: COLUMNS, table: TABLE, prefix: PREFIX };
            if let Err(e) = db.now_ms().and_then(|now| db.write(|c| sweep.page(c, now))) {
                tracing::warn!(error = %e, "notify: resealing after a key rotation");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(current: &str, previous: Option<&str>) -> DeploymentKeys {
        let z = |s: &str| Zeroizing::new(s.repeat(32));
        DeploymentKeys::new(z(current), previous.map(z), None).unwrap()
    }

    /// A sealed address opens for its own place alone, and moves onto a new key with the rotation.
    #[test]
    fn an_address_is_bound_to_its_place_and_survives_a_rotation() {
        let old = Sealer::new(&keys("a", None));
        let kept = old.seal(&url("ntp_1"), "https://hooks.slack.com/x");
        assert!(!kept.contains("slack") && old.open(&url("ntp_2"), &kept).is_none() && old.open(&secret("ntp_1"), &kept).is_none());
        let new = Sealer::new(&keys("b", Some("a")));
        assert_eq!(new.open(&url("ntp_1"), &kept).unwrap().as_str(), "https://hooks.slack.com/x");
        assert!(new.signed("x", &old.sign("x")) && !new.signed("y", &old.sign("x")));
        let Reseal::New(moved) = new.reseal((), &url("ntp_1"), &kept) else { panic!("it's still under the old key") };
        assert_eq!(new.reseal((), &url("ntp_1"), &moved), Reseal::Current);
        assert!(old.open(&url("ntp_1"), &moved).is_none());
    }
}
