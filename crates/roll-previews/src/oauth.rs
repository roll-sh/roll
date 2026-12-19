//! Sign in with Google (any OAuth 2 / OIDC provider) in a preview (docs/previews.md, "OAuth
//! callbacks"). A provider allows a fixed list of redirect URIs, and a preview's host changes with
//! every change, so each project gets one stable callback on roll's preview domain
//! (`<scheme>://oauth--<project>.<domain>/_roll/oauth/callback`), registered once with the
//! provider. A trusted preview's services get it as `ROLL_OAUTH_REDIRECT_URI`. When one of them
//! redirects the browser to an authorize URL naming that callback, roll's proxy swaps the URL's
//! `state` for its own signed wrapper (the preview, its project and service, the app's `state`,
//! where the app takes the callback, an expiry). The callback host checks it and sends the
//! browser to the preview's own host with the provider's answer and the app's `state` back.
//!
//! The callback's host label holds `--`: [`crate::label_part`] never makes one, so no preview's
//! host (nor roll code's `chg-…`) can ever be it. Its project part is roll's id, never a name a
//! tenant picks.

use crate::store::Store;
use base64::Engine as _;
use roll_crypto::hmac::Mac;

/// Where the provider sends the browser back, on the project's callback host.
pub const CALLBACK_PATH: &str = "/_roll/oauth/callback";
/// The start of every project's callback host label.
pub const LABEL_PREFIX: &str = "oauth--";
/// Where the app takes the provider's answer when the project names nothing else
/// (`oauth_callback_path`): Auth.js's (NextAuth's) Google callback.
pub const DEFAULT_APP_PATH: &str = "/api/auth/callback/google";
/// How long a sign-in may take between the app's redirect and the provider's answer.
pub const STATE_TTL_MS: i64 = 10 * 60 * 1000;
/// roll's wrapped `state` starts with this (its version).
const STATE_PREFIX: &str = "roll1.";
/// The longest `state` the callback reads (an app's own can be a JWE of a few hundred bytes).
const STATE_MAX: usize = 8 * 1024;

/// The project's callback host label (under roll's preview domain).
pub fn label(project: &str) -> String {
    format!("{LABEL_PREFIX}{}", crate::label_part(project, 63 - LABEL_PREFIX.len()))
}

/// The project's stable redirect URI, given a host label's URL (`Config::url`).
pub fn redirect_uri(url: impl Fn(&str) -> String, project: &str) -> String {
    format!("{}{CALLBACK_PATH}", url(&label(project)))
}

/// An app's callback path as a project may set it: a path on the preview's own host, nothing else.
pub fn check_app_path(p: &str) -> Result<(), String> {
    let ok = p.starts_with('/')
        && !p.starts_with("//")
        && p.len() <= 200
        && !p.split('/').any(|s| s == "." || s == "..")
        && p.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'?' | b'#' | b'\\' | b'%'));
    if ok { Ok(()) } else { Err(format!("oauth_callback_path: {p:?} isn't a path on the preview's own host (\"/api/auth/callback/google\": no query, `#`, `%`, `\\`, `..` or `//`, 200 characters at most)")) }
}

/// What roll's wrapper holds, signed.
#[derive(serde::Serialize, serde::Deserialize)]
struct Wrapped {
    /// The preview, its project and the service whose redirect it was.
    p: String,
    j: String,
    v: String,
    /// The app's own `state` (none: it sent none).
    s: Option<String>,
    /// Until when (ms).
    e: i64,
    /// Where the app takes the answer on its own host.
    c: String,
}

/// A `Location` a preview's service answered with, with roll's wrapper as its `state`, when it's
/// an authorize URL whose `redirect_uri` is `project`'s callback under `domain` (any port: the
/// host and path decide). `None`: leave it as it is.
pub fn wrap_location(store: &Store, domain: &str, preview: &str, project: &str, service: &str, app_path: &str, location: &str) -> Option<String> {
    let (base, query, fragment) = split_url(location)?;
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return None;
    }
    let pairs = pairs(query);
    let redirect = pairs.iter().filter(|(k, _, _)| k == "redirect_uri").map(|(_, v, _)| v.as_str()).collect::<Vec<_>>();
    if redirect.len() != 1 || !is_callback(redirect[0], domain, project) {
        return None;
    }
    let states: Vec<&String> = pairs.iter().filter(|(k, _, _)| k == "state").map(|(_, v, _)| v).collect();
    if states.len() > 1 {
        return None;
    }
    // Already roll's: never wrapped twice (only the node a visitor's request came in on wraps its
    // redirect, `runtime::held`; this keeps it so whatever passes a Location on).
    if states.first().is_some_and(|s| s.starts_with(STATE_PREFIX)) {
        return None;
    }
    let w = Wrapped { p: preview.into(), j: project.into(), v: service.into(), s: states.first().map(|s| (*s).clone()), e: store.now_ms().ok()? + STATE_TTL_MS, c: app_path.into() };
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&w).ok()?);
    let mac = mac(store, &payload)?;
    let wrapped = format!("{STATE_PREFIX}{payload}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));
    Some(format!("{base}?{}{}", with_state(&pairs, Some(format!("state={wrapped}"))), fragment.map(|f| format!("#{f}")).unwrap_or_default()))
}

/// Whether `uri` is `project`'s callback under `domain`: its host and path, at any port, with no
/// query, fragment or user.
fn is_callback(uri: &str, domain: &str, project: &str) -> bool {
    let Some((_, rest)) = uri.split_once("://") else { return false };
    let Some((authority, path)) = rest.split_once('/') else { return false };
    let host = authority.rsplit_once(':').filter(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).map_or(authority, |(h, _)| h);
    format!("/{path}") == CALLBACK_PATH && host.eq_ignore_ascii_case(&format!("{}.{domain}", label(project)))
}

/// Where the callback sends the browser: the preview's own host and the app's path, with the
/// provider's query as it came and the app's `state` back. `Err`: why not, for a 400 page.
///
/// `label`: the callback host's label the request came on. The target's host is always the
/// preview's service's, read from the store by the signed preview id.
pub fn callback(store: &Store, label: &str, query: Option<&str>) -> Result<String, String> {
    let query = query.unwrap_or("");
    let pairs = pairs(query);
    let states: Vec<&String> = pairs.iter().filter(|(k, _, _)| k == "state").map(|(_, v, _)| v).collect();
    let [state] = states[..] else { return Err("The provider's answer carries no single state, so roll can't tell which preview started this sign-in.".into()) };
    let w = open(store, state)?;
    if w.e <= store.now_ms().map_err(|e| e.to_string())? {
        return Err("This sign-in took longer than 10 minutes. Start it again from the preview.".into());
    }
    if self::label(&w.j) != label {
        return Err("This sign-in was started for another project's callback.".into());
    }
    let row = store.row(&w.p).map_err(|_| "The preview that started this sign-in is gone.".to_string())?;
    if row.desired == crate::Desired::Deleted {
        return Err("The preview that started this sign-in is gone.".into());
    }
    if row.project_id != w.j {
        return Err("This sign-in names a preview of another project.".into());
    }
    // Checked now, whatever it was when the state was signed: a fork's code never gets a code.
    if !row.trusted {
        return Err("This preview runs code from a fork, which never takes a sign-in through the project's callback.".into());
    }
    let origin = service_origin(store, &w.p, &w.v).ok_or_else(|| "The preview no longer runs the service that started this sign-in.".to_string())?;
    let query = with_state(&pairs, w.s.as_deref().map(|s| format!("state={}", encode(s))));
    Ok(format!("{origin}{}{}", w.c, if query.is_empty() { String::new() } else { format!("?{query}") }))
}

/// The scheme and host a preview's service answers on (an earlier push's, `web@<revision>`).
fn service_origin(store: &Store, preview: &str, service: &str) -> Option<String> {
    let url = match service.split_once('@') {
        Some((_, tag)) if crate::on_a_copy(tag) => return None,
        Some((name, rev)) => store.pinned(preview).ok()?.into_iter().find(|p| p.service == name && p.revision == rev)?.url,
        None => store.services(preview).ok()?.into_iter().find(|s| s.name == service && !s.worker)?.url,
    };
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && matches!(scheme, "http" | "https")).then(|| format!("{scheme}://{host}"))
}

/// roll's wrapper, opened: its MAC checked before anything in it is read.
fn open(store: &Store, state: &str) -> Result<Wrapped, String> {
    let bad = || "This sign-in's state isn't one roll signed (changed, or from somewhere else).".to_string();
    if state.len() > STATE_MAX {
        return Err(bad());
    }
    let (payload, sig) = state.strip_prefix(STATE_PREFIX).and_then(|s| s.split_once('.')).ok_or_else(bad)?;
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(sig).map_err(|_| bad())?;
    mac(store, payload).ok_or_else(bad)?.verify_slice(&sig).map_err(|_| bad())?;
    let json = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).map_err(|_| bad())?;
    serde_json::from_slice(&json).map_err(|_| bad())
}

fn mac(store: &Store, payload: &str) -> Option<roll_crypto::hmac::Hmac<roll_crypto::sha2::Sha256>> {
    let mut m = store.oauth_mac().ok()?;
    m.update(payload.as_bytes());
    Some(m)
}

/// A URL split at its query and fragment: `(before ?, query, fragment)`.
fn split_url(url: &str) -> Option<(&str, &str, Option<&str>)> {
    let (rest, fragment) = match url.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (url, None),
    };
    let (base, query) = rest.split_once('?')?;
    Some((base, query, fragment))
}

/// A query's pairs: each one's decoded key and value, and its raw text (kept as it came).
fn pairs(query: &str) -> Vec<(String, String, &str)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|raw| {
            let (k, v) = raw.split_once('=').unwrap_or((raw, ""));
            (decode(k), decode(v), raw)
        })
        .collect()
}

/// A query's pairs as they came, its `state` pair `state` in its place (at the end when it had
/// none; dropped when `state` is none).
fn with_state(pairs: &[(String, String, &str)], state: Option<String>) -> String {
    let mut state = state;
    let mut raw: Vec<String> = pairs.iter().filter_map(|(k, _, raw)| if k == "state" { state.take() } else { Some(raw.to_string()) }).collect();
    raw.extend(state);
    raw.join("&")
}

/// `application/x-www-form-urlencoded` decoding (`+` a space).
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
                continue;
            }
            (b'+', _) => out.push(b' '),
            (c, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-encoding of everything but RFC 3986's unreserved characters.
fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// A wrapper signed as [`wrap_location`] signs one, with any expiry (tests).
#[cfg(test)]
pub(crate) fn sign(store: &Store, preview: &str, project: &str, service: &str, state: &str, e: i64) -> String {
    let w = Wrapped { p: preview.into(), j: project.into(), v: service.into(), s: Some(state.into()), e, c: DEFAULT_APP_PATH.into() };
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&w).unwrap());
    let mac = mac(store, &payload).unwrap();
    format!("{STATE_PREFIX}{payload}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_callback_label_is_never_a_preview_hosts() {
        assert_eq!(label("prj_abc234"), "oauth--prj-abc234");
        // A preview's labels come from label_part, which never makes `--`.
        assert!(!crate::label_part("oauth--prj_abc234-web", 63).contains("--"));
        assert_eq!(decode("a%2Fb+c%"), "a/b c%");
        assert_eq!(encode("a b/é"), "a%20b%2F%C3%A9");
        assert!(check_app_path("/api/auth/callback/google").is_ok());
        for bad in ["api", "//evil.example/x", "/a/../b", "/a?b", "/a b", "/a\\b", "/%2e%2e/x"] {
            assert!(check_app_path(bad).is_err(), "{bad}");
        }
    }
}
