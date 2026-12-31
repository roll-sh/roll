//! Requests' bodies over HTTP, counted as they arrive.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::{Body, HttpBody as _};
use budget::{Budget, Hold, Share, Who};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt as _;
use tokio::time::Instant;

/// What bodies take of this node while they arrive. It's a room of its own: how fast a client sends is no matter to requests at work.
/// Small ones have another, where no large one is in their way.
static ARRIVING: LazyLock<Arc<Budget>> = LazyLock::new(|| Budget::new(Share { node: 112 << 20, owner: 32 << 20, database: 32 << 20 }));
static SMALL_ONES: LazyLock<Arc<Budget>> = LazyLock::new(|| Budget::new(Share { node: 16 << 20, owner: 4 << 20, database: 4 << 20 }));
/// What requests at work take, and at most of it one database's, or one request: their bodies, and what those become.
static ROOM: LazyLock<Arc<Budget>> = LazyLock::new(|| Budget::new(Share { node: 384 << 20, owner: MOST, database: MOST }));
/// No more than a third of the node's: whoever holds a lot can only fill half of that, and there is to be room for others beside them.
pub(crate) const MOST: usize = 128 << 20;
/// So long one waits for room at work.
const WAITS: Duration = Duration::from_secs(5);
/// A body that has stopped for so long loses its room.
const STOPS: Duration = Duration::from_secs(10);
/// So long one waits for room to arrive in: longer than one that has stopped keeps it.
const WAITS_TO_ARRIVE: Duration = Duration::from_secs(15);
/// A body that is slower than this a second, over the whole of it, loses its room too. A slow line takes its time.
const SLOWEST: usize = 64 << 10;

/// Why a body isn't taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refused {
    #[error("the request is too large")]
    TooLarge,
    #[error(transparent)]
    Full(#[from] budget::Full),
    #[error("the request took too long to arrive")]
    Slow,
    /// (Its client is gone, then.)
    #[error("the request didn't arrive whole")]
    Broken,
}

/// A body that is read off without being kept, and for so long.
const SMALL: u64 = 64 << 10;
const READS_OFF: Duration = Duration::from_secs(2);

/// Nothing yet, for a request with `body` to `database`: while it arrives, and then at work, where a small one gets in beside large ones.
pub(crate) fn places(database: &str, body: &Body) -> (Hold, Hold) {
    let small = body.size_hint().exact().is_some_and(|n| n <= SMALL);
    let who = Who::new(database, database);
    let arriving = if small { &SMALL_ONES } else { &ARRIVING };
    (arriving.nothing(&who), ROOM.nothing(&who.with_beyond(if small { 16 << 20 } else { 0 })))
}

/// Read a small body off its connection for an answer that doesn't need it: closed with it unread, the connection could break before
/// the client has the answer.
pub(crate) async fn read_off(mut body: Body) {
    if body.size_hint().lower() > SMALL {
        return;
    }
    let all = async {
        let mut read = 0;
        while let Some(Ok(frame)) = body.frame().await {
            read += frame.data_ref().map_or(0, |d| d.len() as u64);
            if read > SMALL {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(READS_OFF, all).await;
}

/// The request takes `n` bytes more, at work.
pub(crate) async fn more(place: &mut Hold, n: usize) -> Result<(), Refused> {
    more_within(place, n, WAITS).await
}

async fn more_within(place: &mut Hold, n: usize, wait: Duration) -> Result<(), Refused> {
    if n > 0 {
        place.join(place.wait_more(n, Instant::now() + wait).await?);
    }
    Ok(())
}

/// A body of at most `most` bytes, which are `place`'s. A large one that says its length has room for all of it before any is read:
/// with a part each, several could wait for one another.
pub(crate) async fn read(mut body: Body, most: usize, place: &mut Hold) -> Result<Bytes, Refused> {
    let stated = match body.size_hint().exact() {
        Some(n) => Some(usize::try_from(n).ok().filter(|n| *n <= most).ok_or(Refused::TooLarge)?),
        None => None,
    };
    if let Some(n) = stated.filter(|n| *n as u64 > SMALL) {
        more_within(place, n.saturating_sub(place.size()), WAITS_TO_ARRIVE).await?;
    }
    let (mut read, mut began) = (BytesMut::new(), Instant::now());
    let mut last = began;
    loop {
        let until = last.min(began + Duration::from_secs((read.len() / SLOWEST) as u64)) + STOPS;
        let frame = tokio::time::timeout_at(until, body.frame()).await.map_err(|_| Refused::Slow)?;
        let Some(frame) = frame else { return Ok(read.freeze()) };
        let Ok(data) = frame.map_err(|_| Refused::Broken)?.into_data() else { continue };
        let all = read.len() + data.len();
        if all > most {
            return Err(Refused::TooLarge);
        }
        if all > read.capacity() {
            // (Memory only for what is here, whatever was stated.)
            let room = all.next_power_of_two().max(4 << 10).min(stated.unwrap_or(usize::MAX).max(all));
            // (The wait for it isn't the client's.)
            let asked = Instant::now();
            more_within(place, room.saturating_sub(place.size()), WAITS_TO_ARRIVE).await?;
            began += asked.elapsed();
            read.reserve(room - read.len());
        }
        read.extend_from_slice(&data);
        if !data.is_empty() {
            last = Instant::now();
        }
    }
}
