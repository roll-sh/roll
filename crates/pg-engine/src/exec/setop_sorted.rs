//! A set operation's sorted forms over values that can be equal and still differ (`1.0` and
//! `1.00`, a bpchar's trailing spaces, strings a nondeterministic collation finds equal): which
//! of a group's rows comes out is then the first in the order PostgreSQL's plan reads them in,
//! so the rows are put in that order before the groups are made.
//!
//! - A UNION as a Unique over one Sort of its arms' Append: every row through that Sort
//!   (`nodes::sort_all`: Postgres's quicksort within work_mem), the first of each run of equal
//!   rows kept.
//! - A UNION as a Unique over a Merge Append: each arm through such a Sort on its own,
//!   the arms merged by a binary heap of their next rows, the first of each run kept. The
//!   heap's rule shows in what is kept: an arm whose next row ties with another's stays at
//!   the root (`SELECT n ... UNION SELECT n ...` over 1.0, 2.00, 3 and 1.00, 2.0, 1.000 keeps
//!   1.0 and 2.0; with the arms the other way round, 1.00 and 2.00).
//! - A sorted INTERSECT or EXCEPT (a SetOp over two Sorts): the input read first sorted so,
//!   each of its groups' first row given out as many times as the operation keeps the group.
//!
//! Where equal values are identical none of this can be seen, and `SetOpNode` makes the same
//! rows by hashing them and sorting what is left (`Order::sorted`). So it is, too, for a UNION
//! whose values could differ but don't: when no group holds two rows that differ (`read`: the
//! numerics of a value all have one scale, the usual data), whichever row a sort would leave
//! first is the same row, and the groups' rows are sorted, not every row. Until a group does,
//! a row is kept as its group's number, so such a UNION holds its groups, as the hashed form.

use super::agg::{KeyNorm, group_key};
use super::nodes::compare_values;
use super::{ExecCtx, Row};
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::{Plan, SortKey};
use std::sync::Arc;
use crate::types::{DataType, Value};
use std::cmp::Ordering;

/// The order of the Sorts PostgreSQL's plan has below a Unique or a SetOp: the set
/// operation's columns `cols`, ascending, each under its collation where that doesn't sort by
/// bytes and by its own type's comparison (`types`: the columns' types).
pub(super) struct Order {
    keys: Vec<(usize, SortKey)>,
    types: Vec<DataType>,
}

/// EXPLAIN ANALYZE's keys for a UNION's sorted form: `at` the Sort over its arms' Append, or
/// the Merge Append over them (the rows it reads); `arms` each arm's own Sort under a Merge
/// Append (its tuplesort's figures: the Sort is shown with its input's key).
pub(super) struct Counted {
    pub(super) at: usize,
    pub(super) arms: Vec<usize>,
}

impl Order {
    pub(super) fn new(cols: &[usize], types: &[DataType], plan: &Plan, ctx: &ExecCtx) -> Order {
        let keys = cols
            .iter()
            .map(|&c| {
                let expr = Expr::Col(c, types.get(c).cloned().unwrap_or(DataType::Unknown));
                (c, SortKey { using: super::agg::coll_lt(&expr, Some(plan), ctx), expr, desc: false, nulls_first: false })
            })
            .collect();
        Order { keys, types: types.to_vec() }
    }

    fn cmp(&self, a: &Row, b: &Row, ctx: &ExecCtx) -> Result<Ordering> {
        for (c, key) in &self.keys {
            match compare_values(&a[*c], &b[*c], key, ctx)? {
                Ordering::Equal => {}
                o => return Ok(o),
            }
        }
        Ok(Ordering::Equal)
    }

    /// `rows` as PostgreSQL's Sort leaves them (`sort_all`: within work_mem its quicksort,
    /// rows with equal keys in that sort's order; past it, runs on disk); `counted`: EXPLAIN
    /// ANALYZE's key for the sort's figures.
    pub(super) fn sorted(&self, rows: Vec<Row>, counted: Option<usize>, ctx: &ExecCtx) -> Result<Vec<Row>> {
        // (Rows of another width than the types say, or of a type not known: the quicksort
        // itself, uncounted.)
        if rows.first().is_some_and(|r| r.len() != self.types.len()) || self.types.contains(&DataType::Unknown) {
            let mut rows = rows;
            let mut f = |a: &Row, b: &Row| self.cmp(a, b, ctx);
            let mut cmp = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut rows, &mut cmp);
            return match cmp.err {
                Some(e) => Err(e),
                None => Ok(rows),
            };
        }
        let keys: Vec<SortKey> = self.keys.iter().map(|k| k.1.clone()).collect();
        let n = rows.len();
        let input = Box::new(super::nodes::VecNode::new(rows));
        let mut node = super::nodes::sort_all(input, &keys, self.types.clone(), None, counted, ctx)?;
        let mut out = Vec::with_capacity(n);
        while let Some(r) = node.next(ctx)? {
            out.push(r);
        }
        Ok(out)
    }
}

/// A non-ALL UNION's rows in its sorted form: `arms`' rows (each arm's as it returns them)
/// sorted whole, or (`merged`) each arm sorted and the arms merged; the first row of each run
/// of equal rows (`norms`: how the columns' values are equal).
pub(super) fn union(
    arms: &[Arc<Plan>],
    merged: bool,
    order: &Order,
    norms: &[Option<KeyNorm>],
    counted: Option<&Counted>,
    ctx: &ExecCtx,
) -> Result<Vec<Row>> {
    // (No group with rows that differ: the groups' rows in the columns' order are the form's
    // output. Under EXPLAIN ANALYZE the form itself runs: its Sorts' figures are theirs.)
    let arms = match read(arms, norms, counted.is_some(), ctx)? {
        Read::Groups(groups) => return order.sorted(groups, None, ctx),
        Read::Arms(arms) => arms,
    };
    if let Some(c) = counted {
        let total: usize = arms.iter().map(Vec::len).sum();
        ctx.count(c.at, |s| {
            s.loops += 1;
            s.rows += total as u64;
        });
    }
    let sorted = if merged && arms.len() > 1 {
        let mut each = Vec::with_capacity(arms.len());
        for (i, a) in arms.into_iter().enumerate() {
            each.push(order.sorted(a, counted.and_then(|c| c.arms.get(i).copied()), ctx)?);
        }
        merge_by(each, &mut |a, b| {
            ctx.check()?;
            order.cmp(a, b, ctx)
        })?
    } else {
        order.sorted(arms.into_iter().flatten().collect(), counted.map(|c| c.at), ctx)?
    };
    let mut out = Vec::new();
    let mut prev: Option<Vec<Value>> = None;
    for r in sorted {
        ctx.check()?;
        let k = group_key(&r, norms);
        if prev.as_ref() != Some(&k) {
            prev = Some(k);
            out.push(r);
        }
    }
    Ok(out)
}

/// A UNION's arms, read.
enum Read {
    /// No group holds two rows that differ: one row of each group.
    Groups(Vec<Row>),
    /// Each arm's rows, as it returned them.
    Arms(Vec<Vec<Row>>),
}

/// The arms' rows, each arm read as it comes. While no group holds two rows that differ, a row
/// is kept as the number of its group (the group's first row stands for it: the same row in all
/// that can be seen), and that way to the end the groups' first rows are all there is to sort.
/// At the first row that differs from its group's, or when the rows turn out mostly distinct
/// (looked at every 4,096 rows: sorting them all then costs no more than the table), the rows
/// so far are made again from their groups' and the rest are kept as they come: the form's own
/// order decides which row of a group is kept. `whole`: kept as they come from the start.
fn read(arms: &[Arc<Plan>], norms: &[Option<KeyNorm>], whole: bool, ctx: &ExecCtx) -> Result<Read> {
    let plain = norms.iter().all(Option::is_none);
    let mut groups: super::fasthash::HashMap<Vec<Value>, u32> = Default::default();
    let mut firsts: Vec<Row> = Vec::new();
    let mut numbers: Vec<Vec<u32>> = Vec::with_capacity(arms.len());
    let mut rows: Vec<Vec<Row>> = Vec::with_capacity(arms.len());
    let mut numbered = !whole;
    let mut seen = 0usize;
    for a in arms {
        numbers.push(Vec::new());
        rows.push(Vec::new());
        super::for_rows(a, ctx, |node| {
            while let Some(r) = node.next(ctx)? {
                if numbered {
                    seen += 1;
                    let look = seen.is_multiple_of(4096);
                    if look {
                        ctx.check()?;
                    }
                    if !(look && groups.len() * 2 > seen) {
                        // (A row is its own key where equality needs no norm: nothing is copied
                        // for a row of a group already there.)
                        let key = if plain { std::borrow::Cow::Borrowed(&r[..]) } else { std::borrow::Cow::Owned(group_key(&r, norms)) };
                        match groups.get(&key[..]).copied() {
                            Some(g) if r.iter().zip(&firsts[g as usize]).all(|(a, b)| identical(a, b)) => {
                                numbers.last_mut().expect("an arm").push(g);
                                continue;
                            }
                            Some(_) => {}
                            None => {
                                let g = firsts.len() as u32;
                                groups.insert(key.into_owned(), g);
                                firsts.push(r);
                                numbers.last_mut().expect("an arm").push(g);
                                continue;
                            }
                        }
                    }
                    numbered = false;
                    for (kept, arm) in numbers.iter_mut().zip(rows.iter_mut()) {
                        *arm = std::mem::take(kept).into_iter().map(|g| firsts[g as usize].clone()).collect();
                    }
                }
                rows.last_mut().expect("an arm").push(r);
            }
            Ok(())
        })?;
    }
    Ok(if numbered { Read::Groups(firsts) } else { Read::Arms(rows) })
}

/// Whether two values the set operation finds equal (two rows of one group) are the same value
/// in all that can be seen of them: a numeric's scale (`1.0`, `1.00`; equal numerics of one
/// scale are one number), a float's sign of zero, a string's bytes (a bpchar's trailing spaces,
/// a nondeterministic collation's equal strings). Of the kinds not listed, no: their equality
/// may hide more (an interval's `1 day` and `24:00:00`, an array's elements).
fn identical(a: &Value, b: &Value) -> bool {
    use Value::*;
    match (a, b) {
        (Numeric(x), Numeric(y)) => x.scale() == y.scale(),
        (Float4(x), Float4(y)) => x.to_bits() == y.to_bits(),
        (Float8(x), Float8(y)) => x.to_bits() == y.to_bits(),
        (Text(x), Text(y)) => x.as_bytes() == y.as_bytes(),
        (Null, Null)
        | (Bool(_), Bool(_))
        | (Int2(_), Int2(_))
        | (Int4(_), Int4(_))
        | (Int8(_), Int8(_))
        | (Oid(_), Oid(_))
        | (Char(_), Char(_))
        | (Bytea(_), Bytea(_))
        | (Date(_), Date(_))
        | (Time(_), Time(_))
        | (Timestamp(_), Timestamp(_))
        | (Timestamptz(_), Timestamptz(_))
        | (Uuid(_), Uuid(_)) => true,
        _ => false,
    }
}

/// A sorted INTERSECT or EXCEPT [ALL]: `first` is the input the SetOp reads first (EXCEPT's
/// left; INTERSECT's with fewer groups), sorted here as the Sort below it sorts it; each of its
/// groups comes out as its first row, as many times as the operation keeps it against
/// `second`'s rows of the group.
pub(super) fn nonunion(
    intersect: bool,
    all: bool,
    first: Vec<Row>,
    second: Vec<Row>,
    order: &Order,
    norms: &[Option<KeyNorm>],
    ctx: &ExecCtx,
) -> Result<Vec<Row>> {
    let first = order.sorted(first, None, ctx)?;
    let mut counts: std::collections::HashMap<Vec<Value>, usize> = std::collections::HashMap::new();
    for r in &second {
        ctx.check()?;
        *counts.entry(group_key(r, norms)).or_insert(0) += 1;
    }
    drop(second);
    let mut out = Vec::new();
    let mut rows = first.into_iter().peekable();
    while let Some(row) = rows.next() {
        ctx.check()?;
        let k = group_key(&row, norms);
        let mut l = 1usize;
        while rows.peek().is_some_and(|r| group_key(r, norms) == k) {
            rows.next();
            l += 1;
        }
        let r = counts.get(&k).copied().unwrap_or(0);
        let n = match (intersect, all) {
            (true, false) => usize::from(r > 0),
            (true, true) => l.min(r),
            (false, false) => usize::from(r == 0),
            (false, true) => l.saturating_sub(r),
        };
        out.extend(std::iter::repeat_n(row, n));
    }
    Ok(out)
}

type Arm<T> = std::iter::Peekable<std::vec::IntoIter<T>>;

/// Arms each in `cmp`'s order, merged: a binary heap of the arms by their next rows; the
/// root's row is given out, its arm steps on, and the arm sinks only below one whose next row
/// is strictly before its own (so of rows that tie, the arm already at the root goes first).
fn merge_by<T>(arms: Vec<Vec<T>>, cmp: &mut dyn FnMut(&T, &T) -> Result<Ordering>) -> Result<Vec<T>> {
    let total: usize = arms.iter().map(Vec::len).sum();
    let mut next: Vec<Arm<T>> = arms.into_iter().map(|a| a.into_iter().peekable()).collect();
    // (The arms with a row, in their order, then made a heap from the last parent up.)
    let mut heap: Vec<usize> = (0..next.len()).filter(|&i| next[i].peek().is_some()).collect();
    for i in (0..heap.len() / 2).rev() {
        sink(&mut heap, i, &mut next, cmp)?;
    }
    let mut out = Vec::with_capacity(total);
    while let Some(&arm) = heap.first() {
        out.extend(next[arm].next());
        if next[arm].peek().is_none() {
            // (Its last row: the heap's last arm takes the root.)
            let last = heap.pop().expect("a root");
            if heap.is_empty() {
                break;
            }
            heap[0] = last;
        }
        sink(&mut heap, 0, &mut next, cmp)?;
    }
    Ok(out)
}

/// The arm at `i` down to its place: under the child that goes first (the right one only when
/// strictly before the left), while that child is strictly before it.
fn sink<T>(heap: &mut [usize], mut i: usize, next: &mut [Arm<T>], cmp: &mut dyn FnMut(&T, &T) -> Result<Ordering>) -> Result<()> {
    let mut before = |a: usize, b: usize, next: &mut [Arm<T>]| -> Result<bool> {
        if a == b {
            return Ok(false);
        }
        let (x, y) = if a < b {
            let (lo, hi) = next.split_at_mut(b);
            (lo[a].peek(), hi[0].peek())
        } else {
            let (lo, hi) = next.split_at_mut(a);
            (hi[0].peek(), lo[b].peek())
        };
        match (x, y) {
            (Some(x), Some(y)) => Ok(cmp(x, y)? == Ordering::Less),
            _ => Ok(false),
        }
    };
    loop {
        let left = 2 * i + 1;
        if left >= heap.len() {
            return Ok(());
        }
        let right = left + 1;
        let child = if right < heap.len() && before(heap[right], heap[left], next)? { right } else { left };
        if !before(heap[child], heap[i], next)? {
            return Ok(());
        }
        heap.swap(i, child);
        i = child;
    }
}

#[cfg(test)]
mod tests {
    use super::merge_by;

    /// The first row of each run of equal numbers of the arms merged.
    fn firsts(arms: &[&[(i32, char)]]) -> Vec<(i32, char)> {
        let merged = merge_by(arms.iter().map(|a| a.to_vec()).collect(), &mut |a: &(i32, char), b: &(i32, char)| Ok(a.0.cmp(&b.0)));
        let Ok(merged) = merged else { panic!("the comparison never fails") };
        let mut out: Vec<(i32, char)> = Vec::new();
        for r in merged {
            if out.last().is_none_or(|p| p.0 != r.0) {
                out.push(r);
            }
        }
        out
    }

    #[test]
    fn equal_values_that_differ_are_not_identical() {
        use crate::types::Value;
        let num = |s: &str| {
            let Ok(n) = s.parse::<crate::types::numeric::Numeric>() else { panic!("a numeric") };
            Value::Numeric(std::sync::Arc::new(n))
        };
        assert!(num("1.0") == num("1.00") && !super::identical(&num("1.0"), &num("1.00")));
        assert!(super::identical(&num("1.50"), &num("1.50")));
        assert!(Value::Float8(0.0) == Value::Float8(-0.0) && !super::identical(&Value::Float8(0.0), &Value::Float8(-0.0)));
        assert!(!super::identical(&Value::text("cd"), &Value::text("cd  ")) && super::identical(&Value::text("cd"), &Value::text("cd")));
        assert!(super::identical(&Value::Int4(7), &Value::Int4(7)) && !super::identical(&Value::Int4(7), &Value::Int8(7)));
    }

    #[test]
    fn a_tie_stays_with_the_arm_at_the_root() {
        // PostgreSQL 18.6: 1.0, 2.00, 3 UNION 1.00, 2.0, 1.000 ORDER BY 1 keeps 1.0 and 2.0.
        let a = [(1, 'a'), (2, 'a'), (3, 'a')];
        let b = [(1, 'b'), (1, 'b'), (2, 'b')];
        assert_eq!(firsts(&[&a, &b]), vec![(1, 'a'), (2, 'b'), (3, 'a')]);
        // The arms the other way round: 1.00 and 2.00.
        assert_eq!(firsts(&[&b, &a]), vec![(1, 'b'), (2, 'a'), (3, 'a')]);
    }
}
