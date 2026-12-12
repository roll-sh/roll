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
//!
//! The card's remote also carries MCP Events' webhook signing keys (SEP-3415, "Server identity":
//! `extensionsInfo["io.modelcontextprotocol/events"].webhooks.signingKeys`, a JWK Set of Ed25519
//! keys), so a receiver checks a delivery's `v1a,` against the origin it connects to. They rotate
//! (roll_access::events_key), so the card is rebuilt from the store at most every [`KEYS_EVERY`]
//! and its `ETag` changes with them; a key is on the card days before it signs.

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use roll_crypto::sha2::Digest;
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

pub const CARD_TYPE: &str = "application/mcp-server-card+json";
const CATALOG_TYPE: &str = "application/ai-catalog+json";
const SCHEMA: &str = "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json";
/// How long the card is served as built before the signing keys are read again: a key is
/// published two days before it signs, so a card this old still names it.
pub const KEYS_EVERY: Duration = Duration::from_secs(30);

/// The card for a daemon whose API is at `api_url` and dashboard at `web_url`, with MCP Events'
/// webhook signing keys (a JWK Set) when roll signs deliveries with one.
pub fn card(api_url: &str, web_url: &str, signing_keys: Option<Value>) -> Value {
    let api = api_url.trim_end_matches('/');
    let mut card = json!({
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
    });
    // On the remote for `/v1/mcp`, served from that same origin (the SEP's rule).
    if let Some(keys) = signing_keys {
        card["remotes"][0]["extensionsInfo"] = json!({ "io.modelcontextprotocol/events": { "webhooks": { "signingKeys": keys } } });
    }
    card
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
        let hash = roll_crypto::sha2::Sha256::digest(&body);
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
        // The same for everyone; it changes with an upgrade or a signing key's rotation, which
        // publishes the next key two days before it signs.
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

/// The card as served: built once without a store, or from the store's signing keys and kept
/// [`KEYS_EVERY`], so a request (a 304 too) is a lock and a tag compare.
struct Live {
    api: String,
    web: String,
    access: Option<Arc<roll_access::Access>>,
    built: RwLock<Option<(Instant, Doc)>>,
}

impl Live {
    async fn doc(self: &Arc<Self>) -> Doc {
        if let Some((at, doc)) = self.built.read().unwrap_or_else(|p| p.into_inner()).as_ref()
            && (self.access.is_none() || at.elapsed() < KEYS_EVERY)
        {
            return doc.clone();
        }
        let keys = match self.access.clone() {
            None => Ok(None),
            Some(a) => tokio::task::spawn_blocking(move || a.events_signing_keys()).await.unwrap_or_else(|e| Err(roll_access::Error::Internal(e.to_string()))),
        };
        let mut built = self.built.write().unwrap_or_else(|p| p.into_inner());
        let doc = match (keys, built.take()) {
            (Ok(keys), _) => Doc::new(&card(&self.api, &self.web, keys), CARD_TYPE),
            // The store failed a moment: the card as it was, read again after a while.
            (Err(e), was) => {
                tracing::warn!(error = %e, "reading MCP Events' signing keys for the server card");
                was.map_or_else(|| Doc::new(&card(&self.api, &self.web, None), CARD_TYPE), |(_, d)| d)
            }
        };
        *built = Some((Instant::now(), doc.clone()));
        doc
    }
}

/// The card's and the catalog's routes: public, merged in front of the gate. `access` holds MCP
/// Events' signing keys (rolld's; none in tests of the card alone).
pub fn routes(api_url: &str, web_url: &str, access: Option<Arc<roll_access::Access>>) -> Router {
    let live = Arc::new(Live { api: api_url.to_string(), web: web_url.to_string(), access, built: RwLock::new(None) });
    let catalog = Doc::new(&catalog(api_url), CATALOG_TYPE);
    Router::new()
        .route("/v1/mcp/server-card", get(move |h: HeaderMap| async move { live.doc().await.answer(&h) }).options(preflight))
        .route("/.well-known/ai-catalog.json", get(move |h: HeaderMap| async move { catalog.answer(&h) }).options(preflight))
}
