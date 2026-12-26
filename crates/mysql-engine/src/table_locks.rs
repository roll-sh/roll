//! LOCK TABLES, UNLOCK TABLES and FLUSH TABLES … WITH READ LOCK: a session's own locks on tables, which
//! last from statement to statement. They are [`crate::names`]' locks, held by the session.
//!
//! While it has some, it has no others: a statement may use a table only by a name (its own or an
//! alias) that was locked, and write only where that was locked for writing.

use crate::names::{Held, Mode, Name};
use crate::session::Session;
use crate::catalog::Relation;
use crate::error::from_parser;
use crate::walk;
use mysql_parser::ast::{self, StatementKind as S};
use mysql_types::{Error, Result};
use std::collections::{BTreeMap, HashSet};

/// The name of all tables together: who writes any holds it, and FLUSH TABLES WITH READ LOCK waits
/// for them and keeps them out. (MySQL lets a transaction that wrote and is idle go on; here it is
/// waited for, so what is read under the lock is all committed.)
pub fn everything() -> Name {
    Name { schema: String::new(), name: String::new() }
}

struct Locked {
    table: Name,
    alias: String,
    write: bool,
}

#[derive(Default)]
pub struct TableLocks {
    tables: Vec<Locked>,
    /// One for each table, however many names it has here.
    held: Vec<Held>,
    all: Option<Held>,
}

impl TableLocks {
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty() && self.all.is_none()
    }

    pub fn len(&self) -> usize {
        self.tables.len() + self.held.len()
    }

    /// Nothing may be written: FLUSH TABLES WITH READ LOCK.
    pub fn frozen(&self) -> bool {
        self.all.is_some()
    }

    /// LOCK TABLES' go. (The lock on all tables stays until UNLOCK TABLES: a dump takes it, begins its
    /// transaction and only then lets the others write again.)
    pub fn release_tables(&mut self) {
        self.tables.clear();
        self.held.clear();
    }

    /// The session has the table already: a statement needs no lock of its own on it.
    pub fn covers(&self, table: &Name) -> bool {
        self.tables.iter().any(|l| l.table == *table)
    }

    /// Whether a statement may use a table by this name. 1100 and 1099.
    pub fn check(&self, table: &Name, alias: &str, write: bool) -> Result<()> {
        if write && self.all.is_some() {
            return Err(conflicting());
        }
        if self.tables.is_empty() {
            return Ok(());
        }
        let mut its = self.tables.iter().filter(|l| l.table == *table && l.alias == alias).peekable();
        if its.peek().is_none() {
            return Err(Error::new(1100, format!("Table '{alias}' was not locked with LOCK TABLES")));
        }
        if write && !its.any(|l| l.write) {
            return Err(only_read(alias));
        }
        Ok(())
    }

    /// Whether DDL may change it, whatever it was called when it was locked.
    fn check_definition(&self, table: &Name) -> Result<()> {
        if self.all.is_some() {
            return Err(conflicting());
        }
        match self.tables.iter().filter(|l| l.table == *table).map(|l| l.write).max() {
            _ if self.tables.is_empty() => Ok(()),
            None => Err(Error::new(1100, format!("Table '{}' was not locked with LOCK TABLES", table.name))),
            Some(false) => Err(only_read(&table.name)),
            Some(true) => Ok(()),
        }
    }

    fn forget(&mut self, table: &Name) {
        self.tables.retain(|l| l.table != *table);
        self.held.retain(|h| h.name() != table);
    }
}

pub fn conflicting() -> Error {
    Error::new(1223, "Can't execute the query because you have a conflicting read lock")
}

fn only_read(alias: &str) -> Error {
    Error::new(1099, format!("Table '{alias}' was locked with a READ lock and can't be updated"))
}

/// The most names one LOCK TABLES may give.
const MOST: usize = 50_000;

impl Session {
    pub(crate) async fn lock_tables(&mut self, list: &[ast::TableLock]) -> Result<()> {
        if list.len() > MOST {
            return Err(Error::new(1116, format!("Too many tables; LOCK TABLES takes at most {MOST}")));
        }
        let mut wanted = Vec::with_capacity(list.len());
        let mut names = HashSet::with_capacity(list.len());
        for l in list {
            let table = self.full_name(&l.table)?;
            let alias = l.alias.as_ref().map_or(&table.name, |a| &a.name).clone();
            if !names.insert((table.schema.clone(), alias.clone())) {
                return Err(Error::new(1066, format!("Not unique table/alias: '{alias}'")));
            }
            let write = l.kind == ast::TableLockKind::Write;
            if write {
                self.may_write()?;
            }
            wanted.push(Locked { table, alias, write });
        }
        self.take(wanted).await
    }

    /// Lock these instead of what was locked before.
    async fn take(&mut self, mut wanted: Vec<Locked>) -> Result<()> {
        if self.locked.all.is_some() && wanted.iter().any(|l| l.write) {
            return Err(conflicting());
        }
        self.commit().await?;
        self.locked.release_tables();
        // A view brings the tables it is made of, by their own names.
        let mut names: HashSet<(Name, String)> = wanted.iter().map(|l| (l.table.clone(), l.alias.clone())).collect();
        let mut at = 0;
        while let Some(l) = wanted.get(at) {
            at += 1;
            let write = l.write;
            let missing = || Error::new(1146, format!("Table '{}.{}' doesn't exist", l.table.schema, l.table.name));
            if crate::info::is_system(&l.table.schema) {
                if !crate::info::exists(&l.table) {
                    return Err(missing());
                }
                continue;
            }
            let Some(relation) = self.engine.catalog.relation(&l.table.schema, &l.table.name).await? else { return Err(missing()) };
            let Relation::View(v) = &*relation else { continue };
            for table in tables_of(&v.query)? {
                let alias = table.name.clone();
                if names.insert((table.clone(), alias.clone())) {
                    wanted.push(Locked { table, alias, write });
                }
            }
        }
        // In the names' order, whatever was written: two sessions can't wait for each other.
        let mut modes = BTreeMap::new();
        for l in wanted.iter().filter(|l| !crate::info::is_system(&l.table.schema)) {
            let mode = modes.entry(l.table.clone()).or_insert(Mode::Read);
            if l.write {
                *mode = Mode::Alone;
            }
        }
        let mut held = Vec::with_capacity(modes.len());
        for (n, mode) in modes {
            let lock = self.lock_name(n.clone(), mode).await?;
            if self.engine.catalog.relation(&n.schema, &n.name).await?.is_none() {
                return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name)));
            }
            held.push(lock);
        }
        (self.locked.tables, self.locked.held) = (wanted, held);
        Ok(())
    }

    pub(crate) async fn unlock_tables(&mut self) -> Result<()> {
        // It ends a transaction only if tables were locked with LOCK TABLES.
        if !self.locked.tables.is_empty() {
            self.commit().await?;
        }
        self.locked = TableLocks::default();
        Ok(())
    }

    pub(crate) async fn flush(&mut self, what: &[ast::Flush]) -> Result<()> {
        for f in what {
            match f {
                ast::Flush::Tables { tables, lock: Some(ast::FlushLock::ReadLock) } if tables.is_empty() => {
                    self.commit().await?;
                    self.locked.release_tables();
                    self.locked.all = Some(self.lock_name(everything(), Mode::Read).await?);
                }
                ast::Flush::Tables { tables, lock: Some(ast::FlushLock::ReadLock) } => {
                    let wanted = tables.iter().map(|t| {
                        let table = self.full_name(t)?;
                        Ok(Locked { alias: table.name.clone(), table, write: false })
                    }).collect::<Result<_>>()?;
                    self.take(wanted).await?;
                }
                ast::Flush::Tables { lock: Some(ast::FlushLock::ForExport), .. } => return Err(Error::unsupported("FLUSH TABLES ... FOR EXPORT")),
                ast::Flush::Status => self.counts.flush(),
                // There is nothing cached here that a user could want written or read again.
                _ => {}
            }
        }
        Ok(())
    }

    /// Whether DDL may do what it says to the tables it names, while tables are locked.
    pub(crate) fn may_define(&self, s: &S) -> Result<()> {
        if self.locked.is_empty() {
            return Ok(());
        }
        let names: Vec<&ast::ObjectName> = match s {
            S::CreateTable(c) => vec![&c.name],
            S::AlterTable(a) => vec![&a.name],
            S::DropTable { names, .. } | S::DropView { names, .. } => names.iter().collect(),
            S::TruncateTable(n) => vec![n],
            S::CreateIndex(c) => vec![&c.table],
            S::DropIndex { table, .. } => vec![table],
            S::CreateView(v) | S::AlterView(v) => vec![&v.name],
            S::RenameTable(pairs) => pairs.iter().map(|(from, _)| from).collect(),
            _ if self.locked.all.is_some() => return Err(conflicting()),
            _ => return Err(Error::new(1192, "Can't execute the given command because you have active locked tables or an active transaction")),
        };
        names.into_iter().try_for_each(|n| self.locked.check_definition(&self.full_name(n)?))
    }

    /// What was dropped isn't locked any more, and what has a new name is locked by that.
    pub(crate) async fn defined(&mut self, s: &S) -> Result<()> {
        if self.locked.tables.is_empty() {
            return Ok(());
        }
        if let S::RenameTable(pairs) = s {
            for (from, to) in pairs {
                let (from, to) = (self.full_name(from)?, self.full_name(to)?);
                let held = self.lock_name(to.clone(), Mode::Alone).await?;
                self.locked.held.retain(|h| *h.name() != from);
                self.locked.held.push(held);
                for l in self.locked.tables.iter_mut().filter(|l| l.table == from) {
                    if l.alias == from.name {
                        l.alias = to.name.clone();
                    }
                    l.table = to.clone();
                }
            }
        }
        if let S::DropTable { names, .. } | S::DropView { names, .. } = s {
            for n in names {
                let n = self.full_name(n)?;
                self.locked.forget(&n);
            }
        }
        Ok(())
    }
}

/// The tables a view's text names. (It names each in full.)
fn tables_of(view: &str) -> Result<Vec<Name>> {
    struct Tables(Vec<Name>);
    impl walk::Names for Tables {
        fn column(&mut self, _: &mut ast::ColumnName) {}
        fn table(&mut self, t: &mut ast::NamedTable) {
            // One without a schema is a common table expression.
            if let Some(s) = &t.name.schema {
                self.0.push(Name { schema: s.name.clone(), name: t.name.name.name.clone() });
            }
        }
        fn items(&mut self, _: &mut Vec<ast::SelectItem>) {}
        fn join(&mut self, _: &mut ast::Join) {}
    }
    let mut parsed = mysql_parser::parse(view.as_bytes(), &Default::default()).map_err(from_parser)?;
    let mut found = Tables(Vec::new());
    if let S::Query(q) = &mut parsed.statement.kind {
        walk::names(q, &mut found);
    }
    Ok(found.0)
}
