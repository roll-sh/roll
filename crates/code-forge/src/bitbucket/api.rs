//! One request to Bitbucket: credentials on, the body read up to [`MAX_BODY`], the answer sorted
//! into [`ForgeError`]s by what the caller does next. No retries here: the caller's queue retries
//! what [`ForgeError::retryable`] says, after the wait a 429 gave.

use super::{Client, Credentials};
use crate::error::ForgeError;
use crate::{Result, MAX_BODY};
use reqwest::header::{ACCEPT, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use url::Url;

impl Client {
    /// `method` on `url` (a URL on the connection's API host), the body as JSON.
    pub(super) async fn call(&self, method: Method, url: Url, body: Option<&Value>) -> Result<bytes::Bytes> {
        if !self.on_api(&url) {
            // Every URL is built from the base or checked by `follow`; this is the last guard.
            return Err(ForgeError::Invalid("a Bitbucket URL off the connection's API host".into()));
        }
        let mut req = self.http.request(method, url).header(ACCEPT, "application/json");
        req = match &self.credentials {
            Credentials::ApiToken { email: Some(email), token } => req.basic_auth(email, Some(token.expose())),
            Credentials::AccessToken(token) | Credentials::ApiToken { email: None, token } => req.bearer_auth(token.expose()),
        };
        if let Some(body) = body {
            req = req.json(body);
        }
        let res = req.send().await.map_err(transient)?;
        let status = res.status();
        let wait = retry_after(res.headers());
        let body = read_capped(res).await?;
        if status.is_success() {
            return Ok(body);
        }
        Err(refusal(status, wait, &body))
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        decode(&self.call(Method::GET, url, None).await?)
    }

    pub(super) async fn send<T: DeserializeOwned>(&self, method: Method, url: Url, body: &Value) -> Result<T> {
        decode(&self.call(method, url, Some(body)).await?)
    }

    /// `url` stays on the connection's API (same scheme, host and port, under its path): a
    /// pagination link or a cursor from a caller. Anything else is never fetched with the token.
    pub(super) fn on_api(&self, url: &Url) -> bool {
        url.scheme() == self.api.scheme()
            && url.host_str() == self.api.host_str()
            && url.port_or_known_default() == self.api.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().starts_with(&format!("{}/", self.api.path().trim_end_matches('/')))
    }

    /// A `next` link the host sent, kept only when it's on the API; a page whose link leaves it
    /// is the last one.
    pub(super) fn follow(&self, next: Option<String>) -> Option<String> {
        let next = next?;
        match Url::parse(&next) {
            Ok(u) if self.on_api(&u) => Some(next),
            _ => {
                tracing::warn!("bitbucket sent a next link off its API host; stopping there");
                None
            }
        }
    }
}

/// What a non-2xx answer means for the caller.
fn refusal(status: StatusCode, wait: Option<Duration>, body: &[u8]) -> ForgeError {
    match status {
        StatusCode::UNAUTHORIZED => ForgeError::Unauthorized,
        StatusCode::NOT_FOUND => ForgeError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ForgeError::RateLimited { retry_after: wait },
        s if s.is_client_error() => ForgeError::Refused { status: s.as_u16(), message: message(body) },
        s => ForgeError::Transient(format!("bitbucket answered {s}")),
    }
}

/// Bitbucket's own words from an error body (`{"type": "error", "error": {"message": …}}`). A body
/// that isn't that (an HTML error page) says nothing.
fn message(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    let m = v["error"]["message"].as_str().unwrap_or("");
    let m = match v["error"]["detail"].as_str() {
        Some(d) if !m.is_empty() => format!("{m}: {d}"),
        _ => m.to_owned(),
    };
    m.chars().take(300).collect()
}

/// `Retry-After` in seconds. Bitbucket doesn't always send one: then the caller backs off its own way.
fn retry_after(h: &reqwest::header::HeaderMap) -> Option<Duration> {
    h.get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok().map(Duration::from_secs)
}

fn transient(e: reqwest::Error) -> ForgeError {
    // URLs carry no credentials, but leave them out of errors anyway.
    ForgeError::Transient(format!("bitbucket: {}", e.without_url()))
}

/// The body, refused past [`MAX_BODY`] whatever `content-length` says: the buffer grows only
/// with bytes that arrived.
async fn read_capped(mut res: reqwest::Response) -> Result<bytes::Bytes> {
    let over = || ForgeError::Invalid(format!("bitbucket answered more than {MAX_BODY} bytes"));
    if res.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Err(over());
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(transient)? {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(over());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.into())
}

pub(super) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("bitbucket answered unreadable JSON: {e}")))
}

