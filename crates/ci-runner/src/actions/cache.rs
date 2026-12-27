//! The cache's upload and download URLs, served on the job's own machine as Azure Blob Storage
//! serves them, with the bytes going straight to and from the object store: roll only signs
//! ([`CacheOpen`]). What the clients send:
//!
//! - The toolkit uploads with `@azure/storage-blob` (actions/toolkit
//!   `packages/cache/src/internal/uploadUtils.ts`): Put Blob up to 128 MiB, past that Put Block in
//!   64 MiB blocks, 8 at a time, then Put Block List. It downloads with one plain GET, since the
//!   host isn't Azure's (`cacheHttpClient.ts`, `downloadCache`), and gives up after 5 seconds
//!   without a byte.
//! - BuildKit uses the Go SDK (tonistiigi/go-actions-cache `cache_v2.go`): Put Blob under 1 MiB,
//!   past that blocks of 1 MiB one after another; downloads from an offset with `x-ms-range`. It
//!   dereferences `x-ms-request-id`, so an answer without one crashes it.
//! - sccache (apache/opendal) sends Put Blob, and GETs with `Range`.
//!
//! A block becomes an object of its own, and the block list one that names them in order: blocks
//! come in any order, and BuildKit's are smaller than the 5 MiB S3 takes as a part of a multipart
//! upload. A download fetches several ranges at once and hands them on in order, so one GET is as
//! fast as the machine's network rather than as one connection to the store.

use agent_proto::ci::{CACHE_LIST, CACHE_OBJECTS, CacheDone, CacheOpen, CacheOpened};
use anyhow::Context;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt};
use quick_xml::events::Event;
use serde::Deserialize;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// The largest entry (the toolkit's `CacheFileSizeLimit`), and roll's.
const MAX_ENTRY_BYTES: u64 = 10 << 30;
const MAX_BLOCKS: usize = 16_384;
/// A block list of [`MAX_BLOCKS`] ids, and room.
const MAX_LIST_BYTES: usize = 4 << 20;
/// Azure's limit is 64 bytes before base64.
const MAX_BLOCK_ID: usize = 88;
/// A body this small is held, so that the store failing once isn't the client's to handle.
const HELD: u64 = 8 << 20;
/// A download is fetched in ranges this long, this many at once.
const RANGE: u64 = 8 << 20;
const AT_ONCE: usize = 12;
const TRIES: u32 = 4;
/// A URL at the store starts requests for ten minutes; one is used for this long.
const FRESH: Duration = Duration::from_secs(8 * 60);

struct Cache {
    http: reqwest::Client,
    api: String,
    uploads: Mutex<HashMap<String, Arc<Upload>>>,
    downloads: Mutex<HashMap<String, Arc<Mutex<Urls>>>>,
}

/// URLs at the store by object, and since when.
type Urls = HashMap<String, (String, Instant)>;

/// One entry going up.
#[derive(Default)]
struct Upload {
    /// Objects roll gave a URL for that nothing was written to.
    spare: Mutex<Vec<(String, String, Instant)>>,
    /// The blocks there, by the client's id for them.
    blocks: Mutex<HashMap<String, (String, u64)>>,
}

pub(super) fn router(http: reqwest::Client, api: &str) -> Router {
    // At least three segments: Azure's SDKs read an account, a container and a blob out of them.
    Router::new()
        .route("/ci-cache/upload/{token}", put(upload))
        .route("/ci-cache/download/{token}/{size}/{object}", get(download))
        .layer(axum::middleware::map_response(request_id))
        .with_state(Arc::new(Cache { http, api: api.into(), uploads: Mutex::default(), downloads: Mutex::default() }))
}

async fn request_id(mut r: Response) -> Response {
    r.headers_mut().insert("x-ms-request-id", HeaderValue::from_str(&name("")).expect("hex"));
    r
}

/// A name nobody guesses or repeats.
fn name(kind: &str) -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("the system's randomness");
    format!("{kind}{:032x}", u128::from_be_bytes(b))
}

/// An error as Azure answers it: the SDKs read the code from the header.
#[derive(Debug)]
struct Refused(StatusCode, &'static str);

const TOO_LARGE: Refused = Refused(StatusCode::PAYLOAD_TOO_LARGE, "RequestBodyTooLarge");
const BAD_LIST: Refused = Refused(StatusCode::BAD_REQUEST, "InvalidBlockList");

impl From<anyhow::Error> for Refused {
    fn from(e: anyhow::Error) -> Refused {
        eprintln!("cache: {e:#}");
        // The SDKs try again.
        Refused(StatusCode::SERVICE_UNAVAILABLE, "ServerBusy")
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{0}</Code><Message>{0}</Message></Error>", self.1);
        (self.0, [(header::CONTENT_TYPE, "application/xml"), (HeaderName::from_static("x-ms-error-code"), self.1)], body).into_response()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Signed {
    se: i64,
    sig: String,
    comp: Option<String>,
    blockid: String,
}

impl Signed {
    fn open(&self, method: &str, name: &str) -> CacheOpen {
        CacheOpen { method: method.into(), name: name.into(), se: self.se, sig: self.sig.clone(), ..Default::default() }
    }
}

/// Put Blob, Put Block and Put Block List.
async fn upload(State(c): State<Arc<Cache>>, Path(token): Path<String>, Query(q): Query<Signed>, headers: HeaderMap, body: Body) -> Result<Response, Refused> {
    let length = headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let length = length.ok_or(Refused(StatusCode::LENGTH_REQUIRED, "MissingContentLengthHeader"))?;
    if length > MAX_ENTRY_BYTES {
        return Err(TOO_LARGE);
    }
    let ask = q.open("PUT", &token);
    let up = c.uploads.lock().await.entry(token.clone()).or_default().clone();
    let done = match q.comp.as_deref() {
        None if headers.get("x-ms-blob-type").is_none_or(|t| t != "BlockBlob") => return Err(Refused(StatusCode::BAD_REQUEST, "InvalidHeaderValue")),
        None => {
            let (object, url) = c.place(&up, &ask, 1).await?;
            c.store(&url, body, length).await?;
            CacheDone { object, size: length }
        }
        Some("block") if q.blockid.is_empty() || q.blockid.len() > MAX_BLOCK_ID => return Err(Refused(StatusCode::BAD_REQUEST, "InvalidQueryParameterValue")),
        Some("block") => {
            let (object, url) = c.place(&up, &ask, 8).await?;
            c.store(&url, body, length).await?;
            let mut blocks = up.blocks.lock().await;
            if blocks.len() == MAX_BLOCKS && !blocks.contains_key(&q.blockid) {
                return Err(TOO_LARGE);
            }
            blocks.insert(q.blockid, (object, length));
            return Ok(StatusCode::CREATED.into_response());
        }
        Some("blocklist") => {
            let xml = to_bytes(body, MAX_LIST_BYTES).await.map_err(|_| BAD_LIST)?;
            let ids = block_ids(&xml).ok_or(BAD_LIST)?;
            let blocks = up.blocks.lock().await;
            let parts: Vec<(String, u64)> = ids.iter().map(|id| blocks.get(id).cloned()).collect::<Option<_>>().ok_or(BAD_LIST)?;
            drop(blocks);
            let size: u64 = parts.iter().map(|(_, size)| size).sum();
            if size > MAX_ENTRY_BYTES {
                return Err(TOO_LARGE);
            }
            match <[_; 1]>::try_from(parts) {
                Ok([(object, _)]) => CacheDone { object, size },
                Err(parts) => {
                    let object = name(CACHE_LIST);
                    let urls = c.ask(&CacheOpen { put: vec![object.clone()], ..ask.clone() }).await?;
                    let list = serde_json::to_vec(&parts).context("a block list")?;
                    let length = list.len() as u64;
                    c.store(urls.put.first().context("no URL for a block list")?, list.into(), length).await?;
                    CacheDone { object, size }
                }
            }
        }
        Some(_) => return Err(Refused(StatusCode::BAD_REQUEST, "InvalidQueryParameterValue")),
    };
    c.ask(&CacheOpen { done: Some(done), ..ask }).await?;
    c.uploads.lock().await.remove(&token);
    Ok(StatusCode::CREATED.into_response())
}

impl Cache {
    /// Ask roll for what `q`'s URL allows.
    async fn ask(&self, q: &CacheOpen) -> Result<CacheOpened, Refused> {
        let mut tries = 0;
        loop {
            tries += 1;
            let sent = self.http.post(format!("{}/ci-cache/open", self.objects())).json(q).send().await;
            match sent {
                Ok(r) if r.status().is_success() => return Ok(r.json().await.context("roll's answer")?),
                Ok(r) if r.status().is_client_error() => {
                    let status = r.status();
                    return Err(match status {
                        StatusCode::FORBIDDEN => Refused(status, "AuthenticationFailed"),
                        // It was finalized, took too long, or sent more than an entry may have.
                        StatusCode::CONFLICT => Refused(status, "BlobImmutableDueToPolicy"),
                        _ => Refused(StatusCode::BAD_REQUEST, "InvalidInput"),
                    });
                }
                Ok(r) if tries >= TRIES => return Err(anyhow::anyhow!("roll answered {}", r.status()).into()),
                Err(e) if tries >= TRIES => return Err(anyhow::Error::new(e.without_url()).context("asking roll").into()),
                _ => tokio::time::sleep(crate::jitter(Duration::from_millis(100) * 4u32.pow(tries))).await,
            }
        }
    }

    fn objects(&self) -> String {
        format!("{}/v1/code/ci/actions", self.api)
    }

    /// A new object of the entry and where to put it. `ahead` are asked for at once: BuildKit
    /// sends its blocks one by one, and each would wait for roll.
    async fn place(&self, up: &Upload, ask: &CacheOpen, ahead: usize) -> Result<(String, String), Refused> {
        let mut spare = up.spare.lock().await;
        spare.retain(|(_, _, since)| since.elapsed() < FRESH);
        if spare.is_empty() {
            // More the more there were.
            let sent = up.blocks.lock().await.len();
            let n = if ahead == 1 { 1 } else { ahead.max(sent).min(CACHE_OBJECTS) };
            let names: Vec<String> = (0..n).map(|_| name("part-")).collect();
            let urls = self.ask(&CacheOpen { put: names.clone(), ..ask.clone() }).await?.put;
            let now = Instant::now();
            spare.extend(names.into_iter().zip(urls).map(|(name, url)| (name, url, now)));
        }
        let (object, url, _) = spare.pop().context("roll gave no URL")?;
        Ok((object, url))
    }

    async fn store(&self, url: &str, body: Body, length: u64) -> anyhow::Result<()> {
        let put = |body: reqwest::Body| self.http.put(url).header(header::CONTENT_LENGTH, length).body(body).send();
        if length > HELD {
            let r = put(reqwest::Body::wrap_stream(body.into_data_stream())).await.map_err(|e| anyhow::Error::new(e.without_url()).context("storing a part"))?;
            anyhow::ensure!(r.status().is_success(), "the store answered {}", r.status());
            return Ok(());
        }
        let body = to_bytes(body, HELD as usize).await.context("reading an upload")?;
        anyhow::ensure!(body.len() as u64 == length, "an upload ended after {} of {length} bytes", body.len());
        let mut tries = 0;
        loop {
            tries += 1;
            let why = match put(body.clone().into()).await {
                Ok(r) if r.status().is_success() => return Ok(()),
                Ok(r) => format!("the store answered {}", r.status()),
                Err(e) => e.without_url().to_string(),
            };
            anyhow::ensure!(tries < TRIES, "storing a part: {why}");
            tokio::time::sleep(crate::jitter(Duration::from_millis(100) * 4u32.pow(tries))).await;
        }
    }

    /// `range` of the `at`th of `objects`, whole. URLs are asked for many at a time.
    async fn fetch(&self, ask: &CacheOpen, objects: &[(String, u64)], at: usize, range: Range<u64>) -> anyhow::Result<Bytes> {
        let mut tries = 0;
        loop {
            tries += 1;
            let url = self.url(ask, objects, at).await.map_err(|r| anyhow::anyhow!("roll answered {}", r.1))?;
            let got = async {
                let r = self.http.get(&url).header(header::RANGE, format!("bytes={}-{}", range.start, range.end - 1)).send().await?.error_for_status()?;
                r.bytes().await
            };
            let why = match got.await {
                Ok(b) if b.len() as u64 == range.end - range.start => return Ok(b),
                Ok(b) => format!("{} of {} bytes came", b.len(), range.end - range.start),
                Err(e) => e.without_url().to_string(),
            };
            anyhow::ensure!(tries < TRIES, "reading a part: {why}");
            tokio::time::sleep(crate::jitter(Duration::from_millis(100) * 4u32.pow(tries))).await;
        }
    }

    async fn url(&self, ask: &CacheOpen, objects: &[(String, u64)], at: usize) -> Result<String, Refused> {
        let urls = self.downloads.lock().await.entry(ask.name.clone()).or_default().clone();
        // Held while roll is asked: the others of this download wait for the same answer.
        let mut urls = urls.lock().await;
        if let Some((url, since)) = urls.get(&objects[at].0)
            && since.elapsed() < FRESH
        {
            return Ok(url.clone());
        }
        let mut names: Vec<String> = objects[at..].iter().take(CACHE_OBJECTS).map(|(o, _)| o.clone()).collect();
        names.dedup();
        let got = self.ask(&CacheOpen { get: names.clone(), ..ask.clone() }).await?.get;
        let now = Instant::now();
        urls.extend(names.into_iter().zip(got).map(|(o, url)| (o, (url, now))));
        Ok(urls.get(&objects[at].0).context("roll gave no URL")?.0.clone())
    }

    /// The parts of an entry, in order.
    async fn parts(&self, ask: &CacheOpen, object: &str, size: u64) -> Result<Vec<(String, u64)>, Refused> {
        if !object.starts_with(CACHE_LIST) {
            return Ok(vec![(object.to_string(), size)]);
        }
        let url = self.url(ask, &[(object.to_string(), 0)], 0).await?;
        let r = self.http.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| anyhow::Error::new(e.without_url()).context("reading a block list"))?;
        let list = to_bytes(Body::from_stream(r.bytes_stream()), MAX_LIST_BYTES).await.context("reading a block list")?;
        // Another job wrote it.
        let list: Vec<(String, u64)> = serde_json::from_slice(&list).context("reading a block list")?;
        let total = list.iter().try_fold(0u64, |n, (_, size)| n.checked_add(*size));
        if list.len() > MAX_BLOCKS || total != Some(size) {
            return Err(anyhow::anyhow!("a block list that isn't its entry's").into());
        }
        Ok(list)
    }
}

fn block_ids(xml: &[u8]) -> Option<Vec<String>> {
    let mut reader = quick_xml::Reader::from_str(std::str::from_utf8(xml).ok()?);
    let mut ids = Vec::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) if matches!(e.name().as_ref(), b"Latest" | b"Uncommitted" | b"Committed") => {
                if ids.len() == MAX_BLOCKS {
                    return None;
                }
                ids.push(reader.read_text(e.name()).ok()?.decode().ok()?.trim().to_string());
            }
            Event::Eof => return Some(ids),
            _ => {}
        }
    }
}

/// Get Blob and Get Blob Properties.
async fn download(
    State(c): State<Arc<Cache>>,
    method: Method,
    Path((token, size, object)): Path<(String, u64, String)>,
    Query(q): Query<Signed>,
    headers: HeaderMap,
) -> Result<Response, Refused> {
    let ask = q.open("GET", &format!("{token}/{size}/{object}"));
    let range = headers.get("x-ms-range").or(headers.get(header::RANGE)).and_then(|v| v.to_str().ok());
    let (status, range) = match wanted(range, size) {
        Wanted::All => (StatusCode::OK, 0..size),
        Wanted::Part(r) => (StatusCode::PARTIAL_CONTENT, r),
        Wanted::Nothing => {
            let unsatisfiable = Refused(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange");
            return Ok(([(header::CONTENT_RANGE, format!("bytes */{size}"))], unsatisfiable).into_response());
        }
    };
    let mut answer = Response::builder()
        .status(status)
        .header(header::CONTENT_LENGTH, range.end - range.start)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, format!("\"{object}\""))
        .header("x-ms-blob-type", "BlockBlob");
    if status == StatusCode::PARTIAL_CONTENT {
        answer = answer.header(header::CONTENT_RANGE, format!("bytes {}-{}/{size}", range.start, range.end - 1));
    }
    // Asked even for a HEAD: a URL roll refuses has no answer here.
    let parts = c.parts(&ask, &object, size).await?;
    c.url(&ask, &parts, 0).await?;
    let body = match method == Method::HEAD || range.is_empty() {
        true => Body::empty(),
        false => read(c, ask, parts, range),
    };
    Ok(answer.body(body).context("a download's headers")?)
}

fn read(c: Arc<Cache>, ask: CacheOpen, parts: Vec<(String, u64)>, range: Range<u64>) -> Body {
    let pieces = pieces(&parts, range);
    let (ask, parts) = (Arc::new(ask), Arc::new(parts));
    let fetched = futures_util::stream::iter(pieces).map(move |(at, range)| {
        let (c, ask, parts) = (c.clone(), ask.clone(), parts.clone());
        // A task each: nothing polls the ones ahead while the first is being sent.
        let task = tokio::spawn(async move { c.fetch(&ask, &parts, at, range).await });
        async move { task.await.context("reading a part")? }
    });
    Body::from_stream(fetched.buffered(AT_ONCE).inspect_err(|e: &anyhow::Error| eprintln!("cache: {e:#}")))
}

/// `range` of all of `parts` one after another, as ranges of each, none over [`RANGE`].
fn pieces(parts: &[(String, u64)], range: Range<u64>) -> Vec<(usize, Range<u64>)> {
    let (mut out, mut start) = (Vec::new(), 0);
    for (at, (_, size)) in parts.iter().enumerate() {
        let end = start + size;
        let mut from = range.start.max(start);
        while from < range.end.min(end) {
            let to = (from + RANGE).min(range.end).min(end);
            out.push((at, from - start..to - start));
            from = to;
        }
        start = end;
    }
    out
}

enum Wanted {
    All,
    Part(Range<u64>),
    Nothing,
}

/// The part of `size` bytes a range header asks for. One that isn't a single byte range is
/// ignored, as RFC 9110 allows.
fn wanted(header: Option<&str>, size: u64) -> Wanted {
    let Some((first, last)) = header.and_then(|h| h.strip_prefix("bytes=")).and_then(|h| h.split_once('-')) else { return Wanted::All };
    let part = match (first.parse::<u64>(), last.parse::<u64>()) {
        (Ok(first), Ok(last)) if first <= last => first..last.saturating_add(1).min(size),
        (Ok(first), Err(_)) if last.is_empty() => first..size,
        (Err(_), Ok(n)) if first.is_empty() => size.saturating_sub(n)..size,
        _ => return Wanted::All,
    };
    match part.is_empty() {
        true => Wanted::Nothing,
        false => Wanted::Part(part),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let of = |h: &str| match wanted(Some(h), 10) {
            Wanted::All => None,
            Wanted::Part(r) => Some(r),
            Wanted::Nothing => Some(0..0),
        };
        assert_eq!(of("bytes=2-5"), Some(2..6));
        assert_eq!(of("bytes=2-500"), Some(2..10));
        assert_eq!(of("bytes=4-"), Some(4..10));
        assert_eq!(of("bytes=-3"), Some(7..10));
        assert_eq!(of("bytes=-30"), Some(0..10));
        assert_eq!(of("bytes=10-"), Some(0..0), "nothing there");
        for ignored in ["bytes=5-2", "bytes=0-1,4-5", "bytes=-", "bytes=a-b", "lines=1-2"] {
            assert_eq!(of(ignored), None, "{ignored}");
        }
    }

    #[test]
    fn a_range_across_parts() {
        let parts = [("a".to_string(), 10), ("b".into(), RANGE + 5), ("c".into(), 3)];
        assert_eq!(pieces(&parts, 0..RANGE + 18), [(0, 0..10), (1, 0..RANGE), (1, RANGE..RANGE + 5), (2, 0..3)]);
        assert_eq!(pieces(&parts, 8..12), [(0, 8..10), (1, 0..2)]);
        assert_eq!(pieces(&parts, RANGE + 16..RANGE + 17), [(2, 1..2)]);
    }

    #[test]
    fn block_lists() {
        let xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><BlockList><Latest>YQ==</Latest><Latest>Yg+/</Latest></BlockList>";
        assert_eq!(block_ids(xml).unwrap(), ["YQ==", "Yg+/"]);
        assert_eq!(block_ids(b"<BlockList/>").unwrap(), Vec::<String>::new());
        assert!(block_ids(b"<BlockList><Latest>YQ==").is_none(), "cut short");
        let many = format!("<BlockList>{}</BlockList>", "<Latest>YQ==</Latest>".repeat(MAX_BLOCKS + 1));
        assert!(block_ids(many.as_bytes()).is_none());
    }
}
