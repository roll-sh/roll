//! The collation, by name, of what a plan gives in a column (its Var's `varcollid`), for the
//! joins over it: which order a merge join's Sort makes and whether it is the ORDER BY's.
//!
//! `Some` is exact, "default" too. What isn't found is None, never taken for the default: a
//! join under another collation than its column's would leave out a Sort it needs.
use crate::exec::ExecCtx;
use crate::sql::expr::Expr;
use crate::sql::plan::{Plan, SrfCall};
use crate::types::DataType;

/// A collation's name, and whether a COLLATE written in a set operation's arm gives it
/// (select_common_collation prefers that one). None: not known.
type Found = Option<(String, bool)>;

/// What is around a plan.
#[derive(Clone, Copy)]
enum Around<'a, 'c> {
    /// The statement being planned, whose CTEs `cte_collation` knows.
    Planned,
    /// The statement being run, whose CTEs are in its context.
    Run(&'a ExecCtx<'c>),
    /// A WITH.
    With(&'a [(usize, std::sync::Arc<Plan>)], &'a Around<'a, 'c>),
}

/// The collation of `p`'s output column `c`, as it is planned.
pub(crate) fn plan_col_collation(p: &Plan, c: usize) -> Option<String> {
    column(p, c, Around::Planned).map(|f| f.0)
}

/// The collation of `p`'s output column `c` where that is a constant left of an expression of another collation (`binder::given_of`): its
/// own. Empty: none.
pub(crate) fn given_own(p: &Plan, c: usize) -> Option<String> {
    match p {
        Plan::Project { input, exprs } => {
            let mut e = exprs.get(c)?;
            while let Expr::Relabel(x, _) | Expr::Cast(x, ..) = e {
                e = x;
            }
            match e {
                Expr::Col(j, _) => given_own(input, *j),
                Expr::Collate(_, n, _) if crate::sql::binder::given_of(n).is_some() => crate::sql::binder::body_of(n).map(str::to_string),
                _ => None,
            }
        }
        Plan::Filter { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::Barrier { input, .. } => given_own(input, c),
        _ => None,
    }
}

/// Whether `p`'s output column `c` has a collation `loose` says yes to, or, where the arms of a UNION ALL have different ones, one of them has.
pub(crate) fn plan_col_any(p: &Plan, c: usize, loose: &dyn Fn(&str) -> bool) -> bool {
    if let Some(n) = plan_col_collation(p, c) {
        return loose(&n);
    }
    let below = |p: &Plan, c: usize| crate::stack::grow(|| plan_col_any(p, c, loose));
    match p {
        Plan::Append { inputs, inh: None, .. } => inputs.iter().any(|i| below(i, c)),
        Plan::Project { input, exprs } => matches!(exprs.get(c), Some(Expr::Col(j, _)) if below(input, *j)),
        Plan::Filter { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::Barrier { input, .. } | Plan::Distinct { input, .. } => below(input, c),
        Plan::SetOp { left, right, .. } => below(left, c) || below(right, c),
        _ => false,
    }
}

/// `plan_col_collation` as `p` is run.
pub(crate) fn run_col_collation(p: &Plan, c: usize, ctx: &ExecCtx) -> Option<String> {
    column(p, c, Around::Run(ctx)).map(|f| f.0)
}

/// The collation `e` over `p`'s rows derives, as they are run.
pub(crate) fn run_expr_collation(p: &Plan, e: &Expr, ctx: &ExecCtx) -> Option<String> {
    expr(e, &|c| column(p, c, Around::Run(ctx)), Around::Run(ctx)).map(|f| f.0)
}

/// The types of `p`'s output columns as it is run: `col_types`, and through what that doesn't look (a CTE's scan, a window, a
/// set-returning select list, a function); else Unknown.
pub(crate) fn run_types(p: &Plan, ctx: &ExecCtx) -> Vec<DataType> {
    let mut types = super::analyzejoins::row_types(p);
    for (c, t) in types.iter_mut().enumerate().filter(|(_, t)| **t == DataType::Unknown) {
        *t = ty_of(p, c, Around::Run(ctx)).unwrap_or(DataType::Unknown);
    }
    types
}

/// What `f` finds in CTE `id`'s query (None: the statement is being planned, its CTEs aren't here).
fn in_cte<T>(id: usize, around: Around, f: impl FnOnce(&Plan, Around) -> Option<T>) -> Option<Option<T>> {
    let mut at = around;
    loop {
        match at {
            Around::With(ctes, out) => match ctes.iter().find(|x| x.0 == id) {
                Some((_, p)) => return Some(f(p, *out)),
                None => at = *out,
            },
            Around::Planned => return None,
            Around::Run(ctx) => {
                let p = ctx.cte_plans.borrow().get(&id).cloned();
                return Some(p.and_then(|p| f(p.plan(), at)));
            }
        }
    }
}

fn ty_of(p: &Plan, c: usize, around: Around) -> Option<DataType> {
    let below = |p: &Plan, c: usize| crate::stack::grow(|| ty_of(p, c, around));
    let of = |input: &Plan, e: &Expr| match (e.ty(), e) {
        (DataType::Unknown, Expr::Col(j, _)) => below(input, *j),
        (t, _) => Some(t),
    };
    match p {
        Plan::Project { input, exprs } | Plan::ProjectSet { input, exprs, .. } => of(input, exprs.get(c)?),
        Plan::Filter { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::Context { input, .. }
        | Plan::Distinct { input, .. } => below(input, c),
        Plan::SetOp { left, right, .. } => below(left, c).or_else(|| below(right, c)),
        Plan::Append { inputs, .. } => inputs.iter().find_map(|i| below(i, c)),
        Plan::Recursive { base, .. } => below(base, c),
        Plan::With { ctes, body, .. } => ty_of(body, c, Around::With(ctes, &around)),
        Plan::CteScan { id, .. } => in_cte(*id, around, |p, around| ty_of(p, c, around)).flatten(),
        Plan::Join { left, right, nleft, .. } => match c.checked_sub(*nleft) {
            None => below(left, c),
            Some(c) => below(right, c),
        },
        Plan::Agg { input, groups, aggs, .. } => match c.checked_sub(groups.len()) {
            None => of(input, &groups[c]),
            Some(a) => Some(aggs.get(a)?.ty.clone()),
        },
        Plan::Window { input, calls } => match c.checked_sub(crate::sql::binder::plan_width(input)) {
            None => below(input, c),
            Some(w) => Some(calls.get(w)?.ty.clone()),
        },
        Plan::Scan(s) => Some(s.table.columns.get(c)?.ty.clone()),
        Plan::Values { rows, .. } => rows.iter().find_map(|r| r.get(c).map(Expr::ty).filter(|t| *t != DataType::Unknown)),
        Plan::FunctionScan { calls, .. } => match calls.as_slice() {
            [SrfCall { ncols: 1, ty, .. }] if c == 0 => Some(ty.clone()),
            _ => None,
        },
        _ => None,
    }
    .filter(|t| *t != DataType::Unknown)
}

/// select_common_collation, and what assign_collations_walker makes of a node's inputs: a written one, else the first that
/// isn't the default, else the default; `own` only where nothing goes in (`'a'::name` is under "C", `t::name` of a text under
/// that one's). Not known once one of them isn't.
fn common(all: impl Iterator<Item = Found>, own: &str) -> Found {
    let mut found: Option<(String, bool)> = None;
    let mut sure = true;
    let mut any = false;
    for f in all {
        any = true;
        match (f, &found) {
            (Some((c, true)), _) => return Some((c, true)),
            (Some((c, false)), None) if c != "default" => found = Some((c, false)),
            // (Two columns' own: none to sort by.)
            (Some((c, false)), Some((k, _))) if c != "default" && c != *k => sure = false,
            (Some(_), _) => {}
            (None, _) => sure = false,
        }
    }
    sure.then(|| found.unwrap_or_else(|| (if any { "default" } else { own }.to_string(), false)))
}

fn column(p: &Plan, c: usize, around: Around) -> Found {
    let below = |p: &Plan, c: usize| crate::stack::grow(|| column(p, c, around));
    let of = |input: &Plan, e: &Expr| expr(e, &|c| below(input, c), around);
    match p {
        Plan::Project { input, exprs } => match exprs.get(c)? {
            Expr::Col(j, _) => below(input, *j),
            e => of(input, e),
        },
        Plan::ProjectSet { input, exprs, srfs } => match exprs.get(c)? {
            Expr::Srf(i, ty) => {
                let s = srfs.get(*i)?;
                result(ty, s.func.ret_coll.as_deref(), s.args.iter().collect(), &|c| below(input, c), around)
            }
            e => of(input, e),
        },
        Plan::Filter { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::LockRows { input, .. } => below(input, c),
        // (A subquery's column, however its query gives it.)
        Plan::Barrier { input, .. } => below(input, c).map(|f| (f.0, false)),
        // (The collation it compares the column by.)
        Plan::Distinct { nondet, .. } | Plan::SetOp { nondet, .. } if let Some(Some(n)) = nondet.get(c) => Some((n.clone(), false)),
        Plan::Distinct { input, .. } => below(input, c),
        Plan::SetOp { left, right, .. } => common([below(left, c), below(right, c)].into_iter(), "default"),
        Plan::Append { inputs, inh: None, .. } => common(inputs.iter().map(|i| below(i, c)), "default"),
        // (Its children's columns have their parent's: MergeAttributes.)
        Plan::Append { inputs, .. } => below(inputs.first()?, c),
        Plan::Recursive { base, .. } => below(base, c),
        Plan::With { ctes, body, .. } => column(body, c, Around::With(ctes, &around)),
        Plan::CteScan { id, name, .. } => match in_cte(*id, around, |p, around| column(p, c, around)) {
            Some(f) => f.map(|f| (f.0, false)),
            None => crate::sql::explain::cte_collation(name, c).map(|n| (n, false)),
        },
        Plan::WorkScan { id, .. } => crate::sql::explain::cte_collation(&format!("\u{1}{id}"), c).map(|n| (n, false)),
        Plan::Join { left, right, nleft, .. } => match c.checked_sub(*nleft) {
            None => below(left, c),
            Some(c) => below(right, c),
        },
        Plan::Agg { input, groups, aggs, .. } => match c.checked_sub(groups.len()) {
            None => of(input, &groups[c]),
            Some(a) => {
                let a = aggs.get(a)?;
                let made_of: Vec<&Expr> = a.args.iter().chain(&a.direct).chain(a.order_by.iter().filter(|_| a.args.is_empty()).map(|k| &k.expr)).collect();
                result(&a.ty, None, made_of, &|c| below(input, c), around)
            }
        },
        Plan::Window { input, calls } => match c.checked_sub(crate::sql::binder::plan_width(input)) {
            None => below(input, c),
            Some(w) => {
                let w = calls.get(w)?;
                result(&w.ty, None, w.args.iter().collect(), &|c| below(input, c), around)
            }
        },
        Plan::Scan(s) => {
            let col = s.table.columns.get(c)?;
            Some((col.collation.as_deref().or(col.ty.default_collation())?.to_string(), false))
        }
        Plan::Values { rows, .. } => common(rows.iter().map(|r| expr(r.get(c)?, &|_| None, around)), "default"),
        // (A function of one column: its call's. A record's columns have their own.)
        Plan::FunctionScan { calls, .. } => match calls.as_slice() {
            [SrfCall { func, ncols: 1, args, ty, .. }] if c == 0 => match &func.ret_coll {
                Some(n) => Some((n.to_string(), false)),
                None => result(ty, None, args.iter().collect(), &|_| None, around),
            },
            _ => None,
        },
        // (A catalog's: a name, or text under "C".)
        Plan::SysScan { .. } if matches!(around, Around::Run(_)) => Some(("C".into(), false)),
        // (A function's body gives its rows in its own columns' order.)
        Plan::Context { input, .. } if matches!(around, Around::Run(_)) => below(input, c),
        // (As it is planned, a function's body: its columns have the call's collation, not the body's. The others: not looked into.)
        _ => None,
    }
    .filter(|f| !f.0.is_empty())
}

/// The collation of a value of type `ty` made of `made_of`; `own`: the one its type is declared with (`FuncDef::ret_coll`).
fn result(ty: &DataType, own: Option<&str>, made_of: Vec<&Expr>, col: &dyn Fn(usize) -> Found, around: Around) -> Found {
    let of_type = ty.default_collation()?;
    let made_of: Vec<&Expr> = made_of.into_iter().filter(|x| x.ty().collatable() && !crate::sql::binder::omitted(x)).collect();
    let own = own.filter(|_| made_of.is_empty()).unwrap_or(of_type);
    common(made_of.into_iter().map(|x| expr(x, col, around)), own)
}

/// The collation `e` derives (assign_collations_walker), over columns of the collations `col` says.
fn expr(e: &Expr, col: &dyn Fn(usize) -> Found, around: Around) -> Found {
    let ty = e.ty();
    ty.default_collation()?;
    crate::stack::grow(|| match e {
        // (A column's, wherever it comes from: not written here.)
        Expr::Col(c, _) => col(*c).map(|f| (f.0, false)),
        // (A merged body of a call whose arguments' conflict: its own, exprCollation of what is planned.)
        Expr::Collate(_, c, _) if let Some(own) = crate::sql::binder::body_of(c) => Some((own.to_string(), false)).filter(|f| !f.0.is_empty()),
        Expr::Collate(_, c, l) => Some((c.clone(), *l > crate::sql::binder::IMPLICIT_COLLATE)),
        // (A mark on a value that has the call's.)
        Expr::CoerceToDomain(x, d) if d.tag && let Expr::Collate(_, c, ..=crate::sql::binder::IMPLICIT_COLLATE) = &**x => Some((c.clone(), false)),
        Expr::CoerceToDomain(x, d) if let Some(c) = &d.coll => match crate::sql::binder::collate_under_casts(x) {
            Some((c, _)) => Some((c.to_string(), true)),
            None => Some((c.clone(), false)),
        },
        Expr::Const(..) => Some((ty.default_collation()?.to_string(), false)),
        Expr::Case { whens, else_, .. } => result(&ty, None, whens.iter().map(|(_, r)| r).chain(else_.as_deref()).collect(), col, around),
        Expr::Subquery(s) if let Some(call) = &s.call => result(&ty, call.def.ret_coll.as_deref(), s.params.iter().collect(), col, around),
        Expr::Subquery(s) if s.kind == crate::sql::expr::SubqueryKind::Scalar && s.func.is_none() => {
            column(&s.plan, 0, around).map(|f| (f.0, false))
        }
        Expr::Call(f, args, _) => result(&ty, f.ret_coll.as_deref(), args.iter().collect(), col, around),
        Expr::Cast(..)
        | Expr::Relabel(..)
        | Expr::CoerceToDomain(..)
        | Expr::SqlSyntax(_)
        | Expr::Coalesce(..)
        | Expr::MinMax(..)
        | Expr::NullIf(..)
        | Expr::Array(..)
        | Expr::Subscript(..) => result(&ty, None, e.children(), col, around),
        // (A value from outside, a composite's field, a placeholder.)
        _ => None,
    })
}
