//! Windows whose values are known by the time a row's equals in the order are there: running aggregates, ranks, LAG. The rows go by as the
//! sort gives them, and nothing of a partition is kept but what the functions have made of it. Only where an aggregate takes the
//! equals together do these wait for each other, on disk when they are many.

use super::super::aggregate::Collected;
use super::super::sort::compare;
use super::super::spill::{List, Reader};
use super::super::work::{Charge, in_blocks};
use super::super::{Cx, stored};
use super::{default, from_row, number};
use crate::plan::{Aggregate, Edge, Expr, ExprKind, Window, WindowFunction, WindowKind};
use mysql_types::agg::Window as Ranking;
use mysql_types::{Result, Row, Value};
use std::collections::VecDeque;
use std::ops::Range;

/// A LAG further back is looked up in the partition.
const BACK: u64 = 1000;

/// What a function needs of the rows before.
enum Has<'a> {
    Made(&'a Aggregate, Collected, Charge),
    /// An aggregate's value is that of all rows that are equal in the order.
    Together(&'a Aggregate, Collected, Charge),
    /// The values of so many rows before, and of the row.
    Last(usize, VecDeque<Value>, Charge),
    First(Option<Value>, Charge),
    Place,
}

impl<'a> Has<'a> {
    /// `None`: the function asks for rows that come later, or for more of those before.
    fn of(f: &'a WindowFunction, w: &Window, cx: &Cx<'_>) -> Option<Has<'a>> {
        let from_the_start = matches!(f.frame.start, Edge::Unbounded);
        let to_the_end = matches!(f.frame.end, Edge::Unbounded);
        let to_the_row = matches!(f.frame.end, Edge::Current);
        Some(match &f.kind {
            WindowKind::Aggregate(a) if from_the_start && to_the_row && f.frame.rows => Has::Made(a, Collected::new(a), cx.charge()),
            // (Without an order all rows of the partition are equal.)
            WindowKind::Aggregate(a) if from_the_start && (to_the_row || to_the_end && w.order.is_empty()) => Has::Together(a, Collected::new(a), cx.charge()),
            WindowKind::Ranking(Ranking::RowNumber | Ranking::Rank | Ranking::DenseRank, ..) => Has::Place,
            WindowKind::Ranking(Ranking::FirstValue, ..) if from_the_start && (to_the_row || to_the_end) => Has::First(None, cx.charge()),
            WindowKind::Ranking(Ranking::Lag, args, _) => Has::Last(back(args)?, VecDeque::new(), cx.charge()),
            _ => return None,
        })
    }
}

fn back(args: &[Expr]) -> Option<usize> {
    let n = match args.get(1).map(|a| &a.kind) {
        None => 1,
        Some(ExprKind::Const(Value::Int(n))) => u64::try_from(*n).ok()?,
        Some(ExprKind::Const(Value::UInt(n))) => *n,
        Some(_) => return None,
    };
    (n <= BACK).then_some(n as usize)
}

struct Function<'a> {
    f: &'a WindowFunction,
    /// Where its arguments are in a row.
    args: Range<usize>,
    has: Has<'a>,
}

pub struct Passing<'a> {
    w: &'a Window,
    /// So wide are the rows themselves.
    width: usize,
    functions: Vec<Function<'a>>,
    /// The key of the last row: its partition, and its values in the order.
    key: Row,
    /// Rows of the partition so far, where the last one's equals begin among them, and how many such groups are before these.
    at: usize,
    equals: usize,
    groups: u64,
    waiting: Waiting,
}

/// The rows that are equal to the last one, if they wait for each other.
struct Waiting {
    rows: Vec<Row>,
    charge: Charge,
    /// All of them, once they don't fit in memory.
    many: Option<List>,
}

impl<'a> Passing<'a> {
    /// `None`: not all functions of this window go so.
    pub fn new(w: &'a Window, width: usize, cx: &Cx<'_>) -> Option<Passing<'a>> {
        let mut at = width;
        let functions = w.functions.iter().map(|f| {
            let args = at..at + f.args().len();
            at = args.end + 2;
            Some(Function { f, args, has: Has::of(f, w, cx)? })
        }).collect::<Option<_>>()?;
        Some(Passing { w, width, functions, key: Row::new(), at: 0, equals: 0, groups: 0, waiting: Waiting { rows: vec![], charge: cx.charge(), many: None } })
    }

    /// The next row as the sort gives it, and behind it each function's arguments and edges.
    pub async fn push(&mut self, key: Row, mut row: Row, out: &mut List, cx: &mut Cx<'_>) -> Result<()> {
        let other = self.key.first() != key.first();
        if other || compare(&self.key[1..], &key[1..], &self.w.order).is_ne() {
            self.give(out, cx).await?;
            if other {
                for f in &mut self.functions {
                    f.has = Has::of(f.f, self.w, cx).expect("as before");
                }
                (self.at, self.groups) = (0, 0);
            }
            self.groups += (self.at > 0) as u64;
            self.equals = self.at;
        }
        cx.turn().await?;
        let mut waits = false;
        for f in &mut self.functions {
            let args = &row[f.args.clone()];
            let v = match (&mut f.has, &f.f.kind) {
                (Has::Together(a, made, charge), _) => {
                    made.feed(a, args, cx.env, charge)?;
                    waits = true;
                    continue;
                }
                (Has::Made(a, made, charge), _) => {
                    made.feed(a, args, cx.env, charge)?;
                    made.so_far(a, cx.env)?
                }
                (Has::Last(back, last, charge), WindowKind::Ranking(_, exprs, ty)) => {
                    if last.len() > *back && let Some(gone) = last.pop_front() {
                        charge.give(gone.holds());
                    }
                    last.push_back(kept(&args[0], charge)?);
                    if last.len() > *back { from_row(&last[0], exprs, ty, cx.env)? } else { default(args, exprs, ty, cx.env)? }
                }
                (Has::First(first, charge), WindowKind::Ranking(_, exprs, ty)) => {
                    if first.is_none() {
                        *first = Some(kept(&args[0], charge)?);
                    }
                    from_row(first.as_ref().expect("just there"), exprs, ty, cx.env)?
                }
                (_, WindowKind::Ranking(w, ..)) => number(*w, args, self.at, 0, &(self.equals..0), self.groups)?,
                (_, WindowKind::Aggregate(_)) => unreachable!("it makes something of its rows"),
            };
            put(&mut row, f.f, v);
        }
        row.truncate(self.width);
        (self.key, self.at) = (key, self.at + 1);
        if waits { self.waiting.push(row, cx).await } else { out.push(row).await }
    }

    /// The rows that wait, now that all of them are there.
    pub async fn give(&mut self, out: &mut List, cx: &mut Cx<'_>) -> Result<()> {
        let mut values = Vec::new();
        for f in &self.functions {
            if let (Has::Together(a, made, _), true) = (&f.has, self.at > 0) {
                cx.turn().await?;
                values.push((f.f, made.so_far(a, cx.env)?));
            }
        }
        let fill = |mut row: Row| {
            values.iter().for_each(|(f, v)| put(&mut row, f, v.clone()));
            row
        };
        let mut met = 0;
        for row in self.waiting.rows.drain(..) {
            cx.row(&mut met).await?;
            out.push(fill(row)).await?;
        }
        self.waiting.charge.clear();
        if let Some(many) = self.waiting.many.take() {
            let mut many = Reader::new(many.finish().await?);
            while let Some(row) = many.next().await? {
                cx.row(&mut met).await?;
                out.push(fill(row)).await?;
            }
        }
        Ok(())
    }
}

impl Waiting {
    async fn push(&mut self, row: Row, cx: &Cx<'_>) -> Result<()> {
        if let Some(many) = &mut self.many {
            return many.push(row).await;
        }
        // (Their blocks count for the sort, which is there as long as its rows are.)
        self.charge.add(in_blocks(&row))?;
        self.rows.push(row);
        if self.charge.is_full() {
            let mut many = List::new(&cx.budget);
            for r in self.rows.drain(..) {
                many.push(r).await?;
            }
            self.charge.clear();
            self.many = Some(many);
        }
        Ok(())
    }
}

/// For the rows to come.
fn kept(v: &Value, charge: &mut Charge) -> Result<Value> {
    let mut v = v.clone();
    v.keep();
    charge.add(v.holds())?;
    Ok(v)
}

fn put(row: &mut Row, f: &WindowFunction, mut v: Value) {
    stored(&mut v, f.ty());
    v.keep();
    row[f.slot] = v;
}
