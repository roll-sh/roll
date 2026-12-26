//! Passwords on the wire.
//!
//! `caching_sha2_password`, MySQL 8's: the client answers a nonce with
//! `SHA256(password) XOR SHA256(SHA256(SHA256(password)) nonce)`, which a server that knows
//! `SHA256(SHA256(password))` can check (the *fast* path). A server that keeps only a slow, salted
//! hash asks for the password itself (the *full* path): over TLS as it is, else encrypted under
//! the server's RSA key.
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

/// What a server keeps to check a password.
#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    /// Digests of a password with as much randomness as a key (roll's own are): nobody can guess
    /// it from them, and the fast path checks it in one step.
    Digests { sha2: [u8; 32], sha1: Option<[u8; 20]> },
    /// A slow, salted hash (`roll_crypto::password`), for a password a person chose.
    Hash(String),
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

impl Secret {
    /// The digests of a random password (a FIPS build keeps no SHA-1 one).
    pub fn digests(password: &str) -> Secret {
        let sha1 = |data: &[u8]| legacy::sha1_protecting(Protects::MysqlNativePassword, data);
        Secret::Digests { sha2: sha256(&sha256(password.as_bytes())), sha1: sha1(password.as_bytes()).and_then(|d| sha1(&d)).ok() }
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

/// `caching_sha2_password`: the fast path was enough (an OK follows).
pub const FAST_OK: &[u8] = &[1, 3];
/// `caching_sha2_password`: send the password itself.
pub const FULL: &[u8] = &[1, 4];
/// The client's request for the server's RSA key.
pub const KEY_REQUEST: &[u8] = &[2];

/// The server's RSA key, for a client without TLS.
pub fn public_key(out: &mut Vec<u8>, pem: &str) {
    out.push(1);
    out.extend_from_slice(pem.as_bytes());
}

/// The password a client sent in full, over TLS: it ends at its zero byte.
pub fn clear(sent: &[u8]) -> Option<&[u8]> {
    sent.strip_suffix(&[0])
}

/// The password out of what the client encrypted under the server's key: it is XORed with the
/// nonce, over and over, its zero byte included.
pub fn unmask(mut decrypted: Vec<u8>, nonce: &Nonce) -> Option<Vec<u8>> {
    decrypted.iter_mut().zip(nonce.iter().cycle()).for_each(|(b, n)| *b ^= n);
    (decrypted.pop() == Some(0)).then_some(decrypted)
}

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
        let Secret::Digests { sha2, .. } = Secret::digests("rlmy_secret") else { panic!() };
        assert!(check_sha2(&sha2, &NONCE, &answer(b"rlmy_secret", &NONCE)));
        assert!(!check_sha2(&sha2, &NONCE, &answer(b"rlmy_secreT", &NONCE)));
        assert!(!check_sha2(&sha2, b"0123456789abcdefghiX", &answer(b"rlmy_secret", &NONCE)));
        assert!(!check_sha2(&sha2, &NONCE, b"") && !check_sha2(&sha2, &NONCE, &[0; 32]));
    }

    /// The digest MySQL shows for `mysql_native_password`'s 'mypass' in its manual, and the client's
    /// half of the exchange.
    #[test]
    fn the_native_password_is_checked_the_same_way() {
        let Secret::Digests { sha1, .. } = Secret::digests("mypass") else { panic!() };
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
    fn a_password_sent_in_full_ends_at_its_zero() {
        assert_eq!(clear(b"pw\0"), Some(&b"pw"[..]));
        assert_eq!(clear(b"pw"), None);
        let long = [b'x'; 45];
        let masked: Vec<u8> = long.iter().chain(&[0]).zip(NONCE.iter().cycle()).map(|(a, b)| a ^ b).collect();
        assert_eq!(unmask(masked, &NONCE).as_deref(), Some(&long[..]));
        assert_eq!(unmask(b"garbage".to_vec(), &NONCE), None);
        assert!((0..100).all(|_| nonce().iter().all(|b| (1..128).contains(b))));
    }
}
