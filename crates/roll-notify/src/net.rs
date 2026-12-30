//! Fetching an address somebody chose: public addresses only, no redirects, short timeouts and
//! bounded reads (AGENTS.md).

use std::sync::Arc;
use std::time::Duration;

/// `allow_private`: local development and tests.
pub fn client(allow_private: bool) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent("roll-notifications");
    if !allow_private {
        b = b.dns_resolver(Arc::new(roll_net::PublicOnly));
    }
    b.build().expect("a reqwest client builds")
}

/// At most `max` bytes of an answer's body (the rest isn't read).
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
