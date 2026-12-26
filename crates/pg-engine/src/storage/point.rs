//! Point reads: the newest version of a key visible at a snapshot, read source by source
//! (memtables, then files newest first) until one holds a version.
//!
//! A `PointReader` keeps one view of the sources and, per file source, the block it read
//! last, between calls. A key that falls in a held block (ascending lookups: a nested
//! loop's inner side, an index's row fetches, a batch of them) costs a seek in that block:
//! no file search, bloom check, block index search or block cache lookup.

use super::order;
use super::sst::{BlockPos, SstReader, key_ts, user_key};
use super::{Frozen, Memtable, View};
use crate::error::Result;
use bytes::Bytes;
use std::ops::Bound;
use std::sync::Arc;

/// A version found: (commit ts, value; None a tombstone).
pub type Version = (u64, Option<Bytes>);

/// A block a source read last, and the seek key that found it: every key from that one to
/// the block's last key is in it, so a seek there needs nothing but the block. (No block:
/// none held; its buffers are kept for the next.)
#[derive(Default)]
pub(super) struct Held {
    block: Option<Arc<super::sst::Block>>,
    from: Vec<u8>,
    /// Where the last read in it stopped (the next of ascending reads starts there).
    pos: BlockPos,
}

impl Held {
    /// The block held, when `key` falls in it.
    fn holding(&mut self, key: &[u8]) -> Option<(&super::sst::Block, &mut BlockPos)> {
        let b = self.block.as_deref()?;
        (!order::cmp(&self.from, key).is_gt() && b.last_key().is_some_and(|l| !order::cmp(key, l).is_gt())).then_some((b, &mut self.pos))
    }

    /// As `holding` for the first version of a user key.
    fn holding_user(&mut self, from: &[u8]) -> Option<(&super::sst::Block, &mut BlockPos)> {
        let b = self.block.as_deref()?;
        let lo = user_key(&self.from);
        let covered = lo < from || (lo == from && self.from[lo.len()..] == [0; 8]);
        (covered && b.last_key().is_some_and(|l| user_key(l) >= from)).then_some((b, &mut self.pos))
    }

    /// Hold `block`, which `seek` found at `pos`.
    fn keep(&mut self, block: Arc<super::sst::Block>, seek: &[u8], pos: &BlockPos) {
        self.block = Some(block);
        self.from.clear();
        self.from.extend_from_slice(seek);
        self.pos.clone_from(pos);
    }
}

/// Single-key reads at one snapshot over the sources as they were when it was made (see the
/// module's comment). Made after the snapshot's commits are visible (`Store::point_reader`).
pub struct PointReader {
    view: Arc<View>,
    ts: u64,
    /// Check the last level's bloom filters too (keys that may not exist; keys an index
    /// named are in it when no newer source has them, so its filters would only cost).
    bloom_last: bool,
    /// Its store writes column blocks (`StoreOptions::colblocks`): sorted reads look in their
    /// key columns (`get_sorted_keyed`).
    cols: bool,
    bufs: Bufs,
}

/// A reader's buffers: a reader leaves them to its thread's next one (`SPARE`), so a point
/// read per statement (a unique key's probe and its row's fetch) makes none of them again.
#[derive(Default)]
struct Bufs {
    /// Per file source, by its place: the frozen sources, L0's files, then L1.
    held: Vec<Held>,
    pos: BlockPos,
    seek: Vec<u8>,
    /// `first_raw`'s candidate key.
    cand: Vec<u8>,
}

thread_local! {
    static SPARE: std::cell::RefCell<Bufs> = std::cell::RefCell::new(Bufs::default());
}

impl Drop for PointReader {
    fn drop(&mut self) {
        // (The blocks held are this reader's view's: they go with it.)
        let mut bufs = std::mem::take(&mut self.bufs);
        bufs.held.iter_mut().for_each(|h| h.block = None);
        // (Not as the thread ends: the buffers go then.)
        let _ = SPARE.try_with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                *s = bufs;
            }
        });
    }
}

/// The first of L1's files from `f` whose last key is >= `k` (`l1.len()`: none), by a gallop
/// from `f`. L1's files are sorted and don't overlap, so the test holds for a prefix of them.
/// (`get_sorted_in` walks the first two steps itself, where a batch's sorted keys mostly go,
/// and calls this past them: a SubPlan's lookup of a few keys a call walked from the first file
/// on each call, TPC-H q20's over SF1's 59 files. A binary search on every key cost the
/// batches: q02 +2.4%, q11 +3.0%.)
fn l1_from(l1: &[Arc<SstReader>], f: usize, k: &[u8]) -> usize {
    let before = |s: &Arc<SstReader>| user_key(&s.meta.last_key) < k;
    // (Every file before `lo` is before `k`.)
    let (mut lo, mut step) = (f, 1);
    loop {
        let hi = (lo + step).min(l1.len());
        if hi == lo {
            return lo;
        }
        if !before(&l1[hi - 1]) {
            return lo + l1[lo..hi - 1].partition_point(before);
        }
        (lo, step) = (hi, step * 2);
    }
}

impl PointReader {
    pub(super) fn new(view: Arc<View>, ts: u64, bloom_last: bool, cols: bool) -> PointReader {
        let mut bufs = SPARE.try_with(|s| s.try_borrow_mut().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default()).unwrap_or_default();
        bufs.held.resize_with(view.imm.len() + view.l0.len() + 1, Held::default);
        PointReader { view, ts, bloom_last, cols, bufs }
    }

    pub fn ts(&self) -> u64 {
        self.ts
    }

    /// Room for a storage key in the buffers every read writes into, made at the first
    /// read (a key grown into them entry by entry reallocated each a few times).
    fn room(&mut self) {
        let b = &mut self.bufs;
        if b.seek.capacity() == 0 {
            b.seek.reserve(KEY_ROOM);
            b.cand.reserve(KEY_ROOM);
            b.pos.reserve_key(KEY_ROOM);
        }
    }

    pub(super) fn view(&self) -> &Arc<View> {
        &self.view
    }


    /// `get_raw` in a store writing column blocks (storage format 5), for a reader that decodes
    /// rows itself: a column block's row found in its key column given as its block and row
    /// (`Found::Col`), not made; any other version's value as stored.
    #[inline(never)]
    pub fn get_raw_found(&mut self, key: &[u8]) -> Result<Option<(u64, Option<Found>)>> {
        self.room();
        let ts = self.ts;
        let b = &mut self.bufs;
        b.seek.clear();
        b.seek.extend_from_slice(key);
        b.seek.extend_from_slice(&(!ts).to_be_bytes());
        let view = &self.view;
        let bytes = |h: Option<Version>| deleted_by_range(view, key, h, ts).map(|(t, v)| (t, v.map(Found::Bytes)));
        if let Some(h) = newest_above_l1(view, key, &b.seek, &mut b.held, &mut b.pos)? {
            return Ok(bytes(Some(h)));
        }
        if view.l1.is_empty() {
            return Ok(None);
        }
        let slot = view.imm.len() + view.l0.len();
        match l1_find_col(&view.l1, b.held.get_mut(slot), key, &b.seek, &mut b.pos)? {
            Some(Some((blk, row, vts))) => match view.rdels.is_empty() {
                false if let Some(r) = view.rdels.covering(key, vts, ts) => Ok(Some((r.ts, None))),
                _ => Ok(Some((vts, Some(Found::Col(blk, row))))),
            },
            Some(None) => Ok(None),
            None => Ok(bytes(file_get(&view.l1, self.bloom_last, b.held.get_mut(slot), key, &b.seek, &mut b.pos)?)),
        }
    }

    /// The newest version of `key` visible at the reader's snapshot, range deletions applied;
    /// values as stored (out-of-line ones not put back).
    pub fn get_raw(&mut self, key: &[u8]) -> Result<Option<Version>> {
        self.room();
        let b = &mut self.bufs;
        b.seek.clear();
        b.seek.extend_from_slice(key);
        b.seek.extend_from_slice(&(!self.ts).to_be_bytes());
        let hit = newest(&self.view, key, &b.seek, self.bloom_last, &mut b.held, &mut b.pos)?;
        Ok(deleted_by_range(&self.view, key, hit, self.ts))
    }

    /// The first row visible at the reader's snapshot with a user key in [start, end) (an
    /// empty `end`: unbounded), values as stored: an equality lookup's one row, read with no
    /// merging scan (no cursor, source list or allocation per lookup). Ok(None): there is
    /// none. Err-free `Unknown` (`First::Unknown`): more than a few keys in the range had no
    /// visible version (deleted ones): a scan is cheaper.
    pub fn first_raw(&mut self, start: &[u8], end: &[u8]) -> Result<First> {
        self.room();
        if let Some(first) = self.first_in_l1(start, end)? {
            return Ok(first);
        }
        let Bufs { held, pos, seek: from, cand, .. } = &mut self.bufs;
        from.clear();
        from.extend_from_slice(start);
        let mut tries = 0;
        Ok(loop {
            if !smallest_key(&self.view, from, end, held, pos, cand)? {
                break First::None;
            }
            if !end.is_empty() && cand.as_slice() >= end {
                break First::None;
            }
            from.clear();
            from.extend_from_slice(cand);
            from.extend_from_slice(&(!self.ts).to_be_bytes());
            let hit = newest(&self.view, cand, from, true, held, pos)?;
            if let Some((_, Some(v))) = deleted_by_range(&self.view, cand, hit, self.ts) {
                break First::Row(cand.clone(), v);
            }
            tries += 1;
            if tries == FIRST_TRIES {
                break First::Unknown;
            }
            // First possible user key after this one.
            from.truncate(cand.len());
            from.push(0);
        })
    }

    /// `first_raw` with the row's value (as stored) lent to `f`, not returned: `First::Row`
    /// then holds no key and no value. When L1 alone answers (`first_in_l1`), nothing is made:
    /// an index entry's value (the row's key, made from the entry's key) was copied into a new
    /// buffer, and the key into another, for a lookup that only appends the value to its own.
    pub fn first_raw_to(&mut self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8])) -> Result<First> {
        self.room();
        if let Some(first) = self.first_in_l1_to(start, end, f)? {
            return Ok(first);
        }
        Ok(match self.first_raw(start, end)? {
            First::Row(_, v) => {
                f(&v);
                First::Row(Vec::new(), Bytes::new())
            }
            other => other,
        })
    }

    /// `first_in_l1` with the row's value lent to `f` (`first_raw_to`).
    fn first_in_l1_to(&mut self, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8])) -> Result<Option<First>> {
        let view = &*self.view;
        if ((!view.imm.is_empty() || !view.l0.is_empty()) && above_may_hold_range(view, start, end))
            || view.l1.is_empty()
            || !view.rdels.is_empty()
            || (!view.mem.is_empty() && view.mem.may_hold_range(start, end))
        {
            return Ok(None);
        }
        let ts = self.ts;
        let slot = view.imm.len() + view.l0.len();
        let Bufs { held, pos, .. } = &mut self.bufs;
        let mut first = Some(First::None);
        file_first(&view.l1, held.get_mut(slot), start, pos, &mut |block, pos| {
            let k = pos.key();
            let uk = user_key(k);
            first = if !end.is_empty() && uk >= end {
                Some(First::None)
            } else if uk < start || key_ts(k) > ts {
                None
            } else if block.is_cols() {
                // (A column block's row made alone: `value_ref` would make all of them.)
                block.value(pos).map(|v| {
                    f(&v);
                    First::Row(Vec::new(), Bytes::new())
                })
            } else {
                block.value_ref_plain(pos).map(|v| {
                    f(v);
                    First::Row(Vec::new(), Bytes::new())
                })
            };
        })?;
        Ok(first)
    }

    /// `first_raw` by one seek, when L1 is the only source that may hold a key of
    /// [start, end) (no frozen source and no L0 file with a key of the range,
    /// `above_may_hold_range`; a memtable without keys of the range's relation; no range
    /// deletion): its first entry at or after `start` is the newest version
    /// of the smallest key there, the answer when the snapshot sees it and it holds a row.
    /// None: not decided by it (a newer version, a deletion: the search above). (`first_raw`
    /// sought that entry, then sought the key's newest version again through `newest`.)
    fn first_in_l1(&mut self, start: &[u8], end: &[u8]) -> Result<Option<First>> {
        let view = &*self.view;
        if ((!view.imm.is_empty() || !view.l0.is_empty()) && above_may_hold_range(view, start, end))
            || view.l1.is_empty()
            || !view.rdels.is_empty()
            || (!view.mem.is_empty() && view.mem.may_hold_range(start, end))
        {
            return Ok(None);
        }
        let ts = self.ts;
        let slot = view.imm.len() + view.l0.len();
        let Bufs { held, pos, .. } = &mut self.bufs;
        // (No entry at or after `start`: no row, as `smallest_key` finding none.)
        let mut first = Some(First::None);
        file_first(&view.l1, held.get_mut(slot), start, pos, &mut |block, pos| {
            let k = pos.key();
            let uk = user_key(k);
            first = if !end.is_empty() && uk >= end {
                Some(First::None)
            } else if uk < start || key_ts(k) > ts {
                None
            } else {
                block.value(pos).map(|v| First::Row(uk.to_vec(), v))
            };
        })?;
        Ok(first)
    }
}

impl PointReader {
    /// The rows visible at the reader's snapshot under strictly ascending `keys`, each in
    /// its key's place (None: no row; out-of-line values put back when `resolve`): `get_raw`
    /// of each key, the L1 reads made a step at a time for the whole batch. An index's row fetches are mostly in a block each, and one read's steps (the
    /// file's block index, the block cache, the block's restarts, its entries) missed the
    /// CPU's cache one after another; here every key's block is found, then the blocks are
    /// taken from the cache, then each seek's restart is found, each step asking for the
    /// cache lines the next reads, so the misses of different keys overlap. A key in the
    /// block the key before it went to, or in the block the reader holds from its last read,
    /// is sought on from there, without a search.
    pub fn get_sorted<K: AsRef<[u8]>>(&mut self, keys: &[K], resolve: bool) -> Result<Vec<Option<Bytes>>> {
        self.get_sorted_cols(keys, resolve, None)
    }

    /// `get_sorted` for a reader of the columns `cols` marks alone (None: all): a row of a
    /// column block (storage format 5) is made of those, the others NULL, the rows of the
    /// batch's blocks made after every seek, a block's run at a time, into one buffer.
    /// (Inlined: a lookup's multi-get and the transaction's sorted get each kept it in their
    /// bodies, as before its keyed reads and the masked callers: as a call, TPC-H q09 took
    /// +0.9% more instructions, q02 / q11 / q20 +0.5%, with the switch off. In a store writing
    /// column blocks, the instance reading their key columns, `get_sorted_keyed`: with it in
    /// the one body the same queries took +0.4-0.6%.)
    #[inline(always)]
    pub fn get_sorted_cols<K: AsRef<[u8]>>(&mut self, keys: &[K], resolve: bool, cols: Option<&[bool]>) -> Result<Vec<Option<Bytes>>> {
        if self.cols {
            return self.get_sorted_keyed(keys, resolve, cols);
        }
        self.get_sorted_in::<K, false>(keys, resolve, cols)
    }

    /// `get_sorted` for a reader that decodes rows itself (a lookup join's batch, in a store
    /// writing column blocks: `Lookup::batch_cols`): a column block's row as its block and row
    /// (`Found::Col`), not made. (Through `get_sorted_keyed`, format 5's instance of the
    /// multi-get: no other is made of it.)
    #[inline(never)]
    pub fn get_sorted_found(&mut self, keys: &[&[u8]]) -> Result<Vec<Option<Found>>> {
        FOUND.with(|f| *f.borrow_mut() = Some((0..keys.len()).map(|_| None).collect()));
        let out = self.get_sorted_keyed(keys, true, None);
        let found = FOUND.with(|f| f.borrow_mut().take()).unwrap_or_default();
        Ok(out?.into_iter().zip(found).map(|(o, f)| f.or(o.map(Found::Bytes))).collect())
    }

    /// `get_sorted_cols` in a store writing column blocks: a column block's keys found in its
    /// key column (`Block::key_seek`).
    #[inline(never)]
    fn get_sorted_keyed<K: AsRef<[u8]>>(&mut self, keys: &[K], resolve: bool, cols: Option<&[bool]>) -> Result<Vec<Option<Bytes>>> {
        self.get_sorted_in::<K, true>(keys, resolve, cols)
    }

    /// `get_sorted_cols`; `C`: keys of column blocks with key columns searched there.
    #[inline(always)]
    fn get_sorted_in<K: AsRef<[u8]>, const C: bool>(&mut self, keys: &[K], resolve: bool, cols: Option<&[bool]>) -> Result<Vec<Option<Bytes>>> {
        debug_assert!(keys.windows(2).all(|w| w[0].as_ref() < w[1].as_ref()), "keys strictly ascending");
        self.room();
        let ts = self.ts;
        let mut out = vec![None; keys.len()];
        let PointReader { view, bufs, .. } = self;
        let Bufs { held, pos, seek, .. } = bufs;
        let l1 = view.l1.as_slice();
        let slot = view.imm.len() + view.l0.len();
        // (Asked once a batch: sources above the last level that hold none of its keys'
        // relation, or none of it from the first key to the last, are asked for no key.)
        let newer = (!view.mem.is_empty() || !view.imm.is_empty() || !view.l0.is_empty())
            && match (keys.first(), keys.last()) {
                (Some(lo), Some(hi)) => above_may_hold_span(view, lo.as_ref(), hi.as_ref()),
                _ => false,
            };
        // Each key: its seek key (in `seek`), a newer source's version, or where in L1 it is.
        seek.clear();
        // (Its own, not in the buffers every point read moves and drops.)
        let mut sorted: Vec<Step> = Vec::with_capacity(keys.len());
        let mut f = 0;
        // A block is needed only once, even when some intervening keys
        // were answered by newer sources. Record the first seek into it.
        let mut files: Vec<(usize, usize, usize)> = Vec::with_capacity(keys.len());
        for (i, k) in keys.iter().enumerate() {
            let k = k.as_ref();
            let at = seek.len();
            seek.extend_from_slice(k);
            seek.extend_from_slice(&(!ts).to_be_bytes());
            let s = at..seek.len();
            let sk = &seek[s.clone()];
            if newer && let Some(hit) = newest_above_l1(view, k, sk, held, pos)? {
                sorted.push(Step { seek: s, source: Source::Resolved(Some(hit)) });
                continue;
            }
            let source = if files.last().is_some_and(|&(f, b, _)| l1[f].block_holds(b, sk)) {
                Source::Block(files.len() - 1)
            } else if held.get_mut(slot).is_some_and(|h| h.holding(sk).is_some()) {
                Source::Held
            } else {
                // (The walk's first two steps here, as a batch's sorted keys mostly take them;
                // further on, a gallop.)
                let before = |f: usize| l1.get(f).is_some_and(|s| user_key(&s.meta.last_key) < k);
                if before(f) {
                    f += 1;
                    if before(f) {
                        f = l1_from(l1, f + 1, k);
                    }
                }
                match l1.get(f) {
                    Some(sst) if k >= user_key(&sst.meta.first_key) => {
                        let b = sst.find_block_batched(sk);
                        if b < sst.block_count() {
                            files.push((f, b, i));
                            Source::Block(files.len() - 1)
                        } else {
                            Source::Resolved(None)
                        }
                    }
                    _ => Source::Resolved(None),
                }
            };
            sorted.push(Step { seek: s, source });
        }
        // Keep the cache reads, restart searches and seeks in separate
        // passes so each can prefetch the cache lines for the next.
        let mut blocks = files.into_iter().map(|(f, b, first)| {
            let block = l1[f].block(b)?;
            block.prefetch_restarts();
            Ok(BatchBlock { first, start: 0, block })
        }).collect::<Result<Vec<_>>>()?;
        for b in &mut blocks {
            b.start = if C && b.block.has_keys() { KEYS } else { b.block.plan_seek(&seek[sorted[b.first].seek.clone()]) };
        }
        // The reads, in key order. Hold the last block sought for the next batch.
        let (mut pos_in, mut keep) = (None, None);
        // (Rows found in the batch's blocks, their values asked for and read after every seek:
        // a row's first byte was a miss of its own, one row after another.)
        let mut found: Vec<(usize, usize, (u32, u32))> = Vec::with_capacity(sorted.len());
        // (Rows of column blocks: the key's place, its block in `blocks`, its row.)
        let mut colrows: Vec<(usize, usize, u32)> = Vec::new();
        // (The block of the last key found in a key column and the row found: the next key in
        // that block is at or after it, `Block::key_seek_from`.)
        let mut last_col: Option<(usize, u32)> = None;
        for (i, st) in sorted.iter().enumerate() {
            let key = keys[i].as_ref();
            let sk = &seek[st.seek.clone()];
            let (block, bpos) = match st.source {
                Source::Resolved(ref hit) => {
                    if let Some((_, Some(v))) = hit.as_ref().and_then(|h| deleted_by_range(view, key, Some(h.clone()), ts)) {
                        out[i] = Some(owned(view, key, v, resolve, ts)?);
                    }
                    continue;
                }
                Source::Held => {
                    let (block, hpos) = held[slot].holding(sk).expect("a held block");
                    block.seek_on(sk, hpos);
                    (block, hpos)
                }
                Source::Block(b) => {
                    let BatchBlock { first, start, ref block } = blocks[b];
                    let block = &**block;
                    match start {
                        KEYS if C => match block.key_seek_from(sk, last_col.filter(|l| l.0 == b).map_or(0, |l| l.1 as usize)) {
                            Some((row, same, vts)) => {
                                pos_in = None;
                                last_col = Some((b, row));
                                if same && (view.rdels.is_empty() || view.rdels.covering(key, vts, ts).is_none()) {
                                    colrows.push((i, b, row));
                                }
                                continue;
                            }
                            None => {
                                block.seek(sk, pos);
                            }
                        },
                        _ if i != first && pos_in == Some(b) => block.seek_on(sk, pos),
                        _ if i != first => block.seek(sk, pos),
                        _ => {
                            keep = Some(b);
                            // A checked prediction already matched the visible key.
                            if block.seek_planned(start, sk, pos)
                                && view.rdels.is_empty()
                                && let Some(span) = block.value_span(pos)
                            {
                                found.push((i, b, span));
                                pos_in = Some(b);
                                continue;
                            }
                        }
                    }
                    pos_in = Some(b);
                    (block, &mut *pos)
                }
            };
            if bpos.index() >= block.len() {
                // (Past the block's last entry, which `find_block` doesn't leave: as `file_get`
                // reads it.)
                pos_in = None;
                if let Some((_, Some(v))) = deleted_by_range(view, key, file_get(l1, false, None, key, sk, pos)?, ts) {
                    out[i] = Some(owned(view, key, v, resolve, ts)?);
                }
                continue;
            }
            let k = bpos.key();
            if user_key(k) != key {
                continue;
            }
            let vts = key_ts(k);
            if !view.rdels.is_empty() && view.rdels.covering(key, vts, ts).is_some() {
                continue;
            }
            if let Source::Block(b) = st.source
                && let Some(span) = block.value_span(bpos)
            {
                found.push((i, b, span));
                continue;
            }
            if block.is_cols() {
                // (A column block's row (never stored out of line): made after the seeks; the
                // held block's now.)
                match st.source {
                    Source::Block(b) => colrows.push((i, b, bpos.index() as u32)),
                    _ => {
                        let mut v = Vec::new();
                        block.row_into(bpos.index() as u32, cols, &mut v);
                        out[i] = Some(Bytes::from(v));
                    }
                }
                continue;
            }
            match block.value_ref_plain(bpos) {
                None => {}
                Some(v) if resolve && super::toast::has_external(v) => {
                    let v = block.value_plain(bpos).expect("a value");
                    out[i] = Some(super::toast::resolve(view, key, v, ts)?);
                }
                Some(_) => out[i] = block.value_plain(bpos),
            }
        }
        if !colrows.is_empty() {
            // (`get_sorted_found`'s reads: the rows of column blocks handed back unmade.)
            if C && FOUND.with(|f| f.borrow().is_some()) {
                found_cols(&colrows, &blocks);
            } else {
                make_col_rows(&colrows, &blocks, cols, &mut out);
            }
        }
        for (i, b, span) in found {
            let block = &*blocks[b].block;
            out[i] = Some(match resolve && super::toast::has_external(block.span_ref(span)) {
                true => super::toast::resolve(view, keys[i].as_ref(), block.span(span), ts)?,
                false => block.span(span),
            });
        }
        // (Held for the reader's next reads: a nested loop's next outer row's keys are often
        // in it.)
        if let Some(b) = keep
            && pos_in == Some(b)
            && let Some(h) = held.get_mut(slot)
        {
            let last = &blocks[b];
            h.keep(last.block.clone(), &seek[sorted[last.first].seek.clone()], pos);
        }
        Ok(out)
    }
}

thread_local! {
    /// `get_sorted_found`'s rows of column blocks while it reads (None: not reading so): kept
    /// here, not in the reader, so format 4's instances of the multi-get stay as they were.
    static FOUND: std::cell::RefCell<Option<Vec<Option<Found>>>> = const { std::cell::RefCell::new(None) };
}

/// `get_sorted_found`'s rows of column blocks (key place, block, row), unmade, into `FOUND`.
#[cold]
#[inline(never)]
fn found_cols(colrows: &[(usize, usize, u32)], blocks: &[BatchBlock]) {
    FOUND.with(|f| {
        if let Some(fo) = f.borrow_mut().as_mut() {
            for &(i, b, row) in colrows {
                fo[i] = Some(Found::Col(blocks[b].block.clone(), row));
            }
        }
    });
}

/// `get_sorted_cols`' rows of column blocks (key place, block, row) made into one buffer, a
/// block's run at a time, each a slice of it in its key's place.
#[cold]
#[inline(never)]
fn make_col_rows(colrows: &[(usize, usize, u32)], blocks: &[BatchBlock], cols: Option<&[bool]>, out: &mut [Option<Bytes>]) {
    let (mut buf, mut ends, mut rows) = (Vec::new(), Vec::with_capacity(colrows.len()), Vec::new());
    for run in colrows.chunk_by(|a, b| a.1 == b.1) {
        rows.clear();
        rows.extend(run.iter().map(|r| r.2));
        blocks[run[0].1].block.rows_into(&rows, cols, &mut buf, &mut ends);
    }
    let all = Bytes::from(buf);
    let mut s = 0;
    for (&(i, _, _), &e) in colrows.iter().zip(&ends) {
        out[i] = Some(all.slice(s..e));
        s = e;
    }
}

/// A row a read found (`PointReader::get_raw_found`): its stored bytes, or a column block's
/// row left unmade (the reader decodes its columns from the block).
pub enum Found {
    Bytes(Bytes),
    Col(Arc<super::sst::Block>, u32),
}

/// `key` (seek key `seek`) in L1 through a column block's key column (the held block's, then the
/// file's block's): Some(Some((block, row, its commit ts))), Some(None) none at or before the seek
/// key's; None: not answered so (read it as `file_get` does). `pos` left at no entry; the
/// file's block held. (No bloom filter: the key column finds a key that isn't there.)
fn l1_find_col(ssts: &[Arc<SstReader>], mut held: Option<&mut Held>, key: &[u8], seek: &[u8], pos: &mut BlockPos) -> Result<Option<Option<(Arc<super::sst::Block>, u32, u64)>>> {
    if let Some(h) = held.as_deref_mut()
        && let Some(blk) = h.block.as_ref()
        && !order::cmp(&h.from, seek).is_gt()
        && blk.last_key().is_some_and(|l| !order::cmp(seek, l).is_gt())
        && blk.has_keys()
        && let Some((row, same, vts)) = blk.key_seek(seek)
    {
        h.pos.unset();
        return Ok(Some(same.then(|| (blk.clone(), row, vts))));
    }
    let f = ssts.partition_point(|s| user_key(&s.meta.last_key) < key);
    if let Some(sst) = ssts.get(f)
        && key >= user_key(&sst.meta.first_key)
    {
        let b = sst.find_block(seek);
        if b < sst.block_count() {
            let block = sst.block(b)?;
            if block.has_keys()
                && let Some((row, same, vts)) = block.key_seek(seek)
            {
                debug_assert!(!same || key.len() + 8 == seek.len());
                pos.unset();
                if let Some(slot) = held {
                    slot.keep(block.clone(), seek, pos);
                }
                return Ok(Some(same.then_some((block, row, vts))));
            }
        }
    }
    Ok(None)
}

/// `get_sorted_cols`' plan for a key in a column block with a key column (`Block::key_seek`).
const KEYS: usize = usize::MAX - 1;

/// The first key in a block and the entry planned for its seek. Later
/// keys in the same block can seek on from the previous position.
struct BatchBlock {
    first: usize,
    start: usize,
    block: Arc<super::sst::Block>,
}

/// One per input key, in order.
struct Step {
    seek: std::ops::Range<usize>,
    source: Source,
}

enum Source {
    /// A newer version, or no file containing the key.
    Resolved(Option<Version>),
    Held,
    /// Index in the batch's list of blocks.
    Block(usize),
}

/// A row read owned under `key`, its out-of-line values put back when `resolve`.
fn owned(view: &View, key: &[u8], v: Bytes, resolve: bool, ts: u64) -> Result<Bytes> {
    if resolve && super::toast::has_external(&v) { super::toast::resolve(view, key, v, ts) } else { Ok(v) }
}

/// The bytes a point read's key buffers are made with: a table's or an index's storage key
/// and its version fit (longer ones grow them).
const KEY_ROOM: usize = 64;

/// `PointReader::first_raw`'s answer.
#[derive(Debug, PartialEq)]
pub enum First {
    /// The row (its user key, its value as stored).
    Row(Vec<u8>, Bytes),
    None,
    /// Not found in a few tries: scan the range.
    Unknown,
}

/// Keys without a visible version `first_raw` steps over before it gives up.
const FIRST_TRIES: u32 = 4;

/// The smallest user key at or after `from` that any source of `view` holds a version of,
/// into `out` (false: none).
fn smallest_key(view: &View, from: &[u8], end: &[u8], held: &mut [Held], pos: &mut BlockPos, out: &mut Vec<u8>) -> Result<bool> {
    let mut found = false;
    let mut take = |k: &[u8]| {
        let k = user_key(k);
        if !found || k < out.as_slice() {
            out.clear();
            out.extend_from_slice(k);
            found = true;
        }
    };
    // (A key past `end` is no answer: a memtable without keys of the range's relation isn't
    // read.)
    for m in view.memtables().filter(|m| m.may_hold_range(from, end)) {
        let key = super::order::probe(from);
        let lower = Bound::Included(super::Version::of(&key));
        if let Some(e) = m.map.range::<super::Version, _>((lower, Bound::Unbounded)).next() {
            take(e.key());
        }
    }
    // (Slots as `newest` numbers them: every frozen source has one, a memtable's unused.)
    let files = view
        .imm
        .iter()
        .map(|f| match f {
            Frozen::Sst(s) => Some(std::slice::from_ref(s)),
            Frozen::Mem(_) => None,
        })
        .chain(view.l0.iter().map(|s| Some(std::slice::from_ref(s))))
        .chain(std::iter::once(Some(view.l1.as_slice())));
    let l1 = view.imm.len() + view.l0.len();
    for (slot, ssts) in files.enumerate() {
        // (A file above the last level without a key of the range isn't read.)
        if let Some(ssts) = ssts.filter(|s| !s.is_empty() && (slot == l1 || s[0].rels().may_hold_range(from, end))) {
            file_first(ssts, held.get_mut(slot), from, pos, &mut |_, p| take(p.key()))?;
        }
    }
    Ok(found)
}

/// The first entry at or after `from` in non-overlapping files in key order, to `f` (its
/// block and position; not called: none), through the block `held` keeps when `from` falls in
/// it.
fn file_first(
    ssts: &[Arc<SstReader>],
    mut held: Option<&mut Held>,
    from: &[u8],
    pos: &mut BlockPos,
    f: &mut dyn FnMut(&super::sst::Block, &BlockPos),
) -> Result<()> {
    if let Some((block, hpos)) = held.as_deref_mut().and_then(|h| h.holding_user(from)) {
        // (From where the last read in the block stopped.)
        block.seek_on(from, hpos);
        while hpos.index() < block.len() && user_key(hpos.key()) < from {
            block.step(hpos);
        }
        if hpos.index() < block.len() {
            f(block, hpos);
        }
        return Ok(());
    }
    // A different relation or index usually decides the order in one
    // word. Only compare bytes belonging to the user on either side.
    let first_file = match from.first_chunk::<8>() {
        Some(prefix) => ssts.partition_point(|s| {
            let last = user_key(&s.meta.last_key);
            match last.first_chunk::<8>() {
                Some(p) if p != prefix => p < prefix,
                _ => last < from,
            }
        }),
        None => ssts.partition_point(|s| user_key(&s.meta.last_key) < from),
    };
    for sst in &ssts[first_file.min(ssts.len())..] {
        let first = sst.user_block(from);
        for b in first..sst.block_count() {
            let block = sst.block(b)?;
            block.seek_prefix(from, pos);
            while pos.index() < block.len() && user_key(pos.key()) < from {
                block.step(pos);
            }
            if pos.index() >= block.len() {
                continue;
            }
            f(&block, pos);
            if b == first
                && let Some(slot) = held
            {
                // The caller has consumed this position. Keep it for the next
                // probe and reuse the previous position's buffers as scratch.
                slot.block = Some(block);
                slot.from.clear();
                slot.from.extend_from_slice(from);
                slot.from.extend_from_slice(&[0; 8]);
                std::mem::swap(&mut slot.pos, pos);
            }
            return Ok(());
        }
    }
    Ok(())
}

/// `hit` with the range deletions of `view` applied: a version one hides reads as the
/// deletion's tombstone.
pub(super) fn deleted_by_range(view: &View, key: &[u8], hit: Option<Version>, ts: u64) -> Option<Version> {
    match hit {
        Some((vts, _)) if !view.rdels.is_empty() => match view.rdels.covering(key, vts, ts) {
            Some(r) => Some((r.ts, None)),
            None => hit,
        },
        _ => hit,
    }
}

/// The newest version of `key` at or before the version `seek` names (`key | !ts`), before
/// range deletions. `held` keeps each file source's last block (an empty slice: none kept).
pub(super) fn newest(
    view: &View,
    key: &[u8],
    seek: &[u8],
    bloom_last: bool,
    held: &mut [Held],
    pos: &mut BlockPos,
) -> Result<Option<Version>> {
    if let Some(hit) = mem_get(&view.mem, key, seek) {
        return Ok(Some(hit));
    }
    let mut slot = 0;
    for f in &view.imm {
        let hit = match f {
            Frozen::Mem(m) => mem_get(m, key, seek),
            Frozen::Sst(s) => above_get(s, held.get_mut(slot), key, seek, pos)?,
        };
        if hit.is_some() {
            return Ok(hit);
        }
        slot += 1;
    }
    for s in &view.l0 {
        if let Some(hit) = above_get(s, held.get_mut(slot), key, seek, pos)? {
            if s.meta.overlap {
                return newest_overlapping(view, key, seek, pos);
            }
            return Ok(Some(hit));
        }
        slot += 1;
    }
    if view.l1.is_empty() {
        return Ok(None);
    }
    file_get(&view.l1, bloom_last, held.get_mut(slot), key, seek, pos)
}

/// `newest`'s version (`seek` names `key`'s newest) from the sources that may hold one
/// committed after `ts`: the memtable, the frozen memtables and files whose newest version
/// is. A version found after `ts` is `key`'s newest; one at or before it, or none, says no
/// version is after `ts`.
pub(super) fn newest_after(view: &View, key: &[u8], seek: &[u8], ts: u64) -> Result<Option<Version>> {
    if let Some(hit) = mem_get(&view.mem, key, seek) {
        return Ok(Some(hit));
    }
    let newer = |s: &SstReader| s.meta.commit_ts.unwrap_or(s.meta.max_ts) > ts;
    let mut pos = BlockPos::default();
    for f in &view.imm {
        let hit = match f {
            // (A frozen memtable takes no more commits: its newest is final.)
            Frozen::Mem(m) if m.max_ts.load(std::sync::atomic::Ordering::Acquire) > ts => mem_get(m, key, seek),
            Frozen::Sst(s) if newer(s) => above_get(s, None, key, seek, &mut pos)?,
            _ => None,
        };
        if hit.is_some() {
            return Ok(hit);
        }
    }
    for s in view.l0.iter().filter(|s| newer(s)) {
        if let Some(hit) = above_get(s, None, key, seek, &mut pos)? {
            if s.meta.overlap {
                return newest_overlapping(view, key, seek, &mut pos);
            }
            return Ok(Some(hit));
        }
    }
    let f = view.l1.partition_point(|s| user_key(&s.meta.last_key) < key);
    match view.l1.get(f) {
        Some(s) if newer(s) => file_get(std::slice::from_ref(s), true, None, key, seek, &mut pos),
        _ => Ok(None),
    }
}

/// `newest`'s version from the sources newer than L1 (None: none of them has one).
fn newest_above_l1(view: &View, key: &[u8], seek: &[u8], held: &mut [Held], pos: &mut BlockPos) -> Result<Option<Version>> {
    if let Some(hit) = mem_get(&view.mem, key, seek) {
        return Ok(Some(hit));
    }
    let mut slot = 0;
    for f in &view.imm {
        let hit = match f {
            Frozen::Mem(m) => mem_get(m, key, seek),
            Frozen::Sst(s) => above_get(s, held.get_mut(slot), key, seek, pos)?,
        };
        if hit.is_some() {
            return Ok(hit);
        }
        slot += 1;
    }
    for s in &view.l0 {
        if let Some(hit) = above_get(s, held.get_mut(slot), key, seek, pos)? {
            if s.meta.overlap {
                return newest_overlapping(view, key, seek, pos);
            }
            return Ok(Some(hit));
        }
        slot += 1;
    }
    Ok(None)
}

/// Two legacy L1 files can contain versions of the same key if
/// an earlier compaction missed one file's range. Compare the actual
/// versions on a hit in an input detached from that level.
#[cold]
fn newest_overlapping(view: &View, key: &[u8], seek: &[u8], pos: &mut BlockPos) -> Result<Option<Version>> {
    let mut newest = file_get(&view.l1, false, None, key, seek, pos)?;
    for s in &view.l0 {
        if let Some(hit) = above_get(s, None, key, seek, pos)?
            && newest.as_ref().is_none_or(|v| v.0 < hit.0)
        {
            newest = Some(hit);
        }
    }
    Ok(newest)
}

/// `file_get` of one file above the last level (a frozen source's, an L0 file): a key of a
/// relation the file holds no key of, or before or after its keys of it (`Rels`), asks
/// neither the file's filter nor a block.
#[inline]
fn above_get(s: &Arc<SstReader>, held: Option<&mut Held>, key: &[u8], seek: &[u8], pos: &mut BlockPos) -> Result<Option<Version>> {
    if !s.rels().may_hold_key(key) {
        return Ok(None);
    }
    file_get(std::slice::from_ref(s), true, held, key, seek, pos)
}

/// Whether a frozen source or an L0 file of `view` may hold a user key in [start, end) (the
/// active memtable is the caller's to ask): a frozen memtable by its relations, a file by
/// its keys of the range's relation (`Rels::may_hold_range`).
#[inline(never)]
fn above_may_hold_range(view: &View, start: &[u8], end: &[u8]) -> bool {
    view.imm.iter().any(|f| match f {
        Frozen::Mem(m) => !m.is_empty() && m.may_hold_range(start, end),
        Frozen::Sst(s) => s.rels().may_hold_range(start, end),
    }) || view.l0.iter().any(|s| s.rels().may_hold_range(start, end))
}

/// Whether a source of `view` above the last level may hold a user key from `lo` to `hi`
/// (both included; a sorted batch's first and last key): a memtable by its relations, a file
/// by its keys of theirs (`Rels::may_hold_span`).
#[inline(never)]
fn above_may_hold_span(view: &View, lo: &[u8], hi: &[u8]) -> bool {
    view.memtables().any(|m| !m.is_empty() && m.may_hold_span(lo, hi))
        || view.imm.iter().any(|f| matches!(f, Frozen::Sst(s) if s.rels().may_hold_span(lo, hi)))
        || view.l0.iter().any(|s| s.rels().may_hold_span(lo, hi))
}

fn mem_get(m: &Memtable, key: &[u8], seek: &[u8]) -> Option<Version> {
    if m.is_empty() || !m.may_hold_key(key) {
        return None;
    }
    m.map
        .range::<super::Version, _>((Bound::Included(super::Version::of(seek)), Bound::Unbounded))
        .next()
        .filter(|e| user_key(e.key()) == key)
        .map(|e| (key_ts(e.key()), e.value().clone()))
}

/// The version `seek` finds of `key` in non-overlapping files in key order (one file, or
/// L1), through the block `held` keeps when the key falls in it.
fn file_get(
    ssts: &[Arc<SstReader>],
    bloom: bool,
    mut held: Option<&mut Held>,
    key: &[u8],
    seek: &[u8],
    pos: &mut BlockPos,
) -> Result<Option<Version>> {
    let found = |block: &super::sst::Block, pos: &mut BlockPos| {
        block.seek(seek, pos);
        if pos.index() >= block.len() {
            return None;
        }
        let k = pos.key();
        Some((user_key(k) == key).then(|| (key_ts(k), block.value(pos))))
    };
    if let Some((block, hpos)) = held.as_deref_mut().and_then(|h| h.holding(seek)) {
        // (From where the last read in the block stopped.)
        block.seek_on(seek, hpos);
        if hpos.index() < block.len() {
            let k = hpos.key();
            return Ok((user_key(k) == key).then(|| (key_ts(k), block.value(hpos))));
        }
    }
    let f = match ssts.len() {
        1 => 0,
        _ => ssts.partition_point(|s| user_key(&s.meta.last_key) < key),
    };
    let Some(sst) = ssts.get(f) else { return Ok(None) };
    if key < user_key(&sst.meta.first_key) || key > user_key(&sst.meta.last_key) || bloom && !sst.may_contain(key) {
        return Ok(None);
    }
    let first = sst.find_block(seek);
    for b in first..sst.block_count() {
        let block = sst.block(b)?;
        let Some(hit) = found(&block, pos) else { continue };
        // (Kept only as `find_block` found it: then `seek` is a lower bound of its keys'.)
        if b == first
            && let Some(slot) = held.as_deref_mut()
        {
            slot.keep(block, seek, pos);
        }
        return Ok(hit);
    }
    Ok(None)
}
