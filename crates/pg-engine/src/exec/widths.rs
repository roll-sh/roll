//! Checked builds: every plan node's rows are as wide as its plan says.
//!
//! A node may leave a column nothing above it reads NULL (`need`), never out: the nodes above
//! number columns by position, a join its inner side's after all of its outer side's. A hash
//! join that made rows of no columns, nothing reading any, gave the join above it another
//! column's values. So each node opened in a checked build is wrapped in one that forwards
//! everything and checks each row it hands up, against what its reader agreed with it where one
//! asked for other rows (`project_columns`, `compute_in_workers`). Rows handed up another way (stored, flat, parts of a parallel scan) aren't
//! rows of values yet.
//!
//! And rows come in the order their reader counts on, or their node claims. A merge join ends at
//! the first outer row past the inner side's last, and an Incremental Sort sorts within runs: an
//! input the planner took for sorted that isn't lost rows (a grouping planned sorted and run
//! hashed). A reader notes the order it needs (`expect`) before it opens its input, or reads that through
//! `in_order`, which takes every row as values, however the input would hand them up.

use super::*;
use crate::sql::plan::SortKey;
use std::cmp::Ordering;

pub(super) struct Width {
    inner: BoxNode,
    width: usize,
    /// The values its reader asked it to compute after them (`compute_in_workers`): in a row
    /// all or none.
    extra: usize,
    plan: Arc<Plan>,
    /// The orders its rows must have: its reader's (`expect`), and, from its first row, the one
    /// it claims (`Node::output_order`).
    orders: Vec<Order>,
    claims: bool,
    /// The columns its reader reads (None: all): the others may be NULL.
    need: Option<Rc<[bool]>>,
}

/// An order rows must come in: the keys, how each key's values are compared, the row before's.
#[derive(Clone)]
pub struct Order {
    whose: &'static str,
    keys: Vec<SortKey>,
    norms: Vec<pipe::Norm>,
    last: Option<Vec<Value>>,
}

/// Whose order it is that a LIMIT over a join counts on (`still_sorted`).
const LIMIT: &str = "a LIMIT over a join";

/// The rows of `plan`, opened next, must come sorted by `keys` (their values compared as
/// `norms` make them).
pub(super) fn expect(plan: &Arc<Plan>, whose: &'static str, keys: Vec<SortKey>, norms: &[pipe::Norm], ctx: &ExecCtx) {
    if cfg!(debug_assertions) && !keys.is_empty() {
        let order = Order { whose, keys, norms: norms.to_vec(), last: None };
        // (The plan with it: one that a recheck makes is freed after it, and another at its address isn't to be held to its order.)
        ctx.expected.borrow_mut().insert(Arc::as_ptr(plan) as usize, (plan.clone(), order));
    }
}

/// `input`, whose rows its reader takes for sorted by `keys` with no sort: checked builds test each.
pub(super) fn in_order(input: BoxNode, whose: &'static str, keys: &[SortKey]) -> BoxNode {
    if !cfg!(debug_assertions) || keys.is_empty() {
        return input;
    }
    Box::new(InOrder { input, order: Order { whose, keys: keys.to_vec(), norms: Vec::new(), last: None } })
}

struct InOrder {
    input: BoxNode,
    order: Order,
}

impl Node for InOrder {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let r = self.input.next(ctx)?;
        if let Some(r) = &r {
            self.order.check(r, None, ctx)?;
        }
        Ok(r)
    }
}

/// Checked builds: `p`'s rows can come sorted by their column `c`, as far as its joins go: a hash join has
/// no order, a nested loop its outer side's, so a column of the inner side only where a clause equates it
/// with one of the outer's. Stops at the first node where that isn't told by the plan alone.
#[track_caller]
fn may_order(p: &Plan, c: usize) {
    use crate::sql::plan::{Access, JoinMethod};
    let equal = |e: &Expr, is: &mut dyn FnMut(&Expr, &Expr)| {
        e.walk(&mut |x| {
            if let Expr::Call(d, args, _) = x
                && d.name == "="
                && let [a, b] = &args[..]
            {
                is(a, b);
                is(b, a);
            }
        })
    };
    match p {
        Plan::Project { input, exprs } => {
            if let Some(Expr::Col(c, _)) = exprs.get(c) {
                may_order(input, *c);
            }
        }
        Plan::Filter { input, .. } | Plan::Barrier { input, .. } => may_order(input, c),
        Plan::Join { left, right, cond, hash, params, nleft, meta, .. } => {
            assert!(meta.method != Some(JoinMethod::Hash), "a hash join taken for one in an order: {p:?}");
            if meta.method != Some(JoinMethod::NestLoop) {
                return;
            }
            if c < *nleft {
                return may_order(left, c);
            }
            // (The column, and those of the inner side its own clauses equate it with: `g.id = u.age` with
            // `u.age = u.org` in u's scan sorts u.org as g.id.)
            let mut same = vec![c];
            // The outer side's columns one of them equals.
            let mut outer = Vec::new();
            let mut known = true;
            // (One it is passed, or a constant, in a scan's own clauses: not followed into other nodes.)
            let mut at: Vec<Option<usize>> = (0..crate::sql::binder::plan_width(right)).map(Some).collect();
            let mut q = &**right;
            while let Plan::Project { input, exprs } = q
                && matches!(at[c - nleft].and_then(|i| exprs.get(i)), Some(Expr::Col(..)))
            {
                for x in at.iter_mut() {
                    *x = match x.and_then(|i| exprs.get(i)) {
                        Some(Expr::Col(i, _)) => Some(*i),
                        _ => None,
                    };
                }
                q = input;
            }
            let mut own: Vec<&Expr> = Vec::new();
            match q {
                Plan::Scan(s) => {
                    own.extend(&s.filter);
                    if let Some((_, b)) = &s.index {
                        known &= b.eq.is_empty();
                    }
                    match &s.access {
                        Access::Index { quals, .. } => own.extend(quals.iter().map(|q| &q.expr)),
                        Access::Unplanned | Access::Seq => {}
                        _ => known = false,
                    }
                }
                _ => known = params.is_empty() && !matches!(q, Plan::Join { .. }),
            }
            // (A scan's column as the join's row has it.)
            let above = |i: usize| at.iter().position(|x| *x == Some(i)).map(|k| k + nleft);
            loop {
                let n = same.len();
                let mut add = |x: Option<usize>, y: Option<usize>| {
                    if let (Some(x), Some(y)) = (x, y)
                        && same.contains(&x)
                        && !same.contains(&y)
                    {
                        same.push(y);
                    }
                };
                for e in &own {
                    equal(e, &mut |a, b| {
                        if let (Expr::Col(a, _), Expr::Col(b, _)) = (a, b) {
                            add(above(*a), above(*b));
                        }
                    });
                }
                if let Some(e) = cond {
                    equal(e, &mut |a, b| {
                        if let (Expr::Col(a, _), Expr::Col(b, _)) = (a, b)
                            && a >= nleft
                            && b >= nleft
                        {
                            add(Some(*a), Some(*b));
                        }
                    });
                }
                if same.len() == n {
                    break;
                }
            }
            for (l, r) in hash.iter().flat_map(|(l, r)| l.iter().zip(r)) {
                if let (Expr::Col(l, _), Expr::Col(r, _)) = (l, r)
                    && same.contains(&(r + nleft))
                {
                    outer.push(*l);
                }
            }
            if let Some(e) = cond {
                equal(e, &mut |a, b| match (a, b) {
                    (Expr::Col(a, _), Expr::Col(b, _)) if same.contains(a) && b < nleft => outer.push(*b),
                    (Expr::Col(a, _), b) if same.contains(a) && b.columns().is_empty() => known = false,
                    _ => {}
                });
            }
            for e in own {
                equal(e, &mut |a, b| {
                    if matches!(a, Expr::Col(a, _) if above(*a).is_some_and(|x| same.contains(&x))) && b.columns().is_empty() {
                        match b {
                            Expr::Outer(1, k, _) if matches!(params.get(*k), Some(Expr::Col(..))) => {
                                if let Some(Expr::Col(l, _)) = params.get(*k) {
                                    outer.push(*l);
                                }
                            }
                            _ => known = false,
                        }
                    }
                });
            }
            match outer.first() {
                Some(l) => may_order(left, *l),
                None => assert!(!known, "column {c} of a nested loop's inner side taken for its order: {p:?}"),
            }
        }
        _ => {}
    }
}

/// Checked builds: something below a LIMIT whose query has an ORDER BY makes that order (`input`: the
/// LIMIT's). Planning a level leaves out a Sort over a join or a scan that comes in its order, and may
/// plan it again: a plan that lost the Sort then keeps other rows, by luck perhaps the right ones.
#[track_caller]
pub(super) fn still_sorted(input: &Arc<Plan>, ctx: &ExecCtx) {
    use crate::sql::plan::Access;
    if !cfg!(debug_assertions) {
        return;
    }
    let mut p = input;
    loop {
        p = match &**p {
            Plan::Project { input, .. }
            | Plan::Filter { input, .. }
            | Plan::LockRows { input, .. }
            | Plan::ProjectSet { input, .. }
            | Plan::Barrier { input, .. }
            | Plan::Context { input, .. } => input,
            Plan::With { body, .. } => body,
            Plan::Join { meta, .. } => {
                let keys = meta.sort_left_out.clone();
                assert!(!keys.is_empty(), "a LIMIT's ORDER BY is lost over a join: {p:?}");
                for k in &keys {
                    if let Expr::Col(c, _) = &k.expr {
                        may_order(p, *c);
                    }
                }
                return expect(p, LIMIT, keys, &[], ctx);
            }
            Plan::Scan(s) => {
                assert!(matches!(s.access, Access::Index { ordered: true, .. }) || s.index.is_some() || s.fdw.is_some() || super::others::barred(&s.table, ctx), "a LIMIT's ORDER BY is lost over a scan: {p:?}");
                return;
            }
            // (A Sort, or what comes in an order of its own: a Merge Append, a grouping, a window.)
            _ => return,
        };
    }
}

/// Checked builds: each value `plan` reads of the row outside it (an index condition's
/// parameter, a LATERAL item's or a sub-select's value, `Outer(1, k)`) is one of `params`, and
/// of the type it names. A clause moved a level further in reads another relation's column.
#[track_caller]
pub(super) fn passed_as_named(plan: &Arc<Plan>, params: &[Expr], ctx: &ExecCtx) {
    #[track_caller]
    fn exprs(e: &Expr, depth: usize, params: &[Expr]) {
        e.walk(&mut |x| match x {
            Expr::Outer(l, k, t) if *l == depth => {
                let p = params.get(*k);
                assert!(p.is_some_and(|p| Expr::stands_for(p, t) && same_column(&p.ty(), t)), "value {k} ({t:?}) of the row outside is {p:?} ({:?}): {e:?} of {params:?}", p.map(Expr::ty));
            }
            Expr::Subquery(s) => go(&s.plan, depth + usize::from(!s.params.is_empty()), params),
            _ => {}
        });
    }
    #[track_caller]
    fn go(p: &Plan, depth: usize, params: &[Expr]) {
        // (Of no row at all: never computed.)
        if matches!(p, Plan::Project { input, .. } if matches!(**input, Plan::Empty { .. })) {
            return;
        }
        let mut es = Vec::new();
        crate::sql::explain::node_exprs(p, &mut es);
        if let Plan::Scan(s) = p {
            if let Some((_, b)) = &s.index {
                es.extend(b.eq.iter().chain(&b.any).chain(b.lower.iter().chain(&b.upper).map(|x| &x.0)));
            }
            if let crate::sql::plan::Access::Index { quals, .. } = &s.access {
                es.extend(quals.iter().map(|q| &q.expr));
            }
        }
        es.into_iter().for_each(|e| exprs(e, depth, params));
        match p {
            Plan::Join { left, right, params: own, .. } => {
                go(left, depth, params);
                go(right, depth + usize::from(!own.is_empty()), params);
            }
            _ => crate::sql::explain::plan_children(p).into_iter().for_each(|c| go(c, depth, params)),
        }
    }
    if cfg!(debug_assertions) && !params.is_empty() && ctx.named.borrow_mut().insert(Arc::as_ptr(plan) as usize, ()).is_none() {
        go(plan, 1, params);
    }
}

/// Whether a value named as of type `t` can be a column of type `had`: two length limits say
/// two columns. (A schema whose every column has a precision of its own, `numeric(p, 0)`, so
/// tells apart all of them: tools/random-queries.py, areas `passed` and `nested`.)
fn same_column(had: &crate::types::DataType, t: &crate::types::DataType) -> bool {
    had.typmod() < 0 || t.typmod() < 0 || !had.same_base(t) || had.typmod() == t.typmod()
}

/// Checked builds: each column `plan`'s node reads of its input is of the length limit it names.
/// A clause moved over another row by position reads another column otherwise.
#[track_caller]
fn columns_as_named(plan: &Arc<Plan>, ctx: &ExecCtx) {
    use crate::sql::paths::analyzejoins::col_types;
    if ctx.named.borrow_mut().insert(Arc::as_ptr(plan) as usize | 1, ()).is_some() {
        return;
    }
    #[track_caller]
    fn over<'e>(es: impl IntoIterator<Item = &'e Expr>, row: &[crate::types::DataType], plan: &Plan) {
        for e in es {
            e.walk(&mut |x| {
                if let Expr::Col(c, t) = x {
                    let had = row.get(*c);
                    assert!(had.is_some_and(|h| same_column(h, t)), "column {c} ({t:?}) of the row below is {had:?}: {e:?} of {plan:?}");
                }
            });
        }
    }
    match &**plan {
        Plan::Filter { input, pred } => over([pred], &col_types(input), plan),
        Plan::Project { input, exprs } => over(exprs, &col_types(input), plan),
        Plan::Sort { input, keys } => over(keys.iter().map(|k| &k.expr), &col_types(input), plan),
        Plan::Distinct { input, on: Some(on), .. } => over(on, &col_types(input), plan),
        Plan::Agg { input, groups, aggs, .. } => {
            let row = col_types(input);
            over(groups, &row, plan);
            over(aggs.iter().flat_map(|a| a.args.iter().chain(&a.filter).chain(a.order_by.iter().map(|k| &k.expr))), &row, plan);
        }
        Plan::Scan(s) => over(&s.filter, &col_types(plan), plan),
        Plan::Join { left, right, cond, hash, params, meta, .. } => {
            let (l, r) = (col_types(left), col_types(right));
            over(params, &l, plan);
            over(meta.memoize.iter().flat_map(|m| &m.keys), &l, plan);
            if let Some((a, b)) = hash {
                over(a, &l, plan);
                over(b, &r, plan);
            }
            over(cond, &[l, r].concat(), plan);
        }
        _ => {}
    }
}

impl Order {
    #[track_caller]
    fn check(&mut self, row: &Row, plan: Option<&Plan>, ctx: &ExecCtx) -> Result<()> {
        let vals = self.keys.iter().enumerate().map(|(i, k)| {
            let v = eval(&k.expr, row, ctx)?;
            Ok(self.norms.get(i).map_or(v.clone(), |n| pipe::norm(v, *n)))
        });
        let vals = vals.collect::<Result<Vec<_>>>()?;
        if let Some(last) = &self.last {
            for (i, k) in self.keys.iter().enumerate() {
                match nodes::compare_values(&last[i], &vals[i], k, ctx)? {
                    Ordering::Less => break,
                    Ordering::Equal => {}
                    Ordering::Greater => panic!("{}: {vals:?} after {last:?}, not sorted by {:?}{}", self.whose, self.keys, plan.map_or(String::new(), |p| format!(": {p:?}"))),
                }
            }
        }
        self.last = Some(vals);
        Ok(())
    }
}

impl Width {
    /// `node`, opened for `plan`, checked: unless it is a data-modifying statement's (its rows
    /// are its RETURNING's).
    pub(super) fn wrap(node: BoxNode, plan: &Arc<Plan>, need: Option<Rc<[bool]>>, ctx: &ExecCtx) -> BoxNode {
        if plan.writes() {
            return node;
        }
        if let Plan::Join { right, params, .. } = &**plan {
            passed_as_named(right, params, ctx);
        }
        if cfg!(debug_assertions) {
            columns_as_named(plan, ctx);
        }
        let mut orders: Vec<Order> = ctx.expected.borrow().get(&(Arc::as_ptr(plan) as usize)).map(|(_, o)| o.clone()).into_iter().collect();
        // (A LIMIT reads no key: one nothing above reads may be NULL.)
        if let Some(n) = &need {
            for o in orders.iter_mut().filter(|o| o.whose == LIMIT) {
                let read = o.keys.iter().take_while(|k| k.expr.columns().iter().all(|c| n.get(*c).copied().unwrap_or(false))).count();
                o.keys.truncate(read);
            }
            orders.retain(|o| !o.keys.is_empty());
        }
        Box::new(Width { inner: node, width: crate::sql::binder::plan_width(plan), extra: 0, plan: plan.clone(), orders, claims: true, need })
    }

    #[track_caller]
    fn check(&self, n: usize) {
        assert!(n == self.width || n == self.width + self.extra, "a row of {n} columns from a plan of {}: {:?}", self.width, self.plan);
    }

    /// Before its first row: the order it claims, over its plain columns that are read and
    /// compare as their values do.
    fn claim(&mut self, ctx: &ExecCtx) {
        if !std::mem::take(&mut self.claims) {
            return;
        }
        let Some(order) = self.inner.output_order(ctx) else { return };
        let types = crate::sql::paths::analyzejoins::col_types(&self.plan);
        let keys: Vec<SortKey> = order
            .into_iter()
            .map_while(|(c, desc, nulls_first)| {
                let read = self.need.as_ref().is_none_or(|n| n.get(c).copied().unwrap_or(false));
                let ty = types.get(c)?.clone();
                use crate::types::DataType as T;
                let bytes = match &ty {
                    T::Text | T::Varchar(_) => super::nodes::column_collation(&self.plan, c, ctx).is_some_and(|k| super::agg::string_order(&ctx.catalog(), Some(&k), &ty).is_none()),
                    t => matches!(t, T::Int2 | T::Int4 | T::Int8 | T::Oid | T::Float4 | T::Float8 | T::Numeric(_) | T::Bool | T::Date | T::Timestamp(_) | T::Timestamptz(_)),
                };
                (read && bytes).then_some(SortKey { expr: Expr::Col(c, ty), desc, nulls_first, using: None })
            })
            .collect();
        if !keys.is_empty() {
            self.orders.push(Order { whose: "a node's rows aren't in the order it claims", keys, norms: Vec::new(), last: None });
        }
    }

    #[track_caller]
    fn ordered(&mut self, r: &Row, ctx: &ExecCtx) -> Result<()> {
        self.check(r.len());
        self.orders.iter_mut().try_for_each(|o| o.check(r, Some(&self.plan), ctx))
    }

    fn again(&mut self) {
        self.orders.iter_mut().for_each(|o| o.last = None);
    }
}

impl Node for Width {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        self.claim(ctx);
        let r = self.inner.next(ctx)?;
        if let Some(r) = &r {
            self.ordered(r, ctx)?;
        }
        Ok(r)
    }

    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        self.inner.skip_rows(n, ctx)
    }

    fn next_run(&mut self, out: &mut Vec<Row>, ctx: &ExecCtx) -> Result<bool> {
        self.claim(ctx);
        let had = out.len();
        let more = self.inner.next_run(out, ctx)?;
        out[had..].iter().try_for_each(|r| self.ordered(r, ctx))?;
        Ok(more)
    }

    fn projected_tail(&mut self) -> Option<nodes::ProjectedTail<'_>> {
        self.inner.projected_tail()
    }

    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        self.inner.count_rest(ctx)
    }

    fn each_stored(&mut self, f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_stored(f, ctx)
    }

    fn each_keyed(&mut self, f: &mut dyn FnMut(&[u8], Stored<'_>) -> Result<()>, rest: Option<&mut dyn Rest>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_keyed(f, rest, ctx)
    }

    fn each_picked(&mut self, f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_picked(f, ctx)
    }

    fn each_column(&mut self, col: usize, f: &mut dyn FnMut(&Value) -> Result<()>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_column(col, f, ctx)
    }

    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.again();
        self.inner.rescan(ctx)
    }

    fn can_rescan(&self) -> bool {
        self.inner.can_rescan()
    }

    fn restartable(&self, ctx: &ExecCtx) -> bool {
        self.inner.restartable(ctx)
    }

    fn park(&mut self) {
        self.inner.park()
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.again();
        self.inner.restart(ctx)
    }

    fn adopt(&mut self, plan: &Arc<Plan>) -> bool {
        self.inner.adopt(plan)
    }

    fn restrict_keys(&mut self, col: usize, keys: &[u32], ctx: &ExecCtx) -> Result<()> {
        self.inner.restrict_keys(col, keys, ctx)
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        self.inner.end(ctx, stmt)
    }

    fn prefetch(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.inner.prefetch(ctx)
    }

    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        self.inner.dml_table()
    }

    fn captures(&self) -> bool {
        self.inner.captures()
    }

    fn take_captured(&mut self) -> Vec<trigger::AfterRow> {
        self.inner.take_captured()
    }

    fn add_captured(&mut self, rows: Vec<trigger::AfterRow>) {
        self.inner.add_captured(rows)
    }

    fn pipeline(&mut self, above: Vec<Arc<pipe::Stage>>, spec: Option<Arc<partial::Spec>>, ctx: &ExecCtx) -> Result<Option<u8>> {
        self.inner.pipeline(above, spec, ctx)
    }

    fn compute_in_workers(&mut self, c: Computed, ctx: &ExecCtx) -> Result<Option<usize>> {
        let extra = c.extra.len();
        let took = self.inner.compute_in_workers(c, ctx)?;
        if let Some(n) = took {
            (self.width, self.extra) = (n, extra);
            // (Its columns are others now.)
            self.claims = false;
            self.orders.clear();
        }
        Ok(took)
    }

    fn has_flat(&self) -> bool {
        self.inner.has_flat()
    }

    fn next_flat(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<Value>, usize)>> {
        self.inner.next_flat(ctx)
    }

    fn stored_rows(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.inner.stored_rows(ctx)
    }

    fn stored_rows_picked(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.inner.stored_rows_picked(ctx)
    }

    fn next_stored_batch(&mut self, ctx: &ExecCtx) -> Result<Option<StoredBatch>> {
        self.inner.next_stored_batch(ctx)
    }

    fn topk_below(&mut self, t: TopWish) -> bool {
        self.inner.topk_below(t)
    }

    fn take_skipped(&mut self) -> usize {
        self.inner.take_skipped()
    }

    fn pending_bitmap(&self, ctx: &ExecCtx) -> bool {
        self.inner.pending_bitmap(ctx)
    }

    fn replay_bitmap(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.inner.replay_bitmap(ctx)
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<pipe::Item>> {
        self.claim(ctx);
        let r = self.inner.next_item(ctx)?;
        // (Of a parallel pipeline: a row its workers joined already, of a level above.)
        if let Some(pipe::Item::Row(r, pipe::ALL)) = &r {
            self.ordered(r, ctx)?;
        }
        Ok(r)
    }

    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.key_order()
    }

    fn equal_cols(&self) -> Vec<(usize, usize)> {
        self.inner.equal_cols()
    }

    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.output_order(ctx)
    }

    fn project_columns(&mut self, cols: &[u32], ctx: &ExecCtx) -> bool {
        let took = self.inner.project_columns(cols, ctx);
        if took {
            self.width = cols.len();
            self.claims = false;
            self.orders.clear();
        }
        took
    }

    fn row_width(&self) -> Option<usize> {
        self.inner.row_width()
    }

    fn read_whole(&mut self, ctx: &ExecCtx) {
        self.inner.read_whole(ctx)
    }

    fn read_whole_for(&mut self, agg: Option<&agg::AggNode>, ctx: &ExecCtx) {
        self.inner.read_whole_for(agg, ctx)
    }

    fn chunks_for_whole(&self) -> bool {
        self.inner.chunks_for_whole()
    }

    fn whole_in_order(&mut self, ctx: &ExecCtx) {
        self.inner.whole_in_order(ctx)
    }

    fn projection(&self) -> Option<&[Expr]> {
        self.inner.projection()
    }

    fn pipeline_projected(&mut self, spec: Arc<partial::Spec>, ctx: &ExecCtx) -> Result<Option<u8>> {
        self.inner.pipeline_projected(spec, ctx)
    }

    fn semi_matches(&mut self, col: usize, built: &pipe::Built, ctx: &ExecCtx) -> Result<Option<Vec<(u32, u32)>>> {
        self.inner.semi_matches(col, built, ctx)
    }
}
