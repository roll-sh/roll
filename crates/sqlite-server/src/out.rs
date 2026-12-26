//! Answers that are written as they're read. A client that reads slowly or not at all keeps what its answer holds for a while,
//! never for as long as it likes: what counts it, and the request's place, are with the task that writes, which has a deadline.
//! (Not with the body: once a client stops reading, nobody asks the body for anything. What is left then is a few pieces in the
//! connection's buffers, for as long as whoever listens lets it stay.)

use axum::body::{Body, Bytes, HttpBody};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use std::io;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Pieces are about this large.
pub const PIECE: usize = 64 << 10;

/// How long a client has for so much of an answer, if it may pause for `pause`: at least a megabyte a second goes on from there.
/// What is large takes much of what others need.
pub fn time(length: usize, pause: Duration) -> Duration {
    pause + Duration::from_millis((length >> 10) as u64)
}

/// The writing end of a body. One that is dropped before [`Out::finish`] breaks the body off, which a client sees: half of something
/// must not look like the whole.
pub struct Out {
    /// `None`: that was all.
    to: mpsc::Sender<Option<Bytes>>,
    until: Instant,
    pause: Duration,
}

impl Out {
    /// A body that has to be read by `until`, and each piece of it within `pause`.
    pub fn new(until: Instant, pause: Duration) -> (Out, Body) {
        let (to, from) = mpsc::channel::<Option<Bytes>>(1);
        let pieces = futures::stream::unfold(Some(from), async |from| {
            let mut from = from?;
            match from.recv().await {
                Some(Some(piece)) => Some((Ok(piece), Some(from))),
                Some(None) => None,
                None => Some((Err(io::Error::other("the answer broke off")), None)),
            }
        });
        (Out { to, until, pause }, Body::from_stream(pieces))
    }

    /// False: nobody reads it any more, or not fast enough.
    pub async fn send(&self, bytes: impl Into<Bytes>) -> bool {
        let bytes = bytes.into();
        let until = self.until.min(Instant::now() + time(bytes.len(), self.pause));
        if bytes.len() <= 2 * PIECE {
            return self.piece(bytes, until).await;
        }
        // (Copies, so that the last of them doesn't keep all the others.)
        for piece in bytes.chunks(PIECE) {
            if !self.piece(Bytes::copy_from_slice(piece), until).await {
                return false;
            }
        }
        true
    }

    async fn piece(&self, piece: Bytes, until: Instant) -> bool {
        let until = until.min(Instant::now() + self.pause);
        matches!(tokio::time::timeout_at(until, self.to.send(Some(piece))).await, Ok(Ok(())))
    }

    /// That was all.
    pub async fn finish(self) {
        let _ = tokio::time::timeout(self.pause, self.to.send(None)).await;
    }

    /// There is no more, though there should be.
    pub fn fail(self, why: impl std::fmt::Display) {
        tracing::warn!(error = %why, "an answer broke off");
    }
}

/// An answer as a whole. `held` is what counts it, until the client has it, or its [`time`] is over.
pub fn whole(headers: impl IntoIterator<Item = (header::HeaderName, &'static str)>, body: Vec<u8>, held: impl Send + 'static, pause: Duration) -> Response {
    let mut all = HeaderMap::new();
    for (k, v) in headers {
        all.insert(k, header::HeaderValue::from_static(v));
    }
    if body.len() <= PIECE {
        return (all, body).into_response();
    }
    all.insert(header::CONTENT_LENGTH, body.len().into());
    let (out, stream) = Out::new(Instant::now() + time(body.len(), pause), pause);
    tokio::spawn(async move {
        let _held = held;
        if out.send(body).await {
            out.finish().await;
        }
    });
    (all, stream).into_response()
}

/// Whatever answer, with `held` kept as long as it's written.
pub fn relayed(answer: Response, held: impl Send + 'static, until: Instant, pause: Duration) -> Response {
    let size = answer.body().size_hint().exact();
    if size.is_some_and(|n| n <= PIECE as u64) {
        return answer;
    }
    let (mut parts, body) = answer.into_parts();
    if let Some(n) = size {
        parts.headers.entry(header::CONTENT_LENGTH).or_insert(n.into());
    }
    let (out, stream) = Out::new(until, pause);
    tokio::spawn(async move {
        let _held = held;
        let mut body = body.into_data_stream();
        while let Some(piece) = body.next().await {
            match piece {
                Ok(piece) => {
                    if !out.send(piece).await {
                        return;
                    }
                }
                Err(e) => return out.fail(e),
            }
        }
        out.finish().await;
    });
    Response::from_parts(parts, stream)
}
