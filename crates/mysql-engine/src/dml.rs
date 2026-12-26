//! INSERT, REPLACE, UPDATE and DELETE.
//!
//! The rows a statement changes are found first and changed after: it never meets its own changes.
//! An error leaves the statement's savepoint to the session, which undoes all of it.

use crate::bind::change::{Given, Insert, Source, Target};
use crate::catalog::{DefaultValue, IndexKind, Table};
use crate::error::from_store;
use crate::exec::{Cx, Expressions};
use crate::rows::Rows;
use bytes::Bytes;
use kv_store::{Counter, DuplicateLock, Inserted, LockMode, TableLock};
use mysql_types::{Collation, Env, Error, Kind, Result, Row, Type, Value, cast, value};

/// How a statement went.
#[derive(Default)]
pub struct Changed {
    /// Rows the statement met.
    pub found: u64,
    /// Rows that are other than before.
    pub changed: u64,
    /// What a client is told: REPLACE counts the rows it deleted, ON DUPLICATE KEY UPDATE an update as 2.
    pub affected: u64,
    pub duplicates: u64,
    /// The first value AUTO_INCREMENT made: `LAST_INSERT_ID()` from now on.
    pub made_id: Option<u64>,
    /// The last value written into that column by hand: the client is told that one then.
    pub given_id: Option<u64>,
}

/// What an INSERT does with a row whose key is there.
#[derive(Clone, Copy, PartialEq)]
pub enum OnDuplicate {
    Fail,
    Ignore,
    Replace,
    Update,
}

/// A table being written.
struct Writer<'a> {
    rows: Rows,
    tx: &'a kv_store::Tx,
}

/// A key that is there already: which index, and the clustered key of its row.
struct Duplicate {
    index: usize,
    key: Vec<u8>,
}

impl Writer<'_> {
    /// The whole row, in every index. On a duplicate, entries written before it stay: the caller
    /// goes back to its savepoint.
    async fn insert(&self, row: &[Value], key: Vec<u8>, mode: LockMode) -> Result<Result<(), Duplicate>> {
        let lock = |gap| DuplicateLock { mode, gap };
        let first = &self.rows.indexes[0];
        match self.tx.insert(&first.span, key.clone().into(), self.rows.encode(row), lock(false)).await.map_err(from_store)? {
            Inserted::Yes => {}
            Inserted::Duplicate(_) => return Ok(Err(Duplicate { index: 0, key })),
        }
        for n in 1..self.rows.indexes.len() {
            if let Err(d) = self.insert_entry(n, row, &key, lock(true)).await? {
                return Ok(Err(d));
            }
        }
        Ok(Ok(()))
    }

    async fn insert_entry(&self, index: usize, row: &[Value], key: &[u8], lock: DuplicateLock) -> Result<Result<(), Duplicate>> {
        let (k, v) = self.rows.entry(index, row, key)?;
        let entry: Bytes = k.into();
        match self.tx.insert(&self.rows.indexes[index].span, entry.clone(), v.into(), lock).await.map_err(from_store)? {
            Inserted::Yes => Ok(Ok(())),
            Inserted::Duplicate(there) => Ok(Err(Duplicate { index, key: self.rows.key_of_entry(&entry, &there)? })),
        }
    }

    /// The newest row of a clustered key that is there, locked.
    async fn read(&self, key: &[u8]) -> Result<Row> {
        let found = self.tx.get_locked(&self.rows.indexes[0].span, key, LockMode::Exclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
        let stored = found.ok_or_else(|| Error::new(1712, format!("Table {} is corrupted: an index entry has no row", self.rows.table.name)))?;
        let mut row: Row = vec![Value::Null; self.rows.types.len()];
        let all: Vec<usize> = (0..row.len()).collect();
        self.rows.decode(&stored, &all, &mut row)?;
        Ok(row)
    }

    async fn delete(&self, row: &[Value], key: &[u8]) -> Result<()> {
        for n in 1..self.rows.indexes.len() {
            let (k, _) = self.rows.entry(n, row, key)?;
            self.tx.delete(k.into()).await.map_err(from_store)?;
        }
        self.tx.delete(Bytes::copy_from_slice(key)).await.map_err(from_store)
    }

    /// `old` becomes `new`. `key` is the old row's.
    async fn update(&self, old: &[Value], new: &[Value], key: &[u8]) -> Result<Result<(), Duplicate>> {
        let hidden = self.rows.table.clustered().kind == IndexKind::Hidden;
        let new_key = if hidden { key.to_vec() } else { self.rows.key(new, None)? };
        if new_key != key {
            self.delete(old, key).await?;
            return self.insert(new, new_key, LockMode::Shared).await;
        }
        for n in 1..self.rows.indexes.len() {
            let (before, after) = (self.rows.entry(n, old, key)?, self.rows.entry(n, new, key)?);
            if before == after {
                continue;
            }
            if before.0 == after.0 {
                self.tx.update(after.0.into(), after.1.into()).await.map_err(from_store)?;
                continue;
            }
            self.tx.delete(before.0.into()).await.map_err(from_store)?;
            if let Err(d) = self.insert_entry(n, new, key, DuplicateLock { mode: LockMode::Shared, gap: true }).await? {
                return Ok(Err(d));
            }
        }
        self.tx.update(Bytes::copy_from_slice(key), self.rows.encode(new)).await.map_err(from_store)?;
        Ok(Ok(()))
    }

    /// 1062, with the key's values as the server writes them.
    fn duplicate(&self, d: &Duplicate, row: &[Value], env: &Env) -> Error {
        let parts = &self.rows.indexes[d.index].parts;
        let text = |v: &Value, ty: &Type| value::text(v, ty, &env.zone).map_or("NULL".into(), |b| ty.charset().decode_lossy(&b).to_string());
        let shown: Vec<String> = parts.iter().map(|(at, p)| text(&row[*at], &p.ty)).collect();
        let t = &self.rows.table;
        Error::new(1062, format!("Duplicate entry '{}' for key '{}.{}'", shown.join("-"), t.name, t.indexes[d.index].name))
    }
}

/// What the columns without a value get.
struct Defaults {
    values: Vec<Result<Value>>,
}

impl Defaults {
    fn new(t: &Table, types: &[Type], env: &mut Env) -> Result<Defaults> {
        let values = t.columns.iter().zip(types).map(|(c, ty)| {
            Ok(match &c.default {
                _ if c.auto_increment => Ok(Value::Null),
                Some(DefaultValue::Null) => Ok(Value::Null),
                Some(DefaultValue::Now(_)) => Ok(now(ty, env)?),
                Some(DefaultValue::Text { text, .. }) => {
                    let from = Type::varchar(text.chars().count() as u32, Collation::DEFAULT);
                    Ok(cast::store(&Value::str(text), &from, ty, &c.name, env)?)
                }
                Some(DefaultValue::Expr(_)) => return Err(Error::unsupported("DEFAULT (expression)")),
                None if c.nullable => Ok(Value::Null),
                None => Err(Error::new(1364, format!("Field '{}' doesn't have a default value", c.name))),
            })
        }).collect::<Result<_>>()?;
        Ok(Defaults { values })
    }

    /// The default, or in a lax mode the type's zero with a warning.
    fn of(&self, at: usize, ty: &Type, env: &mut Env) -> Result<Value> {
        match &self.values[at] {
            Ok(v) => Ok(v.clone()),
            Err(e) => {
                env.strict(e.code, e.message.clone())?;
                Ok(zero(ty))
            }
        }
    }
}

/// `CURRENT_TIMESTAMP` as a column of the type has it.
fn now(ty: &Type, env: &Env) -> Result<Value> {
    // NOW() has the digits asked for, the rest cut.
    let step = 10i64.pow(6 - ty.scale.min(6) as u32);
    let utc = env.now_utc.div_euclid(step) * step;
    Ok(match ty.kind {
        Kind::Timestamp => Value::Timestamp(utc),
        _ => Value::DateTime(env.zone.to_local(utc)),
    })
}

/// What a NOT NULL column without a default has in a lax mode.
fn zero(ty: &Type) -> Value {
    use mysql_types::{DateTime, Decimal, Time};
    match ty.kind {
        Kind::Float | Kind::Double => Value::Real(0.0),
        Kind::Decimal => Value::Decimal(Decimal::from_i128(0, 0).round(ty.scale).unwrap_or(Decimal::from_i128(0, 0))),
        Kind::Date | Kind::DateTime => Value::DateTime(DateTime::ZERO),
        Kind::Timestamp => Value::Timestamp(0),
        Kind::Time => Value::Time(Time(0)),
        Kind::Enum => Value::UInt(1),
        _ if ty.is_integer() || ty.kind == Kind::Set => if ty.unsigned || ty.kind == Kind::Set { Value::UInt(0) } else { Value::Int(0) },
        _ => Value::bytes(Vec::new()),
    }
}

/// A value for a column that takes no NULL. One row fails; among several a lax mode takes the zero.
fn not_null(v: Value, c: &crate::catalog::Column, ty: &Type, single: bool, env: &mut Env) -> Result<Value> {
    if !v.is_null() || c.nullable {
        return Ok(v);
    }
    let e = Error::new(1048, format!("Column '{}' cannot be null", c.name));
    if single || env.mode.strict && env.writing {
        return Err(e);
    }
    env.warn(e.code, e.message);
    Ok(zero(ty))
}

pub async fn insert(cx: &mut Cx<'_>, i: &Insert, counter: Option<Counter>, hidden: Option<Counter>, mode: OnDuplicate, step: (u64, u64)) -> Result<Changed> {
    let table = i.table.clone();
    let tx = cx.tx;
    tx.lock_table(table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
    let w = Writer { rows: Rows::new(table.clone())?, tx };
    let types = w.rows.types.clone();
    let defaults = Defaults::new(&table, &types, cx.env)?;
    let mut expressions = Expressions::new(i.subqueries.clone());
    let mut out = Changed::default();
    let auto = table.columns.iter().position(|c| c.auto_increment);
    let single = matches!(&i.source, Source::Values(rows) if rows.len() == 1);

    // SELECT's rows are read whole before the first is written: the table may be its own source.
    let (mut queried, from_types): (std::vec::IntoIter<Row>, Vec<Type>) = match &i.source {
        Source::Query(q) => (cx.all(q).await?.into_iter(), q.columns.iter().map(|c| c.ty.clone()).collect()),
        Source::Values(_) => (vec![].into_iter(), vec![]),
    };
    let count = match &i.source {
        Source::Query(_) => queried.len(),
        Source::Values(rows) => rows.len(),
    };
    for n in 0..count {
        cx.killer.check()?;
        cx.env.row = n as u64 + 1;
        let mut row: Row = vec![Value::Null; table.columns.len()];
        let mut given = vec![false; table.columns.len()];
        let mut explicit_null = vec![false; table.columns.len()];
        // What the statement gives the row, with its types.
        let mut values: Vec<(usize, Value, &Type)> = Vec::with_capacity(i.columns.len());
        match &i.source {
            Source::Query(_) => {
                let its = queried.next().expect("as many as counted");
                values.extend(i.columns.iter().zip(its).zip(&from_types).map(|((at, v), from)| (*at, v, from)));
            }
            Source::Values(rows) => {
                for (at, g) in i.columns.iter().zip(&rows[n]) {
                    if let Given::Value(e) = g {
                        values.push((*at, expressions.value(cx, e, &[]).await?, &e.ty));
                    }
                }
            }
        }
        for (at, v, from) in values {
            given[at] = true;
            explicit_null[at] = v.is_null();
            row[at] = cast::store(&v, from, &types[at], &table.columns[at].name, cx.env)?;
        }
        for at in 0..row.len() {
            let c = &table.columns[at];
            if Some(at) == auto {
                continue;
            }
            if !given[at] {
                row[at] = defaults.of(at, &types[at], cx.env)?;
            } else if explicit_null[at] {
                row[at] = not_null(Value::Null, c, &types[at], single, cx.env)?;
            }
        }
        if let (Some(at), Some(counter)) = (auto, &counter) {
            row[at] = number(&row[at], &types[at], counter, step, &mut out)?;
        }

        let hidden_key = match (&hidden, table.clustered().kind) {
            (Some(c), IndexKind::Hidden) => Some(c.take(1, 1, 1, u64::MAX).ok_or_else(|| Error::new(1114, format!("The table '{}' is full", table.name)))?),
            _ => None,
        };
        out.found += 1;
        let lock = if matches!(mode, OnDuplicate::Fail | OnDuplicate::Ignore) { LockMode::Shared } else { LockMode::Exclusive };
        // REPLACE may meet one row for each unique key: it goes round once more for each it removes.
        loop {
            let here = tx.savepoint();
            let key = w.rows.key(&row, hidden_key)?;
            let Err(d) = w.insert(&row, key, lock).await? else {
                out.affected += 1;
                out.changed += 1;
                break;
            };
            if mode == OnDuplicate::Fail {
                return Err(w.duplicate(&d, &row, cx.env));
            }
            tx.rollback_to(here).map_err(from_store)?;
            out.duplicates += 1;
            if mode == OnDuplicate::Ignore {
                let e = w.duplicate(&d, &row, cx.env);
                cx.env.warn(e.code, e.message);
                break;
            }
            let old = w.read(&d.key).await?;
            if mode == OnDuplicate::Replace {
                w.delete(&old, &d.key).await?;
                out.affected += 1;
                continue;
            }
            // ON DUPLICATE KEY UPDATE: the row there is, and beside it the one that would have been.
            let mut both = old.clone();
            both.extend(row.iter().cloned());
            assign(cx, &mut expressions, &i.on_duplicate, &mut both, &w, &defaults).await?;
            both.truncate(old.len());
            touch(&table, &types, &i.on_duplicate, &old, &mut both, cx.env)?;
            if both != old {
                if let Err(d) = w.update(&old, &both, &d.key).await? {
                    return Err(w.duplicate(&d, &both, cx.env));
                }
                out.affected += 2;
                out.changed += 1;
            }
            break;
        }
    }
    Ok(out)
}

/// An AUTO_INCREMENT column's value: NULL and 0 ask for the next one.
fn number(v: &Value, ty: &Type, counter: &Counter, (increment, offset): (u64, u64), out: &mut Changed) -> Result<Value> {
    let max = if ty.is_real() { 1 << 53 } else { ty.int_range().1 };
    let of = |n: u64| match () {
        _ if ty.is_real() => Value::Real(n as f64),
        _ if ty.unsigned => Value::UInt(n),
        _ => Value::Int(n as i64),
    };
    let given = match v {
        Value::Null | Value::Int(0) | Value::UInt(0) => 0,
        Value::Int(n) if *n < 0 => return Ok(v.clone()),
        Value::Int(n) => *n as u64,
        Value::UInt(n) => *n,
        Value::Real(r) => *r as u64,
        _ => 0,
    };
    if given > 0 {
        counter.at_least(given);
        out.given_id = Some(given);
        return Ok(of(given));
    }
    let n = counter.take(1, increment, offset, max).ok_or_else(|| Error::new(1467, "Failed to read auto-increment value from storage engine"))?;
    out.made_id.get_or_insert(n);
    Ok(of(n))
}

/// Assignments from left to right: each sees what those before it made.
async fn assign(cx: &mut Cx<'_>, expressions: &mut Expressions, set: &[(usize, Given)], row: &mut Row, w: &Writer<'_>, defaults: &Defaults) -> Result<()> {
    let table = &w.rows.table;
    for (at, g) in set {
        let (c, ty) = (&table.columns[*at], &w.rows.types[*at]);
        row[*at] = match g {
            Given::Default => defaults.of(*at, ty, cx.env)?,
            Given::Value(e) => {
                let v = expressions.value(cx, e, row).await?;
                let v = cast::store(&v, &e.ty, ty, &c.name, cx.env)?;
                not_null(v, c, ty, false, cx.env)?
            }
        };
    }
    Ok(())
}

/// `ON UPDATE CURRENT_TIMESTAMP`, when the row changes and nobody gave the column a value.
fn touch(t: &Table, types: &[Type], set: &[(usize, Given)], old: &[Value], new: &mut [Value], env: &Env) -> Result<()> {
    if old == new {
        return Ok(());
    }
    for (at, c) in t.columns.iter().enumerate() {
        if c.on_update_now.is_some() && !set.iter().any(|(s, _)| *s == at) {
            new[at] = now(&types[at], env)?;
        }
    }
    Ok(())
}

pub async fn update(cx: &mut Cx<'_>, t: &Target, ignore: bool) -> Result<Changed> {
    let tx = cx.tx;
    tx.lock_table(t.table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
    let w = Writer { rows: Rows::new(t.table.clone())?, tx };
    let defaults = Defaults::new(&t.table, &w.rows.types, cx.env)?;
    let mut expressions = Expressions::new(t.query.subqueries.clone());
    let mut out = Changed::default();
    let rows = cx.all(&t.query).await?;
    for mut old in rows {
        cx.killer.check()?;
        out.found += 1;
        cx.env.row = out.found;
        let Some(Value::Bytes(key)) = old.pop() else { unreachable!("the key is a target's last column") };
        let mut new = old.clone();
        assign(cx, &mut expressions, &t.set, &mut new, &w, &defaults).await?;
        touch(&t.table, &w.rows.types, &t.set, &old, &mut new, cx.env)?;
        if new == old {
            continue;
        }
        let here = tx.savepoint();
        if let Err(d) = w.update(&old, &new, &key).await? {
            let e = w.duplicate(&d, &new, cx.env);
            if !ignore {
                return Err(e);
            }
            tx.rollback_to(here).map_err(from_store)?;
            cx.env.warn(e.code, e.message);
            continue;
        }
        out.changed += 1;
    }
    out.affected = out.changed;
    Ok(out)
}

pub async fn delete(cx: &mut Cx<'_>, t: &Target) -> Result<Changed> {
    let tx = cx.tx;
    tx.lock_table(t.table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
    let w = Writer { rows: Rows::new(t.table.clone())?, tx };
    let mut out = Changed::default();
    for mut old in cx.all(&t.query).await? {
        cx.killer.check()?;
        let Some(Value::Bytes(key)) = old.pop() else { unreachable!("the key is a target's last column") };
        w.delete(&old, &key).await?;
        out.found += 1;
    }
    (out.changed, out.affected) = (out.found, out.found);
    Ok(out)
}
