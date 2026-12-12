//! What every sign-in shares: the fixed hosts (and the tests' one mock in their place), PKCE, a
//! bounded JSON call to a provider's auth endpoint, an OAuth error read from its answer, a pasted
//! browser address taken apart, and a JWT's claims read (never trusted for anything but labels
//! and the account id the provider put there).

use crate::net::Net;
use base64::Engine;
use rand::RngCore;
use serde_json::Value;
use roll_crypto::sha2::{Digest, Sha256};
use std::time::Duration;
use zeroize::Zeroizing;

/// An auth endpoint's answer is read up to this.
const MAX_AUTH_BODY: usize = 256 << 10;
/// One call to an auth endpoint.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the providers are. Every URL the sign-ins and requests use is a constant on a
/// provider's own host; tests point all of them at one mock instead (`base`), and only then is a
/// private address allowed.
#[derive(Clone, Debug, Default)]
pub struct Hosts {
    base: Option<url::Url>,
}

impl Hosts {
    pub fn testing(base: Option<String>) -> Hosts {
        Hosts { base: base.and_then(|b| url::Url::parse(&b).ok()) }
    }

    /// Whether requests may go to a private address (only to the tests' mock).
    pub fn allow_private(&self) -> bool {
        self.base.is_some()
    }

    /// `fixed` (a constant), or the same path on the tests' mock.
    pub fn url(&self, fixed: &str) -> Result<url::Url, String> {
        let mut u = url::Url::parse(fixed).map_err(|e| format!("{fixed}: {e}"))?;
        if let Some(b) = &self.base {
            u.set_scheme(b.scheme()).ok();
            u.set_host(b.host_str()).map_err(|e| e.to_string())?;
            u.set_port(b.port()).ok();
        }
        Ok(u)
    }

    /// A URL a provider answered with (a discovery document's endpoint, Copilot's API, Meta's
    /// base URL): kept only when it's `https` on one of `hosts` (`.meta.ai` matches any name under
    /// it), or the tests' mock. Anything else is refused: a provider's answer never sends a
    /// token to a host it chose.
    pub fn trusted(&self, given: &str, hosts: &[&str]) -> Result<url::Url, String> {
        let u = url::Url::parse(given.trim()).map_err(|_| "the provider answered an address that isn't one".to_string())?;
        if let Some(b) = &self.base
            && u.scheme() == b.scheme()
            && u.host_str() == b.host_str()
            && u.port() == b.port()
        {
            return Ok(u);
        }
        let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
        let ok = u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.port().is_none()
            && hosts.iter().any(|h| match h.strip_prefix('.') {
                Some(suffix) => host.ends_with(&format!(".{suffix}")),
                None => host == *h,
            });
        if !ok {
            return Err(format!("the provider answered an address on {host}, which isn't one of its own hosts"));
        }
        Ok(u)
    }
}

/// 32 random bytes, base64url.
pub fn random_token() -> String {
    let mut b = Zeroizing::new([0u8; 32]);
    rand::rngs::OsRng.fill_bytes(b.as_mut());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(*b)
}

/// `<prefix>` + 8 random bytes, hex.
pub fn random_id(prefix: &str) -> String {
    let mut b = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut b);
    format!("{prefix}{}", hex::encode(b))
}

/// A random UUID (v4), for a provider that wants a device id: one per account, roll's own.
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut b);
    uuid_of(b)
}

/// 16 bytes as a UUID (v4's layout).
pub fn uuid_of(mut b: [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A PKCE pair: (verifier, S256 challenge).
pub fn pkce() -> (Zeroizing<String>, String) {
    let verifier = Zeroizing::new(random_token());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// What a person pasted after a browser sign-in: the address their browser was sent to
/// (`http://localhost:…/callback?code=…&state=…`), its query alone, or the code a provider's
/// page showed (`code#state`, as Claude's does). (code, state if it carried one.)
pub fn parse_pasted(pasted: &str) -> Result<(Zeroizing<String>, Option<String>), String> {
    let p = pasted.trim();
    if p.is_empty() || p.len() > 8192 {
        return Err("paste the address your browser was sent to, or the code the page showed".into());
    }
    let query = if p.contains("://") {
        url::Url::parse(p).map_err(|_| "that isn't the address the provider sent your browser to".to_string())?.query().map(str::to_string)
    } else if p.contains("code=") {
        Some(p.trim_start_matches('?').to_string())
    } else {
        None
    };
    if let Some(q) = query {
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            match k.as_ref() {
                "code" => code = Some(Zeroizing::new(v.into_owned())),
                "state" => state = Some(v.into_owned()),
                "error" => error = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(e) = error {
            return Err(format!("the provider said {}", clip(&e, 120)));
        }
        let code = code.filter(|c| !c.is_empty()).ok_or_else(|| "that address carries no code".to_string())?;
        return Ok((code, state));
    }
    let (code, state) = match p.split_once('#') {
        Some((c, s)) => (c, Some(s.to_string())),
        None => (p, None),
    };
    if code.is_empty() || code.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("that isn't a code".into());
    }
    Ok((Zeroizing::new(code.to_string()), state))
}

/// `s` cut to `max` characters, one line.
pub fn clip(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// A JWT's claims (its middle part), unverified: only for an account's labels and the ids the
/// provider put there for itself.
pub fn jwt_claims(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    if part.len() > 64 << 10 {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A body to send.
pub enum Body<'a> {
    None,
    Form(&'a [(&'a str, &'a str)]),
    Json(Value),
}

/// One call to a provider's auth endpoint: (status, the answer as JSON, or `Null` when it isn't).
/// The answer is read up to [`MAX_AUTH_BODY`]; the call takes at most [`AUTH_TIMEOUT`]; nothing
/// follows a redirect.
pub async fn call(net: &Net, hosts: &Hosts, method: reqwest::Method, url: &url::Url, headers: &[(&str, String)], body: Body<'_>) -> Result<(u16, Value), String> {
    let client = net.client(url, hosts.allow_private())?;
    let mut req = client.request(method, url.clone()).timeout(AUTH_TIMEOUT).header("accept", "application/json");
    // roll's own, unless the call names one (only `disguise`'s providers do).
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        req = req.header("user-agent", crate::server::user_agent(None));
    }
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    req = match body {
        Body::None => req,
        Body::Form(f) => req.header("content-type", "application/x-www-form-urlencoded").body(url::form_urlencoded::Serializer::new(String::new()).extend_pairs(f.iter()).finish()),
        Body::Json(v) => req.header("content-type", "application/json").body(serde_json::to_vec(&v).map_err(|e| e.to_string())?),
    };
    let resp = req.send().await.map_err(|e| format!("{}: {}", url.host_str().unwrap_or_default(), crate::server::error_chain(&e)))?;
    let status = resp.status().as_u16();
    let bytes = crate::server::read_capped_idle(resp, MAX_AUTH_BODY, AUTH_TIMEOUT).await?;
    Ok((status, serde_json::from_slice(&bytes).unwrap_or(Value::Null)))
}

/// The OAuth error in an answer (`error`, else `error.code`/`error.message`), if there is one.
pub fn oauth_error(v: &Value) -> Option<String> {
    match v.get("error") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(o)) => o.get("code").or_else(|| o.get("type")).or_else(|| o.get("message")).and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

/// Why an answer that isn't a success failed, for the person: its OAuth error and description,
/// never anything else of the body (it could echo a code).
pub fn why(status: u16, v: &Value) -> String {
    let error = oauth_error(v).map(|e| clip(&e, 80));
    let desc = v.get("error_description").and_then(Value::as_str).map(|d| clip(d, 200));
    match (error, desc) {
        (Some(e), Some(d)) => format!("{status}: {e}: {d}"),
        (Some(e), None) => format!("{status}: {e}"),
        _ => format!("the provider answered {status}"),
    }
}

/// A string field, trimmed, if it's there and not empty.
pub fn text(v: &Value, pointer: &str) -> Option<String> {
    v.pointer(pointer).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// A number of seconds (a JSON number or a numeric string).
pub fn seconds(v: &Value, pointer: &str) -> Option<u64> {
    match v.pointer(pointer)? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_addresses_and_codes_are_taken_apart() {
        let (c, s) = parse_pasted("http://localhost:54545/callback?code=abc&state=xyz").unwrap();
        assert_eq!((c.as_str(), s.as_deref()), ("abc", Some("xyz")));
        let (c, s) = parse_pasted(" abc#xyz ").unwrap();
        assert_eq!((c.as_str(), s.as_deref()), ("abc", Some("xyz")));
        let (c, s) = parse_pasted("code=abc").unwrap();
        assert_eq!((c.as_str(), s), ("abc", None));
        assert!(parse_pasted("http://localhost/callback?error=access_denied").unwrap_err().contains("access_denied"));
        assert!(parse_pasted("http://localhost/callback?state=x").is_err());
        assert!(parse_pasted("").is_err());
    }

    #[test]
    fn only_a_providers_own_hosts_are_trusted() {
        let h = Hosts::default();
        assert!(h.trusted("https://api.individual.githubcopilot.com", &["api.individual.githubcopilot.com"]).is_ok());
        assert!(h.trusted("https://evil.example", &["api.githubcopilot.com"]).is_err());
        assert!(h.trusted("http://api.githubcopilot.com", &["api.githubcopilot.com"]).is_err());
        assert!(h.trusted("https://x.meta.ai/v1", &[".meta.ai"]).is_ok());
        assert!(h.trusted("https://meta.ai.evil.example/v1", &[".meta.ai"]).is_err());
        let t = Hosts::testing(Some("http://127.0.0.1:9".into()));
        assert_eq!(t.url("https://claude.ai/oauth/authorize?x=1").unwrap().as_str(), "http://127.0.0.1:9/oauth/authorize?x=1");
        assert!(t.trusted("http://127.0.0.1:9/v1", &[]).is_ok());
    }

    #[test]
    fn pkce_challenges_are_the_verifiers_hash() {
        let (v, c) = pkce();
        assert_eq!(v.len(), 43);
        assert_eq!(c, base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())));
        assert_eq!(random_uuid().len(), 36);
    }
}
