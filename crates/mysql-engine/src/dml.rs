//! INSERT, REPLACE, UPDATE and DELETE.
//!
//! The rows a statement changes are found first and changed after: it never meets its own changes.
//! An error leaves the statement's savepoint to the session, which undoes all of it.

use crate::walk::deep;
use crate::bind::change::{Changing, Given, Insert, Source, Target};
use crate::catalog::{DefaultValue, IndexKind, Table};
use crate::error::from_store;
use crate::exec::work::Charge;
use crate::exec::{Cx, Expressions, Reader};
use crate::bind::rules::Rules;
use crate::family::{Family, Member, has_parents, name_of, tell_children};
use crate::rows::Rows;
use bytes::Bytes;
use std::collections::BTreeMap;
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
pub struct Writer<'a> {
    pub rows: &'a Rows,
    pub tx: &'a kv_store::Tx,
}

/// A key that is there already: which index, and the clustered key of its row.
pub struct Duplicate {
    index: usize,
    key: Vec<u8>,
}

impl Writer<'_> {
    /// The whole row, in every index. On a duplicate, entries written before it stay: the caller
    /// goes back to its savepoint.
    pub async fn insert(&self, row: &[Value], key: Vec<u8>, mode: LockMode) -> Result<Result<(), Duplicate>> {
        let lock = |gap| DuplicateLock { mode, gap };
        let first = &self.rows.indexes[0];
        match self.tx.insert(&first.span, key.clone().into(), self.rows.encode(row), lock(false)).await.map_err(from_store)? {
            Inserted::Yes => {}
            Inserted::Duplicate(_) => return Ok(Err(Duplicate { index: 0, key })),
        }
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                self.change_words(n, BTreeMap::new(), crate::fulltext::entries(self.rows, n, row, &key)?).await?;
                continue;
            }
            if let Err(d) = self.insert_entry(n, row, &key, lock(true)).await? {
                return Ok(Err(d));
            }
        }
        Ok(Ok(()))
    }

    fn is_fulltext(&self, index: usize) -> bool {
        self.rows.table.indexes[index].kind == IndexKind::FullText
    }

    /// The words of a row in a FULLTEXT index. Its own lock is all they need: no other row has them.
    async fn change_words(&self, index: usize, before: BTreeMap<Vec<u8>, Vec<u8>>, after: BTreeMap<Vec<u8>, Vec<u8>>) -> Result<()> {
        debug_assert!(self.is_fulltext(index));
        for k in before.keys().filter(|k| !after.contains_key(*k)) {
            self.tx.load(k.clone().into(), None).await.map_err(from_store)?;
        }
        for (k, v) in after.into_iter().filter(|(k, v)| before.get(k) != Some(v)) {
            self.tx.load(k.into(), Some(v.into())).await.map_err(from_store)?;
        }
        Ok(())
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

    pub async fn delete(&self, row: &[Value], key: &[u8]) -> Result<()> {
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                self.change_words(n, crate::fulltext::entries(self.rows, n, row, key)?, BTreeMap::new()).await?;
                continue;
            }
            let (k, _) = self.rows.entry(n, row, key)?;
            self.tx.delete(k.into()).await.map_err(from_store)?;
        }
        self.tx.delete(Bytes::copy_from_slice(key)).await.map_err(from_store)
    }

    /// `old` becomes `new`. `key` is the old row's.
    pub async fn update(&self, old: &[Value], new: &[Value], key: &[u8]) -> Result<Result<(), Duplicate>> {
        let hidden = self.rows.table.clustered().kind == IndexKind::Hidden;
        let new_key = if hidden { key.to_vec() } else { self.rows.key(new, None)? };
        if new_key != key {
            self.delete(old, key).await?;
            return self.insert(new, new_key, LockMode::Shared).await;
        }
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                if self.rows.indexes[n].parts.iter().any(|(at, _)| old[*at] != new[*at]) {
                    self.change_words(n, crate::fulltext::entries(self.rows, n, old, key)?, crate::fulltext::entries(self.rows, n, new, key)?).await?;
                }
                continue;
            }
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
    pub fn duplicate(&self, d: &Duplicate, row: &[Value], env: &Env) -> Error {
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
                Some(DefaultValue::Text { .. }) => Ok(text_default(c, ty, env)?),
                // The row's rules give these, from the row.
                Some(DefaultValue::Expr(_)) => Ok(Value::Null),
                _ if c.generated.is_some() => Ok(Value::Null),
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

/// `DEFAULT 'text'` as the column has it. `b'101'` is kept as it is written.
pub fn text_default(c: &crate::catalog::Column, ty: &Type, env: &mut Env) -> Result<Value> {
    let Some(DefaultValue::Text { text, literal }) = &c.default else { return Ok(Value::Null) };
    if *literal {
        let bits = text.trim_start_matches("b'").trim_end_matches('\'');
        return u64::from_str_radix(bits, 2).map(Value::UInt).map_err(|_| Error::new(1067, format!("Invalid default value for '{}'", c.name)));
    }
    let from = Type::varchar(text.chars().count() as u32, Collation::DEFAULT);
    cast::store(&Value::str(text), &from, ty, &c.name, env)
}

/// `CURRENT_TIMESTAMP` as a column of the type has it.
pub fn now(ty: &Type, env: &Env) -> Result<Value> {
    // NOW() has the digits asked for, the rest cut.
    let step = 10i64.pow(6 - ty.scale.min(6) as u32);
    let utc = env.now_utc.div_euclid(step) * step;
    Ok(match ty.kind {
        Kind::Timestamp => Value::Timestamp(utc),
        _ => Value::DateTime(env.zone.to_local(utc)),
    })
}

/// What a NOT NULL column without a default has in a lax mode.
pub fn zero(ty: &Type) -> Value {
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

pub async fn insert(cx: &mut Cx<'_>, i: &Insert, family: &Family, me: &Member, counter: Option<Counter>, hidden: Option<Counter>, mode: OnDuplicate, numbering: Numbering) -> Result<Changed> {
    let table = i.table.clone();
    let tx = cx.tx;
    tx.lock_table(table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
    let w = Writer { rows: &me.rows, tx };
    let types = &me.rows.types;
    let defaults = Defaults::new(&table, types, cx.env)?;
    let mut expressions = Expressions::new(i.subqueries.clone());
    let mut out = Changed::default();
    let auto = table.columns.iter().position(|c| c.auto_increment);
    let single = mode != OnDuplicate::Ignore && matches!(&i.source, Source::Values(rows) if rows.len() == 1);
    // The first number the statement made, whether its row stayed or not.
    let mut first_made = None;

    // SELECT's rows are read whole before the first is written: the table may be its own source.
    let (mut queried, from_types): (Option<Reader>, Vec<Type>) = match &i.source {
        Source::Query(q) => (Some(Reader::new(cx.all(q).await?)), q.columns.iter().map(|c| c.ty.clone()).collect()),
        Source::Values(_) => (None, vec![]),
    };
    for n in 0.. {
        let mut answer = match (&mut queried, &i.source) {
            (Some(rows), _) => match rows.next().await? {
                Some(row) => row,
                None => break,
            },
            (None, Source::Values(rows)) if n < rows.len() => vec![],
            _ => break,
        };
        cx.killer.check()?;
        cx.env.row = n as u64 + 1;
        let beside = answer.split_off(answer.len().min(i.columns.len()));
        let mut row: Row = vec![Value::Null; table.columns.len()];
        let mut given = vec![false; table.columns.len()];
        let mut explicit_null = vec![false; table.columns.len()];
        // What the statement gives the row, with its types.
        let mut values: Vec<(usize, Value, &Type)> = Vec::with_capacity(i.columns.len());
        match &i.source {
            Source::Query(_) => {
                values.extend(i.columns.iter().zip(answer).zip(&from_types).map(|((at, v), from)| (*at, v, from)));
            }
            Source::Values(rows) if i.reads_row => {
                let mut so_far: Row = defaults.values.iter().zip(types).map(|(v, ty)| v.clone().unwrap_or_else(|_| zero(ty))).collect();
                for (at, g) in i.columns.iter().zip(&rows[n]) {
                    if let Given::Value(e) = g {
                        let v = expressions.value(cx, e, &so_far).await?;
                        so_far[*at] = cast::store(&v, &e.ty, &types[*at], &table.columns[*at].name, cx.env)?;
                        values.push((*at, so_far[*at].clone(), &types[*at]));
                    }
                }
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
            if c.generated.is_some() {
                if given[at] {
                    return Err(not_yours(&table, c));
                }
                continue;
            }
            if Some(at) == auto || !given[at] && matches!(c.default, Some(DefaultValue::Expr(_))) {
                continue;
            }
            if !given[at] {
                row[at] = defaults.of(at, &types[at], cx.env)?;
            } else if explicit_null[at] {
                row[at] = not_null(Value::Null, c, &types[at], single, cx.env)?;
            }
        }
        let mut id = Id::None;
        if let (Some(at), Some(counter)) = (auto, &counter) {
            (row[at], id) = number(&row[at], &types[at], counter, numbering)?;
        }
        if let Id::Made(n) = id {
            first_made.get_or_insert(n);
        }

        for (at, e) in &me.rules.defaults {
            if !given[*at] {
                let v = expressions.value(cx, e, &row).await?;
                row[*at] = cast::store(&v, &e.ty, &types[*at], &table.columns[*at].name, cx.env)?;
            }
        }
        if let Err(e) = derive(cx, &me.rows, &me.rules, &mut row).await {
            // IGNORE leaves a row out that its CHECK refuses.
            if mode == OnDuplicate::Ignore && e.code == 3819 {
                cx.env.warn(e.code, e.message);
                continue;
            }
            return Err(e);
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
            let Err(d) = deep(w.insert(&row, key, lock)).await? else {
                if let Err(e) = has_parents(family, me, &row, None, cx).await {
                    if mode == OnDuplicate::Ignore && e.code == 1452 {
                        tx.rollback_to(here).map_err(from_store)?;
                        cx.env.warn(e.code, e.message);
                        break;
                    }
                    return Err(e);
                }
                // Only of a row that is there now is a client told.
                match id {
                    Id::Made(_) => out.made_id = first_made,
                    Id::Given(n) => out.given_id = Some(n),
                    Id::None => {}
                }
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
            if mode == OnDuplicate::Replace && old == row {
                // The same row again: nothing is to be done, and it isn't called a duplicate.
                out.duplicates -= 1;
                out.affected += 1;
                break;
            }
            if mode == OnDuplicate::Replace {
                w.delete(&old, &d.key).await?;
                tell_children(family, me, &old, None, 0, cx).await?;
                out.affected += 1;
                continue;
            }
            // ON DUPLICATE KEY UPDATE: the row there is, and beside it the one that would have been.
            let mut both = old.clone();
            both.extend(row.iter().cloned());
            both.extend(beside);
            for (at, given) in &i.on_duplicate {
                both[*at] = assigned(cx, &mut expressions, *at, given, &both, me, &defaults).await?;
            }
            both.truncate(old.len());
            let set: Vec<usize> = i.on_duplicate.iter().map(|(at, _)| *at).collect();
            touch(&table, types, &set, &old, &mut both, cx.env)?;
            derive(cx, &me.rows, &me.rules, &mut both).await?;
            if both != old {
                // The client is told of the row there was.
                out.given_id = auto.and_then(|at| match both[at] {
                    Value::Int(n) => u64::try_from(n).ok(),
                    Value::UInt(n) => Some(n),
                    _ => None,
                });
                if let Err(d) = w.update(&old, &both, &d.key).await? {
                    return Err(w.duplicate(&d, &both, cx.env));
                }
                has_parents(family, me, &both, Some(&old), cx).await?;
                tell_children(family, me, &old, Some(&both), 0, cx).await?;
                out.affected += 2;
                out.changed += 1;
            } else {
                out.duplicates -= 1;
            }
            break;
        }
    }
    Ok(out)
}

/// How AUTO_INCREMENT columns are numbered: `auto_increment_increment`, `_offset`, and whether 0 is a
/// value (`NO_AUTO_VALUE_ON_ZERO`) or asks for the next one, as NULL does.
#[derive(Clone, Copy)]
pub struct Numbering {
    pub increment: u64,
    pub offset: u64,
    pub zero_is_value: bool,
}

/// Where a row's AUTO_INCREMENT value comes from.
#[derive(Clone, Copy, PartialEq)]
enum Id {
    None,
    Made(u64),
    Given(u64),
}

fn number(v: &Value, ty: &Type, counter: &Counter, by: Numbering) -> Result<(Value, Id)> {
    let max = if ty.is_real() { 1 << 53 } else { ty.int_range().1 };
    let of = |n: u64| match () {
        _ if ty.is_real() => Value::Real(n as f64),
        _ if ty.unsigned => Value::UInt(n),
        _ => Value::Int(n as i64),
    };
    let given = match v {
        Value::Null => None,
        Value::Int(0) | Value::UInt(0) if !by.zero_is_value => None,
        Value::Int(n) if *n <= 0 => return Ok((v.clone(), Id::None)),
        Value::Int(n) => Some(*n as u64),
        Value::UInt(n) => Some(*n),
        Value::Real(r) => Some(*r as u64),
        _ => None,
    };
    if let Some(n) = given {
        counter.at_least(n);
        return Ok((of(n), Id::Given(n)));
    }
    // After its type's last number a column is given that again, which is a duplicate.
    let n = match counter.take(1, by.increment, by.offset, max) {
        Some(n) => n,
        None if max < u64::MAX => max,
        None => return Err(Error::new(1467, "Failed to read auto-increment value from storage engine")),
    };
    Ok((of(n), Id::Made(n)))
}

/// `DEFAULT (expr)` of the columns a copied row has no source for.
pub async fn fill_defaults(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, sources: &[Option<usize>], row: &mut Row) -> Result<()> {
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (at, e) in rules.defaults.iter().filter(|(at, _)| sources[*at].is_none()) {
        let v = expressions.value(cx, e, row).await?;
        row[*at] = cast::store(&v, &e.ty, &rows.types[*at], &rows.table.columns[*at].name, cx.env)?;
    }
    Ok(())
}

/// A copied row's AUTO_INCREMENT value: its own, or the next.
pub fn next_number(v: &Value, ty: &Type, counter: &Counter) -> Result<Value> {
    number(v, ty, counter, Numbering { increment: 1, offset: 1, zero_is_value: true }).map(|(v, _)| v)
}

/// The generated columns of a row that is about to be written, and then its CHECKs.
pub async fn derive(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, row: &mut Row) -> Result<()> {
    if rules.is_empty() {
        return Ok(());
    }
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (at, e) in &rules.generated {
        let c = &rows.table.columns[*at];
        let v = expressions.value(cx, e, row).await?;
        let v = cast::store(&v, &e.ty, &rows.types[*at], &c.name, cx.env)?;
        row[*at] = not_null(v, c, &rows.types[*at], true, cx.env)?;
    }
    for (name, e) in &rules.checks {
        let v = expressions.value(cx, e, row).await?;
        // NULL isn't false.
        if cast::to_bool(&v, &e.ty, cx.env)? == Some(false) {
            return Err(Error::new(3819, format!("Check constraint '{name}' is violated.")));
        }
    }
    Ok(())
}

/// A row becomes another in every index, and its family agrees.
async fn change_row(cx: &mut Cx<'_>, family: &Family, me: &Member, old: &[Value], new: &mut Row, key: &[u8]) -> Result<()> {
    derive(cx, &me.rows, &me.rules, new).await?;
    let w = Writer { rows: &me.rows, tx: cx.tx };
    if let Err(d) = w.update(old, new, key).await? {
        return Err(w.duplicate(&d, new, cx.env));
    }
    has_parents(family, me, new, Some(old), cx).await?;
    tell_children(family, me, old, Some(new), 0, cx).await
}

fn not_yours(t: &Table, c: &crate::catalog::Column) -> Error {
    Error::new(3105, format!("The value specified for generated column '{}' in table '{}' is not allowed.", c.name, t.name))
}

/// What an assignment gives a column. The caller puts it in `row`, where the next one sees it.
async fn assigned(cx: &mut Cx<'_>, expressions: &mut Expressions, at: usize, given: &Given, row: &[Value], me: &Member, defaults: &Defaults) -> Result<Value> {
    let (c, ty) = (&me.rows.table.columns[at], &me.rows.types[at]);
    match given {
        Given::Default => defaults.of(at, ty, cx.env),
        Given::Value(_) if c.generated.is_some() => Err(not_yours(&me.rows.table, c)),
        Given::Value(e) => {
            let v = expressions.value(cx, e, row).await?;
            let v = cast::store(&v, &e.ty, ty, &c.name, cx.env)?;
            not_null(v, c, ty, false, cx.env)
        }
    }
}

/// `ON UPDATE CURRENT_TIMESTAMP`, when the row changes and nobody gave the column a value.
fn touch(t: &Table, types: &[Type], set: &[usize], old: &[Value], new: &mut [Value], env: &Env) -> Result<()> {
    if old == new {
        return Ok(());
    }
    for (at, c) in t.columns.iter().enumerate() {
        if c.on_update_now.is_some() && !set.contains(&at) {
            new[at] = now(&types[at], env)?;
        }
    }
    Ok(())
}

/// A table a statement changes, and the rows of it that it met: a join meets one several times, and
/// it is changed once.
struct Side<'a> {
    at: &'a Changing,
    me: &'a Member,
    seen: std::collections::HashSet<Bytes>,
    charge: Charge,
}

async fn sides<'a>(cx: &mut Cx<'_>, t: &'a Target, family: &'a Family) -> Result<Vec<Side<'a>>> {
    let mut out = Vec::with_capacity(t.tables.len());
    for at in &t.tables {
        cx.tx.lock_table(at.table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
        out.push(Side { at, me: &family.members[&name_of(&at.table)], seen: Default::default(), charge: cx.charge() });
    }
    Ok(out)
}

impl Side<'_> {
    /// Its row in a row of the join, the first time it's there.
    fn row(&mut self, joined: &[Value], several: bool) -> Result<Option<(Row, Bytes)>> {
        let Value::Bytes(key) = &joined[self.at.key_slot] else { return Ok(None) };
        // One table alone gives each row once.
        if several {
            if self.seen.contains(key) {
                return Ok(None);
            }
            self.charge.add(key.len() + 48)?;
            self.seen.insert(key.clone());
        }
        let first = self.at.first_slot;
        Ok(Some((joined[first..first + self.at.table.columns.len()].to_vec(), key.clone())))
    }
}

pub async fn update(cx: &mut Cx<'_>, t: &Target, family: &Family, ignore: bool) -> Result<Changed> {
    let tx = cx.tx;
    let several = t.query.width > t.tables[0].table.columns.len() + 1;
    let mut sides = sides(cx, t, family).await?;
    let mut defaults = Vec::with_capacity(sides.len());
    for s in &sides {
        defaults.push(Defaults::new(&s.at.table, &s.me.rows.types, cx.env)?);
    }
    let mut expressions = Expressions::new(t.query.subqueries.clone());
    let mut out = Changed::default();
    let mut rows = Reader::new(cx.all(&t.query).await?);
    while let Some(mut joined) = rows.next().await? {
        cx.killer.check()?;
        for (n, s) in sides.iter_mut().enumerate() {
            let Some((old, key)) = s.row(&joined, several)? else { continue };
            out.found += 1;
            cx.env.row = out.found;
            let first = s.at.first_slot;
            let mut set = Vec::new();
            for (_, at, given) in t.set.iter().filter(|(side, _, _)| *side == n) {
                // In the joined row: what is assigned next sees it.
                joined[first + at] = assigned(cx, &mut expressions, *at, given, &joined, s.me, &defaults[n]).await?;
                set.push(*at);
            }
            let mut new = joined[first..first + old.len()].to_vec();
            touch(&s.at.table, &s.me.rows.types, &set, &old, &mut new, cx.env)?;
            if new == old {
                continue;
            }
            let here = tx.savepoint();
            if let Err(e) = change_row(cx, family, s.me, &old, &mut new, &key).await {
                if !ignore || !matches!(e.code, 1062 | 1451 | 1452 | 3819) {
                    return Err(e);
                }
                tx.rollback_to(here).map_err(from_store)?;
                cx.env.warn(e.code, e.message);
                continue;
            }
            out.changed += 1;
        }
    }
    out.affected = out.changed;
    Ok(out)
}

pub async fn delete(cx: &mut Cx<'_>, t: &Target, family: &Family, ignore: bool) -> Result<Changed> {
    let tx = cx.tx;
    let several = t.query.width > t.tables[0].table.columns.len() + 1;
    let mut sides = sides(cx, t, family).await?;
    let mut out = Changed::default();
    let mut rows = Reader::new(cx.all(&t.query).await?);
    while let Some(joined) = rows.next().await? {
        cx.killer.check()?;
        for s in &mut sides {
            let Some((old, key)) = s.row(&joined, several)? else { continue };
            let w = Writer { rows: &s.me.rows, tx };
            let here = tx.savepoint();
            // A cascade from another row of the statement may have taken it already.
            if t.tables.len() > 1 || !s.me.children.is_empty() {
                let there = tx.get_locked(&s.me.rows.indexes[0].span, &key, LockMode::Exclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
                if there.is_none() {
                    continue;
                }
            }
            w.delete(&old, &key).await?;
            if let Err(e) = tell_children(family, s.me, &old, None, 0, cx).await {
                if !ignore || e.code != 1451 {
                    return Err(e);
                }
                tx.rollback_to(here).map_err(from_store)?;
                cx.env.warn(e.code, e.message);
                continue;
            }
            out.found += 1;
        }
    }
    (out.changed, out.affected) = (out.found, out.found);
    Ok(out)
}
