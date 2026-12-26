//! Passwords given in SQL: what is kept of one, and how weak one may be.
//!
//! roll keeps `SHA256(SHA256(password))`, what `caching_sha2_password` checks a login with in one
//! exchange. It is fast to compute: whoever got hold of it could try billions of passwords a second.
//! That is nothing against the 170 random bits of the passwords roll makes itself, and all against
//! one a person thought of, so those have to be of some length and not a known word with a tail.

use mysql_types::{Error, Result};
use std::borrow::Cow;
use roll_crypto::sha2::{Digest, Sha256};

const SHORTEST: usize = 12;
/// From here on it may be of one kind of character: words with spaces.
const LONG: usize = 20;
/// Longer is refused before it is hashed.
const LONGEST: usize = 256;

/// What a guesser tries first, with whatever stands before or after it.
const WORDS: [&str; 16] = [
    "password", "passwort", "passw", "qwerty", "qwertz", "azerty", "letmein", "welcome", "admin", "administrator", "changeme", "secret", "mysql", "root", "test", "abc",
];

pub fn verifier(password: &[u8], user: &str) -> Result<[u8; 32]> {
    if let Some(why) = weakness(password, user) {
        return Err(Error::new(1819, format!("Your password does not satisfy the current policy requirements: {why}")));
    }
    Ok(Sha256::digest(Sha256::digest(password)).into())
}

/// A statement as others may see it, in the process list: one that may have a password in it is shown
/// up to its first quote. Where a text ends hangs on the session's `sql_mode`, so nothing after that
/// is sure to be no part of one.
pub fn hidden(text: &str) -> Cow<'_, str> {
    let has = |word: &str| text.as_bytes().windows(word.len()).any(|w| w.eq_ignore_ascii_case(word.as_bytes()));
    match text.find(['\'', '"']).filter(|_| has("identified") || has("password")) {
        Some(at) => Cow::Owned(format!("{}'<secret>' ...", &text[..at])),
        None => Cow::Borrowed(text),
    }
}

fn weakness(password: &[u8], user: &str) -> Option<String> {
    let text = String::from_utf8_lossy(password).to_lowercase();
    let kinds = [u8::is_ascii_lowercase, u8::is_ascii_uppercase, u8::is_ascii_digit].iter().filter(|is| password.iter().any(|b| is(b))).count()
        + password.iter().any(|b| !b.is_ascii_alphanumeric()) as usize;
    let different = { let mut c: Vec<char> = text.chars().collect(); c.sort_unstable(); c.dedup(); c.len() };
    let letters: String = text.chars().filter(|c| c.is_alphabetic()).collect();
    match password.len() {
        n if n < SHORTEST => return Some(format!("it is to have at least {SHORTEST} characters")),
        n if n > LONGEST => return Some(format!("it is to have at most {LONGEST} characters")),
        n if n < LONG && kinds < 3 => return Some(format!("with fewer than {LONG} characters it is to have three of these: lower case, upper case, digits, others")),
        _ => {}
    }
    if different < 6 {
        return Some("it repeats a few characters".into());
    }
    if user.len() > 2 && text.contains(&user.to_lowercase()) {
        return Some("it has the user's name in it".into());
    }
    WORDS.contains(&letters.as_str()).then(|| "it is a word that is guessed first".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_that_is_soon_guessed_is_refused() {
        let ok = |p: &str| weakness(p.as_bytes(), "shop").is_none();
        assert!(ok("Kx7-mwq2-Lp9") && ok("correct horse battery staple"));
        for weak in ["", "Sh0rt!", "Password123!", "alllowercase99", "aaaaaaaaaaaaaaaaaaaaaaaa", "my-shop-2026-DB", "Welcome-2026!"] {
            assert!(!ok(weak), "{weak}");
        }
        assert_eq!(verifier(b"short", "a").unwrap_err().code, 1819);
    }

    #[test]
    fn a_password_isnt_seen_in_the_process_list() {
        for text in ["CREATE USER a IDENTIFIED BY 'horse battery'", "alter user a identified by \"horse\"", "SET PASSWORD = 'it''s a horse'", "SET PASSWORD='\\'horse'", "create user a identified by 'horse"] {
            assert!(!hidden(text).contains("horse"), "{}", hidden(text));
        }
        assert_eq!(hidden("CREATE USER a IDENTIFIED BY 'x' COMMENT 'y'"), "CREATE USER a IDENTIFIED BY '<secret>' ...");
        assert_eq!(hidden("SELECT 'horse'"), "SELECT 'horse'");
    }

    #[test]
    fn what_is_kept_is_what_the_protocol_checks() {
        let v = verifier(b"correct horse battery staple", "u").unwrap();
        assert_eq!(v, <[u8; 32]>::from(Sha256::digest(Sha256::digest(b"correct horse battery staple"))));
    }
}
