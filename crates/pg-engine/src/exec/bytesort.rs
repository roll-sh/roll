//! Rows, each some bytes under a key, put in the order of their keys within so much memory: sorted runs in a file past it
//! (`blockfile`), merged as they are read.

use super::ExecCtx;
use super::blockfile::{BlockFile, Records};
use super::sizing::btest::key_prefix;
use crate::error::Result;

/// A row held: where its key begins in the data and where its bytes do, and end; with the key's first bytes.
struct Held {
    prefix: [u64; 2],
    key: usize,
    row: usize,
    end: usize,
}

pub struct ByteSort {
    data: Vec<u8>,
    held: Vec<Held>,
    limit: usize,
    file: BlockFile,
    runs: Vec<(u64, u64)>,
    n: usize,
}

/// The least a run has: with less memory there would be hundreds of them, each read through a buffer of its own.
const LEAST: usize = 4 << 20;

impl ByteSort {
    pub fn new(limit: usize, ctx: &ExecCtx) -> Result<ByteSort> {
        Ok(ByteSort { data: Vec::new(), held: Vec::new(), limit: limit.max(LEAST), file: BlockFile::create(ctx)?, runs: Vec::new(), n: 0 })
    }

    /// `row` (its parts one after the other) under `key`, which no other row has.
    pub fn push(&mut self, key: &[u8], row: [&[u8]; 2]) -> Result<()> {
        let at = self.data.len();
        self.data.extend_from_slice(key);
        let from = self.data.len();
        row.iter().for_each(|part| self.data.extend_from_slice(part));
        let p = key_prefix(key);
        self.held.push(Held { prefix: [(p >> 64) as u64, p as u64], key: at, row: from, end: self.data.len() });
        self.n += 1;
        if self.data.len() + self.held.len() * size_of::<Held>() > self.limit {
            self.spill()?;
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.n
    }

    fn sort(&mut self) {
        let data = &self.data;
        let key = |h: &Held| &data[h.key..h.row];
        crate::sort::radix_sort_by(&mut self.held, |h| h.prefix, |a, b| a.prefix.cmp(&b.prefix).then_with(|| key(a).cmp(key(b))));
    }

    fn spill(&mut self) -> Result<()> {
        self.sort();
        let start = self.file.mark()?;
        for h in self.held.drain(..) {
            self.file.push(|b| {
                b.extend_from_slice(&((h.row - h.key) as u32).to_le_bytes());
                b.extend_from_slice(&self.data[h.key..h.end]);
            })?;
        }
        self.data.clear();
        self.runs.push((start, self.file.mark()?));
        Ok(())
    }

    /// Each row, in the order of the keys.
    pub fn each(mut self, mut f: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        if self.runs.is_empty() {
            self.sort();
            return self.held.iter().try_for_each(|h| f(&self.data[h.row..h.end]));
        }
        if !self.held.is_empty() {
            self.spill()?;
        }
        (self.data, self.held) = (Vec::new(), Vec::new());
        let mut heap = std::collections::BinaryHeap::with_capacity(self.runs.len());
        for (start, end) in std::mem::take(&mut self.runs) {
            let mut run = Run { rows: self.file.read(start, end)?, now: Vec::new(), key: 0 };
            if run.advance()? {
                heap.push(run);
            }
        }
        while let Some(mut first) = heap.peek_mut() {
            f(&first.now[first.key..])?;
            if !first.advance()? {
                std::collections::binary_heap::PeekMut::pop(first);
            }
        }
        Ok(())
    }
}

/// A run being read: its row now, `key` bytes of key first.
struct Run {
    rows: Records,
    now: Vec<u8>,
    key: usize,
}

impl Run {
    /// On to the next row (false: there is none).
    fn advance(&mut self) -> Result<bool> {
        let Some(row) = self.rows.next()? else { return Ok(false) };
        let (key, bytes) = row.split_first_chunk::<4>().ok_or_else(|| crate::error::internal("a sorted row without its key"))?;
        self.key = u32::from_le_bytes(*key) as usize;
        self.now.clear();
        self.now.extend_from_slice(bytes);
        Ok(true)
    }
}

/// The run with the lowest key is the greatest: a heap gives that first.
impl Ord for Run {
    fn cmp(&self, o: &Run) -> std::cmp::Ordering {
        o.now[..o.key].cmp(&self.now[..self.key])
    }
}

impl PartialOrd for Run {
    fn partial_cmp(&self, o: &Run) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl PartialEq for Run {
    fn eq(&self, o: &Run) -> bool {
        self.cmp(o).is_eq()
    }
}

impl Eq for Run {}
