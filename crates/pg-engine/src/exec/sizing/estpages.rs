//! The pages of tables too big to model that updates changed, for what heap_update and an
//! on-access prune (heap_page_prune_opt) decide there: whether an update's new version stays
//! on its old one's page (a HOT update, unless an indexed column changed), goes to another
//! (n_tup_newpage_upd), and how many dead tuples a prune reclaims (n_dead_tup). One record for
//! every table of a database, keeping `PAGE_SLOTS` pages and `ROW_SLOTS` rows in sets of
//! `WAYS`: a page that isn't in it is taken as loaded (rows of the new version's size
//! up to the fillfactor), a row that isn't by where its estimate or its stored TID puts it.
//! Agent 331. Kept across a clean close with the kept models (`encode`, `decode`,
//! `kept::persist` / `kept::open`): after a crash it starts empty.

use super::{EstHeap, Tid};
use crate::catalog::{heapsim, relsize};
use crate::exec::fasthash::HashMap as FastMap;
use crate::txn::xids::Xids;

/// Pages the record keeps, for all tables (line pointer details allocated on demand).
const PAGE_SLOTS: usize = 1 << 14;

/// Updated rows whose newest version's page the record keeps (8 bytes each: 256 KiB).
const ROW_SLOTS: usize = 1 << 15;

/// Slots a page or row may take (a set: the least recently updated page, or a row's by its
/// hash, put out for a new one).
const WAYS: usize = 4;

/// `Record::encode`'s form (its first byte). (1: no `spill`, its pages entered from a guess
/// of rows like the new version, refused.)
const RECORD_VERSION: u8 = 3;
/// Version 2 kept counts of holes, insufficient to identify any particular free slot.
const COUNTS_ONLY: u8 = 2;

/// A page slot's bytes in `Record::encode`'s form.
const PAGE_BYTES: usize = 8 + 8 + 2 * 14;

/// `Record::decode`'s place in the bytes.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let c = *self.b.get(self.at)?;
            self.at += 1;
            v |= u64::from(c & 0x7f) << shift;
            if c < 0x80 {
                return Some(v);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
}

fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &c| (h ^ u64::from(c)).wrapping_mul(0x100_0000_01b3))
}

/// PD_PAGE_FULL, in `Page::lps`' top bit (a page has at most `MAX_HEAP_TUPLES` line pointers).
const FULL: u16 = 1 << 15;

/// A change to a line pointer, queued until the old version can be pruned.
/// A HOT update transfers the chain's root to its successor. A zero successor
/// ends the chain (a delete, a move, or a change to an indexed column).
#[derive(Clone, Copy)]
struct Change {
    xid: u64,
    old: u16,
    hot: u16,
    confirmed: bool,
}

impl Change {
    /// Share a single history lookup across adjacent changes whose
    /// writers all belong to the same committed interval.
    fn committed(&self, xids: &Xids, known: &mut std::ops::Range<u64>) -> bool {
        if self.confirmed {
            return true;
        }
        // An empty range at this xid also answers a repeated lookup.
        if self.xid != known.start && !known.contains(&self.xid) {
            *known = xids.committed_run(self.xid);
        }
        !known.is_empty()
    }
}

/// One-based line pointers on a kept page. A HOT member holds its root's
/// offset. Zero denotes an ordinary or unknown slot. Only UNUSED can be
/// allocated again. Losing the page loses holes, never the high water mark.
const DEAD: u16 = u16::MAX;
const UNUSED: u16 = u16::MAX - 1;
const SLOTS: usize = relsize::MAX_HEAP_TUPLES + 1;

#[derive(Clone)]
struct Lines {
    state: [u16; SLOTS],
    first: usize,
    pending: Vec<Change>,
}

impl Default for Lines {
    fn default() -> Self {
        Self { state: [0; SLOTS], first: SLOTS, pending: Vec::new() }
    }
}

impl Lines {
    fn prune(&mut self, horizon: u64, xids: &Xids) {
        // Replay in heap order even when writers acquired xids out of order.
        let n = self.pending.iter().position(|c| c.xid >= horizon).unwrap_or(self.pending.len());
        let mut known = 0..0;
        for c in self.pending.drain(..n) {
            if !c.committed(xids, &mut known) {
                continue;
            }
            let old = &mut self.state[c.old as usize];
            let root = match *old {
                DEAD | UNUSED => continue,
                0 => c.old,
                root => {
                    *old = UNUSED;
                    self.first = self.first.min(c.old as usize);
                    root
                }
            };
            if c.hot == 0 {
                self.state[root as usize] = DEAD;
            } else {
                self.state[c.hot as usize] = root;
            }
        }
    }
}

/// A page an update changed.
#[derive(Clone, Default)]
struct Page {
    /// Its table (0: the slot is empty) and block.
    table: u32,
    page: u32,
    /// pd_upper - pd_lower.
    free: u16,
    /// High water mark and PD_PAGE_FULL. Reusing an offset never changes the mark.
    lps: u16,
    lines: Option<Box<Lines>>,
    /// The versions updates left dead here before the last one, not pruned yet (`Dead`), and
    /// the last one's (a prune removes each group once its updaters are past every snapshot).
    older: Dead,
    last: Dead,
}

/// Dead versions of a page, by what a prune leaves of their line pointers (`Pruned`), their
/// bytes, and the newest of their updaters' xids.
#[derive(Clone, Copy, Default)]
struct Dead {
    redirect: u8,
    only: u8,
    dead: u8,
    chain: u8,
    bytes: u16,
    newest: u64,
}

impl Dead {
    fn any(&self) -> bool {
        (self.redirect | self.only | self.dead | self.chain) != 0
    }

    fn add(&mut self, d: &Dead) {
        self.redirect = self.redirect.saturating_add(d.redirect);
        self.only = self.only.saturating_add(d.only);
        self.dead = self.dead.saturating_add(d.dead);
        self.chain = self.chain.saturating_add(d.chain);
        self.bytes = self.bytes.saturating_add(d.bytes);
        self.newest = self.newest.max(d.newest);
    }
}

impl Page {
    fn items(&self) -> u16 {
        self.lps & !FULL
    }

    fn full(&self) -> bool {
        self.lps & FULL != 0
    }

    fn pending(&self) -> bool {
        self.older.any() || self.last.any()
    }

    // A later append can have filled the page since it entered the record.
    // Use the same free space as enter() will give prune_on.
    fn worth_pruning(&self, left: Option<(u16, u16)>, minfree: usize) -> bool {
        let free = left.filter(|&(items, _)| items > self.items()).map_or(self.free, |(_, room)| room);
        self.full() || (free as usize).saturating_sub(heapsim::ITEM_ID) < minfree
    }

    fn retire(&mut self, xid: u64, old: u16, hot: u16) {
        if old == 0 || old > self.items() || old as usize >= SLOTS {
            return;
        }
        let lines = self.lines.get_or_insert_with(Default::default);
        // Even repeated aborted writes must not grow the page without bound.
        if lines.pending.len() < relsize::MAX_HEAP_TUPLES {
            lines.pending.push(Change { xid, old, hot, confirmed: false });
        }
    }

    /// PageAddItemExtended takes the first unused slot before extending
    /// the line pointer array. A hole costs no additional ItemId.
    fn place(&mut self, size: usize) -> Option<Tid> {
        let need = size + heapsim::ITEM_ID;
        if need > self.free as usize {
            return None;
        }
        if let Some(lines) = &mut self.lines
            && lines.first < SLOTS
        {
            let at = lines.first;
            lines.state[at] = 0;
            lines.first = (at + 1..SLOTS).find(|&i| lines.state[i] == UNUSED).unwrap_or(SLOTS);
            self.free -= size as u16;
            return Some((self.page, at as u16));
        }
        if self.items() as usize >= relsize::MAX_HEAP_TUPLES {
            return None;
        }
        self.free -= need as u16;
        self.lps += 1;
        Some((self.page, self.items()))
    }

    /// The dead versions a prune at `horizon` removes, taken out of the page.
    fn prunable(&mut self, horizon: u64, xids: &Xids) -> Dead {
        if let Some(lines) = &mut self.lines {
            lines.prune(horizon, xids);
        }
        let mut out = Dead::default();
        for d in [&mut self.older, &mut self.last] {
            if d.any() && d.newest < horizon {
                out.add(d);
                *d = Dead::default();
            }
        }
        out
    }
}

/// What a prune leaves of a dead version's line pointer (`Page`), and what pg_stat counts
/// reclaimed (heap_page_prune_opt: deleted tuples less the new LP_DEAD items).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pruned {
    /// A HOT chain's root, the chain going on: a redirect (reclaimed).
    Redirect,
    /// A heap-only member, the chain going on: unused (reclaimed).
    Unused,
    /// A version moved off the page or whose indexed columns changed: LP_DEAD (not reclaimed:
    /// pg_stat counts it dead until a VACUUM).
    Dead,
    /// The heap-only newest version of a chain the row moved off the page from: unused, and
    /// the chain's root redirect LP_DEAD (one deleted, one new LP_DEAD: not reclaimed).
    Chain,
}

/// The database's record (`Models::pages`).
#[derive(Default)]
pub(in crate::exec) struct Record {
    /// In sets by (table, page) hashed; allocated by the first update past the model.
    pages: Vec<Page>,
    /// In sets by row (`key_hash`): its hash's high half (never 0), then the page of the row's newest
    /// version, the top bit set when that version is heap-only (a HOT update's).
    rows: Vec<u64>,
    /// By table: the kept pages its last VACUUM left room on, in page order, and the next one
    /// to look at (the free space map an update's new version finds a page in when its own
    /// page has no room).
    fsm: FastMap<u32, (Vec<u32>, usize)>,
    /// Pages the record put out for others (`page_slot`), by (table, page): their line
    /// pointers and free bytes then, which a page taken back starts from (else the versions
    /// the record put on it are forgotten, and one takes a line pointer they have).
    spill: FastMap<(u32, u32), (u16, u16)>,
}

/// The first slot of the set of `table`'s page `page`.
fn page_set(table: u32, page: u32) -> usize {
    let h = (u64::from(table) << 32 | u64::from(page)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 40) as usize & (PAGE_SLOTS - WAYS)
}

fn row_set(row: u64) -> usize {
    row as usize & (ROW_SLOTS - WAYS)
}

fn row_tag(row: u64) -> u64 {
    (row >> 32 | 1) << 32
}

impl Record {
    fn alloc(&mut self) {
        if self.pages.is_empty() {
            self.pages = vec![Page::default(); PAGE_SLOTS];
            self.rows = vec![0; ROW_SLOTS];
        }
    }

    /// The slot of `table`'s page `page`, when kept.
    fn page_at(&self, table: u32, page: u32) -> Option<usize> {
        let set = page_set(table, page);
        (set..set + WAYS).find(|&i| self.pages.get(i).is_some_and(|p| p.table == table && p.page == page))
    }

    /// A shared check before taking either write lock. Recheck the
    /// page's identity in prune_on in case another writer evicted it.
    pub(super) fn pending_at(&self, e: &EstHeap, table: u32, page: u32, minfree: usize) -> bool {
        self.page_at(table, page).is_some_and(|i| {
            let p = &self.pages[i];
            p.pending() && p.worth_pruning(e.page_left(page), minfree)
        })
    }

    /// The slot for `table`'s page `page`: its own, else an empty one of its set, else the
    /// one of the set updated least recently (its newest updater's xid the lowest), emptied.
    fn page_slot(&mut self, table: u32, page: u32) -> (usize, bool) {
        if let Some(i) = self.page_at(table, page) {
            return (i, true);
        }
        let set = page_set(table, page);
        let i = (set..set + WAYS).min_by_key(|&i| (self.pages[i].table != 0, self.pages[i].last.newest)).unwrap_or(set);
        let out = &self.pages[i];
        if out.table != 0 {
            self.spill.insert((out.table, out.page), (out.items(), out.free));
        }
        (i, false)
    }

    /// Slot `i` (`page_slot`'s, `kept`: already `table`'s page `page`) made right for an
    /// update or delete there. A page entering the record starts from what was last known of
    /// it: its line pointers and free bytes as the record put it out (`spill`), or as the page
    /// being filled left it (`left`: `EstHeap::page_left`), whichever has more line pointers
    /// (both only grow); with neither (past `LEFT_MAX`, or an estimate of its pages alone) as
    /// full, so that a new version goes to another page, where its line pointer is known,
    /// never to one a row of this page may have. A kept page takes the fill's when the fill
    /// left it with more line pointers than the record had: the record's were from while it
    /// was being filled.
    fn enter(&mut self, i: usize, kept: bool, table: u32, page: u32, left: Option<(u16, u16)>) {
        let spilled = if kept { None } else { self.spill.remove(&(table, page)) };
        let p = &mut self.pages[i];
        if !kept {
            let from = match (spilled, left) {
                (Some(s), Some(l)) => Some(if l.0 > s.0 { l } else { s }),
                (s, l) => s.or(l),
            };
            *p = match from {
                Some((items, free)) => Page { table, page, free, lps: items, ..Default::default() },
                None => Page { table, page, free: 0, lps: relsize::MAX_HEAP_TUPLES as u16 | FULL, ..Default::default() },
            };
        } else if let Some((items, free)) = left
            && items > p.items()
        {
            p.lps = items | (p.lps & FULL);
            p.free = free;
        }
    }

    /// The page and heap-only state of updated row `row`'s newest version, when kept.
    pub(super) fn row(&self, row: u64) -> Option<(u32, bool)> {
        let set = row_set(row);
        let e = *self.rows.get(set..set + WAYS)?.iter().find(|&&e| e & !0xffff_ffff == row_tag(row))?;
        Some(((e as u32) & 0x7fff_ffff, e as u32 & 0x8000_0000 != 0))
    }

    fn set_row(&mut self, row: u64, at: Option<(u32, bool)>) {
        let set = row_set(row);
        let Some(slots) = self.rows.get_mut(set..set + WAYS) else { return };
        let own = slots.iter().position(|&e| e & !0xffff_ffff == row_tag(row));
        match at {
            Some((page, only)) if page < 0x8000_0000 => {
                // (Its own slot, else an empty one, else one by its hash.)
                let i = own.or_else(|| slots.iter().position(|&e| e == 0)).unwrap_or((row >> 24) as usize % WAYS);
                slots[i] = row_tag(row) | u64::from(page) | if only { 0x8000_0000 } else { 0 };
            }
            // (Its place not known: its entry goes.)
            _ => {
                if let Some(i) = own {
                    slots[i] = 0;
                }
            }
        }
    }

    /// Updated row `row`'s new version went in at `at` (None: its place isn't known),
    /// heap-only or not.
    pub(super) fn row_moved(&mut self, row: u64, at: Option<Tid>, only: bool) {
        self.set_row(row, at.map(|t| (t.0, only)));
    }

    /// heap_page_prune_opt on the first read of a page. An unrecorded
    /// page has no known dead tuples. Don't evict another page for it.
    pub(super) fn prune_on(&mut self, e: &mut EstHeap, table: u32, page: u32, minfree: usize, xids: &Xids) -> u64 {
        let Some(i) = self.page_at(table, page) else { return 0 };
        self.enter(i, true, table, page, e.page_left(page));
        let p = &mut self.pages[i];
        if !p.worth_pruning(None, minfree) {
            return 0;
        }
        let d = p.prunable(xids.horizon(), xids);
        if d.any() {
            if !p.pending() {
                e.prune_pages = e.prune_pages.saturating_sub(1);
            }
            p.free = p.free.saturating_add(d.bytes);
            p.lps &= !FULL;
            if e.pages > 0 && page == e.fill {
                e.room = p.free as usize;
            } else if let Some(t) = e.tail.as_mut().filter(|t| t.page == page) {
                t.room = p.free as usize;
            }
        }
        u64::from(d.redirect) + u64::from(d.only)
    }

    /// Pages that could be pruned, for a full scan in workers and
    /// for restoring the scan hint after a clean close.
    pub(super) fn pending(&self, table: u32) -> impl Iterator<Item = u32> {
        self.pages.iter().filter(move |p| p.table == table && p.pending()).map(|p| p.page)
    }

    /// heap_update uses the space left by the scan that found the old
    /// tuple. It does not prune again as this UPDATE fills the page.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_on(&mut self, e: &mut EstHeap, table: u32, (page, off): Tid, row: u64, len: usize, xid: u64, hot: bool) -> Option<Tid> {
        self.alloc();
        let size = heapsim::maxalign(len);
        let fill = e.pages > 0 && page == e.fill;
        let tail = !fill && e.tail.as_ref().is_some_and(|t| t.page == page);
        let only = self.row(row).is_some_and(|(p, only)| p == page && only);
        let (i, kept) = self.page_slot(table, page);
        self.enter(i, kept, table, page, e.page_left(page));
        let p = &mut self.pages[i];
        e.prune_pages = e.prune_pages.saturating_add(usize::from(!p.pending()));
        // The fill and tail can have grown since the last update.
        if fill {
            p.lps = e.items | (p.lps & FULL);
            p.free = e.room as u16;
        } else if let Some(t) = e.tail.as_ref().filter(|_| tail) {
            p.lps = t.items | (p.lps & FULL);
            p.free = t.room as u16;
        }
        let tid = p.place(size);
        if tid.is_none() {
            p.lps |= FULL;
        }
        let stays = tid.is_some() && hot;
        p.retire(xid, off, tid.filter(|_| hot).map_or(0, |t| t.1));
        let kind = match (only, stays) {
            (true, true) => Pruned::Unused,
            (true, false) => Pruned::Chain,
            (false, true) => Pruned::Redirect,
            (false, false) => Pruned::Dead,
        };
        let last = std::mem::take(&mut p.last);
        p.older.add(&last);
        p.last = Dead {
            redirect: u8::from(kind == Pruned::Redirect),
            only: u8::from(kind == Pruned::Unused),
            dead: u8::from(kind == Pruned::Dead),
            chain: u8::from(kind == Pruned::Chain),
            bytes: size as u16,
            newest: xid,
        };
        if fill {
            (e.room, e.items) = (p.free as usize, p.items());
        } else if let Some(t) = e.tail.as_mut().filter(|_| tail) {
            (t.room, t.items) = (p.free as usize, p.items());
        }
        tid
    }

    /// heap_delete leaves the version dead until a later page read or
    /// VACUUM prunes it. Its line pointer stays LP_DEAD until VACUUM.
    /// `slot`: the previous deleted row's page slot, looked at first (the next row is likely on
    /// the same page); left at this one's.
    pub(super) fn deleted_on(&mut self, e: &mut EstHeap, table: u32, (page, off): Tid, len: usize, xid: u64, slot: &mut usize) {
        self.alloc();
        let size = heapsim::maxalign(len);
        let (i, kept) = match self.pages.get(*slot) {
            Some(p) if p.table == table && p.page == page => (*slot, true),
            _ => self.page_slot(table, page),
        };
        *slot = i;
        self.enter(i, kept, table, page, e.page_left(page));
        let p = &mut self.pages[i];
        e.prune_pages = e.prune_pages.saturating_add(usize::from(!p.pending()));
        p.retire(xid, off, 0);
        p.older.add(&Dead { dead: 1, bytes: size.min(u16::MAX as usize) as u16, newest: xid, ..Default::default() });
    }

    /// A VACUUMed page for an INSERT or an UPDATE that left its old
    /// page. UPDATE tries the fill and tail separately. INSERT can reuse
    /// their line pointers here and must update both copies of the page.
    pub(super) fn fsm_page(&mut self, e: &mut EstHeap, table: u32, len: usize, fillfactor: usize, old: Option<u32>) -> Option<Tid> {
        let (pages, at) = self.fsm.get_mut(&table)?;
        let size = heapsim::maxalign(len);
        let need = size + heapsim::ITEM_ID;
        let reserve = heapsim::BLCKSZ * (100 - fillfactor.min(100)) / 100;
        let owner = old.is_none().then(heapsim::session_key);
        let target = e.fsm_target.filter(|&(id, _)| Some(id) == owner).map(|(_, page)| page);
        // Keep the search cursor past a successful lookup. Repeated
        // inserts by this session try its cached page first. A new
        // search wraps once to find room on earlier pages.
        let start = (*at).min(pages.len());
        let wrap = if old.is_none() { start } else { 0 };
        let search = (start..pages.len()).chain(0..wrap).map(|i| (Some(i), pages[i]));
        for (index, page) in target.map(|p| (None, p)).into_iter().chain(search) {
            let set = page_set(table, page);
            let Some(p) = self.pages[set..set + WAYS].iter_mut().find(|p| p.table == table && p.page == page) else {
                continue;
            };
            let fill = e.pages > 0 && e.fill == page;
            let tail = e.tail.as_ref().is_some_and(|t| t.page == page);
            if old.is_some() && (old == Some(page) || fill || tail) {
                continue;
            }
            // Appends may have raised the line pointer count since
            // this page was last in use by the record.
            if let Some((items, room)) = e.page_left(page)
                && items > p.items()
            {
                p.lps = items | (p.lps & FULL);
                p.free = room;
            }
            if need + reserve <= p.free as usize && let Some(tid) = p.place(size) {
                if fill {
                    (e.items, e.room) = (p.items(), p.free as usize);
                } else if let Some(t) = e.tail.as_mut().filter(|t| t.page == page) {
                    (t.items, t.room) = (p.items(), p.free as usize);
                }
                if let Some(i) = index {
                    *at = i + usize::from(owner.is_some());
                }
                if let Some(id) = owner {
                    e.fsm_target = Some((id, page));
                }
                return Some(tid);
            }
        }
        *at = pages.len();
        e.fsm_target = None;
        None
    }

    /// A lazy VACUUM of `table`: the dead versions and line pointers it removes on its kept
    /// pages (versions of xids below `horizon`; their line pointers unused, a HOT chain root's
    /// left a redirect, their room free), and those pages with room as its free space map.
    /// Returns the pages with versions too recent to remove.
    pub(super) fn vacuumed(&mut self, table: u32, horizon: u64, xids: &Xids) -> Box<[u32]> {
        let mut pending = Vec::new();
        let mut fsm = Vec::new();
        for p in self.pages.iter_mut().filter(|p| p.table == table) {
            let d = p.prunable(horizon, xids);
            if p.pending() {
                pending.push(p.page);
            }
            p.free = p.free.saturating_add(d.bytes);
            if let Some(lines) = &mut p.lines {
                for (i, state) in lines.state.iter_mut().enumerate() {
                    if *state == DEAD {
                        *state = UNUSED;
                        lines.first = lines.first.min(i);
                    }
                }
            }
            p.lps &= !FULL;
            if p.free as usize > heapsim::ITEM_ID {
                fsm.push(p.page);
            }
        }
        fsm.sort_unstable();
        if fsm.is_empty() {
            self.fsm.remove(&table);
        } else {
            self.fsm.insert(table, (fsm, 0));
        }
        pending.sort_unstable();
        pending.into_boxed_slice()
    }

    /// The record as a clean close keeps it (`kept::persist`): None when nothing is in it.
    /// Its occupied page and row slots by position (a slot's set is by its hash), the free
    /// space maps, then an FNV-1a hash of what came before (a record that fails it isn't
    /// used); zstd-compressed.
    pub(super) fn encode(&self, xids: &Xids) -> Option<Vec<u8>> {
        if self.pages.is_empty() {
            return None;
        }
        let mut b = vec![RECORD_VERSION];
        let put = |b: &mut Vec<u8>, mut v: u64| {
            while v >= 0x80 {
                b.push(v as u8 | 0x80);
                v >>= 7;
            }
            b.push(v as u8);
        };
        let pages: Vec<(usize, &Page)> = self.pages.iter().enumerate().filter(|(_, p)| p.table != 0).collect();
        put(&mut b, pages.len() as u64);
        let mut prev = 0;
        let mut known = 0..0;
        for (i, p) in pages {
            put(&mut b, (i - prev) as u64);
            prev = i;
            for v in [p.table, p.page] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            // A clean reopen has no abort history. Keep pending offsets
            // only with positive commit evidence, still subject to the horizon.
            let state = p.lines.iter().flat_map(|l| l.state.iter().enumerate()).filter(|(_, s)| **s != 0);
            let pending: Vec<_> = p.lines.iter().flat_map(|l| &l.pending).filter(|c| c.committed(xids, &mut known)).collect();
            for v in [p.free, p.lps, state.clone().count() as u16, pending.len() as u16] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for d in [&p.older, &p.last] {
                b.extend_from_slice(&[d.redirect, d.only, d.dead, d.chain]);
                b.extend_from_slice(&d.bytes.to_le_bytes());
                b.extend_from_slice(&d.newest.to_le_bytes());
            }
            for (off, value) in state {
                b.extend_from_slice(&(off as u16).to_le_bytes());
                b.extend_from_slice(&value.to_le_bytes());
            }
            for c in pending {
                b.extend_from_slice(&c.old.to_le_bytes());
                b.extend_from_slice(&c.hot.to_le_bytes());
                put(&mut b, c.xid);
            }
        }
        let rows: Vec<(usize, u64)> = self.rows.iter().copied().enumerate().filter(|(_, r)| *r != 0).collect();
        put(&mut b, rows.len() as u64);
        let mut prev = 0;
        for (i, r) in rows {
            put(&mut b, (i - prev) as u64);
            prev = i;
            b.extend_from_slice(&r.to_le_bytes());
        }
        let mut fsm: Vec<(&u32, &(Vec<u32>, usize))> = self.fsm.iter().collect();
        fsm.sort_unstable_by_key(|(t, _)| **t);
        put(&mut b, fsm.len() as u64);
        for (t, (pages, at)) in fsm {
            b.extend_from_slice(&t.to_le_bytes());
            put(&mut b, *at as u64);
            put(&mut b, pages.len() as u64);
            let mut prev = 0u32;
            for &pg in pages {
                put(&mut b, u64::from(pg.wrapping_sub(prev)));
                prev = pg;
            }
        }
        let mut spill: Vec<(&(u32, u32), &(u16, u16))> = self.spill.iter().collect();
        spill.sort_unstable();
        put(&mut b, spill.len() as u64);
        for (&(t, pg), &(items, free)) in spill {
            b.extend_from_slice(&t.to_le_bytes());
            put(&mut b, u64::from(pg));
            put(&mut b, u64::from(items));
            put(&mut b, u64::from(free));
        }
        let h = fnv(&b);
        b.extend_from_slice(&h.to_le_bytes());
        let mut out = (b.len() as u64).to_le_bytes().to_vec();
        out.extend_from_slice(&zstd::bulk::compress(&b, 1).ok()?);
        Some(out)
    }

    /// A record `encode` made, or None when the bytes aren't one (another version, a hash
    /// that doesn't hold, a slot past the record's size).
    pub(super) fn decode(bytes: &[u8]) -> Option<Record> {
        let raw = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?) as usize;
        if raw > 64 << 20 {
            return None;
        }
        let b = zstd::bulk::decompress(&bytes[8..], raw).ok()?;
        let (body, h) = b.split_at(b.len().checked_sub(8)?);
        if fnv(body) != u64::from_le_bytes(h.try_into().ok()?) || !matches!(*body.first()?, RECORD_VERSION | COUNTS_ONLY) {
            return None;
        }
        let mut r = Reader { b: body, at: 1 };
        let mut rec = Record::default();
        rec.alloc();
        let mut slot = 0usize;
        for _ in 0..r.varint()? {
            slot = slot.checked_add(r.varint()? as usize)?;
            // (Table and page, 4 bytes each; free, lps, state and pending counts, 2 each; two `Dead`s of 14.)
            let f = r.take(PAGE_BYTES)?;
            let u32_at = |i: usize| u32::from_le_bytes(f[i..i + 4].try_into().unwrap());
            let u16_at = |i: usize| u16::from_le_bytes(f[i..i + 2].try_into().unwrap());
            let dead_at = |i: usize| Dead {
                redirect: f[i],
                only: f[i + 1],
                dead: f[i + 2],
                chain: f[i + 3],
                bytes: u16_at(i + 4),
                newest: u64::from_le_bytes(f[i + 6..i + 14].try_into().unwrap()),
            };
            let mut p = Page {
                table: u32_at(0),
                page: u32_at(4),
                free: u16_at(8),
                lps: u16_at(10),
                lines: None,
                older: dead_at(16),
                last: dead_at(30),
            };
            let items = p.items();
            if p.table == 0 || items as usize >= SLOTS {
                return None;
            }
            // Older caches still give a safe high water mark. Never
            // infer the position of a hole from their counts.
            let (states, pending) = (u16_at(12), u16_at(14));
            if body[0] == RECORD_VERSION && (states != 0 || pending != 0) {
                if states > items || pending as usize >= SLOTS {
                    return None;
                }
                let lines = p.lines.get_or_insert_with(Default::default);
                let read = |r: &mut Reader<'_>| Some(u16::from_le_bytes(r.take(2)?.try_into().ok()?));
                for _ in 0..states {
                    let (off, value) = (read(&mut r)?, read(&mut r)?);
                    if off == 0 || off > items || (value > items && !matches!(value, DEAD | UNUSED)) {
                        return None;
                    }
                    lines.state[off as usize] = value;
                    if value == UNUSED {
                        lines.first = lines.first.min(off as usize);
                    }
                }
                for _ in 0..pending {
                    let (old, hot) = (read(&mut r)?, read(&mut r)?);
                    if old == 0 || old > items || hot > items {
                        return None;
                    }
                    lines.pending.push(Change { old, hot, xid: r.varint()?, confirmed: true });
                }
            }
            *rec.pages.get_mut(slot)? = p;
        }
        let mut slot = 0usize;
        for _ in 0..r.varint()? {
            slot = slot.checked_add(r.varint()? as usize)?;
            let v = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
            *rec.rows.get_mut(slot)? = v;
        }
        for _ in 0..r.varint()? {
            let t = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
            let next = r.varint()? as usize;
            let len = r.varint()? as usize;
            if len > PAGE_SLOTS {
                return None;
            }
            let mut pages = Vec::with_capacity(len);
            let mut prev = 0u32;
            for _ in 0..len {
                prev = prev.wrapping_add(u32::try_from(r.varint()?).ok()?);
                pages.push(prev);
            }
            rec.fsm.insert(t, (pages, next));
        }
        for _ in 0..r.varint()? {
            let t = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
            let pg = u32::try_from(r.varint()?).ok()?;
            let items = u16::try_from(r.varint()?).ok()?;
            let free = u16::try_from(r.varint()?).ok()?;
            rec.spill.insert((t, pg), (items, free));
        }
        (r.at == body.len()).then_some(rec)
    }

    /// `table`'s pages are new files (a rewrite, TRUNCATE, DROP) or modelled again: nothing
    /// kept of them, nor of any row (the rows' entries don't say their table).
    pub(super) fn forget(&mut self, table: u32) {
        self.fsm.remove(&table);
        self.spill.retain(|k, _| k.0 != table);
        let mut had = false;
        for p in self.pages.iter_mut().filter(|p| p.table == table) {
            *p = Page::default();
            had = true;
        }
        if had {
            self.rows.fill(0);
        }
    }
}

/// Page state held by a rewrite. Save just this table's entries: the
/// shared slots may be reused by other tables before rollback.
#[derive(Default)]
pub(super) struct SavedPages {
    pages: Vec<Page>,
    rows: Vec<(u64, (u32, bool))>,
    fsm: Option<(Vec<u32>, usize)>,
    spill: Vec<(u32, (u16, u16))>,
}

impl Record {
    pub(super) fn take_table(&mut self, table: u32, heap: &EstHeap) -> SavedPages {
        let mut old = SavedPages { fsm: self.fsm.remove(&table), ..Default::default() };
        for p in self.pages.iter_mut().filter(|p| p.table == table) {
            old.pages.push(std::mem::take(p));
        }
        self.spill.retain(|&(t, pg), v| {
            if t == table {
                old.spill.push((pg, *v));
            }
            t != table
        });
        // Row slots don't carry table ids. Look up the hashes of this
        // heap's updated keys. Where the estimate lost its places, fall
        // back to forget's invalidation of the row cache.
        if heap.order == super::EstOrder::Unplaced {
            if !old.pages.is_empty() {
                self.rows.fill(0);
            }
        } else if !self.rows.is_empty() {
            for &h in heap.moved.keys() {
                if let Some(at) = self.row(h) {
                    old.rows.push((h, at));
                    self.set_row(h, None);
                }
            }
        }
        old
    }

    pub(super) fn restore_table(&mut self, table: u32, old: SavedPages) {
        self.forget(table);
        for p in old.pages {
            let (i, _) = self.page_slot(table, p.page);
            self.pages[i] = p;
        }
        self.spill.extend(old.spill.into_iter().map(|(pg, v)| ((table, pg), v)));
        if let Some(fsm) = old.fsm {
            self.fsm.insert(table, fsm);
        }
        for (row, at) in old.rows {
            self.set_row(row, Some(at));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_precheck_uses_the_current_fill_page() {
        let mut r = Record::default();
        let minfree = heapsim::prune_minfree(100);
        let mut e = EstHeap { pages: 1, items: 100, room: minfree + heapsim::ITEM_ID, ..Default::default() };
        r.deleted_on(&mut e, 16_384, (0, 1), 32, 10, &mut 0);
        assert!(!r.pending_at(&e, 16_384, 0, minfree));
        e.items += 1;
        e.room -= 36;
        assert!(r.pending_at(&e, 16_384, 0, minfree));
    }

    #[test]
    fn a_partial_prune_keeps_the_scan_hint() {
        let xids = Xids::new(10, |_| {});
        let mut r = Record::default();
        let mut e = EstHeap { pages: 1, items: 200, room: 400, ..Default::default() };
        let first = xids.assign();
        let mut slot = 0;
        r.deleted_on(&mut e, 16_384, (0, 1), 32, first, &mut slot);
        xids.finish(first, true);
        let second = xids.assign();
        assert_eq!(r.update_on(&mut e, 16_384, (0, 2), 42, 32, second, true), Some((0, 201)));
        let minfree = heapsim::prune_minfree(100);
        r.prune_on(&mut e, 16_384, 0, minfree, &xids);
        assert_eq!((e.room, e.prune_pages), (396, 1));
        xids.finish(second, true);
        assert_eq!(r.prune_on(&mut e, 16_384, 0, minfree, &xids), 1);
        assert_eq!((e.room, e.prune_pages), (428, 0));
    }

    /// A redirect survives on-access pruning. Its dead heap-only successor
    /// can be reused as soon as the last snapshot releases it.
    #[test]
    fn pruning_a_hot_chain_observes_the_horizon() {
        let xids = Xids::new(10, |_| {});
        let mut p = Page { table: 16_384, page: 0, lps: 4, free: 500, ..Default::default() };
        let xid = xids.assign();
        p.retire(xid, 1, 3);
        xids.finish(xid, true);
        let xid = xids.assign();
        p.retire(xid, 3, 4);
        xids.finish(xid, true);
        p.prunable(xid, &xids);
        assert_eq!(p.place(32), Some((0, 5)));
        p.prunable(xids.horizon(), &xids);
        assert_eq!(p.place(32), Some((0, 3)));
        assert_eq!(p.place(32), Some((0, 6)));
    }

    /// A kept record reads back as it was; a byte changed, the end cut off or another version
    /// gives none, so a torn or stale write starts the record empty.
    #[test]
    fn kept_record_round_trips_and_refuses_damage() {
        let mut r = Record::default();
        r.alloc();
        // (In their sets, as `page_slot` puts them: `page_at` looks there.)
        let (i, _) = r.page_slot(16_384, 307);
        r.pages[i] = Page { table: 16_384, page: 307, free: 120, lps: 66 | FULL, lines: None, older: Dead { dead: 1, bytes: 112, newest: 9, ..Default::default() }, last: Dead { redirect: 1, bytes: 112, newest: 12, ..Default::default() } };
        let (i, _) = r.page_slot(16_384, 1);
        r.pages[i] = Page { table: 16_384, page: 1, free: 8, lps: 65, ..Default::default() };
        r.rows[3] = row_tag(0xdead_beef_0000_0003) | 307;
        r.fsm.insert(16_384, (vec![1, 2, 307], 1));
        r.spill.insert((16_384, 9), (150, 40));
        let xids = Xids::new(10, |_| {});
        let b = r.encode(&xids).unwrap();
        let back = Record::decode(&b).unwrap();
        assert_eq!(back.encode(&xids).unwrap(), b);
        assert_eq!(back.row(0xdead_beef_0000_0003), Some((307, false)));
        assert_eq!(back.fsm.get(&16_384), Some(&(vec![1, 2, 307], 1)));
        assert_eq!(back.spill.get(&(16_384, 9)), Some(&(150, 40)));
        let i = back.page_at(16_384, 307).unwrap();
        assert_eq!((back.pages[i].free, back.pages[i].full(), back.pages[i].last.newest), (120, true, 12));
        // (Damaged: the compressed bytes, a byte of the record under the hash, the end.)
        for k in [9, b.len() / 2, b.len() - 1] {
            let mut d = b.clone();
            d[k] ^= 0x41;
            assert!(Record::decode(&d).is_none(), "byte {k} changed");
        }
        assert!(Record::decode(&b[..b.len() - 3]).is_none());
        assert!(Record::decode(&[]).is_none());
        assert!(Record::default().encode(&xids).is_none());
    }

    /// A page entering the record starts from its line pointers as the page being filled left
    /// it, or as the record put it out (whichever has more); a kept one takes the fill's when
    /// they are more; one of neither (past `LEFT_MAX`) is full, so an update's new version on
    /// it goes to another page: never a line pointer one of its rows may have.
    #[test]
    fn a_page_enters_from_what_was_known_of_it() {
        let mut r = Record::default();
        r.alloc();
        let at = |r: &Record, page| r.pages[r.page_at(16_384, page).unwrap()].clone();
        // (Left by the fill with 152 line pointers and 30 bytes.)
        let (i, kept) = r.page_slot(16_384, 6);
        r.enter(i, kept, 16_384, 6, Some((152, 30)));
        assert_eq!((at(&r, 6).items(), at(&r, 6).free, at(&r, 6).full()), (152, 30, false));
        // (Kept with fewer than the fill left it later: the fill's.)
        r.pages[i].lps = 140;
        let (i, kept) = r.page_slot(16_384, 6);
        r.enter(i, kept, 16_384, 6, Some((152, 30)));
        assert_eq!(at(&r, 6).items(), 152);
        // (Put out with 155, taken back: the 155.)
        r.pages[i].lps = 155;
        r.spill.insert((16_384, 6), (155, 12));
        r.pages[i] = Page::default();
        let (i, kept) = r.page_slot(16_384, 6);
        r.enter(i, kept, 16_384, 6, Some((152, 30)));
        assert_eq!((at(&r, 6).items(), at(&r, 6).free), (155, 12));
        assert!(r.spill.is_empty());
        // (A fifth page of one set puts out the one updated least recently, its line pointers
        // spilled: taken back, it starts from them.)
        // (A set page 6 isn't in: it would go first, never updated.)
        let set = (100..).map(|pg| page_set(16_384, pg)).find(|&s| s != page_set(16_384, 6)).unwrap();
        let same: Vec<u32> = (100..).filter(|&pg| page_set(16_384, pg) == set).take(5).collect();
        for (n, &pg) in same.iter().enumerate() {
            let (i, kept) = r.page_slot(16_384, pg);
            r.enter(i, kept, 16_384, pg, Some((100 + n as u16, 50)));
            r.pages[i].last.newest = n as u64 + 1;
        }
        assert_eq!(r.spill.get(&(16_384, same[0])), Some(&(100, 50)));
        let (i, kept) = r.page_slot(16_384, same[0]);
        r.enter(i, kept, 16_384, same[0], Some((90, 60)));
        assert_eq!(at(&r, same[0]).items(), 100);
        // (Nothing known: full.)
        let (i, kept) = r.page_slot(16_384, 1 << 22);
        r.enter(i, kept, 16_384, 1 << 22, None);
        let p = at(&r, 1 << 22);
        assert!(p.full() && p.free == 0 && p.items() as usize == relsize::MAX_HEAP_TUPLES, "{:?}", (p.items(), p.free));
    }
}
