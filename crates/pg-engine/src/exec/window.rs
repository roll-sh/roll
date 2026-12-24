//! Window functions: partitions, ordering, frames (ROWS / RANGE / GROUPS with offsets and
//! exclusions), ranking and value functions, and aggregates over frames.

use super::agg::{feed, finish, new_state};
use super::nodes::compare_values;
use super::{BoxNode, ExecCtx, Node, Row, eval_all};
use crate::error::{Error, Result, code};
use crate::sql::expr::eval;
use crate::sql::plan::{
    FrameBound, FrameExclude, FrameUnit, SortKey, WinFunc, WinKind, WindowCall,
};
use crate::types::numeric::Numeric;
use crate::types::value::Interval;
use crate::types::{DataType, Value};
use std::cmp::Ordering;

pub struct WindowNode {
    input: Option<BoxNode>,
    calls: Vec<WindowCall>,
    out: Held,
    /// The sort keys the input is already in (a Sort below), as `key_repr`s.
    presorted: Vec<String>,
    /// Read a partition at a time (`streamed_partitions`): its keys, and the next
    /// partition's first row, read past the one before.
    stream: Option<Vec<NeedKey>>,
    pending: Option<Row>,
    started: bool,
    /// The Sort the executor put under it (`sort_keys_for`): kept while its node runs, which
    /// is counted by its address.
    sort: Option<std::sync::Arc<crate::sql::plan::Plan>>,
    /// EXPLAIN ANALYZE: each WindowAgg's tuplestore as PostgreSQL's would hold it (`Store`).
    store: Option<Stores>,
    /// The input's plan, its column types (found once a partition is sized) and the columns
    /// PostgreSQL's input target list keeps.
    shape: Shape,
    /// The size of the partition being read, while one past work_mem may be streamed
    /// (`winstream`); the partition being streamed.
    big: Option<Big>,
    streamed: Option<Streamed>,
}

#[derive(Default)]
struct Shape {
    input: Option<std::sync::Arc<crate::sql::plan::Plan>>,
    types: Option<Vec<DataType>>,
    keep: Option<Vec<bool>>,
}

/// The size so far of the partition being read (one row's tuple in every `SAMPLE`, times
/// `SAMPLE`), against work_mem; once one is past it, the calls as `winstream` runs them
/// and the window's tuplestore's count. (Nothing else is found before: a window that fits
/// pays a row count's test.)
struct Big {
    allowed: Option<i64>,
    est: i64,
    on: Option<(super::winstream::Spec, super::workmem::StoreMem)>,
}

/// (One tuple's size a sample: a size every 16th row cost a window that fits 0.5% of its
/// instructions.)
const SAMPLE: usize = 256;

impl Big {
    /// The partition's `n`th row, `row`, is read: whether it is past work_mem by now.
    #[inline]
    fn past(big: &mut Option<Big>, n: usize, row: &Row, shape: &mut Shape, ctx: &ExecCtx) -> bool {
        if !n.is_multiple_of(SAMPLE) {
            return false;
        }
        let Some(b) = big else { return false };
        b.sample(row, shape, ctx)
    }

    #[inline(never)]
    fn sample(&mut self, row: &Row, shape: &mut Shape, ctx: &ExecCtx) -> bool {
        let allowed = *self.allowed.get_or_insert_with(|| super::workmem::work_mem(ctx));
        let types = shape
            .types
            .get_or_insert_with(|| shape.input.as_ref().map(|p| crate::sql::paths::analyzejoins::col_types(p)).unwrap_or_default());
        let t = super::workmem::minimal_tuple_len_cols(row, types, shape.keep.as_deref(), ctx);
        // (A generation chunk and a pointer in the array, as `StoreMem::put` counts.)
        self.est += SAMPLE as i64 * (super::workmem::maxalign(t) + 16);
        self.est > allowed
    }

    /// A partition is past work_mem: whether the window streams it (`streamable`); if not,
    /// nothing is sized again.
    fn resolve(
        big: &mut Option<Big>,
        calls: &[WindowCall],
        presorted: &[String],
        stream: &Option<Vec<NeedKey>>,
        ctx: &ExecCtx,
    ) -> bool {
        let Some(b) = big else { return false };
        if b.on.is_none() {
            match streamable(calls, presorted, stream, ctx) {
                Some(spec) => {
                    let mem = super::workmem::StoreMem::new(b.allowed.unwrap_or_else(|| super::workmem::work_mem(ctx)), spec.backward);
                    b.on = Some((spec, mem));
                }
                // (Several windows, or one whose input isn't sorted for it: `Chain`, made by
                // `stream_rest`, `on` left None. Not under EXPLAIN ANALYZE, whose WindowAggs
                // and Sorts count the plan's nodes: computed in memory.)
                None if !ctx.instrumented() && chained(calls, presorted, ctx) => return true,
                None => {
                    *big = None;
                    return false;
                }
            }
        }
        true
    }
}

/// Whether past work_mem the calls run as PostgreSQL's plan runs them, a WindowAgg a window
/// over a Sort for it (`Chain`): there are several windows, or one whose input isn't sorted
/// on its keys. (Not with a partition key compared under a nondeterministic collation,
/// which a Sort's key doesn't.)
fn chained(calls: &[WindowCall], presorted: &[String], ctx: &ExecCtx) -> bool {
    match active_windows(calls, ctx) {
        Some(w) if w.len() > 1 => true,
        Some(w) => w.first().is_some_and(|(_, need)| {
            need.len() > presorted.len() || need.iter().zip(presorted).any(|(k, p)| k.repr != *p)
        }),
        None => false,
    }
}

/// The calls of each window (the same partitioning, ordering and frame), in the order
/// PostgreSQL's WindowAggs compute them, bottom first (select_active_windows).
fn window_groups(calls: &[WindowCall]) -> Vec<Vec<usize>> {
    use crate::sql::binder::optimize::pseudo_constant;
    let mut wins: Vec<(String, Vec<usize>)> = Vec::new();
    for (ci, call) in calls.iter().enumerate() {
        let part: Vec<String> = call.partition_by.iter().filter(|e| !pseudo_constant(e)).map(|e| key_repr(e, false, false)).collect();
        let order: Vec<String> = call.order_by.iter().map(|k| key_repr(&k.expr, k.desc, k.nulls_first)).collect();
        let spec = format!("{part:?}{order:?}{:?}", call.frame);
        match wins.iter_mut().find(|w| w.0 == spec) {
            Some(w) => w.1.push(ci),
            None => wins.push((spec, vec![ci])),
        }
    }
    let mut refs: Vec<String> = Vec::new();
    let mut ref_of = |e: &crate::sql::expr::Expr| {
        let k = format!("{e:?}");
        match refs.iter().position(|r| *r == k) {
            Some(i) => i,
            None => {
                refs.push(k);
                refs.len() - 1
            }
        }
    };
    let mut unique_orders: Vec<Vec<(usize, bool, bool)>> = Vec::new();
    for (_, cs) in &wins {
        let call = &calls[cs[0]];
        for k in &call.order_by {
            ref_of(&k.expr);
        }
        for e in &call.partition_by {
            ref_of(e);
        }
        let mut u: Vec<(usize, bool, bool)> = Vec::new();
        for e in &call.partition_by {
            let x = (ref_of(e), false, false);
            if !u.contains(&x) {
                u.push(x);
            }
        }
        for k in &call.order_by {
            let x = (ref_of(&k.expr), k.desc, k.nulls_first);
            if !u.contains(&x) {
                u.push(x);
            }
        }
        unique_orders.push(u);
    }
    let mut sequence: Vec<usize> = (0..wins.len()).collect();
    sequence.sort_by(|&a, &b| {
        for (x, y) in unique_orders[a].iter().zip(&unique_orders[b]) {
            let o = y.0.cmp(&x.0).then(x.1.cmp(&y.1).reverse()).then(x.2.cmp(&y.2).reverse());
            if o != Ordering::Equal {
                return o;
            }
        }
        unique_orders[b].len().cmp(&unique_orders[a].len())
    });
    sequence.into_iter().map(|wi| std::mem::take(&mut wins[wi].1)).collect()
}

/// The calls' windows in the order PostgreSQL's WindowAggs compute them (bottom first,
/// select_active_windows's, as `run_windows` orders them): each window's calls and the keys
/// its input is sorted on (partition keys, then order keys). None when a partition key
/// compares under a nondeterministic collation.
fn active_windows(calls: &[WindowCall], ctx: &ExecCtx) -> Option<Vec<(Vec<usize>, Vec<NeedKey>)>> {
    use crate::sql::binder::optimize::pseudo_constant;
    let mut out = Vec::new();
    for calls_of in window_groups(calls) {
        let call0 = &calls[calls_of[0]];
        let part_exprs: Vec<crate::sql::expr::Expr> = call0.partition_by.iter().filter(|e| !pseudo_constant(e)).cloned().collect();
        let colls = partition_collations(&part_exprs, ctx);
        let mut need: Vec<NeedKey> = Vec::new();
        for (e, coll) in part_exprs.into_iter().zip(colls) {
            if coll.is_some() {
                return None;
            }
            let repr = key_repr(&e, false, false);
            if !need.iter().any(|k| k.repr == repr) {
                need.push(NeedKey { key: SortKey { expr: e, desc: false, nulls_first: false, using: None }, coll: None, repr });
            }
        }
        for k in call0.order_by.iter().filter(|k| !pseudo_constant(&k.expr)) {
            let repr = key_repr(&k.expr, k.desc, k.nulls_first);
            if !need.iter().any(|x| x.repr == repr) {
                need.push(NeedKey { key: k.clone(), coll: None, repr });
            }
        }
        out.push((calls_of, need));
    }
    Some(out)
}

/// The calls past work_mem as PostgreSQL's plan computes them: for each window (in
/// `active_windows`' order) a Sort on its keys when its input isn't sorted on them (an
/// Incremental Sort when a prefix is: `nodes::incremental_sort`; a full one through
/// extsort, `nodes::sort_all`, runs on disk past work_mem as tuplesort's), then a WindowAgg
/// of its calls alone (a `WindowNode`, which streams its partitions past work_mem), each over
/// the one before; its rows carry the input's columns then the windows' results, put back in
/// the calls' order as they go up. Its input: the rows read before it was made, then the rest.
struct Chain {
    pending: Option<(Vec<Row>, Option<BoxNode>)>,
    calls: Vec<WindowCall>,
    presorted: Vec<String>,
    types: Vec<DataType>,
    node: Option<BoxNode>,
    /// Each call's result's place among the windows' results, and the input's width.
    place: Vec<usize>,
    width: usize,
}

impl Chain {
    fn open(&mut self, ctx: &ExecCtx) -> Result<BoxNode> {
        let (rows, input) = self.pending.take().expect("a chain not yet opened");
        let wins = active_windows(&self.calls, ctx).expect("a chained window");
        self.width = rows.first().map_or(self.types.len(), |r| r.len());
        let mut types = self.types.clone();
        types.resize(self.width, DataType::Unknown);
        let mut node: BoxNode = Box::new(super::nodes::PrefixNode { rows: rows.into_iter(), input });
        let mut sorted = std::mem::take(&mut self.presorted);
        self.place = vec![0; self.calls.len()];
        let mut at = 0;
        for (cs, need) in wins {
            let common = need.iter().zip(&sorted).take_while(|(k, s)| k.repr == **s).count();
            if common < need.len() {
                let keys: Vec<SortKey> = need.iter().map(|k| k.key.clone()).collect();
                node = if common > 0 {
                    super::nodes::incremental_sort(node, keys, common)
                } else {
                    super::nodes::sort_all(node, &keys, types.clone(), None, None, ctx)?
                };
                sorted = need.iter().map(|k| k.repr.clone()).collect();
            }
            let mut w = WindowNode::new(node, cs.iter().map(|&c| self.calls[c].clone()).collect());
            w.presorted = sorted.clone();
            w.shape = Shape { input: None, types: Some(types.clone()), keep: None };
            for &c in &cs {
                self.place[c] = at;
                at += 1;
                types.push(self.calls[c].ty.clone());
            }
            node = Box::new(w);
        }
        Ok(node)
    }
}

impl Node for Chain {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.node.is_none() {
            self.node = Some(self.open(ctx)?);
        }
        let Some(mut r) = self.node.as_mut().unwrap().next(ctx)? else { return Ok(None) };
        let w = self.width;
        let mut res: Vec<Value> = r.drain(w..).collect();
        r.extend(self.place.iter().map(|&p| std::mem::replace(&mut res[p], Value::Null)));
        Ok(Some(r))
    }
}

/// The calls' one window, when its partitions can be streamed past work_mem: the input comes
/// a partition at a time in its order (sorted on its partition and order keys) and
/// `winstream` runs its calls.
fn streamable(calls: &[WindowCall], presorted: &[String], stream: &Option<Vec<NeedKey>>, ctx: &ExecCtx) -> Option<super::winstream::Spec> {
    let (keys, need) = window_keys(calls, true, ctx)?;
    if presorted.len() < need.len() || presorted[..need.len()] != need[..] {
        return None;
    }
    if !keys.is_empty() && stream.is_none() {
        return None;
    }
    super::winstream::Spec::of(calls, ctx)
}

/// A partition being streamed: the rows read before it went to `winstream`, its partition
/// keys' values, and its state.
enum Streamed {
    Part {
        pre: std::collections::VecDeque<Row>,
        pvals: Vec<Value>,
        part: Box<super::winstream::Part>,
    },
    /// The rest of the input, through a WindowAgg a window (`Chain`).
    Chain(Box<Chain>),
}

/// The rest of a streamed partition: `pre`, then the input's rows until one of another
/// partition (kept in `pending`).
struct Src<'a> {
    pre: &'a mut std::collections::VecDeque<Row>,
    input: &'a mut Option<BoxNode>,
    pending: &'a mut Option<Row>,
    keys: Option<&'a [NeedKey]>,
    pvals: &'a [Value],
}

impl super::winstream::Source for Src<'_> {
    fn pull(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(r) = self.pre.pop_front() {
            return Ok(Some(r));
        }
        if self.pending.is_some() {
            return Ok(None);
        }
        let Some(input) = self.input.as_mut() else { return Ok(None) };
        let Some(r) = input.next(ctx)? else {
            *self.input = None;
            return Ok(None);
        };
        ctx.check()?;
        if let Some(keys) = self.keys {
            for (k, v) in keys.iter().zip(self.pvals) {
                if cmp_need(&eval(&k.key.expr, &r, ctx)?, v, k, ctx)? != Ordering::Equal {
                    *self.pending = Some(r);
                    return Ok(None);
                }
            }
        }
        Ok(Some(r))
    }
}

/// What EXPLAIN ANALYZE counts of the windows' tuplestores: the input's column types, the
/// columns PostgreSQL's input target list keeps, and each window's store (bottom first).
struct Stores {
    /// The WindowAgg nodes' counters: the plan's own, and its input's (the lower ones').
    keys: [usize; 2],
    types: Vec<DataType>,
    keep: Option<Vec<bool>>,
    wins: Vec<super::workmem::WinStore>,
}

impl WindowNode {
    pub fn new(input: BoxNode, calls: Vec<WindowCall>) -> Self {
        WindowNode {
            input: Some(input),
            calls,
            out: Held::default(),
            presorted: Vec::new(),
            stream: None,
            pending: None,
            started: false,
            sort: None,
            store: None,
            shape: Shape::default(),
            big: None,
            streamed: None,
        }
    }

    /// Under EXPLAIN ANALYZE: count the tuplestores of `plan`'s WindowAgg nodes, over
    /// `input`, whose columns `keep` marks.
    pub fn counted(
        mut self,
        plan: &std::sync::Arc<crate::sql::plan::Plan>,
        input: &std::sync::Arc<crate::sql::plan::Plan>,
        keep: Option<Vec<bool>>,
        ctx: &ExecCtx,
    ) -> Self {
        if ctx.instrumented() {
            self.store = Some(Stores {
                keys: [std::sync::Arc::as_ptr(plan) as usize, std::sync::Arc::as_ptr(input) as usize],
                types: crate::sql::paths::analyzejoins::col_types(input),
                keep: keep.clone(),
                wins: Vec::new(),
            });
        }
        self.shape = Shape { input: Some(input.clone()), types: None, keep };
        self
    }

    /// It reads the output of `sort`, a Sort the executor made for it.
    pub fn holding(mut self, sort: std::sync::Arc<crate::sql::plan::Plan>) -> Self {
        self.sort = Some(sort);
        self
    }

    /// The input is sorted on `keys` (a Sort right below).
    pub fn presorted(mut self, keys: &[SortKey]) -> Self {
        self.presorted = keys
            .iter()
            .map(|k| key_repr(&k.expr, k.desc, k.nulls_first))
            .collect();
        self
    }
}

impl Node for WindowNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if !self.started {
            self.started = true;
            self.fix_offsets(ctx)?;
            self.stream = streamed_partitions(&self.calls, &self.presorted, ctx);
            // (EXPLAIN ANALYZE counts the store of a partition that fits by `count_store`, of
            // one streamed as the stream holds it: `Streamed::record`.)
            self.big = Some(Big { allowed: None, est: 0, on: None });
        }
        loop {
            if let Some(r) = self.out.next() {
                return Ok(Some(r));
            }
            if self.streamed.is_some() {
                match self.stream_next(ctx)? {
                    Some(r) => return Ok(Some(r)),
                    None => continue,
                }
            }
            let Some(input) = self.input.as_mut() else { return Ok(None) };
            if let Some(b) = self.big.as_mut() {
                b.est = 0;
            }
            // The whole input, or (streamed) the next partition: its rows until one whose
            // partition keys differ, kept for the next.
            let mut rows = Vec::new();
            match &self.stream {
                None => {
                    let mut past = false;
                    while let Some(r) = input.next(ctx)? {
                        ctx.check()?;
                        past = Big::past(&mut self.big, rows.len() + 1, &r, &mut self.shape, ctx)
                            && Big::resolve(&mut self.big, &self.calls, &self.presorted, &self.stream, ctx);
                        rows.push(r);
                        if past {
                            break;
                        }
                    }
                    if past {
                        self.stream_rest(rows, Vec::new(), ctx);
                        continue;
                    }
                    self.input = None;
                }
                Some(keys) => {
                    let first = match self.pending.take() {
                        Some(r) => r,
                        None => match input.next(ctx)? {
                            Some(r) => r,
                            None => {
                                self.input = None;
                                return Ok(None);
                            }
                        },
                    };
                    let part: Vec<Value> = keys.iter().map(|k| eval(&k.key.expr, &first, ctx)).collect::<Result<_>>()?;
                    let mut past = false;
                    rows.push(first);
                    while !past {
                        let Some(r) = input.next(ctx)? else {
                            self.input = None;
                            break;
                        };
                        ctx.check()?;
                        let mut same = true;
                        for (k, v) in keys.iter().zip(&part) {
                            if cmp_need(&eval(&k.key.expr, &r, ctx)?, v, k, ctx)? != Ordering::Equal {
                                same = false;
                                break;
                            }
                        }
                        if !same {
                            self.pending = Some(r);
                            break;
                        }
                        past = Big::past(&mut self.big, rows.len() + 1, &r, &mut self.shape, ctx)
                            && Big::resolve(&mut self.big, &self.calls, &self.presorted, &self.stream, ctx);
                        rows.push(r);
                    }
                    if past && self.pending.is_none() && self.input.is_some() {
                        self.stream_rest(rows, part, ctx);
                        continue;
                    }
                }
            }
            self.out = self.compute(rows, ctx)?;
        }
    }
}

/// A window function that ignores its frame (optimize_window_clauses).
fn frameless(c: &WindowCall) -> bool {
    use WinKind::*;
    matches!(c.func, WinFunc::Builtin(RowNumber | Rank | DenseRank | PercentRank | CumeDist | Ntile))
}

impl WindowNode {
    /// The frames' offsets, evaluated and checked once before the input is read, and constants
    /// from here on: each WindowAgg evaluates its own when it is first asked for a row
    /// (calculate_frame_offsets), so the last window's come first. A window whose functions all
    /// ignore the frame gets the plain one (optimize_window_clauses).
    fn fix_offsets(&mut self, ctx: &ExecCtx) -> Result<()> {
        use crate::sql::expr::Expr;
        fn offsets(c: &WindowCall) -> impl Iterator<Item = (&Expr, bool)> {
            [(&c.frame.start, true), (&c.frame.end, false)].into_iter().filter_map(|(b, start)| match b {
                FrameBound::Preceding(e) | FrameBound::Following(e) => Some((e, start)),
                _ => None,
            })
        }
        // (Constants that are right show nothing.)
        let fixed = |c: &WindowCall| offsets(c).all(|(e, start)| matches!(e, Expr::Const(..)) && offset_value(e, ctx, c.frame.unit, start).is_ok());
        if self.calls.iter().all(fixed) {
            return Ok(());
        }
        for cs in window_groups(&self.calls).into_iter().rev() {
            let mut frame = self.calls[cs[0]].frame.clone();
            if cs.iter().all(|&c| frameless(&self.calls[c])) {
                (frame.unit, frame.start, frame.end) = (FrameUnit::Rows, FrameBound::UnboundedPreceding, FrameBound::CurrentRow);
                frame.exclude = FrameExclude::NoOthers;
            }
            for (b, start) in [(&mut frame.start, true), (&mut frame.end, false)] {
                if let FrameBound::Preceding(e) | FrameBound::Following(e) = b {
                    *e = Expr::Const(offset_value(e, ctx, frame.unit, start)?, e.ty());
                }
            }
            for c in cs {
                self.calls[c].frame = frame.clone();
            }
        }
        Ok(())
    }

    /// The streamed partition's next row; None once it is out (it is released).
    #[inline(never)]
    fn stream_next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(Streamed::Chain(c)) = self.streamed.as_mut() {
            let r = c.next(ctx)?;
            if r.is_none() {
                self.streamed = None;
            }
            return Ok(r);
        }
        let (Some(Streamed::Part { pre, pvals, part }), Some(Big { on: Some((spec, mem)), .. })) = (self.streamed.as_mut(), self.big.as_mut()) else {
            unreachable!("a streamed window")
        };
        let mut src = Src {
            pre,
            input: &mut self.input,
            pending: &mut self.pending,
            keys: self.stream.as_deref(),
            pvals,
        };
        let shape = super::winstream::Shape { types: self.shape.types.as_deref().unwrap_or_default(), keep: self.shape.keep.as_deref() };
        let r = part.next(spec, &self.calls, &mut src, mem, &shape, ctx)?;
        if r.is_none()
            && let Some(Streamed::Part { part, .. }) = self.streamed.take()
        {
            (*part).release(mem);
            if let Some(st) = &self.store {
                record_streamed(st, mem.stats(), self.sort.as_ref(), ctx);
            }
        }
        Ok(r)
    }

    /// The partition `rows` began, past work_mem: the rest of it is streamed.
    #[inline(never)]
    fn stream_rest(&mut self, rows: Vec<Row>, pvals: Vec<Value>, ctx: &ExecCtx) {
        let Some(Big { on: Some((spec, _)), .. }) = &self.big else {
            // (Chained: `Big::resolve`.)
            self.streamed = Some(Streamed::Chain(Box::new(Chain {
                pending: Some((rows, self.input.take())),
                calls: self.calls.clone(),
                presorted: self.presorted.clone(),
                types: self.shape.types.clone().unwrap_or_default(),
                node: None,
                place: Vec::new(),
                width: 0,
            })));
            return;
        };
        self.streamed = Some(Streamed::Part { pre: rows.into(), pvals, part: Box::new(super::winstream::Part::new(spec, ctx)) });
    }

    /// The calls' results for `rows`, which come out with them appended (`Held`).
    fn compute(&mut self, rows: Vec<Row>, ctx: &ExecCtx) -> Result<Held> {
        let n = rows.len();
        // (Call c's results at c * n.., one array for all rows.)
        let k = self.calls.len();
        let mut results: Vec<Value> = vec![Value::Null; n * k];
        let order = run_windows(&self.calls, &rows, &mut results, &self.presorted, self.store.as_mut(), ctx)?;
        if let Some(st) = &self.store
            && let Some(instr) = ctx.instr.borrow().clone()
        {
            let mut stats = [None; 4];
            for (s, w) in stats.iter_mut().zip(&st.wins) {
                let (d, b) = w.stats();
                *s = Some((d, b as u64));
            }
            for key in st.keys {
                instr.update(key, |s| {
                    for (x, y) in s.winstore.iter_mut().zip(stats) {
                        if let Some((d, b)) = y {
                            let (d0, b0) = x.unwrap_or_default();
                            *x = Some((d0 || d, b0.max(b)));
                        }
                    }
                });
            }
            // (The Sort the executor made shows as PostgreSQL's, whose counters are its
            // input's.)
            if let Some(sp) = &self.sort
                && let Some(sort) = instr.get(std::sync::Arc::as_ptr(sp) as usize).and_then(|s| s.sort)
            {
                instr.update(st.keys[1], |s| s.sort = Some(sort));
            }
        }
        Ok(Held { rows, results, order: order.into_iter(), n, k })
    }
}

/// A partition computed, its rows given out in the order they come out (`next`), each with
/// the calls' results appended (`results`: call c's of row i at `c * n + i`) as it goes up:
/// a row leaves as it's read, where all were held a second time, wider.
#[derive(Default)]
struct Held {
    rows: Vec<Row>,
    results: Vec<Value>,
    order: std::vec::IntoIter<usize>,
    n: usize,
    k: usize,
}

impl Held {
    #[inline]
    fn next(&mut self) -> Option<Row> {
        let i = self.order.next()?;
        let mut r = std::mem::take(&mut self.rows[i]);
        r.reserve_exact(self.k);
        r.extend((0..self.k).map(|c| std::mem::replace(&mut self.results[c * self.n + i], Value::Null)));
        Some(r)
    }
}

/// EXPLAIN ANALYZE of a partition streamed (`winstream`): its store's figures (`StoreMem::stats`)
/// join the WindowAgg's as `compute` records a partition counted whole, and the Sort the
/// executor made shows as PostgreSQL's below.
#[inline(never)]
fn record_streamed(st: &Stores, (disk, bytes): (bool, i64), sort: Option<&std::sync::Arc<crate::sql::plan::Plan>>, ctx: &ExecCtx) {
    let Some(instr) = ctx.instr.borrow().clone() else { return };
    for key in st.keys {
        instr.update(key, |s| {
            let (d0, b0) = s.winstore[0].unwrap_or_default();
            s.winstore[0] = Some((d0 || disk, b0.max(bytes as u64)));
        });
    }
    if let Some(sp) = sort
        && let Some(sort) = instr.get(std::sync::Arc::as_ptr(sp) as usize).and_then(|s| s.sort)
    {
        instr.update(st.keys[1], |s| s.sort = Some(sort));
    }
}

/// The keys of the Sort PostgreSQL puts under its WindowAgg (partition keys, then order
/// keys), when the calls have one window whose partition keys (if any) compare bytewise: the
/// executor then sorts its input as a Sort node does (work_mem, spilling where tuplesort
/// would: the order of equal keys is tuplesort's, and EXPLAIN ANALYZE's Sort line its) and,
/// with partition keys, reads it a partition at a time (`streamed_partitions`).
pub(super) fn sort_keys_for(calls: &[WindowCall], ctx: &ExecCtx) -> Option<Vec<SortKey>> {
    let keys = window_keys(calls, true, ctx)?.0;
    if keys.iter().any(|k| k.coll.is_some()) {
        return None;
    }
    let mut out: Vec<SortKey> = keys.into_iter().map(|k| k.key).collect();
    let mut seen: Vec<String> = out.iter().map(|k| key_repr(&k.expr, k.desc, k.nulls_first)).collect();
    for k in calls[0].order_by.iter().filter(|k| !crate::sql::binder::optimize::pseudo_constant(&k.expr)) {
        let r = key_repr(&k.expr, k.desc, k.nulls_first);
        if !seen.contains(&r) {
            seen.push(r);
            out.push(k.clone());
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The tuple PostgreSQL's Sort below these windows holds: their input's target list
/// (`WindowCall::input_target`), without the plain columns nothing reads (`need`: the input's
/// columns the windows and what is above them read; an output of a FROM subquery that the
/// query doesn't read is a NULL in PostgreSQL's plan, remove_unused_subquery_outputs, and
/// its column no column of the windows' input).
pub(super) fn sort_tuple(calls: &[WindowCall], need: Option<&[bool]>) -> Option<std::rc::Rc<[crate::sql::expr::Expr]>> {
    use crate::sql::expr::Expr;
    let target = calls.first()?.input_target.as_ref()?;
    let read = |e: &&Expr| match e {
        Expr::Col(i, _) => need.is_none_or(|n| n.get(*i).copied().unwrap_or(false)),
        _ => true,
    };
    Some(target.iter().filter(read).cloned().collect())
}

/// The tuple PostgreSQL's Sort above these windows holds, where it holds more than the rows
/// here do: `input` is that Sort's input, the level's projection right over its windows. The
/// parser puts each window's ORDER BY and PARTITION BY keys the select list lacks into the
/// level's target list as resjunk entries (transformWindowDefinitions: a window's ORDER BY
/// keys before its PARTITION BY ones), and every node from the WindowAgg up returns them: the
/// Sort's tuple has them, its memory and tape bytes count them, and it leaves work_mem where
/// that count says. Nothing reads them above the windows, so the rows here don't carry them
/// (a third column through the projection and the sort cost a statement 2 to 3%); they are
/// counted: the projection's columns, then a constant of each such key's type
/// (`ExtSort::layout`). A key of a variable-width type isn't counted (its bytes aren't known
/// without it). None for any other input, and where the windows have no such key.
pub(super) fn level_sort_tuple(input: &crate::sql::plan::Plan) -> Option<std::rc::Rc<[crate::sql::expr::Expr]>> {
    use crate::sql::expr::Expr;
    use crate::sql::plan::Plan;
    use crate::types::{DataType as T, Value as V};
    let Plan::Project { input: below, exprs } = input else { return None };
    let Plan::Window { calls, input: under } = &**below else { return None };
    // (Windows over windows: the lower ones' hidden keys are entries of the target list too,
    // and its order isn't worked out here. Not counted, rather than counted in part.)
    {
        let mut q: &Plan = under;
        loop {
            match q {
                Plan::Window { .. } => return None,
                Plan::Sort { input, .. } | Plan::Project { input, .. } | Plan::Filter { input, .. } => q = input,
                _ => break,
            }
        }
    }
    let held = |t: &T| -> Option<V> {
        Some(match t {
            T::Bool => V::Bool(false),
            T::Int2 => V::Int2(0),
            T::Int4 => V::Int4(0),
            T::Int8 => V::Int8(0),
            T::Float4 => V::Float4(0.0),
            T::Float8 => V::Float8(0.0),
            T::Date => V::Date(0),
            T::Timestamp(_) => V::Timestamp(0),
            T::Timestamptz(_) => V::Timestamptz(0),
            T::Time(_) => V::Time(0),
            T::Oid => V::Oid(0),
            _ => return None,
        })
    };
    let mut hidden: Vec<&Expr> = Vec::new();
    for c in calls {
        for e in c.order_by.iter().map(|k| &k.expr).chain(&c.partition_by) {
            // (A constant key is an entry too, `ORDER BY 1`: findTargetlistEntrySQL99 adds
            // it, and only the pathkeys leave it out.)
            if !exprs.iter().any(|x| x.same_as(e)) && !hidden.iter().any(|h| h.same_as(e)) {
                hidden.push(e);
            }
        }
    }
    let tail: Vec<Expr> = hidden
        .iter()
        .filter_map(|e| {
            let t = e.ty();
            held(&t).map(|v| Expr::Const(v, t))
        })
        .collect();
    if tail.is_empty() {
        return None;
    }
    Some(exprs.iter().enumerate().map(|(i, e)| Expr::Col(i, e.ty())).chain(tail).collect())
}

/// The partition keys to read the input a partition at a time by, when that computes what
/// the whole input would (as WindowAgg reads its input): every call has one window (the
/// same partitioning, ordering and frame), it has partition keys, and the input is sorted
/// on its partition and order keys already, so nothing is sorted and each partition's
/// results are its own. None: the whole input at once.
fn streamed_partitions(calls: &[WindowCall], presorted: &[String], ctx: &ExecCtx) -> Option<Vec<NeedKey>> {
    let (keys, need) = window_keys(calls, false, ctx)?;
    if presorted.len() < need.len() || presorted[..need.len()] != need[..] {
        return None;
    }
    Some(keys)
}

/// The calls' one window's partition keys (as `NeedKey`s) and the `key_repr`s of what its
/// input must be sorted on (partition keys, then order keys); None when the calls have
/// several windows, or the window no partition keys unless `unpartitioned`.
fn window_keys(calls: &[WindowCall], unpartitioned: bool, ctx: &ExecCtx) -> Option<(Vec<NeedKey>, Vec<String>)> {
    use crate::sql::binder::optimize::pseudo_constant;
    let first = calls.first()?;
    let spec = |c: &WindowCall| {
        let part: Vec<String> = c.partition_by.iter().filter(|e| !pseudo_constant(e)).map(|e| key_repr(e, false, false)).collect();
        let order: Vec<String> = c.order_by.iter().map(|k| key_repr(&k.expr, k.desc, k.nulls_first)).collect();
        format!("{part:?}{order:?}{:?}", c.frame)
    };
    let s0 = spec(first);
    if calls.iter().any(|c| spec(c) != s0) {
        return None;
    }
    let part_exprs: Vec<crate::sql::expr::Expr> = first.partition_by.iter().filter(|e| !pseudo_constant(e)).cloned().collect();
    if part_exprs.is_empty() && !unpartitioned {
        return None;
    }
    let mut need: Vec<String> = Vec::new();
    for e in &part_exprs {
        let r = key_repr(e, false, false);
        if !need.contains(&r) {
            need.push(r);
        }
    }
    let nparts = need.len();
    for k in first.order_by.iter().filter(|k| !pseudo_constant(&k.expr)) {
        let r = key_repr(&k.expr, k.desc, k.nulls_first);
        if !need.contains(&r) {
            need.push(r);
        }
    }
    let colls = partition_collations(&part_exprs, ctx);
    let mut keys: Vec<NeedKey> = Vec::new();
    for (e, coll) in part_exprs.into_iter().zip(colls) {
        let repr = key_repr(&e, false, false);
        if keys.iter().any(|k| k.repr == repr) {
            continue;
        }
        keys.push(NeedKey {
            key: SortKey { expr: e, desc: false, nulls_first: false, using: None },
            coll,
            repr,
        });
    }
    debug_assert_eq!(keys.len(), nparts);
    Some((keys, need))
}

/// A sort key as the window planning compares them.
fn key_repr(e: &crate::sql::expr::Expr, desc: bool, nulls_first: bool) -> String {
    format!("{e:?}/{desc}/{nulls_first}")
}

/// A key a window's sort needs: a partition key (compared under its collation when that
/// doesn't compare bytes) or an ORDER BY key.
struct NeedKey {
    key: SortKey,
    coll: Option<std::sync::Arc<crate::types::collation::Collation>>,
    repr: String,
}

fn cmp_need(a: &Value, b: &Value, k: &NeedKey, ctx: &ExecCtx) -> Result<Ordering> {
    match (&k.coll, a.is_null() || b.is_null()) {
        (Some(c), false) => Ok(crate::types::collation::cmp_values(c, a, b)),
        _ => compare_values(a, b, &k.key, ctx),
    }
}

/// The window calls run as Postgres's WindowAgg nodes do: calls with the same window
/// together, the windows in select_active_windows's order, each over the input sorted
/// for it (a Sort, or an Incremental Sort when a prefix of its keys is sorted already)
/// and split into partitions as the sorted rows go by. Returns the rows' final order.
/// The columns `exprs` are, when every one is a plain column every row has (its values are
/// then read in place rather than computed into a vector per row).
fn plain_cols(exprs: &[&crate::sql::expr::Expr], rows: &[Row]) -> Option<Vec<usize>> {
    let cols: Vec<usize> = exprs
        .iter()
        .map(|e| match e {
            crate::sql::expr::Expr::Col(i, _) => Some(*i),
            _ => None,
        })
        .collect::<Option<_>>()?;
    rows.iter().all(|r| cols.iter().all(|&c| c < r.len())).then_some(cols)
}

/// Key `k` of the `j`th row (`rows[at(j)]`): in place (`cols`) or computed before (`vals`,
/// `w` keys a row in one array).
#[inline]
fn key_at<'r>(cols: &Option<Vec<usize>>, rows: &'r [Row], vals: &'r [Value], w: usize, row: usize, j: usize, k: usize) -> &'r Value {
    match cols {
        Some(c) => &rows[row][c[k]],
        None => &vals[j * w + k],
    }
}

/// `exprs` of each row of `rows` in turn (`at(j)` the `j`th), in one array (`key_at`).
fn key_vals(exprs: &[&crate::sql::expr::Expr], rows: &[Row], at: impl Fn(usize) -> usize, ctx: &ExecCtx) -> Result<Vec<Value>> {
    let mut vals = Vec::with_capacity(rows.len() * exprs.len());
    for j in 0..rows.len() {
        let r = &rows[at(j)];
        for e in exprs {
            vals.push(eval(e, r, ctx)?);
        }
    }
    Ok(vals)
}

/// The window's ORDER BY values of each row (`keys[i]`, the row's): in place when they are
/// consecutive columns every row has, else computed once into one array (a vector a row
/// held 56 bytes more a row than PostgreSQL's tuplestore holds of it).
struct OKeys<'a> {
    rows: &'a [Row],
    /// In place: the first column. Else: `vals`, `w` a row.
    at: Option<usize>,
    w: usize,
    vals: Vec<Value>,
}

impl<'a> OKeys<'a> {
    fn of(keys: &[SortKey], rows: &'a [Row], ctx: &ExecCtx) -> Result<Self> {
        let w = keys.len();
        let at = match keys.first().map(|k| &k.expr) {
            Some(crate::sql::expr::Expr::Col(c, _)) => {
                let c = *c;
                (keys.iter().enumerate().all(|(j, k)| matches!(k.expr, crate::sql::expr::Expr::Col(x, _) if x == c + j))
                    && rows.iter().all(|r| c + w <= r.len()))
                .then_some(c)
            }
            Some(_) => None,
            None => Some(0),
        };
        let vals = match at {
            Some(_) => Vec::new(),
            None => key_vals(&keys.iter().map(|k| &k.expr).collect::<Vec<_>>(), rows, |j| j, ctx)?,
        };
        Ok(OKeys { rows, at, w, vals })
    }
}

impl std::ops::Index<usize> for OKeys<'_> {
    type Output = [Value];
    #[inline]
    fn index(&self, i: usize) -> &[Value] {
        match self.at {
            Some(c) => &self.rows[i][c..c + self.w],
            None => &self.vals[i * self.w..(i + 1) * self.w],
        }
    }
}

fn run_windows(
    calls: &[WindowCall],
    rows: &[Row],
    results: &mut [Value],
    presorted: &[String],
    mut store: Option<&mut Stores>,
    ctx: &ExecCtx,
) -> Result<Vec<usize>> {
    use crate::sql::binder::optimize::pseudo_constant;
    let n = rows.len();
    let mut order: Vec<usize> = (0..n).collect();
    let mut sorted: Vec<String> = presorted.to_vec();
    // (No window's results yet: rows that are the same are the same in every way.)
    let mut first = true;
    // (The calls of the windows computed so far: the tuples of a WindowAgg above carry them.)
    let mut done: Vec<usize> = Vec::new();
    for (si, calls_of) in window_groups(calls).into_iter().enumerate() {
        let call0 = &calls[calls_of[0]];
        let part_exprs: Vec<&crate::sql::expr::Expr> = call0
            .partition_by
            .iter()
            .filter(|e| !pseudo_constant(e))
            .collect();
        let colls = partition_collations(
            &part_exprs.iter().map(|e| (*e).clone()).collect::<Vec<_>>(),
            ctx,
        );
        let mut need: Vec<NeedKey> = Vec::new();
        for (e, coll) in part_exprs.iter().zip(colls) {
            let repr = key_repr(e, false, false);
            if !need.iter().any(|k| k.repr == repr) {
                need.push(NeedKey {
                    key: SortKey {
                        expr: (*e).clone(),
                        desc: false,
                        nulls_first: false,
                        using: None,
                    },
                    coll,
                    repr,
                });
            }
        }
        for k in call0.order_by.iter().filter(|k| !pseudo_constant(&k.expr)) {
            let repr = key_repr(&k.expr, k.desc, k.nulls_first);
            if !need.iter().any(|x| x.repr == repr) {
                need.push(NeedKey {
                    key: k.clone(),
                    coll: None,
                    repr,
                });
            }
        }
        let common = need
            .iter()
            .zip(&sorted)
            .take_while(|(a, b)| a.repr == **b)
            .count();
        if !need.is_empty() && common < need.len() {
            let nexprs: Vec<&crate::sql::expr::Expr> = need.iter().map(|k| &k.key.expr).collect();
            let vcols = plain_cols(&nexprs, rows);
            let vals: Vec<Value> = match vcols {
                Some(_) => Vec::new(),
                None => key_vals(&nexprs, rows, |j| j, ctx)?,
            };
            let vw = need.len();
            let val = |r: usize, k: usize| key_at(&vcols, rows, &vals, vw, r, r, k);
            let cmp_range = |a: usize, b: usize, from: usize, to: usize| -> Result<Ordering> {
                for (i, k) in need.iter().enumerate().take(to).skip(from) {
                    match cmp_need(val(a, i), val(b, i), k, ctx)? {
                        Ordering::Equal => {}
                        o => return Ok(o),
                    }
                }
                Ok(Ordering::Equal)
            };
            let len = need.len();
            let mut full = |a: &usize, b: &usize| cmp_range(*a, *b, 0, len);
            let mut cf = super::pgsort::Cmp::new(&mut full);
            if common > 0 {
                let mut suffix = |a: &usize, b: &usize| cmp_range(*a, *b, common, len);
                let mut cs = super::pgsort::Cmp::new(&mut suffix);
                let mut err = None;
                let mut same = |a: &usize, b: &usize| match cmp_range(*a, *b, 0, common) {
                    Ok(o) => o == Ordering::Equal,
                    Err(e) => {
                        err.get_or_insert(e);
                        true
                    }
                };
                let mut stats = super::pgsort::IncrStats::default();
                order = super::pgsort::incremental_sort(order, None, &mut cf, &mut cs, &mut same, &mut stats);
                if let Some(e) = err.or(cs.err) {
                    return Err(e);
                }
            } else if let Some(p) = first
                .then(|| {
                    let keys: Vec<SortKey> = need.iter().map(|k| k.key.clone()).collect();
                    // (Partition keys under a nondeterministic collation compare by it.)
                    if need.iter().any(|k| k.coll.is_some()) {
                        return None;
                    }
                    super::fastsort::order(n, &keys, |i, k| val(order[i], k), |i| &rows[order[i]], None)
                })
                .flatten()
            {
                order = p.into_iter().map(|j| order[j]).collect();
            } else {
                order = super::pgsort::tuplesort(order, None, &mut cf);
            }
            if let Some(e) = cf.err {
                return Err(e);
            }
            sorted = need.iter().map(|k| k.repr.clone()).collect();
        }
        // Partitions: runs of rows whose partition keys are equal.
        let npart = need
            .iter()
            .take_while(|k| part_exprs.iter().any(|e| key_repr(e, false, false) == k.repr))
            .count();
        let pcols = plain_cols(&part_exprs, rows);
        let pvals: Vec<Value> = match pcols {
            Some(_) => Vec::new(),
            None => key_vals(&part_exprs, rows, |j| order[j], ctx)?,
        };
        let pw = part_exprs.len();
        let pkeys: Vec<&NeedKey> = need.iter().take(npart).collect();
        // (Each partition key's comparison, found once rather than per row.)
        let pk: Vec<Option<&NeedKey>> = part_exprs
            .iter()
            .map(|e| {
                let r = key_repr(e, false, false);
                pkeys.iter().find(|k| k.repr == r).copied()
            })
            .collect();
        // (Rows at positions `a` and `b` of the order.)
        let same_part = |a: usize, b: usize| -> Result<bool> {
            for (i, k) in pk.iter().enumerate() {
                let (x, y) = (
                    key_at(&pcols, rows, &pvals, pw, order[a], a, i),
                    key_at(&pcols, rows, &pvals, pw, order[b], b, i),
                );
                let o = match k {
                    Some(k) => cmp_need(x, y, k, ctx)?,
                    None => match (x, y) {
                        (Value::Text(a), Value::Text(b)) if part_exprs[i].is_bpchar() => {
                            crate::types::text::bpchar_trim(a).cmp(crate::types::text::bpchar_trim(b))
                        }
                        _ => x.cmp_total(y),
                    },
                };
                if o != Ordering::Equal {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        // (Each partition a run of the order's positions.)
        let mut parts: Vec<std::ops::Range<usize>> = Vec::new();
        for p in 0..order.len() {
            if p == 0 || !same_part(p - 1, p)? {
                parts.push(p..p);
            }
            parts.last_mut().unwrap().end = p + 1;
        }
        // (The window's calls share its ORDER BY: its keys found once.)
        let okeys = OKeys::of(&call0.order_by, rows, ctx)?;
        // (Each partition's peer groups, found by its first call: the window's calls share
        // its ORDER BY.)
        let mut peers: Vec<Option<Vec<(usize, usize)>>> = vec![None; parts.len()];
        for &ci in &calls_of {
            let call = &calls[ci];
            // (Call ci's results: its column of them, row i's at i.)
            let out = &mut results[ci * n..(ci + 1) * n];
            let at_place = frame_value_at_place(call);
            for (range, pp) in parts.iter().zip(peers.iter_mut()) {
                let part = &order[range.clone()];
                if pp.is_none() {
                    *pp = Some(peer_groups(part, &okeys, &call.order_by, ctx)?);
                }
                if at_place {
                    frame_values(call, rows, &okeys, part, pp.as_deref().unwrap_or_default(), out, ctx)?;
                } else {
                    compute_partition(call, rows, &okeys, part, pp.as_deref().unwrap_or_default(), out, ctx)?;
                }
            }
        }
        if let Some(st) = store.as_deref_mut() {
            let w = Win { si, calls: &calls_of, done: &done, order: &order, parts: &parts, peers: &peers, okeys: &okeys };
            count_store(st, &w, calls, rows, results, ctx)?;
        }
        done.extend_from_slice(&calls_of);
        first = false;
    }
    Ok(order)
}

/// One window of `run_windows`, as `count_store` reads it.
struct Win<'a> {
    /// Its place among the WindowAggs (bottom first), its calls, and those below it.
    si: usize,
    calls: &'a [usize],
    done: &'a [usize],
    order: &'a [usize],
    parts: &'a [std::ops::Range<usize>],
    peers: &'a [Option<Vec<(usize, usize)>>],
    okeys: &'a OKeys<'a>,
}

/// A lag / lead / nth_value offset that is a constant (get_fn_expr_arg_stable), else None.
fn const_offset(call: &WindowCall, arg: usize, default: Option<i64>) -> Option<i64> {
    match call.args.get(arg) {
        None => default,
        Some(crate::sql::expr::Expr::Const(v, _)) => v.as_i64(),
        Some(_) => None,
    }
}

/// EXPLAIN ANALYZE: window `w`'s tuplestore over its partitions (`workmem::WinStore`):
/// before each row's trim, the rows nodeWindowAgg.c has spooled (spool_tuples: to the frame
/// tail an aggregate or a frame pointer reads one past, the whole partition for a row count)
/// and the oldest of its read pointers (the current row, the frame head and tail pointers,
/// the aggregates' and each function's mark).
fn count_store(st: &mut Stores, w: &Win, calls: &[WindowCall], rows: &[Row], results: &[Value], ctx: &ExecCtx) -> Result<()> {
    use crate::sql::plan::Frame;
    let frameless = |c: &WindowCall| {
        matches!(
            c.func,
            WinFunc::Builtin(WinKind::RowNumber | WinKind::Rank | WinKind::DenseRank | WinKind::PercentRank | WinKind::CumeDist | WinKind::Ntile)
        )
    };
    // (optimize_window_clauses: functions that ignore the frame get ROWS UNBOUNDED PRECEDING.)
    let mut wc = calls[w.calls[0]].clone();
    if w.calls.iter().all(|&c| frameless(&calls[c])) {
        wc.frame = Frame {
            unit: FrameUnit::Rows,
            start: FrameBound::UnboundedPreceding,
            end: FrameBound::CurrentRow,
            exclude: FrameExclude::NoOthers,
            between: false,
        };
    }
    let f = wc.frame.clone();
    let ordered = !wc.order_by.is_empty();
    let ranged = f.unit != FrameUnit::Rows;
    let offset = |b: &FrameBound| matches!(b, FrameBound::Preceding(_) | FrameBound::Following(_));
    let head_ptr = ranged && (matches!(f.start, FrameBound::CurrentRow) && ordered || offset(&f.start));
    let tail_ptr = ranged && (matches!(f.end, FrameBound::CurrentRow) && ordered || offset(&f.end));
    let excl = f.exclude != FrameExclude::NoOthers;
    let aggs = w.calls.iter().any(|&c| matches!(calls[c].func, WinFunc::Agg(_)));
    let agg_mark = aggs && (!matches!(f.start, FrameBound::UnboundedPreceding) || excl);
    let builtins: Vec<(WinKind, &WindowCall)> = w
        .calls
        .iter()
        .filter_map(|&c| match &calls[c].func {
            WinFunc::Builtin(k) => Some((*k, &calls[c])),
            WinFunc::Agg(_) => None,
        })
        .collect();
    while st.wins.len() <= w.si {
        st.wins.push(super::workmem::WinStore::new(super::workmem::work_mem(ctx), !builtins.is_empty() || agg_mark));
    }
    let keep = st.keep.clone();
    let kept = |c: usize| keep.as_ref().is_none_or(|k| k.get(c).copied().unwrap_or(false));
    let mut types: Vec<DataType> = st.types.iter().enumerate().filter(|(c, _)| kept(*c)).map(|(_, t)| t.clone()).collect();
    types.extend(w.done.iter().map(|&d| calls[d].ty.clone()));
    let offsets = (
        offset(&f.start).then(|| match &f.start {
            FrameBound::Preceding(e) | FrameBound::Following(e) => offset_value(e, ctx, f.unit, true),
            _ => unreachable!(),
        }).transpose()?,
        offset(&f.end).then(|| match &f.end {
            FrameBound::Preceding(e) | FrameBound::Following(e) => offset_value(e, ctx, f.unit, false),
            _ => unreachable!(),
        }).transpose()?,
    );
    let n = rows.len();
    for (range, pp) in w.parts.iter().zip(w.peers) {
        let part = &w.order[range.clone()];
        let m = part.len();
        let peers = pp.as_deref().unwrap_or_default();
        let tlens: Vec<i64> = part
            .iter()
            .map(|&i| {
                let mut vals: Vec<Value> = rows[i].iter().enumerate().filter(|(c, _)| kept(*c)).map(|(_, v)| v.clone()).collect();
                vals.extend(w.done.iter().map(|&d| results[d * n + i].clone()));
                super::workmem::minimal_tuple_len(&vals, &types, ctx)
            })
            .collect();
        let frames: Vec<(usize, usize)> = if FrameSearch::takes(&wc) {
            let mut fs = FrameSearch::new(&wc, part, peers, w.okeys, &offsets);
            (0..m).map(|r| fs.at(r, ctx)).collect::<Result<_>>()?
        } else {
            (0..m).map(|r| frame_of(&wc, r, m, peers, part, w.okeys, &offsets, ctx)).collect::<Result<_>>()?
        };
        // (update_frametailpos: what it spools for row r.)
        let tail_spool = |r: usize| match &f.end {
            FrameBound::UnboundedFollowing => m,
            FrameBound::CurrentRow if !ranged => r + 1,
            FrameBound::CurrentRow if !ordered => m,
            FrameBound::Preceding(_) | FrameBound::Following(_) if !ranged => frames[r].1,
            _ => frames[r].1 + 1,
        };
        let (mut spool, mut oldest) = (vec![0usize; m], vec![0usize; m]);
        let mut marks = vec![0usize; builtins.len()];
        for r in 0..m {
            let (s, e) = frames[r];
            let (mut sp, mut old) = (r + 1, r + 1);
            if tail_ptr {
                sp = sp.max(tail_spool(r));
                old = old.min(e + 1);
            }
            if head_ptr {
                old = old.min(s + 1);
            }
            if aggs {
                // (The aggregates read rows up to one past the frame's end.)
                sp = sp.max(e + 1);
                old = old.min((e + 1).min(m));
                if agg_mark {
                    old = old.min(s);
                }
            }
            for ((kind, c), mark) in builtins.iter().zip(marks.iter_mut()) {
                let mut set = |p: usize| *mark = (*mark).max(p);
                match kind {
                    WinKind::RowNumber | WinKind::Rank | WinKind::DenseRank => set(r),
                    WinKind::PercentRank | WinKind::CumeDist => {
                        sp = m;
                        set(r);
                    }
                    WinKind::Ntile => sp = m,
                    WinKind::Lag | WinKind::Lead => {
                        if let Some(k) = const_offset(c, 1, Some(1)) {
                            let t = if *kind == WinKind::Lag { r as i64 - k } else { r as i64 + k };
                            sp = sp.max((t + 1).clamp(0, m as i64) as usize);
                            if (0..m as i64).contains(&t) {
                                set(t as usize);
                            }
                        }
                    }
                    WinKind::FirstValue => {
                        sp = sp.max(s + 1);
                        if s < e {
                            set(s);
                        }
                    }
                    WinKind::LastValue => {
                        sp = sp.max(tail_spool(r));
                        if s < e {
                            set(if excl { s } else { e - 1 });
                        }
                    }
                    WinKind::NthValue => {
                        if let Some(n) = const_offset(c, 1, None).filter(|n| *n > 0) {
                            let a = s + n as usize - 1;
                            sp = sp.max(a + 1);
                            if a < e {
                                set(if excl { s } else { a });
                            }
                        }
                    }
                }
                old = old.min(*mark);
            }
            spool[r] = sp.min(m);
            oldest[r] = old;
        }
        st.wins[w.si].partition(&tlens, |r| spool[r], |r| oldest[r]);
    }
    Ok(())
}

fn cmp_keys(a: &[Value], b: &[Value], keys: &[SortKey], ctx: &ExecCtx) -> Result<Ordering> {
    for (i, k) in keys.iter().enumerate() {
        let o = compare_values(&a[i], &b[i], k, ctx)?;
        if o != Ordering::Equal {
            return Ok(o);
        }
    }
    Ok(Ordering::Equal)
}


/// Peer group boundaries: for each position, [start, end) of its peers.
fn peer_groups(
    part: &[usize],
    okeys: &OKeys,
    keys: &[SortKey],
    ctx: &ExecCtx,
) -> Result<Vec<(usize, usize)>> {
    let m = part.len();
    let mut out = vec![(0, 0); m];
    let mut i = 0;
    while i < m {
        let mut j = i + 1;
        while j < m && cmp_keys(&okeys[part[i]], &okeys[part[j]], keys, ctx)? == Ordering::Equal {
            j += 1;
        }
        for item in out.iter_mut().take(j).skip(i) {
            *item = (i, j);
        }
        i = j;
    }
    Ok(out)
}

pub(super) fn offset_value(
    e: &crate::sql::expr::Expr,
    ctx: &ExecCtx,
    unit: FrameUnit,
    start: bool,
) -> Result<Value> {
    let which = if start { "starting" } else { "ending" };
    let v = eval(e, &[], ctx)?;
    if v.is_null() {
        return Err(Error::new(
            code::NULL_VALUE_NOT_ALLOWED,
            format!("frame {which} offset must not be null"),
        ));
    }
    // RANGE offsets are checked by the in_range functions, when used.
    if unit != FrameUnit::Range && v.as_i64().is_some_and(|k| k < 0) {
        return Err(Error::new(
            code::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
            format!("frame {which} offset must not be negative"),
        ));
    }
    Ok(v)
}

fn invalid_size() -> Error {
    Error::new(
        code::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "invalid preceding or following size in window function",
    )
}

/// The btree in_range support functions: whether `val` is <= (`less`) or >= `base` ∓ `off`
/// (`sub`: minus), with their treatment of NaN and infinities.
fn in_range(
    val: &Value,
    base: &Value,
    off: &Value,
    sub: bool,
    less: bool,
    ctx: &ExecCtx,
) -> Result<bool> {
    use crate::types::datetime as dt;
    let pick = |o: Ordering| if less { o != Ordering::Greater } else { o != Ordering::Less };
    let timestamps = |val: i64, base: i64, iv: &Interval, tz: bool| -> Result<bool> {
        if iv.cmp_key() < 0 {
            return Err(invalid_size());
        }
        if iv.is_pos_inf() && (if sub { base == dt::TS_POS_INF } else { base == dt::TS_NEG_INF })
        {
            return Ok(true);
        }
        let iv = if sub { dt::interval_neg(iv)? } else { *iv };
        let sum = if tz {
            dt::tstz_add_interval(base, &iv, &ctx.fmt().tz)?
        } else {
            dt::ts_add_interval(base, &iv)?
        };
        Ok(pick(val.cmp(&sum)))
    };
    Ok(match (val, base, off) {
        (Value::Float4(_) | Value::Float8(_), _, _) => {
            let (v, b, o) = (
                val.as_f64().unwrap_or(0.0),
                base.as_f64().unwrap_or(0.0),
                off.as_f64().unwrap_or(0.0),
            );
            if o.is_nan() || o < 0.0 {
                return Err(invalid_size());
            }
            if v.is_nan() {
                return Ok(b.is_nan() || !less);
            }
            if b.is_nan() {
                return Ok(less);
            }
            if o.is_infinite() && b.is_infinite() && (if sub { b > 0.0 } else { b < 0.0 }) {
                return Ok(true);
            }
            let sum = if sub { b - o } else { b + o };
            if less { v <= sum } else { v >= sum }
        }
        (Value::Numeric(v), Value::Numeric(b), _) => {
            let o = match off {
                Value::Numeric(o) => (**o).clone(),
                o => Numeric::from_i64(o.as_i64().unwrap_or(0)),
            };
            if o.is_nan() || o.is_negative() {
                return Err(invalid_size());
            }
            if v.is_nan() {
                return Ok(b.is_nan() || !less);
            }
            if b.is_nan() {
                return Ok(less);
            }
            if matches!(o, Numeric::PosInf)
                && (if sub { matches!(**b, Numeric::PosInf) } else { matches!(**b, Numeric::NegInf) })
            {
                return Ok(true);
            }
            let sum = if sub { b.sub(&o) } else { b.add(&o) };
            pick((**v).cmp(&sum))
        }
        (Value::Interval(v), Value::Interval(b), Value::Interval(o)) => {
            if o.cmp_key() < 0 {
                return Err(invalid_size());
            }
            if o.is_pos_inf() && (if sub { b.is_pos_inf() } else { b.is_neg_inf() }) {
                return Ok(true);
            }
            let sum = if sub { dt::interval_sub(b, o)? } else { dt::interval_add(b, o)? };
            pick(v.cmp(&sum))
        }
        (Value::Timestamp(v), Value::Timestamp(b), Value::Interval(o)) => {
            timestamps(*v, *b, o, false)?
        }
        (Value::Timestamptz(v), Value::Timestamptz(b), Value::Interval(o)) => {
            timestamps(*v, *b, o, true)?
        }
        (Value::Date(v), Value::Date(b), Value::Interval(o)) => {
            let ts = |d: i32| match d {
                dt::DATE_NEG_INF => dt::TS_NEG_INF,
                dt::DATE_POS_INF => dt::TS_POS_INF,
                d => d as i64 * crate::types::value::USECS_PER_DAY,
            };
            timestamps(ts(*v), ts(*b), o, false)?
        }
        (Value::Time(v), Value::Time(b), Value::Interval(o)) => {
            // Only the time part counts (no wraparound); +infinity overflows.
            if o.micros < 0 {
                return Err(invalid_size());
            }
            let sum = if sub {
                b - o.micros
            } else {
                match b.checked_add(o.micros) {
                    Some(x) => x,
                    None => return Ok(less),
                }
            };
            pick(v.cmp(&sum))
        }
        (Value::Timetz(v, vz), Value::Timetz(b, bz), Value::Interval(o)) => {
            if o.micros < 0 {
                return Err(invalid_size());
            }
            let sum = if sub {
                b - o.micros
            } else {
                match b.checked_add(o.micros) {
                    Some(x) => x,
                    None => return Ok(less),
                }
            };
            pick(Value::Timetz(*v, *vz).cmp_total(&Value::Timetz(sum, *bz)))
        }
        _ => {
            // Integers (the offset as int8; no overflow in i128).
            let (v, b, o) = (
                val.as_i64().unwrap_or(0) as i128,
                base.as_i64().unwrap_or(0) as i128,
                off.as_i64().unwrap_or(0) as i128,
            );
            if o < 0 {
                return Err(invalid_size());
            }
            let sum = if sub { b - o } else { b + o };
            if less { v <= sum } else { v >= sum }
        }
    })
}

/// Frame [start, end) for position `i`, plus excluded positions.
#[allow(clippy::too_many_arguments)]
fn frame_of(
    call: &WindowCall,
    i: usize,
    m: usize,
    peers: &[(usize, usize)],
    part: &[usize],
    okeys: &OKeys,
    offsets: &(Option<Value>, Option<Value>),
    ctx: &ExecCtx,
) -> Result<(usize, usize)> {
    let f = &call.frame;
    let bound = |b: &FrameBound, off: &Option<Value>, is_start: bool| -> Result<usize> {
        Ok(match b {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::UnboundedFollowing => m,
            FrameBound::CurrentRow => match f.unit {
                FrameUnit::Rows => {
                    if is_start {
                        i
                    } else {
                        i + 1
                    }
                }
                _ => {
                    if is_start {
                        peers[i].0
                    } else {
                        peers[i].1
                    }
                }
            },
            FrameBound::Preceding(_) | FrameBound::Following(_) => {
                let off = off.as_ref().unwrap();
                let preceding = matches!(b, FrameBound::Preceding(_));
                match f.unit {
                    FrameUnit::Rows => {
                        let k = off.as_i64().unwrap_or(0).max(0) as usize;
                        let pos = if preceding {
                            i.saturating_sub(k)
                        } else {
                            (i + k).min(m)
                        };
                        let pos = if preceding && k > i { 0 } else { pos };
                        if is_start {
                            pos.min(m)
                        } else {
                            (if preceding && k > i { 0 } else { pos + 1 }).min(m)
                        }
                    }
                    FrameUnit::Groups => {
                        // Count peer groups.
                        let k = off.as_i64().unwrap_or(0).max(0) as usize;
                        let mut starts = Vec::new();
                        let mut p = 0;
                        while p < m {
                            starts.push(p);
                            p = peers[p].1;
                        }
                        let g = starts.iter().position(|s| *s == peers[i].0).unwrap_or(0);
                        let target = if preceding {
                            g as i128 - k as i128
                        } else {
                            g as i128 + k as i128
                        };
                        if is_start {
                            if target < 0 {
                                0
                            } else if target >= starts.len() as i128 {
                                m
                            } else {
                                starts[target as usize]
                            }
                        } else if target < 0 {
                            0
                        } else if target >= starts.len() as i128 {
                            m
                        } else {
                            peers[starts[target as usize]].1
                        }
                    }
                    FrameUnit::Range => {
                        // nodeWindowAgg: the head is the first row that satisfies in_range
                        // (>= current ± offset), the tail the first after it that doesn't
                        // (<=); NULLs place by NULLS FIRST / LAST alone.
                        let key = call.order_by.first();
                        let (desc, nulls_first) =
                            key.map_or((false, false), |k| (k.desc, k.nulls_first));
                        let cur = &okeys[part[i]][0];
                        let (mut sub, mut less) = (preceding, !is_start);
                        if desc {
                            sub = !sub;
                            less = !less;
                        }
                        let mut p = 0;
                        while p < m {
                            let v = &okeys[part[p]][0];
                            let stop = if v.is_null() || cur.is_null() {
                                if is_start {
                                    if nulls_first {
                                        !v.is_null() || cur.is_null()
                                    } else {
                                        v.is_null() || !cur.is_null()
                                    }
                                } else if nulls_first {
                                    !v.is_null()
                                } else {
                                    !cur.is_null()
                                }
                            } else {
                                in_range(v, cur, off, sub, less, ctx)? == is_start
                            };
                            if stop {
                                break;
                            }
                            p += 1;
                        }
                        p
                    }
                }
            }
        })
    };
    let s = bound(&f.start, &offsets.0, true)?;
    let e = bound(&f.end, &offsets.1, false)?;
    Ok((s, e.max(s)))
}

/// `frame_of`'s test for a RANGE offset bound, for a streamed partition (`winstream`): whether
/// the row whose ORDER BY value is `v` is where the bound of the current row (value `cur`)
/// stops (the head: the first row in range; the tail: the first row after it), `key` the
/// window's ORDER BY.
pub(super) fn range_stop(v: &Value, cur: &Value, off: &Value, preceding: bool, is_start: bool, key: &SortKey, ctx: &ExecCtx) -> Result<bool> {
    let (mut sub, mut less) = (preceding, !is_start);
    if key.desc {
        sub = !sub;
        less = !less;
    }
    Ok(if v.is_null() || cur.is_null() {
        if is_start {
            if key.nulls_first { !v.is_null() || cur.is_null() } else { v.is_null() || !cur.is_null() }
        } else if key.nulls_first {
            !v.is_null()
        } else {
            !cur.is_null()
        }
    } else {
        in_range(v, cur, off, sub, less, ctx)? == is_start
    })
}

/// A partition's frames for a RANGE or GROUPS frame with an offset bound, found as
/// nodeWindowAgg.c's update_frameheadpos / update_frametailpos find them: each such bound a
/// pointer moving forward as the current row does (RANGE: to where `range_stop` stops, from
/// where the previous row's stopped; GROUPS: a peer group at a time), O(1) a row on average
/// where `frame_of` looks from the partition's start. Rows are asked in order; the frames are
/// `frame_of`'s (its bounds move forward as the current row does, the partition being sorted
/// on the ORDER BY value that `in_range` compares).
struct FrameSearch<'a> {
    call: &'a WindowCall,
    part: &'a [usize],
    peers: &'a [(usize, usize)],
    okeys: &'a OKeys<'a>,
    offsets: &'a (Option<Value>, Option<Value>),
    /// The current row's peer group: its number and the row it starts at.
    group: (usize, usize),
    /// The head's and the tail's pointers: a position (RANGE), or a peer group's number and
    /// first row (GROUPS).
    ptrs: [(usize, usize); 2],
}

impl<'a> FrameSearch<'a> {
    /// A frame `frame_of` would look for from the partition's start each row.
    fn takes(call: &WindowCall) -> bool {
        let f = &call.frame;
        let offset = |b: &FrameBound| matches!(b, FrameBound::Preceding(_) | FrameBound::Following(_));
        match f.unit {
            FrameUnit::Rows => false,
            FrameUnit::Range => !call.order_by.is_empty() && (offset(&f.start) || offset(&f.end)),
            FrameUnit::Groups => offset(&f.start) || offset(&f.end),
        }
    }

    fn new(
        call: &'a WindowCall,
        part: &'a [usize],
        peers: &'a [(usize, usize)],
        okeys: &'a OKeys<'a>,
        offsets: &'a (Option<Value>, Option<Value>),
    ) -> Self {
        FrameSearch { call, part, peers, okeys, offsets, group: (0, 0), ptrs: [(0, 0); 2] }
    }

    /// Row `i`'s frame [start, end), as `frame_of` gives it.
    fn at(&mut self, i: usize, ctx: &ExecCtx) -> Result<(usize, usize)> {
        let call = self.call;
        let f = &call.frame;
        if f.unit == FrameUnit::Groups {
            // (The current row's peer group, counted on from the last row asked.)
            while self.group.1 < self.peers[i].0 {
                self.group = (self.group.0 + 1, self.peers[self.group.1].1);
            }
        }
        let s = self.bound(0, &f.start, i, ctx)?;
        let e = self.bound(1, &f.end, i, ctx)?;
        Ok((s, e.max(s)))
    }

    fn bound(&mut self, which: usize, b: &FrameBound, i: usize, ctx: &ExecCtx) -> Result<usize> {
        let m = self.part.len();
        let is_start = which == 0;
        Ok(match b {
            FrameBound::UnboundedPreceding => 0,
            FrameBound::UnboundedFollowing => m,
            FrameBound::CurrentRow => {
                if is_start {
                    self.peers[i].0
                } else {
                    self.peers[i].1
                }
            }
            FrameBound::Preceding(_) | FrameBound::Following(_) => {
                let off = if is_start { &self.offsets.0 } else { &self.offsets.1 };
                let off = off.as_ref().expect("an offset bound's value");
                let preceding = matches!(b, FrameBound::Preceding(_));
                if self.call.frame.unit == FrameUnit::Groups {
                    let k = off.as_i64().unwrap_or(0).max(0) as usize;
                    let g = self.group.0 as i128;
                    let target = if preceding { g - k as i128 } else { g + k as i128 };
                    if target < 0 {
                        return Ok(0);
                    }
                    // (The pointer on to group `target`'s first row, or past the last.)
                    let p = &mut self.ptrs[which];
                    while (p.0 as i128) < target && p.1 < m {
                        *p = (p.0 + 1, self.peers[p.1].1);
                    }
                    if p.1 >= m {
                        m
                    } else if is_start {
                        p.1
                    } else {
                        self.peers[p.1].1
                    }
                } else {
                    let key = &self.call.order_by[0];
                    let cur = &self.okeys[self.part[i]][0];
                    let p = &mut self.ptrs[which].0;
                    while *p < m && !range_stop(&self.okeys[self.part[*p]][0], cur, off, preceding, is_start, key, ctx)? {
                        *p += 1;
                    }
                    *p
                }
            }
        })
    }
}

fn excluded(call: &WindowCall, i: usize, p: usize, peers: &[(usize, usize)]) -> bool {
    match call.frame.exclude {
        FrameExclude::NoOthers => false,
        FrameExclude::CurrentRow => p == i,
        FrameExclude::Group => p >= peers[i].0 && p < peers[i].1,
        FrameExclude::Ties => p != i && p >= peers[i].0 && p < peers[i].1,
    }
}

fn compute_partition(
    call: &WindowCall,
    rows: &[Row],
    okeys: &OKeys,
    part: &[usize],
    peers: &[(usize, usize)],
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let m = part.len();
    let offsets = (
        match &call.frame.start {
            FrameBound::Preceding(e) | FrameBound::Following(e) => {
                Some(offset_value(e, ctx, call.frame.unit, true)?)
            }
            _ => None,
        },
        match &call.frame.end {
            FrameBound::Preceding(e) | FrameBound::Following(e) => {
                Some(offset_value(e, ctx, call.frame.unit, false)?)
            }
            _ => None,
        },
    );
    if FrameSearch::takes(call) {
        return searched_partition(call, rows, okeys, part, peers, &offsets, out, ctx);
    }
    let frame = |i: usize| frame_of(call, i, m, peers, part, okeys, &offsets, ctx);
    partition_with(call, rows, part, peers, frame, out, ctx)
}

/// `compute_partition` for a RANGE or GROUPS frame with an offset bound: each row's frame from
/// a `FrameSearch` (`frame_of` looks for those bounds from the partition's start each row:
/// quadratic in the partition).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn searched_partition(
    call: &WindowCall,
    rows: &[Row],
    okeys: &OKeys,
    part: &[usize],
    peers: &[(usize, usize)],
    offsets: &(Option<Value>, Option<Value>),
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let mut fs = FrameSearch::new(call, part, peers, okeys, offsets);
    partition_with(call, rows, part, peers, |i| fs.at(i, ctx), out, ctx)
}

/// `compute_partition`'s functions over a partition, row `i`'s frame from `frame` (asked in
/// order of the rows, as nodeWindowAgg.c moves its frame pointers).
#[inline(always)]
fn partition_with(
    call: &WindowCall,
    rows: &[Row],
    part: &[usize],
    peers: &[(usize, usize)],
    mut frame: impl FnMut(usize) -> Result<(usize, usize)>,
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let m = part.len();
    match &call.func {
        WinFunc::Builtin(kind) => {
            let mut dense = 0i64;
            let mut last_group = usize::MAX;
            for i in 0..m {
                let r = &rows[part[i]];
                if peers[i].0 != last_group {
                    dense += 1;
                    last_group = peers[i].0;
                }
                let v = match kind {
                    WinKind::RowNumber => Value::Int8(i as i64 + 1),
                    WinKind::Rank => Value::Int8(peers[i].0 as i64 + 1),
                    WinKind::DenseRank => Value::Int8(dense),
                    WinKind::PercentRank => Value::Float8(if m <= 1 {
                        0.0
                    } else {
                        peers[i].0 as f64 / (m - 1) as f64
                    }),
                    WinKind::CumeDist => Value::Float8(peers[i].1 as f64 / m as f64),
                    WinKind::Ntile => {
                        let k = eval(&call.args[0], r, ctx)?;
                        if k.is_null() {
                            Value::Null
                        } else {
                            let k = k.as_i64().unwrap_or(0);
                            if k <= 0 {
                                return Err(Error::new(
                                    code::INVALID_ARGUMENT_FOR_NTILE,
                                    "argument of ntile must be greater than zero",
                                ));
                            }
                            let k = k as usize;
                            let base = m / k;
                            let extra = m % k;
                            // The first `extra` buckets have base+1 rows.
                            let bucket = if i < extra * (base + 1) {
                                i / (base + 1)
                            } else {
                                extra + (i - extra * (base + 1)) / base.max(1)
                            };
                            Value::Int8(bucket as i64 + 1)
                        }
                    }
                    WinKind::Lag | WinKind::Lead => {
                        let off = match call.args.get(1) {
                            Some(e) => match eval(e, r, ctx)? {
                                Value::Null => {
                                    out[part[i]] = Value::Null;
                                    continue;
                                }
                                v => v.as_i64().unwrap_or(1),
                            },
                            None => 1,
                        };
                        let target = if *kind == WinKind::Lag {
                            i as i64 - off
                        } else {
                            i as i64 + off
                        };
                        if call.ignore_nulls {
                            // Count only non-null values.
                            let step: i64 = if (*kind == WinKind::Lag) == (off >= 0) {
                                -1
                            } else {
                                1
                            };
                            let mut need = off.abs();
                            let mut p = i as i64;
                            let mut found = None;
                            if need == 0 {
                                found = Some(i);
                            }
                            while need > 0 {
                                p += step;
                                if p < 0 || p >= m as i64 {
                                    break;
                                }
                                let v = eval(&call.args[0], &rows[part[p as usize]], ctx)?;
                                if !v.is_null() {
                                    need -= 1;
                                    if need == 0 {
                                        found = Some(p as usize);
                                    }
                                }
                            }
                            match found {
                                Some(p) => eval(&call.args[0], &rows[part[p]], ctx)?,
                                None => match call.args.get(2) {
                                    Some(d) => eval(d, r, ctx)?,
                                    None => Value::Null,
                                },
                            }
                        } else if target >= 0 && (target as usize) < m {
                            eval(&call.args[0], &rows[part[target as usize]], ctx)?
                        } else {
                            match call.args.get(2) {
                                Some(d) => eval(d, r, ctx)?,
                                None => Value::Null,
                            }
                        }
                    }
                    WinKind::FirstValue | WinKind::LastValue | WinKind::NthValue => {
                        // (WinGetFuncArgInFrame: the frame's rows read from the end it counts
                        // from, until the one it wants; nth_value's argument read first.)
                        let mut want = 1i64;
                        if *kind == WinKind::NthValue {
                            let nth = eval(&call.args[1], r, ctx)?;
                            if nth.is_null() {
                                out[part[i]] = Value::Null;
                                continue;
                            }
                            want = nth.as_i64().unwrap_or(0);
                            if want <= 0 {
                                return Err(Error::new(
                                    code::INVALID_ARGUMENT_FOR_NTH_VALUE,
                                    "argument of nth_value must be greater than zero",
                                ));
                            }
                        }
                        let (s, e) = frame(i)?;
                        let mut found = Value::Null;
                        let mut visit = |p: usize| -> Result<bool> {
                            ctx.check()?;
                            if excluded(call, i, p, peers) {
                                return Ok(false);
                            }
                            let v = eval(&call.args[0], &rows[part[p]], ctx)?;
                            if call.ignore_nulls && v.is_null() {
                                return Ok(false);
                            }
                            want -= 1;
                            if want > 0 {
                                return Ok(false);
                            }
                            found = v;
                            Ok(true)
                        };
                        if *kind == WinKind::LastValue {
                            for p in (s..e).rev() {
                                if visit(p)? {
                                    break;
                                }
                            }
                        } else {
                            for p in s..e {
                                if visit(p)? {
                                    break;
                                }
                            }
                        }
                        found
                    }
                };
                out[part[i]] = v;
            }
        }
        WinFunc::Agg(agg)
            if !matches!(call.frame.start, FrameBound::UnboundedPreceding)
                && !agg.distinct
                && agg.order_by.is_empty()
                && !agg.args.iter().chain(&agg.filter).any(|e| e.is_volatile())
                && agg.user.as_ref().is_some_and(|u| u.moving.is_some()) =>
        {
            let mv = agg.user.as_ref().and_then(|u| u.moving.as_deref()).unwrap();
            moving_aggregate(call, agg, mv, rows, part, peers, frame, out, ctx)?;
        }
        WinFunc::Agg(agg) => {
            let incremental = matches!(call.frame.start, FrameBound::UnboundedPreceding)
                && call.frame.exclude == FrameExclude::NoOthers
                && !agg.distinct
                && agg.order_by.is_empty();
            let direct = eval_all(&agg.direct, &[], ctx)?;
            if incremental {
                let mut st = new_state(agg, direct.clone())?;
                let mut fed = 0usize;
                for i in 0..m {
                    ctx.check()?;
                    let (_, e) = frame(i)?;
                    while fed < e {
                        feed(agg, &mut st, &rows[part[fed]], ctx)?;
                        fed += 1;
                    }
                    // finish() consumes buffered state only for DISTINCT/ORDER BY (not here).
                    let v = snapshot_result(agg, &mut st, ctx)?;
                    out[part[i]] = v;
                }
            } else {
                // eval_windowaggregates: while the frame's head stays, the state goes on, the rows
                // new to the frame fed to it, and a row whose frame's end the last one's covers has
                // its result; a head that moves starts it again.
                let goes_on = call.frame.exclude == FrameExclude::NoOthers && !agg.distinct && agg.order_by.is_empty();
                let end_reuses = matches!(call.frame.end, FrameBound::UnboundedFollowing | FrameBound::CurrentRow);
                // The state to go on with: the frame's head it began at, and the first row not fed.
                let mut kept: Option<(usize, usize, super::agg::AggState)> = None;
                let mut ahead = (m > 0).then(|| frame(0));
                for i in 0..m {
                    let (s, e) = ahead.take().expect("the row's frame")?;
                    // (An error of the next row's frame is that row's.)
                    ahead = (i + 1 < m).then(|| frame(i + 1));
                    let stays = goes_on && matches!(&ahead, Some(Ok((next, _))) if *next == s);
                    let (mut st, mut upto) = match kept.take() {
                        Some((_, upto, st)) if end_reuses && s <= i && upto > i => {
                            out[part[i]] = out[part[i - 1]].clone();
                            kept = stays.then_some((s, upto, st));
                            continue;
                        }
                        Some((_, upto, st)) if upto > s => (st, upto),
                        _ => (new_state(agg, direct.clone())?, s),
                    };
                    while upto < e {
                        ctx.check()?;
                        if goes_on || !excluded(call, i, upto, peers) {
                            feed(agg, &mut st, &rows[part[upto]], ctx)?;
                        }
                        upto += 1;
                    }
                    if stays {
                        out[part[i]] = snapshot_result(agg, &mut st, ctx)?;
                        kept = Some((s, upto, st));
                    } else {
                        out[part[i]] = finish(agg, st, ctx)?;
                    }
                }
            }
        }
    }
    let _ = DataType::Bool;
    let _ = Interval::new(0, 0, 0);
    Ok(())
}

/// first_value / last_value / nth_value over frames without an exclusion, counting NULLs
/// (`frame_values`): the value is the arguments' at one row of the frame.
fn frame_value_at_place(call: &WindowCall) -> bool {
    matches!(call.func, WinFunc::Builtin(WinKind::FirstValue | WinKind::LastValue | WinKind::NthValue))
        && call.frame.exclude == FrameExclude::NoOthers
        && !call.ignore_nulls
}

/// `compute_partition` for a call `frame_value_at_place` takes: each row's value is the
/// argument at the frame's first, last or nth row (WinGetFuncArgInFrame), evaluated there
/// alone, not at every row of the frame (quadratic in the partition).
#[inline(never)]
fn frame_values(
    call: &WindowCall,
    rows: &[Row],
    okeys: &OKeys,
    part: &[usize],
    peers: &[(usize, usize)],
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let WinFunc::Builtin(kind) = &call.func else { unreachable!("a frame value call") };
    let m = part.len();
    let offset = |b: &FrameBound, start: bool| -> Result<Option<Value>> {
        match b {
            FrameBound::Preceding(e) | FrameBound::Following(e) => Ok(Some(offset_value(e, ctx, call.frame.unit, start)?)),
            _ => Ok(None),
        }
    };
    let offsets = (offset(&call.frame.start, true)?, offset(&call.frame.end, false)?);
    if FrameSearch::takes(call) {
        let mut fs = FrameSearch::new(call, part, peers, okeys, &offsets);
        return frame_values_with(call, *kind, rows, part, |i| fs.at(i, ctx), out, ctx);
    }
    frame_values_with(call, *kind, rows, part, |i| frame_of(call, i, m, peers, part, okeys, &offsets, ctx), out, ctx)
}

/// `frame_values` with row `i`'s frame from `frame`.
#[inline(always)]
fn frame_values_with(
    call: &WindowCall,
    kind: WinKind,
    rows: &[Row],
    part: &[usize],
    mut frame: impl FnMut(usize) -> Result<(usize, usize)>,
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let m = part.len();
    for i in 0..m {
        let (s, e) = frame(i)?;
        let at = match kind {
            WinKind::FirstValue => (s < e).then_some(s),
            WinKind::LastValue => (s < e).then(|| e - 1),
            _ => {
                let nth = eval(&call.args[1], &rows[part[i]], ctx)?;
                if nth.is_null() {
                    None
                } else {
                    let k = nth.as_i64().unwrap_or(0);
                    if k <= 0 {
                        return Err(Error::new(
                            code::INVALID_ARGUMENT_FOR_NTH_VALUE,
                            "argument of nth_value must be greater than zero",
                        ));
                    }
                    usize::try_from(k - 1).ok().and_then(|k| s.checked_add(k)).filter(|p| *p < e)
                }
            }
        };
        out[part[i]] = match at {
            Some(p) => eval(&call.args[0], &rows[part[p]], ctx)?,
            None => Value::Null,
        };
    }
    Ok(())
}

/// A moving aggregate's transition state (WindowStatePerAggData).
pub(super) struct MovingState {
    value: Value,
    /// transValueCount: rows aggregated and not yet removed.
    count: usize,
}

/// A user aggregate's moving-aggregate implementation (MSFUNC / MINVFUNC / MFINALFUNC /
/// MINITCOND) as eval_windowaggregates runs it: what `moving_aggregate` and a streamed
/// partition (`winstream`) both compute with. (Inlined into each: called from a second
/// place, `moving_aggregate`'s calls of them cost a fitting frame +0.9% user instructions.)
pub(super) struct Moving<'a> {
    pub agg: &'a crate::sql::plan::AggCall,
    pub mv: &'a crate::sql::plan::UserAgg,
}

impl Moving<'_> {
    /// A call `compute_partition` runs in moving-aggregate mode: a frame whose head moves, an
    /// aggregate with a moving implementation and no DISTINCT, ORDER BY or volatile input.
    pub(super) fn of(call: &WindowCall) -> Option<Moving<'_>> {
        let WinFunc::Agg(agg) = &call.func else { return None };
        if matches!(call.frame.start, FrameBound::UnboundedPreceding)
            || agg.distinct
            || !agg.order_by.is_empty()
            || agg.args.iter().chain(&agg.filter).any(|e| e.is_volatile())
        {
            return None;
        }
        let mv = agg.user.as_ref().and_then(|u| u.moving.as_deref())?;
        Some(Moving { agg, mv })
    }

    #[inline(always)]
    pub(super) fn init(&self, ctx: &ExecCtx) -> Result<MovingState> {
        Ok(MovingState {
            value: match &self.mv.init {
                Some(e) => eval(e, &[], ctx)?,
                None => Value::Null,
            },
            count: 0,
        })
    }

    /// The aggregate's inputs for a row; None when FILTERed out.
    #[inline(always)]
    fn inputs(&self, row: &Row, ctx: &ExecCtx) -> Result<Option<Vec<Value>>> {
        if let Some(f) = &self.agg.filter
            && !crate::sql::expr::eval_bool(f, row, ctx)?
        {
            return Ok(None);
        }
        Ok(Some(eval_all(&self.agg.args, row, ctx)?))
    }

    #[inline(always)]
    fn call_with(e: &crate::sql::expr::Expr, st: &Value, args: &[Value], ctx: &ExecCtx) -> Result<Value> {
        let mut r = Vec::with_capacity(args.len() + 1);
        r.push(st.clone());
        r.extend_from_slice(args);
        eval(e, &r, ctx)
    }

    #[inline(always)]
    pub(super) fn advance(&self, st: &mut MovingState, row: &Row, ctx: &ExecCtx) -> Result<()> {
        let Some(args) = self.inputs(row, ctx)? else {
            return Ok(());
        };
        if self.mv.trans_strict {
            if args.iter().any(Value::is_null) {
                return Ok(());
            }
            if st.count == 0 && st.value.is_null() {
                st.value = args.first().cloned().unwrap_or(Value::Null);
                st.count = 1;
                return Ok(());
            }
            if st.value.is_null() {
                return Ok(());
            }
        }
        st.count += 1;
        let v = Self::call_with(&self.mv.trans, &st.value, &args, ctx)?;
        if v.is_null() {
            return Err(Error::new(
                code::NULL_VALUE_NOT_ALLOWED,
                "moving-aggregate transition function must not return null",
            ));
        }
        st.value = v;
        Ok(())
    }

    /// advance_windowaggregate_base: false when the inverse transition can't remove the row.
    #[inline(always)]
    pub(super) fn remove(&self, st: &mut MovingState, row: &Row, ctx: &ExecCtx) -> Result<bool> {
        let Some(args) = self.inputs(row, ctx)? else {
            return Ok(true);
        };
        let (inv, inv_strict) = self.mv.inverse.as_ref().expect("inverse transition");
        if *inv_strict && args.iter().any(Value::is_null) {
            return Ok(true);
        }
        if st.value.is_null() {
            return Err(crate::error::internal(
                "aggregate transition value is NULL before inverse transition",
            ));
        }
        if st.count == 1 {
            *st = self.init(ctx)?;
            return Ok(true);
        }
        let v = Self::call_with(inv, &st.value, &args, ctx)?;
        if v.is_null() {
            return Ok(false);
        }
        st.count -= 1;
        st.value = v;
        Ok(true)
    }

    #[inline(always)]
    pub(super) fn finalize(&self, st: &MovingState, ctx: &ExecCtx) -> Result<Value> {
        match &self.mv.final_ {
            Some(_) if self.mv.final_strict && st.value.is_null() => Ok(Value::Null),
            Some(f) => eval(f, std::slice::from_ref(&st.value), ctx),
            None => Ok(st.value.clone()),
        }
    }
}

/// eval_windowaggregates for a user aggregate in moving-aggregate mode: rows leaving the
/// frame head are removed with the inverse transition (a NULL from it, or removing the last
/// row, restarts the aggregation).
#[allow(clippy::too_many_arguments)]
fn moving_aggregate(
    call: &WindowCall,
    agg: &crate::sql::plan::AggCall,
    mv: &crate::sql::plan::UserAgg,
    rows: &[Row],
    part: &[usize],
    peers: &[(usize, usize)],
    mut frame: impl FnMut(usize) -> Result<(usize, usize)>,
    out: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let m = part.len();
    let mova = Moving { agg, mv };
    let init = |ctx: &ExecCtx| mova.init(ctx);
    let advance = |st: &mut MovingState, row: &Row| mova.advance(st, row, ctx);
    let remove = |st: &mut MovingState, row: &Row| mova.remove(st, row, ctx);
    let finalize = |st: &MovingState| mova.finalize(st, ctx);
    let exclusion = call.frame.exclude != FrameExclude::NoOthers;
    let end_reuses = matches!(
        call.frame.end,
        FrameBound::UnboundedFollowing | FrameBound::CurrentRow
    );
    let mut st = init(ctx)?;
    let (mut base, mut upto) = (0usize, 0usize);
    let mut result = Value::Null;
    for i in 0..m {
        let (head, tail) = frame(i)?;
        // The frame is the previous row's: its result stands.
        if i > 0 && base == head && end_reuses && !exclusion && base <= i && upto > i {
            out[part[i]] = result.clone();
            continue;
        }
        let mut restart = i == 0 || exclusion || upto <= head;
        while !restart && base < head {
            if !remove(&mut st, &rows[part[base]])? {
                restart = true;
            }
            base += 1;
        }
        base = head;
        if restart {
            st = init(ctx)?;
            upto = head;
        }
        while upto < m {
            if upto >= tail {
                break;
            }
            if !excluded(call, i, upto, peers) {
                advance(&mut st, &rows[part[upto]])?;
            }
            upto += 1;
        }
        result = finalize(&st)?;
        out[part[i]] = result.clone();
    }
    Ok(())
}

/// Result of an unbuffered aggregate state without consuming it.
fn snapshot_result(
    agg: &crate::sql::plan::AggCall,
    st: &mut super::agg::AggState,
    ctx: &ExecCtx,
) -> Result<Value> {
    super::agg::peek(agg, st, ctx)
}

/// The collations partitioning keys carry (as a COLLATE the binder put on them).
fn partition_collations(
    keys: &[crate::sql::expr::Expr],
    ctx: &ExecCtx,
) -> Vec<Option<std::sync::Arc<crate::types::collation::Collation>>> {
    let mut cat = None;
    keys.iter()
        .map(|k| match k {
            crate::sql::expr::Expr::Collate(_, name, _) => {
                let cat = cat.get_or_insert_with(|| ctx.catalog());
                crate::types::collation::by_name(cat, name).filter(|c| !c.bytewise())
            }
            // Composites by their fields' collations.
            k if k.ty().holds_composite() => {
                let cat = cat.get_or_insert_with(|| ctx.catalog());
                crate::types::collation::for_type(cat, &k.ty())
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;

    fn session() -> (tempfile::TempDir, std::sync::Arc<Engine>, Session) {
        let dir = tempfile::tempdir().unwrap();
        let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "window-test").unwrap();
        s.query(
            "CREATE TABLE w (i int, g int, h int, r float8, pad text);
             ALTER TABLE w ALTER pad SET STORAGE PLAIN;
             INSERT INTO w SELECT k, k % 3, nullif(k / 4, 2), CASE k WHEN 5 THEN 'NaN' WHEN 6 THEN 'Infinity' WHEN 7 THEN '-Infinity' ELSE k / 3::float8 END,
               repeat('x', 6000) FROM generate_series(1, 24) k;
             CREATE SEQUENCE seq",
        )
        .unwrap();
        (dir, eng, s)
    }

    fn rows(s: &mut Session, sql: &str) -> String {
        match s.query(sql) {
            Ok(r) => format!("{:?}", r.last().unwrap().rows),
            Err(e) => format!("{} {}", e.code, e.message),
        }
    }

    /// A partition computed at once and one streamed past work_mem give the same results and
    /// run a volatile argument as often, whatever the frame: with its end before its start,
    /// peers, NULL and NaN keys, and an exclusion.
    #[test]
    fn a_partition_streamed_gives_what_it_does_at_once() {
        let (_dir, eng, mut s) = session();
        let bounds = ["UNBOUNDED PRECEDING", "3 PRECEDING", "0 PRECEDING", "CURRENT ROW", "0 FOLLOWING", "2 FOLLOWING", "UNBOUNDED FOLLOWING"];
        let place = |b: &str| if b.ends_with("PRECEDING") { 0 } else if b == "CURRENT ROW" { 1 } else { 2 };
        let mut n = 0;
        for over in ["ORDER BY i", "ORDER BY h, i / 9", "ORDER BY r DESC", "PARTITION BY g ORDER BY h, i"] {
            for unit in ["ROWS", "RANGE", "GROUPS"] {
                for (a, start) in bounds.iter().enumerate().take(6) {
                    for end in &bounds[1..] {
                        let offset = |b: &str| b.starts_with(|c: char| c.is_ascii_digit());
                        if place(start) > place(end) || unit == "RANGE" && over.contains("h, ") && (offset(start) || offset(end)) {
                            continue;
                        }
                        n += 1;
                        let exclude = ["", "EXCLUDE CURRENT ROW", "", "EXCLUDE GROUP", "", "EXCLUDE TIES"][(n + a) % 6];
                        // (Peers come in no order of their own: what depends on it is left out.)
                        let ties = over.contains("i / 9");
                        if ties && unit == "ROWS" {
                            continue;
                        }
                        let calls = ["sum(i)", "max(i)", "count(h)", "sum(nextval('seq') * 0 + i)", "array_agg(i)", "first_value(i)", "last_value(i)", "nth_value(i, 2)", "lag(i)"][..if ties { 4 } else { 9 }]
                            .iter()
                            .map(|f| format!("{f} OVER w"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let sql = format!("SELECT i, length(pad), {calls} FROM w WINDOW w AS ({over} {unit} BETWEEN {start} AND {end} {exclude}) ORDER BY i");
                        let mut got = Vec::new();
                        for mem in ["64MB", "64kB"] {
                            s.query(&format!("SET work_mem = '{mem}'; ALTER SEQUENCE seq RESTART")).unwrap();
                            got.push((rows(&mut s, &sql), rows(&mut s, "SELECT last_value, is_called FROM seq")));
                        }
                        assert_eq!(got[0], got[1], "{sql}");
                        assert!(got[0].0.starts_with("[["), "{sql}: {}", got[0].0);
                    }
                }
            }
        }
        drop(s);
        eng.shutdown();
    }
}
