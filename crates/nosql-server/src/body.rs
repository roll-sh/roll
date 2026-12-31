//! Requests' bodies over HTTP, counted as they arrive.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::{Body, HttpBody as _};
use budget::{Budget, Hold, Share, Who};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt as _;
use tokio::time::Instant;

/// What requests over HTTP take of this node, and at most of it one database's, or one request: their bodies, and what those become.
static ROOM: LazyLock<Arc<Budget>> = LazyLock::new(|| Budget::new(Share { node: 512 << 20, owner: MOST, database: MOST }));
/// No more than a quarter of the node's: whoever holds a lot can only fill half of that, and there is to be room for others beside them.
pub(crate) const MOST: usize = 128 << 20;
/// So long one waits for that.
const WAITS: Duration = Duration::from_secs(5);
/// A body has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: usize = 256 << 10;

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

/// Nothing yet, for a request with `body` to `database`. A small one gets in beside large ones that are still arriving.
pub(crate) fn place(database: &str, body: &Body) -> Hold {
    let small = body.size_hint().exact().is_some_and(|n| n <= SMALL);
    ROOM.nothing(&Who::new(database, database).with_beyond(if small { 16 << 20 } else { 0 }))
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

/// The request takes `n` bytes more.
pub(crate) async fn more(place: &mut Hold, n: usize) -> Result<(), Refused> {
    if n > 0 {
        place.join(place.wait_more(n, Instant::now() + WAITS).await?);
    }
    Ok(())
}

/// A body of at most `most` bytes.
pub(crate) async fn read(mut body: Body, most: usize, place: &mut Hold) -> Result<Bytes, Refused> {
    let (mut read, began) = (BytesMut::new(), Instant::now());
    loop {
        let until = began + ARRIVES + Duration::from_secs((read.len() / SLOWLY) as u64);
        let frame = tokio::time::timeout_at(until, body.frame()).await.map_err(|_| Refused::Slow)?;
        let Some(frame) = frame else { return Ok(read.freeze()) };
        let Ok(data) = frame.map_err(|_| Refused::Broken)?.into_data() else { continue };
        let all = read.len() + data.len();
        if all > most {
            return Err(Refused::TooLarge);
        }
        if all > place.size() {
            let room = all.next_power_of_two().max(4 << 10);
            more(place, room - place.size()).await?;
            read.reserve(room - read.len());
        }
        read.extend_from_slice(&data);
    }
}
