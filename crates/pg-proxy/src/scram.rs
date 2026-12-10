//! SCRAM-SHA-256 (RFC 5802, RFC 7677) at the pooled URL: the proxy checks a client's proof
//! against the role's verifier as the compute stores it, and the proof gives it the client's
//! `ClientKey` (`ClientProof XOR HMAC(StoredKey, AuthMessage)`), which logs into the compute as
//! the same role with the same salt (docs/postgres/pooled-url.md, decision 2). No password is
//! ever seen or kept; a `ClientKey` lives only in memory, is zeroed when it goes, and is never in
//! a log or a `Debug`.
//!
//! No channel binding: TLS ends at the edge, so `SCRAM-SHA-256-PLUS` would bind the wrong
//! connection.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::{Digest, Sha256};
use std::fmt;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

/// `SCRAM_RAW_NONCE_LEN`.
const RAW_NONCE: usize = 18;
/// Postgres' `scram_iterations` default, what a mock exchange offers.
const ITERATIONS: u32 = 4096;

/// A role's SCRAM verifier as Postgres keeps it (`rolpassword`):
/// `SCRAM-SHA-256$<iterations>:<salt>$<StoredKey>:<ServerKey>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Verifier {
    pub iterations: u32,
    pub salt: Vec<u8>,
    stored_key: [u8; 32],
    server_key: [u8; 32],
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Verifier { .. }")
    }
}

impl Verifier {
    /// A stored verifier, or `None` for anything else (an MD5 password, a plain one, garbage).
    pub fn parse(stored: &str) -> Option<Verifier> {
        let rest = stored.strip_prefix("SCRAM-SHA-256$")?;
        let (head, keys) = rest.split_once('$')?;
        let (iterations, salt) = head.split_once(':')?;
        let (stored_key, server_key) = keys.split_once(':')?;
        let iterations: u32 = iterations.parse().ok().filter(|i| *i > 0)?;
        let salt = B64.decode(salt).ok().filter(|s| !s.is_empty())?;
        let stored_key = B64.decode(stored_key).ok()?.try_into().ok()?;
        let server_key = B64.decode(server_key).ok()?.try_into().ok()?;
        Some(Verifier { iterations, salt, stored_key, server_key })
    }

    /// What a role that can't log in here answers with, as Postgres' mock authentication: the
    /// same salt for the same name every time (from `secret`, the proxy's own), and keys no proof
    /// matches.
    pub fn mock(secret: &[u8], role: &str) -> Verifier {
        let salt = hmac(secret, role.as_bytes())[..16].to_vec();
        let mut keys = [0u8; 64];
        getrandom::fill(&mut keys).expect("os randomness");
        Verifier {
            iterations: ITERATIONS,
            salt,
            stored_key: keys[..32].try_into().unwrap(),
            server_key: keys[32..].try_into().unwrap(),
        }
    }
}

/// A client's key, from a valid proof: it logs into the compute as the role it was checked for.
#[derive(Clone)]
pub struct Key {
    pub verifier: Verifier,
    client_key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key { .. }")
    }
}

/// A SCRAM message the proxy can't read.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

/// The server's half of an exchange, between its first message and the client's last.
pub struct Server {
    client_first_bare: String,
    server_first: String,
    nonce: String,
    channel_flag: u8,
}

/// How a client's last message ended the exchange.
pub enum Outcome {
    /// The proof matched: the key it yields, and the server's last message (`v=…`).
    Valid { key: Key, server_final: String },
    /// A wrong password (or a mock verifier).
    Wrong,
}

impl Server {
    /// Read a client-first-message (`n,,n=…,r=…`) and answer with the server-first-message.
    pub fn start(client_first: &[u8], v: &Verifier) -> Result<Server, Malformed> {
        let text = std::str::from_utf8(client_first).map_err(|_| Malformed("not UTF-8"))?;
        let channel_flag = *text.as_bytes().first().ok_or(Malformed("empty"))?;
        if !matches!(channel_flag, b'n' | b'y') {
            return Err(Malformed("channel binding isn't supported"));
        }
        // gs2-header: flag, then an authzid (not supported), each ended by a comma.
        let mut parts = text.splitn(3, ',');
        let (_, authzid, bare) = (parts.next(), parts.next().ok_or(Malformed("no gs2 header"))?, parts.next().ok_or(Malformed("no gs2 header"))?);
        if !authzid.is_empty() {
            return Err(Malformed("an authorization identity isn't supported"));
        }
        let mut attrs = bare.split(',');
        let user = attrs.next().ok_or(Malformed("no user"))?;
        if !user.starts_with("n=") {
            return Err(Malformed("expected n="));
        }
        let client_nonce = attrs.next().and_then(|a| a.strip_prefix("r=")).ok_or(Malformed("expected r="))?;
        if client_nonce.is_empty() || !client_nonce.bytes().all(|c| (0x21..=0x7e).contains(&c) && c != b',') {
            return Err(Malformed("bad nonce"));
        }
        let nonce = format!("{client_nonce}{}", random_nonce());
        let server_first = format!("r={nonce},s={},i={}", B64.encode(&v.salt), v.iterations);
        Ok(Server { client_first_bare: bare.to_string(), server_first, nonce, channel_flag })
    }

    pub fn server_first(&self) -> &str {
        &self.server_first
    }

    /// Read the client-final-message and check its proof against `v`.
    pub fn finish(self, client_final: &[u8], v: &Verifier) -> Result<Outcome, Malformed> {
        let text = std::str::from_utf8(client_final).map_err(|_| Malformed("not UTF-8"))?;
        let (without_proof, proof) = text.rsplit_once(",p=").ok_or(Malformed("no proof"))?;
        let mut attrs = without_proof.split(',');
        let binding = attrs.next().and_then(|a| a.strip_prefix("c=")).ok_or(Malformed("expected c="))?;
        let expected = if self.channel_flag == b'n' { "biws" } else { "eSws" };
        if binding != expected {
            return Err(Malformed("unexpected channel binding"));
        }
        if attrs.next().and_then(|a| a.strip_prefix("r=")) != Some(self.nonce.as_str()) {
            return Err(Malformed("nonce does not match"));
        }
        let proof: [u8; 32] = B64.decode(proof).ok().and_then(|p| p.try_into().ok()).ok_or(Malformed("bad proof"))?;
        let auth_message = format!("{},{},{without_proof}", self.client_first_bare, self.server_first);
        let signature = hmac(&v.stored_key, auth_message.as_bytes());
        let client_key = Zeroizing::new(xor(&proof, &signature));
        let stored: [u8; 32] = Sha256::digest(&client_key[..]).into();
        if !same(&stored, &v.stored_key) {
            return Ok(Outcome::Wrong);
        }
        let server_final = format!("v={}", B64.encode(hmac(&v.server_key, auth_message.as_bytes())));
        Ok(Outcome::Valid { key: Key { verifier: v.clone(), client_key }, server_final })
    }
}

/// The client's half toward the compute, logging in with a [`Key`].
pub struct Client {
    nonce: String,
    client_first_bare: String,
    expected_server: Option<[u8; 32]>,
}

impl Client {
    /// The client-first-message (`n,,n=,r=…`): Postgres takes the user from the startup packet.
    pub fn start() -> (Client, String) {
        let nonce = random_nonce();
        let bare = format!("n=,r={nonce}");
        let first = format!("n,,{bare}");
        (Client { nonce, client_first_bare: bare, expected_server: None }, first)
    }

    /// The client-final-message for the server's first: refused unless the server offers the
    /// key's own salt and iterations (the verifier it was checked against is the compute's).
    pub fn proof(&mut self, server_first: &[u8], key: &Key) -> Result<String, Malformed> {
        let text = std::str::from_utf8(server_first).map_err(|_| Malformed("not UTF-8"))?;
        let mut attrs = text.split(',');
        let nonce = attrs.next().and_then(|a| a.strip_prefix("r=")).ok_or(Malformed("expected r="))?;
        let salt = attrs.next().and_then(|a| a.strip_prefix("s=")).ok_or(Malformed("expected s="))?;
        let iterations = attrs.next().and_then(|a| a.strip_prefix("i=")).ok_or(Malformed("expected i="))?;
        if !nonce.starts_with(&self.nonce) || nonce.len() == self.nonce.len() {
            return Err(Malformed("nonce does not match"));
        }
        if B64.decode(salt).ok().as_deref() != Some(&key.verifier.salt[..]) || iterations.parse::<u32>().ok() != Some(key.verifier.iterations) {
            return Err(Malformed("the role's verifier changed"));
        }
        let without_proof = format!("c=biws,r={nonce}");
        let auth_message = format!("{},{text},{without_proof}", self.client_first_bare);
        let stored: [u8; 32] = Sha256::digest(&key.client_key[..]).into();
        let proof = xor(&key.client_key, &hmac(&stored, auth_message.as_bytes()));
        self.expected_server = Some(hmac(&key.verifier.server_key, auth_message.as_bytes()));
        Ok(format!("{without_proof},p={}", B64.encode(proof)))
    }

    /// Whether the server's last message (`v=…`) proves it holds the verifier.
    pub fn verify(&self, server_final: &[u8]) -> bool {
        let Some(expected) = self.expected_server else { return false };
        let got = std::str::from_utf8(server_final).ok().and_then(|t| t.strip_prefix("v=")).and_then(|s| B64.decode(s).ok());
        got.is_some_and(|g| same(&g, &expected))
    }
}

/// The verifier Postgres would store for `password` with `salt`, at its default iterations. Only
/// for a password SASLprep leaves as it is (printable ASCII): `None` for any other.
pub fn verifier(password: &str, salt: &[u8; 16]) -> Option<String> {
    if !password.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return None;
    }
    // Hi(): PBKDF2 with HMAC-SHA-256, one block.
    let mut u = hmac(password.as_bytes(), &[&salt[..], &1u32.to_be_bytes()].concat());
    let mut salted = u;
    for _ in 1..ITERATIONS {
        u = hmac(password.as_bytes(), &u);
        salted = xor(&salted, &u);
    }
    let client_key = Zeroizing::new(hmac(&salted, b"Client Key"));
    let stored: [u8; 32] = Sha256::digest(&client_key[..]).into();
    let server = hmac(&salted, b"Server Key");
    Some(format!("SCRAM-SHA-256${ITERATIONS}:{}${}:{}", B64.encode(salt), B64.encode(stored), B64.encode(server)))
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    m.update(data);
    m.finalize().into_bytes().into()
}

fn xor(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// Equal, in time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_nonce() -> String {
    let mut raw = [0u8; RAW_NONCE];
    getrandom::fill(&mut raw).expect("os randomness");
    B64.encode(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use postgres_protocol::authentication::sasl::{ChannelBinding, ScramSha256};

    /// A real client (tokio-postgres' SCRAM) against the proxy's server half.
    fn login(password: &str, v: &Verifier) -> Option<Key> {
        let mut client = ScramSha256::new(password.as_bytes(), ChannelBinding::unsupported());
        let server = Server::start(client.message(), v).unwrap();
        client.update(server.server_first().as_bytes()).unwrap();
        match server.finish(client.message(), v).unwrap() {
            Outcome::Valid { key, server_final } => {
                client.finish(server_final.as_bytes()).expect("the client accepts the server's signature");
                Some(key)
            }
            Outcome::Wrong => None,
        }
    }

    #[test]
    fn a_proof_yields_the_client_key_that_logs_in_again() {
        // The verifier as roll stores it (`roles::scram_verifier`).
        let v = Verifier::parse(&postgres_protocol::password::scram_sha_256(b"s3cret")).unwrap();
        assert!(login("wrong", &v).is_none());
        let key = login("s3cret", &v).expect("the right password");

        // The key logs in as the role again, against the same verifier: the compute's check.
        let (mut client, first) = Client::start();
        let server = Server::start(first.as_bytes(), &v).unwrap();
        let last = client.proof(server.server_first().as_bytes(), &key).unwrap();
        let Outcome::Valid { server_final, .. } = server.finish(last.as_bytes(), &v).unwrap() else { panic!("the key's proof was refused") };
        assert!(client.verify(server_final.as_bytes()));
        assert!(!client.verify(b"v=AAAA"));

        // Another verifier for the role (a rotation) isn't logged into with the old key.
        let rotated = Verifier::parse(&postgres_protocol::password::scram_sha_256(b"new")).unwrap();
        let (mut client, first) = Client::start();
        let server = Server::start(first.as_bytes(), &rotated).unwrap();
        assert!(client.proof(server.server_first().as_bytes(), &key).is_err());
        assert!(format!("{key:?}{v:?}").chars().all(|c| !c.is_ascii_digit()), "nothing secret in Debug");
    }

    #[test]
    fn a_verifier_with_a_given_salt_is_what_postgres_would_store() {
        let v = verifier("s3cret-Pass_1", &[7; 16]).unwrap();
        assert!(login("s3cret-Pass_1", &Verifier::parse(&v).unwrap()).is_some());
        assert_eq!(verifier("s3cret-Pass_1", &[7; 16]), Some(v));
        assert_eq!(verifier("with space", &[7; 16]), None);
    }

    #[test]
    fn a_mock_verifier_is_the_same_salt_and_no_password() {
        let (a, b) = (Verifier::mock(b"k", "ghost"), Verifier::mock(b"k", "ghost"));
        assert_eq!(a.salt, b.salt);
        assert_ne!(a.salt, Verifier::mock(b"k", "other").salt);
        assert!(login("", &a).is_none());
        assert!(Verifier::parse("md5abcdef").is_none());
    }
}
