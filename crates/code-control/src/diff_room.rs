//! The memory a node's diffs may take at once (`reads.rs`): a compare's patches can be as large as
//! both sides of its files, and several large ones together could be more than a node has.
//!
//! Each piece of work takes its files' bytes from a lane: small ones share one, large ones another,
//! so a commit's page never waits behind a compare of two releases. One larger than its whole lane
//! has the lane to itself.

use crate::{Error, Result};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Work of up to this many bytes is small.
const SMALL: u64 = 4 << 20;
/// What the small ones, and the large ones, may take at once.
const SMALL_LANE: u64 = 64 << 20;
const LARGE_LANE: u64 = 256 << 20;
/// How long a reader waits for room before a 503.
pub(crate) const WAIT: Duration = Duration::from_secs(5);

/// This node's.
pub(crate) static ROOM: DiffRoom = DiffRoom::new();

pub(crate) struct DiffRoom {
    /// A permit is a KiB.
    small: Semaphore,
    large: Semaphore,
}

impl DiffRoom {
    const fn new() -> DiffRoom {
        DiffRoom { small: Semaphore::const_new((SMALL_LANE >> 10) as usize), large: Semaphore::const_new((LARGE_LANE >> 10) as usize) }
    }

    /// Room for work on `bytes`, held until it's dropped. `wait`: at most this long, then a 503
    /// (`None` for the answer to a write that's done: it waits its turn).
    pub(crate) async fn take(&self, bytes: u64, wait: Option<Duration>) -> Result<SemaphorePermit<'_>> {
        let (lane, all) = if bytes <= SMALL { (&self.small, SMALL_LANE) } else { (&self.large, LARGE_LANE) };
        let turn = lane.acquire_many((bytes.min(all).div_ceil(1 << 10)) as u32);
        let got = match wait {
            Some(d) => tokio::time::timeout(d, turn).await.map_err(|_| Error::Unavailable("this server is busy with other large diffs; try again in a few seconds".into()))?,
            None => turn.await,
        };
        got.map_err(|e| Error::Internal(e.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_diffs_wait_their_turn_and_small_ones_never_behind_them() {
        let room = DiffRoom::new();
        let soon = Some(Duration::from_millis(50));
        // Larger than the whole lane: alone in it.
        let huge = room.take(LARGE_LANE * 4, soon).await.unwrap();
        match room.take(SMALL + 1, soon).await {
            Err(Error::Unavailable(_)) => {}
            other => panic!("no room for a second large one: {:?}", other.map(|_| ())),
        }
        // With one more large one waiting too, a commit's page goes on.
        let (next, small) = tokio::join!(room.take(LARGE_LANE, Some(Duration::from_secs(20))), async {
            let small = room.take(SMALL, soon).await;
            drop(huge);
            small
        });
        assert!(small.is_ok(), "a small one isn't stuck behind them");
        assert!(next.is_ok(), "the next large one, once the first is done");
        // A lane is all there again once its work is dropped.
        drop((next, small));
        assert!(room.take(LARGE_LANE, soon).await.is_ok() && room.take(0, soon).await.is_ok());
    }
}
