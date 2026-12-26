//! An archive's parts, for the machine a job runs on: it holds an upload or download URL signed here
//! ([`crate::rpc`]), asks what it needs for it ([`CacheOpen`]), and is answered with URLs at the
//! object store. roll sees names and sizes, never the bytes, so hundreds of jobs that restore a
//! gigabyte each cost its nodes nothing.
//!
//! A store that signs no URLs (a directory, in development) is reached through
//! `/ci-cache/object/…` here.

use crate::{BODY_DEADLINE, ByteStream, CacheService, MAX_ENTRY_BYTES, RESERVED, UPLOAD_URL, prefix};
use agent_proto::ci::{CACHE_OBJECTS, CacheOpen, CacheOpened};
use anyhow::Context;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use axum::{Json, Router};
use futures::StreamExt;
use serde::Deserialize;
use std::ops::Range;
use std::time::Duration;

/// How long a URL at the store starts requests: with [`UPLOAD_URL`], over before the reservation
/// it's for goes ([`RESERVED`]).
const STORE_URL: Duration = Duration::from_secs(10 * 60);
const _: () = assert!(UPLOAD_URL.as_secs() + STORE_URL.as_secs() <= RESERVED.as_secs());

pub(crate) fn router(service: CacheService) -> Router {
    Router::new()
        .route("/ci-cache/open", post(open))
        .route("/ci-cache/object/{token}/{object}", put(put_object).get(get_object))
        .with_state(service)
}

struct Refused(StatusCode, &'static str);

const FORBIDDEN: Refused = Refused(StatusCode::FORBIDDEN, "the URL's signature is wrong, or it expired");
/// The upload was finalized, took too long, or sent more than an entry may have.
const CLOSED: Refused = Refused(StatusCode::CONFLICT, "this cache entry takes no more");
const BAD: Refused = Refused(StatusCode::BAD_REQUEST, "that isn't what a cache URL allows");

impl From<anyhow::Error> for Refused {
    fn from(e: anyhow::Error) -> Refused {
        tracing::warn!(error = format!("{e:#}"), "ci cache: a transfer failed");
        Refused(StatusCode::INTERNAL_SERVER_ERROR, "the cache service failed")
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

/// An object's name: a machine's own choosing, in its entry's prefix and nowhere else.
fn named(object: &str) -> bool {
    (1..=80).contains(&object.len()) && object.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

async fn open(State(s): State<CacheService>, Json(q): Json<CacheOpen>) -> Result<Json<CacheOpened>, Refused> {
    let upload = match q.method.as_str() {
        "PUT" => true,
        "GET" => false,
        _ => return Err(BAD),
    };
    if !s.0.signer.verify(&q.method, &q.name, q.se, &q.sig, code_sql::now_ms() / 1000) {
        return Err(FORBIDDEN);
    }
    // An upload URL names its entry's token; a download URL `<token>/<size>/<object>`.
    let token = q.name.split('/').next().unwrap_or_default().to_string();
    let all = q.put.iter().chain(&q.get).chain(q.done.iter().map(|d| &d.object));
    if q.put.len() + q.get.len() > CACHE_OBJECTS || !all.into_iter().all(|o| named(o)) || (if upload { !q.get.is_empty() } else { !q.put.is_empty() || q.done.is_some() }) {
        return Err(BAD);
    }
    if let Some(done) = q.done {
        complete(&s, &token, done.object, done.size).await?;
    }
    if !q.put.is_empty() {
        let (token, n) = (token.clone(), q.put.len());
        if !s.index(move |i| i.admit(&token, n)).await? {
            return Err(CLOSED);
        }
    }
    let mut out = CacheOpened::default();
    for (names, urls) in [(&q.put, &mut out.put), (&q.get, &mut out.get)] {
        for object in names {
            urls.push(url(&s, upload, &token, object).await?);
        }
    }
    Ok(Json(out))
}

async fn url(s: &CacheService, upload: bool, token: &str, object: &str) -> anyhow::Result<String> {
    if let Some(url) = s.0.blobs.signed(upload, &format!("{}{object}", prefix(token)), STORE_URL).await? {
        return Ok(url);
    }
    let name = format!("object/{token}/{object}");
    let query = s.0.signer.sign(if upload { "PUT" } else { "GET" }, &name, code_sql::now_ms() / 1000 + STORE_URL.as_secs() as i64);
    Ok(format!("{}/ci-cache/{name}?{query}", s.0.public_url))
}

/// The upload is complete: `size` bytes in `object`, or in the parts it lists. The machine says how
/// many, and what's really there is looked at: an owner's 100 GB are counted by it.
async fn complete(s: &CacheService, token: &str, object: String, size: u64) -> Result<(), Refused> {
    /// A list of parts, and small parts sent twice.
    const ROOM: u64 = 8 << 20;
    if size > MAX_ENTRY_BYTES {
        return Err(CLOSED);
    }
    let there = s.0.blobs.total(&prefix(token)).await?;
    // Parts sent twice are there twice; an archive much smaller than its parts isn't one.
    if there < size || there > size * 2 + ROOM {
        return Err(Refused(StatusCode::BAD_REQUEST, "the parts there aren't this archive's"));
    }
    let token = token.to_string();
    match s.index(move |i| i.uploaded(&token, &object, size)).await? {
        true => Ok(()),
        false => Err(CLOSED),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Signed {
    se: i64,
    sig: String,
}

impl Signed {
    fn check(&self, s: &CacheService, method: &str, token: &str, object: &str) -> Result<String, Refused> {
        let ok = named(object) && s.0.signer.verify(method, &format!("object/{token}/{object}"), self.se, &self.sig, code_sql::now_ms() / 1000);
        ok.then(|| format!("{}{object}", prefix(token))).ok_or(FORBIDDEN)
    }
}

/// Stored on a task of its own: a client that hangs up ends the body with an error, and the store
/// then gets to abort what it started, which it couldn't if this were dropped with the request.
async fn put_object(State(s): State<CacheService>, Path((token, object)): Path<(String, String)>, Query(q): Query<Signed>, headers: HeaderMap, body: Body) -> Result<StatusCode, Refused> {
    let key = q.check(&s, "PUT", &token, &object)?;
    let length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).filter(|n| *n <= MAX_ENTRY_BYTES).ok_or(BAD)?;
    let blobs = s.0.blobs.clone();
    tokio::spawn(async move { blobs.put(&key, whole(body, length)).await }).await.context("storing a part")??;
    Ok(StatusCode::OK)
}

async fn get_object(State(s): State<CacheService>, Path((token, object)): Path<(String, String)>, Query(q): Query<Signed>, headers: HeaderMap) -> Result<Response, Refused> {
    let key = q.check(&s, "GET", &token, &object)?;
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(range);
    let status = if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let body = s.0.blobs.get(&key, range).await?.ok_or(Refused(StatusCode::NOT_FOUND, "no such object"))?;
    Ok((status, Body::from_stream(body)).into_response())
}

/// `bytes=a-b`, the only form a machine sends.
fn range(h: &str) -> Option<Range<u64>> {
    let (a, b) = h.strip_prefix("bytes=")?.split_once('-')?;
    let r = a.parse().ok()?..b.parse::<u64>().ok()?.checked_add(1)?;
    (!r.is_empty()).then_some(r)
}

/// A request's body, which fails unless it's exactly `length` bytes, in time.
fn whole(body: Body, length: u64) -> ByteStream {
    let deadline = tokio::time::Instant::now() + BODY_DEADLINE;
    futures::stream::try_unfold((body.into_data_stream(), 0u64), move |(mut body, seen)| async move {
        let chunk = tokio::time::timeout_at(deadline, body.next()).await.context("an upload took too long")?;
        let Some(chunk) = chunk.transpose().context("reading an upload")? else {
            anyhow::ensure!(seen == length, "an upload ended after {seen} of {length} bytes");
            return Ok(None);
        };
        let seen = seen + chunk.len() as u64;
        anyhow::ensure!(seen <= length, "an upload went past its {length} bytes");
        Ok(Some((chunk, (body, seen))))
    })
    .boxed()
}
