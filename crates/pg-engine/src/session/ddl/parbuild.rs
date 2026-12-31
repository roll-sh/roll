//! Parallel btree builds (PostgreSQL's `_bt_parallel_build`): a big table's rows are cut into
//! key ranges that the leader and `max_parallel_maintenance_workers`' workers read, each
//! decoding its rows, measuring them (`Ddl::measure_rows_with`'s numbers) and sorting its
//! entries; the sorted entries go in merged, as one linked run (`Txn::put_index_run`), and a unique
//! index's duplicates are found merging them, the one reported the serial build's (the key
//! whose second row comes first in the table's order). Only for an index of plain columns
//! without a predicate. A modelled table keeps its btree keys too. For integer keys the
//! leader can use the same sorted run on its own, without starting parallel workers.
//!
//! BRIN and GIN builds of such a table measure it the same way (`Ddl::measure_am_parallel`:
//! no entries to write, each participant's part of the access method's measure merged).

use super::Ddl;
use super::vacuum::RowMeasure;
use crate::catalog::btsim::{Btree, Key, OrderedBuild};
use crate::catalog::heapsim::{Heap, Tid};
use std::ops::Range;
use crate::catalog::{Index, Table, relsize};
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::BoundIndex;
use crate::storage::keys::KeyColl;
use crate::types::{DataType, Value};
use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::sync::Mutex;
use super::idxprogress::IndexProgress;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// One participant's index entries: the entry keys back to back in `data`; each entry's
/// (its key's 16 bytes after the index's prefix, offset, key length | tail length << 16 |
/// `CHECKED`) in `ents`, sorted by key at the end. Its value, the row's data key, is the
/// table's prefix and the key's tail (`index_entry_key`). `sized`: each key is followed in
/// `data` by its index tuple's size, two bytes (`Plan::fused`).
#[derive(Default)]
struct Entries {
    data: Vec<u8>,
    ents: Vec<Ent>,
    sized: bool,
}

/// An entry whose key values take part in the unique check (none null, or NULLS NOT
/// DISTINCT).
const CHECKED: u32 = 1 << 31;

/// The key length in an entry's lengths word where its lengths don't fit there: they are in the eight
/// bytes before the key, the key's and the tail's. (A long text that compresses below a btree's limit
/// has such a key, and is such a tail where the rows are kept by it: `PK_CLUSTERED`.)
const WIDE: u32 = 0xffff;

/// (Two words, not a `u128`: its 16-byte alignment made an entry 32 bytes.)
type Ent = ([u64; 2], u32, u32);

/// An entry key's 16 bytes after the index's 8-byte prefix, zero-padded, as two big-endian
/// words: entries sort by them, then by the keys where they tie.
fn words(k: &[u8]) -> [u64; 2] {
    let mut w = [0u8; 16];
    let rest = k.get(8..).unwrap_or(&[]);
    let n = rest.len().min(16);
    w[..n].copy_from_slice(&rest[..n]);
    let word = |b: &[u8]| u64::from_be_bytes(b.try_into().unwrap());
    [word(&w[..8]), word(&w[8..])]
}

/// Whether the first `n` (at most 16) of the 16 bytes two entries' sort words hold are equal.
#[inline]
fn head_eq(a: [u64; 2], b: [u64; 2], n: usize) -> bool {
    let x = ((a[0] ^ b[0]) as u128) << 64 | (a[1] ^ b[1]) as u128;
    n == 0 || x >> (128 - 8 * n.min(16) as u32) == 0
}

/// The first `n` of the 16 bytes an entry's sort words hold as one big-endian number,
/// zero-padded: `btest::key_prefix` of the entry's key values, `n` bytes after the index's
/// prefix, without reading them.
#[inline]
fn head_prefix(w: [u64; 2], n: usize) -> u128 {
    let x = (w[0] as u128) << 64 | w[1] as u128;
    if n >= 16 { x } else { x & !(u128::MAX >> (8 * n as u32)) }
}

/// What an entry's key says beside its bytes: how many of them, at its end, are the row's (its data
/// key's), and whether its values take part in the unique check (`CHECKED`).
#[derive(Clone, Copy)]
struct RowPart {
    tail: usize,
    checked: bool,
}

/// The key's and the tail's length of an entry with lengths word `lens`; `wide`: the eight bytes before
/// a `WIDE` one's key.
#[inline]
fn lengths(lens: u32, wide: impl FnOnce() -> [u8; 8]) -> (usize, usize) {
    match lens & 0xffff {
        WIDE => {
            let w = u64::from_le_bytes(wide());
            (w as u32 as usize, (w >> 32) as usize)
        }
        n => (n as usize, ((lens & !CHECKED) >> 16) as usize),
    }
}

impl Entries {
    fn push(&mut self, k: &[u8], tail: usize, checked: bool) {
        let at = self.data.len();
        self.data.extend_from_slice(k);
        self.push_at(at, tail, checked);
    }

    /// An entry whose key was appended to `data` from `at` on.
    fn push_at(&mut self, mut at: usize, tail: usize, checked: bool) {
        let n = self.data.len() - at;
        let mut lens = n as u32 | (tail as u32) << 16;
        if n >= WIDE as usize || tail >= (CHECKED >> 16) as usize {
            self.data.splice(at..at, (n as u64 | (tail as u64) << 32).to_le_bytes());
            at += 8;
            lens = WIDE;
        }
        let k = &self.data[at..];
        let lens = lens | if checked { CHECKED } else { 0 };
        self.ents.push((words(k), at as u32, lens));
    }

    /// What the entries hold in memory.
    fn bytes(&self) -> usize {
        self.data.len() + self.ents.len() * std::mem::size_of::<Ent>()
    }

    fn key(&self, e: Ent) -> &[u8] {
        &self.data[e.1 as usize..self.end(e)]
    }

    /// Where an entry's key ends in `data`.
    #[inline]
    fn end(&self, e: Ent) -> usize {
        e.1 as usize + self.lengths(e).0
    }

    #[inline]
    fn lengths(&self, e: Ent) -> (usize, usize) {
        lengths(e.2, || self.data[e.1 as usize - 8..e.1 as usize].try_into().unwrap())
    }

    #[inline]
    fn row(&self, e: Ent) -> RowPart {
        RowPart { tail: self.lengths(e).1, checked: e.2 & CHECKED != 0 }
    }

    /// An entry's index tuple size (`sized`'s; else 0).
    fn size(&self, e: Ent) -> u32 {
        if !self.sized {
            return 0;
        }
        let at = self.end(e);
        u16::from_le_bytes([self.data[at], self.data[at + 1]]) as u32
    }

    /// By each key's first 16 bytes past the index's prefix, then the keys themselves where
    /// those tie. (Eight bytes tied for an integer column's keys a few hundred apart, and every
    /// tie read two keys at random places in `data`.) A byte at a time (`radix_sort_by`).
    fn sort(&mut self) {
        let mut ents = std::mem::take(&mut self.ents);
        crate::sort::radix_sort_by(&mut ents, |e| e.0, |a, b| a.0.cmp(&b.0).then_with(|| self.key(*a).cmp(self.key(*b))));
        self.ents = ents;
    }
}

/// A chunk's numbers, merged in the chunks' order.
#[derive(Default)]
struct Part {
    rows: usize,
    /// The heap's tuples' sizes, in order (`relsize::heap_pages` packs them; 4 bytes each, as
    /// a big build holds a million).
    sizes: Vec<u32>,
    /// A row may have values out of line (one not sized from its stored bytes, or past
    /// TOAST_TUPLE_THRESHOLD): no measure is kept for later (`txn::unchanged`).
    may_toast: bool,
}

/// What a participant gathered over its chunks.
#[derive(Default)]
struct Gathered {
    entries: Entries,
    /// The measure's (sort key, key bytes, index tuple size) of each entry.
    keys: Vec<super::vacuum::MeasureKey>,
    parts: Vec<(usize, Part)>,
    /// The first entry in index order past a btree's third of a page (`rowsize`): its key,
    /// size and row's data key.
    oversized: Option<(Vec<u8>, usize, Vec<u8>)>,
    /// A modelled table's: each row's key in the index's model, with its data key.
    model: Vec<(Key, Vec<u8>)>,
    /// For modelled integer indexes, the row-key tail in entries.data.
    /// Only a row decoded by the general path has a separate model key.
    int_rows: Vec<IndexRow>,
    /// A row's key values and sort key (`row`'s, kept for the next row: no allocation each).
    vals: Vec<Value>,
    /// The values of `Plan::read` a row holds (`row`'s, kept for the next row).
    read: Vec<Value>,
    sort: Vec<u8>,
    /// The bytes of the measure keys' longer parts (`MeasureKey`'s boxes).
    long: usize,
    /// Sorted runs of entries and of measure keys spilled to files, each time the participant
    /// held its share of maintenance_work_mem (`Plan::spill`).
    runs: Vec<RunFile>,
    key_runs: Vec<RunFile>,
    /// The lists' room was set to what they hold at a spill (`reserve`).
    reserved: bool,
}

struct IndexRow {
    row: Range<u32>,
    decoded: Option<Key>,
}

impl Gathered {
    /// Each modelled integer entry ends with the row key's tail. Its ordinal
    /// in this participant's scan follows the entry, outside the sorted key.
    fn int_row(&mut self, tail: usize, decoded: Option<Key>) {
        let end = self.entries.data.len();
        self.entries.data.extend_from_slice(&(self.int_rows.len() as u32).to_le_bytes());
        self.int_rows.push(IndexRow { row: (end - tail) as u32..end as u32, decoded });
    }

    /// What the entries and measure keys hold in memory.
    fn held(&self) -> usize {
        self.entries.bytes() + self.keys.len() * std::mem::size_of::<super::vacuum::MeasureKey>() + self.long
    }

    /// Once the entries and measure keys hold an eighth of `budget`, each list's room set to
    /// its share of the budget as the rows so far split it, and a check's rows past it: grown
    /// by doubling, a list's capacity was up to twice what it held at a spill, and each
    /// growth left the buffer before it to the allocator.
    fn reserve(&mut self, budget: usize) {
        let (held, rows) = (self.held(), self.entries.ents.len());
        if self.reserved || held < budget / 8 || rows == 0 {
            return;
        }
        self.reserved = true;
        let room = |len: usize| ((len as u128 * budget as u128 / held as u128) as usize).saturating_add(len.div_ceil(rows) * (SPILL_CHECK + 64));
        let e = &mut self.entries;
        e.data.reserve_exact(room(e.data.len()) - e.data.len());
        e.ents.reserve_exact(room(e.ents.len()) - e.ents.len());
        self.keys.reserve_exact(room(self.keys.len()) - self.keys.len());
    }

    /// The entries and measure keys sorted, each to a run file in `dir`, and let go.
    fn spill(&mut self, dir: &std::path::Path) -> Result<()> {
        crate::storage::durable::create_dir_all(dir)?;
        self.entries.sort();
        let e = &self.entries;
        self.runs.push(RunFile::write(dir, e.ents.len(), |w| {
            for &x in &e.ents {
                w.write_all(&x.2.to_le_bytes())?;
                let k = e.key(x);
                if x.2 & 0xffff == WIDE {
                    w.write_all(&e.data[x.1 as usize - 8..x.1 as usize])?;
                }
                w.write_all(k)?;
                if e.sized {
                    w.write_all(&(e.size(x) as u16).to_le_bytes())?;
                }
            }
            Ok(())
        })?);
        self.entries.data.clear();
        self.entries.ents.clear();
        if self.keys.is_empty() {
            return Ok(());
        }
        self.key_runs.push(write_keys(dir, &mut self.keys)?);
        self.keys.clear();
        self.long = 0;
        Ok(())
    }
}

/// Measure keys sorted into a run file in `dir`.
fn write_keys(dir: &std::path::Path, keys: &mut [super::vacuum::MeasureKey]) -> Result<RunFile> {
    super::vacuum::sort_measure_keys(keys);
    RunFile::write(dir, keys.len(), |w| {
        for k in keys {
            w.write_all(&k.0[0].to_le_bytes())?;
            w.write_all(&k.0[1].to_le_bytes())?;
            w.write_all(&k.2.to_le_bytes())?;
            let long = k.1.as_deref().unwrap_or(&[]);
            w.write_all(&(long.len() as u32).to_le_bytes())?;
            w.write_all(long)?;
        }
        Ok(())
    })
}

/// A btree's measure keys (`vacuum::measure_rows_from`), at most `budget` bytes of them in memory:
/// the others in sorted runs.
pub(super) struct MeasureKeys {
    keys: Vec<super::vacuum::MeasureKey>,
    /// The bytes of the keys' longer parts, as they are allocated.
    long: usize,
    runs: Vec<RunFile>,
    dir: SpillDir,
    budget: usize,
}

impl MeasureKeys {
    pub(super) fn new(store: &crate::storage::Store, budget: usize) -> MeasureKeys {
        MeasureKeys { keys: Vec::new(), long: 0, runs: Vec::new(), dir: SpillDir::new(store), budget }
    }

    #[inline]
    pub(super) fn push(&mut self, k: super::vacuum::MeasureKey) -> Result<()> {
        const SIZE: usize = std::mem::size_of::<super::vacuum::MeasureKey>();
        // (Full, the list is copied into one of twice its room.)
        let room = self.keys.capacity();
        let list = if self.keys.len() == room { 3 * room } else { room };
        if list * SIZE + self.long > self.budget && !self.keys.is_empty() {
            self.spill()?;
        }
        self.long += k.1.as_ref().map_or(0, |b| b.len() + b.len() / 8 + 8);
        self.keys.push(k);
        Ok(())
    }

    #[cold]
    fn spill(&mut self) -> Result<()> {
        crate::storage::durable::create_dir_all(&self.dir.0)?;
        self.runs.push(write_keys(&self.dir.0, &mut self.keys)?);
        self.keys.clear();
        self.long = 0;
        Ok(())
    }

    /// The btree's pages, and its leaves summarized (`vacuum::btree_pages_est`).
    pub(super) fn pages(mut self, bix: &BoundIndex, types: &[DataType], check: &dyn Fn() -> Result<()>) -> Result<(i32, crate::exec::sizing::btest::BtEst)> {
        if self.runs.is_empty() {
            return Ok(super::vacuum::btree_pages_est(bix, types, &mut self.keys));
        }
        super::vacuum::sort_measure_keys(&mut self.keys);
        let n = self.keys.len() + self.runs.iter().map(|r| r.n).sum::<usize>();
        pages_of_runs(bix, types, vec![std::mem::take(&mut self.keys)], &self.runs, n, check)
    }
}

/// `vacuum::btree_pages_sorted` of `n` measure keys, in sorted lists and runs.
fn pages_of_runs(
    bix: &BoundIndex,
    types: &[DataType],
    keys: Vec<Vec<super::vacuum::MeasureKey>>,
    runs: &[RunFile],
    n: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<(i32, crate::exec::sizing::btest::BtEst)> {
    let err = std::cell::RefCell::new(None);
    let mut lists: Vec<Box<dyn Iterator<Item = super::vacuum::MeasureKey>>> = keys.into_iter().map(|k| Box::new(k.into_iter()) as Box<dyn Iterator<Item = _>>).collect();
    for r in runs {
        lists.push(key_run(r, &err)?);
    }
    let (mut seen, stopped) = (0u32, &err);
    let keys = merge_runs(lists).map_while(|k| match every_so_often(&mut seen, check) {
        Ok(()) => Some(k),
        Err(e) => {
            *stopped.borrow_mut() = Some(e);
            None
        }
    });
    let r = super::vacuum::btree_pages_sorted(bix, types, keys, n);
    match err.into_inner() {
        Some(e) => Err(e),
        None => Ok(r),
    }
}

/// A sorted run a participant spilled (`Gathered::spill`): `n` records in the build's
/// directory, removed when this goes. An entry is its lengths word (`Ent`'s third; after it the
/// lengths of a `WIDE` one) and key,
/// then its size (two bytes) when its participant's entries are `sized`; a measure key its two
/// prefix words, size, the longer part's length (0: none) and bytes.
struct RunFile {
    path: std::path::PathBuf,
    n: usize,
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

impl RunFile {
    fn write(dir: &std::path::Path, n: usize, f: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>) -> Result<RunFile> {
        let run = RunFile { path: dir.join(format!("{}.run", RUN_SEQ.fetch_add(1, Ordering::Relaxed))), n };
        let mut w = std::io::BufWriter::with_capacity(RUN_IO, std::fs::File::create(&run.path)?);
        f(&mut w)?;
        w.flush()?;
        Ok(run)
    }

    fn open(&self) -> Result<std::io::BufReader<std::fs::File>> {
        Ok(std::io::BufReader::with_capacity(RUN_IO, std::fs::File::open(&self.path)?))
    }
}

impl Drop for RunFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A run file's buffer, written and read.
const RUN_IO: usize = 32 << 10;

/// How many rows a participant reads between its checks of what it holds (and of cancels).
const SPILL_CHECK: usize = 1024;

/// The most a participant holds, whatever maintenance_work_mem is: an entry's place among them is 32 bits (`Ent`).
const MOST_HELD: usize = 2 << 30;

/// The least a participant holds before it spills (a small maintenance_work_mem would make
/// hundreds of runs, each open in the merge).
const MIN_SPILL: usize = 4 << 20;

/// The build's directory for spilled runs, under the store's spill directory (which the store
/// empties when it opens after a crash), removed with what is left in it when this goes.
struct SpillDir(std::path::PathBuf);

impl SpillDir {
    fn new(store: &crate::storage::Store) -> SpillDir {
        SpillDir(store.spill_dir().join(format!("build-{}", RUN_SEQ.fetch_add(1, Ordering::Relaxed))))
    }
}

impl Drop for SpillDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where a merge takes entries from: a participant's sorted entries in memory, or a run it
/// spilled, its current entry read into `key`.
enum Source<'a> {
    Mem(&'a Entries, usize),
    File { r: std::io::BufReader<std::fs::File>, left: usize, key: Vec<u8>, row: RowPart, words: [u64; 2], sized: bool, size: u32 },
}

impl Source<'_> {
    /// A run of entries, `sized` as its participant's (`Entries::sized`).
    fn file(run: &RunFile, sized: bool) -> Result<Source<'static>> {
        let mut s = Source::File { r: run.open()?, left: run.n, key: Vec::new(), row: RowPart { tail: 0, checked: false }, words: [0; 2], sized, size: 0 };
        s.read()?;
        Ok(s)
    }

    /// A file's next entry into its buffer (none left: `left` is 0 and the key empty).
    fn read(&mut self) -> Result<()> {
        let Source::File { r, left, key, row, words: w, sized, size } = self else { return Ok(()) };
        key.clear();
        if *left == 0 {
            return Ok(());
        }
        *left -= 1;
        let mut b = [0u8; 4];
        r.read_exact(&mut b)?;
        let lens = u32::from_le_bytes(b);
        let mut wide = [0u8; 8];
        if lens & 0xffff == WIDE {
            r.read_exact(&mut wide)?;
        }
        let (n, tail) = lengths(lens, || wide);
        *row = RowPart { tail, checked: lens & CHECKED != 0 };
        key.resize(n, 0);
        r.read_exact(key)?;
        *w = words(key);
        if *sized {
            let mut b = [0u8; 2];
            r.read_exact(&mut b)?;
            *size = u16::from_le_bytes(b) as u32;
        }
        Ok(())
    }

    /// The current entry: its sort words and key.
    fn head(&self) -> Option<([u64; 2], &[u8], RowPart)> {
        match self {
            Source::Mem(e, at) => e.ents.get(*at).map(|&x| (x.0, e.key(x), e.row(x))),
            Source::File { key, row, words, .. } => (!key.is_empty()).then_some((*words, key.as_slice(), *row)),
        }
    }

    /// The current entry's index tuple size (`Entries::size`).
    fn size(&self) -> u32 {
        match self {
            Source::Mem(e, at) => e.size(e.ents[*at]),
            Source::File { size, .. } => *size,
        }
    }

    fn advance(&mut self) -> Result<()> {
        match self {
            Source::Mem(_, at) => {
                *at += 1;
                Ok(())
            }
            Source::File { .. } => self.read(),
        }
    }
}

/// Looks for a cancel at every 4,096th entry of a merge: it goes on for as long as the build's scan did.
#[inline]
fn every_so_often(n: &mut u32, check: &dyn Fn() -> Result<()>) -> Result<()> {
    *n = n.wrapping_add(1);
    match n.is_multiple_of(4096) {
        true => check(),
        false => Ok(()),
    }
}

/// The sources' entries merged in key order, each given to `f` (sort words, key, the row's
/// part of it, size). `check`: `every_so_often`.
fn merge_entries(mut srcs: Vec<Source<'_>>, check: &dyn Fn() -> Result<()>, f: &mut dyn FnMut([u64; 2], &[u8], RowPart, u32) -> Result<()>) -> Result<()> {
    srcs.retain(|s| s.head().is_some());
    let less = |srcs: &[Source<'_>], a: usize, b: usize| {
        let (x, y) = (srcs[a].head().unwrap(), srcs[b].head().unwrap());
        x.0.cmp(&y.0).then_with(|| x.1.cmp(y.1)).is_lt()
    };
    // (A binary heap of the sources by their current entries: a big build has dozens of runs.)
    let mut heap: Vec<usize> = (0..srcs.len()).collect();
    let sift = |srcs: &[Source<'_>], heap: &mut [usize], mut i: usize| {
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut m = i;
            if l < heap.len() && less(srcs, heap[l], heap[m]) {
                m = l;
            }
            if r < heap.len() && less(srcs, heap[r], heap[m]) {
                m = r;
            }
            if m == i {
                return;
            }
            heap.swap(i, m);
            i = m;
        }
    };
    for i in (0..heap.len() / 2).rev() {
        sift(&srcs, &mut heap, i);
    }
    let mut n = 0u32;
    while let Some(&top) = heap.first() {
        every_so_often(&mut n, check)?;
        {
            let (w, k, row) = srcs[top].head().unwrap();
            f(w, k, row, srcs[top].size())?;
        }
        srcs[top].advance()?;
        if srcs[top].head().is_none() {
            let last = heap.pop().unwrap();
            if heap.is_empty() {
                break;
            }
            heap[0] = last;
        }
        sift(&srcs, &mut heap, 0);
    }
    Ok(())
}

/// The participants' sorted entries in memory and the runs they spilled, as a merge's sources.
fn sources<'a>(sorted: &'a [Entries], runs: &[RunFile]) -> Result<Vec<Source<'a>>> {
    let mut v: Vec<Source<'a>> = sorted.iter().map(|e| Source::Mem(e, 0)).collect();
    // (Every participant's entries are sized alike: `Plan::fused`.)
    let sized = sorted.first().is_some_and(|e| e.sized);
    for r in runs {
        v.push(Source::file(r, sized)?);
    }
    Ok(v)
}

/// The duplicate a unique index build reports: the serial build's, the key whose second row
/// comes first in the table's order, as its first row's data key tail. (Checked entries only:
/// values none null, or NULLS NOT DISTINCT.) The participants' sorted entries, merged.
fn duplicate_in(sorted: &[Entries]) -> Option<&[u8]> {
    // (An entry's key values: its key without its row's tail, `index_entry_key`.)
    fn values(e: &Entries, x: Ent) -> &[u8] {
        let k = e.key(x);
        &k[..k.len() - e.row(x).tail]
    }
    fn tail(e: &Entries, x: Ent) -> &[u8] {
        let k = e.key(x);
        &k[k.len() - e.row(x).tail..]
    }
    let mut at = vec![0usize; sorted.len()];
    // (The current group of equal checked keys: its first entry and how many so far; and the
    // duplicate found: the second row's tail and the first's.)
    let mut group: Option<((usize, Ent), usize)> = None;
    let mut found: Option<(&[u8], &[u8])> = None;
    loop {
        let mut min: Option<usize> = None;
        for (i, e) in sorted.iter().enumerate() {
            if at[i] < e.ents.len() && min.is_none_or(|m| e.key(e.ents[at[i]]) < sorted[m].key(sorted[m].ents[at[m]])) {
                min = Some(i);
            }
        }
        let Some(m) = min else { break };
        let ent = sorted[m].ents[at[m]];
        at[m] += 1;
        if ent.2 & CHECKED == 0 {
            continue;
        }
        match &mut group {
            Some(((l, lent), n)) if values(&sorted[*l], *lent) == values(&sorted[m], ent) => {
                *n += 1;
                let second = tail(&sorted[m], ent);
                if *n == 2 && found.is_none_or(|f| second < f.0) {
                    found = Some((second, tail(&sorted[*l], *lent)));
                }
            }
            _ => group = Some(((m, ent), 1)),
        }
    }
    found.map(|f| f.1)
}

/// `duplicate_in` over spilled runs too: the entries stream by, the last checked one copied.
fn duplicate_in_runs(srcs: Vec<Source<'_>>, check: &dyn Fn() -> Result<()>) -> Result<Option<Vec<u8>>> {
    let mut d = Dups::default();
    merge_entries(srcs, check, &mut |w, k, row, _| {
        d.push(w, k, row);
        Ok(())
    })?;
    Ok(d.first())
}

/// What the write pass (`Ddl::put_runs`) also looks at in each entry (sort words, key,
/// the row's part of it): nothing (`()`), a unique build's duplicates (`Dups`), or
/// a modelled integer build's entries (`ModelRun`).
trait Seen {
    fn push(&mut self, _words: [u64; 2], _key: &[u8], _row: RowPart) {}
    fn in_memory(&mut self, _source: usize, _entries: &Entries, _entry: Ent) {}
    /// A duplicate was found: the run is given up.
    fn found(&self) -> bool { false }
}

/// Modelled runs never spill. Resolve their TIDs in scan order, releasing
/// the heap lock before writing the merged run. The merge supplies the
/// model's key order for ascending integer/date attributes without INCLUDE.
struct ModelRun<'a> {
    sources: Vec<ModelRows>,
    sizes: &'a [usize],
    buf: Vec<u8>,
    tree: OrderedBuild,
}

/// A participant's rows by their ordinals: the entries come in their keys' order, so each is looked up
/// at a random place. The TIDs lie by themselves for that; few rows, if any, have a key decoded.
struct ModelRows {
    tids: Vec<Tid>,
    decoded: std::collections::HashMap<u32, Key>,
}

impl ModelRun<'_> {
    fn resolve(
        heap: &Heap,
        start: &[u8],
        sorted: &[Entries],
        rows: Vec<Vec<IndexRow>>,
    ) -> Option<Vec<ModelRows>> {
        let mut row = start.to_vec();
        let mut sources = Vec::with_capacity(rows.len());
        for (part, entries) in rows.into_iter().zip(sorted) {
            let mut source = ModelRows { tids: Vec::with_capacity(part.len()), decoded: Default::default() };
            for (i, IndexRow { row: tail, decoded }) in part.into_iter().enumerate() {
                row.truncate(start.len());
                row.extend_from_slice(&entries.data[tail.start as usize..tail.end as usize]);
                source.tids.push(heap.tid_of(&row)?);
                if let Some(k) = decoded {
                    source.decoded.insert(i as u32, k);
                }
            }
            sources.push(source);
        }
        Some(sources)
    }
}

impl Seen for ModelRun<'_> {
    fn in_memory(&mut self, source: usize, entries: &Entries, entry: Ent) {
        let end = entries.end(entry);
        let ordinal = u32::from_le_bytes(entries.data[end..end + 4].try_into().unwrap());
        let ModelRows { tids, decoded } = &mut self.sources[source];
        let tid = &tids[ordinal as usize];
        let values = &entries.data[entry.1 as usize + 8..end - entries.row(entry).tail];
        self.tree.push(values, *tid, || {
            if !decoded.is_empty()
                && let Some(key) = decoded.remove(&ordinal)
            {
                return key;
            }
            // put_int_key encodes each non-null value as its tag and eight bytes.
            Key::build_in(&mut self.buf, self.sizes.len(), |i, buf| {
                buf.extend_from_slice(&values[i * 9..(i + 1) * 9]);
                self.sizes[i]
            })
        });
    }
}

impl Seen for () {}

impl Seen for Dups {
    #[inline]
    fn push(&mut self, w: [u64; 2], k: &[u8], row: RowPart) {
        Dups::push(self, w, k, row);
    }

    fn found(&self) -> bool {
        self.found.is_some()
    }
}

/// `duplicate_in`'s duplicate found as merged entries go by (`duplicate_in_runs`, the write
/// pass: `Ddl::put_runs`). Of the current group of equal checked keys it keeps the first
/// entry's key values and tail: values of up to 16 bytes past the index's prefix in the
/// entry's sort words (`words`: nothing copied or compared by call for an integer key, where
/// every entry of a unique build starts a group), longer ones copied (`last`); the tail as
/// the key's last 16 bytes (`end`) when it lies in them, else copied (`last_tail`).
#[derive(Default)]
struct Dups {
    words: [u64; 2],
    /// The group's key values' length, the index's 8-byte prefix with them.
    vlen: usize,
    last: Vec<u8>,
    end: [u8; 16],
    /// The first entry's tail's length when `end` holds it (else `last_tail` does).
    end_tail: Option<usize>,
    last_tail: Vec<u8>,
    n: usize,
    /// The duplicate found: its second row's tail and its first's.
    found: Option<(Vec<u8>, Vec<u8>)>,
}

impl Dups {
    #[inline]
    fn push(&mut self, w: [u64; 2], k: &[u8], row: RowPart) {
        if !row.checked {
            return;
        }
        let (values, tail) = k.split_at(k.len() - row.tail);
        // (Every entry's values start with the index's prefix: equal past it, equal.)
        let same = self.n > 0
            && values.len() == self.vlen
            && match values.len() {
                n @ 8..=24 => head_eq(self.words, w, n - 8),
                _ => self.last.as_slice() == values,
            };
        if same {
            self.n += 1;
            if self.n == 2 && self.found.as_ref().is_none_or(|f| tail < f.0.as_slice()) {
                let first = match self.end_tail {
                    Some(n) => self.end[16 - n..].to_vec(),
                    None => self.last_tail.clone(),
                };
                self.found = Some((tail.to_vec(), first));
            }
            return;
        }
        (self.n, self.words, self.vlen) = (1, w, values.len());
        if !(8..=24).contains(&values.len()) {
            self.last.clear();
            self.last.extend_from_slice(values);
        }
        match k.last_chunk::<16>() {
            Some(end) if tail.len() <= 16 => (self.end, self.end_tail) = (*end, Some(tail.len())),
            _ => {
                self.end_tail = None;
                self.last_tail.clear();
                self.last_tail.extend_from_slice(tail);
            }
        }
    }

    /// The duplicate's first row's tail.
    fn first(self) -> Option<Vec<u8>> {
        self.found.map(|f| f.1)
    }
}

/// A measure key run's keys, in order; a read error ends them and is kept in `err`.
fn key_run<'a>(run: &RunFile, err: &'a std::cell::RefCell<Option<crate::error::Error>>) -> Result<Box<dyn Iterator<Item = super::vacuum::MeasureKey> + 'a>> {
    let mut r = run.open()?;
    let mut left = run.n;
    Ok(Box::new(std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        left -= 1;
        let mut read = || -> std::io::Result<super::vacuum::MeasureKey> {
            let mut b = [0u8; 24];
            r.read_exact(&mut b)?;
            let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
            let size = u32::from_le_bytes(b[16..20].try_into().unwrap());
            let n = u32::from_le_bytes(b[20..24].try_into().unwrap()) as usize;
            let long = match n {
                0 => None,
                n => {
                    let mut v = vec![0u8; n];
                    r.read_exact(&mut v)?;
                    Some(v.into_boxed_slice())
                }
            };
            Ok(([word(0), word(8)], long, size))
        };
        match read() {
            Ok(k) => Some(k),
            Err(e) => {
                *err.borrow_mut() = Some(e.into());
                left = 0;
                None
            }
        }
    })))
}

/// A fused build's measure (`Plan::fused`): its entries' key values (the key without the
/// index's prefix and the row's tail) and sizes, in order, grouped as `btree_pages_sorted`
/// groups measure keys.
struct FusedMeasure {
    m: super::vacuum::BtreeMeasure,
    /// The current group: its key values (kept only to compare where the btree
    /// deduplicates: values of up to 16 bytes in its first entry's sort words, longer ones
    /// copied), first 16 bytes, size and count.
    last: Vec<u8>,
    words: [u64; 2],
    vlen: usize,
    prefix: u128,
    size: u32,
    count: usize,
}

impl FusedMeasure {
    fn new(bix: &BoundIndex, types: &[DataType]) -> FusedMeasure {
        FusedMeasure { m: super::vacuum::BtreeMeasure::new(bix, types), last: Vec::new(), words: [0; 2], vlen: 0, prefix: 0, size: 0, count: 0 }
    }

    /// The next entry: its sort words, its key values (the 16 bytes the words hold start
    /// with them) and its tuple's size.
    #[inline]
    fn push(&mut self, w: [u64; 2], values: &[u8], size: u32) {
        if self.m.dedup {
            let same = self.count > 0
                && values.len() == self.vlen
                && match values.len() <= 16 {
                    true => head_eq(self.words, w, values.len()),
                    false => self.last.as_slice() == values,
                };
            if same {
                self.count += 1;
                return;
            }
            (self.words, self.vlen) = (w, values.len());
            if values.len() > 16 {
                self.last.clear();
                self.last.extend_from_slice(values);
            }
        }
        if self.count > 0 {
            self.m.group(self.prefix, self.size, self.count);
        }
        debug_assert_eq!(head_prefix(w, values.len()), crate::exec::sizing::btest::key_prefix(values));
        (self.prefix, self.size, self.count) = (head_prefix(w, values.len()), size, 1);
    }

    fn finish(mut self) -> (i32, crate::exec::sizing::btest::BtEst) {
        if self.count > 0 {
            self.m.group(self.prefix, self.size, self.count);
        }
        self.m.finish()
    }
}

/// What every participant needs, shared.
struct Plan<'a> {
    t: &'a Table,
    ix: &'a Index,
    cols: Vec<usize>,
    colls: &'a [Option<KeyColl>],
    types: Vec<DataType>,
    ix_types: Vec<DataType>,
    virt: Vec<usize>,
    virt_mask: Vec<bool>,
    need: Vec<bool>,
    fmt: crate::types::text::FormatCtx,
    check_nulls: bool,
    /// Each row's heap tuple is sized (else the heap's measure kept while nothing changed in
    /// the table is taken: `Ddl::kept_live`).
    sized: bool,
    /// The table is modelled: the model comes from the merged integer
    /// entries (`ModelRun`) or from separate keys (`sizing::btree_from_build`).
    model: bool,
    /// Where a participant spills its sorted entries and measure keys, and how many bytes of
    /// them it holds first: its share of maintenance_work_mem, as PostgreSQL's participants
    /// sort in theirs (`_bt_parallel_scan_and_sort`). None: a modelled table's (small) build.
    spill: Option<(std::path::PathBuf, usize)>,
    /// The measure is taken from the entries as they go in (`FusedMeasure`), not from
    /// measure keys of its own: an entry's key values are its measure key (`key_bytes`) when
    /// every column is ascending with nulls last and none has collation keys
    /// (`encode_index_value`). The entries come in their keys' order, and within a key in
    /// their rows', where the measure takes a key's sizes smallest first: so only where
    /// equal keys have equal sizes (no INCLUDE columns, every type equal-image). Each
    /// entry's index tuple size follows its key (`Entries::sized`): 2 bytes a row in place
    /// of a measure key's 40 and its boxed rest.
    fused: bool,
    /// The key and INCLUDE columns, ascending, each once, and where in them each of `cols`
    /// and then of the INCLUDE columns is: a row whose heap tuple isn't sized from its decoded
    /// values has only these decoded (`storage::row::decode_cols`), not the whole row.
    read: Vec<u32>,
    at: Vec<usize>,
    /// Each index tuple's size when its key and INCLUDE values have no null, all of them
    /// of fixed length (`relsize::fixed_index_tuple`): not worked out a row at a time.
    fixed: Option<usize>,
    /// An ascending build of integer or date keys in the table's column order:
    /// a row's entry is made from its stored bytes (`int_entry`: no value decoded, cloned or
    /// dropped), each tuple of this size (`fixed`'s, one that fits a btree page). A row that
    /// isn't stored so (a NULL, a value of another kind, a column added since) goes `row`'s
    /// way.
    ints: Option<u16>,
    /// For modelled integer keys, each prefix's tuple size without NULLs. A page split
    /// can truncate the pivot at any attribute, even when the full key has fixed size.
    int_prefix_sizes: Vec<usize>,
    /// The entries' first 8 bytes: the table's and the index's ids (`index_entry_key_into`).
    prefix: [u8; 8],
}

/// A stored row's encoded values, its header's numbers stepped over unread (`scan::
/// row_data`'s, for a row it takes; None: another, which `row_data` reads).
#[inline]
fn row_values(bytes: &[u8]) -> Option<&[u8]> {
    use crate::storage::row::{ROW_HEADER, ROW_HEADER_EXT, ROW_HEADER_TID, ROW_HEADER_TID_EXT};
    let n = match *bytes.first()? {
        ROW_HEADER | ROW_HEADER_EXT => 1,
        ROW_HEADER_TID | ROW_HEADER_TID_EXT => 3,
        _ => return None,
    };
    let mut pos = 1;
    for _ in 0..n {
        pos += bytes.get(pos..)?.iter().position(|b| *b < 0x80)? + 1;
    }
    bytes.get(pos..)
}

impl Plan<'_> {
    /// A row: its entry, and its measure as `measure_rows_with` takes it.
    fn row(&self, g: &mut Gathered, part: &mut Part, dkey: &[u8], bytes: &[u8]) -> Result<()> {
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, &self.fmt);
        part.rows += 1;
        if self.model {
            if let Some(size) = self.ints
                && self.int_entry(g, dkey, bytes, size)
            {
                return Ok(());
            }
            let row = crate::exec::scan::decode_table_row_need(self.t, bytes, &self.need)?;
            let mut vals: Vec<Value> = self.cols.iter().map(|&i| row[i].clone()).collect();
            let k = crate::exec::scan::index_entry_key(self.t, self.ix, &vals, dkey, self.colls);
            let checked = !self.check_nulls || !vals.iter().any(Value::is_null);
            g.entries.push(&k, dkey.len().saturating_sub(8), checked);
            // (The measure's tuple size checks, as below.)
            vals.extend(self.ix.include.iter().map(|&i| row[i].clone()));
            let size = relsize::index_tuple(&self.ix_types, &vals, &text);
            if size > crate::exec::rowsize::INDEX_SIZE_MASK {
                return Err(crate::exec::rowsize::form_error(size));
            }
            if size > crate::exec::rowsize::BT_MAX_ITEM && g.oversized.as_ref().is_none_or(|o| k < o.0) {
                g.oversized = Some((k.clone(), size, dkey.to_vec()));
            }
            vals.truncate(self.cols.len());
            let ty = |n: usize| self.ix_types.get(n).cloned();
            let key = crate::exec::sizing::index_key_of(self.t, self.ix, &ty, self.colls, &vals, &row, &self.fmt);
            if self.ints.is_some() {
                g.int_row(dkey.len() - 8, Some(key));
            } else {
                g.model.push((key, dkey.to_vec()));
            }
            return Ok(());
        }
        // (Some(None): a row its stored bytes don't size; None: not sized, the kept measure.)
        let stored = match self.sized {
            true => Some(crate::storage::row::stored_tuple_len(crate::exec::scan::row_data(bytes)?, &self.types, &self.virt_mask)),
            false => None,
        };
        if let (Some(size), false) = (self.ints, matches!(stored, Some(None)))
            && self.int_entry(g, dkey, bytes, size)
        {
            if let Some(Some(len)) = stored {
                part.may_toast |= len > crate::exec::sizing::TOAST_THRESHOLD;
                part.sizes.push(relsize::heap_tuple_of_len(len) as u32);
            }
            return Ok(());
        }
        // (The whole row decoded only where its heap tuple is sized from its values; else the
        // key and INCLUDE columns alone, `read`, those past the row's own values added since
        // with their missing values, as `decode_table_row_need` gives them.)
        let mut read = std::mem::take(&mut g.read);
        read.clear();
        let row = match stored {
            Some(None) => Some(crate::exec::scan::decode_table_row(self.t, bytes)?),
            _ => {
                crate::storage::row::decode_cols(crate::exec::scan::row_data(bytes)?, &self.read, &mut read)?;
                for &c in &self.read[read.len()..] {
                    read.push(self.t.columns[c as usize].missing.clone().unwrap_or(Value::Null));
                }
                None
            }
        };
        if let Some(len) = stored {
            part.may_toast |= len.is_none_or(|len| len > crate::exec::sizing::TOAST_THRESHOLD);
        }
        let value = |n: usize, i: usize| match &row {
            Some(r) => r[i].clone(),
            None => read[self.at[n]].clone(),
        };
        self.entry(g, dkey, value)?;
        g.read = read;
        match (stored, row) {
            (None, _) => {}
            (Some(Some(len)), _) => part.sizes.push(relsize::heap_tuple_of_len(len) as u32),
            (Some(None), None) => unreachable!("a row sized from its values is decoded whole"),
            (Some(None), Some(mut row)) => {
                for &i in &self.virt {
                    if i < row.len() {
                        row[i] = Value::Null;
                    }
                }
                part.sizes.push(relsize::heap_tuple(&self.types, &row, &text) as u32);
            }
        }
        Ok(())
    }

    /// One entry from the decoded key and INCLUDE columns. A rewrite already has
    /// the whole row. A scan may have decoded just the selected columns.
    fn entry(&self, g: &mut Gathered, dkey: &[u8], value: impl Fn(usize, usize) -> Value) -> Result<()> {
        let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, &self.fmt);
        let mut vals = std::mem::take(&mut g.vals);
        vals.clear();
        vals.extend(self.cols.iter().enumerate().map(|(n, &i)| value(n, i)));
        let at = g.entries.data.len();
        crate::exec::scan::index_entry_key_into(&mut g.entries.data, self.t, self.ix, &vals, dkey, self.colls);
        let checked = !self.check_nulls || !vals.iter().any(Value::is_null);
        g.entries.push_at(at, dkey.len().saturating_sub(8), checked);
        if !self.fused {
            super::table::key_bytes_into(&mut g.sort, &vals);
        }
        let k = g.entries.key(*g.entries.ents.last().expect("the entry pushed"));
        let nk = self.cols.len();
        vals.extend(self.ix.include.iter().enumerate().map(|(n, &i)| value(nk + n, i)));
        let size = match self.fixed {
            Some(size) if !vals.iter().any(Value::is_null) => {
                debug_assert_eq!(size, relsize::index_tuple(&self.ix_types, &vals, &text));
                size
            }
            _ => relsize::index_tuple(&self.ix_types, &vals, &text),
        };
        if size > crate::exec::rowsize::INDEX_SIZE_MASK {
            return Err(crate::exec::rowsize::form_error(size));
        }
        if size > crate::exec::rowsize::BT_MAX_ITEM && g.oversized.as_ref().is_none_or(|o| k < o.0.as_slice()) {
            g.oversized = Some((k.to_vec(), size, dkey.to_vec()));
        }
        if self.fused {
            // (Under INDEX_SIZE_MASK, checked above: two bytes.)
            g.entries.data.extend_from_slice(&(size as u16).to_le_bytes());
        } else {
            g.keys.push(super::vacuum::measure_key(&g.sort, size));
            if g.sort.len() > 16 {
                g.long += g.sort.len();
            }
        }
        g.vals = vals;
        Ok(())
    }

    /// `row`'s entry of a row whose key columns are stored as integers or dates (`ints`),
    /// from its stored bytes: the key `index_entry_key_into` makes of the decoded values
    /// (`keys::put_int_key` is `encode_value`'s of each), checked (no NULL), and the tuple's
    /// model key or tuple size. False, nothing appended: a row stored another way.
    #[inline]
    fn int_entry(&self, g: &mut Gathered, dkey: &[u8], bytes: &[u8], size: u16) -> bool {
        use crate::storage::row::tag;
        let Some(b) = row_values(bytes) else { return false };
        let mut pos = 0;
        let Ok(n) = crate::storage::sst::get_varint(b, &mut pos) else { return false };
        let at = g.entries.data.len();
        g.entries.data.extend_from_slice(&self.prefix);
        let mut col = 0;
        for &c in &self.cols {
            let mut value = || {
                if c >= n as usize {
                    return None;
                }
                while col < c {
                    crate::storage::row::skip_value_fast(b, &mut pos).ok()?;
                    col += 1;
                }
                let le = |n: usize| b.get(pos + 1..pos + 1 + n);
                let (v, len) = match *b.get(pos)? {
                    tag::INT4 | tag::DATE => (i32::from_le_bytes(le(4)?.try_into().ok()?) as i64, 4),
                    tag::INT8 => (i64::from_le_bytes(le(8)?.try_into().ok()?), 8),
                    tag::INT2 => (i16::from_le_bytes(le(2)?.try_into().ok()?) as i64, 2),
                    _ => return None,
                };
                pos += 1 + len;
                col += 1;
                Some(v)
            };
            match value() {
                Some(v) => crate::storage::keys::put_int_key(&mut g.entries.data, v),
                None => {
                    g.entries.data.truncate(at);
                    return false;
                }
            }
        }
        let tail = dkey.len() - 8;
        g.entries.data.extend_from_slice(&dkey[8..]);
        g.entries.push_at(at, tail, true);
        if self.model {
            g.int_row(tail, None);
        }
        if self.fused {
            g.entries.data.extend_from_slice(&size.to_le_bytes());
        }
        true
    }

    /// Take chunks until none are left, then sort the entries: `check` every so many rows
    /// (the leader's cancel checks), stopping early once `stop` is set (another failed).
    fn run(
        &self,
        chunks: &Mutex<VecDeque<(usize, BuildChunk<'_>)>>,
        stop: &AtomicBool,
        check: &dyn Fn() -> Result<()>,
        progress: (&IndexProgress, &AtomicU64),
    ) -> Result<Gathered> {
        let mut g = Gathered::default();
        g.entries.sized = self.fused;
        loop {
            let next = chunks.lock().unwrap().pop_front();
            let Some((n, mut chunk)) = next else { break };
            let mut part = Part::default();
            let mut i = 0usize;
            while let Some(input) = chunk.next()? {
                if i.is_multiple_of(SPILL_CHECK) {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(g);
                    }
                    check()?;
                    if i > 0 {
                        progress.0.scanned_now(progress.1.fetch_add(SPILL_CHECK as u64, Ordering::Relaxed) + SPILL_CHECK as u64);
                    }
                    if let Some((dir, budget)) = &self.spill {
                        match g.held() > *budget {
                            true => g.spill(dir)?,
                            false => g.reserve(*budget),
                        }
                    }
                }
                i += 1;
                match input {
                    BuildRow::Stored(k, bytes) => self.row(&mut g, &mut part, k, bytes)?,
                    BuildRow::Cluster(k, row) => {
                        part.rows += 1;
                        self.entry(&mut g, k, |_, i| row[i].clone())?;
                    }
                }
            }
            g.parts.push((n, part));
        }
        g.entries.sort();
        // (Each participant's keys sorted here, merged by the leader: `btree_pages_sorted`.)
        super::vacuum::sort_measure_keys(&mut g.keys);
        Ok(g)
    }
}

/// CLUSTER's current versions under their new keys, and their packed heap pages.
pub(super) struct ClusterRows {
    pub rows: ClusterData,
    pub live: i32,
}

pub(super) enum ClusterData {
    Decoded(Vec<(Vec<u8>, crate::exec::Row)>),
    Stored(Vec<crate::storage::batch::RowBatch>),
}

impl ClusterData {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Decoded(rows) => rows.len(),
            Self::Stored(batches) => batches.iter().map(|b| b.len()).sum(),
        }
    }
}

enum BuildChunk<'a> {
    Batch(&'a crate::storage::batch::RowBatch, Range<usize>),
    Scan(Box<Rows>),
    Cluster(std::slice::Iter<'a, (Vec<u8>, crate::exec::Row)>),
}

enum BuildRow<'a> {
    Stored(&'a [u8], &'a [u8]),
    Cluster(&'a [u8], &'a [Value]),
}

impl BuildChunk<'_> {
    fn next(&mut self) -> Result<Option<BuildRow<'_>>> {
        Ok(match self {
            Self::Batch(batch, range) => range.next().map(|i| {
                let (k, v) = batch.get(i);
                BuildRow::Stored(k, v)
            }),
            Self::Scan(rows) => rows.next()?.map(|(k, v)| BuildRow::Stored(k, v)),
            Self::Cluster(rows) => rows.next().map(|(k, r)| BuildRow::Cluster(k, r)),
        })
    }
}

/// A chunk's rows (data key, stored row) a batch at a time, by reference: no key or value
/// made per row (`TxnScan::fill_batch`).
struct Rows {
    src: Box<dyn crate::storage::batch::FillRows>,
    batch: crate::storage::batch::RowBatch,
}

impl Rows {
    /// A chunk's scan, as a bulk read when `bulk` (`Store::bulk_range`).
    fn new(scan: crate::txn::TxnScan, bulk: bool) -> Rows {
        let src: Box<dyn crate::storage::batch::FillRows> = match bulk {
            true => Box::new(crate::storage::batch::BulkFill(scan)),
            false => Box::new(scan),
        };
        Rows { src, batch: Default::default() }
    }

    fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        if self.batch.pos() >= self.batch.len() {
            self.batch.clear();
            self.src.fill(&mut self.batch, 256)?;
            if self.batch.is_empty() {
                return Ok(None);
            }
        }
        let at = self.batch.pos();
        self.batch.advance();
        Ok(Some(self.batch.get(at)))
    }
}

/// Sorted lists merged into one sorted sequence, each item moved out once.
fn merge_sorted<T: Ord>(lists: Vec<Vec<T>>) -> impl Iterator<Item = T> {
    let mut its: Vec<std::vec::IntoIter<T>> = lists.into_iter().map(Vec::into_iter).collect();
    let mut heads: Vec<Option<T>> = its.iter_mut().map(Iterator::next).collect();
    std::iter::from_fn(move || {
        let mut min: Option<usize> = None;
        for (i, h) in heads.iter().enumerate() {
            if let Some(x) = h
                && min.is_none_or(|m| heads[m].as_ref().is_some_and(|y| x < y))
            {
                min = Some(i);
            }
        }
        let m = min?;
        std::mem::replace(&mut heads[m], its[m].next())
    })
}

/// `merge_sorted` of sequences read from spilled runs too (dozens of them: a heap), equal
/// items in any order.
fn merge_runs<'a, T: Ord + 'a>(lists: Vec<Box<dyn Iterator<Item = T> + 'a>>) -> impl Iterator<Item = T> + 'a {
    let mut its = lists;
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(T, usize)>> =
        its.iter_mut().enumerate().filter_map(|(i, it)| it.next().map(|x| std::cmp::Reverse((x, i)))).collect();
    std::iter::from_fn(move || {
        let std::cmp::Reverse((x, i)) = heap.pop()?;
        if let Some(y) = its[i].next() {
            heap.push(std::cmp::Reverse((y, i)));
        }
        Some(x)
    })
}

/// The fewest entries a build puts in as a run of their own: fewer go through the write buffer.
const RUN_ENTRIES: usize = 1000;

/// Whether a btree's measure can be taken from its entries (`Plan::fused`).
fn measured_by_entries(ix: &Index, bix: &BoundIndex) -> bool {
    ix.include.is_empty()
        && bix.keys.iter().all(|k| relsize::equal_image(&k.ty()))
        // (A bpchar key without its trailing spaces is keyed by its bytes: `KeyColl::trims_only`.)
        && ix.columns.iter().enumerate().all(|(i, c)| {
            !c.desc && !c.nulls_first && bix.colls.get(i).is_none_or(|k| k.as_ref().is_none_or(crate::storage::keys::KeyColl::trims_only))
        })
}

/// The entries of a build that reads the rows by itself (`Ddl::build_index_rows`): a share of
/// maintenance_work_mem of them in memory, the others in sorted runs, merged when all are there.
/// A unique index's duplicates are found, and a btree is measured, as they are.
pub(super) struct SerialBuild {
    g: Gathered,
    dir: SpillDir,
    budget: usize,
    /// They go in (else they only tell the duplicates: a clustered primary key's).
    stored: bool,
    unique: bool,
    nulls_equal: bool,
    colls: Vec<Option<KeyColl>>,
    measure: Option<(FusedMeasure, Vec<DataType>)>,
    n: usize,
}

impl SerialBuild {
    /// `measured`: the btree is measured by its entries, if it can be (`measures`).
    pub(super) fn new(d: &Ddl, ix: &Index, bix: &BoundIndex, colls: Vec<Option<KeyColl>>, measured: bool, stored: bool, unique: bool) -> SerialBuild {
        let measure = (measured && stored && ix.method == "btree" && measured_by_entries(ix, bix)).then(|| {
            let types: Vec<DataType> = bix.keys.iter().map(|k| k.ty()).collect();
            (FusedMeasure::new(bix, &types), types)
        });
        let mut g = Gathered::default();
        g.entries.sized = measure.is_some();
        // (The measure keys of one that isn't measured by its entries have the other half.)
        let budget = maintenance_share(d, if measured && measure.is_none() { 2 } else { 1 });
        SerialBuild {
            g,
            dir: SpillDir::new(&d.ctx.sess.db.store),
            budget,
            stored,
            unique,
            nulls_equal: ix.nulls_not_distinct,
            colls,
            measure,
            n: 0,
        }
    }

    pub(super) fn measures(&self) -> bool {
        self.measure.is_some()
    }

    /// A row's entry, of the index values `vals`.
    pub(super) fn row(&mut self, t: &Table, ix: &Index, dkey: &[u8], vals: &[Value], fmt: &crate::types::text::FormatCtx) -> Result<()> {
        // (Of an index that keeps none nothing is gathered: a GIN, GiST or BRIN index's, `scan::stores_entries`.)
        if !self.stored && !self.unique {
            return Ok(());
        }
        self.n += 1;
        let e = &mut self.g.entries;
        let at = e.data.len();
        crate::exec::scan::index_entry_key_into(&mut e.data, t, ix, vals, dkey, &self.colls);
        e.push_at(at, dkey.len().saturating_sub(8), self.unique && (self.nulls_equal || !vals.iter().any(Value::is_null)));
        if let Some((_, types)) = &self.measure {
            let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
            // (`BuildSizes::row` has refused one over INDEX_SIZE_MASK.)
            let size = relsize::index_tuple(types, vals, &text);
            self.g.entries.data.extend_from_slice(&(size as u16).to_le_bytes());
        }
        match self.g.held() > self.budget {
            true => self.g.spill(&self.dir.0),
            false => {
                self.g.reserve(self.budget);
                Ok(())
            }
        }
    }

    /// The entries go in, in their order: as one run if they are many (`RUN_ENTRIES`) and none are there
    /// (`Txn::index_runs_direct`). The btree's pages, if they measure it. A duplicate is the error.
    pub(super) fn finish(mut self, d: &Ddl, t: &Table, ix: &Index, bix: &BoundIndex) -> Result<Option<(i32, crate::exec::sizing::btest::BtEst)>> {
        self.g.entries.sort();
        let (runs, sorted) = (std::mem::take(&mut self.g.runs), [std::mem::take(&mut self.g.entries)]);
        crate::exec::parscan::count_build_spills(runs.len());
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let mut measure = self.measure.take().map(|m| m.0);
        let mut dups = Dups::default();
        let many = !runs.is_empty() || self.n >= RUN_ENTRIES;
        let first = crate::storage::keys::index_prefix(t.oid, ix.id);
        let put = if self.stored && many && d.ctx.txn.borrow().index_runs_direct(&first, &crate::storage::keys::prefix_end(&first))? {
            match self.unique {
                true => d.put_runs(&start, &sorted, &runs, measure.as_mut(), &mut dups),
                false => d.put_runs(&start, &sorted, &runs, measure.as_mut(), &mut ()),
            }
        } else if self.stored || self.unique {
            let check = d.ctx.interrupts();
            let mut txn = d.ctx.txn.borrow_mut();
            merge_entries(sources(&sorted, &runs)?, &check, &mut |w, k, row, size| {
                let at = k.len() - row.tail;
                if self.unique {
                    dups.push(w, k, row);
                }
                if let Some(m) = &mut measure {
                    m.push(w, &k[8..at], size);
                }
                if self.stored {
                    let mut dkey = Vec::with_capacity(8 + k.len() - at);
                    dkey.extend_from_slice(&start);
                    dkey.extend_from_slice(&k[at..]);
                    txn.put_new_index_entry(k.to_vec(), dkey)?;
                }
                Ok(())
            })
        } else {
            Ok(())
        };
        if let Some(first) = dups.first() {
            return Err(d.duplicate_of(t, bix, ix, &first));
        }
        put?;
        Ok(measure.map(FusedMeasure::finish))
    }
}

/// The bytes one of `n` lists of a build may hold: its share of maintenance_work_mem.
pub(super) fn maintenance_share(d: &Ddl, n: usize) -> usize {
    let kb = d.ctx.sess.settings.borrow().get_str("maintenance_work_mem").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(65536);
    crate::exec::parscan::build_spill_bytes().unwrap_or((kb.saturating_mul(1024) / n.max(1)).max(MIN_SPILL)).min(MOST_HELD)
}

/// CREATE INDEX's workers as PostgreSQL's plan_create_index_workers counts them: by the
/// heap's pages against min_parallel_table_scan_size (one more for each tripling, or the
/// table's parallel_workers), at most max_parallel_maintenance_workers, fewer while
/// maintenance_work_mem would give a participant (the leader one) under 32 MB.
pub(super) fn index_workers(d: &Ddl, t: &Table, pages: u32) -> usize {
    let s = d.ctx.sess.settings.borrow();
    let num = |n: &str, dflt: f64| s.get_str(n).and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(dflt);
    let max = num("max_parallel_maintenance_workers", 2.0).max(0.0) as usize;
    if max == 0 || t.temporary {
        return 0;
    }
    let reloption = t.options.iter().find_map(|o| o.strip_prefix("parallel_workers="));
    let mut workers = match reloption {
        Some(n) => n.trim_matches('\'').parse().unwrap_or(0),
        None => {
            let min = (num("min_parallel_table_scan_size", 1024.0) as u64).max(1);
            if (pages as u64) < min {
                return 0;
            }
            let (mut w, mut threshold) = (1usize, min);
            while pages as u64 >= threshold.saturating_mul(3) {
                w += 1;
                threshold = threshold.saturating_mul(3);
            }
            w
        }
    }
    .min(max);
    let mwm = num("maintenance_work_mem", 65536.0) as usize;
    while workers > 0 && mwm / (workers + 1) < 32768 {
        workers -= 1;
    }
    workers
}

/// What a parallel build gives: its measure (a table too big to model), or a modelled
/// table's rows and entries counted with its btree model when the heap still matches.
pub(super) enum ParBuilt {
    Measured(RowMeasure),
    Modelled { rows: usize, tuples: usize, tree: Option<Box<(Btree, u64)>> },
}

/// Where a parallel measure's rows go in the heap, as the serial measure places them
/// (`measure_rows_with`): by the heap's kept measure, `per` rows a page; or the first rows as
/// sized and packed (`sample`) and the rest from page `first` on at their density, up to the
/// estimate's last page.
enum Places {
    Kept { per: u64 },
    Sampled { sample: Vec<(u32, u16)>, first: u32, per: u64, last: u32 },
}

impl Places {
    /// The TID of the table's row `i` (from 0, in the table's order).
    fn tid(&self, i: u64) -> (u32, u16) {
        match self {
            Places::Kept { per } => ((i / per) as u32, (i % per + 1) as u16),
            Places::Sampled { sample, first, per, last } => match sample.get(i as usize) {
                Some(&t) => t,
                None => {
                    let j = i - sample.len() as u64;
                    ((first + (j / per) as u32).min(*last), (j % per + 1) as u16)
                }
            },
        }
    }
}

/// Gives the reserved workers back to the pool when the build ends.
struct Release(usize);

impl Drop for Release {
    fn drop(&mut self) {
        crate::exec::parscan::release_workers(self.0);
    }
}

impl Ddl<'_, '_> {
    /// The parallel build of `ix` over `t` (see the module), with up to `workers` workers:
    /// its measure, or (`model_writes`: a modelled heap's write count) the btree model.
    /// None: not for this index (the serial build runs).
    pub(super) fn build_index_parallel(
        &self,
        t: &Table,
        ix: &Index,
        bix: &BoundIndex,
        workers: usize,
        progress: &IndexProgress,
        model_writes: Option<u64>,
        given: Option<&ClusterRows>,
    ) -> Result<Option<ParBuilt>> {
        let model = model_writes.is_some();
        let cols: Option<Vec<usize>> = bix.keys.iter().map(|k| if let Expr::Col(i, _) = k { Some(*i) } else { None }).collect();
        let (Some(cols), None) = (cols, &bix.predicate) else {
            return Ok(None);
        };
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let range_start = crate::storage::keys::index_prefix(t.oid, ix.id);
        let range_end = crate::storage::keys::prefix_end(&range_start);
        if !self.ctx.txn.borrow().index_runs_direct(&range_start, &range_end)? {
            return Ok(None);
        }
        let virt: Vec<usize> = t.columns.iter().enumerate().filter(|(_, c)| c.virtual_gen).map(|(i, _)| i).collect();
        let mut read: Vec<u32> = cols.iter().chain(&ix.include).map(|&i| i as u32).collect();
        read.sort_unstable();
        read.dedup();
        let at: Vec<usize> = cols.iter().chain(&ix.include).map(|&i| read.partition_point(|&c| c < i as u32)).collect();
        let mut needed = std::collections::HashSet::new();
        crate::exec::sizing::each_index_column(bix, &mut |c| {
            needed.insert(c);
        });
        let mut ix_types: Vec<DataType> = bix.keys.iter().map(|k| k.ty()).collect();
        ix_types.extend(ix.include.iter().map(|&i| t.columns[i].ty.clone()));
        // (The heap's measure kept while nothing changed in the table: its rows aren't sized.
        // A CREATE UNIQUE INDEX after a CREATE INDEX of the same table sized none again.)
        let types: Vec<DataType> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let virt_mask: Vec<bool> = (0..t.columns.len()).map(|i| virt.contains(&i)).collect();
        let layout = crate::txn::unchanged::layout_of(&types, &virt_mask);
        let snap = self.ctx.txn.borrow().snapshot_ts();
        let kept = match given {
            Some(g) => Some((g.live, g.rows.len())),
            None => (!model).then(|| self.kept_live(t, layout, snap)).flatten(),
        };
        let mwm_kb = self.ctx.sess.settings.borrow().get_str("maintenance_work_mem").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(65536);
        let fixed = relsize::fixed_index_tuple(&ix_types);
        let simple = measured_by_entries(ix, bix);
        let fused = !model && simple;
        let ints = fixed
            .filter(|&size| {
                simple
                    && size <= crate::exec::rowsize::BT_MAX_ITEM
                    && cols.is_sorted_by(|a, b| a < b)
                    && ix_types.iter().all(|ty| matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Date))
            })
            .map(|size| size as u16);
        let int_prefix_sizes = if model && ints.is_some() {
            (1..=cols.len()).map(|n| relsize::fixed_index_tuple(&ix_types[..n]).unwrap()).collect()
        } else {
            Vec::new()
        };
        if workers == 0 && ints.is_none() {
            return Ok(None);
        }
        let pool = self.ctx.sess.settings.borrow().get_str("max_parallel_workers").and_then(|v| v.trim().parse().ok()).unwrap_or(8);
        let release = Release(crate::exec::parscan::reserve_workers(workers, pool));
        let got = release.0;
        if workers != 0 {
            crate::exec::parscan::count_index_build();
        }
        let chunks = match given {
            Some(g) => match &g.rows {
                ClusterData::Decoded(rows) => {
                    let size = rows.len().div_ceil((got + 1) * 8);
                    rows.chunks(size).enumerate().map(|(i, rows)| (i, BuildChunk::Cluster(rows.iter()))).collect()
                }
                ClusterData::Stored(batches) => batches.iter().enumerate()
                    .map(|(i, b)| (i, BuildChunk::Batch(b, 0..b.len()))).collect(),
            },
            None if workers == 0 => {
                // As scan_rows_need: the serial statement's own writes too.
                let end = crate::storage::keys::prefix_end(&start);
                let scan = self.ctx.txn.borrow().scan(&start, &end);
                VecDeque::from([(0, BuildChunk::Scan(Box::new(Rows::new(scan, false))))])
            }
            None => {
                let Some(chunks) = self.build_chunks(t, got)? else { return Ok(None) };
                chunks.into_iter().map(|(i, rows)| (i, BuildChunk::Scan(Box::new(rows)))).collect()
            }
        };
        let spill_dir = (!model).then(|| {
            let dir = SpillDir::new(&self.ctx.sess.db.store);
            let budget = crate::exec::parscan::build_spill_bytes().unwrap_or((mwm_kb.saturating_mul(1024) / (got + 1)).max(MIN_SPILL)).min(MOST_HELD);
            (dir, budget)
        });
        let spill = spill_dir.as_ref().map(|(d, budget)| (d.0.clone(), *budget));
        let mut prefix = [0u8; 8];
        prefix[..4].copy_from_slice(&t.oid.to_be_bytes());
        prefix[4..].copy_from_slice(&ix.id.to_be_bytes());
        let plan = Plan {
            t,
            ix,
            cols,
            colls: &bix.colls,
            types,
            ix_types,
            virt_mask,
            virt,
            need: (0..t.columns.len()).map(|i| needed.contains(&i)).collect(),
            fmt: self.ctx.fmt().clone(),
            check_nulls: ix.unique && !ix.nulls_not_distinct,
            sized: kept.is_none(),
            model,
            spill,
            fused,
            read,
            at,
            fixed,
            ints,
            int_prefix_sizes,
            prefix,
        };
        let chunks = Mutex::new(chunks);
        let stop = AtomicBool::new(false);
        let done = AtomicU64::new(0);
        let db = &self.ctx.sess.db;
        let read_once = model && ix.primary && db.unchanged.bulk_loaded(&db.store, t.oid);
        let gathered: Vec<Result<Gathered>> = std::thread::scope(|s| {
            let (plan, chunks, stop, report) = (&plan, &chunks, &stop, (progress, &done));
            let handles: Vec<_> = (0..got)
                .filter_map(|i| {
                    std::thread::Builder::new()
                        .name(format!("roll-build-{i}"))
                        .spawn_scoped(s, move || {
                            let scan = || plan.run(chunks, stop, &|| Ok(()), report);
                            let r = if read_once { crate::storage::read_once(scan) } else { scan() };
                            if r.is_err() {
                                stop.store(true, Ordering::Relaxed);
                            }
                            r
                        })
                        .ok()
                })
                .collect();
            let scan = || plan.run(chunks, stop, &|| self.ctx.check(), report);
            let lead = if read_once { crate::storage::read_once(scan) } else { scan() };
            if lead.is_err() {
                stop.store(true, Ordering::Relaxed);
            }
            let mut all = vec![lead];
            all.extend(handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(crate::error::internal("index build worker panicked")))));
            all
        });
        drop(release);
        let mut parts: Vec<(usize, Part)> = Vec::new();
        let (mut keys, mut key_runs) = (Vec::new(), Vec::new());
        let (mut sorted, mut runs) = (Vec::new(), Vec::new());
        let mut oversized: Option<(Vec<u8>, usize, Vec<u8>)> = None;
        let mut model_keys = Vec::new();
        let mut int_rows = Vec::new();
        let gathered: Vec<Gathered> = gathered.into_iter().collect::<Result<_>>()?;
        crate::exec::parscan::count_build_spills(gathered.iter().map(|g| g.runs.len()).sum());
        for g in gathered {
            if let Some(o) = g.oversized
                && oversized.as_ref().is_none_or(|m| o.0 < m.0)
            {
                oversized = Some(o);
            }
            parts.extend(g.parts);
            keys.push(g.keys);
            key_runs.extend(g.key_runs);
            sorted.push(g.entries);
            runs.extend(g.runs);
            model_keys.extend(g.model);
            if model && ints.is_some() {
                int_rows.push(g.int_rows);
            }
        }
        // (A fused unique build's duplicates are looked for as its entries are written; first
        // where an oversized key is reported. A modelled table's build counts the rows it read
        // before its write, so its duplicate check stays first, as it was.)
        let tuples = model_keys.len() + int_rows.iter().map(Vec::len).sum::<usize>();
        if workers == 0 {
            // The serial scan counts its rows even when the unique check fails.
            crate::exec::pgstat::count_returned(self.ctx, t.oid, tuples as i64);
        }
        let fold = ix.unique && oversized.is_none() && plan.fused;
        if ix.unique && !fold {
            self.unique_check(t, bix, ix, &sorted, &runs)?;
        }
        if let Some((_, n, dkey)) = oversized {
            let tid = crate::exec::dml::row_tid(t, &dkey, self.ctx);
            return Err(crate::exec::rowsize::btree_error(t, bix, n, tid, self.ctx));
        }
        parts.sort_by_key(|p| p.0);
        let rows = parts.iter().map(|p| p.1.rows).sum();
        if let Some(writes) = model_writes {
            // (The serial build's count of the rows it read, as heap_getnext's.)
            if workers != 0 {
                crate::exec::pgstat::count_returned(self.ctx, t.oid, tuples as i64);
            }
            progress.scanned_all(tuples as u64);
            use crate::exec::sizing;
            let db = &self.ctx.sess.db;
            let tree = if ints.is_some() {
                debug_assert!(runs.is_empty());
                let sources = sizing::with_build_heap(t, writes, db, |heap| ModelRun::resolve(heap, &start, &sorted, int_rows));
                if let Some(sources) = sources {
                    let mut run = ModelRun {
                        sources,
                        sizes: &plan.int_prefix_sizes,
                        buf: Vec::new(),
                        tree: OrderedBuild::new(sizing::btree_opts(bix).expect("btree build")),
                    };
                    self.put_runs(&start, &sorted, &runs, None, &mut run)?;
                    drop(sorted);
                    drop(run.sources);
                    Some((run.tree.finish(), writes))
                } else {
                    self.put_runs(&start, &sorted, &runs, None, &mut ())?;
                    None
                }
            } else {
                self.put_runs(&start, &sorted, &runs, None, &mut ())?;
                drop(sorted);
                sizing::btree_from_build(t, bix, model_keys, writes, db)
            };
            progress.loaded(tuples as u64);
            return Ok(Some(ParBuilt::Modelled { rows, tuples, tree: tree.map(Box::new) }));
        }
        let live = match kept {
            Some((live, _)) => live,
            None => {
                let may_toast = parts.iter().any(|p| p.1.may_toast);
                let live = relsize::heap_pages(parts.into_iter().flat_map(|p| p.1.sizes).map(|s| s as usize));
                // (Kept for the next index's measure while nothing changes in the table: every
                // row sized from its stored bytes, none past the TOAST threshold, none of this
                // transaction's own. Its xmins aren't read: `XMINS_UNKNOWN`, which VACUUM
                // doesn't take, measuring the rows itself as before.)
                if !may_toast && self.ctx.txn.borrow().writes_in(&start, &crate::storage::keys::prefix_end(&start))?.is_empty() {
                    let db = &self.ctx.sess.db;
                    let xmin = crate::txn::unchanged::XMINS_UNKNOWN;
                    let m = crate::txn::unchanged::Measured { ts: snap, armed: 0, from_load: false, layout, rows, live, xmin, may_toast };
                    db.unchanged.keep(&db.store, t.oid, m);
                }
                live
            }
        };
        if plan.fused {
            let tuples = sorted.iter().map(|e| e.ents.len()).sum::<usize>() + runs.iter().map(|r| r.n).sum::<usize>();
            progress.scanned_all(tuples as u64);
            let mut measure = FusedMeasure::new(bix, &plan.ix_types);
            let put = match fold {
                true => {
                    let mut dups = Dups::default();
                    let put = self.put_runs(&start, &sorted, &runs, Some(&mut measure), &mut dups);
                    if let Some(first) = dups.first() {
                        return Err(self.duplicate_of(t, bix, ix, &first));
                    }
                    put
                }
                false => self.put_runs(&start, &sorted, &runs, Some(&mut measure), &mut ()),
            };
            put?;
            drop((sorted, runs));
            let (pages, est) = measure.finish();
            if ix.method == "btree" {
                crate::exec::sizing::btree_estimated(t.oid, ix.oid, est, &self.ctx.sess.db);
            }
            progress.loaded(tuples as u64);
            return Ok(Some(ParBuilt::Measured(RowMeasure::new(rows, live, vec![(ix.oid, pages, tuples as f64)]))));
        }
        let tuples = keys.iter().map(Vec::len).sum::<usize>() + key_runs.iter().map(|r| r.n).sum::<usize>();
        progress.scanned_all(tuples as u64);
        let (pages, est) = match key_runs.is_empty() {
            true => super::vacuum::btree_pages_sorted(bix, &plan.ix_types, merge_sorted(keys), tuples),
            false => pages_of_runs(bix, &plan.ix_types, keys, &key_runs, tuples, &|| self.ctx.check_now())?,
        };
        drop(key_runs);
        if ix.method == "btree" {
            crate::exec::sizing::btree_estimated(t.oid, ix.oid, est, &self.ctx.sess.db);
        }
        self.put_runs(&start, &sorted, &runs, None, &mut ())?;
        progress.loaded(tuples as u64);
        Ok(Some(ParBuilt::Measured(RowMeasure::new(rows, live, vec![(ix.oid, pages, tuples as f64)]))))
    }

    /// `t`'s rows cut by key into chunks for `got` workers and the leader, in the table's
    /// order, read at the transaction's view now (None: no rows).
    fn build_chunks(&self, t: &Table, got: usize) -> Result<Option<VecDeque<(usize, Rows)>>> {
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let end = crate::storage::keys::prefix_end(&start);
        let txn = self.ctx.txn.borrow();
        let snap = txn.snap();
        let lo = txn.scan_snap(&start, &end, &snap).raw().next().transpose()?.map(|(k, _)| k);
        let hi = txn.scan_rev(&start, &end, Some(&snap)).next().transpose()?.map(|(k, _)| k);
        let (Some(lo), Some(hi)) = (lo, hi) else {
            return Ok(None);
        };
        let fixed = (t.has_rowid() && lo.len() == hi.len()).then_some(lo.len());
        let cuts = crate::exec::parscan::split_keys(&lo, &hi, (got + 1) * 8);
        let cuts = crate::exec::scan::keyed_cuts(&txn, cuts, &start, &end, &snap, fixed)?;
        let mut bounds = vec![start.clone()];
        bounds.extend(cuts);
        bounds.push(end.clone());
        let bulk = self.ctx.sess.db.store.bulk_range(&start, &end);
        Ok(Some(
            bounds
                .windows(2)
                .enumerate()
                .map(|(i, w)| (i, Rows::new(txn.scan_snap(&w[0], &w[1], &snap), bulk)))
                .collect(),
        ))
    }

    /// The parallel build of a BRIN or GIN index `ix` over `t`, a table too big to model, with
    /// up to `workers` workers (PostgreSQL 18's `_brin_parallel_*` / `_gin_parallel_*`): the
    /// leader and the workers read chunks of the rows, each measuring its part
    /// (`am_measure::AmPlan`), merged once every chunk's rows are counted (a row's TID is the
    /// serial measure's for its place in the table: `measure_rows_with`). None: not for this
    /// index or table (the serial build runs).
    pub(super) fn measure_am_parallel(
        &self,
        t: &Table,
        ix: &Index,
        bix: &BoundIndex,
        workers: usize,
        progress: &IndexProgress,
    ) -> Result<Option<ParBuilt>> {
        use super::am_measure::{AmPart, AmPlan, merged_pages};
        let types: Vec<DataType> = bix.keys.iter().map(|k| k.ty()).collect();
        let mwm_kb = {
            let s = self.ctx.sess.settings.borrow();
            s.get_str("maintenance_work_mem").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(65536)
        };
        let db = &self.ctx.sess.db;
        let Ok(Some(blocks)) = crate::exec::sizing::heap_blocks(t, self.ctx) else {
            return Ok(None);
        };
        if !crate::exec::sizing::is_estimated(t.oid, db) {
            return Ok(None);
        }
        let Some(plan) = AmPlan::of(bix, &types, mwm_kb, workers + 1) else {
            return Ok(None);
        };
        // (Where each row goes in the heap, as the serial measure places it: by the measure
        // kept while nothing changed, else the first rows sized and packed and the rest spread
        // at their density over the heap's estimated pages.)
        let all_types: Vec<DataType> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let virt: Vec<usize> = t.columns.iter().enumerate().filter(|(_, c)| c.virtual_gen).map(|(i, _)| i).collect();
        let virt_mask: Vec<bool> = (0..t.columns.len()).map(|i| virt.contains(&i)).collect();
        let layout = crate::txn::unchanged::layout_of(&all_types, &virt_mask);
        let kept = self.kept_live(t, layout, self.ctx.txn.borrow().snapshot_ts());
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        let end = crate::storage::keys::prefix_end(&start);
        let places = match kept {
            Some((live, rows)) => Places::Kept { per: rows.div_ceil(live.max(1) as usize).max(1) as u64 },
            None => {
                let mut packer = relsize::HeapPacker::default();
                let (mut sample, mut bytes) = (Vec::with_capacity(super::vacuum::SIZED_SAMPLE), 0usize);
                let scan = self.ctx.txn.borrow().scan(&start, &end);
                for r in scan.take(super::vacuum::SIZED_SAMPLE) {
                    let (_, row) = r?;
                    let size = self.stored_tuple_size(t, &all_types, &virt, &virt_mask, &row)?;
                    packer.push(size);
                    bytes += size;
                    sample.push(packer.last());
                }
                if sample.len() < super::vacuum::SIZED_SAMPLE {
                    return Ok(None);
                }
                let mean = (bytes / super::vacuum::SIZED_SAMPLE).max(1);
                Places::Sampled {
                    sample,
                    first: packer.pages() as u32,
                    per: (relsize::HEAP_PAGE_ROOM / mean).clamp(1, relsize::MAX_HEAP_TUPLES) as u64,
                    last: blocks.max(1) - 1,
                }
            }
        };
        let pool = self.ctx.sess.settings.borrow().get_str("max_parallel_workers").and_then(|v| v.trim().parse().ok()).unwrap_or(8);
        let release = Release(crate::exec::parscan::reserve_workers(workers, pool));
        let got = release.0;
        let Some(chunks) = self.build_chunks(t, got)? else {
            return Ok(None);
        };
        crate::exec::parscan::count_index_build();
        let mut needed = std::collections::HashSet::new();
        crate::exec::sizing::each_index_column(bix, &mut |c| {
            needed.insert(c);
        });
        let need: Vec<bool> = (0..t.columns.len()).map(|i| needed.contains(&i)).collect();
        let cols = plan.columns();
        // (GIN array_ops' index row size check of an array of a variable-size type, on each
        // row's keys: `rowsize::BuildSizes`.)
        let form = ix.method == "gin" && matches!(&types[0], DataType::Array(e) if relsize::type_layout(e).0 <= 0);
        let fmt = self.ctx.fmt().clone();
        let chunks = std::sync::Mutex::new(chunks);
        let stop = AtomicBool::new(false);
        let done = AtomicU64::new(0);
        // A participant's part: its measure, (chunk, rows) of the chunks it read, and the
        // first oversized GIN key it met.
        type Took = (AmPart, Vec<(usize, u64)>, Option<crate::exec::rowsize::GinFormError>);
        let run = |check: &dyn Fn() -> Result<()>| -> Result<Took> {
            let (mut part, mut counts, mut oversized) = (AmPart::default(), Vec::new(), None);
            loop {
                let next = chunks.lock().unwrap().pop_front();
                let Some((c, mut chunk)) = next else { break };
                let mut n = 0u32;
                while let Some((_, bytes)) = chunk.next()? {
                    if n.is_multiple_of(1024) {
                        if stop.load(Ordering::Relaxed) {
                            return Ok((part, counts, oversized));
                        }
                        check()?;
                        if n > 0 {
                            progress.scanned_now(done.fetch_add(1024, Ordering::Relaxed) + 1024);
                        }
                    }
                    let row = crate::exec::scan::decode_table_row_need(t, bytes, &need)?;
                    if form
                        && let Some(e) = crate::exec::rowsize::gin_form_error_with(ix, true, std::slice::from_ref(&row[cols[0]]), &fmt)
                        && oversized.as_ref().is_none_or(|o: &crate::exec::rowsize::GinFormError| e.precedes(o))
                    {
                        oversized = Some(e);
                    }
                    part.row(&plan, c, n, &row);
                    n += 1;
                }
                counts.push((c, n as u64));
            }
            Ok((part, counts, oversized))
        };
        let took: Vec<Result<Took>> = std::thread::scope(|s| {
            let (run, stop) = (&run, &stop);
            let handles: Vec<_> = (0..got)
                .filter_map(|i| {
                    std::thread::Builder::new()
                        .name(format!("roll-build-{i}"))
                        .spawn_scoped(s, move || {
                            let r = run(&|| Ok(()));
                            if r.is_err() {
                                stop.store(true, Ordering::Relaxed);
                            }
                            r
                        })
                        .ok()
                })
                .collect();
            let lead = run(&|| self.ctx.check());
            if lead.is_err() {
                stop.store(true, Ordering::Relaxed);
            }
            let mut all = vec![lead];
            all.extend(handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(crate::error::internal("index build worker panicked")))));
            all
        });
        drop(release);
        let (mut parts, mut counts, mut oversized) = (Vec::new(), Vec::new(), None);
        for r in took {
            let (p, c, o) = r?;
            if let Some(o) = o
                && oversized.as_ref().is_none_or(|m| o.precedes(m))
            {
                oversized = Some(o);
            }
            parts.push(p);
            counts.extend(c);
        }
        if let Some(e) = oversized {
            return Err(e.error);
        }
        counts.sort_unstable();
        // (Each chunk's first row's place in the table.)
        let mut starts = vec![0u64; counts.last().map_or(0, |c| c.0 + 1)];
        let mut rows = 0u64;
        for (c, n) in counts {
            starts[c] = rows;
            rows += n;
        }
        crate::exec::pgstat::count_returned(self.ctx, t.oid, rows as i64);
        progress.scanned_all(rows);
        let live = match kept {
            Some((live, _)) => live,
            None => blocks as i32,
        };
        let pages = merged_pages(plan, bix, &types, parts, &starts, &|i| places.tid(i), live as u32, &|| self.ctx.check_now())?;
        progress.loaded(rows);
        let measure = super::vacuum::RowMeasure::with_estimate(rows as usize, live, kept.is_none(), vec![(ix.oid, pages, rows as f64)]);
        Ok(Some(ParBuilt::Measured(measure)))
    }

    /// The participants' sorted entries merged into one run (`Entries::sort`'s order); with
    /// the runs they spilled, by `merge_entries`. Each entry also goes to `measure`, if any,
    /// and to `seen`: an integer build's `ModelRun`, a unique build's `Dups` (a duplicate
    /// gives up the run with nothing written), or `()`.
    fn put_runs<S: Seen>(&self, start: &[u8], sorted: &[Entries], runs: &[RunFile], mut measure: Option<&mut FusedMeasure>, seen: &mut S) -> Result<()> {
        // (A duplicate ends the run's fill with an error, so the run isn't added.)
        let given_up = |seen: &S| match seen.found() {
            true => Err(crate::error::internal("a unique index build's duplicate")),
            false => Ok(()),
        };
        let check = self.ctx.interrupts();
        if !runs.is_empty() {
            let mut srcs = Some(sources(sorted, runs)?);
            return self.ctx.txn.borrow_mut().put_index_run(start, &mut |emit| {
                merge_entries(srcs.take().expect("one merge"), &check, &mut |w, k, row, size| {
                    let tail = row.tail;
                    seen.push(w, k, row);
                    if let Some(m) = measure.as_deref_mut() {
                        m.push(w, &k[8..k.len() - tail], size);
                    }
                    emit(k, tail)
                })?;
                given_up(seen)
            });
        }
        self.ctx.txn.borrow_mut().put_index_run(start, &mut |emit| {
            let mut at = vec![0usize; sorted.len()];
            let mut n = 0u32;
            // (Whether source `a`'s current entry sorts before source `b`'s.)
            let before = |at: &[usize], a: usize, b: usize| {
                let (x, y) = (sorted[a].ents[at[a]], sorted[b].ents[at[b]]);
                x.0.cmp(&y.0).then_with(|| sorted[a].key(x).cmp(sorted[b].key(y))).is_lt()
            };
            loop {
                // (The source whose current entry is first, of equal ones the first source's,
                // and the first of the others': the source's entries go in up to that one,
                // one comparison each. The participants read the table a chunk at a time, so
                // a key that follows the table's order comes in long runs of one source.)
                let (mut min, mut next): (Option<usize>, Option<usize>) = (None, None);
                for i in 0..sorted.len() {
                    if at[i] >= sorted[i].ents.len() {
                        continue;
                    }
                    if min.is_none_or(|m| before(&at, i, m)) {
                        (min, next) = (Some(i), min);
                    } else if next.is_none_or(|o| before(&at, i, o)) {
                        next = Some(i);
                    }
                }
                let Some(m) = min else { return given_up(seen) };
                let e = &sorted[m];
                let bound = next.map(|o| {
                    let y = sorted[o].ents[at[o]];
                    (y.0, sorted[o].key(y), o)
                });
                let mut i = at[m];
                loop {
                    every_so_often(&mut n, &check)?;
                    let x = e.ents[i];
                    // (The entries lie in the rows' order, read here in their keys': fetched some ahead.)
                    if let Some(&y) = e.ents.get(i + 12) {
                        crate::storage::sst::prefetch(&e.data[y.1 as usize..], 1);
                    }
                    let (k, row) = (e.key(x), e.row(x));
                    let tail = row.tail;
                    seen.push(x.0, k, row);
                    seen.in_memory(m, e, x);
                    if let Some(f) = measure.as_deref_mut() {
                        f.push(x.0, &k[8..k.len() - tail], e.size(x));
                    }
                    emit(k, tail)?;
                    i += 1;
                    let Some(&x) = e.ents.get(i) else { break };
                    if let Some((w, other, o)) = bound {
                        let ord = x.0.cmp(&w).then_with(|| e.key(x).cmp(other));
                        if ord.is_gt() || (ord.is_eq() && o < m) {
                            break;
                        }
                    }
                }
                at[m] = i;
            }
        })
    }

    /// A unique index's duplicates, merging the participants' sorted entries and the runs they
    /// spilled (entries of one key sort by their data keys: the table's order).
    fn unique_check(&self, t: &Table, bix: &BoundIndex, ix: &Index, sorted: &[Entries], runs: &[RunFile]) -> Result<()> {
        let first = match runs.is_empty() {
            true => duplicate_in(sorted).map(<[u8]>::to_vec),
            false => duplicate_in_runs(sources(sorted, runs)?, &self.ctx.interrupts())?,
        };
        let Some(first) = first else { return Ok(()) };
        Err(self.duplicate_of(t, bix, ix, &first))
    }

    /// The unique violation of a duplicate whose first row's data key tail is `first` (or the
    /// error reading that row).
    fn duplicate_of(&self, t: &Table, bix: &BoundIndex, ix: &Index, first: &[u8]) -> crate::error::Error {
        let values = || -> Result<_> {
            let mut dkey = crate::storage::keys::index_prefix(t.oid, 0);
            dkey.extend_from_slice(first);
            let bytes = self.ctx.txn.borrow().get(&dkey)?;
            Ok(match bytes {
                Some(b) => super::table::index_values(bix, &crate::exec::scan::decode_table_row(t, &b)?, self)?,
                None => None,
            })
        };
        match values() {
            Ok(first) => self.duplicate_key(t, bix, first.as_deref().unwrap_or(&[]), &ix.name),
            Err(e) => e,
        }
    }
}
