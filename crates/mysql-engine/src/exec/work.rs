//! Memory and disk that statements work in. One [`Work`] a node: whatever tenants ask at once, what
//! their statements keep stays under its limits. Within it each owner can have a share
//! ([`Work::share`]), and within that each database has one, so that one of them can't take all there
//! is. An operator that can goes to disk before a limit is met; one that can't fails its statement.

use mysql_types::{Error, Result, Row, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Clone, Debug)]
pub struct WorkOptions {
    /// All statements' together.
    pub memory: usize,
    /// A statement that keeps this much goes to disk with more.
    pub statement_memory: usize,
    /// The most a statement gets for what can't go to disk.
    pub statement_most: usize,
    /// Where files go. They have no names there, so that a crash leaves none. `None`: no disk, and
    /// a statement fails at `statement_most`.
    pub dir: Option<PathBuf>,
    pub disk: u64,
    pub statement_disk: u64,
    /// A database's part of `memory` and `disk`, whoever's it is.
    pub database_memory: usize,
    pub database_disk: u64,
}

impl Default for WorkOptions {
    fn default() -> Self {
        Self { memory: 1 << 30, statement_memory: 32 << 20, statement_most: 256 << 20, dir: None, disk: 64 << 30, statement_disk: 16 << 30, database_memory: 384 << 20, database_disk: 24 << 30 }
    }
}

pub struct Work {
    pub(super) options: WorkOptions,
    memory: AtomicUsize,
    disk: AtomicU64,
    /// What this is a share of.
    of: Option<Arc<Work>>,
}

impl Work {
    pub fn new(options: WorkOptions) -> Arc<Work> {
        Arc::new(Work { options, memory: AtomicUsize::new(0), disk: AtomicU64::new(0), of: None })
    }

    /// A part of it with limits of its own: what is kept there counts here too.
    pub fn share(self: &Arc<Work>, memory: usize, disk: u64) -> Arc<Work> {
        let options = WorkOptions { memory: memory.min(self.options.memory), disk: disk.min(self.options.disk), ..self.options.clone() };
        Arc::new(Work { options, memory: AtomicUsize::new(0), disk: AtomicU64::new(0), of: Some(self.clone()) })
    }

    pub(crate) fn database(self: &Arc<Work>) -> Arc<Work> {
        self.share(self.options.database_memory, self.options.database_disk)
    }

    /// This one, and those it is a share of.
    fn all(&self) -> impl Iterator<Item = &Work> {
        std::iter::successors(Some(self), |w| w.of.as_deref())
    }

    /// Count them, everywhere before anything is refused: whoever counted gives all of it back.
    fn take(&self, bytes: usize) -> bool {
        self.all().fold(true, |fits, w| w.memory.fetch_add(bytes, Relaxed) + bytes <= w.options.memory && fits)
    }

    fn take_disk(&self, bytes: u64) -> bool {
        self.all().fold(true, |fits, w| w.disk.fetch_add(bytes, Relaxed) + bytes <= w.options.disk && fits)
    }

    /// Three quarters of some limit are used.
    fn is_short(&self) -> bool {
        self.all().any(|w| w.memory.load(Relaxed) >= w.options.memory / 4 * 3)
    }

    /// What is kept now: bytes in memory, and on disk.
    pub fn used(&self) -> (usize, u64) {
        (self.memory.load(Relaxed), self.disk.load(Relaxed))
    }
}

/// One statement's share.
pub struct Budget {
    pub(super) work: Arc<Work>,
    memory: AtomicUsize,
    disk: AtomicU64,
}

impl Budget {
    pub fn new(work: Arc<Work>) -> Arc<Budget> {
        Arc::new(Budget { work, memory: AtomicUsize::new(0), disk: AtomicU64::new(0) })
    }
}

/// An operator keeps too little to be worth a file.
const LEAST: usize = 256 << 10;

/// What one operator keeps in memory, for as long as it does: dropped, it is given back.
pub struct Charge {
    pub(super) budget: Arc<Budget>,
    bytes: usize,
}

impl Charge {
    pub fn new(budget: &Arc<Budget>) -> Charge {
        Charge { budget: budget.clone(), bytes: 0 }
    }

    pub fn add(&mut self, bytes: usize) -> Result<()> {
        let o = &self.budget.work.options;
        self.bytes += bytes;
        let mine = self.budget.memory.fetch_add(bytes, Relaxed) + bytes;
        let fits = self.budget.work.take(bytes);
        if mine > o.statement_most {
            return Err(Error::new(1041, format!("Out of memory; the statement needs more than the {} MB one may have", o.statement_most >> 20)));
        }
        if !fits {
            return Err(Error::new(1041, "Out of memory; statements running now have all there is, try again in a moment"));
        }
        Ok(())
    }

    pub fn row(&mut self, row: &[Value]) -> Result<()> {
        self.add(row_size(row))
    }

    /// It is time to go to disk with what this operator keeps.
    pub fn is_full(&self) -> bool {
        let (o, b) = (&self.budget.work.options, &self.budget);
        o.dir.is_some() && self.bytes >= LEAST.min(o.statement_memory)
            && (b.memory.load(Relaxed) >= o.statement_memory || b.work.is_short())
    }

    pub fn give(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        self.budget.memory.fetch_sub(bytes, Relaxed);
        self.budget.work.all().for_each(|w| drop(w.memory.fetch_sub(bytes, Relaxed)));
    }

    pub fn clear(&mut self) {
        self.give(self.bytes);
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The same of a file.
pub struct DiskCharge {
    budget: Arc<Budget>,
    bytes: u64,
}

impl DiskCharge {
    pub fn new(budget: &Arc<Budget>) -> DiskCharge {
        DiskCharge { budget: budget.clone(), bytes: 0 }
    }

    pub fn add(&mut self, bytes: u64) -> Result<()> {
        let o = &self.budget.work.options;
        self.bytes += bytes;
        let mine = self.budget.disk.fetch_add(bytes, Relaxed) + bytes;
        let fits = self.budget.work.take_disk(bytes);
        if mine > o.statement_disk || !fits {
            return Err(Error::new(1114, "The table '#sql' is full: the statement's temporary rows need more disk than there is for them"));
        }
        Ok(())
    }
}

impl Drop for DiskCharge {
    fn drop(&mut self) {
        self.budget.disk.fetch_sub(self.bytes, Relaxed);
        self.budget.work.all().for_each(|w| drop(w.disk.fetch_sub(self.bytes, Relaxed)));
    }
}

pub fn row_size(row: &[Value]) -> usize {
    size_of::<Row>() + std::mem::size_of_val(row) + row.iter().map(Value::heap_size).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_share_cannot_take_what_is_the_others() {
        let node = Work::new(WorkOptions { memory: 100, ..WorkOptions::default() });
        let (a, b) = (node.share(60, 0), node.share(60, 0));
        let of = |w: &Arc<Work>| Charge::new(&Budget::new(w.clone()));
        let (mut x, mut y) = (of(&a), of(&b));
        assert!(x.add(60).is_ok() && y.add(40).is_ok());
        // Its own share is used up; and the node has no more for the other, which has some left.
        assert!(of(&a).add(1).is_err() && of(&b).add(1).is_err());
        assert_eq!((node.used().0, a.used().0, b.used().0), (100, 60, 40));
        drop(x);
        assert!(y.add(20).is_ok() && y.add(1).is_err());
        drop(y);
        assert_eq!((node.used().0, a.used().0, b.used().0), (0, 0, 0));
    }
}
