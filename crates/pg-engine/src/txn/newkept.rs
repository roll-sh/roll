//! What indexes keep of the rows a transaction made (`exec::byrow`), held back until something has to see it: written as
//! any other, one more write a row through the buffer, the log and the store was a quarter of an INSERT.
//!
//! Nothing reads these but `byrow`, a key at a time, and a new row's key is greater than every one before it. So they are
//! appended to a list for each index, looked up there, and go in together (`settle_new_kept`): a savepoint, which must find
//! them written before it, a deletion of their range, PREPARE, and memory; the commit takes them as they are
//! (`take_new_kept`). A transaction that spills writes many as a run of its own.

use super::{TxnState, spill};
use crate::error::Result;
use bytes::Bytes;

/// An index's: its keys' first bytes (`byrow::prefix`), then each key's rest and its value.
struct List {
    prefix: Vec<u8>,
    data: Vec<u8>,
    /// Where each begins in `data`, and the lengths of its key's rest and its value.
    ents: Vec<(u32, u32, u32)>,
}

impl List {
    fn tail(&self, i: usize) -> &[u8] {
        let (at, k, _) = self.ents[i];
        &self.data[at as usize..(at + k) as usize]
    }
    fn value(&self, i: usize) -> &[u8] {
        let (at, k, v) = self.ents[i];
        &self.data[(at + k) as usize..(at + k + v) as usize]
    }
    fn find(&self, tail: &[u8]) -> Option<usize> {
        let i = self.ents.partition_point(|&(at, k, _)| &self.data[at as usize..(at + k) as usize] < tail);
        (i < self.ents.len() && self.tail(i) == tail).then_some(i)
    }
}

#[derive(Default)]
pub(super) struct NewKept {
    lists: Vec<List>,
}

/// From this many on, an index's go in as a run where the transaction has runs already, or these are too many for its
/// buffer. (A commit that has a run writes everything else as runs too, `link_fresh_buffer`: dearer for one that hasn't.)
const RUN: usize = 256;

/// How many went in as runs (tests).
#[doc(hidden)]
pub static NEW_KEPT_RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl TxnState {
    /// The value `put` appends, under the key `prefix` and `tail`: of a row this transaction makes now, whose key was never
    /// used.
    pub fn keep_new(&mut self, prefix: &[u8], tail: &[u8], put: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        let i = match self.new_kept.lists.iter().position(|l| l.prefix == prefix) {
            Some(i) => i,
            None => {
                self.new_kept.lists.push(List { prefix: prefix.to_vec(), data: Vec::new(), ents: Vec::new() });
                self.new_kept.lists.len() - 1
            }
        };
        let l = &mut self.new_kept.lists[i];
        if l.ents.len().checked_sub(1).is_some_and(|last| l.tail(last) >= tail) {
            // (Not in order: a row id handed out before the last one's.)
            let mut v = Vec::new();
            put(&mut v);
            return self.put_fresh([prefix, tail].concat(), v);
        }
        let at = l.data.len();
        l.data.extend_from_slice(tail);
        put(&mut l.data);
        l.ents.push((at as u32, tail.len() as u32, (l.data.len() - at - tail.len()) as u32));
        if l.data.len() >= self.entry_deletes_run_bytes() {
            self.settle_new_kept()?;
        }
        Ok(())
    }

    /// What `keep_new` holds under the key `prefix` and `tail`.
    pub fn new_kept(&self, prefix: &[u8], tail: &[u8]) -> Option<&[u8]> {
        let l = self.new_kept.lists.iter().find(|l| l.prefix == prefix)?;
        l.find(tail).map(|i| l.value(i))
    }

    /// Whether it holds any of the table whose keys begin with `table`'s first four bytes.
    pub(super) fn has_new_kept(&self, table: &[u8]) -> bool {
        self.new_kept.lists.iter().any(|l| !l.ents.is_empty() && l.prefix.get(..4) == table.get(..4))
    }

    /// They go in, where any are held.
    pub fn settle_new_kept(&mut self) -> Result<()> {
        if self.new_kept.lists.is_empty() {
            return Ok(());
        }
        let mut lists = std::mem::take(&mut self.new_kept.lists);
        lists.sort_by(|a, b| a.prefix.cmp(&b.prefix));
        for l in lists {
            let end = crate::storage::keys::prefix_end(&l.prefix);
            let runs = self.runs.is_some() || l.data.len() >= self.entry_deletes_run_bytes() / 2;
            if !runs || l.ents.len() < RUN || !self.index_runs_direct(&l.prefix, &end)? {
                self.buffer_new_kept(&l);
                continue;
            }
            let (cid, ts) = (self.write_cid, self.position() as u64);
            let dir = self.db.store.spill_dir().join(self.id.to_string());
            let runs: &mut spill::Runs = Self::runs_in(&mut self.runs, dir, &self.rdels, self.db.store.compress());
            let mut run = runs.fresh_run(cid, ts, false)?;
            let mut key = l.prefix.clone();
            for i in 0..l.ents.len() {
                key.truncate(l.prefix.len());
                key.extend_from_slice(l.tail(i));
                run.push(&key, [l.value(i), &[]])?;
            }
            runs.add_fresh_run(run)?;
            NEW_KEPT_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.maybe_spill()
    }

    /// `settle_new_kept` before a savepoint: into the buffer, whatever its size (the next write spills it).
    pub(super) fn buffer_all_new_kept(&mut self) {
        for l in std::mem::take(&mut self.new_kept.lists) {
            self.buffer_new_kept(&l);
        }
    }

    fn buffer_new_kept(&mut self, l: &List) {
        for i in 0..l.ents.len() {
            self.record([&l.prefix[..], l.tail(i)].concat(), Some(Bytes::copy_from_slice(l.value(i))), true);
        }
    }

    /// They go to a commit's writes (one that has no runs).
    pub(super) fn take_new_kept(&mut self, writes: &mut Vec<(Vec<u8>, Option<Bytes>)>) {
        for l in std::mem::take(&mut self.new_kept.lists) {
            writes.reserve(l.ents.len());
            let data = Bytes::from(l.data);
            for (at, k, v) in l.ents {
                let (at, end) = (at as usize, (at + k) as usize);
                let mut key = Vec::with_capacity(l.prefix.len() + k as usize);
                key.extend_from_slice(&l.prefix);
                key.extend_from_slice(&data[at..end]);
                writes.push((key, Some(data.slice(end..end + v as usize))));
            }
        }
    }

    /// Those held are of rows made since the last savepoint: they go with them.
    pub(super) fn drop_new_kept(&mut self) {
        self.new_kept.lists.clear();
    }
}
