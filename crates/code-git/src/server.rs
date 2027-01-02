//! git smart HTTP server: `/git/<repo>.git/info/refs`, `/git-upload-pack` and
//! `/git-receive-pack`. `<repo>` can contain slashes (`org/repo`) and `.git` is optional.
//!
//! - upload-pack speaks protocol v2 (`ls-refs`, `fetch` with shallow and filter support) when the
//!   client sends `Git-Protocol: version=2`, and v0 otherwise (for libgit2, JGit and old gits).
//! - receive-pack speaks v0 with report-status, side-band-64k, atomic, delete-refs and push
//!   options. Rejections carry their reason to the user's terminal, and `remote:` lines carry
//!   details.
//!
//! Packs are streamed as objects are read, in batches. Pushed packs are unpacked as
//! they arrive, never buffered whole.
//!
//! Every request charges one [`MemoryBudget`] shared by the server for what it holds (see
//! [`crate::budget`]): request bodies as they're read, a push's inflated objects as unpacking
//! produces them, a fetch's planned ids, the objects it has read and the entry being written. A
//! push that can't get memory reads the rest of its body without holding it and gets
//! `unpack <reason>` (git prints `remote unpack failed: …`). A fetch that can't get memory gets
//! `503` with `Retry-After` if its response hasn't started, and a side-band error otherwise.

use crate::backend::{
    Access, Counted, Credentials, FetchRequest, Filter, GitBackend, GitError, ReceiveOutcome, ReceiveRequest, RefList, RefStatus,
    RefUpdate,
};
use crate::budget::{BudgetError, CancelOnDrop, Charge, Lease, LeaseMeter, MemoryBudget};
use crate::object::{Object, ObjectId};
use crate::pack::{self, Limits, Meter};
use crate::places::{AHEAD, LOOKUPS, RECEIVES, Asked, Place, Places, Planned, Who, plans_of, sends_of};
use crate::cost::{Cost, Most};
use crate::planning::{Made, Planning, Unplanned, asked};
use crate::pktline::{self, BAND_DATA, BAND_ERROR, BAND_PROGRESS, Pkt, PktError, Reader};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bytes::{Buf, Bytes, BytesMut};
use futures::{FutureExt, StreamExt};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub limits: Limits,
    /// Largest upload-pack request (wants and haves), and largest list of ref updates in a push.
    pub max_request_bytes: u64,
    /// Sent as `agent=` in capability advertisements.
    pub agent: String,
    /// Memory every request together may hold: request bodies, unpacked pushes, objects being
    /// sent. Default 1 GiB.
    pub memory_budget_bytes: u64,
    /// Most one request may hold; more fails it at once. A request past a small allowance can
    /// only grow while the total stays under this, so the rest of the budget is kept for small
    /// requests. Default (`None`): three quarters of the budget.
    pub max_request_memory_bytes: Option<u64>,
    /// How long a request waits for memory before it fails as busy. Default 30 s.
    pub memory_wait: Duration,
    /// How long a read waits in line for a place before it's told to come back. Default 10 s.
    pub line_wait: Duration,
    /// How long a client may take nothing of its pack before it's given up, also while nobody waits for its place. Default half an hour: the
    /// system's send buffer holds some MB and has room again only when a third of them are gone, so a slow client that keeps reading seems
    /// to take nothing for many minutes.
    pub reader_wait: Duration,
    /// How long a client may take nothing of a list of refs. Default five minutes.
    pub takes_within: Duration,
    /// While others wait in line, a client that takes fewer bytes a second than this, for so long, or nothing for as long, gives its place
    /// to them. With room for everybody nobody is cut off for being slow. Default 8 KiB for two minutes.
    pub slowest: (u64, Duration),
    /// How long a push may send nothing at all, also while nobody waits for its place. Default five minutes. git begins to send once its
    /// pack is prepared (or a MiB of it) and then goes on as fast as it reads and compresses files, and what gets lost on the way is sent
    /// again within seconds, two minutes at most: a line that works, however slow, brings something long before that.
    pub silent: Duration,
    /// What planning one fetch may take.
    pub plans: Most,
    /// A budget to use instead of one built from the three fields above: to share one between
    /// routers, or to watch it.
    pub memory_budget: Option<MemoryBudget>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            limits: Limits::default(),
            max_request_bytes: REQUEST_BYTES,
            agent: concat!("roll-code/", env!("CARGO_PKG_VERSION")).into(),
            memory_budget_bytes: 1 << 30,
            max_request_memory_bytes: None,
            memory_wait: Duration::from_secs(30),
            line_wait: LINE_WAIT,
            reader_wait: Duration::from_secs(30 * 60),
            takes_within: TAKES_WITHIN,
            slowest: (8 << 10, Duration::from_secs(120)),
            silent: Duration::from_secs(5 * 60),
            plans: Most::default(),
            memory_budget: None,
        }
    }
}

impl ServerConfig {
    /// The budget the server charges.
    pub fn budget(&self) -> MemoryBudget {
        self.memory_budget.clone().unwrap_or_else(|| {
            let per_request = self.max_request_memory_bytes.unwrap_or(self.memory_budget_bytes / 4 * 3);
            MemoryBudget::new(self.memory_budget_bytes, per_request, self.memory_wait)
        })
    }
}

/// [`ServerConfig::line_wait`], for whoever lets a read wait before it comes here.
pub const LINE_WAIT: Duration = Duration::from_secs(10);

/// Commits a client says it has that count, in one request. git says 16,384 of them at once, and a tenth more in each round after that.
const HAVES: usize = 128 << 10;
/// Commits at which a shallow client's history ends: it names all of them each time.
const SHALLOWS: usize = 128 << 10;
/// Objects asked for in one request: a partial clone asks for every file that a checkout lacks at once.
const WANTS: usize = 512 << 10;
/// Commits looked up while others wait to start: a few round trips. For more a request has a place of its own.
const FEW_HAVES: usize = 1024;
/// [`ServerConfig::max_request_bytes`], unless it's set.
pub(crate) const REQUEST_BYTES: u64 = 64 << 20;

/// From so many prefixes on, `ls-refs` lists every ref, as git's own server does.
const PREFIXES: usize = 64 << 10;

struct Server {
    backend: Arc<dyn GitBackend>,
    packs: crate::pack_cache::Cache,
    planning: Planning,
    config: ServerConfig,
    budget: MemoryBudget,
}

/// The smart HTTP routes, under `/git/`.
pub fn router(backend: Arc<dyn GitBackend>, config: ServerConfig) -> Router {
    let budget = config.budget();
    Router::new().route("/git/{*path}", get(get_handler).post(post_handler)).with_state(Arc::new(Server { backend, config, budget, packs: crate::pack_cache::Cache::new(), planning: Planning::default() }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    InfoRefs,
    UploadPack,
    ReceivePack,
}

/// `org/repo.git/info/refs` → (`org/repo`, InfoRefs).
fn split_path(path: &str) -> Option<(String, Endpoint)> {
    let path = path.trim_start_matches('/');
    let (rest, ep) = if let Some(r) = path.strip_suffix("/info/refs") {
        (r, Endpoint::InfoRefs)
    } else if let Some(r) = path.strip_suffix("/git-upload-pack") {
        (r, Endpoint::UploadPack)
    } else {
        (path.strip_suffix("/git-receive-pack")?, Endpoint::ReceivePack)
    };
    let repo = rest.strip_suffix(".git").unwrap_or(rest).trim_end_matches('/');
    if repo.is_empty() || repo.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return None;
    }
    Some((repo.to_string(), ep))
}

/// Who's calling: the host's word for it ([`crate::backend::Vouched`]), else the request's own.
fn caller(ext: &axum::http::Extensions, headers: &HeaderMap) -> Option<Credentials> {
    match ext.get::<crate::backend::Vouched>() {
        Some(v) => Some(Credentials { username: v.0.clone(), password: String::new(), vouched: true }),
        None => credentials(headers),
    }
}

fn credentials(headers: &HeaderMap) -> Option<Credentials> {
    use base64::Engine;
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = v.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("basic") {
        let decoded = base64::engine::general_purpose::STANDARD.decode(value.trim()).ok()?;
        let s = String::from_utf8(decoded).ok()?;
        let (u, p) = s.split_once(':')?;
        Some(Credentials { username: u.into(), password: p.into(), vouched: false })
    } else if scheme.eq_ignore_ascii_case("bearer") {
        Some(Credentials { username: String::new(), password: value.trim().into(), vouched: false })
    } else {
        None
    }
}

fn wants_v2(headers: &HeaderMap) -> bool {
    headers
        .get_all("git-protocol")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(':'))
        .any(|p| p.trim() == "version=2")
}

fn error_response(e: GitError) -> Response {
    match e {
        GitError::NotFound(m) => (StatusCode::NOT_FOUND, format!("repository not found: {m}\n")).into_response(),
        GitError::Unauthorized => {
            let mut r = (StatusCode::UNAUTHORIZED, "authentication required\n").into_response();
            r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"roll code\""));
            r
        }
        GitError::Forbidden(m) => (StatusCode::FORBIDDEN, format!("{m}\n")).into_response(),
        GitError::Invalid(m) => (StatusCode::BAD_REQUEST, format!("{m}\n")).into_response(),
        GitError::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "3")], format!("{m}\n")).into_response(),
        GitError::Internal(e) => {
            tracing::error!(error = %e, "git request failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error\n").into_response()
        }
    }
}

/// No memory for a request whose response hasn't started.
fn memory_response(e: &BudgetError) -> Response {
    tracing::info!(error = %e, "git request refused: memory budget");
    match e {
        BudgetError::Busy => {
            let mut r = (StatusCode::SERVICE_UNAVAILABLE, format!("{e}\n")).into_response();
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
            r
        }
        BudgetError::TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, format!("{e}\n")).into_response(),
    }
}

fn git_response(content_type: &'static str, body: Body) -> Response {
    let mut r = Response::new(body);
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, max-age=0, must-revalidate"));
    r
}

/// A client that waits for its pack hears so much so often: git gives up on a server that sends less than `http.lowSpeedLimit` bytes a second for
/// `http.lowSpeedTime`, and people set 1,000.
const ALIVE_EVERY: Duration = Duration::from_secs(1);
const ALIVE_BYTES: usize = 1500;
/// An empty packet of the pack, as git's own server sends while it packs (`uploadpack.keepAlive`): every client knows it, and nobody is told of it.
const ALIVE: &[u8] = b"0005\x01";
/// An empty one of progress, for where lines of the protocol are still to come, in the same band as the pack. Some clients' libraries hand
/// each of these on.
const ALIVE_BEFORE: &[u8] = b"0005\x02";
/// Each time so many have gone by, who wants to see progress is told in words.
const SAYS_EVERY: u32 = 10;

/// How long a client may take nothing of an answer that was ready at once.
const TAKES_WITHIN: Duration = Duration::from_secs(300);

/// An answer that's ready. A large one counts for as long as the client hasn't taken it all, and is given up if it takes nothing for long.
async fn ready(answer: Bytes, lease: &Arc<Lease>, within: Duration) -> Result<Body, BudgetError> {
    const PIECE: usize = 64 << 10;
    if answer.len() <= PIECE {
        return Ok(Body::from(answer));
    }
    let charge = Charge::new(lease, answer.len() as u64).await?;
    let (tx, rx) = mpsc::channel::<Bytes>(1);
    let all = answer.len();
    tokio::spawn(async move {
        let (_charge, mut rest) = (charge, answer);
        while !rest.is_empty() {
            let piece = rest.split_to(rest.len().min(PIECE));
            if !matches!(tokio::time::timeout(within, tx.send(piece)).await, Ok(Ok(()))) {
                return;
            }
        }
    });
    // (Whoever is given up hears that this wasn't all.)
    Ok(Body::from_stream(futures::stream::unfold((rx, all), |(mut rx, left)| async move {
        match rx.recv().await {
            Some(piece) => Some((Ok(piece.clone()), (rx, left - piece.len()))),
            None if left == 0 => None,
            None => Some((Err(std::io::Error::from(std::io::ErrorKind::TimedOut)), (rx, 0))),
        }
    })))
}

async fn get_handler(
    State(s): State<Arc<Server>>,
    Path(path): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    ext: axum::http::Extensions,
    headers: HeaderMap,
) -> Response {
    let Some((repo, Endpoint::InfoRefs)) = split_path(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (access, upload) = match q.get("service").map(String::as_str) {
        Some("git-upload-pack") => (Access::Read, true),
        Some("git-receive-pack") => (Access::Write, false),
        _ => return (StatusCode::FORBIDDEN, "the dumb HTTP protocol is not supported\n").into_response(),
    };
    if let Err(e) = s.backend.authorize(&repo, caller(&ext, &headers).as_ref(), access).await {
        return error_response(e);
    }
    let mut b = BytesMut::new();
    pktline::write_line(&mut b, if upload { "# service=git-upload-pack" } else { "# service=git-receive-pack" });
    pktline::flush(&mut b);
    if upload && wants_v2(&headers) {
        pktline::write_line(&mut b, "version 2");
        pktline::write_line(&mut b, &format!("agent={}", s.config.agent));
        pktline::write_line(&mut b, "ls-refs=unborn");
        pktline::write_line(&mut b, "fetch=shallow filter sideband-all");
        pktline::write_line(&mut b, "server-option");
        pktline::write_line(&mut b, "object-format=sha1");
        pktline::flush(&mut b);
    } else {
        let refs = match s.backend.refs(&repo).await {
            Ok(r) => r,
            Err(e) => return error_response(e),
        };
        let mut caps = if upload {
            "thin-pack side-band-64k ofs-delta shallow no-progress include-tag allow-tip-sha1-in-want allow-reachable-sha1-in-want filter".to_string()
        } else {
            "report-status delete-refs side-band-64k quiet atomic ofs-delta push-options".to_string()
        };
        if let Some(h) = &refs.head {
            caps.push_str(&format!(" symref=HEAD:{h}"));
        }
        caps.push_str(&format!(" object-format=sha1 agent={}", s.config.agent));
        // (A push goes on without them: it only sends more.)
        let passed = if upload { Vec::new() } else { s.backend.passed(&repo).await.unwrap_or_default() };
        advertise_v0(&mut b, &refs, &passed, &caps, upload);
    }
    let ct = if upload { "application/x-git-upload-pack-advertisement" } else { "application/x-git-receive-pack-advertisement" };
    // (It may wait for memory: not with its place to start.)
    if let Some(asked) = ext.get::<Asked>() {
        asked.started();
    }
    match ready(b.freeze(), &Arc::new(s.budget.lease()), s.config.takes_within).await {
        Ok(body) => git_response(ct, body),
        Err(e) => memory_response(&e),
    }
}

fn advertise_v0(b: &mut BytesMut, refs: &RefList, passed: &[ObjectId], caps: &str, upload: bool) {
    let mut lines: Vec<(ObjectId, String)> = Vec::new();
    if upload && let Some(oid) = refs.head_oid() {
        lines.push((oid, "HEAD".into()));
    }
    let mut sorted: Vec<_> = refs.refs.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    for r in sorted {
        lines.push((r.oid, r.name.clone()));
        if upload && let Some(p) = r.peeled {
            lines.push((p, format!("{}^{{}}", r.name)));
        }
    }
    lines.extend(passed.iter().map(|id| (*id, ".have".into())));
    if lines.is_empty() {
        lines.push((ObjectId::ZERO, "capabilities^{}".into()));
    }
    for (i, (oid, name)) in lines.iter().enumerate() {
        let mut l = format!("{oid} {name}").into_bytes();
        if i == 0 {
            l.push(0);
            l.extend_from_slice(caps.as_bytes());
        }
        l.push(b'\n');
        pktline::write(b, &l);
    }
    pktline::flush(b);
}

enum BodyError {
    TooLarge(u64),
    BadGzip,
    /// The client went away or sent a broken body.
    Io,
    /// It stopped sending, or sends next to nothing while others wait.
    Slow,
    Memory(BudgetError),
}

impl BodyError {
    fn response(&self) -> Response {
        match self {
            BodyError::TooLarge(max) => (StatusCode::PAYLOAD_TOO_LARGE, format!("request larger than {max} bytes\n")).into_response(),
            BodyError::BadGzip => (StatusCode::BAD_REQUEST, "bad gzip body\n").into_response(),
            BodyError::Io => (StatusCode::BAD_REQUEST, "error reading the request body\n").into_response(),
            BodyError::Slow => (StatusCode::REQUEST_TIMEOUT, "the request stopped arriving, or arrives too slowly while others wait\n").into_response(),
            BodyError::Memory(e) => memory_response(e),
        }
    }
}

/// A request body, gunzipped if it says so, chunk by chunk as it arrives. At most `max` decoded
/// bytes are accepted.
struct BodyReader {
    stream: axum::body::BodyDataStream,
    gzip: Option<flate2::write::GzDecoder<Vec<u8>>>,
    /// Compressed bytes not yet inflated.
    compressed: Bytes,
    ended: bool,
    max: u64,
    total: u64,
    lease: Arc<Lease>,
    /// [`ServerConfig::silent`] and [`ServerConfig::slowest`].
    silent: Duration,
    slowest: (u64, Duration),
    /// What came since others could wait for the place it's read in, and how long it took.
    pace: Pace,
}

impl BodyReader {
    fn new(headers: &HeaderMap, body: Body, max: u64, lease: Arc<Lease>, config: &ServerConfig) -> Self {
        let gzip = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case("gzip") || v.eq_ignore_ascii_case("x-gzip"));
        BodyReader {
            stream: body.into_data_stream(),
            gzip: gzip.then(|| flate2::write::GzDecoder::new(Vec::new())),
            compressed: Bytes::new(),
            ended: false,
            max,
            total: 0,
            lease,
            silent: config.silent,
            slowest: config.slowest,
            pace: Pace::default(),
        }
    }

    /// What comes next from the client, while `wanted` says whether somebody waits for the place that it's read in.
    async fn arrives(&mut self, wanted: impl Fn() -> bool) -> Result<Option<Bytes>, BodyError> {
        const LOOK: Duration = Duration::from_secs(1);
        let (least, long) = self.slowest;
        let began = tokio::time::Instant::now();
        loop {
            let came = tokio::time::timeout(LOOK.min(self.silent), self.stream.next()).await;
            let waited = began.elapsed();
            match came {
                Ok(came) => {
                    let came = came.transpose().map_err(|_| BodyError::Io)?;
                    if self.pace.waited + waited >= long && !self.pace.is_slow(waited, least) {
                        self.pace = Pace::default();
                    }
                    self.pace.bytes += came.as_ref().map_or(0, |b| b.len() as u64);
                    self.pace.waited += waited;
                    return Ok(came);
                }
                Err(_) => {
                    // (Nothing at all for that long counts whatever came before: it may be gone.)
                    let slow = (waited >= long || self.pace.waited + waited >= long && self.pace.is_slow(waited, least)) && wanted();
                    if slow || waited >= self.silent {
                        tracing::info!(came = self.total, waited_s = waited.as_secs(), slow, "a client sent nothing, or next to nothing while others wait: given up");
                        return Err(BodyError::Slow);
                    }
                }
            }
        }
    }

    /// The next chunk, charged to the lease; `None` at the end.
    async fn next(&mut self) -> Result<Option<(Bytes, Charge)>, BodyError> {
        self.next_while(|| false).await
    }

    /// The same in a place that somebody else may have `wanted`.
    async fn next_while(&mut self, wanted: impl Fn() -> bool) -> Result<Option<(Bytes, Charge)>, BodyError> {
        let Some(b) = self.raw_while(wanted).await? else { return Ok(None) };
        let charge = Charge::new(&self.lease, b.len() as u64).await.map_err(BodyError::Memory)?;
        Ok(Some((b, charge)))
    }

    /// Reads the rest of the body and drops it as it comes, holding nothing.
    async fn discard(&mut self) -> Result<(), BodyError> {
        while self.next_raw().await?.is_some() {}
        Ok(())
    }

    /// The whole body (bounded by `max`), charged.
    async fn read_all(&mut self) -> Result<(Bytes, Charge), BodyError> {
        let Some((first, mut charge)) = self.next().await? else { return Ok((Bytes::new(), Charge::empty(&self.lease))) };
        let Some(mut b) = self.next_raw().await? else { return Ok((first, charge)) };
        // In one piece, however small the pieces are that it comes in; its room is charged before it's there.
        let mut whole = BytesMut::from(first);
        loop {
            let len = whole.len() + b.len();
            if len > whole.capacity() {
                let room = (len * 2).max(8 << 10);
                let more = Charge::new(&self.lease, room as u64).await.map_err(BodyError::Memory)?;
                let mut larger = BytesMut::with_capacity(room);
                larger.extend_from_slice(&whole);
                (whole, charge) = (larger, more);
            }
            whole.extend_from_slice(&b);
            match self.next_raw().await? {
                Some(next) => b = next,
                None => return Ok((whole.freeze(), charge)),
            }
        }
    }

    async fn next_raw(&mut self) -> Result<Option<Bytes>, BodyError> {
        self.raw_while(|| false).await
    }

    async fn raw_while(&mut self, wanted: impl Fn() -> bool) -> Result<Option<Bytes>, BodyError> {
        loop {
            if let Some(gz) = &mut self.gzip
                && !self.compressed.is_empty()
            {
                // 8 KiB of deflate inflates to at most about 8 MiB, which bounds a chunk.
                let n = self.compressed.len().min(8192);
                gz.write_all(&self.compressed[..n]).map_err(|_| BodyError::BadGzip)?;
                self.compressed.advance(n);
                let out = std::mem::take(gz.get_mut());
                if !out.is_empty() {
                    return self.count(out.into());
                }
                continue;
            }
            if self.ended {
                return Ok(None);
            }
            match self.arrives(&wanted).await? {
                Some(b) if self.gzip.is_some() => self.compressed = b,
                Some(b) => return self.count(b),
                None => {
                    self.ended = true;
                    let Some(gz) = &mut self.gzip else { return Ok(None) };
                    gz.try_finish().map_err(|_| BodyError::BadGzip)?;
                    let out = std::mem::take(gz.get_mut());
                    if !out.is_empty() {
                        return self.count(out.into());
                    }
                    return Ok(None);
                }
            }
        }
    }

    fn count(&mut self, b: Bytes) -> Result<Option<Bytes>, BodyError> {
        self.total += b.len() as u64;
        if self.total > self.max {
            return Err(BodyError::TooLarge(self.max));
        }
        Ok(Some(b))
    }
}

async fn post_handler(State(s): State<Arc<Server>>, Path(path): Path<String>, ext: axum::http::Extensions, headers: HeaderMap, body: Body) -> Response {
    let Some((repo, ep)) = split_path(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let creds = caller(&ext, &headers);
    match ep {
        Endpoint::InfoRefs => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        Endpoint::UploadPack => {
            if let Err(e) = s.backend.authorize(&repo, creds.as_ref(), Access::Read).await {
                return error_response(e);
            }
            let turn = Turn { asked: ext.get::<Asked>().cloned(), who: ext.get::<Who>().cloned().unwrap_or(Who::Unknown), until: tokio::time::Instant::now() + s.config.line_wait, planned: ext.get::<Planned>().cloned() };
            let lease = Arc::new(s.budget.lease());
            let (body, charge) = match BodyReader::new(&headers, body, s.config.max_request_bytes, lease.clone(), &s.config).read_all().await {
                Ok(b) => b,
                Err(e) => return e.response(),
            };
            let result = if wants_v2(&headers) { upload_v2(&s, repo, &body, &lease, turn).await } else { upload_v0(&s, repo, &body, &lease, turn).await };
            drop(charge);
            match result {
                Ok(body) => git_response("application/x-git-upload-pack-result", body),
                Err(UploadError::Protocol(m)) => {
                    let m: String = one_line(&m).chars().take(300).collect();
                    let mut b = BytesMut::new();
                    pktline::write_line(&mut b, &format!("ERR {m}"));
                    git_response("application/x-git-upload-pack-result", Body::from(b.freeze()))
                }
                Err(UploadError::Git(e)) => error_response(e),
                Err(UploadError::Memory(e)) => memory_response(&e),
                Err(UploadError::Busy) => busy_response(),
            }
        }
        Endpoint::ReceivePack => {
            let pusher = match s.backend.authorize(&repo, creds.as_ref(), Access::Write).await {
                Ok(p) => p,
                Err(e) => return error_response(e),
            };
            let who = ext.get::<Who>().cloned().unwrap_or(Who::Unknown);
            receive_pack(&s, &repo, &who, &headers, body, pusher, creds).await
        }
    }
}

/// Run synchronous database calls and pack CPU work on a blocking thread.
/// Keep I/O on the existing reactor. Dropping the caller cancels even a worker
/// waiting on a socket or a budget charge (aborting a blocking task cannot).
pub fn offload<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> tokio::sync::oneshot::Receiver<T> {
    let (mut send, receive) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                biased;
                _ = send.closed() => {}
                out = work => { let _ = send.send(out); }
            }
        })
    });
    receive
}

/// [`offload`] for a pack, on a thread of its own that gives way to everything else the process does: however much there is to read, unpack
/// and compute for clones and pushes, landings and pages go first. (It looks whether anybody still waits for it where the work gives way.)
pub fn aside<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> tokio::sync::oneshot::Receiver<T> {
    let (mut send, receive) = tokio::sync::oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    own_thread(move || {
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = send.closed() => {}
                out = work => { let _ = send.send(out); }
            }
        })
    });
    receive
}

/// `work` on a thread of its own that gives way to everything else the process does. Without a thread `work` is dropped, and whoever
/// waits for something of it hears that.
fn own_thread(work: impl FnOnce() + Send + 'static) {
    let run = move || {
        #[cfg(target_os = "linux")]
        // SAFETY: on Linux this sets the calling thread's own niceness, and touches no memory.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
        work()
    };
    if let Err(e) = std::thread::Builder::new().name("git pack".into()).stack_size(8 << 20).spawn(run) {
        tracing::error!(error = %e, "no thread for a git pack");
    }
}

pub fn busy_response() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, [(header::RETRY_AFTER, "5")], "git server busy, retry shortly\n").into_response()
}

/// Whose fetch it is, and how long it may wait in line.
struct Turn {
    asked: Option<Asked>,
    who: Who,
    until: tokio::time::Instant,
    planned: Option<Planned>,
}

impl Turn {
    /// What it does next takes longer than others should wait to start: it has a place among those who do the same.
    async fn moves_to(&self, places: &Places, most: usize, until: tokio::time::Instant) -> Result<Place, UploadError> {
        if let Some(asked) = &self.asked {
            asked.started();
        }
        places.enter(&self.who, most, until).await.ok_or(UploadError::Busy)
    }
}

enum UploadError {
    Busy,
    /// Sent to the client as an `ERR` packet.
    Protocol(String),
    Git(GitError),
    Memory(BudgetError),
}

impl From<GitError> for UploadError {
    fn from(e: GitError) -> Self {
        match e {
            GitError::Invalid(m) => UploadError::Protocol(m),
            e => UploadError::Git(e),
        }
    }
}

impl From<Unplanned> for UploadError {
    fn from(e: Unplanned) -> Self {
        match e {
            Unplanned::Busy => UploadError::Busy,
            Unplanned::Git(e) => match &*e {
                GitError::Invalid(m) => UploadError::Protocol(m.clone()),
                GitError::NotFound(m) => UploadError::Git(GitError::NotFound(m.clone())),
                GitError::Unavailable(m) => UploadError::Git(GitError::Unavailable(m.clone())),
                e => UploadError::Git(GitError::Internal(anyhow::anyhow!("{e:#}"))),
            },
        }
    }
}

impl From<pktline::PktError> for UploadError {
    fn from(e: pktline::PktError) -> Self {
        UploadError::Protocol(e.to_string())
    }
}

fn parse_oid(s: &[u8]) -> Result<ObjectId, UploadError> {
    ObjectId::from_hex(s).ok_or_else(|| UploadError::Protocol(format!("invalid object id {}", String::from_utf8_lossy(s))))
}

fn text(b: &[u8]) -> Result<&str, UploadError> {
    std::str::from_utf8(b).map_err(|_| UploadError::Protocol("invalid utf-8".into()))
}

#[derive(Default)]
struct FetchArgs {
    req: FetchRequest,
    /// Each object it names counts once. (Until it's all read, this and `req` take less than what they were sent in, which is counted.)
    named: [HashSet<ObjectId>; 3],
    /// What `req` takes, once it's read.
    held: Option<Charge>,
    done: bool,
    include_tag: bool,
    no_progress: bool,
    sideband: bool,
    deepen_requested: bool,
    sideband_all: bool,
}

/// One more object that a fetch names, unless it did before. `false`: there are `most` of them already.
fn name(ids: &mut Vec<ObjectId>, named: &mut HashSet<ObjectId>, id: ObjectId, most: usize) -> bool {
    if ids.len() >= most {
        return named.contains(&id);
    }
    if named.insert(id) {
        ids.push(id);
    }
    true
}

fn too_many(most: usize, what: &str) -> UploadError {
    UploadError::Protocol(format!("this fetch names more than {most} {what}"))
}

impl FetchArgs {
    fn section(&self, out: &mut BytesMut, line: &str) {
        if self.sideband_all {
            pktline::write_band(out, BAND_DATA, format!("{line}\n").as_bytes());
        } else {
            pktline::write_line(out, line);
        }
    }

    /// One fetch argument line (shared by v0 and v2). Returns false if unknown.
    fn arg(&mut self, line: &str) -> Result<bool, UploadError> {
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "want" => {
                if !name(&mut self.req.wants, &mut self.named[0], parse_oid(v.split(' ').next().unwrap_or("").as_bytes())?, WANTS) {
                    return Err(too_many(WANTS, "objects it wants: fetch fewer at a time"));
                }
            }
            // (Those past the limit are left out: the pack is larger then, and never wrong.)
            "have" => drop(name(&mut self.req.haves, &mut self.named[1], parse_oid(v.as_bytes())?, HAVES)),
            // (Never left out: it lacks what's before them.)
            "shallow" => {
                if !name(&mut self.req.client_shallow, &mut self.named[2], parse_oid(v.as_bytes())?, SHALLOWS) {
                    return Err(too_many(SHALLOWS, "commits at which its history ends: clone it again"));
                }
            }
            "deepen" => {
                let d: u32 = v.parse().map_err(|_| UploadError::Protocol(format!("invalid deepen {v}")))?;
                self.req.depth = Some(d.max(1));
                self.deepen_requested = true;
            }
            "deepen-since" | "deepen-not" => return Err(UploadError::Protocol(format!("{k} is not supported; use --depth"))),
            "deepen-relative" => self.req.deepen_relative = true,
            "filter" => {
                self.req.filter = Some(Filter::parse(v).ok_or_else(|| UploadError::Protocol(format!("unsupported filter {v}")))?)
            }
            "done" => self.done = true,
            "include-tag" => self.include_tag = true,
            "no-progress" => self.no_progress = true,
            "thin-pack" | "ofs-delta" | "wait-for-done" => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// All of it is read: what it names is counted for as long as it's needed.
    async fn read(&mut self, lease: &Arc<Lease>) -> Result<(), UploadError> {
        self.named = Default::default();
        let ids = [&self.req.wants, &self.req.haves, &self.req.client_shallow].iter().map(|ids| ids.capacity()).sum::<usize>();
        self.held = Some(Charge::new(lease, (ids * size_of::<ObjectId>()) as u64).await.map_err(UploadError::Memory)?);
        Ok(())
    }
}

async fn upload_v2(s: &Arc<Server>, repo: String, body: &[u8], lease: &Arc<Lease>, turn: Turn) -> Result<Body, UploadError> {
    let mut r = Reader::new(body);
    let command = match r.next_pkt()? {
        Some(p) => text(p.text().ok_or_else(|| UploadError::Protocol("expected a command".into()))?)?,
        None => return Ok(Body::empty()),
    };
    // Capabilities until delim or flush, then arguments until flush: each is read when its turn comes, and none is kept as text.
    let mut in_args = false;
    let mut next_arg = || loop {
        match r.next_pkt()? {
            None | Some(Pkt::Flush | Pkt::ResponseEnd) => return Ok::<_, UploadError>(None),
            Some(Pkt::Delim) => in_args = true,
            Some(p) if in_args => return p.text().map(text).transpose(),
            Some(_) => {}
        }
    };
    match command {
        "command=ls-refs" => {
            let mut asked = AskedRefs::default();
            while let Some(a) = next_arg()? {
                asked.arg(a);
            }
            let refs = s.backend.refs(&repo).await?;
            if let Some(place) = &turn.asked {
                place.started();
            }
            ready(ls_refs(&refs, &asked), lease, s.config.takes_within).await.map_err(UploadError::Memory)
        }
        "command=fetch" => {
            let mut f = FetchArgs { sideband: true, ..Default::default() };
            while let Some(a) = next_arg()? {
                if a == "sideband-all" {
                    f.sideband_all = true;
                } else if !f.arg(a)? {
                    return Err(UploadError::Protocol(format!("unexpected fetch argument {a}")));
                }
            }
            f.read(lease).await?;
            let mut out = BytesMut::new();
            if !f.done {
                let _place = match f.req.haves.len() > FEW_HAVES {
                    true => Some(turn.moves_to(&s.budget.gate().lookups, LOOKUPS.1, turn.until).await?),
                    false => None,
                };
                let mut known = s.backend.kinds(&repo, &f.req.haves).await?;
                let acks: Vec<ObjectId> = f.req.haves.iter().copied().filter(|h| known.remove(h).is_some()).collect();
                f.section(&mut out, "acknowledgments");
                if acks.is_empty() {
                    f.section(&mut out, "NAK");
                    pktline::flush(&mut out);
                    return Ok(Body::from(out.freeze()));
                }
                for a in &acks {
                    f.section(&mut out, &format!("ACK {a}"));
                }
                f.section(&mut out, "ready");
                pktline::delim(&mut out);
            }
            stream_pack(s.clone(), repo, out, f, true, lease.clone(), turn).await
        }
        other => Err(UploadError::Protocol(format!("unknown command {other}"))),
    }
}

/// What `ls-refs` asks for.
#[derive(Default)]
struct AskedRefs<'a> {
    symrefs: bool,
    peel: bool,
    unborn: bool,
    prefixes: Vec<&'a str>,
}

impl<'a> AskedRefs<'a> {
    fn arg(&mut self, line: &'a str) {
        match line {
            "symrefs" => self.symrefs = true,
            "peel" => self.peel = true,
            "unborn" => self.unborn = true,
            _ if self.prefixes.len() < PREFIXES => self.prefixes.extend(line.strip_prefix("ref-prefix ")),
            _ => {}
        }
    }

    /// Whether a ref is asked for, by its name: one lookup among the prefixes, however many there are.
    fn wanted(&self) -> impl Fn(&str) -> bool {
        let mut prefixes = if self.prefixes.len() < PREFIXES { self.prefixes.clone() } else { Vec::new() };
        prefixes.sort_unstable();
        // Of two where one begins with the other, the short one says it all. So a name has the last of them that isn't after it, or none.
        prefixes.dedup_by(|long, short| long.starts_with(*short));
        move |name| prefixes.is_empty() || prefixes[..prefixes.partition_point(|p| *p <= name)].last().is_some_and(|p| name.starts_with(p))
    }
}

fn ls_refs(refs: &RefList, asked: &AskedRefs<'_>) -> Bytes {
    let AskedRefs { symrefs, peel, unborn, .. } = *asked;
    let wanted = asked.wanted();
    let mut b = BytesMut::new();
    if wanted("HEAD")
        && let Some(target) = &refs.head
    {
        let sym = if symrefs { format!(" symref-target:{target}") } else { String::new() };
        match refs.get(target) {
            Some(r) => pktline::write_line(&mut b, &format!("{} HEAD{sym}", r.oid)),
            None if unborn => pktline::write_line(&mut b, &format!("unborn HEAD{sym}")),
            None => {}
        }
    }
    let mut sorted: Vec<_> = refs.refs.iter().filter(|r| wanted(&r.name)).collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    for r in sorted {
        let mut line = format!("{} {}", r.oid, r.name);
        if peel && let Some(p) = r.peeled {
            line.push_str(&format!(" peeled:{p}"));
        }
        pktline::write_line(&mut b, &line);
    }
    pktline::flush(&mut b);
    b.freeze()
}

/// Memory charged per planned object: its id in the plan, and in the `include-tag` set.
const PLANNED_OBJECT_BYTES: u64 = 64;

/// What is kept of a plan that is over, done or not: whether the same takes long when it's asked for again.
struct Kept {
    s: Arc<Server>,
    asked: u64,
    large: Arc<AtomicBool>,
    /// It was there already, as good as.
    quick: bool,
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.large.load(Ordering::Relaxed) {
            self.s.planning.took(self.asked, !self.quick);
        }
    }
}

/// Plans the pack, adds tags for `include-tag` and writes the shallow section. The plan is
/// charged to `lease`.
async fn plan(
    s: &Arc<Server>,
    repo: &str,
    f: &FetchArgs,
    out: &mut BytesMut,
    v2: bool,
    lease: &Arc<Lease>,
    who: &Who,
) -> Result<(Vec<ObjectId>, Charge), UploadError> {
    let came = tokio::time::Instant::now();
    let until = came + s.config.memory_wait;
    let asked = asked(repo, &f.req);
    // (Nobody asks for what's being planned already: it's waited for. If it can't be told now, planning it says why.)
    let long = s.planning.takes_long(asked) || !s.planning.is_under_way(repo, &f.req) && s.backend.takes_long(repo, &f.req).await.unwrap_or(false);
    let enter = || s.budget.gate().plans.enter_for(who, plans_of(who), until, long);
    let whole = f.req.haves.is_empty() && f.req.client_shallow.is_empty();
    let make = |place: Place| {
        let (s, repo, req) = (s.clone(), repo.to_string(), f.req.clone());
        async move {
            let cost = Cost::new(s.config.plans, s.budget.lease(), place, whole);
            let mut kept = Kept { s: s.clone(), asked, large: cost.large(), quick: false };
            if long {
                cost.is_long();
            }
            let made = async {
                let plan = s.backend.plan_fetch(&repo, &req, &cost).await?;
                let took = cost.took();
                kept.quick = took.time < Duration::from_secs(1);
                if took.time > Duration::from_secs(1) {
                    tracing::info!(repo, objects = plan.objects.len(), rows = took.rows, bytes = took.bytes, ms = took.time.as_millis() as u64, "planned a large fetch");
                }
                let bytes = (plan.objects.capacity() + plan.shallow.capacity() + plan.unshallow.capacity()) * size_of::<ObjectId>();
                Ok(Arc::new(Made { plan, _cost: cost.done(bytes as u64).await? }))
            };
            made.await.map_err(|e| Unplanned::Git(Arc::new(e)))
        }
        .boxed()
    };
    let made = s.planning.plan(repo, &f.req, who, enter, make).await.map_err(|e| match e {
        Unplanned::Busy if long => {
            tracing::info!(repo, waited_ms = came.elapsed().as_millis() as u64, "a large fetch found no place to be planned in");
            UploadError::Git(crate::cost::come_again(whole))
        }
        e => e.into(),
    })?;
    let plan = &made.plan;
    let charge = Charge::new(lease, plan.objects.len() as u64 * PLANNED_OBJECT_BYTES).await.map_err(UploadError::Memory)?;
    let mut objects = plan.objects.clone();
    if f.include_tag {
        let sent: HashSet<ObjectId> = objects.iter().copied().collect();
        let refs = s.backend.refs(repo).await?;
        for r in refs.refs {
            if r.name.starts_with("refs/tags/")
                && let Some(p) = r.peeled
                && sent.contains(&p)
                && !sent.contains(&r.oid)
            {
                objects.push(r.oid);
            }
        }
    }
    if f.deepen_requested || !f.req.client_shallow.is_empty() {
        if v2 {
            f.section(out, "shallow-info");
        }
        for id in &plan.shallow {
            f.section(out, &format!("shallow {id}"));
        }
        for id in &plan.unshallow {
            f.section(out, &format!("unshallow {id}"));
        }
        if v2 {
            pktline::delim(out);
        } else {
            pktline::flush(out);
        }
    }
    Ok((objects, charge))
}

async fn upload_v0(s: &Arc<Server>, repo: String, body: &[u8], lease: &Arc<Lease>, turn: Turn) -> Result<Body, UploadError> {
    let mut r = Reader::new(body);
    let mut f = FetchArgs::default();
    let mut first_want = true;
    // Whether the request goes past the wants block (haves, a flush, or `done`). A request with
    // only wants (the first one of a shallow fetch) gets only the shallow list back.
    let mut negotiating = false;
    let mut flushes = 0;
    while let Some(p) = r.next_pkt()? {
        if flushes > 0 {
            negotiating = true;
        }
        let Some(line) = p.text() else {
            flushes += 1;
            continue;
        };
        let line = text(line)?;
        if first_want && let Some(rest) = line.strip_prefix("want ") {
            first_want = false;
            let caps: Vec<&str> = rest.split(' ').skip(1).collect();
            f.sideband = caps.contains(&"side-band-64k");
            f.no_progress = caps.contains(&"no-progress");
            f.include_tag = caps.contains(&"include-tag");
        }
        if !f.arg(line)? {
            return Err(UploadError::Protocol(format!("unexpected line {line}")));
        }
    }
    if f.req.wants.is_empty() {
        return Ok(Body::empty());
    }
    f.read(lease).await?;
    let mut out = BytesMut::new();
    if !f.done {
        // Without multi_ack the client keeps sending haves until it says `done`; the plan then
        // uses all of them.
        if f.deepen_requested || !f.req.client_shallow.is_empty() {
            if let Some(asked) = &turn.asked {
                asked.started();
            }
            plan(s, &repo, &f, &mut out, false, lease, &turn.who).await?;
        }
        if negotiating {
            pktline::write_line(&mut out, "NAK");
        }
        return Ok(Body::from(out.freeze()));
    }
    stream_pack(s.clone(), repo, out, f, false, lease.clone(), turn).await
}

type Frame = Result<Bytes, std::io::Error>;

/// The way to the client: frames it hasn't taken yet wait in `rx`.
struct Out {
    tx: mpsc::Sender<Frame>,
    rx: Arc<Mutex<Option<mpsc::Receiver<Frame>>>>,
    wait: Duration,
    slowest: (u64, Duration),
    pace: Mutex<Pace>,
    place: Arc<Place>,
}

/// What a client took since it was waited for first (before that it only filled the way), and how long it was waited for. Time that roll
/// needed isn't its.
#[derive(Default)]
struct Pace {
    began: bool,
    bytes: u64,
    waited: Duration,
}

/// Gone when dropped: whoever sends hears of it.
struct Client(Arc<Mutex<Option<mpsc::Receiver<Frame>>>>);

impl Drop for Client {
    fn drop(&mut self) {
        let waiting = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(waiting);
    }
}

impl Out {
    /// `Err`: the client is gone or given up: it took nothing for too long, or next to nothing while others wait for its place. What waited
    /// for it is let go then.
    async fn send(&self, f: Frame) -> Result<(), ()> {
        const LOOK: Duration = Duration::from_secs(1);
        let (bytes, began) = (f.as_ref().map_or(0, |b| b.len() as u64), tokio::time::Instant::now());
        let mut sending = std::pin::pin!(self.tx.send(f));
        loop {
            let sent = tokio::time::timeout(LOOK.min(self.wait), &mut sending).await;
            let waited = began.elapsed();
            let (least, long) = self.slowest;
            let mut pace = self.pace.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(sent) = sent {
                if pace.waited + waited >= long && !pace.is_slow(waited, least) {
                    *pace = Pace { began: true, ..Pace::default() };
                }
                pace.began |= waited > Duration::from_millis(1);
                if pace.began {
                    pace.bytes += bytes;
                    pace.waited += waited;
                }
                return sent.map_err(drop);
            }
            // (Nothing at all for that long counts whatever it took before: it may be gone.)
            let slow = (waited >= long || pace.waited + waited >= long && pace.is_slow(waited, least)) && self.place.is_wanted();
            if slow || waited >= self.wait {
                tracing::info!(took = pace.bytes, waited_s = (pace.waited + waited).as_secs(), slow, "a client took nothing of its pack, or next to nothing while others wait: given up");
                let waiting = self.rx.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(waiting);
                return Err(());
            }
        }
    }
}

impl Pace {
    fn is_slow(&self, waiting: Duration, least: u64) -> bool {
        (self.bytes as f64) < least as f64 * (self.waited + waiting).as_secs_f64()
    }
}

/// Streams `prefix`, then the pack (in side-band packets, or raw), then an optional flush.
///
/// Objects are read in batches sized from the previous batch's average object size (about
/// `BATCH_BYTES`), each charged as soon as it's read and released object by object as entries
/// are written. A batch too large for one request's share is dropped and read again one object
/// at a time.
async fn stream_pack(
    s: Arc<Server>,
    repo: String,
    mut prefix: BytesMut,
    f: FetchArgs,
    v2: bool,
    lease: Arc<Lease>,
    turn: Turn,
) -> Result<Body, UploadError> {
    // It waits as a pack from here on, and others may ask. Whoever finds no place is told so before any pack bytes.
    let until = turn.asked.as_ref().map_or(turn.until, |a| a.until);
    if let Some(asked) = &turn.asked {
        asked.started();
    }
    // (Who has some of it already asks for little, as a rule.)
    let ahead = if f.req.haves.is_empty() { Duration::ZERO } else { AHEAD };
    let place = s.budget.gate().sends.enter_ahead(&turn.who, sends_of(&turn.who), until, ahead).await.ok_or(UploadError::Busy)?;
    const FIRST_BATCH: usize = 16;
    const MAX_BATCH: usize = 256;
    const BATCH_BYTES: u64 = 8 << 20;
    const CHUNK: usize = pktline::MAX_SIDEBAND_DATA;
    const FRAMES: usize = 8;
    let sideband = f.sideband;
    let progress = sideband && !f.no_progress;
    // Without sideband-all, shallow-info must precede the first multiplexed packet.
    let shallow = f.deepen_requested || !f.req.client_shallow.is_empty();
    let early = !shallow || f.sideband_all;
    let alive = if shallow && f.sideband_all { ALIVE_BEFORE } else { ALIVE };
    let (tx, rx) = mpsc::channel::<Frame>(FRAMES);
    let rx = Arc::new(Mutex::new(Some(rx)));
    let place = Arc::new(place);
    let out = Out { tx: tx.clone(), rx: rx.clone(), wait: s.config.reader_wait, slowest: s.config.slowest, pace: Mutex::default(), place: place.clone() };
    let frame = move |data: &[u8], band: u8| -> Bytes {
        if sideband {
            let mut b = BytesMut::with_capacity(data.len() + data.len() / pktline::MAX_SIDEBAND_DATA * 5 + 5);
            pktline::write_band(&mut b, band, data);
            b.freeze()
        } else {
            Bytes::copy_from_slice(data)
        }
    };
    // If the client goes away, the work stops wherever it is (waiting for memory or objects
    // included) and everything it holds is released.
    let gone = tx;
    let work = async move {
        let (tx, place, who) = (out, place, turn.who);
        let mut work = lease.work();
        let section = if v2 { "packfile" } else { "NAK" };
        if !shallow {
            f.section(&mut prefix, section);
        }
        if early {
            if progress {
                pktline::write_band(&mut prefix, BAND_PROGRESS, b"roll: enumerating objects\n");
            } else if f.sideband_all && shallow {
                prefix.extend_from_slice(ALIVE_BEFORE);
            }
            if tx.send(Ok(prefix.split().freeze())).await.is_err() {
                return;
            }
        }
        let started = std::time::Instant::now();
        let (mut objects, _planned) = match plan(&s, &repo, &f, &mut prefix, v2, &lease, &who).await {
            Ok(p) => p,
            Err(e) => {
                let message = match e {
                    UploadError::Busy => "git server busy".into(),
                    UploadError::Protocol(m) => m,
                    UploadError::Memory(e) => e.to_string(),
                    UploadError::Git(GitError::Unavailable(m)) => m,
                    UploadError::Git(e) => {
                        tracing::error!(error = %e, repo, "planning a fetch");
                        "error planning fetch".into()
                    }
                };
                let error = if early {
                    fail(sideband, &message)
                } else {
                    let mut b = BytesMut::new();
                    pktline::write_line(&mut b, &format!("ERR {message}"));
                    b.freeze()
                };
                let _ = tx.send(Ok(error)).await;
                return;
            }
        };
        let plan_ms = started.elapsed().as_millis() as u64;
        if let Some(Planned(planned)) = turn.planned {
            planned();
        }
        if shallow {
            f.section(&mut prefix, section);
            if tx.send(Ok(prefix.freeze())).await.is_err() {
                return;
            }
        }
        let refused = |e: BudgetError| {
            tracing::info!(error = %e, repo, "fetch stopped: memory budget");
            fail(sideband, &e.to_string())
        };
        // Frames in the channel and being written, and the frame being filled.
        let _frames = match Charge::new(&lease, ((FRAMES + 2) * (CHUNK + 64)) as u64).await {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(Ok(refused(e))).await;
                return;
            }
        };
        if progress {
            let msg = format!("roll: sending {} objects\n", objects.len());
            let _ = tx.send(Ok(frame(msg.as_bytes(), BAND_PROGRESS))).await;
        }
        let (mut w, header) = pack::Writer::new(objects.len() as u32);
        if tx.send(Ok(frame(&header, BAND_DATA))).await.is_err() { return; }
        let clone = f.req.haves.is_empty() || f.req.depth == Some(i32::MAX as u32);
        let planned = objects.len();
        if clone && planned >= 128 {
            match s.backend.stored_entries(&repo, &f.req, &mut objects, &lease).await {
                Ok(Some(mut entries)) => {
                    tracing::info!(planned, plan_ms, reused = planned - objects.len(), "serving stored git pack");
                    // S3 and gaps in a stale pack can yield many small pieces.
                    // Coalesce before hashing and framing for the HTTP stream.
                    let mut buf = BytesMut::with_capacity(CHUNK);
                    while let Some(part) = work.waits(entries.next()).await {
                        let data = match part {
                            Ok(data) => data,
                            Err(e) => {
                                tracing::warn!(error = %e, "stored git pack stream failed");
                                work.rest();
                                let _ = tx.send(Err(std::io::Error::other(e))).await;
                                return;
                            }
                        };
                        let mut rest = &data[..];
                        while !rest.is_empty() {
                            let n = rest.len().min(CHUNK - buf.len());
                            buf.extend_from_slice(&rest[..n]);
                            rest = &rest[n..];
                            if buf.len() == CHUNK {
                                work.on().await;
                                w.reuse(&buf);
                                if work.waits(tx.send(Ok(frame(&buf, BAND_DATA)))).await.is_err() { return; }
                                buf.clear();
                            }
                        }
                    }
                    if !buf.is_empty() {
                        w.reuse(&buf);
                        if work.waits(tx.send(Ok(frame(&buf, BAND_DATA)))).await.is_err() { return; }
                    }
                }
                Ok(None) => tracing::info!(planned, plan_ms, "no shared git pack matched"),
                Err(e) => tracing::warn!(planned, plan_ms, error = %e, "reading clone pack, using live objects"),
            }
        }
        work.rest();
        let (cached, mut fill) = if clone {
            s.packs.lookup(&repo, &mut objects).await
        } else {
            (None, None)
        };
        use tokio::io::AsyncReadExt;
        // A cold clone, a subset with missing delta bases, or an incremental
        // fetch. Keep the low-memory streaming path if packing is unavailable.
        let entries = cached.map(|file| file.take(u64::MAX));
        let mut compact = None;
        // Whole-plan delta search reads everything before it emits a single
        // entry. Leave large plans to the background builder. Even a small
        // plan can include huge blobs or slow reads, so bound that wait too.
        if (32..=4096).contains(&objects.len()) {
            let search = s.backend.compact_entries(&repo, &objects, &lease);
            match tokio::time::timeout(Duration::from_secs(2), search).await {
                Ok(Ok(Some(file))) => {
                    objects.clear();
                    compact = Some(file);
                }
                Ok(Ok(None)) => {}
                Err(_) => tracing::info!(objects = objects.len(), "packing live objects took over 2 s, using streaming writer"),
                Ok(Err(e)) => tracing::warn!(error = %e, "packing live objects, using streaming writer"),
            }
        }
        for mut file in entries.into_iter().chain(compact) {
            let mut buf = vec![0; CHUNK];
            loop {
                match work.waits(file.read(&mut buf)).await {
                    Ok(0) => break,
                    Ok(n) => {
                        work.on().await;
                        w.reuse(&buf[..n]);
                        if work.waits(tx.send(Ok(frame(&buf[..n], BAND_DATA)))).await.is_err() { return; }
                        if let Some(cache) = &mut fill && !work.waits(cache.append(&buf[..n])).await {
                            fill = None;
                        }
                    }
                    Err(e) => {
                        work.rest();
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                }
            }
        }
        work.rest();
        let mut buf = BytesMut::with_capacity(CHUNK);
        let mut next = 0;
        let mut batch_len = FIRST_BATCH;
        // Dropping the producer aborts the one speculative read and releases its charge.
        type Batch = Result<Vec<Option<Object>>, GitError>;
        let mut ahead: Option<tokio::sync::oneshot::Receiver<(Batch, Charge)>> = None;
        while next < objects.len() {
            let batch = &objects[next..(next + batch_len).min(objects.len())];
            work.rest();
            let result = if let Some(pending) = ahead.take()
                && let Ok((read, _reservation)) = pending.await
                && !matches!(&read, Ok(objects) if objects.is_empty())
            {
                read
            } else {
                s.backend.read_objects(&repo, batch, None).await
            };
            let read = match result {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!(error = %e, repo, "reading objects for a fetch");
                    let _ = tx.send(Ok(fail(sideband, "error reading objects"))).await;
                    return;
                }
            };
            let batch = &batch[..read.len()];
            let bytes: u64 = read.iter().flatten().map(|o| o.data.len() as u64).sum();
            let mut held = match work.waits(Charge::new(&lease, bytes)).await {
                Ok(c) => c,
                Err(BudgetError::TooLarge(_)) if batch.len() > 1 => {
                    drop(read);
                    batch_len = 1;
                    continue;
                }
                Err(e) => {
                    let _ = tx.send(Ok(refused(e))).await;
                    return;
                }
            };
            next += batch.len();
            batch_len = (BATCH_BYTES / (bytes / batch.len() as u64).max(1)).clamp(1, MAX_BATCH as u64) as usize;
            if next < objects.len() && batch_len > 1
                && let Some(reservation) = Charge::spare(&lease, BATCH_BYTES, bytes + 1024)
            {
                let ids = objects[next..(next + batch_len).min(objects.len())].to_vec();
                let backend = s.backend.clone();
                let repo = repo.clone();
                // A disconnected client can't free the place under a synchronous read.
                let reading = place.clone();
                ahead = Some(aside(async move {
                    let _place = reading;
                    (backend.read_objects(&repo, &ids, Some(BATCH_BYTES)).await, reservation)
                }));
            }
            let mut base: Option<Object> = None;
            let mut depth = 0;
            for (id, o) in batch.iter().zip(read) {
                let Some(o) = o else {
                    work.rest();
                    let _ = tx.send(Ok(fail(sideband, &format!("missing object {id}")))).await;
                    return;
                };
                let entry_charge = match work.waits(Charge::new(&lease, pack::entry_bound(o.data.len()) as u64)).await {
                    Ok(c) => c,
                    Err(e) => {
                        work.rest();
                        let _ = tx.send(Ok(refused(e))).await;
                        return;
                    }
                };
                work.on().await;
                let delta = base.take().and_then(|b| {
                    let entry = if depth < 16 { w.delta(&b, &o) } else { None };
                    held.release(b.data.len() as u64);
                    entry
                });
                let entry = match delta {
                    Some(entry) => { depth += 1; entry }
                    None => { depth = 0; w.entry(o.kind, &o.data) }
                };
                if o.kind == crate::Kind::Blob && o.data.len() <= 2 << 20 {
                    base = Some(o);
                } else {
                    held.release(o.data.len() as u64);
                    drop(o);
                }
                let mut e = &entry[..];
                while !e.is_empty() {
                    let take = (CHUNK - buf.len()).min(e.len());
                    buf.extend_from_slice(&e[..take]);
                    e = &e[take..];
                    if buf.len() == CHUNK {
                        if work.waits(tx.send(Ok(frame(&buf, BAND_DATA)))).await.is_err() {
                            return;
                        }
                        if let Some(cache) = &mut fill && !work.waits(cache.append(&buf)).await {
                            fill = None;
                        }
                        buf.clear();
                    }
                }
                drop(entry);
                drop(entry_charge);
            }
        }
        work.rest();
        if let Some(cache) = fill { cache.finish(&buf).await; }
        buf.extend_from_slice(&w.finish());
        let mut last = BytesMut::from(&frame(&buf, BAND_DATA)[..]);
        if sideband {
            pktline::flush(&mut last);
        }
        // (After its end nothing may come any more, so the channel closes right behind it.)
        drop(objects);
        let _ = tx.send(Ok(last.freeze())).await;
    };
    tokio::spawn(async move {
        tokio::select! {
            result = aside(work) => {
                if let Err(e) = result {
                    let _ = gone.send(Err(std::io::Error::other(e))).await;
                }
            }
            () = gone.closed() => {}
        }
    });
    // Keep an idle HTTP connection alive even for --quiet. Never interleave it with raw pack bytes or shallow-info.
    let keepalive = Bytes::from(alive.repeat(ALIVE_BYTES.div_ceil(alive.len())));
    let mut says = BytesMut::new();
    if progress {
        pktline::write_band(&mut says, BAND_PROGRESS, b"roll: preparing pack...\r");
    }
    says.extend_from_slice(&keepalive);
    let says = says.freeze();
    // (Locked only while it's looked at, so that a client that takes nothing can be given up.)
    let client = Client(rx);
    let next = move || {
        let rx = client.0.clone();
        std::future::poll_fn(move |cx| match rx.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            Some(rx) => rx.poll_recv(cx),
            None => std::task::Poll::Ready(Some(Err(std::io::ErrorKind::TimedOut.into()))),
        })
    };
    let alive = move |idle: u32| if idle.is_multiple_of(SAYS_EVERY) { says.clone() } else { keepalive.clone() };
    // The first piece is always waited for: it says what follows, and git reads that before it looks for packets of progress.
    let first = futures::stream::once(next());
    let rest = futures::stream::unfold((next, 0), move |(next, idle)| {
        let alive = alive.clone();
        async move {
            if !sideband {
                return next().await.map(|item| (item, (next, 0)));
            }
            match tokio::time::timeout(ALIVE_EVERY, next()).await {
                Ok(item) => item.map(|item| (item, (next, 0))),
                Err(_) => Some((Ok(alive(idle + 1)), (next, idle + 1))),
            }
        }
    });
    Ok(Body::from_stream(first.filter_map(std::future::ready).chain(rest)))
}

fn fail(sideband: bool, msg: &str) -> Bytes {
    let mut b = BytesMut::new();
    if sideband {
        pktline::write_band(&mut b, BAND_ERROR, format!("{msg}\n").as_bytes());
    }
    b.freeze()
}

/// git's ref name rules, roughly (`git check-ref-format`).
pub fn valid_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.ends_with('/')
        && !name.ends_with(".lock")
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains("//")
        && !name.split('/').any(|c| c.is_empty() || c.starts_with('.'))
        && name.bytes().all(|c| c > b' ' && c != 0x7f && !b"~^:?*[\\".contains(&c))
}

/// Longest name of a ref in a push: a report names each one, with a reason, in one packet.
const REF_NAME: usize = 4096;

/// Capabilities on a command line (after the NUL), if it has them.
fn command_caps(d: &[u8]) -> Option<Vec<String>> {
    let d = d.strip_suffix(b"\n").unwrap_or(d);
    let i = d.iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&d[i + 1..]).split(' ').map(str::to_string).collect())
}

/// Where a push's commands (and push options) end in `buf`, if all of them are there.
fn commands_end(buf: &[u8]) -> Result<Option<usize>, String> {
    let mut r = Reader::new(buf);
    let mut updates = false;
    let mut options = false;
    let mut in_options = false;
    loop {
        match r.next_pkt() {
            Ok(None) | Err(PktError::Truncated) => return Ok(None),
            Err(e) => return Err(e.to_string()),
            Ok(Some(Pkt::Flush)) => {
                if in_options || !(updates && options) {
                    return Ok(Some(buf.len() - r.rest().len()));
                }
                in_options = true;
            }
            Ok(Some(Pkt::Data(d))) if !in_options => {
                if let Some(caps) = command_caps(d) {
                    options = caps.iter().any(|c| c == "push-options");
                }
                updates |= !d.starts_with(b"shallow ");
            }
            Ok(Some(_)) if in_options => {}
            Ok(Some(_)) => return Err("unexpected packet".into()),
        }
    }
}

struct Commands {
    updates: Vec<RefUpdate>,
    caps: Vec<String>,
    options: Vec<String>,
}

fn parse_commands(buf: &[u8]) -> Result<Commands, GitError> {
    let mut r = Reader::new(buf);
    let mut updates = Vec::new();
    let mut caps: Vec<String> = Vec::new();
    let bad = |m: &str| GitError::Invalid(m.to_string());
    loop {
        match r.next_pkt().map_err(|e| bad(&e.to_string()))? {
            None | Some(Pkt::Flush) => break,
            Some(Pkt::Data(d)) => {
                if let Some(c) = command_caps(d) {
                    caps = c;
                }
                let d = d.strip_suffix(b"\n").unwrap_or(d);
                let line = &d[..d.iter().position(|&b| b == 0).unwrap_or(d.len())];
                if line.starts_with(b"shallow ") {
                    continue;
                }
                let line = std::str::from_utf8(line).map_err(|_| bad("invalid command"))?;
                let mut it = line.splitn(3, ' ');
                let (Some(old), Some(new), Some(name)) = (it.next(), it.next(), it.next()) else {
                    return Err(bad("invalid command"));
                };
                if name.len() > REF_NAME {
                    return Err(bad(&format!("a ref's name is at most {REF_NAME} bytes")));
                }
                updates.push(RefUpdate {
                    name: name.to_string(),
                    old: old.parse().map_err(|_| bad("invalid object id"))?,
                    new: new.parse().map_err(|_| bad("invalid object id"))?,
                });
            }
            Some(_) => return Err(bad("unexpected packet")),
        }
    }
    let mut options = Vec::new();
    if !updates.is_empty() && caps.iter().any(|c| c == "push-options") {
        loop {
            match r.next_pkt().map_err(|e| bad(&e.to_string()))? {
                None | Some(Pkt::Flush) => break,
                Some(p) => options.push(String::from_utf8_lossy(p.text().unwrap_or_default()).into_owned()),
            }
        }
    }
    Ok(Commands { updates, caps, options })
}

/// Unpacks a pushed pack from `chunks` as they arrive (on a thread that may wait for the client). Returns the
/// objects and the meter that still accounts for them; no chunks means no pack.
fn unpack<F>(mut chunks: mpsc::Receiver<(Bytes, Charge)>, limits: Limits, meter: Box<dyn Meter>, lookup: F) -> anyhow::Result<(Vec<Object>, Box<dyn Meter>)>
where
    F: FnMut(ObjectId) -> anyhow::Result<Option<Object>>,
{
    let mut meter = Some(meter);
    let mut parser = None;
    while let Some((chunk, charge)) = chunks.blocking_recv() {
        if chunk.is_empty() {
            continue;
        }
        let p = parser.get_or_insert_with(|| pack::Parser::new(limits, meter.take().expect("meter")));
        p.feed(&chunk)?;
        drop(charge);
    }
    match parser {
        None => Ok((Vec::new(), meter.expect("meter"))),
        Some(p) => pack::resolve_with(p.finish()?, lookup),
    }
}

/// A place to unpack a push in, for which it waits as long as for memory. (The line is short, and a push has no second try of its own: who
/// finds it full asks again.)
async fn place_to_unpack(s: &Server, who: &Who) -> Option<Place> {
    const AGAIN: Duration = Duration::from_millis(100);
    let (places, until) = (&s.budget.gate().receives, tokio::time::Instant::now() + s.config.memory_wait);
    loop {
        let place = places.enter(who, RECEIVES.1, until).await;
        if place.is_some() || places.is_closed() || tokio::time::Instant::now() + AGAIN >= until {
            return place;
        }
        tokio::time::sleep(AGAIN).await;
    }
}

type Unpacked = anyhow::Result<(Vec<Object>, Box<dyn Meter>)>;

/// A pack that is unpacked as it arrives. It ends, and gives its place back, when this is dropped or it's all there.
struct Unpacking {
    tx: mpsc::Sender<(Bytes, Charge)>,
    /// Its thread has it.
    place: std::sync::Weak<Place>,
    out: tokio::sync::oneshot::Receiver<Unpacked>,
}

impl Unpacking {
    fn begin(s: &Server, repo: &str, lease: &Arc<Lease>, place: Place) -> Unpacking {
        let (tx, rx) = mpsc::channel(4);
        let (send, out) = tokio::sync::oneshot::channel();
        let handle = tokio::runtime::Handle::current();
        let meter = Box::new(LeaseMeter::new(lease.clone(), handle.clone()));
        let (backend, repo, limits, place) = (s.backend.clone(), repo.to_string(), s.config.limits, Arc::new(place));
        let held = Arc::downgrade(&place);
        own_thread(move || {
            let unpacked = unpack(rx, limits, meter, |id| handle.block_on(backend.read_object(&repo, &id)).map_err(anyhow::Error::from));
            drop(place);
            let _ = send.send(unpacked);
        });
        Unpacking { tx, place: held, out }
    }

    fn is_wanted(&self) -> bool {
        self.place.upgrade().is_some_and(|p| p.is_wanted())
    }

    /// That was all of the pack.
    fn ends(self) -> tokio::sync::oneshot::Receiver<Unpacked> {
        self.out
    }
}

async fn receive_pack(s: &Arc<Server>, repo: &str, who: &Who, headers: &HeaderMap, body: Body, pusher: Option<String>, credentials: Option<Credentials>) -> Response {
    let lease = Arc::new(s.budget.lease());
    // If this request is dropped (the client went away), unpacking stops waiting for memory.
    let _cancel = CancelOnDrop(lease.clone());
    let mut body = BodyReader::new(headers, body, s.config.limits.max_pack_bytes + (1 << 20), lease.clone(), &s.config);

    // The commands come first; the pack follows them. Without memory for them, up to
    // `UNCHARGED_COMMANDS` are still read, so git gets a report saying why (it doesn't show the
    // body of a failed POST); past that the push gets a 503.
    const UNCHARGED_COMMANDS: usize = 64 << 10;
    let mut head = BytesMut::new();
    let mut head_charge = Charge::empty(&lease);
    let mut refused: Option<BudgetError> = None;
    let end = loop {
        match commands_end(&head) {
            Ok(Some(end)) => break end,
            Ok(None) => {}
            Err(m) => return error_response(GitError::Invalid(m)),
        }
        if head.len() as u64 > s.config.max_request_bytes {
            return (StatusCode::PAYLOAD_TOO_LARGE, format!("ref updates larger than {} bytes\n", s.config.max_request_bytes)).into_response();
        }
        if let Some(e) = &refused
            && head.len() > UNCHARGED_COMMANDS
        {
            return memory_response(e);
        }
        let chunk = match body.next_raw().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break head.len(),
            Err(e) => return e.response(),
        };
        if refused.is_none() {
            match Charge::new(&lease, chunk.len() as u64).await {
                Ok(c) => head_charge.absorb(c),
                Err(e) => refused = Some(e),
            }
        }
        head.extend_from_slice(&chunk);
    };
    let Commands { mut updates, caps, options } = match parse_commands(&head[..end]) {
        Ok(c) => c,
        Err(e) => return error_response(e),
    };
    if updates.is_empty() {
        // e.g. git's probe request before a large chunked push; nothing may follow it.
        drop(head_charge);
        return match body.discard().await {
            Ok(()) => git_response("application/x-git-receive-pack-result", Body::empty()),
            Err(e) => e.response(),
        };
    }
    let has = |c: &str| caps.iter().any(|x| x == c);
    let sideband = has("side-band-64k");
    let atomic = has("atomic");
    let first = head.split_off(end).freeze();
    drop(head);

    // The pack is unpacked as it arrives, on a thread of its own and in a place, as packs for clones are made. Who finds none hears that
    // from git.
    let mut next = refused.is_none().then_some((first, head_charge));
    let mut refused = refused.map(|e| e.to_string());
    let mut job = None;
    while refused.is_none() {
        let item = match next.take() {
            Some(item) => item,
            None => match body.next_while(|| job.as_ref().is_some_and(Unpacking::is_wanted)).await {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(BodyError::Memory(e)) => {
                    refused = Some(e.to_string());
                    break;
                }
                // (What is unpacked ends with this function.)
                Err(e) => return e.response(),
            },
        };
        // (Nothing of a pack yet, or there is none: what only deletes refs needs no place.)
        if item.0.is_empty() {
            continue;
        }
        if job.is_none() {
            let Some(place) = place_to_unpack(s, who).await else {
                refused = Some("the git server is busy (too many pushes at once); try again in a moment".into());
                break;
            };
            job = Some(Unpacking::begin(s, repo, &lease, place));
        }
        if job.as_ref().expect("just begun").tx.send(item).await.is_err() {
            break; // unpacking failed
        }
    }
    drop(next);
    let unpacked = job.map(Unpacking::ends);
    // Read and drop whatever unpacking didn't take, so git reads the report rather than a
    // connection closed under it.
    if let Err(e) = body.discard().await {
        return e.response();
    }
    let unpacked = match unpacked {
        Some(unpacked) => unpacked.await.unwrap_or_else(|_| Err(anyhow::anyhow!("unpacking failed"))),
        None => Ok((Vec::new(), Box::new(LeaseMeter::new(lease.clone(), tokio::runtime::Handle::current())) as Box<dyn Meter>)),
    };
    // The objects are accounted for until the backend is done with them.
    let (unpack, objects, counted) = match (refused, unpacked) {
        (Some(e), _) => (Err(e), Vec::new(), Counted::default()),
        (None, Ok((objects, meter))) => (Ok(()), objects, Counted::by(meter)),
        (None, Err(e)) => (Err(e.to_string()), Vec::new(), Counted::default()),
    };

    let mut outcome = ReceiveOutcome::default();
    let mut invalid = Vec::new();
    updates.retain(|u| {
        let ok = valid_ref_name(&u.name) && !(u.old.is_zero() && u.new.is_zero());
        if !ok {
            invalid.push(RefStatus { name: u.name.clone(), result: Err("invalid ref name".into()) });
        }
        ok
    });

    let statuses: Vec<RefStatus> = if let Err(e) = &unpack {
        tracing::info!(repo, error = %e, "push rejected: unpack failed");
        updates.iter().map(|u| RefStatus { name: u.name.clone(), result: Err("unpacker error".into()) }).collect()
    } else if atomic && !invalid.is_empty() {
        updates.iter().map(|u| RefStatus { name: u.name.clone(), result: Err("atomic push failed".into()) }).collect()
    } else if updates.is_empty() {
        Vec::new()
    } else {
        let names: Vec<String> = updates.iter().map(|u| u.name.clone()).collect();
        match s.backend.receive(repo, ReceiveRequest { updates, objects, counted, atomic, options, pusher, credentials }).await {
            Ok(o) => {
                outcome.messages = o.messages;
                let mut by_name: HashMap<String, Result<(), String>> = o.refs.into_iter().map(|r| (r.name, r.result)).collect();
                names
                    .into_iter()
                    .map(|n| {
                        let result = by_name.remove(&n).unwrap_or_else(|| Err("no status from server".into()));
                        RefStatus { name: n, result }
                    })
                    .collect()
            }
            Err(GitError::Internal(e)) => {
                tracing::error!(repo, error = %e, "push failed");
                names.into_iter().map(|n| RefStatus { name: n, result: Err("internal error".into()) }).collect()
            }
            Err(e) => names.into_iter().map(|n| RefStatus { name: n, result: Err(e.to_string()) }).collect(),
        }
    };
    outcome.refs = invalid.into_iter().chain(statuses).collect();

    let mut report = BytesMut::new();
    match &unpack {
        Ok(()) => pktline::write_line(&mut report, "unpack ok"),
        Err(e) => pktline::write_line(&mut report, &format!("unpack {}", one_line(e))),
    }
    for st in &outcome.refs {
        match &st.result {
            Ok(()) => pktline::write_line(&mut report, &format!("ok {}", st.name)),
            Err(reason) => pktline::write_line(&mut report, &format!("ng {} {}", st.name, one_line(reason))),
        }
    }
    pktline::flush(&mut report);
    if !sideband {
        return git_response("application/x-git-receive-pack-result", Body::from(report.freeze()));
    }
    let mut out = BytesMut::new();
    for m in &outcome.messages {
        for line in m.lines() {
            pktline::write_band(&mut out, BAND_PROGRESS, format!("{line}\n").as_bytes());
        }
    }
    pktline::write_band(&mut out, BAND_DATA, &report);
    pktline::flush(&mut out);
    git_response("application/x-git-receive-pack-result", Body::from(out.freeze()))
}

fn one_line(s: &str) -> String {
    let s: String = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; ");
    s.chars().take(1000).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        assert!(matches!(split_path("org/repo.git/info/refs"), Some((r, Endpoint::InfoRefs)) if r == "org/repo"));
        assert!(matches!(split_path("repo/git-upload-pack"), Some((r, Endpoint::UploadPack)) if r == "repo"));
        assert!(matches!(split_path("a.git/git-receive-pack"), Some((r, Endpoint::ReceivePack)) if r == "a"));
        assert!(split_path("../x.git/info/refs").is_none());
        assert!(split_path(".git/info/refs").is_none());
        assert!(split_path("x.git/objects/info/packs").is_none());
    }

    #[test]
    fn asked_refs() {
        let wanted = |prefixes: &[&str], name: &str| {
            let mut asked = AskedRefs::default();
            prefixes.iter().for_each(|p| asked.arg(&format!("ref-prefix {p}").leak()[..]));
            asked.wanted()(name)
        };
        let some = ["refs/tags/v1", "refs/heads/", "refs/heads/a", "HEAD", "refs/tags/v1.0", "refs/heads/"];
        for (name, is) in [("refs/heads/main", true), ("refs/heads/a", true), ("refs/tags/v1", true), ("refs/tags/v10", true), ("HEAD", true), ("refs/tags/v0", false), ("refs/tags/v2", false), ("refs/head", false), ("A", false)] {
            assert_eq!(wanted(&some, name), is, "{name}");
        }
        assert!(wanted(&[], "any") && wanted(&[""], "any"));
        assert!(!wanted(&["x"; PREFIXES - 1], "any") && wanted(&["x"; PREFIXES], "any"));
    }

    #[test]
    fn ref_names() {
        assert!(valid_ref_name("refs/heads/main"));
        assert!(valid_ref_name("refs/heads/feature/x-1"));
        assert!(!valid_ref_name("HEAD"));
        assert!(!valid_ref_name("refs/heads/a..b"));
        assert!(!valid_ref_name("refs/heads/x.lock"));
        assert!(!valid_ref_name("refs/heads/a b"));
        assert!(!valid_ref_name("refs/heads/.hidden"));
        assert!(!valid_ref_name("refs/heads/"));
        let create = |name: &str| {
            let mut b = BytesMut::new();
            pktline::write_line(&mut b, &format!("{} {} {name}", "0".repeat(40), "1".repeat(40)));
            parse_commands(&b).is_ok()
        };
        assert!(create(&format!("refs/heads/{}", "a".repeat(REF_NAME - 11))) && !create(&format!("refs/heads/{}", "a".repeat(REF_NAME - 10))));
    }

    #[test]
    fn commands_end_waits_for_the_whole_section() {
        let zero = ObjectId::ZERO;
        let line = |caps: &str| {
            let l = format!("{zero} {} refs/heads/main\0{caps}\n", "1".repeat(40));
            format!("{:04x}{l}", l.len() + 4)
        };
        let plain = line("report-status") + "0000PACK";
        assert_eq!(commands_end(plain.as_bytes()), Ok(Some(plain.len() - 4)));
        assert_eq!(commands_end(&plain.as_bytes()[..20]), Ok(None));
        // With push options, a second section follows.
        let opts = line("report-status push-options") + "0000";
        assert_eq!(commands_end(opts.as_bytes()), Ok(None));
        let opts = opts + "000bci.skip0000PACK";
        assert_eq!(commands_end(opts.as_bytes()), Ok(Some(opts.len() - 4)));
        // A probe has no commands and no options.
        assert_eq!(commands_end(b"0000"), Ok(Some(4)));
        assert!(commands_end(b"zzzz").is_err());
    }
}
