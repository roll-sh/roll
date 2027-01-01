//! Groups. What an aggregate makes of its rows is `mysql_types::agg`'s; duplicates (DISTINCT) and
//! order (GROUP_CONCAT's ORDER BY) are taken care of here, before a state sees them.
//!
//! When memory is full, the groups there are go on; rows of others are split by the hash of their
//! key onto disk, and grouped piece by piece after the rest. Of the groups there are, the values of a
//! DISTINCT go the same way ([`Beyond`]).

use super::dedup::Dedup;
use super::many::{Held, Many, Pace};
use super::sort::Sorter;
use super::spill::{Parts, Run};
use super::work::{Budget, Charge};
use super::{BATCH, Cx, as_it_is, one_key, row_key};
use crate::plan::{Aggregate, Expr, ExprKind, Order};
use crate::typing;
use mysql_types::agg::{Kinds, State};
use mysql_types::compare::order;
use mysql_types::{Env, Kind, Result, Row, Type, Value};
use std::cmp::Ordering;
use std::sync::Arc;

/// Groups being made, and then given out.
pub struct Grouping {
    budget: Arc<Budget>,
    keys: Vec<Type>,
    /// WITH ROLLUP: a row counts for its group, for that of its first keys, and so on to that of all.
    /// Its groups are given in the keys' order, so they stay in memory.
    rollup: bool,
    by_key: Held<usize>,
    /// In the order they were met: how many of the keys count, the keys, and the aggregates.
    groups: Vec<Group>,
    charge: Charge,
    /// The same of the values of a DISTINCT that came already, and those that came when memory was full.
    seen: Charge,
    beyond: Option<Beyond>,
    /// With so much kept the groups are looked at again for rows that a text has no use for.
    cut_at: usize,
    level: u32,
    later: Option<Parts>,
    pieces: Vec<(u32, Run)>,
    /// Those that are done, and how many of them were given.
    out: Option<(u64, std::vec::IntoIter<Group>)>,
}

type Group = (usize, Row, Vec<Collected>);

/// Values of a DISTINCT that aren't in their group's set, which grows no more. Which of them are new is found for all aggregates and
/// groups together, on disk if need be. Each is a row: which aggregate it's for and of which group, how many came before it, and
/// the aggregate's arguments and order.
struct Beyond {
    values: Dedup,
    came: u64,
}

/// What stands before the arguments there.
const BEFORE: usize = 3;

/// One for a group, by its aggregate's and its own place, with its key.
type Late = (usize, usize, Vec<u8>, Row);

/// An aggregate's rows so far.
pub struct Collected {
    /// DISTINCT: what came already.
    seen: Option<Many<()>>,
    /// `None`: the group's first value, once there is one.
    state: Option<State>,
    first: Option<Value>,
    /// Rows that wait to be put in order, and with how many the next look is taken at which of them a text has no use for.
    waiting: Vec<Row>,
    look: usize,
    /// What is counted for a text's buffer.
    buffer: usize,
}

impl Grouping {
    pub fn new(keys: &[Expr], aggregates: &[Aggregate], rollup: bool, budget: &Arc<Budget>) -> Grouping {
        let mut g = Grouping {
            budget: budget.clone(), keys: keys.iter().map(|k| k.ty.clone()).collect(), rollup, by_key: Held::new(Charge::new(budget)), groups: Vec::new(),
            charge: Charge::new(budget), seen: Charge::new(budget), beyond: None, cut_at: 0, level: 0, later: None, pieces: Vec::new(), out: None,
        };
        // Without GROUP BY there is one group, of no rows too. Nobody looks for it by a key.
        if keys.is_empty() {
            g.groups.push((0, vec![], aggregates.iter().map(Collected::new).collect()));
        }
        g
    }

    /// Without GROUP BY: so many rows, of which every aggregate asks no more than that ([`counts`]).
    pub fn add_rows(&mut self, rows: u64) {
        self.groups[0].2.iter_mut().filter_map(|c| c.state.as_mut()).for_each(|s| s.add_rows(rows));
    }

    /// A row without GROUP BY whose values the aggregates take where they stand in it. `false`: one of them needs more than that,
    /// and the row is still to be added.
    pub fn add_from(&mut self, row: &[Value], aggregates: &[Aggregate], env: &mut Env) -> Result<bool> {
        let direct = |a: &Aggregate| a.func.is_some() && !a.distinct && a.order.is_empty() && a.args.len() < 2 && a.args.iter().all(|e| as_it_is(e, row).is_some());
        if !self.keys.is_empty() || !aggregates.iter().all(direct) {
            return Ok(false);
        }
        for (c, a) in self.groups[0].2.iter_mut().zip(aggregates) {
            c.feed(a, a.args.first().and_then(|e| as_it_is(e, row)).map_or(&[], std::slice::from_ref), env, &mut self.charge)?;
        }
        Ok(true)
    }

    /// A row: its key's values, and for each aggregate its arguments and what it orders by.
    pub async fn add(&mut self, key: Row, args: Vec<Row>, aggregates: &[Aggregate], env: &mut Env) -> Result<()> {
        let mut late = Vec::new();
        let mut bytes = if self.keys.is_empty() { Vec::new() } else { row_key(&key, &self.keys)? };
        if self.rollup {
            for level in (0..self.keys.len()).rev() {
                let mut shorter = key.clone();
                shorter[level..].fill(Value::Null);
                let mut bytes = row_key(&shorter, &self.keys)?;
                bytes.push(level as u8);
                self.put(level, bytes, shorter, args.clone(), aggregates, &mut late, env)?;
            }
            // A NULL that is a value isn't one that stands for all of them.
            bytes.push(self.keys.len() as u8);
        }
        if let (Some(later), false) = (&mut self.later, self.by_key.contains(&bytes)) {
            let mut parts: Vec<&[Value]> = vec![&key];
            parts.extend(args.iter().map(|a| &a[..]));
            return later.push(&bytes, &parts).await;
        }
        self.put(self.keys.len(), bytes, key, args, aggregates, &mut late, env)?;
        for (n, at, key, args) in late {
            let b = self.beyond.as_mut().expect("it is there from when one comes late");
            b.came += 1;
            let mut row = Vec::with_capacity(BEFORE + args.len());
            row.extend([n as u64, at as u64, b.came].map(Value::UInt));
            row.extend(args);
            if let Some(row) = b.values.offer(key, row).await? {
                self.take(row, aggregates, env)?;
            }
        }
        self.cut(aggregates, env).await?;
        if (self.later.is_none() || self.beyond.is_none()) && (self.charge.is_full() || self.seen.is_full() || self.by_key.charge.is_full()) {
            if self.beyond.is_none() && aggregates.iter().any(|a| a.distinct) {
                self.beyond = Some(Beyond { values: Dedup::new(&self.budget), came: 0 });
            }
            if self.later.is_none() && !self.rollup && !self.keys.is_empty() {
                self.later = Some(Parts::new(&self.budget, self.level));
            }
        }
        Ok(())
    }

    /// When memory is full, let go of the rows that no group's text has a use for.
    async fn cut(&mut self, aggregates: &[Aggregate], env: &mut Env) -> Result<()> {
        if !self.charge.is_full() || self.charge.bytes() < self.cut_at || aggregates.iter().all(|a| a.order.is_empty()) {
            return Ok(());
        }
        let mut pace = Pace::default();
        for (c, a) in self.groups.iter_mut().flat_map(|g| g.2.iter_mut().zip(aggregates)) {
            c.cut(a, env, &mut self.charge)?;
            pace.row().await;
        }
        // (Not before a quarter more is there: it sorts what waits.)
        self.cut_at = self.charge.bytes() / 4 * 5;
        Ok(())
    }

    /// A row of [`Beyond`] that is new.
    fn take(&mut self, mut row: Row, aggregates: &[Aggregate], env: &mut Env) -> Result<()> {
        let args = row.split_off(BEFORE);
        let (n, at) = (place(&row[0]), place(&row[1]));
        self.groups[at].2[n].take(&aggregates[n], args, env, &mut self.charge)
    }

    /// After the last row of the groups there are: the new ones among those that came late.
    async fn take_late(&mut self, mut late: Beyond, aggregates: &[Aggregate], cx: &mut Cx<'_>) -> Result<()> {
        // None of them is in the sets.
        let mut pace = Pace::default();
        for c in self.groups.iter_mut().flat_map(|g| &mut g.2) {
            if let Some(seen) = c.seen.take() {
                seen.let_go().await;
            }
            pace.row().await;
        }
        self.seen.clear();
        // They come in any order. A sum of integers doesn't mind; a text does, and the last digits of a DOUBLE.
        let in_order: Vec<bool> = aggregates.iter().map(|a| a.func.as_ref().is_some_and(|f| !matches!(f.0.state(), State::Count(_) | State::Exact { .. } | State::Bits(_)))).collect();
        let by = [Order { expr: typing::column(0, Type::int(Kind::BigInt, true), false), desc: false }];
        let mut sorter = Sorter::new(usize::MAX, &self.budget);
        while let Some(rows) = late.values.rest().await? {
            cx.step().await?;
            for row in rows {
                if in_order[place(&row[0])] {
                    sorter.push(vec![row[2].clone()], row, &by).await?;
                } else {
                    self.take(row, aggregates, cx.env)?;
                }
            }
        }
        let mut sorted = sorter.finish(&by).await?;
        while let Some(rows) = sorted.batch(&by).await? {
            cx.step().await?;
            for row in rows {
                self.take(row, aggregates, cx.env)?;
            }
            self.cut(aggregates, cx.env).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments, reason = "a row and where it goes")]
    fn put(&mut self, level: usize, bytes: Vec<u8>, mut key: Row, args: Vec<Row>, aggregates: &[Aggregate], late: &mut Vec<Late>, env: &mut Env) -> Result<()> {
        let known = if self.keys.is_empty() { Some(0) } else { self.by_key.get(&bytes).copied() };
        let at = match known {
            Some(at) => at,
            None => {
                self.charge.keep(&mut key)?;
                self.charge.add(aggregates.len() * size_of::<Collected>())?;
                self.by_key.charge.add(bytes.len() + 64)?;
                self.by_key.insert(bytes, self.groups.len());
                self.groups.push((level, key, aggregates.iter().map(Collected::new).collect()));
                self.groups.len() - 1
            }
        };
        for (n, ((c, a), args)) in self.groups[at].2.iter_mut().zip(aggregates).zip(args).enumerate() {
            if !a.distinct {
                c.take(a, args, env, &mut self.charge)?;
                continue;
            }
            let mut key = Vec::new();
            if self.beyond.is_some() {
                key.extend_from_slice(&(n as u32).to_le_bytes());
                key.extend_from_slice(&(at as u64).to_le_bytes());
            }
            let before = key.len();
            for (v, e) in args.iter().zip(&a.args) {
                one_key(v, &e.ty, &mut key)?;
            }
            if c.has_enough(a) || c.seen.as_ref().is_some_and(|seen| seen.contains(&key[before..])) {
                continue;
            }
            if self.beyond.is_some() {
                late.push((n, at, key, args));
                continue;
            }
            self.seen.add(key.len() + 48)?;
            c.seen.get_or_insert_default().insert(key, ());
            c.take(a, args, env, &mut self.charge)?;
        }
        Ok(())
    }

    /// After the last row: rows of the keys, then the aggregates; `None` when that is all.
    pub async fn batch(&mut self, aggregates: &[Aggregate], cx: &mut Cx<'_>) -> Result<Option<Vec<Row>>> {
        loop {
            if let Some((given, out)) = &mut self.out {
                let mut rows = Vec::new();
                for (level, mut row, collected) in out.by_ref().take(BATCH) {
                    *given += 1;
                    // (Each of these may be a long call by itself: a large GROUP_CONCAT or JSON_ARRAYAGG is made here.)
                    cx.turn().await?;
                    cx.env.row = *given;
                    for (mut c, a) in collected.into_iter().zip(aggregates) {
                        if let Some(seen) = c.seen.take() {
                            seen.let_go().await;
                        }
                        row.push(match &a.grouping[..] {
                            [] => c.finish(a, cx.env, &mut self.charge)?,
                            keys => Value::Int(keys.iter().fold(0, |bits, k| bits << 1 | (*k >= level) as i64)),
                        });
                    }
                    rows.push(row);
                }
                if !rows.is_empty() {
                    return Ok(Some(rows));
                }
                self.out = None;
                if let Some(parts) = self.later.take() {
                    let level = self.level + 1;
                    self.pieces.extend(parts.finish().await?.into_iter().flatten().map(|r| (level, r)));
                }
                self.charge.clear();
                self.seen.clear();
                self.cut_at = 0;
                let Some((level, run)) = self.pieces.pop() else { return Ok(None) };
                self.level = level;
                let (mut run, mut pace) = (run.read(), Pace::default());
                while let Some(mut key) = run.next().await? {
                    pace.row().await;
                    let mut rest = key.split_off(self.keys.len()).into_iter();
                    let args = aggregates.iter().map(|a| rest.by_ref().take(a.args.len() + a.order.len()).collect()).collect();
                    self.add(key, args, aggregates, cx.env).await?;
                }
            }
            self.by_key.empty().await;
            cx.turn().await?;
            if let Some(late) = self.beyond.take() {
                self.take_late(late, aggregates, cx).await?;
            }
            self.out = Some((0, self.finish(cx.env)?.into_iter()));
        }
    }

    fn finish(&mut self, env: &mut Env) -> Result<Vec<Group>> {
        let mut groups = std::mem::take(&mut self.groups);
        if self.rollup {
            // In the keys' order, and a sum after the groups it sums.
            super::sort_by(&mut groups, &mut env.work, |(l, a, _), (m, b, _)| {
                for (n, ty) in self.keys.iter().enumerate() {
                    let c = match (n < *l, n < *m) {
                        (true, true) => order(&a[n], &b[n], ty),
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        (false, false) => return Ordering::Equal,
                    };
                    if c.is_ne() {
                        return c;
                    }
                }
                Ordering::Equal
            })?;
        }
        Ok(groups)
    }
}

/// It is the number of rows: `COUNT(*)`, or of a constant or a column that is never NULL.
pub fn counts(a: &Aggregate) -> bool {
    let never_null = |e: &Expr| match &e.kind {
        ExprKind::Const(v) => !v.is_null(),
        ExprKind::Slot(_) => !e.nullable,
        _ => false,
    };
    a.func.as_ref().is_some_and(|f| f.0.kind == Kinds::Count) && !a.distinct && a.args.iter().all(never_null)
}

/// A number that this file put into a row.
fn place(v: &Value) -> usize {
    let Value::UInt(n) = v else { unreachable!("it was put there") };
    *n as usize
}

/// What a row takes here, in steps of some nanoseconds.
pub const ROW: usize = 64;

/// The next row of a group. `counted`: for its text's buffer, which grows with that.
fn add(state: &mut State, counted: &mut usize, f: &mysql_types::agg::Aggregate, args: &[Value], env: &mut Env, charge: &mut Charge) -> Result<()> {
    // (While it grows the old one and the new one are there.)
    if let Some(then) = state.grows(f, args, env) {
        charge.add(then)?;
        state.room(then);
        charge.give(std::mem::replace(counted, then));
    }
    state.add(f, args, env)?;
    // It was longer than one sees before, in another character set for instance.
    if state.buffer() > *counted {
        charge.add(state.buffer() - *counted)?;
        *counted = state.buffer();
    }
    Ok(())
}

/// So many rows wait before the first look at them.
const LOOK: usize = 1 << 10;

/// Sort an aggregate's rows by its ORDER BY. The same to that stay as they came.
fn in_order(rows: &mut [Row], a: &Aggregate, env: &mut Env) -> Result<()> {
    let from = a.args.len();
    super::sort_by(rows, &mut env.work, |x, y| {
        let mut each = a.order.iter().enumerate().map(|(n, o)| {
            let c = order(&x[from + n], &y[from + n], &o.expr.ty);
            if o.desc { c.reverse() } else { c }
        });
        each.find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
    })
}

impl Collected {
    pub fn new(a: &Aggregate) -> Collected {
        Collected { seen: None, state: a.func.as_ref().map(|f| f.0.state()), first: None, waiting: vec![], look: LOOK, buffer: 0 }
    }

    /// A text that was cut has no use for more, unless what comes may stand before it.
    fn has_enough(&self, a: &Aggregate) -> bool {
        a.order.is_empty() && matches!(self.state, Some(State::Text { cut: true, .. }))
    }

    /// `row`: the arguments, then what the aggregate orders by. (With DISTINCT it is one that didn't come before.)
    fn take(&mut self, a: &Aggregate, mut row: Row, env: &mut Env, charge: &mut Charge) -> Result<()> {
        if !a.grouping.is_empty() {
            return Ok(());
        }
        if self.state.is_none() {
            if self.first.is_none() {
                let mut v = row.swap_remove(0);
                v.keep();
                charge.add(v.holds())?;
                self.first = Some(v);
            }
            return Ok(());
        }
        if !a.order.is_empty() {
            charge.keep(&mut row)?;
            self.waiting.push(row);
            return if self.waiting.len() < self.look { Ok(()) } else { self.cut(a, env, charge) };
        }
        row.truncate(a.args.len());
        self.feed(a, &row, env, charge)
    }

    /// Let go of the rows that a text comes to only once it is as long as it may be.
    fn cut(&mut self, a: &Aggregate, env: &mut Env, charge: &mut Charge) -> Result<()> {
        if let (Some(State::Text { .. }), Some(f), true) = (&self.state, &a.func, self.waiting.len() > 1) {
            in_order(&mut self.waiting, a, env)?;
            // (At least: in another character set four bytes may become one. A row with a NULL adds nothing.)
            let least = |(v, e): (&Value, &Expr)| match v {
                Value::Bytes(b) if e.ty.is_string() && e.ty.charset() == f.0.ty.charset() => b.len(),
                Value::Bytes(b) => b.len() / 4,
                _ => 1,
            };
            let (mut long, separator) = (0, f.0.adds(&[]));
            let enough = self.waiting.iter().position(|r| {
                let args = &r[..a.args.len()];
                if !args.iter().any(Value::is_null) {
                    long += separator + args.iter().zip(&a.args).map(least).sum::<usize>();
                }
                // (The first has no separator before it.)
                long > env.group_concat_max_len.saturating_add(separator)
            });
            for gone in self.waiting.drain(enough.map_or(self.waiting.len(), |n| n + 1)..) {
                charge.give(super::work::row_size(&gone));
            }
        }
        self.look = LOOK.max(2 * self.waiting.len());
        Ok(())
    }

    /// Of the rows it has.
    pub fn so_far(&self, a: &Aggregate, env: &mut Env) -> Result<Value> {
        match (&self.state, &a.func) {
            (Some(state), Some(f)) => state.finish(&f.0, env),
            _ => Ok(self.first.clone().unwrap_or(Value::Null)),
        }
    }

    /// [`State::take_off`] of a row that was fed.
    pub fn take_off(&mut self, a: &Aggregate, args: &[Value], env: &mut Env) -> Result<bool> {
        env.work.step(ROW)?;
        let (Some(state), Some(f)) = (&mut self.state, &a.func) else { return Ok(false) };
        state.take_off(&f.0, args, env)
    }

    pub fn feed(&mut self, a: &Aggregate, args: &[Value], env: &mut Env, charge: &mut Charge) -> Result<()> {
        env.work.step(ROW)?;
        let (Some(state), Some(f)) = (&mut self.state, &a.func) else { return Ok(()) };
        // Only the ones that keep their rows grow.
        if let State::Array(_) | State::Object(_) = state {
            // Their elements are in a list that doubles.
            let each = 2 * size_of::<(Box<str>, mysql_types::Json)>();
            charge.add(args.iter().map(|v| v.heap_size() + each).sum())?;
        }
        // The value it holds on to, a MAX's, takes the place of the one before.
        let text = |v: &Value| if let Value::Bytes(b) = v { Some(b.as_ptr()) } else { None };
        let (before, was) = if let State::One(v) = state { (v.holds(), text(v)) } else { (0, None) };
        add(state, &mut self.buffer, &f.0, args, env, charge)?;
        if let State::One(v) = state {
            if text(v) != was {
                v.keep();
            }
            charge.give(before);
            charge.add(v.holds())?;
        }
        Ok(())
    }

    pub fn finish(self, a: &Aggregate, env: &mut Env, charge: &mut Charge) -> Result<Value> {
        let (Some(mut state), Some(f)) = (self.state, &a.func) else { return Ok(self.first.unwrap_or(Value::Null)) };
        let from = a.args.len();
        let (mut waiting, mut counted) = (self.waiting, self.buffer);
        in_order(&mut waiting, a, env)?;
        if let State::Text { .. } = state && !waiting.is_empty() {
            // How long it gets is known. (The row that is too much is put in before it's cut.)
            let each = || waiting.iter().map(|r| f.0.adds(&r[..from]));
            let bytes = each().sum::<usize>().min(env.group_concat_max_len.saturating_add(each().max().unwrap_or(0)));
            charge.add(bytes)?;
            state.room(bytes);
            counted = bytes;
        }
        for r in &waiting {
            env.work.step(ROW)?;
            add(&mut state, &mut counted, &f.0, &r[..from], env, charge)?;
        }
        let rows: usize = waiting.iter().map(|r| super::work::row_size(r)).sum();
        drop(waiting);
        if let State::Text { .. } = state {
            // From here on the value counts the text. (What a document's elements take stays counted for the rows.)
            charge.give(counted + rows);
        }
        state.into_value(&f.0, env)
    }
}

#[cfg(test)]
mod tests {
    use super::super::work::{Work, WorkOptions};
    use super::*;
    use crate::plan::Collect;
    use mysql_types::func::Arg;
    use mysql_types::{Collation, DateTime, Kind};

    /// A text that becomes longer than its arguments look: what is counted for it is its buffer, and all of it is given back.
    #[test]
    fn a_groups_text_counts_as_large_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let budget = Budget::new(Work::new(WorkOptions::new(dir.path())).unwrap(), None);
        let mut env = Env { group_concat_max_len: 100 << 20, ..Env::default() };
        let text = |name| Type::varchar(400, Collation::by_name(name).unwrap());
        let time = Value::DateTime(DateTime { year: 2024, month: 12, day: 31, hour: 23, minute: 59, second: 59, micros: 999_999 });
        let narrow = Value::str(&"a".repeat(300));
        let rows = [(vec![Type { scale: 6, ..Type::new(Kind::DateTime) }], vec![time]), (vec![text("latin1_swedish_ci"), text("utf16_general_ci")], vec![narrow, Value::str("")])];
        for (types, row) in rows {
            let args: Vec<Arg> = types.iter().map(|t| Arg::of(t.clone())).collect();
            let f = mysql_types::agg::Aggregate::new(mysql_types::agg::Kinds::GroupConcat, &args, None, &env).unwrap();
            let ty = f.ty.clone();
            let a = Aggregate { func: Some(Collect(Arc::new(f))), grouping: vec![], distinct: false, args: vec![], order: vec![], separator: vec![], ty };
            let (mut charge, mut c) = (Charge::new(&budget), Collected::new(&a));
            for n in 0..20_000 {
                c.feed(&a, &row, &mut env, &mut charge).unwrap();
                let buffer = c.state.as_ref().unwrap().buffer();
                assert_eq!(charge.bytes(), buffer, "after {n} rows");
            }
            let long = c.finish(&a, &mut env, &mut charge).unwrap();
            assert!(long.heap_size() > 20_000 * 26 && charge.bytes() == 0, "{} {}", long.heap_size(), charge.bytes());
        }
    }
}
