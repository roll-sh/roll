//! Signed hops between regions: a read region's forward to the home, and its ask of the home's
//! beacon.
//!
//! A hop carries:
//! - `x-roll-region-from`: the sending region's name;
//! - `x-roll-region-ts`: the sender's wall clock, in ms since the epoch;
//! - `x-roll-region-client`: the client's address as the sender saw it (may be absent);
//! - `x-roll-region-body`: the hex SHA-256 of the body;
//! - `x-roll-region-sig`: hex HMAC-SHA256 over
//!   `roll-region-v1\n{from}\n{ts}\n{METHOD}\n{path_and_query}\n{client}\n{hex SHA-256 of the body}`.
//!
//! The body is signed, unlike roll-cluster's hops within a region: a link between regions isn't a
//! private network. The receiver refuses a timestamp more than [`MAX_SKEW`] from its own clock.
//! Because the body's digest is a header the MAC covers, a receiver checks the signature before it
//! reads a byte of the body ([`Keys::verify_head`]), then the body against the digest as it reads
//! it ([`SignedBody::body_matches`]): a forged hop never reaches what holds bodies.
//!
//! **The key** is derived from the deployment key (HKDF-SHA256, info `roll-region-forward-v1`),
//! which every node of every region already holds (4.9), rather than from the cluster secret:
//! each region is a cluster of its own, with a secret it needn't share. It rotates with the
//! deployment key, in the same two steps across every region: a node signs with the current key
//! and accepts the current, previous and next ones ([`roll_keyring::Ring`]).
//!
//! A signature says only that the hop came from a node holding the deployment key. It never says
//! who the caller is: the home authenticates the caller's own credential again.

use axum::http::{HeaderMap, HeaderValue, Method};
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::{Digest, Sha256};
use roll_keyring::{DeploymentKeys, Ring};
use std::time::Duration;

pub const FROM_HEADER: &str = "x-roll-region-from";
pub const TS_HEADER: &str = "x-roll-region-ts";
pub const CLIENT_HEADER: &str = "x-roll-region-client";
pub const SIG_HEADER: &str = "x-roll-region-sig";
pub const BODY_HEADER: &str = "x-roll-region-body";
/// Every header a hop carries starts so: a client's own are dropped before a forward.
pub const PREFIX: &str = "x-roll-region-";

/// The largest difference between the sender's clock and the receiver's that's accepted.
pub const MAX_SKEW: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    Missing(&'static str),
    Malformed(&'static str),
    Stale(i64),
    /// From a region the receiver's settings don't list.
    UnknownRegion,
    BadSignature,
    /// The body read isn't the one whose digest was signed.
    BodyMismatch,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VerifyError::Missing(h) => write!(f, "missing header {h}"),
            VerifyError::Malformed(h) => write!(f, "malformed header {h}"),
            VerifyError::Stale(ms) => write!(f, "timestamp is {ms} ms away from this node's clock"),
            VerifyError::UnknownRegion => f.write_str("from a region this deployment doesn't list"),
            VerifyError::BadSignature => f.write_str("bad signature"),
            VerifyError::BodyMismatch => f.write_str("the body isn't the one signed"),
        }
    }
}

impl std::error::Error for VerifyError {}

/// A hop that checked out: where it came from, and the client it carried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub from: String,
    pub client: Option<String>,
}

/// The keys hops are signed with. `Debug` names none.
#[derive(Clone, Debug)]
pub struct Keys(Ring<[u8; 32]>);

const INFO: &[u8] = b"roll-region-forward-v1";

fn derive(key: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    roll_crypto::kdf::hkdf_sha256(None, key.trim().as_bytes(), INFO, &mut out);
    out
}

impl Keys {
    /// The region keys of the deployment key: the current one signs, every one checks.
    pub fn derive(keys: &DeploymentKeys) -> Keys {
        Keys(keys.ring(|k| Ok::<_, std::convert::Infallible>(derive(k))).unwrap_or_else(|e| match e {}))
    }

    /// Sign a hop: the headers to add to it.
    pub fn sign(&self, from: &str, method: &Method, path_and_query: &str, client: Option<&str>, body: &[u8]) -> HeaderMap {
        let ts = now_ms();
        // A value that isn't a valid header value is dropped rather than sent mangled.
        let client = client.filter(|c| !c.contains('\n') && HeaderValue::from_str(c).is_ok()).unwrap_or("");
        let digest = hex::encode(Sha256::digest(body));
        let sig = mac(self.0.sealing(), from, ts, method, path_and_query, client, &digest).finalize().into_bytes();
        let mut h = HeaderMap::new();
        if let Ok(v) = HeaderValue::from_str(from) {
            h.insert(FROM_HEADER, v);
        }
        h.insert(TS_HEADER, HeaderValue::from(ts));
        h.insert(SIG_HEADER, HeaderValue::from_str(&hex::encode(sig)).expect("hex"));
        h.insert(BODY_HEADER, HeaderValue::from_str(&digest).expect("hex"));
        if !client.is_empty() {
            h.insert(CLIENT_HEADER, HeaderValue::from_str(client).expect("checked above"));
        }
        h
    }

    /// Check a hop's signature over its method, path, query and body.
    pub fn verify(&self, headers: &HeaderMap, method: &Method, path_and_query: &str, body: &[u8], known: impl Fn(&str) -> bool) -> Result<Verified, VerifyError> {
        let (verified, digest) = self.verify_head(headers, method, path_and_query, known)?;
        if !digest.body_matches(&Sha256::digest(body).into()) {
            return Err(VerifyError::BodyMismatch);
        }
        Ok(verified)
    }

    /// Check everything of a hop but its body, before a byte of the body is read: every header
    /// there and well formed, its region one `known` names, the signature under the current,
    /// previous or next key (over the body's digest as its header says), and its timestamp within
    /// [`MAX_SKEW`]. The body must then hash to the [`SignedBody`] returned.
    pub fn verify_head(&self, headers: &HeaderMap, method: &Method, path_and_query: &str, known: impl Fn(&str) -> bool) -> Result<(Verified, SignedBody), VerifyError> {
        let h = Head::of(headers)?;
        let sig = hex32(h.sig).ok_or(VerifyError::Malformed(SIG_HEADER))?;
        let body = hex32(h.body).ok_or(VerifyError::Malformed(BODY_HEADER))?;
        if !known(h.from) {
            return Err(VerifyError::UnknownRegion);
        }
        // The MAC before the clock, so a forged hop learns nothing about this node's clock.
        let digest = hex::encode(body);
        let good = self.0.any(|k| mac(k, h.from, h.ts, method, path_and_query, h.client, &digest).verify_slice(&sig).is_ok());
        if !good {
            return Err(VerifyError::BadSignature);
        }
        h.in_time()?;
        Ok((Verified { from: h.from.to_string(), client: (!h.client.is_empty()).then(|| h.client.to_string()) }, SignedBody(body)))
    }
}

/// The body's SHA-256 a hop's signature covers: what its body must hash to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignedBody([u8; 32]);

impl SignedBody {
    /// Whether a body that hashed to `sha256` is the one signed (in constant time).
    pub fn body_matches(&self, sha256: &[u8; 32]) -> bool {
        self.0.iter().zip(sha256).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(s, &mut out).ok()?;
    Some(out)
}

/// A hop's headers.
struct Head<'a> {
    from: &'a str,
    ts: i64,
    sig: &'a str,
    body: &'a str,
    client: &'a str,
}

impl<'a> Head<'a> {
    fn of(headers: &'a HeaderMap) -> Result<Head<'a>, VerifyError> {
        let from = one(headers, FROM_HEADER)?.ok_or(VerifyError::Missing(FROM_HEADER))?;
        let ts = one(headers, TS_HEADER)?.ok_or(VerifyError::Missing(TS_HEADER))?;
        let sig = one(headers, SIG_HEADER)?.ok_or(VerifyError::Missing(SIG_HEADER))?;
        let body = one(headers, BODY_HEADER)?.ok_or(VerifyError::Missing(BODY_HEADER))?;
        let client = one(headers, CLIENT_HEADER)?.unwrap_or("");
        let ts: i64 = ts.parse().map_err(|_| VerifyError::Malformed(TS_HEADER))?;
        Ok(Head { from, ts, sig, body, client })
    }

    fn in_time(&self) -> Result<(), VerifyError> {
        let off = now_ms().saturating_sub(self.ts);
        if off.unsigned_abs() > MAX_SKEW.as_millis() as u64 {
            return Err(VerifyError::Stale(off));
        }
        Ok(())
    }
}

/// Whether a request carries any hop header (signed or forged).
pub fn carries(headers: &HeaderMap) -> bool {
    headers.keys().any(|k| k.as_str().starts_with(PREFIX))
}

fn one<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, VerifyError> {
    let mut all = headers.get_all(name).iter();
    let Some(v) = all.next() else { return Ok(None) };
    if all.next().is_some() {
        return Err(VerifyError::Malformed(name));
    }
    v.to_str().map(Some).map_err(|_| VerifyError::Malformed(name))
}

/// `digest`: the hex SHA-256 of the body.
fn mac(key: &[u8; 32], from: &str, ts: i64, method: &Method, path_and_query: &str, client: &str, digest: &str) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes keys of any length");
    for (i, part) in ["roll-region-v1", from, &ts.to_string(), method.as_str(), path_and_query, client, digest].iter().enumerate() {
        if i > 0 {
            m.update(b"\n");
        }
        m.update(part.as_bytes());
    }
    m
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(current: &str, previous: Option<&str>) -> Keys {
        Keys::derive(&DeploymentKeys::new(current.to_string().into(), previous.map(|p| p.to_string().into()), None).unwrap())
    }

    #[test]
    fn a_hop_signs_its_body_and_checks_under_a_rotation() {
        let (old, new) = ("o".repeat(32), "n".repeat(32));
        let k = keys(&old, None);
        let any = |_: &str| true;
        let h = k.sign("us-west-2", &Method::POST, "/v1/secrets/x?y=1", Some("198.51.100.7"), b"{}");
        assert_eq!(k.verify(&h, &Method::POST, "/v1/secrets/x?y=1", b"{}", any).unwrap(), Verified { from: "us-west-2".into(), client: Some("198.51.100.7".into()) });
        for (m, pq) in [(Method::PUT, "/v1/secrets/x?y=1"), (Method::POST, "/v1/secrets/x?y=2")] {
            assert_eq!(k.verify(&h, &m, pq, b"{}", any), Err(VerifyError::BadSignature));
        }
        assert_eq!(k.verify(&h, &Method::POST, "/v1/secrets/x?y=1", b"{ }", any), Err(VerifyError::BodyMismatch));
        for (name, value) in [(FROM_HEADER, "eu-west-1"), (CLIENT_HEADER, "203.0.113.9"), (TS_HEADER, "1")] {
            let mut t = h.clone();
            t.insert(name, HeaderValue::from_static(value));
            assert!(k.verify(&t, &Method::POST, "/v1/secrets/x?y=1", b"{}", any).is_err(), "{name}");
        }
        // A node already on the new key (the old one previous) checks the old key's hops; a key
        // that's neither doesn't.
        assert!(keys(&new, Some(&old)).verify(&h, &Method::POST, "/v1/secrets/x?y=1", b"{}", any).is_ok());
        assert_eq!(keys(&new, None).verify(&h, &Method::POST, "/v1/secrets/x?y=1", b"{}", any), Err(VerifyError::BadSignature));
        assert!(carries(&h) && !carries(&HeaderMap::new()));
        // Before the body: the headers, the region, the signature over the body's digest, the clock.
        let (_, body) = k.verify_head(&h, &Method::POST, "/v1/secrets/x?y=1", |r| r == "us-west-2").unwrap();
        assert!(body.body_matches(&Sha256::digest(b"{}").into()) && !body.body_matches(&Sha256::digest(b"{ }").into()));
        assert_eq!(k.verify_head(&h, &Method::POST, "/v1/secrets/x?y=1", |r| r == "eu-west-1").map(|_| ()), Err(VerifyError::UnknownRegion));
        // Another body's digest in the header: the signature no longer checks out, unread.
        let mut swapped = h.clone();
        swapped.insert(BODY_HEADER, HeaderValue::from_str(&hex::encode(Sha256::digest(b"{ }"))).unwrap());
        assert_eq!(k.verify_head(&swapped, &Method::POST, "/v1/secrets/x?y=1", any).map(|_| ()), Err(VerifyError::BadSignature));
        // A hop signed long ago is stale; one whose timestamp was changed fails its signature
        // first, so a forger learns nothing of the clock.
        let then = now_ms() - 2 * MAX_SKEW.as_millis() as i64;
        let mut late = k.sign("us-west-2", &Method::GET, "/", None, b"");
        let sig = mac(k.0.sealing(), "us-west-2", then, &Method::GET, "/", "", &hex::encode(Sha256::digest(b""))).finalize().into_bytes();
        late.insert(TS_HEADER, HeaderValue::from(then));
        let mut forged = late.clone();
        late.insert(SIG_HEADER, HeaderValue::from_str(&hex::encode(sig)).unwrap());
        assert!(matches!(k.verify_head(&late, &Method::GET, "/", any), Err(VerifyError::Stale(_))));
        assert_eq!(k.verify_head(&forged, &Method::GET, "/", any).map(|_| ()), Err(VerifyError::BadSignature));
        forged.insert(SIG_HEADER, HeaderValue::from_static("zz"));
        assert_eq!(k.verify_head(&forged, &Method::GET, "/", any).map(|_| ()), Err(VerifyError::Malformed(SIG_HEADER)));
        for (name, missing) in [(SIG_HEADER, VerifyError::Missing(SIG_HEADER)), (BODY_HEADER, VerifyError::Missing(BODY_HEADER))] {
            let mut bare = h.clone();
            bare.remove(name);
            assert_eq!(k.verify_head(&bare, &Method::POST, "/v1/secrets/x?y=1", any).map(|_| ()), Err(missing));
        }
        assert_eq!(format!("{k:?}"), "Keys(Ring(..))", "Debug names no key");
    }
}
