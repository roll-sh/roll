//! Window functions: the rows of each partition in the window's order, and a value for each.

use super::sort::compare;
use super::{Block, Cx, one_key, stored};
use crate::plan::{Edge, Order, Window, WindowFunction, WindowKind};
use mysql_types::agg::{State, Window as Ranking};
use mysql_types::{Error, Result, Row, Value, cast};
use std::ops::Range;

/// A row, and what the window asks of it.
struct Asked {
    row: Row,
    partition: Vec<u8>,
    order: Row,
    /// By function: its arguments, and the values its frame's edges are at.
    args: Vec<(Row, [Value; 2])>,
}

/// The rows with each function's value in its slot.
pub async fn run(windows: &[Window], mut rows: Vec<Row>, cx: &mut Cx<'_>, block: &mut Block) -> Result<Vec<Row>> {
    let last = windows.iter().flat_map(|w| &w.functions).map(|f| f.slot).max().unwrap_or(0);
    // What the rows themselves take is the caller's to count.
    let mut charge = cx.charge();
    for w in windows {
        charge.clear();
        let mut asked = Vec::with_capacity(rows.len());
        for mut row in rows {
            cx.killer.check()?;
            row.resize(row.len().max(last + 1), Value::Null);
            let mut partition = Vec::new();
            for e in &w.partition {
                one_key(&block.value(cx, e, &row).await?, &e.ty, &mut partition)?;
            }
            let mut by = Vec::with_capacity(w.order.len());
            for o in &w.order {
                by.push(block.value(cx, &o.expr, &row).await?);
            }
            let mut args = Vec::with_capacity(w.functions.len());
            for f in &w.functions {
                let its = match &f.kind {
                    WindowKind::Aggregate(a) => &a.args,
                    WindowKind::Ranking(_, args, _) => args,
                };
                let values = block.values(cx, its, &row).await?;
                let mut edges = [Value::Null, Value::Null];
                for (at, e) in edges.iter_mut().zip([&f.frame.start, &f.frame.end]) {
                    if let Edge::Value(e, _) = e {
                        *at = block.value(cx, e, &row).await?;
                    }
                }
                charge.row(&values)?;
                args.push((values, edges));
            }
            charge.add(partition.len())?;
            charge.row(&by)?;
            asked.push(Asked { row, partition, order: by, args });
        }
        asked.sort_by(|a, b| a.partition.cmp(&b.partition).then_with(|| compare(&a.order, &b.order, &w.order)));
        let mut from = 0;
        while from < asked.len() {
            let len = asked[from..].iter().take_while(|a| a.partition == asked[from].partition).count();
            for (n, f) in w.functions.iter().enumerate() {
                let values = partition(&asked[from..from + len], &w.order, n, f, cx)?;
                let ty = match &f.kind {
                    WindowKind::Aggregate(a) => &a.func.as_ref().expect("a function").0.ty,
                    WindowKind::Ranking(_, _, ty) => ty,
                };
                for (a, mut v) in asked[from..from + len].iter_mut().zip(values) {
                    stored(&mut v, ty);
                    a.row[f.slot] = v;
                }
            }
            from += len;
        }
        rows = asked.into_iter().map(|a| a.row).collect();
    }
    Ok(rows)
}

/// One function's value for each row of a partition.
fn partition(rows: &[Asked], by: &[Order], n: usize, f: &WindowFunction, cx: &mut Cx<'_>) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(rows.len());
    let mut peers = 0..0;
    let mut groups = 0u64;
    // An aggregate goes on from the frame before when that only grew at its end.
    let mut running: Option<(Range<usize>, State)> = None;
    for at in 0..rows.len() {
        cx.killer.check()?;
        if at >= peers.end {
            groups += (at > 0) as u64;
            peers = at..at + rows[at..].iter().take_while(|r| compare(&r.order, &rows[at].order, by).is_eq()).count();
        }
        let args = &rows[at].args[n].0;
        out.push(match &f.kind {
            WindowKind::Aggregate(a) => {
                let frame = frame(rows, by, n, f, at, &peers, cx)?;
                let func = &a.func.as_ref().expect("a function").0;
                let (seen, mut state) = match running.take() {
                    Some((r, s)) if r.start == frame.start && r.end <= frame.end => (r.end, s),
                    _ => (frame.start, func.state()),
                };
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
        });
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
