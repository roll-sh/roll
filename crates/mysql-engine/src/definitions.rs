//! CREATE, DROP, TRUNCATE and RENAME: each a change of the catalog that is there whole or not at all.
//!
//! Names are locked before anything is looked at, in their order, so that two statements never
//! wait for each other.

use crate::api::Done;
use crate::catalog::{IndexKind, Relation, Schema, Table, View};
use crate::ddl;
use crate::error::from_store;
use crate::names::{Held, Mode, Name};
use crate::rows::Rows;
use crate::session::{Session, now_micros, unknown_database};
use kv_store::{DuplicateLock, Inserted, LockMode, ScanOptions};
use mysql_parser::ast::{self, DatabaseOption, StatementKind as S};
use mysql_types::error::Level;
use mysql_types::{Collation, Error, Result, Value, value};

/// Schemas the server has of its own.
const OWN: [&str; 4] = ["information_schema", "performance_schema", "mysql", "sys"];

impl Session {
    pub(crate) async fn define(&mut self, s: &ast::Statement, _text: &[u8], more: bool) -> Result<Done> {
        let affected = match &s.kind {
            S::CreateDatabase { if_not_exists, name, options } => self.create_schema(&name.name, options, *if_not_exists).await?,
            S::AlterDatabase { name, options } => self.alter_schema(name.as_ref(), options).await?,
            S::DropDatabase { if_exists, name } => self.drop_schema(&name.name, *if_exists).await?,
            S::CreateTable(c) => self.create_table(c).await?,
            S::DropTable { temporary, if_exists, names, .. } => self.drop_relations(names, *if_exists, *temporary, false).await?,
            S::DropView { if_exists, names, .. } => self.drop_relations(names, *if_exists, false, true).await?,
            S::TruncateTable(name) => self.truncate(name).await?,
            S::RenameTable(pairs) => self.rename(pairs).await?,
            S::CreateIndex(c) => self.create_index(c).await?,
            S::DropIndex { name, table, .. } => self.drop_index(&name.name, table).await?,
            S::CreateView(v) => self.create_view(v).await?,
            S::AlterTable(_) => return Err(Error::unsupported("ALTER TABLE")),
            S::AlterView(_) => return Err(Error::unsupported("ALTER VIEW")),
            _ => unreachable!("a definition"),
        };
        Ok(Done { affected_rows: affected, ..self.done(more) })
    }

    pub(crate) fn full_name(&self, n: &ast::ObjectName) -> Result<Name> {
        let schema = match (&n.schema, &self.database) {
            (Some(s), _) => s.name.clone(),
            (None, Some(d)) => d.clone(),
            (None, None) => return Err(Error::new(1046, "No database selected")),
        };
        Ok(Name { schema, name: n.name.name.clone() })
    }

    /// Names to define, locked: their schemas so that they stay, and they themselves alone.
    async fn lock_names(&self, names: &[Name]) -> Result<Vec<Held>> {
        let mut all: Vec<(Name, Mode)> = names.iter().map(|n| (n.clone(), Mode::Alone)).collect();
        all.extend(names.iter().map(|n| (Name { schema: n.schema.clone(), name: String::new() }, Mode::Use)));
        all.sort();
        all.dedup();
        let mut held = Vec::with_capacity(all.len());
        for (n, mode) in all {
            if OWN.iter().any(|o| o.eq_ignore_ascii_case(&n.schema)) {
                return Err(Error::new(1044, format!("Access denied for user '{}'@'%' to database '{}'", self.login.user, n.schema)));
            }
            held.push(self.lock_name(n, mode).await?);
        }
        Ok(held)
    }

    async fn schema(&self, name: &str) -> Result<std::sync::Arc<Schema>> {
        self.engine.catalog.schema(name).await?.ok_or_else(|| unknown_database(name))
    }

    /// The base table of a locked name.
    async fn base_table(&self, n: &Name) -> Result<Table> {
        self.schema(&n.schema).await?;
        match self.engine.catalog.relation(&n.schema, &n.name).await?.as_deref() {
            Some(Relation::Table(t)) => Ok(t.clone()),
            Some(Relation::View(_)) => Err(Error::new(1347, format!("'{}.{}' is not BASE TABLE", n.schema, n.name))),
            Some(Relation::Made(..)) | None => Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name))),
        }
    }

    // -- databases

    async fn create_schema(&mut self, name: &str, options: &[DatabaseOption], if_not_exists: bool) -> Result<u64> {
        ddl::check_name(name).map_err(|e| if e.code == 1103 { Error::new(1102, format!("Incorrect database name '{name}'")) } else { e })?;
        if name.contains('/') || OWN.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            return Err(Error::new(1044, format!("Access denied for user '{}'@'%' to database '{name}'", self.login.user)));
        }
        let _held = self.lock_name(Name { schema: name.into(), name: String::new() }, Mode::Alone).await?;
        if self.engine.catalog.schema(name).await?.is_some() {
            let e = Error::new(1007, format!("Can't create database '{name}'; database exists"));
            if !if_not_exists {
                return Err(e);
            }
            self.warnings.push(Level::Note, e.code, e.message);
            return Ok(1);
        }
        let collation = database_collation(options)?.unwrap_or(self.vars.collation("collation_server"));
        let mut c = self.engine.catalog.change()?;
        c.put_schema(Schema { name: name.into(), collation: collation.id(), read_only: false }).await?;
        c.commit().await?;
        Ok(1)
    }

    async fn alter_schema(&mut self, name: Option<&ast::Ident>, options: &[DatabaseOption]) -> Result<u64> {
        let name = match (name, &self.database) {
            (Some(n), _) => n.name.clone(),
            (None, Some(d)) => d.clone(),
            (None, None) => return Err(Error::new(1046, "No database selected")),
        };
        let _held = self.lock_name(Name { schema: name.clone(), name: String::new() }, Mode::Alone).await?;
        let mut s = (*self.schema(&name).await?).clone();
        if options.iter().any(|o| matches!(o, DatabaseOption::ReadOnly(Some(true)))) {
            return Err(Error::unsupported("READ ONLY = 1"));
        }
        if let Some(c) = database_collation(options)? {
            s.collation = c.id();
        }
        let mut c = self.engine.catalog.change()?;
        c.put_schema(s).await?;
        c.commit().await?;
        Ok(1)
    }

    async fn drop_schema(&mut self, name: &str, if_exists: bool) -> Result<u64> {
        if OWN.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            return Err(Error::new(3552, format!("Access to system schema '{name}' is rejected.")));
        }
        // Nothing new comes into it once its own name is held alone.
        let _held = self.lock_name(Name { schema: name.into(), name: String::new() }, Mode::Alone).await?;
        if self.engine.catalog.schema(name).await?.is_none() {
            let e = Error::new(1008, format!("Can't drop database '{name}'; database doesn't exist"));
            if !if_exists {
                return Err(e);
            }
            self.warnings.push(Level::Note, e.code, e.message);
            return Ok(0);
        }
        let relations = self.engine.catalog.relations(name).await?;
        let mut names = Vec::with_capacity(relations.len());
        for r in &relations {
            names.push(self.lock_name(Name { schema: name.into(), name: r.name().into() }, Mode::Alone).await?);
        }
        let mut c = self.engine.catalog.change()?;
        for r in &relations {
            match r {
                Relation::Table(t) => c.drop_table(t).await?,
                r => c.forget(name, r.name()).await?,
            }
        }
        c.drop_schema(name).await?;
        c.commit().await?;
        if self.database.as_deref() == Some(name) {
            self.database = None;
        }
        Ok(relations.len() as u64)
    }

    // -- tables

    async fn create_table(&mut self, c: &ast::CreateTable) -> Result<u64> {
        if c.temporary {
            return Err(Error::unsupported("CREATE TEMPORARY TABLE"));
        }
        if c.query.is_some() {
            return Err(Error::unsupported("CREATE TABLE ... SELECT"));
        }
        let name = self.full_name(&c.name)?;
        let like = c.like.as_ref().map(|n| self.full_name(n)).transpose()?;
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        let _source = match &like {
            Some(n) => Some(self.lock_name(n.clone(), Mode::Use).await?),
            None => None,
        };
        let schema = self.schema(&name.schema).await?;
        if self.engine.catalog.relation(&name.schema, &name.name).await?.is_some() {
            let e = Error::new(1050, format!("Table '{}' already exists", name.name));
            if !c.if_not_exists {
                return Err(e);
            }
            self.warnings.push(Level::Note, e.code, e.message);
            return Ok(0);
        }
        let now_ms = now_micros() / 1000;
        let mut table = match &like {
            Some(n) => {
                let t = self.base_table(n).await?;
                Table { schema: name.schema.clone(), name: name.name.clone(), version: 1, created_ms: now_ms, stats: None, ..t }
            }
            None => {
                let mut env = self.env();
                let collation = Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT);
                let made = ddl::create_table(&name.schema, c, &mut ddl::Context { env: &mut env, collation, now_ms });
                for w in env.warnings.kept {
                    self.warnings.push(w.level, w.code, w.message);
                }
                made?
            }
        };
        if self.vars.on("sql_require_primary_key") && table.clustered().kind != IndexKind::Primary {
            return Err(Error::new(3750, "Unable to create or change a table without a primary key, when the system variable 'sql_require_primary_key' is set. Add a primary key to the table or unset this variable to avoid this message. Note that tables without a primary key can cause performance problems in row-based replication, so please consult your DBA before changing this setting."));
        }
        let mut change = self.engine.catalog.change()?;
        table.id = change.new_table_id().await?;
        let id = table.id;
        change.put_table(table).await?;
        change.commit().await?;
        let start = c.options.iter().rev().find_map(|o| match o {
            ast::TableOption::AutoIncrement(n) => Some(*n),
            _ => None,
        });
        if let Some(n) = start.filter(|n| *n > 1) {
            self.engine.db.counter(id as u64).await.map_err(from_store)?.set(n);
        }
        Ok(0)
    }

    async fn drop_relations(&mut self, names: &[ast::ObjectName], if_exists: bool, temporary: bool, views: bool) -> Result<u64> {
        if temporary {
            return Err(Error::unsupported("DROP TEMPORARY TABLE"));
        }
        let names = names.iter().map(|n| self.full_name(n)).collect::<Result<Vec<_>>>()?;
        for (n, name) in names.iter().enumerate() {
            if names[..n].contains(name) {
                return Err(Error::new(1066, format!("Not unique table/alias: '{}'", name.name)));
            }
        }
        let _held = self.lock_names(&names).await?;
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for n in &names {
            self.schema(&n.schema).await?;
            match self.engine.catalog.relation(&n.schema, &n.name).await? {
                Some(r) if matches!(&*r, Relation::View(_)) == views => found.push(r),
                Some(_) if views => return Err(Error::new(1347, format!("'{}.{}' is not VIEW", n.schema, n.name))),
                // DROP TABLE doesn't see a view.
                _ => missing.push(format!("{}.{}", n.schema, n.name)),
            }
        }
        if !missing.is_empty() && !if_exists {
            return Err(Error::new(1051, format!("Unknown table '{}'", missing.join(","))));
        }
        for m in missing {
            self.warnings.push(Level::Note, 1051, format!("Unknown table '{m}'"));
        }
        let mut c = self.engine.catalog.change()?;
        for r in &found {
            match &**r {
                Relation::Table(t) => c.drop_table(t).await?,
                Relation::View(v) => c.forget(&v.schema, &v.name).await?,
                Relation::Made(..) => {}
            }
        }
        c.commit().await?;
        Ok(0)
    }

    /// The same definition with a new id: the old rows go as a range, and the counter starts again.
    async fn truncate(&mut self, name: &ast::ObjectName) -> Result<u64> {
        let name = self.full_name(name)?;
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        let old = self.base_table(&name).await?;
        let mut c = self.engine.catalog.change()?;
        c.drop_rows(&old)?;
        let id = c.new_table_id().await?;
        c.put_table(Table { id, version: old.version + 1, stats: None, ..old }).await?;
        c.commit().await?;
        Ok(0)
    }

    /// From left to right, each seeing what those before it made: `RENAME a TO t, b TO a, t TO b`.
    async fn rename(&mut self, pairs: &[(ast::ObjectName, ast::ObjectName)]) -> Result<u64> {
        let pairs = pairs.iter().map(|(a, b)| Ok((self.full_name(a)?, self.full_name(b)?))).collect::<Result<Vec<_>>>()?;
        let mut names: Vec<Name> = pairs.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).collect();
        names.sort();
        names.dedup();
        let _held = self.lock_names(&names).await?;
        let mut there = std::collections::BTreeMap::new();
        for n in &names {
            self.schema(&n.schema).await?;
            there.insert(n.clone(), self.engine.catalog.relation(&n.schema, &n.name).await?.map(|r| (*r).clone()));
        }
        for (from, to) in &pairs {
            ddl::check_name(&to.name)?;
            if there[to].is_some() {
                return Err(Error::new(1050, format!("Table '{}' already exists", to.name)));
            }
            let Some(r) = there.insert(from.clone(), None).flatten() else {
                return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", from.schema, from.name)));
            };
            let r = match r {
                Relation::Table(t) => Relation::Table(Table { schema: to.schema.clone(), name: to.name.clone(), version: t.version + 1, ..t }),
                Relation::View(v) if from.schema == to.schema => Relation::View(View { name: to.name.clone(), version: v.version + 1, ..v }),
                _ => return Err(Error::new(1450, format!("Changing schema from '{}' to '{}' is not allowed.", from.schema, to.schema))),
            };
            there.insert(to.clone(), Some(r));
        }
        let mut c = self.engine.catalog.change()?;
        for (n, r) in there {
            match r {
                None | Some(Relation::Made(..)) => c.forget(&n.schema, &n.name).await?,
                Some(Relation::Table(t)) => c.put_table(t).await?,
                Some(Relation::View(v)) => c.put_view(v).await?,
            }
        }
        c.commit().await?;
        Ok(0)
    }

    // -- indexes

    async fn create_index(&mut self, c: &ast::CreateIndex) -> Result<u64> {
        let name = self.full_name(&c.table)?;
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        let mut t = self.base_table(&name).await?;
        ddl::add_index(&mut t, &c.index)?;
        t.version += 1;
        // The clustered index stays the one it is: only a new table, or a copy, chooses it.
        let mut change = self.engine.catalog.change()?;
        let new = t.indexes.len() - 1;
        self.fill_index(&mut change, &t, new).await?;
        t.stats = None;
        change.put_table(t).await?;
        change.commit().await?;
        Ok(0)
    }

    /// Entries for every row there is. Nobody else has the table, so they need no locks.
    async fn fill_index(&self, change: &mut crate::catalog::store::Change<'_>, t: &Table, index: usize) -> Result<()> {
        let rows = Rows::new(std::sync::Arc::new(t.clone()))?;
        let columns: Vec<usize> = {
            let mut c: Vec<usize> = rows.indexes[index].parts.iter().map(|(at, _)| *at).collect();
            c.sort_unstable();
            c
        };
        let mut scan = change.tx.scan(rows.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        let mut row = vec![Value::Null; t.columns.len()];
        loop {
            let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                return Ok(());
            }
            for (key, stored) in batch.iter() {
                rows.decode(stored, &columns, &mut row)?;
                let (k, v) = rows.entry(index, &row, key)?;
                let lock = DuplicateLock { mode: LockMode::Shared, gap: false };
                match change.tx.insert(&rows.indexes[index].span, k.into(), v.into(), lock).await.map_err(from_store)? {
                    Inserted::Yes => {}
                    Inserted::Duplicate(_) => {
                        let env = self.env();
                        let shown: Vec<String> = rows.indexes[index].parts.iter().map(|(at, p)| {
                            value::text(&row[*at], &p.ty, &env.zone).map_or("NULL".into(), |b| p.ty.charset().decode_lossy(&b).to_string())
                        }).collect();
                        return Err(Error::new(1062, format!("Duplicate entry '{}' for key '{}.{}'", shown.join("-"), t.name, t.indexes[index].name)));
                    }
                }
            }
        }
    }

    async fn drop_index(&mut self, index: &str, table: &ast::ObjectName) -> Result<u64> {
        let name = self.full_name(table)?;
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        let mut t = self.base_table(&name).await?;
        let Some(at) = t.indexes.iter().position(|i| i.kind != IndexKind::Hidden && crate::catalog::same_name(&i.name, index)) else {
            return Err(Error::new(1091, format!("Can't DROP '{index}'; check that column/key exists")));
        };
        if at == 0 {
            return Err(Error::unsupported("dropping the index that keeps a table's rows"));
        }
        let gone = t.indexes.remove(at);
        if let Some(c) = t.auto_increment() {
            if !t.indexes.iter().any(|i| i.parts.first().is_some_and(|p| p.column == c.id)) {
                return Err(Error::new(1075, "Incorrect table definition; there can be only one auto column and it must be defined as a key"));
            }
        }
        t.version += 1;
        let mut c = self.engine.catalog.change()?;
        c.drop_index(t.id, gone.id)?;
        c.put_table(t).await?;
        c.commit().await?;
        Ok(0)
    }

    // -- views

    async fn create_view(&mut self, _v: &ast::CreateView) -> Result<u64> {
        // A view is kept as the server prints it, every name in full: that printer is the parser's,
        // and comes with it.
        Err(Error::unsupported("CREATE VIEW"))
    }
}

fn database_collation(options: &[DatabaseOption]) -> Result<Option<Collation>> {
    let mut charset = None;
    let mut collate = None;
    for o in options {
        match o {
            DatabaseOption::Charset(c) => charset = Some(crate::typing::charset(&c.name)?),
            DatabaseOption::Collate(c) => collate = Some(Collation::by_name(&c.name)?),
            // Everything is encrypted where it's stored, whatever is said here.
            DatabaseOption::Encryption(_) | DatabaseOption::ReadOnly(_) => {}
        }
    }
    match (charset, collate) {
        (Some(cs), Some(c)) if cs != c.charset() => Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", c.name(), cs.name()))),
        (_, Some(c)) => Ok(Some(c)),
        (Some(cs), None) => Ok(Some(Collation::default_of(cs))),
        (None, None) => Ok(None),
    }
}
