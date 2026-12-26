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

/// The writing end of a body.
pub struct Out {
    to: mpsc::Sender<Result<Bytes, io::Error>>,
    until: Instant,
    pause: Duration,
}

impl Out {
    /// A body that has to be read by `until`, and each piece of it within `pause`.
    pub fn new(until: Instant, pause: Duration) -> (Out, Body) {
        let (to, from) = mpsc::channel(1);
        (Out { to, until, pause }, Body::from_stream(futures::stream::unfold(from, async |mut from| from.recv().await.map(|piece| (piece, from)))))
    }

    /// False: nobody reads it any more, or not fast enough.
    pub async fn send(&self, bytes: impl Into<Bytes>) -> bool {
        let bytes = bytes.into();
        if bytes.len() <= 2 * PIECE {
            return self.piece(bytes).await;
        }
        // (Copies, so that the last of them doesn't keep all the others.)
        for piece in bytes.chunks(PIECE) {
            if !self.piece(Bytes::copy_from_slice(piece)).await {
                return false;
            }
        }
        true
    }

    async fn piece(&self, piece: Bytes) -> bool {
        let until = self.until.min(Instant::now() + self.pause);
        matches!(tokio::time::timeout_at(until, self.to.send(Ok(piece))).await, Ok(Ok(())))
    }

    /// Break the body off, which a client sees: half of something must not look like the whole.
    pub async fn fail(self, why: impl std::fmt::Display) {
        tracing::warn!(error = %why, "an answer broke off");
        let _ = tokio::time::timeout(self.pause, self.to.send(Err(io::Error::other("the answer broke off")))).await;
    }
}

/// An answer as a whole. `held` is what counts it, until the client has it. It has four times `pause` for that.
pub fn whole(headers: impl IntoIterator<Item = (header::HeaderName, &'static str)>, body: Vec<u8>, held: impl Send + 'static, pause: Duration) -> Response {
    let mut all = HeaderMap::new();
    for (k, v) in headers {
        all.insert(k, header::HeaderValue::from_static(v));
    }
    if body.len() <= PIECE {
        return (all, body).into_response();
    }
    all.insert(header::CONTENT_LENGTH, body.len().into());
    let (out, stream) = Out::new(Instant::now() + 4 * pause, pause);
    tokio::spawn(async move {
        let _held = held;
        out.send(body).await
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
                Err(e) => return out.fail(e).await,
            }
        }
    });
    Response::from_parts(parts, stream)
}
