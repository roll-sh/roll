//! A database's newest commits in memory, until they are written out as a table.

use crate::codec::Value;
use budget::Hold;
use bytes::Bytes;
use crossbeam_skiplist::SkipMap;
use parking_lot::Mutex;
use std::cmp::Ordering;
use std::ops::Bound;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Keys ascending, a key's versions newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemKey {
    pub key: Bytes,
    pub version: u64,
}

impl Ord for MemKey {
    fn cmp(&self, o: &Self) -> Ordering {
        self.key.cmp(&o.key).then(o.version.cmp(&self.version))
    }
}

impl PartialOrd for MemKey {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// What a row costs beside its bytes: its place in the list, and what the allocator keeps for a key and a
/// value of their own (measured: `tests/memory.rs`).
const OVERHEAD: usize = 168;

#[derive(Default)]
pub struct Mem {
    map: SkipMap<MemKey, Value>,
    bytes: AtomicUsize,
    /// How many deletions are in it, and the last one's version.
    deletions: AtomicUsize,
    last_deletion: AtomicU64,
    /// What counts them, until they are written out.
    held: Mutex<Option<Hold>>,
}

/// (key, version, value)
pub type Row = (Bytes, u64, Value);

impl Mem {
    pub fn insert(&self, key: Bytes, version: u64, value: Value) {
        self.bytes.fetch_add(key.len() + value.size() + OVERHEAD, Relaxed);
        if value == Value::Delete {
            self.last_deletion.fetch_max(version, Relaxed);
            self.deletions.fetch_add(1, Relaxed);
        }
        self.map.insert(MemKey { key, version }, value);
    }

    pub fn bytes(&self) -> usize {
        self.bytes.load(Relaxed)
    }

    /// Those that everybody sees who reads at `oldest` or later: all of them, or none.
    pub fn deletions(&self, oldest: u64) -> u64 {
        let n = self.deletions.load(Relaxed) as u64;
        if self.last_deletion.load(Relaxed) <= oldest { n } else { 0 }
    }

    /// Of all versions.
    pub fn rows(&self) -> u64 {
        self.map.len() as u64
    }

    pub fn first_key(&self) -> Option<Bytes> {
        self.map.front().map(|e| e.key().key.clone())
    }

    /// `room` counts what came last.
    pub fn keep(&self, room: Hold) {
        let mut held = self.held.lock();
        match &mut *held {
            Some(h) => h.join(room),
            none => *none = Some(room),
        }
    }

    /// It is written out: its room is for others, also if somebody still reads it.
    pub fn let_go(&self) {
        let held = self.held.lock().take();
        drop(held);
    }

    /// `to`, which holds nothing yet, counts it from now on: it is known whose it is.
    pub fn counts_for(&self, mut to: Hold) {
        let mut held = self.held.lock();
        if let Some(h) = &mut *held {
            to.must_grow(h.size());
            drop(std::mem::replace(h, to));
        }
    }

    /// The bytes of the rows themselves, about what they are in a table before it's packed.
    pub fn row_bytes(&self) -> usize {
        self.bytes().saturating_sub(self.map.len() * OVERHEAD)
    }

    /// The same of the rows in `from..to` that are older than `version`: it looks at each.
    pub fn row_bytes_of(&self, from: &Bytes, to: &Bytes, version: u64) -> usize {
        if from >= to {
            return 0;
        }
        let range = (Bound::Included(MemKey { key: from.clone(), version: u64::MAX }), Bound::Excluded(MemKey { key: to.clone(), version: u64::MAX }));
        self.map.range::<MemKey, _>(range).filter(|e| e.key().version < version).map(|e| e.key().key.len() + e.value().size()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn last_key(&self) -> Option<Bytes> {
        self.map.back().map(|e| e.key().key.clone())
    }

    /// The newest version of `key` up to `snapshot`.
    pub fn get(&self, key: &[u8], snapshot: u64) -> Option<(u64, Value)> {
        if self.map.is_empty() {
            return None;
        }
        let from = MemKey { key: Bytes::copy_from_slice(key), version: snapshot };
        let e = self.map.lower_bound(Bound::Included(&from))?;
        (e.key().key == key).then(|| (e.key().version, e.value().clone()))
    }

    /// The next rows of `from..to` in order (all versions), about `n`: a key's versions are never
    /// parted. Empty: there are none.
    pub fn batch(&self, from: &Bytes, to: &Bytes, backward: bool, n: usize) -> Vec<Row> {
        if from >= to {
            return Vec::new();
        }
        let range = (Bound::Included(MemKey { key: from.clone(), version: u64::MAX }), Bound::Excluded(MemKey { key: to.clone(), version: u64::MAX }));
        let mut it = self.map.range::<MemKey, _>(range);
        let mut out: Vec<Row> = Vec::new();
        let mut take = |e: crossbeam_skiplist::map::Entry<'_, MemKey, Value>| {
            if out.len() >= n && out.last().is_some_and(|l| l.0 != e.key().key) {
                return false;
            }
            out.push((e.key().key.clone(), e.key().version, e.value().clone()));
            true
        };
        if backward { it.rev().all(&mut take) } else { it.all(&mut take) };
        out
    }

    /// Whether a commit after `since` changed a key in `from..to`.
    pub fn changed_since(&self, from: &Bytes, to: &Bytes, since: u64) -> bool {
        let range = (Bound::Included(MemKey { key: from.clone(), version: u64::MAX }), Bound::Excluded(MemKey { key: to.clone(), version: u64::MAX }));
        from < to && self.map.range::<MemKey, _>(range).any(|e| e.key().version > since)
    }

    /// How many rows a range has now, and about their bytes. More than `most` entries aren't looked at: guessed then, between
    /// what was seen and all there is in here, other tables too.
    /// Rows of the tables below that were changed or deleted in here are counted there as well: only reading them would tell.
    pub fn estimate(&self, from: &Bytes, to: &Bytes, most: usize) -> (u64, u64) {
        if from >= to {
            return (0, 0);
        }
        let range = (Bound::Included(MemKey { key: from.clone(), version: u64::MAX }), Bound::Excluded(MemKey { key: to.clone(), version: u64::MAX }));
        let (mut seen, mut rows, mut last) = (0, 0, None::<crossbeam_skiplist::map::Entry<'_, MemKey, Value>>);
        for e in self.map.range::<MemKey, _>(range) {
            // A key's newest version comes first, and says whether there is a row.
            if last.as_ref().is_none_or(|l| l.key().key != e.key().key) {
                rows += usize::from(!matches!(e.value(), Value::Delete));
                last = Some(e);
            }
            seen += 1;
            if seen >= most {
                rows += (self.map.len().saturating_sub(seen) * rows / seen) / 2;
                break;
            }
        }
        (rows as u64, (self.bytes() / self.map.len().max(1) * rows) as u64)
    }
}
