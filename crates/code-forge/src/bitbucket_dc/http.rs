//! Requests to one server: the token as a Bearer, bodies read up to [`MAX_BODY`], answers sorted
//! into [`ForgeError`]s by what the caller does next, and `start`/`limit` paging. No retries here:
//! the caller's queue retries what [`ForgeError::retryable`] says.

use super::model::{After, Paged};
use super::Client;
use crate::error::ForgeError;
use crate::{Result, MAX_BODY, MAX_PAGE};
use reqwest::header::{HeaderMap, ACCEPT, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use url::Url;

/// How much of a list a [`Client::scan`] read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Read {
    /// One page, the last: what isn't in it isn't in the list.
    Atomic,
    /// To its end over several pages: rows may have moved between them.
    Paged,
    /// Not to its end.
    Cut,
}

/// A successful answer.
pub(super) struct Answer {
    pub headers: HeaderMap,
    pub body: bytes::Bytes,
}

impl Answer {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| ForgeError::Invalid(format!("Bitbucket Data Center answered unreadable JSON: {e}")))
    }
}

impl Client {
    /// `<base>/rest/<module>/latest/<segments…>?<query>`, each segment percent-encoded on its own.
    /// `module` is `api`, `branch-permissions`, …: Data Center's REST modules.
    pub(super) fn rest(&self, module: &str, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut().expect("checked in Client::new").pop_if_empty().extend(["rest", module, "latest"]).extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        url
    }

    /// The URL is this server's REST API: same scheme, host and port, under `<base>/rest/`.
    pub(super) fn in_api(&self, url: &Url) -> bool {
        let root = format!("{}/rest/", self.base.path().trim_end_matches('/'));
        url.origin() == self.base.origin() && url.username().is_empty() && url.password().is_none() && url.path().starts_with(&root)
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.send(Method::GET, url, None).await?.json()
    }

    /// One page of a list at `url` from `start`, `limit` rows at most ([`MAX_PAGE`] whatever is
    /// asked): the rows and where the next page starts.
    pub(super) async fn page<T: DeserializeOwned>(&self, mut url: Url, start: u64, limit: usize) -> Result<(Vec<T>, After)> {
        let limit = if limit == 0 { MAX_PAGE } else { limit.min(MAX_PAGE) };
        url.query_pairs_mut().append_pair("start", &start.to_string()).append_pair("limit", &limit.to_string());
        let p: Paged<T> = self.get(url).await?;
        Ok(p.take(start))
    }

    /// Every row of a list, up to `pages` pages, and how far it can be believed. A list is read
    /// by offset, so rows can move between pages while others change it: only one page the
    /// server said was the last ([`Read::Atomic`]) proves something isn't in it.
    pub(super) async fn scan<T: DeserializeOwned>(&self, url: Url, pages: usize) -> Result<(Vec<T>, Read)> {
        let mut out = Vec::new();
        let mut start = 0;
        for n in 0..pages {
            let (rows, after) = self.page::<T>(url.clone(), start, MAX_PAGE).await?;
            out.extend(rows);
            match after {
                After::Next(next) => start = next,
                After::End if n == 0 => return Ok((out, Read::Atomic)),
                After::End => return Ok((out, Read::Paged)),
                After::Unproven => return Ok((out, Read::Cut)),
            }
        }
        tracing::warn!(pages, "a Bitbucket Data Center list cut short");
        Ok((out, Read::Cut))
    }

    pub(super) async fn send(&self, method: Method, url: Url, body: Option<&Value>) -> Result<Answer> {
        if !self.in_api(&url) {
            // Every URL is built from the base; this is the last guard.
            return Err(ForgeError::Invalid("a Bitbucket Data Center URL off the connection's server".into()));
        }
        let mut req = self.http.request(method, url).bearer_auth(self.token.expose())
            .header(ACCEPT, "application/json")
            // Atlassian's XSRF guard refuses some writes without it (REST clients send it).
            .header("X-Atlassian-Token", "no-check");
        if let Some(body) = body {
            req = req.json(body);
        }
        let res = req.send().await.map_err(transient)?;
        let status = res.status();
        let headers = res.headers().clone();
        let body = read_capped(res).await?;
        if status.is_success() {
            return Ok(Answer { headers, body });
        }
        Err(refusal(status, &headers, &body, self.token.expose()))
    }
}

/// What a non-2xx answer means for the caller. Data Center answers 401 both for credentials it
/// refuses and for a signed-in account that lacks a permission (its REST reference says "the
/// currently authenticated user has insufficient permissions" under 401). Only an answer that
/// names who was asking (`X-AUSERID`) is the second: a refusal of the request, not of the token.
/// Anything else is a token to renew, never a missing permission forever.
fn refusal(status: StatusCode, headers: &HeaderMap, body: &[u8], token: &str) -> ForgeError {
    let errors = errors(body);
    let signed_in = headers.get("x-auserid").and_then(|v| v.to_str().ok()).is_some_and(|v| !v.trim().is_empty());
    match status {
        StatusCode::UNAUTHORIZED if signed_in => ForgeError::Refused { status: 403, message: message(&errors, token) },
        StatusCode::UNAUTHORIZED => ForgeError::Unauthorized,
        StatusCode::NOT_FOUND => ForgeError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ForgeError::RateLimited { retry_after: retry_after(headers) },
        s if s.is_server_error() => ForgeError::Transient(format!("Bitbucket Data Center answered {}", s.as_u16())),
        s => ForgeError::Refused { status: s.as_u16(), message: message(&errors, token) },
    }
}

/// `{"errors": [{"message", "exceptionName", "context"}]}`: each error's exception and message.
fn errors(body: &[u8]) -> Vec<(String, String)> {
    let v: Value = serde_json::from_slice(body).unwrap_or_default();
    v["errors"]
        .as_array()
        .map(|a| a.iter().take(10).map(|e| (e["exceptionName"].as_str().unwrap_or("").to_owned(), e["message"].as_str().unwrap_or("").to_owned())).collect())
        .unwrap_or_default()
}

/// The host's first words, short, never quoting the token.
fn message(errors: &[(String, String)], token: &str) -> String {
    let m = errors.iter().map(|(_, m)| m.as_str()).find(|m| !m.is_empty()).unwrap_or("");
    let m = if token.is_empty() { m.to_owned() } else { m.replace(token, "…") };
    m.chars().take(300).collect()
}

/// `Retry-After` in seconds. Data Center's rate limiting sends one with its 429s.
fn retry_after(h: &HeaderMap) -> Option<Duration> {
    h.get(RETRY_AFTER)?.to_str().ok()?.trim().parse().ok().map(Duration::from_secs)
}

fn transient(e: reqwest::Error) -> ForgeError {
    ForgeError::Transient(format!("Bitbucket Data Center: {}", e.without_url()))
}

/// The body, refused past [`MAX_BODY`] whatever `content-length` says: the buffer grows only with
/// bytes that arrived.
async fn read_capped(mut res: reqwest::Response) -> Result<bytes::Bytes> {
    let over = || ForgeError::Invalid(format!("Bitbucket Data Center answered more than {MAX_BODY} bytes"));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_permission_is_a_refusal_not_a_lost_token() {
        let denied = br#"{"errors":[{"context":null,"message":"You are not permitted to access this resource","exceptionName":"com.atlassian.bitbucket.AuthorisationException"}]}"#;
        let mut known = HeaderMap::new();
        known.insert("x-auserid", "42".parse().unwrap());
        assert!(matches!(refusal(StatusCode::UNAUTHORIZED, &known, denied, "t"), ForgeError::Refused { status: 403, .. }));
        // A revoked token's 401 names no one, whatever exception it names: renew the token.
        assert!(matches!(refusal(StatusCode::UNAUTHORIZED, &HeaderMap::new(), denied, "t"), ForgeError::Unauthorized));
        let bad = br#"{"errors":[{"context":null,"message":"Authentication failed. Please check your credentials and try again.","exceptionName":"com.atlassian.bitbucket.auth.IncorrectPasswordAuthenticationException"}]}"#;
        assert!(matches!(refusal(StatusCode::UNAUTHORIZED, &HeaderMap::new(), bad, "t"), ForgeError::Unauthorized));
        assert!(matches!(refusal(StatusCode::UNAUTHORIZED, &HeaderMap::new(), b"<html>", "t"), ForgeError::Unauthorized));
        let quoted = br#"{"errors":[{"message":"token MDM0secret is not valid"}]}"#;
        assert!(!refusal(StatusCode::BAD_REQUEST, &HeaderMap::new(), quoted, "MDM0secret").to_string().contains("MDM0secret"));
    }
}
