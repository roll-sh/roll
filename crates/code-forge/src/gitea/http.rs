//! Requests to one instance: the token, bounded bodies, answers sorted into [`ForgeError`]s,
//! page-number paging, and the one redirect a renamed repository answers with.

use super::Client;
use crate::error::ForgeError;
use crate::forge::PageRequest;
use crate::{MAX_BODY, MAX_PAGE, Result};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, LINK, LOCATION, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use url::Url;

/// A successful answer.
pub(super) struct Answer {
    pub headers: HeaderMap,
    pub body: bytes::Bytes,
}

impl Answer {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| ForgeError::Invalid(format!("unexpected answer from the host: {e}")))
    }
}

impl Client {
    /// `<api>/<segments…>?<query>`, each segment percent-encoded on its own.
    pub(super) fn url(&self, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = self.api.clone();
        url.path_segments_mut().expect("an http(s) base has path segments").pop_if_empty().extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        url
    }

    pub(super) async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.send(Method::GET, url, None).await?.json()
    }

    /// One request. A repository renamed on the host answers its old path with a 301 to the
    /// new one; that is followed once, and only within this instance's API.
    pub(super) async fn send(&self, method: Method, url: Url, body: Option<&Value>) -> Result<Answer> {
        let mut url = url;
        let mut redirected = false;
        loop {
            let mut req = self
                .http
                .request(method.clone(), url.clone())
                .header(AUTHORIZATION, format!("token {}", self.token.expose()))
                .header(ACCEPT, "application/json");
            if let Some(body) = body {
                req = req.json(body);
            }
            let res = req.send().await.map_err(|e| ForgeError::Transient(e.without_url().to_string()))?;
            let status = res.status();
            if status.is_redirection() {
                let next = res.headers().get(LOCATION).and_then(|l| l.to_str().ok()).and_then(|l| url.join(l).ok());
                match next {
                    Some(next) if !redirected && self.in_api(&next) => {
                        redirected = true;
                        url = next;
                        continue;
                    }
                    _ => {
                        return Err(ForgeError::Refused { status: status.as_u16(), message: "redirected away from the instance's API".into() });
                    }
                }
            }
            let headers = res.headers().clone();
            let bytes = read_capped(res, MAX_BODY).await?;
            if status.is_success() {
                return Ok(Answer { headers, body: bytes });
            }
            return Err(status_error(status, &headers, &bytes, self.token.expose()));
        }
    }

    /// The URL is this instance's API: same scheme, host and port, under its `/api/v1`.
    pub(super) fn in_api(&self, url: &Url) -> bool {
        let api = self.api.path().trim_end_matches('/');
        url.origin() == self.api.origin() && url.path().strip_prefix(api).is_some_and(|rest| rest.starts_with('/'))
    }

    /// Whether there's a page after `page`. The instance's `Link` header says so; its URL is
    /// never requested (the next page is asked for on our own URL, by number). A `next` on
    /// another origin (an instance whose `ROOT_URL` doesn't match how roll reaches it) is
    /// ignored, and a full page is taken to mean there may be more.
    pub(super) fn has_next(&self, headers: &HeaderMap, got: usize, limit: usize) -> bool {
        match next_link(headers) {
            Some(link) => match Url::parse(&link) {
                Ok(next) if next.origin() == self.api.origin() => true,
                _ => {
                    tracing::warn!(host = %self.api.origin().ascii_serialization(), "a Gitea pagination link points elsewhere; not following it");
                    got >= limit
                }
            },
            None if headers.contains_key(LINK) => false,
            None => got >= limit,
        }
    }
}

/// The page number and size a [`PageRequest`] asks for. Cursors are page numbers.
pub(super) fn page_of(page: &PageRequest) -> Result<(u32, usize)> {
    let number = match page.cursor.as_deref() {
        None => 1,
        Some(c) => c.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| ForgeError::Invalid(format!("not a page cursor: {c:?}")))?,
    };
    let limit = if page.limit == 0 { MAX_PAGE } else { page.limit.min(MAX_PAGE) };
    Ok((number, limit))
}

pub(super) fn page_query(number: u32, limit: usize) -> [(&'static str, String); 2] {
    [("page", number.to_string()), ("limit", limit.to_string())]
}

/// A response's body, refused past `cap` bytes whatever its `content-length` says.
async fn read_capped(mut res: reqwest::Response, cap: usize) -> Result<bytes::Bytes> {
    let too_big = || ForgeError::Invalid(format!("the host's answer is over {cap} bytes"));
    if res.content_length().is_some_and(|n| n > cap as u64) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| ForgeError::Transient(e.without_url().to_string()))? {
        if out.len() + chunk.len() > cap {
            return Err(too_big());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.into())
}

/// An unsuccessful answer, by what the caller does next.
fn status_error(status: StatusCode, headers: &HeaderMap, body: &[u8], token: &str) -> ForgeError {
    match status {
        StatusCode::UNAUTHORIZED => ForgeError::Unauthorized,
        StatusCode::NOT_FOUND => ForgeError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ForgeError::RateLimited { retry_after: retry_after(headers) },
        s if s.is_server_error() => ForgeError::Transient(format!("the host answered {}", s.as_u16())),
        s => ForgeError::Refused { status: s.as_u16(), message: message(body, token) },
    }
}

/// `Retry-After` in seconds or as an HTTP date.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let v = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let at = chrono::DateTime::parse_from_rfc2822(v).ok()?;
    Some((at.with_timezone(&chrono::Utc) - chrono::Utc::now()).to_std().unwrap_or_default())
}

/// The host's error message, short, without the token: Forgejo's 401s and some 403s quote what
/// they were sent.
fn message(body: &[u8], token: &str) -> String {
    let raw = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(&body[..body.len().min(300)]).into_owned());
    let mut clean = if token.is_empty() { raw } else { raw.replace(token, "…") };
    if let Some((cut, _)) = clean.char_indices().nth(300) {
        clean.truncate(cut);
    }
    clean
}

/// The `rel="next"` URL of a `Link` header.
fn next_link(headers: &HeaderMap) -> Option<String> {
    headers.get_all(LINK).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|p| p.trim() == r#"rel="next""#)
            .then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_never_quote_the_token() {
        let body = br#"{"message":"access token does not exist [sha: 0123abcd]"}"#;
        let e = status_error(StatusCode::FORBIDDEN, &HeaderMap::new(), body, "0123abcd");
        assert!(!e.to_string().contains("0123abcd"), "{e}");
    }

    #[test]
    fn retry_after_takes_seconds() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(7)));
    }

    #[test]
    fn cursors_are_page_numbers() {
        let p = |cursor: Option<&str>, limit| PageRequest { cursor: cursor.map(str::to_owned), limit, search: None };
        assert_eq!(page_of(&p(None, 0)).unwrap(), (1, MAX_PAGE));
        assert_eq!(page_of(&p(Some("3"), 500)).unwrap(), (3, MAX_PAGE));
        assert!(page_of(&p(Some("0"), 10)).is_err());
        assert!(page_of(&p(Some("x"), 10)).is_err());
    }
}
