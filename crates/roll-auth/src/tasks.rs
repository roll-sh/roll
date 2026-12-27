//! What a request to roll tasks names by its path and headers, read in one place: by roll tasks,
//! which publishes there, and by the gate, which asks whether the caller may.

use axum::http::HeaderMap;

/// The queue a raw publish goes through.
pub const QUEUE_HEADER: &str = "roll-queue";

/// Messages in one batch, at most: a longer one is refused before any of it is published.
pub const MAX_BATCH: usize = 1000;

/// The topic `POST /v1/tasks/publish/<destination>` publishes to (`destination` percent-decoded),
/// or `None` for an address: `https://…`, and `https:/…` as some proxies squash it.
pub fn topic_in_path(destination: &str) -> Option<&str> {
    let d = destination.trim_start_matches('/');
    let address = d.starts_with("http:/") || d.starts_with("https:/");
    (!address && !d.is_empty()).then_some(d)
}

pub fn queue_in_headers(headers: &HeaderMap) -> Option<&str> {
    headers.get(QUEUE_HEADER).and_then(|v| v.to_str().ok()).map(str::trim).filter(|q| !q.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_destination_is_a_topic_unless_its_an_address() {
        for (destination, topic) in [
            ("orders", Some("orders")),
            ("//orders", Some("orders")),
            ("Orders", Some("Orders")),
            ("eu/orders", Some("eu/orders")),
            ("httpish", Some("httpish")),
            ("https://example.com/orders", None),
            ("/http:/example.com", None),
            ("", None),
        ] {
            assert_eq!(topic_in_path(destination), topic, "{destination:?}");
        }
    }
}
