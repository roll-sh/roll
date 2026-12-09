//! Password hashes, as PHC strings (docs/secrets.md, "A FIPS build", Decided 2): roll accounts'
//! email codes, S3 IAM users' console passwords and roll apps' environment passwords.
//!
//! - An ordinary build hashes with argon2id (19 MiB, 2 passes, 1 lane: OWASP's recommendation),
//!   exactly as before.
//! - A FIPS build hashes with PBKDF2-HMAC-SHA256 on the module, at [`PBKDF2_ITERATIONS`] (OWASP's
//!   Password Storage Cheat Sheet) with a 16-byte salt: `$pbkdf2-sha256$i=…,l=32$salt$hash`.
//!   Secrets shorter than 14 bytes (a six-digit email code) are hashed the same way, though
//!   SP 800-132's approval starts at 14.
//! - Both builds verify both kinds, so neither locks out what the other wrote. A FIPS build asks
//!   for a rehash ([`Check::rehash`]) of an argon2 hash (or a PBKDF2 hash of fewer iterations) it
//!   verifies, and the caller stores [`hash`]'s new one.
//!
//! Hashing is CPU-heavy: callers run it on the blocking pool. Neither a password nor a hash is
//! ever in an error here.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD as B64;

/// PBKDF2-HMAC-SHA256's iterations (OWASP's Password Storage Cheat Sheet: 600,000).
pub const PBKDF2_ITERATIONS: u32 = 600_000;
const PBKDF2_ID: &str = "pbkdf2-sha256";
const SALT: usize = 16;
const OUT: usize = 32;

fn argon2() -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::new(19_456, 2, 1, None).expect("valid argon2 parameters"))
}

/// A new hash of `password`: argon2id, or PBKDF2-HMAC-SHA256 in a FIPS build.
pub fn hash(password: &[u8]) -> Result<String, String> {
    let salt: [u8; SALT] = crate::random_array();
    if crate::FIPS {
        Ok(pbkdf2_hash(password, &salt, PBKDF2_ITERATIONS))
    } else {
        let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
        argon2().hash_password(password, &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
    }
}

fn pbkdf2_hash(password: &[u8], salt: &[u8], iterations: u32) -> String {
    let mut out = zeroize::Zeroizing::new([0u8; OUT]);
    crate::kdf::pbkdf2(crate::kdf::Prf::Sha256, password, salt, iterations, out.as_mut());
    format!("${PBKDF2_ID}$i={iterations},l={OUT}${}${}", B64.encode(salt), B64.encode(out.as_ref()))
}

/// What [`verify`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Check {
    /// The password is the one the hash was made from.
    pub matches: bool,
    /// It matches, and this build hashes differently now: store [`hash`]'s new hash.
    pub rehash: bool,
}

/// Whether `password` is the one `hash` was made from (argon2 or PBKDF2-HMAC-SHA256, in every
/// build). A hash that doesn't parse matches nothing.
pub fn verify(password: &[u8], hash: &str) -> Check {
    let no = Check { matches: false, rehash: false };
    if let Some(rest) = hash.strip_prefix(&format!("${PBKDF2_ID}$")) {
        let mut parts = rest.split('$');
        let (Some(params), Some(salt), Some(want), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return no };
        let mut iterations = None;
        let mut len = None;
        for p in params.split(',') {
            match p.split_once('=') {
                Some(("i", v)) => iterations = v.parse::<u32>().ok().filter(|i| *i > 0),
                Some(("l", v)) => len = v.parse::<usize>().ok(),
                _ => return no,
            }
        }
        let (Some(iterations), Ok(salt), Ok(want)) = (iterations, B64.decode(salt), B64.decode(want)) else { return no };
        if len.unwrap_or(OUT) != want.len() || want.len() != OUT {
            return no;
        }
        let mut got = zeroize::Zeroizing::new([0u8; OUT]);
        crate::kdf::pbkdf2(crate::kdf::Prf::Sha256, password, &salt, iterations, got.as_mut());
        let matches = constant_eq(got.as_ref(), &want);
        return Check { matches, rehash: matches && crate::FIPS && iterations < PBKDF2_ITERATIONS };
    }
    // argon2 hashes: every build verifies them (a FIPS build only to move them to PBKDF2).
    let matches = PasswordHash::new(hash).is_ok_and(|h| argon2().verify_password(password, &h).is_ok());
    Check { matches, rehash: matches && crate::FIPS }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
