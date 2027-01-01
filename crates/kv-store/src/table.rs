//! Tables: immutable, sorted runs of entries, made for range reads from object storage.
//!
//! ```text
//! block* · filter* · index          each sealed: zstd, then a checksum
//! ```
//!
//! - A **block** has about 32 KiB of entries ([`crate::StoreOptions::block_bytes`]). In it a key leaves out what it shares with the
//!   one before; an entry is (key, version, kind, value), keys ascending, a key's versions
//!   newest first and never in two blocks.
//! - A **filter** is a Bloom filter over the keys of 64 blocks.
//! - The **index** has every block's last key and size. Where it is, is in the table's
//!   [`TableRef`] in the manifest, and a small index (or a whole small table) is there itself:
//!   a woken database reads its first row with one request.
//!
//! In memory a block is unpacked once ([`Block`]): keys whole, values in place.

use crate::cache::{Cache, Piece};
use crate::codec::*;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use xxhash_rust::xxh3::xxh3_64;

const FILTER_BLOCKS: usize = 64;
/// An index up to this size may be kept in the manifest.
const INLINE_INDEX: usize = 16 << 10;

/// A table as the manifest describes it. A field that isn't known is refused: whoever wrote it may rely on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableRef {
    /// Its object; empty for one that is `inline`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub object: String,
    pub size: u64,
    pub index_at: u64,
    pub index_raw: u32,
    pub rows: u64,
    #[serde(with = "b64")]
    pub first: Bytes,
    #[serde(with = "b64")]
    pub last: Bytes,
    /// The oldest and newest version in it.
    pub versions: (u64, u64),
    /// Its entries don't say their version: a large transaction wrote them before it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// It was written without the rows of ranges dropped up to this version.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dropped: u64,
    /// The objects its large values are in.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub large: BTreeMap<String, LargeUse>,
    /// The whole table.
    #[serde(default, with = "b64", skip_serializing_if = "Bytes::is_empty")]
    pub inline: Bytes,
    /// The stored index.
    #[serde(default, with = "b64", skip_serializing_if = "Bytes::is_empty")]
    pub index: Bytes,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// How much a table uses of an object of large values, and how much there is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LargeUse {
    pub used: u64,
    pub size: u64,
}

/// Where a table's bytes are.
#[derive(Clone, Debug)]
pub enum Place {
    Inline(Bytes),
    Object(Arc<str>, u64),
    /// Of a transaction that hasn't committed; removed with the table.
    File(PathBuf),
}

/// Large values of a transaction that hasn't committed, sealed one after the other in a file of this machine: its tables
/// name them as they name those in object storage ([`crate::codec::Large`]), so merging those doesn't touch them. It goes
/// with the last table that names it.
pub struct Local {
    pub name: Arc<str>,
    path: PathBuf,
    /// Written so far, and the most that one value takes of it.
    pub bytes: u64,
    pub largest: u64,
    cache: Arc<Cache>,
}

impl Local {
    /// `n`: of this process's files, one no other has.
    pub fn new(cache: &Arc<Cache>, n: u64, path: PathBuf) -> Local {
        Local { name: Cache::local_name(n).into(), path, bytes: 0, largest: 0, cache: cache.clone() }
    }

    /// Another value of so many bytes is in it.
    pub fn grew(&mut self, by: u64) {
        self.bytes += by;
        self.largest = self.largest.max(by);
        self.cache.spilled.fetch_add(by, std::sync::atomic::Ordering::Relaxed);
    }
}

impl PartialEq for Local {
    fn eq(&self, o: &Self) -> bool {
        self.name == o.name
    }
}

impl Eq for Local {}

impl std::fmt::Debug for Local {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} bytes)", self.name, self.bytes)
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        self.cache.spilled.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Table {
    /// Of this process: what the cache knows it by.
    pub id: u64,
    pub meta: TableRef,
    pub place: Place,
    /// The files its large values are in, while its transaction hasn't committed.
    pub local: Vec<Arc<Local>>,
    cache: Arc<Cache>,
    /// How many deletions are in it, if that is known: what it says of itself doesn't tell.
    deletions: OnceLock<u64>,
}

impl Drop for Table {
    fn drop(&mut self) {
        self.cache.forget(self.id);
        if let Place::File(p) = &self.place {
            let _ = std::fs::remove_file(p);
            self.cache.spilled.fetch_sub(self.meta.size, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// What one table has to say about a key without reading anything.
pub enum Known {
    Found(u64, Value),
    Absent,
    /// Something has to be read.
    Unknown,
}

impl Table {
    pub fn new(cache: &Arc<Cache>, meta: TableRef, file: Option<PathBuf>) -> Arc<Self> {
        Self::with(cache, meta, file, Vec::new())
    }

    pub fn with(cache: &Arc<Cache>, meta: TableRef, file: Option<PathBuf>, local: Vec<Arc<Local>>) -> Arc<Self> {
        static IDS: AtomicU64 = AtomicU64::new(1);
        let place = match file {
            Some(p) => {
                cache.spilled.fetch_add(meta.size, std::sync::atomic::Ordering::Relaxed);
                Place::File(p)
            }
            None if meta.object.is_empty() => Place::Inline(meta.inline.clone()),
            None => Place::Object(meta.object.as_str().into(), meta.size),
        };
        Arc::new(Self { id: IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed), meta, place, local, cache: cache.clone(), deletions: OnceLock::new() })
    }

    /// It was just written, with so many deletions in it.
    pub fn has_deletions(&self, n: u64) {
        let _ = self.deletions.set(n);
        if let Place::Object(key, _) = &self.place {
            self.cache.has_deletions(key, n);
        }
    }

    /// `None`: nobody has counted them.
    pub fn deletions(&self) -> Option<u64> {
        let known = || if let Place::Object(key, _) = &self.place { self.cache.deletions_of(key) } else { None };
        self.deletions.get().copied().or_else(known)
    }

    /// Reads all of it, `window` blocks at a time, unless it's known.
    pub async fn count_deletions(&self, window: usize) -> Result<()> {
        if self.deletions().is_some() {
            return Ok(());
        }
        let index = self.index().await?;
        let (mut n, mut at) = (0, 0);
        while at < index.blocks.len() {
            let to = (at + window.max(1)).min(index.blocks.len());
            n += self.blocks(&index, at, to, false).await?.iter().map(|b| b.deletions()).sum::<u64>();
            at = to;
        }
        self.has_deletions(n);
        Ok(())
    }

    /// The bytes that are stored for it, with its large values.
    pub fn bytes(&self) -> u64 {
        self.meta.size + self.meta.large.values().map(|l| l.used).sum::<u64>()
    }

    pub fn is_inline(&self) -> bool {
        matches!(self.place, Place::Inline(_))
    }

    /// It's the database's own, by `ours`, which knows an object's name; or in the manifest itself.
    pub fn is_of(&self, ours: &dyn Fn(&str) -> bool) -> bool {
        self.is_inline() || ours(&self.meta.object)
    }

    pub fn overlaps(&self, from: &[u8], to: &[u8]) -> bool {
        self.meta.first < to && &self.meta.last[..] >= from
    }

    /// Which of `others` have a key of this one between their first and their last. Certain: where the index doesn't tell, the block is read.
    pub async fn falls_into(&self, others: &[Arc<Table>]) -> Result<Vec<u64>> {
        let mut ids = Vec::new();
        for t in others {
            let (first, last) = (&t.meta.first, &t.meta.last);
            if self.meta.last < *first || self.meta.first > *last {
                continue;
            }
            let falls = self.meta.first >= *first || self.meta.last <= *last || {
                let index = self.index().await?;
                match index.block_of(first) {
                    None => false,
                    Some(i) if index.last_key(i) <= &last[..] => true,
                    // It begins before the first or has nothing of it: the index only has the last key of each.
                    Some(i) => {
                        let b = self.block(&index, i).await?;
                        let at = b.lower_bound(first);
                        at < b.len() && b.key(at) <= &last[..]
                    }
                }
            };
            if falls {
                ids.push(t.id);
            }
        }
        Ok(ids)
    }

    /// It may have rows that `from..to`, dropped at `version`, hides.
    pub fn is_cut_by(&self, from: &[u8], to: &[u8], version: u64) -> bool {
        self.meta.versions.0 < version && self.meta.dropped < version && self.overlaps(from, to)
    }

    fn version_of(&self, stored: u64) -> u64 {
        self.meta.version.unwrap_or(stored)
    }

    /// A sealed piece, unpacked, in memory of its own: it may be kept for long. A damaged copy on local disk is read again from storage.
    async fn piece(&self, range: std::ops::Range<u64>, raw: u32) -> Result<Bytes> {
        let stored = self.cache.read(&self.place, range.clone()).await?;
        match (unseal_own(&stored, raw as usize), &self.place) {
            (Err(e), Place::Object(key, _)) => {
                tracing::warn!(error = %e, key = &**key, "a damaged piece of a table, read again");
                self.cache.distrust(key, range.clone()).await;
                unseal_own(&self.cache.read(&self.place, range).await?, raw as usize)
            }
            (r, _) => r,
        }
    }

    pub fn index_cached(&self) -> Option<Arc<Index>> {
        match self.cache.get(self.id, self.meta.index_at) {
            Some(Piece::Index(i)) => Some(i),
            _ => None,
        }
    }

    pub async fn index(&self) -> Result<Arc<Index>> {
        if let Some(i) = self.index_cached() {
            return Ok(i);
        }
        let p = self
            .cache
            .load(self.id, self.meta.index_at, true, async {
                let raw = match self.meta.index.is_empty() {
                    false => unseal(&self.meta.index, self.meta.index_raw as usize)?,
                    true => self.piece(self.meta.index_at..self.meta.size, self.meta.index_raw).await?,
                };
                Ok(Piece::Index(Arc::new(Index::decode(&raw)?)))
            })
            .await
            .with_context(|| format!("the index of {}", self.meta.object))?;
        match p {
            Piece::Index(i) => Ok(i),
            _ => bail!("corrupt table: its index is something else"),
        }
    }

    pub fn block_cached(&self, index: &Index, i: usize) -> Option<Arc<Block>> {
        match self.cache.get(self.id, index.blocks[i].at) {
            Some(Piece::Block(b)) => Some(b),
            _ => None,
        }
    }

    pub async fn block(&self, index: &Index, i: usize) -> Result<Arc<Block>> {
        if let Some(b) = self.block_cached(index, i) {
            return Ok(b);
        }
        let e = &index.blocks[i];
        let p = self
            .cache
            .load(self.id, e.at, true, async {
                Ok(Piece::Block(Arc::new(Block::decode(self.piece(e.at..e.at + u64::from(e.stored), e.raw).await?, e.rows as usize)?)))
            })
            .await
            .with_context(|| format!("a block of {}", self.meta.object))?;
        match p {
            Piece::Block(b) => Ok(b),
            _ => bail!("corrupt table: a block is something else"),
        }
    }

    /// Blocks `from..to`, read with one request: for scans. `keep` puts them in the cache.
    pub async fn blocks(&self, index: &Index, from: usize, to: usize, keep: bool) -> Result<Vec<Arc<Block>>> {
        let at = index.blocks[from].at;
        let end = &index.blocks[to - 1];
        let stored = self.cache.read(&self.place, at..end.at + u64::from(end.stored)).await?;
        let mut out = Vec::with_capacity(to - from);
        for (i, e) in index.blocks[from..to].iter().enumerate() {
            let s = (e.at - at) as usize;
            let raw = match unseal_own(&stored.slice(s..s + e.stored as usize), e.raw as usize) {
                Ok(raw) => raw,
                Err(_) => {
                    out.push(self.block(index, from + i).await?);
                    continue;
                }
            };
            let b = Arc::new(Block::decode(raw, e.rows as usize)?);
            if keep {
                self.cache.put(self.id, e.at, Piece::Block(b.clone()));
            }
            out.push(b);
            if out.len() % 16 == 0 {
                tokio::task::yield_now().await;
            }
        }
        Ok(out)
    }

    fn filter_cached(&self, index: &Index, block: usize) -> Option<Arc<Filter>> {
        match self.cache.get(self.id, index.filters[block / FILTER_BLOCKS].at) {
            Some(Piece::Filter(f)) => Some(f),
            _ => None,
        }
    }

    async fn filter(&self, index: &Index, block: usize) -> Result<Arc<Filter>> {
        let e = &index.filters[block / FILTER_BLOCKS];
        let p = self
            .cache
            .load(self.id, e.at, true, async {
                Ok(Piece::Filter(Arc::new(Filter { words: self.piece(e.at..e.at + u64::from(e.stored), e.raw).await? })))
            })
            .await?;
        match p {
            Piece::Filter(f) => Ok(f),
            _ => bail!("corrupt table: a filter is something else"),
        }
    }

    /// The newest version of `key` up to `snapshot`, if memory has the answer.
    pub fn peek(&self, key: &[u8], snapshot: u64) -> Result<Known> {
        if key < &self.meta.first[..] || key > &self.meta.last[..] || self.meta.versions.0 > snapshot {
            return Ok(Known::Absent);
        }
        let Some(index) = self.index_cached() else { return Ok(Known::Unknown) };
        let Some(i) = index.block_of(key) else { return Ok(Known::Absent) };
        if let Some(b) = self.block_cached(&index, i) {
            return self.in_block(&b, key, snapshot);
        }
        match self.filter_cached(&index, i) {
            Some(f) if !f.may_have(key) => Ok(Known::Absent),
            _ => Ok(Known::Unknown),
        }
    }

    pub async fn get(&self, key: &[u8], snapshot: u64) -> Result<Option<(u64, Value)>> {
        let answer = |k| match k {
            Known::Found(v, x) => Some((v, x)),
            _ => None,
        };
        match self.peek(key, snapshot)? {
            Known::Unknown => {}
            k => return Ok(answer(k)),
        }
        let index = self.index().await?;
        let Some(i) = index.block_of(key) else { return Ok(None) };
        if let Some(f) = self.filter_cached(&index, i) {
            if !f.may_have(key) {
                return Ok(None);
            }
            let b = self.block(&index, i).await?;
            return Ok(answer(self.in_block(&b, key, snapshot)?));
        }
        // The first key looked for around here: the filter comes along for the next ones.
        let (b, _) = tokio::try_join!(self.block(&index, i), self.filter(&index, i))?;
        Ok(answer(self.in_block(&b, key, snapshot)?))
    }

    fn in_block(&self, b: &Block, key: &[u8], snapshot: u64) -> Result<Known> {
        let mut i = b.lower_bound(key);
        while i < b.len() && b.key(i) == key {
            let v = self.version_of(b.entries[i].version);
            if v <= snapshot {
                return Ok(Known::Found(v, b.value(i)?));
            }
            i += 1;
        }
        Ok(Known::Absent)
    }
}

/// A piece of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub at: u64,
    pub stored: u32,
    pub raw: u32,
    pub rows: u32,
    /// Where its last key ends in the index's keys (0 for a filter).
    pub key_end: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub keys: Vec<u8>,
    pub blocks: Vec<Span>,
    pub filters: Vec<Span>,
}

impl Index {
    pub fn last_key(&self, i: usize) -> &[u8] {
        let from = if i == 0 { 0 } else { self.blocks[i - 1].key_end as usize };
        &self.keys[from..self.blocks[i].key_end as usize]
    }

    /// The first block whose last key isn't before `key`: the only one that can have it.
    pub fn block_of(&self, key: &[u8]) -> Option<usize> {
        let i = partition(self.blocks.len(), |i| self.last_key(i) < key);
        (i < self.blocks.len()).then_some(i)
    }

    pub fn size(&self) -> usize {
        self.keys.capacity() + (self.blocks.capacity() + self.filters.capacity()) * size_of::<Span>()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for list in [&self.blocks, &self.filters] {
            put_uvarint(&mut out, list.len() as u64);
            for (i, s) in list.iter().enumerate() {
                put_uvarint(&mut out, u64::from(s.stored));
                put_uvarint(&mut out, u64::from(s.raw));
                put_uvarint(&mut out, u64::from(s.rows));
                if s.key_end > 0 {
                    put_bytes(&mut out, self.last_key(i));
                }
            }
        }
        out
    }

    pub fn decode(raw: &Bytes) -> Result<Self> {
        let mut r = Reader::new(raw);
        let (mut keys, mut at) = (Vec::new(), 0u64);
        let mut lists = [Vec::new(), Vec::new()];
        for (which, list) in lists.iter_mut().enumerate() {
            let n = r.uvarint()?;
            if n > r.left() as u64 / 3 {
                bail!("corrupt table: too many blocks for its index");
            }
            list.reserve_exact(n as usize);
            for _ in 0..n {
                let mut s = Span { at, stored: r.uvarint()?.try_into()?, raw: r.uvarint()?.try_into()?, rows: r.uvarint()?.try_into()?, key_end: 0 };
                at += u64::from(s.stored);
                if which == 0 {
                    keys.extend_from_slice(&r.bytes()?);
                    s.key_end = keys.len().try_into()?;
                }
                list.push(s);
            }
        }
        r.end("a table's index")?;
        let [blocks, filters] = lists;
        if filters.len() != blocks.len().div_ceil(FILTER_BLOCKS) {
            bail!("corrupt table: its filters don't match its blocks");
        }
        Ok(Self { keys, blocks, filters })
    }
}

/// The first of `0..n` for which `before` is false.
pub fn partition(n: usize, before: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if before(mid) { lo = mid + 1 } else { hi = mid }
    }
    lo
}

pub struct Entry {
    pub version: u64,
    key_end: u32,
    value: u32,
    value_len: u32,
    kind: u8,
}

/// An unpacked block.
pub struct Block {
    raw: Bytes,
    keys: Vec<u8>,
    pub entries: Vec<Entry>,
}

impl Block {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn key(&self, i: usize) -> &[u8] {
        let from = if i == 0 { 0 } else { self.entries[i - 1].key_end as usize };
        &self.keys[from..self.entries[i].key_end as usize]
    }

    pub fn value(&self, i: usize) -> Result<Value> {
        let e = &self.entries[i];
        Value::from_parts(e.kind, self.raw.slice(e.value as usize..(e.value + e.value_len) as usize))
    }

    fn deletions(&self) -> u64 {
        self.entries.iter().filter(|e| e.kind == Value::Delete.kind()).count() as u64
    }

    pub fn lower_bound(&self, key: &[u8]) -> usize {
        partition(self.len(), |i| self.key(i).cmp(key) == Ordering::Less)
    }

    pub fn size(&self) -> usize {
        self.raw.len() + self.keys.capacity() + self.entries.capacity() * size_of::<Entry>()
    }

    fn decode(raw: Bytes, rows: usize) -> Result<Self> {
        // The smallest entry has four bytes.
        if rows > raw.len() / 4 {
            bail!("corrupt table: a block has too few bytes for its entries");
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(rows);
        let mut keys = Vec::with_capacity(raw.len() / 2);
        let (mut r, mut last) = (Reader::new(&raw), 0);
        while r.left() > 0 {
            let shared = r.uvarint()? as usize;
            let n = r.uvarint()?;
            if shared > keys.len() - last {
                bail!("corrupt table: a key shares more than there is");
            }
            let version = r.uvarint()?;
            let kind_len = r.uvarint()?;
            let suffix = r.take(n)?;
            let from = keys.len();
            keys.extend_from_within(last..last + shared);
            keys.extend_from_slice(&raw[suffix]);
            last = from;
            let value = r.take(kind_len >> 2)?;
            entries.push(Entry { version, key_end: keys.len().try_into()?, value: value.start as u32, value_len: value.len() as u32, kind: (kind_len & 3) as u8 });
        }
        if entries.len() != rows {
            bail!("corrupt table: a block has {} entries, not {rows}", entries.len());
        }
        keys.shrink_to_fit();
        Ok(Self { raw, keys, entries })
    }
}

/// A Bloom filter, 10 bits a key: about one in a hundred absent keys gets through. How it's
/// computed is part of [`FORMAT`]: one that was computed in another way denies keys that are there.
pub struct Filter {
    pub words: Bytes,
}

const PROBES: u64 = 7;

fn probes(hash: u64, bits: u64) -> impl Iterator<Item = u64> {
    let step = (hash >> 32) | 1;
    (0..PROBES).map(move |i| hash.wrapping_add(i.wrapping_mul(step).wrapping_mul(0x9e37_79b9_7f4a_7c15)) % bits)
}

impl Filter {
    fn build(hashes: &[u64]) -> Vec<u8> {
        let mut words = vec![0u8; (hashes.len() * 10).div_ceil(8).max(8)];
        let bits = words.len() as u64 * 8;
        for h in hashes {
            for b in probes(*h, bits) {
                words[(b / 8) as usize] |= 1 << (b % 8);
            }
        }
        words
    }

    pub fn may_have(&self, key: &[u8]) -> bool {
        let bits = self.words.len() as u64 * 8;
        bits == 0 || probes(xxh3_64(key), bits).all(|b| self.words[(b / 8) as usize] & (1 << (b % 8)) != 0)
    }

    pub fn size(&self) -> usize {
        self.words.len()
    }
}

/// Makes a table in memory.
pub struct TableWriter {
    block_bytes: usize,
    out: Vec<u8>,
    block: Vec<u8>,
    rows: u32,
    last: Vec<u8>,
    first: Vec<u8>,
    hashes: Vec<u64>,
    filters: Vec<Vec<u8>>,
    index: Index,
    total: u64,
    pub deletions: u64,
    versions: Option<(u64, u64)>,
    large: BTreeMap<String, LargeUse>,
}

impl TableWriter {
    /// `bytes`: about how large it gets. It takes that at once, untouched: growing to it would take twice as
    /// much on the way.
    pub fn new(block_bytes: usize, bytes: usize) -> Self {
        Self {
            block_bytes,
            out: Vec::with_capacity(bytes + bytes / 32 + block_bytes),
            block: Vec::new(),
            rows: 0,
            last: Vec::new(),
            first: Vec::new(),
            hashes: Vec::new(),
            filters: Vec::new(),
            index: Index::default(),
            total: 0,
            deletions: 0,
            versions: None,
            large: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Bytes it has so far.
    pub fn size(&self) -> usize {
        self.out.len() + self.block.len()
    }

    /// Keys ascending, a key's versions newest first.
    pub fn add(&mut self, key: &[u8], version: u64, value: &Value) -> Result<()> {
        let new_key = self.total == 0 || self.last != key;
        if new_key && self.block.len() >= self.block_bytes {
            self.end_block()?;
        }
        if self.total == 0 {
            self.first = key.to_vec();
        }
        let shared = if self.rows == 0 { 0 } else { self.last.iter().zip(key).take_while(|(a, b)| a == b).count() };
        let payload = value.payload();
        put_uvarint(&mut self.block, shared as u64);
        put_uvarint(&mut self.block, (key.len() - shared) as u64);
        put_uvarint(&mut self.block, version);
        put_uvarint(&mut self.block, (payload.len() as u64) << 2 | u64::from(value.kind()));
        self.block.extend_from_slice(&key[shared..]);
        self.block.extend_from_slice(&payload);
        if let Value::Large(l) = value {
            self.large.entry(l.object.to_string()).or_default().used += u64::from(l.stored);
        }
        if new_key {
            self.hashes.push(xxh3_64(key));
            self.last.clear();
            self.last.extend_from_slice(key);
        }
        let (lo, hi) = self.versions.unwrap_or((version, version));
        self.versions = Some((lo.min(version), hi.max(version)));
        self.rows += 1;
        self.total += 1;
        self.deletions += u64::from(*value == Value::Delete);
        Ok(())
    }

    fn end_block(&mut self) -> Result<()> {
        if self.rows == 0 {
            return Ok(());
        }
        let at = self.out.len();
        let stored = seal_to(&mut self.out, &self.block)?;
        self.index.keys.extend_from_slice(&self.last);
        self.index.blocks.push(Span {
            at: at as u64,
            stored: stored.try_into()?,
            raw: self.block.len().try_into()?,
            rows: self.rows,
            key_end: self.index.keys.len().try_into()?,
        });
        self.block.clear();
        self.rows = 0;
        if self.index.blocks.len().is_multiple_of(FILTER_BLOCKS) {
            self.end_filter();
        }
        Ok(())
    }

    fn end_filter(&mut self) {
        if !self.hashes.is_empty() {
            self.filters.push(Filter::build(&self.hashes));
            self.hashes.clear();
        }
    }

    /// The table's bytes, and what the manifest says about it, but for where it is.
    pub fn finish(mut self) -> Result<(Bytes, TableRef)> {
        self.end_block()?;
        self.end_filter();
        for f in std::mem::take(&mut self.filters) {
            let at = self.out.len() as u64;
            let stored = seal_to(&mut self.out, &f)?;
            self.index.filters.push(Span { at, stored: stored.try_into()?, raw: f.len().try_into()?, rows: 0, key_end: 0 });
        }
        let raw = self.index.encode();
        let index = seal(&raw)?;
        let index_at = self.out.len() as u64;
        self.out.extend_from_slice(&index);
        let meta = TableRef {
            object: String::new(),
            size: self.out.len() as u64,
            index_at,
            index_raw: raw.len().try_into()?,
            rows: self.total,
            first: self.first.into(),
            last: self.last.into(),
            versions: self.versions.unwrap_or_default(),
            version: None,
            dropped: 0,
            large: self.large,
            inline: Bytes::new(),
            index: if index.len() <= INLINE_INDEX { index.into() } else { Bytes::new() },
        };
        Ok((self.out.into(), meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A filter that is computed in another way denies keys that are there, and nobody hears of it. So this is recorded: to change it
    /// needs another [`FORMAT`], and the way to read the filters of before.
    #[test]
    fn filters_are_computed_as_they_were() {
        let keys: Vec<String> = (0..40).map(|n| format!("key {n}")).collect();
        let hashes: Vec<u64> = keys.iter().map(|k| xxh3_64(k.as_bytes())).collect();
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!((FORMAT, hex(&Filter::build(&hashes)).as_str()), (1, "3b872ba4ce7be21ae9c6f175afde16de19e3cedbb7128c252b522cf1cd3534b3e89040c2549ff1236e0b669c5a488d85e5e3"));
        let f = Filter { words: Filter::build(&hashes).into() };
        assert!(keys.iter().all(|k| f.may_have(k.as_bytes())));
        assert!((40..1040).filter(|n| f.may_have(format!("key {n}").as_bytes())).count() < 40);
    }

    #[test]
    fn more_in_an_index_is_a_newer_release_s() {
        let index: Bytes = Index { keys: b"key".to_vec(), blocks: vec![Span { at: 0, stored: 9, raw: 8, rows: 1, key_end: 3 }], filters: vec![Span { at: 9, stored: 5, raw: 5, rows: 1, key_end: 0 }] }.encode().into();
        assert_eq!(Index::decode(&index).unwrap().encode(), index);
        let e = Index::decode(&[&index[..], &[0]].concat().into()).err().unwrap();
        assert!(tenant_log::is_newer(&e), "{e:#}");
    }
}
