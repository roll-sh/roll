//! Window functions: the rows of each partition in the window's order, and a value for each.

use super::sort::{Sorter, compare};
use super::spill::{Kept, List, Reader};
use super::work::{Charge, in_blocks};
use super::{Block, Cx, one_key, stored};
use crate::plan::{Edge, Expr, ExprKind, Order, Window, WindowFunction, WindowKind};
use crate::typing;
use mysql_types::agg::{State, Window as Ranking};
use mysql_types::{Collation, Error, Result, Row, Type, Value, cast};
use std::ops::Range;
use std::sync::Arc;

/// A row, and what the window asks of it.
struct Asked {
    row: Row,
    order: Row,
    /// By function: its arguments, and the values its frame's edges are at.
    args: Vec<(Row, [Value; 2])>,
}

/// The rows with each function's value in its slot. They are sorted on disk when they are many; only
/// the rows of one partition are in memory together.
pub async fn run(windows: &[Window], mut rows: Arc<Kept>, cx: &mut Cx<'_>, block: &mut Block) -> Result<Arc<Kept>> {
    let last = windows.iter().flat_map(|w| &w.functions).map(|f| f.slot).max().unwrap_or(0);
    for w in windows {
        // The partition's key as bytes, and then the window's order.
        let key = typing::column(0, Type::varchar(0, Collation::BINARY), false);
        let by: Vec<Order> = std::iter::once(Order { expr: key, desc: false }).chain(w.order.iter().cloned()).collect();
        let mut sorter = Sorter::new(usize::MAX, &cx.budget);
        let mut each = Reader::new(rows);
        let mut width = 0;
        while let Some(mut row) = each.next().await? {
            cx.step().await?;
            row.resize(row.len().max(last + 1), Value::Null);
            width = row.len();
            let mut partition = Vec::new();
            for e in &w.partition {
                one_key(&block.value(cx, e, &row).await?, &e.ty, &mut partition)?;
            }
            let mut key = Vec::with_capacity(by.len());
            key.push(Value::bytes(partition));
            for o in &w.order {
                let mut v = block.value(cx, &o.expr, &row).await?;
                stored(&mut v, &o.expr.ty);
                key.push(v);
            }
            // Behind the row: each function's arguments, and its edges.
            let mut asked = Vec::new();
            for f in &w.functions {
                let mut args = block.values(cx, f.args(), &row).await?;
                // (An aggregate of a constant has nothing of a row in it, and all its digits.)
                let constant = |e: &Expr| matches!((&f.kind, &e.kind), (WindowKind::Aggregate(_), ExprKind::Const(_)));
                args.iter_mut().zip(f.args()).filter(|(_, e)| !constant(e)).for_each(|(v, e)| stored(v, &e.ty));
                asked.append(&mut args);
                for e in [&f.frame.start, &f.frame.end] {
                    asked.push(match e {
                        Edge::Value(e, _) => block.value(cx, e, &row).await?,
                        _ => Value::Null,
                    });
                }
            }
            row.append(&mut asked);
            sorter.push(key, row, &by).await?;
        }
        let mut sorted = sorter.finish(&by).await?;
        let mut out = List::new(&cx.budget);
        let (mut here, mut its, mut charge) = (Vec::new(), Value::Null, cx.charge());
        while let Some(batch) = sorted.pairs(&by).await? {
            cx.step().await?;
            for (mut key, mut row) in batch {
                let order = key.split_off(1);
                let partition = key.pop().expect("it is the first");
                if partition != its && !here.is_empty() {
                    give(std::mem::take(&mut here), w, &mut out, cx).await?;
                    charge.clear();
                }
                its = partition;
                // (Their blocks count for the sort, which is there as long as its rows are.)
                charge.add(in_blocks(&row) + in_blocks(&order))?;
                let mut rest = row.split_off(width).into_iter();
                let args = w.functions.iter().map(|f| {
                    let values = rest.by_ref().take(f.args().len()).collect();
                    (values, [rest.next().unwrap_or(Value::Null), rest.next().unwrap_or(Value::Null)])
                }).collect();
                here.push(Asked { row, order, args });
            }
        }
        give(here, w, &mut out, cx).await?;
        rows = out.finish().await?;
    }
    Ok(rows)
}

impl WindowFunction {
    fn args(&self) -> &[Expr] {
        match &self.kind {
            WindowKind::Aggregate(a) => &a.args,
            WindowKind::Ranking(_, args, _) => args,
        }
    }
}

/// A whole partition, with its functions' values.
async fn give(mut rows: Vec<Asked>, w: &Window, out: &mut List, cx: &mut Cx<'_>) -> Result<()> {
    // Their values are in memory twice for a moment, here and in the list.
    let (mut charge, mut met) = (cx.charge(), 0);
    for (n, f) in w.functions.iter().enumerate() {
        let values = partition(&rows, &w.order, n, f, &mut charge, cx).await?;
        let ty = match &f.kind {
            WindowKind::Aggregate(a) => &a.func.as_ref().expect("a function").0.ty,
            WindowKind::Ranking(_, _, ty) => ty,
        };
        for (a, mut v) in rows.iter_mut().zip(values) {
            cx.row(&mut met).await?;
            stored(&mut v, ty);
            a.row[f.slot] = v;
        }
    }
    for a in rows {
        cx.row(&mut met).await?;
        out.push(a.row).await?;
    }
    Ok(())
}

/// One function's value for each row of a partition.
async fn partition(rows: &[Asked], by: &[Order], n: usize, f: &WindowFunction, charge: &mut Charge, cx: &mut Cx<'_>) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(rows.len());
    let mut peers = 0..0;
    let mut groups = 0u64;
    // An aggregate goes on from the frame before when that only grew at its end.
    let mut running: Option<(Range<usize>, State)> = None;
    for at in 0..rows.len() {
        cx.step().await?;
        if at >= peers.end {
            groups += (at > 0) as u64;
            peers = at..at + rows[at..].iter().take_while(|r| compare(&r.order, &rows[at].order, by).is_eq()).count();
        }
        let args = &rows[at].args[n].0;
        let mut value = match &f.kind {
            WindowKind::Aggregate(a) => {
                let frame = frame(rows, by, n, f, at, &peers, cx)?;
                let func = &a.func.as_ref().expect("a function").0;
                let (seen, mut state) = match running.take() {
                    Some((r, s)) if r.start == frame.start && r.end <= frame.end => (r.end, s),
                    _ => (frame.start, func.state()),
                };
                cx.turn().await?;
                for r in &rows[seen..frame.end] {
                    state.add(func, &r.args[n].0, cx.env)?;
                }
                let v = state.finish(func, cx.env)?;
                running = Some((frame, state));
                v
            }
            WindowKind::Ranking(w, exprs, ty) => match w {
                Ranking::Lag | Ranking::Lead | Ranking::FirstValue | Ranking::LastValue | Ranking::NthValue => {
                    let frame = if w.uses_frame() { frame(rows, by, n, f, at, &peers, cx)? } else { 0..rows.len() };
                    let count = match (w, args.get(1)) {
                        (Ranking::NthValue, Some(v)) => positive(v, "nth_value")?,
                        (_, Some(v)) => whole(v, w)?,
                        (_, None) => 1,
                    };
                    match w.source(at as u64, rows.len() as u64, &(frame.start as u64..frame.end as u64), count) {
                        Some(from) => {
                            let v = &rows[from as usize].args[n].0[0];
                            if exprs[0].ty == *ty || v.is_null() { v.clone() } else { cast::cast(v, &exprs[0].ty, ty, cx.env)? }
                        }
                        None => match args.get(2) {
                            Some(v) if !v.is_null() => cast::cast(v, &exprs[2].ty, ty, cx.env)?,
                            _ => Value::Null,
                        },
                    }
                }
                _ => {
                    let buckets = match args.first() {
                        Some(v) => positive(v, "ntile")?,
                        None => 1,
                    };
                    w.number(at as u64, rows.len() as u64, &(peers.start as u64..peers.end as u64), groups, buckets)
                }
            },
        };
        value.keep();
        charge.add(value.holds())?;
        out.push(value);
    }
    Ok(out)
}

fn positive(v: &Value, name: &str) -> Result<u64> {
    match v {
        Value::Int(n) if *n > 0 => Ok(*n as u64),
        Value::UInt(n) if *n > 0 => Ok(*n),
        _ => Err(Error::new(1210, format!("Incorrect arguments to {name}"))),
    }
}

fn whole(v: &Value, w: &Ranking) -> Result<u64> {
    match v {
        Value::Int(n) if *n >= 0 => Ok(*n as u64),
        Value::UInt(n) => Ok(*n),
        _ => Err(Error::new(1210, format!("Incorrect arguments to {}", if *w == Ranking::Lag { "lag" } else { "lead" }))),
    }
}

/// The rows of a row's frame.
fn frame(rows: &[Asked], by: &[Order], n: usize, f: &WindowFunction, at: usize, peers: &Range<usize>, cx: &mut Cx<'_>) -> Result<Range<usize>> {
    let len = rows.len();
    let step = |by: i64| (at as i64).saturating_add(by).clamp(0, len as i64) as usize;
    let null = f.frame.rows || by.first().is_none_or(|_| rows[at].order[0].is_null());
    let start = match &f.frame.start {
        Edge::Unbounded => 0,
        Edge::Current => if f.frame.rows { at } else { peers.start },
        Edge::Rows(n) => step(*n),
        // NULL is as far from any value as it is: its peers alone.
        Edge::Value(..) if null => peers.start,
        Edge::Value(_, c) => {
            let edge = &rows[at].args[n].1[0];
            first(rows, |r| Ok(match c.0.compare(&r.order[0], edge, cx.env)? {
                Some(o) => if by[0].desc { o.is_le() } else { o.is_ge() },
                // NULLs are before the values, or after them when these descend.
                None => by[0].desc,
            }))?
        }
    };
    let end = match &f.frame.end {
        Edge::Unbounded => len,
        Edge::Current => if f.frame.rows { at + 1 } else { peers.end },
        Edge::Rows(n) => step(n.saturating_add(1)),
        Edge::Value(..) if null => peers.end,
        Edge::Value(_, c) => {
            let edge = &rows[at].args[n].1[1];
            first(rows, |r| Ok(match c.0.compare(&r.order[0], edge, cx.env)? {
                Some(o) => if by[0].desc { o.is_lt() } else { o.is_gt() },
                None => by[0].desc,
            }))?
        }
    };
    Ok(start.min(end)..end)
}

/// The first row that `is`, of rows where all after such a one are.
fn first(rows: &[Asked], mut is: impl FnMut(&Asked) -> Result<bool>) -> Result<usize> {
    let (mut low, mut high) = (0, rows.len());
    while low < high {
        let middle = (low + high) / 2;
        if is(&rows[middle])? { high = middle } else { low = middle + 1 }
    }
    Ok(low)
}
