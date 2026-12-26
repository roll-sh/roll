//! Answers that are written as they're read. A client that reads slowly or not at all keeps what its answer holds for a while,
//! never for as long as it likes.

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use sqlite_worker::Hold;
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
    pub async fn send(&self, piece: impl Into<Bytes>) -> bool {
        let until = self.until.min(Instant::now() + self.pause);
        matches!(tokio::time::timeout_at(until, self.to.send(Ok(piece.into()))).await, Ok(Ok(())))
    }

    /// Break the body off, which a client sees: half of something must not look like the whole.
    pub async fn fail(self, why: impl std::fmt::Display) {
        tracing::warn!(error = %why, "an answer broke off");
        let _ = tokio::time::timeout(self.pause, self.to.send(Err(io::Error::other("the answer broke off")))).await;
    }
}

/// An answer as a whole, which `held` is held for until the client has it, or too long hasn't.
pub fn whole(headers: impl IntoIterator<Item = (header::HeaderName, &'static str)>, body: Vec<u8>, held: Option<Hold>, pause: Duration) -> Response {
    let mut all = HeaderMap::new();
    for (k, v) in headers {
        all.insert(k, header::HeaderValue::from_static(v));
    }
    if body.len() <= PIECE {
        return (all, body).into_response();
    }
    all.insert(header::CONTENT_LENGTH, body.len().into());
    let (out, stream) = Out::new(Instant::now() + 20 * pause, pause);
    let mut body = Bytes::from(body);
    tokio::spawn(async move {
        let _held = held;
        while !body.is_empty() && out.send(body.split_to(body.len().min(PIECE))).await {}
    });
    (all, stream).into_response()
}
