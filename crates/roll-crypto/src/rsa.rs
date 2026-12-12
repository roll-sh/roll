//! RSA key generation: RustCrypto's `rsa` in an ordinary build, the module's in a FIPS build.
//! Signing and verifying go through [`crate::ring`] and [`crate::jwt`]; parsing and encoding a key
//! (PKCS#1, PKCS#8, SPKI, its modulus and exponent) stay RustCrypto's `rsa` crate's, which does no
//! cryptography with them.

/// A new RSA key of `bits` (2048, 3072 or 4096), PKCS#8 DER.
pub fn generate_pkcs8(bits: usize) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
    #[cfg(not(feature = "fips"))]
    {
        use rsa::pkcs8::EncodePrivateKey as _;
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), bits).map_err(|e| format!("making an RSA key: {e}"))?;
        Ok(zeroize::Zeroizing::new(key.to_pkcs8_der().map_err(|e| format!("encoding an RSA key: {e}"))?.as_bytes().to_vec()))
    }
    #[cfg(feature = "fips")]
    {
        use aws_lc_rs::encoding::AsDer as _;
        use aws_lc_rs::rsa::{KeyPair, KeySize};
        let size = match bits {
            2048 => KeySize::Rsa2048,
            3072 => KeySize::Rsa3072,
            4096 => KeySize::Rsa4096,
            _ => return Err(format!("a FIPS build makes RSA keys of 2048, 3072 or 4096 bits, not {bits}")),
        };
        let key = KeyPair::generate(size).map_err(|_| "making an RSA key".to_string())?;
        Ok(zeroize::Zeroizing::new(key.as_der().map_err(|_| "encoding an RSA key".to_string())?.as_ref().to_vec()))
    }
}
