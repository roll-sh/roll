//! Definitions in the store, and those read so far in memory.
//!
//! Who reads one has a lock on its name (`names`), and DDL has it alone: what is in memory is
//! what is stored, for as long as the lock is held.

use super::{Relation, Schema, Table, View, keys};
use crate::error::from_store;
use crate::family::{name_of, parent_of};
use crate::names::Name;
use kv_store::{Db, KeyRange, ScanOptions, Span, Tx, TxOptions};
use mysql_types::{Error, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

type Known<T> = Mutex<HashMap<String, Arc<T>>>;

pub struct Catalog {
    db: Db,
    schemas: Known<Schema>,
    /// By schema, then name.
    relations: Mutex<HashMap<String, HashMap<String, Arc<Relation>>>>,
    /// The tables whose foreign keys name a table.
    children: Mutex<HashMap<Name, Arc<[Name]>>>,
}

impl Catalog {
    pub fn new(db: Db) -> Catalog {
        Catalog { db, schemas: Mutex::default(), relations: Mutex::default(), children: Mutex::default() }
    }

    pub async fn schema(&self, name: &str) -> Result<Option<Arc<Schema>>> {
        if let Some(s) = self.schemas.lock().unwrap().get(name) {
            return Ok(Some(s.clone()));
        }
        let Some(s) = self.read::<Schema>(&keys::schema(name)).await?.map(Arc::new) else { return Ok(None) };
        self.schemas.lock().unwrap().insert(name.into(), s.clone());
        Ok(Some(s))
    }

    pub async fn relation(&self, schema: &str, name: &str) -> Result<Option<Arc<Relation>>> {
        if let Some(r) = self.relations.lock().unwrap().get(schema).and_then(|s| s.get(name)) {
            return Ok(Some(r.clone()));
        }
        let Some(mut r) = self.read::<Relation>(&keys::relation(schema, name)).await? else { return Ok(None) };
        if let Relation::Table(t) = &mut r {
            t.stats = self.read(&keys::stats(t.id)).await?.map(Arc::new);
        }
        let r = Arc::new(r);
        self.relations.lock().unwrap().entry(schema.into()).or_default().insert(name.into(), r.clone());
        Ok(Some(r))
    }

    /// The tables whose foreign keys name this one, whether it is there or not.
    pub async fn children(&self, parent: &Name) -> Result<Arc<[Name]>> {
        if let Some(c) = self.children.lock().unwrap().get(parent) {
            return Ok(c.clone());
        }
        let found: Arc<[Name]> = self.list::<Name>(keys::children(parent)).await?.into();
        self.children.lock().unwrap().insert(parent.clone(), found.clone());
        Ok(found)
    }

    /// Every schema, by name. For information_schema and SHOW: they read what is committed and
    /// take no locks, so nothing is kept of it.
    pub async fn schemas(&self) -> Result<Vec<Schema>> {
        self.list(keys::schemas()).await
    }

    /// The tables and views of a schema, by name.
    pub async fn relations(&self, schema: &str) -> Result<Vec<Relation>> {
        self.list(keys::relations(schema)).await
    }

    async fn read<T: DeserializeOwned>(&self, key: &[u8]) -> Result<Option<T>> {
        // A transaction of its own: the user's must not get its snapshot from a look at a name.
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let found = tx.get(key).await.map_err(from_store)?;
        tx.rollback();
        found.map(|b| parse(&b)).transpose()
    }

    async fn list<T: DeserializeOwned>(&self, prefix: Vec<u8>) -> Result<Vec<T>> {
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let mut out = Vec::new();
        let mut rows = tx.scan(KeyRange::from(Span::prefix(prefix)), ScanOptions::default()).map_err(from_store)?;
        loop {
            let batch = rows.next_batch().await.map_err(from_store)?;
            if batch.is_empty() {
                break;
            }
            for (_, v) in batch.iter() {
                out.push(parse(v)?);
            }
        }
        tx.rollback();
        Ok(out)
    }

    /// Begin a change of definitions. It holds the names' locks already.
    pub fn change(&self) -> Result<Change<'_>> {
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        Ok(Change { catalog: self, tx, schemas: Vec::new(), relations: Vec::new(), parents: Vec::new() })
    }
}

/// One DDL statement's work: all of it is there once [`Change::commit`] returns, or none.
pub struct Change<'a> {
    catalog: &'a Catalog,
    /// For the rows a definition's change moves (CREATE INDEX, a copying ALTER).
    pub tx: Tx,
    schemas: Vec<(String, Option<Schema>)>,
    relations: Vec<(String, String, Option<Relation>)>,
    /// Tables that got or lost a child.
    parents: Vec<Name>,
}

impl Change<'_> {
    pub async fn put_schema(&mut self, s: Schema) -> Result<()> {
        self.write(keys::schema(&s.name), Some(&s)).await?;
        self.schemas.push((s.name.clone(), Some(s)));
        Ok(())
    }

    /// Its relations are to be dropped before.
    pub async fn drop_schema(&mut self, name: &str) -> Result<()> {
        self.write::<Schema>(keys::schema(name), None).await?;
        self.schemas.push((name.into(), None));
        Ok(())
    }

    /// A table's definition, in place of `old`'s when it had one: its foreign keys are known at their
    /// parents too.
    pub async fn put_table(&mut self, t: Table, old: Option<&Table>) -> Result<()> {
        if let Some(o) = old {
            self.link(o, false).await?;
        }
        self.link(&t, true).await?;
        self.put(t.schema.clone(), t.name.clone(), Relation::Table(t)).await
    }

    pub async fn put_view(&mut self, v: View) -> Result<()> {
        self.put(v.schema.clone(), v.name.clone(), Relation::View(v)).await
    }

    async fn put(&mut self, schema: String, name: String, r: Relation) -> Result<()> {
        self.write(keys::relation(&schema, &name), Some(&r)).await?;
        self.relations.push((schema, name, Some(r)));
        Ok(())
    }

    /// The definition alone: the old name of a rename, and a view.
    pub async fn forget(&mut self, schema: &str, name: &str) -> Result<()> {
        self.write::<Relation>(keys::relation(schema, name), None).await?;
        self.relations.push((schema.into(), name.into(), None));
        Ok(())
    }

    /// Its foreign keys are no longer known at their parents: before a new name, or another table.
    pub async fn unlink(&mut self, t: &Table) -> Result<()> {
        self.link(t, false).await
    }

    async fn link(&mut self, t: &Table, there: bool) -> Result<()> {
        let me = name_of(t);
        for f in &t.foreign_keys {
            let parent = parent_of(f);
            self.write(keys::child(&parent, &me), there.then_some(&me)).await?;
            self.parents.push(parent);
        }
        Ok(())
    }

    pub async fn drop_table(&mut self, t: &Table) -> Result<()> {
        self.link(t, false).await?;
        self.drop_rows(t)?;
        self.tx.load(keys::stats(t.id).into(), None).await.map_err(from_store)?;
        self.forget(&t.schema, &t.name).await
    }

    /// Every row and index entry of a table whose id nobody will use again.
    pub fn drop_rows(&self, t: &Table) -> Result<()> {
        for i in &t.indexes {
            self.drop_index(t.id, i.id)?;
        }
        Ok(())
    }

    pub fn drop_index(&self, table: u32, index: u32) -> Result<()> {
        self.tx.drop_range(&Span::prefix(keys::index(table, index))).map_err(from_store)
    }

    /// A table id nobody had. Two changes at once wait for each other here, and only here.
    pub async fn new_table_id(&self) -> Result<u32> {
        let key = keys::next_table();
        let index = Span::prefix(key.clone());
        let (mode, wait) = (kv_store::LockMode::Exclusive, kv_store::OnLocked::Wait);
        let last = self.tx.get_locked(&index, &key, mode, wait).await.map_err(from_store)?;
        let id = match last {
            Some(b) => u32::from_be_bytes(b[..].try_into().map_err(|_| broken("a counter"))?),
            None => 1,
        };
        let next = id.checked_add(1).ok_or_else(|| Error::new(1005, "Can't create table: no table id is left"))?;
        self.tx.load(key.into(), Some(next.to_be_bytes().to_vec().into())).await.map_err(from_store)?;
        Ok(id)
    }

    async fn write<T: Serialize>(&self, key: Vec<u8>, value: Option<&T>) -> Result<()> {
        let bytes = value.map(|v| serde_json::to_vec(v).map_err(|e| broken(&e.to_string()))).transpose()?;
        self.tx.load(key.into(), bytes.map(Into::into)).await.map_err(from_store)
    }

    /// Stored, and then known to everybody.
    pub async fn commit(self) -> Result<()> {
        let done = self.tx.commit().await.map_err(from_store);
        // After an error too: whether it was stored isn't sure, so the next reader looks.
        let mut schemas = self.catalog.schemas.lock().unwrap();
        for (name, s) in self.schemas {
            schemas.remove(&name);
            if let (Ok(_), Some(s)) = (&done, s) {
                schemas.insert(name, Arc::new(s));
            }
        }
        drop(schemas);
        let mut children = self.catalog.children.lock().unwrap();
        self.parents.iter().for_each(|p| drop(children.remove(p)));
        drop(children);
        let mut relations = self.catalog.relations.lock().unwrap();
        for (schema, name, r) in self.relations {
            let of = relations.entry(schema).or_default();
            of.remove(&name);
            if let (Ok(_), Some(r)) = (&done, r) {
                of.insert(name, Arc::new(r));
            }
        }
        done.map(|_| ())
    }
}

fn parse<T: DeserializeOwned>(b: &[u8]) -> Result<T> {
    serde_json::from_slice(b).map_err(|e| broken(&e.to_string()))
}

/// The catalog isn't what we wrote: the server's code for a damaged dictionary.
fn broken(why: &str) -> Error {
    Error::new(1033, format!("Incorrect information in the catalog: {why}"))
}
