//! Looking through syntax trees.

use futures::future::BoxFuture;
use std::pin::Pin;
use std::task::{Context, Poll};
use mysql_parser::ast::{ColumnName, Expr, ExprKind as A, Join, JoinOn, NamedTable, Over, Query, QueryBody, SelectItem, TableRef, TableRefKind, WindowSpec};

/// Calls `f`, which goes one level deeper into something, on more stack if little is left. A tree is at
/// most 256 levels high (`mysql_parser::Mode::max_depth`), and some of our frames are large.
pub fn deeper<T>(f: impl FnOnce() -> T) -> T {
    // More than any of our frames takes, unoptimised, with what it calls before it comes here again.
    stacker::maybe_grow(384 << 10, 4 << 20, f)
}

/// A future that polls others inside it to any depth: a plan's steps, cascades. Without it a query of
/// some nested joins ends a worker's stack, and with it the whole process.
pub struct Deep<'s, T>(pub BoxFuture<'s, T>);

impl<T> Future for Deep<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        deeper(|| self.0.as_mut().poll(cx))
    }
}

/// A future too large for what may be left of a stack: a statement, and each of its large steps.
pub fn deep<'s, T>(f: impl Future<Output = T> + Send + 's) -> Deep<'s, T> {
    Deep(Box::pin(f))
}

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

/// Every column name and table name of a query, its subqueries' too, to be changed in place.
pub trait Names {
    fn column(&mut self, name: &mut ColumnName);
    fn table(&mut self, name: &mut NamedTable);
    /// The select list, before its expressions are gone through.
    fn items(&mut self, items: &mut Vec<SelectItem>);
    /// A join, before its condition is.
    fn join(&mut self, join: &mut Join);
}

pub fn names(q: &mut Query, f: &mut impl Names) {
    if let Some(w) = &mut q.with {
        w.tables.iter_mut().for_each(|t| names(&mut t.query, f));
    }
    body(&mut q.body, f);
    q.order_by.iter_mut().for_each(|o| expr(&mut o.expr, f));
    if let Some(l) = &mut q.limit {
        l.offset.iter_mut().for_each(|e| expr(e, f));
        expr(&mut l.count, f);
    }
}

fn body(b: &mut QueryBody, f: &mut impl Names) {
    match b {
        QueryBody::Select(s) => {
            s.from.iter_mut().for_each(|t| table(t, f));
            f.items(&mut s.items);
            for i in &mut s.items {
                if let SelectItem::Expr { expr: e, .. } = i {
                    expr(e, f);
                }
            }
            s.filter.iter_mut().chain(&mut s.group_by).chain(&mut s.having).for_each(|e| expr(e, f));
            s.windows.iter_mut().for_each(|(_, w)| window(w, f));
        }
        QueryBody::Values(rows) => rows.iter_mut().flatten().for_each(|e| expr(e, f)),
        QueryBody::Table(_) => {}
        QueryBody::SetOperation(s) => {
            body(&mut s.first, f);
            s.rest.iter_mut().for_each(|a| body(&mut a.body, f));
        }
        QueryBody::Nested(q) => names(q, f),
    }
}

fn table(t: &mut TableRef, f: &mut impl Names) {
    match &mut t.kind {
        TableRefKind::Table(n) => f.table(n),
        TableRefKind::Derived { query, .. } => names(query, f),
        TableRefKind::JsonTable(j) => expr(&mut j.doc, f),
        TableRefKind::List(l) => l.iter_mut().for_each(|t| table(t, f)),
        TableRefKind::Join(j) => {
            table(&mut j.left, f);
            table(&mut j.right, f);
            f.join(j);
            if let Some(JoinOn::On(e)) = &mut j.on {
                expr(e, f);
            }
        }
    }
}

fn window(w: &mut WindowSpec, f: &mut impl Names) {
    w.partition_by.iter_mut().for_each(|e| expr(e, f));
    w.order_by.iter_mut().for_each(|o| expr(&mut o.expr, f));
}

fn expr(e: &mut Expr, f: &mut impl Names) {
    deeper(|| expr_here(e, f))
}

fn expr_here(e: &mut Expr, f: &mut impl Names) {
    match &mut e.kind {
        A::Column(name) | A::Values(name) => f.column(name),
        A::Default(name) => name.iter_mut().for_each(|n| f.column(n)),
        A::Literal(_) | A::Param(_) | A::UserVar(_) | A::SystemVar { .. } => {}
        A::Subquery(q) | A::Exists(q) => names(q, f),
        A::InQuery { expr: e, query, .. } | A::Quantified { left: e, query, .. } => {
            expr(e, f);
            names(query, f);
        }
        A::AssignUserVar { value: e, .. } | A::Not(e) | A::Unary { expr: e, .. } | A::IsNull { expr: e, .. } | A::IsTruth { expr: e, .. }
        | A::Cast { expr: e, .. } | A::ConvertUsing { expr: e, .. } | A::Collate { expr: e, .. } | A::Extract { expr: e, .. }
        | A::GetFormat { locale: e, .. } | A::WeightString { expr: e, .. } => expr(e, f),
        A::Match { columns, against, .. } => {
            columns.iter_mut().for_each(|c| f.column(c));
            expr(against, f);
        }
        A::And(l) | A::Or(l) | A::Row(l) | A::Char { args: l, .. } | A::Func { args: l, .. } => l.iter_mut().for_each(|e| expr(e, f)),
        A::Binary { left: a, right: b, .. } | A::MemberOf { value: a, array: b } | A::DateAdd { date: a, amount: b, .. } | A::TimestampDiff { from: a, to: b, .. } => {
            expr(a, f);
            expr(b, f);
        }
        A::Between { expr: a, low, high, .. } => [a, low, high].into_iter().for_each(|e| expr(e, f)),
        A::InList { expr: a, list, .. } => std::iter::once(&mut **a).chain(list).for_each(|e| expr(e, f)),
        A::Like { expr: a, pattern, escape, .. } => {
            expr(a, f);
            expr(pattern, f);
            escape.iter_mut().for_each(|e| expr(e, f));
        }
        A::Trim { remove, expr: e, .. } => {
            remove.iter_mut().for_each(|e| expr(e, f));
            expr(e, f);
        }
        A::Case { operand, whens, otherwise } => {
            operand.iter_mut().for_each(|e| expr(e, f));
            for (a, b) in whens {
                expr(a, f);
                expr(b, f);
            }
            otherwise.iter_mut().for_each(|e| expr(e, f));
        }
        A::JsonValue(j) => {
            expr(&mut j.doc, f);
            expr(&mut j.path, f);
        }
        A::Aggregate(a) => {
            a.args.iter_mut().for_each(|e| expr(e, f));
            a.order_by.iter_mut().for_each(|o| expr(&mut o.expr, f));
            if let Some(Over::Spec(w)) = &mut a.over {
                window(w, f);
            }
        }
        A::Window(w) => {
            w.args.iter_mut().for_each(|e| expr(e, f));
            if let Over::Spec(s) = &mut w.over {
                window(s, f);
            }
        }
    }
}
