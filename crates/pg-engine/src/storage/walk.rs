//! A key range's rows read from the last level alone, one range after another.
//!
//! A nested loop's inner index scan and a probe's keys read through an index
//! (`exec::lookup`, `exec::scan::probe_keys`) read thousands of small ranges of one index, in
//! ascending order: a few entries each, next to one another in a file of the last level. A
//! merging scan (`Scan::reseek`, `Scan::next_value`) sets up its sources again for each range
//! and picks the smallest head for each entry, about 1,500 instructions an entry where the
//! last level is the only source. `EntryWalk` reads such a range where it lies: a seek in
//! the block the range before ended in, then the block's entries one after another.
//!
//! Only when the last level alone holds the range's keys (`EntryWalk::range` says whether it
//! read it): no source above it, a memtable, a frozen source or an L0 file, has a key of the
//! range (`EntryWalk::above_clear`: each one's next key at or after the range's start is
//! looked up once and kept, so ranges that follow one another ask a source nothing until
//! they pass that key), no range deletion is pending, and the store doesn't write column
//! blocks (storage format 5 reads its blocks its own way). Every other range is the
//! merging scan's, as before.

use super::cache::CachedBlock;
use super::{Frozen, Memtable, View};
use super::sst::{BlockPos, key_ts, user_key};
use crate::error::Result;
use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Ranges walks have read (counted as a walk is dropped; tests check which path ran).
pub static RANGES: AtomicU64 = AtomicU64::new(0);

/// Ranges read from the last level at one snapshot (see the module's comment), over the
/// sources as they were when it was made (`Store::entry_walk`).
pub struct EntryWalk {
    view: Arc<View>,
    ts: u64,
    /// The block the last range ended in (None: none read yet, or the level's end): the file
    /// of the last level, its block, the place in it.
    file: usize,
    idx: usize,
    block: Option<CachedBlock>,
    pos: BlockPos,
    /// The user key whose newest visible version the walk has passed.
    decided: Vec<u8>,
    /// Per source above the last level (the memtable, the frozen sources, L0's files, in that
    /// order), keys it is known to hold no version of (`Gap`; None: not looked up yet).
    above: Vec<Option<Gap>>,
    /// Its store writes column blocks: no range is read here.
    cols: bool,
    /// Ranges read (`RANGES`).
    ranges: u64,
}

/// Keys a source holds no version of: every user key from `from` up to `to` (None: to its
/// end). A version written to the memtable since is past the walk's snapshot.
struct Gap {
    from: Vec<u8>,
    to: Option<Vec<u8>>,
}

/// The user key of the first entry of memtable `m` at or after `start` (None: none).
fn mem_next(m: &Memtable, start: &[u8]) -> Option<Vec<u8>> {
    m.map.range::<[u8], _>((Bound::Included(start), Bound::Unbounded)).next().map(|e| user_key(e.key()).to_vec())
}

/// The user key of the first entry of file `f` at or after `start` (None: none).
fn file_next(f: &super::sst::SstReader, start: &[u8]) -> Result<Option<Vec<u8>>> {
    if f.meta.last_key.as_slice() < start {
        return Ok(None);
    }
    let mut pos = BlockPos::default();
    for i in f.find_block(start)..f.block_count() {
        let b = f.block(i)?;
        b.seek(start, &mut pos);
        if pos.index() < b.len() {
            return Ok(Some(user_key(pos.key()).to_vec()));
        }
    }
    Ok(None)
}

impl Drop for EntryWalk {
    fn drop(&mut self) {
        if self.ranges > 0 {
            RANGES.fetch_add(self.ranges, Ordering::Relaxed);
        }
    }
}

impl super::Store {
    /// A reader of key ranges from the last level at snapshot `ts` (made after the
    /// snapshot's commits are visible, as `point_reader`).
    pub fn entry_walk(&self, ts: u64) -> EntryWalk {
        let view = self.view();
        let above = (0..1 + view.imm.len() + view.l0.len()).map(|_| None).collect();
        EntryWalk { view, ts, file: 0, idx: 0, block: None, pos: BlockPos::default(), decided: Vec::new(), above, cols: self.opts.colblocks, ranges: 0 }
    }
}

impl EntryWalk {
    /// Whether no source above the last level holds a version of a key in [start, end): each
    /// source's first key at or after `start` is at or past `end` (kept as the source's `Gap`
    /// for the ranges after this one; user keys are prefix-free, so every key of the range
    /// sorts between the two). A key there, a version the snapshot doesn't see too: false.
    fn above_clear(&mut self, start: &[u8], end: &[u8]) -> Result<bool> {
        let view = &*self.view;
        for (i, gap) in self.above.iter_mut().enumerate() {
            if let Some(g) = gap
                && g.from.as_slice() <= start
                && g.to.as_deref().is_none_or(|t| end <= t)
            {
                continue;
            }
            let next = match i.checked_sub(1) {
                None if view.mem.is_empty() || !view.mem.may_hold_range(start, end) => continue,
                None => mem_next(&view.mem, start),
                Some(j) => match (view.imm.get(j), j.checked_sub(view.imm.len()).and_then(|k| view.l0.get(k))) {
                    (Some(Frozen::Mem(m)), _) if m.is_empty() || !m.may_hold_range(start, end) => continue,
                    (Some(Frozen::Mem(m)), _) => mem_next(m, start),
                    // (Where the file's relations' first and last keys say its next key is at
                    // the earliest, when that is past the range: kept as a seek's answer.)
                    (Some(Frozen::Sst(f)), _) | (None, Some(f)) => match f.rels().clear_from(start) {
                        Some(to) if to.as_deref().is_none_or(|t| end <= t) => to,
                        _ => file_next(f, start)?,
                    },
                    (None, None) => continue,
                },
            };
            if next.as_deref().is_some_and(|k| k < end) {
                return Ok(false);
            }
            *gap = Some(Gap { from: start.to_vec(), to: next });
        }
        Ok(true)
    }

    /// The values of the rows visible at the snapshot with a user key in [start, end)
    /// (`end` not empty), in key order, each lent to `f` until it says false (enough): what
    /// `Scan::next_value` of `Store::scan` of the range gives. Ok(false): not read here (a
    /// source above the last level has a key of the range, or a range deletion is pending),
    /// `f` not called.
    pub fn range(&mut self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8]) -> bool) -> Result<bool> {
        if self.cols || !self.view.rdels.is_empty() || end.is_empty() || !self.above_clear(start, end)? {
            return Ok(false);
        }
        let view = &*self.view;
        let l1 = &view.l1;
        // The first entry at or after `start`: in the block held when `start` falls in it past
        // its first entry (at the first, the block before could hold the range's start).
        let held = match &self.block {
            Some(b) if b.last_key().is_some_and(|l| l >= start) => {
                b.seek_on(start, &mut self.pos);
                self.pos.index() > 0
            }
            _ => false,
        };
        if !held {
            self.block = None;
            self.file = l1.partition_point(|s| s.meta.last_key.as_slice() < start);
            if let Some(sst) = l1.get(self.file) {
                self.idx = sst.find_block(start);
                if self.idx < sst.block_count() {
                    let b = sst.block(self.idx)?;
                    b.seek(start, &mut self.pos);
                    self.block = Some(b);
                }
            }
        }
        // (No key decided: a user key is never empty.)
        self.decided.clear();
        let mut first = true;
        loop {
            if !self.block.as_ref().is_some_and(|b| self.pos.index() < b.len()) {
                // (The next block, of this file or the next.)
                if self.block.take().is_some() {
                    self.idx += 1;
                }
                let Some(sst) = l1.get(self.file) else { break };
                if self.idx >= sst.block_count() {
                    self.file += 1;
                    self.idx = 0;
                    continue;
                }
                let b = sst.block(self.idx)?;
                b.at(0, &mut self.pos);
                self.block = Some(b);
                continue;
            }
            let b = self.block.as_ref().expect("at an entry");
            let k = self.pos.key();
            let uk = user_key(k);
            if uk >= end {
                break;
            }
            // (A key `start` extends sorts before it with its versions after it: the merging
            // scan's to pass. Only the range's first entry can be one.)
            if first && uk < start {
                return Ok(false);
            }
            first = false;
            // (Not a version the snapshot doesn't see, nor an older one of a key decided.)
            if key_ts(k) <= self.ts && uk != self.decided.as_slice() {
                self.decided.clear();
                self.decided.extend_from_slice(uk);
                let more = match b.is_cols() || b.external(&self.pos) {
                    // (None: deleted.)
                    false => b.value_ref_plain(&self.pos).is_none_or(&mut *f),
                    true => odd(view, b, &self.pos, self.ts, f)?,
                };
                if !more {
                    break;
                }
            }
            b.step(&mut self.pos);
        }
        self.ranges += 1;
        Ok(true)
    }
}

/// `f` of the value at `pos` of `b` where it isn't a plain block's inline value: a row with
/// values stored out of line (put back, as `Store::scan` reads it), or a column block's row
/// (one a store wrote while it wrote them).
#[cold]
#[inline(never)]
fn odd(view: &View, b: &super::sst::Block, pos: &BlockPos, ts: u64, f: &mut dyn FnMut(&[u8]) -> bool) -> Result<bool> {
    let Some(v) = b.value(pos) else { return Ok(true) };
    if super::toast::has_external(&v) {
        return Ok(f(&super::toast::resolve(view, user_key(pos.key()), v, ts)?));
    }
    Ok(f(&v))
}

#[cfg(test)]
mod tests {
    use crate::storage::{Store, StoreOptions};
    use bytes::Bytes;

    /// Ranges of an index's entries read by the walk are what a scan of each gives, in
    /// ascending, repeated and descending order of the ranges, across blocks and files,
    /// with versions the snapshot doesn't see, deleted keys and keys without an entry; with
    /// another source that may hold the range's keys the walk reads nothing.
    #[test]
    fn ranges_as_a_scan_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { memtable_bytes: 1 << 20, sync: false, ..Default::default() }).unwrap();
        // (Index entries: an 8-byte relation prefix, a 4-byte key, a row key; the value the
        // row key. 300 keys, key k with k % 7 entries.)
        let entry = |k: u32, r: u32| [b"\x00\x00\x00\x07\x00\x00\x00\x02".as_slice(), &k.to_be_bytes(), &r.to_be_bytes()].concat();
        let start = |k: u32| entry(k, 0)[..12].to_vec();
        let rows: Vec<(Vec<u8>, Option<Bytes>)> =
            (0..300u32).flat_map(|k| (0..k % 7).map(move |r| (k, r))).map(|(k, r)| (entry(k, r), Some(Bytes::from(format!("row {k} {r} {}", "x".repeat(40)))))).collect();
        store.commit(rows, |_| Ok(())).unwrap();
        // Deleted keys and new versions, then everything into the last level.
        let old = store.visible_ts();
        store.commit(vec![(entry(10, 1), None), (entry(11, 0), Some(Bytes::from_static(b"new 11 0"))), (entry(200, 2), None)], |_| Ok(())).unwrap();
        store.commit(vec![(entry(11, 0), Some(Bytes::from_static(b"newer 11 0")))], |_| Ok(())).unwrap();
        store.flush_memtables().unwrap();
        store.compact().unwrap();
        let end = |k: u32| crate::storage::keys::prefix_end(&start(k));
        let scanned = |k: u32, ts: u64| -> Vec<Vec<u8>> {
            let (s, e) = (start(k), end(k));
            let mut it = store.scan(&s, &e, ts);
            let mut out = Vec::new();
            while let Some(v) = it.next_value(<[u8]>::to_vec) {
                out.push(v.unwrap());
            }
            out
        };
        let walked = |w: &mut super::EntryWalk, k: u32| -> Option<Vec<Vec<u8>>> {
            let (s, e) = (start(k), end(k));
            let mut out = Vec::new();
            w.range(&s, &e, &mut |v| {
                out.push(v.to_vec());
                true
            })
            .unwrap()
            .then_some(out)
        };
        let keys: Vec<u32> = (0..300).chain([5, 5, 299, 12, 11, 10, 0, 254, 3]).collect();
        for ts in [store.visible_ts(), old] {
            let mut w = store.entry_walk(ts);
            let mut read = 0;
            for &k in &keys {
                let got = walked(&mut w, k).expect("the last level alone holds the range");
                assert_eq!(got, scanned(k, ts), "key {k} at {ts}");
                read += got.len();
            }
            assert!(read > 800, "{read}");
        }
        assert_eq!(walked(&mut store.entry_walk(store.visible_ts()), 11).unwrap()[0], b"newer 11 0".to_vec());
        assert_eq!(walked(&mut store.entry_walk(store.visible_ts()), 10).unwrap().len(), 2);
        // A reader that has enough stops the range; the next one reads on.
        let mut w = store.entry_walk(store.visible_ts());
        for k in [20, 20, 21, 27, 26] {
            let (s, e) = (start(k), end(k));
            let mut one = Vec::new();
            assert!(w.range(&s, &e, &mut |v| {
                one.push(v.to_vec());
                false
            })
            .unwrap());
            assert_eq!(one, scanned(k, store.visible_ts())[..1.min((k % 7) as usize)], "key {k}");
        }
        // Writes to the relation since, in the memtable and then in an L0 file: a range one of
        // them has a key of is the merging scan's, the others are still read here.
        store.commit(vec![(entry(40, 9), Some(Bytes::from_static(b"added"))), (entry(120, 0), None)], |_| Ok(())).unwrap();
        for flushed in [false, true] {
            if flushed {
                store.flush_memtables().unwrap();
            }
            let ts = store.visible_ts();
            let mut w = store.entry_walk(ts);
            for k in [38, 39, 40, 41, 42, 119, 120, 121, 5, 299, 40] {
                match walked(&mut w, k) {
                    Some(got) => assert_eq!(got, scanned(k, ts), "key {k}, flushed {flushed}"),
                    None => assert!(k == 40 || k == 120, "key {k}, flushed {flushed}: not read"),
                }
            }
            assert_eq!(walked(&mut w, 40), None, "flushed {flushed}");
            assert_eq!(walked(&mut w, 120), None, "flushed {flushed}");
            assert_eq!(scanned(40, ts).len(), 6);
        }
        // (A snapshot before the writes doesn't see them: their keys' ranges are still left
        // to the scan, which passes the newer versions.)
        assert_eq!(walked(&mut store.entry_walk(old), 40), None);
    }
}
