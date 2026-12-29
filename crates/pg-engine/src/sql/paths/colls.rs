//! The collation, by name, of what a plan gives in a column (its Var's `varcollid`), for the
//! joins over it: which order a merge join's Sort makes and whether it is the ORDER BY's.
//!
//! `Some` is exact, "default" too. What isn't found is None, never taken for the default: a
//! join under another collation than its column's would leave out a Sort it needs.
use crate::sql::expr::Expr;
use crate::sql::plan::{Plan, SrfCall};

/// A collation's name, and whether a COLLATE written in a set operation's arm gives it
/// (select_common_collation prefers that one). None: not known.
type Found = Option<(String, bool)>;

/// The WITH lists around a plan, innermost first.
struct Ctes<'a> {
    ctes: &'a [(usize, std::sync::Arc<Plan>)],
    around: Option<&'a Ctes<'a>>,
}

/// The collation of `p`'s output column `c`.
pub(crate) fn plan_col_collation(p: &Plan, c: usize) -> Option<String> {
    column(p, c, None).map(|f| f.0)
}

/// select_common_collation, and what assign_collations_walker makes of a node's inputs: a written one, else the first that
/// isn't the default. (Not known once one of them isn't.)
fn common(all: impl Iterator<Item = Found>, ty: &str) -> Found {
    let mut found: Option<(String, bool)> = None;
    let mut sure = true;
    for f in all {
        match (f, &found) {
            (Some((c, true)), _) => return Some((c, true)),
            (Some((c, false)), None) if c != "default" => found = Some((c, false)),
            // (Two columns' own: none to sort by.)
            (Some((c, false)), Some((k, _))) if c != "default" && c != *k => sure = false,
            (Some(_), _) => {}
            (None, _) => sure = false,
        }
    }
    sure.then(|| found.unwrap_or_else(|| (ty.to_string(), false)))
}

fn column(p: &Plan, c: usize, around: Option<&Ctes>) -> Found {
    let below = |p: &Plan, c: usize| crate::stack::grow(|| column(p, c, around));
    let of = |input: &Plan, e: &Expr| expr(e, &|c| below(input, c), around);
    match p {
        Plan::Project { input, exprs } => match exprs.get(c)? {
            Expr::Col(j, _) => below(input, *j),
            e => of(input, e),
        },
        Plan::ProjectSet { input, exprs, .. } => of(input, exprs.get(c)?),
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
        Plan::With { ctes, body, .. } => column(body, c, Some(&Ctes { ctes, around })),
        Plan::CteScan { id, name, .. } => {
            let mut list = around;
            while let Some(l) = list {
                if let Some((_, p)) = l.ctes.iter().find(|x| x.0 == *id) {
                    return column(p, c, l.around).map(|f| (f.0, false));
                }
                list = l.around;
            }
            crate::sql::explain::cte_collation(name, c).map(|n| (n, false))
        }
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
                result(&a.ty, made_of, &|c| below(input, c), around)
            }
        },
        Plan::Window { input, calls } => match c.checked_sub(crate::sql::binder::plan_width(input)) {
            None => below(input, c),
            Some(w) => {
                let w = calls.get(w)?;
                result(&w.ty, w.args.iter().collect(), &|c| below(input, c), around)
            }
        },
        Plan::Scan(s) => {
            let col = s.table.columns.get(c)?;
            Some((col.collation.as_deref().or(col.ty.default_collation())?.to_string(), false))
        }
        Plan::Values { rows, .. } => common(rows.iter().map(|r| expr(r.get(c)?, &|_| None, around)), "default"),
        // (A function of one column: its call's. A record's columns have their own.)
        Plan::FunctionScan { calls, .. } => match calls.as_slice() {
            [SrfCall { ncols: 1, args, ty, .. }] if c == 0 => result(ty, args.iter().collect(), &|_| None, around),
            _ => None,
        },
        // (A function's body: its columns have the call's collation, not the body's. The others: not looked into.)
        _ => None,
    }
    .filter(|f| !f.0.is_empty())
}

/// The collation of a value of type `ty` made of `made_of`.
fn result(ty: &crate::types::DataType, made_of: Vec<&Expr>, col: &dyn Fn(usize) -> Found, around: Option<&Ctes>) -> Found {
    let own = ty.default_collation()?;
    common(made_of.into_iter().filter(|x| x.ty().collatable()).map(|x| expr(x, col, around)), own)
}

/// The collation `e` derives (assign_collations_walker), over columns of the collations `col` says.
fn expr(e: &Expr, col: &dyn Fn(usize) -> Found, around: Option<&Ctes>) -> Found {
    let ty = e.ty();
    ty.default_collation()?;
    crate::stack::grow(|| match e {
        // (A column's, wherever it comes from: not written here.)
        Expr::Col(c, _) => col(*c).map(|f| (f.0, false)),
        Expr::Collate(_, c, l) => Some((c.clone(), *l != crate::sql::binder::IMPLICIT_COLLATE)),
        Expr::CoerceToDomain(x, d) if let Some(c) = &d.coll => match crate::sql::binder::collate_under_casts(x) {
            Some((c, _)) => Some((c.to_string(), true)),
            None => Some((c.clone(), false)),
        },
        Expr::Const(..) => Some((ty.default_collation()?.to_string(), false)),
        Expr::Case { whens, else_, .. } => result(&ty, whens.iter().map(|(_, r)| r).chain(else_.as_deref()).collect(), col, around),
        Expr::Subquery(s) if s.call.is_some() => result(&ty, s.params.iter().collect(), col, around),
        Expr::Subquery(s) if s.kind == crate::sql::expr::SubqueryKind::Scalar && s.func.is_none() => {
            column(&s.plan, 0, around).map(|f| (f.0, false))
        }
        Expr::Call(..)
        | Expr::Cast(..)
        | Expr::Relabel(..)
        | Expr::CoerceToDomain(..)
        | Expr::SqlSyntax(_)
        | Expr::Coalesce(..)
        | Expr::MinMax(..)
        | Expr::NullIf(..)
        | Expr::Array(..)
        | Expr::Subscript(..) => result(&ty, e.children(), col, around),
        // (A value from outside, a composite's field, a placeholder.)
        _ => None,
    })
}
