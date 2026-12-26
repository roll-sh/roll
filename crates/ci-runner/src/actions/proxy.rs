//! Where a job on this machine looks for GitHub's results service (`ACTIONS_RESULTS_URL`): the
//! cache's calls go to roll with this machine's token, everything else (artifacts, logs) to
//! GitHub, untouched.

use super::cache;
use agent_proto::ci::CACHE_AT;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

const CACHE_CALLS: &str = "/twirp/github.actions.results.api.v1.CacheService/";
/// roll takes no larger call.
const MAX_CALL: usize = 64 << 10;

struct Proxy {
    http: reqwest::Client,
    api: String,
    token: String,
    at: String,
    github: String,
}

/// `at` is where jobs reach what this answers.
pub(super) fn router(http: reqwest::Client, api: &str, token: &str, at: &str, github: &str) -> Router {
    let api = api.trim_end_matches('/').to_string();
    let transfers = cache::router(http.clone(), &api);
    let p = Proxy { http, api, token: token.into(), at: at.into(), github: github.trim_end_matches('/').into() };
    Router::new().fallback(pass).with_state(Arc::new(p)).merge(transfers)
}

async fn pass(State(p): State<Arc<Proxy>>, req: Request) -> Response {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str()).to_string();
    let sent = if path.starts_with(CACHE_CALLS) { p.to_roll(&path, req).await } else { p.to_github(&path, req).await };
    let r = match sent {
        Ok(r) => r,
        Err(why) => {
            eprintln!("{}: {why}", path.split('?').next().unwrap_or_default());
            // The toolkit tries a 503 again.
            let body = r#"{"code":"unavailable","msg":"the service can't be reached"}"#;
            return (StatusCode::SERVICE_UNAVAILABLE, [(header::CONTENT_TYPE, "application/json")], body).into_response();
        }
    };
    let (status, headers) = (r.status(), end_to_end(r.headers()));
    let mut out = Body::from_stream(r.bytes_stream()).into_response();
    *out.status_mut() = status;
    out.headers_mut().extend(headers);
    out
}

impl Proxy {
    async fn to_roll(&self, path: &str, req: Request) -> Result<reqwest::Response, String> {
        let kind = req.headers().get(header::CONTENT_TYPE).cloned();
        let body = to_bytes(req.into_body(), MAX_CALL).await.map_err(|e| e.to_string())?;
        // The job's own authorization is GitHub's: it stays here.
        let mut out = self.http.post(format!("{}/v1/code/ci/actions/cache{path}", self.api)).bearer_auth(&self.token).header(CACHE_AT, &self.at).body(body);
        if let Some(kind) = kind {
            out = out.header(header::CONTENT_TYPE, kind);
        }
        out.send().await.map_err(|e| e.without_url().to_string())
    }

    async fn to_github(&self, path: &str, req: Request) -> Result<reqwest::Response, String> {
        let (head, body) = req.into_parts();
        let headers = end_to_end(&head.headers);
        let out = self.http.request(head.method, format!("{}{path}", self.github)).headers(headers).body(reqwest::Body::wrap_stream(body.into_data_stream()));
        out.send().await.map_err(|e| e.without_url().to_string())
    }
}

/// `h` without what's between two ends of one connection.
fn end_to_end(h: &HeaderMap) -> HeaderMap {
    const HOP: [HeaderName; 6] = [header::HOST, header::CONNECTION, header::TRANSFER_ENCODING, header::TE, header::TRAILER, header::UPGRADE];
    let mut h = h.clone();
    for name in HOP {
        h.remove(name);
    }
    h
}
