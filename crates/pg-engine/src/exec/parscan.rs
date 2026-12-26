//! Parallel sequential scans: a big table's key range is cut into chunks that worker
//! threads read, decode (only the columns needed) and filter (when the filter compiles to
//! a kernel), while the executor's thread takes the chunks' rows in key order: the rows,
//! their order and the errors are a serial scan's. A row whose filter a kernel leaves to
//! `eval` (or would fail on) comes unfiltered, and the executor's thread evaluates the
//! filter itself, as a serial scan does. The workers may also run hash join probes over
//! the rows (`pipe`) and aggregate what comes out (`partial`).

use super::Row;
use super::kernel::K;
use crate::error::{Error, Result, internal};
use crate::storage::batch::{FillRows, LazyRows, RowBatch};
use crate::txn::TxnScan;
use crate::types::Value;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

/// Parallel scans started in the process (tests check they ran).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many parallel scans the process has started.
pub fn started() -> u64 {
    STARTED.load(std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// `STARTED` of the scans this thread led (a session's): a test reads its own, not those
    /// of the tests running beside it (`started_here`).
    static STARTED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many parallel scans this thread has started (tests).
pub fn started_here() -> u64 {
    STARTED_HERE.with(std::cell::Cell::get)
}

/// Parallel scans started with hash join probes in their workers (`pipe`; for tests).
static PIPELINED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Rows the workers dropped for bounded sorts above (`Decode::topk`; for tests).
static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many rows the process's parallel scans dropped for bounded sorts above.
pub fn topk_skipped() -> u64 {
    SKIPPED.load(std::sync::atomic::Ordering::Relaxed)
}

/// How many parallel scans the process has started with join probes.
pub fn pipelined() -> u64 {
    PIPELINED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Worker threads running in the process, against max_parallel_workers (the pool
/// Postgres's parallel workers come from): a scan gets what is left of it.
static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Take up to `want` workers of a pool of `pool` (how many it got).
fn reserve(want: usize, pool: usize) -> usize {
    use std::sync::atomic::Ordering::{AcqRel, Acquire};
    let mut a = ACTIVE.load(Acquire);
    loop {
        let got = want.min(pool.saturating_sub(a));
        match ACTIVE.compare_exchange_weak(a, a + got, AcqRel, Acquire) {
            Ok(_) => return got,
            Err(now) => a = now,
        }
    }
}

/// Workers for another parallel operation (a parallel index build), up to `want` from what
/// is left of max_parallel_workers' pool (`pool`): how many it got, given back with
/// `release_workers`.
pub(crate) fn reserve_workers(want: usize, pool: usize) -> usize {
    reserve(want, pool)
}

pub(crate) fn release_workers(n: usize) {
    ACTIVE.fetch_sub(n, std::sync::atomic::Ordering::AcqRel);
}

thread_local! {
    /// Parallel index builds this thread's statements ran.
    static BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Parallel index builds this thread's statements ran (`session::ddl::parbuild`), for tests
/// (other tests' builds, on threads of their own, don't count).
pub fn index_builds() -> u64 {
    BUILDS.with(std::cell::Cell::get)
}

pub(crate) fn count_index_build() {
    BUILDS.with(|c| c.set(c.get() + 1));
}

thread_local! {
    static SPILL_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static SPILLED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// `f` with this thread's parallel index builds spilling their sorted runs past `bytes` a
/// participant, not their share of maintenance_work_mem (tests: a small table's build spills).
pub fn with_build_spill_bytes<R>(bytes: usize, f: impl FnOnce() -> R) -> R {
    let old = SPILL_AT.with(|c| c.replace(Some(bytes)));
    let r = f();
    SPILL_AT.with(|c| c.set(old));
    r
}

pub(crate) fn build_spill_bytes() -> Option<usize> {
    SPILL_AT.with(std::cell::Cell::get)
}

/// Runs this thread's parallel index builds spilled, for tests.
pub fn index_build_spills() -> u64 {
    SPILLED.with(std::cell::Cell::get)
}

pub(crate) fn count_build_spills(n: usize) {
    SPILLED.with(|c| c.set(c.get() + n as u64));
}

/// Rows a worker sends at a time.
const BATCH: usize = 512;
/// Chunks per worker: small enough that the rows read ahead stay few.
const CHUNKS_PER_WORKER: usize = 64;
/// Chunks read ahead of the one being taken, per worker.
const AHEAD: usize = 2;

thread_local! {
    /// `with_chunks_per_worker`'s count on this thread (0: `CHUNKS_PER_WORKER`).
    static CHUNKS_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The chunks per worker of a scan started on this thread.
fn chunks_per_worker() -> usize {
    match CHUNKS_HERE.with(|c| c.get()) {
        0 => CHUNKS_PER_WORKER,
        n => n,
    }
}

/// Run `f` with the scans it starts on this thread cut into `n` chunks per worker (tests: a
/// table a tenth the size in a tenth as many chunks has chunks as long as the big one's, so
/// that a chunk still fills several of a worker's batches, `BATCH`, and of its fills, `FILL`;
/// agent 362's review of agent 363's smaller fixtures). Read once a scan, on its session's
/// thread.
#[doc(hidden)]
pub fn with_chunks_per_worker<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&CHUNKS_HERE, n, "parscan::CHUNKS_HERE");
    f()
}

/// What every worker needs to make a stored row the scan's row.
pub struct Decode {
    /// The table columns decoded (None: all).
    pub need: Option<Arc<[bool]>>,
    /// Per column, the value of a row stored before it was added.
    pub missing: Vec<Option<Value>>,
    /// Per column, its declared type (`storage::cols::decode_cols` decodes by it).
    pub types: Vec<crate::types::DataType>,
    /// The row's storage key goes after its columns.
    pub with_key: bool,
    /// The filter as a kernel (None: none, or one the executor's thread evaluates).
    pub filter: Option<K>,
    /// The scan has a filter.
    pub filtered: bool,
    /// The rows aggregated as they're read (`partial`), rather than sent.
    pub spec: Option<Arc<super::partial::Spec>>,
    /// Hash join probes run over the filtered rows, bottom first (`pipe`).
    pub stages: Vec<Arc<super::pipe::Stage>>,
    /// An index-only scan's columns, read from the entries (`IndexChunk` gives the entry key
    /// for the row): (column, type, DESC).
    pub ios: Option<Vec<(usize, crate::types::DataType, bool)>>,
    /// Values computed over each row and put after its columns (`Node::compute_in_workers`;
    /// none where a kernel leaves one to `eval`).
    pub extra: Vec<K>,
    /// The columns a row with the values computed doesn't need any more (NULL then).
    pub drop: Vec<usize>,
    /// Of those, the ones not decoded: read only as distances' column arguments, which come
    /// from the stored bytes (`K::dist_raw`; the row decoded whole where one can't).
    pub raw: Vec<usize>,
    /// `need` without the `raw` columns (None: no raw columns).
    pub need_raw: Option<Arc<[bool]>>,
    /// The columns of `need` only the filter reads (`late_cols`; None: none, or not known):
    /// NULL in a row the filter passed where it was read (`Lazy::into_row_passed`), not
    /// decoded (a comment a LIKE reads, then a string made per row only to be dropped).
    pub late: Option<Arc<[bool]>>,
    /// A bounded sort's wish over computed value `topk.t.col` (`Node::topk_below`).
    /// Workers can discard rows using their own heaps (`Top`) once the sort
    /// above can use its bounded heap (`TopWish::heap`).
    pub topk: Option<super::TopWish>,
    /// The rows come as stored (`TxnScan::raw`): the out-of-line values of the columns
    /// read come from here, read by each worker for the rows it keeps (`LazyBuf::reader`).
    pub toast: Option<Arc<crate::txn::toast::Source>>,
    /// The batch kernels (`Pre`), compiled by the first chunk for all of them (None
    /// inside: none fit).
    pub vplan: std::sync::OnceLock<Option<Arc<VPlan>>>,
    /// The keys of the rows its first stage's hash table has a candidate for, read from an
    /// index on the probed column (`scan::probe_keys`; None: not read): a row of another key
    /// is dropped before any of its columns is read (`Pre::keyed_whole`).
    pub keyed: Option<Arc<KeySet>>,
    /// An index-only scan below a hash join's probe: what the probe reads of an entry, to
    /// turn it away before it is made a row (`IosAhead::of`; None: not such a scan).
    pub ahead: Option<IosAhead>,
    /// The rows made of these columns alone (ascending; `Computed::proj`), `extra` computed
    /// over them: a scan that only decodes its rows (no filter, no stage, no aggregate), for
    /// a hash join's table, which holds no other column (`ScanNode::projects`).
    pub proj: Option<Box<[u32]>>,
}

/// What an index-only scan whose first stage is a hash join's probe reads of an entry the
/// filter passed, before the entry is made a row (`run_ios_ahead`): the probe's keys, each
/// one of the entry's columns, and how it is normalised.
pub struct IosAhead {
    keys: Box<[(usize, super::pipe::Norm)]>,
    /// Where the scan's filter raises no error for any entry (`never_fails`; none is one):
    /// how many of the entry's columns, from its first, the keys are read from. The key is
    /// then looked up before the columns after them are read and the filter runs: an entry
    /// the probe turns away is neither (TPC-H q16's 85%).
    first: Option<usize>,
}

/// Whether filter `k` gives an answer for every row without an error: tests of columns for
/// NULL and against a list of integer constants, and their combinations.
fn never_fails(k: &K) -> bool {
    match k {
        K::Col(_) | K::Const(_) => true,
        K::IsNull(x, _) | K::Not(x) => never_fails(x),
        K::IntIn(x, ..) => matches!(**x, K::Col(_)),
        K::And(xs) | K::Or(xs) => xs.iter().all(never_fails),
        _ => false,
    }
}

impl IosAhead {
    /// For `d` (its `ahead` not set yet): an index-only scan whose rows are its entries'
    /// columns and nothing else (no key, no computed value, no bounded sort), whose filter,
    /// if it has one, is a kernel, below a probe that gives nothing for a row without
    /// candidates (an inner, semi or right join) and whose keys are columns the entry has.
    pub fn of(d: &Decode) -> Option<IosAhead> {
        use crate::sql::plan::JoinKind;
        let cols = d.ios.as_deref()?;
        if d.with_key || !d.extra.is_empty() || d.topk.is_some() || d.need_raw.is_some() || !d.raw.is_empty() || d.spec.is_some() || (d.filtered && d.filter.is_none()) {
            return None;
        }
        let super::pipe::Stage::Hash(p) = &**d.stages.first()? else { return None };
        if !matches!(p.kind, JoinKind::Inner | JoinKind::Semi | JoinKind::Right) {
            return None;
        }
        let read = &cols[..ios_read(cols, d.need.as_ref())];
        let keys = p
            .keys
            .iter()
            .map(|(k, nm)| match k {
                K::Col(c) if read.iter().any(|x| x.0 == *c) => Some((*c, *nm)),
                _ => None,
            })
            .collect::<Option<Box<[_]>>>()?;
        let first = d
            .filter
            .as_ref()
            .is_none_or(never_fails)
            .then(|| keys.iter().filter_map(|k| read.iter().position(|x| x.0 == k.0)).max().map_or(0, |i| i + 1));
        (!keys.is_empty()).then_some(IosAhead { keys, first })
    }
}

/// Entries an index-only scan's chunk reads ahead of its probe before it counts: under a
/// quarter of them turned away, the chunk's other entries are made rows as they come.
const IOS_AHEAD_WINDOW: u32 = 512;

/// Index-only scans' entries not made rows because the hash join above had no candidate for
/// them (`run_ios_ahead`; tests check it ran).
pub static IOS_TURNED_AWAY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a scan's chunks would use the keys of its probe's candidates (`Decode::keyed`):
/// its first stage probes an integer column, its filter has a batch kernel that raises no
/// error for any row (a row of another key is dropped unchecked, as the probe's misses are:
/// `split_need`). (Rows of column blocks, storage format 5, are found by their keys as any
/// others, then decoded from their blocks: `decode_lazy_split`.)
pub fn keyed_fits(d: &Decode) -> bool {
    if !vectors() {
        return false;
    }
    let Some(super::pipe::Stage::Hash(p)) = d.stages.first().map(|s| &**s) else { return false };
    let Some(c) = p.int_key_col() else { return false };
    let vp = d.vplan.get_or_init(|| Pre::compile(d, d.spec.as_deref(), Some(c)).map(Arc::new));
    vp.as_ref().is_some_and(|vp| vp.plan.probe == Some(c) && vp.plan.filter.as_ref().is_none_or(super::vector::VB::total))
}

/// A scan's batch kernels (`Pre::compile`), and where its one probe's joined rows could be
/// made from columns past the walk's reach (`wide`), how many of the rows decoded so far
/// the probe passed: the chunks decode those columns too once most rows pass.
pub struct VPlan {
    plan: Arc<super::vector::AggPlan>,
    /// Repeated inner keys of this scan's single probe, shared across chunks.
    inner_groups: std::sync::OnceLock<Option<super::partial::InnerGroups>>,
    /// `plan` with the joined columns (`AggPlan::joined`) past its last column decoded.
    wide: Option<Arc<super::vector::AggPlan>>,
    /// Rows decoded and, of them, the ones the probe passed (counted where `wide` is).
    seen: std::sync::atomic::AtomicU64,
    passed: std::sync::atomic::AtomicU64,
    /// Rows `Pre::decode_split` read and, of them, those it read whole: once over half of
    /// 1,024 or more were, no chunk of the scan splits.
    split_seen: std::sync::atomic::AtomicU64,
    split_whole: std::sync::atomic::AtomicU64,
}

impl VPlan {
    /// Whether the chunks still split their decodes (`Pre::split`).
    fn splits(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let n = self.split_seen.load(Relaxed);
        n < 1024 || self.split_whole.load(Relaxed) * 2 <= n
    }
}

impl VPlan {
    /// The plan for the next run of rows: `wide` once a quarter or more of 1,024 or more
    /// rows decoded passed the probe (a row the batch joins costs a walk to the columns; one
    /// the row path joins, a walk, a row made and a probe of its own).
    fn pick(&self) -> &Arc<super::vector::AggPlan> {
        use std::sync::atomic::Ordering::Relaxed;
        match &self.wide {
            Some(w) if { let n = self.seen.load(Relaxed); n >= 1024 && self.passed.load(Relaxed) * 4 >= n } => w,
            _ => &self.plan,
        }
    }
}

/// `Decode::late`: the columns of `need` that `above` (what the nodes above the scan read)
/// doesn't have: its filter's alone. None when there are none or either isn't known.
pub fn late_cols(need: Option<&[bool]>, above: Option<&[bool]>, types: &[crate::types::DataType]) -> Option<Arc<[bool]>> {
    use crate::types::DataType as T;
    let (need, above) = (need?, above?);
    // (Only values a decode allocates: a fixed-width one costs less to make than to pass.)
    let fixed = |i: usize| {
        matches!(
            types.get(i),
            Some(T::Int2 | T::Int4 | T::Int8 | T::Float4 | T::Float8 | T::Bool | T::Date | T::Timestamp(_) | T::Timestamptz(_))
        )
    };
    let late: Vec<bool> = need.iter().enumerate().map(|(i, &n)| n && !above.get(i).copied().unwrap_or(false) && !fixed(i)).collect();
    late.contains(&true).then(|| Arc::from(late))
}

/// A worker's heap of the first sort keys (`Decode::topk`). Jobs are
/// handed out in input order from one FIFO, so each worker sees a
/// subsequence of the sort's input even across chunk boundaries. If
/// it already saw k better keys, so did the sort. Drop such rows only
/// after twice the bound and when the sort can use its bounded heap.
struct Top {
    t: super::TopK,
    /// `TopWish::heap` (None: a heap in use from the start, for tests).
    on: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The scan's rows (filtered) on this worker so far.
    seen: usize,
    /// The bound's smallest keys so far, the greatest first.
    heap: std::collections::BinaryHeap<TopKey>,
}

/// Whether the shallow heap slots (including growth capacity) fit the budget.
pub(super) fn topk_slots_fit(k: usize, budget: usize) -> bool {
    k.checked_add(1)
        .and_then(|n| n.checked_next_power_of_two())
        .and_then(|n| n.max(4).checked_mul(size_of::<TopKey>()))
        .is_some_and(|bytes| bytes <= budget)
}

struct TopKey(Value, super::TopK);

impl PartialEq for TopKey {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == std::cmp::Ordering::Equal
    }
}
impl Eq for TopKey {}
impl PartialOrd for TopKey {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for TopKey {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.1.cmp(&self.0, &o.0)
    }
}

impl Top {
    /// Whether the sort above has its bounded heap in use (`on`: asked until it has, never
    /// after).
    #[inline]
    fn heap_in_use(&mut self) -> bool {
        match &self.on {
            None => true,
            Some(on) => {
                let set = on.load(std::sync::atomic::Ordering::Relaxed);
                if set {
                    self.on = None;
                }
                set
            }
        }
    }

    /// Update the local cutoff and decide whether the sort needs this row.
    fn drops(&mut self, key: &Value) -> bool {
        self.seen += 1;
        if self.heap.len() < self.t.k {
            self.heap.push(TopKey(key.clone(), self.t));
            return false;
        }
        let Some(mut top) = self.heap.peek_mut() else { return false };
        match self.t.cmp(key, &top.0) {
            std::cmp::Ordering::Less => top.0 = key.clone(),
            std::cmp::Ordering::Equal if self.t.keep_ties => {}
            _ => {
                drop(top);
                // Send the tuple that triggers make_bounded_heap too.
                return self.seen - 1 > self.t.k.saturating_mul(2) && self.heap_in_use();
            }
        }
        false
    }
}

/// What a chunk reads: (data key, stored row) in the scan's order.
pub type Chunk = Box<dyn Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>> + Send>;

/// A chunk of a bulk read (`Store::bulk_range`): the blocks it reads evict nothing from the
/// block cache (`storage::bulk_read`), as PostgreSQL's ring keeps a big table's scan out of
/// shared buffers; the probes and lookups the worker runs over its rows still fill it.
pub struct Bulk<I>(pub I);

impl<I: Iterator> Iterator for Bulk<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        crate::storage::bulk_read(|| self.0.next())
    }
}

/// `chunk` as a bulk read when `bulk`.
pub fn chunk<I: Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>> + Send + 'static>(it: I, bulk: bool) -> Chunk {
    if bulk { Box::new(Bulk(it)) } else { Box::new(it) }
}

/// What a parallel or inline scan's chunk reads: a table's stored rows a batch at a time by
/// reference (`FillRows`: no key or value made per row), or rows one at a time (an index's
/// entries with their rows fetched, rows in a list).
pub enum Source {
    Fill(Box<dyn FillRows>),
    Rows(Chunk),
}

impl From<Chunk> for Source {
    fn from(c: Chunk) -> Source {
        Source::Rows(c)
    }
}

/// Rows in a list (a modelled heap's rows put in heap order, `ScanNode`) a fill at a time:
/// the batch kernels take them as they take a table's.
pub struct ListFill(pub std::vec::IntoIter<(Vec<u8>, bytes::Bytes)>);

/// Reordered heap rows actually filled into batches (tests distinguish this source).
pub static LIST_FILL_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl FillRows for ListFill {
    fn fill(&mut self, b: &mut RowBatch, max: usize) -> Result<()> {
        let before = b.len();
        for (k, v) in self.0.by_ref().take(max) {
            b.push(&k, v);
        }
        LIST_FILL_ROWS.fetch_add((b.len() - before) as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// Bare counts a `DisplacedFill` took without making its rows (`DisplacedFill::fill_count`; tests).
pub static DISPLACED_COUNTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Of those, counts begun after the fills before them handed rows up (a reader of column blocks
/// takes its first batch lazily before it counts, `Reader::can_count`; tests).
pub static DISPLACED_COUNTS_AFTER_FILLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Rows `DisplacedFill` put in their places (tests distinguish this source).
pub static DISPLACED_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A chunk of keys of a modelled heap whose rows only inserts put out of key order
/// (`sizing::displaced_inserts`), in heap order: the rows `inner` reads in key order, those
/// rows (`skip`) passed over there, and each of them (`put`) given before the first row whose
/// key is at least its anchor's (the row after it in heap order; none: at the chunk's end).
pub struct DisplacedFill<F> {
    inner: F,
    /// Keys passed over, ascending once `ready`.
    pub skip: Vec<Vec<u8>>,
    /// (place in heap order, anchor key, key, value), in heap order once `ready`.
    pub put: Vec<(u64, Option<Vec<u8>>, Vec<u8>, bytes::Bytes)>,
    batch: RowBatch,
    /// The next of `skip` and of `put`.
    at: (usize, usize),
    done: bool,
    /// `batch`'s rows of column blocks left unmade (storage format 5: `fill_lazy`).
    lz: LazyRows,
    /// A count under way (`fill_count`): the rows held from the fills before it still to
    /// count, the rows passed over still ahead (each a row the source counts: `skip` holds
    /// only keys whose row was read), and the displaced rows still to give.
    count: Option<(usize, usize, usize)>,
}

impl<F> DisplacedFill<F> {
    pub fn new(inner: F) -> Self {
        DisplacedFill { inner, skip: Vec::new(), put: Vec::new(), batch: RowBatch::default(), at: (0, 0), done: false, lz: LazyRows::default(), count: None }
    }

    /// Apply the bitmap before restoring heap order. KeyedFill walks
    /// ascending keys. A displaced row is put back only if selected,
    /// before the next selected key at or past its original anchor.
    pub(super) fn keyed(mut self, set: Arc<KeySet>) -> DisplacedFill<KeyedFill<F>> {
        let mut at = usize::MAX;
        self.skip.retain(|k| set.has(&mut at, k));
        self.put.retain(|(_, _, k, _)| set.has(&mut at, k));
        let mut out = DisplacedFill::new(KeyedFill::new(self.inner, set));
        out.skip = self.skip;
        out.put = self.put;
        out
    }

    /// Its lists in order.
    pub fn ready(mut self) -> Self {
        self.skip.sort_unstable();
        self.put.sort_unstable_by_key(|p| p.0);
        self
    }
}

impl<F: FillRows> DisplacedFill<F> {
    /// `fill` of a source leaving rows of column blocks unmade (storage format 5): a row of
    /// one goes into `b` unmade too (noted in `lazy`), the displaced rows put in as made.
    #[cold]
    #[inline(never)]
    fn fill_displaced_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> Result<()> {
        let DisplacedFill { inner, skip, put, batch, at, done, lz, .. } = self;
        // (As `fill`'s: the source's next rows are `b`'s as they are, and their unmade runs
        // `lazy`'s, when none of them is passed over and no displaced row comes before one.)
        if b.is_empty() && batch.remaining() == 0 && !*done {
            batch.clear();
            lz.clear();
            inner.fill_lazy(batch, lz, max)?;
            match ((!batch.is_empty()).then(|| batch.key(0)), batch.last_key()) {
                (Some(first), Some(last)) => {
                    while skip.get(at.0).is_some_and(|s| s.as_slice() < first) {
                        at.0 += 1;
                    }
                    let passed = skip.get(at.0).is_some_and(|s| s.as_slice() <= last);
                    let goes_in = matches!(put.get(at.1), Some((_, Some(a), ..)) if a.as_slice() <= last);
                    if !passed && !goes_in {
                        std::mem::swap(b, batch);
                        batch.clear();
                        lazy.adopt(lz);
                        return Ok(());
                    }
                }
                _ => *done = true,
            }
        }
        let target = b.len() + max;
        // (The run of `lz` the next row is in, or the first after it.)
        let mut ri = 0usize;
        while b.len() < target {
            if batch.remaining() == 0 && !*done {
                batch.clear();
                lz.clear();
                inner.fill_lazy(batch, lz, max)?;
                *done = batch.is_empty();
                ri = 0;
            }
            // (A stretch of one column block's run below the next key passed over and the next
            // displaced row's anchor: into `b` unmade at once, one run noted.)
            if !*done {
                let i = batch.pos();
                let runs = lz.runs();
                while runs.get(ri).is_some_and(|r| (r.at + r.n) as usize <= i) {
                    ri += 1;
                }
                if let Some(r) = runs.get(ri).filter(|r| r.at as usize <= i) {
                    let end = ((r.at + r.n) as usize).min(i + (target - b.len()));
                    let (sk, an) = (skip.get(at.0).map(Vec::as_slice), put.get(at.1).and_then(|p| p.1.as_deref()));
                    let goes = |k: &[u8]| sk.is_none_or(|s| k < s) && an.is_none_or(|a| k < a);
                    if goes(batch.key(i)) {
                        let buf = lazy.buf_of(b, lz.block(r.buf));
                        let mut j = i;
                        while j < end && goes(batch.key(j)) {
                            b.push_unmade(batch.key(j), buf, batch.value_len(j));
                            j += 1;
                        }
                        lazy.note(b, j - i, r.row + (i as u32 - r.at));
                        batch.set_pos(j);
                        continue;
                    }
                }
            }
            if *done {
                let Some((_, _, k, v)) = put.get(at.1) else { break };
                b.push(k, v.clone());
                at.1 += 1;
                DISPLACED_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let i = batch.pos();
            let k = batch.key(i);
            if let Some((_, Some(a), dk, dv)) = put.get(at.1)
                && a.as_slice() <= k
            {
                b.push(dk, dv.clone());
                at.1 += 1;
                DISPLACED_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            while skip.get(at.0).is_some_and(|s| s.as_slice() < k) {
                at.0 += 1;
            }
            if skip.get(at.0).is_some_and(|s| s.as_slice() == k) {
                at.0 += 1;
            } else {
                match lz.row_of(i) {
                    Some((blk, row)) => {
                        let buf = lazy.buf_of(b, blk);
                        lazy.push(b, k, buf, batch.value_len(i), row);
                    }
                    None => match batch.value_in(i) {
                        (v, Some((buf, off))) => b.push_in(k, buf, off, v.len()),
                        (v, None) => b.push_copy(k, v),
                    },
                }
            }
            batch.advance();
        }
        Ok(())
    }
}

impl<F: FillRows> FillRows for DisplacedFill<F> {
    fn lazy(&self) -> bool {
        self.inner.lazy()
    }

    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> Result<()> {
        self.fill_displaced_lazy(b, lazy, max)
    }

    /// A bare count's rows: the source's own count (`FillRows::fill_count`, a store `Scan`'s
    /// rows counted where they lie), less the rows passed over at their keys, plus the
    /// displaced rows given before their anchors; first the rows held from the fills before
    /// it. Each call `max` at most, nothing below 0: the rows passed over come out of what the
    /// source counts as it counts them (each is one of its rows), the displaced ones are added
    /// once it is done.
    fn fill_count(&mut self, b: &mut RowBatch, max: usize) -> Result<usize> {
        let (mut held, mut ahead, mut give) = match self.count.take() {
            Some(c) => c,
            // (A reader of column blocks takes its first batch through `fill_lazy` before it
            // counts (`Reader::can_count`, `counts_after_lazy`): the rows that fill left in
            // `batch` are still to count, and the lists stand part way.)
            None => {
                DISPLACED_COUNTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if self.batch.remaining() > 0 || self.at != (0, 0) {
                    DISPLACED_COUNTS_AFTER_FILLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                let held = self.batch.remaining();
                self.batch.clear();
                self.lz.clear();
                (held, self.skip.len() - self.at.0.min(self.skip.len()), self.put.len() - self.at.1.min(self.put.len()))
            }
        };
        let mut n = 0;
        while n < max {
            let mut m = held.min(max - n);
            held -= m;
            if m == 0 && !self.done {
                m = self.inner.fill_count(b, max - n)?;
                self.done = m == 0;
            }
            let off = m.min(ahead);
            ahead -= off;
            n += m - off;
            if self.done && held == 0 {
                debug_assert_eq!(ahead, 0, "rows passed over that the source didn't count");
                let g = give.min(max - n);
                give -= g;
                n += g;
                break;
            }
        }
        self.count = Some((held, ahead, give));
        b.clear();
        Ok(n)
    }

    fn counts_after_lazy(&self) -> bool {
        self.inner.counts_after_lazy()
    }

    fn fill(&mut self, b: &mut RowBatch, max: usize) -> Result<()> {
        // (The source's next rows straight into an empty `b`: when none of them is passed over
        // and no displaced row comes before one of them, they are `b`'s as they are. A table's
        // displaced rows are few (TPC-H part: 84 of 200,000), and every row of every batch
        // was compared with the next of them and pushed again. Else they are taken one at a
        // time, below.)
        if b.is_empty() && self.batch.remaining() == 0 && !self.done {
            self.inner.fill(b, max)?;
            let (Some(first), Some(last)) = ((!b.is_empty()).then(|| b.key(0)), b.last_key()) else {
                self.done = true;
                return self.fill(b, max);
            };
            // (A displaced row the snapshot doesn't see isn't met.)
            while self.skip.get(self.at.0).is_some_and(|s| s.as_slice() < first) {
                self.at.0 += 1;
            }
            let passed = self.skip.get(self.at.0).is_some_and(|s| s.as_slice() <= last);
            let put = matches!(self.put.get(self.at.1), Some((_, Some(a), ..)) if a.as_slice() <= last);
            if !passed && !put {
                return Ok(());
            }
            std::mem::swap(b, &mut self.batch);
            b.clear();
        }
        let target = b.len() + max;
        while b.len() < target {
            if self.batch.remaining() == 0 && !self.done {
                self.batch.clear();
                self.inner.fill(&mut self.batch, max)?;
                self.done = self.batch.is_empty();
            }
            if self.done {
                let Some((_, _, k, v)) = self.put.get(self.at.1) else { break };
                b.push(k, v.clone());
                self.at.1 += 1;
                DISPLACED_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            let i = self.batch.pos();
            let (k, _) = self.batch.get(i);
            if let Some((_, Some(a), dk, dv)) = self.put.get(self.at.1)
                && a.as_slice() <= k
            {
                b.push(dk, dv.clone());
                self.at.1 += 1;
                DISPLACED_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            // (A displaced row the snapshot doesn't see isn't met.)
            while self.skip.get(self.at.0).is_some_and(|s| s.as_slice() < k) {
                self.at.0 += 1;
            }
            if self.skip.get(self.at.0).is_some_and(|s| s.as_slice() == k) {
                self.at.0 += 1;
            } else {
                match self.batch.value_in(i) {
                    (v, Some((buf, off))) => b.push_in(k, buf, off, v.len()),
                    (v, None) => b.push_copy(k, v),
                }
            }
            self.batch.advance();
        }
        Ok(())
    }
}

/// The data keys a dense bitmap's index entries point to (`scan::dense_bitmap_scan`),
/// sorted and distinct: keys of one length sharing their first 8 bytes (the table's
/// prefix), each kept as the big-endian word of the bytes after them (16 at most), so a
/// row's key is tested by one compare of words.
pub struct KeySet {
    prefix: u64,
    len: usize,
    words: Vec<u128>,
    /// Rows of other keys a scan of column blocks passed over for its readers (storage format
    /// 5, `Scan::pass_keys`): read by the scan all the same, counted at its end
    /// (`ParScan::trailing`).
    passed: std::sync::atomic::AtomicU64,
}

impl KeySet {
    /// At most this many keys (16 bytes each) are kept; a bitmap past it is checked by
    /// its condition alone.
    pub const MAX: usize = 1 << 21;

    /// The word of `key` (None: not of the set's form, so not one of its keys): its bytes
    /// after the prefix, the first highest, read as words of 8 (no copy call per row). Keys
    /// of one length give words in their order.
    #[inline]
    fn word(prefix: u64, len: usize, key: &[u8]) -> Option<u128> {
        let be = |at: usize| u64::from_be_bytes(key[at..at + 8].try_into().unwrap());
        if key.len() != len || u64::from_ne_bytes(key[..8].try_into().unwrap()) != prefix {
            return None;
        }
        // (`len` is 9 to 24: the bytes after the prefix are the last `n` of the key.)
        let n = len - 8;
        let tail = be(len - 8);
        Some(match n {
            ..8 => ((tail & (u64::MAX >> (64 - 8 * n))) as u128) << (128 - 8 * n),
            8 => (tail as u128) << 64,
            _ => (be(8) as u128) << 64 | ((tail << (8 * (16 - n))) as u128),
        })
    }

    /// An empty set for keys of `first`'s form (None: a key too long for a word).
    pub fn new(first: &[u8]) -> Option<KeySet> {
        (first.len() > 8 && first.len() <= 24).then(|| KeySet {
            prefix: u64::from_ne_bytes(first[..8].try_into().unwrap()),
            len: first.len(),
            words: Vec::new(),
            passed: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// `key` added (false: not of the set's form, or past `MAX`: the set can't be used).
    pub fn push(&mut self, key: &[u8]) -> bool {
        match Self::word(self.prefix, self.len, key) {
            Some(w) if self.words.len() < Self::MAX => {
                self.words.push(w);
                true
            }
            _ => false,
        }
    }

    /// Sorted and distinct, ready to test keys against.
    pub fn ready(mut self) -> KeySet {
        self.words.sort_unstable();
        self.words.dedup();
        self
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Undo `word` for a bitmap whose aggregate must spill the original
    /// rows. The prefix was stored in native order, the suffix left-aligned.
    pub(super) fn data_keys(&self) -> Vec<Vec<u8>> {
        self.words.iter().map(|word| {
            let mut k = Vec::with_capacity(self.len);
            k.extend_from_slice(&self.prefix.to_ne_bytes());
            k.extend_from_slice(&word.to_be_bytes()[..self.len - 8]);
            k
        }).collect()
    }

    /// Whether `key` is one of the set's. `at`: the first of its words not below the last
    /// key asked about (`usize::MAX`: none asked yet): keys asked in ascending order, a
    /// chunk's rows, step it forward; another one searches the set.
    #[inline]
    fn has(&self, at: &mut usize, key: &[u8]) -> bool {
        let Some(w) = Self::word(self.prefix, self.len, key) else { return false };
        let ws = &self.words[..];
        let mut a = *at;
        if a > ws.len() || (a > 0 && ws[a - 1] >= w) {
            a = ws.partition_point(|x| *x < w);
        } else {
            // (The next few words, then a search of the rest: a sparse set's next word is
            // rarely below the next row's key.)
            let mut steps = 0;
            while a < ws.len() && ws[a] < w {
                a += 1;
                steps += 1;
                if steps == 8 {
                    a += ws[a..].partition_point(|x| *x < w);
                    break;
                }
            }
        }
        *at = a;
        ws.get(a) == Some(&w)
    }

    /// The rows of a run of `n` (`key(r)` row `r`'s key; ascending, a chunk's rows as stored)
    /// whose keys are the set's: their places in the run, into `out`. `at` as `has` has it.
    /// Each of the set's words within the run's first and last keys is searched for among
    /// its rows: none there, nothing but those two keys is looked at.
    fn in_run<'k>(&self, at: &mut usize, n: usize, key: impl Fn(usize) -> &'k [u8], out: &mut Vec<u32>) {
        if n == 0 {
            return;
        }
        let ws = &self.words[..];
        let word = |r: usize| Self::word(self.prefix, self.len, key(r));
        let from = out.len();
        // (A key of another form in the run: every row asked, `has`.)
        let each = |at: &mut usize, out: &mut Vec<u32>| {
            out.truncate(from);
            out.extend((0..n as u32).filter(|&r| self.has(at, key(r as usize))));
        };
        let (Some(lo), Some(hi)) = (word(0), word(n - 1)) else { return each(at, out) };
        let mut a = *at;
        if a > ws.len() || (a > 0 && ws[a - 1] >= lo) {
            a = ws.partition_point(|x| *x < lo);
        } else {
            let mut steps = 0;
            while a < ws.len() && ws[a] < lo {
                a += 1;
                steps += 1;
                if steps == 8 {
                    a += ws[a..].partition_point(|x| *x < lo);
                    break;
                }
            }
        }
        let mut r = 0;
        while a < ws.len() && ws[a] <= hi {
            let w = ws[a];
            // (The first row from `r` on whose key isn't below `w`.)
            let (mut l, mut h) = (r, n);
            while l < h {
                let m = l + (h - l) / 2;
                match word(m) {
                    Some(x) if x < w => l = m + 1,
                    Some(_) => h = m,
                    None => return each(at, out),
                }
            }
            r = l;
            if l < n && word(l) == Some(w) {
                out.push(l as u32);
                r = l + 1;
            }
            a += 1;
        }
        *at = a;
    }
}

/// (Storage format 5: a scan of column blocks passes the rows of other keys over by the
/// blocks' key columns, `Reader::for_decode`.)
impl crate::storage::batch::KeyWords for KeySet {
    fn form(&self) -> (u64, usize) {
        (self.prefix, self.len)
    }

    fn words(&self) -> &[u128] {
        &self.words
    }

    fn passed(&self, n: u64) {
        self.passed.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Rows `KeyedFill` passed over by their keys (tests distinguish this path).
pub static KEYED_PASSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Times a `KeyedFill`'s source went on to the next wanted key past the row it was at, the rows
/// between not read (`FillRows::fill_keyed`): each passes a row or more that `KEYED_PASSED`
/// doesn't count.
pub static KEYED_SKIPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A `KeySet` as the keys a `KeyedFill` wants of its source (`FillRows::fill_keyed`). `a`: the
/// first of the set's words not below the last key asked from (the source asks in ascending
/// order).
struct Want<'a> {
    set: &'a KeySet,
    a: usize,
    skips: u64,
}

impl crate::storage::batch::WantKeys for Want<'_> {
    fn next(&mut self, from: &[u8], out: &mut Vec<u8>) -> Option<bool> {
        let s = self.set;
        let w = KeySet::word(s.prefix, s.len, from)?;
        let ws = &s.words[..];
        let mut a = self.a.min(ws.len());
        if a > 0 && ws[a - 1] >= w {
            a = ws.partition_point(|x| *x < w);
        } else {
            let mut steps = 0;
            while a < ws.len() && ws[a] < w {
                a += 1;
                steps += 1;
                if steps == 8 {
                    a += ws[a..].partition_point(|x| *x < w);
                    break;
                }
            }
        }
        self.a = a;
        let Some(&x) = ws.get(a) else { return Some(false) };
        self.skips += (x != w) as u64;
        // (The key of word `x`: the prefix, then the word's first `len - 8` bytes, `word`'s
        // inverse.)
        out.clear();
        out.extend_from_slice(&s.prefix.to_ne_bytes());
        out.extend_from_slice(&x.to_be_bytes()[..s.len - 8]);
        Some(true)
    }

    fn after(&mut self, key: &[u8], out: &mut Vec<u8>) -> Option<bool> {
        let s = self.set;
        let w = KeySet::word(s.prefix, s.len, key)?;
        let ws = &s.words[..];
        let mut a = self.a.min(ws.len());
        if a > 0 && ws[a - 1] > w {
            a = ws.partition_point(|x| *x <= w);
        } else {
            let mut steps = 0;
            while a < ws.len() && ws[a] <= w {
                a += 1;
                steps += 1;
                if steps == 8 {
                    a += ws[a..].partition_point(|x| *x <= w);
                    break;
                }
            }
        }
        self.a = a;
        let Some(&x) = ws.get(a) else { return Some(false) };
        out.clear();
        out.extend_from_slice(&s.prefix.to_ne_bytes());
        out.extend_from_slice(&x.to_be_bytes()[..s.len - 8]);
        Some(true)
    }
}

/// Rows a scan of column blocks passed over by their blocks' key columns, never pushed into
/// a batch (storage format 5, `Scan::pass_keys`; counted in `KEYED_PASSED` too).
pub static KEYED_BLOCK_PASSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A chunk's rows whose keys are in a `KeySet`, in the chunk's order: a dense bitmap heap
/// scan's, read as a sequential scan, whose rows the bitmap doesn't select are passed over
/// before they are decoded (its condition still checks the rest, as the filter).
pub struct KeyedFill<F> {
    inner: F,
    set: Arc<KeySet>,
    /// The first of the set's words not below the last key read (None: no key read yet).
    at: Option<usize>,
    /// `Want::a`, from one fill of `batch` to the next.
    want_at: usize,
    batch: RowBatch,
    done: bool,
    /// `batch`'s rows of column blocks left unmade (storage format 5: `fill_lazy`).
    lz: LazyRows,
}

impl<F> KeyedFill<F> {
    pub fn new(inner: F, set: Arc<KeySet>) -> Self {
        KeyedFill { inner, set, at: None, want_at: 0, batch: RowBatch::default(), done: false, lz: LazyRows::default() }
    }
}

impl<F: FillRows> KeyedFill<F> {
    /// `fill` of a source leaving rows of column blocks unmade (storage format 5): the rows of
    /// other keys passed over by their keys before any is made, a kept row of a column block
    /// into `b` unmade too (noted in `lazy`).
    #[cold]
    #[inline(never)]
    fn fill_keyed_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> Result<()> {
        let KeyedFill { inner, set, at, batch, done, lz, .. } = self;
        // (A store scan passes a column block's rows of other keys over by its key column,
        // `Scan::pass_keys`: those never come here.)
        if !lz.wants() && inner.keyed() {
            lz.want_skipping(set.clone());
        }
        let set = &**set;
        let target = b.len() + max;
        let mut passed = 0u64;
        // (The run of unmade rows being pushed: its block, first row, rows; their buffer.)
        let mut pend: Option<(Arc<crate::storage::sst::Block>, u32, u32)> = None;
        let mut pbuf = 0u32;
        while b.len() < target {
            if batch.remaining() == 0 {
                if *done {
                    break;
                }
                batch.clear();
                lz.clear();
                inner.fill_lazy(batch, lz, FILL)?;
                passed += lz.take_passed();
                if batch.is_empty() {
                    *done = true;
                    break;
                }
            }
            let (from, to) = (batch.pos(), batch.len());
            for i in from..to {
                let k = batch.key(i);
                let Some(w) = KeySet::word(set.prefix, set.len, k) else {
                    passed += 1;
                    continue;
                };
                let a = match *at {
                    Some(a) => a + set.words[a..].iter().take_while(|x| **x < w).count(),
                    None => set.words.partition_point(|x| *x < w),
                };
                *at = Some(a);
                if set.words.get(a) == Some(&w) {
                    match lz.row_of(i) {
                        Some((blk, row)) => {
                            // (Rows that go on a run of the block's: noted with it at once.)
                            let goes_on = pend.as_ref().is_some_and(|(pb, r0, n)| Arc::ptr_eq(pb, blk) && r0 + n == row);
                            if !goes_on {
                                if let Some((_, r0, n)) = pend.take() {
                                    lazy.note(b, n as usize, r0);
                                }
                                let blk = blk.clone();
                                pbuf = lazy.buf_of(b, &blk);
                                pend = Some((blk, row, 0));
                            }
                            b.push_unmade(k, pbuf, batch.value_len(i));
                            if let Some((_, _, n)) = &mut pend {
                                *n += 1;
                            }
                        }
                        None => {
                            if let Some((_, r0, n)) = pend.take() {
                                lazy.note(b, n as usize, r0);
                            }
                            match batch.value_in(i) {
                                (v, Some((buf, off))) => b.push_in(k, buf, off, v.len()),
                                (v, None) => b.push_copy(k, v),
                            }
                        }
                    }
                    if b.len() == target {
                        if let Some((_, r0, n)) = pend.take() {
                            lazy.note(b, n as usize, r0);
                        }
                        batch.set_pos(i + 1);
                        KEYED_PASSED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
                        return Ok(());
                    }
                } else {
                    passed += 1;
                }
            }
            // (Before the next fill of `batch`: its lazy rows' blocks are about to go.)
            if let Some((_, r0, n)) = pend.take() {
                lazy.note(b, n as usize, r0);
            }
            batch.set_pos(to);
        }
        if let Some((_, r0, n)) = pend.take() {
            lazy.note(b, n as usize, r0);
        }
        KEYED_PASSED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

impl<F: FillRows> FillRows for KeyedFill<F> {
    fn lazy(&self) -> bool {
        self.inner.lazy()
    }

    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> Result<()> {
        self.fill_keyed_lazy(b, lazy, max)
    }

    fn fill(&mut self, b: &mut RowBatch, max: usize) -> Result<()> {
        let KeyedFill { inner, set, at, want_at, batch, done, .. } = self;
        let set = &**set;
        let target = b.len() + max;
        let mut passed = 0u64;
        while b.len() < target {
            if batch.remaining() == 0 {
                if *done {
                    break;
                }
                batch.clear();
                // (The source passes what it can of the rows the set doesn't name without
                // reading them; the loop below passes the rest.)
                let mut want = Want { set, a: *want_at, skips: 0 };
                inner.fill_keyed(batch, FILL, &mut want)?;
                *want_at = want.a;
                KEYED_SKIPS.fetch_add(want.skips, std::sync::atomic::Ordering::Relaxed);
                if batch.is_empty() {
                    *done = true;
                    break;
                }
            }
            let (from, to) = (batch.pos(), batch.len());
            for i in from..to {
                let (k, _) = batch.get(i);
                let Some(w) = KeySet::word(set.prefix, set.len, k) else {
                    passed += 1;
                    continue;
                };
                // (Keys come in order: the set's words below this one are passed for good.)
                let a = match *at {
                    Some(a) => a + set.words[a..].iter().take_while(|x| **x < w).count(),
                    None => set.words.partition_point(|x| *x < w),
                };
                *at = Some(a);
                if set.words.get(a) == Some(&w) {
                    match batch.value_in(i) {
                        (v, Some((buf, off))) => b.push_in(k, buf, off, v.len()),
                        (v, None) => b.push_copy(k, v),
                    }
                    if b.len() == target {
                        batch.set_pos(i + 1);
                        KEYED_PASSED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
                        return Ok(());
                    }
                } else {
                    passed += 1;
                }
            }
            batch.set_pos(to);
        }
        KEYED_PASSED.fetch_add(passed, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// A table's rows in [range) through `FillRows`, as a bulk read when `bulk`.
pub fn fill_source<F: FillRows + 'static>(f: F, bulk: bool) -> Source {
    Source::Fill(if bulk { Box::new(crate::storage::batch::BulkFill(f)) } else { Box::new(f) })
}

/// Rows a fill asks for at a time.
const FILL: usize = 256;

/// Rows a count's fill counts at a time (`Reader::next_count`).
const COUNT_FILL: usize = FILL * 16;

/// A scan's batch kernels (`vector`) over a fill's rows decoded as columns
/// (`storage::cols`): the filter's outcome per row, and the bottom hash join probe's lookup
/// (`pipe::Probe::int_key_col`). A row they can't decide (`odd`: a value its column's
/// vector can't hold, one out of line; or a filter outcome `Out`) goes through the row path.
struct Pre<'a> {
    plan: Arc<super::vector::AggPlan>,
    vp: Arc<VPlan>,
    probe: Option<&'a super::pipe::Probe>,
    types: &'a [crate::types::DataType],
    missing: Vec<Value>,
    cols: crate::storage::cols::ColBatch,
    odd: Vec<bool>,
    sel: Vec<u32>,
    tri: Vec<super::vector::Tri>,
    /// Per aggregate argument (`AggPlan::args`), each row's exact number (by row; the
    /// rows the filter passes), computed a column at a time.
    nums: Vec<Vec<super::vector::Num>>,
    /// The rows the filter passes (`tri` T, not odd), and per aggregate argument their
    /// numbers as a lane (`aggregate`).
    live: Vec<u32>,
    /// `live` is the decoded run's (`fill_live`).
    live_set: bool,
    lanes: Option<super::vector::Lanes>,
    /// Rows decoded, and of them the ones the batch did (dropped or aggregated): the rest
    /// are decoded again by the row path, so a chunk where the batch does too few stops
    /// using it (`worth`).
    seen: u64,
    done: u64,
    /// `worth` said no: `run_rows` reads on without it.
    off: bool,
    /// The batch aggregates the rows it decides (an aggregating scan without stages); below
    /// stages it only filters them (and a probe drops misses): the joined rows are the row
    /// path's to aggregate, but where the one stage is the probe (`joined`).
    agg: bool,
    /// An aggregating scan whose one stage is the probe (`joined_cols`): the outer columns
    /// its joined rows have, and a row of the scan's width holding them for the row at hand
    /// (the other columns NULL, as the joined row has them).
    join: Option<(Vec<usize>, Row)>,
    /// A probe of an integer column before columns past it that the filter reads, under a
    /// filter that raises no error (`VB::total`): the columns of `need` up to the probe's
    /// (`decode_split`). Rows whose key has no candidate go no further: neither their other
    /// columns walked to nor the filter checked (q10's lineitem by its order, q21's by its
    /// supplier). None once over half of the scan's first rows may have candidates
    /// (`VPlan::splits`).
    split: Option<Vec<bool>>,
    /// The rows `decode_split` reads whole (by place in the run).
    whole: Vec<u32>,
    /// `Decode::keyed` (with it `split` is Some: `decode` goes to `decode_split`, which goes
    /// on to `keyed_whole`), and the first of its words not below the last row's key
    /// (`KeySet::in_run`).
    keyed: Option<Arc<KeySet>>,
    kat: usize,
}

/// Rows `Pre::decode_split` dropped by their probe key alone (tests distinguish the path).
pub static SPLIT_PASSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `Pre::split`'s columns: those of `plan.need` up to its probe's, when the scan probes an
/// integer column (no joined columns, not aggregating in the batch), its filter raises no
/// error, and it reads a column past the probe's.
fn split_need(d: &Decode, plan: &super::vector::AggPlan, agg: bool) -> Option<Vec<bool>> {
    let kc = plan.probe?;
    if agg || plan.joined.is_some() || !plan.filter.as_ref().is_none_or(super::vector::VB::total) || d.stages.is_empty() {
        return None;
    }
    let upto = plan.need.iter().rposition(|n| *n)?;
    (upto > kc).then(|| plan.need.iter().enumerate().map(|(c, &n)| n && c <= kc).collect())
}

/// Whether an index-only scan's rows go the batch way: its plan reads nothing of them (no
/// filter, stage, key column or computed value, no group key, every aggregate a count(*) with a
/// count state), so a run is counted, not decoded (`Pre::decode_none`). Its chunk's fill is the
/// same either way: the entries the snapshot sees, their heap fetches counted as PostgreSQL's
/// index-only scan counts them (`IndexChunk::fetch_in`, `sizing::IosVis`). The row path made a
/// row of every entry, its key columns decoded (`Decode::ios_row`), to count it.
fn ios_counts(d: &Decode, spec: Option<&super::partial::Spec>) -> bool {
    use super::partial::Partial;
    d.filter.is_none()
        && !d.filtered
        && d.stages.is_empty()
        && !d.with_key
        && d.extra.is_empty()
        && d.topk.is_none()
        && spec.is_some_and(|s| s.keys.is_empty() && s.words.is_none() && s.aggs.iter().all(|(k, _, st)| k.is_none() && matches!(st, Partial::Count(_))))
}

/// For an aggregating scan whose only stage is a hash join's probe of an integer key
/// (`Probe::int_key_col`; an inner or right join, no condition beyond the keys), the outer
/// columns its joined rows have: those the scan's row has (`need` and not `late`) that the
/// join keeps (`Probe::keep`). The batch decodes them, so that a row it passes is joined and
/// aggregated from its columns (`Pre::joined`) instead of being read again and made a row
/// (q13's orders, nearly all passing its LIKE). None: not such a scan.
fn joined_cols(d: &Decode, spec: Option<&super::partial::Spec>) -> Option<Vec<usize>> {
    use crate::sql::plan::JoinKind;
    let ([st], Some(_)) = (d.stages.as_slice(), spec) else { return None };
    let super::pipe::Stage::Hash(p) = &**st else { return None };
    if p.int_key_col().is_none()
        || !matches!(p.kind, JoinKind::Inner | JoinKind::Right)
        || p.cond.is_some()
        || p.defer
        || d.with_key
        || d.ios.is_some()
        || !d.extra.is_empty()
    {
        return None;
    }
    use crate::types::DataType as T;
    let ncols = d.missing.len().min(d.types.len());
    let on = |m: Option<&[bool]>, c: usize, none: bool| m.map_or(none, |m| m.get(c).copied().unwrap_or(false));
    let cols: Vec<usize> = (0..ncols).filter(|&c| on(d.need.as_deref(), c, true) && !on(d.late.as_deref(), c, false) && on(p.keep.as_deref(), c, true)).collect();
    // (Only types the typed walk writes: another would send every row the general walk.)
    let typed = |c: &usize| {
        matches!(
            d.types[*c],
            T::Int2 | T::Int4 | T::Int8 | T::Float4 | T::Float8 | T::Numeric(_) | T::Bool | T::Date | T::Text | T::Varchar(_) | T::Bpchar(_) | T::Name | T::Bytea
        )
    };
    cols.iter().all(typed).then_some(cols)
}

impl<'a> Pre<'a> {
    /// `n` more rows decoded, `done` of them done by the batch; false: the batch did under
    /// a quarter of the chunk's rows so far (past 2,048 of them): not worth decoding.
    fn worth(&mut self, n: usize, done: u64) -> bool {
        self.seen += n as u64;
        self.done += done;
        VECTOR_ROWS.fetch_add(done, std::sync::atomic::Ordering::Relaxed);
        self.seen < 2048 || self.done * 4 >= self.seen
    }

    /// For an aggregating scan (`spec`: its aggregates too, where no join is between), or
    /// a scan whose rows are made (None: when a filter or a probe can drop rows). None:
    /// nothing a batch kernel does.
    fn new(d: &'a Decode, spec: Option<&super::partial::Spec>) -> Option<Pre<'a>> {
        if !vectors() {
            return None;
        }
        let probe = match d.stages.first().map(|s| &**s) {
            Some(super::pipe::Stage::Hash(p)) => p.int_key_col().map(|c| (c, p)),
            _ => None,
        };
        let vp = d.vplan.get_or_init(|| Pre::compile(d, spec, probe.map(|p| p.0)).map(Arc::new)).clone()?;
        let plan = vp.pick().clone();
        let agg = spec.is_some() && d.stages.is_empty();
        let join = plan.joined.clone().map(|c| (c, vec![Value::Null; d.missing.len()]));
        // (A scan that has its probe's keys' rows by key decodes through `decode_split`'s
        // branch of `decode`, `keyed_whole`: `split` is set, of no columns.)
        let keyed = d.keyed.clone().filter(|_| probe.is_some());
        let split = match &keyed {
            Some(_) => Some(Vec::new()),
            None => split_need(d, &plan, agg).filter(|_| vp.splits()),
        };
        Some(Pre {
            plan,
            vp,
            probe: probe.map(|p| p.1),
            types: &d.types,
            missing: d.missing.iter().map(|m| m.clone().unwrap_or(Value::Null)).collect(),
            cols: Default::default(),
            odd: Vec::new(),
            sel: Vec::new(),
            tri: Vec::new(),
            nums: Vec::new(),
            live: Vec::new(),
            live_set: false,
            lanes: None,
            seen: 0,
            done: 0,
            off: false,
            split,
            agg,
            join,
            whole: Vec::new(),
            keyed,
            kat: usize::MAX,
        })
    }

    /// `new`'s kernels (the same for every chunk of the scan: `Decode::vplan` keeps them).
    fn compile(d: &Decode, spec: Option<&super::partial::Spec>, probe: Option<usize>) -> Option<VPlan> {
        if (d.ios.is_some() && !ios_counts(d, spec))
            || !d.raw.is_empty()
            || d.topk.is_some()
            || (spec.is_some() && !d.extra.is_empty())
            || (d.filtered && d.filter.is_none())
        {
            return None;
        }
        // (Below stages without a probe the batch only filters: an aggregating scan's joined
        // rows are aggregated by the row path, `agg`.)
        if !d.stages.is_empty() && probe.is_none() && d.filter.is_none() {
            return None;
        }
        let join = joined_cols(d, spec);
        let spec = spec.filter(|_| d.stages.is_empty());
        if spec.is_none() && probe.is_none() && d.filter.is_none() {
            return None;
        }
        let make = || super::vector::AggPlan::compile(&d.types, d.filter.as_ref(), d.filtered, spec, probe);
        let mut plan = make()?;
        // (Only columns the walk passes anyway: one past its last would be walked to in every
        // row, the many the probe drops too; q12's orders, probed by a few lineitem rows. The
        // others in `wide`, which the chunks take once most rows pass: q14's lineitem rows,
        // each joined to its part.)
        let upto = plan.need.iter().rposition(|n| *n).map_or(0, |c| c + 1);
        let with = |mut plan: super::vector::AggPlan, cols: Vec<usize>| {
            for &c in &cols {
                plan.need[c] = true;
            }
            plan.reads = true;
            plan.joined = Some(cols);
            plan
        };
        let mut wide = None;
        match join {
            Some(cols) if cols.iter().all(|&c| c < upto) => plan = with(plan, cols),
            Some(cols) => wide = make().map(|w| Arc::new(with(w, cols))),
            None => {}
        }
        Some(VPlan {
            plan: Arc::new(plan),
            inner_groups: Default::default(),
            wide,
            seen: Default::default(),
            passed: Default::default(),
            split_seen: Default::default(),
            split_whole: Default::default(),
        })
    }

    /// A run's rows the probe passed counted (its `fates`), and the next run's plan
    /// (`VPlan::pick`).
    fn repick(&mut self, fates: &[u8]) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.vp.wide.is_none() {
            return;
        }
        let (n, dropped) = (fates.len(), fates.iter().filter(|f| **f == DROP).count());
        self.vp.seen.fetch_add(n as u64, Relaxed);
        self.vp.passed.fetch_add((n - dropped) as u64, Relaxed);
        if !Arc::ptr_eq(self.vp.pick(), &self.plan) {
            self.plan = self.vp.pick().clone();
            self.join = self.plan.joined.clone().map(|c| (c, vec![Value::Null; self.missing.len()]));
        }
    }

    /// Decoded row `r`, which the batch passed (`fate` not `DROP`; not odd, the filter true)
    /// and whose key has candidates, joined by the scan's one stage (`join`) and each joined
    /// row aggregated into `pa` (or queued in `serial`, `joined_to`), as the row path's
    /// `run_stages` gives them. False, nothing done: a column that doesn't make a value here
    /// (the row path raises its error in place).
    /// Whether row `r` of the run goes on as columns through the probe (`joined` takes it):
    /// `joined`'s tests, nothing done. (A column's value failing to decode, invalid UTF-8 in a
    /// stored row, fails `joined` after this said yes: the row path would fail it too.)
    fn joins(&self, r: usize) -> bool {
        use super::vector::Tri;
        use crate::storage::cols::ColData;
        let (Some(_), Some(p), Some(kc)) = (&self.join, self.probe, self.plan.probe) else { return false };
        if self.odd[r] || self.tri[r] != Tri::T {
            return false;
        }
        let Some(key) = self.cols.cols.get(kc).and_then(Option::as_ref) else { return false };
        let x = match &key.data {
            _ if key.nulls[r] => return false,
            ColData::I32(v) => v[r] as i64,
            ColData::I64(v) => v[r],
            _ => return false,
        };
        p.built.int_span(x).is_some()
    }

    fn joined(&mut self, r: usize, pa: &mut super::partial::Partials, serial: &mut Vec<(Row, u8, bool)>) -> bool {
        use crate::storage::cols::ColData;
        let (Some((cols, row)), Some(p), Some(kc)) = (&mut self.join, self.probe, self.plan.probe) else { return false };
        let Some(key) = self.cols.cols.get(kc).and_then(Option::as_ref) else { return false };
        let x = match &key.data {
            _ if key.nulls[r] => return false,
            ColData::I32(v) => v[r] as i64,
            ColData::I64(v) => v[r],
            _ => return false,
        };
        let Some(span) = p.built.int_span(x) else { return false };
        for &c in cols.iter() {
            match self.cols.cols[c].as_ref().map(|col| col.value(&self.cols, r, &self.types[c])) {
                Some(Ok(v)) => row[c] = v,
                _ => return false,
            }
        }
        let t = &*p.built;
        for i in 0..span.1 {
            let j = t.cand(span, i);
            if let Some(m) = &p.matched {
                m[j].store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if serial.is_empty() && self.plan.filter.is_none() && pa.joined(&self.vp.inner_groups, t, j, row) {
                continue;
            }
            joined_to(pa, serial, 1, super::pipe::Joined::Pair { l: &row[..], r: t.inner(j), keep: p.keep.as_deref() }, 1);
        }
        true
    }

    /// Rows `rows` of `b` decoded, `odd` and `tri` (by row of the run) filled.
    fn decode(&mut self, b: &RowBatch, rows: std::ops::Range<usize>) {
        use super::vector::Tri;
        if self.split.is_some() && self.decode_split(b, rows.clone()) {
            return;
        }
        let n = rows.len();
        self.odd.clear();
        self.odd.resize(n, true);
        // (A batch that doesn't decode: all its rows to the row path, which raises the error
        // at its row.)
        if crate::storage::cols::decode_cols(b, rows, &self.plan.need, self.types, &self.missing, &mut self.cols).is_ok() {
            self.odd.fill(false);
            for r in &self.cols.ext {
                self.odd[*r as usize] = true;
            }
            for c in self.cols.cols.iter().flatten() {
                for (r, _) in &c.odd {
                    self.odd[*r as usize] = true;
                }
            }
        }
        self.sel.clear();
        // (No odd row, a batch's usual: the rows as they are, not tested one by one.)
        match self.odd.contains(&true) {
            false => self.sel.extend(0..n as u32),
            true => self.sel.extend((0..n as u32).filter(|r| !self.odd[*r as usize])),
        }
        self.tri.clear();
        self.tri.resize(n, Tri::T);
        if let Some(f) = &self.plan.filter {
            f.eval(&self.cols, &self.sel, &mut self.tri);
        }
        self.live_set = false;
    }

    /// `decode_split`'s first step for a scan that has the keys of the rows its probe's table
    /// has a candidate for (`keyed`): those rows of the run, found by their own keys, into
    /// `whole`. The others are false (`DROP`) with no column of theirs read: each has a key
    /// column the table lacks, so the probe would drop it, and the filter raises no error
    /// (`keyed_fits`). A run without one of them, most of a selective probe's, costs a compare
    /// of its last row's key. (The rows found go on through `decode_split`'s second step, its
    /// one call of `cols::decode_cols_only`: a second call left it out of line, +0.3% on the
    /// scans that split.)
    #[inline(never)]
    fn keyed_whole(&mut self, b: &RowBatch, rows: std::ops::Range<usize>) {
        let n = rows.len();
        self.whole.clear();
        if let Some(set) = self.keyed.as_deref() {
            set.in_run(&mut self.kat, n, |r| b.key(rows.start + r), &mut self.whole);
        }
        KEYED_PASSED.fetch_add((n - self.whole.len()) as u64, std::sync::atomic::Ordering::Relaxed);
        self.odd.clear();
        self.odd.resize(n, false);
    }

    /// `decode` in two steps (`split`): the columns up to the probe's, then for the rows
    /// whose key may have a candidate (or that the batch can't tell) the rest; the others
    /// are false (`DROP`): they would be dropped by the filter or by the probe, and the
    /// filter raises no error. False: nothing done (the first step's decode failed, or the
    /// rows mostly have candidates: `split` dropped), `decode` reads them as before. With
    /// `keyed` the first step is `keyed_whole`'s.
    #[inline(never)]
    fn decode_split(&mut self, b: &RowBatch, rows: std::ops::Range<usize>) -> bool {
        use super::vector::Tri;
        use crate::storage::cols::ColData;
        let n = rows.len();
        if self.keyed.is_some() {
            self.keyed_whole(b, rows.clone());
        } else {
            let (Some(pre), Some(kc), Some(p)) = (self.split.as_deref(), self.plan.probe, self.probe) else { return false };
            if crate::storage::cols::decode_cols(b, rows.clone(), pre, self.types, &self.missing, &mut self.cols).is_err() {
                return false;
            }
            // (Rows the first step can't tell: read whole, the batch or the row path decides.)
            self.odd.clear();
            self.odd.resize(n, false);
            for r in &self.cols.ext {
                self.odd[*r as usize] = true;
            }
            for c in self.cols.cols.iter().flatten() {
                for (r, _) in &c.odd {
                    self.odd[*r as usize] = true;
                }
            }
            self.whole.clear();
            let t = &p.built;
            let maybe = |x: i64| !t.int_span(x).is_some_and(|s| s.1 == 0);
            match self.cols.cols.get(kc).and_then(Option::as_ref).map(|c| (&c.data, &c.nulls)) {
                Some((ColData::I32(v), nulls)) => self.whole.extend((0..n as u32).filter(|&r| {
                    let r = r as usize;
                    self.odd[r] || (!nulls[r] && maybe(v[r] as i64))
                })),
                Some((ColData::I64(v), nulls)) => self.whole.extend((0..n as u32).filter(|&r| {
                    let r = r as usize;
                    self.odd[r] || (!nulls[r] && maybe(v[r]))
                })),
                _ => return false,
            }
            {
                use std::sync::atomic::Ordering::Relaxed;
                self.vp.split_seen.fetch_add(n as u64, Relaxed);
                self.vp.split_whole.fetch_add(self.whole.len() as u64, Relaxed);
                SPLIT_PASSED.fetch_add((n - self.whole.len()) as u64, Relaxed);
                if !self.vp.splits() {
                    self.split = None;
                }
            }
        }
        self.odd.fill(false);
        if crate::storage::cols::decode_cols_only(b, rows, &self.whole, &self.plan.need, self.types, &self.missing, &mut self.cols).is_ok() {
            for r in &self.cols.ext {
                self.odd[*r as usize] = true;
            }
            for c in self.cols.cols.iter().flatten() {
                for (r, _) in &c.odd {
                    self.odd[*r as usize] = true;
                }
            }
        } else {
            for &r in &self.whole {
                self.odd[r as usize] = true;
            }
        }
        self.sel.clear();
        self.sel.extend(self.whole.iter().copied().filter(|r| !self.odd[*r as usize]));
        self.tri.clear();
        self.tri.resize(n, Tri::F);
        for &r in &self.whole {
            self.tri[r as usize] = Tri::T;
        }
        if let Some(f) = &self.plan.filter {
            f.eval(&self.cols, &self.sel, &mut self.tri);
        }
        self.live_set = false;
        true
    }

    /// `decode` of rows of column blocks left unmade (`lazy`, storage format 5): their columns
    /// copied from the blocks (`cols::decode_cols_lazy`). (Its own function: `decode`
    /// compiles as before format 5.)
    #[inline(never)]
    fn decode_lazy(&mut self, b: &RowBatch, lazy: &LazyRows, rows: std::ops::Range<usize>) {
        use super::vector::Tri;
        if self.split.is_some() && self.decode_lazy_split(b, lazy, rows.clone()) {
            return;
        }
        let n = rows.len();
        self.odd.clear();
        self.odd.resize(n, true);
        if crate::storage::cols::decode_cols_lazy(lazy, rows, &self.plan.need, self.types, &self.missing, &mut self.cols).is_ok() {
            self.odd.fill(false);
            for c in self.cols.cols.iter().flatten() {
                for (r, _) in &c.odd {
                    self.odd[*r as usize] = true;
                }
            }
        }
        self.sel.clear();
        self.sel.extend((0..n as u32).filter(|r| !self.odd[*r as usize]));
        self.tri.clear();
        self.tri.resize(n, Tri::T);
        if let Some(f) = &self.plan.filter {
            f.eval(&self.cols, &self.sel, &mut self.tri);
        }
        self.live_set = false;
    }

    /// `decode_split` of rows of column blocks (`decode_lazy`): the columns up to the probe's
    /// copied from the blocks, then the others for the rows whose key may have a candidate (or
    /// that the batch can't tell) alone (`decode_cols_lazy_only`), which go to the filter and
    /// on; the others are false (`DROP`), never made. With the probe's keys' rows (`keyed`),
    /// the rows that go on are those, found by the batch's keys (`keyed_whole`), and nothing
    /// of the others is read. False: nothing done.
    #[inline(never)]
    fn decode_lazy_split(&mut self, b: &RowBatch, lazy: &LazyRows, rows: std::ops::Range<usize>) -> bool {
        use crate::storage::cols::ColData;
        let (Some(pre), Some(kc), Some(p)) = (self.split.as_deref(), self.plan.probe, self.probe) else { return false };
        let n = rows.len();
        if self.keyed.is_some() {
            self.keyed_whole(b, rows.clone());
            return self.decode_lazy_whole(lazy, rows);
        }
        if crate::storage::cols::decode_cols_lazy(lazy, rows.clone(), pre, self.types, &self.missing, &mut self.cols).is_err() {
            return false;
        }
        self.odd.clear();
        self.odd.resize(n, false);
        for c in self.cols.cols.iter().flatten() {
            for (r, _) in &c.odd {
                self.odd[*r as usize] = true;
            }
        }
        self.whole.clear();
        let t = &p.built;
        let maybe = |x: i64| !t.int_span(x).is_some_and(|s| s.1 == 0);
        match self.cols.cols.get(kc).and_then(Option::as_ref).map(|c| (&c.data, &c.nulls)) {
            Some((ColData::I32(v), nulls)) => self.whole.extend((0..n as u32).filter(|&r| {
                let r = r as usize;
                self.odd[r] || (!nulls[r] && maybe(v[r] as i64))
            })),
            Some((ColData::I64(v), nulls)) => self.whole.extend((0..n as u32).filter(|&r| {
                let r = r as usize;
                self.odd[r] || (!nulls[r] && maybe(v[r]))
            })),
            _ => return false,
        }
        {
            use std::sync::atomic::Ordering::Relaxed;
            self.vp.split_seen.fetch_add(n as u64, Relaxed);
            self.vp.split_whole.fetch_add(self.whole.len() as u64, Relaxed);
            SPLIT_PASSED.fetch_add((n - self.whole.len()) as u64, Relaxed);
            if !self.vp.splits() {
                self.split = None;
            }
        }
        self.decode_lazy_whole(lazy, rows)
    }

    /// `decode_lazy_split`'s second step: the columns of the rows that go on (`whole`) alone,
    /// from their blocks, then the filter over them; the others false (`DROP`).
    fn decode_lazy_whole(&mut self, lazy: &LazyRows, rows: std::ops::Range<usize>) -> bool {
        use super::vector::Tri;
        let n = rows.len();
        // (The other columns of the rows that go on alone.)
        self.odd.fill(false);
        match crate::storage::cols::decode_cols_lazy_only(lazy, rows, &self.whole, &self.plan.need, self.types, &self.missing, &mut self.cols) {
            Ok(()) => {
                for c in self.cols.cols.iter().flatten() {
                    for (r, _) in &c.odd {
                        self.odd[*r as usize] = true;
                    }
                }
            }
            Err(_) => {
                for &r in &self.whole {
                    self.odd[r as usize] = true;
                }
            }
        }
        self.sel.clear();
        self.sel.extend(self.whole.iter().copied().filter(|r| !self.odd[*r as usize]));
        self.tri.clear();
        self.tri.resize(n, Tri::F);
        for &r in &self.whole {
            self.tri[r as usize] = Tri::T;
        }
        if let Some(f) = &self.plan.filter {
            f.eval(&self.cols, &self.sel, &mut self.tri);
        }
        self.live_set = false;
        true
    }

    /// `decode` of `n` rows for a plan that reads no column and has no filter (count(*)'s):
    /// nothing of the rows is read, every one decided. (Apart from `decode`: its loop is the
    /// scans' hot one.)
    #[inline(never)]
    fn decode_none(&mut self, n: usize) {
        use super::vector::Tri;
        self.odd.clear();
        self.odd.resize(n, false);
        self.cols.len = n;
        self.cols.cols.iter_mut().for_each(|c| *c = None);
        self.cols.ext.clear();
        self.sel.clear();
        self.sel.extend(0..n as u32);
        self.tri.clear();
        self.tri.resize(n, Tri::T);
        self.live_set = false;
    }

    /// Whether the plan reads nothing of the rows and the batch aggregates them all whatever
    /// they hold, so its rows can be counted alone (`Reader::next_count`): no filter, probe or
    /// group key, every aggregate a count(*) whose state is a count. `Partials::batch_run` then
    /// refuses no run (its refusals are other arguments' and states', a key's, a sum's
    /// overflow), nor `batch_row` a row (count(*)'s value is a constant).
    fn counts(&self, spec: &super::partial::Spec) -> bool {
        use super::partial::Partial;
        let p = &self.plan;
        self.agg
            && !p.reads
            && p.filter.is_none()
            && p.probe.is_none()
            && p.keys.is_empty()
            && spec.words.is_none()
            && p.args.len() == spec.aggs.len()
            && p.args.iter().zip(&spec.aggs).all(|(a, (_, _, st))| matches!((a, st), (super::vector::AggArg::Star, Partial::Count(_))))
    }

    /// Whether the scan's rows are read for their values alone, none for its key (`Reader::
    /// keyless`): no key column, computed value, raw row, bounded sort or projection, no stage,
    /// probe or probe's keys, not an index-only scan. A row the row path takes reads its key only
    /// for a value stored out of line (`Lazy`: `toast::value_key`), and such a row comes with its
    /// key (`sst::Block::run_values`).
    fn keyless(&self, d: &Decode) -> bool {
        !d.with_key
            && d.ios.is_none()
            && d.stages.is_empty()
            && d.keyed.is_none()
            && d.extra.is_empty()
            && d.raw.is_empty()
            && d.need_raw.is_none()
            && d.topk.is_none()
            && d.ahead.is_none()
            && d.proj.is_none()
            && self.probe.is_none()
            && self.join.is_none()
            && self.split.is_none()
    }

    /// `live` for the run `decode` decoded (made only where read: `aggregate`, `eval_nums`).
    fn fill_live(&mut self) {
        use super::vector::Tri;
        if !self.live_set {
            self.live.clear();
            // (Without a filter every selected row is true: `decode` left them so.)
            match self.plan.filter.is_some() || self.tri.iter().any(|t| *t != Tri::T) {
                false => self.live.extend_from_slice(&self.sel),
                true => self.live.extend(self.sel.iter().copied().filter(|r| self.tri[*r as usize] == Tri::T)),
            }
            self.live_set = true;
        }
    }

    /// The run `decode` decoded aggregated into `pa` a batch at a time (`batch_run`):
    /// when every row is one the batch decides (none odd, none the filter leaves to the
    /// row path, no probe) and every argument's numbers make a lane. False: nothing done.
    fn aggregate(&mut self, pa: &mut super::partial::Partials<'_>) -> bool {
        use super::vector::Tri;
        if !self.agg || self.plan.probe.is_some() || self.sel.len() != self.odd.len() || self.tri.contains(&Tri::Out) {
            return false;
        }
        self.fill_live();
        let lanes = self.lanes.get_or_insert_with(|| super::vector::Lanes::new(&self.plan.args));
        lanes.eval(&self.cols, &self.live) && pa.batch_run(&self.plan, &self.cols, &self.live, lanes)
    }

    /// The aggregates' arguments over the rows the filter passes, by row (`batch_row`'s).
    fn eval_nums(&mut self) {
        let n = self.odd.len();
        if self.plan.args.iter().any(|a| matches!(a, super::vector::AggArg::Num(_))) {
            self.fill_live();
            self.nums.resize_with(self.plan.args.len(), Vec::new);
            for (a, v) in self.plan.args.iter().zip(&mut self.nums) {
                if let super::vector::AggArg::Num(k) = a {
                    v.clear();
                    v.resize(n, None);
                    k.eval(&self.cols, &self.live, v);
                }
            }
        }
    }

    /// What decoded row `r` comes to: `DROP` when it gives nothing (the filter rejects it,
    /// or the probe finds no candidate for it), `PASSED` when the scan's whole filter holds
    /// for it (the row path needn't check it again), `ROW` when the row path decides.
    #[inline]
    fn fate(&self, r: usize) -> u8 {
        use super::vector::Tri;
        if self.odd[r] {
            return ROW;
        }
        match self.tri[r] {
            Tri::F | Tri::N => DROP,
            Tri::T if self.probe.is_some_and(|p| self.plan.misses(p, &self.cols, r)) => DROP,
            Tri::T if self.plan.filter.is_some() => PASSED,
            Tri::T | Tri::Out => ROW,
        }
    }

    /// What each row of `rows` comes to (`fate`), into `skip` (`Reader::next_row_with`).
    fn mark(&mut self, b: &RowBatch, lazy: Option<&LazyRows>, rows: std::ops::Range<usize>, skip: &mut Vec<u8>) {
        match lazy {
            Some(l) if !l.is_empty() => self.decode_lazy(b, l, rows.clone()),
            _ => self.decode(b, rows.clone()),
        }
        self.fates(skip);
        let n = skip.iter().filter(|s| **s == DROP).count();
        self.off = !self.worth(rows.len(), n as u64);
    }

    /// What each row of the run `decode` decoded comes to (`fate`), into `skip`, a column
    /// at a time.
    fn fates(&self, skip: &mut Vec<u8>) {
        use super::vector::Tri;
        let n = self.odd.len();
        skip.clear();
        match self.probe {
            // (`fate` without a probe: one pass over the outcomes.)
            None => {
                let pass = if self.plan.filter.is_some() { PASSED } else { ROW };
                skip.extend(self.odd.iter().zip(&self.tri).map(|(&odd, &t)| match (odd, t) {
                    (true, _) | (false, Tri::Out) => ROW,
                    (false, Tri::F | Tri::N) => DROP,
                    (false, Tri::T) => pass,
                }));
            }
            // (With a probe of an integer column: its misses a column at a time, the key's
            // filter first, `Built::int_span`.)
            Some(p) => {
                use crate::storage::cols::ColData;
                let pass = if self.plan.filter.is_some() { PASSED } else { ROW };
                let key = self.plan.probe.and_then(|c| self.cols.cols.get(c)?.as_ref());
                let miss = |x: i64| p.built.int_span(x).is_some_and(|s| s.1 == 0);
                let fate = |odd: bool, t: Tri, null: bool, x: i64| match (odd, t) {
                    (true, _) | (false, Tri::Out) => ROW,
                    (false, Tri::F | Tri::N) => DROP,
                    (false, Tri::T) if null || miss(x) => DROP,
                    (false, Tri::T) => pass,
                };
                match key.map(|c| (&c.data, &c.nulls)) {
                    Some((ColData::I32(v), nulls)) => skip.extend((0..n).map(|r| fate(self.odd[r], self.tri[r], nulls[r], v[r] as i64))),
                    Some((ColData::I64(v), nulls)) => skip.extend((0..n).map(|r| fate(self.odd[r], self.tri[r], nulls[r], v[r]))),
                    _ => skip.extend((0..n).map(|r| self.fate(r))),
                }
            }
        }
    }
}

/// A fill's row as a `Pre` marked it: left to the row path, dropped, or passed by the
/// scan's whole filter.
const ROW: u8 = 0;
const DROP: u8 = 1;
const PASSED: u8 = 2;

/// A chunk's rows by reference, `left` more at most (an inline scan's slice of it), the
/// batch kept from slice to slice.
struct Reader<'c> {
    src: &'c mut Source,
    batch: &'c mut RowBatch,
    cur: Option<(Vec<u8>, bytes::Bytes)>,
    left: usize,
    /// The chunk has no row left.
    done: bool,
    /// What each row of `batch` from `skip_from` on comes to (`Pre::fate`).
    skip: Vec<u8>,
    skip_from: usize,
    /// The batch's rows of column blocks left unmade (storage format 5: a fill whose source
    /// has them, `FillRows::lazy`): `Pre` decodes their columns from the blocks; a row is
    /// made before it is read by index (`LazyRows::make`). None: every row is made.
    lazy: Option<Box<LazyRows>>,
    /// The columns its rows are read for (`Decode::need`, set where `lazy` is): rows of column
    /// blocks are made of these alone, the others NULL (None: whole).
    mask: Option<Arc<[bool]>>,
    /// The probe's keys, when known (`Decode::keyed`): the fill reads their rows (`KeyWant`).
    want: Option<Box<KeyWant>>,
    /// Rows the fill passed, not handed, before the rows read so far (`credit`): the chunk's
    /// loop reads it while a row borrows the reader.
    passed: std::rc::Rc<std::cell::Cell<u64>>,
    /// Its reader reads the rows' values and no key (`Pre::keyless`): fills leave a row block's
    /// keys unmade (`FillRows::fill_values`).
    keyless: bool,
}

impl Drop for Reader<'_> {
    /// The rows left unmade made: the batch is read on by the next reader of the chunk.
    fn drop(&mut self) {
        if let Some(l) = &mut self.lazy
            && !l.is_empty()
        {
            let from = self.batch.pos();
            l.make_cols(self.batch, from, &|_| true, self.mask.as_deref());
        }
    }
}

/// A reader's fill leaving the rows of column blocks unmade: all of the batch's rows or none
/// (a batch with others, a memtable's or an L0 file's among them, has its rows made: the
/// columns of unmade rows are copied from their blocks only where every row is one,
/// `cols::decode_cols_lazy`).
#[cold]
#[inline(never)]
fn fill_lazy(f: &mut Box<dyn FillRows>, batch: &mut RowBatch, lazy: &mut LazyRows, mask: Option<&[bool]>) -> Result<()> {
    lazy.clear();
    let r = f.fill_lazy(batch, lazy, FILL);
    // (Rows of other keys the fill passed over, `fill_wants`: told to the key set now, before
    // the chunk's end is, so the scan's end finds them all.)
    if lazy.wants() {
        // (Placed: counted where they lie, the reader's log's, which counts them in
        // `KEYED_PASSED` too: `log_gaps`.)
        let n = match lazy.placed() {
            true => lazy.take_passed(),
            false => {
                let n = lazy.report_passed();
                KEYED_PASSED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                n
            }
        };
        KEYED_BLOCK_PASSED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    if !lazy.is_empty() && lazy.rows() != batch.len() {
        lazy.make_cols(batch, 0, &|_| true, mask);
    }
    r
}

/// A lazy reader's columns told to its fill (`FillRows::read_cols`: an index chunk's fetches
/// make rows of those). (Out of line: `Reader::for_decode` stays inlined in the workers' loop.)
#[cold]
#[inline(never)]
fn fill_reads(src: &mut Source, mask: &Option<Arc<[bool]>>) {
    if let Source::Fill(f) = src {
        f.read_cols(mask.clone());
    }
}

/// A lazy reader of an aggregating scan whose probe's keys were read from an index (`Decode::
/// keyed`) tells its fill it wants the rows of those keys alone, where the fill can pass the
/// others over (`FillRows::keyed`: a store scan of column blocks, by their key columns). The
/// rows it passes over are the ones `Pre::keyed_whole` drops: read all the same, told to the
/// key set at each fill (`fill_lazy`) and counted at the scan's end (`ParScan::trailing`),
/// where every row of the scan is read whatever is above it (an aggregate's input,
/// `Decode::spec`). A scan whose rows go on one by one is read as far as its consumer takes
/// them (a LIMIT), each row counted with those dropped before it: its fill notes the rows it
/// passes over where they lie (`LazyRows::want_placed`), the reader logs them (`log_gaps`)
/// and counts them as it reaches the row after them (`Reader::credit`); a worker's chunk's
/// reader only (an inline slice's reader is
/// dropped with its batch's rows left, an index-only scan's reader counts no row dropped).
#[cold]
#[inline(never)]
fn fill_wants(scan: &mut Reader<'_>, d: &Decode) {
    let whole = scan.left == usize::MAX;
    let Some(lazy) = &mut scan.lazy else { return };
    if !lazy.wants()
        && let (Source::Fill(f), Some(set)) = (&*scan.src, &d.keyed)
        && f.keyed()
    {
        match (&d.spec, whole && d.ios.is_none() && d.ahead.is_none()) {
            (Some(_), _) => lazy.want(set.clone()),
            (None, true) => lazy.want_placed(set.clone()),
            (None, false) => {}
        }
    }
}

/// The rows a fill of column blocks passed over where they lie (`LazyRows::want_placed`) into
/// the reader's log (`KeyWant`, a format 4 fill's by its keys too): counted as the reader
/// reaches the row after them (`Reader::credit`).
#[cold]
#[inline(never)]
fn log_gaps(lazy: &LazyRows, want: &mut Option<Box<KeyWant>>) {
    use crate::storage::batch::WantKeys;
    if let Some(w) = want {
        for &(at, n) in lazy.gaps() {
            w.passed(n as u64, at as usize);
        }
    }
}

/// After `Pre::mark` of the rows from `from` on: those it doesn't drop made (all of them
/// when it turned itself off, `off`: the row path reads every row after).
#[cold]
#[inline(never)]
fn make_marked(lazy: &mut LazyRows, batch: &mut RowBatch, from: usize, skip: &[u8], off: bool, keep_passed: bool, mask: Option<&[bool]>) {
    lazy.make_cols_with(batch, from, |i| off || skip.get(i - from).is_none_or(|f| *f != DROP && !(keep_passed && *f == PASSED)), mask);
}

impl<'c> Reader<'c> {
    fn new(src: &'c mut Source, batch: &'c mut RowBatch, left: usize) -> Reader<'c> {
        let lazy = match &*src {
            Source::Fill(f) if f.lazy() => Some(Box::default()),
            _ => None,
        };
        Reader { src, batch, cur: None, left, done: false, skip: Vec::new(), skip_from: 0, lazy, mask: None, want: None, passed: Default::default(), keyless: false }
    }

    /// The reader of `d`'s rows: rows of column blocks it leaves unmade are made of the columns
    /// `d` reads alone (`Decode::need`: its row path reads no other from the bytes).
    fn for_decode(mut self, d: &Decode) -> Self {
        if self.lazy.is_some() {
            self.mask = d.need.clone();
            fill_reads(self.src, &self.mask);
            fill_wants(&mut self, d);
        }
        // (A probe's keys known: the fill reads the rows of those, the others passed and
        // counted, not pushed. Not of column blocks: `fill_lazy` reads them its own way, and
        // where it notes the rows it passes where they lie (`LazyRows::want_placed`), the log
        // here counts them (`log_gaps`).)
        if (self.lazy.is_none() || self.lazy.as_deref().is_some_and(LazyRows::placed))
            && let Some(k) = &d.keyed
        {
            self.want = Some(Box::new(KeyWant { set: k.clone(), a: 0, log: Vec::new(), head: 0 }));
        }
        self
    }

    /// The count of rows the fill passed for the reader (`KeyWant`), read all the same: the
    /// chunk's loop takes it into its rows read.
    fn passed(&self) -> std::rc::Rc<std::cell::Cell<u64>> {
        self.passed.clone()
    }

    /// The rows the fill passed before the batch's row `upto` (every one: None) counted
    /// (`passed`): a row reached, the batch done, the reader done.
    #[inline(always)]
    fn credit(want: &mut Option<Box<KeyWant>>, passed: &std::cell::Cell<u64>, upto: Option<usize>) {
        if let Some(w) = want {
            w.credit(upto, passed);
        }
    }

    /// Every row the fill passed counted (`credit`), at the chunk's end or the slice's.
    fn credit_all(&mut self) {
        Self::credit(&mut self.want, &self.passed, None);
    }

    /// The fill of the batch, by the probe's keys when they're known (`want`).
    #[inline(always)]
    fn fill_one(f: &mut Box<dyn FillRows>, batch: &mut RowBatch, want: &mut Option<Box<KeyWant>>, keyless: bool) -> Result<()> {
        match want {
            None if keyless => f.fill_values(batch, FILL),
            None => f.fill(batch, FILL),
            Some(w) => f.fill_keyed(batch, FILL, &mut **w),
        }
    }

    /// Whether the rows come a batch at a time (`next_run`).
    fn fills(&self) -> bool {
        matches!(self.src, Source::Fill(_))
    }

    /// The next run of a fill's rows, as positions in `batch` (all of the batch's left, up
    /// to `left`), the cursor past them. None: no row left, or a source of single rows.
    fn next_run(&mut self) -> Option<Result<std::ops::Range<usize>>> {
        let Source::Fill(f) = &mut *self.src else { return None };
        if self.left == 0 || self.done {
            return None;
        }
        if self.batch.remaining() == 0 {
            Self::credit(&mut self.want, &self.passed, None);
            self.batch.clear();
            let r = match &mut self.lazy {
                None => Self::fill_one(f, self.batch, &mut self.want, self.keyless),
                Some(l) => fill_lazy(f, self.batch, l, self.mask.as_deref()),
            };
            if let Err(e) = r {
                return Some(Err(e));
            }
            if self.batch.is_empty() {
                self.done = true;
                return None;
            }
        }
        let start = self.batch.pos();
        let n = self.batch.remaining().min(self.left);
        Self::credit(&mut self.want, &self.passed, Some(start + n - 1));
        self.left -= n;
        for _ in 0..n {
            self.batch.advance();
        }
        Some(Ok(start..start + n))
    }

    /// Whether `next_count` may give the next runs: a fill read a batch at a time, all of it
    /// taken (no row of it left, unmade or not), by no key. Of column blocks too (`Scan::
    /// fill_count_cols`), from a source that may count after its lazy fills (`FillRows::
    /// counts_after_lazy`): the lazy rows still note the taken batch's runs until the next fill,
    /// and `next_count` clears them.
    fn can_count(&self) -> bool {
        matches!(&*self.src, Source::Fill(f) if self.lazy.is_none() || f.counts_after_lazy()) && self.want.is_none() && self.batch.remaining() == 0
    }

    /// `next_run` for a reader that reads nothing of the rows (`Pre::counts`): how many, none
    /// of them in `batch` (`FillRows::fill_count`), as a run of that length.
    fn next_count(&mut self) -> Option<Result<std::ops::Range<usize>>> {
        let Source::Fill(f) = &mut *self.src else { return None };
        if self.left == 0 || self.done {
            return None;
        }
        // (The runs of the batch taken before the count began: none of its rows is left.)
        if let Some(l) = self.lazy.as_deref_mut() {
            l.clear();
        }
        let n = match f.fill_count(self.batch, self.left.min(COUNT_FILL)) {
            Ok(n) => n,
            Err(e) => return Some(Err(e)),
        };
        if n == 0 {
            self.done = true;
            return None;
        }
        self.left -= n;
        Some(Ok(0..n))
    }

    /// `next_row` of a reader of column blocks' rows without `Pre` (storage format 5,
    /// `run_rows_cols`): the row's key, and a row of a column block decoded from its columns
    /// into `out` (`Decode::row_cols`; None), never made; any other row's bytes.
    fn next_col_row(&mut self, d: &Decode, out: &mut Row, scratch: &mut Vec<u8>) -> Option<Result<(&[u8], Option<&[u8]>)>> {
        if self.left == 0 {
            return None;
        }
        let Source::Fill(f) = &mut *self.src else { return None };
        let l = self.lazy.as_deref_mut()?;
        if self.batch.remaining() == 0 {
            Self::credit(&mut self.want, &self.passed, None);
            self.batch.clear();
            let r = fill_lazy(f, self.batch, l, self.mask.as_deref());
            if l.placed() {
                log_gaps(l, &mut self.want);
            }
            if let Err(e) = r {
                return Some(Err(e));
            }
            if self.batch.is_empty() {
                self.done = true;
                return None;
            }
        }
        let i = self.batch.pos();
        Self::credit(&mut self.want, &self.passed, Some(i));
        self.left -= 1;
        self.batch.advance();
        let key = self.batch.key(i);
        Some(match l.row_of(i) {
            Some((blk, row)) => d.row_cols(key, blk, row, out, scratch, None).map(|_| (key, None)),
            None => Ok((key, Some(self.batch.get(i).1))),
        })
    }

    /// `next_col_row` for `run_rows_proj_cols` (storage format 5): a column block's row left
    /// unmade handed to `unmade` as its block and row (None after it), never made; any other
    /// row's key and bytes.
    #[inline(always)]
    fn next_col_proj(&mut self, unmade: &mut impl FnMut(&crate::storage::sst::Block, u32) -> Result<()>) -> Option<Result<(&[u8], Option<&[u8]>)>> {
        if self.left == 0 {
            return None;
        }
        let Source::Fill(f) = &mut *self.src else { return None };
        let l = self.lazy.as_deref_mut()?;
        if self.batch.remaining() == 0 {
            Self::credit(&mut self.want, &self.passed, None);
            self.batch.clear();
            let r = fill_lazy(f, self.batch, l, self.mask.as_deref());
            if l.placed() {
                log_gaps(l, &mut self.want);
            }
            if let Err(e) = r {
                return Some(Err(e));
            }
            if self.batch.is_empty() {
                self.done = true;
                return None;
            }
        }
        let i = self.batch.pos();
        Self::credit(&mut self.want, &self.passed, Some(i));
        self.left -= 1;
        self.batch.advance();
        let key = self.batch.key(i);
        Some(match l.row_of(i) {
            Some((blk, row)) => unmade(blk, row).map(|_| (key, None)),
            None => Ok((key, Some(self.batch.get(i).1))),
        })
    }

    fn next_row(&mut self) -> Option<Result<(&[u8], &[u8])>> {
        self.next_row_with::<false>(None, &mut 0, &mut false, &mut None)
    }

    /// `next_row`, a fill's rows first offered a batch at a time to `pre` (`Pre`): the
    /// rows it drops are passed over, counted in `skipped`; `passed`: the row returned
    /// passed the scan's whole filter there.
    /// `C` (storage format 5, `run_rows_in::<true>`): a row of a column block `pre` passed is
    /// left unmade (`make_marked`) and handed out as its block and row in `col`, its bytes
    /// empty: the reader decodes it from the block's columns.
    fn next_row_with<const C: bool>(&mut self, mut pre: Option<&mut Pre<'_>>, skipped: &mut u32, passed: &mut bool, col: &mut Option<(Arc<crate::storage::sst::Block>, u32)>) -> Option<Result<(&[u8], &[u8])>> {
        *passed = false;
        if self.left == 0 {
            return None;
        }
        match &mut *self.src {
            Source::Fill(f) => loop {
                if self.batch.remaining() == 0 {
                    Self::credit(&mut self.want, &self.passed, None);
                    self.batch.clear();
                    self.skip.clear();
                    let r = match &mut self.lazy {
                        None => Self::fill_one(f, self.batch, &mut self.want, self.keyless),
                        Some(l) => {
                            let r = fill_lazy(f, self.batch, l, self.mask.as_deref());
                            if l.placed() {
                                log_gaps(l, &mut self.want);
                            }
                            // (Without `Pre` every row is read by index.)
                            if pre.is_none() && !l.is_empty() {
                                l.make_cols(self.batch, 0, &|_| true, self.mask.as_deref());
                            }
                            r
                        }
                    };
                    if let Err(e) = r {
                        return Some(Err(e));
                    }
                    if self.batch.is_empty() {
                        self.done = true;
                        return None;
                    }
                }
                let i = self.batch.pos();
                if let Some(pre) = pre.as_deref_mut() {
                    if !(self.skip_from..self.skip_from + self.skip.len()).contains(&i) {
                        self.skip.clear();
                        self.skip_from = i;
                        pre.mark(self.batch, self.lazy.as_deref(), i..self.batch.len(), &mut self.skip);
                        if let Some(l) = &mut self.lazy
                            && !l.is_empty()
                        {
                            make_marked(l, self.batch, i, &self.skip, pre.off, C, self.mask.as_deref());
                        }
                    }
                    let fate = self.skip[i - self.skip_from];
                    *passed = fate == PASSED;
                    if fate == DROP {
                        // (The run of dropped rows from here passed over at once.)
                        let k = self.skip[i - self.skip_from..].iter().take(self.left).take_while(|f| **f == DROP).count();
                        self.batch.set_pos(i + k);
                        Self::credit(&mut self.want, &self.passed, Some(i + k - 1));
                        self.left -= k;
                        *skipped += k as u32;
                        if self.left == 0 {
                            return None;
                        }
                        continue;
                    }
                }
                Self::credit(&mut self.want, &self.passed, Some(i));
                self.left -= 1;
                self.batch.advance();
                if C && *passed
                    && let Some((blk, row)) = self.lazy.as_deref().and_then(|l| l.row_of(i))
                {
                    *col = Some((blk.clone(), row));
                    return Some(Ok((self.batch.key(i), &[])));
                }
                return Some(Ok(self.batch.get(i)));
            },
            Source::Rows(it) => {
                let Some(r) = it.next() else {
                    self.done = true;
                    return None;
                };
                self.left -= 1;
                Some(r.map(|kv| {
                    let (k, v) = self.cur.insert(kv);
                    (&k[..], &v[..])
                }))
            }
        }
    }
}

/// A chunk of a secondary index's entries (or a bitmap heap scan's row keys: entries with
/// the data key as their value) as the rows they point at, in their order, fetched from the
/// store a batch at a time at the statement's snapshot (`Txn::store_reader`; None: an
/// index-only scan's, the entry key standing in for the row). A fill (`FillRows`): the rows
/// go into the scan's batch by reference, so the batch kernels take them as a table's.
pub struct IndexChunk {
    entries: Entries,
    pub fetch: Option<(Arc<crate::storage::Store>, u64)>,
    /// An entry's error, after the rows of the entries before it went out.
    err: Option<Error>,
    done: bool,
    /// The fetch's scratch: the entries, a dense range's rows.
    ents: RowBatch,
    rows: RowBatch,
    /// `rows`' rows of column blocks left unmade (storage format 5: `fill_lazy`).
    lz: LazyRows,
    /// The columns the reader reads (`FillRows::read_cols`): rows fetched by key are made of
    /// those alone.
    mask: Option<Arc<[bool]>>,
    /// An index-only scan of a modelled heap's index: each entry taken as PostgreSQL's
    /// index-only scan takes it (`sizing::IosVis`: a page not all-visible is a heap fetch).
    pub vis: Option<super::sizing::IosVis>,
    /// Pending estimated heap pages reached by these fetches.
    pub(super) pages: Option<Arc<super::sizing::EstIndexPages>>,
    /// `fill_count` passed the test pause's point for this fill (`pause_index_only_after`):
    /// its fill's `fetch_in` doesn't stop there again.
    paused: bool,
}

/// Where a chunk's entries come from.
enum Entries {
    /// An index's entries (its key, the row's data key as the value), a batch at a time.
    Scan(Box<TxnScan>),
    /// The rows' data keys, `keys[run]`.
    Keys(Arc<[Vec<u8>]>, std::ops::Range<usize>),
}

/// Index entries a chunk's rows are fetched for at a time.
const FETCH: usize = 256;

/// A test's pause of a modelled heap's index-only scan read in parallel (`IndexChunk::vis`):
/// its chunks wait before their first entries until released, to have another session write
/// after the scan's snapshot and before it reaches any page (`pause_index_only`).
static IOS_PAUSE_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The fills the armed pause lets go by before it stops one (`pause_index_only_after`).
static IOS_PAUSE_SKIP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// For tests: index entries an index-only chunk counted without making them (`IndexChunk::
/// fill_count`).
#[doc(hidden)]
pub static ROWS_COUNTED_FROM_INDEX: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static IOS_PAUSE: std::sync::Mutex<(Option<std::sync::mpsc::Sender<()>>, bool)> = std::sync::Mutex::new((None, false));
static IOS_RESUME: std::sync::Condvar = std::sync::Condvar::new();

/// For tests: the next modelled heap's index-only scan read in parallel stops before its
/// chunks read anything; a message on the channel says it has, `resume_index_only` lets it
/// go on.
#[doc(hidden)]
pub fn pause_index_only() -> std::sync::mpsc::Receiver<()> {
    pause_index_only_after(0)
}

/// `pause_index_only`, the scan's chunks first reading `fills` batches of entries in all (a
/// count's fills too, `IndexChunk::fill_count`): it stops between two fills.
#[doc(hidden)]
pub fn pause_index_only_after(fills: u32) -> std::sync::mpsc::Receiver<()> {
    IOS_PAUSE_SKIP.store(fills, std::sync::atomic::Ordering::Release);
    let (reached, rx) = std::sync::mpsc::channel();
    *IOS_PAUSE.lock().unwrap_or_else(|e| e.into_inner()) = (Some(reached), false);
    IOS_PAUSE_ARMED.store(true, std::sync::atomic::Ordering::Release);
    rx
}

#[doc(hidden)]
pub fn resume_index_only() {
    let mut g = IOS_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
    g.1 = true;
    IOS_PAUSE_ARMED.store(false, std::sync::atomic::Ordering::Release);
    IOS_RESUME.notify_all();
}

/// `pause_index_only`'s point, before a chunk's first entries.
#[cold]
#[inline(never)]
fn ios_pause() {
    use std::sync::atomic::Ordering::{AcqRel, Acquire};
    if IOS_PAUSE_SKIP.try_update(AcqRel, Acquire, |n| n.checked_sub(1)).is_ok() {
        return;
    }
    let mut g = IOS_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(reached) = g.0.take() {
        let _ = reached.send(());
    }
    while !g.1 {
        g = IOS_RESUME.wait(g).unwrap_or_else(|e| e.into_inner());
    }
}

impl IndexChunk {
    pub fn new(entries: TxnScan, fetch: Option<(Arc<crate::storage::Store>, u64)>) -> IndexChunk {
        IndexChunk::with(Entries::Scan(Box::new(entries)), fetch)
    }

    /// The rows stored under `keys[run]` (in that order; the invisible ones left out).
    pub fn keyed(keys: Arc<[Vec<u8>]>, run: std::ops::Range<usize>, fetch: (Arc<crate::storage::Store>, u64)) -> IndexChunk {
        IndexChunk::with(Entries::Keys(keys, run), Some(fetch))
    }

    fn with(entries: Entries, fetch: Option<(Arc<crate::storage::Store>, u64)>) -> IndexChunk {
        IndexChunk { entries, fetch, err: None, done: false, ents: RowBatch::default(), rows: RowBatch::default(), lz: LazyRows::default(), mask: None, vis: None, pages: None, paused: false }
    }

    /// The rows of the next `FETCH` entries into `b`, in the entries' order.
    fn fetch_into(&mut self, b: &mut RowBatch) -> Result<()> {
        self.fetch_in::<false>(b, None)
    }

    /// `fetch_into`; `L` (with `lazy`): a dense range's rows of column blocks (storage format 5)
    /// into `b` unmade, noted in `lazy`.
    #[inline(always)]
    fn fetch_in<const L: bool>(&mut self, b: &mut RowBatch, mut lazy: Option<&mut LazyRows>) -> Result<()> {
        let IndexChunk { entries, fetch, err, done, ents, rows, lz, mask, vis, pages, paused } = self;
        let first = b.len();
        ents.clear();
        // (Each entry's data key, in the entries' order.)
        let ds: Vec<&[u8]> = match entries {
            Entries::Scan(scan) => {
                if vis.is_some() && IOS_PAUSE_ARMED.load(std::sync::atomic::Ordering::Relaxed) && !std::mem::take(paused) {
                    ios_pause();
                }
                while ents.len() < FETCH {
                    let n = ents.len();
                    if let Err(e) = scan.fill_batch(ents, FETCH - n) {
                        *done = true;
                        *err = Some(e);
                        break;
                    }
                    if ents.len() == n {
                        *done = true;
                        break;
                    }
                }
                (0..ents.len()).map(|i| ents.get(i).1).collect()
            }
            Entries::Keys(keys, run) => {
                let end = (run.start + FETCH).min(run.end);
                let ds = keys[run.start..end].iter().map(|k| &k[..]).collect();
                run.start = end;
                *done = run.start >= run.end;
                ds
            }
        };
        match &*fetch {
            None => {
                if let Some(vis) = vis {
                    vis.entries(&ds);
                }
                // (Rows an index-only scan makes from its entries, as `index_row` counts.)
                super::scan::ROWS_FROM_INDEX_ENTRIES.fetch_add(ents.len() as u64, std::sync::atomic::Ordering::Relaxed);
                for i in 0..ents.len() {
                    let (k, d) = ents.get(i);
                    b.push_copy(d, k);
                }
            }
            Some((store, ts)) if !ds.is_empty() => {
                // (`keys` sorted and without duplicates: an entry's row is at its key's
                // place, found by a search; entries already in their rows' order (a primary
                // key's) are their own places.)
                let sorted = ds.windows(2).all(|w| w[0] < w[1]);
                let mut keys = ds.clone();
                if !sorted {
                    keys.sort_unstable();
                    keys.dedup();
                }
                let place = |e: usize, d: &[u8]| if sorted { Ok(e) } else { keys.binary_search(&d) };
                rows.clear();
                let dense = match L {
                    false => dense_rows(store, &keys, *ts, rows, |it, rows, n| it.fill_batch(rows, n)),
                    true => {
                        lz.clear();
                        dense_rows(store, &keys, *ts, rows, |it, rows, n| it.fill_batch_lazy(rows, n, None, lz))
                    }
                };
                match dense {
                    Err(e) => {
                        *done = true;
                        return Err(e);
                    }
                    Ok(Some(at)) => {
                        for (e, d) in ds.iter().enumerate() {
                            if let Ok(j) = place(e, d)
                                && let Some(i) = at[j]
                            {
                                if L
                                    && let Some(lazy) = lazy.as_deref_mut()
                                    && let Some((blk, row)) = lz.row_of(i as usize)
                                {
                                    let buf = lazy.buf_of(b, blk);
                                    lazy.push(b, d, buf, rows.value_len(i as usize), row);
                                    continue;
                                }
                                match rows.value_in(i as usize) {
                                    (v, Some((buf, off))) => b.push_in(d, buf, off, v.len()),
                                    (v, None) => b.push_copy(d, v),
                                }
                            }
                        }
                    }
                    // (Rows of column blocks left unmade, the reader's columns decoded from their
                    // blocks (`Pre::decode_lazy`), or made of those alone: the reader reads some
                    // columns only (`mask`), so an unmade row's length isn't asked for but to
                    // size its buffer: 1 stands for it.)
                    Ok(None) if L && mask.is_some() && lazy.is_some() => {
                        let lazy = lazy.take().expect("lazy rows");
                        let got = store.point_reader(*ts, false).get_sorted_found(&keys).inspect_err(|_| *done = true)?;
                        for (e, d) in ds.iter().enumerate() {
                            if let Ok(j) = place(e, d) {
                                match &got[j] {
                                    Some(crate::storage::point::Found::Col(blk, row)) => {
                                        let buf = lazy.buf_of(b, blk);
                                        lazy.push(b, d, buf, 1, *row);
                                    }
                                    Some(crate::storage::point::Found::Bytes(v)) => b.push(d, v.clone()),
                                    None => {}
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        let got = store.get_versions(&keys, *ts).inspect_err(|_| *done = true)?;
                        for (e, d) in ds.iter().enumerate() {
                            if let Ok(j) = place(e, d)
                                && let Some((_, Some(v))) = &got[j]
                            {
                                b.push(d, v.clone());
                            }
                        }
                    }
                }
            }
            Some(_) => {}
        }
        if let Some(pages) = pages {
            // Lazy column batches and index-only rows have no heap header.
            pages.mark(b, first, !L && fetch.is_some());
        }
        Ok(())
    }
}

impl FillRows for IndexChunk {
    /// An index-only chunk's entries counted, none made (`Reader::next_count`), where no
    /// entry's data key is needed: no pending estimated pages and either no visibility
    /// model of the heap or every page all-visible
    /// as it watches them, asked at each fill (a page made not all-visible between two fills
    /// is counted as fetches by its entries' keys from that fill on). The entries are those
    /// `fill` makes (the index scan's at the snapshot, `TxnScan::fill_count`), counted as rows
    /// from entries the same. Any other chunk: `fill`, counted.
    fn fill_count(&mut self, b: &mut RowBatch, max: usize) -> Result<usize> {
        use std::sync::atomic::Ordering::Relaxed;
        // (The test pause's point, as `fetch_in`'s: before the fill's entries, so a write
        // between two fills is seen by the second's test of the pages.)
        if self.vis.is_some() && IOS_PAUSE_ARMED.load(Relaxed) && matches!(self.entries, Entries::Scan(_)) {
            ios_pause();
            self.paused = true;
        }
        if self.fetch.is_none()
            && self.err.is_none()
            && !self.done
            && self.pages.is_none()
            && self.vis.as_ref().is_none_or(super::sizing::IosVis::all_visible)
            && let Entries::Scan(scan) = &mut self.entries
        {
            self.paused = false;
            let n = scan.fill_count(b, max)?;
            b.clear();
            self.done = n == 0;
            super::scan::ROWS_FROM_INDEX_ENTRIES.fetch_add(n as u64, Relaxed);
            ROWS_COUNTED_FROM_INDEX.fetch_add(n as u64, Relaxed);
            return Ok(n);
        }
        b.clear();
        self.fill(b, max)?;
        let n = b.len();
        b.clear();
        Ok(n)
    }

    fn fill(&mut self, b: &mut RowBatch, _max: usize) -> Result<()> {
        // (None pushed means done: entries whose rows are all invisible are passed over.)
        let n = b.len();
        while b.len() == n {
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            if self.done {
                break;
            }
            self.fetch_into(b)?;
        }
        Ok(())
    }

    fn lazy(&self) -> bool {
        self.fetch.as_ref().is_some_and(|(s, _)| s.colblocks())
    }

    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, _max: usize) -> Result<()> {
        self.fill_index_lazy(b, lazy)
    }

    fn read_cols(&mut self, mask: Option<Arc<[bool]>>) {
        self.mask = mask;
    }
}

impl IndexChunk {
    /// `fill` leaving a dense range's rows of column blocks unmade (storage format 5).
    #[cold]
    #[inline(never)]
    fn fill_index_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows) -> Result<()> {
        let n = b.len();
        while b.len() == n {
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            if self.done {
                break;
            }
            self.fetch_in::<true>(b, Some(lazy))?;
        }
        Ok(())
    }
}

/// `Store::get_versions` of ascending `keys` of one integer key column close together (an
/// index's entries in its table's order: a primary key's over a bulk load, `scan::dense_keys`),
/// read as the range they span, a batch of rows at a time by reference, instead of a lookup
/// each: the rows read into `rows`, and per key its row's place there (None: no row). None:
/// not such keys.
fn dense_rows(store: &crate::storage::Store, keys: &[&[u8]], ts: u64, rows: &mut RowBatch, mut fill: impl FnMut(&mut crate::storage::Scan, &mut RowBatch, usize) -> Result<()>) -> Result<Option<Vec<Option<u32>>>> {
    if !super::scan::dense_keys(keys.len(), |i| keys[i], false) {
        return Ok(None);
    }
    let end = crate::storage::keys::prefix_end(keys[keys.len() - 1]);
    let mut it = store.scan(keys[0], &end, ts);
    let mut out = Vec::with_capacity(keys.len());
    let mut want = keys.iter().peekable();
    let mut from = rows.len();
    while want.peek().is_some() {
        fill(&mut it, rows, keys.len() - out.len())?;
        if rows.len() == from {
            break;
        }
        for i in from..rows.len() {
            // (Its key alone: a row of a column block may be left unmade, `fill_lazy`.)
            let k = rows.key(i);
            while want.next_if(|w| **w < k).is_some() {
                out.push(None);
            }
            if want.next_if(|w| **w == k).is_some() {
                // (The version's time isn't read: only the row.)
                out.push(Some(i as u32));
            }
            if want.peek().is_none() {
                break;
            }
        }
        from = rows.len();
    }
    out.resize(keys.len(), None);
    Ok(Some(out))
}

impl Decode {
    /// `row_with` (`need`'s columns) of row `row` of column block `blk` (storage format 5),
    /// decoded from the block's columns (`ColDir::decoded`) into `out`, never made into a row's
    /// bytes: a column the row was stored without as its `missing` value.
    /// `leave`: columns left NULL, not decoded. (Inlined in each of its format 5 callers: out of
    /// line once it had two, TPC-H q14 +0.5% with column blocks.)
    #[inline(always)]
    fn row_cols(&self, key: &[u8], blk: &crate::storage::sst::Block, row: u32, out: &mut Row, scratch: &mut Vec<u8>, leave: Option<&[bool]>) -> Result<()> {
        let dir = blk.col_dir().expect("a column block");
        let data = &blk.data()[..];
        let (ncols, stored) = (self.missing.len(), dir.ncols as usize);
        let need = self.need.as_deref();
        out.clear();
        out.reserve(ncols + 1 + self.extra.len() + super::pipe::spare(&self.stages, 0));
        for i in 0..ncols {
            let needed = need.is_none_or(|n| n.get(i).copied().unwrap_or(false)) && leave.is_none_or(|l| !l.get(i).copied().unwrap_or(false));
            out.push(match (needed, i < stored) {
                (false, _) => Value::Null,
                (true, true) => dir.decoded(data, i, row as usize, scratch)?,
                (true, false) => self.missing[i].clone().unwrap_or(Value::Null),
            });
        }
        if self.with_key {
            out.push(Value::Bytea(Arc::from(key)));
        }
        Ok(())
    }

    pub(super) fn row(&self, key: &[u8], bytes: &[u8]) -> Result<Row> {
        self.row_with(key, bytes, self.need.as_ref())
    }

    /// The row of `cols` alone (`Decode::proj`): the columns listed and no other, a column the
    /// row was stored without as its `missing` value (they follow the stored ones).
    fn row_proj(&self, cols: &[u32], bytes: &[u8]) -> Result<Row> {
        let data = match super::scan::row_data_fast(bytes) {
            Some(d) => d,
            None => super::scan::row_data(bytes)?,
        };
        let mut row = Vec::with_capacity(cols.len() + self.extra.len());
        crate::storage::row::decode_cols(data, cols, &mut row)?;
        for &c in &cols[row.len()..] {
            row.push(self.missing.get(c as usize).cloned().flatten().unwrap_or(Value::Null));
        }
        Ok(row)
    }

    /// `row_proj`'s values pushed to `out` (a batch's rows one after another,
    /// `run_rows_proj`), a string a worker's rows repeat shared, not made again (`Strings`).
    /// On an error `out` may hold some of the row's values: the caller cuts it back.
    fn proj_into(&self, cols: &[u32], bytes: &[u8], strings: &mut Strings, out: &mut Vec<Value>) -> Result<()> {
        let data = match super::scan::row_data_fast(bytes) {
            Some(d) => d,
            None => super::scan::row_data(bytes)?,
        };
        let at = out.len();
        crate::storage::row::decode_cols_with(data, cols, out, |place, b| strings.get(place, b))?;
        for &c in &cols[out.len() - at..] {
            out.push(self.missing.get(c as usize).cloned().flatten().unwrap_or(Value::Null));
        }
        Ok(())
    }

    /// `proj_into` for `run_rows_proj_cols` (storage format 5), the rows it reads made: a copy
    /// of its own, so `proj_into` (and its `row::decode_cols_with`) keep `run_rows_proj` their one
    /// caller and stay inlined there (a second caller had them called: +0.85% on TPC-H q14
    /// with the switch off).
    #[inline(never)]
    fn proj_made_into(&self, cols: &[u32], bytes: &[u8], strings: &mut Strings, out: &mut Vec<Value>) -> Result<()> {
        let data = match super::scan::row_data_fast(bytes) {
            Some(d) => d,
            None => super::scan::row_data(bytes)?,
        };
        let at = out.len();
        crate::storage::row::decode_cols_with(data, cols, out, |place, b| strings.get(place, b))?;
        for &c in &cols[out.len() - at..] {
            out.push(self.missing.get(c as usize).cloned().flatten().unwrap_or(Value::Null));
        }
        Ok(())
    }

    /// `proj_into` of a column block's row `row` (storage format 5), from the block's columns:
    /// the values of `cols` alone, a text's string shared as `proj_into` shares it (`Strings`,
    /// by its place in `cols`), a column the block's rows were stored without as its `missing`
    /// value.
    fn proj_cols_into(&self, cols: &[u32], blk: &crate::storage::sst::Block, row: u32, strings: &mut Strings, scratch: &mut Vec<u8>, out: &mut Vec<Value>) -> Result<()> {
        let dir = blk.col_dir().expect("a column block");
        let data = &blk.data()[..];
        let stored = dir.ncols as usize;
        for (place, &c) in cols.iter().enumerate() {
            let c = c as usize;
            out.push(if c >= stored {
                self.missing.get(c).cloned().flatten().unwrap_or(Value::Null)
            } else if let Some(b) = dir.text_bytes(data, c, row as usize) {
                Value::Text(strings.get(place, b)?)
            } else {
                dir.decoded(data, c, row as usize, scratch)?
            });
        }
        Ok(())
    }

    /// The row with the columns `need` marks decoded (None: all).
    fn row_with(&self, key: &[u8], bytes: &[u8], need: Option<&Arc<[bool]>>) -> Result<Row> {
        if let Some(cols) = &self.ios {
            // (The index entry: past the table and index ids, its key columns, up to the last
            // one read.)
            let mut row = vec![Value::Null; self.missing.len()];
            let mut pos = 8;
            for (col, ty, desc) in &cols[..ios_read(cols, need)] {
                match crate::storage::keys::decode_index_value(bytes, &mut pos, ty, *desc) {
                    Some(v) => row[*col] = v,
                    None => return Err(internal("an index entry that doesn't decode")),
                }
            }
            if self.with_key {
                row.push(Value::Bytea(Arc::from(key)));
            }
            return Ok(row);
        }
        if let Some(cols) = &self.proj {
            return self.row_proj(cols, bytes);
        }
        // (The header's numbers stepped over, not read: nothing here reads them.)
        let data = match super::scan::row_data_fast(bytes) {
            Some(d) => d,
            None => super::scan::row_data(bytes)?,
        };
        let mut row = match need {
            Some(n) => crate::storage::row::decode_row_need_spare(data, n, self.extra.len() + super::pipe::spare(&self.stages, 0))?,
            None => crate::storage::row::decode_row(data)?,
        };
        let ncols = self.missing.len();
        if row.len() < ncols {
            for i in row.len()..ncols {
                let needed = need.is_none_or(|n| n.get(i).copied().unwrap_or(false));
                row.push(match (&self.missing[i], needed) {
                    (Some(v), true) => v.clone(),
                    _ => Value::Null,
                });
            }
        }
        row.truncate(ncols);
        if self.with_key {
            row.push(Value::Bytea(Arc::from(key)));
        }
        Ok(row)
    }

    /// An index-only scan's row read from its entry in place (`IosRow`): the columns the scan
    /// reads, without the row's other columns, into `vals` (emptied first); and where in
    /// `bytes` they end.
    fn ios_row(&self, bytes: &[u8], mut vals: Vec<(usize, Value)>) -> Result<(IosRow, usize)> {
        let cols = self.ios.as_deref().unwrap_or(&[]);
        vals.clear();
        let mut pos = 8;
        for (col, ty, desc) in &cols[..ios_read(cols, self.need.as_ref())] {
            match crate::storage::keys::decode_index_value(bytes, &mut pos, ty, *desc) {
                Some(v) => vals.push((*col, v)),
                None => return Err(internal("an index entry that doesn't decode")),
            }
        }
        Ok((IosRow { width: self.missing.len(), vals }, pos))
    }

    /// One inline stored column (the caller excludes external and index-only rows).
    fn inline_col(&self, bytes: &[u8], col: usize) -> Result<Value> {
        let data = super::scan::row_data(bytes)?;
        let mut pos = 0;
        let stored = crate::storage::sst::get_varint(data, &mut pos)? as usize;
        if self.need.as_ref().is_some_and(|n| !n.get(col).copied().unwrap_or(false)) {
            return Ok(Value::Null);
        }
        if col >= stored {
            return Ok(self.missing.get(col).cloned().flatten().unwrap_or(Value::Null));
        }
        for _ in 0..col {
            crate::storage::row::skip_value_fast(data, &mut pos)?;
        }
        crate::storage::row::decode_value(data, &mut pos)
    }

    /// `row` with the values of `extra` after its columns and the columns `drop` NULL
    /// (`done`: the filter is done with it, so nothing else reads them), when the kernels
    /// give them all; else the row as `row` makes it (the executor's thread evaluates them).
    /// `row` was decoded without the `raw` columns when `need_raw` is set: their distances
    /// come from the stored bytes (an out-of-line value's read through `lazy`'s reader).
    /// (Inlined in each caller: `run_rows`' code as before format 5's `run_rows_cols` called
    /// it too, which left it out of line: TPC-H q14 +0.5% with the switch off.)
    #[inline(always)]
    fn with_extra(&self, key: &[u8], bytes: &[u8], mut row: Row, done: bool, lazy: &LazyBuf) -> Result<Row> {
        let data = match self.need_raw {
            Some(_) => Some(super::scan::row_data(bytes)?),
            None => None,
        };
        // (The values go after the columns as they come; a row a kernel leaves to `eval`
        // goes back as it was.)
        let n = row.len();
        for k in &self.extra {
            let v = match (data, k.dist_col()) {
                (Some(data), Some((c, ..))) if self.raw.contains(&c) => match crate::storage::toast::has_external(bytes).then(|| crate::storage::toast::pointer_at(data, c)).flatten() {
                    Some(id) => {
                        let x = lazy.fetch(&crate::storage::toast::value_key(key, id))?;
                        crate::storage::row::ext_value(&x).and_then(|(kind, x)| k.dist_ext(kind, x))
                    }
                    None => k.dist_raw(data),
                },
                _ => k.run(&row[..n]),
            };
            match v {
                Some(v) => row.push(v),
                None if data.is_some() => return self.row_with(key, &lazy.splice(key, bytes, self.need.as_deref())?, self.need.as_ref()),
                None => {
                    row.truncate(n);
                    return Ok(row);
                }
            }
        }
        if done {
            for &c in &self.drop {
                if let Some(x) = row.get_mut(c) {
                    *x = Value::Null;
                }
            }
        }
        Ok(row)
    }
}

/// The strings a worker made for the rows of a scan that makes some columns alone
/// (`Decode::proj`: a hash join's inner rows, held until the join ends), by their bytes: a
/// column of few values (TPC-H's p_type: 150 in 200,000 rows) gets each value's string once
/// and a reference a row after, where each row's own string was an allocation in the worker
/// and a free on the thread that drops the table, the costlier kind. Per column of the rows
/// made, a table of 1,024 places, a string in the place its bytes hash to (the last one made
/// there); strings over 64 bytes are not looked up. A column is tried on 512 strings at a
/// time and given up for the scan's rest in this worker when fewer than half were found (a
/// column of mostly different values).
#[derive(Default)]
pub(super) struct Strings {
    cols: Vec<Shared>,
}

/// One column's `Strings`.
#[derive(Default)]
struct Shared {
    slots: Vec<Option<Arc<str>>>,
    tried: u32,
    found: u32,
    off: bool,
}

impl Strings {
    const SLOTS: usize = 1024;
    const LONGEST: usize = 64;
    const WINDOW: u32 = 512;

    /// The string of bytes `b` for the column at `place` of the rows made. (Inlined into each
    /// caller: `run_rows_proj` had it inlined while it was the only one.)
    #[inline(always)]
    fn get(&mut self, place: usize, b: &[u8]) -> Result<Arc<str>> {
        if b.is_empty() || b.len() > Strings::LONGEST {
            return crate::storage::row::text(b);
        }
        if self.cols.len() <= place {
            self.cols.resize_with(place + 1, Shared::default);
        }
        let col = &mut self.cols[place];
        if col.off {
            return crate::storage::row::text(b);
        }
        if col.slots.is_empty() {
            col.slots.resize(Strings::SLOTS, None);
        }
        // (The bytes eight at a time, the length first.)
        let mut h = b.len() as u64;
        for c in b.chunks(8) {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            h = (h ^ u64::from_le_bytes(w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
        let i = (h >> 54) as usize;
        col.tried += 1;
        if let Some(s) = &col.slots[i]
            && s.as_bytes() == b
        {
            col.found += 1;
            return Ok(s.clone());
        }
        let s = crate::storage::row::text(b)?;
        col.slots[i] = Some(s.clone());
        if col.tried >= Strings::WINDOW {
            if col.found * 2 < col.tried {
                col.off = true;
                col.slots = Vec::new();
            }
            (col.tried, col.found) = (0, 0);
        }
        Ok(s)
    }
}

/// A worker's buffers for reading stored rows in place (`Lazy`), kept from row to row.
pub(super) struct LazyBuf {
    /// Per column walked, where its value starts (`u32::MAX`: not stored, added since).
    offs: Vec<u32>,
    /// Per column of the scan's row (and its key), the value once something read it (None
    /// inside: it doesn't decode; making the row reports why).
    cells: Vec<std::cell::OnceCell<Option<Value>>>,
    /// Per column walked, its exact number once read in place (`row::peek_num`; None
    /// inside: not one), so the aggregates and expressions reading it parse it once.
    nums: Vec<std::cell::OnceCell<Option<Option<(i128, u32)>>>>,
    /// The columns walked: up to the last one the scan reads.
    upto: usize,
    /// The columns below `upto` the scan reads, ascending, when it doesn't read all of them:
    /// only their offsets are noted and their cells cleared a row, the columns between them
    /// stepped over a run at a time (`cols::skip_cols`). None: every one (today's walk).
    /// (A column the scan doesn't read is never looked up by its offset, and its cell can
    /// only ever hold NULL, its value in every row: `Lazy::decode`.)
    wanted: Option<Vec<u32>>,
    /// Room a row made here gets for the values computed after its columns and the scan's
    /// stages' (`pipe::spare`).
    spare: usize,
    /// The worker's reader of the rows' out-of-line values (`Decode::toast`).
    reader: std::cell::RefCell<Option<crate::txn::toast::Reader>>,
    /// The strings shared among the rows made of some columns alone (`Decode::proj_into`).
    strings: Strings,
    /// `ColDir::decoded`'s room for a column block's value it decodes through the row's form
    /// (`ColLazy::decode`).
    col_scratch: std::cell::RefCell<Vec<u8>>,
    /// `Decode::ios_row`'s values, its room kept from row to row while the part takes them.
    ios_vals: Vec<(usize, Value)>,
    /// A numeric column sort's heap across this worker's chunks.
    top: Option<Top>,
}

impl LazyBuf {
    pub(super) fn new(d: &Decode) -> LazyBuf {
        let ncols = d.missing.len();
        let upto = match &d.need {
            Some(n) => n.iter().take(ncols).rposition(|b| *b).map_or(0, |i| i + 1),
            None => ncols,
        };
        let wanted = d.need.as_ref().filter(|n| n.iter().take(upto).any(|b| !*b)).map(|n| (0..upto as u32).filter(|&i| n[i as usize]).collect());
        LazyBuf {
            wanted,
            offs: vec![u32::MAX; upto],
            cells: (0..ncols + d.with_key as usize).map(|_| Default::default()).collect(),
            nums: (0..upto).map(|_| Default::default()).collect(),
            upto,
            spare: d.extra.len() + super::pipe::spare(&d.stages, 0),
            reader: std::cell::RefCell::new(d.toast.clone().map(crate::txn::toast::Reader::new)),
            strings: Strings::default(),
            col_scratch: Default::default(),
            ios_vals: Vec::new(),
            top: None,
        }
    }

    /// Out-of-line value `key` of the scan's rows (`Decode::toast`).
    pub(super) fn fetch(&self, key: &[u8]) -> Result<bytes::Bytes> {
        match &mut *self.reader.borrow_mut() {
            Some(r) => r.fetch(key),
            None => Err(internal("an out-of-line value read without its row's storage")),
        }
    }

    /// The stored row `bytes` with the out-of-line values of the columns `need` marks
    /// (None: all) put back, when it has some.
    pub(super) fn splice<'a>(&self, key: &[u8], bytes: &'a [u8], need: Option<&[bool]>) -> Result<std::borrow::Cow<'a, [u8]>> {
        if !crate::storage::toast::has_external(bytes) {
            return Ok(std::borrow::Cow::Borrowed(bytes));
        }
        let spliced = crate::storage::toast::splice(key, bytes, need, &mut |k| self.fetch(k))?;
        Ok(std::borrow::Cow::Owned(spliced))
    }

    /// The stored row `bytes` (under `key`) to be read in place: where its columns start,
    /// nothing decoded yet.
    pub(super) fn read<'a>(&'a mut self, d: &'a Decode, key: &'a [u8], bytes: &'a [u8]) -> Result<Lazy<'a>> {
        use crate::storage::{cols::skip, sst::get_varint};
        let data = super::scan::row_data(bytes)?;
        let mut pos = 0;
        let n = get_varint(data, &mut pos)? as usize;
        if self.wanted.is_some() {
            self.find_wanted(d, data, pos, n)?;
        } else {
            for (i, off) in self.offs.iter_mut().enumerate() {
                if i < n {
                    *off = pos as u32;
                    skip(data, &mut pos)?;
                } else {
                    *off = u32::MAX;
                }
            }
            for c in &mut self.cells {
                c.take();
            }
            for c in &mut self.nums {
                c.take();
            }
        }
        let ext = crate::storage::toast::has_external(bytes);
        Ok(Lazy { d, key, data, ext, buf: self })
    }
}

impl LazyBuf {
    /// `read`'s walk of a scan that reads some of the columns (`wanted`): each read column
    /// stepped to over the run before it (`cols::skip_cols`), its offset noted and its cells
    /// cleared; the last one stepped over too, so a row cut short in it fails here, as the whole
    /// walk's. Out of `read`, whose walk of every column stays as it was.
    #[inline(never)]
    fn find_wanted(&mut self, d: &Decode, data: &[u8], mut pos: usize, n: usize) -> Result<()> {
        let LazyBuf { wanted, offs, cells, nums, .. } = self;
        let w = wanted.as_deref().expect("columns wanted");
        let (mut at, mut stored) = (0, false);
        for &i in w {
            let i = i as usize;
            cells[i].take();
            nums[i].take();
            if i < n {
                crate::storage::cols::skip_cols(data, &mut pos, i - at)?;
                offs[i] = pos as u32;
                (at, stored) = (i, true);
            } else {
                offs[i] = u32::MAX;
            }
        }
        if stored {
            crate::storage::cols::skip_cols(data, &mut pos, 1)?;
        }
        if d.with_key {
            cells[d.missing.len()].take();
        }
        debug_assert!(
            cells[..d.missing.len()].iter().enumerate().all(|(i, c)| w.binary_search(&(i as u32)).is_ok() || c.get().is_none_or(|v| matches!(v, Some(Value::Null)))),
            "a cell of a column the scan doesn't read holds a value"
        );
        Ok(())
    }

    /// `read` of a column block's row `row` left unmade (storage format 5, `partial_col_row`):
    /// the row read from the block's columns, the cells of the columns the scan reads (and the
    /// key's) cleared, nothing decoded yet.
    pub(super) fn read_col<'a>(&'a mut self, d: &'a Decode, key: &'a [u8], blk: &'a crate::storage::sst::Block, row: u32) -> ColLazy<'a> {
        match self.wanted.as_deref() {
            Some(w) => {
                for &i in w {
                    self.cells[i as usize].take();
                }
            }
            None => {
                for c in &mut self.cells[..self.upto] {
                    c.take();
                }
            }
        }
        if d.with_key {
            self.cells[d.missing.len()].take();
        }
        let dir = blk.col_dir().expect("a column block");
        ColLazy { d, key, dir, data: &blk.data()[..], row: row as usize, buf: self }
    }
}

/// A stored row read in place: a column is decoded when something first reads it, and
/// numbers are read without making values (`Cols::num`). What a filter rejects or a
/// partial aggregate takes is never made a row.
pub(super) struct Lazy<'a> {
    d: &'a Decode,
    key: &'a [u8],
    data: &'a [u8],
    /// The row points at out-of-line values (else no value is looked at for a pointer).
    ext: bool,
    buf: &'a mut LazyBuf,
}

impl Lazy<'_> {
    fn needed(&self, i: usize) -> bool {
        self.d.need.as_ref().is_none_or(|n| n.get(i).copied().unwrap_or(false))
    }

    /// Column `i` of the scan's row, as `Decode::row` makes it.
    fn decode(&self, i: usize) -> Result<Value> {
        let ncols = self.d.missing.len();
        if i == ncols {
            return Ok(Value::Bytea(Arc::from(self.key)));
        }
        if i >= self.buf.upto || !self.needed(i) {
            return Ok(Value::Null);
        }
        match self.buf.offs[i] {
            u32::MAX => Ok(self.d.missing[i].clone().unwrap_or(Value::Null)),
            off if !self.ext => crate::storage::row::decode_value(self.data, &mut (off as usize)),
            off => {
                let mut pos = off as usize;
                match crate::storage::toast::read_pointer(self.data, &mut pos)? {
                    Some((id, _)) => {
                        let v = self.buf.fetch(&crate::storage::toast::value_key(self.key, id))?;
                        crate::storage::row::decode_value(&v, &mut 0)
                    }
                    None => crate::storage::row::decode_value(self.data, &mut pos),
                }
            }
        }
    }

    /// `into_row` of a row the filter passed here: the columns only the filter reads
    /// (`Decode::late`) NULL, not decoded.
    pub(super) fn into_row_passed(self) -> Result<Row> {
        let Some(late) = self.d.late.as_deref() else { return self.into_row() };
        let mut row = Vec::with_capacity(self.buf.cells.len() + self.buf.spare);
        let lates = late.iter().copied().chain(std::iter::repeat(false));
        for (i, late) in (0..self.buf.cells.len()).zip(lates) {
            let v = match self.buf.cells[i].take() {
                _ if late => Value::Null,
                Some(Some(v)) => v,
                _ => self.decode(i)?,
            };
            row.push(v);
        }
        Ok(row)
    }

    /// The scan's row (`Decode::row`'s), with the values already read.
    pub(super) fn into_row(self) -> Result<Row> {
        let mut row = Vec::with_capacity(self.buf.cells.len() + self.buf.spare);
        for i in 0..self.buf.cells.len() {
            let v = match self.buf.cells[i].take() {
                Some(Some(v)) => v,
                _ => self.decode(i)?,
            };
            row.push(v);
        }
        Ok(row)
    }
}

impl super::kernel::Cols for Lazy<'_> {
    fn col(&self, i: usize) -> Option<&Value> {
        self.buf.cells.get(i)?.get_or_init(|| self.decode(i).ok()).as_ref()
    }

    /// A string column's value read in place, no value made (one decoded already: its own).
    fn text(&self, i: usize) -> Option<Option<&str>> {
        use crate::storage::row::tag;
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none() && i < self.buf.upto && self.needed(i) && self.buf.offs[i] != u32::MAX && !self.ext {
            let p = self.buf.offs[i] as usize;
            match self.data.get(p) {
                Some(&tag::NULL) => return Some(None),
                Some(&tag::TEXT) => {
                    let mut q = p + 1;
                    let n = crate::storage::sst::get_varint(self.data, &mut q).ok()? as usize;
                    return std::str::from_utf8(self.data.get(q..q + n)?).ok().map(Some);
                }
                _ => {}
            }
        }
        match self.col(i)? {
            Value::Null => Some(None),
            Value::Text(s) => Some(Some(s)),
            _ => None,
        }
    }

    fn text_bytes(&self, i: usize) -> Option<Option<&[u8]>> {
        use crate::storage::row::tag;
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none() && i < self.buf.upto && self.needed(i) && self.buf.offs[i] != u32::MAX && !self.ext {
            let p = self.buf.offs[i] as usize;
            match self.data.get(p) {
                Some(&tag::NULL) => return Some(None),
                Some(&tag::TEXT) => {
                    let mut q = p + 1;
                    let n = crate::storage::sst::get_varint(self.data, &mut q).ok()? as usize;
                    return self.data.get(q..q + n).map(Some);
                }
                _ => {}
            }
        }
        self.text(i).map(|t| t.map(str::as_bytes))
    }

    fn null(&self, i: usize) -> Option<bool> {
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none() && i < self.buf.upto && self.needed(i) && self.buf.offs[i] != u32::MAX {
            // (A value stored out of line has its pointer here: not NULL.)
            return self.data.get(self.buf.offs[i] as usize).map(|&t| t == crate::storage::row::tag::NULL);
        }
        self.col(i).map(Value::is_null)
    }

    fn has(&self, i: usize) -> bool {
        i < self.buf.cells.len()
    }

    fn num(&self, i: usize) -> Option<Option<(i128, u32)>> {
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none()
            && i < self.buf.upto
            && self.needed(i)
            && self.buf.offs[i] != u32::MAX
            && let Some(r) = self.buf.nums[i]
                .get_or_init(|| crate::storage::row::peek_num(self.data, self.buf.offs[i] as usize))
        {
            return Some(*r);
        }
        let v = self.col(i)?;
        if v.is_null() { Some(None) } else { super::kernel::small_num(v).map(Some) }
    }
}

/// `Lazy` of a column block's row left unmade (storage format 5, `LazyBuf::read_col`): a
/// column is decoded from the block's columns when something first reads it, a text read in
/// place; the row is never made whole to be walked. What a filter rejects or a partial aggregate
/// takes is never made a row. (A column block holds no values stored out of line: a block with
/// one stays a row block.)
pub(super) struct ColLazy<'a> {
    d: &'a Decode,
    key: &'a [u8],
    dir: &'a crate::storage::colblock::ColDir,
    data: &'a [u8],
    row: usize,
    buf: &'a mut LazyBuf,
}

impl ColLazy<'_> {
    fn needed(&self, i: usize) -> bool {
        self.d.need.as_ref().is_none_or(|n| n.get(i).copied().unwrap_or(false))
    }

    /// Column `i` of the scan's row, as `Lazy::decode` gives it: the key past the columns, NULL
    /// for a column the scan doesn't read, the `missing` value of one the block's rows were
    /// stored without.
    fn decode(&self, i: usize) -> Result<Value> {
        let ncols = self.d.missing.len();
        if i == ncols {
            return Ok(Value::Bytea(Arc::from(self.key)));
        }
        if i >= self.buf.upto || !self.needed(i) {
            return Ok(Value::Null);
        }
        if i >= self.dir.ncols as usize {
            return Ok(self.d.missing[i].clone().unwrap_or(Value::Null));
        }
        self.dir.decoded(self.data, i, self.row, &mut self.buf.col_scratch.borrow_mut())
    }

    /// `Lazy::into_row_passed`: the columns only the filter reads (`Decode::late`) NULL.
    pub(super) fn into_row_passed(self) -> Result<Row> {
        let Some(late) = self.d.late.as_deref() else { return self.into_row() };
        let mut row = Vec::with_capacity(self.buf.cells.len() + self.buf.spare);
        let lates = late.iter().copied().chain(std::iter::repeat(false));
        for (i, late) in (0..self.buf.cells.len()).zip(lates) {
            let v = match self.buf.cells[i].take() {
                _ if late => Value::Null,
                Some(Some(v)) => v,
                _ => self.decode(i)?,
            };
            row.push(v);
        }
        Ok(row)
    }

    /// `Lazy::into_row`: the scan's row, with the values already read.
    pub(super) fn into_row(self) -> Result<Row> {
        let mut row = Vec::with_capacity(self.buf.cells.len() + self.buf.spare);
        for i in 0..self.buf.cells.len() {
            let v = match self.buf.cells[i].take() {
                Some(Some(v)) => v,
                _ => self.decode(i)?,
            };
            row.push(v);
        }
        Ok(row)
    }
}

impl super::kernel::Cols for ColLazy<'_> {
    fn col(&self, i: usize) -> Option<&Value> {
        self.buf.cells.get(i)?.get_or_init(|| self.decode(i).ok()).as_ref()
    }

    /// A text column's value read in place from the block (`ColDir::text_bytes`), no value
    /// made (one decoded already: its own).
    fn text(&self, i: usize) -> Option<Option<&str>> {
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none()
            && i < self.buf.upto
            && i < self.dir.ncols as usize
            && self.needed(i)
            && let Some(b) = self.dir.text_bytes(self.data, i, self.row)
        {
            return std::str::from_utf8(b).ok().map(Some);
        }
        match self.col(i)? {
            Value::Null => Some(None),
            Value::Text(s) => Some(Some(s)),
            _ => None,
        }
    }

    /// A text column's bytes as they lie in the block (`ColDir::text_bytes`: a text's span or
    /// its dictionary entry), the NULL bitmap read for a NULL; else as `text` gives them.
    fn text_bytes(&self, i: usize) -> Option<Option<&[u8]>> {
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none() && i < self.buf.upto && i < self.dir.ncols as usize && self.needed(i) {
            if self.stored_null(i) {
                return Some(None);
            }
            if let Some(b) = self.dir.text_bytes(self.data, i, self.row) {
                return Some(Some(b));
            }
        }
        self.text(i).map(|t| t.map(str::as_bytes))
    }

    /// Whether column `i` is NULL, from the block's NULL bitmap where the column's layout keeps
    /// every NULL there (not a boolean's or a value stored as the row stores it, whose byte can be
    /// a NULL's tag: those decoded). A column the block's rows were stored without: its `missing`
    /// value's, through `col`.
    fn null(&self, i: usize) -> Option<bool> {
        use crate::storage::colblock::Kind;
        let cell = self.buf.cells.get(i)?;
        if cell.get().is_none() && i < self.buf.upto && i < self.dir.ncols as usize && self.needed(i) {
            if self.stored_null(i) {
                return Some(true);
            }
            if matches!(self.dir.cols[i].kind, Kind::Fixed { .. } | Kind::Num { .. } | Kind::Str { .. } | Kind::Dict { .. }) {
                return Some(false);
            }
        }
        self.col(i).map(Value::is_null)
    }

    fn has(&self, i: usize) -> bool {
        i < self.buf.cells.len()
    }
}

impl ColLazy<'_> {
    /// Whether the block marks column `i` (one it stores) NULL in this row: its NULL bitmap, or
    /// a column NULL in every row (`ColDir::decoded`'s first test).
    fn stored_null(&self, i: usize) -> bool {
        use crate::storage::colblock::{Kind, is_null};
        let col = &self.dir.cols[i];
        col.kind == Kind::Null || is_null(self.data, col.nulls, self.row)
    }
}

/// A row, the pipeline stages it went through (`pipe`; 0: the scan's row), whether the
/// filter is done with it, and how many of the table's rows were read since the item
/// before (the filter's and the joins' dropped ones too: the table's statistics count
/// them).
type Item = (Row, u8, bool, u32);

/// What the scan gives the executor's thread: a row (`Item`'s fields) or a part.
pub enum Piece {
    Row(Row, u8, bool, u32),
    Part(super::partial::Part),
}

enum Msg {
    Rows(Vec<Item>),
    /// Rows of one width, their values one after another (`run_rows_proj`): the values, the
    /// width, and the rows read besides them.
    Flat(Vec<Value>, u32, u32),
    /// Rows as they are stored (`run_rows_stored`), and the rows read besides them.
    Stored(super::StoredBatch, u32),
    Seg(super::partial::Seg),
    Err(Error),
    /// The chunk's end, after this many dropped rows.
    Done(u32, u32),
}

struct Job {
    scan: Source,
    out: Sender<Msg>,
}

pub struct ParScan {
    /// Chunks not handed out yet, in key order.
    pending: VecDeque<Source>,
    /// The handed-out chunks' results, in key order.
    results: VecDeque<Receiver<Msg>>,
    jobs: Option<Sender<Job>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    batch: std::vec::IntoIter<Item>,
    /// Rows read at the ends of chunks taken, not counted with a row yet.
    carry: u32,
    /// Rows the workers dropped for a bounded sort above (`Decode::topk`), not taken yet.
    pub skipped: usize,
    /// Rows of an aggregating scan's segment left to the serial path.
    seg: std::vec::IntoIter<(Row, u8, bool)>,
    /// Set when the scan is dropped: the workers stop.
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// A scan whose chunks run on the executor's thread, one when its rows are asked for
    /// (`start_inline`): no workers.
    inline: Option<Box<Inline>>,
    /// An unordered aggregation's workers' parts, sent as they end (`Spec::unordered`):
    /// read once every chunk is done.
    tail: Option<Receiver<Msg>>,
    /// The scan's probe's keys (`Decode::keyed`), for the rows its fills passed over by them
    /// (`trailing`).
    keyed: Option<Arc<KeySet>>,
    /// Its rows are made of some columns alone, a batch in one vector (`Decode::proj`,
    /// `run_rows_proj`): `next_flat` can hand the batches out whole.
    flat: bool,
    /// Its rows are read as they are stored (`take_stored`): `next_stored` alone reads it.
    stored: bool,
}

/// What an inline scan's chunks run with (a worker's own state, `work`).
struct Inline {
    /// The chunk being read, a slice at a time (`INLINE_SLICE`).
    cur: Option<Source>,
    d: Arc<Decode>,
    scratch: super::pipe::Scratch,
    lazy: LazyBuf,
    /// The chunk's rows read and not taken yet.
    batch: RowBatch,
}

thread_local! {
    /// Whether an aggregating scan with workers off runs inline (`without_serial_inline`).
    static SERIAL_INLINE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether an aggregating scan with max_parallel_workers_per_gather = 0 runs inline on this
/// thread.
pub(super) fn serial_inline() -> bool {
    SERIAL_INLINE.with(|c| c.get())
}

/// Run `f` with aggregating scans under max_parallel_workers_per_gather = 0 on the serial
/// path (tests compare the two).
#[doc(hidden)]
pub fn without_serial_inline<R>(f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&SERIAL_INLINE, false, "parscan::SERIAL_INLINE");
    f()
}

/// The rows of an inline scan's chunk read at a time.
const INLINE_SLICE: usize = 1 << 16;

/// Scans run inline (`ParScan::start_inline`; for tests).
static INLINE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many scans the process has run inline.
pub fn inline_started() -> u64 {
    INLINE.load(std::sync::atomic::Ordering::Relaxed)
}

fn work(jobs: Arc<Mutex<Receiver<Job>>>, d: Arc<Decode>, stop: Arc<std::sync::atomic::AtomicBool>, tail: Option<Sender<Msg>>) {
    let stopped = || stop.load(std::sync::atomic::Ordering::Relaxed);
    // (One for the worker's chunks: its lookups' cache lasts.)
    let mut scratch = super::pipe::Scratch::default();
    let mut lazy = LazyBuf::new(&d);
    let mut batch = RowBatch::default();
    // (An unordered aggregation's part, over all the worker's chunks: `Spec::unordered`.)
    let mut held = None;
    loop {
        let job = match jobs.lock() {
            Ok(rx) => rx.recv(),
            Err(_) => return,
        };
        let Ok(job) = job else { break };
        if stopped() || !run_job(job, &d, &stopped, &mut scratch, &mut lazy, &mut batch, tail.is_some().then_some(&mut held)) {
            return;
        }
    }
    // (The chunks are all done: the part goes to the scan's tail.)
    if let (Some(tail), Some(mut pa)) = (tail, held)
        && let Some(p) = pa.take()
    {
        let _ = tail.send(Msg::Seg(super::partial::Seg::Part(p)));
    }
}

/// One chunk of a scan: its rows (or an aggregating scan's parts) sent to the job's `out`,
/// on a worker or (`ParScan::inline`) the executor's thread. False: nothing reads them
/// (the scan was dropped).
fn run_job<'d>(
    Job { mut scan, out }: Job,
    d: &'d Decode,
    stopped: &dyn Fn() -> bool,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    batch: &mut RowBatch,
    held: Option<&mut Option<super::partial::Partials<'d>>>,
) -> bool {
    batch.clear();
    // (An index-only scan below a hash join's probe, in a loop of its own: `run_rows` is the
    // same code with it and without. An inline scan's slices go through `run_rows`.)
    if let Some(a) = &d.ahead {
        scratch.forget();
        return run_ios_ahead(&mut Reader::new(&mut scan, batch, usize::MAX).for_decode(d), out, d, a, stopped, scratch, lazy);
    }
    run_rows(&mut Reader::new(&mut scan, batch, usize::MAX).for_decode(d), out, d, stopped, scratch, lazy, held)
}

/// `run_job` over any run of rows (an inline scan's slice of a chunk).
#[allow(clippy::too_many_arguments)]
/// Rows of column blocks `run_rows_cols` decoded from their columns (tests check it ran).
pub static COL_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `run_rows_cols` takes a scan's rows: nothing read from a row's bytes but its
/// columns (no filter, no bounded sort, not an index-only scan's entries, no distance read
/// from the stored bytes: values computed over the row, a hash join's build keys, come from
/// its columns, `Decode::with_extra`). Not rows of some columns alone (`Decode::proj`: no
/// scan of column blocks is given one).
fn cols_rows_fit(d: &Decode) -> bool {
    d.filter.is_none() && !d.filtered && d.topk.is_none() && d.ios.is_none() && d.need_raw.is_none() && d.raw.is_empty() && d.proj.is_none()
}

/// `run_rows` of a scan of column blocks (storage format 5) without batch kernels (`Pre`), its
/// rows read as they are (`cols_rows_fit`): a row of a column block decoded from the block's
/// columns (`Reader::next_col_row`) where `run_rows` would make it whole and decode it again;
/// the stages, the batches sent and the rows counted as `run_rows` has them.
#[cold]
#[inline(never)]
fn run_rows_cols(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, stopped: &dyn Fn() -> bool, scratch: &mut super::pipe::Scratch, lazy: &mut LazyBuf) -> bool {
    let mut batch = Vec::with_capacity(BATCH);
    let (mut read, mut n, mut err) = (0u32, 0u32, None);
    let fill_passed = scan.passed();
    let mask = d.need.as_ref();
    let mut buf = Vec::new();
    loop {
        let mut row = Vec::new();
        let got = match scan.next_col_row(d, &mut row, &mut buf) {
            Some(r) => r,
            None => break,
        };
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        read += 1 + fill_passed.take() as u32;
        let made = got.and_then(|(key, bytes)| {
            let row = match bytes {
                None => {
                    COL_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    row
                }
                Some(bytes) => lazy.splice(key, bytes, mask.map(|m| &m[..])).and_then(|b| d.row_with(key, &b, mask))?,
            };
            // (`need_raw` unset: the values computed read the row alone, not its bytes.)
            match d.extra.is_empty() {
                true => Ok(row),
                false => d.with_extra(key, &[], row, true, lazy),
            }
        });
        let row = match made {
            Ok(r) => r,
            Err(e) => {
                err = Some(e);
                break;
            }
        };
        let to_batch: &mut dyn FnMut(super::pipe::Joined, u8) = &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read)));
        if d.stages.is_empty() {
            batch.push((row, 0, true, std::mem::take(&mut read)));
        } else {
            super::pipe::run_stages(&d.stages, 0, row, scratch, to_batch);
        }
        if batch.len() >= BATCH && out.send(Msg::Rows(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)))).is_err() {
            return false;
        }
    }
    if !d.stages.is_empty() {
        super::pipe::drain(&d.stages, scratch, &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read))));
    }
    if !batch.is_empty() && out.send(Msg::Rows(batch)).is_err() {
        return false;
    }
    scan.credit_all();
    read += fill_passed.take() as u32;
    scratch.flush(&d.stages);
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(read, 0),
    });
    true
}

fn run_rows<'d>(
    scan: &mut Reader<'_>,
    out: Sender<Msg>,
    d: &'d Decode,
    stopped: &dyn Fn() -> bool,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    held: Option<&mut Option<super::partial::Partials<'d>>>,
) -> bool {
    // (Rows of some columns alone, each value computed one of them: their own loop.)
    if let Some(cols) = &d.proj
        && scan.lazy.is_none()
        && let Some(keys) = proj_keys(d, cols.len())
    {
        return run_rows_proj(scan, out, d, cols, &keys, stopped, lazy);
    }
    // (Storage format 5: the same batches, a column block's rows' values from its columns.)
    if let Some(cols) = &d.proj
        && scan.lazy.is_some()
        && let Some(keys) = proj_keys(d, cols.len())
    {
        return run_rows_proj_cols(scan, out, d, cols, &keys, stopped, lazy);
    }
    // (Storage format 5: a filtered scan of column blocks whose rows the filter is done with in
    // place has its own instance, the rows the batch filter passed decoded from the columns.)
    match scan.lazy.is_some() && d.spec.is_none() && cols_passed_fit(d) {
        true => run_rows_passed(scan, out, d, stopped, scratch, lazy),
        false => run_rows_in::<false>(scan, out, d, stopped, scratch, lazy, held),
    }
}

/// Whether a scan decoding by `d` sends its rows as `Msg::Flat` batches (`run_rows`' first
/// two cases: `run_rows_proj`, and `run_rows_proj_cols` for a reader of column blocks, storage
/// format 5) and nothing else: no aggregation in parts, no pipeline stage.
fn makes_flat(d: &Decode) -> bool {
    d.spec.is_none() && d.stages.is_empty() && d.proj.as_ref().is_some_and(|cols| proj_keys(d, cols.len()).is_some())
}

/// The places, in a row of `Decode::proj`'s `width` columns, of the values the scan computes
/// over it, when each is one of the row's columns (None: some value is not; `ScanNode::projects`
/// gives a scan the columns only where every one is).
fn proj_keys(d: &Decode, width: usize) -> Option<Vec<usize>> {
    d.extra
        .iter()
        .map(|k| match k {
            K::Col(i) if *i < width => Some(*i),
            _ => None,
        })
        .collect()
}

/// `run_rows` of a scan that makes its rows of some columns alone (`Decode::proj`: a hash
/// join's inner rows, no filter, no stage): the rows' values go one after another into one
/// buffer a batch (`Msg::Flat`), each row its `cols` and then the values at `keys`. No
/// vector is made a row here: the thread that takes the batch makes them (`rows_of`), and
/// frees them, where a row made here was freed across threads when the join's table was
/// dropped. A string a column repeats is shared (`Strings`).
#[inline(never)]
fn run_rows_proj(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, cols: &[u32], keys: &[usize], stopped: &dyn Fn() -> bool, lazy: &mut LazyBuf) -> bool {
    let width = cols.len() + keys.len();
    let mut flat: Vec<Value> = Vec::with_capacity(BATCH * width);
    // (Rows in `flat`, and rows read besides them since the last batch sent.)
    let (mut rows, mut over, mut n, mut err) = (0usize, 0u32, 0u32, None);
    let fill_passed = scan.passed();
    let mask = d.need.as_ref();
    while let Some(r) = scan.next_row() {
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        over += fill_passed.take() as u32;
        let at = flat.len();
        let made = r.and_then(|(key, bytes)| match lazy.splice(key, bytes, mask.map(|m| &m[..])) {
            Ok(b) => d.proj_into(cols, &b, &mut lazy.strings, &mut flat),
            Err(e) => Err(e),
        });
        if let Err(e) = made {
            flat.truncate(at);
            err = Some(e);
            break;
        }
        for &k in keys {
            let v = flat[at + k].clone();
            flat.push(v);
        }
        rows += 1;
        if rows >= BATCH {
            let full = std::mem::replace(&mut flat, Vec::with_capacity(BATCH * width));
            if out.send(Msg::Flat(full, width as u32, std::mem::take(&mut over))).is_err() {
                return false;
            }
            rows = 0;
        }
    }
    if rows > 0 && out.send(Msg::Flat(flat, width as u32, std::mem::take(&mut over))).is_err() {
        return false;
    }
    scan.credit_all();
    over += fill_passed.take() as u32;
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(over, 0),
    });
    true
}

/// Rows `run_rows_stored` handed on as they lay, and rows it made and encoded (tests).
pub static STORED_ROWS: crate::counter::Counter = crate::counter::Counter::new();
pub static STORED_MADE: crate::counter::Counter = crate::counter::Counter::new();

/// Whether a scan decoding by `d` can hand its rows on as they are stored
/// (`run_rows_stored`): whole rows of the table and nothing done to them here.
fn stores(d: &Decode) -> bool {
    stores_picked(d)
        // (Every column read: a row made for its reader has the others NULL, a column
        // block's made row too, a stored one has them all. A mask shorter than the table's
        // columns leaves the rest out.)
        && d.need.as_ref().is_none_or(|n| n.len() >= d.missing.len() && n.iter().all(|&x| x))
}

/// `stores` for a reader that takes the columns read out of each row
/// (`Node::stored_rows_picked`), whichever they are: nothing done to the rows here.
fn stores_picked(d: &Decode) -> bool {
    d.spec.is_none()
        && d.stages.is_empty()
        && d.proj.is_none()
        && d.ios.is_none()
        && d.extra.is_empty()
        && d.filter.is_none()
        && !d.filtered
        && !d.with_key
        && d.topk.is_none()
        && d.keyed.is_none()
}

/// One row of `run_rows_stored`: the stored row `bytes` under `key`, its out-of-line values
/// read by `fetch` and put back in place of their pointers, appended to `b` without its
/// header when it is of `width` columns (None). Some: it isn't (written before a column
/// was added; or of 256 columns and more, its count's first byte not its width): the row
/// with its values put back, for the caller to make.
#[inline]
fn stored_row<'a>(
    width: usize,
    key: &[u8],
    bytes: &'a [u8],
    fetch: &mut dyn FnMut(&[u8]) -> Result<bytes::Bytes>,
    b: &mut super::StoredBatch,
) -> Result<Option<std::borrow::Cow<'a, [u8]>>> {
    let row = if crate::storage::toast::has_external(bytes) {
        std::borrow::Cow::Owned(crate::storage::toast::splice(key, bytes, None, fetch)?)
    } else {
        std::borrow::Cow::Borrowed(bytes)
    };
    let data = match super::scan::row_data_fast(&row) {
        Some(data) => data,
        None => super::scan::row_data(&row)?,
    };
    if data.first().is_some_and(|&c| c as usize == width) {
        b.bytes.extend_from_slice(data);
        b.ends.push(b.bytes.len() as u32);
        return Ok(None);
    }
    Ok(Some(row))
}

/// `run_rows` of a scan whose reader holds the rows as they are stored (a Sort over an
/// unfiltered sequential scan, `ExtSort::put_stored`): each row's encoded values, its
/// header gone and its out-of-line values put back, one after another in a batch's bytes
/// (`Msg::Stored`); no value is made. A row that isn't of the table's columns (written
/// before one was added; or of 256 columns and more, its count's first byte not its
/// width) is made with the missing columns' values and encoded as the others are.
#[inline(never)]
fn run_rows_stored(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, stopped: &dyn Fn() -> bool, lazy: &mut LazyBuf) -> bool {
    let width = d.missing.len();
    let mut b = super::StoredBatch::default();
    let (mut over, mut n, mut made, mut err) = (0u32, 0u32, 0u64, None);
    let fill_passed = scan.passed();
    while let Some(r) = scan.next_row() {
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        over += fill_passed.take() as u32;
        let put = r.and_then(|(key, bytes)| {
            if let Some(row) = stored_row(width, key, bytes, &mut |k| lazy.fetch(k), &mut b)? {
                made += 1;
                crate::storage::row::encode_row_into(&mut b.bytes, &d.row_with(key, &row, None)?);
                b.ends.push(b.bytes.len() as u32);
            }
            Ok(())
        });
        if let Err(e) = put {
            err = Some(e);
            break;
        }
        if b.ends.len() >= BATCH {
            STORED_ROWS.fetch_add(b.ends.len() as u64, std::sync::atomic::Ordering::Relaxed);
            if out.send(Msg::Stored(std::mem::take(&mut b), std::mem::take(&mut over))).is_err() {
                return false;
            }
        }
    }
    STORED_ROWS.fetch_add(b.ends.len() as u64, std::sync::atomic::Ordering::Relaxed);
    STORED_MADE.fetch_add(made, std::sync::atomic::Ordering::Relaxed);
    if !b.ends.is_empty() && out.send(Msg::Stored(b, std::mem::take(&mut over))).is_err() {
        return false;
    }
    scan.credit_all();
    over += fill_passed.take() as u32;
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(over, 0),
    });
    true
}

/// `run_rows_stored` for a reader that picks the columns read out of each row
/// (`stores_picked`; `need`: those columns, not all of the table's): the other columns'
/// out-of-line values are not read (their pointers stay), and a row that is made (one
/// written before a column was added) has them NULL.
/// (A function of its own: `run_rows_stored`, which a sort of whole rows reads every row
/// through, is the code it was.)
#[inline(never)]
fn run_rows_stored_picked(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, need: &Arc<[bool]>, stopped: &dyn Fn() -> bool, lazy: &mut LazyBuf) -> bool {
    let width = d.missing.len();
    let mut b = super::StoredBatch::default();
    let (mut over, mut n, mut made, mut err) = (0u32, 0u32, 0u64, None);
    let fill_passed = scan.passed();
    while let Some(r) = scan.next_row() {
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        over += fill_passed.take() as u32;
        let put = r.and_then(|(key, bytes)| {
            let row = if crate::storage::toast::has_external(bytes) {
                std::borrow::Cow::Owned(crate::storage::toast::splice(key, bytes, Some(need), &mut |k| lazy.fetch(k))?)
            } else {
                std::borrow::Cow::Borrowed(bytes)
            };
            let data = match super::scan::row_data_fast(&row) {
                Some(data) => data,
                None => super::scan::row_data(&row)?,
            };
            if data.first().is_some_and(|&c| c as usize == width) {
                b.bytes.extend_from_slice(data);
            } else {
                made += 1;
                crate::storage::row::encode_row_into(&mut b.bytes, &d.row_with(key, &row, Some(need))?);
            }
            b.ends.push(b.bytes.len() as u32);
            Ok(())
        });
        if let Err(e) = put {
            err = Some(e);
            break;
        }
        if b.ends.len() >= BATCH {
            STORED_ROWS.fetch_add(b.ends.len() as u64, std::sync::atomic::Ordering::Relaxed);
            if out.send(Msg::Stored(std::mem::take(&mut b), std::mem::take(&mut over))).is_err() {
                return false;
            }
        }
    }
    STORED_ROWS.fetch_add(b.ends.len() as u64, std::sync::atomic::Ordering::Relaxed);
    STORED_MADE.fetch_add(made, std::sync::atomic::Ordering::Relaxed);
    if !b.ends.is_empty() && out.send(Msg::Stored(b, std::mem::take(&mut over))).is_err() {
        return false;
    }
    scan.credit_all();
    over += fill_passed.take() as u32;
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(over, 0),
    });
    true
}

/// Rows of column blocks `run_rows_proj_cols` took from their columns (tests check it ran).
pub static PROJ_COL_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `run_rows_proj` of a reader of column blocks (storage format 5): the same `Msg::Flat`
/// batches of `cols` and the values at `keys`, a column block's row's values taken from its
/// columns (`Decode::proj_cols_into`), never made a row; any other row's as `run_rows_proj`
/// takes them. Never `Msg::Rows`: a reader of whole batches (`ParScan::next_flat`) takes them as
/// they come.
#[inline(never)]
fn run_rows_proj_cols(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, cols: &[u32], keys: &[usize], stopped: &dyn Fn() -> bool, lazy: &mut LazyBuf) -> bool {
    let width = cols.len() + keys.len();
    let mut flat: Vec<Value> = Vec::with_capacity(BATCH * width);
    // (Rows in `flat`, and rows read besides them since the last batch sent.)
    let (mut rows, mut over, mut n, mut err) = (0usize, 0u32, 0u32, None);
    let fill_passed = scan.passed();
    let mask = d.need.as_ref();
    let (mut scratch, mut unmade) = (Vec::new(), 0u64);
    loop {
        let at = flat.len();
        let got = scan.next_col_proj(&mut |blk, row| {
            unmade += 1;
            d.proj_cols_into(cols, blk, row, &mut lazy.strings, &mut scratch, &mut flat)
        });
        let Some(r) = got else { break };
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        over += fill_passed.take() as u32;
        let made = r.and_then(|(key, bytes)| match bytes {
            None => Ok(()),
            Some(bytes) => match lazy.splice(key, bytes, mask.map(|m| &m[..])) {
                Ok(b) => d.proj_made_into(cols, &b, &mut lazy.strings, &mut flat),
                Err(e) => Err(e),
            },
        });
        if let Err(e) = made {
            flat.truncate(at);
            err = Some(e);
            break;
        }
        for &k in keys {
            let v = flat[at + k].clone();
            flat.push(v);
        }
        rows += 1;
        if rows >= BATCH {
            let full = std::mem::replace(&mut flat, Vec::with_capacity(BATCH * width));
            if out.send(Msg::Flat(full, width as u32, std::mem::take(&mut over))).is_err() {
                return false;
            }
            rows = 0;
        }
    }
    PROJ_COL_ROWS.fetch_add(unmade, std::sync::atomic::Ordering::Relaxed);
    if rows > 0 && out.send(Msg::Flat(flat, width as u32, std::mem::take(&mut over))).is_err() {
        return false;
    }
    scan.credit_all();
    over += fill_passed.take() as u32;
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(over, 0),
    });
    true
}

/// The rows of a `Msg::Flat` as `next_piece` hands rows out: each a vector of `width` values
/// made here, read (`Item`'s last field) once, the first with the rows read besides.
fn rows_of(vals: Vec<Value>, width: usize, over: u32) -> Vec<Item> {
    let n = vals.len() / width.max(1);
    let mut out = Vec::with_capacity(n);
    let mut vals = vals.into_iter();
    let mut read = 1 + over;
    for _ in 0..n {
        let mut row = Vec::with_capacity(width);
        row.extend(vals.by_ref().take(width));
        out.push((row, 0, true, std::mem::replace(&mut read, 1)));
    }
    out
}

/// Whether `run_rows_in::<true>` takes a scan's rows: a filter, no bounded sort, nothing read
/// from the stored bytes. The rows the batch filter passed are decoded from the blocks' columns,
/// filtered in place where nothing is computed over the row (`run_rows`' `in_place`), else
/// with the computed values made over them as over a made row's (TPC-H q16's part, under its
/// hash build: rows made whole, then decoded again, +0.36% against format 4).
fn cols_passed_fit(d: &Decode) -> bool {
    d.filter.is_some() && d.ios.is_none() && d.topk.is_none() && d.need_raw.is_none() && d.raw.is_empty()
}

/// `run_rows_in::<true>` (format 5's instance, out of `run_rows`' way).
#[cold]
#[inline(never)]
fn run_rows_passed(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, stopped: &dyn Fn() -> bool, scratch: &mut super::pipe::Scratch, lazy: &mut LazyBuf) -> bool {
    run_rows_in::<true>(scan, out, d, stopped, scratch, lazy, None)
}

/// Rows of column blocks a filter passed in the batch, decoded from the blocks' columns
/// (`run_rows_passed`; tests check it ran).
pub static PASSED_COL_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline(always)]
fn run_rows_in<'d, const C: bool>(
    scan: &mut Reader<'_>,
    out: Sender<Msg>,
    d: &'d Decode,
    stopped: &dyn Fn() -> bool,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    held: Option<&mut Option<super::partial::Partials<'d>>>,
) -> bool {
    {
        // (Rows a run given up left in the stages.)
        scratch.forget();
        if let Some(spec) = &d.spec {
            return work_partial(scan, &out, d, spec, stopped, scratch, lazy, held);
        }
        let mut batch = Vec::with_capacity(BATCH);
        // (Rows read since the last item sent.)
        let mut read = 0u32;
        let mut n = 0u32;
        let mut err = None;
        let mut top = lazy.top.take().or_else(|| {
            d.topk.as_ref().map(|w| Top { t: w.t, on: Some(w.heap.clone()), seen: 0, heap: std::collections::BinaryHeap::new() })
        });
        let mut skipped = 0u32;
        // (A row's length before its computed values.)
        let base = d.missing.len() + usize::from(d.with_key);
        // Column-only projections can inspect the first key before making a row.
        let mut top_col = if d.ios.is_none() && d.need_raw.is_none() && d.raw.is_empty() && d.extra.iter().all(|k| matches!(k, K::Col(_))) {
            d.topk.as_ref().and_then(|w| match d.extra.get(w.t.col) {
                Some(K::Col(col)) => Some(*col),
                _ => None,
            })
        } else {
            None
        };
        let mut consecutive_kept = 0;
        // (Rows a batch filter or probe drops before they're made: `Pre`.)
        let mut pre = match scan.fills() {
            true => Pre::new(d, None),
            false => None,
        };
        // (Rows of column blocks no batch kernel reads, nothing computed over: their own loop.)
        if pre.is_none() && scan.lazy.is_some() && cols_rows_fit(d) {
            return run_rows_cols(scan, out, d, stopped, scratch, lazy);
        }
        let mut dropped = 0u32;
        let mut passed = false;
        let fill_passed = scan.passed();
        let (mut colrow, mut cbuf) = (None, Vec::new());
        while let Some(r) = scan.next_row_with::<C>(pre.as_mut().filter(|p| !p.off), &mut dropped, &mut passed, &mut colrow) {
            n = n.wrapping_add(1);
            if n % 1024 == 1023 && stopped() {
                return false;
            }
            read += 1 + std::mem::take(&mut dropped) + fill_passed.take() as u32;
            let (key, bytes) = match r {
                Ok(kv) => kv,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            };
            // (Filtered in place when nothing is computed over the row: a row the filter
            // rejects is never made.)
            let in_place = d.ios.is_none() && d.extra.is_empty() && d.topk.is_none() && d.need_raw.is_none();
            let mut top_checked = false;
            let (row, done) = if let Some(col) = top_col {
                let made = if !d.filtered && col < d.missing.len() && !crate::storage::toast::has_external(bytes) {
                    d.inline_col(bytes, col).and_then(|value| {
                        top_checked = true;
                        if top.as_mut().is_some_and(|t| t.drops(&value)) {
                            consecutive_kept = 0;
                            skipped += 1;
                            return Ok(None);
                        }
                        Ok(Some((d.row_with(key, bytes, d.need.as_ref())?, true)))
                    })
                } else {
                    lazy.read(d, key, bytes).and_then(|lz| {
                        let done = match (&d.filter, d.filtered) {
                            (_, false) => true,
                            (Some(_), true) if passed => true,
                            (Some(f), true) => match f.passes(&lz) {
                                Some(true) => true,
                                Some(false) => return Ok(None),
                                None => false,
                            },
                            (None, true) => false,
                        };
                        if done
                            && let Some(key) = super::kernel::Cols::col(&lz, col)
                            && let Some(t) = &mut top
                        {
                            top_checked = true;
                            if t.drops(key) {
                                consecutive_kept = 0;
                                skipped += 1;
                                return Ok(None);
                            }
                        }
                        Ok(Some((if done { lz.into_row_passed()? } else { lz.into_row()? }, done)))
                    })
                };
                match made {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            } else {
                match (&d.filter, in_place) {
                    // (A row of a column block the batch filter passed: decoded from the block.)
                    // (Its columns only the filter reads NULL, never decoded: `into_row_passed`.)
                    (Some(_), true) if C && let Some((blk, row)) = colrow.take() => {
                        let mut r = Vec::new();
                        match d.row_cols(key, &blk, row, &mut r, &mut cbuf, d.late.as_deref()) {
                            Ok(()) => {
                                PASSED_COL_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                (r, true)
                            }
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    (Some(f), true) => {
                        let made = lazy.read(d, key, bytes).and_then(|lz| match if passed { Some(true) } else { f.passes(&lz) } {
                            Some(false) => Ok(None),
                            Some(_) => Ok(Some((lz.into_row_passed()?, true))),
                            None => Ok(Some((lz.into_row()?, false))),
                        });
                        match made {
                            Ok(Some(r)) => r,
                            Ok(None) => continue,
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    // (Computed values over a row of a column block the batch filter passed: the row
                    // decoded from the block, every column it needs (no column late: a scan with
                    // computed values decodes none so, `late` None in `start_parallel`), the values
                    // made below over the row alone; its bytes are empty, which nothing here reads:
                    // `with_extra` reads them only for `need_raw`, the top's key only for `topk`,
                    // both out of `cols_passed_fit`. A `Pre` turned off passes no row, so none
                    // comes this way then.)
                    _ if C && let Some((blk, row)) = colrow.take() => {
                        debug_assert!(d.need_raw.is_none() && d.raw.is_empty() && d.topk.is_none(), "a passed row of a column block read from its bytes");
                        let mut r = Vec::new();
                        match d.row_cols(key, &blk, row, &mut r, &mut cbuf, None) {
                            Ok(()) => {
                                PASSED_COL_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                (r, true)
                            }
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        }
                    }
                    _ => {
                        let mask = d.need_raw.as_ref().or(d.need.as_ref());
                        let made = lazy.splice(key, bytes, mask.map(|m| &m[..])).and_then(|b| d.row_with(key, &b, mask));
                        let row = match made {
                            Ok(row) => row,
                            Err(e) => {
                                err = Some(e);
                                break;
                            }
                        };
                        let done = match (&d.filter, d.filtered) {
                            (_, false) => true,
                            (Some(_), true) if passed => true,
                            (Some(f), true) => match f.passes(&row) {
                                Some(true) => true,
                                Some(false) => continue,
                                None => false,
                            },
                            (None, true) => false,
                        };
                        (row, done)
                    }
                }
            };
            if top_checked {
                consecutive_kept += 1;
                if consecutive_kept >= BATCH {
                    // A full batch without a discard: normal decoding costs less
                    // when first keys tie or keep improving. Keep the same heap.
                    top_col = None;
                }
            }
            let row = if d.extra.is_empty() {
                row
            } else {
                match d.with_extra(key, bytes, row, done, lazy) {
                    Ok(row) => row,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            };
            // (A row the filter is done with is the sort's: counted, and with its key, kept
            // in the worker's heap or dropped.)
            if done && !top_checked && let Some(t) = &mut top {
                match row.get(base + t.t.col) {
                    Some(key) if t.drops(key) => {
                        skipped += 1;
                        continue;
                    }
                    Some(_) => {}
                    None => t.seen += 1,
                }
            }
            let to_batch: &mut dyn FnMut(super::pipe::Joined, u8) = &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read)));
            if d.stages.is_empty() {
                batch.push((row, 0, done, std::mem::take(&mut read)));
            } else if !done {
                // (After the rows the stages hold, which came before it.)
                super::pipe::drain(&d.stages, scratch, to_batch);
                batch.push((row, 0, done, std::mem::take(&mut read)));
            } else {
                super::pipe::run_stages(&d.stages, 0, row, scratch, to_batch);
            }
            if batch.len() >= BATCH && out.send(Msg::Rows(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)))).is_err() {
                // (The scan was dropped: nothing reads on.)
                return false;
            }
        }
        if !d.stages.is_empty() {
            super::pipe::drain(&d.stages, scratch, &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read))));
        }
        if !batch.is_empty() && out.send(Msg::Rows(batch)).is_err() {
            return false;
        }
        scan.credit_all();
        read += dropped + fill_passed.take() as u32;
        // topk_slots_fit bounds the slots of numeric column heaps.
        // Leave variable-sized numeric values and distance heaps
        // bounded by the current chunk as before.
        use crate::types::DataType::{Float4, Float8, Int2, Int4, Int8};
        if let Some(t) = &top
            && let Some(K::Col(i)) = d.extra.get(t.t.col)
            && matches!(d.types.get(*i), Some(Int2 | Int4 | Int8 | Float4 | Float8))
        {
            lazy.top = top;
        }
        // (The chunk's lookups counted before its end is.)
        scratch.flush(&d.stages);
        let _ = out.send(match err {
            Some(e) => Msg::Err(e),
            None => Msg::Done(read, skipped),
        });
        true
    }
}

/// `run_rows` of an index-only scan below a hash join's probe (`Decode::ahead`): each entry's
/// columns are read into a buffer, the filter runs over them as it runs over the row, and
/// an entry it passes is made a row only when the probe's table has a candidate for its key
/// (as `Probe::matches` makes the key of the row): the probe would drop the row. Every entry
/// is counted as read, the rows that go on are the ones `run_rows` sends, in its order.
#[inline(never)]
fn run_ios_ahead(scan: &mut Reader<'_>, out: Sender<Msg>, d: &Decode, a: &IosAhead, stopped: &dyn Fn() -> bool, scratch: &mut super::pipe::Scratch, lazy: &LazyBuf) -> bool {
    use super::kernel::Cols;
    let Some(super::pipe::Stage::Hash(p)) = d.stages.first().map(|s| &**s) else { return false };
    let cols = d.ios.as_deref().unwrap_or(&[]);
    let cols = &cols[..ios_read(cols, d.need.as_ref())];
    let mut batch = Vec::with_capacity(BATCH);
    let (mut read, mut n) = (0u32, 0u32);
    let mut err = None;
    let mut ios = IosRow { width: d.missing.len(), vals: Vec::with_capacity(cols.len()) };
    let mut key: Vec<Value> = Vec::with_capacity(a.keys.len());
    // (Entries whose key was looked up, those turned away, and whether the chunk goes on
    // looking: `IOS_AHEAD_WINDOW`.)
    let (mut tried, mut won, mut on) = (0u32, 0u32, true);
    let mut turned = 0u64;
    while let Some(r) = scan.next_row() {
        n = n.wrapping_add(1);
        if n % 1024 == 1023 && stopped() {
            return false;
        }
        read += 1;
        let (k, bytes) = match r {
            Ok(kv) => kv,
            Err(e) => {
                err = Some(e);
                break;
            }
        };
        // (An entry `run_rows` would read through its out-of-line values: as it does.)
        let made = if crate::storage::toast::has_external(bytes) {
            lazy.splice(k, bytes, d.need.as_deref()).and_then(|b| d.row_with(k, &b, d.need.as_ref())).map(|row| {
                let pass = filter_pass(d, &row);
                (pass != Some(false)).then_some((row, pass == Some(true)))
            })
        } else {
            (|| {
                super::pipe::truncate_vals(&mut ios.vals);
                let mut pos = 8;
                // (The key's columns alone first, where the filter can wait: `IosAhead::first`.)
                let looks = on;
                let early = a.first.filter(|_| looks);
                let mut read = |ios: &mut IosRow, cols: &[(usize, crate::types::DataType, bool)]| {
                    for (col, ty, desc) in cols {
                        match crate::storage::keys::decode_index_value(bytes, &mut pos, ty, *desc) {
                            Some(v) => ios.vals.push((*col, v)),
                            None => return Err(internal("an index entry that doesn't decode")),
                        }
                    }
                    Ok(())
                };
                // (Whether the probe's table has no candidate for the entry's key.)
                let mut unmatched = |ios: &IosRow| {
                    super::pipe::truncate_row(&mut key, 0);
                    for &(c, nm) in a.keys.iter() {
                        key.push(super::pipe::norm(ios.col(c).cloned().unwrap_or(Value::Null), nm));
                    }
                    let none = p.built.lookup(&key).1 == 0;
                    tried += 1;
                    won += none as u32;
                    if tried == IOS_AHEAD_WINDOW {
                        on = won * 4 >= tried;
                    }
                    turned += none as u64;
                    none
                };
                let split = early.unwrap_or(cols.len());
                read(&mut ios, &cols[..split])?;
                if early.is_some() && unmatched(&ios) {
                    return Ok(None);
                }
                read(&mut ios, &cols[split..])?;
                let pass = filter_pass(d, &ios);
                if pass == Some(false) {
                    return Ok(None);
                }
                if pass == Some(true) && early.is_none() && looks && unmatched(&ios) {
                    return Ok(None);
                }
                let mut row = vec![Value::Null; ios.width];
                for (i, v) in ios.vals.drain(..) {
                    row[i] = v;
                }
                Ok(Some((row, pass == Some(true))))
            })()
        };
        let (row, done) = match made {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => {
                err = Some(e);
                break;
            }
        };
        let to_batch: &mut dyn FnMut(super::pipe::Joined, u8) = &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read)));
        if !done {
            // (After the rows the stages hold, which came before it.)
            super::pipe::drain(&d.stages, scratch, to_batch);
            batch.push((row, 0, done, std::mem::take(&mut read)));
        } else {
            super::pipe::run_stages(&d.stages, 0, row, scratch, to_batch);
        }
        if batch.len() >= BATCH && out.send(Msg::Rows(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)))).is_err() {
            return false;
        }
    }
    IOS_TURNED_AWAY.fetch_add(turned, std::sync::atomic::Ordering::Relaxed);
    super::pipe::drain(&d.stages, scratch, &mut |r, lvl| batch.push((r.into_row(), lvl, true, std::mem::take(&mut read))));
    if !batch.is_empty() && out.send(Msg::Rows(batch)).is_err() {
        return false;
    }
    scratch.flush(&d.stages);
    let _ = out.send(match err {
        Some(e) => Msg::Err(e),
        None => Msg::Done(read, 0),
    });
    true
}

impl ParScan {
    /// The rows left of the batch `next_piece` is handing out, as it would give them one by
    /// one (`Piece::Row`'s fields; none: the batch is at its end, or the scan gives parts).
    pub fn rest_of_batch(&mut self) -> std::vec::IntoIter<Item> {
        std::mem::replace(&mut self.batch, Vec::new().into_iter())
    }

    /// Rows dropped after the last row returned (at the scan's end).
    pub fn trailing(&mut self) -> u32 {
        std::mem::take(&mut self.carry).saturating_add(self.passed())
    }

    /// The rows the workers' fills passed over by their keys (storage format 5, `fill_wants`):
    /// read, as the rows a `Pre` drops are; the key set has their count (`KeySet::passed`).
    #[cold]
    #[inline(never)]
    fn passed(&self) -> u32 {
        let n = self.keyed.as_ref().map_or(0, |k| k.passed.swap(0, std::sync::atomic::Ordering::Relaxed));
        n.min(u32::MAX as u64) as u32
    }
}

/// Whether a row passes the scan's filter in a worker (None: the executor's thread decides).
fn filter_pass<R: super::kernel::Cols + ?Sized>(d: &Decode, row: &R) -> Option<bool> {
    match &d.filter {
        Some(f) => f.passes(row),
        None if d.filtered => None,
        None => Some(true),
    }
}

/// Parts sent at a time, at most (rows aggregated).
const PART_ROWS: usize = 1 << 16;

/// The groups of a part a worker keeps from chunk to chunk (`Spec::unordered`), at most.
const HELD_GROUPS: usize = 1 << 17;

/// A chunk aggregated (`partial`): false when nothing receives any more. An unordered
/// aggregation (`Spec::unordered`) keeps the worker's part from chunk to chunk (`held`), sent
/// when it holds `HELD_GROUPS` groups and at the scan's end (its rows read sent apart); rows
/// left to the serial path go without it.
#[allow(clippy::too_many_arguments)]
fn work_partial<'d>(
    scan: &mut Reader<'_>,
    out: &Sender<Msg>,
    d: &'d Decode,
    spec: &'d super::partial::Spec,
    stopped: &dyn Fn() -> bool,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    held: Option<&mut Option<super::partial::Partials<'d>>>,
) -> bool {
    match held {
        Some(h) => {
            let pa = h.take().unwrap_or_else(|| super::partial::Partials::new(spec));
            let (ok, pa) = partial_chunk(scan, out, d, spec, stopped, scratch, lazy, true, pa);
            *h = Some(pa);
            ok
        }
        None => partial_chunk(scan, out, d, spec, stopped, scratch, lazy, false, super::partial::Partials::new(spec)).0,
    }
}

/// `work_partial`'s chunk, its part owned while the rows go into it (`keep`: an unordered
/// aggregation's, kept after it): whether anything still receives, and the part.
#[allow(clippy::too_many_arguments)]
fn partial_chunk<'d>(
    scan: &mut Reader<'_>,
    out: &Sender<Msg>,
    d: &'d Decode,
    spec: &'d super::partial::Spec,
    stopped: &dyn Fn() -> bool,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    keep: bool,
    mut pa: super::partial::Partials<'d>,
) -> (bool, super::partial::Partials<'d>) {
    use super::partial::{Partials, Seg};
    let full = |pa: &Partials| if keep { pa.groups() >= HELD_GROUPS } else { pa.rows() >= PART_ROWS };
    // (Rows read and not counted in a part yet.)
    let mut read = 0u64;
    // (Rows the fill passed, read all the same: `Reader::passed`.)
    let fill_passed = scan.passed();
    let send_part = |pa: &mut Partials, read: &mut u64| {
        if keep {
            // (The rows read so far go now, in the chunk's order, in a part of no groups:
            // counted where the serial scan counts them, an error's too.)
            if pa.groups() >= HELD_GROUPS
                && let Some(p) = pa.take()
                && out.send(Msg::Seg(Seg::Part(p))).is_err()
            {
                return false;
            }
            let read = std::mem::take(read);
            return read == 0
                || out.send(Msg::Seg(Seg::Part(super::partial::Part { groups: super::partial::Groups::Values(Vec::new()), seq: Vec::new(), read, rows: 0 }))).is_ok();
        }
        pa.read(std::mem::take(read));
        match pa.take() {
            Some(p) => out.send(Msg::Seg(Seg::Part(p))).is_ok(),
            None => true,
        }
    };
    let top = d.stages.len() as u8;
    // (Rows a part can't take: sent in their place, the part so far first.)
    let mut serial: Vec<(Row, u8, bool)> = Vec::new();
    let mut n = 0usize;
    // (A fill's rows a batch at a time as columns, when the filter and aggregates have
    // batch kernels, or below hash joins the bottom one's probe: `vector`. A row they can't
    // do goes through the row path in its place.)
    let mut pre = match scan.fills() {
        true => Pre::new(d, Some(spec)),
        false => None,
    };
    // (Rows read for their values alone: the fills leave a row block's keys unmade.)
    scan.keyless = pre.as_ref().is_some_and(|p| p.keyless(d)) && scan.lazy.is_none() && scan.want.is_none();
    let mut pre_off = false;
    // (What each decoded row comes to, `Pre::fates`.)
    let mut fates: Vec<u8> = Vec::new();
    // (Rows only counted, none read (`Pre::counts`): from the second run on, once the batch
    // aggregated one.)
    let mut counting = false;
    // (Storage format 5: the row path reads a column block's row left unmade from the block's
    // columns, `partial_col_row`, not made whole. Not a scan reading its rows' keys.)
    let col_rows = scan.lazy.is_some() && d.ios.is_none() && !d.with_key;
    let mut col_read = 0u64;
    loop {
        if pre_off {
            pre = None;
        }
        if let Some(pre) = &mut pre {
            let run = match counting {
                true => scan.next_count(),
                false => scan.next_run(),
            };
            if !matches!(run, Some(Ok(_))) {
                scan.credit_all();
            }
            read += fill_passed.take();
            let run = match run {
                Some(Ok(run)) => run,
                Some(Err(e)) => return (send_part(&mut pa, &mut read) && out.send(Msg::Err(e)).is_ok(), pa),
                None => break,
            };
            n += run.len();
            if n % 4096 < run.len() && stopped() {
                return (false, pa);
            }
            match pre.plan.reads || pre.plan.filter.is_some() {
                true => match scan.lazy.as_deref() {
                    Some(l) if !l.is_empty() => pre.decode_lazy(scan.batch, l, run.clone()),
                    _ => pre.decode(scan.batch, run.clone()),
                },
                false => pre.decode_none(run.len()),
            }
            let pa_run = run.len();
            // (The whole run at once where the batch decides every row; else row by row.)
            if pre.aggregate(&mut pa) {
                counting = counting || (pre.counts(spec) && scan.can_count());
                read += pa_run as u64;
                pre.worth(pa_run, pa_run as u64);
                RUN_ROWS.fetch_add(pa_run as u64, std::sync::atomic::Ordering::Relaxed);
                if full(&pa) && !send_part(&mut pa, &mut read) {
                    return (false, pa);
                }
                continue;
            }
            // (A counted run's rows aren't in the batch for the row path. Unreachable: `Pre::
            // counts` takes only plans the batch aggregates whole. Were one refused, its rows go
            // into the part one at a time as the row path's kernel adds them, which reads no
            // column of a count(*).)
            if counting {
                debug_assert!(false, "a counted run the batch didn't aggregate");
                for r in 0..pa_run {
                    let added = pa.batch_row(&pre.plan, &pre.cols, &pre.nums, r);
                    debug_assert!(added, "a counted row the part didn't take");
                }
                read += pa_run as u64;
                if full(&pa) && !send_part(&mut pa, &mut read) {
                    return (false, pa);
                }
                continue;
            }
            pre.eval_nums();
            pre.fates(&mut fates);
            // (The rows of column blocks the row path reads made, of this run: not those the probe
            // takes as columns, `Pre::joins`.)
            if let Some(l) = &mut scan.lazy
                && !l.is_empty()
            {
                let r = run.clone();
                l.make_cols(scan.batch, r.start, &|i| i < r.end && fates[i - r.start] != DROP && !pre.joins(i - r.start), scan.mask.as_deref());
            }
            let mut taken = 0;
            for (r, i) in run.enumerate() {
                use super::vector::Tri;
                read += 1;
                let fate = fates[r];
                if fate == DROP {
                    taken += 1;
                    continue;
                }
                let aggregated = pre.agg
                    && !pre.odd[r]
                    && pre.tri[r] == Tri::T
                    && pre.plan.probe.is_none()
                    && pa.batch_row(&pre.plan, &pre.cols, &pre.nums, r);
                if aggregated || (!pre.odd[r] && pre.tri[r] == Tri::T && pre.joined(r, &mut pa, &mut serial)) {
                    taken += 1;
                } else {
                    let (k, v) = scan.batch.get(i);
                    if let Err(e) = partial_row(d, &mut pa, &mut serial, scratch, lazy, top, k, v, fate == PASSED) {
                        return (send_part(&mut pa, &mut read) && out.send(Msg::Err(e)).is_ok(), pa);
                    }
                }
                if !serial.is_empty() {
                    if !send_part(&mut pa, &mut read) || out.send(Msg::Seg(Seg::Rows(std::mem::take(&mut serial)))).is_err() {
                        return (false, pa);
                    }
                } else if full(&pa) && !send_part(&mut pa, &mut read) {
                    return (false, pa);
                }
            }
            pre.repick(&fates);
            if !pre.worth(pa_run, taken) {
                pre_off = true;
                scan.keyless = false;
            }
            continue;
        }
        // (The row path below, a column block's row left unmade read from its columns.)
        if col_rows {
            let Some(made) = partial_col_next(scan, d, &mut pa, &mut serial, scratch, lazy, top, &mut col_read) else {
                scan.credit_all();
                read += fill_passed.take();
                COL_PART_ROWS.fetch_add(col_read, std::sync::atomic::Ordering::Relaxed);
                break;
            };
            n += 1;
            if n.is_multiple_of(4096) && stopped() {
                return (false, pa);
            }
            read += 1 + fill_passed.take();
            if let Err(e) = made {
                return (send_part(&mut pa, &mut read) && out.send(Msg::Err(e)).is_ok(), pa);
            }
            if !serial.is_empty() {
                if !send_part(&mut pa, &mut read) || out.send(Msg::Seg(Seg::Rows(std::mem::take(&mut serial)))).is_err() {
                    return (false, pa);
                }
            } else if full(&pa) && !send_part(&mut pa, &mut read) {
                return (false, pa);
            }
            continue;
        }
        let Some(r) = scan.next_row() else {
            scan.credit_all();
            read += fill_passed.take();
            break;
        };
        n += 1;
        if n.is_multiple_of(4096) && stopped() {
            return (false, pa);
        }
        read += 1 + fill_passed.take();
        let (k, v) = match r {
            Ok(e) => e,
            Err(e) => return (send_part(&mut pa, &mut read) && out.send(Msg::Err(e)).is_ok(), pa),
        };
        if let Err(e) = partial_row(d, &mut pa, &mut serial, scratch, lazy, top, k, v, false) {
            return (send_part(&mut pa, &mut read) && out.send(Msg::Err(e)).is_ok(), pa);
        }
        if !serial.is_empty() {
            if !send_part(&mut pa, &mut read) || out.send(Msg::Seg(Seg::Rows(std::mem::take(&mut serial)))).is_err() {
                return (false, pa);
            }
        } else if full(&pa) && !send_part(&mut pa, &mut read) {
            return (false, pa);
        }
    }
    // (The rows the stages hold, in their place.)
    if !d.stages.is_empty() {
        super::pipe::drain(&d.stages, scratch, &mut |r, lvl| joined_to(&mut pa, &mut serial, top, r, lvl));
        if !serial.is_empty() && (!send_part(&mut pa, &mut read) || out.send(Msg::Seg(Seg::Rows(std::mem::take(&mut serial)))).is_err()) {
            return (false, pa);
        }
    }
    scratch.flush(&d.stages);
    (send_part(&mut pa, &mut read) && out.send(Msg::Done(0, 0)).is_ok(), pa)
}

/// A joined row of an aggregating scan's stages, aggregated while nothing went to the
/// serial path before it, else queued in `serial` after it, in its place.
fn joined_to(pa: &mut super::partial::Partials, serial: &mut Vec<(Row, u8, bool)>, top: u8, r: super::pipe::Joined, lvl: u8) {
    if !serial.is_empty() || lvl != top || !pa.row(&r) {
        serial.push((r.into_row(), lvl, true));
    }
}

/// Whether aggregating scans read fills as column batches (`vector`; tests compare both).
fn vectors() -> bool {
    NO_VECTORS.load(std::sync::atomic::Ordering::Relaxed) == 0
}

/// Callers of `without_vectors` running (process-wide: the workers read it too; both paths
/// give the same results, so other statements running meanwhile see no difference).
static NO_VECTORS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Runs `f` with aggregating scans reading row by row (tests: the column path against the
/// row path).
#[doc(hidden)]
pub fn without_vectors<R>(f: impl FnOnce() -> R) -> R {
    struct Off;
    impl Drop for Off {
        fn drop(&mut self) {
            NO_VECTORS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    NO_VECTORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _off = Off;
    f()
}

/// How many of an index-only scan's columns are decoded: up to the last one `need` marks
/// (a count's none; the entry's values come in their order).
fn ios_read(cols: &[(usize, crate::types::DataType, bool)], need: Option<&Arc<[bool]>>) -> usize {
    match need {
        Some(n) => cols.iter().rposition(|c| n.get(c.0).copied().unwrap_or(true)).map_or(0, |i| i + 1),
        None => cols.len(),
    }
}

static NULL: Value = Value::Null;

/// An index-only scan's row as its entry gives it (`Decode::ios_row`): the columns decoded,
/// every other one NULL, made into a row only when the part can't take it.
struct IosRow {
    width: usize,
    vals: Vec<(usize, Value)>,
}

impl super::kernel::Cols for IosRow {
    fn col(&self, i: usize) -> Option<&Value> {
        (i < self.width).then(|| self.vals.iter().find(|v| v.0 == i).map_or(&NULL, |v| &v.1))
    }
}

impl IosRow {
    fn into_row(self) -> Row {
        let mut row = vec![Value::Null; self.width];
        for (i, v) in self.vals {
            row[i] = v;
        }
        row
    }
}

/// Rows aggregated through column batches (`vector`; tests: which path ran).
pub static VECTOR_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Of them, rows aggregated a whole batch at a time (`Partials::batch_run`; tests).
pub static RUN_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One stored row of an aggregating scan through the row path: read in place, filtered,
/// aggregated or queued in `serial` (with the joins' rows it makes), in order. `passed`: the
/// batch found the whole filter true for it (`Pre::fate`), not evaluated again. (Its copy for
/// a column block's row left unmade is `partial_col_row`: a fix to one is a fix to both.)
#[allow(clippy::too_many_arguments)]
fn partial_row(
    d: &Decode,
    pa: &mut super::partial::Partials,
    serial: &mut Vec<(Row, u8, bool)>,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    top: u8,
    k: &[u8],
    v: &[u8],
    passed: bool,
) -> Result<()> {
    // (Read in place: a row the filter rejects or the part takes is never made.)
    let row = match &d.ios {
        None => lazy.read(d, k, v).and_then(|lazy| {
            let pass = if passed { Some(true) } else { filter_pass(d, &lazy) };
            match pass {
                Some(false) => Ok(None),
                Some(true) if d.stages.is_empty() && pa.row(&lazy) => Ok(None),
                Some(true) => lazy.into_row_passed().map(|row| Some((row, pass))),
                _ => lazy.into_row().map(|row| Some((row, pass))),
            }
        }),
        // (An index entry read in place likewise, without the key column a row can carry.)
        Some(_) if !d.with_key => {
            // (An entry whose columns' bytes are those of the last row the part took, with no
            // filter or join to tell them apart: the same values, so the same group and counts,
            // taken again undecoded (`Partials::repeats`: a sorted index's runs of one key).)
            if d.filter.is_none() && !d.filtered && d.stages.is_empty() && v.get(8..).is_some_and(|b| pa.repeats(b)) && pa.repeat_last() {
                return Ok(());
            }
            d.ios_row(v, std::mem::take(&mut lazy.ios_vals)).map(|(ios, end)| {
                let pass = filter_pass(d, &ios);
                match pass {
                    Some(false) => None,
                    Some(true) if d.stages.is_empty() => {
                        let taken = pa.row(&ios);
                        pa.note_span(taken && d.filter.is_none() && !d.filtered, &v[8..end]);
                        if taken {
                            lazy.ios_vals = ios.vals;
                            None
                        } else {
                            Some((ios.into_row(), pass))
                        }
                    }
                    _ => Some((ios.into_row(), pass)),
                }
            })
        }
        Some(_) => d.row(k, v).map(|row| {
            let pass = filter_pass(d, &row);
            Some((row, pass))
        }),
    };
    // (Whether the part was offered the row read in place already.)
    let offered = d.ios.is_none() || !d.with_key;
    let Some((row, pass)) = row? else { return Ok(()) };
    match pass {
        Some(false) => {}
        None => {
            // (After the rows the stages hold, which came before it.)
            if !d.stages.is_empty() {
                super::pipe::drain(&d.stages, scratch, &mut |r, lvl| joined_to(pa, serial, top, r, lvl));
            }
            serial.push((row, 0, false))
        }
        Some(true) if d.stages.is_empty() => {
            // (One read in place was offered to the part already.)
            if offered || !pa.row(&row) {
                serial.push((row, 0, true));
            }
        }
        Some(true) => {
            // (Each joined row in order: aggregated while nothing went to the serial
            // path before it, else after it, in its place.)
            super::pipe::run_stages(&d.stages, 0, row, scratch, &mut |r, lvl| joined_to(pa, serial, top, r, lvl));
        }
    }
    Ok(())
}

/// Rows of column blocks an aggregating scan's row path read from the blocks' columns
/// (`partial_col_row`; tests: which path ran).
pub static COL_PART_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `partial_chunk`'s row path over a reader of column blocks (storage format 5): its next row,
/// a column block's row left unmade read from the block's columns (`partial_col_row`), any other
/// through `partial_row`. None: the reader's end. (Out of line: in `partial_chunk` it changed the
/// form of the batch path's loop, `vector::Lanes::eval` inlined there: a `sum(a)` +0.3%.)
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn partial_col_next(
    scan: &mut Reader<'_>,
    d: &Decode,
    pa: &mut super::partial::Partials,
    serial: &mut Vec<(Row, u8, bool)>,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    top: u8,
    col_read: &mut u64,
) -> Option<Result<()>> {
    let r = scan.next_col_proj(&mut |blk, row| {
        *col_read += 1;
        partial_col_row(d, pa, serial, scratch, lazy, top, &[], blk, row)
    })?;
    Some(match r {
        Ok((k, Some(v))) => partial_row(d, pa, serial, scratch, lazy, top, k, v, false),
        Ok((_, None)) => Ok(()),
        Err(e) => Err(e),
    })
}

/// `partial_row` of a column block's row left unmade (storage format 5): read from the block's
/// columns (`LazyBuf::read_col`), the columns the scan reads alone, where `partial_row` reads
/// the row made whole. A copy of `partial_row`'s steps, not a second caller of it: a fix to one
/// is a fix to both (`parallel_scan::col_rows_aggregate_as_made_rows` compares the two).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn partial_col_row(
    d: &Decode,
    pa: &mut super::partial::Partials,
    serial: &mut Vec<(Row, u8, bool)>,
    scratch: &mut super::pipe::Scratch,
    lazy: &mut LazyBuf,
    top: u8,
    k: &[u8],
    blk: &crate::storage::sst::Block,
    row: u32,
) -> Result<()> {
    // (Read from the columns: a row the filter rejects or the part takes is never made.)
    let lz = lazy.read_col(d, k, blk, row);
    let pass = filter_pass(d, &lz);
    let made = match pass {
        Some(false) => return Ok(()),
        Some(true) if d.stages.is_empty() && pa.row(&lz) => return Ok(()),
        Some(true) => lz.into_row_passed()?,
        _ => lz.into_row()?,
    };
    match pass {
        Some(false) => {}
        None => {
            // (After the rows the stages hold, which came before it.)
            if !d.stages.is_empty() {
                super::pipe::drain(&d.stages, scratch, &mut |r, lvl| joined_to(pa, serial, top, r, lvl));
            }
            serial.push((made, 0, false))
        }
        // (Offered to the part already.)
        Some(true) if d.stages.is_empty() => serial.push((made, 0, true)),
        Some(true) => {
            // (Each joined row in order: aggregated while nothing went to the serial
            // path before it, else after it, in its place.)
            super::pipe::run_stages(&d.stages, 0, made, scratch, &mut |r, lvl| joined_to(pa, serial, top, r, lvl));
        }
    }
    Ok(())
}

/// Keys cutting [lo, hi] into `n` ranges of about equal width (as numbers over the bytes
/// after their common prefix), increasing, all above `lo` and at most `hi`.
pub fn split_keys(lo: &[u8], hi: &[u8], n: usize) -> Vec<Vec<u8>> {
    let cp = lo.iter().zip(hi).take_while(|(a, b)| a == b).count();
    let word = |k: &[u8]| {
        let mut w = [0u8; 8];
        for (i, b) in k.iter().skip(cp).take(8).enumerate() {
            w[i] = *b;
        }
        u64::from_be_bytes(w)
    };
    let (a, b) = (word(lo), word(hi));
    let mut out: Vec<Vec<u8>> = Vec::new();
    if b <= a {
        return out;
    }
    for j in 1..n as u128 {
        let v = a as u128 + (b - a) as u128 * j / n as u128;
        let mut k = lo[..cp].to_vec();
        k.extend_from_slice(&(v as u64).to_be_bytes());
        if k.as_slice() > lo && k.as_slice() <= hi && out.last().is_none_or(|l| *l < k) {
            out.push(k);
        }
    }
    out
}

impl ParScan {
    /// Read the chunks `scans` (consecutive key ranges, in order) with up to `workers`
    /// threads of a pool of `pool` (None: none could start).
    pub fn start(scans: Vec<Source>, workers: usize, pool: usize, d: Decode) -> Option<ParScan> {
        let reserved = reserve(workers, pool);
        let workers = reserved;
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let d = Arc::new(d);
        let keyed = d.keyed.clone();
        let flat = makes_flat(&d);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tail_tx, tail) = match d.spec.as_ref().is_some_and(|s| s.unordered) {
            true => {
                let (tx, rx) = channel::<Msg>();
                (Some(tx), Some(rx))
            }
            false => (None, None),
        };
        let workers = (0..workers)
            .filter_map(|i| {
                let (rx, d, stop, tail) = (rx.clone(), d.clone(), stop.clone(), tail_tx.clone());
                std::thread::Builder::new()
                    .name(format!("roll-scan-{i}"))
                    .spawn(move || work(rx, d, stop, tail))
                    .ok()
            })
            .collect::<Vec<_>>();
        drop(tail_tx);
        // (Threads that didn't start go back to the pool.)
        ACTIVE.fetch_sub(reserved - workers.len(), std::sync::atomic::Ordering::AcqRel);
        if workers.is_empty() {
            return None;
        }
        STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        STARTED_HERE.with(|n| n.set(n.get() + 1));
        if !d.stages.is_empty() {
            PIPELINED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let mut p = ParScan {
            pending: scans.into(),
            results: VecDeque::new(),
            jobs: Some(tx),
            batch: Vec::new().into_iter(),
            seg: Vec::new().into_iter(),
            workers: Vec::new(),
            carry: 0,
            skipped: 0,
            stop,
            inline: None,
            tail,
            keyed,
            flat,
            stored: false,
        };
        let ahead = workers.len() * AHEAD + 1;
        p.workers = workers;
        for _ in 0..ahead {
            p.hand_out();
        }
        Some(p)
    }

    /// The scan run on the executor's thread, a chunk at a time as its rows are asked for:
    /// what workers do with each row (decoding only what is read, filtering by kernels,
    /// aggregating, computing), without threads, for a table too small for them to pay.
    pub fn start_inline(scans: Vec<Source>, d: Decode) -> ParScan {
        INLINE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let lazy = LazyBuf::new(&d);
        let keyed = d.keyed.clone();
        let flat = makes_flat(&d);
        ParScan {
            pending: scans.into(),
            results: VecDeque::new(),
            jobs: None,
            batch: Vec::new().into_iter(),
            seg: Vec::new().into_iter(),
            workers: Vec::new(),
            carry: 0,
            skipped: 0,
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inline: Some(Box::new(Inline { cur: None, d: Arc::new(d), scratch: Default::default(), lazy, batch: RowBatch::default() })),
            tail: None,
            keyed,
            flat,
            stored: false,
        }
    }

    /// How many chunks to cut a scan into for `workers` threads.
    pub fn chunks(workers: usize) -> usize {
        workers * chunks_per_worker()
    }

    /// Each ordered part rebuilds its groups at every cut. With recurring
    /// keys, aim for sixteen rows per group while keeping enough ranges
    /// for the workers to balance. The row id span bounds read-ahead
    /// independently of ANALYZE. Tests can still specify a chunk count.
    pub(super) fn grouped_chunks(workers: usize, span: u64, distinct: f32) -> usize {
        let n = Self::chunks(workers);
        if CHUNKS_HERE.with(|c| c.get() != 0) || !(1.0..=2048.0).contains(&distinct) {
            return n;
        }
        let target = (distinct as u64 * 16).min(16_384);
        n.min(span.div_ceil(target).max(workers as u64 * 4) as usize)
    }

    fn hand_out(&mut self) {
        // (An inline scan runs its chunks as they are reached: `next_piece`.)
        if self.inline.is_some() {
            return;
        }
        let Some(scan) = self.pending.pop_front() else { return };
        let (out, rx) = channel();
        self.results.push_back(rx);
        // (A send fails only once every worker is gone: `next` reports it.)
        if let Some(tx) = &self.jobs {
            let _ = tx.send(Job { scan, out });
        }
    }

    /// The next row or part (None: the scan's end).
    pub fn next_piece(&mut self) -> Result<Option<Piece>> {
        use super::partial::Seg;
        loop {
            if let Some((row, lvl, done, read)) = self.batch.next() {
                return Ok(Some(Piece::Row(row, lvl, done, read + std::mem::take(&mut self.carry))));
            }
            if let Some((row, lvl, done)) = self.seg.next() {
                return Ok(Some(Piece::Row(row, lvl, done, std::mem::take(&mut self.carry))));
            }
            if self.results.is_empty()
                && let Some(i) = &mut self.inline
            {
                // (A slice of the chunk at a time: what it holds and how long the executor's
                // thread goes without checking for a cancel stay bounded.)
                let Inline { cur, d, scratch, lazy, batch } = &mut **i;
                if cur.is_none() {
                    *cur = self.pending.pop_front();
                    batch.clear();
                }
                if let Some(c) = cur {
                    let (out, rx) = channel();
                    self.results.push_back(rx);
                    let mut rd = Reader::new(c, batch, INLINE_SLICE).for_decode(d);
                    run_rows(&mut rd, out, d, &|| false, scratch, lazy, None);
                    // (The reader dropped first: it makes the rows it left unmade.)
                    let done = rd.done;
                    drop(rd);
                    if done {
                        *cur = None;
                    }
                }
            }
            let Some(rx) = self.results.front() else {
                // (Every chunk done: the workers, told no more come, send their parts.)
                if let Some(t) = &self.tail {
                    self.jobs = None;
                    match t.recv() {
                        Ok(Msg::Seg(Seg::Part(p))) => return Ok(Some(Piece::Part(p))),
                        Ok(_) => return Err(internal("a parallel scan worker sent rows after its chunks")),
                        Err(_) => self.tail = None,
                    }
                }
                return Ok(None);
            };
            match rx.recv() {
                Ok(Msg::Rows(rows)) => self.batch = rows.into_iter(),
                Ok(Msg::Flat(vals, width, over)) => self.batch = rows_of(vals, width as usize, over).into_iter(),
                Ok(Msg::Stored(..)) => return Err(internal("a scan read by rows sent stored ones")),
                Ok(Msg::Seg(Seg::Part(p))) => return Ok(Some(Piece::Part(p))),
                Ok(Msg::Seg(Seg::Rows(rows))) => self.seg = rows.into_iter(),
                Ok(Msg::Err(e)) => {
                    self.results.clear();
                    self.pending.clear();
                    if let Some(i) = &mut self.inline {
                        i.cur = None;
                    }
                    return Err(e);
                }
                Ok(Msg::Done(read, skipped)) => {
                    self.skipped += skipped as usize;
                    SKIPPED.fetch_add(skipped as u64, std::sync::atomic::Ordering::Relaxed);
                    self.carry += read;
                    self.results.pop_front();
                    self.hand_out();
                }
                Err(_) => return Err(internal("a parallel scan worker stopped")),
            }
        }
    }
}

impl ParScan {
    /// Whether the scan's rows come as batches `next_flat` hands out whole.
    pub fn flat(&self) -> bool {
        self.flat
    }

    /// Before the scan's first row: its rows are to be read as they are stored
    /// (`next_stored`), when it runs on this thread and does nothing to a row but make it
    /// (`stores`). False: nothing changed.
    pub fn take_stored(&mut self) -> bool {
        let fits = self.results.is_empty() && self.jobs.is_none() && self.inline.as_ref().is_some_and(|i| i.cur.is_none() && stores(&i.d));
        self.stored = fits;
        fits
    }

    /// `take_stored` for a reader that picks the columns read out of each row
    /// (`stores_picked`): `next_stored`'s rows then have the other columns as they lie.
    pub fn take_stored_picked(&mut self) -> bool {
        let fits = self.results.is_empty() && self.jobs.is_none() && self.inline.as_ref().is_some_and(|i| i.cur.is_none() && stores_picked(&i.d));
        self.stored = fits;
        fits
    }

    /// The next batch of the scan's rows as they are stored and the rows read for it (its
    /// own and those read besides); None: the scan's end. For a scan that said yes to
    /// `take_stored`, read so from its first row to its last.
    pub fn next_stored(&mut self) -> Result<Option<(super::StoredBatch, u32)>> {
        if !self.stored {
            return Err(internal("a scan that doesn't hand on stored rows was asked for them"));
        }
        loop {
            if self.results.is_empty()
                && let Some(i) = &mut self.inline
            {
                // (As `next_piece`: a slice of the chunk at a time.)
                let Inline { cur, d, lazy, batch, .. } = &mut **i;
                if cur.is_none() {
                    *cur = self.pending.pop_front();
                    batch.clear();
                }
                if let Some(c) = cur {
                    let (out, rx) = channel();
                    self.results.push_back(rx);
                    let mut rd = Reader::new(c, batch, INLINE_SLICE).for_decode(d);
                    // (Some of the columns read, for a reader that picks them: `take_stored_picked`.)
                    match d.need.as_ref().filter(|n| n.len() < d.missing.len() || n.iter().any(|&x| !x)) {
                        Some(need) => run_rows_stored_picked(&mut rd, out, d, need, &|| false, lazy),
                        None => run_rows_stored(&mut rd, out, d, &|| false, lazy),
                    };
                    let done = rd.done;
                    drop(rd);
                    if done {
                        *cur = None;
                    }
                }
            }
            let Some(rx) = self.results.front() else {
                return Ok(None);
            };
            match rx.recv() {
                Ok(Msg::Stored(b, over)) => {
                    let read = b.ends.len() as u32 + over + std::mem::take(&mut self.carry);
                    return Ok(Some((b, read)));
                }
                Ok(Msg::Rows(_) | Msg::Flat(..) | Msg::Seg(_)) => return Err(internal("a scan read as stored sent rows")),
                Ok(Msg::Err(e)) => {
                    self.results.clear();
                    self.pending.clear();
                    if let Some(i) = &mut self.inline {
                        i.cur = None;
                    }
                    return Err(e);
                }
                Ok(Msg::Done(read, skipped)) => {
                    self.skipped += skipped as usize;
                    SKIPPED.fetch_add(skipped as u64, std::sync::atomic::Ordering::Relaxed);
                    self.carry += read;
                    self.results.pop_front();
                    self.hand_out();
                }
                Err(_) => return Err(internal("a parallel scan worker stopped")),
            }
        }
    }

    /// The next batch of the scan's rows as its chunk's reader made it: their values side by
    /// side in one vector, the rows' width, and the rows read for it (its own and those read
    /// besides), none made a vector of its own (`next_piece` makes each one, `rows_of`).
    /// None: the scan's end. For a scan whose rows are made of some columns alone
    /// (`flat`), read whole by a node that takes every batch so from the first
    /// (`Node::next_flat`).
    pub fn next_flat(&mut self) -> Result<Option<(Vec<Value>, usize, u32)>> {
        if !self.flat {
            return Err(internal("a scan that doesn't make batches was asked for one"));
        }
        loop {
            if self.results.is_empty()
                && let Some(i) = &mut self.inline
            {
                // (As `next_piece`: a slice of the chunk at a time.)
                let Inline { cur, d, scratch, lazy, batch } = &mut **i;
                if cur.is_none() {
                    *cur = self.pending.pop_front();
                    batch.clear();
                }
                if let Some(c) = cur {
                    let (out, rx) = channel();
                    self.results.push_back(rx);
                    let mut rd = Reader::new(c, batch, INLINE_SLICE).for_decode(d);
                    run_rows(&mut rd, out, d, &|| false, scratch, lazy, None);
                    let done = rd.done;
                    drop(rd);
                    if done {
                        *cur = None;
                    }
                }
            }
            let Some(rx) = self.results.front() else {
                return Ok(None);
            };
            match rx.recv() {
                Ok(Msg::Flat(vals, width, over)) => {
                    let width = (width as usize).max(1);
                    let read = (vals.len() / width) as u32 + over + std::mem::take(&mut self.carry);
                    return Ok(Some((vals, width, read)));
                }
                // (Rows made one by one after all: side by side here.)
                Ok(Msg::Rows(rows)) => {
                    let Some(width) = rows.first().map(|r| r.0.len().max(1)) else { continue };
                    let mut read = std::mem::take(&mut self.carry);
                    let mut vals = Vec::with_capacity(rows.len() * width);
                    for (row, lvl, _, rd) in rows {
                        if row.len() != width || lvl != 0 {
                            return Err(internal("a scan's batch has rows of several widths"));
                        }
                        read += rd;
                        vals.extend(row);
                    }
                    return Ok(Some((vals, width, read)));
                }
                Ok(Msg::Seg(_)) => return Err(internal("a scan read by batches sent an aggregation's parts")),
                Ok(Msg::Stored(..)) => return Err(internal("a scan read by batches sent stored rows")),
                Ok(Msg::Err(e)) => {
                    self.results.clear();
                    self.pending.clear();
                    if let Some(i) = &mut self.inline {
                        i.cur = None;
                    }
                    return Err(e);
                }
                Ok(Msg::Done(read, skipped)) => {
                    self.skipped += skipped as usize;
                    SKIPPED.fetch_add(skipped as u64, std::sync::atomic::Ordering::Relaxed);
                    self.carry += read;
                    self.results.pop_front();
                    self.hand_out();
                }
                Err(_) => return Err(internal("a parallel scan worker stopped")),
            }
        }
    }
}

impl Drop for ParScan {
    fn drop(&mut self) {
        // Workers stop at their next send once nothing receives, and when the jobs end.
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.results.clear();
        self.pending.clear();
        self.jobs = None;
        self.tail = None;
        for w in self.workers.drain(..) {
            let _ = w.join();
            ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
}


/// A probe's `KeySet` as the keys a chunk's reader wants of its fill (`Reader::want`: a scan
/// whose probe keys are known, `Decode::keyed`), every row of the range counted as read: the
/// rows the fill passed are counted as the chunk's reader reaches the row after them
/// (`Reader::credit`). (The last impl of the module: one
/// put before others renumbers their symbols, and a merged profile no longer matches them.)
struct KeyWant {
    set: Arc<KeySet>,
    a: usize,
    /// The stretches passed, each with the batch row it lies before, in order; from `head` on
    /// not counted yet.
    log: Vec<(usize, u64)>,
    head: usize,
}

impl KeyWant {
    /// The stretches up to row `upto` of the batch (all: None) into `to`. (Every row read asks:
    /// most often none is left.)
    #[inline(always)]
    fn credit(&mut self, upto: Option<usize>, to: &std::cell::Cell<u64>) {
        if self.head < self.log.len() {
            self.credit_from_log(upto, to);
        }
    }

    #[inline(never)]
    fn credit_from_log(&mut self, upto: Option<usize>, to: &std::cell::Cell<u64>) {
        let mut n = 0;
        while let Some(&(at, k)) = self.log.get(self.head) {
            if upto.is_some_and(|u| at > u) {
                break;
            }
            n += k;
            self.head += 1;
        }
        if self.head == self.log.len() {
            self.log.clear();
            self.head = 0;
        }
        to.set(to.get() + n);
    }
}

impl crate::storage::batch::WantKeys for KeyWant {
    fn next(&mut self, from: &[u8], out: &mut Vec<u8>) -> Option<bool> {
        let mut w = Want { set: &self.set, a: self.a, skips: 0 };
        let r = w.next(from, out);
        self.a = w.a;
        r
    }

    fn after(&mut self, key: &[u8], out: &mut Vec<u8>) -> Option<bool> {
        let mut w = Want { set: &self.set, a: self.a, skips: 0 };
        let r = w.after(key, out);
        self.a = w.a;
        r
    }

    fn counts(&self) -> bool {
        true
    }

    fn passed(&mut self, n: u64, at: usize) {
        self.log.push((at, n));
        // (Dropped by their keys, as `Pre::keyed_whole` drops the ones handed to it.)
        KEYED_PASSED.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `stored_row` hands a row on with its out-of-line values put back: the bytes a reader
    /// of stored rows holds decode to the row's values, the value asked for by its key
    /// once. A row with nothing out of line goes as it lies, nothing fetched; one of
    /// another width is given back for its caller to make. (No statement reaches this with
    /// a value out of line today: a table that may hold one is read a row at a time,
    /// `sizing::reads_tracked`.)
    #[test]
    fn storedrow_out_of_line_values_are_put_back() {
        use crate::storage::row::{ROW_HEADER, ROW_HEADER_EXT, decode_row, encode_row, encode_value};
        use crate::storage::sst::put_varint;
        use crate::storage::toast::{ValueId, put_pointer, value_key};
        let big = Value::Text(Arc::from("0123456789".repeat(700).as_str()));
        let vals = vec![Value::Int4(7), big.clone(), Value::Text(Arc::from("tail")), Value::Null];
        let mut big_bytes = Vec::new();
        encode_value(&mut big_bytes, &big);
        let id = ValueId { xid: 9, seq: 2 };
        // (The row as it is stored: its header says a value is out of line, a pointer
        // where the value was.)
        let mut stored = vec![ROW_HEADER_EXT];
        put_varint(&mut stored, 9);
        put_varint(&mut stored, 4);
        encode_value(&mut stored, &vals[0]);
        put_pointer(&mut stored, id, big_bytes.len());
        encode_value(&mut stored, &vals[2]);
        encode_value(&mut stored, &vals[3]);
        let mut key = crate::storage::keys::index_prefix(77, 0);
        crate::storage::keys::put_int_key(&mut key, 5);
        let mut asked: Vec<Vec<u8>> = Vec::new();
        let mut b = crate::exec::StoredBatch::default();
        let given = stored_row(
            4,
            &key,
            &stored,
            &mut |k: &[u8]| {
                asked.push(k.to_vec());
                Ok(bytes::Bytes::from(big_bytes.clone()))
            },
            &mut b,
        )
        .unwrap();
        assert!(given.is_none(), "a row of the table's width is handed on");
        assert_eq!(asked, vec![value_key(&key, id)]);
        let mut nothing = |_: &[u8]| -> Result<bytes::Bytes> { panic!("nothing is out of line") };
        let small = vec![Value::Int4(8), Value::Text(Arc::from("small")), Value::Null, Value::Int8(-3)];
        let mut plain = vec![ROW_HEADER];
        put_varint(&mut plain, 9);
        plain.extend_from_slice(&encode_row(&small));
        assert!(stored_row(4, &key, &plain, &mut nothing, &mut b).unwrap().is_none());
        let rows: Vec<&[u8]> = b.rows().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(format!("{:?}", decode_row(rows[0]).unwrap()), format!("{vals:?}"));
        assert_eq!(format!("{:?}", decode_row(rows[1]).unwrap()), format!("{small:?}"));
        // (Of another width: given back whole, nothing appended.)
        let back = stored_row(5, &key, &plain, &mut nothing, &mut b).unwrap();
        assert_eq!(back.as_deref(), Some(&plain[..]));
        assert_eq!(b.ends.len(), 2);
    }

    /// `stores`: a scan hands its rows on as stored when it reads every column of the table
    /// and does nothing to a row. A mask that leaves a column out, or one of fewer columns
    /// than the table has, turns it away: its reader counts the row without the column, and
    /// a stored row holds the column's bytes.
    #[test]
    fn storedrow_scans_hand_on_whole_rows_only() {
        let d = |need: Option<&[bool]>| Decode {
            need: need.map(Arc::from),
            late: None,
            need_raw: None,
            missing: vec![None; 3],
            types: vec![crate::types::DataType::Int4; 3],
            with_key: false,
            filter: None,
            filtered: false,
            spec: None,
            stages: Vec::new(),
            ios: None,
            extra: Vec::new(),
            drop: Vec::new(),
            raw: Vec::new(),
            topk: None,
            toast: None,
            vplan: Default::default(),
            keyed: None,
            ahead: None,
            proj: None,
        };
        assert!(stores(&d(None)));
        assert!(stores(&d(Some(&[true, true, true]))));
        assert!(!stores(&d(Some(&[true, false, true]))), "a column unread");
        assert!(stores_picked(&d(Some(&[true, false, true]))), "a column unread, by a reader that picks its columns");
        assert!(!stores(&d(Some(&[true, true]))), "a mask of fewer columns than the table's");
        assert!(!stores(&Decode { with_key: true, ..d(None) }));
        assert!(!stores(&Decode { filtered: true, ..d(None) }));
        assert!(!stores_picked(&Decode { filtered: true, ..d(None) }));
        assert!(!stores(&Decode { proj: Some(Box::from([0u32, 1])), ..d(None) }));
    }

    #[test]
    fn first_key_pruning_preserves_two_key_tuplesort() {
        use crate::exec::pgsort::{Bounded, Cmp, tuplesort};
        use crate::types::Numeric;

        let numbers = |values: &[&str]| values.iter().map(|v| Value::numeric(v.parse::<Numeric>().unwrap())).collect::<Vec<_>>();
        let keys = [
            vec![Value::Null, Value::Int4(-1), Value::Int4(0), Value::Int4(1)],
            vec![Value::Null, Value::Float8(f64::NAN), Value::Float8(-0.0), Value::Float8(0.0), Value::Float8(-1.0), Value::Float8(1.0)],
            numbers(&["-1", "0", "0.00", "3", "3.00", "NaN"]),
            // Every first key ties; late rows win by the second key.
            vec![Value::Null],
            vec![Value::Float8(f64::NAN)],
            vec![Value::Float8(-0.0), Value::Float8(0.0)],
            numbers(&["3", "3.00"]),
        ];
        let mut skipped = 0;
        for values in keys {
            let items: Vec<_> = (0..257).map(|i| (values[(i * 37) % values.len()].clone(), i)).collect();
            for desc in [false, true] {
                for nulls_first in [false, true] {
                    for bound in [1, 3, 7, 17, usize::MAX] {
                        let t = crate::exec::TopK { col: 0, desc, nulls_first, k: bound, keep_ties: true };
                        for chunk in [1, 7, 19, 128, 257] {
                            let mut f = |a: &(Value, usize), b: &(Value, usize)| Ok(t.cmp(&a.0, &b.0).then_with(|| b.1.cmp(&a.1)));
                            let want = tuplesort(items.clone(), Some(bound), &mut Cmp::new(&mut f));
                            let mut sort = Bounded::new(bound);
                            let mut cmp = Cmp::new(&mut f);
                            let mut heaps = [(); 3].map(|()| Top { t, on: None, seen: 0, heap: std::collections::BinaryHeap::new() });
                            for (i, part) in items.chunks(chunk).enumerate() {
                                let top = &mut heaps[i % 3];
                                for row in part {
                                    if top.drops(&row.0) {
                                        skipped += 1;
                                        sort.skip(1);
                                    } else {
                                        sort.put(row.clone(), &mut cmp);
                                    }
                                }
                            }
                            let got: Vec<_> = sort.finish(&mut cmp).into_iter().map(|r| r.1).collect();
                            assert_eq!(got, want.into_iter().map(|r| r.1).collect::<Vec<_>>(), "{t:?}, chunks of {chunk}, keys {values:?}");
                        }
                    }
                }
            }
        }
        assert!(skipped > 0, "the comparison exercised first-key pruning");
    }

    struct Rows(std::ops::Range<u32>);

    impl FillRows for Rows {
        fn fill(&mut self, batch: &mut RowBatch, max: usize) -> Result<()> {
            for i in self.0.by_ref().take(max) {
                batch.push_copy(&i.to_be_bytes(), &(i * 3).to_be_bytes());
            }
            Ok(())
        }
    }

    #[test]
    fn row_sources_preserve_rows_across_slices() {
        for len in [0, 1, FILL - 1, FILL, FILL + 1, INLINE_SLICE - 1, INLINE_SLICE, INLINE_SLICE + 1] {
            for slice in [1, FILL - 1, FILL, FILL + 1, INLINE_SLICE] {
                let rows = (0..len as u32).map(|i| Ok((i.to_be_bytes().to_vec(), bytes::Bytes::copy_from_slice(&(i * 3).to_be_bytes()))));
                for mut source in [fill_source(Rows(0..len as u32), false), Source::Rows(Box::new(rows))] {
                    let mut batch = RowBatch::default();
                    let mut seen = 0u32;
                    loop {
                        let mut reader = Reader::new(&mut source, &mut batch, slice);
                        while let Some(row) = reader.next_row() {
                            let (key, value) = row.unwrap();
                            assert_eq!(key, seen.to_be_bytes());
                            assert_eq!(value, (seen * 3).to_be_bytes());
                            seen += 1;
                        }
                        if reader.done {
                            break;
                        }
                    }
                    assert_eq!(seen as usize, len, "{len} rows in slices of {slice}");
                }
            }
        }
    }
}
