//! Requests' bodies over HTTP, counted as they arrive.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use budget::{Budget, Hold, Share, Who};
use bytes::{Bytes, BytesMut};
use http_body_util::BodyExt as _;
use tokio::time::Instant;

/// What requests' bodies take of this node.
static ROOM: LazyLock<Arc<Budget>> = LazyLock::new(|| Budget::new(Share { node: 512 << 20, owner: 192 << 20, database: 192 << 20 }));
/// So long one waits for that.
const WAITS: Duration = Duration::from_secs(5);
/// A body has arrived so long after it began, and a second later for each [`SLOWLY`] of it: a slow line takes its time.
const ARRIVES: Duration = Duration::from_secs(60);
const SLOWLY: usize = 32 << 10;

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

/// Nothing yet, for a request to `database`.
pub(crate) fn place(database: &str) -> Hold {
    ROOM.nothing(&Who::new(database, database))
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
