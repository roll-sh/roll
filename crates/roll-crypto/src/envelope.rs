//! CMS envelopes' cryptography (feature `envelope`; roll secrets' SCEP, RFC 8894): RSA PKCS#1 v1.5
//! key transport and AES-CBC content encryption, as SCEP clients (Apple's, Intune's, Jamf's, sscep)
//! speak them.
//!
//! On aws-lc in every build (the FIPS module in a FIPS build), never RustCrypto's `rsa`: its
//! decryption isn't constant-time (RUSTSEC-2023-0071, the Marvin attack), and a SCEP server decrypts
//! whatever anyone posts. Unwrapping never fails on a bad ciphertext either ([`unwrap_key`]): a
//! wrong padding gives a random key, so what follows fails the same way whether the padding was
//! right or not, and the server is no padding oracle (Bleichenbacher's attack).
//!
//! A FIPS build does these in the module, but PKCS#1 v1.5 key transport isn't one of its approved
//! services (SP 800-131A rev. 2); AES-CBC is.

use aws_lc_rs::cipher::{AES_128, AES_192, AES_256, DecryptionContext, PaddedBlockDecryptingKey, PaddedBlockEncryptingKey, UnboundCipherKey};
use aws_lc_rs::rsa::{Pkcs1PrivateDecryptingKey, Pkcs1PublicEncryptingKey, PrivateDecryptingKey, PublicEncryptingKey};
use zeroize::Zeroizing;

/// The content-encryption key wrapped for an RSA key (PKCS#1 v1.5), opened with that key's private
/// half (`pkcs8`, PKCS#8 DER): `len` bytes. Whatever `wrapped` is, the answer is `len` bytes: the
/// key it carries when its padding is right and it's `len` long, random bytes otherwise, so a
/// caller that then fails on the content fails alike either way. `None` only when `pkcs8` isn't an
/// RSA key (the caller's own, never the peer's).
pub fn unwrap_key(pkcs8: &[u8], wrapped: &[u8], len: usize) -> Option<Zeroizing<Vec<u8>>> {
    let key = Pkcs1PrivateDecryptingKey::new(PrivateDecryptingKey::from_pkcs8(pkcs8).ok()?).ok()?;
    // Made first, so both outcomes do the same work.
    let mut stand_in = Zeroizing::new(vec![0u8; len]);
    crate::random(&mut stand_in);
    let mut out = Zeroizing::new(vec![0u8; key.min_output_size()]);
    let opened = match key.decrypt(wrapped, &mut out) {
        Ok(plain) => plain.len(),
        Err(_) => usize::MAX,
    };
    if opened == len {
        out.truncate(len);
        Some(out)
    } else {
        Some(stand_in)
    }
}

/// `key` wrapped for the RSA public key `spki` (X.509 SubjectPublicKeyInfo DER), PKCS#1 v1.5.
pub fn wrap_key(spki: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    let public = Pkcs1PublicEncryptingKey::new(PublicEncryptingKey::from_der(spki).map_err(|_| "not an RSA public key".to_string())?).map_err(|_| "not an RSA public key".to_string())?;
    let mut out = vec![0u8; public.ciphertext_size()];
    let n = public.encrypt(key, &mut out).map_err(|_| "wrapping a key".to_string())?.len();
    out.truncate(n);
    Ok(out)
}

fn aes(key: &[u8]) -> Option<UnboundCipherKey> {
    let alg = match key.len() {
        16 => &AES_128,
        24 => &AES_192,
        32 => &AES_256,
        _ => return None,
    };
    UnboundCipherKey::new(alg, key).ok()
}

/// AES-CBC with PKCS#7 padding: `ct` opened under `key` (16, 24 or 32 bytes) and `iv`. `None` for a
/// wrong key size or padding.
pub fn aes_cbc_decrypt(key: &[u8], iv: &[u8; 16], ct: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(aes(key)?).ok()?;
    let mut buf = Zeroizing::new(ct.to_vec());
    let n = key.decrypt(&mut buf, DecryptionContext::Iv128((*iv).into())).ok()?.len();
    buf.truncate(n);
    Some(buf)
}

/// AES-CBC with PKCS#7 padding under `key` (16, 24 or 32 bytes) and a fresh random IV: the IV and
/// the ciphertext. `None` for a wrong key size.
pub fn aes_cbc_encrypt(key: &[u8], msg: &[u8]) -> Option<([u8; 16], Vec<u8>)> {
    let key = PaddedBlockEncryptingKey::cbc_pkcs7(aes(key)?).ok()?;
    let mut buf = msg.to_vec();
    let context = key.encrypt(&mut buf).ok()?;
    let iv: &[u8] = (&context).try_into().ok()?;
    Some((iv.try_into().ok()?, buf))
}
