//! CREATE TEMPORARY TABLE: tables of one session, which nobody else sees and which hide others of
//! their name. Their definitions are the session's; their rows are in the store, in the session's
//! transactions, and go when it ends.
//!
//! The catalog knows their ids alone, so that what a crash leaves is dropped: when somebody next
//! makes one, for then the store is written to anyway.

use crate::catalog::store::Change;
use crate::catalog::{Relation, Table};
use crate::error::from_store;
use crate::kept::ENTRY;
use crate::names::Name;
use crate::session::Session;
use mysql_types::Result;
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
        engine.catalog.sweep_temporary().await?;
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
    change.drop_rows(t)?;
    change.mark_temporary(t.id, false).await
}

impl crate::catalog::store::Catalog {
    /// Drop what sessions of an earlier life of the engine left. Once in this one.
    async fn sweep_temporary(&self) -> Result<()> {
        if self.swept.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return Ok(());
        }
        let left: Vec<u32> = self.list(crate::catalog::keys::temporaries()).await?;
        if left.is_empty() {
            return Ok(());
        }
        let change = self.change()?;
        for id in left {
            change.tx.drop_range(&kv_store::Span::prefix(crate::catalog::keys::table(id))).map_err(from_store)?;
            change.mark_temporary(id, false).await?;
        }
        change.commit().await
    }
}
