//! Sign in with Google (any OAuth 2 / OIDC provider) in a preview (docs/previews.md, "OAuth
//! callbacks"). A provider allows a fixed list of redirect URIs, and a preview's host changes with
//! every change, so each project gets one stable callback on roll's preview domain
//! (`<scheme>://oauth--<project>.<domain>/_roll/oauth/callback`), registered once with the
//! provider. A trusted preview's services get it as `ROLL_OAUTH_REDIRECT_URI`. When one of them
//! redirects the browser to an authorize URL naming that callback, roll's proxy swaps the URL's
//! `state` for its own signed wrapper (the preview, its project and service, the app's `state`,
//! where the app takes the callback, an expiry). The callback host checks it and sends the
//! browser to the preview's own host with the provider's answer and the app's `state` back.
//! A single-page app that builds its authorize URL in the browser has it wrapped the same way by
//! sending the browser through [`START_PATH`] on its own host ([`start`]).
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
/// Where a preview's own page sends the browser with an authorize URL it built
/// (`?to=<authorize URL>`), on the preview's service host, to have its `state` wrapped.
pub const START_PATH: &str = "/_roll/oauth/start";
/// Where the app takes the provider's answer when the project names nothing else
/// (`oauth_callback_path`) and the provider isn't one of [`WELL_KNOWN`]: Auth.js's (NextAuth's)
/// Google callback.
pub const DEFAULT_APP_PATH: &str = "/api/auth/callback/google";
/// Providers' authorize hosts and Auth.js's provider id for each: an answer from one goes to
/// `/api/auth/callback/<id>` when the project's rules name no path for it.
pub const WELL_KNOWN: &[(&str, &str)] = &[
    ("accounts.google.com", "google"),
    ("github.com", "github"),
    ("login.microsoftonline.com", "microsoft-entra-id"),
    ("gitlab.com", "gitlab"),
    ("discord.com", "discord"),
    ("appleid.apple.com", "apple"),
    ("slack.com", "slack"),
    ("id.twitch.tv", "twitch"),
    ("accounts.spotify.com", "spotify"),
];
/// The most provider hosts a project's `oauth_callback_paths` names.
pub const MAX_APP_PATHS: usize = 20;
/// The longest `to` the start route reads.
const START_TO_MAX: usize = 8 * 1024;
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

/// A provider's authorize host as a project may name one in `oauth_callback_paths`: a lowercase
/// host name, no port.
pub fn check_host(h: &str) -> Result<(), String> {
    let ok = (1..=253).contains(&h.len())
        && h.split('.').all(|l| (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-'))
        && h.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'));
    if ok { Ok(()) } else { Err(format!("oauth_callback_paths: {h:?} isn't a provider's authorize host (\"github.com\": lowercase, no scheme, port or path)")) }
}

/// Where the app takes the answer of a sign-in whose authorize URL is on `host`, by the project's
/// rules: `by_host`'s path for it, else `default` (`oauth_callback_path`) when the project set
/// one, else Auth.js's path for a [`WELL_KNOWN`] provider, else [`DEFAULT_APP_PATH`]. A path the
/// project set always wins over one roll guesses.
pub fn app_path(by_host: &std::collections::BTreeMap<String, String>, default: Option<&str>, host: &str) -> String {
    let host = host.to_ascii_lowercase();
    if let Some(p) = by_host.get(&host) {
        return p.clone();
    }
    if let Some(p) = default {
        return p.to_string();
    }
    match WELL_KNOWN.iter().find(|(h, _)| *h == host) {
        Some((_, id)) => format!("/api/auth/callback/{id}"),
        None => DEFAULT_APP_PATH.to_string(),
    }
}

/// An absolute URL's host, lowercase, without its port (`https://B.example:8443/x` is
/// `b.example`). None: not an absolute http(s) URL whose host is a plain host name. A user or a
/// `\` before the path is refused with the rest, since a browser reads a host there differently
/// (`https://evil.example\@accounts.google.com` is `evil.example` to a browser).
fn url_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(authority, |(h, _)| h).to_ascii_lowercase();
    check_host(&host).is_ok().then_some(host)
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
/// host and path decide). The app's callback path is `app_path` of the authorize URL's host.
/// `Err`: why not (leave it as it is; the start route's 400 says it).
pub fn wrap_location(store: &Store, domain: &str, preview: &str, project: &str, service: &str, app_path: impl FnOnce(&str) -> String, location: &str) -> Result<String, &'static str> {
    let not_url = "It isn't an absolute https:// authorize URL with a query.";
    let (base, query, fragment) = split_url(location).ok_or(not_url)?;
    let host = url_host(base).ok_or(not_url)?;
    let pairs = pairs(query);
    let redirect = pairs.iter().filter(|(k, _, _)| k == "redirect_uri").map(|(_, v, _)| v.as_str()).collect::<Vec<_>>();
    if redirect.len() != 1 {
        return Err("It needs exactly one redirect_uri: the project's callback.");
    }
    if !is_callback(redirect[0], domain, project) {
        return Err("Its redirect_uri isn't the project's callback (ROLL_OAUTH_REDIRECT_URI).");
    }
    let states: Vec<&String> = pairs.iter().filter(|(k, _, _)| k == "state").map(|(_, v, _)| v).collect();
    if states.len() > 1 {
        return Err("It carries more than one state.");
    }
    // Already roll's: never wrapped twice (only the node a visitor's request came in on wraps its
    // redirect, `runtime::held`; this keeps it so whatever passes a Location on).
    if states.first().is_some_and(|s| s.starts_with(STATE_PREFIX)) {
        return Err("Its state is roll's already.");
    }
    let now = store.now_ms().map_err(|_| "roll can't sign it now: try again.")?;
    let w = Wrapped { p: preview.into(), j: project.into(), v: service.into(), s: states.first().map(|s| (*s).clone()), e: now + STATE_TTL_MS, c: app_path(&host) };
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&w).map_err(|_| "roll can't sign it.")?);
    let mac = mac(store, &payload).ok_or("roll can't sign it now: try again.")?;
    let wrapped = format!("{STATE_PREFIX}{payload}.{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()));
    Ok(format!("{base}?{}{}", with_state(&pairs, Some(format!("state={wrapped}"))), fragment.map(|f| format!("#{f}")).unwrap_or_default()))
}

/// A preview's service's redirect (`location`, its `Location`) with roll's wrapper as its
/// `state` ([`wrap_location`], the app's path by the project's rules), when the preview is live
/// and runs trusted code now and `service` isn't a run on a copy of its data. None: leave the
/// answer as it came. Previews' own proxy and roll apps' (`Engine::oauth_wrap`) both ask this.
pub fn wrap_redirect(store: &Store, domain: &str, preview: &str, service: &str, location: &str) -> Option<String> {
    if service.split_once('@').is_some_and(|(_, tag)| crate::on_a_copy(tag)) {
        return None;
    }
    let row = store.row(preview).ok()?;
    if !row.trusted || row.desired == crate::Desired::Deleted {
        return None;
    }
    let settings = store.settings(&row.project_id).ok()?;
    wrap_location(store, domain, preview, &row.project_id, service, |h| app_path(&settings.oauth_callback_paths, settings.oauth_callback_path.as_deref(), h), location).ok()
}

/// The start route's answer ([`START_PATH`]) for a preview's `service`, once the visitor is
/// through the preview's gate: the authorize URL to send the browser to ([`start`]), or why not,
/// for a plain 400 page. A preview that's gone, runs a fork's code now, or a run on a copy of its
/// data never starts one. Previews' own proxy and roll apps' (`Engine::oauth_start`) both ask this.
pub fn start_for(store: &Store, domain: &str, http_ok: bool, preview: &str, service: &str, query: Option<&str>) -> Result<String, String> {
    let row = store.row(preview).ok().filter(|r| r.desired != crate::Desired::Deleted).ok_or("This preview is gone.")?;
    if !row.trusted || service.split_once('@').is_some_and(|(_, tag)| crate::on_a_copy(tag)) {
        return Err("This preview runs code from a fork, which never takes a sign-in through the project's callback.".into());
    }
    let settings = store.settings(&row.project_id).map_err(|_| "This preview's rules can't be read, so it takes no sign-in for now.")?;
    start(store, domain, preview, &row.project_id, service, &settings, http_ok, query)
}

/// Whether a request to the start route ([`START_PATH`]) came from the preview's own page, or a
/// URL its visitor typed: `Sec-Fetch-Site` `same-origin` or `none`, or, from a browser that sends
/// none, a `Referer` on the request's own host. Anything else is another site's link or page
/// sending a visitor through roll to a provider, and gets the 400 page. Previews' own proxy and
/// roll apps' start route (`public.rs`'s `from_own_page`, the same rule) both ask it.
pub fn from_own_page(headers: &axum::http::HeaderMap) -> bool {
    let said = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(site) = said("sec-fetch-site") {
        return site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none");
    }
    let referred = said("referer").and_then(|r| r.split_once("://")).and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
    matches!((referred, said("host")), (Some(r), Some(h)) if !h.is_empty() && r.eq_ignore_ascii_case(h))
}

/// The start route's authorize URL: the one in its query's single `to`, with roll's wrapper as
/// its `state`, as [`wrap_location`] wraps a service's redirect. Only an https URL (http too when
/// `http_ok`: roll's own previews are plain http) on a provider host the project names in
/// `by_host` or a [`WELL_KNOWN`] one, so the start sends a browser nowhere but a provider that
/// answers to roll's callback. `Err`: why not, for a 400 page. [`start_for`] checks the preview.
#[allow(clippy::too_many_arguments)]
fn start(store: &Store, domain: &str, preview: &str, project: &str, service: &str, settings: &crate::settings::Settings, http_ok: bool, query: Option<&str>) -> Result<String, String> {
    let pairs = pairs(query.unwrap_or(""));
    let tos: Vec<&String> = pairs.iter().filter(|(k, _, _)| k == "to").map(|(_, v, _)| v).collect();
    let [to] = tos[..] else { return Err("Send the browser here with one to: the provider's authorize URL (/_roll/oauth/start?to=…).".into()) };
    if to.len() > START_TO_MAX || to.chars().any(|c| c.is_control() || c.is_whitespace()) || !(to.starts_with("https://") || (http_ok && to.starts_with("http://"))) {
        return Err("to isn't an absolute https:// authorize URL.".into());
    }
    let host = url_host(to).ok_or("to isn't an absolute https:// authorize URL.")?;
    if !settings.oauth_callback_paths.contains_key(&host) && !WELL_KNOWN.iter().any(|(h, _)| *h == host) {
        return Err(format!("{host} isn't a provider roll knows: name it in the project's OAuth callbacks (provider host → your app's path) first."));
    }
    wrap_location(store, domain, preview, project, service, |h| app_path(&settings.oauth_callback_paths, settings.oauth_callback_path.as_deref(), h), to).map_err(|e| format!("to: {e}"))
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
pub fn encode(s: &str) -> String {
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
        assert!(check_host("login.example.com").is_ok());
        for bad in ["", "GitHub.com", "github.com:443", "https://github.com", "github.com/x", "a..b", "-a.com"] {
            assert!(check_host(bad).is_err(), "{bad}");
        }
        assert_eq!(url_host("https://Accounts.Google.com:8443/o?x"), Some("accounts.google.com".into()));
        for bad in ["javascript:alert(1)", "https://evil.example\\@accounts.google.com/o", "https://accounts.google.com@evil.example/o", "https:///o", "https://a%2eb/o"] {
            assert_eq!(url_host(bad), None, "{bad}");
        }
    }

    /// The app's path for a provider: the project's for its host, then the project's one path,
    /// then Auth.js's for a well-known provider, then Google's.
    #[test]
    fn an_app_path_is_the_projects_before_roll_guesses() {
        let by_host = std::collections::BTreeMap::from([("github.com".to_string(), "/auth/gh".to_string())]);
        assert_eq!(app_path(&by_host, None, "GitHub.com"), "/auth/gh");
        assert_eq!(app_path(&by_host, None, "gitlab.com"), "/api/auth/callback/gitlab");
        assert_eq!(app_path(&by_host, None, "login.microsoftonline.com"), "/api/auth/callback/microsoft-entra-id");
        assert_eq!(app_path(&by_host, None, "auth.example.com"), DEFAULT_APP_PATH);
        assert_eq!(app_path(&by_host, Some("/cb"), "gitlab.com"), "/cb");
        assert_eq!(app_path(&by_host, Some("/cb"), "github.com"), "/auth/gh");
    }
}
