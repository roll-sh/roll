//! Definitions in the store, and those read so far in memory.
//!
//! Who reads one has a lock on its name (`names`), and DDL has it alone: what is in memory is
//! what is stored, for as long as the lock is held.

use super::programs::Kind;
use super::shelf::Shelf;
use super::{Definition, Event, Index, IndexKind, RULES, Relation, Routine, Schema, Stats, Table, View, keys};
use crate::api::Killer;
use crate::error::from_store;
use crate::family::{name_of, parent_of};
use crate::kept::Room;
use crate::names::Name;
use crate::upkeep::{GLANCE, SAMPLE, row_estimate, sample};
use kv_store::{Batch, Cursor, Db, KeyRange, ScanOptions, Span, Tx, TxOptions};
use mysql_types::{Error, Result};
use serde::Serialize;
use tenant_log::Newer;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a count of a table's rows is good for.
const RECOUNT: Duration = Duration::from_secs(10);

type Known<T> = Mutex<HashMap<String, Arc<T>>>;

pub struct Catalog {
    db: Db,
    read: Arc<Read>,
    /// What goes when its memory is needed.
    pub kept: Arc<Shelf>,
    /// The last table id given to anybody.
    given_id: Mutex<u32>,
    /// Temporary tables that a crash left are gone.
    pub swept: tokio::sync::OnceCell<()>,
    /// When a table's rows were counted, by its id, and how many changed since.
    counts: Mutex<HashMap<u32, (Instant, u64)>>,
}

/// What was read, and is as it's stored until a change of it is ([`Forgets`]).
#[derive(Default)]
struct Read {
    schemas: Known<Schema>,
    /// The tables whose foreign keys name a table.
    children: Mutex<HashMap<Name, Arc<[Name]>>>,
    /// Counts the changes. What was read while one was stored may be from before it, and isn't kept.
    changes: AtomicU64,
    /// When a table got other rows or a new index, by name: a snapshot from before hasn't got them. Kept
    /// for as long as the engine is open, which is as long as a transaction can be.
    moved: Mutex<HashMap<Name, Instant>>,
}

impl Catalog {
    pub fn new(db: Db, room: Option<Arc<dyn Room>>) -> Catalog {
        Catalog { db, read: Arc::default(), kept: Shelf::new(room), counts: Mutex::default(), swept: Default::default(), given_id: Mutex::new(0) }
    }

    pub async fn schema(&self, name: &str) -> Result<Option<Arc<Schema>>> {
        if let Some(s) = self.read.schemas.lock().unwrap().get(name) {
            return Ok(Some(s.clone()));
        }
        let changes = self.read.changes.load(Ordering::Acquire);
        let Some(s) = self.read::<Schema>(&keys::schema(name)).await?.map(Arc::new) else { return Ok(None) };
        let mut schemas = self.read.schemas.lock().unwrap();
        if self.read.changes.load(Ordering::Acquire) == changes {
            schemas.insert(name.into(), s.clone());
        }
        Ok(Some(s))
    }

    pub async fn relation(&self, schema: &str, name: &str) -> Result<Option<Arc<Relation>>> {
        if let Some(r) = self.kept.relation(schema, name) {
            return self.counted(schema, name, r).await.map(Some);
        }
        // Not only at a statement's beginning: it may have gone, and be used next in a trigger's or a function's.
        crate::walk::deep(self.read_relation(schema, name)).await
    }

    async fn read_relation(&self, schema: &str, name: &str) -> Result<Option<Arc<Relation>>> {
        let changes = self.read.changes.load(Ordering::Acquire);
        let Some((mut r, mut bytes)) = self.read_sized::<Relation>(&keys::relation(schema, name)).await? else { return Ok(None) };
        if let Relation::Table(t) = &mut r {
            let (mut stats, more) = match self.read_sized::<Stats>(&keys::stats(t.id)).await {
                // Only a guess, which can be made anew.
                Err(e) if e.message == NEWER => Default::default(),
                read => read?.unwrap_or_default(),
            };
            bytes += more;
            stats.rows = row_estimate(&self.db, t).await?;
            stats = self.looked_at(t, stats).await?;
            Arc::make_mut(t).stats = Some(Arc::new(stats));
            self.counts.lock().unwrap().insert(t.id, (Instant::now(), 0));
        }
        Ok(Some(self.kept.put_relation(schema, name, Arc::new(r), bytes, || self.read.changes.load(Ordering::Acquire) == changes)))
    }

    /// The same relation, its rows counted anew when that was a while ago: a plan for a table of ten
    /// rows is a bad one for a million.
    async fn counted(&self, schema: &str, name: &str, r: Arc<Relation>) -> Result<Arc<Relation>> {
        let Relation::Table(t) = &*r else { return Ok(r) };
        let Some(stats) = &t.stats else { return Ok(r) };
        let lately = |(at, changed): &(Instant, u64)| at.elapsed() < RECOUNT && changed * 5 <= stats.rows;
        if self.counts.lock().unwrap().get(&t.id).is_some_and(lately) {
            return Ok(r);
        }
        // Seldom, and wherever a statement is by then: in a trigger's, a function's.
        crate::walk::deep(self.recounted(schema, name, &r, t, stats)).await
    }

    async fn recounted(&self, schema: &str, name: &str, r: &Arc<Relation>, t: &Table, stats: &Stats) -> Result<Arc<Relation>> {
        let rows = row_estimate(&self.db, t).await?;
        self.counts.lock().unwrap().insert(t.id, (Instant::now(), 0));
        if rows.abs_diff(stats.rows) * 5 <= stats.rows {
            return Ok(r.clone());
        }
        let new = Arc::new(Relation::Table(Arc::new(Table { stats: Some(Arc::new(self.looked_at(t, Stats { rows, ..stats.clone() }).await?)), ..t.clone() })));
        self.kept.replace_relation(schema, name, r, &new);
        Ok(new)
    }

    /// How many entries these ranges have now, counted while they are few. (Counted, because an estimate knows entries
    /// that are deleted too, and every job that is done was one that waits. A backlog has thousands.)
    pub async fn look(&self, ranges: &[kv_store::KeyRange]) -> Result<crate::planner::Looked> {
        const FEW: usize = 4096;
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let (mut seen, mut about) = (0, 0);
        for r in ranges {
            let options = kv_store::ScanOptions { keys_only: true, limit_hint: FEW, ..Default::default() };
            let mut scan = tx.scan(r.clone(), options).map_err(from_store)?;
            while seen < FEW {
                match scan.next_batch().await.map_err(from_store)?.len() {
                    0 => break,
                    n => seen += n,
                }
            }
            if seen >= FEW {
                about += self.db.estimate_within(r, FEW).await.map_err(from_store)?.rows as usize;
            }
        }
        tx.rollback().await.map_err(from_store)?;
        Ok(crate::planner::Looked { least: seen as f64, about: seen.max(about) as f64 })
    }

    /// What is known of a table's indexes, found anew when it is twice as large as it was then, or half:
    /// nobody has to say ANALYZE TABLE for a plan that fits.
    async fn looked_at(&self, t: &Table, stats: Stats) -> Result<Stats> {
        let sorted = |i: &Index| !matches!(i.kind, IndexKind::Hidden | IndexKind::FullText);
        let fits = stats.sampled > 0 && stats.sampled / 2 <= stats.rows && stats.rows / 2 <= stats.sampled
            && t.indexes.iter().filter(|i| sorted(i)).all(|i| stats.distinct.contains_key(&i.id));
        if stats.rows < 100 || fits {
            return Ok(stats);
        }
        let new = sample(&self.db, t, GLANCE, None).await?;
        // Kept for the next time the database is loaded. Nothing waits for it, or needs it.
        let bytes = serde_json::to_vec(&new).map_err(|e| broken(&e.to_string()))?;
        let (db, key) = (self.db.clone(), keys::stats(t.id));
        tokio::spawn(async move {
            let Ok(tx) = db.begin(TxOptions::default()) else { return };
            if tx.load(key.into(), Some(bytes.into())).await.is_ok() {
                let _ = tx.commit().await;
            }
        });
        Ok(new)
    }

    /// Rows of a table were written: enough of them make its count old.
    pub fn wrote(&self, table: u32, rows: u64) {
        if let Some((_, changed)) = self.counts.lock().unwrap().get_mut(&table) {
            *changed = changed.saturating_add(rows);
        }
    }

    /// ANALYZE TABLE. Its name is locked for use.
    pub async fn analyze(&self, t: &Table, reads: kv_store::Reads) -> Result<()> {
        let stats = sample(&self.db, t, SAMPLE, Some(reads)).await?;
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let bytes = serde_json::to_vec(&stats).map_err(|e| broken(&e.to_string()))?;
        tx.load(keys::stats(t.id).into(), Some(bytes.into())).await.map_err(from_store)?;
        tx.commit().await.map_err(from_store)?;
        if let Some(old) = self.kept.relation(&t.schema, &t.name).filter(|r| matches!(&**r, Relation::Table(o) if o.id == t.id && o.version == t.version)) {
            let new = Arc::new(Relation::Table(Arc::new(Table { stats: Some(Arc::new(stats)), ..t.clone() })));
            self.kept.replace_relation(&t.schema, &t.name, &old, &new);
        }
        Ok(())
    }

    /// The tables whose foreign keys name this one, whether it is there or not.
    pub async fn children(&self, parent: &Name) -> Result<Arc<[Name]>> {
        if let Some(c) = self.read.children.lock().unwrap().get(parent) {
            return Ok(c.clone());
        }
        let changes = self.read.changes.load(Ordering::Acquire);
        let found: Arc<[Name]> = self.list::<Name>(keys::children(parent)).await?.into();
        let mut children = self.read.children.lock().unwrap();
        if self.read.changes.load(Ordering::Acquire) == changes {
            children.insert(parent.clone(), found.clone());
        }
        Ok(found)
    }

    /// 1412 for a snapshot taken before the table was made anew.
    pub fn seen_since(&self, name: &Name, snapshot: Instant) -> Result<()> {
        match self.read.moved.lock().unwrap().get(name) {
            Some(at) if *at >= snapshot => Err(Error::new(1412, "Table definition has changed, please retry transaction")),
            _ => Ok(()),
        }
    }

    /// A relation as it is committed, without its statistics.
    pub async fn committed(&self, schema: &str, name: &str) -> Result<Option<Relation>> {
        self.read(&keys::relation(schema, name)).await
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

    /// A procedure or a function, by [`Kind::name`].
    pub async fn routine(&self, n: &Name) -> Result<Option<Arc<Routine>>> {
        if let Some(r) = self.kept.routine(n) {
            return Ok(Some(r));
        }
        crate::walk::deep(self.read_routine(n)).await
    }

    async fn read_routine(&self, n: &Name) -> Result<Option<Arc<Routine>>> {
        let changes = self.read.changes.load(Ordering::Acquire);
        let Some((r, bytes)) = self.read_sized::<Routine>(&keys::program(n)).await? else { return Ok(None) };
        Ok(Some(self.kept.put_routine(n, Arc::new(r), bytes, || self.read.changes.load(Ordering::Acquire) == changes)))
    }

    pub async fn event(&self, n: &Name) -> Result<Option<Event>> {
        self.read(&keys::program(n)).await
    }

    /// The functions, then the procedures of a schema, by name; as [`Catalog::relations`].
    pub async fn routines(&self, schema: &str) -> Result<Vec<Routine>> {
        let mut all: Vec<Routine> = self.list(keys::program(&Kind::Function.name(schema, ""))).await?;
        all.extend(self.list::<Routine>(keys::program(&Kind::Procedure.name(schema, ""))).await?);
        Ok(all)
    }

    pub async fn events(&self, schema: &str) -> Result<Vec<Event>> {
        self.list(keys::program(&Kind::Event.name(schema, ""))).await
    }

    async fn read<T: Definition>(&self, key: &[u8]) -> Result<Option<T>> {
        Ok(self.read_sized(key).await?.map(|(t, _)| t))
    }

    /// The same, and what it takes in memory.
    async fn read_sized<T: Definition>(&self, key: &[u8]) -> Result<Option<(T, usize)>> {
        // A transaction of its own: the user's must not get its snapshot from a look at a name.
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let found = tx.get(key).await.map_err(from_store)?;
        tx.rollback().await.map_err(from_store)?;
        let Some(b) = found else { return Ok(None) };
        let measure = thread_heap::Measure::begin();
        let t = parse(&b)?;
        Ok(Some((t, measure.held() + size_of::<T>())))
    }

    pub async fn list<T: Definition>(&self, prefix: Vec<u8>) -> Result<Vec<T>> {
        let mut all = self.each(prefix)?;
        let mut out = Vec::new();
        while let Some(t) = all.next(&|_| true).await? {
            out.push(t);
        }
        Ok(out)
    }

    /// [`Catalog::list`] one at a time, for what may be more than there is memory for: the definitions
    /// of all tables.
    pub fn each<T: Definition>(&self, prefix: Vec<u8>) -> Result<Each<T>> {
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        let before = prefix.len();
        let rows = tx.scan(KeyRange::from(Span::prefix(prefix)), ScanOptions::default()).map_err(from_store)?;
        Ok(Each { _tx: tx, rows, batch: Batch::default(), at: 0, before, of: PhantomData })
    }

    /// A table id for whoever then works with it for long, as a copy of a table does. It is committed at once, so nobody waits for that
    /// work: what never becomes a table's is lost, and nobody gets it again.
    pub async fn new_table_id(&self, killer: &Killer) -> Result<u32> {
        let change = self.change()?;
        let id = change.new_table_id(killer).await?;
        change.commit().await?;
        Ok(id)
    }

    /// Begin a change of definitions. It holds the names' locks already.
    pub fn change(&self) -> Result<Change<'_>> {
        let tx = self.db.begin(TxOptions::default()).map_err(from_store)?;
        Ok(Change { catalog: self, tx, schemas: Vec::new(), relations: Vec::new(), parents: Vec::new(), moved: Vec::new(), routines: Vec::new() })
    }
}

/// One DDL statement's work: all of it is there once [`Change::commit`] returns, or none.
pub struct Change<'a> {
    catalog: &'a Catalog,
    /// For the rows a definition's change moves (CREATE INDEX, a copying ALTER).
    pub tx: Tx,
    schemas: Vec<String>,
    relations: Vec<(String, String)>,
    /// Tables that got or lost a child.
    parents: Vec<Name>,
    moved: Vec<Name>,
    routines: Vec<Name>,
}

impl Change<'_> {
    pub async fn put_schema(&mut self, s: Schema) -> Result<()> {
        self.write(keys::schema(&s.name), Some(&s)).await?;
        self.schemas.push(s.name);
        Ok(())
    }

    /// Its relations are to be dropped before.
    pub async fn drop_schema(&mut self, name: &str) -> Result<()> {
        self.write::<Schema>(keys::schema(name), None).await?;
        self.schemas.push(name.into());
        Ok(())
    }

    /// A table's definition, in place of `old`'s when it had one: its foreign keys are known at their
    /// parents too.
    pub async fn put_table(&mut self, t: Table, old: Option<&Table>) -> Result<()> {
        if let Some(o) = old {
            self.link(o, false).await?;
        }
        self.link(&t, true).await?;
        // The same rows under the same indexes are there for a snapshot from before.
        let new_index = |o: &Table| t.indexes.iter().any(|i| !o.indexes.iter().any(|p| p.id == i.id));
        if old.is_none_or(|o| o.id != t.id || new_index(o) || o.partitioning != t.partitioning) {
            self.moved.push(name_of(&t));
        }
        self.put(t.schema.clone(), t.name.clone(), Relation::Table(Arc::new(t))).await
    }

    pub async fn put_view(&mut self, v: View) -> Result<()> {
        self.put(v.schema.clone(), v.name.clone(), Relation::View(v)).await
    }

    async fn put(&mut self, schema: String, name: String, r: Relation) -> Result<()> {
        self.write(keys::relation(&schema, &name), Some(&r)).await?;
        self.relations.push((schema, name));
        Ok(())
    }

    /// The definition alone: the old name of a rename, and a view.
    pub async fn forget(&mut self, schema: &str, name: &str) -> Result<()> {
        self.write::<Relation>(keys::relation(schema, name), None).await?;
        self.relations.push((schema.into(), name.into()));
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
        self.drop_rows(t).await?;
        self.forget(&t.schema, &t.name).await
    }

    /// A temporary table's id is known, or no more.
    pub async fn mark_temporary(&self, table: u32, there: bool) -> Result<()> {
        self.write(keys::temporary(table), there.then_some(&table)).await
    }

    /// An index of a table has entries before the table's definition has it, or no more.
    pub async fn mark_unfinished(&self, table: u32, index: u32, there: bool) -> Result<()> {
        self.write(keys::unfinished(table, index), there.then_some(&(table, index))).await
    }

    /// One of the two notes is there, whatever this process believes.
    pub async fn is_marked(&self, key: Vec<u8>) -> Result<bool> {
        Ok(self.tx.get(&key).await.map_err(from_store)?.is_some())
    }

    /// A table is as good as new to a snapshot from before, whatever changed.
    pub fn made_anew(&mut self, n: Name) {
        self.moved.push(n);
    }

    /// What was counted of a table whose id nobody will use again: its rows, and the numbers it gave.
    pub async fn drop_counts(&self, table: u32) -> Result<()> {
        self.tx.load(keys::stats(table).into(), None).await.map_err(from_store)?;
        for counter in [table as u64, table as u64 | crate::statement::HIDDEN] {
            self.tx.drop_counter(counter).await.map_err(from_store)?;
        }
        Ok(())
    }

    /// Every row and index entry of a table whose id nobody will use again.
    pub async fn drop_rows(&self, t: &Table) -> Result<()> {
        self.drop_counts(t.id).await?;
        for i in &t.indexes {
            self.drop_index(t.id, i.id)?;
        }
        Ok(())
    }

    /// Every row and index entry of a partition whose number nobody will use again.
    pub fn drop_partition(&self, t: &Table, partition: u32) -> Result<()> {
        t.indexes.iter().try_for_each(|i| self.tx.drop_range(&Span::prefix(crate::partitions::prefix(t.id, i.id, partition))).map_err(from_store))
    }

    pub fn drop_index(&self, table: u32, index: u32) -> Result<()> {
        self.tx.drop_range(&Span::prefix(keys::index(table, index))).map_err(from_store)
    }

    /// A table id nobody had. Two changes at once wait for each other here, and only here: until this one is over, which has to be soon
    /// ([`Catalog::new_table_id`]).
    pub async fn new_table_id(&self, killer: &Killer) -> Result<u32> {
        let key = keys::next_table();
        let index = Span::prefix(key.clone());
        let (mode, wait) = (kv_store::LockMode::Exclusive, kv_store::OnLocked::Wait);
        let last = killer.guard(std::pin::pin!(self.tx.get_locked(&index, &key, mode, wait))).await?.map_err(from_store)?;
        let id = match last {
            Some(b) => u32::from_be_bytes(b[..].try_into().map_err(|_| broken("a counter"))?),
            None => 1,
        };
        // Another change may have let go of the counter's lock and not be visible yet: two tables of one
        // id would share their rows.
        let id = {
            let mut given = self.catalog.given_id.lock().unwrap();
            *given = id.max(*given + 1);
            *given
        };
        let next = id.checked_add(1).ok_or_else(|| Error::new(1005, "Can't create table: no table id is left"))?;
        self.tx.load(key.into(), Some(next.to_be_bytes().to_vec().into())).await.map_err(from_store)?;
        Ok(id)
    }

    /// A routine or an event, under [`Kind::name`]; `None` drops it.
    pub async fn put_program<T: Serialize>(&mut self, n: Name, p: Option<&T>) -> Result<()> {
        self.write(keys::program(&n), p).await?;
        self.routines.push(n);
        Ok(())
    }

    async fn write<T: Serialize>(&self, key: Vec<u8>, value: Option<&T>) -> Result<()> {
        let bytes = value.map(|v| serde_json::to_vec(v).map_err(|e| broken(&e.to_string()))).transpose()?;
        // (Without the room it was written into, up to as much again: the store keeps it so until it is merged.)
        self.tx.load(key.into(), bytes.map(|b| b.into_boxed_slice().into())).await.map_err(from_store)
    }

    /// Stored, and then known to everybody.
    pub async fn commit(self) -> Result<()> {
        let Change { catalog, tx, schemas, relations, parents, moved, routines } = self;
        let forgets = Forgets { read: catalog.read.clone(), kept: catalog.kept.clone(), schemas, relations, parents, moved, routines };
        tx.commit_holding(forgets).await.map(drop).map_err(from_store)
    }
}

/// What a change was about, read before it. The commit has this, and lets go of it as soon as others see it: also if nobody waits
/// for that any more. After an error too: whether it was stored isn't sure, so the next reader looks. (Whoever goes on with what was
/// there before writes rows that nobody finds. The names of the statement go with its caller all the same, so somebody may still begin
/// with it until then: a statement is to be ended, and not dropped.)
struct Forgets {
    read: Arc<Read>,
    kept: Arc<Shelf>,
    schemas: Vec<String>,
    relations: Vec<(String, String)>,
    parents: Vec<Name>,
    moved: Vec<Name>,
    routines: Vec<Name>,
}

impl Drop for Forgets {
    fn drop(&mut self) {
        self.read.changes.fetch_add(1, Ordering::AcqRel);
        // (While a commit unwinds a second panic would end the process.)
        let mut schemas = self.read.schemas.lock().unwrap_or_else(PoisonError::into_inner);
        self.schemas.iter().for_each(|s| drop(schemas.remove(s)));
        drop(schemas);
        let mut children = self.read.children.lock().unwrap_or_else(PoisonError::into_inner);
        self.parents.iter().for_each(|p| drop(children.remove(p)));
        drop(children);
        let mut moved = self.read.moved.lock().unwrap_or_else(PoisonError::into_inner);
        moved.extend(self.moved.drain(..).map(|n| (n, Instant::now())));
        drop(moved);
        self.kept.forget_routines(&self.routines);
        // They are read again when they're named next, a table with its count.
        self.kept.forget_relations(self.relations.iter().map(|(schema, name)| (schema.as_str(), name.as_str())));
    }
}

/// Definitions, in the order of their names.
///
/// (A program's are in lower case, whatever its own is.)
pub struct Each<T> {
    /// Dropped, it would end, and the rows with it.
    _tx: Tx,
    rows: Cursor,
    batch: Batch,
    at: usize,
    /// What the keys have before the name.
    before: usize,
    of: PhantomData<fn() -> T>,
}

impl<T: Definition> Each<T> {
    /// The next one whose name is `wanted`.
    pub async fn next(&mut self, wanted: &(dyn Fn(&str) -> bool + Sync)) -> Result<Option<T>> {
        loop {
            if self.at == self.batch.len() {
                self.batch = self.rows.next_batch().await.map_err(from_store)?;
                self.at = 0;
                if self.batch.is_empty() {
                    return Ok(None);
                }
            }
            self.at += 1;
            let name = &self.batch.key(self.at - 1)[self.before..];
            if std::str::from_utf8(name).is_ok_and(wanted) {
                return parse(self.batch.value(self.at - 1)).map(Some);
            }
        }
    }
}

/// The version of the definitions in the store, accounts among them. A definition's version says how the rows and keys of its table
/// are written too. Nothing writes one yet, and what has none is 1; from 2 on a definition is `{"v":2,"is":…}`, with its version
/// first. A release that raises this reads such a one, and only a later release writes it (docs/databases/README.md, "What a release
/// may write").
const KNOWS: u32 = 1;

/// A definition as it is stored, if this release knows its version.
pub fn parse<T: Definition>(b: &[u8]) -> Result<T> {
    #[derive(serde::Deserialize)]
    struct Only {
        v: u32,
    }
    // (None of 1 has a `v` in front.)
    if b.starts_with(b"{\"v\":")
        && let Ok(Only { v }) = serde_json::from_slice(b)
    {
        Newer::check("a definition", Some(v), KNOWS).map_err(newer)?;
    }
    let read: T = serde_json::from_slice(b).map_err(|e| broken(&e.to_string()))?;
    Newer::check("an index's or a partitioning's rules", read.rules(), RULES).map_err(newer)?;
    Ok(read)
}

/// Another node wrote it, of a release that this one doesn't know. The client may try again: it may be served by such a node then, and
/// nothing is wrong with what is stored.
fn newer(e: Newer) -> Error {
    tracing::warn!(error = %e, "mysql: a definition isn't read on this node");
    Error::new(1030, NEWER)
}

const NEWER: &str = "A newer release of roll wrote this definition, and the node that serves the database just now doesn't know it. Nothing was done; try again later";

/// The catalog isn't what we wrote: the server's code for a damaged dictionary.
fn broken(why: &str) -> Error {
    Error::new(1033, format!("Incorrect information in the catalog: {why}"))
}
