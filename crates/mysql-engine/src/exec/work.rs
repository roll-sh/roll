//! Memory and disk that statements work in. One [`Work`] a node: whatever tenants ask at once, what
//! their statements keep stays under its limits. An operator that can goes to disk before that; one
//! that can't fails its statement, and nobody else's.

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
}

impl Default for WorkOptions {
    fn default() -> Self {
        Self { memory: 1 << 30, statement_memory: 32 << 20, statement_most: 256 << 20, dir: None, disk: 64 << 30, statement_disk: 16 << 30 }
    }
}

pub struct Work {
    pub(super) options: WorkOptions,
    memory: AtomicUsize,
    disk: AtomicU64,
}

impl Work {
    pub fn new(options: WorkOptions) -> Arc<Work> {
        Arc::new(Work { options, memory: AtomicUsize::new(0), disk: AtomicU64::new(0) })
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
        let all = self.budget.work.memory.fetch_add(bytes, Relaxed) + bytes;
        if mine > o.statement_most {
            return Err(Error::new(1041, format!("Out of memory; the statement needs more than the {} MB one may have", o.statement_most >> 20)));
        }
        if all > o.memory {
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
            && (b.memory.load(Relaxed) >= o.statement_memory || b.work.memory.load(Relaxed) >= o.memory / 4 * 3)
    }

    pub fn give(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        self.budget.memory.fetch_sub(bytes, Relaxed);
        self.budget.work.memory.fetch_sub(bytes, Relaxed);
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
        let all = self.budget.work.disk.fetch_add(bytes, Relaxed) + bytes;
        if mine > o.statement_disk || all > o.disk {
            return Err(Error::new(1114, "The table '#sql' is full: the statement's temporary rows need more disk than there is for them"));
        }
        Ok(())
    }
}

impl Drop for DiskCharge {
    fn drop(&mut self) {
        self.budget.disk.fetch_sub(self.bytes, Relaxed);
        self.budget.work.disk.fetch_sub(self.bytes, Relaxed);
    }
}

pub fn row_size(row: &[Value]) -> usize {
    size_of::<Row>() + std::mem::size_of_val(row) + row.iter().map(Value::heap_size).sum::<usize>()
}
