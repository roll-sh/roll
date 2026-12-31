//! Query memory: PostgreSQL's accounting of a node's working memory against work_mem /
//! hash_mem, so that a node spills where PostgreSQL's does (and EXPLAIN ANALYZE shows its
//! method, batches and sizes). The engine's own rows are bigger than PostgreSQL's tuples;
//! what decides is PostgreSQL's count of them (`minimal_tuple_len`), which keeps a node's
//! memory within a constant factor of work_mem and its spills where the reference's are.

use crate::types::{DataType, Value};

pub const BLCKSZ: i64 = 8192;
/// A logical tape block's payload (BLCKSZ less its TapeBlockTrailer).
pub const TAPE_BLOCK_DATA: i64 = BLCKSZ - 16;
/// sizeof(SortTuple).
const SORT_TUPLE: i64 = 24;
/// ALLOC_CHUNKHDRSZ (MemoryChunk) and ALLOCSET_SEPARATE_THRESHOLD.
const CHUNK_HDR: i64 = 8;
const SEPARATE_THRESHOLD: i64 = 8192;
/// offsetof(MinimalTupleData, t_infomask2): what a tape write leaves out of a MinimalTuple.
pub const MINIMAL_TUPLE_DATA_OFFSET: i64 = 10;
/// tuplesort's INITIAL_MEMTUPSIZE, TAPE_BUFFER_OVERHEAD, MERGE_BUFFER_SIZE.
const INITIAL_MEMTUPSIZE: usize = 1024;
const TAPE_BUFFER_OVERHEAD: i64 = BLCKSZ;
const MERGE_BUFFER_SIZE: i64 = BLCKSZ * 32;

/// work_mem in bytes (at least 64 kB, as tuplesort takes it).
pub fn work_mem(ctx: &super::ExecCtx) -> i64 {
    let s = ctx.sess.settings.borrow();
    let kb = s.get_raw("work_mem").and_then(|v| v.parse::<i64>().ok()).unwrap_or(4096);
    kb.max(64) * 1024
}

/// maintenance_work_mem in bytes.
pub fn maintenance_work_mem(ctx: &super::ExecCtx) -> usize {
    let s = ctx.sess.settings.borrow();
    s.get_raw("maintenance_work_mem").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(65536) * 1024
}

thread_local! {
    /// `rewrite_memory` on this thread (`with_rewrite_memory`; 0: as the server's memory and the settings have it).
    static REWRITE_MEMORY_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with `rewrite_memory` at `bytes`, on this thread (so a test's small tables go the big ones' way).
#[doc(hidden)]
pub fn with_rewrite_memory<R>(bytes: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&REWRITE_MEMORY_HERE, bytes, "workmem::REWRITE_MEMORY_HERE");
    f()
}

/// What a command that writes a whole table (an ALTER's rewrite, REFRESH, CREATE TABLE AS) may hold of its rows, in bytes really held
/// (`row_memory`), before it writes them as they come (`rewrite_limit`). Rows held are quicker, but a table's size knows no bound.
pub fn rewrite_memory(ctx: &super::ExecCtx) -> usize {
    match REWRITE_MEMORY_HERE.with(|m| m.get()) {
        0 => rewrite_limit(ctx.sess.settings.borrow().given("maintenance_work_mem"), crate::configuration::server_memory()),
        n => n,
    }
}

/// What such a command's sort of its rows may take: maintenance_work_mem, but no more than it may hold of them; a quarter of that where
/// nobody set it (`Held` doesn't count it: 64 MB from 2 GB on).
pub fn rewrite_sort_memory(ctx: &super::ExecCtx) -> usize {
    let hold = rewrite_memory(ctx);
    let most = if ctx.sess.settings.borrow().given("maintenance_work_mem").is_some() { hold } else { hold / 4 };
    maintenance_work_mem(ctx).min(most).max(64 << 10)
}

/// What the commands that write whole tables hold of their rows, all sessions together (`Held`).
static TOGETHER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What one of them holds, in bytes: too much past `rewrite_memory`, or past an eighth of that where all sessions together hold more
/// than an eighth of the server's memory. So a small table stays in memory whatever the others do, and many sessions with a big one
/// each don't add up.
pub struct Held {
    bytes: usize,
    /// What TOGETHER has of them (`STEP`).
    counted: usize,
    limit: usize,
    together: usize,
}

impl Held {
    /// TOGETHER follows in steps of this.
    const STEP: usize = 64 << 10;

    pub fn new(ctx: &super::ExecCtx) -> Held {
        let limit = rewrite_memory(ctx);
        let alone = REWRITE_MEMORY_HERE.with(|m| m.get()) != 0;
        Held::of(limit, if alone { usize::MAX } else { limit.max((crate::configuration::server_memory() / 8) as usize) })
    }

    fn of(limit: usize, together: usize) -> Held {
        Held { bytes: 0, counted: 0, limit, together }
    }

    /// So many bytes are held now: whether that's too much.
    pub fn now(&mut self, bytes: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.bytes = bytes;
        if bytes.abs_diff(self.counted) >= Self::STEP || bytes == 0 {
            match bytes >= self.counted {
                true => TOGETHER.fetch_add(bytes - self.counted, Relaxed),
                false => TOGETHER.fetch_sub(self.counted - bytes, Relaxed),
            };
            self.counted = bytes;
        }
        bytes > self.limit || bytes > self.limit / 8 && TOGETHER.load(Relaxed) > self.together
    }

    /// `now`, with `more` than before.
    pub fn add(&mut self, more: usize) -> bool {
        self.now(self.bytes + more)
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.now(0);
    }
}

/// 256 MB, or an eighth of the `server`'s memory if that is less; more where somebody set maintenance_work_mem higher (`given`, in kB):
/// its default, 64 MB, is no reason to hold more on a small server.
fn rewrite_limit(given: Option<&str>, server: u64) -> usize {
    let given = given.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0) * 1024;
    given.max((server / 8).min(256 << 20) as usize)
}

/// A block of `n` bytes as the allocator gives it: rounded up by an eighth at most, with an Arc's counts.
fn block(n: usize) -> usize {
    n + n / 8 + 24
}

/// The memory a held row takes, from above: its place in a list that doubles as it grows, its values, and what they have elsewhere.
pub fn row_memory(row: &[Value]) -> usize {
    2 * size_of::<super::Row>() + block(size_of_val(row)) + row.iter().map(value_memory).sum::<usize>()
}

fn numeric_memory(n: &crate::types::Numeric) -> usize {
    let digits = if let crate::types::Numeric::Finite { int, .. } = n { int.outside() } else { 0 };
    block(size_of_val(n) + digits)
}

/// What `v` has outside of itself, from above.
fn value_memory(v: &Value) -> usize {
    use crate::types::json::Jsonb;
    let list = |l: &[Value]| block(size_of_val(l)) + l.iter().map(value_memory).sum::<usize>();
    let range = |r: &crate::types::range::Range| size_of_val(r) + r.lower.iter().chain(&r.upper).map(value_memory).sum::<usize>();
    match v {
        Value::Text(s) | Value::Json(s) => block(s.len()),
        Value::Bytea(b) | Value::Bits(_, b) | Value::Inet(b, _) | Value::Ext(_, b) => block(b.len()),
        Value::Numeric(n) => numeric_memory(n),
        Value::Array(a) => block(size_of_val(&**a)) + block(size_of_val(&a.dims[..])) + list(&a.items),
        Value::Record(r) => 48 + list(r),
        Value::Range(r) => block(range(r)),
        Value::Multirange(r) => 48 + block(r.iter().map(range).sum()),
        Value::Geo(g) => block(size_of_val(&**g)) + match &**g {
            crate::types::geo::Geo::Path(p) => block(size_of_val(&p.p[..])),
            crate::types::geo::Geo::Polygon(p) => block(size_of_val(&p.p[..])),
            _ => 0,
        },
        Value::TsVector(t) => 48 + block(size_of_val(&t.lexemes[..])) + t.lexemes.iter().map(|l| block(l.word.len()) + block(size_of_val(&l.pos[..]))).sum::<usize>(),
        // (Its operands' words are short.)
        Value::TsQuery(q) => 48 + 2 * block(size_of_val(&q.items[..])),
        Value::Snapshot(s) => 48 + block(size_of_val(&s.xip[..])),
        // (A document nests as deep as its text: not by recursion.)
        Value::Jsonb(j) => {
            let (mut sum, mut left) = (block(size_of::<Jsonb>()), vec![&**j]);
            while let Some(j) = left.pop() {
                match j {
                    Jsonb::Null | Jsonb::Bool(_) => {}
                    Jsonb::Number(n) => sum += numeric_memory(n),
                    Jsonb::String(s) => sum += block(s.len()),
                    Jsonb::Array(l) => {
                        sum += block(size_of_val(&l[..]));
                        left.extend(l);
                    }
                    Jsonb::Object(l) => {
                        sum += block(size_of_val(&l[..])) + l.iter().map(|(k, _)| block(k.len())).sum::<usize>();
                        left.extend(l.iter().map(|(_, v)| v));
                    }
                }
            }
            sum
        }
        _ => 0,
    }
}

/// GetMemoryChunkSpace of an aset.c chunk of `size` bytes: a power of two (at least 8)
/// with its header, or the size itself past the chunk limit.
pub fn aset_chunk(size: i64) -> i64 {
    if size > SEPARATE_THRESHOLD {
        maxalign(size) + CHUNK_HDR
    } else {
        (size.max(8) as u64).next_power_of_two() as i64 + CHUNK_HDR
    }
}

pub fn maxalign(n: i64) -> i64 {
    (n + 7) & !7
}

/// The t_len of a MinimalTuple of `row` (of columns `types`): heap_form_minimal_tuple's
/// header and null bitmap, then the values as a heap tuple lays them out.
pub fn minimal_tuple_len(row: &[Value], types: &[DataType], ctx: &super::ExecCtx) -> i64 {
    minimal_tuple_len_of(row, types, None, ctx)
}

/// `minimal_tuple_len` with the columns `mask` leaves out NULL (as the planner makes the
/// columns nothing above reads: remove_unused_subquery_outputs).
pub fn minimal_tuple_len_of(row: &[Value], types: &[DataType], mask: Option<&[bool]>, ctx: &super::ExecCtx) -> i64 {
    let kept = |i: usize| mask.is_none_or(|m| m.get(i).copied().unwrap_or(true));
    let has_null = row.iter().enumerate().any(|(i, v)| v.is_null() || !kept(i));
    // (SizeofMinimalTupleHeader 15, the bitmap, MAXALIGNed at MINIMAL_TUPLE_OFFSET 8.)
    let bitmap = if has_null { types.len().div_ceil(8) as i64 } else { 0 };
    let hoff = maxalign(15 + bitmap + 8) - 8;
    hoff + data_len(row.iter().zip(types).enumerate().filter(|(i, _)| kept(*i)).map(|(_, p)| p), ctx)
}

/// The t_len of a MinimalTuple of the columns `cols` marks only (None: all): a tuple of a
/// node's target list, the other columns not in it at all (a Hash's input, CP_SMALL_TLIST).
pub fn minimal_tuple_len_cols(row: &[Value], types: &[DataType], cols: Option<&[bool]>, ctx: &super::ExecCtx) -> i64 {
    let kept = |i: usize| cols.is_none_or(|m| m.get(i).copied().unwrap_or(false));
    let mut natts = 0usize;
    let mut has_null = false;
    for (i, v) in row.iter().enumerate() {
        if kept(i) {
            natts += 1;
            has_null |= v.is_null();
        }
    }
    let bitmap = if has_null { natts.div_ceil(8) as i64 } else { 0 };
    let hoff = maxalign(15 + bitmap + 8) - 8;
    hoff + data_len(row.iter().zip(types).enumerate().filter(|(i, _)| kept(*i)).map(|(_, p)| p), ctx)
}

/// The t_len of a MinimalTuple of the row's columns `order` lists, in that order (a target
/// list's columns aren't in the table's order: alignment padding follows theirs).
pub fn minimal_tuple_len_order(row: &[Value], types: &[DataType], order: &[usize], ctx: &super::ExecCtx) -> i64 {
    let has_null = order.iter().any(|&i| row[i].is_null());
    let bitmap = if has_null { order.len().div_ceil(8) as i64 } else { 0 };
    let hoff = maxalign(15 + bitmap + 8) - 8;
    hoff + data_len(order.iter().map(|&i| (&row[i], &types[i])), ctx)
}

/// `minimal_tuple_len_order` of a tuple that holds, after the row's columns `order` lists,
/// the values `held` (never NULL) that the row doesn't: a Sort's target list entries the
/// engine doesn't carry in its rows (`ExtSort::layout`).
pub fn minimal_tuple_len_order_held(
    row: &[Value],
    types: &[DataType],
    order: &[usize],
    held: &[(Value, DataType)],
    ctx: &super::ExecCtx,
) -> i64 {
    let has_null = order.iter().any(|&i| row[i].is_null());
    let bitmap = if has_null { (order.len() + held.len()).div_ceil(8) as i64 } else { 0 };
    let hoff = maxalign(15 + bitmap + 8) - 8;
    hoff + data_len(order.iter().map(|&i| (&row[i], &types[i])).chain(held.iter().map(|(v, t)| (v, t))), ctx)
}

/// The start of a MinimalTuple shared by a run of rows.
pub(super) struct OrderPrefix {
    n: usize,
    null: bool,
    off: i64,
}

impl OrderPrefix {
    /// The first `outer` columns stay the same. Tuple order can interleave
    /// both sides, so reuse only the layout before the first inner column.
    pub(super) fn new(row: &[Value], outer: usize, types: &[DataType], order: &[usize], ctx: &super::ExecCtx) -> Self {
        let n = order.iter().take_while(|&&i| i < outer).count();
        let null = order[..n].iter().any(|&i| row[i].is_null());
        let off = data_len_from(0, order[..n].iter().map(|&i| (&row[i], &types[i])), ctx);
        Self { n, null, off }
    }

    #[inline]
    pub(super) fn of(&self, row: &[Value], types: &[DataType], order: &[usize], ctx: &super::ExecCtx) -> i64 {
        let rest = &order[self.n..];
        let has_null = self.null || rest.iter().any(|&i| row[i].is_null());
        let bitmap = if has_null { order.len().div_ceil(8) as i64 } else { 0 };
        let hoff = maxalign(15 + bitmap + 8) - 8;
        hoff + data_len_from(self.off, rest.iter().map(|&i| (&row[i], &types[i])), ctx)
    }
}

/// `minimal_tuple_len_order` of rows read one after another whose leading columns (in
/// `order`) stay from one row to the next (`hashjoin::same_value`: a nested loop's outer
/// columns in each of an outer row's joined rows): the tuple's bytes up to the last of them
/// are kept, not counted again for each row (a numeric's and a char(n)'s length are worked
/// out from the value). The columns tracked are found as `hashjoin::Lead` finds them.
#[derive(Default)]
pub struct OrderLen {
    vals: Vec<Value>,
    /// The tuple's data bytes after each tracked value.
    offs: Vec<i64>,
    /// Whether a tracked value is NULL: the row's are the same, so only the columns after
    /// them are looked at for one (TPC-H q02's build: the NULL test of every column was 22%
    /// of `of`).
    null: bool,
    miss: usize,
    started: bool,
    fixed: FixedLen,
}

impl OrderLen {
    pub fn of(&mut self, row: &[Value], types: &[DataType], order: &[usize], ctx: &super::ExecCtx) -> i64 {
        if let Some(l) = self.fixed.get(row) {
            return l;
        }
        let l = self.of_values(row, types, order, ctx);
        self.fixed.learn(row, order, l);
        l
    }

    #[inline]
    fn of_values(&mut self, row: &[Value], types: &[DataType], order: &[usize], ctx: &super::ExecCtx) -> i64 {
        if self.started && self.vals.is_empty() {
            return minimal_tuple_len_order(row, types, order, ctx);
        }
        if !self.started {
            self.started = true;
            self.miss = usize::MAX;
            self.vals.resize(order.len(), Value::Null);
            self.offs.resize(order.len(), 0);
            self.track(0, row, types, order, ctx);
        }
        let m = self.vals.iter().zip(order).take_while(|(a, i)| super::hashjoin::same_value(a, &row[**i])).count();
        if m < self.vals.len() {
            if m == self.miss {
                self.vals.truncate(m);
                self.offs.truncate(m);
                self.null = self.vals.iter().any(Value::is_null);
            } else {
                self.miss = m;
                self.track(m, row, types, order, ctx);
            }
        } else {
            self.miss = usize::MAX;
        }
        let prefix = OrderPrefix { n: self.vals.len(), null: self.null, off: self.offs.last().copied().unwrap_or(0) };
        prefix.of(row, types, order, ctx)
    }

    /// The tracked values from place `m` on become `row`'s.
    fn track(&mut self, m: usize, row: &[Value], types: &[DataType], order: &[usize], ctx: &super::ExecCtx) {
        let mut off = if m == 0 { 0 } else { self.offs[m - 1] };
        let n = self.vals.len();
        for ((v, o), &i) in self.vals[m..].iter_mut().zip(&mut self.offs[m..]).zip(&order[m..n]) {
            *v = row[i].clone();
            off = data_len_from(off, std::iter::once((&row[i], &types[i])), ctx);
            *o = off;
        }
        self.null = self.vals.iter().any(Value::is_null);
    }
}

/// A tuple's length kept for rows whose values at its columns (`at`) are of the same
/// fixed-width kinds, none NULL, as the first row's (`learn`): a fixed-width value's bytes
/// and padding follow from its kind and place alone (`data_len_from`). Rows whose first
/// isn't such a row are never looked at again.
#[derive(Default)]
pub struct FixedLen {
    at: Vec<usize>,
    kinds: Vec<std::mem::Discriminant<Value>>,
    len: i64,
    tried: bool,
}

impl FixedLen {
    /// The length, when `row` is of the kept kinds.
    #[inline]
    pub fn get(&self, row: &[Value]) -> Option<i64> {
        if self.kinds.is_empty() {
            return None;
        }
        for (k, &i) in self.kinds.iter().zip(&self.at) {
            if row.get(i).is_none_or(|v| std::mem::discriminant(v) != *k) {
                return None;
            }
        }
        Some(self.len)
    }

    /// `len` is the length of `row`'s tuple of columns `at`: kept when they are all
    /// fixed-width values (none NULL) and `row` is the first row asked about.
    #[inline]
    pub fn learn(&mut self, row: &[Value], at: &[usize], len: i64) {
        if !self.tried {
            self.tried = true;
            self.learn_first(row, at, len);
        }
    }

    #[cold]
    fn learn_first(&mut self, row: &[Value], at: &[usize], len: i64) {
        let fixed = |v: &Value| {
            matches!(
                v,
                Value::Int2(_)
                    | Value::Int4(_)
                    | Value::Int8(_)
                    | Value::Float4(_)
                    | Value::Float8(_)
                    | Value::Date(_)
                    | Value::Oid(_)
                    | Value::Timestamp(_)
                    | Value::Timestamptz(_)
                    | Value::Time(_)
                    | Value::Bool(_)
            )
        };
        if at.is_empty() || !at.iter().all(|&i| row.get(i).is_some_and(fixed)) {
            return;
        }
        self.at = at.to_vec();
        self.kinds = at.iter().map(|&i| std::mem::discriminant(&row[i])).collect();
        self.len = len;
    }
}

/// `data_len` of values laid out after `off` bytes of the tuple's data: the bytes after them.
pub(super) fn data_len_from<'a>(mut off: i64, vals: impl Iterator<Item = (&'a Value, &'a DataType)>, ctx: &super::ExecCtx) -> i64 {
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, ctx.fmt());
    for (v, ty) in vals {
        if v.is_null() {
            continue;
        }
        off += match (v, ty) {
            (Value::Int4(_) | Value::Date(_) | Value::Oid(_) | Value::Float4(_), _) => align(off, 4) - off + 4,
            (Value::Int8(_) | Value::Float8(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::Time(_), _) => {
                align(off, 8) - off + 8
            }
            (Value::Int2(_), _) => align(off, 2) - off + 2,
            (Value::Bool(_) | Value::Char(_), _) => 1,
            (Value::Text(s), DataType::Text | DataType::Varchar(_)) => varlena(off, s.len() as i64),
            (Value::Text(s), DataType::Bpchar(m)) if s.is_ascii() => {
                let n = s.len() as i64;
                varlena(off, if *m > 4 { n.max(*m as i64 - 4) } else { n })
            }
            (Value::Bytea(b), _) => varlena(off, b.len() as i64),
            _ => crate::catalog::relsize::datum_bytes(off as usize, v, ty, &text) as i64,
        };
    }
    off
}

/// `minimal_tuple_len` of rows of the same columns counted one after another (a hashed
/// DISTINCT's groups): ints, floats, dates, times, bools, text and bytea laid out inline,
/// any other value by `minimal_tuple_len`.
pub struct TupleLen {
    types: Vec<DataType>,
    /// Per column: whether a string is a text / varchar (`data_len`'s varlena case).
    text: Vec<bool>,
}

impl TupleLen {
    pub fn new(types: Vec<DataType>) -> TupleLen {
        let text = types.iter().map(|t| matches!(t, DataType::Text | DataType::Varchar(_))).collect();
        TupleLen { types, text }
    }

    #[inline(always)]
    pub fn of(&self, row: &[Value], ctx: &super::ExecCtx) -> i64 {
        let mut off: i64 = 0;
        let mut nulls = false;
        for (v, &text) in row.iter().zip(&self.text) {
            off += match v {
                Value::Null => {
                    nulls = true;
                    0
                }
                Value::Int4(_) | Value::Date(_) | Value::Oid(_) | Value::Float4(_) => align(off, 4) - off + 4,
                Value::Int8(_) | Value::Float8(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::Time(_) => {
                    align(off, 8) - off + 8
                }
                Value::Int2(_) => align(off, 2) - off + 2,
                Value::Bool(_) | Value::Char(_) => 1,
                Value::Text(s) if text => varlena(off, s.len() as i64),
                Value::Bytea(b) => varlena(off, b.len() as i64),
                _ => return minimal_tuple_len(row, &self.types, ctx),
            };
        }
        if row.len() > self.text.len() {
            return minimal_tuple_len(row, &self.types, ctx);
        }
        let bitmap = if nulls { self.types.len().div_ceil(8) as i64 } else { 0 };
        maxalign(15 + bitmap + 8) - 8 + off
    }
}

/// The values' bytes as a heap tuple lays them out (NULLs take none).
fn data_len<'a>(vals: impl Iterator<Item = (&'a Value, &'a DataType)>, ctx: &super::ExecCtx) -> i64 {
    let mut off: i64 = 0;
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, ctx.fmt());
    for (v, ty) in vals {
        if v.is_null() {
            continue;
        }
        off += match (v, ty) {
            (Value::Int4(_) | Value::Date(_) | Value::Oid(_) | Value::Float4(_), _) => align(off, 4) - off + 4,
            (Value::Int8(_) | Value::Float8(_) | Value::Timestamp(_) | Value::Timestamptz(_) | Value::Time(_), _) => {
                align(off, 8) - off + 8
            }
            (Value::Int2(_), _) => align(off, 2) - off + 2,
            (Value::Bool(_) | Value::Char(_), _) => 1,
            (Value::Text(s), DataType::Text | DataType::Varchar(_)) => varlena(off, s.len() as i64),
            // (An ASCII char(n)'s characters are its bytes: padded to n, as `varlena_payload`
            // counts it, without counting them again; a hash join sizes every inner row.)
            (Value::Text(s), DataType::Bpchar(m)) if s.is_ascii() => {
                let n = s.len() as i64;
                varlena(off, if *m > 4 { n.max(*m as i64 - 4) } else { n })
            }
            (Value::Bytea(b), _) => varlena(off, b.len() as i64),
            _ => crate::catalog::relsize::datum_bytes(off as usize, v, ty, &text) as i64,
        };
    }
    off
}

fn align(off: i64, a: i64) -> i64 {
    (off + a - 1) / a * a
}

/// A varlena of `payload` bytes at `off`: a short header when it fits, else aligned with
/// a 4-byte one.
fn varlena(off: i64, payload: i64) -> i64 {
    if payload < 127 { payload + 1 } else { align(off, 4) - off + payload + 4 }
}

/// tuplesort_merge_order.
pub fn merge_order(allowed: i64) -> usize {
    (allowed / (2 * TAPE_BUFFER_OVERHEAD + MERGE_BUFFER_SIZE)).clamp(6, 500) as usize
}

/// Whether a bounded sort (`bound` rows wanted, `allowed` bytes of work_mem) of tuples of at
/// most `max_len` bytes (t_len) is sure to make its bounded heap once more than twice its
/// bound of rows came, whatever the rows: twice the bound and one of the largest tuples,
/// with the tuple array doubled to hold them, take half of work_mem or less. Then every
/// doubling of the array is granted (grow_memtuples doubles while the memory in use is no
/// more than what is left) and memory never runs out before the heap is made, so the sort
/// can't go to tape (`SortMem::put_bounded`).
pub fn bounded_heap_sure(allowed: i64, bound: usize, max_len: i64) -> bool {
    let Some(n) = bound.checked_mul(2).and_then(|n| n.checked_add(1)) else { return false };
    let mut size = INITIAL_MEMTUPSIZE;
    while size <= n {
        let Some(s) = size.checked_mul(2) else { return false };
        size = s;
    }
    (n as i64)
        .checked_mul(aset_chunk(max_len))
        .and_then(|t| t.checked_add((size as i64).checked_mul(SORT_TUPLE)?.checked_add(CHUNK_HDR + 8)?))
        .is_some_and(|total| total <= allowed / 2)
}

/// The tuple array fills at or before this bound even when the tuples
/// themselves cost nothing. put_bounded therefore gives put's answer
/// until the first run goes to tape (or the input ends in memory).
pub fn bound_cannot_fit(allowed: i64, bound: usize) -> bool {
    bound >= (allowed / SORT_TUPLE) as usize
}

/// tuplesort's memory accounting (USEMEM / LACKMEM, grow_memtuples) as tuples arrive:
/// when the tuples so far must go to tape as a run.
#[derive(Clone, Debug)]
pub struct SortMem {
    pub allowed: i64,
    avail: i64,
    memtupsize: usize,
    count: usize,
    grow: bool,
    /// The tuples' bytes counted since the last run.
    tuple_mem: i64,
    /// Switched to runs on tape (inittapes): the merge order then.
    pub tapes: Option<usize>,
}

impl SortMem {
    pub fn new(allowed: i64) -> SortMem {
        SortMem {
            allowed,
            avail: allowed - array_space(INITIAL_MEMTUPSIZE),
            memtupsize: INITIAL_MEMTUPSIZE,
            count: 0,
            grow: true,
            tuple_mem: 0,
            tapes: None,
        }
    }

    /// Memory in use (allowedMem - availMem): what "Memory: NkB" shows of an in-memory sort.
    pub fn used(&self) -> i64 {
        self.allowed - self.avail
    }

    /// tuplesort_reset's tuplesort_begin_batch: all the memory available again, and the
    /// memtuples array allocated (and counted) anew only when the last sort grew it; an
    /// array still at its first size stays, not counted again.
    pub fn begin_batch(&mut self) {
        self.avail = self.allowed;
        self.count = 0;
        self.grow = true;
        self.tuple_mem = 0;
        self.tapes = None;
        if self.memtupsize != INITIAL_MEMTUPSIZE {
            self.memtupsize = INITIAL_MEMTUPSIZE;
            self.avail -= array_space(INITIAL_MEMTUPSIZE);
        }
    }

    /// mergeruns' tape_buffer_mem, once the last run is written (its tuples freed): the
    /// memtuples array given back, a slab slot of 1 kB for each of the `tapes` input tapes and
    /// one more (`slab`: the sort's tuples aren't pass-by-value datums) and the heap's array
    /// of `tapes` taken.
    pub fn merge_buffer_mem(&self, tapes: usize, slab: bool) -> i64 {
        let slab = if slab { (tapes as i64 + 1) * 1024 } else { 0 };
        self.avail + self.tuple_mem + array_space(self.memtupsize) - slab - aset_chunk(tapes as i64 * SORT_TUPLE)
    }

    /// merge_read_buffer_size of a merge pass over `inputs` tapes holding `runs` runs, merge
    /// order `max`, out of `mem`: as LogicalTapeRewindForRead rounds it (a block at least,
    /// whole blocks).
    pub fn read_buffer(mem: i64, inputs: usize, runs: usize, max: usize) -> i64 {
        let outputs = runs.div_ceil(inputs.max(1)).min(max) as i64;
        let b = ((mem - TAPE_BUFFER_OVERHEAD * outputs) / inputs.max(1) as i64).max(0).max(BLCKSZ);
        b - b % BLCKSZ
    }

    /// A tuple counted `tuplen` bytes arrives (puttuple_common): true when it and the
    /// tuples before it since the last run are dumped as a run now (dumptuples).
    #[inline(always)]
    pub fn put(&mut self, tuplen: i64) -> bool {
        self.avail -= tuplen;
        self.tuple_mem += tuplen;
        if self.tapes.is_none() && self.count + 1 >= self.memtupsize {
            self.grow_memtuples();
        }
        self.count += 1;
        if self.count < self.memtupsize && self.avail >= 0 {
            return false;
        }
        self.dump_run();
        true
    }

    /// `put` of a bounded sort's tuple (tuplesort_set_bound(`bound`): a LIMIT above) while
    /// every tuple so far is in memory (TSS_INITIAL). None: the sort makes its bounded heap
    /// of the tuples so far, this one with them (make_bounded_heap: more than twice the
    /// bound came, or more than the bound and memory ran out); nothing is asked of this
    /// count after it. Else `put`'s answer: once it is true the tuples go to tape, where
    /// the bound is not looked at again.
    pub fn put_bounded(&mut self, tuplen: i64, bound: usize) -> Option<bool> {
        self.avail -= tuplen;
        self.tuple_mem += tuplen;
        if self.tapes.is_none() && self.count + 1 >= self.memtupsize {
            self.grow_memtuples();
        }
        self.count += 1;
        if self.tapes.is_none() && (self.count > bound.saturating_mul(2) || (self.count > bound && self.avail < 0)) {
            return None;
        }
        if self.count < self.memtupsize && self.avail >= 0 {
            return Some(false);
        }
        self.dump_run();
        Some(true)
    }

    /// The memtuples array's bytes as counted now.
    pub fn array(&self) -> i64 {
        array_space(self.memtupsize)
    }

    /// dumptuples (after inittapes at the first): the tuples counted since the last run go.
    fn dump_run(&mut self) {
        if self.tapes.is_none() {
            // inittapes: the tapes' buffers, when they fit.
            let n = merge_order(self.allowed);
            let space = n as i64 * TAPE_BUFFER_OVERHEAD;
            if space + array_space(self.memtupsize) < self.allowed {
                self.avail -= space;
            }
            self.tapes = Some(n);
        }
        self.avail += self.tuple_mem;
        self.tuple_mem = 0;
        self.count = 0;
    }

    /// grow_memtuples.
    fn grow_memtuples(&mut self) {
        if !self.grow {
            return;
        }
        let size = self.memtupsize;
        let used = self.allowed - self.avail;
        let new = if used <= self.avail {
            size * 2
        } else {
            self.grow = false;
            let ratio = self.allowed as f64 / used as f64;
            (size as f64 * ratio) as usize
        };
        if new <= size || self.avail < (new - size) as i64 * SORT_TUPLE {
            self.grow = false;
            return;
        }
        self.avail += array_space(size) - array_space(new);
        self.memtupsize = new;
    }
}

/// A logical tape set's block numbers as logtape.c hands them out with preallocation (a
/// hash aggregation's): each tape takes block numbers in runs of 8 doubling to 128, the
/// lowest free ones first; a block read back is freed at once; the file is as big as its
/// highest block written (LogicalTapeSetBlocks, what "Disk Usage" shows).
#[derive(Debug, Default)]
pub struct TapeSet {
    allocated: i64,
    free: std::collections::BinaryHeap<std::cmp::Reverse<i64>>,
    /// nBlocksWritten.
    pub written: i64,
}

/// One tape of a `TapeSet`.
#[derive(Debug, Default)]
pub struct Tape {
    /// The preallocated block numbers, the next one last, and the list's size.
    prealloc: Vec<i64>,
    size: usize,
    /// The block being filled and its bytes.
    cur: Option<i64>,
    used: i64,
    /// Its blocks, in order, and how many have been read (and freed).
    blocks: Vec<i64>,
    read: usize,
    consumed: i64,
}

impl TapeSet {
    fn free_block(&mut self) -> i64 {
        match self.free.pop() {
            Some(std::cmp::Reverse(b)) => b,
            None => {
                self.allocated += 1;
                self.allocated - 1
            }
        }
    }

    fn next_block(&mut self, t: &mut Tape) -> i64 {
        if t.prealloc.is_empty() {
            t.size = if t.size == 0 { 8 } else { (t.size * 2).min(128) };
            let mut v: Vec<i64> = (0..t.size).map(|_| self.free_block()).collect();
            v.reverse();
            t.prealloc = v;
        }
        t.prealloc.pop().unwrap()
    }

    fn write_block(&mut self, t: &mut Tape, b: i64) {
        self.written = self.written.max(b + 1);
        t.blocks.push(b);
    }

    /// `n` bytes written to tape `t` (LogicalTapeWrite: a full block goes out when more
    /// comes).
    pub fn write(&mut self, t: &mut Tape, n: i64) {
        if t.cur.is_none() {
            t.cur = Some(self.next_block(t));
        }
        t.used += n;
        while t.used > TAPE_BLOCK_DATA {
            let next = self.next_block(t);
            let cur = t.cur.replace(next).unwrap();
            self.write_block(t, cur);
            t.used -= TAPE_BLOCK_DATA;
        }
    }

    /// LogicalTapeRewindForRead: the last block written, the unused preallocated numbers
    /// freed.
    pub fn rewind(&mut self, t: &mut Tape) {
        if let Some(c) = t.cur.take()
            && t.used > 0
        {
            self.write_block(t, c);
        }
        for b in t.prealloc.drain(..) {
            self.free.push(std::cmp::Reverse(b));
        }
        t.size = 0;
    }

    /// `n` bytes read back from tape `t`: each block freed as it is read into the buffer.
    pub fn read(&mut self, t: &mut Tape, n: i64) {
        while t.read < t.blocks.len() && t.consumed + n > t.read as i64 * TAPE_BLOCK_DATA {
            self.free.push(std::cmp::Reverse(t.blocks[t.read]));
            t.read += 1;
        }
        t.consumed += n;
    }
}

/// The memtuples array's chunk space.
fn array_space(n: usize) -> i64 {
    aset_chunk(n as i64 * SORT_TUPLE)
}

/// A tuplestore's memory as tuplestore.c counts it (USEMEM of each tuple's generation
/// chunk and of its pointer array, grow_memtuples), and where it goes to a file: what
/// EXPLAIN ANALYZE's "Storage: Memory / Disk  Maximum Storage" shows (tuplestore_get_stats).
#[derive(Clone, Debug)]
pub struct StoreMem {
    allowed: i64,
    avail: i64,
    memtupsize: usize,
    count: usize,
    grow: bool,
    /// On disk (TSS_WRITEFILE): the file's bytes.
    pub disk: Option<i64>,
    max_space: i64,
    /// It has been on disk (usedDisk: kept past tuplestore_clear).
    used_disk: bool,
    /// A trailing length word per tuple (EXEC_FLAG_BACKWARD).
    backward: bool,
    /// The file as it is on disk (BufFileSize, what tuplestore_updatemax reads): the bytes
    /// written out, and where the BufFile's buffer of bytes not yet written out starts. A
    /// buffer goes out when it is full (a block), or when the store is read at a place
    /// before it (`read_back`).
    phys: i64,
    buf_start: i64,
    /// Its reads are told (`read_back`: a `Tuplestore`'s); else the file's size is every
    /// byte put (a store whose user reads it back whole).
    reads_told: bool,
}

impl StoreMem {
    pub fn new(allowed: i64, backward: bool) -> StoreMem {
        // (Its first array: 2048 pointers, over ALLOCSET_SEPARATE_THRESHOLD.)
        let memtupsize = 2048;
        StoreMem {
            allowed,
            avail: allowed - aset_chunk(memtupsize as i64 * 8),
            memtupsize,
            count: 0,
            grow: true,
            disk: None,
            max_space: 0,
            used_disk: false,
            backward,
            phys: 0,
            buf_start: 0,
            reads_told: false,
        }
    }

    /// A store whose reads `read_back` is told of.
    pub fn reads_told(mut self) -> StoreMem {
        self.reads_told = true;
        self
    }

    /// The file grew to `d` bytes: full buffers written out.
    fn written(&mut self, d: i64) {
        if d - self.buf_start >= BLCKSZ {
            self.buf_start += (d - self.buf_start) / BLCKSZ * BLCKSZ;
            self.phys = self.buf_start;
        }
    }

    /// The store is read at byte `off` of its file (tuplestore_gettuple's BufFileSeek): a
    /// place before the buffer being written flushes it, the writes after it start a new one.
    /// (A place inside the buffer is read from it, nothing written out.)
    #[inline]
    pub fn read_back(&mut self, off: i64) {
        if let Some(d) = self.disk
            && d > self.phys
            && off < self.buf_start
        {
            self.phys = d;
            self.buf_start = d;
        }
    }

    /// A tuple of t_len `tlen` is stored (tuplestore_puttuple): true when this one moved
    /// the store to its file.
    pub fn put(&mut self, tlen: i64) -> bool {
        if let Some(d) = &mut self.disk {
            *d += tlen - MINIMAL_TUPLE_DATA_OFFSET + 4 + if self.backward { 4 } else { 0 };
            let d = *d;
            self.written(d);
            return false;
        }
        // (A generation context's chunk: MAXALIGNed with its header.)
        self.avail -= maxalign(tlen) + CHUNK_HDR;
        if self.count + 1 >= self.memtupsize {
            self.grow_memtuples();
        }
        self.count += 1;
        if self.count < self.memtupsize && self.avail >= 0 {
            return false;
        }
        self.max_space = self.max_space.max(self.allowed - self.avail);
        self.disk = Some(0);
        true
    }

    /// The tuples held so far go to the file (dumptuples): their t_lens.
    pub fn dumped(&mut self, tlen: i64) {
        if let Some(d) = &mut self.disk {
            *d += tlen - MINIMAL_TUPLE_DATA_OFFSET + 4 + if self.backward { 4 } else { 0 };
            let d = *d;
            self.written(d);
        }
    }

    fn grow_memtuples(&mut self) {
        if !self.grow {
            return;
        }
        let size = self.memtupsize;
        let used = self.allowed - self.avail;
        let new = if used <= self.avail {
            size * 2
        } else {
            self.grow = false;
            (size as f64 * (self.allowed as f64 / used as f64)) as usize
        };
        if new <= size || self.avail < (new - size) as i64 * 8 {
            return;
        }
        self.avail += aset_chunk(size as i64 * 8) - aset_chunk(new as i64 * 8);
        self.memtupsize = new;
    }

    /// tuplestore_get_stats: (on disk, maximum bytes).
    pub fn stats(&self) -> (bool, i64) {
        let mut s = self.clone();
        s.update_max();
        (s.used_disk, s.max_space)
    }

    /// tuplestore_updatemax: the space in use now joins the maximum.
    fn update_max(&mut self) {
        match self.disk {
            Some(d) => {
                self.max_space = self.max_space.max(if self.reads_told { self.phys } else { d });
                self.used_disk = true;
            }
            None => self.max_space = self.max_space.max(self.allowed - self.avail),
        }
    }

    /// tuplestore_trim's frees: the tuples of t_len `tlens` released (the maximum taken
    /// first), and `compact` of them out of the pointer array (its memmove, when it frees an
    /// eighth of the tuples or more).
    pub fn trim(&mut self, tlens: &[i64], compact: usize) {
        self.update_max();
        for &t in tlens {
            self.avail += maxalign(t) + CHUNK_HDR;
        }
        self.count -= compact;
    }

    /// The tuples in the pointer array (memtupcount).
    pub fn count(&self) -> usize {
        self.count
    }

    /// tuplestore_clear: every tuple gone (the maximum taken first), the file closed, the
    /// pointer array kept at its size.
    pub fn clear(&mut self) {
        self.update_max();
        self.disk = None;
        (self.phys, self.buf_start) = (0, 0);
        self.count = 0;
        self.avail = self.allowed - aset_chunk(self.memtupsize as i64 * 8);
    }
}

/// A WindowAgg's tuplestore (nodeWindowAgg.c): each partition's rows spooled as the window
/// needs them, the rows no read pointer can reach again trimmed after each row
/// (tuplestore_trim), the store cleared between partitions (release_partition). What
/// EXPLAIN ANALYZE's "Storage" shows of it.
#[derive(Clone, Debug)]
pub struct WinStore {
    pub mem: StoreMem,
}

impl WinStore {
    pub fn new(allowed: i64, backward: bool) -> WinStore {
        WinStore { mem: StoreMem::new(allowed, backward) }
    }

    /// One partition of tuples of t_len `tlens`: before the trim after row `r`, `spool(r)`
    /// rows have been read into the store, and the oldest read pointer is at `oldest(r)`
    /// (both clamped to the partition).
    pub fn partition(&mut self, tlens: &[i64], spool: impl Fn(usize) -> usize, oldest: impl Fn(usize) -> usize) {
        let n = tlens.len();
        // (Rows read in, freed, and moved out of the pointer array: absolute positions.)
        let (mut spooled, mut deleted, mut base) = (0usize, 0usize, 0usize);
        for r in 0..n {
            let want = spool(r).clamp(r + 1, n);
            while spooled < want {
                if self.mem.put(tlens[spooled]) {
                    for &t in &tlens[deleted..=spooled] {
                        self.mem.dumped(t);
                    }
                }
                spooled += 1;
            }
            // (A store on disk isn't trimmed. The tuple before the oldest pointer stays: the
            // caller may still hold it.)
            if self.mem.disk.is_some() {
                continue;
            }
            let oldest = oldest(r).min(r + 1).min(spooled);
            let nremove = oldest.saturating_sub(1);
            if nremove <= base {
                continue;
            }
            let freed = &tlens[deleted.max(base)..nremove.max(deleted)];
            let compact = if nremove - base >= (spooled - base) / 8 { nremove - base } else { 0 };
            self.mem.trim(freed, compact);
            deleted = deleted.max(nremove);
            base += compact;
        }
        self.mem.clear();
    }

    /// (on disk, maximum bytes).
    pub fn stats(&self) -> (bool, i64) {
        self.mem.stats()
    }
}

/// Logical tape blocks of tapes holding `bytes` each (their runs back to back): what
/// LogicalTapeSetBlocks counts once runs are built.
pub fn tape_blocks(bytes: &[i64]) -> i64 {
    bytes.iter().map(|b| (b + TAPE_BLOCK_DATA - 1) / TAPE_BLOCK_DATA).sum()
}

/// A memory context's blocks as aset.c / bump.c grow them (MemoryContextMemAllocated): a
/// first block of 8 kB, then blocks from 8 kB doubling up to the context's maximum, a chunk
/// past the chunk limit in a block of its own.
#[derive(Clone, Debug)]
pub struct Blocks {
    pub allocated: i64,
    free: i64,
    next: i64,
    max: i64,
    limit: i64,
    /// The first block's header (the context's and the block's), and a block's.
    first_hdr: i64,
    hdr: i64,
}

impl Blocks {
    pub fn new(max: i64, first_hdr: i64, hdr: i64, limit: i64) -> Blocks {
        Blocks { allocated: 8192, free: 8192 - first_hdr, next: 8192, max, limit, first_hdr, hdr }
    }

    /// A bump.c context (HashAgg table context): no chunk headers.
    pub fn bump(max: i64) -> Blocks {
        let mut limit = max;
        while limit > (max - 32) / 8 {
            limit >>= 1;
        }
        Blocks::new(max, 152, 32, limit)
    }

    /// An aset.c context with blocks up to `max`.
    pub fn aset(max: i64) -> Blocks {
        Blocks::new(max, 264, 40, SEPARATE_THRESHOLD)
    }

    /// A chunk of `size` bytes, rounded as the context rounds them.
    pub fn alloc(&mut self, size: i64) {
        if size > self.limit {
            self.allocated += size + self.hdr + CHUNK_HDR;
            return;
        }
        self.alloc_in_block(size)
    }

    /// `alloc` of a chunk that is not past the context's chunk limit, whatever its size
    /// with its header says (an aset.c chunk of the limit itself).
    pub fn alloc_in_block(&mut self, size: i64) {
        if size > self.free {
            let mut b = self.next;
            self.next = (self.next * 2).min(self.max);
            while b < size + self.hdr {
                b *= 2;
            }
            self.allocated += b;
            self.free = b - self.hdr;
        }
        self.free -= size;
    }

    /// A chunk of `size` bytes taken from the block being filled when it fits there (no
    /// block allocated: `allocated` unchanged); false, nothing taken, otherwise.
    #[inline]
    pub fn take(&mut self, size: i64) -> bool {
        if size > self.free || size > self.limit {
            return false;
        }
        self.free -= size;
        true
    }

    /// MemoryContextReset: the first block kept.
    pub fn reset(&mut self) {
        self.allocated = 8192;
        self.free = 8192 - self.first_hdr;
        self.next = 8192;
    }
}

/// A varlena datum's bytes as an aggregate's transition function is handed it and
/// datumCopy copies it: with the short header it has in a tuple (`packed`: a column of the
/// input) when it fits one, with a 4-byte header as an expression made it; a fixed-length
/// value's bytes.
pub fn datum_len(v: &Value, ty: &DataType, packed: bool, ctx: &super::ExecCtx) -> i64 {
    let n = data_len(std::iter::once((v, ty)), ctx);
    if !packed && ty.typlen() == -1 && n <= 127 { n + 3 } else { n }
}

/// What BuildTupleHashTable allocates in a HashAggregate's meta context before the bucket
/// array's block, as aset.c chunks: the table and its simplehash, the copied descriptor
/// (`natts` columns) and its slot, the hash and the equality expression of `ncols` keys
/// (an ExprState, its steps in arrays of 16 doubling, a call's frame a key), and the
/// table's ExprContext.
pub fn table_structs(natts: usize, ncols: usize) -> i64 {
    let (natts, ncols) = (natts.max(1) as i64, ncols as i64);
    let steps = |n: i64| {
        let (mut alloc, mut total) = (16, 0);
        loop {
            total += aset_chunk(64 * alloc);
            if n <= alloc {
                return total;
            }
            alloc *= 2;
        }
    };
    let desc = aset_chunk(24 + 120 * natts);
    let slot = aset_chunk(112 + 8 * natts + maxalign(natts));
    let hash = 136 + steps(2 * ncols + 2) + 72 * ncols;
    let eq = 136 + steps(3 * ncols + 3) + 72 * ncols + 72;
    136 + 72 + desc + slot + hash + eq + 264
}

/// A HashAggregate's memory as nodeAgg counts it (hash_agg_check_limits): the meta context
/// (the hash table's structures and bucket array, and the table's expression context, a
/// child with a first block of its own), the table context (each group's MinimalTuple with
/// its per-group states) and the per-tuple context (by-reference transition values).
#[derive(Clone, Debug)]
pub struct HashAggMem {
    pub meta: i64,
    /// The meta context's blocks (`table`): its own, with the table's structures and the
    /// bucket arrays up to aset.c's chunk limit (one the table grew out of stays, on a free
    /// list); the array's own block past the limit; the slots last counted.
    own: Blocks,
    big: i64,
    slots: u64,
    pub entries: Blocks,
    pub tvals: Blocks,
    /// MAXALIGN(numtrans * sizeof(AggStatePerGroupData)), and the chunks a group's
    /// by-reference transition states take (`agg_state_chunks`; none: by value).
    pub additional: i64,
    pub trans_chunks: Vec<i64>,
    pub ngroups: u64,
    pub mem_limit: i64,
    pub ngroups_limit: u64,
    /// hash_mem_peak.
    pub peak: i64,
    /// The transition values' context: its chunk limit, and its freed chunks by size (8
    /// bytes doubling), which the next value of that size takes (`swap`).
    tval_limit: i64,
    tfree: [u32; 11],
}

/// CreateStandaloneExprContext's per-tuple context under the meta context.
const TABLE_EXPR_CONTEXT: i64 = 8192;

impl HashAggMem {
    pub fn new(work_mem: i64, num_trans: usize, trans_chunks: Vec<i64>) -> HashAggMem {
        // (The table context's blocks: work_mem / 16 rounded down to a power of two,
        // between 8 kB and 8 MB.)
        let w = (work_mem / 16).max(1) as u64;
        let max = (1u64 << (63 - w.leading_zeros())) as i64;
        let max = max.clamp(8192, 8 << 20);
        // (aset.c's allocChunkLimit: a chunk with its header at most a quarter of a block.)
        let mut tval_limit = SEPARATE_THRESHOLD;
        while tval_limit + CHUNK_HDR > (max - 40) / 4 {
            tval_limit >>= 1;
        }
        let mut own = Blocks::aset(8 << 20);
        own.alloc(table_structs(1, 1));
        HashAggMem {
            meta: own.allocated + TABLE_EXPR_CONTEXT,
            own,
            big: 0,
            slots: 0,
            tval_limit,
            tfree: [0; 11],
            entries: Blocks::bump(max),
            tvals: Blocks::aset(max),
            additional: maxalign(16 * num_trans as i64),
            trans_chunks,
            ngroups: 0,
            mem_limit: i64::MAX,
            ngroups_limit: u64::MAX,
            peak: 0,
        }
    }

    /// The table is over an input of `natts` columns, grouped by `ncols` of them (before its
    /// first `table`).
    pub fn shape(&mut self, natts: usize, ncols: usize) {
        self.own = Blocks::aset(8 << 20);
        self.own.alloc(table_structs(natts, ncols));
        self.meta = self.own.allocated + TABLE_EXPR_CONTEXT;
    }

    /// The hash table's bucket array holds `slots` entries (SH_CREATE / SH_GROW): a chunk of
    /// the meta context's blocks up to aset.c's chunk limit, a block of its own past it (the
    /// one it replaces freed).
    #[inline]
    pub fn table(&mut self, slots: u64) {
        if slots != self.slots {
            self.array(slots);
        }
    }

    #[inline(never)]
    fn array(&mut self, slots: u64) {
        self.slots = slots;
        let arr = slots as i64 * 16;
        if arr > SEPARATE_THRESHOLD {
            self.big = arr + 48;
        } else {
            self.own.alloc_in_block(aset_chunk(arr));
        }
        self.meta = self.own.allocated + TABLE_EXPR_CONTEXT + self.big;
    }

    /// A by-reference transition value of `new` bytes takes the place of one of `old` bytes
    /// (none: the group's first), as ExecAggCopyTransValue does it: the new value copied
    /// into the context, then the old one freed. A freed chunk goes to its size's free
    /// list; a value past the chunk limit has a block of its own.
    pub fn swap(&mut self, old: Option<i64>, new: i64) {
        let class = |size: i64| (64 - ((size.max(8) - 1) as u64 >> 3).leading_zeros()) as usize;
        if new > self.tval_limit {
            self.tvals.allocated += maxalign(new) + 40 + CHUNK_HDR;
        } else if self.tfree[class(new)] > 0 {
            self.tfree[class(new)] -= 1;
        } else {
            let chunk = (8 << class(new)) + CHUNK_HDR;
            if chunk <= self.tvals.free {
                self.tvals.free -= chunk;
            } else {
                // (The rest of the block being filled goes to the free lists, AllocSetAlloc.)
                let mut rest = self.tvals.free;
                while rest >= 8 + CHUNK_HDR {
                    let c = (60 - ((rest - CHUNK_HDR) as u64).leading_zeros()) as usize;
                    self.tfree[c.min(10)] += 1;
                    rest -= (8 << c.min(10)) + CHUNK_HDR;
                }
                self.tvals.free = 0;
                self.tvals.alloc_in_block(chunk);
            }
        }
        match old {
            Some(o) if o > self.tval_limit => self.tvals.allocated -= maxalign(o) + 40 + CHUNK_HDR,
            Some(o) => self.tfree[class(o)] += 1,
            None => {}
        }
    }

    pub fn total(&self) -> i64 {
        self.meta + self.entries.allocated + self.tvals.allocated
    }

    /// A new group of a `tuple_len`-byte key tuple: whether the node goes into spill mode
    /// now (hash_agg_check_limits, after the group is counted).
    pub fn new_group(&mut self, tuple_len: i64) -> bool {
        self.entries.alloc(maxalign(tuple_len + self.additional));
        for &c in &self.trans_chunks {
            self.tvals.alloc(c);
        }
        self.ngroups += 1;
        self.total() > self.mem_limit || self.ngroups > self.ngroups_limit
    }

    /// hash_agg_update_metrics with `buffers` bytes of tape buffers: the peak, and the
    /// entry size the next limits use.
    pub fn update(&mut self, buffers: i64) -> Option<f64> {
        self.peak = self.peak.max(self.total() + buffers);
        (self.ngroups > 0).then(|| 16.0 + self.tvals.allocated as f64 / self.ngroups as f64)
    }

    /// The table emptied for the next batch (its bucket array kept).
    pub fn reset(&mut self) {
        self.entries.reset();
        self.tvals.reset();
        self.tfree = [0; 11];
        self.ngroups = 0;
    }
}

#[cfg(test)]
mod sort_mem_tests {
    use super::*;

    /// Two sessions that hold much together: the second is told so past its eighth, until the first is done.
    #[test]
    fn what_sessions_hold_is_counted_together() {
        let (limit, together) = (1 << 40, 3 << 39);
        let (mut a, mut b) = (Held::of(limit, together), Held::of(limit, together));
        assert!(!a.now(limit) && a.add(1) && !a.now(limit));
        assert!(!b.now(limit / 8) && b.now(limit * 3 / 4));
        drop(a);
        assert!(!b.now(limit * 3 / 4) && b.now(limit + 1));
    }

    /// Only a value somebody set lifts what a rewrite may hold, not maintenance_work_mem's own 64 MB on a server too small for it.
    #[test]
    fn only_a_setting_given_lifts_a_rewrites_limit() {
        let mut s = crate::session::settings::Settings::new();
        let limit = |s: &crate::session::settings::Settings, mb: u64| rewrite_limit(s.given("maintenance_work_mem"), mb << 20) >> 20;
        assert_eq!([256, 1024, 2048, 65536].map(|mb| limit(&s, mb)), [32, 128, 256, 256]);
        s.set("maintenance_work_mem", Some("64MB"), false, false).unwrap();
        assert_eq!([256, 1024].map(|mb| limit(&s, mb)), [64, 128]);
        s.set("maintenance_work_mem", Some("1GB"), false, false).unwrap();
        assert_eq!([256, 65536].map(|mb| limit(&s, mb)), [1024, 1024]);
        s.set("maintenance_work_mem", None, false, false).unwrap();
        assert_eq!(limit(&s, 256), 32);
    }

    /// A bounded sort's first tuples at work_mem = 64 kB, as PostgreSQL 18.6 takes them
    /// (the golden a362_bounded_sort has its EXPLAIN ANALYZE lines). Tuples of two integers
    /// (a 40-byte chunk): 1,024 fill the memory, so a bound under that makes the heap (by
    /// the count at twice the bound and one, else as memory runs out) and a bound from
    /// there goes to tape. Datums passed by value (nothing counted): the array doubles to
    /// 2,048 slots, grows once more to 2,730 and is full, so the heap is made for bounds
    /// up to 1,364 and the sort goes to tape from 1,365.
    #[test]
    fn a_bounded_sorts_first_tuples() {
        let run = |chunk: i64, bound: usize| {
            let mut m = SortMem::new(64 * 1024);
            let mut n = 0;
            loop {
                n += 1;
                match m.put_bounded(chunk, bound) {
                    Some(false) => {}
                    Some(true) => return (n, false, m.array()),
                    None => return (n, true, m.array()),
                }
            }
        };
        assert_eq!(run(40, 400), (801, true, 24584));
        assert_eq!(run(40, 511), (1023, true, 24584));
        assert_eq!(run(40, 512), (1024, true, 24584));
        assert_eq!(run(40, 1023), (1024, true, 24584));
        assert_eq!(run(40, 1024).0, 1024);
        assert!(!run(40, 1024).1 && !run(40, 2012).1);
        assert_eq!(run(0, 1023), (2047, true, 49160));
        assert_eq!(run(0, 1024), (2049, true, 65528));
        assert_eq!(run(0, 1364), (2729, true, 65528));
        assert_eq!(run(0, 1365), (2730, false, 65528));
        // An unbounded sort's count is the same one until the heap or the tape.
        let (mut a, mut b) = (SortMem::new(64 * 1024), SortMem::new(64 * 1024));
        for _ in 0..5000 {
            assert_eq!(Some(a.put(40)), b.put_bounded(40, usize::MAX));
        }
    }

    #[test]
    fn large_bound_never_makes_a_heap() {
        for allowed in [64 << 10, 256 << 10, 4 << 20] {
            let bound = (allowed / SORT_TUPLE) as usize;
            assert!(bound_cannot_fit(allowed, bound));
            for chunk in [0, 40, 1040] {
                let (mut a, mut b) = (SortMem::new(allowed), SortMem::new(allowed));
                for _ in 0..bound {
                    let tape = a.put(chunk);
                    assert_eq!(b.put_bounded(chunk, bound), Some(tape));
                    if tape {
                        break;
                    }
                }
                assert!(a.tapes.is_some());
            }
        }
    }

    /// `bounded_heap_sure`: where it holds, tuples of that size and smaller reach the heap
    /// at twice the bound and one, never the tape.
    #[test]
    fn a_sure_heap_is_made() {
        let mut sure = 0;
        for allowed in [64 << 10, 256 << 10, 4 << 20, 64 << 20] {
            for bound in [1usize, 7, 100, 511, 512, 1000, 5000, 40_000, 300_000] {
                for len in [24i64, 32, 100, 700, 9000] {
                    if !bounded_heap_sure(allowed, bound, len) {
                        continue;
                    }
                    sure += 1;
                    for chunk in [aset_chunk(len), aset_chunk(len / 2), 0] {
                        let mut m = SortMem::new(allowed);
                        for n in 1..=2 * bound + 1 {
                            let put = m.put_bounded(chunk, bound);
                            assert_eq!(put, if n == 2 * bound + 1 { None } else { Some(false) }, "{allowed} {bound} {len} at {n}");
                        }
                    }
                }
            }
        }
        assert!(sure > 40, "{sure}");
        assert!(bounded_heap_sure(4 << 20, 10, 64) && !bounded_heap_sure(64 << 10, 1024, 24) && !bounded_heap_sure(4 << 20, usize::MAX, 24));
    }
}
