//! ECDSA P-256 with SHA-256: RustCrypto's `p256` in an ordinary build (as before: its keys, its
//! RFC 6979 signatures), the module's in a FIPS build. Keys are PKCS#8 DER, public keys SEC1
//! points; either build reads the other's keys and checks the other's signatures.

use zeroize::Zeroizing;

/// How a signature is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// ASN.1 DER (X.509, cosign, DSSE).
    Der,
    /// `r ‖ s`, 64 bytes (JWS's ES256).
    Fixed,
}

/// A new key, PKCS#8 DER.
pub fn generate_pkcs8() -> Zeroizing<Vec<u8>> {
    #[cfg(not(feature = "fips"))]
    {
        use p256::pkcs8::EncodePrivateKey as _;
        let secret = loop {
            let b = Zeroizing::new(crate::random_array::<32>());
            if let Ok(k) = p256::SecretKey::from_slice(b.as_ref()) {
                break k;
            }
        };
        Zeroizing::new(secret.to_pkcs8_der().expect("a P-256 key encodes").as_bytes().to_vec())
    }
    #[cfg(feature = "fips")]
    {
        let pair = aws_lc_rs::signature::EcdsaKeyPair::generate(&aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1_SIGNING).expect("making a P-256 key");
        Zeroizing::new(pair.to_pkcs8v1().expect("a P-256 key encodes").as_ref().to_vec())
    }
}

/// `pkcs8`'s public key, an uncompressed SEC1 point (what a certificate or CSR carries); `None` if
/// it isn't a P-256 key.
pub fn public_key(pkcs8: &[u8]) -> Option<Vec<u8>> {
    #[cfg(not(feature = "fips"))]
    {
        use p256::pkcs8::DecodePrivateKey as _;
        let key = p256::ecdsa::SigningKey::from_pkcs8_der(pkcs8).ok()?;
        Some(key.verifying_key().to_encoded_point(false).as_bytes().to_vec())
    }
    #[cfg(feature = "fips")]
    {
        use aws_lc_rs::signature::KeyPair as _;
        let pair = aws_lc_rs::signature::EcdsaKeyPair::from_pkcs8(&aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8).ok()?;
        Some(pair.public_key().as_ref().to_vec())
    }
}

/// `msg` signed with `pkcs8`; `None` if it isn't a P-256 key.
pub fn sign(pkcs8: &[u8], msg: &[u8], format: Format) -> Option<Vec<u8>> {
    #[cfg(not(feature = "fips"))]
    {
        use p256::ecdsa::signature::Signer as _;
        use p256::pkcs8::DecodePrivateKey as _;
        let key = p256::ecdsa::SigningKey::from_pkcs8_der(pkcs8).ok()?;
        let sig: p256::ecdsa::Signature = key.sign(msg);
        Some(match format {
            Format::Der => sig.to_der().as_bytes().to_vec(),
            Format::Fixed => sig.to_bytes().to_vec(),
        })
    }
    #[cfg(feature = "fips")]
    {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let alg = match format {
            Format::Der => &ECDSA_P256_SHA256_ASN1_SIGNING,
            Format::Fixed => &ECDSA_P256_SHA256_FIXED_SIGNING,
        };
        let pair = EcdsaKeyPair::from_pkcs8(alg, pkcs8).ok()?;
        pair.sign(&aws_lc_rs::rand::SystemRandom::new(), msg).ok().map(|s| s.as_ref().to_vec())
    }
}

/// Whether `sig` is `public`'s (a SEC1 point) signature of `msg`.
pub fn verify(public: &[u8], msg: &[u8], sig: &[u8], format: Format) -> bool {
    #[cfg(not(feature = "fips"))]
    {
        use p256::ecdsa::signature::Verifier as _;
        let Ok(key) = p256::ecdsa::VerifyingKey::from_sec1_bytes(public) else { return false };
        let sig = match format {
            Format::Der => p256::ecdsa::Signature::from_der(sig),
            Format::Fixed => p256::ecdsa::Signature::from_slice(sig),
        };
        sig.is_ok_and(|s| key.verify(msg, &s).is_ok())
    }
    #[cfg(feature = "fips")]
    {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
        let alg = match format {
            Format::Der => &ECDSA_P256_SHA256_ASN1,
            Format::Fixed => &ECDSA_P256_SHA256_FIXED,
        };
        UnparsedPublicKey::new(alg, public).verify(msg, sig).is_ok()
    }
}
