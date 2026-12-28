//! A set operation's sorted forms over values that can be equal and still differ (`1.0` and
//! `1.00`, a bpchar's trailing spaces, strings a nondeterministic collation finds equal): which
//! of a group's rows comes out is then the first in the order PostgreSQL's plan reads them in,
//! so the rows are put in that order before the groups are made.
//!
//! - A UNION as a Unique over one Sort of its arms' Append: every row through that Sort
//!   (`nodes::sort_all`: Postgres's quicksort within work_mem), the first of each run of equal
//!   rows kept.
//! - A UNION as a Unique over a Merge Append: each arm through such a Sort on its own,
//!   the arms merged by a binary heap of their next rows, the first of each run kept. The
//!   heap's rule shows in what is kept: an arm whose next row ties with another's stays at
//!   the root (`SELECT n ... UNION SELECT n ...` over 1.0, 2.00, 3 and 1.00, 2.0, 1.000 keeps
//!   1.0 and 2.0; with the arms the other way round, 1.00 and 2.00).
//! - A sorted INTERSECT or EXCEPT (a SetOp over two Sorts): the input read first sorted so,
//!   each of its groups' first row given out as many times as the operation keeps the group.
//!
//! Where equal values are identical none of this can be seen, and `SetOpNode` makes the same
//! rows by hashing them and sorting what is left (`Order::sorted`). So it is, too, for a UNION
//! whose values could differ but don't: when no group holds two rows that differ (`read`: the
//! numerics of a value all have one scale, the usual data), whichever row a sort would leave
//! first is the same row, and the groups' rows are sorted, not every row. Until a group does,
//! a row is kept as its group's number, so such a UNION holds its groups, as the hashed form.

use super::agg::{KeyNorm, group_key};
use super::nodes::compare_values;
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::{Plan, SortKey};
use std::sync::Arc;
use crate::types::{DataType, RowType, Value};
use std::cmp::Ordering;

/// Anonymous records have one SQL type but each ROW constructor has its own field
/// types. A set operation may compare two of those descriptors only once it has
/// reached that key of two actual rows. Only infer a descriptor through a set
/// operation if all its possible sources have the same field types.
pub(super) struct RecordKeys {
    types: Vec<Vec<Option<Arc<RowType>>>>,
}

impl RecordKeys {
    pub(super) fn new<'a>(types: &[DataType], arms: impl Iterator<Item = &'a Plan>) -> Option<Self> {
        if !types.iter().any(|t| matches!(t, DataType::Row(rt) if rt.oid == 0)) {
            return None;
        }
        let inputs: Vec<Vec<_>> = arms
            .map(|arm| (0..types.len()).map(|i| fixed_record(arm, i)).collect())
            .collect();
        let differs = (0..types.len()).any(|i| {
            let mut rows = inputs.iter().filter_map(|cols| cols[i].as_ref());
            rows.next().is_some_and(|first| rows.any(|r| different(first, r)))
        });
        differs.then_some(Self { types: inputs })
    }

    /// The last value of a tagged row is its arm number, private to this sort.
    pub(super) fn tagged(&self, a: &Row, b: &Row, keys: &[SortKey], ctx: &ExecCtx) -> Result<Ordering> {
        let arm = |row: &Row| match row.last() {
            Some(Value::Int8(i)) => *i as usize,
            _ => unreachable!("a tagged sort row"),
        };
        self.compare(keys.iter(), (arm(a), a), (arm(b), b), true, ctx)
    }

    pub(super) fn compare<'a>(
        &self,
        keys: impl Iterator<Item = &'a SortKey>,
        (i, a): (usize, &Row),
        (j, b): (usize, &Row),
        ordering: bool,
        ctx: &ExecCtx,
    ) -> Result<Ordering> {
        for k in keys {
            let Expr::Col(c, _) = k.expr else { unreachable!("set operation column") };
            if let (Some(l), Some(r)) = (&self.types[i][c], &self.types[j][c]) {
                let coll = k.using.as_ref().and_then(|op| op.coll.as_deref());
                crate::sql::func::ops::check_record_columns((l, r), (&a[c], &b[c]), ctx, coll, ordering, true)?;
            }
            let o = compare_values(&a[c], &b[c], k, ctx)?;
            if o != Ordering::Equal {
                return Ok(o);
            }
        }
        Ok(Ordering::Equal)
    }
}

/// record_cmp uses type OIDs, ignoring field names and typmods.
fn different(a: &RowType, b: &RowType) -> bool {
    a.colls != b.colls || a.domains != b.domains || a.fields.len() != b.fields.len()
        || a.fields.iter().zip(&b.fields).any(|((_, l), (_, r))| {
            l.oid() != r.oid() || matches!((l, r), (DataType::Row(x), DataType::Row(y)) if different(x, y))
        })
}

fn fixed_record(plan: &Plan, col: usize) -> Option<Arc<RowType>> {
    fn constructor(e: &Expr) -> Option<Arc<RowType>> {
        match e {
            Expr::Row(items, DataType::Row(rt)) if rt.oid == 0 => {
                for item in items {
                    if matches!(item.ty(), DataType::Row(r) if r.oid == 0) {
                        constructor(item)?;
                    }
                }
                Some(rt.clone())
            }
            Expr::Const(Value::Record(_), DataType::Row(rt)) if rt.oid == 0 => Some(rt.clone()),
            _ => None,
        }
    }
    match plan {
        Plan::Project { exprs, input } => match exprs.get(col)? {
            Expr::Col(i, _) => fixed_record(input, *i),
            e => constructor(e),
        },
        Plan::Values { rows, .. } => common_record(rows.iter().map(|row| constructor(row.get(col)?))),
        Plan::Append { inputs, .. } => common_record(inputs.iter().map(|p| fixed_record(p, col))),
        Plan::SetOp { left, right, .. } => common_record([left, right].into_iter().map(|p| fixed_record(p, col))),
        Plan::Filter { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. }
        | Plan::Barrier { input, .. } | Plan::Distinct { input, .. } => fixed_record(input, col),
        _ => None,
    }
}

fn common_record(mut inputs: impl Iterator<Item = Option<Arc<RowType>>>) -> Option<Arc<RowType>> {
    let first = inputs.next()??;
    for input in inputs {
        if different(&first, input?.as_ref()) {
            return None;
        }
    }
    Some(first)
}

/// The order of the Sorts PostgreSQL's plan has below a Unique or a SetOp: the set
/// operation's columns `cols`, ascending, each under its collation where that doesn't sort by
/// bytes and by its own type's comparison (`types`: the columns' types).
pub(super) struct Order {
    keys: Vec<(usize, SortKey)>,
    types: Vec<DataType>,
}

/// EXPLAIN ANALYZE's keys for a UNION's sorted form: `at` the Sort over its arms' Append, or
/// the Merge Append over them (the rows it reads); `arms` each arm's own Sort under a Merge
/// Append (its tuplesort's figures: the Sort is shown with its input's key).
pub(super) struct Counted {
    pub(super) at: usize,
    pub(super) arms: Vec<usize>,
    /// The arms the plan reads in order already, no Sort over them (`SetOpOrder::presorted`):
    /// no Sort's figures are theirs.
    pub(super) presorted: Vec<bool>,
}

impl Order {
    pub(super) fn new(cols: &[usize], types: &[DataType], plan: &Plan, ctx: &ExecCtx) -> Order {
        let keys = cols
            .iter()
            .map(|&c| {
                let expr = Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown));
                (c, SortKey { using: super::agg::output_lt(plan, c, &expr.ty(), ctx), expr, desc: false, nulls_first: false })
            })
            .collect();
        Order { keys, types: types.to_vec() }
    }

    pub(super) fn keys(&self) -> Vec<SortKey> {
        self.keys.iter().map(|k| k.1.clone()).collect()
    }

    fn cmp(&self, a: &Row, b: &Row, ctx: &ExecCtx) -> Result<Ordering> {
        for (c, key) in &self.keys {
            // (Two integers or two dates under the type's own order: compared here, not
            // through the key's general comparison, which a merge would call for every row.)
            let o = match (&a[*c], &b[*c]) {
                (Value::Int4(x), Value::Int4(y)) | (Value::Date(x), Value::Date(y)) if key.using.is_none() => x.cmp(y),
                (Value::Int8(x), Value::Int8(y)) if key.using.is_none() => x.cmp(y),
                (x, y) => compare_values(x, y, key, ctx)?,
            };
            if o != Ordering::Equal {
                return Ok(o);
            }
        }
        Ok(Ordering::Equal)
    }

    /// `rows` as PostgreSQL's Sort leaves them (`sort_all`: within work_mem its quicksort,
    /// rows with equal keys in that sort's order; past it, runs on disk); `counted`: EXPLAIN
    /// ANALYZE's key for the sort's figures.
    pub(super) fn sorted(&self, rows: Vec<Row>, counted: Option<usize>, ctx: &ExecCtx) -> Result<Vec<Row>> {
        // (Rows of another width than the types say, or of a type not known: the quicksort
        // itself, uncounted.)
        if rows.first().is_some_and(|r| r.len() != self.types.len()) || self.types.contains(&DataType::Unknown) {
            let mut rows = rows;
            let mut f = |a: &Row, b: &Row| self.cmp(a, b, ctx);
            let mut cmp = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut rows, &mut cmp);
            return match cmp.err {
                Some(e) => Err(e),
                None => Ok(rows),
            };
        }
        let keys: Vec<SortKey> = self.keys.iter().map(|k| k.1.clone()).collect();
        let n = rows.len();
        let input = Box::new(super::nodes::VecNode::new(rows));
        let mut node = super::nodes::sort_all(input, &keys, self.types.clone(), None, counted, ctx)?;
        let mut out = Vec::with_capacity(n);
        while let Some(r) = node.next(ctx)? {
            out.push(r);
        }
        Ok(out)
    }
}

/// A non-ALL UNION's rows in its sorted form: `arms`' rows (each arm's as it returns them)
/// sorted whole, or (`merged`) each arm sorted and the arms merged; the first row of each run
/// of equal rows (`norms`: how the columns' values are equal), given out as they are read off
/// the Sorts.
pub(super) fn union(
    arms: &[Arc<Plan>],
    merged: bool,
    order: Order,
    norms: Vec<Option<KeyNorm>>,
    counted: Option<&Counted>,
    ctx: &ExecCtx,
) -> Result<Box<dyn super::nodes::HashedRows>> {
    if let Some(records) = RecordKeys::new(&order.types, arms.iter().map(AsRef::as_ref)) {
        let records = Arc::new(records);
        let mut sorts = Sorts::new(&order, merged, arms.len(), counted);
        if !merged {
            // One Sort above Append. Keep the arm number through its runs and
            // merge passes, without counting it as a column of the SQL tuple.
            let keys: Vec<_> = order.keys.iter().map(|(_, k)| k.clone()).collect();
            let mut sort = super::extsort::ExtSort::new(&keys, order.types.clone(), None, None, false, ctx);
            sort.record_inputs(records.clone());
            sorts.slots[0] = Slot::Sort(Box::new(sort));
        }
        for (arm, plan) in arms.iter().enumerate() {
            super::for_rows(plan, ctx, |node| {
                while let Some(mut row) = node.next(ctx)? {
                    if !merged {
                        row.push(Value::Int8(arm as i64));
                    }
                    sorts.put(arm, row, ctx)?;
                }
                Ok(())
            })?;
        }
        return Ok(Box::new(RecordUnion {
            streams: sorts.finish(ctx)?,
            merge: merged.then(|| Merge::new(arms.len())),
            records,
            order,
            prev: None,
        }));
    }
    // (No group with rows that differ: the groups' rows in the columns' order are the form's
    // output. Under EXPLAIN ANALYZE the form itself runs: its Sorts' figures are theirs.)
    let streams = match read(arms, &norms, Sorts::new(&order, merged && arms.len() > 1, arms.len(), counted), ctx)? {
        Read::Groups(groups) => {
            let mut groups = groups.into_iter();
            return Ok(Box::new(sorted(order, &mut || Ok(groups.next()), ctx)?));
        }
        Read::Sorted(streams) => streams,
    };
    Ok(Box::new(Rows::new(streams, order, norms, true)))
}

/// Keep each input's descriptor with its stream, including when its sort spills.
/// The merge compares keys in sort order. Unique then tests the next row against
/// the last one emitted, checking the least significant key first.
struct RecordUnion {
    streams: Vec<super::extsort::Sorted>,
    merge: Option<Merge<(usize, Row)>>,
    records: Arc<RecordKeys>,
    order: Order,
    prev: Option<(usize, Row)>,
}

impl super::nodes::HashedRows for RecordUnion {
    fn next_row(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let keys = || self.order.keys.iter().map(|(_, k)| k);
        loop {
            let (i, row) = match &mut self.merge {
                Some(merge) => {
                    // The heap asks if the child precedes the parent. PostgreSQL
                    // compares the parent against the child, visible in the error.
                    let next = merge.next(
                        &mut |i| Ok(self.streams[i].next(ctx)?.map(|row| (i, row))),
                        &mut |(j, b), (i, a)| self.records.compare(keys(), (*i, a), (*j, b), true, ctx).map(Ordering::reverse),
                    )?;
                    let Some(pair) = next else { return Ok(None) };
                    pair
                }
                None => {
                    let Some(mut row) = self.streams[0].next(ctx)? else { return Ok(None) };
                    let Some(Value::Int8(i)) = row.pop() else { unreachable!("a tagged sort row") };
                    (i as usize, row)
                }
            };
            ctx.check()?;
            if let Some((j, prev)) = &self.prev
                && self.records.compare(keys().rev(), (i, &row), (*j, prev), false, ctx)? == Ordering::Equal
            {
                continue;
            }
            self.prev = Some((i, row.clone()));
            return Ok(Some(row));
        }
    }
}

/// A UNION whose arms all come in the form's order (an index's: `SetOpOrder::presorted`), where
/// rows that are equal are the same row: the arms merged as they are read. Nothing is hashed,
/// sorted or held: a row costs its scan and a test against the row last given out. (Hashed
/// and sorted like any other, such a UNION paid for its index scans and got nothing for their
/// order.)
pub(super) fn union_merged(arms: &[Arc<Plan>], order: Order, ctx: &ExecCtx) -> Result<MergedUnion> {
    let inputs = arms.iter().map(|a| super::nodes::open(a, ctx)).collect::<Result<Vec<_>>>()?;
    super::nodes::UNIONS_MERGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(MergedUnion {
        order,
        heads: inputs.iter().map(|_| None).collect(),
        inputs,
        heap: Vec::new(),
        started: false,
        pulled: 0,
        #[cfg(debug_assertions)]
        last: None,
    })
}

/// A UNION's arms, each in the form's order, merged and made unique in one step
/// (`union_merged`): a heap of the arms by their next rows; the least is given out, and
/// every input steps past the rows that are that row again, its own and the others' (equal
/// rows are the same row here, so the row is tested as its values are and any of them may be
/// the one kept). A row costs its input's `next`, one test and its share of the heap's
/// comparisons, made here on the values themselves: through `Rows` (a heap behind two
/// closures, then a Unique's pass that compared every row again) a merged row cost 570
/// instructions, a third of a UNION of two index scans.
pub(super) struct MergedUnion {
    order: Order,
    inputs: Vec<super::BoxNode>,
    /// Each input's next row (None: at its end, or not started).
    heads: Vec<Option<Row>>,
    /// The inputs that have a next row, a heap by those rows.
    heap: Vec<usize>,
    started: bool,
    pulled: u32,
    /// (Debug builds: the last row given out, `next`'s check.)
    #[cfg(debug_assertions)]
    last: Option<Row>,
}

/// Whether two rows are the same in every value (a merged UNION's: equal rows are).
#[inline]
fn same_row(a: &[Value], b: &[Value]) -> bool {
    a.iter().zip(b).all(|(x, y)| match (x, y) {
        (Value::Int4(p), Value::Int4(q)) | (Value::Date(p), Value::Date(q)) => p == q,
        (Value::Int8(p), Value::Int8(q)) => p == q,
        _ => x == y,
    })
}

impl MergedUnion {
    /// Input `i` stepped to its next row that isn't `out` again.
    #[inline]
    fn step(&mut self, i: usize, out: &[Value], ctx: &ExecCtx) -> Result<()> {
        loop {
            let r = self.inputs[i].next(ctx)?;
            // (A long run gives no row out: a cancel is seen here.)
            self.pulled = self.pulled.wrapping_add(1);
            if self.pulled & 4095 == 0 {
                ctx.check()?;
            }
            match r {
                Some(r) if same_row(&r, out) => {}
                r => {
                    self.heads[i] = r;
                    return Ok(());
                }
            }
        }
    }

    /// The input at the heap's root down to its place (its row changed), or out of the heap
    /// (it has none left).
    #[inline]
    fn settle(&mut self, ctx: &ExecCtx) -> Result<()> {
        if self.heads[self.heap[0]].is_none() {
            self.heap.swap_remove(0);
        }
        self.sift(0, ctx)
    }

    /// The input at `i` of the heap down to its place: under the child whose row is first,
    /// while that row is before its own.
    #[inline]
    fn sift(&mut self, mut i: usize, ctx: &ExecCtx) -> Result<()> {
        let (heap, heads, order) = (&mut self.heap, &self.heads, &self.order);
        let before = |a: usize, b: usize| -> Result<bool> {
            match (&heads[a], &heads[b]) {
                (Some(x), Some(y)) => Ok(order.cmp(x, y, ctx)? == Ordering::Less),
                _ => Ok(false),
            }
        };
        loop {
            let left = 2 * i + 1;
            if left >= heap.len() {
                return Ok(());
            }
            let right = left + 1;
            let child = if right < heap.len() && before(heap[right], heap[left])? { right } else { left };
            if !before(heap[child], heap[i])? {
                return Ok(());
            }
            heap.swap(i, child);
            i = child;
        }
    }

    pub(super) fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if !self.started {
            self.started = true;
            for i in 0..self.inputs.len() {
                self.heads[i] = self.inputs[i].next(ctx)?;
            }
            // (The inputs with a row, made a heap from the last parent up.)
            self.heap = (0..self.inputs.len()).filter(|&i| self.heads[i].is_some()).collect();
            for i in (0..self.heap.len() / 2).rev() {
                self.sift(i, ctx)?;
            }
        }
        let Some(&least) = self.heap.first() else { return Ok(None) };
        let Some(out) = self.heads[least].take() else { return Ok(None) };
        self.step(least, &out, ctx)?;
        self.settle(ctx)?;
        // (The other inputs that have this row are at the root now, one after another.)
        while let Some(&i) = self.heap.first()
            && self.heads[i].as_ref().is_some_and(|h| same_row(h, &out))
        {
            self.step(i, &out, ctx)?;
            self.settle(ctx)?;
        }
        // (An input the plan reads in order is in order: the rows given out only go up.)
        #[cfg(debug_assertions)]
        {
            debug_assert!(
                match &self.last {
                    Some(l) => self.order.cmp(l, &out, ctx)? == Ordering::Less,
                    None => true,
                },
                "a UNION's arm read as ordered isn't"
            );
            self.last = Some(out.clone());
        }
        Ok(Some(out))
    }
}

/// Rows no two of which are equal (a UNION's, hashed), in the sorted form's order: through one
/// Sort, as the plan's sorts them.
pub(super) fn sorted(order: Order, next: &mut dyn FnMut() -> Result<Option<Row>>, ctx: &ExecCtx) -> Result<Rows> {
    let mut sorts = Sorts::new(&order, false, 1, None);
    if let Some(first) = next()? {
        sorts.put(0, first, ctx)?;
    }
    // (The first row made the one Sort: the rest go straight into it, not through `Sorts::put`
    // and its slot's test a row.)
    match &mut sorts.slots[0] {
        Slot::Sort(s) => {
            while let Some(r) = next()? {
                s.put(r, None, ctx)?;
            }
        }
        _ => {
            while let Some(r) = next()? {
                sorts.put(0, r, ctx)?;
            }
        }
    }
    let streams = sorts.finish(ctx)?;
    Ok(Rows::new(streams, order, Vec::new(), false))
}

/// A sorted UNION's rows, read off its Sorts as they are asked for.
pub(super) struct Rows {
    streams: Vec<super::extsort::Sorted>,
    merge: Merge<Row>,
    order: Order,
    norms: Vec<Option<KeyNorm>>,
    /// The last row given out, as equality sees it.
    prev: Option<Vec<Value>>,
    /// The Unique's work is to do: the first of each run of equal rows.
    unique: bool,
    /// One stream: its rows are the merge's (no heap of one arm, and a call through it and
    /// its two closures a row).
    single: bool,
    /// Equality needs no norm (`norms` all None): a run's first row is held until a row that
    /// isn't equal to it comes, where a key was made of every row to compare with the last.
    plain: bool,
    held: Option<Row>,
}

impl Rows {
    fn new(streams: Vec<super::extsort::Sorted>, order: Order, norms: Vec<Option<KeyNorm>>, unique: bool) -> Rows {
        let (single, plain) = (streams.len() == 1, norms.iter().all(Option::is_none));
        Rows { merge: Merge::new(streams.len()), streams, order, norms, prev: None, unique, single, plain, held: None }
    }

    /// The next row of the Sorts' merge.
    #[inline]
    fn merged(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let Rows { streams, merge, order, single, .. } = self;
        if *single {
            return streams[0].next(ctx);
        }
        merge.next(&mut |arm| streams[arm].next(ctx), &mut |a, b| order.cmp(a, b, ctx))
    }

    pub(super) fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if !self.unique {
            return self.merged(ctx);
        }
        if self.plain {
            return self.next_plain(ctx);
        }
        loop {
            let Some(r) = self.merged(ctx)? else {
                return Ok(None);
            };
            ctx.check()?;
            let k = group_key(&r, &self.norms);
            if self.prev.as_ref() != Some(&k) {
                self.prev = Some(k);
                return Ok(Some(r));
            }
        }
    }

    /// `next` of a Unique whose rows are equal as their values are (`plain`): the first of
    /// each run, held until the run ends. (The first, as the keyed loop gives it: rows that
    /// are equal may still differ, a float's -0 and 0, and which is kept shows.)
    fn next_plain(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            let Some(r) = self.merged(ctx)? else {
                return Ok(self.held.take());
            };
            ctx.check()?;
            match &self.held {
                Some(h) if *h == r => {}
                Some(_) => return Ok(self.held.replace(r)),
                None => self.held = Some(r),
            }
        }
    }
}

/// The Sorts of a UNION's sorted form, fed a row at a time as the arms are read: one for all
/// the arms' rows, or (`merged`) one an arm, each PostgreSQL's tuplesort as the plan's Sort
/// runs it (`ExtSort`: its quicksort within work_mem, runs on disk past it), so the form holds
/// what those Sorts hold and no row besides.
struct Sorts<'a> {
    order: &'a Order,
    merged: bool,
    counted: Option<&'a Counted>,
    slots: Vec<Slot>,
    rows: u64,
}

enum Slot {
    Empty,
    Sort(Box<super::extsort::ExtSort>),
    /// Rows of another width than the types say, or of a type not known: held, and sorted by
    /// the quicksort itself.
    Rows(Vec<Row>),
}

impl<'a> Sorts<'a> {
    fn new(order: &'a Order, merged: bool, arms: usize, counted: Option<&'a Counted>) -> Sorts<'a> {
        Sorts { order, merged, counted, slots: (0..if merged { arms } else { 1 }).map(|_| Slot::Empty).collect(), rows: 0 }
    }

    fn put(&mut self, arm: usize, r: Row, ctx: &ExecCtx) -> Result<()> {
        self.rows += 1;
        let slot = &mut self.slots[if self.merged { arm } else { 0 }];
        if let Slot::Empty = slot {
            let o = self.order;
            *slot = if r.len() == o.types.len() && !o.types.contains(&DataType::Unknown) {
                let keys: Vec<SortKey> = o.keys.iter().map(|k| k.1.clone()).collect();
                Slot::Sort(Box::new(super::extsort::ExtSort::new(&keys, o.types.clone(), None, None, false, ctx)))
            } else {
                Slot::Rows(Vec::new())
            };
        }
        match slot {
            Slot::Sort(s) => s.put(r, None, ctx),
            Slot::Rows(rows) => {
                rows.push(r);
                Ok(())
            }
            Slot::Empty => unreachable!("made above"),
        }
    }

    /// The Sorts' rows, each in order; EXPLAIN ANALYZE's figures noted (the rows the Sort over
    /// the arms, or their Merge Append, reads; each Sort's method and memory or disk).
    fn finish(self, ctx: &ExecCtx) -> Result<Vec<super::extsort::Sorted>> {
        if let Some(c) = self.counted {
            ctx.count(c.at, |s| {
                s.loops += 1;
                s.rows += self.rows;
            });
        }
        let mut out = Vec::with_capacity(self.slots.len());
        for (i, slot) in self.slots.into_iter().enumerate() {
            out.push(match slot {
                Slot::Empty => super::extsort::Sorted::default(),
                Slot::Rows(rows) => super::extsort::Sorted::Mem(self.order.sorted(rows, None, ctx)?.into_iter()),
                Slot::Sort(s) => {
                    let (rows, method, kb) = s.finish(ctx)?;
                    let key = match (self.counted, self.merged) {
                        (Some(c), true) => c.arms.get(i).copied().filter(|_| !c.presorted.get(i).copied().unwrap_or(false)),
                        (Some(c), false) => Some(c.at),
                        (None, _) => None,
                    };
                    if let Some(key) = key {
                        ctx.count(key, |s| s.sort = Some((method, kb)));
                    }
                    rows
                }
            });
        }
        Ok(out)
    }
}

/// A UNION's arms, read.
enum Read {
    /// No group holds two rows that differ: one row of each group.
    Groups(Vec<Row>),
    /// The form's Sorts, each one's rows in order.
    Sorted(Vec<super::extsort::Sorted>),
}

/// The arms' rows, each arm read as it comes. While no group holds two rows that differ, a row
/// is kept as the number of its group (the group's first row stands for it: the same row in all
/// that can be seen), and that way to the end the groups' first rows are all there is to sort.
/// At the first row that differs from its group's, or when the rows turn out mostly distinct
/// (looked at every 4,096 rows from the 65,536th, `FIRST_LOOK`: sorting them all then costs
/// no more than the table), the rows
/// so far go into the form's Sorts, made again from their groups', and the rest as they come:
/// the form's own order decides which row of a group is kept. Under EXPLAIN ANALYZE
/// (`sorts.counted`) every row goes into the Sorts from the start.
/// What the phase holds is bounded by hash_mem, as nodeAgg's table is, in PostgreSQL's bytes:
/// each group's first row as a hashed SetOp's entry counts it (`group_bytes`, added once,
/// when the group is made) and the rows' numbers (`Numbers`: a byte a row while the groups
/// are few, which is where the phase pays). When the two pass the limit the numbers are
/// written to a temporary file (`Numbers::spill`: appended in order, read back in order, and
/// only if the phase is left), so the groups' rows are all that is held; when those alone
/// pass it the phase is left (the table doesn't spill: the rows so far go into the Sorts,
/// which do, and the rest follow). Agent 361's design and review. A UNION of numerics of 60
/// values held four bytes for every row it read, whatever work_mem said.
fn read(arms: &[Arc<Plan>], norms: &[Option<KeyNorm>], mut sorts: Sorts, ctx: &ExecCtx) -> Result<Read> {
    let plain = norms.iter().all(Option::is_none);
    let limit = super::pghash::hash_mem(ctx) as usize;
    // (The groups' rows' bytes; and that the phase is to be left at the next row: its rows
    // mostly distinct, or the groups' rows alone past the limit. One test a row.)
    let (mut held, mut leave) = (0usize, false);
    let mut groups: super::fasthash::HashMap<Vec<Value>, u32> = Default::default();
    let mut firsts: Vec<Row> = Vec::new();
    let mut numbers = Numbers::new(arms.len());
    let mut numbered = sorts.counted.is_none();
    let mut seen = 0usize;
    for (arm, a) in arms.iter().enumerate() {
        numbers.start_arm(arm);
        super::for_rows(a, ctx, |node| {
            while let Some(r) = node.next(ctx)? {
                if numbered {
                    seen += 1;
                    // (Every 4,096 rows: are they mostly distinct, `mostly_distinct`; and the
                    // numbers' share of hash_mem, written out when the groups and they pass
                    // it. The common row, one of a group already there, does none of this.)
                    if seen.is_multiple_of(4096) {
                        ctx.check()?;
                        if !leave && mostly_distinct(groups.len(), seen) {
                            leave = true;
                            LEFT_AS_DISTINCT.with(|n| n.set(n.get() + 1));
                        } else if !leave && held + numbers.bytes() >= limit {
                            numbers.spill(ctx)?;
                        }
                    }
                    if !leave {
                        // (A row is its own key where equality needs no norm: nothing is copied
                        // for a row of a group already there.)
                        let key = if plain { std::borrow::Cow::Borrowed(&r[..]) } else { std::borrow::Cow::Owned(group_key(&r, norms)) };
                        match groups.get(&key[..]).copied() {
                            Some(g) if r.iter().zip(&firsts[g as usize]).all(|(a, b)| identical(a, b)) => {
                                numbers.push(g);
                                continue;
                            }
                            Some(_) => {}
                            None => {
                                let g = firsts.len() as u32;
                                // (The groups' rows alone past hash_mem: the next row leaves.)
                                held += group_bytes(&r, &sorts.order.types, ctx);
                                if held >= limit {
                                    leave = true;
                                    super::nodes::UNIONS_PAST_HASH_MEM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                }
                                groups.insert(key.into_owned(), g);
                                firsts.push(r);
                                numbers.push(g);
                                continue;
                            }
                        }
                    }
                    numbered = false;
                    groups = Default::default();
                    for before in 0..=arm {
                        numbers.replay(before, &mut |g| sorts.put(before, firsts[g as usize].clone(), ctx))?;
                    }
                    firsts = Vec::new();
                }
                sorts.put(arm, r, ctx)?;
            }
            Ok(())
        })?;
    }
    Ok(if numbered { Read::Groups(firsts) } else { Read::Sorted(sorts.finish(ctx)?) })
}

/// Whether the `seen` rows of a UNION's hash phase, in `groups` groups, are mostly distinct
/// (`read`: sorting them all then costs no more than the table), asked every 4,096 rows: more
/// than half of them, once 65,536 were seen; before that seven in eight. A few thousand
/// values all come once before any comes twice: by half at row 4,096, a UNION of 2,000,000
/// numerics of 3,000 values left its hash phase at once and sorted them all, 19.7 G
/// instructions where one of 60 values took 6.4. Rows that are all distinct still leave at
/// row 4,096 (asked first at row 65,536, a million distinct numerics cost 1.4% to 1.8% more:
/// 1,800 instructions a row of the phase).
fn mostly_distinct(groups: usize, seen: usize) -> bool {
    const HALF_FROM: usize = 1 << 16;
    if seen >= HALF_FROM { groups * 2 > seen } else { groups * 8 > seen * 7 }
}

thread_local! {
    /// UNIONs on this thread whose hash phase was left because their rows were mostly distinct
    /// (`left_as_distinct_here`; tests).
    static LEFT_AS_DISTINCT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many sorted UNIONs this thread ran whose hash phase was left because their rows were
/// mostly distinct (tests: the thread's own, not those of the tests running beside it).
pub(super) fn left_as_distinct_here() -> u64 {
    LEFT_AS_DISTINCT.with(std::cell::Cell::get)
}

/// What a group's first row counts toward hash_mem in `read`: a hashed SetOp's entry for it,
/// PostgreSQL's bytes (the entry and its minimal tuple, `pghash`'s `TUPLE_HASH_ENTRY`); a
/// row that isn't of the form's types (`Slot::Rows`' case), a round figure a value.
fn group_bytes(r: &Row, types: &[DataType], ctx: &ExecCtx) -> usize {
    if r.len() != types.len() || types.contains(&DataType::Unknown) {
        return 16 + 48 * r.len();
    }
    16 + super::workmem::maxalign(super::workmem::minimal_tuple_len(r, types, ctx)) as usize
}

/// The group numbers of the rows a UNION's hash phase read (`read`), an arm's in the order its
/// rows came: as wide as the groups need, a byte while there are at most 256 of them, two up
/// to 65,536, four past that. Kept in chunks of one width; `spill` writes those in memory to
/// a temporary file, and `replay` gives an arm's back, from the file and from memory.
struct Numbers {
    width: usize,
    /// The highest number `width` holds.
    max: u32,
    /// The arm being read, and its numbers being added, of `width`.
    arm: usize,
    cur: Vec<u8>,
    /// Per arm: the chunks before them, in order.
    closed: Vec<Vec<Chunk>>,
    /// The bytes of the chunks in memory.
    closed_mem: usize,
    file: Option<super::spill::TempFile>,
}

/// Numbers of one width: in memory, or the range of `Numbers::file` they were written to.
struct Chunk {
    width: usize,
    bytes: Vec<u8>,
    at: Option<(u64, u64)>,
}

/// UNIONs whose rows' numbers were written to a temporary file (`Numbers::spill`; tests).
pub static NUMBERS_SPILLED: crate::counter::Counter = crate::counter::Counter::new();

impl Numbers {
    fn new(arms: usize) -> Numbers {
        Numbers { width: 1, max: 0xff, arm: 0, cur: Vec::new(), closed: (0..arms).map(|_| Vec::new()).collect(), closed_mem: 0, file: None }
    }

    /// The bytes held in memory.
    fn bytes(&self) -> usize {
        self.closed_mem + self.cur.len()
    }

    /// The numbers pushed from here on are `arm`'s (the arms come one after another).
    fn start_arm(&mut self, arm: usize) {
        self.close();
        self.arm = arm;
    }

    /// A row of the arm being read, of group `g`.
    /// (The row's whole cost here: a compare, and a store of a width known where it is made.
    /// With the arm's buffer found by its index and a count kept a row, a UNION of 60 values
    /// read 20 instructions a row more, +0.8%.)
    #[inline]
    fn push(&mut self, g: u32) {
        if g > self.max {
            self.widen(if g > 0xffff { 4 } else { 2 });
        }
        match self.width {
            1 => self.cur.push(g as u8),
            2 => self.cur.extend_from_slice(&(g as u16).to_le_bytes()),
            _ => self.cur.extend_from_slice(&g.to_le_bytes()),
        }
    }

    /// The numbers being added become a chunk of their width.
    fn close(&mut self) {
        if !self.cur.is_empty() {
            self.closed_mem += self.cur.len();
            self.closed[self.arm].push(Chunk { width: self.width, bytes: std::mem::take(&mut self.cur), at: None });
        }
    }

    #[cold]
    fn widen(&mut self, width: usize) {
        self.close();
        (self.width, self.max) = (width, if width == 2 { 0xffff } else { u32::MAX });
    }

    /// The numbers in memory written to the temporary file, each chunk where it lies.
    #[cold]
    fn spill(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.close();
        if self.file.is_none() {
            // (A file of the engine's own: it stands for none of PostgreSQL's.)
            self.file = Some(super::spill::TempFile::create_raw(ctx)?);
            NUMBERS_SPILLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let file = self.file.as_mut().expect("made above");
        for arm in &mut self.closed {
            let mut i = 0;
            while i < arm.len() {
                if arm[i].at.is_some() {
                    i += 1;
                    continue;
                }
                // (In pieces: `append` copies what it is given into its buffer, which keeps
                // what it grew to. A chunk whole would be in memory twice, and stay once.
                // Agent 361's review.)
                let bytes = std::mem::take(&mut arm[i].bytes);
                let start = file.pos();
                for piece in bytes.chunks(1 << 16) {
                    file.append(piece)?;
                }
                let end = file.pos();
                // (Written right after this arm's last chunk, of its width: one range.)
                match i.checked_sub(1).map(|j| (arm[j].width, arm[j].at)) {
                    Some((w, Some((s, e)))) if w == arm[i].width && e == start => {
                        arm[i - 1].at = Some((s, end));
                        arm.remove(i);
                    }
                    _ => {
                        arm[i].at = Some((start, end));
                        i += 1;
                    }
                }
            }
        }
        self.closed_mem = 0;
        Ok(())
    }

    /// An arm's numbers given to `f` in the order they came; none are left for it.
    fn replay(&mut self, arm: usize, f: &mut dyn FnMut(u32) -> Result<()>) -> Result<()> {
        fn each(width: usize, bytes: &[u8], f: &mut dyn FnMut(u32) -> Result<()>) -> Result<()> {
            for n in bytes.chunks_exact(width) {
                let mut g = [0u8; 4];
                g[..width].copy_from_slice(n);
                f(u32::from_le_bytes(g))?;
            }
            Ok(())
        }
        self.close();
        for c in std::mem::take(&mut self.closed[arm]) {
            match c.at {
                None => {
                    self.closed_mem -= c.bytes.len();
                    each(c.width, &c.bytes, f)?
                }
                Some((start, end)) => {
                    let mut rd = self.file.as_mut().expect("a chunk written to it").reader(start, end)?;
                    let mut left = (end - start) as usize;
                    while left > 0 {
                        // (A whole number of them at a time: 65,536 is a multiple of every width.)
                        let n = left.min(1 << 16);
                        let bytes = rd.read_bytes(n)?.ok_or_else(|| crate::error::internal("a UNION's numbers end before their chunk"))?;
                        each(c.width, bytes, f)?;
                        left -= n;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Whether two values the set operation finds equal (two rows of one group) are the same value
/// in all that can be seen of them: a numeric's scale (`1.0`, `1.00`; equal numerics of one
/// scale are one number), a float's sign of zero, a string's bytes (a bpchar's trailing spaces,
/// a nondeterministic collation's equal strings). Of the kinds not listed, no: their equality
/// may hide more (an interval's `1 day` and `24:00:00`, an array's elements).
fn identical(a: &Value, b: &Value) -> bool {
    use Value::*;
    match (a, b) {
        (Numeric(x), Numeric(y)) => x.scale() == y.scale(),
        (Float4(x), Float4(y)) => x.to_bits() == y.to_bits(),
        (Float8(x), Float8(y)) => x.to_bits() == y.to_bits(),
        (Text(x), Text(y)) => x.as_bytes() == y.as_bytes(),
        (Null, Null)
        | (Bool(_), Bool(_))
        | (Int2(_), Int2(_))
        | (Int4(_), Int4(_))
        | (Int8(_), Int8(_))
        | (Oid(_), Oid(_))
        | (Char(_), Char(_))
        | (Bytea(_), Bytea(_))
        | (Date(_), Date(_))
        | (Time(_), Time(_))
        | (Timestamp(_), Timestamp(_))
        | (Timestamptz(_), Timestamptz(_))
        | (Uuid(_), Uuid(_)) => true,
        _ => false,
    }
}

/// A sorted INTERSECT or EXCEPT [ALL] whose first input fits in work_mem: `first` is the input
/// the SetOp reads first (EXCEPT's left; INTERSECT's with fewer groups), sorted here as the
/// Sort below it sorts it; each of its groups is its first row and how many times the operation
/// keeps it against the second input's rows of the group. The second input is read
/// a row at a time (`second`) and only counted, into the first's groups: what is held is the
/// first input and one entry a group of it.
pub(super) fn nonunion(
    intersect: bool,
    all: bool,
    first: Vec<Row>,
    second: &mut dyn FnMut() -> Result<Option<Row>>,
    order: &Order,
    norms: &[Option<KeyNorm>],
    ctx: &ExecCtx,
) -> Result<Vec<(Row, usize)>> {
    let first = order.sorted(first, None, ctx)?;
    // (Each group of the first input: its first row in the Sort's order, its rows, the second
    // input's rows of it.)
    let mut groups: Vec<(Row, usize, usize)> = Vec::new();
    let mut index: super::fasthash::HashMap<Vec<Value>, usize> = Default::default();
    let mut last: Option<Vec<Value>> = None;
    for row in first {
        ctx.check()?;
        let k = group_key(&row, norms);
        if last.as_ref() == Some(&k) {
            groups.last_mut().expect("a group").1 += 1;
            continue;
        }
        index.insert(k.clone(), groups.len());
        groups.push((row, 1, 0));
        last = Some(k);
    }
    while let Some(r) = second()? {
        ctx.check()?;
        if let Some(&g) = index.get(&group_key(&r, norms)[..]) {
            groups[g].2 += 1;
        }
    }
    drop(index);
    let mut out = Vec::new();
    for (row, l, r) in groups {
        let n = match (intersect, all) {
            (true, false) => usize::from(r > 0),
            (true, true) => l.min(r),
            (false, false) => usize::from(r == 0),
            (false, true) => l.saturating_sub(r),
        };
        if n > 0 {
            out.push((row, n));
        }
    }
    Ok(out)
}

/// Arms each in order, merged: a binary heap of the arms by their next rows; the root's row is
/// given out, its arm steps on, and the arm sinks only below one whose next row is strictly
/// before its own (so of rows that tie, the arm already at the root goes first).
struct Merge<T> {
    /// Each arm's next row, once started.
    head: Vec<Option<T>>,
    heap: Vec<usize>,
    started: bool,
}

type Pull<'a, T> = &'a mut dyn FnMut(usize) -> Result<Option<T>>;
type Cmp<'a, T> = &'a mut dyn FnMut(&T, &T) -> Result<Ordering>;

impl<T> Merge<T> {
    fn new(arms: usize) -> Merge<T> {
        Merge { head: (0..arms).map(|_| None).collect(), heap: Vec::new(), started: false }
    }

    /// The next row of the merge; `pull`: an arm's next row, `cmp`: the order.
    fn next(&mut self, pull: Pull<T>, cmp: Cmp<T>) -> Result<Option<T>> {
        if !self.started {
            self.started = true;
            for (i, h) in self.head.iter_mut().enumerate() {
                *h = pull(i)?;
            }
            // (The arms with a row, in their order, then made a heap from the last parent up.)
            self.heap = (0..self.head.len()).filter(|&i| self.head[i].is_some()).collect();
            for i in (0..self.heap.len() / 2).rev() {
                self.sink(i, cmp)?;
            }
        } else if let Some(&arm) = self.heap.first() {
            // ExecMergeAppend advances the last winner on the next call. A LIMIT
            // may stop before that comparison (and its record type error).
            // With one arm left its head was just taken and its next row
            // wins unconditionally. Pass it straight to Unique.
            if self.heap.len() == 1 {
                let row = pull(arm)?;
                if row.is_none() {
                    self.heap.clear();
                }
                return Ok(row);
            }
            self.head[arm] = pull(arm)?;
            if self.head[arm].is_none() {
                self.heap.swap_remove(0);
            }
            self.sink(0, cmp)?;
        }
        Ok(self.heap.first().and_then(|&arm| self.head[arm].take()))
    }

    /// The arm at `i` down to its place: under the child that goes first (the right one only
    /// when strictly before the left), while that child is strictly before it.
    fn sink(&mut self, mut i: usize, cmp: Cmp<T>) -> Result<()> {
        let head = &self.head;
        let mut before = |a: usize, b: usize| -> Result<bool> {
            match (&head[a], &head[b]) {
                (Some(x), Some(y)) if a != b => Ok(cmp(x, y)? == Ordering::Less),
                _ => Ok(false),
            }
        };
        loop {
            let left = 2 * i + 1;
            if left >= self.heap.len() {
                return Ok(());
            }
            let right = left + 1;
            let child = if right < self.heap.len() && before(self.heap[right], self.heap[left])? { right } else { left };
            if !before(self.heap[child], self.heap[i])? {
                return Ok(());
            }
            self.heap.swap(i, child);
            i = child;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Merge;

    /// The first row of each run of equal numbers of the arms merged.
    fn firsts(arms: &[&[(i32, char)]]) -> Vec<(i32, char)> {
        let mut next: Vec<_> = arms.iter().map(|a| a.iter().copied()).collect();
        let mut merge = Merge::new(next.len());
        let mut out: Vec<(i32, char)> = Vec::new();
        loop {
            let r = merge.next(&mut |arm| Ok(next[arm].next()), &mut |a: &(i32, char), b: &(i32, char)| Ok(a.0.cmp(&b.0)));
            let Ok(r) = r else { panic!("the comparison never fails") };
            let Some(r) = r else { break };
            if out.last().is_none_or(|p| p.0 != r.0) {
                out.push(r);
            }
        }
        out
    }

    /// `Numbers` gives back what was pushed, each arm's in order, through both widenings.
    #[test]
    fn numbers_widen_as_the_groups_grow() {
        let mut n = super::Numbers::new(3);
        let mut want: Vec<Vec<u32>> = vec![Vec::new(); 3];
        let mut g = 0u32;
        for i in 0..200_000u32 {
            // (Group numbers come in order, as `read` makes them: a new one is one past the last.)
            let x = if i % 3 == 0 { g += u32::from(g < 70_000); g } else { i.wrapping_mul(2_654_435_761) % (g + 1) };
            let arm = (i / 70_000) as usize;
            if i % 70_000 == 0 {
                n.start_arm(arm);
            }
            n.push(x);
            want[arm].push(x);
            match g {
                0..=255 => assert_eq!(n.width, 1),
                256..=65_535 => assert_eq!(n.width, 2),
                _ => assert_eq!(n.width, 4),
            }
        }
        // (255 numbers of one byte in the first arm, then two bytes to 65,535, then four.)
        assert!(n.bytes() > 200_000 * 2 && n.bytes() < 200_000 * 4, "{}", n.bytes());
        for (arm, w) in want.iter().enumerate() {
            let mut got = Vec::new();
            n.replay(arm, &mut |g| {
                got.push(g);
                Ok(())
            })
            .unwrap();
            assert_eq!(&got, w, "arm {arm}");
        }
        assert_eq!(n.bytes(), 0);
    }

    #[test]
    fn the_rows_are_mostly_distinct() {
        use super::mostly_distinct;
        // (All distinct at the first look; 3,000 values not; half only from 65,536 rows.)
        assert!(mostly_distinct(4096, 4096));
        assert!(!mostly_distinct(3000, 4096) && !mostly_distinct(3584, 4096) && mostly_distinct(3585, 4096));
        assert!(!mostly_distinct(40_000, 61_440) && mostly_distinct(40_000, 65_536) && !mostly_distinct(32_768, 65_536));
    }

    #[test]
    fn equal_values_that_differ_are_not_identical() {
        use crate::types::Value;
        let num = |s: &str| {
            let Ok(n) = s.parse::<crate::types::numeric::Numeric>() else { panic!("a numeric") };
            Value::Numeric(std::sync::Arc::new(n))
        };
        assert!(num("1.0") == num("1.00") && !super::identical(&num("1.0"), &num("1.00")));
        assert!(super::identical(&num("1.50"), &num("1.50")));
        assert!(Value::Float8(0.0) == Value::Float8(-0.0) && !super::identical(&Value::Float8(0.0), &Value::Float8(-0.0)));
        assert!(!super::identical(&Value::text("cd"), &Value::text("cd  ")) && super::identical(&Value::text("cd"), &Value::text("cd")));
        assert!(super::identical(&Value::Int4(7), &Value::Int4(7)) && !super::identical(&Value::Int4(7), &Value::Int8(7)));
    }

    #[test]
    fn a_tie_stays_with_the_arm_at_the_root() {
        // PostgreSQL 18.6: 1.0, 2.00, 3 UNION 1.00, 2.0, 1.000 ORDER BY 1 keeps 1.0 and 2.0.
        let a = [(1, 'a'), (2, 'a'), (3, 'a')];
        let b = [(1, 'b'), (1, 'b'), (2, 'b')];
        assert_eq!(firsts(&[&a, &b]), vec![(1, 'a'), (2, 'b'), (3, 'a')]);
        // The arms the other way round: 1.00 and 2.00.
        assert_eq!(firsts(&[&b, &a]), vec![(1, 'b'), (2, 'a'), (3, 'a')]);
    }
}
