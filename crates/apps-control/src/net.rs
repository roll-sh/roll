//! Fetching a URL a tenant chose (a registry, a notification target), as AGENTS.md asks: a
//! resolver that refuses private addresses, a check for addresses written out (IP literals never
//! reach the resolver), no redirects, timeouts, and bounded reads.

use std::sync::Arc;
use std::time::Duration;

/// Resolves names, refusing private addresses: roll's one (`roll_net`, NAT64 and site-local
/// prefixes included), as AGENTS.md asks of every tenant-chosen URL.
pub use roll_net::PublicOnly;

/// Whether `host` (a URL's host, `[…]` for IPv6) is a private address written out or `localhost`
/// (`roll_net::literal_private_host`: IP literals never reach the resolver).
pub fn literal_private(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    let bracketed = if h.contains(':') { format!("[{h}]") } else { h.to_string() };
    url::Url::parse(&format!("https://{bracketed}/")).map_or(true, |u| roll_net::literal_private_host(&u))
}

/// A client for tenant-chosen URLs: public addresses only (unless `allow_private`, local
/// development and tests), no redirects, short timeouts.
pub fn client(allow_private: bool, timeout: Duration) -> reqwest::Client {
    let mut b = reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).timeout(timeout).redirect(reqwest::redirect::Policy::none()).no_proxy().user_agent("roll-apps");
    if !allow_private {
        b = b.dns_resolver(Arc::new(PublicOnly));
    }
    b.build().expect("a reqwest client builds")
}

/// At most `max` bytes of a response's body (the rest isn't read).
pub async fn read_bounded(mut res: reqwest::Response, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(chunk)) = res.chunk().await {
        let room = max.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if out.len() >= max {
            break;
        }
    }
    out
}
