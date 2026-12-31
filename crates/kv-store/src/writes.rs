//! A transaction's own changes, until it commits: a map in memory with what it takes to undo, and
//! sorted files once that gets too large.
//!
//! Every change has a number. Going back to a savepoint undoes the changes with higher numbers: in
//! memory by restoring what was there, in files by not looking at those numbers.

use crate::codec::{Large, Pieces, Value, seal_to};
use crate::db::Store;
use crate::mem::Row;
use crate::merge::{Head, Merge, OWN, Run};
use crate::table::{Local, Table, TableWriter};
use crate::{Error, Result, after};
use bytes::Bytes;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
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
    /// How many rows that is, with [`OVERHEAD`] for each.
    rows: usize,
    /// In files, of values that are too large to be here ([`Large::local`]).
    pub beside: u64,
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

/// What was in memory until a file had it, only to be let go of. That takes as long as making it did.
pub struct Old {
    _map: BTreeMap<Bytes, Slot>,
    _undo: Vec<Undo>,
}

/// How far [`Writes::copy`] got.
pub struct Copied {
    rows: Vec<Row>,
    map_done: bool,
    /// How many of these, if any are wanted.
    undo: Option<usize>,
}

/// So many rows at a time are done while others can't have the lock they are behind: well under a millisecond's work.
pub const PART: usize = 500;

/// Whether change `n` of `key` was dropped by the same transaction.
pub fn dropped(drops: &[OwnDrop], key: &[u8], n: u64) -> bool {
    drops.iter().any(|(at, from, to)| n < *at && from <= key && key < &to[..])
}

/// The file of a value that is too large for memory.
fn local(v: &Value) -> Option<&Arc<Local>> {
    if let Value::Large(l) = v { l.local.as_ref() } else { None }
}

pub fn beside(v: &Value) -> u64 {
    local(v).map_or(0, |l| l.bytes)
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

    /// About how much larger the database is once these are stored. (Files count whole, also what was undone since.)
    pub fn row_bytes(&self) -> u64 {
        (self.bytes - self.rows * OVERHEAD) as u64 + self.disk_bytes()
    }

    pub fn put(&mut self, key: Bytes, value: Value) {
        self.n += 1;
        self.bytes += key.len() + value.size() + OVERHEAD;
        self.rows += 1;
        self.beside += beside(&value);
        let before = self.map.insert(key.clone(), Slot { n: self.n, value });
        match before {
            // Its undo is there already.
            Some(b) if b.n > self.mark => {
                self.bytes -= key.len() + b.value.size() + OVERHEAD;
                self.rows -= 1;
                self.beside -= beside(&b.value);
            }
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
                self.rows -= 1;
                self.beside -= beside(&g.value);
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

    /// Changes with every change, also one that is taken back.
    pub fn at(&self) -> (u64, u64) {
        (self.n, self.moves)
    }

    /// So many that whatever is done with each isn't done between two turns.
    pub fn are_many(&self) -> bool {
        self.map.len().max(self.undo.len()) > PART
    }

    /// The next [`PART`] of what is in memory. False: that was all.
    pub fn copy(&self, to: &mut Copied) -> bool {
        if !to.map_done {
            let from = to.rows.last().map_or(Bound::Unbounded, |r| Bound::Excluded(r.0.clone()));
            let was = to.rows.len();
            if was == 0 {
                to.rows.reserve_exact(self.map.len() + to.undo.map_or(0, |_| self.undo.len()));
            }
            to.rows.extend(self.map.range((from, Bound::Unbounded)).take(PART).map(|(k, s)| (k.clone(), s.n, s.value.clone())));
            to.map_done = to.rows.len() < was + PART;
            return !to.map_done || to.undo.is_some();
        }
        let Some(from) = to.undo else { return false };
        let part = self.undo.iter().skip(from).take(PART);
        to.rows.extend(part.filter_map(|u| u.before.as_ref().map(|b| (u.key.clone(), b.n, b.value.clone()))));
        to.undo = Some(from + PART);
        from + PART < self.undo.len()
    }

    /// Just after the last key.
    pub fn end(&self) -> Bytes {
        let on_disk = self.runs.iter().filter_map(|(_, r)| r.last()).map(|t| &t.meta.last).max();
        on_disk.max(self.map.keys().next_back()).map_or_else(Bytes::new, |k| after(k))
    }

    /// All it has on disk.
    pub fn disk_bytes(&self) -> u64 {
        let locals: BTreeMap<_, _> = self.tables().flat_map(|t| &t.local).map(|l| (&l.name, l.bytes)).collect();
        self.tables().map(|t| t.meta.size).sum::<u64>() + locals.values().sum::<u64>() + self.beside
    }

    /// Of that its tables, and the largest of the values beside them.
    pub fn table_bytes(&self) -> (usize, usize) {
        let here = self.map.values().filter(|_| self.beside > 0).filter_map(|s| local(&s.value));
        let largest = self.tables().flat_map(|t| &t.local).chain(here).map(|l| l.largest).max();
        (self.tables().map(|t| t.meta.size).sum::<u64>() as usize, largest.unwrap_or(0) as usize)
    }

    fn tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.runs.iter().flat_map(|(_, r)| r.iter())
    }

    /// Its keys in memory are in `run` now.
    pub fn spilled(&mut self, run: Run) -> Old {
        self.runs.push((0, run));
        (self.bytes, self.rows) = (0, 0);
        self.beside = 0;
        self.moves += 1;
        Old { _map: std::mem::take(&mut self.map), _undo: std::mem::take(&mut self.undo) }
    }
}

impl Copied {
    /// With the values that a savepoint may bring back.
    pub fn for_a_file() -> Self {
        Self { rows: Vec::new(), map_done: false, undo: Some(0) }
    }

    /// Only what is there now.
    pub fn for_the_log() -> Self {
        Self { undo: None, ..Self::for_a_file() }
    }

    /// In a table's order.
    pub fn sorted(self) -> Vec<Row> {
        let mut rows = self.rows;
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        rows.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        rows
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

/// Write [`Copied::sorted`] to files: a table, and one of the large values that it names. Blocks.
pub fn spill(store: &Arc<Store>, rows: &[Row]) -> Result<Run> {
    let is_large = |v: &Value| matches!(v, Value::Put(b) if b.len() >= store.options.large_value);
    let bytes = rows.iter().map(|r| r.0.len() + 40 + if is_large(&r.2) { 0 } else { r.2.size() }).sum();
    let (mut w, mut values) = (TableWriter::new(store.options.block_bytes, bytes), None);
    for (key, n, value) in rows {
        match value {
            Value::Put(b) if is_large(value) => {
                let to = match &mut values {
                    Some(v) => v,
                    none => none.insert(Values::new(store)?),
                };
                w.add(key, *n, &Value::Large(to.add(std::slice::from_ref(b))?))?;
            }
            v => w.add(key, *n, v)?,
        }
    }
    let files = rows.iter().filter_map(|r| local(&r.2).cloned()).chain(values.map(|v| Arc::new(v.local)));
    Ok(Arc::new(vec![to_file(store, w, files.collect())?]))
}

/// Write one value to a file of its own.
pub async fn spill_value(store: Arc<Store>, value: Pieces) -> Result<Value> {
    let written = tokio::task::spawn_blocking(move || {
        let mut to = Values::new(&store)?;
        let l = to.add(&value.0)?;
        Ok(Value::Large(Large { local: Some(Arc::new(to.local)), ..l }))
    });
    written.await.map_err(anyhow::Error::from)?
}

/// `local`: where its large values may be.
fn to_file(store: &Arc<Store>, w: TableWriter, mut local: Vec<Arc<Local>>) -> Result<Arc<Table>> {
    let (_, path) = store.spill_file().ok_or(Error::TooLarge(store.options.tx_memory as u64))?;
    let (bytes, meta) = w.finish()?;
    if let Err(e) = create(&path).and_then(|mut f| f.write_all(&bytes)) {
        let _ = std::fs::remove_file(&path);
        return Err(unwritten(e));
    }
    local.retain(|l| meta.large.contains_key(&*l.name));
    Ok(Table::with(&store.cache, meta, Some(path), local))
}

/// A file that only this process's user may read: it is a customer's rows.
fn create(path: &std::path::Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options().write(true).create_new(true).mode(0o600).open(path)
}

fn unwritten(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::NoRoom,
        _ => Error::Storage(anyhow::Error::new(e).context("a large transaction's changes couldn't be written to this machine's disk")),
    }
}

/// Writes large values to a file, each sealed.
struct Values {
    local: Local,
    file: File,
    small: Vec<u8>,
}

/// Up to this size a value is packed in memory, and a larger one as it is written.
const AT_ONCE: usize = 1 << 20;

impl Values {
    fn new(store: &Arc<Store>) -> Result<Values> {
        let (n, path) = store.spill_file().ok_or(Error::TooLarge(store.options.tx_memory as u64))?;
        let file = create(&path).map_err(unwritten)?;
        Ok(Values { local: Local::new(&store.cache, n, path), file, small: Vec::new() })
    }

    fn add(&mut self, value: &[Bytes]) -> Result<Large> {
        let (offset, raw) = (self.local.bytes, value.iter().map(Bytes::len).sum::<usize>());
        let stored = if let [value] = value && raw <= AT_ONCE {
            self.small.clear();
            let n = seal_to(&mut self.small, value)?;
            self.file.write_all(&self.small).map(|()| n as u64)
        } else {
            self.pack(value, raw as u64, offset)
        };
        let stored = stored.map_err(unwritten)?;
        self.local.grew(stored);
        let fits = |n: u64| u32::try_from(n).map_err(anyhow::Error::from);
        Ok(Large { local: None, object: self.local.name.clone(), offset, stored: fits(stored)?, raw: fits(raw as u64)? })
    }

    /// As [`crate::codec::seal`] does it, but straight to the file.
    fn pack(&mut self, value: &[Bytes], raw: u64, offset: u64) -> io::Result<u64> {
        let mut z = zstd::stream::write::Encoder::new(Summed { file: &self.file, crc: 0, n: 0 }, 1)?;
        z.set_pledged_src_size(Some(raw))?;
        z.include_contentsize(true)?;
        value.iter().try_for_each(|p| z.write_all(p))?;
        let mut to = z.finish()?;
        if to.n >= raw {
            // It got no smaller: as it is, then.
            self.file.seek(SeekFrom::Start(offset))?;
            self.file.set_len(offset)?;
            to = Summed { file: &self.file, crc: 0, n: 0 };
            value.iter().try_for_each(|p| to.write_all(p))?;
        }
        let (crc, n) = (to.crc, to.n);
        self.file.write_all(&crc.to_le_bytes())?;
        Ok(n + 4)
    }
}

/// Knows the checksum of what went through it.
struct Summed<'a> {
    file: &'a File,
    crc: u32,
    n: u64,
}

impl Write for Summed<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.file.write(b)?;
        self.crc = crc32c::crc32c_append(self.crc, &b[..n]);
        self.n += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The runs that are to become one now, if any: the last ones, equally often merged.
pub fn to_merge(runs: &[(u32, Run)]) -> Option<(usize, u32)> {
    let last = runs.last()?.0;
    let n = runs.iter().rev().take_while(|r| r.0 == last).count();
    (n >= FAN).then(|| (runs.len() - n, last + 1))
}

/// Merge runs, keeping all that wasn't undone. Of a key that only has undone changes one stays: that
/// it's there says that the transaction has it locked. Large values stay in the files they are in.
pub async fn merge(store: &Arc<Store>, runs: &[(u32, Run)], undone: &[(u64, u64)]) -> Result<Run> {
    let _room = store.work.files(runs.len(), 0).await;
    let mut local: Vec<Arc<Local>> = runs.iter().flat_map(|(_, r)| r.iter()).flat_map(|t| t.local.iter().cloned()).collect();
    local.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    local.dedup_by(|a, b| a.name == b.name);
    let window = store.work.window(runs.len());
    let mut merge = Merge::new(runs.iter().map(|(_, r)| Head::whole_run(r.clone(), window)).collect(), false);
    let bytes = runs.iter().flat_map(|(_, r)| r.iter()).map(|t| t.meta.size as usize).sum::<usize>().min(store.options.table_bytes);
    let new = || TableWriter::new(store.options.block_bytes, bytes);
    let (mut key, mut versions, mut out, mut w) = (Vec::new(), Vec::new(), Vec::new(), new());
    let file = async |w: TableWriter| {
        let (store, local) = (store.clone(), local.clone());
        tokio::task::spawn_blocking(move || to_file(&store, w, local)).await.map_err(anyhow::Error::from)?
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

