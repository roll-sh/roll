//! Looking through syntax trees.

use mysql_parser::ast::{Expr, ExprKind as A, Over};

/// The expressions right under this one. A subquery is a world of its own: only what stands
/// beside it counts.
pub fn children(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        A::Literal(_) | A::Param(_) | A::Column(_) | A::UserVar(_) | A::SystemVar { .. } | A::Subquery(_) | A::Exists(_) | A::Values(_) | A::Default(_) => vec![],
        A::AssignUserVar { value: e, .. } | A::Not(e) | A::Unary { expr: e, .. } | A::Quantified { left: e, .. }
        | A::IsNull { expr: e, .. } | A::IsTruth { expr: e, .. } | A::InQuery { expr: e, .. } | A::Cast { expr: e, .. }
        | A::ConvertUsing { expr: e, .. } | A::Collate { expr: e, .. } | A::Extract { expr: e, .. } | A::GetFormat { locale: e, .. }
        | A::WeightString { expr: e, .. } | A::Match { against: e, .. } => vec![e],
        A::And(l) | A::Or(l) | A::Row(l) | A::Char { args: l, .. } | A::Func { args: l, .. } => l.iter().collect(),
        A::Binary { left: a, right: b, .. } | A::MemberOf { value: a, array: b } | A::DateAdd { date: a, amount: b, .. }
        | A::TimestampDiff { from: a, to: b, .. } => vec![a, b],
        A::Between { expr, low, high, .. } => vec![expr, low, high],
        A::InList { expr, list, .. } => std::iter::once(&**expr).chain(list).collect(),
        A::Like { expr, pattern, escape, .. } => [expr, pattern].into_iter().map(|e| &**e).chain(escape.as_deref()).collect(),
        A::Trim { remove, expr, .. } => remove.as_deref().into_iter().chain([&**expr]).collect(),
        A::Case { operand, whens, otherwise } => operand.as_deref().into_iter()
            .chain(whens.iter().flat_map(|(a, b)| [a, b]))
            .chain(otherwise.as_deref())
            .collect(),
        A::JsonValue(j) => vec![&j.doc, &j.path],
        A::Aggregate(a) => a.args.iter().chain(a.order_by.iter().map(|o| &o.expr)).chain(a.over.iter().flat_map(over)).collect(),
        A::Window(w) => w.args.iter().chain(over(&w.over)).collect(),
    }
}

/// A frame's edges are constants, and aren't here.
fn over(o: &Over) -> Vec<&Expr> {
    match o {
        Over::Named(_) => vec![],
        Over::Spec(s) => s.partition_by.iter().chain(s.order_by.iter().map(|o| &o.expr)).collect(),
    }
}

/// `f` holds for the expression or one under it.
pub fn any(e: &Expr, f: &mut impl FnMut(&Expr) -> bool) -> bool {
    f(e) || children(e).into_iter().any(|c| any(c, f))
}

/// It has an aggregate of its own block, so the block groups.
pub fn aggregates(e: &Expr) -> bool {
    any(e, &mut |e| matches!(&e.kind, A::Aggregate(a) if a.over.is_none()))
}

/// Neither aggregates, windows nor subqueries: the same thing wherever it stands.
pub fn is_plain(e: &Expr) -> bool {
    !any(e, &mut |e| {
        matches!(e.kind, A::Aggregate(_) | A::Window(_) | A::Subquery(_) | A::Exists(_) | A::InQuery { .. } | A::Quantified { .. } | A::AssignUserVar { .. })
    })
}
