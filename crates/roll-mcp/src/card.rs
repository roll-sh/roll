//! roll's MCP Server Card (SEP-2127, Final): what a registry,
//! a crawler or a client learns about roll's MCP server before it connects. It holds who the server
//! is and where to connect (the streamable HTTP URL, the protocol versions `server/discover`
//! answers), never tools or anything a token decides. Public and the same for everyone.
//!
//! - `GET /v1/mcp/server-card`: the card, at the location MCP reserves (`<streamable-http-url>/server-card`).
//! - `GET /.well-known/ai-catalog.json`: the domain's AI Catalog, naming the card.
//!
//! Both answer any origin (`Access-Control-Allow-Origin: *`, as the card's discovery rules require:
//! a browser-based client or a crawler reads them, and they hold nothing per caller), with an
//! `ETag` of their bytes and a 304 for a matching `If-None-Match`. Never `/v1/mcp` itself.

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use sha2::Digest;
use serde_json::{Value, json};

pub const CARD_TYPE: &str = "application/mcp-server-card+json";
const CATALOG_TYPE: &str = "application/ai-catalog+json";
const SCHEMA: &str = "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json";

/// The card for a daemon whose API is at `api_url` and dashboard at `web_url`.
pub fn card(api_url: &str, web_url: &str) -> Value {
    let api = api_url.trim_end_matches('/');
    json!({
        "$schema": SCHEMA,
        "name": "sh.roll/roll",
        "version": env!("CARGO_PKG_VERSION"),
        "title": "roll",
        "description": "roll's products over MCP: databases, code, apps, secrets and search, within a token's rules",
        "websiteUrl": web_url.trim_end_matches('/'),
        "icons": [crate::server_icon()],
        "remotes": [{
            "type": "streamable-http",
            "url": format!("{api}/v1/mcp"),
            // Optional: without one, the server answers 401 naming its OAuth metadata.
            "headers": [{
                "name": "Authorization",
                "description": "A roll token as a bearer token. Without one, sign in with OAuth.",
                "isRequired": false,
                "isSecret": true,
                "value": "Bearer {token}",
                "variables": { "token": { "description": "A roll token (rlt_…)", "isRequired": true, "isSecret": true } },
            }],
            "supportedProtocolVersions": crate::supported_versions(),
        }],
    })
}

/// The AI Catalog for the API's domain: one entry, roll's card.
pub fn catalog(api_url: &str) -> Value {
    let api = api_url.trim_end_matches('/');
    let host = api.split("://").nth(1).unwrap_or(api).split(['/', ':']).next().unwrap_or_default();
    json!({
        "specVersion": "1.0",
        "entries": [{ "identifier": format!("urn:air:{host}:mcp:roll"), "type": CARD_TYPE, "url": format!("{api}/v1/mcp/server-card") }],
    })
}

/// A public document's bytes and their `ETag`, made once.
#[derive(Clone)]
struct Doc {
    body: axum::body::Bytes,
    etag: HeaderValue,
    kind: &'static str,
}

impl Doc {
    fn new(v: &Value, kind: &'static str) -> Doc {
        let body = serde_json::to_vec(v).unwrap_or_default();
        let hash = sha2::Sha256::digest(&body);
        let tag = format!("\"{}\"", hash[..16].iter().map(|b| format!("{b:02x}")).collect::<String>());
        Doc { body: body.into(), etag: HeaderValue::from_str(&tag).unwrap_or_else(|_| HeaderValue::from_static("\"0\"")), kind }
    }

    /// The document, or a 304 when the client has it (`If-None-Match`: its tag, one of a list, or `*`).
    fn answer(&self, headers: &HeaderMap) -> Response {
        let tag = self.etag.to_str().unwrap_or_default();
        let fresh = headers.get_all(header::IF_NONE_MATCH).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).map(|t| t.trim().trim_start_matches("W/")).any(|t| t == tag || t == "*");
        let mut res = if fresh { StatusCode::NOT_MODIFIED.into_response() } else { ([(header::CONTENT_TYPE, HeaderValue::from_static(self.kind))], self.body.clone()).into_response() };
        let h = res.headers_mut();
        h.insert(header::ETAG, self.etag.clone());
        // The same for everyone, and it changes only with an upgrade.
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
        cors(h);
        res
    }
}

/// What the card's discovery rules require on both documents.
fn cors(h: &mut HeaderMap) {
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Content-Type, If-None-Match"));
    h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("ETag"));
}

/// A browser's preflight (`If-None-Match` isn't a simple header).
async fn preflight() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    cors(res.headers_mut());
    res
}

/// The card's and the catalog's routes: public, merged in front of the gate.
pub fn routes(api_url: &str, web_url: &str) -> Router {
    let (card, catalog) = (Doc::new(&card(api_url, web_url), CARD_TYPE), Doc::new(&catalog(api_url), CATALOG_TYPE));
    Router::new()
        .route("/v1/mcp/server-card", get(move |h: HeaderMap| async move { card.answer(&h) }).options(preflight))
        .route("/.well-known/ai-catalog.json", get(move |h: HeaderMap| async move { catalog.answer(&h) }).options(preflight))
}
