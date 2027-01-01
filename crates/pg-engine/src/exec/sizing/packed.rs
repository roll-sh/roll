//! Models nobody has used for a while, packed (`catalog::pack`): a table's heap, btrees and out-of-line values together, compressed
//! into a temporary file (a sixth to a half of what they take laid out: `PackedBytes`). Nothing is lost by it, so a table may be
//! packed whatever its rows' transactions do, and it is laid out again by whoever comes to its models next (`Database::models`).
//!
//! - The files are in the database's spill directory, like a sort's, for nobody else to read. They go when they are no longer right and
//!   as the database closes (`closed`); what a kill leaves, its next opening removes with the rest of that directory (`Store::open`).
//!   A disk that is full leaves the bytes in memory. Models only read since they came back keep their file (`RelFiles::clean`):
//!   packing them again writes nothing.
//!
//! - Before that single leaves of btrees go (`btsim::cell`): most of what models take, and a statement needs a few of them. To pack a
//!   whole table takes longer, and to bring it back for one row much longer, so it is what is left to do when no more leaves are there.
//!
//! - What says when: the memory the server really uses (`Use`) beside what it may use (`configuration::server_memory`), so that models which fit
//!   stay. Past `START` of it leaves go, down to `STOP`: any of tables nobody has used for `IDLE`, then those nobody has looked at
//!   lately, then any. Past `MOST` whole tables, the one used longest ago first, of several the largest (`to_go`); they go as soon as
//!   leaves would where the disk has no room for leaves. Asked before models are laid out (`room_for`), as many leaves have come back
//!   (`fetched`), and once a second, on a small server four times, while the process uses more than half of its memory. Where it is
//!   nearly all in use (`Use::tight`), sessions wait for what is being let go before they bring more back.
//! - A table's models leave the maps, and come back, under its shard's lock at once; the packing itself holds no lock. Meanwhile
//!   its entry in `RelFiles::packed` is `Moving`: whoever needs them waits. A table forgotten meanwhile (dropped, truncated)
//!   has no entry any more, or another one: what was packed is thrown away.
//! - Nobody finds a model missing: `Database::models` asks again once it has the lock.

use super::*;
use crate::catalog::btsim;
use crate::catalog::pack::{In, Out, Pack, pack_struct};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

pack_struct!(Toast { next_id, ids, rows });
pack_struct!(Ext { col, id, bytes, sig });
pack_struct!(crate::storage::toast::ValueId { xid, seq });

impl Pack for ToastSource {
    fn pack(&self, w: &mut Out) {
        match self {
            ToastSource::Pointer(id) => (0u8.pack(w), id.pack(w)).1,
            ToastSource::Inline(a, b, c) => (1u8.pack(w), a.pack(w), b.pack(w), c.pack(w)).3,
        }
    }
    fn unpack(r: &mut In) -> std::io::Result<ToastSource> {
        Ok(match u8::unpack(r)? {
            0 => ToastSource::Pointer(Pack::unpack(r)?),
            _ => ToastSource::Inline(Pack::unpack(r)?, Pack::unpack(r)?, Pack::unpack(r)?),
        })
    }
}

/// One table's models: its heap's and its TOAST table's, their btrees', its out-of-line values, each by its oid.
struct Models1 {
    heaps: Vec<(u32, Heap)>,
    btrees: Vec<(u32, Btree)>,
    toast: Option<Toast>,
}
pack_struct!(Models1 { heaps, btrees, toast });

impl Models1 {
    /// Whose models they are.
    fn oids(&self) -> Vec<u32> {
        self.heaps.iter().map(|h| h.0).chain(self.btrees.iter().map(|b| b.0)).collect()
    }

    fn packed(&self) -> std::io::Result<Vec<u8>> {
        let mut w = Out::new()?;
        self.pack(&mut w);
        w.finish()
    }
}

/// Packed models: in a file of their own, removed with this, or, where that can't be written, here. (Small ones always: a file each
/// for thousands of tables isn't worth it.)
pub(super) enum PackedBytes {
    File { path: std::path::PathBuf, len: usize, hash: u64 },
    Here(Vec<u8>),
}

impl Drop for PackedBytes {
    fn drop(&mut self) {
        if let PackedBytes::File { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Bytes written to files, for whoever counts them (`written`).
static WRITTEN: AtomicU64 = AtomicU64::new(0);

/// How many bytes packed models have been written in, in this process.
pub fn written() -> u64 {
    WRITTEN.load(Relaxed)
}

fn hash(b: &[u8]) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = crate::exec::fasthash::FastState::default().build_hasher();
    h.write(b);
    h.finish()
}

impl PackedBytes {
    fn put(db: &Database, bytes: Vec<u8>) -> PackedBytes {
        if bytes.len() < SMALL {
            return PackedBytes::Here(bytes);
        }
        Self::in_file(db, &bytes).unwrap_or_else(|e| {
            tracing::debug!(error = %e, "packed models stay in memory");
            PackedBytes::Here(bytes)
        })
    }

    fn in_file(db: &Database, bytes: &[u8]) -> std::io::Result<PackedBytes> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(test)]
        if tests::FULL.load(Relaxed) {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        static NAME: AtomicU64 = AtomicU64::new(0);
        let dir = db.store.spill_dir().join("models");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.{}", std::process::id(), NAME.fetch_add(1, Relaxed)));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        // (Removed again if the rest fails.)
        let f = PackedBytes::File { path, len: bytes.len(), hash: hash(bytes) };
        file.write_all(bytes)?;
        drop(file);
        WRITTEN.fetch_add(bytes.len() as u64, Relaxed);
        // (Read back before the models go: a disk that doesn't give back what it took isn't used.)
        f.get()?;
        Ok(f)
    }

    fn get(&self) -> std::io::Result<Vec<u8>> {
        match self {
            PackedBytes::Here(b) => Ok(b.clone()),
            PackedBytes::File { path, len, hash: h } => {
                let b = std::fs::read(path)?;
                if b.len() == *len && hash(&b) == *h { Ok(b) } else { Err(std::io::ErrorKind::InvalidData.into()) }
            }
        }
    }

    /// The memory it takes.
    fn here(&self) -> usize {
        match self {
            PackedBytes::Here(b) => b.len(),
            PackedBytes::File { .. } => 0,
        }
    }
}

enum State {
    /// Being packed or laid out again, by whoever has this ticket.
    Moving(u64),
    Packed(PackedBytes),
}

/// A packed table's entry (`RelFiles::packed`).
pub(super) struct Packed {
    state: State,
    /// Its indexes that were dropped meanwhile.
    gone: Vec<u32>,
    /// The insertion targets forgotten meanwhile: a session's, or all.
    targets: Vec<Option<u64>>,
    /// About what its models take laid out.
    laid: usize,
}

impl Packed {
    pub fn moving(&self) -> bool {
        matches!(self.state, State::Moving(_))
    }

    /// About what its models take laid out.
    pub fn laid(&self) -> usize {
        self.laid
    }

    /// Relation `oid` is gone: its model too, if it is here.
    pub fn drop_index(&mut self, oid: u32) {
        self.gone.push(oid);
    }

    fn bytes(&self) -> usize {
        match &self.state {
            State::Packed(b) => b.here(),
            State::Moving(_) => 0,
        }
    }
}

/// A table's models are out of the maps, on their way into a file or back, with its entry `State::Moving(ticket)`: whoever needs them
/// waits for that to end. Should the way end early (a panic), the entry goes as this is dropped, and the table is laid out from its
/// rows as it is next used.
struct OnTheWay<'a> {
    db: &'a Database,
    oid: u32,
    ticket: u64,
}

impl Drop for OnTheWay<'_> {
    fn drop(&mut self) {
        let mut rf = self.db.relfiles.of(self.oid).write();
        if rf.packed.get(&self.oid).is_some_and(|p| matches!(p.state, State::Moving(x) if x == self.ticket)) {
            lost(self.db, &mut rf, self.oid);
            drop(rf);
            self.db.relfiles.notify_built();
        }
    }
}

/// Whoever has table `oid`'s models in hand has had them too long: they are gone, and what comes of it is thrown away
/// (`State::Moving`'s ticket, `kept::Building`'s mark).
pub(super) fn take_over(db: &Database, oid: u32) {
    let mut rf = db.relfiles.of(oid).write();
    if rf.building.contains(&oid) || rf.packed.get(&oid).is_some_and(Packed::moving) {
        tracing::error!(table = oid, "a table's layout wasn't given back in time; it is made anew from its rows");
        lost(db, &mut rf, oid);
        drop(rf);
        db.relfiles.notify_built();
    }
}

/// Table `oid`'s models are gone, wherever they were: its next user lays them out from its rows.
fn lost(db: &Database, rf: &mut RelFiles, oid: u32) {
    if let Some(t) = &db.catalog().index_table(oid) {
        super::forget(rf, t);
    }
    kept::forget(rf, oid);
    rf.dropped.insert(oid);
    rf.saved.remove(oid);
}

fn ticket() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

/// Pack table `t`'s models (its definition as last committed). False: it has none here, or they are in use just now.
pub(super) fn pack(db: &Database, t: &Table) -> bool {
    let oid = t.oid;
    let mine = ticket();
    let (models, clean) = {
        let Some(mut rf) = db.relfiles.of(oid).try_write() else { return false };
        let rf = &mut *rf;
        if !rf.heaps.get(&oid).is_some_and(Heap::loose) || rf.bulk.keys().any(|k| k.0 == oid) || rf.saved.has(oid) {
            return false;
        }
        let mut sizes = kept::Sizes { heap: rf.heaps[&oid].nblocks(), btrees: Vec::new() };
        let mut ixs: Vec<u32> = t.indexes.iter().chain(&t.pkey_index).copied().collect();
        ixs.sort_unstable();
        ixs.dedup();
        sizes.btrees = ixs.iter().filter_map(|i| rf.btrees.get(i).map(|b| (*i, b.nblocks(), b.height()))).collect();
        let laid = rf.model_bytes(t);
        let m = take(rf, t);
        let heaps = m.heaps.iter().map(|(o, h)| (*o, [h.nblocks(), h.fsm_blocks(), h.vm_blocks()]));
        let pages = heaps.chain(m.btrees.iter().map(|(o, b)| (*o, [b.nblocks(), b.fsm_blocks(), 0]))).collect();
        rf.kept_pages.insert(oid, pages);
        rf.packed.insert(oid, Packed { state: State::Moving(mine), gone: Vec::new(), targets: Vec::new(), laid });
        rf.kept_sizes.insert(oid, Some(sizes));
        rf.saved.add(oid);
        // (Unchanged since they were laid out from it: their file is still right.)
        // (Unless an index was made or dropped since: the catalog last committed says whose models are taken.)
        let clean = rf.clean.remove(&oid).filter(|c| c.1 == m.oids()).map(|c| c.0);
        (m, clean)
    };
    let _way = OnTheWay { db, oid, ticket: mine };
    let bytes = match clean {
        Some(f) => {
            debug_assert!(same_models(&f, &models), "models of {oid} changed without a word");
            Ok(f)
        }
        None => models.packed().map(|b| {
            #[cfg(debug_assertions)]
            same_again(oid, &b);
            PackedBytes::put(db, b)
        }),
    };
    let mut rf = db.relfiles.of(oid).write();
    if rf.packed.get(&oid).is_some_and(|p| matches!(p.state, State::Moving(x) if x == mine)) {
        match bytes {
            Ok(b) => rf.packed.get_mut(&oid).expect("its entry").state = State::Packed(b),
            // (Kept as they were.)
            Err(_) => put_back(&mut rf, oid, models),
        }
    }
    drop(rf);
    db.relfiles.notify_built();
    true
}

/// Table `t`'s models out of the maps.
pub(super) fn let_go(rf: &mut RelFiles, t: &Table) -> impl Sized + use<> {
    take(rf, t)
}

fn take(rf: &mut RelFiles, t: &Table) -> Models1 {
    let (mut heaps, mut trees) = (vec![t.oid], t.indexes.iter().chain(&t.pkey_index).copied().collect::<Vec<u32>>());
    if t.toast != 0 {
        heaps.push(t.toast);
        trees.push(t.toast + 1);
    }
    Models1 {
        heaps: heaps.into_iter().filter_map(|o| Some((o, rf.heaps.remove(&o)?))).collect(),
        btrees: trees.into_iter().filter_map(|o| Some((o, rf.btrees.remove(&o)?))).collect(),
        toast: rf.toast.remove(&t.oid),
    }
}

/// What was packed gives the same bytes again once laid out: nothing was left out.
#[cfg(debug_assertions)]
fn same_again(oid: u32, b: &[u8]) {
    let again = In::new(b).and_then(|mut r| Models1::unpack(&mut r)).and_then(|m| m.packed());
    assert!(again.is_ok_and(|a| a == b), "the models of {oid} pack to the same bytes again");
}

/// Whether `f` still says what `m` is, but for what a reader may move under a shared lock (`KeyMap::cursor`, `Btree::head`).
fn same_models(f: &PackedBytes, m: &Models1) -> bool {
    let size = |m: &Models1| (m.heaps.iter().map(|(o, h)| (*o, h.nblocks(), h.versions(), h.writes(), h.all_visible_pages())).collect::<Vec<_>>(), m.btrees.iter().map(|(o, b)| (*o, b.nblocks(), b.tuples)).collect::<Vec<_>>());
    f.get().and_then(|b| In::new(&b).and_then(|mut r| Models1::unpack(&mut r))).is_ok_and(|was| size(&was) == size(m))
}

fn put_back(rf: &mut RelFiles, oid: u32, m: Models1) {
    let (gone, targets) = rf.packed.remove(&oid).map(|p| (p.gone, p.targets)).unwrap_or_default();
    if let Some((_, h)) = m.heaps.first() {
        h.sizes.watch().touch();
    }
    rf.heaps.extend(m.heaps);
    if let Some(h) = rf.heaps.get_mut(&oid) {
        targets.into_iter().for_each(|of| h.forget_target(of));
    }
    rf.btrees.extend(m.btrees.into_iter().filter(|(i, _)| !gone.contains(i)));
    if let Some(x) = m.toast {
        rf.toast.insert(oid, x);
    }
    rf.kept_sizes.remove(&oid);
    rf.kept_pages.remove(&oid);
    rf.saved.remove(oid);
}

/// Lay table `oid`'s packed models out again. False: it has none packed.
pub(super) fn unpack(db: &Database, oid: u32) -> bool {
    let mine = ticket();
    let packed = {
        let mut rf = db.relfiles.of(oid).write();
        let Some(p) = rf.packed.get_mut(&oid) else { return false };
        match std::mem::replace(&mut p.state, State::Moving(mine)) {
            State::Packed(b) => b,
            other => {
                p.state = other;
                drop(rf);
                db.relfiles.wait_built(db, oid);
                return true;
            }
        }
    };
    let _way = OnTheWay { db, oid, ticket: mine };
    // (A read that fails is tried again: nothing else has them.)
    let read = || packed.get().and_then(|b| In::new(&b).and_then(|mut r| Models1::unpack(&mut r)));
    let m = read().or_else(|_| read()).or_else(|_| read());
    let mut rf = db.relfiles.of(oid).write();
    if rf.packed.get(&oid).is_some_and(|p| matches!(p.state, State::Moving(x) if x == mine)) {
        match m {
            Ok(m) => {
                let p = &rf.packed[&oid];
                let whole = (p.gone.is_empty() && p.targets.is_empty()).then(|| m.oids());
                BACK.fetch_add(rf.packed[&oid].laid as u64, Relaxed);
                put_back(&mut rf, oid, m);
                if let Some(of) = whole
                    && matches!(packed, PackedBytes::File { .. })
                {
                    rf.clean.insert(oid, (packed, of));
                }
            }
            Err(e) => {
                // (It was written by this process: no such thing happens. The rows say what they can.)
                tracing::error!(table = oid, error = %e, "a table's packed models can't be read back; they are laid out from its rows, as after a crash");
                kept::forget(&mut rf, oid);
                rf.dropped.insert(oid);
            }
        }
    }
    drop(rf);
    db.relfiles.notify_built();
    LOADS.fetch_add(1, Relaxed);
    true
}

/// Whether models are let go as the server's memory runs short (`set_bounded`): a server's, not a test's or a tool's.
static BOUNDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Percents of it: past which models go, down to which, and past which those of tables in use are packed whole.
const START: usize = 78;
const STOP: usize = 73;
const MOST: usize = 85;
/// Bytes of models laid out again that had been let go (`say_so`).
static BACK: AtomicU64 = AtomicU64::new(0);

/// Models laid out so far: `make_room` has something to look at.
pub(super) static LOADS: AtomicU64 = AtomicU64::new(0);
/// The databases open in this process.
static OPEN: parking_lot::Mutex<Vec<std::sync::Weak<Database>>> = parking_lot::Mutex::new(Vec::new());

/// Models are let go as the server's memory (`configuration::server_memory`) runs short.
pub fn set_bounded() {
    BOUNDED.store(true, Relaxed);
}

/// What the server uses now and what it may.
#[derive(Clone, Copy)]
struct Use {
    now: usize,
    may: usize,
}

impl Use {
    /// None: there is no bound.
    fn read() -> Option<Use> {
        #[cfg(test)]
        tests::READINGS.set(tests::READINGS.get() + 1);
        #[cfg(test)]
        if let n @ 1.. = tests::OWN.get() {
            return Some(Use { now: n, may: 1000 << 20 });
        }
        if !BOUNDED.load(Relaxed) {
            return None;
        }
        let (may, now) = crate::configuration::memory_and_used();
        Some(Use { now, may: may.min(usize::MAX as u64) as usize })
    }

    /// Percent `p` of what it may.
    fn share(self, p: usize) -> usize {
        self.may / 100 * p
    }

    /// So much is in use that whoever wants models back waits for what is being let go: 92 percent, or all but 24 MB. (As much as
    /// sessions bring back at once doesn't shrink with the server.)
    fn tight(self) -> bool {
        self.now > self.share(92).min(self.may.saturating_sub(24 << 20))
    }

    /// The time from look to look.
    fn pause(self) -> std::time::Duration {
        std::time::Duration::from_millis(if self.may < 1 << 30 { 250 } else { 1000 })
    }
}

/// Database `db` is open: its models count.
pub fn opened(db: &Arc<Database>) {
    let mut open = OPEN.lock();
    open.retain(|d| d.strong_count() > 0);
    open.push(Arc::downgrade(db));
}

/// Database `db` closes: the files go with it.
pub fn closed(db: &Database) {
    for shard in db.relfiles.all() {
        let mut rf = shard.write();
        rf.clean.clear();
        rf.packed.clear();
    }
    let _ = std::fs::remove_dir(db.store.spill_dir().join("models"));
}

/// Models too small to be worth it, and those that go first.
const SMALL: usize = 32 << 10;
const BIG: usize = 1 << 20;

/// All leaves of models nobody has used for this long go first.
const IDLE: std::time::Duration = std::time::Duration::from_secs(10);

/// What `make_room` remembers from look to look.
struct Looked {
    at: Option<std::time::Instant>,
    /// The time to the next look, if nothing came back (`Use::pause`).
    pause: std::time::Duration,
    loads: u64,
    read: u64,
    /// Turns that began in the last `IDLE`, a second or more apart, and the last one before them.
    turns: std::collections::VecDeque<(std::time::Instant, u32)>,
    idle: u32,
    /// The minute `say_so` counts, and what had come back as it began.
    minute: Option<(std::time::Instant, u64)>,
}

static LOOKED: parking_lot::Mutex<Looked> = parking_lot::Mutex::new(Looked { at: None, pause: std::time::Duration::from_secs(1), loads: 0, read: 0, turns: std::collections::VecDeque::new(), idle: 0, minute: None });
/// Bytes of leaves read back as `make_room` last looked.
static READ: AtomicU64 = AtomicU64::new(0);
/// So many may come back before the next look: 16 MB, less on a small server.
static STEP: AtomicU64 = AtomicU64::new(16 << 20);

/// So many bytes of leaves have come back since the last look that another one is due.
pub(super) fn fetched() -> bool {
    btsim::cell::READ.load(Relaxed).wrapping_sub(READ.load(Relaxed)) > STEP.load(Relaxed)
}

/// Let models go while the process uses more memory than it may. Called with no lock held; `mine`: the table whose models the caller
/// has just laid out, to use them.
pub(super) fn make_room(mine: Option<(u64, u32)>) {
    // (One at a time.)
    let Some(mut last) = LOOKED.try_lock() else {
        // (Somebody's look may take seconds, and each row of a table too large to be laid out comes here: once a millisecond is enough.)
        thread_local! {
            static ASKED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
        }
        let now = std::time::Instant::now();
        if mine.is_none() && ASKED.get().is_some_and(|a| now - a < std::time::Duration::from_millis(1)) {
            return;
        }
        ASKED.set(Some(now));
        if Use::read().is_some_and(Use::tight) {
            drop(turn(&LOOKED, no_longer_than(std::time::Duration::from_secs(1))));
        }
        return;
    };
    let (loads, read, at) = (LOADS.load(Relaxed), btsim::cell::READ.load(Relaxed), std::time::Instant::now());
    // (First: each row of a table too large to be laid out comes here, and to read what is in use takes some 20 microseconds.)
    if last.loads == loads && !fetched() && last.at.is_some_and(|l| at - l < last.pause) {
        return;
    }
    if let Some(u) = Use::read() {
        STEP.store((u.may as u64 / 64).min(16 << 20), Relaxed);
        last.pause = u.pause();
    }
    (last.at, last.loads, last.read) = (Some(at), loads, read);
    READ.store(read, Relaxed);
    let turn = heapsim::next_turn();
    if last.turns.back().is_none_or(|l| (at - l.0).as_secs() >= 1) {
        last.turns.push_back((at, turn));
    }
    while let Some(&(began, turn)) = last.turns.front()
        && at - began >= IDLE
    {
        last.idle = turn;
        last.turns.pop_front();
    }
    look(last.idle, mine, 0);
    say_so(&mut last, at);
    drop(last);
    if Use::read().is_some_and(|u| u.now > u.share(50)) {
        keep_looking();
    }
}

/// Once a minute at most: so much came back in it that whoever runs the server should know why its statements wait.
fn say_so(last: &mut Looked, at: std::time::Instant) {
    let back = BACK.load(Relaxed) + btsim::cell::READ.load(Relaxed);
    let (began, was) = *last.minute.get_or_insert((at, back));
    if (at - began).as_secs() < 60 {
        return;
    }
    last.minute = Some((at, back));
    let mb = (back - was) >> 20;
    if mb < OFTEN_MB {
        return;
    }
    static LINES: std::sync::OnceLock<Arc<crate::log::Lines>> = std::sync::OnceLock::new();
    let text = format!("this database needs more memory: {mb} MB of its tables' layouts were read back from disk in the last minute");
    let m = crate::log::Message {
        detail: Some("The tables in use don't fit in memory together, so parts of their layouts are put aside and read again by the statements that need them."),
        hint: Some("Give the database more memory, or use fewer large tables at the same time."),
        ..crate::log::Message::log(&text)
    };
    crate::log::write(&crate::log::Format::from_files(None), &crate::log::Who::aux(31, "background writer", &LINES), &m);
}

const OFTEN_MB: u64 = 256;

/// Room for models that are about to be laid out: counted until they are there (dropped).
pub(super) struct Room {
    bytes: usize,
    _one: Option<InLine>,
}

/// Who lays a table out where there is no room for it (`room_for`): the first, and those that wait, in the order they came. (With a
/// lock, and the wait for it in parts, a statement stood for 40 s while others passed it.)
static LINE: parking_lot::Mutex<std::collections::VecDeque<(u64, std::thread::ThreadId)>> = parking_lot::Mutex::new(std::collections::VecDeque::new());
static MOVED: parking_lot::Condvar = parking_lot::Condvar::new();

/// A place in `LINE`, given up as it is dropped.
struct InLine(u64);

impl InLine {
    /// None: `go_on`, asked meanwhile, said no, or this very thread is the first already.
    fn first(mut go_on: impl FnMut() -> Result<bool>) -> Result<Option<InLine>> {
        let (me, thread) = (InLine(ticket()), std::thread::current().id());
        let mut line = LINE.lock();
        if line.front().is_some_and(|f| f.1 == thread) {
            return Ok(None);
        }
        line.push_back((me.0, thread));
        while line.front().is_some_and(|f| f.0 != me.0) {
            // (Not asked with the lock: what it asks may take one.)
            drop(line);
            if !go_on()? {
                return Ok(None);
            }
            line = LINE.lock();
            if line.front().is_some_and(|f| f.0 != me.0) {
                MOVED.wait_for(&mut line, std::time::Duration::from_millis(20));
            }
        }
        drop(line);
        Ok(Some(me))
    }
}

impl Drop for InLine {
    fn drop(&mut self) {
        LINE.lock().retain(|l| l.0 != self.0);
        MOVED.notify_all();
    }
}

/// Models being laid out now, all together (`Room`).
static COMING: AtomicUsize = AtomicUsize::new(0);

impl Drop for Room {
    fn drop(&mut self) {
        COMING.fetch_sub(self.bytes, Relaxed);
    }
}

/// Before table `oid`'s models are laid out: others go first where there is no room for them, one table coming back at a time then.
/// Sessions that each need another table would otherwise lay them all out beside each other, whatever the memory.
///
/// `go_on` is asked while another table comes back: whether to wait on. (A statement's hears a cancel and its timeouts.)
pub(super) fn room_for(db: &Database, oid: u32, mut go_on: impl FnMut() -> Result<bool>) -> Result<Room> {
    if Use::read().is_none() {
        return Ok(Room { bytes: 0, _one: None });
    }
    let bytes = db.relfiles.of(oid).read().packed.get(&oid).map(|p| p.laid).unwrap_or_else(|| {
        let cat = db.catalog();
        cat.index_table(oid).map_or(0, |t| kept::guessed_bytes(&cat, &t))
    });
    let full = || Use::read().is_some_and(|u| u.now + COMING.load(Relaxed) + bytes > u.share(START));
    let mut one = None;
    if bytes >= SMALL && full() {
        one = InLine::first(&mut go_on)?;
        // (Laid out by somebody else meanwhile.)
        if !db.relfiles.saved.has(oid) && db.relfiles.of(oid).read().heaps.contains_key(&oid) {
            return Ok(Room { bytes: 0, _one: None });
        }
        // (Nor does a statement that is over look for what could go: it brings back what it has in hand, and ends.)
        if full()
            && !crate::txn::statement_over()
            && let Some(l) = turn(&LOOKED, &mut go_on)?
        {
            look(l.idle, None, bytes);
        }
    }
    COMING.fetch_add(bytes, Relaxed);
    Ok(Room { bytes, _one: one })
}

/// `m`'s lock. None: `go_on`, asked meanwhile, said no.
fn turn<T>(m: &parking_lot::Mutex<T>, mut go_on: impl FnMut() -> Result<bool>) -> Result<Option<parking_lot::MutexGuard<'_, T>>> {
    loop {
        if let Some(g) = m.try_lock_for(std::time::Duration::from_millis(20)) {
            return Ok(Some(g));
        }
        if !go_on()? {
            return Ok(None);
        }
    }
}

/// `room_for`'s `go_on` for who can't fail: as long as its statement isn't over, which ends at its next check and needn't wait for
/// room until then. (Nobody asks with a shard's lock in hand, which whoever lays a table out may need. Should somebody, it isn't for
/// ever.)
pub(super) fn no_longer_than(wait: std::time::Duration) -> impl FnMut() -> Result<bool> {
    let until = std::time::Instant::now() + wait;
    move || Ok(std::time::Instant::now() < until && !crate::txn::statement_over())
}

/// Table `oid`'s models are there for a statement about to use them: laid out again if they were kept or packed. It waits for others
/// that have them in hand, or lay another table out, as long as it isn't cancelled.
pub(super) fn ready(oid: u32, ctx: &ExecCtx) -> Result<()> {
    let db = &ctx.sess.db;
    while db.relfiles.saved.has(oid) {
        db.relfiles.waits(db, oid, || ctx.check_now())?;
        let room = room_for(db, oid, || ctx.check_now().map(|()| true))?;
        kept::load_in(db, oid, room);
    }
    Ok(())
}

/// While the process uses more than half of its memory, a look each second: writes make models grow without laying any out.
fn keep_looking() {
    static LOOKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if LOOKING.swap(true, Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("roll-models-room".into()).spawn(|| {
        while let Some(u) = Use::read().filter(|u| u.now > u.share(50)) {
            std::thread::sleep(u.pause());
            make_room(None);
        }
        LOOKING.store(false, Relaxed);
    });
    if spawned.is_err() {
        LOOKING.store(false, Relaxed);
    }
}

/// Let models go if the process, with `more` that is about to be laid out, uses more memory than it may.
fn look(idle: u32, mine: Option<(u64, u32)>, more: usize) {
    let Some(u) = Use::read() else { return };
    let now = u.now + COMING.load(Relaxed) + more;
    if now <= u.share(START) {
        return;
    }
    let open: Vec<Arc<Database>> = OPEN.lock().iter().filter_map(std::sync::Weak::upgrade).collect();
    let mut all: Vec<Laid<(usize, Arc<Table>)>> = Vec::new();
    for (d, db) in open.iter().enumerate() {
        let cat = db.catalog();
        for shard in db.relfiles.all() {
            // (A shard a writer has for longer is looked at next time.)
            let Some(rf) = shard.try_read_for(std::time::Duration::from_millis(5)) else { continue };
            for (o, h) in &rf.heaps {
                if let Some(t) = cat.index_table(*o) {
                    let mine = mine == Some((db.instance, *o));
                    all.push(Laid { turn: if mine { u32::MAX } else { h.sizes.last_turn() }, bytes: rf.model_bytes(&t), table: (d, t) });
                }
            }
        }
    }
    let (tables, held) = (all.len(), all.iter().map(|t| t.bytes).sum::<usize>());
    let (whole, parts) = (LET_GO.load(Relaxed), btsim::cell::WRITTEN.load(Relaxed));
    let over = now - u.share(STOP);
    // (Leaves have nowhere to go on a full disk. Whole tables take a part of their memory there.)
    let (nowhere, back) = (std::cell::Cell::new(false), std::cell::Cell::new(0));
    let badly = || if nowhere.get() { over } else { now.saturating_sub(u.share(MOST)) };
    let freed = to_go(all, over, badly, idle, |(d, t), what| match what {
        Go::Whole => {
            let left = pack(&open[*d], t).then(|| open[*d].relfiles.of(t.oid).read().packed.get(&t.oid).map_or((0, 0), |p| (p.laid, p.bytes())))?;
            LET_GO.fetch_add(1, Relaxed);
            Some(left.0.saturating_sub(left.1))
        }
        Go::Leaves { any, want } => {
            let freed = leaves_go(&open[*d], t, any, want);
            // (Not all at the end: the sessions go on meanwhile.)
            back.set(back.get() + freed.unwrap_or(0));
            if back.get() > 16 << 20 {
                back.set(0);
                crate::catalog::modelmem::give_back();
            }
            nowhere.set(nowhere.get() || open[*d].relfiles.no_room());
            freed
        }
    });
    // (What a table takes had changed hands by the time: counted as it went.)
    crate::catalog::modelmem::give_back();
    tracing::debug!(
        own_mb = now >> 20, held_mb = held >> 20, tables, freed_mb = freed >> 20, packed = LET_GO.load(Relaxed) - whole,
        leaves_kb = (btsim::cell::WRITTEN.load(Relaxed) - parts) >> 10, written_mb = (written() + btsim::cell::WRITTEN.load(Relaxed)) >> 20, "size models let go"
    );
}

/// Tables packed so far because the process used too much.
static LET_GO: AtomicU64 = AtomicU64::new(0);

/// A table's models as `look` found them: the turn they were last used in, what they take.
struct Laid<T> {
    turn: u32,
    bytes: usize,
    table: T,
}

/// What of a table's models goes: all of them, or leaves of its btrees (those not looked at lately, or any), about so many bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Go {
    Whole,
    Leaves { any: bool, want: usize },
}

/// Let models of the tables `all` go until `over` bytes were freed: leaves of tables not used since turn `idle`; of the others those
/// not looked at lately, then any; then whole tables until `badly` bytes were, asked once the leaves are gone. The table used longest ago
/// first, of several the largest, and small ones after all the others: they give little and are missed as soon. `go` lets go and says
/// what that freed; None: the table is in use just now. The bytes freed.
fn to_go<T>(mut all: Vec<Laid<T>>, over: usize, badly: impl FnOnce() -> usize, idle: u32, mut go: impl FnMut(&T, Go) -> Option<usize>) -> usize {
    all.retain(|t| t.bytes >= SMALL);
    all.sort_by_key(|x| (x.bytes < BIG, x.turn, std::cmp::Reverse(x.bytes)));
    let mut freed = 0;
    for (unused, any) in [(true, true), (false, false), (false, true)] {
        for t in all.iter_mut().filter(|t| t.bytes >= BIG && (t.turn <= idle) == unused) {
            if freed < over
                && let Some(n) = go(&t.table, Go::Leaves { any, want: over - freed })
            {
                freed += n;
                t.bytes = t.bytes.saturating_sub(n);
            }
        }
    }
    let badly = badly();
    for t in &all {
        // (Never the one that has just been laid out to be used.)
        if freed < badly
            && t.turn != u32::MAX
            && let Some(n) = go(&t.table, Go::Whole)
        {
            freed += n;
        }
    }
    freed
}

/// About `want` bytes of leaves of table `t`'s btrees into the database's file: the bytes freed (`Btree::let_leaves_go`).
fn leaves_go(db: &Database, t: &Table, any: bool, want: usize) -> Option<usize> {
    let file = db.relfiles.leaf_file(db)?;
    let mut freed = 0;
    for &ix in t.indexes.iter().chain(&t.pkey_index) {
        // (A part at a time: whoever needs the table waits for one.)
        let mut left = usize::MAX;
        while left > 0 && freed < want {
            let mut rf = db.relfiles.of(t.oid).try_write_for(std::time::Duration::from_millis(5))?;
            let Some(b) = rf.btrees.get_mut(&ix) else { break };
            left = left.min(b.nblocks() as usize);
            let steps = left.min(256);
            freed += b.let_leaves_go(&file, t.oid, any, (want - freed).min(2 << 20), steps);
            left -= steps;
        }
    }
    file.flush();
    Some(freed)
}

impl Models {
    /// Session `of`'s insertion target in table `table`, or every one's, is forgotten: noted where the table is packed, which needn't
    /// come back for it. (A COMMIT asks, and would stand as long as the disk.) False: it isn't packed.
    pub(super) fn forget_target(&self, table: u32, of: Option<u64>) -> bool {
        if !self.saved.has(table) {
            return false;
        }
        let mut rf = self.of(table).write();
        let Some(p) = rf.packed.get_mut(&table) else { return false };
        if !p.targets.contains(&of) {
            p.targets.push(of);
        }
        true
    }

    /// Whether the disk had no room for leaves a moment ago, or for the file they go into.
    fn no_room(&self) -> bool {
        self.leaves.lock().as_ref().is_none_or(|f| f.no_room())
    }

    /// The file single leaves go into (`btsim::cell`), made as it is first needed. None: the disk has no room for one.
    fn leaf_file(&self, db: &Database) -> Option<Arc<btsim::cell::LeafFile>> {
        let mut f = self.leaves.lock();
        if f.is_none() {
            let saved = self.saved.clone();
            let damaged = Box::new(move |t: u32| {
                saved.damaged.lock().insert(t);
                saved.add(t);
            });
            *f = btsim::cell::LeafFile::new(&db.store.spill_dir().join("models"), damaged).ok().map(Arc::new);
        }
        f.clone()
    }
}

/// A leaf of table `oid`'s models couldn't be read back: they go, and its next user lays them out from its rows. False: none was lost.
pub(super) fn damaged(db: &Database, oid: u32) -> bool {
    if !db.relfiles.saved.damaged.lock().contains(&oid) {
        return false;
    }
    let mut rf = db.relfiles.of(oid).write();
    if db.relfiles.saved.damaged.lock().remove(&oid) {
        lost(db, &mut rf, oid);
    }
    true
}

/// For tests of builds with assertions: after each statement every table's models are packed (`ROLL_PACK_MODELS=1`), or every leaf
/// put into the file (`ROLL_PACK_MODELS=leaves`), so that each use of one is the first since.
pub fn after_each_statement(db: &Database) {
    static ALWAYS: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    if cfg!(debug_assertions) {
        match *ALWAYS.get_or_init(|| std::env::var("ROLL_PACK_MODELS").ok().map(|v| v == "leaves")) {
            Some(false) => _ = pack_all(db),
            Some(true) => _ = leaves_all(db),
            None => {}
        }
    }
}

/// Every leaf of `db`'s models that can be into the file.
fn leaves_all(db: &Database) -> usize {
    let cat = db.catalog();
    cat.tables.values().filter_map(|t| leaves_go(db, t, true, usize::MAX)).filter(|&n| n > 0).count()
}

/// Pack every table's models of `db` that nobody has the lock of just now.
fn pack_all(db: &Database) -> usize {
    let cat = db.catalog();
    let all: Vec<u32> = db.relfiles.all().flat_map(|s| s.read().heaps.keys().copied().collect::<Vec<_>>()).collect();
    all.iter().filter_map(|o| cat.index_table(*o)).filter(|t| pack(db, t)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::session::Session;

    /// The disk is full, as far as packed models go.
    pub(super) static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    fn open(dir: &std::path::Path) -> Arc<Engine> {
        Engine::open(EngineOptions { data_dir: dir.into(), sync: false, max_prepared_transactions: 4, ..Default::default() }).unwrap()
    }

    fn answer(s: &mut Session, q: &str) -> String {
        match s.query(q) {
            Ok(r) => r.iter().map(|r| format!("{:?}", r.rows)).collect::<Vec<_>>().join(";"),
            Err(e) => format!("{} {}", e.code, e.message),
        }
    }

    thread_local! {
        /// The memory the process has, for a test that says so.
        pub(super) static OWN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// How often this thread read what is in use.
        pub(super) static READINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// What goes, in order: leaves of tables nobody uses, longest ago first and of several the largest; those not looked at lately of
    /// the others, then any; whole tables only where it is much too much, small ones last, never the one just laid out; and no more
    /// than needed. What can't be had now is passed over.
    #[test]
    fn what_goes_first() {
        const MB: usize = 1 << 20;
        let gone = |over: usize, badly: usize, busy: &str| {
            let all = [("old", 1, 10), ("small", 0, 0), ("large", 1, 30), ("used", 7, 40), ("last", 9, 50), ("mine", u32::MAX, 60)];
            let all: Vec<_> = all.map(|(table, turn, mb)| Laid { turn, bytes: if mb == 0 { MB / 2 } else { mb * MB }, table }).into();
            let mut size: std::collections::HashMap<&str, usize> = all.iter().map(|t| (t.table, t.bytes)).collect();
            let mut gone = Vec::new();
            let freed = to_go(all, over * MB, || badly * MB, 5, |t, what| {
                let n = match what {
                    _ if *t == busy => return None,
                    Go::Whole => size[t],
                    // (A fifth of what is there wasn't looked at lately; half of it are leaves.)
                    Go::Leaves { any: false, want } => want.min(size[t] / 5),
                    Go::Leaves { any: true, want } => want.min(size[t] / 2),
                };
                *size.get_mut(t).unwrap() -= n;
                gone.push(match what {
                    Go::Whole => t.to_string(),
                    Go::Leaves { any, .. } => format!("{} {} of {t}", n / MB, if any { "any" } else { "unused" }),
                });
                Some(n)
            });
            assert!(freed >= badly * MB, "{gone:?}");
            gone.join(", ")
        };
        assert_eq!(gone(1, 0, ""), "1 any of large");
        assert_eq!(gone(20, 0, ""), "15 any of large, 5 any of old");
        assert_eq!(gone(20, 0, "large"), "5 any of old, 8 unused of used, 7 unused of last");
        let leaves = "15 any of large, 5 any of old, 8 unused of used, 10 unused of last, 12 unused of mine, 16 any of used";
        assert_eq!(gone(66, 0, ""), leaves);
        assert_eq!(gone(66, 60, ""), leaves);
        let more = format!("{leaves}, 20 any of last, 24 any of mine");
        assert_eq!(gone(110, 110, ""), more);
        assert_eq!(gone(200, 111, ""), format!("{more}, large"));
        assert_eq!(gone(200, 166, ""), format!("{more}, large, old, used, last"));
    }

    /// The same statements in two databases, one of them packing its models after each: whatever shows a row's place and
    /// header, a relation's pages or an index's shape answers alike, with transactions open, undone and prepared.
    #[test]
    fn packed_models_answer_as_models_do() {
        for seed in 1..=std::env::var("PACK_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(3u64) {
            let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
            let engines = dirs.each_ref().map(|d| open(d.path()));
            let mut sessions: Vec<[Session; 2]> = (0..3)
                .map(|i| engines.each_ref().map(|e| e.connect(i + 1, "postgres", "postgres", "t").unwrap()))
                .collect();
            let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut rnd = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x % n
            };
            let setup = [
                "CREATE EXTENSION pgstattuple; CREATE EXTENSION pg_visibility; CREATE EXTENSION pg_freespacemap",
                "CREATE TABLE a (id int PRIMARY KEY, k int, pad text) WITH (autovacuum_enabled = off); CREATE INDEX a_k ON a(k); CREATE INDEX a_pad ON a(pad) WHERE k > 3",
                "CREATE TABLE b (id uuid, n bigint, big text) WITH (autovacuum_enabled = off); ALTER TABLE b ALTER big SET STORAGE EXTERNAL; CREATE INDEX b_n ON b(n DESC, id)",
                "CREATE TABLE c (a_id int REFERENCES a ON DELETE CASCADE, t text) WITH (autovacuum_enabled = off); CREATE INDEX c_a ON c(a_id)",
                "INSERT INTO a SELECT g, g % 17, repeat('p', g % 90) FROM generate_series(1, 900) g",
                "INSERT INTO b SELECT md5(g::text)::uuid, (g * 7919) % 1000, repeat(md5(g::text), g % 9 * 12) FROM generate_series(1, 400) g",
                "INSERT INTO c SELECT g % 900 + 1, 'c' || g FROM generate_series(1, 700) g",
            ];
            let mut packed = 0;
            let mut history: Vec<String> = Vec::new();
            let mut run = |who: usize, q: &str, sessions: &mut Vec<[Session; 2]>| {
                let [one, two] = &mut sessions[who];
                let (want, got) = (answer(one, q), answer(two, q));
                if want != got {
                    // (Row by row, for the one that finds it.)
                    for t in ["a", "b", "c"] {
                        let rows = |s: &mut Session| answer(s, &format!("SELECT ctid, xmin, xmax, cmin, cmax FROM {t} ORDER BY ctid"));
                        let (x, y) = (rows(one), rows(two));
                        let differ: Vec<_> = x.split("], [").zip(y.split("], [")).filter(|(a, b)| a != b).take(8).collect();
                        eprintln!("{t}: {differ:#?}");
                    }
                }
                assert_eq!(want, got, "seed {seed}, session {who}: {q}; before it: {history:#?}");
                history.push(format!("{who}: {q}"));
                // (The heaps themselves, whatever a statement may show of them.)
                let heaps = |s: &Session| {
                    let db = s.state.db.clone();
                    let cat = db.catalog();
                    let mut all: Vec<(String, Vec<(&'static str, String)>)> = Vec::new();
                    for t in cat.tables.values() {
                        let rf = db.models(t.oid).read();
                        all.extend(rf.heaps.get(&t.oid).map(|h| (t.name.clone(), h.describe())));
                    }
                    all.sort();
                    all
                };
                for ((t, x), (_, y)) in heaps(one).into_iter().zip(heaps(two)) {
                    let differ: Vec<_> = x.iter().zip(&y).filter(|(a, b)| a != b).take(3).collect();
                    assert!(differ.is_empty() && x.len() == y.len(), "seed {seed}: the heap of {t} after {:#?}: {differ:#?}", &history[history.len().saturating_sub(6)..]);
                }
                packed += if history.len() % 3 == 0 { leaves_all(&two.state.db) } else { pack_all(&two.state.db) };
            };
            for q in setup {
                run(0, q, &mut sessions);
            }
            for step in 0..220 {
                let (who, r) = (rnd(3) as usize, rnd(1000));
                let q = match rnd(26) {
                    0..=3 => format!("INSERT INTO a SELECT 1000 * {step} + g, g % 17, repeat('n', {} ) FROM generate_series(1, {}) g", r % 120, 1 + r % 40),
                    4..=6 => format!("UPDATE a SET k = k + 1 WHERE id % 97 = {}", r % 97),
                    7 => format!("UPDATE a SET pad = pad || 'x' WHERE id BETWEEN {r} AND {}", r + 30),
                    8 => format!("UPDATE a SET id = id + 1000000 WHERE id = {}", r % 900 + 1),
                    9..=10 => format!("DELETE FROM a WHERE id % 53 = {}", r % 53),
                    11 => format!("INSERT INTO b SELECT md5((g + {r})::text)::uuid, g, repeat(md5(g::text), {}) FROM generate_series(1, 9) g", r % 200),
                    12 => format!("UPDATE b SET big = big || 'y' WHERE n % 61 = {}", r % 61),
                    13 => format!("DELETE FROM b WHERE n % 29 = {}", r % 29),
                    14 => format!("SELECT count(*) FROM (SELECT 1 FROM a WHERE id % 41 = {} FOR UPDATE SKIP LOCKED) x", r % 41),
                    15..=16 => "BEGIN".into(),
                    17..=18 => "COMMIT".into(),
                    19 => "ROLLBACK".into(),
                    20 => format!("SAVEPOINT s{}", r % 3),
                    21 => format!("ROLLBACK TO s{}", r % 3),
                    22 => ["VACUUM a", "VACUUM b", "VACUUM (FREEZE) a", "ANALYZE a", "VACUUM c"][r as usize % 5].into(),
                    23 => [
                        "ALTER TABLE a ADD COLUMN IF NOT EXISTS z int DEFAULT 1",
                        "CREATE INDEX IF NOT EXISTS a_x ON a(pad, k)",
                        "DROP INDEX IF EXISTS a_x",
                        "ALTER TABLE a SET (fillfactor = 80)",
                        "REINDEX INDEX a_k",
                        "TRUNCATE c",
                        "SELECT pg_truncate_visibility_map('b')",
                    ][r as usize % 7]
                        .into(),
                    _ => format!("SELECT count(*), min(ctid), max(ctid) FROM a WHERE k = {}", r % 20),
                };
                // (Nobody waits for another's locks.)
                run(who, "SET lock_timeout = 30; SET default_transaction_isolation = 'read committed'", &mut sessions);
                run(who, &q, &mut sessions);
                if step % 11 == 0 {
                    for t in ["a", "b", "c"] {
                        run(who, &format!("SELECT md5(string_agg(ctid || ' ' || xmin || ' ' || xmax || ' ' || cmin || ' ' || cmax, ',' ORDER BY ctid)), count(*) FROM {t}"), &mut sessions);
                        run(who, &format!("SELECT pg_relation_size('{t}'), pg_relation_size('{t}', 'fsm'), pg_relation_size('{t}', 'vm'), pg_table_size('{t}'), pg_indexes_size('{t}')"), &mut sessions);
                        run(who, &format!("SELECT * FROM pgstattuple('{t}'), pg_visibility_map_summary('{t}')"), &mut sessions);
                        run(who, &format!("SELECT sum(avail), count(*) FROM pg_freespace('{t}')"), &mut sessions);
                    }
                    for i in ["a_pkey", "a_k", "a_pad", "b_n", "c_a"] {
                        run(who, &format!("SELECT * FROM pgstatindex('{i}')"), &mut sessions);
                    }
                }
            }
            assert!(packed > 150, "packed {packed} times");
        }
    }

    fn table(s: &mut Session, rows: u32) -> (Arc<Database>, Arc<Table>) {
        s.query(&format!(
            "CREATE TABLE t (id int PRIMARY KEY, a text); CREATE INDEX t_a ON t(a);
             INSERT INTO t SELECT g, md5(g::text) FROM generate_series(1, {rows}) g; DELETE FROM t WHERE id % 3 = 0"
        ))
        .unwrap();
        s.query("VACUUM ANALYZE t").unwrap();
        let db = s.state.db.clone();
        let t = db.catalog().tables.values().find(|t| t.name == "t").unwrap().clone();
        (db, t)
    }

    /// Who holds the line and the looks up for a test. (Two at once, each with one of them, waited for each other.)
    static HOLDS_UP: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    /// Another thread is the first in `LINE`.
    fn other_first() -> InLine {
        std::thread::spawn(|| InLine::first(|| Ok(true)).unwrap().unwrap()).join().unwrap()
    }

    fn files(db: &Database) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(db.store.spill_dir().join("models")).map_or(Vec::new(), |d| d.map(|f| f.unwrap().path()).collect())
    }

    /// A file holds the models of the indexes there were: with one more or one less it isn't used again. (As sessions see the catalog
    /// a moment before the models' own marks go: `CREATE INDEX`, packing meanwhile.) And whoever stops half way with a table's
    /// models in hand leaves no mark that others wait for.
    #[test]
    fn a_file_is_of_the_indexes_it_was_made_with() {
        let _alone = HOLDS_UP.lock();
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let (db, t) = table(&mut s, 9000);
        assert!(pack(&db, &t));
        let shape = answer(&mut s, SHAPE);
        let clean = |db: &Database| db.relfiles.of(t.oid).read().clean.get(&t.oid).map(|c| c.1.len());
        let all = clean(&db).unwrap();
        // (An index less in the table's definition, its tree still there.)
        let mut less = (*t).clone();
        let ix = less.indexes.pop().unwrap();
        assert!(pack(&db, &less));
        assert!(db.relfiles.of(t.oid).read().btrees.contains_key(&ix), "the tree nobody named stays");
        drop(db.models(t.oid).read());
        assert_eq!(clean(&db), Some(all - 1));
        assert!(pack(&db, &t));
        assert_eq!(answer(&mut s, SHAPE), shape);
        assert_eq!(clean(&db), Some(all));
        // Half way: the mark goes, and the table is laid out from its rows.
        assert!(pack(&db, &t));
        let mine = ticket();
        db.relfiles.of(t.oid).write().packed.get_mut(&t.oid).unwrap().state = State::Moving(mine);
        drop(OnTheWay { db: &db, oid: t.oid, ticket: mine });
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t WHERE id > 0"), "[[Int8(6000)]]");
        s.query("UPDATE t SET a = 'z' WHERE id = 10").unwrap();
        // Where it inserts next is forgotten while the table stays packed.
        let target = |db: &Database| db.models(t.oid).read().heaps[&t.oid].target();
        for forgotten in [false, true] {
            s.query(&format!("INSERT INTO t VALUES ({}, 't')", 150_000 + forgotten as i32)).unwrap();
            assert!(pack(&db, &t));
            if forgotten {
                crate::exec::sizing::invalidated(t.oid, &db);
                assert!(db.relfiles.of(t.oid).read().packed.contains_key(&t.oid));
            }
            assert_eq!(target(&db).is_none(), forgotten);
        }
        // Whoever waits for them hears its timeout, whatever it came for.
        s.query("CREATE EXTENSION pgstattuple; CREATE EXTENSION pg_visibility; CREATE TABLE u (id int REFERENCES t, b int); INSERT INTO u VALUES (10, 1)").unwrap();
        // Nor does it wait for ever for its turn to lay it out, where memory is short.
        let mut slow = Vec::new();
        let statements = [
            "UPDATE t SET a = 'y' WHERE id = 10",
            "UPDATE t SET id = id + 100000 WHERE id = 11",
            "INSERT INTO t VALUES (200000, 'n')",
            "INSERT INTO t VALUES (10, 'n') ON CONFLICT (id) DO UPDATE SET a = 'c'",
            "INSERT INTO t SELECT g, 'n' FROM generate_series(300000, 300100) g",
            "DELETE FROM t WHERE id = 13",
            "MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN UPDATE SET a = 'm'",
            "SELECT a FROM t WHERE id = 10",
            "SELECT a FROM t WHERE id = 10 FOR UPDATE",
            "SELECT count(*) FROM t",
            "SELECT count(*) FROM t WHERE a > 'c'",
            "SELECT t.a FROM u JOIN t USING (id)",
            "EXPLAIN SELECT * FROM t ORDER BY a LIMIT 3",
            "SELECT ctid, xmin FROM t WHERE ctid = '(0,1)'",
            "INSERT INTO u VALUES (14, 2)",
            "DELETE FROM u WHERE id = 10",
            "VACUUM t",
            "VACUUM FULL t",
            "ANALYZE t",
            "REINDEX TABLE t",
            "CLUSTER t USING t_a",
            "CREATE INDEX t_more ON t (a, id)",
            "ALTER TABLE t ADD c int DEFAULT 1",
            "ALTER TABLE t ALTER a TYPE varchar(100)",
            "SELECT pg_relation_size('t'), pg_total_relation_size('t')",
            "SELECT * FROM pgstattuple('t')",
            "SELECT * FROM pg_visibility_map('t')",
            "TRUNCATE t CASCADE",
        ];
        for (q, moving) in statements.iter().take(statements.len() - 1).map(|q| (*q, false)).chain(statements.map(|q| (q, true))) {
            s.query("SET statement_timeout = 0; DROP INDEX IF EXISTS t_more").unwrap();
            if q.contains("ADD c") {
                s.query("ALTER TABLE t DROP COLUMN IF EXISTS c").unwrap();
            }
            let t = db.catalog().tables.values().find(|t| t.name == "t").unwrap().clone();
            // (The one before may have given up before it brought the table back.)
            if !db.relfiles.of(t.oid).read().packed.contains_key(&t.oid) && !pack(&db, &t) {
                answer(&mut s, "SELECT pg_relation_size('t')");
                assert!(pack(&db, &t), "before {q}");
            }
            s.query("SET statement_timeout = 200").unwrap();
            let way = moving.then(|| {
                let mine = ticket();
                db.relfiles.of(t.oid).write().packed.get_mut(&t.oid).unwrap().state = State::Moving(mine);
                OnTheWay { db: &db, oid: t.oid, ticket: mine }
            });
            let others = (!moving).then(|| (other_first(), LOOKED.lock()));
            OWN.set(if moving { 0 } else { 999 << 20 });
            let (began, got) = (std::time::Instant::now(), answer(&mut s, q));
            // (Or it needs none of it.)
            let heard = got == "57014 canceling statement due to statement timeout";
            if began.elapsed() > std::time::Duration::from_millis(1500) {
                slow.push(format!("{q} ({moving}): {:?}, {}", began.elapsed(), &got[..got.len().min(60)]));
            }
            OWN.set(0);
            drop(others);
            assert!(heard || !got.starts_with("57") && !got.starts_with("XX"), "{q}: {got}");
            drop(way);
        }
        assert!(slow.is_empty(), "{slow:#?}");
    }

    /// What is in use is read from files of the system: not for each row that asks for room.
    #[test]
    fn rows_dont_each_read_the_memory_in_use() {
        let rows = || {
            let began = std::time::Instant::now();
            READINGS.set(0);
            (0..20_000).for_each(|_| make_room(None));
            (READINGS.get(), began.elapsed())
        };
        // (A few with each look, at most four looks a second; more where other tests lay tables out meanwhile.)
        let (n, took) = rows();
        assert!(n < 2000 + 40 * took.as_secs() as usize + took.as_millis() as usize, "{n} in {took:?}");
        // While somebody looks: once a millisecond.
        let _looks = LOOKED.lock();
        let (n, took) = rows();
        assert!(n <= 1 + took.as_millis() as usize, "{n} in {took:?}");
    }

    /// Who waits to lay a table out comes in turn. One that is cancelled meanwhile, at the front or not, leaves the line to those behind
    /// it, and the first waits for no memory: it goes on with what it can get, however large its table.
    #[test]
    fn nobody_is_passed_over_in_the_line() {
        let _alone = HOLDS_UP.lock();
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let (db, t) = table(&mut s, 9000);
        assert!(pack(&db, &t));
        let (first, came) = (other_first(), parking_lot::Mutex::new(Vec::new()));
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        // (What could go is somebody else's to look at: this test's memory isn't the other tests'.)
        let _looks = LOOKED.lock();
        std::thread::scope(|sc| {
            let all: Vec<_> = (0..5)
                .map(|n| {
                    let (came, cancelled, db, oid) = (&came, &cancelled, &db, t.oid);
                    let waits = sc.spawn(move || {
                        if n % 2 == 0 {
                            assert!(InLine::first(|| Ok(!cancelled.load(Relaxed))).unwrap().is_none());
                            return;
                        }
                        // (There is never enough.)
                        OWN.set(999 << 20);
                        let me = std::thread::current().id();
                        // (At the front it waits for who looks for what could go, and gives that up; asked there once more as it comes.)
                        let mut asked = 0;
                        let room = room_for(db, oid, || {
                            asked += LINE.lock().front().is_some_and(|f| f.1 == me) as u32;
                            Ok(asked < 3)
                        });
                        let room = room.unwrap();
                        assert!(room._one.is_some() && room.bytes > 0);
                        came.lock().push(n);
                    });
                    while !LINE.lock().iter().any(|l| l.1 == waits.thread().id()) {
                        assert!(!waits.is_finished());
                        std::thread::yield_now();
                    }
                    waits
                })
                .collect();
            cancelled.store(true, Relaxed);
            while !all.iter().step_by(2).all(|w| w.is_finished()) {
                std::thread::yield_now();
            }
            assert!(came.lock().is_empty());
            drop(first);
        });
        assert_eq!(*came.lock(), [1, 3]);
    }

    /// Leaves that can't be read back fail the statement that needs them, once; the next lays the models out from the rows. A full
    /// disk leaves them in memory. None of it changes an answer.
    #[test]
    fn leaves_lost_fail_one_statement() {
        use crate::catalog::btsim::cell::tests::{FULL as NO_ROOM, UNREADABLE};
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let (db, t) = table(&mut s, 9000);
        let shape = answer(&mut s, SHAPE);
        let leaves = |db: &Database| t.indexes.iter().chain(&t.pkey_index).map(|i| db.relfiles.of(t.oid).read().btrees[i].bytes()).sum::<usize>();
        let all = leaves(&db);
        NO_ROOM.set(true);
        assert_eq!(leaves_all(&db), 0);
        NO_ROOM.set(false);
        db.relfiles.leaves.lock().as_ref().unwrap().try_again();
        assert_eq!((leaves(&db), answer(&mut s, SHAPE)), (all, shape.clone()));
        assert!(leaves_all(&db) > 0);
        assert!(leaves(&db) < all / 10, "{} of {all}", leaves(&db));
        // One row by its key brings back a leaf or two.
        s.query("UPDATE t SET a = a WHERE id = 7").unwrap();
        assert!(leaves(&db) < all / 5, "{} of {all}", leaves(&db));
        leaves_all(&db);
        UNREADABLE.set(true);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.query("UPDATE t SET a = 'x' WHERE id = 10")));
        s.recover_from_panic();
        UNREADABLE.set(false);
        assert!(r.is_err());
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t WHERE a = 'x'"), "[[Int8(0)]]");
        s.query("UPDATE t SET a = 'x' WHERE id = 10").unwrap();
        assert_eq!(answer(&mut s, "SELECT count(*), count(DISTINCT ctid) FROM t WHERE a = 'x'"), "[[Int8(1), Int8(1)]]");
        s.query("VACUUM t").unwrap();
        leaves_all(&db);
        drop((s, db));
        eng.shutdown();
        drop(eng);
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t WHERE a = 'x'"), "[[Int8(1)]]");
    }


    const SHAPE: &str = "SELECT pg_relation_size('t'), pg_relation_size('t_a'), pg_relation_size('t_pkey'), (SELECT md5(string_agg(ctid::text, ',' ORDER BY id)) FROM t)";

    /// Where the files go, and when: read only, the same one is used again and nothing written; changed, it goes; a full disk leaves
    /// the models in memory; a file that can't be read back costs the pages' shape, no row; nothing is left of a closed database's.
    #[test]
    fn packed_models_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let (db, t) = table(&mut s, 9000);
        let shape = answer(&mut s, SHAPE);
        assert!(pack(&db, &t));
        let first = files(&db);
        assert_eq!(first.len(), 1);
        assert_eq!(std::fs::metadata(&first[0]).unwrap().permissions().mode() & 0o777, 0o600);
        // Read, and packed again: the same file.
        assert_eq!(answer(&mut s, SHAPE), shape);
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t WHERE a > 'c'"), answer(&mut s, "SELECT count(*) FROM t WHERE a || '' > 'c'"));
        assert!(pack(&db, &t));
        assert_eq!((files(&db), db.relfiles.of(t.oid).read().packed.len()), (first.clone(), 1));
        // Changed: another one.
        s.query("UPDATE t SET a = 'x' WHERE id = 4").unwrap();
        assert!(files(&db).is_empty());
        let shape = answer(&mut s, SHAPE);
        assert!(pack(&db, &t));
        assert_eq!(files(&db).len(), 1);
        assert_ne!(files(&db), first);
        // A full disk.
        s.query("UPDATE t SET a = 'x' WHERE id = 5").unwrap();
        let full = answer(&mut s, SHAPE);
        FULL.store(true, Relaxed);
        assert!(pack(&db, &t));
        FULL.store(false, Relaxed);
        assert!(files(&db).is_empty());
        assert_eq!(answer(&mut s, SHAPE), full);
        assert_ne!(full, shape);
        // A file that gives back something else.
        assert!(pack(&db, &t));
        let rows = "SELECT count(*), sum(id), md5(string_agg(a, ',' ORDER BY id)) FROM t";
        std::fs::write(&files(&db)[0], b"nothing of the kind").unwrap();
        let after = answer(&mut s, rows);
        assert_eq!(after, "[[Int8(6000), Int8(27000000), Text(".to_string() + &after[after.find("Text(").unwrap() + 5..]);
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t WHERE a = 'x'"), "[[Int8(2)]]");
        s.query("INSERT INTO t VALUES (3, 'three')").unwrap();
        s.query("VACUUM t").unwrap();
        // Dropped while packed.
        assert!(pack(&db, &t));
        assert_eq!(files(&db).len(), 1);
        s.query("DROP TABLE t").unwrap();
        assert!(files(&db).is_empty());
        // Closed: nothing is left; and what a kill leaves is gone once the database opens again.
        let (_, t) = table(&mut s, 3000);
        let left = db.store.spill_dir().join("models");
        assert!(pack(&db, &t));
        drop(s);
        drop(db);
        eng.shutdown();
        drop(eng);
        assert!(!left.exists());
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("1.1"), b"left by a kill").unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(answer(&mut s, "SELECT count(*) FROM t"), "[[Int8(2000)]]");
        assert!(!left.exists() || files(&s.state.db).is_empty());
    }

    /// Models packed all the time by somebody else while sessions read and write, rename and vacuum: every row by every index,
    /// each index as VACUUM and amcheck's own look find it, and the heap's pages as its rows say.
    #[test]
    fn models_packed_under_the_sessions_using_them() {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE EXTENSION amcheck; CREATE EXTENSION pgstattuple").unwrap();
        for t in ["p", "q"] {
            s.query(&format!("CREATE TABLE {t} (id int PRIMARY KEY, k int, a text); CREATE INDEX {t}_k ON {t}(k); INSERT INTO {t} SELECT g, g % 50, repeat('z', g % 60) FROM generate_series(1, 2000) g")).unwrap();
        }
        let db = s.state.db.clone();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let packed = AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..2 {
                sc.spawn(|| {
                    while !stop.load(Relaxed) {
                        packed.fetch_add(leaves_all(&db) + pack_all(&db), Relaxed);
                        std::thread::yield_now();
                    }
                });
            }
            let workers: Vec<_> = (0..4u64)
                .map(|w| {
                    let eng = &eng;
                    sc.spawn(move || {
                        let mut s = eng.connect(w as i32 + 10, "postgres", "postgres", "t").unwrap();
                        let t = ["p", "q"][w as usize % 2];
                        for i in 0..250u64 {
                            let n = (i * 7919 + w * 131) % 2000 + 1;
                            let q = match (i + w) % 9 {
                                0 | 1 => format!("UPDATE {t} SET k = k + 1 WHERE id = {n}"),
                                2 => format!("INSERT INTO {t} VALUES ({}, {}, 'new')", 100_000 * (w + 1) + i, n % 50),
                                3 => format!("DELETE FROM {t} WHERE id = {n}"),
                                4 => format!("BEGIN; UPDATE {t} SET a = a || 'y' WHERE id BETWEEN {n} AND {}; ROLLBACK", n + 20),
                                5 if i % 40 == 5 => format!("VACUUM {t}"),
                                6 if i % 60 == 6 => format!("ALTER TABLE {t} SET (fillfactor = {})", 70 + i % 30),
                                7 => format!("SELECT count(*) FROM {t} WHERE k = {}", n % 50),
                                _ => format!("SELECT a FROM {t} WHERE id = {n}"),
                            };
                            // (Two updates of one row may meet; nothing else may go wrong.)
                            if let Err(e) = s.query(&q) {
                                assert!(matches!(&*e.code.to_string(), "40P01" | "40001"), "{q}: {} {}", e.code, e.message);
                                let _ = s.query("ROLLBACK");
                            }
                        }
                    })
                })
                .collect();
            for w in workers {
                w.join().unwrap();
            }
            stop.store(true, Relaxed);
        });
        assert!(packed.load(Relaxed) > 50, "packed {} times", packed.load(Relaxed));
        for t in ["p", "q"] {
            let n = answer(&mut s, &format!("SELECT count(*) FROM {t}"));
            assert_eq!(answer(&mut s, &format!("SELECT tuple_count FROM pgstattuple('{t}')")), n);
            for ix in [format!("{t}_pkey"), format!("{t}_k")] {
                assert_eq!(answer(&mut s, &format!("SELECT bt_index_check('{ix}', true)")), r#"[[Text("")]]"#);
            }
            assert_eq!(answer(&mut s, &format!("SET enable_seqscan = off; SELECT count(*) FROM {t} WHERE k >= 0; RESET enable_seqscan")).split(';').nth(1).unwrap(), n);
            s.query(&format!("VACUUM {t}")).unwrap();
            assert_eq!(answer(&mut s, &format!("SELECT dead_tuple_count FROM pgstattuple('{t}')")), "[[Int8(0)]]");
        }
    }
}
