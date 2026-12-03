//! DPoP, sender-constrained tokens (RFC 9449; MCP's SEP-1932): docs/permissions.md, "DPoP".
//!
//! A client that sends a `DPoP` proof to the token endpoint gets tokens bound to its key (the
//! JWK's SHA-256 thumbprint, `grant_secrets.jkt`, RFC 9449 6.1's `cnf.jkt`). Once bound, the
//! access token works only as `Authorization: DPoP <token>` with a fresh proof by that key for
//! that very request ([`check`], in the gate before the evaluator decides anything), and its
//! refresh token only with a proof by that key. Clients that send no proof get bearer tokens as
//! before: binding is offered, not required.

use sha2::Digest as _;
use std::collections::HashMap;
use std::sync::Mutex;

/// The algorithms a proof may be signed with. Never `none`, never a shared-secret HS*.
pub const ALGS: [&str; 3] = ["ES256", "EdDSA", "RS256"];

/// How far a proof's `iat` may be from roll's clock, either way, in seconds; a `jti` is kept that
/// long after its `iat`, so a proof is refused as stale before it can be forgotten.
pub const WINDOW_S: i64 = 60;

/// A proof is a small JWT: anything bigger isn't one.
const MAX_PROOF: usize = 8 << 10;

/// What a valid proof says.
#[derive(Debug)]
pub struct Proof {
    /// The key's SHA-256 JWK thumbprint (RFC 7638), base64url.
    pub jkt: String,
    pub jti: String,
    pub iat: i64,
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// `ath`: the access token's SHA-256, base64url.
pub fn ath(token: &str) -> String {
    b64(&sha2::Sha256::digest(token.as_bytes()))
}

/// The one `DPoP` header of a request: none, or more than one, is no proof (RFC 9449 4.3).
pub fn header(headers: &axum::http::HeaderMap) -> Option<&str> {
    let mut all = headers.get_all("dpop").iter();
    let one = all.next()?;
    if all.next().is_some() {
        return None;
    }
    one.to_str().ok()
}

/// Whether a proof's `htu` names `expected` (RFC 9449 4.3, 9: scheme, host, port and path; the
/// query and fragment aren't compared).
fn same_uri(claimed: &str, expected: &str) -> bool {
    let (Ok(c), Ok(e)) = (url::Url::parse(claimed), url::Url::parse(expected)) else { return false };
    c.scheme() == e.scheme() && c.host_str() == e.host_str() && c.port_or_known_default() == e.port_or_known_default() && c.path() == e.path()
}

/// Check one proof (RFC 9449 4.3) for a request of method `htm` to `htu`, carrying `token`
/// (`ath`; none at the token endpoint), at `now` (unix seconds). Why not, when it isn't valid.
pub fn check(proof: &str, htm: &str, htu: &str, token: Option<&str>, now: i64) -> Result<Proof, &'static str> {
    use base64::Engine as _;
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};
    if proof.len() > MAX_PROOF {
        return Err("the DPoP proof is too large");
    }
    let mut parts = proof.split('.');
    let raw = parts.next().and_then(|h| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(h).ok()).and_then(|h| serde_json::from_slice::<serde_json::Value>(&h).ok()).ok_or("the DPoP proof isn't a JWT")?;
    if raw["typ"].as_str() != Some("dpop+jwt") {
        return Err("the DPoP proof's typ isn't dpop+jwt");
    }
    if !raw["alg"].as_str().is_some_and(|a| ALGS.contains(&a)) {
        return Err("the DPoP proof's alg isn't one roll takes (ES256, EdDSA, RS256)");
    }
    let jwk = raw.get("jwk").and_then(|j| j.as_object()).ok_or("the DPoP proof's header has no jwk")?;
    // A public key only: a private member means the client sent its secret.
    if ["d", "p", "q", "dp", "dq", "qi", "k", "oth"].iter().any(|m| jwk.contains_key(*m)) {
        return Err("the DPoP proof's jwk holds a private key");
    }
    // An RSA key of 2048 bits at least.
    if jwk.get("kty").and_then(|k| k.as_str()) == Some("RSA") && jwk.get("n").and_then(|n| n.as_str()).and_then(|n| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n).ok()).is_none_or(|n| n.len() < 256) {
        return Err("the DPoP proof's RSA key is under 2048 bits");
    }
    let header = jsonwebtoken::decode_header(proof).map_err(|_| "the DPoP proof's header doesn't parse")?;
    if !matches!(header.alg, Algorithm::ES256 | Algorithm::EdDSA | Algorithm::RS256) {
        return Err("the DPoP proof's alg isn't one roll takes (ES256, EdDSA, RS256)");
    }
    let jwk = header.jwk.ok_or("the DPoP proof's header has no jwk")?;
    let key = DecodingKey::from_jwk(&jwk).map_err(|_| "the DPoP proof's jwk isn't a key roll reads")?;
    let mut v = Validation::new(header.alg);
    v.set_required_spec_claims::<&str>(&[]);
    v.validate_exp = false;
    v.validate_aud = false;
    let claims = jsonwebtoken::decode::<serde_json::Value>(proof, &key, &v).map_err(|_| "the DPoP proof's signature doesn't check out with its jwk")?.claims;
    let jti = claims["jti"].as_str().filter(|j| !j.is_empty() && j.len() <= 256).ok_or("the DPoP proof has no jti")?;
    if claims["htm"].as_str() != Some(htm) {
        return Err("the DPoP proof's htm isn't this request's method");
    }
    if !claims["htu"].as_str().is_some_and(|u| same_uri(u, htu)) {
        return Err("the DPoP proof's htu isn't this request's URL");
    }
    let iat = claims["iat"].as_i64().ok_or("the DPoP proof has no iat")?;
    if (now - iat).abs() > WINDOW_S {
        return Err("the DPoP proof's iat is more than a minute from roll's clock: make a fresh one (and check the clock)");
    }
    if let Some(t) = token
        && !claims["ath"].as_str().is_some_and(|a| roll_auth::constant_eq(a.as_bytes(), ath(t).as_bytes()))
    {
        return Err("the DPoP proof's ath isn't this token's hash");
    }
    let jkt = jwk.thumbprint(jsonwebtoken::jwk::ThumbprintHash::SHA256).map_err(|_| "the DPoP proof's jwk has no thumbprint")?;
    Ok(Proof { jkt, jti: jti.to_string(), iat })
}

/// `jti`s one token may have had seen within the window, on a node (about 80 requests a second).
const PER_TOKEN: usize = 5_000;
/// `jti`s kept in all, on a node.
const ALL: usize = 200_000;

/// The proofs seen lately, per token (keyed by its `ath`), each until it would be stale anyway.
/// Per node: a proof replayed to another node inside the window is a narrow risk roll accepts
/// (docs/permissions.md, "DPoP"), and the token is still bound to the key.
#[derive(Default)]
pub struct Seen(Mutex<Jtis>);

/// Per token (its `ath`), each `jti` and until when it's kept; and how many are kept in all.
#[derive(Default)]
pub struct Jtis {
    by_token: HashMap<String, HashMap<String, i64>>,
    count: usize,
}

impl Seen {
    /// Whether `jti` is new for `token`; remembered until `iat` + the window. Full (one token's
    /// share, or everyone's), it's refused: a proof never passes unremembered.
    pub fn first(&self, token: &str, p: &Proof, now: i64) -> Result<(), &'static str> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Jtis { by_token: map, count } = &mut *guard;
        if *count >= ALL {
            map.retain(|_, jtis| {
                jtis.retain(|_, until| *until > now);
                !jtis.is_empty()
            });
            *count = map.values().map(HashMap::len).sum();
            if *count >= ALL {
                return Err("too many DPoP proofs on this node lately: try again in a minute");
            }
        }
        let jtis = map.entry(token.to_string()).or_default();
        let before = jtis.len();
        jtis.retain(|_, until| *until > now);
        *count -= before - jtis.len();
        if jtis.contains_key(&p.jti) {
            return Err("the DPoP proof's jti was used already: make a fresh proof for every request");
        }
        if jtis.len() >= PER_TOKEN {
            return Err("too many DPoP proofs for this token lately: try again in a minute");
        }
        jtis.insert(p.jti.clone(), p.iat + WINDOW_S);
        *count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7638 3.1's thumbprint, and a proof by roll's CLI key checks out (its jkt as the CLI
    /// computes it) for its own method and URL only.
    #[test]
    fn thumbprints_and_proofs() {
        let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_value(serde_json::json!({
            "kty": "RSA", "e": "AQAB", "alg": "RS256", "kid": "2011-04-29",
            "n": "0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw",
        })).unwrap();
        assert_eq!(jwk.thumbprint(jsonwebtoken::jwk::ThumbprintHash::SHA256).unwrap(), "NzbLsXh8uDCcd-6MNwXF4W_7noWXFZAfHkxZsRGC9Xs");
        let key = roll_auth::dpop::Key::generate().unwrap();
        let now = 1_800_000_000;
        let proof = key.proof_at("POST", "https://roll.example/v1/mcp", Some("rlo_x"), now, "j1");
        let p = check(&proof, "POST", "https://roll.example/v1/mcp", Some("rlo_x"), now).unwrap();
        assert_eq!(p.jkt, key.thumbprint());
        assert!(check(&proof, "GET", "https://roll.example/v1/mcp", Some("rlo_x"), now).is_err(), "htm");
        assert!(check(&proof, "POST", "https://roll.example/v1/projects", Some("rlo_x"), now).is_err(), "htu");
        assert!(check(&proof, "POST", "https://roll.example/v1/mcp", Some("rlo_y"), now).is_err(), "ath");
        assert!(check(&proof, "POST", "https://roll.example/v1/mcp", Some("rlo_x"), now + WINDOW_S + 1).is_err(), "stale");
        // EdDSA too (an Ed25519 key's JWK, signed by hand).
        use base64::Engine as _;
        use ed25519_dalek::Signer as _;
        let ed = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let header = serde_json::json!({ "typ": "dpop+jwt", "alg": "EdDSA", "jwk": { "kty": "OKP", "crv": "Ed25519", "x": b64(ed.verifying_key().as_bytes()) } });
        let claims = serde_json::json!({ "jti": "e1", "htm": "GET", "htu": "https://roll.example/v1/mcp", "iat": now });
        let input = format!("{}.{}", b64(header.to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let signed = format!("{input}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ed.sign(input.as_bytes()).to_bytes()));
        assert!(check(&signed, "GET", "https://roll.example/v1/mcp", None, now).is_ok());
        let none = format!("{}.{}.", b64(br#"{"typ":"dpop+jwt","alg":"none"}"#), b64(claims.to_string().as_bytes()));
        assert!(check(&none, "GET", "https://roll.example/v1/mcp", None, now).is_err(), "never alg none");
        let seen = Seen::default();
        assert!(seen.first("t", &p, now).is_ok());
        assert!(seen.first("t", &p, now).is_err(), "a jti once");
        assert!(seen.first("other", &p, now).is_ok(), "per token");
    }
}
