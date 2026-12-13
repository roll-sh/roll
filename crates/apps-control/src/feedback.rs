//! The preview feedback button (roll previews' "Feedback on the preview page", docs/previews.md)
//! on a preview environment of roll apps: when roll previews asked for it (`feedback` on the
//! environment) and the visitor came in through roll (the environment's access cookie), a page
//! the app serves gets `<script src="/__roll/feedback.js" defer>` before `</body>`, and that
//! script is served from the preview's own host. It holds no credential: it opens roll's
//! dashboard, where the signed-in person posts the note on the change. The script is roll
//! previews' own (`roll-previews/src/feedback.js`: what went wrong on the page and what the
//! reviewer did go with a note), without what only previews' proxy serves (share links' guests,
//! a reviewer's flags); the tagger is a copy of previews' `runtime.rs` `Tagger`. A team
//! visitor's note carries a session replay where roll previews keeps them ([`recording`]), and
//! a roll person's session is kept without a note where the project keeps sessions ([`session`]).

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;

pub const PATH: &str = "/__roll/feedback.js";
/// What's been said about a page (`?path=`), for the button's list.
pub const NOTES: &str = "/__roll/feedback.json";
/// Where a share link's guest posts a note (roll previews' `GUEST_NOTE_PATH`).
pub const GUEST_NOTE: &str = "/__roll/notes";
/// The biggest note a guest posts.
const GUEST_NOTE_MAX: usize = 64 << 10;
/// The most a list holds.
const MAX_NOTES: usize = 200;
/// Where a team visitor's page sends its session replay with a note (roll previews'
/// `RECORDING_PATH`).
pub const RECORDING: &str = "/__roll/recording";
/// Where a team visitor's page sends its session when something went wrong on it (roll
/// previews' `SESSION_PATH`).
pub const SESSION: &str = "/__roll/session";
/// The biggest replay a page sends: roll previews' `recording::MAX` (rolld asserts they agree).
pub const RECORDING_MAX: usize = 2 << 20;
/// How many of a preview's latest answers to its session-keeping visitors this node keeps (roll
/// previews' `REQUESTS_KEPT`, a preview's on one node; rolld asserts they agree).
pub const REQUESTS_KEPT: usize = 200;
/// How far back a session's upload reads them (roll previews' `NOTE_REQUESTS_MS`; rolld asserts
/// they agree): older ones are never read, so they go.
pub const REQUEST_LINES_MS: i64 = 120_000;
/// The most `pv-` environments whose lines one node holds at once: past it, those with nothing
/// newer than [`REQUEST_LINES_MS`] go.
const REQUEST_LOG_ENVS: usize = 1024;
const TAG: &[u8] = b"<script src=\"/__roll/feedback.js\" defer></script>";
const SCRIPT: &str = include_str!("../../roll-previews/src/feedback.js");
/// roll previews' session recorder, put into the script as previews' `feedback_script` does.
const RECORDER: &str = include_str!("../../roll-previews/src/recorder.js");

/// Adds the tag to a page as it streams: before the first `</body>` (matched across chunks, in
/// any case), or at the end of a page without one. Memory stays one chunk.
struct Tagger {
    tag: Bytes,
    /// Put before this tag (any case).
    close: &'static [u8],
    /// A page without it gets the tag at its end anyway (`</body>`), or not at all (`</head>`).
    at_end: bool,
    held: Vec<u8>,
    done: bool,
}

impl Tagger {
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.done {
            return chunk.to_vec();
        }
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(chunk);
        if let Some(at) = buf.windows(self.close.len()).position(|w| w.eq_ignore_ascii_case(self.close)) {
            self.done = true;
            buf.splice(at..at, self.tag.iter().copied());
            return buf;
        }
        let keep = (self.close.len() - 1).min(buf.len());
        self.held = buf.split_off(buf.len() - keep);
        buf
    }

    fn finish(&mut self) -> Vec<u8> {
        let mut rest = std::mem::take(&mut self.held);
        if !self.done {
            self.done = true;
            if self.at_end {
                rest.extend_from_slice(&self.tag);
            }
        }
        rest
    }
}

/// A page with the button added as it streams; anything that isn't an uncompressed 200 HTML page
/// passes as it came.
pub fn add(resp: Response) -> Response {
    tag(resp, TAG, true)
}

/// A page with `tag` added as it streams, before `</body>` (roll's own scripts: the feedback
/// button, Web Vitals); anything that isn't an uncompressed 200 HTML page passes as it came.
/// `personal`: the page is this visitor's now (no shared cache keeps it); otherwise every visitor
/// gets the same bytes, so its caching stays the app's (its ETag made weak: the bytes changed).
pub fn tag(resp: Response, tag: &'static [u8], personal: bool) -> Response {
    inject(resp, Bytes::from_static(tag), b"</body>", true, personal)
}

/// An environment's own snippets ([`crate::model::Snippet`]): `head` before `</head>` (a page
/// without one gets none), `body` before `</body>`; every visitor gets the same bytes.
pub fn snippets(resp: Response, head: &Bytes, body: &Bytes) -> Response {
    let resp = if head.is_empty() { resp } else { inject(resp, head.clone(), b"</head>", false, false) };
    if body.is_empty() { resp } else { inject(resp, body.clone(), b"</body>", true, false) }
}

fn inject(resp: Response, tag: Bytes, close: &'static [u8], at_end: bool, personal: bool) -> Response {
    let html = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/html"));
    let plain = resp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).is_none_or(|e| e.eq_ignore_ascii_case("identity"));
    if resp.status() != StatusCode::OK || !html || !plain {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    if personal {
        // This visitor's page now: no shared cache may hand it to anyone else.
        parts.headers.remove(header::ETAG);
        // An app's `no-store` stays: the page still mustn't be kept.
        let no_store = parts.headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()).is_some_and(|v| v.to_ascii_lowercase().contains("no-store"));
        parts.headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(if no_store { "private, no-store" } else { "private, no-cache" }));
    } else if let Some(e) = parts.headers.get(header::ETAG).and_then(|v| v.to_str().ok()).filter(|e| !e.starts_with("W/")).map(|e| format!("W/{e}"))
        && let Ok(v) = HeaderValue::from_str(&e)
    {
        parts.headers.insert(header::ETAG, v);
    }
    let stream = futures::stream::unfold((body.into_data_stream(), Tagger { tag, close, at_end, held: Vec::new(), done: false }, false), |(mut s, mut t, ended)| async move {
        if ended {
            return None;
        }
        match s.next().await {
            Some(Ok(c)) => Some((Ok::<_, axum::Error>(Bytes::from(t.push(&c))), (s, t, false))),
            Some(Err(e)) => Some((Err(e), (s, t, true))),
            None => Some((Ok(Bytes::from(t.finish())), (s, t, true))),
        }
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

/// The page `query`'s `path` names (the path only, at most 2 KiB).
fn page_path(query: Option<&str>) -> Option<String> {
    query
        .unwrap_or("")
        .split('&')
        .find_map(|p| p.strip_prefix("path="))
        .map(|p| percent_encoding::percent_decode_str(p).decode_utf8_lossy().into_owned())
        .filter(|p| p.starts_with('/') && p.len() <= 2048)
}

fn listed(mut list: Vec<crate::integrations::Note>) -> Response {
    let over = list.len().saturating_sub(MAX_NOTES);
    list.drain(..over);
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(list)).into_response()
}

/// The notes on the page `query`'s `path` names, from roll previews: `no-store`, at most
/// [`MAX_NOTES`]; 404 without previews, 502 when it fails (the button then shows no list).
pub async fn notes(notes: Option<std::sync::Arc<dyn crate::integrations::FeedbackNotes>>, service: &str, env: &str, query: Option<&str>) -> Response {
    let Some(n) = notes else { return StatusCode::NOT_FOUND.into_response() };
    let Some(path) = page_path(query) else { return (StatusCode::BAD_REQUEST, "path is the page's path").into_response() };
    match tokio::time::timeout(std::time::Duration::from_secs(5), n.notes(service, env, &path)).await {
        Ok(Ok(list)) => listed(list),
        _ => StatusCode::BAD_GATEWAY.into_response(),
    }
}

/// What a share link's guest sees on the page: the notes left through their link only.
pub async fn guest_notes(shares: Option<std::sync::Arc<dyn crate::integrations::PreviewShares>>, service: &str, env: &str, token: &str, query: Option<&str>) -> Response {
    let Some(s) = shares else { return StatusCode::NOT_FOUND.into_response() };
    let Some(path) = page_path(query) else { return (StatusCode::BAD_REQUEST, "path is the page's path").into_response() };
    match tokio::time::timeout(std::time::Duration::from_secs(5), s.notes(service, env, token, &path)).await {
        Ok(list) => listed(list),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

/// A share link's guest's note from the page's button (`POST /__roll/notes`): JSON from the
/// preview's own pages (its origin), 64 KiB at most, posted on the change by roll previews.
pub async fn guest_note(shares: Option<std::sync::Arc<dyn crate::integrations::PreviewShares>>, service: &str, env: &str, token: &str, req: axum::extract::Request) -> Response {
    let Some(s) = shares else { return StatusCode::NOT_FOUND.into_response() };
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
    let json = req.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
    if !json || host.is_empty() || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
        return (StatusCode::FORBIDDEN, "notes come from the preview's own pages").into_response();
    }
    let Ok(body) = axum::body::to_bytes(req.into_body(), GUEST_NOTE_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a note is 64 KiB at most").into_response() };
    match s.note(service, env, token, &body).await {
        Ok(id) => (StatusCode::CREATED, axum::Json(serde_json::json!({ "id": id }))).into_response(),
        Err((status, why)) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), why).into_response(),
    }
}

/// A team visitor's session replay (`POST /__roll/recording`), sent with their note, handed to
/// roll previews ([`crate::integrations::FeedbackNotes::keep_recording`]) and answered as
/// previews' own proxy answers it: `201 {"recording": <token>}`, or `{}` where nothing is kept.
/// `visitor`: the team visitor apps let in (none: a 404, as for any other method); from the
/// page's own origin only; read in chunks up to [`RECORDING_MAX`], a 413 past it.
pub async fn recording(notes: Option<std::sync::Arc<dyn crate::integrations::FeedbackNotes>>, service: &str, env: &str, visitor: Option<&str>, req: axum::extract::Request) -> Response {
    let (Some(n), Some(visitor)) = (notes, visitor) else { return (StatusCode::NOT_FOUND, "a note's session replay is read in roll").into_response() };
    if req.method() != axum::http::Method::POST {
        return (StatusCode::NOT_FOUND, "a note's session replay is read in roll").into_response();
    }
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
    if host.is_empty() || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
        return (StatusCode::FORBIDDEN, "recordings come from the preview's own pages").into_response();
    }
    let Some(bytes) = read_capped(req.into_body(), RECORDING_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a recording is 2 MiB at most").into_response() };
    let headers = [(header::CACHE_CONTROL, "no-store")];
    match n.keep_recording(service, env, visitor, bytes).await {
        Ok(Some(token)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "recording": token }))).into_response(),
        Ok(None) => (headers, axum::Json(serde_json::json!({}))).into_response(),
        Err((status, why)) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), axum::Json(serde_json::json!({ "error": why }))).into_response(),
    }
}

/// A team visitor's session (`POST /__roll/session?why=`), sent by their page when something
/// went wrong on it or as a sample, handed to roll previews
/// ([`crate::integrations::FeedbackNotes::keep_session`]) and answered as previews' own proxy
/// answers it: `201 {"session": <id>}`, or `{}` where nothing is kept. `person`: the roll person
/// apps let in by their session and their visit (anyone else: a 404, as for any other method, as
/// on previews' proxy, where a link's visitor or a share link's guest keeps none); from the page's
/// own origin only; previews asked whether it keeps one before a byte is read, then read in chunks
/// up to [`RECORDING_MAX`], a 413 past it. `lines`: their requests through apps' proxy, read
/// before the body's trip ([`RequestLog::lines`]), for the session's waterfall.
pub async fn session(notes: Option<std::sync::Arc<dyn crate::integrations::FeedbackNotes>>, service: &str, env: &str, person: Option<(&str, &str)>, lines: crate::integrations::RequestLines, req: axum::extract::Request) -> Response {
    let (Some(n), Some((user, visitor))) = (notes, person) else { return (StatusCode::NOT_FOUND, "sessions are kept for the team, and read in roll").into_response() };
    if req.method() != axum::http::Method::POST {
        return (StatusCode::NOT_FOUND, "sessions are kept for the team, and read in roll").into_response();
    }
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
    if host.is_empty() || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
        return (StatusCode::FORBIDDEN, "sessions come from the preview's own pages").into_response();
    }
    let why = req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "why").map(|(_, v)| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned()).unwrap_or_default();
    let headers = [(header::CACHE_CONTROL, "no-store")];
    if n.session_days(service, env).await.is_none() {
        return (headers, axum::Json(serde_json::json!({}))).into_response();
    }
    let Some(bytes) = read_capped(req.into_body(), RECORDING_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a session is 2 MiB at most").into_response() };
    match n.keep_session(service, env, user, visitor, &why, bytes, lines).await {
        Ok(Some(id)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "session": id }))).into_response(),
        Ok(None) => (headers, axum::Json(serde_json::json!({}))).into_response(),
        Err((status, why)) => (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), axum::Json(serde_json::json!({ "error": why }))).into_response(),
    }
}

/// A body read chunk by chunk, none once it's past `max` (or fails): nothing is sized from what
/// the request says its length is, and nothing past `max` is kept.
async fn read_capped(body: Body, max: usize) -> Option<Vec<u8>> {
    let mut chunks = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.ok()?;
        if chunk.len() > max - read.len() {
            return None;
        }
        read.extend_from_slice(&chunk);
    }
    Some(read)
}

/// The button's script, sending notes to `target` (the preview in roll's dashboard), or, for a
/// share link's guest (`guest`), posting them from the page (they aren't told where roll is).
/// `record`: the page keeps a session replay for a note (a team visitor's, where roll previews
/// keeps recordings). `sessions`: the days a roll person's sessions are kept without a note
/// (0: none are), which the page's toolbar says and its triggers act on.
pub fn script(target: &str, guest: bool, record: bool, sessions: u32) -> Response {
    let target = if guest { "" } else { target };
    let recorder = if record && !guest { format!("({RECORDER}\n)") } else { "null".to_string() };
    let sessions = if record && !guest { sessions } else { 0 };
    let js = SCRIPT
        .replace("__ROLL_RECORDER__", &recorder)
        .replace("__ROLL_SESSIONS__", &sessions.to_string())
        .replace("__ROLL_TARGET__", &serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into()))
        .replace("__ROLL_GUEST__", if guest { "true" } else { "false" })
        .replace("__ROLL_FLAGS__", "[]")
        // roll previews' Main (main's preview of the page) is answered by its own hosts only.
        .replace("__ROLL_MAIN__", "false");
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "private, max-age=300")], js).into_response()
}

/// The answers apps' proxy gave session-keeping visitors on each preview's hosts, by the preview
/// ([`crate::preview_gate::PreviewHosts::preview_key`]: its project's `pv-` environment; the name
/// alone repeats across projects), newest last, each with the visit it was of: at most
/// [`REQUESTS_KEPT`] a preview, only in this node's memory, never older than [`REQUEST_LINES_MS`]
/// when read ([`RequestLog::lines`]).
#[derive(Default)]
pub(crate) struct RequestLog(parking_lot::Mutex<std::collections::HashMap<String, std::collections::VecDeque<(crate::integrations::RequestLine, String)>>>);

impl RequestLog {
    /// Keeps `line`, of `visit`, on the preview `env` (its key).
    pub(crate) fn keep(&self, env: &str, visit: &str, line: crate::integrations::RequestLine) {
        let since = line.at - REQUEST_LINES_MS;
        let mut all = self.0.lock();
        if all.len() >= REQUEST_LOG_ENVS && !all.contains_key(env) {
            all.retain(|_, k| k.back().is_some_and(|(l, _)| l.at >= since));
            if all.len() >= REQUEST_LOG_ENVS {
                return;
            }
        }
        let kept = all.entry(env.to_string()).or_default();
        kept.push_back((line, visit.to_string()));
        while kept.len() > REQUESTS_KEPT || kept.front().is_some_and(|(l, _)| l.at < since) {
            kept.pop_front();
        }
    }

    /// `env`'s lines of the last [`REQUEST_LINES_MS`] before `received`, newest first: `visit`'s
    /// own, and the others (kept by previews only where the page's browser names one by its id).
    pub(crate) fn lines(&self, env: &str, visit: &str, received: i64) -> crate::integrations::RequestLines {
        let since = received - REQUEST_LINES_MS;
        let mut out = crate::integrations::RequestLines { received, ..Default::default() };
        if let Some(k) = self.0.lock().get(env) {
            for (l, who) in k.iter().rev().filter(|(l, _)| l.at >= since) {
                if who == visit { out.own.push(l.clone()) } else { out.named.push(l.clone()) }
            }
        }
        out
    }
}

/// roll's word on an answer apps' proxy gave a session-keeping visitor on a preview's host (roll
/// previews' `timed_by_roll`, docs/previews.md "Named in each answer"): `Server-Timing:
/// roll;desc="<id>"`, the id of its request line, and `Timing-Allow-Origin` naming the preview's
/// own hosts (`own`, never `*`), so its page reads that and the phases of its requests to the
/// others. Both appended: the app's own stay as it sent them.
pub(crate) fn timed_by_roll(headers: &mut axum::http::HeaderMap, id: &str, own: &[String]) {
    if let Ok(v) = HeaderValue::from_str(&format!("roll;desc=\"{id}\"")) {
        headers.append(axum::http::HeaderName::from_static("server-timing"), v);
    }
    if !own.is_empty()
        && let Ok(v) = HeaderValue::from_str(&own.join(", "))
    {
        headers.append(axum::http::HeaderName::from_static("timing-allow-origin"), v);
    }
}
