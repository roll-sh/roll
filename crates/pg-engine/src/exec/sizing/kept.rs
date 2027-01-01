//! Heap and btree models kept across a clean close of their database, so a table's first
//! statement after a restart doesn't read and decode every row to lay its models out again.
//!
//! Keep the heap shape, each live row's key, length, TID and out-of-line values, and the
//! index pages. Check v3 records before using even their planner sizes. A bad record is
//! a cache miss, so `ensure` can lay the table out from the stored rows.
//!
//! - Written when the database closes cleanly (`persist`), from the models it has then,
//!   one record per table under `[0; 7] ++ [0x23] ++ oid`, then a marker (`[0; 7] ++ [0x24]`).
//!   A table whose kept record is still the one loaded isn't written again.
//! - Valid only while the marker is there. Opening the database (`open`) deletes it before
//!   any session can write, so after a crash nothing kept is trusted: the records are
//!   deleted then and models are laid out from the rows as before. A record must also match
//!   the table's relfilenode and definition (its columns, options and indexes).
//! - A table whose model is dropped, truncated or rewritten loses its record (`forget`).

use super::*;
use crate::storage::keys::prefix_end;
use std::hash::Hasher;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const PREFIX: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x23];
const MARKER: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x24];
/// The pages updates past the model changed (`estpages::Record`), kept with the models: valid
/// only with the marker, as they are.
const PAGES: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x2b];

/// The GIN indexes' page models (`amkeep::gin_encoded`): valid only with the marker, used once.
const GIN: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x2d];

thread_local! {
    /// A database opened on this thread drops the pages record its last clean close kept, as
    /// a crash leaves none (`with_kept_pages_dropped`).
    static DROP_PAGES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For tests: `f` with every database it opens on this thread dropping the pages record
/// (`estpages`) its last clean close kept, as after a crash, the kept models used as ever:
/// a crash's restore compared with a clean restart's.
#[doc(hidden)]
pub fn with_kept_pages_dropped<R>(f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&DROP_PAGES, true, "kept::DROP_PAGES");
    f()
}
/// Version 2 kept the heap shape and btree pages. Version 3 adds sorted
/// fixed-width rows and plain leaves. Its outer tag precedes even SIZED
/// so older readers decline both the planner header and the body.
const PACKED: u8 = 0x73;
const VERSION: u8 = 3;
/// A record's first byte: the rest as it is, or compressed (zstd).
const RAW: u8 = 0xf0;
const ZSTD: u8 = 0xf1;

fn key(oid: u32) -> Vec<u8> {
    let mut k = PREFIX.to_vec();
    k.extend_from_slice(&oid.to_be_bytes());
    k
}

/// A checked layout. Decode the heap and its shape together, before
/// either the foreground or the background builder publishes anything.
pub(super) struct Restore {
    pub heap: Box<Heap>,
    pub exts: Vec<(Vec<u8>, Vec<NewExt>)>,
    pub btrees: HashMap<u32, Btree>,
}

/// A record's rows (key, tuple length, TID), their keys in one buffer: decoding makes no
/// allocation per row.
#[derive(Default)]
struct KeptRows {
    keys: Vec<u8>,
    /// Per row: where its key ends in `keys`, its tuple length, its TID.
    rows: Vec<(u32, u32, Tid)>,
}

impl KeptRows {
    fn key(&self, i: usize) -> &[u8] {
        let start = if i == 0 { 0 } else { self.rows[i - 1].0 as usize };
        &self.keys[start..self.rows[i].0 as usize]
    }

    /// The heap model the rows give (`heapsim::restored`).
    pub fn restored(&self, fillfactor: usize) -> (Heap, bool, Vec<Tid>) {
        let rows = (0..self.rows.len()).map(|i| (self.key(i), self.rows[i].1 as usize, Some(self.rows[i].2)));
        heapsim::restored_from(fillfactor, self.rows.len(), self.keys.len(), rows)
    }
}

/// The table's definition as far as its models depend on it (and a little more: a rename
/// only costs a layout from the rows).
fn token(cat: &Catalog, t: &Table) -> u64 {
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    h.write(&serde_json::to_vec(t).unwrap_or_default());
    for ix in index_oids(t).iter().filter_map(|o| cat.indexes.get(o)) {
        h.write(&serde_json::to_vec(&**ix).unwrap_or_default());
    }
    h.finish()
}

/// The table's indexes (its primary key's too), by oid.
fn index_oids(t: &Table) -> Vec<u32> {
    let mut v: Vec<u32> = t.indexes.iter().chain(&t.pkey_index).copied().collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// FNV-1a: a hash that stays the same across builds.
struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
}

/// The database opened: whether what its last clean close kept may be used. Deletes the
/// marker (and, when there was none, every kept record) before any session can write.
/// `reset`: unlogged relations just emptied.
pub fn open(db: &Database, reset: &[u32]) -> Result<()> {
    let store = &db.store;
    let ts = store.visible_ts();
    let mut gone: Vec<(Vec<u8>, Option<bytes::Bytes>)> = Vec::new();
    let mut stored = HashSet::new();
    let (mut pages, mut gin) = (None, None);
    match store.get(MARKER, ts)? {
        // (The marker lists the tables kept.)
        Some(m) => {
            stored.extend(m.as_chunks::<4>().0.iter().map(|o| u32::from_be_bytes(*o)));
            gone.push((MARKER.to_vec(), None));
            gin = store.get(GIN, ts)?;
            pages = store.get(PAGES, ts)?.filter(|_| !DROP_PAGES.with(std::cell::Cell::get)).and_then(|b| super::estpages::Record::decode(&b));
        }
        None => {
            for r in store.scan(PREFIX, &prefix_end(PREFIX), ts) {
                gone.push((r?.0, None));
            }
        }
    }
    let kept: HashSet<u32> = stored.iter().copied().filter(|o| !reset.contains(o)).collect();
    // (Used once: deleted with the marker, so a crash after this open leaves none.)
    if store.get(PAGES, ts)?.is_some() {
        gone.push((PAGES.to_vec(), None));
    }
    if store.get(GIN, ts)?.is_some() {
        gone.push((GIN.to_vec(), None));
    }
    if !gone.is_empty() {
        store.commit(gone, |_| Ok(()))?;
    }
    {
        let mut rec = pages.unwrap_or_default();
        for &oid in reset {
            rec.forget(oid);
        }
        *db.relfiles.pages.write() = rec;
    }
    for shard in db.relfiles.all() {
        let mut rf = shard.write();
        let rf = &mut *rf;
        for o in rf.kept.drain() {
            rf.saved.remove(o);
        }
        rf.kept_stored.clear();
        rf.kept_sizes.clear();
        rf.kept_pages.clear();
    }
    for oid in kept {
        let mut rf = db.relfiles.of(oid).write();
        rf.kept.insert(oid);
        rf.saved.add(oid);
    }
    for oid in stored {
        db.relfiles.of(oid).write().kept_stored.insert(oid);
    }
    if let Some(g) = gin {
        super::amkeep::gin_restore(db, &g, reset);
    }
    Ok(())
}

/// The table's model is laid out again or gone: what was kept for it no longer is.
pub(super) fn forget(rf: &mut RelFiles, oid: u32) {
    rf.changes(oid);
    // (One being laid out has one mark for both: `start`.)
    if rf.kept.remove(&oid) | rf.building.remove(&oid) | rf.packed.remove(&oid).is_some() {
        rf.saved.remove(oid);
    }
    rf.kept_hash.remove(&oid);
    rf.as_kept.remove(&oid);
    rf.kept_sizes.remove(&oid);
    rf.kept_pages.remove(&oid);
}

/// A table whose kept models are being laid out: until it is dropped, others needing them
/// wait (`Models::wait_built`) instead of laying them out again.
pub(super) struct Building<'a> {
    db: &'a Database,
    oid: u32,
}

impl Drop for Building<'_> {
    fn drop(&mut self) {
        let mut rf = self.db.relfiles.of(self.oid).write();
        if rf.building.remove(&self.oid) {
            rf.saved.remove(self.oid);
        }
        if !rf.heaps.contains_key(&self.oid) {
            rf.kept_sizes.remove(&self.oid);
        }
        drop(rf);
        self.db.relfiles.notify_built();
    }
}

/// Move table `oid` from kept to being laid out; None when it isn't kept (anymore).
fn start(db: &Database, oid: u32) -> Option<Building<'_>> {
    let mut rf = db.relfiles.of(oid).write();
    if !rf.kept.remove(&oid) {
        return None;
    }
    rf.building.insert(oid);
    Some(Building { db, oid })
}

/// Table `t`'s record, when it is of relfilenode, definition and fillfactor the catalog
/// `cat` gives it; with its hash.
fn record(db: &Database, cat: &Catalog, t: &Table) -> Option<(Restore, u64)> {
    let v = db.store.get(&key(t.oid), db.store.visible_ts()).ok()??;
    let node = cat.relfilenode(t.oid)?;
    let mut r = decode(&v, node, token(cat, t), heap_fillfactor(t))?;
    // Older tree images omitted NULLS NOT DISTINCT. Refresh both foreground and
    // background restoration from the catalog that owns the option.
    for (&oid, tree) in &mut r.btrees {
        if let Some(ix) = cat.indexes.get(&oid) {
            tree.opts.nulls_not_distinct = ix.nulls_not_distinct;
        }
    }
    Some((r, hash(&v)))
}

/// Table `oid`'s kept models laid out now, if they aren't yet, by the catalog last committed: the definition they were kept
/// with, whatever the asking transaction has made of it (its changes go into the models, as they do into laid out ones).
/// Nothing when it isn't kept, or its record no longer holds: its first user reads the rows (`ensure`).
#[cold]
pub(super) fn load(db: &Database, oid: u32) {
    load_within(db, oid, std::time::Duration::from_secs(60));
}

/// `load`, waiting no longer than `wait` for room.
fn load_within(db: &Database, oid: u32, wait: std::time::Duration) {
    if let Ok(room) = packed::room_for(db, oid, packed::no_longer_than(wait)) {
        load_in(db, oid, room);
    }
}

/// `load` for who waits for nobody. False: it would have to.
pub(super) fn load_at_once(db: &Database, oid: u32) -> bool {
    let busy = || Err(crate::error::internal("another table is being laid out"));
    packed::room_for(db, oid, busy).map(|room| load_in(db, oid, room)).is_ok()
}

/// `load`, with room for the models.
pub(super) fn load_in(db: &Database, oid: u32, _room: packed::Room) {
    loop {
        if packed::damaged(db, oid) || packed::unpack(db, oid) {
            continue;
        }
        if let Some(building) = start(db, oid) {
            lay_out(db, oid, building);
            packed::LOADS.fetch_add(1, Relaxed);
            return;
        }
        if !db.relfiles.of(oid).read().building.contains(&oid) {
            return;
        }
        db.relfiles.wait_built(db, oid);
    }
}

/// Catalog `new` is about to be committed: the kept models of the tables it changes are laid out while the definition they
/// were kept with is still the committed one.
pub fn catalog_changes(db: &Database, new: &Catalog) {
    if db.relfiles.saved.is_empty() {
        return;
    }
    let old = db.catalog();
    let same = |t: &Arc<Table>| {
        new.index_table(t.oid).is_none_or(|n| {
            Arc::ptr_eq(&n, t) && index_oids(t).iter().all(|i| matches!((old.indexes.get(i), new.indexes.get(i)), (Some(a), Some(b)) if Arc::ptr_eq(a, b)))
        })
    };
    let kept: Vec<u32> = db.relfiles.all().flat_map(|s| { let rf = s.read(); rf.kept.iter().chain(&rf.building).copied().collect::<Vec<_>>() }).collect();
    for oid in kept {
        if old.index_table(oid).is_some_and(|t| !same(&t)) {
            // (A COMMIT waits here, and hears no cancel.)
            load_within(db, oid, std::time::Duration::from_secs(2));
        }
    }
}

/// Whether table `oid`'s models are somewhere else than laid out in `rf`.
fn away(rf: &RelFiles, oid: u32) -> bool {
    rf.kept.contains(&oid) || rf.building.contains(&oid) || rf.packed.contains_key(&oid)
}

/// Kept table `t`'s sizes from its record's header (`Sizes`), while its models aren't laid
/// out: what the planner reads of it without waiting for the layout (a big table's takes
/// a quarter of a second). Read once, from the store; None once its models are there, or
/// when the record has no sizes or isn't valid for `t` any more.
pub(super) fn sizes(db: &Database, cat: &Catalog, t: &Table) -> Option<Sizes> {
    let pending = |rf: &RelFiles| !rf.heaps.contains_key(&t.oid) && away(rf, t.oid);
    {
        let rf = db.relfiles.of(t.oid).read();
        if !pending(&rf) {
            return None;
        }
        if let Some(s) = rf.kept_sizes.get(&t.oid) {
            return s.clone();
        }
    }
    let v = db.store.get(&key(t.oid), db.store.visible_ts()).ok()??;
    let (_, bytes) = envelope(&v)?;
    let s = read_sizes(bytes, cat.relfilenode(t.oid)?, token(cat, t)).0;
    let mut rf = db.relfiles.of(t.oid).write();
    if !pending(&rf) {
        return None;
    }
    rf.kept_sizes.insert(t.oid, s.clone());
    s
}

/// The sizes `sizes` found for table `oid`, without reading anything (None: none read).
pub(super) fn sizes_read(rf: &RelFiles, oid: u32) -> Option<&Sizes> {
    if rf.heaps.contains_key(&oid) || !away(rf, oid) {
        return None;
    }
    rf.kept_sizes.get(&oid)?.as_ref()
}

/// The main, fsm and vm pages of relation `rel` of kept table `table`, while its models aren't laid out: its heap, a btree index of
/// it, its TOAST table or that one's index. Measured on what its record holds, which is let go again; then remembered (a packed
/// table's as it is packed). None when it is neither (any more), its record no longer holds, or for another index: the answer
/// takes its models.
pub(super) fn pages_of(table: u32, rel: u32, ctx: &ExecCtx) -> Result<Option<[u32; 3]>> {
    let db = &ctx.sess.db;
    if !db.relfiles.saved.has(table) {
        return Ok(None);
    }
    // (None: not kept; Some(None): not measured yet.)
    let known = || {
        let rf = db.relfiles.of(table).read();
        (rf.kept.contains(&table) || rf.packed.contains_key(&table)).then(|| rf.kept_pages.get(&table).map(|p| p.get(&rel).copied()))
    };
    let _one = loop {
        match known() {
            None => return Ok(None),
            Some(Some(p)) => return Ok(p),
            Some(None) => {}
        }
        // (The others wait for whoever measures, as long as they aren't cancelled.)
        if let Some(one) = db.relfiles.measuring.try_lock_for(std::time::Duration::from_millis(20)) {
            break one;
        }
        ctx.check_now()?;
    };
    if let Some(Some(p)) = known() {
        return Ok(p);
    }
    let cat = db.catalog();
    let Some(t) = &cat.index_table(table) else { return Ok(None) };
    let Some((r, _)) = record(db, &cat, t) else { return Ok(None) };
    let mut here = RelFiles::default();
    here.heaps.insert(table, *r.heap);
    rebuild_toast(&mut here, t, r.exts);
    here.btrees.extend(r.btrees);
    let heaps = here.heaps.iter().map(|(o, h)| (*o, [h.nblocks(), h.fsm_blocks(), h.vm_blocks()]));
    let pages: HashMap<u32, [u32; 3]> = heaps.chain(here.btrees.iter().map(|(o, b)| (*o, [b.nblocks(), b.fsm_blocks(), 0]))).collect();
    let mine = pages.get(&rel).copied();
    let mut rf = db.relfiles.of(table).write();
    // (Laid out by its first user meanwhile, or gone.)
    if !rf.kept.contains(&table) {
        return Ok(None);
    }
    rf.kept_pages.insert(table, pages);
    Ok(mine)
}

/// The models of kept table `oid` are laid out (`rf` has them): its header's sizes go, and
/// (debug builds) must match when their saved shape was restored. A rebuild from rows
/// may pack pages differently.
pub(super) fn laid_out(rf: &mut RelFiles, oid: u32, restored: bool) {
    rf.kept_pages.remove(&oid);
    let Some(s) = rf.kept_sizes.remove(&oid).flatten() else { return };
    if cfg!(debug_assertions) && restored {
        let heap = rf.heaps.get(&oid).map(Heap::nblocks);
        debug_assert_eq!(heap, Some(s.heap), "kept heap pages of {oid}");
        for &(ix, pages, level) in &s.btrees {
            let bt = rf.btrees.get(&ix).map(|b| (b.nblocks(), b.height()));
            debug_assert!(bt.is_none_or(|b| b == (pages, level)), "kept btree sizes of {ix}");
        }
    }
}

/// The memory the models laid out ahead may take in all databases together (`set_ahead_bytes`), and what they take.
static AHEAD: AtomicUsize = AtomicUsize::new(256 << 20);
static LAID_OUT: AtomicUsize = AtomicUsize::new(0);

/// Bound what `build_in_background` lays out at `bytes`, for the whole process (`Profile::models_bytes`).
pub fn set_ahead_bytes(bytes: usize) {
    AHEAD.store(bytes, Relaxed);
}

/// A database's models that were laid out ahead are gone with it.
pub(super) fn gone(bytes: usize) {
    LAID_OUT.fetch_sub(bytes, Relaxed);
}

/// About the memory the models of `t` take, before they are there: by its rows (as counted by its last VACUUM or ANALYZE) and
/// its indexes. (300,000 rows with a primary key and two more: 48 MB measured, 51 said here.)
pub(super) fn guessed_bytes(cat: &Catalog, t: &Table) -> usize {
    let rows = cat.relstats.get(&t.oid).map_or(0.0, |s| s.tuples.max(0.0));
    (rows * (50.0 + 40.0 * index_oids(t).len() as f64)) as usize
}

/// The kept tables in the order they are laid out: the one scanned last first, those never scanned after them, the smallest first.
fn in_order(db: &Database, cat: &Catalog, oids: &mut [u32]) {
    let scans = crate::exec::pgstat::last_scans(db);
    let last = |t: &Table| index_oids(t).iter().chain([&t.oid]).filter_map(|o| scans.get(o)).max().copied();
    oids.sort_by_cached_key(|o| cat.index_table(*o).map(|t| (std::cmp::Reverse(last(&t)), guessed_bytes(cat, &t), *o)));
}

/// Lay the kept tables' models out in the background as the database opens, up to a bound (`set_ahead_bytes`), so a
/// table's first statement usually finds them: one the builder hasn't reached yet, or that didn't fit, is laid
/// out by its first user (`ensure`), who waits only while the builder is laying out that
/// very table. Nothing waits for the builder otherwise.
pub fn build_in_background(db: Arc<Database>) {
    packed::opened(&db);
    if db.relfiles.all().all(|s| s.read().kept.is_empty()) {
        return;
    }
    let spawned = std::thread::Builder::new().name("roll-models".into()).spawn(move || build(&db, &|more| LAID_OUT.load(Relaxed) + more <= AHEAD.load(Relaxed)));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "laying out kept models in the background failed to start");
    }
}

/// `build_in_background`'s work: `fits` says whether a table's models of about so many bytes still do.
fn build(db: &Database, fits: &dyn Fn(usize) -> bool) {
    let mut oids: Vec<u32> = db.relfiles.all().flat_map(|s| s.read().kept.iter().copied().collect::<Vec<_>>()).collect();
    let cat = db.catalog();
    in_order(db, &cat, &mut oids);
    for oid in oids {
        let Some(t) = &cat.index_table(oid) else { continue };
        // (One that doesn't fit is passed over: a smaller one after it may.)
        if !fits(guessed_bytes(&cat, t)) {
            continue;
        }
        if let Some(building) = start(db, oid) {
            lay_out(db, oid, building);
            let bytes = db.relfiles.of(oid).read().model_bytes(t);
            db.relfiles.laid_out_ahead.fetch_add(bytes, Relaxed);
            LAID_OUT.fetch_add(bytes, Relaxed);
        }
    }
}

/// `ensure`'s layout of a kept table, by the background builder (the database's committed
/// catalog; no prepared transaction has written to it, or it wouldn't have been kept).
fn lay_out(db: &Database, oid: u32, building: Building<'_>) {
    let cat = db.catalog();
    let Some(t) = &cat.index_table(oid) else { return };
    let Some((r, h)) = record(db, &cat, t) else { return };
    let mut heap = *r.heap;
    let Ok(xmaxes) = kept_xmaxes(db, oid) else { return };
    apply_xmaxes(&mut heap, xmaxes);
    let mut rf = db.relfiles.of(oid).write();
    // (Not if the table was dropped, truncated or rewritten meanwhile: `forget`.)
    if !rf.building.contains(&oid) || rf.heaps.contains_key(&oid) {
        return;
    }
    if r.exts.iter().any(|(_, e)| !e.is_empty()) {
        mark_tracked(db.instance, oid);
    }
    rf.heaps.insert(oid, heap);
    rebuild_toast(&mut rf, t, r.exts);
    for (ix, tree) in r.btrees {
        rf.btrees.insert(ix, tree);
    }
    rf.kept_hash.insert(oid, h);
    if let Some(node) = cat.relfilenode(oid) {
        rf.as_kept.insert(oid, (node, token(&cat, t)));
    }
    laid_out(&mut rf, oid, true);
    drop(rf);
    drop(building);
}

fn hash(b: &[u8]) -> u64 {
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    h.write(b);
    h.finish()
}

/// A table's models go once its record is made (the database is closing): a close takes less and less memory, not more than the
/// database did. (Dropped after the shard's lock, which it takes.)
struct Done<'a> {
    db: &'a Database,
    oid: u32,
    /// Bytes gone since they were last given back to the system.
    gone: &'a std::cell::Cell<usize>,
}

impl Drop for Done<'_> {
    fn drop(&mut self) {
        let Some(t) = &self.db.catalog().index_table(self.oid) else { return };
        let mut rf = self.db.relfiles.of(self.oid).write();
        self.gone.set(self.gone.get() + rf.model_bytes(t));
        drop(packed::let_go(&mut rf, t));
        if self.gone.get() > 64 << 20 {
            self.gone.set(0);
            crate::catalog::modelmem::give_back();
        }
    }
}

/// The records' bytes `persist` commits at once.
const WRITTEN_AT_ONCE: usize = 8 << 20;

/// The database is closing cleanly: keep its tables' models for its next open. They are gone from memory then. `until`: whoever stops
/// the server kills it a while after that. What isn't kept by then is laid out from its rows as it is next used.
pub fn persist(db: &Database, until: Option<std::time::Instant>) {
    if let Err(e) = persist_inner(db, until) {
        tracing::warn!(error = %e, "keeping the heap models failed");
    }
}

fn persist_inner(db: &Database, until: Option<std::time::Instant>) -> Result<()> {
    let cat = db.catalog();
    let xids = db.xids();
    let v = Vis::new(xids);
    // (One compression context for every record.)
    let mut zc = zstd::bulk::Compressor::new(1).map_err(|e| crate::error::internal(format!("zstd: {e}")))?;
    let mut writes: Vec<(Vec<u8>, Option<bytes::Bytes>)> = Vec::new();
    let mut held = 0;
    let gone = std::cell::Cell::new(0);
    let mut keep: Vec<u32> = Vec::new();
    let mut stored: HashSet<u32> = HashSet::new();
    // (The tables used last first, of several the largest: should there be no time for all, those are missed first.)
    let mut oids: Vec<(std::cmp::Reverse<(u32, usize)>, u32)> = Vec::new();
    for shard in db.relfiles.all() {
        let rf = shard.read();
        // (Those still being laid out keep their records too.)
        keep.extend(rf.kept.iter().chain(&rf.building).copied().filter(|o| cat.index_table(*o).is_some()));
        stored.extend(rf.kept_stored.iter().copied());
        let known = rf.heaps.iter().map(|(o, h)| (*o, h.sizes.last_turn(), h.versions())).chain(rf.packed.iter().map(|(o, p)| (*o, 0, p.laid())));
        for (oid, turn, size) in known {
            // (Only read since they came from their record: it is still right.)
            let same = |&(node, def): &(u32, u64)| cat.relfilenode(oid) == Some(node) && cat.index_table(oid).is_some_and(|t| token(&cat, &t) == def);
            if rf.kept_stored.contains(&oid) && rf.as_kept.get(&oid).is_some_and(same) && !db.relfiles.saved.damaged.lock().contains(&oid) {
                keep.push(oid);
                continue;
            }
            oids.push((std::cmp::Reverse((turn, size)), oid));
        }
    }
    oids.sort_unstable();
    let mut missed = 0;
    for (_, oid) in oids {
        if until.is_some_and(|u| std::time::Instant::now() > u) {
            missed += 1;
            continue;
        }
        // (A few records at a time, not all in memory at once: none counts before the marker.)
        if held > WRITTEN_AT_ONCE {
            held = 0;
            db.store.commit(std::mem::take(&mut writes), |_| Ok(()))?;
        }
        let _done = Done { db, oid, gone: &gone };
        // (One packed is laid out for its record; and again should it be packed once more before it is read.)
        let rf = loop {
            packed::unpack(db, oid);
            let rf = db.relfiles.of(oid).read();
            if !rf.packed.contains_key(&oid) {
                break rf;
            }
        };
        let Some(h) = rf.heaps.get(&oid) else { continue };
        let Some(t) = &cat.index_table(oid) else { continue };
        let Some(node) = cat.relfilenode(oid).filter(|n| *n != 0) else { continue };
        if t.temporary || rf.untracked.contains(&oid) {
            continue;
        }
        let start = index_prefix(oid, 0);
        if !db.twophase().writes_in(db.oid, &start, &prefix_end(&start))?.is_empty() {
            continue;
        }
        let Some(b) = encode::<true>(&rf, &cat, t, h, node, &v, &mut zc) else { continue };
        // (A leaf of it couldn't be read for that: its rows say what they can as it is next used.)
        if db.relfiles.saved.damaged.lock().contains(&oid) {
            continue;
        }
        keep.push(oid);
        if !rf.kept_stored.contains(&oid) || rf.kept_hash.get(&oid) != Some(&hash(&b)) {
            held += b.len();
            writes.push((key(oid), Some(bytes::Bytes::from(b))));
        }
    }
    if missed > 0 {
        tracing::warn!(db = db.oid, missed, kept = keep.len(), "no time to keep every table's layout; the others are laid out from their rows");
    }
    keep.sort_unstable();
    for oid in stored {
        if keep.binary_search(&oid).is_err() {
            writes.push((key(oid), None));
        }
    }
    // (The pages updates past the model changed, as they are now.)
    let pages = db.relfiles.pages.read().encode(xids);
    if let Some(p) = &pages {
        tracing::info!(db = db.oid, bytes = p.len(), "kept the pages updates past the model changed");
    }
    writes.push((PAGES.to_vec(), pages.map(bytes::Bytes::from)));
    writes.push((GIN.to_vec(), super::amkeep::gin_encoded(db, &cat).map(bytes::Bytes::from)));
    // (The marker last, listing the tables kept: what is kept is valid only with it.)
    let marker: Vec<u8> = keep.iter().flat_map(|o| o.to_be_bytes()).collect();
    writes.push((MARKER.to_vec(), Some(bytes::Bytes::from(marker))));
    db.store.commit(writes, |_| Ok(()))?;
    Ok(())
}

fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// `b` after the prefix it shares with `prev`.
fn put_suffix(out: &mut Vec<u8>, prev: &[u8], b: &[u8]) {
    let shared = prev.iter().zip(b).take_while(|(x, y)| x == y).count();
    put(out, shared as u64);
    put(out, (b.len() - shared) as u64);
    out.extend_from_slice(&b[shared..]);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// Table `t`'s live rows and index pages. None if the rows aren't at
/// their stored TIDs. Tests also write v2 for the row-by-row rebuild.
fn encode<const V3: bool>(rf: &RelFiles, cat: &Catalog, t: &Table, h: &Heap, node: u32, v: &Vis, zc: &mut zstd::bulk::Compressor) -> Option<Vec<u8>> {
    if h.unstamped {
        return None;
    }
    let mut rows = h.committed_unsorted(v);
    let mut out = vec![if V3 { VERSION } else { 2 }];
    out.extend_from_slice(&node.to_le_bytes());
    out.extend_from_slice(&token(cat, t).to_le_bytes());
    put(&mut out, heap_fillfactor(t) as u64);
    put(&mut out, rows.len() as u64);
    let mut shape = Vec::new();
    let toast = rf.toast.get(&t.oid);
    let width = rows.first().map_or(0, |r| r.1.len());
    if V3 && width != 0 && toast.is_none_or(|x| x.rows.is_empty()) && rows.iter().all(|r| r.1.len() == width) {
        put(&mut out, width as u64);
        // Check for duplicate TIDs and mark live slots for the shape in
        // one pass, without sorting by TID and searching once per tuple.
        let mut live = vec![[0u64; heapsim::MAX_HEAP_TUPLES.div_ceil(64)]; h.nblocks() as usize];
        let slot = |(b, off): Tid| (b as usize, (off - 1) as usize / 64, 1u64 << ((off - 1) % 64));
        for &(tid, _, _) in &rows {
            let (page, word, bit) = slot(tid);
            let bits = &mut live[page][word];
            if *bits & bit != 0 {
                return None;
            }
            *bits |= bit;
        }
        h.write_shape(&mut shape, &|tid| {
            let (page, word, bit) = slot(tid);
            live[page][word] & bit != 0
        });
        // Skip up to eight common table/index bytes for the radix key.
        let start = width.saturating_sub(16).min(8);
        let prefix = &rows[0].1[..start];
        if width >= 16 && rows.iter().all(|r| r.1.starts_with(prefix)) {
            crate::sort::radix_sort_by(&mut rows, |r| {
                let bytes = &r.1[start..];
                [u64::from_be_bytes(bytes[..8].try_into().unwrap()), u64::from_be_bytes(bytes[8..16].try_into().unwrap())]
            }, |a, b| a.1.cmp(b.1));
        } else {
            rows.sort_unstable_by(|a, b| a.1.cmp(b.1));
        }
        for &(_, k, _) in &rows {
            out.extend_from_slice(k);
        }
        for &((blk, off), _, len) in &rows {
            out.extend_from_slice(&blk.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&u16::try_from(len).ok()?.to_le_bytes());
        }
    } else {
        // Variable widths and out-of-line values keep version 2's row encoding.
        rows.sort_unstable_by_key(|r| r.0);
        if rows.windows(2).any(|w| w[0].0 == w[1].0) {
            return None;
        }
        h.write_shape(&mut shape, &|tid| rows.binary_search_by_key(&tid, |r| r.0).is_ok());
        if V3 {
            put(&mut out, 0);
        }
        let (mut pk, mut pb): (&[u8], u32) = (&[], 0);
        for &(tid, k, len) in &rows {
            put(&mut out, zigzag(tid.0 as i64 - pb as i64));
            put(&mut out, tid.1 as u64);
            put(&mut out, len as u64);
            put_suffix(&mut out, pk, k);
            (pk, pb) = (k, tid.0);
            let exts = toast.and_then(|x| x.rows.get(k)).map_or(&[][..], |e| &e[..]);
            put(&mut out, exts.len() as u64);
            for e in exts {
                put(&mut out, e.col as u64);
                put(&mut out, e.bytes as u64);
                put(&mut out, e.sig);
            }
        }
    }
    put(&mut out, shape.len() as u64);
    out.extend_from_slice(&shape);
    let ixs: Vec<u32> = index_oids(t).into_iter().filter(|o| rf.btrees.contains_key(o)).collect();
    put(&mut out, ixs.len() as u64);
    let mut ixs_sizes = Vec::with_capacity(ixs.len());
    for oid in ixs {
        out.extend_from_slice(&oid.to_le_bytes());
        let bt = &rf.btrees[&oid];
        bt.write_pages(&mut out, V3);
        ixs_sizes.push((oid, bt.nblocks(), bt.height()));
    }
    // (A small record as it is, a bigger one compressed: a tag says which.)
    let mut z = if V3 { vec![PACKED] } else { Vec::new() };
    z.extend_from_slice(&sized_header(t, h, node, cat, &ixs_sizes));
    if out.len() < 1024 {
        z.push(RAW);
        z.extend_from_slice(&out);
    } else {
        z.push(ZSTD);
        z.extend_from_slice(&zc.compress(&out).ok()?);
    }
    if V3 {
        z.extend_from_slice(&crc32fast::hash(&z).to_le_bytes());
    }
    Some(z)
}

/// Verify the entire v3 record before using any of it, including planner sizes.
fn envelope(v: &[u8]) -> Option<(u8, &[u8])> {
    match *v.first()? {
        PACKED => {
            let (body, crc) = v.split_last_chunk::<4>()?;
            (crc32fast::hash(body).to_le_bytes() == *crc).then_some((VERSION, body.get(1..)?))
        }
        RAW | ZSTD | SIZED => Some((2, v)),
        _ => None,
    }
}

/// The sizes a planner reads of a kept table before its models are laid out (`sizes`): its
/// heap's pages, and each btree's pages and root level. Kept only for a heap whose pages are
/// all visible with none prunable: reads of it then change nothing in its models (no page
/// to prune, no index entry to mark dead), so they needn't wait for the layout.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sizes {
    pub heap: u32,
    /// (index, pages, root level)
    pub btrees: Vec<(u32, u32, u32)>,
}

/// A record's first byte when the sizes come first (`SIZED`, the relfilenode, the
/// definition's token, then the sizes), before the record as it was (`RAW` / `ZSTD`): the
/// sizes read without decompressing the rows. (Older builds don't know the tag: they lay
/// the table out from its rows.)
const SIZED: u8 = 0xf2;

fn sized_header(t: &Table, h: &Heap, node: u32, cat: &Catalog, btrees: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    if h.visibility_watch().is_none() || h.any_prunable() {
        return out;
    }
    out.push(SIZED);
    out.extend_from_slice(&node.to_le_bytes());
    out.extend_from_slice(&token(cat, t).to_le_bytes());
    put(&mut out, h.nblocks() as u64);
    put(&mut out, btrees.len() as u64);
    for &(oid, pages, level) in btrees {
        out.extend_from_slice(&oid.to_le_bytes());
        put(&mut out, pages as u64);
        put(&mut out, level as u64);
    }
    out
}

/// A record's sizes (`Sizes`), when it has them for relfilenode `node` and definition
/// `token`; and the record after them.
fn read_sizes(v: &[u8], node: u32, token: u64) -> (Option<Sizes>, &[u8]) {
    let Some((&SIZED, rest)) = v.split_first() else { return (None, v) };
    let mut r = Rd(rest);
    let mut read = || -> Option<Sizes> {
        let same = u32::from_le_bytes(r.take(4)?.try_into().ok()?) == node
            && u64::from_le_bytes(r.take(8)?.try_into().ok()?) == token;
        let heap = u32::try_from(r.get()?).ok()?;
        let mut btrees = Vec::new();
        for _ in 0..r.get()? {
            let oid = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
            btrees.push((oid, u32::try_from(r.get()?).ok()?, u32::try_from(r.get()?).ok()?));
        }
        same.then_some(Sizes { heap, btrees })
    };
    let s = read();
    (s, r.0)
}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn get(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            v |= ((b & 0x7f) as u64) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }
    fn delta(&mut self, prev: u64) -> Option<u64> {
        let z = self.get()?;
        let d = (z >> 1) as i64 ^ -((z & 1) as i64);
        prev.checked_add_signed(d)
    }
    /// A key stored as its shared prefix with the previous key (the last `prev` bytes of
    /// `keys`) and the rest, appended to `keys`.
    fn suffix_into(&mut self, keys: &mut Vec<u8>, prev: usize) -> Option<()> {
        let shared = self.get()? as usize;
        let n = self.get()? as usize;
        if shared > prev {
            return None;
        }
        let start = keys.len() - prev;
        keys.extend_from_within(start..start + shared);
        keys.extend_from_slice(self.take(n)?);
        Some(())
    }
}

/// A record `encode` wrote, when it is of relfilenode `node`, definition `token` and
/// fillfactor `ff`. (The definition's hash covers the btrees' options kept with them.)
fn decode(v: &[u8], node: u32, token: u64, ff: usize) -> Option<Restore> {
    let raw;
    let (version, v) = envelope(v)?;
    let (sizes, v) = read_sizes(v, node, token);
    let body = match v.split_first()? {
        (&RAW, b) => b,
        (&ZSTD, b) => {
            raw = zstd::stream::decode_all(b).ok()?;
            &raw[..]
        }
        _ => return None,
    };
    let mut r = Rd(body);
    if r.take(1)? != [version]
        || u32::from_le_bytes(r.take(4)?.try_into().ok()?) != node
        || u64::from_le_bytes(r.take(8)?.try_into().ok()?) != token
        || r.get()? != ff as u64
    {
        return None;
    }
    let n = r.get()? as usize;
    let width = if version == 2 { 0 } else { r.get()? as usize };
    let mut exts = Vec::new();
    let mut heap = if width != 0 {
        let keys = r.take(n.checked_mul(width)?)?;
        let entries = r.take(n.checked_mul(8)?)?;
        Heap::from_sorted(ff, keys, width, entries)?
    } else {
        let rows = read_rows(&mut r, n, &mut exts)?;
        let (h, moved, _) = rows.restored(ff);
        if moved {
            return None;
        }
        h
    };
    let len = r.get()? as usize;
    heap.read_shape(r.take(len)?)?;
    let mut btrees = HashMap::new();
    for _ in 0..r.get()? {
        let oid = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
        if btrees.insert(oid, Btree::read_image(&mut r.0)?).is_some() {
            return None;
        }
    }
    if let Some(s) = sizes
        && (s.heap != heap.nblocks() || s.btrees.len() != btrees.len() || s.btrees.iter().any(|&(oid, pages, height)| {
            btrees.get(&oid).is_none_or(|b| b.nblocks() != pages || b.height() != height)
        }))
    {
        return None;
    }
    r.0.is_empty().then_some(Restore { heap: Box::new(heap), exts, btrees })
}

fn read_rows(r: &mut Rd<'_>, n: usize, exts: &mut Vec<(Vec<u8>, Vec<NewExt>)>) -> Option<KeptRows> {
    if n > r.0.len() / 6 {
        return None;
    }
    let mut rows = KeptRows { keys: Vec::new(), rows: Vec::with_capacity(n) };
    let mut pb = 0u64;
    let mut prev = 0;
    for i in 0..n {
        pb = r.delta(pb)?;
        let off = u16::try_from(r.get()?).ok()?;
        let len = u32::try_from(r.get()?).ok()?;
        let start = rows.keys.len();
        r.suffix_into(&mut rows.keys, prev)?;
        prev = rows.keys.len() - start;
        let end = u32::try_from(rows.keys.len()).ok()?;
        rows.rows.push((end, len, (u32::try_from(pb).ok()?, off)));
        let mut e = Vec::new();
        for _ in 0..r.get()? {
            let (col, bytes, sig) = (r.get()? as usize, r.get()? as usize, r.get()?);
            e.push(NewExt { col, bytes, sig });
        }
        if !e.is_empty() {
            exts.push((rows.key(i).to_vec(), e));
        }
    }
    Some(rows)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;

    fn prepared() -> (tempfile::TempDir, Arc<Engine>, Session, Arc<Table>) {
        let dir = tempfile::tempdir().unwrap();
        let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "kept-test").unwrap();
        s.query("CREATE TABLE ks (id int PRIMARY KEY, a text); CREATE INDEX ks_a ON ks(a);
            INSERT INTO ks SELECT g, repeat('p', 80) || g FROM generate_series(1, 3000) g;
            DELETE FROM ks WHERE id % 2 = 0").unwrap();
        s.query("VACUUM ANALYZE ks").unwrap();
        let t = s.state.db.catalog().tables.values().find(|t| t.name == "ks").unwrap().clone();
        (dir, eng, s, t)
    }

    // Persist and reopen just the model state. No background builder is started, so the
    // first planner read deterministically uses the kept header.
    fn reopen_models(db: &Database) {
        reopen_within(db, None);
    }

    fn reopen_within(db: &Database, until: Option<std::time::Instant>) {
        persist_inner(db, until).unwrap();
        for shard in db.relfiles.all() {
            let mut rf = shard.write();
            rf.heaps.clear();
            rf.btrees.clear();
            rf.toast.clear();
            rf.clean.clear();
        }
        open(db, &[]).unwrap();
    }

    /// A close that runs out of time keeps the tables nobody changed since they came from their records, which are still right, and
    /// none of the others: they are laid out from their rows.
    #[test]
    fn a_close_short_of_time_keeps_what_is_unchanged() {
        let (_dir, _eng, mut s, t) = prepared();
        s.query("CREATE TABLE changed(id int PRIMARY KEY); INSERT INTO changed SELECT generate_series(1, 3000);
            CREATE TABLE renamed(id int PRIMARY KEY); INSERT INTO renamed SELECT generate_series(1, 3000)").unwrap();
        let db = s.state.db.clone();
        reopen_models(&db);
        let oid = |n: &str| db.catalog().tables.values().find(|t| t.name == n).unwrap().oid;
        let kept = |o: u32| db.relfiles.of(o).read().kept.contains(&o);
        let (changed, renamed) = (oid("changed"), oid("renamed"));
        assert!(kept(t.oid) && kept(changed) && kept(renamed));
        // (Read, from its layout; changed; and with another definition than its record's.)
        for q in ["SELECT pg_relation_size('ks'), count(*) FROM ks", "INSERT INTO changed VALUES (0)", "SELECT count(*) FROM renamed", "ALTER TABLE renamed ADD x int"] {
            s.query(q).unwrap();
        }
        [t.oid, changed, renamed].iter().for_each(|o| load(&db, *o));
        let past = std::time::Instant::now();
        reopen_within(&db, Some(past));
        assert_eq!([t.oid, changed, renamed].map(kept), [true, false, false]);
        assert_eq!(format!("{:?}", s.query("SELECT count(*) FROM changed").unwrap()[0].rows), "[[Int8(3001)]]");
        s.query("SELECT pg_relation_size('changed'), pg_relation_size('renamed')").unwrap();
        reopen_models(&db);
        assert_eq!([t.oid, changed, renamed].map(kept), [true, true, true]);
    }

    /// Every relation's size, as monitoring asks for it, comes from what was kept: no table is laid out for it, and it is what it was.
    #[test]
    fn sizes_of_kept_tables_lay_nothing_out() {
        let (_dir, _eng, mut s, t) = prepared();
        s.query("CREATE TABLE lob(id int PRIMARY KEY, v text); ALTER TABLE lob ALTER v SET STORAGE EXTERNAL;
            INSERT INTO lob SELECT g, repeat('w', 5000) FROM generate_series(1, 60) g; CREATE INDEX lob_h ON lob USING hash (id);
            CREATE TABLE fresh(id int PRIMARY KEY); INSERT INTO fresh SELECT generate_series(1, 5000); DELETE FROM fresh WHERE id > 100").unwrap();
        s.query("VACUUM lob").unwrap();
        let sizes = "SELECT relname, pg_relation_size(oid), pg_relation_size(oid, 'fsm'), pg_relation_size(oid, 'vm') FROM pg_class
            WHERE relkind IN ('r', 'i', 't') AND relname ~ '^(ks|fresh|lob$|lob_pkey|pg_toast_[0-9]+)' AND relname !~ '^pg_toast_(1|2|3|6|8)[0-9]{3}(_index)?$' ORDER BY 1";
        let totals = "SELECT pg_total_relation_size('ks'), pg_table_size('fresh'), pg_indexes_size('ks')";
        let mut ask = |q: &str| format!("{:?}", s.query(q).unwrap()[0].rows);
        let before = (ask(sizes), ask(totals));
        assert!(before.0.contains("lob_pkey") && before.0.contains("pg_toast_"), "{}", before.0);
        let db = s.state.db.clone();
        reopen_models(&db);
        let laid_out = || db.relfiles.all().map(|x| x.read().heaps.len()).sum::<usize>();
        let mut ask = |q: &str| format!("{:?}", s.query(q).unwrap()[0].rows);
        let kept = (ask(sizes), ask(totals));
        assert_eq!((ask(sizes), ask(totals)), kept);
        assert_eq!(laid_out(), 0);
        assert_eq!(kept.1, before.1);
        // They are the laid out models' (a TOAST table's are what a clean restart leaves of it).
        db.catalog().tables.keys().for_each(|o| load(&db, *o));
        assert!(laid_out() > 0);
        assert_eq!((ask(sizes), ask(totals)), kept);
        reopen_models(&db);
        ask(sizes);
        // (Changed, a table's sizes are its models' again.)
        ask("INSERT INTO ks SELECT g, repeat('p', 80) || g FROM generate_series(10000, 14000) g RETURNING 1");
        assert!(db.relfiles.of(t.oid).read().kept_pages.is_empty() && laid_out() > 0);
        let now = ask(totals);
        assert_ne!(now, kept.1);
        reopen_models(&db);
        let mut ask = |q: &str| format!("{:?}", s.query(q).unwrap()[0].rows);
        assert_eq!(ask(totals), now);
    }

    /// What is laid out ahead: the table scanned last, then the others that fit, the smallest first; one that isn't is as it
    /// was kept once a statement uses it, and a close before that keeps its record.
    #[test]
    fn as_many_models_as_fit_are_laid_out_ahead() {
        let (_dir, _eng, mut s, _) = prepared();
        s.query("CREATE TABLE small(id int PRIMARY KEY); INSERT INTO small SELECT generate_series(1, 200);
            CREATE TABLE big(id int PRIMARY KEY, a text); INSERT INTO big SELECT g, repeat('q', 50) FROM generate_series(1, 9000) g;
            CREATE TABLE used(id int PRIMARY KEY, a text); INSERT INTO used SELECT g, repeat('r', 50) FROM generate_series(1, 5000) g;
            DELETE FROM big WHERE id % 7 = 0").unwrap();
        for t in ["small", "big", "used"] {
            s.query(&format!("VACUUM ANALYZE {t}")).unwrap();
        }
        let mut one = |q: &str| format!("{:?}", s.query(q).unwrap()[0].rows);
        one("SELECT pg_stat_reset()");
        one("SELECT count(*) FROM used");
        one("SELECT pg_stat_force_next_flush()");
        let shape = "SELECT pg_relation_size('big'), pg_relation_size('big_pkey'), (SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM big)";
        let before = one(shape);
        one("SELECT pg_stat_reset()");
        one("SELECT count(*) FROM used");
        one("SELECT pg_stat_force_next_flush()");
        let db = s.state.db.clone();
        let cat = db.catalog();
        let oid = |n: &str| cat.tables.values().find(|t| t.name == n).unwrap().oid;
        let there = |n: &str| db.relfiles.of(oid(n)).read().heaps.contains_key(&oid(n));
        reopen_models(&db);
        let (room, left) = (guessed_bytes(&cat, &cat.tables[&oid("used")]) + guessed_bytes(&cat, &cat.tables[&oid("small")]), AtomicUsize::new(0));
        build(&db, &|more| {
            let fits = left.load(Relaxed) + more <= room;
            left.fetch_add(if fits { more } else { 0 }, Relaxed);
            fits
        });
        assert_eq!((there("used"), there("small"), there("big")), (true, true, false));
        // (Closed again before anybody used `big`.)
        reopen_models(&db);
        build(&db, &|_| false);
        assert!(!there("big") && !there("used"));
        let mut one = |q: &str| format!("{:?}", s.query(q).unwrap()[0].rows);
        assert_eq!(one(shape), before);
        assert!(there("big"));
    }

    #[test]
    fn packed_restore_matches_row_rebuild() {
        fn run(packed: bool) -> Vec<Vec<Vec<Value>>> {
            let (_dir, eng, mut s, _) = prepared();
            s.query("CREATE EXTENSION pg_visibility;
                CREATE TABLE hp(id int PRIMARY KEY, k int, pad text) WITH (fillfactor=75);
                INSERT INTO hp SELECT i, i%11, repeat('x',60) FROM generate_series(1, 2000) i;
                CREATE INDEX hp_k ON hp(k); DELETE FROM hp WHERE id BETWEEN 100 AND 400").unwrap();
            s.query("VACUUM (ANALYZE) hp").unwrap();
            s.query("INSERT INTO hp SELECT i, i%11, repeat('y',60) FROM generate_series(2001,2200) i").unwrap();
            let mut reader = eng.connect(2, "postgres", "postgres", "old").unwrap();
            reader.query("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM hp").unwrap();
            s.query("UPDATE hp SET pad = 'hot' WHERE id%13=0; DELETE FROM hp WHERE id%53=0").unwrap();
            s.query("VACUUM (ANALYZE) hp").unwrap();
            reader.query("COMMIT").unwrap();
            drop(reader);
            let db = s.state.db.clone();
            let cat = db.catalog();
            let t = cat.tables.values().find(|t| t.name == "hp").unwrap();
            let node = cat.relfilenode(t.oid).unwrap();
            let v2 = {
                let rf = db.relfiles.of(t.oid).read();
                let mut zc = zstd::bulk::Compressor::new(1).unwrap();
                encode::<false>(&rf, &cat, t, &rf.heaps[&t.oid], node, &Vis::new(db.xids()), &mut zc).unwrap()
            };
            reopen_models(&db);
            if !packed {
                db.store.commit(vec![(key(t.oid), Some(v2.into()))], |_| Ok(())).unwrap();
            }
            let (r, _) = record(&db, &cat, t).unwrap();
            let live = r.heap.committed_rows(&Vis::new(db.xids()));
            assert!(live.iter().any(|&(tid, _, _)| r.heap.hot_root(tid) != tid));
            assert!(live.windows(2).any(|w| w[0].1 > w[1].1));
            drop(r);
            s.query("SET enable_seqscan=off; SET enable_bitmapscan=off; SET max_parallel_workers_per_gather=0").unwrap();
            let mut out = Vec::new();
            for q in [
                "SELECT * FROM pg_visibility_map('hp') ORDER BY blkno",
                "SELECT ctid,id FROM hp WHERE k=3",
                "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT id FROM hp WHERE id<950",
                "INSERT INTO hp SELECT i, i%11, 'next' FROM generate_series(2201,2250) i RETURNING ctid",
                "VACUUM (ANALYZE) hp",
                "SELECT relname,relpages,relallvisible FROM pg_class WHERE relname IN ('hp','hp_pkey','hp_k') ORDER BY 1",
                "SELECT ctid,id FROM hp WHERE k=3",
            ] {
                out.push(s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}")).pop().unwrap().rows);
            }
            assert!(out[2].iter().any(|row| row[0].as_str().is_some_and(|s| s.contains("Heap Fetches:"))));
            out
        }
        assert_eq!(run(true), run(false));
    }

    #[test]
    fn damaged_kept_record_is_rebuilt_from_rows() {
        let (_dir, _eng, mut s, t) = prepared();
        let db = s.state.db.clone();
        reopen_models(&db);
        let mut bytes = db.store.get(&key(t.oid), db.store.visible_ts()).unwrap().unwrap().to_vec();
        assert_eq!(bytes[0], PACKED);
        assert!(envelope(&bytes[..bytes.len() - 1]).is_none());
        bytes[0] = 0x74;
        assert!(envelope(&bytes).is_none());
        bytes[0] = PACKED;
        *bytes.last_mut().unwrap() ^= 1;
        db.store.commit(vec![(key(t.oid), Some(bytes.into()))], |_| Ok(())).unwrap();
        assert!(record(&db, &db.catalog(), &t).is_none());
        assert!(sizes(&db, &db.catalog(), &t).is_none());
        let r = s.query("SELECT count(*) FROM ks").unwrap();
        assert_eq!(r.last().unwrap().rows, vec![vec![Value::Int8(1500)]]);
        assert!(db.relfiles.of(t.oid).read().heaps.contains_key(&t.oid));
    }

    #[test]
    fn header_pages_are_available_before_layout() {
        let (_dir, _eng, mut s, t) = prepared();
        let ix = t.pkey_index.unwrap();
        let pages = btree_blocks(t.oid, ix, &s.state.db).unwrap();
        assert!(pages > 1);
        s.query("SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
        let query = "EXPLAIN SELECT a FROM ks WHERE id < 1000";
        let before = s.query(query).unwrap().pop().unwrap().rows;
        reopen_models(&s.state.db);
        s.apply_step(|ctx| {
            assert!(planned_heap_blocks(&t, ctx)?.is_some());
            let rf = ctx.sess.db.relfiles.of(t.oid).read();
            assert!(!rf.heaps.contains_key(&t.oid));
            assert!(sizes_read(&rf, t.oid).is_some());
            drop(rf);
            assert_eq!(btree_blocks(t.oid, ix, &ctx.sess.db), Some(pages));
            Ok(())
        }).unwrap();
        assert_eq!(s.query(query).unwrap().pop().unwrap().rows, before);
        assert!(!s.state.db.relfiles.of(t.oid).read().heaps.contains_key(&t.oid));
        s.apply_step(|ctx| {
            assert!(heap_blocks(&t, ctx)?.is_some());
            assert!(!ctx.sess.db.relfiles.of(t.oid).read().kept_sizes.contains_key(&t.oid));
            assert_eq!(btree_blocks(t.oid, ix, &ctx.sess.db), Some(pages));
            Ok(())
        }).unwrap();
        assert_eq!(s.query(query).unwrap().pop().unwrap().rows, before);
    }

    #[test]
    fn missing_tree_discards_header_before_row_rebuild() {
        let (_dir, _eng, mut s, t) = prepared();
        // A valid kept heap may omit an index whose model was not present at close.
        let missing = t.indexes[0];
        s.state.db.relfiles.of(t.oid).write().btrees.remove(&missing);
        reopen_models(&s.state.db);
        s.apply_step(|ctx| {
            assert!(planned_heap_blocks(&t, ctx)?.is_some());
            assert!(ctx.sess.db.relfiles.of(t.oid).read().kept_sizes.contains_key(&t.oid));
            let indexes = crate::sql::binder::bound_indexes(&t, ctx)?;
            load(&ctx.sess.db, t.oid);
            assert!(!ctx.sess.db.relfiles.of(t.oid).read().kept_sizes.contains_key(&t.oid));
            assert!(sizes_read(&ctx.sess.db.relfiles.of(t.oid).read(), t.oid).is_none());
            assert!(ensure(&t, &indexes, ctx)?);
            let rf = ctx.sess.db.relfiles.of(t.oid).read();
            assert!(!rf.kept_sizes.contains_key(&t.oid));
            assert!(rf.btrees.contains_key(&missing));
            Ok(())
        }).unwrap();
        let r = s.query("SELECT count(*) FROM ks").unwrap();
        assert_eq!(r.last().unwrap().rows, vec![vec![Value::Int8(1500)]]);
    }
}
