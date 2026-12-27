//! Expressions and plans read one row further in.
//!
//! A value of a query around is numbered by how many rows outside it is: `Outer(1, k)` is the
//! nearest one's. A nested loop that passes values in puts its row between the two, for
//! everything on its inner side: a clause that already reads the row passed keeps its number,
//! one that reads a query's around is one further out. A clause left as it was read a value of
//! the loop's row instead, silently, where the two had one type.

use crate::sql::expr::Expr;
use crate::sql::plan::Plan;
use crate::types::DataType;
use std::sync::Arc;

/// A value from outside the part of a join group's plan being built is named by its column of the group's row,
/// `Outer(1, OWN + g)`, wherever it is read (`Search::param_ref`), as 18.6 makes it a Param with a number of its own
/// (replace_nestloop_params). The nested loop that has the column passes it in and writes its number and level there
/// (`numbered`); one that hasn't passes on the name it is given. A name left in the whole group's plan is an error, when it is planned
/// and when it is run (`ExecCtx::outer_value`).
pub(crate) const OWN: usize = 1 << 40;

/// What becomes of a value of a row outside.
#[derive(Clone, Copy)]
enum To<'a> {
    /// A row comes between: one further out. Names stay names of the nearest.
    Under,
    /// A join passes values in: a name is its row's value of the place given, and with `true` the others are one
    /// row further out.
    Numbered(&'a dyn Fn(usize) -> Option<usize>, bool),
    /// The nearest row goes: its values are these.
    Without(&'a [Expr]),
    /// The nearest row is another one, its values by the places given.
    Places(&'a dyn Fn(usize) -> usize),
    /// The nearest row is one of just the values read: listed as they are met, each read by its place in the list.
    Listed(&'a std::cell::RefCell<Vec<(usize, DataType)>>),
    /// The second nearest row goes: its values read are listed as they are met and the nearest row's from the place
    /// given on; those further out are one row nearer.
    Folded(&'a std::cell::RefCell<Vec<(usize, DataType)>>, usize),
}

/// `e`, a clause as its query level has it, read one row further in.
pub(crate) fn expr(mut e: Expr) -> Expr {
    shift(&mut e, 1, To::Under);
    e
}

/// `p`, the inner side of a join that passes values in: the names in it (`OWN`) become the places `at` gives; with
/// `further` the other values are one row further out, the join's row being new to it.
pub(super) fn numbered(p: &mut Plan, at: &dyn Fn(usize) -> Option<usize>, further: bool) {
    walk(p, 1, To::Numbered(at, further));
}

/// The names (group columns) plan `p` reads values from outside it by, each once, with its type.
pub(super) fn names(p: &Plan) -> Vec<(usize, DataType)> {
    read_when_run(p).into_iter().filter(|(k, _)| *k >= OWN).map(|(k, t)| (k - OWN, t)).collect()
}

/// The values of the nearest row outside it plan `p` reads when it runs, each once, with its type (not those of clauses kept as they
/// were written, which may be of a row that is gone).
pub(crate) fn read_when_run(p: &Plan) -> Vec<(usize, DataType)> {
    fn of(e: &Expr, depth: usize, out: &mut Vec<(usize, DataType)>) {
        e.walk(&mut |x| match x {
            Expr::Outer(l, k, t) if *l == depth && !out.iter().any(|(g, _)| g == k) => out.push((*k, t.clone())),
            Expr::Subquery(s) => {
                let below = depth + usize::from(!s.params.is_empty());
                if crate::exec::reads_enclosing(&s.plan, below - 1) {
                    plan(&s.plan, below, out);
                }
            }
            _ => {}
        });
    }
    fn plan(p: &Plan, depth: usize, out: &mut Vec<(usize, DataType)>) {
        crate::sql::nodeexprs::each_expr(p, crate::sql::nodeexprs::Held::Run, &mut |e| of(e, depth, out));
        if let Plan::Join { left, right, params, .. } = p {
            plan(left, depth, out);
            plan(right, depth + usize::from(!params.is_empty()), out);
            return;
        }
        for c in crate::sql::explain::plan_children(p) {
            plan(c, depth, out);
        }
    }
    let mut out = Vec::new();
    plan(p, 1, &mut out);
    out
}

/// The LATERAL item `p`, passed `params`, with those written in: no row is passed to it. (For
/// parameters that read the queries around only.)
pub(crate) fn without(p: &mut Plan, params: &[Expr]) {
    walk(p, 1, To::Without(params));
}

/// Plan `p`, which read the row outside directly, in an item that is passed a row of its own: value `k` is `at(k)` there.
pub(crate) fn placed(p: &mut Plan, at: &dyn Fn(usize) -> usize) {
    walk(p, 1, To::Places(at));
}

/// The values of the nearest row outside it plan `p` reads, each once, with its type; `p` reads them by their places in this list from
/// now on. (Listed and renumbered in one pass: no place is changed that wasn't asked, a CTE's plan or a clause kept as written.)
pub(crate) fn listed(p: &mut Plan) -> Vec<(usize, DataType)> {
    let out = std::cell::RefCell::new(Vec::new());
    walk(p, 1, To::Listed(&out));
    out.into_inner()
}

/// Plan `p`, which a join passes a row of `n` values, and the row outside that one, which is dissolved: what `p` reads of
/// it, each value once, with its type. They are the values from `n` on of the row `p` is passed now.
pub(super) fn folded(p: &mut Plan, n: usize) -> Vec<(usize, DataType)> {
    let out = std::cell::RefCell::new(Vec::new());
    walk(p, 1, To::Folded(&out, n));
    out.into_inner()
}

/// `e`, written in an item passed `params`, read outside it, by the join that passes them (`without` for one expression).
pub(crate) fn leaving(mut e: Expr, params: &[Expr]) -> Expr {
    shift(&mut e, 1, To::Without(params));
    e
}

fn shift(e: &mut Expr, depth: usize, to: To) {
    let mut any = false;
    e.walk(&mut |x| any |= matches!(x, Expr::Outer(..) | Expr::Subquery(_)));
    if !any {
        return;
    }
    let null = Expr::Const(crate::types::Value::Null, crate::types::DataType::Unknown);
    *e = std::mem::replace(e, null).rewrite(&mut |x| match (x, to) {
        (Expr::Outer(l, k, t), To::Under | To::Numbered(..)) if l == depth && k >= OWN => match to {
            To::Numbered(at, _) => Expr::Outer(l, at(k - OWN).unwrap_or(k), t),
            _ => Expr::Outer(l, k, t),
        },
        (Expr::Outer(l, k, t), To::Under | To::Numbered(_, true)) if l >= depth => Expr::Outer(l + 1, k, t),
        (Expr::Outer(l, k, t), To::Without(ps)) if l == depth => match ps.get(k) {
            // (Through the rows between it and the item's top.)
            Some(p) if Expr::stands_for(p, &t) => (1..depth).fold(p.clone(), |p, _| expr(p)),
            // (A clause kept as it was written, `ScanPlan::written`: over the values as they
            // were then.)
            _ => Expr::Outer(l, k, t),
        },
        (Expr::Outer(l, k, t), To::Without(_)) if l > depth => Expr::Outer(l - 1, k, t),
        (Expr::Outer(l, k, t), To::Places(at)) if l == depth => Expr::Outer(l, at(k), t),
        (Expr::Outer(l, k, t), To::Listed(out)) if l == depth => {
            let mut out = out.borrow_mut();
            let i = out.iter().position(|(x, _)| *x == k).unwrap_or(out.len());
            if i == out.len() {
                out.push((k, t.clone()));
            }
            Expr::Outer(l, i, t)
        }
        (Expr::Outer(l, k, t), To::Folded(out, n)) if l == depth + 1 => {
            let mut out = out.borrow_mut();
            let i = out.iter().position(|(x, _)| *x == k).unwrap_or(out.len());
            if i == out.len() {
                out.push((k, t.clone()));
            }
            Expr::Outer(depth, n + i, t)
        }
        (Expr::Outer(l, k, t), To::Folded(..)) if l > depth + 1 => Expr::Outer(l - 1, k, t),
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
    // (The order a scan's clauses were written in may have ones that are its no more, an EXISTS's made a semi join's: of rows that
    // are gone, their numbers and types those of other values here.)
    if let (Plan::Scan(s), To::Listed(_) | To::Folded(..)) = (&mut *p, to)
        && s.written.iter().any(Expr::has_outer_refs)
    {
        let mut own = Vec::new();
        s.filter.iter().for_each(|f| crate::sql::binder::optimize::conjuncts(f.clone(), &mut own));
        s.written.retain(|w| {
            let mut parts = Vec::new();
            crate::sql::binder::optimize::conjuncts(w.clone(), &mut parts);
            !w.has_outer_refs() || parts.iter().any(|w| own.iter().any(|q| q.same_as(w)))
        });
    }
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

/// Checked builds: every value of a row outside that a query level's plan `p` reads is one of the list it is read by, of the type it is
/// named as: the level's `params`, or the list of the join or sub-select further in that passes the row. A side moved out of the row it was passed
/// keeps numbers of a list that is gone otherwise. (Each level as it is bound, whether it will run or not: `exec::widths::passed_as_named`
/// asks what runs. Two values of one type changed for each other are not seen; area `items` of the random queries has a type a column for it.)
#[cfg(debug_assertions)]
#[track_caller]
pub(crate) fn assert_numbered(p: &Plan, params: &[Expr]) {
    #[track_caller]
    fn of<'e>(e: &'e Expr, lists: &mut Vec<&'e [Expr]>) {
        e.walk(&mut |x| match x {
            Expr::Outer(l, k, t) => {
                let v = lists.len().checked_sub(*l).and_then(|i| lists[i].get(*k));
                assert!(v.is_some_and(|v| Expr::stands_for(v, t)), "value {k} ({t:?}), {l} rows out, is {v:?}: {e:?} under {lists:?}");
            }
            Expr::Subquery(s) => {
                let own = !s.params.is_empty();
                own.then(|| lists.push(&s.params));
                plan(&s.plan, lists);
                own.then(|| lists.pop());
            }
            _ => {}
        });
    }
    #[track_caller]
    fn plan<'e>(p: &'e Plan, lists: &mut Vec<&'e [Expr]>) {
        // (Of no row at all: never computed.)
        if matches!(p, Plan::Project { input, .. } if matches!(**input, Plan::Empty { .. })) {
            return;
        }
        crate::sql::nodeexprs::each_expr(p, crate::sql::nodeexprs::Held::Run, &mut |e| of(e, lists));
        if let Plan::Join { left, right, params, .. } = p {
            plan(left, lists);
            let own = !params.is_empty();
            own.then(|| lists.push(params));
            plan(right, lists);
            own.then(|| lists.pop());
            return;
        }
        for c in crate::sql::explain::plan_children(p) {
            plan(c, lists);
        }
    }
    plan(p, &mut vec![params]);
}
