//! ALTER TABLE beside writers: what the ALGORITHM and LOCK clauses may ask for, and how an index or
//! a copy of a table is made while its rows change.
//!
//! ```text
//!   alone     wait for the transactions that use the table; an id for what is made; a snapshot
//!   beside    the entries of the snapshot's rows, which nobody sees yet. Writers note the keys of
//!             the rows they change ([`Notes`])
//!   beside    the noted rows again, from a newer snapshot, until few are left
//!   alone     those few, and the definition, in one commit
//! ```
//!
//! A row that changes has other entries than the ones made of it, so what was made of each noted row
//! is known: by the snapshot it was read from. Its old entries go and its new ones come.
//!
//! What is made is noted in the catalog before anything of it is stored, and the note goes in the commit
//! that changes the definition. So whatever ends an ALTER in between, an error, KILL or the node's end, its
//! leftovers are known: it drops them itself, or the database does when it is loaded next
//! (`Catalog::sweep`).

use crate::alter::{self, Altered};
use crate::bind::rules::Rules;
use crate::catalog::store::Change;
use crate::catalog::{Column, DefaultValue, IndexKind, Table};
use crate::engine::Engine;
use crate::error::from_store;
use crate::exec::Cx;
use crate::exec::work::{Budget, Charge};
use crate::fulltext::Care;
use crate::names::{Held, Mode, Name};
use crate::rows::{LARGE, Rows, Wanted};
use crate::session::Session;
use crate::{ddl, dml};
use bytes::Bytes;
use kv_store::{Counter, InUse, Isolation, KeyRange, Pieces, ScanOptions, Tx, TxOptions};
use mysql_parser::ast::{self, AlterAction as A, AlterAlgorithm, AlterLock};
use mysql_types::{Env, Error, Kind, Result, Row, Type, Value, cast};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// A smaller table is changed at once, alone: that takes no longer than the waits of the other way.
const SMALL: (u64, u64) = (10_000, 8 << 20);

/// So few changed rows are left for the end, while nobody else has the table.
const FEW: usize = 2_000;

/// So often the changed rows are gone through before the rest is left for the end, however many.
const ROUNDS: u8 = 10;

/// `innodb_online_alter_log_max_size`
const MOST_NOTED: usize = 128 << 20;

// -- what may be asked for

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Instant,
    InPlace,
    Copy,
}

/// How a change goes about its work.
pub struct Way {
    /// What others may do with the table meanwhile: read and write ([`Mode::Use`]), read
    /// ([`Mode::Read`]) or nothing ([`Mode::Alone`]).
    pub lock: Mode,
    /// The clauses named one: it can't be done with less.
    pub said: bool,
    /// The rows are said to be copied: a client is told how many.
    pub counts: bool,
}

const COPY_LOCKS: &str = "COPY algorithm requires a lock";
const RETYPES: &str = "Cannot change column type INPLACE";

/// The changes MySQL makes with each ALGORITHM and LOCK, and its errors for the others. Without a
/// clause roll does more beside writers than MySQL: see docs/mysql.
pub fn way(old: &Table, x: &Altered, a: &ast::AlterTable, checks: bool) -> Result<Way> {
    let (algorithm, lock) = (a.algorithm.unwrap_or(AlterAlgorithm::Default), a.lock.unwrap_or(AlterLock::Default));
    if algorithm == AlterAlgorithm::Instant && lock != AlterLock::Default {
        return Err(Error::new(1221, "Incorrect usage of ALGORITHM=INSTANT and LOCK=NONE/SHARED/EXCLUSIVE"));
    }
    if algorithm == AlterAlgorithm::Copy && lock == AlterLock::None {
        return Err(refused("LOCK=NONE", Some(COPY_LOCKS), "LOCK=SHARED"));
    }
    if matches!(lock, AlterLock::None | AlterLock::Shared) && a.actions.iter().all(|x| matches!(x, A::Rename(_))) {
        return Err(refused("LOCK=NONE/SHARED", None, "LOCK=EXCLUSIVE"));
    }
    let (mut level, mut why, mut locks) = (Level::Instant, None, None);
    let mut checked = false;
    for action in &a.actions {
        let (its, reason, writers) = needs(old, x, action, a, checks)?;
        if its > level || its == level && why.is_none() {
            why = reason;
        }
        level = level.max(its);
        locks = locks.or(writers);
        checked |= matches!(action, A::AddCheck(_) | A::PartitionBy(_) | A::RemovePartitioning);
    }
    match algorithm {
        AlterAlgorithm::Instant => {
            if let Some(w) = why.or(locks) {
                let w = if w == RETYPES { "Need to rebuild the table to change column type" } else { w };
                return Err(refused("ALGORITHM=INSTANT", Some(w), "ALGORITHM=COPY/INPLACE"));
            }
            // (A generated column's values are kept with the rows here, those of a VIRTUAL one too.)
            if level != Level::Instant || x.copy || has_new_index(old, x) {
                let others = if checked || level == Level::Copy { "ALGORITHM=COPY" } else { "ALGORITHM=COPY/INPLACE" };
                return Err(refused("ALGORITHM=INSTANT", None, others));
            }
        }
        AlterAlgorithm::InPlace if level == Level::Copy => return Err(refused("ALGORITHM=INPLACE", why, "ALGORITHM=COPY")),
        _ => {}
    }
    if lock == AlterLock::None {
        if level == Level::Copy {
            return Err(refused("LOCK=NONE", why.or(checked.then_some(COPY_LOCKS)), "LOCK=SHARED"));
        }
        if locks.is_some() {
            return Err(refused("LOCK=NONE", locks, "LOCK=SHARED"));
        }
    }
    let least = if algorithm == AlterAlgorithm::Copy || !repeats(old, x, checks) { Mode::Read } else { Mode::Use };
    let mode = match lock {
        AlterLock::Default | AlterLock::None => least,
        AlterLock::Shared => Mode::Read,
        AlterLock::Exclusive => Mode::Alone,
    };
    Ok(Way { lock: mode, said: matches!(lock, AlterLock::None | AlterLock::Shared), counts: level == Level::Copy || algorithm == AlterAlgorithm::Copy })
}

/// The same for a change of partitions, which is alone in its statement.
pub fn partitions(a: &ast::AlterTable, action: &A) -> Result<()> {
    use ast::PartitionTask as T;
    let moves = match action {
        A::AddPartitions(_) | A::DropPartitions(_) => false,
        A::AddPartitionCount(_) | A::CoalescePartitions(_) | A::ReorganizePartitions { .. } | A::Partitions { what: T::Rebuild, .. } => true,
        _ => return Ok(()),
    };
    if a.algorithm == Some(AlterAlgorithm::Instant) {
        return Err(refused("ALGORITHM=INSTANT", None, "ALGORITHM=COPY/INPLACE"));
    }
    match a.lock {
        Some(AlterLock::None) if a.algorithm == Some(AlterAlgorithm::Copy) => Err(refused("LOCK=NONE", Some(COPY_LOCKS), "LOCK=SHARED")),
        Some(AlterLock::None) if moves => Err(refused("LOCK=NONE", None, "LOCK=SHARED")),
        Some(AlterLock::Shared) if moves => Err(Error::unsupported("LOCK=SHARED of a change that moves rows from partition to partition")),
        _ => Ok(()),
    }
}

fn refused(what: &str, why: Option<&str>, instead: &str) -> Error {
    match why {
        Some(w) => Error::new(1846, format!("{what} is not supported. Reason: {w}. Try {instead}.")),
        None => Error::new(1845, format!("{what} is not supported for this operation. Try {instead}.")),
    }
}

type Needs = (Level, Option<&'static str>, Option<&'static str>);

/// The least of the algorithms that makes this change on MySQL, why no lesser one does, and why
/// writers wait for it.
fn needs(old: &Table, x: &Altered, action: &A, a: &ast::AlterTable, checks: bool) -> Result<Needs> {
    let of = |level| (level, None, None);
    let column = |name: &str| old.column(name);
    let indexed = |c: &Column| old.indexes.iter().any(|i| i.parts.iter().any(|p| p.column == c.id));
    Ok(match action {
        A::AddColumn { column: d, .. } => match x.table.column(&d.name.name) {
            Some(c) if c.auto_increment => (Level::InPlace, None, Some("Adding an auto-increment column requires a lock")),
            Some(c) if c.generated.as_ref().is_some_and(|g| g.stored) || matches!(c.default, Some(DefaultValue::Expr(_))) || !d.checks.is_empty() => of(Level::Copy),
            _ if d.unique || d.primary => of(Level::InPlace),
            _ => of(Level::Instant),
        },
        A::ChangeColumn { old: name, column: d, position } => {
            let (Some(before), Some(after)) = (column(&name.name), x.table.column(&d.name.name)) else { return Ok(of(Level::InPlace)) };
            let (b, t) = (before.ty.to_type()?, after.ty.to_type()?);
            let recollated = b.collation != t.collation && b.charset() == t.charset() && !indexed(before);
            let same = alter::same_storage(&b, &Type { collation: b.collation, ..t.clone() }) && (b.collation == t.collation || recollated);
            // The length of a value takes one byte, or two.
            let short = |t: &Type| t.length * t.charset().max_len() <= 255;
            if !same || b.kind == Kind::VarChar && short(&b) != short(&t) || before.auto_increment != after.auto_increment {
                (Level::Copy, Some(RETYPES), None)
            } else if before.generated != after.generated || !d.checks.is_empty() {
                of(Level::Copy)
            } else if before.nullable != after.nullable || position.is_some() || b.length != t.length || d.unique || d.primary {
                of(Level::InPlace)
            } else {
                of(Level::Instant)
            }
        }
        A::DropColumn(name) => match column(&name.name) {
            Some(c) if indexed(c) || c.generated.as_ref().is_some_and(|g| !g.stored) => of(Level::InPlace),
            _ => of(Level::Instant),
        },
        A::AddIndex(i) if i.kind == ast::IndexKind::FullText => (Level::InPlace, None, Some("Fulltext index creation requires a lock")),
        A::AddIndex(i) if i.parts.iter().any(|p| matches!(p.key, ast::IndexKey::Expr(_))) => (Level::InPlace, None, Some("ADD COLUMN col...VIRTUAL, ADD INDEX(col)")),
        A::DropPrimaryKey if !a.actions.iter().any(|x| matches!(x, A::AddIndex(i) if i.kind == ast::IndexKind::Primary)) => {
            (Level::Copy, Some("Dropping a primary key is not allowed without also adding a new primary key"), None)
        }
        A::AddForeignKey(_) if checks => (Level::Copy, Some("Adding foreign keys needs foreign_key_checks=OFF"), None),
        A::AddCheck(c) if c.enforced != Some(false) => of(Level::Copy),
        A::AlterCheck { enforced: true, .. } => of(Level::Copy),
        A::ConvertCharset { .. } if x.copy => (Level::Copy, Some(RETYPES), None),
        A::OrderBy(_) | A::PartitionBy(_) | A::RemovePartitioning => of(Level::Copy),
        A::RenameColumn { .. } | A::SetDefault { .. } | A::DropDefault(_) | A::SetVisible { .. } | A::AddCheck(_) | A::AlterCheck { .. }
        | A::DropCheck(_) | A::Rename(_) => of(Level::Instant),
        _ => of(Level::InPlace),
    })
}

/// Whether an old row gives the same new one whenever it is asked for. Else writers wait.
fn repeats(old: &Table, x: &Altered, checks: bool) -> bool {
    let new = |c: &&Column| alter::source(x, old, c).is_none();
    let numbered = x.table.clustered().kind == IndexKind::Hidden && old.clustered().kind != IndexKind::Hidden;
    // NULLs and zeros of a column that becomes AUTO_INCREMENT get numbers, others each time.
    let counts = x.table.auto_increment().is_some_and(|c| !old.auto_increment().is_some_and(|o| o.id == c.id));
    !(numbered || counts || checks && !x.new_keys.is_empty() || x.table.columns.iter().filter(new).any(|c| c.auto_increment || matches!(c.default, Some(DefaultValue::Expr(_)))))
}

pub fn has_new_index(old: &Table, x: &Altered) -> bool {
    x.table.indexes.iter().any(|i| !old.indexes.iter().any(|o| o.id == i.id))
}

// -- what writers note

/// The clustered keys of a table's rows that were changed since something is made of it.
pub struct Notes(Mutex<Noted>);

struct Noted {
    /// By the connection whose transaction isn't over.
    open: HashMap<u32, HashSet<Bytes>>,
    ready: HashSet<Bytes>,
    charge: Charge,
    bytes: usize,
    /// There were too many. The writers go on; the ALTER doesn't.
    lost: bool,
}

impl Notes {
    fn new(engine: &Engine) -> Notes {
        let charge = Charge::new(&Budget::new(engine.work.clone(), engine.room.clone()));
        Notes(Mutex::new(Noted { open: HashMap::new(), ready: HashSet::new(), charge, bytes: 0, lost: false }))
    }

    /// `connection` is about to change the row.
    pub fn add(&self, connection: u32, key: &[u8]) {
        let mut n = self.0.lock().unwrap();
        if n.lost || !n.open.entry(connection).or_default().insert(Bytes::copy_from_slice(key)) {
            return;
        }
        let size = key.len() + 2 * crate::kept::ENTRY;
        n.bytes += size;
        if n.bytes > MOST_NOTED || n.charge.add(size).is_err() {
            n.lost = true;
            n.open.clear();
            n.ready.clear();
            n.charge.clear();
        }
    }

    fn ended(&self, connection: u32) {
        let mut n = self.0.lock().unwrap();
        if let Some(keys) = n.open.remove(&connection) {
            n.ready.extend(keys);
        }
    }

    /// The changed rows whose transactions are over, when they are more than `few`.
    fn ready(&self, few: usize, index: &str) -> Result<Option<HashSet<Bytes>>> {
        let mut n = self.0.lock().unwrap();
        if n.lost {
            return Err(Error::new(1799, format!("Creating index '{index}' required more than 'innodb_online_alter_log_max_size' bytes of modification log. Please try again.")));
        }
        Ok((n.ready.len() > few).then(|| std::mem::take(&mut n.ready)))
    }

    /// All of them. Nobody has the table any more.
    fn rest(&self, index: &str) -> Result<HashSet<Bytes>> {
        let mut out = self.ready(0, index)?.unwrap_or_default();
        out.extend(std::mem::take(&mut self.0.lock().unwrap().open).into_values().flatten());
        Ok(out)
    }
}

/// Every table that something is made of, by its id.
#[derive(Default)]
pub struct Watched(Mutex<HashMap<u32, Arc<Notes>>>);

impl Watched {
    /// Where a statement of `connection` that writes to the table notes its rows. The table's name is
    /// locked, so this stays so for as long as its transaction lasts.
    pub fn of(&self, table: u32, connection: u32) -> Option<(Arc<Notes>, u32)> {
        self.0.lock().unwrap().get(&table).map(|n| (n.clone(), connection))
    }

    /// A transaction is over, and what it changed is there for whoever looks now.
    pub fn ended(&self, connection: u32) {
        let all: Vec<_> = self.0.lock().unwrap().values().cloned().collect();
        all.iter().for_each(|n| n.ended(connection));
    }
}

struct Watch<'a> {
    engine: &'a Engine,
    table: u32,
    notes: Arc<Notes>,
}

impl<'a> Watch<'a> {
    fn new(engine: &'a Engine, table: u32) -> Watch<'a> {
        let notes = Arc::new(Notes::new(engine));
        engine.watched.0.lock().unwrap().insert(table, notes.clone());
        Watch { engine, table, notes }
    }
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        self.engine.watched.0.lock().unwrap().remove(&self.table);
    }
}

// -- what is made of a row

struct Entry {
    index: usize,
    key: Bytes,
    value: Pieces,
    /// What was made for it.
    _held: Option<Charge>,
    /// No other row may have this key.
    alone: bool,
}

/// The new indexes of a table, or a copy of it with all of its indexes, from its old rows.
pub struct Maker<'a> {
    /// Where the old rows are, and how they are laid out.
    from: Rows,
    to: Rows,
    /// Places in the new definition's indexes.
    made: Vec<usize>,
    copy: Option<Copy<'a>>,
    wanted: Wanted,
}

struct Copy<'a> {
    rules: &'a Rules,
    /// Where a column's value is in the old row.
    sources: Vec<Option<usize>>,
    /// With whether a 0 stays one: in a column that counted before, or by the mode.
    auto: Option<(usize, Counter, bool)>,
    hidden: Counter,
}

/// What ALTER stores of a column's value that becomes another type, where that isn't what INSERT … SELECT stores of it, and its type.
/// - A number becomes the text that it shows, also among the members of an ENUM or a SET. (INSERT takes an integer for a member's place, a text
///   has all digits of a FLOAT, and bits are bytes.)
/// - A text or a JSON becomes the integer that it says, for a BIT. (Its bytes are the bits otherwise.)
/// - A date or a time becomes its number, for a YEAR.
/// - A JSON becomes its text, for any other number, a date or a time: `true` is none. (It is 1 otherwise.)
fn as_shown(v: &Value, from: &Type, to: &Type, env: &mut Env) -> Result<Option<(Value, Type)>> {
    if v.is_null() {
        return Ok(None);
    }
    let text = |v: &Value, env: &Env| mysql_types::value::text(v, from, &env.zone).map(|t| (Value::Bytes(t), Type::varchar(0, mysql_types::Collation::DEFAULT)));
    let is_number = from.is_numeric() || from.kind == Kind::Year;
    Ok(match (from.kind, to.kind) {
        (Kind::Json, Kind::Decimal) => None,
        (_, Kind::Bit) if from.is_string() || from.kind == Kind::Json => {
            // (`1.6` is 1 without a word, `7x` isn't.)
            let mut quiet = Env { writing: false, ..env.clone() };
            let n = match v {
                Value::Bytes(b) if !b.trim_ascii().is_empty() && cast::parse_real(b).1 => cast::to_i128(v, from, &mut quiet)?,
                _ => cast::to_i128(v, from, env)?,
            };
            // (Of a text it's a BIGINT, of a JSON also one that is UNSIGNED.)
            let most = if from.kind == Kind::Json { u64::MAX as i128 } else { i64::MAX as i128 };
            let fits = n.clamp(i64::MIN as i128, most);
            if fits != n {
                env.strict(1292, format!("Truncated incorrect INTEGER value: '{n}'"))?;
            }
            Some(if fits > i64::MAX as i128 { (Value::UInt(fits as u64), Type::int(Kind::BigInt, true)) } else { (Value::Int(fits as i64), Type::int(Kind::BigInt, false)) })
        }
        (Kind::Json, _) if to.is_numeric() || to.is_temporal() || to.kind == Kind::Year => text(v, env),
        // (In a TEXT they are bytes here too.)
        (Kind::Bit, Kind::Char | Kind::VarChar) => Some((Value::Bytes(cast::to_i128(v, from, env)?.to_string().into()), Type::varchar(0, mysql_types::Collation::DEFAULT))),
        (Kind::Bit, _) => None,
        (_, Kind::Enum | Kind::Set) if is_number => text(v, env),
        _ if from.is_real() && to.is_string() => text(v, env),
        // (That of a date is no YEAR. INSERT … SELECT takes its year.)
        (_, Kind::Year) if from.is_temporal() => Some((Value::Int(cast::to_i128(v, from, env)? as i64), Type::int(Kind::BigInt, false))),
        _ => None,
    })
}

impl<'a> Maker<'a> {
    /// `zeros`: NO_AUTO_VALUE_ON_ZERO
    pub async fn new(engine: &Engine, old: &Table, x: &Altered, rules: &'a Rules, zeros: bool) -> Result<Maker<'a>> {
        let (from, to) = (Rows::new(Arc::new(old.clone()))?, Rows::new(Arc::new(x.table.clone()))?);
        if x.copy {
            let id = x.table.id as u64;
            let auto = match x.table.columns.iter().position(|c| c.auto_increment) {
                Some(at) => {
                    let counted = alter::source(x, old, &x.table.columns[at]).is_some_and(|c| c.auto_increment);
                    let counter = engine.db.counter(id).await.map_err(from_store)?;
                    // (Rows that get their numbers now begin with what is asked for.)
                    if let Some(n) = x.auto_increment.filter(|_| !counted) {
                        counter.set(n.max(counter.next()));
                    }
                    Some((at, counter, counted || zeros))
                }
                None => None,
            };
            let copy = Copy {
                rules,
                sources: x.table.columns.iter().map(|c| alter::source(x, old, c).and_then(|s| old.columns.iter().position(|o| o.id == s.id))).collect(),
                auto,
                hidden: engine.db.counter(id | crate::statement::HIDDEN).await.map_err(from_store)?,
            };
            let wanted = from.wanted(&(0..old.columns.len()).collect::<Vec<_>>());
            return Ok(Maker { made: (0..to.indexes.len()).collect(), from, to, copy: Some(copy), wanted });
        }
        let made: Vec<usize> = (0..to.indexes.len()).filter(|n| !old.indexes.iter().any(|o| o.id == x.table.indexes[*n].id)).collect();
        let mut columns: Vec<usize> = made.iter().flat_map(|n| to.indexes[*n].parts.iter().map(|(at, _)| *at)).collect();
        columns.sort_unstable();
        columns.dedup();
        Ok(Maker { wanted: to.wanted(&columns), from, to, made, copy: None })
    }

    /// The first index made, for messages.
    fn name(&self) -> &str {
        self.made.first().map_or("", |n| &self.to.table.indexes[*n].name)
    }

    /// The row as the new definition has it, its key, and its entries but for a FULLTEXT index's
    /// ([`Maker::words`]): of those a row may have millions.
    async fn entries(&self, cx: &mut Cx<'_>, key: &[u8], stored: &Bytes) -> Result<(Row, Vec<u8>, Vec<Entry>)> {
        let mut out = Vec::with_capacity(self.made.len());
        let (row, key) = match &self.copy {
            Some(c) => {
                let row = self.copied(c, cx, stored).await?;
                let hidden = match self.from.table.clustered().kind {
                    IndexKind::Hidden => key.last_chunk().map(|n| u64::from_be_bytes(*n)),
                    _ if self.to.table.clustered().kind == IndexKind::Hidden => c.hidden.take(1, 1, 1, u64::MAX),
                    _ => None,
                };
                let key = self.to.key(&row, hidden)?;
                let (value, _held) = self.to.pieces(&row, &cx.budget)?;
                out.push(Entry { index: 0, key: Bytes::copy_from_slice(&key), value, _held, alone: true });
                (row, key)
            }
            None => {
                let mut row = vec![Value::Null; self.to.types.len()];
                self.to.fill(stored, &self.wanted, &mut row, &mut cx.env.work)?;
                (row, key.to_vec())
            }
        };
        for &index in self.made.iter().filter(|n| **n > 0 && !self.is_fulltext(**n)) {
            let (k, v) = self.to.entry(index, &row, &key)?;
            out.push(Entry { index, key: k.into(), value: Bytes::from(v).into(), _held: None, alone: self.to.indexes[index].whole_key_is_unique(&row) });
        }
        Ok((row, key, out))
    }

    fn is_fulltext(&self, index: usize) -> bool {
        self.to.table.indexes[index].kind == IndexKind::FullText
    }

    /// The row's words come into the FULLTEXT indexes that are made, or go.
    async fn words(&self, cx: &Cx<'_>, into: &Tx, row: &[Value], key: &[u8], come: bool) -> Result<()> {
        for &index in self.made.iter().filter(|n| self.is_fulltext(**n)) {
            let mut care = Care::new(cx.budget.clone(), cx.killer);
            let (old, new) = if come { (None, Some(row)) } else { (Some(row), None) };
            crate::fulltext::change(into, &self.to, index, old, new, key, &mut care).await?;
        }
        Ok(())
    }

    async fn copied(&self, c: &Copy<'_>, cx: &mut Cx<'_>, stored: &Bytes) -> Result<Row> {
        let (from, to) = (&self.from, &self.to);
        let mut before = vec![Value::Null; from.types.len()];
        from.fill(stored, &self.wanted, &mut before, &mut cx.env.work)?;
        let mut row = Vec::with_capacity(to.types.len());
        for ((column, ty), source) in to.table.columns.iter().zip(to.types.iter()).zip(&c.sources) {
            row.push(match source {
                None if column.generated.is_none() => {
                    let v = ddl::first_value(column, ty, cx.env)?;
                    if column.default.is_none() && matches!(ty.kind, Kind::Date | Kind::DateTime) { cast::store(&v, ty, ty, &column.name, cx.env)? } else { v }
                }
                None => Value::Null,
                Some(s) => {
                    let v = &before[*s];
                    if from.types[*s] == *ty {
                        v.clone()
                    } else {
                        let its = &from.types[*s];
                        let shown = as_shown(v, its, ty, cx.env)?;
                        let (v, from) = shown.as_ref().map_or((v, its), |(v, ty)| (v, ty));
                        let only_shorter = its.kind == ty.kind && its.charset() == ty.charset();
                        cast::store(v, from, ty, &column.name, cx.env).map_err(|e| match e.code {
                            1406 if only_shorter => Error::new(1265, format!("Data truncated for column '{}' at row {}", column.name, cx.env.row)),
                            _ => e,
                        })?
                    }
                }
            });
            // (What a `DEFAULT (expression)` gives comes below: `fill_defaults`.)
            let comes = source.is_none() && matches!(column.default, Some(DefaultValue::Expr(_))) || column.generated.is_some() || column.auto_increment;
            if row.last().is_some_and(Value::is_null) && !column.nullable && !comes {
                if cx.env.mode.strict {
                    return Err(alter::invalid_null());
                }
                cx.env.warn(1265, format!("Data truncated for column '{}' at row {}", column.name, cx.env.row));
                *row.last_mut().expect("it was there") = dml::for_null(ty);
            }
        }
        if let Some((at, counter, zeros)) = &c.auto {
            // (A column that is added has no numbers yet, not that of its type's zero either.)
            let its = if c.sources[*at].is_some() { &row[*at] } else { &Value::Null };
            row[*at] = dml::next_number(its, &to.types[*at], counter, *zeros)?;
        }
        dml::fill_defaults(cx, to, c.rules, &c.sources, &mut row).await?;
        dml::derive(cx, to, c.rules, &mut row).await?;
        Ok(row)
    }

    /// The entries of every row that `from` sees, written to `into`: how many rows there were, and how
    /// many entries went into each index.
    pub async fn all(&self, cx: &mut Cx<'_>, from: &Tx, into: &Tx) -> Result<(u64, Vec<u64>)> {
        let mut count = vec![0; self.to.indexes.len()];
        if self.made.is_empty() {
            return Ok((0, count));
        }
        let mut scan = from.scan(self.from.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        let mut rows = 0;
        loop {
            let batch = cx.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                return Ok((rows, count));
            }
            let mut flight = cx.charge();
            let bytes: usize = (0..batch.len()).map(|n| batch.value(n).len()).sum();
            if bytes >= LARGE {
                flight.add(bytes)?;
            }
            for n in 0..batch.len() {
                rows += 1;
                cx.env.row = rows;
                let (row, key, entries) = self.entries(cx, batch.key(n), batch.value(n)).await?;
                for e in entries {
                    count[e.index] += 1;
                    into.load_pieces(e.key, Some(e.value)).await.map_err(from_store)?;
                }
                self.words(cx, into, &row, &key, true).await?;
            }
            tokio::task::yield_now().await;
        }
    }

    /// 1062 when two rows gave one entry: then there are fewer than were written. `made` sees them all,
    /// `from` the old rows; what `made` changes isn't kept.
    pub async fn no_twins(&self, cx: &mut Cx<'_>, from: &Tx, made: &Tx, count: &[u64]) -> Result<()> {
        for (index, count) in count.iter().enumerate().take(self.to.indexes.len()) {
            if !self.made.contains(&index) || index > 0 && !self.to.indexes[index].unique {
                continue;
            }
            let options = ScanOptions { keys_only: true, ..ScanOptions::default() };
            let mut scan = made.scan(self.to.indexes[index].span.clone().into(), options).map_err(from_store)?;
            let mut there = 0;
            loop {
                let batch = cx.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                there += batch.len() as u64;
                tokio::task::yield_now().await;
            }
            if there != *count {
                return Err(self.twin(cx, from, made, index).await?);
            }
        }
        Ok(())
    }

    /// The first row whose entry another one had before it: each takes its own away.
    async fn twin(&self, cx: &mut Cx<'_>, from: &Tx, made: &Tx, index: usize) -> Result<Error> {
        let mut scan = from.scan(self.from.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        loop {
            let batch = cx.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                return Ok(Error::new(1062, format!("Duplicate entry for key '{}.{}'", self.to.table.name, self.to.table.indexes[index].name)));
            }
            for n in 0..batch.len() {
                let (row, _, entries) = self.entries(cx, batch.key(n), batch.value(n)).await?;
                for e in entries {
                    if e.index != index || !e.alone {
                        continue;
                    }
                    if made.get(&e.key).await.map_err(from_store)?.is_none() {
                        return Ok(self.duplicate(index, &row, cx));
                    }
                    made.load(e.key, None).await.map_err(from_store)?;
                }
            }
            tokio::task::yield_now().await;
        }
    }

    fn duplicate(&self, index: usize, row: &[Value], cx: &Cx<'_>) -> Error {
        dml::duplicate(&self.to, index, row, cx.env)
    }
}

// -- the rows that changed meanwhile

/// A moment, and that somebody reads at it.
struct Moment {
    tx: Tx,
    _in_use: InUse,
}

impl Moment {
    fn now(engine: &Engine, killer: &crate::Killer) -> Result<Moment> {
        let tx = engine.db.begin(TxOptions { isolation: Isolation::RepeatableRead, reads: Some(Budget::reads(engine, killer)), ..TxOptions::default() }).map_err(from_store)?;
        tx.take_snapshot().map_err(from_store)?;
        let _in_use = tx.in_use().map_err(from_store)?;
        Ok(Moment { tx, _in_use })
    }
}

/// How many rows are read at once: a few megabytes of them, by those before.
struct Few(usize);

impl Few {
    fn of<'k>(&self, left: &mut &'k [Bytes]) -> Option<&'k [Bytes]> {
        let n = self.0.min(left.len());
        left.split_off(..n).filter(|some| !some.is_empty())
    }

    fn were(&mut self, rows: &[Option<Bytes>]) {
        let bytes: usize = rows.iter().flatten().map(|r| r.len() + 64).sum();
        self.0 = ((2 << 20) / (bytes / rows.len().max(1) + 1)).clamp(1, (self.0 * 8).min(256));
    }
}

/// What the entries that are made were made of.
struct Made {
    moments: Vec<Moment>,
    /// The moment of a row, if it isn't the first; `None`: there are no entries of it.
    at: HashMap<Bytes, Option<usize>>,
    /// Rows whose entry another row had: it may be on its way to another.
    waiting: HashSet<Bytes>,
}

impl Made {
    /// The rows that the entries were made of.
    async fn before(&self, keys: &[Bytes]) -> Result<Vec<Option<Bytes>>> {
        let first: Vec<Bytes> = keys.iter().filter(|k| !self.at.contains_key(*k)).cloned().collect();
        let mut first = self.moments[0].tx.multi_get(&first).await.map_err(from_store)?.into_iter();
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            out.push(match self.at.get(k) {
                None => first.next().flatten(),
                Some(None) => None,
                Some(Some(m)) => self.moments[*m].tx.get(k).await.map_err(from_store)?,
            });
        }
        Ok(out)
    }

    /// The entries of these rows become those of the rows there are now. Two rows can't have one entry;
    /// in the end that is 1062, before it the row waits for the next round.
    async fn renew(&mut self, m: &Maker<'_>, cx: &mut Cx<'_>, keys: HashSet<Bytes>, into: &Tx, end: bool) -> Result<()> {
        let mut keys: Vec<Bytes> = keys.into_iter().collect();
        keys.sort_unstable();
        let now = self.moments.len() - 1;
        let mut changed = Vec::new();
        let (mut left, mut few) = (&keys[..], Few(1));
        while let Some(some) = few.of(&mut left) {
            cx.killer.check()?;
            let (before, after) = (self.before(some).await?, self.moments[now].tx.multi_get(some).await.map_err(from_store)?);
            few.were(&after);
            for ((k, before), after) in some.iter().zip(before).zip(after) {
                if before == after {
                    continue;
                }
                if let Some(stored) = before {
                    let (row, key, entries) = m.entries(cx, k, &stored).await?;
                    for e in entries {
                        into.load(e.key, None).await.map_err(from_store)?;
                    }
                    m.words(cx, into, &row, &key, false).await?;
                }
                self.at.insert(k.clone(), None);
                if after.is_some() {
                    changed.push(k.clone());
                }
            }
            tokio::task::yield_now().await;
        }
        let (mut left, mut few) = (&changed[..], Few(1));
        while let Some(some) = few.of(&mut left) {
            cx.killer.check()?;
            let after = self.moments[now].tx.multi_get(some).await.map_err(from_store)?;
            few.were(&after);
            for (k, stored) in some.iter().zip(after) {
                let Some(stored) = stored else { continue };
                let (row, key, entries) = m.entries(cx, k, &stored).await?;
                let mut taken = None;
                for (n, e) in entries.iter().enumerate() {
                    if e.alone && into.get(&e.key).await.map_err(from_store)?.is_some() {
                        taken = Some(n);
                        break;
                    }
                    into.load_pieces(e.key.clone(), Some(e.value.clone())).await.map_err(from_store)?;
                }
                let Some(n) = taken else {
                    m.words(cx, into, &row, &key, true).await?;
                    self.at.insert(k.clone(), Some(now));
                    continue;
                };
                if end {
                    return Err(m.duplicate(entries[n].index, &row, cx));
                }
                for e in &entries[..n] {
                    into.load(e.key.clone(), None).await.map_err(from_store)?;
                }
                self.waiting.insert(k.clone());
            }
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

impl Session {
    /// Whether others are to go on while a table's rows are gone through.
    pub(crate) async fn is_large(&self, t: &Table) -> Result<bool> {
        let rows = KeyRange::from(kv_store::Span::prefix(crate::catalog::keys::index(t.id, t.clustered().id)));
        let e = self.engine.db.estimate(&rows).await.map_err(from_store)?;
        Ok(e.rows > SMALL.0 || e.bytes > SMALL.1)
    }

    /// Everything ALTER TABLE makes, while others use the table as `lock` lets them. When it returns
    /// they don't any more, and all that is left to do is to put the definition and commit.
    #[allow(clippy::too_many_arguments, reason = "one caller, each another thing")]
    pub(crate) async fn make_beside<'c>(&self, engine: &'c Engine, name: &Name, old: &Table, x: &mut Altered, rules: &Rules, lock: Mode, env: &mut Env, held: &mut Vec<Held>) -> Result<(Change<'c>, u64)> {
        engine.catalog.sweep().await?;
        let mut change = engine.catalog.change()?;
        if x.copy {
            x.table.id = change.new_table_id(&self.killer).await?;
            change.mark_temporary(x.table.id, true).await?;
        } else {
            // Nobody gets these ids again, whatever becomes of this.
            for i in new_indexes(old, x) {
                change.mark_unfinished(old.id, i, true).await?;
            }
            change.put_table(Table { next_index: x.table.next_index, ..old.clone() }, Some(old)).await?;
        }
        change.commit().await?;
        let out = self.make_and_wait(engine, name, old, x, rules, lock, env, held).await;
        if out.is_err() {
            self.forget_made(old, x).await;
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn make_and_wait<'c>(&self, engine: &'c Engine, name: &Name, old: &Table, x: &Altered, rules: &Rules, lock: Mode, env: &mut Env, held: &mut Vec<Held>) -> Result<(Change<'c>, u64)> {
        let m = Maker::new(engine, old, x, rules, self.vars.has_mode("NO_AUTO_VALUE_ON_ZERO")).await?;
        let mut none = crate::kept::UserVars::default();
        // From here on writers note what they change; and all that was changed before is in the snapshot.
        let watch = Watch::new(engine, old.id);
        let mut made = Made { moments: vec![Moment::now(engine, &self.killer)?], at: HashMap::new(), waiting: HashSet::new() };
        let shared = self.lock_name(name.clone(), lock).await?;
        held.retain(|h| h.name() != name);

        let into = engine.db.begin(TxOptions::default()).map_err(from_store)?;
        into.grows(true);
        let (rows, count) = {
            let mut cx = Cx::new(&into, env, &mut none, &self.killer, engine);
            m.all(&mut cx, &made.moments[0].tx, &into).await?
        };
        into.commit().await.map_err(from_store)?;
        // A row that is gone through again says nothing again.
        let warnings = env.warnings.clone();
        {
            let look = engine.db.begin(TxOptions { reads: Some(Budget::reads(engine, &self.killer)), ..TxOptions::default() }).map_err(from_store)?;
            let mut cx = Cx::new(&look, env, &mut none, &self.killer, engine);
            m.no_twins(&mut cx, &made.moments[0].tx, &look, &count).await?;
        }
        if !x.new_keys.is_empty() && self.vars.on("foreign_key_checks") {
            let look = engine.db.begin(TxOptions { reads: Some(Budget::reads(engine, &self.killer)), ..TxOptions::default() }).map_err(from_store)?;
            self.check_rows(&look, x).await?;
        }
        for _ in 0..ROUNDS {
            let Some(mut keys) = watch.notes.ready(FEW, m.name())? else { break };
            keys.extend(std::mem::take(&mut made.waiting));
            made.moments.push(Moment::now(engine, &self.killer)?);
            let into = engine.db.begin(TxOptions::default()).map_err(from_store)?;
            into.grows(true);
            let mut cx = Cx::new(&into, env, &mut none, &self.killer, engine);
            made.renew(&m, &mut cx, keys, &into, false).await?;
            into.commit().await.map_err(from_store)?;
        }

        held.push(self.lock_name(name.clone(), Mode::Alone).await?);
        drop(shared);
        let mut keys = watch.notes.rest(m.name())?;
        keys.extend(std::mem::take(&mut made.waiting));
        made.moments.push(Moment::now(engine, &self.killer)?);
        let change = engine.catalog.change()?;
        {
            let mut cx = Cx::new(&change.tx, env, &mut none, &self.killer, engine);
            made.renew(&m, &mut cx, keys, &change.tx, true).await?;
        }
        env.warnings = warnings;
        if x.copy {
            change.mark_temporary(x.table.id, false).await?;
        } else {
            for i in new_indexes(old, x) {
                change.mark_unfinished(old.id, i, false).await?;
            }
        }
        Ok((change, rows))
    }

    /// What was made for an ALTER TABLE that failed. The catalog says whether it did: the note of what is made
    /// goes in the commit that makes it the table's, and an error may come after that. What can't be dropped
    /// now is swept later.
    pub(crate) async fn forget_made(&self, old: &Table, x: &Altered) {
        let forget = async {
            let change = self.engine.catalog.change()?;
            if x.copy {
                if !change.is_marked(crate::catalog::keys::temporary(x.table.id)).await? {
                    return Ok(());
                }
                change.drop_rows(&x.table).await?;
                change.mark_temporary(x.table.id, false).await?;
            } else {
                for i in new_indexes(old, x) {
                    if !change.is_marked(crate::catalog::keys::unfinished(old.id, i)).await? {
                        continue;
                    }
                    change.drop_index(old.id, i)?;
                    change.mark_unfinished(old.id, i, false).await?;
                }
            }
            change.commit().await
        };
        let _ = forget.await;
    }
}

fn new_indexes(old: &Table, x: &Altered) -> Vec<u32> {
    x.table.indexes.iter().map(|i| i.id).filter(|id| !old.indexes.iter().any(|o| o.id == *id)).collect()
}
