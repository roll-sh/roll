//! Rows handed from the store to a scan a batch at a time, by reference (`Scan::fill_batch`,
//! `TxnScan::fill_batch`): the keys copied into one buffer, the values left in the blocks
//! (and memtable entries) holding them. A scan reading through a batch allocates nothing per
//! row: a block's bytes are referenced once per batch, not once per row, and the buffers are
//! reused from batch to batch.
use bytes::Bytes;
use std::sync::Arc;

/// The user keys a reader wants of a scan's rows, a sorted set (`FillRows::fill_keyed`: the row
/// keys of a dense bitmap).
pub trait WantKeys {
    /// The smallest wanted key at or past user key `from`, into `out`: Some(true). Some(false):
    /// none, no row from `from` on is wanted. None: it can't say (`from` isn't a key of its
    /// keys' form): the scan reads on row by row.
    fn next(&mut self, from: &[u8], out: &mut Vec<u8>) -> Option<bool>;

    /// `next` of the keys past `key`: the smallest wanted key greater than it. (None: it can't
    /// say; the scan then reads on from where it is.)
    fn after(&mut self, key: &[u8], out: &mut Vec<u8>) -> Option<bool> {
        let _ = (key, out);
        None
    }

    /// The reader counts every row of the range as read, the ones it doesn't want too (a
    /// sequential scan's statistics: `seq_tup_read`): the scan then passes no row unread (no
    /// seek, no restart gone to, no block passed) and tells it how many it passed (`passed`).
    fn counts(&self) -> bool {
        false
    }

    /// `n` more rows of the range passed, not handed to the reader (`counts`): they lie
    /// before the batch's row `at` (the next row pushed; the batch's length when none is), and
    /// the reader counts them as it reaches that row, as it would have had they come.
    fn passed(&mut self, n: u64, at: usize) {
        let _ = (n, at);
    }
}

/// A source of rows a batch at a time (`TxnScan`, a store `Scan`): up to `max` more rows
/// appended to `b` per call; none appended means it is done.
pub trait FillRows: Send {
    fn fill(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()>;

    /// `fill` for a reader that wants the rows of `want`'s keys alone: every row of a wanted
    /// key is appended, in order; rows of other keys may be left out, by a source that can
    /// pass them without reading them (a store `Scan` over one file's blocks: `Scan::
    /// fill_batch_keyed`). The reader still tests each row's key.
    fn fill_keyed(&mut self, b: &mut RowBatch, max: usize, want: &mut dyn WantKeys) -> crate::error::Result<()> {
        let _ = want;
        self.fill(b, max)
    }

    /// `fill` for a reader that reads nothing of the rows (a bare `count(*)`): how many rows
    /// it would append, up to `max` (none: done), `b` its scratch (left empty). A store
    /// `Scan` counts a row block's rows where they lie (`Scan::fill_count`).
    fn fill_count(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<usize> {
        b.clear();
        self.fill(b, max)?;
        let n = b.len();
        b.clear();
        Ok(n)
    }

    /// Whether `fill_count` may follow `fill_lazy` on this source: a reader of column blocks
    /// that starts counting part way (`parscan::Reader::can_count`). A store `Scan` and what hands
    /// its count on to one; not a source that keeps rows of its own between fills (`DisplacedFill`:
    /// its default `fill_count` would fill again over rows it holds from the lazy fills).
    fn counts_after_lazy(&self) -> bool {
        false
    }

    /// `fill` for a reader that reads the rows' values but no key (a scan's batch decoding
    /// columns, `parscan::Pre::keyless`): the same rows, some of them without their keys (`RowBatch::
    /// push_value`). A store `Scan` leaves a row block's keys unmade (`Scan::fill_values`); every
    /// other source fills.
    fn fill_values(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()> {
        self.fill(b, max)
    }

    /// Whether `fill_lazy` may leave rows unmade: a store scan with column blocks (storage
    /// format 5) among its sources.
    fn lazy(&self) -> bool {
        false
    }

    /// `fill`, the rows of column blocks left unmade (`LazyRows`): for a reader that decodes
    /// their columns from the blocks and makes only the rows it reads by index.
    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> crate::error::Result<()> {
        let _ = lazy;
        self.fill(b, max)
    }

    /// The columns its reader reads (`fill_lazy`'s reader: None, all): rows it fetches by key
    /// from column blocks may be made of those alone, the others NULL.
    fn read_cols(&mut self, mask: Option<Arc<[bool]>>) {
        let _ = mask;
    }

    /// Whether `fill_lazy` may pass over the rows of keys its reader doesn't want
    /// (`LazyRows::want`): a store scan of a table's rows in key order, and nothing between
    /// it and the reader that counts or places rows.
    fn keyed(&self) -> bool {
        false
    }
}

/// The data keys a reader wants of its scan (a probe's keys read from an index, `exec::
/// parscan::KeySet`): keys of one length sharing their first 8 bytes.
pub trait KeyWords: Send + Sync {
    /// The keys' first 8 bytes (in native order) and their length.
    fn form(&self) -> (u64, usize);
    /// Each key's bytes after its first 8 as a big-endian number in a word's high bytes,
    /// ascending and distinct.
    fn words(&self) -> &[u128];
    /// `n` rows of other keys a scan passed over for its reader (`LazyRows::report_passed`):
    /// kept by a set whose scan counts the rows it reads.
    fn passed(&self, n: u64) {
        let _ = n;
    }
}

/// A reader's wanted keys (`LazyRows::want`) and the first of their words not below the last
/// block passed by them; `skip`: the rows between two wanted keys may go unread and
/// uncounted (`LazyRows::want_skipping`); `placed`: the rows passed are counted where they lie
/// (`LazyRows::want_placed`).
pub struct Want {
    pub keys: Arc<dyn KeyWords>,
    pub at: usize,
    pub skip: bool,
    pub placed: bool,
}

impl FillRows for super::Scan {
    fn fill(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()> {
        self.fill_batch(b, max)
    }

    fn fill_keyed(&mut self, b: &mut RowBatch, max: usize, want: &mut dyn WantKeys) -> crate::error::Result<()> {
        self.fill_batch_keyed(b, max, want)
    }

    fn fill_count(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<usize> {
        let n = self.fill_count(b, max);
        b.clear();
        n
    }

    fn fill_values(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()> {
        self.fill_values(b, max)
    }

    fn lazy(&self) -> bool {
        self.has_cols()
    }

    fn keyed(&self) -> bool {
        true
    }

    fn counts_after_lazy(&self) -> bool {
        true
    }

    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> crate::error::Result<()> {
        self.fill_batch_lazy(b, max, None, lazy)
    }
}

/// A bulk read's source (`Store::bulk_range`): the blocks its fills read evict nothing from
/// the block cache (`storage::bulk_read`).
pub struct BulkFill<F>(pub F);

impl<F: FillRows> FillRows for BulkFill<F> {
    fn fill(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()> {
        super::bulk_read(|| self.0.fill(b, max))
    }

    fn fill_keyed(&mut self, b: &mut RowBatch, max: usize, want: &mut dyn WantKeys) -> crate::error::Result<()> {
        super::bulk_read(|| self.0.fill_keyed(b, max, want))
    }

    fn fill_count(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<usize> {
        super::bulk_read(|| self.0.fill_count(b, max))
    }

    fn fill_values(&mut self, b: &mut RowBatch, max: usize) -> crate::error::Result<()> {
        super::bulk_read(|| self.0.fill_values(b, max))
    }

    fn lazy(&self) -> bool {
        self.0.lazy()
    }

    fn counts_after_lazy(&self) -> bool {
        self.0.counts_after_lazy()
    }

    fn keyed(&self) -> bool {
        self.0.keyed()
    }

    fn fill_lazy(&mut self, b: &mut RowBatch, lazy: &mut LazyRows, max: usize) -> crate::error::Result<()> {
        super::bulk_read(|| self.0.fill_lazy(b, lazy, max))
    }

    fn read_cols(&mut self, mask: Option<Arc<[bool]>>) {
        self.0.read_cols(mask)
    }
}

/// A batch's rows of column blocks (storage format 5) a fill left unmade (`FillRows::
/// fill_lazy`): each such row refers to an empty buffer of the batch (reading it by index
/// would panic), the column block by that buffer's index here, and the runs of rows they
/// are, in batch order. It describes the batch it was filled into: cleared with it, and
/// shrunk as its rows are made (`make`). Apart from the batch, which many readers make and
/// drop a row at a time: a batch's layout and code are format 4's.
#[derive(Default)]
pub struct LazyRows {
    blocks: Vec<(u32, Arc<super::sst::Block>)>,
    runs: Vec<ColRun>,
    /// The keys its reader wants (`want`): the scan passes over a column block's rows of
    /// other keys without pushing them (`Scan::pass_keys`), counted in `passed`. Kept from
    /// batch to batch (`clear` leaves both).
    want: Option<Want>,
    passed: u64,
    /// With `Want::placed`: the rows passed over before batch row `.0` (`.0` the batch's
    /// length: after its last row), `.1` of them, in batch order (`gaps`). Cleared with the
    /// batch.
    gaps: Vec<(u32, u32)>,
    /// `Scan::pass_keys`' rows of a block (a buffer kept).
    pub(super) found: Vec<u32>,
    /// Counts the times its runs were taken apart or replaced (`clear`, `adopt`, `make`), so a
    /// `RowCursor`'s run from before isn't used (runs only added or extended keep it right).
    generation: u32,
}

/// Where `LazyRows::row_from` found its last row: a run and a block, by their places, and the
/// run's rows (`at..end`, from block row `row`) while the runs are those it was found in
/// (`generation`). Any value is valid for any batch (a place out of range or of another batch is
/// searched again).
#[derive(Clone, Copy, Debug, Default)]
pub struct RowCursor {
    run: usize,
    blk: usize,
    at: u32,
    end: u32,
    row: u32,
    generation: u32,
}

/// Rows `at..at + n` of a batch are rows `row..row + n` of the column block of buffer `buf`.
#[derive(Clone, Copy, Debug)]
pub struct ColRun {
    pub at: u32,
    pub n: u32,
    pub buf: u32,
    pub row: u32,
}

impl LazyRows {
    /// No row is left unmade.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Row `i` of the batch, when it is one left unmade: its column block and the block's row.
    pub fn row_of(&self, i: usize) -> Option<(&Arc<super::sst::Block>, u32)> {
        let i = i as u32;
        let at = self.runs.partition_point(|r| r.at + r.n <= i);
        let r = self.runs.get(at).filter(|r| r.at <= i)?;
        Some((self.block(r.buf), r.row + (i - r.at)))
    }

    /// `row_of` for a reader going through the batch's rows mostly in order (a dense fetch's
    /// entries): the run and the block found last are looked at first (`c`), so a row costs no
    /// search through the runs nor the blocks. Any order is answered right: a row before the
    /// run found last is searched for.
    #[inline(always)]
    pub fn row_from(&self, i: usize, c: &mut RowCursor) -> Option<(&Arc<super::sst::Block>, u32)> {
        let i = i as u32;
        // (In the run found last: no search, no call.)
        if c.generation == self.generation && i >= c.at && i < c.end {
            return Some((&self.blocks[c.blk].1, c.row + (i - c.at)));
        }
        self.row_from_runs(i, c)
    }

    /// `row_from` of a row outside the run found last: the runs searched from it.
    #[inline(never)]
    fn row_from_runs(&self, i: u32, c: &mut RowCursor) -> Option<(&Arc<super::sst::Block>, u32)> {
        let mut k = c.run;
        if self.runs.get(k).is_none_or(|r| r.at > i) {
            k = self.runs.partition_point(|r| r.at + r.n <= i);
        }
        // (Runs are in batch order: one that ends at or before row `i` is passed, and so are
        // all before it.)
        while self.runs.get(k).is_some_and(|r| r.at + r.n <= i) {
            k += 1;
        }
        c.run = k;
        let r = self.runs.get(k).filter(|r| r.at <= i)?;
        // (Blocks are in buffer order, as the runs refer to them.)
        if self.blocks.get(c.blk).is_none_or(|(x, _)| *x != r.buf) {
            c.blk = match self.blocks.get(c.blk + 1) {
                Some((x, _)) if *x == r.buf => c.blk + 1,
                _ => self.blocks.binary_search_by_key(&r.buf, |(x, _)| *x).expect("a column block's buffer"),
            };
        }
        (c.at, c.end, c.row, c.generation) = (r.at, r.at + r.n, r.row, self.generation);
        Some((&self.blocks[c.blk].1, r.row + (i - r.at)))
    }

    /// How many rows are left unmade.
    pub fn rows(&self) -> usize {
        self.runs.iter().map(|r| r.n as usize).sum()
    }

    /// `other`'s unmade rows taken as its own, with their batch (swapped into its): its own are
    /// none. What its reader wants and has been told stays its own.
    pub fn adopt(&mut self, other: &mut LazyRows) {
        debug_assert!(self.runs.is_empty() && self.blocks.is_empty(), "rows of a batch it no longer describes");
        std::mem::swap(&mut self.blocks, &mut other.blocks);
        std::mem::swap(&mut self.runs, &mut other.runs);
        self.generation = self.generation.wrapping_add(1);
        other.clear();
    }

    /// With its batch cleared.
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.runs.clear();
        self.generation = self.generation.wrapping_add(1);
        self.gaps.clear();
    }

    /// Its reader wants only the rows of `keys` (a fill that is `FillRows::keyed`): the scan
    /// may pass over any other row (it need not: the reader still tells them apart).
    pub fn want(&mut self, keys: Arc<dyn KeyWords>) {
        self.want = Some(Want { keys, at: 0, skip: false, placed: false });
    }

    /// `want`, of a reader that counts each row read with the rows dropped before it (a scan
    /// whose rows go on one at a time, as far as its consumer takes them: a LIMIT): the rows
    /// passed over are noted where they lie (`gap`, `gaps`), for its reader to count each as it
    /// reaches its place; `take_passed`'s total (statistics) not told to the keys' set.
    pub fn want_placed(&mut self, keys: Arc<dyn KeyWords>) {
        self.want = Some(Want { keys, at: 0, skip: false, placed: true });
    }

    /// Whether its reader counts the rows passed over where they lie (`want_placed`).
    #[inline]
    pub fn placed(&self) -> bool {
        self.want.as_ref().is_some_and(|w| w.placed)
    }

    /// `n` rows passed over just before batch row `at` (the batch's length: after its last).
    pub(super) fn gap(&mut self, at: usize, n: usize) {
        self.passed += n as u64;
        match self.gaps.last_mut() {
            Some((a, m)) if *a as usize == at => *m += n as u32,
            _ => self.gaps.push((at as u32, n as u32)),
        }
    }

    /// The rows passed over where they lie (`want_placed`): (batch row they come before, rows),
    /// in batch order.
    pub fn gaps(&self) -> &[(u32, u32)] {
        &self.gaps
    }

    /// `want`, of a reader that doesn't count the rows its scan reads (a bitmap heap scan's,
    /// `exec::parscan::KeyedFill`): past a block passed by the keys, the scan may seek to the
    /// next wanted key, the blocks between neither read nor counted (`Scan::pass_keys`).
    pub fn want_skipping(&mut self, keys: Arc<dyn KeyWords>) {
        self.want = Some(Want { keys, at: 0, skip: true, placed: false });
    }

    /// Whether its reader wants the rows of some keys alone (`want`).
    #[inline]
    pub fn wants(&self) -> bool {
        self.want.is_some()
    }

    pub(super) fn want_mut(&mut self) -> Option<&mut Want> {
        self.want.as_mut()
    }

    /// `n` more rows the scan passed over by their keys.
    pub(super) fn pass(&mut self, n: u64) {
        self.passed += n;
    }

    /// The rows the scan passed over by their keys since the last call: its reader's to count
    /// as read.
    pub fn take_passed(&mut self) -> u64 {
        std::mem::take(&mut self.passed)
    }

    /// `take_passed`, told to the wanted keys' set (`KeyWords::passed`): a reader whose scan's
    /// rows read are counted where the set is read at the scan's end.
    pub fn report_passed(&mut self) -> u64 {
        let n = std::mem::take(&mut self.passed);
        if n > 0
            && let Some(w) = &self.want
        {
            w.keys.passed(n);
        }
        n
    }

    /// The runs of rows left unmade, in order.
    pub fn runs(&self) -> &[ColRun] {
        &self.runs
    }

    /// The column block of buffer `buf`: most often the last one (a scan's rows in order),
    /// else found by a binary search (`block_at`), where a reader of a batch's runs looked
    /// through them from the end for each run. (Small: `row_of`, called per row, stays inlined.)
    #[inline]
    pub fn block(&self, buf: u32) -> &Arc<super::sst::Block> {
        match self.blocks.last() {
            Some((x, b)) if *x == buf => b,
            _ => self.block_at(buf),
        }
    }

    /// `block` of one not the last: the blocks are in buffer order.
    #[inline(never)]
    fn block_at(&self, buf: u32) -> &Arc<super::sst::Block> {
        let i = self.blocks.binary_search_by_key(&buf, |(x, _)| *x).expect("a column block's buffer");
        &self.blocks[i].1
    }

    /// The buffer of `batch` the rows of column block `blk` pushed next refer to.
    pub fn buf_of(&mut self, batch: &mut RowBatch, blk: &Arc<super::sst::Block>) -> u32 {
        let last = batch.bufs.len() as u32;
        if let Some((b, x)) = self.blocks.last()
            && *b + 1 == last
            && Arc::ptr_eq(x, blk)
        {
            return *b;
        }
        debug_assert!(self.blocks.last().is_none_or(|(b, _)| *b < last), "column blocks out of buffer order");
        self.blocks.push((last, blk.clone()));
        batch.bufs.push(Bytes::new());
        last
    }

    /// A row of the column block of buffer `buf` (`buf_of`) into `batch`, unmade: `len`
    /// bytes, its block's row `row`. (`len` sizes the buffer it is made into; a reader of some
    /// columns alone, which makes its rows of those, may give any length but 0: an index's
    /// fetch by key has none to give, `IndexChunk::fetch_in`.)
    pub fn push(&mut self, batch: &mut RowBatch, key: &[u8], buf: u32, len: usize, row: u32) {
        batch.push_ent(key, buf, 0, len);
        self.note(batch, 1, row);
    }

    /// The last `n` rows pushed into `batch` are rows `row..row + n` of their column block.
    pub fn note(&mut self, batch: &RowBatch, n: usize, row: u32) {
        let at = (batch.ents.len() - n) as u32;
        let buf = batch.ents[at as usize].buf;
        if let Some(r) = self.runs.last_mut()
            && r.buf == buf
            && r.at + r.n == at
            && r.row + r.n == row
        {
            r.n += n as u32;
            return;
        }
        self.runs.push(ColRun { at, n: n as u32, buf, row });
    }

    /// The rows of `batch` from `from` on that `keep` takes (by row of the batch) made, each
    /// run's into one buffer: they read as any row after. The others stay unmade (not to be
    /// read by index).
    #[cold]
    #[inline(never)]
    pub fn make(&mut self, batch: &mut RowBatch, from: usize, keep: &dyn Fn(usize) -> bool) {
        self.make_cols(batch, from, keep, None)
    }

    /// `make`, the columns `mask` doesn't mark NULL (a reader of those alone: `Scan::read_cols`).
    pub fn make_cols(&mut self, batch: &mut RowBatch, from: usize, keep: &dyn Fn(usize) -> bool, mask: Option<&[bool]>) {
        self.make_cols_with(batch, from, keep, mask)
    }

    /// `make_cols`, an instance a caller with `keep` inlined in it (a reader that makes every
    /// row, or drops most: a test a row left unmade, their stretches noted at once). Never
    /// inlined itself: its callers' code stays as it is.
    #[inline(never)]
    pub fn make_cols_with<F: Fn(usize) -> bool>(&mut self, batch: &mut RowBatch, from: usize, keep: F, mask: Option<&[bool]>) {
        // (`n` rows of `run` from its row `j0` on stay unmade: the last such run goes on, or one starts.)
        fn stay(left: &mut Vec<ColRun>, run: &ColRun, j0: usize, n: usize) {
            let (at, row) = (run.at + j0 as u32, run.row + j0 as u32);
            match left.last_mut() {
                Some(ColRun { at: la, n: ln, buf: lb, row: lr }) if *lb == run.buf && *la + *ln == at && *lr + *ln == row => *ln += n as u32,
                _ => left.push(ColRun { at, n: n as u32, buf: run.buf, row }),
            }
        }
        // (The kept rows of consecutive runs of one block (`group`), made together: a column
        // at a time, into one buffer. A scan passing rows by their keys, `Scan::pass_keys`,
        // pushes a block's wanted rows as runs of a few rows each.)
        fn make(blk: &super::sst::Block, batch: &mut RowBatch, at: &mut Vec<usize>, rows: &mut Vec<u32>, ends: &mut Vec<usize>, mask: Option<&[bool]>) {
            ends.clear();
            let mut buf = Vec::with_capacity(at.iter().map(|&i| batch.ents[i].len as usize).sum());
            blk.rows_into(rows, mask, &mut buf, ends);
            let b = batch.bufs.len() as u32;
            batch.bufs.push(Bytes::from(buf));
            let mut o = 0;
            for (&i, &end) in at.iter().zip(ends.iter()) {
                let e = &mut batch.ents[i];
                // (Its length as made: shorter than the stored row's with `mask`.)
                debug_assert!(mask.is_some() || end - o == e.len as usize);
                e.buf = b;
                e.off = o as u32;
                e.len = (end - o) as u32;
                o = end;
            }
            at.clear();
            rows.clear();
        }
        let mut left = Vec::with_capacity(self.runs.len());
        self.generation = self.generation.wrapping_add(1);
        let (mut at, mut rows, mut ends) = (Vec::new(), Vec::new(), Vec::new());
        let mut group = None;
        for run in std::mem::take(&mut self.runs) {
            if group.is_some_and(|g| g != run.buf) && !at.is_empty() {
                let g = group.expect("a group");
                make(self.block(g), batch, &mut at, &mut rows, &mut ends, mask);
            }
            group = Some(run.buf);
            let (a, n) = (run.at as usize, run.n as usize);
            // (The first row of the stretch left unmade that the next kept row ends.)
            let mut j0 = 0;
            for j in a.max(from) - a..n {
                let i = a + j;
                if keep(i) {
                    if j > j0 {
                        stay(&mut left, &run, j0, j - j0);
                    }
                    j0 = j + 1;
                    at.push(i);
                    rows.push(run.row + j as u32);
                }
            }
            if n > j0 {
                stay(&mut left, &run, j0, n - j0);
            }
        }
        if let (Some(g), false) = (group, at.is_empty()) {
            make(self.block(g), batch, &mut at, &mut rows, &mut ends, mask);
        }
        self.runs = left;
        if self.runs.is_empty() {
            self.blocks.clear();
        }
    }

    /// Every row left unmade made.
    pub fn make_all(&mut self, batch: &mut RowBatch) {
        if !self.is_empty() {
            self.make(batch, 0, &|_| true);
        }
    }
}

/// Where an entry's value is: in `bufs[buf]` at `off` (`buf == OWN`: in `own`).
#[derive(Clone, Copy)]
struct Ent {
    key_end: u32,
    buf: u32,
    off: u32,
    len: u32,
}

const OWN: u32 = u32::MAX;
/// `RowBatch::place`'s buffer index of a value in the batch's own bytes.
pub(super) const OWN_BUF: u32 = OWN;

/// A batch of (key, value) rows and a cursor over them (`pos`).
#[derive(Default)]
pub struct RowBatch {
    keys: Vec<u8>,
    ents: Vec<Ent>,
    bufs: Vec<Bytes>,
    /// Values copied (a derived index entry value; rows a reader resolved).
    own: Vec<u8>,
    pos: usize,
}

impl RowBatch {
    /// Empty, the buffers kept.
    pub fn clear(&mut self) {
        self.keys.clear();
        self.ents.clear();
        self.bufs.clear();
        self.own.clear();
        self.pos = 0;
    }

    /// Rows in the batch (read or not).
    pub fn len(&self) -> usize {
        self.ents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ents.is_empty()
    }

    /// Rows not yet passed (`advance`).
    pub fn remaining(&self) -> usize {
        self.ents.len() - self.pos
    }

    /// The cursor: the index of the row `peek` shows.
    pub fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    fn key_start(&self, i: usize) -> usize {
        if i == 0 { 0 } else { self.ents[i - 1].key_end as usize }
    }

    /// A row left unmade (`LazyRows`): its key, the empty buffer `buf` of its column block and
    /// its length; the caller notes its run (`LazyRows::note`).
    pub fn push_unmade(&mut self, key: &[u8], buf: u32, len: usize) {
        self.push_ent(key, buf, 0, len);
    }

    /// Row `i`'s key (its value not read: a row left unmade has none in the batch yet).
    #[inline]
    pub fn key(&self, i: usize) -> &[u8] {
        &self.keys[self.key_start(i)..self.ents[i].key_end as usize]
    }

    /// Where row `i`'s value is: its buffer's index (`bufs`; `OWN_BUF`: the batch's own
    /// bytes, `own`), the place in it and its length.
    #[inline]
    pub(super) fn place(&self, i: usize) -> (u32, u32, u32) {
        let e = self.ents[i];
        (e.buf, e.off, e.len)
    }

    /// The buffers its rows' values lie in, and its own bytes (`place`).
    pub(super) fn bufs(&self) -> &[Bytes] {
        &self.bufs
    }

    pub(super) fn own(&self) -> &[u8] {
        &self.own
    }

    /// Row `i`'s value's length.
    pub fn value_len(&self, i: usize) -> usize {
        self.ents[i].len as usize
    }

    /// Row `i`'s key and value. (Always in line: a scan's loop over its batch calls it for
    /// every row.)
    #[inline(always)]
    pub fn get(&self, i: usize) -> (&[u8], &[u8]) {
        let e = self.ents[i];
        let k = &self.keys[self.key_start(i)..e.key_end as usize];
        let (o, l) = (e.off as usize, e.len as usize);
        let v = match e.buf {
            OWN => &self.own[o..o + l],
            b => &self.bufs[b as usize][o..o + l],
        };
        (k, v)
    }

    /// Row `i`'s value with the buffer holding it and where in it (None: a copied value, in
    /// the batch's own buffer, valid until it is cleared).
    #[inline]
    pub fn value_in(&self, i: usize) -> (&[u8], Option<(&Bytes, usize)>) {
        let e = self.ents[i];
        let (o, l) = (e.off as usize, e.len as usize);
        match e.buf {
            OWN => (&self.own[o..o + l], None),
            b => {
                let buf = &self.bufs[b as usize];
                (&buf[o..o + l], Some((buf, o)))
            }
        }
    }

    /// Row `i`'s value as `Bytes`: a slice of the buffer holding it (a copy of a copied one).
    pub fn value_bytes(&self, i: usize) -> Bytes {
        match self.value_in(i) {
            (v, Some((buf, off))) => buf.slice(off..off + v.len()),
            (v, None) => Bytes::copy_from_slice(v),
        }
    }

    /// The last row's key.
    pub fn last_key(&self) -> Option<&[u8]> {
        let n = self.ents.len();
        (n > 0).then(|| &self.keys[self.key_start(n - 1)..])
    }

    /// The row at the cursor (None: none left).
    pub fn peek(&self) -> Option<(&[u8], &[u8])> {
        (self.pos < self.ents.len()).then(|| self.get(self.pos))
    }

    /// Room for `rows` more rows of `key_bytes` of keys and `own_bytes` of copied values.
    pub fn reserve(&mut self, rows: usize, key_bytes: usize, own_bytes: usize) {
        self.ents.reserve(rows);
        self.keys.reserve(key_bytes);
        self.own.reserve(own_bytes);
    }

    /// The cursor on row `i`.
    pub fn set_pos(&mut self, i: usize) {
        self.pos = i;
    }

    /// The cursor on past its row.
    pub fn advance(&mut self) {
        self.pos += 1;
    }

    /// The row at the cursor, owned, and the cursor past it (the value shares its buffer).
    pub fn take(&mut self) -> Option<(Vec<u8>, Bytes)> {
        let i = self.pos;
        let e = *self.ents.get(i)?;
        self.pos += 1;
        let k = self.keys[self.key_start(i)..e.key_end as usize].to_vec();
        let (o, l) = (e.off as usize, e.len as usize);
        let v = match e.buf {
            OWN => Bytes::copy_from_slice(&self.own[o..o + l]),
            b => self.bufs[b as usize].slice(o..o + l),
        };
        Some((k, v))
    }

    fn push_ent(&mut self, key: &[u8], buf: u32, off: usize, len: usize) {
        self.keys.extend_from_slice(key);
        self.ents.push(Ent { key_end: self.keys.len() as u32, buf, off: off as u32, len: len as u32 });
    }

    /// A row whose value is `buf[off..off + len]` (`buf` referenced once while the rows
    /// before share it).
    pub fn push_in(&mut self, key: &[u8], buf: &Bytes, off: usize, len: usize) {
        let same = self.bufs.last().is_some_and(|b| b.as_ptr() == buf.as_ptr() && b.len() == buf.len());
        if !same {
            self.bufs.push(buf.clone());
        }
        self.push_ent(key, self.bufs.len() as u32 - 1, off, len);
    }

    /// Row `i` of `src`, its value by reference (a copied one copied). `same`: the caller's, for
    /// the rows pushed one after another: which batch (`id`, the caller's name for `src`) and
    /// buffer of it the last one's value lay in, and that buffer's index here.
    #[inline]
    pub fn push_from(&mut self, src: &RowBatch, id: usize, i: usize, same: &mut Option<(usize, u32, u32)>) {
        let e = src.ents[i];
        let key = &src.keys[src.key_start(i)..e.key_end as usize];
        let (off, len) = (e.off as usize, e.len as usize);
        if e.buf == OWN {
            let at = self.own.len();
            self.own.extend_from_slice(&src.own[off..off + len]);
            return self.push_ent(key, OWN, at, len);
        }
        let buf = match *same {
            Some((b, x, here)) if (b, x) == (id, e.buf) => here,
            _ => {
                let here = self.buf_index(&src.bufs[e.buf as usize]);
                *same = Some((id, e.buf, here));
                here
            }
        };
        self.push_ent(key, buf, off, len);
    }

    /// The index rows pushed next refer to `buf` by (`push_shared`): the last row's when it
    /// is the same buffer.
    pub fn buf_index(&mut self, buf: &Bytes) -> u32 {
        let same = self.bufs.last().is_some_and(|b| b.as_ptr() == buf.as_ptr() && b.len() == buf.len());
        if !same {
            self.bufs.push(buf.clone());
        }
        self.bufs.len() as u32 - 1
    }

    /// A row (not the first) whose key is the last row's first `shared` bytes and then
    /// `suffix`, its value `bufs[buf][off..off + len]` (`buf_index`).
    #[inline(always)]
    pub fn push_shared(&mut self, shared: usize, suffix: &[u8], buf: u32, off: usize, len: usize) {
        let prev = self.key_start(self.ents.len() - 1);
        self.keys.extend_from_within(prev..prev + shared);
        self.keys.extend_from_slice(suffix);
        self.ents.push(Ent { key_end: self.keys.len() as u32, buf, off: off as u32, len: len as u32 });
    }

    /// A row without its key (`key` empty): its value `bufs[buf][off..off + len]` (`buf_index`),
    /// for a reader that reads no key (`Scan::fill_values`).
    #[inline(always)]
    pub fn push_value(&mut self, buf: u32, off: usize, len: usize) {
        self.ents.push(Ent { key_end: self.keys.len() as u32, buf, off: off as u32, len: len as u32 });
    }

    /// A row whose key is `key`'s first `n` bytes, its value `bufs[buf][off..off + len]`
    /// (`buf_index`): the key's bytes moved as one fixed-size copy, then cut back.
    #[inline(always)]
    pub fn push_key<const K: usize>(&mut self, key: &[u8; K], n: usize, buf: u32, off: usize, len: usize) {
        let start = self.keys.len();
        self.keys.extend_from_slice(key);
        self.keys.truncate(start + n);
        self.ents.push(Ent { key_end: (start + n) as u32, buf, off: off as u32, len: len as u32 });
    }

    /// Row `i`'s value replaced by `bufs[buf][off..off + len]` (`buf_index`): a newer version
    /// of a row pushed, from another source (`sst::Sides::apply`).
    #[inline(always)]
    pub fn set_value(&mut self, i: usize, buf: u32, off: usize, len: usize) {
        let e = &mut self.ents[i];
        (e.buf, e.off, e.len) = (buf, off as u32, len as u32);
    }

    /// A row put in before row `i` (the rows from there on move up), its value
    /// `bufs[buf][off..off + len]` (`buf_index`). Not past the cursor's rows.
    pub fn insert_at(&mut self, i: usize, key: &[u8], buf: u32, off: usize, len: usize) {
        debug_assert!(i >= self.pos);
        let (at, n) = (self.key_start(i), key.len());
        let old = self.keys.len();
        self.keys.resize(old + n, 0);
        self.keys.copy_within(at..old, at + n);
        self.keys[at..at + n].copy_from_slice(key);
        for e in &mut self.ents[i..] {
            e.key_end += n as u32;
        }
        self.ents.insert(i, Ent { key_end: (at + n) as u32, buf, off: off as u32, len: len as u32 });
    }

    /// Cut back to its first `rows` rows (the buffers their values were in stay referenced).
    pub fn truncate(&mut self, rows: usize) {
        if rows < self.ents.len() {
            debug_assert!(rows >= self.pos);
            let at = self.key_start(rows);
            self.keys.truncate(at);
            self.ents.truncate(rows);
        }
    }

    /// A row whose value is `bufs[buf][off..off + len]` (`buf_index`).
    pub fn push_at(&mut self, key: &[u8], buf: u32, off: usize, len: usize) {
        self.push_ent(key, buf, off, len);
    }

    /// A row whose value is `v`.
    pub fn push(&mut self, key: &[u8], v: Bytes) {
        let len = v.len();
        self.bufs.push(v);
        self.push_ent(key, self.bufs.len() as u32 - 1, 0, len);
    }

    /// `push_key` of a derived index entry (`sst::derived_tail`): its value made from its key
    /// (the key's first 4 bytes, 4 zero bytes, its last `tail`), copied (`own`).
    #[inline(always)]
    pub fn push_key_derived<const K: usize>(&mut self, key: &[u8; K], n: usize, tail: usize) {
        let start = self.keys.len();
        self.keys.extend_from_slice(key);
        self.keys.truncate(start + n);
        let off = self.own.len();
        self.own.extend_from_slice(&key[..4]);
        self.own.extend_from_slice(&[0; 4]);
        self.own.extend_from_slice(&key[n - tail..n]);
        self.ents.push(Ent { key_end: (start + n) as u32, buf: OWN, off: off as u32, len: (8 + tail) as u32 });
    }

    /// `push_shared` of a derived index entry: its value made from its key (`push_key_derived`).
    #[inline(always)]
    pub fn push_shared_derived(&mut self, shared: usize, suffix: &[u8], tail: usize) {
        let start = self.keys.len();
        let prev = self.key_start(self.ents.len() - 1);
        self.keys.extend_from_within(prev..prev + shared);
        self.keys.extend_from_slice(suffix);
        let end = self.keys.len();
        let off = self.own.len();
        self.own.extend_from_slice(&self.keys[start..start + 4]);
        self.own.extend_from_slice(&[0; 4]);
        self.own.extend_from_slice(&self.keys[end - tail..end]);
        self.ents.push(Ent { key_end: end as u32, buf: OWN, off: off as u32, len: (8 + tail) as u32 });
    }

    /// A row whose value is copied from `v`.
    pub fn push_copy(&mut self, key: &[u8], v: &[u8]) {
        let off = self.own.len();
        self.own.extend_from_slice(v);
        self.push_ent(key, OWN, off, v.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_by_reference_and_owned() {
        let block = Bytes::from_static(b"aaaabbbbcc");
        let mut b = RowBatch::default();
        b.push_in(b"k1", &block, 0, 4);
        b.push_in(b"k2", &block, 4, 4);
        b.push(b"k3", Bytes::from_static(b"zz"));
        b.push_copy(b"k4", b"yy");
        assert_eq!(b.bufs.len(), 2, "one reference per block");
        assert_eq!(b.peek(), Some((&b"k1"[..], &b"aaaa"[..])));
        b.advance();
        assert_eq!(b.take(), Some((b"k2".to_vec(), Bytes::from_static(b"bbbb"))));
        assert_eq!(b.get(2), (&b"k3"[..], &b"zz"[..]));
        assert_eq!(b.get(3), (&b"k4"[..], &b"yy"[..]));
        assert_eq!(b.remaining(), 2);
        b.clear();
        assert!(b.peek().is_none() && b.is_empty());
    }
}
