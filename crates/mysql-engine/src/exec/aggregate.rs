//! Groups. What an aggregate makes of its rows is `mysql_types::agg`'s; duplicates (DISTINCT) and
//! order (GROUP_CONCAT's ORDER BY) are taken care of here, before a state sees them.

use super::{Memory, one_key, row_key};
use crate::plan::{Aggregate, Expr};
use mysql_types::agg::State;
use mysql_types::compare::order;
use mysql_types::{Env, Result, Row, Type, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

pub struct Groups<'q> {
    keys: Vec<Type>,
    aggregates: &'q [Aggregate],
    by_key: HashMap<Vec<u8>, usize>,
    /// In the order they were met: how many of the keys count, the keys, and the aggregates.
    groups: Vec<(usize, Row, Vec<Collected>)>,
    /// WITH ROLLUP: a row counts for its group, for that of its first keys, and so on to that of all.
    rollup: bool,
}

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

impl<'q> Groups<'q> {
    pub fn new(keys: &[Expr], aggregates: &'q [Aggregate], rollup: bool) -> Groups<'q> {
        let mut g = Groups { keys: keys.iter().map(|k| k.ty.clone()).collect(), aggregates, by_key: HashMap::new(), groups: Vec::new(), rollup };
        // Without GROUP BY there is one group, of no rows too.
        if keys.is_empty() {
            g.by_key.insert(Vec::new(), 0);
            g.groups.push((0, vec![], aggregates.iter().map(Collected::new).collect()));
        }
        g
    }

    /// A row: its key's values, and for each aggregate its arguments and what it orders by.
    pub fn add(&mut self, key: Row, args: Vec<Row>, env: &mut Env, memory: &mut Memory) -> Result<()> {
        if self.rollup {
            for level in (0..self.keys.len()).rev() {
                let mut shorter = key.clone();
                shorter[level..].fill(Value::Null);
                self.add_to(level, shorter, args.clone(), env, memory)?;
            }
        }
        self.add_to(self.keys.len(), key, args, env, memory)
    }

    fn add_to(&mut self, level: usize, key: Row, args: Vec<Row>, env: &mut Env, memory: &mut Memory) -> Result<()> {
        let mut bytes = row_key(&key, &self.keys)?;
        if self.rollup {
            // A NULL that is a value isn't one that stands for all of them.
            bytes.push(level as u8);
        }
        let at = match self.by_key.get(&bytes) {
            Some(at) => *at,
            None => {
                memory.take(bytes.len() + 64 + self.aggregates.len() * size_of::<Collected>())?;
                memory.row(&key)?;
                self.by_key.insert(bytes, self.groups.len());
                self.groups.push((level, key, self.aggregates.iter().map(Collected::new).collect()));
                self.groups.len() - 1
            }
        };
        for ((c, a), args) in self.groups[at].2.iter_mut().zip(self.aggregates).zip(args) {
            c.add(a, args, env, memory)?;
        }
        Ok(())
    }

    /// Rows of the keys, then the aggregates.
    pub fn finish(mut self, env: &mut Env) -> Result<Vec<Row>> {
        if self.rollup {
            // In the keys' order, and a sum after the groups it sums.
            let keys = &self.keys;
            self.groups.sort_by(|(l, a, _), (m, b, _)| {
                for (n, ty) in keys.iter().enumerate() {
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
            });
        }
        self.groups.into_iter().enumerate().map(|(n, (_, mut row, collected))| {
            env.row = n as u64 + 1;
            for (c, a) in collected.into_iter().zip(self.aggregates) {
                row.push(c.finish(a, env)?);
            }
            Ok(row)
        }).collect()
    }
}

impl Collected {
    pub fn new(a: &Aggregate) -> Collected {
        Collected { seen: a.distinct.then(HashSet::new), state: a.func.as_ref().map(|f| f.0.state()), first: None, waiting: vec![] }
    }

    /// `row`: the arguments, then what the aggregate orders by.
    pub fn add(&mut self, a: &Aggregate, mut row: Row, env: &mut Env, memory: &mut Memory) -> Result<()> {
        if self.state.is_none() {
            self.first.get_or_insert_with(|| row.swap_remove(0));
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
            memory.take(key.len() + 48)?;
            seen.insert(key);
        }
        if !a.order.is_empty() {
            memory.row(&row)?;
            self.waiting.push(row);
            return Ok(());
        }
        row.truncate(a.args.len());
        self.feed(a, &row, env, memory)
    }

    fn feed(&mut self, a: &Aggregate, args: &[Value], env: &mut Env, memory: &mut Memory) -> Result<()> {
        let (Some(state), Some(f)) = (&mut self.state, &a.func) else { return Ok(()) };
        // Only the ones that keep their rows grow.
        let grows = matches!(state, State::Text { .. } | State::Array(_) | State::Object(_));
        if grows {
            memory.take(args.iter().map(|v| v.heap_size() + 16).sum())?;
        }
        state.add(&f.0, args, env)
    }

    pub fn finish(self, a: &Aggregate, env: &mut Env) -> Result<Value> {
        let (Some(mut state), Some(f)) = (self.state, &a.func) else { return Ok(self.first.unwrap_or(Value::Null)) };
        let from = a.args.len();
        let mut waiting = self.waiting;
        waiting.sort_by(|x, y| {
            let mut each = a.order.iter().enumerate().map(|(n, o)| {
                let c = order(&x[from + n], &y[from + n], &o.expr.ty);
                if o.desc { c.reverse() } else { c }
            });
            each.find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
        });
        for r in &waiting {
            state.add(&f.0, &r[..from], env)?;
        }
        state.finish(&f.0, env)
    }
}
