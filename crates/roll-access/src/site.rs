//! A website as an OAuth client, with nothing to register (docs/mcp.md, "Connect your site"): its
//! `client_id` is its own address (`https://acme.com`), and roll only ever sends people back to that
//! same address, on a page made for it ([`redirect_ok`]), with PKCE. Its name and icon are the ones
//! it already shows a browser, read from its front page. A site on the developer's own computer
//! (`http://localhost:3000`) works the same way, and is never fetched.
//!
//! What a site says about itself is only its word: the consent screen always names its address too,
//! and says it isn't roll's.

use crate::store::Client;
use base64::Engine;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};
use serde_json::json;
use std::cell::RefCell;
use std::time::Duration;
use url::{Host, Url};

/// A site's front page is read again at most this often (a new name or icon shows soon).
pub(crate) const TTL_MS: i64 = 5 * 60 * 1000;
/// As much of a page as roll reads: its `<head>` comes first.
const PAGE_MAX: usize = 256 << 10;
/// An icon's size, at most.
const ICON_MAX: usize = 96 << 10;
/// Icons tried, at most, before the site goes without one.
const ICONS_TRIED: usize = 4;
/// How long a page, and then all its icons, may take: a person waits for them.
const TIMEOUT: Duration = Duration::from_secs(4);

fn loopback(u: &Url) -> bool {
    match u.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The site `id` names, as roll keeps it (`https://acme.com`, no slash after it), or `None` when it
/// isn't a bare address: https, or http on this computer. The one place an id is made canonical.
pub fn origin(id: &str) -> Option<String> {
    let u = Url::parse(id.trim()).ok().filter(|_| id.len() <= 300)?;
    let bare = u.path() == "/" && u.query().is_none() && u.fragment().is_none() && u.username().is_empty() && u.password().is_none() && u.host_str().is_some_and(|h| !h.is_empty());
    (bare && (u.scheme() == "https" || (u.scheme() == "http" && loopback(&u)))).then(|| u.origin().ascii_serialization())
}

/// Whether `uri` is where the site `origin` may have people sent back: on the site itself, a page
/// made for this (its path says `roll` and `callback`), without a query. Nobody registered it, so a
/// link anybody writes mustn't hand a code to just any page there: one that forwards, or one that a
/// host lets strangers write.
pub fn redirect_ok(origin: &str, uri: &str) -> bool {
    let Ok(u) = Url::parse(uri) else { return false };
    let path = |word: &str| u.path_segments().is_some_and(|mut s| s.any(|p| p.eq_ignore_ascii_case(word)));
    uri.len() <= 2000
        && u.origin().ascii_serialization() == origin
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
        && path("roll")
        && path("callback")
}

/// Why a site's redirect was refused, for its developer.
pub const REDIRECT: &str = "redirect_uri must be on the site itself, with roll and callback in its path and no query, such as /api/roll/callback";

/// The site as a client: named by its host until [`read`] knows better. What a connection remembers
/// of it is its address alone, so a site that changes its name holds nobody's connection.
pub fn client(origin: &str) -> Client {
    let host = origin.split_once("://").map_or(origin, |(_, h)| h);
    let facts = json!({ "client_uri": origin, "redirect_uris": [origin] }).to_string();
    Client { id: origin.into(), name: host.into(), uri: Some(origin.into()), redirect_uris: vec![origin.into()], created_at: code_sql::now_ms(), last_used_at: None, facts: Some(facts) }
}

/// Whether a name is roll's own to use ("roll", "roll CLI", "Roll.sh"). "Acme for roll" is fine.
fn says_roll(name: &str) -> bool {
    name.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).is_some_and(|w| w.eq_ignore_ascii_case("roll"))
}

/// A client on the open web that a tenant named: public addresses only, no redirects.
pub(crate) fn guarded(allow_private: bool, timeout: Duration) -> reqwest::Result<reqwest::Client> {
    let b = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(timeout).no_proxy();
    if allow_private { b } else { b.dns_resolver(roll_net::PublicOnly) }.build()
}

/// The site's name and icon from its front page (`None`: it couldn't be read just now).
pub async fn read(origin: &str, allow_private: bool) -> Option<(Client, Option<String>)> {
    let url = Url::parse(origin).ok()?;
    let (page, _) = get(&url, PAGE_MAX, true, allow_private).await?;
    let head = head(&String::from_utf8_lossy(&page));
    let mut c = client(origin);
    let name: String = head.name.unwrap_or_default().chars().filter(|c| crate::oauth::shown(*c)).collect();
    let name: String = name.trim().chars().take(48).collect();
    if !name.is_empty() && !says_roll(&name) {
        c.name = name;
    }
    let icons = head.icons.iter().map(String::as_str).chain(["/apple-touch-icon.png", "/favicon.ico"]).filter_map(|i| url.join(i).ok());
    Some((c, icon(icons.collect(), allow_private).await))
}

/// The first of `urls` that is a picture, as a `data:` URL.
pub async fn icon(urls: Vec<Url>, allow_private: bool) -> Option<String> {
    let first = async {
        for u in urls.iter().take(ICONS_TRIED) {
            if let Some((bytes, true)) = get(u, ICON_MAX, false, allow_private).await
                && let Some(kind) = picture(&bytes)
            {
                return Some(format!("data:image/{kind};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)));
            }
        }
        None
    };
    tokio::time::timeout(TIMEOUT, first).await.ok().flatten()
}

/// A picture's kind by its own bytes, never by what its server calls it. Not SVG: that's a document.
fn picture(b: &[u8]) -> Option<&'static str> {
    match b {
        _ if b.starts_with(b"\x89PNG\r\n\x1a\n") => Some("png"),
        _ if b.starts_with(b"\xff\xd8\xff") => Some("jpeg"),
        _ if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") => Some("webp"),
        _ if b.starts_with(b"\0\0\x01\0") => Some("x-icon"),
        _ => None,
    }
}

/// At most `max` bytes at `url`, and whether that's all of it. One over `max` is cut when `cut`,
/// else not had. Only from the open web (or, in tests, from this computer).
async fn get(url: &Url, max: usize, cut: bool, allow_private: bool) -> Option<(Vec<u8>, bool)> {
    let private = allow_private && url.scheme() == "http" && loopback(url);
    if !private && (url.scheme() != "https" || roll_net::literal_private_host(url)) {
        return None;
    }
    let mut r = guarded(private, TIMEOUT).ok()?.get(url.clone()).header("user-agent", "roll").send().await.ok().filter(|r| r.status().is_success())?;
    let mut body = Vec::new();
    while let Some(chunk) = r.chunk().await.ok()? {
        let room = max - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            return cut.then_some((body, false));
        }
        body.extend_from_slice(&chunk);
    }
    Some((body, true))
}

/// What a page's `<head>` says the site is called, and its icons, the best first.
#[derive(Default)]
struct Head {
    name: Option<String>,
    icons: Vec<String>,
}

fn head(html: &str) -> Head {
    /// Names and icons as found, each with its rank (lowest first).
    #[derive(Default)]
    struct Found {
        names: Vec<(u32, String)>,
        icons: Vec<(u32, String)>,
        done: bool,
    }
    struct Sink(RefCell<Found>);
    impl TokenSink for Sink {
        type Handle = ();
        fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
            let Token::TagToken(tag) = token else { return TokenSinkResult::Continue };
            let mut f = self.0.borrow_mut();
            // The body is the site's own writing (and maybe its visitors'): nothing there counts.
            if f.done || &*tag.name == "body" || (&*tag.name == "head" && tag.kind == TagKind::EndTag) {
                f.done = true;
                return TokenSinkResult::Continue;
            }
            if tag.kind != TagKind::StartTag {
                return TokenSinkResult::Continue;
            }
            let attr = |n: &str| tag.attrs.iter().find(|a| &*a.name.local == n).map(|a| a.value.trim().to_string());
            match &*tag.name {
                "meta" => {
                    let rank = match attr("property").or_else(|| attr("name")).unwrap_or_default().to_ascii_lowercase().as_str() {
                        "og:site_name" => 0,
                        "application-name" => 1,
                        "apple-mobile-web-app-title" => 2,
                        _ => return TokenSinkResult::Continue,
                    };
                    f.names.extend(attr("content").filter(|c| !c.is_empty()).map(|c| (rank, c)));
                }
                "link" => {
                    let rel = attr("rel").unwrap_or_default().to_ascii_lowercase();
                    let apple = rel.split_whitespace().any(|r| r.starts_with("apple-touch-icon"));
                    let svg = attr("type").is_some_and(|t| t.contains("svg")) || attr("href").is_some_and(|h| h.split('?').next().unwrap_or_default().ends_with(".svg"));
                    if svg || !(apple || rel.split_whitespace().any(|r| r == "icon")) || f.icons.len() >= 32 {
                        return TokenSinkResult::Continue;
                    }
                    // The largest up to 256 px, after the ones made for a home screen.
                    let size = attr("sizes").and_then(|s| s.split(['x', 'X']).next()?.parse::<u32>().ok()).unwrap_or(16);
                    let rank = u32::from(!apple) * 10_000 + if size > 256 { 5_000 } else { 256 - size };
                    f.icons.extend(attr("href").filter(|h| !h.is_empty()).map(|h| (rank, h)));
                }
                // Their contents are text to a browser, never tags.
                "script" => return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::ScriptData),
                "style" => return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rawtext),
                "title" => return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rcdata),
                _ => {}
            }
            TokenSinkResult::Continue
        }
    }
    let input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(html));
    let t = Tokenizer::new(Sink(RefCell::default()), Default::default());
    let _ = t.feed(&input);
    t.end();
    let mut f = t.sink.0.into_inner();
    f.names.sort_by_key(|(rank, _)| *rank);
    f.icons.sort_by_key(|(rank, _)| *rank);
    Head { name: f.names.into_iter().next().map(|(_, n)| n), icons: f.icons.into_iter().map(|(_, i)| i).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_is_its_bare_address_and_people_go_back_to_a_page_made_for_it() {
        for (id, is) in [
            ("https://acme.com", Some("https://acme.com")),
            ("https://ACME.com:443/", Some("https://acme.com")),
            ("http://localhost:3000", Some("http://localhost:3000")),
            ("http://acme.com", None),
            ("https://acme.com/client.json", None),
            ("https://acme.com/?x=1", None),
            ("https://me@acme.com", None),
            ("rlc_abc", None),
        ] {
            assert_eq!(origin(id).as_deref(), is, "{id}");
        }
        for (uri, ok) in [
            ("https://acme.com/api/roll/callback", true),
            ("https://acme.com/api/auth/callback/roll", true),
            ("https://acme.com/anything", false),
            ("https://acme.com/api/roll/callback?next=https://evil.example", false),
            ("https://acme.com.evil.example/api/roll/callback", false),
            ("https://acme.com@evil.example/api/roll/callback", false),
            ("http://acme.com/api/roll/callback", false),
            ("https://acme.com:8443/api/roll/callback", false),
        ] {
            assert_eq!(redirect_ok("https://acme.com", uri), ok, "{uri}");
        }
    }

    #[test]
    fn a_page_says_its_name_and_icons_in_its_head_only() {
        let h = head(
            "<!doctype html><head><title><meta name=application-name content=No></title><script>'<meta property=\"og:site_name\" content=\"No\">'</script>\
             <meta name=application-name content=Second><meta property='og:site_name' content='Northwind &amp; Co'>\
             <link rel='shortcut icon' href=/small.ico><link rel=icon sizes=192x192 href=/big.png><link rel=icon type=image/svg+xml href=/a.svg><link rel=apple-touch-icon href=/touch.png></head>\
             <body><meta property='og:site_name' content=Visitor><link rel=apple-touch-icon href=/theirs.png>",
        );
        assert_eq!(h.name.as_deref(), Some("Northwind & Co"));
        assert_eq!(h.icons, ["/touch.png", "/big.png", "/small.ico"]);
        for (name, theirs) in [("roll", true), ("Roll CLI", true), ("  ROLL.sh", true), ("Payroll", false), ("Acme for roll", false), ("Rollbar", false)] {
            assert_eq!(says_roll(name), theirs, "{name}");
        }
        assert_eq!(picture(b"<svg onload=x>"), None);
    }
}
