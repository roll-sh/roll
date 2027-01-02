//! The HTTP API: Redis without a connection, for serverless and edge functions. Compatible with
//! Upstash's REST protocol, so `@upstash/redis` and similar SDKs work unchanged.
//!
//! - `POST /` with a JSON array (`["SET","k","v"]`) runs one command → `{"result": …}`.
//! - `GET|POST /set/k/v?EX=100` runs a command from the path; query params are appended
//!   (`EX 100`, a bare `?NX` → `NX`); a POST body is appended as the last argument (binary safe).
//! - `POST /pipeline` with `[[…],[…]]` → `[{"result": …}, {"error": …}]`, in order, not atomic.
//! - `POST /multi-exec` with `[[…],[…]]` runs them in a MULTI/EXEC transaction.
//! - `GET /subscribe/<channel>`, `/psubscribe/<pattern>`, `/monitor` stream Server-Sent Events.
//! - Auth: `Authorization: Bearer <token>` or `?_token=<token>`.
//! - `Upstash-Encoding: base64` base64-encodes strings in the response (binary data).
//! - `Upstash-Response-Format: resp2` returns raw RESP2 instead of JSON.
//!
//! Errors are `{"error": "ERR …"}` with status 400 (401 for bad tokens). A 500 says that what was written may be stored or not: the
//! database left its node before that was known.
//!
//! A request has at most 64 MB, and takes at most 256 MB of the node with the commands it becomes: about 235,000 small
//! ones like `["SET","a","1"]` at a time. A larger one is a 413, and one that finds no room in five seconds a 503 with
//! `Retry-After`; what a database's requests take at a time has the same bound.

use crate::database::Database;
use crate::directory::{AuthError, AuthRequest, Directory, NotOpened, Session};
use crate::exec::{Detached, Unsure};
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{RequestExt, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use budget::{Budget, Hold, Share, Who};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt;
use redis_engine::Reply;
use serde_json::{Value as Json, json};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::time::Instant;

/// What requests over HTTP take of a node, all of them and one database's: their bytes, and the commands they become.
const ROOM: Share = Share { node: 768 << 20, owner: 256 << 20, database: 256 << 20 };
/// So long one waits for that.
const WAITS: Duration = Duration::from_secs(5);
/// A body has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time, one that
/// only drips doesn't keep its place.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: usize = 32 << 10;

#[derive(Clone)]
pub struct HttpState {
    pub dir: Arc<dyn Directory>,
    /// Request bodies larger than this are rejected (413).
    pub max_body: usize,
    room: Arc<Budget>,
}

pub fn router(dir: Arc<dyn Directory>) -> Router {
    let state = HttpState { dir, max_body: 64 << 20, room: Budget::new(ROOM) };
    Router::new()
        .fallback(handle)
        .layer(axum::extract::DefaultBodyLimit::max(state.max_body))
        .with_state(state)
}

pub async fn serve_http(listener: TcpListener, dir: Arc<dyn Directory>) -> anyhow::Result<()> {
    axum::serve(listener, router(dir).into_make_service_with_connect_info::<SocketAddr>()).await?;
    Ok(())
}

/// Start the HTTP API on an ephemeral port (tests, embedding).
pub async fn start(dir: Arc<dyn Directory>) -> anyhow::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move { serve_http(listener, dir).await });
    Ok(addr)
}

struct Opts {
    base64: bool,
    resp2: bool,
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": msg.into() }))).into_response()
}

/// The request takes `n` bytes more, for its database.
async fn more(place: &mut Hold, n: usize) -> Result<(), Box<Response>> {
    if n == 0 {
        return Ok(());
    }
    if place.size() + n > ROOM.database {
        return Err(Box::new(error(StatusCode::PAYLOAD_TOO_LARGE, "ERR the request is too large: send its commands in parts, in several requests")));
    }
    let more = place.wait_more(n, Instant::now() + WAITS).await.map_err(|_| {
        let mut busy = error(StatusCode::SERVICE_UNAVAILABLE, "ERR too much is on its way at once, retry");
        busy.headers_mut().insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
        Box::new(busy)
    })?;
    place.join(more);
    Ok(())
}

/// A body's bytes, counted as they arrive.
async fn read(mut body: Body, place: &mut Hold) -> Result<Bytes, Box<Response>> {
    let (mut read, began) = (BytesMut::new(), Instant::now());
    loop {
        let until = began + ARRIVES + Duration::from_secs((read.len() / SLOWLY) as u64);
        let frame = tokio::time::timeout_at(until, body.frame()).await.map_err(|_| Box::new(error(StatusCode::REQUEST_TIMEOUT, "ERR the request took too long to arrive")))?;
        let Some(frame) = frame else { return Ok(read.freeze()) };
        let frame = frame.map_err(|_| Box::new(error(StatusCode::PAYLOAD_TOO_LARGE, "ERR the request is too large, or didn't arrive whole")))?;
        let Ok(data) = frame.into_data() else { continue };
        let all = read.len() + data.len();
        if all > place.size() {
            let room = all.next_power_of_two().max(4 << 10);
            more(place, room - place.size()).await?;
            read.reserve(room - read.len());
        }
        read.extend_from_slice(&data);
    }
}

/// Resolves once `db` closes here: it unloads, or moves away.
async fn closes(db: &Database) {
    loop {
        let mut kicked = std::pin::pin!(db.kicked.notified());
        kicked.as_mut().enable();
        if db.closed.load(Ordering::SeqCst) {
            return;
        }
        // (Its clients may only be asked to leave one by one: a request is over soon anyway.)
        kicked.await;
    }
}

async fn handle(State(st): State<HttpState>, ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request) -> Response {
    let (method, uri, headers) = (req.method().clone(), req.uri().clone(), req.headers().clone());
    if method == Method::OPTIONS {
        return cors(StatusCode::NO_CONTENT.into_response());
    }
    let query = parse_query(uri.query().unwrap_or(""));
    let token = token(&headers, &uri);
    let session = match authenticate(st.dir.as_ref(), token.as_deref()).await {
        Ok(s) => s,
        Err(r) => return cors(*r),
    };
    let path = uri.path();
    let segments: Vec<Bytes> = path.split('/').filter(|s| !s.is_empty()).map(|s| Bytes::from(percent_decode(s))).collect();
    let first = segments.first().map(|s| s.to_ascii_lowercase());
    // Its commands are JSON; another body is an argument as it is.
    let json = segments.is_empty() || matches!(first.as_deref(), Some(b"pipeline" | b"multi-exec")) && segments.len() == 1;
    let mut place = st.room.nothing(&Who::new(&session.db.id, &session.db.id));
    let taken = async {
        let body = read(req.with_limited_body().into_body(), &mut place).await?;
        // (The commands beside the JSON they're read from.)
        more(&mut place, if json { 2 * budget::json::takes(&body) } else { body.len() }).await?;
        Ok::<_, Box<Response>>(body)
    };
    // The session keeps the database here, and that doesn't wait for a body.
    let taken = tokio::select! {
        biased;
        () = closes(&session.db) => None,
        taken = taken => Some(taken),
    };
    let body = match taken {
        Some(Ok(b)) => b,
        Some(Err(r)) => return cors(*r),
        None => return moving(),
    };
    session.db.net_in.fetch_add(body.len() as u64, Ordering::Relaxed);
    let opts = Opts {
        base64: header_eq(&headers, "upstash-encoding", "base64"),
        resp2: header_eq(&headers, "upstash-response-format", "resp2"),
    };
    let addr = peer.to_string();
    let resp = match first.as_deref() {
        None if method == Method::POST => match parse_command(&body) {
            Ok(cmd) => {
                drop(body);
                single(&session, &addr, cmd, &opts, place).await
            }
            Err(e) => error(StatusCode::BAD_REQUEST, e),
        },
        None => error(StatusCode::BAD_REQUEST, "ERR send a command as a JSON array in the body, e.g. [\"PING\"]"),
        Some(b"pipeline") if segments.len() == 1 => match parse_commands(&body) {
            Ok(cmds) => {
                drop(body);
                pipeline(&session, &addr, cmds, &opts, place).await
            }
            Err(e) => error(StatusCode::BAD_REQUEST, e),
        },
        Some(b"multi-exec") if segments.len() == 1 => match parse_commands(&body) {
            Ok(cmds) => {
                drop(body);
                multi_exec(&session, &addr, cmds, &opts, place).await
            }
            Err(e) => error(StatusCode::BAD_REQUEST, e),
        },
        Some(b"subscribe" | b"psubscribe" | b"ssubscribe") if segments.len() >= 2 => {
            let mut cmd = segments.clone();
            cmd[0] = Bytes::from(first.unwrap());
            stream(&session, &addr, cmd).await
        }
        Some(b"monitor") if segments.len() == 1 => stream(&session, &addr, vec![Bytes::from_static(b"MONITOR")]).await,
        Some(_) => {
            let mut cmd = segments;
            for (k, v) in query.into_iter().filter(|(k, _)| k != b"_token") {
                cmd.push(Bytes::from(k));
                if let Some(v) = v {
                    cmd.push(Bytes::from(v));
                }
            }
            if method == Method::POST && !body.is_empty() {
                cmd.push(Bytes::copy_from_slice(&body));
            }
            drop(body);
            single(&session, &addr, cmd, &opts, place).await
        }
    };
    cors(resp)
}

fn cors(mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, "authorization, content-type, upstash-encoding, upstash-response-format".parse().unwrap());
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS".parse().unwrap());
    r
}

async fn authenticate(dir: &dyn Directory, token: Option<&str>) -> Result<Session, Box<Response>> {
    let unauthorized = || Box::new(error(StatusCode::UNAUTHORIZED, "Unauthorized"));
    match token {
        Some(t) => dir.authenticate(AuthRequest { user: None, password: t.as_bytes(), sni: None, client: None, command: b"auth", place: None }).await.map_err(|e| match e {
            // (Not the token's fault.)
            AuthError::Unavailable(_) => Box::new(error(StatusCode::SERVICE_UNAVAILABLE, e.to_string())),
            AuthError::Moved => {
                let mut r = error(StatusCode::SERVICE_UNAVAILABLE, e.to_string());
                r.extensions_mut().insert(NotOpened);
                Box::new(r)
            }
            AuthError::WrongPass | AuthError::Other(_) => unauthorized(),
        }),
        None => dir.anonymous().await.ok_or_else(unauthorized),
    }
}

/// Whether all that a request asks for by its path is to read: it may be sent again. By its method alone one can't say, as any command can
/// come as a GET.
pub fn only_reads(uri: &Uri) -> bool {
    let Some(name) = uri.path().split('/').find(|s| !s.is_empty()).map(|s| percent_decode(s).to_ascii_lowercase()) else { return false };
    matches!(&name[..], b"subscribe" | b"psubscribe" | b"ssubscribe" | b"monitor")
        || redis_engine::commands::lookup(&name).is_some_and(|c| c.flags & redis_engine::commands::READONLY != 0)
}

/// A request's token: `Authorization` (Bearer, or Basic's password) or `?_token=`.
pub fn token(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    bearer(headers).or_else(|| {
        let query = parse_query(uri.query().unwrap_or(""));
        query.into_iter().find(|(k, _)| k == b"_token").and_then(|(_, v)| v).map(|v| String::from_utf8_lossy(&v).into_owned())
    })
}

fn bearer(h: &HeaderMap) -> Option<String> {
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, rest) = v.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        return Some(rest.trim().to_string());
    }
    if scheme.eq_ignore_ascii_case("basic") {
        // `user:password`, the password is the token.
        let raw = B64.decode(rest.trim()).ok()?;
        let s = String::from_utf8(raw).ok()?;
        return Some(s.split_once(':').map_or(s.clone(), |(_, p)| p.to_string()));
    }
    None
}

fn header_eq(h: &HeaderMap, name: &str, want: &str) -> bool {
    h.get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case(want))
}

fn parse_query(q: &str) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), Some(percent_decode(v))),
            None => (percent_decode(p), None),
        })
        .collect()
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (hex(b[i + 1]), hex(b[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 3;
                    }
                    _ => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn json_arg(v: &Json) -> Result<Bytes, String> {
    Ok(match v {
        Json::String(s) => Bytes::copy_from_slice(s.as_bytes()),
        Json::Number(n) => Bytes::from(n.to_string()),
        Json::Bool(b) => Bytes::from_static(if *b { b"1" } else { b"0" }),
        _ => return Err("ERR command arguments must be strings, numbers or booleans".into()),
    })
}

fn json_command(v: &Json) -> Result<Vec<Bytes>, String> {
    let Json::Array(a) = v else { return Err("ERR a command must be a JSON array".into()) };
    if a.is_empty() {
        return Err("ERR empty command".into());
    }
    a.iter().map(json_arg).collect()
}

fn parse_command(body: &[u8]) -> Result<Vec<Bytes>, String> {
    let v: Json = serde_json::from_slice(body).map_err(|e| format!("ERR invalid JSON: {e}"))?;
    json_command(&v)
}

fn parse_commands(body: &[u8]) -> Result<Vec<Vec<Bytes>>, String> {
    let v: Json = serde_json::from_slice(body).map_err(|e| format!("ERR invalid JSON: {e}"))?;
    let Json::Array(a) = v else { return Err("ERR expected an array of commands".into()) };
    a.iter().map(json_command).collect()
}

/// RESP2 view of a reply as JSON (strings, integers, null, arrays).
pub fn to_json(r: &Reply, b64: bool) -> Json {
    let s = |b: &[u8]| -> Json {
        if b64 { Json::String(B64.encode(b)) } else { Json::String(String::from_utf8_lossy(b).into_owned()) }
    };
    match r {
        Reply::Ok => s(b"OK"),
        Reply::Status(x) => s(&redis_proto::unescape(x)),
        Reply::Error(e) => json!({ "error": shown(e) }),
        Reply::Int(i) => json!(i),
        Reply::Bulk(b) => s(b),
        Reply::Nil | Reply::NilArray => Json::Null,
        Reply::Array(a) | Reply::Set(a) | Reply::Push(a) | Reply::Seq(a) => Json::Array(a.iter().map(|x| to_json(x, b64)).collect()),
        Reply::Map(m) => Json::Array(m.iter().flat_map(|(k, v)| [to_json(k, b64), to_json(v, b64)]).collect()),
        Reply::Double(d) => s(redis_proto::fmt_double(*d).as_bytes()),
        Reply::Bool(b) => json!(*b as i64),
        Reply::BigNum(n) => s(n.as_bytes()),
        Reply::Verbatim(_, b) => s(b),
        Reply::Raw(b) => match redis_proto::decode(b) {
            Ok(Some((r, _))) => to_json(&r, b64),
            _ => Json::Null,
        },
    }
}

fn result_obj(r: &Reply, b64: bool) -> Json {
    match error_text(r) {
        Some(e) => json!({ "error": e }),
        None => json!({ "result": to_json(r, b64) }),
    }
}

/// An error or status text as JSON shows it: its bytes, read as UTF-8.
fn shown(e: &str) -> String {
    String::from_utf8_lossy(&redis_proto::unescape(e)).into_owned()
}

fn error_text(r: &Reply) -> Option<String> {
    match r {
        Reply::Error(e) => Some(shown(e)),
        Reply::Raw(b) if b.first() == Some(&b'-') => match redis_proto::decode(b) {
            Ok(Some((Reply::Error(e), _))) => Some(shown(&e)),
            _ => None,
        },
        _ => None,
    }
}

fn reply_response(session: &Session, status: StatusCode, body: Json) -> Response {
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    session.db.net_out.fetch_add(bytes.len() as u64, Ordering::Relaxed);
    (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

fn resp2_response(session: &Session, replies: &[Reply]) -> Response {
    let mut out = BytesMut::new();
    for r in replies {
        match r {
            Reply::Raw(b) => out.extend_from_slice(b),
            r => r.encode(2, &mut out),
        }
    }
    session.db.net_out.fetch_add(out.len() as u64, Ordering::Relaxed);
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/octet-stream")], out.freeze()).into_response()
}

/// The answer where a database is on its way to another node: nothing ran.
pub fn moving() -> Response {
    let mut r = error(StatusCode::SERVICE_UNAVAILABLE, "LOADING the database is moving, retry");
    r.headers_mut().insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    cors(r)
}

/// The answer where nobody knows whether what was asked for is stored. (Not one that clients send again by themselves.)
pub fn unknown() -> Response {
    cors(unsure(Unsure))
}

fn unsure(e: Unsure) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn single(session: &Session, addr: &str, cmd: Vec<Bytes>, opts: &Opts, place: Hold) -> Response {
    let mut d = Detached::new(session, addr);
    d.place = Some(place);
    let replies = match d.run(vec![cmd]).await {
        Ok(r) => r,
        Err(e) => return unsure(e),
    };
    if opts.resp2 {
        return resp2_response(session, &replies);
    }
    let r = &replies[0];
    match error_text(r) {
        Some(e) => reply_response(session, StatusCode::BAD_REQUEST, json!({ "error": e })),
        None => reply_response(session, StatusCode::OK, json!({ "result": to_json(r, opts.base64) })),
    }
}

async fn pipeline(session: &Session, addr: &str, cmds: Vec<Vec<Bytes>>, opts: &Opts, place: Hold) -> Response {
    let mut d = Detached::new(session, addr);
    d.place = Some(place);
    let replies = match d.run(cmds).await {
        Ok(r) => r,
        Err(e) => return unsure(e),
    };
    if opts.resp2 {
        return resp2_response(session, &replies);
    }
    reply_response(session, StatusCode::OK, Json::Array(replies.iter().map(|r| result_obj(r, opts.base64)).collect()))
}

async fn multi_exec(session: &Session, addr: &str, cmds: Vec<Vec<Bytes>>, opts: &Opts, place: Hold) -> Response {
    let mut d = Detached::new(session, addr);
    d.place = Some(place);
    let n = cmds.len();
    let mut all = Vec::with_capacity(n + 2);
    all.push(vec![Bytes::from_static(b"MULTI")]);
    all.extend(cmds);
    all.push(vec![Bytes::from_static(b"EXEC")]);
    let mut replies = match d.run(all).await {
        Ok(r) => r,
        Err(e) => return unsure(e),
    };
    let exec = replies.pop().unwrap_or(Reply::Nil);
    if let Some(e) = error_text(&exec) {
        // EXECABORT: report the queueing error that caused it.
        let cause = replies.iter().find_map(error_text).unwrap_or(e);
        return reply_response(session, StatusCode::BAD_REQUEST, json!({ "error": cause }));
    }
    if opts.resp2 {
        return resp2_response(session, std::slice::from_ref(&exec));
    }
    let items = match exec {
        Reply::Array(a) => a,
        _ => return reply_response(session, StatusCode::BAD_REQUEST, json!({ "error": "EXECABORT Transaction discarded" })),
    };
    reply_response(session, StatusCode::OK, Json::Array(items.iter().map(|r| result_obj(r, opts.base64)).collect()))
}

/// Server-Sent Events: `data: message,<channel>,<payload>` per message (Upstash's format).
async fn stream(session: &Session, addr: &str, cmd: Vec<Bytes>) -> Response {
    let mut d = Detached::new(session, addr);
    let replies = match d.run(vec![cmd]).await {
        Ok(r) => r,
        Err(e) => return unsure(e),
    };
    let mut first = Vec::new();
    for r in &replies {
        if let Some(e) = error_text(r) {
            return error(StatusCode::BAD_REQUEST, e);
        }
        match r {
            Reply::Seq(items) => first.extend(items.iter().map(sse_line)),
            Reply::Ok => first.push("OK".to_string()),
            r => first.push(sse_line(r)),
        }
    }
    let state = (d, first.into_iter());
    let s = futures::stream::unfold(state, |(mut d, mut pending)| async move {
        if let Some(line) = pending.next() {
            return Some((Ok::<_, Infallible>(Event::default().data(line)), (d, pending)));
        }
        let msg = d.recv_push().await?;
        let line = match redis_proto::decode(&msg) {
            Ok(Some((r, _))) => sse_line(&r),
            _ => String::from_utf8_lossy(&msg).into_owned(),
        };
        Some((Ok(Event::default().data(line)), (d, pending)))
    });
    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
}

fn sse_line(r: &Reply) -> String {
    match r {
        Reply::Array(a) | Reply::Push(a) => {
            a.iter().map(|x| match to_json(x, false) {
                Json::String(s) => s,
                j => j.to_string(),
            })
            .collect::<Vec<_>>()
            .join(",")
        }
        Reply::Status(s) => shown(s),
        r => match to_json(r, false) {
            Json::String(s) => s,
            j => j.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_only_reads_if_its_command_does() {
        for (path, reads) in [
            ("/get/k", true),
            ("/%47eT/k?_token=x", true),
            ("/subscribe/news", true),
            ("/incr/n", false),
            ("/getdel/k", false),
            ("/eval/return%201/0", false),
            ("/pipeline", false),
            ("/nothing", false),
            ("/", false),
        ] {
            assert_eq!(super::only_reads(&path.parse().unwrap()), reads, "{path}");
        }
    }
}
