//! What a read asks for, while it's on its way: nobody waits for it to start, and it has places and memory of its own, so that neither
//! the packs nor other clients' requests depend on how fast a client is.

use crate::budget::{Charge, Lease, MemoryBudget};
use crate::places::{Places, Who};
use crate::server::{LINE_WAIT, REQUEST_BYTES, busy_response};
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::time::Instant;

/// Requests on their way at once, of them one address's, and those for addresses that have none.
const PLACES: (usize, usize, usize) = (512, 16, 64);
/// A request is held in pieces of this size, however small those are that it comes in.
const PIECE: usize = 64 << 10;

/// Why a request isn't here.
#[derive(Debug, PartialEq, Eq)]
pub enum NotWhole {
    /// No place or no memory for it now.
    Busy,
    Late,
    Broken,
    /// More than this.
    TooLarge(u64),
}

impl IntoResponse for NotWhole {
    fn into_response(self) -> Response {
        match self {
            NotWhole::Busy => busy_response(),
            NotWhole::Late => (StatusCode::BAD_REQUEST, "the request took too long to arrive\n").into_response(),
            NotWhole::Broken => (StatusCode::BAD_REQUEST, "error reading the request body\n").into_response(),
            NotWhole::TooLarge(most) => (StatusCode::PAYLOAD_TOO_LARGE, format!("request larger than {most} bytes\n")).into_response(),
        }
    }
}

pub struct Arrivals {
    places: Places,
    memory: MemoryBudget,
    /// One address's requests share half of the memory.
    each: Mutex<HashMap<Who, Weak<Lease>>>,
}

impl Arrivals {
    /// `bytes`: what all of them together may hold.
    pub fn new(bytes: u64) -> Arrivals {
        Arrivals { places: Places::new(PLACES.0, PLACES.2), memory: MemoryBudget::new(bytes, bytes / 2, LINE_WAIT), each: Mutex::default() }
    }

    /// Nobody waits in line any more: this node stops.
    pub fn close(&self) {
        self.places.close();
    }

    /// How many are on their way.
    pub fn count(&self) -> usize {
        self.places.count().0
    }

    fn lease(&self, who: &Who) -> Arc<Lease> {
        let mut each = self.each.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lease) = each.get(who).and_then(Weak::upgrade).filter(|l| !l.is_cancelled()) {
            return lease;
        }
        each.retain(|_, l| l.strong_count() > 0);
        let lease = Arc::new(self.memory.lease());
        each.insert(who.clone(), Arc::downgrade(&lease));
        lease
    }

    /// The body of `who`'s read once all of it is here, and its length. Once it has a place it may take `within`.
    pub async fn whole(&self, who: &Who, body: Body, within: Duration) -> Result<(Body, u64), NotWhole> {
        let place = self.places.enter(who, PLACES.1, Instant::now() + LINE_WAIT).await;
        if place.is_none() && !self.places.is_closed() {
            return Err(NotWhole::Busy);
        }
        let whole = tokio::time::timeout(within, self.read(who, body)).await.map_err(|_| NotWhole::Late)??;
        let len = whole.left;
        Ok((Body::new(whole), len))
    }

    /// There's no memory for more of a request of which `len` came.
    fn no_room(&self, len: u64) -> NotWhole {
        let most = self.memory.per_request();
        if len > most { NotWhole::TooLarge(most) } else { NotWhole::Busy }
    }

    async fn read(&self, who: &Who, body: Body) -> Result<Whole, NotWhole> {
        let (lease, mut body) = (self.lease(who), body.into_data_stream());
        let mut whole = Whole { pieces: VecDeque::new(), left: 0 };
        let mut filling: Option<Piece<BytesMut>> = None;
        while let Some(b) = body.next().await {
            let mut b = b.map_err(|_| NotWhole::Broken)?;
            whole.left += b.len() as u64;
            if whole.left > REQUEST_BYTES {
                return Err(NotWhole::TooLarge(REQUEST_BYTES));
            }
            while !b.is_empty() {
                let (mut piece, charge) = match filling.take() {
                    Some(f) => f,
                    None => {
                        // (The first one comes with its place.)
                        let charge = match whole.pieces.is_empty() {
                            true => None,
                            false => Some(Charge::new(&lease, PIECE as u64).await.map_err(|_| self.no_room(whole.left))?),
                        };
                        (BytesMut::with_capacity(PIECE), charge)
                    }
                };
                piece.extend_from_slice(&b.split_to(b.len().min(PIECE - piece.len())));
                match piece.len() == PIECE {
                    true => whole.pieces.push_back((piece.freeze(), charge)),
                    false => filling = Some((piece, charge)),
                }
            }
        }
        whole.pieces.extend(filling.map(|(piece, charge)| (piece.freeze(), charge)));
        Ok(whole)
    }
}

type Piece<B> = (B, Option<Charge>);

/// A body that's all here. Each piece counts until it's taken.
struct Whole {
    pieces: VecDeque<Piece<Bytes>>,
    left: u64,
}

impl http_body::Body for Whole {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        let piece = self.pieces.pop_front().map(|(piece, _)| piece);
        self.left -= piece.as_ref().map_or(0, |p| p.len() as u64);
        Poll::Ready(piece.map(|p| Ok(http_body::Frame::data(p))))
    }

    fn is_end_stream(&self) -> bool {
        self.pieces.is_empty()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::SizeHint::with_exact(self.left)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It's the same however it comes; one address has half of the memory for all of its requests, and gets it back.
    #[tokio::test]
    async fn requests_arrive_whole_and_count_for_their_address() {
        let a = Arrivals::new(8 * PIECE as u64);
        let who = |n: u8| Who::Address(n.to_string().into());
        let read = async |n: u8, len: usize, by: usize| {
            let sent: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let parts: Vec<_> = sent.chunks(by).map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c))).collect();
            a.whole(&who(n), Body::from_stream(futures::stream::iter(parts)), Duration::from_secs(20)).await.map(|(body, l)| {
                assert_eq!(l, len as u64);
                (sent, body)
            })
        };
        let (sent, body) = read(1, 2 * PIECE + 5, 7).await.unwrap();
        assert_eq!(a.memory.used(), 2 * PIECE as u64);
        assert_eq!(read(1, 4 * PIECE, PIECE).await.err(), Some(NotWhole::Busy));
        let other = read(2, 10, 3).await.unwrap();
        assert!(axum::body::to_bytes(body, usize::MAX).await.unwrap() == sent);
        assert!(read(1, 4 * PIECE, PIECE).await.is_ok());
        assert_eq!(read(1, 6 * PIECE, PIECE).await.err(), Some(NotWhole::TooLarge(4 * PIECE as u64)));
        drop(other);
        assert_eq!((a.memory.used(), a.count()), (0, 0));
        // (Not whole in time.)
        let never = Body::from_stream(futures::stream::pending::<Result<Bytes, std::io::Error>>());
        assert_eq!(a.whole(&who(1), never, Duration::from_millis(20)).await.err(), Some(NotWhole::Late));
        assert_eq!(a.count(), 0);
    }
}
