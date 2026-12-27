//! A transaction's own changes, until it commits: a map in memory with what it takes to undo, and
//! sorted files once that gets too large.
//!
//! Every change has a number. Going back to a savepoint undoes the changes with higher numbers: in
//! memory by restoring what was there, in files by not looking at those numbers.

use crate::codec::Value;
use crate::db::Store;
use crate::mem::Row;
use crate::merge::{Head, Merge, OWN, Run};
use crate::table::{Table, TableWriter};
use crate::{Error, Result, after};
use bytes::Bytes;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

#[derive(Clone)]
struct Slot {
    n: u64,
    value: Value,
}

struct Undo {
    n: u64,
    key: Bytes,
    before: Option<Slot>,
}

#[derive(Default)]
pub struct Writes {
    map: BTreeMap<Bytes, Slot>,
    undo: Vec<Undo>,
    /// The last change's number.
    pub n: u64,
    /// Every change up to this one was undone. (Files may have them still: that says whose their keys are.)
    base: u64,
    /// The last savepoint's: a key changed twice since needs only one undo.
    mark: u64,
    bytes: usize,
    /// On disk, oldest first, with how often each was merged.
    pub runs: Vec<(u32, Run)>,
    /// Numbers that were undone, of changes that may be on disk.
    pub undone: Arc<Vec<(u64, u64)>>,
    /// Dropped ranges, with the number of the drop: it takes this transaction's earlier rows too.
    pub drops: Vec<OwnDrop>,
    /// Counts what changes where the rows are, or takes some back: a cursor looks again then.
    pub moves: u64,
}

pub type OwnDrop = (u64, Bytes, Bytes);

/// Whether change `n` of `key` was dropped by the same transaction.
pub fn dropped(drops: &[OwnDrop], key: &[u8], n: u64) -> bool {
    drops.iter().any(|(at, from, to)| n < *at && from <= key && key < &to[..])
}

/// What a row costs beside its bytes.
const OVERHEAD: usize = 160;
/// Files merged into one.
const FAN: usize = 8;

impl Writes {
    pub fn is_empty(&self) -> bool {
        self.n == self.base
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn put(&mut self, key: Bytes, value: Value) {
        self.n += 1;
        self.bytes += key.len() + value.size() + OVERHEAD;
        let before = self.map.insert(key.clone(), Slot { n: self.n, value });
        match before {
            // Its undo is there already.
            Some(b) if b.n > self.mark => self.bytes -= key.len() + b.value.size() + OVERHEAD,
            before => self.undo.push(Undo { n: self.n, key, before }),
        }
    }

    pub fn savepoint(&mut self) -> u64 {
        self.mark = self.n;
        self.n
    }

    pub fn rollback_to(&mut self, to: u64) {
        self.moves += u64::from(self.n > to);
        while let Some(u) = self.undo.pop_if(|u| u.n > to) {
            let gone = match u.before {
                Some(b) => self.map.insert(u.key.clone(), b),
                None => self.map.remove(&u.key),
            };
            if let Some(g) = gone {
                self.bytes -= u.key.len() + g.value.size() + OVERHEAD;
            }
        }
        if !self.runs.is_empty() && self.n > to {
            Arc::make_mut(&mut self.undone).push((to + 1, self.n));
        }
        self.drops.retain(|d| d.0 <= to);
        self.mark = to;
        if to <= self.base {
            self.base = self.n;
        }
    }

    pub fn get(&self, key: &[u8]) -> Option<Value> {
        self.map.get(key).map(|s| s.value.clone())
    }

    /// See [`crate::mem::Mem::batch`].
    pub fn batch(&self, from: &Bytes, to: &Bytes, backward: bool, n: usize) -> Vec<Row> {
        if from >= to {
            return Vec::new();
        }
        let it = self.map.range::<Bytes, _>((Bound::Included(from), Bound::Excluded(to)));
        let row = |(k, s): (&Bytes, &Slot)| (k.clone(), OWN + s.n, s.value.clone());
        if backward { it.rev().take(n).map(row).collect() } else { it.take(n).map(row).collect() }
    }

    /// The rows of a transaction that is all in memory.
    pub fn take_rows(&mut self) -> Vec<(Bytes, Value)> {
        let rows = std::mem::take(&mut self.map).into_iter();
        rows.filter(|(k, s)| !dropped(&self.drops, k, s.n)).map(|(k, s)| (k, s.value)).collect()
    }

    /// Everything in memory as a file has it: with the values a savepoint may bring back.
    pub fn sorted(&self) -> Vec<Row> {
        let mut rows: Vec<Row> = self.map.iter().map(|(k, s)| (k.clone(), s.n, s.value.clone())).collect();
        rows.extend(self.undo.iter().filter_map(|u| u.before.as_ref().map(|b| (u.key.clone(), b.n, b.value.clone()))));
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        rows.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        rows
    }

    /// Just after the last key.
    pub fn end(&self) -> Bytes {
        let on_disk = self.runs.iter().filter_map(|(_, r)| r.last()).map(|t| &t.meta.last).max();
        on_disk.max(self.map.keys().next_back()).map_or_else(Bytes::new, |k| after(k))
    }

    pub fn disk_bytes(&self) -> u64 {
        self.runs.iter().flat_map(|(_, r)| r.iter()).map(|t| t.meta.size).sum()
    }

    /// Its keys in memory are in `run` now.
    pub fn spilled(&mut self, run: Run) {
        self.runs.push((0, run));
        self.map.clear();
        self.undo.clear();
        self.bytes = 0;
        self.moves += 1;
    }
}

/// The value of `key` in files, if one of them has it.
pub async fn get_on_disk(runs: &[(u32, Run)], undone: &[(u64, u64)], key: &[u8]) -> Result<Option<Value>> {
    for (_, run) in runs.iter().rev() {
        for t in run.iter().filter(|t| t.meta.first <= key && key <= &t.meta.last[..]) {
            let mut at = u64::MAX;
            while let Some((n, value)) = t.get(key, at).await? {
                match undone.iter().find(|(a, b)| *a <= n && n <= *b) {
                    None => return Ok(Some(value)),
                    Some((first, _)) => at = first - 1,
                }
            }
        }
    }
    Ok(None)
}

/// The first (or last) key from `from` to `to` that files have, also if its changes were undone: the
/// transaction keeps the lock.
pub async fn on_disk_between(runs: &[(u32, Run)], from: &Bytes, to: &Bytes, last: bool) -> Result<Option<Bytes>> {
    if from >= to {
        return Ok(None);
    }
    let mut merge = Merge::new(runs.iter().map(|(_, r)| Head::run(r.clone(), from, to, last, 1)).collect(), last);
    let mut key = Vec::new();
    Ok(merge.next_all(&mut key, &mut Vec::new()).await?.then(|| key.into()))
}

/// Write [`Writes::sorted`] to a file.
pub async fn spill(store: Arc<Store>, rows: Vec<Row>) -> Result<Run> {
    let bytes = rows.iter().map(|r| r.0.len() + r.2.size() + 16).sum();
    let table = tokio::task::spawn_blocking(move || {
        let mut w = TableWriter::new(store.options.block_bytes, bytes);
        for (key, n, value) in &rows {
            w.add(key, *n, value)?;
        }
        to_file(&store, w)
    });
    Ok(Arc::new(vec![table.await.map_err(anyhow::Error::from)??]))
}

fn to_file(store: &Arc<Store>, w: TableWriter) -> Result<Arc<Table>> {
    let path = store.spill_file().ok_or(Error::TooLarge(store.options.tx_memory as u64))?;
    let (bytes, meta) = w.finish()?;
    std::fs::write(&path, &bytes).map_err(|e| anyhow::anyhow!("a transaction's changes to {}: {e}", path.display()))?;
    Ok(Table::new(&store.cache, meta, Some(path)))
}

/// The runs that are to become one now, if any: the last ones, equally often merged.
pub fn to_merge(runs: &[(u32, Run)]) -> Option<(usize, u32)> {
    let last = runs.last()?.0;
    let n = runs.iter().rev().take_while(|r| r.0 == last).count();
    (n >= FAN).then(|| (runs.len() - n, last + 1))
}

/// Merge runs, keeping all that wasn't undone. Of a key that only has undone changes one stays: that
/// it's there says that the transaction has it locked.
pub async fn merge(store: &Arc<Store>, runs: &[(u32, Run)], undone: &[(u64, u64)]) -> Result<Run> {
    let _room = store.work.files(runs.len(), false).await;
    let window = store.work.window(runs.len());
    let mut merge = Merge::new(runs.iter().map(|(_, r)| Head::whole_run(r.clone(), window)).collect(), false);
    let bytes = runs.iter().flat_map(|(_, r)| r.iter()).map(|t| t.meta.size as usize).sum::<usize>().min(store.options.table_bytes);
    let new = || TableWriter::new(store.options.block_bytes, bytes);
    let (mut key, mut versions, mut out, mut w) = (Vec::new(), Vec::new(), Vec::new(), new());
    let file = async |w: TableWriter| {
        let store = store.clone();
        tokio::task::spawn_blocking(move || to_file(&store, w)).await.map_err(anyhow::Error::from)?
    };
    let mut blocks = 0;
    while merge.next_all(&mut key, &mut versions).await? {
        let is_undone = |n: &u64| undone.iter().any(|(a, b)| a <= n && n <= b);
        match versions.iter().any(|v| !is_undone(&v.0)) {
            true => versions.retain(|v| !is_undone(&v.0)),
            false => versions.truncate(1),
        }
        if w.size() >= store.options.table_bytes && !versions.is_empty() {
            out.push(file(std::mem::replace(&mut w, new())).await?);
        }
        for (n, v) in versions.drain(..) {
            w.add(&key, n, &v)?;
        }
        if w.size() >> 16 != blocks {
            blocks = w.size() >> 16;
            tokio::task::yield_now().await;
        }
    }
    if !w.is_empty() {
        out.push(file(w).await?);
    }
    Ok(Arc::new(out))
}

/// The heads of what is on disk.
pub fn disk_heads(runs: &[(u32, Run)], undone: &Arc<Vec<(u64, u64)>>, from: &Bytes, to: &Bytes, backward: bool, window: usize) -> Vec<Head> {
    runs.iter().map(|(_, r)| Head::own_run(r.clone(), undone.clone(), from, to, backward, window)).collect()
}

