//! Looking through syntax trees.

use futures::future::BoxFuture;
use std::pin::Pin;
use std::panic::Location;
use std::task::{Context, Poll};
use mysql_parser::ast::{ColumnName, Expr, ExprKind as A, Join, JoinOn, NamedTable, ObjectName, Over, Query, QueryBody, Select, SelectItem, TableRef, TableRefKind, WindowSpec};

/// Calls `f` with at least `least` bytes of stack before it, on a new one of `more` if there are fewer. `least` is
/// twice what the longest way takes from here to the next that asks, unoptimised. Debug builds hold it to that with
/// `ROLL_STACK=tight`: every `f` has half of `least` then and no more, whatever thread it is on. And with
/// `ROLL_STACK=measure` they say which steps take more.
#[track_caller]
pub fn stack<T>(least: usize, more: usize, f: impl FnOnce() -> T) -> T {
    stack_at(Location::caller(), least, more, f)
}

/// The same, asked for by `_at`.
fn stack_at<T>(_at: &'static Location<'static>, least: usize, more: usize, f: impl FnOnce() -> T) -> T {
    #[cfg(debug_assertions)]
    if let Some(mode) = watched::MODE.as_deref() {
        return watched::stack(mode, _at, least, more, f);
    }
    stacker::maybe_grow(least, more, f)
}

#[cfg(debug_assertions)]
mod watched {
    use std::collections::HashMap;
    use std::panic::Location;
    use std::sync::{LazyLock, Mutex};

    pub static MODE: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("ROLL_STACK").ok().filter(|m| m == "tight" || m == "measure"));
    /// Who asked: how often, and the most that was taken.
    type Known = HashMap<&'static Location<'static>, (usize, usize)>;
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);
    /// So much right below isn't looked at: the frames of what looks are there.
    const NEAR: usize = 16 << 10;
    const PAINT: u8 = 0xa5;

    pub fn stack<T>(mode: &str, at: &'static Location<'static>, least: usize, more: usize, f: impl FnOnce() -> T) -> T {
        if mode == "tight" {
            return stacker::grow(least / 2, f);
        }
        let times = {
            let mut known = KNOWN.lock().unwrap();
            let k = known.entry(at).or_default();
            k.0 += 1;
            k.0
        };
        // Each has a stack of its own: what is taken there is taken by this step alone.
        stacker::grow(more, || {
            if times > 40 && times % 512 != 0 {
                return f();
            }
            let here = 0u8;
            let top = std::ptr::from_ref(&here).cast_mut().wrapping_sub(NEAR);
            let bottom = top.wrapping_sub(least);
            // SAFETY: below this frame, and those of the calls here, is nothing yet, and `more` is more than `least`.
            unsafe { std::ptr::write_bytes(bottom, PAINT, least) };
            let out = f();
            // SAFETY: the same bytes, whoever wrote to them has returned.
            let below = unsafe { std::slice::from_raw_parts(bottom, least) };
            let left = below.chunks(1024).take_while(|c| c.iter().all(|b| *b == PAINT)).count() * 1024;
            let took = NEAR + least - left.min(least);
            let mut known = KNOWN.lock().unwrap();
            let k = known.entry(at).or_default();
            if took > least / 2 && took > k.1 + (8 << 10) {
                k.1 = took;
                eprintln!("ROLL_STACK {} KB of {} KB: {at}", took >> 10, least >> 10);
            }
            out
        })
    }
}

/// Calls `f`, which goes one level deeper into something, on more stack if little is left. A tree is at
/// most 256 levels high (`mysql_parser::Mode::max_depth`), and some of our frames are large.
#[track_caller]
pub fn deeper<T>(f: impl FnOnce() -> T) -> T {
    crate::bounds::step();
    // More than any of our frames takes, unoptimised, with what it calls before it comes here again.
    stack(384 << 10, 4 << 20, f)
}

/// Calls `f`, which goes into the many parts of a long statement one after the other: each of them would
/// be given a stack of its own by [`deeper`], and the kernel takes its time for that, if this one ends
/// just where they begin. A short statement isn't worth one.
#[track_caller]
pub fn roomy<T>(length: usize, f: impl FnOnce() -> T) -> T {
    if length > 4 << 10 { stack(3 << 19, 8 << 20, f) } else { deeper(f) }
}

/// Calls `f`, which goes into the parts of an expression for a row, one after the other: like [`roomy`], for what is
/// asked so often that it has to be cheap when there is stack enough.
#[track_caller]
pub fn ahead<T>(f: impl FnOnce() -> T) -> T {
    stack(768 << 10, 4 << 20, f)
}

/// Trees higher than this get a stack for all their levels at once ([`tall`]): cloning, comparing and
/// dropping them are the compiler's code, which asks for none.
const TALL: u32 = 32;
/// Enough for the highest tree there can be, unoptimised.
const TALL_STACK: usize = 24 << 20;
/// What a level of something that nests should have ([`nested`]): a plan's node for each batch, a cascade. More than
/// is asked for in it for every row, for the same reason as below.
const LEVEL_STACK: usize = 1 << 20;
/// What a statement and its large steps should have before them, whatever called them: clearly more than anything asks
/// for that is done for every value or row ([`ahead`]). Or one that began with a little more than that would fetch
/// a stack for each of them, and the kernel's work is many times theirs. And less than a worker has in all.
pub const STEP_STACK: usize = 3 << 19;
pub const MORE_STACK: usize = 8 << 20;
/// Calls `f`, which takes a tree of this height apart.
#[track_caller]
pub fn tall<T>(height: u32, f: impl FnOnce() -> T) -> T {
    if height > TALL { stack(TALL_STACK, TALL_STACK + (4 << 20), f) } else { f() }
}

/// A future that polls others inside it to any depth: a plan's steps, cascades. Without it a query of
/// some nested joins ends a worker's stack, and with it the whole process.
pub struct Deep<'s, T> {
    /// `None` once it is dropped.
    inner: Option<BoxFuture<'s, T>>,
    /// What it needs before it, and what it is given when there is less.
    stack: (usize, usize),
    /// Who made it.
    at: &'static Location<'static>,
}

/// One level of something that nests.
#[track_caller]
pub fn nested<'s, T>(f: impl Future<Output = T> + Send + 's) -> Deep<'s, T> {
    Deep { inner: Some(Box::pin(f)), stack: (LEVEL_STACK, 4 << 20), at: Location::caller() }
}

/// A future too large for what may be left of a stack: a statement, and each of its large steps.
#[track_caller]
pub fn deep<'s, T>(f: impl Future<Output = T> + Send + 's) -> Deep<'s, T> {
    Deep { inner: Some(Box::pin(f)), stack: (STEP_STACK, MORE_STACK), at: Location::caller() }
}

/// A future that owns a tree of this height.
#[track_caller]
pub fn owning<'s, T>(height: u32, f: impl Future<Output = T> + Send + 's) -> Deep<'s, T> {
    let stack = if height > TALL { (TALL_STACK, TALL_STACK + (8 << 20)) } else { (STEP_STACK, MORE_STACK) };
    Deep { inner: Some(Box::pin(f)), stack, at: Location::caller() }
}

impl<T> Future for Deep<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let (least, more) = self.stack;
        let at = self.at;
        let inner = self.inner.as_mut().expect("polled before it is dropped");
        stack_at(at, least, more, || inner.as_mut().poll(cx))
    }
}

/// A statement that is cancelled is dropped where it stands, with all it holds.
impl<T> Drop for Deep<'_, T> {
    fn drop(&mut self) {
        let (least, more) = self.stack;
        if let Some(inner) = self.inner.take() {
            stack_at(self.at, least, more, || drop(inner));
        }
    }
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
    /// `TABLE t`
    fn whole(&mut self, _: &ObjectName) {}
    /// A variable or a parameter.
    fn variable(&mut self) {}
    /// Any expression, before those under it.
    fn expression(&mut self, _: &mut Expr) {}
    /// A SELECT, before all that is in it.
    fn select(&mut self, _: &Select) {}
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
            f.select(s);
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
        QueryBody::Table(n) => f.whole(n),
        QueryBody::SetOperation(s) => {
            body(&mut s.first, f);
            s.rest.iter_mut().for_each(|a| body(&mut a.body, f));
        }
        QueryBody::Nested(q) => names(q, f),
    }
}

pub fn table(t: &mut TableRef, f: &mut impl Names) {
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

pub fn expr(e: &mut Expr, f: &mut impl Names) {
    deeper(|| expr_here(e, f))
}

fn expr_here(e: &mut Expr, f: &mut impl Names) {
    f.expression(e);
    match &mut e.kind {
        A::Column(name) | A::Values(name) => f.column(name),
        A::Default(name) => name.iter_mut().for_each(|n| f.column(n)),
        A::Literal(_) => {}
        A::Param(_) | A::UserVar(_) | A::SystemVar { .. } => f.variable(),
        A::Subquery(q) | A::Exists(q) => names(q, f),
        A::InQuery { expr: e, query, .. } | A::Quantified { left: e, query, .. } => {
            expr(e, f);
            names(query, f);
        }
        A::AssignUserVar { value: e, .. } => {
            f.variable();
            expr(e, f);
        }
        A::Not(e) | A::Unary { expr: e, .. } | A::IsNull { expr: e, .. } | A::IsTruth { expr: e, .. }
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

/// How often a query names a table, wherever in it.
pub fn named(q: &Query, table: &str) -> usize {
    struct Count<'a>(&'a str, usize);
    impl Names for Count<'_> {
        fn column(&mut self, _: &mut ColumnName) {}
        fn table(&mut self, t: &mut NamedTable) {
            self.1 += (t.name.schema.is_none() && crate::catalog::same_name(&t.name.name.name, self.0)) as usize;
        }
        fn items(&mut self, _: &mut Vec<SelectItem>) {}
        fn join(&mut self, _: &mut Join) {}
        fn whole(&mut self, t: &ObjectName) {
            self.1 += (t.schema.is_none() && crate::catalog::same_name(&t.name.name, self.0)) as usize;
        }
    }
    let mut count = Count(table, 0);
    names(&mut q.clone(), &mut count);
    count.1
}
