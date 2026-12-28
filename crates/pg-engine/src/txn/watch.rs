//! Writes to watched tables, logged as they commit: under the commit lock, before they are
//! visible to anyone. For structures derived from a table's rows that have to see every
//! change to them (`exec::search`'s search structures of the index access methods without
//! stored entries). A structure registers under the commit lock (`Watch::replace`), reads
//! the table as of a time every commit before that is visible at, and then takes the writes
//! committed since from the log (`Watch::pending`, or up to a snapshot's time,
//! `Watch::pending_to`): no commit falls between the two.

use bytes::Bytes;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A derived structure's state (its owner's type).
pub type State = Arc<Mutex<Box<dyn Any + Send>>>;

/// A structure's slot among its table's: an index's search structure (`exec::search`) is in
/// the index's oid, a size model of it (`exec::sizing`) in `MODEL` and the oid.
pub fn slot(index: u32, model: bool) -> u64 {
    index as u64 | if model { MODEL } else { 0 }
}

pub const MODEL: u64 = 1 << 32;

/// Writes a table's log keeps for structures that haven't read them, and their bytes: past that, the table's
/// structures are dropped (and rebuilt when next needed) rather than the log growing.
const MAX_LOG: usize = 1 << 18;
const MAX_LOG_BYTES: usize = 128 << 20;

/// The log position of a structure that reads nothing: one that was given up (`Watch::replace`).
const NEVER: u64 = u64::MAX;

#[derive(Default)]
pub struct Watch {
    /// Whether any table is watched: commits check nothing until one is.
    any: AtomicBool,
    tables: Mutex<HashMap<u32, Watched>>,
}

#[derive(Default)]
struct Watched {
    /// The writes since sequence number `base`, oldest first (the commit's time, a key and its
    /// new value, None: deleted).
    log: VecDeque<(u64, Vec<u8>, Option<Bytes>)>,
    base: u64,
    /// The bytes of `log`; and the writes that went by without being logged, nobody reading them.
    bytes: usize,
    unread: usize,
    /// Each structure (by slot: `slot`): its state, and the log position it has read up to.
    states: HashMap<u64, (State, u64)>,
}

impl Watched {
    /// Drops the log's prefix that every structure has read.
    fn trim(&mut self) {
        let end = self.base + self.log.len() as u64;
        let low = self.states.values().map(|(_, a)| *a).filter(|a| *a != NEVER).min().unwrap_or(end);
        for (_, k, v) in self.log.drain(..(low - self.base) as usize) {
            self.bytes -= k.len() + v.map_or(0, |v| v.len());
        }
        self.base = low;
    }
}

/// The table whose row `key` is (a data key: the table's oid, then index 0).
fn table_of(key: &[u8]) -> Option<u32> {
    (key.len() > 8 && key[4..8] == [0; 4]).then(|| u32::from_be_bytes([key[0], key[1], key[2], key[3]]))
}

impl Watch {
    /// A transaction commits `writes` at `ts` (under the commit lock, before they're visible).
    pub fn committing(&self, writes: &[(Vec<u8>, Option<Bytes>)], ts: u64) {
        if !self.any.load(Ordering::Acquire) {
            return;
        }
        let mut tables = self.tables.lock();
        let mut over = Vec::new();
        for (k, v) in writes {
            if let Some(t) = table_of(k)
                && let Some(w) = tables.get_mut(&t)
            {
                if w.states.values().all(|(_, at)| *at == NEVER) {
                    w.unread += 1;
                } else {
                    w.bytes += k.len() + v.as_ref().map_or(0, |v| v.len());
                    w.log.push_back((ts, k.clone(), v.clone()));
                }
                if w.log.len().max(w.unread) > MAX_LOG || w.bytes > MAX_LOG_BYTES {
                    over.push(t);
                }
            }
        }
        for t in over {
            tables.remove(&t);
        }
    }

    /// A commit too big to log (a spilled transaction's) writes `key`: its table's
    /// structures are dropped.
    /// A commit changes `table`'s rows without listing them (a range deletion, runs linked
    /// in as they are: `storage::rdel`, `spill::Runs::take_linkable`): its structures are
    /// dropped (rebuilt when next needed).
    pub fn committing_table(&self, table: u32) {
        if self.any.load(Ordering::Acquire) && table != 0 {
            self.tables.lock().remove(&table);
        }
    }

    pub fn committing_unlogged(&self, key: &[u8]) {
        if self.any.load(Ordering::Acquire)
            && let Some(t) = table_of(key)
        {
            let mut tables = self.tables.lock();
            if tables.contains_key(&t) {
                tables.remove(&t);
            }
        }
    }

    /// Registers structure `state` in `slot` of `table`, where what is there is still `seen` (None: nothing): it reads the log from
    /// here on. Called under the store's commit lock where it `reads`. False: another took the place, or it is gone: look again. So one of those who find a structure missing or outdated at once makes it, and the others
    /// wait for that one. A structure given up reads nothing, and keeps none of the log.
    pub fn replace(&self, table: u32, slot: u64, seen: Option<&State>, state: State, reads: bool) -> bool {
        let mut tables = self.tables.lock();
        let now = tables.get(&table).and_then(|w| w.states.get(&slot)).map(|(s, _)| s);
        let same = match (now, seen) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            let w = tables.entry(table).or_default();
            let at = if reads { w.base + w.log.len() as u64 } else { NEVER };
            w.states.insert(slot, (state, at));
            w.unread = 0;
            w.trim();
            self.any.store(true, Ordering::Release);
        }
        same
    }

    /// The structure registered in `slot` of `table`, if any.
    pub fn state(&self, table: u32, slot: u64) -> Option<State> {
        Some(self.tables.lock().get(&table)?.states.get(&slot)?.0.clone())
    }

    /// The writes `state` (the structure in `slot`) hasn't read yet, now read. None: it isn't
    /// registered any more (dropped, or replaced by another), so it may have missed some.
    pub fn pending(&self, table: u32, slot: u64, state: &State) -> Option<Vec<(Vec<u8>, Option<Bytes>)>> {
        Some(self.pending_to(table, slot, state, 0, u64::MAX)?.into_iter().map(|(_, k, v)| (k, v)).collect())
    }

    /// `pending`, of the commits after `after` (a structure made of rows read as of then has
    /// those before) and up to `ts`, each with its commit's time: later ones stay unread.
    pub fn pending_to(&self, table: u32, slot: u64, state: &State, after: u64, ts: u64) -> Option<Vec<(u64, Vec<u8>, Option<Bytes>)>> {
        let mut tables = self.tables.lock();
        let w = tables.get_mut(&table)?;
        let (s, at) = w.states.get_mut(&slot)?;
        if !Arc::ptr_eq(s, state) || *at == NEVER {
            return None;
        }
        let from = (*at - w.base) as usize;
        let n = w.log.range(from..).take_while(|e| e.0 <= ts).count();
        let end = *at + n as u64;
        let out: Vec<_> = w.log.range(from..from + n).filter(|e| e.0 > after).cloned().collect();
        *at = end;
        w.trim();
        Some(out)
    }

    /// The commit whose writes were just logged was refused: every structure goes, as any may
    /// have been told of rows that aren't there (and would be again, if it is tried again).
    pub fn refused(&self) {
        if self.any.load(Ordering::Acquire) {
            self.tables.lock().clear();
        }
    }

    /// Drops `table`'s structures (DDL changed what they derive from).
    pub fn forget(&self, table: u32) {
        if self.any.load(Ordering::Acquire) {
            self.tables.lock().remove(&table);
        }
    }

    /// Drops the structure in `slot` of `table`, where it is still `state`.
    pub fn forget_index(&self, table: u32, slot: u64, state: &State) {
        if self.any.load(Ordering::Acquire)
            && let Some(w) = self.tables.lock().get_mut(&table)
            && w.states.get(&slot).is_some_and(|(s, _)| Arc::ptr_eq(s, state))
        {
            w.states.remove(&slot);
            w.trim();
        }
    }

    /// Memory the logs hold (bytes of keys and values).
    pub fn log_bytes(&self) -> usize {
        self.tables
            .lock()
            .values()
            .flat_map(|w| w.log.iter())
            .map(|(_, k, v)| k.len() + v.as_ref().map_or(0, |v| v.len()))
            .sum()
    }
}
