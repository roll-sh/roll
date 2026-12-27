//! Foreign keys at work. A statement that changes rows holds the table's *family*: the parents its
//! rows must have, the children that name its rows, and theirs in turn.
//!
//! As InnoDB does: each row is checked as it is written, a missing parent is looked for with a
//! shared lock, and what a cascade changes is no row of the statement's count.

use crate::bind::rules::Rules;
use crate::catalog::{Action, ForeignKey, IndexKind, Table};
use crate::dml::Writer;
use crate::error::from_store;
use crate::exec::{Cx, Place, place};
use crate::exec::work::Charge;
use crate::names::Name;
use crate::rows::Rows;
use bytes::Bytes;
use crate::walk::{Deep, nested};
use kv_store::{Direction, KeyRange, LockMode, LockScan, OnLocked, Span};
use mysql_types::codec::encode_key;
use mysql_types::{Error, Result, Row, Type, Value, cast};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// A table of the family.
pub struct Member {
    pub rows: Rows,
    pub rules: Rules,
    /// The tables whose foreign keys name this one.
    pub children: Vec<Name>,
    /// The statement changes it itself, and it has triggers.
    pub has_triggers: bool,
    /// Nobody else can use it until the session's locks on tables go.
    pub alone: bool,
}

/// By the table's id: a temporary table and the one it hides have one name, and a view reads the hidden
/// one. The table a statement changes is always one; with `foreign_key_checks = 0` alone.
#[derive(Default)]
pub struct Family {
    pub members: HashMap<u32, Arc<Member>>,
    /// Those that foreign keys can mean, which no temporary table is.
    pub named: HashMap<Name, u32>,
    /// `foreign_key_checks`
    pub checks: bool,
    /// Tables of it that whoever changes rows knows nothing of: an error doesn't tell of them.
    pub hidden: HashSet<Name>,
}

/// Cascades in cascades: the server's limit.
const MAX_DEPTH: usize = 15;

impl Family {
    fn named(&self, n: &Name) -> Option<&Member> {
        self.members.get(self.named.get(n)?).map(|m| &**m)
    }
}

pub fn name_of(t: &Table) -> Name {
    Name { schema: t.schema.clone(), name: t.name.clone() }
}

pub fn parent_of(f: &ForeignKey) -> Name {
    Name { schema: f.parent_schema.clone(), name: f.parent_table.clone() }
}

/// `CONSTRAINT … FOREIGN KEY … REFERENCES …`, as SHOW CREATE TABLE and the errors have it.
pub fn definition(t: &Table, f: &ForeignKey) -> String {
    use crate::show::quoted;
    let columns: Vec<String> = f.columns.iter().filter_map(|c| t.column_by_id(*c)).map(|c| quoted(&c.name)).collect();
    let parents: Vec<String> = f.parent_columns.iter().map(|c| quoted(c)).collect();
    let schema = if f.parent_schema == t.schema { String::new() } else { format!("{}.", quoted(&f.parent_schema)) };
    let rule = |on: &str, a: Action| if a == Action::NoAction { String::new() } else { format!(" ON {on} {}", a.sql()) };
    format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {schema}{} ({}){}{}",
        quoted(&f.name), columns.join(","), quoted(&f.parent_table), parents.join(","), rule("DELETE", f.on_delete), rule("UPDATE", f.on_update),
    )
}

fn fails(family: &Family, code: u16, what: &str, t: &Table, f: &ForeignKey) -> Error {
    if family.hidden.contains(&name_of(t)) || family.hidden.contains(&parent_of(f)) {
        return Error::new(code, format!("Cannot {what}: a foreign key constraint fails"));
    }
    let q = crate::show::quoted;
    Error::new(code, format!("Cannot {what}: a foreign key constraint fails ({}.{}, {})", q(&t.schema), q(&t.name), definition(t, f)))
}

/// The index of `t` whose first parts are these columns, in any case of their order (`[a, b]` serves
/// `(b, a)`), and the order they have in it.
pub fn index_for(t: &Table, columns: &[u32]) -> Option<(usize, Vec<usize>)> {
    t.indexes.iter().enumerate().find_map(|(at, i)| {
        if i.kind == IndexKind::FullText || i.parts.len() < columns.len() {
            return None;
        }
        let order = i.parts[..columns.len()].iter().map(|p| columns.iter().position(|c| *c == p.column && p.prefix.is_none())).collect::<Option<Vec<_>>>()?;
        Some((at, order))
    })
}

/// Entries of an index that begin with these values, given in the order of `columns`. `None`: there are
/// none, as when the index's column can't have the value.
fn entries(m: &Member, columns: &[u32], values: &[(Value, Type)], cx: &mut Cx<'_>) -> Result<Option<(usize, Vec<u8>)>> {
    let Some((index, order)) = index_for(&m.rows.table, columns) else { return Ok(None) };
    let e = &m.rows.indexes[index];
    let mut key = e.span.start.to_vec();
    for (n, (_, part)) in order.iter().zip(&e.parts) {
        let (v, from) = &values[*n];
        let v = match place(v, from, &part.ty, cx.env)? {
            _ if *from == part.ty => v.clone(),
            Place::At(v) => v,
            Place::Beside(..) | Place::Under | Place::Over => return Ok(None),
        };
        encode_key(&v, part, &mut key)?;
    }
    Ok(Some((index, key)))
}

fn values_of(m: &Member, columns: impl Iterator<Item = u32>, row: &[Value]) -> Vec<(Value, Type)> {
    columns.filter_map(|id| m.rows.table.columns.iter().position(|c| c.id == id)).map(|at| (row[at].clone(), m.rows.types[at].clone())).collect()
}

fn parent_columns(parent: &Table, f: &ForeignKey) -> Vec<u32> {
    f.parent_columns.iter().filter_map(|c| parent.column(c)).map(|c| c.id).collect()
}

/// A row that was written has all its parents. `before`: the row it was, whose keys had theirs.
pub async fn has_parents(family: &Family, m: &Member, row: &[Value], before: Option<&[Value]>, cx: &mut Cx<'_>) -> Result<()> {
    if !family.checks {
        return Ok(());
    }
    for f in &m.rows.table.foreign_keys {
        let values = values_of(m, f.columns.iter().copied(), row);
        if values.iter().any(|(v, _)| v.is_null()) || before.is_some_and(|b| values_of(m, f.columns.iter().copied(), b) == values) {
            continue;
        }
        let failed = || fails(family, 1452, "add or update a child row", &m.rows.table, f);
        let parent = family.named(&parent_of(f)).ok_or_else(failed)?;
        let columns = parent_columns(&parent.rows.table, f);
        let (index, key) = entries(parent, &columns, &values, cx)?.ok_or_else(failed)?;
        let mut found = cx.tx.scan_locked(scan(parent, index, key, LockMode::Shared)).map_err(from_store)?;
        if cx.killer.guard(std::pin::pin!(found.next())).await?.map_err(from_store)?.is_none() {
            return Err(failed());
        }
    }
    Ok(())
}

fn scan(m: &Member, index: usize, prefix: Vec<u8>, mode: LockMode) -> LockScan {
    LockScan {
        index: m.rows.indexes[index].span.clone(),
        range: KeyRange::from(Span::prefix(prefix)),
        direction: Direction::Forward,
        mode,
        on_locked: OnLocked::Wait,
        semi_consistent: false,
    }
}

/// An UPDATE can't be made, for another row has its new key in the index number `index`. InnoDB goes from index to
/// index, and in each of them looks for children before it looks for another row: 1451 when some refuse the change by
/// then.
pub async fn refused_before(family: &Family, m: &Member, old: &[Value], new: &[Value], index: usize, cx: &mut Cx<'_>) -> Result<()> {
    let me = name_of(&m.rows.table);
    for child in m.children.iter().filter(|_| family.checks).filter_map(|n| family.named(n)) {
        for f in child.rows.table.foreign_keys.iter().filter(|f| parent_of(f) == me && matches!(f.on_update, Action::NoAction | Action::Restrict)) {
            let columns = parent_columns(&m.rows.table, f);
            if index_for(&m.rows.table, &columns).is_none_or(|(at, _)| at > index) {
                continue;
            }
            let was = values_of(m, columns.iter().copied(), old);
            let is = values_of(m, columns.iter().copied(), new);
            if was.iter().any(|(v, _)| v.is_null()) {
                continue;
            }
            let Some((at, key)) = entries(child, &f.columns, &was, cx)? else { continue };
            if !is.iter().any(|(v, _)| v.is_null()) && entries(child, &f.columns, &is, cx)?.is_some_and(|(_, k)| k == key) {
                continue;
            }
            // The row may be its own child, and isn't there any more.
            let its = if name_of(&child.rows.table) == me { values_of(child, f.columns.iter().copied(), old) } else { vec![] };
            let own = !its.is_empty() && !its.iter().any(|(v, _)| v.is_null()) && entries(child, &f.columns, &its, cx)?.is_some_and(|(_, k)| k == key);
            if own || !children(child, at, key, cx).await?.0.is_empty() {
                return Err(fails(family, 1451, "delete or update a parent row", &child.rows.table, f));
            }
        }
    }
    Ok(())
}

/// A row was deleted (`new` is `None`) or changed: what its children say to that. `above`: the tables of
/// the changes that led to this one.
pub fn tell_children<'s>(family: &'s Family, m: &'s Member, old: &'s [Value], new: Option<&'s [Value]>, above: Vec<Name>, cx: &'s mut Cx<'_>) -> Deep<'s, Result<()>> {
    nested(async move {
        if !family.checks {
            return Ok(());
        }
        let me = name_of(&m.rows.table);
        for name in &m.children {
            let Some(child) = family.named(name) else { continue };
            for f in &child.rows.table.foreign_keys {
                if parent_of(f) != me {
                    continue;
                }
                let columns = parent_columns(&m.rows.table, f);
                let was = values_of(m, columns.iter().copied(), old);
                let is = new.map(|n| values_of(m, columns.iter().copied(), n));
                if was.iter().any(|(v, _)| v.is_null()) {
                    continue;
                }
                let Some((index, key)) = entries(child, &f.columns, &was, cx)? else { continue };
                // 'a' for 'A' is the same key to a collation, and the children keep what they have.
                if let Some(is) = &is {
                    if !is.iter().any(|(v, _)| v.is_null()) && entries(child, &f.columns, is, cx)?.is_some_and(|(_, k)| k == key) {
                        continue;
                    }
                }
                let action = if new.is_some() { f.on_update } else { f.on_delete };
                let refuses = matches!(action, Action::NoAction | Action::Restrict);
                // The row may be its own child, and it isn't there any more, or not as it was.
                if *name == me && (refuses || new.is_some()) {
                    let its = values_of(child, f.columns.iter().copied(), old);
                    if !its.iter().any(|(v, _)| v.is_null()) && entries(child, &f.columns, &its, cx)?.is_some_and(|(_, k)| k == key) {
                        return Err(fails(family, 1451, "delete or update a parent row", &child.rows.table, f));
                    }
                }
                let (rows, _charge) = children(child, index, key, cx).await?;
                if rows.is_empty() {
                    continue;
                }
                // An update that comes back to a table it began in or went through is refused, as InnoDB does.
                let comes_back = new.is_some() && (*name == me || above.contains(name));
                if comes_back || refuses {
                    return Err(fails(family, 1451, "delete or update a parent row", &child.rows.table, f));
                }
                if above.len() >= MAX_DEPTH {
                    return Err(Error::new(3008, format!("Foreign key cascade delete/update exceeds max depth of {MAX_DEPTH}.")));
                }
                let w = Writer::new(&child.rows, cx);
                let mut above = above.clone();
                above.push(me.clone());
                let places: Vec<usize> = f.columns.iter().filter_map(|id| child.rows.table.columns.iter().position(|c| c.id == *id)).collect();
                for (n, (mut row, key)) in rows.into_iter().enumerate() {
                    cx.step().await?;
                    // What became of the rows before this one may have reached it.
                    if n > 0 && !child.children.is_empty() {
                        let Some(now) = w.again(&key).await? else { continue };
                        if places.iter().any(|at| now[*at] != row[*at]) {
                            continue;
                        }
                        row = now;
                    }
                    if action == Action::Cascade && new.is_none() {
                        w.delete(&row, &key).await?;
                        tell_children(family, child, &row, None, above.clone(), cx).await?;
                        continue;
                    }
                    let mut after = row.clone();
                    for (n, &at) in places.iter().enumerate() {
                        after[at] = match (&is, action) {
                            (Some(is), Action::Cascade) => {
                                let (v, from) = &is[n];
                                cast::store(v, from, &child.rows.types[at], &child.rows.table.columns[at].name, cx.env)?
                            }
                            _ => Value::Null,
                        };
                    }
                    crate::dml::derive(cx, &child.rows, &child.rules, &mut after).await?;
                    if let Err(d) = w.update(&row, &after, &key).await? {
                        return Err(w.duplicate(&d, &after, cx.env));
                    }
                    tell_children(family, child, &row, Some(&after), above.clone(), cx).await?;
                }
            }
        }
        Ok(())
    })
}

/// The rows behind an index's entries, locked, with their clustered keys.
async fn children(m: &Member, index: usize, prefix: Vec<u8>, cx: &mut Cx<'_>) -> Result<(Vec<(Row, Bytes)>, Charge)> {
    let mut found = cx.tx.scan_locked(scan(m, index, prefix, LockMode::Exclusive)).map_err(from_store)?;
    let all: Vec<usize> = (0..m.rows.types.len()).collect();
    let (mut out, mut charge) = (Vec::new(), cx.charge());
    while let Some(entry) = cx.killer.guard(std::pin::pin!(found.next())).await?.map_err(from_store)? {
        let (key, stored) = if index == 0 {
            (entry.key, entry.value)
        } else {
            let key = m.rows.key_of_entry(&entry.key, &entry.value)?;
            let row = cx.tx.get_locked(&m.rows.indexes[0].span, &key, LockMode::Exclusive, OnLocked::Wait);
            let Some(stored) = cx.killer.guard(std::pin::pin!(row)).await?.map_err(from_store)? else { continue };
            (Bytes::from(key.clone()), stored)
        };
        let mut row = vec![Value::Null; m.rows.types.len()];
        m.rows.decode(&stored, &all, &mut row)?;
        charge.row(&row)?;
        out.push((row, key));
    }
    Ok((out, charge))
}
