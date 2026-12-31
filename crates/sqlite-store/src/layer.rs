//! A layer: an immutable object holding some of a database's pages, each once.
//!
//! ```text
//! blocks of 16 pages in page order, zstd, each with its CRC32C
//! blocks of the b-trees' inner pages, the same way          <- `Meta::inner`
//! the index: which pages, and each block's length           <- `Meta::index`
//! ```
//!
//! The index says exactly which pages the layer has, so that a read of one page fetches one block
//! however many layers there are. Inner pages stand together right before the index, and a wake-up
//! reads both with one request: what a query then still needs is the leaf.

use crate::frame::{put_varint, varint};
use crate::{Error, PAGE, Result, Version};
use base64::Engine;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::sync::Arc;
use tokio::sync::OnceCell;
use xxhash_rust::xxh3::xxh3_128;

pub(crate) const BLOCK_PAGES: usize = 16;
const LEVEL: i32 = 3;

fn forever() -> u32 {
    u32::MAX
}

fn is_forever(v: &u32) -> bool {
    *v == u32::MAX
}

/// A layer as the database's state names it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub key: String,
    pub size: u64,
    pub inner: u64,
    pub index: u64,
    /// How many pages it has, the first and the last of them.
    pub pages: u32,
    pub lo: u32,
    pub hi: u32,
    /// The version it brings the database to, and the database's size in pages there.
    #[serde(default)]
    pub to: Version,
    #[serde(default = "forever", skip_serializing_if = "is_forever")]
    pub ceil: u32,
    /// The smallest the database was in the time the layer covers, if it ever shrank in it: pages
    /// past it in older layers are gone.
    #[serde(default = "forever", skip_serializing_if = "is_forever")]
    pub floor: u32,
    /// A small one is in the state itself (base64), and there is no object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

pub(crate) struct Layer {
    pub meta: Meta,
    /// For the disk cache: branches share a parent's layers, and so what is cached of them.
    pub hash: u128,
    pub index: OnceCell<Index>,
    /// The bytes from this offset on, where there is no disk cache to keep them.
    pub held: OnceCell<(u64, Bytes)>,
}

impl Layer {
    pub fn new(meta: Meta) -> Result<Arc<Self>> {
        let held = match &meta.data {
            Some(d) => {
                let b = base64::engine::general_purpose::STANDARD.decode(d).map_err(|_| Error::Corrupt("a layer in the state".into()))?;
                OnceCell::new_with(Some((0, Bytes::from(b))))
            }
            None => OnceCell::new(),
        };
        Ok(Arc::new(Self { hash: xxh3_128(meta.key.as_bytes()), meta, index: OnceCell::new(), held }))
    }

    /// One just built, whose index is known.
    pub fn built(meta: Meta, index: Index) -> Result<Arc<Self>> {
        let layer = Self::new(meta)?;
        let _ = layer.index.set(index);
        Ok(layer)
    }

    /// The same pages as the commit `to`, which left the database `ceil` pages long.
    pub fn committed(&self, to: Version, ceil: u32, floor: u32) -> Arc<Self> {
        let meta = Meta { to, ceil, floor, ..self.meta.clone() };
        Arc::new(Self { meta, hash: self.hash, index: self.index.clone(), held: self.held.clone() })
    }
}

/// Pages in order, `BLOCK_PAGES` to a block.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Section {
    /// Runs of consecutive pages: the first page, and how many pages come before the run.
    pub runs: Vec<(u32, u32)>,
    pub pages: u32,
    /// Where each block ends in the object.
    pub ends: Vec<u64>,
    pub start: u64,
}

impl Section {
    fn push(&mut self, page: u32) {
        match self.runs.last() {
            Some((first, before)) if first + (self.pages - before) == page => {}
            _ => self.runs.push((page, self.pages)),
        }
        self.pages += 1;
    }

    fn rank(&self, page: u32) -> Option<u32> {
        let i = self.runs.partition_point(|(first, _)| *first <= page).checked_sub(1)?;
        let (first, before) = self.runs[i];
        let until = self.runs.get(i + 1).map_or(self.pages, |r| r.1);
        Some(before + (page - first)).filter(|r| *r < until)
    }

    fn pages(&self, ranks: Range<u32>) -> impl Iterator<Item = u32> + '_ {
        let first = self.runs.partition_point(|(_, before)| *before <= ranks.start).saturating_sub(1);
        let ranks = ranks.start..ranks.end.min(self.pages);
        self.runs[first.min(self.runs.len())..].iter().enumerate().flat_map(move |(i, (page, before))| {
            let until = self.runs.get(first + i + 1).map_or(self.pages, |r| r.1);
            (ranks.start.max(*before)..ranks.end.min(until)).map(move |r| page + (r - before))
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        put_varint(out, self.runs.len() as u64);
        let mut after = 0;
        for (i, (first, before)) in self.runs.iter().enumerate() {
            let len = self.runs.get(i + 1).map_or(self.pages, |r| r.1) - before;
            put_varint(out, (first - after).into());
            put_varint(out, len.into());
            after = first + len;
        }
        let mut start = self.start;
        for end in &self.ends {
            put_varint(out, end - start);
            start = *end;
        }
    }

    fn decode(b: &mut &[u8], start: u64) -> Option<Self> {
        let mut s = Section { start, ..Default::default() };
        let runs = varint(b)?;
        let mut after = 0u32;
        for _ in 0..runs {
            let first = after.checked_add(u32::try_from(varint(b)?).ok()?)?;
            let len = u32::try_from(varint(b)?).ok().filter(|l| *l > 0)?;
            s.runs.push((first, s.pages));
            s.pages = s.pages.checked_add(len)?;
            after = first.checked_add(len)?;
        }
        let mut end = start;
        for _ in 0..s.pages.div_ceil(BLOCK_PAGES as u32) {
            end = end.checked_add(varint(b)?)?;
            s.ends.push(end);
        }
        Some(s)
    }
}

/// Which pages a layer has and where: about two bytes for a page of a sparse layer, and for a
/// block of a dense one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Index {
    pub leaf: Section,
    pub inner: Section,
}

impl Index {
    /// The page's block and its place in the block.
    pub fn find(&self, page: u32) -> Option<(u32, usize)> {
        let at = |r: u32| (r / BLOCK_PAGES as u32, r as usize % BLOCK_PAGES);
        if let Some(r) = self.inner.rank(page) {
            let (block, slot) = at(r);
            return Some((self.leaf.ends.len() as u32 + block, slot));
        }
        self.leaf.rank(page).map(at)
    }

    fn section(&self, block: u32) -> (&Section, u32) {
        match block.checked_sub(self.leaf.ends.len() as u32) {
            Some(b) => (&self.inner, b),
            None => (&self.leaf, block),
        }
    }

    /// Where the block is in the object.
    pub fn extent(&self, block: u32) -> Range<u64> {
        let (s, b) = self.section(block);
        let start = if b == 0 { s.start } else { s.ends[b as usize - 1] };
        start..s.ends[b as usize]
    }

    pub fn blocks(&self) -> u32 {
        (self.leaf.ends.len() + self.inner.ends.len()) as u32
    }

    pub fn pages_of(&self, block: u32) -> impl Iterator<Item = u32> + '_ {
        let (s, b) = self.section(block);
        s.pages(b * BLOCK_PAGES as u32..(b + 1) * BLOCK_PAGES as u32)
    }

    /// Its pages within `range`, in no particular order.
    pub fn pages_in(&self, range: Range<u32>) -> impl Iterator<Item = u32> + '_ {
        [&self.leaf, &self.inner].into_iter().flat_map(move |s| {
            let range = range.clone();
            let first = s.runs.partition_point(|(first, _)| *first <= range.start).saturating_sub(1);
            s.runs[first.min(s.runs.len())..].iter().enumerate().take_while({
                let end = range.end;
                move |(_, (page, _))| *page < end
            }).flat_map(move |(i, (page, before))| {
                let until = s.runs.get(first + i + 1).map_or(s.pages, |r| r.1);
                (*page).max(range.start)..(page + (until - before)).min(range.end)
            })
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut raw = Vec::new();
        self.leaf.encode(&mut raw);
        self.inner.encode(&mut raw);
        let mut out = (raw.len() as u32).to_le_bytes().to_vec();
        out.extend(zstd::bulk::compress(&raw, LEVEL).expect("compressing in memory"));
        let crc = crc32c::crc32c(&out);
        out.extend(crc.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8], meta: &Meta) -> Result<Self> {
        let bad = || Error::Corrupt(format!("the index of {}", meta.key));
        let b = checked(b).ok_or_else(bad)?;
        let (len, b) = b.split_at_checked(4).ok_or_else(bad)?;
        let len = u32::from_le_bytes(len.try_into().expect("4 bytes")) as usize;
        // A run or a block takes at most ten bytes, and there are no more of either than pages.
        if len > 64 + 20 * meta.pages as usize {
            return Err(bad());
        }
        let raw = zstd::bulk::decompress(b, len).map_err(|_| bad())?;
        let mut b = &raw[..];
        let leaf = Section::decode(&mut b, 0).ok_or_else(bad)?;
        let inner = Section::decode(&mut b, meta.inner).ok_or_else(bad)?;
        let ends = [leaf.ends.last().copied().unwrap_or(0), inner.ends.last().copied().unwrap_or(meta.inner)];
        if ends != [meta.inner, meta.index] || u64::from(leaf.pages) + u64::from(inner.pages) != u64::from(meta.pages) {
            return Err(bad());
        }
        Ok(Self { leaf, inner })
    }
}

/// The bytes before a trailing CRC32C, if it's theirs.
fn checked(b: &[u8]) -> Option<&[u8]> {
    let (body, crc) = b.split_at_checked(b.len().checked_sub(4)?)?;
    (crc32c::crc32c(body).to_le_bytes() == crc).then_some(body)
}

/// A block's pages, one after the other.
pub(crate) fn unpack(block: &[u8], pages: usize, meta: &Meta) -> Result<Vec<u8>> {
    checked(block)
        .and_then(|b| zstd::bulk::decompress(b, pages * PAGE).ok())
        .filter(|raw| raw.len() == pages * PAGE)
        .ok_or_else(|| Error::Corrupt(format!("a block of {}", meta.key)))
}

/// Whether it looks like an inner page of a b-tree. Wrongly so for some pages of other kinds,
/// which only puts them beside the inner ones.
pub(crate) fn is_inner(page: u32, image: &[u8]) -> bool {
    page == 1 || matches!(image[0], 2 | 5)
}

/// The pages an inner page of a b-tree leads to, in key order. Empty if it isn't one.
pub(crate) fn children(page: u32, image: &[u8]) -> Vec<u32> {
    let h = if page == 1 { 100 } else { 0 };
    if !matches!(image[h], 2 | 5) {
        return Vec::new();
    }
    let u16_at = |i: usize| u16::from_be_bytes([image[i], image[i + 1]]) as usize;
    let u32_at = |i: usize| u32::from_be_bytes(image[i..i + 4].try_into().expect("4 bytes"));
    let cells = u16_at(h + 3).min((PAGE - h - 12) / 2);
    let left = (0..cells).map(|i| u16_at(h + 12 + 2 * i)).filter(|c| *c <= PAGE - 4).map(u32_at);
    left.chain([u32_at(h + 8)]).collect()
}

/// Writes a layer; pages come in ascending order.
pub(crate) struct Builder {
    leaf: Section,
    inner: Vec<(u32, Bytes)>,
    raw: Vec<u8>,
    out: Vec<u8>,
    written: u64,
    blocks: Vec<u64>,
    lo: u32,
    hi: u32,
    zstd: zstd::bulk::Compressor<'static>,
}

/// A piece of the object: where it starts, its bytes, and where the blocks begin that are in it.
pub(crate) struct Piece {
    pub start: u64,
    pub bytes: Vec<u8>,
    pub blocks: Vec<u64>,
}

/// A finished layer but for its key, and the last of its bytes.
pub(crate) struct Built {
    pub rest: Piece,
    pub meta: Meta,
    pub index: Index,
}

impl Builder {
    pub fn new() -> Self {
        let zstd = zstd::bulk::Compressor::new(LEVEL).expect("a level zstd has");
        Self { leaf: Section::default(), inner: Vec::new(), raw: Vec::with_capacity(BLOCK_PAGES * PAGE), out: Vec::new(), written: 0, blocks: Vec::new(), lo: 0, hi: 0, zstd }
    }

    pub fn add(&mut self, page: u32, image: &Bytes) {
        if self.lo == 0 {
            self.lo = page;
        }
        self.hi = page;
        if is_inner(page, image) {
            self.inner.push((page, image.clone()));
            return;
        }
        let mut leaf = std::mem::take(&mut self.leaf);
        self.push(&mut leaf, page, image);
        self.leaf = leaf;
    }

    fn push(&mut self, s: &mut Section, page: u32, image: &[u8]) {
        s.push(page);
        self.raw.extend_from_slice(image);
        if self.raw.len() == BLOCK_PAGES * PAGE {
            self.seal(s);
        }
    }

    fn seal(&mut self, s: &mut Section) {
        if self.raw.is_empty() {
            return;
        }
        let block = self.zstd.compress(&self.raw).expect("compressing in memory");
        self.raw.clear();
        self.blocks.push(self.position());
        self.out.extend_from_slice(&block);
        self.out.extend_from_slice(&crc32c::crc32c(&block).to_le_bytes());
        s.ends.push(self.position());
    }

    fn position(&self) -> u64 {
        self.written + self.out.len() as u64
    }

    /// The bytes made since the last call: the object so far.
    pub fn take(&mut self) -> Piece {
        let start = self.written;
        self.written = self.position();
        Piece { start, bytes: std::mem::take(&mut self.out), blocks: std::mem::take(&mut self.blocks) }
    }

    /// A layer without pages is one too: it says how long the database is.
    pub fn finish(mut self) -> Built {
        let mut leaf = std::mem::take(&mut self.leaf);
        self.seal(&mut leaf);
        let inner_at = self.position();
        let mut inner = Section { start: inner_at, ..Default::default() };
        for (page, image) in std::mem::take(&mut self.inner) {
            self.push(&mut inner, page, &image);
        }
        self.seal(&mut inner);
        let index_at = self.position();
        let index = Index { leaf, inner };
        self.out.extend(index.encode());
        let meta = Meta {
            key: String::new(),
            size: self.position(),
            inner: inner_at,
            index: index_at,
            pages: index.leaf.pages + index.inner.pages,
            lo: self.lo.max(1),
            hi: self.hi,
            to: 0,
            ceil: u32::MAX,
            floor: u32::MAX,
            data: None,
        };
        Built { rest: self.take(), meta, index }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};
    use std::collections::BTreeMap;

    #[test]
    fn a_layer_has_exactly_its_pages() {
        let mut rng = StdRng::seed_from_u64(7);
        for (n, gap) in [(1usize, 1u32), (16, 1), (17, 1), (500, 1), (500, 9), (33, 5000)] {
            let mut pages = BTreeMap::new();
            let mut p = 0;
            for _ in 0..n {
                p += rng.gen_range(1..=gap);
                let mut image = vec![0u8; PAGE];
                image[0] = if rng.gen_bool(0.1) { 5 } else { 13 };
                rng.fill(&mut image[8..300]);
                pages.insert(p, Bytes::from(image));
            }
            let mut b = Builder::new();
            let mut object = Vec::new();
            for (p, image) in &pages {
                b.add(*p, image);
                object.extend(b.take().bytes);
            }
            let built = b.finish();
            object.extend(&built.rest.bytes);
            assert_eq!(object.len() as u64, built.meta.size);
            let index = Index::decode(&object[built.meta.index as usize..], &built.meta).unwrap();
            assert_eq!(index, built.index);
            for p in 0..=built.meta.hi + 1 {
                let Some((block, slot)) = index.find(p) else {
                    assert!(!pages.contains_key(&p), "{p}");
                    continue;
                };
                let of: Vec<u32> = index.pages_of(block).collect();
                assert_eq!(of[slot], p);
                let e = index.extent(block);
                let raw = unpack(&object[e.start as usize..e.end as usize], of.len(), &built.meta).unwrap();
                assert_eq!(raw[slot * PAGE..][..PAGE], pages[&p][..]);
            }
            let (from, to) = (built.meta.hi / 3, built.meta.hi / 2 + 1);
            let mut within: Vec<u32> = index.pages_in(from..to).collect();
            within.sort();
            assert_eq!(within, pages.range(from..to).map(|(p, _)| *p).collect::<Vec<_>>());
            object[built.meta.index as usize + 5] ^= 1;
            assert!(Index::decode(&object[built.meta.index as usize..], &built.meta).is_err());
        }
    }
}
