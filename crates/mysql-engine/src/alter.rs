//! ALTER TABLE: the definition it makes, and what has to happen to the rows for it.
//!
//! Rows find their columns by id, so most changes are the definition's alone: a column that is
//! added has a value for the rows that lack it, one that is dropped stays in them unread. A column
//! whose stored form changes gets a new id, and the table is copied.

use crate::catalog::{Column, DefaultValue, IndexKind, Table, same_name};
use crate::ddl::{self, Context};
use mysql_parser::ast::{self, AlterAction as A, ColumnPosition};
use mysql_types::{Collation, Error, Kind, Result, Type, codec};

pub struct Altered {
    pub table: Table,
    /// The rows are written anew, under a new table id.
    pub copy: bool,
    /// Columns that took another's place: the new id, and the id whose values it takes.
    pub from: Vec<(u32, u32)>,
    pub auto_increment: Option<u64>,
    /// The names of foreign keys that are new: their parents are to be looked at.
    pub new_keys: Vec<String>,
    /// Names that columns got in this very statement: the rest of it doesn't know them.
    pub renamed: Vec<String>,
}

pub fn alter(old: &Table, a: &ast::AlterTable, schema: &str, cx: &mut Context) -> Result<Altered> {
    let mut x = Altered { table: old.as_written().into_owned(), copy: false, from: vec![], auto_increment: None, new_keys: vec![], renamed: vec![] };
    x.table.version += 1;
    x.table.stats = None;
    let clustered = old.clustered().id;
    let mut indexes = Vec::new();
    for action in &a.actions {
        match action {
            A::AddColumn { column, position } => {
                add_column(&mut x, column, position.as_ref(), cx)?;
                let name = &column.name;
                if column.primary {
                    indexes.push(ddl::own_index(name, ast::IndexKind::Primary));
                }
                if column.unique {
                    indexes.push(ddl::own_index(name, ast::IndexKind::Unique));
                }
            }
            A::ChangeColumn { old: name, column, position } => {
                change_column(&mut x, &name.name, column, position.as_ref(), cx)?;
                if column.unique {
                    indexes.push(ddl::own_index(&column.name, ast::IndexKind::Unique));
                }
                if column.primary {
                    indexes.push(ddl::own_index(&column.name, ast::IndexKind::Primary));
                }
            }
            A::DropColumn(name) => drop_column(&mut x, &name.name)?,
            A::RenameColumn { old: name, new } => {
                let at = place(&x.table, &name.name)?;
                ddl::not_used(&x.table, &name.name)?;
                if x.table.columns.iter().enumerate().any(|(n, c)| n != at && same_name(&c.name, &new.name)) {
                    return Err(Error::new(1060, format!("Duplicate column name '{}'", new.name)));
                }
                x.table.columns[at].name = new.name.clone();
                x.renamed.push(new.name.clone());
            }
            A::SetDefault { column, default } => {
                let at = x.place(&column.name)?;
                let c = &mut x.table.columns[at];
                if c.generated.is_some() {
                    return Err(Error::new(1221, "Incorrect usage of DEFAULT and generated column"));
                }
                let ty = c.ty.to_type()?;
                // (A literal is one in parentheses too, and only here: `a INT DEFAULT (1)` is an expression. BINARY's stays one, as what fills it up
                // isn't text.)
                let plain = match default {
                    ast::ColumnDefault::Expr(e) if matches!(e.kind, ast::ExprKind::Literal(_)) && !(ty.kind == Kind::Char && ty.is_binary()) => Some(ast::ColumnDefault::Value(e.clone())),
                    _ => None,
                };
                c.default = Some(ddl::default(plain.as_ref().unwrap_or(default), &ty, &c.name, c.nullable, cx)?);
            }
            A::DropDefault(name) => {
                let at = x.place(&name.name)?;
                x.table.columns[at].default = None;
            }
            A::SetVisible { column, visible } => {
                let at = x.place(&column.name)?;
                x.table.columns[at].invisible = !visible;
            }

            // Indexes come after the columns they are of, wherever they were written.
            A::AddIndex(i) => indexes.push(i.clone()),
            A::DropPrimaryKey => match x.table.indexes.iter().position(|i| i.kind == IndexKind::Primary) {
                Some(at) => drop(x.table.indexes.remove(at)),
                None => return Err(cannot_drop("PRIMARY")),
            },
            A::DropIndex(name) => drop_index(&mut x.table, &name.name)?,
            A::RenameIndex { old: name, new } => {
                if x.table.index(&new.name).is_some() {
                    return Err(Error::new(1061, format!("Duplicate key name '{}'", new.name)));
                }
                let t = &x.table;
                let Some(i) = x.table.indexes.iter().position(|i| i.kind != IndexKind::Hidden && same_name(&i.name, &name.name)) else {
                    return Err(Error::new(1176, format!("Key '{}' doesn't exist in table '{}'", name.name, t.name)));
                };
                x.table.indexes[i].name = new.name.clone();
            }
            A::AlterIndex { name, visible } => {
                let Some(i) = x.table.indexes.iter().position(|i| i.kind != IndexKind::Hidden && same_name(&i.name, &name.name)) else {
                    return Err(Error::new(1176, format!("Key '{}' doesn't exist in table '{}'", name.name, x.table.name)));
                };
                if !visible && i == 0 {
                    return Err(Error::new(3522, "A primary key index cannot be invisible"));
                }
                x.table.indexes[i].invisible = !visible;
            }

            A::AddForeignKey(f) => {
                let name = ddl::add_foreign_key(&mut x.table, f, Some(schema))?;
                x.new_keys.push(name);
            }
            A::DropForeignKey(name) => {
                let Some(at) = x.table.foreign_keys.iter().position(|f| same_name(&f.name, &name.name)) else { return Err(cannot_drop(&name.name)) };
                x.table.foreign_keys.remove(at);
            }
            A::AddCheck(c) => {
                ddl::add_check(&mut x.table, c)?;
                // The rows there are have to pass it.
                x.copy |= c.enforced != Some(false);
            }
            A::DropCheck(name) => drop_check(&mut x.table, &name.name)?,
            A::DropConstraint(name) => {
                let t = &mut x.table;
                if let Some(at) = t.foreign_keys.iter().position(|f| same_name(&f.name, &name.name)) {
                    t.foreign_keys.remove(at);
                } else if t.checks.iter().any(|c| same_name(&c.name, &name.name)) {
                    drop_check(t, &name.name)?;
                } else if t.index(&name.name).is_some_and(|i| i.kind != IndexKind::Plain) {
                    drop_index(t, &name.name)?;
                } else {
                    return Err(Error::new(3940, format!("Constraint '{}' does not exist.", name.name)));
                }
            }
            A::AlterCheck { name, enforced } => {
                let Some(c) = x.table.checks.iter_mut().find(|c| same_name(&c.name, &name.name)) else {
                    return Err(Error::new(3821, format!("Check constraint '{}' is not found in the table.", name.name)));
                };
                x.copy |= *enforced && !c.enforced;
                c.enforced = *enforced;
            }

            // Which one it is to be is known where the rights were asked about.
            A::Rename(to) => ddl::check_name(&to.name.name)?,
            A::Options(list) => {
                let own = Collation::by_id(x.table.collation).unwrap_or(Collation::DEFAULT);
                let comment = std::mem::take(&mut x.table.comment);
                let before = std::mem::take(&mut x.table.options);
                x.table.collation = ddl::options(&mut x.table, list, own, cx.env)?.id();
                if !list.iter().any(|o| matches!(o, ast::TableOption::Comment(_))) {
                    x.table.comment = comment;
                }
                let kept: Vec<_> = before.into_iter().filter(|(n, _)| !x.table.options.iter().any(|(m, _)| m == n)).collect();
                x.table.options.splice(0..0, kept);
                x.auto_increment = ddl::auto_increment_option(list).or(x.auto_increment);
            }
            A::ConvertCharset { charset, collate } => convert(&mut x, charset.as_ref(), collate.as_ref(), cx)?,

            // Rows have the order of their key, whatever is asked; and nothing is kept in files.
            A::OrderBy(_) | A::Force | A::EnableKeys | A::DisableKeys => {}
            A::DiscardTablespace | A::ImportTablespace | A::SecondaryLoad | A::SecondaryUnload => return Err(Error::unsupported("tablespaces and secondary engines")),
            // The new one comes when the columns are what they will be.
            A::RemovePartitioning if old.partitioning.is_none() => return Err(crate::partitions::not_managed()),
            A::PartitionBy(_) | A::RemovePartitioning => {
                x.table.partitioning = None;
                x.copy = true;
            }
            A::AddPartitions(_) | A::AddPartitionCount(_) | A::DropPartitions(_)
            | A::CoalescePartitions(_) | A::ReorganizePartitions { .. } | A::ExchangePartition { .. } | A::Partitions { .. } => {
                return Err(Error::unsupported("a change of partitions beside others"));
            }
        }
    }
    if indexes.iter().any(|i| i.kind == ast::IndexKind::Primary) && x.table.indexes.iter().any(|i| i.kind == IndexKind::Primary) {
        return Err(Error::new(1068, "Multiple primary key defined"));
    }
    for i in &indexes {
        ddl::add_index(&mut x.table, i)?;
    }
    // The rows move when the index that keeps them is gone, or a primary key is there to.
    let t = &mut x.table;
    let keeps = t.indexes.iter().any(|i| i.id == clustered && ddl::is_whole(t, i));
    let primary = t.indexes.iter().any(|i| i.kind == IndexKind::Primary && i.id != clustered);
    if !keeps || primary {
        t.indexes.retain(|i| i.kind != IndexKind::Hidden);
        ddl::cluster(t);
        x.copy = true;
    }
    ddl::sort_indexes(t);
    t.tidy_parts();
    ddl::check_columns(t)?;
    // The rows there are haven't got the values of a new part.
    x.copy |= t.columns.iter().any(|c| c.is_part() && c.id >= old.next_column);
    x.copy |= a.algorithm == Some(ast::AlterAlgorithm::Copy);
    if x.copy {
        // No row has them after the copy.
        t.dropped.clear();
        t.columns.iter_mut().for_each(|c| c.absent = None);
    }
    x.table = std::mem::replace(&mut x.table, Table::NONE).divided(Some((old, x.copy)))?;
    Ok(x)
}

fn cannot_drop(name: &str) -> Error {
    Error::new(1091, format!("Can't DROP '{name}'; check that column/key exists"))
}

impl Altered {
    fn place(&self, name: &str) -> Result<usize> {
        if self.renamed.iter().any(|r| same_name(r, name)) {
            return Err(Error::new(1054, format!("Unknown column '{name}' in '{}'", self.table.name)));
        }
        place(&self.table, name)
    }
}

fn place(t: &Table, name: &str) -> Result<usize> {
    t.columns.iter().position(|c| same_name(&c.name, name)).ok_or_else(|| Error::new(1054, format!("Unknown column '{name}' in '{}'", t.name)))
}

/// Where a column goes: the place `position` says, or `otherwise`.
fn slot(t: &Table, position: Option<&ColumnPosition>, otherwise: usize) -> Result<usize> {
    Ok(match position {
        None => otherwise.min(t.columns.len()),
        Some(ColumnPosition::First) => 0,
        Some(ColumnPosition::After(c)) => place(t, &c.name)? + 1,
    })
}

fn add_column(x: &mut Altered, d: &ast::ColumnDef, position: Option<&ColumnPosition>, cx: &mut Context) -> Result<()> {
    if x.table.column(&d.name.name).is_some() {
        return Err(Error::new(1060, format!("Duplicate column name '{}'", d.name.name)));
    }
    let table = Collation::by_id(x.table.collation).unwrap_or(Collation::DEFAULT);
    let mut c = ddl::column(d, x.table.next_column, table, cx)?;
    x.table.next_column += 1;
    let ty = c.ty.to_type()?;
    match &c.default {
        // Each row has a value of its own.
        _ if c.auto_increment || c.generated.is_some() || matches!(c.default, Some(DefaultValue::Expr(_))) => x.copy = true,
        Some(DefaultValue::Null) => {}
        None if c.nullable => {}
        // The zero date that the rows get may be refused, if there are any.
        None if matches!(ty.kind, Kind::Date | Kind::DateTime) && cx.env.mode.no_zero_date => x.copy = true,
        _ => {
            let v = ddl::first_value(&c, &ty, cx.env)?;
            let mut bytes = Vec::new();
            codec::encode(&[v], &[ty], &mut bytes);
            c.absent = Some(bytes);
        }
    }
    let at = slot(&x.table, position, x.table.columns.len())?;
    x.table.columns.insert(at, c);
    for c in &d.checks {
        ddl::add_check(&mut x.table, c)?;
        x.copy = true;
    }
    Ok(())
}

/// A stored value of the first type is one of the second, byte for byte, and its keys are too.
pub fn same_storage(a: &Type, b: &Type) -> bool {
    let grows = match a.kind {
        Kind::VarChar => b.length >= a.length,
        Kind::Enum | Kind::Set => match (&a.members, &b.members) {
            // A SET's or an ENUM's number keeps its meaning while new members go to the end, and its width.
            (Some(m), Some(n)) => n.starts_with(m) && (a.kind == Kind::Enum || m.len().div_ceil(8) == n.len().div_ceil(8)),
            _ => false,
        },
        Kind::Char | Kind::Decimal | Kind::Bit => a.length == b.length,
        _ => true,
    };
    a.kind == b.kind && a.unsigned == b.unsigned && a.scale == b.scale && a.collation == b.collation && grows
}

fn change_column(x: &mut Altered, name: &str, d: &ast::ColumnDef, position: Option<&ColumnPosition>, cx: &mut Context) -> Result<()> {
    let at = place(&x.table, name)?;
    if x.table.columns.iter().enumerate().any(|(n, c)| n != at && same_name(&c.name, &d.name.name)) {
        return Err(Error::new(1060, format!("Duplicate column name '{}'", d.name.name)));
    }
    if !same_name(name, &d.name.name) {
        ddl::not_used(&x.table, name)?;
    }
    let table = Collation::by_id(x.table.collation).unwrap_or(Collation::DEFAULT);
    let old = x.table.columns.remove(at);
    let mut c = ddl::column(d, old.id, table, cx)?;
    // A primary key's columns take no NULL, said or not.
    let in_primary = x.table.indexes.iter().any(|i| i.kind == IndexKind::Primary && i.parts.iter().any(|p| p.column == old.id));
    if in_primary && c.nullable {
        if d.nullable == Some(true) {
            return Err(Error::new(1171, "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, use UNIQUE instead"));
        }
        c.nullable = false;
        c.default = c.default.filter(|d| *d != DefaultValue::Null);
    }
    let (before, after) = (old.ty.to_type()?, c.ty.to_type()?);
    // Without an index a collation is only how the text is read.
    let indexed = x.table.indexes.iter().any(|i| i.parts.iter().any(|p| p.column == old.id)) || ddl::not_used(&x.table, name).is_err();
    let read = if before.charset() == after.charset() && !indexed { Type { collation: before.collation, ..after.clone() } } else { after.clone() };
    let stays = same_storage(&before, &read) && (c.nullable || !old.nullable) && c.generated == old.generated && c.auto_increment == old.auto_increment;
    if stays {
        c.absent = old.absent.clone();
    } else {
        c.id = x.table.next_column;
        x.table.next_column += 1;
        x.from.push((c.id, old.id));
        x.copy = true;
        let parts = x.table.indexes.iter_mut().flat_map(|i| &mut i.parts);
        parts.filter(|p| p.column == old.id).for_each(|p| p.column = c.id);
        let keys = x.table.foreign_keys.iter_mut().flat_map(|f| &mut f.columns);
        keys.filter(|k| **k == old.id).for_each(|k| *k = c.id);
    }
    let to = slot(&x.table, position, at)?;
    x.table.columns.insert(to, c);
    for c in &d.checks {
        ddl::add_check(&mut x.table, c)?;
        x.copy = true;
    }
    Ok(())
}

fn drop_column(x: &mut Altered, name: &str) -> Result<()> {
    let t = &mut x.table;
    let Some(at) = t.columns.iter().position(|c| same_name(&c.name, name)) else { return Err(cannot_drop(name)) };
    ddl::not_used(t, name)?;
    if t.columns.iter().filter(|c| !c.is_part()).count() == 1 {
        return Err(Error::new(1090, "You can't delete all columns with ALTER TABLE; use DROP TABLE instead"));
    }
    let c = t.columns.remove(at);
    if let Some(f) = t.foreign_keys.iter().find(|f| f.columns.contains(&c.id)) {
        return Err(Error::new(1828, format!("Cannot drop column '{name}': needed in a foreign key constraint '{}'", f.name)));
    }
    // It leaves its indexes, and an index of nothing goes. The rows' own index is another matter.
    // (There may be none: the same ALTER has dropped the primary key.)
    let clustered = t.indexes.first().map(|i| i.id);
    let hit = t.indexes.first().is_some_and(|i| i.parts.iter().any(|p| p.column == c.id));
    let mut changed = Vec::new();
    for i in &mut t.indexes {
        let before = i.parts.len();
        i.parts.retain(|p| p.column != c.id);
        if i.parts.len() != before && !i.parts.is_empty() {
            changed.push(i.id);
        }
    }
    t.indexes.retain(|i| !i.parts.is_empty() || i.kind == IndexKind::Hidden);
    // Entries without the part are other entries, and rows without it have another key.
    for i in t.indexes.iter_mut().filter(|i| changed.contains(&i.id)) {
        i.id = t.next_index;
        t.next_index += 1;
    }
    x.copy |= hit || clustered.is_some_and(|i| changed.contains(&i));
    t.dropped.push((c.id, c.ty));
    Ok(())
}

pub fn drop_index(t: &mut Table, name: &str) -> Result<()> {
    let Some(at) = t.indexes.iter().position(|i| i.kind != IndexKind::Hidden && same_name(&i.name, name)) else { return Err(cannot_drop(name)) };
    let gone = t.indexes.remove(at);
    t.tidy_parts();
    // A foreign key needs an index of its columns; another one may do.
    for f in &t.foreign_keys {
        if crate::family::index_for(t, &f.columns).is_none() {
            return Err(Error::new(1553, format!("Cannot drop index '{}': needed in a foreign key constraint", gone.name)));
        }
    }
    Ok(())
}

fn drop_check(t: &mut Table, name: &str) -> Result<()> {
    let Some(at) = t.checks.iter().position(|c| same_name(&c.name, name)) else {
        return Err(Error::new(3821, format!("Check constraint '{name}' is not found in the table.")));
    };
    t.checks.remove(at);
    Ok(())
}

/// `CONVERT TO CHARACTER SET`: every text column, and the default for new ones.
fn convert(x: &mut Altered, charset: Option<&ast::Ident>, collate: Option<&ast::Ident>, cx: &mut Context) -> Result<()> {
    let to = match (charset, collate) {
        (_, Some(c)) => crate::typing::collation(&c.name, cx.env)?,
        (Some(c), None) => Collation::default_of(crate::typing::defined_charset(&c.name, cx.env)?),
        (None, None) => cx.collation,
    };
    x.table.collation = to.id();
    for c in &mut x.table.columns {
        let ty = c.ty.to_type()?;
        let textual = ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set);
        if !textual {
            continue;
        }
        if ty.collation == to {
            continue;
        }
        if ty.kind == Kind::Enum || ty.kind == Kind::Set {
            let members = ty.members.iter().flat_map(|m| m.iter()).map(|m| ty.charset().convert(m, to.charset()).0).collect();
            c.ty.members = members;
        }
        c.ty.collation = to.id();
        let id = x.table.next_column;
        x.table.next_column += 1;
        x.from.push((id, c.id));
        x.table.indexes.iter_mut().flat_map(|i| &mut i.parts).filter(|p| p.column == c.id).for_each(|p| p.column = id);
        x.table.foreign_keys.iter_mut().flat_map(|f| &mut f.columns).filter(|k| **k == c.id).for_each(|k| *k = id);
        c.id = id;
        x.copy = true;
    }
    Ok(())
}

/// The column of the old row that a new column's values come from.
pub fn source<'a>(x: &Altered, old: &'a Table, c: &Column) -> Option<&'a Column> {
    // One changed twice came from what it was before the first.
    let mut id = c.id;
    while let Some((_, from)) = x.from.iter().find(|(to, _)| *to == id) {
        id = *from;
    }
    old.column_by_id(id)
}

/// A NULL in a column that takes none any more.
pub fn invalid_null() -> Error {
    Error::new(1138, "Invalid use of NULL value")
}

