//! Sorted string tables: immutable files of (storage key, value) in key order.
//!
//! Format 1 (`MAGIC`; what builds before format 2 write, and still a transaction's runs):
//!
//! ```text
//! [block 0] [block 1] … [index] [bloom] [footer: index off/len, bloom off/len, entries, magic]
//! block  = codec byte (0 raw, 1 zstd + raw length) + entries + crc32
//! entry  = shared varint | unshared varint | value_len+1 varint (0 = tombstone) | key suffix | value
//! index  = per block: last key, offset, length
//! bloom  = over user keys (storage key minus the 8-byte version)
//! ```
//!
//! Format 2 (`MAGIC2`): a block is the block cache's form (`Block`, see there) as it is, so a
//! block read from the file is used as it was decompressed, not decoded into another form:
//!
//! ```text
//! [block 0] … [index] [bloom] [footer: index off/len, bloom off/len, entries, format, magic2]
//! block  = codec byte (0 raw, 1 zstd, 2 lz4; the last two + raw length) + body + crc32
//! body   = entries | values | restart words (u64 each) | restart value offsets (u32 each)
//!          | version (8) | entry count (u32) | restarts (u32) | common (u16) | flags (u8:
//!          bit 0 a value is derived, bits 4-7 the log of the entries between restarts)
//! index  = per block: last key, offset, length, entry count
//! ```
//!
//! The SST footer version and the manifest version (`STORE_FORMAT`) are separate.

use super::cache::{BlockCache, Buf, CachedBlock};
use super::order;
use crate::error::{Result, internal};
use bytes::Bytes;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const MAGIC: u64 = 0x726f_6c6c_7373_7431; // "rollsst1"
/// Format 2's magic: builds before it read any other as a bad footer and refuse the store.
const MAGIC2: u64 = 0x726f_6c6c_7373_7432; // "rollsst2"
/// Where format 1's blocks end (their bytes), and format 2's before it took `ROW_BLOCK` and
/// `INDEX_BLOCK`.
pub(crate) const BLOCK_TARGET: usize = 16 * 1024;
/// Where a format 2 block of a table's rows ends, in the bytes format 1 would take for its
/// entries (`SstWriter::raw1`). A read that misses the block cache decompresses a whole block
/// for the entry it wants: a heap fetch of an index scan over a table bigger than the cache
/// (TPC-H's at 256 MB) did so for 16 kB, 40-60% of q07's, q09's and q17's CPU. Half of it,
/// with the file's dictionary (`DICT_BYTES`), costs a scan no more decompression a byte than
/// 16 kB without one (8 kB: 2,089 ns a kB, 16 kB: 2,632), while 4 kB costs scans 8% more a
/// byte and four times the blocks: HANDOFF "Store blocks and caches".
const ROW_BLOCK: usize = 8 << 10;
/// `ROW_BLOCK` for a secondary index's entries, which are read by probes of a key or a short
/// range (a nested loop's inner index scan) more than whole.
const INDEX_BLOCK: usize = 4 << 10;
/// A format 2 file's zstd dictionary (`finalize_dict`): about this many bytes of its first
/// `DICT_SAMPLE` bytes of blocks with their statistics. Small blocks compress as well as
/// 16 kB ones did without it (TPC-H SF1's 8 kB / 4 kB blocks 553 MB of block bytes against
/// 547), and decompress faster a byte (the entropy tables are the dictionary's, not built per
/// block).
const DICT_BYTES: usize = 16 << 10;
const DICT_SAMPLE: usize = 256 << 10;
const FOOTER_LEN: usize = 48;
const FOOTER2_LEN: usize = 56;
/// Format 4's footer: format 2's after the dictionary's offset and length.
const FOOTER4_LEN: usize = 72;
/// The format this build writes the store's files in (a transaction's runs are format 1:
/// `SstWriter::create_run`), but for those with a dictionary (`FORMAT_DICT`).
pub const FORMAT: u32 = 2;
/// Format 2's blocks compressed with a zstd dictionary the file holds (codec 3), the
/// dictionary between the blocks and the index, where format 4's footer says (`SstMeta::
/// dict`). The newest file format this build reads.
pub const FORMAT_DICT: u32 = 4;
/// A file with column blocks (format 5, `storage::colblock`): its footer is format 4's, with a
/// dictionary's offset and length 0 when it has none. Written only by a store whose data
/// directory has column blocks switched on (`StoreOptions::colblocks`, off by default).
pub const FORMAT_COLS: u32 = 5;
/// Format 2's block trailer after the restart arrays: version, entries, restarts, common, flags.
const TRAILER: usize = 8 + 4 + 4 + 2 + 1;

/// The zstd level of format 2's blocks. Their entries leave out what format 1's repeat (an
/// index entry's row key, the block's version), so they compress less well byte for byte but
/// are a third smaller (TPC-H SF1: 1,412 MB against 2,046) and take 15% fewer bytes stored
/// (530 MB against 621). Level -1 writes 5% fewer than format 1 at level 1 for TPC-H and the bulk
/// script's files, but 14% more for the OLTP benchmark's accounts (its rows compress worse at
/// any negative level): HANDOFF "Storage format v2: design".
pub(crate) const ZSTD_LEVEL: i32 = 1;

/// How a file's blocks are compressed (the writer's choice; each block records its own, and
/// one compression didn't shrink by an eighth is stored raw).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    None,
    Zstd,
    Lz4,
}
const BLOOM_BITS_PER_KEY: usize = 10;
const BLOOM_K: u32 = 7;

/// The bytes `put_varint` writes for `v`.
#[inline(always)]
fn varint_len(v: usize) -> usize {
    // (One byte, the common case: a key's shared and new bytes, a short value's length.)
    if v < 0x80 {
        return 1;
    }
    (usize::BITS - v.leading_zeros()).div_ceil(7) as usize
}

pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
pub fn get_varint(b: &[u8], pos: &mut usize) -> Result<u64> {
    // (One byte, the common case: lengths, scales, entry headers.)
    if let Some(&byte) = b.get(*pos)
        && byte < 0x80
    {
        *pos += 1;
        return Ok(byte as u64);
    }
    get_varint_long(b, pos)
}

fn get_varint_long(b: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let byte = *b.get(*pos).ok_or_else(|| internal("truncated varint"))?;
        *pos += 1;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return Ok(v);
        }
        shift += 7;
        if shift > 63 {
            return Err(internal("varint overflow"));
        }
    }
}

/// 64-bit hash for bloom filters (FNV-1a with a final mix).
pub fn hash64(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &c in b {
        h ^= c as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// Format 2's bloom filter hash: `hash64`'s final mix over the key taken 8 bytes at a time (a
/// multiply and a rotation a word; FNV-1a's multiply a byte was a fifth of `SstWriter::add`,
/// and a point read hashes its key again for every file it looks in).
pub fn hash64_2(b: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (b.len() as u64).wrapping_mul(K);
    let (words, r) = b.as_chunks::<8>();
    for w in words {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(K).rotate_left(31);
    }
    if !r.is_empty() {
        // (The last 1-7 bytes zero-padded, as a word: from the key's last 8 bytes, shifted, when
        // it has 8. Copying them into a padded buffer was a call to memcpy and a store the
        // word's load waited on, for every key a file's filter or a point read hashes.)
        let t = match b.len().checked_sub(8) {
            Some(at) => u64::from_le_bytes(b[at..].try_into().unwrap()) >> (64 - 8 * r.len()),
            None => {
                let mut t = [0u8; 8];
                t[..r.len()].copy_from_slice(r);
                u64::from_le_bytes(t)
            }
        };
        h = (h ^ t).wrapping_mul(K).rotate_left(31);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// How many bytes `a` and `b` start with alike, 8 at a time.
#[inline]
pub(super) fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 8 <= n {
        let x = u64::from_le_bytes(a[i..i + 8].try_into().unwrap()) ^ u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        if x != 0 {
            return i + (x.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

pub fn user_key(storage_key: &[u8]) -> &[u8] {
    &storage_key[..storage_key.len().saturating_sub(8)]
}

pub fn key_ts(storage_key: &[u8]) -> u64 {
    let n = storage_key.len();
    if n < 8 {
        return 0;
    }
    !u64::from_be_bytes(storage_key[n - 8..].try_into().unwrap())
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SstMeta {
    pub id: u64,
    pub size: u64,
    pub entries: u64,
    #[serde(with = "hex_bytes")]
    pub first_key: Vec<u8>,
    #[serde(with = "hex_bytes")]
    pub last_key: Vec<u8>,
    /// An L1 file made a separate input by the upgrade. Its timestamps
    /// can interleave with other files until they are compacted together.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overlap: bool,
    /// May contain a user key extending another. Older writers didn't record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefixes: Option<bool>,
    /// Checked legacy file. Reconstruct only these physical block
    /// ranges [start, end) on reopen. Empty means already in order.
    /// A repaired file must keep its physical block count and numbering
    /// until compaction. Both mark_dead and clipped skip legacy_order() files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_spans: Option<Box<[(u32, u32)]>>,
    pub min_ts: u64,
    pub max_ts: u64,
    /// A transaction's spilled run linked in as its commit's file (`Store::commit_sorted`):
    /// every entry is a version at this commit ts, whatever the run's keys say (format 2;
    /// files without it are read as before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_ts: Option<u64>,
    /// How many of its entries are deletions, as its writer counted them (not stored: 0 for
    /// a file of an earlier session). What `Store::maybe_compact` weighs L0 by.
    #[serde(skip)]
    pub deletes: u64,
    /// The generation of its dead-entry set (`DeadSet`, in `dead_path(id, generation)`): the
    /// entries a compaction found no snapshot can read, left in the file instead of
    /// rewriting it (none: every entry is live).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dv: Option<u64>,
    /// How many entries that set holds.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dead: u64,
    /// Its blocks are compressed with a zstd dictionary it holds (format 4, `FORMAT_DICT`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dict: bool,
    /// Some of its blocks are column blocks (format 5, `FORMAT_COLS`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cols: bool,
    /// Its blocks a compaction may copy as they are (`SstWriter::copy_block`), as its writer
    /// saw them: every user key in one version, none a deletion, none sharing its key with
    /// the block before or after. Known only to the process that wrote the file (not stored:
    /// a file of an earlier session is written again whole once).
    #[serde(skip)]
    pub clean: Option<Arc<CleanBlocks>>,
}

/// A file's blocks that hold one version of each of their user keys, no deletion, and no user
/// key of the block before or after (`SstMeta::clean`): what a compaction would write of such
/// a block when nothing newer has a key in its range is the block itself.
#[derive(Debug, Default)]
pub struct CleanBlocks {
    bits: Vec<u64>,
    len: usize,
}

impl CleanBlocks {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, b: usize) -> bool {
        b < self.len && self.bits[b / 64] >> (b % 64) & 1 != 0
    }

    fn push(&mut self, clean: bool) {
        if self.len.is_multiple_of(64) {
            self.bits.push(0);
        }
        self.bits[self.len / 64] |= (clean as u64) << (self.len % 64);
        self.len += 1;
    }

    fn unset(&mut self, b: usize) {
        if b < self.len {
            self.bits[b / 64] &= !(1 << (b % 64));
        }
    }

    /// How many are clean.
    pub fn count(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Where file `id`'s dead-entry set of generation `generation` is (`SstMeta::dv`).
pub fn dead_path(dir: &Path, id: u64, generation: u64) -> PathBuf {
    dir.join(format!("{id:016x}-{generation:x}.dv"))
}

/// The entries of a store file that a compaction found dead (a version no snapshot reads: a
/// deleted row's or index entry's, an older version of a key), by block and their place in
/// it (the file's blocks as written). A block read from the file is used without them
/// (`Block::without`), so every reader sees the file as a rewrite without them would have
/// been, while the compaction wrote this set instead of the file again (HANDOFF "Storage:
/// dead-entry sets"). In a file of its own:
///
/// ```text
/// "rolldead" | blocks (u32) | per block: block (u32), words (u32), words (u64 each) | crc32
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeadSet {
    /// By block, ascending: bit i of the words is entry i.
    blocks: Vec<(u32, Box<[u64]>)>,
    count: u64,
}

const DEAD_MAGIC: &[u8; 8] = b"rolldead";

impl DeadSet {
    /// Block `b`'s dead entries (None: none).
    pub fn block(&self, b: usize) -> Option<&[u64]> {
        // (The last block first: a set being made has its entries added in order.)
        if let Some((lb, w)) = self.blocks.last()
            && *lb as usize == b
        {
            return Some(w);
        }
        let i = self.blocks.binary_search_by_key(&(b as u32), |e| e.0).ok()?;
        Some(&self.blocks[i].1)
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn is_dead(&self, b: usize, i: usize) -> bool {
        self.block(b).is_some_and(|w| w.get(i / 64).is_some_and(|x| x >> (i % 64) & 1 != 0))
    }

    /// This set with entry `i` of block `b` dead too (blocks added in ascending order, or
    /// to the last one).
    pub fn add(&mut self, b: usize, i: usize) {
        let b = b as u32;
        let at = match self.blocks.last() {
            Some((lb, _)) if *lb == b => self.blocks.len() - 1,
            Some((lb, _)) if *lb < b => {
                self.blocks.push((b, Box::default()));
                self.blocks.len() - 1
            }
            _ => match self.blocks.binary_search_by_key(&b, |e| e.0) {
                Ok(at) => at,
                Err(at) => {
                    self.blocks.insert(at, (b, Box::default()));
                    at
                }
            },
        };
        let w = &mut self.blocks[at].1;
        if w.len() <= i / 64 {
            let mut v = std::mem::take(w).into_vec();
            v.resize(i / 64 + 1, 0);
            *w = v.into_boxed_slice();
        }
        if w[i / 64] >> (i % 64) & 1 == 0 {
            w[i / 64] |= 1 << (i % 64);
            self.count += 1;
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let words: usize = self.blocks.iter().map(|b| b.1.len()).sum();
        let mut out = Vec::with_capacity(16 + self.blocks.len() * 8 + words * 8);
        out.extend_from_slice(DEAD_MAGIC);
        out.extend_from_slice(&(self.blocks.len() as u32).to_le_bytes());
        for (b, w) in &self.blocks {
            out.extend_from_slice(&b.to_le_bytes());
            out.extend_from_slice(&(w.len() as u32).to_le_bytes());
            for x in w.iter() {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
        let crc = crc32fast::hash(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8]) -> Result<DeadSet> {
        let bad = || internal("bad dead-entry set");
        let n = b.len().checked_sub(4).ok_or_else(bad)?;
        if crc32fast::hash(&b[..n]) != u32::from_le_bytes(b[n..].try_into().unwrap()) || b.get(..8) != Some(DEAD_MAGIC) {
            return Err(bad());
        }
        let mut p = 8;
        let u32_at = |p: &mut usize| -> Result<u32> {
            let v = b.get(*p..*p + 4).ok_or_else(bad)?;
            *p += 4;
            Ok(u32::from_le_bytes(v.try_into().unwrap()))
        };
        let nb = u32_at(&mut p)? as usize;
        let mut set = DeadSet::default();
        for _ in 0..nb {
            let blk = u32_at(&mut p)?;
            let nw = u32_at(&mut p)? as usize;
            let w = b.get(p..p + nw * 8).ok_or_else(bad)?;
            p += nw * 8;
            let w: Box<[u64]> = w.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)).collect();
            set.count += w.iter().map(|x| x.count_ones() as u64).sum::<u64>();
            if set.blocks.last().is_some_and(|l| l.0 >= blk) {
                return Err(bad());
            }
            set.blocks.push((blk, w));
        }
        if p != n {
            return Err(bad());
        }
        Ok(set)
    }
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
        s.serialize_str(&h)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(serde::de::Error::custom))
            .collect()
    }
}

/// `x % d` for a fixed `d`, by multiplication (Lemire, Kaser and Kurz, "Faster remainder by
/// direct computation"): exactly `%`'s result, without a 64-bit division (tens of cycles,
/// two per key's bloom bits).
#[derive(Clone, Copy)]
pub(crate) struct FastMod {
    m: u128,
    d: u64,
    /// 2^64 mod d (`bloom_bits`).
    wrap: u64,
}

impl FastMod {
    pub(crate) fn new(d: u64) -> FastMod {
        let d1 = d.max(1);
        FastMod {
            m: (u128::MAX / d1 as u128).wrapping_add(1),
            d,
            wrap: (u64::MAX % d1 + 1) % d1,
        }
    }

    #[inline]
    pub(crate) fn rem(self, a: u64) -> u64 {
        let low = self.m.wrapping_mul(a as u128);
        let d = self.d as u128;
        let bottom = ((low as u64 as u128) * d) >> 64;
        let top = (low >> 64) * d;
        ((top + bottom) >> 64) as u64
    }
}

/// The bloom filter bits of a key's hash `h` (`nbits` = the filter's bits): bit i is
/// (h1 + i h2 mod 2^64) mod nbits, for i < `BLOOM_K`. Each from the one before by additions
/// (h2's remainder added, 2^64's taken away when the 64-bit sum wraps), not a remainder each:
/// building a file's filter was a fifth of a compaction's instructions.
#[inline]
fn bloom_bits(h: u64, nbits: FastMod) -> impl Iterator<Item = usize> {
    let (h1, h2) = (h, (h >> 32) | 1);
    let n = nbits.d;
    // (Sums below 2n: a filter's bits are far fewer than 2^63.)
    debug_assert!(n < 1 << 62);
    let (step, wrap) = (nbits.rem(h2), nbits.wrap);
    let (mut v, mut r) = (h1, nbits.rem(h1));
    (0..BLOOM_K).map(move |i| {
        if i > 0 {
            let over;
            (v, over) = v.overflowing_add(h2);
            r += step;
            if r >= n {
                r -= n;
            }
            if over {
                r = if r >= wrap { r - wrap } else { r + n - wrap };
            }
        }
        r as usize
    })
}

fn bloom_set(bloom: &mut [u8], nbits: FastMod, h: u64) {
    for bit in bloom_bits(h, nbits) {
        bloom[bit / 8] |= 1 << (bit % 8);
    }
}

/// Whether a user key is a secondary index's entry (a relation's prefix whose index id isn't
/// 0, `keys::index_prefix`): read by scans of its index's ranges, never looked up alone by
/// a reader that a bloom filter would spare a block.
pub(crate) fn index_entry(uk: &[u8]) -> bool {
    uk.len() >= 8 && uk[..4] != [0; 4] && uk[4..8] != [0; 4]
}

pub fn sst_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id:016x}.sst"))
}

pub struct SstWriter {
    path: PathBuf,
    id: u64,
    out: BufWriter<super::durable::DFile>,
    /// The block's entries (format 2: its entries alone, `vals` holds their values).
    block: Vec<u8>,
    block_entries: usize,
    prev_key: Vec<u8>,
    /// `add_row`'s key (user key + version) when it goes `add_from`'s way: one buffer for every
    /// row, not one each.
    row_key: Vec<u8>,
    /// Per block: last key, offset, length, entries.
    index: Vec<(Vec<u8>, u64, u32, u32)>,
    /// Writes format 2 (`FORMAT`): the store's files; a transaction's runs are format 1.
    v2: bool,
    /// Its zstd context, made at its first block (`zstd::bulk::compress` sets one up per
    /// block).
    zc: Option<zstd::bulk::Compressor<'static>>,
    /// Format 2's block being made (`put2`, `body2`), with a whole key every 1 << `rlog`
    /// entries.
    b2: Block2,
    rlog: u8,
    /// Where a block ends: past this many bytes as format 1 counts them (`raw1`); none:
    /// `BLOCK_TARGET` for format 1, `ROW_BLOCK` or `INDEX_BLOCK` for format 2.
    block_target: Option<usize>,
    /// The bytes the block would take in format 1 (where format 2's blocks end too: a block
    /// holds the entries it held in format 1, and the cache holds it as it did).
    raw1: usize,
    hashes: Vec<u64>,
    /// Hashes of keys that came from the file `known_in` (a compaction's L1 input: `add_from`),
    /// kept apart: when the writer adopts that file's filter they are in it already.
    known: Vec<u64>,
    known_in: Option<u64>,
    last_user_hash: Option<u64>,
    /// A key not an index entry was added: the file gets a bloom filter (one of index
    /// entries alone gets none, `index_entry`).
    rows: bool,
    offset: u64,
    entries: u64,
    first_key: Option<Vec<u8>>,
    prefixes: bool,
    min_ts: u64,
    max_ts: u64,
    codec: Codec,
    /// fsync the file when it is finished (not for a transaction's spilled writes, which
    /// a crash discards).
    sync: bool,
    /// The bloom filter, when sized up front (`expect_keys`): its bits are set as keys come
    /// instead of keeping every key's hash until `finish`.
    bloom: Option<(Vec<u8>, FastMod)>,
    /// Values are a spilled run's (`txn::spill`: a tag byte first, bit 0 clear for a deletion).
    tagged: bool,
    /// Deletions added (`SstMeta::deletes`).
    deletes: u64,
    /// One index's entries (`index_run`): not hashed, and no filter made.
    index_run: bool,
    /// Fresh row ids in order. A filter cannot reject a row within the file.
    dense_heap: bool,
    /// Compress its blocks with a zstd dictionary of about `.0` bytes trained from its first
    /// `.1` bytes of blocks (`set_dict`): the blocks before it are held back (`held`: body,
    /// last key, entries) until it is made.
    dict: Option<(usize, usize)>,
    held: Vec<(Vec<u8>, Vec<u8>, u32)>,
    held_bytes: usize,
    /// The dictionary and a compressor with it (or none, when training found none: plain
    /// zstd blocks).
    zdict: Option<Option<(Vec<u8>, zstd::bulk::Compressor<'static>)>>,
    /// Its blocks so far (held or written) that are clean (`CleanBlocks`), and whether the
    /// block being made is not.
    clean: CleanBlocks,
    dirty: bool,
    /// The file whose dictionary and bloom filter it took to copy blocks of (`adopt`), the
    /// blocks it copied, and the filter (empty: the file had none).
    adopted: Option<Arc<SstReader>>,
    copied: Vec<u32>,
    carried: Vec<u8>,
    /// How many entries the copied blocks hold (each a user key of its own: clean blocks).
    copied_keys: u64,
    /// The block being made may grow to twice its target (`stretch`).
    stretched: bool,
    /// Its blocks of rows are written as column blocks where they fit one (`colblocks`), and
    /// whether one was (format 5).
    colblocks: bool,
    wrote_cols: bool,
    /// (The last field: dropped after `out`, whose buffer goes to the file first.)
    tmp: Unfinished,
}

/// A writer's file while it is written (`<id>.tmp`), removed when the writer goes without
/// `finish` having renamed it: on an error (a full disk's) as on `abandon`. Left behind, each
/// failed flush, compaction or big commit kept what it had written until the store was opened
/// again: on a full disk, the space the next attempt needs.
struct Unfinished(Option<PathBuf>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = super::durable::remove_file(&p);
        }
    }
}

/// A file with fewer bytes of blocks than this gets no dictionary (its blocks are plain zstd).
const DICT_MIN_SAMPLE: usize = 64 << 10;

/// Format 2's block as `SstWriter` makes it: the values (after the entries when it is done),
/// each restart's whole key, where its entry and value start, the block's version (its first
/// key's), the bytes entry 0 stores of its key, whether a value is derived.
#[derive(Default)]
struct Block2 {
    vals: Vec<u8>,
    rkeys: Vec<u8>,
    rends: Vec<u32>,
    roffs: Vec<u32>,
    rvals: Vec<u32>,
    ts: Option<[u8; 8]>,
    stored0: usize,
    derived: bool,
    /// Each stored value's length, in order (`colblocks` writers only); `odd`: an entry
    /// without one (a deletion, a derived value): not a column block.
    lens: Vec<u32>,
    odd: bool,
    /// The entries' keys, one after another, and where each ends (`colblocks` writers only:
    /// a column block's key column).
    keys: Vec<u8>,
    kends: Vec<u32>,
}

impl Block2 {
    fn clear(&mut self) {
        self.lens.clear();
        self.keys.clear();
        self.kends.clear();
        self.odd = false;
        self.vals.clear();
        self.rkeys.clear();
        self.rends.clear();
        self.roffs.clear();
        self.rvals.clear();
        self.ts = None;
        self.stored0 = 0;
        self.derived = false;
    }
}

impl SstWriter {
    /// A file of a transaction's spilled writes (`txn::spill`): uncompressed, not fsynced.
    pub fn create_temp(dir: &Path, id: u64) -> Result<Self> {
        let mut w = Self::create_with(dir, id, Codec::None, false)?;
        w.sync = false;
        w.tagged = true;
        Ok(w)
    }

    /// A linkable run (`Store::commit_sorted`'s `linked`): compressed as the store's files
    /// are, not fsynced (linking does). One that no other source holds keys of goes to L1
    /// as it is when its commit links it, so its entries are written once. Format 2, its
    /// values plain: every entry is of one command at one journal place, which its
    /// transaction's reads put back in front of each value (`SstReader::retagged`), and every
    /// key of one version, which reads after linking take for the commit's (`SstMeta::
    /// commit_ts`). (Builds before this wrote format 1, each value tagged: still read.)
    pub fn create_run(dir: &Path, id: u64, compress: bool) -> Result<Self> {
        let codec = if compress { Codec::Zstd } else { Codec::None };
        let mut w = Self::create_with(dir, id, codec, true)?;
        w.sync = false;
        w.plain_blocks();
        Ok(w)
    }

    /// Blocks as format 2 wrote them before small blocks and dictionaries: ending at
    /// `BLOCK_TARGET`, compressed without a dictionary. For files written on a statement's path
    /// or short-lived (a transaction's runs, flushes to L0): compressing against a dictionary
    /// takes twice the match-finding time (`ZSTD_compressBlock_fast_dictMatchState`: COPY in
    /// +4.5% of its instructions, INSERT ... SELECT +5.8%), and they are written again in the
    /// bottom level's form when a compaction or a clean close moves them to L1.
    pub(crate) fn plain_blocks(&mut self) {
        if self.entries == 0 {
            self.block_target = Some(BLOCK_TARGET);
            self.dict = None;
            self.colblocks = false;
        }
    }

    /// Write its blocks of a table's rows as column blocks where they fit one (format 5,
    /// `storage::colblock`): an L1 writer of a store that has them switched on, before its
    /// first entry. A zstd one with a dictionary (a compaction's), or one of LZ4 or none (a
    /// store that doesn't compress; `Store::rewrite_writer`'s LZ4 writer doesn't ask): its
    /// file is format 5 with a dictionary's offset and length 0, which no compressing store's
    /// compaction copies blocks of (`Copies::new`, `can_copy_from`). Not a file of plain
    /// blocks (`plain_blocks`: L0's, a transaction's runs).
    pub(crate) fn colblocks(&mut self) {
        let l1 = match self.codec {
            Codec::Zstd => self.dict.is_some(),
            Codec::Lz4 | Codec::None => self.block_target.is_none(),
        };
        if self.entries == 0 && self.v2 && l1 {
            self.colblocks = true;
        }
    }

    /// `create_run` as builds before format 2 runs wrote it: format 1, each value tagged
    /// (the tests' pinned old encoder; runs of deletions are still format 1, `create_temp`).
    #[doc(hidden)]
    pub fn create_run_v1(dir: &Path, id: u64, compress: bool) -> Result<Self> {
        let codec = if compress { Codec::Zstd } else { Codec::None };
        let mut w = Self::create_with(dir, id, codec, false)?;
        w.sync = false;
        w.tagged = true;
        Ok(w)
    }

    /// A whole key every 1 << `rlog` entries of format 2's blocks (`RLOG` but in tests).
    #[cfg(test)]
    pub(crate) fn restart_log(&mut self, rlog: u8) {
        assert!(self.entries == 0 && (1..=8).contains(&rlog));
        self.rlog = rlog;
    }

    /// End blocks past `n` bytes as format 1 counts them (by default `BLOCK_TARGET` for format
    /// 1, `ROW_BLOCK` / `INDEX_BLOCK` for format 2).
    #[cfg(test)]
    pub(crate) fn set_block_target(&mut self, n: usize) {
        self.block_target = Some(n);
    }

    /// Its blocks compressed without a dictionary (format 2), as builds before format 4 wrote.
    #[cfg(test)]
    pub(crate) fn no_dict(&mut self) {
        self.dict = None;
    }

    /// A run of one index's entries (`Txn::put_index_run`): a file of index entries alone gets
    /// no bloom filter (`finish`), so they aren't hashed for one as they come. (A row added
    /// anyway leaves the file without a filter, which every key passes.)
    pub fn index_run(&mut self) {
        self.index_run = true;
    }

    /// CREATE TABLE AS writes one version per hidden row id. File bounds
    /// exclude ids outside the run. An empty filter passes every key, so
    /// probes in gaps left by deletes still check the data blocks.
    pub(crate) fn dense_heap_run(&mut self) {
        debug_assert!(self.entries == 0 && !self.index_run && self.bloom.is_none());
        self.dense_heap = true;
    }

    /// Size the bloom filter for about `n` user keys now (a big ingested commit's: 8 bytes
    /// a key less to hold until the end).
    pub fn expect_keys(&mut self, n: usize) {
        if self.entries == 0 {
            let b = vec![0u8; (n * BLOOM_BITS_PER_KEY).max(64).div_ceil(8)];
            let m = FastMod::new(b.len() as u64 * 8);
            self.bloom = Some((b, m));
        }
    }

    /// A store file (format 2), its blocks zstd-compressed when `compress`.
    pub fn create(dir: &Path, id: u64, compress: bool) -> Result<Self> {
        Self::create_with(dir, id, if compress { Codec::Zstd } else { Codec::None }, true)
    }

    /// A file of format 2 (`v2`) or 1, its blocks compressed by `codec` (format 1: zstd or
    /// none, as builds before format 2 read).
    pub fn create_with(dir: &Path, id: u64, codec: Codec, v2: bool) -> Result<Self> {
        let path = sst_path(dir, id);
        let tmp = path.with_extension("tmp");
        let out = BufWriter::with_capacity(256 * 1024, super::durable::DFile::create(&tmp)?);
        let codec = match (v2, codec) {
            (false, Codec::Lz4) => Codec::Zstd,
            (_, c) => c,
        };
        Ok(SstWriter {
            path,
            id,
            out,
            block: Vec::with_capacity(BLOCK_TARGET + 1024),
            block_entries: 0,
            prev_key: Vec::new(),
            row_key: Vec::new(),
            index: Vec::new(),
            v2,
            zc: None,
            b2: Block2::default(),
            rlog: RLOG,
            block_target: None,
            raw1: 0,
            hashes: Vec::new(),
            known: Vec::new(),
            known_in: None,
            last_user_hash: None,
            rows: false,
            offset: 0,
            entries: 0,
            first_key: None,
            prefixes: false,
            min_ts: u64::MAX,
            max_ts: 0,
            codec,
            sync: true,
            bloom: None,
            tagged: false,
            deletes: 0,
            index_run: false,
            dense_heap: false,
            dict: (v2 && codec == Codec::Zstd).then_some((DICT_BYTES, DICT_SAMPLE)),
            held: Vec::new(),
            held_bytes: 0,
            zdict: None,
            clean: CleanBlocks::default(),
            dirty: false,
            adopted: None,
            copied: Vec::new(),
            carried: Vec::new(),
            copied_keys: 0,
            stretched: false,
            colblocks: false,
            wrote_cols: false,
            tmp: Unfinished(Some(tmp)),
        })
    }

    /// Whether blocks of `f` can be copied into it (`copy_block`): it took `f`'s dictionary
    /// and filter (`adopt`), or can still take them: a format 2 writer that wrote no block yet
    /// (blocks held for a dictionary are written with `f`'s), compressing as `f`'s blocks are
    /// read (a file with a dictionary; without one, a writer that doesn't compress).
    pub fn can_copy_from(&self, f: &Arc<SstReader>) -> bool {
        if f.legacy_order() { return false; }
        match &self.adopted {
            Some(a) => Arc::ptr_eq(a, f),
            None => {
                self.v2
                    && f.v2
                    && f.meta.commit_ts.is_none()
                    && f.retag.is_none()
                    && self.index.is_empty()
                    && self.zdict.is_none()
                    && !self.index_run
                    && !self.dense_heap
                    && self.bloom.is_none()
                    && match self.codec {
                        Codec::Zstd => f.ddict.is_some(),
                        Codec::None => f.ddict.is_none(),
                        Codec::Lz4 => false,
                    }
            }
        }
    }

    /// Take `f`'s dictionary for its blocks (the ones held back for training one too) and its
    /// bloom filter, to copy `f`'s blocks (`can_copy_from` first).
    pub fn adopt(&mut self, f: &Arc<SstReader>) -> Result<()> {
        if self.adopted.is_some() {
            return Ok(());
        }
        debug_assert!(self.can_copy_from(f));
        self.zdict = Some(match f.dict_bytes()? {
            Some(d) => {
                let c = zstd::bulk::Compressor::with_dictionary(ZSTD_LEVEL, &d).map_err(|e| internal(format!("zstd: {e}")))?;
                Some((d, c))
            }
            None => None,
        });
        self.dict = None;
        for (raw, last, n) in std::mem::take(&mut self.held) {
            self.write_block(&raw, last, n)?;
        }
        self.held_bytes = 0;
        self.carried = f.bloom.clone();
        self.min_ts = self.min_ts.min(f.meta.min_ts);
        self.max_ts = self.max_ts.max(f.meta.max_ts);
        // (A file with column blocks, storage format 5: its blocks copied keep theirs, so the
        // output is one too.)
        self.wrote_cols |= f.meta.cols;
        self.adopted = Some(f.clone());
        Ok(())
    }

    /// Block `b` of the file it adopted (`adopt`), copied as it is stored: `data` (its codec
    /// byte to its crc), its last key and entry count from the file's index, its first key
    /// when it is this file's first entry. The block being made ends first. Every key of it
    /// must come after the keys added so far and before those added next.
    pub fn copy_block(&mut self, b: usize, data: &[u8], last: &[u8], n: u32, first: Option<&[u8]>) -> Result<()> {
        self.finish_block()?;
        if self.first_key.is_none() {
            self.first_key = Some(first.ok_or_else(|| internal("a copied block's first key"))?.to_vec());
        }
        // Each copied block is prefix-free. A newly inserted predecessor
        // might be a prefix of the first key in the copied block.
        self.prefixes |= self.entries > 0 && (b == 0 || self.adopted.as_ref().is_none_or(|f| {
            f.prefixes() || user_key(&self.prev_key) != user_key(f.block_last_key(b - 1))
        }));
        self.out.write_all(data)?;
        self.index.push((last.to_vec(), self.offset, data.len() as u32, n));
        self.offset += data.len() as u64;
        self.entries += n as u64;
        self.prev_key.clear();
        self.prev_key.extend_from_slice(last);
        self.last_user_hash = None;
        self.rows |= !self.carried.is_empty();
        self.clean.push(true);
        self.copied.push(b as u32);
        self.copied_keys += n as u64;
        Ok(())
    }

    /// Whether the block being made holds entries, but under a quarter of its target: a
    /// block copied after it would leave it that small.
    pub fn pending_small(&self) -> bool {
        self.block_entries > 0 && self.block_bytes1() < self.target(index_entry(user_key(&self.prev_key))) / 4
    }

    /// Let the block being made grow to twice its target (until it ends, or `false`): it
    /// takes in a block that would otherwise be copied after it small (`pending_small`).
    pub fn stretch(&mut self, on: bool) {
        self.stretched = on;
    }

    /// Where a block of a table's rows (or index entries, `index`) ends.
    fn target(&self, index: bool) -> usize {
        match self.block_target {
            Some(t) => t,
            None if !self.v2 => BLOCK_TARGET,
            None if index => INDEX_BLOCK,
            None => ROW_BLOCK,
        }
    }

    /// How many blocks it copied.
    pub fn copied_blocks(&self) -> usize {
        self.copied.len()
    }

    /// Compress its blocks with a zstd dictionary of about `size` bytes trained from its first
    /// `sample` bytes of blocks (format 4; a format 2 zstd writer only, before its first
    /// block).
    #[cfg(test)]
    pub(crate) fn set_dict(&mut self, size: usize, sample: usize) {
        if self.v2 && self.codec == Codec::Zstd && self.entries == 0 {
            self.dict = Some((size, sample));
        }
    }

    pub fn entries(&self) -> u64 {
        self.entries
    }

    pub fn approx_size(&self) -> u64 {
        // (Blocks held back for a dictionary: about a third of their bytes once compressed.)
        self.offset + (self.block.len() + self.b2.vals.len() + self.held_bytes / 3) as u64
    }

    /// The block's bytes so far as format 1 counts them (`raw1`).
    fn block_bytes1(&self) -> usize {
        if self.v2 { self.raw1 } else { self.block.len() }
    }

    /// Keys must arrive in strictly increasing order.
    pub fn add(&mut self, key: &[u8], value: Option<&[u8]>) -> Result<()> {
        self.add_from(key, value, None)
    }

    /// `add` of an entry read from the file with id `from` (a compaction's L1 input), whose
    /// bloom filter holds its user key: when the writer adopts that file's filter (`adopt`),
    /// the key's bits aren't set again (`copied_bloom`).
    pub fn add_from(&mut self, key: &[u8], value: Option<&[u8]>, from: Option<u64>) -> Result<()> {
        if self.first_key.is_none() {
            self.first_key = Some(key.to_vec());
        } else if key.len() > self.prev_key.len() && key.len() > 8 && user_key(key).starts_with(user_key(&self.prev_key)) {
            // Restart comparisons and shared-prefix runs within a block can
            // still use byte order. The block index must compare versions.
            self.prefixes = true;
            self.finish_block()?;
        }
        let at_start = self.block_entries == 0;
        if self.v2 {
            self.put2(key, value);
        } else {
            self.put1(key, value);
        }
        self.prev_key.clear();
        self.prev_key.extend_from_slice(key);
        self.block_entries += 1;
        self.entries += 1;
        let deleted = match value {
            None => true,
            Some(v) => self.tagged && v.first().is_none_or(|t| t & 1 == 0),
        };
        self.deletes += deleted as u64;
        self.dirty |= deleted;
        let ts = key_ts(key);
        self.min_ts = self.min_ts.min(ts);
        self.max_ts = self.max_ts.max(ts);
        let index = index_entry(user_key(key));
        self.rows |= !index;
        if !self.index_run {
            let h = if self.v2 { hash64_2(user_key(key)) } else { hash64(user_key(key)) };
            if self.last_user_hash != Some(h) {
                match (&mut self.bloom, from) {
                    (Some((b, m)), _) => bloom_set(b, *m, h),
                    (None, Some(f)) => {
                        // (Keys of one file at a time: another file's before them are not.)
                        if self.known_in != Some(f) {
                            self.hashes.append(&mut self.known);
                            self.known_in = Some(f);
                        }
                        self.known.push(h);
                    }
                    (None, None) => self.hashes.push(h),
                }
                self.last_user_hash = Some(h);
            } else {
                // (Another version of the key before: this block isn't clean, nor the one
                // before when that one ended with it. Equal hashes of two keys only cost a
                // copy.)
                self.dirty = true;
                if at_start && let Some(b) = self.clean.len().checked_sub(1) {
                    self.clean.unset(b);
                }
            }
        } else {
            self.dirty = true;
        }
        let target = self.target(index) << self.stretched as u32;
        if self.block_bytes1() >= target {
            self.finish_block()?;
        }
        Ok(())
    }

    /// The last key added (with its version; empty: none yet).
    pub(crate) fn last_key(&self) -> &[u8] {
        &self.prev_key
    }

    /// `add` of a secondary index's entry to an index run (`index_run`) of plain values: its
    /// user key `ukey` under `version`, its value the row's data key, `table` (the table's
    /// 8-byte prefix) and the user key's last `tail` bytes. The block's bytes, the restarts
    /// and every counter are `add`'s of that key and value (`put2`'s entry with the version
    /// left out and the value derived: tests::index_entries_append_as_added compares the
    /// files), without the key and value being put together to be taken apart again. An entry
    /// or writer that isn't such a one (another version than the block's, a user key that
    /// holds the one before as its beginning, a table prefix the key doesn't start with, a
    /// tagged or format 1 writer) goes through `add`.
    pub fn add_index_entry(&mut self, ukey: &[u8], version: &[u8; 8], table: &[u8], tail: usize) -> Result<()> {
        let ulen = ukey.len();
        let restart = self.block_entries.is_multiple_of(1 << self.rlog);
        if restart && !self.prev_key.is_empty() && ulen > self.prev_key.len() - 8 && ukey.starts_with(user_key(&self.prev_key)) {
            return self.add_index_entry_whole(ukey, version, table, tail);
        }
        // (The bytes shared with the key before: found inside both user keys, they are the
        // whole keys' shared bytes too.)
        let common = if restart {
            0
        } else {
            let prev = &self.prev_key[..self.prev_key.len().saturating_sub(8)];
            let c = common_prefix(prev, ukey);
            if c >= prev.len().min(ulen) {
                return self.add_index_entry_whole(ukey, version, table, tail);
            }
            c
        };
        let plain = self.v2
            && self.index_run
            && !self.tagged
            && self.b2.ts.is_none_or(|ts| ts == *version)
            && ulen >= 8
            && tail <= ulen
            && table.len() == 8
            && table[..4] == ukey[..4]
            && table[4..] == [0; 4]
            && index_entry(ukey);
        if !plain {
            return self.add_index_entry_whole(ukey, version, table, tail);
        }
        if self.first_key.is_none() {
            let mut k = Vec::with_capacity(ulen + 8);
            k.extend_from_slice(ukey);
            k.extend_from_slice(version);
            self.first_key = Some(k);
        }
        let b = &mut self.b2;
        b.ts.get_or_insert(*version);
        b.derived = true;
        b.odd = true;
        let (klen, vl) = (ulen + 8, 8 + tail + 1);
        self.raw1 += varint_len(common) + varint_len(klen - common) + varint_len(vl) + klen - common + vl - 1;
        if restart {
            b.roffs.push(self.block.len() as u32);
            b.rvals.push(b.vals.len() as u32);
            b.rkeys.extend_from_slice(ukey);
            b.rkeys.extend_from_slice(version);
            b.rends.push(b.rkeys.len() as u32);
            if self.block_entries == 0 {
                b.stored0 = ulen;
            }
        }
        put_varint(&mut self.block, common as u64);
        put_varint(&mut self.block, ((ulen - common) << 2 | F_TS | F_DERIVED) as u64);
        put_varint(&mut self.block, tail as u64);
        self.block.extend_from_slice(&ukey[common..]);
        self.prev_key.clear();
        self.prev_key.extend_from_slice(ukey);
        self.prev_key.extend_from_slice(version);
        self.block_entries += 1;
        self.entries += 1;
        let ts = !u64::from_be_bytes(*version);
        self.min_ts = self.min_ts.min(ts);
        self.max_ts = self.max_ts.max(ts);
        self.dirty = true;
        if self.raw1 >= self.target(true) << self.stretched as u32 {
            self.finish_block()?;
        }
        Ok(())
    }

    /// `add_index_entry` through `add`: the key and value put together.
    #[cold]
    #[inline(never)]
    fn add_index_entry_whole(&mut self, ukey: &[u8], version: &[u8; 8], table: &[u8], tail: usize) -> Result<()> {
        let key = [ukey, &version[..]].concat();
        let value = [table, &ukey[ukey.len() - tail.min(ukey.len())..]].concat();
        self.add(&key, Some(&value))
    }

    /// `add` of row `ukey` at `version` with value `value` (the storage key `ukey` + `version`), as
    /// `add_from` writes it, byte for byte, for a run of rows in key order sharing one version (a
    /// table's rewrite, `rewrite::Out::row`): the key isn't assembled, the key before keeps its
    /// version (only the user key copied), and the entry's numbers and shared bytes are worked
    /// out in line. Anything else (a block's first entry, another version, a user key of another
    /// length or past 32 bytes, a value that may be derived from its key, a tagged writer, an
    /// index run, column blocks, format 1) takes `add_from`'s way.
    pub fn add_row(&mut self, ukey: &[u8], version: &[u8; 8], value: &[u8]) -> Result<()> {
        let ul = ukey.len();
        let klen = ul + 8;
        // (`derived_tail`'s first tests: a value that passes them goes `add_from`'s way.)
        let derived = value.len() >= 8 && ul >= 4 && value[..4] == ukey[..4] && value[4..8] == [0; 4];
        let fast = self.v2
            && !self.index_run
            && !self.tagged
            && !self.colblocks
            && !derived
            && (8..=32).contains(&ul)
            && self.block_entries > 0
            && self.prev_key.len() == klen
            && self.prev_key[ul..] == version[..]
            && self.b2.ts == Some(*version);
        if !fast {
            let mut key = std::mem::take(&mut self.row_key);
            key.clear();
            key.extend_from_slice(ukey);
            key.extend_from_slice(version);
            let r = self.add_from(&key, Some(value), None);
            self.row_key = key;
            return r;
        }
        #[inline(always)]
        fn varint(out: &mut Vec<u8>, v: usize) {
            match v < 0x80 {
                true => out.push(v as u8),
                false => put_varint(out, v as u64),
            }
        }
        // (`put2`'s entry: its version the block's, `F_TS`; no derived value.)
        let restart = self.block_entries.is_multiple_of(1 << self.rlog);
        // Consecutive heap row ids often differ only in the last byte.
        // Then all three entry varints and the key suffix fit in four
        // bytes. The preceding row already supplied the block's version.
        if self.dense_heap
            && !restart
            && ul == 17
            && value.len() < 127
            && self.prev_key[..16] == ukey[..16]
            && self.prev_key[16] < ukey[16]
        {
            self.block.extend_from_slice(&[16, (1 << 2 | F_TS) as u8, value.len() as u8 + 1, ukey[16]]);
            self.b2.vals.extend_from_slice(value);
            self.prev_key[16] = ukey[16];
            self.block_entries += 1;
            self.entries += 1;
            // Format 1 counts the version's eight bytes as well.
            self.raw1 += 4 + 8 + value.len();
            if self.raw1 >= self.target(false) << self.stretched as u32 {
                self.finish_block()?;
            }
            return Ok(());
        }
        let common = if restart { 0 } else { common_prefix(&self.prev_key[..ul], ukey) };
        debug_assert!(common < ul, "rows in key order, each key once");
        let vl = value.len() + 1;
        self.raw1 += varint_len(common) + varint_len(klen - common) + varint_len(vl) + klen - common + vl - 1;
        let b = &mut self.b2;
        if restart {
            b.roffs.push(self.block.len() as u32);
            b.rvals.push(b.vals.len() as u32);
            b.rkeys.extend_from_slice(ukey);
            b.rkeys.extend_from_slice(version);
            b.rends.push(b.rkeys.len() as u32);
        }
        varint(&mut self.block, common);
        varint(&mut self.block, (ul - common) << 2 | F_TS);
        varint(&mut self.block, vl);
        self.block.extend_from_slice(&ukey[common..]);
        b.vals.extend_from_slice(value);
        // (`add_from`'s: the key before is this one, its version the same; not a deletion.)
        self.prev_key[..ul].copy_from_slice(ukey);
        self.block_entries += 1;
        self.entries += 1;
        let ts = key_ts(&self.prev_key);
        self.min_ts = self.min_ts.min(ts);
        self.max_ts = self.max_ts.max(ts);
        let index = index_entry(ukey);
        self.rows |= !index;
        let h = hash64_2(ukey);
        if self.last_user_hash != Some(h) {
            match &mut self.bloom {
                Some((b, m)) => bloom_set(b, *m, h),
                None => self.hashes.push(h),
            }
            self.last_user_hash = Some(h);
        } else {
            self.dirty = true;
        }
        let target = self.target(index) << self.stretched as u32;
        if self.block_bytes1() >= target {
            self.finish_block()?;
        }
        Ok(())
    }

    /// `add` of a deletion of user key `ukey` at `version` (the storage key `ukey` + `version`),
    /// as `add_from` writes it, byte for byte, for a run of deletions in key order sharing one
    /// version (`spill::Runs::write_deletes`): the key isn't assembled, the one before isn't
    /// copied whole (its version is the same) and the filter's and values' cases are left out.
    /// Anything else (another version, a key of another length or past 32 bytes, a writer
    /// with a filter or column blocks) takes `add_from`'s way.
    pub fn add_deletion(&mut self, ukey: &[u8], version: &[u8; 8]) -> Result<()> {
        let ul = ukey.len();
        let klen = ul + 8;
        let pl = self.prev_key.len();
        let fast = self.v2
            && self.index_run
            && !self.colblocks
            && self.bloom.is_none()
            && (8..=32).contains(&ul)
            && self.block_entries > 0
            && pl == klen
            && self.prev_key[ul..] == version[..]
            && self.b2.ts == Some(*version);
        if !fast {
            // (The key made whole: on the stack where it fits, as the runs' writer made it.)
            if klen <= 48 {
                let mut key = [0u8; 48];
                key[..ul].copy_from_slice(ukey);
                key[ul..klen].copy_from_slice(version);
                return self.add_from(&key[..klen], None, None);
            }
            let mut key = Vec::with_capacity(klen);
            key.extend_from_slice(ukey);
            key.extend_from_slice(version);
            return self.add_from(&key, None, None);
        }
        // (`put2` of the key and no value: its version the block's, `F_TS`. Its helpers in
        // line: `common_prefix` and `put_varint` were calls of their own here, as they aren't
        // in `add_from`. The key's bytes copied as before: a loop of pushes cost more than the
        // call to memcpy.)
        #[inline(always)]
        fn prefix(a: &[u8], b: &[u8]) -> usize {
            let n = a.len().min(b.len());
            let mut i = 0;
            while i + 8 <= n {
                let x = u64::from_le_bytes(a[i..i + 8].try_into().unwrap()) ^ u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
                if x != 0 {
                    return i + (x.trailing_zeros() / 8) as usize;
                }
                i += 8;
            }
            while i < n && a[i] == b[i] {
                i += 1;
            }
            i
        }
        #[inline(always)]
        fn varint(out: &mut Vec<u8>, v: usize) {
            match v < 0x80 {
                true => out.push(v as u8),
                false => put_varint(out, v as u64),
            }
        }
        let restart = self.block_entries.is_multiple_of(1 << self.rlog);
        let common = if restart { 0 } else { prefix(&self.prev_key[..ul], ukey) };
        debug_assert!(common < ul, "deletions in key order, each key once");
        self.raw1 += varint_len(common) + varint_len(klen - common) + 1 + klen - common;
        let b = &mut self.b2;
        if restart {
            b.roffs.push(self.block.len() as u32);
            b.rvals.push(b.vals.len() as u32);
            b.rkeys.extend_from_slice(ukey);
            b.rkeys.extend_from_slice(version);
            b.rends.push(b.rkeys.len() as u32);
        }
        let share = if restart { 0 } else { common };
        varint(&mut self.block, share);
        varint(&mut self.block, (ul - share) << 2 | F_TS);
        self.block.push(0);
        self.block.extend_from_slice(&ukey[share..]);
        b.odd = true;
        // (`add_from`'s: the key before is this one, its version the same.)
        self.prev_key[..ul].copy_from_slice(ukey);
        self.block_entries += 1;
        self.entries += 1;
        self.deletes += 1;
        self.dirty = true;
        let ts = key_ts(&self.prev_key);
        self.min_ts = self.min_ts.min(ts);
        self.max_ts = self.max_ts.max(ts);
        let index = index_entry(ukey);
        self.rows |= !index;
        let target = self.target(index) << self.stretched as u32;
        if self.block_bytes1() >= target {
            self.finish_block()?;
        }
        Ok(())
    }

    /// The block being made, whose last entry is more than the block's target, ended as two:
    /// the entries before it, then it alone. A read of the keys before it doesn't decompress
    /// it (an estimate record of megabytes), and the file's index tells it is one entry
    /// (`SstReader::may_hold_range`). (Decided as the block ends, not as each entry comes:
    /// a check an entry cost index builds and COPY +0.1-0.3%.) Its two blocks end in
    /// `finish_block` again: the first was under its target, the second is one entry.
    #[cold]
    #[inline(never)]
    fn end_apart(&mut self) -> Result<()> {
        let (last, dirty) = (self.prev_key.clone(), self.dirty);
        let raw = self.body2();
        let ents = Block::load(&raw, &last, None)?.expand();
        (self.block_entries, self.raw1) = (0, 0);
        for i in 0..ents.len() {
            if i + 1 == ents.len() {
                self.dirty = dirty;
                self.finish_block()?;
            }
            let k = ents.key(i);
            self.put2(k, ents.value_ref(i));
            self.block_entries += 1;
            self.prev_key.clear();
            self.prev_key.extend_from_slice(k);
        }
        self.dirty = dirty;
        self.finish_block()
    }

    /// Format 1's entry: the key's bytes after those it shares with the one before (none at
    /// a restart), then the value.
    fn put1(&mut self, key: &[u8], value: Option<&[u8]>) {
        // (A whole key at every restart: `Block::decode` keeps the restarts where they are.)
        let shared = if self.block_entries.is_multiple_of(RESTART) { 0 } else { common_prefix(&self.prev_key, key) };
        put_varint(&mut self.block, shared as u64);
        put_varint(&mut self.block, (key.len() - shared) as u64);
        put_varint(
            &mut self.block,
            value.map(|v| v.len() as u64 + 1).unwrap_or(0),
        );
        self.block.extend_from_slice(&key[shared..]);
        if let Some(v) = value {
            self.block.extend_from_slice(v);
        }
    }

    /// Format 2's entry, in the form `Block` reads (`Block::decode_with` makes the same of a
    /// format 1 block): the version left out when it is the block's, a value the key's tail
    /// derives as that length, other values after the block's entries. (Inlined into
    /// `add_from` as before `end_apart` called it too: out of line, a call an entry cost index
    /// builds +1%.)
    #[inline(always)]
    fn put2(&mut self, key: &[u8], value: Option<&[u8]>) {
        let b = &mut self.b2;
        let klen = key.len();
        let ts = *b.ts.get_or_insert_with(|| <[u8; 8]>::try_from(&key[klen.saturating_sub(8)..]).unwrap_or([0xFF; 8]));
        let mut flags = 0;
        let mut ukey = klen;
        if klen >= 8 && key[klen - 8..] == ts {
            flags |= F_TS;
            ukey -= 8;
        }
        let tail = value.and_then(|v| derived_tail(key, v));
        if tail.is_some() {
            flags |= F_DERIVED;
            b.derived = true;
        }
        let restart = self.block_entries.is_multiple_of(1 << self.rlog);
        let common = if restart { 0 } else { common_prefix(&self.prev_key, key) };
        let vl = value.map_or(0, |v| v.len() + 1);
        // (Format 1's entry: its three lengths, the key's bytes past the shared ones, the value.)
        self.raw1 += varint_len(common) + varint_len(klen - common) + varint_len(vl) + klen - common + vl.saturating_sub(1);
        let share = if restart {
            b.roffs.push(self.block.len() as u32);
            b.rvals.push(b.vals.len() as u32);
            b.rkeys.extend_from_slice(key);
            b.rends.push(b.rkeys.len() as u32);
            if self.block_entries == 0 {
                b.stored0 = ukey;
            }
            0
        } else {
            common.min(ukey)
        };
        put_varint(&mut self.block, share as u64);
        put_varint(&mut self.block, ((ukey - share) << 2 | flags) as u64);
        put_varint(&mut self.block, tail.unwrap_or(vl) as u64);
        self.block.extend_from_slice(&key[share..ukey]);
        if let (Some(v), None) = (value, tail) {
            b.vals.extend_from_slice(v);
            if self.colblocks {
                b.lens.push(v.len() as u32);
                b.keys.extend_from_slice(key);
                b.kends.push(b.keys.len() as u32);
            }
        } else {
            b.odd = true;
        }
    }

    /// Format 2's block body: the entries, their values, and what `Block::load` reads from
    /// its end (the restarts as `Block::restarts` holds them). (Inlined into `finish_block`
    /// as before `end_apart` called it too.)
    #[inline(always)]
    fn body2(&mut self) -> Vec<u8> {
        let b = &mut self.b2;
        let mut raw = std::mem::take(&mut self.block);
        let vbase = raw.len() as u32;
        // (Format 5: a block of rows alone, its values as columns when they fit them.)
        let cols = self.colblocks && !b.odd && b.lens.len() == self.block_entries && super::colblock::encode_lens(&b.vals, &b.lens, &b.keys, &b.kends, vbase as usize, &mut raw);
        if !cols {
            raw.extend_from_slice(&b.vals);
        }
        self.wrote_cols |= cols;
        let nr = b.roffs.len();
        let rkey_at = |i: usize| &b.rkeys[if i == 0 { 0 } else { b.rends[i - 1] as usize }..b.rends[i] as usize];
        let common = match nr {
            0 => 0,
            n => {
                let (x, y) = (rkey_at(0), rkey_at(n - 1));
                x.iter().zip(y).take_while(|(p, q)| p == q).count().min(b.stored0)
            }
        };
        raw.reserve(nr * 12 + TRAILER);
        for (i, off) in b.roffs.iter().enumerate() {
            let w = word(&rkey_at(i)[common..]) >> 32 << 32 | *off as u64;
            raw.extend_from_slice(&w.to_le_bytes());
        }
        for v in &b.rvals {
            raw.extend_from_slice(&(v + vbase).to_le_bytes());
        }
        raw.extend_from_slice(&b.ts.unwrap_or([0xFF; 8]));
        raw.extend_from_slice(&(self.block_entries as u32).to_le_bytes());
        raw.extend_from_slice(&(nr as u32).to_le_bytes());
        raw.extend_from_slice(&(common as u16).to_le_bytes());
        raw.push(b.derived as u8 | (cols as u8) << 1 | self.rlog << 4);
        b.clear();
        raw
    }

    fn finish_block(&mut self) -> Result<()> {
        if self.block_entries == 0 {
            return Ok(());
        }
        // (Past twice its target by its last entry, which the block was under before: that
        // entry, of more than the target, a block of its own. Decided here, once a block: a
        // check in `add_from` changed its registers, +0.2% on index builds.)
        if self.v2 && self.block_entries > 1 && self.raw1 >= self.target(index_entry(user_key(&self.prev_key))) << (self.stretched as u32 + 1) {
            return self.end_apart();
        }
        let raw = if self.v2 { self.body2() } else { std::mem::take(&mut self.block) };
        let n = self.block_entries as u32;
        self.block_entries = 0;
        self.raw1 = 0;
        self.clean.push(!self.dirty);
        self.dirty = false;
        self.stretched = false;
        if let (Some((_, sample)), None) = (self.dict, &self.zdict) {
            self.held_bytes += raw.len();
            self.held.push((raw, self.prev_key.clone(), n));
            self.block = Vec::with_capacity(BLOCK_TARGET + 1024);
            if self.held_bytes >= sample {
                self.train()?;
            }
            return Ok(());
        }
        let last = self.prev_key.clone();
        self.write_block(&raw, last, n)?;
        self.block = raw;
        self.block.clear();
        Ok(())
    }

    /// The dictionary trained from the blocks held back (`held`), then those written with it.
    fn train(&mut self) -> Result<()> {
        let (size, _) = self.dict.expect("a dictionary asked for");
        let made = if self.held_bytes < DICT_MIN_SAMPLE || self.held.len() < 8 {
            None
        } else {
            let samples: Vec<&[u8]> = self.held.iter().map(|h| h.0.as_slice()).collect();
            finalize_dict(&samples, size)
        };
        self.zdict = Some(match made {
            Some(d) => {
                let c = zstd::bulk::Compressor::with_dictionary(ZSTD_LEVEL, &d).map_err(|e| internal(format!("zstd: {e}")))?;
                Some((d, c))
            }
            None => None,
        });
        for (raw, last, n) in std::mem::take(&mut self.held) {
            self.write_block(&raw, last, n)?;
        }
        self.held_bytes = 0;
        Ok(())
    }

    /// A finished block's body compressed (or not) and written, with its index entry.
    fn write_block(&mut self, raw: &[u8], last: Vec<u8>, n: u32) -> Result<()> {
        let mut data = Vec::with_capacity(raw.len() + 9);
        let zstd_err = |e: std::io::Error| internal(format!("zstd: {e}"));
        let packed = match self.codec {
            Codec::None => None,
            Codec::Zstd if matches!(self.zdict, Some(Some(_))) => {
                let (_, zc) = self.zdict.as_mut().and_then(|z| z.as_mut()).expect("a dictionary");
                Some((3, zc.compress(raw).map_err(zstd_err)?))
            }
            Codec::Zstd => {
                if self.zc.is_none() {
                    self.zc = Some(zstd::bulk::Compressor::new(if self.v2 { ZSTD_LEVEL } else { 1 }).map_err(zstd_err)?);
                }
                let zc = self.zc.as_mut().expect("a zstd context");
                Some((1, zc.compress(raw).map_err(zstd_err)?))
            }
            Codec::Lz4 => Some((2, lz4_flex::block::compress(raw))),
        };
        match packed {
            Some((tag, c)) if c.len() < raw.len() * 7 / 8 => {
                data.push(tag);
                data.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                data.extend_from_slice(&c);
            }
            _ => {
                data.push(0);
                data.extend_from_slice(raw);
            }
        }
        let crc = crc32fast::hash(&data);
        data.extend_from_slice(&crc.to_le_bytes());
        self.out.write_all(&data)?;
        self.index.push((last, self.offset, data.len() as u32, n));
        self.offset += data.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<SstMeta> {
        self.finish_block()?;
        if self.dict.is_some() && self.zdict.is_none() {
            self.train()?;
        }
        // (Format 4: the dictionary after the blocks, with its crc32.)
        let dict = match self.zdict.take() {
            Some(Some((mut d, _))) => {
                let at = self.offset;
                d.extend_from_slice(&crc32fast::hash(&d).to_le_bytes());
                self.out.write_all(&d)?;
                self.offset += d.len() as u64;
                Some((at, d.len() as u64))
            }
            _ => None,
        };
        let mut index = Vec::new();
        put_varint(&mut index, self.index.len() as u64);
        for (k, off, len, n) in &self.index {
            put_varint(&mut index, k.len() as u64);
            index.extend_from_slice(k);
            put_varint(&mut index, *off);
            put_varint(&mut index, *len as u64);
            if self.v2 {
                put_varint(&mut index, *n as u64);
            }
        }
        let index_off = self.offset;
        self.out.write_all(&index)?;
        self.offset += index.len() as u64;

        let bloom = match self.bloom.take() {
            // (Index entries are scanned, not read by key: no filter, so no time building one
            // and no memory holding it. An empty filter passes every key, in builds before
            // this one too.)
            _ if !self.rows || self.index_run || self.dense_heap => Vec::new(),
            Some((b, _)) => b,
            None if !self.copied.is_empty() => self.copied_bloom()?,
            None => {
                self.hashes.append(&mut self.known);
                let nbits = (self.hashes.len() * BLOOM_BITS_PER_KEY).max(64);
                let mut bloom = vec![0u8; nbits.div_ceil(8)];
                let m = FastMod::new(bloom.len() as u64 * 8);
                for h in &self.hashes {
                    bloom_set(&mut bloom, m, *h);
                }
                bloom
            }
        };
        let bloom_off = self.offset;
        self.out.write_all(&bloom)?;
        self.offset += bloom.len() as u64;

        let mut footer = Vec::with_capacity(FOOTER4_LEN);
        let tail: &[u64] = match (self.v2, dict) {
            (false, _) => &[MAGIC],
            (true, _) if self.wrote_cols => &[FORMAT_COLS as u64, MAGIC2],
            (true, None) => &[FORMAT as u64, MAGIC2],
            (true, Some(_)) => &[FORMAT_DICT as u64, MAGIC2],
        };
        let head: &[u64] = match dict {
            Some((at, n)) => &[at, n],
            None if self.wrote_cols => &[0, 0],
            None => &[],
        };
        for v in head.iter().chain(&[index_off, index.len() as u64, bloom_off, bloom.len() as u64, self.entries]).chain(tail) {
            footer.extend_from_slice(&v.to_le_bytes());
        }
        self.out.write_all(&footer)?;
        self.offset += footer.len() as u64;
        // (The buffer's last bytes: a full disk's ENOSPC here is 53100 as any other write's,
        // not an internal error.)
        let file = self.out.into_inner().map_err(|e| crate::error::Error::from(e.into_error()))?;
        if self.sync {
            super::fileio::sync(|| file.sync_all())?;
        }
        super::fileio::wrote_sst(self.offset);
        super::durable::rename(&self.path.with_extension("tmp"), &self.path)?;
        self.tmp.0 = None;
        Ok(SstMeta {
            id: self.id,
            size: self.offset,
            entries: self.entries,
            first_key: self.first_key.unwrap_or_default(),
            prefixes: Some(self.prefixes),
            legacy_spans: None,
            overlap: false,
            last_key: self.prev_key,
            min_ts: if self.min_ts == u64::MAX {
                0
            } else {
                self.min_ts
            },
            max_ts: self.max_ts,
            commit_ts: None,
            deletes: self.deletes,
            dv: None,
            dead: 0,
            dict: dict.is_some(),
            cols: self.wrote_cols,
            clean: self.v2.then(|| Arc::new(std::mem::take(&mut self.clean))),
        })
    }

    /// The bloom filter of a file with copied blocks: the adopted file's with the bits of the
    /// keys added set too (a superset of the keys: no key it holds is turned away), while
    /// that is about what a filter made for its keys would be (no more than twice the bits,
    /// at most 60% of them set: 10 bits a key with 7 set each sets about half); else made
    /// for its keys, the copied blocks' read again for theirs.
    fn copied_bloom(&mut self) -> Result<Vec<u8>> {
        // (Keys of the adopted file are in its filter already; another file's are not.)
        if self.known_in != self.adopted.as_ref().map(|f| f.meta.id) {
            self.hashes.append(&mut self.known);
        }
        let keys = self.copied_keys as usize + self.hashes.len() + self.known.len();
        let mut b = std::mem::take(&mut self.carried);
        if !b.is_empty() {
            let m = FastMod::new(b.len() as u64 * 8);
            for h in &self.hashes {
                bloom_set(&mut b, m, *h);
            }
            let bits = b.len() * 8;
            let set: usize = b.iter().map(|x| x.count_ones() as usize).sum();
            if keys * BLOOM_BITS_PER_KEY * 2 >= bits && set * 10 <= bits * 6 {
                return Ok(b);
            }
        }
        self.hashes.append(&mut self.known);
        let f = self.adopted.clone().ok_or_else(|| internal("copied blocks without their file"))?;
        let mut pos = BlockPos::default();
        for &i in &self.copied {
            let blk = f.raw_block(i as usize)?;
            let mut last = None;
            blk.at(0, &mut pos);
            while pos.index() < blk.len() {
                let h = hash64_2(user_key(pos.key()));
                if last != Some(h) {
                    self.hashes.push(h);
                    last = Some(h);
                }
                blk.step(&mut pos);
            }
        }
        let nbits = (self.hashes.len() * BLOOM_BITS_PER_KEY).max(64);
        let mut bloom = vec![0u8; nbits.div_ceil(8)];
        let m = FastMod::new(bloom.len() as u64 * 8);
        for h in &self.hashes {
            bloom_set(&mut bloom, m, *h);
        }
        Ok(bloom)
    }

    pub fn abandon(mut self) {
        // (The file goes here, before the buffer's last bytes are dropped with the writer.)
        self.tmp = Unfinished(None);
    }
}

mod legacy;

pub struct SstReader {
    legacy: Box<[legacy::Source]>,
    pub meta: SstMeta,
    file: File,
    path: PathBuf,
    /// Its blocks are format 2's (`Block::load`), else format 1's (`Block::decode`).
    v2: bool,
    index: BlockIndex,
    bloom: Vec<u8>,
    /// Remainders by the bloom filter's bit count.
    bloom_mod: FastMod,
    cache: Arc<BlockCache>,
    cache_id: u64,
    obsolete: AtomicBool,
    /// Its dead entries (`SstMeta::dv`), left out of every block read.
    dead: Option<Arc<DeadSet>>,
    /// A run of format 2 read by its transaction (`retagged`): the run's tag put in front of
    /// every value, as format 1's runs store it.
    retag: Option<Box<[u8]>>,
    /// A newer reader of the file has another dead-entry set: this one's file goes when it
    /// does (the sst file stays).
    dead_obsolete: AtomicBool,
    /// The dictionary its codec 3 blocks were compressed with (format 4), and where it is
    /// in the file (with its crc32).
    ddict: Option<zstd::dict::DecoderDictionary<'static>>,
    dict_at: Option<(u64, u64)>,
    /// Where its block index is in the file.
    index_at: (u64, u64),
    /// The relations of its keys (`rels`), made when first asked for.
    rels: std::sync::OnceLock<super::rels::Rels>,
}

/// Derived index entries a block run took (`Block::run_rows_to`).
#[cfg(test)]
pub(super) static DERIVED_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Rows `Block::run_count` counted, and of them the ones at a restart whose key is as long as
/// the row's before (told apart by the bytes that row stored itself).
#[cfg(test)]
pub(super) static COUNT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(super) static COUNT_RESTART: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Restart entries `Block::run_count` left to the merge for being equal to the row before
/// where that row stored its own bytes.
#[cfg(test)]
pub(super) static COUNT_SAME_TAIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Older versions `Block::run_count` passed whose version is partly the entry before's (a
/// suffix under 8 bytes).
#[cfg(test)]
pub(super) static COUNT_CARRIED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The longest key `Block::run_rows` makes in a buffer of its own (a table's row keys are 12 to
/// 24 bytes; an index entry's often more: those go the general way).
pub(super) const KEY: usize = 32;

/// Entries between restarts in a cached block: every `RESTART`th entry stores its whole key
/// (shared = 0), so a seek searches the restarts and decodes at most `RESTART - 1` entries.
/// (Format 2 records its interval in each block, `Block::rlog`: this is what it writes.)
const RLOG: u8 = 4;
const RESTART: usize = 1 << RLOG;

/// A block as the cache holds it: its entries in a compact form of the file's (values are
/// slices of them), a whole key every `RESTART` entries, and where those entries start.
/// Keys are rebuilt as a cursor (`BlockPos`) moves, never stored whole: a copy of every key
/// and an offset table per entry made the cache hold about 60% more than the entries' bytes
/// (TPC-H SF1: 3.2 GB for 2.0 GB of entries), so a 2 GB cache held two thirds of it.
///
/// The compact form (`Block::decode`) leaves out what an entry repeats: the 8-byte version
/// at a key's end when it is the block's (`ts`; a bulk load or a compaction's output has
/// one version in nearly every block), and an index entry's value when it is the row's
/// storage key the index key already ends with (`derived`: the table's prefix, then the
/// key's last bytes before the version). TPC-H SF1's entries take 1.4 GB so, against 2.1 GB
/// in the files' form. An entry is `shared | unshared << 2 | flags | value field | key
/// suffix`, the entries' values after all of them (in entry order): a seek walks the keys
/// alone, a few cache lines, not the rows between them. Flag `F_TS` puts the block's
/// version after the suffix, `F_DERIVED` makes the value field the length of the key's tail
/// the value ends with.
pub struct Block {
    /// The entries, their values, then (from `rs`) the restart words and the restarts' value
    /// offsets, then (from `lk`) the block's last key: one allocation a block. (Each in an
    /// allocation of its own took about 150 bytes a block more, which the cache didn't count:
    /// with blocks half the size, TPC-H at 2 GB peaked 25 MB higher.)
    ///
    /// The restart words: every `RESTART`th entry's key as a number in the high 32 bits (as
    /// `BlockIndex::words`, of 4 bytes: those after the `common` bytes all restarts' keys
    /// start with), its offset in the low ones (u64 little-endian, `restart`). A seek
    /// searches the numbers, not the entries: a point read's block is seldom in the CPU's
    /// cache, and every restart it compared was a miss (three quarters of `seek`). The value
    /// offsets: where each restart's entry's value is (u32, `rval`; each value follows the
    /// one before's).
    data: Bytes,
    rs: u32,
    nr: u32,
    lk: u32,
    common: u32,
    len: usize,
    /// The version (a key's last 8 bytes) entries flagged `F_TS` end with.
    ts: [u8; 8],
    /// Whether some entry's value is derived (`expand` then copies the values).
    derived: bool,
    /// Entries between restarts: 1 << `rlog` (`RLOG` but in a format 2 block that says
    /// otherwise).
    rlog: u8,
    /// Whether `data` is a piece of the block cache's arena (`cache::Buf`), not the heap's.
    pooled: bool,
    /// The bytes `data`'s allocations hold (`held_by`).
    held: u32,
    /// A column block's section (format 5, `colblock`; None: format 2's values). Its entries'
    /// value offsets start at `data`'s end (`ColBlk::base`), past every slice of `data`: each
    /// reader of a value by offset finds it missing there, where a check it makes anyway
    /// fails, and only then asks for the row (`col_row`, `col_rows`). Format 2's blocks pay
    /// nothing for it.
    cols: Option<Box<ColBlk>>,
}

/// A column block's parsed section, where its value offsets start (`data`'s length), and its
/// rows' bytes once a reader wanted them all (a compaction's merge: `Block::col_rows`).
pub struct ColBlk {
    pub dir: super::colblock::ColDir,
    base: u32,
    rows: std::sync::OnceLock<Bytes>,
}

// (A block's size is what the cache counts it at (`mem_bytes`): the column section's pointer
// took the room `common` gave up.)
const _: () = assert!(std::mem::size_of::<Block>() == 80);

const F_TS: usize = 1;
const F_DERIVED: usize = 2;

/// A position in a block: entry `i`, its whole key and value, and where the next one starts.
#[derive(Default)]
pub struct BlockPos {
    i: usize,
    next: u32,
    /// Where the value of the entry after `i` starts (if it has one stored).
    vnext: u32,
    /// `shared` of entry `i`.
    shared: u32,
    key: Vec<u8>,
    val_off: u32,
    /// `TOMBSTONE`: a deletion; `DERIVED`: the value is `dval`.
    val_len: u32,
    /// A derived value, made from the key.
    dval: Vec<u8>,
}

const TOMBSTONE: u32 = u32::MAX;
const DERIVED: u32 = u32::MAX - 1;

impl Clone for BlockPos {
    fn clone(&self) -> BlockPos {
        let mut p = BlockPos::default();
        p.clone_from(self);
        p
    }

    /// (Into this one's key buffers: a point reader keeps the position its block was found
    /// at, read after read, without an allocation each.)
    fn clone_from(&mut self, o: &BlockPos) {
        let BlockPos { i, next, vnext, shared, key, val_off, val_len, dval } = self;
        (*i, *next, *vnext, *shared, *val_off, *val_len) = (o.i, o.next, o.vnext, o.shared, o.val_off, o.val_len);
        key.clone_from(&o.key);
        dval.clone_from(&o.dval);
    }
}

impl BlockPos {
    /// Room for `n` bytes in the key buffer (a point read's keys: made once, not grown entry
    /// by entry).
    pub fn reserve_key(&mut self, n: usize) {
        self.key.reserve(n);
    }

    pub fn index(&self) -> usize {
        self.i
    }

    /// At no entry: a `seek_on` from it seeks (a read found its row in a key column instead).
    pub fn unset(&mut self) {
        self.i = usize::MAX;
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// The length of the key's prefix stored as the entry before's: what it shares with that
    /// key's user key, at most (0 at a restart, every `RESTART` entries).
    pub fn shared(&self) -> usize {
        self.shared as usize
    }
}

/// `v` extended by `s`: a few bytes (a key's tail after the one before) copied in place, not
/// by a call.
#[inline]
pub fn extend_short(v: &mut Vec<u8>, s: &[u8]) {
    if s.len() > 4 {
        return v.extend_from_slice(s);
    }
    v.reserve(s.len());
    for &x in s {
        v.push(x);
    }
}

/// The header of the entry at `pos`: (shared, unshared, value field), `pos` past it.
#[inline]
fn entry_head(b: &[u8], pos: &mut usize) -> Result<(usize, usize, usize)> {
    let shared = get_varint(b, pos)? as usize;
    let unshared = get_varint(b, pos)? as usize;
    let vl = get_varint(b, pos)? as usize;
    Ok((shared, unshared, vl))
}

/// `entry_head` of an entry `Block::decode` wrote, inline: a seek reads up to `RESTART`
/// of them (the call was a tenth of TPC-H q20).
///
/// Two-byte numbers (a row's value length) are read inline too, and longer ones by a call that
/// returns where they end: a call given `pos` itself kept the caller's place in memory, stored
/// at every byte of the entries a seek reads.
#[inline(always)]
fn head(b: &[u8], pos: &mut usize) -> (usize, usize, usize) {
    #[inline(always)]
    fn v(b: &[u8], pos: &mut usize) -> usize {
        let x = b[*pos];
        if x < 0x80 {
            *pos += 1;
            return x as usize;
        }
        let y = b[*pos + 1];
        if y < 0x80 {
            *pos += 2;
            return (x & 0x7f) as usize | (y as usize) << 7;
        }
        let (v, n) = varint_at(b, *pos);
        *pos += n;
        v
    }
    let shared = v(b, pos);
    let unshared = v(b, pos);
    (shared, unshared, v(b, pos))
}

/// `head` for a seek's walk (`Block::seek_from`): an entry whose shared and unshared counts
/// take a byte each and whose value field one or two (a row's: its length) read from one
/// 4-byte word, its bytes tested together; any other as `head` reads it. (A point read's
/// seek walks up to 15 entries before the one it wants: `head`'s bytes read and tested one
/// at a time were about half of the walk, TPC-H q20's row fetches.)
#[inline(always)]
fn head_word(b: &[u8], pos: &mut usize) -> (usize, usize, usize) {
    let p = *pos;
    if let Some(w) = b.get(p..p + 4) {
        let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        if w & 0x8080 == 0 {
            let (shared, us, x) = ((w & 0xff) as usize, (w >> 8 & 0xff) as usize, w >> 16 & 0xff);
            if x < 0x80 {
                *pos = p + 3;
                return (shared, us, x as usize);
            }
            let y = w >> 24;
            if y < 0x80 {
                *pos = p + 4;
                return (shared, us, (x & 0x7f) as usize | (y as usize) << 7);
            }
        }
    }
    head(b, pos)
}

/// The number of a checked block's varint at `at` and its length in bytes (`head`'s numbers
/// of three bytes or more).
#[cold]
#[inline(never)]
fn varint_at(b: &[u8], at: usize) -> (usize, usize) {
    let mut p = at;
    let v = get_varint_long(b, &mut p).expect("a checked block");
    (v as usize, p - at)
}

/// `a ++ b` compared with `key`.
fn cmp_split(a: &[u8], b: &[u8], key: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let n = a.len().min(key.len());
    match a[..n].cmp(&key[..n]) {
        Equal if key.len() > a.len() => b.cmp(&key[a.len()..]),
        Equal if b.is_empty() && key.len() == a.len() => Equal,
        Equal => Greater,
        o => o,
    }
}

/// The length of the user key's tail a value made of `key`'s first 4 bytes, 4 zero bytes and
/// that tail is (a secondary index entry's row key), if `v` is one.
fn derived_tail(key: &[u8], v: &[u8]) -> Option<usize> {
    let ulen = key.len().checked_sub(8)?;
    let n = v.len().checked_sub(8)?;
    (ulen >= 4 && n <= ulen && v[..4] == key[..4] && v[4..8] == [0; 4] && v[8..] == key[ulen - n..ulen])
        .then_some(n)
}

impl Block {
    /// Its restarts.
    #[inline(always)]
    fn nres(&self) -> usize {
        self.nr as usize
    }

    /// Restart `r`'s word (`data`).
    #[inline(always)]
    fn restart(&self, r: usize) -> u64 {
        let i = self.rs as usize + 8 * r;
        u64::from_le_bytes(self.data[i..i + 8].try_into().unwrap())
    }

    /// Where restart `r`'s entry's value is (`data`).
    #[inline(always)]
    fn rval(&self, r: usize) -> u32 {
        let i = self.rs as usize + 8 * self.nr as usize + 4 * r;
        u32::from_le_bytes(self.data[i..i + 4].try_into().unwrap())
    }

    /// The restart words and value offsets of entries and values `data`, then `last_key`:
    /// a block's `data` (`rs`, `lk` where they start).
    fn assemble(mut data: Vec<u8>, restarts: &[u64], rvals: &[u32], last_key: &[u8]) -> (Bytes, u32, u32) {
        let rs = data.len();
        data.reserve_exact(restarts.len() * 12 + last_key.len());
        for r in restarts {
            data.extend_from_slice(&r.to_le_bytes());
        }
        for v in rvals {
            data.extend_from_slice(&v.to_le_bytes());
        }
        let lk = data.len();
        data.extend_from_slice(last_key);
        (Bytes::from(data), rs as u32, lk as u32)
    }

    #[cfg(test)]
    fn restarts_vec(&self) -> Vec<u64> {
        (0..self.nres()).map(|r| self.restart(r)).collect()
    }

    #[cfg(test)]
    fn rvals_vec(&self) -> Vec<u32> {
        (0..self.nres()).map(|r| self.rval(r)).collect()
    }

    /// The entries' and values' bytes (`data` before the restart words).
    #[cfg(test)]
    fn body(&self) -> &[u8] {
        &self.data[..self.rs as usize]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn last_key(&self) -> Option<&[u8]> {
        (self.len > 0).then_some(&self.data[self.lk as usize..])
    }

    /// Decode the entry at `pos.next` into `pos` (entry `pos.i`).
    #[inline]
    fn read(&self, pos: &mut BlockPos) {
        let b = &self.data[..];
        let mut p = pos.next as usize;
        let (shared, us, vf) = head(b, &mut p);
        let unshared = us >> 2;
        pos.shared = shared as u32;
        pos.key.truncate(shared);
        extend_short(&mut pos.key, &b[p..p + unshared]);
        p += unshared;
        if us & F_TS != 0 {
            pos.key.extend_from_slice(&self.ts);
        }
        if us & F_DERIVED != 0 {
            let ulen = pos.key.len() - 8;
            pos.dval.clear();
            pos.dval.extend_from_slice(&pos.key[..4]);
            pos.dval.extend_from_slice(&[0; 4]);
            pos.dval.extend_from_slice(&pos.key[ulen - vf..ulen]);
            pos.val_len = DERIVED;
        } else if vf == 0 {
            pos.val_len = TOMBSTONE;
        } else {
            pos.val_off = pos.vnext;
            pos.val_len = (vf - 1) as u32;
            pos.vnext += pos.val_len;
        }
        pos.next = p as u32;
    }

    /// `pos` at entry `i` (`len`: past the end).
    pub fn at(&self, i: usize, pos: &mut BlockPos) {
        if i >= self.len {
            pos.i = self.len;
            return;
        }
        let r = i >> self.rlog;
        pos.next = self.restart(r) as u32;
        pos.vnext = self.rval(r);
        pos.key.clear();
        pos.i = r << self.rlog;
        self.read(pos);
        while pos.i < i {
            pos.i += 1;
            self.read(pos);
        }
    }

    /// `at`, for a scan passing a column block's rows over by their keys (`Scan::pass_keys`: a
    /// function of its own, so `at` keeps its one caller and its place in it).
    #[inline(never)]
    pub fn at_col(&self, i: usize, pos: &mut BlockPos) {
        if i >= self.len {
            pos.i = self.len;
            return;
        }
        let r = i >> self.rlog;
        pos.next = self.restart(r) as u32;
        pos.vnext = self.rval(r);
        pos.key.clear();
        pos.i = r << self.rlog;
        self.read(pos);
        while pos.i < i {
            pos.i += 1;
            self.read(pos);
        }
    }

    /// `pos` on to the next entry.
    pub fn step(&self, pos: &mut BlockPos) {
        pos.i += 1;
        if pos.i < self.len {
            self.read(pos);
        }
    }

    /// `step` for a reader of keys alone (a compaction marking entries dead, `Store::
    /// mark_runs`): the entry's key and whether it has a value (`has_value`), the value an
    /// index entry's key derives not made for each (`value` of such a `pos` isn't asked).
    pub fn step_key(&self, pos: &mut BlockPos) {
        pos.i += 1;
        if pos.i < self.len {
            let b = &self.data[..];
            let mut p = pos.next as usize;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            pos.shared = shared as u32;
            pos.key.truncate(shared);
            extend_short(&mut pos.key, &b[p..p + unshared]);
            p += unshared;
            if us & F_TS != 0 {
                pos.key.extend_from_slice(&self.ts);
            }
            if us & F_DERIVED != 0 {
                pos.val_len = DERIVED;
            } else if vf == 0 {
                pos.val_len = TOMBSTONE;
            } else {
                pos.val_off = pos.vnext;
                pos.val_len = (vf - 1) as u32;
                pos.vnext += pos.val_len;
            }
            pos.next = p as u32;
        }
    }

    /// The whole key of restart `r` compared with `key` (inlined, as `first_restart`).
    #[inline(always)]
    fn restart_cmp(&self, r: usize, key: &[u8]) -> std::cmp::Ordering {
        let mut p = self.restart(r) as u32 as usize;
        let (_, us, _) = head(&self.data, &mut p);
        let stored = &self.data[p..p + (us >> 2)];
        cmp_split(stored, if us & F_TS != 0 { &self.ts } else { &[] }, key)
    }

    /// The first restart whose key is >= `key` (`restarts.len()`: none). (Inlined: `seek`, a
    /// point read's, keeps it in its body now that the multi-get calls it too.)
    #[inline(always)]
    fn first_restart(&self, key: &[u8]) -> usize {
        let n = self.nres();
        if n == 0 {
            return 0;
        }
        let c = self.common as usize;
        let m = c.min(key.len());
        // (Restart 0 stores its key's first `common` bytes whole.)
        let mut p = self.restart(0) as u32 as usize;
        head(&self.data, &mut p);
        match key[..m].cmp(&self.data[p..p + m]) {
            std::cmp::Ordering::Less => return 0,
            std::cmp::Ordering::Greater => return n,
            std::cmp::Ordering::Equal if key.len() < c => return 0,
            std::cmp::Ordering::Equal => {}
        }
        let w = (word(&key[c..]) >> 32) as u32;
        let word_of = |r: u64| (r >> 32) as u32;
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if word_of(self.restart(mid)) < w {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        while lo < n && word_of(self.restart(lo)) == w && self.restart_cmp(lo, key).is_lt() {
            lo += 1;
        }
        lo
    }

    /// Ask for the cache lines a `seek` here reads first, its restarts' numbers and restart
    /// 0's key, ahead of it (a hint: `PointReader::get_sorted`).
    pub fn prefetch_restarts(&self) {
        prefetch(&self.data[self.rs as usize..self.rs as usize + 8 * self.nres()], 2);
        if self.nres() > 0 {
            prefetch(self.data.get(self.restart(0) as u32 as usize..).unwrap_or_default(), 1);
        }
    }

    /// The restart a `seek` of `key` decodes from: the one before the first whose key is >=
    /// `key` (`seek_from`). (Inlined: `seek`, every point read's, stays the one function it
    /// was: with these, or `first_restart`, as calls a point select took 0.4-0.9% more
    /// instructions.)
    #[inline(always)]
    pub fn restart_for(&self, key: &[u8]) -> usize {
        self.first_restart(key).saturating_sub(1)
    }

    /// Ask for restart `r`'s entries and the first of their values, which a `seek_from` it
    /// decodes (a hint).
    pub fn prefetch_restart(&self, r: usize) {
        if r < self.nres() {
            prefetch(self.data.get(self.restart(r) as u32 as usize..).unwrap_or_default(), 2);
            prefetch(self.data.get(self.rval(r) as usize..).unwrap_or_default(), 2);
        }
    }

    /// First entry at or after a probe's prefix. In a block of index entries
    /// that derive their row keys, try the short walk before the general one.
    pub(super) fn seek_prefix(&self, key: &[u8], pos: &mut BlockPos) {
        if key.len() != 17 || !self.derived || self.is_empty() {
            return self.seek(key, pos);
        }
        let r = self.restart_for(key);
        if !self.try_index_prefix(r, key, pos) {
            self.seek_from(r, key, pos);
        }
    }

    /// The common index entry has a 17-byte prefix (index and integer)
    /// and a 9-byte row id, also its value's tail. When only the last byte
    /// of the prefix changes, compare that byte alone. Every skipped entry
    /// must derive its value, so the restart's value offset stays current.
    fn try_index_prefix(&self, r: usize, key: &[u8], pos: &mut BlockPos) -> bool {
        const FLAGS: u8 = (F_TS | F_DERIVED) as u8;
        let b = &self.data[..];
        let mut p = self.restart(r) as u32 as usize;
        if b[p..p + 3] != [0, 26 << 2 | FLAGS, 9] || b[p + 3..p + 19] != key[..16] {
            return false;
        }
        p += 19;
        let start = r << self.rlog;
        let end = ((r + 1) << self.rlog).min(self.len);
        for i in start..end {
            if i != start {
                if b[p..p + 3] != [16, 10 << 2 | FLAGS, 9] {
                    return false;
                }
                p += 3;
            }
            if b[p] >= key[16] {
                let tail = &b[p..p + 10];
                pos.key.clear();
                pos.key.extend_from_slice(&key[..16]);
                pos.key.extend_from_slice(tail);
                pos.key.extend_from_slice(&self.ts);
                pos.dval.clear();
                pos.dval.extend_from_slice(&key[..4]);
                pos.dval.extend_from_slice(&[0; 4]);
                pos.dval.extend_from_slice(&tail[1..]);
                (pos.i, pos.shared) = (i, if i == start { 0 } else { 16 });
                (pos.next, pos.vnext, pos.val_len) = ((p + 10) as u32, self.rval(r), DERIVED);
                return true;
            }
            p += 10;
        }
        // The next restart is at or above the prefix, or the block ends.
        self.at(end, pos);
        true
    }

    /// Starting entry for a batched seek. A restart is exact (the usual search from
    /// `restart_for`). Between restarts, try the position a run of consecutive integer
    /// keys would give the row, counting back from the block's last key. The guess costs
    /// no space in the block and is checked by `try_row_at` before it is used.
    #[inline]
    pub(super) fn plan_seek(&self, key: &[u8]) -> usize {
        let guess = || {
            let last = super::keys::rowid_of(user_key(self.last_key()?))?;
            let id = super::keys::rowid_of(user_key(key))?;
            let back = usize::try_from(last.checked_sub(id)?).ok()?;
            let i = (self.len - 1).checked_sub(back)?;
            (!i.is_multiple_of(1 << self.rlog)).then_some(i)
        };
        let i = guess().unwrap_or_else(|| self.restart_for(key) << self.rlog);
        self.prefetch_restart(i >> self.rlog);
        i
    }

    /// `seek` with the starting entry from `plan_seek`. True if the
    /// prediction already verified the visible user key at `pos`.
    #[inline]
    pub(super) fn seek_planned(&self, i: usize, key: &[u8], pos: &mut BlockPos) -> bool {
        let mut r = i >> self.rlog;
        if i != r << self.rlog {
            if self.try_row_at(i, key, pos) {
                return true;
            }
            r = self.restart_for(key);
        }
        self.seek_from(r, key, pos);
        false
    }

    /// Check a predicted row strictly inside a restart interval. From the restart up
    /// to and including this row, require one 16-byte prefix, one version visible to
    /// the snapshot and only the last user-key byte changing. Thus the previous entry
    /// is strictly below the sought user key on a hit. At a restart itself an earlier
    /// visible version could end the previous interval, so those use the normal seek.
    fn try_row_at(&self, i: usize, key: &[u8], pos: &mut BlockPos) -> bool {
        let r = i >> self.rlog;
        debug_assert!(i > r << self.rlog && i < self.len && key.len() == 25);
        if self.version() > key_ts(key) {
            return false;
        }
        let b = &self.data[..];
        let mut p = self.restart(r) as u32 as usize;
        let (shared, us, vf) = head_word(b, &mut p);
        if shared != 0 || us != (17 << 2 | F_TS) || b[p..p + 16] != key[..16] {
            return false;
        }
        p += 17;
        let mut end = self.rval(r) + vf.saturating_sub(1) as u32;
        let mut len = 0;
        for _ in r << self.rlog..i {
            let [shared, us, lo, hi] = *b[p..].first_chunk::<4>().unwrap();
            if shared != 16 || us != (1 << 2 | F_TS as u8) {
                return false;
            }
            // The value field takes one or two bytes. In the first case hi is
            // the key suffix, so it contributes nothing to the length.
            let extra = (lo >> 7) as u32;
            let vf = (lo & 127) as u32 | ((hi as u32 * extra) << 7);
            if vf == 0 || vf >= 1 << 14 {
                return false;
            }
            p += 4 + extra as usize;
            len = vf - 1;
            end += len;
        }
        if b[p - 1] != key[16] {
            return false;
        }
        pos.key.clear();
        pos.key.extend_from_slice(&key[..17]);
        pos.key.extend_from_slice(&self.ts);
        (pos.i, pos.shared, pos.next, pos.vnext) = (i, 16, p as u32, end);
        (pos.val_off, pos.val_len) = (end - len, len);
        true
    }

    /// Blocks contain no prefix pairs. A raw lower bound for a user
    /// key can still stop on a shorter key's timestamp.
    pub(super) fn seek_user(&self, key: &[u8], pos: &mut BlockPos) {
        self.seek(key, pos);
        while pos.index() < self.len() && user_key(pos.key()) < key {
            self.step(pos);
        }
    }

    pub(super) fn seek_version(&self, key: &[u8], pos: &mut BlockPos) {
        self.seek_user(user_key(key), pos);
        if pos.index() < self.len() && user_key(pos.key()) == user_key(key) && pos.key() < key {
            self.seek_on(key, pos);
        }
    }

    /// `pos` at the first entry whose key is >= `key` (`len`: none).
    pub fn seek(&self, key: &[u8], pos: &mut BlockPos) {
        self.seek_from(self.restart_for(key), key, pos)
    }

    /// `seek` of `key` from restart `r`, `restart_for(key)`.
    ///
    /// The entries from the restart's on, none of their keys made until the one found: each
    /// entry's key is the one before's first `shared` bytes and its stored tail, so with `m` the
    /// bytes the key before shares with `key` (and that key below `key`), an entry sharing more
    /// than `m` bytes with it is below `key` too, sharing `m`; one sharing at most `m` starts as
    /// `key` does, and its tail alone is compared with the rest of `key`. (A key made and
    /// compared for each entry, by calls to memcpy and memcmp, was most of a multi-get's seeks.)
    #[inline(always)]
    pub fn seek_from(&self, r: usize, key: &[u8], pos: &mut BlockPos) {
        if r >= self.nres() {
            pos.i = self.len;
            return;
        }
        use std::cmp::Ordering::*;
        let b = &self.data[..];
        let end = ((r + 1) << self.rlog).min(self.len);
        let (mut p, mut v) = (self.restart(r) as u32 as usize, self.rval(r));
        let mut m = 0;
        for i in r << self.rlog..end {
            let at = (p, v);
            let (shared, us, vf) = head_word(b, &mut p);
            let unshared = us >> 2;
            // (Most entries of a block of rows: keys alike but for their row id's last byte. An
            // entry sharing `m` bytes whose next byte is below `key`'s is below `key`, sharing
            // `m` with it: that one byte compared, not its tail and version.)
            let below = shared == m && unshared > 0 && key.get(m).is_some_and(|&k| b[p] < k);
            if shared <= m && !below {
                // (Its first `shared` bytes are `key`'s: its tail, then the block's version,
                // against the rest.)
                let tail = &b[p..p + unshared];
                let rest = &key[shared.min(key.len())..];
                let n = common_prefix(tail, rest);
                let o = if n < tail.len() {
                    match rest.get(n) {
                        Some(&k) => tail[n].cmp(&k),
                        None => Greater,
                    }
                } else if us & F_TS != 0 {
                    let rest = &rest[n..];
                    let t = common_prefix(&self.ts, rest);
                    m = shared + n + t;
                    match (self.ts.get(t), rest.get(t)) {
                        (Some(x), Some(k)) => x.cmp(k),
                        (Some(_), None) => Greater,
                        (None, Some(_)) => Less,
                        (None, None) => Equal,
                    }
                } else if n < rest.len() {
                    Less
                } else {
                    Equal
                };
                if o != Less {
                    // (Made from `key`'s first `shared` bytes, as `read` makes it from the key
                    // before's.)
                    pos.key.clear();
                    pos.key.extend_from_slice(&key[..shared]);
                    (pos.next, pos.vnext) = (at.0 as u32, at.1);
                    pos.i = i;
                    self.read(pos);
                    return;
                }
                if n < tail.len() || us & F_TS == 0 {
                    m = shared + n;
                }
            }
            p += unshared;
            if us & F_DERIVED == 0 && vf > 0 {
                v += (vf - 1) as u32;
            }
        }
        // (The next restart's entry: its key is >= `key`, or the block ends.)
        (pos.next, pos.vnext) = (p as u32, v);
        pos.i = end - 1;
        self.step(pos);
    }

    /// `seek` from `pos`, an entry of this block: ascending lookups find the next key where
    /// they are or a few entries on (a nested loop's inner rows, an index's fetches), without
    /// a search. `pos` is at the first entry >= `key` when its key is >= `key` and the entry
    /// before is below it: it shares less with this one than `key` does (`shared` is what
    /// they share where it stops before the version; not at a restart, which shares nothing).
    pub fn seek_on(&self, key: &[u8], pos: &mut BlockPos) {
        if pos.i < self.len {
            let k = pos.key.as_slice();
            if k >= key {
                let shared = pos.shared as usize;
                let below = pos.i == 0
                    || (!pos.i.is_multiple_of(1 << self.rlog)
                        && shared + 8 < k.len()
                        && key.len() > shared
                        && key[..shared + 1] == k[..shared + 1]);
                if below {
                    return;
                }
            } else {
                for _ in 0..4 {
                    self.step(pos);
                    if pos.i >= self.len || pos.key.as_slice() >= key {
                        return;
                    }
                }
            }
        }
        self.seek(key, pos)
    }

    /// The value at `pos` (None: a tombstone).
    pub fn value(&self, pos: &BlockPos) -> Option<Bytes> {
        match pos.val_len {
            TOMBSTONE => None,
            DERIVED => Some(Bytes::copy_from_slice(&pos.dval)),
            n => {
                let (a, b) = (pos.val_off as usize, (pos.val_off + n) as usize);
                Some(match b <= self.data.len() {
                    true => self.data.slice(a..b),
                    false => self.col_row(pos),
                })
            }
        }
    }

    /// Where the value at `pos` is in the block's bytes, asked for (`prefetch`): None for a
    /// deletion or a value made from the key (`value` makes those), or a column block's row.
    pub fn value_span(&self, pos: &BlockPos) -> Option<(u32, u32)> {
        match pos.val_len {
            TOMBSTONE | DERIVED => None,
            n => {
                prefetch(self.data.get(pos.val_off as usize..(pos.val_off + n) as usize)?, 2);
                Some((pos.val_off, n))
            }
        }
    }

    /// A column block's section (format 5).
    #[inline]
    pub fn col_dir(&self) -> Option<&super::colblock::ColDir> {
        self.cols.as_deref().map(|c| &c.dir)
    }

    /// Whether it is a column block (format 5).
    #[inline]
    pub fn is_cols(&self) -> bool {
        self.cols.is_some()
    }

    /// A column block's rows from entry `from` on whose user keys `want` holds, ascending
    /// onto `out` (`ColDir::wanted_rows`), where every row from there on is one a scan at
    /// `ts` hands out with no other source looked at but for its key: one version a key, none
    /// newer than `ts` (a column block holds no deletion and no out-of-line value). False,
    /// nothing done: not such a block, keys of another form, or more than `room` wanted.
    pub fn wanted_rows(&self, from: usize, ts: u64, want: &mut super::batch::Want, room: usize, out: &mut Vec<u32>) -> bool {
        let Some(c) = self.cols.as_deref() else { return false };
        let Some(f) = c.dir.key_facts(&self.data) else { return false };
        if !f.distinct || f.newest > ts || c.dir.n as usize != self.len {
            return false;
        }
        let (prefix, ulen) = want.keys.form();
        c.dir.wanted_rows(&self.data, from, prefix, ulen, want.keys.words(), &mut want.at, room, out)
    }

    /// Whether it is a column block with its keys as a column (`key_seek`).
    #[inline]
    pub fn has_keys(&self) -> bool {
        self.cols.as_ref().is_some_and(|c| c.dir.has_keys())
    }

    /// A column block's first row whose key is at or after `sk`, found in its key column:
    /// (row, whether its user key is `sk`'s, its commit ts). None: no key column, a key not of
    /// its form, or past the last row (seek the entries).
    #[inline]
    pub fn key_seek(&self, sk: &[u8]) -> Option<(u32, bool, u64)> {
        self.cols.as_ref()?.dir.key_seek(&self.data, sk)
    }

    /// `key_seek` of a key not before row `from`'s (`ColDir::key_seek_from`).
    #[inline]
    pub fn key_seek_from(&self, sk: &[u8], from: usize) -> Option<(u32, bool, u64)> {
        self.cols.as_ref()?.dir.key_seek_from(&self.data, sk, from)
    }

    /// The block's buffer (a column block's section is in it).
    pub fn data(&self) -> &Bytes {
        &self.data
    }

    /// Whether the entry at `pos` has a value (not a deletion).
    #[inline]
    pub fn has_value(&self, pos: &BlockPos) -> bool {
        pos.val_len != TOMBSTONE
    }

    /// The row at `pos` of a column block, made alone from its columns (or a slice of its rows
    /// when they're made).
    #[cold]
    #[inline(never)]
    fn col_row(&self, pos: &BlockPos) -> Bytes {
        let c = self.cols.as_ref().expect("a column block's value");
        let off = (pos.val_off - c.base) as usize;
        match c.rows.get() {
            Some(rows) => rows.slice(off..off + pos.val_len as usize),
            None => {
                let mut v = Vec::with_capacity(pos.val_len as usize);
                c.dir.row(&self.data, pos.i, &mut v);
                Bytes::from(v)
            }
        }
    }

    /// A column block's rows' bytes, made from its columns once (kept while the block lives:
    /// a compaction's or a one-pass reader's block), and where its value offsets start.
    #[cold]
    #[inline(never)]
    pub fn col_rows(&self) -> (&Bytes, usize) {
        let c = self.cols.as_ref().expect("a column block's values");
        (c.rows.get_or_init(|| Bytes::from(c.dir.rows(&self.data))), c.base as usize)
    }

    /// The value at `off` (`len` bytes) of a column block, borrowed from its rows made.
    #[cold]
    #[inline(never)]
    fn col_value_ref(&self, off: u32, len: u32) -> &[u8] {
        let (rows, base) = self.col_rows();
        &rows[off as usize - base..(off + len) as usize - base]
    }

    /// The value `value_span` gave, borrowed.
    pub fn span_ref(&self, (off, n): (u32, u32)) -> &[u8] {
        &self.data[off as usize..(off + n) as usize]
    }

    /// The value `value_span` gave.
    pub fn span(&self, (off, n): (u32, u32)) -> Bytes {
        self.data.slice(off as usize..(off + n) as usize)
    }

    /// `value` of a block that isn't a column block (a scan without them: `Merge::cols`),
    /// as before format 5.
    #[inline]
    pub fn value_plain(&self, pos: &BlockPos) -> Option<Bytes> {
        debug_assert!(!self.is_cols());
        match pos.val_len {
            TOMBSTONE => None,
            DERIVED => Some(Bytes::copy_from_slice(&pos.dval)),
            n => Some(self.data.slice(pos.val_off as usize..(pos.val_off + n) as usize)),
        }
    }

    /// `value_ref` of a block that isn't a column block (`value_plain`).
    #[inline]
    pub fn value_ref_plain<'a>(&'a self, pos: &'a BlockPos) -> Option<&'a [u8]> {
        debug_assert!(!self.is_cols());
        match pos.val_len {
            TOMBSTONE => None,
            DERIVED => Some(&pos.dval),
            n => Some(&self.data[pos.val_off as usize..(pos.val_off + n) as usize]),
        }
    }

    /// The value at `pos`, borrowed. (A column block's from its rows made, `col_rows`: a
    /// reader of a few rows asks for `value`.)
    pub fn value_ref<'a>(&'a self, pos: &'a BlockPos) -> Option<&'a [u8]> {
        match pos.val_len {
            TOMBSTONE => None,
            DERIVED => Some(&pos.dval),
            n => Some(match self.data.get(pos.val_off as usize..(pos.val_off + n) as usize) {
                Some(v) => v,
                None => self.col_value_ref(pos.val_off, n),
            }),
        }
    }

    /// Whether the entry at `pos` is a row with values stored out of line (a column block's
    /// never is).
    #[inline]
    pub fn external(&self, pos: &BlockPos) -> bool {
        match pos.val_len {
            TOMBSTONE => false,
            DERIVED => super::toast::has_external(&pos.dval),
            n => self.data.get(pos.val_off as usize..(pos.val_off + n) as usize).is_some_and(super::toast::has_external),
        }
    }

    /// `push_col` of a column block's rows `rows` (ascending, none before `pos`'s), for a scan
    /// passing rows by their keys (`Scan::pass_keys`): each row's user key made from the key
    /// column (`ColDir::user_key_into`), its stored length read from its entry's header alone
    /// (no entry's key made), on from the row before where it is in the same restart interval,
    /// else from the restart before it. False, nothing done: no key column of that form.
    #[inline(never)]
    pub fn push_cols(&self, rows: &[u32], pos: &BlockPos, buf: u32, batch: &mut super::batch::RowBatch, lazy: &mut super::batch::LazyRows, key: &mut Vec<u8>) -> bool {
        let Some(c) = self.cols.as_deref() else { return false };
        let d = &self.data[..];
        if rows.first().is_some_and(|&r| !c.dir.user_key_into(d, r as usize, key)) {
            return false;
        }
        // (The next entry whose header is read, and where it starts.)
        let (mut wi, mut wp) = (pos.i + 1, pos.next as usize);
        for &r in rows {
            let r = r as usize;
            debug_assert!(r >= pos.i && r < self.len, "a wanted row before the scan's or past the block");
            let len = match r == pos.i {
                true => pos.val_len,
                false => {
                    if r < wi || r >> self.rlog != wi >> self.rlog {
                        wi = (r >> self.rlog) << self.rlog;
                        wp = self.restart(r >> self.rlog) as u32 as usize;
                    }
                    loop {
                        let (_, us, vf) = head(d, &mut wp);
                        wp += us >> 2;
                        wi += 1;
                        if wi > r {
                            debug_assert!(vf > 0 && us & F_DERIVED == 0, "a column block's row");
                            break (vf - 1) as u32;
                        }
                    }
                }
            };
            c.dir.user_key_into(d, r, key);
            lazy.push(batch, key, buf, len as usize, r as u32);
        }
        true
    }

    /// `push_value` of a column block's row, not made (`buf`: the batch's buffer of the
    /// block, `LazyRows::buf_of`).
    pub fn push_col(&self, pos: &BlockPos, key: &[u8], buf: u32, batch: &mut super::batch::RowBatch, lazy: &mut super::batch::LazyRows) {
        debug_assert!(self.is_cols() && pos.val_len != TOMBSTONE && pos.val_len != DERIVED);
        lazy.push(batch, key, buf, pos.val_len as usize, pos.i as u32);
    }

    /// The entry at `pos` (not a tombstone) into `batch` under `key`: its value referenced in
    /// the block's bytes, or copied when derived. (Not a column block's: `push_col`.)
    pub fn push_value(&self, pos: &BlockPos, key: &[u8], batch: &mut super::batch::RowBatch) {
        debug_assert!(!self.is_cols());
        match pos.val_len {
            TOMBSTONE => debug_assert!(false, "a tombstone pushed"),
            DERIVED => batch.push_copy(key, &pos.dval),
            n => batch.push_in(key, &self.data, pos.val_off as usize, n as usize),
        }
    }

    /// The block without the entries `dead` names (bit i: entry i), in the form a writer
    /// would have made of the others (`decode_with` of them: its last key the last one left,
    /// as readers holding a block take its last key for one of its entries).
    pub fn without(&self, dead: &[u64]) -> Block {
        let mut raw = Vec::with_capacity(self.data.len() + self.len * 4);
        let mut pos = BlockPos::default();
        self.at(0, &mut pos);
        while pos.i < self.len {
            if dead.get(pos.i / 64).is_none_or(|w| w >> (pos.i % 64) & 1 == 0) {
                let v = self.value_ref(&pos);
                put_varint(&mut raw, 0);
                put_varint(&mut raw, pos.key.len() as u64);
                put_varint(&mut raw, v.map_or(0, |v| v.len() as u64 + 1));
                raw.extend_from_slice(&pos.key);
                raw.extend_from_slice(v.unwrap_or_default());
            }
            self.step(&mut pos);
        }
        Block::decode_with(&raw, None, self.rlog).expect("entries of a checked block")
    }

    /// The block as a format 1 run of command `cid` stores it: each value tagged 3 and `cid`
    /// in front, each deletion a value of tag 2 and `cid` (a run of format 2 read by its
    /// transaction: `SstReader::retagged`).
    fn tagged(&self, cid: &[u8]) -> Block {
        let mut raw = Vec::with_capacity(self.data.len() + self.len * (cid.len() + 5));
        let mut pos = BlockPos::default();
        self.at(0, &mut pos);
        while pos.i < self.len {
            let v = self.value_ref(&pos);
            put_varint(&mut raw, 0);
            put_varint(&mut raw, pos.key.len() as u64);
            put_varint(&mut raw, (1 + cid.len() + v.map_or(0, <[u8]>::len)) as u64 + 1);
            raw.extend_from_slice(&pos.key);
            raw.push(if v.is_some() { 3 } else { 2 });
            raw.extend_from_slice(cid);
            raw.extend_from_slice(v.unwrap_or_default());
            self.step(&mut pos);
        }
        Block::decode_with(&raw, None, self.rlog).expect("entries of a checked block")
    }

    /// Whether a value of it is derived from its key (an index's entries): `run_rows` makes
    /// those from their keys in a row block (a run without another source's entries), and takes
    /// none in a column block.
    pub fn derived(&self) -> bool {
        self.derived
    }

    /// The version every `F_TS` entry has (the block's).
    pub fn version(&self) -> u64 {
        !u64::from_be_bytes(self.ts)
    }

    /// The entries after `pos` into `batch` while each is a row (its value stored: not
    /// derived, not a deletion) of a version at or before `ts`, of another user key than the
    /// row before, and (`resolve`) without out-of-line values, whose user key sorts before
    /// `stop` (another source's head or the scan's end: a key equal to its first bytes stops
    /// too); up to `max`. The caller pushed `pos`'s entry as `batch`'s last row (under its user
    /// key) and knows every entry of the block before `stop` is in range. Each key is the last
    /// row's first `shared` bytes and the entry's own (less its version, when stored), made in
    /// the batch: no `BlockPos` key per entry. `pos` ends on the first entry not taken (or past
    /// the end). How many it took, and the last one's version.
    ///
    /// With `ov`, the other sources' entries ahead (`Overlay`) are taken in the loop where they
    /// come, and the stop is `ov`'s (its next entry; past them its limit, if
    /// any): rows pushed, versions older than a row taken passed, on both sides.
    #[inline]
    pub(crate) fn run_rows<O: Ov>(&self, pos: &mut BlockPos, ts: u64, max: usize, resolve: bool, batch: &mut super::batch::RowBatch, stop: Option<&[u8]>, ov: Option<&mut O>) -> (usize, u64) {
        debug_assert!(!self.is_cols());
        // (Two loops: without a stop the one runs before it had, which inlines as that one did.)
        match (stop, ov) {
            // (No entry of the list in the block: none stops the run.)
            (_, Some(o)) if o.stop().is_none_or(|s| self.last_key().is_some_and(|l| order::cmp(l, s).is_lt())) => self.run_rows_to::<false, false, Overlay, false>(pos, ts, max, resolve, batch, &[], None, 0, None),
            (_, Some(o)) => self.run_rows_to::<true, false, O, false>(pos, ts, max, resolve, batch, &[], Some(o), 0, None),
            (None, None) => self.run_rows_to::<false, false, Overlay, false>(pos, ts, max, resolve, batch, &[], None, 0, None),
            (Some(s), None) => self.run_rows_to::<true, false, Overlay, false>(pos, ts, max, resolve, batch, s, None, 0, None),
        }
    }

    /// `run_rows` of a row block holding derived index entries (`derived`), without another
    /// source's entries: those too taken, each value made from its key (`run_rows_to`'s `DER`).
    /// A function of its own, so `run_rows` stays as small as before and inlines where it did
    /// (with these arms in it, it went out of line, a call more a run: TPC-H q20 +1.9%).
    #[inline(never)]
    pub(crate) fn run_rows_derived(&self, pos: &mut BlockPos, ts: u64, max: usize, resolve: bool, batch: &mut super::batch::RowBatch, stop: Option<&[u8]>) -> (usize, u64) {
        debug_assert!(!self.is_cols() && self.derived);
        match stop {
            None => self.run_rows_to::<false, false, Overlay, true>(pos, ts, max, resolve, batch, &[], None, 0, None),
            Some(s) => self.run_rows_to::<true, false, Overlay, true>(pos, ts, max, resolve, batch, s, None, 0, None),
        }
    }

    /// `run_rows` with other sources read where they are (`Sides`): the block's rows first, as a
    /// run without a stop takes them (in the block the sources' limit falls in, as a run up to
    /// a stop: the scan's end mostly), then the other sources' entries up to the last row pushed put in among them
    /// (`Sides::apply`): a newer version of a row replaces its value in the batch, a row of a key
    /// the block doesn't hold goes in at its place. No key of the block is compared with
    /// another source's while the rows run: finding a newer version's place in the block (a
    /// stop checked at every row, or its entry looked for before the run) cost five to ten rows
    /// a version, in a block whose keys are stored as differences; the batch holds them whole.
    /// `cap`: the most rows the batch may hold. `pos`'s entry is the batch's last row.
    #[inline(never)]
    pub(crate) fn run_patched(&self, pos: &mut BlockPos, ts: u64, cap: usize, resolve: bool, batch: &mut super::batch::RowBatch, sides: &mut Sides) {
        let r0 = batch.len() - 1;
        let max = cap.saturating_sub(batch.len());
        let (m, ver) = match sides.limit_in(self) {
            Some(l) => self.run_rows_to::<true, false, Overlay, false>(pos, ts, max, resolve, batch, l, None, 0, None),
            None => self.run_rows_to::<false, false, Overlay, false>(pos, ts, max, resolve, batch, &[], None, 0, None),
        };
        if m > 0 {
            sides.last = ver;
        }
        sides.apply(self, pos, batch, r0, cap);
    }

    /// The entries after `pos`'s for a reader that wants the rows of some keys alone
    /// (`Scan::fill_batch_keyed`: a dense bitmap's scan): each entry's key made and compared
    /// with the next wanted one, nothing pushed but the wanted keys' rows: an entry of another
    /// key costs its header, its key's own bytes and one compare, where a row pushed for the
    /// reader to drop cost it five times that. `pos` is on a row `Scan::position` handed out
    /// (the caller pushed it when it was wanted); `wanted` is the smallest wanted key at or
    /// past that row's (`WantKeys::next`), asked again at each key past it. Of a wanted key the
    /// newest version at or before `ts` is its row (pushed, by reference), or its deletion
    /// (nothing); `decided` and `decided_ts` are then that key and version, as `position`
    /// leaves them, so the versions of it in the block after this one are passed. The other
    /// versions of a key are passed here. Up to `max` rows; every entry of the block is in
    /// the scan's range. It ends, `pos` on the first entry not passed (or past the block), at an
    /// entry it leaves to the merge: a derived value, a key too long for its buffer, a wanted
    /// key the snapshot has seen no version of yet with another version of it next, or a key
    /// `want` can't place. None: `pos`'s key is too long for it (nothing done).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_wanted(
        &self,
        pos: &mut BlockPos,
        ts: u64,
        max: usize,
        want: &mut dyn super::batch::WantKeys,
        wanted: &mut Vec<u8>,
        batch: &mut super::batch::RowBatch,
        decided: &mut Vec<u8>,
        decided_ts: &mut u64,
    ) -> Option<Wanted> {
        debug_assert!(!self.is_cols());
        let hk = pos.key.as_slice();
        if pos.i >= self.len || hk.len() < 8 || hk.len() - 8 > KEY || wanted.len() > KEY {
            return None;
        }
        let b = &self.data[..];
        let (mut p, mut v, mut i) = (pos.next as usize, pos.vnext as usize, pos.i + 1);
        // (The entry before's user key, and its version: the key the next entry's shared
        // bytes are of.)
        let mut klen = hk.len() - 8;
        let mut kb = [0u8; ZK];
        kb[..klen].copy_from_slice(&hk[..klen]);
        let mut ver: [u8; 8] = hk[klen..].try_into().unwrap();
        let mut wb = [0u8; ZK];
        let mut wl = wanted.len();
        wb[..wl].copy_from_slice(wanted);
        let own = self.version() <= ts;
        // (The entry before's key is wanted and every version of it so far is past the
        // snapshot.)
        let mut pend = false;
        let mut buf = u32::MAX;
        // (Stopped on entry `i` with its key made in `kb`: `pos` is put there afresh.)
        let mut reseat = false;
        let mut out = Wanted { rows: 0, done: false };
        // (The wanted key is new: whether it lies past the next restart.)
        let mut check = true;
        while out.rows < max && i < self.len {
            if check {
                check = false;
                // (A wanted key a restart interval or more ahead: the walk goes on from the
                // restart before it (its key below the wanted one, stored whole), the
                // entries between not read: a sparse set's keys are a few dozen entries
                // apart, and walking them cost more than the seek it replaced.)
                let r = self.restart_for(&wb[..wl]);
                if r << self.rlog > i {
                    (p, v, i) = (self.restart(r) as u32 as usize, self.rval(r) as usize, r << self.rlog);
                    klen = usize::MAX;
                    pend = false;
                }
            }
            let at = p;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            if us & F_DERIVED != 0 {
                p = at;
                break;
            }
            let fts = us & F_TS != 0;
            let vlen = vf.saturating_sub(1);
            if shared >= klen {
                // (The entry before's user key again: an older version, passed.)
                if pend {
                    p = at;
                    break;
                }
                if fts {
                    ver = self.ts;
                } else {
                    // (Its version: the bytes it shares of the one before's, then its own.)
                    let k = shared - klen;
                    if k > 8 || unshared != 8 - k {
                        p = at;
                        break;
                    }
                    ver[k..].copy_from_slice(&b[p..p + unshared]);
                }
                p += unshared;
                v += vlen;
                i += 1;
                continue;
            }
            let ukn = match fts {
                true => unshared,
                false if unshared >= 8 => unshared - 8,
                false => {
                    p = at;
                    break;
                }
            };
            let nk = shared + ukn;
            if nk > KEY {
                p = at;
                break;
            }
            let ever: [u8; 8] = if fts { self.ts } else { b[p + ukn..p + unshared].try_into().unwrap() };
            // (At a restart the key is stored whole: the entry before's again is an older version.)
            if shared == 0 && ukn == klen && kb[..klen] == b[p..p + ukn] {
                if pend {
                    p = at;
                    break;
                }
                ver = ever;
                p += unshared;
                v += vlen;
                i += 1;
                continue;
            }
            // (Not `move_key`: in this walk its words cost more than the `memcpy` call they save,
            // `run_wanted` +9% in q06's profile: q06 +2.9%, q15 +3.1%, q04 / q05 +1.6%.)
            match b.get(p..p + 16) {
                Some(w) if ukn <= 16 => kb[shared..shared + 16].copy_from_slice(w),
                _ => kb[shared..nk].copy_from_slice(&b[p..p + ukn]),
            }
            pend = false;
            let mut o = cmp_keys(&kb, nk, &wb, wl);
            if o.is_gt() {
                // (Past the wanted key: the next one, at or past this entry's.)
                let more = want.next(&kb[..nk], wanted);
                wl = wanted.len();
                if more != Some(true) || wl > KEY {
                    out.done = more == Some(false);
                    reseat = true;
                    break;
                }
                wb[..wl].copy_from_slice(wanted);
                check = true;
                o = cmp_keys(&kb, nk, &wb, wl);
                if o.is_gt() {
                    reseat = true;
                    break;
                }
            }
            if o.is_eq() {
                let kts = !u64::from_be_bytes(ever);
                let vis = if fts { own } else { kts <= ts };
                if vis {
                    if vf != 0 {
                        if buf == u32::MAX {
                            buf = batch.buf_index(&self.data);
                        }
                        batch.push_key::<KEY>(kb[..KEY].try_into().unwrap(), nk, buf, v, vlen);
                        out.rows += 1;
                    }
                    decided.clear();
                    decided.extend_from_slice(&kb[..nk]);
                    *decided_ts = kts;
                } else {
                    pend = true;
                }
            }
            klen = nk;
            ver = ever;
            p += unshared;
            v += vlen;
            i += 1;
        }
        // (Stopped on a restart's entry the walk went to, unread: no key before it known.)
        if reseat || klen == usize::MAX {
            self.at(i, pos);
        } else {
            // (On the entry stopped at: its key from the last one passed, as `run_rows_to`.)
            pos.key.clear();
            pos.key.extend_from_slice(&kb[..klen]);
            pos.key.extend_from_slice(&ver);
            (pos.i, pos.next, pos.vnext) = (i - 1, p as u32, v as u32);
            self.step(pos);
        }
        Some(out)
    }

    /// `run_wanted` for a reader that counts every row of the range (`WantKeys::counts`: a
    /// sequential scan's statistics), apart so that `run_wanted`'s loop carries nothing of it:
    /// every entry is walked (no restart gone to), each row passed (a key not wanted whose
    /// newest version the snapshot sees and is no deletion) told to `want` before the row it
    /// lies before (`WantKeys::passed`), and a key not wanted whose newest version the snapshot
    /// doesn't see left to the merge, which may find an older one. Past every wanted key it
    /// walks on, counting, to the scan's end. Walked to the block's end, its last key is
    /// decided, as `position` leaves a key: its older versions at the next block's start are
    /// passed there, not counted again.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_counted(
        &self,
        pos: &mut BlockPos,
        ts: u64,
        max: usize,
        want: &mut dyn super::batch::WantKeys,
        wanted: &mut Vec<u8>,
        batch: &mut super::batch::RowBatch,
        decided: &mut Vec<u8>,
        decided_ts: &mut u64,
    ) -> Option<Wanted> {
        debug_assert!(!self.is_cols());
        let hk = pos.key.as_slice();
        if pos.i >= self.len || hk.len() < 8 || hk.len() - 8 > KEY || wanted.len() > KEY {
            return None;
        }
        let b = &self.data[..];
        let (mut p, mut v, mut i) = (pos.next as usize, pos.vnext as usize, pos.i + 1);
        // (The entry before's user key, and its version: the key the next entry's shared
        // bytes are of.)
        let mut klen = hk.len() - 8;
        let mut kb = [0u8; ZK];
        kb[..klen].copy_from_slice(&hk[..klen]);
        let mut ver: [u8; 8] = hk[klen..].try_into().unwrap();
        let mut wb = [0u8; ZK];
        let mut wl = wanted.len();
        wb[..wl].copy_from_slice(wanted);
        let own = self.version() <= ts;
        // (The entry before's key is wanted and every version of it so far is past the
        // snapshot.)
        let mut pend = false;
        let mut buf = u32::MAX;
        // (Stopped on entry `i` with its key made in `kb`: `pos` is put there afresh.)
        let mut reseat = false;
        let mut out = Wanted { rows: 0, done: false };
        // (The last key met's newest version, and whether the snapshot sees it.)
        let (mut kts0, mut kvis) = (0u64, false);
        // (The reader counts the rows passed: none passed unread, `WantKeys::counts`.)
        debug_assert!(want.counts());
        let mut passed = 0u64;
        while i < self.len {
            let at = p;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            if us & F_DERIVED != 0 {
                p = at;
                break;
            }
            let fts = us & F_TS != 0;
            let vlen = vf.saturating_sub(1);
            if shared >= klen {
                // (The entry before's user key again: an older version, passed.)
                if pend {
                    p = at;
                    break;
                }
                if fts {
                    ver = self.ts;
                } else {
                    // (Its version: the bytes it shares of the one before's, then its own.)
                    let k = shared - klen;
                    if k > 8 || unshared != 8 - k {
                        p = at;
                        break;
                    }
                    ver[k..].copy_from_slice(&b[p..p + unshared]);
                }
                p += unshared;
                v += vlen;
                i += 1;
                continue;
            }
            let ukn = match fts {
                true => unshared,
                false if unshared >= 8 => unshared - 8,
                false => {
                    p = at;
                    break;
                }
            };
            let nk = shared + ukn;
            if nk > KEY {
                p = at;
                break;
            }
            let ever: [u8; 8] = if fts { self.ts } else { b[p + ukn..p + unshared].try_into().unwrap() };
            // (At a restart the key is stored whole: the entry before's again is an older version.)
            if shared == 0 && ukn == klen && kb[..klen] == b[p..p + ukn] {
                if pend {
                    p = at;
                    break;
                }
                ver = ever;
                p += unshared;
                v += vlen;
                i += 1;
                continue;
            }
            move_key(&mut kb, shared, b, p, ukn);
            pend = false;
            kts0 = !u64::from_be_bytes(ever);
            kvis = if fts { own } else { kts0 <= ts };
            let mut o = cmp_keys(&kb, nk, &wb, wl);
            if o.is_gt() {
                // (Past the wanted key: the next one, at or past this entry's.)
                let mut more = want.next(&kb[..nk], wanted);
                if more == Some(false) {
                    // (No key from here on is wanted, but every row is counted: past every key.)
                    wanted.clear();
                    wanted.extend_from_slice(&[0xFF; 9]);
                    more = Some(true);
                }
                wl = wanted.len();
                if more != Some(true) || wl > KEY {
                    out.done = more == Some(false);
                    reseat = true;
                    break;
                }
                wb[..wl].copy_from_slice(wanted);
                o = cmp_keys(&kb, nk, &wb, wl);
                if o.is_gt() {
                    reseat = true;
                    break;
                }
            }
            if o.is_ne() {
                // (A key not wanted, counted as a row when the snapshot sees its newest version
                // and it is no deletion; one it doesn't see is the merge's, which may find an
                // older version that is a row.)
                if !kvis {
                    reseat = true;
                    break;
                }
                passed += (vf != 0) as u64;
            }
            if o.is_eq() {
                let kts = !u64::from_be_bytes(ever);
                let vis = if fts { own } else { kts <= ts };
                if vis {
                    if vf != 0 {
                        // (No room: the walk ends on this entry, a key not taken yet.)
                        if out.rows >= max {
                            reseat = true;
                            break;
                        }
                        if buf == u32::MAX {
                            buf = batch.buf_index(&self.data);
                        }
                        if passed > 0 {
                            want.passed(std::mem::take(&mut passed), batch.len());
                        }
                        batch.push_key::<KEY>(kb[..KEY].try_into().unwrap(), nk, buf, v, vlen);
                        out.rows += 1;
                    }
                    decided.clear();
                    decided.extend_from_slice(&kb[..nk]);
                    *decided_ts = kts;
                } else {
                    pend = true;
                }
            }
            klen = nk;
            ver = ever;
            p += unshared;
            v += vlen;
            i += 1;
        }
        if passed > 0 {
            want.passed(passed, batch.len());
        }
        // (Walked to the block's end: its last key is decided, as `position` leaves a key, so
        // its older versions at the next block's start are passed there, not counted again as a
        // row: a key not wanted, or deleted, too. Without counting such a version handed out is
        // a key not wanted, passed.)
        if !reseat && klen != usize::MAX && i >= self.len && kvis && !pend && decided.as_slice() != &kb[..klen] {
            decided.clear();
            decided.extend_from_slice(&kb[..klen]);
            *decided_ts = kts0;
        }
        if reseat {
            self.at(i, pos);
        } else {
            // (On the entry stopped at: its key from the last one passed, as `run_rows_to`.)
            pos.key.clear();
            pos.key.extend_from_slice(&kb[..klen]);
            pos.key.extend_from_slice(&ver);
            (pos.i, pos.next, pos.vnext) = (i - 1, p as u32, v as u32);
            self.step(pos);
        }
        Some(out)
    }

    /// `run_rows` for a reader that reads nothing of the rows (a bare `count(*)`, `Scan::
    /// fill_count`): how many rows it would take, none pushed, no key made. The caller counted
    /// `pos`'s entry as a row (its key's newest version the snapshot sees) and knows every entry
    /// of the block is in the scan's range and before every other source's head. The older
    /// versions of a row's key are passed here: an entry sharing all of the user key before it
    /// is one (user keys are prefix-free: `keys::put_bytes` ends a string with `00 01`, an
    /// integer is 8 bytes). A restart's entry stores its key whole: one whose bytes differ from
    /// those the last row's key stored itself, where it stored them, is another key; one equal
    /// there is left to the merge, which may find it the same. An index's derived entries are
    /// rows like any other here (no value is read; `vf` is their key tail's length: one with an
    /// empty tail, 0, stops the walk as a deletion does, and the merge decides it).
    /// It ends on the first entry `run_rows` leaves to the merge (a deletion, a version past the
    /// snapshot) and after `max` rows, `pos` put there afresh (`at`: a stop a block at most, past the
    /// rows of one), or past the block's end. When it took a row, the last one's user key and
    /// version go into `decided` and `decided_ts`, as `position` leaves a key: its older
    /// versions at the next block's start are passed there.
    /// A column block's rows are counted the same way (`Scan::fill_count_cols`): it keeps a row
    /// block's entries, restarts and trailer as they are, and every entry is a stored row (no
    /// deletion, no value stored out of line: `vf` is never 0 there).
    #[inline(never)]
    pub(crate) fn run_count(&self, pos: &mut BlockPos, ts: u64, max: usize, decided: &mut Vec<u8>, decided_ts: &mut u64) -> usize {
        debug_assert!(pos.i < self.len);
        let hk = pos.key();
        if hk.len() < 8 {
            self.step(pos);
            return 0;
        }
        let b = &self.data[..];
        let (mut p, mut i) = (pos.next as usize, pos.i + 1);
        // (The last row's user key's length, the bytes it stored itself and where in the key
        // they start: the head's key whole.)
        let mut klen = hk.len() - 8;
        let (mut tail, mut toff) = (&hk[..klen], 0);
        // (Where the last row's version is: `usize::MAX`, the block's.)
        let mut vat = usize::MAX;
        let own = self.version() <= ts;
        let mut n = 0;
        while i < self.len {
            let at = p;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            if shared >= klen {
                // (The last row's user key again: an older version, passed.)
                #[cfg(test)]
                COUNT_CARRIED.fetch_add((shared > klen) as u64, std::sync::atomic::Ordering::Relaxed);
                p += unshared;
                i += 1;
                continue;
            }
            let fts = us & F_TS != 0;
            let ukn = match fts {
                true => unshared,
                false if unshared >= 8 => unshared - 8,
                false => {
                    p = at;
                    break;
                }
            };
            let seen = fts && own || !fts && !u64::from_be_bytes(b[p + ukn..p + unshared].try_into().unwrap()) <= ts;
            let same_tail = shared == 0 && ukn == klen && b.get(p + toff..p + klen) == Some(tail);
            if n >= max || vf == 0 || !seen || same_tail {
                #[cfg(test)]
                COUNT_SAME_TAIL.fetch_add(same_tail as u64, std::sync::atomic::Ordering::Relaxed);
                p = at;
                break;
            }
            #[cfg(test)]
            COUNT_RESTART.fetch_add((shared == 0 && ukn == klen) as u64, std::sync::atomic::Ordering::Relaxed);
            vat = if fts { usize::MAX } else { p + ukn };
            (tail, toff) = (&b[p..p + ukn], shared);
            klen = shared + ukn;
            n += 1;
            p += unshared;
            i += 1;
        }
        let _ = p;
        #[cfg(test)]
        COUNT_RUN.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        let ver = match vat {
            usize::MAX => self.ts,
            at => b[at..at + 8].try_into().unwrap(),
        };
        if i >= self.len {
            if n > 0 {
                let l = self.last_key().expect("a block's last key");
                decided.clear();
                decided.extend_from_slice(&l[..l.len() - 8]);
                *decided_ts = !u64::from_be_bytes(ver);
            }
            pos.i = self.len;
            return n;
        }
        // (Stopped on entry `i`: the entry before it read afresh, its key the last row's.)
        if i > pos.i + 1 {
            self.at(i - 1, pos);
            if n > 0 {
                let k = pos.key();
                decided.clear();
                decided.extend_from_slice(&k[..k.len() - 8]);
                *decided_ts = !u64::from_be_bytes(ver);
            }
        }
        self.step(pos);
        n
    }

    /// `run_count` for a reader that reads the rows' values but no key (`Scan::fill_values`): each
    /// row counted is pushed as its value alone (`RowBatch::push_value`, by reference into buffer
    /// `buf`, `buf_index`), no key made. It stops too where `run_rows` leaves an entry to the
    /// merge for its value: a derived value, and a value stored out of line (`toast::
    /// has_external`: its reader fetches the rest by the row's key, so that row comes with it).
    /// (`run_count`'s walk, a copy of its own: the one function for both, its value offset and
    /// push dead in `run_count`'s instance, still cost an index-only count 3.7% more, its loop's
    /// registers laid out anew.)
    #[inline(never)]
    pub(crate) fn run_values(&self, pos: &mut BlockPos, ts: u64, max: usize, batch: &mut super::batch::RowBatch, buf: u32, decided: &mut Vec<u8>, decided_ts: &mut u64) -> usize {
        debug_assert!(!self.is_cols() && pos.i < self.len);
        let hk = pos.key();
        if hk.len() < 8 {
            self.step(pos);
            return 0;
        }
        let b = &self.data[..];
        let (mut p, mut i) = (pos.next as usize, pos.i + 1);
        // (Where the next entry's value starts.)
        let mut v = pos.vnext as usize;
        // (The last row's user key's length, the bytes it stored itself and where in the key
        // they start: the head's key whole.)
        let mut klen = hk.len() - 8;
        let (mut tail, mut toff) = (&hk[..klen], 0);
        // (Where the last row's version is: `usize::MAX`, the block's.)
        let mut vat = usize::MAX;
        let own = self.version() <= ts;
        let mut n = 0;
        while i < self.len {
            let at = p;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            if shared >= klen {
                // (The last row's user key again: an older version, passed.)
                #[cfg(test)]
                COUNT_CARRIED.fetch_add((shared > klen) as u64, std::sync::atomic::Ordering::Relaxed);
                v += vf.saturating_sub(1);
                p += unshared;
                i += 1;
                continue;
            }
            let fts = us & F_TS != 0;
            let ukn = match fts {
                true => unshared,
                false if unshared >= 8 => unshared - 8,
                false => {
                    p = at;
                    break;
                }
            };
            let seen = fts && own || !fts && !u64::from_be_bytes(b[p + ukn..p + unshared].try_into().unwrap()) <= ts;
            let same_tail = shared == 0 && ukn == klen && b.get(p + toff..p + klen) == Some(tail);
            // (A value the reader can't take alone: derived, or stored out of line.)
            let own_value = us & F_DERIVED == 0 && vf > 0 && !super::toast::has_external(&b[v..v + vf - 1]);
            if n >= max || vf == 0 || !seen || same_tail || !own_value {
                #[cfg(test)]
                COUNT_SAME_TAIL.fetch_add(same_tail as u64, std::sync::atomic::Ordering::Relaxed);
                p = at;
                break;
            }
            #[cfg(test)]
            COUNT_RESTART.fetch_add((shared == 0 && ukn == klen) as u64, std::sync::atomic::Ordering::Relaxed);
            vat = if fts { usize::MAX } else { p + ukn };
            (tail, toff) = (&b[p..p + ukn], shared);
            klen = shared + ukn;
            batch.push_value(buf, v, vf - 1);
            v += vf - 1;
            n += 1;
            p += unshared;
            i += 1;
        }
        let _ = p;
        #[cfg(test)]
        COUNT_RUN.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        let ver = match vat {
            usize::MAX => self.ts,
            at => b[at..at + 8].try_into().unwrap(),
        };
        if i >= self.len {
            if n > 0 {
                let l = self.last_key().expect("a block's last key");
                decided.clear();
                decided.extend_from_slice(&l[..l.len() - 8]);
                *decided_ts = !u64::from_be_bytes(ver);
            }
            pos.i = self.len;
            return n;
        }
        // (Stopped on entry `i`: the entry before it read afresh, its key the last row's.)
        if i > pos.i + 1 {
            self.at(i - 1, pos);
            if n > 0 {
                let k = pos.key();
                decided.clear();
                decided.extend_from_slice(&k[..k.len() - 8]);
                *decided_ts = !u64::from_be_bytes(ver);
            }
        }
        self.step(pos);
        n
    }

    /// `pos` past the block's last entry, none of the entries between read.
    pub(crate) fn skip_rest(&self, pos: &mut BlockPos) {
        pos.i = self.len;
    }

    /// `run_rows` of a column block, without a stop: its rows into the batch unmade, as rows
    /// of its buffer `cbuf` (`LazyRows::buf_of`). (Never out of line: none of its rows are.)
    pub fn run_rows_col(&self, pos: &mut BlockPos, ts: u64, max: usize, batch: &mut super::batch::RowBatch, cbuf: u32, lazy: &mut super::batch::LazyRows) -> (usize, u64) {
        debug_assert!(self.is_cols());
        self.run_rows_to::<false, true, NoOv, false>(pos, ts, max, false, batch, &[], None, cbuf, Some(lazy))
    }

    /// `run_rows_col` up to `stop` (another source's head or the range's end, as `run_rows`
    /// takes it: the run stops on the first entry at or past it, left to the merge). Called
    /// from `Cursor::cols_run_to`, out of line as that is.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn run_rows_col_to(&self, pos: &mut BlockPos, ts: u64, max: usize, batch: &mut super::batch::RowBatch, cbuf: u32, lazy: &mut super::batch::LazyRows, stop: &[u8]) -> (usize, u64) {
        debug_assert!(self.is_cols());
        self.run_rows_to::<true, true, NoOv, false>(pos, ts, max, false, batch, stop, None, cbuf, Some(lazy))
    }

    /// `run_rows_col` taking the other sources' entries ahead (`ov`, a list: the memtable's newer
    /// versions over the table's blocks) in its loop where they come, as `run_rows` does for a
    /// row block: the list's rows pushed among the block's (made rows, the block's left unmade,
    /// `LazyRows::note` a stretch between two of the list's), versions older than a row taken
    /// passed on both sides, the stop `ov`'s. Called from `Cursor::cols_run_ov`, out of line as
    /// that is.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_rows_col_ov<O: Ov>(&self, pos: &mut BlockPos, ts: u64, max: usize, batch: &mut super::batch::RowBatch, cbuf: u32, lazy: &mut super::batch::LazyRows, ov: &mut O) -> (usize, u64) {
        debug_assert!(self.is_cols());
        // (No entry of the list in the block: none stops the run. Its own instance (`O`'s, with no
        // list), not `run_rows_col`'s: a second caller of that one took it out of `Cursor::
        // run_into_cols`, where it is inlined (range reads with nothing over the table +0.9%).)
        match ov.stop().is_none_or(|s| self.last_key().is_some_and(|l| order::cmp(l, s).is_lt())) {
            true => self.run_rows_to::<false, true, O, false>(pos, ts, max, false, batch, &[], None, cbuf, Some(lazy)),
            false => self.run_rows_to::<true, true, O, false>(pos, ts, max, false, batch, &[], Some(ov), cbuf, Some(lazy)),
        }
    }

    /// Rows `rows` of a column block (in that order) onto `out`, each one's end pushed onto
    /// `ends` (`ColDir::rows_into`: a column at a time; the columns `mask` doesn't mark NULL).
    pub fn rows_into(&self, rows: &[u32], mask: Option<&[bool]>, out: &mut Vec<u8>, ends: &mut Vec<usize>) {
        let c = self.cols.as_ref().expect("a column block");
        c.dir.rows_into(&self.data, rows, mask, out, ends);
    }

    /// Row `row` of a column block onto `out` (`ColDir::row_into`).
    pub fn row_into(&self, row: u32, mask: Option<&[bool]>, out: &mut Vec<u8>) {
        let c = self.cols.as_ref().expect("a column block");
        c.dir.row_into(&self.data, row as usize, mask, out);
    }

    /// Row `row` of a column block in a buffer of its length (`ColDir::row_vec`). Out of line:
    /// its caller (ANALYZE's `stored_row`) stays as small as it was for rows of other blocks.
    #[inline(never)]
    pub fn row_vec(&self, row: u32) -> Vec<u8> {
        let c = self.cols.as_ref().expect("a column block");
        c.dir.row_vec(&self.data, row as usize)
    }

    /// `run_rows`, with (`STOP`) or without a stop, of a column block's rows (`COL`) or not; `DER`:
    /// a row block's derived index entries taken too (`Block::derived`: a loop of their own, so a
    /// table's rows run the one they had).
    #[allow(clippy::too_many_arguments)]
    fn run_rows_to<const STOP: bool, const COL: bool, O: Ov, const DER: bool>(
        &self,
        pos: &mut BlockPos,
        ts: u64,
        max: usize,
        resolve: bool,
        batch: &mut super::batch::RowBatch,
        stop: &[u8],
        mut ov: Option<&mut O>,
        cbuf: u32,
        mut lazy: Option<&mut super::batch::LazyRows>,
    ) -> (usize, u64) {
        let b = &self.data[..];
        let row0 = pos.i as u32 + 1;
        // (A column block's rows pushed since the list's rows last went in among them (`ov`): from
        // block row `seg_row`, the rows of the batch after its first `seg_n0` pushed here. Without a
        // list, all of them, from `row0`.)
        let (mut seg_row, mut seg_n0) = (row0, 0usize);
        let (mut p, mut v) = (pos.next as usize, pos.vnext as usize);
        let mut i = pos.i + 1;
        let Some(last) = batch.last_key() else {
            self.step(pos);
            return (0, 0);
        };
        // (The key being made, when it fits `KEY`: a key's bytes past those it shares with the
        // row before go in as a 16-byte move, the key into the batch as a `KEY`-byte one, each
        // cut back to its length: no copy call per row. Longer keys go the general way.)
        let mut kb = [0u8; ZK];
        let mut klen = last.len();
        let mut short = klen <= KEY;
        if short {
            kb[..klen].copy_from_slice(last);
        }
        // (`stop` in a buffer as the keys are, its length, and where the key made last first
        // differs from it, below it there: a key sharing more than that with the one before is
        // below `stop` too, so only a key that changes a byte up to there is compared. Not
        // known, as when the last row's user key begins `stop`: every key is compared.)
        let mut stop = match (STOP, &ov) {
            (false, _) => None,
            (true, Some(o)) => o.stop_w().map(|(w, sl)| stop_in(w, sl - 8, &kb, short.then_some(klen))),
            (true, None) => Some(stop_at(stop, &kb, short.then_some(klen))),
        };
        let own = self.version() <= ts;
        // (The version of the block's last entry taken or passed, and of the last row pushed:
        // the same but for rows taken from `ov`.)
        let mut ver = self.ts;
        let mut rver = self.ts;
        let buf = if COL { cbuf } else { batch.buf_index(&self.data) };
        let mut n = 0;
        while n < max && i < self.len {
            let at = p;
            let (shared, us, vf) = head(b, &mut p);
            let unshared = us >> 2;
            // (An index entry whose value is the row's key it ends with, stored as the length of
            // that tail (`derived_tail`): with `DER`, a row, its value made from its key as it is
            // pushed, none of the block's value bytes. Else the merge's.)
            let derived = DER && us & F_DERIVED != 0;
            // (The last row's user key again, an older version: shared whole.)
            if (!DER && us & F_DERIVED != 0) || (vf == 0 && !derived) || shared >= klen {
                p = at;
                break;
            }
            // (The entry's user key's own bytes: all it stores at the block's version, else
            // all but its version's 8.)
            let ukn = match us & F_TS {
                0 if unshared >= 8 && !u64::from_be_bytes(b[p + unshared - 8..p + unshared].try_into().unwrap()) <= ts => unshared - 8,
                0 => {
                    p = at;
                    break;
                }
                _ if own => unshared,
                _ => {
                    p = at;
                    break;
                }
            };
            let len = if derived { 0 } else { vf - 1 };
            let suffix = &b[p..p + ukn];
            // (At a restart, the key is stored whole: the last row's again is an older version.)
            let again = shared == 0
                && match short {
                    true => kb[..klen] == *suffix,
                    false => batch.last_key() == Some(suffix),
                };
            let nk = shared + ukn;
            if again || (!COL && !derived && resolve && super::toast::has_external(&b[v..v + len])) || (derived && (nk < 4 || vf > nk)) {
                p = at;
                break;
            }
            if short && nk <= KEY {
                move_key(&mut kb, shared, b, p, ukn);
                // (Sharing up to `d` exactly, the key's byte there decides, unless equal.)
                let mut hit = false;
                if STOP
                    && let Some((w, sl, d)) = &mut stop
                    && shared <= *d
                    && !(shared == *d && kb[shared] < w[shared])
                {
                    match below_at(&kb, w, nk.min(*sl)) {
                        Some(i) => *d = i,
                        None => hit = true,
                    }
                }
                if hit {
                    // (At or past the stop: `ov`'s entries up to the one the run is on.)
                    let took = match ov.as_deref_mut() {
                        Some(o) => {
                            // (A column block's rows pushed so far noted, before the list's rows
                            // go in after them: theirs are made rows.)
                            if COL && n > seg_n0 {
                                lazy.as_deref_mut().expect("a column block's rows").note(batch, n - seg_n0, seg_row);
                            }
                            let ever = if ukn == unshared { self.ts } else { b[p + ukn..p + unshared].try_into().unwrap() };
                            let t = o.take(&kb, nk, ever, batch, &mut n, max, &mut rver, &mut stop);
                            // (The block's next row pushed: this entry's, or the one after a
                            // passed entry.)
                            if COL {
                                seg_n0 = n;
                                seg_row = i as u32 + matches!(t, Took::Skip) as u32;
                            }
                            // (The list's next entry past the block: no stop for the rest of it.)
                            if let Some((w, sl, _)) = &stop
                                && self.last_key().is_some_and(|l| short_cmp(user_key(l), &w[..*sl]).is_lt())
                            {
                                stop = None;
                            }
                            t
                        }
                        None => Took::Stop,
                    };
                    match took {
                        Took::Stop => {
                            p = at;
                            break;
                        }
                        // (An older version of a row taken from `ov`: passed.)
                        Took::Skip => {
                            ver = if ukn == unshared { self.ts } else { b[p + ukn..p + unshared].try_into().unwrap() };
                            p += unshared;
                            v += len;
                            klen = nk;
                            i += 1;
                            continue;
                        }
                        Took::Row if n >= max => {
                            p = at;
                            break;
                        }
                        Took::Row => {}
                    }
                }
                match derived {
                    false => batch.push_key::<KEY>(kb[..KEY].try_into().unwrap(), nk, buf, v, len),
                    true => batch.push_key_derived::<KEY>(kb[..KEY].try_into().unwrap(), nk, vf),
                }
                #[cfg(test)]
                DERIVED_RUN.fetch_add(derived as u64, std::sync::atomic::Ordering::Relaxed);
            } else {
                // (A long key against `stop`: left to the caller's merge.)
                if STOP {
                    p = at;
                    break;
                }
                match derived {
                    false => batch.push_shared(shared, suffix, buf, v, len),
                    true => batch.push_shared_derived(shared, suffix, vf),
                }
                #[cfg(test)]
                DERIVED_RUN.fetch_add(derived as u64, std::sync::atomic::Ordering::Relaxed);
                short = nk <= KEY;
                if short {
                    kb[..nk].copy_from_slice(batch.last_key().expect("a row"));
                }
            }
            ver = if ukn == unshared { self.ts } else { b[p + ukn..p + unshared].try_into().unwrap() };
            rver = ver;
            p += unshared;
            v += len;
            klen = nk;
            n += 1;
            i += 1;
        }
        if COL && n > seg_n0 {
            lazy.expect("a column block's rows").note(batch, n - seg_n0, seg_row);
        }
        if i > pos.i + 1 {
            // (On the entry stopped at: its key from the last one taken or passed, and its
            // version.)
            pos.key.clear();
            match short {
                true => pos.key.extend_from_slice(&kb[..klen]),
                false => pos.key.extend_from_slice(batch.last_key().expect("a row")),
            }
            pos.key.extend_from_slice(&ver);
            (pos.i, pos.next, pos.vnext) = (i - 1, p as u32, v as u32);
        }
        self.step(pos);
        (n, !u64::from_be_bytes(rver))
    }

    /// The buffer its entries and values are in.
    pub fn bytes(&self) -> &Bytes {
        &self.data
    }
}

/// A run's stop (`Block::run_rows_to`) at `s`: `s` in a buffer as the keys are, its length, and
/// where the key made last (`kb`'s first `klen` bytes, when known) first differs from it, below
/// it there (`usize::MAX`: not known, every key compared).
#[inline]
fn stop_at(s: &[u8], kb: &[u8; ZK], klen: Option<usize>) -> ([u8; ZK], usize, usize) {
    let mut w = [0u8; ZK];
    let n = s.len().min(ZK);
    w[..n].copy_from_slice(&s[..n]);
    stop_in(&w, s.len(), kb, klen)
}

/// `stop_at` of a stop already in a buffer (`w`, its first `sl` bytes).
#[inline(always)]
fn stop_in(w: &[u8; ZK], sl: usize, kb: &[u8; ZK], klen: Option<usize>) -> ([u8; ZK], usize, usize) {
    let d = klen.and_then(|k| below_at(kb, w, k.min(sl)));
    (*w, sl, d.unwrap_or(usize::MAX))
}

/// The place of user key `u` among `batch`'s rows from `lo` on (they are in key order, the ones
/// before `lo` below it), and whether a row of it is there (`Sides::apply_keyed`; `apply` has
/// its own copy, its loop as it was). First where it is when the rows'
/// keys are numbers one after another, as a table's row ids mostly are: as far past row `lo` as
/// its key's last 8 bytes are past that row's. Else looked for.
#[inline(always)]
fn place(batch: &super::batch::RowBatch, lo: usize, u: &[u8]) -> (usize, bool) {
    let ul = u.len();
    let at = if lo < batch.len() { batch.key(lo) } else { &[] };
    if ul >= 8 && at.len() == ul {
        let tail = |x: &[u8]| u64::from_be_bytes(x[ul - 8..ul].try_into().unwrap());
        let g = lo.saturating_add(tail(u).wrapping_sub(tail(at)) as usize);
        if g < batch.len() && short_eq(batch.key(g), u) {
            return (g, true);
        }
    }
    let (mut j, mut hi) = (lo, batch.len());
    while j < hi {
        let mid = (j + hi) / 2;
        if short_cmp(batch.key(mid), u).is_lt() {
            j = mid + 1;
        } else {
            hi = mid;
        }
    }
    (j, j < batch.len() && short_eq(batch.key(j), u))
}

/// What `Block::run_wanted` did: the rows it pushed, and whether no key from where it stopped on
/// is wanted (the scan is done).
pub(crate) struct Wanted {
    pub rows: usize,
    pub done: bool,
}

/// What `Ov::take` did at a run's stop.
pub(crate) enum Took {
    /// The run ends before the entry it is on.
    Stop,
    /// The entry is an older version of a row taken or passed: passed.
    Skip,
    /// The entry comes before the next stop: taken as a row.
    Row,
}

/// Where a run of the oldest source's block takes the other sources' entries from in its loop
/// (`Block::run_rows`' `ov`): a list of them (`Overlay`). (The sources a scan reads where they
/// are go another way: `Sides`, `Block::run_patched`.)
pub(crate) trait Ov {
    /// Where a run stops next (in a buffer, its length; None: nowhere in the block).
    fn stop_w(&self) -> Option<(&[u8; ZK], usize)>;

    /// `stop_w` as a key.
    fn stop(&self) -> Option<&[u8]> {
        self.stop_w().map(|(w, n)| &w[..n])
    }

    /// At a run's stop, the run on an entry (its user key `kb[..nk]`, its version `ever` as
    /// stored) at or past it: the entries before that one taken (a version at or before the
    /// snapshot of a key after the last row pushed: pushed, else passed), `n` counting rows up
    /// to `max`, `stop` set to the next stop. `Skip`: the run's entry is an older version of the
    /// row last taken or passed; `Row`: it comes first; `Stop`: neither (past the limit, an
    /// entry a run doesn't take, or `max` rows).
    #[allow(clippy::too_many_arguments)]
    fn take(&mut self, kb: &[u8; ZK], nk: usize, ever: [u8; 8], batch: &mut super::batch::RowBatch, n: &mut usize, max: usize, rver: &mut [u8; 8], stop: &mut Option<([u8; ZK], usize, usize)>) -> Took;
}

impl Ov for Overlay {
    #[inline]
    fn stop_w(&self) -> Option<(&[u8; ZK], usize)> {
        Overlay::stop_w(self)
    }

    #[inline(always)]
    fn take(&mut self, kb: &[u8; ZK], nk: usize, ever: [u8; 8], batch: &mut super::batch::RowBatch, n: &mut usize, max: usize, rver: &mut [u8; 8], stop: &mut Option<([u8; ZK], usize, usize)>) -> Took {
        Overlay::take(self, kb, nk, ever, batch, n, max, rver, stop)
    }
}

/// No list (`Ov` of none): the type of a column block's runs that take no other source's entries
/// (`Block::run_rows_col`, `run_rows_col_to`). It has no value, so their `ov` is always None and
/// the code that takes a list's entries isn't in them: they stay as they were before a column
/// run could take a list (`run_rows_col_ov`).
pub(crate) enum NoOv {}

impl Ov for NoOv {
    fn stop_w(&self) -> Option<(&[u8; ZK], usize)> {
        match *self {}
    }

    fn take(&mut self, _: &[u8; ZK], _: usize, _: [u8; 8], _: &mut super::batch::RowBatch, _: &mut usize, _: usize, _: &mut [u8; 8], _: &mut Option<([u8; ZK], usize, usize)>) -> Took {
        match *self {}
    }
}

/// `k` in a key buffer (`ZK` bytes at most).
#[inline(always)]
fn key_buf(k: &[u8]) -> [u8; ZK] {
    let mut w = [0u8; ZK];
    w[..k.len()].copy_from_slice(k);
    w
}

/// The most other sources a run reads where they are (`Sides`).
pub const SIDES_MAX: usize = 6;

/// An entry a memtable's cursor has read ahead (`Cursor::Mem`'s buffer): where its storage key is
/// among the buffer's key bytes, and its value (None: a deletion).
pub struct MemEnt {
    pub key_at: u32,
    pub key_len: u32,
    pub value: Option<Bytes>,
}

/// A memtable's buffered entries as one of a run's other sources (`Sides`): the entry it is on,
/// its key in a buffer as a block's side has it.
struct MemSide<'a> {
    keys: &'a [u8],
    ents: &'a [MemEnt],
    at: usize,
    k: [u8; ZK],
    klen: usize,
    /// On an entry whose key is too long for `k` (`k` still the entry before's): ended here.
    stuck: bool,
}

impl MemSide<'_> {
    /// `k` the key of entry `at`: false past the entries, or when its key is too long (`stuck`).
    #[inline(always)]
    fn load(&mut self) -> bool {
        let Some(e) = self.ents.get(self.at) else { return false };
        let (from, n) = (e.key_at as usize, e.key_len as usize);
        if !(8..=KEY + 8).contains(&n) {
            self.stuck = true;
            return false;
        }
        // (A fixed copy where the buffer has the bytes: no call for 25 of them.)
        match self.keys.get(from..from + KEY + 8) {
            Some(w) => self.k[..KEY + 8].copy_from_slice(w),
            None => self.k[..n].copy_from_slice(&self.keys[from..from + n]),
        }
        self.klen = n;
        true
    }
}

enum SideSrc<'a> {
    File(ZipSide<'a>),
    Mem(MemSide<'a>),
}

struct SideS<'a> {
    src: SideSrc<'a>,
    /// On an entry a run may take: one it has, at or below the limit.
    live: bool,
}

impl SideS<'_> {
    /// The key of the entry it is on (its buffer, the key's length).
    #[inline(always)]
    fn key(&self) -> (&[u8; ZK], usize) {
        match &self.src {
            SideSrc::File(z) => (&z.k, z.klen),
            SideSrc::Mem(m) => (&m.k, m.klen),
        }
    }
}

/// Where a run left one of its other sources (`Sides::left`): a file's block position (None: not
/// moved), or how many of a memtable's buffered entries it took or passed.
pub enum SideLeft {
    File(Option<ZipLeft>),
    Mem(usize),
}

/// A block position a `ZipSide` moved to (`ZipSide::left`), apart from the side and its block.
pub struct ZipLeft {
    i: usize,
    at: usize,
    vat: usize,
    k: [u8; ZK],
    klen: usize,
}

impl ZipLeft {
    /// `pos` on the entry of `blk` (the side's block), as `Block::step` would have left it.
    pub fn put(&self, blk: &Block, pos: &mut BlockPos) {
        if self.i >= blk.len {
            pos.i = blk.len;
            return;
        }
        // (As `ZipSide::hand_back`.)
        pos.key.clear();
        pos.key.extend_from_slice(&self.k[..self.klen]);
        (pos.next, pos.vnext, pos.i) = (self.at as u32, self.vat as u32, self.i);
        blk.read(pos);
    }
}

/// The other sources of the runs of the oldest source's blocks (`Block::run_patched`), each read
/// where it is, any number up to `SIDES_MAX`: files' blocks (`ZipSide`) and memtables' buffered
/// entries, newer versions of a few of the oldest source's rows, or rows it doesn't hold. Their
/// entries come smallest key first, the smallest picked again only when the source it came from
/// moves; nothing is copied into a list, no source read twice. Past what the sources have at
/// hand the runs stop at the limit: the scan's end, or the smallest last key of a source that
/// goes on past its block or buffer (that entry itself is taken). An entry a run doesn't take
/// (a deletion, a derived value, an out-of-line value under `resolve`, a key too long for a
/// buffer) ends the runs, for the merge to read it.
pub struct Sides<'a> {
    s: smallvec::SmallVec<[SideS<'a>; SIDES_MAX]>,
    /// The live source with the smallest key (`s.len()`: none).
    cur: usize,
    ts: u64,
    resolve: bool,
    limit: [u8; ZK],
    limit_len: usize,
    limited: bool,
    /// An entry equal to the limit is taken (a source's last one at hand).
    limit_taken: bool,
    /// The user key of the entry put in last (`apply`): its later entries are older versions.
    done: [u8; ZK],
    done_len: usize,
    /// The newest version the oldest source's file holds (`SstMeta::max_ts`): a version of one
    /// of its rows from another source is newer only when past it.
    pub base_max: u64,
    /// The version of the batch's last row.
    pub last: u64,
    /// `apply` took rows back out of the batch and moved the block's position back (`undo`).
    pub undone: bool,
    /// Entries taken or passed.
    pub taken: u32,
}

impl<'a> Sides<'a> {
    /// For a scan at `ts` up to `end` (None: unbounded), no source yet. None: `end` is too long
    /// for a buffer.
    pub fn new(ts: u64, resolve: bool, end: Option<&[u8]>) -> Option<Sides<'a>> {
        let mut x = Sides { s: smallvec::SmallVec::new(), cur: 0, ts, resolve, limit: [0; ZK], limit_len: 0, limited: false, limit_taken: false, done: [0; ZK], done_len: usize::MAX, base_max: u64::MAX, last: 0, undone: false, taken: 0 };
        if let Some(e) = end {
            if e.len() + 8 > ZK {
                return None;
            }
            (x.limit, x.limit_len, x.limited) = (key_buf(e), e.len() + 8, true);
        }
        Some(x)
    }

    /// A source's entries at hand end at `k`, its last one, and the source goes on: the limit,
    /// when below the one so far. False: too long for a buffer.
    fn horizon(&mut self, k: &[u8]) -> bool {
        if k.len() > ZK {
            return false;
        }
        let w = key_buf(k);
        if !self.limited || cmp_versions(&w, k.len(), &self.limit, self.limit_len).is_lt() {
            (self.limit, self.limit_len, self.limited, self.limit_taken) = (w, k.len(), true, true);
        }
        true
    }

    /// One more source: a file's block from `pos`'s entry on (`buf`: the batch's index of its
    /// bytes, `RowBatch::buf_index`), its file going on past the block (`more`) or not. False:
    /// not one a run reads (too many, a block of derived values, a key too long).
    pub fn file(&mut self, blk: &'a Block, pos: &BlockPos, buf: u32, more: bool) -> bool {
        if self.s.len() >= SIDES_MAX || blk.derived {
            return false;
        }
        let Some(z) = ZipSide::new(blk, pos, buf) else { return false };
        if more && !blk.last_key().is_some_and(|l| self.horizon(l)) {
            return false;
        }
        self.s.push(SideS { src: SideSrc::File(z), live: false });
        true
    }

    /// One more source: a memtable's buffered entries `ents` (their keys in `keys`), the
    /// memtable holding more of the range past them (`more`) or not. False: as `file`.
    pub fn mem(&mut self, keys: &'a [u8], ents: &'a [MemEnt], more: bool) -> bool {
        if self.s.len() >= SIDES_MAX {
            return false;
        }
        let mut m = MemSide { keys, ents, at: 0, k: [0; ZK], klen: 0, stuck: false };
        if !m.load() {
            return false;
        }
        if more {
            let Some(e) = ents.last() else { return false };
            if !self.horizon(&keys[e.key_at as usize..][..e.key_len as usize]) {
                return false;
            }
        }
        self.s.push(SideS { src: SideSrc::Mem(m), live: false });
        true
    }

    /// With every source in: which of them is on an entry a run may take, and the first stop.
    pub fn start(&mut self) {
        for j in 0..self.s.len() {
            let live = {
                let (k, kl) = self.s[j].key();
                self.within(k, kl)
            };
            self.s[j].live = live;
        }
        self.pick();
    }

    /// Where each source was left, in the order they were added.
    pub fn left(&self) -> smallvec::SmallVec<[SideLeft; SIDES_MAX]> {
        self.s
            .iter()
            .map(|x| match &x.src {
                SideSrc::File(z) => SideLeft::File(z.left()),
                SideSrc::Mem(m) => SideLeft::Mem(m.at),
            })
            .collect()
    }

    /// Whether key `k` is one a run may take: below the limit, or the limit itself when that is
    /// a source's last entry.
    #[inline(always)]
    fn within(&self, k: &[u8; ZK], kl: usize) -> bool {
        !self.limited
            || match cmp_versions(k, kl, &self.limit, self.limit_len) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => self.limit_taken,
                std::cmp::Ordering::Greater => false,
            }
    }

    /// `cur`: the live source with the smallest key. (Two sources never hold the same storage
    /// key: a commit's entries are in one.)
    #[inline(always)]
    fn pick(&mut self) {
        let n = self.s.len();
        if n == 1 {
            self.cur = if self.s[0].live { 0 } else { 1 };
            return;
        }
        let mut m = n;
        for j in 0..n {
            if !self.s[j].live {
                continue;
            }
            if m == n {
                m = j;
                continue;
            }
            let ((a, an), (b, bn)) = (self.s[j].key(), self.s[m].key());
            if cmp_versions(a, an, b, bn).is_lt() {
                m = j;
            }
        }
        self.cur = m;
    }

    /// The source the smallest key is on moves to its next entry, and the smallest key is picked
    /// again. True: it came to a key too long for its buffer (`stuck`).
    #[inline(always)]
    fn advance(&mut self) -> bool {
        let j = self.cur;
        let (moved, stuck) = match &mut self.s[j].src {
            SideSrc::File(z) => (z.step(), z.stuck),
            SideSrc::Mem(m) => {
                m.at += 1;
                (m.load(), m.stuck)
            }
        };
        self.taken += 1;
        if stuck {
            self.stuck(j);
        } else {
            let live = moved && {
                let (k, kl) = self.s[j].key();
                self.within(k, kl)
            };
            self.s[j].live = live;
        }
        self.pick();
        stuck
    }

    /// Source `j` came to a key too long for its buffer (which still holds the entry before's,
    /// taken already): the runs stop at that key, the limit when below the one so far.
    #[cold]
    #[inline(never)]
    fn stuck(&mut self, j: usize) {
        let (k, kl) = {
            let (k, kl) = self.s[j].key();
            (*k, kl)
        };
        if !self.limited || cmp_versions(&k, kl, &self.limit, self.limit_len).is_le() {
            (self.limit, self.limit_len, self.limited, self.limit_taken) = (k, kl, true, false);
        }
        self.s[j].live = false;
        for i in 0..self.s.len() {
            if self.s[i].live {
                let live = {
                    let (k, kl) = self.s[i].key();
                    self.within(k, kl)
                };
                self.s[i].live = live;
            }
        }
    }
}

impl Sides<'_> {
    /// The limit, when it falls in `blk` (at or before its last key): the block's run stops there.
    #[inline(always)]
    pub(crate) fn limit_in(&self, blk: &Block) -> Option<&[u8]> {
        let l = &self.limit[..self.limit_len];
        (self.limited && blk.last_key().is_some_and(|k| order::cmp(l, k).is_le())).then_some(user_key(l))
    }

    /// Whether storage key `k` is before the limit (a row of the oldest source a run may take).
    #[inline(always)]
    pub fn before_limit(&self, k: &[u8]) -> bool {
        !self.limited || order::cmp(k, &self.limit[..self.limit_len]).is_lt()
    }

    /// The other sources' entries up to the batch's last row put in among the rows from `r0` on
    /// (a block's, pushed since its run began, in key order), each source left past them: of
    /// each key the newest version at or before the snapshot, the others passed. A version of
    /// a row there replaces its value (it is newer: past every version of the oldest source's
    /// file, `base_max`); a row of a key not there goes in at its place, while the batch holds
    /// fewer than `cap` rows. An entry that can't be put in so (a deletion, a derived value,
    /// an out-of-line value under `resolve`, no room, a version not known to be newer) ends
    /// it: `undo`.
    #[inline(always)]
    fn apply(&mut self, blk: &Block, pos: &mut BlockPos, batch: &mut super::batch::RowBatch, r0: usize, cap: usize) {
        let mut lo = r0;
        loop {
            let Some(x) = self.s.get(self.cur) else { return };
            let (k, kl) = x.key();
            let (k, ul) = (*k, kl - 8);
            // (Past the last row pushed: for the rows after it.)
            if batch.last_key().is_none_or(|l| short_cmp(&k[..ul], l).is_gt()) {
                return;
            }
            let ver = !u64::from_be_bytes(k[ul..kl].try_into().unwrap());
            // (A version the snapshot doesn't see, or an older one of the key taken last.)
            let done = self.done_len == ul && cmp_words(&k, &self.done, ul).is_eq();
            if ver > self.ts || done {
                if self.advance() {
                    return self.undo_past(blk, pos, batch, lo, &k[..ul], !done);
                }
                continue;
            }
            let val = match &x.src {
                SideSrc::File(z) => (z.vlen != TOMBSTONE && z.vlen != DERIVED && !(self.resolve && super::toast::has_external(&z.blk.data[z.vat..z.vat + z.vlen as usize]))).then_some((z.buf, z.vat, z.vlen as usize)),
                SideSrc::Mem(m) => match &m.ents[m.at].value {
                    Some(v) if !(self.resolve && super::toast::has_external(v)) => Some((batch.buf_index(v), 0, v.len())),
                    _ => None,
                },
            };
            // (Its place among the rows: they are in key order, the ones before `lo` below it.
            // First where it is when the rows' keys are numbers one after another, as a table's
            // row ids mostly are: as far past row `lo` as its key's last 8 bytes are past that
            // row's. Else looked for.)
            let u = &k[..ul];
            let at = if lo < batch.len() { batch.key(lo) } else { &[] };
            let mut j = usize::MAX;
            if ul >= 8 && at.len() == ul {
                let tail = |x: &[u8]| u64::from_be_bytes(x[ul - 8..ul].try_into().unwrap());
                let g = lo.saturating_add(tail(u).wrapping_sub(tail(at)) as usize);
                if g < batch.len() && short_eq(batch.key(g), u) {
                    j = g;
                }
            }
            let found = j != usize::MAX;
            if !found {
                let mut hi = batch.len();
                j = lo;
                while j < hi {
                    let mid = (j + hi) / 2;
                    if short_cmp(batch.key(mid), u).is_lt() {
                        j = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
            }
            let found = found || (j < batch.len() && short_eq(batch.key(j), u));
            match (val, found) {
                (Some((buf, off, len)), true) if ver > self.base_max => batch.set_value(j, buf, off, len),
                (Some((buf, off, len)), false) if batch.len() < cap => batch.insert_at(j, u, buf, off, len),
                _ => return self.undo(blk, pos, batch, j, u),
            }
            if j + 1 == batch.len() {
                self.last = ver;
            }
            lo = j + 1;
            (self.done, self.done_len) = (k, ul);
            if self.advance() {
                return self.undo_past(blk, pos, batch, lo, &k[..ul], false);
            }
        }
    }

    /// `apply` for a reader that wants the rows of some keys alone (`Scan::fill_keyed_sides`): the
    /// rows from `r0` on are the wanted keys' of a block walked (`Block::run_wanted`), and the
    /// other sources' entries put in among them are those of the block's keys walked: up to
    /// `upto`'s user key (with it when `upto.1`: the block walked to its end), each source left
    /// past them. An entry of a key `want` doesn't want is passed; of a wanted key, as `apply`
    /// puts one in, a deletion of a row there or an entry it can't put in ending it (`undo`).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_keyed(
        &mut self,
        blk: &Block,
        pos: &mut BlockPos,
        batch: &mut super::batch::RowBatch,
        r0: usize,
        cap: usize,
        upto: (&[u8], bool),
        want: &mut dyn super::batch::WantKeys,
        wanted: &mut Vec<u8>,
    ) {
        let mut lo = r0;
        loop {
            let Some(x) = self.s.get(self.cur) else { return };
            let (k, kl) = x.key();
            let (k, ul) = (*k, kl - 8);
            // (Past the keys walked: for the block's rows after them.)
            match short_cmp(&k[..ul], upto.0) {
                std::cmp::Ordering::Greater => return,
                std::cmp::Ordering::Equal if !upto.1 => return,
                _ => {}
            }
            let ver = !u64::from_be_bytes(k[ul..kl].try_into().unwrap());
            let done = self.done_len == ul && cmp_words(&k, &self.done, ul).is_eq();
            // (A version the snapshot doesn't see, an older one of the key taken last, or a
            // key not wanted: passed.)
            let pass = ver > self.ts || done || want.next(&k[..ul], wanted) != Some(true) || wanted.as_slice() != &k[..ul];
            if pass {
                if self.advance() {
                    return self.undo_past(blk, pos, batch, lo, &k[..ul], !done);
                }
                continue;
            }
            let val = match &x.src {
                SideSrc::File(z) => (z.vlen != TOMBSTONE && z.vlen != DERIVED && !(self.resolve && super::toast::has_external(&z.blk.data[z.vat..z.vat + z.vlen as usize]))).then_some((z.buf, z.vat, z.vlen as usize)),
                SideSrc::Mem(m) => match &m.ents[m.at].value {
                    Some(v) if !(self.resolve && super::toast::has_external(v)) => Some((batch.buf_index(v), 0, v.len())),
                    _ => None,
                },
            };
            let u = &k[..ul];
            let (j, found) = place(batch, lo, u);
            match (val, found) {
                (Some((buf, off, len)), true) if ver > self.base_max => batch.set_value(j, buf, off, len),
                // (A row of a key the walk found none of, when past every version the table's
                // file holds: one it holds may be a newer deletion.)
                (Some((buf, off, len)), false) if batch.len() < cap && ver > self.base_max => batch.insert_at(j, u, buf, off, len),
                // (The deletion of a key the walk found no row of: nothing to take out.)
                (None, false) if matches!(&x.src, SideSrc::File(z) if z.vlen == TOMBSTONE) || matches!(&x.src, SideSrc::Mem(m) if m.ents[m.at].value.is_none()) => {}
                _ => return self.undo(blk, pos, batch, j, u),
            }
            lo = j;
            (self.done, self.done_len) = (k, ul);
            if self.advance() {
                return self.undo_past(blk, pos, batch, lo, &k[..ul], false);
            }
        }
    }

    /// An entry `apply` can't put in, its place row `j`: the rows from there on are taken back
    /// out of the batch (rows of the block alone: the other sources' entries so far were below
    /// it) and the block's position goes back to the first entry at or past its key `u`. The
    /// run ends there (`undone`), for the merge to read the entry.
    #[cold]
    #[inline(never)]
    fn undo(&mut self, blk: &Block, pos: &mut BlockPos, batch: &mut super::batch::RowBatch, j: usize, u: &[u8]) {
        batch.truncate(j);
        blk.seek_user(u, pos);
        self.undone = true;
    }

    /// A source came to a key too long for its buffer, past its entry of key `u` (taken or
    /// passed last): that entry can't be compared with the rows, which were pushed before it
    /// was met. The rows past `u` are taken back out of the batch (from row `lo` on; the
    /// block's alone: every entry so far was at or below `u`), and `u`'s own row too (`whole`)
    /// when no version of it was taken yet (the entry passed was one the snapshot doesn't see:
    /// another source may hold the one it does). The block's position goes back to the first
    /// entry not kept: the run ends there (`undone`), for the merge to read the rest.
    #[cold]
    #[inline(never)]
    fn undo_past(&mut self, blk: &Block, pos: &mut BlockPos, batch: &mut super::batch::RowBatch, lo: usize, u: &[u8], whole: bool) {
        let (mut j, mut hi) = (lo.min(batch.len()), batch.len());
        while j < hi {
            let mid = (j + hi) / 2;
            let o = short_cmp(batch.key(mid), u);
            if o.is_lt() || (!whole && o.is_eq()) {
                j = mid + 1;
            } else {
                hi = mid;
            }
        }
        batch.truncate(j);
        let mut to = u.to_vec();
        if !whole {
            to.push(0);
        }
        blk.seek_user(&to, pos);
        self.undone = true;
    }
}

/// The other sources' entries the runs of the oldest source's blocks take in their loop
/// (`Block::run_rows`): those of a merge's other sources from their heads on, as far as each has
/// them at hand, in key order (`Scan::gather` reads them without moving the sources;
/// `Scan::ungather` moves each past those taken or passed once the runs end). Each is a row version (no deletion) of a short key, in a
/// buffer as a run's keys are; one newer than the snapshot is passed. Past them the run stops
/// at `limit` (where a source's entries not read begin, or the scan's end), if any.
pub struct Overlay {
    ents: Vec<OvEnt>,
    /// Where each source's entries (in key order) begin in `ents`, and a buffer they're merged
    /// in.
    runs: Vec<u32>,
    merged: Vec<OvEnt>,
    limit: [u8; ZK],
    limit_len: usize,
    limited: bool,
    /// The next entry not taken or passed.
    pub at: usize,
}

impl Default for Overlay {
    fn default() -> Overlay {
        Overlay { ents: Vec::with_capacity(32), runs: Vec::new(), merged: Vec::new(), limit: [0; ZK], limit_len: 0, limited: false, at: 0 }
    }
}

#[derive(Clone, Copy)]
struct OvEnt {
    key: [u8; ZK],
    klen: u8,
    /// A version at or before the snapshot.
    vis: bool,
    /// The source it is the head of or after (the caller's).
    src: u16,
    buf: u32,
    off: u32,
    len: u32,
}

/// A key against a limit in a buffer (its first `n` bytes).
#[inline(always)]
fn sst_cmp_limit(k: &[u8], w: &[u8; ZK], n: usize) -> std::cmp::Ordering {
    order::cmp(k, &w[..n])
}

/// Two keys in buffers, as `cmp` of their first `an` and `bn` bytes.
#[inline(always)]
fn cmp_versions(a: &[u8; ZK], an: usize, b: &[u8; ZK], bn: usize) -> std::cmp::Ordering {
    if an == bn { cmp_words(a, b, an) } else { order::cmp(&a[..an], &b[..bn]) }
}

#[inline(always)]
fn cmp_keys(a: &[u8; ZK], an: usize, b: &[u8; ZK], bn: usize) -> std::cmp::Ordering {
    cmp_words(a, b, an.min(bn)).then(an.cmp(&bn))
}

impl Overlay {
    pub fn clear(&mut self) {
        self.ents.clear();
        self.runs.clear();
        self.limited = false;
        self.at = 0;
    }

    pub fn len(&self) -> usize {
        self.ents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ents.is_empty()
    }

    /// Whether a storage key can go in (at most `KEY` bytes of user key).
    pub fn fits(key: &[u8]) -> bool {
        key.len() >= 8 && key.len() - 8 <= KEY
    }

    /// The entries pushed next are another source's (in key order).
    pub fn next_source(&mut self) {
        self.runs.push(self.ents.len() as u32);
    }

    /// Entry `key` of source `src` (`fits`), its value `batch`'s buffer `buf` at `off`, `len`
    /// bytes, visible to the snapshot or not.
    pub fn push(&mut self, key: &[u8], src: usize, buf: u32, off: usize, len: usize, vis: bool) {
        let mut k = [0u8; ZK];
        k[..key.len()].copy_from_slice(key);
        self.ents.push(OvEnt { key: k, klen: key.len() as u8, vis, src: src as u16, buf, off: off as u32, len: len as u32 });
    }

    /// The source of entry `j`.
    pub fn src(&self, j: usize) -> usize {
        self.ents[j].src as usize
    }

    /// The first stop after clearing an overlay, before all versions
    /// of the exclusive upper bound. Write directly into its key buffer.
    pub fn limit_at_user(&mut self, k: &[u8]) -> bool {
        debug_assert!(!self.limited);
        if k.len() > ZK - 8 {
            return false;
        }
        self.limit = [0; ZK];
        self.limit[..k.len()].copy_from_slice(k);
        self.limit_len = k.len() + 8;
        self.limited = true;
        true
    }

    /// A run stops at `k` (a source's first entry not read, or the scan's end) once past the
    /// entries below it, when below the limit set: those at or past it are left out. False: a
    /// key too long to be a stop (no list then).
    pub fn limit_at(&mut self, k: &[u8]) -> bool {
        if k.len() > ZK {
            return false;
        }
        let mut w = [0u8; ZK];
        w[..k.len()].copy_from_slice(k);
        if !self.limited || cmp_versions(&w, k.len(), &self.limit, self.limit_len).is_lt() {
            (self.limit, self.limit_len, self.limited) = (w, k.len(), true);
        }
        true
    }

    /// Whether `k` is at or past the limit set (its entries would be left out).
    pub fn past_limit(&self, k: &[u8]) -> bool {
        self.limited && sst_cmp_limit(k, &self.limit, self.limit_len).is_ge()
    }

    /// The entries in key order (each source's, `next_source`, merged), those at or past the
    /// limit left out.
    pub fn finish(&mut self) {
        let ord = |a: &OvEnt, b: &OvEnt| cmp_versions(&a.key, a.klen as usize, &b.key, b.klen as usize);
        // (The sources with entries, each from where it's at to where the next begins.)
        let n = self.ents.len() as u32;
        let mut at: smallvec::SmallVec<[(u32, u32); 8]> = smallvec::SmallVec::new();
        for (r, &st) in self.runs.iter().enumerate() {
            let en = self.runs.get(r + 1).copied().unwrap_or(n);
            if st < en {
                at.push((st, en));
            }
        }
        if at.len() > 1 {
            self.merged.clear();
            loop {
                let mut m = usize::MAX;
                for (r, &(st, en)) in at.iter().enumerate() {
                    if st < en && (m == usize::MAX || ord(&self.ents[st as usize], &self.ents[at[m].0 as usize]).is_lt()) {
                        m = r;
                    }
                }
                if m == usize::MAX {
                    break;
                }
                self.merged.push(self.ents[at[m].0 as usize]);
                at[m].0 += 1;
            }
            std::mem::swap(&mut self.ents, &mut self.merged);
        }
        debug_assert!(self.ents.is_sorted_by(|a, b| ord(a, b).is_lt()));
        if self.limited {
            let (lim, ll) = (&self.limit, self.limit_len);
            let n = self.ents.partition_point(|e| cmp_versions(&e.key, e.klen as usize, lim, ll).is_lt());
            self.ents.truncate(n);
        }
    }

    /// Where a run stops next: the next entry, past them the limit (in a buffer, its length).
    #[inline]
    fn stop_w(&self) -> Option<(&[u8; ZK], usize)> {
        match self.ents.get(self.at) {
            Some(e) => Some((&e.key, e.klen as usize)),
            None => self.limited.then_some((&self.limit, self.limit_len)),
        }
    }

    /// `stop_w` as a key.
    pub fn stop(&self) -> Option<&[u8]> {
        self.stop_w().map(|(w, n)| &w[..n])
    }

    /// At a run's stop, the run on an entry (its user key `kb[..nk]`, its version `ever` as
    /// stored) at or past it: the entries before that one taken (a version at or before the
    /// snapshot of a key after the last row pushed: pushed, else passed), `n` counting rows up
    /// to `max`, `stop` set to the next stop. `Skip`: the run's entry is an older version of the
    /// row last taken or passed; `Row`: it comes first; `Stop`: neither (past the limit, or
    /// `max` rows).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn take(
        &mut self,
        kb: &[u8; ZK],
        nk: usize,
        ever: [u8; 8],
        batch: &mut super::batch::RowBatch,
        n: &mut usize,
        max: usize,
        rver: &mut [u8; 8],
        stop: &mut Option<([u8; ZK], usize, usize)>,
    ) -> Took {
        loop {
            let Some(e) = self.ents.get(self.at) else { return Took::Stop };
            let kl = e.klen as usize;
            let ul = kl - 8;
            let ver: [u8; 8] = e.key[ul..kl].try_into().unwrap();
            if nk < ul && cmp_words(kb, &e.key, nk).is_eq() {
                return Took::Row;
            }
            let same = nk == ul && cmp_words(kb, &e.key, nk).is_eq();
            // (A newer version of the key than the entry's, as when the run's block is newer
            // than a source of the list: the run's entry first, the entry passed after it.)
            if same && ever < ver {
                if let Some((_, _, d)) = stop {
                    *d = usize::MAX;
                }
                return Took::Row;
            }
            if e.vis && batch.last_key().is_none_or(|l| !short_eq(l, &e.key[..ul])) {
                if *n >= max {
                    return Took::Stop;
                }
                batch.push_key::<KEY>(e.key[..KEY].try_into().unwrap(), ul, e.buf, e.off as usize, e.len as usize);
                *n += 1;
                *rver = ver;
            }
            let skip = e.vis && same;
            self.at += 1;
            *stop = self.stop_w().map(|(w, sl)| stop_in(w, sl - 8, kb, None));
            if skip {
                return Took::Skip;
            }
            let Some((w, sl, d)) = stop else { return Took::Row };
            if let Some(i) = below_at(kb, w, nk.min(*sl)) {
                *d = i;
                return Took::Row;
            }
        }
    }
}

/// A key `zip_rows` makes in a buffer of its own: up to `KEY` bytes of user key and its version,
/// with room for a 16-byte move past them.
const ZK: usize = KEY + 8 + 16;

/// Puts an entry's `n` key bytes of its own, `b[p..p + n]`, in `k` after the `shared` it shares.
/// Up to 32 go as one or two 16-byte words, with the block's bytes after them where it has them
/// (past the key's end, they are written over or never read). Words, not a fixed-length
/// `copy_from_slice`: LLVM merged those with the copy of `n` bytes into one `memcpy` call with
/// the length in a register, a libc call for every entry a run walked (0.97 a row in the bulk
/// script's count after its DELETE, ~10 instructions in libc). The words' bounds are taken as
/// `first_chunk`s of the tails, one compare each: ranges `p..p + 16` add a test for overflow.
#[inline(always)]
fn move_key(k: &mut [u8; ZK], shared: usize, b: &[u8], p: usize, n: usize) {
    let src = b.get(p..).unwrap_or_default();
    let dst = &mut k[shared..];
    if n <= 16
        && let (Some(s), Some(d)) = (src.first_chunk::<16>(), dst.first_chunk_mut::<16>())
    {
        d.copy_from_slice(&u128::from_ne_bytes(*s).to_ne_bytes());
    } else if n <= 32
        && let (Some(s), Some(d)) = (src.first_chunk::<32>(), dst.first_chunk_mut::<32>())
    {
        let (lo, hi) = s.split_at(16);
        let (w0, w1) = (u128::from_ne_bytes(lo.try_into().unwrap()), u128::from_ne_bytes(hi.try_into().unwrap()));
        d[..16].copy_from_slice(&w0.to_ne_bytes());
        d[16..].copy_from_slice(&w1.to_ne_bytes());
    } else {
        dst[..n].copy_from_slice(&src[..n]);
    }
}

/// One block's side of `zip_rows`: the entry it is on, decoded, its whole key in `k`.
struct ZipSide<'a> {
    blk: &'a Block,
    i: usize,
    /// Where the entry and its value start (`at`, `vat`), where the next ones do (`p`, `v`).
    at: usize,
    vat: usize,
    p: usize,
    v: usize,
    k: [u8; ZK],
    klen: usize,
    shared: usize,
    /// The entry's value: `TOMBSTONE`, `DERIVED` or its length (at `vat`).
    vlen: u32,
    /// A derived value's key tail (`DERIVED`: the value is the key's first 4 bytes, 4 zero
    /// bytes and the user key's last `dtail` bytes).
    dtail: usize,
    /// Moved off the entry `pos` was on.
    moved: bool,
    /// On an entry whose key is too long for `k` (`k` still the entry before's): ended here.
    stuck: bool,
    /// The batch's index of the block's bytes (`RowBatch::buf_index`).
    buf: u32,
}

impl<'a> ZipSide<'a> {
    /// On `pos`'s entry (None: its key is too long for `k`).
    fn new(blk: &'a Block, pos: &BlockPos, buf: u32) -> Option<ZipSide<'a>> {
        let klen = pos.key.len();
        if !(8..=KEY + 8).contains(&klen) || pos.i >= blk.len {
            return None;
        }
        let mut k = [0u8; ZK];
        k[..klen].copy_from_slice(&pos.key);
        let vlen = pos.val_len;
        let vat = if vlen == TOMBSTONE || vlen == DERIVED { pos.vnext as usize } else { pos.val_off as usize };
        let (p, v, shared) = (pos.next as usize, pos.vnext as usize, pos.shared as usize);
        let dtail = if vlen == DERIVED { pos.dval.len().saturating_sub(8) } else { 0 };
        Some(ZipSide { blk, i: pos.i, at: 0, vat, p, v, k, klen, shared, vlen, dtail, moved: false, stuck: false, buf })
    }

    #[inline(always)]
    fn ended(&self) -> bool {
        self.i >= self.blk.len || self.stuck
    }

    #[inline(always)]
    fn ver(&self) -> u64 {
        !u64::from_be_bytes(self.k[self.klen - 8..self.klen].try_into().unwrap())
    }

    #[inline]
    fn before(&self, other: &Self) -> bool {
        cmp_versions(&self.k, self.klen, &other.k, other.klen).is_lt()
    }

    /// On to the next entry; false when it is past the block or its key is too long for `k`
    /// (the side ends there: `stuck`).
    #[inline(always)]
    fn step(&mut self) -> bool {
        self.moved = true;
        self.i += 1;
        if self.i >= self.blk.len {
            return false;
        }
        let b = &self.blk.data[..];
        let mut p = self.p;
        let (shared, us, vf) = head(b, &mut p);
        let unshared = us >> 2;
        let klen = shared + unshared + if us & F_TS != 0 { 8 } else { 0 };
        (self.at, self.vat) = (self.p, self.v);
        if !(8..=KEY + 8).contains(&klen) {
            self.stuck = true;
            return false;
        }
        move_key(&mut self.k, shared, b, p, unshared);
        if us & F_TS != 0 {
            self.k[klen - 8..klen].copy_from_slice(&self.blk.ts);
        }
        self.p = p + unshared;
        self.vlen = if us & F_DERIVED != 0 {
            self.dtail = vf;
            DERIVED
        } else if vf == 0 {
            TOMBSTONE
        } else {
            self.v += vf - 1;
            (vf - 1) as u32
        };
        self.klen = klen;
        self.shared = shared;
        true
    }

    /// The position it moved to (None: not moved), apart from it (`ZipLeft::put`).
    fn left(&self) -> Option<ZipLeft> {
        self.moved.then_some(ZipLeft { i: self.i, at: self.at, vat: self.vat, k: self.k, klen: self.klen })
    }

    /// `pos` on the entry this side is on, as `Block::step` would have left it.
    fn hand_back(&self, pos: &mut BlockPos) {
        if !self.moved {
            return;
        }
        if self.i >= self.blk.len {
            pos.i = self.blk.len;
            return;
        }
        // (`read` keeps the key's first `shared` bytes, which the entry before's has too: `k`
        // holds this entry's key, or the one before's when stuck.)
        pos.key.clear();
        pos.key.extend_from_slice(&self.k[..self.klen]);
        (pos.next, pos.vnext, pos.i) = (self.at as u32, self.vat as u32, self.i);
        self.blk.read(pos);
    }
}

/// Where `a`'s first `n` bytes first differ from `b`'s when they sort below them there (None:
/// at or past them, or equal), 8 bytes at a time as `cmp_words`.
#[inline(always)]
fn below_at(a: &[u8; ZK], b: &[u8; ZK], n: usize) -> Option<usize> {
    let n = n.min(ZK);
    let mut i = 0;
    while i < n {
        let x = u64::from_be_bytes(a[i..i + 8].try_into().unwrap());
        let y = u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
        if x != y {
            let at = i + (x ^ y).leading_zeros() as usize / 8;
            return (at < n && x < y).then_some(at);
        }
        i += 8;
    }
    None
}

/// `a`'s first `n` bytes compared with `b`'s, 8 bytes at a time: the last 1-7 as the word they
/// start, the bytes past `n` shifted out. (A slice comparison of them was a call to memcmp at
/// every comparison of keys whose length isn't a multiple of 8: a row key is 17 bytes.)
#[inline(always)]
fn cmp_words(a: &[u8; ZK], b: &[u8; ZK], n: usize) -> std::cmp::Ordering {
    const { assert!(ZK.is_multiple_of(8)) };
    let n = n.min(ZK);
    let mut i = 0;
    while i + 8 <= n {
        let x = u64::from_be_bytes(a[i..i + 8].try_into().unwrap());
        let y = u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
        if x != y {
            return x.cmp(&y);
        }
        i += 8;
    }
    if i == n {
        return std::cmp::Ordering::Equal;
    }
    // (`i` is a multiple of 8 below `n`, so `i + 8 <= ZK`.)
    let shift = 64 - 8 * (n - i) as u32;
    let x = u64::from_be_bytes(a[i..i + 8].try_into().unwrap()) >> shift;
    let y = u64::from_be_bytes(b[i..i + 8].try_into().unwrap()) >> shift;
    x.cmp(&y)
}

/// `a`'s first `n` bytes compared with `b`'s for `n` in 8..=32, by the words that start and end
/// them (overlapping: past the first word's equal bytes, the last word orders what follows).
#[inline(always)]
fn cmp_ends(a: &[u8], b: &[u8], n: usize) -> std::cmp::Ordering {
    if n >= 16 {
        let w = |s: &[u8], i: usize| u128::from_be_bytes(s[i..i + 16].try_into().unwrap());
        w(a, 0).cmp(&w(b, 0)).then_with(|| w(a, n - 16).cmp(&w(b, n - 16)))
    } else {
        let w = |s: &[u8], i: usize| u64::from_be_bytes(s[i..i + 8].try_into().unwrap());
        w(a, 0).cmp(&w(b, 0)).then_with(|| w(a, n - 8).cmp(&w(b, n - 8)))
    }
}

/// `a == b` for the short keys a merge passes from entry to entry (8 to 32 bytes: a row's key
/// is 17, an index entry's about 22) without a call to bcmp; others as slices.
#[inline(always)]
pub(crate) fn short_eq(a: &[u8], b: &[u8]) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    if (8..=32).contains(&n) { cmp_ends(a, b, n).is_eq() } else { a == b }
}

/// `a.cmp(b)` for short keys, as `short_eq`.
#[inline(always)]
pub(crate) fn short_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let n = a.len().min(b.len());
    if (8..=32).contains(&n) { cmp_ends(a, b, n).then(a.len().cmp(&b.len())) } else { a.cmp(b) }
}

/// A zip's `bound` in a buffer as its sides' keys are, when it fits one: then compared with a
/// side's key by words (`past`), not by a call to memcmp for every entry.
struct ZipBound<'a> {
    b: &'a [u8],
    w: [u8; ZK],
}

impl<'a> ZipBound<'a> {
    fn new(b: &'a [u8]) -> ZipBound<'a> {
        let mut w = [0u8; ZK];
        if b.len() <= ZK {
            w[..b.len()].copy_from_slice(b);
        }
        ZipBound { b, w }
    }

    /// Whether key `k` (its first `klen` bytes) sorts at or past the bound.
    #[inline(always)]
    fn past(&self, k: &[u8; ZK], klen: usize) -> bool {
        let blen = self.b.len();
        if blen != klen {
            return !order::cmp(&k[..klen], self.b).is_lt();
        }
        !cmp_words(k, &self.w, klen).is_lt()
    }
}

/// What `zip_rows` did: the rows it pushed, whether it moved either side, and the user key it
/// decided last (`Scan::decided`: in `decided`) with that version's commit ts, the deleted keys
/// it passed, and how often the side it took from changed.
pub struct Zipped {
    pub rows: usize,
    pub moved: bool,
    pub decided_ts: u64,
    pub deleted: u32,
    pub switches: u32,
}

/// The most sources `zip_rows` merges.
pub const ZIP_MAX: usize = 4;

/// Blocks' entries merged into `batch` (up to `ZIP_MAX` blocks), from the entries their
/// positions are on (each the head of its source; together a scan's smallest heads, below
/// `bound`, the next source's head, if any): a key's newest version at or before `ts` as a row
/// (not a deletion), each of its versions in these blocks passed. Every entry of the blocks is
/// in the scan's range. It stops, the general merge left to read the entry, at a version newer
/// than `ts`, a derived value, an out-of-line value (`resolve`), a key at or past `bound`, a key
/// too long for its buffer, the end of any block, or `max` rows. The positions are left on each
/// side's first entry not passed, as `Block::step` leaves them. (A call of its own: the
/// single-source loops it sits beside compile as without it.)
#[inline(never)]
pub fn zip_rows(
    srcs: &mut [(&Block, &mut BlockPos)],
    bound: Option<&[u8]>,
    ts: u64,
    max: usize,
    resolve: bool,
    batch: &mut super::batch::RowBatch,
    decided: &mut Vec<u8>,
) -> Zipped {
    let mut z = Zipped { rows: 0, moved: false, decided_ts: 0, deleted: 0, switches: 0 };
    let mut s: smallvec::SmallVec<[ZipSide; ZIP_MAX]> = smallvec::SmallVec::new();
    for (b, p) in srcs.iter() {
        let buf = batch.buf_index(&b.data);
        match ZipSide::new(b, p, buf) {
            Some(side) => s.push(side),
            None => return z,
        }
    }
    let a = (bound, ts, max, resolve);
    let (u, ulen) = match s.len() {
        2 => zip_n::<2>((&mut s[..]).try_into().unwrap(), a, batch, &mut z),
        3 => zip_n::<3>((&mut s[..]).try_into().unwrap(), a, batch, &mut z),
        4 => zip_n::<4>((&mut s[..]).try_into().unwrap(), a, batch, &mut z),
        _ => return z,
    };
    if z.moved {
        decided.clear();
        decided.extend_from_slice(&u[..ulen]);
    }
    for (side, (_, p)) in s.iter().zip(srcs.iter_mut()) {
        side.hand_back(p);
    }
    z
}

/// `zip_rows`' merge of `N` sides (`bound`, `ts`, `max`, `resolve` its own): the user key it
/// decided last and its length.
#[inline(always)]
fn zip_n<const N: usize>(
    s: &mut [ZipSide; N],
    (bound, ts, max, resolve): (Option<&[u8]>, u64, usize, bool),
    batch: &mut super::batch::RowBatch,
    z: &mut Zipped,
) -> ([u8; ZK], usize) {
    let mut u = [0u8; ZK];
    let mut ulen = 0;
    let bound = bound.map(ZipBound::new);
    let mut last = usize::MAX;
    while z.rows < max {
        let mut m = 0;
        // (Two sides whose user keys are as long: the user keys compared once, which also says
        // whether the side not taken holds the key taken: `Some(true)`, stepped past it below
        // without comparing it again; `Some(false)`: past it already. A key's versions newest
        // first, as the whole keys order them. None: as for more sides.)
        let mut other: Option<bool> = None;
        if N == 2 && s[0].klen == s[1].klen {
            let n = s[0].klen - 8;
            match cmp_words(&s[1].k, &s[0].k, n) {
                std::cmp::Ordering::Less => (m, other) = (1, Some(false)),
                std::cmp::Ordering::Greater => other = Some(false),
                std::cmp::Ordering::Equal => {
                    m = (s[1].ver() > s[0].ver()) as usize;
                    other = Some(true);
                }
            }
        } else {
            for j in 1..N {
                if s[j].before(&s[m]) {
                    m = j;
                }
            }
        }
        z.switches += (m != last) as u32;
        last = m;
        let x = &mut s[m];
        if bound.as_ref().is_some_and(|bd| bd.past(&x.k, x.klen)) {
            break;
        }
        let ver = x.ver();
        let xl = x.klen - 8;
        if ver > ts || x.vlen == DERIVED || xl > KEY {
            break;
        }
        if x.vlen == TOMBSTONE {
            z.deleted += 1;
        } else {
            let (off, len) = (x.vat, x.vlen as usize);
            if resolve && super::toast::has_external(&x.blk.data[off..off + len]) {
                break;
            }
            batch.push_key::<KEY>(x.k[..KEY].try_into().unwrap(), xl, x.buf, off, len);
            z.rows += 1;
        }
        z.moved = true;
        z.decided_ts = ver;
        // (The whole buffer: a fixed copy, not a call to memcpy for `xl` bytes. Only the first
        // `ulen` bytes are read.)
        u = x.k;
        ulen = xl;
        // The key's older versions passed: on its own side those sharing the whole user key
        // (stored whole at a restart: compared), on the others the same user key.
        while x.step() && (x.shared >= ulen || (x.shared == 0 && x.klen - 8 == ulen && cmp_words(&x.k, &u, ulen).is_eq())) {}
        let mut ended = false;
        match other {
            // (Two sides, their user keys compared above. The side taken is past the key: its
            // loop above ends only off it. The other: on the key (stepped past each of its
            // versions; an entry sharing fewer than the key's bytes with the one before is
            // another key) or past it.)
            Some(same) => {
                let y = &mut s[1 - m];
                if same {
                    while y.step() && !(y.shared > 0 && y.shared < ulen) && y.klen - 8 == ulen && cmp_words(&y.k, &u, ulen).is_eq() {}
                }
                ended = s[0].ended() || s[1].ended();
            }
            None => {
                for y in s.iter_mut() {
                    while !y.ended() && y.klen - 8 == ulen && cmp_words(&y.k, &u, ulen).is_eq() {
                        y.step();
                    }
                    ended |= y.ended();
                }
            }
        }
        if ended {
            break;
        }
    }
    (u, ulen)
}

/// Blocks' entries in key order, every version and deletion (a compaction's merge; up to
/// `ZIP_MAX` blocks), each passed to `f` (storage key, value: None for a deletion, its block's
/// place in `srcs`), from the
/// entries their positions are on (each the head of its source; together the smallest heads,
/// below `bound`, the next source's head, if any), while every block has one, below `bound`,
/// whose key fits a buffer. The positions are left on each side's first entry not passed, as
/// `Block::step` leaves them. Whether it passed any.
#[inline(never)]
pub fn zip_entries(srcs: &mut [(&Block, &mut BlockPos)], bound: Option<&[u8]>, f: &mut dyn FnMut(&[u8], Option<&[u8]>, usize) -> Result<()>) -> Result<bool> {
    let mut s: smallvec::SmallVec<[ZipSide; ZIP_MAX]> = smallvec::SmallVec::new();
    for (b, p) in srcs.iter() {
        match ZipSide::new(b, p, 0) {
            Some(side) => s.push(side),
            None => return Ok(false),
        }
    }
    let moved = match s.len() {
        2 => entries_n::<2>((&mut s[..]).try_into().unwrap(), bound, f)?,
        3 => entries_n::<3>((&mut s[..]).try_into().unwrap(), bound, f)?,
        4 => entries_n::<4>((&mut s[..]).try_into().unwrap(), bound, f)?,
        _ => false,
    };
    for (side, (_, p)) in s.iter().zip(srcs.iter_mut()) {
        side.hand_back(p);
    }
    Ok(moved)
}

/// `zip_entries`' merge of `N` sides.
#[inline(always)]
fn entries_n<const N: usize>(s: &mut [ZipSide; N], bound: Option<&[u8]>, f: &mut dyn FnMut(&[u8], Option<&[u8]>, usize) -> Result<()>) -> Result<bool> {
    let mut moved = false;
    let mut dval = [0u8; ZK];
    let bound = bound.map(ZipBound::new);
    loop {
        let mut m = 0;
        for j in 1..N {
            if s[j].before(&s[m]) {
                m = j;
            }
        }
        let x = &mut s[m];
        if bound.as_ref().is_some_and(|bd| bd.past(&x.k, x.klen)) {
            break;
        }
        let k = &x.k[..x.klen];
        let v = match x.vlen {
            TOMBSTONE => None,
            DERIVED => {
                let ulen = x.klen - 8;
                let n = 8 + x.dtail;
                dval[..4].copy_from_slice(&k[..4]);
                dval[4..8].fill(0);
                dval[8..n].copy_from_slice(&k[ulen - x.dtail..ulen]);
                Some(&dval[..n])
            }
            n => Some(&x.blk.data[x.vat..x.vat + n as usize]),
        };
        f(k, v, m)?;
        moved = true;
        if !x.step() {
            break;
        }
    }
    Ok(moved)
}

impl Block {

    /// The bytes it holds (what the block cache counts): its buffer's (`held`) and the `Arc`
    /// it is cached in, at the allocator's size.
    pub fn mem_bytes(&self) -> usize {
        let arc = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<Block>();
        match &self.cols {
            None => self.held as usize + super::cache::alloc_bytes(arc),
            Some(c) => self.held as usize + super::cache::alloc_bytes(arc) + c.dir.mem_bytes(),
        }
    }

    /// What a buffer of `len` bytes holds: its piece of the cache's arena and the owner
    /// `Bytes` keeps of it (`buf`), else the heap's allocation and the header `Bytes` makes of
    /// it once it is cloned (a range read's values), each at the allocator's size.
    fn held_by(len: usize, buf: Option<&Buf>) -> u32 {
        use super::cache::alloc_bytes;
        (match buf {
            Some(b) => b.piece + Buf::owner_bytes(),
            None => alloc_bytes(len) + alloc_bytes(3 * std::mem::size_of::<usize>()),
        }) as u32
    }

    /// The block with its buffer copied into `buf` (of its length), a piece of the cache's
    /// arena.
    fn moved_to(mut self, mut buf: Buf) -> Block {
        buf.as_mut().copy_from_slice(&self.data);
        self.held = Block::held_by(buf.as_ref().len(), Some(&buf));
        self.pooled = true;
        self.data = buf.freeze();
        self
    }

    /// Every entry with its key whole, for readers that go backwards or read a block once.
    pub fn expand(&self) -> Expanded {
        if self.is_cols() {
            return self.expand_cols();
        }
        let mut keys = Vec::with_capacity(self.data.len());
        let mut ents = Vec::with_capacity(self.len);
        // (Derived values exist only as a cursor makes them: copied out, with the others.)
        let mut vals = Vec::new();
        let mut pos = BlockPos::default();
        self.at(0, &mut pos);
        while pos.i < self.len {
            keys.extend_from_slice(&pos.key);
            let (mut val_off, val_len) = (pos.val_off, pos.val_len);
            if self.derived && val_len != TOMBSTONE {
                val_off = vals.len() as u32;
                vals.extend_from_slice(self.value_ref_plain(&pos).unwrap_or_default());
            }
            let val_len = if val_len == DERIVED { pos.dval.len() as u32 } else { val_len };
            ents.push(ExpandedEnt {
                key_end: keys.len() as u32,
                val_off,
                val_len,
            });
            self.step(&mut pos);
        }
        Expanded {
            data: if self.derived { Bytes::from(vals) } else { self.data.clone() },
            keys,
            ents,
        }
    }

    /// `expand` of a column block: its rows made into the `Expanded` (not kept with the block,
    /// which the cache may hold: a reverse scan's), the offsets into them.
    #[cold]
    #[inline(never)]
    fn expand_cols(&self) -> Expanded {
        let c = self.cols.as_ref().expect("a column block");
        let (rows, base) = match c.rows.get() {
            Some(r) => (r.clone(), c.base as usize),
            None => (Bytes::from(c.dir.rows(&self.data)), c.base as usize),
        };
        let mut keys = Vec::with_capacity(self.data.len());
        let mut ents = Vec::with_capacity(self.len);
        let mut pos = BlockPos::default();
        self.at(0, &mut pos);
        while pos.i < self.len {
            keys.extend_from_slice(&pos.key);
            ents.push(ExpandedEnt { key_end: keys.len() as u32, val_off: pos.val_off - base as u32, val_len: pos.val_len });
            self.step(&mut pos);
        }
        Expanded { data: rows, keys, ents }
    }

    /// A format 2 block as it was decompressed (`SstWriter::body2`): its entries and values
    /// are the compact form already, the restarts read from its end, the last key from the
    /// file's block index. Its buffer is `into`'s of its length when that gives one (the
    /// cache's arena, for a block going into the cache). (Inlined into the miss path as before
    /// `SstWriter::end_apart` called it too.)
    #[inline(always)]
    fn load(raw: &[u8], last_key: &[u8], into: Option<&dyn Fn(usize) -> Option<Buf>>) -> Result<Block> {
        let bad = || internal("bad sst block");
        let n = raw.len();
        let t = raw.get(n.checked_sub(TRAILER).ok_or_else(bad)?..).ok_or_else(bad)?;
        let u32_at = |i: usize| u32::from_le_bytes(t[i..i + 4].try_into().unwrap()) as usize;
        let ts: [u8; 8] = t[..8].try_into().unwrap();
        let (len, nr) = (u32_at(8), u32_at(12));
        let common = u16::from_le_bytes([t[16], t[17]]) as usize;
        // (Flags: bit 0 a value is derived; bits 4-7 the restart interval's log.)
        let derived = t[18] & 1 != 0;
        let columns = t[18] & 2 != 0;
        let rlog = t[18] >> 4;
        let data_len = n.checked_sub(TRAILER + nr * 12).ok_or_else(bad)?;
        if !(1..=8).contains(&rlog) || nr != len.div_ceil(1 << rlog) {
            return Err(bad());
        }
        // (A column block (format 5): its section where the values were, its last 4 bytes
        // where it starts; the restarts' value offsets are into its rows' bytes from there.)
        let cdir = match columns {
            false => None,
            true => {
                let at = data_len.checked_sub(4).ok_or_else(bad)?;
                let vb = u32::from_le_bytes(raw[at..data_len].try_into().unwrap()) as usize;
                let d = super::colblock::ColDir::parse(raw, vb, data_len).filter(|d| d.n as usize == len && !derived).ok_or_else(bad)?;
                Some(d)
            }
        };
        let vend = cdir.as_ref().map_or(data_len, |d| d.vbase as usize + d.vlen as usize);
        let r = &raw[data_len..];
        if r[..nr * 8].as_chunks::<8>().0.iter().any(|c| u64::from_le_bytes(*c) as u32 as usize >= data_len)
            || r[nr * 8..nr * 12].as_chunks::<4>().0.iter().any(|c| u32::from_le_bytes(*c) as usize > vend)
        {
            return Err(bad());
        }
        // (The body as the file holds it up to its trailer, then the last key, in an allocation
        // of its own size: the entries, values and restart arrays are where `data` has them.)
        let lk = data_len + nr * 12;
        let total = lk + last_key.len();
        let buf = into.and_then(|f| f(total));
        let held = Block::held_by(total, buf.as_ref());
        let pooled = buf.is_some();
        // (A column block's value offsets moved to start at the buffer's end: `Block::cols`.)
        let shift = |d: &mut [u8]| {
            if let Some(c) = &cdir {
                let by = (total - c.vbase as usize) as u32;
                for w in d[data_len + nr * 8..data_len + nr * 12].as_chunks_mut::<4>().0 {
                    *w = (u32::from_le_bytes(*w) + by).to_le_bytes();
                }
            }
        };
        let data = match buf {
            Some(mut b) => {
                let d = b.as_mut();
                d[..lk].copy_from_slice(&raw[..lk]);
                d[lk..].copy_from_slice(last_key);
                shift(d);
                b.freeze()
            }
            None => {
                let mut data = Vec::with_capacity(total);
                data.extend_from_slice(&raw[..lk]);
                data.extend_from_slice(last_key);
                shift(&mut data);
                Bytes::from(data)
            }
        };
        Ok(Block {
            data,
            rs: data_len as u32,
            nr: nr as u32,
            lk: lk as u32,
            common: common as u32,
            len,
            ts,
            derived,
            rlog,
            pooled,
            held,
            cols: cdir.map(|dir| Box::new(ColBlk { dir, base: total as u32, rows: std::sync::OnceLock::new() })),
        })
    }

    /// Check a decompressed block of the file's format and write it in the compact form,
    /// with a whole key at every `RESTART`th entry (files written before restarts were
    /// share a prefix there).
    #[cfg(test)]
    fn decode(raw: Bytes) -> Result<Block> {
        Block::decode_with(&raw, None, RLOG)
    }

    /// `decode` of a block of a linked run (`SstMeta::commit_ts`) in the same pass as what
    /// `relink` makes of it: every key's version the commit's, the run's values plain ones.
    fn decode_linked(raw: &[u8], ts: u64) -> Result<Block> {
        Block::decode_with(raw, Some((!ts).to_be_bytes()), RLOG)
    }

    /// (`rlog`: the restart interval's log, `RLOG` but in tests.)
    fn decode_with(raw: &[u8], link: Option<[u8; 8]>, rlog: u8) -> Result<Block> {
        let bad = || internal("bad sst block");
        let mut restarts: Vec<u64> = Vec::with_capacity(raw.len() / 512 + 1);
        let mut out = Vec::with_capacity(raw.len());
        // (The values, put after every key when the block is done.)
        let mut vals = Vec::with_capacity(raw.len());
        let mut rvals: Vec<u32> = Vec::with_capacity(raw.len() / 512 + 1);
        let mut key: Vec<u8> = Vec::new();
        // (The last restart's key.)
        // (Every restart's key, and how much of the first one is stored.)
        let (mut rkeys, mut rends, mut stored0) = (Vec::new(), Vec::new(), 0);
        let mut ts = None;
        let mut derived = false;
        let (mut pos, mut n) = (0, 0usize);
        while pos < raw.len() {
            let (shared, unshared, vl) = entry_head(raw, &mut pos)?;
            let end = pos + unshared + vl.saturating_sub(1);
            if shared > key.len() || end > raw.len() {
                return Err(bad());
            }
            let suffix = &raw[pos..pos + unshared];
            // (What the key shares with the one before: the file's count may stop short, at
            // its restarts.)
            let prev_len = key.len();
            let mut common = shared + key[shared..].iter().zip(suffix).take_while(|(a, b)| a == b).count();
            key.truncate(shared);
            key.extend_from_slice(suffix);
            let mut value = (vl > 0).then(|| &raw[pos + unshared..end]);
            pos = end;
            let klen = key.len();
            let mut original = [0; 8];
            if let Some(v) = link {
                // Old linked runs could share bytes of a version with
                // the next user's extension. Keep the original version
                // for decoding that key, never for sharing its new one.
                if klen < 8 {
                    return Err(bad());
                }
                common = common.min(prev_len.saturating_sub(8)).min(klen - 8);
                original.copy_from_slice(&key[klen - 8..]);
                key[klen - 8..].copy_from_slice(&v);
                // (A run's value: a tag (1: present, 2: a command id follows), then it.)
                value = match value {
                    Some([tag, rest @ ..]) if tag & 1 != 0 => Some(match tag & 2 {
                        0 => rest,
                        _ => rest.get(4..).unwrap_or_default(),
                    }),
                    _ => None,
                };
            }
            // (The value field of the value kept: a linked run's has lost its tag.)
            let vl = value.map_or(0, |v| v.len() + 1);
            let ts = *ts.get_or_insert_with(|| {
                <[u8; 8]>::try_from(&key[klen.saturating_sub(8)..]).unwrap_or([0xFF; 8])
            });
            let mut flags = 0;
            let mut ukey = klen;
            if klen >= 8 && key[klen - 8..] == ts {
                flags |= F_TS;
                ukey -= 8;
            }
            let tail = value.and_then(|v| derived_tail(&key, v));
            if tail.is_some() {
                flags |= F_DERIVED;
                derived = true;
            }
            let share = if n.is_multiple_of(1 << rlog) {
                restarts.push(out.len() as u64);
                rvals.push(vals.len() as u32);
                rkeys.extend_from_slice(&key);
                rends.push(rkeys.len());
                if n == 0 {
                    stored0 = ukey;
                }
                0
            } else {
                common.min(ukey)
            };
            put_varint(&mut out, share as u64);
            put_varint(&mut out, ((ukey - share) << 2 | flags) as u64);
            put_varint(&mut out, tail.unwrap_or(vl) as u64);
            out.extend_from_slice(&key[share..ukey]);
            if let (Some(v), None) = (value, tail) {
                vals.extend_from_slice(v);
            }
            if link.is_some() && pos < raw.len() {
                key[klen - 8..].copy_from_slice(&original);
            }
            n += 1;
        }
        // (The values after every key: `vbase`.)
        let vbase = out.len() as u32;
        // (Copied into an allocation of its own size: shrinking the one sized for the raw
        // block keeps the raw block's bytes when it shrinks by less than half, as mimalloc's
        // realloc does, and a cache of blocks would hold them all.)
        let mut data = Vec::with_capacity(out.len() + vals.len() + restarts.len() * 12 + key.len());
        data.extend_from_slice(&out);
        data.extend_from_slice(&vals);
        rvals.iter_mut().for_each(|v| *v += vbase);
        let rkey_at = |i: usize| &rkeys[if i == 0 { 0 } else { rends[i - 1] }..rends[i]];
        let common = match rends.len() {
            0 => 0,
            k => {
                let (a, b) = (rkey_at(0), rkey_at(k - 1));
                a.iter().zip(b).take_while(|(x, y)| x == y).count().min(stored0)
            }
        };
        for (i, r) in restarts.iter_mut().enumerate() {
            *r |= word(&rkey_at(i)[common..]) >> 32 << 32;
        }
        let (data, rs, lk) = Block::assemble(data, &restarts, &rvals, &key);
        Ok(Block {
            held: Block::held_by(data.len(), None),
            data,
            rs,
            nr: restarts.len() as u32,
            lk,
            common: common as u32,
            len: n,
            ts: ts.unwrap_or([0xFF; 8]),
            derived,
            rlog,
            pooled: false,
            cols: None,
        })
    }
}

/// A block with every entry's key whole (`Block::expand`), indexed by entry: what reverse
/// scans and one-pass readers use.
pub struct Expanded {
    data: Bytes,
    keys: Vec<u8>,
    ents: Vec<ExpandedEnt>,
}

#[derive(Clone, Copy)]
struct ExpandedEnt {
    key_end: u32,
    val_off: u32,
    val_len: u32,
}

impl Expanded {
    pub fn len(&self) -> usize {
        self.ents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ents.is_empty()
    }

    pub fn key(&self, i: usize) -> &[u8] {
        let start = if i == 0 { 0 } else { self.ents[i - 1].key_end as usize };
        &self.keys[start..self.ents[i].key_end as usize]
    }

    /// Entry `i`'s value (None: a tombstone).
    pub fn value(&self, i: usize) -> Option<Bytes> {
        let e = self.ents[i];
        (e.val_len != TOMBSTONE)
            .then(|| self.data.slice(e.val_off as usize..(e.val_off + e.val_len) as usize))
    }

    /// Entry `i`'s value, borrowed.
    pub fn value_ref(&self, i: usize) -> Option<&[u8]> {
        let e = self.ents[i];
        (e.val_len != TOMBSTONE)
            .then(|| &self.data[e.val_off as usize..(e.val_off + e.val_len) as usize])
    }

    pub(super) fn seek_user(&self, key: &[u8]) -> usize {
        self.seek_by(|k| user_key(k) < key)
    }

    pub fn seek(&self, key: &[u8]) -> usize {
        self.seek_by(|k| k < key)
    }

    fn seek_by(&self, before: impl Fn(&[u8]) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.ents.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if before(self.key(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// Replace a storage key's version with `ts`.
pub fn set_ts(key: &mut [u8], ts: u64) {
    let n = key.len();
    if n >= 8 {
        key[n - 8..].copy_from_slice(&(!ts).to_be_bytes());
    }
}

/// A block of a linked run (`SstMeta::commit_ts`) in the store's format (the reference
/// `Block::decode_linked` is tested against): every key's version
/// is the commit's, and the run's values (a tag, the command id, the value: `txn::spill`)
/// are plain ones, a delete a tombstone. (A linked run has one version of each key.)
#[cfg(test)]
fn relink(raw: &[u8], ts: u64) -> Result<Bytes> {
    let mut out = Vec::with_capacity(raw.len());
    let (mut key, mut prev) = (Vec::new(), Vec::new());
    let (mut pos, mut n) = (0usize, 0usize);
    while pos < raw.len() {
        let (shared, unshared, vl) = entry_head(raw, &mut pos)?;
        key.truncate(shared);
        key.extend_from_slice(raw.get(pos..pos + unshared).ok_or_else(|| internal("truncated sst entry"))?);
        pos += unshared;
        let value = if vl == 0 {
            None
        } else {
            let v = raw.get(pos..pos + vl - 1).ok_or_else(|| internal("truncated sst entry"))?;
            pos += vl - 1;
            let tag = *v.first().ok_or_else(|| internal("a run value without its tag"))?;
            let at = if tag & 2 != 0 { 5 } else { 1 };
            (tag & 1 != 0).then(|| &v[at.min(v.len())..])
        };
        let mut k = key.clone();
        set_ts(&mut k, ts);
        let sh = if n.is_multiple_of(RESTART) {
            0
        } else {
            prev.iter().zip(&k).take_while(|(a, b)| a == b).count()
        };
        put_varint(&mut out, sh as u64);
        put_varint(&mut out, (k.len() - sh) as u64);
        put_varint(&mut out, value.map_or(0, |v| v.len() as u64 + 1));
        out.extend_from_slice(&k[sh..]);
        if let Some(v) = value {
            out.extend_from_slice(v);
        }
        prev = k;
        n += 1;
    }
    Ok(Bytes::from(out))
}

/// A zstd dictionary for blocks like `samples` (at least one): about `size` bytes of their
/// content (an even share from the middle of each) with the entropy tables of their
/// statistics at `ZSTD_LEVEL` (`ZDICT_finalizeDictionary`: no search for the best content,
/// a compression of the samples' worth of time).
pub(crate) fn finalize_dict(samples: &[&[u8]], size: usize) -> Option<Vec<u8>> {
    use zstd::zstd_safe::zstd_sys;
    let per = (size / samples.len().max(1)).max(64);
    let mut content = Vec::with_capacity(size + per);
    let (mut flat, mut sizes) = (Vec::new(), Vec::with_capacity(samples.len()));
    for s in samples {
        if content.len() < size {
            let n = per.min(s.len());
            let at = (s.len() - n) / 2;
            content.extend_from_slice(&s[at..at + n]);
        }
        flat.extend_from_slice(s);
        sizes.push(s.len());
    }
    let mut out = vec![0u8; content.len() + (16 << 10)];
    let params = zstd_sys::ZDICT_params_t { compressionLevel: ZSTD_LEVEL, notificationLevel: 0, dictID: 0 };
    // SAFETY: every pointer is to a live buffer of the length passed with it; `sizes` sums
    // to `flat`'s length.
    let r = unsafe {
        zstd_sys::ZDICT_finalizeDictionary(
            out.as_mut_ptr().cast(),
            out.len(),
            content.as_ptr().cast(),
            content.len(),
            flat.as_ptr().cast(),
            sizes.as_ptr(),
            sizes.len() as u32,
            params,
        )
    };
    // SAFETY: a plain query of a return code.
    if unsafe { zstd_sys::ZDICT_isError(r) } != 0 {
        return None;
    }
    out.truncate(r);
    Some(out)
}

/// What reading a block from its file takes besides the block it makes: the bytes read, a buffer
/// they are decompressed into and a zstd context, kept from read to read (`SCRATCH`) rather
/// than allocated for each (a 6-16 kB buffer of each and a 92 kB context a miss: the buffers'
/// sizes are the cached blocks', so freed among them in the allocator's pages they held pages
/// the cache's blocks only partly filled). The context remembers the dictionary it last used
/// (by address): zstd decodes a block whose context last had another dictionary as "cold",
/// prefetching the dictionary's content and tables and through its slower prefetching sequence
/// decoder (`ZSTD_decompressSequencesLong`, 39% of TPC-H q09's cycles at 256 MB with one
/// context a thread, as a heap fetch's blocks come from file after file); a context that last
/// had it decodes it "hot". At most `SCRATCH_KEPT` are kept, the least recently returned
/// dropped first (a context about 92 kB, buffers up to `SCRATCH_BYTES` each): a query's reads
/// go from file to file (a join's probes, a parallel scan's workers), and a pool that handed
/// out its newest context for another dictionary undid the warmest one (a fifth of TPC-H
/// q02's cycles at 256 MB in the cold decoder).
struct Scratch {
    dict: usize,
    dctx: zstd::zstd_safe::DCtx<'static>,
    read: Vec<u8>,
    out: Vec<u8>,
}
static SCRATCH: parking_lot::Mutex<Vec<Scratch>> = parking_lot::Mutex::new(Vec::new());
const SCRATCH_KEPT: usize = 32;
const SCRATCH_BYTES: usize = 256 << 10;

/// A kept `Scratch` whose context last used dictionary `dict` (0: none), the most recently
/// returned of them; else a new one (the kept ones keep their dictionaries).
fn scratch(dict: usize) -> Scratch {
    let taken = {
        let mut kept = SCRATCH.lock();
        kept.iter().rposition(|s| s.dict == dict).map(|i| kept.remove(i))
    };
    taken.unwrap_or_else(|| Scratch { dict: 0, dctx: zstd::zstd_safe::DCtx::create(), read: Vec::new(), out: Vec::new() })
}

/// `s` kept (the least recently returned dropped past `SCRATCH_KEPT`).
fn keep(mut s: Scratch) {
    for b in [&mut s.read, &mut s.out] {
        if b.capacity() > SCRATCH_BYTES {
            *b = Vec::new();
        }
    }
    let dropped = {
        let mut kept = SCRATCH.lock();
        kept.push(s);
        (kept.len() > SCRATCH_KEPT).then(|| kept.remove(0))
    };
    drop(dropped);
}

impl SstReader {
    pub fn open(dir: &Path, mut meta: SstMeta, cache: Arc<BlockCache>) -> Result<SstReader> {
        let path = sst_path(dir, meta.id);
        let file = File::open(&path)?;
        let len = file.metadata()?.len();
        if len < FOOTER_LEN as u64 {
            return Err(internal(format!("sst {} is truncated", path.display())));
        }
        let mut footer = [0u8; FOOTER4_LEN];
        let at = len.saturating_sub(FOOTER4_LEN as u64);
        let got = (len - at) as usize;
        file.read_exact_at(&mut footer[FOOTER4_LEN - got..], at)?;
        // (The footer's words counted from its end: the magic is `back(0)`.)
        let back = |i: usize| u64::from_le_bytes(footer[FOOTER4_LEN - 8 * i - 8..FOOTER4_LEN - 8 * i].try_into().unwrap());
        // (Format 1's six words are the last six; format 2's seven end with its format and
        // magic; format 4's nine start with its dictionary's offset and length.)
        let (v2, dict) = match back(0) {
            MAGIC => (false, None),
            MAGIC2 if got >= FOOTER2_LEN => match back(1) {
                f if f > FORMAT_COLS as u64 => {
                    return Err(internal(format!(
                        "sst {} is of storage format {f}, newer than this build reads ({FORMAT_COLS})",
                        path.display()
                    )));
                }
                f if f == FORMAT_COLS as u64 && got == FOOTER4_LEN => {
                    meta.cols = true;
                    (true, (back(7) != 0).then(|| (back(8), back(7))))
                }
                f if f == FORMAT_DICT as u64 && got == FOOTER4_LEN => (true, Some((back(8), back(7)))),
                f if f == FORMAT as u64 => (true, None),
                _ => return Err(internal(format!("sst {} has a bad footer", path.display()))),
            },
            _ => return Err(internal(format!("sst {} has a bad footer", path.display()))),
        };
        // (index offset, length, bloom offset, length: the first four of format 2's seven.)
        let f = |i: usize| back(if v2 { 6 - i } else { 5 - i });
        // (The footer and the index have no checksum: what they say is taken from the file only if it
        // is there. A flipped bit made a length of 2^49 bytes, and allocating those ended the server.)
        let damaged = |what: &str| crate::error::Error::new(crate::error::code::DATA_CORRUPTED, format!("sst {} is damaged: {what}", path.display()));
        let inside = |off: u64, n: u64| off.checked_add(n).is_some_and(|end| end <= len);
        let part = |off: u64, n: u64, what: &str| -> Result<Vec<u8>> {
            if !inside(off, n) {
                return Err(damaged(what));
            }
            let mut b = vec![0u8; n as usize];
            file.read_exact_at(&mut b, off)?;
            Ok(b)
        };
        let ddict = match dict {
            None => None,
            Some((off, n)) => {
                let d = part(off, n, "its dictionary isn't in it")?;
                let Some(c) = d.len().checked_sub(4) else { return Err(internal(format!("sst {} has a bad footer", path.display()))) };
                if crc32fast::hash(&d[..c]).to_le_bytes() != d[c..] {
                    return Err(crate::error::Error::new(
                        crate::error::code::DATA_CORRUPTED,
                        format!("checksum mismatch in {} dictionary", path.display()),
                    ));
                }
                Some(zstd::dict::DecoderDictionary::copy(&d[..c]))
            }
        };
        let index_buf = part(f(0), f(1), "its index isn't in it")?;
        let bloom = part(f(2), f(3), "its filter isn't in it")?;
        let mut pos = 0;
        let n = get_varint(&index_buf, &mut pos)? as usize;
        // (Three bytes a block at least.)
        if n > index_buf.len() / 3 {
            return Err(damaged("its index counts more blocks than it lists"));
        }
        let mut index = BlockIndex {
            keys: Vec::with_capacity(index_buf.len()),
            ends: Vec::with_capacity(n),
            at: Vec::with_capacity(n),
            ..Default::default()
        };
        for _ in 0..n {
            let kl = get_varint(&index_buf, &mut pos)? as usize;
            let k = pos.checked_add(kl).and_then(|end| index_buf.get(pos..end));
            let k = k.ok_or_else(|| damaged("a key of its index isn't one"))?;
            let start = index.keys.len();
            index.keys.extend_from_slice(k);
            if let Some(ts) = meta.commit_ts {
                set_ts(&mut index.keys[start..], ts);
            }
            pos += kl;
            let off = get_varint(&index_buf, &mut pos)?;
            let l = get_varint(&index_buf, &mut pos)?;
            if !inside(off, l) || l > u32::MAX as u64 {
                return Err(damaged("a block of its index isn't in it"));
            }
            let l = l as u32;
            let n = if v2 { get_varint(&index_buf, &mut pos)? as u32 } else { 0 };
            index.ends.push(index.keys.len() as u32);
            index.at.push((off, l, n));
        }
        if pos != index_buf.len() {
            return Err(damaged("its index lists more blocks than it counts"));
        }
        index.keys.shrink_to_fit();
        index.index_words();
        // (Its places are a block's entries as the file holds them, which every form a block
        // is read in keeps: format 1's, a linked run's, format 2's.)
        let dead = match meta.dv {
            None => None,
            Some(g) => {
                let set = DeadSet::decode(&std::fs::read(dead_path(dir, meta.id, g))?)
                    .map_err(|e| internal(format!("sst {}: {e}", path.display())))?;
                if set.count() != meta.dead {
                    return Err(internal(format!("sst {}: its dead-entry set holds {} entries, not {}", path.display(), set.count(), meta.dead)));
                }
                Some(Arc::new(set))
            }
        };
        // (Its last blocks whose every entry is dead are no blocks of the reader: nothing of
        // them is read. A commit's file left without a table's rows, which were its last
        // (`storage::rewrite`), has megabytes of them, and a reader would load each block to
        // pass over it.)
        if let Some(set) = &dead {
            let whole = |b: usize| index.at[b].2 > 0 && set.block(b).is_some_and(|w| w.iter().map(|x| x.count_ones()).sum::<u32>() == index.at[b].2);
            let mut blocks = index.at.len();
            while blocks > 1 && whole(blocks - 1) {
                blocks -= 1;
            }
            if blocks < index.at.len() {
                index.truncate(blocks);
            }
        }
        let cache_id = cache.next_file_id();
        let mut reader = SstReader {
            legacy: Box::default(),
            meta,
            file,
            path,
            v2,
            index,
            bloom_mod: FastMod::new(bloom.len() as u64 * 8),
            bloom,
            cache,
            cache_id,
            obsolete: AtomicBool::new(false),
            dead,
            dead_obsolete: AtomicBool::new(false),
            retag: None,
            ddict,
            dict_at: dict,
            index_at: (f(0), f(1)),
            rels: std::sync::OnceLock::new(),
        };
        if reader.meta.prefixes.is_none() {
            reader.check_order()?;
        }
        if reader.meta.legacy_spans.as_ref().is_some_and(|spans| !spans.is_empty()) {
            // A recorded repair requires prefix-aware seeks even if
            // the manifest's redundant flag disagrees.
            reader.meta.prefixes = Some(true);
            reader.restore_order()?;
        }
        Ok(reader)
    }

    /// Its dictionary as the file holds it (None: it has none), read again (a compaction
    /// copying its blocks writes it into its output, `SstWriter::adopt`).
    pub fn dict_bytes(&self) -> Result<Option<Vec<u8>>> {
        let Some((off, n)) = self.dict_at else { return Ok(None) };
        let mut d = vec![0u8; n as usize];
        self.file.read_exact_at(&mut d, off)?;
        d.truncate(d.len().saturating_sub(4));
        Ok(Some(d))
    }

    /// Each block's entry count, from its index read again (format 2: `SstWriter::finish`).
    pub fn block_entries(&self) -> Result<Vec<u32>> {
        if !self.v2 {
            return Err(internal("format 1 indexes hold no entry counts"));
        }
        let mut b = vec![0u8; self.index_at.1 as usize];
        self.file.read_exact_at(&mut b, self.index_at.0)?;
        let mut pos = 0;
        let n = get_varint(&b, &mut pos)? as usize;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let kl = get_varint(&b, &mut pos)? as usize;
            pos += kl;
            get_varint(&b, &mut pos)?;
            get_varint(&b, &mut pos)?;
            out.push(get_varint(&b, &mut pos)? as u32);
        }
        if out.len() != self.block_count() {
            return Err(internal("bad sst index"));
        }
        Ok(out)
    }

    /// Block `i` as the file stores it (its codec byte to its crc), checked, into `out`.
    pub fn stored_block(&self, i: usize, out: &mut Vec<u8>) -> Result<()> {
        let (off, len, _) = self.index.at[i];
        out.resize(len as usize, 0);
        self.file.read_exact_at(out, off)?;
        let c = out.len().checked_sub(4).filter(|&c| c > 0).ok_or_else(|| internal("sst block too short"))?;
        if crc32fast::hash(&out[..c]).to_le_bytes() != out[c..] {
            return Err(crate::error::Error::new(
                crate::error::code::DATA_CORRUPTED,
                format!("checksum mismatch in {} block {i}", self.path.display()),
            ));
        }
        Ok(())
    }

    /// Block `i`'s codec byte as stored (0 raw, 1 zstd, 2 LZ4, 3 zstd with the dictionary).
    #[cfg(test)]
    pub fn block_codec(&self, i: usize) -> Result<u8> {
        let mut buf = Vec::new();
        self.stored_block(i, &mut buf)?;
        Ok(buf.first().copied().unwrap_or(0))
    }

    /// How many of its blocks are stored compressed with LZ4 (`Codec::Lz4`), for tests.
    #[doc(hidden)]
    pub fn lz4_blocks(&self) -> Result<usize> {
        let mut buf = Vec::new();
        let mut n = 0;
        for i in 0..self.block_count() {
            self.stored_block(i, &mut buf)?;
            n += (buf.first() == Some(&2)) as usize;
        }
        Ok(n)
    }

    /// Block `i`'s last key (from the index).
    pub fn block_last_key(&self, i: usize) -> &[u8] {
        self.index.key(i)
    }

    /// A run of format 2 (`SstWriter::create_run`), every entry of command `cid`, read as
    /// its transaction reads its runs (`txn::spill`'s values): a value as tag 3 (present, a
    /// command id follows), `cid`, the value; a deletion as tag 2 and `cid`. A run of format
    /// 1 stores them, and is read as it is.
    pub fn retagged(mut self, cid: u32) -> SstReader {
        if self.v2 {
            self.retag = Some(cid.to_be_bytes().into());
        }
        self
    }

    /// The file read again with `dead` as its dead-entry set, written to its file of
    /// generation `generation` (made durable before a manifest names it), under a cache id of
    /// its own: what it reads is without `dead`. This reader's cached blocks go over to it so.
    pub fn with_dead(&self, dir: &Path, dead: &DeadSet, generation: u64) -> Result<SstReader> {
        let path = dead_path(dir, self.meta.id, generation);
        super::fileio::sync(|| super::durable::replace(&path, &dead.encode(), true))?;
        let mut meta = self.meta.clone();
        meta.dv = Some(generation);
        meta.dead = dead.count();
        let marked = SstReader::open(dir, meta, self.cache.clone()).inspect_err(|_| {
            let _ = super::durable::remove_file(&path);
        })?;
        self.carry_cached(&marked);
        Ok(marked)
    }

    /// The blocks the cache has of this reader become `marked`'s, the same file with more entries
    /// dead, as it would read them: a block's bytes needn't be read and decompressed again for
    /// the entries it lost. Each in its old one's stead, pushing none out.
    fn carry_cached(&self, marked: &SstReader) {
        if !self.legacy.is_empty() {
            return;
        }
        for i in 0..self.block_count() {
            let set = |r: &SstReader| r.dead().and_then(|d| d.block(i)).map(<[u64]>::to_vec);
            let (was, is) = (set(self), set(marked));
            // (Without the entries dead before, the others are in other places.)
            if was.is_some() && was != is {
                continue;
            }
            let Some((b, referenced)) = self.cache.take_out(self.cache_id, i as u32) else { continue };
            let b = match is.filter(|_| was.is_none()) {
                Some(dead) => {
                    let left = b.without(&dead);
                    drop(b);
                    let Some(buf) = self.cache.free_buffer(marked.cache_id, i as u32, left.data.len()) else { continue };
                    Arc::new(left.moved_to(buf))
                }
                None => b,
            };
            let size = b.mem_bytes();
            self.cache.put_back(marked.cache_id, i as u32, b, size, referenced);
        }
    }

    #[cfg(test)]
    pub(crate) fn blocks_cached(&self) -> usize {
        (0..self.block_count()).filter(|&i| self.cache.contains(self.cache_id, i as u32)).count()
    }

    /// Its blocks the cache has, out of it: each one's keys (from past the block before's last,
    /// None: from the file's first, to its last), and whether it was read lately
    /// (`BlockCache::take_out`). For a file about to go.
    pub(super) fn uncache(&self) -> Vec<(Option<&[u8]>, &[u8], bool)> {
        let mut out = Vec::new();
        if self.legacy.is_empty() {
            for i in 0..self.block_count() {
                if let Some((_, referenced)) = self.cache.take_out(self.cache_id, i as u32) {
                    out.push((i.checked_sub(1).map(|p| self.block_last_key(p)), self.block_last_key(i), referenced));
                }
            }
        }
        out
    }

    /// Block `i` read and put in the cache where it has room without evicting any. A file of no
    /// dead entries.
    pub(super) fn cache_block(&self, i: usize, referenced: bool) -> Result<bool> {
        debug_assert!(self.dead.is_none() && self.legacy.is_empty());
        let b = self.raw_block(i)?;
        let Some(buf) = self.cache.free_buffer(self.cache_id, i as u32, b.data.len()) else { return Ok(false) };
        let b = Arc::new(b.moved_to(buf));
        let size = b.mem_bytes();
        Ok(self.cache.put_back(self.cache_id, i as u32, b, size, referenced))
    }

    /// Block `i` with its dead entries in their places (`raw_block`), the cached one where it is
    /// that: one with none dead.
    pub fn whole_block(&self, i: usize) -> Result<CachedBlock> {
        if self.legacy.is_empty() && self.dead().is_none_or(|d| d.block(i).is_none())
            && let Some(b) = self.cache.get(self.cache_id, i as u32)
        {
            return Ok(b);
        }
        self.raw_block(i).map(Arc::new)
    }

    /// Its dead entries (None: none).
    pub fn dead(&self) -> Option<&DeadSet> {
        self.dead.as_deref()
    }

    /// Entries a reader sees: those written less the dead ones.
    pub fn live_entries(&self) -> u64 {
        self.meta.entries - self.meta.dead
    }

    /// A newer reader of the file has another dead-entry set (`with_dead`): this one's set
    /// file is deleted when the reader goes.
    pub fn mark_dead_obsolete(&self) {
        self.dead_obsolete.store(true, Ordering::Release);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Delete the file once the last reader drops it.
    pub fn mark_obsolete(&self) {
        self.obsolete.store(true, Ordering::Release);
    }

    /// `mark_obsolete`d: no view has it any more.
    pub fn is_obsolete(&self) -> bool {
        self.obsolete.load(Ordering::Acquire)
    }

    /// Whether the file may hold a user key in [start, end) (an empty `end`: unbounded).
    pub fn overlaps(&self, start: &[u8], end: &[u8]) -> bool {
        user_key(&self.meta.last_key) >= start && (end.is_empty() || user_key(&self.meta.first_key) < end)
    }

    pub fn may_contain(&self, user_key: &[u8]) -> bool {
        if self.bloom.is_empty() {
            return true;
        }
        let h = if self.v2 { hash64_2(user_key) } else { hash64(user_key) };
        bloom_bits(h, self.bloom_mod).all(|bit| self.bloom[bit / 8] & (1 << (bit % 8)) != 0)
    }

    /// Whether the file's first block is compressed (what the writer did with them all,
    /// but for blocks compression didn't shrink).
    pub fn first_block_compressed(&self) -> Result<bool> {
        let Some((off, _, _)) = self.index.at.first() else { return Ok(false) };
        let mut b = [0u8; 1];
        self.file.read_exact_at(&mut b, *off)?;
        Ok(b[0] != 0)
    }

    /// The file's format (`FORMAT` or 1).
    pub fn format(&self) -> u32 {
        match (self.v2, &self.ddict) {
            (false, _) => 1,
            _ if self.meta.cols => FORMAT_COLS,
            (true, None) => FORMAT,
            (true, Some(_)) => FORMAT_DICT,
        }
    }

    /// The bytes blocks `a..=b` take in the file.
    pub fn stored_bytes(&self, a: usize, b: usize) -> u64 {
        match (self.index.at.get(a), self.index.at.get(b)) {
            (Some(x), Some(y)) if a <= b => y.0 + y.1 as u64 - x.0,
            _ => 0,
        }
    }

    pub fn block_count(&self) -> usize {
        self.index.at.len()
    }

    /// Whether the file may hold an entry whose user key is in [start, end) (an empty `end`:
    /// unbounded), by its block index alone: not when the block a seek to `start` comes to
    /// is one entry at or past `end`, as a big value is (`SstWriter::end_apart`: a table's
    /// estimate record of megabytes, which a range deletion's check of the keys before it
    /// would otherwise decompress whole).
    pub fn may_hold_range(&self, start: &[u8], end: &[u8]) -> bool {
        let b = self.user_block(start);
        match self.index.at.get(b) {
            None => false,
            Some(&(_, _, 1)) if !end.is_empty() => user_key(self.index.key(b)) < end,
            Some(_) => true,
        }
    }

    /// Whether the file holds an entry whose user key is in [lo, hi] (both ends included):
    /// its range alone answers when its first key is in it; else the block index finds the
    /// one block that would hold it, read without filling the cache.
    pub fn has_user_key_in(&self, lo: &[u8], hi: &[u8]) -> Result<bool> {
        let (first, last) = (user_key(&self.meta.first_key), user_key(&self.meta.last_key));
        if last < lo || first > hi {
            return Ok(false);
        }
        if self.legacy_order() || self.meta.overlap || first >= lo {
            return Ok(true);
        }
        // (`lo` itself sorts before each of its versions: the first entry at or past it.)
        let i = self.user_block(lo);
        if i >= self.block_count() {
            return Ok(false);
        }
        let b = self.block_with(i, false)?;
        let mut pos = BlockPos::default();
        b.seek(lo, &mut pos);
        while pos.index() < b.len() {
            let uk = user_key(pos.key());
            if uk > hi {
                return Ok(false);
            }
            if uk >= lo {
                return Ok(true);
            }
            b.step(&mut pos);
        }
        // (Past the block's end: the next block's first entry, the next key after `lo`.)
        Ok(i + 1 < self.block_count() && {
            let b = self.block_with(i + 1, false)?;
            b.at(0, &mut pos);
            pos.index() < b.len() && user_key(pos.key()) <= hi
        })
    }

    /// The relations the file holds keys of, each with its first and last key there
    /// (`rels::Rels`: what a read of a file above the last level asks before the file).
    #[inline]
    pub(super) fn rels(&self) -> &super::rels::Rels {
        self.rels.get_or_init(|| super::rels::Rels::of(self))
    }

    pub(super) fn legacy_order(&self) -> bool {
        !self.legacy.is_empty()
    }

    fn prefixes(&self) -> bool {
        self.meta.prefixes != Some(false)
    }

    /// The first block whose last version reaches this MVCC seek, even
    /// when the sought user is absent and a prefix of one in the file.
    fn lower_block(&self, seek: &[u8]) -> usize {
        self.partition(|k| order::cmp(k, seek).is_lt())
    }

    /// Exact point probe. If the file contains the key and no prefix
    /// pairs, a byte comparison gives the same block.
    pub fn find_block(&self, seek: &[u8]) -> usize {
        self.locate::<false>(seek)
    }

    fn locate<const BATCH: bool>(&self, seek: &[u8]) -> usize {
        if self.prefixes() {
            return self.lower_block(seek);
        }
        let i = self.index.find_inner::<BATCH>(seek);
        // The byte search is exact for equal-width separators and probe,
        // even on a miss. Keep the end offsets out of this fast path.
        if self.index.width == seek.len() && !seek.is_empty() {
            return i;
        }
        // An absent probe could be the prefix of a stored key. Don't
        // cache a block past it as covering all the keys from the probe.
        if (i > 0 && self.index.key(i - 1).len() > seek.len()
            && !order::cmp(self.index.key(i - 1), seek).is_lt())
            || (i < self.block_count() && self.index.key(i).len() < seek.len()
                && order::cmp(self.index.key(i), seek).is_lt())
        {
            return self.lower_block(seek);
        }
        i
    }

    fn partition(&self, before: impl Fn(&[u8]) -> bool) -> usize {
        let (mut lo, mut hi) = (0, self.block_count());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if before(self.index.key(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The first block containing a user key at or past `key`.
    pub(super) fn user_block(&self, key: &[u8]) -> usize {
        if !self.prefixes() {
            let i = self.index.find(key);
            if self.index.width == key.len() + 8 || i == self.block_count() || user_key(self.index.key(i)) >= key {
                return i;
            }
        }
        self.partition(|k| user_key(k) < key)
    }

    /// As `find_block`, with a short search for evenly spaced keys in a batch.
    pub(super) fn find_block_batched(&self, key: &[u8]) -> usize {
        self.locate::<true>(key)
    }

    /// Whether `key` is at or below block `b`'s last key: past a key `find_block` found in
    /// `b`, it is in `b` too.
    pub fn block_holds(&self, b: usize, key: &[u8]) -> bool {
        b < self.index.ends.len() && !order::cmp(key, self.index.key(b)).is_gt()
    }

    pub fn block(&self, i: usize) -> Result<CachedBlock> {
        self.block_with(i, true)
    }

    /// Block `i`, from the cache or the file; one read from the file goes into the cache
    /// when `fill` (compaction's reads don't: nobody asks for an input's blocks again, and
    /// they would push out what readers use).
    pub fn block_with(&self, i: usize, fill: bool) -> Result<CachedBlock> {
        let physical = match self.legacy.get(i) {
            Some(legacy::Source::Sorted(b)) => return Ok(b.clone()),
            Some(legacy::Source::Disk(j)) => *j,
            None => i,
        };
        if let Some(b) = self.cache.get(self.cache_id, i as u32) {
            return Ok(b);
        }
        // (A query's read from the file, counted for the statistics; compaction's aren't.)
        let query = fill;
        let fill = fill && !super::in_read_once();
        // (A bulk read's block goes through a ring in a full cache: `BlockCache::insert_bulk`.)
        let bulk = fill && super::in_bulk_read();
        // (A block going into the cache has its buffer in the cache's own memory, `cache::Buf`.)
        let buf = |n: usize| self.cache.buffer(self.cache_id, i as u32, n, bulk);
        let dead = self.dead.as_ref().and_then(|d| d.block(physical));
        let block = self.raw_block_in(i, (fill && dead.is_none()).then_some(&buf as &dyn Fn(usize) -> Option<Buf>))?;
        if query {
            // (The bytes read from the file: the block as stored.)
            super::note_read(self.index.key(i), self.index.at[i].1 as usize);
        }
        let mut block = match dead {
            Some(dead) => block.without(dead),
            None => block,
        };
        if !fill {
            return Ok(Arc::new(block));
        }
        if !block.pooled
            && let Some(b) = buf(block.data.len())
        {
            block = block.moved_to(b);
        }
        let block = Arc::new(block);
        let size = block.mem_bytes();
        if bulk {
            self.cache.insert_bulk(self.cache_id, i as u32, block.clone(), size);
        } else {
            self.cache.insert(self.cache_id, i as u32, block.clone(), size);
        }
        Ok(block)
    }

    /// Block `i` as the file holds it, its dead entries too (they are in their places: what
    /// `DeadSet` counts), read from the file without the cache.
    pub fn raw_block(&self, i: usize) -> Result<Block> {
        self.raw_block_in(i, None)
    }

    /// `raw_block`, its buffer `into`'s when that gives one (`Block::load`).
    fn raw_block_in(&self, i: usize, into: Option<&dyn Fn(usize) -> Option<Buf>>) -> Result<Block> {
        self.with_body(i, |raw| match self.meta.commit_ts {
            _ if self.v2 => {
                let mut b = Block::load(raw, self.index.key(i), into.filter(|_| self.retag.is_none()))?;
                // (A linked run of format 2: one version for every key, the block's, which
                // is the commit's.)
                if let Some(ts) = self.meta.commit_ts {
                    b.ts = (!ts).to_be_bytes();
                }
                Ok(match &self.retag {
                    Some(cid) => b.tagged(cid),
                    None => b,
                })
            }
            Some(ts) => Block::decode_linked(raw, ts),
            None => Block::decode_with(raw, None, RLOG),
        })
    }

    /// Block `i`'s body as stored, checked (its crc) and decompressed.
    #[cfg(test)]
    pub(crate) fn body(&self, i: usize) -> Result<Vec<u8>> {
        self.with_body(i, |b| Ok(b.to_vec()))
    }

    /// `f` of block `i`'s body as stored, checked (its crc) and decompressed, in a kept
    /// `Scratch`'s buffers.
    fn with_body<R>(&self, i: usize, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        let key = self.ddict.as_ref().map_or(0, |d| std::ptr::from_ref(d) as usize);
        let mut s = scratch(key);
        let r = self.body_in(i, &mut s, f);
        keep(s);
        r
    }

    fn body_in<R>(&self, i: usize, s: &mut Scratch, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        let (off, len, _) = self.index.at[i];
        let len = len as usize;
        if s.read.len() < len {
            s.read.resize(len, 0);
        }
        let buf = &mut s.read[..len];
        self.file.read_exact_at(buf, off)?;
        if len < 5 {
            return Err(internal("sst block too short"));
        }
        let crc_pos = len - 4;
        let crc = u32::from_le_bytes(buf[crc_pos..].try_into().unwrap());
        if crc32fast::hash(&buf[..crc_pos]) != crc {
            return Err(crate::error::Error::new(
                crate::error::code::DATA_CORRUPTED,
                format!("checksum mismatch in {} block {i}", self.path.display()),
            ));
        }
        // (A compressed block's raw length; a raw block's first bytes, unused.)
        let n = u32::from_le_bytes(buf[1..5].try_into().unwrap()) as usize;
        let src = &buf[5..crc_pos];
        let zstd_err = |e: usize| internal(format!("zstd: {}", zstd::zstd_safe::get_error_name(e)));
        match (buf[0], &self.ddict) {
            (0, _) => return f(&buf[1..crc_pos]),
            (1, _) => {
                s.out.clear();
                s.out.reserve(n);
                // (Its dictionary, if it had one, is no longer the context's.)
                s.dict = 0;
                s.dctx.decompress(&mut s.out, src).map_err(zstd_err)?;
            }
            (2, _) if self.v2 => {
                s.out.clear();
                s.out.resize(n, 0);
                let got = lz4_flex::block::decompress_into(src, &mut s.out).map_err(|e| internal(format!("lz4: {e}")))?;
                s.out.truncate(got);
            }
            (3, Some(d)) => {
                s.out.clear();
                s.out.reserve(n);
                let r = s.dctx.decompress_using_ddict(&mut s.out, src, d.as_ddict());
                s.dict = std::ptr::from_ref(d) as usize;
                r.map_err(zstd_err)?;
            }
            _ => return Err(internal("unknown block compression")),
        }
        if s.out.len() != n {
            return Err(internal("bad sst block"));
        }
        f(&s.out)
    }
}

/// A file's blocks: each one's last key (one buffer), offset and length. A point read's
/// `find` searches `words`, one number per block: a search over the keys themselves
/// (a vector each) missed the cache at every step, a sixth of TPC-H q20's fetches.
#[derive(Default)]
struct BlockIndex {
    keys: Vec<u8>,
    ends: Vec<u32>,
    /// Each block's offset, stored length and entry count (format 2's index records it;
    /// format 1's: 0, not known).
    at: Vec<(u64, u32, u32)>,
    /// Common length of all block separators, or zero for a mixed index.
    width: usize,
    /// The bytes every last key starts with.
    common: usize,
    /// Each last key's 8 bytes after `common`, as a big-endian number (zeros past its
    /// end): a smaller word is a smaller key; equal words leave it to the keys.
    words: Vec<u64>,
    /// Every `TOP`th word: the search starts here (a few cache lines), then reads one run
    /// of `TOP` words.
    top: Vec<u64>,
    /// Each last key's next 8 bytes, after its word, where more than `RUN` blocks share a
    /// word (else empty): blocks of one word share those 8 bytes too, so their keys order
    /// as these do. (Where a file holds more than one relation, `common` stops in the
    /// relations' prefix: every block of pgbench's accounts had one word, and a point read's
    /// search went on to the keys, ~16 `memcmp` compares, ~1,100 instructions.)
    words2: Vec<u64>,
}

/// The longest run of equal words `find` compares the keys of.
const RUN: usize = 8;

const TOP: usize = 64;

/// Ask for the first `lines` cache lines of `b` ahead of their use: a hint, which the
/// hardware's own prefetching follows on from (nothing on other targets).
#[inline(always)]
fn prefetch(b: &[u8], lines: usize) {
    #[cfg(target_arch = "x86_64")]
    for off in (0..b.len().min(lines * 64)).step_by(64) {
        // SAFETY: the address is inside `b`; a prefetch reads nothing the program sees.
        unsafe { std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(b.as_ptr().add(off).cast()) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (b, lines);
}

#[inline]
fn word(b: &[u8]) -> u64 {
    // (8 bytes there: one load. A copy of up to 8 was a call to memcpy, the length in a register:
    // a seek's restart search and its block index's took one or two a key.)
    if let Some(x) = b.first_chunk::<8>() {
        return u64::from_be_bytes(*x);
    }
    let mut w = [0u8; 8];
    let n = b.len().min(8);
    w[..n].copy_from_slice(&b[..n]);
    u64::from_be_bytes(w)
}

impl BlockIndex {
    fn key(&self, i: usize) -> &[u8] {
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.keys[start..self.ends[i] as usize]
    }

    /// The index of its first `blocks` blocks alone.
    fn truncate(&mut self, blocks: usize) {
        self.keys.truncate(self.ends[blocks - 1] as usize);
        self.ends.truncate(blocks);
        self.at.truncate(blocks);
        self.index_words();
    }

    fn index_words(&mut self) {
        let n = self.ends.len();
        if n == 0 {
            return;
        }
        // (Sorted keys: what the first and last share, all share.)
        let (a, b) = (self.key(0), self.key(n - 1));
        let width = a.len();
        self.common = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        self.width = if self.ends.windows(2).all(|e| (e[1] - e[0]) as usize == width) {
            width
        } else {
            0
        };
        let words: Vec<u64> = (0..n).map(|i| word(self.key(i).get(self.common..).unwrap_or_default())).collect();
        self.top = words.iter().step_by(TOP).copied().collect();
        let long = words.windows(RUN + 1).any(|r| r[0] == r[RUN]);
        self.words2 = if long { (0..n).map(|i| word(self.key(i).get(self.common + 8..).unwrap_or_default())).collect() } else { Vec::new() };
        self.words = words;
    }

    /// The first block whose last key is >= `key` (`at.len()`: none). (Inlined into every
    /// seek as before `SstReader::may_hold_range` called it too.)
    #[inline(always)]
    fn find(&self, key: &[u8]) -> usize {
        self.find_inner::<false>(key)
    }

    /// Estimate the block from the high bits of the first and last
    /// words. In a file of consecutive row IDs it is usually within
    /// two of the estimate rounded up. Accept only if the window
    /// brackets the first word >= `w`. Ties still use the full search.
    #[inline]
    fn near(&self, w: u64) -> Option<usize> {
        let n = self.words.len();
        if n < TOP {
            return None;
        }
        let first = self.words[0] >> 32;
        let span = (self.words[n - 1] >> 32) - first;
        if span == 0 {
            return None;
        }
        let offset = (w >> 32).checked_sub(first)?;
        let guess = (offset.checked_mul((n - 1) as u64)? / span) as usize;
        let start = guess.checked_sub(2)?;
        let a = self.words.get(start..)?.first_chunk::<6>()?;
        if a[0] >= w || a[5] < w {
            return None;
        }
        let before = a[1..5].iter().filter(|&&x| x < w).count();
        Some(start + 1 + before)
    }

    #[inline(always)]
    fn find_inner<const BATCH: bool>(&self, key: &[u8]) -> usize {
        let n = self.words.len();
        if n == 0 {
            return 0;
        }
        let c = self.common;
        let m = c.min(key.len());
        match key[..m].cmp(&self.key(0)[..m]) {
            std::cmp::Ordering::Less => return 0,
            std::cmp::Ordering::Greater => return n,
            // (A prefix of what every last key starts with: below them all.)
            std::cmp::Ordering::Equal if key.len() < c => return 0,
            std::cmp::Ordering::Equal => {}
        }
        let w = word(&key[c..]);
        let lo = if BATCH && let Some(i) = self.near(w) {
            i
        } else {
            // The first word >= w is after the last sample below it and
            // at or before the next. Sample j is words[j * TOP].
            let j = self.top.partition_point(|&x| x < w);
            let from = if j == 0 { 0 } else { (j - 1) * TOP + 1 };
            let to = (j * TOP + 1).min(n);
            from + self.words[from..to].partition_point(|&x| x < w)
        };
        // (Equal words are few but for keys alike in their first 8 bytes past `common`.)
        let mut hi = lo;
        let (mut a, mut b) = loop {
            if hi == n || self.words[hi] != w {
                break (lo, hi);
            }
            hi += 1;
            if hi - lo > RUN {
                if self.words2.is_empty() {
                    break (lo, lo + self.words[lo..].partition_point(|&x| x == w));
                }
                // (A long run: by the next 8 bytes, then the keys of those equal in them too. Past
                // `lo`, the run's blocks below `key` by them are first, then the run's others,
                // then the blocks past the run.)
                let w2 = word(key.get(c + 8..).unwrap_or_default());
                let (words, words2) = (&self.words[..n], &self.words2[..n]);
                let (mut a, mut z) = (lo, n);
                while a < z {
                    let m = (a + z) / 2;
                    if words[m] == w && words2[m] < w2 {
                        a = m + 1;
                    } else {
                        z = m;
                    }
                }
                // (Then the blocks equal in both: few, as above.)
                let mut b = a;
                while b < n && words[b] == w && words2[b] == w2 {
                    b += 1;
                    if b - a > RUN {
                        z = n;
                        while b < z {
                            let m = (b + z) / 2;
                            if words[m] == w && words2[m] == w2 {
                                b = m + 1;
                            } else {
                                z = m;
                            }
                        }
                        break;
                    }
                }
                break (a, b);
            }
        };
        while a < b {
            let mid = (a + b) / 2;
            if self.key(mid) < key {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        a
    }
}

impl Drop for SstReader {
    fn drop(&mut self) {
        self.cache.forget_file(self.cache_id);
        let dead = || self.meta.dv.map(|g| dead_path(self.path.parent().unwrap_or(Path::new(".")), self.meta.id, g));
        if self.obsolete.load(Ordering::Acquire) {
            let _ = super::durable::remove_file(&self.path);
            if let Some(p) = dead() {
                let _ = super::durable::remove_file(&p);
            }
        } else if self.dead_obsolete.load(Ordering::Acquire)
            && let Some(p) = dead()
        {
            let _ = super::durable::remove_file(&p);
        }
    }
}

#[cfg(test)]
mod study;

#[cfg(test)]
mod tests {
    use super::*;

    /// `BlockIndex::find` is the first last key >= the key, as a search over the keys is:
    /// keys that share long prefixes, differ past the word, are prefixes of each other or
    /// of the common part, and keys outside the range.
    #[test]
    fn block_index_find() {
        let mut seed = 7u64;
        let mut long = 0;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for case in 0..200 {
            let pre: Vec<u8> = (0..rnd(6)).map(|_| rnd(3) as u8).collect();
            let mut keys: Vec<Vec<u8>> = (0..1 + rnd(if case % 3 == 0 { 40 } else { 400 }))
                .map(|_| {
                    let mut k = pre.clone();
                    // (Most keys alike in the 8 bytes past what the first and last share: long
                    // runs of one word, `words2`.)
                    if case % 4 == 3 {
                        k.push(if rnd(40) == 0 { rnd(3) as u8 } else { 1 });
                        k.extend_from_slice(&[2, 3, 4, 5, 6, 7, 8][..rnd(8) as usize]);
                    }
                    k.extend((0..rnd(14)).map(|_| if case % 2 == 0 { rnd(3) as u8 } else { rnd(256) as u8 }));
                    k
                })
                .collect();
            keys.sort();
            keys.dedup();
            let mut ix = BlockIndex { keys: Vec::new(), ends: Vec::new(), at: Vec::new(), width: 0, common: 0, words: Vec::new(), top: Vec::new(), words2: Vec::new() };
            for k in &keys {
                ix.keys.extend_from_slice(k);
                ix.ends.push(ix.keys.len() as u32);
                ix.at.push((0, 0, 0));
            }
            ix.index_words();
            for _ in 0..60 {
                let mut probe = if rnd(2) == 0 { pre.clone() } else { keys[rnd(keys.len() as u64) as usize].clone() };
                probe.truncate(rnd(probe.len() as u64 + 1) as usize);
                probe.extend((0..rnd(12)).map(|_| rnd(4) as u8));
                let want = keys.partition_point(|k| k.as_slice() < probe.as_slice());
                assert_eq!(ix.find_inner::<true>(&probe), want);
                assert_eq!(ix.find(&probe), want, "{keys:?} {probe:?}");
            }
            for (i, k) in keys.iter().enumerate() {
                assert_eq!(ix.find_inner::<true>(k), i);
                assert_eq!(ix.find(k), i);
            }
            long += !ix.words2.is_empty() as usize;
        }
        assert!(long > 10, "{long}");
    }

    /// A nearly uniform series, a gap and a run of equal leading words.
    /// Search between blocks as well as on both sides of each version.
    #[test]
    fn batched_block_bounds() {
        let key = |id: u32, version: u64| [id.to_be_bytes().as_slice(), &version.to_be_bytes()].concat();
        for gap in [0, 1000] {
            let mut ix = BlockIndex { keys: Vec::new(), ends: Vec::new(), at: Vec::new(), width: 0, common: 0, words: Vec::new(), top: Vec::new(), words2: Vec::new() };
            let mut keys = Vec::new();
            for i in 1..=256 {
                let id = i * 5 + if i > 100 { gap } else { 0 };
                let versions = if gap != 0 && i == 180 { 12 } else { 1 };
                for v in 1..=versions {
                    let k = key(id, v * 2);
                    ix.keys.extend_from_slice(&k);
                    ix.ends.push(ix.keys.len() as u32);
                    keys.push(k);
                }
            }
            ix.index_words();
            for id in 0..=1281 + gap {
                for v in [0, 2, 13, 25] {
                    let probe = key(id, v);
                    let want = keys.partition_point(|k| k < &probe);
                    assert_eq!(ix.find_inner::<true>(&probe), want, "gap {gap}, id {id}, version {v}");
                }
            }
        }
    }

    /// A full cache's bulk read goes through a ring (`BlockCache::insert_bulk`): the block it
    /// just read is in the cache for another reader, a block another reader read there stays,
    /// and the scan leaves no more of its blocks than the ring holds and pushes out nothing that
    /// was read twice.
    #[test]
    fn bulk_reads_go_through_a_ring() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(16 << 20);
        let file = |id: u64, table: u8, n: u32| {
            let mut w = SstWriter::create(dir.path(), id, true).unwrap();
            for i in 0..n {
                let mut k = vec![0, 0, 0x40, table, 0, 0, 0, 0];
                k.extend_from_slice(&i.to_be_bytes());
                k.extend_from_slice(&(!5u64).to_be_bytes());
                w.add(&k, Some(&[i as u8; 1000][..])).unwrap();
            }
            SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap()
        };
        // (About 25 MB each in the cache, which holds 16.)
        let (hot, fill, big) = (file(1, 1, 1000), file(2, 2, 24_000), file(3, 3, 24_000));
        let cached = |r: &SstReader| (0..r.block_count()).filter(|&i| r.cache.contains(r.cache_id, i as u32)).collect::<Vec<_>>();
        crate::storage::bulk_read(|| (0..fill.block_count()).for_each(|i| drop(fill.block(i).unwrap())));
        assert!(cached(&fill).len() > fill.block_count() / 2);
        for _ in 0..2 {
            (0..hot.block_count()).for_each(|i| drop(hot.block(i).unwrap()));
        }
        let read = big.block_count() / 2;
        crate::storage::bulk_read(|| {
            for i in 0..big.block_count() {
                drop(big.block(i).unwrap());
                if i == read {
                    assert!(big.cache.contains(big.cache_id, i as u32));
                    drop(big.cache.get(big.cache_id, i as u32).unwrap());
                }
            }
        });
        assert_eq!(cached(&hot).len(), hot.block_count());
        // (The rings, about 30 blocks here, and what room evictions left: not the 16 MB the scan
        // would fill.)
        let left = cached(&big);
        assert!(left.contains(&read) && left.len() < big.block_count() / 20, "{} of {}", left.len(), big.block_count());
    }

    /// A value of a block's size or more is a block of its own, which a range's check by
    /// the block index alone (`may_hold_range`) tells holds nothing before it.
    #[test]
    fn a_big_value_is_a_block_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let k = |i: u32| {
            let mut k = vec![0, 0, 0, 0, 0, 0, 0, 0x29];
            k.extend_from_slice(&i.to_be_bytes());
            k.extend_from_slice(&(!5u64).to_be_bytes());
            k
        };
        let mut w = SstWriter::create(dir.path(), 1, true).unwrap();
        let big = vec![7u8; 1 << 20];
        for i in (0..20).chain([30]).chain(40..43) {
            w.add(&k(i), Some(if i == 30 { &big[..] } else { &[1u8; 100][..] })).unwrap();
        }
        let r = SstReader::open(dir.path(), w.finish().unwrap(), BlockCache::new(16 << 20)).unwrap();
        let counts: Vec<u32> = r.index.at.iter().map(|a| a.2).collect();
        assert_eq!(counts, [20, 1, 3]);
        let u = |i: u32| user_key(&k(i)).to_vec();
        assert!(!r.may_hold_range(&u(21), &u(30)));
        assert!(r.may_hold_range(&u(21), &u(31)) && r.may_hold_range(&u(5), &u(6)) && r.may_hold_range(&u(21), &[]));
        assert!(!r.may_hold_range(&u(50), &u(60)));
        let (b, mut pos) = (r.block(1).unwrap(), BlockPos::default());
        b.seek(&k(30), &mut pos);
        assert_eq!(b.value(&pos).unwrap().len(), 1 << 20);
    }

    /// A writer of column blocks (storage format 5) ends a block whose last row is past twice
    /// its target apart as format 4's does: the rows before it a column block, the big row a
    /// block of its own, every row read back as it was written.
    #[test]
    fn a_big_row_ends_a_column_block_apart() {
        use crate::types::Value;
        let dir = tempfile::tempdir().unwrap();
        let k = |i: u32| {
            let mut k = vec![0, 0, 0, 0, 0, 0, 0, 0x29];
            k.extend_from_slice(&i.to_be_bytes());
            k.extend_from_slice(&(!5u64).to_be_bytes());
            k
        };
        let row = |i: u32, n: usize| {
            let mut b = vec![super::super::row::ROW_HEADER];
            put_varint(&mut b, 7);
            b.extend(super::super::row::encode_row(&[Value::Int4(i as i32), Value::Text("x".repeat(n).into())]));
            b
        };
        let ids: Vec<u32> = (0..20).chain([30]).chain(40..43).collect();
        let rows: Vec<Vec<u8>> = ids.iter().map(|&i| row(i, if i == 30 { 1 << 20 } else { 90 })).collect();
        let mut w = SstWriter::create(dir.path(), 1, true).unwrap();
        w.colblocks();
        for (&i, v) in ids.iter().zip(&rows) {
            w.add(&k(i), Some(&v[..])).unwrap();
        }
        let r = SstReader::open(dir.path(), w.finish().unwrap(), BlockCache::new(16 << 20)).unwrap();
        let counts: Vec<u32> = r.index.at.iter().map(|a| a.2).collect();
        assert_eq!(counts, [20, 1, 3]);
        assert!(r.block(0).unwrap().is_cols());
        let mut got = Vec::new();
        for b in 0..counts.len() {
            let e = r.block(b).unwrap().expand();
            for j in 0..e.len() {
                got.push((e.key(j).to_vec(), e.value_ref(j).unwrap().to_vec()));
            }
        }
        let want: Vec<(Vec<u8>, Vec<u8>)> = ids.iter().zip(&rows).map(|(&i, v)| (k(i), v.clone())).collect();
        assert_eq!(got, want);
    }

    /// `add_index_entry` writes the file `add` writes of the same entries, byte for byte, with
    /// the same metadata: entries a block apart and at restarts, tails of every length, a
    /// user key that begins with the one before, entries of a second version, a table prefix
    /// the keys don't start with (a value that isn't derived), a writer that isn't an index
    /// run.
    #[test]
    fn index_entries_append_as_added() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move |m: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % m
        };
        // (User key, version, tail length), in key order.
        let mut entries: Vec<(Vec<u8>, [u8; 8], usize)> = Vec::new();
        let mut id = 0u64;
        for i in 0..30_000u32 {
            id += 1 + next(3) * next(2) * 1000;
            let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0, 3, 0x20];
            k.extend_from_slice(&(id ^ 1 << 63).to_be_bytes());
            k.extend_from_slice(&(i as u64 * 7).to_be_bytes()[next(8) as usize..]);
            let version = (!(5 + (i > 20_000 && next(50) == 0) as u64)).to_be_bytes();
            let tail = next(k.len() as u64 - 7) as usize;
            entries.push((k.clone(), version, tail));
            // (A key that begins with the one before.)
            if next(97) == 0 {
                k.extend_from_slice(&[0, 9]);
                entries.push((k, version, 2));
            }
        }
        for (table, index_run) in [([0, 0, 0x40, 0x41, 0, 0, 0, 0], true), ([0, 0, 0x40, 0x42, 0, 0, 0, 0], true), ([0, 0, 0x40, 0x41, 0, 0, 0, 0], false)] {
            let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let writer = |dir: &Path| {
                let mut w = SstWriter::create_run(dir, 1, true).unwrap();
                if index_run {
                    w.index_run();
                }
                w
            };
            let (mut wa, mut wb) = (writer(a.path()), writer(b.path()));
            for (k, version, tail) in &entries {
                wa.add(&[&k[..], &version[..]].concat(), Some(&[&table[..], &k[k.len() - tail..]].concat())).unwrap();
                wb.add_index_entry(k, version, &table, *tail).unwrap();
                assert_eq!(wa.last_key(), wb.last_key());
            }
            let (ma, mb) = (wa.finish().unwrap(), wb.finish().unwrap());
            assert_eq!(format!("{ma:?}"), format!("{mb:?}"), "{table:?} {index_run}");
            let read = |dir: &Path| std::fs::read(sst_path(dir, 1)).unwrap();
            assert!(read(a.path()) == read(b.path()), "{table:?} {index_run}: the files differ");
            // (And the entries read back.)
            let r = SstReader::open(b.path(), mb, BlockCache::new(1 << 20)).unwrap();
            assert_eq!(r.meta.entries as usize, entries.len());
        }
    }

    /// A file of index entries alone has no bloom filter (every key passes); one with rows
    /// has one that passes every key it holds.
    #[test]
    fn index_entry_files_have_no_bloom_filter() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(1 << 20);
        let key = |index: u8, i: u32| {
            let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0, index];
            k.extend_from_slice(&i.to_be_bytes());
            k.extend_from_slice(&(!5u64).to_be_bytes());
            k
        };
        for (id, index) in [(1, 3u8), (2, 0)] {
            let mut w = SstWriter::create(dir.path(), id, true).unwrap();
            for i in 0..5000 {
                w.add(&key(index, i), Some(&b"v"[..])).unwrap();
            }
            let r = SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap();
            assert_eq!(r.bloom.is_empty(), index != 0);
            assert!((0..5000).all(|i| r.may_contain(user_key(&key(index, i)))));
            let passed = (5000..15000).filter(|&i| r.may_contain(user_key(&key(index, i)))).count();
            assert!(if index != 0 { passed == 10000 } else { passed < 500 }, "{passed}");
        }
    }

    /// `SstWriter::add_deletion` writes what `add` of the whole key writes.
    #[test]
    fn add_deletion_writes_what_add_writes() {
        // Runs of deletions in key order, of index entries (no filter) and of rows (a filter),
        // keys of 8 to 40 bytes with shared prefixes, several blocks: `add_deletion` and `add`
        // of the whole keys make the same file, byte for byte.
        let dir = tempfile::tempdir().unwrap();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let version = (!77u64).to_be_bytes();
        for (case, (index, len)) in [(true, 17usize), (true, 25), (false, 17), (true, 40), (true, 8)].into_iter().enumerate() {
            let prefix: [u8; 8] = if index { [0, 0, 0, 9, 0, 0, 0, 2] } else { [0, 0, 0, 9, 0, 0, 0, 0] };
            let mut keys: Vec<Vec<u8>> = (0..5_000)
                .map(|_| {
                    let mut k = prefix[..len.min(8)].to_vec();
                    while k.len() < len {
                        k.push((next() % 4) as u8);
                    }
                    k
                })
                .collect();
            keys.sort();
            keys.dedup();
            let write = |id: u64, fast: bool| {
                let mut w = SstWriter::create_run(dir.path(), id, false).unwrap();
                if index {
                    w.index_run();
                }
                for k in &keys {
                    match fast {
                        true => w.add_deletion(k, &version).unwrap(),
                        false => w.add(&[&k[..], &version[..]].concat(), None).unwrap(),
                    }
                }
                w.finish().unwrap();
                std::fs::read(sst_path(dir.path(), id)).unwrap()
            };
            let (a, b) = (write(2 * case as u64 + 1, false), write(2 * case as u64 + 2, true));
            assert!(a == b, "case {case}: index {index}, keys of {len} bytes");
        }
    }

    /// A CREATE TABLE AS run with consecutive row ids. Across restarts,
    /// page and id byte boundaries, everything up through the block index
    /// should be identical to adding the entries one by one.
    #[test]
    fn dense_heap_run_matches_rows_without_a_filter() {
        let dir = tempfile::tempdir().unwrap();
        let write = |id, dense| {
            let mut w = SstWriter::create_run(dir.path(), id, true).unwrap();
            if dense {
                w.dense_heap_run();
            }
            let version = (!5u64).to_be_bytes();
            for i in 64_000..68_000 {
                let mut k = crate::storage::keys::index_prefix(16385, 0);
                crate::storage::keys::encode_index_int(&mut k, i, false);
                let value = vec![i as u8; (i % 131 + 1) as usize];
                if dense {
                    w.add_row(&k, &version, &value).unwrap();
                } else {
                    k.extend_from_slice(&version);
                    w.add(&k, Some(&value)).unwrap();
                }
            }
            let r = SstReader::open(dir.path(), w.finish().unwrap(), BlockCache::new(1 << 20)).unwrap();
            assert_eq!(r.bloom.is_empty(), dense);
            assert_eq!(r.meta.entries, 4000);
            let mut data = std::fs::read(sst_path(dir.path(), id)).unwrap();
            data.truncate(data.len() - FOOTER2_LEN - r.bloom.len());
            data
        };
        assert!(write(1, false) == write(2, true));
    }

    /// `SstWriter::add_row` writes what `add` of the whole key and its value writes.
    #[test]
    fn add_row_writes_what_add_writes() {
        // Runs of rows in key order sharing a version, keys of 8 to 40 bytes with shared
        // prefixes, values of 1 to 300 bytes (some made to look derived from their key), several
        // blocks, a writer with a filter and one sized for it: `add_row` and `add` of the whole
        // keys make the same file, byte for byte.
        let dir = tempfile::tempdir().unwrap();
        let mut x: u64 = 0xD1B5_4A32_D192_ED03;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let version = (!91u64).to_be_bytes();
        for (case, (len, sized)) in [(17usize, false), (25, true), (40, false), (8, true), (17, true)].into_iter().enumerate() {
            let mut keys: Vec<Vec<u8>> = (0..4_000)
                .map(|_| {
                    let mut k = [0, 0, 0, 9, 0, 0, 0, 0][..len.min(8)].to_vec();
                    while k.len() < len {
                        k.push((next() % 4) as u8);
                    }
                    k
                })
                .collect();
            keys.sort();
            keys.dedup();
            let vals: Vec<Vec<u8>> = keys
                .iter()
                .map(|k| match next() % 9 {
                    // (A value made of the key's first 4 bytes, 4 zero bytes and its tail.)
                    0 if k.len() >= 8 => [&k[..4], &[0; 4], &k[k.len() - 2..]].concat(),
                    _ => (0..1 + next() % 300).map(|_| next() as u8).collect(),
                })
                .collect();
            let write = |id: u64, fast: bool| {
                // (The writer `Store::rewrite_writer` makes: format 2, LZ4.)
                let mut w = SstWriter::create_with(dir.path(), id, Codec::Lz4, true).unwrap();
                if sized {
                    w.expect_keys(keys.len());
                }
                for (k, v) in keys.iter().zip(&vals) {
                    match fast {
                        true => w.add_row(k, &version, v).unwrap(),
                        false => w.add(&[&k[..], &version[..]].concat(), Some(v)).unwrap(),
                    }
                }
                w.finish().unwrap();
                std::fs::read(sst_path(dir.path(), id)).unwrap()
            };
            let (a, b) = (write(2 * case as u64 + 101, false), write(2 * case as u64 + 102, true));
            assert!(a == b, "case {case}: keys of {len} bytes, filter sized {sized}");
        }
    }

    /// `common_prefix` is the bytes two keys start with alike, whatever their lengths and
    /// wherever they differ; format 2's bloom hash spreads keys alike but in one byte (each
    /// byte of a word, past a word, in a tail) over its bits.
    #[test]
    fn common_prefix_and_hash64_2() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..20_000 {
            let n = (next() % 40) as usize;
            let a: Vec<u8> = (0..n).map(|_| (next() % 3) as u8).collect();
            let mut b = a.clone();
            b.truncate((next() % (n as u64 + 1)) as usize);
            if next() % 2 == 0 && !b.is_empty() {
                let i = (next() % b.len() as u64) as usize;
                b[i] ^= 1 + (next() % 255) as u8;
            }
            b.extend((0..next() % 5).map(|_| (next() % 3) as u8));
            let want = a.iter().zip(&b).take_while(|(p, q)| p == q).count();
            assert_eq!(common_prefix(&a, &b), want, "{a:?} {b:?}");
            // The merges' comparisons without calls: as the slices', bytes past a key's end
            // in its buffer anything.
            assert_eq!(short_eq(&a, &b), a == b, "{a:?} {b:?}");
            assert_eq!(short_cmp(&a, &b), a.cmp(&b), "{a:?} {b:?}");
            let (mut ka, mut kb) = ([0u8; ZK], [0u8; ZK]);
            ka.iter_mut().chain(kb.iter_mut()).for_each(|x| *x = next() as u8);
            ka[..a.len()].copy_from_slice(&a);
            kb[..b.len()].copy_from_slice(&b);
            let m = a.len().min(b.len());
            assert_eq!(cmp_words(&ka, &kb, m), a[..m].cmp(&b[..m]), "{a:?} {b:?}");
            if a.len() >= 8 && b.len() >= 8 {
                let split = |k: &[u8]| (user_key(k).to_vec(), !key_ts(k));
                assert_eq!(ZipBound::new(&b).past(&ka, a.len()), split(&a) >= split(&b), "{a:?} {b:?}");
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut ones = [0u32; 64];
        for len in [3usize, 8, 13, 17, 25] {
            for i in 0..len {
                for v in 0..=255u8 {
                    let mut k = vec![7u8; len];
                    k[i] = v;
                    let h = hash64_2(&k);
                    seen.insert(h);
                    (0..64).for_each(|bit| ones[bit] += (h >> bit & 1) as u32);
                }
            }
        }
        let n = seen.len() as u32;
        assert!(n > 16_000, "{n}");
        // (The value files' filters were written with: the last bytes zero-padded in a buffer.)
        let padded = |b: &[u8]| {
            const K: u64 = 0x9E37_79B9_7F4A_7C15;
            let mut h = (b.len() as u64).wrapping_mul(K);
            for w in b.chunks(8) {
                let mut t = [0u8; 8];
                t[..w.len()].copy_from_slice(w);
                h = (h ^ u64::from_le_bytes(t)).wrapping_mul(K).rotate_left(31);
            }
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            h ^ (h >> 33)
        };
        for len in 0..40 {
            for _ in 0..50 {
                let k: Vec<u8> = (0..len).map(|_| next() as u8).collect();
                assert_eq!(hash64_2(&k), padded(&k), "{k:?}");
            }
        }
        assert!(ones.iter().all(|&c| c > n * 2 / 5 && c < n * 3 / 5), "{ones:?}");
    }

    /// The bloom filter's bits must not change with how they are computed: files written
    /// before are read with the same bits.
    #[test]
    fn fast_mod_is_rem() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut ds: Vec<u64> = vec![1, 2, 3, 7, 64, 72, 1000, 8 * 1250, u32::MAX as u64, u64::MAX];
        for _ in 0..200 {
            let (a, b) = (next(), next());
            ds.push(a >> (b % 60));
        }
        for d in ds.into_iter().filter(|&d| d > 0) {
            let m = FastMod::new(d);
            for a in [0, 1, d - 1, d, d.wrapping_add(1), u64::MAX, u64::MAX - 1] {
                assert_eq!(m.rem(a), a % d, "{a} % {d}");
            }
            for _ in 0..2000 {
                let a = next();
                assert_eq!(m.rem(a), a % d, "{a} % {d}");
            }
        }
    }

    /// A filter's bits are those of the formula files were written with, wraps of the 64-bit
    /// sums included.
    #[test]
    fn bloom_bits_are_the_formulas() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut ns: Vec<u64> = vec![64, 72, 640, 8 * 1250, 8 * 125_001, 22_600_660];
        for _ in 0..50 {
            ns.push(64 + next() % (1 << 30));
        }
        for n in ns {
            let m = FastMod::new(n);
            for i in 0..3000 {
                let h = match i {
                    0 => 0,
                    1 => u64::MAX,
                    2 => u64::MAX - 5,
                    _ => next(),
                };
                let (h1, h2) = (h, (h >> 32) | 1);
                let want: Vec<usize> =
                    (0..BLOOM_K as u64).map(|i| (h1.wrapping_add(i.wrapping_mul(h2)) % n) as usize).collect();
                assert_eq!(bloom_bits(h, m).collect::<Vec<_>>(), want, "{h} in {n}");
            }
        }
    }

    /// A block's entries (keys sharing prefixes, tombstones) as the file's format has them,
    /// `restart` 0: every entry sharing with the one before (files written before restarts).
    fn block_bytes(ents: &[(Vec<u8>, Option<Vec<u8>>)], restart: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut prev: &[u8] = &[];
        for (i, (k, v)) in ents.iter().enumerate() {
            let shared = if i == 0 || restart > 0 && i % restart == 0 {
                0
            } else {
                prev.iter().zip(k).take_while(|(a, b)| a == b).count()
            };
            put_varint(&mut out, shared as u64);
            put_varint(&mut out, (k.len() - shared) as u64);
            put_varint(&mut out, v.as_ref().map_or(0, |v| v.len() as u64 + 1));
            out.extend_from_slice(&k[shared..]);
            out.extend_from_slice(v.as_deref().unwrap_or_default());
            prev = k;
        }
        out
    }

    #[test]
    fn index_prefix_seek_finds_first_even_across_restarts() {
        use crate::storage::keys::{index_prefix, put_int_key};

        let prefix = |v| {
            let mut k = index_prefix(31, 42);
            put_int_key(&mut k, v);
            k
        };
        let mut entries = Vec::new();
        for row in 0..96 {
            // Duplicate prefixes, including one straddling a restart. Cross a
            // byte boundary and mix in stored values, versions and a deletion.
            let mut k = prefix(210 + (row - i64::from(row >= 16) - i64::from(row >= 64)) * 3);
            put_int_key(&mut k, row);
            let mut v = index_prefix(31, 0);
            put_int_key(&mut v, row);
            let value = match row {
                37 => None,
                44 | 53 => Some(vec![1, 2, 3]),
                _ => Some(v),
            };
            entries.push((mvcc(&k, if row == 71 { 3 } else { 5 }), value));
        }
        let raw = block_bytes(&entries, RESTART);
        for rlog in [2, RLOG, 6] {
            let b = Block::decode_with(&raw, None, rlog).unwrap();
            let mut p = BlockPos::default();
            let k = prefix(213);
            assert!(b.try_index_prefix(b.restart_for(&k), &k, &mut p));
            let mut other = prefix(213);
            other[3] = 30;
            b.seek_prefix(&other, &mut p);
            assert_eq!(p.key(), entries[0].0);
            for id in 208..500 {
                let k = prefix(id);
                b.seek_prefix(&k, &mut p);
                let want = entries.partition_point(|(x, _)| x < &k);
                assert_eq!(p.index(), want, "probe {id}, rlog {rlog}");
                for (key, value) in entries[want..].iter().take(3) {
                    assert_eq!(p.key(), key);
                    assert_eq!(b.value_ref(&p), value.as_deref());
                    b.step(&mut p);
                }
            }
        }
    }

    /// A guessed entry is usable only if the visible version of the requested key is
    /// actually there. Check the following step too, as the next key can use seek_on.
    #[test]
    fn planned_seeks_find_the_first_visible_entry() {
        use crate::storage::keys::{index_prefix, put_int_key};

        let key = |table, id, ts| {
            let mut k = index_prefix(table, 0);
            put_int_key(&mut k, id);
            mvcc(&k, ts)
        };
        let mut entries = Vec::new();
        for id in 225..321 {
            // A hole, a newer version just before a restart and an older one
            // on it, a deletion, and lengths on either side of the varint boundary.
            if id == 232 {
                continue;
            }
            if id == 241 {
                entries.push((key(42, id, 11), Some(vec![1])));
            }
            let v = (id != 277).then(|| vec![id as u8; [0, 126, 127, 245][id as usize % 4]]);
            entries.push((key(42, id, 7), v));
        }
        let raw = block_bytes(&entries, RESTART);
        for rlog in [2, RLOG, 6] {
            let b = Block::decode_with(&raw, None, rlog).unwrap();
            let mut p = BlockPos::default();
            let hit = key(42, 299, 12);
            let at = b.plan_seek(&hit);
            assert_eq!(at, 74);
            assert!(b.try_row_at(at, &hit, &mut p));
            for id in 224..323 {
                for sk in [key(42, id, 6), key(42, id, 7), key(42, id, 12), key(41, id, 12)] {
                    let i = b.plan_seek(&sk);
                    let verified = b.seek_planned(i, &sk, &mut p);
                    let want = entries.partition_point(|(k, _)| k < &sk);
                    if verified {
                        assert_eq!(user_key(&entries[want].0), user_key(&sk));
                        assert!(key_ts(&entries[want].0) <= key_ts(&sk));
                    }
                    assert_eq!(p.index(), want, "id {id}, rlog {rlog}, plan {i}");
                    for (k, v) in entries[want..].iter().take(2) {
                        assert_eq!(p.key(), k);
                        assert_eq!(b.value_ref(&p), v.as_deref());
                        b.step(&mut p);
                    }
                }
            }
        }
    }

    /// Seeks, steps and positions of a block agree with its entries, whichever way it was
    /// written, and its expanded form too.
    #[test]
    fn block_positions() {
        let plain: Vec<(Vec<u8>, Option<Vec<u8>>)> = (0..300u32)
            .map(|i| {
                let k = format!("tbl/{:05}/{}", i * 3, "x".repeat((i % 7) as usize)).into_bytes();
                let v = (i % 11 != 0).then(|| format!("v{i}").into_bytes());
                (k, v)
            })
            .collect();
        // Index entries (the compact form's case): the index's prefix, a column, the row's
        // key and a version, mostly the block's; a value of the table's prefix and the row
        // key (derived), or something else; some short keys.
        let mut index: Vec<(Vec<u8>, Option<Vec<u8>>)> = (0..300u32)
            .map(|i| {
                let row = [0x20, 0x80, 0, 0, 0, 0, 0, (i / 3) as u8, (i % 3) as u8 * 7];
                let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0x40, 0x65, 0x20, (i / 50) as u8];
                k.extend_from_slice(&row);
                let ts: u64 = if i % 13 == 5 { 7 } else { 9 };
                k.extend_from_slice(&(!ts).to_be_bytes());
                let mut v = vec![0, 0, 0x40, 0x41, 0, 0, 0, 0];
                v.extend_from_slice(&row[(i % 4) as usize..]);
                match i % 17 {
                    3 => (vec![1, (i % 256) as u8], Some(b"short".to_vec())),
                    4 => (k, None),
                    5 => (k, Some(b"other".to_vec())),
                    6 => (k, Some(v[..6].to_vec())),
                    _ => (k, Some(v)),
                }
            })
            .collect();
        index.sort();
        index.dedup_by(|a, b| a.0 == b.0);
        let raw = block_bytes(&index, RESTART).len();
        let compact = Block::decode(Bytes::from(block_bytes(&index, RESTART))).unwrap();
        assert!(compact.derived && compact.data.len() * 2 < raw, "{} of {raw}", compact.data.len());
        for (ents, restart) in [(&plain, 0), (&plain, RESTART), (&plain, 5), (&index, RESTART), (&index, 3)] {
            let b = Block::decode(Bytes::from(block_bytes(ents, restart))).unwrap();
            assert_eq!(b.len(), ents.len());
            assert_eq!(b.last_key(), Some(ents.last().unwrap().0.as_slice()));
            let mut pos = BlockPos::default();
            b.at(0, &mut pos);
            for (i, (k, v)) in ents.iter().enumerate() {
                assert_eq!((pos.index(), pos.key()), (i, k.as_slice()));
                assert_eq!(b.value_ref(&pos), v.as_deref());
                let mut at = BlockPos::default();
                b.at(i, &mut at);
                assert_eq!(at.key(), k.as_slice());
                assert_eq!(b.value(&at).as_deref(), v.as_deref());
                b.step(&mut pos);
            }
            assert_eq!(pos.index(), b.len());
            let e = b.expand();
            for (i, (k, v)) in ents.iter().enumerate() {
                assert_eq!((e.key(i), e.value_ref(i)), (k.as_slice(), v.as_deref()));
                // Keys just below, at and just above each one.
                let mut below = k.clone();
                below.pop();
                let mut above = k.clone();
                above.push(0);
                // (And one below it in its last byte: inside an index entry's version.)
                let mut less = k.clone();
                if let Some(x) = less.last_mut() {
                    *x = x.wrapping_sub(1);
                }
                for probe in [below, k.clone(), above, less] {
                    let want = ents.iter().position(|(k, _)| *k >= probe).unwrap_or(ents.len());
                    b.seek(&probe, &mut pos);
                    assert_eq!(pos.index(), want, "{restart} {probe:?}");
                    assert_eq!(e.seek(&probe), want);
                    // (`seek_on` from places before, at and after it finds the same entry.)
                    for j in [0, want.saturating_sub(5), want.saturating_sub(1), want, want + 1, want + 17] {
                        if j >= ents.len() {
                            continue;
                        }
                        let mut from = BlockPos::default();
                        b.at(j, &mut from);
                        b.seek_on(&probe, &mut from);
                        assert_eq!(from.index(), want, "seek_on from {j}: {restart} {probe:?}");
                        if want < ents.len() {
                            assert_eq!(from.key(), ents[want].0.as_slice());
                            assert_eq!(b.value_ref(&from), ents[want].1.as_deref());
                        }
                    }
                    if want < ents.len() {
                        assert_eq!(pos.key(), ents[want].0.as_slice());
                        assert_eq!(b.value_ref(&pos), ents[want].1.as_deref());
                        // (A cursor goes on from a seek's place.)
                        let mut next = pos.clone();
                        b.step(&mut next);
                        if want + 1 < ents.len() {
                            assert_eq!(next.key(), ents[want + 1].0.as_slice());
                        }
                    }
                }
            }
            b.seek(b"", &mut pos);
            assert_eq!(pos.index(), 0);
            b.seek(&[0xFF], &mut pos);
            assert_eq!(pos.index(), b.len());
        }
    }

    /// Every entry of a block, by a cursor from its start.
    fn entries_of(b: &Block) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let mut out = Vec::new();
        let mut pos = BlockPos::default();
        b.at(0, &mut pos);
        while pos.index() < b.len() {
            out.push((pos.key().to_vec(), b.value_ref(&pos).map(<[u8]>::to_vec)));
            b.step(&mut pos);
        }
        out
    }

    // Independent of the reader comparator. A short codec-test key
    // has no user part, and sorts by its entire stored suffix.
    fn mixed_order(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
        a.split_at(a.len().saturating_sub(8)).cmp(&b.split_at(b.len().saturating_sub(8)))
    }

    /// Sorted entries of every kind a file holds: a table's rows, an index's entries (derived
    /// values, other values, tombstones), the store's own keys (some too short for a version),
    /// versions not the block's.
    fn mixed_entries() -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let mut seed = 11u64;
        let mut rnd = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut ents: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for i in 0..20_000u32 {
            let ts: u64 = if rnd(9) == 0 { 3 + rnd(4) } else { 40 };
            let (k, v) = match i % 3 {
                // A table's rows.
                0 => {
                    let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0, 0, 0x20];
                    k.extend_from_slice(&(i as u64).to_be_bytes());
                    let v: Vec<u8> = (0..rnd(60)).map(|_| rnd(7) as u8).collect();
                    (k, Some(v))
                }
                // An index's entries, the row's key as the value (derived) or not.
                1 => {
                    let row = (i as u64 / 3).to_be_bytes();
                    let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0x40, 0x65, 0x20, (i / 500) as u8, 0x20];
                    k.extend_from_slice(&row);
                    let mut v = vec![0, 0, 0x40, 0x41, 0, 0, 0, 0, 0x20];
                    v.extend_from_slice(&row);
                    (k, if rnd(11) == 0 { None } else if rnd(13) == 0 { Some(b"other".to_vec()) } else { Some(v) })
                }
                // The store's own keys, some short.
                _ => ((0..1 + rnd(12)).map(|_| rnd(3) as u8).collect(), Some(vec![i as u8; rnd(40) as usize])),
            };
            let mut k = k;
            if i % 3 != 2 || k.len() > 6 {
                k.extend_from_slice(&(!ts).to_be_bytes());
            }
            ents.push((k, v));
        }
        ents.sort_by(|a, b| mixed_order(&a.0, &b.0));
        ents.dedup_by(|a, b| a.0 == b.0);
        ents
    }

    /// The same entries written in format 1 and format 2 (each codec) read the same, block by
    /// block: keys, values (derived index values, tombstones, versions not the block's, keys
    /// too short for one), positions, seeks, and the blocks' cache form byte for byte.
    #[test]
    fn format2_reads_as_format1() {
        let ents = mixed_entries();
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(64 << 20);
        let write = |id: u64, codec: Codec, v2: bool| {
            let mut w = SstWriter::create_with(dir.path(), id, codec, v2).unwrap();
            // (Format 1's block ends: `ROW_BLOCK` and `INDEX_BLOCK` end format 2's sooner.)
            w.set_block_target(BLOCK_TARGET);
            for (k, v) in &ents {
                w.add(k, v.as_deref()).unwrap();
            }
            SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap()
        };
        let one = write(1, Codec::Zstd, false);
        assert_eq!(one.format(), 1);
        for (id, codec) in [(2, Codec::None), (3, Codec::Zstd), (4, Codec::Lz4)] {
            let two = write(id, codec, true);
            assert_eq!(two.format(), if codec == Codec::Zstd { FORMAT_DICT } else { FORMAT });
            assert_eq!(two.first_block_compressed().unwrap(), codec != Codec::None);
            let mut all = Vec::new();
            for i in 0..two.block_count() {
                all.extend(entries_of(&two.block_with(i, false).unwrap()));
            }
            assert_eq!(all, ents, "{codec:?}");
            // (The same blocks: format 2's end where format 1's do, so the cache holds what it
            // held, block for block.)
            assert_eq!(two.block_count(), one.block_count());
            for i in 0..two.block_count() {
                let (a, b) = (one.block_with(i, false).unwrap(), two.block_with(i, false).unwrap());
                assert_eq!((&a.data[..], a.restarts_vec(), a.rvals_vec(), a.mem_bytes()), (&b.data[..], b.restarts_vec(), b.rvals_vec(), b.mem_bytes()), "block {i}");
            }
            // Each block of format 2 is the cache form `Block::decode` makes of the same
            // entries in format 1's block form.
            let mut at = 0;
            for i in 0..two.block_count() {
                let b = two.block_with(i, false).unwrap();
                let mine = &ents[at..at + b.len()];
                at += b.len();
                let d = Block::decode(Bytes::from(block_bytes(mine, RESTART))).unwrap();
                assert_eq!(&b.data[..], &d.data[..], "block {i}");
                assert_eq!((b.restarts_vec(), b.rvals_vec(), b.common, b.len, b.last_key(), b.ts, b.derived), (d.restarts_vec(), d.rvals_vec(), d.common, d.len, d.last_key(), d.ts, d.derived));
                let mut pos = BlockPos::default();
                for (j, (k, v)) in mine.iter().enumerate() {
                    b.seek(k, &mut pos);
                    assert_eq!((pos.index(), b.value_ref(&pos)), (j, v.as_deref()));
                }
            }
            // (A block of another restart interval reads the same: it says which it has.)
            let mut w = SstWriter::create_with(dir.path(), 10 + id, codec, true).unwrap();
            w.set_block_target(BLOCK_TARGET);
            w.restart_log(2);
            for (k, v) in &ents {
                w.add(k, v.as_deref()).unwrap();
            }
            let four = SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap();
            let mut all = Vec::new();
            for i in 0..four.block_count() {
                let b = four.block_with(i, false).unwrap();
                assert_eq!(b.nres(), b.len().div_ceil(4));
                let mine = entries_of(&b);
                let mut pos = BlockPos::default();
                for (j, (k, v)) in mine.iter().enumerate() {
                    b.seek(k, &mut pos);
                    assert_eq!((pos.index(), b.value_ref(&pos)), (j, v.as_deref()));
                }
                all.extend(mine);
            }
            assert_eq!(all, ents, "{codec:?}, restarts every 4");
            // (Both files' block indexes find each key's block.)
            for (k, v) in ents.iter().step_by(7) {
                for f in [&one, &two] {
                    let b = f.block_with(f.find_block(k), false).unwrap();
                    let mut pos = BlockPos::default();
                    b.seek(k, &mut pos);
                    assert_eq!((pos.key(), b.value_ref(&pos)), (k.as_slice(), v.as_deref()));
                }
            }
        }
    }

    /// A file whose blocks are compressed with a dictionary it holds (format 4) reads as one
    /// without it (format 2), block for block, whether the blocks before the dictionary was
    /// made are few or all; a file with too few blocks to train one has none (format 2); a
    /// damaged dictionary is refused at open (XX001).
    #[test]
    fn dictionary_blocks_read_as_plain_ones() {
        let ents = mixed_entries();
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(64 << 20);
        let write = |id: u64, dict: Option<(usize, usize)>, n: usize| {
            let mut w = SstWriter::create_with(dir.path(), id, Codec::Zstd, true).unwrap();
            match dict {
                Some((size, sample)) => w.set_dict(size, sample),
                None => w.no_dict(),
            }
            for (k, v) in &ents[..n] {
                w.add(k, v.as_deref()).unwrap();
            }
            SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap()
        };
        let plain = write(1, None, ents.len());
        for (id, sample) in [(2, 256 << 10), (3, 1 << 30)] {
            let d = write(id, Some((8 << 10, sample)), ents.len());
            assert!(d.meta.dict);
            assert_eq!(d.format(), FORMAT_DICT);
            assert_eq!(d.block_count(), plain.block_count());
            for i in 0..d.block_count() {
                let (a, b) = (plain.block_with(i, false).unwrap(), d.block_with(i, false).unwrap());
                assert_eq!((&a.data[..], a.restarts_vec(), a.rvals_vec(), a.last_key()), (&b.data[..], b.restarts_vec(), b.rvals_vec(), b.last_key()), "block {i}");
            }
            for (k, v) in ents.iter().step_by(7) {
                let b = d.block_with(d.find_block(k), false).unwrap();
                let mut pos = BlockPos::default();
                b.seek(k, &mut pos);
                assert_eq!((pos.key(), b.value_ref(&pos)), (k.as_slice(), v.as_deref()));
            }
        }
        let small = write(4, Some((8 << 10, 1 << 20)), 200);
        assert!(!small.meta.dict);
        assert_eq!(small.format(), FORMAT);
        // A flipped byte of the dictionary (the bytes before the index).
        let d = write(5, Some((8 << 10, 256 << 10)), ents.len());
        let meta = d.meta.clone();
        let at = d.index.at.last().map(|(o, l, _)| o + *l as u64).unwrap() + 100;
        drop(d);
        let f = std::fs::OpenOptions::new().read(true).write(true).open(sst_path(dir.path(), 5)).unwrap();
        let mut b = [0u8; 1];
        f.read_exact_at(&mut b, at).unwrap();
        f.write_all_at(&[b[0] ^ 0x10], at).unwrap();
        let e = SstReader::open(dir.path(), meta, cache.clone()).err().expect("refused");
        assert!(e.message.contains("checksum mismatch") && e.message.contains("dictionary"), "{}", e.message);
    }

    /// A file read with a dead-entry set reads as one written without those entries: blocks
    /// with every entry dead, none, some; a seek of each key finds the first live entry at or
    /// past it; the set read back from its file (a damaged one refused) and deleted with the
    /// reader marked so, the file kept.
    #[test]
    fn dead_entries_read_as_a_rewrite_without_them() {
        // (Format 1 too: its blocks' entries keep their places as `Block::decode` reads them.)
        for (id, v2) in [(1, true), (2, false)] {
            dead_entries_of(id, v2);
        }
    }

    fn dead_entries_of(id: u64, v2: bool) {
        let ents = mixed_entries();
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(64 << 20);
        let mut w = SstWriter::create_with(dir.path(), id, Codec::Zstd, v2).unwrap();
        for (k, v) in &ents {
            w.add(k, v.as_deref()).unwrap();
        }
        let f = SstReader::open(dir.path(), w.finish().unwrap(), cache.clone()).unwrap();
        assert_eq!(f.format() >= FORMAT, v2);
        let (mut dead, mut live, mut seed) = (DeadSet::default(), Vec::new(), 5u64);
        for b in 0..f.block_count() {
            for (i, e) in entries_of(&f.raw_block(b).unwrap()).into_iter().enumerate() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                if match b % 4 { 0 => false, 1 => true, _ => (seed >> 33) % 3 == 0 } {
                    dead.add(b, i);
                } else {
                    live.push(e);
                }
            }
        }
        let g = f.with_dead(dir.path(), &dead, 1).unwrap();
        assert_eq!((g.live_entries() as usize, g.meta.dead), (live.len(), dead.count()));
        let read = |r: &SstReader| (0..r.block_count()).flat_map(|b| entries_of(&r.block(b).unwrap())).collect::<Vec<_>>();
        assert_eq!(read(&g), live);
        for (k, _) in ents.iter().step_by(3) {
            let mut got = None;
            for b in g.find_block(k)..g.block_count() {
                let (blk, mut pos) = (g.block(b).unwrap(), BlockPos::default());
                blk.seek_version(k, &mut pos);
                if pos.index() < blk.len() {
                    got = Some((pos.key().to_vec(), blk.value_ref(&pos).map(<[u8]>::to_vec)));
                    break;
                }
            }
            assert_eq!(got.as_ref(), live.iter().find(|(l, _)| !mixed_order(l, k).is_lt()));
        }
        assert_eq!(read(&f), ents);
        assert_eq!(DeadSet::decode(&dead.encode()).unwrap(), dead);
        let mut bad = dead.encode();
        bad[13] ^= 1;
        assert!(DeadSet::decode(&bad).is_err());
        let h = SstReader::open(dir.path(), g.meta.clone(), cache.clone()).unwrap();
        assert_eq!(read(&h), live);
        drop(h);
        let p = dead_path(dir.path(), id, 1);
        assert!(p.exists());
        g.mark_dead_obsolete();
        drop(g);
        assert!(!p.exists() && f.path().exists());
    }

    /// A linkable run of format 2 (`create_run`: plain values, every key one version) read
    /// by its transaction gets each value's tag back (`retagged`), and once linked reads as
    /// versions at the commit's ts, as format 1's tagged runs do.
    #[test]
    fn format2_runs_read_retagged_and_relinked() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(8 << 20);
        let mut w = SstWriter::create_run(dir.path(), 7, true).unwrap();
        // (A deletion every 7th: a statement's deletions are a run of them alone.)
        let rows: Vec<(Vec<u8>, Option<Vec<u8>>)> =
            (0..3000u32).map(|i| (format!("k{i:05}").into_bytes(), (i % 7 != 3).then(|| format!("value {i}").into_bytes()))).collect();
        for (k, v) in &rows {
            w.add(&mvcc(k, 9), v.as_deref()).unwrap();
        }
        let meta = w.finish().unwrap();
        assert_eq!(meta.deletes, rows.iter().filter(|r| r.1.is_none()).count() as u64);
        let read = |r: &SstReader| (0..r.block_count()).flat_map(|b| entries_of(&r.block(b).unwrap())).collect::<Vec<_>>();
        let own = SstReader::open(dir.path(), meta.clone(), cache.clone()).unwrap().retagged(5);
        assert_eq!(own.format(), FORMAT);
        let want: Vec<_> = rows
            .iter()
            .map(|(k, v)| (mvcc(k, 9), Some(match v { Some(v) => [&[3, 0, 0, 0, 5][..], v].concat(), None => vec![2, 0, 0, 0, 5] })))
            .collect();
        assert_eq!(read(&own), want);
        let mut linked = meta;
        linked.commit_ts = Some(41);
        set_ts(&mut linked.first_key, 41);
        set_ts(&mut linked.last_key, 41);
        let l = SstReader::open(dir.path(), linked, cache.clone()).unwrap();
        let want: Vec<_> = rows.iter().map(|(k, v)| (mvcc(k, 41), v.clone())).collect();
        assert_eq!(read(&l), want);
        for (k, v) in rows.iter().step_by(97) {
            let (b, mut pos) = (l.block(l.find_block(&mvcc(k, 41))).unwrap(), BlockPos::default());
            b.seek(&mvcc(k, 41), &mut pos);
            assert_eq!((pos.key(), b.value_ref(&pos)), (&mvcc(k, 41)[..], v.as_deref()));
        }
    }

    /// A file of a format past this build's, and a footer of neither format, are refused
    /// with an error naming them.
    #[test]
    fn newer_formats_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BlockCache::new(1 << 20);
        let mut w = SstWriter::create(dir.path(), 1, true).unwrap();
        for i in 0..100u32 {
            w.add(&mvcc(&i.to_be_bytes(), 5), Some(b"v")).unwrap();
        }
        let meta = w.finish().unwrap();
        let path = sst_path(dir.path(), 1);
        let mut b = std::fs::read(&path).unwrap();
        let n = b.len();
        b[n - 16..n - 8].copy_from_slice(&(FORMAT_COLS as u64 + 1).to_le_bytes());
        std::fs::write(&path, &b).unwrap();
        let e = SstReader::open(dir.path(), meta.clone(), cache.clone()).err().unwrap();
        assert!(e.message.contains(&format!("storage format {}, newer than this build reads ({FORMAT_COLS})", FORMAT_COLS + 1)), "{}", e.message);
        // (Format 3 is a store's, never a file's.)
        b[n - 16..n - 8].copy_from_slice(&3u64.to_le_bytes());
        std::fs::write(&path, &b).unwrap();
        let e = SstReader::open(dir.path(), meta.clone(), cache.clone()).err().unwrap();
        assert!(e.message.contains("bad footer"), "{}", e.message);
        b[n - 1] ^= 1;
        std::fs::write(&path, &b).unwrap();
        let e = SstReader::open(dir.path(), meta, cache).err().unwrap();
        assert!(e.message.contains("bad footer"), "{}", e.message);
    }

    /// Bits of the file after its blocks (the dictionary, the index, the filter, the footer) flipped,
    /// one at a time: the file is refused, or read without a panic, an endless read or an
    /// allocation it hasn't the bytes for.
    #[test]
    fn a_flipped_bit_past_the_blocks_ends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for (id, codec, v2, n) in [(1, Codec::Zstd, true, 3000u32), (2, Codec::Zstd, false, 1500)] {
            let mut w = SstWriter::create_with(dir.path(), id, codec, v2).unwrap();
            for i in 0..n {
                w.add(&mvcc(&i.to_be_bytes(), 5), Some(format!("value {i} of a few that are alike").as_bytes())).unwrap();
            }
            let meta = w.finish().unwrap();
            let path = sst_path(dir.path(), id);
            let good = std::fs::read(&path).unwrap();
            let r = SstReader::open(dir.path(), meta.clone(), BlockCache::new(1 << 20)).unwrap();
            let from = r.index.at.last().map(|(o, l, _)| *o as usize + *l as usize).unwrap();
            let blocks = r.block_count();
            drop(r);
            let mut refused = 0;
            // (All of the footer's and the index's first, every eleventh of the rest.)
            for bit in (from * 8..good.len() * 8).filter(|b| *b < (from + 32) * 8 || *b >= (good.len() - FOOTER4_LEN) * 8 || b % 11 == 0) {
                let mut b = good.clone();
                b[bit / 8] ^= 1 << (bit % 8);
                std::fs::write(&path, &b).unwrap();
                match SstReader::open(dir.path(), meta.clone(), BlockCache::new(1 << 20)) {
                    Err(_) => refused += 1,
                    Ok(r) => {
                        assert_eq!(r.block_count(), blocks, "bit {bit}");
                        (0..blocks).for_each(|i| drop(r.block(i)));
                    }
                }
            }
            assert!(refused > 64, "{refused} refused");
        }
    }

    /// A format 2 block whose bytes changed is refused by its checksum (XX001, as format 1's),
    /// raw or compressed; one whose checksum holds but whose trailer doesn't add up is refused
    /// by `Block::load`, not read.
    #[test]
    fn corrupted_format2_blocks_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (id, codec) in [(1, Codec::None), (2, Codec::Zstd)] {
            let mut w = SstWriter::create_with(dir.path(), id, codec, true).unwrap();
            for i in 0..2000u32 {
                w.add(&mvcc(&i.to_be_bytes(), 5), Some(format!("value {i}").as_bytes())).unwrap();
            }
            let meta = w.finish().unwrap();
            let path = sst_path(dir.path(), id);
            let good = std::fs::read(&path).unwrap();
            let open = |b: &[u8]| {
                std::fs::write(&path, b).unwrap();
                SstReader::open(dir.path(), meta.clone(), BlockCache::new(1 << 20)).unwrap()
            };
            let (off, len, _) = open(&good).index.at[1];
            let (off, len) = (off as usize, len as usize);
            let mut b = good.clone();
            b[off + len / 2] ^= 0x10;
            let e = open(&b).block(1).err().unwrap();
            assert_eq!((e.code, e.message.contains("checksum mismatch")), (crate::error::code::DATA_CORRUPTED, true), "{codec:?}: {}", e.message);
            if codec == Codec::None {
                // (The flags byte ends the body: a restart interval of 0, the checksum redone.)
                let mut b = good.clone();
                b[off + len - 5] &= 0x0F;
                let crc = crc32fast::hash(&b[off..off + len - 4]);
                b[off + len - 4..off + len].copy_from_slice(&crc.to_le_bytes());
                let e = open(&b).block(1).err().unwrap();
                assert!(e.message.contains("bad sst block"), "{}", e.message);
            }
            assert!(open(&good).block(1).is_ok());
        }
    }

    fn mvcc(k: &[u8], ts: u64) -> Vec<u8> {
        let mut v = k.to_vec();
        v.extend_from_slice(&(!ts).to_be_bytes());
        v
    }

    /// A linked run's block decoded in one pass reads as the relinked block does.
    #[test]
    fn linked_blocks_decode_as_relinked() {
        let mut ents: Vec<(Vec<u8>, Option<Vec<u8>>)> = (0..200u32)
            .map(|i| {
                let mut k = vec![0, 0, 0x40, 0x41, 0, 0, 0, 0, 0x20, (i / 40) as u8, (i % 40) as u8];
                k.extend_from_slice(&(!5u64).to_be_bytes());
                let v = match i % 5 {
                    0 => Some(vec![1, b'a', (i % 256) as u8]),
                    1 => Some([&[3u8, 0, 0, 0, 9][..], b"row", &[i as u8]].concat()),
                    2 => Some(vec![0]),
                    3 => None,
                    _ => Some(vec![3, 0, 0, 0, 1]),
                };
                (k, v)
            })
            .collect();
        // An older run could share the first entry's entire version
        // with a following key. Relinking must not change its user bytes.
        let k = mvcc(b"z", 5);
        ents.push((k.clone(), None));
        ents.push((mvcc(&k, 5), None));
        for restart in [RESTART, 3] {
            let raw = block_bytes(&ents, restart);
            let one = Block::decode_linked(&raw, 77).unwrap();
            let two = Block::decode(relink(&raw, 77).unwrap()).unwrap();
            assert_eq!(one.len(), two.len());
            let (mut a, mut b) = (BlockPos::default(), BlockPos::default());
            one.at(0, &mut a);
            two.at(0, &mut b);
            while a.index() < one.len() {
                assert_eq!(a.key(), b.key());
                assert_eq!(key_ts(a.key()), 77);
                assert_eq!(one.value_ref(&a), two.value_ref(&b));
                one.step(&mut a);
                two.step(&mut b);
            }
        }
    }
}
