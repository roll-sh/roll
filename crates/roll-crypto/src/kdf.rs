//! Key derivation: HKDF-SHA256 and PBKDF2-HMAC (RustCrypto's `hkdf` and `pbkdf2` in an ordinary
//! build, the module's in a FIPS build).

/// HKDF-SHA512 into `out`, at most 16320 bytes.
pub fn hkdf_sha512(salt: Option<&[u8]>, ikm: &[u8], info: &[u8], out: &mut [u8]) {
    #[cfg(not(feature = "fips"))]
    hkdf::Hkdf::<::sha2::Sha512>::new(salt, ikm).expand(info, out).expect("at most 16320 bytes");
    #[cfg(feature = "fips")]
    module_hkdf(aws_lc_rs::hkdf::HKDF_SHA512, salt.unwrap_or(&[0; 64]), ikm, info, out);
}

/// HKDF-SHA256 (RFC 5869) into `out`, at most 8160 bytes; no salt is RFC 5869's (a hash length of
/// zeros).
pub fn hkdf_sha256(salt: Option<&[u8]>, ikm: &[u8], info: &[u8], out: &mut [u8]) {
    #[cfg(not(feature = "fips"))]
    hkdf::Hkdf::<::sha2::Sha256>::new(salt, ikm).expand(info, out).expect("at most 8160 bytes");
    #[cfg(feature = "fips")]
    module_hkdf(aws_lc_rs::hkdf::HKDF_SHA256, salt.unwrap_or(&[0; 32]), ikm, info, out);
}

#[cfg(feature = "fips")]
fn module_hkdf(algorithm: aws_lc_rs::hkdf::Algorithm, salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    use aws_lc_rs::hkdf;
    struct Len(usize);
    impl hkdf::KeyType for Len {
        fn len(&self) -> usize {
            self.0
        }
    }
    let info = [info];
    hkdf::Salt::new(algorithm, salt).extract(ikm).expand(&info, Len(out.len())).and_then(|okm| okm.fill(out)).expect("at most 255 hashes' lengths");
}

/// The HMAC PBKDF2 runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prf {
    Sha256,
    Sha512,
}

/// PBKDF2 (RFC 8018) with `prf` into `out`. `iterations` of 0 is taken as 1.
pub fn pbkdf2(prf: Prf, password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    let iterations = iterations.max(1);
    #[cfg(not(feature = "fips"))]
    match prf {
        Prf::Sha256 => pbkdf2::pbkdf2_hmac::<::sha2::Sha256>(password, salt, iterations, out),
        Prf::Sha512 => pbkdf2::pbkdf2_hmac::<::sha2::Sha512>(password, salt, iterations, out),
    }
    #[cfg(feature = "fips")]
    {
        let alg = match prf {
            Prf::Sha256 => aws_lc_rs::pbkdf2::PBKDF2_HMAC_SHA256,
            Prf::Sha512 => aws_lc_rs::pbkdf2::PBKDF2_HMAC_SHA512,
        };
        aws_lc_rs::pbkdf2::derive(alg, std::num::NonZeroU32::new(iterations).expect("at least 1"), salt, password, out);
    }
}
