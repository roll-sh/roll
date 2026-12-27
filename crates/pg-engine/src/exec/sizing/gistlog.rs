//! GiST point_ops / range_ops indexes' history (`RelFiles::gist_logs`): the entries the
//! index's build wrote, then every entry inserted since and every VACUUM's removals, in
//! the order they happened. The index's model replays it (`replay`), so the dead entries
//! PostgreSQL's tree keeps until VACUUM split its pages as they did there, and VACUUM
//! empties and deletes pages as gistbulkdelete does: the model's page count and its scans'
//! order follow updates and deletes.
//!
//! A history is kept only while it accounts for the table: every row a snapshot sees must
//! have its latest entry there, with the key it has now, or the model is built from the
//! rows instead (and the history started again from that build).

use crate::catalog::gistsim::{Gist, Key, sorted_build_rows};
use crate::catalog::heapsim::Tid;
use std::collections::{HashMap, HashSet};

/// Entries a history may hold (about 50 bytes each); past it, the index's model is built
/// from its rows.
pub const MAX_ENTRIES: usize = 1 << 20;

/// No tuple's place (`GistLog::entries`).
pub const GONE: Tid = (u32::MAX, 0);

#[derive(Clone, Default)]
pub struct GistLog {
    /// Its own among the histories there were (`number`).
    number: u64,
    /// The build's entries, in heap (TID) order.
    build: Vec<(Tid, Option<Key>)>,
    ops: Vec<Op>,
    entries: usize,
    vacuums: usize,
    kills: usize,
}

#[derive(Clone)]
pub enum Op {
    /// gistdoinsert of an entry for the heap tuple at this TID.
    Insert(Tid, Option<Key>),
    /// gistbulkdelete of the entries of these heap tuples.
    Vacuum(Vec<Tid>),
    /// gistkillitems of these entries (by number: the build's, then the insertions').
    Kill(Vec<u32>),
}

impl GistLog {
    /// A history starting with a build of these entries (in TID order), then these
    /// insertions.
    pub fn new(build: Vec<(Tid, Option<Key>)>, inserted: Vec<(Tid, Option<Key>)>) -> GistLog {
        let entries = build.len() + inserted.len();
        static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let number = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        GistLog { number, build, ops: inserted.into_iter().map(|(t, k)| Op::Insert(t, k)).collect(), entries, vacuums: 0, kills: 0 }
    }

    /// Which history this is: one started again has another number.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The tuple each entry names, by entry; `GONE` for one a VACUUM removed (its tuple's place may be
    /// another row's since, which has no entry where a partial index leaves it out).
    pub fn entries(&self) -> Vec<Tid> {
        let mut out: Vec<Tid> = self.build.iter().map(|b| b.0).collect();
        let mut at: HashMap<Tid, Vec<usize>> = HashMap::new();
        if self.vacuums > 0 {
            out.iter().enumerate().for_each(|(e, t)| at.entry(*t).or_default().push(e));
        }
        for op in &self.ops {
            match op {
                Op::Insert(t, _) => {
                    if self.vacuums > 0 {
                        at.entry(*t).or_default().push(out.len());
                    }
                    out.push(*t);
                }
                Op::Vacuum(tids) => {
                    for e in tids.iter().filter_map(|t| at.remove(t)).flatten() {
                        out[e] = GONE;
                    }
                }
                Op::Kill(_) => {}
            }
        }
        out
    }

    /// Each entry's key, by entry.
    pub fn keys(&self) -> impl Iterator<Item = Option<Key>> + '_ {
        self.build.iter().map(|b| b.1).chain(self.ops.iter().filter_map(|o| match o {
            Op::Insert(_, k) => Some(*k),
            Op::Vacuum(_) | Op::Kill(_) => None,
        }))
    }

    /// The last entry of each tuple `of` says yes to, in the order they were inserted.
    pub fn last_entries(&self, of: impl Fn(Tid) -> bool) -> Vec<(Tid, Option<Key>)> {
        let mut seen = HashSet::new();
        let inserted = self.ops.iter().rev().filter_map(|o| match o {
            Op::Insert(t, k) => Some((*t, *k)),
            Op::Vacuum(_) | Op::Kill(_) => None,
        });
        let mut out: Vec<_> = inserted.chain(self.build.iter().rev().copied()).filter(|(t, _)| of(*t) && seen.insert(*t)).collect();
        out.reverse();
        out
    }

    /// The operations after the first `n`.
    pub fn since(&self, n: usize) -> &[Op] {
        self.ops.get(n..).unwrap_or(&[])
    }

    /// An entry was inserted for the heap tuple at `tid` (false: the history is full).
    pub fn insert(&mut self, tid: Tid, key: Option<Key>) -> bool {
        self.entries += 1;
        self.ops.push(Op::Insert(tid, key));
        self.entries <= MAX_ENTRIES
    }

    /// VACUUM removed the entries of these heap tuples.
    pub fn vacuum(&mut self, dead: &[Tid]) {
        self.vacuums += 1;
        self.ops.push(Op::Vacuum(dead.to_vec()));
    }

    /// A scan marked these entries LP_DEAD.
    pub fn kill(&mut self, entries: Vec<u32>) {
        self.kills += 1;
        self.ops.push(Op::Kill(entries));
    }

    /// The heap tuples entries `es` (ascending) name.
    pub fn tids(&self, es: &[u32]) -> Vec<(u32, Tid)> {
        let inserted = self.ops.iter().filter_map(|o| match o {
            Op::Insert(t, _) => Some(t),
            _ => None,
        });
        let mut want = es.iter().peekable();
        let mut out = Vec::with_capacity(es.len());
        for (e, t) in self.build.iter().map(|(t, _)| t).chain(inserted).enumerate() {
            while want.next_if(|&&w| (w as usize) < e).is_some() {}
            if want.next_if(|&&w| w as usize == e).is_some() {
                out.push((e as u32, *t));
            }
            if want.peek().is_none() {
                break;
            }
        }
        out
    }

    /// Its entries, VACUUMs and kills: a model built before it grew is stale (an aborted
    /// transaction's entries, a VACUUM or a scan's kills change the index without a commit).
    pub fn version(&self) -> usize {
        self.entries + self.vacuums + self.kills
    }

    /// The index as the history built it, with the data key of each live entry's row (by
    /// entry, empty for one whose tuple is dead or another version than the one `rows`
    /// has), when every row of `rows` ((the TID index entries name, the HOT chain's root),
    /// data key, key) has its latest entry here with the same key. None: it doesn't.
    pub fn replay(&self, rows: &[(Tid, Vec<u8>, Option<Key>)]) -> Option<(Gist, Vec<Vec<u8>>)> {
        // Each TID's latest entry not removed by a VACUUM (a TID is reused only after one).
        let mut tids: Vec<Tid> = Vec::with_capacity(self.entries);
        let mut keys: Vec<Option<Key>> = Vec::with_capacity(self.entries);
        let mut latest: HashMap<Tid, u32> = HashMap::with_capacity(rows.len());
        for (t, k) in self.build.iter().map(|(t, k)| (t, k)).chain(self.ops.iter().filter_map(|o| match o {
            Op::Insert(t, k) => Some((t, k)),
            Op::Vacuum(_) | Op::Kill(_) => None,
        })) {
            tids.push(*t);
            keys.push(*k);
        }
        let mut e = 0u32;
        for t in &tids[..self.build.len()] {
            latest.insert(*t, e);
            e += 1;
        }
        for o in &self.ops {
            match o {
                Op::Insert(t, _) => {
                    latest.insert(*t, e);
                    e += 1;
                }
                Op::Vacuum(dead) => dead.iter().for_each(|t| {
                    latest.remove(t);
                }),
                Op::Kill(_) => {}
            }
        }
        let mut data = vec![Vec::new(); tids.len()];
        for (t, dkey, key) in rows {
            let e = *latest.get(t)? as usize;
            if keys[e] != *key {
                return None;
            }
            data[e] = dkey.clone();
        }
        let mut g = sorted_build_rows(self.build.iter().enumerate().map(|(i, (_, k))| (*k, i as u32)).collect());
        let mut e = self.build.len();
        for o in &self.ops {
            match o {
                Op::Insert(_, k) => {
                    g.insert_row(*k, e as u32);
                    e += 1;
                }
                Op::Vacuum(dead) => {
                    let dead: HashSet<Tid> = dead.iter().copied().collect();
                    let n = e;
                    g.vacuum(&|r| (r as usize) < n && dead.contains(&tids[r as usize]));
                }
                Op::Kill(rows) => g.kill(&rows.iter().copied().collect()),
            }
        }
        Some((g, data))
    }
}
