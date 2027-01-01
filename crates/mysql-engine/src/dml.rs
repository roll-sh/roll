//! INSERT, REPLACE, UPDATE and DELETE.
//!
//! The rows a statement changes are found first and changed after: it never meets its own changes.
//! An error leaves the statement's savepoint to the session, which undoes all of it.

use crate::walk::deep;
use crate::bind::ViewCheck;
use crate::bind::change::{Changing, Given, Insert, Source, Target};
use crate::catalog::{Column, DefaultValue, IndexKind, RowEvent, Table};
use crate::error::from_store;
use crate::api::Killer;
use crate::exec::work::{Budget, Charge};
use crate::exec::{Cx, Expressions, Reader};
use crate::bind::rules::Rules;
use crate::fulltext::Care;
use crate::listed::Among;
use crate::family::{Family, Member, has_parents, refused_before, tell_children};
use crate::rows::{LARGE, Rows};
use bytes::Bytes;
use std::sync::Arc;
use kv_store::{Counter, DuplicateLock, Inserted, LockMode, Pieces, TableLock};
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
    /// Rows that ON DUPLICATE KEY UPDATE left as they were: counted for a client that asks for those found.
    pub left: u64,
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
    Update { ignore: bool },
}

/// A table being written.
pub struct Writer<'a> {
    rows: &'a Rows,
    tx: &'a kv_store::Tx,
    budget: Arc<Budget>,
    killer: &'a Killer,
    /// [`Member::alone`]: its rows need no locks.
    alone: bool,
}

/// A key that is there already: which index, and the clustered key of its row.
pub struct Duplicate {
    index: usize,
    key: Vec<u8>,
}

impl<'a> Writer<'a> {
    pub fn new(rows: &'a Rows, cx: &Cx<'a>) -> Writer<'a> {
        Writer { rows, tx: cx.tx, budget: cx.budget.clone(), killer: cx.killer, alone: false }
    }

    /// An entry with a new key. `once`: another row may have it.
    async fn put(&self, index: usize, key: Bytes, value: Pieces, once: bool, lock: DuplicateLock) -> Result<Inserted> {
        if !self.alone {
            return self.tx.insert_pieces(&self.rows.indexes[index].span, key, value, lock).await.map_err(from_store);
        }
        // The dump's way: no locks to take or to wait for, and most entries have the row's own key in them.
        if once && let Some(there) = self.tx.get(&key).await.map_err(from_store)? {
            return Ok(Inserted::Duplicate(there));
        }
        self.tx.load_pieces(key, Some(value)).await.map_err(from_store)?;
        Ok(Inserted::Yes)
    }

    /// The whole row, in every index. On a duplicate, entries written before it stay: the caller
    /// goes back to its savepoint.
    pub async fn insert(&self, row: &[Value], key: Vec<u8>, mode: LockMode) -> Result<Result<(), Duplicate>> {
        self.rows.note(&key);
        let lock = |gap| DuplicateLock { mode, gap };
        let (made, _held) = self.rows.pieces(row, &self.budget)?;
        match self.put(0, Bytes::copy_from_slice(&key), made, true, lock(false)).await? {
            Inserted::Yes => {}
            Inserted::Duplicate(_) => return Ok(Err(Duplicate { index: 0, key })),
        }
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                self.words(n, None, Some(row), &key).await?;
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

    /// The words of a row in a FULLTEXT index.
    async fn words(&self, index: usize, old: Option<&[Value]>, new: Option<&[Value]>, key: &[u8]) -> Result<()> {
        let mut care = Care::new(self.budget.clone(), self.killer);
        Box::pin(crate::fulltext::change(self.tx, self.rows, index, old, new, key, &mut care)).await
    }

    async fn insert_entry(&self, index: usize, row: &[Value], key: &[u8], lock: DuplicateLock) -> Result<Result<(), Duplicate>> {
        let (k, v) = self.rows.entry(index, row, key)?;
        let entry = Bytes::copy_from_slice(&k);
        match self.put(index, entry.clone(), Bytes::copy_from_slice(&v).into(), self.rows.indexes[index].whole_key_is_unique(row), lock).await? {
            Inserted::Yes => Ok(Ok(())),
            Inserted::Duplicate(there) => Ok(Err(Duplicate { index, key: self.rows.key_of_entry(&entry, &there)? })),
        }
    }

    /// The newest row of a clustered key that is there, locked.
    async fn read(&self, key: &[u8]) -> Result<Row> {
        self.again(key).await?.ok_or_else(|| Error::new(1712, format!("Table {} is corrupted: an index entry has no row", self.rows.table.name)))
    }

    /// The row as it is now, locked, if it is still there. Its index entries are those of this one and of
    /// none that was read before a cascade or a trigger changed it.
    pub async fn again(&self, key: &[u8]) -> Result<Option<Row>> {
        self.some_again(key, |_| true).await
    }

    /// The same, with NULL in the columns that aren't wanted.
    async fn some_again(&self, key: &[u8], wanted: impl Fn(&Type) -> bool) -> Result<Option<Row>> {
        let found = self.tx.get_locked(&self.rows.indexes[0].span, key, LockMode::Exclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
        let Some(stored) = found else { return Ok(None) };
        let mut row: Row = vec![Value::Null; self.rows.types.len()];
        let columns: Vec<usize> = (0..row.len()).filter(|c| wanted(&self.rows.types[*c])).collect();
        self.rows.decode(&stored, &columns, &mut row)?;
        Ok(Some(row))
    }

    pub async fn delete(&self, row: &[Value], key: &[u8]) -> Result<()> {
        self.rows.note(key);
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                self.words(n, Some(row), None, key).await?;
                continue;
            }
            let (k, _) = self.rows.entry(n, row, key)?;
            self.tx.delete(k.into()).await.map_err(from_store)?;
        }
        self.tx.delete(Bytes::copy_from_slice(key)).await.map_err(from_store)
    }

    /// `old` becomes `new`. `key` is the old row's.
    pub async fn update(&self, old: &[Value], new: &[Value], key: &[u8]) -> Result<Result<(), Duplicate>> {
        self.rows.note(key);
        let new_key = self.rows.key_again(new, key)?;
        if new_key != key {
            self.delete(old, key).await?;
            return self.insert(new, new_key, LockMode::Shared).await;
        }
        // Somebody changed the row since this transaction's snapshot. It sees the row now, because it changes it, and
        // has to find it by every index: by entries that stay as they are, but which the snapshot hasn't got.
        let mut unseen = false;
        if self.rows.indexes.len() > 1 && self.tx.snapshot_at().is_some() {
            let (was, _held) = self.rows.pieces(old, &self.budget)?;
            // (The store counts it while it reads. After that nobody would.)
            let seen = self.tx.get(key).await.map_err(from_store)?;
            let mut held = Charge::new(&self.budget);
            if let Some(seen) = &seen && seen.len() >= LARGE {
                held.add(seen.len())?;
            }
            unseen = seen.is_none_or(|seen| !was.are(&seen));
        }
        for n in 1..self.rows.indexes.len() {
            if self.is_fulltext(n) {
                if self.rows.indexes[n].parts.iter().any(|(at, _)| old[*at] != new[*at]) {
                    self.words(n, Some(old), Some(new), key).await?;
                }
                continue;
            }
            let (before, after) = (self.rows.entry(n, old, key)?, self.rows.entry(n, new, key)?);
            if before == after && !unseen {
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
        let (made, _held) = self.rows.pieces(new, &self.budget)?;
        self.tx.update_pieces(Bytes::copy_from_slice(key), made).await.map_err(from_store)?;
        Ok(Ok(()))
    }

    /// 1062, with the key's values as the server writes them.
    pub fn duplicate(&self, d: &Duplicate, row: &[Value], env: &Env) -> Error {
        duplicate(self.rows, d.index, row, env)
    }
}

/// 1062, with the values of the row's key as the server writes them.
pub fn duplicate(rows: &Rows, index: usize, row: &[Value], env: &Env) -> Error {
    let text = |v: &Value, ty: &Type| value::text(v, ty, &env.zone).map_or("NULL".into(), |b| ty.charset().decode_lossy(&b).to_string());
    let shown: Vec<String> = rows.indexes[index].parts[rows.table.within(&rows.table.indexes[index])..].iter().map(|(at, p)| match &row[*at] {
        Value::Bytes(b) => text(&Value::bytes(p.first(b).0.to_vec()), &p.ty),
        v => text(v, &p.ty),
    }).collect();
    Error::new(1062, format!("Duplicate entry '{}' for key '{}.{}'", shown.join("-"), rows.table.name, rows.table.indexes[index].name))
}

/// What the columns without a value get. An error is one only for a row that needs it: a table of a dump may have a default of
/// '0000-00-00', which a strict mode refuses, and its rows can be changed all the same.
struct Defaults {
    values: Vec<Result<Value>>,
    /// It takes NULL and has no default, not that one either: `ALTER COLUMN a DROP DEFAULT`.
    lacks: Vec<bool>,
    /// An ENUM's first member, which isn't there yet for a BEFORE trigger.
    firsts: Vec<bool>,
}

impl Defaults {
    fn new(t: &Table, types: &[Type], env: &mut Env) -> Result<Defaults> {
        let values = t.columns.iter().zip(types).map(|(c, ty)| {
            Ok(match &c.default {
                _ if c.auto_increment => Ok(Value::Null),
                Some(DefaultValue::Null) => Ok(Value::Null),
                Some(DefaultValue::Now(_)) => Ok(now(ty, env)?),
                Some(DefaultValue::Text { .. }) => text_default(c, ty, env),
                // The row's rules give these, from the row.
                Some(DefaultValue::Expr(_)) => Ok(Value::Null),
                _ if c.generated.is_some() => Ok(Value::Null),
                // (An ENUM without one isn't refused: it has its first member, or NULL.)
                None if ty.kind == Kind::Enum => Ok(if c.nullable { Value::Null } else { zero(ty) }),
                None => Err(Error::new(1364, format!("Field '{}' doesn't have a default value", c.name))),
            })
        }).collect::<Result<_>>()?;
        let lacks = t.columns.iter().map(|c| c.nullable && c.default.is_none() && c.generated.is_none()).collect();
        let firsts = t.columns.iter().zip(types).map(|(c, ty)| ty.kind == Kind::Enum && !c.nullable && c.default.is_none() && c.generated.is_none()).collect();
        Ok(Defaults { values, lacks, firsts })
    }

    /// The default, or NULL where there is none: what a BEFORE trigger sees, and may still change.
    fn or_null(&self, at: usize) -> Result<Value> {
        match &self.values[at] {
            Err(e) if e.code != 1364 => Err(Error::new(e.code, e.message.clone())),
            _ if self.firsts[at] => Ok(Value::Null),
            v => Ok(v.as_ref().map_or(Value::Null, Value::clone)),
        }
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

    /// That of a new row: NULL where the column takes it.
    fn of_new(&self, at: usize, ty: &Type, env: &mut Env) -> Result<Value> {
        self.of(at, ty, env).map(|v| if self.lacks[at] { Value::Null } else { v })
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
        // (The document `null`. No bytes at all are none, and nobody could read the row.)
        Kind::Json => Value::Json(Default::default()),
        // BINARY(n) is filled up, as any value of it is.
        Kind::Char if ty.is_binary() => Value::bytes(vec![0; ty.length as usize]),
        _ => Value::bytes(Vec::new()),
    }
}

/// What a lax mode makes of a NULL there: the zero, but of an ENUM none of its members.
pub fn for_null(ty: &Type) -> Value {
    if ty.kind == Kind::Enum { Value::UInt(0) } else { zero(ty) }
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
    Ok(for_null(ty))
}

/// After a BEFORE trigger: the columns that take no NULL have none now.
fn required(t: &Table, types: &[Type], row: &mut [Value], single: bool, env: &mut Env) -> Result<()> {
    for ((c, ty), v) in t.columns.iter().zip(types).zip(row) {
        if v.is_null() && !c.nullable && c.generated.is_none() && !c.auto_increment {
            *v = not_null(Value::Null, c, ty, single, env)?;
        }
    }
    Ok(())
}

/// `WITH CHECK OPTION`: the row is one the view would show. NULL isn't true.
async fn passes(cx: &mut Cx<'_>, check: Option<&ViewCheck>, row: &[Value]) -> Result<()> {
    let Some(c) = check else { return Ok(()) };
    if let Some((at, only)) = &c.partitions {
        return match row[*at] {
            Value::UInt(p) if only.iter().any(|o| *o as u64 == p) => Ok(()),
            _ => Err(Error::new(1748, "Found a row not matching the given partition set")),
        };
    }
    let mut expressions = Expressions::new(c.subqueries.clone());
    for e in &c.on {
        let v = expressions.value(cx, e, row).await?;
        if cast::to_bool(&v, &e.ty, cx.env)? != Some(true) {
            return Err(Error::new(1369, format!("CHECK OPTION failed '{}'", c.view)));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, reason = "one caller, each another thing")]
pub async fn insert(cx: &mut Cx<'_>, i: &Insert, family: &Family, me: &Member, counter: Option<Counter>, hidden: Option<Counter>, mode: OnDuplicate, numbering: Numbering, among: Option<&mut Among>) -> Result<Changed> {
    let table = i.table.clone();
    let tx = cx.tx;
    tx.lock_table(table.id as u64, TableLock::IntentionExclusive, kv_store::OnLocked::Wait).await.map_err(from_store)?;
    let w = Writer { alone: me.alone, ..Writer::new(&me.rows, cx) };
    let types = &me.rows.types;
    let defaults = Defaults::new(&table, types, cx.env)?;
    let mut expressions = Expressions::new(i.subqueries.clone());
    let mut out = Changed::default();
    // Numbers of rows that IGNORE left out: the next rows get them, and the last ones are lost.
    let many = among.is_some();
    let mut own = Among::default();
    let Among { spare, nulls } = among.unwrap_or(&mut own);
    let auto = table.columns.iter().position(|c| c.auto_increment);
    let ignores = matches!(mode, OnDuplicate::Ignore | OnDuplicate::Update { ignore: true });
    let single = !many && !ignores && matches!(&i.source, Source::Values(rows) if rows.len() == 1);
    // (ON DUPLICATE KEY UPDATE takes SELECT's rows for one each.)
    let one = mode == OnDuplicate::Update { ignore: false } && !many && !matches!(&i.source, Source::Values(rows) if rows.len() > 1);
    let fires = me.fires(true, RowEvent::Insert);

    // SELECT's rows are read whole before the first is written: the table may be its own source.
    let (mut queried, from_types, mut late): (Option<Reader>, Vec<Type>, _) = match &i.source {
        Source::Query(q) => {
            let types = q.columns.iter().map(|c| c.ty.clone()).collect();
            // (What a condition gives a variable, the row that it lets through sees. Then nothing waits.)
            match if q.assigns_as_it_reads() { None } else { q.held_back() } {
                Some((read, late)) => (Some(Reader::new(cx.joined(&read).await?)), types, Some((late, Expressions::new(q.subqueries.clone())))),
                None => (Some(Reader::new(cx.all(q).await?)), types, None),
            }
        }
        Source::Values(_) => (None, vec![], None),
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
        cx.step().await?;
        cx.env.row = numbering.rows_before + n as u64 + 1;
        if let Some((late, expressions)) = &mut late {
            let of = late.row_of(&mut answer);
            for (at, e) in &late.columns {
                answer[*at] = expressions.value(cx, e, &of).await?;
            }
            answer.iter_mut().zip(&from_types).for_each(|(v, ty)| crate::exec::stored(v, ty));
        }
        let beside = answer.split_off(answer.len().min(i.columns.len()));
        let mut row: Row = vec![Value::Null; table.columns.len()];
        let mut given = vec![false; table.columns.len()];
        let mut explicit_null = vec![false; table.columns.len()];
        // A number that no row gets in the end is nobody's.
        let mut ids = Changed::default();
        // What the statement gives the row, with its types.
        let mut values: Vec<(usize, Value, &Type)> = Vec::with_capacity(i.columns.len());
        match &i.source {
            Source::Query(_) => {
                values.extend(i.columns.iter().zip(answer).zip(&from_types).map(|((at, v), from)| (*at, v, from)));
            }
            Source::Values(rows) if i.reads_row => {
                let mut so_far: Row = defaults.values.iter().zip(types.iter()).map(|(v, ty)| v.clone().unwrap_or_else(|_| zero(ty))).collect();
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
        let mut computed: Vec<(usize, Value)> = Vec::new();
        for (at, v, from) in values {
            given[at] = true;
            explicit_null[at] = v.is_null();
            row[at] = cast::store(&v, from, &types[at], &table.columns[at].name, cx.env)?;
        }
        for at in 0..row.len() {
            let c = &table.columns[at];
            if c.generated.is_some() {
                if given[at] {
                    computed.push((at, row[at].clone()));
                }
                continue;
            }
            if Some(at) == auto || !given[at] && matches!(c.default, Some(DefaultValue::Expr(_))) {
                continue;
            }
            if !given[at] {
                row[at] = if fires { defaults.or_null(at)? } else { defaults.of_new(at, &types[at], cx.env)? };
            } else if explicit_null[at] && !fires {
                row[at] = if nulls.contains(&at) { for_null(&types[at]) } else { not_null(Value::Null, c, &types[at], single, cx.env)? };
                if row[at] != Value::Null && matches!(i.source, Source::Values(_)) && !nulls.contains(&at) {
                    nulls.push(at);
                }
            }
        }
        read_by_defaults(cx, &me.rows, &me.rules, &[], &mut row).await;
        for (at, e) in &me.rules.defaults {
            if !given[*at] {
                let v = expressions.value(cx, e, &row).await?;
                let (c, ty) = (&table.columns[*at], &types[*at]);
                let v = cast::store(&v, &e.ty, ty, &c.name, cx.env)?;
                // (A trigger may still give it another.)
                row[*at] = if fires { v } else { not_null(v, c, ty, single, cx.env)? };
            }
        }
        if fires {
            // The number isn't given yet, and shows as 0.
            if let Some(at) = auto.filter(|at| row[*at].is_null()) {
                row[at] = zero(&types[at]);
            }
            generate(cx, &me.rows, &me.rules, &mut row).await?;
            cx.fire(me, true, RowEvent::Insert, None, Some(&mut row)).await?;
            for at in 0..row.len() {
                if !given[at] && Some(at) != auto && row[at].is_null() && table.columns[at].generated.is_none() {
                    row[at] = defaults.of_new(at, &types[at], cx.env)?;
                }
            }
            required(&table, types, &mut row, single, cx.env)?;
        }
        if let (Some(at), Some(counter)) = (auto, &counter) {
            let by = Numbering { last_again: numbering.last_again && out.made_id.is_none(), ..numbering };
            row[at] = number(&row[at], &types[at], counter, by, spare, &mut ids)?;
            if mode == OnDuplicate::Ignore {
                // The client is told the last one given, if any row went in: also when that one didn't.
                out.given_id = ids.given_id.or(out.given_id);
            }
        }

        let mut derived = derive(cx, &me.rows, &me.rules, &mut row).await;
        if derived.is_ok() {
            derived = passes(cx, i.check.as_ref(), &row).await;
        }
        // MariaDB's dumps give generated columns their values. One that is what is computed says nothing new.
        if let (Ok(()), Some((at, _))) = (&derived, computed.iter().find(|(at, v)| row[*at] != *v)) {
            return Err(not_yours(&table, &table.columns[*at]));
        }
        if let Err(e) = derived {
            // IGNORE leaves a row out that its CHECK refuses, or its view's.
            if mode == OnDuplicate::Ignore && matches!(e.code, 1369 | 1526 | 1748 | 3819) {
                if matches!(e.code, 1526 | 1748) {
                    out.found += 1;
                    out.duplicates += 1;
                }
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
                out.affected += 1;
                out.changed += 1;
                out.made_id = out.made_id.or(ids.made_id);
                out.given_id = ids.given_id.or(out.given_id);
                if let (Some(at), Some(counter)) = (auto, &counter) {
                    after(&row[at], counter);
                }
                cx.fire(me, false, RowEvent::Insert, None, Some(&mut row)).await?;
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
                ids.made_id.into_iter().for_each(|n| spare.push_front(n));
                break;
            }
            let mut old = w.read(&d.key).await?;
            // Only the last of the unique keys is changed in place: a row found by one before it goes and
            // comes again, the same or not.
            let last = d.index == table.indexes.iter().rposition(|i| i.is_unique()).unwrap_or(0);
            if mode == OnDuplicate::Replace && last && old == row && me.children.is_empty() {
                // The same row again: nothing is to be done, and it isn't called a duplicate. (One that others may
                // refer to goes and comes: it may refer to itself, and is refused then.)
                out.duplicates -= 1;
                out.affected += 1;
                break;
            }
            if mode == OnDuplicate::Replace {
                cx.fire(me, true, RowEvent::Delete, Some(&old), None).await?;
                remove(cx, family, me, &old, &d.key).await?;
                cx.fire(me, false, RowEvent::Delete, Some(&old), None).await?;
                out.affected += 1;
                continue;
            }
            // ON DUPLICATE KEY UPDATE: the row there is, and beside it the one that would have been.
            let mut both = old.clone();
            both.extend(row.iter().cloned());
            both.extend(beside);
            for (at, given) in &i.on_duplicate {
                both[*at] = assigned(cx, &mut expressions, *at, given, (&both, 0), me, &defaults, one).await?;
            }
            both.truncate(old.len());
            let set: Vec<usize> = i.on_duplicate.iter().map(|(at, _)| *at).collect();
            touch(&table, types, &set, &old, &mut both, cx.env)?;
            let there = about_to_update(cx, me, &mut old, &mut both, &d.key).await?;
            derive(cx, &me.rows, &me.rules, &mut both).await?;
            passes(cx, i.check.as_ref(), &both).await?;
            if both != old || !there {
                change_row(cx, family, me, there.then_some(&old[..]), &mut both, &d.key).await?;
                if let (Some(at), Some(counter)) = (auto, &counter) {
                    after(&both[at], counter);
                }
                out.affected += 2;
                out.changed += 1;
                // The client is told the number of the row that was there.
                out.given_id = auto.and_then(|at| cast::to_i64(&both[at], &types[at], cx.env).ok()).map(|n| n as u64).or(out.given_id);
            } else {
                out.left += 1;
                out.duplicates -= 1;
            }
            cx.fire(me, false, RowEvent::Update, Some(&old), Some(&mut both)).await?;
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
    /// Whether the last number of a type may come again.
    pub last_again: bool,
    /// Rows of the statement that went in before these: warnings name a row by its number.
    pub rows_before: u64,
}

fn positive(v: &Value) -> Option<u64> {
    match v {
        Value::Int(n) => u64::try_from(*n).ok(),
        Value::UInt(n) => Some(*n),
        Value::Real(r) => Some(*r as u64),
        _ => None,
    }
}

/// A row is there with this number, whoever chose it: the next ones come after it. (One that was refused
/// uses up no number that was given by hand, and one that is rolled back does.)
fn after(v: &Value, counter: &Counter) {
    if let Some(n) = positive(v) {
        counter.at_least(n);
    }
}

/// An AUTO_INCREMENT column's value: NULL and 0 ask for the next one.
fn number(v: &Value, ty: &Type, counter: &Counter, by: Numbering, spare: &mut std::collections::VecDeque<u64>, out: &mut Changed) -> Result<Value> {
    // (The last of a BIGINT UNSIGNED is never given.)
    let max = if ty.is_real() { 1 << 53 } else { ty.int_range().1.min(u64::MAX - 1) };
    let of = |n: u64| match () {
        _ if ty.is_real() => Value::Real(n as f64),
        _ if ty.unsigned => Value::UInt(n),
        _ => Value::Int(n as i64),
    };
    let given = match v {
        Value::Int(0) | Value::UInt(0) if !by.zero_is_value => None,
        Value::Int(n) if *n <= 0 => {
            out.given_id = Some(*n as u64);
            return Ok(v.clone());
        }
        _ => positive(v),
    };
    if let Some(n) = given {
        out.given_id = Some(n);
        return Ok(of(n));
    }
    let n = match counter.take(1, by.increment, by.offset, max) {
        Some(n) => n,
        // After its type's last number a column is given that again, which mostly is a duplicate; but no statement two of them.
        None if by.last_again && max < u64::MAX - 1 && counter.next() == max + 1 => max,
        None => return Err(Error::new(1467, "Failed to read auto-increment value from storage engine")),
    };
    spare.push_back(n);
    let n = spare.pop_front().unwrap_or(n);
    out.made_id.get_or_insert(n);
    Ok(of(n))
}

/// What a `DEFAULT (expression)` finds in generated columns, but those that a copied row has from `sources`. Nothing is said of them yet: they are
/// worked out once the row has its defaults.
async fn read_by_defaults(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, sources: &[Option<usize>], row: &mut Row) {
    let is_generated = |e: &crate::plan::Expr| matches!(e.kind, crate::plan::ExprKind::Slot(n) if rules.generated.iter().any(|(at, _)| *at == n));
    if !rules.defaults.iter().any(|(_, e)| e.any(&mut { is_generated })) {
        return;
    }
    let said = cx.env.warnings.clone();
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (at, e) in rules.generated.iter().filter(|(at, _)| !matches!(sources.get(*at), Some(Some(_)))) {
        let v = expressions.value(cx, e, row).await.and_then(|v| cast::store(&v, &e.ty, &rows.types[*at], &rows.table.columns[*at].name, cx.env));
        row[*at] = v.unwrap_or(Value::Null);
    }
    cx.env.warnings = said;
}

/// `DEFAULT (expr)` of the columns a copied row has no source for.
pub async fn fill_defaults(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, sources: &[Option<usize>], row: &mut Row) -> Result<()> {
    read_by_defaults(cx, rows, rules, sources, row).await;
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (at, e) in rules.defaults.iter().filter(|(at, _)| sources[*at].is_none()) {
        let v = expressions.value(cx, e, row).await?;
        let (c, ty) = (&rows.table.columns[*at], &rows.types[*at]);
        let v = cast::store(&v, &e.ty, ty, &c.name, cx.env)?;
        row[*at] = not_null(v, c, ty, false, cx.env)?;
    }
    Ok(())
}

/// A copied row's AUTO_INCREMENT value: its own, or the next. `zero_is_value`: 0 is one of its own.
pub fn next_number(v: &Value, ty: &Type, counter: &Counter, zero_is_value: bool) -> Result<Value> {
    let n = number(v, ty, counter, Numbering { increment: 1, offset: 1, zero_is_value, last_again: false, rows_before: 0 }, &mut Default::default(), &mut Changed::default())?;
    after(&n, counter);
    Ok(n)
}

/// What BEFORE UPDATE makes of a row, and of the row there is: [`change_row`] comes after it. `false`:
/// the trigger took the row away.
async fn about_to_update(cx: &mut Cx<'_>, me: &Member, old: &mut Row, new: &mut Row, key: &[u8]) -> Result<bool> {
    if !me.fires(true, RowEvent::Update) {
        return Ok(true);
    }
    generate(cx, &me.rows, &me.rules, new).await?;
    cx.fire(me, true, RowEvent::Update, Some(old), Some(new)).await?;
    required(&me.rows.table, &me.rows.types, new, false, cx.env)?;
    let w = Writer::new(&me.rows, cx);
    let Some(now) = w.again(key).await? else { return Ok(false) };
    // What the statement doesn't change stays as the trigger's cascades left it.
    for ((new, old), now) in new.iter_mut().zip(old.iter()).zip(&now) {
        if new == old {
            new.clone_from(now);
        }
    }
    *old = now;
    Ok(true)
}

/// A row goes, and its children are told. It may have gone in its BEFORE trigger, with a cascade.
async fn remove(cx: &mut Cx<'_>, family: &Family, me: &Member, old: &[Value], key: &[u8]) -> Result<()> {
    let w = Writer::new(&me.rows, cx);
    let now = if me.fires(true, RowEvent::Delete) { w.again(key).await? } else { Some(old.to_vec()) };
    if let Some(now) = &now {
        w.delete(now, key).await?;
    }
    if me.children.is_empty() {
        return Ok(());
    }
    tell_children(family, me, now.as_deref().unwrap_or(old), None, vec![], cx).await
}

/// The generated columns of a row.
async fn generate(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, row: &mut Row) -> Result<()> {
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (at, e) in &rules.generated {
        let c = &rows.table.columns[*at];
        let warned = (cx.env.warnings.kept.len(), cx.env.warnings.count);
        let v = match expressions.value(cx, e, row).await {
            Ok(v) => cast::store(&v, &e.ty, &rows.types[*at], &c.name, cx.env),
            Err(e) => Err(e),
        };
        let v = if c.is_part() { of_an_index(v, &rows.table, c, warned, cx.env)? } else { v? };
        row[*at] = not_null(v, c, &rows.types[*at], true, cx.env)?;
    }
    Ok(())
}

/// What didn't go into a functional index as it is isn't shown: whoever makes one may not read the table.
fn of_an_index(v: Result<Value>, t: &Table, c: &Column, warned: (usize, u64), env: &mut Env) -> Result<Value> {
    let said = |row: u64| {
        let index = t.indexes.iter().find(|i| i.parts.iter().any(|p| p.column == c.id)).map_or("", |i| &i.name);
        format!("Data truncated for functional index '{index}' at row {}", row.max(1))
    };
    match v {
        Err(e) if matches!(e.code, 1264 | 1265 | 1292 | 1366 | 1406 | 1411 | 1690) => Err(Error::new(3751, said(env.row))),
        Ok(v) if env.warnings.count > warned.1 => {
            env.warnings.kept.truncate(warned.0);
            env.warnings.count = warned.1;
            env.warn(3751, said(env.row));
            Ok(v)
        }
        v => v,
    }
}

/// The generated columns of a row that is about to be written, and then its CHECKs.
pub async fn derive(cx: &mut Cx<'_>, rows: &Rows, rules: &Rules, row: &mut Row) -> Result<()> {
    if rules.is_empty() {
        return Ok(());
    }
    generate(cx, rows, rules, row).await?;
    let mut expressions = Expressions::new(std::sync::Arc::from([]));
    for (name, e) in &rules.checks {
        let v = expressions.value(cx, e, row).await?;
        // NULL isn't false.
        if cast::to_bool(&v, &e.ty, cx.env)? == Some(false) {
            return Err(Error::new(3819, format!("Check constraint '{name}' is violated.")));
        }
    }
    if let Some((at, e)) = &rules.partition {
        row[*at] = expressions.value(cx, e, row).await?;
    }
    Ok(())
}

/// A row becomes another in every index, and its family agrees. One that a trigger took away (`None`)
/// is there again, as in InnoDB.
async fn change_row(cx: &mut Cx<'_>, family: &Family, me: &Member, old: Option<&[Value]>, new: &mut Row, key: &[u8]) -> Result<()> {
    derive(cx, &me.rows, &me.rules, new).await?;
    let w = Writer::new(&me.rows, cx);
    let done = match old {
        Some(old) => w.update(old, new, key).await?,
        None => w.insert(new, me.rows.key_again(new, key)?, LockMode::Shared).await?,
    };
    if let Err(d) = done {
        let e = w.duplicate(&d, new, cx.env);
        if let Some(old) = old {
            refused_before(family, me, old, new, d.index, cx).await?;
        }
        return Err(e);
    }
    has_parents(family, me, new, old, cx).await?;
    match old {
        // (Nobody is asked for each row where there are none.)
        Some(old) if !me.children.is_empty() => tell_children(family, me, old, Some(new), vec![], cx).await,
        Some(_) => Ok(()),
        None => Ok(()),
    }
}

fn not_yours(t: &Table, c: &crate::catalog::Column) -> Error {
    Error::new(3105, format!("The value specified for generated column '{}' in table '{}' is not allowed.", c.name, t.name))
}

/// What an assignment gives a column. The caller puts it in `row`, where the next one sees it. The table's own row begins at `first` there.
#[allow(clippy::too_many_arguments, reason = "two callers, each another thing")]
async fn assigned(cx: &mut Cx<'_>, expressions: &mut Expressions, at: usize, given: &Given, (row, first): (&[Value], usize), me: &Member, defaults: &Defaults, single: bool) -> Result<Value> {
    let (c, ty) = (&me.rows.table.columns[at], &me.rows.types[at]);
    // (A trigger may still give it another.)
    let fires = me.fires(true, RowEvent::Update);
    match given {
        Given::Default => match me.rules.defaults.iter().find(|(its, _)| *its == at) {
            Some((_, e)) => {
                let v = Expressions::new(std::sync::Arc::from([])).value(cx, e, &row[first..]).await?;
                let v = cast::store(&v, &e.ty, ty, &c.name, cx.env)?;
                if fires { Ok(v) } else { not_null(v, c, ty, single, cx.env) }
            }
            None => defaults.of(at, ty, cx.env),
        },
        Given::Value(_) if c.generated.is_some() => Err(not_yours(&me.rows.table, c)),
        Given::Value(e) => {
            let v = expressions.value(cx, e, row).await?;
            // (`SET d = d` keeps what a stricter mode refuses, a zero date.)
            let v = if matches!(e.kind, crate::plan::ExprKind::Slot(_)) && v == row[first + at] && e.ty == *ty { v } else { cast::store(&v, &e.ty, ty, &c.name, cx.env)? };
            if fires { Ok(v) } else { not_null(v, c, ty, single, cx.env) }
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
        out.push(Side { at, me: &family.members[&at.table.id], seen: Default::default(), charge: cx.charge() });
    }
    Ok(out)
}

/// Whether a row that was found may be another by the time it is changed: through a second name of its
/// table, its children's cascades, or a trigger.
fn may_change(t: &Target, s: &Side<'_>, family: &Family) -> bool {
    t.tables.len() > 1 || !s.me.children.is_empty() || family.members.values().any(|m| m.has_triggers)
}

/// The statement has a table by two names. Then what it does by one is done before what it does by the
/// other, all of it from what the rows were.
fn has_a_table_twice(t: &Target) -> bool {
    t.tables.iter().enumerate().any(|(n, a)| t.tables[..n].iter().any(|b| b.table.id == a.table.id))
}

impl Side<'_> {
    /// Its row in a row of the join, the first time it's there.
    fn row(&mut self, joined: &[Value], several: bool) -> Result<Option<(Row, Bytes)>> {
        let Value::Bytes(key) = &joined[self.at.key_slot] else { return Ok(None) };
        // One table alone gives each row once.
        if several {
            if self.seen.contains(&key[..]) {
                return Ok(None);
            }
            let mut key = key.clone();
            key.keep();
            self.charge.add(key.holds() + 48)?;
            self.seen.insert(key.into());
        }
        let first = self.at.first_slot;
        Ok(Some((joined[first..first + self.at.table.columns.len()].to_vec(), key.clone().into())))
    }
}

/// `numbered`: of each table the AUTO_INCREMENT column and its counter, if it may get another value.
pub async fn update(cx: &mut Cx<'_>, t: &Target, family: &Family, numbered: &[Option<(usize, Counter)>], ignore: bool) -> Result<Changed> {
    let tx = cx.tx;
    let several = t.query.width > t.tables[0].table.columns.len() + 1;
    let mut sides = sides(cx, t, family).await?;
    let mut defaults = Vec::with_capacity(sides.len());
    for s in &sides {
        defaults.push(Defaults::new(&s.at.table, &s.me.rows.types, cx.env)?);
    }
    let mut expressions = Expressions::new(t.query.subqueries.clone());
    let mut out = Changed::default();
    let found = cx.joined(&t.query).await?;
    let apart = has_a_table_twice(t);
    for turn in 0..if apart { sides.len() } else { 1 } {
        let mut rows = Reader::new(found.clone());
        while let Some(mut joined) = rows.next().await? {
            cx.step().await?;
            for (n, s) in sides.iter_mut().enumerate().filter(|(n, _)| !apart || *n == turn) {
                let Some((mut old, key)) = s.row(&joined, several)? else { continue };
                let first = s.at.first_slot;
                if may_change(t, s, family) {
                    let w = Writer::new(&s.me.rows, cx);
                    let Some(now) = w.again(&key).await? else { continue };
                    old = now;
                    if !several {
                        joined[first..first + old.len()].clone_from_slice(&old);
                    }
                }
                out.found += 1;
                cx.env.row = out.found;
                let mut set = Vec::new();
                for (_, at, given) in t.set.iter().filter(|(side, _, _)| *side == n) {
                    // In the joined row: what is assigned next sees it.
                    joined[first + at] = assigned(cx, &mut expressions, *at, given, (&joined, first), s.me, &defaults[n], false).await?;
                    set.push(*at);
                }
                let mut new = old.clone();
                set.iter().for_each(|at| new[*at] = joined[first + at].clone());
                touch(&s.at.table, &s.me.rows.types, &set, &old, &mut new, cx.env)?;
                let there = about_to_update(cx, s.me, &mut old, &mut new, &key).await?;
                if new != old || !there {
                    let here = tx.savepoint();
                    let mut done = change_row(cx, family, s.me, there.then_some(&old[..]), &mut new, &key).await;
                    if done.is_ok() && s.at.check.is_some() {
                        joined[first..first + new.len()].clone_from_slice(&new);
                        done = passes(cx, s.at.check.as_ref(), &joined).await;
                    }
                    if let Err(e) = done {
                        if !ignore || !matches!(e.code, 1062 | 1369 | 1451 | 1452 | 1526 | 1748 | 3819) {
                            return Err(e);
                        }
                        tx.rollback_to(here).map_err(from_store)?;
                        cx.env.warn(e.code, e.message);
                        continue;
                    }
                    out.changed += 1;
                    if let Some((at, counter)) = &numbered[n] {
                        after(&new[*at], counter);
                    }
                }
                cx.fire(s.me, false, RowEvent::Update, Some(&old), Some(&mut new)).await?;
            }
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
    let mut rows = Reader::new(cx.joined(&t.query).await?);
    while let Some(joined) = rows.next().await? {
        cx.step().await?;
        for s in &mut sides {
            let Some((mut old, key)) = s.row(&joined, several)? else { continue };
            let here = tx.savepoint();
            // A cascade from another row of the statement may have taken it already, or changed it.
            if may_change(t, s, family) {
                let w = Writer::new(&s.me.rows, cx);
                // Its triggers may read all of it, and nobody else its documents.
                let fires = s.me.fires(true, RowEvent::Delete) || s.me.fires(false, RowEvent::Delete);
                let Some(now) = w.some_again(&key, |t| fires || t.kind != Kind::Json).await? else { continue };
                old = now;
            }
            cx.fire(s.me, true, RowEvent::Delete, Some(&old), None).await?;
            if let Err(e) = remove(cx, family, s.me, &old, &key).await {
                if !ignore || e.code != 1451 {
                    return Err(e);
                }
                tx.rollback_to(here).map_err(from_store)?;
                cx.env.warn(e.code, e.message);
                continue;
            }
            out.found += 1;
            cx.fire(s.me, false, RowEvent::Delete, Some(&old), None).await?;
        }
    }
    (out.changed, out.affected) = (out.found, out.found);
    Ok(out)
}
