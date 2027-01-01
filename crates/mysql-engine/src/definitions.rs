//! CREATE, DROP, TRUNCATE and RENAME: each a change of the catalog that is there whole or not at all.
//!
//! Names are locked before anything is looked at, in their order, so that two statements never
//! wait for each other.

use crate::access::rights::new_name;
use crate::statement::apart;
use crate::walk::deep;
use crate::api::Done;
use crate::catalog::{Event, IndexKind, ProgramKind, Relation, Routine, Schema, StoredType, Table, View};
use crate::alter::{self, Altered};
use crate::bind::rules::Rules;
use crate::catalog::store::Change;
use crate::ddl;
use crate::error::from_store;
use crate::dml::{self, Writer};
use crate::family::{name_of, parent_of};
use crate::names::{Held, Mode, Name};
use crate::online::{self, Maker};
use crate::engine::Engine;
use crate::rows::Rows;
use crate::session::{Session, now_micros, unknown_database};
use kv_store::{Direction, Isolation, LockMode, ScanOptions};
use mysql_parser::ast::{self, DatabaseOption, StatementKind as S};
use crate::exec::Cx;
use mysql_types::{Collation, Env, Error, Kind, Result, Type, Value, cast};
use std::sync::Arc;

/// Schemas the server has of its own.
const OWN: [&str; 4] = ["information_schema", "performance_schema", "mysql", "sys"];

impl Session {
    pub(crate) async fn define(&mut self, s: &ast::Statement, text: &[u8], params: &[(Value, Type)], more: bool) -> Result<Done> {
        let affected = match &s.kind {
            S::CreateDatabase { if_not_exists, name, options } => apart(|| self.create_schema(&name.name, options, *if_not_exists)).await?,
            S::AlterDatabase { name, options } => apart(|| self.alter_schema(name.as_ref(), options)).await?,
            S::DropDatabase { if_exists, name } => apart(|| self.drop_schema(&name.name, *if_exists)).await?,
            S::CreateTable(c) => {
                let rows = apart(|| self.create_table(c, params)).await?;
                let info = if c.query.is_some() { format!("Records: {rows}  Duplicates: 0  Warnings: {}", self.warnings.count) } else { String::new() };
                return Ok(Done { affected_rows: rows, info, ..self.done(more) });
            }
            S::DropTable { temporary, if_exists, names, .. } => apart(|| self.drop_relations(names, *if_exists, *temporary, false)).await?,
            S::DropView { if_exists, names, .. } => apart(|| self.drop_relations(names, *if_exists, false, true)).await?,
            S::TruncateTable(name) => apart(|| self.truncate(name)).await?,
            S::RenameTable(pairs) => apart(|| self.rename(pairs)).await?,
            S::CreateIndex(_) | S::DropIndex { .. } => {
                let copied = match &s.kind {
                    S::CreateIndex(c) => apart(|| self.alter_index(&c.table, ast::AlterAction::AddIndex(c.index.clone()), c.algorithm, c.lock)).await?,
                    S::DropIndex { name, table, algorithm, lock } => {
                        let primary = name.name.eq_ignore_ascii_case("PRIMARY");
                        let action = if primary { ast::AlterAction::DropPrimaryKey } else { ast::AlterAction::DropIndex(name.clone()) };
                        apart(|| self.alter_index(table, action, *algorithm, *lock)).await?
                    }
                    _ => unreachable!("matched above"),
                };
                let info = format!("Records: {copied}  Duplicates: 0  Warnings: {}", self.warnings.count);
                return Ok(Done { affected_rows: copied, info, ..self.done(more) });
            }
            S::CreateView(v) => apart(|| self.create_view(v, false)).await?,
            S::AlterView(v) => apart(|| self.create_view(v, true)).await?,
            S::AlterTable(a) => {
                let copied = apart(|| self.alter_table(a)).await?;
                if a.actions.iter().any(|a| matches!(a, ast::AlterAction::EnableKeys | ast::AlterAction::DisableKeys)) {
                    self.remark(1031, format!("Table storage engine for '{}' doesn't have this option", a.name.name.name));
                }
                let info = match &a.actions[..] {
                    [ast::AlterAction::EnableKeys | ast::AlterAction::DisableKeys | ast::AlterAction::ExchangePartition { .. } | ast::AlterAction::Partitions { what: ast::PartitionTask::Truncate, .. }] => String::new(),
                    _ => format!("Records: {copied}  Duplicates: 0  Warnings: {}", self.warnings.count),
                };
                return Ok(Done { affected_rows: copied, info, ..self.done(more) });
            }
            _ => {
                apart(|| self.define_program(s, text)).await?;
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
        all.extend(names.iter().filter(|n| !n.name.is_empty()).map(|n| (n.definer(), Mode::Alone)));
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

    /// 1831 for an index when another is just like it.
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

    /// The base table of a locked name, also one that a temporary table hides.
    pub(crate) async fn base_table(&self, n: &Name) -> Result<Table> {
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
        let collation = self.database_collation(options)?.unwrap_or(self.vars.collation("collation_server"));
        let mut c = self.engine.catalog.change()?;
        c.put_schema(Schema { name: name.into(), collation: collation.id(), read_only: false }).await?;
        c.commit().await?;
        Ok(1)
    }

    fn database_collation(&mut self, options: &[DatabaseOption]) -> Result<Option<Collation>> {
        let mut env = self.env();
        let c = database_collation(options, &mut env);
        self.keep_env(env);
        c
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
        if let Some(c) = self.database_collation(options)? {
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

    async fn create_table(&mut self, c: &ast::CreateTable, params: &[(Value, Type)]) -> Result<u64> {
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
        let _parents = self.lock_others(parents, &name, Mode::Use).await?;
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
        let table = match &like {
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
                        let columns = apart(|| self.bind_view(&env, params, q, crate::bind::Naming::Read)).await?.0;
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
                    Some(p) => apart(|| self.partitioned(made, p)).await?,
                    None => made,
                }
            }
        };
        if self.vars.on("sql_require_primary_key") && table.clustered().kind != IndexKind::Primary {
            return Err(Error::new(3750, "Unable to create or change a table without a primary key, when the system variable 'sql_require_primary_key' is set. Add a primary key to the table or unset this variable to avoid this message. Note that tables without a primary key can cause performance problems in row-based replication, so please consult your DBA before changing this setting."));
        }
        self.asked_about(&name, &table.foreign_keys)?;
        apart(|| self.check_parents(&table, None)).await?;
        let mut table = table;
        apart(|| self.define_rules(&mut table)).await?;
        // What the query names is what there was before.
        let plan = match &c.query {
            Some(q) => {
                self.engine.has_room(&table.name)?;
                let mut env = self.env();
                env.writing = true;
                let mut plan = apart(|| self.bind_query(&env, params, q)).await?;
                let kept = matches!(&q.body, mysql_parser::ast::QueryBody::Select(s) if s.options.buffer_result);
                crate::plan::is_storable(plan.unsure.as_deref())?;
                plan.goes_into_columns(plan.columns.len(), kept);
                Some(plan)
            }
            None => None,
        };
        if c.temporary {
            let table = apart(|| self.add_temporary(name.clone(), table)).await?;
            self.start_counter(&table, c).await?;
            let Some(plan) = &plan else { return Ok(0) };
            // Its rows are the session's transaction's, and so is what they are read from.
            self.open_transaction()?;
            let tx = self.transaction.tx.take().expect("just opened");
            let start = tx.statement();
            let grew = tx.grows(true);
            let filled = apart(|| self.fill_table(&tx, &table, plan)).await.map_err(crate::error::full_of(&table.name));
            tx.grows(grew);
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
        table.id = match &plan {
            Some(_) => engine.catalog.new_table_id(&self.killer).await?,
            None => change.new_table_id(&self.killer).await?,
        };
        self.start_counter(&table, c).await?;
        let rows = match &plan {
            Some(plan) => {
                change.tx.grows(true);
                let rows = apart(|| self.fill_table(&change.tx, &table, plan)).await.map_err(crate::error::full_of(&table.name))?;
                // (That the table is there needs no room.)
                change.tx.grows(false);
                rows
            }
            None => 0,
        };
        change.put_table(table.clone(), None).await?;
        change.commit().await?;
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
    /// (Of a table that isn't temporary they are in the definition's own transaction, which has no [`kv_store::TxOptions::ends`]: reading
    /// waits beside the killer. A stored function that writes is refused here; if it ever isn't, KILL has to reach what it waits for.)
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
        let level = crate::session::level(&self.vars.text("transaction_isolation")?.unwrap_or_default());
        let mut cx = Cx::new(tx, &mut env, &mut self.user_vars, &self.killer, &self.engine);
        // As INSERT … SELECT does.
        cx.lock_reads = matches!(level, Isolation::RepeatableRead | Isolation::Serializable);
        let w = Writer::new(&to, &cx);
        let mut run = crate::exec::Run::new(plan);
        let mut count = 0;
        while let Some(rows) = run.next(&mut cx).await? {
            for mut answer in rows {
                answer.iter_mut().zip(&plan.columns).for_each(|(v, c)| crate::exec::stored(v, &c.ty));
                count += 1;
                cx.env.row = count;
                let mut row = Vec::with_capacity(t.columns.len());
                for ((c, ty), source) in t.columns.iter().zip(to.types.iter()).zip(&sources) {
                    let v = match source {
                        Some(n) => cast::store(&answer[*n], &plan.columns[*n].ty, ty, &c.name, cx.env)?,
                        None if c.generated.is_some() || c.auto_increment => Value::Null,
                        None => ddl::first_value(c, ty, cx.env)?,
                    };
                    // (What a `DEFAULT (expression)` gives comes below.)
                    let comes = source.is_none() && matches!(c.default, Some(crate::catalog::DefaultValue::Expr(_))) || c.generated.is_some() || c.auto_increment;
                    if v.is_null() && !c.nullable && !comes {
                        return Err(Error::new(1048, format!("Column '{}' cannot be null", c.name)));
                    }
                    row.push(v);
                }
                if let Some(at) = auto {
                    row[at] = dml::next_number(&row[at], &to.types[at], &counter, self.vars.has_mode("NO_AUTO_VALUE_ON_ZERO"))?;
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
        c.drop_rows(&old).await?;
        let id = c.new_table_id(&self.killer).await?;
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

    /// CREATE INDEX and DROP INDEX are ALTER TABLE with another name.
    async fn alter_index(&mut self, table: &ast::ObjectName, action: ast::AlterAction, algorithm: Option<ast::AlterAlgorithm>, lock: Option<ast::AlterLock>) -> Result<u64> {
        let name = self.full_name(table)?;
        let a = ast::AlterTable { name: table.clone(), actions: vec![action], algorithm, lock, validation: None };
        apart(|| self.alter(name, None, &a)).await
    }

    // -- ALTER TABLE

    /// How many rows were copied.
    async fn alter_table(&mut self, a: &ast::AlterTable) -> Result<u64> {
        let name = self.full_name(&a.name)?;
        let to = new_name(a).map(|n| self.full_name(n)).transpose()?.filter(|to| *to != name);
        apart(|| self.alter(name, to, a)).await
    }

    /// `name` as `a` says, and with the name `to`.
    async fn alter(&mut self, name: Name, to: Option<Name>, a: &ast::AlterTable) -> Result<u64> {
        if let Some(t) = self.temporary.table(&name).cloned() {
            return self.alter_temporary(name, to, t, a).await;
        }
        let mut names: Vec<Name> = std::iter::once(name.clone()).chain(to.clone()).collect();
        for action in &a.actions {
            if let ast::AlterAction::AddColumn { column, .. } | ast::AlterAction::ChangeColumn { column, .. } = action {
                crate::bind::rules::check_default(column)?;
            }
            if let ast::AlterAction::ExchangePartition { table, .. } = action {
                names.push(self.full_name(table)?);
            }
        }
        let mut held = if names.len() > 1 {
            self.lock_families(names).await?.1
        } else {
            self.lock_names(&names).await?
        };
        let parents = a.actions.iter().filter_map(|x| match x {
            ast::AlterAction::AddForeignKey(f) => Some(self.full_name(&f.references.table)),
            _ => None,
        }).collect::<Result<_>>()?;
        // The parents that rows are looked for stay, too.
        let checks = self.vars.on("foreign_key_checks");
        let _parents = self.lock_others(parents, &name, if checks { Mode::Read } else { Mode::Use }).await?;
        let old = self.base_table(&name).await?;
        if deep(self.alter_partitions(a, &old)).await? {
            return Ok(0);
        }
        let schema = self.schema(&name.schema).await?;
        let mut env = self.env();
        env.writing = true;
        let mut cx = ddl::Context { env: &mut env, collation: Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT), now_ms: now_micros() / 1000 };
        let made = alter::alter(&old, a, &name.schema, &mut cx);
        self.keep_env(env);
        let mut x = made?;
        let way = online::way(&old, &x, a, checks)?;

        for action in &a.actions {
            if let ast::AlterAction::PartitionBy(p) = action {
                if !self.engine.catalog.children(&name).await?.is_empty() {
                    return Err(crate::partitions::no_foreign_keys());
                }
                x.table = self.partitioned(x.table, p).await?;
            }
        }
        if let Some(p) = &x.table.partitioning {
            p.check_again(&x.table)?;
        }
        self.check_children(&name, &x.table).await?;
        let new = x.table.foreign_keys.iter().filter(|f| x.new_keys.contains(&f.name));
        self.asked_about(&name, new)?;
        // Those of columns that are others now, too.
        let retyped = |f: &&crate::catalog::ForeignKey| f.columns.iter().any(|c| x.from.iter().any(|(new, _)| new == c));
        let looked_at: Vec<String> = x.table.foreign_keys.iter().filter(retyped).map(|f| f.name.clone()).chain(x.new_keys.iter().cloned()).collect();
        self.check_parents(&x.table, Some(&looked_at)).await?;
        let rules = self.define_rules(&mut x.table).await?;
        for i in x.table.indexes.iter().filter(|i| i.id >= old.next_index) {
            let others: Vec<_> = x.table.indexes.iter().filter(|o| o.id < i.id).cloned().collect();
            self.warn_of_twin(&x.table, i, &others);
        }
        if let Some(to) = to {
            self.schema(&to.schema).await?;
            if self.engine.catalog.relation(&to.schema, &to.name).await?.is_some() {
                return Err(Error::new(1050, format!("Table '{}' already exists", to.name)));
            }
            (x.table.schema, x.table.name) = (to.schema, to.name);
            let moves = [(name.clone(), name_of(&x.table))];
            moved(&mut x.table, &moves);
        }

        // What goes through the rows, and may take long.
        let work = x.copy || online::has_new_index(&old, &x) || checks && !x.new_keys.is_empty();
        if work {
            self.engine.has_room(&old.name)?;
        }
        let renamed = name_of(&x.table) != name;
        if work && renamed && way.said {
            return Err(Error::unsupported("LOCK=NONE or SHARED of an ALTER TABLE that goes through a table's rows and renames it"));
        }
        let beside = work && !renamed && way.lock != Mode::Alone && self.is_large(&old).await?;
        let engine = self.engine.clone();
        let mut env = self.env();
        env.writing = true;
        let made = if beside {
            deep(self.make_beside(&engine, &name, &old, &mut x, &rules, way.lock, &mut env, &mut held)).await
        } else {
            deep(self.make_alone(&engine, &old, &mut x, &rules, &mut env)).await
        };
        self.keep_env(env);
        let (change, copied) = made.map_err(crate::error::full_of(&old.name))?;
        change.tx.grows(false);
        let anew = a.algorithm == Some(ast::AlterAlgorithm::InPlace)
            && a.actions.iter().any(|x| matches!(x, ast::AlterAction::AddColumn { .. } | ast::AlterAction::DropColumn(_) | ast::AlterAction::ChangeColumn { .. }));
        let out = self.put_altered(change, &name, &old, &x, anew).await;
        if out.is_err() && beside {
            self.forget_made(&old, &x).await;
        }
        out.map(|()| if way.counts { copied } else { 0 })
    }

    /// What an ALTER TABLE makes of the rows, in the transaction that puts the definition too. Nobody else
    /// has the table.
    pub(crate) async fn make_alone<'c>(&self, engine: &'c Engine, old: &Table, x: &mut Altered, rules: &Rules, env: &mut Env) -> Result<(Change<'c>, u64)> {
        let change = engine.catalog.change()?;
        if x.copy {
            x.table.id = engine.catalog.new_table_id(&self.killer).await?;
        }
        change.tx.reads_with(crate::exec::work::Budget::reads(engine, &self.killer));
        let m = Maker::new(engine, old, x, rules, self.vars.has_mode("NO_AUTO_VALUE_ON_ZERO")).await?;
        let mut none = crate::kept::UserVars::default();
        let rows = {
            let mut cx = Cx::new(&change.tx, env, &mut none, &self.killer, engine);
            change.tx.grows(true);
            let (rows, count) = m.all(&mut cx, &change.tx, &change.tx).await?;
            m.no_twins(&mut cx, &change.tx, &change.tx, &count).await?;
            rows
        };
        if !x.new_keys.is_empty() && self.vars.on("foreign_key_checks") {
            self.check_rows(&change.tx, x).await?;
        }
        Ok((change, rows))
    }

    /// The end of ALTER TABLE: what it made is there, and the table is locked alone.
    async fn put_altered(&self, mut change: Change<'_>, name: &Name, old: &Table, x: &Altered, anew: bool) -> Result<()> {
        // (Somebody may have made another child meanwhile.)
        let children = self.check_children(name, &x.table).await?;
        if x.copy {
            change.drop_rows(old).await?;
        } else {
            for i in old.indexes.iter().filter(|i| !x.table.indexes.iter().any(|n| n.id == i.id)) {
                change.drop_index(old.id, i.id)?;
            }
        }
        if name_of(&x.table) != *name {
            change.unlink(old).await?;
            change.forget(&name.schema, &name.name).await?;
            for child in children.iter().filter(|c| *c != name) {
                let old = self.base_table(child).await?;
                let mut c = Table { version: old.version + 1, ..old.clone() };
                moved(&mut c, &[(name.clone(), name_of(&x.table))]);
                change.put_table(c, Some(&old)).await?;
            }
        }
        if anew {
            change.made_anew(name.clone());
        }
        self.go_on_counting(old, x).await?;
        change.put_table(x.table.clone(), Some(old)).await?;
        // Nothing may fail behind this: what was made is the table then, and whoever clears up after an
        // error would drop it.
        change.commit().await
    }

    /// The AUTO_INCREMENT counter goes on where it was, or where it was told to: never under what is used. So does
    /// the one that numbers the rows of a table without a key, which keep their numbers in a copy.
    /// Before the commit, which stores them.
    pub(crate) async fn go_on_counting(&self, old: &Table, x: &Altered) -> Result<()> {
        let counter = self.engine.db.counter(x.table.id as u64).await.map_err(from_store)?;
        let gone_by = counter.next();
        if x.copy {
            self.count_on(&[old], &[&x.table]).await?;
        }
        let counted = x.table.auto_increment().and_then(|c| crate::alter::source(x, old, c)).is_some_and(|c| c.auto_increment);
        match x.auto_increment {
            // (It goes back too, to right behind the largest that a row has.)
            Some(n) if counted => {
                let least = self.largest_number(old).await?.map_or(1, |n| n.saturating_add(1));
                counter.set(n.max(least));
            }
            // Another column counts from now on. The copy has just gone by all numbers that are in it, and the old one's say nothing.
            n if !counted => counter.set(n.unwrap_or(1).max(gone_by)),
            _ => {}
        }
        Ok(())
    }

    /// The largest AUTO_INCREMENT number among a table's rows. Nobody else may be writing any.
    async fn largest_number(&self, t: &Table) -> Result<Option<u64>> {
        let Some(at) = t.columns.iter().position(|c| c.auto_increment) else { return Ok(None) };
        let rows = Rows::new(Arc::new(t.clone()))?;
        // Some index begins with it, or a table isn't made. (Where there are partitions each has its entries by itself, behind its number.)
        let first = t.partitioning.is_some() as usize;
        let Some((index, part)) = rows.indexes.iter().enumerate().find_map(|(n, e)| e.parts.get(first).filter(|(c, _)| *c == at).map(|(_, p)| (n, p))) else {
            return Err(Error::new(1075, "Incorrect table definition; there can be only one auto column and it must be defined as a key"));
        };
        let starts: Vec<Vec<u8>> = match &t.partitioning {
            Some(p) => p.ids().map(|id| crate::partitions::prefix(t.id, t.indexes[index].id, id)).collect(),
            None => vec![rows.indexes[index].span.start.to_vec()],
        };
        let tx = self.engine.db.begin(kv_store::TxOptions::default()).map_err(from_store)?;
        let mut largest = None;
        for start in starts {
            let from = start.len();
            let options = ScanOptions { direction: if part.desc { Direction::Forward } else { Direction::Backward }, limit_hint: 1, keys_only: true };
            let mut scan = tx.scan(kv_store::Span::prefix(start).into(), options).map_err(from_store)?;
            let batch = scan.next_batch().await.map_err(from_store)?;
            if batch.is_empty() {
                continue;
            }
            let n = match mysql_types::codec::decode_key(&mut &batch.key(0)[from..], part)? {
                Some(Value::UInt(n)) => n,
                Some(Value::Int(n)) => n.max(0) as u64,
                Some(Value::Real(r)) => r as u64,
                _ => 0,
            };
            largest = largest.max(Some(n));
        }
        Ok(largest)
    }

    /// Rows of the tables `from` are now in those of `to`: none of these gives a number, of AUTO_INCREMENT or of a
    /// row without a key, that one of them may have. To be called before the commit that puts the rows there.
    pub(crate) async fn count_on(&self, from: &[&Table], to: &[&Table]) -> Result<()> {
        type Counts = fn(&Table) -> bool;
        let both: [(u64, Counts); 2] = [(0, |t| t.auto_increment().is_some()), (crate::statement::HIDDEN, |t| t.clustered().kind == IndexKind::Hidden)];
        for (which, counts) in both {
            let mut next = 1;
            for t in from.iter().filter(|t| counts(t)) {
                next = next.max(self.engine.db.counter(t.id as u64 | which).await.map_err(from_store)?.next());
            }
            for t in to.iter().filter(|t| next > 1 && counts(t)) {
                let counter = self.engine.db.counter(t.id as u64 | which).await.map_err(from_store)?;
                counter.set(next.max(counter.next()));
            }
        }
        Ok(())
    }

    /// Others name this table's columns: `t` is what it is to be. Who they are.
    async fn check_children(&self, name: &Name, t: &Table) -> Result<Arc<[Name]>> {
        let children = self.engine.catalog.children(name).await?;
        for child in children.iter() {
            let c = if child == name { t.clone() } else { self.base_table(child).await? };
            for f in c.foreign_keys.iter().filter(|f| parent_of(f) == *name) {
                if let Some(gone) = f.parent_columns.iter().find(|c| t.column(c).is_none()) {
                    return Err(Error::new(1829, format!("Cannot drop column '{gone}': needed in a foreign key constraint '{}' of table '{}'", f.name, c.name)));
                }
                ddl::check_parent(&c, f, t)?;
            }
        }
        Ok(children)
    }

    /// The rows there are have the parents a new foreign key wants.
    pub(crate) async fn check_rows(&self, tx: &kv_store::Tx, x: &Altered) -> Result<()> {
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
            let mut scan = tx.scan(rows.indexes[0].span.clone().into(), ScanOptions::default()).map_err(from_store)?;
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
                    let mut found = tx.scan(kv_store::Span::prefix(key).into(), options).map_err(from_store)?;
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
    async fn lock_others(&self, mut names: Vec<Name>, but: &Name, mode: Mode) -> Result<Vec<Held>> {
        names.retain(|n| n != but);
        names.sort();
        names.dedup();
        let mut held = Vec::with_capacity(names.len());
        for n in names {
            held.push(self.lock_name(n, mode).await?);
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

    /// A new definition's expressions, bound, and the types of its functional indexes' parts,
    /// which follow from them.
    pub(crate) async fn define_rules(&mut self, t: &mut Table) -> Result<Rules> {
        let parts = t.columns.iter().any(|c| c.is_part());
        let rules = self.rules_of(t).await?;
        for (at, e) in &rules.generated {
            let c = &t.columns[*at];
            if !c.is_part() {
                continue;
            }
            let mut ty = e.ty.clone();
            match ty.kind {
                Kind::Json | Kind::Geometry => return Err(Error::new(3753, "Cannot create a functional index on a function that returns a JSON or GEOMETRY value.")),
                _ if ty.is_blob() => return Err(Error::new(3757, "Cannot create a functional index on an expression that returns a BLOB or TEXT. Please consider using CAST.")),
                Kind::Null => return Err(Error::new(3761, format!("The used storage engine cannot index the expression '{}'.", c.part().unwrap_or_default()))),
                _ => (ty.literal_bits, ty.stored, ty.dated, ty.calculated) = (false, false, false, false),
            }
            t.columns[*at].ty = StoredType::of(&ty, false);
        }
        if !parts {
            return Ok(rules);
        }
        ddl::check_part_sizes(t)?;
        self.rules_of(t).await
    }

    /// Its expressions, bound: a definition that can't be is refused.
    pub(crate) async fn rules_of(&mut self, t: &Table) -> Result<Rules> {
        let env = self.env();
        self.bind_rules(&env, &Arc::new(t.clone())).await
    }
}

fn database_collation(options: &[DatabaseOption], env: &mut Env) -> Result<Option<Collation>> {
    let mut charset = None;
    let mut collate = None;
    for o in options {
        match o {
            DatabaseOption::Charset(c) => charset = Some(crate::typing::defined_charset(&c.name, env)?),
            DatabaseOption::Collate(c) => collate = Some(crate::typing::collation(&c.name, env)?),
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
