//! Window functions: the rows of each partition in the window's order, and a value for each.
//!
//! Where the functions' values are known as the rows go by, they are made then ([`passing`]). Else a partition is in memory while there is room
//! for it, and a larger one goes to disk and is gone through there ([`disk`]).

mod disk;
mod passing;

use super::aggregate::ROW;
use super::sort::{Sorter, compare};
use super::spill::{List, Reader};
use super::work::{Charge, in_blocks};
use super::{Block, Cursor, Cx, one_key, stored};
use crate::plan::{Edge, Expr, ExprKind, Order, Window, WindowFunction, WindowKind};
use crate::typing;
use mysql_types::agg::{State, Window as Ranking};
use mysql_types::{Collation, Env, Error, Result, Row, Type, Value, cast};
use std::cmp::Ordering;
use passing::Passing;
use std::ops::Range;

/// A row, and what the window asks of it.
struct Asked {
    row: Row,
    order: Row,
    /// By function: its arguments, and the values its frame's edges are at.
    args: Vec<(Row, [Value; 2])>,
}

impl Asked {
    /// All of it in one row, as it came from the sort: the row, the functions' arguments and edges, the order.
    fn whole(self) -> Row {
        let mut row = self.row;
        for (args, edges) in self.args {
            row.extend(args);
            row.extend(edges);
        }
        row.extend(self.order);
        row
    }
}

/// The rows of `input` with each function's value in its slot. They are sorted on disk when they are many.
pub async fn run(windows: &[Window], input: &mut Cursor, cx: &mut Cx<'_>, block: &mut Block) -> Result<Reader> {
    // What the window before gave. (The first one takes its rows from the input.)
    let mut given: Option<Reader> = None;
    let last = windows.iter().flat_map(|w| &w.functions).map(|f| f.slot).max().unwrap_or(0);
    for w in windows {
        // The partition's key as bytes, and then the window's order.
        let key = typing::column(0, Type::varchar(0, Collation::BINARY), false);
        let by: Vec<Order> = std::iter::once(Order { expr: key, desc: false }).chain(w.order.iter().cloned()).collect();
        let mut sorter = Sorter::new(usize::MAX, &cx.budget);
        let mut width = 0;
        let mut batch = Vec::new().into_iter();
        loop {
            let Some(mut row) = batch.next() else {
                let next = match &mut given {
                    Some(rows) => rows.batch().await?,
                    None => input.next(cx, block).await?,
                };
                let Some(next) = next else { break };
                batch = next.into_iter();
                continue;
            };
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
        // (What is on disk of them is there once more now.)
        drop(given.take());
        let mut sorted = sorter.finish(&by).await?;
        let mut out = List::new(&cx.budget);
        if let Some(mut passing) = Passing::new(w, width, cx) {
            while let Some(batch) = sorted.pairs(&by).await? {
                for (key, row) in batch {
                    cx.step().await?;
                    passing.push(key, row, &mut out, cx).await?;
                }
            }
            passing.give(&mut out, cx).await?;
            given = Some(Reader::new(out.finish().await?));
            continue;
        }
        let (mut here, mut its, mut charge) = (Vec::new(), Value::Null, cx.charge());
        // The partition, once it doesn't fit in memory.
        let mut large: Option<List> = None;
        while let Some(batch) = sorted.pairs(&by).await? {
            cx.step().await?;
            for (mut key, mut row) in batch {
                let mut order = key.split_off(1);
                let partition = key.pop().expect("it is the first");
                if partition != its {
                    if let Some(all) = large.take() {
                        disk::give(all.finish().await?, w, width, &mut out, cx).await?;
                    } else if !here.is_empty() {
                        give(std::mem::take(&mut here), w, &mut out, cx).await?;
                        charge.clear();
                    }
                }
                its = partition;
                if let Some(all) = &mut large {
                    row.append(&mut order);
                    all.push(row).await?;
                    continue;
                }
                // (Their blocks count for the sort, which is there as long as its rows are.)
                charge.add(in_blocks(&row) + in_blocks(&order))?;
                let mut rest = row.split_off(width).into_iter();
                let args = w.functions.iter().map(|f| {
                    let values = rest.by_ref().take(f.args().len()).collect();
                    (values, [rest.next().unwrap_or(Value::Null), rest.next().unwrap_or(Value::Null)])
                }).collect();
                here.push(Asked { row, order, args });
                if charge.is_full() {
                    let mut all = List::new(&cx.budget);
                    for a in std::mem::take(&mut here) {
                        all.push(a.whole()).await?;
                    }
                    charge.clear();
                    large = Some(all);
                }
            }
        }
        match large {
            Some(all) => disk::give(all.finish().await?, w, width, &mut out, cx).await?,
            None => give(here, w, &mut out, cx).await?,
        }
        given = Some(Reader::new(out.finish().await?));
    }
    Ok(given.expect("there is a window"))
}

impl WindowFunction {
    fn args(&self) -> &[Expr] {
        match &self.kind {
            WindowKind::Aggregate(a) => &a.args,
            WindowKind::Ranking(_, args, _) => args,
        }
    }

    fn ty(&self) -> &Type {
        match &self.kind {
            WindowKind::Aggregate(a) => &a.func.as_ref().expect("a function").0.ty,
            WindowKind::Ranking(_, _, ty) => ty,
        }
    }
}

/// A whole partition, with its functions' values.
async fn give(mut rows: Vec<Asked>, w: &Window, out: &mut List, cx: &mut Cx<'_>) -> Result<()> {
    // Their values are in memory twice for a moment, here and in the list.
    let (mut charge, mut met) = (cx.charge(), 0);
    for (n, f) in w.functions.iter().enumerate() {
        let values = partition(&rows, &w.order, n, f, &mut charge, cx).await?;
        for (a, mut v) in rows.iter_mut().zip(values) {
            cx.row(&mut met).await?;
            stored(&mut v, f.ty());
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
    let mut edges = [0; 2];
    // An aggregate goes on from the frame before when that only grew at its end, or what left at its start can be taken off.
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
                let frame = frame(rows, by, n, f, at, &peers, &mut edges, cx)?;
                let func = &a.func.as_ref().expect("a function").0;
                cx.turn().await?;
                let mut goes_on = None;
                if let Some((r, mut s)) = running.take() && goes_on_from(&r, &frame, func) {
                    let mut gone = rows[r.start..frame.start].iter();
                    let all = loop {
                        cx.env.work.step(ROW)?;
                        match gone.next() {
                            None => break true,
                            Some(g) => if !s.take_off(func, &g.args[n].0, cx.env)? { break false },
                        }
                    };
                    goes_on = all.then_some((r.end, s));
                }
                let (seen, mut state) = goes_on.unwrap_or_else(|| (frame.start, func.state()));
                for r in &rows[seen..frame.end] {
                    state.add(func, &r.args[n].0, cx.env)?;
                }
                let v = state.finish(func, cx.env)?;
                running = Some((frame, state));
                v
            }
            WindowKind::Ranking(w, exprs, ty) => match w {
                Ranking::Lag | Ranking::Lead | Ranking::FirstValue | Ranking::LastValue | Ranking::NthValue => {
                    let frame = if w.uses_frame() { frame(rows, by, n, f, at, &peers, &mut edges, cx)? } else { 0..rows.len() };
                    match source(*w, args, at, rows.len(), &frame)? {
                        Some(from) => from_row(&rows[from].args[n].0[0], exprs, ty, cx.env)?,
                        None => default(args, exprs, ty, cx.env)?,
                    }
                }
                _ => number(*w, args, at, rows.len(), &peers, groups)?,
            },
        };
        value.keep();
        charge.add(value.holds())?;
        out.push(value);
    }
    Ok(out)
}

/// Whether what an aggregate made of one frame can become that of the next.
fn goes_on_from(before: &Range<usize>, frame: &Range<usize>, f: &mysql_types::agg::Aggregate) -> bool {
    before.end <= frame.end && (before.start == frame.start || f.gives_back() && before.start < frame.start && frame.start <= before.end)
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

/// The row that LAG and its like take their value from.
fn source(w: Ranking, args: &[Value], at: usize, rows: usize, frame: &Range<usize>) -> Result<Option<usize>> {
    let count = match (w, args.get(1)) {
        (Ranking::NthValue, Some(v)) => positive(v, "nth_value")?,
        (_, Some(v)) => whole(v, &w)?,
        (_, None) => 1,
    };
    Ok(w.source(at as u64, rows as u64, &(frame.start as u64..frame.end as u64), count).map(|from| from as usize))
}

/// Their value: of that row, or what stands for one that isn't there.
fn from_row(v: &Value, exprs: &[Expr], ty: &Type, env: &mut Env) -> Result<Value> {
    if exprs[0].ty == *ty || v.is_null() { Ok(v.clone()) } else { cast::cast(v, &exprs[0].ty, ty, env) }
}

fn default(args: &[Value], exprs: &[Expr], ty: &Type, env: &mut Env) -> Result<Value> {
    match args.get(2) {
        Some(v) if !v.is_null() => cast::cast(v, &exprs[2].ty, ty, env),
        _ => Ok(Value::Null),
    }
}

/// What the others make of a row's place alone.
fn number(w: Ranking, args: &[Value], at: usize, rows: usize, peers: &Range<usize>, groups: u64) -> Result<Value> {
    let buckets = match args.first() {
        Some(v) => positive(v, "ntile")?,
        None => 1,
    };
    Ok(w.number(at as u64, rows as u64, &(peers.start as u64..peers.end as u64), groups, buckets))
}

/// Where a frame's edge is. `None`: that goes by a value, and has to be looked for. `null`: the row has none, and is as far from any as it
/// is: its frame is its peers alone.
fn known(edge: &Edge, end: bool, rows: bool, at: usize, len: usize, peers: &Range<usize>, null: bool) -> Option<usize> {
    let peers = if end { peers.end } else { peers.start };
    Some(match edge {
        Edge::Unbounded => if end { len } else { 0 },
        Edge::Current => if rows { at + end as usize } else { peers },
        Edge::Rows(n) => (at as i64).saturating_add(n.saturating_add(end as i64)).clamp(0, len as i64) as usize,
        Edge::Value(..) if rows || null => peers,
        Edge::Value(..) => return None,
    })
}

/// Of a row and an edge's value, as they compare: the row is in the frame that begins there, or behind (`end`) the one that ends there.
fn is_reached(o: Option<Ordering>, desc: bool, end: bool) -> bool {
    match o.map(|o| if desc { o.reverse() } else { o }) {
        Some(o) => if end { o.is_gt() } else { o.is_ge() },
        // NULLs are before the values, or after them when these descend.
        None => desc,
    }
}

/// The rows of a row's frame. `edges`: where those of the row before are, that go by a value.
#[allow(clippy::too_many_arguments, reason = "a row's place, and what the frame hangs on")]
fn frame(rows: &[Asked], by: &[Order], n: usize, f: &WindowFunction, at: usize, peers: &Range<usize>, edges: &mut [usize; 2], cx: &mut Cx<'_>) -> Result<Range<usize>> {
    let null = by.is_empty() || rows[at].order[0].is_null();
    let mut found = [0; 2];
    for (i, edge) in [&f.frame.start, &f.frame.end].into_iter().enumerate() {
        found[i] = match (known(edge, i == 1, f.frame.rows, at, rows.len(), peers, null), edge) {
            (Some(at), _) => at,
            (None, Edge::Value(_, c)) => {
                let to = &rows[at].args[n].1[i];
                first(rows, &mut edges[i], |r| Ok(is_reached(c.0.compare(&r.order[0], to, cx.env)?, by[0].desc, i == 1)))?
            }
            (None, _) => unreachable!("only a value is looked for"),
        };
    }
    Ok(found[0].min(found[1])..found[1])
}

/// The first row that `is`, where all after such a one are, from the one that was found for the row before (`from`). A partition on disk is gone
/// through in the same way, and it shows: where a clock was set back the moments go on and their local times don't.
fn first(rows: &[Asked], from: &mut usize, mut is: impl FnMut(&Asked) -> Result<bool>) -> Result<usize> {
    if *from > 0 && is(&rows[*from - 1])? {
        *from = 0;
    }
    while *from < rows.len() && !is(&rows[*from])? {
        *from += 1;
    }
    Ok(*from)
}
