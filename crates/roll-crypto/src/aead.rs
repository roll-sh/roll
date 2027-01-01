//! AES-256-GCM: ring's in an ordinary build (it uses the processor's AES on arm64 too, which
//! RustCrypto's `aes-gcm` 0.10 doesn't), the module's in a FIPS build. Same layout either way, so
//! either build opens the other's.
//!
//! [`Aes256Gcm::seal`] makes the nonce itself (randomly; inside the module in a FIPS build, as
//! FIPS 140-3's IG C.H asks of an approved GCM) and returns `nonce ‖ ciphertext ‖ tag`.
//! [`Aes256Gcm::seal_with_nonce`] is for the formats that fix the nonce before sealing (a counter
//! per chunk under a per-object key, a nonce inside the associated data): in a FIPS build it runs
//! in the module too, but outside the module's approved services (docs/secrets.md, "A FIPS
//! build": left).

use crate::ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use std::sync::Arc;
use zeroize::Zeroizing;

/// The nonce's length.
pub const NONCE: usize = 12;
/// The tag's length.
pub const TAG: usize = 16;

/// An AES-256-GCM key. `Debug` names nothing.
#[derive(Clone)]
pub struct Aes256Gcm(Arc<Inner>);

struct Inner {
    key: LessSafeKey,
    #[cfg(feature = "fips")]
    random: aws_lc_rs::aead::RandomizedNonceKey,
}

impl std::fmt::Debug for Aes256Gcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Aes256Gcm(..)")
    }
}

impl Aes256Gcm {
    pub fn new(key: &[u8; 32]) -> Aes256Gcm {
        Aes256Gcm::new_from_slice(key).expect("a 32-byte key")
    }

    /// `None` unless `key` is 32 bytes.
    pub fn new_from_slice(key: &[u8]) -> Option<Aes256Gcm> {
        if key.len() != 32 {
            return None;
        }
        Some(Aes256Gcm(Arc::new(Inner {
            key: LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).ok()?),
            #[cfg(feature = "fips")]
            random: aws_lc_rs::aead::RandomizedNonceKey::new(&aws_lc_rs::aead::AES_256_GCM, key).ok()?,
        })))
    }

    /// `nonce ‖ ciphertext ‖ tag`, with a fresh random nonce.
    pub fn seal(&self, aad: &[u8], msg: &[u8]) -> Vec<u8> {
        #[cfg(not(feature = "fips"))]
        {
            let nonce: [u8; NONCE] = crate::random_array();
            let mut out = nonce.to_vec();
            out.extend(self.seal_with_nonce(&nonce, aad, msg));
            out
        }
        #[cfg(feature = "fips")]
        {
            let mut ct = msg.to_vec();
            let nonce = self.0.random.seal_in_place_append_tag(aws_lc_rs::aead::Aad::from(aad), &mut ct).expect("AES-GCM sealing doesn't fail");
            let mut out = nonce.as_ref().to_vec();
            out.extend(ct);
            out
        }
    }

    /// What [`Aes256Gcm::seal`] made: `nonce ‖ ciphertext ‖ tag`.
    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        if sealed.len() < NONCE + TAG {
            return None;
        }
        let (nonce, ct) = sealed.split_at(NONCE);
        self.open_with_nonce(nonce.try_into().ok()?, aad, ct)
    }

    /// `ciphertext ‖ tag` under a nonce the caller chose (see the module's doc).
    pub fn seal_with_nonce(&self, nonce: &[u8; NONCE], aad: &[u8], msg: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(msg.len() + TAG);
        out.extend_from_slice(msg);
        self.0.key.seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), &mut out).expect("AES-GCM sealing doesn't fail");
        out
    }

    /// `ciphertext ‖ tag` under `nonce`.
    pub fn open_with_nonce(&self, nonce: &[u8; NONCE], aad: &[u8], ct: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let mut buf = Zeroizing::new(ct.to_vec());
        let len = self.0.key.open_in_place(Nonce::assume_unique_for_key(*nonce), Aad::from(aad), buf.as_mut_slice()).ok()?.len();
        buf.truncate(len);
        Some(buf)
    }
}
