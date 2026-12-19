//! Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the home's answer to a
//! write carries the beacon `seq` of the first beat after the write committed (`X-Roll-Seq`); a
//! read that sends it back (`X-Roll-Min-Seq`) is never answered from a replica short of it
//! ([`crate::Region`] waits a moment, then asks the home).
//!
//! Nothing is written for it: the beacon is beaten once a [`crate::POLL_EVERY`] by one node, and
//! a write's answer names the beat after the one it read once the write had committed. That beat
//! commits after the write, and a replica applies the home's commits in order, so one that has the
//! beat has the write; a read waits up to [`crate::MIN_SEQ_WAIT`], which covers a beat.

use crate::SEQ_HEADER;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

/// The home's beacon `seq` now (a blocking database read).
pub type BeaconSeq = Arc<dyn Fn() -> Result<u64, String> + Send + Sync>;
/// A product's say on whether a request (its method and path) is a write whose answer carries the
/// `seq` after it.
pub type Writes = fn(&Method, &str) -> bool;

/// A `X-Roll-Min-Seq` that isn't one beacon `seq`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadMinSeq;

/// A request's `X-Roll-Min-Seq`: none, or the one beacon `seq` it names. [`BadMinSeq`] for
/// anything else: two of them, anything but 1 to 20 ASCII digits, or past `u64`.
pub fn min_seq(headers: &HeaderMap) -> Result<Option<u64>, BadMinSeq> {
    let mut all = headers.get_all(crate::MIN_SEQ_HEADER).iter();
    let Some(v) = all.next() else { return Ok(None) };
    if all.next().is_some() {
        return Err(BadMinSeq);
    }
    let v = v.as_bytes();
    if v.is_empty() || v.len() > 20 || !v.iter().all(u8::is_ascii_digit) {
        return Err(BadMinSeq);
    }
    std::str::from_utf8(v).ok().and_then(|s| s.parse::<u64>().ok()).map(Some).ok_or(BadMinSeq)
}

/// The answer to a malformed `X-Roll-Min-Seq`, in every region alike.
pub(crate) fn bad_min_seq() -> Response {
    let mut r = (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "error": "X-Roll-Min-Seq is one X-Roll-Seq an answer carried: digits only", "code": "bad_min_seq" }))).into_response();
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `router` as the home serves it with read regions: each successful write's (`writes`) answer
/// carries the beacon `seq` of the next beat after it (read once it has answered, so committed),
/// and each successful read's the `seq` the beacon is at, so a client that moves to a read region
/// never reads older than the last beat before it; a malformed `X-Roll-Min-Seq` is a 400 here as
/// in a read region. The home's own reads are always current, so a well-formed one is otherwise
/// ignored here.
pub fn stamp(router: Router, beacon: BeaconSeq, writes: Writes) -> Router {
    router.layer(axum::middleware::from_fn_with_state(Stamp { beacon, writes, last: Default::default() }, stamped))
}

/// How long a read's answer may carry the beacon's `seq` as last read rather than read anew: a
/// read's `seq` only has to be one the beacon reached before it answered, so an older one just
/// asks a read region for less. A write's is always read fresh (its beat must come after it).
const READ_SEQ_FOR: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Clone)]
struct Stamp {
    beacon: BeaconSeq,
    writes: Writes,
    /// The beacon's `seq` as last read, and when that read started.
    last: Arc<std::sync::Mutex<Option<(std::time::Instant, u64)>>>,
}

impl Stamp {
    /// The beacon's `seq`: read anew for a write, or a read past [`READ_SEQ_FOR`].
    async fn seq(&self, write: bool) -> Result<u64, String> {
        if !write
            && let Some((at, seq)) = *self.last.lock().unwrap_or_else(|e| e.into_inner())
            && at.elapsed() < READ_SEQ_FOR
        {
            return Ok(seq);
        }
        let (beacon, started) = (self.beacon.clone(), std::time::Instant::now());
        let seq = tokio::task::spawn_blocking(move || beacon()).await.map_err(|e| e.to_string()).and_then(|r| r)?;
        // Kept unless a read that started later is kept already (it read as new a beacon, or newer).
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|(at, _)| at <= started) {
            *last = Some((started, seq));
        }
        Ok(seq)
    }
}

async fn stamped(State(stamp): State<Stamp>, req: Request, next: Next) -> Response {
    if min_seq(req.headers()).is_err() {
        return bad_min_seq();
    }
    let write = (stamp.writes)(req.method(), req.uri().path());
    let mut answer = next.run(req).await;
    if !answer.status().is_success() {
        return answer;
    }
    // The handler has answered, so a write committed: the beat after the one read now commits
    // after it, so it is in every replica that has that beat.
    match stamp.seq(write).await {
        Ok(seq) => {
            answer.headers_mut().insert(SEQ_HEADER, HeaderValue::from(if write { seq + 1 } else { seq }));
        }
        Err(e) => tracing::warn!(error = %e, write, "reading the region beacon for an answer: it carries no X-Roll-Seq"),
    }
    answer
}
