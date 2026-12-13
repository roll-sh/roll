//! The pages of tables too big to model that updates changed, for what heap_update and an
//! on-access prune (heap_page_prune_opt) decide there: whether an update's new version stays
//! on its old one's page (a HOT update, unless an indexed column changed), goes to another
//! (n_tup_newpage_upd), and how many dead tuples a prune reclaims (n_dead_tup). One record for
//! every table of a database, of fixed size (`PAGE_SLOTS` pages, `ROW_SLOTS` rows, in sets of
//! `WAYS`): a page that isn't in it is taken as loaded (rows of the new version's size
//! up to the fillfactor), a row that isn't by where its estimate or its stored TID puts it.
//! Agent 331. Kept across a clean close with the kept models (`encode`, `decode`,
//! `kept::persist` / `kept::open`). After a crash it is rebuilt from what every commit wrote
//! of it: the slots it changed since the commit before (`take_part`, field by field against
//! what was last sent), carried in one estkeep record of the commit (`estkeep::take`), in one
//! sequence for the database, applied in that order over the last whole record written
//! (`encode_full`, when an estkeep fold would delete parts it doesn't cover) by `restore`.

use super::{EstHeap, Tid};
use crate::catalog::{heapsim, relsize};
use crate::exec::fasthash::HashMap as FastMap;

/// Pages the record keeps, for all tables (48 bytes each: 768 KiB).
const PAGE_SLOTS: usize = 1 << 14;

/// Updated rows whose newest version's page the record keeps (8 bytes each: 256 KiB).
const ROW_SLOTS: usize = 1 << 15;

/// Slots a page or row may take (a set: the least recently updated page, or a row's by its
/// hash, put out for a new one).
const WAYS: usize = 4;

/// `Record::encode`'s form (its first byte).
const RECORD_VERSION: u8 = 1;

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

/// A page an update changed.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Page {
    /// Its table (0: the slot is empty) and block.
    table: u32,
    page: u32,
    /// pd_upper - pd_lower.
    free: u16,
    /// Its line pointers (and PD_PAGE_FULL: `FULL`), the unused ones among them, and the
    /// LP_DEAD ones a prune left (a VACUUM frees them).
    lps: u16,
    unused: u16,
    lp_dead: u16,
    /// The versions updates left dead here before the last one, not pruned yet (`Dead`), and
    /// the last one's (a prune removes each group once its updaters are past every snapshot).
    older: Dead,
    last: Dead,
}

/// Dead versions of a page, by what a prune leaves of their line pointers (`Pruned`), their
/// bytes, and the newest of their updaters' xids.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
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
    /// A page not kept (or put out by another): as loaded, with rows of `need` bytes and their
    /// line pointers up to the fillfactor's `reserve`.
    fn loaded(table: u32, page: u32, need: usize, reserve: usize) -> Page {
        let n = ((heapsim::BLCKSZ - heapsim::PAGE_HEADER - reserve) / need).min(relsize::MAX_HEAP_TUPLES);
        Page { table, page, free: (heapsim::BLCKSZ - heapsim::PAGE_HEADER - n * need) as u16, lps: n as u16, ..Default::default() }
    }

    fn items(&self) -> u16 {
        self.lps & !FULL
    }

    fn full(&self) -> bool {
        self.lps & FULL != 0
    }

    /// The dead versions a prune at `horizon` removes, taken out of the page.
    fn prunable(&mut self, horizon: u64) -> Dead {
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
    /// What the commits wrote of it (`take_part`, `encode_full`).
    sent: Sent,
}

/// What changed since the last part (`take_part`), what the parts sent, and their sequence.
#[derive(Default)]
struct Sent {
    /// Each slot as last sent (allocated with the first part): a part writes the fields of a
    /// changed slot that differ from it.
    pages: Vec<Page>,
    rows: Vec<u64>,
    /// The slots changed since, once each (`page_bits`, `row_bits`); whether a free space map's
    /// pages did (`fsm`: all of them sent), or only where its next one is (`fsm_at`).
    dirty_pages: Vec<u32>,
    dirty_rows: Vec<u32>,
    page_bits: Vec<u64>,
    row_bits: Vec<u64>,
    fsm: bool,
    fsm_at: bool,
    /// Parts taken and their bytes, whole free space maps among them and theirs, whole records
    /// and theirs (the debug log at a clean close).
    stats: [u64; 6],
    /// The last part's seq, and the one the last whole record covers.
    seq: u64,
    full: u64,
}

impl Sent {
    fn page(&mut self, i: usize) {
        if self.page_bits.is_empty() {
            self.page_bits = vec![0; PAGE_SLOTS / 64];
            self.row_bits = vec![0; ROW_SLOTS / 64];
        }
        let (w, b) = (i / 64, 1u64 << (i % 64));
        if self.page_bits[w] & b == 0 {
            self.page_bits[w] |= b;
            self.dirty_pages.push(i as u32);
        }
    }

    fn row(&mut self, i: usize) {
        if self.row_bits.is_empty() {
            self.page_bits = vec![0; PAGE_SLOTS / 64];
            self.row_bits = vec![0; ROW_SLOTS / 64];
        }
        let (w, b) = (i / 64, 1u64 << (i % 64));
        if self.row_bits[w] & b == 0 {
            self.row_bits[w] |= b;
            self.dirty_rows.push(i as u32);
        }
    }
}

fn put_varint(b: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        b.push(v as u8 | 0x80);
        v >>= 7;
    }
    b.push(v as u8);
}

/// `d` in a part, its newest updater's xid as `base` less it, plus one (0: none, as an
/// empty one's): a part's are mostly its commit's own xid, a byte each.
fn put_dead(b: &mut Vec<u8>, d: &Dead, base: u64) {
    b.extend_from_slice(&[d.redirect, d.only, d.dead, d.chain]);
    put_varint(b, u64::from(d.bytes));
    put_varint(b, if d.newest == 0 { 0 } else { base - d.newest + 1 });
}

fn read_dead(r: &mut Reader, base: u64) -> Option<Dead> {
    let c = r.take(4)?;
    let bytes = u16::try_from(r.varint()?).ok()?;
    let newest = match r.varint()? {
        0 => 0,
        v => base.checked_sub(v - 1)?,
    };
    Some(Dead { redirect: c[0], only: c[1], dead: c[2], chain: c[3], bytes, newest })
}

/// The free space maps, by table, as `encode` writes them.
fn put_fsm(b: &mut Vec<u8>, fsm: &FastMap<u32, (Vec<u32>, usize)>) {
    let mut fsm: Vec<(&u32, &(Vec<u32>, usize))> = fsm.iter().collect();
    fsm.sort_unstable_by_key(|(t, _)| **t);
    put_varint(b, fsm.len() as u64);
    for (t, (pages, at)) in fsm {
        b.extend_from_slice(&t.to_le_bytes());
        put_varint(b, *at as u64);
        put_varint(b, pages.len() as u64);
        let mut prev = 0u32;
        for &pg in pages {
            put_varint(b, u64::from(pg.wrapping_sub(prev)));
            prev = pg;
        }
    }
}

fn read_fsm(r: &mut Reader) -> Option<FastMap<u32, (Vec<u32>, usize)>> {
    let mut fsm = FastMap::default();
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
        fsm.insert(t, (pages, next));
    }
    Some(fsm)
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

    /// The slot for `table`'s page `page`: its own, else an empty one of its set, else the
    /// one of the set updated least recently (its newest updater's xid the lowest), emptied.
    fn page_slot(&mut self, table: u32, page: u32) -> (usize, bool) {
        if let Some(i) = self.page_at(table, page) {
            return (i, true);
        }
        let set = page_set(table, page);
        let i = (set..set + WAYS).min_by_key(|&i| (self.pages[i].table != 0, self.pages[i].last.newest)).unwrap_or(set);
        (i, false)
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
                self.sent.row(set + i);
            }
            // (Its place not known: its entry goes.)
            _ => {
                if let Some(i) = own {
                    slots[i] = 0;
                    self.sent.row(set + i);
                }
            }
        }
    }

    /// Updated row `row`'s new version went in at `at` (None: its place isn't known),
    /// heap-only or not.
    pub(super) fn row_moved(&mut self, row: u64, at: Option<Tid>, only: bool) {
        self.set_row(row, at.map(|t| (t.0, only)));
    }

    /// heap_update of a row of `table` whose newest version is on `page` (`row`: its key's
    /// hash), its new version `len` bytes, by transaction `xid`; `hot`: no indexed column
    /// changes; versions dead to every snapshot are those of xids below `horizon`. First
    /// heap_page_prune_opt, as the update's read of the page runs it (a page marked full, or
    /// with less than its fillfactor's room or a tenth of a page free), then the new version
    /// stays on the page when it fits. (The new version's TID when it stays, the tuples the
    /// prune reclaimed.) The page being filled and the tail keep their room and line pointers
    /// in `e`, the rest here.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_on(&mut self, e: &mut EstHeap, table: u32, page: u32, row: u64, len: usize, fillfactor: usize, xid: u64, horizon: u64, hot: bool) -> (Option<Tid>, u64) {
        self.alloc();
        let size = heapsim::maxalign(len);
        let need = size + heapsim::ITEM_ID;
        let reserve = heapsim::BLCKSZ * (100 - fillfactor.min(100)) / 100;
        let minfree = reserve.max(heapsim::BLCKSZ / 10);
        let fill = e.pages > 0 && page == e.fill;
        let tail = !fill && e.tail.as_ref().is_some_and(|t| t.page == page);
        let only = self.row(row).is_some_and(|(p, only)| p == page && only);
        let (i, kept) = self.page_slot(table, page);
        self.sent.page(i);
        let p = &mut self.pages[i];
        if !kept {
            *p = Page::loaded(table, page, need, reserve);
        }
        let (mut free, mut lps) = if fill {
            (e.room, e.items)
        } else if let Some(t) = e.tail.as_ref().filter(|_| tail) {
            (t.room, t.items)
        } else {
            (p.free as usize, p.items())
        };
        let mut reclaimed = 0;
        let mut full = p.full();
        if full || free.saturating_sub(heapsim::ITEM_ID) < minfree {
            let d = p.prunable(horizon);
            if d.any() {
                free += d.bytes as usize;
                reclaimed = u64::from(d.redirect) + u64::from(d.only);
                p.unused += u16::from(d.only) + u16::from(d.chain);
                p.lp_dead += u16::from(d.dead) + u16::from(d.chain);
                full = false;
            }
        }
        let fits = need <= free && (p.unused > 0 || (lps as usize) < relsize::MAX_HEAP_TUPLES);
        let stays = fits && hot;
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
        let tid = if fits {
            if p.unused > 0 {
                p.unused -= 1;
                free -= size;
            } else {
                free -= need;
                lps += 1;
            }
            Some((page, lps))
        } else {
            full = true;
            None
        };
        if fill {
            (e.room, e.items) = (free, lps);
        } else if let Some(t) = e.tail.as_mut().filter(|_| tail) {
            (t.room, t.items) = (free, lps);
        }
        p.free = free.min(u16::MAX as usize) as u16;
        p.lps = lps | if full { FULL } else { 0 };
        (tid, reclaimed)
    }

    /// heap_delete of a version of `len` bytes of `table` on `page` (fillfactor `fillfactor`),
    /// by transaction `xid`: dead there until a prune at a horizon past `xid` (which an update's
    /// read of the page runs, `update_on`), its line pointer LP_DEAD then, as a version moved off
    /// the page, its room the page's again.
    /// `slot`: the previous deleted row's page slot, looked at first (the next row is likely on
    /// the same page); left at this one's.
    pub(super) fn deleted_on(&mut self, table: u32, page: u32, len: usize, fillfactor: usize, xid: u64, slot: &mut usize) {
        self.alloc();
        let size = heapsim::maxalign(len);
        let reserve = heapsim::BLCKSZ * (100 - fillfactor.min(100)) / 100;
        let (i, kept) = match self.pages.get(*slot) {
            Some(p) if p.table == table && p.page == page => (*slot, true),
            _ => self.page_slot(table, page),
        };
        *slot = i;
        self.sent.page(i);
        let p = &mut self.pages[i];
        if !kept {
            *p = Page::loaded(table, page, size + heapsim::ITEM_ID, reserve);
        }
        p.older.add(&Dead { dead: 1, bytes: size.min(u16::MAX as usize) as u16, newest: xid, ..Default::default() });
    }

    /// A page the free space map gives a new version of `len` bytes (fillfactor
    /// `fillfactor`) of `table` that its old one's page (`not`) had no room for: the next
    /// kept page its last VACUUM left room on that has room for it, as
    /// RelationGetBufferForTuple finds one (GetPageWithFreeSpace). Its TID there.
    pub(super) fn fsm_page(&mut self, e: &EstHeap, table: u32, len: usize, fillfactor: usize, not: u32) -> Option<Tid> {
        let (pages, at) = self.fsm.get_mut(&table)?;
        let size = heapsim::maxalign(len);
        let need = size + heapsim::ITEM_ID;
        let reserve = heapsim::BLCKSZ * (100 - fillfactor.min(100)) / 100;
        while let Some(&page) = pages.get(*at) {
            let set = page_set(table, page);
            let Some(i) = (set..set + WAYS).find(|&i| self.pages[i].table == table && self.pages[i].page == page) else {
                *at += 1;
                continue;
            };
            // (The map's next page moves on, or the page takes the version.)
            self.sent.fsm_at = true;
            let p = &mut self.pages[i];
            if page != not
                && (page != e.fill || e.pages == 0)
                && e.tail.as_ref().is_none_or(|t| t.page != page)
                && need + reserve <= p.free as usize
                && (p.unused > 0 || (p.items() as usize) < relsize::MAX_HEAP_TUPLES)
            {
                self.sent.page(i);
                if p.unused > 0 {
                    p.unused -= 1;
                    p.free -= size as u16;
                } else {
                    p.free -= need as u16;
                    p.lps += 1;
                }
                return Some((page, p.items()));
            }
            *at += 1;
        }
        None
    }

    /// A lazy VACUUM of `table`: the dead versions and line pointers it removes on its kept
    /// pages (versions of xids below `horizon`; their line pointers unused, a HOT chain root's
    /// left a redirect, their room free), and those pages with room as its free space map.
    pub(super) fn vacuumed(&mut self, table: u32, horizon: u64) {
        if self.pages.is_empty() {
            return;
        }
        let mut fsm = Vec::new();
        self.sent.fsm = true;
        for (i, p) in self.pages.iter_mut().enumerate().filter(|(_, p)| p.table == table) {
            self.sent.page(i);
            let d = p.prunable(horizon);
            p.free += d.bytes;
            p.unused += u16::from(d.only) + u16::from(d.dead) + 2 * u16::from(d.chain);
            p.unused += std::mem::take(&mut p.lp_dead);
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
    }

    /// The record as a clean close keeps it (`kept::persist`): None when nothing is in it.
    /// Its occupied page and row slots by position (a slot's set is by its hash), the free
    /// space maps, then an FNV-1a hash of what came before (a record that fails it isn't
    /// used); zstd-compressed.
    pub(super) fn encode(&self) -> Option<Vec<u8>> {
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
        for (i, p) in pages {
            put(&mut b, (i - prev) as u64);
            prev = i;
            for v in [p.table, p.page] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for v in [p.free, p.lps, p.unused, p.lp_dead] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for d in [&p.older, &p.last] {
                b.extend_from_slice(&[d.redirect, d.only, d.dead, d.chain]);
                b.extend_from_slice(&d.bytes.to_le_bytes());
                b.extend_from_slice(&d.newest.to_le_bytes());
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
        if fnv(body) != u64::from_le_bytes(h.try_into().ok()?) || body.first() != Some(&RECORD_VERSION) {
            return None;
        }
        let mut r = Reader { b: body, at: 1 };
        let mut rec = Record::default();
        rec.alloc();
        let mut slot = 0usize;
        for _ in 0..r.varint()? {
            slot = slot.checked_add(r.varint()? as usize)?;
            // (Table and page, 4 bytes each; free, lps, unused, lp_dead, 2 each; two `Dead`s of 14.)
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
            let p = Page {
                table: u32_at(0),
                page: u32_at(4),
                free: u16_at(8),
                lps: u16_at(10),
                unused: u16_at(12),
                lp_dead: u16_at(14),
                older: dead_at(16),
                last: dead_at(30),
            };
            if p.table == 0 {
                return None;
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
        (r.at == body.len()).then_some(rec)
    }

    /// `table`'s pages are new files (a rewrite, TRUNCATE, DROP) or modelled again: nothing
    /// kept of them, nor of any row (the rows' entries don't say their table).
    pub(super) fn forget(&mut self, table: u32) {
        if self.fsm.remove(&table).is_some() {
            self.sent.fsm = true;
        }
        let mut had = false;
        for (i, p) in self.pages.iter_mut().enumerate().filter(|(_, p)| p.table == table) {
            *p = Page::default();
            self.sent.page(i);
            had = true;
        }
        if had {
            for (i, r) in self.rows.iter_mut().enumerate().filter(|(_, r)| **r != 0) {
                *r = 0;
                self.sent.row(i);
            }
        }
    }

    /// What changed since the last part, as the next part of the record's sequence (None:
    /// nothing did): its seq, each changed page slot's position and the fields of it that
    /// differ from what was last sent (a mask, then those fields), each changed row slot's
    /// position and entry, and the free space maps when one changed. Fields are written as they
    /// are now, so a part applied over a record that already has them changes nothing.
    pub(super) fn take_part(&mut self) -> Option<(u64, Vec<u8>)> {
        let s = &mut self.sent;
        if s.dirty_pages.is_empty() && s.dirty_rows.is_empty() && !s.fsm && !s.fsm_at {
            return None;
        }
        if s.pages.len() != self.pages.len() {
            s.pages = vec![Page::default(); self.pages.len()];
            s.rows = vec![0; self.rows.len()];
        }
        s.seq += 1;
        let mut b = Vec::with_capacity(16 + s.dirty_pages.len() * 24 + s.dirty_rows.len() * 11);
        put_varint(&mut b, s.seq);
        for &i in &s.dirty_pages {
            s.page_bits[i as usize / 64] = 0;
        }
        for &i in &s.dirty_rows {
            s.row_bits[i as usize / 64] = 0;
        }
        let pages: Vec<u32> = s.dirty_pages.drain(..).filter(|&i| self.pages[i as usize] != s.pages[i as usize]).collect();
        // (The newest xid of the changed pages' dead tuples, theirs written against it.)
        let base = pages.iter().map(|&i| &self.pages[i as usize]).flat_map(|p| [p.older.newest, p.last.newest]).max().unwrap_or(0);
        put_varint(&mut b, base);
        put_varint(&mut b, pages.len() as u64);
        for i in pages {
            let (p, was) = (self.pages[i as usize], s.pages[i as usize]);
            put_varint(&mut b, u64::from(i));
            let mask = u8::from(p.table != was.table)
                | u8::from(p.page != was.page) << 1
                | u8::from(p.free != was.free) << 2
                | u8::from(p.lps != was.lps) << 3
                | u8::from(p.unused != was.unused) << 4
                | u8::from(p.lp_dead != was.lp_dead) << 5
                | u8::from(p.older != was.older) << 6
                | u8::from(p.last != was.last) << 7;
            b.push(mask);
            for (bit, v) in [(0, u64::from(p.table)), (1, u64::from(p.page)), (2, u64::from(p.free)), (3, u64::from(p.lps)), (4, u64::from(p.unused)), (5, u64::from(p.lp_dead))] {
                if mask & (1 << bit) != 0 {
                    put_varint(&mut b, v);
                }
            }
            if mask & (1 << 6) != 0 {
                put_dead(&mut b, &p.older, base);
            }
            if mask & (1 << 7) != 0 {
                put_dead(&mut b, &p.last, base);
            }
            s.pages[i as usize] = p;
        }
        let rows: Vec<u32> = s.dirty_rows.drain(..).filter(|&i| self.rows[i as usize] != s.rows[i as usize]).collect();
        put_varint(&mut b, rows.len() as u64);
        // (A slot: its row's tag, 4 bytes, then its page and heap-only bit, a varint: 0, an
        // emptied slot, alone.)
        for i in rows {
            put_varint(&mut b, u64::from(i));
            let v = self.rows[i as usize];
            match v {
                0 => b.push(0),
                _ => {
                    put_varint(&mut b, ((v & 0x7fff_ffff) << 1 | (v >> 31 & 1)) + 1);
                    b.extend_from_slice(&((v >> 32) as u32).to_le_bytes());
                }
            }
            s.rows[i as usize] = v;
        }
        // (The free space maps: 1, whole; 2, where each one's next page is, theirs alone
        // changed since; 0, neither.)
        let at = std::mem::take(&mut s.fsm_at);
        if std::mem::take(&mut s.fsm) {
            b.push(1);
            let n = b.len();
            put_fsm(&mut b, &self.fsm);
            s.stats[2] += 1;
            s.stats[3] += (b.len() - n) as u64;
        } else if at {
            b.push(2);
            let mut fsm: Vec<(u32, usize)> = self.fsm.iter().map(|(&t, &(_, at))| (t, at)).collect();
            fsm.sort_unstable();
            put_varint(&mut b, fsm.len() as u64);
            for (t, at) in fsm {
                b.extend_from_slice(&t.to_le_bytes());
                put_varint(&mut b, at as u64);
            }
        } else {
            b.push(0);
        }
        s.stats[0] += 1;
        s.stats[1] += b.len() as u64;
        Some((s.seq, b))
    }

    /// A record restored from a clean close's (`decode`): its sequence goes on from `last`, as
    /// `restore`'s does.
    pub(super) fn continue_from(&mut self, last: u64) {
        self.sent = Sent { seq: last, full: last, ..Default::default() };
    }

    /// Part `b` (`take_part`) applied, when it is the next of the sequence (its seq the last
    /// one's next). None: it isn't, or the bytes aren't a part.
    fn apply_part(&mut self, b: &[u8]) -> Option<()> {
        self.alloc();
        let s = &mut self.sent;
        if s.pages.len() != self.pages.len() {
            s.pages = self.pages.clone();
            s.rows = self.rows.clone();
        }
        let mut r = Reader { b, at: 0 };
        if r.varint()? != s.seq + 1 {
            return None;
        }
        let base = r.varint()?;
        for _ in 0..r.varint()? {
            let i = usize::try_from(r.varint()?).ok()?;
            let mut p = *self.pages.get(i)?;
            let mask = *r.take(1)?.first()?;
            let field = |bit: u8, r: &mut Reader| -> Option<Option<u64>> { Some(if mask & (1 << bit) != 0 { Some(r.varint()?) } else { None }) };
            if let Some(v) = field(0, &mut r)? {
                p.table = u32::try_from(v).ok()?;
            }
            if let Some(v) = field(1, &mut r)? {
                p.page = u32::try_from(v).ok()?;
            }
            if let Some(v) = field(2, &mut r)? {
                p.free = u16::try_from(v).ok()?;
            }
            if let Some(v) = field(3, &mut r)? {
                p.lps = u16::try_from(v).ok()?;
            }
            if let Some(v) = field(4, &mut r)? {
                p.unused = u16::try_from(v).ok()?;
            }
            if let Some(v) = field(5, &mut r)? {
                p.lp_dead = u16::try_from(v).ok()?;
            }
            if mask & (1 << 6) != 0 {
                p.older = read_dead(&mut r, base)?;
            }
            if mask & (1 << 7) != 0 {
                p.last = read_dead(&mut r, base)?;
            }
            self.pages[i] = p;
            s.pages[i] = p;
        }
        for _ in 0..r.varint()? {
            let i = usize::try_from(r.varint()?).ok()?;
            let v = match r.varint()? {
                0 => 0,
                low => {
                    let low = low - 1;
                    let low = (low >> 1) | (low & 1) << 31;
                    u64::from(u32::from_le_bytes(r.take(4)?.try_into().ok()?)) << 32 | low
                }
            };
            *self.rows.get_mut(i)? = v;
            s.rows[i] = v;
        }
        match *r.take(1)?.first()? {
            0 => {}
            1 => self.fsm = read_fsm(&mut r)?,
            2 => {
                for _ in 0..r.varint()? {
                    let t = u32::from_le_bytes(r.take(4)?.try_into().ok()?);
                    let at = usize::try_from(r.varint()?).ok()?;
                    let e = self.fsm.get_mut(&t)?;
                    if at > e.0.len() {
                        return None;
                    }
                    e.1 = at;
                }
            }
            _ => return None,
        }
        s.seq += 1;
        (r.at == b.len()).then_some(())
    }

    /// Whether the last whole record (`encode_full`) covers the parts up to `seq`: a commit
    /// that deletes estkeep records holding parts it doesn't cover writes one first.
    pub(super) fn covers(&self, seq: u64) -> bool {
        seq <= self.sent.full
    }

    /// The whole record as the sequence has it now, for the database's key of it: the last
    /// part's seq it covers, then `encode`'s bytes (none when the record is empty).
    pub(super) fn encode_full(&mut self) -> Vec<u8> {
        self.sent.full = self.sent.seq;
        let mut out = self.sent.seq.to_le_bytes().to_vec();
        out.extend(self.encode().unwrap_or_default());
        self.sent.stats[4] += 1;
        self.sent.stats[5] += out.len() as u64;
        out
    }

    /// Parts taken and their bytes, whole free space maps among them and theirs, whole records
    /// written and theirs, since the open.
    pub(super) fn stats(&self) -> [u64; 6] {
        self.sent.stats
    }

    /// The record rebuilt after a crash: whole record `full` (`encode_full`; None: none was
    /// written), then the parts `parts` (seq, bytes) after it, in their sequence. Empty when the
    /// whole record or a part isn't one, or a part is missing from the sequence. Its sequence
    /// goes on from `last`, the highest seq any record holds, covered by the whole record
    /// written at the open (`kept::open`).
    pub(super) fn restore(full: Option<&[u8]>, mut parts: Vec<(u64, Vec<u8>)>, last: u64) -> Record {
        let rebuilt = (|| {
            let mut rec = match full {
                Some(b) => {
                    let seq = u64::from_le_bytes(b.get(..8)?.try_into().ok()?);
                    let mut rec = if b.len() == 8 { Record::default() } else { Record::decode(&b[8..])? };
                    rec.sent.seq = seq;
                    rec
                }
                None => Record::default(),
            };
            parts.retain(|p| p.0 > rec.sent.seq);
            parts.sort_unstable_by_key(|p| p.0);
            for (_, b) in &parts {
                rec.apply_part(b)?;
            }
            Some(rec)
        })();
        let mut rec = rebuilt.unwrap_or_default();
        rec.sent = Sent { seq: last, full: last, ..Default::default() };
        rec
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kept record reads back as it was; a byte changed, the end cut off or another version
    /// gives none, so a torn or stale write starts the record empty.
    #[test]
    fn kept_record_round_trips_and_refuses_damage() {
        let mut r = Record::default();
        r.alloc();
        // (In their sets, as `page_slot` puts them: `page_at` looks there.)
        let (i, _) = r.page_slot(16_384, 307);
        r.pages[i] = Page { table: 16_384, page: 307, free: 120, lps: 66 | FULL, unused: 1, lp_dead: 2, older: Dead { dead: 1, bytes: 112, newest: 9, ..Default::default() }, last: Dead { redirect: 1, bytes: 112, newest: 12, ..Default::default() } };
        let (i, _) = r.page_slot(16_384, 1);
        r.pages[i] = Page { table: 16_384, page: 1, free: 8, lps: 65, ..Default::default() };
        r.rows[3] = row_tag(0xdead_beef_0000_0003) | 307;
        r.fsm.insert(16_384, (vec![1, 2, 307], 1));
        let b = r.encode().unwrap();
        let back = Record::decode(&b).unwrap();
        assert_eq!(back.encode().unwrap(), b);
        assert_eq!(back.row(0xdead_beef_0000_0003), Some((307, false)));
        assert_eq!(back.fsm.get(&16_384), Some(&(vec![1, 2, 307], 1)));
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
        assert!(Record::default().encode().is_none());
    }
}
