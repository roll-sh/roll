//! Passwords on the wire.
//!
//! `caching_sha2_password`, MySQL 8's: the client answers a nonce with
//! `SHA256(password) XOR SHA256(SHA256(SHA256(password)) nonce)`, which a server that knows
//! `SHA256(SHA256(password))` can check in one step. roll keeps that digest of every password, so the
//! other half of the plugin, where a server that doesn't know it asks for the password itself, is
//! never needed: a password is nowhere on the wire, with TLS or without.
//!
//! `mysql_native_password`, the same idea on SHA-1, isn't there: MySQL 8.4 leaves it off, and nothing here
//! keeps a SHA-1 of a password. A client that begins with it is asked again.

use roll_crypto::sha2::{Digest, Sha256};

pub const CACHING_SHA2: &str = "caching_sha2_password";

/// What a client mixes its password with: 20 bytes, none of them zero (it is sent as a string).
pub type Nonce = [u8; 20];

pub fn nonce() -> Nonce {
    // 7-bit, as MySQL's: some clients treat it as text.
    roll_crypto::random_array::<20>().map(|b| (b & 0x7f).max(1))
}

/// What is kept of a password to check it, `SHA256(SHA256(password))`: from it, one with as much
/// randomness as a key can't be guessed. One that a person chose can, by whoever gets hold of it.
pub fn verifier(password: &str) -> [u8; 32] {
    sha256(&sha256(password.as_bytes()))
}

/// Tells whether two verifiers are of the same password, and nothing else of either.
pub fn stamp(verifier: &[u8; 32]) -> [u8; 16] {
    *sha256(&[&verifier[..], b"stamp"].concat()).first_chunk().expect("32 bytes")
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether `answer` was made from the password whose [`verifier`] is `kept`.
pub fn check(kept: &[u8; 32], nonce: &Nonce, answer: &[u8]) -> bool {
    let Ok(mut once) = <[u8; 32]>::try_from(answer) else { return false };
    let mask = sha256(&[&kept[..], nonce].concat());
    once.iter_mut().zip(mask).for_each(|(a, m)| *a ^= m);
    same(&sha256(&once), kept)
}

/// Ask the client to answer `nonce` as `plugin` does.
pub fn switch(out: &mut Vec<u8>, plugin: &str, nonce: &Nonce) {
    out.push(0xfe);
    out.extend_from_slice(plugin.as_bytes());
    out.push(0);
    out.extend_from_slice(nonce);
    out.push(0);
}

/// `caching_sha2_password`: the answer was right (an OK follows).
pub const FAST_OK: &[u8] = &[1, 3];

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: Nonce = *b"0123456789abcdefghij";

    /// The client's half of `caching_sha2_password`.
    fn answer(password: &[u8], nonce: &Nonce) -> Vec<u8> {
        let once = sha256(password);
        let mask = sha256(&[&sha256(&once)[..], nonce].concat());
        once.iter().zip(mask).map(|(a, b)| a ^ b).collect()
    }

    #[test]
    fn only_the_right_password_under_this_nonce_passes() {
        let sha2 = verifier("rlmy_secret");
        assert!(check(&sha2, &NONCE, &answer(b"rlmy_secret", &NONCE)));
        assert!(!check(&sha2, &NONCE, &answer(b"rlmy_secreT", &NONCE)));
        assert!(!check(&sha2, b"0123456789abcdefghiX", &answer(b"rlmy_secret", &NONCE)));
        assert!(!check(&sha2, &NONCE, b"") && !check(&sha2, &NONCE, &[0; 32]));
    }

    #[test]
    fn nonces_have_no_zero_and_stamps_tell_passwords_apart() {
        assert!((0..100).all(|_| nonce().iter().all(|b| (1..128).contains(b))));
        let (a, b) = (verifier("one"), verifier("two"));
        assert!(stamp(&a) == stamp(&verifier("one")) && stamp(&a) != stamp(&b) && a[..16] != stamp(&a));
    }
}
