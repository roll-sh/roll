//! A nested loop's inner index scans run in a parallel scan's workers (PostgreSQL's
//! parallel nested loop: the outer side is a partial path, each worker scans the inner
//! index for its own outer rows): a pipeline stage (`pipe::Stage::Lookup`) that, for each
//! outer row, reads the index entries equal to the row's parameters and fetches their rows
//! at the statement's snapshot, from the store directly (the transaction has written
//! nothing: `Txn::store_reader`). The rows, their order and the join's output are the
//! serial nested loop's; a row whose parameters, filter or join condition a kernel leaves
//! to `eval` goes to the executor's thread, where the nested loop runs it itself.
//!
//! Only for scans with nothing done on the executor's thread per row: plain btree index
//! scans by equality, no locks, samples or system columns, not under EXPLAIN ANALYZE or
//! predicate locking, of a table whose heap and index models (`sizing`) a fetch can't
//! change (not modelled, or every page all-visible); the scans' statistics are counted on
//! the executor's thread as the stage ends (`flush`).

use crate::storage::point::Found;
use super::Row;
use super::kernel::{K, StoredCmps, compile};
use super::parscan::Decode;
use super::pipe::{Joined, Norm, Probe, Stage, norm, truncate_row};
use crate::sql::expr::Expr;
use crate::sql::plan::{Access, JoinKind, Plan, ScanPlan};
use crate::storage::Store;
use crate::storage::keys::{KeyColl, encode_index_value, index_prefix, prefix_end};
use crate::types::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Nested loops whose inner scans ran in a parallel scan's workers (tests check they did).
static STARTED: AtomicU64 = AtomicU64::new(0);

/// How many nested loops have run their inner scans in the workers.
pub fn started() -> u64 {
    STARTED.load(Ordering::Relaxed)
}

/// A nested loop's inner scans went into a pipeline.
pub fn note_started() {
    STARTED.fetch_add(1, Ordering::Relaxed);
}

/// Serial nested loops whose inner scans ran a batch of outer rows at a time
/// (`NestLoopNode::ahead`; tests check they did).
static SERIAL: AtomicU64 = AtomicU64::new(0);

/// How many serial nested loops have read their inner scans in batches.
pub fn serial_started() -> u64 {
    SERIAL.load(Ordering::Relaxed)
}

/// A serial nested loop reads its inner scans in batches.
pub fn note_serial() {
    SERIAL.fetch_add(1, Ordering::Relaxed);
}

/// Fetched rows not made because the hash join after their lookup had no candidate for them
/// (`Lookup::take_ahead`; tests check it ran).
static TURNED_AWAY: AtomicU64 = AtomicU64::new(0);

/// How many fetched rows the probe after their lookup turned away before they were made.
pub fn turned_away() -> u64 {
    TURNED_AWAY.load(Ordering::Relaxed)
}

/// Keys a worker keeps the rows of (a small table's: `Lookup::cache`).
const CACHE_KEYS: usize = 1 << 16;

/// A kept table's rows in `LookupScratch::cache_cols`.
#[derive(Clone)]
struct ColRows(std::rc::Rc<Vec<Value>>);

/// A worker's scans of one stage: the scans made and rows fetched since its counts were
/// last taken, and the rows of the keys it looked up (a small table's), read at the same
/// snapshot (a cache only saves reading them again: the counts are the scans').
#[derive(Default)]
pub struct LookupScratch {
    /// A kept table's rows by index key (`Lookup::cache`).
    cache: super::fasthash::HashMap<Vec<u8>, std::rc::Rc<Vec<Value>>>,
    /// `cache` in a store writing column blocks (`Lookup::rows_cols`): a map of its own type, so
    /// format 4's map code keeps its one caller (inlined there).
    cache_cols: super::fasthash::HashMap<Vec<u8>, ColRows>,
    loops: u64,
    fetched: u64,
    /// The worker's reader of the rows' keys, kept from lookup to lookup: the blocks the
    /// last one read stay at hand for the next (an outer side in key order reads its inner
    /// rows' blocks once).
    reader: Option<crate::storage::point::PointReader>,
    /// The index entries' row keys of a lookup, reused.
    dkeys: Vec<Vec<u8>>,
    /// The scan of the last lookup's entries (a key not unique), sought to the next one's
    /// (`Scan::reseek`): its sources aren't made again, and a lookup landing in the block
    /// the last one read reads on in it.
    entries: Option<crate::storage::Scan>,
    /// `Lookup::batch`'s buffers.
    batch: BatchBufs,
    /// A lookup's index key and the end of its range (`rows`), reused.
    start: Vec<u8>,
    end: Vec<u8>,
    /// The worker's reader of entry ranges the last level alone holds (`entry_spans_to`).
    walk: Option<crate::storage::walk::EntryWalk>,
    /// `Lookup::ahead` of the stage after this one, made at the worker's first batch (the
    /// outer None: not yet).
    ahead: Option<Option<Ahead>>,
    /// The index entries a batch may read (`bound`; 0: any number).
    max: usize,
}

impl LookupScratch {
    /// `Lookup::batch` reads at most about `entries` index entries from now on: a batch with
    /// more gives every outer row back (`Got::Left`), no row fetched and nothing counted. For
    /// a caller that must not hold a key's every row at once, as a scan reading its rows a
    /// few at a time doesn't (a serial nested loop, `NestLoopNode::ahead`; a parallel scan's
    /// worker holds what its chunk's outer rows find).
    pub fn bound(&mut self, entries: usize) {
        self.max = entries;
    }

    /// The rows fetched since the counts were last taken (`Lookup::take_counts`).
    pub fn fetched(&self) -> u64 {
        self.fetched
    }

    /// Can the serial join count one scan per outer row and one fetch per
    /// match? NULL probes skip a scan and a filter can discard fetched rows.
    pub(super) fn counts_match(&self, probes: usize, matches: usize) -> bool {
        self.loops == probes as u64 && self.fetched == matches as u64
    }

    /// `max` as a count no batch reaches when there is none.
    #[inline]
    fn cap(&self) -> usize {
        if self.max == 0 { usize::MAX } else { self.max }
    }
}

/// What a lookup stage followed by a hash join's probe reads of a fetched row before making
/// it (`Lookup::take_ahead`): the probe's keys, each a column of the outer row or of the
/// stored inner row (its place in the key, how it is normalised), and a worker's count of how
/// often that turned a row away.
struct Ahead {
    outer: Box<[(usize, usize, Norm)]>,
    /// The stored row's key columns, ascending.
    inner: Box<[(usize, usize, Norm)]>,
    /// The stored columns walked: up to the last key column.
    upto: usize,
    /// The key is looked up before the inner scan's stored comparisons run (they are the
    /// whole filter and raise no error, `StoredCmps::exact`: a row the probe turns away
    /// needn't be compared; TPC-H q07's lineitem rows, 92% turned away by l_suppkey before
    /// l_shipdate, eight columns on, is read). False: the comparisons first, as the scan's
    /// filter runs before the join.
    first: bool,
    /// The key, reused.
    key: Vec<Value>,
    /// Rows whose key was looked up and those without a candidate, since the window began
    /// (`AHEAD_WINDOW`), and whether the worker has given it up.
    tried: u32,
    won: u32,
    off: bool,
    /// Rows turned away since the worker's counts were last taken (`TURNED_AWAY`).
    turned: u64,
}

/// Fetched rows a worker reads ahead before it counts: under a quarter of them turned away,
/// it stops (a row not turned away has read its key twice).
const AHEAD_WINDOW: u32 = 1024;

/// A batch's outer row, as `Lookup::batch` found it: left to the executor's thread, or its
/// inner rows (a range of the batch's values: `Lookup::width` a row).
#[derive(Clone, Copy)]
pub enum Got {
    Left,
    Rows(u32, u32),
}

/// `Lookup::batch`'s buffers, kept from batch to batch.
#[derive(Default)]
struct BatchBufs {
    /// The outer rows' index keys, end to end (`Want::key`: spans).
    starts: Vec<u8>,
    wants: Vec<Want>,
    /// The outer rows to read, by key.
    order: Vec<u32>,
    /// The entries' row keys, end to end (`espans`: spans; `Want::ents`: a range of them).
    ekeys: Vec<u8>,
    espans: Vec<(u32, u32)>,
    /// The batch's distinct row keys (spans of `ekeys`), ascending: the multi-get's.
    sorted: Vec<(u32, u32)>,
    /// Per entry (of `espans`), its row key's place in `sorted`.
    slot: Vec<u32>,
    /// The keys a sort orders, as words (`span_words`).
    words: Vec<(u128, u128)>,
    /// The same keys as numbers, each with its place (`packed_sort`).
    packs: Vec<u64>,
}

/// Each span's (of `bytes`) first and last 16 bytes as numbers, big-endian, into `words` at its
/// place (of `n`), when the spans all have one length of 16 to 32 bytes: then two of them order
/// as their words do (past equal first words, the last ones order the bytes after). False:
/// their lengths differ or are out of that range. (A sort of a batch's keys compared them by a
/// call to memcmp each time: about 4% of TPC-H q07's and q09's instructions.)
fn span_words(bytes: &[u8], n: usize, spans: impl Iterator<Item = (usize, (u32, u32))>, words: &mut Vec<(u128, u128)>) -> bool {
    words.clear();
    words.resize(n, (0, 0));
    let mut len = 0;
    for (i, (a, b)) in spans {
        let s = &bytes[a as usize..b as usize];
        if !(16..=32).contains(&s.len()) || (len != 0 && len != s.len()) {
            return false;
        }
        len = s.len();
        let w = |j: usize| u128::from_be_bytes(s[j..j + 16].try_into().unwrap());
        words[i] = (w(0), w(len - 16));
    }
    true
}

/// `span_words` for `Lookup::batch_cols` (a copy: a second caller cost its inlining in `batch`).
fn span_words_c(bytes: &[u8], n: usize, spans: impl Iterator<Item = (usize, (u32, u32))>, words: &mut Vec<(u128, u128)>) -> bool {
    words.clear();
    words.resize(n, (0, 0));
    let mut len = 0;
    for (i, (a, b)) in spans {
        let s = &bytes[a as usize..b as usize];
        if !(16..=32).contains(&s.len()) || (len != 0 && len != s.len()) {
            return false;
        }
        len = s.len();
        let w = |j: usize| u128::from_be_bytes(s[j..j + 16].try_into().unwrap());
        words[i] = (w(0), w(len - 16));
    }
    true
}

/// The fewest keys `packed_sort` packs: a sort of fewer is an insertion sort, cheaper than the
/// passes packing them takes (TPC-H q20's batches of a few row keys, +0.49% packed).
const PACK_MIN: usize = 32;

/// `order` (ascending places of `words`, `span_words` of keys `len` bytes long) sorted by its
/// places' words, when the keys differ only in bytes the bits left by a place hold: each place
/// as one number of those bytes and the place, the numbers sorted (equal keys keep `order`'s
/// order). False: fewer than `PACK_MIN` keys, or the bytes that differ are too many or not in
/// one word; `order` untouched.
/// (The sort by words compared two pairs of words through `words` each time: 5% of TPC-H
/// q05's instructions with PostgreSQL's parallel tree, sorting a batch's row keys.)
#[inline(never)]
fn packed_sort(words: &[(u128, u128)], len: usize, order: &mut [u32], packs: &mut Vec<u64>) -> bool {
    if order.len() < PACK_MIN {
        return false;
    }
    // (Keys already in order, as a run of row keys often is, are left as they are, found by
    // a pass that does nothing else and stops at the first key out of order: TPC-H q03's
    // batches of lineitem's orders are all in order, and a pass that also gathered the
    // bytes that differ took 12 instructions a key where a sort's own check takes 7.)
    let mut prev = words[order[0] as usize];
    if order[1..].iter().all(|&i| {
        let w = words[i as usize];
        let up = prev <= w;
        prev = w;
        up
    }) {
        return true;
    }
    // (A place's bits: places are below `words.len()`, at least `PACK_MIN`.)
    let ib = u32::BITS - (words.len() as u32 - 1).leading_zeros();
    // Where the bytes that differ (`d0`, `d1`: the first word holds bytes 0..16, the last
    // len-16..len) are, when the bits left by a place hold them: (in the last word, its bytes
    // past them, their count).
    let place = |d0: u128, d1: u128| {
        let bytes = |d: u128, at: usize| (d != 0).then(|| (at + d.leading_zeros() as usize / 8, at + 15 - d.trailing_zeros() as usize / 8));
        let (lo, hi) = match (bytes(d0, 0), bytes(d1, len - 16)) {
            (None, None) => (0, 0),
            (Some(r), None) | (None, Some(r)) => r,
            (Some(a), Some(b)) => (a.0.min(b.0), a.1.max(b.1)),
        };
        let wb = hi - lo + 1;
        if wb * 8 + ib as usize > 64 {
            None
        } else if hi < 16 {
            Some((false, 15 - hi, wb))
        } else if lo >= len - 16 {
            Some((true, len - 1 - hi, wb))
        } else {
            None
        }
    };
    // (Checked every 8 keys: a batch whose keys differ in too many bytes is left to the sort
    // by words after a few, not after a pass over all of them, as an index-only join of
    // lineitem to partsupp's two-column key is: +0.25% of it gathered whole.)
    let (a0, a1) = words[order[0] as usize];
    let (mut d0, mut d1) = (0u128, 0u128);
    for (j, &i) in order.iter().enumerate() {
        let (x, y) = words[i as usize];
        d0 |= x ^ a0;
        d1 |= y ^ a1;
        if j % 8 == 7 && place(d0, d1).is_none() {
            return false;
        }
    }
    let Some((second, past, wb)) = place(d0, d1) else { return false };
    let mask = (1u128 << (wb * 8)) - 1;
    packs.clear();
    packs.extend(order.iter().map(|&i| {
        let (x, y) = words[i as usize];
        let w = if second { y } else { x };
        ((((w >> (past * 8)) & mask) as u64) << ib) | i as u64
    }));
    packs.sort_unstable();
    let pm = (1u64 << ib) - 1;
    for (o, &p) in order.iter_mut().zip(packs.iter()) {
        *o = (p & pm) as u32;
    }
    true
}

/// One outer row of a batch: its index key, how it is read, and its entries.
#[derive(Clone, Copy)]
struct Want {
    key: (u32, u32),
    how: How,
    ents: (u32, u32),
    /// A unique index's probed entry: its row's visibility not checked yet (the multi-get
    /// checks it).
    probed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    /// A kernel left a key to `eval`.
    Left,
    /// A NULL key: nothing found.
    Null,
    /// Its entries, then their rows with the batch's.
    Batch,
    /// On its own (`rows`): one the batch couldn't read or decide.
    Alone,
}

/// `Lookup::first_row_scanned`'s walk of a key's entries: going on, an outer row left to the
/// executor's thread (the rest of its rows counted), or a read or a row that failed.
#[derive(Clone, Copy, PartialEq)]
enum Walked {
    On,
    Left,
    Failed,
}

/// What `Lookup::add` did with a stored row.
enum Add {
    /// Appended: it passed.
    Kept,
    /// Turned away by the filter or the join condition.
    Out,
    /// A kernel left something to `eval`.
    Left,
    /// It didn't decode.
    Bad,
}

/// The stored values for both a lookup's filter and its decoder. When
/// values_at finds the header end within ten bytes of varints, none can
/// overflow get_varint. Leave longer headers, external values and rows
/// without a header to the regular reader.
#[inline]
fn lookup_data(bytes: &[u8]) -> crate::error::Result<&[u8]> {
    if let Some(at) = crate::storage::cols::values_at(&bytes[..bytes.len().min(11)]) {
        return Ok(&bytes[at..]);
    }
    super::scan::row_data(bytes)
}

/// One nested loop's inner index scans.
pub struct Lookup {
    store: Arc<Store>,
    ts: u64,
    /// The index's key prefix.
    prefix: Vec<u8>,
    /// Per equality column: its value over the outer row, how it is encoded (DESC, NULLS
    /// FIRST, its key collation), and the char(n) width a bpchar value is padded to.
    keys: Vec<(K, bool, bool, Option<KeyColl>, Option<usize>)>,
    decode: Decode,
    /// The inner rows' width (the table's columns), and the columns decoded: up to `last`,
    /// those `need` marks (`decode`'s).
    width: usize,
    last: usize,
    /// The inner scan's filter's first comparisons over the stored values (`StoredCmps`:
    /// with constants, the row's other columns and the outer row's): a row they turn away
    /// isn't decoded; one they pass skips `filter` when they are the whole of it (true).
    stored: Option<(StoredCmps, bool)>,
    /// The inner scan's filter and the join condition, over the joined row's two sides.
    filter: Option<K>,
    cond: Option<K>,
    pub kind: JoinKind,
    pub nright: usize,
    /// Last lookup of a join chain delivering owned rows to a scan batch.
    pub(super) row_batch: bool,
    /// The joined rows' columns anything reads (None: all).
    pub keep: Option<Box<[bool]>>,
    /// Scans made and rows fetched, for the statistics (`flush`).
    loops: AtomicU64,
    fetched: AtomicU64,
    index: u32,
    table: u32,
    /// The inner scan is index-only: its entries past the model are no heap fetches while
    /// the table's visibility map since a VACUUM has every page (`flush`).
    index_only: bool,
    /// A bitmap heap scan's runs (`scanned_index`), in TID order.
    bitmap: bool,
    /// Equal keys of a modelled, nonunique btree need the heap's TID order.
    order: Option<Arc<crate::txn::Database>>,
    /// A prefix lookup on a modelled index with distinct entries.
    pub(super) distinct_prefix: bool,
    /// Keep a modelled unique index's single row per key.
    cache: bool,
    /// A unique index's every key column equated: its one visible entry read without a
    /// merging scan (`Store::first_with`), as the serial point path reads it.
    pub(super) unique: bool,
    /// The stored columns it reads: those decoded and those `stored` compares (None: all).
    /// A row of a column block (storage format 5) is made of these alone, the others NULL
    /// (`PointReader::get_sorted_cols`).
    reads: Option<Arc<[bool]>>,
    /// Its store writes column blocks (storage format 5): its rows are decoded from their
    /// blocks' columns (`rows_cols`, `batch_cols`). With comparisons over stored values
    /// (`stored`), the columns they read: a block's row is compared over those alone
    /// (`add_found`).
    cols: Option<Arc<[bool]>>,
    /// Where `cols` is: `stored` over a row of the columns it compares alone, and those
    /// (`StoredCmps::compact`, `ColDir::cmp_cols_into`).
    compact: Option<(StoredCmps, Vec<usize>)>,
    /// The outer rows' width.
    nleft: usize,
}

/// `e` with the nested loop's parameters (`Outer(1, k)`: `params[k]`, over the outer
/// row) in place and its own columns after the outer row's `nleft` (None: it reads
/// something else, or columns when `cols` is false).
fn bind(e: &Expr, params: &[Expr], nleft: usize, cols: bool) -> Option<Expr> {
    let mut ok = true;
    let out = e
        .clone()
        .transform(&mut |x| {
            Ok(match x {
                Expr::Col(i, t) if cols => Expr::Col(i + nleft, t),
                Expr::Col(i, t) => {
                    ok = false;
                    Expr::Col(i, t)
                }
                Expr::Outer(1, k, t) => match Expr::passed(params, k, &t) {
                    Some(p) => p,
                    None => {
                        ok = false;
                        Expr::Outer(1, k, t)
                    }
                },
                Expr::Outer(l, k, t) => {
                    ok = false;
                    Expr::Outer(l, k, t)
                }
                x => x,
            })
        })
        .ok()?;
    ok.then_some(out)
}

impl Lookup {
    /// The stage for a nested loop of `kind` over `right` with parameters `params`, its
    /// condition `cond` (over the joined row), when its inner side can run in the workers.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        kind: JoinKind,
        right: &Plan,
        params: &[Expr],
        cond: Option<&Expr>,
        nleft: usize,
        nright: usize,
        keep: Option<Box<[bool]>>,
        whole: bool,
        ctx: &super::ExecCtx,
    ) -> super::Result<Option<Lookup>> {
        let Plan::Scan(s) = right else { return Ok(None) };
        let Some(snap) = ctx.snapshot() else { return Ok(None) };
        if !matches!(kind, JoinKind::Inner | JoinKind::Left | JoinKind::Semi | JoinKind::Anti)
            || params.is_empty()
            || !plain_index_scan(s, ctx)
        {
            return Ok(None);
        }
        let Some((ix, b)) = scanned_index(s) else { return Ok(None) };
        let bitmap = matches!(s.access, Access::Bitmap(..));
        let mut keys = Vec::with_capacity(b.eq.len());
        for (i, e) in b.eq.iter().enumerate() {
            let Some(k) = bind(e, params, nleft, false).as_ref().and_then(compile) else {
                return Ok(None);
            };
            let c = &ix.columns[i];
            keys.push((k, c.desc, c.nulls_first, b.coll(i).cloned(), b.pad(i)));
        }
        let joined = |e: Option<&Expr>, shift: bool| -> Option<Option<K>> {
            match e {
                None => Some(None),
                Some(e) => {
                    let e = if shift { bind(e, params, nleft, true)? } else { e.clone() };
                    compile(&e).map(Some)
                }
            }
        };
        let (Some(filter), Some(cond_k)) = (joined(s.filter.as_ref(), true), joined(cond, false)) else {
            return Ok(None);
        };
        let Some((store, ts)) = ctx.txn.borrow().store_reader(&snap) else {
            return Ok(None);
        };
        let width = s.table.columns.len();
        if width == 0 {
            return Ok(None);
        }
        // (The filter's first conjuncts over the stored inner row: comparisons of its columns
        // with constants, with each other and with the outer row's columns (an inner scan's
        // filter holds the join's equalities over the outer row too, `^1#k`). Only the first
        // ones: a row they turn away is one whose filter stops there, as ExecQual stops at its
        // first false qual, before a later one that may raise an error.)
        let stored = s.filter.as_ref().and_then(|f| {
            let parts: Vec<&Expr> = match f {
                Expr::And(a) => a.iter().collect(),
                e => vec![e],
            };
            let ks: Vec<K> = parts.iter().map_while(|e| bind(e, params, nleft, true).as_ref().and_then(compile)).collect();
            let ks: Vec<&K> = ks.iter().collect();
            StoredCmps::of_joined(&ks, nleft).map(|(c, n)| (c, n == parts.len()))
        });
        let modelled = super::sizing::heap_modelled_or_kept(&s.table, ctx);
        // A prefix can have several matches even in a unique index. When
        // every complete key is distinct, the remaining columns already put
        // the matches in index order. Otherwise only a full equality is one
        // run of ties that can be put in TID order.
        // A bitmap's rows are one run in TID order, whatever its key.
        let many = modelled && (bitmap || !(ix.unique && b.eq.len() == ix.columns.len()));
        if bitmap && (!many || !matches!(kind, JoinKind::Inner | JoinKind::Left)) {
            return Ok(None);
        }
        if !super::sizing::fetches_change_nothing(s.table.oid, &ctx.sess.db, many) {
            return Ok(None);
        }
        let distinct_prefix = many && !bitmap && b.eq.len() < ix.columns.len();
        // Semi and anti probes stop inside the run. Only a distinct
        // prefix is already in scan order without collecting the ties.
        if many && (!whole || (!distinct_prefix && matches!(kind, JoinKind::Semi | JoinKind::Anti))
            || b.skip.is_some() || ix.predicate.is_some()
            || !matches!(s.access, Access::Index { only: false, .. } | Access::Bitmap(..))
            || store.colblocks() || super::sizing::tracked(s.table.oid)
            || !super::sizing::heap_unprunable(&s.table, ctx)
            || (distinct_prefix && (!super::scan::distinct_entries(s)
                || b.colls.iter().any(Option::is_some)
                || s.table.columns.iter().any(|c| c.virtual_gen))))
        {
            return Ok(None);
        }
        // The inner columns read: the joined row's, the filter's and the condition's.
        let need = (|| {
            let mut n = super::need::slice(keep.as_deref(), nleft, nright)?;
            if let Some(f) = &s.filter
                && !super::need::mark(f, &mut n)
            {
                return None;
            }
            if let Some(c) = cond {
                let mut all = vec![false; nleft];
                if !super::need::mark(c, &mut all) {
                    return None;
                }
                for (i, b) in all.into_iter().enumerate().skip(nleft) {
                    if b && i - nleft < n.len() {
                        n[i - nleft] = true;
                    }
                }
            }
            n.resize(s.table.columns.len(), false);
            Some(Arc::from(n))
        })();
        let last = need.as_deref().map_or(width, |n: &[bool]| n.iter().rposition(|&x| x).map_or(0, |i| i + 1));
        let reads = need.as_deref().and_then(|n| {
            let mut r = n.to_vec();
            match &stored {
                Some((c, _)) => c.mark_cols(&mut r).then(|| Arc::from(r)),
                None => Some(Arc::from(r)),
            }
        });
        let cols = match &stored {
            Some((c, _)) => {
                let mut m = vec![false; s.table.columns.len()];
                c.mark_cols(&mut m);
                Some(Arc::from(m))
            }
            None => reads.clone(),
        }
        .filter(|_| store.colblocks());
        let compact = stored.as_ref().filter(|_| cols.is_some()).map(|(c, _)| c.compact());
        Ok(Some(Lookup {
            nleft,
            cols,
            compact,
            reads,
            store,
            ts,
            prefix: index_prefix(s.table.oid, ix.id),
            keys,
            width,
            last,
            stored,
            decode: Decode {
                need,
                late: None,
                missing: s.table.columns.iter().map(|c| c.missing.clone()).collect(),
                types: s.table.columns.iter().map(|c| c.ty.clone()).collect(),
                with_key: false,
                filter: None,
                filtered: false,
                spec: None,
                stages: Vec::new(),
                ios: None,
                extra: Vec::new(),
                drop: Vec::new(),
                raw: Vec::new(),
                need_raw: None,
                topk: None,
                toast: None,
                vplan: Default::default(),
                keyed: None,
                ahead: None,
                proj: None,
            },
            filter,
            cond: cond_k,
            kind,
            nright,
            row_batch: false,
            keep,
            loops: AtomicU64::new(0),
            fetched: AtomicU64::new(0),
            index: ix.oid,
            table: s.table.oid,
            index_only: matches!(s.access, Access::Index { only: true, .. }),
            bitmap,
            order: (many && !distinct_prefix).then(|| ctx.sess.db.clone()),
            distinct_prefix,
            cache: modelled && !many,
            unique: (ix.unique || ix.primary) && b.eq.len() == ix.columns.len(),
        }))
    }

    /// A bitmap batch may charge its outer fetches before this lookup
    /// runs. Leave fallible keys and quals to the demand-driven scan.
    pub(super) fn accepts_bitmap_batch(&self) -> bool {
        !self.bitmap && self.keys.iter().all(|(k, ..)| matches!(k, K::Col(_) | K::Const(_)))
            && self.cond.is_none()
            && (self.filter.is_none() || self.stored.as_ref().is_some_and(|(c, all)| *all && c.exact()))
    }

    /// A bitmap heap scan's: its runs are counted as they are read (`flush`), so for a reader
    /// of every row, an outer row at a time.
    pub(super) fn bitmap(&self) -> bool {
        self.bitmap
    }

    /// A modelled scan that can return many matches for one probe. Its serial
    /// caller counts them as consumed, even when a parent stops on an error.
    pub(super) fn tie_index(&self) -> Option<u32> {
        (self.order.is_some() || self.distinct_prefix).then_some(self.index)
    }

    /// The inner rows outer row `l` joins (its index entries' rows passing the scan's
    /// filter and the join condition), in the serial join's order, into `out` (`width`
    /// values a row). False: something is left to `eval` or failed (the row goes to the
    /// executor's thread, which runs it as the serial join does). `sc`: the worker's counts
    /// and cache.
    pub fn rows(&self, l: &[Value], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        // A semi or anti probe takes one entry at a time through
        // first_row_scanned, counting only through the first match.
        if self.tie_index().is_some() && self.batches() {
            return false;
        }
        if self.cols.is_some() {
            return self.rows_cols(l, out, sc);
        }
        let mut start = std::mem::take(&mut sc.start);
        start.clear();
        start.extend_from_slice(&self.prefix);
        let r = self.rows_under::<false>(l, &mut start, out, sc);
        sc.start = start;
        r
    }

    /// `rows` in a store writing column blocks: the rows read of the columns `cols` marks alone,
    /// through their blocks' key columns (`get`'s `C` instance).
    #[inline(never)]
    fn rows_cols(&self, l: &[Value], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        let mut start = std::mem::take(&mut sc.start);
        start.clear();
        start.extend_from_slice(&self.prefix);
        let r = self.rows_under::<true>(l, &mut start, out, sc);
        sc.start = start;
        r
    }

    /// `rows` with the index key `start` (the prefix) made in place.
    fn rows_under<const C: bool>(&self, l: &[Value], start: &mut Vec<u8>, out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        truncate_row(out, 0);
        for (k, desc, nulls_first, coll, pad) in &self.keys {
            let Some(v) = k.run(l) else { return false };
            if v.is_null() {
                // (An equality with NULL finds nothing, and no scan is counted: _bt_first
                // leaves before its count when the keys can't be satisfied, qual_ok, as the
                // scan node does. PostgreSQL 18.6 over 404 outer rows, one with a NULL key:
                // idx_scan 403, golden a360_nestloop_batches.)
                return true;
            }
            // (A bpchar probe of a char(n) key, padded as the key is stored.)
            let v = super::scan::padded(v, *pad);
            encode_index_value(start, &v, *desc, *nulls_first, coll.as_ref());
        }
        // (A semi or anti join's inner scan stops at its first match, as ExecNestLoop's
        // does: the rows after it aren't fetched.)
        let first = matches!(self.kind, JoinKind::Semi | JoinKind::Anti);
        if first && !self.cache {
            return if C { self.first_row_cols(l, start, out, sc) } else { self.first_row(l, start, out, sc) };
        }
        // (A store writing column blocks keeps its own memo, `cache_cols`: its instance of this
        // body calling format 4's map too took format 4's inlined copy of it, TPC-H q09 +0.12%.)
        let hit = if C { sc.cache_cols.get(start.as_slice()).map(|r| &r.0) } else { sc.cache.get(start.as_slice()) };
        let found = match hit {
            Some(rows) => rows.clone(),
            None => {
                let Some(rows) = (if C { self.fetch_cols(start, sc) } else { self.fetch(start, sc) }) else { return false };
                let rows = std::rc::Rc::new(rows);
                if self.cache {
                    if C {
                        if sc.cache_cols.len() >= CACHE_KEYS {
                            sc.cache_cols.clear();
                        }
                        sc.cache_cols.insert(start.clone(), ColRows(rows.clone()));
                    } else {
                        if sc.cache.len() >= CACHE_KEYS {
                            sc.cache.clear();
                        }
                        sc.cache.insert(start.clone(), rows.clone());
                    }
                }
                rows
            }
        };
        sc.loops += 1;
        let mut read = 0u64;
        for r in found.chunks_exact(self.width) {
            read += 1;
            let view = Joined::Pair { l, r: super::pipe::Inner::plain(r), keep: None };
            let mut pass = true;
            for k in [&self.filter, &self.cond].into_iter().flatten() {
                match k.passes(&view) {
                    Some(true) => {}
                    Some(false) => {
                        pass = false;
                        break;
                    }
                    None => {
                        sc.fetched += (found.len() / self.width) as u64;
                        return false;
                    }
                }
            }
            if pass {
                out.extend_from_slice(r);
                if first {
                    break;
                }
            }
        }
        sc.fetched += read;
        true
    }

    /// The row keys of the index entries under key `start`, in index order, into
    /// `sc.dkeys` (None: a read failed).
    fn entries(&self, start: &[u8], sc: &mut LookupScratch) -> Option<()> {
        entry_keys(&self.store, self.ts, self.unique, start, sc)
    }

    /// Row `d` at the snapshot, through the worker's reader (None inside: not visible).
    fn get(&self, d: &[u8], reader: &mut Option<crate::storage::point::PointReader>) -> Option<Option<bytes::Bytes>> {
        row_at(&self.store, self.ts, d, reader)
    }

    /// `decode_into` of row `row` of column block `blk` (`Found::Col`): the columns needed
    /// decoded from the block's columns (`ColDir::value`, then as a stored value), the others
    /// NULL, those added since the rows were stored their values. `buf`: scratch.
    fn decode_col_into(&self, blk: &crate::storage::sst::Block, row: u32, out: &mut Vec<Value>, buf: &mut Vec<u8>) -> crate::error::Result<()> {
        use super::pipe::put;
        let dir = blk.col_dir().expect("a column block");
        let d = &blk.data()[..];
        let base = out.len();
        super::pipe::nulls(out, self.width);
        let r = (|| {
            let row_out = &mut out[base..];
            let n = dir.ncols as usize;
            let need = self.decode.need.as_deref();
            for i in 0..self.last.min(n) {
                if need.is_none_or(|nd| nd[i]) {
                    put(row_out, i, dir.decoded(d, i, row as usize, buf)?);
                }
            }
            for i in n.min(self.width)..self.width {
                if let Some(v) = self.decode.missing[i].as_ref().filter(|_| need.is_none_or(|nd| nd[i])) {
                    put(row_out, i, v.clone());
                }
            }
            Ok(())
        })();
        if r.is_err() {
            truncate_row(out, base);
        }
        r
    }

    /// `decode_into` of a row `get_found_with` found.
    fn decode_found(&self, f: &Found, out: &mut Vec<Value>, buf: &mut Vec<u8>) -> crate::error::Result<()> {
        match f {
            Found::Bytes(b) => self.decode_into(b, out),
            Found::Col(blk, row) => self.decode_col_into(blk, *row, out, buf),
        }
    }

    /// `add` of a row `get_found_with` found: a column block's row decoded from its columns,
    /// then the filter and the join condition. With comparisons over stored values
    /// (`stored`, which pass most rows over before they're decoded) those first, over the
    /// values of the columns they compare alone (`ColDir::cmp_cols_into`); a row they leave to the
    /// kernel is made of the columns read (`reads`) and taken as `add` takes a stored row.
    fn add_found(&self, l: &[Value], f: &Found, out: &mut Vec<Value>, buf: &mut Vec<u8>) -> Add {
        let (blk, row) = match f {
            Found::Bytes(b) => return self.add(l, b, out),
            Found::Col(blk, row) => (blk, *row),
        };
        // (Over the stored values first, as `add`: the columns compared alone, from the block.)
        let mut checked = false;
        if let (Some((_, whole)), Some((c, cols))) = (&self.stored, &self.compact) {
            let dir = blk.col_dir().expect("a column block");
            buf.clear();
            dir.cmp_cols_into(&blk.data()[..], row as usize, cols, buf);
            match c.passes_with(buf, l) {
                Some(false) => return Add::Out,
                Some(true) => checked = *whole,
                // (Left to the kernel: the row made, then as `add` takes it.)
                None => {
                    buf.clear();
                    blk.row_into(row, self.reads.as_deref(), buf);
                    return self.add(l, buf, out);
                }
            }
        }
        let base = out.len();
        if self.decode_col_into(blk, row, out, buf).is_err() {
            return Add::Bad;
        }
        let view = Joined::Pair { l, r: super::pipe::Inner::plain(&out[base..]), keep: None };
        let mut got = Add::Kept;
        let filter = if checked { None } else { self.filter.as_ref() };
        for k in [filter, self.cond.as_ref()].into_iter().flatten() {
            match k.passes(&view) {
                Some(true) => {}
                Some(false) => {
                    got = Add::Out;
                    break;
                }
                None => {
                    got = Add::Left;
                    break;
                }
            }
        }
        if !matches!(got, Add::Kept) {
            truncate_row(out, base);
        }
        got
    }

    /// `fetch` in a store writing column blocks (`rows_cols`): rows of column blocks decoded
    /// from their columns.
    fn fetch_cols(&self, start: &[u8], sc: &mut LookupScratch) -> Option<Vec<Value>> {
        self.entries(start, sc)?;
        let dkeys = std::mem::take(&mut sc.dkeys);
        let out = (|| {
            let (mut rows, mut buf) = (Vec::new(), Vec::new());
            // (Fetched in key order; the rows then taken in the entries' order.)
            let mut sorted: Vec<&[u8]> = dkeys.iter().map(Vec::as_slice).collect();
            sorted.sort_unstable();
            sorted.dedup();
            let mut found: Vec<(&[u8], Found)> = Vec::with_capacity(sorted.len());
            for k in sorted {
                if let Some(f) = row_found(&self.store, self.ts, k, &mut sc.reader)? {
                    found.push((k, f));
                }
            }
            rows.reserve(dkeys.len() * self.width);
            for d in &dkeys {
                if let Ok(i) = found.binary_search_by(|(k, _)| (*k).cmp(d.as_slice())) {
                    self.decode_found(&found[i].1, &mut rows, &mut buf).ok()?;
                }
            }
            Some(rows)
        })();
        sc.dkeys = dkeys;
        out
    }

    /// `first_row` in a store writing column blocks (`rows_cols`).
    fn first_row_cols(&self, l: &[Value], start: &[u8], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        if !self.unique {
            return self.first_row_scanned_cols(l, start, out, sc);
        }
        if self.entries(start, sc).is_none() {
            return false;
        }
        let dkeys = std::mem::take(&mut sc.dkeys);
        let mut buf = Vec::new();
        let r = (|| {
            let mut read = 0u64;
            for (n, d) in dkeys.iter().enumerate() {
                let Some(f) = row_found(&self.store, self.ts, d, &mut sc.reader)? else { continue };
                match self.add_found(l, &f, out, &mut buf) {
                    Add::Kept => {
                        read += 1;
                        break;
                    }
                    Add::Out => read += 1,
                    Add::Bad => return None,
                    Add::Left => {
                        read += 1;
                        for d in &dkeys[n + 1..] {
                            if let Some(Some(_)) = row_found(&self.store, self.ts, d, &mut sc.reader) {
                                read += 1;
                            }
                        }
                        sc.fetched += read;
                        return Some(false);
                    }
                }
            }
            sc.fetched += read;
            Some(true)
        })();
        sc.dkeys = dkeys;
        match r {
            Some(done) => {
                sc.loops += 1;
                done
            }
            None => false,
        }
    }

    /// `first_row_scanned` in a store writing column blocks (`rows_cols`).
    fn first_row_scanned_cols(&self, l: &[Value], start: &[u8], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        let LookupScratch { reader, entries, end, fetched, loops, walk, .. } = sc;
        prefix_end_into(start, end);
        // (The entries where the last level alone holds them, `EntryWalk`, as
        // `first_row_scanned` reads them.)
        let (mut read, mut how, mut buf) = (0u64, Walked::On, Vec::new());
        let walked = walk.get_or_insert_with(|| self.store.entry_walk(self.ts)).range(start, end, &mut |d| {
            let Some(f) = row_found(&self.store, self.ts, d, reader) else {
                how = Walked::Failed;
                return false;
            };
            let Some(f) = f else { return true };
            read += 1;
            if how == Walked::Left {
                return true;
            }
            match self.add_found(l, &f, out, &mut buf) {
                Add::Kept => return false,
                Add::Out => {}
                Add::Bad => how = Walked::Failed,
                Add::Left => how = Walked::Left,
            }
            how != Walked::Failed
        });
        match (walked, how) {
            (Ok(false), _) => {}
            (Err(_), _) | (_, Walked::Failed) => return false,
            (Ok(true), how) => {
                *fetched += read;
                *loops += 1;
                return how == Walked::On;
            }
        }
        if !entries.as_mut().is_some_and(|s| s.reseek(start, end, self.ts)) {
            *entries = Some(self.store.scan(start, end, self.ts));
        }
        let it = entries.as_mut().expect("made above");
        let (mut read, mut buf) = (0u64, Vec::new());
        while let Some(e) = it.next_value(|d| row_found(&self.store, self.ts, d, reader)) {
            let Ok(Some(f)) = e else { return false };
            let Some(f) = f else { continue };
            match self.add_found(l, &f, out, &mut buf) {
                Add::Kept => {
                    read += 1;
                    break;
                }
                Add::Out => read += 1,
                Add::Bad => return false,
                Add::Left => {
                    read += 1;
                    while let Some(e) = it.next_value(|d| row_found(&self.store, self.ts, d, reader)) {
                        match e {
                            Ok(Some(Some(_))) => read += 1,
                            Ok(Some(None)) => {}
                            _ => return false,
                        }
                    }
                    *fetched += read;
                    *loops += 1;
                    return false;
                }
            }
        }
        *fetched += read;
        *loops += 1;
        true
    }

    /// Stored row `bytes` appended to `out` as `Decode::row` makes it: the table's columns,
    /// those not needed NULL (Err: it didn't decode; nothing appended).
    fn decode_into(&self, bytes: &[u8], out: &mut Vec<Value>) -> crate::error::Result<()> {
        self.decode_data(lookup_data(bytes)?, out)
    }

    fn decode_data(&self, data: &[u8], out: &mut Vec<Value>) -> crate::error::Result<()> {
        Self::append_values(data, self.last, self.decode.need.as_deref(), &self.decode.missing, out)
    }

    fn append_values(data: &[u8], last: usize, need: Option<&[bool]>, missing: &[Option<Value>], out: &mut Vec<Value>) -> crate::error::Result<()> {
        use super::pipe::put;
        use crate::storage::cols::{decode_value_fast, skip};
        let base = out.len();
        // (The row's values NULL, then those decoded put in their places: no push a value.)
        super::pipe::nulls(out, missing.len());
        let r = (|| {
            let row = &mut out[base..];
            let mut pos = 0;
            let n = crate::storage::sst::get_varint(data, &mut pos)? as usize;
            let walk = last.min(n);
            match need {
                Some(need) => {
                    for (i, &want) in need[..walk].iter().enumerate() {
                        if want {
                            put(row, i, decode_value_fast(data, &mut pos)?);
                        } else {
                            skip(data, &mut pos)?;
                        }
                    }
                }
                None => {
                    for i in 0..walk {
                        put(row, i, decode_value_fast(data, &mut pos)?);
                    }
                }
            }
            // (The columns past the walk NULL; one added since the row was stored, and
            // needed, its value.)
            for (i, default) in missing.iter().enumerate().skip(n) {
                if let Some(v) = default.as_ref().filter(|_| need.is_none_or(|nd| nd[i])) {
                    put(row, i, v.clone());
                }
            }
            Ok(())
        })();
        if r.is_err() {
            truncate_row(out, base);
        }
        r
    }

    /// Stored row `bytes` appended to `out` when it passes the inner scan's
    /// filter and the join condition with outer row `l`: over the stored values first
    /// (`stored`: a row turned away there isn't decoded; a row stored without a header too,
    /// as a bulk load writes them), else over the row.
    fn add(&self, l: &[Value], bytes: &[u8], out: &mut Vec<Value>) -> Add {
        let Ok(data) = lookup_data(bytes) else { return Add::Bad };
        let mut checked = false;
        if let Some((c, whole)) = &self.stored
            && !crate::storage::toast::has_external(bytes)
            && let Some(pass) = c.passes_with(data, l)
        {
            if !pass {
                return Add::Out;
            }
            checked = *whole;
        }
        let base = out.len();
        if self.decode_data(data, out).is_err() {
            return Add::Bad;
        }
        let got = {
            let view = Joined::Pair { l, r: super::pipe::Inner::plain(&out[base..]), keep: None };
            let filter = if checked { None } else { self.filter.as_ref() };
            let mut got = Add::Kept;
            for k in [filter, self.cond.as_ref()].into_iter().flatten() {
                match k.passes(&view) {
                    Some(true) => {}
                    Some(false) => {
                        got = Add::Out;
                        break;
                    }
                    None => {
                        got = Add::Left;
                        break;
                    }
                }
            }
            got
        };
        if !matches!(got, Add::Kept) {
            truncate_row(out, base);
        }
        got
    }

    /// The rows of the index entries under key `start`, in index order, `width` values a
    /// row (None: a read failed, or a row didn't decode).
    fn fetch(&self, start: &[u8], sc: &mut LookupScratch) -> Option<Vec<Value>> {
        self.entries(start, sc)?;
        let dkeys = std::mem::take(&mut sc.dkeys);
        let out = (|| {
            let mut rows = Vec::new();
            if dkeys.len() <= 1 {
                if let Some(d) = dkeys.first()
                    && let Some(b) = self.get(d, &mut sc.reader)?
                {
                    self.decode_into(&b, &mut rows).ok()?;
                }
                return Some(rows);
            }
            // (Fetched in key order; the rows then taken in the entries' order.)
            let mut sorted: Vec<&[u8]> = dkeys.iter().map(Vec::as_slice).collect();
            sorted.sort_unstable();
            sorted.dedup();
            let mut found: Vec<(&[u8], bytes::Bytes)> = Vec::with_capacity(sorted.len());
            for k in sorted {
                if let Some(b) = self.get(k, &mut sc.reader)? {
                    found.push((k, b));
                }
            }
            rows.reserve(dkeys.len() * self.width);
            for d in &dkeys {
                if let Ok(i) = found.binary_search_by(|(k, _)| (*k).cmp(d.as_slice())) {
                    self.decode_into(&found[i].1, &mut rows).ok()?;
                }
            }
            Some(rows)
        })();
        sc.dkeys = dkeys;
        out
    }

    /// `rows` of a semi or anti join: the index entries' rows fetched one at a time in
    /// index order up to the first that passes the filter and the join condition.
    fn first_row(&self, l: &[Value], start: &[u8], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        if !self.unique {
            return self.first_row_scanned(l, start, out, sc);
        }
        if self.entries(start, sc).is_none() {
            return false;
        }
        let dkeys = std::mem::take(&mut sc.dkeys);
        let r = (|| {
            let mut read = 0u64;
            for (n, d) in dkeys.iter().enumerate() {
                let Some(b) = self.get(d, &mut sc.reader)? else { continue };
                match self.add(l, &b, out) {
                    Add::Kept => {
                        read += 1;
                        break;
                    }
                    Add::Out => read += 1,
                    Add::Bad => return None,
                    Add::Left => {
                        // (Left to the executor's thread: every visible row counted, as a
                        // whole fetch counts them.)
                        read += 1;
                        for d in &dkeys[n + 1..] {
                            if let Some(Some(_)) = self.get(d, &mut sc.reader) {
                                read += 1;
                            }
                        }
                        sc.fetched += read;
                        return Some(false);
                    }
                }
            }
            sc.fetched += read;
            Some(true)
        })();
        sc.dkeys = dkeys;
        match r {
            Some(done) => {
                sc.loops += 1;
                done
            }
            None => false,
        }
    }

    /// `first_row` of a key not unique: its entries read from the index scan one at a time,
    /// none past the first whose row passes (no list of the entries' row keys made first).
    fn first_row_scanned(&self, l: &[Value], start: &[u8], out: &mut Vec<Value>, sc: &mut LookupScratch) -> bool {
        let LookupScratch { reader, entries, end, fetched, loops, walk, .. } = sc;
        prefix_end_into(start, end);
        // (The entries where the last level alone holds them, `EntryWalk`: each one's row
        // fetched and taken as below, none read past the first that passes.)
        let (mut read, mut how) = (0u64, Walked::On);
        let walked = walk.get_or_insert_with(|| self.store.entry_walk(self.ts)).range(start, end, &mut |d| {
            let Some(b) = self.get(d, reader) else {
                how = Walked::Failed;
                return false;
            };
            let Some(b) = b else { return true };
            read += 1;
            // (Left to the executor's thread: every visible row counted, as below.)
            if how == Walked::Left {
                return true;
            }
            match self.add(l, &b, out) {
                Add::Kept => return false,
                Add::Out => {}
                Add::Bad => how = Walked::Failed,
                Add::Left => how = Walked::Left,
            }
            how != Walked::Failed
        });
        match (walked, how) {
            (Ok(false), _) => {}
            (Err(_), _) | (_, Walked::Failed) => return false,
            (Ok(true), how) => {
                *fetched += read;
                *loops += 1;
                return how == Walked::On;
            }
        }
        if !entries.as_mut().is_some_and(|s| s.reseek(start, end, self.ts)) {
            *entries = Some(self.store.scan(start, end, self.ts));
        }
        let it = entries.as_mut().expect("made above");
        let mut read = 0u64;
        while let Some(e) = it.next_value(|d| self.get(d, reader)) {
            let Ok(Some(b)) = e else { return false };
            let Some(b) = b else { continue };
            match self.add(l, &b, out) {
                Add::Kept => {
                    read += 1;
                    break;
                }
                Add::Out => read += 1,
                Add::Bad => return false,
                Add::Left => {
                    // (Left to the executor's thread: every visible row counted, as a
                    // whole fetch counts them.)
                    read += 1;
                    while let Some(e) = it.next_value(|d| self.get(d, reader)) {
                        match e {
                            Ok(Some(Some(_))) => read += 1,
                            Ok(Some(None)) => {}
                            _ => return false,
                        }
                    }
                    *fetched += read;
                    *loops += 1;
                    return false;
                }
            }
        }
        *fetched += read;
        *loops += 1;
        true
    }

    /// Whether outer rows are looked up a batch at a time (`batch`): an inner or left join's
    /// of a table not kept (`LookupScratch::cache`). A semi or anti join's stops at its first
    /// match, mostly in its first entry's block, which the reader holds from the lookup before:
    /// a batch's sorts and searches cost it more than the misses it overlaps.
    pub fn batches(&self) -> bool {
        !self.cache && matches!(self.kind, JoinKind::Inner | JoinKind::Left)
    }

    /// `rows` of each of the outer rows `ls`, into `got` (each one's) and `out`: the index
    /// keys made, the entries read in key order (the entries' scan sought on from one key to
    /// the next), then every entry's row read by one sorted multi-get
    /// (`PointReader::get_sorted`: the cache misses of different outer rows' rows overlap,
    /// where one outer row's rows, adjacent, have few to overlap), and each outer row's rows
    /// taken in its entries' order, filtered and counted as `rows` does.
    /// (Not inlined: with its dispatch to `batch_cols` the pipe's stage inlined it, TPC-H q03 /
    /// q07 / q09 / q19 +0.35-0.45% with the switch off.)
    #[inline(never)]
    pub fn batch(&self, ls: &[Row], got: &mut Vec<Got>, out: &mut Vec<Value>, sc: &mut LookupScratch, next: Option<&Stage>) {
        if self.cols.is_some() {
            return self.batch_cols(ls, got, out, sc, next);
        }
        got.clear();
        truncate_row(out, 0);
        // Bound both the tie sort and the rows it can hand to a worker.
        if self.tie_index().is_some() && sc.max == 0 {
            sc.bound(4096);
        }
        // (The stage after, when it is a probe a fetched row's stored bytes can be turned away
        // by: `take_ahead`.)
        let mut ahead = sc.ahead.take().unwrap_or_else(|| next.and_then(|n| self.ahead(n)));
        let probe = match next {
            Some(Stage::Hash(p)) => Some(p),
            _ => None,
        };
        let mut b = std::mem::take(&mut sc.batch);
        let BatchBufs { starts, wants, order, ekeys, espans, sorted, slot, words, packs } = &mut b;
        starts.clear();
        wants.clear();
        order.clear();
        ekeys.clear();
        espans.clear();
        sorted.clear();
        // The index keys.
        for l in ls {
            let at = starts.len() as u32;
            starts.extend_from_slice(&self.prefix);
            let mut how = How::Batch;
            for (k, desc, nulls_first, coll, pad) in &self.keys {
                let Some(v) = k.run(l) else {
                    how = How::Left;
                    break;
                };
                if v.is_null() {
                    how = How::Null;
                    break;
                }
                let v = super::scan::padded(v, *pad);
                encode_index_value(starts, &v, *desc, *nulls_first, coll.as_ref());
            }
            wants.push(Want { key: (at, starts.len() as u32), how, ents: (0, 0), probed: false });
        }
        // The entries, in key order.
        let span = |s: &(u32, u32)| s.0 as usize..s.1 as usize;
        order.extend((0..wants.len() as u32).filter(|&i| wants[i as usize].how == How::Batch));
        if span_words(starts, wants.len(), order.iter().map(|&i| (i as usize, wants[i as usize].key)), words) {
            let len = order.first().map_or(16, |&i| (wants[i as usize].key.1 - wants[i as usize].key.0) as usize);
            if !packed_sort(words, len, order, packs) {
                order.sort_by_key(|&i| words[i as usize]);
            }
        } else {
            order.sort_by(|&x, &y| starts[span(&wants[x as usize].key)].cmp(&starts[span(&wants[y as usize].key)]));
        }
        let mut ok = true;
        for &i in order.iter() {
            let w = &mut wants[i as usize];
            let e0 = espans.len() as u32;
            match entry_spans(&self.store, self.ts, self.unique, &starts[span(&w.key)], sc, ekeys, espans) {
                Some(probed) => {
                    w.ents = (e0, espans.len() as u32);
                    w.probed = probed;
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        // (More entries than the caller holds rows of: `LookupScratch::bound`.)
        if espans.len() >= sc.cap() {
            got.extend(ls.iter().map(|_| Got::Left));
            sc.batch = b;
            sc.ahead = Some(ahead);
            return;
        }
        // The multi-get sorts keys independently, then takes each run's rows
        // in span order. A lost model or a failed read goes back to the scan.
        if let Some(db) = &self.order {
            for w in wants.iter_mut().filter(|w| w.how == How::Batch) {
                let run = &mut espans[span(&w.ents)];
                if !ok || (run.len() > 1 && !super::sizing::order_lookup(db, self.table, ekeys, run)) {
                    w.how = How::Left;
                }
            }
        }
        // Every entry's row, by one multi-get.
        let mut rows: Vec<Option<bytes::Bytes>> = Vec::new();
        if ok && !espans.is_empty() {
            ok = self.multi_get(ekeys, espans, order, sorted, slot, words, packs, &mut rows, sc);
        }
        // Each outer row's rows, in turn.
        let mut one = Vec::new();
        for (l, w) in ls.iter().zip(wants.iter()) {
            let n = out.len();
            let mut how = w.how;
            if how == How::Batch {
                let took = match (ahead.as_mut().filter(|a| !a.off), probe) {
                    (Some(a), Some(p)) if ok => self.take_ahead(l, &rows, slot, w, out, sc, a, p),
                    _ => ok.then(|| self.take(l, &rows, slot, w, out, sc)).flatten(),
                };
                match took {
                    Some(true) => got.push(Got::Rows(n as u32, out.len() as u32)),
                    Some(false) => {
                        truncate_row(out, n);
                        got.push(Got::Left);
                    }
                    // (A unique key's entry whose row the snapshot doesn't see, or a read
                    // that failed: read as `rows` reads it.)
                    None => {
                        truncate_row(out, n);
                        how = How::Alone;
                    }
                }
            }
            match how {
                How::Batch => {}
                How::Left => got.push(Got::Left),
                // (An equality with NULL finds nothing, and no scan is counted: `rows_under`.)
                How::Null => got.push(Got::Rows(n as u32, n as u32)),
                How::Alone => match self.rows(l, &mut one, sc) {
                    true => {
                        out.append(&mut one);
                        got.push(Got::Rows(n as u32, out.len() as u32));
                    }
                    false => got.push(Got::Left),
                },
            }
        }
        sc.batch = b;
        sc.ahead = Some(ahead);
    }

    /// What `take_ahead` reads for `next`, the stage after this one: a hash join's probe that
    /// gives nothing for an outer row without candidates (an inner, semi or right join), each
    /// of its keys a column of this join's row that is kept (`keep`: the others are NULL in
    /// the row the probe would be given). Only where a fetched row is decided by the stored
    /// comparisons alone (no join condition, a filter they are the whole of: nothing is left
    /// to a kernel, which may leave the outer row to the executor's thread), an inner join's
    /// (an outer row without rows gives nothing), in a store that doesn't write column
    /// blocks (storage format 5 reads its rows from their blocks: `batch_cols`).
    fn ahead(&self, next: &Stage) -> Option<Ahead> {
        let Stage::Hash(p) = next else { return None };
        if self.cols.is_some()
            || self.kind != JoinKind::Inner
            || self.cond.is_some()
            || !matches!(p.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right)
            || !matches!((&self.filter, &self.stored), (None, _) | (Some(_), Some((_, true))))
        {
            return None;
        }
        let kept = |c: usize| self.keep.as_deref().is_none_or(|k| k.get(c).copied().unwrap_or(false));
        let (mut outer, mut inner) = (Vec::new(), Vec::new());
        for (at, (k, nm)) in p.keys.iter().enumerate() {
            let K::Col(c) = k else { return None };
            if !kept(*c) {
                return None;
            }
            match c.checked_sub(self.nleft) {
                None => outer.push((*c, at, *nm)),
                Some(i) if i < self.width && self.decode.need.as_deref().is_none_or(|n| n[i]) => inner.push((i, at, *nm)),
                Some(_) => return None,
            }
        }
        inner.sort_by_key(|x| x.0);
        if inner.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        let upto = inner.last()?.0 + 1;
        let first = self.stored.as_ref().is_some_and(|(c, _)| c.exact());
        Some(Ahead { outer: outer.into(), inner: inner.into(), upto, first, key: Vec::new(), tried: 0, won: 0, off: false, turned: 0 })
    }

    /// Whether the probe `p` after this stage has no candidate for stored row `bytes` joined
    /// to outer row `l`, or the stored comparisons turn the row away (None: not decided here;
    /// the row is taken as `add` takes it): the probe's key made of the outer row's values
    /// and the stored row's, read in place, as `Probe::matches` makes it of the joined row.
    fn unmatched(&self, a: &mut Ahead, p: &Probe, l: &[Value], bytes: &[u8]) -> Option<bool> {
        use super::pipe::{nulls, put};
        use crate::storage::{cols::skip, row::decode_value, sst::get_varint};
        if crate::storage::toast::has_external(bytes) {
            return None;
        }
        let data = super::scan::row_data(bytes).ok()?;
        if !a.first
            && let Some((c, _)) = &self.stored
            && !c.passes_with(data, l)?
        {
            return Some(true);
        }
        let mut pos = 0;
        // (A key column added since the row was stored: its value isn't in it.)
        if (get_varint(data, &mut pos).ok()? as usize) < a.upto {
            return None;
        }
        truncate_row(&mut a.key, 0);
        nulls(&mut a.key, a.outer.len() + a.inner.len());
        for &(c, at, nm) in a.outer.iter() {
            put(&mut a.key, at, norm(l.get(c)?.clone(), nm));
        }
        let mut col = 0;
        for &(c, at, nm) in a.inner.iter() {
            while col < c {
                skip(data, &mut pos).ok()?;
                col += 1;
            }
            put(&mut a.key, at, norm(decode_value(data, &mut pos).ok()?, nm));
            col += 1;
        }
        let none = p.built.lookup(&a.key).1 == 0;
        a.tried += 1;
        a.won += none as u32;
        a.turned += none as u64;
        if a.tried == AHEAD_WINDOW {
            a.off = a.won * 4 < a.tried;
            (a.tried, a.won) = (0, 0);
        }
        if none || !a.first {
            return Some(none);
        }
        // (A row with a candidate, its comparisons not run yet.)
        self.stored.as_ref().and_then(|(c, _)| c.passes_with(data, l)).map(|pass| !pass)
    }

    /// `unmatched` for `take_found_ahead` (storage format 5): a row of bytes (a memtable's, an
    /// L0 file's). (A copy: `unmatched` keeps its one caller and stays inlined in `take_ahead`.)
    /// Whether the probe `p` after this stage has no candidate for stored row `bytes` joined
    /// to outer row `l`, or the stored comparisons turn the row away (None: not decided here;
    /// the row is taken as `add` takes it): the probe's key made of the outer row's values
    /// and the stored row's, read in place, as `Probe::matches` makes it of the joined row.
    fn unmatched_bytes(&self, a: &mut Ahead, p: &Probe, l: &[Value], bytes: &[u8]) -> Option<bool> {
        use super::pipe::{nulls, put};
        use crate::storage::{cols::skip, row::decode_value, sst::get_varint};
        if crate::storage::toast::has_external(bytes) {
            return None;
        }
        let data = super::scan::row_data(bytes).ok()?;
        if !a.first
            && let Some((c, _)) = &self.stored
            && !c.passes_with(data, l)?
        {
            return Some(true);
        }
        let mut pos = 0;
        // (A key column added since the row was stored: its value isn't in it.)
        if (get_varint(data, &mut pos).ok()? as usize) < a.upto {
            return None;
        }
        truncate_row(&mut a.key, 0);
        nulls(&mut a.key, a.outer.len() + a.inner.len());
        for &(c, at, nm) in a.outer.iter() {
            put(&mut a.key, at, norm(l.get(c)?.clone(), nm));
        }
        let mut col = 0;
        for &(c, at, nm) in a.inner.iter() {
            while col < c {
                skip(data, &mut pos).ok()?;
                col += 1;
            }
            put(&mut a.key, at, norm(decode_value(data, &mut pos).ok()?, nm));
            col += 1;
        }
        let none = p.built.lookup(&a.key).1 == 0;
        a.tried += 1;
        a.won += none as u32;
        a.turned += none as u64;
        if a.tried == AHEAD_WINDOW {
            a.off = a.won * 4 < a.tried;
            (a.tried, a.won) = (0, 0);
        }
        if none || !a.first {
            return Some(none);
        }
        // (A row with a candidate, its comparisons not run yet.)
        self.stored.as_ref().and_then(|(c, _)| c.passes_with(data, l)).map(|pass| !pass)
    }

    /// `take` before a hash join's probe (`ahead`): a fetched row the probe has no candidate
    /// for is counted and not made (the probe would drop the joined row); the others are
    /// made as `add` makes a row the stored comparisons passed.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn take_ahead(&self, l: &[Value], rows: &[Option<bytes::Bytes>], slot: &[u32], w: &Want, out: &mut Vec<Value>, sc: &mut LookupScratch, a: &mut Ahead, p: &Probe) -> Option<bool> {
        let ents = w.ents.0 as usize..w.ents.1 as usize;
        let row_of = |e: usize| rows[slot[e] as usize].as_ref();
        let mut read = 0u64;
        for e in ents.clone() {
            let Some(v) = row_of(e) else {
                if w.probed {
                    return None;
                }
                continue;
            };
            match self.unmatched(a, p, l, v) {
                Some(true) => read += 1,
                Some(false) => match self.decode_into(v, out) {
                    Ok(()) => read += 1,
                    Err(_) => return Some(false),
                },
                None => match self.add(l, v, out) {
                    Add::Kept | Add::Out => read += 1,
                    Add::Bad => return Some(false),
                    Add::Left => {
                        sc.loops += 1;
                        sc.fetched += ents.filter(|&e| row_of(e).is_some()).count() as u64;
                        return Some(false);
                    }
                },
            }
        }
        sc.loops += 1;
        sc.fetched += read;
        Some(true)
    }

    /// `batch` in a store writing column blocks (storage format 5): `batch`'s text with copies of its helpers (`entry_spans_c`, `span_words_c`,
    /// `multi_get_found`, `take_found`), a column block's rows handed back unmade by the
    /// multi-get (`PointReader::get_sorted_found`) and decoded from their columns (`add_found`).
    /// It calls none of `batch`'s own: each of those, given a second caller, lost its inlining
    /// in `batch` (q03 / q07 / q09 +0.2-0.45% switch off).
    #[inline(never)]
    fn batch_cols(&self, ls: &[Row], got: &mut Vec<Got>, out: &mut Vec<Value>, sc: &mut LookupScratch, next: Option<&Stage>) {
        got.clear();
        truncate_row(out, 0);
        // (The stage after, when it is a probe a fetched row can be turned away by before it is
        // decoded: `take_found_ahead`.)
        let mut ahead = sc.ahead.take().unwrap_or_else(|| next.and_then(|n| self.ahead_cols(n)));
        let probe = match next {
            Some(Stage::Hash(p)) => Some(p),
            _ => None,
        };
        let mut b = std::mem::take(&mut sc.batch);
        let BatchBufs { starts, wants, order, ekeys, espans, sorted, slot, words, packs } = &mut b;
        starts.clear();
        wants.clear();
        order.clear();
        ekeys.clear();
        espans.clear();
        sorted.clear();
        // The index keys.
        for l in ls {
            let at = starts.len() as u32;
            starts.extend_from_slice(&self.prefix);
            let mut how = How::Batch;
            for (k, desc, nulls_first, coll, pad) in &self.keys {
                let Some(v) = k.run(l) else {
                    how = How::Left;
                    break;
                };
                if v.is_null() {
                    how = How::Null;
                    break;
                }
                let v = super::scan::padded(v, *pad);
                encode_index_value(starts, &v, *desc, *nulls_first, coll.as_ref());
            }
            wants.push(Want { key: (at, starts.len() as u32), how, ents: (0, 0), probed: false });
        }
        // The entries, in key order.
        let span = |s: &(u32, u32)| s.0 as usize..s.1 as usize;
        order.extend((0..wants.len() as u32).filter(|&i| wants[i as usize].how == How::Batch));
        if span_words_c(starts, wants.len(), order.iter().map(|&i| (i as usize, wants[i as usize].key)), words) {
            let len = order.first().map_or(16, |&i| (wants[i as usize].key.1 - wants[i as usize].key.0) as usize);
            if !packed_sort(words, len, order, packs) {
                order.sort_by_key(|&i| words[i as usize]);
            }
        } else {
            order.sort_by(|&x, &y| starts[span(&wants[x as usize].key)].cmp(&starts[span(&wants[y as usize].key)]));
        }
        let mut ok = true;
        for &i in order.iter() {
            let w = &mut wants[i as usize];
            let e0 = espans.len() as u32;
            match entry_spans_c(&self.store, self.ts, self.unique, &starts[span(&w.key)], sc, ekeys, espans) {
                Some(probed) => {
                    w.ents = (e0, espans.len() as u32);
                    w.probed = probed;
                }
                None => {
                    ok = false;
                    break;
                }
            }
        }
        // (More entries than the caller holds rows of: `LookupScratch::bound`.)
        if espans.len() >= sc.cap() {
            got.extend(ls.iter().map(|_| Got::Left));
            sc.batch = b;
            sc.ahead = Some(ahead);
            return;
        }
        // Every entry's row, by one multi-get.
        let mut rows: Vec<Option<Found>> = Vec::new();
        if ok && !espans.is_empty() {
            ok = self.multi_get_found(ekeys, espans, order, sorted, slot, words, packs, &mut rows, sc);
        }
        // Each outer row's rows, in turn.
        let (mut one, mut buf) = (Vec::new(), Vec::new());
        for (l, w) in ls.iter().zip(wants.iter()) {
            let n = out.len();
            let mut how = w.how;
            if how == How::Batch {
                let took = match (ahead.as_mut().filter(|a| !a.off), probe) {
                    (Some(a), Some(p)) if ok => self.take_found_ahead(l, &rows, slot, w, out, sc, &mut buf, a, p),
                    _ => ok.then(|| self.take_found(l, &rows, slot, w, out, sc, &mut buf)).flatten(),
                };
                match took {
                    Some(true) => got.push(Got::Rows(n as u32, out.len() as u32)),
                    Some(false) => {
                        truncate_row(out, n);
                        got.push(Got::Left);
                    }
                    // (A unique key's entry whose row the snapshot doesn't see, or a read
                    // that failed: read as `rows` reads it.)
                    None => {
                        truncate_row(out, n);
                        how = How::Alone;
                    }
                }
            }
            match how {
                How::Batch => {}
                How::Left => got.push(Got::Left),
                // (An equality with NULL finds nothing, and no scan is counted: `rows_under`.)
                How::Null => got.push(Got::Rows(n as u32, n as u32)),
                How::Alone => match self.rows_cols(l, &mut one, sc) {
                    true => {
                        out.append(&mut one);
                        got.push(Got::Rows(n as u32, out.len() as u32));
                    }
                    false => got.push(Got::Left),
                },
            }
        }
        sc.batch = b;
        sc.ahead = Some(ahead);
    }

    /// `ahead` in a store writing column blocks (`batch_cols`): the same probes, the stored
    /// comparisons read from a column block's columns (`ColDir::cmp_cols_into`). (A copy: `ahead`
    /// keeps its text.)
    fn ahead_cols(&self, next: &Stage) -> Option<Ahead> {
        let Stage::Hash(p) = next else { return None };
        if self.cols.is_none()
            || self.kind != JoinKind::Inner
            || self.cond.is_some()
            || !matches!(p.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right)
            || !matches!((&self.filter, &self.stored), (None, _) | (Some(_), Some((_, true))))
        {
            return None;
        }
        let kept = |c: usize| self.keep.as_deref().is_none_or(|k| k.get(c).copied().unwrap_or(false));
        let (mut outer, mut inner) = (Vec::new(), Vec::new());
        for (at, (k, nm)) in p.keys.iter().enumerate() {
            let K::Col(c) = k else { return None };
            if !kept(*c) {
                return None;
            }
            match c.checked_sub(self.nleft) {
                None => outer.push((*c, at, *nm)),
                Some(i) if i < self.width && self.decode.need.as_deref().is_none_or(|n| n[i]) => inner.push((i, at, *nm)),
                Some(_) => return None,
            }
        }
        inner.sort_by_key(|x| x.0);
        if inner.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        let upto = inner.last()?.0 + 1;
        let first = self.stored.as_ref().is_some_and(|(c, _)| c.exact());
        Some(Ahead { outer: outer.into(), inner: inner.into(), upto, first, key: Vec::new(), tried: 0, won: 0, off: false, turned: 0 })
    }

    /// `unmatched` of row `row` of column block `blk` (`Found::Col`): the probe's key made of
    /// the outer row's values and the block's columns (`ColDir::decoded`), the stored
    /// comparisons over the values of the columns they compare (`ColDir::cmp_cols_into`). None: not
    /// decided here (`add_found` takes the row).
    #[allow(clippy::too_many_arguments)]
    fn unmatched_col(&self, a: &mut Ahead, p: &Probe, l: &[Value], blk: &crate::storage::sst::Block, row: u32, buf: &mut Vec<u8>) -> Option<bool> {
        use super::pipe::{nulls, put};
        let dir = blk.col_dir()?;
        let d = &blk.data()[..];
        let cmps = |buf: &mut Vec<u8>| -> Option<bool> {
            match &self.compact {
                Some((c, cols)) => {
                    buf.clear();
                    dir.cmp_cols_into(d, row as usize, cols, buf);
                    c.passes_with(buf, l)
                }
                _ => Some(true),
            }
        };
        if !a.first && !cmps(buf)? {
            return Some(true);
        }
        // (A key column added since the rows were stored: its value isn't in the block.)
        if (dir.ncols as usize) < a.upto {
            return None;
        }
        truncate_row(&mut a.key, 0);
        nulls(&mut a.key, a.outer.len() + a.inner.len());
        for &(c, at, nm) in a.outer.iter() {
            put(&mut a.key, at, norm(l.get(c)?.clone(), nm));
        }
        for &(c, at, nm) in a.inner.iter() {
            put(&mut a.key, at, norm(dir.decoded(d, c, row as usize, buf).ok()?, nm));
        }
        let none = p.built.lookup(&a.key).1 == 0;
        a.tried += 1;
        a.won += none as u32;
        a.turned += none as u64;
        if a.tried == AHEAD_WINDOW {
            a.off = a.won * 4 < a.tried;
            (a.tried, a.won) = (0, 0);
        }
        if none || !a.first {
            return Some(none);
        }
        // (A row with a candidate, its comparisons not run yet.)
        cmps(buf).map(|pass| !pass)
    }

    /// `take_found` before a hash join's probe (`ahead_cols`): a fetched row the probe has no
    /// candidate for is counted and not decoded; the others are decoded as `add_found` decodes
    /// a row the stored comparisons passed.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn take_found_ahead(&self, l: &[Value], rows: &[Option<Found>], slot: &[u32], w: &Want, out: &mut Vec<Value>, sc: &mut LookupScratch, buf: &mut Vec<u8>, a: &mut Ahead, p: &Probe) -> Option<bool> {
        let ents = w.ents.0 as usize..w.ents.1 as usize;
        let row_of = |e: usize| rows[slot[e] as usize].as_ref();
        let mut read = 0u64;
        for e in ents.clone() {
            let Some(v) = row_of(e) else {
                if w.probed {
                    return None;
                }
                continue;
            };
            let decided = match v {
                Found::Col(blk, row) => self.unmatched_col(a, p, l, blk, *row, buf),
                Found::Bytes(b) => self.unmatched_bytes(a, p, l, b),
            };
            match decided {
                Some(true) => read += 1,
                Some(false) => match self.decode_found(v, out, buf) {
                    Ok(()) => read += 1,
                    Err(_) => return Some(false),
                },
                None => match self.add_found(l, v, out, buf) {
                    Add::Kept | Add::Out => read += 1,
                    Add::Bad => return Some(false),
                    Add::Left => {
                        sc.loops += 1;
                        sc.fetched += ents.filter(|&e| row_of(e).is_some()).count() as u64;
                        return Some(false);
                    }
                },
            }
        }
        sc.loops += 1;
        sc.fetched += read;
        Some(true)
    }

    /// The rows of the entries' row keys (`espans`, spans of `ekeys`) into `rows`, by one
    /// multi-get through the worker's reader of the distinct keys ascending (`sorted`; each
    /// entry's place there into `slot`; `order` a buffer). False: a read failed.
    #[allow(clippy::too_many_arguments)]
    fn multi_get(
        &self,
        ekeys: &[u8],
        espans: &[(u32, u32)],
        order: &mut Vec<u32>,
        sorted: &mut Vec<(u32, u32)>,
        slot: &mut Vec<u32>,
        words: &mut Vec<(u128, u128)>,
        packs: &mut Vec<u64>,
        rows: &mut Vec<Option<bytes::Bytes>>,
        sc: &mut LookupScratch,
    ) -> bool {
        let span = |s: &(u32, u32)| &ekeys[s.0 as usize..s.1 as usize];
        order.clear();
        order.extend(0..espans.len() as u32);
        let by_words = span_words(ekeys, espans.len(), espans.iter().copied().enumerate(), words);
        if by_words {
            let len = espans.first().map_or(16, |s| (s.1 - s.0) as usize);
            if !packed_sort(words, len, order, packs) {
                order.sort_unstable_by_key(|&x| words[x as usize]);
            }
        } else {
            order.sort_unstable_by(|&x, &y| span(&espans[x as usize]).cmp(span(&espans[y as usize])));
        }
        slot.clear();
        slot.resize(espans.len(), 0);
        let mut last: Option<usize> = None;
        for &e in order.iter() {
            let e = e as usize;
            let same = last.is_some_and(|l| if by_words { words[l] == words[e] } else { span(&espans[l]) == span(&espans[e]) });
            if !same {
                sorted.push(espans[e]);
                last = Some(e);
            }
            slot[e] = sorted.len() as u32 - 1;
        }
        let keys: Vec<&[u8]> = sorted.iter().map(span).collect();
        let r = sc.reader.get_or_insert_with(|| self.store.point_reader(self.ts, false));
        match r.get_sorted_cols(&keys, true, self.reads.as_deref()) {
            Ok(r) => {
                *rows = r;
                true
            }
            Err(_) => false,
        }
    }

    /// `batch`'s rows for outer row `l` (`w`) from the multi-get's `rows` (each entry's at
    /// its `slot`), filtered and counted as `rows` does, into `out`. Some(false): left to the
    /// executor's thread; None (nothing counted): a unique key's entry whose row the snapshot
    /// doesn't see.
    fn take(&self, l: &[Value], rows: &[Option<bytes::Bytes>], slot: &[u32], w: &Want, out: &mut Vec<Value>, sc: &mut LookupScratch) -> Option<bool> {
        let ents = w.ents.0 as usize..w.ents.1 as usize;
        let row_of = |e: usize| rows[slot[e] as usize].as_ref();
        let mut read = 0u64;
        for e in ents.clone() {
            let Some(v) = row_of(e) else {
                if w.probed {
                    return None;
                }
                continue;
            };
            match self.add(l, v, out) {
                Add::Kept | Add::Out => read += 1,
                Add::Bad => return Some(false),
                Add::Left => {
                    // (Left to the executor's thread: every visible row counted, as
                    // `rows` counts them.)
                    sc.loops += 1;
                    sc.fetched += ents.filter(|&e| row_of(e).is_some()).count() as u64;
                    return Some(false);
                }
            }
        }
        sc.loops += 1;
        sc.fetched += read;
        Some(true)
    }

    /// `multi_get` for `batch_cols`: the rows of column blocks handed back unmade
    /// (`PointReader::get_sorted_found`).
    #[allow(clippy::too_many_arguments)]
    fn multi_get_found(
        &self,
        ekeys: &[u8],
        espans: &[(u32, u32)],
        order: &mut Vec<u32>,
        sorted: &mut Vec<(u32, u32)>,
        slot: &mut Vec<u32>,
        words: &mut Vec<(u128, u128)>,
        packs: &mut Vec<u64>,
        rows: &mut Vec<Option<Found>>,
        sc: &mut LookupScratch,
    ) -> bool {
        let span = |s: &(u32, u32)| &ekeys[s.0 as usize..s.1 as usize];
        order.clear();
        order.extend(0..espans.len() as u32);
        let by_words = span_words_c(ekeys, espans.len(), espans.iter().copied().enumerate(), words);
        if by_words {
            let len = espans.first().map_or(16, |s| (s.1 - s.0) as usize);
            if !packed_sort(words, len, order, packs) {
                order.sort_unstable_by_key(|&x| words[x as usize]);
            }
        } else {
            order.sort_unstable_by(|&x, &y| span(&espans[x as usize]).cmp(span(&espans[y as usize])));
        }
        slot.clear();
        slot.resize(espans.len(), 0);
        let mut last: Option<usize> = None;
        for &e in order.iter() {
            let e = e as usize;
            let same = last.is_some_and(|l| if by_words { words[l] == words[e] } else { span(&espans[l]) == span(&espans[e]) });
            if !same {
                sorted.push(espans[e]);
                last = Some(e);
            }
            slot[e] = sorted.len() as u32 - 1;
        }
        let keys: Vec<&[u8]> = sorted.iter().map(span).collect();
        let r = sc.reader.get_or_insert_with(|| self.store.point_reader(self.ts, false));
        match r.get_sorted_found(&keys) {
            Ok(r) => {
                *rows = r;
                true
            }
            Err(_) => false,
        }
    }

    /// `take` for `batch_cols`: a column block's row decoded from its columns (`add_found`).
    #[allow(clippy::too_many_arguments)]
    fn take_found(&self, l: &[Value], rows: &[Option<Found>], slot: &[u32], w: &Want, out: &mut Vec<Value>, sc: &mut LookupScratch, buf: &mut Vec<u8>) -> Option<bool> {
        let ents = w.ents.0 as usize..w.ents.1 as usize;
        let row_of = |e: usize| rows[slot[e] as usize].as_ref();
        let mut read = 0u64;
        for e in ents.clone() {
            let Some(v) = row_of(e) else {
                if w.probed {
                    return None;
                }
                continue;
            };
            match self.add_found(l, v, out, buf) {
                Add::Kept | Add::Out => read += 1,
                Add::Bad => return Some(false),
                Add::Left => {
                    // (Left to the executor's thread: every visible row counted, as
                    // `rows` counts them.)
                    sc.loops += 1;
                    sc.fetched += ents.filter(|&e| row_of(e).is_some()).count() as u64;
                    return Some(false);
                }
            }
        }
        sc.loops += 1;
        sc.fetched += read;
        Some(true)
    }

    /// A worker's counts and the stage's dropped, uncounted: the scans of outer rows the
    /// caller runs again itself (a serial nested loop's batch with a row left to `eval`:
    /// `NestLoopNode::ahead`).
    pub fn drop_counts(&self, sc: &mut LookupScratch) {
        sc.loops = 0;
        sc.fetched = 0;
        self.loops.store(0, Ordering::Relaxed);
        self.fetched.store(0, Ordering::Relaxed);
    }

    /// A worker's counts, into the stage's (`flush` counts them).
    pub fn take_counts(&self, sc: &mut LookupScratch) {
        self.loops.fetch_add(std::mem::take(&mut sc.loops), Ordering::Relaxed);
        self.fetched.fetch_add(std::mem::take(&mut sc.fetched), Ordering::Relaxed);
        if let Some(Some(a)) = &mut sc.ahead
            && a.turned > 0
        {
            TURNED_AWAY.fetch_add(std::mem::take(&mut a.turned), Ordering::Relaxed);
        }
    }

    /// The join's rows for outer row `l` and its inner `rows` (`width` values a row), in
    /// order, to `f`. `next`: the consumer needs each as a row of its own, with room
    /// for that many more values (`pipe::spare`): the rows are made here, the inner rows'
    /// values moved into them, not copied (the caller is done with `rows`), and the last
    /// row's outer values too. `cp`: the stage's lists (`pipe::Copies`).
    pub fn emit(&self, l: Row, rows: &mut [Value], next: Option<usize>, cp: Option<&super::pipe::Copies>, f: &mut dyn FnMut(Joined)) {
        match self.kind {
            JoinKind::Semi if !rows.is_empty() => f(Joined::Row(l)),
            JoinKind::Anti if rows.is_empty() => f(Joined::Row(l)),
            JoinKind::Semi | JoinKind::Anti => {}
            JoinKind::Left if rows.is_empty() => {
                let mut o = l;
                o.extend(std::iter::repeat_n(Value::Null, self.nright));
                f(Joined::Row(o));
            }
            _ => {
                let keep = self.keep.as_deref();
                let last = rows.len().saturating_sub(self.width);
                let next = next.or(self.row_batch.then_some(0));
                let Some(spare) = next.filter(|_| !rows.is_empty()) else {
                    for r in rows.chunks_exact(self.width) {
                        f(Joined::Pair { l: &l, r: super::pipe::Inner::plain(r), keep });
                    }
                    super::pipe::drop_row(l);
                    return;
                };
                let (rest, last) = rows.split_at_mut(last);
                for r in rest.chunks_exact_mut(self.width) {
                    f(Joined::Row(super::pipe::joined_taking_by(cp, &l, r, keep, spare)));
                }
                f(Joined::Row(super::pipe::joined_from_taken_by(cp, l, last, keep)));
            }
        }
    }

    /// The scans' statistics, counted on the executor's thread (once: the counts start
    /// again).
    pub fn flush(&self, ctx: &super::ExecCtx) {
        let loops = self.loops.swap(0, Ordering::Relaxed);
        let fetched = self.fetched.swap(0, Ordering::Relaxed) as i64;
        if !super::pgstat::scan_counts(ctx) {
            return;
        }
        for _ in 0..loops {
            super::pgstat::count_index_scan(ctx, self.index);
        }
        if self.bitmap {
            // (The index's entries as the bitmap is made, the heap's rows as the table's.)
            super::pgstat::count_blocks(ctx, self.index, loops as i64);
            if fetched > 0 {
                super::pgstat::count_returned(ctx, self.index, fetched);
                super::pgstat::count_fetched(ctx, self.table, fetched);
            }
            return;
        }
        if fetched > 0 {
            super::pgstat::count_returned(ctx, self.index, fetched);
            // (An index-only scan of a table past the model: none, as the serial scan's
            // `ios_heap_fetch` counts them, while its map since a VACUUM is all-visible.)
            if !(self.index_only && super::sizing::estimated_all_visible(self.table, &ctx.sess.db)) {
                super::pgstat::count_fetched(ctx, self.index, fetched);
            }
            super::pgstat::count_blocks(ctx, self.index, fetched);
        }
    }
}

/// `Lookup::entries`: the row keys of the index entries under key `start` visible at `ts`,
/// in index order, into `sc.dkeys`. A unique key's first visible entry is probed
/// (`Store::first_with`) and taken when its row is visible too; otherwise (no answer in a
/// few tries, or an entry whose row the snapshot doesn't see) the range is read as a scan,
/// the entries after it too.
/// `keys::prefix_end` of `prefix` into `end`.
fn prefix_end_into(prefix: &[u8], end: &mut Vec<u8>) {
    end.clear();
    end.extend_from_slice(prefix);
    while let Some(last) = end.last_mut() {
        if *last < 0xFF {
            *last += 1;
            return;
        }
        end.pop();
    }
    end.resize(prefix.len() + 1, 0xFF);
}

fn entry_keys(store: &Arc<Store>, ts: u64, unique: bool, start: &[u8], sc: &mut LookupScratch) -> Option<()> {
    let end = prefix_end(start);
    sc.dkeys.clear();
    if unique {
        use crate::storage::point::First;
        let r = sc.reader.get_or_insert_with(|| store.point_reader(ts, false));
        match store.first_with(r, start, &end, false).ok()? {
            First::Row(_, v) => {
                if row_at(store, ts, &v, &mut sc.reader)?.is_some() {
                    sc.dkeys.push(v.to_vec());
                    return Some(());
                }
            }
            First::None => return Some(()),
            First::Unknown => {}
        }
    }
    if !sc.entries.as_mut().is_some_and(|s| s.reseek(start, &end, ts)) {
        sc.entries = Some(store.scan(start, &end, ts));
    }
    let it = sc.entries.as_mut().expect("made above");
    while let Some(d) = it.next_value(<[u8]>::to_vec) {
        sc.dkeys.push(d.ok()?);
    }
    Some(())
}

/// `entry_keys` for `Lookup::batch`: the row keys appended to `ekeys` (each one's span to
/// `espans`). A unique key's probed entry is taken without its row's visibility checked
/// (Some(true): the multi-get checks it). None: a read failed.
fn entry_spans(
    store: &Arc<Store>,
    ts: u64,
    unique: bool,
    start: &[u8],
    sc: &mut LookupScratch,
    ekeys: &mut Vec<u8>,
    espans: &mut Vec<(u32, u32)>,
) -> Option<bool> {
    // (The range's end in the worker's buffer: none made a key.)
    let mut end = std::mem::take(&mut sc.end);
    prefix_end_into(start, &mut end);
    // (A key not unique, its entries where the last level alone holds them: read there,
    // `EntryWalk`, with no merging scan.)
    let cap = sc.cap();
    if !unique {
        let walked = sc.walk.get_or_insert_with(|| store.entry_walk(ts)).range(start, &end, &mut |k| {
            let at = ekeys.len() as u32;
            ekeys.extend_from_slice(k);
            espans.push((at, ekeys.len() as u32));
            // (Enough at the caller's bound: the batch is given up, `Lookup::batch`.)
            espans.len() < cap
        });
        if !matches!(walked, Ok(false)) {
            sc.end = end;
            return walked.ok().map(|_| false);
        }
    }
    let mut push = |k: &[u8]| {
        let at = ekeys.len() as u32;
        ekeys.extend_from_slice(k);
        espans.push((at, ekeys.len() as u32));
    };
    let r = entry_spans_to(store, ts, unique, start, &end, sc, &mut push);
    sc.end = end;
    r
}

/// `entry_spans` of the range [start, end), each row key to `push`.
fn entry_spans_to(store: &Arc<Store>, ts: u64, unique: bool, start: &[u8], end: &[u8], sc: &mut LookupScratch, push: &mut dyn FnMut(&[u8])) -> Option<bool> {
    if unique {
        use crate::storage::point::First;
        let r = sc.reader.get_or_insert_with(|| store.point_reader(ts, false));
        match store.first_to(r, start, end, &mut *push).ok()? {
            First::Row(..) => return Some(true),
            First::None => return Some(false),
            First::Unknown => {}
        }
    }
    if !sc.entries.as_mut().is_some_and(|s| s.reseek(start, end, ts)) {
        sc.entries = Some(store.scan(start, end, ts));
    }
    // (The key's entries up to the caller's bound, `LookupScratch::bound`: 0, none, is never
    // the count read.)
    let (max, mut n) = (sc.max, 0usize);
    let it = sc.entries.as_mut().expect("made above");
    while let Some(r) = it.next_value(&mut *push) {
        r.ok()?;
        n += 1;
        if n == max {
            break;
        }
    }
    Some(false)
}

/// `entry_spans` for `Lookup::batch_cols` (a copy, as `span_words_c`).
fn entry_spans_c(
    store: &Arc<Store>,
    ts: u64,
    unique: bool,
    start: &[u8],
    sc: &mut LookupScratch,
    ekeys: &mut Vec<u8>,
    espans: &mut Vec<(u32, u32)>,
) -> Option<bool> {
    // (The batch's entries so far, against the caller's bound: `LookupScratch::bound`.)
    let (cap, mut n) = (sc.cap(), espans.len());
    let mut push = |k: &[u8]| {
        let at = ekeys.len() as u32;
        ekeys.extend_from_slice(k);
        espans.push((at, ekeys.len() as u32));
    };
    // (The range's end in the worker's buffer: none made a key.)
    let mut end = std::mem::take(&mut sc.end);
    prefix_end_into(start, &mut end);
    // (A key not unique, its entries where the last level alone holds them: read there,
    // `EntryWalk`, as `entry_spans` reads them.)
    if !unique {
        let walked = sc.walk.get_or_insert_with(|| store.entry_walk(ts)).range(start, &end, &mut |k| {
            push(k);
            n += 1;
            n < cap
        });
        if !matches!(walked, Ok(false)) {
            sc.end = end;
            return walked.ok().map(|_| false);
        }
    }
    let r = entry_spans_to_c(store, ts, unique, start, &end, sc, &mut push);
    sc.end = end;
    r
}

/// `entry_spans_to` for `entry_spans_c`, through calls of its own: a unique key's probe by
/// `Store::first_with` (out of line already) and the walk's `next_value` an instance of its own
/// (`entry_spans_to`'s `Store::first_to` and `next_value::<(), &mut dyn FnMut>`, given this as a
/// second caller, were no longer inlined in format 4's `batch`: q03 / q07 / q09 +0.2%).
fn entry_spans_to_c(store: &Arc<Store>, ts: u64, unique: bool, start: &[u8], end: &[u8], sc: &mut LookupScratch, push: &mut dyn FnMut(&[u8])) -> Option<bool> {
    if unique {
        use crate::storage::point::First;
        let r = sc.reader.get_or_insert_with(|| store.point_reader(ts, false));
        match store.first_with(r, start, end, false).ok()? {
            First::Row(_, v) => {
                push(&v);
                return Some(true);
            }
            First::None => return Some(false),
            First::Unknown => {}
        }
    }
    if !sc.entries.as_mut().is_some_and(|s| s.reseek(start, end, ts)) {
        sc.entries = Some(store.scan(start, end, ts));
    }
    let (max, mut n) = (sc.max, 0usize);
    let it = sc.entries.as_mut().expect("made above");
    while let Some(r) = it.next_value(|k: &[u8]| push(k)) {
        r.ok()?;
        n += 1;
        if n == max {
            break;
        }
    }
    Some(false)
}

/// Row `d` visible at `ts`, through `reader` (None inside: not visible; None: a read failed).
fn row_at(store: &Store, ts: u64, d: &[u8], reader: &mut Option<crate::storage::point::PointReader>) -> Option<Option<bytes::Bytes>> {
    let r = reader.get_or_insert_with(|| store.point_reader(ts, false));
    match store.get_with(r, d, true).ok()? {
        Some((_, Some(b))) => Some(Some(b)),
        _ => Some(None),
    }
}

/// `row_at` in a store writing column blocks: a column block's row as its block and row
/// (`Store::get_found_with`), decoded by `decode_col_into`.
#[inline(never)]
fn row_found(store: &Store, ts: u64, d: &[u8], reader: &mut Option<crate::storage::point::PointReader>) -> Option<Option<Found>> {
    let r = reader.get_or_insert_with(|| store.point_reader(ts, false));
    store.get_found_with(r, d).ok()
}

/// The index scan `s` reads by and its bounds: an index scan's, or a bitmap heap scan's of one
/// whole index whose conditions are the bounds' equalities and no others.
fn scanned_index(s: &ScanPlan) -> Option<(&crate::catalog::Index, &crate::sql::plan::IndexBounds)> {
    use crate::sql::plan::BitmapQual;
    match (&s.access, &s.index) {
        (Access::Bitmap(q, _), _) => match &**q {
            BitmapQual::Index { index, quals, pred, bounds }
                if pred.is_empty() && index.predicate.is_none() && quals.len() == bounds.eq.len() && !bounds.colls.iter().any(Option::is_some) =>
            {
                Some((index, bounds))
            }
            _ => None,
        },
        (_, Some((ix, b))) => Some((ix, b)),
        _ => None,
    }
}

/// A plain btree index scan by equality that does nothing per row on the executor's
/// thread (`Lookup`'s conditions).
fn plain_index_scan(s: &ScanPlan, ctx: &super::ExecCtx) -> bool {
    let Some((ix, b)) = scanned_index(s) else { return false };
    // (An index-only scan's rows are its entries' values, the heap rows' at the snapshot.)
    matches!(s.access, Access::Index { .. } | Access::Bitmap(..))
        && ix.method == "btree"
        && super::scan::reads_entries(ix)
        && b.any.is_none()
        && b.lower.is_none()
        && b.upper.is_none()
        && b.order.is_empty()
        && !b.eq.is_empty()
        && !s.reverse
        && s.mark.is_none()
        && !s.with_key
        && !s.sys
        && s.limit.is_none()
        && s.current_of.is_none()
        && s.sample.is_none()
        && s.excl.is_none()
        && s.part.is_none()
        && s.table.foreign.is_none()
        && !(s.table.storage_pkey().is_some() && s.table.pk_clustered())
        && !ctx.instrumented()
        && !ctx.gone_rels.borrow().contains(&s.table.oid)
        && !super::others::barred(&s.table, ctx)
        && !ctx.catalog().views.contains_key(&s.table.oid)
        && !super::scan::predicate_locked(&s.table, ctx)
}

#[cfg(test)]
mod tests {
    use crate::storage::{Store, StoreOptions};
    use bytes::Bytes;

    /// Compare encoded results to check both value and scale, with and
    /// without a projection, and roll back partial rows on truncation.
    #[test]
    fn lookup_reads_stored_values() {
        use crate::storage::row::{self, ROW_HEADER, ROW_HEADER_TID};
        use crate::storage::sst::put_varint;
        use crate::types::Value;
        let mut row = vec![Value::Int4(-1), Value::Int8(i64::MIN), Value::Date(42), Value::Null, Value::text("misc")];
        for s in ["-3.00", "0.000", "127", "128", "-32769", "-9223372036854775808", "9223372036854775808",
            "-170141183460469231731687303715884105728", "170141183460469231731687303715884105728", "NaN"] {
            row.push(Value::numeric(s.parse().unwrap()));
        }
        row.push(Value::numeric(format!("0.{}1", "0".repeat(130)).parse().unwrap()));
        row.push(Value::numeric("-128".parse().unwrap()));
        let data = row::encode_row(&row);
        for mut b in [vec![], vec![ROW_HEADER], vec![ROW_HEADER_TID], vec![row::ROW_HEADER_EXT]] {
            if !b.is_empty() {
                put_varint(&mut b, 32768);
                if b[0] == ROW_HEADER_TID {
                    put_varint(&mut b, 129);
                    put_varint(&mut b, 7);
                }
            }
            b.extend_from_slice(&data);
            assert_eq!(super::lookup_data(&b).unwrap(), data);
        }
        let mut long = vec![ROW_HEADER_TID];
        for v in [u64::MAX, 129, 1] {
            put_varint(&mut long, v);
        }
        long.extend_from_slice(&data);
        assert_eq!(super::lookup_data(&long).unwrap(), data);
        let mut invalid = vec![ROW_HEADER];
        invalid.extend_from_slice(&[0x80; 10]);
        invalid.push(0);
        assert!(super::lookup_data(&invalid).is_err());
        let mut missing = vec![None; row.len()];
        missing.push(Some(Value::Int4(7)));
        let need: Vec<_> = (0..missing.len()).map(|i| i % 3 != 2).collect();
        for mask in [None, Some(need.as_slice())] {
            let mut got = vec![Value::Int4(123)];
            let mut want = got.clone();
            let last = mask.map_or(missing.len(), |m| m.iter().rposition(|&x| x).unwrap() + 1);
            let mut decoded = match mask {
                None => row::decode_row(&data).unwrap(),
                Some(m) => row::decode_row_need(&data, m).unwrap(),
            };
            want.append(&mut decoded);
            want.push(if mask.is_none_or(|m| m[row.len()]) { Value::Int4(7) } else { Value::Null });
            super::Lookup::append_values(&data, last, mask, &missing, &mut got).unwrap();
            assert_eq!(row::encode_row(&got), row::encode_row(&want));
        }
        let mut out = vec![Value::Int4(123)];
        for end in 0..data.len() {
            assert!(super::Lookup::append_values(&data[..end], missing.len(), None, &missing, &mut out).is_err());
            assert!(matches!(&out[..], [Value::Int4(123)]));
        }
    }

    /// A unique key's probe whose first visible entry names a row the snapshot doesn't see
    /// reads the range as a scan: a later entry under the key, whose row the snapshot sees,
    /// is found (the probe alone would stop at the first).
    #[test]
    fn unique_probe_past_an_entry_without_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), StoreOptions { sync: false, ..Default::default() }).unwrap();
        let key = b"ix\x00\x00\x00\x01\x00\x02k5".to_vec();
        let entry = |row: &[u8]| [key.as_slice(), row].concat();
        let (gone, live) = (b"row-1".to_vec(), b"row-2".to_vec());
        let rows = vec![
            (entry(&gone), Some(Bytes::from(gone.clone()))),
            (entry(&live), Some(Bytes::from(live.clone()))),
            (live.clone(), Some(Bytes::from_static(b"v"))),
        ];
        store.commit(rows, |_| Ok(())).unwrap();
        let mut sc = super::LookupScratch::default();
        super::entry_keys(&store, store.visible_ts(), true, &key, &mut sc).unwrap();
        assert!(sc.dkeys.contains(&live), "the visible row's entry is read: {:?}", sc.dkeys);
    }

    /// `packed_sort` orders a batch's keys as the sort by their words does, equal keys in
    /// their places' order, or leaves them to it: keys of each length it takes, differing in
    /// the first word, the last, both, in one byte or in many, with repeats, in order or not.
    #[test]
    fn packed_sort_is_the_sort_by_words() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (mut packs, mut words, mut packed) = (Vec::new(), Vec::new(), 0);
        for round in 0..3000 {
            let len = 16 + (next() % 17) as usize;
            let n = 1 + (next() % 300) as usize;
            // (The bytes that vary: a run of 1 to 12 at some place, of few values.)
            let width = 1 + (next() % 12) as usize;
            let at = (next() as usize) % (len - width.min(len) + 1);
            let base: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let values = 1 + next() % 50;
            let mut keys: Vec<Vec<u8>> = (0..n)
                .map(|_| {
                    let mut k = base.clone();
                    let mut v = next() % values;
                    for b in k[at..at + width].iter_mut() {
                        *b = b.wrapping_add(v as u8);
                        v = v.rotate_left(13) ^ (round as u64);
                    }
                    k
                })
                .collect();
            // (A run already in order, as row keys often come.)
            if round % 3 == 0 {
                keys.sort();
            }
            let bytes = keys.concat();
            let spans = (0..n).map(|i| (i, ((i * len) as u32, ((i + 1) * len) as u32)));
            assert!(super::span_words(&bytes, n, spans, &mut words));
            // (Every other place, as `batch` reads only some of its outer rows.)
            let mut order: Vec<u32> = (0..n as u32).filter(|i| round % 2 == 0 || i % 2 == 0).collect();
            let mut want = order.clone();
            want.sort_by_key(|&i| words[i as usize]);
            if super::packed_sort(&words, len, &mut order, &mut packs) {
                packed += 1;
                assert_eq!(order, want, "round {round}: len {len}, bytes {at}..{}", at + width);
            } else {
                assert_eq!(order, (0..n as u32).filter(|i| round % 2 == 0 || i % 2 == 0).collect::<Vec<_>>());
            }
        }
        assert!(packed > 500, "many rounds are packed: {packed}");
    }
}
