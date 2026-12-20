//! The cryptography every part of roll uses outside TLS (docs/secrets.md, "A FIPS build"; TLS is
//! `roll-tls`'s).
//!
//! In an ordinary build each primitive is the crate roll always used (RustCrypto's `sha2`, `hmac`,
//! `hkdf`, `pbkdf2`, `aes-gcm`, `ed25519-dalek`, `rsa`, and ring), unchanged, so an ordinary build
//! writes exactly what it wrote before. Built with rolld's or roll's `fips` feature, the same calls
//! go to aws-lc-rs's FIPS 140-3 module instead: Cargo unifies this crate's `fips` feature across
//! the build, so no caller needs a feature of its own, and none can opt out.
//!
//! - [`sha2`] and [`hmac`]: the `digest` traits RustCrypto's types have (`Digest`, `Mac`), on the
//!   module's SHA-2 and HMAC in a FIPS build.
//! - [`ring`]: ring's API, which aws-lc-rs mirrors: ring itself in an ordinary build, aws-lc-rs in
//!   a FIPS build (signatures, HMAC, digests, AEAD, randomness).
//! - [`kdf`] (HKDF-SHA256, PBKDF2), [`aead`] (AES-256-GCM), [`ecdsa`] (P-256), [`ed25519`], [`rsa`]
//!   (key generation).
//! - [`legacy`]: MD5 and SHA-1, only for the protocol uses it names, none of which protects
//!   anything; a MAC or signature over SHA-1 is refused in a FIPS build.
//! - [`password`]: password hashes (argon2id; PBKDF2-HMAC-SHA256 in a FIPS build, which still
//!   verifies argon2id hashes and asks for a rehash).
//! - `envelope` (feature `envelope`): RSA key transport and AES-CBC for CMS envelopes (SCEP), on
//!   aws-lc in every build.
//! - `jwt` (feature `jwt`): jsonwebtoken, on aws-lc in a FIPS build ([`require_fips`] installs it).

pub mod aead;
pub mod ecdsa;
pub mod ed25519;
#[cfg(feature = "envelope")]
pub mod envelope;
pub mod hmac;
pub mod kdf;
pub mod legacy;
pub mod password;
pub mod rsa;
pub mod sha2;

/// ring's API: ring in an ordinary build, aws-lc-rs (ring-compatible) on the FIPS module in a
/// FIPS build.
pub mod ring {
    #[cfg(feature = "fips")]
    pub use aws_lc_rs::*;
    #[cfg(not(feature = "fips"))]
    pub use ::ring::*;

    /// An RSA key's modulus length in bytes (a signature's), named differently by each.
    pub fn rsa_modulus_len(pair: &signature::RsaKeyPair) -> usize {
        #[cfg(feature = "fips")]
        return pair.public_modulus_len();
        #[cfg(not(feature = "fips"))]
        pair.public().modulus_len()
    }

    /// `EcdsaKeyPair::from_pkcs8`, whose arguments differ (ring's takes a random source too).
    pub fn ecdsa_from_pkcs8(alg: &'static signature::EcdsaSigningAlgorithm, pkcs8: &[u8]) -> Result<signature::EcdsaKeyPair, error::KeyRejected> {
        #[cfg(feature = "fips")]
        return signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8);
        #[cfg(not(feature = "fips"))]
        signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8, &rand::SystemRandom::new())
    }
}

#[cfg(feature = "jwt")]
pub use jsonwebtoken as jwt;

/// Whether this is a FIPS build.
pub const FIPS: bool = cfg!(feature = "fips");

/// Fill `out` from the system's randomness (the module's DRBG in a FIPS build).
pub fn random(out: &mut [u8]) {
    #[cfg(not(feature = "fips"))]
    getrandom::fill(out).expect("system randomness");
    #[cfg(feature = "fips")]
    aws_lc_rs::rand::fill(out).expect("system randomness");
}

/// `N` random bytes ([`random`]).
pub fn random_array<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    random(&mut out);
    out
}

/// In a FIPS build, at startup (roll-tls's `require_fips` calls it): check that aws-lc's module is
/// in FIPS mode, and give jsonwebtoken the module's provider. An ordinary build does nothing.
pub fn require_fips() -> Result<(), String> {
    #[cfg(feature = "fips")]
    {
        aws_lc_rs::try_fips_mode().map_err(|e| format!("this is a FIPS build, but aws-lc's FIPS module isn't in FIPS mode ({e}): not starting"))?;
        #[cfg(feature = "jwt")]
        {
            // Both of jsonwebtoken's providers are built (features add up); the module's is the
            // one it uses. Installing it twice is harmless.
            let _ = jsonwebtoken::crypto::aws_lc::DEFAULT_PROVIDER.install_default();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
