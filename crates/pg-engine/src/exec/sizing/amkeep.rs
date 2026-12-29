//! The size models of GIN and GiST indexes, kept for every session and carried along with
//! the table's commits (`txn::watch`, each in its index's model slot). The planner asks for
//! an index's pages in every plan: made from the table's rows after each write, one row
//! written and one search cost a read of the whole table.
//!
//! What a commit does to the index's pages is what it did to PostgreSQL's:
//!
//! - GIN with its pending list on (`fastupdate`): a new row version that isn't heap-only puts
//!   its keys there, a deletion or an update takes nothing away until VACUUM. The entry tree
//!   doesn't change, so of the model only its page counts and its list's last page are kept,
//!   not the keys. Without the list the tree grows: its pages are counted again once the
//!   table has changed by a part of its rows, and at once while it is small.
//! - GiST: the writers have logged each entry they inserted (`gistlog`), which goes into the
//!   kept tree; the commits say which row an entry's tuple is.
//!
//! VACUUM, REINDEX and whatever gives the table or the index other files make the model from
//! the rows again. So does a transaction that changed the catalog itself (its index may be
//! nobody else's), for itself.

use super::*;
use crate::catalog::ginsim::tid_code;
use crate::exec::derive;
use crate::txn::watch::{State, slot};
use std::hash::BuildHasher;

/// Commits' writes: the commit's time, a data key and its new row (None: deleted).
type Written = Vec<(u64, Vec<u8>, Option<bytes::Bytes>)>;

/// A table whose GIN index without a pending list is modelled afresh after every write.
const SMALL: usize = 2048;

/// What a kept model was made for: another one is made when it is no longer this.
#[derive(Clone, PartialEq)]
struct For {
    files: (Option<u32>, Option<u32>),
    fastupdate: bool,
    /// GIN: the build and the VACUUMs since. GiST: the history's number.
    history: u64,
    /// What the index computes for the sessions that share it (`derive::form`).
    form: u64,
}

struct GinKept {
    this: For,
    model: GinMade,
    /// It was made of the rows as of then.
    ts: u64,
    /// The rows it was made of, and those written since that aren't in it.
    rows: usize,
    missing: usize,
}

pub(super) fn fastupdate(bix: &BoundIndex) -> bool {
    option(&bix.index.options, "fastupdate").is_none_or(|v| !matches!(v.to_ascii_lowercase().as_str(), "off" | "false" | "0"))
}

/// The TID of the stored row `val` of key `k` while the heap has that version: the one stored
/// with it, if the tuple there is still that row's and its writer's. (A version that went in frozen names
/// nobody.) A row without (one an engine before 2026-12-24 altered) is found by its writer.
pub(super) fn written_at(heap: &Heap, k: &[u8], val: &[u8], v: &Vis) -> Option<Tid> {
    Writer::of(val)?.at(heap, k, v)
}

/// What `written_at` takes of a stored row: its writer, and the TID stored with it.
#[derive(Clone, Copy)]
pub(super) struct Writer(u64, Option<Tid>);

impl Writer {
    pub(super) fn of(val: &[u8]) -> Option<Writer> {
        Some(Writer(crate::exec::scan::row_xmin(val).ok()?, crate::exec::scan::stored_tid(val)))
    }

    /// `written_at` of the row of key `k`.
    pub(super) fn at(self, heap: &Heap, k: &[u8], v: &Vis) -> Option<Tid> {
        let Writer(xmin, tid) = self;
        let its = |x: u64| x == xmin || x < crate::txn::xids::FIRST_NORMAL_XID;
        match tid {
            Some(tid) => (heap.tuple(tid).is_some_and(|t| its(t.xmin)) && heap.key_at(tid) == Some(k)).then_some(tid),
            None => heap.locate_seen(k, v, &its),
        }
    }
}

/// The entry each of the written `rows` (data key, stored row) has in GiST index `bix`: its key's
/// `sum`, None where a partial index leaves the row out. None: that can't be told.
#[allow(clippy::type_complexity)]
fn entries_of(t: &Table, bix: &BoundIndex, rows: Vec<(&Vec<u8>, &bytes::Bytes)>, ctx: &ExecCtx) -> Option<HashMap<(Vec<u8>, bytes::Bytes), Option<u64>>> {
    if rows.is_empty() {
        return Some(Default::default());
    }
    let read = rows
        .iter()
        .map(|(k, val)| Some(((*k).clone(), crate::exec::search::spliced(&ctx.sess.db, k, (*val).clone())?)))
        .collect::<Option<Vec<_>>>()?;
    let made = derive::values_of(t, bix, &read, ctx, |_, vals| gist_entry_key(bix, vals.first()).ok()?.map(|k| sum(&k))).ok()??;
    Some(rows.into_iter().zip(made).map(|((k, v), m)| ((k.clone(), v.clone()), m)).collect())
}

/// Entries given to written rows whose keys were compared, and those of them whose keys differed (the
/// model is made again then: never in normal use), for tests.
#[doc(hidden)]
pub static GIST_KEYS: [crate::counter::Counter; 2] = [const { crate::counter::Counter::new() }; 2];

/// Whether a written row's key (its `sum`; None: the index leaves it out) is that of the entry it is given.
fn same_key(row: Option<u64>, entry: Option<u64>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if entry.is_some() {
        GIST_KEYS[(row != entry) as usize].fetch_add(1, Relaxed);
    }
    row == entry
}

/// A checksum of an entry's key. An entry's row must have its key: whatever else goes wrong in
/// telling which entry a written row has (`entry_of`), a scan by the wrong one would give rows its
/// condition doesn't hold for, and miss some.
pub(super) fn sum(k: &Option<crate::catalog::gistsim::Key>) -> u64 {
    use crate::catalog::gistsim::Key;
    use std::hash::{Hash, Hasher};
    let mut h = crate::exec::fasthash::FastState::default().build_hasher();
    match k {
        None => 0u8.hash(&mut h),
        // (-0 is 0.)
        Some(Key::Box(b)) => (1u8, [b.hx, b.hy, b.lx, b.ly].map(|f| (f + 0.0).to_bits())).hash(&mut h),
        Some(Key::Range(r)) => (2u8, r.empty, r.lower, r.lower_inc, r.upper, r.upper_inc).hash(&mut h),
    }
    h.finish()
}

/// The last version of each row written, in the order they were written first.
fn latest(w: Written) -> Vec<(Vec<u8>, Option<bytes::Bytes>)> {
    let mut at: HashMap<Vec<u8>, usize> = HashMap::with_capacity(w.len());
    let mut out: Vec<(Vec<u8>, Option<bytes::Bytes>)> = Vec::with_capacity(w.len());
    for (_, k, v) in w {
        match at.get(&k) {
            Some(&i) => out[i].1 = v,
            None => {
                at.insert(k.clone(), out.len());
                out.push((k, v));
            }
        }
    }
    out
}

/// GIN index `bix`'s pages and statistics (outer None: not for this transaction, whose
/// catalog is its own; inner: not modelled).
pub(super) fn gin_sizes(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<Option<GinSizes>>> {
    if ctx.txn.borrow().has_own_catalog() {
        return Ok(None);
    }
    let known = bix.keys.len() == 1 && gin_keys_known(&bix.keys[0].ty(), bix.index.columns.first().map_or(0, |c| c.opclass));
    if !known || !ensure(t, indexes, ctx)? {
        return Ok(Some(None));
    }
    // (Its values can't be computed for a reader: that is known without reading the rows.)
    if !crate::session::maintain::columns_only(bix) && derive::keys_of(t, bix, ctx).is_none() {
        return Ok(Some(None));
    }
    let db = &ctx.sess.db;
    let (index, cat) = (bix.index.oid, ctx.catalog());
    // (Again where another planner made it anew while this one waited for it: `search::structure`.)
    loop {
        let this = For {
            files: (cat.relfilenode(t.oid), cat.relfilenode(index)),
            fastupdate: fastupdate(bix),
            history: db.relfiles.of(t.oid).read().gin_built.get(&index).map_or(0, |h| h.len() as u64),
            form: derive::form(t, &bix.index, ctx),
        };
        let seen = db.watch.state(t.oid, slot(index, true));
        let mut was = 0;
        if let Some(st) = &seen {
            let mut g = crate::exec::search::held(st, ctx)?;
            was = g.downcast_ref::<GinWas>().map_or(0, |w| w.0);
            if let Some(k) = g.downcast_mut::<GinKept>()
                && k.this == this
                && let Some(w) = db.watch.pending_to(t.oid, slot(index, true), st, k.ts, u64::MAX)
            {
                match k.follow(t, bix, w, ctx) {
                    Ok(true) => return Ok(Some(k.sizes())),
                    Ok(false) => {}
                    Err(e) => {
                        // (The writes it took off the log aren't all in it.)
                        *g = Box::new(());
                        db.watch.forget_index(t.oid, slot(index, true), st);
                        return Err(e);
                    }
                }
            }
        }
        let st: State = Arc::new(parking_lot::Mutex::new(Box::new(())));
        let mut g = crate::exec::search::held(&st, ctx)?;
        let Some(pin) = crate::exec::search::registered(t, slot(index, true), seen, &st, ctx)? else { continue };
        let start = index_prefix(t.oid, 0);
        let mut rows = 0;
        let raw = db.store.scan(&start, &prefix_end(&start), pin.ts).inspect(|_| rows += 1);
        let made = gin_model_of(t, bix, raw, ctx);
        return match made {
            Ok(mut model) => {
                if let GinMade::Model(m) = &mut model {
                    m.forget_entries();
                    m.at_least(was);
                }
                let kept = GinKept { this, model, ts: pin.ts, rows, missing: 0 };
                let n = kept.sizes();
                *g = Box::new(kept);
                Ok(Some(n))
            }
            Err(e) => {
                db.watch.forget_index(t.oid, slot(index, true), &st);
                Err(e)
            }
        };
    }
}

/// A clean close is ahead: the kept GIN models take the writes committed since they were last asked, as the next plan would
/// have had them (`GinKept::follow`). Only indexes on columns: no function runs because the database closes, nor to find
/// those.
pub fn catch_up(ctx: &ExecCtx) -> Result<()> {
    let (db, cat) = (&ctx.sess.db, ctx.catalog());
    for ix in cat.indexes.values().filter(|ix| ix.method == "gin") {
        let Some(st) = db.watch.state(ix.table, slot(ix.oid, true)) else { continue };
        let Some(t) = cat.tables.get(&ix.table) else { continue };
        let indexes = crate::sql::binder::only_looking(|| crate::sql::binder::bound_indexes(t, ctx))?;
        let Some(bix) = indexes.iter().find(|b| b.index.oid == ix.oid).filter(|b| crate::session::maintain::columns_only(b)) else { continue };
        let mut g = st.lock();
        let Some(k) = g.downcast_mut::<GinKept>() else { continue };
        let Some(w) = db.watch.pending_to(t.oid, slot(ix.oid, true), &st, k.ts, u64::MAX) else { continue };
        if !matches!(k.follow(t, bix, w, ctx), Ok(true)) {
            *g = Box::new(());
            db.watch.forget_index(t.oid, slot(ix.oid, true), &st);
        }
    }
    Ok(())
}

const KEPT: u8 = 1;

/// The GIN models to keep over a clean close: each that has every committed write, by its table and index.
pub(super) fn gin_encoded(db: &Database, cat: &Catalog) -> Option<Vec<u8>> {
    let mut out = vec![KEPT];
    for ix in cat.indexes.values().filter(|ix| ix.method == "gin") {
        let Some(st) = db.watch.state(ix.table, slot(ix.oid, true)) else { continue };
        let g = st.lock();
        let Some(k) = g.downcast_ref::<GinKept>() else { continue };
        if !db.watch.pending_to(ix.table, slot(ix.oid, true), &st, k.ts, u64::MAX).is_some_and(|w| w.is_empty()) {
            continue;
        }
        let model = match &k.model {
            GinMade::Model(m) => m.summary(),
            GinMade::About(pages) => Some([*pages, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            GinMade::Not => None,
        };
        let (Some(model), (Some(heap), Some(files))) = (model, k.this.files) else { continue };
        let head = [ix.table.into(), ix.oid.into(), heap.into(), files.into(), k.this.fastupdate.into(), k.this.form, k.rows as u64, k.missing as u64];
        head.iter().chain(&model).for_each(|v| out.extend_from_slice(&v.to_be_bytes()));
    }
    (out.len() > 1).then_some(out)
}

/// The database is open and no session has written yet: the models `gin_encoded` kept are asked again, and see every commit from
/// here on. (Of the tables in `reset`, just emptied, they aren't.)
pub(super) fn gin_restore(db: &Database, kept: &[u8], reset: &[u32]) {
    let Some((&KEPT, body)) = kept.split_first() else { return };
    let cat = db.catalog();
    let ts = db.store.visible_ts();
    let (records, []) = body.as_chunks::<{ 18 * 8 }>() else { return };
    for r in records {
        let v: Vec<u64> = r.as_chunks::<8>().0.iter().map(|b| u64::from_be_bytes(*b)).collect();
        let Ok(model) = <[u64; 10]>::try_from(&v[8..]) else { return };
        let (Ok(table), Ok(index)) = (u32::try_from(v[0]), u32::try_from(v[1])) else { return };
        let files = (cat.relfilenode(table), cat.relfilenode(index));
        if reset.contains(&table) || files != (u32::try_from(v[2]).ok(), u32::try_from(v[3]).ok()) {
            continue;
        }
        let model = match model[9] {
            0 => crate::catalog::ginsim::GinIndex::of_summary(&model).map(GinMade::Model),
            _ => Some(GinMade::About(model[0])),
        };
        let Some(model) = model else { continue };
        let this = For { files, fastupdate: v[4] == 1, history: 0, form: v[5] };
        let kept = GinKept { this, model, ts, rows: v[6] as usize, missing: v[7] as usize };
        db.watch.replace(table, slot(index, true), None, Arc::new(parking_lot::Mutex::new(Box::new(kept))), true);
    }
}

/// In the place of a GIN model that has to be made again: the pages the file had.
struct GinWas(u32);

/// VACUUM emptied the pending list of GIN index `index` of `table`, which has no record of what its build read
/// (`RelFiles::gin_built`: none since the database was opened): a kept model with a list is made again.
pub(super) fn gin_list_emptied(table: u32, index: u32, db: &Database) {
    let Some(st) = db.watch.state(table, slot(index, true)) else { return };
    let mut g = st.lock();
    let was = match g.downcast_ref::<GinKept>() {
        Some(GinKept { model: GinMade::Model(m), .. }) if m.stats().pending_pages > 0 => m.nblocks() as u32,
        _ => return,
    };
    *g = Box::new(GinWas(was));
}

impl GinKept {
    fn sizes(&self) -> Option<GinSizes> {
        match &self.model {
            // (The rows written since are like those before.)
            GinMade::About(pages) => Some(((*pages as f64 * (self.rows + self.missing) as f64 / self.rows.max(1) as f64) as u64, None)),
            m => m.sizes(),
        }
    }

    /// The writes `w` are committed: false when the model has to be made again.
    fn follow(&mut self, t: &Arc<Table>, bix: &BoundIndex, w: Written, ctx: &ExecCtx) -> Result<bool> {
        let model = match &mut self.model {
            GinMade::Not => return Ok(true),
            // (Made again by VACUUM, whose history is another, and where the table has doubled: it reads as many
            // rows as a model takes.)
            GinMade::About(_) => {
                self.missing += w.len();
                return Ok(self.missing <= self.rows);
            }
            GinMade::Model(m) => m,
        };
        if w.is_empty() {
            return Ok(true);
        }
        if !self.this.fastupdate {
            self.missing += w.len();
            return Ok(self.rows >= SMALL && self.missing <= self.rows / 64);
        }
        // The versions that got entries: not a heap-only one, whose chain's root has them.
        let mut rows: Vec<(u64, Vec<u8>, bytes::Bytes)> = Vec::new();
        {
            let db = &ctx.sess.db;
            let v = Vis::new(db.xids()).with_multis(&db.multis);
            let rf = db.relfiles.of(t.oid).read();
            let Some(heap) = rf.heaps.get(&t.oid) else { return Ok(false) };
            for (k, val) in latest(w) {
                if let Some(val) = val
                    && let Some(tid) = written_at(heap, &k, &val, &v)
                    && heap.hot_root(tid) == tid
                {
                    rows.push((tid_code(tid.0, tid.1), k, val));
                }
            }
        }
        rows.sort_by_key(|r| r.0);
        let mut read = Vec::with_capacity(rows.len());
        for (_, k, val) in &rows {
            let Some(val) = crate::exec::search::spliced(&ctx.sess.db, k, val.clone()) else { return Ok(false) };
            read.push((k.clone(), val));
        }
        let (ty, opclass) = (bix.keys[0].ty(), bix.index.columns.first().map_or(0, |c| c.opclass));
        let of = |_, vals: Vec<Value>| vals.first().and_then(|val| gin_keys(val, &ty, opclass));
        let Some(keys) = derive::values_of(t, bix, &read, ctx, of)? else {
            self.model = GinMade::Not;
            return Ok(true);
        };
        for ((code, ..), keys) in rows.into_iter().zip(keys) {
            if let Some(keys) = keys {
                model.insert_pending(keys, code);
                model.forget_entries();
            }
        }
        Ok(true)
    }
}

/// The data keys of a GiST model's entries, by entry (empty: a dead tuple's, or another version's
/// than the one its row has), in pieces a copy shares until one of the two writes to one.
#[derive(Clone, Default)]
pub struct EntryRows {
    pieces: Vec<Arc<Vec<Vec<u8>>>>,
    len: usize,
}

const PIECE: usize = 128;

impl EntryRows {
    fn of(keys: Vec<Vec<u8>>) -> EntryRows {
        let mut r = EntryRows::default();
        keys.into_iter().for_each(|k| r.push(k));
        r
    }

    fn get(&self, e: u32) -> &[u8] {
        &self.pieces[e as usize / PIECE][e as usize % PIECE]
    }

    fn push(&mut self, k: Vec<u8>) {
        if self.len.is_multiple_of(PIECE) {
            self.pieces.push(Arc::new(Vec::with_capacity(PIECE)));
        }
        Arc::make_mut(self.pieces.last_mut().expect("just pushed")).push(k);
        self.len += 1;
    }

    /// Entry `e`'s key is `k` now: what it was.
    fn set(&mut self, e: u32, k: Vec<u8>) -> Vec<u8> {
        std::mem::replace(&mut Arc::make_mut(&mut self.pieces[e as usize / PIECE])[e as usize % PIECE], k)
    }
}

pub(super) fn gist_model(m: Option<(crate::catalog::gistsim::Gist, Vec<Vec<u8>>)>) -> GistModel {
    Arc::new(m.map(|(g, keys)| (g, EntryRows::of(keys))))
}

/// A GiST model for a scan: the kept one, and the entries whose rows' keys are others for this
/// scan (its transaction's own writes; commits after its snapshot, not made yet).
pub struct GistView {
    pub model: GistModel,
    other: FastMap<u32, Vec<u8>>,
}

impl GistView {
    pub(super) fn of(model: GistModel) -> GistView {
        GistView { model, other: Default::default() }
    }

    /// The data key of the row entry `e` names, when it is the version the scan may see.
    pub fn key(&self, e: u32) -> Option<&[u8]> {
        let k = match self.other.get(&e) {
            Some(k) => k,
            None => self.model.as_ref().as_ref()?.1.get(e),
        };
        (!k.is_empty()).then_some(k)
    }
}

/// The changes to entries' keys kept to be taken back for a snapshot before them.
const CHANGES: usize = 4096;

/// A GiST index's kept model.
struct GistKept {
    this: For,
    model: GistModel,
    /// Every commit up to here is in it.
    ts: u64,
    /// The history's operations it has.
    ops: usize,
    /// The tuple each entry names (its HOT chain's root), and its key's `sum`.
    tids: Vec<Tid>,
    sums: Vec<u64>,
    /// The entries no row was known for when they came, by the tuple they name: inserted since the
    /// model was made, or by a transaction still open then.
    fresh: HashMap<Tid, u32>,
    /// The entries whose rows' keys are known, by key (made at the first write).
    of_key: Option<hashbrown::HashTable<u32>>,
    /// The last changes to entries' keys: the commit's time, the entry, its key before. With
    /// them a snapshot from `floor` on has its view.
    changes: std::collections::VecDeque<(u64, u32, Vec<u8>)>,
    floor: u64,
}

fn hash(k: &[u8]) -> u64 {
    crate::exec::fasthash::FastState::default().hash_one(k)
}

/// GiST index `bix`'s model, for its pages: as far as the transaction's snapshot reaches, or
/// further (the pages are everyone's). None: not for this transaction.
pub(super) fn gist(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<GistModel>> {
    with_gist(t, bix, indexes, ctx, |k, _| k.model.clone())
}

/// `gist`, for a scan of the rows this transaction's snapshot sees, its own writes among them.
pub(super) fn gist_view(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<GistView>> {
    let own = {
        let txn = ctx.txn.borrow();
        if txn.journal_pos() > 0 || txn.has_writes() {
            let start = index_prefix(t.oid, 0);
            txn.writes_in(&start, &prefix_end(&start))?
        } else {
            Default::default()
        }
    };
    Ok(with_gist(t, bix, indexes, ctx, |k, snap| k.view(t, bix, snap, own, ctx))?.flatten())
}

fn with_gist<R>(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx, f: impl FnOnce(&mut GistKept, u64) -> R) -> Result<Option<R>> {
    let (own, snap) = {
        let txn = ctx.txn.borrow();
        (txn.has_own_catalog(), ctx.snapshot().map_or_else(|| txn.snapshot_ts(), |s| s.ts()))
    };
    if own || ctx.catalog().relstats.get(&t.oid).is_some_and(|r| r.tuples > 1e6) {
        return Ok(None);
    }
    let db = &ctx.sess.db;
    let (index, cat) = (bix.index.oid, ctx.catalog());
    let files = (cat.relfilenode(t.oid), cat.relfilenode(index));
    let form = derive::form(t, &bix.index, ctx);
    loop {
        let seen = db.watch.state(t.oid, slot(index, true));
        if let Some(st) = &seen {
            let mut g = crate::exec::search::held(st, ctx)?;
            if let Some(k) = g.downcast_mut::<GistKept>()
                && k.this.files == files
                && k.this.form == form
                && k.this.history == db.relfiles.of(t.oid).read().gist_logs.get(&index).map_or(0, |l| l.number())
                && let to = snap.max(k.ts)
                && let Some(w) = db.watch.pending_to(t.oid, slot(index, true), st, k.ts, to)
                && k.follow(t, bix, w, to, ctx)
            {
                return Ok(Some(f(k, snap)));
            }
        }
        let st: State = Arc::new(parking_lot::Mutex::new(Box::new(())));
        let mut g = crate::exec::search::held(&st, ctx)?;
        let Some(pin) = crate::exec::search::registered(t, slot(index, true), seen, &st, ctx)? else { continue };
        let start = index_prefix(t.oid, 0);
        return match gist_model_from(t, bix, indexes, |_| db.store.scan(&start, &prefix_end(&start), pin.ts), ctx) {
            Ok((model, Follows { history, ops, tids, sums, exact })) => {
                let model = gist_model(model);
                let fresh = match model.as_ref() {
                    // (The last of a tuple's: an earlier one went with a VACUUM.)
                    Some((_, rows)) => tids.iter().enumerate().filter(|(e, t)| rows.get(*e as u32).is_empty() && **t != gistlog::GONE).map(|(e, t)| (*t, e as u32)).collect(),
                    None => HashMap::new(),
                };
                let mut k = GistKept {
                    this: For { files, fastupdate: false, history, form },
                    model,
                    ts: pin.ts,
                    ops,
                    tids,
                    sums,
                    fresh,
                    of_key: None,
                    changes: Default::default(),
                    floor: pin.ts,
                };
                let r = f(&mut k, snap);
                if exact {
                    *g = Box::new(k);
                } else {
                    db.watch.forget_index(t.oid, slot(index, true), &st);
                }
                Ok(Some(r))
            }
            Err(e) => {
                db.watch.forget_index(t.oid, slot(index, true), &st);
                Err(e)
            }
        };
    }
}

/// The entry of the row version whose chain's root is `root`: the one the row had (`old`), when the
/// version is heap-only, or a newer one. None: the index has none for it.
fn entry_of(root: Tid, old: Option<u32>, tids: &[Tid], fresh: &HashMap<Tid, u32>) -> Option<u32> {
    old.filter(|&o| tids[o as usize] == root).or_else(|| fresh.get(&root).copied())
}

impl GistKept {
    fn of_key(&mut self) -> &hashbrown::HashTable<u32> {
        let rows = self.model.as_ref().as_ref().map(|m| &m.1);
        self.of_key.get_or_insert_with(|| {
            let mut m = hashbrown::HashTable::new();
            for e in 0..rows.map_or(0, |r| r.len as u32) {
                let rows = rows.expect("it has entries");
                if !rows.get(e).is_empty() {
                    m.insert_unique(hash(rows.get(e)), e, |&e| hash(rows.get(e)));
                }
            }
            m
        })
    }

    /// The history's operations since, and the commits' writes `w` up to `to`, go into the
    /// model. False: it has to be made again.
    fn follow(&mut self, t: &Table, bix: &BoundIndex, w: Written, to: u64, ctx: &ExecCtx) -> bool {
        let db = &ctx.sess.db;
        let Some(has) = entries_of(t, bix, w.iter().filter_map(|(_, k, v)| Some((k, v.as_ref()?))).collect(), ctx) else { return false };
        let rf = db.relfiles.of(t.oid).read();
        let ops = match rf.gist_logs.get(&bix.index.oid) {
            Some(l) if l.number() == self.this.history => l.since(self.ops),
            None if self.this.history == 0 => &[],
            // (Another session started it again just now.)
            _ => return false,
        };
        self.ts = to;
        if w.is_empty() && ops.is_empty() {
            return true;
        }
        if self.model.is_none() {
            self.ops += ops.len();
            return true;
        }
        if !w.is_empty() {
            self.of_key();
        }
        let (Some((tree, rows)), Some(heap)) = (Arc::make_mut(&mut self.model), rf.heaps.get(&t.oid)) else { return false };
        for op in ops {
            match op {
                gistlog::Op::Insert(tid, key) => {
                    let e = rows.len as u32;
                    tree.insert_row(*key, e);
                    rows.push(Vec::new());
                    self.tids.push(*tid);
                    self.sums.push(sum(key));
                    self.fresh.insert(*tid, e);
                }
                gistlog::Op::Kill(es) => tree.kill(&es.iter().copied().collect()),
                gistlog::Op::Vacuum(_) => return false,
            }
        }
        self.ops += ops.len();
        let Some(of_key) = &mut self.of_key else { return true };
        let v = Vis::new(db.xids()).with_multis(&db.multis);
        let mut w = std::collections::VecDeque::from(w);
        while let Some((ts, k, val)) = w.pop_front() {
            let old = of_key.find(hash(&k), |&e| rows.get(e) == k).copied();
            let now = match &val {
                None => None,
                Some(val) => match written_at(heap, &k, val, &v) {
                    Some(tid) => {
                        let e = entry_of(heap.hot_root(tid), old, &self.tids, &self.fresh);
                        // (An entry the history doesn't have, one of another key, or one for a row the
                        // index leaves out.)
                        if !same_key(has.get(&(k.clone(), val.clone())).copied().flatten(), e.map(|e| self.sums[e as usize])) {
                            return false;
                        }
                        e
                    }
                    // (Pruned already: written again since, by one of these commits. Until that one
                    // the row is where it was, and no snapshot from before it is served.)
                    None if w.iter().any(|l| l.1 == k) => {
                        self.floor = to;
                        continue;
                    }
                    None => return false,
                },
            };
            if now == old {
                continue;
            }
            if let Some(o) = old {
                if let Ok(e) = of_key.find_entry(hash(&k), |&e| e == o) {
                    e.remove();
                }
                self.changes.push_back((ts, o, rows.set(o, Vec::new())));
            }
            if let Some(e) = now {
                let h = hash(&k);
                self.changes.push_back((ts, e, rows.set(e, k)));
                of_key.insert_unique(h, e, |&e| hash(rows.get(e)));
            }
        }
        while self.changes.len() > CHANGES {
            if let Some((ts, ..)) = self.changes.pop_front() {
                self.floor = self.floor.max(ts);
            }
        }
        true
    }

    /// The model as snapshot `snap` sees the table, and `own`, the transaction's writes to it, over
    /// that. None: it can't be told any more.
    fn view(&mut self, t: &Table, bix: &BoundIndex, snap: u64, own: std::collections::BTreeMap<Vec<u8>, Option<bytes::Bytes>>, ctx: &ExecCtx) -> Option<GistView> {
        if snap < self.floor {
            return None;
        }
        let mut view = GistView::of(self.model.clone());
        for (_, e, before) in self.changes.iter().rev().take_while(|c| c.0 > snap) {
            view.other.insert(*e, before.clone());
        }
        if own.is_empty() || self.model.is_none() {
            return Some(view);
        }
        let has = entries_of(t, bix, own.iter().filter_map(|(k, v)| Some((k, v.as_ref()?))).collect(), ctx)?;
        let back: FastMap<Vec<u8>, u32> = view.other.iter().filter(|(_, k)| !k.is_empty()).map(|(e, k)| (k.clone(), *e)).collect();
        self.of_key();
        let (Some((_, rows)), Some(of_key)) = (self.model.as_ref(), &self.of_key) else { return None };
        let db = &ctx.sess.db;
        let v = Vis::new(db.xids()).with_multis(&db.multis);
        let rf = db.relfiles.of(t.oid).read();
        let heap = rf.heaps.get(&t.oid)?;
        for (k, val) in own {
            // (The entry the row has for the snapshot, taken back or as the model has it.)
            let old = back.get(&k).copied().or_else(|| of_key.find(hash(&k), |&e| rows.get(e) == k).copied().filter(|e| !view.other.contains_key(e)));
            let now = match &val {
                None => None,
                Some(val) => {
                    let e = entry_of(heap.hot_root(written_at(heap, &k, val, &v)?), old, &self.tids, &self.fresh);
                    if !same_key(has.get(&(k.clone(), val.clone())).copied().flatten(), e.map(|e| self.sums[e as usize])) {
                        return None;
                    }
                    e
                }
            };
            if now == old {
                continue;
            }
            if let Some(o) = old {
                view.other.insert(o, Vec::new());
            }
            if let Some(e) = now {
                view.other.insert(e, k);
            }
        }
        Some(view)
    }
}
