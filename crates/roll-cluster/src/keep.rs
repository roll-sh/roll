//! The bodies a node keeps of requests that it may have to send again, all of them together within a bound
//! ([`crate::ClusterConfig::keep`]). Whoever finds no room is sent once, as a request with a larger body is: if its key is
//! moving just then, the client is told to try again.

use crate::Cluster;
use axum::body::{Body, HttpBody};
use axum::extract::Request;
use axum::http::request::Parts;
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Larger ones leave a quarter of the room to those up to this.
const SMALL: usize = 64 << 10;

/// Counted in bytes.
pub(crate) struct Room {
    all: Arc<Semaphore>,
    large: Arc<Semaphore>,
    /// A quarter: 12 MB of the 48 are 6 KB for each of the 2,000 that may wait ([`crate::ClusterConfig::waits`]), which most of what a
    /// browser sends fits in, and three quarters stay for roll's customers' own requests, whoever visits their apps.
    visitors: Arc<Semaphore>,
}

/// What one body has of it, until it's dropped.
pub(crate) struct Place {
    all: OwnedSemaphorePermit,
    large: Option<OwnedSemaphorePermit>,
    visitors: Option<OwnedSemaphorePermit>,
}

impl Room {
    pub(crate) fn new(bytes: usize) -> Room {
        let bytes = bytes.min(Semaphore::MAX_PERMITS);
        Room { all: Arc::new(Semaphore::new(bytes)), large: Arc::new(Semaphore::new(bytes / 4 * 3)), visitors: Arc::new(Semaphore::new(bytes / 4)) }
    }

    /// Room for `n` bytes, now or not at all. `visitor`: a [`Visitor`]'s, who have a quarter of it together.
    pub(crate) fn take(&self, n: usize, visitor: bool) -> Option<Place> {
        let of = |room: &Arc<Semaphore>| room.clone().try_acquire_many_owned(n.try_into().ok()?).ok();
        let large = if n > SMALL { Some(of(&self.large)?) } else { None };
        let visitors = if visitor { Some(of(&self.visitors)?) } else { None };
        Some(Place { all: of(&self.all)?, large, visitors })
    }
}

impl Place {
    /// It turned out to be only `n` bytes.
    fn shrink_to(&mut self, n: usize) {
        for room in [Some(&mut self.all), self.large.as_mut(), self.visitors.as_mut()].into_iter().flatten() {
            let over = room.num_permits().saturating_sub(n);
            drop(room.split(over));
        }
    }
}

/// On a request whose body is kept and counted by who sends it: a forward keeps the same bytes, and doesn't count them again.
#[derive(Clone, Copy, Debug)]
pub struct Counted;

/// On a request of somebody who is no customer of roll's, and whom anybody can be: a visitor of an app. What they send can't take the
/// room that other requests' bodies need.
#[derive(Clone, Copy, Debug)]
pub struct Visitor;

/// On a request that may change something though its method says it doesn't (`GET /incr/n`): once it may have run, it isn't sent again.
#[derive(Clone, Copy, Debug)]
pub struct Once;

/// A body in memory, to be sent as often as it takes.
pub struct Kept {
    bytes: Bytes,
    _place: Place,
}

impl Kept {
    /// The request that it belongs to, once more.
    pub fn request(&self, parts: &Parts) -> Request {
        let mut req = Request::from_parts(parts.clone(), Body::from(self.bytes.clone()));
        req.extensions_mut().insert(Counted);
        req
    }
}

/// What becomes of a body ([`Cluster::keep`]).
pub enum Keep {
    Whole(Kept),
    /// It isn't kept: it can be sent once.
    Once(Body),
}

impl Cluster {
    /// Read `body` into memory, if it says that it's no longer than `most`, there is room for it, and it's there within [`ARRIVES`].
    pub async fn keep(&self, body: Body, most: usize) -> Result<Keep, axum::Error> {
        self.keep_of(body, most, false).await
    }

    /// [`Cluster::keep`]; `visitor`: a [`Visitor`]'s.
    pub(crate) async fn keep_of(&self, body: Body, most: usize, visitor: bool) -> Result<Keep, axum::Error> {
        match body.size_hint().exact() {
            Some(n) if n <= most as u64 => self.read(body, n as usize, visitor).await,
            _ => Ok(Keep::Once(body)),
        }
    }

    /// [`Cluster::keep`], also for one that doesn't say how long it is: it takes room for `most` until it's read, and fails if it
    /// is longer.
    pub async fn keep_any(&self, body: Body, most: usize) -> Result<Keep, axum::Error> {
        let n = body.size_hint().exact().map_or(most, |n| n.min(usize::MAX as u64) as usize);
        if n > most { Ok(Keep::Once(body)) } else { self.read(body, n, false).await }
    }

    async fn read(&self, body: Body, most: usize, visitor: bool) -> Result<Keep, axum::Error> {
        let Some(mut place) = self.inner.room.take(most, visitor) else { return Ok(Keep::Once(body)) };
        Ok(match fill(body, most).await? {
            Filled::Whole(bytes) => {
                place.shrink_to(bytes.len());
                Keep::Whole(Kept { bytes, _place: place })
            }
            // (Its place goes to others.)
            Filled::Partly(body) => Keep::Once(body),
        })
    }
}

/// A body that takes longer to arrive isn't kept: it goes on as it comes.
const ARRIVES: Duration = Duration::from_secs(5);

/// What became of a body ([`fill`]).
pub enum Filled {
    Whole(Bytes),
    /// It takes long: all of it, to be read once.
    Partly(Body),
}

/// Read `body`, of up to `most` bytes, for as long as [`ARRIVES`]; it fails if it's longer. For whoever has a room of their own for
/// what they keep: nothing is counted here, so they hold a place for `most` before. ([`Cluster::keep`] has one.)
pub async fn fill(mut body: Body, most: usize) -> Result<Filled, axum::Error> {
    let (mut read, until) = (Vec::new(), tokio::time::Instant::now() + ARRIVES);
    loop {
        match tokio::time::timeout_at(until, body.frame()).await {
            Ok(Some(frame)) => {
                let Ok(data) = frame?.into_data() else { continue };
                if data.len() > most - read.len() {
                    return Err(axum::Error::new(std::io::Error::other("the body is longer than it may be")));
                }
                add(&mut read, &data, most);
            }
            Ok(None) => return Ok(Filled::Whole(exact(read))),
            Err(_) => return Ok(Filled::Partly(Body::new(Begun { first: exact(read), rest: body, most: most as u64 }))),
        }
    }
}

/// `more`, which is copied: a small piece may hold on to all that was read from the connection with it. There is never room for more than
/// `most`, which is what its place counts.
fn add(read: &mut Vec<u8>, more: &[u8], most: usize) {
    let needs = read.len() + more.len();
    if needs > read.capacity() {
        let room = needs.max(read.capacity().saturating_mul(2).min(most));
        read.reserve_exact(room - read.len());
    }
    read.extend_from_slice(more);
}

fn exact(mut read: Vec<u8>) -> Bytes {
    read.shrink_to_fit();
    read.into()
}

/// A body of which the beginning has been read. It doesn't say how long it is, so that it isn't kept again here, only how long it may be.
/// (Its request may still say so: then it's forwarded with that, as any that is passed on.)
struct Begun {
    first: Bytes,
    rest: Body,
    most: u64,
}

impl HttpBody for Begun {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if !self.first.is_empty() {
            return Poll::Ready(Some(Ok(Frame::data(std::mem::take(&mut self.first)))));
        }
        Pin::new(&mut self.rest).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_empty() && self.rest.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        let mut hint = SizeHint::new();
        hint.set_upper(self.most);
        hint
    }
}

/// So long, and so much, is read of a body that nobody wants.
const REST: Duration = Duration::from_secs(10);
const REST_BYTES: usize = 4 << 20;

/// The answer to a request is there before all of its body was read. Whoever sends it may still be at it, and would miss the answer if
/// the connection closed on them: so what's left is read and dropped, within bounds.
pub fn read_off(mut body: Body) {
    if body.is_end_stream() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    runtime.spawn(tokio::time::timeout(REST, async move {
        let mut read = 0;
        while read < REST_BYTES
            && let Some(Ok(frame)) = body.frame().await
        {
            read += frame.data_ref().map_or(0, Bytes::len);
        }
    }));
}

/// A body that is passed on as it comes: [`read_off`] once nobody reads it any more.
pub(crate) struct Passed {
    body: Body,
    ended: bool,
}

impl Passed {
    pub(crate) fn on(body: Body) -> Body {
        Body::new(Passed { body, ended: false })
    }
}

impl HttpBody for Passed {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        self.ended |= matches!(frame, Poll::Ready(None | Some(Err(_))));
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Passed {
    fn drop(&mut self) {
        if !self.ended {
            read_off(std::mem::take(&mut self.body));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_read_takes_no_more_than_its_place() {
        for (most, piece) in [(2_100_000, 8_000), (100, 1), (4 << 20, 1_000_003)] {
            let mut read = Vec::new();
            while read.len() < most {
                let n = piece.min(most - read.len());
                add(&mut read, &vec![7; n], most);
                assert!(read.capacity() <= most, "{} for {most}", read.capacity());
            }
        }
        let mut read = Vec::new();
        add(&mut read, &[7; 10], 4 << 20);
        add(&mut read, &[7; 1], 4 << 20);
        assert!(read.capacity() < 100 && exact(read) == [7; 11][..]);
    }

    #[test]
    fn visitors_leave_room_for_everybody_else() {
        let room = Room::new(1 << 20);
        for size in [1 << 10, 100 << 10] {
            let theirs: Vec<_> = std::iter::from_fn(|| room.take(size, true)).collect();
            assert!(theirs.len() * size <= 256 << 10 && theirs.len() * size > 128 << 10, "{}", theirs.len());
            let others: Vec<_> = std::iter::from_fn(|| room.take(SMALL, false)).collect();
            assert!(others.len() >= 12, "{}", others.len());
        }
        let mut one = room.take(200 << 10, true).unwrap();
        one.shrink_to(10);
        assert!(room.take(200 << 10, true).is_some());
        drop(one);
        assert_eq!(room.visitors.available_permits(), 256 << 10);
    }

    #[test]
    fn large_ones_leave_room_for_small_ones() {
        let room = Room::new(1 << 20);
        let mut large: Vec<_> = std::iter::from_fn(|| room.take(256 << 10, false)).collect();
        assert_eq!(large.len(), 3);
        let small: Vec<_> = std::iter::from_fn(|| room.take(SMALL, false)).collect();
        assert_eq!(small.len(), 4);
        assert!(room.take(0, false).is_some() && room.take(1, false).is_none());
        drop(small);
        large[0].shrink_to(10);
        assert!(room.take(255 << 10, false).is_some());
        drop(large);
        assert_eq!((room.all.available_permits(), room.large.available_permits()), (1 << 20, 3 << 18));
        assert!(room.take(5 << 30, false).is_none());
    }
}
