//! `OVER (…)`.

use super::*;
use crate::plan::{Collect, Edge, Frame, Order, Window, WindowFunction, WindowKind};
use mysql_parser::ast::{FrameBound, FrameOffset, FrameUnit, Over, WindowSpec};
use mysql_types::{Coercibility, Value};

/// Slots of window functions before their row's width is known: they come after everything else.
pub(super) const WINDOW_SLOTS: usize = 1 << 40;

/// Windows named in windows: a name can't lead back to itself.
const MAX_NAMES: usize = 64;

impl Binder<'_> {
    /// A window function's place in the row. They are seen in the select list and ORDER BY alone.
    pub(super) fn over(&mut self, kind: WindowKind, ty: Type, nullable: bool, over: &Over) -> Bound<Expr> {
        let name = match &kind {
            WindowKind::Aggregate(a) => format!("{:?}", a.func.as_ref().map(|f| f.0.kind)).trim_start_matches("Some(").trim_end_matches(')').to_lowercase(),
            WindowKind::Ranking(w, ..) => ranking_word(*w).to_string(),
        };
        if !matches!(self.block().clause, "field list" | "order clause") {
            return Err(Error::new(3593, format!("You cannot use the window function '{}' in this context.'", name)).into());
        }
        // (Its numbers come out of a table, as a derived table's do.)
        let ty = ty.counted().given_out();
        let spec = self.window_spec(over, 0)?;
        let partition = self.exprs(&spec.partition_by)?;
        let mut order = Vec::with_capacity(spec.order_by.len());
        for o in &spec.order_by {
            // `ORDER BY 1` in a window is a constant, no column's place.
            order.push(Order { expr: self.expr(&o.expr)?, desc: o.desc });
        }
        if partition.iter().chain(order.iter().map(|o| &o.expr)).any(has_window) {
            return Err(Error::new(3593, format!("You cannot use the window function '{}' in this context.'", name)).into());
        }
        let frame = self.frame(spec.frame.as_ref(), &order)?;
        let b = self.block();
        let slot = WINDOW_SLOTS + b.windows.iter().map(|w| w.functions.len()).sum::<usize>();
        let function = WindowFunction { kind, frame, slot };
        match b.windows.iter_mut().find(|w| w.partition == partition && w.order == order) {
            Some(w) => w.functions.push(function),
            None => b.windows.push(Window { partition, order, functions: vec![function] }),
        }
        Ok(typing::column(slot, ty, nullable))
    }

    /// The window written out: a name replaced by what it stands for.
    fn window_spec(&mut self, over: &Over, depth: usize) -> Bound<WindowSpec> {
        let named = |b: &Block, n: &Ident| {
            b.window_names.iter().find(|(w, _)| same_name(&w.name, &n.name)).map(|(_, s)| s.clone())
                .ok_or_else(|| Error::new(3579, format!("Window name '{}' is not defined.", n.name)))
        };
        if depth > MAX_NAMES {
            return Err(Error::new(3580, "There is a circularity in the window dependency graph.").into());
        }
        let spec = match over {
            Over::Named(n) => named(self.block(), n)?,
            Over::Spec(s) => s.clone(),
        };
        let Some(base) = &spec.base else { return Ok(spec) };
        let base = Over::Spec(named(self.block(), base)?);
        let base = self.window_spec(&base, depth + 1)?;
        if !spec.partition_by.is_empty() {
            return Err(Error::new(3581, "A window which depends on another cannot define partitioning.").into());
        }
        if base.frame.is_some() {
            return Err(Error::new(3582, "Window '<unnamed window>' has a frame definition, so cannot be referenced by another window.").into());
        }
        if !base.order_by.is_empty() && !spec.order_by.is_empty() {
            return Err(Error::new(3583, "Window '<unnamed window>' cannot inherit '<unnamed window>' since both contain an ORDER BY clause.").into());
        }
        let order_by = if base.order_by.is_empty() { spec.order_by } else { base.order_by };
        Ok(WindowSpec { base: None, partition_by: base.partition_by, order_by, frame: spec.frame, span: spec.span })
    }

    fn frame(&mut self, f: Option<&ast::Frame>, order: &[Order]) -> Bound<Frame> {
        let Some(f) = f else {
            // Up to the row's peers; without an order all are peers.
            let end = if order.is_empty() { Edge::Unbounded } else { Edge::Current };
            return Ok(Frame { rows: false, start: Edge::Unbounded, end });
        };
        let rows = f.unit == FrameUnit::Rows;
        let start = self.edge(&f.start, rows, true, order)?;
        let end = match &f.end {
            Some(e) => self.edge(e, rows, false, order)?,
            None => Edge::Current,
        };
        Ok(Frame { rows, start, end })
    }

    fn edge(&mut self, b: &FrameBound, rows: bool, start: bool, order: &[Order]) -> Bound<Edge> {
        let (offset, back) = match b {
            FrameBound::UnboundedPreceding if start => return Ok(Edge::Unbounded),
            FrameBound::UnboundedPreceding => return Err(Error::new(3585, "Window '<unnamed window>': frame end cannot be UNBOUNDED PRECEDING.").into()),
            FrameBound::UnboundedFollowing if !start => return Ok(Edge::Unbounded),
            FrameBound::UnboundedFollowing => return Err(Error::new(3584, "Window '<unnamed window>': frame start cannot be UNBOUNDED FOLLOWING.").into()),
            FrameBound::CurrentRow => return Ok(Edge::Current),
            FrameBound::Preceding(o) => (o, true),
            FrameBound::Following(o) => (o, false),
        };
        let wrong = || Error::new(3586, "Window '<unnamed window>': frame start or end is negative, NULL or of non-integral type");
        if rows {
            let FrameOffset::Rows(e) = offset else { return Err(Error::new(3596, "Window '<unnamed window>': INTERVAL can only be used with RANGE frames.").into()) };
            let n = match self.integer(e)?.kind {
                ExprKind::Const(Value::Int(n)) => Some(n).filter(|n| *n >= 0),
                ExprKind::Const(Value::UInt(n)) => i64::try_from(n).ok(),
                // While the statement is prepared nobody knows it.
                _ if matches!(e.kind, ast::ExprKind::Param(_)) && self.settings.executes == PREPARE => Some(0),
                _ => None,
            }.ok_or_else(wrong)?;
            return Ok(Edge::Rows(if back { -n } else { n }));
        }
        // The value the edge is at: the row's own, less or more. A descending order goes the other way.
        let [by] = order else {
            return Err(Error::new(3587, "Window '<unnamed window>' with RANGE N PRECEDING/FOLLOWING frame requires exactly one ORDER BY expression, of numeric or temporal type").into());
        };
        let down = back != by.desc;
        let at = match offset {
            FrameOffset::Rows(e) => {
                let e = self.expr(e)?;
                if !by.expr.ty.is_numeric() {
                    return Err(Error::new(3589, "Window '<unnamed window>' with RANGE frame has ORDER BY expression of datetime type. Only INTERVAL bound value allowed.").into());
                }
                self.types.call(if down { "-" } else { "+" }, vec![by.expr.clone(), e])?
            }
            FrameOffset::Interval(e, unit) => {
                let e = self.expr(e)?;
                if !by.expr.ty.is_temporal() {
                    return Err(Error::new(3590, "Window '<unnamed window>' with RANGE frame has ORDER BY expression of numeric type, INTERVAL bound value not allowed.").into());
                }
                self.types.with_unit(if down { "date_sub" } else { "date_add" }, *unit, vec![by.expr.clone(), e])?
            }
        };
        let by = self.types.comparator(&by.expr, &at)?;
        Ok(Edge::Value(at, by))
    }

    /// An aggregate over a window: its arguments are those of the phase it stands in.
    pub(super) fn aggregate_over(&mut self, a: &ast::Aggregate, over: &Over) -> Bound<Expr> {
        if a.distinct || !a.order_by.is_empty() {
            return Err(Error::unsupported("<window function>(DISTINCT ..)").into());
        }
        let mut args = self.aggregated(a.func, &a.args)?;
        if matches!(a.func, ast::AggregateFunc::Min | ast::AggregateFunc::Max) {
            args = args.into_iter().map(|e| self.types.text(e)).collect::<Result<_, _>>()?;
        }
        let func = self.types.collect(a.func, &args, a.separator.as_deref())?;
        let (ty, nullable, weight) = (func.ty.clone(), func.nullable, func.coercibility);
        let made = Aggregate { func: Some(Collect(Arc::new(func))), grouping: vec![], distinct: false, args, order: vec![], separator: vec![], ty: ty.clone() };
        let found = self.over(WindowKind::Aggregate(made), ty, nullable, over)?;
        Ok(typing::weighing(self.types.of_aggregate(found)?, weight))
    }

    /// LAG(value, how far, what else) and its like: how far is an integer, and what else of the value's type.
    fn reached(&mut self, list: &[ast::Expr]) -> Bound<Vec<Expr>> {
        let mut out = match list {
            [v, _, other] => { let (a, b) = self.pair(v, other)?; vec![a, b] }
            [v, ..] => vec![self.expr(v)?],
            [] => vec![],
        };
        if let Some(n) = list.get(1) {
            // (Of a text the digits at its beginning count, as in a LIMIT.)
            out.insert(1, self.integer(n)?);
        }
        out.into_iter().map(|e| Ok(self.types.text(e)?)).collect()
    }

    pub(super) fn window_call(&mut self, w: &ast::WindowCall) -> Bound<Expr> {
        let args: Vec<Expr> = match w.func {
            ast::WindowFunc::Ntile => w.args.iter().map(|a| self.integer(a)).collect::<Bound<_>>()?,
            ast::WindowFunc::Lag | ast::WindowFunc::Lead | ast::WindowFunc::NthValue => self.reached(&w.args)?,
            _ => self.exprs(&w.args)?.into_iter().map(|e| self.types.text(e)).collect::<Result<_, _>>()?,
        };
        let name = ranking_name(w.func);
        let func = mysql_types::agg::Window::by_name(name).ok_or_else(|| Error::unsupported(name))?;
        let (ty, nullable) = self.types.window(func, &args);
        let weight = args.iter().filter(|e| e.ty.is_string()).map(|e| e.strength).min().unwrap_or(Coercibility::Numeric);
        Ok(typing::weighing(self.over(WindowKind::Ranking(func, args, ty.clone()), ty, nullable, &w.over)?, weight))
    }
}

fn ranking_word(w: mysql_types::agg::Window) -> &'static str {
    use mysql_types::agg::Window::*;
    match w {
        RowNumber => "row_number",
        Rank => "rank",
        DenseRank => "dense_rank",
        PercentRank => "percent_rank",
        CumeDist => "cume_dist",
        Ntile => "ntile",
        Lag => "lag",
        Lead => "lead",
        FirstValue => "first_value",
        LastValue => "last_value",
        NthValue => "nth_value",
    }
}

fn ranking_name(f: ast::WindowFunc) -> &'static str {
    use ast::WindowFunc::*;
    match f {
        RowNumber => "row_number",
        Rank => "rank",
        DenseRank => "dense_rank",
        PercentRank => "percent_rank",
        CumeDist => "cume_dist",
        Ntile => "ntile",
        Lag => "lag",
        Lead => "lead",
        FirstValue => "first_value",
        LastValue => "last_value",
        NthValue => "nth_value",
    }
}

pub(super) fn has_window(e: &Expr) -> bool {
    e.any(&mut |e| matches!(e.kind, ExprKind::Slot(n) if n >= WINDOW_SLOTS))
}

/// Window functions' slots are the ones after `width`, now that it's known.
pub(super) fn settle(exprs: &mut [Expr], windows: &mut [Window], width: usize) {
    for e in exprs {
        e.change(&mut |e| {
            if let ExprKind::Slot(n) = &mut e.kind && *n >= WINDOW_SLOTS {
                *n = *n - WINDOW_SLOTS + width;
            }
        });
    }
    windows.iter_mut().flat_map(|w| &mut w.functions).for_each(|f| f.slot = f.slot - WINDOW_SLOTS + width);
}
