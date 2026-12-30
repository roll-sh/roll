//! InnoDB's locks, in memory: a database has one owner.
//!
//! What they do is written down in MySQL's reference manual ("InnoDB Locking") and, where that is
//! silent, was asked of a real server: tests/locks/recorded.txt.
//!
//! - **Row** locks are on keys, whether or not a row is there: shared or exclusive. A change is
//!   an exclusive lock whose row says who writes it, so that others find rows that aren't
//!   committed yet.
//! - **Range** locks are what a next-key or gap lock is here: a stretch of keys in which nobody
//!   else may insert, and whose records are locked in its mode. A scan's locks melt into one
//!   stretch, however long it is. A stretch never holds another transaction's record: a gap is
//!   only locked up to the next record, committed or not.
//! - An **insert** waits for others' stretches around its key, and for others' locks on it.
//! - Who waits, waits for those that hold what it wants, and for those who asked before it, unless
//!   it holds a lock on the row already. A waiting insert is in nobody's way. A wait that closes a
//!   circle ends at once: the transaction in it with the fewest changes and locks loses, the one
//!   that asked last if equal. Only a new wait can close one, so circles are looked for then, among those
//!   who wait for whom at that moment.
//!
//! A scan reads rows, which takes time, and then locks. What it relies on is checked again in the
//! step that gives the lock: that nobody else has written a key it believes is free ([`Free`]), and
//! that nothing was committed there since it read ([`Ask::relies_on`]; a transaction's rows are
//! committed before its locks go, so one of the two sees it).

use crate::room::{Counted, Grow, Room};
use crate::writes::PART;
use crate::{LockMode, TableLock};
use bytes::Bytes;
use hashbrown::{HashMap, HashSet};
use smallvec::SmallVec;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound;
use tokio::sync::oneshot;

pub type TxId = u64;

/// Just before a key (false), or just after it.
pub type Cut = (Bytes, bool);

/// Keys (from, to) the asker found no row in. If another transaction has written one there, the
/// answer is [`Answer::Theirs`]: the first, or the `last`.
#[derive(Clone, Debug)]
pub struct Free {
    pub from: Bytes,
    pub to: Bytes,
    pub last: bool,
}

#[derive(Clone, Debug)]
pub enum Ask {
    /// `gap`: a stretch around the row too, from before it (or from the last key there that another
    /// transaction has written) to just after it, or for a scan that comes from above to where
    /// that stands. `write`: the row is about to change.
    Row { key: Bytes, mode: LockMode, gap: Option<(Cut, Cut)>, write: bool, free: Option<Free> },
    /// No row: only that `free` is, and the gap `from` there `to` the next row, or up to the first
    /// key after `free` that another transaction has written. Nobody is ever in the way.
    Gap { free: Free, from: Option<Cut>, to: Bytes, mode: LockMode },
    Insert { key: Bytes },
    Table { id: u64, mode: TableLock },
}

impl Ask {
    /// The keys (from, to) that were read, and found empty.
    pub fn relies_on(&self) -> [Option<(Bytes, Bytes)>; 2] {
        let start = |(key, past): &Cut| if *past { crate::after(key) } else { key.clone() };
        let whole = |f: &Free| (f.from.clone(), f.to.clone());
        match self {
            Ask::Row { key, gap, free, .. } => [gap.as_ref().map(|g| (start(&g.0), key.clone())), free.as_ref().map(whole)],
            Ask::Gap { from: Some(from), to, .. } => [Some((start(from), to.clone())), None],
            Ask::Gap { free, .. } => [Some(whole(free)), None],
            _ => [None, None],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `new`: the transaction held nothing there before.
    Granted { new: bool },
    Deadlock,
    /// The database is gone.
    Gone,
}

pub enum Answer {
    Now(Verdict),
    /// Somebody has it, and waiting wasn't wanted.
    Locked,
    TooMany,
    /// There's no room for one more in the database's part of the memory.
    NoMemory(budget::Full),
    /// Another transaction has written this key, which was believed to be free.
    Theirs(Bytes),
    /// Transactions have rows on disk: look there, and ask again.
    Again,
    Wait(oneshot::Receiver<Verdict>),
}

#[derive(Default)]
struct Row {
    /// And how many of its reads asked for it and haven't let go ([`Locks::unlock`]).
    holders: SmallVec<[(TxId, LockMode, u32); 1]>,
    writer: Option<TxId>,
    queue: VecDeque<u64>,
}

#[derive(Default)]
struct Table {
    holders: Vec<(TxId, TableLock)>,
    queue: VecDeque<u64>,
}

#[derive(Default)]
struct Owner {
    rows: Vec<Bytes>,
    /// Stretches from → to, not touching each other: shared, exclusive.
    ranges: [BTreeMap<Cut, Cut>; 2],
    tables: Vec<u64>,
    /// Rows changed: what a deadlock weighs.
    changes: u64,
    waiting: Option<u64>,
}

struct Wait {
    tx: TxId,
    ask: Ask,
    tell: oneshot::Sender<Verdict>,
}

#[derive(Clone, Debug, Default)]
struct Blocked {
    /// The last one that asked before, for something that can't be had together.
    behind: Option<TxId>,
    holders: SmallVec<[TxId; 2]>,
}

impl Blocked {
    fn is_free(&self) -> bool {
        self.behind.is_none() && self.holders.is_empty()
    }

    fn by(&mut self, tx: TxId) {
        if !self.holders.contains(&tx) {
            self.holders.push(tx);
        }
    }
}

pub struct Locks {
    rows: BTreeMap<Bytes, Row>,
    tables: HashMap<u64, Table>,
    owners: HashMap<TxId, Owner>,
    /// The owners that have ranges.
    rangers: Vec<TxId>,
    waits: BTreeMap<u64, Wait>,
    /// Waits for a row with a gap.
    gap_waits: usize,
    next_wait: u64,
    /// The waits to look at again when a transaction lets go.
    blocked_on: HashMap<TxId, Vec<u64>>,
    /// Bytes of the row locks and stretches held by all, and how many there may be.
    held: usize,
    max_held: usize,
    /// They are counted in the database's memory too.
    pub room: Option<Room>,
    counted: Counted,
    gone: bool,
    /// Transactions some of whose written rows are only on disk ([`Locks::forget_written`]).
    spilled: Vec<TxId>,
    /// Counts what `spilled` didn't say before.
    spills: u64,
}

/// What a lock takes in memory beside its key.
const ROW: usize = 150;
const STRETCH: usize = 200;

fn row_bytes(key: &Bytes) -> usize {
    key.len() + ROW
}

fn stretch_bytes(from: &Cut, to: &Cut) -> usize {
    from.0.len() + to.0.len() + STRETCH
}

fn row_conflict(a: LockMode, b: LockMode) -> bool {
    a == LockMode::Exclusive || b == LockMode::Exclusive
}

fn table_conflict(a: TableLock, b: TableLock) -> bool {
    use TableLock::*;
    matches!((a, b), (Exclusive, _) | (_, Exclusive) | (Shared, IntentionExclusive) | (IntentionExclusive, Shared))
}

fn covers(ranges: &BTreeMap<Cut, Cut>, key: &Bytes) -> bool {
    let before = (key.clone(), false);
    ranges.range(..=before).next_back().is_some_and(|(_, to)| *to >= (key.clone(), true))
}

impl Owner {
    /// The strongest lock it has on `key`; the row's own entry aside.
    fn range_mode(&self, key: &Bytes) -> Option<LockMode> {
        if !self.ranges[1].is_empty() && covers(&self.ranges[1], key) {
            Some(LockMode::Exclusive)
        } else if !self.ranges[0].is_empty() && covers(&self.ranges[0], key) {
            Some(LockMode::Shared)
        } else {
            None
        }
    }
}

impl Locks {
    pub fn new(max_held: usize) -> Self {
        Self {
            rows: BTreeMap::new(),
            tables: HashMap::new(),
            owners: HashMap::new(),
            rangers: Vec::new(),
            waits: BTreeMap::new(),
            gap_waits: 0,
            next_wait: 1,
            blocked_on: HashMap::new(),
            held: 0,
            max_held,
            room: None,
            counted: Counted::default(),
            gone: false,
            spilled: Vec::new(),
            spills: 0,
        }
    }

    /// The others that have rows on disk, and a number to hand to [`Locks::ask`].
    pub fn spillers(&self, tx: TxId) -> (u64, Vec<TxId>) {
        (self.spills, self.spilled.iter().copied().filter(|t| *t != tx).collect())
    }

    /// Ask for a lock. Not `wait`: answer [`Answer::Locked`] instead of waiting. `spills`: what
    /// [`Locks::spillers`] said when the rows others have on disk were looked at, if they were.
    pub fn ask(&mut self, tx: TxId, mut ask: Ask, wait: bool, spills: Option<u64>, by: Option<&Grow>) -> Answer {
        if self.gone {
            return Answer::Now(Verdict::Gone);
        }
        if !matches!(ask, Ask::Table { .. }) {
            if spills != Some(self.spills) && self.spilled.iter().any(|t| *t != tx) {
                return Answer::Again;
            }
            // (More than one lock takes.)
            if self.held >= self.max_held {
                return Answer::TooMany;
            }
            if let Err(full) = self.counted.grow(self.room.as_ref(), by, self.held + 4096) {
                return Answer::NoMemory(full);
            }
        }
        if let Ask::Row { free: Some(f), .. } | Ask::Gap { free: f, .. } = &ask
            && let Some(theirs) = self.written_between(tx, &f.from, &f.to, f.last)
        {
            return Answer::Theirs(theirs);
        }
        match &mut ask {
            Ask::Gap { free, from, to, mode } => {
                if let Some(from) = from.take() {
                    let to = self.written_between(tx, &free.to, to, false).unwrap_or_else(|| to.clone());
                    let from = self.clip(tx, from, &free.from);
                    self.add_range(tx, from, (to, false), *mode);
                }
                return Answer::Now(Verdict::Granted { new: true });
            }
            Ask::Row { key, gap, .. } => *gap = gap.take().map(|(from, to)| (self.clip(tx, from, key), to)),
            _ => {}
        }
        let seq = self.next_wait;
        let blocked = self.blocked(tx, &ask, seq);
        if blocked.is_free() {
            return Answer::Now(Verdict::Granted { new: self.grant(tx, &ask) });
        }
        if !wait {
            return Answer::Locked;
        }
        self.next_wait += 1;
        let (tell, told) = oneshot::channel();
        match &ask {
            Ask::Table { id, .. } => self.tables.entry(*id).or_default().queue.push_back(seq),
            Ask::Insert { key } | Ask::Row { key, .. } => self.rows.entry(key.clone()).or_default().queue.push_back(seq),
            Ask::Gap { .. } => {}
        }
        self.gap_waits += usize::from(matches!(ask, Ask::Row { gap: Some(_), .. }));
        self.register(seq, &blocked);
        self.waits.insert(seq, Wait { tx, ask, tell });
        self.owners.entry(tx).or_default().waiting = Some(seq);
        if self.break_circles(tx) {
            self.unwait(tx);
            return Answer::Now(Verdict::Deadlock);
        }
        Answer::Wait(told)
    }

    /// A gap from `from` to `key`, without what lies before the last key in it that another
    /// transaction has written.
    fn clip(&self, tx: TxId, from: Cut, key: &[u8]) -> Cut {
        self.written_between(tx, &from.0, key, true).map_or(from, |k| (k, true))
    }

    fn register(&mut self, seq: u64, b: &Blocked) {
        // Who is behind another has nothing to hope for before that one is through.
        // (It may be under one of them from the last time.)
        let mut under = |tx: TxId| {
            let seqs = self.blocked_on.entry(tx).or_default();
            if seqs.last() != Some(&seq) {
                seqs.push(seq);
            }
        };
        match b.behind {
            Some(tx) => under(tx),
            None => b.holders.iter().for_each(|tx| under(*tx)),
        }
    }

    /// Who is in the way of `ask`, among the holders and those that asked before `seq`.
    fn blocked(&self, tx: TxId, ask: &Ask, seq: u64) -> Blocked {
        let mut out = Blocked::default();
        let (key, mode, insert) = match ask {
            Ask::Table { id, mode } => {
                let Some(t) = self.tables.get(id) else { return out };
                if t.holders.contains(&(tx, *mode)) {
                    return out;
                }
                t.holders.iter().filter(|h| h.0 != tx && table_conflict(h.1, *mode)).for_each(|h| out.by(h.0));
                if !t.holders.iter().any(|h| h.0 == tx) {
                    out.behind = t.queue.iter().rev().filter(|s| **s < seq).find_map(|s| {
                        let w = &self.waits[s];
                        matches!(&w.ask, Ask::Table { mode: m, .. } if w.tx != tx && table_conflict(*m, *mode)).then_some(w.tx)
                    });
                }
                return out;
            }
            Ask::Gap { .. } => return out,
            Ask::Row { key, mode, .. } => (key, *mode, false),
            Ask::Insert { key } => (key, LockMode::Exclusive, true),
        };
        let row = self.rows.get(key);
        // Its own row, deleted before: no gap is entered.
        if insert && row.is_some_and(|r| r.writer == Some(tx)) {
            return out;
        }
        let held = row.and_then(|r| r.holders.iter().find(|h| h.0 == tx)).map(|h| h.1);
        let own = held.max(self.owners.get(&tx).and_then(|o| o.range_mode(key)));
        if !insert && own >= Some(mode) {
            if held < Some(mode) {
                // By its stretch, which is never laid over a row that somebody else has. Over a key
                // without a row it may be, and others may have a lock on that one (they waited for an
                // insert that was undone): whoever wants to insert there waits for them.
                out.holders = self.holders(tx, key, mode);
                // (A scan asks for rows that are there; an insert may ask for one that isn't.)
                let is_row = matches!(ask, Ask::Row { free: Some(_), .. }) || row.is_some_and(|r| r.writer.is_some_and(|w| w != tx));
                debug_assert!(!is_row || out.holders.is_empty(), "{tx} has a stretch over the row {key:?}, which {:?} have", out.holders);
            }
            return out;
        }
        out.holders = self.holders(tx, key, mode);
        // Also into its own gap, and also behind who asked later: who waits for a row and the gap
        // before it gets both, and has seen that the gap was empty.
        if insert && self.gap_waits > 0 {
            out.behind = self.waits.iter().rev().find_map(|(_, w)| match &w.ask {
                Ask::Row { gap: Some((from, to)), .. } if w.tx != tx && *from <= (key.clone(), false) && (key.clone(), true) <= *to => Some(w.tx),
                _ => None,
            });
        }
        // Who holds something on the row already goes before those that wait for it to let go.
        if own.is_some() || out.behind.is_some() {
            return out;
        }
        out.behind = row.and_then(|r| {
            r.queue.iter().rev().filter(|s| **s < seq).find_map(|s| match &self.waits[s] {
                Wait { tx: t, ask: Ask::Row { mode: m, .. }, .. } if *t != tx && row_conflict(*m, mode) => Some(*t),
                _ => None,
            })
        });
        out
    }

    /// The others whose locks on `key`, or on a stretch around it, conflict with `mode`.
    fn holders(&self, tx: TxId, key: &Bytes, mode: LockMode) -> SmallVec<[TxId; 2]> {
        let mut out = Blocked::default();
        if let Some(r) = self.rows.get(key) {
            r.holders.iter().filter(|h| h.0 != tx && row_conflict(h.1, mode)).for_each(|h| out.by(h.0));
        }
        for t in self.rangers.iter().filter(|t| **t != tx) {
            let o = &self.owners[t];
            if covers(&o.ranges[1], key) || (mode == LockMode::Exclusive && covers(&o.ranges[0], key)) {
                out.by(*t);
            }
        }
        out.holders
    }

    /// Everybody the wait `seq` waits for, now.
    fn waits_for(&self, seq: u64) -> SmallVec<[TxId; 2]> {
        let w = &self.waits[&seq];
        let mut out = self.blocked(w.tx, &w.ask, seq);
        let Some(behind) = out.behind else { return out.holders };
        match &w.ask {
            // Those before it in a row's queue wait for that row's holders, and for nobody else: so
            // does this one.
            Ask::Row { key, .. } => self.holders(w.tx, key, LockMode::Exclusive),
            _ => {
                out.by(behind);
                out.holders
            }
        }
    }

    /// Whether it held nothing there before.
    fn grant(&mut self, tx: TxId, ask: &Ask) -> bool {
        match ask {
            Ask::Table { id, mode } => {
                let t = self.tables.entry(*id).or_default();
                let new = !t.holders.contains(&(tx, *mode));
                if new {
                    if !t.holders.iter().any(|h| h.0 == tx) {
                        self.owners.entry(tx).or_default().tables.push(*id);
                    }
                    t.holders.push((tx, *mode));
                }
                new
            }
            Ask::Gap { .. } => false,
            Ask::Insert { key } => self.hold(tx, key, LockMode::Exclusive, true),
            Ask::Row { key, mode, gap, write, .. } => {
                debug_assert!(self.holders(tx, key, *mode).is_empty(), "somebody else holds what {tx} is given: {ask:?}");
                let before = self.rows.get(key).and_then(|r| r.holders.iter().find(|h| h.0 == tx)).map(|h| h.1);
                let own = before.max(self.owners.get(&tx).and_then(|o| o.range_mode(key)));
                if let Some((from, to)) = gap {
                    self.add_range(tx, from.clone(), to.clone(), *mode);
                }
                if *write || (gap.is_none() && own < Some(*mode)) {
                    self.hold(tx, key, *mode, *write);
                }
                if let Some(h) = self.rows.get_mut(key).and_then(|r| r.holders.iter_mut().find(|h| h.0 == tx)) {
                    h.2 = h.2.saturating_add(1);
                }
                own.is_none()
            }
        }
    }

    fn hold(&mut self, tx: TxId, key: &Bytes, mode: LockMode, write: bool) -> bool {
        if !self.rows.contains_key(key) {
            self.rows.insert(key.clone(), Row::default());
        }
        let row = self.rows.get_mut(key).expect("it was just made");
        let o = self.owners.entry(tx).or_default();
        if write {
            row.writer = Some(tx);
            o.changes += 1;
        }
        let Some(h) = row.holders.iter_mut().find(|h| h.0 == tx) else {
            row.holders.push((tx, mode, u32::from(write)));
            o.rows.push(key.clone());
            self.held += row_bytes(key);
            return true;
        };
        h.1 = h.1.max(mode);
        false
    }

    fn add_range(&mut self, tx: TxId, mut from: Cut, mut to: Cut, mode: LockMode) {
        if from >= to {
            return;
        }
        let o = self.owners.entry(tx).or_default();
        if o.ranges.iter().all(BTreeMap::is_empty) {
            self.rangers.push(tx);
        }
        let ranges = &mut o.ranges[usize::from(mode == LockMode::Exclusive)];
        if let Some((f, t)) = ranges.range(..=&from).next_back()
            && *t >= from
        {
            if *t >= to {
                return;
            }
            from = f.clone();
        }
        while let Some((f, t)) = ranges.range((Bound::Included(&from), Bound::Included(&to))).next() {
            let (f, t) = (f.clone(), t.clone());
            ranges.remove(&f);
            self.held -= stretch_bytes(&f, &t);
            to = to.max(t);
        }
        self.held += stretch_bytes(&from, &to);
        ranges.insert(from, to);
    }

    /// The first (`last`: the last) key in `from..to` that another transaction has written.
    pub fn written_between(&self, tx: TxId, from: &[u8], to: &[u8], last: bool) -> Option<Bytes> {
        if from >= to {
            return None;
        }
        let mut it = self.rows.range::<[u8], _>((Bound::Included(from), Bound::Excluded(to)));
        let theirs = |(k, r): (&Bytes, &Row)| r.writer.is_some_and(|w| w != tx).then(|| k.clone());
        if last { it.rev().find_map(theirs) } else { it.find_map(theirs) }
    }

    pub fn writer(&self, key: &[u8]) -> Option<TxId> {
        self.rows.get(key)?.writer
    }

    /// Whether another transaction has a lock on this very key.
    pub fn held_by_other(&self, tx: TxId, key: &[u8]) -> bool {
        self.rows.get(key).is_some_and(|r| r.holders.iter().any(|h| h.0 != tx))
    }

    /// A read that was given this row's lock doesn't want it. It goes, unless another read does: an earlier one, or a
    /// subquery of the condition that the row didn't fit. Nor does it go if the row was changed.
    pub fn unlock(&mut self, tx: TxId, key: &Bytes) {
        let Some(r) = self.rows.get_mut(key) else { return };
        let Some(h) = r.holders.iter_mut().find(|h| h.0 == tx) else { return };
        h.2 = h.2.saturating_sub(1);
        if h.2 == 0 && r.writer != Some(tx) {
            self.let_go(tx, key);
        }
    }

    /// An insert was let in, and found that the row is there: nothing was written.
    pub fn uninsert(&mut self, tx: TxId, key: &Bytes, new: bool) {
        if let Some(r) = self.rows.get_mut(key)
            && r.writer == Some(tx)
        {
            r.writer = None;
            self.owners.entry(tx).or_default().changes -= 1;
            if new {
                self.let_go(tx, key);
            }
        }
    }

    fn let_go(&mut self, tx: TxId, key: &Bytes) {
        let Some(row) = self.rows.get_mut(key) else { return };
        let Some(i) = row.holders.iter().position(|h| h.0 == tx) else { return };
        row.holders.remove(i);
        self.held -= row_bytes(key);
        if let Some(o) = self.owners.get_mut(&tx)
            && let Some(i) = o.rows.iter().rposition(|k| k == key)
        {
            o.rows.swap_remove(i);
        }
        let queue: Vec<u64> = row.queue.iter().copied().collect();
        if row.holders.is_empty() && queue.is_empty() {
            self.rows.remove(key);
        }
        self.counted.shrink(self.held);
        self.look_again(queue);
    }

    /// `tx` keeps the rows it wrote on disk now: whoever wants one of `keys` finds it there. A part of its locks at a time:
    /// the last ones of its first `left`. What it answers is `left` for the next part, and 0 at the end.
    pub fn forget_written(&mut self, tx: TxId, keys: &HashSet<Bytes>, left: usize) -> usize {
        // (None: it is over, or never had a lock.)
        let Some(o) = self.owners.get_mut(&tx) else { return 0 };
        // With every part: somebody may have looked on disk since the last one, and what they found is held for them
        // ([`Locks::hold_for`]) only until it's that lock's turn here. They look again.
        self.spills += 1;
        if !self.spilled.contains(&tx) {
            self.spilled.push(tx);
        }
        let left = left.min(o.rows.len());
        let rest = left.saturating_sub(PART);
        for i in (rest..left).rev() {
            let k = &o.rows[i];
            if let Some(r) = self.rows.get_mut(k) {
                if !keys.contains(k) || r.writer != Some(tx) || !r.queue.is_empty() {
                    continue;
                }
                r.holders.retain(|h| h.0 != tx);
                r.writer = None;
                self.held -= row_bytes(k);
                if r.holders.is_empty() {
                    self.rows.remove(k);
                }
            }
            // (The last one takes its place, which had its turn.)
            o.rows.swap_remove(i);
        }
        self.counted.shrink(self.held);
        rest
    }

    /// `tx` wrote `key`, as was found on disk: its lock, for others to wait for.
    pub fn hold_for(&mut self, tx: TxId, key: &Bytes) {
        if self.spilled.contains(&tx) {
            self.hold(tx, key, LockMode::Exclusive, true);
            self.owners.entry(tx).or_default().changes -= 1;
        }
    }

    /// The transaction is over. True: that was a part of its locks, and this has to be called again. (Who waits for one of
    /// them hears of it at the end.)
    pub fn release(&mut self, tx: TxId) -> bool {
        self.unwait(tx);
        self.spilled.retain(|t| *t != tx);
        let Some(o) = self.owners.get_mut(&tx) else { return false };
        if o.rows.len() > PART {
            let part = o.rows.split_off(o.rows.len() - PART);
            self.release_rows(tx, part);
            self.counted.shrink(self.held);
            return true;
        }
        let mut o = self.owners.remove(&tx).expect("it was just there");
        self.release_rows(tx, std::mem::take(&mut o.rows));
        self.held -= o.ranges.iter().flatten().map(|(f, t)| stretch_bytes(f, t)).sum::<usize>();
        self.counted.shrink(self.held);
        for id in &o.tables {
            if let Some(t) = self.tables.get_mut(id) {
                t.holders.retain(|h| h.0 != tx);
                if t.holders.is_empty() && t.queue.is_empty() {
                    self.tables.remove(id);
                }
            }
        }
        if o.ranges.iter().any(|r| !r.is_empty()) {
            self.rangers.retain(|t| *t != tx);
        }
        self.wake(tx);
        false
    }

    fn release_rows(&mut self, tx: TxId, rows: Vec<Bytes>) {
        for k in &rows {
            self.held -= row_bytes(k);
            if let Some(r) = self.rows.get_mut(k) {
                r.holders.retain(|h| h.0 != tx);
                if r.writer == Some(tx) {
                    r.writer = None;
                }
                if r.holders.is_empty() && r.queue.is_empty() {
                    self.rows.remove(k);
                }
            }
        }
    }

    /// Whether anybody waits for `tx` to let go of something now. (Who waits behind another one is that one's, and who waits
    /// for others already when `tx` gets a lock in its way is theirs until they are through: then it's told.)
    pub fn is_wanted(&self, tx: TxId) -> bool {
        self.blocked_on.get(&tx).is_some_and(|seqs| seqs.iter().any(|s| self.waits.contains_key(s)))
    }

    /// Stop waiting (a timeout, or nobody is interested any more).
    pub fn cancel(&mut self, tx: TxId) {
        if self.unwait(tx).is_some() {
            self.wake(tx);
        }
    }

    fn unwait(&mut self, tx: TxId) -> Option<Wait> {
        let seq = self.owners.get_mut(&tx)?.waiting.take()?;
        self.take_wait(seq)
    }

    fn take_wait(&mut self, seq: u64) -> Option<Wait> {
        let w = self.waits.remove(&seq)?;
        match &w.ask {
            Ask::Table { id, .. } => {
                if let Some(t) = self.tables.get_mut(id) {
                    t.queue.retain(|s| *s != seq);
                    if t.queue.is_empty() && t.holders.is_empty() {
                        self.tables.remove(id);
                    }
                }
            }
            Ask::Gap { .. } => {}
            Ask::Row { key, .. } | Ask::Insert { key } => {
                if matches!(w.ask, Ask::Row { gap: Some(_), .. }) {
                    self.gap_waits -= 1;
                }
                if let Some(r) = self.rows.get_mut(key) {
                    r.queue.retain(|s| *s != seq);
                    if r.queue.is_empty() && r.holders.is_empty() {
                        self.rows.remove(key);
                    }
                }
            }
        }
        Some(w)
    }

    /// `tx` let go of something: whoever waited for it may go on.
    fn wake(&mut self, tx: TxId) {
        if let Some(seqs) = self.blocked_on.remove(&tx) {
            self.look_again(seqs);
        }
    }

    fn look_again(&mut self, seqs: Vec<u64>) {
        let mut seqs = BTreeSet::from_iter(seqs);
        while let Some(seq) = seqs.pop_first() {
            let Some(w) = self.waits.get(&seq) else { continue };
            let (tx, ask) = (w.tx, w.ask.clone());
            let blocked = self.blocked(tx, &ask, seq);
            if !blocked.is_free() {
                self.register(seq, &blocked);
                continue;
            }
            let w = self.unwait(tx).expect("it was just there");
            let new = self.grant(tx, &ask);
            // Not heard any more: the lock is held until the transaction ends.
            let _ = w.tell.send(Verdict::Granted { new });
            // Who was behind it now waits for it and for all others that have the lock, too ([`Locks::is_wanted`]).
            seqs.extend(self.blocked_on.remove(&tx).unwrap_or_default());
        }
    }

    /// End every circle `tx` waits in. True: by `tx` giving up.
    fn break_circles(&mut self, tx: TxId) -> bool {
        while let Some(circle) = self.circle(tx) {
            // InnoDB counts a page's row locks as one.
            let locks = |o: &Owner| o.rows.len().div_ceil(200) + o.ranges[0].len() + o.ranges[1].len();
            let weight = |t: &TxId| self.owners.get(t).map_or(0, |o| o.changes + locks(o) as u64);
            let victim = circle.iter().copied().min_by_key(|t| (weight(t), *t != tx)).unwrap_or(tx);
            if victim == tx {
                return true;
            }
            // It rolls back when it hears of it, which lets the others go on.
            if let Some(w) = self.unwait(victim) {
                let _ = w.tell.send(Verdict::Deadlock);
            }
        }
        false
    }

    /// The shortest circle of waits through `tx`.
    fn circle(&self, tx: TxId) -> Option<Vec<TxId>> {
        let mut came: HashMap<TxId, TxId> = HashMap::new();
        let mut next = VecDeque::from([tx]);
        while let Some(t) = next.pop_front() {
            let Some(seq) = self.owners.get(&t).and_then(|o| o.waiting) else { continue };
            for b in &self.waits_for(seq) {
                if *b == tx {
                    let mut out = vec![tx];
                    let mut at = t;
                    while at != tx {
                        out.push(at);
                        at = came[&at];
                    }
                    return Some(out);
                }
                if !came.contains_key(b) {
                    came.insert(*b, t);
                    next.push_back(*b);
                }
            }
        }
        None
    }

    /// Nobody gets anything any more.
    pub fn fail(&mut self) {
        self.gone = true;
        for w in std::mem::take(&mut self.waits).into_values() {
            let _ = w.tell.send(Verdict::Gone);
        }
        self.rows.clear();
        self.tables.clear();
        self.owners.clear();
        self.rangers.clear();
        self.blocked_on.clear();
        self.gap_waits = 0;
        self.held = 0;
        self.counted.shrink(0);
    }

    /// Without transactions it has to be.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.tables.is_empty() && self.owners.is_empty() && self.waits.is_empty() && self.rangers.is_empty() && self.held == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While a transaction's locks are forgotten a part at a time, somebody finds a row of a later part on disk. It is still
    /// locked, so nothing is held for them, and with its part it's gone: they have to look again, not get it.
    #[test]
    fn who_looked_on_disk_between_two_parts_looks_again() {
        let (mut locks, writer, other) = (Locks::new(usize::MAX), 1, 2);
        let keys: Vec<Bytes> = (0..2 * PART).map(|n| n.to_be_bytes().to_vec().into()).collect();
        let row = |key: &Bytes, write| Ask::Row { key: key.clone(), mode: LockMode::Exclusive, gap: None, write, free: None };
        for k in &keys {
            assert!(matches!(locks.ask(writer, row(k, true), false, None, None), Answer::Now(Verdict::Granted { .. })));
        }
        let on_disk = keys.iter().cloned().collect();
        let left = locks.forget_written(writer, &on_disk, usize::MAX);
        assert_eq!(left, PART);
        let look = |locks: &mut Locks| {
            let (n, who) = locks.spillers(other);
            assert_eq!(who, [writer]);
            locks.hold_for(writer, &keys[0]);
            n
        };
        let before = look(&mut locks);
        assert_eq!(locks.forget_written(writer, &on_disk, left), 0);
        assert!(matches!(locks.ask(other, row(&keys[0], false), false, Some(before), None), Answer::Again));
        let now = look(&mut locks);
        assert!(matches!(locks.ask(other, row(&keys[0], false), false, Some(now), None), Answer::Locked));
        while locks.release(writer) {}
        assert!(matches!(locks.ask(other, row(&keys[0], false), false, None, None), Answer::Now(Verdict::Granted { .. })));
    }
}
