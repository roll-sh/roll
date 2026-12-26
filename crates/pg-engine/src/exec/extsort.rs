//! A Sort past work_mem: tuplesort's external sort. Rows are counted as tuplesort counts its
//! tuples (`workmem::SortMem`); where tuplesort dumps a run to tape, the rows so far are
//! sorted (as its quicksort orders them) and written to a temporary file as a run, and the
//! runs are merged as mergeruns merges them: runs dealt to at most merge-order tapes, merge
//! passes while a tape holds more than one, then a final merge as rows are read, through
//! tuplesort's heap (so equal keys come out in its order). EXPLAIN ANALYZE gets
//! tuplesort_get_stats' method and space.

use super::spill::{RowReader, TempFile};
use super::workmem::{self, BLCKSZ, SortMem, TAPE_BLOCK_DATA};
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::SortKey;
use crate::types::{DataType, Value};
use std::cmp::Ordering;
use std::collections::VecDeque;

/// tuplesort_get_stats' sortMethod.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortMethod {
    #[default]
    None,
    TopN,
    Quicksort,
    ExternalSort,
    ExternalMerge,
}

impl SortMethod {
    pub fn name(self) -> &'static str {
        match self {
            SortMethod::None => "still in progress",
            SortMethod::TopN => "top-N heapsort",
            SortMethod::Quicksort => "quicksort",
            SortMethod::ExternalSort => "external sort",
            SortMethod::ExternalMerge => "external merge",
        }
    }

    pub fn on_disk(self) -> bool {
        matches!(self, SortMethod::ExternalSort | SortMethod::ExternalMerge)
    }
}

/// Runs on tapes: each tape's runs as positions in the file, in order.
struct Tapes {
    file: TempFile,
    tapes: Vec<VecDeque<(u64, u64)>>,
    /// nOutputRuns, and the merge order (maxTapes).
    runs: usize,
    max: usize,
    /// PostgreSQL's bytes on each tape.
    pg: Vec<i64>,
}

impl Tapes {
    /// selectnewtape: a new tape while fewer than the merge order, else the next in turn.
    fn select(&mut self) -> usize {
        let t = if self.tapes.len() < self.max {
            self.tapes.push(VecDeque::new());
            self.pg.push(0);
            self.tapes.len() - 1
        } else {
            self.runs % self.tapes.len()
        };
        self.runs += 1;
        t
    }
}

type RecordInputs = Option<std::sync::Arc<super::setop_sorted::RecordKeys>>;

pub struct ExtSort {
    /// A sort mixing different anonymous record descriptors (see record_inputs).
    records: RecordInputs,
    /// The keys as compared: columns of the rows held (narrowed rows' places; keys that
    /// aren't columns are evaluated as rows come and appended to them).
    keys: Vec<SortKey>,
    cols: Vec<usize>,
    /// The keys as given (over the input's rows), the columns a held row has before the
    /// appended keys, and the input's column count.
    given: Vec<SortKey>,
    width: usize,
    /// The keys appended to a held row (those that aren't columns).
    appended: usize,
    full: usize,
    /// The sorted tuple's columns as PostgreSQL has them: the input's, then the keys that
    /// aren't columns (resjunk); and the ones read above (the others count as NULLs).
    types: Vec<DataType>,
    mask: Option<Vec<bool>>,
    /// The sorted tuple's columns where a target list says them (`layout`), in its order:
    /// places in a row with its appended keys. The tuple is counted over these.
    order: Option<Vec<usize>>,
    /// The values the sorted tuple holds after those columns that the rows don't (`layout`'s
    /// trailing constants): counted with each tuple.
    held: Vec<(Value, DataType)>,
    /// tuplesort_begin_datum (PostgreSQL's sort input is one column, the one read): that
    /// column; its values aren't counted in memory.
    datum: Option<usize>,
    /// The one column's values were computed since a tuple was last formed of them (an
    /// expression's result over the rows below: `made_datum`): tuplesort_putdatum copies such
    /// a varlena with the four-byte header it has, where one read from a formed tuple has
    /// the short one when it fits. (A sort of two columns or more forms tuples: every
    /// varlena that fits is short in them.)
    datum_made: bool,
    mem: SortMem,
    rows: Vec<Row>,
    /// Once the first run is written, the rows of the next ones packed as they come.
    packed: Option<Packed>,
    /// The rows held as they are stored, a scan's (`begin_stored`): no row is in `rows` or
    /// `packed` while this is set.
    stored: Option<Box<Stored>>,
    /// PostgreSQL's bytes on tape of `rows` (writetup_heap / writetup_datum).
    run_pg: i64,
    tapes: Option<Tapes>,
    /// TUPLESORT_RANDOMACCESS: the runs end up merged onto one tape ("external sort").
    random: bool,
    /// Rows were held narrowed: their tape bytes can't be counted again from them, so merge
    /// passes aren't followed block by block (`TapeSim`).
    narrowed: bool,
    /// The appended keys that are arithmetic, as kernels (`nodes::arith_kernels`; by key).
    kernels: Option<Box<[Option<super::kernel::K>]>>,
    /// A bounded sort's (a LIMIT above the Sort: nodeSort's TUPLESORT_ALLOWBOUNDED). Its
    /// tuples are aset.c chunks, counted with their headers and rounding, where an unbounded
    /// sort's are a bump context's (`sizes`); gone to tape, it is a sort like any other.
    bounded: bool,
}

/// What a sort's rows come out of.
pub enum Sorted {
    Mem(std::vec::IntoIter<Row>),
    Merge(Box<Merge>),
    /// A merge whose heap compares packed keys (`Merge::packer`): `Merge::next_packed`.
    MergePacked(Box<Merge>),
    /// Rows held as stored (`ExtSort::put_stored`), sorted in memory: each made as it is
    /// asked for.
    Stored(Box<StoredOut>),
}

/// A sort's rows held as stored, and their order.
pub struct StoredOut {
    bytes: Vec<u8>,
    ends: Vec<usize>,
    order: std::vec::IntoIter<usize>,
}

impl Sorted {
    #[inline]
    pub fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        match self {
            Sorted::Mem(it) => Ok(it.next()),
            Sorted::Merge(m) => m.next(ctx),
            Sorted::MergePacked(m) => m.next_packed(ctx),
            Sorted::Stored(s) => s.next(),
        }
    }
}

impl Sorted {
    /// `next` up to `n` times, the rows thrown away (an OFFSET's, `Node::skip_rows`): how many
    /// there were. Rows the sort holds in memory are passed over, values dropped and encoded
    /// rows never made; a merge's are read off its runs as `next` reads them.
    pub fn skip(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        fn pass<T>(it: &mut std::vec::IntoIter<T>, n: u64) -> u64 {
            let k = (it.len() as u64).min(n);
            if k > 0 {
                it.nth(k as usize - 1);
            }
            k
        }
        match self {
            Sorted::Mem(it) => Ok(pass(it, n)),
            Sorted::Stored(s) => Ok(pass(&mut s.order, n)),
            Sorted::Merge(_) | Sorted::MergePacked(_) => {
                let mut k = 0;
                while k < n && self.next(ctx)?.is_some() {
                    ctx.check()?;
                    k += 1;
                }
                Ok(k)
            }
        }
    }
}

impl StoredOut {
    /// The next row in order, made of its bytes. (Out of `Sorted::next`: with this in it
    /// that function was a call a row for every sort, 48 instructions a row of a sort that
    /// holds values.)
    #[inline(never)]
    fn next(&mut self) -> Result<Option<Row>> {
        match self.order.next() {
            Some(i) => {
                // (Past its tape bytes and its length.)
                let from = if i == 0 { 0 } else { self.ends[i - 1] };
                crate::storage::row::decode_row(&self.bytes[from + 8..self.ends[i]]).map(Some)
            }
            None => Ok(None),
        }
    }
}

impl Default for Sorted {
    fn default() -> Self {
        Sorted::Mem(Vec::new().into_iter())
    }
}

impl ExtSort {
    /// A sort of rows of `types` by `keys`; `narrow`: the rows are held narrowed (and its
    /// keys over them).
    pub(super) fn new(
        keys: &[SortKey],
        types: Vec<DataType>,
        mask: Option<Vec<bool>>,
        narrow: Option<&(super::nodes::Narrow, Vec<SortKey>)>,
        random: bool,
        ctx: &ExecCtx,
    ) -> ExtSort {
        let full = types.len();
        let width = narrow.map_or(full, |(n, _)| n.kept());
        let held = narrow.map_or(keys, |(_, k)| &k[..]);
        let mut extra = 0;
        let (keys2, cols): (Vec<SortKey>, Vec<usize>) = held
            .iter()
            .map(|k| {
                let c = match &k.expr {
                    Expr::Col(i, _) => *i,
                    _ => {
                        extra += 1;
                        width + extra - 1
                    }
                };
                (SortKey { expr: Expr::Col(c, k.expr.ty()), ..k.clone() }, c)
            })
            .collect();
        // (A key that isn't a column is one of the sorted tuple's (resjunk) columns too.)
        let mut types = types;
        let mut mask = mask;
        for k in held.iter().filter(|k| !matches!(k.expr, Expr::Col(..))) {
            types.push(k.expr.ty());
            if let Some(m) = &mut mask {
                m.resize(full, false);
                m.push(true);
            }
        }
        ExtSort {
            records: None,
            keys: keys2,
            cols,
            given: keys.to_vec(),
            width,
            appended: extra,
            full,
            datum: {
                // (The columns PostgreSQL's sort tuple has: those read, and the appended keys.)
                let cols: Vec<usize> = (0..types.len())
                    .filter(|&i| i >= full || mask.as_ref().is_none_or(|m| m.get(i).copied().unwrap_or(false)))
                    .collect();
                if let [c] = cols[..] { Some(c) } else { None }
            },
            datum_made: false,
            mask,
            order: None,
            held: Vec::new(),
            types,
            mem: SortMem::new(workmem::work_mem(ctx)),
            rows: Vec::new(),
            packed: None,
            stored: None,
            run_pg: 4,
            tapes: None,
            random,
            narrowed: false,
            kernels: super::nodes::arith_kernels(keys.iter().map(|k| &k.expr)),
            bounded: false,
        }
    }

    /// A UNION above different ROW constructors carries its input number at
    /// the end of each row. Keep that value on output, outside the tuple layout.
    pub(super) fn record_inputs(&mut self, keys: std::sync::Arc<super::setop_sorted::RecordKeys>) {
        self.records = Some(keys);
        self.width += 1;
    }

    /// The sorted tuple is `target`: expressions over the input's row, each one of its columns
    /// or a key of the sort, as PostgreSQL's plan has the Sort's target list (a window's
    /// input: `window::sort_tuple`). Alignment padding follows the list's order, and a column
    /// only a computed key reads is no column of it. Before the first row; nothing changes
    /// when an entry is neither a column nor a key.
    pub(super) fn layout(&mut self, target: &[Expr]) {
        fn bare(mut e: &Expr) -> &Expr {
            while let Expr::Collate(x, ..) | Expr::Relabel(x, _) = e {
                e = x;
            }
            e
        }
        // Where an entry is in a row with its appended keys: a column, or a key of the sort.
        let resolve = |e: &Expr| match bare(e) {
            Expr::Col(i, _) => (*i < self.full).then_some(*i),
            e => self
                .given
                .iter()
                .zip(&self.cols)
                .find(|(k, c)| **c >= self.width && bare(&k.expr).same_as(e))
                .map(|(_, c)| self.full + (c - self.width)),
        };
        // (Trailing constants of fixed-width types that are no key of the sort: entries of
        // PostgreSQL's target list that the rows here don't carry, each standing for a value
        // of its type that every tuple holds. A window's PARTITION BY / ORDER BY key the
        // select list lacks, which the level's Sort holds as a resjunk column:
        // `window::level_sort_tuple`. An entry the lookup finds, a constant key of the sort
        // among them, is laid out as ever. A list of such constants alone changes nothing:
        // no Sort's target list is that.)
        let fixed = |e: &Expr| {
            matches!(e, Expr::Const(v, _) if matches!(v,
                Value::Bool(_) | Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Float4(_) | Value::Float8(_)
                    | Value::Date(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::Time(_) | Value::Oid(_)))
        };
        let cut = target.iter().rposition(|e| !(fixed(e) && resolve(e).is_none())).map_or(0, |p| p + 1);
        let (target, held) = target.split_at(cut);
        let order: Option<Vec<usize>> = target.iter().map(resolve).collect();
        if let Some(order) = order.filter(|o| !o.is_empty()) {
            self.datum = if let ([c], true) = (&order[..], held.is_empty()) { Some(*c) } else { None };
            self.order = Some(order);
            self.held = held
                .iter()
                .filter_map(|e| match e {
                    Expr::Const(v, t) => Some((v.clone(), t.clone())),
                    _ => None,
                })
                .collect();
        }
    }

    /// This sort as a bounded one's (`bounded`), before its first row.
    pub(super) fn bounded(mut self) -> ExtSort {
        self.bounded = true;
        self
    }

    /// Whether the key at `i` is appended to the rows (not a column of them).
    pub(super) fn is_appended(&self, i: usize) -> bool {
        self.cols[i] >= self.width
    }

    /// What a bounded sort counts of the tuple `row` (with its appended keys, `extend`) when
    /// it comes, and gives back when it frees it (free_sort_tuple): its aset.c chunk both
    /// times; for a sort of one column's datums nothing when it comes (tuplesort_putdatum
    /// counts none), and its copy's chunk when freed if it is passed by reference (so such
    /// a sort's count goes down with every tuple it discards).
    pub(super) fn bounded_sizes(&self, row: &[Value], ctx: &ExecCtx) -> (i64, i64) {
        match self.datum {
            None => {
                let m = self.sizes(row, ctx).0;
                (m, m)
            }
            Some(c) => {
                let (v, ty) = (&row[c], &self.types[c]);
                let l = crate::catalog::relsize::typlen(ty);
                if v.is_null() || (l > 0 && l <= 8) {
                    return (0, 0);
                }
                let text = |v: &Value, t: &DataType| crate::types::text::format_value(v, t, ctx.fmt());
                (0, workmem::aset_chunk(crate::catalog::relsize::datum_width(v, ty, &text) as i64))
            }
        }
    }

    /// PostgreSQL's sort is of one column's datums (`datum`).
    pub(super) fn is_datum(&self) -> bool {
        self.datum.is_some()
    }

    /// The one column of a sort of datums (`datum`).
    pub(super) fn datum_col(&self) -> Option<usize> {
        self.datum
    }

    /// Before the first row: the sort's one column is an expression's result (`datum_made`).
    pub(super) fn made_datum(&mut self) {
        self.datum_made = true;
    }

    /// An input row (of the input's columns), narrowed by `narrow` to be held.
    pub(super) fn put(&mut self, mut row: Row, narrow: Option<&super::nodes::Narrow>, ctx: &ExecCtx) -> Result<()> {
        // (Room for exactly the keys: a push past a full row's capacity would double it.)
        if self.appended > 0 {
            row.reserve_exact(self.appended);
        }
        for (i, (k, &c)) in self.given.iter().zip(&self.cols).enumerate() {
            if c >= self.width {
                let v = super::nodes::eval_with(self.kernels.as_ref().and_then(|ks| ks[i].as_ref()), &k.expr, &row, ctx)?;
                row.push(v);
            }
        }
        self.put_sized(row, narrow, ctx)
    }

    /// The keys that aren't columns of `row` evaluated and put after its columns, as `put`
    /// puts them (a bounded sort sizes its tuples before it knows where they go).
    pub(super) fn extend(&self, row: &mut Row, ctx: &ExecCtx) -> Result<()> {
        if self.appended > 0 {
            row.reserve_exact(self.appended);
        }
        for (i, (k, &c)) in self.given.iter().zip(&self.cols).enumerate() {
            if c >= self.width {
                let v = super::nodes::eval_with(self.kernels.as_ref().and_then(|ks| ks[i].as_ref()), &k.expr, row, ctx)?;
                row.push(v);
            }
        }
        Ok(())
    }

    /// `put` of a row that has its appended keys (`extend`).
    pub(super) fn put_extended(&mut self, row: Row, narrow: Option<&super::nodes::Narrow>, ctx: &ExecCtx) -> Result<()> {
        self.put_sized(row, narrow, ctx)
    }

    /// (`put`'s and `put_extended`'s: the row with its keys counted and held.)
    #[inline(always)]
    fn put_sized(&mut self, mut row: Row, narrow: Option<&super::nodes::Narrow>, ctx: &ExecCtx) -> Result<()> {
        let (tuplen, tape) = self.sizes(&row, ctx);
        if let Some(n) = narrow {
            self.narrowed = true;
            let keys = row.split_off(self.full);
            row = n.shrink(row);
            row.extend(keys);
        }
        match &mut self.packed {
            Some(p) => p.push(row, &self.cols, tape as u32),
            None => self.rows.push(row),
        }
        self.run_pg += tape;
        if self.mem.put(tuplen) {
            self.dump(ctx)?;
        }
        Ok(())
    }

    /// Before the first row: whether this sort holds its rows as they are stored, a scan's
    /// (`put_stored`): a sort of whole rows by columns whose keys pack into one number
    /// (`fastsort::Packer`), its tuple the rows' columns as they are. Not a bounded sort, a
    /// datum sort, one whose tuple is laid out by a target list, or one with a computed key.
    /// (Nor one whose rows are held narrowed: such a sort has `width < full`, a Sort's
    /// `Narrow` leaving four columns out at least, and its caller asks `narrow_sort` first.)
    pub(super) fn begin_stored(&mut self) -> bool {
        let fits = self.appended == 0
            && self.width == self.full
            && self.datum.is_none()
            && self.order.is_none()
            && !self.random
            && !self.bounded
            && self.rows.is_empty()
            && self.tapes.is_none();
        // (Keys of fixed widths: a numeric key has none from a row's stored bytes,
        // `Packer::numeric`, and its sort holds values as before.)
        let Some(packer) = fits.then(|| super::fastsort::Packer::of(&self.keys)).flatten().filter(|p| !p.numeric()) else {
            return false;
        };
        self.stored = Some(Box::new(Stored {
            bytes: Vec::new(),
            ends: Vec::new(),
            keys: Vec::new(),
            key: StoredKey::Packed(packer),
            cols: Vec::new(),
            text: super::storedrow::text_cols(&self.types),
        }));
        true
    }

    /// `begin_stored` of a sort of one column's datums whose rows are that column alone
    /// (`put_stored_datum` then, not `put_stored`). A numeric key packs here, from its
    /// stored bytes (`Packer::key_stored_numeric`). A single text datum can
    /// also be ordered in place when its comparison is bytewise.
    /// (Functions of their own, this and the two below: `begin_stored`, `put_stored` and
    /// `put_made` have one caller, `SortNode::sort_stored`, which has them inlined; a second
    /// caller left them out of line and its loop read 17 to 20 instructions a row more, a
    /// sort of whole rows by int keys +0.6% to +1.2%. An exact count, release builds.)
    pub(super) fn begin_stored_datums(&mut self) -> bool {
        let fits = self.appended == 0
            && self.width == self.full
            && self.datum.is_some()
            // (Not a datum an expression made, `made_datum`: `put_stored_datum` counts the
            // header a stored one has. Agent 351's review.)
            && !self.datum_made
            && self.types.len() == 1
            && self.order.is_none()
            && !self.random
            && !self.bounded
            && self.rows.is_empty()
            && self.tapes.is_none();
        let Some(key) = fits.then(|| StoredKey::datum(&self.keys, &self.types[0])).flatten() else {
            return false;
        };
        self.stored = Some(Box::new(Stored {
            bytes: Vec::new(),
            ends: Vec::new(),
            keys: Vec::new(),
            key,
            cols: Vec::new(),
            text: super::storedrow::text_cols(&self.types),
        }));
        true
    }

    /// Whether a sort of one column's datums has them passed by value (8 bytes on tape,
    /// whatever the type's width: `sizes`).
    pub(super) fn datum_byval(&self) -> bool {
        self.datum.is_some_and(|c| {
            let l = crate::catalog::relsize::typlen(&self.types[c]);
            l > 0 && l <= 8
        })
    }

    /// `put` of a row as it is stored (`StoredBatch`'s: its encoded values), after
    /// `begin_stored`: its key packed and its tuple counted from its bytes (`storedrow::measure`),
    /// the bytes held as a run has them. No value is made but one of a kind that isn't
    /// counted in place (a numeric, a bpchar: that value alone, for its length). False,
    /// nothing held: a row that isn't of the sort's columns, or whose key doesn't pack (a
    /// value of another class than its column's); the caller makes it and gives it to
    /// `put_made`.
    #[inline]
    pub(super) fn put_stored(&mut self, data: &[u8], ctx: &ExecCtx) -> Result<bool> {
        let Some(st) = &mut self.stored else { return Ok(false) };
        let Some(len) = super::storedrow::measure(data, &self.types, &st.text, self.mask.as_deref(), ctx, &mut st.cols) else {
            return Ok(false);
        };
        let Some(key) = st.key.stored(data, &st.cols) else {
            return Ok(false);
        };
        // A full sort under a large LIMIT still charges bounded chunks.
        let tape = len - workmem::MINIMAL_TUPLE_DATA_OFFSET + 4;
        st.push(tape as u32, key, |b| b.extend_from_slice(data));
        self.run_pg += tape;
        let mem = if self.bounded { workmem::aset_chunk(len) } else { workmem::maxalign(len) };
        if self.mem.put(mem) {
            self.dump_held(ctx)?;
        }
        Ok(true)
    }

    /// `put_stored` of a sort of one column's datums (`begin_stored_datums`): the datum's
    /// key packed from its bytes and its tape bytes counted from them as `sizes` counts a
    /// datum's (nothing in memory; 8 bytes passed by value, `byval`; a NULL none; any other
    /// its datum's own: `storedrow::measure`'s tuple less its header), no value made of it
    /// until it is handed up. A numeric sorted so was made twice before, by the scan and
    /// again where the sort was read. False as `put_stored`.
    #[inline]
    pub(super) fn put_stored_datum(&mut self, data: &[u8], byval: bool, ctx: &ExecCtx) -> Result<bool> {
        let Some(st) = &mut self.stored else { return Ok(false) };
        let Some(len) = super::storedrow::measure(data, &self.types, &st.text, None, ctx, &mut st.cols) else {
            return Ok(false);
        };
        let Some(key) = st.key.stored(data, &st.cols) else {
            return Ok(false);
        };
        // (`measure`'s tuple of one value: its header, 16 bytes, then the datum from offset 0.)
        let n = if st.cols[0].tag == crate::storage::row::tag::NULL {
            0
        } else if byval {
            8
        } else {
            len - 16
        };
        let tape = 4 + n;
        // (`Stored::push`'s bytes, written here: that function is `put_stored`'s, inlined.)
        st.bytes.extend_from_slice(&(tape as u32).to_le_bytes());
        st.bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        st.bytes.extend_from_slice(data);
        st.ends.push(st.bytes.len());
        st.keys.push(key);
        self.run_pg += tape;
        if self.mem.put(0) {
            self.dump_held(ctx)?;
        }
        Ok(true)
    }

    /// Pick one integer straight from a stored row for a DISTINCT sort.
    /// Its single-column encoding is a count of one and the tagged datum.
    /// A by-value datum adds eight tape bytes unless NULL, and no tuple
    /// memory. Keep the same run boundaries as `put_stored_datum`.
    #[inline]
    pub(super) fn put_integer_column(&mut self, data: &[u8], col: usize, ctx: &ExecCtx) -> Result<()> {
        let mut pos = 0;
        if crate::storage::sst::get_varint(data, &mut pos)? <= col as u64 {
            return Err(crate::error::internal("a stored row short of the column a sort reads"));
        }
        for _ in 0..col {
            crate::storage::row::skip_value_fast(data, &mut pos)?;
        }
        if let Some(st) = &mut self.stored
            && let StoredKey::Packed(packer) = &st.key
            && let Some((key, len)) = packer.stored_integer(&data[pos..])
        {
            let tape = if len == 1 { 4 } else { 12 };
            st.push(tape, key, |b| {
                b.push(1);
                b.extend_from_slice(&data[pos..pos + len]);
            });
            self.run_pg += i64::from(tape);
            if self.mem.put(0) {
                self.dump_held(ctx)?;
            }
            return Ok(());
        }
        self.put_made_datum(vec![crate::storage::row::decode_value(data, &mut pos)?], ctx)
    }

    /// `put` of a datum `put_stored_datum` didn't take, made by the caller: the datums held
    /// so far are made values and the sort goes on as it does without them (`unstore`).
    #[inline(never)]
    pub(super) fn put_made_datum(&mut self, row: Row, ctx: &ExecCtx) -> Result<()> {
        self.unstore()?;
        self.put(row, None, ctx)
    }

    /// `put` of a row `put_stored` didn't take, made by the caller: encoded and held with the
    /// stored rows when its key packs from those bytes; else the rows held so far are made
    /// values and the sort goes on as it does without them (`unstore`).
    /// (Its key from its bytes, `key_stored`, not from its values: a second caller of
    /// `Packer::key` changed how a merge's heap had it inlined.)
    pub(super) fn put_made(&mut self, row: Row, ctx: &ExecCtx) -> Result<()> {
        if self.stored.is_some() {
            let (tuplen, tape) = self.sizes(&row, ctx);
            let st = self.stored.as_mut().expect("checked above");
            let at = st.bytes.len();
            st.push(tape as u32, 0, |b| crate::storage::row::encode_row_into(b, &row));
            let data = &st.bytes[at + 8..];
            let key = match super::storedrow::measure(data, &self.types, &st.text, self.mask.as_deref(), ctx, &mut st.cols) {
                Some(_) => st.key.stored(data, &st.cols),
                None => None,
            };
            match key {
                Some(key) => {
                    *st.keys.last_mut().expect("pushed above") = key;
                    self.run_pg += tape;
                    if self.mem.put(tuplen) {
                        self.dump_held(ctx)?;
                    }
                    return Ok(());
                }
                None => {
                    st.bytes.truncate(at);
                    st.ends.pop();
                    st.keys.pop();
                }
            }
        }
        self.unstore()?;
        self.put(row, None, ctx)
    }

    /// The rows held as stored made values, in their order: nothing of the sort's counts
    /// changes, they were counted as they came.
    #[inline(never)]
    fn unstore(&mut self) -> Result<()> {
        let Some(st) = self.stored.take() else { return Ok(()) };
        for i in 0..st.ends.len() {
            let b = st.row(i);
            let w = u32::from_le_bytes(b[..4].try_into().unwrap());
            let row = crate::storage::row::decode_row(&b[8..])?;
            match &mut self.packed {
                Some(p) => p.push(row, &self.cols, w),
                None => self.rows.push(row),
            }
        }
        Ok(())
    }

    /// What tuplesort counts of a tuple (`row`: the input's columns and the appended keys) in
    /// memory and on tape (writetup_heap / writetup_datum).
    /// (Inlined: `put`'s per row, `dump`'s per row of the first run.)
    #[inline(always)]
    fn sizes(&self, row: &[Value], ctx: &ExecCtx) -> (i64, i64) {
        let trail = if self.random { 4 } else { 0 };
        if let Some(c) = self.datum {
            let v = &row[c];
            let ty = &self.types[c];
            let n = if v.is_null() {
                0
            } else if crate::catalog::relsize::typlen(ty) > 0 && crate::catalog::relsize::typlen(ty) <= 8 {
                8
            } else {
                let text = |v: &Value, t: &DataType| crate::types::text::format_value(v, t, ctx.fmt());
                let w = crate::catalog::relsize::datum_width(v, ty, &text) as i64;
                // (A short varlena is its bytes and one: unpacked, its bytes and four. Only a
                // varlena has the two headers, and one stored plain has four either way.)
                let short = w <= 127 && crate::catalog::relsize::typlen(ty) == -1 && !crate::catalog::relsize::plain_storage(ty);
                if self.datum_made && short { w + 3 } else { w }
            };
            return (0, 4 + n + trail);
        }
        let len = match &self.order {
            Some(order) if self.held.is_empty() => workmem::minimal_tuple_len_order(row, &self.types, order, ctx),
            Some(order) => workmem::minimal_tuple_len_order_held(row, &self.types, order, &self.held, ctx),
            None => workmem::minimal_tuple_len_of(row, &self.types, self.mask.as_deref(), ctx),
        };
        let mem = if self.bounded { workmem::aset_chunk(len) } else { workmem::maxalign(len) };
        (mem, len - workmem::MINIMAL_TUPLE_DATA_OFFSET + 4 + trail)
    }

    /// dumptuples: the rows so far sorted and written as the next run.
    fn dump(&mut self, ctx: &ExecCtx) -> Result<()> {
        if let Some(mut p) = self.packed.take() {
            let r = self.dump_packed(&mut p, ctx);
            self.packed = Some(p);
            return r;
        }
        let rows = std::mem::take(&mut self.rows);
        if rows.is_empty() && self.tapes.is_some() {
            return Ok(());
        }
        let rows = self.sort_run(rows, ctx)?;
        // (Each row's tape bytes beside it, for the merge passes.)
        let sizes: Vec<u32> = rows.iter().map(|r| if self.narrowed { 0 } else { self.sizes(r, ctx).1 as u32 }).collect();
        // (The next runs' rows are packed as they come.)
        // Packed keys omit the input number needed to compare record types.
        if self.records.is_none() {
            self.packed = Some(Packed::default());
        }
        if self.tapes.is_none() {
            let max = self.mem.tapes.unwrap_or(6);
            self.tapes = Some(Tapes { file: TempFile::create(ctx)?, tapes: Vec::new(), runs: 0, max, pg: Vec::new() });
        }
        let pg = std::mem::replace(&mut self.run_pg, 4);
        let t = self.tapes.as_mut().unwrap();
        let tape = t.select();
        let start = t.file.pos();
        for (r, &w) in rows.iter().zip(&sizes) {
            t.file.write_sized_row(w, r)?;
        }
        t.tapes[tape].push_back((start, t.file.pos()));
        t.pg[tape] += pg;
        // (Full blocks are written as runs build; partial ones as the tapes are read.)
        let full: i64 = t.pg.iter().map(|b| b / workmem::TAPE_BLOCK_DATA).sum();
        t.file.pg_size((full * BLCKSZ) as u64)
    }

    /// A packed run (`Packed`) sorted as `sort_run` sorts rows, and written.
    fn dump_packed(&mut self, p: &mut Packed, ctx: &ExecCtx) -> Result<()> {
        let n = p.ends.len();
        if n == 0 {
            return Ok(());
        }
        let order = p.order(&self.keys, ctx)?;
        let pg = std::mem::replace(&mut self.run_pg, 4);
        let t = self.tapes.as_mut().expect("a run written before");
        let tape = t.select();
        let start = t.file.pos();
        for i in order {
            t.file.append(p.row(i))?;
        }
        p.clear();
        t.tapes[tape].push_back((start, t.file.pos()));
        t.pg[tape] += pg;
        let full: i64 = t.pg.iter().map(|b| b / workmem::TAPE_BLOCK_DATA).sum();
        t.file.pg_size((full * BLCKSZ) as u64)
    }

    /// `dump` of a sort that holds its rows as stored: `dump_stored` of them.
    /// (Its own way to the run, not through `dump`: with the stored rows' case in `dump`,
    /// or with these callers of it, `dump` was compiled with a call to `memchr` where it
    /// sorts a run of strings, inlined before: a sort of one text column through runs read
    /// 24 instructions a row more, `count(DISTINCT b)` 18.)
    #[inline(never)]
    fn dump_held(&mut self, ctx: &ExecCtx) -> Result<()> {
        let mut st = self.stored.take().expect("rows held as stored");
        let r = self.dump_stored(&mut st, ctx);
        self.stored = Some(st);
        r
    }

    /// A run of rows held as stored, sorted by their packed keys (`Stored::order`) and
    /// written: the bytes as they are held, each row's tape bytes before it.
    #[inline(never)]
    fn dump_stored(&mut self, st: &mut Stored, ctx: &ExecCtx) -> Result<()> {
        if st.ends.is_empty() && self.tapes.is_some() {
            return Ok(());
        }
        let order = st.order(ctx)?;
        if self.tapes.is_none() {
            // (As `dump`'s first run: rows made values from here on are packed as they come.)
            self.packed = Some(Packed::default());
            let max = self.mem.tapes.unwrap_or(6);
            self.tapes = Some(Tapes { file: TempFile::create(ctx)?, tapes: Vec::new(), runs: 0, max, pg: Vec::new() });
        }
        let pg = std::mem::replace(&mut self.run_pg, 4);
        let t = self.tapes.as_mut().unwrap();
        let tape = t.select();
        let start = t.file.pos();
        for i in order {
            t.file.append(st.row(i))?;
        }
        st.clear();
        t.tapes[tape].push_back((start, t.file.pos()));
        t.pg[tape] += pg;
        let full: i64 = t.pg.iter().map(|b| b / workmem::TAPE_BLOCK_DATA).sum();
        t.file.pg_size((full * BLCKSZ) as u64)
    }

    /// One run's rows in tuplesort's order.
    fn sort_run(&self, rows: Vec<Row>, ctx: &ExecCtx) -> Result<Vec<Row>> {
        if let Some(records) = &self.records {
            let mut rows = rows;
            let mut compare = |a: &Row, b: &Row| records.tagged(a, b, &self.keys, ctx);
            let mut cmp = super::pgsort::Cmp::new(&mut compare).stops(ctx);
            super::pgsort::pg_qsort(&mut rows, &mut cmp);
            return cmp.err.map_or(Ok(rows), Err);
        }
        super::nodes::sort_rows(rows, &self.keys, ctx)
    }

    /// tuplesort_performsort, and the stats EXPLAIN ANALYZE shows: (method, kB).
    pub fn finish(mut self, ctx: &ExecCtx) -> Result<(Sorted, SortMethod, u64)> {
        let Some(_) = &self.tapes else {
            let kb = (self.mem.used() as u64).div_ceil(1024);
            if let Some(st) = self.stored.take() {
                return Ok((st.sorted(ctx)?, SortMethod::Quicksort, kb));
            }
            let input = std::mem::take(&mut self.rows);
            let mut rows = self.sort_run(input, ctx)?;
            if self.cols.iter().any(|&c| c >= self.width) {
                for r in &mut rows {
                    r.truncate(self.width);
                }
            }
            return Ok((Sorted::Mem(rows.into_iter()), SortMethod::Quicksort, kb));
        };
        match self.stored.is_some() {
            true => self.dump_held(ctx)?,
            false => self.dump(ctx)?,
        }
        let t = self.tapes.take().unwrap();
        let method = if self.random { SortMethod::ExternalSort } else { SortMethod::ExternalMerge };
        // (The tape buffers merge passes read with, unless the rows' tape bytes are unknown;
        // pass-by-value datums have no slab.)
        let byval = self.datum.is_some_and(|c| {
            let l = crate::catalog::relsize::typlen(&self.types[c]);
            l > 0 && l <= 8
        });
        let mem = (!self.narrowed).then(|| self.mem.merge_buffer_mem(t.tapes.len(), !byval));
        let width = self.width;
        let keys = self.keys;
        let (m, blocks) = merge_runs(t, keys, width, self.random, mem, self.records, ctx)?;
        let kb = (blocks * BLCKSZ) as u64 / 1024;
        let m = Box::new(m);
        Ok((if m.packer.is_some() { Sorted::MergePacked(m) } else { Sorted::Merge(m) }, method, kb))
    }
}

/// logtape.c's blocks through tuplesort's merge passes (a sort's tape set hands out the lowest
/// free block, else a new one; a block read back into a tape's buffer is freed at once, and
/// written over by the pass's output): the file's size (LogicalTapeSetBlocks, EXPLAIN's
/// Disk) is the most blocks ever handed out, which a pass grows when its output needs a block
/// before its inputs' reads have freed one.
struct TapeSim {
    /// nBlocksAllocated, and the free list's length.
    high: i64,
    free: i64,
    /// tape_buffer_mem, the merge order, and this pass's read buffer (whole blocks).
    mem: i64,
    max: usize,
    buf: i64,
    /// The pass's input tapes: their bytes, bytes read, bytes in the blocks read, blocks read.
    ins: Vec<[i64; 4]>,
    /// The pass's output tapes: bytes written, blocks taken.
    outs: Vec<[i64; 2]>,
    out: usize,
}

impl TapeSim {
    /// A merge pass over tapes of `bytes` each (`runs` runs on them).
    fn pass(&mut self, bytes: &[i64], runs: usize) {
        self.buf = SortMem::read_buffer(self.mem, bytes.len(), runs, self.max);
        self.ins = bytes.iter().map(|&b| [b, 0, 0, 0]).collect();
        self.outs.clear();
    }

    /// LogicalTapeRead of `n` bytes of input `i`: ltsReadFillBuffer once its buffer is read,
    /// blocks while the buffer has more than a block's room.
    fn read(&mut self, i: usize, mut n: i64) {
        let t = &mut self.ins[i];
        let nb = (t[0] + TAPE_BLOCK_DATA - 1) / TAPE_BLOCK_DATA;
        while n > 0 {
            if t[1] == t[2] {
                let mut got = 0;
                while t[3] < nb {
                    got += if t[3] == nb - 1 { t[0] - (nb - 1) * TAPE_BLOCK_DATA } else { TAPE_BLOCK_DATA };
                    t[3] += 1;
                    self.free += 1;
                    if self.buf - got <= BLCKSZ {
                        break;
                    }
                }
                if got == 0 {
                    return;
                }
                t[2] += got;
            }
            let k = n.min(t[2] - t[1]);
            t[1] += k;
            n -= k;
        }
    }

    /// A tuple of `w` tape bytes read from input `i`, or (None) its run's end mark.
    fn read_tuple(&mut self, i: usize, w: Option<u32>) {
        self.read(i, 4);
        if let Some(w) = w {
            self.read(i, w as i64 - 4);
        }
    }

    /// LogicalTapeWrite of `n` bytes to the current output: a block taken when the one
    /// being filled is full and more comes.
    fn write(&mut self, mut n: i64) {
        while self.outs.len() <= self.out {
            self.outs.push([0, 0]);
        }
        let o = &mut self.outs[self.out];
        while n > 0 {
            if o[0] == o[1] * TAPE_BLOCK_DATA {
                if self.free > 0 {
                    self.free -= 1;
                } else {
                    self.high += 1;
                }
                o[1] += 1;
            }
            let k = n.min(o[1] * TAPE_BLOCK_DATA - o[0]);
            o[0] += k;
            n -= k;
        }
    }
}

/// mergeruns: merge passes while some tape holds more than one run (or, with random
/// access, until one run is left), then the final merge's rows as they're read; and the
/// blocks the tape set ends with (`TapeSim`; `mem`: tape_buffer_mem, None: the runs' blocks).
fn merge_runs(mut t: Tapes, mut keys: Vec<SortKey>, width: usize, random: bool, mem: Option<i64>, records: RecordInputs, ctx: &ExecCtx) -> Result<(Merge, i64)> {
    let mut sim = mem.map(|mem| TapeSim {
        high: workmem::tape_blocks(&t.pg),
        free: 0,
        mem,
        max: t.max,
        buf: BLCKSZ,
        ins: Vec::new(),
        outs: Vec::new(),
        out: 0,
    });
    let mut blocks = workmem::tape_blocks(&t.pg);
    loop {
        let inputs = std::mem::take(&mut t.tapes);
        let nruns: usize = inputs.iter().map(VecDeque::len).sum();
        let ntapes = inputs.len();
        let bytes = std::mem::take(&mut t.pg);
        t.runs = 0;
        if !random && nruns <= ntapes {
            if let Some(s) = &sim {
                blocks = s.high;
            }
            t.file.pg_size((blocks * BLCKSZ) as u64)?;
            let mut srcs = Vec::new();
            for mut q in inputs {
                if let Some((s, e)) = q.pop_front() {
                    srcs.push(t.file.reader(s, e)?);
                }
            }
            let (m, _) = Merge::begin(t.file, srcs, keys, width, records, ctx)?;
            return Ok((m, blocks));
        }
        if let Some(s) = &mut sim {
            s.pass(&bytes, nruns);
        }
        // Merges of the next run of each tape (of as many tapes as runs remain), each onto
        // the next output tape, until the input runs are used up.
        let mut inputs = inputs;
        let mut left = nruns;
        while left > 0 {
            let active = ntapes.min(left);
            let mut srcs = Vec::new();
            for q in inputs.iter_mut().take(active) {
                if let Some((s, e)) = q.pop_front() {
                    srcs.push(t.file.reader(s, e)?);
                }
            }
            left -= srcs.len();
            let out = t.select();
            let start = t.file.pos();
            // The merge owns its keys for the whole run, including the final
            // merge. Move them between runs only.
            let (mut m, firsts) = Merge::begin_runs(srcs, keys, records.clone(), ctx)?;
            if let Some(s) = &mut sim {
                s.out = out;
                for (i, w) in firsts.into_iter().enumerate() {
                    s.read_tuple(i, w);
                }
            }
            while let Some((r, src, w, next)) = m.next_entry(ctx)? {
                ctx.check()?;
                if let Some(s) = &mut sim {
                    s.write(w as i64);
                    s.read_tuple(src, next);
                }
                t.file.write_sized_row(w, &r)?;
            }
            keys = m.keys;
            if let Some(s) = &mut sim {
                // (markrunend.)
                s.write(4);
            }
            t.tapes[out].push_back((start, t.file.pos()));
        }
        // (The outputs' bytes: the next pass's inputs.)
        t.pg = match &sim {
            Some(s) => (0..t.tapes.len()).map(|i| s.outs.get(i).map_or(0, |o| o[0])).collect(),
            None => vec![0; t.tapes.len()],
        };
        if let Some(s) = &sim {
            blocks = s.high;
        }
        if t.tapes.iter().map(VecDeque::len).sum::<usize>() <= 1 && random {
            t.file.pg_size((blocks * BLCKSZ) as u64)?;
            let mut srcs = Vec::new();
            if let Some((s, e)) = t.tapes.first_mut().and_then(VecDeque::pop_front) {
                srcs.push(t.file.reader(s, e)?);
            }
            let (m, _) = Merge::begin(t.file, srcs, keys, width, records, ctx)?;
            return Ok((m, blocks));
        }
    }
}

/// A merge of sorted runs through tuplesort's heap (tuplesort_heap_insert / replace_top /
/// delete_top): (row, source, its tape bytes) entries, the top the smallest.
pub struct Merge {
    records: RecordInputs,
    heap: Vec<(Row, usize, u32)>,
    /// The heap's rows' keys packed into numbers, entry by entry (`fastsort::Packer`), while
    /// every row read has had keys that pack (`packer`): the heap compares them, not the
    /// rows' values through `compare_values` (the same outcomes). Not kept up once a row's
    /// keys didn't pack (`packer` None): the values are compared from there.
    packed: Vec<u128>,
    packer: Option<super::fastsort::Packer>,
    srcs: Vec<RowReader>,
    /// Each source's rows read ahead of the heap's need (`RowReader::read_sized_rows`: a few
    /// that lay whole in its buffer), the next one first.
    ahead: Vec<VecDeque<(u32, Row)>>,
    keys: Vec<SortKey>,
    /// Per key, whether it is of type bpchar (`nodes::compare_as`), when one is (empty: the
    /// keys compare as they ever did, `cmp`).
    bpchar: Vec<bool>,
    width: usize,
    /// Keeps the runs' file open while they're read.
    _file: Option<TempFile>,
}

fn cmp(a: &Row, b: &Row, keys: &[SortKey], ctx: &ExecCtx) -> Result<Ordering> {
    for k in keys {
        let Expr::Col(c, _) = k.expr else { unreachable!() };
        match super::nodes::compare_plain(&a[c], &b[c], k, ctx)? {
            Ordering::Equal => {}
            o => return Ok(o),
        }
    }
    Ok(Ordering::Equal)
}

/// `cmp` where a key is of type bpchar (`Merge::bpchar`; chosen where `cmp` is called, which
/// stays as it was for the rest).
#[inline(never)]
fn cmp_bpchar(a: &Row, b: &Row, keys: &[SortKey], bpchar: &[bool], ctx: &ExecCtx) -> Result<Ordering> {
    for (k, &bp) in keys.iter().zip(bpchar) {
        let Expr::Col(c, _) = k.expr else { unreachable!() };
        match super::nodes::compare_as(&a[c], &b[c], k, bp, ctx)? {
            Ordering::Equal => {}
            o => return Ok(o),
        }
    }
    Ok(Ordering::Equal)
}

/// The most rows, and encoded bytes of rows, a merge's source reads ahead at a call
/// (`Merge::ahead`).
const AHEAD_ROWS: usize = 32;
const AHEAD_BYTES: usize = 4096;

impl Merge {
    fn begin(file: TempFile, srcs: Vec<RowReader>, keys: Vec<SortKey>, width: usize, records: RecordInputs, ctx: &ExecCtx) -> Result<(Merge, Vec<Option<u32>>)> {
        let (mut m, firsts) = Merge::begin_runs(srcs, keys, records, ctx)?;
        m.width = width;
        m._file = Some(file);
        Ok((m, firsts))
    }

    /// beginmerge: each source's first row into the heap; their tape bytes (None: the source
    /// is empty).
    fn begin_runs(mut srcs: Vec<RowReader>, keys: Vec<SortKey>, records: RecordInputs, ctx: &ExecCtx) -> Result<(Merge, Vec<Option<u32>>)> {
        let mut m = Merge {
            heap: Vec::with_capacity(srcs.len()),
            packed: Vec::with_capacity(srcs.len()),
            packer: if records.is_some() { None } else { super::fastsort::Packer::of(&keys) },
            records,
            srcs: Vec::new(),
            ahead: Vec::new(),
            bpchar: Some(super::nodes::bpchar_keys(&keys)).filter(|b| b.iter().any(|&x| x)).unwrap_or_default(),
            keys,
            width: usize::MAX,
            _file: None,
        };
        let mut firsts = Vec::with_capacity(srcs.len());
        for (i, s) in srcs.iter_mut().enumerate() {
            let first = s.read_sized_row()?;
            firsts.push(first.as_ref().map(|f| f.0));
            if let Some((w, r)) = first {
                // tuplesort_heap_insert.
                let mut j = m.heap.len();
                let pk = m.pack(&r);
                m.heap.push((r, i, w));
                m.packed.push(pk);
                while j > 0 {
                    let p = (j - 1) >> 1;
                    if m.cmp_at(j, p, ctx)? != Ordering::Less {
                        break;
                    }
                    m.heap.swap(j, p);
                    if m.packer.is_some() {
                        m.packed.swap(j, p);
                    }
                    j = p;
                }
            }
        }
        m.ahead = srcs.iter().map(|_| VecDeque::new()).collect();
        m.srcs = srcs;
        Ok((m, firsts))
    }

    /// `row`'s packed keys for the heap (0, and no more packing, once a row's don't pack).
    #[inline]
    fn pack(&mut self, row: &[Value]) -> u128 {
        let Some(p) = &self.packer else { return 0 };
        match p.key(row) {
            Some(k) => k,
            None => self.pack_numeric(row),
        }
    }

    /// `pack` of a row the fixed-width walk has no key for: a numeric key's
    /// (`Packer::key_numeric`); else 0, and no more packing.
    /// (Out of line and cold: a merge by fixed-width keys, which never comes here, packs
    /// every row it reads through `pack`.)
    #[cold]
    #[inline(never)]
    fn pack_numeric(&mut self, row: &[Value]) -> u128 {
        match self.packer.as_ref().and_then(|p| p.key_numeric(row)) {
            Some(k) => k,
            None => {
                self.packer = None;
                0
            }
        }
    }

    /// The heap's entries `i` and `j` compared.
    #[inline]
    fn cmp_at(&self, i: usize, j: usize, ctx: &ExecCtx) -> Result<Ordering> {
        if self.packer.is_some() {
            return Ok(self.packed[i].cmp(&self.packed[j]));
        }
        let (a, b, keys) = (&self.heap[i].0, &self.heap[j].0, &self.keys);
        match &self.records {
            Some(records) => records.tagged(a, b, keys, ctx),
            None if self.bpchar.is_empty() => cmp(a, b, keys, ctx),
            None => cmp_bpchar(a, b, keys, &self.bpchar, ctx),
        }
    }

    /// `next` where the heap compares packed keys (`Sorted::MergePacked`): `next_entry`'s
    /// steps for the row alone. Its source, its tape bytes and the next row's are a merge
    /// pass's to count, not the final merge's, and went through three returns with the row;
    /// the keys were taken and put back around the call. Its own function, chosen once a
    /// sort: inside `next` it cost the sorts whose keys don't pack 12 instructions a row.
    pub fn next_packed(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.packer.is_some() && !self.heap.is_empty() {
            let src = self.heap[0].1;
            // (A row its source read ahead. When those are used up, or the source's run is
            // at its end, `next` does the step: `read_sized_rows` and `replace_top` keep
            // their one caller, `next_entry`. Called from here too they were no longer
            // inlined there, and sorts of text paid 7 to 37 instructions a row for it.)
            if let Some((w, r)) = self.ahead[src].pop_front() {
                let tk = self.pack(&r);
                if self.packer.is_some() {
                    let mut row = self.replace_top_packed((r, src, w), tk).0;
                    row.truncate(self.width);
                    return Ok(Some(row));
                }
                // (The row doesn't pack: put back, and by the values from here.)
                self.ahead[src].push_front((w, r));
            }
        }
        self.next(ctx)
    }

    /// The next row (the input's columns only).
    pub fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        Ok(self.next_entry(ctx)?.map(|(mut r, ..)| {
            r.truncate(self.width);
            r
        }))
    }

    /// The top row, its source and tape bytes, and what was read from that source in its
    /// place (the next row's tape bytes; None: its run ended).
    fn next_entry(&mut self, ctx: &ExecCtx) -> Result<Option<(Row, usize, u32, Option<u32>)>> {
        if self.heap.is_empty() {
            return Ok(None);
        }
        let src = self.heap[0].1;
        // (The source's next row: read with a few after it, up to 4 kB of them.)
        let read = match self.ahead[src].pop_front() {
            Some(r) => Some(r),
            None => {
                self.srcs[src].read_sized_rows(&mut self.ahead[src], AHEAD_ROWS, AHEAD_BYTES)?;
                self.ahead[src].pop_front()
            }
        };
        let got = read.as_ref().map(|r| r.0);
        let next = match read {
            Some((w, r)) => (r, src, w),
            // tuplesort_heap_delete_top: the last entry replaces the top.
            None => {
                let last = self.heap.pop().unwrap();
                self.packed.pop();
                if self.heap.is_empty() {
                    return Ok(Some((last.0, last.1, last.2, None)));
                }
                last
            }
        };
        let (row, w) = self.replace_top(next, ctx)?;
        Ok(Some((row, src, w, got)))
    }

    /// tuplesort_heap_replace_top: `t` sifted down from the top; the old top returned.
    fn replace_top(&mut self, t: (Row, usize, u32), ctx: &ExecCtx) -> Result<(Row, u32)> {
        // (Keys that pack: the numbers' loop. A row whose keys don't ends the packing here,
        // and it is sifted by the rows' values with the others, as below.)
        if self.packer.is_some() {
            let tk = self.pack(&t.0);
            if self.packer.is_some() {
                return Ok(self.replace_top_packed(t, tk));
            }
        }
        // Choose once per replacement. A text key can make two comparisons at
        // every level of the heap, neither of which needs a record type test.
        let keys = &self.keys;
        match &self.records {
            Some(records) => Self::replace_by(&mut self.heap, t, |a, b| records.tagged(a, b, keys, ctx)),
            None if self.bpchar.is_empty() => Self::replace_by(&mut self.heap, t, |a, b| cmp(a, b, keys, ctx)),
            None => Self::replace_by(&mut self.heap, t, |a, b| cmp_bpchar(a, b, keys, &self.bpchar, ctx)),
        }
    }

    fn replace_by(
        heap: &mut [(Row, usize, u32)],
        t: (Row, usize, u32),
        compare: impl Fn(&Row, &Row) -> Result<Ordering>,
    ) -> Result<(Row, u32)> {
        let n = heap.len();
        let mut i = 0;
        loop {
            let mut j = 2 * i + 1;
            if j >= n {
                break;
            }
            if j + 1 < n && compare(&heap[j].0, &heap[j + 1].0)? == Ordering::Greater {
                j += 1;
            }
            let o = compare(&t.0, &heap[j].0)?;
            if o != Ordering::Greater {
                break;
            }
            heap.swap(i, j);
            i = j;
        }
        // (The old top sank to `i` through the swaps: `t` takes its place.)
        let old = std::mem::replace(&mut heap[i], t);
        Ok((old.0, old.2))
    }

    /// `replace_top` by the entries' packed keys (`packed`, `tk`: `t`'s).
    #[inline(always)]
    fn replace_top_packed(&mut self, t: (Row, usize, u32), tk: u128) -> (Row, u32) {
        let n = self.heap.len();
        let mut i = 0;
        loop {
            let mut j = 2 * i + 1;
            if j >= n {
                break;
            }
            if j + 1 < n && self.packed[j] > self.packed[j + 1] {
                j += 1;
            }
            if tk <= self.packed[j] {
                break;
            }
            self.heap.swap(i, j);
            // (The old top's number goes with it: `tk` is written where it stops.)
            self.packed[i] = self.packed[j];
            i = j;
        }
        let old = std::mem::replace(&mut self.heap[i], t);
        self.packed[i] = tk;
        (old.0, old.2)
    }
}

/// A run's rows packed as they come in (`spill::put_row`, one buffer) and their keys' values
/// beside them: the run is sorted by the keys and written in its order without reaching rows
/// spread over the heap (each a vector of values) again, which was most of a spilling sort's
/// time, and holds a fraction of their memory.
/// Rows held as they are stored (`ExtSort::put_stored`): each as a run has it (its tape
/// bytes, its length, its encoded values: `spill::put_sized_row`'s bytes), where each ends,
/// and each one's packed key.
struct Stored {
    bytes: Vec<u8>,
    ends: Vec<usize>,
    keys: Vec<u128>,
    key: StoredKey,
    /// `storedrow::measure`'s columns of the row being put, and the columns counted as text.
    cols: Vec<super::storedrow::Col>,
    text: Vec<bool>,
}

/// Text is eligible only when one bytewise datum is the whole
/// row. In this case keys hold lengths (plus one, zero for NULL) so
/// even long common prefixes can be resolved from the original bytes.
enum StoredKey {
    Packed(super::fastsort::Packer),
    Text { desc: bool, nulls_first: bool },
}

impl StoredKey {
    fn datum(keys: &[SortKey], ty: &DataType) -> Option<Self> {
        if matches!(ty, DataType::Text | DataType::Varchar(_))
            && let [k] = keys
            && k.using.is_none()
            && matches!(k.expr, Expr::Col(0, DataType::Text | DataType::Varchar(_)))
        {
            return Some(Self::Text { desc: k.desc, nulls_first: k.nulls_first });
        }
        super::fastsort::Packer::of(keys).map(Self::Packed)
    }

    #[inline]
    fn stored(&self, data: &[u8], cols: &[super::storedrow::Col]) -> Option<u128> {
        match self {
            Self::Packed(p) if p.numeric() => p.key_stored_numeric(data, cols),
            Self::Packed(p) => p.key_stored(data, cols),
            Self::Text { .. } => {
                use crate::storage::row::tag;
                match cols[0].tag {
                    tag::NULL => Some(0),
                    tag::TEXT => {
                        let s = &data[cols[0].at as usize..];
                        if !s.is_ascii() && std::str::from_utf8(s).is_err() {
                            return None;
                        }
                        Some(s.len() as u128 + 1)
                    }
                    _ => None,
                }
            }
        }
    }
}

impl Stored {
    /// A row of tape bytes `w` and key `key`, its encoded values appended by `data`.
    #[inline]
    fn push(&mut self, w: u32, key: u128, data: impl FnOnce(&mut Vec<u8>)) {
        self.bytes.extend_from_slice(&w.to_le_bytes());
        let at = self.bytes.len();
        self.bytes.extend_from_slice(&[0; 4]);
        data(&mut self.bytes);
        let n = (self.bytes.len() - at - 4) as u32;
        self.bytes[at..at + 4].copy_from_slice(&n.to_le_bytes());
        self.ends.push(self.bytes.len());
        self.keys.push(key);
    }

    fn row(&self, i: usize) -> &[u8] {
        &self.bytes[if i == 0 { 0 } else { self.ends[i - 1] }..self.ends[i]]
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.keys.clear();
    }

    /// The rows sorted in memory, to be made as they are asked for. (Out of line, as
    /// `ExtSort::dump_stored`: `finish` is as it was but for a test and a call.)
    #[inline(never)]
    fn sorted(mut self, ctx: &ExecCtx) -> Result<Sorted> {
        let order = self.order(ctx)?.into_iter();
        let Stored { bytes, ends, .. } = self;
        Ok(Sorted::Stored(Box::new(StoredOut { bytes, ends, order })))
    }

    /// The rows' order as `nodes::sort_rows` would sort them: by their packed keys, rows
    /// of one key that differ in PostgreSQL's sort's order (`fastsort::order_keys`).
    /// (Differ: in their held bytes, tape bytes and all. Two rows of equal values held
    /// in other bytes, a numeric in its two forms, count as different and take that
    /// order; never two different rows as the same.)
    fn order(&mut self, ctx: &ExecCtx) -> Result<Vec<usize>> {
        let keys = std::mem::take(&mut self.keys);
        match self.key {
            StoredKey::Packed(_) => super::fastsort::order_keys(keys, |a, b| self.row(a) == self.row(b), ctx),
            StoredKey::Text { desc, nulls_first } => super::fastsort::text_datums(keys.len(), desc, nulls_first, |i| {
                let len = (keys[i] as usize).checked_sub(1)?;
                let end = self.ends[i];
                Some(&self.bytes[end - len..end])
            }, ctx),
        }
    }
}

#[derive(Default)]
struct Packed {
    bytes: Vec<u8>,
    /// Each row's end in `bytes`.
    ends: Vec<usize>,
    /// The keys' values, row by row.
    keys: Vec<Value>,
}

impl Packed {
    fn push(&mut self, row: Row, cols: &[usize], w: u32) {
        self.keys.extend(cols.iter().map(|&c| row[c].clone()));
        super::spill::put_sized_row(&mut self.bytes, w, &row);
        self.ends.push(self.bytes.len());
    }

    fn row(&self, i: usize) -> &[u8] {
        &self.bytes[if i == 0 { 0 } else { self.ends[i - 1] }..self.ends[i]]
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.keys.clear();
    }

    /// The rows' order as `nodes::sort_rows` would sort them (tuplesort's quicksort over
    /// the rows in the order they came).
    fn order(&self, keys: &[SortKey], ctx: &ExecCtx) -> Result<Vec<usize>> {
        let (n, nk) = (self.ends.len(), keys.len());
        let key = |i: usize, k: usize| &self.keys[i * nk + k];
        if let Some(o) = super::fastsort::order_with(n, keys, key, |a, b| self.row(a) == self.row(b), None, ctx)? {
            return Ok(o);
        }
        let mut f = |a: &usize, b: &usize| -> Result<Ordering> {
            for (k, sk) in keys.iter().enumerate() {
                match super::nodes::compare_values(key(*a, k), key(*b, k), sk, ctx)? {
                    Ordering::Equal => {}
                    o => return Ok(o),
                }
            }
            Ok(Ordering::Equal)
        };
        let mut cmp = super::pgsort::Cmp::new(&mut f).stops(ctx);
        let sorted = super::pgsort::tuplesort((0..n).collect(), None, &mut cmp);
        match cmp.err {
            Some(e) => Err(e),
            None => Ok(sorted),
        }
    }
}
