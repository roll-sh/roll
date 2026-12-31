//! Multi-version LSM store for one database.
//!
//! Every stored key is `user_key | !commit_ts` (big-endian), so versions of a key sit together,
//! newest first, and a snapshot read is a single seek. Sources are ordered by age (memtable,
//! frozen memtables, L0 newest first, then L1), so the first source holding a visible version
//! of a key has the newest one.

pub mod batch;
pub mod cache;
pub mod colblock;
pub mod cols;
mod dead;
pub mod discard;
mod dirlock;
pub mod durable;
pub mod fileio;
mod hot;
mod order;
use order::{MemKey, Version};
pub mod keys;
pub mod point;
#[cfg(feature = "powerloss")]
pub mod powerloss;
pub mod rdel;
mod remote;
pub mod rewrite;
mod rels;
pub mod row;
pub mod sst;
pub mod toast;
pub mod wal;
pub mod walk;

use crate::error::{Result, internal};
use bytes::Bytes;
use cache::{BlockCache, CachedBlock};
#[cfg(test)]
use crossbeam_skiplist::SkipMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sst::{SstMeta, SstReader, SstWriter, key_ts, user_key};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use tracing::{debug, info, warn};
use wal::WalWriter;
use crate::counter::Padded;

/// The store directory's subdirectory for transactions' spilled writes.
const SPILL_DIR: &str = "spill";

/// Spilled runs linked into their commits as they were (`Store::link_run`; tests check).
pub static LINKED_RUNS: AtomicU64 = AtomicU64::new(0);

/// Rows bare counts over scans with column blocks among their sources counted
/// (`Scan::fill_count_cols`; tests check which path ran).
pub static COUNT_COLS: AtomicU64 = AtomicU64::new(0);

/// Column-block runs `Cursor::run_into_cols` took with a stop (another source's head or the
/// range's end; tests).
#[cfg(test)]
static COL_RUN_WITH_STOP: AtomicU64 = AtomicU64::new(0);

/// Column-block runs `Cursor::run_into_cols_ov` took with the other sources' entries as a list
/// (tests).
#[cfg(test)]
static COL_RUN_WITH_OV: AtomicU64 = AtomicU64::new(0);

/// The table a key is of, for `Store::untouched`: its first 4 bytes, a range deletion's
/// marker's those of the range's start.
fn key_table(k: &[u8]) -> u32 {
    let k = if rdel::is_marker(k) { &k[rdel::PREFIX.len()..] } else { k };
    k.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Invalidate heap measures only for writes to rows or their out-of-line values.
/// Retiring a range marker after compaction changes no visible row; index-only writes
/// likewise leave the measured heap alone.
fn unwatch_written(watched: &mut HashMap<u32, u64>, key: &[u8], value: Option<&[u8]>) {
    if rdel::is_marker(key) {
        if let Some(end) = value {
            let start = &key[rdel::PREFIX.len()..];
            watched.retain(|table, _| {
                let rows = keys::index_prefix(*table, 0);
                let rows_end = keys::prefix_end(&rows);
                end <= rows.as_slice() || start >= rows_end.as_slice()
            });
        }
    } else if toast::is_row_key(key) || toast::is_value_key(key) {
        // (A table or two is watched: their ids are compared, a commit's every key isn't
        // hashed for the map.)
        let t = key_table(key);
        if watched.len() > 8 || watched.keys().any(|&w| w == t) {
            watched.remove(&t);
        }
    }
}

/// Bytes a compaction's output holds before it may end where a table's or an index's keys
/// end (`part_ends`).
const PART_MIN: u64 = 256 << 10;

/// How long a compaction at the L0 trigger waits for the newest commit it merges to be seen
/// by every snapshot (`Store::wait_unpinned`).
const PIN_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// L0 is merged into one L0 file rather than into L1 while the L1 files it would be merged
/// with hold more than this many times its bytes (`Store::merge_l0`).
const L0_MERGE_RATIO: u64 = 2;

/// Deletions in L0 that make a compaction due before the file count does (`deletions_due`).
const DELETIONS_MIN: u64 = 1 << 16;

/// Whether L0's files hold `DELETIONS_MIN` deletions or more, an eighth or more of the
/// entries of the L1 files their ranges meet (a bulk DELETE's, of a table and its indexes):
/// every scan of those ranges merges each one with the row or entry it deletes until a
/// compaction drops both, however few files L0 has.
fn deletions_due(l0: &[Arc<SstReader>], l1: &[Arc<SstReader>]) -> bool {
    let deletes: u64 = l0.iter().map(|s| s.meta.deletes).sum();
    if deletes < DELETIONS_MIN {
        return false;
    }
    let meets = |s: &SstReader| {
        l0.iter().any(|f| {
            f.meta.deletes > 0
                && user_key(&s.meta.last_key) >= user_key(&f.meta.first_key)
                && user_key(&s.meta.first_key) <= user_key(&f.meta.last_key)
        })
    };
    let under: u64 = l1.iter().filter(|s| meets(s)).map(|s| s.live_entries()).sum();
    deletes * 8 >= under
}

/// A compaction's outputs as it writes them (`Store::compact_within`): each entry of its inputs
/// in key order, every version (`entry`), and blocks of its L1 inputs copied as they are
/// (`copy_blocks`).
struct Compacted<'a> {
    store: &'a Store,
    view: &'a View,
    /// The L1 files left in place, in key order: an output ends before each.
    kept: &'a [Arc<SstReader>],
    horizon: u64,
    discarded: discard::Filter,
    writer: Option<SstWriter>,
    outputs: Vec<SstMeta>,
    /// The user key of the last entry taken (or of a copied block's last), whether there was
    /// one, and whether a version of it at or before the horizon was kept.
    cur_user: Vec<u8>,
    started: bool,
    kept_old: bool,
    /// The first 8 bytes of the last key the writer took, and how many: `part_ends`.
    part: ([u8; 8], usize),
    /// The next of `kept` the outputs reach.
    next_kept: usize,
    /// Blocks copied.
    copied: usize,
}

/// A compaction that fails (a full disk) takes the outputs it had finished along: no manifest
/// names them, and each attempt's stayed until the store was opened again.
impl Drop for Compacted<'_> {
    fn drop(&mut self) {
        for m in &self.outputs {
            let _ = durable::remove_file(&sst::sst_path(&self.store.dir, m.id));
        }
    }
}

/// What a compaction made that the manifest doesn't name yet, removed again when it fails
/// before the manifest does: its output files and the dead-entry sets it wrote (`mark_dead`).
struct Unnamed<'a> {
    dir: &'a Path,
    files: Vec<u64>,
    sets: Vec<Arc<SstReader>>,
}

impl Unnamed<'_> {
    /// The manifest names them.
    fn named(&mut self) {
        self.files.clear();
        self.sets.clear();
    }
}

impl Drop for Unnamed<'_> {
    fn drop(&mut self) {
        for id in &self.files {
            let _ = durable::remove_file(&sst::sst_path(self.dir, *id));
        }
        // (With its last reader.)
        self.sets.iter().for_each(|r| r.mark_dead_obsolete());
    }
}

impl Compacted<'_> {
    /// Entry `k` (a storage key) of an input, in key order: written, or dropped when no one
    /// reads it any more. (Called through a reference from the merge and its zipped blocks:
    /// one body.)
    /// `from`: the id of the L1 input it was read from (`SstWriter::add_from`).
    #[inline(never)]
    fn entry(&mut self, k: &[u8], v: Option<&[u8]>, from: Option<u64>) -> Result<()> {
        let uk = user_key(k);
        let ts = key_ts(k);
        let first_version = !self.started || !sst::short_eq(&self.cur_user, uk);
        if first_version {
            self.started = true;
            self.cur_user.clear();
            self.cur_user.extend_from_slice(uk);
            self.kept_old = false;
        }
        // (Discarded: no one reads it any more.)
        if self.discarded.drops(uk) {
            return Ok(());
        }
        // (Deleted with its range before anyone still reading: its older versions too.)
        if !self.view.rdels.is_empty() && self.view.rdels.covering(uk, ts, self.horizon).is_some() {
            return Ok(());
        }
        if ts <= self.horizon {
            if self.kept_old {
                return Ok(());
            }
            self.kept_old = true;
            // L1 is the bottom level, so a tombstone nobody can see past can go.
            if v.is_none() {
                return Ok(());
            }
        }
        // Only split between user keys: a key's versions all in one L1 file, as point
        // reads look for them (`point::newest` reads the one file whose range has the key).
        if first_version {
            self.end_before(uk, uk, false)?;
        }
        if self.writer.is_none() {
            self.writer = Some(self.store.sst_writer(self.store.next_id.fetch_add(1, Ordering::Relaxed), true)?);
        }
        self.writer.as_mut().unwrap().add_from(k, v, from)?;
        if first_version || self.part.1 == 0 {
            self.set_part(uk);
        }
        Ok(())
    }

    fn set_part(&mut self, uk: &[u8]) {
        self.part = match uk.first_chunk::<8>() {
            Some(p) => (*p, 8),
            None => {
                let mut p = [0u8; 8];
                p[..uk.len()].copy_from_slice(uk);
                (p, uk.len())
            }
        };
    }

    /// Whether the output ends before user key `uk`, whose keys from `first` on come next:
    /// past a file left in place, at its target size, or where a table's or an index's keys
    /// end (`part_ends`).
    fn would_end(&self, first: &[u8], uk: &[u8]) -> bool {
        let past_kept = self.next_kept < self.kept.len() && sst::short_cmp(user_key(&self.kept[self.next_kept].meta.first_key), first).is_lt();
        self.writer.as_ref().is_some_and(|w| {
            past_kept || w.approx_size() >= self.store.opts.target_file_bytes || part_ends(w, &self.part.0[..self.part.1], uk)
        })
    }

    /// `would_end` (or `end`), and the output finished if so. (Past a file left in place: no key
    /// of an input is in its range, so `first` is past all of it.)
    fn end_before(&mut self, first: &[u8], uk: &[u8], end: bool) -> Result<()> {
        let end = end || self.would_end(first, uk);
        #[cfg(test)]
        let end = end || tests::split_pairs(self.writer.as_ref(), uk);
        while self.next_kept < self.kept.len() && sst::short_cmp(user_key(&self.kept[self.next_kept].meta.first_key), first).is_lt() {
            self.next_kept += 1;
        }
        if end {
            let w = self.writer.take().unwrap();
            self.outputs.push(w.finish()?);
        }
        Ok(())
    }

    /// The L1 input's blocks next in key order (of `merge`'s source `li`, none of the block
    /// read yet) copied into the output as they are stored, while each is one the compaction
    /// would write unchanged: a clean block (`sst::CleanBlocks`: one version of each key, no
    /// deletion) without dead entries, of a file no range deletion or discarded range meets
    /// (`Copies`), whose range holds no key of the other inputs (every one of their heads is
    /// past its last user key; what they had before it was taken before the block's first
    /// key), within one table's or index's keys. Its entries are then what a full rewrite
    /// writes: each key's one version is its newest, kept at or after the horizon, and not a
    /// deletion. The output takes the file's dictionary and bloom filter (`SstWriter::adopt`)
    /// when it wrote no block yet; one that has another's ends once it holds `PART_MIN` bytes
    /// (and writes the block again before that). Only the blocks a batch of UPDATEs meets are
    /// read and written again (HANDOFF "Short write transactions, round 13").
    fn copy_blocks(&mut self, merge: &mut Merge, li: usize, copies: &mut Copies) -> Result<()> {
        loop {
            let Some((fi, b)) = merge.sources[li].unread_block() else { return Ok(()) };
            // (A block stretched for the block before ends where it ends.)
            if let Some(w) = &mut self.writer {
                w.stretch(false);
            }
            let Some(c) = copies.files[fi].as_mut() else { return Ok(()) };
            let f = c.file.clone();
            if !c.clean.get(b) || f.dead().is_some_and(|d| d.block(b).is_some()) {
                return Ok(());
            }
            let ulast = user_key(f.block_last_key(b));
            for j in 0..li {
                merge.sources[j].fill()?;
                if merge.sources[j].head_key().is_some_and(|k| user_key(k) <= ulast) {
                    return Ok(());
                }
            }
            // (Every key of the block is past `ufirst`; its first key's 8 bytes are the last
            // key's when these are.)
            let ufirst = if b == 0 { user_key(&f.meta.first_key) } else { user_key(f.block_last_key(b - 1)) };
            if !sst::short_eq(&ufirst[..ufirst.len().min(8)], &ulast[..ulast.len().min(8)]) {
                return Ok(());
            }
            let mut end = self.would_end(ufirst, ulast);
            if !end && let Some(w) = &mut self.writer {
                // (An output that took another file's dictionary, or trained its own, ends here
                // once it holds `PART_MIN` bytes, and the next one takes this file's: else the
                // rest of the file would be written again, up to the output's target size.)
                if !w.can_copy_from(&f) {
                    if w.approx_size() < PART_MIN {
                        return Ok(());
                    }
                    end = true;
                }
                // (A block copied after the one being made would leave that one small: the
                // block is taken into it instead, which may grow to twice its size for it,
                // so rewritten ranges between copied blocks don't leave ever more small
                // blocks behind.)
                if w.pending_small() {
                    w.stretch(true);
                    return Ok(());
                }
            }
            self.end_before(ufirst, ulast, end)?;
            if self.writer.is_none() {
                self.writer = Some(self.store.sst_writer(self.store.next_id.fetch_add(1, Ordering::Relaxed), true)?);
            }
            let w = self.writer.as_mut().unwrap();
            if !w.can_copy_from(&f) {
                return Ok(());
            }
            w.adopt(&f)?;
            let n = c.entries()?[b];
            let first = match w.entries() {
                0 if b == 0 => Some(f.meta.first_key.clone()),
                0 => {
                    let blk = f.raw_block(b)?;
                    let mut pos = sst::BlockPos::default();
                    blk.at(0, &mut pos);
                    Some(pos.key().to_vec())
                }
                _ => None,
            };
            f.stored_block(b, &mut copies.buf)?;
            w.copy_block(b, &copies.buf, f.block_last_key(b), n, first.as_deref())?;
            self.copied += 1;
            self.started = true;
            self.cur_user.clear();
            self.cur_user.extend_from_slice(ulast);
            self.set_part(ulast);
            merge.sources[li].skip_block();
            merge.cur = None;
        }
    }
}

/// A compaction's L1 inputs whose clean blocks it may copy (`Compacted::copy_blocks`), by their
/// place among the inputs: files of the format its outputs are written in (with a dictionary
/// when they are compressed; in a store writing column blocks, storage format 5, files with
/// them too: a copied column block stays one, and the output is a file of format 5), not a
/// linked run, that no range deletion or discarded range meets (whose entries it would drop).
struct Copies {
    files: Vec<Option<CopyFile>>,
    any: bool,
    /// A copied block's bytes.
    buf: Vec<u8>,
}

struct CopyFile {
    file: Arc<SstReader>,
    clean: Arc<sst::CleanBlocks>,
    /// Each block's entry count (from its index, read at the first block copied).
    entries: Option<Vec<u32>>,
}

impl CopyFile {
    fn entries(&mut self) -> Result<&[u32]> {
        if self.entries.is_none() {
            self.entries = Some(self.file.block_entries()?);
        }
        Ok(self.entries.as_deref().unwrap_or_default())
    }
}

impl Copies {
    fn new(store: &Store, view: &View, inputs: &[Arc<SstReader>]) -> Copies {
        let discarded = store.discard.ranges();
        let format = if store.opts.compress { sst::FORMAT_DICT } else { sst::FORMAT };
        let files: Vec<Option<CopyFile>> = inputs
            .iter()
            .map(|f| {
                let clean = f.meta.clean.clone()?;
                let (a, b) = (user_key(&f.meta.first_key), user_key(&f.meta.last_key));
                let meets = |s: &[u8], e: &[u8]| s <= b && a < e;
                let ok = store.opts.copy_blocks
                    && !f.legacy_order()
                    && store.opts.format >= 2
                    && clean.len() == f.block_count()
                    && clean.count() > 0
                    && f.meta.commit_ts.is_none()
                    && (f.format() == format || (store.opts.colblocks && f.meta.cols && f.meta.dict == (format == sst::FORMAT_DICT)))
                    && !view.rdels.iter().any(|r| meets(&r.start, &r.end))
                    && !discarded.iter().any(|(s, e)| meets(s, e));
                ok.then(|| CopyFile { file: f.clone(), clean, entries: None })
            })
            .collect();
        Copies { any: files.iter().any(Option::is_some), files, buf: Vec::new() }
    }
}

/// The files of deletions `Store::mark_runs` reads at once (more: `mark_merged`).
const MARK_RUNS: usize = 8;

/// A file's keys from `lo` on, in order, read from its blocks as they lie (`Store::
/// mark_runs`: a run of deletions).
struct RunKeys<'a> {
    run: &'a SstReader,
    b: usize,
    blk: Option<sst::Block>,
    pos: sst::BlockPos,
}

impl<'a> RunKeys<'a> {
    fn new(run: &'a SstReader, lo: &[u8]) -> Result<RunKeys<'a>> {
        let mut r = RunKeys { run, b: run.user_block(lo), blk: None, pos: sst::BlockPos::default() };
        if r.b < run.block_count() {
            let blk = run.raw_block(r.b)?;
            blk.seek_user(lo, &mut r.pos);
            r.blk = Some(blk);
            r.settle()?;
        }
        Ok(r)
    }

    /// Past its block's end: at the next block's first entry (none left: no block).
    fn settle(&mut self) -> Result<()> {
        while self.blk.as_ref().is_some_and(|blk| self.pos.index() >= blk.len()) {
            self.b += 1;
            self.blk = match self.b < self.run.block_count() {
                true => {
                    let blk = self.run.raw_block(self.b)?;
                    blk.at(0, &mut self.pos);
                    Some(blk)
                }
                false => None,
            };
        }
        Ok(())
    }

    /// The storage key it is at (None: no more).
    fn key(&self) -> Option<&[u8]> {
        self.blk.as_ref().map(|_| self.pos.key())
    }

    fn advance(&mut self) -> Result<()> {
        if let Some(blk) = &self.blk {
            blk.step_key(&mut self.pos);
        }
        self.settle()
    }
}

/// What a compaction does with an L1 file it merges (`Store::mark_dead`).
enum Marked {
    /// Written again with L0's entries in its range.
    Rewrite,
    /// Left as it is: what L0 holds in its range is dropped and changes none of its entries.
    Same,
    /// Read with more of its entries dead: this reader.
    Dead(Arc<SstReader>),
}

/// Whether a compaction's output `w`, whose last key began with `part` (a key's first 8
/// bytes: its table's and index's ids), ends before `uk`: where the keys pass to another
/// table's or index's once it holds `PART_MIN` bytes, and always between the store's own keys
/// (table 0) and a table's. A file then holds the rows of one table or the entries of one
/// index (or many small ones), so a write to another (a catalog write, a statement's size
/// estimates) doesn't make a compaction rewrite it (`compact` merges the L1 files an L0
/// file's range meets), and a range deletion of it (TRUNCATE, DROP) drops the file whole
/// without reading it (`collect_ranges`).
fn part_ends(w: &SstWriter, part: &[u8], uk: &[u8]) -> bool {
    let next = &uk[..uk.len().min(8)];
    !sst::short_eq(part, next) && (w.approx_size() >= PART_MIN || (key_table(part) == 0) != (key_table(next) == 0))
}

/// Linked runs moved from L0 to L1 as they were (`Store::place_linked`), for tests.
#[doc(hidden)]
pub static LINKED_PLACED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn mvcc_key(user: &[u8], ts: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(user.len() + 8);
    k.extend_from_slice(user);
    k.extend_from_slice(&(!ts).to_be_bytes());
    k
}

#[derive(Clone)]
pub struct StoreOptions {
    pub memtable_bytes: usize,
    /// fsync the WAL on every commit (`synchronous_commit = on`).
    pub sync: bool,
    pub compress: bool,
    pub l0_compaction_trigger: usize,
    pub target_file_bytes: u64,
    pub cache: Arc<BlockCache>,
    /// Flush and compact in a background thread (off: only when asked, for tests that
    /// need the store left as a crash would leave it).
    pub background: bool,
    /// A transaction's buffered writes past about this many bytes go to disk
    /// (`txn::spill`), so a transaction of any size runs in bounded memory. The default
    /// is 64 MB, or `ROLL_TXN_SPILL_BYTES` (tests set it tiny to spill all the time).
    pub txn_spill_bytes: usize,
    /// The file format the store's files are written in (`sst::FORMAT`; tests write format 1,
    /// as builds before format 2 did, to test reading and upgrading such a store).
    pub format: u32,
    /// When the store writes files with dead entries again by itself (`schedule_reclaim`).
    pub reclaim: Reclaim,
    /// A compaction copies the blocks of its L1 inputs it would write unchanged as they are
    /// (`Compacted::copy_blocks`; off: every one is written again, for tests comparing them).
    pub copy_blocks: bool,
    /// A data directory made by this store writes its L1 blocks of rows as column blocks
    /// (storage format 5, `colblock`; off by default, `ROLL_COLBLOCKS=1` turns it on). Kept in
    /// the manifest when the directory is made: an existing directory keeps what it was made
    /// with, independent of the manifest version.
    pub colblocks: bool,
    /// Near the L0 trigger, L0's files are merged into one L0 file while the L1 files they
    /// would be merged with are big beside them (`Store::merge_l0`; off: always into L1).
    pub l0_merge: bool,
    /// A bulk DELETE's scan writes the rows it leaves as the table's file, in place of the
    /// compaction its deletions force (`rewrite`; on by default, `ROLL_SCAN_REWRITE=0` turns
    /// it off: the compaction then merges the files as before).
    pub scan_rewrite: bool,
}

/// `StoreOptions::colblocks`' default: `ROLL_COLBLOCKS=1`.
fn colblocks_default() -> bool {
    std::env::var("ROLL_COLBLOCKS").is_ok_and(|v| v == "1")
}

/// `StoreOptions::scan_rewrite`'s default: on, unless `ROLL_SCAN_REWRITE=0`.
fn scan_rewrite_default() -> bool {
    !std::env::var("ROLL_SCAN_REWRITE").is_ok_and(|v| v == "0")
}

/// When a store writes its marked files (`Store::mark_dead`) again without their dead
/// entries by itself (`Store::reclaim_dead`; a compaction meeting one writes it too). Never
/// while a client statement runs (`busy`).
#[derive(Clone)]
pub struct Reclaim {
    /// Pressure: the dead entries of the store's files are at least this percent of their
    /// entries (0: never for pressure alone).
    pub dead_percent: u32,
    /// The store idle: no commit and no client statement for this long (`Duration::MAX`:
    /// never).
    pub idle: std::time::Duration,
    /// Whether a client statement runs on the store's database now (None: none ever does,
    /// as far as the store can tell).
    pub busy: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// `Reclaim`'s defaults for the stores opened from now on (`set_reclaim`).
static RECLAIM_DEAD_PERCENT: AtomicU32 = AtomicU32::new(20);
static RECLAIM_IDLE_SECS: AtomicU64 = AtomicU64::new(300);

/// The server's settings for when stores reclaim by themselves (`roll-engine
/// --reclaim-dead-percent`, `--reclaim-idle-secs`): taken by every store opened after.
pub fn set_reclaim(dead_percent: u32, idle: std::time::Duration) {
    RECLAIM_DEAD_PERCENT.store(dead_percent, Ordering::Relaxed);
    RECLAIM_IDLE_SECS.store(idle.as_secs(), Ordering::Relaxed);
}

/// How long the background thread waits before it writes frozen memtables (`set_flush_delay`).
static FLUSH_DELAY_MS: AtomicU64 = AtomicU64::new(0);

/// Hold every store's background flush back by `delay` (`roll-engine --flush-delay-ms`, for
/// tools/bench/lsm-states.sh: reads measured over frozen memtables that wait for their flush).
/// A CHECKPOINT and a close write them at once, as ever.
pub fn set_flush_delay(delay: std::time::Duration) {
    FLUSH_DELAY_MS.store(delay.as_millis() as u64, Ordering::Relaxed);
}

impl Default for Reclaim {
    fn default() -> Self {
        let idle = match RECLAIM_IDLE_SECS.load(Ordering::Relaxed) {
            u64::MAX => std::time::Duration::MAX,
            s => std::time::Duration::from_secs(s),
        };
        Reclaim { dead_percent: RECLAIM_DEAD_PERCENT.load(Ordering::Relaxed), idle, busy: None }
    }
}

thread_local! {
    /// `with_txn_spill_bytes`'s value on this thread (0: none set).
    static SPILL_BYTES_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with the stores and engines it opens on this thread taking `n` as their default
/// `txn_spill_bytes` (tests). An engine keeps the value it was opened with for every store
/// it opens later, on any thread. (A process-wide default set and reset around an open let
/// tests running at once open with each other's value.)
pub fn with_txn_spill_bytes<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&SPILL_BYTES_HERE, n, "storage::SPILL_BYTES_HERE");
    f()
}

/// The default `StoreOptions::txn_spill_bytes`.
pub(crate) fn default_spill_bytes() -> usize {
    match SPILL_BYTES_HERE.with(|c| c.get()) {
        0 => std::env::var("ROLL_TXN_SPILL_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(64 << 20),
        n => n,
    }
}

impl Default for StoreOptions {
    fn default() -> Self {
        StoreOptions {
            memtable_bytes: 32 << 20,
            sync: true,
            compress: true,
            l0_compaction_trigger: 4,
            target_file_bytes: 64 << 20,
            cache: BlockCache::new(256 << 20),
            background: true,
            txn_spill_bytes: default_spill_bytes(),
            format: sst::FORMAT,
            reclaim: Reclaim::default(),
            copy_blocks: true,
            colblocks: colblocks_default(),
            l0_merge: true,
            scan_rewrite: scan_rewrite_default(),
        }
    }
}

/// Versions a commit's hot-chain trims marked removed from where its new version is
/// (`Store::trim_after`), and those it searched for.
#[cfg(test)]
static TRIM_MARKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static TRIM_SEARCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// Interval requested by this thread's last WAL sync, independent of scheduler latency.
    pub(crate) static LAST_DELAY_US: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    /// For tests: this thread's commits prune hot-chain trims at once, searching (as before
    /// `Store::trim_after`).
    static PLAIN_TRIMS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// For tests: run by this thread's grouped commit between its versions going in and the
    /// trims it prunes after them.
    static BETWEEN_INSERT_AND_TRIM: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
}

pub struct Memtable {
    map: crossbeam_skiplist::map::HintedMap<MemKey, Option<Bytes>>,
    size: AtomicUsize,
    max_ts: AtomicU64,
    /// The relations it holds keys of (`hot::PrefixBits`): a read of another relation's
    /// keys leaves the skip list alone (an index join's lookups of the tables a load or
    /// ANALYZE wrote nothing to, with the catalog's writes in the memtable).
    prefixes: hot::PrefixBits,
    /// The user keys it holds (`KeyFilter`): a point read of a key it has no version of
    /// leaves the skip list alone.
    keys: KeyFilter,
    /// WAL file holding this memtable's commits.
    wal_seq: u64,
}

/// A memtable's user keys as a filter: a 64-bit word a key, three of its bits set. A big
/// table's one-row UPDATE reads its row twice (the scan, the recheck after the row lock),
/// each a search through the skip list's levels, a key compare at each node it passes, for a
/// key the memtable almost never holds (a few thousand rows written of millions). It never
/// says no for a key inserted: set before the entry goes in, so a reader that can see the
/// entry sees its bits. Made at the first insert (an idle database's memtable holds none).
struct KeyFilter {
    words: std::sync::OnceLock<Box<[AtomicU64]>>,
    mask: usize,
}

impl KeyFilter {
    /// For a memtable of `bytes`: about 8 bits a key at its most entries (~64 bytes each, a
    /// deletion's), 30 at a one-row UPDATE's.
    fn new(bytes: usize) -> Self {
        let n = (bytes / 512).next_power_of_two().clamp(64, 1 << 20);
        KeyFilter { words: std::sync::OnceLock::new(), mask: n - 1 }
    }

    /// The word's bits for hash `h` (its word from the low bits).
    #[inline]
    fn bits(h: u64) -> u64 {
        1 << (h >> 58) | 1 << ((h >> 52) & 63) | 1 << ((h >> 46) & 63)
    }

    fn add(&self, h: u64) {
        let words = self.words.get_or_init(|| (0..=self.mask).map(|_| AtomicU64::new(0)).collect());
        words[h as usize & self.mask].fetch_or(Self::bits(h), Ordering::Relaxed);
    }

    #[inline]
    fn may_hold(&self, h: u64) -> bool {
        self.words.get().is_none_or(|w| {
            let b = Self::bits(h);
            w[h as usize & self.mask].load(Ordering::Relaxed) & b == b
        })
    }
}

impl Memtable {
    /// A memtable taking `bytes` before it is frozen (its key filter's size).
    fn new(wal_seq: u64, bytes: usize) -> Self {
        Memtable {
            map: Default::default(),
            size: AtomicUsize::new(0),
            max_ts: AtomicU64::new(0),
            prefixes: hot::PrefixBits::default(),
            keys: KeyFilter::new(bytes),
            wal_seq,
        }
    }

    /// Version `ts` of user key `user`.
    fn insert(&self, user: &[u8], value: Option<Bytes>, ts: u64) {
        self.insert_entry(user, value, ts);
    }

    /// `insert`, the new version's entry given back: the versions of its key a hot chain trims
    /// lie just after it (`Store::trim_after`).
    #[inline(always)]
    fn insert_entry(&self, user: &[u8], value: Option<Bytes>, ts: u64) -> crossbeam_skiplist::map::Entry<'_, MemKey, Option<Bytes>> {
        let mut key = smallvec::SmallVec::with_capacity(user.len() + 8);
        key.extend_from_slice(user);
        key.extend_from_slice(&(!ts).to_be_bytes());
        let n = key.len() + value.as_ref().map(|v| v.len()).unwrap_or(0) + 48;
        // (Before the entry: a reader whose snapshot sees the commit sees its relation, and
        // its key.)
        self.prefixes.add(user);
        self.keys.add(sst::hash64_2(user));
        // Interleaved heaps and indexes often each grow in order. Even
        // a collision here leaves the same full-key, same-map search.
        let slot = user.first_chunk::<8>().map_or(0, |p| p[3] ^ p[7]);
        let e = self.map.insert_hinted(slot as usize, MemKey(key), value);
        self.size.fetch_add(n, Ordering::Relaxed);
        self.max_ts.fetch_max(ts, Ordering::Relaxed);
        e
    }

    pub fn bytes(&self) -> usize {
        self.size.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Whether it may hold a version of `key`: of its relation (`prefixes`), then by its key
    /// filter.
    #[inline]
    pub(super) fn may_hold_key(&self, key: &[u8]) -> bool {
        self.prefixes.may_hold(key) && self.keys.may_hold(sst::hash64_2(key))
    }

    /// Whether it may hold a key in [start, end): false when the range lies in one relation
    /// it holds no key of.
    pub(super) fn may_hold_range(&self, start: &[u8], end: &[u8]) -> bool {
        end.is_empty() || hot::covering(start, end).is_none() || self.prefixes.may_hold(start)
    }

    /// Whether it may hold a key from `lo` to `hi` (both included): false when both are one
    /// relation's and it holds no key of it.
    pub(super) fn may_hold_span(&self, lo: &[u8], hi: &[u8]) -> bool {
        lo.get(..hot::PREFIX) != hi.get(..hot::PREFIX) || self.prefixes.may_hold(lo)
    }
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct Manifest {
    /// Minimum reader version. Through 5 this tracked the features of
    /// the files. Version 6 gates user-key order even with older codecs.
    #[serde(default)]
    format: u32,
    next_id: u64,
    /// Every commit <= this is in SSTs.
    flushed_ts: u64,
    last_ts: u64,
    /// Newest first (by commit timestamp: each file holds one range of them, a flushed
    /// memtable's or an ingested commit's, apart from legacy L1
    /// overlaps marked explicitly at upgrade).
    l0: Vec<SstMeta>,
    /// Sorted by key, non-overlapping.
    l1: Vec<SstMeta>,
    /// Its L1 files' blocks of rows are written as column blocks (`StoreOptions::colblocks`,
    /// set when the directory was made).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    colblocks: bool,
}

/// Sort writes by key, the last write of a key winning (a transaction's come sorted).
fn sort_writes(writes: &mut Vec<(Vec<u8>, Option<Bytes>)>) {
    if !writes.windows(2).all(|w| w[0].0 < w[1].0) {
        writes.sort_by(|a, b| a.0.cmp(&b.0));
        writes.dedup_by(|b, a| {
            // (The last write of a key wins.)
            if a.0 == b.0 {
                std::mem::swap(a, b);
                true
            } else {
                false
            }
        });
    }
}

/// Where an L0 file goes in a list kept newest first.
fn l0_place(l0: &[SstMeta], meta: &SstMeta) -> usize {
    l0.partition_point(|m| m.max_ts > meta.max_ts)
}

/// A frozen source: a memtable waiting to be flushed, or a big commit written as an SST
/// (`Store::ingest_locked`), in the manifest's L0 already, waiting for the memtables
/// older than it to be flushed before it joins the view's L0.
#[derive(Clone)]
enum Frozen {
    Mem(Arc<Memtable>),
    Sst(Arc<SstReader>),
}

thread_local! {
    /// This thread is reading in bulk (`bulk_read`).
    static BULK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// This thread reads what it won't read again (`read_once`).
    static ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` reading blocks it won't read again: those not in the block cache are used and
/// dropped, never cached (a one-pass read of the change stream: `repl::decode`).
pub fn read_once<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            ONCE.with(|b| b.set(self.0));
        }
    }
    let _back = Back(ONCE.with(|b| b.replace(true)));
    f()
}

pub(crate) fn in_read_once() -> bool {
    ONCE.with(|b| b.get())
}

/// A query's reads from table files (block cache misses) on this thread, for the statistics:
/// (the relation key of the block's last key, `keys::index_prefix`'s 8 bytes; read in bulk;
/// bytes), and whether there are any. At most `READS_KEPT` relations between two takes: past
/// that the last entry counts the rest.
type Reads = Vec<(u64, bool, u64)>;
const READS_KEPT: usize = 64;

thread_local! {
    static READS: std::cell::RefCell<Reads> = const { std::cell::RefCell::new(Vec::new()) };
    static READ_ANY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A block of `bytes` bytes whose last key is `key` was read from its file for a query.
/// (Out of line: a miss's path, away from the hit's in `Sst::block_with`.)
#[cold]
#[inline(never)]
pub(crate) fn note_read(key: &[u8], bytes: usize) {
    let rel = key.get(..8).map_or(0, |k| u64::from_be_bytes(k.try_into().unwrap_or_default()));
    let bulk = in_bulk_read();
    READS.with(|r| {
        let mut r = r.borrow_mut();
        let n = r.len();
        match r.iter_mut().rev().take(4).find(|e| e.0 == rel && e.1 == bulk) {
            Some(e) => e.2 += bytes as u64,
            None if n < READS_KEPT => r.push((rel, bulk, bytes as u64)),
            None => r[n - 1].2 += bytes as u64,
        }
    });
    READ_ANY.with(|a| a.set(true));
}

/// Whether this thread read blocks from files since `take_reads` last ran.
#[inline]
pub fn any_reads() -> bool {
    READ_ANY.with(|a| a.get())
}

/// This thread's reads since the last call: (table oid, index id, in bulk, bytes).
pub fn take_reads() -> Vec<(u32, u32, bool, u64)> {
    READ_ANY.with(|a| a.set(false));
    READS.with(|r| std::mem::take(&mut *r.borrow_mut()))
        .into_iter()
        .map(|(k, bulk, bytes)| ((k >> 32) as u32, k as u32, bulk, bytes))
        .collect()
}

/// Run `f` as a bulk read: a block it reads from a file goes into the block cache where the
/// cache has room; once the cache is full, through a small ring of blocks per shard
/// (`BlockCache::insert_bulk`), reused for the scan's next blocks unless another reader read
/// them. PostgreSQL reads a big table's sequential scan through a small ring of buffers for
/// the same reason: one pass over it would otherwise evict every other relation's pages.
pub fn bulk_read<R>(f: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            BULK.with(|b| b.set(self.0));
        }
    }
    let _back = Back(BULK.with(|b| b.replace(true)));
    f()
}

pub(crate) fn in_bulk_read() -> bool {
    BULK.with(|b| b.get())
}

/// An immutable picture of the store's sources. Readers hold one for their whole scan.
pub struct View {
    mem: Arc<Memtable>,
    /// Newest first.
    imm: Vec<Frozen>,
    l0: Vec<Arc<SstReader>>,
    l1: Vec<Arc<SstReader>>,
    /// The committed range deletions (`rdel`), each hiding what it covers from readers at or
    /// past its ts.
    rdels: Arc<rdel::RangeDels>,
}

impl View {
    /// The memtables, newest first.
    fn memtables(&self) -> impl Iterator<Item = &Arc<Memtable>> {
        std::iter::once(&self.mem).chain(self.imm.iter().filter_map(|f| match f {
            Frozen::Mem(m) => Some(m),
            Frozen::Sst(_) => None,
        }))
    }
}

struct CommitState {
    wal: WalWriter,
}

#[cfg(test)]
thread_local! {
    /// The step before its WAL record at which this thread's next commit is refused.
    pub(crate) static REFUSE_AT: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}

#[inline(always)]
pub(crate) fn refuse_at(_step: &str) -> Result<()> {
    #[cfg(test)]
    if REFUSE_AT.get() == _step {
        REFUSE_AT.set("");
        return Err(internal(format!("refused at {_step}")));
    }
    Ok(())
}

/// The calling session supplies a sibling check only for nonzero
/// commit_delay. Internal commits use the server's current settings.
#[derive(Default)]
pub(crate) enum CommitDelay {
    #[default]
    Server,
    Off,
    Session(Box<dyn Fn() -> u32 + Send + Sync>),
}

pub struct Store {
    dir: PathBuf,
    opts: StoreOptions,
    view: crate::published::Published<View>,
    commit: Padded<Mutex<CommitState>>,
    manifest: Mutex<Manifest>,
    visible: Padded<AtomicU64>,
    /// The last commit timestamp handed out (under the commit lock). Commits past `visible`
    /// are in the WAL and the memtable, waiting for a WAL fsync (group commit).
    assigned: Padded<AtomicU64>,
    /// Every commit up to this one is fsynced.
    durable: Padded<AtomicU64>,
    /// Held by the commit fsyncing the WAL for every commit appended so far.
    sync_lock: Padded<Mutex<()>>,
    /// Commits waiting for another's fsync sleep here (`wait_durable`), woken when
    /// `durable` advances (`made_durable`): they used to queue on `sync_lock`, spinning.
    durable_wait: Padded<(Mutex<()>, parking_lot::Condvar)>,
    next_id: AtomicU64,
    snapshots: Padded<Mutex<BTreeMap<u64, usize>>>,
    /// The sessions' own pins (`pin_slot`).
    slots: Mutex<Vec<Arc<PinSlot>>>,
    /// The visible timestamp as `gc_horizon` last read it before reading the slots: a
    /// slot's pin of a timestamp before it may have been missed (`pin_visible_in`).
    gc_floor: AtomicU64,
    /// The newest horizon `gc_horizon` found (`horizon_hint`).
    horizon_seen: AtomicU64,
    bg: Mutex<()>,
    bg_running: AtomicBool,
    /// A thread waits for pressure or an idle store to write marked files again
    /// (`schedule_reclaim`).
    reclaim_running: AtomicBool,
    /// Held while a marked file is written again (`reclaim_one`, outside `bg`): `close`
    /// takes it first (after `closing`, which stops a rewrite at its next block), so no file
    /// of this store is written once a store opened after it may use the directory.
    reclaim: Mutex<()>,
    /// Its statements' rewrites put in place and given up (`rewrite::Counts`).
    rewrite_counts: Arc<rewrite::Counts>,
    closing: AtomicBool,
    /// A commit's run went to L1 as it was since `maybe_compact` last looked (`alone_at_bottom`).
    linked_bottom: AtomicBool,
    /// L1 blocks compactions copied as they were (`Compacted::copy_blocks`).
    copied_blocks: AtomicU64,
    /// Committed statements' rewrites of the tables they scanned, waiting to take their
    /// base files' place (`rewrite`), and whether there are any.
    rewrites: Mutex<Vec<rewrite::Pending>>,
    rewrites_any: AtomicBool,
    /// Held (read) while a rewrite's files are written (`Store::settle`): `close` waits for
    /// that to end, as it does for `reclaim`'s.
    rewriting: parking_lot::RwLock<()>,
    closed: AtomicBool,
    /// A sync failure also forbids the manifest writes a normal close still makes.
    fenced: AtomicBool,
    pub(crate) server_delay: std::sync::OnceLock<Box<dyn Fn() -> u32 + Send + Sync>>,
    pub(crate) on_fence: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    fail_manifest_sync: AtomicUsize,
    #[cfg(test)]
    fail_wal_dir_sync: AtomicBool,
    /// Small ranges scanned whole again and again, kept as version chains (`hot`).
    hot: hot::Hot,
    /// Ranges scans found holding no live row (`dead`).
    dead: Arc<dead::DeadRanges>,
    /// Ranges no one reads any more, left out of flushes and compactions (`discard`).
    discard: discard::Discard,
    /// Tables (by the first 4 bytes of their keys) no commit has written since they were
    /// watched (`watch_untouched`), with the last commit ts assigned then.
    untouched: parking_lot::Mutex<HashMap<u32, u64>>,
    untouched_any: AtomicBool,
    /// The last commit that waits for its WAL fsync before it is visible (an asynchronous
    /// commit after it waits for that fsync too: `commit_async`).
    sync_assigned: AtomicU64,
    /// A WAL writer thread is running (`wal_writer`), and how long it sleeps (ms).
    wal_writer: AtomicBool,
    wal_writer_delay: AtomicU64,
}

/// Keeps versions visible at `ts` from being compacted away.
pub struct SnapshotPin {
    owner: PinOwner,
    pub ts: u64,
}

/// Where a pin is counted: the store's table every session shares, or a session's own
/// slot (`Store::pin_slot`), which no other session writes.
enum PinOwner {
    Store(Arc<Store>),
    Slot(Arc<PinSlot>),
}

impl Drop for SnapshotPin {
    fn drop(&mut self) {
        match &self.owner {
            PinOwner::Store(store) => {
                let mut s = store.snapshots.lock();
                if let Some(n) = s.get_mut(&self.ts) {
                    *n -= 1;
                    if *n == 0 {
                        s.remove(&self.ts);
                    }
                }
            }
            PinOwner::Slot(slot) => slot.remove(self.ts),
        }
    }
}

/// One session's snapshot pins (for the store's versions what PGPROC.xmin is for heap
/// tuples): counted under a mutex of its own, the oldest published in `min` for
/// `Store::gc_horizon`. Taking and dropping one writes only this session's cache lines,
/// where the store's shared table (`snapshots`) took a mutex every session shares. (Made by
/// its session's thread, among that thread's own allocations: no other session's slot shares
/// its cache line, and no line of padding is needed.)
pub struct PinSlot {
    pins: Mutex<Vec<(u64, usize)>>,
    /// The oldest pinned timestamp, u64::MAX for none.
    min: AtomicU64,
}

impl PinSlot {
    /// Count a pin of `ts`; true when it is the slot's oldest now (`min` moved back to it).
    fn add(&self, ts: u64) -> bool {
        let mut p = self.pins.lock();
        match p.iter_mut().find(|e| e.0 == ts) {
            Some(e) => e.1 += 1,
            None => p.push((ts, 1)),
        }
        if ts < self.min.load(Ordering::Relaxed) {
            self.min.store(ts, Ordering::SeqCst);
            return true;
        }
        false
    }

    fn remove(&self, ts: u64) {
        let mut p = self.pins.lock();
        if let Some(i) = p.iter().position(|e| e.0 == ts) {
            p[i].1 -= 1;
            if p[i].1 == 0 {
                p.swap_remove(i);
            }
        }
        let min = p.iter().map(|e| e.0).min().unwrap_or(u64::MAX);
        if min != self.min.load(Ordering::Relaxed) {
            self.min.store(min, Ordering::Release);
        }
    }
}

/// The bytes a block holds decompressed, as `bulk_range` counts them, per byte it takes in its
/// file: what its count of 16 kB blocks made of TPC-H SF1's (2,046 MB of format 1 blocks in 561
/// MB of format 2 files) before blocks were of several sizes.
const BULK_RATIO: u64 = 4;

/// The most memtable entries `Store::range_at_least` walks before taking a range as big.
const RANGE_WALK: usize = 4096;

/// Manifest 6 requires user-key order before the inverted timestamp.
/// Even two individually prefix-free files can hold a prefix pair
/// between them. Fence earlier readers on the first manifest write.
/// This does not select a block codec or enable column blocks.
pub const STORE_FORMAT: u32 = 6;

/// Replace the manifest durably. The directory is fsynced first: the SSTs it names were
/// renamed into it, and a power cut may otherwise keep the manifest's rename without theirs
/// (renames are only ordered by a directory fsync between them; PostgreSQL's durable_rename).
/// On an error, `Unwritten::old` says whether the file before it is the manifest still.
fn write_manifest(store: &Store, m: &Manifest) -> std::result::Result<(), Unwritten> {
    // Under the manifest lock. A previous rename may have survived despite
    // the sync error. Never publish another edit from the stale in-memory copy.
    if store.fenced() {
        return Err(Unwritten { error: store.closed_error(), old: true });
    }
    let dir = &store.dir;
    debug_assert_eq!(m.format, STORE_FORMAT);
    let data = serde_json::to_vec(m)
        .map_err(|e| Unwritten { error: internal(e.to_string()), old: true })?;
    fileio::sync(|| store.manifest_sync(|| durable::sync_dir(dir)))
        .map_err(|e| Unwritten { error: crate::error::Error::from(e).fatal(), old: true })?;
    // (`durable::replace`'s steps, one sync counted as before: the rename, then its directory.)
    let mut renamed = false;
    fileio::sync(|| {
        durable::replace_with(&dir.join("MANIFEST"), &data, |f| store.manifest_sync(|| f.sync_all()), false)?;
        renamed = true;
        store.manifest_sync(|| durable::sync_dir(dir))
    })
    .map_err(|e| {
        let error = crate::error::Error::from(e);
        Unwritten { error: if store.fenced() { error.fatal() } else { error }, old: !renamed }
    })
}

/// A manifest write that failed. `old`: the file before it is the manifest still, for
/// certain (a full disk: the new one never got its name), so the files only the new one names
/// can go again. Not so when the rename was made and the directory's fsync after it failed:
/// the new one is in place and may or may not outlast a power cut, and no file either of
/// them names may be removed (they go when the store is next opened, by the one that is there).
struct Unwritten {
    error: crate::error::Error,
    old: bool,
}

impl From<Unwritten> for crate::error::Error {
    fn from(u: Unwritten) -> Self {
        u.error
    }
}

impl Store {
    /// Merge the legacy files before looking for prefix pairs. The
    /// members can be in separate, individually well-ordered files.
    /// Restrict this diagnostic to the namespaces the caller can decode.
    pub(crate) fn legacy_prefixes(
        &self,
        ranges: &[(&[u8], &[u8])],
    ) -> Result<std::collections::BTreeSet<Vec<u8>>> {
        let mut keys = std::collections::BTreeSet::new();
        let view = self.view();
        for &(start, end) in ranges {
            let relevant = |f: &&Arc<SstReader>| f.meta.legacy_spans.is_some() && f.overlaps(start, end);
            let mut files: Vec<_> = view
                .l0
                .iter()
                .filter(relevant)
                .map(|f| Cursor::level(vec![f.clone()], start, end))
                .collect();
            let level: Vec<_> = view.l1.iter().filter(relevant).cloned().collect();
            if !level.is_empty() {
                files.push(Cursor::level(level, start, end));
            }
            if files.is_empty() {
                continue;
            }
            let mut merge = Merge::new(files, end.to_vec());
            let mut last = Vec::new();
            let mut prefix = Vec::new();
            while let Some(i) = merge.min_cols()? {
                let k = user_key(merge.sources[i].head_key().expect("a ranked head"));
                if !k.starts_with(&prefix) {
                    prefix.clear();
                }
                if prefix.is_empty() && !last.is_empty() && last.len() < k.len() && k.starts_with(&last) {
                    prefix.clone_from(&last);
                    keys.insert(last.clone());
                }
                if !prefix.is_empty() {
                    keys.insert(k.to_vec());
                }
                last.clear();
                last.extend_from_slice(k);
                merge.sources[i].advance();
            }
        }
        Ok(keys)
    }

    pub fn open(dir: &Path, opts: StoreOptions) -> Result<Arc<Store>> {
        durable::create_dir_all_synced(dir)?;
        // (A store of this process left open on the directory is closed first: `dirlock`.)
        let claim = dirlock::take_over(dir)?;
        let mut manifest: Manifest = match std::fs::read(dir.join("MANIFEST")) {
            Ok(b) => {
                serde_json::from_slice(&b).map_err(|e| internal(format!("bad MANIFEST: {e}")))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Manifest {
                next_id: 1,
                colblocks: opts.colblocks,
                ..Default::default()
            },
            Err(e) => return Err(e.into()),
        };
        if manifest.format > STORE_FORMAT {
            return Err(internal(format!(
                "the store in {} is of storage format {}, newer than this build reads ({})",
                dir.display(),
                manifest.format,
                STORE_FORMAT
            )));
        }
        // Leftovers from an interrupted flush or compaction, and spilled writes of
        // transactions a crash ended.
        let _ = durable::remove_dir_all(&dir.join(SPILL_DIR));
        for e in std::fs::read_dir(dir)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "tmp") {
                let _ = durable::remove_file(&p);
            }
        }
        let live: std::collections::HashSet<u64> = manifest
            .l0
            .iter()
            .chain(manifest.l1.iter())
            .map(|m| m.id)
            .collect();
        let live_dead: std::collections::HashSet<std::ffi::OsString> = manifest
            .l1
            .iter()
            .chain(manifest.l0.iter())
            .filter_map(|m| m.dv.map(|g| sst::dead_path(dir, m.id, g).into_os_string()))
            .collect();
        for e in std::fs::read_dir(dir)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == "sst")
                && let Some(id) = p
                    .file_stem()
                    .and_then(|s| u64::from_str_radix(&s.to_string_lossy(), 16).ok())
                && !live.contains(&id)
            {
                let _ = durable::remove_file(&p);
            }
            // (Dead-entry sets of a compaction a crash cut short, or of files gone.)
            if p.extension().is_some_and(|x| x == "dv") && !live_dead.contains(p.as_os_str()) {
                let _ = durable::remove_file(&p);
            }
        }
        let mut l0 = manifest
            .l0
            .iter()
            .map(|m| SstReader::open(dir, m.clone(), opts.cache.clone()).map(Arc::new))
            .collect::<Result<Vec<_>>>()?;
        let mut l1 = manifest
            .l1
            .iter()
            .map(|m| SstReader::open(dir, m.clone(), opts.cache.clone()).map(Arc::new))
            .collect::<Result<Vec<_>>>()?;

        // An older compaction may have cut a file between a key and
        // its extensions. L1 requires disjoint *user* ranges. Treat an
        // overlapping file as a separate merge source, below prior L0
        // writes, until the next normal compaction.
        if manifest.format < STORE_FORMAT || manifest.l0.iter().chain(&manifest.l1).any(|m| m.prefixes.is_none()) {
            l1.sort_by(|a, b| user_key(&a.meta.first_key).cmp(user_key(&b.meta.first_key)));
            let mut last = None;
            l1.retain_mut(|f| {
                if last.as_deref().is_some_and(|k| k >= user_key(&f.meta.first_key)) {
                    Arc::get_mut(f).expect("reader not yet shared").meta.overlap = true;
                    l0.push(f.clone());
                    return false;
                }
                last = Some(user_key(&f.meta.last_key).to_vec());
                true
            });
            l0.sort_by_key(|s| std::cmp::Reverse(s.meta.max_ts));
            manifest.l0 = l0.iter().map(|f| f.meta.clone()).collect();
            manifest.l1 = l1.iter().map(|f| f.meta.clone()).collect();
        }

        // Replay WAL files on top of the SSTs. Commits ingested as SSTs (`ingest_locked`)
        // have no WAL records and split the others: those between two of them go to a
        // memtable of their own, so every L0 file still holds one range of commit
        // timestamps, in order.
        let wal_seqs = wal::list(dir)?;
        let mut next_id = manifest
            .next_id
            .max(wal_seqs.last().map(|s| s + 1).unwrap_or(1));
        let replay_seq = next_id;
        next_id += 1;
        let mut barriers: Vec<u64> = manifest
            .l0
            .iter()
            .chain(manifest.l1.iter().filter(|m| m.commit_ts.is_some()))
            .map(|m| m.max_ts)
            .filter(|&t| t > manifest.flushed_ts)
            .collect();
        barriers.sort_unstable();
        barriers.dedup();
        let groups: Vec<Memtable> = (0..=barriers.len()).map(|_| Memtable::new(replay_seq, opts.memtable_bytes)).collect();
        let mut last_ts = manifest.last_ts.max(manifest.flushed_ts);
        last_ts = last_ts.max(barriers.last().copied().unwrap_or(0));
        let mut replayed = 0usize;
        for seq in &wal_seqs {
            let max = wal::replay(&wal::wal_path(dir, *seq), |ts, entries| {
                if ts <= manifest.flushed_ts {
                    return;
                }
                let g = &groups[barriers.partition_point(|&b| b < ts)];
                for (k, v) in entries {
                    g.insert(&k, v, ts);
                }
                replayed += 1;
            })?;
            last_ts = last_ts.max(max);
        }
        let mem = Arc::new(Memtable::new(replay_seq, opts.memtable_bytes));
        // (Frozen sources go newest first; flushing takes them oldest first.)
        let imm: Vec<Frozen> = groups
            .into_iter()
            .rev()
            .filter(|g| !g.is_empty())
            .map(|g| Frozen::Mem(Arc::new(g)))
            .collect();
        let wal = WalWriter::create(dir, replay_seq, opts.sync)?;
        let opts = StoreOptions { colblocks: manifest.colblocks, ..opts };
        let store = Arc::new(Store {
            dir: dir.to_path_buf(),
            opts,
            view: crate::published::Published::new(Arc::new(View { mem, imm, l0, l1, rdels: Arc::default() })),
            commit: Padded(Mutex::new(CommitState { wal })),
            manifest: Mutex::new(Manifest {
                format: STORE_FORMAT,
                next_id,
                last_ts,
                ..manifest
            }),
            visible: Padded(AtomicU64::new(last_ts)),
            assigned: Padded(AtomicU64::new(last_ts)),
            durable: Padded(AtomicU64::new(last_ts)),
            sync_lock: Padded(Mutex::new(())),
            durable_wait: Padded((Mutex::new(()), parking_lot::Condvar::new())),
            next_id: AtomicU64::new(next_id),
            snapshots: Padded(Mutex::new(BTreeMap::new())),
            slots: Mutex::new(Vec::new()),
            gc_floor: AtomicU64::new(0),
            horizon_seen: AtomicU64::new(last_ts),
            bg: Mutex::new(()),
            bg_running: AtomicBool::new(false),
            reclaim_running: AtomicBool::new(false),
            reclaim: Mutex::new(()),
            rewrite_counts: Default::default(),
            closing: AtomicBool::new(false),
            linked_bottom: AtomicBool::new(false),
            copied_blocks: AtomicU64::new(0),
            rewrites: Mutex::new(Vec::new()),
            rewrites_any: AtomicBool::new(false),
            rewriting: parking_lot::RwLock::new(()),
            closed: AtomicBool::new(false),
            fenced: AtomicBool::new(false),
            server_delay: Default::default(),
            on_fence: Default::default(),
            #[cfg(test)]
            fail_manifest_sync: AtomicUsize::new(0),
            #[cfg(test)]
            fail_wal_dir_sync: AtomicBool::new(false),
            hot: hot::Hot::default(),
            dead: Arc::default(),
            discard: Default::default(),
            untouched: Default::default(),
            untouched_any: AtomicBool::new(false),
            sync_assigned: AtomicU64::new(0),
            wal_writer: AtomicBool::new(false),
            wal_writer_delay: AtomicU64::new(200),
        });
        if replayed > 0 {
            debug!(dir = %dir.display(), records = replayed, "replayed WAL");
            // Re-log the replayed commits into the fresh WAL, then drop the old files: simplest
            // is to flush them to an SST right away.
            store.rotate()?;
            store.flush_all()?;
        }
        store.load_rdels()?;
        // (L0 at its trigger as it was left, a crash's or a build's before closes compacted
        // it: merged in the background now, not at the first memtable filled.)
        if store.view().l0.len() >= store.opts.l0_compaction_trigger {
            store.schedule_background();
        }
        // (Marked files a session before left: written again on pressure or once idle.)
        store.schedule_reclaim();
        // Older WAL files are fully covered now.
        for seq in wal_seqs {
            if seq != replay_seq {
                let _ = durable::remove_file(&wal::wal_path(dir, seq));
            }
        }
        dirlock::register(claim, &store);
        Ok(store)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where transactions spill their writes (`txn::spill`). Emptied when the store opens:
    /// what a crash left there belongs to transactions that are gone.
    pub fn spill_dir(&self) -> PathBuf {
        self.dir.join(SPILL_DIR)
    }

    /// Compression policy for fresh runs that may become store files unchanged.
    /// A writer of one of the store's files (of `StoreOptions::format`), compressed as its
    /// files are when `compress`: L1's form (format 2's small blocks with a dictionary).
    fn sst_writer(&self, id: u64, compress: bool) -> Result<SstWriter> {
        let codec = if compress && self.opts.compress { sst::Codec::Zstd } else { sst::Codec::None };
        let mut w = SstWriter::create_with(&self.dir, id, codec, self.opts.format >= 2)?;
        if self.opts.colblocks {
            w.colblocks();
        }
        Ok(w)
    }

    /// `sst_writer` for a bulk DELETE's rewrite of the rows it kept (`storage::rewrite`): its
    /// blocks compressed with LZ4 where the store compresses, no dictionary. The rewrite takes
    /// the place of a compaction the statement's deletions made due, writing every row the
    /// table keeps, and zstd's compression was most of it (HANDOFF "Bulk writes, round 33").
    /// The file is larger (about half again: 17.3 against 11.7 MB of the bulk script's
    /// 750,000 rows) and its blocks are cheaper to read. No compaction copies its blocks (a
    /// file without a dictionary isn't one a compressing store's outputs copy from:
    /// `Copies::new`, `SstWriter::can_copy_from`), so whichever compaction next takes it
    /// writes its rows with zstd again.
    ///
    /// In a store writing column blocks (format 5) as well its blocks are rows, on purpose:
    /// the table's first column encode is left to that next compaction. A bulk DELETE's
    /// rewrite is often the first time a loaded table (`COPY`'s linked runs, plain blocks) is
    /// written again, and encoding its rows as column blocks here cost the statement's window
    /// about 0.6 G instructions a 750,000-row table (the DELETE +16% against format 4, HANDOFF
    /// "Storage format 5: ... rewrite writes rows"). Reads of the table until that compaction
    /// read rows, as format 4's do. (`SstWriter::colblocks` would take this writer: an L1
    /// writer of LZ4 or none.)
    pub(super) fn rewrite_writer(&self, id: u64) -> Result<SstWriter> {
        let codec = if self.opts.compress { sst::Codec::Lz4 } else { sst::Codec::None };
        SstWriter::create_with(&self.dir, id, codec, self.opts.format >= 2)
    }

    /// `sst_writer` for an L0 file (a flush, an ingested commit, L0's merge): its blocks as
    /// before small blocks and dictionaries (`SstWriter::plain_blocks`), compressed with LZ4
    /// where the store compresses, as a compaction to L1 writes them again with zstd. LZ4 takes
    /// about a third of what zstd does to compress a block and a third to read one, for files
    /// about half again as large, which live until the next compaction (HANDOFF "The flush
    /// thread: L0 files written with LZ4"). Every build since block tag 2 (cand/a351-9) reads
    /// them.
    fn l0_writer(&self, id: u64, compress: bool) -> Result<SstWriter> {
        let codec = if compress && self.opts.compress { sst::Codec::Lz4 } else { sst::Codec::None };
        let mut w = SstWriter::create_with(&self.dir, id, codec, self.opts.format >= 2)?;
        w.plain_blocks();
        Ok(w)
    }

    pub(crate) fn compress(&self) -> bool {
        self.opts.compress
    }

    /// L0's bytes as its merge and compaction rules count them (`merge_l0`, `maybe_compact`'s
    /// small-L0 rule). Those were set for zstd's files, and `l0_writer`'s LZ4 makes the same
    /// entries about a quarter larger (TPC-B's three L0 files before a merge: 17.5 MB against
    /// 14.0 MB), so a compressing store counts four fifths of them: merges and compactions
    /// come as before. (An L0 file a build before this one wrote with zstd is counted at four
    /// fifths too, until its first merge.)
    fn l0_counted(&self, files: &[Arc<SstReader>]) -> u64 {
        let bytes: u64 = files.iter().map(|s| s.meta.size).sum();
        if self.opts.compress { bytes / 5 * 4 } else { bytes }
    }

    /// `StoreOptions::txn_spill_bytes`.
    pub fn txn_spill_bytes(&self) -> usize {
        self.opts.txn_spill_bytes
    }

    /// The newest commit timestamp; a snapshot at this ts sees every committed write.
    pub fn visible_ts(&self) -> u64 {
        self.visible.load(Ordering::Acquire)
    }

    /// The last commit timestamp handed out: every commit that has returned is at or
    /// before it (an asynchronous one possibly not durable yet).
    pub fn assigned_ts(&self) -> u64 {
        self.assigned.load(Ordering::Acquire)
    }

    /// Every commit up to this timestamp is durable (GetFlushRecPtr): what an asynchronous
    /// commit's caller waits for before calling it flushed. Without fsync (`--no-fsync`)
    /// every commit counts as flushed, as PostgreSQL's fsync = off reports its writes.
    pub fn durable_ts(&self) -> u64 {
        if !self.opts.sync {
            return self.assigned.load(Ordering::Acquire);
        }
        self.durable.load(Ordering::Acquire)
    }

    /// The last commit timestamp handed out: no version newer than it can be read
    /// (commits waiting for their WAL fsync included).
    pub fn last_assigned_ts(&self) -> u64 {
        self.assigned.load(Ordering::Acquire)
    }

    /// Run `f` with the commit lock held, so no commit takes a timestamp meanwhile, given
    /// the last one assigned (a logical slot's consistent point: `repl::sqlfn`).
    pub fn with_commit_lock<T>(&self, f: impl FnOnce(u64) -> T) -> T {
        let _c = self.commit.lock();
        f(self.assigned.load(Ordering::Acquire))
    }

    pub fn pin(self: &Arc<Self>, ts: u64) -> SnapshotPin {
        *self.snapshots.lock().entry(ts).or_insert(0) += 1;
        SnapshotPin {
            owner: PinOwner::Store(self.clone()),
            ts,
        }
    }

    /// A slot for one session's pins (`pin_in`, `pin_visible_in`), which `gc_horizon`
    /// reads for as long as a pin or its session holds it.
    pub fn pin_slot(&self) -> Arc<PinSlot> {
        let slot = Arc::new(PinSlot { pins: Mutex::new(Vec::new()), min: AtomicU64::new(u64::MAX) });
        let mut slots = self.slots.lock();
        // (Slots nothing else holds any more go.)
        slots.retain(|s| Arc::strong_count(s) > 1);
        slots.push(slot.clone());
        drop(slots);
        slot
    }

    /// `pin(ts)` counted in `slot`: `ts` is one another pin holds (no older than the
    /// horizon).
    pub fn pin_in(&self, slot: &Arc<PinSlot>, ts: u64) -> SnapshotPin {
        slot.add(ts);
        SnapshotPin {
            owner: PinOwner::Slot(slot.clone()),
            ts,
        }
    }

    /// `pin_visible` counted in `slot`. A `gc_horizon` running meanwhile either reads the
    /// slot's new oldest pin or has published a floor before it read the slots, which this
    /// then reads: a timestamp below the floor is given up for a newer one. (Both sides'
    /// store and load are sequentially consistent, so one of them sees the other's.)
    pub fn pin_visible_in(&self, slot: &Arc<PinSlot>) -> SnapshotPin {
        loop {
            let ts = self.visible_ts();
            // (When not the slot's oldest, an older pin of the slot holds it already.)
            if !slot.add(ts) || self.gc_floor.load(Ordering::SeqCst) <= ts {
                return SnapshotPin {
                    owner: PinOwner::Slot(slot.clone()),
                    ts,
                };
            }
            slot.remove(ts);
        }
    }

    /// The block cache's size (bytes): memory other caches size themselves by.
    pub fn cache_capacity(&self) -> usize {
        self.opts.cache.capacity_bytes()
    }

    /// A snapshot of every committed write, pinned: the timestamp is read under the lock
    /// `gc_horizon` reads it under, so no pruning or compaction can take what it sees
    /// between the two.
    pub fn pin_visible(self: &Arc<Self>) -> SnapshotPin {
        let mut s = self.snapshots.lock();
        let ts = self.visible_ts();
        *s.entry(ts).or_insert(0) += 1;
        SnapshotPin {
            owner: PinOwner::Store(self.clone()),
            ts,
        }
    }

    /// Oldest timestamp any reader may still need, the sessions' slots' pins counted. (It
    /// never moves back: a pin is taken of a timestamp another pin holds, or of the visible
    /// one, past `gc_floor` in a slot.)
    pub fn gc_horizon(&self) -> u64 {
        let s = self.snapshots.lock();
        let visible = self.visible_ts();
        // (Before the slots are read: `pin_visible_in`.)
        self.gc_floor.fetch_max(visible, Ordering::SeqCst);
        let mut h = s.keys().next().map_or(visible, |t| (*t).min(visible));
        for slot in self.slots.lock().iter() {
            h = h.min(slot.min.load(Ordering::SeqCst));
        }
        drop(s);
        self.horizon_seen.fetch_max(h, Ordering::AcqRel);
        h
    }

    /// A horizon `gc_horizon` found before, without reading the pins: no newer than the
    /// one it would find now, which is what a scan pruning the memtables' versions needs.
    pub(crate) fn horizon_hint(&self) -> u64 {
        self.horizon_seen.load(Ordering::Acquire)
    }

    pub fn view(&self) -> Arc<View> {
        self.view.load()
    }

    /// Whether reading all of [start, end) is a bulk read: its files' blocks over that
    /// range (decompressed, about `BULK_RATIO` times their stored bytes) are more than a
    /// quarter of the block cache, PostgreSQL's rule for a sequential scan's ring (GetAccessStrategy's
    /// BAS_BULKREAD for relations over NBuffers / 4). Such a read goes through
    /// `bulk_read`, so a full scan of a big table doesn't push out everything else.
    pub fn bulk_range(&self, start: &[u8], end: &[u8]) -> bool {
        self.range_bytes(start, end).saturating_mul(BULK_RATIO) > self.opts.cache.capacity_bytes() as u64 / 4
    }

    /// The stored bytes of the files' blocks that [start, end) meets (an empty `end`:
    /// unbounded), from their indexes: about what a scan of the range reads from files.
    pub fn range_bytes(&self, start: &[u8], end: &[u8]) -> u64 {
        let v = self.view();
        let ssts = v.l0.iter().chain(&v.l1).chain(v.imm.iter().filter_map(|f| match f {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        }));
        let mut bytes = 0u64;
        for s in ssts {
            if !s.overlaps(start, end) {
                continue;
            }
            let last = s.block_count().saturating_sub(1);
            let b = if end.is_empty() { last } else { s.user_block(end).min(last) };
            bytes += s.stored_bytes(s.user_block(start), b);
        }
        bytes
    }

    /// Whether [start, end) (an empty `end`: unbounded) holds at least `bytes` as a scan reads
    /// them: its files' blocks over the range decompressed (about `BULK_RATIO` times their
    /// stored bytes, as `bulk_range` counts them), then its memtables' entries. Stops at
    /// `bytes`; a range whose memtable entries could reach it is walked for at most
    /// `RANGE_WALK` entries (more: true). For a scan's choice of workers
    /// (min_parallel_index_scan_size).
    pub fn range_at_least(&self, start: &[u8], end: &[u8], bytes: u64) -> bool {
        let v = self.view();
        let ssts = v.l0.iter().chain(&v.l1).chain(v.imm.iter().filter_map(|f| match f {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        }));
        let mut held = 0u64;
        for s in ssts {
            if !s.overlaps(start, end) {
                continue;
            }
            let last = s.block_count().saturating_sub(1);
            let b = if end.is_empty() { last } else { s.user_block(end).min(last) };
            held += s.stored_bytes(s.user_block(start), b).saturating_mul(BULK_RATIO);
            if held >= bytes {
                return true;
            }
        }
        // (The memtables' whole sizes first: a range they can't fill is decided without a walk.)
        if held + v.memtables().map(|m| m.bytes() as u64).sum::<u64>() < bytes {
            return false;
        }
        let end_key = order::probe(end);
        let upper = if end.is_empty() { Bound::Unbounded } else { Bound::Excluded(Version::of(&end_key)) };
        let mut walked = 0;
        for m in v.memtables() {
            for e in m.map.range::<Version, _>((Bound::Included(Version::of(&order::probe(start))), upper)) {
                held += (e.key().len() + e.value().as_ref().map_or(0, |v| v.len())) as u64;
                walked += 1;
                if held >= bytes || walked >= RANGE_WALK {
                    return true;
                }
            }
        }
        false
    }

    /// Watch `table` (the first 4 bytes of its keys): until a commit writes one of its keys
    /// (or links a run whose keys span it), `untouched` answers the
    /// last commit ts assigned now. Under the commit lock, with `f` given that ts and run
    /// there first (the table isn't watched when it says no): every commit up to it is in
    /// the memtables or files by then, so `changed_since` there sees it.
    pub fn watch_untouched(&self, table: u32, f: impl FnOnce(u64) -> bool) -> Option<u64> {
        let _c = self.commit.lock();
        let ts = self.assigned.load(Ordering::Acquire);
        if !f(ts) {
            return None;
        }
        self.untouched.lock().insert(table, ts);
        self.untouched_any.store(true, Ordering::Release);
        Some(ts)
    }

    /// The ts `watch_untouched` gave `table`, while no commit has written it since.
    pub fn untouched(&self, table: u32) -> Option<u64> {
        if !self.untouched_any.load(Ordering::Acquire) {
            return None;
        }
        self.untouched.lock().get(&table).copied()
    }

    /// A commit's writes (under the commit lock): the tables they write aren't untouched.
    fn note_untouched(&self, writes: &[(Vec<u8>, Option<Bytes>)]) {
        if !self.untouched_any.load(Ordering::Acquire) {
            return;
        }
        let mut u = self.untouched.lock();
        for (k, v) in writes {
            if u.is_empty() {
                break;
            }
            unwatch_written(&mut u, k, v.as_deref());
        }
        if u.is_empty() {
            self.untouched_any.store(false, Ordering::Release);
        }
    }

    /// Whether a version of a key in [start, end) may have been committed after `ts`: a
    /// memtable entry there, a file overlapping the range whose newest version is, or a range
    /// deletion over it. Never false when one was (a file overlapping it in part can say true
    /// for another range's versions). For VACUUM's skip of a table nothing changed since its
    /// last measure (`txn::unchanged`).
    pub fn changed_since(&self, start: &[u8], end: &[u8], ts: u64) -> bool {
        let v = self.view();
        if v.rdels.iter().any(|r| r.ts > ts && r.overlaps(start, end)) {
            return true;
        }
        for m in v.memtables() {
            if m.max_ts.load(Ordering::Acquire) > ts
                && m.map.range::<Version, _>((Bound::Included(Version::of(&order::probe(start))), Bound::Excluded(Version::of(&order::probe(end))))).any(|e| sst::key_ts(e.key()) > ts)
            {
                return true;
            }
        }
        let ssts = v.l0.iter().chain(&v.l1).chain(v.imm.iter().filter_map(|f| match f {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        }));
        ssts.filter(|s| s.overlaps(start, end))
            .any(|s| s.meta.commit_ts.unwrap_or(s.meta.max_ts) > ts)
    }

    /// The user keys in [start, end) with a version committed after `ts`, sorted, each once:
    /// what `changed_since` looks for, listed. Only the sources holding a version newer than
    /// `ts` are read (a memtable's newest, a file's `commit_ts` or `max_ts`), so its cost is
    /// that of the changes since. Range deletions add no key: the rows they removed are gone.
    pub fn keys_changed_since(&self, start: &[u8], end: &[u8], ts: u64) -> Result<Vec<Vec<u8>>> {
        let v = self.view();
        let mut keys: Vec<Vec<u8>> = Vec::new();
        for m in v.memtables() {
            if m.max_ts.load(Ordering::Acquire) > ts {
                for e in m.map.range::<Version, _>((Bound::Included(Version::of(&order::probe(start))), Bound::Excluded(Version::of(&order::probe(end))))) {
                    if sst::key_ts(e.key()) > ts {
                        keys.push(user_key(e.key()).to_vec());
                    }
                }
            }
        }
        let ssts = v.l0.iter().chain(&v.l1).chain(v.imm.iter().filter_map(|f| match f {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        }));
        for s in ssts.filter(|s| s.overlaps(start, end)) {
            if s.meta.commit_ts.unwrap_or(s.meta.max_ts) <= ts {
                continue;
            }
            // (A linked run's entries are all versions of its commit, newer than `ts` here.)
            let every = s.meta.commit_ts.is_some();
            let mut c = Cursor::level(vec![s.clone()], start, end);
            if let Cursor::Level { fill, .. } = &mut c {
                *fill = false;
            }
            loop {
                c.fill()?;
                let Some((k, _)) = c.head() else { break };
                if every || key_ts(k) > ts {
                    keys.push(user_key(k).to_vec());
                }
                c.advance();
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(keys)
    }

    /// The value of the newest version of `key` visible at `ts` (None if absent or deleted).
    pub fn get(&self, key: &[u8], ts: u64) -> Result<Option<Bytes>> {
        Ok(self.get_version(key, ts)?.and_then(|(_, v)| v))
    }

    /// (commit ts, value) of the newest version visible at `ts`; a tombstone has value None.
    /// A row's out-of-line values are put back (`toast`).
    pub fn get_version(&self, key: &[u8], ts: u64) -> Result<Option<(u64, Option<Bytes>)>> {
        let view = self.view();
        match view.get_version(key, ts)? {
            Some((vts, Some(v))) => Ok(Some((vts, Some(toast::resolve(&view, key, v, ts)?)))),
            other => Ok(other),
        }
    }

    /// `get_version` with a row's value as it is stored (its out-of-line values' pointers).
    pub fn get_version_raw(&self, key: &[u8], ts: u64) -> Result<Option<(u64, Option<Bytes>)>> {
        self.view().get_version(key, ts)
    }

    /// Commit ts of the newest version of `key`, committed or deleted (for conflict checks).
    pub fn latest_version_ts(&self, key: &[u8]) -> Result<Option<u64>> {
        Ok(self.get_version_raw(key, u64::MAX >> 1)?.map(|(ts, _)| ts))
    }

    /// Whether `key`'s newest version (`latest_version_ts`) was committed after `ts`, read
    /// only from the sources that may hold such a version: a row's recheck after its lock,
    /// whose snapshot is recent, leaves the older files (and their blooms and blocks) alone.
    pub fn changed_after(&self, key: &[u8], ts: u64) -> Result<bool> {
        let view = self.view();
        // (A range deletion after `ts` makes a deletion of an older version: read it all.)
        if view.rdels.iter().any(|r| r.ts > ts) {
            return Ok(self.latest_version_ts(key)?.is_some_and(|t| t > ts));
        }
        let seek = mvcc_key(key, u64::MAX >> 1);
        Ok(point::newest_after(&view, key, &seek, ts)?.is_some_and(|(t, _)| t > ts))
    }
}

impl View {
    /// A view of `files` alone, newest first: a transaction's spilled writes
    /// (`txn::spill`), read with the store's own merging and version rules.
    pub fn of_files(files: Vec<Arc<SstReader>>) -> Arc<View> {
        View::of_files_with(files, Vec::new())
    }

    /// `of_files`, with range deletions (a transaction's own, at their journal places).
    pub fn of_files_with(files: Vec<Arc<SstReader>>, rdels: Vec<rdel::RangeDel>) -> Arc<View> {
        Arc::new(View {
            mem: Arc::new(Memtable::new(0, 0)),
            imm: Vec::new(),
            l0: files,
            l1: Vec::new(),
            rdels: Arc::new(rdel::RangeDels::new(rdels)),
        })
    }

    /// Ascending scan of user keys in [start, end) at `ts`, nothing pruned.
    pub fn scan(self: &Arc<Self>, start: &[u8], end: &[u8], ts: u64) -> Scan {
        Scan::new(self.clone(), start.to_vec(), end.to_vec(), ts, 0, false)
    }

    /// Descending scan of user keys in [start, end) at `ts`.
    pub fn scan_rev(self: &Arc<Self>, start: &[u8], end: &[u8], ts: u64) -> RevScan {
        RevScan::new(self.clone(), start.to_vec(), end.to_vec(), ts)
    }

    /// (ts, value) of the newest version of `key` at or before `ts`; a tombstone has value None.
    pub fn get_version(&self, key: &[u8], ts: u64) -> Result<Option<(u64, Option<Bytes>)>> {
        let seek = mvcc_key(key, ts);
        let hit = point::newest(self, key, &seek, true, &mut [], &mut sst::BlockPos::default())?;
        Ok(point::deleted_by_range(self, key, hit, ts))
    }
}

impl Store {
    /// `get_version` of each of `keys` (ascending, no duplicates), read together: one view
    /// of the sources, each file's blocks read once for the keys falling in them (an index
    /// scan's heap fetches, a run at a time).
    pub fn get_versions(
        &self,
        keys: &[&[u8]],
        ts: u64,
    ) -> Result<Vec<Option<(u64, Option<Bytes>)>>> {
        self.get_versions_with(keys, ts, true)
    }

    /// `get_versions` with rows as they are stored (their out-of-line values' pointers).
    pub fn get_versions_raw(&self, keys: &[&[u8]], ts: u64) -> Result<Vec<Option<(u64, Option<Bytes>)>>> {
        self.get_versions_with(keys, ts, false)
    }

    /// The rows visible at `ts` under `keys` (strictly ascending), each in its key's place
    /// (None: no visible row), read together (`PointReader::get_sorted`); with their
    /// out-of-line values put back when `resolve`.
    pub fn get_sorted<K: AsRef<[u8]>>(&self, keys: &[K], ts: u64, resolve: bool) -> Result<Vec<Option<Bytes>>> {
        self.point_reader(ts, false).get_sorted(keys, resolve)
    }

    /// `get_sorted`, rows of column blocks made of the columns `cols` marks alone, the others
    /// NULL (`PointReader::get_sorted_cols`).
    pub fn get_sorted_cols<K: AsRef<[u8]>>(&self, keys: &[K], ts: u64, resolve: bool, cols: &[bool]) -> Result<Vec<Option<Bytes>>> {
        self.point_reader(ts, false).get_sorted_cols(keys, resolve, Some(cols))
    }

    /// Whether its files' blocks of rows are written as column blocks (`StoreOptions::
    /// colblocks`): readers of some columns then ask for those alone.
    pub fn colblocks(&self) -> bool {
        self.opts.colblocks
    }

    fn get_versions_with(&self, keys: &[&[u8]], ts: u64, resolve: bool) -> Result<Vec<Option<(u64, Option<Bytes>)>>> {
        debug_assert!(keys.windows(2).all(|w| w[0] < w[1]));
        // (The keys are rows an index or a bitmap named: the last level holds the ones no
        // newer source had, so its bloom filters would only cost.)
        let mut r = self.point_reader(ts, false);
        keys.iter().map(|k| self.get_with(&mut r, k, resolve)).collect()
    }

    /// A reader of single keys at `ts` (`point::PointReader`: blocks kept from key to key),
    /// over the sources as they are now: made once the snapshot's commits are visible.
    /// `bloom_last`: keys that may not exist (the last level's bloom filters checked too).
    pub fn point_reader(&self, ts: u64, bloom_last: bool) -> point::PointReader {
        point::PointReader::new(self.view(), ts, bloom_last, self.opts.colblocks)
    }

    /// `get_version` of `key` through `r` (at its snapshot), the hot ranges first; with a
    /// row's out-of-line values put back when `resolve`.
    pub fn get_with(&self, r: &mut point::PointReader, key: &[u8], resolve: bool) -> Result<Option<(u64, Option<Bytes>)>> {
        let ts = r.ts();
        let hit = match self.hot.get(key, ts) {
            Some(hit) => hit,
            None => r.get_raw(key)?,
        };
        match hit {
            Some((vts, Some(v))) if resolve && toast::has_external(&v) => {
                Ok(Some((vts, Some(toast::resolve(r.view(), key, v, ts)?))))
            }
            other => Ok(other),
        }
    }

    /// `get_with` (out-of-line values put back) in a store writing column blocks (storage format
    /// 5), for a reader that decodes rows itself: a column block's row as its block and row
    /// (`PointReader::get_raw_found`).
    pub fn get_found_with(&self, r: &mut point::PointReader, key: &[u8]) -> Result<Option<point::Found>> {
        let ts = r.ts();
        let hit = match self.hot.get(key, ts) {
            Some(hit) => hit.map(|(t, v)| (t, v.map(point::Found::Bytes))),
            None => r.get_raw_found(key)?,
        };
        match hit {
            Some((_, Some(point::Found::Bytes(v)))) if toast::has_external(&v) => Ok(Some(point::Found::Bytes(toast::resolve(r.view(), key, v, ts)?))),
            Some((_, v)) => Ok(v),
            None => Ok(None),
        }
    }

    /// The first row visible at `r`'s snapshot with a user key in [start, end) (an empty
    /// `end`: unbounded): an equality lookup's row (a unique index's, a primary key's), read
    /// without a merging scan; the hot ranges first. With its out-of-line values put back
    /// when `resolve`. `First::Unknown`: scan the range instead.
    pub fn first_with(&self, r: &mut point::PointReader, start: &[u8], end: &[u8], resolve: bool) -> Result<point::First> {
        let ts = r.ts();
        let first = match self.hot.scan(start, end, ts) {
            Some(rows) => match rows.into_iter().next() {
                Some((k, v)) => point::First::Row(k.to_vec(), v),
                None => point::First::None,
            },
            None => r.first_raw(start, end)?,
        };
        Ok(match first {
            point::First::Row(k, v) if resolve && toast::has_external(&v) => {
                let v = toast::resolve(r.view(), &k, v, ts)?;
                point::First::Row(k, v)
            }
            other => other,
        })
    }

    /// `first_with` of values as stored, the row's value lent to `f` (`First::Row` then holds
    /// no key and no value: `PointReader::first_raw_to`).
    pub fn first_to(&self, r: &mut point::PointReader, start: &[u8], end: &[u8], f: &mut dyn FnMut(&[u8])) -> Result<point::First> {
        match self.hot.scan(start, end, r.ts()) {
            Some(rows) => Ok(match rows.first() {
                Some((_, v)) => {
                    f(v);
                    point::First::Row(Vec::new(), Bytes::new())
                }
                None => point::First::None,
            }),
            None => r.first_raw_to(start, end, f),
        }
    }

    /// The first row of [start, end) visible at `ts`, or (`last`) the last, as stored, when a
    /// kept hot range holds the range (None: it doesn't; scan instead): one row read where
    /// `scan_raw` would copy the range (an index's least or greatest entry, the planner's
    /// get_actual_variable_range).
    pub fn end_kept(&self, start: &[u8], end: &[u8], ts: u64, last: bool) -> Option<Option<(Bytes, Bytes)>> {
        self.hot.end(start, end, ts, last)
    }

    /// `first_with` (values as stored) for a lookup a scan would otherwise make: the hot
    /// ranges as `scan_raw` reads them, the probe counted toward keeping its range hot as a
    /// scan is.
    pub fn first_noted(&self, r: &mut point::PointReader, start: &[u8], end: &[u8]) -> Result<point::First> {
        let first = |rows: Vec<(Bytes, Bytes)>| match rows.into_iter().next() {
            Some((k, v)) => point::First::Row(k.to_vec(), v),
            None => point::First::None,
        };
        if let Some(rows) = self.hot.scan(start, end, r.ts()) {
            return Ok(first(rows));
        }
        if let Some(p) = hot::covering(start, end)
            && !self.discard.claims(&p)
            && self.hot.note_scan(p)
            // (Kept from now on; a failure to read it leaves it to the probe.)
            && self.keep_hot(p).is_ok()
            && let Some(rows) = self.hot.scan(start, end, r.ts())
        {
            return Ok(first(rows));
        }
        r.first_raw(start, end)
    }

    /// Ascending scan of user keys in [start, end) at snapshot `ts`, rows with their
    /// out-of-line values put back (`toast`).
    pub fn scan(&self, start: &[u8], end: &[u8], ts: u64) -> Scan {
        let mut s = self.scan_raw(start, end, ts);
        s.resolve = true;
        s
    }

    /// `scan` with rows as they are stored (their out-of-line values' pointers).
    pub fn scan_raw(&self, start: &[u8], end: &[u8], ts: u64) -> Scan {
        if let Some(rows) = self.hot.scan(start, end, ts) {
            return Scan::of_rows(self.view(), rows, ts);
        }
        if let Some(p) = hot::covering(start, end)
            && !self.discard.claims(&p)
            && self.hot.note_scan(p)
        {
            // (Kept from now on; a failure to read it leaves it to the merging scan.)
            if self.keep_hot(p).is_ok()
                && let Some(rows) = self.hot.scan(start, end, ts)
            {
                return Scan::of_rows(self.view(), rows, ts);
            }
        }
        // (A run of deleted keys a scan found before at a snapshot at or before this one,
        // nothing written into it since, is stepped over: `dead`.)
        let start = match self.dead.skip(start, ts) {
            Some(live) if !end.is_empty() && live.as_slice() >= end => return Scan::of_rows(self.view(), Vec::new(), ts),
            Some(live) => live,
            None => start.to_vec(),
        };
        let mut s = Scan::new(self.view(), start.clone(), end.to_vec(), ts, self.horizon_hint(), self.opts.colblocks);
        s.dead = Some((self.dead.clone(), start));
        s
    }

    /// `scan_raw` of a kept hot range, only the rows whose stored value `keep` takes (see
    /// `hot::Hot::scan_kept`); None when no kept range holds [start, end) (nothing called).
    pub fn scan_raw_kept(&self, start: &[u8], end: &[u8], ts: u64, keep: &mut dyn FnMut(&[u8]) -> bool) -> Option<Scan> {
        let rows = self.hot.scan_kept(start, end, ts, keep)?;
        Some(Scan::of_rows(self.view(), rows, ts))
    }

    /// Keep relation range `p` as version chains (`hot`), read from the sources under the
    /// commit lock. (Not waited for long: a scan under the commit lock, or a busy one,
    /// leaves it to a later scan.)
    fn keep_hot(&self, p: hot::Prefix) -> Result<()> {
        let Some(_c) = self.commit.try_lock_for(std::time::Duration::from_millis(2)) else {
            return Err(internal("commit lock busy"));
        };
        let horizon = self.gc_horizon();
        let end = keys::prefix_end(&p);
        let view = self.view();
        // (Not while a range deletion covers some of it: chains don't apply one.)
        if view.rdels.iter().any(|r| r.overlaps(&p, &end)) {
            return Err(internal("a range deletion over the range"));
        }
        let mut merge = Merge::new(sources(&view, &p, &end), end);
        let mut entries = std::iter::from_fn(|| match merge.min() {
            Ok(Some(i)) => Some(Ok(merge.sources[i].take())),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        });
        self.hot.build(p, &mut entries, horizon)
    }

    /// A commit's writes at `ts` into the kept hot ranges (under the commit lock), the
    /// versions their chains drop pruned from the memtables of `view` as well: at once, or
    /// (`trims`) noted as (the write's place in `writes`, the version) for the commit to prune
    /// once its versions are in (`trim_after`). Either way before the commit is visible; a
    /// version a chain drops is older than its key's newest at or before the gc horizon, so no
    /// snapshot sees it.
    fn apply_hot(&self, ts: u64, writes: &[(Vec<u8>, Option<Bytes>)], view: &View, mut trims: Option<&mut smallvec::SmallVec<[(usize, u64); 8]>>) {
        // (The commit's span, before its writes go in: `dead`.)
        self.dead.note(ts, Some(&mut writes.iter().map(|w| w.0.as_slice())));
        // (The write a dropped version is of: `Hot::apply` goes through `writes` in order and
        // names the key by the write's own bytes. A key not among them runs `at` to the end:
        // pruned at once, below, as before.)
        let mut at = 0;
        self.hot.apply(ts, writes, || self.gc_horizon(), |k, t| {
            if let Some(trims) = trims.as_deref_mut() {
                while at < writes.len() && writes[at].0.as_ptr() != k.as_ptr() {
                    at += 1;
                }
                if at < writes.len() {
                    trims.push((at, t));
                    return;
                }
                at = 0;
            }
            let key = mvcc_key(k, t);
            for m in view.memtables() {
                m.map.remove(Version::of(&key));
            }
        });
    }

    /// Version `t` of the key of entry `e` (a version a commit just put in the live memtable)
    /// pruned: reached from `e` along the list (a key's versions lie newest first, side by side)
    /// and marked removed, its unlinking left to the next scan or search passing it: no search of
    /// its own. Not found within a few entries (another key's entries between, or the version in
    /// a frozen memtable): removed from every memtable of `view`, each a search, as before.
    fn trim_after(e: &crossbeam_skiplist::map::Entry<'_, MemKey, Option<Bytes>>, t: u64, view: &View) {
        const HOPS: usize = 4;
        let k = e.key();
        let user = &k[..k.len().saturating_sub(8)];
        let target = mvcc_key(user, t);
        let mut cur = e.next();
        for _ in 0..HOPS {
            let Some(n) = cur else { break };
            match order::cmp(n.key(), &target) {
                std::cmp::Ordering::Equal => {
                    if n.mark_removed() {
                        #[cfg(test)]
                        TRIM_MARKED.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    break;
                }
                std::cmp::Ordering::Greater => break,
                std::cmp::Ordering::Less => cur = n.next(),
            }
        }
        #[cfg(test)]
        TRIM_SEARCHED.fetch_add(1, Ordering::Relaxed);
        for m in view.memtables() {
            m.map.remove(Version::of(&target));
        }
    }

    /// Atomically apply `writes` at a new commit timestamp. `check` runs under the commit lock
    /// (for conflict detection) and may veto the commit.
    ///
    /// Group commit: the commit's WAL record and memtable entries go in under the commit
    /// lock, then it waits (without the lock) for an fsync covering it, which one waiting
    /// commit does for all those appended so far. It becomes visible with that fsync (in
    /// timestamp order: every earlier commit is in the memtable by then), before this
    /// returns; snapshots taken meanwhile don't see it, as a transaction whose commit record
    /// isn't flushed yet isn't seen in Postgres.
    pub fn commit(
        self: &Arc<Self>,
        writes: Vec<(Vec<u8>, Option<Bytes>)>,
        check: impl FnOnce(&Store) -> Result<()>,
    ) -> Result<u64> {
        self.commit_grouped(writes, |s, _| check(s), |_| {}, |_| {})
    }

    /// Whether a commit of `writes` is big enough to go in as an SST of its own
    /// (`ingest_locked`): a quarter of a memtable.
    fn ingests(&self, writes: &[(Vec<u8>, Option<Bytes>)]) -> bool {
        let limit = self.opts.memtable_bytes / 4;
        let mut n = 0usize;
        for (k, v) in writes {
            n += k.len() + v.as_ref().map_or(0, |v| v.len()) + 16;
            if n >= limit {
                return true;
            }
        }
        false
    }

    fn manifest_sync(&self, sync: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
        #[cfg(test)]
        let sync = || {
            if self.fail_manifest_sync.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)) == Ok(1) {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
            sync()
        };
        sync().inspect_err(|_| self.fence())
    }

    /// The outcome of a failed sync is known only after recovery. Stop writers
    /// and wake group followers before releasing the lock protecting the sync.
    pub(crate) fn fence(&self) {
        let first = !self.fenced.swap(true, Ordering::AcqRel);
        self.closing.store(true, Ordering::Release);
        self.closed.store(true, Ordering::Release);
        self.wake_durable();
        if first && let Some(stop) = self.on_fence.get() {
            stop();
        }
    }

    #[cfg(test)]
    pub(crate) fn fail_next_wal_sync(&self) {
        self.commit.lock().wal.handle().fail_next_sync_data.store(true, Ordering::Relaxed);
    }

    pub(crate) fn fenced(&self) -> bool {
        self.fenced.load(Ordering::Acquire)
    }

    pub(crate) fn check_fence(&self) -> Result<()> {
        if self.fenced() { Err(self.closed_error()) } else { Ok(()) }
    }

    fn closed_error(&self) -> crate::error::Error {
        if self.fenced() { crate::error::Error::crash_shutdown() } else { internal("database is closed") }
    }

    /// A failed WAL sync closes the store. A later sync can succeed after EIO even
    /// though the data was lost. Only the already durable prefix can be acknowledged.
    fn check_wal_open(&self, ts: u64) -> Result<()> {
        if self.closed.load(Ordering::Acquire) && self.durable.load(Ordering::Acquire) < ts {
            // A background manifest failure can race an unrelated WAL sync.
            // Let its leader finish publishing before failing any follower.
            let _c = self.commit_for_sync();
            if self.durable.load(Ordering::Acquire) < ts {
                return Err(self.closed_error());
            }
        }
        Ok(())
    }

    /// Direct commits and rotations sync under the commit lock. First wait for any
    /// group leader syncing outside it, in the same lock order as `wait_durable`.
    /// Once we hold the commit lock the next leader cannot flush or sync until we
    /// release it. Wake any waiters that mistook us for a leader, even if the
    /// operation about to run fails before syncing.
    fn commit_for_sync(&self) -> parking_lot::MutexGuard<'_, CommitState> {
        if !self.opts.sync {
            return self.commit.lock();
        }
        let leader = self.sync_lock.lock();
        let c = self.commit.lock();
        drop(leader);
        if self.durable.load(Ordering::Acquire) < self.assigned.load(Ordering::Acquire) {
            self.wake_durable();
        }
        c
    }

    /// Wait until commit `ts` is fsynced (and so visible), fsyncing the WAL for every commit
    /// appended so far when no other commit is doing it.
    fn wait_durable(&self, ts: u64) -> Result<()> {
        self.wait_group(ts, &CommitDelay::Off)
    }

    fn wait_group(&self, ts: u64, delay: &CommitDelay) -> Result<()> {
        while self.durable.load(Ordering::Acquire) < ts {
            self.check_wal_open(ts)?;
            // Another commit is fsyncing: sleep until it is done (it may cover this one),
            // then sync if it didn't.
            let Some(_g) = self.sync_lock.try_lock() else {
                let mut w = self.durable_wait.0.0.lock();
                while self.durable.load(Ordering::Acquire) < ts && self.sync_lock.is_locked()
                    && !self.closed.load(Ordering::Acquire)
                {
                    // (A bound on the sleep: a store closed meanwhile wakes no one.)
                    self.durable_wait.1.wait_for(&mut w, std::time::Duration::from_millis(50));
                }
                continue;
            };
            if self.durable.load(Ordering::Acquire) >= ts {
                // A later commit may have seen the lock taken and gone to sleep.
                // No sync of ours ends to wake it.
                drop(_g);
                self.wake_durable();
                break;
            }
            // XLogFlush: only the leader delays. Leave the commit lock free
            // for followers to append, then choose the file and sync prefix
            // together, even if an async commit already emptied the buffer.
            let micros = match delay {
                CommitDelay::Off => 0,
                CommitDelay::Server => self.server_delay.get().map_or(0, |get| get()),
                CommitDelay::Session(get) => get(),
            };
            #[cfg(test)]
            LAST_DELAY_US.set(micros);
            if micros != 0 {
                std::thread::sleep(std::time::Duration::from_micros(micros.into()));
            }
            // Select the prefix under the commit lock. Direct I/O writes
            // outside it, still serialized by sync_lock through fdatasync.
            let written = {
                let mut c = self.commit.lock();
                // A previous leader or a direct sync may have failed since the
                // first check. Recheck the durable prefix on the closed path.
                if self.closed.load(Ordering::Acquire) {
                    continue;
                }
                c.wal.group().map(|g| (g, self.assigned.load(Ordering::Acquire)))
            };
            let (group, upto) = match written {
                Ok(w) => w,
                Err(e) => {
                    self.fence();
                    return Err(e.fatal());
                }
            };
            if let Err(e) = group.sync() {
                // The commits are in the memtable already and can't be taken back: the
                // store stops (Postgres PANICs on a failed WAL fsync).
                self.fence();
                return Err(crate::error::Error::from(e).fatal());
            }
            self.durable.fetch_max(upto, Ordering::AcqRel);
            self.visible.fetch_max(upto, Ordering::AcqRel);
            // (Woken once the fsync is over: a commit appended after `upto` syncs next.)
            drop(_g);
            self.wake_durable();
            self.refresh_horizon_hint();
        }
        Ok(())
    }

    /// Every commit up to `upto` is fsynced: it is visible.
    fn made_durable(&self, upto: u64) {
        self.durable.fetch_max(upto, Ordering::AcqRel);
        self.visible.fetch_max(upto, Ordering::AcqRel);
        self.wake_durable();
        self.refresh_horizon_hint();
    }

    /// `horizon_hint` brought up to date, as commits made visible move it on: once per
    /// group of commits fsynced together, not per scan.
    fn refresh_horizon_hint(&self) {
        self.gc_horizon();
    }

    /// Wake the commits sleeping in `wait_durable` (`durable` advanced, or the fsync ended).
    fn wake_durable(&self) {
        let _w = self.durable_wait.0.0.lock();
        self.durable_wait.1.notify_all();
    }

    /// `commit_with` for a commit that publishes a new catalog, group-committed as `commit`
    /// is (round 19, agent 76): `appended(ts)` runs under the commit lock once the writes are
    /// in the WAL and memtable (the commit's catalog becomes the one the next commit checks
    /// against), then the fsync is waited for without the lock (one waiting commit does it
    /// for all appended so far), and `after(ts)` runs once they are durable and visible (it
    /// publishes the catalog). Concurrent DDL commits (`pg_restore -j`) each held the
    /// commit lock through their own fsync, so they took turns at the disk's latency.
    pub fn commit_grouped(
        self: &Arc<Self>,
        writes: Vec<(Vec<u8>, Option<Bytes>)>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        appended: impl FnOnce(u64),
        after: impl FnOnce(u64),
    ) -> Result<u64> {
        // Storage writes (e.g. index pages during a statement) are not
        // transaction boundaries. Only a transaction passes its delay.
        self.commit_in_group(&CommitDelay::Off, writes, check, appended, after)
    }

    pub(crate) fn commit_in_group(
        self: &Arc<Self>,
        delay: &CommitDelay,
        mut writes: Vec<(Vec<u8>, Option<Bytes>)>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        appended: impl FnOnce(u64),
        after: impl FnOnce(u64),
    ) -> Result<u64> {
        if !self.opts.sync || self.ingests(&writes) {
            return self.commit_with(writes, check, after);
        }
        let rotate;
        let ts;
        let ranged;
        {
            let mut c = self.commit.lock();
            if self.closed.load(Ordering::Acquire) {
                return Err(self.closed_error());
            }
            check(self, &mut writes)?;
            if writes.is_empty() {
                return Ok(self.visible_ts());
            }
            ts = self.assigned.load(Ordering::Acquire) + 1;
            // (Written by the fsync that makes it durable, `wait_group`, into space taken
            // now: a full disk fails this commit alone, cleanly.)
            refuse_at("append")?;
            c.wal.append_reserved(ts, &writes)?;
            self.assigned.store(ts, Ordering::Release);
            self.sync_assigned.store(ts, Ordering::Release);
            ranged = self.note_rdels(writes.iter().map(|(k, v)| (k.as_slice(), v.as_deref())), ts);
            let view = self.view.load();
            // (The versions the hot chains drop, pruned once this commit's versions are in: each
            // reached from its key's new version (`trim_after`), not searched for.)
            let mut trims = smallvec::SmallVec::<[(usize, u64); 8]>::new();
            #[cfg(test)]
            let plain = PLAIN_TRIMS.with(|p| p.get());
            #[cfg(not(test))]
            let plain = false;
            self.apply_hot(ts, &writes, &view, (!plain).then_some(&mut trims));
            self.note_untouched(&writes);
            let mem = view.mem.clone();
            match trims.is_empty() {
                true => {
                    for (k, v) in writes {
                        mem.insert(&k, v, ts);
                    }
                }
                false => {
                    debug_assert!(trims.windows(2).all(|w| w[0].0 <= w[1].0), "trims in write order");
                    let mut kept = smallvec::SmallVec::<[(usize, crossbeam_skiplist::map::Entry<'_, MemKey, Option<Bytes>>); 4]>::new();
                    for (i, (k, v)) in writes.iter_mut().enumerate() {
                        let e = mem.insert_entry(k, v.take(), ts);
                        if trims.iter().any(|&(j, _)| j == i) {
                            kept.push((i, e));
                        }
                    }
                    #[cfg(test)]
                    BETWEEN_INSERT_AND_TRIM.with(|f| {
                        if let Some(f) = f.borrow_mut().as_mut() {
                            f();
                        }
                    });
                    for &(i, t) in &trims {
                        match kept.iter().find(|(j, _)| *j == i) {
                            Some((_, e)) => Self::trim_after(e, t, &view),
                            // (Never: every trim's write is kept above. Pruned by searching, as
                            // before, rather than a panic under the commit lock.)
                            None => {
                                if let Some((k, _)) = writes.get(i) {
                                    let key = mvcc_key(k, t);
                                    for m in view.memtables() {
                                        m.map.remove(Version::of(&key));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            appended(ts);
            rotate = (mem.bytes() >= self.opts.memtable_bytes).then_some(mem);
        }
        self.wait_group(ts, delay).map_err(|e| e.uncertain(ts))?;
        after(ts);
        if let Some(m) = &rotate {
            self.rotate_full(m);
        }
        if rotate.is_some() || ranged {
            self.schedule_background();
        }
        Ok(ts)
    }

    /// `commit` for `synchronous_commit = off` (PostgreSQL's asynchronous commit): the
    /// writes go into the WAL and the memtable under the commit lock as `commit_grouped`'s
    /// do, and are visible (and this returns) without waiting for the WAL fsync. The WAL
    /// writer fsyncs them within `wal_writer_delay_ms` (PostgreSQL: wal_writer_delay, at
    /// most three times it); a later synchronous commit's fsync covers them too. A crash
    /// before that loses them, and only a suffix of commits: the WAL is replayed in commit
    /// order up to its last whole record. (A synchronous commit before it still waiting for
    /// its fsync is waited for: commits become visible in timestamp order, and that one
    /// mustn't be seen before it is durable.)
    pub fn commit_async(
        self: &Arc<Self>,
        mut writes: Vec<(Vec<u8>, Option<Bytes>)>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        wal_writer_delay_ms: u64,
    ) -> Result<u64> {
        if !self.opts.sync || self.ingests(&writes) {
            return self.commit_with(writes, check, |_| {});
        }
        let (ts, before, rotate);
        {
            let mut c = self.commit.lock();
            if c.wal.direct() {
                // Finish any detached direct write before append_now
                // switches this WAL to buffered writes. Keep lock order.
                drop(c);
                c = self.commit_for_sync();
            }
            if self.closed.load(Ordering::Acquire) {
                return Err(self.closed_error());
            }
            check(self, &mut writes)?;
            if writes.is_empty() {
                return Ok(self.visible_ts());
            }
            ts = self.assigned.load(Ordering::Acquire) + 1;
            // (Visible before its fsync: written now, with any group commits' before it.)
            c.wal.append_now(ts, &writes)?;
            self.assigned.store(ts, Ordering::Release);
            before = self.sync_assigned.load(Ordering::Acquire);
            let view = self.view.load();
            self.apply_hot(ts, &writes, &view, None);
            self.note_untouched(&writes);
            let mem = view.mem.clone();
            for (k, v) in writes {
                mem.insert(&k, v, ts);
            }
            rotate = (mem.bytes() >= self.opts.memtable_bytes).then_some(mem);
        }
        if self.durable.load(Ordering::Acquire) < before {
            self.wait_durable(before).map_err(|e| e.uncertain(ts))?;
        }
        self.check_wal_open(ts).map_err(|e| e.uncertain(ts))?;
        self.visible.fetch_max(ts, Ordering::AcqRel);
        self.wal_writer_delay.store(wal_writer_delay_ms.max(1), Ordering::Relaxed);
        self.wal_writer();
        if let Some(m) = &rotate {
            self.rotate_full(m);
            self.schedule_background();
        }
        // Once visible, an async commit cannot be aborted. A later sync
        // failure still fences subsequent writes and durability waits.
        Ok(ts)
    }

    /// XLogInsert without XLogFlush, for a value logged ahead that nothing has used yet.
    /// It is durable and visible once a sync covers it: that of any commit after it, or the
    /// WAL writer's. Returns its timestamp, for a transaction that must wait for it.
    pub fn log_unwaited(self: &Arc<Self>, key: Vec<u8>, value: Bytes) -> Result<u64> {
        let writes = [(key, Some(value))];
        if !self.opts.sync {
            return self.commit(writes.into(), |_| Ok(()));
        }
        let (ts, rotate);
        {
            let mut c = self.commit.lock();
            if self.closed.load(Ordering::Acquire) {
                return Err(self.closed_error());
            }
            ts = self.assigned.load(Ordering::Acquire) + 1;
            c.wal.append_reserved(ts, &writes)?;
            // (Not `sync_assigned`: no one was promised it, so an asynchronous commit
            // after it may become visible first.)
            self.assigned.store(ts, Ordering::Release);
            let view = self.view.load();
            self.apply_hot(ts, &writes, &view, None);
            self.note_untouched(&writes);
            let mem = view.mem.clone();
            for (k, v) in writes {
                mem.insert(&k, v, ts);
            }
            rotate = (mem.bytes() >= self.opts.memtable_bytes).then_some(mem);
        }
        self.wal_writer();
        if let Some(m) = &rotate {
            self.rotate_full(m);
            self.schedule_background();
        }
        Ok(ts)
    }

    /// Wait for the record `log_unwaited` put at `ts`: a commit's flush (`delay`).
    pub(crate) fn flush_logged(&self, ts: u64, delay: &CommitDelay) -> Result<()> {
        if self.opts.sync { self.wait_group(ts, delay) } else { Ok(()) }
    }

    /// Wait until everything up to `ts` is visible. The last of it may be a record no one
    /// waits for (`log_unwaited`): this syncs it, not the WAL writer some time later.
    pub fn wait_visible(&self, ts: u64) -> Result<()> {
        self.flush_logged(ts, &CommitDelay::Off)?;
        while self.visible.load(Ordering::Acquire) < ts {
            // (Its leader is between the two: `wait_group`.)
            std::thread::yield_now();
        }
        Ok(())
    }

    /// Make sure the WAL writer runs: a thread that fsyncs the WAL every
    /// `wal_writer_delay` while asynchronous commits wait for it, and ends when none do.
    fn wal_writer(self: &Arc<Self>) {
        if self.wal_writer.swap(true, Ordering::AcqRel) {
            return;
        }
        let store = Arc::downgrade(self);
        let spawned = std::thread::Builder::new().name("roll-walwriter".into()).spawn(move || {
            loop {
                let delay = match store.upgrade() {
                    Some(s) => s.wal_writer_delay.load(Ordering::Relaxed),
                    None => return,
                };
                std::thread::sleep(std::time::Duration::from_millis(delay));
                let Some(s) = store.upgrade() else { return };
                if s.closed.load(Ordering::Acquire) {
                    s.wal_writer.store(false, Ordering::Release);
                    return;
                }
                let upto = s.assigned.load(Ordering::Acquire);
                if s.durable.load(Ordering::Acquire) < upto {
                    // (A failed fsync closes the store: `wait_durable`.)
                    let _ = s.wait_durable(upto);
                    continue;
                }
                // Nothing to write: done, unless a commit came in meanwhile (it found the
                // flag still set and left the writing to this thread).
                s.wal_writer.store(false, Ordering::Release);
                if s.durable.load(Ordering::Acquire) >= s.assigned.load(Ordering::Acquire)
                    || s.wal_writer.swap(true, Ordering::AcqRel)
                {
                    return;
                }
            }
        });
        if spawned.is_err() {
            // (No thread: the commit waits for its own fsync instead.)
            self.wal_writer.store(false, Ordering::Release);
            let _ = self.wait_durable(self.assigned.load(Ordering::Acquire));
        }
    }

    /// Like `commit`, and `after(ts)` runs under the commit lock once the writes are visible
    /// (used to publish a new catalog atomically with the data).
    /// (`check` may also change the writes: a catalog carried onto the current one.)
    pub fn commit_with(
        self: &Arc<Self>,
        mut writes: Vec<(Vec<u8>, Option<Bytes>)>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        after: impl FnOnce(u64),
    ) -> Result<u64> {
        let rotate;
        let ts;
        let mut ranged = false;
        let ingest = self.ingests(&writes);
        {
            let mut c = self.commit_for_sync();
            // (Checked under the commit lock: `close` rotates under it, so no commit lands
            // in a WAL or memtable after the store's last flush.)
            if self.closed.load(Ordering::Acquire) {
                return Err(self.closed_error());
            }
            check(self, &mut writes)?;
            if writes.is_empty() {
                return Ok(self.visible_ts());
            }
            ts = self.assigned.load(Ordering::Acquire) + 1;
            if ingest {
                self.note_untouched(&writes);
                self.ingest_locked(&mut c, ts, writes)?;
                after(ts);
                rotate = None;
            } else {
                c.wal.append_now(ts, &writes)?;
                // (Also makes every group commit appended before this one durable.) The record
                // is in the file by now (`append_now`): a failed fsync can't take it back, and
                // a crash would replay the commit this reports failed, so the store stops, as
                // `wait_durable`'s failed fsync does (Postgres PANICs).
                if self.opts.sync
                    && let Err(e) = c.wal.sync()
                {
                    self.fence();
                    return Err(e.fatal().uncertain(ts));
                }
                self.assigned.store(ts, Ordering::Release);
                ranged = self.note_rdels(writes.iter().map(|(k, v)| (k.as_slice(), v.as_deref())), ts);
                let view = self.view.load();
                self.apply_hot(ts, &writes, &view, None);
                self.note_untouched(&writes);
                let mem = view.mem.clone();
                for (k, v) in writes {
                    mem.insert(&k, v, ts);
                }
                self.made_durable(ts);
                after(ts);
                rotate = (mem.bytes() >= self.opts.memtable_bytes).then_some(mem);
            }
        }
        if let Some(m) = &rotate {
            self.rotate_full(m);
        }
        if rotate.is_some() || ingest || ranged {
            self.schedule_background();
        }
        Ok(ts)
    }

    /// Commit writes too many to hold in memory (a transaction's spilled ones, `txn::spill`):
    /// `writes` come in key order (strictly ascending: each key's last write) and go in as
    /// an SST of their own (`ingest_locked`), merged with the writes `check` gives under the
    /// commit lock (the catalog's records: sorted here, winning over `writes`); `each` checks
    /// every key of `writes` under the lock as it is written. `keys`: about how many.
    pub fn commit_sorted(
        self: &Arc<Self>,
        keys: usize,
        writes: &mut dyn Iterator<Item = Result<(Vec<u8>, Option<Bytes>)>>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        each: &dyn Fn(&Store, &[u8]) -> Result<()>,
        after: impl FnOnce(u64),
        linked: Vec<Arc<SstReader>>,
    ) -> Result<u64> {
        self.commit_rewriting(keys, writes, check, each, after, linked, None)
    }

    /// `commit_sorted` of a transaction that holds a statement's rewrite of its table
    /// (`rewrite`): the files, and which of `linked` hold that statement's deletions of the
    /// table's rows. The rewrite waits from this commit on to take the table's place
    /// (`install_rewrites`); a commit that fails drops it.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_rewriting(
        self: &Arc<Self>,
        keys: usize,
        writes: &mut dyn Iterator<Item = Result<(Vec<u8>, Option<Bytes>)>>,
        check: impl FnOnce(&Store, &mut Vec<(Vec<u8>, Option<Bytes>)>) -> Result<()>,
        each: &dyn Fn(&Store, &[u8]) -> Result<()>,
        after: impl FnOnce(u64),
        linked: Vec<Arc<SstReader>>,
        rewrite: Option<(rewrite::Prepared, Vec<usize>)>,
    ) -> Result<u64> {
        let ts;
        {
            let mut c = self.commit_for_sync();
            if self.closed.load(Ordering::Acquire) {
                return Err(self.closed_error());
            }
            let mut extra = Vec::new();
            check(self, &mut extra)?;
            sort_writes(&mut extra);
            ts = self.assigned.load(Ordering::Acquire) + 1;
            self.ingest_stream_locked(&mut c, ts, keys, writes, extra, each, linked, rewrite)?;
            after(ts);
        }
        self.schedule_background();
        Ok(ts)
    }

    /// Commit `writes` at `ts` as an SST of their own instead of WAL records and memtable
    /// entries (a bulk load's, an index build's): written once, with no copy in memory. The
    /// memtable is frozen first, so every earlier commit is in an older source; the file is
    /// fsynced and in the manifest's L0 (durable) before the commit is visible, and joins
    /// the view's L0 when the memtables frozen before it have been flushed (`flush_all`).
    /// After a crash, the WAL's commits before and after it are replayed around it
    /// (`Store::open`).
    fn ingest_locked(
        &self,
        c: &mut CommitState,
        ts: u64,
        mut writes: Vec<(Vec<u8>, Option<Bytes>)>,
    ) -> Result<()> {
        // (A transaction's writes come sorted; others are sorted here.)
        sort_writes(&mut writes);
        let n = writes.len();
        self.ingest_stream_locked(c, ts, n, &mut writes.into_iter().map(Ok), Vec::new(), &|_, _| Ok(()), Vec::new(), None)
    }

    /// `ingest_locked` of `writes` coming in key order (strictly ascending), merged with
    /// `extra` (sorted, winning over `writes` on a key); `each` checks each key of `writes`
    /// first and fails the commit (a serializable commit's conflict check). `keys` is about
    /// how many keys there are (the bloom filter's size).
    fn ingest_stream_locked(
        &self,
        c: &mut CommitState,
        ts: u64,
        keys: usize,
        writes: &mut dyn Iterator<Item = Result<(Vec<u8>, Option<Bytes>)>>,
        extra: Vec<(Vec<u8>, Option<Bytes>)>,
        each: &dyn Fn(&Store, &[u8]) -> Result<()>,
        linked: Vec<Arc<SstReader>>,
        rewrite: Option<(rewrite::Prepared, Vec<usize>)>,
    ) -> Result<()> {
        // (Its writes don't go through `apply_hot`.)
        self.hot.clear();
        self.dead.note(ts, None);
        // (The tables it writes aren't untouched: its keys', and those its linked runs span.)
        let mut untouched = self.untouched_any.load(Ordering::Acquire).then(|| self.untouched.lock());
        if let Some(u) = untouched.as_mut() {
            for f in &linked {
                let (lo, hi) = (key_table(&f.meta.first_key), key_table(&f.meta.last_key));
                // (A run of one table's index entries, an index build's, leaves its rows and
                // out-of-line values alone.)
                let (first, last) = (&f.meta.first_key[..], &f.meta.last_key[..]);
                if lo == hi && first >= &keys::index_prefix(lo, 1)[..] && last < &toast::prefix(lo)[..] {
                    continue;
                }
                u.retain(|t, _| *t < lo || *t > hi);
            }
        }
        self.rotate_locked(c)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // (Uncompressed: the commit waits for this file, and compaction, in the background,
        // compresses it when it moves to L1.)
        let mut w = self.l0_writer(id, false)?;
        w.expect_keys(keys + extra.len());
        let mut key = Vec::new();
        let mut markers: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        let mut add = |w: &mut SstWriter, k: &[u8], v: Option<&[u8]>| {
            if rdel::is_marker(k) {
                markers.push((k.to_vec(), v.map(<[u8]>::to_vec)));
            }
            // (Once no table is watched, the commit's other keys aren't looked at.)
            if let Some(u) = untouched.as_mut()
                && !u.is_empty()
            {
                unwatch_written(u, k, v);
            }
            key.clear();
            key.extend_from_slice(k);
            key.extend_from_slice(&(!ts).to_be_bytes());
            w.add(&key, v)
        };
        let mut extra = extra.into_iter().peekable();
        let mut fill = || -> Result<()> {
            for item in &mut *writes {
                let (k, v) = item?;
                each(self, &k)?;
                let mut shadowed = false;
                while let Some((ek, _)) = extra.peek()
                    && *ek <= k
                {
                    let (ek, ev) = extra.next().unwrap();
                    shadowed |= ek == k;
                    add(&mut w, &ek, ev.as_deref())?;
                }
                if !shadowed {
                    add(&mut w, &k, v.as_deref())?;
                }
            }
            for (ek, ev) in extra.by_ref() {
                add(&mut w, &ek, ev.as_deref())?;
            }
            Ok(())
        };
        if let Err(e) = fill() {
            w.abandon();
            return Err(e);
        }
        if let Some(u) = untouched.take()
            && u.is_empty()
        {
            self.untouched_any.store(false, Ordering::Release);
        }
        let mut files: Vec<Arc<SstReader>> = Vec::new();
        if w.entries() == 0 {
            w.abandon();
            if linked.is_empty() {
                // (Nothing to write after all: the commit takes its timestamp alone.)
                self.assigned.store(ts, Ordering::Release);
                self.made_durable(ts);
                return Ok(());
            }
        } else {
            let meta = w.finish()?;
            match SstReader::open(&self.dir, meta, self.opts.cache.clone()) {
                Ok(r) => files.push(Arc::new(r)),
                Err(e) => {
                    let _ = durable::remove_file(&sst::sst_path(&self.dir, id));
                    return Err(e);
                }
            }
        }
        // (On an error, files already made go with their readers.)
        let fail = |files: &[Arc<SstReader>], e| {
            files.iter().for_each(|f| f.mark_obsolete());
            Err(e)
        };
        let linked_at = files.len();
        for run in &linked {
            match self.link_run(run, ts) {
                Ok(r) => files.push(r),
                Err(e) => return fail(&files, e),
            }
        }
        // (A rewrite of a table the transaction scanned, `rewrite`: the runs holding its
        // deletions by their files' ids, to go with the table's old files once the commit is
        // in. A commit that fails below drops it, and its files with it.)
        let rewrite = rewrite.map(|(p, runs)| (p, runs.iter().map(|&i| files[linked_at + i].meta.id).collect::<Vec<u64>>()));
        // (Linked runs no other source holds keys of go to L1 at once: written once, never
        // compacted. L1 changes under `bg` only; when busy, they go to L0 as the others.)
        let bg = if linked.is_empty() { None } else { self.bg.try_lock() };
        {
            let mut m = self.manifest.lock();
            let mut next = m.clone();
            let cur = self.view.load();
            let mut bottom = Vec::with_capacity(files.len());
            for i in 0..files.len() {
                bottom.push(match bg.is_some() {
                    true => match self.alone_at_bottom(&cur, &files, i) {
                        Ok(b) => b,
                        Err(e) => return fail(&files, e),
                    },
                    false => false,
                });
            }
            for (f, b) in files.iter().zip(&bottom) {
                if *b {
                    self.linked_bottom.store(true, Ordering::Release);
                    let at = next.l1.partition_point(|s| user_key(&s.last_key) < user_key(&f.meta.first_key));
                    next.l1.insert(at, f.meta.clone());
                } else {
                    next.l0.insert(l0_place(&next.l0, &f.meta), f.meta.clone());
                }
            }
            next.last_ts = ts;
            next.next_id = self.next_id.load(Ordering::Relaxed);
            match write_manifest(self, &next) {
                Ok(()) => {}
                Err(u) if u.old => return fail(&files, u.error),
                Err(u) => return Err(u.error.uncertain(ts)),
            }
            *m = next;
            // (Handed out before its versions can be read: `last_assigned_ts`.)
            self.assigned.store(ts, Ordering::Release);
            // (The commit is in: its rewrite waits from before a view holds its files, so no
            // compaction finds them without it.)
            if let Some((p, deletes)) = rewrite {
                self.add_rewrite(rewrite::Pending::new(p, deletes, ts));
            }
            let mut v = self.view.write();
            let mut l1 = v.l1.clone();
            let mut imm: Vec<Frozen> = Vec::new();
            for (f, b) in files.into_iter().zip(bottom) {
                if b {
                    let at = l1.partition_point(|s| user_key(&s.meta.last_key) < user_key(&f.meta.first_key));
                    l1.insert(at, f);
                } else {
                    imm.push(Frozen::Sst(f));
                }
            }
            imm.extend(v.imm.iter().cloned());
            let rdels = rdel::noted(&v.rdels, markers.iter().map(|(k, v)| (k.as_slice(), v.as_deref())), ts)
                .map_or_else(|| v.rdels.clone(), Arc::new);
            *v = Arc::new(View {
                mem: v.mem.clone(),
                imm,
                l0: v.l0.clone(),
                l1,
                rdels,
            });
        }
        drop(bg);
        self.made_durable(ts);
        Ok(())
    }

    /// Linked runs a commit left in L0 go to L1 as they are once they stand alone there
    /// (`alone_at_bottom`), before compaction picks its inputs: a REINDEX's or a TRUNCATE and
    /// load's run, whose range a deletion's older files still held at its commit, or one
    /// whose commit found `bg` busy. The files range deletions cover go first
    /// (`collect_ranges`: once no snapshot is older than their markers), so a rebuilt index's
    /// old file goes unread and its new run isn't merged with it; the run is moved by a
    /// manifest edit, nothing written. Only a newer source can meet its range after the look
    /// (L1 changes under `bg` alone, which this holds), which is the order levels keep.
    pub fn place_linked(self: &Arc<Self>) -> Result<()> {
        let linked_in_l0 = |v: &Arc<View>| v.l0.iter().any(|s| s.meta.commit_ts.is_some());
        if !self.view.with(linked_in_l0) {
            return Ok(());
        }
        self.collect_ranges()?;
        let _g = self.bg.lock();
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let view = self.view();
        let mut moving: Vec<Arc<SstReader>> = Vec::new();
        for s in view.l0.iter().filter(|s| s.meta.commit_ts.is_some()) {
            // (Each against the whole view: two runs of one range meet each other and stay.)
            if self.alone_at_bottom(&view, std::slice::from_ref(s), 0)? {
                moving.push(s.clone());
            }
        }
        if moving.is_empty() {
            return Ok(());
        }
        let ids: std::collections::HashSet<u64> = moving.iter().map(|s| s.meta.id).collect();
        {
            let mut m = self.manifest.lock();
            let mut next = m.clone();
            next.l0.retain(|x| !ids.contains(&x.id));
            for f in &moving {
                let at = next.l1.partition_point(|x| user_key(&x.last_key) < user_key(&f.meta.first_key));
                next.l1.insert(at, f.meta.clone());
            }
            next.next_id = self.next_id.load(Ordering::Relaxed);
            write_manifest(self, &next).map_err(|u| u.error)?;
            *m = next;
            let mut v = self.view.write();
            let mut l1 = v.l1.clone();
            for f in &moving {
                let at = l1.partition_point(|x| user_key(&x.meta.last_key) < user_key(&f.meta.first_key));
                l1.insert(at, f.clone());
            }
            debug_assert!(
                l1.windows(2).all(|w| user_key(&w[0].meta.last_key) < user_key(&w[1].meta.first_key)),
                "a linked run placed in L1 overlaps another L1 file"
            );
            *v = Arc::new(View {
                mem: v.mem.clone(),
                imm: v.imm.clone(),
                l0: v.l0.iter().filter(|x| !ids.contains(&x.meta.id)).cloned().collect(),
                l1,
                rdels: v.rdels.clone(),
            });
        }
        self.linked_bottom.store(true, Ordering::Release);
        LINKED_PLACED.fetch_add(moving.len() as u64, Ordering::Relaxed);
        tracing::debug!(dir = %self.dir.display(), runs = moving.len(), "placed linked runs in L1");
        Ok(())
    }

    /// Whether `files[i]`, a commit's linked run, can go to L1 as it is: meeting the store's compression
    /// policy, not much bigger than compaction's files, and no other source of `view` nor other file
    /// of the commit holds a key in its range (so every older version of its keys, none,
    /// is below it, and a key's versions in L1 stay in one file). Under the commit lock and
    /// `bg`.
    fn alone_at_bottom(&self, view: &View, files: &[Arc<SstReader>], i: usize) -> Result<bool> {
        let f = &files[i];
        if f.meta.commit_ts.is_none() || f.meta.size > 2 * self.opts.target_file_bytes || (self.opts.compress && !f.first_block_compressed()?) {
            return Ok(false);
        }
        let (lo, hi) = (user_key(&f.meta.first_key), user_key(&f.meta.last_key));
        let meets = |s: &SstReader| user_key(&s.meta.last_key) >= lo && user_key(&s.meta.first_key) <= hi;
        let frozen = view.imm.iter().filter_map(|x| match x {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        });
        if files.iter().enumerate().any(|(j, g)| j != i && meets(g))
            || frozen.chain(&view.l0).chain(&view.l1).any(|s| s.meta.id != f.meta.id && meets(s))
        {
            return Ok(false);
        }
        Ok(!view.memtables().any(|m| {
            m.map
                .range::<Version, _>((Bound::Included(Version::of(&order::probe(lo))), Bound::Unbounded))
                .next()
                .is_some_and(|e| user_key(e.key()) <= hi)
        }))
    }

    /// A transaction's spilled run (`txn::spill`) made a file of its commit at `ts`: moved
    /// into the store's directory under a new id and fsynced (runs aren't), read as
    /// versions at `ts` (`SstMeta::commit_ts`) once the manifest lists it.
    fn link_run(&self, run: &SstReader, ts: u64) -> Result<Arc<SstReader>> {
        durable::sync_path(run.path())?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let path = sst::sst_path(&self.dir, id);
        durable::rename(run.path(), &path)?;
        let mut meta = run.meta.clone();
        meta.id = id;
        sst::set_ts(&mut meta.first_key, ts);
        sst::set_ts(&mut meta.last_key, ts);
        meta.min_ts = ts;
        meta.max_ts = ts;
        meta.commit_ts = Some(ts);
        match SstReader::open(&self.dir, meta, self.opts.cache.clone()) {
            Ok(r) => {
                LINKED_RUNS.fetch_add(1, Ordering::Relaxed);
                Ok(Arc::new(r))
            }
            Err(e) => {
                let _ = durable::remove_file(&path);
                Err(e)
            }
        }
    }

    /// Take the range deletions (`rdel`) among a commit's writes at `ts` into the view
    /// (under the commit lock, before the commit is visible). Whether there were any.
    fn note_rdels<'a>(&self, writes: impl Iterator<Item = (&'a [u8], Option<&'a [u8]>)>, ts: u64) -> bool {
        // (Only commits change the list, and they hold the commit lock.)
        let cur = self.view.with(|v| v.rdels.clone());
        let Some(list) = rdel::noted(&cur, writes, ts) else {
            return false;
        };
        // (The hot ranges' chains know nothing of range deletions: rebuilt when scanned
        // again, once no deletion covers them, `keep_hot`.)
        self.hot.clear();
        let mut v = self.view.write();
        *v = Arc::new(View {
            mem: v.mem.clone(),
            imm: v.imm.clone(),
            l0: v.l0.clone(),
            l1: v.l1.clone(),
            rdels: Arc::new(list),
        });
        true
    }

    /// The range deletions whose markers are stored (`Store::open`): each at its newest
    /// version, which hides everything an older one did from every reader there is now.
    fn load_rdels(&self) -> Result<()> {
        let ts = self.visible_ts();
        let end = keys::prefix_end(rdel::PREFIX);
        let mut list = Vec::new();
        let mut records = self.view().scan(rdel::PREFIX, &end, ts);
        while let Some(e) = records.next() {
            let (k, v) = e?;
            let at = records.decided_ts;
            list.push(rdel::RangeDel {
                start: k[rdel::PREFIX.len()..].to_vec(),
                end: v.to_vec(),
                ts: at,
            });
        }
        if !list.is_empty() {
            let mut v = self.view.write();
            *v = Arc::new(View {
                mem: v.mem.clone(),
                imm: v.imm.clone(),
                l0: v.l0.clone(),
                l1: v.l1.clone(),
                rdels: Arc::new(rdel::RangeDels::new(list)),
            });
        }
        Ok(())
    }

    /// Freeze the memtable and start a new one (with its own WAL file).
    fn rotate(&self) -> Result<()> {
        let mut c = self.commit_for_sync();
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.rotate_locked(&mut c)
    }

    /// `rotate` of memtable `mem`, which a commit found full, unless it was frozen already.
    /// Every commit appended after the memtable filled up finds it full, and calls this after
    /// its fsync, outside the commit lock: a plain `rotate` from each after the first froze the
    /// memtable that took over, holding the few commits made meanwhile. Each such file of a few
    /// entries (and its WAL file, made and synced) counted towards L0's compaction trigger as a
    /// full one: under 8 clients, a compaction every two memtables instead of four.
    /// The commit is made and acknowledged by then: a rotation that fails (a full disk's new
    /// WAL file) fails no commit, and the next commit to find the memtable full tries again.
    /// (It made a durable, visible commit report an error: retried, it was made twice.)
    fn rotate_full(&self, mem: &Arc<Memtable>) {
        // A sibling may have rotated already. Recheck under the lock below.
        if !Arc::ptr_eq(&self.view.load().mem, mem) {
            return;
        }
        let mut c = self.commit_for_sync();
        if self.closed.load(Ordering::Acquire) || !Arc::ptr_eq(&self.view.load().mem, mem) {
            return;
        }
        if let Err(e) = self.rotate_locked(&mut c) {
            warn!(dir = %self.dir.display(), error = %e, "starting a new memtable failed");
        }
    }

    /// `rotate` under the commit lock.
    fn rotate_locked(&self, c: &mut CommitState) -> Result<()> {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        // This sync also covers directory entries belonging to an SST or
        // MANIFEST. After an EIO a later sync can falsely report success.
        // Serialize with publication and distinguish an open error (retryable).
        let new_wal = WalWriter::create_with(&self.dir, seq, self.opts.sync, || {
            let _manifest = self.manifest.lock();
            if self.fenced() {
                return Err(self.closed_error());
            }
            let sync = || {
                #[cfg(test)]
                if self.fail_wal_dir_sync.swap(false, Ordering::Relaxed) {
                    return Err(std::io::Error::from_raw_os_error(libc::EIO));
                }
                durable::sync_dir(&self.dir)
            };
            sync().map_err(|e| {
                self.fence();
                crate::error::Error::from(e).fatal()
            })
        })?;
        fileio::wal_added();
        // The memtable frozen here holds only durable commits (group commits waiting for an
        // fsync of the old file get it now).
        if self.opts.sync {
            if let Err(e) = c.wal.sync() {
                self.fence();
                return Err(e.fatal());
            }
        } else {
            c.wal.flush()?;
        }
        self.made_durable(self.assigned.load(Ordering::Acquire));
        c.wal = new_wal;
        let mut v = self.view.write();
        if v.mem.is_empty() {
            // Nothing to freeze; just switch WAL files.
            let mem = Arc::new(Memtable::new(seq, self.opts.memtable_bytes));
            *v = Arc::new(View {
                mem,
                imm: v.imm.clone(),
                l0: v.l0.clone(),
                l1: v.l1.clone(),
                rdels: v.rdels.clone(),
            });
            return Ok(());
        }
        let mut imm = vec![Frozen::Mem(v.mem.clone())];
        imm.extend(v.imm.iter().cloned());
        *v = Arc::new(View {
            mem: Arc::new(Memtable::new(seq, self.opts.memtable_bytes)),
            imm,
            l0: v.l0.clone(),
            l1: v.l1.clone(),
            rdels: v.rdels.clone(),
        });
        Ok(())
    }

    /// Wait out `set_flush_delay`'s time (none by default); false: the store was closed
    /// meanwhile (its close wrote the memtables).
    fn flush_delayed(&self) -> bool {
        let ms = FLUSH_DELAY_MS.load(Ordering::Relaxed);
        if ms == 0 {
            return true;
        }
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            if self.closed.load(Ordering::Acquire) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        true
    }

    fn schedule_background(self: &Arc<Self>) {
        if !self.opts.background || self.bg_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = self.clone();
        std::thread::Builder::new()
            .name("roll-flush".into())
            .spawn(move || {
                loop {
                    if !this.flush_delayed() {
                        this.bg_running.store(false, Ordering::Release);
                        break;
                    }
                    let r = this
                        .flush_all()
                        .and_then(|_| this.place_linked())
                        .and_then(|_| this.maybe_compact())
                        .and_then(|_| this.collect_ranges());
                    this.bg_running.store(false, Ordering::Release);
                    this.schedule_reclaim();
                    if let Err(e) = r {
                        // (A statement's rewrite still waiting goes with it: on a full disk
                        // its files are the space the next attempt needs.)
                        this.drop_rewrites();
                        warn!(dir = %this.dir.display(), error = %e, "background flush/compaction failed");
                        break;
                    }
                    // (Sources frozen while it ran, which their scheduling left to it.)
                    if this.view.with(|v| v.imm.is_empty())
                        || this.closed.load(Ordering::Acquire)
                        || this.bg_running.swap(true, Ordering::AcqRel)
                    {
                        break;
                    }
                }
            })
            .ok();
    }

    /// Write every frozen memtable to L0, oldest first (an ingested commit's SST, in the
    /// manifest's L0 already, just joins the view's when its turn comes).
    pub fn flush_all(&self) -> Result<()> {
        let _g = self.bg.lock();
        loop {
            if self.fenced() {
                return Err(self.closed_error());
            }
            let oldest = self.view.with(|v| v.imm.last().cloned());
            let Some(frozen) = oldest else { return Ok(()) };
            let mem = match &frozen {
                Frozen::Mem(m) => m.clone(),
                Frozen::Sst(s) => {
                    let mut m = self.manifest.lock();
                    // (Every commit up to it is in SSTs now. The store's manifest changes
                    // once the file's has: `write_manifest` failing leaves both as they were.)
                    let mut next = m.clone();
                    next.flushed_ts = next.flushed_ts.max(s.meta.max_ts);
                    next.last_ts = self.visible_ts();
                    write_manifest(self, &next)?;
                    *m = next;
                    let mut v = self.view.write();
                    let imm: Vec<Frozen> = v
                        .imm
                        .iter()
                        .filter(|x| !matches!(x, Frozen::Sst(y) if Arc::ptr_eq(y, s)))
                        .cloned()
                        .collect();
                    let mut l0 = v.l0.clone();
                    let at = l0.partition_point(|x| x.meta.max_ts > s.meta.max_ts);
                    l0.insert(at, s.clone());
                    *v = Arc::new(View {
                        mem: v.mem.clone(),
                        imm,
                        l0,
                        l1: v.l1.clone(),
                        rdels: v.rdels.clone(),
                    });
                    continue;
                }
            };
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let mut w = self.l0_writer(id, true)?;
            let mut discarded = self.discard.filter();
            for e in mem.map.iter() {
                if !discarded.drops(user_key(e.key())) {
                    w.add(e.key(), e.value().as_deref())?;
                }
            }
            // (Every entry discarded: no file.)
            let reader = if w.entries() > 0 {
                let meta = w.finish()?;
                match SstReader::open(&self.dir, meta, self.opts.cache.clone()) {
                    Ok(r) => Some(Arc::new(r)),
                    Err(e) => {
                        let _ = durable::remove_file(&sst::sst_path(&self.dir, id));
                        return Err(e);
                    }
                }
            } else {
                w.abandon();
                None
            };
            let flushed_ts = mem.max_ts.load(Ordering::Relaxed);
            {
                let mut m = self.manifest.lock();
                // (The store's manifest changes once the file's has. Changed first, a write
                // that failed, a full disk's, left it naming a file the view doesn't have:
                // the next flush wrote the memtable again, to a second file, and the first
                // stayed in the manifest, out of every compaction. Opened again, the store
                // read it as an L0 file: the versions compactions had dropped since, deleted
                // rows among them, were back.)
                let mut next = m.clone();
                if let Some(r) = &reader {
                    let at = l0_place(&next.l0, &r.meta);
                    next.l0.insert(at, r.meta.clone());
                }
                next.flushed_ts = next.flushed_ts.max(flushed_ts);
                next.last_ts = self.visible_ts();
                next.next_id = self.next_id.load(Ordering::Relaxed);
                if let Err(u) = write_manifest(self, &next) {
                    if let (Some(r), true) = (&reader, u.old) {
                        r.mark_obsolete();
                    }
                    return Err(u.error);
                }
                *m = next;
                let mut v = self.view.write();
                let imm: Vec<Frozen> = v
                    .imm
                    .iter()
                    .filter(|x| !matches!(x, Frozen::Mem(y) if Arc::ptr_eq(y, &mem)))
                    .cloned()
                    .collect();
                let mut l0 = v.l0.clone();
                if let Some(reader) = reader {
                    let at = l0.partition_point(|x| x.meta.max_ts > reader.meta.max_ts);
                    l0.insert(at, reader);
                }
                *v = Arc::new(View {
                    mem: v.mem.clone(),
                    imm,
                    l0,
                    l1: v.l1.clone(),
                    rdels: v.rdels.clone(),
                });
            }
            if durable::remove_file(&wal::wal_path(&self.dir, mem.wal_seq)).is_ok() {
                fileio::wal_removed();
            }
            debug!(dir = %self.dir.display(), id, "flushed memtable");
        }
    }

    /// From now on nobody reads [start, end) (the range of `start` only grows): flushes and
    /// compactions leave its entries out (`discard`).
    pub fn discard(&self, start: &[u8], end: Vec<u8>) {
        self.discard.raise(start, end);
    }

    /// The discarded ranges and the files (L0, L1), for tests.
    #[cfg(test)]
    pub(crate) fn discarded(&self) -> (Vec<(Vec<u8>, Vec<u8>)>, usize, usize) {
        let v = self.view();
        (self.discard.ranges(), v.l0.len(), v.l1.len())
    }

    /// Freeze the memtable and write it, with every frozen one, to L0 (benches and tests
    /// that want the data in files).
    pub fn flush_memtables(&self) -> Result<()> {
        self.rotate()?;
        self.flush_all()
    }

    /// Merge L0 into L1 once L0 has enough files or deletions (`deletions_due`), dropping
    /// versions no snapshot can see; or when L0 holds only small files whose keys are in small
    /// L1 files, for little (`small_bytes`).
    pub fn maybe_compact(&self) -> Result<()> {
        // A statement's rewrite of its table (`rewrite`) goes in first, in the place of the
        // files its deletions' compaction would merge: after the same wait for its commit's
        // own snapshot, its rows written here (where the compaction would have written
        // them), and whether or not a compaction is due.
        if self.rewrites_wait() {
            let (newest, before) = self.view.with(|v| {
                let newest = v.l0.iter().map(|s| s.meta.max_ts).max().unwrap_or(0);
                (newest, v.l0.iter().map(|s| s.meta.max_ts).filter(|&t| t < newest).max().unwrap_or(0))
            });
            self.wait_unpinned(newest, before);
            self.settle_rewrites();
            let _g = self.bg.lock();
            if !self.closed.load(Ordering::Acquire) {
                self.install_rewrites()?;
            }
        }
        let (n, bytes, newest, before) = self.view.with(|v| {
            let newest = v.l0.iter().map(|s| s.meta.max_ts).max().unwrap_or(0);
            let before = v.l0.iter().map(|s| s.meta.max_ts).filter(|&t| t < newest).max().unwrap_or(0);
            (v.l0.len(), self.l0_counted(&v.l0), newest, before)
        });
        let due = self.view.with(|v| deletions_due(&v.l0, &v.l1));
        // (L0 merged one file before the trigger: a read then meets no more L0 files on
        // average than between compactions into L1, the merged file among them.)
        if !due && n >= 2 && n + 1 >= self.opts.l0_compaction_trigger {
            self.wait_unpinned(newest, before);
            if self.merge_l0()? {
                return Ok(());
            }
        }
        if n >= self.opts.l0_compaction_trigger || due {
            self.wait_unpinned(newest, before);
            return self.compact();
        }
        // (After a commit's run went to L1 as it was, an index build's or a load's, the small
        // files beside it go whatever L1 files they meet, as the compaction of the run's L0
        // files took them before: one left spanning a table and its index costs every point
        // read of them a seek in it. Once every frozen memtable, the commit's own, is in L0.)
        let settled = self.view.with(|v| v.imm.is_empty());
        let linked = settled && self.linked_bottom.swap(false, Ordering::AcqRel);
        if n > 0 && bytes <= self.small_bytes() {
            return self.compact_within((!linked).then(|| self.small_bytes()));
        }
        Ok(())
    }

    /// Bytes of L0 files, and of the L1 files their keys are in, that `maybe_compact` merges
    /// below the trigger: the few writes every bulk commit leaves in L0 (the memtable it freezes,
    /// a load's last rows) go to L1 at once, as an index build's compaction took them before
    /// its entries went to L1 as they are: L0 files left lying cost every point read a seek.
    fn small_bytes(&self) -> u64 {
        self.opts.target_file_bytes / 64
    }

    /// Wait a little (`PIN_WAIT`) for every snapshot to see commit `ts`, the newest L0 holds,
    /// while only snapshots taken since `before` (the commit before it in L0) hold it back: a
    /// compaction started while the committing statement's own snapshot is still pinned keeps
    /// every version the commit replaced (a bulk UPDATE's or DELETE's: the whole table again),
    /// and nothing compacts them later until L0 fills up again. (An older snapshot, a long
    /// transaction's, isn't waited for.)
    fn wait_unpinned(&self, ts: u64, before: u64) {
        let start = std::time::Instant::now();
        while start.elapsed() < PIN_WAIT && !self.closed.load(Ordering::Acquire) {
            let h = self.gc_horizon();
            if h >= ts || h < before {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// The L1 files a compaction of `l0` merges (`compact_within`): those whose range holds a
    /// user key of an L0 file's, with where they are in `l1` (from, to) and the files of that
    /// range it leaves in place.
    #[allow(clippy::type_complexity)]
    fn l1_inputs(l0: &[Arc<SstReader>], l1: &[Arc<SstReader>]) -> Result<(usize, usize, Vec<Arc<SstReader>>, Vec<Arc<SstReader>>)> {
        // (By user key: a user key's versions are all in one L1 file.)
        let lo = l0.iter().map(|s| user_key(&s.meta.first_key)).min().unwrap_or_default();
        let hi = l0.iter().map(|s| user_key(&s.meta.last_key)).max().unwrap_or_default();
        let first = l1.partition_point(|s| user_key(&s.meta.last_key) < lo);
        let last = l1.partition_point(|s| user_key(&s.meta.first_key) <= hi).max(first);
        // (An L0 file whose range spans many tables' files, a few catalog writes or size
        // estimates, has keys in few of them: only those it has keys in are merged.)
        let mut inputs = Vec::new();
        let mut kept = Vec::new();
        for s in &l1[first..last] {
            let (a, b) = (user_key(&s.meta.first_key), user_key(&s.meta.last_key));
            let mut has = false;
            for l in l0 {
                if l.has_user_key_in(a, b)? {
                    has = true;
                    break;
                }
            }
            if has { inputs.push(s.clone()) } else { kept.push(s.clone()) }
        }
        Ok((first, last, inputs, kept))
    }

    /// One file before the L0 trigger, L0's files merged into one L0 file instead of into L1,
    /// when the L1 files they would be merged with are big beside them (`L0_MERGE_RATIO`): a big table's
    /// random UPDATEs meet a share of its file's blocks that grows slower than their number
    /// (an UPDATE meets a block of ~70 rows), so every block written again in an L1
    /// compaction serves more of them when L1 compactions come less often, while merging L0
    /// costs its own bytes only (and drops the versions no snapshot reads of the rows updated
    /// again: a small hot table's). Merged one file early, reads meet no more L0 files on
    /// average than between compactions (a scan positions each). Only of flushed memtables (no ingested commit, no linked run: one range of
    /// commit timestamps, all flushed, which the output holds as one), without range
    /// deletions pending (they are applied by compaction). Returns whether it merged.
    fn merge_l0(&self) -> Result<bool> {
        let _g = self.bg.lock();
        if self.closed.load(Ordering::Acquire) || !self.opts.l0_merge {
            return Ok(false);
        }
        let view = self.view();
        let inputs = view.l0.clone();
        if inputs.len() < 2 || !view.rdels.is_empty() {
            return Ok(false);
        }
        let flushed = self.manifest.lock().flushed_ts;
        if inputs.iter().any(|s| s.meta.overlap || s.meta.commit_ts.is_some() || s.meta.max_ts > flushed) {
            return Ok(false);
        }
        let l0_bytes = self.l0_counted(&inputs);
        let target = self.opts.target_file_bytes;
        if l0_bytes >= target / 2 {
            return Ok(false);
        }
        let (_, _, l1, _) = Self::l1_inputs(&inputs, &view.l1)?;
        let l1_bytes: u64 = l1.iter().map(|s| s.meta.size).sum();
        if l1_bytes < target / 8 || l0_bytes.saturating_mul(L0_MERGE_RATIO) >= l1_bytes {
            return Ok(false);
        }
        let horizon = self.gc_horizon();
        let mut discarded = self.discard.filter();
        let sources: Vec<Cursor> = inputs.iter().map(|s| Cursor::level_uncached(vec![s.clone()])).collect();
        let mut merge = Merge::new(sources, Vec::new());
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        // (A writer that goes without `finish`, on any error below, takes its file along.)
        let mut w = self.l0_writer(id, true)?;
        let (mut cur, mut started, mut kept_old) = (Vec::new(), false, false);
        while let Some(i) = merge.min()? {
            let (k, v) = merge.sources[i].head().expect("a head entry");
            let (uk, ts) = (user_key(k), key_ts(k));
            if !started || !sst::short_eq(&cur, uk) {
                started = true;
                cur.clear();
                cur.extend_from_slice(uk);
                kept_old = false;
            }
            // (A key's versions newest first: the first at or before the horizon is kept, a
            // deletion too, as it deletes what L1 holds; the older ones no snapshot reads.)
            let old = ts <= horizon && std::mem::replace(&mut kept_old, true);
            if !old && !discarded.drops(uk) {
                w.add(k, v)?;
            }
            merge.sources[i].advance();
        }
        // (A failure from here on, a full disk's, leaves L0 as it was: the file made goes
        // again while no manifest names it, and the inputs stay, as a flush's and a
        // compaction's do.)
        let reader = if w.entries() > 0 {
            let meta = w.finish()?;
            match SstReader::open(&self.dir, meta, self.opts.cache.clone()) {
                Ok(r) => Some(Arc::new(r)),
                Err(e) => {
                    let _ = durable::remove_file(&sst::sst_path(&self.dir, id));
                    return Err(e);
                }
            }
        } else {
            w.abandon();
            None
        };
        let ids: std::collections::HashSet<u64> = inputs.iter().map(|s| s.meta.id).collect();
        {
            let mut m = self.manifest.lock();
            // (The store's manifest changes once the file's has, as a flush's: `flush_all`.)
            let mut next = m.clone();
            next.l0.retain(|s| !ids.contains(&s.id));
            if let Some(r) = &reader {
                let at = l0_place(&next.l0, &r.meta);
                next.l0.insert(at, r.meta.clone());
            }
            next.next_id = self.next_id.load(Ordering::Relaxed);
            if let Err(u) = write_manifest(self, &next) {
                // (The old manifest for certain: the merged file goes. Else it may be the
                // new one a power cut leaves: its file stays, and the inputs do.)
                if let (Some(r), true) = (&reader, u.old) {
                    r.mark_obsolete();
                }
                return Err(u.error);
            }
            *m = next;
            let mut v = self.view.write();
            let mut l0: Vec<_> = v.l0.iter().filter(|s| !ids.contains(&s.meta.id)).cloned().collect();
            if let Some(r) = &reader {
                let at = l0.partition_point(|x| x.meta.max_ts > r.meta.max_ts);
                l0.insert(at, r.clone());
            }
            *v = Arc::new(View { mem: v.mem.clone(), imm: v.imm.clone(), l0, l1: v.l1.clone(), rdels: v.rdels.clone() });
        }
        for s in &inputs {
            s.mark_obsolete();
        }
        info!(dir = %self.dir.display(), files = inputs.len(), l0_bytes, l0_file_bytes = inputs.iter().map(|s| s.meta.size).sum::<u64>(), l1_bytes, "merged L0");
        Ok(true)
    }

    /// Merge L0 into L1: every L0 file with the L1 files whose range holds a user key of one
    /// of theirs (the others stay as they are, also within an L0 file's range: a new index's
    /// entries and a catalog change don't rewrite the table loaded between them, nor drop its
    /// cached blocks; the outputs end before each such file, so L1's files still don't overlap).
    pub fn compact(&self) -> Result<()> {
        self.compact_within(None)
    }

    /// `compact`, unless the L1 files it would merge hold more than `max_l1` bytes.
    fn compact_within(&self, max_l1: Option<u64>) -> Result<()> {
        let g = self.bg.lock();
        // A closed store's files may belong to a store opened after it (`close` waits for a
        // compaction that already runs: it takes `bg` too).
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        // (A statement's rewrite of its table first: its base files and deletions are then
        // no inputs.)
        self.install_rewrites()?;
        let view = self.view();
        if view.l0.is_empty() {
            return Ok(());
        }
        let inputs_l0 = view.l0.clone();
        let (first, last, mut inputs_l1, mut kept) = Self::l1_inputs(&inputs_l0, &view.l1)?;
        if max_l1.is_some_and(|m| inputs_l1.iter().map(|s| s.meta.size).sum::<u64>() > m) {
            return Ok(());
        }
        let horizon = self.gc_horizon();
        // L1 files whose keys L0 only deletes get their dead entries marked instead of being
        // written again (`mark_dead`): they stay in place, as the files kept do.
        let mut marked: Vec<(Arc<SstReader>, Arc<SstReader>)> = Vec::new();
        let mut unnamed = Unnamed { dir: &self.dir, files: Vec::new(), sets: Vec::new() };
        if self.opts.format >= 2 {
            let mut rewrite = Vec::with_capacity(inputs_l1.len());
            let n = kept.len();
            for f in inputs_l1 {
                match self.mark_dead(&view, &f, &inputs_l0, horizon)? {
                    Marked::Rewrite => rewrite.push(f),
                    Marked::Same => kept.push(f),
                    Marked::Dead(r) => {
                        unnamed.sets.push(r.clone());
                        kept.push(r.clone());
                        marked.push((f, r));
                    }
                }
            }
            inputs_l1 = rewrite;
            if kept.len() > n {
                kept.sort_by(|a, b| order::cmp(&a.meta.first_key, &b.meta.first_key));
            }
        }
        // (An L0 file of deletions alone, each one no snapshot reads past, that has no key in a
        // file written again nor shares one with an L0 file that isn't such: nothing of it is
        // written, and what it deletes is in files marked. Not read again.)
        let only_deletions = |l: &SstReader| l.meta.entries > 0 && l.meta.deletes == l.meta.entries && l.meta.max_ts <= horizon;
        let mut merged_l0 = Vec::with_capacity(inputs_l0.len());
        for l in &inputs_l0 {
            let mut gone = only_deletions(l);
            let (lo, hi) = (user_key(&l.meta.first_key), user_key(&l.meta.last_key));
            for f in &inputs_l1 {
                if !gone {
                    break;
                }
                gone = !l.has_user_key_in(user_key(&f.meta.first_key), user_key(&f.meta.last_key))?;
            }
            for o in &inputs_l0 {
                if !gone {
                    break;
                }
                gone = only_deletions(o) || !o.has_user_key_in(lo, hi)?;
            }
            if !gone {
                merged_l0.push(l.clone());
            }
        }
        // (An L0 file of deletions alone that is merged is read only from the first to the last
        // user key of the files written again and the other L0 files merged: its deletions
        // outside are dropped (L1 is the bottom level and no snapshot reads past them) and
        // delete nothing merged. A bulk DELETE's run holds its index entries' deletions after
        // the table's rows, for index files marked: each was read and dropped.)
        let reach = inputs_l1
            .iter()
            .chain(merged_l0.iter().filter(|l| !only_deletions(l)))
            .map(|f| (user_key(&f.meta.first_key), user_key(&f.meta.last_key)))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)));
        let mut sources: Vec<Cursor> = merged_l0
            .iter()
            .map(|s| match reach {
                Some((lo, hi)) if only_deletions(s) => {
                    let mut end = hi.to_vec();
                    end.push(0);
                    let mut c = Cursor::level(vec![s.clone()], lo, &end);
                    if let Cursor::Level { fill, .. } = &mut c {
                        *fill = false;
                    }
                    c
                }
                _ => Cursor::level_uncached(vec![s.clone()]),
            })
            .collect();
        sources.push(Cursor::level_uncached(inputs_l1.clone()));
        let li = sources.len() - 1;
        let mut merge = Merge::new(sources, Vec::new());
        let mut out = Compacted {
            store: self,
            view: &view,
            kept: &kept,
            horizon,
            discarded: self.discard.filter(),
            writer: None,
            outputs: Vec::new(),
            cur_user: Vec::new(),
            started: false,
            kept_old: false,
            part: ([0u8; 8], 0),
            next_kept: 0,
            copied: 0,
        };
        let mut copies = Copies::new(self, &view, &inputs_l1);
        loop {
            if copies.any {
                out.copy_blocks(&mut merge, li, &mut copies)?;
            }
            let Some(i) = merge.min()? else { break };
            // (The L1 input file the L1 source is in: its keys are in its filter.)
            let l1_file = merge.sources[li].file_id();
            // (Interleaved files, an UPDATE's versions over the table, a block at a time.)
            if merge.rank.len() > 1
                && merge
                    .with_zip(|srcs, bound, picked| {
                        let l1 = (picked.last() == Some(&li)).then_some(srcs.len() - 1);
                        sst::zip_entries(srcs, bound, &mut |k, v, s| out.entry(k, v, if l1 == Some(s) { l1_file } else { None }))
                    })
                    .transpose()?
                    == Some(true)
            {
                merge.cur = None;
                continue;
            }
            let (k, v) = merge.sources[i].head().expect("a head entry");
            out.entry(k, v, if i == li { l1_file } else { None })?;
            merge.sources[i].advance();
        }
        if let Some(w) = out.writer.take() {
            if w.entries() > 0 {
                out.outputs.push(w.finish()?);
            } else {
                w.abandon();
            }
        }
        let (outputs, copied) = (std::mem::take(&mut out.outputs), out.copied);
        unnamed.files = outputs.iter().map(|m| m.id).collect();
        drop(out);
        self.copied_blocks.fetch_add(copied as u64, Ordering::Relaxed);
        let mut readers = outputs
            .iter()
            .map(|m| SstReader::open(&self.dir, m.clone(), self.opts.cache.clone()).map(Arc::new))
            .collect::<Result<Vec<_>>>()?;
        let written = readers.clone();
        // (In key order with the files left in place between them.)
        readers.extend(kept);
        readers.sort_by(|a, b| order::cmp(&a.meta.first_key, &b.meta.first_key));
        {
            let mut m = self.manifest.lock();
            let input_ids: std::collections::HashSet<u64> = inputs_l0
                .iter()
                .chain(inputs_l1.iter())
                .map(|s| s.meta.id)
                .collect();
            // (The store's manifest changes once the file's has, as a flush's: `flush_all`.)
            let mut next = m.clone();
            next.l0.retain(|s| !input_ids.contains(&s.id));
            let mut l1: Vec<Arc<SstReader>> = view.l1[..first].to_vec();
            l1.extend(readers);
            l1.extend(view.l1[last..].iter().cloned());
            // (Only compaction changes L1, under `bg`: the view's is the manifest's.)
            next.l1 = l1.iter().map(|s| s.meta.clone()).collect();
            next.next_id = self.next_id.load(Ordering::Relaxed);
            if let Err(u) = write_manifest(self, &next) {
                // (In place after all, if not for certain to stay: its files stay.)
                if !u.old {
                    unnamed.named();
                }
                return Err(u.error);
            }
            *m = next;
            unnamed.named();
            let mut v = self.view.write();
            let l0: Vec<_> =
                v.l0.iter()
                    .filter(|s| !input_ids.contains(&s.meta.id))
                    .cloned()
                    .collect();
            *v = Arc::new(View {
                mem: v.mem.clone(),
                imm: v.imm.clone(),
                l0,
                l1,
                rdels: v.rdels.clone(),
            });
        }
        for s in inputs_l0.iter().chain(inputs_l1.iter()) {
            s.mark_obsolete();
        }
        for (old, _) in &marked {
            old.mark_dead_obsolete();
        }
        info!(dir = %self.dir.display(), files = outputs.len(), marked = marked.len(), copied, "compacted");
        drop(g);
        let gone: Vec<_> = inputs_l0.iter().chain(&inputs_l1).cloned().collect();
        // (The merge stands: a block that can't be read fails who reads it.)
        if let Err(e) = self.keep_cached(&gone, &written) {
            warn!(dir = %self.dir.display(), error = %e.message, "a merge's blocks not cached");
        }
        Ok(())
    }

    /// Files `written` in the stead of `gone` (by first key, their ranges apart): the cache gets
    /// the blocks holding what it had of those. Their readers read them again soon (a table
    /// updated and then scanned: its blocks were read, decompressed, once more). In the old
    /// blocks' room, none pushed out for them; what nobody had read isn't read here.
    fn keep_cached(&self, gone: &[Arc<SstReader>], written: &[Arc<SstReader>]) -> Result<()> {
        let mut want: BTreeMap<(usize, usize), bool> = BTreeMap::new();
        for f in gone {
            for (before, last, referenced) in f.uncache() {
                // (Every new block with keys in the old one's range.)
                let first = before.unwrap_or(&f.meta.first_key);
                let mut i = written.partition_point(|w| order::cmp(&w.meta.last_key, first).is_lt());
                while let Some(w) = written.get(i).filter(|w| order::cmp(&w.meta.first_key, last).is_le()) {
                    let mut b = w.find_block(first);
                    if before.is_some() && b < w.block_count() && order::cmp(w.block_last_key(b), first).is_eq() {
                        b += 1;
                    }
                    while b < w.block_count() {
                        *want.entry((i, b)).or_default() |= referenced;
                        if order::cmp(w.block_last_key(b), last).is_ge() {
                            break;
                        }
                        b += 1;
                    }
                    i += 1;
                }
            }
        }
        for ((i, b), referenced) in want {
            // (Replaced meanwhile, or the store closing: for nobody.)
            if self.closing.load(Ordering::Acquire) || written[i].is_obsolete() {
                continue;
            }
            written[i].cache_block(b, referenced)?;
        }
        Ok(())
    }

    /// L1 file `f` read with its entries that L0's deletions (`l0`) and versions they make
    /// unreadable marked dead (`sst::DeadSet`), when every entry of `l0` in its range is a
    /// deletion at or before `horizon` (which a compaction drops), no range deletion or
    /// discarded range meets it, and its dead entries stay under half of it; else it is
    /// written again as before. An entry is marked dead as the compaction would drop
    /// it: a key's versions newest first, the first at or before `horizon` kept (unless a
    /// deletion), every older one dropped. Only the blocks holding a deleted key are read.
    fn mark_dead(&self, view: &View, f: &Arc<SstReader>, l0: &[Arc<SstReader>], horizon: u64) -> Result<Marked> {
        let (lo, hi) = (user_key(&f.meta.first_key), user_key(&f.meta.last_key));
        // (A small file is written again: its blocks are read whole by every scan anyway. A
        // file of format 1 or a linked run is marked as one of format 2: a set names a block's
        // entries as the file holds them.)
        if f.meta.size < self.opts.target_file_bytes / 256 || f.legacy_order() || l0.iter().any(|l| l.meta.overlap || l.legacy_order()) {
            return Ok(Marked::Rewrite);
        }
        let mut end = hi.to_vec();
        end.push(0);
        if view.rdels.iter().any(|r| r.overlaps(lo, &end))
            || self.discard.ranges().iter().any(|(s, e)| s.as_slice() < end.as_slice() && (e.is_empty() || lo < e.as_slice()))
        {
            return Ok(Marked::Rewrite);
        }
        // (A few files of deletions alone, each one no snapshot reads past: a bulk DELETE's
        // runs of the table's rows or of one index's entries. Read as they lie, `mark_runs`.)
        let runs: Vec<&Arc<SstReader>> = l0.iter().filter(|l| l.overlaps(lo, &end)).collect();
        if !runs.is_empty() && runs.len() <= MARK_RUNS && runs.iter().all(|l| l.meta.entries > 0 && l.meta.deletes == l.meta.entries && l.meta.max_ts <= horizon && l.dead().is_none()) {
            return self.mark_runs(f, &runs, lo, &end, horizon);
        }
        self.mark_merged(f, l0, lo, &end, horizon)
    }

    /// `mark_dead` by a merge of whatever L0 holds in `f`'s range, [lo, end).
    fn mark_merged(&self, f: &Arc<SstReader>, l0: &[Arc<SstReader>], lo: &[u8], end: &[u8], horizon: u64) -> Result<Marked> {
        let sources: Vec<Cursor> = l0
            .iter()
            .filter(|l| l.overlaps(lo, end))
            .map(|l| {
                let mut c = Cursor::level(vec![l.clone()], lo, end);
                if let Cursor::Level { fill, .. } = &mut c {
                    *fill = false;
                }
                c
            })
            .collect();
        let mut merge = Merge::new(sources, end.to_vec());
        let mut dead = f.dead().cloned().unwrap_or_default();
        let before = dead.count();
        // (The block of `f` read last, and the place in it.)
        let mut cur: Option<(usize, CachedBlock)> = None;
        let mut pos = sst::BlockPos::default();
        let mut uk: Vec<u8> = Vec::new();
        while let Some(i) = merge.min()? {
            let (k, v) = merge.sources[i].head().expect("a head entry");
            let deletion_ts = key_ts(k);
            if v.is_some() || deletion_ts > horizon {
                return Ok(Marked::Rewrite);
            }
            if sst::short_eq(user_key(k), &uk) {
                // (An older deletion of the key marked already.)
                merge.sources[i].advance();
                continue;
            }
            uk.clear();
            uk.extend_from_slice(user_key(k));
            merge.sources[i].advance();
            // The key's versions in `f`, from its first: in the block read last when its last
            // key isn't below (the keys come in order, and the key before was in it or before
            // it), else where the block index says.
            let mut b = match &cur {
                Some((cb, _)) if user_key(f.block_last_key(*cb)) >= uk.as_slice() => *cb,
                _ => f.user_block(&uk),
            };
            if b >= f.block_count() {
                continue;
            }
            match &cur {
                Some((cb, blk)) if *cb == b => blk.seek_on(&uk, &mut pos),
                _ => {
                    let blk = f.whole_block(b)?;
                    blk.seek(&uk, &mut pos);
                    cur = Some((b, blk));
                }
            }
            let (mut kept_old, mut deletion_seen) = (false, false);
            loop {
                let blk = &cur.as_ref().expect("a block").1;
                if pos.index() >= blk.len() {
                    b += 1;
                    if b >= f.block_count() {
                        break;
                    }
                    let blk = f.whole_block(b)?;
                    blk.at(0, &mut pos);
                    cur = Some((b, blk));
                    continue;
                }
                if !sst::short_eq(user_key(pos.key()), &uk) {
                    break;
                }
                let (vts, tomb) = (key_ts(pos.key()), !blk.has_value(&pos));
                if !dead.is_dead(b, pos.index()) {
                    // (The deletion, at or before `horizon`, sorts before the versions it
                    // isn't newer than: from it on, a version below `horizon` is dropped.)
                    if !deletion_seen && deletion_ts >= vts {
                        deletion_seen = true;
                        kept_old = true;
                    }
                    if vts <= horizon {
                        if kept_old || tomb {
                            dead.add(b, pos.index());
                        }
                        kept_old = true;
                    }
                }
                blk.step(&mut pos);
            }
        }
        if dead.count() == before {
            return Ok(Marked::Same);
        }
        if dead.count() * 2 > f.meta.entries {
            return Ok(Marked::Rewrite);
        }
        Ok(Marked::Dead(Arc::new(f.with_dead(&self.dir, &dead, f.meta.dv.map_or(1, |g| g + 1))?)))
    }

    /// `mark_dead` of `f` by `runs`, the L0 files with keys in its range, [lo, end), when
    /// each holds deletions alone that no snapshot reads past (`mark_dead` checked): the
    /// entries `mark_merged` marks, found for less. The runs' keys are read from their
    /// blocks as they lie (`RunKeys`: no cursor over sources, no heap of them; the smallest
    /// of a few heads), and `f`'s entries are passed by their keys alone (`Block::step_key`:
    /// an index entry's derived value isn't made for each one passed). A bulk DELETE's
    /// commit leaves such runs, one or two a table or index, and its compaction marks the
    /// index files entry by entry: half a million of them for a quarter of a million rows.
    fn mark_runs(&self, f: &Arc<SstReader>, runs: &[&Arc<SstReader>], lo: &[u8], end: &[u8], horizon: u64) -> Result<Marked> {
        let mut heads = runs.iter().map(|r| RunKeys::new(r, lo)).collect::<Result<Vec<_>>>()?;
        let mut dead = f.dead().cloned().unwrap_or_default();
        let before = dead.count();
        // (The block of `f` read last, and the place in it.)
        let mut cur: Option<(usize, CachedBlock)> = None;
        let mut pos = sst::BlockPos::default();
        let mut uk: Vec<u8> = Vec::new();
        loop {
            // The smallest key the runs have next (a key's newer deletion first).
            let mut min: Option<usize> = None;
            for (i, h) in heads.iter().enumerate() {
                if let Some(k) = h.key()
                    && sst::short_cmp(user_key(k), end).is_lt()
                    && min.is_none_or(|m| heads[m].key().is_some_and(|x| order::cmp(k, x).is_lt()))
                {
                    min = Some(i);
                }
            }
            let Some(i) = min else { break };
            let k = heads[i].key().expect("a key");
            let deletion_ts = key_ts(k);
            if sst::short_eq(user_key(k), &uk) {
                // (An older deletion of the key marked already.)
                heads[i].advance()?;
                continue;
            }
            uk.clear();
            uk.extend_from_slice(user_key(k));
            heads[i].advance()?;
            // The key's versions in `f`, from its first: on from the place in the block read
            // last when its last key isn't below (the keys come in order: every entry before
            // the place is below the key), else where the block index says.
            let mut b = match &cur {
                Some((cb, _)) if user_key(f.block_last_key(*cb)) >= uk.as_slice() => *cb,
                _ => f.user_block(&uk),
            };
            if b >= f.block_count() {
                continue;
            }
            match &cur {
                Some((cb, blk)) if *cb == b => blk.seek_on(&uk, &mut pos),
                _ => {
                    let blk = f.whole_block(b)?;
                    blk.seek(&uk, &mut pos);
                    cur = Some((b, blk));
                }
            }
            let (mut kept_old, mut deletion_seen) = (false, false);
            loop {
                let blk = &cur.as_ref().expect("a block").1;
                if pos.index() >= blk.len() {
                    b += 1;
                    if b >= f.block_count() {
                        break;
                    }
                    let blk = f.whole_block(b)?;
                    blk.at(0, &mut pos);
                    cur = Some((b, blk));
                    continue;
                }
                if !sst::short_eq(user_key(pos.key()), &uk) {
                    break;
                }
                let (vts, tomb) = (key_ts(pos.key()), !blk.has_value(&pos));
                if !dead.is_dead(b, pos.index()) {
                    // (As `mark_merged`.)
                    if !deletion_seen && deletion_ts >= vts {
                        deletion_seen = true;
                        kept_old = true;
                    }
                    if vts <= horizon {
                        if kept_old || tomb {
                            dead.add(b, pos.index());
                        }
                        kept_old = true;
                    }
                }
                blk.step_key(&mut pos);
            }
        }
        if dead.count() == before {
            return Ok(Marked::Same);
        }
        if dead.count() * 2 > f.meta.entries {
            return Ok(Marked::Rewrite);
        }
        Ok(Marked::Dead(Arc::new(f.with_dead(&self.dir, &dead, f.meta.dv.map_or(1, |g| g + 1))?)))
    }

    /// Write again the L1 files whose range meets [start, end) (an empty `end`: unbounded)
    /// that have dead entries (`mark_dead`) making up at least `RECLAIM_DEAD` of them: what a
    /// compaction would have written of them, so their dead entries' space is returned (on
    /// pressure or when idle, `schedule_reclaim`). One file at a time, each written outside `bg` (`reclaim_one`).
    /// Returns how many were written again.
    pub fn reclaim_dead(&self, start: &[u8], end: &[u8]) -> Result<usize> {
        let mut tried = std::collections::HashSet::new();
        let mut n = 0;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(n);
            }
            let next = self.view().l1.iter().find(|s| reclaimable(s) && s.overlaps(start, end) && tried.insert(s.meta.id)).cloned();
            let Some(f) = next else { return Ok(n) };
            n += self.reclaim_one(&f, None)? as usize;
        }
    }

    /// L1 file `f` (marked) written again without its dead entries, then put in its place
    /// unless a compaction replaced it meanwhile (marked it again or merged it: the new file
    /// is dropped). Written without holding `bg`, so flushes and compactions don't wait for
    /// it (the reclaim thread runs at the lowest priority); only the swap holds it. `stop`
    /// (the reclaim thread's: a client statement started) abandons it as closing does.
    fn reclaim_one(&self, f: &Arc<SstReader>, stop: Option<&dyn Fn() -> bool>) -> Result<bool> {
        let _r = self.reclaim.lock();
        if self.closing.load(Ordering::Acquire) {
            return Ok(false);
        }
        let mut merge = Merge::new(vec![Cursor::level_uncached(vec![f.clone()])], Vec::new());
        let mut w = self.sst_writer(self.next_id.fetch_add(1, Ordering::Relaxed), true)?;
        let mut n = 0u32;
        while let Some(i) = merge.min()? {
            n = n.wrapping_add(1);
            if n.is_multiple_of(1024) && (self.closing.load(Ordering::Acquire) || (n.is_multiple_of(8192) && stop.is_some_and(|s| s()))) {
                w.abandon();
                return Ok(false);
            }
            let (k, v) = merge.sources[i].head().expect("a head entry");
            if let Err(e) = w.add(k, v) {
                w.abandon();
                return Err(e);
            }
            merge.sources[i].advance();
        }
        let outputs = match w.entries() {
            0 => {
                w.abandon();
                Vec::new()
            }
            _ => vec![Arc::new(SstReader::open(&self.dir, w.finish()?, self.opts.cache.clone())?)],
        };
        let _bg = self.bg.lock();
        let v = self.view();
        if self.closed.load(Ordering::Acquire) || !v.l1.iter().any(|s| Arc::ptr_eq(s, f)) {
            for o in &outputs {
                o.mark_obsolete();
            }
            return Ok(false);
        }
        let mut m = self.manifest.lock();
        let mut vw = self.view.write();
        let mut l1 = Vec::with_capacity(vw.l1.len() + outputs.len());
        for s in &vw.l1 {
            if Arc::ptr_eq(s, f) {
                l1.extend(outputs.iter().cloned());
            } else {
                l1.push(s.clone());
            }
        }
        let mut next = m.clone();
        next.l1 = l1.iter().map(|s| s.meta.clone()).collect();
        next.next_id = self.next_id.load(Ordering::Relaxed);
        if let Err(u) = write_manifest(self, &next) {
            for o in outputs.iter().filter(|_| u.old) {
                o.mark_obsolete();
            }
            return Err(u.error);
        }
        *m = next;
        *vw = Arc::new(View { mem: vw.mem.clone(), imm: vw.imm.clone(), l0: vw.l0.clone(), l1, rdels: vw.rdels.clone() });
        drop(vw);
        drop(m);
        f.mark_obsolete();
        info!(dir = %self.dir.display(), file = f.meta.id, dead = f.meta.dead, "wrote a marked file again");
        Ok(true)
    }

    /// When L1 has marked files worth writing again (`reclaimable`), a thread (at the lowest
    /// CPU priority, `SCHED_IDLE`: it runs only on CPUs nothing else wants) writes them again
    /// on real pressure or once the store is idle (`opts.reclaim`), never while a client
    /// statement runs: a rewrite a statement's start finds running is abandoned. It writes a
    /// linked run left in L1 again too (`unsettled`), first, at once and to its end. It looks
    /// every `RECLAIM_TICK`, and ends when no such file is left or the store closes. VACUUM
    /// doesn't write them: its dead entries are unreadable already, and their space is taken
    /// back by the next compaction that meets the file (a write into its range) or by this
    /// thread, as PostgreSQL's VACUUM leaves its pages' freed space to later inserts.
    /// A commit's linked run in L1 (`alone_at_bottom` put it there, at the commit or by
    /// `place_linked`) in a store with column blocks (format 5). Its blocks are the run
    /// writer's plain row blocks (`SstWriter::plain_blocks`), and a scan of them costs about
    /// half again what the bottom level's column blocks do (BENCH "A linked run in L1 written
    /// again in the bottom level's form"). The reclaim thread writes it again in that form
    /// (`reclaim_one`: zstd with a dictionary, column blocks, its blocks clean for a later
    /// compaction to copy), as a clean close does (`rewrite_linked_l1_for_close`), off every
    /// statement's path, at the lowest CPU priority, once no commit has come for
    /// `SETTLE_QUIET`, and to its end:
    /// - not while commits come: a load's later statements (its CREATE INDEX builds) then read
    ///   the run's row blocks, cheaper to build from than column blocks, and its rewrite runs
    ///   once after it (at once instead, a TPC-H SF1 load cost +10.9% with the rewrite counted);
    /// - but not waiting for the store to be idle of statements, nor stopping for one: read-only
    ///   queries that follow a load make no commits and read the rewritten file, and a rewrite
    ///   stopped and begun again is the same work twice (the 22 after a COPY load cost 25% more
    ///   that way).
    ///
    /// It doesn't depend on `opts.reclaim` (`never` too): the file's form is the store's own.
    /// In format 4 a run's blocks scan as cheaply as the bottom form's: they stay as they are.
    ///
    /// Only a run that begins with a table's rows (index id 0): column blocks hold rows, and an
    /// index's entries scan as cheaply from the run's blocks, so writing a REINDEX's run again
    /// would be its cost for nothing (REINDEX +17% to +38% with its background work counted).
    fn unsettled(&self, s: &SstReader) -> bool {
        let rows = s.meta.first_key.get(4..8).is_some_and(|id| id == [0u8; 4]);
        self.opts.colblocks && s.meta.commit_ts.is_some() && rows
    }

    fn schedule_reclaim(self: &Arc<Self>) {
        let r = &self.opts.reclaim;
        let never = r.dead_percent == 0 && r.idle == std::time::Duration::MAX;
        let wanted = self.view().l1.iter().any(|s| (!never && reclaimable(s)) || self.unsettled(s));
        if !self.opts.background || !wanted || self.reclaim_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new().name("roll-reclaim".into()).spawn(move || {
            idle_priority();
            let mut seen = (u64::MAX, std::time::Instant::now());
            // (The last commit seen, and when: `unsettled` files wait for `SETTLE_QUIET` of none.)
            let mut committed = (u64::MAX, std::time::Instant::now());
            let mut wait = true;
            loop {
                if wait {
                    std::thread::sleep(RECLAIM_TICK);
                }
                let Some(this) = weak.upgrade() else { return };
                let busy = || this.opts.reclaim.busy.as_ref().is_some_and(|b| b());
                let ts = this.assigned_ts();
                // (A commit or a statement running: not idle from now on.)
                if ts != seen.0 || busy() {
                    seen = (ts, std::time::Instant::now());
                }
                if ts != committed.0 {
                    committed = (ts, std::time::Instant::now());
                }
                let next = {
                    let v = this.view();
                    let (dead, entries) = v.l1.iter().fold((0u64, 0u64), |(d, e), s| (d + s.meta.dead, e + s.meta.entries));
                    let pressure = this.opts.reclaim.dead_percent > 0 && dead * 100 >= entries * this.opts.reclaim.dead_percent as u64;
                    let due = pressure || seen.1.elapsed() >= this.opts.reclaim.idle;
                    let worst = v.l1.iter().filter(|s| !never && reclaimable(s)).max_by_key(|s| s.meta.dead).cloned();
                    let unsettled = v.l1.iter().find(|s| this.unsettled(s)).cloned();
                    // (A file to write, whether now, and whether a statement stops it.)
                    let quiet = committed.1.elapsed() >= SETTLE_QUIET;
                    match (unsettled, worst) {
                        (Some(f), _) if quiet => Some((f, true, false)),
                        (_, Some(f)) if due => Some((f, true, true)),
                        (u, w) => u.or(w).map(|f| (f, false, false)),
                    }
                };
                wait = true;
                let done = match next {
                    _ if this.closed.load(Ordering::Acquire) => true,
                    None => true,
                    Some((_, false, _)) => false,
                    Some((f, true, stops)) => match this.reclaim_one(&f, stops.then_some(&busy as &dyn Fn() -> bool)) {
                        Ok(written) => {
                            // (The next at once, unless a statement stopped this one.)
                            wait = !written;
                            false
                        }
                        Err(e) => {
                            warn!(dir = %this.dir.display(), error = %e, "writing a marked file again failed");
                            true
                        }
                    },
                };
                if done {
                    this.reclaim_running.store(false, Ordering::Release);
                    // (A file marked after the last look schedules it again.)
                    if !this.closed.load(Ordering::Acquire)
                        && this.view().l1.iter().any(|s| (!never && reclaimable(s)) || this.unsettled(s))
                        && !this.reclaim_running.swap(true, Ordering::AcqRel)
                    {
                        continue;
                    }
                    return;
                }
            }
        });
        if spawned.is_err() {
            self.reclaim_running.store(false, Ordering::Release);
        }
    }

    /// Rewrite linked L1 files individually on clean close. Each replacement is
    /// durable before publication; unrelated L1 files and concurrent frozen L0
    /// sources keep their identities. Only one replacement file is added at a time.
    fn rewrite_linked_l1_for_close(&self) -> Result<()> {
        let _bg = self.bg.lock();
        loop {
            let Some(f) = self.view().l1.iter().find(|s| s.meta.commit_ts.is_some()).cloned() else {
                return Ok(());
            };
            let outputs = self.rewrite_without(&f, &[], 0)?;
            let mut m = self.manifest.lock();
            let mut v = self.view.write();
            let mut l1 = Vec::with_capacity(v.l1.len());
            for s in &v.l1 {
                if s.meta.id == f.meta.id {
                    l1.extend(outputs.iter().cloned());
                } else {
                    l1.push(s.clone());
                }
            }
            let mut next = m.clone();
            next.l1 = l1.iter().map(|s| s.meta.clone()).collect();
            next.next_id = self.next_id.load(Ordering::Relaxed);
            write_manifest(self, &next)?;
            *m = next;
            *v = Arc::new(View {
                mem: v.mem.clone(), imm: v.imm.clone(), l0: v.l0.clone(), l1, rdels: v.rdels.clone(),
            });
            f.mark_obsolete();
        }
    }

    /// Flush everything to SSTs and stop accepting commits. After this the store holds no
    /// memory beyond what the caller keeps alive.
    pub fn close(self: &Arc<Self>) -> Result<()> {
        self.closing.store(true, Ordering::Release);
        let _r = self.reclaim.lock();
        // Range deletions still pending are applied first (compacted, collected, their
        // markers retired), and runs linked into commits rewritten (compacted): a build from
        // before them reading the files after a clean shutdown would see deleted rows again,
        // or misread a linked run's versions.
        let linked = |v: &View| v.l0.iter().chain(&v.l1).any(|s| s.meta.commit_ts.is_some()) || v.imm.iter().any(|f| matches!(f, Frozen::Sst(s) if s.meta.commit_ts.is_some()));
        // (And L0 at its compaction trigger: only a memtable filled up runs compaction, so a
        // session of a few writes left its close's file to the next, and every restart added
        // one that nothing merged: 413 after 400 restarts, each in every point read.)
        let l0_full = |v: &View| v.l0.len() + v.imm.len() >= self.opts.l0_compaction_trigger;
        let pending = {
            let v = self.view();
            !v.rdels.is_empty() || linked(&v) || l0_full(&v)
        };
        if !self.closed.load(Ordering::Acquire) && pending {
            self.rotate()?;
            self.flush_all()?;
            self.compact()?;
            self.collect_ranges()?;
            self.rewrite_linked_l1_for_close()?;
        }
        // (Rewrites still waiting: their files go while the directory is this store's, and
        // the threads writing some, which `closing` stops, are waited for.)
        self.drop_rewrites();
        drop(self.rewriting.write());
        {
            // Wait out any in-flight sync before deciding to do the final one.
            let mut c = self.commit_for_sync();
            if self.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            let rotated = self.rotate_locked(&mut c);
            self.closed.store(true, Ordering::Release);
            rotated?;
        }
        self.flush_all()?;
        let mut m = self.manifest.lock();
        m.last_ts = self.visible_ts();
        write_manifest(self, &m)?;
        Ok(())
    }

    /// Whether its background thread is at work (a flush, a compaction, a collection of
    /// deleted ranges), for tests that need the files to stay as they are.
    #[doc(hidden)]
    /// Its statements' rewrites put in place and given up (`rewrite::Counts`).
    pub fn rewrite_counts(&self) -> (u64, u64) {
        self.rewrite_counts.get()
    }

    pub fn background_running(&self) -> bool {
        self.bg_running.load(Ordering::Acquire)
    }

    /// Total bytes in SSTs and memtables (for metering).
    pub fn size_bytes(&self) -> u64 {
        let v = self.view();
        let ingested = v.imm.iter().filter_map(|f| match f {
            Frozen::Sst(s) => Some(s),
            Frozen::Mem(_) => None,
        });
        let sst: u64 = v.l0.iter().chain(v.l1.iter()).chain(ingested).map(|s| s.meta.size).sum();
        let mem: usize = v.memtables().map(|m| m.bytes()).sum();
        sst + mem as u64
    }

    pub fn memory_bytes(&self) -> usize {
        self.view().memtables().map(|m| m.bytes()).sum()
    }
}

// ── merging iteration ──

type RawEntry = (Vec<u8>, Option<Bytes>);

const BATCH: usize = 256;
const MIN_BATCH: usize = 16;

/// The entries a memtable's cursor has read ahead, in key order: the keys' bytes one after
/// another in one buffer, each entry's place among them and its value (`sst::MemEnt`). (A key in
/// an allocation of its own and a queue of them cost a range read more than the newer version
/// they brought: nothing is allocated an entry, and a run reads them where they are,
/// `sst::Sides`.)
#[derive(Default)]
struct MemBuf {
    keys: Vec<u8>,
    ents: Vec<sst::MemEnt>,
    /// The head (`ents.len()`: none; emptied, the buffers start again).
    at: usize,
}

impl MemBuf {
    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.at >= self.ents.len()
    }

    /// The entries from the head on.
    #[inline(always)]
    fn len(&self) -> usize {
        self.ents.len() - self.at
    }

    fn clear(&mut self) {
        self.keys.clear();
        self.ents.clear();
        self.at = 0;
    }

    #[inline(always)]
    fn push(&mut self, key: &[u8], value: Option<Bytes>) {
        let key_at = self.keys.len() as u32;
        self.keys.extend_from_slice(key);
        self.ents.push(sst::MemEnt { key_at, key_len: key.len() as u32, value });
    }

    #[inline(always)]
    fn key(&self, i: usize) -> &[u8] {
        let e = &self.ents[i];
        &self.keys[e.key_at as usize..][..e.key_len as usize]
    }

    #[inline(always)]
    fn front(&self) -> Option<(&[u8], &Option<Bytes>)> {
        (self.at < self.ents.len()).then(|| (self.key(self.at), &self.ents[self.at].value))
    }

    /// The last entry's key.
    fn back_key(&self) -> Option<&[u8]> {
        (!self.is_empty()).then(|| self.key(self.ents.len() - 1))
    }

    /// Past the first `n` entries.
    #[inline(always)]
    fn skip(&mut self, n: usize) {
        self.at += n;
        if self.at >= self.ents.len() {
            self.clear();
        }
    }

    /// The head, owned, and on past it.
    fn take_front(&mut self) -> RawEntry {
        let e = (self.key(self.at).to_vec(), self.ents[self.at].value.take());
        self.skip(1);
        e
    }

    /// The entries from the head on: (key, value).
    fn iter(&self) -> impl Iterator<Item = (&[u8], &Option<Bytes>)> {
        (self.at..self.ents.len()).map(|i| (self.key(i), &self.ents[i].value))
    }
}

/// One ordered source of raw (storage key, value) entries.
enum Cursor {
    Mem {
        mem: Arc<Memtable>,
        buf: MemBuf,
        from: Bound<Vec<u8>>,
        end: Vec<u8>,
        done: bool,
        /// Entries read per batch: a few at first (and after a seek), more as the scan goes
        /// on (a row updated many times has as many versions here, mostly skipped).
        batch: usize,
    },
    Level {
        ssts: Vec<Arc<SstReader>>,
        file: usize,
        block: Option<Arc<sst::Block>>,
        block_idx: usize,
        pos: sst::BlockPos,
        end: Vec<u8>,
        start: Vec<u8>,
        started: bool,
        /// Blocks read from the files go into the block cache (not for compaction).
        fill: bool,
        /// Every key of `block` is below `end` (no comparison per entry).
        whole: bool,
    },
}

/// Keep the same allocation when the next batch resumes at a version
/// or a reseek moves to the start of another user key.
fn reuse_from(from: &mut Bound<Vec<u8>>, key: &[u8]) -> Vec<u8> {
    let mut buf = match std::mem::replace(from, Bound::Unbounded) {
        Bound::Included(k) | Bound::Excluded(k) => k,
        Bound::Unbounded => Vec::new(),
    };
    buf.clear();
    buf.extend_from_slice(key);
    buf
}

impl Cursor {
    fn mem(mem: Arc<Memtable>, start: &[u8], end: &[u8]) -> Cursor {
        Cursor::Mem {
            mem,
            buf: MemBuf::default(),
            from: Bound::Included(order::first(start)),
            end: order::limit(end),
            done: false,
            batch: MIN_BATCH,
        }
    }

    /// Non-overlapping SSTs in key order. Empty start/end = unbounded.
    fn level(ssts: Vec<Arc<SstReader>>, start: &[u8], end: &[u8]) -> Cursor {
        Cursor::Level {
            ssts,
            file: 0,
            block: None,
            block_idx: 0,
            pos: sst::BlockPos::default(),
            end: end.to_vec(),
            start: order::limit(start),
            started: false,
            fill: true,
            whole: false,
        }
    }

    /// The same source over [start, end) instead: a memtable's read again from `start`; a
    /// level's kept in its block when `start` falls in it past its first entry (the next of
    /// ascending lookups), else positioned afresh.
    fn reseek(&mut self, start: &[u8], end: &[u8]) {
        match self {
            Cursor::Mem { buf, from, end: e, done, batch, .. } => {
                buf.clear();
                let mut key = reuse_from(from, start);
                key.extend_from_slice(&[0; 8]);
                *from = Bound::Included(key);
                order::set_limit(e, end);
                *done = false;
                *batch = MIN_BATCH;
            }
            Cursor::Level { ssts, file, block, block_idx, pos, end: e, start: s, started, whole, .. } => {
                e.clear();
                e.extend_from_slice(end);
                // (`start` in the block, past its first entry: the first entry at or past it
                // is here, not in the block before. At the block's first entry the one before
                // could hold it: positioned afresh.)
                if *started
                    && *file < ssts.len()
                    && let Some(b) = block.as_ref()
                    && b.last_key().is_some_and(|k| user_key(k) >= start)
                {
                    b.seek_user(start, pos);
                    if pos.index() > 0 {
                        *whole = end.is_empty() || b.last_key().is_none_or(|k| user_key(k) < end);
                        return;
                    }
                }
                order::set_limit(s, start);
                *started = false;
                *block = None;
                *file = 0;
                *block_idx = 0;
            }
        }
    }

    /// The files a level cursor reads (None: a memtable's).
    fn files(&self) -> Option<&[Arc<SstReader>]> {
        match self {
            Cursor::Level { ssts, .. } => Some(ssts),
            Cursor::Mem { .. } => None,
        }
    }

    /// `level` over every key, its blocks kept out of the cache (compaction's inputs).
    fn level_uncached(ssts: Vec<Arc<SstReader>>) -> Cursor {
        let mut c = Cursor::level(ssts, &[], &[]);
        if let Cursor::Level { fill, .. } = &mut c {
            *fill = false;
        }
        c
    }

    /// A level cursor between blocks (the one before read to its end, or none read yet, over
    /// every key): the file and block it reads next, none of which is read (None: inside a
    /// block, at the end, or a memtable's). (`Compacted::copy_blocks`.)
    fn unread_block(&mut self) -> Option<(usize, usize)> {
        let Cursor::Level { ssts, file, block, block_idx, pos, start, started, .. } = self else {
            return None;
        };
        if !*started {
            if !start.is_empty() {
                return None;
            }
            *started = true;
        }
        if let Some(b) = block {
            if pos.index() < b.len() {
                return None;
            }
            *block = None;
            *block_idx += 1;
        }
        while *file < ssts.len() && *block_idx >= ssts[*file].block_count() {
            *file += 1;
            *block_idx = 0;
        }
        (*file < ssts.len()).then_some((*file, *block_idx))
    }

    /// Past the block `unread_block` named, unread.
    fn skip_block(&mut self) {
        if let Cursor::Level { block: None, block_idx, .. } = self {
            *block_idx += 1;
        }
    }

    /// Position on the next entry (reading a batch or a block when needed); `head` then
    /// shows it.
    fn fill(&mut self) -> Result<()> {
        match self {
            Cursor::Mem {
                mem,
                buf,
                from,
                end,
                done,
                batch,
            } => {
                if buf.is_empty()
                    && !*done
                    && let Bound::Included(k) | Bound::Excluded(k) = &*from
                    && !mem.may_hold_range(user_key(k), user_key(end))
                {
                    // (No key of the range's relation: the skip list isn't read.)
                    *done = true;
                }
                if buf.is_empty() && !*done {
                    let upper = if end.is_empty() {
                        Bound::Unbounded
                    } else {
                        Bound::Excluded(end.as_slice())
                    };
                    let lower = match from {
                        Bound::Included(k) => Bound::Included(k.as_slice()),
                        Bound::Excluded(k) => Bound::Excluded(k.as_slice()),
                        Bound::Unbounded => Bound::Unbounded,
                    };
                    for e in mem.map.range::<Version, _>((lower.map(Version::of), upper.map(Version::of))).take(*batch) {
                        buf.push(e.key(), e.value().clone());
                    }
                    if buf.len() < *batch {
                        *done = true;
                    }
                    *batch = (*batch * 2).min(BATCH);
                    if let Some(k) = buf.back_key() {
                        *from = Bound::Excluded(reuse_from(from, k));
                    }
                }
                Ok(())
            }
            Cursor::Level {
                ssts,
                file,
                block,
                block_idx,
                pos,
                end,
                start,
                started,
                fill,
                whole,
            } => loop {
                if *file >= ssts.len() {
                    return Ok(());
                }
                if !*started {
                    *started = true;
                    // Position at the first entry >= start.
                    if !start.is_empty() {
                        *file =
                            ssts.partition_point(|s| order::cmp(&s.meta.last_key, start).is_lt());
                        if *file >= ssts.len() {
                            return Ok(());
                        }
                        let sst = &ssts[*file];
                        *block_idx = sst.find_block(start);
                        if *block_idx < sst.block_count() {
                            let b = sst.block_with(*block_idx, *fill)?;
                            b.seek_version(start, pos);
                            *whole = end.is_empty() || b.last_key().is_none_or(|k| user_key(k) < end.as_slice());
                            *block = Some(b);
                        }
                    }
                }
                let sst = &ssts[*file];
                if block.is_none() {
                    if *block_idx >= sst.block_count() {
                        *file += 1;
                        *block_idx = 0;
                        continue;
                    }
                    let b = sst.block_with(*block_idx, *fill)?;
                    b.at(0, pos);
                    *whole = end.is_empty() || b.last_key().is_none_or(|k| user_key(k) < end.as_slice());
                    *block = Some(b);
                }
                if pos.index() >= block.as_ref().unwrap().len() {
                    *block = None;
                    *block_idx += 1;
                    continue;
                }
                return Ok(());
            },
        }
    }

    /// A memtable's buffer of entries read on (after those it holds) up to its full size
    /// (`BATCH`), unless its range is read to the end.
    fn top_up(&mut self) {
        let Cursor::Mem { mem, buf, from, end, done, batch } = self else { return };
        if *done || buf.len() >= BATCH || buf.is_empty() {
            return;
        }
        let upper = if end.is_empty() { Bound::Unbounded } else { Bound::Excluded(end.as_slice()) };
        let lower = match from {
            Bound::Included(k) => Bound::Included(k.as_slice()),
            Bound::Excluded(k) => Bound::Excluded(k.as_slice()),
            Bound::Unbounded => Bound::Unbounded,
        };
        let want = BATCH - buf.len();
        let had = buf.len();
        for e in mem.map.range::<Version, _>((lower.map(Version::of), upper.map(Version::of))).take(want) {
            buf.push(e.key(), e.value().clone());
        }
        if buf.len() - had < want {
            *done = true;
        }
        *batch = BATCH;
        if let Some(k) = buf.back_key() {
            *from = Bound::Excluded(reuse_from(from, k));
        }
    }

    /// Whether a level's cursor is past the last entry of the block it holds.
    fn block_done(&self) -> bool {
        matches!(self, Cursor::Level { block: Some(b), pos, .. } if pos.index() >= b.len())
    }

    /// The id of the file a level's cursor is in (None: a memtable's, or past its files).
    fn file_id(&self) -> Option<u64> {
        match self {
            Cursor::Level { ssts, file, .. } => ssts.get(*file).map(|s| s.meta.id),
            Cursor::Mem { .. } => None,
        }
    }

    /// The entry `fill` positioned on (None: none left), without reading further.
    fn head(&self) -> Option<(&[u8], Option<&[u8]>)> {
        match self {
            Cursor::Mem { buf, .. } => buf.front().map(|(k, v)| (k, v.as_deref())),
            Cursor::Level {
                ssts,
                file,
                block,
                pos,
                end,
                whole,
                ..
            } => {
                if *file >= ssts.len() {
                    return None;
                }
                let b = block.as_ref()?;
                if pos.index() >= b.len() {
                    return None;
                }
                let k = pos.key();
                (*whole || end.is_empty() || sst::short_cmp(user_key(k), end).is_lt()).then(|| (k, b.value_ref(pos)))
            }
        }
    }

    /// `head`'s key alone (a column block's row not made).
    #[inline(always)]
    fn head_key(&self) -> Option<&[u8]> {
        match self {
            Cursor::Mem { buf, .. } => buf.front().map(|(k, _)| k),
            Cursor::Level { ssts, file, block, pos, end, whole, .. } => {
                if *file >= ssts.len() {
                    return None;
                }
                let b = block.as_ref()?;
                if pos.index() >= b.len() {
                    return None;
                }
                let k = pos.key();
                (*whole || end.is_empty() || user_key(k) < end.as_slice()).then_some(k)
            }
        }
    }

    /// `head`'s key, and whether its entry has a value (Some) stored out of line (true),
    /// without making a column block's row.
    #[inline(always)]
    fn head_meta(&self) -> Option<(&[u8], Option<bool>)> {
        match self {
            Cursor::Mem { buf, .. } => buf.front().map(|(k, v)| (k, v.as_deref().map(toast::has_external))),
            Cursor::Level { ssts, file, block, pos, end, whole, .. } => {
                if *file >= ssts.len() {
                    return None;
                }
                let b = block.as_ref()?;
                if pos.index() >= b.len() {
                    return None;
                }
                let k = pos.key();
                (*whole || end.is_empty() || user_key(k) < end.as_slice()).then(|| (k, b.has_value(pos).then(|| b.external(pos))))
            }
        }
    }

    /// The head entry, owned, and on past it.
    fn take(&mut self) -> RawEntry {
        match self {
            Cursor::Mem { buf, .. } => {
                assert!(!buf.is_empty(), "a head entry");
                buf.take_front()
            }
            Cursor::Level { block, pos, .. } => {
                let b = block.as_ref().expect("a head entry");
                let e = (pos.key().to_vec(), b.value(pos));
                b.step(pos);
                e
            }
        }
    }

    /// `push_head` of a row taken now and then (`Scan::overlay`), out of line: inlined there, it
    /// grew `Scan::fill_batch_rows` by its size and a range read's rows cost 0.5% more
    /// instructions in the shipped build (once the keyed fill no longer called it).
    #[inline(never)]
    fn push_head_aside(&self, ulen: usize, batch: &mut batch::RowBatch) {
        self.push_head::<false>(ulen, batch, None);
    }

    /// The head entry (not a tombstone) into `batch` under its first `ulen` key bytes (the
    /// user key), by reference; the cursor stays on it.
    fn push_head<const C: bool>(&self, ulen: usize, batch: &mut batch::RowBatch, lazy: Option<&mut batch::LazyRows>) {
        if C && let Cursor::Level { block: Some(b), .. } = self
            && b.is_cols()
        {
            return self.push_head_col(ulen, batch, lazy.expect("a column block's rows"));
        }
        match self {
            Cursor::Mem { buf, .. } => {
                let (k, v) = buf.front().expect("a head entry");
                batch.push(&k[..ulen], v.clone().expect("a value"));
            }
            Cursor::Level { block, pos, .. } => {
                let b = block.as_ref().expect("a head entry");
                b.push_value(pos, &pos.key()[..ulen], batch);
            }
        }
    }

    /// `push_head` of a column block's row (format 5), not made.
    #[cold]
    #[inline(never)]
    fn push_head_col(&self, ulen: usize, batch: &mut batch::RowBatch, lazy: &mut batch::LazyRows) {
        let Cursor::Level { block: Some(b), pos, .. } = self else { unreachable!("a column block") };
        let buf = lazy.buf_of(batch, b);
        b.push_col(pos, &pos.key()[..ulen], buf, batch, lazy);
    }

    /// With the head pushed as `batch`'s last row (`push_head`), the cursor still on it: on
    /// past it, and the entries of the current block after it into `batch`, under their user
    /// keys, while each is what `Scan::position` would hand out next without looking at
    /// another source: below `bound` (the other sources' smallest head) and the end, the
    /// first entry of a key after the last row pushed, a version at or before `ts`, not a
    /// deletion, and (`resolve`) without out-of-line values. Up to `max`; how many, and the
    /// last version. `long`: the runs before were long (a run from the head is worth its
    /// setting up; sources taking turns at every row step on first). With `ov`, the other
    /// sources' entries up to its limit are taken where they come (`sst::Overlay`): `bound`
    /// is `ov`'s. `pushed` false: the head isn't pushed yet (the first entry of the block after
    /// a run's), and is taken as the entries after it are.
    #[allow(clippy::too_many_arguments)]
    fn run_into<const C: bool, O: sst::Ov>(
        &mut self,
        ts: u64,
        bound: Option<&[u8]>,
        resolve: bool,
        batch: &mut batch::RowBatch,
        max: usize,
        long: bool,
        mut ov: Option<&mut O>,
        pushed: bool,
        lazy: Option<&mut batch::LazyRows>,
    ) -> (usize, u64) {
        // (A column block's out of line at once, nothing live but the arguments.)
        if C && let Cursor::Level { block: Some(b), .. } = self
            && b.is_cols()
        {
            return match ov {
                // (With the other sources' entries ahead as a list, `gather`'s: the memtable's newer
                // versions taken in the column run's loop.)
                Some(o) => self.run_into_cols_ov(ts, batch, max, lazy.expect("a column block's rows"), o, pushed),
                None => self.run_into_cols(ts, bound, batch, max, lazy.expect("a column block's rows")),
            };
        }
        let Cursor::Level { block: Some(b), pos, end, whole, .. } = self else {
            if pushed {
                self.advance();
            }
            return (0, 0);
        };
        // (The rows after the head go a run at a time, `Block::run_rows`, up to another
        // source's head (`bound`, below the end) or, in a block the end falls in, the end;
        // a row at a time where a run stops.)
        // (No stop where every key of the block is below the other sources' heads: the run
        // ends with the block, without comparing each key.)
        let below = bound.is_some_and(|x| b.last_key().is_some_and(|l| order::cmp(l, x).is_lt()));
        let stop = match bound {
            Some(x) if !below => Some(user_key(x)),
            _ if !*whole && !end.is_empty() => Some(end.as_slice()),
            _ => None,
        };
        // (A row block's derived values, an index's, a run makes from their keys
        // (`Block::run_rows_derived`) where it can take them: no other source's entries taken in
        // it, and no stop unless its keys fit the run's buffer (a longer key the run leaves to
        // the merge at a stop: TPC-H q20's lookups of 43-byte entries called it each entry for
        // nothing, +1.9%). Else, and in a column block, a row at a time.)
        let der = b.derived();
        let runs = !(der && (b.is_cols() || ov.is_some() || (stop.is_some() && user_key(pos.key()).len() > sst::KEY)));
        let (mut n, mut last) = match (pushed, runs && (bound.is_none() || below || long || ov.is_some())) {
            (false, _) => (0, 0),
            // (From the head as it stands: not decoded again.)
            (true, true) if der => b.run_rows_derived(pos, ts, max, resolve, batch, stop),
            (true, true) => b.run_rows(pos, ts, max, resolve, batch, stop, ov.as_deref_mut()),
            (true, false) => {
                b.step(pos);
                (0, 0)
            }
        };
        while n < max && pos.index() < b.len() {
            let k = pos.key();
            let bound = match &ov {
                Some(o) => o.stop(),
                None => bound,
            };
            if (!*whole && !end.is_empty() && user_key(k) >= end.as_slice()) || bound.is_some_and(|x| !order::cmp(k, x).is_lt()) || k.len() < 8 {
                break;
            }
            let (uk, kts) = (user_key(k), key_ts(k));
            // (The entry before is the last row pushed: the same user key when it shares
            // all of it, as user keys are prefix-free; compared at a restart.)
            let prev = batch.last_key().map_or(0, <[u8]>::len);
            let same = pos.shared() >= prev || (pos.shared() == 0 && batch.last_key() == Some(uk));
            if kts > ts || same {
                break;
            }
            // (Never a column block's: they go `run_into_cols`.)
            let Some(v) = b.value_ref_plain(pos) else {
                break;
            };
            if resolve && toast::has_external(v) {
                break;
            }
            b.push_value(pos, uk, batch);
            n += 1;
            last = kts;
            if runs && n < max {
                let (m, ver) = match der {
                    true => b.run_rows_derived(pos, ts, max - n, resolve, batch, stop),
                    false => b.run_rows(pos, ts, max - n, resolve, batch, stop, ov.as_deref_mut()),
                };
                if m > 0 {
                    n += m;
                    last = ver;
                }
            } else {
                b.step(pos);
            }
        }
        (n, last)
    }

    /// `run_into` of a column block (format 5): its rows into the batch not made (`Block::
    /// run_rows_col`; none of them is stored out of line, none a deletion).
    #[cold]
    #[inline(never)]
    fn run_into_cols(&mut self, ts: u64, bound: Option<&[u8]>, batch: &mut batch::RowBatch, max: usize, lazy: &mut batch::LazyRows) -> (usize, u64) {
        let Cursor::Level { block: Some(b), pos, end, whole, .. } = self else {
            return (0, 0);
        };
        // (On past the head, pushed already: `push_head_col`.)
        b.step(pos);
        let (whole, end) = (*whole, end.as_slice());
        // (The rows after the head a run at a time up to another source's head (`bound`, below the
        // end) or, in a block the end falls in, the end, as `run_into`'s `Block::run_rows` takes
        // them; no stop where every key of the block is below the other sources' heads. Without
        // one, a source over the block (an L0 file, the memtable) put each row through here.)
        let below = bound.is_some_and(|x| b.last_key().is_some_and(|l| order::cmp(l, x).is_lt()));
        match bound {
            Some(x) if !below => Self::cols_run_to(b, pos, whole, end, ts, bound, batch, max, lazy, user_key(x)),
            _ if !whole && !end.is_empty() => Self::cols_run_to(b, pos, whole, end, ts, bound, batch, max, lazy, end),
            _ => Self::cols_run::<false>(b, pos, whole, end, ts, bound, batch, max, lazy, &[]),
        }
    }

    /// `run_into_cols` with the other sources' entries ahead in a list (`gather`'s `ov`): the block's
    /// rows after the head (`pushed`; else from the block's first entry, a run going on into the
    /// source's next block) a run at a time that takes the list's entries where they come
    /// (`Block::run_rows_col_ov`), a row at a time where a run stops, as `run_into`'s row path does
    /// for a row block. Before, each row the memtable held in a column block's range came through
    /// the merge alone, and the block's run restarted after it (format 5's range reads over the
    /// memtable +3.9 / +5.1% against format 4's, whose runs take the list).
    #[cold]
    #[inline(never)]
    fn run_into_cols_ov<O: sst::Ov>(&mut self, ts: u64, batch: &mut batch::RowBatch, max: usize, lazy: &mut batch::LazyRows, ov: &mut O, pushed: bool) -> (usize, u64) {
        let Cursor::Level { block: Some(b), pos, end, whole, .. } = self else {
            return (0, 0);
        };
        // (On past the head, pushed already: `push_head_col`.)
        if pushed {
            b.step(pos);
        }
        let (whole, end) = (*whole, end.as_slice());
        let (mut n, mut last) = (0, 0);
        let buf = lazy.buf_of(batch, b);
        while n < max && pos.index() < b.len() {
            let k = pos.key();
            if (!whole && !end.is_empty() && user_key(k) >= end) || ov.stop().is_some_and(|x| !order::cmp(k, x).is_lt()) || k.len() < 8 {
                break;
            }
            let (uk, kts) = (user_key(k), key_ts(k));
            let prev = batch.last_key().map_or(0, <[u8]>::len);
            let same = pos.shared() >= prev || (pos.shared() == 0 && batch.last_key() == Some(uk));
            if kts > ts || same || !b.has_value(pos) {
                break;
            }
            b.push_col(pos, uk, buf, batch, lazy);
            n += 1;
            last = kts;
            if n < max {
                let (m, ver) = b.run_rows_col_ov(pos, ts, max - n, batch, buf, lazy, ov);
                #[cfg(test)]
                COL_RUN_WITH_OV.fetch_add((m > 0) as u64, std::sync::atomic::Ordering::Relaxed);
                if m > 0 {
                    n += m;
                    last = ver;
                }
            } else {
                b.step(pos);
            }
        }
        (n, last)
    }

    /// `cols_run` with a stop, out of line: a stop (a slice) live through the loop that runs
    /// without one kept the block's bytes and the key's lengths out of registers there, a reload
    /// a byte of each entry's head (format 5's TPC-H q12 +2.9%, q01 +2.1% in exact counts).
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn cols_run_to(b: &Arc<sst::Block>, pos: &mut sst::BlockPos, whole: bool, end: &[u8], ts: u64, bound: Option<&[u8]>, batch: &mut batch::RowBatch, max: usize, lazy: &mut batch::LazyRows, stop: &[u8]) -> (usize, u64) {
        Self::cols_run::<true>(b, pos, whole, end, ts, bound, batch, max, lazy, stop)
    }

    /// A column block's rows after the head, as `run_into_cols` takes them: a run at a time
    /// (`Block::run_rows_col`, with `STOP` up to `stop`: `Block::run_rows_col_to`), a row at a
    /// time where a run stops.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn cols_run<const STOP: bool>(b: &Arc<sst::Block>, pos: &mut sst::BlockPos, whole: bool, end: &[u8], ts: u64, bound: Option<&[u8]>, batch: &mut batch::RowBatch, max: usize, lazy: &mut batch::LazyRows, stop: &[u8]) -> (usize, u64) {
        let (mut n, mut last) = (0, 0);
        let buf = lazy.buf_of(batch, b);
        while n < max && pos.index() < b.len() {
            let k = pos.key();
            if (!whole && !end.is_empty() && user_key(k) >= end) || bound.is_some_and(|x| !order::cmp(k, x).is_lt()) || k.len() < 8 {
                break;
            }
            let (uk, kts) = (user_key(k), key_ts(k));
            let prev = batch.last_key().map_or(0, <[u8]>::len);
            let same = pos.shared() >= prev || (pos.shared() == 0 && batch.last_key() == Some(uk));
            if kts > ts || same || !b.has_value(pos) {
                break;
            }
            b.push_col(pos, uk, buf, batch, lazy);
            n += 1;
            last = kts;
            if n < max {
                let (m, ver) = match STOP {
                    false => b.run_rows_col(pos, ts, max - n, batch, buf, lazy),
                    true => b.run_rows_col_to(pos, ts, max - n, batch, buf, lazy, stop),
                };
                #[cfg(test)]
                COL_RUN_WITH_STOP.fetch_add((STOP && m > 0) as u64, std::sync::atomic::Ordering::Relaxed);
                if m > 0 {
                    n += m;
                    last = ver;
                }
            } else {
                b.step(pos);
            }
        }
        (n, last)
    }

    /// Past the entries at the head of the current block that `Scan::position` would step
    /// over one at a time, below `bound` (the other sources' smallest head) and the end:
    /// older versions of the key decided last (`decided`), and deletions at or before `ts`
    /// (each key's newest such version: `decided` and `decided_ts` follow them). How many
    /// deleted keys it passed. (A queue's head of deleted keys, a block at a time.)
    fn skip_deleted<const C: bool>(&mut self, ts: u64, bound: Option<&[u8]>, decided: &mut Vec<u8>, decided_ts: &mut u64) -> u32 {
        let Cursor::Level { block: Some(b), pos, end, whole, .. } = self else {
            return 0;
        };
        let mut n = 0;
        while pos.index() < b.len() {
            let k = pos.key();
            if (!*whole && !end.is_empty() && user_key(k) >= end.as_slice()) || bound.is_some_and(|x| !order::cmp(k, x).is_lt()) || k.len() < 8 {
                break;
            }
            let (uk, kts) = (user_key(k), key_ts(k));
            if uk != decided.as_slice() {
                if kts > ts || b.has_value(pos) {
                    break;
                }
                decided.clear();
                decided.extend_from_slice(uk);
                *decided_ts = kts;
                n += 1;
            }
            b.step(pos);
        }
        n
    }

    fn advance(&mut self) {
        match self {
            Cursor::Mem { buf, .. } => {
                if !buf.is_empty() {
                    buf.skip(1);
                }
            }
            Cursor::Level { block, pos, .. } => {
                if let Some(b) = block {
                    b.step(pos);
                }
            }
        }
    }

    /// Move to the first entry >= `target` (when not there already).
    fn seek(&mut self, target: &[u8]) {
        match self {
            Cursor::Mem {
                buf,
                from,
                done,
                batch,
                ..
            } => {
                while buf.front().is_some_and(|e| order::cmp(e.0, target).is_lt()) {
                    buf.skip(1);
                }
                if buf.is_empty() && !*done {
                    *from = Bound::Included(reuse_from(from, target));
                    *batch = MIN_BATCH;
                }
            }
            Cursor::Level {
                ssts,
                file,
                block,
                pos,
                start,
                started,
                ..
            } => {
                if !*started {
                    if start.is_empty() || order::cmp(target, start).is_gt() {
                        start.clear();
                        start.extend_from_slice(target);
                    }
                    return;
                }
                if *file >= ssts.len() {
                    return;
                }
                if let Some(b) = block.as_ref() {
                    if pos.index() < b.len() && !order::cmp(pos.key(), target).is_lt() {
                        return;
                    }
                    if b.last_key().is_some_and(|k| !order::cmp(k, target).is_lt()) {
                        b.seek_version(target, pos);
                        return;
                    }
                }
                // Further on: positioned again as at the start (`fill`).
                start.clear();
                start.extend_from_slice(target);
                *started = false;
                *block = None;
            }
        }
    }
}

/// Two of `v`'s elements, mutably (`i` != `j`).
fn pair_mut<T>(v: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    assert_ne!(i, j);
    if i < j {
        let (a, b) = v.split_at_mut(j);
        (&mut a[i], &mut b[0])
    } else {
        let (a, b) = v.split_at_mut(i);
        (&mut b[0], &mut a[j])
    }
}

/// How many of the ranked sources `rank` (heads ascending) have a head below `k` (`C`: a
/// merge with column blocks among its sources, whose heads' rows aren't made).
fn rank_of<const C: bool>(sources: &[Cursor], rank: &[usize], k: &[u8]) -> usize {
    match C {
        false => rank.iter().take_while(|&&j| sources[j].head().is_some_and(|(h, _)| order::cmp(h, k).is_lt())).count(),
        true => rank.iter().take_while(|&&j| sources[j].head_key().is_some_and(|h| order::cmp(h, k).is_lt())).count(),
    }
}

struct Merge {
    sources: Vec<Cursor>,
    end: Vec<u8>,
    /// The source `min` chose last, while no other source has moved since: the others'
    /// smallest head is `bound` (`bounded` false: they have none left), so entries of `cur`
    /// below it come next without looking at the others (a range held by one file, or runs
    /// of keys from one source, cost a key comparison per entry).
    cur: Option<usize>,
    bound: Vec<u8>,
    bounded: bool,
    /// While `cur` is set: the sources with a head, by their heads ascending (`cur` first).
    /// Only `cur` moves before the next `min`, so once it passes the bound it goes back in
    /// its place among the others, whose heads are where they were, without filling and
    /// comparing them all again (two sources taking turns, a table's rows and an UPDATE's
    /// new versions of every other one, switch at every row).
    rank: Vec<usize>,
    /// The head of the source after those `with_zip` merges, their bound (a buffer kept).
    zbound: Vec<u8>,
    /// A source is a file with column blocks (storage format 5): its blocks aren't zipped
    /// (`with_zip`), and a scan's batches go the way that knows them (`Scan::fill_batch_cols`).
    cols: bool,
}

/// Whether a source of `sources` is a file with column blocks (format 5). (Out of line: a
/// scan's making stays as before format 5 where the store can't have them.)
#[inline(never)]
fn any_cols(sources: &[Cursor]) -> bool {
    sources.iter().any(|c| matches!(c, Cursor::Level { ssts, .. } if ssts.iter().any(|f| f.meta.cols)))
}

impl Merge {
    fn new(sources: Vec<Cursor>, end: Vec<u8>) -> Merge {
        let cols = any_cols(&sources);
        Merge { sources, end, cur: None, bound: Vec::new(), bounded: false, rank: Vec::new(), zbound: Vec::new(), cols }
    }

    /// `new` for a scan of a store whose data directory has column blocks (`colstore`,
    /// `StoreOptions::colblocks`) or not (none of its files has them: not looked for).
    #[inline(always)]
    fn scan(sources: Vec<Cursor>, end: Vec<u8>, colstore: bool) -> Merge {
        let cols = colstore && any_cols(&sources);
        Merge { sources, end, cur: None, bound: Vec::new(), bounded: false, rank: Vec::new(), zbound: Vec::new(), cols }
    }

    /// The source holding the smallest raw entry left (None: none below the end). Identical
    /// storage keys can't occur in two sources (a commit ts belongs to one memtable), so
    /// ties don't need breaking. Only the source chosen last may have moved since (`cur`).
    fn min(&mut self) -> Result<Option<usize>> {
        if let Some(i) = self.cur {
            self.sources[i].fill()?;
            // (A source's entries stop at the end: `head`, the memtables' ranges.)
            match self.sources[i].head() {
                Some((k, _)) if !self.bounded || order::cmp(k, &self.bound).is_lt() => return Ok(Some(i)),
                None if !self.bounded => return Ok(None),
                _ => {}
            }
            // (Past the bound, the next source's head, or run out.)
            debug_assert_eq!(self.rank.first(), Some(&i));
            self.rank.remove(0);
            if let Some((k, _)) = self.sources[i].head() {
                let at = 1 + rank_of::<false>(&self.sources, &self.rank[1..], k);
                self.rank.insert(at, i);
            }
        } else {
            for c in &mut self.sources {
                c.fill()?;
            }
            self.rank.clear();
            for i in 0..self.sources.len() {
                if let Some((k, _)) = self.sources[i].head() {
                    let at = rank_of::<false>(&self.sources, &self.rank, k);
                    self.rank.insert(at, i);
                }
            }
        }
        let Some(&i) = self.rank.first() else {
            self.cur = None;
            return Ok(None);
        };
        let (k, _) = self.sources[i].head().expect("a ranked head");
        if !self.end.is_empty() && user_key(k) >= self.end.as_slice() {
            self.cur = None;
            return Ok(None);
        }
        self.bound.clear();
        self.bounded = self.rank.len() > 1;
        if self.bounded {
            let (b, _) = self.sources[self.rank[1]].head().expect("a ranked head");
            self.bound.extend_from_slice(b);
        }
        self.cur = Some(i);
        Ok(Some(i))
    }

    /// `min` of a merge with column blocks among its sources (`cols`): by the heads' keys,
    /// their rows not made.
    fn min_cols(&mut self) -> Result<Option<usize>> {
        if let Some(i) = self.cur {
            self.sources[i].fill()?;
            // (A source's entries stop at the end: `head`, the memtables' ranges.)
            match self.sources[i].head_key() {
                Some(k) if !self.bounded || order::cmp(k, &self.bound).is_lt() => return Ok(Some(i)),
                None if !self.bounded => return Ok(None),
                _ => {}
            }
            // (Past the bound, the next source's head, or run out.)
            debug_assert_eq!(self.rank.first(), Some(&i));
            self.rank.remove(0);
            if let Some(k) = self.sources[i].head_key() {
                let at = 1 + rank_of::<true>(&self.sources, &self.rank[1..], k);
                self.rank.insert(at, i);
            }
        } else {
            for c in &mut self.sources {
                c.fill()?;
            }
            self.rank.clear();
            for i in 0..self.sources.len() {
                if let Some(k) = self.sources[i].head_key() {
                    let at = rank_of::<true>(&self.sources, &self.rank, k);
                    self.rank.insert(at, i);
                }
            }
        }
        let Some(&i) = self.rank.first() else {
            self.cur = None;
            return Ok(None);
        };
        let k = self.sources[i].head_key().expect("a ranked head");
        if !self.end.is_empty() && user_key(k) >= self.end.as_slice() {
            self.cur = None;
            return Ok(None);
        }
        self.bound.clear();
        self.bounded = self.rank.len() > 1;
        if self.bounded {
            let b = self.sources[self.rank[1]].head_key().expect("a ranked head");
            self.bound.extend_from_slice(b);
        }
        self.cur = Some(i);
        Ok(Some(i))
    }

    /// `g` over the blocks the smallest heads are in, while their sources are files' blocks
    /// whose entries are all in range, up to `sst::ZIP_MAX` (at least two: else None), with the
    /// next source's head as their bound (`sst::zip_rows`, `sst::zip_entries`). Only the source
    /// `min` chose last may have moved since; a `g` that moves any makes the ranks stale: the
    /// caller then sets `cur` to None.
    /// `g` also gets the sources' indexes, in the order of their blocks.
    fn with_zip<R>(&mut self, g: impl FnOnce(&mut [(&sst::Block, &mut sst::BlockPos)], Option<&[u8]>, &[usize]) -> R) -> Option<R> {
        // (Not a column block's: the zips read values in the block's bytes.)
        let cols = self.cols;
        let zippable = |c: &Cursor| matches!(c, Cursor::Level { block: Some(b), end, whole, .. } if (*whole || end.is_empty()) && !(cols && b.is_cols()));
        let n = self.rank.iter().take(sst::ZIP_MAX).take_while(|&&i| zippable(&self.sources[i])).count();
        if n < 2 {
            return None;
        }
        let bound = match self.rank.get(n) {
            Some(&ic) => {
                let (k, _) = self.sources[ic].head().expect("a ranked head");
                self.zbound.clear();
                self.zbound.extend_from_slice(k);
                Some(self.zbound.as_slice())
            }
            None => None,
        };
        let picked = &self.rank[..n];
        let mut order: smallvec::SmallVec<[usize; sst::ZIP_MAX]> = picked.iter().copied().collect();
        order.sort_unstable();
        let mut srcs: smallvec::SmallVec<[(&sst::Block, &mut sst::BlockPos); sst::ZIP_MAX]> = self
            .sources
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| picked.contains(i))
            .filter_map(|(_, c)| match c {
                Cursor::Level { block: Some(b), pos, .. } => Some((&**b, pos)),
                Cursor::Mem { .. } | Cursor::Level { .. } => None,
            })
            .collect();
        Some(g(&mut srcs, bound, &order))
    }

    /// Every source on to its first entry >= `target`.
    fn seek(&mut self, target: &[u8]) {
        self.cur = None;
        for c in &mut self.sources {
            c.seek(target);
        }
    }
}

/// Snapshot scan: yields (user key, value) for the newest visible, non-deleted version.
pub struct Scan {
    merge: Merge,
    ts: u64,
    decided: Option<Vec<u8>>,
    /// The commit ts of the version `decided` holds.
    decided_ts: u64,
    /// Versions of the decided key passed over so far.
    skipped: u32,
    /// The last key a version newer than the snapshot was passed over for.
    newer: Option<Vec<u8>>,
    /// No snapshot older than this can read (the store's gc horizon as the scan began).
    horizon: u64,
    /// The range deletions that can hide something here (`RangeDels::relevant`).
    rdels: rdel::RangeDels,
    _view: Arc<View>,
    /// Rows come with their out-of-line values put back (`Store::scan`; `toast`).
    resolve: bool,
    /// The rows of a hot range's chains (`hot`), read already: no merge.
    rows: Option<Box<std::vec::IntoIter<(Bytes, Bytes)>>>,
    /// Where the scan started, while it has stepped over only deleted keys (`dead`: a hint
    /// is recorded at its first live key past `dead::MIN_DEAD` of them); None: not looked for.
    dead: Option<(Arc<dead::DeadRanges>, Vec<u8>)>,
    dead_run: u32,
    /// Whether the merge's sources take turns often enough for `zip` (`ZIP_RUN`): a newer
    /// version every few dozen rows goes faster as runs of the table's block between them.
    /// Not until a run was short: a zip tried first cost a read with a few newer versions the
    /// merge of its first blocks, at twice a run's cost a row.
    zip_ok: bool,
    /// The other sources' entries a run takes in its loop (`gather`), and a position their
    /// blocks are read at.
    ov: Option<Box<(sst::Overlay, Vec<(usize, sst::BlockPos, usize)>)>>,
    /// `sides` took rows back out of the batch for an entry it doesn't put in (`sst::Sides::
    /// undo`): the next row goes the merge's other ways, which read that entry, before `sides`
    /// is tried again (it would meet the same entry at the same row).
    sides_off: bool,
    /// `fill_batch_keyed`'s buffer of the wanted key it asked for last.
    keyed: Vec<u8>,
    /// `fill_keyed_sides` found no key wanted from where it stopped on.
    keyed_done: bool,
    /// A counting reader's fill (`WantKeys::counts`) met other sources with rows of the range:
    /// its batches go the usual way (`fill_batch`) from then on, without a `position` first.
    keyed_plain: bool,
    /// Its store's data directory has column blocks switched on (`StoreOptions::colblocks`):
    /// its files may have them (`Merge::scan`).
    colstore: bool,
    /// The columns its reader reads (`read_cols`): a column block's rows are made of those
    /// alone, the others NULL (None: whole).
    read_mask: Option<Arc<[bool]>>,
}

/// A run's overlay list (`Scan::gather`) holds at most this many entries, of at most this many
/// sources.
const OV_MAX: usize = 128;
const OV_SOURCES: usize = 64;

/// Overlay entries runs took or passed, and other sources' entries put in among a block's rows
/// (`Scan::sides`) (tests: that a read went that way).
#[cfg(test)]
static OV_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
static SIDE_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
thread_local! {
    /// The calling thread's scans leave `Scan::sides` out (tests: the overlay list, which
    /// reads take only past `sst::SIDES_MAX` sources, read against the model too).
    static NO_SIDES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `Scan::zip` is tried while the rows go fewer than this many at a time from one source.
const ZIP_RUN: usize = 8;

/// `Scan::fill_batch_keyed` with other sources than the table's file over the range, where the
/// walk with them can't go (a block the sources' limit or the scan's end falls in, a block of
/// another kind): this many rows read the usual way before the walk is tried again.
const KEYED_STRETCH: usize = 64;

/// A marked file is written again (`Store::reclaim_dead`) once its dead entries are at least
/// 1 / `RECLAIM_DEAD` of its entries.
const RECLAIM_DEAD: u64 = 16;
/// How often the reclaim thread looks at the store's pressure and idleness
/// (`Store::schedule_reclaim`).
const RECLAIM_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// How long no commit may come before the reclaim thread writes a load's linked run again with
/// column blocks (`Store::unsettled`).
const SETTLE_QUIET: std::time::Duration = std::time::Duration::from_secs(1);

fn reclaimable(s: &SstReader) -> bool {
    s.meta.dv.is_some() && s.meta.dead * RECLAIM_DEAD >= s.meta.entries
}

/// The calling thread runs only when a CPU has nothing else to run (`SCHED_IDLE`).
fn idle_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: a plain system call on the calling thread (pid 0) with a parameter block of
    // its own.
    unsafe {
        let p = libc::sched_param { sched_priority: 0 };
        let _ = libc::sched_setscheduler(0, libc::SCHED_IDLE, &p);
    }
}

/// The files of `l1` (in key order, none overlapping another: each file's first and last
/// user keys at or past the one before's) holding a key of [start, end) (an empty `end`:
/// unbounded), found by two binary searches: they are those `SstReader::overlaps` keeps,
/// without a comparison per file (a lookup's merging scan is made, or sought on, for every
/// outer row of an index join, and SF1's L1 has dozens of files).
fn l1_in<'a>(l1: &'a [Arc<SstReader>], start: &[u8], end: &[u8]) -> &'a [Arc<SstReader>] {
    let lo = l1.partition_point(|s| sst::user_key(&s.meta.last_key) < start);
    let rest = &l1[lo..];
    let n = if end.is_empty() { rest.len() } else { rest.partition_point(|s| sst::user_key(&s.meta.first_key) < end) };
    debug_assert!(l1.iter().filter(|s| s.overlaps(start, end)).map(|s| s.meta.id).eq(rest[..n].iter().map(|s| s.meta.id)));
    &rest[..n]
}

/// Whether a file above the last level may hold a key of [start, end): by its first and last
/// key, then by its relations' (`SstReader::rels`). (Out of line: `sources` and `same_sources`
/// run for every range, most often with nothing above the last level.)
#[inline(never)]
fn upper_holds_range(s: &SstReader, start: &[u8], end: &[u8]) -> bool {
    s.overlaps(start, end) && s.rels().may_hold_range(start, end)
}

/// A cursor per source of `view` over [start, end), newest source first.
fn sources(view: &View, start: &[u8], end: &[u8]) -> Vec<Cursor> {
    // (Files holding no key of the range aren't sources: each source is looked at whenever
    // the merge changes sources.)
    // (By user keys: a file's first key with its version appended can sort past an `end`
    // that its user key is a prefix of.)
    let overlaps = |s: &&Arc<SstReader>| upper_holds_range(s, start, end);
    let mut sources = Vec::with_capacity(2 + view.imm.len() + view.l0.len());
    sources.push(Cursor::mem(view.mem.clone(), start, end));
    for f in &view.imm {
        match f {
            Frozen::Mem(m) => sources.push(Cursor::mem(m.clone(), start, end)),
            Frozen::Sst(s) if overlaps(&s) => sources.push(Cursor::level(vec![s.clone()], start, end)),
            Frozen::Sst(_) => {}
        }
    }
    for s in view.l0.iter().filter(overlaps) {
        sources.push(Cursor::level(vec![s.clone()], start, end));
    }
    let l1 = l1_in(&view.l1, start, end);
    if !l1.is_empty() {
        sources.push(Cursor::level(l1.to_vec(), start, end));
    }
    sources
}

/// Whether `cursors` are the sources `sources(view, start, end)` would make, in its order:
/// the same memtables and files (a reseek then moves them in place, nothing made).
fn same_sources(view: &View, cursors: &[Cursor], start: &[u8], end: &[u8]) -> bool {
    let overlaps = |s: &Arc<SstReader>| upper_holds_range(s, start, end);
    let mut c = cursors.iter();
    let mem = |c: Option<&Cursor>, m: &Arc<Memtable>| matches!(c, Some(Cursor::Mem { mem, .. }) if Arc::ptr_eq(mem, m));
    let file = |c: Option<&Cursor>, s: &Arc<SstReader>| c.and_then(Cursor::files).is_some_and(|f| f.len() == 1 && Arc::ptr_eq(&f[0], s));
    if !mem(c.next(), &view.mem) {
        return false;
    }
    for f in &view.imm {
        let ok = match f {
            Frozen::Mem(m) => mem(c.next(), m),
            Frozen::Sst(s) if overlaps(s) => file(c.next(), s),
            Frozen::Sst(_) => true,
        };
        if !ok {
            return false;
        }
    }
    for s in view.l0.iter().filter(|s| overlaps(s)) {
        if !file(c.next(), s) {
            return false;
        }
    }
    let l1 = l1_in(&view.l1, start, end);
    if !l1.is_empty() {
        let Some(files) = c.next().and_then(Cursor::files) else {
            return false;
        };
        if files.len() != l1.len() || !files.iter().zip(l1).all(|(f, s)| Arc::ptr_eq(f, s)) {
            return false;
        }
    }
    c.next().is_none()
}

impl Scan {
    fn of_rows(view: Arc<View>, rows: Vec<(Bytes, Bytes)>, ts: u64) -> Scan {
        Scan {
            merge: Merge::new(Vec::new(), Vec::new()),
            ts,
            decided: None,
            decided_ts: 0,
            skipped: 0,
            newer: None,
            horizon: 0,
            _view: view,
            resolve: false,
            rows: Some(Box::new(rows.into_iter())),
            rdels: Default::default(),
            dead: None,
            dead_run: 0,
            zip_ok: false,
            ov: None,
            sides_off: false,
            keyed: Vec::new(),
            keyed_done: false,
            keyed_plain: false,
            colstore: false,
            read_mask: None,
        }
    }

    fn new(view: Arc<View>, start: Vec<u8>, end: Vec<u8>, ts: u64, horizon: u64, colstore: bool) -> Scan {
        let sources = sources(&view, &start, &end);
        let rdels = rdel::RangeDels::new(view.rdels.relevant(&start, &end, ts));
        Scan {
            merge: Merge::scan(sources, end, colstore),
            ts,
            decided: None,
            decided_ts: 0,
            skipped: 0,
            newer: None,
            horizon,
            rdels,
            _view: view,
            resolve: false,
            rows: None,
            dead: None,
            dead_run: 0,
            zip_ok: false,
            ov: None,
            sides_off: false,
            keyed: Vec::new(),
            keyed_done: false,
            keyed_plain: false,
            colstore,
            read_mask: None,
        }
    }

    /// A column block's rows made from here on with only the columns `mask` marks, the others
    /// NULL (None: whole): for a reader that reads those alone (a range read's projection).
    pub fn read_cols(&mut self, mask: Option<Arc<[bool]>>) {
        self.read_mask = mask;
    }

    /// Whether a source is a file with column blocks (format 5): `FillRows::lazy`.
    pub fn has_cols(&self) -> bool {
        self.merge.cols
    }

    /// The scan with these ranges left out (a transaction's own range deletions).
    pub fn excluding(mut self, ranges: &[(Vec<u8>, Vec<u8>)]) -> Scan {
        if ranges.is_empty() {
            return self;
        }
        self.rdels = self.rdels.with(ranges.iter().map(|(s, e)| rdel::RangeDel {
            start: s.clone(),
            end: e.clone(),
            ts: rdel::ALL,
        }));
        self
    }

    /// The scan over [start, end) instead, at its snapshot `ts` (false: it can't be, a hot
    /// range's rows or another snapshot: make a new one). The sources the range needs are
    /// the ones a new scan would have; each it had already keeps its place (`Cursor::reseek`),
    /// so ascending lookups (a nested loop's inner index scan, keyset pages) read the next key
    /// in the block they are in. Range deletions are the new range's; dead-range hints aren't
    /// looked up again.
    pub fn reseek(&mut self, start: &[u8], end: &[u8], ts: u64) -> bool {
        if self.rows.is_some() || ts != self.ts || self.rdels.iter().any(|r| r.ts == rdel::ALL) {
            return false;
        }
        let mut old = std::mem::take(&mut self.merge.sources);
        let sources = if same_sources(&self._view, &old, start, end) {
            // (The same sources: moved in place, none made.)
            for c in &mut old {
                c.reseek(start, end);
            }
            old
        } else {
            let fresh = sources(&self._view, start, end);
            let same = |a: &Cursor, b: &Cursor| match (a, b) {
                (Cursor::Mem { mem: x, .. }, Cursor::Mem { mem: y, .. }) => Arc::ptr_eq(x, y),
                _ => match (a.files(), b.files()) {
                    (Some(x), Some(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| Arc::ptr_eq(p, q)),
                    _ => false,
                },
            };
            fresh
                .into_iter()
                .map(|f| match old.iter().position(|o| same(o, &f)) {
                    Some(i) => {
                        let mut c = old.swap_remove(i);
                        c.reseek(start, end);
                        c
                    }
                    None => f,
                })
                .collect()
        };
        let mut e = std::mem::take(&mut self.merge.end);
        e.clear();
        e.extend_from_slice(end);
        self.merge = Merge::scan(sources, e, self.colstore);
        self.rdels = rdel::RangeDels::new(self._view.rdels.relevant(start, end, ts));
        // (Its buffer kept: an empty key is none decided, as `fill_batch_with` leaves it.)
        if let Some(d) = &mut self.decided {
            d.clear();
        }
        self.decided_ts = 0;
        self.skipped = 0;
        self.newer = None;
        self.dead = None;
        self.dead_run = 0;
        self.zip_ok = false;
        self.sides_off = false;
        self.keyed_plain = false;
        true
    }

    /// Drop the memtables' versions of `uk` older than the decided one, when that one is
    /// at or before the horizon: no snapshot can read them (a row updated many times keeps
    /// only what readers need, as heap pruning does in Postgres).
    #[inline(always)]
    fn prune(&self, uk: &[u8]) {
        if self.decided_ts > self.horizon {
            return;
        }
        let from = mvcc_key(uk, self.decided_ts);
        let to = order::past(uk);
        for m in self._view.memtables() {
            let range = (Bound::Excluded(Version::of(&from)), Bound::Excluded(Version::of(&to)));
            for e in m.map.range::<Version, _>(range) {
                e.remove();
            }
        }
    }
}

impl Scan {
    /// The source whose head is the next visible row (None: none left), the versions and
    /// deletions before it passed. The row stays at the head until taken or advanced.
    fn position<const C: bool>(&mut self) -> Result<Option<usize>> {
        loop {
            let Some(i) = (if C { self.merge.min_cols() } else { self.merge.min() })? else {
                return Ok(None);
            };
            // (Entries passed over are never copied.)
            let (k, deleted) = if C {
                let (k, v) = self.merge.sources[i].head_meta().expect("a head entry");
                (k, v.is_none())
            } else {
                let (k, v) = self.merge.sources[i].head().expect("a head entry");
                (k, v.is_none())
            };
            let uk = user_key(k);
            if self.decided.as_deref() == Some(uk) {
                // Another version of a key decided already. Past a second one, a seek past
                // all of them (with the dead ones pruned): a row updated many times.
                self.skipped += 1;
                if self.skipped >= 2 {
                    let target = order::past(uk);
                    self.merge.sources[i].advance();
                    self.prune(&target[..target.len() - 9]);
                    self.merge.seek(&target);
                } else {
                    self.merge.sources[i].advance();
                }
                continue;
            }
            let ts = key_ts(k);
            if ts > self.ts {
                // (A key not visible yet: not a deleted one.)
                self.dead = None;
                // Versions newer than the snapshot: past a second one, a seek to the newest
                // one it sees.
                if self.newer.as_deref() == Some(uk) {
                    let target = mvcc_key(uk, self.ts);
                    self.merge.sources[i].advance();
                    self.merge.seek(&target);
                } else {
                    self.newer = Some(uk.to_vec());
                    self.merge.sources[i].advance();
                }
                continue;
            }
            self.skipped = 0;
            // (The decided key's buffer is reused: no allocation per row.)
            match &mut self.decided {
                Some(d) => {
                    d.clear();
                    d.extend_from_slice(uk);
                }
                None => self.decided = Some(uk.to_vec()),
            }
            self.decided_ts = ts;
            if deleted {
                self.dead_run += 1;
                self.merge.sources[i].advance();
                // (The deletions after it in its block that need no other source: a run at
                // a time. Range deletions don't change them: they hide versions, and these
                // are hidden already.)
                let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
                let d = self.decided.as_mut().expect("decided");
                self.dead_run += self.merge.sources[i].skip_deleted::<C>(self.ts, bound, d, &mut self.decided_ts);
                continue;
            }
            if !self.rdels.is_empty()
                && let Some(r) = self.rdels.covering(uk, ts, self.ts)
            {
                // Deleted with its range; a range left out whole is passed at once. (One the
                // transaction left out itself isn't deleted for others: no hint from it.)
                if r.ts == rdel::ALL {
                    self.dead = None;
                    let end = r.end.clone();
                    self.merge.seek(&order::first(&end));
                } else {
                    self.dead_run += 1;
                    self.merge.sources[i].advance();
                }
                continue;
            }
            // (The first live key past a run of deleted ones: `dead`.)
            if let Some((d, start)) = self.dead.take()
                && self.dead_run >= dead::MIN_DEAD
            {
                d.record(&start, uk, self.ts);
            }
            return Ok(Some(i));
        }
    }

    /// Up to `max` more rows into `batch` (none: the scan is done), by reference: the values
    /// stay in the blocks holding them. Rows with out-of-line values a resolving scan puts
    /// back, and a hot range's rows, are pushed owned.
    pub fn fill_batch(&mut self, batch: &mut batch::RowBatch, max: usize) -> Result<()> {
        self.fill_batch_with(batch, max, None)
    }

    /// `fill_batch` for a reader that wants the rows of `want`'s keys alone (`batch::FillRows::
    /// fill_keyed`: a dense bitmap's scan, a few rows of every block). While one source alone
    /// has rows ahead and it is a file's block of rows (a table in L1 after its load: an
    /// analytic scan's case), only the wanted keys' rows are read: from each row `position`
    /// hands it, the scan asks for the next wanted key; in the row's block, the block's entries
    /// are walked to it and on through the block's other wanted keys, nothing else pushed
    /// (`sst::Block::run_wanted`); in the block after, the rest of this one is passed unread;
    /// further on, the source seeks to it by the file's index, the blocks between never read
    /// or decompressed. In the block the scan's range ends in, a row at a time (`Cursor::seek`
    /// to the next wanted key: the end is `head`'s check). Each row the walk begins at is
    /// `position`'s, as any row a scan hands out, and its `decided` key is the walk's when it
    /// ends. Any other shape (several sources with rows ahead, column blocks, range deletions,
    /// a hot range's rows, values put back) is `fill_batch`'s: every row, the reader's own test
    /// left to drop them.
    pub fn fill_batch_keyed(&mut self, batch: &mut batch::RowBatch, max: usize, want: &mut dyn batch::WantKeys) -> Result<()> {
        if self.rows.is_some() || self.merge.cols || self.resolve || !self.rdels.is_empty() || self.keyed_plain {
            return self.fill_batch(batch, max);
        }
        let target = batch.len() + max;
        // (The wanted key asked for last: its buffer kept from call to call.)
        let mut key = std::mem::take(&mut self.keyed);
        let r = self.fill_keyed_in(batch, target, want, &mut key);
        self.keyed = key;
        r
    }

    fn fill_keyed_in(&mut self, batch: &mut batch::RowBatch, target: usize, want: &mut dyn batch::WantKeys, key: &mut Vec<u8>) -> Result<()> {
        // What to do past the block's entries walked or the row taken.
        enum Step {
            /// On with the next row `position` hands out.
            Next,
            /// The source seeks to the wanted key in `key`.
            Seek,
            /// No key from here on is wanted.
            Done,
            /// Not a row this path reads: `fill_batch` from it.
            Rest,
        }
        // (The reader counts every row of the range: `Block::run_counted`.)
        let counts = want.counts();
        while batch.len() < target {
            let Some(i) = self.position::<false>()? else { break };
            if self.dead.is_some() {
                return self.fill_rest(batch, target);
            }
            if self.merge.rank.len() != 1 {
                // (Newer versions over the table, in L0 or the memtable: the walk with them put
                // in, else a stretch of rows read the usual way. Not for a reader that counts
                // every row: the other sources' rows aren't counted there.)
                let off = std::mem::take(&mut self.sides_off);
                if counts {
                    // (Every row the usual way: the other sources' rows passed would be counted
                    // too. So the scan's next batches.)
                    self.keyed_plain = true;
                    return self.fill_rest(batch, target);
                }
                let walked = !off && self.sides_ok(i) && self.fill_keyed_sides(i, batch, target, want, key)?;
                match walked {
                    true if self.keyed_done => {
                        self.rows = Some(Box::new(Vec::new().into_iter()));
                        break;
                    }
                    true => {}
                    false => {
                        let to = target.min(batch.len() + KEYED_STRETCH);
                        self.fill_rest(batch, to)?;
                    }
                }
                continue;
            }
            let ts = self.ts;
            let step = {
                let Cursor::Level { ssts, file, block: Some(b), block_idx, pos, end, whole, .. } = &mut self.merge.sources[i] else {
                    return self.fill_rest(batch, target);
                };
                if b.derived() {
                    return self.fill_rest(batch, target);
                }
                let k = pos.key();
                let ulen = k.len().saturating_sub(8);
                let mut next = want.next(&k[..ulen], key);
                if counts && next == Some(false) {
                    // (Every row counted: walked past every key.)
                    key.clear();
                    key.extend_from_slice(&[0xFF; 9]);
                    next = Some(true);
                }
                match next {
                    None => Step::Rest,
                    Some(false) => Step::Done,
                    // (A key before the row asked from is no answer: no seek goes back.)
                    Some(true) if key.as_slice() < &k[..ulen] => Step::Rest,
                    Some(true) => {
                        let hit = key.as_slice() == &k[..ulen];
                        // (Whether the wanted key in `key`, past this block's last, is in the
                        // block after it: then the rest of this one is passed and the scan
                        // goes on there; else the source seeks.)
                        let next_holds = |key: &[u8]| *block_idx + 1 < ssts[*file].block_count() && user_key(ssts[*file].block_last_key(*block_idx + 1)) >= key;
                        let inside = |key: &[u8]| b.last_key().is_some_and(|l| user_key(l) >= key);
                        if !hit && !inside(key) && !counts {
                            match next_holds(key) {
                                true => {
                                    b.skip_rest(pos);
                                    Step::Next
                                }
                                false => Step::Seek,
                            }
                        } else if !(*whole || end.is_empty()) {
                            // (The block the range ends in: a row at a time.)
                            match hit {
                                true => {
                                    b.push_value(pos, &k[..ulen], batch);
                                    b.step(pos);
                                    Step::Next
                                }
                                // (A row passed, counted: on to the next one.)
                                false if counts => {
                                    want.passed(1, batch.len());
                                    b.step(pos);
                                    Step::Next
                                }
                                false => Step::Seek,
                            }
                        } else {
                            if hit {
                                b.push_value(pos, &k[..ulen], batch);
                            } else if counts {
                                // (The row `position` handed out, passed.)
                                want.passed(1, batch.len());
                            }
                            let decided = self.decided.get_or_insert_with(Vec::new);
                            let w = match counts {
                                true => b.run_counted(pos, ts, target - batch.len(), want, key, batch, decided, &mut self.decided_ts),
                                false => b.run_wanted(pos, ts, target - batch.len(), want, key, batch, decided, &mut self.decided_ts),
                            };
                            match w {
                                None if hit => {
                                    b.step(pos);
                                    Step::Next
                                }
                                None => Step::Rest,
                                Some(w) if w.done => Step::Done,
                                // (At the block's end: on to the block that holds the next
                                // wanted key, when the keys' reader can say which that is.)
                                Some(_) if pos.index() >= b.len() && !counts => {
                                    let known = match key.as_slice() == decided.as_slice() {
                                        true => want.after(decided, key),
                                        false => Some(true),
                                    };
                                    match known {
                                        Some(false) => Step::Done,
                                        Some(true) if !next_holds(key) => Step::Seek,
                                        _ => Step::Next,
                                    }
                                }
                                Some(_) => Step::Next,
                            }
                        }
                    }
                }
            };
            match step {
                Step::Next => {}
                Step::Seek => {
                    // (The key's newest version at or before the snapshot, or what follows it.)
                    key.extend_from_slice(&(!ts).to_be_bytes());
                    self.merge.sources[i].seek(key);
                }
                // (The scan is done, as one whose rows were all read.)
                Step::Done => {
                    self.rows = Some(Box::new(Vec::new().into_iter()));
                    break;
                }
                Step::Rest => return self.fill_rest(batch, target),
            }
        }
        Ok(())
    }

    /// `fill_keyed_in` where other sources than `i`, the oldest (the table in L1), have rows of
    /// the range (`sides_ok`): `i`'s blocks walked to the wanted keys (`sst::Block::run_wanted`)
    /// from the head `position` handed out, and after each block the other sources' entries of
    /// the wanted keys among those walked put in (`sst::Sides::apply_keyed`: a newer version of a
    /// row replaces its value, a row of a key the table lacks goes in, others passed), on through
    /// `i`'s next blocks while the other sources' entries at hand last. Not in a block the
    /// sources' limit or the scan's end falls in. Then each source is past what was walked or
    /// put in and the merge ranks them again. False: not done (nothing read).
    #[inline(never)]
    fn fill_keyed_sides(&mut self, i: usize, batch: &mut batch::RowBatch, target: usize, want: &mut dyn batch::WantKeys, key: &mut Vec<u8>) -> Result<bool> {
        let ts = self.ts;
        let Merge { sources, rank, end, cur, .. } = &mut self.merge;
        let (others, src) = sources.split_at_mut(i);
        let src = &mut src[0];
        let usable = |c: &Cursor, sides: &sst::Sides| matches!(c, Cursor::Level { block: Some(b), end, whole, .. } if !b.derived() && (*whole || end.is_empty()) && sides.limit_in(b).is_none());
        let decided = self.decided.get_or_insert_with(Vec::new);
        let decided_ts = &mut self.decided_ts;
        let mut done = false;
        let (left, undone, walked) = {
            let others = &*others;
            let Some(mut sides) = sst::Sides::new(ts, false, (!end.is_empty()).then_some(end.as_slice())) else { return Ok(false) };
            for &j in &rank[1..] {
                let ok = match &others[j] {
                    Cursor::Level { ssts, file, block: Some(ob), block_idx, pos, .. } if pos.index() < ob.len() => {
                        let more = *block_idx + 1 < ssts[*file].block_count() || *file + 1 < ssts.len();
                        let buf = batch.buf_index(ob.bytes());
                        sides.file(ob, pos, buf, more)
                    }
                    Cursor::Mem { buf, done, .. } => sides.mem(&buf.keys, &buf.ents[buf.at..], !*done),
                    Cursor::Level { .. } => false,
                };
                if !ok {
                    return Ok(false);
                }
            }
            if !usable(src, &sides) {
                return Ok(false);
            }
            sides.start();
            let mut first = true;
            let mut walked = 0;
            let mut scratch = Vec::new();
            while let Cursor::Level { ssts, file, block: Some(b), pos, .. } = &mut *src {
                let f = &ssts[*file].meta;
                sides.base_max = f.max_ts.max(f.commit_ts.unwrap_or(0));
                let k = pos.key();
                if k.len() < 8 {
                    break;
                }
                let (uk, kts) = (&k[..k.len() - 8], key_ts(k));
                match want.next(uk, key) {
                    Some(false) => {
                        done = true;
                        break;
                    }
                    Some(true) if key.as_slice() >= uk => {}
                    _ => break,
                }
                // (Keys the walk's buffers hold.)
                if uk.len() > 32 || key.len() > 32 {
                    break;
                }
                let r0 = batch.len();
                // (The block's first entry, a row `position` handed out, or the first of a
                // block walked on to: an older version of the key decided last, passed.)
                let hit = key.as_slice() == uk && (first || uk != decided.as_slice());
                if hit {
                    if kts > ts || batch.len() >= target {
                        break;
                    }
                    match b.value_ref_plain(pos) {
                        Some(_) => b.push_value(pos, uk, batch),
                        None if b.has_value(pos) => break,
                        None => {}
                    }
                    decided.clear();
                    decided.extend_from_slice(uk);
                    *decided_ts = kts;
                }
                first = false;
                let Some(w) = b.run_wanted(pos, ts, target - batch.len(), want, key, batch, decided, decided_ts) else {
                    // (Not walked after all: the head taken back, for the merge.)
                    batch.truncate(r0);
                    break;
                };
                walked += 1;
                done = w.done;
                // (The keys walked: up to the entry the walk stopped on, or all of the block; with
                // that entry's key when it is the one taken last, an older version of it next: the
                // walk ends when the batch is full, right after a row.)
                let upto: (Vec<u8>, bool) = match pos.index() < b.len() {
                    true => {
                        let u = user_key(pos.key());
                        (u.to_vec(), u == decided.as_slice())
                    }
                    false => (user_key(b.last_key().expect("a block's last key")).to_vec(), true),
                };
                sides.apply_keyed(b, pos, batch, r0, target, (&upto.0, upto.1), want, &mut scratch);
                if done || sides.undone || batch.len() >= target || !src.block_done() {
                    break;
                }
                src.fill()?;
                if src.head().is_none() || !usable(src, &sides) {
                    break;
                }
            }
            (sides.left(), sides.undone, walked)
        };
        if walked == 0 && !done {
            return Ok(false);
        }
        self.keyed_done = done && !undone;
        self.sides_off = undone;
        if undone {
            // (Rows were taken back: the key decided before them isn't known.)
            if let Some(d) = &mut self.decided {
                d.clear();
            }
            self.decided_ts = u64::MAX;
        }
        for (&j, l) in rank[1..].iter().zip(&left) {
            match (&mut others[j], l) {
                (Cursor::Level { block: Some(ob), pos, .. }, sst::SideLeft::File(Some(l))) => l.put(ob, pos),
                (Cursor::Mem { buf, .. }, sst::SideLeft::Mem(n)) => buf.skip(*n),
                _ => {}
            }
        }
        *cur = None;
        Ok(true)
    }

    /// `fill_batch` up to `target` rows in all, from the head `position` just handed out and
    /// `fill_batch_keyed` didn't take: left at the head for `fill_batch`'s own `position`,
    /// which finds it again, not as a key decided already (its row would be passed as an
    /// older version of itself).
    fn fill_rest(&mut self, batch: &mut batch::RowBatch, target: usize) -> Result<()> {
        if let Some(d) = &mut self.decided {
            d.clear();
        }
        self.fill_batch(batch, target - batch.len())
    }

    /// `fill_batch` of a raw scan whose reader puts rows' out-of-line values back itself
    /// (`put_back`, by key: `TxnScan`'s source of values): such a row only as the first of
    /// a call, owned, so values are read only for the rows a reader takes (it stops the
    /// call's batch otherwise).
    pub fn fill_batch_with(
        &mut self,
        batch: &mut batch::RowBatch,
        max: usize,
        put_back: Option<&mut dyn FnMut(&[u8], Bytes) -> Result<Bytes>>,
    ) -> Result<()> {
        match self.merge.cols {
            false => self.fill_batch_rows(batch, max, put_back),
            true => self.fill_batch_cols(batch, max, put_back, None),
        }
    }

    /// `fill_batch` for a reader that reads nothing of the rows (a bare `count(*)`): how many
    /// rows it would hand out, up to `max`, none pushed. Where the next row is the head of a
    /// row block (a table's, or an index's with derived values) whose every entry is in the range and before every other source's head, the
    /// block's rows after it are counted where they lie (`sst::Block::run_count`: no key made);
    /// any other row goes `fill_batch`'s way into `scratch` (up to `COUNT_SOME` at a time),
    /// counted there. A scan with column blocks among its sources: `fill_count_cols`.
    pub fn fill_count(&mut self, scratch: &mut batch::RowBatch, max: usize) -> Result<usize> {
        const COUNT_SOME: usize = 256;
        scratch.clear();
        if self.rows.is_some() || !self.rdels.is_empty() {
            self.fill_batch(scratch, max)?;
            return Ok(scratch.len());
        }
        if self.merge.cols {
            return self.fill_count_cols(scratch, max);
        }
        let mut n = 0;
        while n < max {
            let Some(i) = self.position::<false>()? else { break };
            let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
            if let Cursor::Level { block: Some(b), pos, end, whole, .. } = &mut self.merge.sources[i]
                && !b.is_cols()
                && (*whole || end.is_empty())
                && bound.is_none_or(|x| b.last_key().is_some_and(|l| order::cmp(l, x).is_lt()))
            {
                let d = self.decided.get_or_insert_with(Vec::new);
                n += 1 + b.run_count(pos, self.ts, max - n - 1, d, &mut self.decided_ts);
                continue;
            }
            // (Left at the head for `fill_batch`'s own `position`, which finds it again: not as
            // a key decided already, `fill_rest`.)
            if let Some(d) = &mut self.decided {
                d.clear();
            }
            self.fill_batch(scratch, (max - n).min(COUNT_SOME))?;
            if scratch.is_empty() {
                break;
            }
            n += scratch.len();
            scratch.clear();
        }
        Ok(n)
    }

    /// `fill_count` of a scan with column blocks among its sources (storage format 5): its heads
    /// found as `fill_batch_lazy` finds them (`position::<true>`: no row made for a column block's
    /// entry), a block's rows after its head counted from its entries (`sst::Block::run_count`: a
    /// column block keeps a row block's entries, restarts and trailer, and holds no deletion and
    /// no value stored out of line), any other row filled with the column blocks' rows left
    /// unmade (`fill_batch_lazy` into rows dropped unmade) and counted. (`fill_count`'s copy, so
    /// format 4's keeps its form; a fix to one is a fix to both.)
    #[cold]
    #[inline(never)]
    fn fill_count_cols(&mut self, scratch: &mut batch::RowBatch, max: usize) -> Result<usize> {
        const COUNT_SOME: usize = 256;
        let mut unmade = batch::LazyRows::default();
        let mut n = 0;
        while n < max {
            let Some(i) = self.position::<true>()? else { break };
            let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
            if let Cursor::Level { block: Some(b), pos, end, whole, .. } = &mut self.merge.sources[i]
                && (*whole || end.is_empty())
                && bound.is_none_or(|x| b.last_key().is_some_and(|l| order::cmp(l, x).is_lt()))
            {
                let d = self.decided.get_or_insert_with(Vec::new);
                n += 1 + b.run_count(pos, self.ts, max - n - 1, d, &mut self.decided_ts);
                continue;
            }
            // (Left at the head for the fill's own `position`, as `fill_count`'s.)
            if let Some(d) = &mut self.decided {
                d.clear();
            }
            unmade.clear();
            self.fill_batch_in::<true>(scratch, (max - n).min(COUNT_SOME), None, Some(&mut unmade))?;
            if scratch.is_empty() {
                break;
            }
            n += scratch.len();
            scratch.clear();
        }
        COUNT_COLS.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(n)
    }

    /// `fill_batch` for a reader that reads the rows' values but no key (`batch::FillRows::
    /// fill_values`: a scan's batch decoding columns, `parscan::Pre`): the same rows, in the
    /// same order, up to `max`. Where the next row is the head of a table's row block whose every
    /// entry is in the range and before every other source's head, its head is pushed with its
    /// key and the block's rows after it as their values alone (`sst::Block::run_values`: no key
    /// made; a value stored out of line stops it, and comes with its key). Any other row goes
    /// `fill_batch`'s way, with its key.
    pub fn fill_values(&mut self, batch: &mut batch::RowBatch, max: usize) -> Result<()> {
        const SOME: usize = 256;
        if self.rows.is_some() || self.merge.cols || !self.rdels.is_empty() || self.resolve {
            return self.fill_batch(batch, max);
        }
        let target = batch.len() + max;
        while batch.len() < target {
            let Some(i) = self.position::<false>()? else { break };
            let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
            let c = &mut self.merge.sources[i];
            let head = c.head().map(|(k, v)| (k.len().saturating_sub(8), v.is_some_and(toast::has_external)));
            if let Some((ulen, false)) = head
                && let Cursor::Level { block: Some(b), end, whole, .. } = &*c
                && !b.is_cols()
                && !b.derived()
                && (*whole || end.is_empty())
                && bound.is_none_or(|x| b.last_key().is_some_and(|l| order::cmp(l, x).is_lt()))
            {
                c.push_head::<false>(ulen, batch, None);
                let Cursor::Level { block: Some(b), pos, .. } = c else { unreachable!("a level's block") };
                let buf = batch.buf_index(b.bytes());
                let d = self.decided.get_or_insert_with(Vec::new);
                b.run_values(pos, self.ts, target - batch.len(), batch, buf, d, &mut self.decided_ts);
                continue;
            }
            // (Left at the head for `fill_batch`'s own `position`, which finds it again: not as
            // a key decided already, `fill_rest`.)
            if let Some(d) = &mut self.decided {
                d.clear();
            }
            let n = batch.len();
            self.fill_batch(batch, (target - batch.len()).min(SOME))?;
            if batch.len() == n {
                break;
            }
        }
        Ok(())
    }

    /// `fill_batch_with` of a scan without column blocks: its code as before format 5 (a
    /// function of its own, so the branch to the column blocks' instance changes none of it).
    #[inline(never)]
    fn fill_batch_rows(
        &mut self,
        batch: &mut batch::RowBatch,
        max: usize,
        put_back: Option<&mut dyn FnMut(&[u8], Bytes) -> Result<Bytes>>,
    ) -> Result<()> {
        self.fill_batch_in::<false>(batch, max, put_back, None)
    }

    /// `fill_batch_with`, the rows of column blocks (format 5) left unmade, noted in `lazy`
    /// (`FillRows::fill_lazy`).
    pub fn fill_batch_lazy(
        &mut self,
        batch: &mut batch::RowBatch,
        max: usize,
        put_back: Option<&mut dyn FnMut(&[u8], Bytes) -> Result<Bytes>>,
        lazy: &mut batch::LazyRows,
    ) -> Result<()> {
        // (Its own way even without column blocks: `fill_batch_with` keeps its callers.)
        self.fill_batch_cols(batch, max, put_back, Some(lazy))
    }

    /// `fill_batch_with` of a scan with column blocks among its sources: their rows left
    /// unmade into `lazy`, or (None) made at the end.
    #[cold]
    #[inline(never)]
    fn fill_batch_cols(
        &mut self,
        batch: &mut batch::RowBatch,
        max: usize,
        put_back: Option<&mut dyn FnMut(&[u8], Bytes) -> Result<Bytes>>,
        lazy: Option<&mut batch::LazyRows>,
    ) -> Result<()> {
        match lazy {
            Some(l) => self.fill_batch_in::<true>(batch, max, put_back, Some(l)),
            None => {
                let mut l = batch::LazyRows::default();
                let r = self.fill_batch_in::<true>(batch, max, put_back, Some(&mut l));
                if !l.is_empty() {
                    l.make_cols_with(batch, 0, |_| true, self.read_mask.as_deref());
                }
                r
            }
        }
    }

    /// `fill_batch_with`'s loop, of a scan with column blocks among its sources (`C`: their
    /// rows into `lazy`) or without (as before format 5).
    #[inline(always)]
    fn fill_batch_in<const C: bool>(
        &mut self,
        batch: &mut batch::RowBatch,
        max: usize,
        mut put_back: Option<&mut dyn FnMut(&[u8], Bytes) -> Result<Bytes>>,
        mut lazy: Option<&mut batch::LazyRows>,
    ) -> Result<()> {
        let (first, target) = (batch.len(), batch.len() + max);
        let resolve = self.resolve || put_back.is_some();
        if let Some(rows) = &mut self.rows {
            // (A hot range's rows, their keys shared with its chains: none copied.)
            while batch.len() < target {
                let Some((k, v)) = rows.as_slice().first() else { break };
                let external = resolve && toast::has_external(v);
                if external && put_back.is_some() && batch.len() > first && !self.rdels.holds(k) {
                    break;
                }
                let Some((k, v)) = rows.next() else { break };
                if self.rdels.holds(&k) {
                    continue;
                }
                let v = match (external, &mut put_back) {
                    (false, _) => v,
                    (true, Some(f)) => f(&k, v)?,
                    (true, None) => toast::resolve(&self._view, &k, v, self.ts)?,
                };
                batch.push(&k, v);
            }
            return Ok(());
        }
        while batch.len() < target {
            let Some(i) = self.position::<C>()? else {
                break;
            };
            let c = &mut self.merge.sources[i];
            let (k, ext) = if C {
                let (k, v) = c.head_meta().expect("a head entry");
                (k, resolve && v == Some(true))
            } else {
                let (k, v) = c.head().expect("a head entry");
                (k, resolve && v.is_some_and(toast::has_external))
            };
            if ext {
                if put_back.is_some() && batch.len() > first {
                    // (Left at the head for the next call, which `position` finds again: not
                    // as a key decided already.)
                    if let Some(d) = &mut self.decided {
                        d.clear();
                    }
                    break;
                }
                let (mut k, v) = c.take();
                k.truncate(k.len().saturating_sub(8));
                let v = v.expect("a value");
                let v = match &mut put_back {
                    Some(f) => f(&k, v)?,
                    None => toast::resolve(&self._view, &k, v, self.ts)?,
                };
                batch.push(&k, v);
                continue;
            }
            let ulen = k.len().saturating_sub(8);
            // (Storage format 5: a reader that wants the rows of some keys alone, `LazyRows::
            // want`. A column block's rows from the head on are passed by its key column.)
            if C && lazy.as_deref().is_some_and(batch::LazyRows::wants) && self.pass_keys(i, batch, target, lazy.as_deref_mut().expect("lazy rows")) {
                continue;
            }
            // (Two sources or more with a head: their blocks may interleave.)
            if self.rdels.is_empty() && self.merge.rank.len() > 1 && self.zip_ok && self.zip(resolve, batch, target - batch.len()) {
                continue;
            }
            let c = &mut self.merge.sources[i];
            c.push_head::<C>(ulen, batch, lazy.as_deref_mut());
            // (The rows after it in its block that need no other source: a block at a time;
            // under range deletions a row at a time, each checked.)
            if !self.rdels.is_empty() {
                c.advance();
                continue;
            }
            // (One other source, a file's block over `i`'s: its entries taken in the runs' loop
            // where they are, no list made.)
            let off = std::mem::take(&mut self.sides_off);
            if !C && !off && self.sides_ok(i) && self.sides(i, resolve, batch, target)? {
                continue;
            }
            // (A column block's run with the other sources' entries ahead as a list, `gather`'s: out
            // of line, the whole of it (`Scan::gathered_cols`). The loop below is then the one a column
            // block's fill had before column runs took a list.)
            if C && self.merge.bounded && self.gathered_cols(i, resolve, batch, target, lazy.as_deref_mut())? {
                continue;
            }
            // (The other sources' entries ahead in the range, taken in the run's loop.)
            // (A row block's only here: a column block's take them above.)
            let gathered = !C && self.merge.bounded && self.gather(i, resolve, batch)?;
            let mut pushed = true;
            loop {
                let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
                let ov = match gathered {
                    true => self.ov.as_deref_mut().map(|o| &mut o.0),
                    false => None,
                };
                let (n, last) = self.merge.sources[i].run_into::<C, sst::Overlay>(self.ts, bound, resolve, batch, target - batch.len(), !self.zip_ok, ov, pushed, lazy.as_deref_mut());
                if pushed || n > 0 {
                    self.zip_ok = n < ZIP_RUN;
                }
                if n > 0 {
                    let d = self.decided.get_or_insert_with(Vec::new);
                    d.clear();
                    d.extend_from_slice(batch.last_key().expect("a row"));
                    self.decided_ts = last;
                }
                // (With the list, the run goes on into the source's next block: the list is
                // gathered once for the blocks its entries are in, the others not moved till
                // the run ends.)
                let c = &mut self.merge.sources[i];
                if !gathered || batch.len() >= target || !c.block_done() {
                    break;
                }
                c.fill()?;
                if c.head().is_none() {
                    break;
                }
                pushed = false;
            }
            if gathered {
                self.ungather::<C>(i)?;
                continue;
            }
            // (The other source's head the run stopped at: a newer version or a new key, taken
            // here.)
            // (Not with column blocks: it reads the head's value and pushes it as a row.)
            if !C && self.merge.rank.len() == 2 && batch.len() < target {
                self.overlay(i, resolve, batch)?;
            }
        }
        Ok(())
    }

    /// With source `i`'s head the scan's next row (`position`) and a reader that wants the rows
    /// of some keys alone (`lazy`'s `want`): where the head's block is a column block every one
    /// of whose rows from the head on the scan would hand out next (`Block::wanted_rows`: one
    /// version a key, none newer than the scan's; the block whole below the scan's end and
    /// below every other source's head, no range deletion), those of them the reader wants go
    /// into `batch` unmade, found by the key column, and the cursor past the block: the rows
    /// between are never walked, only counted (`LazyRows::pass`). False, nothing done: not such
    /// a block (its rows go the runs' way, all of them: the reader tells them apart), or more
    /// wanted rows than the batch has room for.
    #[cold]
    #[inline(never)]
    fn pass_keys(&mut self, i: usize, batch: &mut batch::RowBatch, target: usize, lazy: &mut batch::LazyRows) -> bool {
        if !self.rdels.is_empty() {
            return false;
        }
        let m = &mut self.merge;
        let bound = m.bounded.then_some(m.bound.as_slice());
        let Cursor::Level { block: Some(b), pos, end, whole, .. } = &mut m.sources[i] else { return false };
        if !(*whole || end.is_empty()) {
            return false;
        }
        let Some(last) = b.last_key().filter(|k| k.len() >= 8) else { return false };
        // (Another source's head at or before the block's last key: its entries come between
        // the block's rows, or are other versions of them.)
        if bound.is_some_and(|x| user_key(x) <= user_key(last)) {
            return false;
        }
        let from = pos.index();
        let mut rows = std::mem::take(&mut lazy.found);
        rows.clear();
        let ok = match lazy.want_mut() {
            Some(w) => b.wanted_rows(from, self.ts, w, target - batch.len(), &mut rows),
            None => false,
        };
        if ok {
            let first = batch.len();
            let mut key = std::mem::take(&mut self.keyed);
            if !rows.is_empty() && !b.push_cols(&rows, pos, lazy.buf_of(batch, b), batch, lazy, &mut key) {
                let buf = lazy.buf_of(batch, b);
                for &r in &rows {
                    // (The row after the last one taken: a step, not a restart's walk.)
                    match r as usize - pos.index() {
                        0 => {}
                        1 => b.step(pos),
                        _ => b.at_col(r as usize, pos),
                    }
                    b.push_col(pos, user_key(pos.key()), buf, batch, lazy);
                }
            }
            self.keyed = key;
            match lazy.placed() {
                false => lazy.pass((b.len() - from - rows.len()) as u64),
                // (Each run of rows passed noted before the wanted row after it, the last one
                // after the batch's last row.)
                true => {
                    let mut prev = from;
                    for (j, &r) in rows.iter().enumerate() {
                        if r as usize > prev {
                            lazy.gap(first + j, r as usize - prev);
                        }
                        prev = r as usize + 1;
                    }
                    if b.len() > prev {
                        lazy.gap(batch.len(), b.len() - prev);
                    }
                }
            }
            // (As after a run to the block's end: its last key decided, so another version of
            // it at the next block's head is passed.)
            let d = self.decided.get_or_insert_with(Vec::new);
            d.clear();
            d.extend_from_slice(user_key(last));
            self.decided_ts = key_ts(last);
            b.at_col(b.len(), pos);
        }
        lazy.found = rows;
        // (Past the block, where the next wanted key lies beyond the block after it and the
        // reader counts no row it doesn't take (`LazyRows::want_skipping`): the source seeks to
        // it by the file's index, the blocks between never read, as format 4's keyed fill does
        // (`fill_keyed_in`). One source of rows alone, as there.)
        if ok
            && self.merge.rank.len() == 1
            && self.dead.is_none()
            && let Some(mut key) = self.wanted_past(i, lazy)
        {
            key.extend_from_slice(&(!self.ts).to_be_bytes());
            self.merge.sources[i].seek(&key);
        }
        ok
    }

    /// After `pass_keys` passed source `i`'s block: the next key its reader wants (`Want::at`,
    /// past the block's keys), where it lies beyond the block after this one in the file
    /// (None: it doesn't, or no key is left, or the keys aren't of a form a key is made from,
    /// or the reader counts the rows passed over: `Want::skip`).
    fn wanted_past(&self, i: usize, lazy: &mut batch::LazyRows) -> Option<Vec<u8>> {
        let w = lazy.want_mut().filter(|w| w.skip)?;
        let (prefix, len) = w.keys.form();
        let word = *w.keys.words().get(w.at)?;
        let nb = len.checked_sub(8).filter(|n| *n <= 16)?;
        let mut key = Vec::with_capacity(len + 8);
        key.extend_from_slice(&prefix.to_ne_bytes());
        key.extend_from_slice(&word.to_be_bytes()[..nb]);
        let Cursor::Level { ssts, file, block_idx, .. } = &self.merge.sources[i] else { return None };
        let f = ssts.get(*file)?;
        let next_holds = *block_idx + 1 < f.block_count() && user_key(f.block_last_key(*block_idx + 1)) >= key.as_slice();
        (!next_holds).then_some(key)
    }

    /// For a scan with column blocks among its sources: `gather`'s list for source `i`'s block of
    /// columns, and, where there is one, the block's rows after the head taken with it (`Cursor::
    /// run_into_cols_ov`), on into the source's next blocks while the list lasts, the sources then
    /// moved and ranked again (`ungather::<true>`). False, nothing done: no list. Out of line, the
    /// whole of it: in `fill_batch_in`'s loop it took `gather` out of a row block's fill (format 4's
    /// code changed) and grew a column block's 1.1 kB (TPC-H q01 +0.12% in format 5).
    #[cold]
    #[inline(never)]
    fn gathered_cols(&mut self, i: usize, resolve: bool, batch: &mut batch::RowBatch, target: usize, mut lazy: Option<&mut batch::LazyRows>) -> Result<bool> {
        if !self.gather(i, resolve, batch)? {
            return Ok(false);
        }
        let mut pushed = true;
        loop {
            let bound = self.merge.bounded.then_some(self.merge.bound.as_slice());
            let ov = self.ov.as_deref_mut().map(|o| &mut o.0);
            let (n, last) = self.merge.sources[i].run_into::<true, sst::Overlay>(self.ts, bound, resolve, batch, target - batch.len(), !self.zip_ok, ov, pushed, lazy.as_deref_mut());
            if pushed || n > 0 {
                self.zip_ok = n < ZIP_RUN;
            }
            if n > 0 {
                let d = self.decided.get_or_insert_with(Vec::new);
                d.clear();
                d.extend_from_slice(batch.last_key().expect("a row"));
                self.decided_ts = last;
            }
            // (The run goes on into the source's next block while the list lasts.)
            let c = &mut self.merge.sources[i];
            if batch.len() >= target || !c.block_done() {
                break;
            }
            c.fill()?;
            // (A column block's head by its key: `head` would make the block's rows.)
            if c.head_meta().is_none() {
                break;
            }
            pushed = false;
        }
        self.ungather::<true>(i)?;
        Ok(true)
    }

    /// The entries of the sources ranked after `i` from their heads on, read without moving the
    /// sources, into the overlay list the runs of `i`'s blocks take in their loop (`sst::Overlay`),
    /// their values referenced from `batch`. Each source's are read up to the end of what it has
    /// at hand (a file's block, a memtable's buffer read on to its full size), at most `OV_MAX`
    /// in all: past that the run stops (the list's limit), as it does at the scan's end. Only
    /// once the others' next entry is in `i`'s block. False (no list): `i` isn't the oldest
    /// source's block of rows, or an entry is what a run can't take (a deletion, an out-of-line
    /// value under `resolve`, a derived value, a long key), or range deletions or a dead-range
    /// hint want `position`.
    #[inline(always)]
    fn gather(&mut self, i: usize, resolve: bool, batch: &mut batch::RowBatch) -> Result<bool> {
        let m = &self.merge;
        // (Only the oldest source's blocks: the others' entries over them are the newer versions
        // of a few of their rows. A newer file's block, whose range spans many of the oldest
        // source's rows, takes the next of those as its run's stop instead.)
        if !self.rdels.is_empty()
            || self.dead.is_some()
            || m.cur != Some(i)
            || m.rank.first() != Some(&i)
            || i + 1 != m.sources.len()
            || m.sources.len() > OV_SOURCES
        {
            return Ok(false);
        }
        let Cursor::Level { block: Some(b), .. } = &m.sources[i] else { return Ok(false) };
        let Some(last) = b.last_key() else { return Ok(false) };
        // (Not before the block the others' next entry is in: up to there the run needs no
        // stop.)
        if b.derived() || order::cmp(&m.bound, last).is_gt() {
            return Ok(false);
        }
        // (A memtable's buffer read on to its full size first: the list ends where it does.)
        for r in 1..self.merge.rank.len() {
            let j = self.merge.rank[r];
            self.merge.sources[j].top_up();
        }
        let m = &self.merge;
        let Cursor::Level { end, .. } = &m.sources[i] else { return Ok(false) };
        let ov = self.ov.get_or_insert_with(Default::default);
        let (list, peeked) = (&mut ov.0, &mut ov.1);
        list.clear();
        let mut np = 0;
        if !end.is_empty() && !list.limit_at_user(end) {
            return Ok(false);
        }
        for &j in &m.rank[1..] {
            list.next_source();
            match &m.sources[j] {
                Cursor::Mem { buf, done, .. } => {
                    let mut all = true;
                    // (Its entries are those of the scan's range.)
                    for (k, v) in buf.iter() {
                        if list.len() >= OV_MAX {
                            if !list.limit_at(k) {
                                return Ok(false);
                            }
                            all = false;
                            break;
                        }
                        let Some(v) = v else { return Ok(false) };
                        if !sst::Overlay::fits(k) || (resolve && toast::has_external(v)) {
                            return Ok(false);
                        }
                        let bi = batch.buf_index(v);
                        list.push(k, j, bi, 0, v.len(), key_ts(k) <= self.ts);
                    }
                    // (Past its buffered entries, the memtable's next ones aren't read yet.)
                    if all && !*done && let Some(k) = buf.back_key() && !list.limit_at(k) {
                        return Ok(false);
                    }
                }
                Cursor::Level { block: Some(lb), pos, .. } => {
                    // (A newer source's block of columns has no value bytes to point at: never one
                    // in a list, L0's files being of plain blocks.)
                    if lb.derived() || lb.is_cols() {
                        return Ok(false);
                    }
                    if peeked.len() <= np {
                        peeked.push((0, sst::BlockPos::default(), 0));
                    }
                    let (src, at, count) = &mut peeked[np];
                    np += 1;
                    at.clone_from(pos);
                    (*src, *count) = (j, 0);
                    let bi = batch.buf_index(lb.bytes());
                    let mut all = true;
                    while at.index() < lb.len() {
                        let k = at.key();
                        if list.past_limit(k) {
                            all = false;
                            break;
                        }
                        if list.len() >= OV_MAX {
                            if !list.limit_at(k) {
                                return Ok(false);
                            }
                            all = false;
                            break;
                        }
                        let Some((off, len)) = lb.value_span(at).map(|(o, n)| (o as usize, n as usize)) else { return Ok(false) };
                        if !sst::Overlay::fits(k) || (resolve && toast::has_external(&lb.bytes()[off..off + len])) {
                            return Ok(false);
                        }
                        list.push(k, j, bi, off, len, key_ts(k) <= self.ts);
                        *count += 1;
                        lb.step(at);
                    }
                    // (Past its block, the file's next one isn't read yet.)
                    if all && at.index() >= lb.len() && let Some(l) = lb.last_key() && !list.limit_at(l) {
                        return Ok(false);
                    }
                }
                Cursor::Level { .. } => return Ok(false),
            }
        }
        peeked.truncate(np);
        list.finish();
        Ok(!list.is_empty())
    }

    /// With `i` ranked first (the merge's oldest source: the table in L1, or the oldest L0 file
    /// without L1) and its head pushed as `batch`'s last row: its blocks' rows from there on as
    /// runs without a stop take them, and the other ranked sources' entries among them put into
    /// the batch after each block's (`sst::Block::run_patched`, `sst::Sides`: files' blocks and
    /// memtables' buffers read where they are, no list made of them, no key of the block
    /// compared with theirs). On through `i`'s next blocks while the others' entries at hand
    /// last, up to `target` rows. Then each source is past what was taken or passed, and the
    /// merge ranks its sources again. False (nothing done): a block of derived values, a key too
    /// long for a run's buffers, more sources than `sst::SIDES_MAX`.
    #[inline(never)]
    fn sides(&mut self, i: usize, resolve: bool, batch: &mut batch::RowBatch, target: usize) -> Result<bool> {
        #[cfg(test)]
        if NO_SIDES.get() {
            return Ok(false);
        }
        let ts = self.ts;
        let Merge { sources, rank, end, cur, .. } = &mut self.merge;
        let (others, src) = sources.split_at_mut(i);
        let src = &mut src[0];
        if !matches!(&*src, Cursor::Level { block: Some(b), .. } if !b.derived()) {
            return Ok(false);
        }
        let first = batch.len();
        let (left, taken, undone, last) = {
            let others = &*others;
            let Some(mut sides) = sst::Sides::new(ts, resolve, (!end.is_empty()).then_some(end.as_slice())) else { return Ok(false) };
            for &j in &rank[1..] {
                let ok = match &others[j] {
                    Cursor::Level { ssts, file, block: Some(ob), block_idx, pos, .. } if pos.index() < ob.len() => {
                        let more = *block_idx + 1 < ssts[*file].block_count() || *file + 1 < ssts.len();
                        let buf = batch.buf_index(ob.bytes());
                        sides.file(ob, pos, buf, more)
                    }
                    Cursor::Mem { buf, done, .. } => sides.mem(&buf.keys, &buf.ents[buf.at..], !*done),
                    Cursor::Level { .. } => false,
                };
                if !ok {
                    return Ok(false);
                }
            }
            sides.start();
            sides.last = self.decided_ts;
            let mut pushed = true;
            while let Cursor::Level { ssts, file, block: Some(b), pos, .. } = &mut *src {
                if b.derived() {
                    break;
                }
                if !pushed {
                    // (The next block's first entry, when it is a row a run takes before the
                    // limit: pushed as its block's head, the others' entries around it put in
                    // after as among the rest.)
                    let k = pos.key();
                    if k.len() < 8 || !sides.before_limit(k) {
                        break;
                    }
                    let (uk, kts) = (user_key(k), key_ts(k));
                    if kts > ts || batch.last_key() == Some(uk) {
                        break;
                    }
                    let Some(v) = b.value_ref_plain(pos) else { break };
                    if resolve && toast::has_external(v) {
                        break;
                    }
                    b.push_value(pos, uk, batch);
                    sides.last = kts;
                }
                let f = &ssts[*file].meta;
                sides.base_max = f.max_ts.max(f.commit_ts.unwrap_or(0));
                b.run_patched(pos, ts, target, resolve, batch, &mut sides);
                if sides.undone || batch.len() >= target || !src.block_done() {
                    break;
                }
                src.fill()?;
                if src.head().is_none() {
                    break;
                }
                pushed = false;
            }
            (sides.left(), sides.taken as usize, sides.undone, sides.last)
        };
        // (The last row is the key decided last: every entry up to it was taken or passed.
        // After rows were taken back, the row before them, its version not known: nothing is
        // pruned by it.)
        match batch.last_key() {
            Some(k) => {
                let d = self.decided.get_or_insert_with(Vec::new);
                d.clear();
                d.extend_from_slice(k);
            }
            None => {
                if let Some(d) = &mut self.decided {
                    d.clear();
                }
            }
        }
        self.decided_ts = if undone { u64::MAX } else { last };
        self.sides_off = undone;
        // (Sources taking turns every few rows go faster zipped; a newer version every few
        // dozen rows as these runs.)
        self.zip_ok = batch.len().saturating_sub(first) < ZIP_RUN * (taken + 1);
        #[cfg(test)]
        SIDE_TAKEN.fetch_add(taken as u64, Ordering::Relaxed);
        for (&j, l) in rank[1..].iter().zip(&left) {
            match (&mut others[j], l) {
                (Cursor::Level { block: Some(ob), pos, .. }, sst::SideLeft::File(Some(l))) => l.put(ob, pos),
                (Cursor::Mem { buf, .. }, sst::SideLeft::Mem(n)) => buf.skip(*n),
                _ => {}
            }
        }
        // (The ranks are made again at the next `min`.)
        *cur = None;
        Ok(true)
    }

    /// `sides`' conditions of the merge's shape, checked where it is called: `i` ranked first and
    /// the oldest, other sources ranked after it; no range deletions, no dead-range hint looked
    /// for.
    #[inline(always)]
    fn sides_ok(&self, i: usize) -> bool {
        let m = &self.merge;
        m.rank.len() >= 2 && i + 1 == m.sources.len() && m.cur == Some(i) && m.rank[0] == i && m.bounded && self.rdels.is_empty() && self.dead.is_none()
    }

    /// After a run with the overlay list (`gather`): each source past its entries the run took
    /// or passed (a file's at the position its block was read to, when it took all it read),
    /// and the sources ranked again. `C`: by their heads' keys (`head_key`: a column block's row
    /// not made, as `position::<true>` ranks them).
    fn ungather<const C: bool>(&mut self, i: usize) -> Result<()> {
        let m = &mut self.merge;
        let (list, peeked) = {
            let o = self.ov.as_ref().expect("a list");
            (&o.0, &o.1)
        };
        #[cfg(test)]
        OV_TAKEN.fetch_add(list.at as u64, Ordering::Relaxed);
        let mut moved: u64 = 1 << i;
        let mut taken = [0u32; OV_SOURCES];
        for j in 0..list.at {
            let src = list.src(j);
            taken[src] += 1;
            moved |= 1 << src;
        }
        for (src, at, count) in peeked {
            if taken[*src] > 0 && taken[*src] == *count as u32 {
                if let Cursor::Level { pos, .. } = &mut m.sources[*src] {
                    pos.clone_from(at);
                }
                taken[*src] = 0;
            }
        }
        let mut bits = moved & !(1 << i);
        while bits != 0 {
            let src = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            for _ in 0..taken[src] {
                m.sources[src].advance();
            }
        }
        // (The moved sources ranked again among the others, by their heads.)
        let mut out: smallvec::SmallVec<[usize; 8]> = smallvec::SmallVec::new();
        m.rank.retain(|&j| {
            let keep = moved >> j & 1 == 0;
            if !keep {
                out.push(j);
            }
            keep
        });
        for j in out {
            m.sources[j].fill()?;
            let k = match C {
                true => m.sources[j].head_key(),
                false => m.sources[j].head().map(|(k, _)| k),
            };
            if let Some(k) = k {
                let at = rank_of::<C>(&m.sources, &m.rank, k);
                m.rank.insert(at, j);
            }
        }
        m.bound.clear();
        m.bounded = m.rank.len() > 1;
        if m.bounded {
            let b = match C {
                true => m.sources[m.rank[1]].head_key(),
                false => m.sources[m.rank[1]].head().map(|(k, _)| k),
            };
            m.bound.extend_from_slice(b.expect("a ranked head"));
        }
        m.cur = m.rank.first().copied();
        Ok(())
    }

    /// With two sources ranked, `i` first, after `i`'s run stopped: the other's head when it
    /// is what `position` would hand out next, as `position` and `push_head` would take it,
    /// the versions of its key after it passed on both sides, and the two ranked again. A
    /// newer version of a row (an UPDATE's in a memtable or an L0 file over the table in L1)
    /// costs about a row: not three rounds of `position` (the row, the version it replaced,
    /// the run going on). Anything else (a deletion, a version newer than the snapshot, an
    /// out-of-line value, range deletions, a dead-range hint looked for) is left to them.
    fn overlay(&mut self, i: usize, resolve: bool, batch: &mut batch::RowBatch) -> Result<()> {
        let m = &mut self.merge;
        if m.cur != Some(i) || m.rank[0] != i || !self.rdels.is_empty() || self.dead.is_some() {
            return Ok(());
        }
        let o = m.rank[1];
        m.sources[i].fill()?;
        let (src, oth) = pair_mut(&mut m.sources, i, o);
        let Some((ho, vo)) = oth.head() else { return Ok(()) };
        let decided = self.decided.get_or_insert_with(Vec::new);
        let uk = user_key(ho);
        if ho.len() < 8 {
            return Ok(());
        }
        // (An older version of the row taken last, as when every row has a newer one: passed.)
        if uk != decided.as_slice() {
            let Some(v) = vo else { return Ok(()) };
            let kts = key_ts(ho);
            if kts > self.ts
                || (resolve && toast::has_external(v))
                || src.head().is_some_and(|(hc, _)| order::cmp(hc, ho).is_lt())
                || (!m.end.is_empty() && user_key(ho) >= m.end.as_slice())
            {
                return Ok(());
            }
            oth.push_head_aside(uk.len(), batch);
            decided.clear();
            decided.extend_from_slice(uk);
            self.decided_ts = kts;
            self.skipped = 0;
        }
        // (Past the entry taken or passed, and the key's older versions on both sides: no
        // snapshot of this scan reads them.)
        oth.advance();
        for c in [&mut *oth, &mut *src] {
            c.fill()?;
            while c.head().is_some_and(|(k, _)| user_key(k) == decided.as_slice()) {
                c.advance();
                c.fill()?;
            }
        }
        // (`oth` moved past its head; `src` only when it held the key.)
        let (a, b) = (src.head().map(|(k, _)| k), oth.head().map(|(k, _)| k));
        m.rank.clear();
        m.bound.clear();
        match (a, b) {
            (Some(a), Some(b)) => {
                let (first, second, bk) = if order::cmp(a, b).is_lt() { (i, o, b) } else { (o, i, a) };
                m.bound.extend_from_slice(bk);
                m.rank.extend([first, second]);
            }
            (Some(_), None) => m.rank.push(i),
            (None, Some(_)) => m.rank.push(o),
            (None, None) => {}
        }
        m.bounded = m.rank.len() > 1;
        m.cur = m.rank.first().copied();
        Ok(())
    }

    /// The rows from the merge's head on while two sources' blocks interleave (`sst::zip_rows`:
    /// an UPDATE's versions in L0 over the table in L1 take turns at every row), up to `max`.
    /// The head is the next visible row (`position`). Whether it moved: the merge's ranks are
    /// then made again at the next `min`. (A call of its own: `fill_batch_with`'s loop compiles
    /// as without it.)
    #[inline(never)]
    fn zip(&mut self, resolve: bool, batch: &mut batch::RowBatch, max: usize) -> bool {
        let (ts, decided) = (self.ts, self.decided.get_or_insert_with(Vec::new));
        let Some(z) = self.merge.with_zip(|srcs, bound, _| sst::zip_rows(srcs, bound, ts, max, resolve, batch, decided)) else {
            return false;
        };
        if !z.moved {
            return false;
        }
        self.zip_ok = z.rows < ZIP_RUN * z.switches as usize;
        self.merge.cur = None;
        self.decided_ts = z.decided_ts;
        self.skipped = 0;
        self.dead_run += z.deleted;
        true
    }
}

impl Scan {
    /// `next`'s row, its value lent to `f` (`f`'s answer; None: none left): nothing copied
    /// out of the block (`next` allocates the row's key and, for a value made from the key
    /// as an index entry's row key is, its value). A lookup reads its index entries' row keys
    /// so.
    pub fn next_value<R>(&mut self, f: impl FnOnce(&[u8]) -> R) -> Option<Result<R>> {
        if self.rows.is_some() {
            return self.next().map(|r| r.map(|(_, v)| f(&v)));
        }
        let i = match self.position::<false>() {
            Ok(Some(i)) => i,
            Ok(None) => return None,
            Err(e) => return Some(Err(e)),
        };
        let c = &mut self.merge.sources[i];
        let (_, v) = c.head().expect("a head entry");
        let v = v.expect("a value");
        if self.resolve && toast::has_external(v) {
            let (mut k, v) = c.take();
            k.truncate(k.len().saturating_sub(8));
            return Some(toast::resolve(&self._view, &k, v.expect("a value"), self.ts).map(|v| f(&v)));
        }
        let r = f(v);
        c.advance();
        Some(Ok(r))
    }
}

impl Iterator for Scan {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(rows) = &mut self.rows {
            // (A hot range's rows: committed range deletions drop the chains, so only the
            // reader's own, `excluding`, can cover one.)
            let (k, v) = loop {
                let (k, v) = rows.next()?;
                if !self.rdels.holds(&k) {
                    break (k, v);
                }
            };
            if self.resolve && toast::has_external(&v) {
                return Some(toast::resolve(&self._view, &k, v, self.ts).map(|v| (k.to_vec(), v)));
            }
            return Some(Ok((k.to_vec(), v)));
        }
        let i = match self.position::<false>() {
            Ok(Some(i)) => i,
            Ok(None) => return None,
            Err(e) => return Some(Err(e)),
        };
        // (The entry's own key cut to the user key: one allocation per row.)
        let (mut k, v) = self.merge.sources[i].take();
        k.truncate(k.len().saturating_sub(8));
        let v = v.expect("a value");
        if self.resolve && toast::has_external(&v) {
            return Some(toast::resolve(&self._view, &k, v, self.ts).map(|v| (k, v)));
        }
        Some(Ok((k, v)))
    }
}

// ── descending iteration ──

/// One source's raw entries below a bound, greatest first (a batch at a time).
enum RevCursor {
    Mem {
        mem: Arc<Memtable>,
        buf: VecDeque<RawEntry>,
        start: Vec<u8>,
        /// Exclusive upper bound of what's left (None: unbounded).
        to: Option<Vec<u8>>,
        done: bool,
    },
    Level {
        ssts: Vec<Arc<SstReader>>,
        start: Vec<u8>,
        end: Vec<u8>,
        /// The next file to read is `file - 1` (0: none left); within the current block,
        /// entries before `pos`.
        file: usize,
        block: Option<sst::Expanded>,
        block_idx: usize,
        pos: usize,
        started: bool,
    },
}

impl RevCursor {
    fn fill(&mut self) -> Result<()> {
        match self {
            RevCursor::Mem {
                mem,
                buf,
                start,
                to,
                done,
            } => {
                if buf.is_empty() && !*done {
                    let upper = match to {
                        Some(k) => Bound::Excluded(k.as_slice()),
                        None => Bound::Unbounded,
                    };
                    let lower = Bound::Included(start.as_slice());
                    for e in mem.map.range::<Version, _>((lower.map(Version::of), upper.map(Version::of))).rev().take(BATCH) {
                        buf.push_back((e.key().to_vec(), e.value().clone()));
                    }
                    if buf.len() < BATCH {
                        *done = true;
                    }
                    if let Some((k, _)) = buf.back() {
                        *to = Some(k.clone());
                    }
                }
                Ok(())
            }
            RevCursor::Level {
                ssts,
                start,
                end,
                file,
                block,
                block_idx,
                pos,
                started,
            } => loop {
                if !*started {
                    *started = true;
                    // The last file holding a key below `end`, at its first block reaching
                    // `end` (or its last).
                    *file = if end.is_empty() {
                        ssts.len()
                    } else {
                        ssts.partition_point(|s| user_key(&s.meta.first_key) < end.as_slice())
                    };
                    if *file == 0 {
                        return Ok(());
                    }
                    let sst = &ssts[*file - 1];
                    let n = sst.block_count();
                    *block_idx = if end.is_empty() {
                        n.saturating_sub(1)
                    } else {
                        sst.user_block(end).min(n.saturating_sub(1))
                    };
                    // (A file of no blocks: on to the one before it.)
                    if n > 0 {
                        let b = sst.block(*block_idx)?.expand();
                        *pos = if end.is_empty() { b.len() } else { b.seek_user(end) };
                        *block = Some(b);
                    }
                }
                if *file == 0 {
                    return Ok(());
                }
                if block.is_none() {
                    if *block_idx == 0 {
                        // On to the previous file's last block.
                        *file -= 1;
                        if *file == 0 {
                            return Ok(());
                        }
                        let sst = &ssts[*file - 1];
                        if sst.block_count() == 0 {
                            continue;
                        }
                        *block_idx = sst.block_count() - 1;
                    } else {
                        *block_idx -= 1;
                    }
                    let b = ssts[*file - 1].block(*block_idx)?.expand();
                    *pos = b.len();
                    *block = Some(b);
                }
                if *pos == 0 {
                    *block = None;
                    continue;
                }
                if user_key(block.as_ref().unwrap().key(*pos - 1)) < start.as_slice() {
                    *file = 0;
                }
                return Ok(());
            },
        }
    }

    fn head(&self) -> Option<&[u8]> {
        match self {
            RevCursor::Mem { buf, .. } => buf.front().map(|e| e.0.as_slice()),
            RevCursor::Level {
                file,
                block,
                pos,
                start,
                ..
            } => {
                if *file == 0 || *pos == 0 {
                    return None;
                }
                let k = block.as_ref()?.key(*pos - 1);
                (user_key(k) >= start.as_slice()).then_some(k)
            }
        }
    }

    fn take(&mut self) -> RawEntry {
        match self {
            RevCursor::Mem { buf, .. } => buf.pop_front().expect("a head entry"),
            RevCursor::Level { block, pos, .. } => {
                let b = block.as_ref().expect("a head entry");
                *pos -= 1;
                (b.key(*pos).to_vec(), b.value(*pos))
            }
        }
    }
}

/// Snapshot scan in descending key order: (user key, value) of the newest visible,
/// non-deleted version of each key in [start, end).
pub struct RevScan {
    sources: Vec<RevCursor>,
    ts: u64,
    /// The next user key's entries already read: its first (oldest) one is held here.
    pending: Option<RawEntry>,
    rdels: rdel::RangeDels,
    _view: Arc<View>,
    /// Rows come with their out-of-line values put back (`Store::scan_rev`; `toast`).
    resolve: bool,
}

impl RevScan {
    fn new(view: Arc<View>, start: Vec<u8>, end: Vec<u8>, ts: u64) -> RevScan {
        let mem = |m: &Arc<Memtable>| RevCursor::Mem {
            mem: m.clone(),
            buf: VecDeque::new(),
            start: order::first(&start),
            to: (!end.is_empty()).then(|| order::first(&end)),
            done: false,
        };
        let level = |ssts: Vec<Arc<SstReader>>| RevCursor::Level {
            ssts,
            start: start.clone(),
            end: end.clone(),
            file: 0,
            block: None,
            block_idx: 0,
            pos: 0,
            started: false,
        };
        let mut sources = vec![mem(&view.mem)];
        sources.extend(view.imm.iter().map(|f| match f {
            Frozen::Mem(m) => mem(m),
            Frozen::Sst(s) => level(vec![s.clone()]),
        }));
        sources.extend(view.l0.iter().map(|s| level(vec![s.clone()])));
        if !view.l1.is_empty() {
            sources.push(level(view.l1.clone()));
        }
        let rdels = rdel::RangeDels::new(view.rdels.relevant(&start, &end, ts));
        RevScan {
            sources,
            ts,
            pending: None,
            rdels,
            _view: view,
            resolve: false,
        }
    }

    /// `Scan::excluding`.
    pub fn excluding(mut self, ranges: &[(Vec<u8>, Vec<u8>)]) -> RevScan {
        self.rdels = self.rdels.with(ranges.iter().map(|(s, e)| rdel::RangeDel {
            start: s.clone(),
            end: e.clone(),
            ts: rdel::ALL,
        }));
        self
    }

    /// The greatest raw entry left across the sources.
    fn next_raw(&mut self) -> Result<Option<RawEntry>> {
        for c in &mut self.sources {
            c.fill()?;
        }
        let mut best: Option<(usize, &[u8])> = None;
        for (i, c) in self.sources.iter().enumerate() {
            let Some(k) = c.head() else { continue };
            if best.is_none_or(|(_, b)| order::cmp(k, b).is_gt()) {
                best = Some((i, k));
            }
        }
        let Some((b, _)) = best else { return Ok(None) };
        Ok(Some(self.sources[b].take()))
    }
}

impl Iterator for RevScan {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let first = match self.pending.take() {
                Some(e) => e,
                None => match self.next_raw() {
                    Ok(Some(e)) => e,
                    Ok(None) => return None,
                    Err(e) => return Some(Err(e)),
                },
            };
            // A key's versions come oldest first: the newest one at or before `ts` wins.
            let uk = user_key(&first.0).to_vec();
            let ts0 = key_ts(&first.0);
            let mut chosen = (ts0 <= self.ts).then_some((ts0, first.1));
            loop {
                match self.next_raw() {
                    Ok(Some(e)) if user_key(&e.0) == uk.as_slice() => {
                        let t = key_ts(&e.0);
                        if t <= self.ts {
                            chosen = Some((t, e.1));
                        }
                    }
                    Ok(Some(e)) => {
                        self.pending = Some(e);
                        break;
                    }
                    Ok(None) => break,
                    Err(e) => return Some(Err(e)),
                }
            }
            if let Some((t, Some(v))) = chosen
                && self.rdels.covering(&uk, t, self.ts).is_none()
            {
                if self.resolve && toast::has_external(&v) {
                    return Some(toast::resolve(&self._view, &uk, v, self.ts).map(|v| (uk, v)));
                }
                return Some(Ok((uk, v)));
            }
        }
    }
}

impl Store {
    /// Descending scan of user keys in [start, end) at snapshot `ts`.
    pub fn scan_rev(&self, start: &[u8], end: &[u8], ts: u64) -> RevScan {
        let mut s = RevScan::new(self.view(), start.to_vec(), end.to_vec(), ts);
        s.resolve = true;
        s
    }

    /// `scan_rev` with rows as they are stored (their out-of-line values' pointers).
    pub fn scan_rev_raw(&self, start: &[u8], end: &[u8], ts: u64) -> RevScan {
        RevScan::new(self.view(), start.to_vec(), end.to_vec(), ts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_scan_matches_forward() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions {
                memtable_bytes: 4 << 10,
                sync: false,
                ..StoreOptions::default()
            },
        )
        .unwrap();
        let mut snaps = Vec::new();
        let mut pins = Vec::new();
        // Every version written: key -> [(ts, value)].
        let mut model: BTreeMap<Vec<u8>, Vec<(u64, Option<Bytes>)>> = BTreeMap::new();
        for round in 0..6u32 {
            // A few hot keys get many versions (each its own commit).
            for i in 0..40u32 {
                let k = format!("k{:05}", (i % 3) * 300 + 1).into_bytes();
                let v = (i % 5 != 4).then(|| Bytes::from(format!("hot{round}-{i}")));
                let ts = store.commit(vec![(k.clone(), v.clone())], |_| Ok(())).unwrap();
                model.entry(k).or_default().push((ts, v));
                if i % 13 == 0 {
                    pins.push(store.pin(ts));
                    snaps.push(ts);
                }
            }
            let mut writes = Vec::new();
            for i in 0..300u32 {
                if (i + round) % 7 == 0 {
                    writes.push((format!("k{:05}", i * 3).into_bytes(), None));
                } else if (i * 5 + round) % 3 == 0 {
                    writes.push((
                        format!("k{:05}", i * 3).into_bytes(),
                        Some(Bytes::from(format!("v{round}-{i}"))),
                    ));
                }
            }
            let ts = store.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
            pins.push(store.pin(ts));
            snaps.push(ts);
            if round % 2 == 1 {
                store.rotate().unwrap();
                store.flush_all().unwrap();
            }
            if round == 4 {
                store.compact().unwrap();
            }
        }
        // (The pinned snapshots keep their versions through compaction.)
        snaps.push(store.visible_ts());
        for &ts in &snaps {
            let expect: Vec<(Vec<u8>, Bytes)> = model
                .iter()
                .filter_map(|(k, vs)| {
                    let v = vs.iter().rev().find(|(t, _)| *t <= ts)?.1.clone()?;
                    Some((k.clone(), v))
                })
                .collect();
            let all: Vec<_> = store.scan(b"", b"", ts).map(|r| r.unwrap()).collect();
            assert_eq!(all, expect, "ts {ts}");
            for (k, _) in expect.iter().step_by(7) {
                assert!(store.get(k, ts).unwrap().is_some());
            }
        }
        drop(pins);
        for &ts in &snaps {
            for (a, b) in [(&b""[..], &b""[..]), (b"k00100", b"k00700"), (b"k00101", b"k00102")] {
                let mut fwd: Vec<_> = store.scan(a, b, ts).map(|r| r.unwrap()).collect();
                fwd.reverse();
                let rev: Vec<_> = store.scan_rev(a, b, ts).map(|r| r.unwrap()).collect();
                assert_eq!(fwd, rev, "ts {ts}, range {a:?}..{b:?}");
            }
        }
    }

    /// A relation range scanned whole again and again is read from its version chains
    /// (`hot`): what every snapshot sees stays what the merging scan and the model show,
    /// through hot-key updates, deletions, pruning under pinned snapshots, flushes,
    /// compactions and a commit ingested as an SST (which drops the kept ranges).
    #[test]
    fn hot_ranges_match_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(
            dir.path(),
            StoreOptions { memtable_bytes: 64 << 10, sync: false, ..StoreOptions::default() },
        )
        .unwrap();
        let rel = keys::index_prefix(16_384, 0);
        let end = keys::prefix_end(&rel);
        let key = |i: u32| {
            let mut k = rel.clone();
            k.extend_from_slice(&i.to_be_bytes());
            k
        };
        // A key of the next relation: never in the range's scans.
        let mut other = keys::index_prefix(16_384, 1);
        other.push(1);
        let mut model: BTreeMap<Vec<u8>, Vec<(u64, Option<Bytes>)>> = BTreeMap::new();
        let mut pins: Vec<SnapshotPin> = Vec::new();
        let check = |model: &BTreeMap<Vec<u8>, Vec<(u64, Option<Bytes>)>>, ts: u64, what: &str| {
            let expect: Vec<(Vec<u8>, Bytes)> = model
                .range(rel.clone()..end.clone())
                .filter_map(|(k, vs)| Some((k.clone(), vs.iter().rev().find(|(t, _)| *t <= ts)?.1.clone()?)))
                .collect();
            let merged: Vec<_> = store.view().scan(&rel, &end, ts).map(|r| r.unwrap()).collect();
            assert_eq!(merged, expect, "merging scan, {what}, ts {ts}");
            let hot: Vec<_> = store.scan(&rel, &end, ts).map(|r| r.unwrap()).collect();
            assert_eq!(hot, expect, "hot scan, {what}, ts {ts}");
            // The kept range read with a filter: the rows it takes, each visible row asked once.
            let mut asked = 0;
            let mut keep = |v: &[u8]| {
                asked += 1;
                v.last().is_some_and(|b| b % 2 == 0)
            };
            if let Some(s) = store.scan_raw_kept(&rel, &end, ts, &mut keep) {
                let kept: Vec<_> = s.map(|r| r.unwrap()).collect();
                let want: Vec<_> = expect.iter().filter(|(_, v)| v.last().is_some_and(|b| b % 2 == 0)).cloned().collect();
                assert_eq!(kept, want, "kept scan, {what}, ts {ts}");
                assert_eq!(asked, expect.len(), "kept scan's rows asked, {what}, ts {ts}");
            }
            let (a, b) = (key(3), key(7));
            let part: Vec<_> = store.scan(&a, &b, ts).map(|r| r.unwrap()).collect();
            let want: Vec<_> = expect.iter().filter(|(k, _)| *k >= a && *k < b).cloned().collect();
            assert_eq!(part, want, "part of the range, {what}, ts {ts}");
            // A batch at a time (small batches: runs end mid-block), and sorted point reads
            // of every other key (some never written).
            let mut batched = Vec::new();
            let mut s = store.view().scan(&rel, &end, ts);
            loop {
                let mut b = batch::RowBatch::default();
                s.fill_batch(&mut b, 7).unwrap();
                if b.is_empty() {
                    break;
                }
                while let Some(r) = b.take() {
                    batched.push(r);
                }
            }
            assert_eq!(batched, expect, "batched scan, {what}, ts {ts}");
            let wanted: Vec<Vec<u8>> = (0..400u32).step_by(2).map(key).collect();
            let got: Vec<_> = store.get_sorted(&wanted, ts, false).unwrap().into_iter().zip(&wanted).filter_map(|(v, k)| Some((k.clone(), v?))).collect();
            let want: Vec<_> = expect.iter().filter(|(k, _)| wanted.contains(k)).cloned().collect();
            assert_eq!(got, want, "sorted point reads, {what}, ts {ts}");
            // (One reader for two batches: the second's first keys in the block it holds.)
            let mut r = store.point_reader(ts, false);
            let (lo, hi) = wanted.split_at(wanted.len() / 2);
            let mut got = r.get_sorted(lo, false).unwrap();
            got.extend(r.get_sorted(hi, false).unwrap());
            let got: Vec<_> = got.into_iter().zip(&wanted).filter_map(|(v, k)| Some((k.clone(), v?))).collect();
            assert_eq!(got, want, "sorted point reads by one reader, {what}, ts {ts}");
            // Point reads: the newest version at `ts`. (A deletion every snapshot sees may
            // be gone, as compaction drops it: no version and a deletion read alike.)
            let keys: Vec<Vec<u8>> = model.keys().cloned().collect();
            let refs: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
            let got = store.get_versions(&refs, ts).unwrap();
            let live = |v: Option<(u64, Option<Bytes>)>| v.and_then(|(t, v)| Some((t, v?)));
            for (k, g) in keys.iter().zip(got) {
                let want = model[k].iter().rev().find(|(t, _)| *t <= ts).cloned();
                assert_eq!(live(g), live(want), "get_versions {k:?}, {what}, ts {ts}");
            }
        };
        for round in 0..40u32 {
            // Each commit updates a hot key or two (now and then deleting one), and a key
            // outside the range.
            let mut writes = vec![
                (key(round % 10), (round % 9 != 8).then(|| Bytes::from(format!("v{round}")))),
                (other.clone(), Some(Bytes::from_static(b"x"))),
            ];
            if round % 3 == 0 {
                writes.push((key(10 + round % 4), Some(Bytes::from(format!("w{round}")))));
            }
            writes.sort_by(|a, b| a.0.cmp(&b.0));
            let ts = store.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
            if round % 5 == 0 {
                pins.push(store.pin_visible());
            }
            if round % 11 == 10 {
                // An old snapshot ends: its versions may go.
                pins.remove(0);
            }
            match round {
                15 => {
                    store.rotate().unwrap();
                    store.flush_all().unwrap();
                }
                25 => store.compact().unwrap(),
                30 => {
                    // A commit big enough to be ingested as an SST of its own.
                    let big: Vec<_> =
                        (100..400u32).map(|i| (key(i), Some(Bytes::from(vec![b'b'; 64])))).collect();
                    let ts = store.commit(big.clone(), |_| Ok(())).unwrap();
                    for (k, v) in big {
                        model.entry(k).or_default().push((ts, v));
                    }
                }
                _ => {}
            }
            for p in &pins {
                check(&model, p.ts, &format!("round {round}"));
            }
            check(&model, store.visible_ts(), &format!("round {round}"));
        }
        assert!(store.hot.any.load(Ordering::Acquire), "the range is kept");
    }

    /// A hot key's versions a commit trims from the memtable, after range scans passed them
    /// there (the scans that made the range hot), are freed: crossbeam-skiplist 0.1.3's
    /// `RefRange` kept a reference on every node it stepped past, and a node removed after it
    /// was never freed, its value allocated after the store was gone (vendored fix, ROLL.md).
    #[test]
    fn trimmed_versions_a_scan_passed_are_freed() {
        use std::sync::atomic::AtomicI64;
        static LIVE: AtomicI64 = AtomicI64::new(0);
        struct Counted(Vec<u8>);
        impl AsRef<[u8]> for Counted {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
        impl Drop for Counted {
            fn drop(&mut self) {
                LIVE.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let value = |s: String| {
            LIVE.fetch_add(1, Ordering::SeqCst);
            Some(Bytes::from_owner(Counted(s.into_bytes())))
        };
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { sync: true, memtable_bytes: 256 << 20, ..StoreOptions::default() }).unwrap();
        let rel = keys::index_prefix(16_385, 0);
        let end = keys::prefix_end(&rel);
        let key = |i: u32| [rel.as_slice(), &i.to_be_bytes()].concat();
        store.commit((0..8).map(|i| (key(i), value(format!("v0-{i}")))).collect(), |_| Ok(())).unwrap();
        // (Scanned whole again and again, through the memtable: the range kept as chains.)
        for _ in 0..12 {
            assert_eq!(store.scan(&rel, &end, store.visible_ts()).count(), 8);
        }
        assert!(store.hot.any.load(Ordering::Acquire), "the range is kept");
        // (No snapshot held: each new version trims the one before, in the memtable too.)
        for round in 1..4 {
            store.commit((0..8).map(|i| (key(i), value(format!("v{round}-{i}")))).collect(), |_| Ok(())).unwrap();
        }
        let got: Vec<_> = store.scan(&rel, &end, store.visible_ts()).map(|r| r.unwrap().1.to_vec()).collect();
        assert_eq!(got, (0..8).map(|i| format!("v3-{i}").into_bytes()).collect::<Vec<_>>());
        store.rotate().unwrap();
        store.flush_all().unwrap();
        store.hot.clear();
        drop(store);
        let start = std::time::Instant::now();
        while LIVE.load(Ordering::SeqCst) != 0 {
            // (Removals elsewhere move the epoch on: what unlinking deferred is freed.)
            let churn = SkipMap::new();
            for i in 0..256u32 {
                churn.insert(i, i);
                churn.remove(&i);
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "{} values never freed", LIVE.load(Ordering::SeqCst));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// A hot key's commit prunes the versions its chain drops by marking them where its new
    /// version lies (`Store::trim_after`), not by a search: every snapshot (pinned old ones, the
    /// newest, one taken between the commit's versions going in and its trims, a reader thread
    /// at the snapshots held, released as the rounds go) reads what the model has; keys trimmed and never written again
    /// leave marked entries no search unlinks, and still the flush to L0 writes exactly the
    /// entries the searching prune (`PLAIN_TRIMS`) leaves, and every value is freed once the
    /// memtable and the chains are gone.
    #[test]
    fn hot_trims_mark_in_place() {
        use std::sync::atomic::AtomicI64;
        static LIVE: AtomicI64 = AtomicI64::new(0);
        // (The values alive, by content: what the assertion names if any is never freed.)
        static ALIVE: std::sync::Mutex<BTreeMap<Vec<u8>, usize>> = std::sync::Mutex::new(BTreeMap::new());
        struct Counted(Vec<u8>);
        impl AsRef<[u8]> for Counted {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
        impl Drop for Counted {
            fn drop(&mut self) {
                let mut a = ALIVE.lock().unwrap();
                if let std::collections::btree_map::Entry::Occupied(mut e) = a.entry(self.0.clone()) {
                    *e.get_mut() -= 1;
                    if *e.get() == 0 {
                        e.remove();
                    }
                }
                LIVE.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let value = |s: String| {
            *ALIVE.lock().unwrap().entry(s.clone().into_bytes()).or_default() += 1;
            LIVE.fetch_add(1, Ordering::SeqCst);
            Bytes::from_owner(Counted(s.into_bytes()))
        };
        type Model = BTreeMap<Vec<u8>, Vec<(u64, Option<Vec<u8>>)>>;
        let run_here = |plain: bool| -> (Vec<(Vec<u8>, Option<Bytes>)>, u64) {
            PLAIN_TRIMS.with(|p| p.set(plain));
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path(), StoreOptions { sync: true, background: false, memtable_bytes: 256 << 20, ..StoreOptions::default() }).unwrap();
            let rel = keys::index_prefix(16_385, 0);
            let end = keys::prefix_end(&rel);
            let key = |i: u32| [rel.as_slice(), &i.to_be_bytes()].concat();
            let model = std::sync::Arc::new(std::sync::Mutex::new(Model::new()));
            let expect = |m: &Model, ts: u64| -> Vec<(Vec<u8>, Vec<u8>)> {
                m.iter().filter_map(|(k, vs)| Some((k.clone(), vs.iter().rev().find(|(t, _)| *t <= ts)?.1.clone()?))).collect()
            };
            let read = |s: &Store, ts: u64| -> Vec<(Vec<u8>, Vec<u8>)> { s.scan(&rel, &end, ts).map(|r| r.unwrap()).map(|(k, v)| (k, v.to_vec())).collect() };
            let commit = |s: &Arc<Store>, w: Vec<(Vec<u8>, Option<String>)>| {
                let mut w: Vec<_> = w.into_iter().map(|(k, v)| (k, v.map(value))).collect();
                w.sort_by(|a, b| a.0.cmp(&b.0));
                let copy: Vec<_> = w.iter().map(|(k, v)| (k.clone(), v.as_ref().map(|v| v.to_vec()))).collect();
                let ts = s.commit(w, |_| Ok(())).unwrap();
                let mut m = model.lock().unwrap();
                for (k, v) in copy {
                    m.entry(k).or_default().push((ts, v));
                }
                ts
            };
            commit(&store, (0..64).map(|i| (key(i), Some(format!("v0-{i}")))).collect());
            // (Scanned whole again and again: the range kept as chains, `hot`.)
            for _ in 0..12 {
                let _ = read(&store, store.visible_ts());
            }
            assert!(store.hot.any.load(Ordering::Acquire), "the range is kept");
            // (A reader at the snapshots held, throughout: each held with the rows it sees, the pin
            // kept by the reader while it reads. Released ones move the gc horizon on, and the
            // commits trim the chains.)
            type Held = std::sync::Arc<(SnapshotPin, Vec<(Vec<u8>, Vec<u8>)>)>;
            let held: std::sync::Arc<std::sync::Mutex<Vec<Held>>> = Default::default();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader = {
                let (store, stop, held, rel, end) = (store.clone(), stop.clone(), held.clone(), rel.clone(), end.clone());
                std::thread::spawn(move || {
                    let mut n = 0;
                    while !stop.load(Ordering::Acquire) {
                        // (Under the list's lock, nothing cloned out of it: a snapshot the rounds
                        // release isn't read on after (a scan's slot holds the gc horizon back as
                        // a pin does), so each commit's trims are the same in both runs.)
                        for h in held.lock().unwrap().iter() {
                            let got: Vec<_> = store.scan(&rel, &end, h.0.ts).map(|r| r.unwrap()).map(|(k, v)| (k, v.to_vec())).collect();
                            assert_eq!(got, h.1, "the reader at a held snapshot, ts {}", h.0.ts);
                            n += 1;
                        }
                        std::thread::yield_now();
                    }
                    n
                })
            };
            let mut pins: Vec<SnapshotPin> = vec![];
            let between = std::rc::Rc::new(std::cell::Cell::new(0u32));
            for round in 0..300u32 {
                // (Between the versions and the trims: the snapshots pinned, and the newest.)
                if round % 17 == 3 {
                    let (st, m, pins_ts, b) = (store.clone(), model.clone(), pins.iter().map(|p: &SnapshotPin| p.ts).collect::<Vec<_>>(), between.clone());
                    let (rel, end) = (rel.clone(), end.clone());
                    BETWEEN_INSERT_AND_TRIM.with(|f| {
                        *f.borrow_mut() = Some(Box::new(move || {
                            let m = m.lock().unwrap();
                            for ts in pins_ts.iter().copied().chain([st.visible_ts()]) {
                                let got: Vec<_> = st.scan(&rel, &end, ts).map(|r| r.unwrap()).map(|(k, v)| (k, v.to_vec())).collect();
                                let want: Vec<_> = m.iter().filter_map(|(k, vs)| Some((k.clone(), vs.iter().rev().find(|(t, _)| *t <= ts)?.1.clone()?))).collect();
                                assert_eq!(got, want, "a snapshot between the versions and the trims, ts {ts}");
                            }
                            b.set(b.get() + 1);
                        }))
                    });
                }
                let w = vec![(key(round % 8), (round % 13 != 12).then(|| format!("v{round}"))), (key(8 + round % 5), Some(format!("w{round}")))];
                commit(&store, w);
                BETWEEN_INSERT_AND_TRIM.with(|f| *f.borrow_mut() = None);
                if round % 20 == 0 {
                    pins.push(store.pin_visible());
                }
                if round % 45 == 44 {
                    pins.remove(0);
                }
                if round % 30 == 5 {
                    let p = store.pin_visible();
                    let rows = expect(&model.lock().unwrap(), p.ts);
                    held.lock().unwrap().push(std::sync::Arc::new((p, rows)));
                }
                if round % 30 == 25 {
                    held.lock().unwrap().clear();
                }
                let m = model.lock().unwrap();
                for ts in pins.iter().map(|p| p.ts).chain([store.visible_ts()]) {
                    assert_eq!(read(&store, ts), expect(&m, ts), "round {round}, ts {ts}");
                }
            }
            drop(pins);
            // (Keys trimmed and never written again: their marked versions no search unlinks.)
            for pass in 0..3 {
                commit(&store, (100..300).map(|i| (key(i), Some(format!("x{pass}-{i}")))).collect());
            }
            stop.store(true, Ordering::Release);
            assert!(reader.join().unwrap() > 0, "the reader read");
            held.lock().unwrap().clear();
            assert!(plain || between.get() > 0, "no snapshot read between the versions and the trims");
            assert_eq!(read(&store, store.visible_ts()), expect(&model.lock().unwrap(), store.visible_ts()));
            // (The flush: the L0 file's every entry, versions too.)
            store.rotate().unwrap();
            store.flush_all().unwrap();
            let view = store.view();
            assert_eq!(view.l0.len(), 1);
            let mut c = Cursor::level(vec![view.l0[0].clone()], &[], &[]);
            let mut out = Vec::new();
            loop {
                c.fill().unwrap();
                if c.head().is_none() {
                    break;
                }
                out.push(c.take());
            }
            drop(view);
            store.hot.clear();
            let ts = store.visible_ts();
            drop(store);
            (out, ts)
        };
        // (Each run on a thread of its own, ended before its values are counted.)
        let run = |plain: bool| std::thread::scope(|s| s.spawn(|| run_here(plain)).join().unwrap());
        let (marked0, searched0) = (TRIM_MARKED.load(Ordering::Relaxed), TRIM_SEARCHED.load(Ordering::Relaxed));
        let (with_marks, ts_a) = run(false);
        assert!(TRIM_MARKED.load(Ordering::Relaxed) > marked0, "no trim marked in place");
        let searched = TRIM_SEARCHED.load(Ordering::Relaxed) - searched0;
        let (plain, ts_b) = run(true);
        assert_eq!(ts_a, ts_b);
        assert_eq!(with_marks.len(), plain.len(), "entries flushed ({searched} trims searched)");
        assert!(with_marks == plain, "the L0 file's entries differ from the searching prune's");
        // (Every value freed: the memtables and the chains gone, marked entries with them.)
        drop((with_marks, plain));
        let start = std::time::Instant::now();
        while LIVE.load(Ordering::SeqCst) != 0 {
            // (Removals elsewhere move the epoch on: what unlinking deferred is freed.)
            let churn = SkipMap::new();
            for i in 0..256u32 {
                churn.insert(i, i);
                churn.remove(&i);
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "{} values never freed: {:?}", LIVE.load(Ordering::SeqCst), ALIVE.lock().unwrap().keys().map(|k| String::from_utf8_lossy(k).into_owned()).collect::<Vec<_>>());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn failed_manifest_sync_fences_ingest_until_recovery() {
        for (step, lost) in [(3, false), (3, true), (1, false), (2, false)] {
            let dir = tempfile::tempdir().unwrap();
            let open = || Store::open(dir.path(), StoreOptions {
                sync: true, background: false, memtable_bytes: 4096, ..Default::default()
            }).unwrap();
            let s = open();
            let prefix = put(&s, "prefix", Some("ok"));
            let path = dir.path().join("MANIFEST");
            let previous = std::fs::read(&path).ok();
            // Sync the SST directory, then MANIFEST.tmp, then the directory after rename.
            s.fail_manifest_sync.store(step, Ordering::Relaxed);
            let ingest = vec![(b"bulk".to_vec(), Some(Bytes::from(vec![7; 2048])))];
            let failure = s.commit(ingest, |_| Ok(())).unwrap_err();
            assert_eq!(failure.uncertain_ts, if step == 3 { prefix + 1 } else { 0 });
            assert_eq!(failure.code, crate::error::code::IO_ERROR);
            let later = s.commit(vec![(b"later".to_vec(), Some(Bytes::from_static(b"v")))], |_| Ok(()));
            assert!(later.is_err(), "sync {step} allowed timestamp reuse: {later:?}");
            assert_eq!(failure.severity, crate::error::Severity::Fatal);
            assert_eq!(later.unwrap_err().severity, crate::error::Severity::Fatal);
            assert_eq!(s.assigned_ts(), prefix);
            assert_eq!(s.visible_ts(), prefix);
            // The prefix is frozen. A flush using the old manifest must not replace the new one.
            assert!(s.flush_all().is_err());
            // A publisher already queued on the manifest lock must also stop.
            assert!(write_manifest(&s, &s.manifest.lock()).is_err());
            s.close().unwrap();

            // Either directory image can survive a power loss after rename.
            if lost {
                match previous {
                    Some(bytes) => std::fs::write(path, bytes).unwrap(),
                    None => std::fs::remove_file(path).unwrap(),
                }
            }
            let recovered = step == 3 && !lost;
            let s = open();
            let ts = s.visible_ts();
            assert_eq!(ts, prefix + u64::from(recovered));
            assert_eq!(s.get(b"prefix", ts).unwrap().as_deref(), Some(&b"ok"[..]));
            assert_eq!(s.get(b"bulk", ts).unwrap().is_some(), recovered);
            assert!(s.get(b"later", ts).unwrap().is_none());
            assert!(put(&s, "next", Some("ok")) > ts);
        }
    }

    #[test]
    fn commit_delay_uses_the_flushing_session_and_other_assigned_backends() {
        use crate::engine::{Engine, EngineOptions};
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineOptions {
            data_dir: dir.path().into(),
            max_prepared_transactions: 1,
            settings: vec![("commit_delay".into(), "50".into()), ("commit_siblings".into(), "0".into())],
            ..Default::default()
        }).unwrap();
        let mut a = engine.connect(1, "postgres", "postgres", "leader").unwrap();
        let mut b = engine.connect(2, "postgres", "postgres", "other").unwrap();
        let store = a.state.db.store.clone();
        let delay = || LAST_DELAY_US.replace(u32::MAX);
        a.query("CREATE TABLE t (i int); SET commit_delay = 0").unwrap();
        b.query("BEGIN; SELECT 1").unwrap();
        a.query("BEGIN; INSERT INTO t VALUES (1); SET LOCAL commit_delay = 70; SET LOCAL commit_siblings = 1; COMMIT").unwrap();
        assert_eq!(delay(), 0); // Neither the leader nor a reader counts.
        b.query("SAVEPOINT s; INSERT INTO t VALUES (2)").unwrap();
        a.query("BEGIN; INSERT INTO t VALUES (2); SET LOCAL commit_delay = 70; SET LOCAL commit_siblings = 2; COMMIT").unwrap();
        assert_eq!(delay(), 0); // Multiple XIDs of one backend still count once.
        b.query("RELEASE s").unwrap();
        a.query("BEGIN; INSERT INTO t VALUES (3); SET LOCAL commit_delay = 70; SET LOCAL commit_siblings = 1; COMMIT").unwrap();
        assert_eq!(delay(), 70);
        a.query("INSERT INTO t VALUES (4)").unwrap();
        assert_eq!(delay(), 0);
        b.query("SET LOCAL commit_delay = 80; PREPARE TRANSACTION 'p'").unwrap();
        assert_eq!(delay(), 80);
        a.query("SET commit_delay = 90; SET commit_siblings = 1; INSERT INTO t VALUES (5)").unwrap();
        assert_eq!(delay(), 0); // A prepared transaction is no longer a sibling.
        b.query("BEGIN; INSERT INTO t VALUES (6)").unwrap();
        assert!(b.query("SELECT 1 / 0").is_err());
        a.query("INSERT INTO t VALUES (7)").unwrap();
        assert_eq!(delay(), 0); // Nor is an aborted top-level block.
        b.query("ROLLBACK").unwrap();
        a.query("SET commit_siblings = 0").unwrap();
        a.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(delay(), 90);
        let mut internal = a.state.db.begin(crate::txn::Isolation::ReadCommitted, false, Default::default());
        internal.put(b"internal".to_vec(), vec![1]).unwrap();
        internal.commit().unwrap();
        assert_eq!(delay(), 50);
        let am = crate::ext::index_am::AmStore { store, instance: a.state.db.instance, prefix: b"index".to_vec() };
        am.write(vec![(vec![1], Some(vec![2]))]).unwrap();
        assert_eq!(delay(), 0);
        am.mark_updated(b"row").unwrap();
        assert_eq!(delay(), 0);
    }

    #[test]
    fn internal_transaction_excludes_the_current_session_from_commit_siblings() {
        use crate::engine::{Engine, EngineOptions};
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(EngineOptions {
            data_dir: dir.path().into(),
            settings: vec![("commit_delay".into(), "50".into()), ("commit_siblings".into(), "1".into())],
            ..Default::default()
        }).unwrap();
        let mut a = engine.connect(1, "postgres", "postgres", "writer").unwrap();
        a.query("BEGIN; SELECT pg_current_xact_id()").unwrap();
        let db = &a.state.db;
        let server_delay = db.store.server_delay.get().unwrap();
        assert_eq!(server_delay(), 50); // A backend without a session sees the writer.
        let txn = std::cell::RefCell::new(db.begin(crate::txn::Isolation::ReadCommitted, false, Default::default()));
        let ctx = crate::exec::ExecCtx::new(&txn, &a.state, &[], 0, 0);
        let _entered = crate::session::current::enter(&ctx);
        assert_eq!(server_delay(), 0); // The writer's own statement does not.
    }

    #[test]
    fn delayed_leader_fences_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { sync: true, background: false, ..Default::default() }).unwrap();
        let s = &store;
        let prefix = put(s, "prefix", Some("ok"));
        let wal = s.commit.lock().wal.handle();
        wal.fail_next_sync_data.store(true, Ordering::Relaxed);
        let timeout = std::time::Duration::from_secs(5);
        let (entered, waiting) = std::sync::mpsc::channel();
        let (appended, followers) = std::sync::mpsc::channel();
        let followers = parking_lot::Mutex::new(followers);
        std::thread::scope(|scope| {
            let leader = scope.spawn(move || {
                let delay = CommitDelay::Session(Box::new(move || {
                    // Hold the leader in the delay path until every follower
                    // has appended. No timing assumption about the actual sleep.
                    entered.send(()).unwrap();
                    for _ in 0..4 {
                        followers.lock().recv_timeout(timeout).unwrap();
                    }
                    1000
                }));
                s.commit_in_group(&delay, vec![(b"lead".to_vec(), None)], |_, _| Ok(()), |_| {}, |_| {})
            });
            waiting.recv_timeout(timeout).unwrap();
            let mut commits = vec![leader];
            for i in 0..4 {
                let tx = appended.clone();
                commits.push(scope.spawn(move || {
                    s.commit_grouped(vec![(vec![b'a' + i], None)], |_, _| Ok(()), |_| tx.send(()).unwrap(), |_| {})
                }));
            }
            for commit in commits {
                assert_eq!(commit.join().unwrap().unwrap_err().severity, crate::error::Severity::Fatal);
            }
        });
        assert!(!wal.fail_next_sync_data.load(Ordering::Relaxed));
        assert_eq!(s.assigned_ts(), prefix + 5);
        assert!(s.wait_durable(prefix + 1).is_err());
        assert!(s.commit(vec![(b"later".to_vec(), None)], |_| Ok(())).is_err());
        s.close().unwrap();
        assert_eq!(s.durable_ts(), prefix);
        assert_eq!(s.visible_ts(), prefix);
    }

    #[test]
    fn store_fenced_during_delay_fails_the_sleeper() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: true, background: false, ..Default::default() }).unwrap();
        let prefix = put(&s, "prefix", Some("ok"));
        let store = s.clone();
        let delay = CommitDelay::Session(Box::new(move || {
            // Simulate a concurrent background sync failure before the leader flushes.
            store.fence();
            1000
        }));
        let result = s.commit_in_group(&delay, vec![(b"lead".to_vec(), None)], |_, _| Ok(()), |_| {}, |_| {});
        assert_eq!(result.unwrap_err().severity, crate::error::Severity::Fatal);
        assert_eq!(s.durable_ts(), prefix);
        assert_eq!(s.visible_ts(), prefix);
    }

    #[test]
    fn decoding_can_pass_a_failed_create_but_not_a_failed_sync() {
        use crate::repl::{Repl, WalLevel, log, lsn::WalPos, origin::Origins, slot::Slots};
        use crate::txn::{Database, Isolation};
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions {
            sync: true, background: false, memtable_bytes: 4096, ..Default::default()
        }).unwrap();
        let db = Database::open("test", 1, s.clone(), "postgres").unwrap();
        let r = Arc::new(Repl::new(
            WalPos::local(), Slots::open(None, 1).unwrap(), Origins::open(None), WalLevel::Logical, 1,
        ));
        db.set_repl(r.clone());
        db.log.capture.store(true, Ordering::SeqCst);
        let commit = || {
            let mut txn = db.begin(Isolation::ReadCommitted, false, Default::default());
            let xid = txn.xid();
            let body = log::message_body("test", &[7; 2048]);
            let l = txn.log.as_mut().unwrap();
            l.seq = 1;
            l.bytes = log::record_size(body.len());
            txn.put_log(log::change_key(xid, 0), body).unwrap();
            txn.commit()
        };
        let tmp = dir.path().join("MANIFEST.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let start = r.wal.current();
        assert_eq!(commit().unwrap_err().severity, crate::error::Severity::Error);
        assert!(r.wal.current() > start);
        assert_eq!(db.log.safe_end(&r.wal), r.wal.current());
        std::fs::remove_dir(&tmp).unwrap();
        commit().unwrap();
        assert_eq!(db.log.safe_end(&r.wal), r.wal.current());

        s.fail_manifest_sync.store(3, Ordering::Relaxed);
        assert_eq!(commit().unwrap_err().severity, crate::error::Severity::Fatal);
        assert!(db.log.safe_end(&r.wal) < r.wal.current());
    }

    #[test]
    fn failed_wal_sync_fences_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { sync: true, background: false, ..Default::default() }).unwrap();
        let s = &store;
        let prefix = put(s, "prefix", Some("ok"));
        let wal = s.commit.lock().wal.handle();
        // Only the first sync reports EIO. A retry could succeed without persisting the data.
        wal.fail_next_sync_data.store(true, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let leader = s.sync_lock.lock();
            let mut commits = Vec::new();
            for i in 0..8 {
                let tx = tx.clone();
                commits.push(scope.spawn(move || {
                    s.commit_grouped(
                        vec![(vec![b'a' + i], Some(Bytes::from_static(b"v")))],
                        |_, _| Ok(()), |_| tx.send(()).unwrap(), |_| {},
                    )
                }));
            }
            // Put all eight appends in the same group before letting a leader sync it.
            for _ in 0..8 {
                rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            }
            drop(leader);
            s.wake_durable();
            for commit in commits {
                assert_eq!(commit.join().unwrap().unwrap_err().severity, crate::error::Severity::Fatal);
            }
        });
        assert!(!wal.fail_next_sync_data.load(Ordering::Relaxed));
        assert_eq!(s.assigned_ts(), prefix + 8);
        assert!(s.wait_durable(prefix).is_ok());
        assert!(s.wait_durable(prefix + 1).is_err());
        assert!(s.commit(vec![(b"later".to_vec(), None)], |_| Ok(())).is_err());
        s.close().unwrap();
        assert_eq!(s.durable_ts(), prefix);
        assert_eq!(s.visible_ts(), prefix);
    }

    /// An aborted transaction's nextval leaves a record no one waits for. What waits for all
    /// so far to be visible (a slot's consistent point) syncs it, not leaving it to the WAL
    /// writer: none runs here.
    #[test]
    fn a_slot_does_not_wait_for_the_wal_writer() {
        use crate::engine::{Engine, EngineOptions};
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(EngineOptions {
            data_dir: dir.path().into(),
            settings: vec![("wal_level".into(), "logical".into())],
            ..Default::default()
        }).unwrap();
        let mut a = e.connect(1, "postgres", "postgres", "a").unwrap();
        a.query("CREATE SEQUENCE s").unwrap();
        let store = a.state.db.store.clone();
        // (One started by now ends once nothing waits. The flag then keeps others from it.)
        while store.wal_writer.swap(true, Ordering::AcqRel) {
            store.wait_durable(store.assigned_ts()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        a.query("BEGIN; SELECT nextval('s'); ROLLBACK").unwrap();
        let logged = store.assigned_ts();
        assert!(store.visible_ts() < logged);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut b = e.connect(2, "postgres", "postgres", "b").unwrap();
            let made = b.query("SELECT pg_create_logical_replication_slot('x', 'test_decoding')").map(|_| ());
            let _ = tx.send(made);
        });
        rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the slot waits for the WAL writer").unwrap();
        assert!(store.visible_ts() >= logged);
    }

    #[test]
    fn failed_wal_directory_sync_stops_manifest_publication() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, ..Default::default() }).unwrap();
        let prefix = put(&s, "prefix", Some("ok"));
        s.fail_wal_dir_sync.store(true, Ordering::Relaxed);
        let err = s.rotate().unwrap_err();
        assert_eq!(err.code, crate::error::code::IO_ERROR);
        assert_eq!(err.severity, crate::error::Severity::Fatal);
        assert!(write_manifest(&s, &s.manifest.lock()).is_err());
        assert!(s.commit(vec![(b"later".to_vec(), None)], |_| Ok(())).is_err());
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        assert_eq!(s.visible_ts(), prefix);
        assert_eq!(s.get(b"prefix", prefix).unwrap().as_deref(), Some(&b"ok"[..]));
    }

    #[test]
    fn failed_rotation_sync_fences_pending_commits() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: true, background: false, ..Default::default() }).unwrap();
        let prefix = s.durable_ts();
        let pending = s.commit_async(vec![(b"a".to_vec(), None)], |_, _| Ok(()), 60_000).unwrap();
        s.commit.lock().wal.handle().fail_next_sync_data.store(true, Ordering::Relaxed);
        assert!(s.rotate().is_err());
        assert!(s.wait_durable(pending).is_err());
        assert!(s.commit_with(vec![(b"b".to_vec(), None)], |_, _| Ok(()), |_| {}).is_err());
        assert_eq!(s.durable_ts(), prefix);
    }

    #[test]
    fn rotation_failure_cannot_abort_a_visible_async_commit() {
        let dir = tempfile::tempdir().unwrap();
        let opts = StoreOptions { sync: true, background: false, memtable_bytes: 256, ..Default::default() };
        let s = Store::open(dir.path(), opts).unwrap();
        // Leave the memtable just short of rotation. The async commit fills it.
        for key in ["a", "b", "c", "d"] {
            put(&s, key, Some("v"));
        }
        let prefix = s.durable_ts();
        s.commit.lock().wal.handle().fail_next_sync_data.store(true, Ordering::Relaxed);
        let ts = s.commit_async(vec![(b"e".to_vec(), Some(Bytes::from_static(b"v")))], |_, _| Ok(()), 60_000).unwrap();
        assert!(s.closed.load(Ordering::Acquire));
        assert_eq!(s.visible_ts(), ts);
        assert_eq!(s.get(b"e", ts).unwrap().as_deref(), Some(&b"v"[..]));
        assert_eq!(s.durable_ts(), prefix);
        assert!(s.wait_durable(ts).is_err());
        assert!(s.commit(vec![(b"later".to_vec(), None)], |_| Ok(())).is_err());
    }

    /// An asynchronous commit is visible as soon as it returns, and the WAL writer makes it
    /// durable within its delay; a synchronous commit after it covers it at once.
    #[test]
    fn async_commits_visible_then_durable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { sync: true, ..StoreOptions::default() }).unwrap();
        let t1 = store.commit_async(vec![(b"a".to_vec(), Some(Bytes::from_static(b"1")))], |_, _| Ok(()), 50).unwrap();
        assert_eq!(store.visible_ts(), t1);
        assert_eq!(store.get(b"a", t1).unwrap().as_deref(), Some(&b"1"[..]));
        let start = std::time::Instant::now();
        while store.durable.load(Ordering::Acquire) < t1 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "never made durable");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let t2 = store.commit_async(vec![(b"b".to_vec(), Some(Bytes::from_static(b"2")))], |_, _| Ok(()), 10_000).unwrap();
        let t3 = put(&store, "c", Some("3"));
        assert!(t3 > t2 && store.durable.load(Ordering::Acquire) >= t3);
        drop(store);
        let store = Store::open(dir.path(), StoreOptions::default()).unwrap();
        assert_eq!(scan_all(&store, store.visible_ts()).len(), 3);
    }

    fn opts() -> StoreOptions {
        StoreOptions {
            memtable_bytes: 4096,
            sync: false,
            l0_compaction_trigger: 3,
            ..Default::default()
        }
    }

    fn put(s: &Arc<Store>, k: &str, v: Option<&str>) -> u64 {
        s.commit(
            vec![(k.as_bytes().to_vec(), v.map(|v| Bytes::from(v.to_string())))],
            |_| Ok(()),
        )
        .unwrap()
    }

    #[test]
    fn close_rewrite_preserves_unrelated_l1_and_pending_ingest() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, ..Default::default() }).unwrap();
        put(&s, "m0000", Some("middle"));
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let middle = s.view().l1[0].meta.id;
        let spill = s.spill_dir();
        std::fs::create_dir_all(&spill).unwrap();
        let mut runs = Vec::new();
        for (id, prefix) in [(1000, "a"), (1001, "z")] {
            let mut w = SstWriter::create_run_v1(&spill, id, true).unwrap();
            for i in 0..256 {
                w.add(&mvcc_key(format!("{prefix}{i:04}").as_bytes(), 1), Some(&[1; 80])).unwrap();
            }
            runs.push(Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap()));
        }
        s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, runs).unwrap();
        assert_eq!(s.view().l1.iter().filter(|f| f.meta.commit_ts.is_some()).count(), 2);
        // The state a concurrent ingest can leave between close's flush and rewrite:
        // its manifest L0 entry is still a Frozen::Sst, absent from view.l0.
        s.commit_sorted(1, &mut std::iter::once(Ok((b"n0000".to_vec(), Some(Bytes::from_static(b"pending"))))), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, Vec::new()).unwrap();
        let pending: Vec<_> = s.manifest.lock().l0.iter().map(|m| m.id).collect();
        assert_eq!(pending.len(), 1);
        assert!(s.view().l0.is_empty());
        assert!(s.view().imm.iter().any(|f| matches!(f, Frozen::Sst(_))));
        s.rewrite_linked_l1_for_close().unwrap();
        assert_eq!(s.manifest.lock().l0.iter().map(|m| m.id).collect::<Vec<_>>(), pending);
        assert!(s.view().l0.is_empty());
        assert!(s.view().l1.iter().any(|f| f.meta.id == middle), "the ordinary file between the linked ranges is untouched");
        assert!(s.view().l1.iter().all(|f| f.meta.commit_ts.is_none()));
        assert_eq!(s.get(b"n0000", s.visible_ts()).unwrap().as_deref(), Some(&b"pending"[..]));
        s.close().unwrap();
        assert!(s.view().l1.iter().any(|f| f.meta.id == middle));
        drop(s);
        let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, ..Default::default() }).unwrap();
        assert_eq!(s.get(b"m0000", s.visible_ts()).unwrap().as_deref(), Some(&b"middle"[..]));
        assert_eq!(s.get(b"n0000", s.visible_ts()).unwrap().as_deref(), Some(&b"pending"[..]));
        assert_eq!(s.scan(b"a", b"b", s.visible_ts()).count(), 256);
        assert_eq!(s.scan(b"z", b"{", s.visible_ts()).count(), 256);
    }

    /// One point reader over every kind of source at once (memtable, a frozen memtable, an
    /// ingested commit's frozen file, L0, L1), keys read in order and out of it: `get_with` and
    /// `first_with` answer as a scan does, the blocks a reader keeps never another source's.
    #[test]
    fn point_reads_over_every_source() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 64 << 10, sync: false, background: false, ..Default::default() }).unwrap();
        let key = |i: u32| format!("k{i:05}").into_bytes();
        let commit = |s: &Arc<Store>, keys: &mut dyn Iterator<Item = u32>, tag: &str| {
            let w: Vec<_> = keys.map(|i| (key(i), (i % 11 != 3).then(|| Bytes::from(format!("{tag}{i}"))))).collect();
            s.commit(w, |_| Ok(())).unwrap();
        };
        commit(&s, &mut (0..3000).step_by(2), "l1-");
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        commit(&s, &mut (1..3000).step_by(6), "l0-");
        s.flush_memtables().unwrap();
        commit(&s, &mut (2..3000).step_by(10), "frozen-");
        s.rotate().unwrap();
        // (Big enough to be its commit's file, ahead of the frozen memtable.)
        commit(&s, &mut (3..3000).step_by(4), "ingested-");
        commit(&s, &mut (5..3000).step_by(14), "mem-");
        let v = s.view();
        assert!(v.imm.iter().any(|f| matches!(f, Frozen::Mem(_))) && v.imm.iter().any(|f| matches!(f, Frozen::Sst(_))));
        assert!(!v.l0.is_empty() && !v.l1.is_empty());
        drop(v);
        let ts = s.visible_ts();
        let all: Vec<(Vec<u8>, Bytes)> = s.scan(b"", b"", ts).map(|r| r.unwrap()).collect();
        let order: Vec<u32> = (0..3000).chain((0..3000).rev().step_by(7)).collect();
        let mut r = s.point_reader(ts, true);
        for &i in &order {
            let k = key(i);
            let want = all.iter().find(|(x, _)| *x == k).map(|e| e.1.clone());
            assert_eq!(s.get_with(&mut r, &k, true).unwrap().and_then(|v| v.1), want, "get {i}");
            let end = key(i + 5);
            let first = all.iter().find(|(x, _)| *x >= k && *x < end).cloned();
            match s.first_with(&mut r, &k, &end, true).unwrap() {
                point::First::Row(fk, fv) => assert_eq!(Some((fk, fv)), first, "first from {i}"),
                point::First::None => assert_eq!(first, None, "first from {i}"),
                point::First::Unknown => {}
            }
        }
    }

    /// Files above the last level passed by their relations' keys (`rels::Rels`): point reads,
    /// a range's first row and sorted multi-gets of keys of a relation an upper file has no key
    /// of, of keys just outside and at the bounds of its keys of one, deleted there or by a range
    /// deletion, at a snapshot before its writes and after, read as a scan reads them; again
    /// while another thread flushes and compacts. Each range's scan and walk too.
    #[test]
    fn upper_files_passed_by_their_relations() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 64 << 10, sync: false, background: false, ..Default::default() }).unwrap();
        // (Relations 7 and 9; a catalog key (relation 1) makes an upper file's range span both.)
        let key = |rel: u8, i: u32| [&[0, 0, 0, rel, 0, 0, 0, 1][..], &i.to_be_bytes()].concat();
        let val = |tag: &str, i: u32| Bytes::from(format!("{tag}{i}"));
        for rel in [7, 9] {
            s.commit((0..2000u32).map(|i| (key(rel, i), Some(val("l1-", i)))).collect(), |_| Ok(())).unwrap();
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let old = s.visible_ts();
        let _pin = s.pin(old);
        // An L0 file: relation 7's keys 1000 to 1010 (1000 deleted) and a catalog key; a frozen
        // memtable: relation 9's last key deleted; the active one: its first key written.
        let mut w: Vec<_> = (1000..=1010u32).map(|i| (key(7, i), (i != 1000).then(|| val("l0-", i)))).collect();
        w.insert(0, (key(1, 5), Some(val("cat", 5))));
        s.commit(w, |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.commit(vec![(key(9, 1999), None)], |_| Ok(())).unwrap();
        s.rotate().unwrap();
        s.commit(vec![(key(9, 0), Some(val("mem-", 0)))], |_| Ok(())).unwrap();
        let v = s.view();
        assert!(v.l0.len() == 1 && v.imm.len() == 1 && !v.l1.is_empty());
        let r = v.l0[0].rels();
        assert_eq!(r.spans(), Some(vec![(key(1, 5), key(1, 5)), (key(7, 1000), key(7, 1010))]));
        assert!(r.may_hold_key(&key(7, 1000)) && r.may_hold_key(&key(7, 1010)) && r.may_hold_key(&key(7, 1005)));
        assert!(!r.may_hold_key(&key(7, 999)) && !r.may_hold_key(&key(7, 1011)) && !r.may_hold_key(&key(9, 1005)));
        assert!(r.may_hold_range(&key(7, 1010), &key(7, 1011)) && !r.may_hold_range(&key(7, 1011), &key(7, 2000)));
        assert!(r.may_hold_range(&key(7, 990), &key(7, 1001)) && !r.may_hold_range(&key(7, 990), &key(7, 1000)));
        assert!(r.may_hold_span(&key(7, 0), &key(7, 1000)) && !r.may_hold_span(&key(7, 0), &key(7, 999)));
        // (Where its next key is at the earliest: a walk's gap.)
        assert_eq!(r.clear_from(&key(7, 999)), Some(Some(key(7, 1000))));
        assert_eq!(r.clear_from(&key(7, 1000)), Some(Some(key(7, 1000))));
        assert_eq!(r.clear_from(&key(7, 1005)), None);
        assert_eq!(r.clear_from(&key(7, 1010)), None);
        assert_eq!(r.clear_from(&key(7, 1011)), Some(Some(vec![0, 0, 0, 7, 0, 0, 0, 2])));
        assert_eq!(r.clear_from(&key(9, 5)), Some(Some(vec![0, 0, 0, 9, 0, 0, 0, 2])));
        drop(v);
        let check = |s: &Arc<Store>, ts: u64, what: &str| {
            let all: BTreeMap<Vec<u8>, Bytes> = s.scan(b"", b"", ts).map(|r| r.unwrap()).collect();
            let mut r = s.point_reader(ts, true);
            let mut walk = s.entry_walk(ts);
            for rel in [7, 9] {
                for i in 0..=2000u32 {
                    let k = key(rel, i);
                    assert_eq!(s.get_with(&mut r, &k, true).unwrap().and_then(|v| v.1), all.get(&k).cloned(), "{what}: get {rel}/{i}");
                    let end = key(rel, i + 3);
                    let first = all.range(k.clone()..end.clone()).next().map(|(k, v)| (k.clone(), v.clone()));
                    match s.first_with(&mut r, &k, &end, true).unwrap() {
                        point::First::Row(fk, fv) => assert_eq!(Some((fk, fv)), first.clone(), "{what}: first from {rel}/{i}"),
                        point::First::None => assert_eq!(first, None, "{what}: first from {rel}/{i}"),
                        point::First::Unknown => {}
                    }
                    // (A range's scan, whose sources leave out files without a key of it, and a
                    // walk of it, which passes them.)
                    let want: Vec<(Vec<u8>, Bytes)> = all.range(k.clone()..end.clone()).map(|(k, v)| (k.clone(), v.clone())).collect();
                    let got: Vec<(Vec<u8>, Bytes)> = s.scan(&k, &end, ts).map(|r| r.unwrap()).collect();
                    assert_eq!(got, want, "{what}: scan from {rel}/{i}");
                    let mut walked = Vec::new();
                    if walk.range(&k, &end, &mut |v| {
                        walked.push(Bytes::copy_from_slice(v));
                        true
                    }).unwrap() {
                        assert_eq!(walked, want.iter().map(|w| w.1.clone()).collect::<Vec<_>>(), "{what}: walk from {rel}/{i}");
                    }
                    let mut lent = None;
                    match s.first_to(&mut r, &k, &end, &mut |v| lent = Some(Bytes::copy_from_slice(v))).unwrap() {
                        point::First::Row(..) => assert_eq!(lent, first.map(|f| f.1), "{what}: first_to from {rel}/{i}"),
                        point::First::None => assert_eq!(first, None, "{what}: first_to from {rel}/{i}"),
                        point::First::Unknown => {}
                    }
                }
            }
            let batches: [(u8, u32, u8, u32); 9] =
                [(7, 0, 7, 999), (7, 990, 7, 1020), (7, 1011, 7, 1499), (7, 1490, 7, 1610), (7, 1602, 7, 2000), (9, 0, 9, 10), (9, 1, 9, 1998), (9, 1990, 9, 2000), (7, 1995, 9, 5)];
            for (ra, a, rb, b) in batches {
                let keys: Vec<Vec<u8>> = if ra == rb { (a..=b).map(|i| key(ra, i)).collect() } else { (a..2000).map(|i| key(ra, i)).chain((0..=b).map(|i| key(rb, i))).collect() };
                let want: Vec<Option<Bytes>> = keys.iter().map(|k| all.get(k).cloned()).collect();
                assert_eq!(s.get_sorted(&keys, ts, true).unwrap(), want, "{what}: batch {ra}/{a} to {rb}/{b}");
            }
        };
        check(&s, old, "before the writes");
        check(&s, s.visible_ts(), "after the writes");
        // A range deletion of relation 7's keys 1500 to 1599 in an L0 file of its own, with
        // a key after it.
        s.commit(vec![(rdel::marker_key(&key(7, 1500)), Some(Bytes::from(key(7, 1600)))), (key(7, 1601), Some(val("rd-", 1601)))], |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        // (The frozen memtable and the active one written: three L0 files.)
        assert_eq!(s.view().l0.len(), 3);
        check(&s, old, "before the range deletion");
        check(&s, s.visible_ts(), "after the range deletion");
        // Writes flushed and compacted while readers read (each over the view it was made with).
        let stop = AtomicBool::new(false);
        std::thread::scope(|sc| {
            sc.spawn(|| {
                for i in 0..6u32 {
                    s.commit(vec![(key(7, 1700 + i), Some(val("bg-", i)))], |_| Ok(())).unwrap();
                    s.flush_memtables().unwrap();
                    if i % 3 == 2 {
                        s.compact().unwrap();
                    }
                }
                stop.store(true, Ordering::Release);
            });
            while !stop.load(Ordering::Acquire) {
                check(&s, s.visible_ts(), "while flushing");
            }
        });
        check(&s, s.visible_ts(), "after the flushes");
    }

    /// Point readers made one after another on a thread take the buffers the last one left
    /// (`point::PointReader`'s spare): over two stores whose views have other numbers of
    /// sources, readers alternating between them, and a second reader made while one is alive,
    /// each reads what a scan reads (no block another reader or view held answers it).
    #[test]
    fn point_readers_one_after_another() {
        let key = |i: u32| format!("k{i:05}").into_bytes();
        let open = |dir: &std::path::Path| {
            Store::open(dir, StoreOptions { memtable_bytes: 64 << 10, sync: false, background: false, ..Default::default() }).unwrap()
        };
        let commit = |s: &Arc<Store>, keys: &mut dyn Iterator<Item = u32>, tag: &str| {
            let w: Vec<_> = keys.map(|i| (key(i), (i % 13 != 5).then(|| Bytes::from(format!("{tag}{i}"))))).collect();
            s.commit(w, |_| Ok(())).unwrap();
        };
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, b) = (open(da.path()), open(db.path()));
        // (`a`: L1 and three L0 files; `b`: L1 alone.)
        commit(&a, &mut (0..2000), "a-l1-");
        a.flush_memtables().unwrap();
        a.compact().unwrap();
        for t in 0..3 {
            commit(&a, &mut (t..2000).step_by(5), &format!("a-l0{t}-"));
            a.flush_memtables().unwrap();
        }
        commit(&b, &mut (0..2000).step_by(3), "b-l1-");
        b.flush_memtables().unwrap();
        b.compact().unwrap();
        assert_eq!(a.view().l0.len(), 3);
        assert!(b.view().l0.is_empty() && !b.view().l1.is_empty());
        let rows = |s: &Arc<Store>| -> Vec<(Vec<u8>, Bytes)> { s.scan(b"", b"", s.visible_ts()).map(|r| r.unwrap()).collect() };
        let (ra, rb) = (rows(&a), rows(&b));
        for i in (0..2000).step_by(7) {
            let k = key(i);
            let end = key(i + 3);
            for (s, all) in [(&a, &ra), (&b, &rb)] {
                let ts = s.visible_ts();
                let mut r = s.point_reader(ts, false);
                let want = all.iter().find(|(x, _)| *x == k).map(|e| e.1.clone());
                assert_eq!(s.get_with(&mut r, &k, true).unwrap().and_then(|v| v.1), want, "get {i}");
                let mut r2 = s.point_reader(ts, true);
                let first = all.iter().find(|(x, _)| *x >= k && *x < end).cloned();
                match s.first_with(&mut r2, &k, &end, true).unwrap() {
                    point::First::Row(fk, fv) => assert_eq!(Some((fk, fv)), first, "first from {i}"),
                    point::First::None => assert_eq!(first, None, "first from {i}"),
                    point::First::Unknown => {}
                }
                drop(r2);
                assert_eq!(s.get_with(&mut r, &k, true).unwrap().and_then(|v| v.1), want, "get {i} again");
            }
        }
    }

    /// A commit's linked run in L1 of a store with column blocks is written again in the
    /// bottom level's form by the reclaim thread (`Store::unsettled`):
    /// column blocks, versions at the commit's ts, blocks a compaction may copy; the rows read
    /// the same, and after a reopen. A store without column blocks leaves the run as it is.
    #[test]
    fn a_linked_run_in_l1_gets_column_blocks_in_the_background() {
        use crate::types::Value;
        for cols in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let o = || StoreOptions { memtable_bytes: 1 << 20, sync: false, background: true, colblocks: cols, ..Default::default() };
            let mut s = Store::open(dir.path(), o()).unwrap();
            let spill = dir.path().join(SPILL_DIR);
            std::fs::create_dir_all(&spill).unwrap();
            // (A table's rows, as a load's run holds them: its prefix then a row id.)
            let key = |i: u64| [&[0u8, 0, 0, 9, 0, 0, 0, 0][..], &i.to_be_bytes()[..]].concat();
            let value = |i: u64| {
                let mut b = vec![row::ROW_HEADER];
                sst::put_varint(&mut b, 100 + i);
                b.extend(row::encode_row(&[Value::Int8(i as i64), Value::Text(format!("row {i}").into()), Value::Int4(7)]));
                b
            };
            let mut w = SstWriter::create_run(&spill, 1, true).unwrap();
            for i in 0..5000 {
                w.add(&mvcc_key(&key(i), 3), Some(&value(i))).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            // (And an index's entries, as a REINDEX's run holds them: left as they are.)
            let entry = |i: u64| [&[0u8, 0, 0, 9, 0, 0, 0, 1][..], &i.to_be_bytes()[..]].concat();
            let mut w = SstWriter::create_run(&spill, 2, true).unwrap();
            for i in 0..5000 {
                w.add(&mvcc_key(&entry(i), 3), Some(&key(i))).unwrap();
            }
            let entries = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            let ts = s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run, entries]).unwrap();
            let in_l1 = |s: &Store| s.view().l1.iter().find(|f| f.meta.first_key.starts_with(&[0, 0, 0, 9, 0, 0, 0, 0])).cloned();
            let index_file = |s: &Store| s.view().l1.iter().find(|f| f.meta.first_key.starts_with(&[0, 0, 0, 9, 0, 0, 0, 1])).cloned();
            let file = |s: &Store| in_l1(s).unwrap();
            // (In L1 at the commit, or by `place_linked` when the commit found `bg` busy.)
            let start = std::time::Instant::now();
            while in_l1(&s).is_none() && start.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(file(&s).meta.commit_ts, Some(ts), "cols={cols}");
            if cols {
                // (Not while commits come, `SETTLE_QUIET`: a load's later statements read the run.)
                let busy_until = std::time::Instant::now() + std::time::Duration::from_millis(2500);
                let mut n = 0;
                while std::time::Instant::now() < busy_until {
                    put(&s, &format!("z{n}"), Some("v"));
                    n += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                assert_eq!(file(&s).meta.commit_ts, Some(ts), "written again while commits came");
                // (Then once none has come for a while; the thread looks every second.)
                let start = std::time::Instant::now();
                while file(&s).meta.commit_ts.is_some() && start.elapsed() < std::time::Duration::from_secs(30) {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                let f = file(&s);
                assert_eq!((f.meta.commit_ts, f.meta.cols), (None, true), "not written again");
                assert!(f.meta.clean.as_ref().is_some_and(|c| c.count() > 0), "no clean blocks");
                // (The thread's next looks find nothing more to write.)
                std::thread::sleep(std::time::Duration::from_millis(1500));
                assert_eq!(index_file(&s).map(|f| f.meta.commit_ts), Some(Some(ts)), "the index's run written again");
            } else {
                assert!(!s.unsettled(&file(&s)));
            }
            let check = |s: &Store| {
                for i in (0..5000).step_by(97) {
                    assert_eq!(s.get_version(&key(i), ts).unwrap(), Some((ts, Some(Bytes::from(value(i))))), "cols={cols} row {i}");
                }
            };
            check(&s);
            s.close().unwrap();
            drop(s);
            s = Store::open(dir.path(), o()).unwrap();
            check(&s);
            assert!(file(&s).meta.commit_ts.is_none(), "cols={cols}: a clean close writes it again either way");
        }
    }

    /// A load's linked run written again (`reclaim_one`, as `unsettled` has the reclaim thread
    /// do) from the file as it was before the table's rows were updated and deleted, flushed
    /// and (some rounds) compacted: the rewrite goes in only if the file is still the one it
    /// read (a compaction that marked or replaced it wins), and every row reads its newest
    /// version once, while a snapshot from before the writes reads the load's.
    #[test]
    fn a_settling_run_meets_writes_to_its_rows() {
        use crate::types::Value;
        let key = |i: u64| [&[0u8, 0, 0, 9, 0, 0, 0, 0][..], &i.to_be_bytes()[..]].concat();
        let value = |i: u64, version: i64| {
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + i);
            b.extend(row::encode_row(&[Value::Int8(i as i64), Value::Text(format!("row {i}").into()), Value::Int8(version)]));
            b
        };
        let version_of = |v: &[u8]| -> i64 {
            let mut pos = 1;
            sst::get_varint(v, &mut pos).unwrap();
            match row::decode_row(&v[pos..]).unwrap().last() {
                Some(Value::Int8(g)) => *g,
                other => panic!("{other:?}"),
            }
        };
        let (lo, hi) = ([0u8, 0, 0, 9, 0, 0, 0, 0].to_vec(), [0u8, 0, 0, 9, 0, 0, 0, 1].to_vec());
        for round in [0u64, 1, 3, 2] {
            let dir = tempfile::tempdir().unwrap();
            let o = || StoreOptions { memtable_bytes: 1 << 16, sync: false, background: false, colblocks: true, target_file_bytes: 256 << 10, ..Default::default() };
            let s = Store::open(dir.path(), o()).unwrap();
            let spill = dir.path().join(SPILL_DIR);
            std::fs::create_dir_all(&spill).unwrap();
            let mut w = SstWriter::create_run(&spill, 1, true).unwrap();
            for i in 0..4000 {
                w.add(&mvcc_key(&key(i), 3), Some(&value(i, 0))).unwrap();
            }
            let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
            s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
            let f = s.view().l1.iter().find(|x| x.meta.first_key.starts_with(&lo)).cloned().unwrap();
            assert!(s.unsettled(&f));
            let before = s.visible_ts();
            let pin = s.pin(before);
            // (Every 11th row deleted and, in rounds 0 and 1, every 7th updated, in four commits,
            // each flushed; odd rounds compact them over the run: with updates the run is merged
            // into a new file, with deletions alone its dead entries are marked in it, same id.)
            let updates = round < 2;
            let mut want: Vec<Option<i64>> = vec![Some(0); 4000];
            for step in 0..4u64 {
                let mut writes: std::collections::BTreeMap<Vec<u8>, Option<Bytes>> = Default::default();
                for i in (step..4000).step_by(7 * 4).filter(|_| updates) {
                    writes.insert(key(i), Some(Bytes::from(value(i, 1 + round as i64))));
                    want[i as usize] = Some(1 + round as i64);
                }
                for i in (step * 11..4000).step_by(11 * 4) {
                    writes.insert(key(i), None);
                    want[i as usize] = None;
                }
                s.commit(writes.into_iter().collect(), |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
            }
            // (A snapshot from before the writes reads the load's; then it goes, so the
            // compaction may drop or mark what it no longer needs.)
            for i in (0..4000u64).step_by(13) {
                assert_eq!(s.get(&key(i), before).unwrap().map(|v| version_of(&v)), Some(0), "round {round} row {i} before");
            }
            drop(pin);
            if round % 2 == 1 {
                s.compact().unwrap();
                let marked = s.view().l1.iter().any(|x| x.meta.id == f.meta.id && !Arc::ptr_eq(x, &f));
                assert_eq!(marked, !updates, "round {round}: the run {}", if marked { "marked" } else { "not marked" });
            }
            // (The rewrite read `f` before those writes, and goes in after them.)
            let same = s.view().l1.iter().any(|x| Arc::ptr_eq(x, &f));
            assert_eq!(s.reclaim_one(&f, None).unwrap(), same, "round {round}");
            // (What is left unsettled, written again now; then everything merged.)
            while let Some(u) = s.view().l1.iter().find(|x| s.unsettled(x)).cloned() {
                s.reclaim_one(&u, None).unwrap();
            }
            s.compact().unwrap();
            let now = s.visible_ts();
            for i in 0..4000u64 {
                assert_eq!(s.get(&key(i), now).unwrap().map(|v| version_of(&v)), want[i as usize], "round {round} row {i}");
            }
            let n = s.scan(&lo, &hi, now).count();
            assert_eq!(n, want.iter().filter(|x| x.is_some()).count(), "round {round}: a row twice or lost");
        }
    }

    /// `keys_changed_since` lists each key of a range with a version newer than `ts` once:
    /// from the memtable (a deletion too), an L0 file, an L1 file and a linked run, not the
    /// versions at or before `ts` nor keys outside the range.
    #[test]
    fn keys_changed_since_lists_the_newer_versions_keys() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 1 << 20, sync: false, background: false, ..Default::default() }).unwrap();
        let k = |i: u32| format!("k{i:03}");
        for i in 0..60 {
            put(&s, &k(i), Some("a"));
        }
        put(&s, "j000", Some("a"));
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let ts = s.visible_ts();
        // (Newer: in L1 after a compaction, in L0, in the memtable, and a linked run.)
        for i in [3, 9] {
            put(&s, &k(i), Some("b"));
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        for i in [14, 21] {
            put(&s, &k(i), Some("c"));
        }
        s.flush_memtables().unwrap();
        put(&s, &k(21), Some("d"));
        put(&s, &k(30), None);
        put(&s, "j001", Some("outside"));
        let spill = dir.path().join(SPILL_DIR);
        std::fs::create_dir_all(&spill).unwrap();
        let mut w = SstWriter::create_run(&spill, 1, true).unwrap();
        for i in 70..73 {
            w.add(&mvcc_key(k(i).as_bytes(), 3), Some(b"run")).unwrap();
        }
        let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap());
        s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
        let want: Vec<Vec<u8>> = [3, 9, 14, 21, 30, 70, 71, 72].into_iter().map(|i| k(i).into_bytes()).collect();
        assert_eq!(s.keys_changed_since(b"k", b"l", ts).unwrap(), want);
        assert!(s.keys_changed_since(b"k", b"l", s.visible_ts()).unwrap().is_empty());
    }

    /// A linked run whose keys no other source holds goes to L1 as it is (written once);
    /// one overlapping a file's or a memtable's keys, or not compressed, goes to L0. Reads,
    /// older snapshots and a crash's recovery see them all as the commit's.
    #[test]
    fn lone_linked_runs_go_to_l1() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { memtable_bytes: 1 << 20, sync: false, background: false, ..Default::default() };
        let mut s = Store::open(dir.path(), o()).unwrap();
        // (Two files: what lies between them is no file's.)
        put(&s, "a0005", Some("old"));
        s.flush_memtables().unwrap();
        put(&s, "c0001", Some("old"));
        s.flush_memtables().unwrap();
        put(&s, "d0001", Some("mem"));
        let before = s.visible_ts();
        let spill = dir.path().join(SPILL_DIR);
        std::fs::create_dir_all(&spill).unwrap();
        let val = |p: &str, i: u32| format!("{p}{i}-{}", "v".repeat(30));
        let mut id = 1000;
        // (Format 2, plain values, a bulk load's or index build's: `p` "b". Else format 1, as
        // builds before wrote every run and a merge of runs still does: a value's tag 1,
        // present; every 9th a deletion, tag 0.)
        let deleted = |p: &str, i: u32| p != "b" && i % 9 == 4;
        let mut run = |p: &str, n: u32, compress: bool| -> Arc<SstReader> {
            id += 1;
            let mut w = match (p, compress) {
                ("b", _) => SstWriter::create_run(&spill, id, true),
                (_, true) => SstWriter::create_run_v1(&spill, id, true),
                (_, false) => SstWriter::create_temp(&spill, id),
            }
            .unwrap();
            for i in 0..n {
                let v: Vec<u8> = match p {
                    "b" => val(p, i).into_bytes(),
                    _ if deleted(p, i) => vec![0],
                    _ => [&[1u8][..], val(p, i).as_bytes()].concat(),
                };
                w.add(&mvcc_key(format!("{p}{i:04}").as_bytes(), 3), Some(&v)).unwrap();
            }
            Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap())
        };
        // b: alone (format 2); a: overlaps a file; d: overlaps the memtable; e: not compressed.
        let linked = vec![run("b", 3000, true), run("a", 50, true), run("d", 50, true), run("e", 50, false)];
        let ts = s
            .commit_sorted(0, &mut std::iter::empty::<Result<(Vec<u8>, Option<Bytes>)>>(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, linked)
            .unwrap();
        assert_eq!(s.view().l1.iter().filter(|f| f.meta.commit_ts == Some(ts)).count(), 1);
        let check = |s: &Store, compacted: bool| {
            for (p, n) in [("b", 3000u32), ("a", 50), ("d", 50), ("e", 50)] {
                for i in (0..n).filter(|i| i % 7 == 0 || *i < 6) {
                    let k = format!("{p}{i:04}");
                    let want = (!deleted(p, i)).then(|| val(p, i));
                    let got = s.get(k.as_bytes(), ts).unwrap().map(|v| String::from_utf8(v.to_vec()).unwrap());
                    assert_eq!(got, want, "{k}");
                    let version = s.get_version(k.as_bytes(), ts).unwrap().map(|v| v.0);
                    if !compacted || want.is_some() {
                        assert_eq!(version, Some(ts), "{k}, compacted={compacted}");
                    } else {
                        assert!(version.is_none() || version == Some(ts), "{k}: {version:?}");
                    }
                }
            }
            assert_eq!(s.get(b"c0001", ts).unwrap().as_deref(), Some(&b"old"[..]));
            let bs = scan_all(s, ts).iter().filter(|(k, _)| k.starts_with('b')).count();
            assert_eq!(bs, 3000);
        };
        check(&s, false);
        assert!(s.view().l1.iter().any(|f| f.meta.commit_ts == Some(ts) && f.meta.first_key.starts_with(b"b")));
        // (Older snapshots see none of it.)
        assert_eq!(s.get(b"b0001", before).unwrap(), None);
        assert_eq!(s.get(b"d0001", before).unwrap().as_deref(), Some(&b"mem"[..]));
        // A crash: the WAL's commits replayed around the run.
        drop(s);
        s = Store::open(dir.path(), o()).unwrap();
        check(&s, false);
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        check(&s, true);
    }

    /// A clean close leaves L0 below its trigger however many sessions of a few writes the
    /// store had: a close compacts an L0 at its trigger, as an open does in the background.
    #[test]
    fn restarts_keep_l0_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { sync: false, ..Default::default() };
        let trigger = o().l0_compaction_trigger;
        for i in 0..50 {
            let s = Store::open(dir.path(), o()).unwrap();
            put(&s, &format!("k{i:03}"), Some("v"));
            assert_eq!(s.get(b"k000", s.visible_ts()).unwrap().as_deref(), Some(&b"v"[..]));
            s.close().unwrap();
            let v = s.view();
            assert!(v.l0.len() <= trigger, "restart {i}: {} L0 files", v.l0.len());
        }
        let s = Store::open(dir.path(), o()).unwrap();
        assert_eq!(scan_all(&s, s.visible_ts()).len(), 50);
    }

    /// Compaction rewrites only the L1 files an L0 file's keys overlap: one between two L0
    /// files' ranges stays, the outputs around it, and L1 stays in order without overlaps.
    #[test]
    fn compaction_leaves_l1_files_between_l0_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { sync: false, background: false, ..Default::default() };
        let mut s = Store::open(dir.path(), o()).unwrap();
        let fill = |s: &Arc<Store>, p: &str, v: &str| {
            for i in 0..200 {
                put(s, &format!("{p}{i:04}"), Some(v));
            }
            s.flush_memtables().unwrap();
        };
        fill(&s, "m", "m1");
        s.compact().unwrap();
        let mid = s.view().l1[0].meta.id;
        fill(&s, "a", "a1");
        fill(&s, "x", "x1");
        s.compact().unwrap();
        let l1 = |s: &Arc<Store>| s.view().l1.iter().map(|f| (f.meta.id, user_key(&f.meta.first_key).to_vec(), user_key(&f.meta.last_key).to_vec())).collect::<Vec<_>>();
        let files = l1(&s);
        assert_eq!(files.len(), 3, "{files:?}");
        assert_eq!(files[1].0, mid, "the file between stays");
        assert!(files.windows(2).all(|w| w[0].2 < w[1].1), "{files:?}");
        // (A version of one of its keys rewrites it.)
        put(&s, "m0100", Some("m2"));
        fill(&s, "b", "b1");
        s.compact().unwrap();
        let files = l1(&s);
        assert!(files.iter().all(|f| f.0 != mid), "{files:?}");
        assert!(files.windows(2).all(|w| w[0].2 < w[1].1), "{files:?}");
        for _ in 0..2 {
            let ts = s.visible_ts();
            let rows = scan_all(&s, ts);
            assert_eq!(rows.len(), 800);
            for (p, v) in [("a", "a1"), ("b", "b1"), ("m", "m1"), ("x", "x1")] {
                assert!(rows.iter().filter(|(k, _)| k.starts_with(p) && k != "m0100").all(|(_, x)| x == v), "{p}");
            }
            assert_eq!(s.get(b"m0100", ts).unwrap().as_deref(), Some(&b"m2"[..]));
            drop(s);
            s = Store::open(dir.path(), o()).unwrap();
        }
    }

    /// An L0 file whose range spans L1 files it has no keys in (a few writes to tables far
    /// apart) leaves them as they are: only the files holding one of its keys are merged.
    #[test]
    fn compaction_leaves_l1_files_an_l0_file_has_no_keys_in() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { sync: false, background: false, ..Default::default() };
        let mut s = Store::open(dir.path(), o()).unwrap();
        let fill = |s: &Arc<Store>, p: &str| {
            for i in 0..200 {
                put(s, &format!("{p}{i:04}"), Some(p));
            }
            s.flush_memtables().unwrap();
            s.compact().unwrap();
        };
        for p in ["c", "m", "q", "x"] {
            fill(&s, p);
        }
        let ids = |s: &Arc<Store>| s.view().l1.iter().map(|f| f.meta.id).collect::<Vec<_>>();
        let before = ids(&s);
        assert_eq!(before.len(), 4);
        // (One file from "a" to "z", with a key in the first and the last file's ranges only:
        // "c0100" in c's, "x0300" past x's last key, "n" between m's and q's.)
        for k in ["a0001", "c0100", "n0001", "x0300", "z0001"] {
            put(&s, k, Some("new"));
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let after = ids(&s);
        assert!(after.contains(&before[1]) && after.contains(&before[2]), "m's and q's files stay: {before:?} -> {after:?}");
        assert!(!after.contains(&before[0]), "c's file holds c0100: merged");
        let ranges = s.view().l1.iter().map(|f| (user_key(&f.meta.first_key).to_vec(), user_key(&f.meta.last_key).to_vec())).collect::<Vec<_>>();
        assert!(ranges.windows(2).all(|w| w[0].1 < w[1].0), "{ranges:?}");
        for _ in 0..2 {
            let ts = s.visible_ts();
            let rows = scan_all(&s, ts);
            assert_eq!(rows.len(), 804);
            for p in ["c", "m", "q", "x"] {
                assert!(rows.iter().filter(|(k, _)| k.starts_with(p) && k != "c0100" && k != "x0300").all(|(_, v)| v == p), "{p}");
            }
            for k in ["a0001", "c0100", "n0001", "x0300", "z0001"] {
                assert_eq!(s.get(k.as_bytes(), ts).unwrap().as_deref(), Some(&b"new"[..]), "{k}");
            }
            drop(s);
            s = Store::open(dir.path(), o()).unwrap();
        }
    }

    /// A bulk deletion's file compacts at once, below the L0 file count, and a few deletions
    /// stay in L0; the small files beside them go to L1 for little when nothing big is there.
    #[test]
    fn deletions_and_small_files_compact_below_the_file_count() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { memtable_bytes: 1 << 20, sync: false, background: false, ..Default::default() };
        let s = Store::open(dir.path(), o()).unwrap();
        // (One table's keys: their first 8 bytes alike, so compaction's outputs don't end
        // between them, `part_ends`.)
        let key = |i: u32| format!("table001{i:07}").into_bytes();
        // (Values zstd can't shrink much: the L1 file is far past `small_bytes`.)
        let h = |i: u32| (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
        let val = |i: u32| Bytes::from(format!("{:016x}{:016x}{:016x}", h(i), h(i ^ 0x55), h(i ^ 0xaa)));
        s.commit((0..200_000).map(|i| (key(i), Some(val(i)))).collect(), |_| Ok(())).unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let l1 = s.view().l1.iter().map(|f| f.meta.id).collect::<Vec<_>>();
        // (A few deletions: one small file over the big L1 file, which stays.)
        s.commit((0..1_000).map(|i| (key(i * 7), None)).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.maybe_compact().unwrap();
        assert_eq!(s.view().l0.len(), 1);
        assert_eq!(s.view().l1.iter().map(|f| f.meta.id).collect::<Vec<_>>(), l1);
        // (A third of the keys deleted, one commit: compacted.)
        s.commit((0..66_667).map(|i| (key(i * 3 + 1), None)).collect(), |_| Ok(())).unwrap();
        s.flush_all().unwrap();
        assert!(s.view().l0.len() < s.opts.l0_compaction_trigger);
        s.maybe_compact().unwrap();
        assert!(s.view().l0.is_empty());
        let ts = s.visible_ts();
        let want = (0..200_000u32).filter(|i| i % 3 != 1 && (i % 7 != 0 || i / 7 >= 1_000)).count();
        assert_eq!(s.scan(b"", b"", ts).count(), want);
        assert_eq!(s.view().l1.iter().map(|f| f.live_entries()).sum::<u64>(), want as u64);
        // (A small write alone, its keys in a small L1 file of their own: to L1 at once.)
        put(&s, "a0001", Some("x"));
        s.flush_memtables().unwrap();
        s.maybe_compact().unwrap();
        assert!(s.view().l0.is_empty());
        assert_eq!(s.get(b"a0001", s.visible_ts()).unwrap().as_deref(), Some(&b"x"[..]));
    }

    /// The reclaim thread writes marked files again on pressure (dead entries past
    /// `dead_percent` of the store's) or once the store is idle, and never while a client
    /// statement runs (`busy`).
    #[test]
    fn reclaim_thread_waits_for_pressure_or_idle_and_no_statement() {
        let marked_store = || {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, target_file_bytes: 1 << 20, ..Default::default() }).unwrap();
            let key = |i: u32| format!("table001{i:07}").into_bytes();
            s.commit((0..40_000).map(|i| (key(i), Some(Bytes::from(format!("{:032x}", (i as u128 + 7).pow(3)))))).collect(), |_| Ok(())).unwrap();
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            s.commit((0..40_000).filter(|i| i % 4 == 0).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            assert!(s.view().l1.iter().any(|f| reclaimable(f)));
            s.close().unwrap();
            dir
        };
        let busy = Arc::new(AtomicBool::new(true));
        let open = |dir: &Path, dead_percent: u32, idle: std::time::Duration| {
            let b = busy.clone();
            let reclaim = Reclaim { dead_percent, idle, busy: Some(Arc::new(move || b.load(Ordering::Relaxed))) };
            Store::open(dir, StoreOptions { sync: false, target_file_bytes: 1 << 20, reclaim, ..Default::default() }).unwrap()
        };
        let marked = |s: &Store| s.view().l1.iter().filter(|f| f.meta.dv.is_some()).count();
        let written_within = |s: &Store, secs: u64| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while marked(s) > 0 && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            marked(s) == 0
        };
        let rows = |s: &Store| s.scan(b"", b"", s.visible_ts()).count();
        // Pressure (a quarter dead) under the threshold: kept; over it: written again once no
        // statement runs.
        let dir = marked_store();
        busy.store(false, Ordering::Relaxed);
        let s = open(dir.path(), 50, std::time::Duration::MAX);
        assert!(!written_within(&s, 2));
        s.close().unwrap();
        busy.store(true, Ordering::Relaxed);
        let s = open(dir.path(), 20, std::time::Duration::MAX);
        assert!(!written_within(&s, 2));
        busy.store(false, Ordering::Relaxed);
        assert!(written_within(&s, 10));
        assert_eq!(rows(&s), 30_000);
        s.close().unwrap();
        // Idle: no commit and no statement for `idle`.
        let dir = marked_store();
        busy.store(true, Ordering::Relaxed);
        let s = open(dir.path(), 0, std::time::Duration::from_secs(1));
        assert!(!written_within(&s, 3));
        busy.store(false, Ordering::Relaxed);
        assert!(written_within(&s, 10));
        assert_eq!(rows(&s), 30_000);
        s.close().unwrap();
    }

    /// A compaction of L0 deletions alone over a big L1 file marks the entries they delete
    /// (and the versions under them) dead instead of writing the file again: the same file,
    /// read as before at every snapshot, after a reopen too; a snapshot older than a deletion
    /// gets the file written again; a later write in its range writes it again without them,
    /// as do deletions past half of it. The manifest keeps the sets across reopen.
    /// `mark_runs` marks the entries `mark_merged` does: a table's rows and an index's entries
    /// (their values derived from their keys), some keys with an older version a snapshot
    /// kept, deleted by two runs of a commit whose keys interleave (one of them with keys
    /// the file doesn't hold, before, between and after its own).
    #[test]
    fn mark_runs_marks_as_the_merge_does() {
        for index in [0u32, 3] {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, target_file_bytes: 1 << 20, ..Default::default() }).unwrap();
            let n = 6000u32;
            // (An index entry: its columns, then its row's key tail; its value the row's key.)
            let key = |i: u32| {
                let mut k = keys::index_prefix(9, index);
                k.extend_from_slice(format!("{:06}", i * 2).as_bytes());
                if index != 0 {
                    k.extend_from_slice(format!("r{i:06}").as_bytes());
                }
                k
            };
            let value = |i: u32, v: &str| match index {
                0 => Bytes::from(format!("{v} {i}")),
                _ => Bytes::from([&keys::index_prefix(9, 0)[..], format!("r{i:06}").as_bytes()].concat()),
            };
            s.commit((0..n).map(|i| (key(i), Some(value(i, "old")))).collect(), |_| Ok(())).unwrap();
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            // (Rows alone get a second version: an index entry's value is its key's.)
            let pin = s.pin(s.visible_ts());
            if index == 0 {
                s.commit((0..n).step_by(10).map(|i| (key(i), Some(value(i, "new")))).collect(), |_| Ok(())).unwrap();
                s.flush_memtables().unwrap();
                s.compact().unwrap();
            }
            drop(pin);
            let spill = dir.path().join(SPILL_DIR);
            std::fs::create_dir_all(&spill).unwrap();
            let run = |id: u64, keys: &mut dyn Iterator<Item = Vec<u8>>| {
                let mut w = SstWriter::create_run(&spill, id, false).unwrap();
                for k in keys {
                    w.add(&mvcc_key(&k, 7), None).unwrap();
                }
                Arc::new(SstReader::open(&spill, w.finish().unwrap(), s.opts.cache.clone()).unwrap())
            };
            // (Odd numbers are keys the file doesn't hold.)
            let absent = |i: u32| {
                let mut k = keys::index_prefix(9, index);
                k.extend_from_slice(format!("{:06}", i * 2 + 1).as_bytes());
                k
            };
            let mut a: Vec<Vec<u8>> = (0..n / 2).filter(|i| i % 3 == 0).map(key).chain([0, 700, 2 * n].map(absent)).collect();
            a.sort();
            let b = (0..n).filter(|i| i % 4 == 1 && i % 3 != 0).map(key);
            let linked = vec![run(1, &mut a.into_iter()), run(2, &mut { b })];
            s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, linked).unwrap();
            s.flush_all().unwrap();
            let view = s.view();
            assert_eq!((view.l0.len(), view.l1.len()), (2, 1), "index {index}");
            let f = view.l1[0].clone();
            let (lo, mut end) = (user_key(&f.meta.first_key).to_vec(), user_key(&f.meta.last_key).to_vec());
            end.extend_from_slice(&[0xFF; 9]);
            let horizon = s.gc_horizon();
            let runs: Vec<&Arc<SstReader>> = view.l0.iter().collect();
            // (Every other block in the cache: marked by what it holds as by the file.)
            assert_eq!(f.blocks_cached(), 0);
            let cached = (0..f.block_count()).step_by(2).inspect(|&i| drop(f.block(i).unwrap())).count();
            let used = s.opts.cache.used_bytes();
            let (Marked::Dead(fast), Marked::Dead(slow)) = (s.mark_runs(&f, &runs, &lo, &end, horizon).unwrap(), s.mark_merged(&f, &view.l0, &lo, &end, horizon).unwrap()) else {
                panic!("index {index}: not marked")
            };
            assert_eq!(fast.dead(), slow.dead(), "index {index}");
            // They went over to the marked file (the first), each as a reader of the file alone
            // has it; and over again where the next set adds none to a block.
            let read = |f: &SstReader| -> Vec<Vec<(Vec<u8>, Option<Vec<u8>>)>> {
                let block = |i| {
                    let (b, mut pos) = (f.block(i).unwrap(), sst::BlockPos::default());
                    let mut out = Vec::new();
                    b.at(0, &mut pos);
                    while pos.index() < b.len() {
                        out.push((pos.key().to_vec(), b.value_ref(&pos).map(<[u8]>::to_vec)));
                        b.step(&mut pos);
                    }
                    out
                };
                (0..f.block_count()).map(block).collect()
            };
            let afresh = |f: &SstReader| read(&SstReader::open(dir.path(), f.meta.clone(), BlockCache::new(1 << 20)).unwrap());
            assert!(cached > 2 && fast.blocks_cached() == cached, "index {index}: {} of {cached}", fast.blocks_cached());
            assert!(f.blocks_cached() == 0 && s.opts.cache.used_bytes() <= used + (16 << 10), "index {index}: in their stead");
            assert_eq!(read(&fast), afresh(&fast), "index {index}");
            let mut more = fast.dead().unwrap().clone();
            let last = fast.block_count() - 1;
            more.add(last, 0);
            let more = fast.with_dead(dir.path(), &more, 9).unwrap();
            assert!(more.blocks_cached() + 1 >= fast.block_count(), "index {index}");
            assert_eq!(read(&more), afresh(&more), "index {index}");
            // (A deleted row with an older version: both go.)
            let gone = |i: &u32| if i.is_multiple_of(3) { *i < n / 2 } else { i % 4 == 1 };
            let deleted = (0..n).filter(gone).count() as u64;
            let twice = if index == 0 { (0..n).filter(|i| i % 10 == 0 && gone(i)).count() as u64 } else { 0 };
            assert_eq!(fast.meta.dead, deleted + twice, "index {index}");
        }
    }

    /// A compaction's files begin with the blocks in the cache that hold what it had of the
    /// files they replace, and no other; none is pushed out for them.
    #[test]
    fn a_compaction_keeps_what_was_cached() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, target_file_bytes: 1 << 20, ..Default::default() }).unwrap();
        let key = |i: u32| format!("table001{i:07}").into_bytes();
        let val = |i: u32, n: u32| Bytes::from(format!("{:x}{n}", (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
        let n = 40_000u32;
        s.commit((0..n).map(|i| (key(i), Some(val(i, 0)))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let rows = |from: u32, to: u32| s.scan(&key(from), &key(to), s.visible_ts()).map(|r| r.unwrap()).collect::<Vec<_>>();
        // (The first half read.)
        assert_eq!(rows(0, n / 2).len(), n as usize / 2);
        let cached = || s.view().l1.iter().map(|f| (f.blocks_cached(), f.block_count())).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        let (before, all) = cached();
        assert!(before * 5 > all * 2 && before * 5 < all * 3, "half of it: {before} of {all}");
        let (used, old) = (s.opts.cache.used_bytes(), s.view().l1.clone());
        s.commit((0..n).step_by(2).map(|i| (key(i), Some(val(i, 1)))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l1.iter().all(|f| old.iter().all(|o| !Arc::ptr_eq(o, f))), "written again");
        let (after, all) = cached();
        assert!(after * 5 > all * 2 && after * 5 < all * 3, "the same half: {after} of {all}");
        assert!(old.iter().all(|f| f.blocks_cached() == 0));
        // (The new files' blocks are cut elsewhere: some more meet the half that was read.)
        assert!(s.opts.cache.used_bytes() <= used + used / 4, "{} for {used}", s.opts.cache.used_bytes());
        let want: Vec<_> = (0..n).map(|i| (key(i), val(i, (i % 2 == 0) as u32))).collect();
        assert_eq!(rows(0, n), want);
    }

    #[test]
    fn deletions_mark_dead_entries_instead_of_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions { memtable_bytes: 1 << 20, sync: false, background: false, ..Default::default() };
        let mut s = Store::open(dir.path(), o()).unwrap();
        let key = |i: u32| format!("table001{i:07}").into_bytes();
        let h = |i: u32| (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
        let val = |i: u32, n: u32| Bytes::from(format!("{:016x}{:016x}{n}", h(i), h(i ^ 0x55)));
        s.commit((0..100_000).map(|i| (key(i), Some(val(i, 0)))).collect(), |_| Ok(())).unwrap();
        let t0 = s.visible_ts();
        let pin = s.pin(t0);
        // (Every eighth row updated under a snapshot from before: both versions kept.)
        s.commit((0..100_000).step_by(8).map(|i| (key(i), Some(val(i, 1)))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let ids = |s: &Store| s.view().l1.iter().map(|f| f.meta.id).collect::<Vec<_>>();
        let format = |d: &Path| serde_json::from_slice::<serde_json::Value>(&std::fs::read(d.join("MANIFEST")).unwrap()).unwrap()["format"].clone();
        let rows = |s: &Store, ts: u64| s.scan(b"", b"", ts).map(|r| r.unwrap()).collect::<Vec<_>>();
        let model = |deleted: &dyn Fn(u32) -> bool| {
            (0..100_000u32).filter(|&i| !deleted(i)).map(|i| (key(i), val(i, (i % 8 == 0) as u32))).collect::<Vec<_>>()
        };
        // A deletion while a snapshot from before it is held: written again, as before.
        s.commit((0..100_000).step_by(1000).map(|i| (key(i + 999), None)).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l1.iter().all(|f| f.meta.dv.is_none()));
        assert_eq!(rows(&s, t0), (0..100_000u32).map(|i| (key(i), val(i, 0))).collect::<Vec<_>>());
        drop(pin);
        let gone1 = |i: u32| i % 1000 == 999;
        // A quarter deleted (the updated rows' both versions among them): the files stay,
        // their entries marked.
        let before = ids(&s);
        s.commit((0..100_000).filter(|i| i % 4 == 0).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
        let t1 = s.visible_ts();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        assert_eq!(ids(&s), before);
        assert!(s.view().l1.iter().any(|f| f.meta.dv == Some(1)));
        let want = model(&|i| gone1(i) || i % 4 == 0);
        assert_eq!(rows(&s, t1), want);
        // (The deleted rows and the older versions of the updated ones among them; the pinned
        // deletion's 100 tombstones and versions stay, as no L0 deletion names them.)
        assert_eq!(s.view().l1.iter().map(|f| f.meta.dead).sum::<u64>(), 25_000 + 12_500);
        let rev: Vec<_> = s.scan_rev(b"", b"", t1).map(|r| r.unwrap()).collect();
        assert_eq!(rev.len(), want.len());
        for i in [1u32, 2, 5, 8, 999, 4000, 4001, 99_997] {
            let got = s.get(&key(i), t1).unwrap();
            assert_eq!(got.is_some(), !(gone1(i) || i % 4 == 0), "{i}");
        }
        assert_eq!(format(dir.path()), STORE_FORMAT);
        assert!(s.view().l1.iter().any(|f| f.format() == sst::FORMAT_DICT));
        // Reopened: the sets read from their files.
        s.close().unwrap();
        drop(s);
        s = Store::open(dir.path(), o()).unwrap();
        assert_eq!(ids(&s), before);
        assert_eq!(rows(&s, s.visible_ts()), want);
        // More deleted: a second set replaces the first (its file gone).
        s.commit((0..100_000).filter(|i| i % 8 == 2).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert_eq!(ids(&s), before);
        let want = model(&|i| gone1(i) || i % 4 == 0 || i % 8 == 2);
        assert_eq!(rows(&s, s.visible_ts()), want);
        let sets = || std::fs::read_dir(dir.path()).unwrap().filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "dv")).count();
        assert_eq!(sets(), s.view().l1.iter().filter(|f| f.meta.dv == Some(2)).count());
        // VACUUM's (and the reclaim thread's) rewrite: the marked files written again without
        // their dead entries, the rows the same, their sets gone, the store smaller.
        let marked: Vec<u64> = s.view().l1.iter().filter(|f| f.meta.dv.is_some()).map(|f| f.meta.id).collect();
        let (bytes, live) = (|s: &Store| s.view().l1.iter().map(|f| f.meta.size).sum::<u64>(), s.view().l1.iter().map(|f| f.live_entries()).sum::<u64>());
        let b0 = bytes(&s);
        assert_eq!(s.reclaim_dead(b"table002", b"").unwrap(), 0);
        assert_eq!(s.reclaim_dead(b"", b"").unwrap(), marked.len());
        assert!(s.view().l1.iter().all(|f| f.meta.dv.is_none() && !marked.contains(&f.meta.id)));
        assert!(bytes(&s) < b0, "{} {b0}", bytes(&s));
        assert_eq!(s.view().l1.iter().map(|f| f.meta.entries).sum::<u64>(), live);
        assert_eq!(sets(), 0);
        assert_eq!(format(dir.path()), STORE_FORMAT);
        assert_eq!(rows(&s, s.visible_ts()), want);
        // A write in its range: written again, without its dead entries.
        s.commit(vec![(key(3), Some(val(3, 7)))], |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l1.iter().all(|f| f.meta.dv.is_none() && f.meta.dead == 0), "{:?}", s.view().l1.iter().map(|f| (f.meta.id, f.meta.dv, f.meta.entries, f.meta.dead)).collect::<Vec<_>>());
        assert_eq!(sets(), 0);
        assert_eq!(format(dir.path()), STORE_FORMAT);
        assert!(s.view().l1.iter().any(|f| f.format() == sst::FORMAT_DICT));
        let mut want = want;
        want.iter_mut().find(|(k, _)| *k == key(3)).unwrap().1 = val(3, 7);
        assert_eq!(rows(&s, s.visible_ts()), want);
        assert_eq!(s.view().l1.iter().map(|f| f.meta.entries).sum::<u64>(), want.len() as u64);
    }

    #[test]
    fn point_fetch_ranges_include_mvcc_versions_cold_and_hot() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: false, ..Default::default() }).unwrap();
        let prefix = keys::index_prefix(7, 0);
        let mut key = prefix.clone();
        key.extend_from_slice(&1u64.to_be_bytes());
        let value = Bytes::from_static(b"account-balance");
        let ts = s.commit(vec![(key.clone(), Some(value.clone()))], |_| Ok(())).unwrap();
        let _pin = s.pin(ts);
        assert_eq!(s.get_version_raw(&key, ts).unwrap(), Some((ts, Some(value.clone()))));
        let expected = vec![(key.clone(), value)];
        let mut narrow_end = key.clone();
        narrow_end.push(0);
        let mut narrow = s.scan_raw(&key, &narrow_end, ts);
        assert!(narrow.rows.is_none(), "cold scan must use merging cursors");
        let cold: Vec<_> = narrow.by_ref().map(Result::unwrap).collect();
        let mut correct = s.scan_raw(&key, &keys::prefix_end(&key), ts);
        assert!(correct.rows.is_none(), "correct cold scan must use merging cursors");
        assert_eq!(correct.by_ref().map(Result::unwrap).collect::<Vec<_>>(), expected);
        let whole_end = keys::prefix_end(&prefix);
        for _ in 0..8 {
            assert_eq!(s.scan_raw(&prefix, &whole_end, ts).map(Result::unwrap).collect::<Vec<_>>(), expected);
        }
        let mut promoted = s.scan_raw(&key, &narrow_end, ts);
        assert!(promoted.rows.is_some(), "promoted scan must use hot version chains");
        let hot: Vec<_> = promoted.by_ref().map(Result::unwrap).collect();
        assert_eq!(hot, expected);
        let mut correct = s.scan_raw(&key, &keys::prefix_end(&key), ts);
        assert!(correct.rows.is_some(), "correct promoted scan must use hot version chains");
        assert_eq!(correct.by_ref().map(Result::unwrap).collect::<Vec<_>>(), expected);
        assert_eq!(s.get_version_raw(&key, ts).unwrap().map(|r| r.0), Some(ts));
        eprintln!("endpoint proof ts={ts} cold={cold:?} hot={hot:?} merging_before=true hot_after=true");
        // The narrow user range includes every version on both paths.
        assert_eq!(cold, expected);
    }

    /// A scan sought to other ranges (`Scan::reseek`), forward, backward, across files and
    /// memtables, over deletions and newer versions, gives what a new scan of each gives.
    #[test]
    fn reseek_reads_as_a_new_scan() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 1 << 20, sync: false, ..Default::default() }).unwrap();
        let key = |i: u32| format!("r{i:05}").into_bytes();
        let rows = |from: u32, to: u32, step: u32, v: Option<&'static str>| -> Vec<(Vec<u8>, Option<Bytes>)> {
            (from..to).step_by(step as usize).map(|i| (key(i), v.map(|s| Bytes::from_static(s.as_bytes())))).collect()
        };
        s.commit(rows(0, 6000, 1, Some("a")), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        s.commit(rows(1000, 3000, 3, None), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.commit(rows(2000, 5000, 7, Some("b")), |_| Ok(())).unwrap();
        let ts = s.visible_ts();
        // (Written after the snapshot: not seen.)
        s.commit(rows(0, 6000, 11, Some("c")), |_| Ok(())).unwrap();
        let read = |it: &mut Scan| it.map(|r| r.unwrap()).map(|(k, v)| (k, v.to_vec())).collect::<Vec<_>>();
        let ranges: &[(u32, u32)] = &[(10, 20), (20, 25), (900, 1200), (1199, 1300), (2995, 3100), (500, 520), (4990, 6100), (0, 3), (5999, 7000), (3000, 2999)];
        let mut it = s.scan_raw(&key(0), &key(1), ts);
        read(&mut it);
        for &(a, b) in ranges {
            let want = read(&mut s.scan_raw(&key(a), &key(b), ts));
            assert!(it.reseek(&key(a), &key(b), ts));
            assert_eq!(read(&mut it), want, "[{a}, {b})");
            // (A range half read, then another.)
            assert!(it.reseek(&key(a), &key(b), ts));
            it.next();
        }
        assert!(!it.reseek(&key(0), &key(9), ts + 1), "another snapshot");
    }

    #[test]
    fn scans_step_over_deleted_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 1 << 20, sync: false, ..Default::default() }).unwrap();
        let key = |i: u32| format!("q{i:05}");
        let all: Vec<_> = (0..2000).map(|i| (key(i).into_bytes(), Some(Bytes::from_static(b"v")))).collect();
        s.commit(all, |_| Ok(())).unwrap();
        let old = s.visible_ts();
        let del: Vec<_> = (0..1500).map(|i| (key(i).into_bytes(), None)).collect();
        s.commit(del, |_| Ok(())).unwrap();
        let first = |ts: u64| -> Option<String> {
            let r = s.scan_raw(b"q", b"r", ts).next()?.unwrap();
            Some(String::from_utf8(r.0).unwrap())
        };
        let ts = s.visible_ts();
        assert_eq!(first(ts).as_deref(), Some("q01500"));
        assert_eq!(s.dead.skip(b"q", ts).as_deref(), Some(&b"q01500"[..]), "a hint recorded");
        assert_eq!(first(ts).as_deref(), Some("q01500"));
        assert_eq!(first(old).as_deref(), Some("q00000"), "an older snapshot sees the rows");
        // A row put back into the run, then deleted again; the head deleted one by one.
        let t = put(&s, "q00300", Some("w"));
        assert_eq!(first(t).as_deref(), Some("q00300"));
        put(&s, "q00300", None);
        put(&s, "q01500", None);
        let t = put(&s, "q01501", None);
        assert_eq!(first(t).as_deref(), Some("q01502"));
        assert_eq!(s.scan_raw(b"q", b"r", t).count(), 498);
        // Through flushes and compaction.
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let t = s.visible_ts();
        assert_eq!(first(t).as_deref(), Some("q01502"));
        assert_eq!(s.scan_raw(b"q01000", b"q01600", t).count(), 98);
    }

    #[test]
    fn deleted_sst_runs_preserve_snapshots_and_merge_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions {
            memtable_bytes: 16 << 20,
            background: false,
            sync: false,
            ..Default::default()
        }).unwrap();
        let key = |i: u32| format!("q{i:05}").into_bytes();
        let mut model: Model = BTreeMap::new();
        let mut pins = Vec::new();
        for writes in [
            (0..2000).map(|i| (key(i), Some(Bytes::from_static(b"old")))).collect::<Vec<_>>(),
            (0..1700).map(|i| (key(i), None)).collect(),
            vec![(key(300), Some(Bytes::from_static(b"new"))), (key(700), Some(Bytes::from_static(b"new"))), (key(1700), None)],
            vec![(key(300), None), (key(699), Some(Bytes::from_static(b"last"))), (key(700), None), (key(1800), Some(Bytes::from_static(b"last")))],
        ] {
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
            pins.push(s.pin(ts));
            // Distinct SSTs hold the old rows, their deletions, then resurrected rows;
            // the last commit remains in memory until the first check.
            if pins.len() < 4 {
                s.flush_memtables().unwrap();
            }
        }
        for stage in ["memtable", "flushed", "compacted"] {
            if stage == "flushed" {
                s.flush_memtables().unwrap();
            } else if stage == "compacted" {
                s.compact().unwrap();
            }
            for pin in &pins {
                for (start, end) in [(b"q".to_vec(), b"r".to_vec()), (key(300), key(700)), (key(0), key(1699)), (key(1800), b"r".to_vec())] {
                    let want: Vec<_> = model_at(&model, pin.ts).into_iter().filter(|(k, _)| k >= &start && k < &end).collect();
                    let got: Vec<_> = s.scan_raw(&start, &end, pin.ts).map(Result::unwrap).collect();
                    assert_eq!(got, want, "{stage}: iterator at {}", pin.ts);
                    for size in [1, 31, 1024] {
                        let mut scan = s.scan_raw(&start, &end, pin.ts);
                        let mut batch = batch::RowBatch::default();
                        let mut got = Vec::new();
                        loop {
                            scan.fill_batch(&mut batch, size).unwrap();
                            if batch.is_empty() { break; }
                            while let Some(row) = batch.take() { got.push(row); }
                            batch.clear();
                        }
                        assert_eq!(got, want, "{stage}: batch {size} at {}", pin.ts);
                    }
                }
            }
        }
    }

    fn scan_all(s: &Store, ts: u64) -> Vec<(String, String)> {
        s.scan(b"", &[0xff], ts)
            .map(|r| r.unwrap())
            .map(|(k, v)| {
                (
                    String::from_utf8(k).unwrap(),
                    String::from_utf8(v.to_vec()).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn upgrading_manifest_does_not_change_default_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let opts = || StoreOptions { sync: false, background: false, colblocks: false, ..Default::default() };
        let open = || Store::open(dir.path(), opts()).unwrap();
        let path = dir.path().join("MANIFEST");
        let s = open();
        put(&s, "a", Some("value"));
        s.flush_memtables().unwrap();
        s.close().unwrap();
        drop(s);
        let mut old: Manifest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        old.format = sst::FORMAT;
        let f = old.l0.iter_mut().chain(&mut old.l1).next().unwrap();
        f.prefixes = None;
        let file = sst::sst_path(dir.path(), f.id);
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let s = open();
        assert!(!s.colblocks());
        put(&s, "b", Some("value"));
        s.flush_memtables().unwrap();
        let m: Manifest = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(m.format, 6);
        assert!(!m.colblocks);
        assert!(m.l0.iter().chain(&m.l1).all(|f| !f.cols && f.prefixes == Some(false)));
        assert_eq!(std::fs::read(file).unwrap(), bytes);
        let sst = s.view().l0[0].clone();
        assert_eq!(sst.format(), sst::FORMAT);
        let mut reference = s.l0_writer(900, true).unwrap();
        reference.add(&mvcc_key(b"b", s.visible_ts()), Some(b"value")).unwrap();
        let m = reference.finish().unwrap();
        let read = |id| std::fs::read(sst::sst_path(dir.path(), id)).unwrap();
        assert_eq!(read(sst.meta.id), read(m.id));
        s.close().unwrap();
        assert!(!open().colblocks());
    }

    #[test]
    fn old_prefix_files_are_read_in_user_order_without_rewriting() {
        // Old flushes compared user || !ts. Put the short key last, as
        // they did, both inside a block and across blocks / L1 files.
        for split in 0..5 {
            let dir = tempfile::tempdir().unwrap();
            let mut keys: Vec<_> = (90..100).map(|i| format!("k0-{i}")).collect();
            keys.push("k0-9".into());
            let mut manifest = Manifest { format: 2, next_id: 4, flushed_ts: 1, last_ts: 1, ..Default::default() };
            let mut original = Vec::new();
            let mut parts: Vec<_> = keys.chunks(match split {
                2 => 6,
                3 | 4 => 10,
                _ => keys.len(),
            }).collect();
            if split == 4 { parts.reverse(); }
            for (i, chunk) in parts.into_iter().enumerate() {
                let mut w = SstWriter::create(dir.path(), i as u64 + 1, true).unwrap();
                if split == 1 {
                    w.set_block_target(32);
                }
                for k in chunk {
                    w.add(&mvcc_key(k.as_bytes(), 1), Some(k.as_bytes())).unwrap();
                }
                let mut meta = w.finish().unwrap();
                meta.prefixes = None;
                let path = sst::sst_path(dir.path(), meta.id);
                original.push((path.clone(), std::fs::read(path).unwrap()));
                manifest.l1.push(meta);
            }
            std::fs::write(dir.path().join("MANIFEST"), serde_json::to_vec(&manifest).unwrap()).unwrap();
            let s = Store::open(dir.path(), StoreOptions { background: false, sync: false, ..Default::default() }).unwrap();
            keys.sort();
            let expected: std::collections::BTreeSet<_> = keys.iter().map(|k| k.as_bytes().to_vec()).collect();
            assert_eq!(s.legacy_prefixes(&[(b"k", b"l")]).unwrap(), expected);
            s.close().unwrap();
            drop(s);
            let m: Manifest = serde_json::from_slice(&std::fs::read(dir.path().join("MANIFEST")).unwrap()).unwrap();
            assert!(m.l0.iter().chain(&m.l1).all(|f| f.prefixes.is_some() && f.legacy_spans.is_some()));
            assert_eq!(m.l0.iter().chain(&m.l1).any(|f| !f.legacy_spans.as_ref().unwrap().is_empty()), split < 3);
            for f in m.l0.iter().chain(&m.l1).filter(|f| !f.legacy_spans.as_ref().unwrap().is_empty()) {
                let mut meta = f.clone();
                meta.prefixes = Some(false);
                let file = SstReader::open(dir.path(), meta, StoreOptions::default().cache).unwrap();
                assert_eq!(file.meta.prefixes, Some(true));
            }
            let s = Store::open(dir.path(), StoreOptions { background: false, sync: false, ..Default::default() }).unwrap();
            assert_eq!(s.legacy_prefixes(&[(b"k", b"l")]).unwrap(), expected);
            for k in &keys {
                assert_eq!(s.get(k.as_bytes(), 1).unwrap().as_deref(), Some(k.as_bytes()));
            }
            assert_eq!(scan_all(&s, 1), keys.iter().map(|k| (k.clone(), k.clone())).collect::<Vec<_>>());
            for (path, before) in original {
                assert_eq!(std::fs::read(path).unwrap(), before);
            }
            put(&s, "k0-9", None);
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            assert_eq!(scan_all(&s, s.visible_ts()), keys[1..].iter().map(|k| (k.clone(), k.clone())).collect::<Vec<_>>());
        }
    }

    #[test]
    fn legacy_l1_overlap_reads_the_latest_surviving_version() {
        // A past compaction skipped the reversed range, leaving two
        // versions in different L1 files. Neither file is newer for
        // every key. An exact lookup must agree with the merge.
        let dir = tempfile::tempdir().unwrap();
        let mut m = Manifest { format: 2, next_id: 3, flushed_ts: 4, last_ts: 4, ..Default::default() };
        for (i, rows) in [
            vec![("k0-90", 4), ("k0-91", 2), ("k0-9", 1)],
            vec![("k0-90", 1), ("k0-91", 3)],
        ].into_iter().enumerate() {
            let mut w = SstWriter::create(dir.path(), i as u64 + 1, true).unwrap();
            for (k, t) in rows {
                w.add(&mvcc_key(k.as_bytes(), t), Some(&[t as u8])).unwrap();
            }
            let mut meta = w.finish().unwrap();
            meta.prefixes = None;
            m.l1.push(meta);
        }
        std::fs::write(dir.path().join("MANIFEST"), serde_json::to_vec(&m).unwrap()).unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, sync: false, ..Default::default() }).unwrap();
        let keys = [b"k0-90", b"k0-91"];
        for i in 0..2 {
            if i == 1 { s.compact().unwrap(); }
            let latest = [4, 3];
            assert_eq!(s.get_sorted(&keys, 4, false).unwrap(), latest.map(|x| Some(Bytes::from(vec![x]))));
            for (key, v) in keys.into_iter().zip(latest) {
                assert_eq!(s.get(key, 4).unwrap().as_deref(), Some(&[v][..]));
            }
            let rows = s.scan(b"k0-90", b"", 4).map(|r| r.unwrap().1[0]).collect::<Vec<_>>();
            assert_eq!(rows, latest);
        }
    }

    mod prefix_model {
        use super::*;

        struct Rng(u64);
        impl Rng {
            fn n(&mut self, n: u64) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0 % n
            }
        }

        /// Unpadded numbers plus 0x00 / 0xff tails: many strict prefix pairs, and tails that
        /// compare against the inverted timestamp's 0xff bytes.
        fn pkey(r: &mut Rng) -> Vec<u8> {
            let mut k = format!("k{}", r.n(150)).into_bytes();
            match r.n(8) {
                0 => k.push(0),
                1 => k.push(0xff),
                2 => k.extend([0xff, 0xff]),
                3 => k.extend([0xff, 0]),
                _ => {}
            }
            k
        }

        fn opts() -> StoreOptions {
            StoreOptions {
                memtable_bytes: 16 << 10,
                sync: false,
                background: false,
                l0_compaction_trigger: 3,
                target_file_bytes: 8 << 10,
                ..StoreOptions::default()
            }
        }

        fn val(r: &mut Rng, round: u64) -> Bytes {
            Bytes::from(format!("v{round}-{}", "x".repeat(20 + r.n(200) as usize)))
        }

        fn round(
            s: &Arc<Store>,
            model: &mut Model,
            r: &mut Rng,
            round: u64,
            pins: &mut Vec<SnapshotPin>,
        ) -> bool {
            let mut reopen = false;
            let mut writes: BTreeMap<Vec<u8>, Option<Bytes>> = BTreeMap::new();
            let mode = r.n(5);
            let n = if mode == 0 { 250 } else { 1 + r.n(12) };
            for _ in 0..n {
                let k = pkey(r);
                // mode 1: deletions only (mark_dead / mark_runs paths)
                let v = if mode == 1 {
                    None
                } else {
                    (r.n(5) != 0).then(|| val(r, round))
                };
                writes.insert(k, v);
            }
            let range = (r.n(4) == 0).then(|| {
                let (a, b) = (pkey(r), pkey(r));
                let (a, mut b) = if a <= b { (a, b) } else { (b, a) };
                if a == b || r.n(3) == 0 {
                    b = a.clone();
                    b.push(if r.n(2) == 0 { 0 } else { 0xff });
                }
                (a, b)
            });
            if let Some((a, b)) = &range {
                writes.insert(rdel::marker_key(a), Some(Bytes::from(b.clone())));
            }
            let writes: Vec<_> = writes.into_iter().collect();
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            if let Some((a, b)) = &range {
                for (k, vs) in
                    model.range_mut::<[u8], _>((Bound::Included(a.as_slice()), Bound::Excluded(b.as_slice())))
                {
                    if !writes.iter().any(|w| &w.0 == k) {
                        vs.push((ts, None));
                    }
                }
            }
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
            match r.n(7) {
                0 => s.flush_all().unwrap(),
                1 | 2 => {
                    s.rotate().unwrap();
                    s.flush_all().unwrap();
                    if r.n(2) == 0 {
                        s.compact().unwrap()
                    } else {
                        s.maybe_compact().unwrap()
                    }
                    s.collect_ranges().unwrap();
                }
                3 => {
                    if r.n(2) == 0 {
                        s.close().unwrap();
                    }
                    reopen = true;
                }
                _ => {}
            }
            if !reopen {
                retired(s, model);
            }
            if !reopen && r.n(4) == 0 {
                pins.push(s.pin_visible());
            }
            reopen
        }

        /// Markers the store retired (collect_ranges, close): deleted at a ts of their own.
        fn retired(s: &Store, model: &mut Model) {
            for (k, vs) in model.iter_mut().filter(|(k, _)| rdel::is_marker(k)) {
                if let Some((t, None)) = s.get_version(k, u64::MAX >> 1).unwrap()
                    && vs.last().is_some_and(|l| l.0 < t)
                {
                    vs.push((t, None));
                }
            }
        }

        fn reopen(s: Arc<Store>, dir: &Path, pins: &mut Vec<SnapshotPin>, what: &str) -> Arc<Store> {
            pins.clear();
            let last = s.visible_ts();
            drop(s);
            let s = Store::open(dir, opts()).unwrap();
            assert_eq!(s.visible_ts(), last, "{what}: recovered visible ts");
            s
        }

        #[test]
        fn rv_prefix_model() {
            for seed in [0x9E37_79B9_7F4A_7C15u64, 7, 12345, 0xdead_beef] {
                let dir = tempfile::tempdir().unwrap();
                let mut s = Store::open(dir.path(), opts()).unwrap();
                let mut model: Model = BTreeMap::new();
                let mut r = Rng(seed);
                let mut pins = Vec::new();
                for i in 0..70u64 {
                    if round(&s, &mut model, &mut r, i, &mut pins) {
                        s = reopen(s, dir.path(), &mut pins, &format!("seed {seed} round {i}"));
                        retired(&s, &mut model);
                    }
                    check_at(&s, &model, s.visible_ts(), &format!("seed {seed} round {i}"));
                    for p in &pins {
                        check_at(&s, &model, p.ts, &format!("seed {seed} round {i}, pinned"));
                    }
                }
                pins.clear();
                for _ in 0..2 {
                    s.rotate().unwrap();
                    s.flush_all().unwrap();
                    s.compact().unwrap();
                    s.collect_ranges().unwrap();
                }
                let last = s.visible_ts();
                for (_, vs) in model.iter_mut().filter(|(k, _)| rdel::is_marker(k)) {
                    vs.push((last, None));
                }
                check_at(&s, &model, last, &format!("seed {seed} collected"));
                s.close().unwrap();
                drop(s);
                let s = Store::open(dir.path(), opts()).unwrap();
                check_at(&s, &model, last, &format!("seed {seed} reopened"));
            }
        }
    }

    #[test]
    fn prefix_merges_across_sources() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, target_file_bytes: 4096, ..Default::default() }).unwrap();
        let mut keys: Vec<_> = (0..512).map(|i| format!("table001-{i}").into_bytes()).collect();
        keys.extend([b"table001-3\0".to_vec(), b"table001-3\xff\xff\xff\xff\xff\xff\xff\xff".to_vec()]);
        keys.sort();
        let mut model = BTreeMap::new();
        for r in 0..5 {
            let entries: Vec<_> = keys.iter().enumerate().filter(|(i, _)| i % 4 == r % 4 || i % 17 == 0).map(|(i,k)| {
                let v = (r < 3 || i % 3 != 1).then(|| Bytes::from(format!("{i}/{r}")));
                if let Some(value) = &v {
                    model.insert(k.clone(), value.clone());
                } else {
                    model.remove(k);
                }
                (k.clone(), v)
            }).collect();
            let ts = s.commit(entries, |_| Ok(())).unwrap();
            let mut reader = s.point_reader(ts, false);
            let want: Vec<_> = keys.iter().map(|k| model.get(k).cloned()).collect();
            assert_eq!(reader.get_sorted(&keys, false).unwrap(), want);
            for k in keys.iter().rev() {
                assert_eq!(reader.get_raw(k).unwrap().and_then(|v| v.1).as_ref(), model.get(k));
            }
            for (lo, hi) in [(0, 511), (2, 37), (118, 276), (11, 510)] {
                let (a,b) = (&keys[lo], &keys[hi]);
                let expected: Vec<_> = model.range(a.clone()..b.clone()).map(|(k,v)| (k.clone(),v.clone())).collect();
                for n in [7, 256] {
                    let mut sc = s.scan_raw(a, b, ts);
                    let mut batch = batch::RowBatch::default();
                    let mut got = Vec::new();
                    loop {
                        batch.clear();
                        sc.fill_batch(&mut batch, n).unwrap();
                        if batch.is_empty() { break; }
                        got.extend((0..batch.len()).map(|i| (batch.key(i).to_vec(), batch.value_bytes(i))));
                        assert!(got.len() <= expected.len());
                    }
                    assert_eq!(got, expected, "{lo} {hi} batch {n} round {r}");
                }
            }
            s.flush_memtables().unwrap();
            if r == 1 || r == 4 { s.compact().unwrap(); }
        }
    }

    #[test]
    fn prefix_keys_round_trip() {
        let mut keys = vec![b"k0-9".to_vec()];
        keys.extend((90..100).map(|i| format!("k0-{i}").into_bytes()));
        keys.extend([b"k0-9\0".to_vec(), b"k0-9\xff\xff\xff\xff\xff\xff\xff\xff".to_vec()]);
        keys.sort();
        let check = |s: &Arc<Store>, ts: u64| {
            let expected: Vec<_> = keys.iter().map(|k| (k.clone(), Bytes::copy_from_slice(k))).collect();
            for (k, v) in &expected {
                assert_eq!(s.get(k, ts).unwrap().as_ref(), Some(v), "{k:?}");
                let mut past = k.clone();
                past.push(0);
                assert_eq!(s.scan(k, &past, ts).map(Result::unwrap).collect::<Vec<_>>(), [(k.clone(), v.clone())]);
            }
            assert_eq!(s.scan(&[], &[], ts).map(Result::unwrap).collect::<Vec<_>>(), expected);
            let mut rev = s.scan_rev(&[], &[], ts).map(Result::unwrap).collect::<Vec<_>>();
            rev.reverse();
            assert_eq!(rev, expected);
            let want: Vec<_> = expected.into_iter().map(|(_, v)| Some(v)).collect();
            assert_eq!(s.get_sorted(&keys, ts, false).unwrap(), want);
        };
        for sorted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let open = || Store::open(dir.path(), StoreOptions { sync: false, background: false, ..Default::default() }).unwrap();
            let s = open();
            let mut entries = keys.iter().map(|k| Ok((k.clone(), Some(Bytes::copy_from_slice(k)))));
            if sorted {
                s.commit_sorted(keys.len(), &mut entries, |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![]).unwrap();
            } else {
                for e in entries {
                    s.commit(vec![e.unwrap()], |_| Ok(())).unwrap();
                }
            }
            let ts = s.visible_ts();
            check(&s, ts);
            s.close().unwrap();
            let s = open();
            check(&s, ts);
            let _pin = s.pin(ts);
            for _ in 0..5 {
                put(&s, "k0-9", Some("new"));
            }
            put(&s, "k0-9", None);
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            check(&s, ts);
            let now = s.visible_ts();
            assert_eq!(s.scan(&[], &[], now).map(|e| e.unwrap().0).collect::<Vec<_>>(), keys[1..]);
        }
    }

    thread_local! {
        static SPLIT_PAIRS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Force an L1 file containing just the GID or name bucket at a
    /// size boundary. Leave entry order and all L1 input selection to
    /// the normal compaction.
    pub(super) fn split_pairs(w: Option<&SstWriter>, next: &[u8]) -> bool {
        let group = |k: &[u8]| match k.get(7) {
            Some(32) => 1,
            Some(3) if k.get(8..10) == Some(&[128, 99]) => 2,
            _ => 0,
        };
        SPLIT_PAIRS.get() && w.is_some_and(|w| group(user_key(w.last_key())) != group(next))
    }

    fn prefix_sql(sql: &'static str, verify: fn(&mut crate::session::Session, &str)) {
        use crate::engine::{Engine, EngineOptions};
        std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
            SPLIT_PAIRS.set(true);
            let dir = tempfile::tempdir().unwrap();
            let open = || Engine::open(EngineOptions {
                data_dir: dir.path().to_path_buf(),
                cache_bytes: 8 << 20,
                memtable_bytes: 1 << 20,
                sync: false,
                max_prepared_transactions: 8,
                superuser: "postgres".into(),
                ..Default::default()
            }).unwrap();
            let e = open();
            let mut s = e.connect(1, "postgres", "postgres", "test").unwrap();
            let store = s.state.db.store.clone();
            let compact = || {
                store.flush_memtables().unwrap();
                store.compact().unwrap();
            };
            for q in ["CREATE TABLE t(i int)", "CREATE TABLE tbb(i int)", "INSERT INTO t VALUES (1)", "INSERT INTO tbb VALUES (2)"] {
                s.query(q).unwrap();
            }
            compact();
            if sql.contains("PREPARED") {
                s.query("BEGIN; INSERT INTO t VALUES(3); PREPARE TRANSACTION 'x'").unwrap();
                s.query("BEGIN; INSERT INTO tbb VALUES(4); PREPARE TRANSACTION 'xx'").unwrap();
                compact();
            }
            s.query(sql).unwrap();
            compact();
            drop((s, store));
            e.shutdown();
            drop(e);
            let e = open();
            for pid in 1..=2 {
                let mut s = e.connect(pid, "postgres", "postgres", "test").unwrap();
                verify(&mut s, sql);
            }
            e.shutdown();
        }).unwrap().join().unwrap();
    }

    #[test]
    fn prefix_sql_finished_gids_stay_gone() {
        use crate::types::Value;
        for q in ["ROLLBACK PREPARED 'xx'", "COMMIT PREPARED 'xx'"] {
            prefix_sql(q, |s, q| {
                let rows = s.query("SELECT gid FROM pg_prepared_xacts ORDER BY gid").unwrap();
                assert_eq!(rows[0].rows, [vec![Value::Text("x".into())]], "{q}");
                for again in ["COMMIT PREPARED 'xx'", "ROLLBACK PREPARED 'xx'"] {
                    let err = s.query(again).err().expect("finished twice");
                    assert_eq!(err.code, "42704");
                    assert_eq!(err.message, "prepared transaction with identifier \"xx\" does not exist");
                }
                let mut expected = vec![vec![Value::Int4(2)]];
                if q.starts_with("COMMIT") { expected.push(vec![Value::Int4(4)]); }
                assert_eq!(s.query("SELECT * FROM tbb ORDER BY i").unwrap()[0].rows, expected);
            });
        }
    }

    #[test]
    fn prefix_sql_same_bucket_names_stay_current() {
        use crate::types::Value;
        for q in ["DROP TABLE tbb", "ALTER TABLE tbb RENAME TO gone", "ALTER TABLE tbb ADD COLUMN d int DEFAULT 6"] {
            prefix_sql(q, |s, q| {
                let mut names = vec![vec![Value::Text("t".into())]];
                if q.contains("ADD") {
                    names.push(vec![Value::Text("tbb".into())]);
                    assert_eq!(s.query("SELECT * FROM tbb").unwrap()[0].rows, [vec![Value::Int4(2), Value::Int4(6)]]);
                } else {
                    if q.contains("RENAME") {
                        names.insert(0, vec![Value::Text("gone".into())]);
                        assert_eq!(s.query("SELECT * FROM gone").unwrap()[0].rows, [vec![Value::Int4(2)]]);
                    }
                    assert_eq!(s.query("SELECT * FROM tbb").err().expect("stale name").code, "42P01");
                }
                assert_eq!(s.query("SELECT relname FROM pg_class WHERE relname IN ('t','tbb','gone') ORDER BY 1").unwrap()[0].rows, names);
            });
        }
    }

    #[test]
    fn mvcc_reads() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), opts()).unwrap();
        let t1 = put(&s, "a", Some("1"));
        let t2 = put(&s, "a", Some("2"));
        put(&s, "b", Some("x"));
        let t4 = put(&s, "a", None);
        assert_eq!(s.get(b"a", t1).unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(s.get(b"a", t2).unwrap().as_deref(), Some(&b"2"[..]));
        assert_eq!(s.get(b"a", t4).unwrap(), None);
        assert_eq!(scan_all(&s, t2), vec![("a".into(), "2".into())]);
        assert_eq!(scan_all(&s, t4), vec![("b".into(), "x".into())]);
    }

    #[test]
    fn flush_compact_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut expect = std::collections::BTreeMap::new();
        {
            let s = Store::open(dir.path(), opts()).unwrap();
            for i in 0..2000 {
                let k = format!("k{:05}", i % 700);
                let v = format!("v{i}");
                put(&s, &k, Some(&v));
                expect.insert(k, v);
                if i % 3 == 0 {
                    let d = format!("k{:05}", (i * 7) % 700);
                    put(&s, &d, None);
                    expect.remove(&d);
                }
            }
            s.flush_all().unwrap();
            s.compact().unwrap();
            let got: std::collections::BTreeMap<_, _> =
                scan_all(&s, s.visible_ts()).into_iter().collect();
            assert_eq!(got, expect);
            // Leave some data only in the WAL.
            put(&s, "zzz", Some("wal-only"));
            expect.insert("zzz".into(), "wal-only".into());
        }
        let s = Store::open(dir.path(), opts()).unwrap();
        let got: std::collections::BTreeMap<_, _> =
            scan_all(&s, s.visible_ts()).into_iter().collect();
        assert_eq!(got, expect);
        assert_eq!(
            s.get(b"zzz", s.visible_ts()).unwrap().as_deref(),
            Some(&b"wal-only"[..])
        );
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        let got: std::collections::BTreeMap<_, _> =
            scan_all(&s, s.visible_ts()).into_iter().collect();
        assert_eq!(got, expect);
    }

    /// The formats of the view's files: (L0, L1) as counts of (format 1, format 2).
    fn file_formats(s: &Store) -> ((usize, usize), (usize, usize)) {
        let v = s.view();
        let count = |fs: &[Arc<SstReader>]| {
            let two = fs.iter().filter(|f| f.format() >= sst::FORMAT).count();
            (fs.len() - two, two)
        };
        (count(&v.l0), count(&v.l1))
    }

    /// A store whose files are format 1 (written as a build before format 2 wrote them)
    /// reads the same at every snapshot once this build opens it, beside the format 2 files it
    /// writes: L0 of format 2 over L1 of format 1, then compaction's outputs of format 2 next to
    /// the format 1 files it didn't merge; and across a reopen. A manifest of a format past this
    /// build's is refused, naming both.
    #[test]
    fn format_1_files_read_beside_format_2() {
        let dir = tempfile::tempdir().unwrap();
        let mut expect = std::collections::BTreeMap::new();
        // (Compactions only when asked; L1 files of 4 kB, so the "z" range has its own.)
        let opts = || StoreOptions { background: false, target_file_bytes: 4 << 10, ..opts() };
        let v1 = || StoreOptions { format: 1, ..opts() };
        let mut snaps = Vec::new();
        {
            let s = Store::open(dir.path(), v1()).unwrap();
            for i in 0..3000 {
                let k = format!("a{:05}", i % 1100);
                let v = format!("v{i}");
                put(&s, &k, Some(&v));
                expect.insert(k, v);
                if i % 5 == 0 {
                    let d = format!("a{:05}", (i * 7) % 1100);
                    put(&s, &d, None);
                    expect.remove(&d);
                }
            }
            // (Keys of another range, compacted alone: L1 files no later write meets.)
            for i in 0..3000 {
                let k = format!("z{i:04}");
                put(&s, &k, Some("far"));
                expect.insert(k, "far".into());
            }
            s.flush_all().unwrap();
            s.compact().unwrap();
            snaps.push((s.visible_ts(), expect.clone()));
            s.close().unwrap();
        }
        let s = Store::open(dir.path(), opts()).unwrap();
        let ((l0_1, l0_2), (l1_1, l1_2)) = file_formats(&s);
        assert!(l0_2 == 0 && l1_2 == 0 && l1_1 > 0, "{l0_1} {l1_1}");
        let check = |s: &Store, snaps: &[(u64, std::collections::BTreeMap<String, String>)], what: &str| {
            for (ts, want) in snaps {
                let got: std::collections::BTreeMap<_, _> = scan_all(s, *ts).into_iter().collect();
                assert_eq!(&got, want, "{what} at {ts}");
                for (k, v) in want.iter().step_by(13) {
                    assert_eq!(s.get(k.as_bytes(), *ts).unwrap().as_deref(), Some(v.as_bytes()), "{what}: {k} at {ts}");
                }
            }
        };
        check(&s, &snaps, "format 1 files");
        // L0 of format 2 over L1 of format 1 (no compaction yet).
        for i in 0..600 {
            let k = format!("a{:05}", (i * 3) % 1100);
            put(&s, &k, Some(&format!("w{i}")));
            expect.insert(k, format!("w{i}"));
        }
        s.flush_all().unwrap();
        snaps.push((s.visible_ts(), expect.clone()));
        let ((_, l0_2), (_, l1_2)) = file_formats(&s);
        assert!(l0_2 > 0 && l1_2 == 0, "{l0_2} {l1_2}");
        check(&s, &snaps, "format 2 over format 1");
        // Compaction: its outputs are format 2, the "z" range's files (no key of L0's in them)
        // stay format 1.
        s.compact().unwrap();
        let ((l0_1, l0_2), (l1_1, l1_2)) = file_formats(&s);
        assert!(l0_1 + l0_2 == 0 && l1_1 > 0 && l1_2 > 0, "{l0_1} {l0_2} {l1_1} {l1_2}");
        check(&s, &snaps[1..], "mixed L1");
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        check(&s, &snaps[1..], "mixed L1, reopened");
        s.close().unwrap();
        drop(s);
        // A manifest of a newer format: refused.
        let m = dir.path().join("MANIFEST");
        let mut j: serde_json::Value = serde_json::from_slice(&std::fs::read(&m).unwrap()).unwrap();
        assert_eq!(j["format"], STORE_FORMAT);
        j["format"] = (STORE_FORMAT + 1).into();
        std::fs::write(&m, serde_json::to_vec(&j).unwrap()).unwrap();
        let e = Store::open(dir.path(), opts()).err().unwrap();
        assert!(e.message.contains(&format!("of storage format {}, newer than this build reads ({})", STORE_FORMAT + 1, STORE_FORMAT)), "{}", e.message);
    }

    #[test]
    fn snapshots_survive_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), opts()).unwrap();
        let t1 = put(&s, "a", Some("old"));
        let pin = s.pin(t1);
        for i in 0..500 {
            put(&s, &format!("f{i:04}"), Some("filler-filler-filler"));
        }
        put(&s, "a", Some("new"));
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        assert_eq!(s.get(b"a", t1).unwrap().as_deref(), Some(&b"old"[..]));
        drop(pin);
        put(&s, "b", Some("1"));
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        assert_eq!(
            s.get(b"a", s.visible_ts()).unwrap().as_deref(),
            Some(&b"new"[..])
        );
    }

    /// Rows updated after their source was written have their versions in two sources (and
    /// deleted ones a tombstone): batched scans read each once, at every snapshot, the
    /// newer source's rows and the older's interleaved, in memtables and files (files' blocks
    /// merged a block at a time, `sst::zip_rows`, a memtable their bound; keys too long for
    /// its buffers).
    #[test]
    fn updated_rows_read_once_across_sources() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, ..opts() }).unwrap();
        let mut model = Model::new();
        let write = |s: &Arc<Store>, model: &mut Model, i: u32, v: Option<String>| {
            let mut k = format!("row{i:05}");
            if i % 37 == 5 {
                k.push_str(&"x".repeat(40));
            }
            let ts = put(s, &k, v.as_deref());
            model.entry(k.into_bytes()).or_default().push((ts, v.map(Bytes::from)));
            ts
        };
        let n = 3000;
        for i in 0..n {
            write(&s, &mut model, i, Some(format!("v0-{i}")));
        }
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        // Every other row updated (one in seven deleted), into a second file, then every third
        // in the memtable, then that in a third file and every fifth in the memtable.
        for i in (0..n).step_by(2) {
            write(&s, &mut model, i, (i % 7 != 0).then(|| format!("v1-{i}")));
        }
        s.rotate().unwrap();
        s.flush_all().unwrap();
        let t1 = s.visible_ts();
        for i in (0..n).step_by(3) {
            write(&s, &mut model, i, Some(format!("v2-{i}")));
        }
        let t2 = s.visible_ts();
        for (ts, what) in [(t0, "first file"), (t1, "two files"), (t2, "files and memtable")] {
            check_at(&s, &model, ts, what);
        }
        s.rotate().unwrap();
        s.flush_all().unwrap();
        for i in (0..n).step_by(5) {
            write(&s, &mut model, i, (i % 3 != 0).then(|| format!("v3-{i}")));
        }
        let t3 = s.visible_ts();
        for (ts, what) in [(t1, "three files, two seen"), (t2, "three files"), (t3, "three files and memtable")] {
            check_at(&s, &model, ts, what);
        }
        // Compacted, the files' blocks merged a pair or more at a time (`sst::zip_entries`):
        // every snapshot still pinned reads the same.
        let pins: Vec<_> = [t0, t1, t2].map(|t| s.pin(t)).into();
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        for (ts, what) in [(t0, "compacted, first"), (t1, "compacted, second"), (t2, "compacted, third"), (t3, "compacted")] {
            check_at(&s, &model, ts, what);
        }
        drop(pins);
    }

    #[test]
    fn runs_take_newer_versions_in_their_loop() {
        // A table in L1, sparse newer versions over it in two L0 files and the memtable (some of
        // the same rows in two of them; rows the table doesn't hold; deletions), read at
        // snapshots that see none, some and all of them: the runs of L1's blocks go without a
        // stop and the other sources' entries are put in among their rows (`Scan::sides`),
        // versions newer than the snapshot passed, a deletion left to the merge; and the same
        // through the overlay list (`Scan::gather`), which reads take past `sst::SIDES_MAX`
        // sources. Read as the model does.
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, memtable_bytes: 1 << 20, ..opts() }).unwrap();
        let mut model = Model::new();
        // (Row `i` deleted when `del` says so.)
        let write = |s: &Arc<Store>, model: &mut Model, rows: &mut dyn Iterator<Item = u32>, g: u32, del: &dyn Fn(u32) -> bool| {
            let w: Vec<_> = rows.map(|i| (format!("acct{i:06}").into_bytes(), (!del(i)).then(|| Bytes::from(format!("v{g}-{i}"))))).collect();
            let ts = s.commit(w.clone(), |_| Ok(())).unwrap();
            for (k, v) in w {
                model.entry(k).or_default().push((ts, v));
            }
            ts
        };
        let n = 4000;
        // (The table without every seventh row: the newer sources bring some of those.)
        for c in 0..4 {
            write(&s, &mut model, &mut (c * n / 4..(c + 1) * n / 4).filter(|i| i % 7 != 0), 0, &|_| false);
        }
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        write(&s, &mut model, &mut (0..n).step_by(13), 1, &|_| false);
        s.rotate().unwrap();
        s.flush_all().unwrap();
        let t1 = s.visible_ts();
        write(&s, &mut model, &mut (0..n).step_by(29), 2, &|i| i % 3 == 0);
        s.rotate().unwrap();
        s.flush_all().unwrap();
        let t2 = s.visible_ts();
        write(&s, &mut model, &mut (5..n).step_by(17), 3, &|i| i % 11 == 0);
        let t3 = write(&s, &mut model, &mut (6..n).step_by(91), 4, &|_| false);
        assert_eq!(s.view().l0.len(), 2);
        // (Pinned: a hot range's rows are kept trimmed to the gc horizon.)
        let pins: Vec<_> = [t0, t1, t2, t3 - 1].map(|t| s.pin(t)).into();
        let before = (OV_TAKEN.load(Ordering::Relaxed), SIDE_TAKEN.load(Ordering::Relaxed));
        for (ts, what) in [(t0, "none seen"), (t1, "one file seen"), (t2, "files seen"), (t3 - 1, "memtable partly"), (t3, "all seen")] {
            check_at(&s, &model, ts, what);
        }
        assert!(SIDE_TAKEN.load(Ordering::Relaxed) > before.1, "no run had another source's entry put in among its rows");
        NO_SIDES.set(true);
        for (ts, what) in [(t0, "list: none seen"), (t2, "list: files seen"), (t3, "list: all seen")] {
            check_at(&s, &model, ts, what);
        }
        NO_SIDES.set(false);
        drop(pins);
        assert!(OV_TAKEN.load(Ordering::Relaxed) > before.0, "no run took an overlay entry");
    }

    /// `fill_batch_keyed`: a reader that wants some keys gets every row of them, in order, each
    /// as the snapshot sees it, and no row twice, at a snapshot before and after updates and
    /// deletions: over a table in L1 alone the rows between are passed unread (the reader is
    /// asked for the next key and most rows never come), with a memtable's rows over it the
    /// usual way. Sparse and dense sets, a stretch of keys one after another, keys the table
    /// doesn't hold, and none.
    #[test]
    fn keyed_fills_hand_out_the_wanted_rows() {
        // (The wanted keys, the goes to a later key, whether the reader counts every row, the rows
        // passed then.)
        struct Set(Vec<Vec<u8>>, usize, bool, u64);
        impl batch::WantKeys for Set {
            fn next(&mut self, from: &[u8], out: &mut Vec<u8>) -> Option<bool> {
                let a = self.0.partition_point(|k| k.as_slice() < from);
                let Some(k) = self.0.get(a) else { return Some(false) };
                self.1 += (k.as_slice() != from) as usize;
                out.clear();
                out.extend_from_slice(k);
                Some(true)
            }

            fn after(&mut self, key: &[u8], out: &mut Vec<u8>) -> Option<bool> {
                let a = self.0.partition_point(|k| k.as_slice() <= key);
                let Some(k) = self.0.get(a) else { return Some(false) };
                out.clear();
                out.extend_from_slice(k);
                Some(true)
            }

            fn counts(&self) -> bool {
                self.2
            }

            fn passed(&mut self, n: u64, _at: usize) {
                self.3 += n;
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, ..opts() }).unwrap();
        let mut model = Model::new();
        let key = |i: u32| format!("tabl0001{i:06}").into_bytes();
        let write = |s: &Arc<Store>, model: &mut Model, w: Vec<(Vec<u8>, Option<Bytes>)>| {
            let ts = s.commit(w.clone(), |_| Ok(())).unwrap();
            for (k, v) in w {
                model.entry(k).or_default().push((ts, v));
            }
        };
        let n = 6000u32;
        for c in 0..3 {
            write(&s, &mut model, (c * n / 3..(c + 1) * n / 3).map(|i| (key(i), Some(Bytes::from(format!("v0-{i}-{}", "x".repeat(i as usize % 40)))))).collect());
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        // (Held: the compaction below keeps the versions it reads.)
        let _pin = s.pin(t0);
        write(&s, &mut model, (0..n).filter(|i| i % 7 == 3 || i % 11 == 5).map(|i| (key(i), (i % 11 != 5).then(|| Bytes::from(format!("v1-{i}"))))).collect());
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        let t1 = s.visible_ts();
        let sets: Vec<(&str, Vec<Vec<u8>>)> = vec![
            ("every 40th", (0..n).step_by(40).map(key).collect()),
            ("every other", (0..n).step_by(2).map(key).collect()),
            ("every fifth", (0..n).step_by(5).map(key).collect()),
            ("a stretch and a few", (1000..1100).chain([5, 3000, 3003, 5999]).map(key).collect::<std::collections::BTreeSet<_>>().into_iter().collect()),
            ("keys it doesn't hold", (0..n).step_by(97).flat_map(|i| [key(i), [key(i).as_slice(), b"a"].concat()]).chain([b"tabl0000zz".to_vec(), b"tabl0001zzzzzz".to_vec()]).collect::<std::collections::BTreeSet<_>>().into_iter().collect()),
            ("none", Vec::new()),
        ];
        let (start, end) = (key(0), b"tabl0001999999z".to_vec());
        // (`walk`: 1, the table alone: at most the wanted rows and the range ends' read; 2, newer versions over it
        // in another source: a sparse set's walk reads under half the rows; 0, not looked at.)
        let check = |model: &Model, ts: u64, what: &str, walk: u8| {
            let passes = walk == 1;
            let all = model_at(model, ts);
            for (name, set) in &sets {
                let expect: Vec<_> = all.iter().filter(|(k, _)| set.binary_search(k).is_ok()).cloned().collect();
                for (max, counting) in [(1, false), (7, false), (256, false), (7, true), (256, true)] {
                    let mut want = Set(set.clone(), 0, counting, 0);
                    let mut sc = s.scan_raw(&start, &end, ts);
                    let (mut b, mut got) = (batch::RowBatch::default(), Vec::new());
                    loop {
                        b.clear();
                        sc.fill_batch_keyed(&mut b, max, &mut want).unwrap();
                        if b.is_empty() {
                            break;
                        }
                        got.extend((0..b.len()).map(|i| (b.get(i).0.to_vec(), b.value_bytes(i))));
                    }
                    assert!(got.is_sorted_by(|a, b| a.0 < b.0), "{what}, {name}, batches of {max}: rows out of order or twice");
                    assert!(got.iter().all(|r| all.binary_search(r).is_ok()), "{what}, {name}, batches of {max}: a row the snapshot doesn't see");
                    let kept: Vec<_> = got.iter().filter(|(k, _)| set.binary_search(k).is_ok()).cloned().collect();
                    assert_eq!(kept, expect, "{what}, {name}, batches of {max}");
                    if counting {
                        // (Every row of the range read or counted as passed, none twice.)
                        assert_eq!(got.len() as u64 + want.3, all.len() as u64, "{what}, {name}, batches of {max}: rows read {} and passed {}", got.len(), want.3);
                        continue;
                    }
                    // (A sparse set over the table alone: most rows never come. No key wanted:
                    // none does, the scan done at its first row.)
                    if passes && set.is_empty() {
                        assert!(got.is_empty(), "{what}, {name}, batches of {max}: {} rows read", got.len());
                    } else if passes {
                        // (Over the table alone a block's entries are walked: the wanted keys'
                        // rows come and few others, the rows of the block each range ends in.)
                        assert!(want.1 > 0 && got.len() <= expect.len() + 200, "{what}, {name}, batches of {max}: {} rows read for {} wanted, {} goes to a later key", got.len(), expect.len(), want.1);
                    } else if walk == 2 && *name == "every 40th" && max == 256 {
                        assert!(got.len() < all.len() / 2, "{what}, {name}, batches of {max}: {} of {} rows read", got.len(), all.len());
                    }
                }
            }
        };
        check(&model, t0, "the load's snapshot", 1);
        check(&model, t1, "after updates and deletions", 1);
        // (Newer versions in another source: updates, deletions, rows deleted before written
        // again; the walk with them put in (`fill_keyed_sides`), from the memtable, then from
        // an L0 file.)
        write(&s, &mut model, (0..n).filter(|i| i % 13 == 1).map(|i| (key(i), (i % 5 != 0).then(|| Bytes::from(format!("v2-{i}"))))).collect());
        let t2 = s.visible_ts();
        check(&model, t1, "a memtable over it, the snapshot before", 0);
        check(&model, t2, "a memtable over it", 2);
        s.flush_memtables().unwrap();
        check(&model, t1, "an L0 file over it, the snapshot before", 0);
        check(&model, t2, "an L0 file over it", 2);
    }

    /// `fill_count` (a bare `count(*)`'s fill) counts the rows `fill_batch` hands out and the
    /// snapshot sees, at snapshots between updates and deletions, a block's rows counted
    /// without their keys (`sst::Block::run_count`). The keys are the executor's (`keys`): an
    /// integer, then a string. Integers share their first bytes, and strings start with
    /// others ("ab", then "abc" after the same integer: a string ends `00 01`, so neither key
    /// begins the other). One key's versions span blocks, its newest seen in the middle of
    /// them at one snapshot; older versions keep part of their version from the entry before.
    /// Keys at restarts equal to the row before where it stored its own bytes, but another key.
    /// The same with a memtable over the files. Read for their values alone (`fill_values`), the
    /// same values in order, some rows without their keys, every value stored out of line
    /// with its key.
    #[test]
    fn counts_without_keys_match_the_rows() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, ..opts() }).unwrap();
        let mut model = Model::new();
        let key = |i: i64, t: &str| {
            let mut k = b"tabl0001".to_vec();
            keys::put_int_key(&mut k, i);
            keys::encode_value(&mut k, &crate::types::Value::Text(t.into()), false);
            k
        };
        // (Integers whose encodings share 7 bytes, and 6.)
        let ints: Vec<i64> = (0..1500).chain(65_530..65_545).chain([1 << 20, (1 << 20) + 1]).collect();
        let texts = ["ab", "abc", "abd", "a\0b", "b"];
        let mut all: Vec<Vec<u8>> = ints.iter().flat_map(|&i| texts.iter().map(move |t| key(i, t))).collect();
        // (Integers (2m, 1), (2m, 2), (2m + 1, 2) in a word's last two bytes: the second stores its
        // last byte and the string alone, the third has those bytes where the second has them and
        // differs before. At a restart it is another key the walk can't tell from the bytes the
        // row before stored: left to the merge, which counts it.)
        all.extend((0..400i64).flat_map(|h| [(1 << 24) + h * 512 + 1, (1 << 24) + h * 512 + 2, (1 << 24) + h * 512 + 256 + 2]).map(|i| key(i, "x")));
        all.sort();
        // (No key begins another: one that did would begin every key between them too.)
        assert!(all.windows(2).all(|w| !w[1].starts_with(&w[0])), "a key begins the next one");
        let write = |s: &Arc<Store>, model: &mut Model, w: Vec<(Vec<u8>, Option<Bytes>)>| {
            let ts = s.commit(w.clone(), |_| Ok(())).unwrap();
            for (k, v) in w {
                model.entry(k).or_default().push((ts, v));
            }
            ts
        };
        for c in all.chunks(2000) {
            write(&s, &mut model, c.iter().map(|k| (k.clone(), Some(Bytes::from(format!("v0-{}", k.len()))))).collect());
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        // (Held to the end: every compaction keeps the versions after it.)
        let _pin = s.pin(t0);
        // (Some of them stored out of line, as their first byte says (`toast::has_external`).)
        let v1 = |i: usize| match i % 21 {
            3 => Bytes::from([&[row::ROW_HEADER_EXT][..], format!("ext-{i}").as_bytes()].concat()),
            _ => Bytes::from(format!("v1-{i}")),
        };
        write(&s, &mut model, all.iter().enumerate().filter(|(i, _)| i % 7 == 3 || i % 11 == 5).map(|(i, k)| (k.clone(), (i % 11 != 5).then(|| v1(i)))).collect());
        let t1 = s.visible_ts();
        // (One key written again and again, deleted once in the middle.)
        let hot = key(700, "abc");
        let mut mid = 0;
        for g in 0..600 {
            let v = (g != 300).then(|| Bytes::from(format!("hot-{g:04}-{}", "x".repeat(30))));
            let ts = write(&s, &mut model, vec![(hot.clone(), v)]);
            if g == 450 {
                mid = ts;
            }
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        let t2 = s.visible_ts();
        // (A block ends inside the hot key's versions: its last entry is one of them, not the oldest.)
        let oldest = model[&hot][0].0;
        let v = s.view();
        assert!(
            v.l1.iter().any(|f| (0..f.block_count()).any(|j| user_key(f.block_last_key(j)) == hot.as_slice() && key_ts(f.block_last_key(j)) != oldest)),
            "no block ends inside the hot key's versions"
        );
        drop(v);
        let (start, end) = (b"tabl0001".to_vec(), b"tabl0002".to_vec());
        // (`keyless`: a run counted some rows without their keys.)
        let check = |model: &Model, ts: u64, what: &str, keyless_run: bool| {
            let want = model_at(model, ts).len();
            for max in [1usize, 7, 256, 4096] {
                let before = sst::COUNT_RUN.load(Ordering::Relaxed);
                let mut b = batch::RowBatch::default();
                let mut sc = s.scan_raw(&start, &end, ts);
                let mut n = 0;
                loop {
                    let m = sc.fill_count(&mut b, max).unwrap();
                    assert!(m <= max, "{what}: {m} rows counted for {max}");
                    if m == 0 {
                        break;
                    }
                    n += m;
                }
                assert_eq!(n, want, "{what}: counted in fills of {max}");
                let mut sc = s.scan_raw(&start, &end, ts);
                let mut rows = 0;
                loop {
                    b.clear();
                    sc.fill_batch(&mut b, max).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    rows += b.len();
                }
                assert_eq!(rows, want, "{what}: rows in batches of {max}");
                // (Read for their values alone, `fill_values`: the same values in order, a row
                // with a key the right one, a value stored out of line always with its key.)
                let expect = model_at(model, ts);
                let mut sc = s.scan_raw(&start, &end, ts);
                let (mut got, mut keyless) = (Vec::new(), 0);
                loop {
                    b.clear();
                    sc.fill_values(&mut b, max).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    for i in 0..b.len() {
                        let (k, _) = b.get(i);
                        let v = b.value_bytes(i);
                        let at = got.len();
                        assert!(k.is_empty() || expect.get(at).is_some_and(|e| e.0 == k), "{what}: row {at}'s key in batches of {max}");
                        assert!(!(k.is_empty() && toast::has_external(&v)), "{what}: an out-of-line value without its key");
                        keyless += k.is_empty() as usize;
                        got.push(v);
                    }
                }
                assert_eq!(got, expect.iter().map(|e| e.1.clone()).collect::<Vec<_>>(), "{what}: values in batches of {max}");
                if keyless_run && max > 1 {
                    assert!(keyless > 0, "{what}: no row without its key in batches of {max}");
                }
                if keyless_run && max > 1 {
                    assert!(sst::COUNT_RUN.load(Ordering::Relaxed) > before, "{what}: no rows counted keyless in fills of {max}");
                }
            }
        };
        let (restarts, carried, same) = (sst::COUNT_RESTART.load(Ordering::Relaxed), sst::COUNT_CARRIED.load(Ordering::Relaxed), sst::COUNT_SAME_TAIL.load(Ordering::Relaxed));
        check(&model, t0, "the load's snapshot", true);
        check(&model, t1, "after updates and deletions", true);
        check(&model, mid, "the hot key's newest seen among its versions", true);
        check(&model, t2, "after the hot key's writes", true);
        assert!(sst::COUNT_RESTART.load(Ordering::Relaxed) > restarts, "no row at a restart told apart from the row before");
        assert!(sst::COUNT_CARRIED.load(Ordering::Relaxed) > carried, "no older version passed that keeps part of the version before");
        assert!(sst::COUNT_SAME_TAIL.load(Ordering::Relaxed) > same, "no restart's key equal to the row before's own bytes left to the merge");
        // (A memtable over the files: updates, deletions, the hot key again.)
        write(&s, &mut model, all.iter().enumerate().filter(|(i, _)| i % 13 == 1).map(|(i, k)| (k.clone(), (i % 5 != 0).then(|| Bytes::from(format!("v2-{i}"))))).collect());
        write(&s, &mut model, vec![(hot.clone(), None)]);
        let t3 = s.visible_ts();
        check(&model, t2, "a memtable over it, the snapshot before", false);
        check(&model, t3, "a memtable over it", false);
    }

    /// An index's entries whose values are the rows' keys they end with, stored derived
    /// (`sst::derived_tail`), go a block run at a time (`Block::run_rows_to` makes each value from
    /// its key) and come as the row-at-a-time scan (`Scan::next`) and the snapshot have them:
    /// blocks mixing derived values and stored ones, an indexed value five entries share,
    /// versions the snapshot doesn't see, deleted entries, entries written again with a value of
    /// their own; runs stopped mid-block by the batch's room and by the range's ends. Counted
    /// alone (`fill_count`), as many.
    #[test]
    fn runs_take_derived_index_entries() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, ..opts() }).unwrap();
        let mut model = Model::new();
        let write = |s: &Arc<Store>, model: &mut Model, w: Vec<(Vec<u8>, Option<Bytes>)>| {
            let ts = s.commit(w.clone(), |_| Ok(())).unwrap();
            for (k, v) in w {
                model.entry(k).or_default().push((ts, v));
            }
        };
        // (The entry: the index's prefix, the indexed value (one in five entries share it), the
        // row's key's tail; its value the row's key: the prefix's first 4 bytes, 4 zero bytes,
        // that tail. Every third entry, and an entry written again, a value of its own.)
        // (One indexed value in four long: keys past `sst::KEY`, the run's general way.)
        let entry = |i: u32| format!("ixa00001v{:04}{}r{i:06}", i / 5, if (i / 5).is_multiple_of(4) { "-".repeat(20) } else { String::new() }).into_bytes();
        let derived = |i: u32| Bytes::from([b"ixa0".as_slice(), &[0; 4], format!("r{i:06}").as_bytes()].concat());
        let value = |i: u32, again: bool| if i.is_multiple_of(3) || again { Bytes::from(format!("own-{i}-{again}")) } else { derived(i) };
        let n = 6000u32;
        for c in 0..3 {
            write(&s, &mut model, (c * n / 3..(c + 1) * n / 3).map(|i| (entry(i), Some(value(i, false)))).collect());
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        // (Held: the compaction below keeps the versions it reads.)
        let _pin = s.pin(t0);
        write(&s, &mut model, (0..n).filter(|i| i % 7 == 2 || i % 11 == 4).map(|i| (entry(i), (i % 7 != 2).then(|| value(i, i % 2 == 0)))).collect());
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        assert!(s.view().l1.iter().any(|f| (0..f.block_count()).any(|b| f.block(b).unwrap().derived())), "no block of derived values");
        let t1 = s.visible_ts();
        for ts in [t0, t1] {
            let all = model_at(&model, ts);
            for (start, end) in [(Vec::new(), Vec::new()), (entry(1234), entry(3777)), (entry(2502), entry(2603))] {
                let expect: Vec<_> = all.iter().filter(|(k, _)| *k >= start && (end.is_empty() || *k < end)).cloned().collect();
                let rows: Vec<_> = s.scan(&start, &end, ts).map(|r| r.unwrap()).collect();
                assert_eq!(rows, expect, "row at a time, at {ts}, from {start:?}");
                for max in [1, 7, 256] {
                    let before = sst::DERIVED_RUN.load(Ordering::Relaxed);
                    let mut sc = s.scan_raw(&start, &end, ts);
                    let (mut b, mut got) = (batch::RowBatch::default(), Vec::new());
                    loop {
                        b.clear();
                        sc.fill_batch(&mut b, max).unwrap();
                        if b.is_empty() {
                            break;
                        }
                        got.extend((0..b.len()).map(|i| (b.get(i).0.to_vec(), b.value_bytes(i))));
                    }
                    assert_eq!(got, expect, "batches of {max}, at {ts}, from {start:?}");
                    // (Past a batch's first row, derived entries come in the block's run.)
                    if max > 1 {
                        assert!(sst::DERIVED_RUN.load(Ordering::Relaxed) > before, "batches of {max}, at {ts}: no derived entry in a run");
                    }
                    // (Counted alone, a bare count(*)'s fill: as many, a derived block's rows
                    // counted where they lie, `Block::run_count`.)
                    let before = sst::COUNT_RUN.load(Ordering::Relaxed);
                    let mut sc = s.scan_raw(&start, &end, ts);
                    let mut counted = 0;
                    loop {
                        let m = sc.fill_count(&mut b, max).unwrap();
                        if m == 0 {
                            break;
                        }
                        counted += m;
                    }
                    assert_eq!(counted, expect.len(), "counted in fills of {max}, at {ts}, from {start:?}");
                    if max > 1 && start.is_empty() {
                        assert!(sst::COUNT_RUN.load(Ordering::Relaxed) > before, "fills of {max}, at {ts}: no derived entry counted in a run");
                    }
                }
            }
        }
    }

    /// Two sources whose blocks interleave, an UPDATE's L0 file over a table's L1 file
    /// (`sst::zip_rows`' two sides, their user keys compared once), read every way as the model
    /// has them: keys of one length taking turns side by side, a key on both sides (the newer
    /// version wins, the older passed), keys on one side alone, deletions, keys a byte longer
    /// among them (the general comparison), a third source over both, and a snapshot from
    /// before the update.
    #[test]
    fn interleaved_sources_read_as_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { background: false, memtable_bytes: 64 << 20, ..opts() }).unwrap();
        let mut model = Model::new();
        let write = |s: &Arc<Store>, model: &mut Model, w: Vec<(Vec<u8>, Option<Bytes>)>| {
            let ts = s.commit(w.clone(), |_| Ok(())).unwrap();
            for (k, v) in w {
                model.entry(k).or_default().push((ts, v));
            }
        };
        // (A row key's 17 bytes; one in 37 a byte longer.)
        let key = |i: u32| {
            let mut k = format!("tbl00001{i:09}").into_bytes();
            if i % 37 == 5 {
                k.push(b'x');
            }
            k
        };
        let n = 4_000u32;
        write(&s, &mut model, (0..n).filter(|i| i % 10 != 3).map(|i| (key(i), Some(Bytes::from(format!("row {i} {}", "a".repeat(30)))))).collect());
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let t0 = s.visible_ts();
        let _pin = s.pin(t0);
        // The UPDATE's file: every other row a new version, rows only it has, rows deleted.
        write(
            &s,
            &mut model,
            (0..n)
                .filter(|i| i % 2 == 0 || i % 10 == 3 || i % 17 == 1)
                .map(|i| (key(i), (i % 17 != 1).then(|| Bytes::from(format!("new {i}")))))
                .collect(),
        );
        s.flush_memtables().unwrap();
        assert_eq!((s.view().l0.len(), s.view().l1.len()), (1, 1));
        let t1 = s.visible_ts();
        check_at(&s, &model, t0, "two sources, the snapshot before");
        check_at(&s, &model, t1, "two sources");
        // A third source over both: the general merge of more sides.
        write(&s, &mut model, (0..n).filter(|i| i % 3 == 0).map(|i| (key(i), (i % 9 != 0).then(|| Bytes::from(format!("third {i}"))))).collect());
        s.flush_memtables().unwrap();
        check_at(&s, &model, t1, "three sources, the snapshot before");
        check_at(&s, &model, s.visible_ts(), "three sources");
    }

    /// Every version written: key -> [(ts, value)].
    type Model = BTreeMap<Vec<u8>, Vec<(u64, Option<Bytes>)>>;

    /// What a snapshot at `ts` sees in `model`.
    fn model_at(model: &Model, ts: u64) -> Vec<(Vec<u8>, Bytes)> {
        model
            .iter()
            .filter_map(|(k, vs)| {
                let v = vs.iter().rev().find(|(t, _)| *t <= ts)?.1.clone()?;
                Some((k.clone(), v))
            })
            .collect()
    }

    /// The store at `ts` read every way (scans both ways, point and batched reads) against
    /// the model.
    fn check_at(s: &Store, model: &Model, ts: u64, what: &str) {
        let expect = model_at(model, ts);
        let all: Vec<_> = s.scan(b"", b"", ts).map(|r| r.unwrap()).collect();
        assert_eq!(all, expect, "{what}: scan at {ts}");
        let mut rev: Vec<_> = s.scan_rev(b"", b"", ts).map(|r| r.unwrap()).collect();
        rev.reverse();
        assert_eq!(rev, expect, "{what}: reverse scan at {ts}");
        // Batched (`fill_batch`: runs of a source's block, older versions in the next source
        // passed in the run).
        for max in [1, 3, 64] {
            let mut sc = s.scan(b"", b"", ts);
            let (mut b, mut got) = (batch::RowBatch::default(), Vec::new());
            loop {
                b.clear();
                sc.fill_batch(&mut b, max).unwrap();
                if b.is_empty() {
                    break;
                }
                got.extend((0..b.len()).map(|i| (b.get(i).0.to_vec(), b.value_bytes(i))));
            }
            assert_eq!(got, expect, "{what}: batches of {max} at {ts}");
        }
        // Ranges ending inside blocks, batched (a run stops at the end, or at another source's
        // head before it, whose newer version is taken in place). (None of one 8-byte key and
        // the next: such a range is a whole relation's to `hot`, kept after a few scans and
        // trimmed to the gc horizon, which these unpinned snapshots are behind.)
        let keys: Vec<&[u8]> = model.keys().map(|k| k.as_slice()).collect();
        for (i, m) in [(0, 50), (7, 333), (keys.len() / 3, 97), (keys.len() / 2, 3), (keys.len() / 2, 1000)] {
            let Some(&start) = keys.get(i) else { continue };
            let end = keys.get(i + m).map_or(b"\xff".to_vec(), |k| k.to_vec());
            let want: Vec<_> = expect.iter().filter(|(k, _)| k.as_slice() >= start && k < &end).cloned().collect();
            for max in [2, 64] {
                let mut sc = s.scan(start, &end, ts);
                let (mut b, mut got) = (batch::RowBatch::default(), Vec::new());
                loop {
                    b.clear();
                    sc.fill_batch(&mut b, max).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    got.extend((0..b.len()).map(|i| (b.get(i).0.to_vec(), b.value_bytes(i))));
                }
                assert_eq!(got, want, "{what}: batches of {max} in {start:?}..{end:?} at {ts}");
            }
        }
        let got = s.get_versions(&keys, ts).unwrap();
        for (k, g) in keys.iter().zip(got) {
            let want = model_at(&BTreeMap::from([(k.to_vec(), model[*k].clone())]), ts)
                .pop()
                .map(|e| e.1);
            assert_eq!(g.and_then(|(_, v)| v), want, "{what}: get_versions {k:?} at {ts}");
            assert_eq!(s.get(k, ts).unwrap(), want, "{what}: get {k:?} at {ts}");
        }
        // The first row of ranges (one point reader, ranges ascending and not): the first
        // row of a scan, or `Unknown` past deleted keys.
        let mut r = s.point_reader(ts, false);
        let bounds: Vec<Vec<u8>> = model.keys().flat_map(|k| [k.clone(), [k.as_slice(), &[0]].concat()]).collect();
        for (i, start) in bounds.iter().enumerate().chain(bounds.iter().enumerate().rev().step_by(3)) {
            for end in [bounds.get(i + 1).cloned().unwrap_or_default(), bounds.get(i + 7).cloned().unwrap_or_default(), Vec::new()] {
                let want = expect.iter().find(|(k, _)| k >= start && (end.is_empty() || k < &end));
                match s.first_with(&mut r, start, &end, true).unwrap() {
                    point::First::Row(k, v) => assert_eq!(Some(&(k, v)), want, "{what}: first in {start:?}..{end:?} at {ts}"),
                    point::First::None => assert_eq!(want, None, "{what}: first in {start:?}..{end:?} at {ts}"),
                    point::First::Unknown => {}
                }
            }
        }
    }

    /// Big commits go in as SSTs of their own; small ones before and after them, unflushed,
    /// are recovered around them after a crash (the store dropped unclosed, its background
    /// work off so nothing was flushed), and flushing and partial compactions keep every
    /// version a pinned snapshot needs.
    /// What a store's blocks take with zstd at `sst::ZSTD_LEVEL` without a dictionary (L0's
    /// codec before `l0_writer` took LZ4) and with LZ4 (its codec since): every block of every
    /// file, decompressed and compressed again both ways. A measurement, not a check (HANDOFF
    /// "The flush thread: L0 files written with LZ4"): `L0_RATIO_DIRS=<store dir>,…` (copies;
    /// each is opened as a store), `cargo test --lib -- --ignored l0_codec_ratio --nocapture`.
    #[test]
    #[ignore]
    fn l0_codec_ratio() {
        let Ok(dirs) = std::env::var("L0_RATIO_DIRS") else { return };
        for d in dirs.split(',').filter(|d| !d.is_empty()) {
            let s = Store::open(Path::new(d), StoreOptions { background: false, ..StoreOptions::default() }).unwrap();
            let v = s.view();
            let (mut blocks, mut raw, mut zstd, mut lz4) = (0u64, 0u64, 0u64, 0u64);
            for f in v.l0.iter().chain(v.l1.iter()) {
                for i in 0..f.block_count() {
                    let body = f.body(i).unwrap();
                    blocks += 1;
                    raw += body.len() as u64;
                    zstd += zstd::bulk::compress(&body, sst::ZSTD_LEVEL).unwrap().len() as u64;
                    lz4 += lz4_flex::block::compress(&body).len() as u64;
                }
            }
            println!(
                "l0_codec_ratio {d}: {blocks} blocks, raw {raw}, zstd {zstd}, lz4 {lz4}, lz4/zstd {:.3}",
                lz4 as f64 / zstd.max(1) as f64
            );
        }
    }

    #[test]
    fn ingested_commits_and_crash_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions {
            memtable_bytes: 16 << 10,
            sync: false,
            background: false,
            l0_compaction_trigger: 3,
            ..StoreOptions::default()
        };
        let mut s = Store::open(dir.path(), o()).unwrap();
        let mut model: Model = BTreeMap::new();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut pins: Vec<SnapshotPin> = Vec::new();
        let mut around = 0;
        let mut lz4_crashed = 0;
        for round in 0..40u64 {
            // Small commits: a few keys each, under the ingest size.
            for _ in 0..rnd(6) {
                let writes: Vec<(Vec<u8>, Option<Bytes>)> = (0..1 + rnd(4))
                    .map(|_| {
                        let k = format!("k{:04}", rnd(600)).into_bytes();
                        let v = (rnd(5) != 0).then(|| Bytes::from(format!("s{round}-{}", rnd(1000))));
                        (k, v)
                    })
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .collect();
                assert!(!s.ingests(&writes));
                let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
                for (k, v) in writes {
                    model.entry(k).or_default().push((ts, v));
                }
            }
            // A big one now and then: a run of keys, some deleted.
            if rnd(3) == 0 {
                let from = rnd(500);
                let writes: Vec<(Vec<u8>, Option<Bytes>)> = (from..from + 100 + rnd(200))
                    .map(|i| {
                        let v = (i % 7 != 3).then(|| Bytes::from(format!("big{round}-{i}-{}", "x".repeat(40))));
                        (format!("k{i:04}").into_bytes(), v)
                    })
                    .collect();
                assert!(s.ingests(&writes));
                let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
                for (k, v) in writes {
                    model.entry(k).or_default().push((ts, v));
                }
            }
            match rnd(6) {
                0 => s.flush_all().unwrap(),
                1 => {
                    s.rotate().unwrap();
                    s.flush_all().unwrap();
                    s.maybe_compact().unwrap();
                }
                2 => {
                    // A crash: nothing closed or flushed; pinned snapshots are gone with it.
                    pins.clear();
                    let last = s.visible_ts();
                    // (L0's files LZ4's, which recovery reads: `Store::l0_writer`.)
                    lz4_crashed += s.view().l0.iter().map(|f| f.lz4_blocks().unwrap()).sum::<usize>();
                    // (The case to recover around: an ingested commit with older commits
                    // only in the WAL.)
                    let imm = s.view().imm.clone();
                    if imm.iter().position(|f| matches!(f, Frozen::Sst(_)))
                        .is_some_and(|i| imm[i..].iter().any(|f| matches!(f, Frozen::Mem(_))))
                    {
                        around += 1;
                    }
                    drop(imm);
                    drop(s);
                    s = Store::open(dir.path(), o()).unwrap();
                    assert_eq!(s.visible_ts(), last, "round {round}: recovered visible ts");
                    // (Recovery flushed every memtable: L0 holds one range of commits per
                    // file, in order.)
                    let v = s.view();
                    assert!(v.imm.is_empty());
                    assert!(v.l0.windows(2).all(|w| w[0].meta.min_ts > w[1].meta.max_ts));
                }
                _ => {}
            }
            if rnd(4) == 0 {
                pins.push(s.pin_visible());
            }
            let latest = s.visible_ts();
            check_at(&s, &model, latest, &format!("round {round}"));
            for p in &pins {
                check_at(&s, &model, p.ts, &format!("round {round}, pinned"));
            }
            // L0 is written with LZ4 (or raw, a block it doesn't shrink), L1 with zstd.
            let v = s.view();
            for f in v.l0.iter() {
                let zstd = (0..f.block_count()).filter(|&b| matches!(f.block_codec(b).unwrap(), 1 | 3)).count();
                assert_eq!(zstd, 0, "round {round}: L0 file {} has zstd blocks", f.meta.id);
            }
            assert!(v.l1.iter().all(|f| f.lz4_blocks().unwrap() == 0), "round {round}: an L1 block LZ4's");
        }
        // A clean close leaves nothing to replay; reopened, everything reads the same.
        assert!(around > 0, "no crash with an ingested commit over unflushed ones");
        assert!(lz4_crashed > 0, "no crash with LZ4 blocks in L0");
        let last = s.visible_ts();
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), o()).unwrap();
        assert_eq!(s.visible_ts(), last);
        check_at(&s, &model, last, "after close");
        assert!(wal::list(dir.path()).unwrap().iter().all(|seq| {
            std::fs::metadata(wal::wal_path(dir.path(), *seq)).map_or(true, |m| m.len() == 0)
        }));
    }

    /// Range deletions (`rdel`) committed among small and ingested commits: every read at
    /// every pinned snapshot is the model's (each covered key deleted at the deletion's ts),
    /// through flushes, compactions, the deleted ranges' collection and marker retirement,
    /// and crashes; and what they cover leaves the files.
    #[test]
    fn range_deletions_and_crash_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let o = || StoreOptions {
            memtable_bytes: 16 << 10,
            sync: false,
            background: false,
            l0_compaction_trigger: 3,
            target_file_bytes: 8 << 10,
            ..StoreOptions::default()
        };
        let mut s = Store::open(dir.path(), o()).unwrap();
        let mut model: Model = BTreeMap::new();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut pins: Vec<SnapshotPin> = Vec::new();
        let mut deleted = 0;
        for round in 0..60u64 {
            let mut writes: BTreeMap<Vec<u8>, Option<Bytes>> = BTreeMap::new();
            let big = rnd(4) == 0;
            for _ in 0..if big { 300 } else { 1 + rnd(8) } {
                let k = format!("k{:04}", rnd(600)).into_bytes();
                writes.insert(k, (rnd(6) != 0).then(|| Bytes::from(format!("v{round}-{}", "x".repeat(30)))));
            }
            // A range deletion now and then, with writes of its own in the range.
            let range = (rnd(3) == 0).then(|| {
                let a = rnd(550);
                (format!("k{a:04}").into_bytes(), format!("k{:04}", a + 1 + rnd(120)).into_bytes())
            });
            if let Some((a, b)) = &range {
                writes.insert(rdel::marker_key(a), Some(Bytes::from(b.clone())));
            }
            let writes: Vec<_> = writes.into_iter().collect();
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            if let Some((a, b)) = &range {
                deleted += 1;
                for (k, vs) in model.range_mut::<[u8], _>((Bound::Included(a.as_slice()), Bound::Excluded(b.as_slice()))) {
                    if !writes.iter().any(|w| &w.0 == k) {
                        vs.push((ts, None));
                    }
                }
            }
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
            match rnd(6) {
                0 => s.flush_all().unwrap(),
                1 | 2 => {
                    s.rotate().unwrap();
                    s.flush_all().unwrap();
                    s.maybe_compact().unwrap();
                    s.collect_ranges().unwrap();
                    // Retired markers: deleted at a ts of their own.
                    for (k, vs) in model.iter_mut().filter(|(k, _)| rdel::is_marker(k)) {
                        if let Some((t, None)) = s.get_version(k, u64::MAX >> 1).unwrap()
                            && vs.last().is_some_and(|l| l.0 < t)
                        {
                            vs.push((t, None));
                        }
                    }
                }
                3 => {
                    pins.clear();
                    let last = s.visible_ts();
                    drop(s);
                    s = Store::open(dir.path(), o()).unwrap();
                    assert_eq!(s.visible_ts(), last, "round {round}: recovered visible ts");
                }
                _ => {}
            }
            if rnd(4) == 0 {
                pins.push(s.pin_visible());
            }
            check_at(&s, &model, s.visible_ts(), &format!("round {round}"));
            for p in &pins {
                check_at(&s, &model, p.ts, &format!("round {round}, pinned"));
            }
        }
        assert!(deleted > 5);
        // With no snapshot left, collected: no file keeps a covered version, the markers go.
        pins.clear();
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        s.collect_ranges().unwrap();
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        s.collect_ranges().unwrap();
        assert!(s.view().rdels.is_empty(), "markers left: {:?}", s.view().rdels);
        let last = s.visible_ts();
        for (_, vs) in model.iter_mut().filter(|(k, _)| rdel::is_marker(k)) {
            vs.push((last, None));
        }
        check_at(&s, &model, last, "collected");
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), o()).unwrap();
        check_at(&s, &model, last, "reopened");
    }

    /// Compaction rewrites only the L1 files overlapping L0's keys.
    /// A discarded range's entries leave with the next flush or compaction, unread; the
    /// rest stay, and reads never consult the list.
    #[test]
    fn discarded_ranges_leave_flushes_and_compactions() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { memtable_bytes: 1 << 20, sync: false, background: false, ..Default::default() }).unwrap();
        let put_range = |s: &Arc<Store>, keys: std::ops::Range<u32>| {
            let w: Vec<_> = keys.map(|i| (format!("d{i:05}").into_bytes(), Some(Bytes::from_static(b"v")))).collect();
            s.commit(w, |_| Ok(())).unwrap();
        };
        let keys = |s: &Store| -> Vec<String> {
            s.scan(b"d", b"e", s.visible_ts()).map(|r| String::from_utf8(r.unwrap().0).unwrap()).collect()
        };
        // Some in a file, the rest in the memtable.
        put_range(&s, 0..100);
        s.flush_memtables().unwrap();
        put_range(&s, 100..200);
        s.discard(b"d", b"d00150".to_vec());
        assert_eq!(keys(&s).len(), 200, "reads don't look at the list");
        s.flush_memtables().unwrap();
        let k = keys(&s);
        assert_eq!((k.len(), k[0].as_str(), k[100].as_str()), (150, "d00000", "d00150"), "the flush left 100..150 out");
        s.compact().unwrap();
        assert_eq!(keys(&s).first().map(String::as_str), Some("d00150"), "compaction left the file's out");
        // Everything in a memtable discarded: no file.
        let files = s.view().l0.len() + s.view().l1.len();
        put_range(&s, 150..160);
        s.discard(b"d", b"d00160".to_vec());
        s.flush_memtables().unwrap();
        assert_eq!(s.view().l0.len() + s.view().l1.len(), files);
        // (The file's older versions of them go with its next compaction, here of a file
        // whose keys overlap its.)
        put_range(&s, 170..175);
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert_eq!(keys(&s).first().map(String::as_str), Some("d00160"));
        // A file whose every key is discarded goes unread.
        s.discard(b"d", b"e".to_vec());
        s.collect_ranges().unwrap();
        assert_eq!(s.view().l0.len() + s.view().l1.len(), 0);
        assert!(keys(&s).is_empty());
    }

    /// A compaction that copies L1 blocks as they are leaves the same entries, every version
    /// and deletion, as one writing each again: over rounds of updates, deletions and new
    /// keys, one with a snapshot holding old versions (blocks it leaves unclean are written
    /// again later), and without leaving more blocks.
    #[test]
    fn copied_blocks_compact_as_a_full_rewrite() {
        // (One L1 file for the table, and files of 40 kB, a few for it: outputs that pass from
        // one input file into the next. Then a table's rows in stores writing column blocks,
        // storage format 5: those blocks copied as they are.)
        copied_blocks_compact_with(64 << 20, false);
        copied_blocks_compact_with(40 << 10, false);
        copied_blocks_compact_with(64 << 20, true);
    }

    fn copied_blocks_compact_with(target_file_bytes: u64, colblocks: bool) {
        let open = |dir: &Path, copy_blocks: bool| {
            Store::open(dir, StoreOptions { sync: false, background: false, copy_blocks, target_file_bytes, colblocks, ..StoreOptions::default() }).unwrap()
        };
        // (A value: a table's row where the stores write column blocks.)
        let val = |s: String| -> Bytes {
            if !colblocks {
                return Bytes::from(s);
            }
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100);
            b.extend(row::encode_row(&[crate::types::Value::Text(s.into()), crate::types::Value::Int4(7)]));
            Bytes::from(b)
        };
        let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let stores = [open(d1.path(), true), open(d2.path(), false)];
        let key = |i: u32| format!("tabl0001{i:06}").into_bytes();
        let mut model: Model = BTreeMap::new();
        let write = |s: &Arc<Store>, writes: Vec<(Vec<u8>, Option<Bytes>)>, model: Option<&mut Model>| {
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            if let Some(m) = model {
                for (k, v) in writes {
                    m.entry(k).or_default().push((ts, v));
                }
            }
            ts
        };
        let dump = |s: &Arc<Store>| {
            let mut out = Vec::new();
            let mut pos = sst::BlockPos::default();
            for f in s.view().l1.iter() {
                for b in 0..f.block_count() {
                    let blk = f.block(b).unwrap();
                    blk.at(0, &mut pos);
                    while pos.index() < blk.len() {
                        out.push((pos.key().to_vec(), blk.value(&pos)));
                        blk.step(&mut pos);
                    }
                }
            }
            out
        };
        let blocks = |s: &Arc<Store>| s.view().l1.iter().map(|f| f.block_count()).sum::<usize>();
        for (n, s) in stores.iter().enumerate() {
            let m = (n == 0).then_some(&mut model);
            write(s, (0..20_000).map(|i| (key(i), Some(val(format!("v0-{i}-{}", "x".repeat(40)))))).collect(), m);
            s.rotate().unwrap();
            s.flush_all().unwrap();
            s.compact().unwrap();
        }
        for round in 1..8u32 {
            let mut pins = Vec::new();
            for (n, s) in stores.iter().enumerate() {
                // (Round 3 holds a snapshot across its compaction: both versions stay.)
                if round == 3 {
                    pins.push(s.pin_visible());
                }
                let mut writes: Vec<(Vec<u8>, Option<Bytes>)> = (0..20_000u32)
                    .filter(|i| (i.wrapping_mul(2_654_435_761) >> 7) % 61 == round)
                    .map(|i| (key(i), (i % 7 != 0).then(|| val(format!("v{round}-{i}")))))
                    .collect();
                writes.extend((0..50).map(|j| (key(20_000 + round * 100 + j), Some(val(format!("new{round}-{j}"))))));
                writes.sort();
                let m = (n == 0).then_some(&mut model);
                write(s, writes, m);
                s.rotate().unwrap();
                s.flush_all().unwrap();
                s.compact().unwrap();
            }
            drop(pins);
            let (a, b) = (dump(&stores[0]), dump(&stores[1]));
            assert!(a.len() > 19_000 && stores.iter().all(|s| s.view().l0.is_empty()), "round {round}: L1 holds {} entries", a.len());
            assert_eq!(a.len(), b.len(), "round {round}");
            assert!(a == b, "round {round}: the copying compaction's entries differ");
            assert!(target_file_bytes > 1 << 20 || stores[0].view().l1.len() > 2, "{} files", stores[0].view().l1.len());
            assert!(blocks(&stores[0]) <= blocks(&stores[1]) * 21 / 20, "round {round}: {} blocks against {}", blocks(&stores[0]), blocks(&stores[1]));
        }
        let copied = stores[0].copied_blocks.load(Ordering::Relaxed);
        assert!(copied > 100, "{copied} blocks copied");
        if colblocks {
            // (The copied files' blocks are column blocks, and so is each output.)
            let cols = |s: &Arc<Store>| s.view().l1.iter().all(|f| f.meta.cols && (0..f.block_count()).any(|b| f.block(b).unwrap().is_cols()));
            assert!(cols(&stores[0]) && cols(&stores[1]), "column blocks in every file");
        }
        assert_eq!(stores[1].copied_blocks.load(Ordering::Relaxed), 0);
        // (With small files the two split their outputs in other places: a writer that took a
        // file's dictionary knows its size, one holding blocks back for its own estimates it.
        // Files under 64 kB of blocks get none, in either store.)
        if target_file_bytes > 1 << 20 {
            let dicts = |s: &Arc<Store>| s.view().l1.iter().map(|f| f.meta.dict).collect::<Vec<_>>();
            assert_eq!(dicts(&stores[0]), dicts(&stores[1]), "outputs keep a dictionary as a rewrite's have one");
        }
        check_at(&stores[0], &model, stores[0].visible_ts(), "copied");
    }

    /// L0 merged into one L0 file while its L1 files are big beside it (`merge_l0`): reads
    /// at the newest timestamp and at a snapshot held across merges stay the model's, a
    /// deletion keeps hiding what L1 holds, a hot key's old versions go, a big batch of
    /// writes goes to L1, and a reopened store (WAL replayed past the merged file) reads the
    /// same.
    #[test]
    fn l0_merges_read_as_compactions() {
        let dir = tempfile::tempdir().unwrap();
        let open = |l0_merge: bool| {
            Store::open(dir.path(), StoreOptions { sync: false, background: false, target_file_bytes: 256 << 10, l0_merge, ..StoreOptions::default() }).unwrap()
        };
        let s = open(true);
        let key = |i: u32| format!("tabl0001{i:06}").into_bytes();
        let mut model: Model = BTreeMap::new();
        let write = |s: &Arc<Store>, writes: Vec<(Vec<u8>, Option<Bytes>)>, model: &mut Model| {
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
        };
        let noise = |i: u32| (u64::from(i) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        write(&s, (0..6000).map(|i| (key(i), Some(Bytes::from(format!("v0-{i}-{:016x}{:016x}", noise(i), noise(i).rotate_left(29)))))).collect(), &mut model);
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let (mut merges, mut compactions) = (0, 0);
        let mut pin = None;
        for round in 1..=14u32 {
            if round == 5 {
                pin = Some((s.visible_ts(), s.pin_visible()));
            }
            if round == 8 {
                pin = None;
            }
            for c in 0..3u32 {
                let mut writes: Vec<(Vec<u8>, Option<Bytes>)> = (0..6000u32)
                    .filter(|i| round == 11 || (i.wrapping_mul(2_654_435_761) >> 5) % 97 == (round * 3 + c) % 97)
                    .map(|i| (key(i), (i % 5 != 0).then(|| Bytes::from(format!("v{round}.{c}-{i}-{:016x}{:016x}", noise(i ^ (round << 20) ^ (c << 28)), noise(i).rotate_left(round))))))
                    .collect();
                writes.push((b"tabl0001hot".to_vec(), Some(Bytes::from(format!("hot{round}.{c}")))));
                writes.sort();
                write(&s, writes, &mut model);
            }
            s.flush_memtables().unwrap();
            let (l0, l1) = (s.view().l0.len(), s.view().l1.iter().map(|f| f.meta.id).collect::<Vec<_>>());
            s.maybe_compact().unwrap();
            let v = s.view();
            if v.l1.iter().map(|f| f.meta.id).collect::<Vec<_>>() != l1 {
                assert!(l0 >= s.opts.l0_compaction_trigger && v.l0.is_empty(), "round {round}: {l0} L0 files compacted");
                compactions += 1;
            } else if v.l0.len() < l0 {
                assert!(l0 + 1 >= s.opts.l0_compaction_trigger && v.l0.len() == 1, "round {round}: {l0} L0 files merged into {}", v.l0.len());
                merges += 1;
            }
            assert!(v.l0.len() < s.opts.l0_compaction_trigger, "round {round}: {} L0 files", v.l0.len());
            drop(v);
            check_at(&s, &model, s.visible_ts(), &format!("round {round}"));
            if let Some((ts, _)) = &pin {
                check_at(&s, &model, *ts, &format!("round {round}, the snapshot"));
            }
        }
        assert!(merges >= 3 && compactions >= 1, "{merges} merges, {compactions} compactions");
        // Reopened without a close (the last commits replayed from the WAL), then compacted
        // by a store that doesn't merge L0.
        write(&s, vec![(key(7), None), (b"tabl0001hot".to_vec(), Some(Bytes::from_static(b"last")))], &mut model);
        drop(s);
        let s = open(false);
        check_at(&s, &model, s.visible_ts(), "reopened");
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l0.is_empty());
        check_at(&s, &model, s.visible_ts(), "compacted");
    }

    #[test]
    fn compaction_leaves_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(
            dir.path(),
            StoreOptions {
                memtable_bytes: 64 << 10,
                sync: false,
                background: false,
                target_file_bytes: 8 << 10,
                ..StoreOptions::default()
            },
        )
        .unwrap();
        let mut model: Model = BTreeMap::new();
        let mut write = |s: &Arc<Store>, keys: std::ops::Range<u32>, tag: &str| {
            let writes: Vec<_> = keys
                .map(|i| (format!("t{i:05}").into_bytes(), Some(Bytes::from(format!("{tag}-{i}-{}", "y".repeat(30))))))
                .collect();
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
        };
        write(&s, 0..2000, "a");
        s.flush_all().unwrap();
        s.compact().unwrap();
        let before: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
        assert!(before.len() > 4);
        // New keys past the end (a new table's rows): no L1 file is rewritten.
        write(&s, 5000..5100, "b");
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let after: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
        assert_eq!(&after[..before.len()], &before[..], "{before:?} -> {after:?}");
        // An update inside: the files around it are, the rest aren't.
        write(&s, 1000..1010, "c");
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let again: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
        let kept = after.iter().filter(|id| again.contains(id)).count();
        assert!(kept >= after.len() - 2, "{after:?} -> {again:?}");
        let v = s.view();
        assert!(v.l0.is_empty());
        assert!(v.l1.windows(2).all(|w| user_key(&w[0].meta.last_key) < user_key(&w[1].meta.first_key)));
        drop(v);
        check_at(&s, &model, s.visible_ts(), "compacted");
    }

    #[test]
    fn compaction_outputs_end_where_tables_and_indexes_do() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), StoreOptions { sync: false, background: false, ..StoreOptions::default() }).unwrap();
        let mut model: Model = BTreeMap::new();
        let key = |table: u32, index: u32, i: u32| [table.to_be_bytes(), index.to_be_bytes(), i.to_be_bytes()].concat();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            format!("{seed:016x}")
        };
        let mut write = |s: &Arc<Store>, keys: Vec<Vec<u8>>| {
            let writes: Vec<_> = keys
                .into_iter()
                .map(|k| (k, Some(Bytes::from((0..5).map(|_| noise()).collect::<String>()))))
                .collect();
            let ts = s.commit(writes.clone(), |_| Ok(())).unwrap();
            for (k, v) in writes {
                model.entry(k).or_default().push((ts, v));
            }
        };
        // The store's own keys (table 0), a big table's rows and index entries (table 5), and
        // a small table's rows (table 6).
        let mut keys: Vec<Vec<u8>> = (0..50).map(|i| key(0, 0x22, i)).collect();
        keys.extend((0..8000).map(|i| key(5, 0, i)));
        keys.extend((0..8000).map(|i| key(5, 1, i)));
        keys.extend((0..10).map(|i| key(6, 0, i)));
        write(&s, keys);
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let parts = |f: &SstReader| (f.meta.first_key[..8].to_vec(), f.meta.last_key[..8].to_vec());
        let l1: Vec<(Vec<u8>, Vec<u8>)> = s.view().l1.iter().map(|f| parts(f)).collect();
        assert_eq!(
            l1,
            [(0, 0x22), (5, 0), (5, 1), (6, 0)]
                .map(|(t, i)| (key(t, i, 0)[..8].to_vec(), key(t, i, 0)[..8].to_vec()))
                .to_vec(),
            "one file per table and index"
        );
        let before: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
        // A write of the store's own keys rewrites their file only.
        write(&s, vec![key(0, 0x22, 7)]);
        s.rotate().unwrap();
        s.flush_all().unwrap();
        s.compact().unwrap();
        let after: Vec<u64> = s.view().l1.iter().map(|f| f.meta.id).collect();
        assert_ne!(after[0], before[0]);
        assert_eq!(after[1..], before[1..], "{before:?} -> {after:?}");
        check_at(&s, &model, s.visible_ts(), "compacted");
    }

    /// A scan whose reader wants the rows of some keys alone (`LazyRows::want`, storage format
    /// 5) passes over a column block's other rows by its key column (`Scan::pass_keys`): every
    /// wanted row the scan sees comes out, as a plain scan reads it, in order and once; no row
    /// the scan doesn't see does; the rows out and the rows passed over are the rows a plain
    /// scan reads. With the table's column blocks alone, with newer versions and deletions in
    /// the memtable and in an L0 file over them, at a snapshot before those, and with several
    /// versions of a key kept in the blocks (a pinned snapshot: those blocks go the runs' way).
    /// A reader that counts no row it doesn't take (`LazyRows::want_skipping`) gets the same
    /// rows, the blocks without a wanted key sought past and not counted.
    #[test]
    fn column_blocks_pass_rows_by_wanted_keys() {
        use crate::types::Value;
        struct Keys(u64, Vec<u128>);
        impl batch::KeyWords for Keys {
            fn form(&self) -> (u64, usize) {
                (self.0, 16)
            }
            fn words(&self) -> &[u128] {
                &self.1
            }
        }
        let key = |i: u32| {
            let mut k = vec![0, 0, 0, 9, 0, 0, 0, 0];
            k.extend_from_slice(&(i as u64 * 3).to_be_bytes());
            k
        };
        let row = |i: u32, g: u32| {
            let vals = vec![Value::Int4(i as i32), Value::Text(format!("row {i} {g}").into()), Value::Int8(i as i64 * 7 + g as i64)];
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + g as u64);
            b.extend(row::encode_row(&vals));
            Bytes::from(b)
        };
        let n = 6000u32;
        let dir = tempfile::tempdir().unwrap();
        let o = StoreOptions { memtable_bytes: 256 << 10, sync: false, background: false, target_file_bytes: 1 << 20, colblocks: true, ..Default::default() };
        let s = Store::open(dir.path(), o).unwrap();
        for c in (0..n).collect::<Vec<_>>().chunks(500) {
            s.commit(c.iter().map(|&i| (key(i), Some(row(i, 0)))).collect(), |_| Ok(())).unwrap();
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let prefix = u64::from_ne_bytes(key(0)[..8].try_into().unwrap());
        // (Keys the table has, keys between its rows' and past them, none, and every one.)
        let sets: Vec<(&str, Vec<u64>)> = vec![
            ("sparse", (0..n as u64).filter(|i| i % 97 == 5).map(|i| i * 3).collect()),
            ("one in three", (0..n as u64).filter(|i| i % 3 == 0).map(|i| i * 3).collect()),
            ("absent among", (0..n as u64 * 3 + 50).filter(|x| x % 41 == 1).collect()),
            ("none", Vec::new()),
            ("all", (0..n as u64).map(|i| i * 3).collect()),
            ("the ends", vec![0, 3, (n as u64 - 1) * 3, n as u64 * 3]),
        ];
        // The rows a plain scan reads at `ts`, by key.
        let plain = |ts: u64| -> Vec<(Vec<u8>, Bytes)> { s.scan(&key(0), &key(n), ts).map(|e| e.unwrap()).collect() };
        // (`skip`: a reader that counts no row it doesn't take, `LazyRows::want_skipping`: past
        // a block passed, the scan may seek to the next wanted key, the blocks between unread.)
        let (mut passed_some, mut skipped_some) = (false, false);
        let mut check = |what: &str, ts: u64| {
            let all = plain(ts);
            for ((name, want), skip) in sets.iter().flat_map(|x| [(x, false), (x, true)]) {
                let keys = Arc::new(Keys(prefix, want.iter().map(|&x| (x as u128) << 64).collect()));
                let mut sc = s.scan(&key(0), &key(n), ts);
                let (mut b, mut lazy) = (batch::RowBatch::default(), batch::LazyRows::default());
                match skip {
                    false => lazy.want(keys),
                    true => lazy.want_skipping(keys),
                }
                let (mut got, mut passed): (Vec<(Vec<u8>, Vec<u8>)>, u64) = (Vec::new(), 0);
                loop {
                    b.clear();
                    lazy.clear();
                    sc.fill_batch_lazy(&mut b, 300, None, &mut lazy).unwrap();
                    passed += lazy.take_passed();
                    if b.is_empty() {
                        break;
                    }
                    lazy.make_all(&mut b);
                    for i in 0..b.len() {
                        let (k, v) = b.get(i);
                        got.push((k.to_vec(), v.to_vec()));
                    }
                }
                let at = |k: &[u8]| all.binary_search_by(|(x, _)| x.as_slice().cmp(k)).ok();
                assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "{what}, {name}: rows in order, each once");
                for (k, v) in &got {
                    let i = at(k).unwrap_or_else(|| panic!("{what}, {name}: a row the scan doesn't see: {k:?}"));
                    assert_eq!(v.as_slice(), &all[i].1[..], "{what}, {name}: {k:?}");
                }
                for &x in want {
                    let mut k = key(0)[..8].to_vec();
                    k.extend_from_slice(&x.to_be_bytes());
                    assert_eq!(at(&k).is_some(), got.binary_search_by(|(g, _)| g.as_slice().cmp(&k)).is_ok(), "{what}, {name}: wanted key {x}");
                }
                match skip {
                    false => assert_eq!(got.len() as u64 + passed, all.len() as u64, "{what}, {name}: rows out and rows passed over"),
                    true => assert!(got.len() as u64 + passed <= all.len() as u64, "{what}, {name}: rows out and rows passed over, skipping"),
                }
                passed_some |= passed > 0;
                skipped_some |= got.len() as u64 + passed < all.len() as u64;
                if what == "column blocks alone" && *name == "sparse" {
                    assert_eq!(got.len(), want.len(), "only the wanted rows come out of column blocks");
                }
            }
        };
        let t0 = s.visible_ts();
        check("column blocks alone", t0);
        // Newer versions and deletions over the blocks, in the memtable then in an L0 file.
        let pin = s.pin(t0);
        s.commit((0..n).filter(|i| i % 7 == 3).map(|i| (key(i), Some(row(i, 1)))).collect(), |_| Ok(())).unwrap();
        s.commit((0..n).filter(|i| i % 11 == 5).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
        check("a memtable over them", s.visible_ts());
        check("a memtable over them, the snapshot before", t0);
        s.flush_memtables().unwrap();
        check("an L0 file over them", s.visible_ts());
        check("an L0 file over them, the snapshot before", t0);
        // Compacted with the old snapshot held: both versions of a row in the blocks.
        s.compact().unwrap();
        check("several versions in the blocks", s.visible_ts());
        check("several versions in the blocks, the snapshot before", t0);
        drop(pin);
        s.compact().unwrap();
        check("compacted again", s.visible_ts());
        assert!(passed_some, "rows were passed over by key columns");
        assert!(skipped_some, "blocks without a wanted key were sought past");
    }

    /// A scan's fills over a table's column blocks with other sources over them (storage format
    /// 5): newer versions and deletions in an L0 file and in the memtable, over the same blocks.
    /// Each block's rows run up to the other sources' next head (`Block::run_rows_col`'s stop),
    /// the overlay's row winning at a key both hold, and come out as a plain scan reads them, in
    /// fills of every size: deletions inside a run and at the first and last rows of blocks,
    /// updates at the key a run stops at, a range cut inside blocks, a snapshot before the writes.
    #[test]
    fn column_block_runs_stop_at_other_sources() {
        use crate::types::Value;
        use std::sync::atomic::Ordering;
        let key = |i: u32| {
            let mut k = vec![0, 0, 0, 9, 0, 0, 0, 0];
            k.extend_from_slice(&(i as u64 * 3).to_be_bytes());
            k
        };
        let row = |i: u32, g: u32| {
            let vals = vec![Value::Int4(i as i32), Value::Text(format!("row {i} {g}").into()), Value::Int8(i as i64 * 7 + g as i64)];
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + g as u64);
            b.extend(row::encode_row(&vals));
            Bytes::from(b)
        };
        let n = 6000u32;
        let dir = tempfile::tempdir().unwrap();
        let o = StoreOptions { memtable_bytes: 256 << 10, sync: false, background: false, target_file_bytes: 1 << 20, colblocks: true, ..Default::default() };
        let s = Store::open(dir.path(), o).unwrap();
        for c in (0..n).collect::<Vec<_>>().chunks(500) {
            s.commit(c.iter().map(|&i| (key(i), Some(row(i, 0)))).collect(), |_| Ok(())).unwrap();
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        // (The last rows of the table's blocks and the first of the next, for deletions at a
        // run's ends.)
        let ends: Vec<u32> = {
            let v = s.view();
            let mut e = Vec::new();
            for f in &v.l1 {
                for j in 0..f.block_count() {
                    // (A block's last row, and the next block's first: the rows are consecutive.)
                    let uk = user_key(f.block_last_key(j));
                    if uk.len() == 16 {
                        let i = (u64::from_be_bytes(uk[8..16].try_into().unwrap()) / 3) as u32;
                        e.extend([i, i + 1].into_iter().filter(|&x| x < n));
                    }
                }
            }
            e
        };
        assert!(ends.len() > 10, "the table's blocks: {}", ends.len());
        let t0 = s.visible_ts();
        let ranges = [(key(0), key(n)), (key(17), key(n - 23))];
        let check = |what: &str, ts: u64| {
            for (lo, hi) in &ranges {
                let plain: Vec<(Vec<u8>, Bytes)> = s.scan(lo, hi, ts).map(|e| e.unwrap()).collect();
                for max in [1usize, 7, 256, 4096] {
                    let mut sc = s.scan(lo, hi, ts);
                    let (mut b, mut lazy) = (batch::RowBatch::default(), batch::LazyRows::default());
                    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                    loop {
                        b.clear();
                        lazy.clear();
                        sc.fill_batch_lazy(&mut b, max, None, &mut lazy).unwrap();
                        if b.is_empty() {
                            break;
                        }
                        lazy.make_all(&mut b);
                        for i in 0..b.len() {
                            let (k, v) = b.get(i);
                            got.push((k.to_vec(), v.to_vec()));
                        }
                    }
                    assert_eq!(got.len(), plain.len(), "{what}: rows in fills of {max}");
                    for (g, p) in got.iter().zip(&plain) {
                        assert_eq!((g.0.as_slice(), g.1.as_slice()), (p.0.as_slice(), &p.1[..]), "{what}: fills of {max}");
                    }
                }
            }
        };
        let stopped = COL_RUN_WITH_STOP.load(Ordering::Relaxed);
        // An L0 file over the blocks: updates (one in seven), deletions (one in eleven, and the
        // blocks' first and last rows of every other block).
        let mut w: Vec<(Vec<u8>, Option<Bytes>)> = (0..n).filter(|i| i % 7 == 3).map(|i| (key(i), Some(row(i, 1)))).collect();
        w.extend((0..n).filter(|i| i % 11 == 5).map(|i| (key(i), None)));
        w.extend(ends.iter().step_by(2).map(|&i| (key(i), None)));
        w.sort_by(|a, b| a.0.cmp(&b.0));
        w.dedup_by(|a, b| a.0 == b.0);
        s.commit(w, |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        assert!(!s.view().l0.is_empty(), "an L0 file over the blocks");
        check("an L0 file over the blocks", s.visible_ts());
        check("an L0 file over the blocks, the snapshot before", t0);
        // The memtable over both: updates at keys the L0 file holds too (where a run stops),
        // deletions of the other block ends, and rows written again after their deletion.
        let mut m: Vec<(Vec<u8>, Option<Bytes>)> = (0..n).filter(|i| i % 7 == 3 && i % 2 == 0).map(|i| (key(i), Some(row(i, 2)))).collect();
        m.extend(ends.iter().skip(1).step_by(2).map(|&i| (key(i), None)));
        m.extend((0..n).filter(|i| i % 11 == 5 && i % 3 == 0).map(|i| (key(i), Some(row(i, 3)))));
        m.sort_by(|a, b| a.0.cmp(&b.0));
        m.dedup_by(|a, b| a.0 == b.0);
        s.commit(m, |_| Ok(())).unwrap();
        check("the memtable and an L0 file over the blocks", s.visible_ts());
        check("the memtable and an L0 file over the blocks, the snapshot before", t0);
        assert!(COL_RUN_WITH_STOP.load(Ordering::Relaxed) > stopped, "no column-block run stopped at another source's head");
    }

    /// A scan's fills over a table's column blocks with newer versions over them as a list
    /// (storage format 5, `Cursor::run_into_cols_ov`: `gather`'s list, updates alone): in the
    /// memtable, then in an L0 file and the memtable, at keys inside runs, at blocks' first and
    /// last rows and at keys both newer sources hold. The column runs take the list's rows in
    /// their loop, the newer version winning, and the rows come out as a plain scan reads them,
    /// in fills of every size, over the whole table and a range cut inside blocks, at the
    /// snapshot after the writes and the one before.
    #[test]
    fn column_block_runs_take_the_lists_rows() {
        use crate::types::Value;
        use std::sync::atomic::Ordering;
        let key = |i: u32| {
            let mut k = vec![0, 0, 0, 9, 0, 0, 0, 0];
            k.extend_from_slice(&(i as u64 * 3).to_be_bytes());
            k
        };
        let row = |i: u32, g: u32| {
            let vals = vec![Value::Int4(i as i32), Value::Text(format!("row {i} {g}").into()), Value::Int8(i as i64 * 7 + g as i64)];
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + g as u64);
            b.extend(row::encode_row(&vals));
            Bytes::from(b)
        };
        let n = 6000u32;
        let dir = tempfile::tempdir().unwrap();
        let o = StoreOptions { memtable_bytes: 256 << 10, sync: false, background: false, target_file_bytes: 1 << 20, colblocks: true, ..Default::default() };
        let s = Store::open(dir.path(), o).unwrap();
        for c in (0..n).collect::<Vec<_>>().chunks(500) {
            s.commit(c.iter().map(|&i| (key(i), Some(row(i, 0)))).collect(), |_| Ok(())).unwrap();
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert!(s.view().l1.iter().all(|f| f.meta.cols), "the table in column blocks");
        // (The blocks' last rows and the next blocks' first.)
        let ends: Vec<u32> = {
            let v = s.view();
            let mut e = Vec::new();
            for f in &v.l1 {
                for j in 0..f.block_count() {
                    let uk = user_key(f.block_last_key(j));
                    if uk.len() == 16 {
                        let i = (u64::from_be_bytes(uk[8..16].try_into().unwrap()) / 3) as u32;
                        e.extend([i, i + 1].into_iter().filter(|&x| x < n));
                    }
                }
            }
            e
        };
        assert!(ends.len() > 10, "the table's blocks: {}", ends.len());
        let t0 = s.visible_ts();
        let ranges = [(key(0), key(n)), (key(17), key(n - 23))];
        let check = |what: &str, ts: u64| {
            for (lo, hi) in &ranges {
                let plain: Vec<(Vec<u8>, Bytes)> = s.scan(lo, hi, ts).map(|e| e.unwrap()).collect();
                for max in [1usize, 7, 256, 4096] {
                    let mut sc = s.scan(lo, hi, ts);
                    let (mut b, mut lazy) = (batch::RowBatch::default(), batch::LazyRows::default());
                    let mut got: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                    loop {
                        b.clear();
                        lazy.clear();
                        sc.fill_batch_lazy(&mut b, max, None, &mut lazy).unwrap();
                        if b.is_empty() {
                            break;
                        }
                        lazy.make_all(&mut b);
                        for i in 0..b.len() {
                            let (k, v) = b.get(i);
                            got.push((k.to_vec(), v.to_vec()));
                        }
                    }
                    assert_eq!(got.len(), plain.len(), "{what}: rows in fills of {max}");
                    for (g, p) in got.iter().zip(&plain) {
                        assert_eq!((g.0.as_slice(), g.1.as_slice()), (p.0.as_slice(), &p.1[..]), "{what}: fills of {max}");
                    }
                }
            }
        };
        let updates = |keep: &dyn Fn(u32) -> bool, g: u32| -> Vec<(Vec<u8>, Option<Bytes>)> {
            let mut w: Vec<u32> = (0..n).filter(|&i| keep(i)).collect();
            w.sort();
            w.dedup();
            w.into_iter().map(|i| (key(i), Some(row(i, g)))).collect()
        };
        let took = COL_RUN_WITH_OV.load(Ordering::Relaxed);
        // (The cut range ends inside a block, past its first row.)
        assert!(!ends.contains(&(n - 23)), "the cut range's end at a block's first row");
        // The memtable over the first half of the blocks: one row in five, and every block's first
        // and last. (The cut range ends in a block no entry of the list is in: its run stops at
        // the list's limit, past which the merge has the range's end.)
        let ends2 = ends.clone();
        s.commit(updates(&|i| i < n / 2 && (i % 5 == 2 || ends2.contains(&i)), 1), |_| Ok(())).unwrap();
        check("the memtable over the blocks", s.visible_ts());
        check("the memtable over the blocks, the snapshot before", t0);
        assert!(COL_RUN_WITH_OV.load(Ordering::Relaxed) > took, "no column-block run took the list's rows");
        // An L0 file of those, and the memtable over both: one row in seven, some at keys the
        // file holds too.
        s.flush_memtables().unwrap();
        assert!(!s.view().l0.is_empty(), "an L0 file over the blocks");
        let t1 = s.visible_ts();
        s.commit(updates(&|i| i % 7 == 3 || i % 10 == 2, 2), |_| Ok(())).unwrap();
        check("the memtable and an L0 file over the blocks", s.visible_ts());
        check("the memtable and an L0 file over the blocks, the snapshot between", t1);
        check("the memtable and an L0 file over the blocks, the snapshot before", t0);
    }

    /// A bare count over a table's column blocks (storage format 5, `Scan::fill_count_cols`)
    /// counts the rows a plain scan reads: the blocks' rows after each head counted from their
    /// entries (`Block::run_count`), none made. With the column blocks alone, with newer
    /// versions and deletions in the memtable and in an L0 file over them, at a snapshot before
    /// those, with several versions of a key kept in the blocks (a pinned snapshot), over the
    /// whole table and a range cut inside blocks, in fills of every size.
    #[test]
    fn column_blocks_count_their_rows() {
        use crate::types::Value;
        use std::sync::atomic::Ordering;
        let key = |i: u32| {
            let mut k = vec![0, 0, 0, 9, 0, 0, 0, 0];
            k.extend_from_slice(&(i as u64 * 3).to_be_bytes());
            k
        };
        let row = |i: u32, g: u32| {
            let vals = vec![Value::Int4(i as i32), Value::Text(format!("row {i} {g}").into()), Value::Int8(i as i64 * 7 + g as i64)];
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + g as u64);
            b.extend(row::encode_row(&vals));
            Bytes::from(b)
        };
        let n = 6000u32;
        let dir = tempfile::tempdir().unwrap();
        let o = StoreOptions { memtable_bytes: 256 << 10, sync: false, background: false, target_file_bytes: 1 << 20, colblocks: true, ..Default::default() };
        let s = Store::open(dir.path(), o).unwrap();
        for c in (0..n).collect::<Vec<_>>().chunks(500) {
            s.commit(c.iter().map(|&i| (key(i), Some(row(i, 0)))).collect(), |_| Ok(())).unwrap();
        }
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let ranges = [(key(0), key(n)), (key(17), key(n - 23))];
        let check = |what: &str, ts: u64| {
            for (lo, hi) in &ranges {
                let want = s.scan(lo, hi, ts).count();
                for max in [1usize, 7, 256, 4096] {
                    let mut sc = s.scan(lo, hi, ts);
                    let mut scratch = batch::RowBatch::default();
                    let mut got = 0;
                    loop {
                        let k = sc.fill_count(&mut scratch, max).unwrap();
                        assert!(k <= max && scratch.is_empty(), "{what}: a fill of {max} gave {k}");
                        if k == 0 {
                            break;
                        }
                        got += k;
                    }
                    assert_eq!(got, want, "{what}: rows counted in fills of {max}, {lo:?}..{hi:?}");
                }
            }
        };
        let (cols, run) = (COUNT_COLS.load(Ordering::Relaxed), sst::COUNT_RUN.load(Ordering::Relaxed));
        let t0 = s.visible_ts();
        check("column blocks alone", t0);
        assert!(sst::COUNT_RUN.load(Ordering::Relaxed) > run, "no column block's rows counted in a run");
        let pin = s.pin(t0);
        s.commit((0..n).filter(|i| i % 7 == 3).map(|i| (key(i), Some(row(i, 1)))).collect(), |_| Ok(())).unwrap();
        s.commit((0..n).filter(|i| i % 11 == 5).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
        check("a memtable over them", s.visible_ts());
        check("a memtable over them, the snapshot before", t0);
        s.flush_memtables().unwrap();
        check("an L0 file over them", s.visible_ts());
        check("an L0 file over them, the snapshot before", t0);
        s.compact().unwrap();
        check("several versions in the blocks", s.visible_ts());
        check("several versions in the blocks, the snapshot before", t0);
        drop(pin);
        s.compact().unwrap();
        check("compacted again", s.visible_ts());
        assert!(COUNT_COLS.load(Ordering::Relaxed) > cols, "no count went the column blocks' way");
    }

    /// A store made with column blocks (format 5) reads every row as a store without them
    /// (format 4) holding the same writes: scans by batch (rows and columns), by row and in
    /// reverse, point reads one at a time and sorted, a unique key's probe; its manifest says 5.
    /// The switch is the directory's, from when it was made: reopened with it the other way,
    /// a store goes on writing (or not) column blocks as before.
    #[test]
    fn column_blocks_read_as_rows() {
        use crate::types::{Value, numeric::Numeric};
        let key = |i: u32| {
            let mut k = vec![0, 0, 0, 9, 0, 0, 0, 0];
            k.extend_from_slice(&(i as u64).to_be_bytes());
            k
        };
        let row = |i: u32, g: u32| {
            let num = |s: String| Value::numeric(Numeric::parse_pg(&s).unwrap());
            let vals = vec![
                Value::Int4(i as i32),
                num(format!("{}.{:02}", i * 37 % 9000, (i + g) % 100)),
                Value::Text(["A", "N", "R"][(i % 3) as usize].into()),
                Value::Text("x".repeat((i * 13 % 90) as usize).into()),
                Value::Date(9000 + (i % 2000) as i32),
                if i % 4 == 1 { Value::Null } else { Value::Bool(i.is_multiple_of(4)) },
                Value::Int8(i as i64 * g as i64),
                Value::Float8(i as f64 / 7.0),
            ];
            let mut b = vec![row::ROW_HEADER];
            sst::put_varint(&mut b, 100 + g as u64);
            b.extend(row::encode_row(&vals));
            Bytes::from(b)
        };
        let types = [
            crate::types::DataType::Int4,
            crate::types::DataType::Numeric(-1),
            crate::types::DataType::Text,
            crate::types::DataType::Text,
            crate::types::DataType::Date,
            crate::types::DataType::Bool,
            crate::types::DataType::Int8,
            crate::types::DataType::Float8,
        ];
        let n = 6000u32;
        let mut seen: Vec<Vec<String>> = Vec::new();
        for on in [false, true] {
            let mut lazy_seen = false;
            let mut masked_nulls = false;
            let dir = tempfile::tempdir().unwrap();
            let o = |on| StoreOptions { memtable_bytes: 256 << 10, sync: false, background: false, target_file_bytes: 1 << 20, colblocks: on, ..Default::default() };
            let mut s = Store::open(dir.path(), o(on)).unwrap();
            for c in (0..n).collect::<Vec<_>>().chunks(500) {
                s.commit(c.iter().map(|&i| (key(i), Some(row(i, 0)))).collect(), |_| Ok(())).unwrap();
            }
            s.flush_memtables().unwrap();
            s.compact().unwrap();
            // (Rows updated and deleted after: L0 over the column blocks, then a reopen.)
            s.commit((0..n).filter(|i| i % 7 == 3).map(|i| (key(i), Some(row(i, 1)))).collect(), |_| Ok(())).unwrap();
            s.commit((0..n).filter(|i| i % 11 == 5).map(|i| (key(i), None)).collect(), |_| Ok(())).unwrap();
            s.flush_memtables().unwrap();
            s.close().unwrap();
            drop(s);
            s = Store::open(dir.path(), o(!on)).unwrap();
            let mut out: Vec<String> = Vec::new();
            for phase in 0..2 {
                let ts = s.visible_ts();
                let (lo, hi) = (key(0), key(n));
                // Batches: rows and columns.
                let mut sc = s.scan(&lo, &hi, ts);
                // (Rows of column blocks left unmade: their columns decoded from the blocks, then
                // a third of the rows made and read, then the rest.)
                let mut b = batch::RowBatch::default();
                let mut lazy = batch::LazyRows::default();
                let mut cb = cols::ColBatch::default();
                let missing = vec![Value::Null; types.len()];
                let need = [true, true, false, true, true, true, true, true];
                loop {
                    b.clear();
                    lazy.clear();
                    sc.fill_batch_lazy(&mut b, 300, None, &mut lazy).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    lazy_seen |= !lazy.is_empty();
                    // (A batch with other rows among them has them made, as parscan's reader.)
                    if lazy.rows() != b.len() {
                        lazy.make_all(&mut b);
                    }
                    match lazy.is_empty() {
                        true => cols::decode_cols(&b, 0..b.len(), &need, &types, &missing, &mut cb).unwrap(),
                        false => cols::decode_cols_lazy(&lazy, 0..b.len(), &need, &types, &missing, &mut cb).unwrap(),
                    }
                    for i in 0..b.len() {
                        let vs: Vec<String> = cb.cols.iter().zip(&types).map(|(c, t)| c.as_ref().map_or("-".into(), |c| format!("{:?}", c.value(&cb, i, t).unwrap()))).collect();
                        out.push(format!("c {}", vs.join(",")));
                    }
                    lazy.make(&mut b, 1, &|i| i % 3 == 1);
                    for i in (1..b.len()).step_by(3) {
                        out.push(format!("t {:?}", b.get(i)));
                    }
                    lazy.make_all(&mut b);
                    for i in 0..b.len() {
                        let (k, v) = b.get(i);
                        out.push(format!("b {k:?} {v:?} {:?}", b.value_bytes(i)));
                    }
                }
                // (Rows made of some columns alone, `Scan::read_cols`: those read as whole rows'
                // do; the others NULL in a column block's rows.)
                let mask: Arc<[bool]> = Arc::from(vec![true, false, true, false, false, true, false, true]);
                let mut sc = s.scan(&lo, &hi, ts);
                sc.read_cols(Some(mask.clone()));
                loop {
                    b.clear();
                    sc.fill_batch(&mut b, 300).unwrap();
                    if b.is_empty() {
                        break;
                    }
                    cols::decode_cols(&b, 0..b.len(), &[true; 8], &types, &missing, &mut cb).unwrap();
                    for i in 0..b.len() {
                        let vs: Vec<String> = (0..8).filter(|&c| mask[c]).map(|c| format!("{:?}", cb.cols[c].as_ref().unwrap().value(&cb, i, &types[c]).unwrap())).collect();
                        out.push(format!("k {}", vs.join(",")));
                        masked_nulls |= cb.cols[3].as_ref().unwrap().value(&cb, i, &types[3]).unwrap().is_null();
                    }
                }
                for r in s.scan(&lo, &hi, ts) {
                    out.push(format!("s {:?}", r.unwrap()));
                }
                for r in s.scan_rev(&lo, &hi, ts) {
                    out.push(format!("r {:?}", r.unwrap()));
                }
                for i in (0..n + 3).step_by(17) {
                    out.push(format!("g {:?}", s.get(&key(i), ts).unwrap()));
                }
                // (Sorted multi-gets: in a column block's key column, keys there and not (deleted,
                // past the end), and keys of another length, which it doesn't hold.)
                let mut keys: Vec<Vec<u8>> = (0..n + 3).step_by(5).map(key).collect();
                keys.extend((0..n).step_by(7).map(|i| {
                    let mut k = key(i);
                    k.push(0);
                    k
                }));
                keys.sort();
                keys.dedup();
                let mut pr = s.point_reader(ts, false);
                out.push(format!("m {:?}", pr.get_sorted(&keys, true).unwrap()));
                for i in (0..n).step_by(97) {
                    let mut got = Vec::new();
                    let f = s.first_to(&mut pr, &key(i), &key(i + 40), &mut |v| got.extend_from_slice(v)).unwrap();
                    out.push(format!("f {} {got:?}", matches!(f, point::First::Row(..))));
                }
                if phase == 0 {
                    // Compacted (the column blocks and the newer rows merged), read again.
                    s.compact().unwrap();
                }
            }
            let m: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join("MANIFEST")).unwrap()).unwrap();
            assert_eq!(m["format"], STORE_FORMAT);
            assert!(s.view().l1.iter().any(|f| f.format() == if on { sst::FORMAT_COLS } else { sst::FORMAT_DICT }));
            assert_eq!(s.view().l1.iter().any(|f| f.meta.cols), on);
            assert_eq!(s.view().l1.iter().any(|f| (0..f.block_count()).any(|b| f.block(b).unwrap().has_keys())), on, "key columns");
            assert_eq!(lazy_seen, on, "rows left unmade");
            assert_eq!(masked_nulls, on, "columns left out of rows made");
            seen.push(out);
        }
        assert_eq!(seen[0].len(), seen[1].len());
        for (a, b) in seen[0].iter().zip(&seen[1]) {
            assert_eq!(a, b);
        }
    }
}
