//! A partition that is on disk. It is gone through from its first row to its last, and what a function looks at beside the row it is
//! at is read by one that goes ahead or stays behind ([`Walk`]). So nothing of it is in memory but what an aggregate has made of its frame
//! so far, and the rows of a frame whose start moves, where a row that leaves can't be taken off again: such an aggregate begins again with each.

use super::super::aggregate::Collected;
use super::super::sort::compare;
use super::super::spill::{CHUNK, Kept, List, Reader, failed};
use super::super::work::{Charge, row_size};
use super::super::{Cx, stored};
use super::{default, from_row, goes_on_from, is_reached, known, number, source};
use crate::plan::{Aggregate, By, Edge, Frame, Order, Window, WindowFunction, WindowKind};
use mysql_types::agg::Window as Ranking;
use mysql_types::{Env, Result, Row, Value};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

/// Reads the partition for one that looks at a row, then at the same or a later one, and seldom at one before.
struct Walk {
    all: Arc<Kept>,
    reader: Option<(Reader, Charge)>,
    /// So many rows were read, and this is the last of them.
    read: usize,
    row: Row,
    met: usize,
}

impl Walk {
    fn new(all: &Arc<Kept>) -> Walk {
        Walk { all: all.clone(), reader: None, read: 0, row: Row::new(), met: 0 }
    }

    async fn to(&mut self, at: usize, cx: &mut Cx<'_>) -> Result<&Row> {
        if self.read > at + 1 {
            (self.reader, self.read) = (None, 0);
        }
        if self.reader.is_none() {
            // (A window may have any number of functions, and each has a buffer.)
            let mut charge = cx.charge();
            charge.add(CHUNK)?;
            self.reader = Some((Reader::new(self.all.clone()), charge));
        }
        let (reader, _) = self.reader.as_mut().expect("just made");
        while self.read <= at {
            cx.row(&mut self.met).await?;
            self.row = reader.next().await?.ok_or_else(|| failed("a partition is cut off"))?;
            self.read += 1;
        }
        Ok(&self.row)
    }
}

/// Where a frame's edge is that goes by a value: the first row that is reached.
struct Seeks {
    walk: Walk,
    at: usize,
    /// The order's value in the row before that.
    before: Value,
}

impl Seeks {
    async fn first(&mut self, slot: usize, is: impl Fn(&Value, &mut Env) -> Result<bool>, cx: &mut Cx<'_>) -> Result<usize> {
        // (As [`super::first`] does.)
        if self.at > 0 && is(&self.before, cx.env)? {
            self.at = 0;
        }
        while self.at < self.walk.all.len() {
            let v = self.walk.to(self.at, cx).await?[slot].clone();
            if is(&v, cx.env)? {
                break;
            }
            (self.before, self.at) = (v, self.at + 1);
        }
        Ok(self.at)
    }
}

/// Aggregates that go on from frame to frame, all over the same: a row that comes is read once for them, and once more when it leaves.
struct Sums<'a> {
    of: Range<usize>,
    /// Each with where its arguments are.
    each: Vec<(&'a Aggregate, Range<usize>, Collected, Charge)>,
    comes: Walk,
    leaves: Walk,
}

impl Sums<'_> {
    async fn goes_to(&mut self, frame: &Range<usize>, cx: &mut Cx<'_>) -> Result<()> {
        if self.each.is_empty() {
            return Ok(());
        }
        cx.turn().await?;
        let mut goes_on = self.each.iter().all(|(a, ..)| goes_on_from(&self.of, frame, &a.func.as_ref().expect("a function").0));
        while goes_on && self.of.start < frame.start {
            let gone = self.leaves.to(self.of.start, cx).await?;
            for (a, args, made, _) in &mut self.each {
                goes_on = goes_on && made.take_off(a, &gone[args.clone()], cx.env)?;
            }
            self.of.start += 1;
        }
        if !goes_on {
            for (a, _, made, charge) in &mut self.each {
                *made = Collected::new(a);
                charge.clear();
            }
            self.of = frame.start..frame.start;
        }
        for at in self.of.end..frame.end {
            let row = self.comes.to(at, cx).await?;
            for (a, args, made, charge) in &mut self.each {
                made.feed(a, &row[args.clone()], cx.env, charge)?;
            }
        }
        self.of = frame.clone();
        Ok(())
    }
}

/// An aggregate that begins again with each frame, and what it has made of one.
struct Running {
    made: Collected,
    of: Range<usize>,
    charge: Charge,
    /// The arguments of the rows from `first` on.
    rows: VecDeque<Row>,
    first: usize,
    held: Charge,
}

/// The frame of one function or of several.
struct Framed<'a> {
    f: &'a Frame,
    /// Where its edges' values are in a row.
    slot: usize,
    edges: [Seeks; 2],
    of: Range<usize>,
    sums: Sums<'a>,
}

struct Function<'a> {
    f: &'a WindowFunction,
    /// Where its arguments are in a row.
    args: Range<usize>,
    /// Which frame is its own, if it asks for one.
    frame: Option<usize>,
    /// Reads the rows of its frame, or the one its value is from.
    reads: Walk,
    /// Where what it makes of its frame is: that frame, and which of its sums.
    sum: Option<(usize, usize)>,
    running: Option<Running>,
}

/// The row that is gone through now.
struct Now<'a> {
    row: &'a Row,
    at: usize,
    peers: &'a Range<usize>,
    groups: u64,
    /// Where the order's values are in it.
    order: usize,
    by: &'a [Order],
}

impl Framed<'_> {
    async fn goes_to(&mut self, now: &Now<'_>, len: usize, cx: &mut Cx<'_>) -> Result<()> {
        let mut found = [0; 2];
        for (n, edge) in [&self.f.start, &self.f.end].into_iter().enumerate() {
            let null = now.by.is_empty() || now.row[now.order].is_null();
            found[n] = match (known(edge, n == 1, self.f.rows, now.at, len, now.peers, null), edge) {
                (Some(at), _) => at,
                (None, Edge::Value(_, By(c))) => {
                    let (to, desc) = (&now.row[self.slot + n], now.by[0].desc);
                    self.edges[n].first(now.order, |v, env| Ok(is_reached(c.compare(v, to, env)?, desc, n == 1)), cx).await?
                }
                (None, _) => unreachable!("only a value is looked for"),
            };
        }
        self.of = found[0].min(found[1])..found[1];
        self.sums.goes_to(&self.of, cx).await
    }
}

impl Function<'_> {
    async fn value(&mut self, now: &Now<'_>, frames: &[Framed<'_>], cx: &mut Cx<'_>) -> Result<Value> {
        if let Some((frame, sum)) = self.sum {
            let (a, _, made, _) = &frames[frame].sums.each[sum];
            return made.so_far(a, cx.env);
        }
        let (f, args, len) = (self.f, &now.row[self.args.clone()], self.reads.all.len());
        let frame = self.frame.map_or(0..len, |n| frames[n].of.clone());
        let (w, exprs, ty) = match &f.kind {
            WindowKind::Aggregate(a) => return self.aggregate(a, frame, cx).await,
            WindowKind::Ranking(w, exprs, ty) => (*w, exprs, ty),
        };
        if !matches!(w, Ranking::Lag | Ranking::Lead) && !w.uses_frame() {
            return number(w, args, now.at, len, now.peers, now.groups);
        }
        match source(w, args, now.at, len, &frame)? {
            Some(from) => {
                let v = self.reads.to(from, cx).await?[self.args.start].clone();
                from_row(&v, exprs, ty, cx.env)
            }
            None => default(args, exprs, ty, cx.env),
        }
    }

    async fn aggregate(&mut self, a: &Aggregate, frame: Range<usize>, cx: &mut Cx<'_>) -> Result<Value> {
        let new = || Collected::new(a);
        let r = self.running.get_or_insert_with(|| Running { made: new(), of: 0..0, charge: cx.charge(), rows: VecDeque::new(), first: 0, held: cx.charge() });
        // It goes on from the frame before when that only grew at its end.
        if r.of.start != frame.start || r.of.end > frame.end {
            (r.made, r.of) = (new(), frame.start..frame.start);
            r.charge.clear();
        }
        cx.turn().await?;
        if frame.start < r.first {
            r.rows.clear();
            r.held.clear();
            r.first = frame.start;
        }
        while r.first < frame.start && let Some(gone) = r.rows.pop_front() {
            r.held.give(row_size(&gone));
            r.first += 1;
        }
        if r.rows.is_empty() {
            r.first = frame.start;
        }
        while r.first + r.rows.len() < frame.end {
            let mut row = self.reads.to(r.first + r.rows.len(), cx).await?[self.args.clone()].to_vec();
            r.held.keep(&mut row)?;
            r.rows.push_back(row);
        }
        for row in r.rows.range(r.of.end - r.first..frame.end - r.first) {
            r.made.feed(a, row, cx.env, &mut r.charge)?;
        }
        r.of = frame;
        r.made.so_far(a, cx.env)
    }
}

/// Whether a function asks for the rows that are the same to the order.
fn asks_for_peers(f: &WindowFunction) -> bool {
    let by_value = !f.frame.rows && !matches!((&f.frame.start, &f.frame.end), (Edge::Unbounded, Edge::Unbounded));
    match &f.kind {
        WindowKind::Ranking(Ranking::RowNumber | Ranking::Ntile | Ranking::Lag | Ranking::Lead, ..) => false,
        WindowKind::Ranking(w, ..) => !w.uses_frame() || by_value,
        WindowKind::Aggregate(_) => by_value,
    }
}

/// A whole partition, with its functions' values. Its rows are `width` wide; behind that are each function's arguments and edges, and then the order's
/// values ([`super::Asked::whole`]).
pub async fn give(all: Arc<Kept>, w: &Window, width: usize, out: &mut List, cx: &mut Cx<'_>) -> Result<()> {
    let (mut order, mut frames) = (width, Vec::<Framed>::new());
    let mut functions: Vec<Function> = w.functions.iter().map(|f| {
        let args = order..order + f.args().len();
        order = args.end + 2;
        let asks = match &f.kind {
            WindowKind::Aggregate(_) => true,
            WindowKind::Ranking(w, ..) => w.uses_frame(),
        };
        let frame = asks.then(|| frames.iter().position(|known| *known.f == f.frame).unwrap_or_else(|| {
            let seeks = || Seeks { walk: Walk::new(&all), at: 0, before: Value::Null };
            let sums = Sums { of: 0..0, each: vec![], comes: Walk::new(&all), leaves: Walk::new(&all) };
            frames.push(Framed { f: &f.frame, slot: args.end, edges: [seeks(), seeks()], of: 0..0, sums });
            frames.len() - 1
        }));
        let mut sum = None;
        if let (WindowKind::Aggregate(a), Some(n)) = (&f.kind, frame)
            && (matches!(f.frame.start, Edge::Unbounded) || a.func.as_ref().is_some_and(|f| f.0.gives_back()))
        {
            let each = &mut frames[n].sums.each;
            each.push((a, args.clone(), Collected::new(a), cx.charge()));
            sum = Some((n, each.len() - 1));
        }
        Function { f, args, frame, sum, reads: Walk::new(&all), running: None }
    }).collect();
    let (mut rows, mut ahead, len) = (Reader::new(all.clone()), Walk::new(&all), all.len());
    let ask = w.functions.iter().any(asks_for_peers);
    let (mut peers, mut groups, mut at) = (0..0, 0, 0);
    while let Some(mut row) = rows.next().await? {
        cx.step().await?;
        if at >= peers.end {
            groups += (at > 0) as u64;
            peers = at..if ask && w.order.is_empty() { len } else { at + 1 };
            while ask && peers.end < len && compare(&ahead.to(peers.end, cx).await?[order..], &row[order..], &w.order).is_eq() {
                peers.end += 1;
            }
        }
        let now = Now { row: &row, at, peers: &peers, groups, order, by: &w.order };
        for f in &mut frames {
            f.goes_to(&now, len, cx).await?;
        }
        let mut values = Vec::with_capacity(functions.len());
        for f in &mut functions {
            let mut v = f.value(&now, &frames, cx).await?;
            stored(&mut v, f.f.ty());
            v.keep();
            values.push(v);
        }
        row.truncate(width);
        for (f, v) in functions.iter().zip(values) {
            row[f.f.slot] = v;
        }
        out.push(row).await?;
        at += 1;
    }
    Ok(())
}
