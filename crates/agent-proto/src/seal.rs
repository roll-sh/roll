//! The sealed box ([`SealedSecret`]; crates/roll-seal): sealing to a daemon's `seal_key`, as the
//! dashboard does in the browser (`apps/dashboard/src/lib/agents-seal.ts`) and roll's relay does
//! for an endpoint's `roll://` key (`endpoint.key`). Only the daemon opens it (agent-host's
//! `SealKey`). `roll-seal-v1` to an X25519 key, `roll-seal-v2-p256` to a P-256 one: a FIPS build of
//! rolld or roll seals only to P-256 keys.

use crate::SealedSecret;
use zeroize::Zeroizing;

impl From<roll_seal::Sealed> for SealedSecret {
    fn from(b: roll_seal::Sealed) -> SealedSecret {
        SealedSecret { v: b.v, epk: b.epk, nonce: b.nonce, ct: b.ct }
    }
}

impl From<&SealedSecret> for roll_seal::Sealed {
    fn from(b: &SealedSecret) -> roll_seal::Sealed {
        roll_seal::Sealed { v: b.v, epk: b.epk.clone(), nonce: b.nonce.clone(), ct: b.ct.clone() }
    }
}

/// Seals `key` to the daemon whose public key is `public` (base64url), with `context` as the
/// associated data (what the key is for: [`SealedSecret::context`], [`SealedSecret::ref_context`],
/// a gateway upstream's), so a box made for one never opens as another. The error never holds
/// the key.
pub fn seal_with(public: &str, context: &str, key: &str) -> Result<SealedSecret, String> {
    roll_seal::seal(public, context, key.as_bytes()).map(SealedSecret::from).map_err(|e| match e {
        roll_seal::Error::NotAKey => "that isn't a daemon's seal key".to_string(),
        e => e.to_string(),
    })
}

/// Whether `public` (base64url) is a key a box can be sealed to: an X25519 key that isn't a
/// low-order point, or a P-256 point on the curve. What [`seal_with`] refuses, said before anything
/// is read to seal.
pub fn check_public(public: &str) -> Result<(), String> {
    roll_seal::check_public(public).map(|_| ()).map_err(|e| match e {
        roll_seal::Error::NotAKey => "that isn't a seal key".to_string(),
        e => e.to_string(),
    })
}

/// A key pair for sealed boxes: the secret half and its public half (base64url), as a CI runner
/// makes one per process (never written anywhere). X25519, or P-256 in a FIPS build.
pub fn key_pair() -> (Zeroizing<[u8; 32]>, String) {
    let k = roll_seal::SecretKey::generate(roll_seal::Format::default()).expect("a fresh key pair");
    (Zeroizing::new(*k.secret_bytes()), k.public())
}

/// Opens a box sealed (by [`seal_with`]) to the public half of `secret` with `context`, or says why
/// it doesn't (never with any of its bytes). The box's `v` says which curve `secret` is on.
pub fn open_with(secret: &[u8; 32], context: &str, sealed: &SealedSecret) -> Result<Zeroizing<Vec<u8>>, String> {
    sealed.check()?;
    let bad = || "it wasn't sealed to this key".to_string();
    let b = roll_seal::Sealed::from(sealed);
    let key = roll_seal::SecretKey::from_bytes(b.format().ok_or_else(bad)?, secret).map_err(|e| match e {
        roll_seal::Error::Fips => e.to_string(),
        _ => bad(),
    })?;
    key.open(context, &b).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_box_opens_only_with_its_key_and_context() {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let (secret, public) = super::key_pair();
        assert!(super::check_public(&public).is_ok());
        // What sealing refuses, the check refuses first: a short key, and a low-order point.
        for bad in ["", "AAAA", &b64.encode([0u8; 32]), &b64.encode({
            let mut one = [0u8; 32];
            one[0] = 1;
            one
        })] {
            assert!(super::check_public(bad).is_err() && super::seal_with(bad, "ci-job:cij_1:1", "s3cret").is_err(), "{bad:?}");
        }
        let sealed = super::seal_with(&public, "ci-job:cij_1:1", "s3cret").unwrap();
        assert_eq!(super::open_with(&secret, "ci-job:cij_1:1", &sealed).unwrap().as_slice(), b"s3cret");
        assert!(super::open_with(&secret, "ci-job:cij_1:2", &sealed).is_err(), "another attempt's context");
        let (other, _) = super::key_pair();
        assert!(super::open_with(&other, "ci-job:cij_1:1", &sealed).is_err(), "another key");
        // A daemon's P-256 key (roll-seal-v2-p256) too.
        let p256 = roll_seal::SecretKey::generate(roll_seal::Format::P256).unwrap();
        let sealed = super::seal_with(&p256.public(), "roll-endpoint:gw", "s3cret").unwrap();
        assert!(sealed.check().is_ok() && sealed.v == 2);
        assert_eq!(super::open_with(p256.secret_bytes(), "roll-endpoint:gw", &sealed).unwrap().as_slice(), b"s3cret");
    }
}
