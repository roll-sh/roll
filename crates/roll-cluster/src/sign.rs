//! Signed internal requests between nodes.
//!
//! A request from one node to another carries:
//!
//! - `x-roll-code-node`: the sender's node id;
//! - `x-roll-code-ts`: the sender's wall clock, in ms since the epoch;
//! - `x-roll-code-sig`: hex HMAC-SHA256, keyed with the cluster secret, over
//!   `roll-code-sig-v1\n{node}\n{ts}\n{METHOD}\n{path_and_query}\n{hop}\n{client}`, where `hop`
//!   and `client` are the values of `x-roll-code-hop` and `x-roll-code-client` (empty when
//!   absent), followed by `\n{decided}` when `x-roll-code-decided` is set, `\nacting\n{grant}`
//!   when `x-roll-code-acting` is, `\nmark\n{mark}` when `x-roll-code-mark` is, `\nmcp\n{via}`
//!   when `x-roll-code-mcp` is and `\npin\n{pin}` when `x-roll-code-pin` is. Signing those means a
//!   forwarded request's hop count, client address, access decision, the grant roll acts for, roll's
//!   own caller's mark, whether it came through roll's MCP server and the gate's pin can't be
//!   altered, added or dropped in transit (and a request without them signs as it always has).
//!
//! - `x-roll-code-for`: whose request it is ([`crate::Whose`]), if the sender says so;
//! - `x-roll-code-sig2`: as `x-roll-code-sig`, but it begins with `roll-code-sig-v2` and ends with `\nfor\n{for}`, also when nothing is
//!   said. A node from before these two headers neither checks them nor takes them off: what it passes on may carry those of the hop
//!   before, which aren't this hop's. So for now a request whose second signature isn't good, but the first is, counts as such a node's
//!   ([`crate::Whose::Before`]). Passed on again, it goes without one.
//!
//! The receiver recomputes the MAC and compares it in constant time, and refuses timestamps
//! more than [`MAX_SKEW`] away from its own clock, so node clocks must agree to within a minute
//! (lease timing never depends on them). The body isn't signed: put the cluster on a private
//! network (or one with TLS between nodes), as `docs/code/cluster.md` says.

use crate::Whose;
use axum::http::{HeaderMap, HeaderValue, Method};
use roll_crypto::hmac::{Hmac, Mac};
use roll_crypto::sha2::Sha256;
use std::time::Duration;

pub const NODE_HEADER: &str = "x-roll-code-node";
pub const TS_HEADER: &str = "x-roll-code-ts";
pub const SIG_HEADER: &str = "x-roll-code-sig";
/// How many nodes have forwarded the request so far (1 after the first forward).
pub const HOP_HEADER: &str = "x-roll-code-hop";
/// The original client's address, as the first node saw it.
pub const CLIENT_HEADER: &str = "x-roll-code-client";
/// The grant whose access decision the first node made for this request (roll-access): the
/// owner doesn't ask a person a second time.
pub const DECIDED_HEADER: &str = "x-roll-code-decided";
/// The grant roll's own work acts for (`roll_auth::ActAs`: an MCP Events webhook delivery reading
/// its feed), which has no token to forward: the owner acts for the same grant.
pub const ACTING_HEADER: &str = "x-roll-code-acting";
/// Which of roll's own in-process callers made the request on the first node (`crate::Mark`:
/// roll's MCP gateway calling roll apps, `apps_control::mcp_env::MARK`): the owner's product
/// decides what it stands for there.
pub const MARK_HEADER: &str = "x-roll-code-mark";
/// The request came through roll's MCP server on the first node (`roll_auth::mcp::hop_mark`:
/// `agent` for a call the gate decided as an agent's, `mcp` for any other): the owner marks it so
/// again (`roll_auth::mcp::from_hop`) before anything decides.
pub const MCP_HEADER: &str = "x-roll-code-mcp";
/// What the first node's gate checked of a service's own deploy (`crate::Pin`,
/// `roll_auth::OWN_DEPLOY_HEADER`): the owner's gate hands it to roll apps as the first one would.
pub const PIN_HEADER: &str = "x-roll-code-pin";
/// Whose request it is ([`crate::Whose`]); only together with [`SIG2_HEADER`].
pub const FOR_HEADER: &str = "x-roll-code-for";
/// The signature over all that [`SIG_HEADER`] covers and [`FOR_HEADER`].
pub const SIG2_HEADER: &str = "x-roll-code-sig2";
/// Set on a 503 that means "this node can't serve that key right now; route again", as opposed
/// to a 503 from the application. Forwarders retry on it.
pub const UNAVAILABLE_HEADER: &str = "x-roll-code-unavailable";
/// Between nodes only: the owner's answer to a forward is marked [`crate::Indexing`].
pub const INDEXING_HEADER: &str = "x-roll-code-indexing";

/// Every header this crate owns. A request carrying any of them must be signed.
pub const HEADERS: [&str; 12] = [NODE_HEADER, TS_HEADER, SIG_HEADER, HOP_HEADER, CLIENT_HEADER, DECIDED_HEADER, ACTING_HEADER, MARK_HEADER, MCP_HEADER, PIN_HEADER, FOR_HEADER, SIG2_HEADER];

/// The largest difference between the sender's and the receiver's clocks that's accepted.
pub const MAX_SKEW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error("missing header {0}")]
    Missing(&'static str),
    #[error("malformed header {0}")]
    Malformed(&'static str),
    #[error("timestamp is {0} ms away from this node's clock")]
    Stale(i64),
    #[error("bad signature")]
    BadSignature,
}

/// What a forward carries past the first node, signed: the client's address, the grant whose
/// access decision was made there, the grant roll acts for, roll's own caller's mark, and whether
/// it came through roll's MCP server.
#[derive(Clone, Debug, Default)]
pub(crate) struct Carried<'a> {
    pub client: Option<&'a str>,
    pub decided: Option<&'a str>,
    pub acting: Option<&'a str>,
    pub mark: Option<&'a str>,
    pub mcp: Option<&'a str>,
    pub pin: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn mac(version: &str, secret: &[u8], node: &str, ts: i64, method: &Method, path_and_query: &str, hop: &str, client: &str, decided: &str, acting: &str, mark: &str, mcp: &str, pin: &str) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC takes keys of any length");
    for (i, part) in [version, node, &ts.to_string(), method.as_str(), path_and_query, hop, client].iter().enumerate() {
        if i > 0 {
            m.update(b"\n");
        }
        m.update(part.as_bytes());
    }
    if !decided.is_empty() {
        m.update(b"\n");
        m.update(decided.as_bytes());
    }
    // Tagged, so a grant acted for never signs like a decision (neither holds a newline).
    if !acting.is_empty() {
        m.update(b"\nacting\n");
        m.update(acting.as_bytes());
    }
    if !mark.is_empty() {
        m.update(b"\nmark\n");
        m.update(mark.as_bytes());
    }
    if !mcp.is_empty() {
        m.update(b"\nmcp\n");
        m.update(mcp.as_bytes());
    }
    if !pin.is_empty() {
        m.update(b"\npin\n");
        m.update(pin.as_bytes());
    }
    m
}

const V1: &str = "roll-code-sig-v1";
const V2: &str = "roll-code-sig-v2";

fn with_whose(mut m: Hmac<Sha256>, said: &str) -> Hmac<Sha256> {
    m.update(b"\nfor\n");
    m.update(said.as_bytes());
    m
}

/// The signing headers for a request (plus the hop and client headers, when given, which the
/// signature covers).
pub(crate) fn sign(secret: &[u8], node: &str, method: &Method, path_and_query: &str, hop: Option<u8>, whose: &Whose, carried: Carried<'_>) -> HeaderMap {
    let ts = code_sql::now_ms();
    let hop_s = hop.map(|h| h.to_string()).unwrap_or_default();
    // A value that isn't a valid header value is dropped rather than sent mangled.
    let valid = |v: Option<&'_ str>| v.filter(|c| !c.contains('\n') && HeaderValue::from_str(c).is_ok()).unwrap_or("").to_string();
    let (client, decided, acting, mark, mcp, pin) = (valid(carried.client), valid(carried.decided), valid(carried.acting), valid(carried.mark), valid(carried.mcp), valid(carried.pin));
    let (client, decided, acting, mark, mcp, pin) = (client.as_str(), decided.as_str(), acting.as_str(), mark.as_str(), mcp.as_str(), pin.as_str());
    let said = whose.said();
    let of = |version| mac(version, secret, node, ts, method, path_and_query, &hop_s, client, decided, acting, mark, mcp, pin);
    let (sig, sig2) = (of(V1).finalize().into_bytes(), with_whose(of(V2), &said).finalize().into_bytes());
    let mut h = HeaderMap::new();
    h.insert(NODE_HEADER, HeaderValue::from_str(node).expect("node ids are validated header values"));
    h.insert(TS_HEADER, HeaderValue::from(ts));
    h.insert(SIG_HEADER, HeaderValue::from_str(&hex::encode(sig)).expect("hex"));
    if *whose != Whose::Before {
        h.insert(SIG2_HEADER, HeaderValue::from_str(&hex::encode(sig2)).expect("hex"));
    }
    if !said.is_empty() {
        h.insert(FOR_HEADER, HeaderValue::from_str(&said).expect("an address of ours"));
    }
    if hop.is_some() {
        h.insert(HOP_HEADER, HeaderValue::from_str(&hop_s).expect("digits"));
    }
    if !client.is_empty() {
        h.insert(CLIENT_HEADER, HeaderValue::from_str(client).expect("checked above"));
    }
    if !decided.is_empty() {
        h.insert(DECIDED_HEADER, HeaderValue::from_str(decided).expect("checked above"));
    }
    if !acting.is_empty() {
        h.insert(ACTING_HEADER, HeaderValue::from_str(acting).expect("checked above"));
    }
    if !mark.is_empty() {
        h.insert(MARK_HEADER, HeaderValue::from_str(mark).expect("checked above"));
    }
    if !mcp.is_empty() {
        h.insert(MCP_HEADER, HeaderValue::from_str(mcp).expect("checked above"));
    }
    if !pin.is_empty() {
        h.insert(PIN_HEADER, HeaderValue::from_str(pin).expect("checked above"));
    }
    h
}

fn one<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, VerifyError> {
    let mut all = headers.get_all(name).iter();
    let Some(v) = all.next() else { return Ok(None) };
    if all.next().is_some() {
        return Err(VerifyError::Malformed(name));
    }
    v.to_str().map(Some).map_err(|_| VerifyError::Malformed(name))
}

/// Check a request's signature; the sending node's id if it's good, and whose request it says it is.
pub(crate) fn verify(secret: &[u8], headers: &HeaderMap, method: &Method, path_and_query: &str) -> Result<(String, Whose), VerifyError> {
    let node = one(headers, NODE_HEADER)?.ok_or(VerifyError::Missing(NODE_HEADER))?;
    let ts = one(headers, TS_HEADER)?.ok_or(VerifyError::Missing(TS_HEADER))?;
    let sig = one(headers, SIG_HEADER)?.ok_or(VerifyError::Missing(SIG_HEADER))?;
    let hop = one(headers, HOP_HEADER)?.unwrap_or("");
    let client = one(headers, CLIENT_HEADER)?.unwrap_or("");
    let decided = one(headers, DECIDED_HEADER)?.unwrap_or("");
    let acting = one(headers, ACTING_HEADER)?.unwrap_or("");
    let mark = one(headers, MARK_HEADER)?.unwrap_or("");
    let mcp = one(headers, MCP_HEADER)?.unwrap_or("");
    let pin = one(headers, PIN_HEADER)?.unwrap_or("");
    let ts: i64 = ts.parse().map_err(|_| VerifyError::Malformed(TS_HEADER))?;
    if !hop.is_empty() && hop.parse::<u8>().is_err() {
        return Err(VerifyError::Malformed(HOP_HEADER));
    }
    let sig = hex::decode(sig).map_err(|_| VerifyError::Malformed(SIG_HEADER))?;
    // Check the MAC before the clock, so a forged request learns nothing about our clock.
    let of = |version| mac(version, secret, node, ts, method, path_and_query, hop, client, decided, acting, mark, mcp, pin);
    of(V1).verify_slice(&sig).map_err(|_| VerifyError::BadSignature)?;
    let off = code_sql::now_ms().saturating_sub(ts);
    if off.unsigned_abs() > MAX_SKEW.as_millis() as u64 {
        return Err(VerifyError::Stale(off));
    }
    let said = one(headers, FOR_HEADER).ok().map(Option::unwrap_or_default);
    let sig2 = one(headers, SIG2_HEADER).ok().flatten().and_then(|s| hex::decode(s).ok());
    let whose = match (said, sig2) {
        (Some(said), Some(sig2)) if with_whose(of(V2), said).verify_slice(&sig2).is_ok() => Whose::read(said).ok_or(VerifyError::Malformed(FOR_HEADER))?,
        _ => Whose::Before,
    };
    Ok((node.to_string(), whose))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tampering() {
        let s = b"0123456789abcdef0123456789abcdef";
        let h = sign(s, "n1", &Method::POST, "/a?b=c", Some(1), &Whose::Passed, Carried { client: Some("10.0.0.1"), decided: Some("grt_a"), acting: Some("grt_a"), mark: Some("m"), mcp: Some("agent"), pin: Some("abc dep_1") });
        assert_eq!(verify(s, &h, &Method::POST, "/a?b=c").unwrap(), ("n1".to_string(), Whose::Passed));
        assert_eq!(verify(s, &h, &Method::GET, "/a?b=c"), Err(VerifyError::BadSignature));
        assert_eq!(verify(s, &h, &Method::POST, "/a?b=d"), Err(VerifyError::BadSignature));
        assert_eq!(verify(b"another secret, same length.....", &h, &Method::POST, "/a?b=c"), Err(VerifyError::BadSignature));
        for (name, value) in [(HOP_HEADER, "2"), (CLIENT_HEADER, "10.0.0.2"), (DECIDED_HEADER, "grt_b"), (ACTING_HEADER, "grt_b"), (MARK_HEADER, "n"), (MCP_HEADER, "mcp"), (PIN_HEADER, "def dep_2"), (NODE_HEADER, "n2"), (TS_HEADER, "1")] {
            let mut t = h.clone();
            t.insert(name, HeaderValue::from_static(value));
            assert!(verify(s, &t, &Method::POST, "/a?b=c").is_err(), "{name}");
        }
        let mut t = h.clone();
        t.append(SIG_HEADER, HeaderValue::from_static("00"));
        assert_eq!(verify(s, &t, &Method::POST, "/a?b=c"), Err(VerifyError::Malformed(SIG_HEADER)));
        let mut t = h.clone();
        t.remove(SIG_HEADER);
        assert_eq!(verify(s, &t, &Method::POST, "/a?b=c"), Err(VerifyError::Missing(SIG_HEADER)));
        // Whose it is can't be altered, added or dropped and still be believed: then it's as from a node that can't say it.
        assert!(!sign(s, "n1", &Method::GET, "/p", Some(1), &Whose::Before, Carried::default()).contains_key(SIG2_HEADER));
        for whose in [Whose::Own, Whose::Unsaid, Whose::Door("/internal/a".into())] {
            let said = sign(s, "n1", &Method::GET, "/p", Some(1), &whose, Carried::default());
            let is = |h: &HeaderMap| verify(s, h, &Method::GET, "/p").unwrap().1;
            assert_eq!(is(&said), whose);
            let (mut other, mut none, mut old) = (said.clone(), said.clone(), said.clone());
            other.insert(FOR_HEADER, HeaderValue::from_static("passed"));
            none.remove(FOR_HEADER);
            old.remove(SIG2_HEADER);
            assert_eq!((is(&other), is(&old)), (Whose::Before, Whose::Before));
            assert_eq!(is(&none), if whose == Whose::Unsaid { Whose::Unsaid } else { Whose::Before });
            // The first signature doesn't pass for the second.
            old.insert(SIG2_HEADER, said[SIG_HEADER].clone());
            assert_eq!(is(&old), Whose::Before);
        }
        // Plain signing covers the absence of hop and client: adding them later breaks it.
        let plain = sign(s, "n1", &Method::GET, "/p", None, &Whose::Passed, Carried::default());
        assert!(verify(s, &plain, &Method::GET, "/p").is_ok());
        let mut t = plain.clone();
        t.insert(HOP_HEADER, HeaderValue::from_static("1"));
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        // A grant acted for can't be added to a decision, nor a decision passed off as one.
        let decided = sign(s, "n1", &Method::GET, "/p", Some(1), &Whose::Passed, Carried { decided: Some("grt_a"), ..Carried::default() });
        let mut t = decided.clone();
        t.insert(ACTING_HEADER, HeaderValue::from_static("grt_a"));
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        let mut t = decided.clone();
        let v = t.remove(DECIDED_HEADER).unwrap();
        t.insert(ACTING_HEADER, v);
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        // A mark can't be added to a signed hop, nor a grant acted for passed off as one.
        let mut t = decided.clone();
        t.insert(MARK_HEADER, HeaderValue::from_static("mcp-gateway"));
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        let acting = sign(s, "n1", &Method::GET, "/p", Some(1), &Whose::Passed, Carried { acting: Some("m"), ..Carried::default() });
        let mut t = acting.clone();
        let v = t.remove(ACTING_HEADER).unwrap();
        t.insert(MARK_HEADER, v);
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        // Through roll's MCP server: the mark can't be added to a hop, dropped from one, or passed
        // off as roll's own caller's mark.
        let mut t = decided.clone();
        t.insert(MCP_HEADER, HeaderValue::from_static("mcp"));
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        let via = sign(s, "n1", &Method::GET, "/p", Some(1), &Whose::Passed, Carried { mcp: Some("mcp"), ..Carried::default() });
        assert!(verify(s, &via, &Method::GET, "/p").is_ok());
        let mut t = via.clone();
        t.remove(MCP_HEADER);
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        let mut t = via.clone();
        let v = t.remove(MCP_HEADER).unwrap();
        t.insert(MARK_HEADER, v);
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
        // A pin can't be added to a signed hop.
        let mut t = decided.clone();
        t.insert(PIN_HEADER, HeaderValue::from_static("abc dep_1"));
        assert_eq!(verify(s, &t, &Method::GET, "/p"), Err(VerifyError::BadSignature));
    }

    #[test]
    fn stale_timestamps_are_refused() {
        let s = b"0123456789abcdef0123456789abcdef";
        for off in [-61_000i64, 61_000] {
            let ts = code_sql::now_ms() + off;
            let sig = mac(V1, s, "n1", ts, &Method::GET, "/p", "", "", "", "", "", "", "").finalize().into_bytes();
            let mut h = HeaderMap::new();
            h.insert(NODE_HEADER, HeaderValue::from_static("n1"));
            h.insert(TS_HEADER, HeaderValue::from(ts));
            h.insert(SIG_HEADER, HeaderValue::from_str(&hex::encode(sig)).unwrap());
            assert!(matches!(verify(s, &h, &Method::GET, "/p"), Err(VerifyError::Stale(_))), "{off}");
        }
    }
}
