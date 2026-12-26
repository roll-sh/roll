//! Passwords on the wire.
//!
//! `caching_sha2_password`, MySQL 8's: the client answers a nonce with
//! `SHA256(password) XOR SHA256(SHA256(SHA256(password)) nonce)`, which a server that knows
//! `SHA256(SHA256(password))` can check in one step. roll keeps that digest of every password, so the
//! other half of the plugin, where a server that doesn't know it asks for the password itself, is
//! never needed: a password is nowhere on the wire, with TLS or without.
//!
//! `mysql_native_password` is the same idea on SHA-1, for clients older than that. MySQL 8.4
//! leaves it off, so nothing here offers it: it is taken from a client that starts with it.

use roll_crypto::legacy::{self, Protects, Refused};
use roll_crypto::sha2::{Digest, Sha256};

pub const CACHING_SHA2: &str = "caching_sha2_password";
pub const NATIVE: &str = "mysql_native_password";

/// What a client mixes its password with: 20 bytes, none of them zero (it is sent as a string).
pub type Nonce = [u8; 20];

pub fn nonce() -> Nonce {
    // 7-bit, as MySQL's: some clients treat it as text.
    roll_crypto::random_array::<20>().map(|b| (b & 0x7f).max(1))
}

/// What is kept of a password to check it: digests, from which one with as much randomness as a key
/// can't be guessed. One that a person chose can, by whoever gets hold of them.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    pub sha2: [u8; 32],
    /// A FIPS build keeps none.
    pub sha1: Option<[u8; 20]>,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

impl Secret {
    pub fn digests(password: &str) -> Secret {
        let sha1 = |data: &[u8]| legacy::sha1_protecting(Protects::MysqlNativePassword, data);
        Secret { sha2: sha256(&sha256(password.as_bytes())), sha1: sha1(password.as_bytes()).and_then(|d| sha1(&d)).ok() }
    }

    /// Tells whether two are of the same password, and nothing else of either.
    pub fn stamp(&self) -> [u8; 16] {
        *sha256(&[&self.sha2[..], b"stamp"].concat()).first_chunk().expect("32 bytes")
    }
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Whether `answer` was made from the password whose double SHA-256 is `kept`.
pub fn check_sha2(kept: &[u8; 32], nonce: &Nonce, answer: &[u8]) -> bool {
    let Ok(mut once) = <[u8; 32]>::try_from(answer) else { return false };
    let mask = sha256(&[&kept[..], nonce].concat());
    once.iter_mut().zip(mask).for_each(|(a, m)| *a ^= m);
    same(&sha256(&once), kept)
}

/// Whether `answer` was made from the password whose double SHA-1 is `kept`. A FIPS build refuses.
pub fn check_native(kept: &[u8; 20], nonce: &Nonce, answer: &[u8]) -> Result<bool, Refused> {
    let Ok(mut once) = <[u8; 20]>::try_from(answer) else { return Ok(false) };
    let mask = legacy::sha1_protecting(Protects::MysqlNativePassword, &[&nonce[..], kept].concat())?;
    once.iter_mut().zip(mask).for_each(|(a, m)| *a ^= m);
    Ok(same(&legacy::sha1_protecting(Protects::MysqlNativePassword, &once)?, kept))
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
        let Secret { sha2, .. } = Secret::digests("rlmy_secret");
        assert!(check_sha2(&sha2, &NONCE, &answer(b"rlmy_secret", &NONCE)));
        assert!(!check_sha2(&sha2, &NONCE, &answer(b"rlmy_secreT", &NONCE)));
        assert!(!check_sha2(&sha2, b"0123456789abcdefghiX", &answer(b"rlmy_secret", &NONCE)));
        assert!(!check_sha2(&sha2, &NONCE, b"") && !check_sha2(&sha2, &NONCE, &[0; 32]));
    }

    /// The digest MySQL shows for `mysql_native_password`'s 'mypass' in its manual, and the client's
    /// half of the exchange.
    #[test]
    fn the_native_password_is_checked_the_same_way() {
        let Secret { sha1, .. } = Secret::digests("mypass");
        if roll_crypto::FIPS {
            assert_eq!(sha1, None);
            return;
        }
        let kept = sha1.unwrap();
        assert_eq!(hex::encode_upper(kept), "6C8989366EAF75BB670AD8EA7A7FC1176A95CEF4");
        let sha1 = |d: &[u8]| legacy::sha1_protecting(Protects::MysqlNativePassword, d).unwrap();
        let answer: Vec<u8> = sha1(b"mypass").iter().zip(sha1(&[&NONCE[..], &kept].concat())).map(|(a, b)| a ^ b).collect();
        assert_eq!(check_native(&kept, &NONCE, &answer), Ok(true));
        assert_eq!(check_native(&kept, &NONCE, &[1; 20]), Ok(false));
        assert_eq!(check_native(&kept, &NONCE, b""), Ok(false));
    }

    #[test]
    fn nonces_have_no_zero_and_stamps_tell_passwords_apart() {
        assert!((0..100).all(|_| nonce().iter().all(|b| (1..128).contains(b))));
        let (a, b) = (Secret::digests("one"), Secret::digests("two"));
        assert!(a.stamp() == Secret::digests("one").stamp() && a.stamp() != b.stamp() && a.sha2[..16] != a.stamp());
    }
}
