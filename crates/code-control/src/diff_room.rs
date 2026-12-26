//! The memory a node's diffs may take at once (`reads.rs`): a compare's patches can be as large as
//! both sides of its files, and several large ones together could be more than a node has.
//!
//! Each piece of work takes its files' bytes from a lane: small ones share one, large ones another,
//! so a commit's page never waits behind a compare of two releases. One larger than its whole lane
//! has the lane to itself.
//!
//! Which files differ is large too between two trees far apart, before any of them is read. Those
//! comparisons and the pages of commits that large take turns ([`DiffRoom::turn`]). READMEs and
//! notebooks take turns of their own to be drawn ([`DiffRoom::draw`]).

use crate::{Error, Result};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Work of up to this many bytes is small.
const SMALL: u64 = 4 << 20;
/// What the small ones, and the large ones, may take at once.
const SMALL_LANE: u64 = 64 << 20;
const LARGE_LANE: u64 = 256 << 20;
/// Changes that take more than this ([`code_store::change_bytes`], some 17,000 files) wait their
/// turn: a commit's take one, and every one past [`ALL`]; a comparison takes every one, for how
/// large it is isn't known before.
pub(crate) const LONG: usize = 16 << 20;
const ALL: usize = 128 << 20;
/// A commit whose record is longer than this takes every turn, before it's read: a deleted file
/// is a few bytes there.
pub(crate) const LONG_RECORD: usize = 2 << 20;
/// A README, and a notebook, of more bytes than these is a long one ([`DiffRoom::draw`]).
pub(crate) const LONG_README: usize = 128 << 10;
pub(crate) const LONG_NOTEBOOK: usize = 256 << 10;
const TURNS: u32 = 2;
/// How many READMEs and notebooks are drawn at once: short ones, and long ones.
const DRAWN: usize = 8;
const LONG_DRAWN: usize = 3;

/// What happens when there's no room for a while.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Full {
    /// A 503 after this long (a read: it can be asked again).
    Refuse(Duration),
    /// None after this long: the answer to a write that's done goes without its patches, for it
    /// mustn't fail or hold its repository's handoff.
    Without(Duration),
}

pub(crate) const READ: Full = Full::Refuse(Duration::from_secs(5));
pub(crate) const WRITTEN: Full = Full::Without(Duration::from_secs(5));
/// A README's: it's shown as its source then.
pub(crate) const PLAIN: Full = Full::Without(Duration::from_secs(5));

/// This node's.
pub(crate) static ROOM: DiffRoom = DiffRoom::new();

pub(crate) struct DiffRoom {
    /// A permit is a KiB.
    small: Semaphore,
    large: Semaphore,
    turns: Semaphore,
    drawn: Semaphore,
    long_drawn: Semaphore,
}

impl DiffRoom {
    const fn new() -> DiffRoom {
        DiffRoom { small: Semaphore::const_new((SMALL_LANE >> 10) as usize), large: Semaphore::const_new((LARGE_LANE >> 10) as usize), turns: Semaphore::const_new(TURNS as usize), drawn: Semaphore::const_new(DRAWN), long_drawn: Semaphore::const_new(LONG_DRAWN) }
    }

    /// Room for work on `bytes`, held until it's dropped (`None`: there was none, [`Full::Without`]).
    pub(crate) async fn take(&self, bytes: u64, full: Full) -> Result<Option<SemaphorePermit<'_>>> {
        let (lane, all) = if bytes <= SMALL { (&self.small, SMALL_LANE) } else { (&self.large, LARGE_LANE) };
        Self::wait(lane, (bytes.min(all).div_ceil(1 << 10)) as u32, full).await
    }

    /// A turn for work that takes `bytes`, held until it's dropped (`None`: none
    /// came free, [`Full::Without`]).
    pub(crate) async fn turn(&self, bytes: usize, full: Full) -> Result<Option<SemaphorePermit<'_>>> {
        Self::wait(&self.turns, if bytes > ALL { TURNS } else { 1 }, full).await
    }

    /// A turn to draw a README or notebook, held until it's dropped. A short one never waits
    /// behind `long` ones.
    pub(crate) async fn draw(&self, long: bool, full: Full) -> Result<Option<SemaphorePermit<'_>>> {
        Self::wait(if long { &self.long_drawn } else { &self.drawn }, 1, full).await
    }

    async fn wait(lane: &Semaphore, permits: u32, full: Full) -> Result<Option<SemaphorePermit<'_>>> {
        let turn = lane.acquire_many(permits);
        let (Full::Refuse(wait) | Full::Without(wait)) = full;
        match (tokio::time::timeout(wait, turn).await, full) {
            (Ok(got), _) => got.map(Some).map_err(|e| Error::Internal(e.into())),
            (Err(_), Full::Without(_)) => Ok(None),
            (Err(_), Full::Refuse(_)) => Err(Error::Unavailable("this server is busy with other large diffs; try again in a moment".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn long_comparisons_take_turns() {
        let room = DiffRoom::new();
        let soon = Full::Refuse(Duration::from_millis(50));
        let first = room.turn(LONG + 1, soon).await.unwrap();
        let second = room.turn(LONG + 1, soon).await.unwrap();
        assert!(matches!(room.turn(LONG + 1, soon).await, Err(Error::Unavailable(_))));
        assert!(room.turn(LONG + 1, Full::Without(Duration::from_millis(50))).await.unwrap().is_none(), "a write's answer never fails");
        drop(first);
        assert!(matches!(room.turn(ALL + 1, soon).await, Err(Error::Unavailable(_))), "the largest has every turn");
        drop(second);
        let all = room.turn(ALL + 1, soon).await.unwrap();
        assert!(room.draw(true, soon).await.unwrap().is_some(), "a README never waits behind them");
        drop(all);
        let mut long = Vec::new();
        for _ in 0..LONG_DRAWN {
            long.push(room.draw(true, soon).await.unwrap());
        }
        assert!(matches!(room.draw(true, soon).await, Err(Error::Unavailable(_))));
        assert!(room.draw(false, soon).await.unwrap().is_some(), "a short one never waits behind long ones");
    }

    #[tokio::test]
    async fn large_diffs_wait_their_turn_and_small_ones_never_behind_them() {
        let room = DiffRoom::new();
        let soon = Full::Refuse(Duration::from_millis(50));
        // Larger than the whole lane: alone in it.
        let huge = room.take(LARGE_LANE * 4, soon).await.unwrap();
        match room.take(SMALL + 1, soon).await {
            Err(Error::Unavailable(_)) => {}
            other => panic!("no room for a second large one: {:?}", other.map(|_| ())),
        }
        assert!(room.take(SMALL + 1, Full::Without(Duration::from_millis(50))).await.unwrap().is_none(), "a write's answer never fails");
        // With one more large one waiting too, a commit's page goes on.
        let (next, small) = tokio::join!(room.take(LARGE_LANE, Full::Refuse(Duration::from_secs(20))), async {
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
