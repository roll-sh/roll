//! The `roll-seal-v1` box ([`SealedSecret`]): sealing to a daemon's `seal_key`, as the dashboard
//! does in the browser (`apps/dashboard/src/lib/agents-seal.ts`) and roll's relay does for an
//! endpoint's `roll://` key (`endpoint.key`). Only the daemon opens it (agent-host's `SealKey`).

use crate::{SEAL_VERSION, SealedSecret};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use curve25519_dalek::montgomery::MontgomeryPoint;
use sha2::Sha256;
use zeroize::Zeroizing;

/// The HKDF info of a `roll-seal-v1` box.
const SEAL_INFO: &[u8] = b"roll-seal-v1";

/// The box's AES-256-GCM key: HKDF-SHA256 of the X25519 secret, salted with `epk ‖ public`.
pub fn box_cipher(shared: &[u8; 32], epk: &[u8; 32], public: &[u8; 32]) -> aes_gcm::Aes256Gcm {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(epk);
    salt[32..].copy_from_slice(public);
    let mut okm = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(Some(&salt), shared).expand(SEAL_INFO, okm.as_mut()).expect("32 bytes is a valid HKDF length");
    aes_gcm::Aes256Gcm::new_from_slice(okm.as_ref()).expect("a 32-byte key")
}

/// Seals `key` to the daemon whose public key is `public` (base64url), with `context` as the
/// associated data (what the key is for: [`SealedSecret::context`], [`SealedSecret::ref_context`],
/// a gateway upstream's), so a box made for one never opens as another. The error never holds
/// the key.
pub fn seal_with(public: &str, context: &str, key: &str) -> Result<SealedSecret, String> {
    let public: [u8; 32] = B64.decode(public).ok().and_then(|b| b.try_into().ok()).ok_or("a seal key is 32 bytes, base64url")?;
    let esk = Zeroizing::new(rand::random::<[u8; 32]>());
    let epk = MontgomeryPoint::mul_base_clamped(*esk).to_bytes();
    let shared = Zeroizing::new(MontgomeryPoint(public).mul_clamped(*esk).to_bytes());
    // A low-order point gives an all-zero secret anyone could compute.
    if shared.iter().all(|b| *b == 0) {
        return Err("that isn't a daemon's seal key".into());
    }
    let nonce: [u8; 12] = rand::random();
    let ct = box_cipher(&shared, &epk, &public)
        .encrypt(&nonce.into(), Payload { msg: key.as_bytes(), aad: context.as_bytes() })
        .map_err(|_| "sealing failed".to_string())?;
    Ok(SealedSecret { v: SEAL_VERSION, epk: B64.encode(epk), nonce: B64.encode(nonce), ct: B64.encode(ct) })
}

/// Whether `public` (base64url) is a key a box can be sealed to: 32 bytes, and not a low-order
/// point (whose shared secret is all zero, whatever the other half). What [`seal_with`] refuses,
/// said before anything is read to seal.
pub fn check_public(public: &str) -> Result<(), String> {
    let public: [u8; 32] = B64.decode(public).ok().and_then(|b| b.try_into().ok()).ok_or("a seal key is 32 bytes, base64url")?;
    // Every clamped scalar is a multiple of the cofactor: a low-order point times any is zero.
    if MontgomeryPoint(public).mul_clamped([0x42; 32]).to_bytes().iter().all(|b| *b == 0) {
        return Err("that isn't a seal key".into());
    }
    Ok(())
}

/// A key pair for `roll-seal-v1` boxes: the secret half and its public half (base64url), as a
/// CI runner makes one per process (never written anywhere).
pub fn key_pair() -> (Zeroizing<[u8; 32]>, String) {
    let secret = Zeroizing::new(rand::random::<[u8; 32]>());
    let public = MontgomeryPoint::mul_base_clamped(*secret).to_bytes();
    (secret, B64.encode(public))
}

/// Opens a box sealed (by [`seal_with`]) to the public half of `secret` with `context`, or says why
/// it doesn't (never with any of its bytes).
pub fn open_with(secret: &[u8; 32], context: &str, sealed: &SealedSecret) -> Result<Zeroizing<Vec<u8>>, String> {
    sealed.check()?;
    let bad = || "it wasn't sealed to this key".to_string();
    let public = MontgomeryPoint::mul_base_clamped(*secret).to_bytes();
    let epk: [u8; 32] = B64.decode(&sealed.epk).ok().and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
    let nonce: [u8; 12] = B64.decode(&sealed.nonce).ok().and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
    let ct = B64.decode(&sealed.ct).map_err(|_| bad())?;
    let shared = Zeroizing::new(MontgomeryPoint(epk).mul_clamped(*secret).to_bytes());
    // A low-order point gives an all-zero secret anyone could compute.
    if shared.iter().all(|b| *b == 0) {
        return Err(bad());
    }
    box_cipher(&shared, &epk, &public).decrypt(&nonce.into(), Payload { msg: &ct, aad: context.as_bytes() }).map(Zeroizing::new).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_box_opens_only_with_its_key_and_context() {
        use base64::Engine as _;
        let (secret, public) = super::key_pair();
        assert!(super::check_public(&public).is_ok());
        // What sealing refuses, the check refuses first: a short key, and a low-order point.
        for bad in ["", "AAAA", &super::B64.encode([0u8; 32]), &super::B64.encode({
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
    }
}
