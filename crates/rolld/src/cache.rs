//! Answers are private unless a product says otherwise. A CDN in front of rolld (Cloudflare's
//! default caches by file extension when the origin sends no `Cache-Control`, with a key that holds
//! no cookie) would otherwise keep a session's answer at a URL ending in a name a person chose
//! (`…/files/report.zip`) and hand it to anyone. So every `/v1` answer, and every `/v2` answer to a
//! request that carried credentials, that sets no `Cache-Control` gets `private, no-cache`. A
//! product that sets one keeps it: only answers that are truly public set it themselves.
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

pub const PRIVATE: HeaderValue = HeaderValue::from_static("private, no-cache");

/// How long whoever hears 503 waits before they try again, where the answer doesn't say so itself.
const SOON: HeaderValue = HeaderValue::from_static("3");

/// Also says when to try again ([`SOON`]).
pub async fn private_by_default(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let credentialed = req.headers().contains_key(header::AUTHORIZATION) || req.headers().contains_key(header::COOKIE);
    let applies = path.starts_with("/v1/") || path == "/v1" || (path.starts_with("/v2/") && credentialed);
    let mut res = next.run(req).await;
    if applies && !res.headers().contains_key(header::CACHE_CONTROL) {
        res.headers_mut().insert(header::CACHE_CONTROL, PRIVATE);
    }
    if res.status() == StatusCode::SERVICE_UNAVAILABLE && !res.headers().contains_key(header::RETRY_AFTER) {
        res.headers_mut().insert(header::RETRY_AFTER, SOON);
    }
    res
}
