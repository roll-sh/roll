//! Groups, and what aggregate functions make of them.

use super::{Memory, one_key, row_key};
use crate::plan::{Aggregate, Expr};
use mysql_parser::ast::AggregateFunc as F;
use mysql_types::compare::order;
use mysql_types::{Decimal, Env, Error, Json, Kind, Result, Row, Type, Value, cast};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub struct Groups<'q> {
    keys: Vec<Type>,
    aggregates: &'q [Aggregate],
    by_key: HashMap<Vec<u8>, usize>,
    /// In the order they were met.
    groups: Vec<(Row, Vec<State>)>,
}

impl<'q> Groups<'q> {
    pub fn new(keys: &[Expr], aggregates: &'q [Aggregate]) -> Groups<'q> {
        let mut g = Groups { keys: keys.iter().map(|k| k.ty.clone()).collect(), aggregates, by_key: HashMap::new(), groups: Vec::new() };
        // Without GROUP BY there is one group, of no rows too.
        if keys.is_empty() {
            g.by_key.insert(Vec::new(), 0);
            g.groups.push((vec![], g.states()));
        }
        g
    }

    fn states(&self) -> Vec<State> {
        self.aggregates.iter().map(State::new).collect()
    }

    /// A row: its key's values, and for each aggregate its arguments and what it orders by.
    pub fn add(&mut self, key: Row, args: Vec<Row>, env: &mut Env, memory: &mut Memory) -> Result<()> {
        let bytes = row_key(&key, &self.keys)?;
        let at = match self.by_key.get(&bytes) {
            Some(at) => *at,
            None => {
                memory.take(bytes.len() + 64 + self.aggregates.len() * size_of::<State>())?;
                memory.row(&key)?;
                self.by_key.insert(bytes, self.groups.len());
                let states = self.states();
                self.groups.push((key, states));
                self.groups.len() - 1
            }
        };
        for ((s, a), args) in self.groups[at].1.iter_mut().zip(self.aggregates).zip(args) {
            s.add(a, args, env, memory)?;
        }
        Ok(())
    }

    /// Rows of the keys, then the aggregates.
    pub fn finish(self, env: &mut Env) -> Result<Vec<Row>> {
        self.groups.into_iter().map(|(mut row, states)| {
            for (s, a) in states.into_iter().zip(self.aggregates) {
                row.push(s.finish(a, env)?);
            }
            Ok(row)
        }).collect()
    }
}

struct State {
    /// DISTINCT: what came already.
    seen: Option<HashSet<Vec<u8>>>,
    so_far: SoFar,
}

enum SoFar {
    /// The group's first value.
    First(Option<Value>),
    Count(u64),
    /// SUM and AVG of exact numbers, and of others.
    Exact(Option<Decimal>, u64),
    Real(f64, u64),
    /// MIN and MAX.
    Best(Value),
    Bits(u64),
    /// Welford's: count, mean, sum of squared differences.
    Spread(u64, f64, f64),
    /// GROUP_CONCAT's and the JSON ones' rows.
    Rows(Vec<Row>),
}

impl State {
    fn new(a: &Aggregate) -> State {
        let so_far = match a.func {
            None => SoFar::First(None),
            Some(F::Count) => SoFar::Count(0),
            Some(F::Sum | F::Avg) if a.ty.kind == Kind::Decimal => SoFar::Exact(None, 0),
            Some(F::Sum | F::Avg) => SoFar::Real(0.0, 0),
            Some(F::Min | F::Max) => SoFar::Best(Value::Null),
            Some(F::BitAnd) => SoFar::Bits(u64::MAX),
            Some(F::BitOr | F::BitXor) => SoFar::Bits(0),
            Some(F::StddevPop | F::StddevSamp | F::VarPop | F::VarSamp) => SoFar::Spread(0, 0.0, 0.0),
            Some(F::GroupConcat | F::JsonArrayAgg | F::JsonObjectAgg) => SoFar::Rows(vec![]),
        };
        State { seen: a.distinct.then(HashSet::new), so_far }
    }

    fn add(&mut self, a: &Aggregate, args: Row, env: &mut Env, memory: &mut Memory) -> Result<()> {
        let given = &args[..a.args.len()];
        if let SoFar::First(v) = &mut self.so_far {
            v.get_or_insert_with(|| given[0].clone());
            return Ok(());
        }
        // NULLs don't count, but in the JSON ones.
        let json = matches!(a.func, Some(F::JsonArrayAgg | F::JsonObjectAgg));
        if !json && given.iter().any(Value::is_null) {
            return Ok(());
        }
        if let Some(seen) = &mut self.seen {
            let mut key = Vec::new();
            for (v, e) in given.iter().zip(&a.args) {
                one_key(v, &e.ty, &mut key)?;
            }
            if seen.contains(&key) {
                return Ok(());
            }
            memory.take(key.len() + 48)?;
            seen.insert(key);
        }
        let ty = a.args.first().map(|e| &e.ty);
        match &mut self.so_far {
            SoFar::First(_) => {}
            SoFar::Count(n) => *n += 1,
            SoFar::Exact(sum, n) => {
                let v = cast::to_decimal(&given[0], ty.unwrap(), env)?;
                *sum = Some(match sum {
                    Some(s) => s.add(&v).map_err(|_| too_large())?,
                    None => v,
                });
                *n += 1;
            }
            SoFar::Real(sum, n) => {
                *sum += cast::to_f64(&given[0], ty.unwrap(), env)?;
                *n += 1;
            }
            SoFar::Best(best) => {
                let better = if a.func == Some(F::Min) { Ordering::Less } else { Ordering::Greater };
                if best.is_null() || order(&given[0], best, ty.unwrap()) == better {
                    *best = given[0].clone();
                }
            }
            SoFar::Bits(b) => {
                let v = cast::to_i128(&given[0], ty.unwrap(), env)? as u64;
                match a.func {
                    Some(F::BitAnd) => *b &= v,
                    Some(F::BitOr) => *b |= v,
                    _ => *b ^= v,
                }
            }
            SoFar::Spread(n, mean, squares) => {
                let v = cast::to_f64(&given[0], ty.unwrap(), env)?;
                *n += 1;
                let d = v - *mean;
                *mean += d / *n as f64;
                *squares += d * (v - *mean);
            }
            SoFar::Rows(rows) => {
                memory.row(&args)?;
                rows.push(args);
            }
        }
        Ok(())
    }

    fn finish(self, a: &Aggregate, env: &mut Env) -> Result<Value> {
        Ok(match self.so_far {
            SoFar::First(v) => v.unwrap_or(Value::Null),
            SoFar::Count(n) => Value::Int(n as i64),
            SoFar::Exact(None, _) | SoFar::Real(_, 0) => Value::Null,
            SoFar::Exact(Some(sum), n) => {
                let v = match a.func {
                    Some(F::Avg) => sum.div(&Decimal::from_i128(n as i128, 0), a.ty.scale).ok_or_else(too_large)?.map_err(|_| too_large())?,
                    _ => sum,
                };
                Value::Decimal(v.round(a.ty.scale).map_err(|_| too_large())?)
            }
            SoFar::Real(sum, n) if a.func == Some(F::Avg) => Value::Real(sum / n as f64),
            SoFar::Real(sum, _) => Value::Real(sum),
            SoFar::Best(v) => v,
            SoFar::Bits(b) => Value::UInt(b),
            SoFar::Spread(n, _, squares) => {
                let sample = matches!(a.func, Some(F::StddevSamp | F::VarSamp));
                let of = if sample { n.saturating_sub(1) } else { n };
                if of == 0 {
                    return Ok(Value::Null);
                }
                let variance = squares / of as f64;
                Value::Real(if matches!(a.func, Some(F::StddevPop | F::StddevSamp)) { variance.sqrt() } else { variance })
            }
            SoFar::Rows(rows) if rows.is_empty() => Value::Null,
            SoFar::Rows(mut rows) => {
                let from = a.args.len();
                rows.sort_by(|x, y| {
                    let each = a.order.iter().enumerate().map(|(n, o)| {
                        let c = order(&x[from + n], &y[from + n], &o.expr.ty);
                        if o.desc { c.reverse() } else { c }
                    });
                    each.into_iter().find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
                });
                match a.func {
                    Some(F::GroupConcat) => concat(a, &rows, env)?,
                    Some(F::JsonArrayAgg) => {
                        let items = rows.iter().map(|r| json(&r[0], &a.args[0].ty, env)).collect::<Result<_>>()?;
                        Value::Json(Arc::new(Json::Array(items)))
                    }
                    _ => return Err(Error::unsupported("JSON_OBJECTAGG")),
                }
            }
        })
    }
}

fn json(v: &Value, ty: &Type, env: &mut Env) -> Result<Json> {
    if v.is_null() { Ok(Json::Null) } else { cast::to_json_scalar(v, ty, env).map(Arc::unwrap_or_clone) }
}

/// GROUP_CONCAT, cut (with a warning) at `group_concat_max_len` bytes and never inside a character.
fn concat(a: &Aggregate, rows: &[Row], env: &mut Env) -> Result<Value> {
    let c = a.ty.collation;
    let mut out = Vec::new();
    for (n, r) in rows.iter().enumerate() {
        if n > 0 {
            out.extend_from_slice(&a.separator);
        }
        for (v, e) in r.iter().zip(&a.args) {
            out.extend_from_slice(&cast::to_collation(v, &e.ty, c, env)?);
        }
        if out.len() > env.group_concat_max_len {
            let mut end = 0;
            while end < out.len() {
                let step = c.charset().step(&out[end..]).max(1);
                if end + step > env.group_concat_max_len {
                    break;
                }
                end += step;
            }
            out.truncate(end);
            env.warn(1260, format!("Row {} was cut by GROUP_CONCAT()", n + 1));
            break;
        }
    }
    Ok(Value::bytes(out))
}

fn too_large() -> Error {
    Error::new(1690, "DECIMAL value is out of range in 'sum'")
}
