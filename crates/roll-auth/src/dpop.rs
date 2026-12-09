//! DPoP (RFC 9449) for the side that holds the key: roll's CLI (`roll login`) and tests. A key
//! is an ES256 (P-256) key made per login; [`Key::proof`] signs one request's proof. The
//! resource side's checks are roll-access's (`roll_access::dpop`).

use base64::Engine as _;
use roll_crypto::ring::rand::SystemRandom;
use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Value, json};
use roll_crypto::sha2::Digest as _;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// `ath`: the access token's SHA-256, base64url (RFC 9449 4.2).
pub fn ath(token: &str) -> String {
    b64(&roll_crypto::sha2::Sha256::digest(token.as_bytes()))
}

/// What a proof's `htu` is for a request to `url`: without its query and fragment, a WebSocket's
/// as the HTTP request that opens it.
pub fn htu(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.split_once("://") {
        Some(("ws", rest)) => format!("http://{rest}"),
        Some(("wss", rest)) => format!("https://{rest}"),
        _ => url.to_string(),
    }
}

/// A DPoP key. Never printed: no `Debug`.
pub struct Key {
    pair: EcdsaKeyPair,
    pkcs8: Vec<u8>,
}

impl Key {
    pub fn generate() -> Result<Key, String> {
        let rng = SystemRandom::new();
        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(|_| "making a DPoP key failed".to_string())?;
        Key::from_der(doc.as_ref())
    }

    /// The key as [`Key::pkcs8`] wrote it.
    pub fn from_pkcs8(encoded: &str) -> Result<Key, String> {
        let der = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded.trim()).map_err(|_| "a DPoP key is base64url PKCS#8".to_string())?;
        Key::from_der(&der)
    }

    fn from_der(der: &[u8]) -> Result<Key, String> {
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &SystemRandom::new()).map_err(|_| "not a P-256 DPoP key".to_string())?;
        Ok(Key { pair, pkcs8: der.to_vec() })
    }

    /// The private key, base64url PKCS#8: for keeping it where the token is kept.
    pub fn pkcs8(&self) -> String {
        b64(&self.pkcs8)
    }

    /// The public key as a JWK.
    pub fn jwk(&self) -> Value {
        // An uncompressed point: 0x04, then x and y, 32 bytes each.
        let point = self.pair.public_key().as_ref();
        json!({ "kty": "EC", "crv": "P-256", "x": b64(&point[1..33]), "y": b64(&point[33..65]) })
    }

    /// The JWK's SHA-256 thumbprint (RFC 7638): what a bound token's `cnf.jkt` is.
    pub fn thumbprint(&self) -> String {
        let j = self.jwk();
        // The required members, in lexical order, no whitespace.
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#, j["x"].as_str().unwrap_or_default(), j["y"].as_str().unwrap_or_default());
        b64(&roll_crypto::sha2::Sha256::digest(canonical.as_bytes()))
    }

    /// A proof for one request: `htm` its method, `url` where it goes ([`htu`] is taken of it), and
    /// the access token it carries (`ath`), none at the token endpoint.
    pub fn proof(&self, htm: &str, url: &str, access_token: Option<&str>) -> String {
        let iat = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default();
        self.proof_at(htm, url, access_token, iat, &random_jti())
    }

    /// [`Key::proof`] at a time and with a `jti` of the caller's (tests: a stale or replayed one).
    pub fn proof_at(&self, htm: &str, url: &str, access_token: Option<&str>, iat: i64, jti: &str) -> String {
        let header = json!({ "typ": "dpop+jwt", "alg": "ES256", "jwk": self.jwk() });
        let mut claims = json!({ "jti": jti, "htm": htm, "htu": htu(url), "iat": iat });
        if let Some(t) = access_token {
            claims["ath"] = ath(t).into();
        }
        let input = format!("{}.{}", b64(header.to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        // A fixed-size r || s, as JWS's ES256 is.
        let sig = self.pair.sign(&SystemRandom::new(), input.as_bytes()).map(|s| b64(s.as_ref())).unwrap_or_default();
        format!("{input}.{sig}")
    }
}

fn random_jti() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the system's random source");
    b64(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key survives being kept, and a proof names its method, URL and token.
    #[test]
    fn a_key_round_trips_and_signs() {
        let k = Key::generate().unwrap();
        let again = Key::from_pkcs8(&k.pkcs8()).unwrap();
        assert_eq!(k.thumbprint(), again.thumbprint());
        let p = k.proof("GET", "https://roll.example/v1/mcp?x=1#f", Some("rlo_t"));
        let claims: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!((claims["htm"].as_str(), claims["htu"].as_str()), (Some("GET"), Some("https://roll.example/v1/mcp")));
        assert_eq!(claims["ath"].as_str(), Some(ath("rlo_t").as_str()));
        assert_eq!(htu("wss://roll.example/v1/x?y"), "https://roll.example/v1/x");
    }
}
