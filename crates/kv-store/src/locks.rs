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
//!   it holds a lock on the row already. A wait that closes a circle ends at once: the
//!   transaction in it with the fewest changes loses, the one that asked last if equal.

use crate::{LockMode, TableLock};
use bytes::Bytes;
use hashbrown::{HashMap, HashSet};
use smallvec::SmallVec;
use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;
use tokio::sync::oneshot;

pub type TxId = u64;

/// Just before a key (false), or just after it.
pub type Cut = (Bytes, bool);

#[derive(Clone, Debug)]
pub enum Ask {
    /// `gap`: the keys from there up to the row too. `write`: the row is about to change.
    Row { key: Bytes, mode: LockMode, gap: Option<Cut>, write: bool },
    Insert { key: Bytes },
    Table { id: u64, mode: TableLock },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `new`: the transaction didn't hold it before.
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
    /// Transactions have rows on disk: look there, and ask again.
    Again,
    Wait(oneshot::Receiver<Verdict>),
}

#[derive(Default)]
struct Row {
    holders: SmallVec<[(TxId, LockMode); 1]>,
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
    blocked: Blocked,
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
    max_rows: usize,
    gone: bool,
    /// Transactions some of whose written rows are only on disk ([`Locks::forget_written`]).
    spilled: Vec<TxId>,
    /// Counts what `spilled` didn't say before.
    spills: u64,
}

fn row_conflict(a: LockMode, b: LockMode) -> bool {
    a == LockMode::Exclusive || b == LockMode::Exclusive
}

fn table_conflict(a: TableLock, b: TableLock) -> bool {
    use TableLock::*;
    match (a, b) {
        (Exclusive, _) | (_, Exclusive) => true,
        (Shared, IntentionExclusive) | (IntentionExclusive, Shared) => true,
        _ => false,
    }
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
    pub fn new(max_rows: usize) -> Self {
        Self {
            rows: BTreeMap::new(),
            tables: HashMap::new(),
            owners: HashMap::new(),
            rangers: Vec::new(),
            waits: BTreeMap::new(),
            gap_waits: 0,
            next_wait: 1,
            blocked_on: HashMap::new(),
            max_rows,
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
    pub fn ask(&mut self, tx: TxId, ask: Ask, wait: bool, spills: Option<u64>) -> Answer {
        if self.gone {
            return Answer::Now(Verdict::Gone);
        }
        if spills != Some(self.spills) && self.spilled.iter().any(|t| *t != tx) {
            return Answer::Again;
        }
        if !matches!(ask, Ask::Table { .. }) && self.owners.get(&tx).is_some_and(|o| o.rows.len() >= self.max_rows) {
            return Answer::TooMany;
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
            Ask::Insert { key } => self.rows.entry(key.clone()).or_default().queue.push_back(seq),
            Ask::Row { key, gap, .. } => {
                self.rows.entry(key.clone()).or_default().queue.push_back(seq);
                self.gap_waits += usize::from(gap.is_some());
            }
        }
        self.register(seq, &blocked);
        self.waits.insert(seq, Wait { tx, ask, blocked, tell });
        self.owners.entry(tx).or_default().waiting = Some(seq);
        if self.break_circles(tx) {
            self.unwait(tx);
            return Answer::Now(Verdict::Deadlock);
        }
        Answer::Wait(told)
    }

    fn register(&mut self, seq: u64, b: &Blocked) {
        // Who is behind another has nothing to hope for before that one is through.
        match b.behind {
            Some(tx) => self.blocked_on.entry(tx).or_default().push(seq),
            None => b.holders.iter().for_each(|tx| self.blocked_on.entry(*tx).or_default().push(seq)),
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
            Ask::Row { key, mode, .. } => (key, *mode, false),
            Ask::Insert { key } => (key, LockMode::Exclusive, true),
        };
        let row = self.rows.get(key);
        let mut own = row.and_then(|r| r.holders.iter().find(|h| h.0 == tx)).map(|h| h.1);
        // Its own row, deleted before: no gap is entered.
        if insert && row.is_some_and(|r| r.writer == Some(tx)) {
            return out;
        }
        if !insert {
            own = own.max(self.owners.get(&tx).and_then(|o| o.range_mode(key)));
            if own >= Some(mode) {
                return out;
            }
        }
        if let Some(r) = row {
            r.holders.iter().filter(|h| h.0 != tx && row_conflict(h.1, mode)).for_each(|h| out.by(h.0));
        }
        for t in self.rangers.iter().filter(|t| **t != tx) {
            let o = &self.owners[t];
            if covers(&o.ranges[1], key) || (mode == LockMode::Exclusive && covers(&o.ranges[0], key)) {
                out.by(*t);
            }
        }
        if own.is_none() {
            out.behind = row.and_then(|r| {
                r.queue.iter().rev().filter(|s| **s < seq).find_map(|s| {
                    let w = &self.waits[s];
                    let theirs = if let Ask::Row { mode, .. } = &w.ask { *mode } else { LockMode::Exclusive };
                    (w.tx != tx && row_conflict(theirs, mode)).then_some(w.tx)
                })
            });
        }
        if insert && self.gap_waits > 0 && out.behind.is_none() {
            out.behind = self.waits.range(..seq).rev().find_map(|(_, w)| match &w.ask {
                Ask::Row { key: to, gap: Some(from), .. } if w.tx != tx && *from <= (key.clone(), false) && key < to => Some(w.tx),
                _ => None,
            });
        }
        out
    }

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
            Ask::Insert { key } => self.hold(tx, key, LockMode::Exclusive, true),
            Ask::Row { key, mode, gap, write } => {
                let held = self.owners.get(&tx).and_then(|o| o.range_mode(key)) >= Some(*mode);
                if let Some(from) = gap {
                    self.add_range(tx, from.clone(), (key.clone(), true), *mode);
                }
                if *write || (gap.is_none() && !held) { self.hold(tx, key, *mode, *write) && !held } else { !held }
            }
        }
    }

    /// Whether the lock is new, or stronger than before.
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
        match row.holders.iter_mut().find(|h| h.0 == tx) {
            Some(h) if h.1 >= mode => false,
            Some(h) => {
                h.1 = mode;
                true
            }
            None => {
                row.holders.push((tx, mode));
                o.rows.push(key.clone());
                true
            }
        }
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
            to = to.max(t);
        }
        ranges.insert(from, to);
    }

    /// Lock a gap: nobody is ever in the way.
    pub fn lock_gap(&mut self, tx: TxId, from: Cut, to: Cut, mode: LockMode) {
        if !self.gone {
            self.add_range(tx, from, to, mode);
        }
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

    /// Let go of one row that wasn't changed.
    pub fn unlock(&mut self, tx: TxId, key: &Bytes) {
        let Some(row) = self.rows.get_mut(key) else { return };
        if row.writer == Some(tx) {
            return;
        }
        row.holders.retain(|h| h.0 != tx);
        let queue: Vec<u64> = row.queue.iter().copied().collect();
        if row.holders.is_empty() && queue.is_empty() {
            self.rows.remove(key);
        }
        if let Some(o) = self.owners.get_mut(&tx)
            && let Some(i) = o.rows.iter().rposition(|k| k == key)
        {
            o.rows.swap_remove(i);
        }
        self.look_again(queue);
    }

    /// `tx` keeps the rows it wrote on disk now: whoever wants one of `keys` finds it there.
    pub fn forget_written(&mut self, tx: TxId, keys: &HashSet<Bytes>) {
        self.spills += 1;
        if !self.spilled.contains(&tx) {
            self.spilled.push(tx);
        }
        let Some(o) = self.owners.get_mut(&tx) else { return };
        let rows = &mut self.rows;
        o.rows.retain(|k| {
            let Some(r) = rows.get_mut(k) else { return false };
            if !keys.contains(k) || r.writer != Some(tx) || !r.queue.is_empty() {
                return true;
            }
            r.holders.retain(|h| h.0 != tx);
            r.writer = None;
            if r.holders.is_empty() {
                rows.remove(k);
            }
            false
        });
    }

    /// `tx` wrote `key`, as was found on disk: its lock, for others to wait for.
    pub fn hold_for(&mut self, tx: TxId, key: &Bytes) {
        if self.spilled.contains(&tx) {
            self.hold(tx, key, LockMode::Exclusive, true);
            self.owners.entry(tx).or_default().changes -= 1;
        }
    }

    /// The transaction is over.
    pub fn release(&mut self, tx: TxId) {
        self.unwait(tx);
        self.spilled.retain(|t| *t != tx);
        let Some(o) = self.owners.remove(&tx) else { return };
        for k in &o.rows {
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

    fn look_again(&mut self, mut seqs: Vec<u64>) {
        seqs.sort_unstable();
        seqs.dedup();
        for seq in seqs {
            let Some(w) = self.waits.get(&seq) else { continue };
            let (tx, ask) = (w.tx, w.ask.clone());
            let blocked = self.blocked(tx, &ask, seq);
            let verdict = if blocked.is_free() {
                Verdict::Granted { new: false }
            } else {
                self.register(seq, &blocked);
                self.waits.get_mut(&seq).expect("it was just there").blocked = blocked;
                if !self.break_circles(tx) {
                    continue;
                }
                Verdict::Deadlock
            };
            let w = self.unwait(tx).expect("it was just there");
            let verdict = if let Verdict::Granted { .. } = verdict { Verdict::Granted { new: self.grant(tx, &ask) } } else { verdict };
            // Not heard any more: the lock is held until the transaction ends.
            let _ = w.tell.send(verdict);
        }
    }

    /// End every circle `tx` waits in. True: by `tx` giving up.
    fn break_circles(&mut self, tx: TxId) -> bool {
        while let Some(circle) = self.circle(tx) {
            let weight = |t: &TxId| self.owners.get(t).map_or(0, |o| o.changes);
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
            let Some(w) = self.owners.get(&t).and_then(|o| o.waiting).and_then(|s| self.waits.get(&s)) else { continue };
            for b in w.blocked.holders.iter().chain(&w.blocked.behind) {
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
    }

    /// Without transactions it has to be.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.tables.is_empty() && self.owners.is_empty() && self.waits.is_empty() && self.rangers.is_empty()
    }
}
