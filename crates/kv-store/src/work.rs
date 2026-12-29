//! Memory for whatever writes tables: flushes, merges, and transactions that are too large for memory.
//! One of them takes tens of megabytes however small its database is, so all of a node share what
//! [`crate::StoreOptions::work_bytes`] says. Each takes the most it can need before it begins, and gives it
//! back at its end; meanwhile the others wait their turn. So many that load at once take longer, not more.
//!
//! Who waits here holds up only its own database, and that only when it is far behind: commits go on
//! while a flush or a merge waits. The three kinds have parts of their own, because one may wait for
//! what another does: a merge whose upload hangs keeps no flush from freeing memory, and a
//! transaction that can't go on without its files, holding locks, doesn't stand behind merges.
//!
//! **Uploads that hang** (up to three minutes, until the storage client gives up) hold their memory, and must not
//! hold up everybody else's work. So whoever takes longer than [`LONG`] steps aside: its memory counts
//! against a part for the slow, half as much as all others together, and its turn is the next one's. That
//! is better than a share for each database: one alone may use all there is, and it also helps when many
//! databases' uploads hang. If so many do that the slow ones' part is full too, storage as a whole is in
//! trouble, and the others wait. Who stepped aside stays there until its work is done, also when its upload
//! ends a moment later: it never asks for memory again, so there is nothing it could wait for. So the most there ever is, is one and a half times `work_bytes`.

use crate::StoreOptions;
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};

const UNIT: usize = 64 << 10;
/// Unpacked blocks that a merge reads ahead, of all it reads together; and as much packed.
const AHEAD: usize = 16 << 20;
/// Work of the largest size takes two or three seconds when storage does what it should.
const LONG: Duration = Duration::from_secs(5);

pub struct Work {
    flushes: Part,
    files: Part,
    merges: Part,
    slow: Part,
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
    async fn take<'a>(&'a self, slow: &'a Part, bytes: usize) -> Turn<'a> {
        let units = bytes.div_ceil(UNIT).min(self.units as usize) as u32;
        Turn { _room: self.room.acquire_many(units).await.expect("never closed"), units, slow }
    }
}

/// Memory for one piece of work, until it's dropped.
pub struct Turn<'a> {
    _room: SemaphorePermit<'a>,
    units: u32,
    slow: &'a Part,
}

impl Turn<'_> {
    /// Do it, and step aside if it takes long.
    pub async fn run<T>(self, work: impl Future<Output = T>) -> T {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                () = tokio::time::sleep(LONG) => {}
            }
            if let Ok(_aside) = self.slow.room.try_acquire_many(self.units.min(self.slow.units)) {
                drop(self);
                return work.await;
            }
        }
    }
}

impl Work {
    pub fn new(o: &StoreOptions) -> Self {
        let quarter = o.work_bytes / 4;
        Work { flushes: Part::new(quarter), files: Part::new(quarter), merges: Part::new(o.work_bytes - 2 * quarter), slow: Part::new(o.work_bytes / 2), table: o.table_bytes, block: o.block_bytes }
    }

    /// To write `bytes` out: a table at a time, and beside it an object of large values.
    pub async fn flush(&self, bytes: usize) -> Turn<'_> {
        self.flushes.take(&self.slow, bytes.min(2 * self.table)).await
    }

    /// To put `bytes` of a transaction into a file.
    pub async fn spill(&self, bytes: usize) -> Turn<'_> {
        self.files.take(&self.slow, bytes).await
    }

    /// To make tables of `runs` of a transaction's files. `large`: so many bytes for values of their own objects. They go
    /// one after the other, so that is the largest there is, or an object of smaller ones and the next of them.
    pub async fn files(&self, runs: usize, large: usize) -> Turn<'_> {
        self.files.take(&self.slow, self.merging(runs, large)).await
    }

    pub async fn merge(&self, runs: usize, large: bool) -> Turn<'_> {
        self.merges.take(&self.slow, self.merging(runs, if large { self.table } else { 0 })).await
    }

    fn merging(&self, runs: usize, large: usize) -> usize {
        // (Each reads a few blocks at the least.)
        self.table + large + 2 * AHEAD.max(runs * LEAST * self.block)
    }

    /// How many blocks one of `runs` reads at a time.
    pub fn window(&self, runs: usize) -> usize {
        (AHEAD / self.block.max(1) / runs.max(1)).clamp(LEAST, 128)
    }
}

const LEAST: usize = 4;
