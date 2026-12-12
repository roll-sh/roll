//! The pool's front (docs/code/bots.md §6.3, "the relay-forwarded port"): what a stream from the
//! org's other machines reaches on the host. A small HTTP server on 127.0.0.1 that passes each
//! request to the proxy as it comes, streaming both ways, and refuses the proxy's management API
//! and control panel: a forwarded connection reaches the proxy from loopback, where the proxy
//! would otherwise only ask for its management key. Nothing is logged or kept.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::time::Duration;
use tokio::task::AbortHandle;

/// The front while it runs; dropping it stops it.
pub struct Front {
    pub port: u16,
    pub proxy_port: u16,
    task: AbortHandle,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct To {
    client: reqwest::Client,
    proxy_port: u16,
}

/// Starts a front for the proxy on `proxy_port`.
pub async fn start(proxy_port: u16) -> anyhow::Result<Front> {
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).build()?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let app = axum::Router::new().fallback(pass).with_state(To { client, proxy_port });
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::warn!("the pool's front stopped: {e}");
        }
    })
    .abort_handle();
    Ok(Front { port, proxy_port, task })
}

/// Whether a request's path may go to the proxy: a plain path (no encoded or doubled separators,
/// no dot segments) outside the management API and the control panel.
pub fn allowed(path: &str) -> bool {
    if !path.starts_with('/') || path.contains(['%', '\\']) || path.contains("//") || path.split('/').any(|s| s == "." || s == "..") {
        return false;
    }
    let p = path.to_ascii_lowercase();
    let under = |prefix: &str| p == prefix || p.starts_with(&format!("{prefix}/")) || p.starts_with(&format!("{prefix}."));
    !under("/v0") && !under("/management")
}

/// Headers that belong to one hop, never passed on.
fn hop(name: &HeaderName) -> bool {
    matches!(name.as_str(), "connection" | "keep-alive" | "proxy-authenticate" | "proxy-authorization" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "host")
}

fn copy(from: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in from {
        if !hop(k) {
            out.append(k.clone(), v.clone());
        }
    }
    out
}

async fn pass(State(to): State<To>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if !allowed(&path) {
        return (StatusCode::FORBIDDEN, "The pool's management isn't reachable from other machines.").into_response();
    }
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let url = format!("http://127.0.0.1:{}{path}{query}", to.proxy_port);
    let (parts, body) = req.into_parts();
    let upstream = to.client.request(parts.method, url).headers(copy(&parts.headers)).body(reqwest::Body::wrap_stream(body.into_data_stream()));
    match upstream.send().await {
        Ok(r) => {
            let mut resp = Response::builder().status(r.status());
            if let Some(h) = resp.headers_mut() {
                *h = copy(r.headers());
                h.remove(header::CONTENT_LENGTH);
            }
            resp.body(Body::from_stream(r.bytes_stream())).unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(_) => (StatusCode::BAD_GATEWAY, "The pool's proxy isn't answering.").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::allowed;

    #[test]
    fn the_management_api_and_odd_paths_are_refused() {
        for ok in ["/v1/messages", "/v1/responses", "/v1beta/models/gemini-2.5-pro:streamGenerateContent", "/v1/models", "/v0x"] {
            assert!(allowed(ok), "{ok}");
        }
        for no in ["/v0/management/config", "/V0/Management/x", "/v0", "/management.html", "/management", "//v0/management", "/v1/../v0/management", "/v0%2Fmanagement", "/./v0/management", "v1/messages", "/v1\\x"] {
            assert!(!allowed(no), "{no}");
        }
    }
}
