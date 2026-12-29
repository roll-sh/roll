//! Groups. What an aggregate makes of its rows is `mysql_types::agg`'s; duplicates (DISTINCT) and
//! order (GROUP_CONCAT's ORDER BY) are taken care of here, before a state sees them.
//!
//! When memory is full, the groups there are go on; rows of others are split by the hash of their
//! key onto disk, and grouped piece by piece after the rest.

use super::spill::{Parts, Run};
use super::work::{Budget, Charge};
use super::{BATCH, one_key, row_key};
use crate::plan::{Aggregate, Expr};
use mysql_types::agg::State;
use mysql_types::compare::order;
use mysql_types::{Env, Result, Row, Type, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Groups being made, and then given out.
pub struct Grouping {
    budget: Arc<Budget>,
    keys: Vec<Type>,
    /// WITH ROLLUP: a row counts for its group, for that of its first keys, and so on to that of all.
    /// Its groups are given in the keys' order, so they stay in memory.
    rollup: bool,
    by_key: HashMap<Vec<u8>, usize>,
    /// In the order they were met: how many of the keys count, the keys, and the aggregates.
    groups: Vec<Group>,
    charge: Charge,
    level: u32,
    later: Option<Parts>,
    pieces: Vec<(u32, Run)>,
    /// Those that are done, and how many of them were given.
    out: Option<(u64, std::vec::IntoIter<Group>)>,
}

type Group = (usize, Row, Vec<Collected>);

/// An aggregate's rows so far.
pub struct Collected {
    /// DISTINCT: what came already.
    seen: Option<HashSet<Vec<u8>>>,
    /// `None`: the group's first value, once there is one.
    state: Option<State>,
    first: Option<Value>,
    /// Rows that wait to be put in order.
    waiting: Vec<Row>,
}

impl Grouping {
    pub fn new(keys: &[Expr], aggregates: &[Aggregate], rollup: bool, budget: &Arc<Budget>) -> Grouping {
        let mut g = Grouping {
            budget: budget.clone(), keys: keys.iter().map(|k| k.ty.clone()).collect(), rollup, by_key: HashMap::new(), groups: Vec::new(),
            charge: Charge::new(budget), level: 0, later: None, pieces: Vec::new(), out: None,
        };
        // Without GROUP BY there is one group, of no rows too.
        if keys.is_empty() {
            g.by_key.insert(Vec::new(), 0);
            g.groups.push((0, vec![], aggregates.iter().map(Collected::new).collect()));
        }
        g
    }

    /// A row: its key's values, and for each aggregate its arguments and what it orders by.
    pub async fn add(&mut self, key: Row, args: Vec<Row>, aggregates: &[Aggregate], env: &mut Env) -> Result<()> {
        let mut bytes = row_key(&key, &self.keys)?;
        if self.rollup {
            for level in (0..self.keys.len()).rev() {
                let mut shorter = key.clone();
                shorter[level..].fill(Value::Null);
                let mut bytes = row_key(&shorter, &self.keys)?;
                bytes.push(level as u8);
                self.put(level, bytes, shorter, args.clone(), aggregates, env)?;
            }
            // A NULL that is a value isn't one that stands for all of them.
            bytes.push(self.keys.len() as u8);
        }
        if let (Some(later), false) = (&mut self.later, self.by_key.contains_key(&bytes)) {
            let mut parts: Vec<&[Value]> = vec![&key];
            parts.extend(args.iter().map(|a| &a[..]));
            return later.push(&bytes, &parts).await;
        }
        self.put(self.keys.len(), bytes, key, args, aggregates, env)?;
        if self.later.is_none() && !self.rollup && !self.keys.is_empty() && self.charge.is_full() {
            self.later = Some(Parts::new(&self.budget, self.level));
        }
        Ok(())
    }

    fn put(&mut self, level: usize, bytes: Vec<u8>, mut key: Row, args: Vec<Row>, aggregates: &[Aggregate], env: &mut Env) -> Result<()> {
        let at = match self.by_key.get(&bytes) {
            Some(at) => *at,
            None => {
                self.charge.keep(&mut key)?;
                self.charge.add(bytes.len() + 64 + aggregates.len() * size_of::<Collected>())?;
                self.by_key.insert(bytes, self.groups.len());
                self.groups.push((level, key, aggregates.iter().map(Collected::new).collect()));
                self.groups.len() - 1
            }
        };
        for ((c, a), args) in self.groups[at].2.iter_mut().zip(aggregates).zip(args) {
            c.add(a, args, env, &mut self.charge)?;
        }
        Ok(())
    }

    /// After the last row: rows of the keys, then the aggregates; `None` when that is all.
    pub async fn batch(&mut self, aggregates: &[Aggregate], env: &mut Env) -> Result<Option<Vec<Row>>> {
        loop {
            if let Some((given, out)) = &mut self.out {
                let mut rows = Vec::new();
                for (level, mut row, collected) in out.by_ref().take(BATCH) {
                    *given += 1;
                    env.row = *given;
                    for (c, a) in collected.into_iter().zip(aggregates) {
                        row.push(match &a.grouping[..] {
                            [] => c.finish(a, env, &mut self.charge)?,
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
                let Some((level, run)) = self.pieces.pop() else { return Ok(None) };
                self.level = level;
                let mut run = run.read();
                while let Some(mut key) = run.next().await? {
                    let mut rest = key.split_off(self.keys.len()).into_iter();
                    let args = aggregates.iter().map(|a| rest.by_ref().take(a.args.len() + a.order.len()).collect()).collect();
                    self.add(key, args, aggregates, env).await?;
                }
            }
            self.out = Some((0, self.finish(env)?.into_iter()));
        }
    }

    fn finish(&mut self, env: &mut Env) -> Result<Vec<Group>> {
        self.by_key.clear();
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

/// What a row takes here, in steps of some nanoseconds.
const ROW: usize = 64;

impl Collected {
    pub fn new(a: &Aggregate) -> Collected {
        Collected { seen: a.distinct.then(HashSet::new), state: a.func.as_ref().map(|f| f.0.state()), first: None, waiting: vec![] }
    }

    /// `row`: the arguments, then what the aggregate orders by.
    pub fn add(&mut self, a: &Aggregate, mut row: Row, env: &mut Env, charge: &mut Charge) -> Result<()> {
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
        if let Some(seen) = &mut self.seen {
            let mut key = Vec::new();
            for (v, e) in row.iter().zip(&a.args) {
                one_key(v, &e.ty, &mut key)?;
            }
            if seen.contains(&key) {
                return Ok(());
            }
            charge.add(key.len() + 48)?;
            seen.insert(key);
        }
        if !a.order.is_empty() {
            charge.keep(&mut row)?;
            self.waiting.push(row);
            return Ok(());
        }
        row.truncate(a.args.len());
        self.feed(a, &row, env, charge)
    }

    fn feed(&mut self, a: &Aggregate, args: &[Value], env: &mut Env, charge: &mut Charge) -> Result<()> {
        env.work.step(ROW)?;
        let (Some(state), Some(f)) = (&mut self.state, &a.func) else { return Ok(()) };
        // Only the ones that keep their rows grow.
        if let State::Array(_) | State::Object(_) = state {
            // Their elements are in a list that doubles.
            let each = 2 * size_of::<(Box<str>, mysql_types::Json)>();
            charge.add(args.iter().map(|v| v.heap_size() + each).sum())?;
        }
        // (While it grows, a text's old buffer and the new one are there.)
        if let Some((has, then)) = state.grows(&f.0, args, env) {
            charge.add(then)?;
            state.room(then);
            charge.give(has);
        }
        // The value it holds on to, a MAX's, takes the place of the one before.
        let text = |v: &Value| if let Value::Bytes(b) = v { Some(b.as_ptr()) } else { None };
        let (before, was) = if let State::One(v) = state { (v.holds(), text(v)) } else { (0, None) };
        state.add(&f.0, args, env)?;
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
        let mut waiting = self.waiting;
        super::sort_by(&mut waiting, &mut env.work, |x, y| {
            let mut each = a.order.iter().enumerate().map(|(n, o)| {
                let c = order(&x[from + n], &y[from + n], &o.expr.ty);
                if o.desc { c.reverse() } else { c }
            });
            each.find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
        })?;
        if let State::Text { .. } = state && !waiting.is_empty() {
            // How long it gets is known. (The row that is too much is put in before it's cut.)
            let each = || waiting.iter().map(|r| f.0.adds(&r[..from]));
            let bytes = each().sum::<usize>().min(env.group_concat_max_len.saturating_add(each().max().unwrap_or(0)));
            charge.add(bytes)?;
            state.room(bytes);
        }
        let before = state.buffer();
        for r in &waiting {
            env.work.step(ROW)?;
            state.add(&f.0, &r[..from], env)?;
        }
        let rows: usize = waiting.iter().map(|r| super::work::row_size(r)).sum();
        drop(waiting);
        if let State::Text { .. } = state {
            // From here on the value counts the text. (What a document's elements take stays counted for the rows.)
            charge.give(before + rows);
        }
        state.into_value(&f.0, env)
    }
}
