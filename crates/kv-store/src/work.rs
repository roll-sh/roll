//! Memory for whatever writes tables: flushes, merges, and transactions that are too large for memory.
//! One of them takes tens of megabytes however small its database is, so all of a node share what
//! [`crate::StoreOptions::work_bytes`] says. Each takes the most it can need before it begins, and gives it
//! back at its end; meanwhile the others wait their turn. So many that load at once take longer, not more.
//!
//! Who waits here holds up only its own database, and that only when it is far behind: commits go on
//! while a flush or a merge waits. The three kinds have parts of their own, because one may wait for
//! what another does: a merge whose upload hangs keeps no flush from freeing memory, and a
//! transaction that can't go on without its files, holding locks, doesn't stand behind merges.

use crate::StoreOptions;
use tokio::sync::{Semaphore, SemaphorePermit};

const UNIT: usize = 64 << 10;
/// Unpacked blocks that a merge reads ahead, of all it reads together; and as much packed.
const AHEAD: usize = 16 << 20;

pub struct Work {
    flushes: Part,
    files: Part,
    merges: Part,
    table: usize,
    block: usize,
}

struct Part {
    units: u32,
    room: Semaphore,
}

impl Part {
    fn new(bytes: usize) -> Self {
        let units = (bytes / UNIT).clamp(1, u32::MAX as usize >> 4) as u32;
        Part { units, room: Semaphore::new(units as usize) }
    }

    /// In the order they came. Who needs more than there is gets all of it, alone.
    async fn take(&self, bytes: usize) -> SemaphorePermit<'_> {
        let n = bytes.div_ceil(UNIT).min(self.units as usize) as u32;
        self.room.acquire_many(n).await.expect("never closed")
    }
}

impl Work {
    pub fn new(o: &StoreOptions) -> Self {
        let quarter = o.work_bytes / 4;
        Work { flushes: Part::new(quarter), files: Part::new(quarter), merges: Part::new(o.work_bytes - 2 * quarter), table: o.table_bytes, block: o.block_bytes }
    }

    /// To write `bytes` out: a table at a time, and beside it an object of large values.
    pub async fn flush(&self, bytes: usize) -> SemaphorePermit<'_> {
        self.flushes.take(bytes.min(2 * self.table)).await
    }

    /// To put `bytes` of a transaction into a file.
    pub async fn spill(&self, bytes: usize) -> SemaphorePermit<'_> {
        self.files.take(bytes).await
    }

    /// To make tables of `runs` of a transaction's files. `large`: with values of their own objects.
    pub async fn files(&self, runs: usize, large: bool) -> SemaphorePermit<'_> {
        self.files.take(self.merging(runs, large)).await
    }

    pub async fn merge(&self, runs: usize, large: bool) -> SemaphorePermit<'_> {
        self.merges.take(self.merging(runs, large)).await
    }

    fn merging(&self, runs: usize, large: bool) -> usize {
        // (Each reads a few blocks at the least.)
        self.table * (1 + usize::from(large)) + 2 * AHEAD.max(runs * LEAST * self.block)
    }

    /// How many blocks one of `runs` reads at a time.
    pub fn window(&self, runs: usize) -> usize {
        (AHEAD / self.block.max(1) / runs.max(1)).clamp(LEAST, 128)
    }
}

const LEAST: usize = 4;
