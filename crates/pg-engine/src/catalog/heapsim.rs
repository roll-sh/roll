//! A model of a table's heap file as Postgres lays it out, kept up as rows are written so
//! that pg_relation_size(), the free space map and visibility map forks, relpages after
//! VACUUM and the planner's page counts follow Postgres: 8 kB pages of line pointers and
//! MAXALIGNed tuples, new versions on the old version's page when they fit (HOT), dead
//! versions holding their space until pruning or VACUUM reclaims it, inserts placed by the
//! relation's cached target page and the free space map, bulk loads extending the file in
//! growing batches, and VACUUM truncating only empty trailing pages.
//!
//! Tuples are tracked by the row's storage key; transaction ids are the engine's.

use crate::txn::xids::Xids;
use crate::exec::fasthash::HashMap;

mod lps;

pub const BLCKSZ: usize = 8192;
pub const PAGE_HEADER: usize = 24;
pub const ITEM_ID: usize = 4;
pub const MAX_HEAP_TUPLES: usize = 291;
/// MaxHeapTupleSize: a page less its header and one line pointer.
pub const MAX_HEAP_TUPLE_SIZE: usize = BLCKSZ - 32;
const FSM_NODES: usize = BLCKSZ - PAGE_HEADER - 4;
const FSM_NONLEAF: usize = BLCKSZ / 2 - 1;
pub const FSM_SLOTS: usize = FSM_NODES - FSM_NONLEAF;
const FSM_DEPTH: u32 = 3;
const VM_HEAPBLOCKS: usize = (BLCKSZ - PAGE_HEADER) * 4;
const MAX_EXTEND_BY: usize = 64;

/// The running session, as a key: sessions run on threads of their own. (Made once a thread:
/// every row a heap places asks.)
pub(crate) fn session_key() -> u64 {
    thread_local! {
        static KEY: u64 = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::thread::current().id().hash(&mut h);
            h.finish()
        };
    }
    KEY.with(|k| *k)
}

pub fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

/// A heap tuple's address: (block, offset from 1).
pub type Tid = (u32, u16);

/// A model's planner-visible size generation (`sizing::size_watch`): bumped whenever the
/// page counts the planner reads change (a heap's main, fsm and vm forks; a btree's pages
/// and height), retired when the model goes. A clone is a model of its own: a fresh one.
#[derive(Debug, Default)]
pub struct SizeGen(std::sync::Arc<SizeCell>);

#[derive(Debug, Default)]
struct SizeCell {
    generation: std::sync::atomic::AtomicU64,
    /// The turn the model was last used in (`SizeWatch::touch`).
    turn: std::sync::atomic::AtomicU32,
}

/// Turns the models' use is told apart by: one passes when models are laid out, and about each second (`sizing::packed::make_room`).
static TURN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// The turn that is over now: what was used in it or later isn't packed.
pub fn next_turn() -> u32 {
    TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Clone for SizeGen {
    fn clone(&self) -> SizeGen {
        SizeGen::default()
    }
}

impl Drop for SizeGen {
    fn drop(&mut self) {
        self.0.generation.store(u64::MAX, std::sync::atomic::Ordering::Release);
    }
}

impl SizeGen {
    pub fn bump(&self) {
        self.0.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    pub fn watch(&self) -> SizeWatch {
        SizeWatch {
            seen: self.0.generation.load(std::sync::atomic::Ordering::Acquire),
            cell: self.0.clone(),
        }
    }

    /// The turn the model was last used in.
    pub fn last_turn(&self) -> u32 {
        self.0.turn.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// What a model's sizes were when it was taken (`SizeGen::watch`).
#[derive(Clone, Debug)]
pub struct SizeWatch {
    cell: std::sync::Arc<SizeCell>,
    seen: u64,
}

impl SizeWatch {
    /// Whether the relation's planner-visible sizes are still what they were (one atomic
    /// load, no lock). False after any change, and once the model is gone.
    pub fn holds(&self) -> bool {
        self.cell.generation.load(std::sync::atomic::Ordering::Acquire) == self.seen
    }
    /// Whether the model is still there (not dropped, replaced or detached), whatever its
    /// sizes did since.
    pub fn alive(&self) -> bool {
        self.cell.generation.load(std::sync::atomic::Ordering::Acquire) != u64::MAX
    }
    /// A statement uses the model now.
    pub fn touch(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let now = TURN.load(Relaxed);
        if self.cell.turn.load(Relaxed) != now {
            self.cell.turn.store(now, Relaxed);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Xs {
    Committed,
    Aborted,
    Running,
}

/// Transaction states as pruning and VACUUM see them: `horizon` is the oldest
/// transaction a running transaction or a snapshot still held may see as running
/// (anything that ended before it is settled for everyone: GlobalVisState).
pub struct Vis<'a> {
    xids: &'a Xids,
    /// The database's MultiXactIds, for an xmax that is one with an update member.
    multis: Option<&'a parking_lot::Mutex<crate::txn::multixact::MultiXacts>>,
    pub horizon: u64,
    /// The last transaction looked up whose fate is settled (rows come in runs of one
    /// writer's).
    settled: std::cell::Cell<Option<(u64, Xs)>>,
}

impl<'a> Vis<'a> {
    pub fn new(xids: &'a Xids) -> Vis<'a> {
        Self::with_horizon(xids, xids.horizon())
    }

    /// A session's temporary relation's (GlobalVisTempRels): only its own transaction
    /// (`own`, its id if it has one) holds deletions back.
    pub fn temp(xids: &'a Xids, own: Option<u64>) -> Vis<'a> {
        Self::with_horizon(xids, xids.temp_horizon(own))
    }

    fn with_horizon(xids: &'a Xids, horizon: u64) -> Vis<'a> {
        Vis {
            xids,
            multis: None,
            horizon,
            settled: std::cell::Cell::new(None),
        }
    }

    fn state(&self, x: u64) -> Xs {
        if x < crate::txn::xids::FIRST_NORMAL_XID {
            return Xs::Committed;
        }
        if let Some((y, s)) = self.settled.get()
            && y == x
        {
            return s;
        }
        // Ended transactions stay ended: a thread's last answers are kept (direct mapped by
        // xid), so concurrent scans don't all take the xid table's mutex for every row.
        // A cell per slot avoids copying the whole array on each lookup.
        type Slot = std::cell::Cell<(u64, u64, bool)>;
        thread_local! {
            static ENDED: [Slot; 64] = const { [const { std::cell::Cell::new((0, 0, false)) }; 64] };
        }
        let table = self.xids.uid();
        let slot = (x % 64) as usize;
        if let Some(s) = ENDED.with(|c| {
            let (t, y, aborted) = c[slot].get();
            (t == table && y == x).then_some(if aborted { Xs::Aborted } else { Xs::Committed })
        }) {
            self.settled.set(Some((x, s)));
            return s;
        }
        let st = self.xids.status(x);
        let s = match st {
            Ok("in progress") => Xs::Running,
            Ok("aborted") => Xs::Aborted,
            _ => Xs::Committed,
        };
        if st.is_ok() && s != Xs::Running {
            self.settled.set(Some((x, s)));
            ENDED.with(|c| c[slot].set((table, x, s == Xs::Aborted)));
        }
        s
    }

    /// GlobalVisTestIsRemovableXid.
    pub fn removable(&self, x: u64) -> bool {
        x < self.horizon
    }

    /// Transaction `x`'s state, as the MultiXact rules read it.
    pub fn xid_state(&self, x: u64) -> crate::txn::multixact::XState {
        use crate::txn::multixact::XState;
        match self.state(x) {
            Xs::Running => XState::Running,
            Xs::Committed => XState::Committed,
            Xs::Aborted => XState::Aborted,
        }
    }

    pub fn xids(&self) -> &'a Xids {
        self.xids
    }

    /// With the database's MultiXactIds.
    pub fn with_multis(mut self, m: &'a parking_lot::Mutex<crate::txn::multixact::MultiXacts>) -> Vis<'a> {
        self.multis = Some(m);
        self
    }

    /// Multi `m`'s members, when the database's are known.
    pub fn multi_members(&self, m: u32) -> Option<std::sync::Arc<[crate::txn::multixact::Member]>> {
        self.multis?.lock().members(m)
    }
}

/// HeapTupleSatisfiesVacuum's verdict.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Htsv {
    Live,
    Dead,
    RecentlyDead,
    InsertInProgress,
    DeleteInProgress,
}

/// A row version (32 bytes; a page keeps most in 8, `lps::Lps`).
#[derive(Clone, Copy, Debug)]
pub struct Tup {
    pub xmin: u64,
    /// The deleting or updating transaction (0: none).
    pub xmax: u64,
    /// t_cid: the inserting command's id, the deleting one's, or a combo command id for
    /// both (what the cmin and cmax system columns show).
    pub cid: u32,
    /// The row it is a version of (`KeyMap`; `NO_ROW`: none).
    row: u32,
    /// The version this one replaced (followed back when this one's insert aborted): its
    /// offset on this page, 0 for none, or `FAR_PREV` for one on another page, kept in
    /// `Heap::far_prev` while this version's transaction may still abort.
    prev_off: u16,
    /// The next version's offset on this page (HOT chains).
    next: u16,
    /// t_len (the tuple takes MAXALIGN(len) on the page; at most MaxHeapTupleSize, a
    /// longer one held as u16::MAX, which no page has room for either).
    pub len: u16,
    heap_only: bool,
    /// HEAP_HOT_UPDATED (`HOT_UPDATED`) and the xmax's bits (`multixact::XMAX_BITS`: a
    /// lock's, a multi's, HEAP_KEYS_UPDATED).
    flags: u8,
}

/// `Tup::flags`' HEAP_HOT_UPDATED bit.
const HOT_UPDATED: u8 = 1;
const _: () = assert!(crate::txn::multixact::XMAX_BITS & HOT_UPDATED == 0);

/// What a delete or an update leaves on the version it replaces (`Heap::delete_cid`,
/// `Heap::update_cid`): its command id (HeapTupleHeaderAdjustCmax) and xmax, and the xmax
/// the new version starts with (the old one's lockers, still running).
#[derive(Clone, Copy, Debug)]
pub struct Replace {
    pub cmax: u32,
    pub xmax: crate::txn::multixact::Xmax,
    pub carried: crate::txn::multixact::Xmax,
}

impl Replace {
    /// The version's own command id, `xid` alone as its xmax (`key`: a delete's, or an
    /// update changing the key: HEAP_KEYS_UPDATED).
    pub fn plain(t: &Tup, xid: u64, key: bool) -> Replace {
        Replace {
            cmax: t.cid,
            xmax: crate::txn::multixact::Xmax {
                raw: xid,
                bits: if key { crate::txn::multixact::KEYS_UPDATED } else { 0 },
            },
            carried: Default::default(),
        }
    }
}

/// `Tup::prev_off` of a version whose previous one is on another page.
const FAR_PREV: u16 = u16::MAX;

impl Tup {
    pub fn hot_updated(&self) -> bool {
        self.flags & HOT_UPDATED != 0
    }

    fn set_hot_updated(&mut self, on: bool) {
        self.flags = (self.flags & !HOT_UPDATED) | on as u8;
    }

    /// The raw xmax and its bits.
    pub fn xmax_of(&self) -> crate::txn::multixact::Xmax {
        crate::txn::multixact::Xmax {
            raw: self.xmax,
            bits: self.flags & crate::txn::multixact::XMAX_BITS,
        }
    }

    pub fn set_xmax(&mut self, x: crate::txn::multixact::Xmax) {
        self.xmax = x.raw;
        self.flags = (self.flags & HOT_UPDATED) | (x.bits & crate::txn::multixact::XMAX_BITS);
    }

    /// The transaction that updated or deleted the version (HeapTupleHeaderGetUpdateXid; 0:
    /// none, its xmax a lock's only).
    fn update_xid(&self, v: &Vis) -> u64 {
        use crate::txn::multixact::{IS_MULTI, LOCK_ONLY};
        if self.flags & (LOCK_ONLY | IS_MULTI) == 0 {
            return self.xmax;
        }
        crate::txn::multixact::updater(self.xmax_of(), |m| v.multi_members(m))
    }

    fn status(&self, v: &Vis) -> Htsv {
        match v.state(self.xmin) {
            Xs::Aborted => Htsv::Dead,
            Xs::Running => Htsv::InsertInProgress,
            Xs::Committed => {
                let xmax = self.update_xid(v);
                if xmax == 0 {
                    return Htsv::Live;
                }
                match v.state(xmax) {
                    Xs::Aborted => Htsv::Live,
                    Xs::Running => Htsv::DeleteInProgress,
                    Xs::Committed if v.removable(xmax) => Htsv::Dead,
                    Xs::Committed => Htsv::RecentlyDead,
                }
            }
        }
    }
}

/// A live version whose inserter is settled for everyone.
fn visible_to_all(t: &Tup, v: &Vis) -> bool {
    t.xmin < crate::txn::xids::FIRST_NORMAL_XID || v.removable(t.xmin)
}

#[derive(Clone, Copy, Debug)]
enum Lp {
    Unused,
    Dead,
    Redirect(u16),
    Normal(Tup),
}

#[derive(Clone, Debug, Default)]
struct Page {
    lps: lps::Lps,
    /// Bytes of tuple storage (MAXALIGNed).
    used: usize,
    /// PD_PAGE_FULL: an UPDATE found no room here.
    full: bool,
    /// pd_prune_xid (0: nothing prunable).
    prune_xid: u64,
    all_visible: bool,
    /// PD_HAS_FREE_LINES.
    free_lps: bool,
    /// Never initialized (an all-zeroes page from a bulk extension).
    new: bool,
    /// The oldest xmin of a version that may settle (`lps::Lps::settle`; u64::MAX: none,
    /// 0: not known).
    settle_at: u64,
    /// In `Heap::left`.
    queued: bool,
}

impl Page {
    fn fresh() -> Page {
        Page::default()
    }

    fn set_all_visible(&mut self, visible: bool, visible_pages: &mut VisPages) {
        if !visible {
            visible_pages.changed();
        }
        if self.all_visible != visible {
            if visible {
                visible_pages.n += 1;
            } else {
                visible_pages.n -= 1;
            }
            self.all_visible = visible;
        }
    }

    /// PageGetFreeSpace.
    fn free_space(&self) -> usize {
        if self.new {
            return 0;
        }
        let lower = PAGE_HEADER + ITEM_ID * self.lps.len();
        // (A page restored at its rows' stored TIDs can hold more than their re-measured sizes allow.)
        let upper = BLCKSZ.saturating_sub(self.used);
        upper.saturating_sub(lower).saturating_sub(ITEM_ID)
    }

    /// PageGetHeapFreeSpace.
    fn heap_free(&self) -> usize {
        let space = self.free_space();
        if space > 0 && self.lps.len() >= MAX_HEAP_TUPLES && !(self.free_lps && self.lps.any_unused()) {
            return 0;
        }
        space
    }

    /// PageAddItem: the first unused line pointer if the page says it has one, else a
    /// new one at the end.
    fn add(&mut self, t: Tup) -> u16 {
        self.used += maxalign(t.len as usize);
        if t.xmin >= crate::txn::xids::FIRST_NORMAL_XID {
            self.settle_at = self.settle_at.min(t.xmin);
        }
        if self.free_lps {
            if let Some(i) = self.lps.first_unused() {
                self.lps.set(i, Lp::Normal(t));
                return i as u16 + 1;
            }
            self.free_lps = false;
        }
        self.lps.push(Lp::Normal(t));
        self.lps.len() as u16
    }

    fn tup(&self, off: u16) -> Option<Tup> {
        // (Offset 0 is no line pointer's: a TID asked for can have it.)
        match self.lps.get((off as usize).wrapping_sub(1)) {
            Some(Lp::Normal(t)) => Some(t),
            _ => None,
        }
    }

    /// Change the version at `off` (a normal line pointer's: false otherwise).
    fn update_tup(&mut self, off: u16, f: impl FnOnce(&mut Tup)) -> bool {
        self.lps.update((off as usize).wrapping_sub(1), f)
    }

    /// Its versions settled for everyone take their small form (`lps::Lps::settle`).
    fn settle(&mut self, v: &Vis) {
        if self.settle_at < v.horizon {
            self.settle_at = self.lps.settle(v);
        }
    }

    /// PageSetPrunable.
    fn set_prunable(&mut self, xid: u64) {
        if self.prune_xid == 0 || xid < self.prune_xid {
            self.prune_xid = xid;
        }
    }

    /// PageRepairFragmentation: storage is already accounted; trailing unused line
    /// pointers go and the free-line-pointer hint is refreshed.
    fn repair(&mut self) {
        while !self.lps.is_empty() && !self.lps.used(self.lps.len() - 1) {
            self.lps.pop();
        }
        self.free_lps = self.lps.any_unused();
    }

    /// PageTruncateLinePointerArray (keeps at least the first line pointer).
    fn truncate_lps(&mut self) {
        while self.lps.len() > 1 && !self.lps.used(self.lps.len() - 1) {
            self.lps.pop();
        }
        self.free_lps = self.lps.any_unused();
    }
}

// ── free space map ──

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FsmAddr {
    level: u32,
    page: u32,
}

const FSM_ROOT: FsmAddr = FsmAddr {
    level: FSM_DEPTH - 1,
    page: 0,
};

fn fsm_location(blk: u32) -> (FsmAddr, usize) {
    (
        FsmAddr {
            level: 0,
            page: blk / FSM_SLOTS as u32,
        },
        blk as usize % FSM_SLOTS,
    )
}

fn fsm_parent(a: FsmAddr) -> (FsmAddr, usize) {
    (
        FsmAddr {
            level: a.level + 1,
            page: a.page / FSM_SLOTS as u32,
        },
        a.page as usize % FSM_SLOTS,
    )
}

fn fsm_child(a: FsmAddr, slot: usize) -> FsmAddr {
    FsmAddr {
        level: a.level - 1,
        page: a.page * FSM_SLOTS as u32 + slot as u32,
    }
}

fn fsm_physical(a: FsmAddr) -> u32 {
    let mut leaf = a.page as u64;
    for _ in 0..a.level {
        leaf *= FSM_SLOTS as u64;
    }
    let mut pages = 0u64;
    for _ in 0..FSM_DEPTH {
        pages += leaf + 1;
        leaf /= FSM_SLOTS as u64;
    }
    (pages - a.level as u64 - 1) as u32
}

fn avail_cat(avail: usize) -> u8 {
    if avail >= MAX_HEAP_TUPLE_SIZE {
        255
    } else {
        (avail / 32).min(254) as u8
    }
}

fn needed_cat(needed: usize) -> u8 {
    if needed == 0 {
        1
    } else {
        needed.div_ceil(32).min(255) as u8
    }
}

/// One FSM page: a max-tree over its slots' free space categories.
#[derive(Clone, Debug)]
struct FsmPage {
    nodes: Vec<u8>,
    next: usize,
}

impl FsmPage {
    fn new() -> FsmPage {
        FsmPage {
            nodes: vec![0; FSM_NODES],
            next: 0,
        }
    }

    fn get(&self, slot: usize) -> u8 {
        self.nodes[FSM_NONLEAF + slot]
    }

    /// fsm_set_avail.
    fn set(&mut self, slot: usize, v: u8) -> bool {
        let mut n = FSM_NONLEAF + slot;
        let old = self.nodes[n];
        if old == v && v <= self.nodes[0] {
            return false;
        }
        self.nodes[n] = v;
        while n > 0 {
            n = (n - 1) / 2;
            let l = 2 * n + 1;
            let mut m = self.nodes[l];
            if l + 1 < FSM_NODES {
                m = m.max(self.nodes[l + 1]);
            }
            if self.nodes[n] == m {
                break;
            }
            self.nodes[n] = m;
        }
        if v > self.nodes[0] {
            self.rebuild();
        }
        true
    }

    fn rebuild(&mut self) {
        for n in (0..FSM_NONLEAF).rev() {
            let l = 2 * n + 1;
            let mut m = 0;
            if l < FSM_NODES {
                m = self.nodes[l];
            }
            if l + 1 < FSM_NODES {
                m = m.max(self.nodes[l + 1]);
            }
            self.nodes[n] = m;
        }
    }

    /// fsm_search_avail: from the next-slot hint, step right and climb until a subtree
    /// has room, then descend preferring the left.
    fn search(&mut self, min: u8, advance: bool) -> Option<usize> {
        if self.nodes[0] < min {
            return None;
        }
        let target = if self.next < FSM_SLOTS { self.next } else { 0 };
        let mut n = FSM_NONLEAF + target;
        while n > 0 {
            if self.nodes[n] >= min {
                break;
            }
            let mut r = n + 1;
            if (r + 1) & r == 0 {
                r = (r - 1) / 2;
            }
            n = (r - 1) / 2;
        }
        while n < FSM_NONLEAF {
            let l = 2 * n + 1;
            if l < FSM_NODES && self.nodes[l] >= min {
                n = l;
            } else if l + 1 < FSM_NODES && self.nodes[l + 1] >= min {
                n = l + 1;
            } else {
                self.rebuild();
                return None;
            }
        }
        let slot = n - FSM_NONLEAF;
        self.next = slot + advance as usize;
        Some(slot)
    }

    fn truncate(&mut self, nslots: usize) {
        for s in nslots..FSM_SLOTS {
            self.nodes[FSM_NONLEAF + s] = 0;
        }
        self.rebuild();
    }
}

/// A free space map (a heap's; a btree's too, `btsim`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Fsm {
    /// The fork's length in pages.
    blocks: u32,
    pages: HashMap<u32, FsmPage>,
}

impl Fsm {
    /// The fork's length in pages.
    pub(crate) fn blocks(&self) -> u32 {
        self.blocks
    }

    /// Whether page `blk` is recorded with free space.
    pub(crate) fn records_free(&self, blk: u32) -> bool {
        let (a, slot) = fsm_location(blk);
        self.pages.get(&fsm_physical(a)).is_some_and(|p| p.get(slot) > 0)
    }

    /// RecordFreeIndexPage: an index page free for reuse.
    pub(crate) fn record_free_index_page(&mut self, blk: u32) {
        self.record(blk, BLCKSZ - 1);
    }

    /// GetFreeIndexPage: a page recorded free (half a page asked for, as the index access
    /// methods ask), recorded used now (RecordUsedIndexPage).
    pub(crate) fn get_free_index_page(&mut self) -> Option<u32> {
        let blk = self.search(needed_cat(BLCKSZ / 2))?;
        self.record(blk, 0);
        Some(blk)
    }

    /// FreeSpaceMapVacuum: the upper levels brought up to date, so searches find what the
    /// bottom level records.
    pub(crate) fn vacuum_all(&mut self) {
        self.vacuum_range(0, u32::MAX);
    }

    fn page(&mut self, a: FsmAddr, extend: bool) -> Option<&mut FsmPage> {
        let blk = fsm_physical(a);
        if blk >= self.blocks {
            if !extend {
                return None;
            }
            self.blocks = blk + 1;
        }
        Some(self.pages.entry(blk).or_insert_with(FsmPage::new))
    }

    fn set_and_search(&mut self, a: FsmAddr, slot: usize, v: u8, min: u8) -> Option<usize> {
        let p = self.page(a, true)?;
        p.set(slot, v);
        if min == 0 {
            return None;
        }
        p.search(min, a.level == 0)
    }

    /// fsm_search: from the root down, fixing out-of-date upper levels on the way.
    fn search(&mut self, min: u8) -> Option<u32> {
        let mut a = FSM_ROOT;
        let mut restarts = 0;
        loop {
            let (slot, max) = match self.page(a, false) {
                Some(p) => {
                    let s = p.search(min, a.level == 0);
                    (s, p.nodes[0])
                }
                None => (None, 0),
            };
            match slot {
                Some(s) if a.level == 0 => return Some(a.page * FSM_SLOTS as u32 + s as u32),
                Some(s) => a = fsm_child(a, s),
                None if a.level == FSM_ROOT.level => return None,
                None => {
                    let (parent, pslot) = fsm_parent(a);
                    self.set_and_search(parent, pslot, max, 0);
                    restarts += 1;
                    if restarts > 10000 {
                        return None;
                    }
                    a = FSM_ROOT;
                }
            }
        }
    }

    /// RecordPageWithFreeSpace.
    fn record(&mut self, blk: u32, avail: usize) {
        let (a, slot) = fsm_location(blk);
        self.set_and_search(a, slot, avail_cat(avail), 0);
    }

    /// GetRecordedFreeSpace (as a category).
    fn recorded(&mut self, blk: u32) -> u8 {
        let (a, slot) = fsm_location(blk);
        self.page(a, false).map_or(0, |p| p.get(slot))
    }

    /// FreeSpaceMapVacuumRange.
    fn vacuum_range(&mut self, start: u32, end: u32) {
        if end > start {
            let mut eof = false;
            self.vacuum_page(FSM_ROOT, start, end, &mut eof);
        }
    }

    fn vacuum_page(&mut self, a: FsmAddr, start: u32, end: u32, eof: &mut bool) -> u8 {
        if self.page(a, false).is_none() {
            *eof = true;
            return 0;
        }
        *eof = false;
        if a.level > 0 {
            let (mut fs, mut fss) = fsm_location(start);
            let (mut fe, mut fes) = fsm_location(end - 1);
            while fs.level < a.level {
                (fs, fss) = fsm_parent(fs);
                (fe, fes) = fsm_parent(fe);
            }
            let start_slot = if fs.page == a.page {
                fss as isize
            } else if fs.page > a.page {
                FSM_SLOTS as isize
            } else {
                0
            };
            let end_slot = if fe.page == a.page {
                fes as isize
            } else if fe.page > a.page {
                FSM_SLOTS as isize - 1
            } else {
                -1
            };
            let mut child_eof = false;
            let mut slot = start_slot;
            while slot <= end_slot {
                let avail = if !child_eof {
                    self.vacuum_page(fsm_child(a, slot as usize), start, end, &mut child_eof)
                } else {
                    0
                };
                let p = self.page(a, false).expect("fsm page");
                if p.get(slot as usize) != avail {
                    p.set(slot as usize, avail);
                }
                slot += 1;
            }
        }
        let p = self.page(a, false).expect("fsm page");
        p.next = 0;
        p.nodes[0]
    }

    /// FreeSpaceMapPrepareTruncateRel plus the fork's truncation.
    fn truncate(&mut self, nblocks: u32) {
        if self.blocks == 0 {
            return;
        }
        let (a, slot) = fsm_location(nblocks);
        let new_blocks = if slot > 0 {
            match self.page(a, false) {
                Some(p) => p.truncate(slot),
                None => return,
            }
            fsm_physical(a) + 1
        } else {
            let n = fsm_physical(a);
            if self.blocks <= n {
                return;
            }
            n
        };
        self.blocks = new_blocks;
        self.pages.retain(|b, _| *b < new_blocks);
    }
}

// ── the heap ──

/// A bulk insert's state (BulkInsertState): its current page, the pages its last
/// extension added that it hasn't used yet, and how far it has extended so far.
#[derive(Default, Debug)]
pub struct Bistate {
    current: Option<u32>,
    next_free: Option<u32>,
    last_free: u32,
    extended: usize,
}

impl Bistate {
    /// RelationAddBlocks's extension for a bulk insert needing a page: as far as it has
    /// extended so far (at least one page, at most MAX_EXTEND_BY), counted.
    pub fn extend(&mut self) -> usize {
        let by = self.extended.clamp(1, MAX_EXTEND_BY);
        self.extended += by;
        by
    }
}

/// How rows are being inserted.
#[derive(Debug)]
pub struct InsertMode {
    /// HEAP_INSERT_SKIP_FSM unset.
    pub use_fsm: bool,
    pub bistate: Option<Bistate>,
    /// HEAP_INSERT_FROZEN (REFRESH MATERIALIZED VIEW).
    pub frozen: bool,
    /// The table's fillfactor as the inserting statement sees it (RelationGetTargetPageFreeSpace
    /// reads the relation's options as the statement opened it).
    pub fillfactor: usize,
}

impl InsertMode {
    /// A plain INSERT.
    pub fn single() -> InsertMode {
        InsertMode {
            use_fsm: true,
            bistate: None,
            frozen: false,
            fillfactor: 100,
        }
    }

    /// With the table's fillfactor `ff` (`sizing::heap_fillfactor` of the statement's table).
    pub fn with_fillfactor(mut self, ff: usize) -> InsertMode {
        self.fillfactor = ff;
        self
    }

    /// CREATE TABLE AS, a table rewrite: a bulk insert that skips the free space map.
    pub fn bulk() -> InsertMode {
        InsertMode {
            use_fsm: false,
            bistate: Some(Bistate::default()),
            frozen: false,
            fillfactor: 100,
        }
    }
}

/// What VACUUM found.
#[derive(Debug, Default, Clone)]
pub struct VacuumResult {
    pub pages: u32,
    pub live: f64,
    pub all_visible: u32,
    /// Heap tuples whose index entries VACUUM removed (their line pointers are reusable).
    pub dead: Vec<Tid>,
    /// Dead tuples it had to keep, still visible to a running transaction or a snapshot
    /// (vacrel->recently_dead_tuples).
    pub recently_dead: u32,
    /// The pages it had when it began, and those it read (the others its visibility map let
    /// it skip): `live` counts the read ones' tuples (vac_estimate_reltuples' input).
    pub rel_pages: u32,
    pub scanned: u32,
    /// heap_vacuum_rel's report: the tuples whose storage pruning removed (ndeleted), the
    /// pages with dead line pointers and those pointers (lpdead_item_pages / _items),
    /// whether their index entries were removed (an index scan) or that was bypassed, the
    /// pages and tuples it froze, the visibility map bits it set (newly all-visible, of
    /// those also all-frozen, all-visible ones now all-frozen), and whether it skipped an
    /// all-visible page that isn't all-frozen (relfrozenxid can't advance then).
    pub tuples_deleted: u64,
    pub lpdead_pages: u32,
    pub lpdead_items: u64,
    pub index_scans: u32,
    pub bypassed: bool,
    pub frozen_pages: u32,
    pub tuples_frozen: u64,
    pub vm_visible: u32,
    pub vm_visible_frozen: u32,
    pub vm_frozen: u32,
    pub skipped_all_visible: bool,
    /// The oldest MultiXactId left in a read page's xmax (NewRelminMxid's hold; None: none).
    pub min_multi: Option<u32>,
    /// The pages a version's xmax made it freeze (not FREEZE's): their rows' xmins no longer
    /// hold relfrozenxid back.
    pub frozen_blocks: Vec<u32>,
    /// The versions whose xmax freezing changed, and to what.
    pub xmax_changed: Vec<(Tid, crate::txn::multixact::Xmax)>,
}

/// The pages a VACUUM may skip by the visibility map (lazy_scan_heap's skipwithvm,
/// aggressive): none (DISABLE_PAGE_SKIPPING), all-visible ones, or only all-frozen ones (an
/// aggressive VACUUM: FREEZE).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    None,
    AllVisible,
    AllFrozen,
}

/// heap_vac_scan_next_block skips a run of skippable pages only when it is this long.
const SKIP_PAGES_THRESHOLD: u32 = 32;

/// A heap's all-visible pages (exactly the pages with all_visible set; bits change through
/// `Page::set_all_visible`), and a counter bumped whenever a page may stop being
/// all-visible or gets a tuple: a reader that found every page all-visible knows it still
/// holds while the counter stays (`VisWatch`), without the model's lock.
#[derive(Debug, Default)]
struct VisPages {
    n: u32,
    changes: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl VisPages {
    fn changed(&self) {
        self.changes.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

/// Every page of a heap all-visible, as it was found (`Heap::visibility_watch`).
#[derive(Clone, Debug)]
pub struct VisWatch {
    changes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    seen: u64,
    model: SizeWatch,
}

impl VisWatch {
    /// Whether every page is still all-visible (no tuple added, no page's bit cleared, the
    /// model still there): one atomic load each, no lock.
    pub fn holds(&self) -> bool {
        self.changes.load(std::sync::atomic::Ordering::Acquire) == self.seen && self.model.alive()
    }
}

/// Per page, what heap_page_prune_opt's tests need without the model's lock: the page's
/// prune xid when the page is full enough for a prune once that xid is removable, else 0.
/// Kept by the heap's writers under its shard's lock (`Heap::publish_page`); readers holding
/// these (`Heap::prune_hints`) take the lock only for a page that may be pruned. Replaced
/// when the heap outgrows them, and retired when the heap goes: take the heap's again then.
#[derive(Debug, Default)]
pub struct PruneHints {
    slots: Box<[std::sync::atomic::AtomicU64]>,
    retired: std::sync::atomic::AtomicBool,
    /// One past the heap's visibility change count (`VisPages::changes`) when every page was
    /// last found all-visible (`Heap::publish_visibility`); 0: not found so. While the count
    /// is still that, every page still is (`ReadSide::watch`).
    visible_at: std::sync::atomic::AtomicU64,
}

impl PruneHints {
    /// Whether page `blk` may need pruning for a reader whose horizon is `horizon`, of the
    /// table at fillfactor `ff` (true: ask the model). None: these hints were replaced or the
    /// heap is gone.
    pub fn may_prune(&self, blk: u32, horizon: u64, ff: usize) -> Option<bool> {
        use std::sync::atomic::Ordering::Acquire;
        if self.retired.load(Acquire) {
            return None;
        }
        Some(self.slots.get(blk as usize).is_none_or(|h| {
            let x = h.load(Acquire);
            if x == 0 {
                return false;
            }
            if x == HINT_ASK {
                return true;
            }
            let xid = x >> HINT_XID_AT;
            xid < horizon && (x & HINT_FULL != 0 || (x & HINT_FREE) < prune_minfree(ff) as u64)
        }))
    }
}

/// A page's prune hint (`PruneHints`): 0 when it has no prunable xid; else the xid, whether
/// the page is full and its free bytes, which each reader weighs against its own fillfactor
/// (`may_prune`). An xid too wide for the hint asks the model.
fn hint(prune_xid: u64, full: bool, free: usize) -> u64 {
    if prune_xid == 0 {
        return 0;
    }
    if prune_xid >= 1 << (64 - HINT_XID_AT) {
        return HINT_ASK;
    }
    prune_xid << HINT_XID_AT | if full { HINT_FULL } else { 0 } | (free as u64).min(HINT_FREE)
}

const HINT_XID_AT: u32 = 16;
const HINT_FULL: u64 = 1 << 15;
const HINT_FREE: u64 = HINT_FULL - 1;
const HINT_ASK: u64 = u64::MAX;

/// RelationGetTargetPageFreeSpace at fillfactor `ff`.
pub fn save_free(ff: usize) -> usize {
    BLCKSZ * (100 - ff.clamp(10, 100)) / 100
}

/// heap_page_prune_opt's free-space test at fillfactor `ff`: a page with less free than this
/// is worth pruning.
pub fn prune_minfree(ff: usize) -> usize {
    save_free(ff).max(BLCKSZ / 10)
}

/// What a reader needs of a heap without its shard's lock (`Heap::read_side`), kept by a
/// session between statements: its prune hints, whether rows' stored TIDs are the model's,
/// and its visibility watch as last published. Good while the hints aren't retired (the
/// heap outgrew them, or went).
#[derive(Clone, Debug)]
pub struct ReadSide {
    hints: std::sync::Arc<PruneHints>,
    stamped: bool,
    changes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    model: SizeWatch,
}

impl ReadSide {
    /// Whether this is still the heap's (false: take it again under the lock).
    pub fn current(&self) -> bool {
        !self.hints.retired.load(std::sync::atomic::Ordering::Acquire) && self.model.alive()
    }

    /// `Heap::prune_hints`.
    pub fn prune_hints(&self) -> (std::sync::Arc<PruneHints>, bool) {
        (self.hints.clone(), self.stamped)
    }

    /// `Heap::visibility_watch` as the heap last published it: Some only while every page
    /// is still all-visible since then (a page losing it or one added moves the count). None
    /// may also mean it wasn't published since every page became all-visible: the readers'
    /// slower paths find the same then.
    pub fn watch(&self) -> Option<VisWatch> {
        use std::sync::atomic::Ordering::Acquire;
        let at = self.hints.visible_at.load(Acquire);
        let w = VisWatch { changes: self.changes.clone(), seen: at.wrapping_sub(1), model: self.model.clone() };
        (at != 0 && w.holds()).then_some(w)
    }
}

/// A heap's own `PruneHints`: retired when the heap lets them go (replaced, or the heap
/// dropped), so readers holding them come back to the heap.
#[derive(Debug, Default)]
struct HintsHandle(std::sync::Arc<PruneHints>);

impl Drop for HintsHandle {
    fn drop(&mut self) {
        self.0.retired.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// A heap's rows that inserts alone put out of key order (`sizing::displaced_inserts`): each
/// one's key, its place in heap order and the key of the run row after it there.
pub type Displaced = Vec<(Vec<u8>, u64, Option<Vec<u8>>)>;

/// Keys in heap order for a scan looking for displaced rows. Ascending
/// keys can be compared by row number, even while packed as a range.
pub(crate) enum Inserted<'a> {
    Ascending(Vec<u32>, &'a super::keymap::KeyMap),
    Other(Vec<&'a [u8]>),
}

/// `Heap::keep_displaced`'s answer, or how many the displaced rows are more than.
type KeptDisplaced = std::result::Result<Option<std::sync::Arc<Displaced>>, usize>;

#[derive(Debug, Default)]
pub struct Heap {
    pages: Vec<Page>,
    visible_pages: VisPages,
    /// `PruneHints` of its pages.
    hints: HintsHandle,
    keys: super::keymap::KeyMap,
    /// The relation's cached insertion target (smgr_targblock), per session: each
    /// backend keeps its own (sessions are told apart by their threads, a session
    /// running on one thread of its own).
    targets: HashMap<u64, u32>,
    fsm: Fsm,
    vm_blocks: u32,
    /// The fillfactor its pages were laid out with when it was made (`restored`, `rewritten`:
    /// `append`). Placement and pruning take the acting statement's own (`InsertMode::
    /// fillfactor`, the `ff` arguments): an ALTER TABLE ... SET (fillfactor) is seen by its own
    /// transaction at once, by the others once it commits, and a rolled-back one by nobody.
    pub fillfactor: usize,
    /// Tuple versions held (normal line pointers).
    versions: usize,
    /// Versions made by updates whose transaction may still abort, by its xid: (the row's
    /// key, the new version, the key the row had before when that differs). An aborted
    /// one's row goes back to the version it replaced (`settle`) before pruning can
    /// remove the way back.
    pending: HashMap<u64, Vec<(u32, Tid, Option<u32>)>>,
    /// Pages pinned by something else while a scan reads them (an AFTER ROW trigger's
    /// tuple slot): pruning them needs a cleanup lock it can't get.
    pins: HashMap<u32, usize>,
    /// Laid out afresh from rows whose stored TIDs it doesn't keep: where it has a row, not
    /// the TID stored in the row, is its place (a scan's order).
    pub unstamped: bool,
    /// Some row's place doesn't follow its key's order: an update, an insert into free
    /// space before the last row's, rows rekeyed or laid out out of key order. Until then
    /// keys and TIDs increase together, so a sequential scan reading rows in storage order
    /// reads them in heap order (`in_key_order`).
    pub disordered: bool,
    /// The last row placed in key order: its key and TID.
    last_placed: Option<(Vec<u8>, Tid)>,
    /// Deleted rows' last versions, by TID, with their keys: once pruning or VACUUM makes
    /// the line pointer unused (reusable by another row), the key no longer names it.
    deleted: HashMap<Tid, u32>,
    /// The previous versions on other pages of versions whose transactions may still abort
    /// (`Tup::prev_off` `FAR_PREV`), until `settle` finds them ended.
    far_prev: HashMap<Tid, Tid>,
    /// Bumped when (main, fsm, vm) pages change (`size_sig`, `note_size`).
    pub sizes: SizeGen,
    size_sig: (u32, u32, u32),
    /// Pages versions went on that may still settle (`settle_left`; `Page::queued`).
    left: std::collections::VecDeque<u32>,
    /// Versions written and rows deleted or rekeyed so far (`writes`).
    writes: u64,
    /// `sizing::displaced_inserts`' answer for the heap as it was (`displaced_sig`), kept
    /// for the scans after: each sequential scan of a table whose rows a COPY put out of key
    /// order listed every key in heap order and found the longest rising run again (TPC-H
    /// part's 200,000 keys, a scan of q02, q14, q16, q17, q19 and q20 each).
    displaced: parking_lot::Mutex<Option<([u64; 6], KeptDisplaced)>>,
}

impl Heap {
    /// A buffer pin on page `blk` taken (`true`) or dropped.
    pub fn pin(&mut self, blk: u32, on: bool) {
        let n = self.pins.entry(blk).or_default();
        if on {
            *n += 1;
        } else {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.pins.remove(&blk);
            }
        }
    }

    pub fn new(fillfactor: usize) -> Heap {
        Heap {
            fillfactor,
            ..Default::default()
        }
    }

    /// Whether rows in storage (key) order are in heap order: every row was placed after
    /// the rows of smaller keys, and the TIDs rows carry are the model's.
    pub fn in_key_order(&self) -> bool {
        !self.disordered && !self.unstamped
    }

    /// Whether its rows are in key order, whatever TIDs they were stored with: a scan that
    /// doesn't read their TIDs may read them in storage order (`in_key_order` without
    /// `unstamped`).
    pub fn keys_in_heap_order(&self) -> bool {
        !self.disordered
    }

    /// Whether some page has a prunable xid (a delete or an update set pd_prune_xid).
    pub fn any_prunable(&self) -> bool {
        self.pages.iter().any(|p| p.prune_xid != 0)
    }

    /// A row stored under `key` was placed at `tid`.
    fn placed(&mut self, key: &[u8], tid: Tid) {
        if self.disordered {
            return;
        }
        match &mut self.last_placed {
            Some((k, t)) if key > k.as_slice() && tid > *t => {
                k.clear();
                k.extend_from_slice(key);
                *t = tid;
            }
            Some(_) => {
                self.disordered = true;
                self.last_placed = None;
            }
            None => self.last_placed = Some((key.to_vec(), tid)),
        }
    }

    pub fn nblocks(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Bump `sizes` if a fork's length changed since the last call.
    fn note_size(&mut self) {
        let sig = (self.pages.len() as u32, self.fsm.blocks, self.vm_blocks);
        if sig != self.size_sig {
            self.size_sig = sig;
            self.sizes.bump();
        }
    }

    pub fn fsm_blocks(&self) -> u32 {
        self.fsm.blocks
    }

    /// GetRecordedFreeSpace: the free space the FSM records for page `blk`, in bytes (its
    /// category's lower bound; 0 where it has no page).
    pub fn recorded_free(&mut self, blk: u32) -> usize {
        self.fsm.recorded(blk) as usize * 32
    }


    /// Page `blk`'s bytes between its line pointers and its tuples (pd_upper - pd_lower, what a
    /// new tuple and its line pointer take from: `EstHeap::room`'s measure) and line pointers.
    pub fn page_bytes(&self, blk: u32) -> (usize, u16) {
        self.pages.get(blk as usize).map_or((0, 0), |p| {
            let lower = PAGE_HEADER + ITEM_ID * p.lps.len();
            (BLCKSZ.saturating_sub(p.used).saturating_sub(lower), p.lps.len() as u16)
        })
    }

    /// Page `blk`'s free space (PageGetHeapFreeSpace) and line pointers.
    pub fn page_room(&self, blk: u32) -> (usize, u16) {
        self.pages.get(blk as usize).map_or((0, 0), |p| (p.heap_free(), p.lps.len() as u16))
    }

    /// The pages at the end a bulk extension added and nothing used yet (all zeroes).
    pub fn trailing_fresh(&self) -> u32 {
        self.pages.iter().rev().take_while(|p| p.new && p.lps.is_empty()).count() as u32
    }

    pub fn vm_blocks(&self) -> u32 {
        self.vm_blocks
    }

    /// About the bytes the model holds (pages and their line pointers, the rows, the free
    /// space map's pages, the bookkeeping maps), for memory accounting.
    pub fn bytes(&self) -> usize {
        let lps: usize = self.pages.iter().map(|p| p.lps.bytes()).sum();
        self.pages.capacity() * size_of::<Page>()
            + lps
            + self.keys.bytes()
            + self.left.capacity() * size_of::<u32>()
            + self.fsm.pages.len() * (size_of::<FsmPage>() + 16)
            + (self.deleted.len() + self.far_prev.len()) * 24
            + self.pending.values().map(|l| l.capacity() * 20 + 16).sum::<usize>()
    }

    pub fn versions(&self) -> usize {
        self.versions
    }

    /// A count that moves with every version written and every row deleted or rekeyed:
    /// what a pass over the rows saw is still the model's while it holds.
    pub fn writes(&self) -> u64 {
        self.writes
    }

    pub fn all_visible_pages(&self) -> u32 {
        self.visible_pages.n
    }

    /// On an all-visible heap, a HOT successor has a redirect at its
    /// chain root. Require every line pointer to be a normal tuple so
    /// physical order is also bitmap order. Count slots, not tuples.
    pub(crate) fn bitmap_in_heap_order(&self) -> bool {
        self.all_visible_pages() == self.nblocks()
            && self.pages.iter().map(|p| p.lps.len()).sum::<usize>() == self.versions
    }

    /// Can an index lookup reach only all-visible pages? A bulk extension
    /// can leave an empty tail without visibility bits, even after VACUUM.
    /// Account for every missing bit in that tail. A set bit there could
    /// otherwise mask a non-visible page earlier in the heap.
    pub(crate) fn lookup_pages_visible(&self) -> bool {
        self.pages[self.all_visible_pages() as usize..].iter().all(|p| !p.all_visible && p.lps.is_empty())
    }

    /// A bitmap visits HOT successors at their roots. When all occupied
    /// pages are visible, each such chain has a redirect. Require only
    /// normal line pointers and account for every missing visibility bit
    /// in an empty tail left by bulk extension.
    pub(crate) fn bitmap_groups_in_heap_order(&self) -> bool {
        self.lookup_pages_visible()
            && self.pages.iter().map(|p| p.lps.len()).sum::<usize>() == self.versions
    }

    /// The pages' prune hints, and whether the TIDs stored with rows are the model's (a
    /// reader can then name a row's page by its stored TID).
    pub fn prune_hints(&self) -> (std::sync::Arc<PruneHints>, bool) {
        (self.hints.0.clone(), !self.unstamped)
    }

    /// Publish page `blk`'s prune hint (`PruneHints`), growing the hints to cover it.
    fn publish_page(&mut self, blk: u32) {
        use std::sync::atomic::{AtomicU64, Ordering::Release};
        let Some(p) = self.pages.get(blk as usize) else { return };
        let h = hint(p.prune_xid, p.full, p.heap_free());
        if blk as usize >= self.hints.0.slots.len() {
            let n = (blk as usize + 1).max(self.pages.len()).next_power_of_two().max(64);
            let old = &self.hints.0.slots;
            let slots: Box<[AtomicU64]> = (0..n)
                .map(|i| AtomicU64::new(old.get(i).map_or(0, |x| x.load(std::sync::atomic::Ordering::Relaxed))))
                .collect();
            // (The old ones are retired as they go.)
            self.hints = HintsHandle(std::sync::Arc::new(PruneHints { slots, retired: Default::default(), visible_at: Default::default() }));
        }
        self.hints.0.slots[blk as usize].store(h, Release);
    }

    /// Every page's prune hint published again (after a pass over the pages).
    fn publish_pages(&mut self) {
        for b in 0..self.pages.len() as u32 {
            self.publish_page(b);
        }
    }

    /// A watch on every page being all-visible, when they are now (published for readers
    /// without the lock as well: `publish_visibility`).
    pub fn visibility_watch(&self) -> Option<VisWatch> {
        self.publish_visibility();
        (self.visible_pages.n >= self.nblocks()).then(|| VisWatch {
            seen: self.visible_pages.changes.load(std::sync::atomic::Ordering::Acquire),
            changes: self.visible_pages.changes.clone(),
            model: self.sizes.watch(),
        })
    }

    /// Publish whether every page is all-visible now, for `ReadSide::watch` (under the
    /// shard's lock, read or write: only writers move the count, and readers publish the
    /// same). Nothing depends on it being published: a reader that finds nothing published
    /// takes the paths that look at the pages.
    pub fn publish_visibility(&self) {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let at = match self.visible_pages.n >= self.nblocks() {
            true => self.visible_pages.changes.load(Acquire) + 1,
            false => 0,
        };
        if self.hints.0.visible_at.load(Acquire) != at {
            self.hints.0.visible_at.store(at, Release);
        }
    }

    /// What readers keep of the heap to read its hints and visibility without the lock.
    pub fn read_side(&self) -> ReadSide {
        self.publish_visibility();
        ReadSide {
            hints: self.hints.0.clone(),
            stamped: !self.unstamped,
            changes: self.visible_pages.changes.clone(),
            model: self.sizes.watch(),
        }
    }

    /// The visibility map as a database opened afresh finds it: its first `n` pages
    /// all-visible (the catalog's relallvisible; the map isn't kept with the model).
    pub fn seed_all_visible(&mut self, n: u32) {
        for p in self.pages.iter_mut().take(n as usize) {
            p.set_all_visible(true, &mut self.visible_pages);
        }
        self.publish_visibility();
    }

    /// Whether the visibility map marks page `blk` all-visible.
    pub fn page_all_visible(&self, blk: u32) -> bool {
        self.pages.get(blk as usize).is_some_and(|p| p.all_visible)
    }

    /// Whether the visibility map marks page `blk` all-frozen: all-visible with every
    /// tuple frozen (its inserter older than any transaction: COPY FREEZE's, frozen ones').
    pub fn page_all_frozen(&self, blk: u32) -> bool {
        self.pages.get(blk as usize).is_some_and(|p| {
            p.all_visible
                && p.lps.iter().all(|l| match l {
                    // (A locker's xmax too: heap_lock_tuple clears the page's all-frozen bit.)
                    Lp::Normal(t) => t.xmin < crate::txn::xids::FIRST_NORMAL_XID && t.xmin != lps::SETTLED_XMIN && t.xmax == 0,
                    _ => true,
                })
        })
    }

    /// pg_truncate_visibility_map: the map's file goes; no page is marked any more.
    pub fn truncate_vm(&mut self) {
        for p in &mut self.pages {
            p.set_all_visible(false, &mut self.visible_pages);
        }
        self.vm_blocks = 0;
        self.note_size();
    }

    /// pgstat_heap's counts over every page: (live tuples, their bytes, dead tuples, their
    /// bytes, free bytes). A tuple is live as SnapshotDirty sees it (its insert committed or
    /// in progress, its delete not committed), dead otherwise; free space is
    /// PageGetExactFreeSpace's.
    pub fn tuple_stats(&self, v: &Vis) -> (u64, u64, u64, u64, u64) {
        let mut s = (0, 0, 0, 0, 0);
        for p in &self.pages {
            for l in p.lps.iter() {
                if let Lp::Normal(t) = l {
                    match t.status(v) {
                        Htsv::Live | Htsv::InsertInProgress | Htsv::DeleteInProgress => {
                            s.0 += 1;
                            s.1 += t.len as u64;
                        }
                        Htsv::Dead | Htsv::RecentlyDead => {
                            s.2 += 1;
                            s.3 += t.len as u64;
                        }
                    }
                }
            }
            if !p.new {
                let lower = PAGE_HEADER + ITEM_ID * p.lps.len();
                // (More than a page's worth: as `free_space`.)
                s.4 += BLCKSZ.saturating_sub(p.used).saturating_sub(lower) as u64;
            }
        }
        s
    }

    /// Line pointers a prune left dead (LP_DEAD, their index entries not yet removed): ANALYZE
    /// counts each as a dead row (heapam_scan_analyze_next_tuple).
    pub fn dead_items(&self) -> u64 {
        self.pages.iter().map(|p| p.lps.iter().filter(|l| matches!(l, Lp::Dead)).count() as u64).sum()
    }

    /// The tuples a rewrite (heapam_relation_copy_for_cluster) leaves behind and those it
    /// must keep though dead: (HEAPTUPLE_DEAD, HEAPTUPLE_RECENTLY_DEAD).
    pub fn dead_counts(&self, v: &Vis) -> (u64, u64) {
        let mut n = (0, 0);
        for p in &self.pages {
            for l in p.lps.iter() {
                if let Lp::Normal(t) = l {
                    match t.status(v) {
                        Htsv::Dead => n.0 += 1,
                        Htsv::RecentlyDead => n.1 += 1,
                        _ => {}
                    }
                }
            }
        }
        n
    }

    /// Whether an index built now finds a broken HOT chain (heapam_index_build_range_scan's
    /// ii_BrokenHotChain): a HOT-updated version that is recently dead, or whose update is
    /// the building transaction's own (`own`; an insert of its own too, which
    /// HeapTupleSatisfiesVacuum calls DELETE_IN_PROGRESS then). The build indexes only the
    /// chain's live end, which a snapshot that sees the older version can't reach
    /// (pg_index.indcheckxmin).
    pub fn broken_hot_chain(&self, v: &Vis, own: &dyn Fn(u64) -> bool) -> bool {
        self.pages.iter().any(|p| {
            p.lps.iter().any(|l| match l {
                Lp::Normal(t) if t.hot_updated() => match t.status(v) {
                    Htsv::RecentlyDead => true,
                    Htsv::DeleteInProgress | Htsv::InsertInProgress => {
                        let x = t.update_xid(v);
                        x != 0 && own(x)
                    }
                    _ => false,
                },
                _ => false,
            })
        })
    }

    /// A relcache invalidation every session has taken (a commit's): the cached insertion
    /// targets are forgotten.
    pub fn invalidate(&mut self) {
        self.targets.clear();
    }

    /// The running session's insertion target forgotten: its own relcache entry was rebuilt
    /// (its DDL's command end, its transaction's end).
    pub fn forget_target(&mut self) {
        self.targets.remove(&session_key());
    }

    /// The running session's insertion target.
    fn target(&self) -> Option<u32> {
        self.targets.get(&session_key()).copied()
    }

    fn set_target(&mut self, b: u32) {
        self.targets.insert(session_key(), b);
    }

    /// `save_free` of the fillfactor its pages were laid out with (`append`).
    fn layout_save(&self) -> usize {
        save_free(self.fillfactor)
    }

    /// The current version of the row stored under `key` (one whose insert aborted
    /// leads back to the version it replaced).
    /// The version `locate` finds, and the one it replaced (an update's old version).
    pub fn locate_with_prev(&self, key: &[u8], v: &Vis) -> Option<(Tid, Option<Tid>)> {
        let tid = self.locate(key, v)?;
        let prev = self.prev_of(tid);
        Some((tid, prev))
    }

    /// The version of the row a reader sees: past versions still being written by other
    /// transactions (`mine`: the reader's own transaction ids) to the one they replace.
    pub fn locate_for(&self, key: &[u8], v: &Vis, mine: &dyn Fn(u64) -> bool) -> Option<Tid> {
        let mut tid = self.keys.get(key)?;
        loop {
            let t = self.pages.get(tid.0 as usize)?.tup(tid.1)?;
            match v.state(t.xmin) {
                Xs::Aborted => {}
                Xs::Running if !mine(t.xmin) => {}
                _ => return Some(tid),
            }
            match self.prev_of(tid) {
                Some(p) => tid = p,
                // (A row another transaction is inserting: where it is.)
                None => return Some(tid),
            }
        }
    }

    /// The version the one at `tid` replaced, if known (`Tup::prev_off`).
    fn prev_of(&self, tid: Tid) -> Option<Tid> {
        match self.tuple(tid)?.prev_off {
            0 => None,
            FAR_PREV => self.far_prev.get(&tid).copied(),
            off => Some((tid.0, off)),
        }
    }

    /// The version at `tid` replaced the one at `prev`.
    fn set_prev(&mut self, tid: Tid, prev: Option<Tid>) {
        let off = match prev {
            None => 0,
            Some(p) if p.0 == tid.0 => p.1,
            Some(p) => {
                self.far_prev.insert(tid, p);
                FAR_PREV
            }
        };
        if let Some(p) = self.pages.get_mut(tid.0 as usize) {
            p.update_tup(tid.1, |t| t.prev_off = off);
        }
    }

    /// The row under `key` has its current version at `tid` (`KeyMap::insert`), and that
    /// version is the row's.
    fn keyed(&mut self, key: &[u8], tid: Tid) -> u32 {
        let row = self.keys.insert(key, tid);
        if let Some(p) = self.pages.get_mut(tid.0 as usize) {
            p.lps.set_row((tid.1 as usize).wrapping_sub(1), row);
        }
        row
    }

    /// The key of the row whose version is at `tid` (any version: an older one's row is the
    /// key it had then).
    pub fn key_at(&self, tid: Tid) -> Option<&[u8]> {
        self.keys.key(self.tuple(tid)?.row)
    }

    pub fn locate(&self, key: &[u8], v: &Vis) -> Option<Tid> {
        self.locate_row(key, v).map(|(_, tid)| tid)
    }

    /// `locate` as a snapshot sees the row: its newest version whose inserter the snapshot
    /// sees (`sees`), the one an index entry the snapshot's scan returns points into (an
    /// index-only scan reads that page's visibility bit, `sizing::Fetcher::index_only`).
    pub fn locate_seen(&self, key: &[u8], v: &Vis, sees: &dyn Fn(u64) -> bool) -> Option<Tid> {
        let row = self.keys.find(key)?;
        let mut tid = self.keys.tid(row);
        loop {
            let t = self.pages.get(tid.0 as usize)?.tup(tid.1)?;
            if v.state(t.xmin) != Xs::Aborted && sees(t.xmin) {
                return Some(tid);
            }
            tid = self.prev_of(tid)?;
        }
    }

    /// `locate`, and the row under `key`.
    fn locate_row(&self, key: &[u8], v: &Vis) -> Option<(u32, Tid)> {
        let row = self.keys.find(key)?;
        let mut tid = self.keys.tid(row);
        loop {
            let t = self.pages.get(tid.0 as usize)?.tup(tid.1)?;
            if v.state(t.xmin) != Xs::Aborted {
                return Some((row, tid));
            }
            tid = self.prev_of(tid)?;
        }
    }

    /// The root of the HOT chain `tid` is in: the line pointer the indexes point to (a
    /// bitmap heap scan reads the TIDs they give, in that order). Back through each heap-only
    /// version's previous one on its page while that one's HOT link names it (as
    /// heap_hot_search_buffer checks the chain it follows forward), to a version that isn't
    /// heap-only or to the redirect pruning left at the root.
    pub fn hot_root(&self, tid: Tid) -> Tid {
        let mut cur = tid;
        let Some(mut t) = self.tuple(cur) else { return cur };
        for _ in 0..MAX_HEAP_TUPLES {
            if !t.heap_only {
                return cur;
            }
            let p = match t.prev_off {
                0 | FAR_PREV => return cur,
                off => (cur.0, off),
            };
            if p == cur {
                return cur;
            }
            match self.tuple(p) {
                // (The redirect pruning left at the chain's root, or a line pointer freed.)
                None => return p,
                // (A slot freed and taken by another version since: not this chain's.)
                Some(pt) if !pt.hot_updated() || pt.next != cur.1 => return cur,
                Some(pt) => (cur, t) = (p, pt),
            }
        }
        cur
    }

    /// The rows a scan of the stored data finds (inserted by a committed transaction, not
    /// deleted by one): (TID, key, tuple length), in TID order.
    pub fn committed_rows(&self, v: &Vis) -> Vec<(Tid, &[u8], u32)> {
        let mut out = self.committed_unsorted(v);
        out.sort_unstable_by_key(|x| x.0);
        out
    }

    /// As above in the key map's iteration order. A packed directory
    /// needs key order only, and often already has it.
    pub(crate) fn committed_unsorted(&self, v: &Vis) -> Vec<(Tid, &[u8], u32)> {
        let mut out = Vec::with_capacity(self.keys.len());
        for (k, _, latest) in self.keys.iter() {
            // (`locate` from the latest version: past versions aborted to the one they replaced.)
            let mut tid = Some(latest);
            while let Some(at) = tid
                && let Some(t) = self.tuple(at)
                && v.state(t.xmin) == Xs::Aborted
            {
                tid = self.prev_of(at);
            }
            if let Some(tid) = tid
                && let Some(t) = self.tuple(tid)
                && matches!(t.status(v), Htsv::Live | Htsv::DeleteInProgress)
            {
                out.push((tid, k, t.len as u32));
            }
        }
        out
    }

    /// What `inserted_in_heap_order` reads of the heap, as numbers: while they hold, it gives
    /// the same keys in the same order (a version written, a row deleted or rekeyed moves
    /// `writes`; a version removed, `versions`; pages cut off, their count).
    fn displaced_sig(&self) -> [u64; 6] {
        let k = &self.keys;
        [self.writes, self.versions as u64, k.len() as u64, k.rows() as u64, self.pending.len() as u64, self.pages.len() as u64]
    }

    /// The displaced rows kept by `keep_displaced` for the heap as it is now (None: none
    /// kept; None inside: the model can't name them, or they are more than `most`).
    pub fn displaced_kept(&self, most: usize) -> Option<Option<std::sync::Arc<Displaced>>> {
        let sig = self.displaced_sig();
        match self.displaced.lock().as_ref().filter(|(s, _)| *s == sig)? {
            (_, Ok(d)) => Some(d.clone().filter(|d| d.len() <= most)),
            (_, Err(over)) => (most <= *over).then_some(None),
        }
    }

    /// `displaced_kept`'s answer from now on, while the heap stays as it is.
    pub fn keep_displaced(&self, d: Option<std::sync::Arc<Displaced>>) {
        *self.displaced.lock() = Some((self.displaced_sig(), Ok(d)));
    }

    /// The same of more than `over` displaced rows, not listed.
    pub fn keep_displaced_over(&self, over: usize) {
        *self.displaced.lock() = Some((self.displaced_sig(), Err(over)));
    }

    /// Every row's key in heap (TID) order, when each row has one version: nothing updated,
    /// deleted or pending, only inserted. None otherwise.
    pub fn inserted_in_heap_order(&self) -> Option<Vec<&[u8]>> {
        self.inserted_by(|r| self.keys.key(r))
    }

    /// As above, using row numbers if they have the same ordering.
    pub(crate) fn inserted_for_scan(&self) -> Option<Inserted<'_>> {
        let k = &self.keys;
        if k.all_ascending() {
            let rows = self.inserted_by(|r| ((r as usize) < k.rows()).then_some(r))?;
            Some(Inserted::Ascending(rows, k))
        } else {
            self.inserted_in_heap_order().map(Inserted::Other)
        }
    }

    fn inserted_by<K>(&self, key: impl Fn(u32) -> Option<K>) -> Option<Vec<K>> {
        let k = &self.keys;
        if !self.pending.is_empty() || k.rows() != k.len() || self.versions != k.len() {
            return None;
        }
        let mut out = Vec::with_capacity(k.len());
        for p in &self.pages {
            for off in 1..=p.lps.len() as u16 {
                if let Some(t) = p.tup(off) {
                    out.push(key(t.row)?);
                }
            }
        }
        (out.len() == k.len()).then_some(out)
    }

    pub fn tid_of(&self, key: &[u8]) -> Option<Tid> {
        self.keys.get(key)
    }

    /// The versions an index build takes, with their rows' keys, in heap (TID) order
    /// (heapam_index_build_range_scan: every normal tuple but a DEAD one, inserted by an
    /// aborted transaction or deleted by one no snapshot can still see; a RECENTLY_DEAD or
    /// DELETE_IN_PROGRESS one too, the building transaction's own deletions among them).
    pub fn build_scan(&self, v: &Vis) -> Vec<(Tid, &[u8])> {
        let mut out = Vec::new();
        for (blk, p) in self.pages.iter().enumerate() {
            for off in 1..=p.lps.len() as u16 {
                if let Some(t) = p.tup(off).filter(|t| t.status(v) != Htsv::Dead)
                    && let Some(k) = self.keys.key(t.row)
                {
                    out.push(((blk as u32, off), k));
                }
            }
        }
        out
    }

    /// The rows whose versions are at `tids` (each version's row: `key_at`): (TID, key), in
    /// the order given; a TID of no normal tuple, or of one with no row, has none.
    pub fn keys_at(&self, tids: &[Tid]) -> Vec<(Tid, Vec<u8>)> {
        tids.iter().filter_map(|&t| Some((t, self.keys.copy_key(self.tuple(t)?.row)?))).collect()
    }

    /// The tuple at `tid`, if it is a normal one.
    pub fn tuple(&self, tid: Tid) -> Option<Tup> {
        self.pages.get(tid.0 as usize)?.tup(tid.1)
    }

    /// Whether the tuple at `tid` is a version that replaced another (an UPDATE's new one),
    /// written by command `cid` of transaction `xid`: a scan of that command meets its entry
    /// only after it went into a leaf page the scan had read (an unchanged key's, next to the
    /// old version's), where PostgreSQL's scan, reading a leaf page at once, never sees it.
    pub fn own_new_version(&self, tid: Tid, xid: u64, cid: u32) -> bool {
        self.tuple(tid).is_some_and(|t| t.prev_off != 0 && t.xmin == xid && t.cid == cid)
    }

    fn vm_pin(&mut self, blk: u32) {
        let need = blk / VM_HEAPBLOCKS as u32 + 1;
        self.vm_blocks = self.vm_blocks.max(need);
        self.note_size();
    }

    /// Read a page for writing: a never-initialized one is initialized.
    fn init_page(&mut self, blk: u32) {
        let p = &mut self.pages[blk as usize];
        if p.new {
            p.set_all_visible(false, &mut self.visible_pages);
            *p = Page::fresh();
        }
    }

    /// RelationAddBlocks.
    fn add_blocks(&mut self, bi: Option<&mut Bistate>, num_pages: usize, use_fsm: bool) -> u32 {
        let extend_by = if bi.is_none() && !use_fsm {
            1
        } else {
            let mut e = num_pages;
            if let Some(b) = &bi {
                e = e.max(b.extended);
            }
            e.min(MAX_EXTEND_BY)
        };
        let not_in_fsm = if num_pages > 1 && bi.is_none() {
            1
        } else {
            num_pages
        };
        let first = self.pages.len() as u32;
        self.pages.push(Page::fresh());
        for _ in 1..extend_by {
            self.pages.push(Page {
                new: true,
                ..Page::fresh()
            });
        }
        let last = first + extend_by as u32 - 1;
        if use_fsm {
            for i in not_in_fsm.max(1)..extend_by {
                self.fsm
                    .record(first + i as u32, BLCKSZ - PAGE_HEADER);
            }
            if not_in_fsm < extend_by {
                self.fsm.vacuum_range(first + not_in_fsm as u32, last + 1);
            }
        }
        if let Some(b) = bi {
            if extend_by > 1 {
                b.next_free = Some(first + 1);
                b.last_free = last;
            } else {
                b.next_free = None;
            }
            b.current = Some(first);
            b.extended += extend_by;
        }
        first
    }

    /// The free space RelationGetBufferForTuple wants on a page for a tuple of `len` bytes
    /// (`save`: `save_free`).
    fn target_free(len: usize, save: usize) -> usize {
        let len = maxalign(len);
        let nearly_empty = MAX_HEAP_TUPLE_SIZE - (MAX_HEAP_TUPLES / 8 * ITEM_ID);
        if len + save > nearly_empty { len.max(nearly_empty) } else { len + save }
    }

    /// RelationGetBufferForTuple: the page a tuple of `len` bytes goes on.
    #[allow(clippy::too_many_arguments)]
    fn get_buffer(
        &mut self,
        len: usize,
        other: Option<u32>,
        use_fsm: bool,
        mut bi: Option<&mut Bistate>,
        num_pages: usize,
        save: usize,
    ) -> u32 {
        let num_pages = num_pages.max(1);
        let target_free = Self::target_free(len, save);
        let _ = other;
        let mut target = match bi.as_deref() {
            Some(b) if b.current.is_some() => b.current,
            _ => self.target(),
        };
        if target.is_none() && use_fsm {
            target = self.fsm.search(needed_cat(target_free));
            target = target.filter(|&b| (b as usize) < self.pages.len());
        }
        if target.is_none() && !self.pages.is_empty() {
            target = Some(self.pages.len() as u32 - 1);
        }
        while let Some(b) = target {
            if b as usize >= self.pages.len() {
                break;
            }
            self.init_page(b);
            if let Some(bs) = bi.as_deref_mut() {
                bs.current = Some(b);
            }
            let free = self.pages[b as usize].heap_free();
            if target_free <= free {
                self.set_target(b);
                self.note_size();
                return b;
            }
            if let Some(bs) = bi.as_deref_mut().filter(|bs| bs.next_free.is_some()) {
                if use_fsm {
                    self.fsm.record(b, free);
                }
                let nf = bs.next_free.unwrap();
                target = Some(nf);
                if nf >= bs.last_free {
                    bs.next_free = None;
                } else {
                    bs.next_free = Some(nf + 1);
                }
            } else if !use_fsm {
                break;
            } else {
                // RecordAndGetPageWithFreeSpace.
                let (a, slot) = fsm_location(b);
                let found = self
                    .fsm
                    .set_and_search(a, slot, avail_cat(free), needed_cat(target_free))
                    .map(|s| a.page * FSM_SLOTS as u32 + s as u32)
                    .filter(|&n| (n as usize) < self.pages.len());
                target = match found {
                    Some(n) => Some(n),
                    None => self
                        .fsm
                        .search(needed_cat(target_free))
                        .filter(|&n| (n as usize) < self.pages.len()),
                };
            }
        }
        let b = self.add_blocks(bi, num_pages, use_fsm);
        self.set_target(b);
        self.note_size();
        b
    }

    /// Place a new tuple version on page `blk`.
    fn put(&mut self, blk: u32, t: Tup, frozen: bool) -> Tid {
        let tid = self.put_quiet(blk, t, frozen);
        self.visible_pages.changed();
        self.publish_page(blk);
        if frozen {
            self.publish_visibility();
        }
        tid
    }

    /// `put`, its page's prune hint and the visibility watches left for the caller to
    /// publish (once for a multi-insert's run of tuples on the page).
    fn put_quiet(&mut self, blk: u32, t: Tup, frozen: bool) -> Tid {
        let p = &mut self.pages[blk as usize];
        if frozen && p.lps.is_empty() {
            p.set_all_visible(true, &mut self.visible_pages);
        } else if p.all_visible && !frozen {
            p.set_all_visible(false, &mut self.visible_pages);
        }
        let off = p.add(t);
        if p.settle_at != u64::MAX && !p.queued {
            p.queued = true;
            self.left.push_back(blk);
        }
        if frozen {
            self.vm_pin(blk);
        }
        self.versions += 1;
        self.writes += 1;
        (blk, off)
    }

    fn new_tup(len: usize, xmin: u64) -> Tup {
        Tup {
            len: len.min(u16::MAX as usize) as u16,
            xmin,
            xmax: 0,
            heap_only: false,
            flags: 0,
            next: 0,
            row: super::keymap::NO_ROW,
            prev_off: 0,
            cid: 0,
        }
    }

    /// heap_insert, by command `cid`.
    pub fn insert(&mut self, key: &[u8], len: usize, xmin: u64, cid: u32, mode: &mut InsertMode) -> Tid {
        let blk = self.get_buffer(len, None, mode.use_fsm, mode.bistate.as_mut(), 1, save_free(mode.fillfactor));
        let xmin = if mode.frozen { 0 } else { xmin };
        let tid = self.put(blk, Tup { cid, ..Self::new_tup(len, xmin) }, mode.frozen);
        self.placed(key, tid);
        self.keyed(key, tid);
        tid
    }

    /// `insert` of `rows` (keys and tuple lengths) one after another, as an INSERT … SELECT
    /// inserts them, each followed by `settle_left(v)` and handed to `placed`, until the heap
    /// holds more than `max` versions (true: that row went in, the rest didn't). The same
    /// pages, TIDs and keys as `insert` gives: a row that fits on the page the row before went
    /// on (`get_buffer`'s target, which takes it) goes there without the lookups, and the
    /// page's prune hint is published once its run of rows is in (or before `settle_left`
    /// would settle a page), as nothing reads it under the lock meanwhile.
    pub fn insert_run(&mut self, rows: &[(&[u8], usize)], xmin: u64, cid: u32, mode: &mut InsertMode, v: &Vis, max: usize, mut placed: impl FnMut(Tid)) -> bool {
        if mode.frozen {
            for &(key, len) in rows {
                placed(self.insert(key, len, xmin, cid, mode));
                self.settle_left(v);
                if self.versions > max {
                    return true;
                }
            }
            return false;
        }
        let save = save_free(mode.fillfactor);
        // (The page the row before went on, and whether its hint waits to be published.)
        let mut cur: Option<(u32, bool)> = None;
        let mut big = false;
        for &(key, len) in rows {
            let blk = match cur {
                Some((b, _)) if Self::target_free(len, save) <= self.pages[b as usize].heap_free() => {
                    self.note_size();
                    b
                }
                _ => {
                    if let Some((b, true)) = cur.take() {
                        self.visible_pages.changed();
                        self.publish_page(b);
                    }
                    self.get_buffer(len, None, mode.use_fsm, mode.bistate.as_mut(), 1, save)
                }
            };
            let tid = self.put_quiet(blk, Tup { cid, ..Self::new_tup(len, xmin) }, false);
            cur = Some((blk, true));
            self.placed(key, tid);
            self.keyed(key, tid);
            placed(tid);
            if self.settle_due(v) {
                self.visible_pages.changed();
                self.publish_page(blk);
                cur = Some((blk, false));
            }
            self.settle_left(v);
            if self.versions > max {
                big = true;
                break;
            }
        }
        if let Some((b, true)) = cur {
            self.visible_pages.changed();
            self.publish_page(b);
        }
        big
    }

    /// heap_multi_insert (a COPY batch), by command `cid`: rows of these keys and tuple
    /// lengths.
    pub fn multi_insert(&mut self, rows: &[(&[u8], usize)], xmin: u64, cid: u32, mode: &mut InsertMode) -> Vec<Tid> {
        let lens: Vec<usize> = rows.iter().map(|r| r.1).collect();
        // (Room for the batch's keys at once: a load's map grows a batch at a time.)
        self.keys.reserve(rows.len(), rows.iter().map(|r| r.0.len()).sum());
        let out = self.multi_place_cid(&lens, xmin, cid, mode);
        for (&(k, _), &tid) in rows.iter().zip(&out) {
            self.placed(k, tid);
            self.keyed(k, tid);
        }
        out
    }

    /// `insert` of a row only its page needs (a model dropped next, whose pages are
    /// estimated from it: `sizing::past_model`): no key kept.
    pub fn insert_unkeyed(&mut self, len: usize, xmin: u64, mode: &mut InsertMode) -> Tid {
        let blk = self.get_buffer(len, None, mode.use_fsm, mode.bistate.as_mut(), 1, save_free(mode.fillfactor));
        let xmin = if mode.frozen { 0 } else { xmin };
        self.put(blk, Self::new_tup(len, xmin), mode.frozen)
    }

    /// `multi_insert` of rows of these lengths onto their pages, without their keys (as
    /// `insert_unkeyed`; the pages are the same).
    pub fn multi_place(&mut self, lens: &[usize], xmin: u64, mode: &mut InsertMode) -> Vec<Tid> {
        self.multi_place_cid(lens, xmin, 0, mode)
    }

    fn multi_place_cid(&mut self, lens: &[usize], xmin: u64, cid: u32, mode: &mut InsertMode) -> Vec<Tid> {
        let save = save_free(mode.fillfactor);
        let pages_needed = |from: usize| {
            let mut avail = BLCKSZ - PAGE_HEADER - save;
            let mut n = 1;
            for &len in &lens[from..] {
                let sz = ITEM_ID + maxalign(len);
                if avail < sz {
                    n += 1;
                    avail = BLCKSZ - PAGE_HEADER - save;
                }
                avail = avail.saturating_sub(sz);
            }
            n
        };
        let mut out = Vec::with_capacity(lens.len());
        let (mut done, mut npages, mut used) = (0, 0, 0);
        let mut empty_start = false;
        while done < lens.len() {
            if done == 0 || !empty_start {
                npages = pages_needed(done);
                used = 0;
            } else {
                used += 1;
            }
            let blk = self.get_buffer(
                lens[done],
                None,
                mode.use_fsm,
                mode.bistate.as_mut(),
                npages - used,
                save,
            );
            empty_start = self.pages[blk as usize].lps.is_empty();
            let mut n = 0;
            while done + n < lens.len() {
                let len = lens[done + n];
                if n > 0 && self.pages[blk as usize].heap_free() < maxalign(len) + save {
                    break;
                }
                // (HEAP_INSERT_FROZEN: the tuple is frozen as it goes in.)
                let x = if mode.frozen { 0 } else { xmin };
                out.push(self.put_quiet(blk, Tup { cid, ..Self::new_tup(len, x) }, mode.frozen));
                n += 1;
            }
            // (The page's tuples went in under its buffer lock: published once.)
            self.visible_pages.changed();
            self.publish_page(blk);
            if mode.frozen {
                self.publish_visibility();
            }
            done += n;
        }
        out
    }

    /// heap_delete.
    pub fn delete(&mut self, key: &[u8], xid: u64, v: &Vis) {
        self.delete_cid(key, xid, v, &mut |_, t| Replace::plain(t, xid, true));
    }

    /// `delete`, the version's command id and xmax set as `replace` says, in the same
    /// lookup.
    pub fn delete_cid(&mut self, key: &[u8], xid: u64, v: &Vis, replace: &mut dyn FnMut(Tid, &Tup) -> Replace) {
        self.writes += 1;
        let Some((b, off)) = self.locate(key, v) else {
            return;
        };
        let p = &mut self.pages[b as usize];
        let mut row = super::keymap::NO_ROW;
        p.update_tup(off, |t| {
            let r = replace((b, off), t);
            t.cid = r.cmax;
            t.set_xmax(r.xmax);
            t.set_hot_updated(false);
            row = t.row;
        });
        p.set_prunable(xid);
        p.set_all_visible(false, &mut self.visible_pages);
        if row != super::keymap::NO_ROW {
            self.deleted.insert((b, off), row);
        }
        self.publish_page(b);
    }

    /// Line pointers `freed` are unused now: a deleted row's key that still names one of
    /// them (its last version) goes, as nothing is left of the row. (Before, a later row
    /// given the line pointer was found under the deleted row's key too: a VACUUM FULL
    /// copied it twice.)
    fn forget_deleted(&mut self, freed: &[Tid]) {
        if self.deleted.is_empty() {
            return;
        }
        for tid in freed {
            if let Some(row) = self.deleted.remove(tid) {
                self.keys.remove_row_at(row, *tid);
            }
        }
        self.compact_rows();
    }

    /// heap_lock_tuple: the version of the row under `key` a locker sees (`locate_for`;
    /// `mine`: its transaction's ids), then while `lock` says to go on, the versions that
    /// replaced it, in order (heap_lock_updated_tuple), each given the xmax `lock` returns
    /// for it (None: unchanged). `lock` gets each version and its place in that order.
    pub fn lock_tuple(
        &mut self,
        key: &[u8],
        v: &Vis,
        mine: &dyn Fn(u64) -> bool,
        lock: &mut dyn FnMut(usize, Tid, &Tup) -> (Option<crate::txn::multixact::Xmax>, bool),
    ) {
        let Some(first) = self.locate_for(key, v, mine) else { return };
        let mut tid = first;
        let mut later: Vec<Tid> = Vec::new();
        for i in 0.. {
            let Some(t) = self.tuple(tid) else { return };
            let (set, go_on) = lock(i, tid, &t);
            if let Some(x) = set {
                let p = &mut self.pages[tid.0 as usize];
                p.update_tup(tid.1, |t| t.set_xmax(x));
            }
            if !go_on {
                return;
            }
            if i == 0 {
                // (The versions after it: from the row's newest back to it.)
                let mut at = self.keys.get(key);
                while let Some(a) = at
                    && a != first
                {
                    later.push(a);
                    at = self.prev_of(a);
                }
                if at.is_none() {
                    return;
                }
            }
            match later.pop() {
                Some(n) => tid = n,
                None => return,
            }
        }
    }

    /// The version at `tid` gets xmax `x` (one kept for it: `multixact::XMAX_PREFIX`).
    pub fn set_xmax_at(&mut self, tid: Tid, x: crate::txn::multixact::Xmax) {
        if let Some(p) = self.pages.get_mut(tid.0 as usize) {
            p.update_tup(tid.1, |t| t.set_xmax(x));
        }
    }

    /// heap_update: the new version goes on the old one's page if it fits (a HOT update
    /// when `hot` allows: no indexed column changed), else where an insert would go.
    /// Returns the new version's TID and whether it was HOT. (At the fillfactor the model was
    /// made with; a statement's update goes through `update_cid` with its own.)
    pub fn update(
        &mut self,
        old_key: &[u8],
        new_key: &[u8],
        len: usize,
        xid: u64,
        hot: bool,
        v: &Vis,
    ) -> (Tid, bool) {
        self.update_cid(old_key, new_key, len, (xid, 0), hot, v, self.fillfactor, &mut |_, t| Replace::plain(t, xid, false))
    }

    /// `update`, the new version's raw command id `cid`, and the old one's command id and
    /// xmax, and the new one's xmax, as `replace` gives them for the old version, in one
    /// lookup of the row.
    #[allow(clippy::too_many_arguments)]
    pub fn update_cid(
        &mut self,
        old_key: &[u8],
        new_key: &[u8],
        len: usize,
        (xid, cid): (u64, u32),
        hot: bool,
        v: &Vis,
        ff: usize,
        replace: &mut dyn FnMut(Tid, &Tup) -> Replace,
    ) -> (Tid, bool) {
        let Some((krow, (ob, ooff))) = self.locate_row(old_key, v) else {
            return (self.insert(new_key, len, xid, cid, &mut InsertMode::single().with_fillfactor(ff)), false);
        };
        // (No pruning here: heap_update leaves that to the scans that read the page.)
        let free = self.pages[ob as usize].heap_free();
        let (nb, same) = if maxalign(len) <= free {
            (ob, true)
        } else {
            let nb = self.get_buffer(len, Some(ob), true, None, 1, save_free(ff));
            (nb, nb == ob)
        };
        let hot = same && hot;
        let moved = old_key != new_key;
        let mut t = Self::new_tup(len, xid);
        t.heap_only = hot;
        t.cid = cid;
        // (The key stays: its row, found above, is the new version's.)
        if !moved {
            t.row = krow;
        }
        let (_, noff) = self.put(nb, t, false);
        self.set_prev((nb, noff), Some((ob, ooff)));
        let op = &mut self.pages[ob as usize];
        let mut old_row = super::keymap::NO_ROW;
        let mut carried = crate::txn::multixact::Xmax::NONE;
        op.update_tup(ooff, |o| {
            let r = replace((ob, ooff), o);
            carried = r.carried;
            o.cid = r.cmax;
            o.set_xmax(r.xmax);
            o.set_hot_updated(hot);
            o.next = if hot { noff } else { 0 };
            old_row = o.row;
        });
        if !same {
            op.full = true;
        }
        op.set_prunable(xid);
        op.set_all_visible(false, &mut self.visible_pages);
        self.publish_page(ob);
        // (Lockers of the old version still running lock the new one too.)
        if carried.raw != 0 {
            self.pages[nb as usize].update_tup(noff, |t| t.set_xmax(carried));
        }
        self.disordered = true;
        let row = if moved {
            self.keys.remove(old_key);
            self.keyed(new_key, (nb, noff))
        } else {
            self.keys.set_tid(krow, (nb, noff));
            krow
        };
        if xid >= crate::txn::xids::FIRST_NORMAL_XID {
            self.pending
                .entry(xid)
                .or_default()
                .push((row, (nb, noff), moved.then_some(old_row)));
        }
        ((nb, noff), hot)
    }

    /// Rows whose last update's transaction aborted point at the version it replaced
    /// again (see `pending`); those of transactions that ended otherwise are forgotten,
    /// with the links back to other pages their new versions kept (`far_prev`).
    fn settle(&mut self, v: &Vis) {
        if self.pending.is_empty() {
            return;
        }
        let ended: Vec<u64> = (self.pending.keys().copied())
            .filter(|x| v.state(*x) != Xs::Running)
            .collect();
        for x in ended {
            let list = self.pending.remove(&x).unwrap_or_default();
            if v.state(x) == Xs::Aborted {
                for &(row, tid, moved) in list.iter().rev() {
                    // (Rare: the keys are copied out of the map they go back into.)
                    let Some(key) = self.keys.copy_key(row) else { continue };
                    if self.keys.get(&key) != Some(tid) {
                        continue;
                    }
                    let back = self.locate(&key, v);
                    if let Some(old) = moved {
                        self.keys.remove(&key);
                        if let (Some(b), Some(k)) = (back, self.keys.copy_key(old)) {
                            self.keyed(&k, b);
                        }
                    } else if let Some(b) = back {
                        self.keyed(&key, b);
                    }
                }
            }
            if !self.far_prev.is_empty() {
                for (_, tid, _) in &list {
                    self.far_prev.remove(tid);
                }
            }
        }
    }

    /// heap_page_prune_opt: what a scan reading the page does. Returns the dead tuples it
    /// reclaimed, for pgstat_update_heap_dead_tuples: those pruned less the line pointers it
    /// left dead (VACUUM still counts and frees those).
    pub fn prune_opt(&mut self, blk: u32, v: &Vis, ff: usize) -> u64 {
        if self.prune_wanted(blk, v, ff) {
            return self.prune_page(blk, v, false);
        }
        if let Some(p) = self.pages.get_mut(blk as usize) {
            p.settle(v);
        }
        0
    }

    /// Settle a few of the pages new versions went on (`left`), the first queued first,
    /// once their versions are settled for everyone: pages nobody reads again (an
    /// insert-only table's) still take the small form. (Writers call it: a version or two
    /// written, a page or two settled.)
    /// Whether `settle_left(v)` would settle a page now.
    fn settle_due(&self, v: &Vis) -> bool {
        self.left.front().is_some_and(|&b| {
            self.pages.get(b as usize).is_none_or(|p| p.settle_at < v.horizon || p.settle_at == u64::MAX)
        })
    }

    pub fn settle_left(&mut self, v: &Vis) {
        for _ in 0..2 {
            let Some(&b) = self.left.front() else { return };
            let Some(p) = self.pages.get_mut(b as usize) else {
                self.left.pop_front();
                continue;
            };
            if p.settle_at >= v.horizon && p.settle_at != u64::MAX {
                return;
            }
            self.left.pop_front();
            p.settle(v);
            p.queued = p.settle_at != u64::MAX;
            if p.queued {
                self.left.push_back(b);
            }
        }
    }

    /// Whether `prune_opt` would prune page `blk` (heap_page_prune_opt's tests), for a reader
    /// of the table at fillfactor `ff`.
    pub fn prune_wanted(&self, blk: u32, v: &Vis, ff: usize) -> bool {
        let Some(p) = self.pages.get(blk as usize) else {
            return false;
        };
        if p.prune_xid == 0 || !v.removable(p.prune_xid) {
            return false;
        }
        // (ConditionalLockBufferForCleanup fails while another pin is held.)
        if self.pins.contains_key(&blk) {
            return false;
        }
        p.full || p.heap_free() < prune_minfree(ff)
    }

    /// A sequential scan reads (and may prune) every page (`prune_opt`'s count, summed).
    pub fn prune_all(&mut self, v: &Vis, ff: usize) -> u64 {
        (0..self.pages.len() as u32).map(|b| self.prune_opt(b, v, ff)).sum()
    }

    /// heap_page_prune_and_freeze: dead versions lose their storage; a dead HOT chain's
    /// root becomes a dead (or with `unused_now`, unused) line pointer or redirects to
    /// the chain's first live member. Returns (normal-or-redirect items kept, dead line
    /// pointers left, live tuples, all visible).
    fn prune(&mut self, blk: u32, v: &Vis, unused_now: bool) -> (bool, Vec<u16>, usize, bool) {
        self.prune_page(blk, v, unused_now);
        // What VACUUM needs to know about the page now.
        let p = &self.pages[blk as usize];
        let mut hastup = false;
        let mut dead = Vec::new();
        let mut live = 0;
        let mut all_visible = true;
        for (i, lp) in p.lps.iter().enumerate() {
            match lp {
                Lp::Unused => {}
                Lp::Dead => dead.push(i as u16 + 1),
                Lp::Redirect(_) => hastup = true,
                Lp::Normal(t) => {
                    hastup = true;
                    match t.status(v) {
                        Htsv::Live => {
                            live += 1;
                            all_visible &= visible_to_all(&t, v);
                        }
                        Htsv::DeleteInProgress => {
                            live += 1;
                            all_visible = false;
                        }
                        _ => all_visible = false,
                    }
                }
            }
        }
        let all_visible = all_visible && dead.is_empty();
        (hastup, dead, live, all_visible)
    }

    /// heap_page_prune_and_freeze's pruning of page `blk` (`prune` with what VACUUM reads of
    /// the page after it; heap_page_prune_opt needs only this). The per-page vectors are a
    /// thread's, reused. Returns ndeleted less nnewlpdead (`prune_opt`).
    fn prune_page(&mut self, blk: u32, v: &Vis, unused_now: bool) -> u64 {
        thread_local! {
            static SCRATCH: std::cell::RefCell<PruneScratch> = Default::default();
        }
        SCRATCH.with(|sc| match sc.try_borrow_mut() {
            Ok(mut sc) => self.prune_with(blk, v, unused_now, &mut sc),
            Err(_) => self.prune_with(blk, v, unused_now, &mut PruneScratch::default()),
        })
    }

    fn prune_with(&mut self, blk: u32, v: &Vis, unused_now: bool, sc: &mut PruneScratch) -> u64 {
        self.settle(v);
        let PruneScratch { htsv, processed, changes, heaponly, chain, freed } = sc;
        // (Read in place, a version made only where pruning looks at it: most of a page's
        // are settled and live, and nothing changes of them.)
        let lps = &self.pages[blk as usize].lps;
        let n = lps.len();
        let lp = |off: usize| lps.get(off - 1).unwrap_or(Lp::Unused);
        // (Each version's verdict once, when first needed.)
        htsv.clear();
        htsv.resize(n + 1, None);
        let status = |htsv: &mut Vec<Option<Htsv>>, off: usize, t: &Tup| *htsv[off].get_or_insert_with(|| t.status(v));
        processed.clear();
        processed.resize(n + 1, false);
        changes.clear();
        heaponly.clear();
        freed.clear();
        let mut prune_xid = 0u64;
        let mut prunable = |x: u64| {
            if x != 0 && (prune_xid == 0 || x < prune_xid) {
                prune_xid = x;
            }
        };
        let dead_or_unused = if unused_now { Lp::Unused } else { Lp::Dead };
        // The chain from each root in turn; then the heap-only versions no chain took.
        for (i, shape) in lps.shapes().enumerate() {
            let root = i + 1;
            let is_redirect = match shape {
                lps::Shape::Unused => continue,
                lps::Shape::Dead => {
                    if unused_now {
                        changes.push((root, Lp::Unused));
                    }
                    continue;
                }
                // (Settled versions are live, not updated: a chain of one, nothing changed.)
                lps::Shape::Settled { heap_only: true } => continue,
                lps::Shape::Settled { heap_only: false } => {
                    processed[root] = true;
                    continue;
                }
                lps::Shape::Version { heap_only: true } => {
                    heaponly.push(root);
                    continue;
                }
                lps::Shape::Version { heap_only: false } => false,
                lps::Shape::Redirect => true,
            };
            if processed[root] {
                continue;
            }
            chain.clear();
            let mut ndead = 0;
            let mut off = root;
            let mut prior_xmax = 0u64;
            loop {
                if off < 1 || off > n || processed[off] {
                    break;
                }
                match lp(off) {
                    Lp::Redirect(to) => {
                        if !chain.is_empty() {
                            break;
                        }
                        chain.push(off);
                        off = to as usize;
                        continue;
                    }
                    Lp::Normal(t) => {
                        if prior_xmax != 0 && t.xmin != prior_xmax && t.xmin != lps::SETTLED_XMIN {
                            break;
                        }
                        chain.push(off);
                        match status(htsv, off, &t) {
                            Htsv::Dead => ndead = chain.len(),
                            Htsv::RecentlyDead => {}
                            _ => break,
                        }
                        if !t.hot_updated() {
                            break;
                        }
                        off = t.next as usize;
                        prior_xmax = t.update_xid(v);
                    }
                    _ => break,
                }
            }
            for &c in chain.iter() {
                processed[c] = true;
            }
            if is_redirect && chain.len() < 2 {
                changes.push((root, dead_or_unused));
                continue;
            }
            let unchanged = |c: usize, prunable: &mut dyn FnMut(u64)| {
                if matches!(htsv[c], Some(Htsv::RecentlyDead | Htsv::DeleteInProgress))
                    && let Lp::Normal(t) = lp(c)
                {
                    prunable(t.update_xid(v));
                }
            };
            if ndead == 0 {
                for &c in chain.iter() {
                    unchanged(c, &mut prunable);
                }
            } else if ndead == chain.len() {
                changes.push((root, dead_or_unused));
                for &c in &chain[1..] {
                    changes.push((c, Lp::Unused));
                }
            } else {
                changes.push((root, Lp::Redirect(chain[ndead] as u16)));
                for &c in &chain[1..ndead] {
                    changes.push((c, Lp::Unused));
                }
                for &c in &chain[ndead..] {
                    unchanged(c, &mut prunable);
                }
            }
        }
        for &off in heaponly.iter() {
            if processed[off] {
                continue;
            }
            processed[off] = true;
            let Lp::Normal(t) = lp(off) else { continue };
            match status(htsv, off, &t) {
                Htsv::Dead => changes.push((off, Lp::Unused)),
                Htsv::RecentlyDead | Htsv::DeleteInProgress => prunable(t.update_xid(v)),
                _ => {}
            }
        }
        let p = &mut self.pages[blk as usize];
        if p.prune_xid != prune_xid || p.full {
            p.prune_xid = prune_xid;
            p.full = false;
        }
        // (heap_prune_record_*: ndeleted counts the tuples whose items change, nnewlpdead the
        // items set dead, tuples or redirects.)
        let (mut ndeleted, mut nnewlpdead) = (0u64, 0u64);
        if !changes.is_empty() {
            // (In line pointer order.)
            changes.sort_unstable_by_key(|c| c.0);
            for &(off, st) in changes.iter() {
                if let Some(Lp::Normal(t)) = p.lps.get(off - 1) {
                    p.used -= maxalign(t.len as usize);
                    self.versions -= 1;
                    ndeleted += 1;
                }
                nnewlpdead += matches!(st, Lp::Dead) as u64;
                if matches!(st, Lp::Unused) {
                    freed.push((blk, off as u16));
                }
                p.lps.set(off - 1, st);
            }
            // (A redirect's target leads back to the root, as `read_shape` restores it: the
            // versions between are freed, and their line pointers taken by later versions.)
            for &(off, st) in changes.iter() {
                if let Lp::Redirect(to) = st {
                    p.lps.update(to as usize - 1, |t| t.prev_off = off as u16);
                }
            }
            p.repair();
        }
        self.forget_deleted(freed);
        let p = &mut self.pages[blk as usize];
        p.settle(v);
        self.publish_page(blk);
        ndeleted.saturating_sub(nnewlpdead)
    }

    /// Lazy VACUUM: prune every page, then (when there were dead tuples and `nindexes`
    /// indexes to clean, unless that is bypassed) free the dead line pointers, record
    /// free space, mark pages all-visible and truncate empty trailing pages.
    pub fn vacuum(&mut self, v: &Vis, nindexes: usize, truncate: bool, skip: Skip, freeze: bool) -> VacuumResult {
        self.vacuum_with(v, nindexes, None, truncate, skip, freeze)
    }

    /// `vacuum` under INDEX_CLEANUP `cleanup`: None (auto) bypasses removing the dead line
    /// pointers' index entries when few pages have them, false always (the pointers stay
    /// dead), true never.
    pub fn vacuum_with(
        &mut self,
        v: &Vis,
        nindexes: usize,
        cleanup: Option<bool>,
        truncate: bool,
        skip: Skip,
        freeze: bool,
    ) -> VacuumResult {
        let mut keep = |x: crate::txn::multixact::Xmax| crate::txn::multixact::Frozen { xmax: x, required: false };
        self.vacuum_frz(v, nindexes, cleanup, truncate, skip, freeze, &mut keep)
    }

    /// `vacuum_with`, freezing xmaxes as `frz` says (heap_prepare_freeze_tuple's xmax half): a
    /// read page is frozen when VACUUM FREEZE asks or one of its versions' xmax makes it
    /// mandatory, each xmax then becoming what `frz` gave for it.
    #[allow(clippy::too_many_arguments)]
    pub fn vacuum_frz(
        &mut self,
        v: &Vis,
        nindexes: usize,
        cleanup: Option<bool>,
        truncate: bool,
        skip: Skip,
        freeze: bool,
        frz: &mut dyn FnMut(crate::txn::multixact::Xmax) -> crate::txn::multixact::Frozen,
    ) -> VacuumResult {
        self.settle(v);
        let rel_pages = self.pages.len() as u32;
        let mut res = VacuumResult { rel_pages, ..Default::default() };
        // Which pages it reads: runs of skippable pages long enough are skipped; the last
        // page is always read (find_next_unskippable_block).
        let skippable = |h: &Heap, b: u32| match skip {
            Skip::None => false,
            Skip::AllVisible => h.page_all_visible(b),
            Skip::AllFrozen => h.page_all_frozen(b),
        };
        let mut scan = vec![true; rel_pages as usize];
        let mut b = 0;
        while b < rel_pages {
            let mut next = b;
            while next + 1 < rel_pages && skippable(self, next) {
                next += 1;
            }
            if next - b >= SKIP_PAGES_THRESHOLD {
                scan[b as usize..next as usize].fill(false);
            }
            b = next + 1;
        }
        if rel_pages > 0 {
            self.vm_pin(rel_pages - 1);
        }
        res.skipped_all_visible = (0..rel_pages).any(|b| !scan[b as usize] && !self.page_all_frozen(b));
        // (Each page's map bits before it is read: all-visible, all-frozen.)
        let before: Vec<(bool, bool)> =
            (0..rel_pages).map(|b| (self.page_all_visible(b), self.page_all_frozen(b))).collect();
        let mut nonempty = 0u32;
        let mut lpdead_pages = 0u32;
        let mut dead_by_page: Vec<(u32, Vec<u16>)> = Vec::new();
        for b in 0..rel_pages {
            if !scan[b as usize] {
                continue;
            }
            res.scanned += 1;
            let p = &self.pages[b as usize];
            let normal = p.lps.normal();
            if p.new {
                if self.fsm.recorded(b) == 0 {
                    self.fsm.record(b, BLCKSZ - PAGE_HEADER);
                }
                continue;
            }
            if p.lps.is_empty() {
                let p = &mut self.pages[b as usize];
                p.set_all_visible(true, &mut self.visible_pages);
                let free = p.heap_free();
                self.fsm.record(b, free);
                continue;
            }
            let (hastup, dead, live, all_visible) = self.prune(b, v, nindexes == 0);
            res.tuples_deleted += normal.saturating_sub(self.pages[b as usize].lps.normal()) as u64;
            res.live += live as f64;
            // HEAPTUPLE_RECENTLY_DEAD: dead, but a transaction or snapshot may still see it.
            res.recently_dead += self.pages[b as usize]
                .lps
                .iter()
                .filter(|l| matches!(l, Lp::Normal(t) if t.status(v) == Htsv::RecentlyDead))
                .count() as u32;
            if hastup {
                nonempty = b + 1;
            }
            self.pages[b as usize].set_all_visible(all_visible, &mut self.visible_pages);
            if !dead.is_empty() {
                lpdead_pages += 1;
                res.lpdead_items += dead.len() as u64;
                dead_by_page.push((b, dead));
            } else {
                let free = self.pages[b as usize].heap_free();
                self.fsm.record(b, free);
            }
        }
        res.lpdead_pages = lpdead_pages;
        // (INDEX_CLEANUP off: do_index_vacuuming is false from the start.)
        res.bypassed = cleanup == Some(false);
        if !dead_by_page.is_empty() {
            let threshold = (rel_pages as f64 * 0.02) as u32;
            let bypass = match cleanup {
                Some(c) => !c,
                None => lpdead_pages < threshold,
            };
            res.bypassed |= bypass;
            res.index_scans = u32::from(!bypass && nindexes > 0);
            for (b, dead) in dead_by_page {
                if !bypass {
                    let p = &mut self.pages[b as usize];
                    for &off in &dead {
                        p.lps.set(off as usize - 1, Lp::Unused);
                        res.dead.push((b, off));
                    }
                    p.truncate_lps();
                    let vis = p.lps.iter().all(|l| match l {
                        Lp::Unused | Lp::Redirect(_) => true,
                        Lp::Dead => false,
                        Lp::Normal(t) => t.status(v) == Htsv::Live && visible_to_all(&t, v),
                    });
                    p.set_all_visible(vis, &mut self.visible_pages);
                    let free = p.heap_free();
                    self.fsm.record(b, free);
                }
            }
        }
        {
            use crate::txn::multixact::{Xmax, precedes};
            let mut min_multi: Option<u32> = None;
            let mut hold = |x: Xmax| {
                if x.is_multi() && min_multi.is_none_or(|m| precedes(x.raw as u32, m)) {
                    min_multi = Some(x.raw as u32);
                }
            };
            for (b, p) in self.pages.iter_mut().enumerate() {
                if !scan[b] {
                    continue;
                }
                // (Each version with an xmax: what freezing would make it.)
                let mut plan: Vec<(usize, Xmax, Xmax)> = Vec::new();
                let mut required = freeze;
                for i in 0..p.lps.len() {
                    if let Some(Lp::Normal(t)) = p.lps.get(i)
                        && t.xmax != 0
                    {
                        let f = frz(t.xmax_of());
                        required |= f.required;
                        plan.push((i, t.xmax_of(), f.xmax));
                    }
                }
                if !required {
                    for &(_, old, _) in &plan {
                        hold(old);
                    }
                    continue;
                }
                if !freeze {
                    res.frozen_blocks.push(b as u32);
                }
                let mut frozen = 0u64;
                let mut changed = vec![false; p.lps.len()];
                for &(i, old, new) in &plan {
                    hold(new);
                    if new != old {
                        p.lps.update(i, |t| t.set_xmax(new));
                        changed[i] = true;
                        res.xmax_changed.push(((b as u32, i as u16 + 1), new));
                    }
                }
                for (i, ch) in changed.iter().enumerate() {
                    let mut xmin = false;
                    p.lps.update(i, |t| {
                        if v.removable(t.xmin) && v.state(t.xmin) == Xs::Committed {
                            t.xmin = 2;
                            xmin = true;
                        }
                    });
                    frozen += u64::from(xmin || *ch);
                }
                res.frozen_pages += u32::from(frozen > 0);
                res.tuples_frozen += frozen;
            }
            res.min_multi = min_multi;
        }
        // The map bits it set (on pages truncated below too).
        for (b, &(was_visible, was_frozen)) in before.iter().enumerate() {
            if !scan[b] {
                continue;
            }
            let (visible, frozen) = (self.page_all_visible(b as u32), self.page_all_frozen(b as u32));
            if visible && !was_visible {
                res.vm_visible += 1;
                res.vm_visible_frozen += u32::from(frozen);
            } else if visible && frozen && !was_frozen {
                res.vm_frozen += 1;
            }
        }
        self.fsm.vacuum_range(0, rel_pages);
        let mut pages = rel_pages;
        let freeable = rel_pages - nonempty;
        if truncate && freeable > 0 && (freeable >= 1000 || freeable >= rel_pages / 16) {
            // count_nondeletable_pages
            while pages > nonempty {
                let p = &self.pages[pages as usize - 1];
                if !p.new && (0..p.lps.len()).any(|i| p.lps.used(i)) {
                    break;
                }
                pages -= 1;
            }
            if pages < rel_pages {
                self.truncate_to(pages);
            }
        }
        self.targets.clear();
        let freed = std::mem::take(&mut res.dead);
        self.forget_deleted(&freed);
        res.dead = freed;
        res.pages = pages;
        self.keys.pack_series();
        self.publish_pages();
        res.all_visible = self.all_visible_pages();
        self.note_size();
        self.publish_visibility();
        res
    }

    fn truncate_to(&mut self, pages: u32) {
        for p in &mut self.pages[pages as usize..] {
            self.versions -= p.lps.normal();
            p.set_all_visible(false, &mut self.visible_pages);
        }
        self.pages.truncate(pages as usize);
        self.keys.retain(|t| t.0 < pages);
        self.fsm.truncate(pages);
        if self.vm_blocks > 0 {
            let blk = pages as usize / VM_HEAPBLOCKS;
            let within = pages as usize % VM_HEAPBLOCKS;
            self.vm_blocks = self.vm_blocks.min(blk as u32 + (within > 0) as u32);
        }
    }

    /// Live tuples, as ANALYZE counts them.
    pub fn live_tuples(&self, v: &Vis) -> f64 {
        let mut n = 0;
        for p in &self.pages {
            for lp in p.lps.iter() {
                if let Lp::Normal(t) = lp
                    && matches!(t.status(v), Htsv::Live | Htsv::DeleteInProgress)
                {
                    n += 1;
                }
            }
        }
        n as f64
    }

    /// Rows stored under new keys (old, new); rows not listed are forgotten.
    pub fn rekey(&mut self, pairs: &[(Vec<u8>, Vec<u8>)]) {
        self.writes += 1;
        let mut keys = super::keymap::KeyMap::default();
        keys.reserve(pairs.len(), pairs.iter().map(|(_, n)| n.len()).sum());
        let mut map = vec![super::keymap::NO_ROW; self.keys.rows()];
        for (old, new) in pairs {
            if let Some(row) = self.keys.find(old) {
                map[row as usize] = keys.insert(new, self.keys.tid(row));
            }
        }
        self.keys = keys;
        self.disordered = true;
        // (A row that moved back from an aborted update is under its old key: forgotten.)
        self.renumber_rows(&map);
        for list in self.pending.values_mut() {
            list.retain_mut(|(row, _, moved)| {
                *moved = None;
                *row != super::keymap::NO_ROW
            });
        }
    }

    /// Rows renumbered (`map`: each old row's new number, or `NO_ROW`): every version's,
    /// and those `pending` and `deleted` name.
    fn renumber_rows(&mut self, map: &[u32]) {
        let to = |r: u32| map.get(r as usize).copied().unwrap_or(super::keymap::NO_ROW);
        for p in &mut self.pages {
            p.lps.rows_mut(|r| *r = to(*r));
        }
        for list in self.pending.values_mut() {
            for (row, _, moved) in list.iter_mut() {
                *row = to(*row);
                *moved = moved.map(to);
            }
        }
        self.deleted.retain(|_, r| {
            *r = to(*r);
            *r != super::keymap::NO_ROW
        });
    }

    /// Drop the rows of removed keys no version names any more (`KeyMap::wasteful`).
    fn compact_rows(&mut self) {
        if !self.keys.wasteful() {
            return;
        }
        let mut keep = vec![false; self.keys.rows()];
        for p in &self.pages {
            for l in p.lps.iter() {
                if let Lp::Normal(t) = l
                    && let Some(k) = keep.get_mut(t.row as usize)
                {
                    *k = true;
                }
            }
        }
        let map = self.keys.compact(&keep);
        self.renumber_rows(&map);
    }

    /// The rows whose current version is live, in physical order: (key, t_len).
    /// Rows whose last update aborted go back to the versions it replaced first (`settle`):
    /// until then their keys point at the aborted versions, and a moved row isn't under its
    /// old key.
    pub fn live_rows(&mut self, v: &Vis) -> Vec<(Vec<u8>, usize)> {
        self.settle(v);
        let mut out: Vec<(Tid, &[u8], usize)> = Vec::new();
        for (k, _, _) in self.keys.iter() {
            if let Some(tid) = self.locate(k, v)
                && let Some(t) = self.tuple(tid)
                && matches!(t.status(v), Htsv::Live | Htsv::DeleteInProgress | Htsv::InsertInProgress)
            {
                out.push((tid, k, t.len as usize));
            }
        }
        out.sort_by_key(|x| x.0);
        out.into_iter().map(|(_, k, l)| (k.to_vec(), l)).collect()
    }

    /// Whether the version at `tid` is gone for everyone (bottom-up index deletion).
    /// heap_hot_search_buffer's all_dead: every version of the HOT chain at `tid` is dead
    /// to everyone.
    pub fn chain_dead(&self, tid: Tid, v: &Vis) -> bool {
        let Some(page) = self.pages.get(tid.0 as usize) else {
            return true;
        };
        // (An all-visible page has no dead tuple, nor dead line pointer.)
        if page.all_visible {
            return false;
        }
        // (The chain's versions found first, then asked newest first: every one must be dead,
        // and on an updated row's chain the newest is the live one, so one answer settles it
        // where asking from the root went through each dead version before it.)
        // (Whole versions by reference; a small slot's, which has no next version, is the
        // chain's last: `tail`.)
        let mut chain: smallvec::SmallVec<[&Tup; 16]> = smallvec::SmallVec::new();
        let mut tail = None;
        let mut off = tid.1;
        let mut ended = false;
        for _ in 0..=page.lps.len() {
            match page.lps.link((off as usize).wrapping_sub(1)) {
                Some(lps::Link::Redirect(o)) => off = o,
                Some(lps::Link::Full(t)) => {
                    let last = !t.hot_updated() || t.next == 0;
                    off = t.next;
                    chain.push(t);
                    if last {
                        ended = true;
                        break;
                    }
                }
                Some(lps::Link::Small(t)) => {
                    tail = Some(t);
                    ended = true;
                    break;
                }
                Some(lps::Link::End) | None => {
                    ended = true;
                    break;
                }
            }
        }
        // (A chain that doesn't end within the page's line pointers: not dead.)
        ended && tail.is_none_or(|t| t.status(v) == Htsv::Dead) && chain.iter().rev().all(|t| t.status(v) == Htsv::Dead)
    }
}

/// A varint (the kept models' records: `exec::sizing::kept`).
pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A varint `put_varint` wrote, advancing `b` past it.
pub(crate) fn get_varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&x, rest) = b.split_first()?;
        *b = rest;
        v |= ((x & 0x7f) as u64) << shift;
        if x < 0x80 {
            return Some(v);
        }
    }
    None
}

impl Heap {
    /// What `restored` can't tell from the rows, for a heap kept across a clean restart
    /// (`exec::sizing::kept`; `read_shape`): every page's line pointers as they are (unused,
    /// dead, redirects, the dead tuples still taking space, HOT chain links: `is_row` names
    /// the rows `restored` puts back), its visibility map bits, PD_PAGE_FULL and whether it
    /// has a prunable xid, and the free space map's pages and the visibility map's length.
    /// PostgreSQL's files keep all of it.
    pub fn write_shape(&self, out: &mut Vec<u8>, is_row: &dyn Fn(Tid) -> bool) {
        put_varint(out, self.pages.len() as u64);
        for (b, p) in self.pages.iter().enumerate() {
            put_varint(out, p.lps.len() as u64);
            let flags = p.all_visible as u64 | (p.full as u64) << 1 | (p.free_lps as u64) << 2 | ((p.prune_xid != 0) as u64) << 3
                | (self.page_all_frozen(b as u32) as u64) << 4;
            put_varint(out, flags);
            for (i, lp) in p.lps.iter().enumerate() {
                match lp {
                    Lp::Unused => put_varint(out, 0),
                    Lp::Dead => put_varint(out, 1),
                    Lp::Redirect(o) => {
                        put_varint(out, 2);
                        put_varint(out, o as u64);
                    }
                    Lp::Normal(t) => {
                        let row = is_row((b as u32, i as u16 + 1));
                        let links = t.heap_only || t.hot_updated();
                        put_varint(out, 3 + row as u64 * 2 + links as u64);
                        if !row {
                            put_varint(out, t.len as u64);
                        }
                        if links {
                            put_varint(out, t.heap_only as u64 | (t.hot_updated() as u64) << 1);
                            put_varint(out, t.next as u64);
                        }
                    }
                }
            }
        }
        put_varint(out, self.vm_blocks as u64);
        put_varint(out, self.fsm.blocks as u64);
        let mut fsm: Vec<(&u32, &FsmPage)> = self.fsm.pages.iter().collect();
        fsm.sort_unstable_by_key(|(b, _)| **b);
        put_varint(out, fsm.len() as u64);
        for (b, p) in fsm {
            put_varint(out, *b as u64);
            put_varint(out, p.next as u64);
            let set: Vec<(usize, u8)> =
                p.nodes.iter().enumerate().filter(|(_, v)| **v != 0).map(|(i, v)| (i, *v)).collect();
            put_varint(out, set.len() as u64);
            let mut prev = 0;
            for (i, v) in set {
                put_varint(out, (i - prev) as u64);
                out.push(v);
                prev = i;
            }
        }
    }

    /// Give a heap `restored` from its kept rows the shape `write_shape` kept: its rows
    /// stay where they are, everything else on the pages comes back (dead tuples dead to
    /// everyone, as after a restart). None (the heap as it was) when the bytes don't hold a
    /// shape, or hold one the rows don't fit.
    pub fn read_shape(&mut self, mut b: &[u8]) -> Option<()> {
        let b = &mut b;
        let n = get_varint(b)? as usize;
        if n < self.pages.len() || n > 1 << 22 {
            return None;
        }
        // (Read whole and checked against the rows, then applied.)
        enum L {
            Unused,
            Dead,
            Redirect(u16),
            Row(u8, u16),
            Gone(u32, u8, u16),
        }
        let mut pages = Vec::with_capacity(n);
        for i in 0..n {
            let nlps = get_varint(b)? as usize;
            let flags = get_varint(b)?;
            let have = self.pages.get(i).map(|p| &p.lps);
            if nlps < have.map_or(0, |l| l.len()) || nlps > MAX_HEAP_TUPLES {
                return None;
            }
            // The common case after a load: every saved pointer is an unlinked row
            // (code 5), already in place with the right xmin. Leave its slots packed.
            let xmin = if flags & 16 != 0 { 2 } else { lps::SETTLED_XMIN };
            if let Some((codes, rest)) = b.split_at_checked(nlps)
                && codes.iter().all(|&code| code == 5)
                && have.is_some_and(|l| l.len() == nlps && l.plain_rows(xmin))
            {
                *b = rest;
                pages.push((flags, Vec::new()));
                continue;
            }
            let mut lps = Vec::with_capacity(nlps);
            for j in 0..nlps {
                let code = get_varint(b)?;
                let placed = have.is_some_and(|l| l.is_normal(j));
                let links = |b: &mut &[u8]| -> Option<(u8, u16)> { Some((get_varint(b)? as u8 & 3, u16::try_from(get_varint(b)?).ok()?)) };
                let lp = match code {
                    0 => L::Unused,
                    1 => L::Dead,
                    2 => L::Redirect(u16::try_from(get_varint(b)?).ok().filter(|&o| o >= 1 && o as usize <= nlps)?),
                    3 | 4 => {
                        let len = u32::try_from(get_varint(b)?).ok()?;
                        let (f, next) = if code == 4 { links(b)? } else { (0, 0) };
                        L::Gone(len, f, next)
                    }
                    5 => L::Row(0, 0),
                    6 => {
                        let (f, next) = links(b)?;
                        L::Row(f, next)
                    }
                    _ => return None,
                };
                if matches!(lp, L::Row(..)) != placed {
                    return None;
                }
                lps.push(lp);
            }
            pages.push((flags, lps));
        }
        let vm_blocks = u32::try_from(get_varint(b)?).ok()?;
        let fsm_blocks = u32::try_from(get_varint(b)?).ok()?;
        let mut fsm = HashMap::default();
        for _ in 0..get_varint(b)? {
            let blk = u32::try_from(get_varint(b)?).ok()?;
            let mut p = FsmPage::new();
            p.next = get_varint(b)? as usize;
            let mut at = 0;
            for _ in 0..get_varint(b)? {
                at += get_varint(b)? as usize;
                let (&v, rest) = b.split_first()?;
                *b = rest;
                *p.nodes.get_mut(at)? = v;
            }
            fsm.insert(blk, p);
        }
        if !b.is_empty() {
            return None;
        }
        self.pages.resize_with(n, Page::fresh);
        for (p, (flags, lps)) in self.pages.iter_mut().zip(pages) {
            while p.lps.len() < lps.len() {
                p.lps.push(Lp::Dead);
            }
            let mut prev = Vec::new();
            for (j, lp) in lps.into_iter().enumerate() {
                let mut chain = |t: &mut Tup, f: u8, next: u16| {
                    (t.heap_only, t.next) = (f & 1 != 0, next);
                    t.set_hot_updated(f & 2 != 0);
                    if t.hot_updated() && next != 0 {
                        prev.push((next, j as u16 + 1));
                    }
                };
                match lp {
                    L::Unused => p.lps.set(j, Lp::Unused),
                    L::Dead => p.lps.set(j, Lp::Dead),
                    L::Redirect(o) => {
                        p.lps.set(j, Lp::Redirect(o));
                        prev.push((o, j as u16 + 1));
                    }
                    L::Row(f, next) => {
                        p.lps.update(j, |t| {
                            chain(t, f, next);
                            // Older images have no frozen-page bit. Keep their restored
                            // rows committed without treating the page as all-frozen.
                            t.xmin = if flags & 16 != 0 { 2 } else { lps::SETTLED_XMIN };
                        });
                    }
                    L::Gone(len, f, next) => {
                        // (Dead to everyone: FrozenTransactionId deleted it.)
                        let mut t = Heap::new_tup(len as usize, 0);
                        t.xmax = crate::txn::xids::FIRST_NORMAL_XID - 1;
                        chain(&mut t, f, next);
                        p.used += maxalign(len as usize);
                        self.versions += 1;
                        p.lps.set(j, Lp::Normal(t));
                    }
                }
            }
            // (Each chain member's way back, as `update` and pruning leave it.)
            for (to, from) in prev {
                p.lps.update((to as usize).wrapping_sub(1), |t| t.prev_off = from);
            }
            p.set_all_visible(flags & 1 != 0, &mut self.visible_pages);
            p.full = flags & 2 != 0;
            p.free_lps = flags & 4 != 0;
            p.prune_xid = if flags & 8 != 0 { crate::txn::xids::FIRST_NORMAL_XID - 1 } else { 0 };
            p.new = false;
        }
        self.vm_blocks = vm_blocks;
        self.fsm = Fsm { blocks: fsm_blocks, pages: fsm };
        self.publish_pages();
        self.note_size();
        self.freeze_pages();
        self.publish_visibility();
        Some(())
    }

    /// Every page's line pointers as one run where they can be (`lps::Lps::freeze`): a
    /// layout's pages.
    fn freeze_pages(&mut self) {
        self.keys.pack_series();
        for p in &mut self.pages {
            p.lps.freeze();
        }
    }
}

/// The heap a reopened database (after a clean shutdown or a crash) finds: every row at the
/// TID it was written with, since PostgreSQL never moves a committed row on restart or
/// recovery. The line pointers between them are dead (see `place_at`). Rows come in TID
/// order, and rows without a TID come last. A row
/// without a TID, or whose TID an earlier row already holds (a database written before
/// restored models existed), goes where a rewrite would put it. Returns whether any row's
/// place differs from its stored TID, and each row's place (in the order given).
pub fn restored(fillfactor: usize, rows: Vec<(Vec<u8>, usize, Option<Tid>)>) -> (Heap, bool, Vec<Tid>) {
    let bytes = rows.iter().map(|r| r.0.len()).sum();
    restored_from(fillfactor, rows.len(), bytes, rows.iter().map(|(k, len, tid)| (&k[..], *len, *tid)))
}

/// `restored` of `n` rows whose keys take `bytes` in all, borrowed (a kept record's,
/// decoded without a copy of each key: `sizing::kept`).
pub fn restored_from<'k>(
    fillfactor: usize,
    n: usize,
    bytes: usize,
    rows: impl Iterator<Item = (&'k [u8], usize, Option<Tid>)>,
) -> (Heap, bool, Vec<Tid>) {
    let mut h = Heap::new(fillfactor);
    h.keys.reserve(n, bytes);
    let mut moved = false;
    let mut tids = vec![(0, 0); n];
    let mut rest = Vec::new();
    for (i, (k, len, stored)) in rows.enumerate() {
        match stored.filter(|&tid| h.place_at(tid, Heap::new_tup(len, lps::SETTLED_XMIN))) {
            Some(tid) => {
                h.placed(k, tid);
                h.keyed(k, tid);
                tids[i] = tid;
            }
            None => {
                moved |= stored.is_some();
                rest.push((i, k.to_vec(), len));
            }
        }
    }
    for (i, k, len) in rest {
        let tid = h.append(Heap::new_tup(len, lps::SETTLED_XMIN));
        h.placed(&k, tid);
        h.keyed(&k, tid);
        tids[i] = tid;
    }
    h.freeze_pages();
    (h, moved, tids)
}

/// `Heap::prune_page`'s per-page vectors, kept by each thread between pages.
#[derive(Default)]
struct PruneScratch {
    htsv: Vec<Option<Htsv>>,
    processed: Vec<bool>,
    /// Line pointers' new states (offset, state), each at most once.
    changes: Vec<(usize, Lp)>,
    heaponly: Vec<usize>,
    chain: Vec<usize>,
    freed: Vec<Tid>,
}

impl Heap {
    /// A kept model with fixed-width keys in key order. The position in
    /// the directory is the row number, even when the TIDs are out of
    /// order. Each entry gives the block, offset and tuple length.
    pub(crate) fn from_sorted(fillfactor: usize, keys: &[u8], width: usize, entries: &[u8]) -> Option<Self> {
        let (slots, tail) = entries.as_chunks::<8>();
        if !tail.is_empty() || slots.len() >= u32::MAX as usize {
            return None;
        }
        let mut h = Self::new(fillfactor);
        let mut tids = Vec::with_capacity(slots.len());
        for (row, &[a, b, c, d, e, f, g, i]) in slots.iter().enumerate() {
            let tid = (u32::from_le_bytes([a, b, c, d]), u16::from_le_bytes([e, f]));
            let len = u16::from_le_bytes([g, i]);
            let t = Tup { row: row as u32, ..Self::new_tup(len as usize, lps::SETTLED_XMIN) };
            if !h.place_at(tid, t) {
                return None;
            }
            tids.push(tid);
        }
        h.keys = super::keymap::KeyMap::from_sorted(keys, width, &tids)?;
        h.disordered = !tids.is_sorted();
        if !h.disordered {
            h.last_placed = Some((keys[keys.len() - width..].to_vec(), *tids.last()?));
        }
        Some(h)
    }

    /// Put `t` at `tid` unless a tuple (or a redirect) holds that line pointer already. Pages
    /// and the line pointers before it are made as needed. Line pointers made as gaps are
    /// dead: in PostgreSQL they hold versions pruned away or still dead, which only VACUUM
    /// frees for reuse. Returns false when the slot is held, or the TID can't be one a
    /// modelled heap gave out.
    fn place_at(&mut self, (b, off): Tid, t: Tup) -> bool {
        if off == 0 || off as usize > MAX_HEAP_TUPLES || b >= 1 << 20 {
            return false;
        }
        if self.pages.len() <= b as usize {
            self.pages.resize_with(b as usize + 1, Page::fresh);
        }
        let p = &mut self.pages[b as usize];
        if matches!(p.lps.get(off as usize - 1), Some(Lp::Normal(_) | Lp::Redirect(_))) {
            return false;
        }
        p.set_all_visible(false, &mut self.visible_pages);
        p.used += maxalign(t.len as usize);
        let i = off as usize - 1;
        if i < p.lps.len() {
            p.lps.set(i, Lp::Normal(t));
        } else {
            while p.lps.len() < i {
                p.lps.push(Lp::Dead);
            }
            p.lps.push(Lp::Normal(t));
        }
        p.new = false;
        self.versions += 1;
        true
    }

    /// Put `t` where a rewrite would: on the last page if it fits there, else a new one.
    fn append(&mut self, t: Tup) -> Tid {
        let need = maxalign(t.len as usize) + self.layout_save();
        if !self.pages.last().is_some_and(|p| need <= p.heap_free()) {
            self.pages.push(Page::fresh());
        }
        let b = self.pages.len() as u32 - 1;
        self.put(b, t, false)
    }

    /// A prepared transaction's write to the row stored under `key`, found when the heap is
    /// laid out afresh (`restored`): the version it replaced or deleted gets its xid as
    /// xmax, and the version it made (`new`: its length and stored TID) goes at that TID.
    /// This is what `update` / `delete` would have left, so COMMIT PREPARED and ROLLBACK
    /// PREPARED settle it the same way. Returns whether the new version had to go elsewhere.
    pub fn restore_pending(&mut self, xid: u64, key: Vec<u8>, new: Option<(usize, Option<Tid>)>) -> bool {
        let old = self.keys.get(&key);
        if let Some((b, off)) = old {
            let p = &mut self.pages[b as usize];
            p.update_tup(off, |t| t.xmax = xid);
            p.set_prunable(xid);
            p.set_all_visible(false, &mut self.visible_pages);
            self.publish_page(b);
        }
        let Some((len, stored)) = new else {
            return false;
        };
        let t = Self::new_tup(len, xid);
        let tid = match stored.filter(|&tid| self.place_at(tid, t)) {
            Some(tid) => tid,
            None => self.append(t),
        };
        self.set_prev(tid, old);
        self.disordered = true;
        let row = self.keyed(&key, tid);
        self.pending.entry(xid).or_default().push((row, tid, None));
        stored.is_some_and(|s| s != tid)
    }
}

/// A heap built the way a rewrite (VACUUM FULL, CLUSTER) writes it: pages filled in turn
/// up to the fillfactor, no free space map or visibility map yet.
pub fn rewritten(fillfactor: usize, rows: Vec<(Vec<u8>, usize)>) -> (Heap, Vec<Tid>) {
    let mut h = Heap::new(fillfactor);
    let save = h.layout_save();
    let mut tids = Vec::with_capacity(rows.len());
    for (k, len) in rows {
        let fits = h
            .pages
            .last()
            .is_some_and(|p| maxalign(len) + save <= p.heap_free());
        if !fits {
            h.pages.push(Page::fresh());
        }
        let b = h.pages.len() as u32 - 1;
        let tid = h.put(b, Heap::new_tup(len, 0), false);
        h.placed(&k, tid);
        h.keyed(&k, tid);
        tids.push(tid);
    }
    h.freeze_pages();
    (h, tids)
}

// (A model holds one per entry / version.)
const _: () = assert!(size_of::<Lp>() == 32);

use super::pack::{In, Out, Pack, pack_struct};

pack_struct!(Tup { xmin, xmax, cid, row, prev_off, next, len, heap_only, flags });
pack_struct!(Page { lps, used, full, prune_xid, all_visible, free_lps, new, settle_at, queued });
pack_struct!(FsmPage { nodes, next });
pack_struct!(Fsm { blocks, pages });

impl Heap {
    /// All that decides where rows go, part by part (tests).
    #[cfg(test)]
    pub fn describe(&self) -> Vec<(&'static str, String)> {
        let sorted = |m: Vec<String>| { let mut m = m; m.sort(); m.join(" ") };
        let mut v: Vec<(&'static str, String)> = vec![
            ("targets", sorted(self.targets.iter().map(|x| format!("{x:?}")).collect())),
            ("fsm", format!("{} {}", self.fsm.blocks, sorted(self.fsm.pages.iter().map(|(b, p)| format!("{b}:{}:{:?}", p.next, p.nodes.iter().enumerate().filter(|n| *n.1 != 0).collect::<Vec<_>>())).collect()))),
            ("rest", format!("{:?}", (self.vm_blocks, self.fillfactor, self.versions, self.unstamped, self.disordered, &self.last_placed, self.size_sig, &self.left, self.writes, self.visible_pages.n))),
            ("pending", sorted(self.pending.iter().map(|x| format!("{x:?}")).collect())),
            ("deleted", sorted(self.deleted.iter().map(|x| format!("{x:?}")).collect())),
            ("far_prev", sorted(self.far_prev.iter().map(|x| format!("{x:?}")).collect())),
        ];
        v.extend(self.pages.iter().enumerate().map(|(i, p)| ("page", format!("{i}: {p:?}"))));
        v
    }

    /// Whether nothing but the shard's lock holds on to it (no scan has a page pinned), so that it can be packed.
    pub fn loose(&self) -> bool {
        self.pins.is_empty()
    }
}

/// (What others watch it by is its own: `sizes`, `hints`, the visibility changes; and an answer it can give again, `displaced`.)
impl Pack for Heap {
    fn pack(&self, w: &mut Out) {
        let Heap {
            pages, visible_pages, hints: _, keys, targets, fsm, vm_blocks, fillfactor, versions, pending, pins, unstamped, disordered,
            last_placed, deleted, far_prev, sizes: _, size_sig, left, writes, displaced: _,
        } = self;
        (pages.pack(w), visible_pages.n.pack(w), keys.pack(w), targets.pack(w), fsm.pack(w), vm_blocks.pack(w), fillfactor.pack(w));
        (versions.pack(w), pending.pack(w), pins.pack(w), unstamped.pack(w), disordered.pack(w), last_placed.pack(w), deleted.pack(w));
        (far_prev.pack(w), size_sig.pack(w), left.pack(w), writes.pack(w));
    }

    fn unpack(r: &mut In) -> std::io::Result<Heap> {
        let mut h = Heap {
            pages: Pack::unpack(r)?,
            visible_pages: VisPages { n: Pack::unpack(r)?, changes: Default::default() },
            hints: Default::default(),
            keys: Pack::unpack(r)?,
            targets: Pack::unpack(r)?,
            fsm: Pack::unpack(r)?,
            vm_blocks: Pack::unpack(r)?,
            fillfactor: Pack::unpack(r)?,
            versions: Pack::unpack(r)?,
            pending: Pack::unpack(r)?,
            pins: Pack::unpack(r)?,
            unstamped: Pack::unpack(r)?,
            disordered: Pack::unpack(r)?,
            last_placed: Pack::unpack(r)?,
            deleted: Pack::unpack(r)?,
            far_prev: Pack::unpack(r)?,
            sizes: Default::default(),
            size_sig: Pack::unpack(r)?,
            left: Pack::unpack(r)?,
            writes: Pack::unpack(r)?,
            displaced: Default::default(),
        };
        // (All of them: hints that cover a page say of every page before it that there is nothing to prune.)
        h.publish_pages();
        Ok(h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_visible_count(h: &Heap, expected: u32) {
        let slow = h.pages.iter().filter(|p| p.all_visible).count() as u32;
        assert_eq!(h.all_visible_pages(), slow);
        assert_eq!(slow, expected);
    }

    #[test]
    fn visible_count_pending_insert_clears_target_page() {
        for committed in [true, false] {
            let xids = Xids::new(10, |_| {});
            let (mut h, _, _) = restored(100, vec![
                (b"a".to_vec(), 100, Some((0, 1))),
                (b"b".to_vec(), 100, Some((2, 1))),
            ]);
            h.seed_all_visible(u32::MAX);
            assert_visible_count(&h, 3);
            let xid = xids.assign();
            assert!(!h.restore_pending(xid, b"c".to_vec(), Some((100, Some((1, 1))))));
            assert_eq!(h.tid_of(b"c"), Some((1, 1)));
            assert_visible_count(&h, 2);
            assert!(!h.page_all_visible(1));
            xids.finish(xid, committed);
            h.vacuum(&Vis::new(&xids), 1, false, Skip::None, false);
            assert_visible_count(&h, 3);
        }
    }

    #[test]
    fn scanning_a_vacuumed_heap_keeps_its_keys_packed() {
        let xids = Xids::new(10, |_| {});
        let mut h = Heap::new(100);
        let mut mode = InsertMode::single();
        let mut key = [0; 17];
        let mut last = (0, 0);
        for i in 1..=8192u64 {
            key[9..].copy_from_slice(&i.to_be_bytes());
            last = h.insert(&key, 100, 2, 0, &mut mode);
        }
        let vacuum = |h: &mut Heap| h.vacuum(&Vis::new(&xids), 0, false, Skip::None, false);
        vacuum(&mut h);
        let packed = h.keys.bytes();
        assert!(packed < 8192 * 7);
        let Some(Inserted::Ascending(rows, map)) = h.inserted_for_scan() else { panic!("expected ordinals") };
        assert_eq!(rows, (0..8192).collect::<Vec<_>>());
        assert_eq!(map.copy_key(rows[8191]), Some(key.to_vec()));
        assert_eq!(h.keys_at(&[last]), [(last, key.to_vec())]);
        assert_eq!(h.keys.bytes(), packed);
        assert_eq!(h.key_at(last), Some(&key[..]));
        vacuum(&mut h);
        assert_eq!(h.keys.bytes(), packed);
    }

    /// The displaced rows kept for a heap (`keep_displaced`) are its answer while nothing
    /// `inserted_in_heap_order` reads has changed: gone with a row inserted, a row deleted,
    /// and again once VACUUM has removed the deleted row's version.
    #[test]
    fn kept_displaced_rows_go_with_a_change() {
        let xids = Xids::new(10, |_| {});
        let mut h = Heap::new(100);
        let mut mode = InsertMode::single();
        for k in [b"a", b"b", b"c"] {
            h.insert(k, 100, 0, 0, &mut mode);
        }
        assert!(h.displaced_kept(usize::MAX).is_none());
        let rows = std::sync::Arc::new(vec![(b"b".to_vec(), 1u64, Some(b"c".to_vec()))]);
        h.keep_displaced(Some(rows.clone()));
        assert_eq!(h.displaced_kept(usize::MAX), Some(Some(rows.clone())));
        assert_eq!(h.displaced_kept(0), Some(None), "more than none");
        h.keep_displaced_over(5);
        assert_eq!((h.displaced_kept(5), h.displaced_kept(6)), (Some(None), None));
        h.insert(b"d", 100, 0, 0, &mut mode);
        assert!(h.displaced_kept(usize::MAX).is_none(), "after an insert");
        h.keep_displaced(None);
        assert_eq!(h.displaced_kept(usize::MAX), Some(None));
        let xid = xids.assign();
        h.delete(b"b", xid, &Vis::new(&xids));
        assert!(h.displaced_kept(usize::MAX).is_none(), "after a delete");
        h.keep_displaced(None);
        xids.finish(xid, true);
        h.vacuum(&Vis::new(&xids), 1, false, Skip::None, false);
        assert!(h.displaced_kept(usize::MAX).is_none(), "after VACUUM");
    }

    /// Rows updated HOT again and again on one page, pruned between: each row's chain root
    /// stays the line pointer its index entries name (its first, a redirect once pruned), as
    /// in PostgreSQL, though the line pointers its pruned versions had are taken by later
    /// ones (a version's way back once led into another's and round a cycle to the walk's
    /// bound: 1.9 M user instructions a TPC-B transaction under bitmap heap scans).
    #[test]
    fn hot_roots_survive_pruning() {
        let xids = Xids::new(10, |_| {});
        let mut h = Heap::new(100);
        let mut mode = InsertMode::single();
        let x0 = xids.assign();
        let keys: Vec<Vec<u8>> = (0..4u8).map(|i| vec![b'k', i]).collect();
        let roots: Vec<Tid> = keys.iter().map(|k| h.insert(k, 120, x0, 0, &mut mode)).collect();
        xids.finish(x0, true);
        let mut hot = 0;
        for i in 0..2000usize {
            let x = xids.assign();
            let k = &keys[i * 7 % keys.len()];
            hot += h.update(k, k, 120 + i % 5 * 8, x, true, &Vis::new(&xids)).1 as usize;
            xids.finish(x, true);
            if i % 3 == 0 {
                h.prune_opt(0, &Vis::new(&xids), 100);
            }
            for (k, root) in keys.iter().zip(&roots) {
                let tid = h.tid_of(k).unwrap();
                assert_eq!(h.hot_root(tid), *root, "{k:?} at {tid:?}, update {i}");
            }
        }
        assert!(hot > 1900, "{hot} HOT updates");
        assert_eq!(h.nblocks(), 1);
    }

    /// The lock-free reader state agrees with the model through writes, pruning and VACUUM:
    /// a page heap_page_prune_opt would prune is never hinted as needing nothing, and a
    /// watch on every page being all-visible holds only while they are.
    #[test]
    fn prune_hints_and_visibility_watch_follow_the_model() {
        let xids = Xids::new(10, |_| {});
        let v = Vis::new(&xids);
        let mut h = Heap::new(90);
        let mut mode = InsertMode::single().with_fillfactor(90);
        let mut x = 11u64;
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut watch = None;
        let side = h.read_side();
        for i in 0..6000u32 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            match (x >> 33) % 10 {
                0..=3 => {
                    let k = i.to_be_bytes().to_vec();
                    h.insert(&k, 40 + (x >> 50) as usize % 400, 2, 0, &mut mode);
                    keys.push(k);
                }
                4..=6 if !keys.is_empty() => {
                    let k = keys[(x >> 20) as usize % keys.len()].clone();
                    h.update(&k, &k, 40 + (x >> 45) as usize % 600, 2, (x >> 10).is_multiple_of(2), &v);
                }
                7 if !keys.is_empty() => {
                    let k = keys.swap_remove((x >> 20) as usize % keys.len());
                    h.delete(&k, 2, &v);
                }
                8 => {
                    h.prune_opt((x >> 24) as u32 % h.nblocks().max(1), &v, 90);
                }
                _ if i % 500 == 0 => {
                    h.vacuum(&v, 1, false, Skip::AllVisible, false);
                    // (VACUUM publishes what it leaves: a reader without the lock sees it.)
                    let side = h.read_side();
                    assert_eq!(side.watch().is_some(), h.all_visible_pages() >= h.nblocks(), "published at {i}");
                    watch = h.visibility_watch();
                }
                _ => {}
            }
            for b in 0..h.nblocks() {
                if h.prune_wanted(b, &v, 90) {
                    assert_eq!(h.hints.0.may_prune(b, v.horizon, 90), Some(true), "page {b} at {i}");
                    // (So a reader without the watch prunes no page one with it would leave.)
                    assert!(!h.page_all_visible(b), "all-visible page {b} prunable at {i}");
                }
            }
            if watch.as_ref().is_some_and(VisWatch::holds) {
                assert!(h.all_visible_pages() >= h.nblocks(), "watch held at {i}");
            }
            // (The read side taken at the start: current until the hints are outgrown, and its
            // watch, published or not, never holds while a page isn't all-visible.)
            if side.current() && side.watch().is_some() {
                assert!(h.all_visible_pages() >= h.nblocks(), "published watch held at {i}");
            }
        }
    }

    /// Writers changing one heap under its lock while readers use only its read side
    /// (`ReadSide`, as scans do without the shard's lock): a watch the readers find holding
    /// is never held while a page isn't all-visible, and hints never claim nothing to prune
    /// for a page that would be pruned. The writers' operations, replayed one at a time on
    /// the same session threads in the order they took the lock, make the same heap.
    #[test]
    fn read_side_under_concurrent_writers() {
        #[derive(Clone, Copy)]
        enum Op {
            Insert(u32, usize),
            Update(u32, usize, bool),
            Delete(u32),
            Prune(u32),
            Vacuum,
        }
        fn apply(h: &mut Heap, op: Op, v: &Vis) {
            let key = |k: u32| k.to_be_bytes();
            match op {
                Op::Insert(k, len) => {
                    h.insert(&key(k), len, 2, 0, &mut InsertMode::single().with_fillfactor(90));
                }
                Op::Update(k, len, hot) => {
                    h.update(&key(k), &key(k), len, 2, hot, v);
                }
                Op::Delete(k) => h.delete(&key(k), 2, v),
                Op::Prune(b) => {
                    h.prune_opt(b % h.nblocks().max(1), v, 90);
                }
                Op::Vacuum => {
                    h.vacuum(v, 1, true, Skip::AllVisible, false);
                }
            }
        }
        const WRITERS: usize = 4;
        let xids = Xids::new(10, |_| {});
        let mut x = 7u64;
        let ops: Vec<Vec<Op>> = (0..WRITERS as u32)
            .map(|w| {
                let mut live: Vec<u32> = Vec::new();
                (0..1500u32)
                    .map(|i| {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        let len = 40 + (x >> 50) as usize % 500;
                        match (x >> 33) % 12 {
                            _ if i % 300 == 299 => Op::Vacuum,
                            0..=3 => {
                                live.push(w << 20 | i);
                                Op::Insert(w << 20 | i, len)
                            }
                            4..=7 if !live.is_empty() => Op::Update(live[(x >> 20) as usize % live.len()], len, !(x >> 9).is_multiple_of(3)),
                            8 if !live.is_empty() => Op::Delete(live.swap_remove((x >> 20) as usize % live.len())),
                            _ => Op::Prune((x >> 24) as u32),
                        }
                    })
                    .collect()
            })
            .collect();
        // The concurrent run: (heap, the log of (writer, op) in the order they took the lock).
        let heap = parking_lot::RwLock::new((Heap::new(90), Vec::<(usize, Op)>::new()));
        let done = std::sync::atomic::AtomicBool::new(false);
        let side = heap.read().0.read_side();
        std::thread::scope(|s| {
            for r in 0..4u32 {
                let (heap, done, xids) = (&heap, &done, &xids);
                let mut side = side.clone();
                s.spawn(move || {
                    let mut n = r;
                    while !done.load(std::sync::atomic::Ordering::Acquire) {
                        if !side.current() {
                            side = heap.read().0.read_side();
                        }
                        n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
                        if let Some(w) = side.watch() {
                            let g = heap.read();
                            if w.holds() {
                                assert!(g.0.all_visible_pages() >= g.0.nblocks(), "a published watch held");
                            }
                        }
                        let (hints, _) = side.prune_hints();
                        let g = heap.read();
                        let b = n % g.0.nblocks().max(1);
                        let v = Vis::new(xids);
                        if g.0.prune_wanted(b, &v, 90) {
                            assert_ne!(hints.may_prune(b, v.horizon, 90), Some(false), "page {b} hinted unprunable");
                        }
                    }
                });
            }
            let writers: Vec<_> = (ops.into_iter().enumerate())
                .map(|(w, ops)| {
                    let (heap, xids) = (&heap, &xids);
                    s.spawn(move || {
                        let v = Vis::new(xids);
                        for op in ops {
                            let mut g = heap.write();
                            apply(&mut g.0, op, &v);
                            g.1.push((w, op));
                        }
                    })
                })
                .collect();
            writers.into_iter().for_each(|w| w.join().unwrap());
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        let (h, log) = heap.into_inner();
        let mut shape = Vec::new();
        h.write_shape(&mut shape, &|_| true);
        // The replay: each op on a thread of its writer's own (insertion targets are per
        // session), one at a time in the log's order.
        let turn = (parking_lot::Mutex::new(0usize), parking_lot::Condvar::new());
        let heap = parking_lot::Mutex::new(Heap::new(90));
        std::thread::scope(|s| {
            for w in 0..WRITERS {
                let (turn, heap, log, xids) = (&turn, &heap, &log, &xids);
                s.spawn(move || {
                    let v = Vis::new(xids);
                    for (i, (_, op)) in log.iter().enumerate().filter(|(_, (o, _))| *o == w) {
                        let mut t = turn.0.lock();
                        while *t != i {
                            turn.1.wait(&mut t);
                        }
                        apply(&mut heap.lock(), *op, &v);
                        *t += 1;
                        turn.1.notify_all();
                    }
                });
            }
        });
        let mut replayed = Vec::new();
        heap.into_inner().write_shape(&mut replayed, &|_| true);
        assert_eq!(shape, replayed);
    }

    #[test]
    fn visible_count_follows_writes_and_vacuum() {
        let xids = Xids::new(10, |_| {});
        let v = Vis::new(&xids);
        let mut h = Heap::new(100);
        assert_visible_count(&h, 0);
        h.vacuum(&v, 0, true, Skip::None, false);
        assert_visible_count(&h, 0);

        let mut frozen = InsertMode { frozen: true, ..InsertMode::bulk() };
        let keys: Vec<[u8; 1]> = (0..20).map(|i| [i]).collect();
        let rows: Vec<(&[u8], usize)> = keys.iter().map(|k| (&k[..], 2000)).collect();
        let tids = h.multi_insert(&rows, 2, 0, &mut frozen);
        assert_eq!(h.nblocks(), 5);
        assert_visible_count(&h, 5);
        h.seed_all_visible(u32::MAX);
        h.seed_all_visible(1);
        assert_visible_count(&h, 5);

        let mut mode = InsertMode::single();
        h.insert(&[100], 100, 2, 0, &mut mode);
        assert_visible_count(&h, 4);
        h.insert(&[101], 8, 2, 0, &mut mode);
        assert_visible_count(&h, 4);
        let (_, hot) = h.update(&[0], &[0], 100, 2, true, &v);
        assert!(hot);
        assert_visible_count(&h, 3);
        let (moved, hot) = h.update(&[4], &[4], 6000, 2, true, &v);
        assert!(!hot);
        assert_ne!(moved.0, tids[4].0);
        assert_visible_count(&h, 2);
        h.delete(&[8], 2, &v);
        assert_visible_count(&h, 1);
        h.delete(&[9], 2, &v);
        assert_visible_count(&h, 1);

        let res = h.vacuum(&v, 1, false, Skip::None, false);
        assert_visible_count(&h, h.nblocks());
        assert_eq!(res.all_visible, h.all_visible_pages());
        h.vacuum(&v, 1, false, Skip::AllVisible, false);
        assert_visible_count(&h, h.nblocks());
        h.truncate_vm();
        h.truncate_vm();
        assert_visible_count(&h, 0);
        h.vacuum(&v, 1, false, Skip::None, true);
        assert_visible_count(&h, h.nblocks());

        for key in (0..20).chain([100, 101]) {
            h.delete(&[key], 2, &v);
            assert_eq!(h.all_visible_pages(), h.pages.iter().filter(|p| p.all_visible).count() as u32);
        }
        let res = h.vacuum(&v, 0, true, Skip::None, false);
        assert_eq!(res.pages, 0);
        assert_eq!(h.nblocks(), 0);
        assert_visible_count(&h, 0);
    }

    #[test]
    fn visible_count_survives_bulk_page_initialization() {
        let mut h = Heap::new(100);
        let mut mode = InsertMode::bulk();
        h.multi_place(&[MAX_HEAP_TUPLE_SIZE], 2, &mut mode);
        h.multi_place(&[MAX_HEAP_TUPLE_SIZE; 2], 2, &mut mode);
        h.insert_unkeyed(MAX_HEAP_TUPLE_SIZE, 2, &mut mode);
        assert_eq!(h.nblocks(), 6);
        assert!(h.pages[4].new);
        assert_visible_count(&h, 0);
        h.seed_all_visible(3);
        assert!(!h.lookup_pages_visible());
        h.seed_all_visible(4);
        assert!(h.lookup_pages_visible());
        h.seed_all_visible(u32::MAX);
        assert_visible_count(&h, 6);
        h.insert_unkeyed(MAX_HEAP_TUPLE_SIZE, 2, &mut mode);
        assert!(!h.pages[4].new);
        // A visible empty last page cannot make up for the inserted row.
        assert!(!h.lookup_pages_visible());
        assert_visible_count(&h, 5);
    }

    #[test]
    fn visible_count_restores_old_shapes_atomically() {
        // An old image without frozen-page flags: one row, then two empty pages.
        let image = [3, 1, 1, 5, 0, 0, 0, 1, 0, 0, 0];
        let (mut h, _, _) = restored(100, vec![(b"a".to_vec(), 100, Some((0, 1)))]);
        assert_visible_count(&h, 0);
        h.seed_all_visible(1);
        let mut before = Vec::new();
        h.write_shape(&mut before, &|_| true);
        for end in 0..image.len() {
            assert_eq!(h.read_shape(&image[..end]), None);
            assert_visible_count(&h, 1);
            let mut after = Vec::new();
            h.write_shape(&mut after, &|_| true);
            assert_eq!(after, before);
        }
        assert_eq!(h.read_shape(&image), Some(()));
        assert_eq!(h.nblocks(), 3);
        assert_visible_count(&h, 2);
        let mut encoded = Vec::new();
        h.write_shape(&mut encoded, &|_| true);
        assert_eq!(encoded, [3, 1, 1, 5, 0, 0, 0, 17, 0, 0, 0]);
        h.seed_all_visible(u32::MAX);
        assert_visible_count(&h, 3);
        assert_eq!(h.read_shape(&image), Some(()));
        assert_visible_count(&h, 2);
        h.truncate_vm();
        assert_eq!(h.read_shape(&image), Some(()));
        assert_visible_count(&h, 2);

        // Restoring the same pointers may still change every row's xmin.
        let mut frozen = image;
        frozen[2] |= 16;
        assert_eq!(h.read_shape(&frozen), Some(()));
        assert!(h.page_all_frozen(0));
        assert_eq!(h.read_shape(&image), Some(()));
        assert!(!h.page_all_frozen(0));

        let mut empty = Heap::new(100);
        assert_eq!(empty.read_shape(&[0, 0, 0, 0]), Some(()));
        assert_visible_count(&empty, 0);
    }

    #[test]
    fn visible_count_survives_pending_restore_and_rollback() {
        let xids = Xids::new(10, |_| {});
        let (mut h, _, _) = restored(100, vec![
            (b"a".to_vec(), 100, Some((0, 1))),
            (b"b".to_vec(), 100, Some((2, 1))),
        ]);
        h.seed_all_visible(u32::MAX);
        assert_visible_count(&h, 3);
        let xid = xids.assign();
        assert!(!h.restore_pending(xid, b"a".to_vec(), Some((100, Some((4, 2))))));
        assert_eq!(h.nblocks(), 5);
        assert_visible_count(&h, 2);
        assert!(!h.restore_pending(xid, b"b".to_vec(), None));
        assert_visible_count(&h, 1);
        assert!(!h.restore_pending(xid, b"b".to_vec(), None));
        assert_visible_count(&h, 1);
        xids.finish(xid, false);
        let v = Vis::new(&xids);
        h.vacuum(&v, 1, false, Skip::None, false);
        assert_eq!(h.tid_of(b"a"), Some((0, 1)));
        assert_eq!(h.tid_of(b"b"), Some((2, 1)));
        assert_visible_count(&h, 5);
        h.vacuum(&v, 1, true, Skip::None, false);
        assert_eq!(h.nblocks(), 3);
        assert_visible_count(&h, 3);
    }

    /// A TID gives the key of the row its version belongs to: the current version's, an
    /// older version's (its key as it was when the row moved to another key), a deleted
    /// row's; and none for a TID with no tuple.
    #[test]
    fn key_at_answers_every_version() {
        let xids = Xids::new(10, |_| {});
        let v = Vis::new(&xids);
        let mut h = Heap::new(100);
        let mut mode = InsertMode::single();
        let a = h.insert(b"a", 100, 2, 0, &mut mode);
        let b = h.insert(b"b", 100, 2, 0, &mut mode);
        let (a2, hot) = h.update(b"a", b"a", 100, 2, true, &v);
        assert!(hot);
        let (c, _) = h.update(b"b", b"c", 100, 2, false, &v);
        h.delete(b"a", 2, &v);
        assert_eq!(h.key_at(a), Some(&b"a"[..]));
        assert_eq!(h.key_at(a2), Some(&b"a"[..]));
        assert_eq!(h.key_at(b), Some(&b"b"[..]));
        assert_eq!(h.key_at(c), Some(&b"c"[..]));
        assert_eq!(h.key_at((7, 1)), None);
        assert_eq!(h.key_at((0, 0)), None, "offset 0 is no line pointer's");
        assert_eq!(h.tid_of(b"b"), None);
        assert_eq!(h.tid_of(b"c"), Some(c));
        let got = h.keys_at(&[a, (7, 1), c]);
        assert_eq!(got, vec![(a, b"a".to_vec()), (c, b"c".to_vec())]);
        // Rows stored under new keys: every version follows its row.
        h.rekey(&[(b"a".to_vec(), b"x".to_vec()), (b"c".to_vec(), b"y".to_vec())]);
        assert_eq!(h.key_at(a), Some(&b"x"[..]));
        assert_eq!(h.key_at(c), Some(&b"y"[..]));
        assert_eq!(h.key_at(b), None, "a row not listed is forgotten");
    }

    /// A heap's size watch holds while inserts fit its pages and fails once one extends the
    /// heap, VACUUM truncates it, or the model goes.
    #[test]
    fn size_watch_follows_forks() {
        let mut h = Heap::new(100);
        // (Frozen inserts: the vm fork exists.)
        let mut mode = InsertMode { frozen: true, ..InsertMode::single() };
        h.insert(&[0], 100, 2, 0, &mut mode);
        let w = h.sizes.watch();
        let mut i = 1u32;
        while h.nblocks() == 1 {
            assert!(w.holds(), "no page added yet ({i} rows)");
            h.insert(&i.to_be_bytes(), 100, 2, 0, &mut mode);
            i += 1;
        }
        assert!(!w.holds());
        let w = h.sizes.watch();
        h.insert(&[9; 9], 100, 2, 0, &mut mode);
        assert!(w.holds());
        h.truncate_vm();
        assert!(!w.holds(), "the vm fork went");
        let w = h.sizes.watch();
        drop(h);
        assert!(!w.holds());
    }
}
