//! CREATE TEMPORARY TABLE: tables of one session, which nobody else sees and which hide others of
//! their name. Their definitions are the session's; their rows are in the store, in the session's
//! transactions, and go when it ends.
//!
//! The catalog knows their ids alone, so that what a crash leaves is dropped when the database is loaded
//! next (`Catalog::sweep`).

use crate::catalog::store::Change;
use crate::catalog::{Relation, Table};
use crate::error::from_store;
use crate::kept::ENTRY;
use crate::names::Name;
use crate::session::Session;
use mysql_parser::ast;
use mysql_types::{Collation, Error, Result};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct Temporary(HashMap<Name, Arc<Relation>>);

impl Temporary {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The memory their definitions take, about.
    pub fn size(&self) -> usize {
        self.0.values().map(|r| if let Relation::Table(t) = &**r { size(t) } else { 0 }).sum()
    }

    pub fn get(&self, name: &Name) -> Option<&Arc<Relation>> {
        self.0.get(name)
    }

    pub fn table(&self, name: &Name) -> Option<&Table> {
        match &**self.0.get(name)? {
            Relation::Table(t) => Some(t),
            _ => None,
        }
    }
}

impl Session {
    /// Rows made for the statement that runs, under a name nobody can write; [`Session::forget_lent`] after it.
    pub(crate) fn lend(&mut self, name: Name, made: Arc<Relation>) {
        self.rights.own().write().unwrap().insert(name.clone());
        self.temporary.0.insert(name, made);
    }

    pub(crate) fn forget_lent(&mut self, name: &Name) {
        self.rights.own().write().unwrap().remove(name);
        self.temporary.0.remove(name);
    }

    /// A new one, still empty.
    pub(crate) async fn add_temporary(&mut self, name: Name, mut t: Table) -> Result<Arc<Table>> {
        self.rest.set(self.rest.bytes() + size(&t))?;
        let engine = self.engine.clone();
        engine.catalog.sweep().await?;
        let change = engine.catalog.change()?;
        t.id = change.new_table_id().await?;
        change.mark_temporary(t.id, true).await?;
        change.commit().await?;
        let t = Arc::new(t);
        self.rights.own().write().unwrap().insert(name.clone());
        self.temporary.0.insert(name, Arc::new(Relation::Table(t.clone())));
        Ok(t)
    }

    /// The table of a name, if there is one, with its rows.
    pub(crate) async fn drop_temporary(&mut self, name: &Name) -> Result<bool> {
        let Some(r) = self.temporary.0.remove(name) else { return Ok(false) };
        self.rights.own().write().unwrap().remove(name);
        let Relation::Table(t) = &*r else { return Ok(false) };
        // Rows of a transaction that isn't over would come after the drop: they go with its commit.
        if let Some(tx) = &self.transaction.tx {
            tx.drop_range(&kv_store::Span::prefix(crate::catalog::keys::table(t.id))).map_err(from_store)?;
        }
        let mut change = self.engine.catalog.change()?;
        forget(&mut change, t).await?;
        change.commit().await?;
        Ok(true)
    }

    /// The same table without its rows: under a new id.
    pub(crate) async fn empty_temporary(&mut self, name: &Name) -> Result<bool> {
        let Some(t) = self.temporary.table(name).cloned() else { return Ok(false) };
        self.drop_temporary(name).await?;
        self.add_temporary(name.clone(), Table { version: t.version + 1, ..t }).await?;
        Ok(true)
    }

    /// ALTER TABLE of one. Its rows are copied whatever changes, as on MySQL; a new name is only that.
    pub(crate) async fn alter_temporary(&mut self, name: Name, to: Option<Name>, old: Table, a: &ast::AlterTable) -> Result<u64> {
        use ast::{AlterAction as A, AlterAlgorithm};
        if let Some(what) = match a.algorithm {
            Some(AlterAlgorithm::Instant) => Some("INSTANT"),
            Some(AlterAlgorithm::InPlace) => Some("INPLACE"),
            _ => None,
        } {
            return Err(Error::new(1845, format!("ALGORITHM={what} is not supported for this operation. Try ALGORITHM=COPY.")));
        }
        for action in &a.actions {
            match action {
                A::AddForeignKey(_) => return Err(Error::new(1215, "Cannot add foreign key constraint")),
                A::AddIndex(i) if i.kind == ast::IndexKind::FullText => return Err(Error::new(1796, "Cannot create FULLTEXT index on temporary InnoDB table")),
                _ => {}
            }
        }
        let engine = self.engine.clone();
        let schema = self.schema(&name.schema).await?;
        let mut env = self.env();
        env.writing = true;
        let copying = ast::AlterTable { algorithm: Some(AlterAlgorithm::Copy), ..a.clone() };
        let mut cx = crate::ddl::Context { env: &mut env, collation: Collation::by_id(schema.collation).unwrap_or(Collation::DEFAULT), now_ms: crate::session::now_micros() / 1000 };
        let mut x = crate::alter::alter(&old, &copying, &name.schema, &mut cx)?;
        let to = to.unwrap_or_else(|| name.clone());
        if to != name && self.temporary.get(&to).is_some() {
            return Err(Error::new(1050, format!("Table '{}' already exists", to.name)));
        }
        self.schema(&to.schema).await?;
        (x.table.schema, x.table.name) = (to.schema.clone(), to.name.clone());
        let copied = if a.actions.iter().all(|x| matches!(x, A::Rename(_))) {
            x.table.id = old.id;
            0
        } else {
            let rules = self.define_rules(&mut x.table).await?;
            let made = self.make_alone(&engine, &old, &mut x, &rules, &mut env).await;
            self.keep_env(env);
            let (mut change, copied) = made?;
            change.mark_temporary(x.table.id, true).await?;
            forget(&mut change, &old).await?;
            self.go_on_counting(&old, &x).await?;
            change.commit().await?;
            copied
        };
        self.temporary.0.remove(&name);
        self.temporary.0.insert(to.clone(), Arc::new(Relation::Table(Arc::new(x.table))));
        let mut own = self.rights.own().write().unwrap();
        own.remove(&name);
        own.insert(to);
        Ok(copied)
    }

    /// The session ends, or begins anew.
    pub(crate) async fn drop_all_temporary(&mut self) {
        let names: Vec<Name> = self.temporary.0.keys().cloned().collect();
        for n in names {
            // What can't be dropped now is swept later.
            let _ = self.drop_temporary(&n).await;
        }
    }
}

fn size(t: &Table) -> usize {
    8 * ENTRY + t.columns.len() * 3 * ENTRY
}

async fn forget(change: &mut Change<'_>, t: &Table) -> Result<()> {
    change.drop_rows(t).await?;
    change.mark_temporary(t.id, false).await
}

impl crate::catalog::store::Catalog {
    /// Drop what sessions of an earlier life of the engine left: temporary tables, and what an ALTER TABLE
    /// had made when it ended. Once in this one, when the first session comes, and before anybody makes
    /// either: those wait for it, or it would take theirs for leftovers. One that fails is tried again.
    pub(crate) async fn sweep(&self) -> Result<()> {
        self.swept.get_or_try_init(|| self.sweep_now()).await.map(|_| ())
    }

    async fn sweep_now(&self) -> Result<()> {
        let left: Vec<u32> = self.list(crate::catalog::keys::temporaries()).await?;
        let indexes: Vec<(u32, u32)> = self.list(crate::catalog::keys::all_unfinished()).await?;
        if left.is_empty() && indexes.is_empty() {
            return Ok(());
        }
        let change = self.change()?;
        for id in left {
            change.tx.drop_range(&kv_store::Span::prefix(crate::catalog::keys::table(id))).map_err(from_store)?;
            change.tx.load(crate::catalog::keys::stats(id).into(), None).await.map_err(from_store)?;
            change.mark_temporary(id, false).await?;
        }
        for (table, index) in indexes {
            change.drop_index(table, index)?;
            change.mark_unfinished(table, index, false).await?;
        }
        change.commit().await
    }
}
