//! Expressions and plans read one row further in.
//!
//! A value of a query around is numbered by how many rows outside it is: `Outer(1, k)` is the
//! nearest one's. A nested loop that passes values in puts its row between the two, for
//! everything on its inner side: a clause that already reads the row passed keeps its number,
//! one that reads a query's around is one further out. A clause left as it was read a value of
//! the loop's row instead, silently, where the two had one type.

use crate::sql::expr::Expr;
use crate::sql::plan::Plan;
use std::sync::Arc;

/// Added to the number of a value of the row a join being built will pass in, which its inner
/// side's clauses are written over while that side is built (`Search::param_ref`): it is told
/// apart from the values of the queries around until `plan` has moved those.
pub(crate) const OWN: usize = 1 << 40;

/// What becomes of a value of a row outside.
#[derive(Clone, Copy)]
enum To<'a> {
    /// A join passes values in: `OWN`'s are its row's, and with `true` the others are one row
    /// further out.
    Under(bool),
    /// The nearest row goes: its values are these.
    Without(&'a [Expr]),
}

/// `e`, a clause as its query level has it, read one row further in.
pub(crate) fn expr(mut e: Expr) -> Expr {
    shift(&mut e, 1, To::Under(true));
    e
}

/// `p`, the inner side of a join that passes values in: those written over the join's own row
/// (`OWN`) are its nearest row's; with `further`, the others are one row further out.
pub(super) fn plan(p: &mut Plan, further: bool) {
    walk(p, 1, To::Under(further));
}

/// The LATERAL item `p`, passed `params`, with those written in: no row is passed to it. (For
/// parameters that read the queries around only.)
pub(super) fn without(p: &mut Plan, params: &[Expr]) {
    walk(p, 1, To::Without(params));
}

fn shift(e: &mut Expr, depth: usize, to: To) {
    let mut any = false;
    e.walk(&mut |x| any |= matches!(x, Expr::Outer(..) | Expr::Subquery(_)));
    if !any {
        return;
    }
    let null = Expr::Const(crate::types::Value::Null, crate::types::DataType::Unknown);
    *e = std::mem::replace(e, null).rewrite(&mut |x| match (x, to) {
        (Expr::Outer(l, k, t), To::Under(_)) if l == depth && k >= OWN => Expr::Outer(l, k - OWN, t),
        (Expr::Outer(l, k, t), To::Under(true)) if l >= depth => Expr::Outer(l + 1, k, t),
        (Expr::Outer(l, k, t), To::Without(ps)) if l == depth => match ps.get(k) {
            // (Through the rows between it and the item's top.)
            Some(p) if Expr::stands_for(p, &t) => (1..depth).fold(p.clone(), |p, _| expr(p)),
            // (A clause kept as it was written, `ScanPlan::written`: over the values as they
            // were then.)
            _ => Expr::Outer(l, k, t),
        },
        (Expr::Outer(l, k, t), To::Without(_)) if l > depth => Expr::Outer(l - 1, k, t),
        (Expr::Subquery(mut s), _) => {
            let below = depth + usize::from(!s.params.is_empty());
            if crate::exec::reads_enclosing(&s.plan, below - 1) {
                walk(Arc::make_mut(&mut s.plan), below, to);
            }
            Expr::Subquery(s)
        }
        (x, _) => x,
    });
}

fn walk(p: &mut Plan, depth: usize, to: To) {
    super::sublinkcopy::node_exprs_mut(p, &mut |e| shift(e, depth, to));
    if let Plan::Join { left, right, params, meta, .. } = p {
        walk(Arc::make_mut(left), depth, to);
        walk(Arc::make_mut(right), depth + usize::from(!params.is_empty()), to);
        // (The other trees of the group, over the same rows.)
        let alts = [&mut meta.fdw_alt, &mut meta.par_alt, &mut meta.ord_alt, &mut meta.ord_alt_start];
        alts.into_iter().filter_map(|a| a.0.as_mut()).for_each(|a| walk(Arc::make_mut(a), depth, to));
        return;
    }
    for c in crate::sql::explain::plan_inputs_mut(p) {
        walk(Arc::make_mut(c), depth, to);
    }
}
