//! CREATE, DROP, TRUNCATE and RENAME: each a change of the catalog that is there whole or not at all.
//!
//! Names are locked before anything is looked at, in their order, so that two statements never
//! wait for each other.

use crate::access::rights::new_name;
use crate::walk::deep;
use crate::api::Done;
use crate::catalog::{Event, IndexKind, ProgramKind, Relation, Routine, Schema, Table, View};
use crate::alter::{self, Altered};
use crate::bind::rules::Rules;
use crate::catalog::store::Change;
use crate::ddl;
use crate::error::from_store;
use crate::dml::{self, Writer};
use crate::family::{name_of, parent_of};
use crate::names::{Held, Mode, Name};
use crate::rows::Rows;
use crate::session::{Session, now_micros, unknown_database};
use kv_store::{DuplicateLock, Inserted, LockMode, ScanOptions};
use mysql_parser::ast::{self, DatabaseOption, StatementKind as S};
use crate::exec::Cx;
use mysql_types::{Collation, Error, Result, Value, cast, value};
use std::sync::Arc;

/// Schemas the server has of its own.
const OWN: [&str; 4] = ["information_schema", "performance_schema", "mysql", "sys"];

impl Session {
    pub(crate) async fn define(&mut self, s: &ast::Statement, text: &[u8], more: bool) -> Result<Done> {
        let affected = match &s.kind {
            S::CreateDatabase { if_not_exists, name, options } => self.create_schema(&name.name, options, *if_not_exists).await?,
            S::AlterDatabase { name, options } => self.alter_schema(name.as_ref(), options).await?,
            S::DropDatabase { if_exists, name } => self.drop_schema(&name.name, *if_exists).await?,
            S::CreateTable(c) => {
                let rows = deep(self.create_table(c)).await?;
                let info = if c.query.is_some() { format!("Records: {rows}  Duplicates: 0  Warnings: {}", self.warnings.count) } else { String::new() };
                return Ok(Done { affected_rows: rows, info, ..self.done(more) });
            }
            S::DropTable { temporary, if_exists, names, .. } => self.drop_relations(names, *if_exists, *temporary, false).await?,
            S::DropView { if_exists, names, .. } => self.drop_relations(names, *if_exists, false, true).await?,
            S::TruncateTable(name) => self.truncate(name).await?,
            S::RenameTable(pairs) => self.rename(pairs).await?,
            S::CreateIndex(_) | S::DropIndex { .. } => {
                match &s.kind {
                    S::CreateIndex(c) => self.create_index(c).await?,
                    S::DropIndex { name, table, .. } => self.drop_index(&name.name, table).await?,
                    _ => unreachable!("matched above"),
                };
                let info = format!("Records: 0  Duplicates: 0  Warnings: {}", self.warnings.count);
                return Ok(Done { info, ..self.done(more) });
            }
            S::CreateView(v) => self.create_view(v, false).await?,
            S::AlterView(v) => self.create_view(v, true).await?,
            S::AlterTable(a) => {
                let copied = deep(self.alter_table(a)).await?;
                let info = match &a.actions[..] {
                    [ast::AlterAction::ExchangePartition { .. } | ast::AlterAction::Partitions { what: ast::PartitionTask::Truncate, .. }] => String::new(),
                    _ => format!("Records: {copied}  Duplicates: 0  Warnings: {}", self.warnings.count),
                };
                return Ok(Done { affected_rows: copied, info, ..self.done(more) });
            }
            _ => {
                self.define_program(s, text).await?;
                0
            }
        };
        Ok(Done { affected_rows: affected, ..self.done(more) })
    }

    /// A name of the running statement, as the user was asked about it.
    pub(crate) fn full_name(&self, n: &ast::ObjectName) -> Result<Name> {
        self.named.get(n)
    }

    /// Names to define, locked: their schemas so that they stay, and they themselves alone.
    pub(crate) async fn lock_names(&self, names: &[Name]) -> Result<Vec<Held>> {
        let mut all: Vec<(Name, Mode)> = names.iter().map(|n| (n.clone(), Mode::Alone)).collect();
        all.extend(names.iter().map(|n| (Name { schema: n.schema.clone(), name: String::new() }, Mode::Use)));
        all.sort();
        all.dedup();
        let mut held = Vec::with_capacity(all.len());
        for (n, mode) in all {
            if OWN.iter().any(|o| o.eq_ignore_ascii_case(&n.schema)) {
                return Err(self.rights.no_schema(&n.schema));
            }
            held.push(self.lock_name(n, mode).await?);
        }
        Ok(held)
    }

    /// Names to define with the tables whose foreign keys name them, all locked alone.
    async fn lock_families(&self, named: Vec<Name>) -> Result<(Vec<Name>, Vec<Held>)> {
        loop {
            let all = self.with_children(&named).await?;
            let held = self.lock_names(&all).await?;
            // One may have come before the locks were there; none can now.
            if self.with_children(&named).await? == all {
                return Ok((all, held));
            }
        }
    }

    /// The parents of new foreign keys are those whose REFERENCES was asked for.
    fn asked_about<'f>(&self, child: &Name, keys: impl IntoIterator<Item = &'f crate::catalog::ForeignKey>) -> Result<()> {
        match keys.into_iter().map(parent_of).find(|p| p != child && !self.named.has(p)) {
            None => Ok(()),
            Some(p) => Err(self.rights.no_schema(&p.schema)),
        }
    }

    /// 1831 for the index added last when another is just like it.
    fn warn_of_twins(&mut self, t: &Table) {
        let Some((new, others)) = t.indexes.split_last() else { return };
        self.warn_of_twin(t, new, others);
    }

    fn warn_of_twin(&mut self, t: &Table, new: &crate::catalog::Index, others: &[crate::catalog::Index]) {
        if others.iter().any(|o| o.kind == new.kind && o.parts == new.parts) {
            self.warnings.warn(1831, format!("Duplicate index '{}' defined on the table '{}.{}'. This is deprecated and will be disallowed in a future release.", new.name, t.schema, t.name));
        }
    }

    async fn with_children(&self, names: &[Name]) -> Result<Vec<Name>> {
        let mut all = names.to_vec();
        for n in names {
            all.extend(self.engine.catalog.children(n).await?.iter().cloned());
        }
        all.sort();
        all.dedup();
        Ok(all)
    }

    pub(crate) async fn schema(&self, name: &str) -> Result<std::sync::Arc<Schema>> {
        self.engine.catalog.schema(name).await?.ok_or_else(|| unknown_database(name))
    }

    /// The base table of a locked name.
    pub(crate) async fn base_table(&self, n: &Name) -> Result<Table> {
        if self.temporary.get(n).is_some() {
            return Err(Error::unsupported("changing the definition of a temporary table"));
        }
        self.schema(&n.schema).await?;
        match self.engine.catalog.relation(&n.schema, &n.name).await?.as_deref() {
            Some(Relation::Table(t)) => Ok((**t).clone()),
            Some(Relation::View(_)) => Err(Error::new(1347, format!("'{}.{}' is not BASE TABLE", n.schema, n.name))),
            Some(Relation::Made(..)) | None => Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", n.schema, n.name))),
        }
    }

    // -- databases

    async fn create_schema(&mut self, name: &str, options: &[DatabaseOption], if_not_exists: bool) -> Result<u64> {
        ddl::check_name(name).map_err(|e| if e.code == 1103 { Error::new(1102, format!("Incorrect database name '{name}'")) } else { e })?;
        if name.contains('/') || OWN.iter().any(|o| o.eq_ignore_ascii_case(name)) {
            return Err(self.rights.no_schema(name));
        }
        let _held = self.lock_name(Name { schema: name.into(), name: String::new() }, Mode::Alone).await?;
        if self.engine.catalog.schema(name).await?.is_some() {
            let e = Error::new(1007, format!("Can't create database '{name}'; database exists"));
            if !if_not_exists {
                return Err(e);
            }
            self.remark(e.code, e.message);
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
            self.remark(e.code, e.message);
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
        for r in self.engine.catalog.routines(name).await? {
            c.put_program::<Routine>(r.kind().name(name, &r.name), None).await?;
        }
        for e in self.engine.catalog.events(name).await? {
            c.put_program::<Event>(ProgramKind::Event.name(name, &e.name), None).await?;
        }
        c.drop_schema(name).await?;
        c.commit().await?;
        if self.database.as_deref() == Some(name) {
            self.database = None;
            self.me.database(None);
        }
        Ok(relations.len() as u64)
    }

    // -- tables

    async fn create_table(&mut self, c: &ast::CreateTable) -> Result<u64> {
        if c.duplicates.is_some() {
            return Err(Error::unsupported("CREATE TABLE ... IGNORE or REPLACE SELECT"));
        }
        let name = self.full_name(&c.name)?;
        let like = c.like.as_ref().map(|n| self.full_name(n)).transpose()?;
        // A temporary table is nobody else's: its name needs no lock, and may be another table's too.
        let _held = if c.temporary { vec![] } else { self.lock_names(std::slice::from_ref(&name)).await? };
        if c.temporary && c.partitioning.is_some() {
            return Err(Error::new(1562, "Cannot create temporary table with partitions"));
        }
        if c.temporary && c.elements.iter().any(|e| matches!(e, ast::TableElement::ForeignKey(_))) {
            return Err(Error::new(1215, "Cannot add foreign key constraint"));
        }
        if c.temporary && c.elements.iter().any(|e| matches!(e, ast::TableElement::Index(i) if i.kind == ast::IndexKind::FullText)) {
            return Err(Error::new(1796, "Cannot create FULLTEXT index on temporary InnoDB table"));
        }
        // Parents stay as they are until their child is there.
        let parents: Vec<Name> = c.elements.iter().filter_map(|e| match e {
            ast::TableElement::ForeignKey(f) => Some(self.full_name(&f.references.table)),
            _ => None,
        }).collect::<Result<_>>()?;
        let _parents = self.lock_others(parents, &name).await?;
        let _source = match &like {
            Some(n) => Some(self.lock_name(n.clone(), Mode::Use).await?),
            None => None,
        };
        let schema = self.schema(&name.schema).await?;
        let there = match c.temporary {
            true => self.temporary.get(&name).is_some(),
            false => self.engine.catalog.relation(&name.schema, &name.name).await?.is_some(),
        };
        if there {
            let e = Error::new(1050, format!("Table '{}' already exists", name.name));
            if !c.if_not_exists {
                return Err(e);
            }
            self.remark(e.code, e.message);
            return Ok(0);
        }
        let now_ms = now_micros() / 1000;
        let mut table = match &like {
            Some(n) => {
                let t = match self.temporary.table(n) {
                    Some(t) => t.clone(),
                    None => self.base_table(n).await?,
                };
                let mut t = Table { schema: name.schema.clone(), version: 1, created_ms: now_ms, stats: None, foreign_keys: vec![], triggers: vec![], ..t };
                // The names the server made for its checks are made again.
                for (n, c) in t.checks.iter_mut().enumerate() {
                    c.name = format!("{}_chk_{}", name.name, n + 1);
                }
                t.name = name.name.clone();
                if c.temporary && t.partitioning.is_some() {
                    return Err(Error::new(1562, "Cannot create temporary table with partitions"));
                }
                t
            }
            None => {
                let mut env = self.env();
                let collation = Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT);
                // `CREATE TABLE … SELECT`: what the query answers are columns too.
                let answers = match &c.query {
                    Some(q) => {
                        let columns = self.bind_view(&env, q, crate::bind::Naming::Read).await?.0;
                        self.statement_ended(&Ok(())).await?;
                        columns
                    }
                    None => vec![],
                };
                let made = ddl::create_table_with(&name.schema, c, &answers, &mut ddl::Context { env: &mut env, collation, now_ms });
                for w in env.warnings.kept {
                    self.warnings.push(w.level, w.code, w.message);
                }
                let made = made?;
                for (n, i) in made.indexes.iter().enumerate() {
                    self.warn_of_twin(&made, i, &made.indexes[..n]);
                }
                match &c.partitioning {
                    Some(p) => self.partitioned(made, p).await?,
                    None => made,
                }
            }
        };
        if self.vars.on("sql_require_primary_key") && table.clustered().kind != IndexKind::Primary {
            return Err(Error::new(3750, "Unable to create or change a table without a primary key, when the system variable 'sql_require_primary_key' is set. Add a primary key to the table or unset this variable to avoid this message. Note that tables without a primary key can cause performance problems in row-based replication, so please consult your DBA before changing this setting."));
        }
        self.asked_about(&name, &table.foreign_keys)?;
        self.check_parents(&table, None).await?;
        self.rules_of(&table).await?;
        // What the query names is what there was before.
        let plan = match &c.query {
            Some(q) => {
                let mut env = self.env();
                env.writing = true;
                Some(self.bind_query(&env, q).await?)
            }
            None => None,
        };
        if c.temporary {
            let table = self.add_temporary(name.clone(), table).await?;
            self.start_counter(&table, c).await?;
            let Some(plan) = &plan else { return Ok(0) };
            // Its rows are the session's transaction's, and so is what they are read from.
            self.open_transaction()?;
            let tx = self.transaction.tx.take().expect("just opened");
            let start = tx.statement();
            let filled = self.fill_table(&tx, &table, plan).await;
            let filled = crate::statement::undone(&tx, start, filled);
            self.transaction.tx = Some(tx);
            self.statement_ended(&filled).await?;
            if filled.is_err() {
                self.drop_temporary(&name).await?;
            }
            return filled;
        }
        let engine = self.engine.clone();
        let mut change = engine.catalog.change()?;
        table.id = change.new_table_id().await?;
        let rows = match &plan {
            Some(plan) => self.fill_table(&change.tx, &table, plan).await?,
            None => 0,
        };
        change.put_table(table.clone(), None).await?;
        change.commit().await?;
        self.start_counter(&table, c).await?;
        Ok(rows)
    }

    /// `AUTO_INCREMENT = n` of a new table.
    async fn start_counter(&self, t: &Table, c: &ast::CreateTable) -> Result<()> {
        if let Some(n) = ddl::auto_increment_option(&c.options).filter(|n| *n > 1) {
            let counter = self.engine.db.counter(t.id as u64).await.map_err(from_store)?;
            counter.set(n.max(counter.next()));
        }
        Ok(())
    }

    /// `CREATE TABLE … SELECT`'s rows, in a table nobody sees yet.
    async fn fill_table(&mut self, tx: &kv_store::Tx, t: &Table, plan: &crate::plan::Query) -> Result<u64> {
        let mut env = self.env();
        env.writing = true;
        let rules = self.rules_of(t).await?;
        let to = Rows::new(Arc::new(t.clone()))?;
        let places: Vec<usize> = plan.columns.iter().filter_map(|o| t.columns.iter().position(|c| crate::catalog::same_name(&c.name, &o.name))).collect();
        let sources: Vec<Option<usize>> = (0..t.columns.len()).map(|at| places.iter().position(|p| *p == at)).collect();
        let auto = t.columns.iter().position(|c| c.auto_increment);
        let counter = self.engine.db.counter(t.id as u64).await.map_err(from_store)?;
        let hidden = self.engine.db.counter(t.id as u64 | crate::statement::HIDDEN).await.map_err(from_store)?;
        let mut cx = Cx::new(tx, &mut env, &mut self.user_vars, &self.killer, &self.engine);
        let w = Writer { rows: &to, tx: tx };
        let mut run = crate::exec::Run::new(plan);
        let mut count = 0;
        while let Some(rows) = run.next(&mut cx).await? {
            for answer in rows {
                count += 1;
                cx.env.row = count;
                let mut row = Vec::with_capacity(t.columns.len());
                for ((c, ty), source) in t.columns.iter().zip(to.types.iter()).zip(&sources) {
                    let v = match source {
                        Some(n) => cast::store(&answer[*n], &plan.columns[*n].ty, ty, &c.name, cx.env)?,
                        None if c.generated.is_some() || c.auto_increment => Value::Null,
                        None => ddl::first_value(c, ty, cx.env)?,
                    };
                    if v.is_null() && !c.nullable && c.generated.is_none() && !c.auto_increment {
                        return Err(Error::new(1048, format!("Column '{}' cannot be null", c.name)));
                    }
                    row.push(v);
                }
                if let Some(at) = auto {
                    row[at] = dml::next_number(&row[at], &to.types[at], &counter)?;
                }
                dml::fill_defaults(&mut cx, &to, &rules, &sources, &mut row).await?;
                dml::derive(&mut cx, &to, &rules, &mut row).await?;
                let key = to.key(&row, hidden.take(1, 1, 1, u64::MAX))?;
                if let Err(d) = w.insert(&row, key, LockMode::Shared).await? {
                    return Err(w.duplicate(&d, &row, cx.env));
                }
            }
        }
        self.keep_env(env);
        Ok(count)
    }

    async fn drop_relations(&mut self, names: &[ast::ObjectName], if_exists: bool, temporary: bool, views: bool) -> Result<u64> {
        let mut names = names.iter().map(|n| self.full_name(n)).collect::<Result<Vec<_>>>()?;
        for (n, name) in names.iter().enumerate() {
            if names[..n].contains(name) {
                return Err(Error::new(1066, format!("Not unique table/alias: '{}'", name.name)));
            }
        }
        let mut missing = Vec::new();
        if !views {
            // A temporary table goes before another of its name does.
            let mut left = Vec::new();
            for n in names {
                match self.temporary.get(&n).is_some() {
                    true => drop(self.drop_temporary(&n).await?),
                    false if temporary => missing.push(format!("{}.{}", n.schema, n.name)),
                    false => left.push(n),
                }
            }
            names = left;
        }
        let _held = self.lock_names(&names).await?;
        let mut found = Vec::new();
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
            self.remark(1051, format!("Unknown table '{m}'"));
        }
        if self.vars.on("foreign_key_checks") {
            for r in &found {
                let Relation::Table(t) = &**r else { continue };
                for child in self.engine.catalog.children(&name_of(t)).await?.iter().filter(|c| !names.contains(c)) {
                    if let Some(f) = self.key_between(child, &name_of(t)).await? {
                        return Err(Error::new(3730, format!("Cannot drop table '{}' referenced by a foreign key constraint '{f}' on table '{}'.", t.name, child.name)));
                    }
                }
            }
        }
        if found.is_empty() {
            return Ok(0);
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
        if self.empty_temporary(&name).await? {
            return Ok(0);
        }
        let _held = self.lock_names(std::slice::from_ref(&name)).await?;
        // It doesn't see a view.
        let gone = |e: Error| if e.code == 1347 { Error::new(1146, format!("Table '{}.{}' doesn't exist", name.schema, name.name)) } else { e };
        let old = self.base_table(&name).await.map_err(gone)?;
        if self.vars.on("foreign_key_checks") {
            for child in self.engine.catalog.children(&name).await?.iter().filter(|c| **c != name) {
                if let Some(f) = self.key_between(child, &name).await? {
                    let q = crate::show::quoted;
                    return Err(Error::new(1701, format!("Cannot truncate a table referenced in a foreign key constraint ({}.{}, CONSTRAINT {})", q(&child.schema), q(&child.name), q(&f))));
                }
            }
        }
        let mut c = self.engine.catalog.change()?;
        c.drop_rows(&old)?;
        let id = c.new_table_id().await?;
        c.put_table(Table { id, version: old.version + 1, stats: None, ..old.clone() }, Some(&old)).await?;
        c.commit().await?;
        Ok(0)
    }

    /// From left to right, each seeing what those before it made: `RENAME a TO t, b TO a, t TO b`.
    async fn rename(&mut self, pairs: &[(ast::ObjectName, ast::ObjectName)]) -> Result<u64> {
        let pairs = pairs.iter().map(|(a, b)| Ok((self.full_name(a)?, self.full_name(b)?))).collect::<Result<Vec<_>>>()?;
        let named: Vec<Name> = pairs.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).collect();
        let (names, _held) = self.lock_families(named).await?;
        let mut there = std::collections::BTreeMap::new();
        for n in &names {
            self.schema(&n.schema).await?;
            there.insert(n.clone(), self.engine.catalog.relation(&n.schema, &n.name).await?.map(|r| (*r).clone()));
        }
        // Where each table that moves goes in the end.
        let mut moves: Vec<(Name, Name)> = Vec::new();
        for (from, to) in &pairs {
            match moves.iter_mut().find(|(_, now)| now == from) {
                Some((_, now)) => *now = to.clone(),
                None => moves.push((from.clone(), to.clone())),
            }
            ddl::check_name(&to.name)?;
            if there[to].is_some() {
                return Err(Error::new(1050, format!("Table '{}' already exists", to.name)));
            }
            let Some(r) = there.insert(from.clone(), None).flatten() else {
                return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", from.schema, from.name)));
            };
            let r = match r {
                Relation::Table(t) if from.schema != to.schema && !t.triggers.is_empty() => return Err(Error::new(1435, "Trigger in wrong schema")),
                Relation::Table(t) => Relation::Table(std::sync::Arc::new(Table { schema: to.schema.clone(), name: to.name.clone(), version: t.version + 1, ..(*t).clone() })),
                Relation::View(v) if from.schema == to.schema => Relation::View(View { name: to.name.clone(), version: v.version + 1, ..v }),
                _ => return Err(Error::new(1450, format!("Changing schema from '{}' to '{}' is not allowed.", from.schema, to.schema))),
            };
            there.insert(to.clone(), Some(r));
        }
        for r in there.values_mut().flatten() {
            if let Relation::Table(t) = r {
                moved(std::sync::Arc::make_mut(t), &moves);
            }
        }
        let mut c = self.engine.catalog.change()?;
        // The old names' links go first: a new one may be the same.
        for n in &names {
            if let Some(Relation::Table(t)) = self.engine.catalog.relation(&n.schema, &n.name).await?.as_deref() {
                c.unlink(t).await?;
            }
        }
        for (n, r) in there {
            match r {
                None | Some(Relation::Made(..)) => c.forget(&n.schema, &n.name).await?,
                Some(Relation::Table(t)) if moves.iter().any(|(_, to)| *to == n) => c.put_table((*t).clone(), None).await?,
                // A child stays where it is.
                Some(Relation::Table(old)) => {
                    let t = Table { version: old.version + 1, ..(*old).clone() };
                    c.put_table(t, Some(&old)).await?;
                }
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
        let old = self.base_table(&name).await?;
        let mut t = old.as_written().into_owned();
        ddl::add_index(&mut t, &c.index)?;
        self.warn_of_twins(&t);
        let new = t.indexes.last().expect("just added").id;
        ddl::sort_indexes(&mut t);
        t.version += 1;
        t.stats = None;
        let t = t.divided(Some((&old, false)))?;
        let mut change = self.engine.catalog.change()?;
        self.fill_index(&mut change, &t, new).await?;
        for i in old.indexes.iter().filter(|i| !t.indexes.iter().any(|n| n.id == i.id)) {
            change.drop_index(old.id, i.id)?;
        }
        change.put_table(t, Some(&old)).await?;
        change.commit().await?;
        Ok(0)
    }

    /// Entries for every row there is. Nobody else has the table, so they need no locks.
    async fn fill_index(&self, change: &mut Change<'_>, t: &Table, id: u32) -> Result<()> {
        let index = t.indexes.iter().position(|i| i.id == id).expect("an index of the table");
        let rows = Rows::new(Arc::new(t.clone()))?;
        let columns: Vec<usize> = {
            let mut c: Vec<usize> = rows.indexes[index].parts.iter().map(|(at, _)| *at).collect();
            c.sort_unstable();
            c
        };
        let mut scan = change.tx.scan(rows.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        let mut row = vec![Value::Null; t.columns.len()];
        let wanted = rows.wanted(&columns);
        loop {
            let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                return Ok(());
            }
            for (key, stored) in batch.iter() {
                rows.fill(stored, &wanted, &mut row, &mut Default::default())?;
                if t.indexes[index].kind == crate::catalog::IndexKind::FullText {
                    for (k, v) in crate::fulltext::entries(&rows, index, &row, key)? {
                        change.tx.load(k.into(), Some(v.into())).await.map_err(from_store)?;
                    }
                    continue;
                }
                let (k, v) = rows.entry(index, &row, key)?;
                let lock = DuplicateLock { mode: LockMode::Shared, gap: false };
                match change.tx.insert(&rows.indexes[index].span, k.into(), v.into(), lock).await.map_err(from_store)? {
                    Inserted::Yes => {}
                    Inserted::Duplicate(_) => {
                        let env = self.env();
                        let shown: Vec<String> = rows.indexes[index].parts[t.within(&t.indexes[index])..].iter().map(|(at, p)| {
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
        let old = self.base_table(&name).await?;
        let mut t = old.as_written().into_owned();
        alter::drop_index(&mut t, index)?;
        ddl::check_columns(&t)?;
        let Some(gone) = old.indexes.iter().find(|i| !t.indexes.iter().any(|j| j.id == i.id)) else { unreachable!("one was dropped") };
        if gone.id == old.clustered().id {
            return Err(Error::unsupported("DROP INDEX of the index that keeps a table's rows (ALTER TABLE does it)"));
        }
        t.version += 1;
        t.stats = None;
        let t = t.divided(Some((&old, false)))?;
        let mut c = self.engine.catalog.change()?;
        c.drop_index(t.id, gone.id)?;
        c.put_table(t, Some(&old)).await?;
        c.commit().await?;
        Ok(0)
    }

    // -- ALTER TABLE

    /// How many rows were copied.
    async fn alter_table(&mut self, a: &ast::AlterTable) -> Result<u64> {
        let name = self.full_name(&a.name)?;
        let to = new_name(a).map(|n| self.full_name(n)).transpose()?.filter(|to| *to != name);
        let mut names: Vec<Name> = std::iter::once(name.clone()).chain(to.clone()).collect();
        for action in &a.actions {
            if let ast::AlterAction::ExchangePartition { table, .. } = action {
                names.push(self.full_name(table)?);
            }
        }
        let _held = if names.len() > 1 {
            self.lock_families(names).await?.1
        } else {
            self.lock_names(&names).await?
        };
        let parents = a.actions.iter().filter_map(|x| match x {
            ast::AlterAction::AddForeignKey(f) => Some(self.full_name(&f.references.table)),
            _ => None,
        }).collect::<Result<_>>()?;
        let _parents = self.lock_others(parents, &name).await?;
        let old = self.base_table(&name).await?;
        if self.alter_partitions(a, &old).await? {
            return Ok(0);
        }
        let schema = self.schema(&name.schema).await?;
        let mut env = self.env();
        env.writing = true;
        let mut cx = ddl::Context { env: &mut env, collation: Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT), now_ms: now_micros() / 1000 };
        let made = alter::alter(&old, a, &name.schema, &mut cx);
        self.keep_env(env);
        let mut x = made?;

        // Others name this table's columns.
        let children = self.engine.catalog.children(&name).await?;
        for action in &a.actions {
            if let ast::AlterAction::PartitionBy(p) = action {
                if !children.is_empty() {
                    return Err(crate::partitions::no_foreign_keys());
                }
                x.table = self.partitioned(x.table, p).await?;
            }
        }
        for child in children.iter() {
            let c = if *child == name { x.table.clone() } else { self.base_table(child).await? };
            for f in c.foreign_keys.iter().filter(|f| parent_of(f) == name) {
                if let Some(gone) = f.parent_columns.iter().find(|c| x.table.column(c).is_none()) {
                    return Err(Error::new(1829, format!("Cannot drop column '{gone}': needed in a foreign key constraint '{}' of table '{}'", f.name, c.name)));
                }
                ddl::check_parent(&c, f, &x.table)?;
            }
        }
        let new = x.table.foreign_keys.iter().filter(|f| x.new_keys.contains(&f.name));
        self.asked_about(&name, new)?;
        self.check_parents(&x.table, Some(&x.new_keys)).await?;
        let rules = self.rules_of(&x.table).await?;
        if let Some(to) = to {
            self.schema(&to.schema).await?;
            if self.engine.catalog.relation(&to.schema, &to.name).await?.is_some() {
                return Err(Error::new(1050, format!("Table '{}' already exists", to.name)));
            }
            (x.table.schema, x.table.name) = (to.schema, to.name);
            let moves = [(name.clone(), name_of(&x.table))];
            moved(&mut x.table, &moves);
        }

        let engine = self.engine.clone();
        let mut change = engine.catalog.change()?;
        let mut copied = 0;
        if x.copy {
            x.table.id = change.new_table_id().await?;
            copied = self.copy_rows(&mut change, &old, &x, &rules).await?;
            change.drop_rows(&old)?;
        } else {
            for i in x.table.indexes.iter().filter(|i| !old.indexes.iter().any(|o| o.id == i.id)) {
                self.fill_index(&mut change, &x.table, i.id).await?;
            }
            for i in old.indexes.iter().filter(|i| !x.table.indexes.iter().any(|n| n.id == i.id)) {
                change.drop_index(old.id, i.id)?;
            }
        }
        if !x.new_keys.is_empty() && self.vars.on("foreign_key_checks") {
            self.check_rows(&change, &x).await?;
        }
        if name_of(&x.table) != name {
            change.unlink(&old).await?;
            change.forget(&name.schema, &name.name).await?;
            for child in children.iter().filter(|c| **c != name) {
                let old = self.base_table(child).await?;
                let mut c = Table { version: old.version + 1, ..old.clone() };
                moved(&mut c, &[(name.clone(), name_of(&x.table))]);
                change.put_table(c, Some(&old)).await?;
            }
        }
        let id = x.table.id as u64;
        let before = if old.auto_increment().is_some() { Some(self.engine.db.counter(old.id as u64).await.map_err(from_store)?.next()) } else { None };
        change.put_table(x.table, Some(&old)).await?;
        change.commit().await?;
        // The counter goes on where it was, or where it was told to: never under what is used.
        let next = x.auto_increment.into_iter().chain(before.filter(|_| x.copy)).max();
        if let Some(n) = next.filter(|n| *n > 1) {
            let counter = self.engine.db.counter(id).await.map_err(from_store)?;
            counter.set(n.max(counter.next()));
        }
        Ok(copied)
    }

    /// Every row as the new definition has it.
    async fn copy_rows(&mut self, change: &mut Change<'_>, old: &Table, x: &Altered, rules: &Rules) -> Result<u64> {
        let (from, to) = (Rows::new(Arc::new(old.clone()))?, Rows::new(Arc::new(x.table.clone()))?);
        let all = from.wanted(&(0..old.columns.len()).collect::<Vec<_>>());
        let sources: Vec<Option<usize>> = x.table.columns.iter()
            .map(|c| alter::source(x, old, c).and_then(|s| old.columns.iter().position(|o| o.id == s.id)))
            .collect();
        let auto = x.table.columns.iter().position(|c| c.auto_increment);
        let counter = self.engine.db.counter(x.table.id as u64).await.map_err(from_store)?;
        let hidden = self.engine.db.counter(x.table.id as u64 | crate::statement::HIDDEN).await.map_err(from_store)?;
        let mut env = self.env();
        env.writing = true;
        env.row = 0;
        let mut none = crate::kept::UserVars::default();
        let mut cx = Cx::new(&change.tx, &mut env, &mut none, &self.killer, &self.engine);
        let w = Writer { rows: &to, tx: &change.tx };
        let mut scan = change.tx.scan(from.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
        let mut before = vec![Value::Null; old.columns.len()];
        loop {
            let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                break;
            }
            for n in 0..batch.len() {
                from.fill(batch.value(n), &all, &mut before, &mut cx.env.work)?;
                cx.env.row += 1;
                let mut row = Vec::with_capacity(to.types.len());
                for ((c, ty), source) in x.table.columns.iter().zip(to.types.iter()).zip(&sources) {
                    row.push(match source {
                        None if c.generated.is_none() => ddl::first_value(c, ty, cx.env)?,
                        None => Value::Null,
                        Some(s) => {
                            let v = &before[*s];
                            if from.types[*s] == *ty { v.clone() } else { cast::store(v, &from.types[*s], ty, &c.name, cx.env)? }
                        }
                    });
                    if row.last().is_some_and(Value::is_null) && !c.nullable && c.generated.is_none() && !c.auto_increment {
                        return Err(alter::invalid_null());
                    }
                }
                if let Some(at) = auto {
                    row[at] = dml::next_number(&row[at], &to.types[at], &counter)?;
                }
                dml::fill_defaults(&mut cx, &to, rules, &sources, &mut row).await?;
                dml::derive(&mut cx, &to, rules, &mut row).await?;
                let key = to.key(&row, hidden.take(1, 1, 1, u64::MAX))?;
                if let Err(d) = w.insert(&row, key, LockMode::Shared).await? {
                    return Err(w.duplicate(&d, &row, cx.env));
                }
            }
        }
        let copied = cx.env.row;
        self.keep_env(env);
        Ok(copied)
    }

    /// The rows there are have the parents a new foreign key wants.
    async fn check_rows(&self, change: &Change<'_>, x: &Altered) -> Result<()> {
        let rows = Rows::new(Arc::new(x.table.clone()))?;
        for f in x.table.foreign_keys.iter().filter(|f| x.new_keys.contains(&f.name)) {
            let parent = if parent_of(f) == name_of(&x.table) { x.table.clone() } else { self.base_table(&parent_of(f)).await? };
            let columns: Vec<u32> = f.parent_columns.iter().filter_map(|c| parent.column(c)).map(|c| c.id).collect();
            let places: Vec<usize> = f.columns.iter().filter_map(|c| x.table.columns.iter().position(|o| o.id == *c)).collect();
            let Some((index, order)) = crate::family::index_for(&parent, &columns) else { continue };
            let parents = Rows::new(Arc::new(parent.clone()))?;
            let mut wanted = places.clone();
            wanted.sort_unstable();
            let mut row = vec![Value::Null; x.table.columns.len()];
            let mut scan = change.tx.scan(rows.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
            loop {
                let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                for n in 0..batch.len() {
                    rows.decode(batch.value(n), &wanted, &mut row)?;
                    if places.iter().any(|p| row[*p].is_null()) {
                        continue;
                    }
                    let mut key = parents.indexes[index].span.start.to_vec();
                    for (at, (_, part)) in order.iter().zip(&parents.indexes[index].parts) {
                        mysql_types::codec::encode_key(&row[places[*at]], part, &mut key)?;
                    }
                    let options = ScanOptions { limit_hint: 1, keys_only: true, ..ScanOptions::default() };
                    let mut found = change.tx.scan(kv_store::Span::prefix(key).into(), options).map_err(from_store)?;
                    if found.next_batch().await.map_err(from_store)?.is_empty() {
                        let q = crate::show::quoted;
                        return Err(Error::new(1452, format!("Cannot add or update a child row: a foreign key constraint fails ({}.{}, {})", q(&x.table.schema), q(&x.table.name), crate::family::definition(&x.table, f))));
                    }
                }
            }
        }
        Ok(())
    }

    /// Other tables' names, held while a definition refers to them.
    async fn lock_others(&self, mut names: Vec<Name>, but: &Name) -> Result<Vec<Held>> {
        names.retain(|n| n != but);
        names.sort();
        names.dedup();
        let mut held = Vec::with_capacity(names.len());
        for n in names {
            held.push(self.lock_name(n, Mode::Use).await?);
        }
        Ok(held)
    }

    /// The parents of a table's foreign keys (those named in `only`) are there and fit.
    async fn check_parents(&self, t: &Table, only: Option<&[String]>) -> Result<()> {
        for f in t.foreign_keys.iter().filter(|f| only.is_none_or(|o| o.contains(&f.name))) {
            let n = parent_of(f);
            if n == name_of(t) {
                ddl::check_parent(t, f, t)?;
                continue;
            }
            match self.engine.catalog.relation(&n.schema, &n.name).await?.as_deref() {
                Some(Relation::Table(p)) => ddl::check_parent(t, f, p)?,
                // With the checks off a parent may come later.
                None if !self.vars.on("foreign_key_checks") => {}
                _ => return Err(Error::new(1824, format!("Failed to open the referenced table '{}'", n.name))),
            }
        }
        Ok(())
    }

    /// The name of a child's foreign key to a table, if it still has one.
    async fn key_between(&self, child: &Name, parent: &Name) -> Result<Option<String>> {
        Ok(match self.engine.catalog.relation(&child.schema, &child.name).await?.as_deref() {
            Some(Relation::Table(t)) => t.foreign_keys.iter().find(|f| parent_of(f) == *parent).map(|f| f.name.clone()),
            _ => None,
        })
    }

    /// Its expressions, bound: a definition that can't be is refused.
    pub(crate) async fn rules_of(&mut self, t: &Table) -> Result<Rules> {
        let env = self.env();
        self.bind_rules(&env, &Arc::new(t.clone())).await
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

/// What a table's definition says of others, or of itself, that have new names: its foreign keys'
/// parents, and the names that were made of its own.
fn moved(t: &mut Table, moves: &[(Name, Name)]) {
    let me = name_of(t);
    let before = moves.iter().find(|(_, to)| *to == me).map(|(from, _)| from.name.clone());
    let of_own = |name: &mut String, kind: &str| {
        let Some(before) = &before else { return };
        if let Some(n) = name.strip_prefix(&format!("{before}_{kind}_")) {
            *name = format!("{}_{kind}_{n}", me.name);
        }
    };
    for f in &mut t.foreign_keys {
        if let Some((_, to)) = moves.iter().find(|(from, _)| *from == parent_of(f)) {
            (f.parent_schema, f.parent_table) = (to.schema.clone(), to.name.clone());
        }
        of_own(&mut f.name, "ibfk");
    }
    t.checks.iter_mut().for_each(|c| of_own(&mut c.name, "chk"));
}
