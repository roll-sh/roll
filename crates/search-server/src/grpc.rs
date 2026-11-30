//! OTLP over gRPC on the REST port (docs/search/logs-end-to-end.md, "gRPC"): the unary
//! `opentelemetry.proto.collector.{logs,trace,metrics}.v1.{Logs,Trace,Metrics}Service/Export`
//! methods, which OpenTelemetry Collectors and SDKs export over by default. This is roll's own
//! surface: Elasticsearch 9.5.5's `_otlp` is HTTP only.
//!
//! gRPC here is a transport onto the OTLP/HTTP intake, not a second intake. [`call`] turns one
//! call into the request the intake already takes (`POST /_otlp/v1/{logs,traces,metrics}` in
//! protobuf, the caller's headers kept, a gzip message as `Content-Encoding: gzip`) and hands it
//! to the listener's own request path, so authentication, the IP allowlist, rate and byte
//! budgets, the bounded inflate, the decoders, routing and (on a fleet) the forward to the
//! cluster's owner are the HTTP intake's, in its order. The answer comes back the same way: the
//! intake's 200 body is the `Export…ServiceResponse` (its `partial_success` included), and any
//! other status becomes a `grpc-status` ([`code_of`]).
//!
//! What is read before the request is handed on: the call's headers and the message's five-byte
//! prefix (a compressed flag and a length), nothing of the message. The length becomes the
//! request's `Content-Length`, so the intake refuses a message over its limit before reading
//! it, and nothing is allocated from it: [`Message`] passes the stream's own chunks through
//! and checks them against the length (a stream that ends early, or carries more than its one
//! message, fails the body before its last chunk, so such a request never runs).

use crate::http::{RequestBody, RestBody};
use base64::Engine;
use bytes::{Buf, Bytes};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, SizeHint};
use hyper::header::{HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Version};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

/// The intake's route for a gRPC method.
fn route(path: &str) -> Option<&'static str> {
    match path {
        "/opentelemetry.proto.collector.logs.v1.LogsService/Export" => Some("/_otlp/v1/logs"),
        "/opentelemetry.proto.collector.trace.v1.TraceService/Export" => Some("/_otlp/v1/traces"),
        "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export" => Some("/_otlp/v1/metrics"),
        _ => None,
    }
}

/// The most of the intake's answer that is read (an `Export…ServiceResponse` holds a count and
/// a few reasons; an error a JSON document).
const ANSWER_BYTES: usize = 1 << 20;
/// The most of an error's reason sent as `grpc-message`.
const MESSAGE_BYTES: usize = 1024;

/// gRPC's status codes, as far as this server answers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Ok = 0,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    Unauthenticated = 16,
}

/// The gRPC status for the intake's HTTP status, per OTLP's and gRPC's status tables: a 429 is
/// `RESOURCE_EXHAUSTED` (retryable because [`call`] sends `RetryInfo` with it), a 413 the same
/// code without it (the same message never fits), a 502, 503, 504 or 508 (a cluster changing
/// owner) `UNAVAILABLE`.
pub fn code_of(status: u16) -> Code {
    match status {
        200 => Code::Ok,
        400 | 415 | 422 => Code::InvalidArgument,
        401 => Code::Unauthenticated,
        403 => Code::PermissionDenied,
        404 => Code::NotFound,
        408 => Code::DeadlineExceeded,
        413 | 429 => Code::ResourceExhausted,
        502..=504 | 508 => Code::Unavailable,
        500..=599 => Code::Internal,
        _ => Code::Unknown,
    }
}

fn content_type(h: &HeaderMap) -> Option<&str> {
    h.get(hyper::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).and_then(|c| c.split(';').next()).map(str::trim)
}

/// What follows `application/grpc` in the content type (`""`, `"+proto"`), when it is gRPC's.
fn subtype(h: &HeaderMap) -> Option<String> {
    const GRPC: &[u8] = b"application/grpc";
    let c = content_type(h)?.as_bytes();
    (c.len() >= GRPC.len() && c[..GRPC.len()].eq_ignore_ascii_case(GRPC)).then(|| String::from_utf8_lossy(&c[GRPC.len()..]).to_ascii_lowercase())
}

/// Whether `req` is a gRPC call: HTTP/2 with an `application/grpc` content type.
pub fn is_call<B>(req: &Request<B>) -> bool {
    req.version() == Version::HTTP_2 && subtype(req.headers()).is_some()
}

/// Why a call's message stream was refused.
#[derive(Debug)]
struct Violation(&'static str);

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Violation {}

type Seen = Arc<parking_lot::Mutex<Option<&'static str>>>;

/// A call's one message as a request body: the stream's chunks as they come, checked against the
/// length its prefix gave. The newest chunk is held back until the next arrives or the stream
/// ends, so a body that ends early or runs past its length fails before it is complete.
pub struct Message<B> {
    body: Option<B>,
    /// Message bytes still to come from `body`.
    left: u64,
    held: Option<Bytes>,
    seen: Seen,
}

impl<B> Message<B> {
    fn fail(&mut self, why: &'static str) -> Poll<Option<Result<Frame<Bytes>, Box<dyn std::error::Error + Send + Sync>>>> {
        self.body = None;
        self.held = None;
        *self.seen.lock() = Some(why);
        Poll::Ready(Some(Err(Box::new(Violation(why)))))
    }
}

const TRUNCATED: &str = "the stream ended before the message its length prefix gave";
const TRAILING: &str = "a unary call carries one message: the stream holds more bytes than its length prefix gave";

impl<B: RequestBody> Body for Message<B> {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        loop {
            let Some(body) = this.body.as_mut() else { return Poll::Ready(None) };
            let frame = match Pin::new(body).poll_frame(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(f) => f,
            };
            match frame {
                // The client half-closed: the message is whole, or it never will be.
                None => {
                    if this.left > 0 {
                        return this.fail(TRUNCATED);
                    }
                    this.body = None;
                    return Poll::Ready(this.held.take().map(|b| Ok(Frame::data(b))));
                }
                Some(Err(e)) => {
                    this.body = None;
                    this.held = None;
                    return Poll::Ready(Some(Err(e.into())));
                }
                Some(Ok(frame)) => {
                    // A client's trailers say nothing here.
                    let Ok(data) = frame.into_data() else { continue };
                    if data.is_empty() {
                        continue;
                    }
                    if data.len() as u64 > this.left {
                        return this.fail(TRAILING);
                    }
                    this.left -= data.len() as u64;
                    if let Some(earlier) = this.held.replace(data) {
                        return Poll::Ready(Some(Ok(Frame::data(earlier))));
                    }
                }
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left + self.held.as_ref().map_or(0, |b| b.len() as u64))
    }
}

/// An answer's body: at most one length-prefixed message, then the trailers with the status.
struct Answer {
    message: Option<Bytes>,
    trailers: Option<HeaderMap>,
}

impl Body for Answer {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if let Some(m) = this.message.take() {
            return Poll::Ready(Some(Ok(Frame::data(m))));
        }
        Poll::Ready(this.trailers.take().map(|t| Ok(Frame::trailers(t))))
    }
}

/// `grpc-message`'s percent-encoding: printable ASCII but `%` as it is, every other byte `%XX`.
fn percent(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if (0x20..=0x7e).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            return out.push(b);
        }
        out.push(b | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, field: u8, b: &[u8]) {
    out.push(field << 3 | 2);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// `google.rpc.Status { code, message, details: [Any(google.rpc.RetryInfo { retry_delay })] }`,
/// which OTLP clients read from `grpc-status-details-bin` to decide when to send again.
fn retry_details(code: Code, message: &str, seconds: u64) -> Vec<u8> {
    let mut delay = vec![1 << 3];
    put_varint(&mut delay, seconds);
    let mut info = Vec::new();
    put_bytes(&mut info, 1, &delay);
    let mut any = Vec::new();
    put_bytes(&mut any, 1, b"type.googleapis.com/google.rpc.RetryInfo");
    put_bytes(&mut any, 2, &info);
    let mut status = vec![1 << 3, code as u8];
    put_bytes(&mut status, 2, message.as_bytes());
    put_bytes(&mut status, 3, &any);
    status
}

fn cut(text: &str) -> &str {
    let mut end = text.len().min(MESSAGE_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn response(message: Option<Bytes>, trailers: HeaderMap) -> Response<RestBody> {
    let mut r = Response::new(Answer { message, trailers: Some(trailers) }.boxed_unsync());
    r.headers_mut().insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("application/grpc"));
    r.headers_mut().insert(HeaderName::from_static("grpc-accept-encoding"), HeaderValue::from_static("gzip"));
    r
}

/// An answer without a message: `code` and why, with `RetryInfo` when the client may send the
/// same request again after `retry_after` seconds.
fn refuse(code: Code, why: &str, retry_after: Option<u64>) -> Response<RestBody> {
    let why = cut(why);
    let mut t = HeaderMap::new();
    t.insert(HeaderName::from_static("grpc-status"), HeaderValue::from(code as u8 as u16));
    if let Ok(v) = HeaderValue::try_from(percent(why)) {
        t.insert(HeaderName::from_static("grpc-message"), v);
    }
    if let Some(s) = retry_after
        && let Ok(v) = HeaderValue::try_from(base64::engine::general_purpose::STANDARD_NO_PAD.encode(retry_details(code, why, s)))
    {
        t.insert(HeaderName::from_static("grpc-status-details-bin"), v);
    }
    response(None, t)
}

/// The answer to a request on an HTTP/2 connection that isn't a gRPC call, where the listener
/// serves nothing else over HTTP/2: gRPC's 415.
pub fn not_a_call() -> Response<RestBody> {
    let mut r = Response::new(http_body_util::Full::new(Bytes::from_static(b"HTTP/2 on this port carries OTLP over gRPC (application/grpc) only: the REST API is HTTP/1.1\n")).boxed_unsync());
    *r.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
    r.headers_mut().insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=UTF-8"));
    r
}

/// Why the intake refused, from its answer: Elasticsearch's error reason, else the status.
fn reason(status: StatusCode, body: &[u8]) -> String {
    let v: Option<serde_json::Value> = serde_json::from_slice(body).ok();
    let text = v.as_ref().and_then(|v| v["error"]["reason"].as_str().or_else(|| v["error"].as_str()).or_else(|| v["message"].as_str()));
    match text {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => status.canonical_reason().unwrap_or("the request was refused").to_string(),
    }
}

/// The message's five-byte prefix (`None`: the stream ended first), and what else of the
/// stream came with it.
async fn prefix<B: RequestBody>(body: &mut B) -> Result<Option<([u8; 5], Bytes)>, Box<dyn std::error::Error + Send + Sync>> {
    let mut head = [0u8; 5];
    let mut n = 0;
    loop {
        let Some(frame) = body.frame().await else { return Ok(None) };
        let Ok(mut data) = frame.map_err(Into::into)?.into_data() else { continue };
        let take = data.len().min(head.len() - n);
        data.copy_to_slice(&mut head[n..n + take]);
        n += take;
        if n == head.len() {
            return Ok(Some((head, data)));
        }
    }
}

/// Serves one gRPC call through `inner`, the listener's own path for an HTTP request (`None`:
/// it closes the connection without answering, as it does when a body can't be read). `idle`:
/// the longest wait for the message's prefix.
pub async fn call<B, R, F, Fut>(req: Request<B>, idle: Duration, inner: F) -> Response<RestBody>
where
    B: RequestBody,
    R: Body<Data = Bytes>,
    R::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    F: FnOnce(Request<Message<B>>) -> Fut,
    Fut: Future<Output = Option<Response<R>>>,
{
    let (mut parts, mut body) = req.into_parts();
    if !matches!(subtype(&parts.headers).as_deref(), Some("" | "+proto")) {
        return refuse(Code::Unimplemented, "OTLP over gRPC is protobuf: application/grpc or application/grpc+proto", None);
    }
    let Some(route) = (parts.method == Method::POST).then(|| route(parts.uri.path())).flatten() else {
        return refuse(Code::Unimplemented, "no such method: this port serves OTLP's LogsService, TraceService and MetricsService Export", None);
    };
    let encoding = parts.headers.get("grpc-encoding").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("identity").to_ascii_lowercase();
    if !matches!(encoding.as_str(), "identity" | "gzip") {
        return refuse(Code::Unimplemented, "grpc-encoding is gzip or identity", None);
    }
    let (head, first) = match tokio::time::timeout(idle, prefix(&mut body)).await {
        Err(_) => return refuse(Code::DeadlineExceeded, "timed out waiting for the call's message", None),
        Ok(Err(_)) | Ok(Ok(None)) => return refuse(Code::InvalidArgument, "the call carries no message", None),
        Ok(Ok(Some(p))) => p,
    };
    let gzip = match (head[0], encoding.as_str()) {
        (0, _) => false,
        (1, "gzip") => true,
        // gRPC's rule for a compressed message nobody named the encoding of.
        (1, _) => return refuse(Code::Internal, "a compressed message without grpc-encoding", None),
        _ => return refuse(Code::InvalidArgument, "a message's compressed flag is 0 or 1", None),
    };
    let length = u64::from(u32::from_be_bytes([head[1], head[2], head[3], head[4]]));
    if first.len() as u64 > length {
        return refuse(Code::InvalidArgument, TRAILING, None);
    }

    // The request the OTLP/HTTP intake takes, from here on an HTTP/1.1 one: whoever reads it
    // next (this node, or the cluster's owner after a forward) sees nothing of gRPC.
    if !parts.headers.contains_key(hyper::header::HOST)
        && let Some(v) = parts.uri.authority().and_then(|a| HeaderValue::from_str(a.as_str()).ok())
    {
        parts.headers.insert(hyper::header::HOST, v);
    }
    for gone in ["te", "grpc-encoding", "grpc-accept-encoding", "grpc-timeout", "accept-encoding", "content-encoding", "transfer-encoding"] {
        parts.headers.remove(gone);
    }
    parts.headers.insert(hyper::header::CONTENT_TYPE, HeaderValue::from_static("application/x-protobuf"));
    parts.headers.insert(hyper::header::CONTENT_LENGTH, HeaderValue::from(length));
    if gzip {
        parts.headers.insert(hyper::header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    parts.method = Method::POST;
    parts.uri = hyper::Uri::from_static(route);
    parts.version = Version::HTTP_11;
    let seen = Seen::default();
    let message = Message { body: Some(body), left: length - first.len() as u64, held: (!first.is_empty()).then_some(first), seen: seen.clone() };
    let answered = inner(Request::from_parts(parts, message)).await;

    let violation = seen.lock().take();
    let Some(answered) = answered else {
        return refuse(Code::InvalidArgument, violation.unwrap_or("the call's message couldn't be read"), None);
    };
    let status = answered.status();
    // A stream that broke its framing is refused as that, unless the caller was turned away
    // before any of it was read.
    if let Some(why) = violation
        && !matches!(status.as_u16(), 401 | 403)
    {
        return refuse(Code::InvalidArgument, why, None);
    }
    let retry_after = answered.headers().get(hyper::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
    let encoded = answered.headers().contains_key(hyper::header::CONTENT_ENCODING);
    let Ok(body) = http_body_util::Limited::new(answered.into_body(), ANSWER_BYTES).collect().await.map(|b| b.to_bytes()) else {
        return refuse(Code::Internal, "the intake's answer couldn't be read", None);
    };
    let code = code_of(status.as_u16());
    if code != Code::Ok {
        // A throttled request names when to come back, as its `Retry-After` does.
        let retry_after = match status.as_u16() {
            429 => Some(retry_after.unwrap_or(1)),
            _ => retry_after.filter(|_| code == Code::Unavailable),
        };
        return refuse(code, &reason(status, &body), retry_after);
    }
    if encoded {
        return refuse(Code::Internal, "the intake's answer came encoded", None);
    }
    let mut framed = Vec::with_capacity(5 + body.len());
    framed.push(0);
    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
    framed.extend_from_slice(&body);
    let mut t = HeaderMap::new();
    t.insert(HeaderName::from_static("grpc-status"), HeaderValue::from_static("0"));
    response(Some(Bytes::from(framed)), t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(chunks: &[&'static [u8]]) -> impl RequestBody + use<> {
        let frames: Vec<Result<Frame<Bytes>, std::convert::Infallible>> = chunks.iter().map(|c| Ok(Frame::data(Bytes::from_static(c)))).collect();
        http_body_util::StreamBody::new(futures::stream::iter(frames))
    }

    async fn read(left: u64, held: &'static [u8], chunks: &[&'static [u8]]) -> Result<Vec<u8>, String> {
        let m = Message { body: Some(frames(chunks)), left, held: (!held.is_empty()).then(|| Bytes::from_static(held)), seen: Seen::default() };
        m.collect().await.map(|b| b.to_bytes().to_vec()).map_err(|e| e.to_string())
    }

    #[tokio::test]
    async fn a_message_is_exactly_the_bytes_its_prefix_gave() {
        assert_eq!(read(4, b"ab", &[b"cd", b"ef"]).await.unwrap(), b"abcdef");
        assert_eq!(read(0, b"", &[]).await.unwrap(), b"");
        // Short by one byte, and one byte over (in the last chunk, or a chunk of its own): the
        // body fails, and never after handing out its last chunk.
        assert_eq!(read(3, b"ab", &[b"cd"]).await.unwrap_err(), TRUNCATED);
        assert_eq!(read(2, b"ab", &[b"cde"]).await.unwrap_err(), TRAILING);
        assert_eq!(read(2, b"ab", &[b"cd", b"e"]).await.unwrap_err(), TRAILING);
    }

    /// A call's answer for what the intake answers: `(grpc-status, grpc-message, body, details)`.
    async fn answered(status: u16, retry_after: Option<&'static str>, body: &'static [u8]) -> (String, String, Vec<u8>, Option<Vec<u8>>) {
        let req = Request::post("http://c.search.test/opentelemetry.proto.collector.logs.v1.LogsService/Export").version(Version::HTTP_2).header("content-type", "application/grpc");
        let r = call(req.body(frames(&[b"\0\0\0\0\x02ab"])).unwrap(), Duration::from_secs(5), |req| async move {
            let head = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
            // What the intake is handed: its own route in protobuf, the length as given, the host named.
            assert_eq!((req.method().as_str(), req.uri().to_string().as_str(), req.version()), ("POST", "/_otlp/v1/logs", Version::HTTP_11));
            assert_eq!([head("content-type"), head("content-length"), head("host")], [Some("application/x-protobuf".into()), Some("2".into()), Some("c.search.test".into())]);
            assert_eq!(req.into_body().collect().await.unwrap().to_bytes(), &b"ab"[..]);
            let mut r = Response::builder().status(status);
            if let Some(s) = retry_after {
                r = r.header("retry-after", s);
            }
            Some(r.body(http_body_util::Full::new(Bytes::from_static(body))).unwrap())
        })
        .await;
        let got = r.into_body().collect().await.unwrap();
        let t = got.trailers().cloned().unwrap_or_default();
        let text = |name: &str| t.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let details = t.get("grpc-status-details-bin").map(|v| base64::engine::general_purpose::STANDARD_NO_PAD.decode(v.as_bytes()).unwrap());
        (text("grpc-status"), text("grpc-message"), got.to_bytes().to_vec(), details)
    }

    #[tokio::test]
    async fn the_intakes_answer_becomes_the_calls() {
        // A 200's body is the answer's one message, a partial success included.
        assert_eq!(answered(200, None, b"\x0a\x02\x08\x03").await, ("0".into(), String::new(), b"\0\0\0\0\x04\x0a\x02\x08\x03".to_vec(), None));
        // Throttled: RESOURCE_EXHAUSTED, retryable because RetryInfo says when (its `Retry-After`).
        let (status, why, body, details) = answered(429, Some("7"), br#"{"error":{"reason":"rejected: too many requests"},"status":429}"#).await;
        assert_eq!((status.as_str(), why.as_str(), body.len()), ("8", "rejected: too many requests", 0));
        assert_eq!(details.unwrap(), retry_details(Code::ResourceExhausted, "rejected: too many requests", 7));
        // A read key's 403 and an owner that is moving: no details, and details only when told.
        assert_eq!(answered(403, None, br#"{"error":{"reason":"no"}}"#).await, ("7".into(), "no".into(), vec![], None));
        let (status, _, _, details) = answered(503, Some("2"), b"").await;
        assert_eq!((status.as_str(), details.is_some()), ("14", true));
    }

    #[test]
    fn statuses_and_retry_details_are_grpcs() {
        assert_eq!([code_of(401), code_of(403), code_of(429), code_of(413), code_of(400), code_of(503)], [Code::Unauthenticated, Code::PermissionDenied, Code::ResourceExhausted, Code::ResourceExhausted, Code::InvalidArgument, Code::Unavailable]);
        assert_eq!(percent("a b%é"), "a b%25%C3%A9");
        // Status { code: 8, message: "x", details: [Any { type_url, value: RetryInfo { retry_delay { seconds: 300 } } }] }
        let d = retry_details(Code::ResourceExhausted, "x", 300);
        let url = b"type.googleapis.com/google.rpc.RetryInfo";
        let mut want = vec![0x08, 8, 0x12, 1, b'x', 0x1a, (url.len() + 2 + 7) as u8, 0x0a, url.len() as u8];
        want.extend_from_slice(url);
        want.extend_from_slice(&[0x12, 5, 0x0a, 3, 0x08, 0xac, 0x02]);
        assert_eq!(d, want);
    }
}
