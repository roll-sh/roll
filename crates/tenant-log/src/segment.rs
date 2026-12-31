//! What a log's objects hold.
//!
//! ```text
//! segment   "TLS1" · u32 length of the header · header (zstd of JSON) · chunks (zstd each)
//! chunk     the frames of one tenant, or of several with little to say, one tenant after the other
//! frame     i64 Unix ms · u32 length · payload
//! ```
//!
//! The header says where in which chunk each tenant's frames are, so a reader fetches one tenant's
//! bytes and not the segment. A segment without frames is a fence: it names the tenants that were
//! taken over from the log's writer. An entry without frames says that the tenant's manifest is about
//! to name this log. Notes tell garbage collection what changed.

use crate::manifest::{Versioned, known};
use crate::{Frame, Lsn, Newer};
use anyhow::{Context, bail, ensure};
use bytes::{Buf, BufMut, Bytes};
use pg_storage::Objects;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::sync::Arc;

/// Read of a segment at first: its header, and all of a small one.
const HEAD: u64 = 64 << 10;
/// Its last character is the version. Fences keep this one for ever, whatever else gets another: a fence has to stop owners of every
/// release there was (docs/databases/README.md, "What a release may write"). Their two fields stay as they are too, also in an index.
const MAGIC: &[u8; 4] = b"TLS1";
/// Small tenants share a chunk until it holds this much.
const CHUNK: usize = 64 << 10;
/// The most a header or another of the log's own descriptions may unpack to.
pub const MAX_JSON: u64 = 256 << 20;

pub fn segment_prefix(log: &str) -> String {
    format!("dblog/seg/{log}/")
}

pub fn segment_key(log: &str, seq: u64) -> String {
    format!("dblog/seg/{log}/{seq:016}.zst")
}

pub fn index_prefix(log: &str) -> String {
    format!("dblog/idx/{log}/")
}

/// The index of the segments up to `end` (a multiple of [`crate::Tuning::block`]) from the block before.
pub fn index_key(log: &str, end: u64) -> String {
    format!("dblog/idx/{log}/{end:016}.zst")
}

/// The number in a segment's or an index's key.
pub fn seq_of(key: &str) -> Option<u64> {
    key.rsplit('/').next()?.strip_suffix(".zst")?.parse().ok()
}

/// Frames of one tenant on their way into storage.
#[derive(Clone, Debug)]
pub struct Batch<B = Bytes> {
    pub id: Arc<str>,
    /// Which of this process's opens of the tenant they are from.
    pub handle: u64,
    pub epoch: u64,
    pub first: Lsn,
    pub last: Lsn,
    /// When its last frame was appended.
    pub ms: i64,
    pub raw: B,
}

/// Where one tenant's frames of a segment are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(rename = "t")]
    pub tenant: String,
    #[serde(rename = "e")]
    pub epoch: u64,
    #[serde(rename = "f")]
    pub first: Lsn,
    #[serde(rename = "l")]
    pub last: Lsn,
    pub ms: i64,
    #[serde(flatten)]
    pub at: Span,
}

/// Bytes `start .. start + len` of the chunk at `offset` of an object.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Span {
    #[serde(rename = "o")]
    pub offset: u64,
    #[serde(rename = "z")]
    pub packed: u64,
    #[serde(rename = "r")]
    pub raw: u64,
    #[serde(rename = "s")]
    pub start: u64,
    #[serde(rename = "n")]
    pub len: u64,
}

/// `tenant` was taken over by its owner number `epoch`: no owner before that one adds to it here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fence {
    #[serde(rename = "t")]
    pub tenant: String,
    #[serde(rename = "e")]
    pub epoch: u64,
}

/// For garbage collection: `tenant` changes. It is in storage before the change is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    #[serde(rename = "t")]
    pub tenant: String,
    pub ms: i64,
    /// What it may not need from then on.
    #[serde(rename = "k", default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// Its owner died: something nobody ever named may lie there.
    #[serde(rename = "s", default, skip_serializing_if = "std::ops::Not::not")]
    pub search: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Header {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fences: Vec<Fence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

/// The headers of a block of segments in one object, by tenant. Tenants closed in good order before
/// it was written are left out: nothing of theirs is in the log any more.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Index {
    /// [`crate::manifest::KNOWS`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u32>,
    pub entries: Vec<(u64, Entry)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fences: Vec<(u64, Fence)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

pub fn put_frame(raw: &mut Vec<u8>, ms: i64, len: usize, parts: &[&[u8]]) {
    raw.reserve(12 + len);
    raw.put_i64(ms);
    raw.put_u32(len as u32);
    for p in parts {
        raw.put_slice(p);
    }
}

/// The frames of `raw`, the first being number `first`, up to number `last`.
pub fn frames(mut raw: Bytes, first: Lsn, last: Lsn) -> anyhow::Result<Vec<Frame>> {
    let mut out = Vec::new();
    for lsn in first..=last {
        ensure!(raw.len() >= 12, "a frame of the log is cut off");
        let at_ms = raw.get_i64();
        let len = raw.get_u32() as usize;
        ensure!(raw.len() >= len, "a frame of the log is cut off");
        out.push(Frame { lsn, at_ms, payload: raw.split_to(len) });
    }
    Ok(out)
}

pub fn pack(raw: &[u8]) -> anyhow::Result<Vec<u8>> {
    // (A large one that doesn't get smaller would grow into twice its size.)
    let room = if raw.len() < CHUNK { 0 } else { raw.len() + raw.len() / 1000 + 100 };
    let mut z = zstd::stream::Encoder::new(Vec::with_capacity(room), 1)?;
    z.include_checksum(true)?;
    std::io::Write::write_all(&mut z, raw)?;
    let mut packed = z.finish()?;
    if room > 0 {
        packed.shrink_to_fit();
    }
    Ok(packed)
}

/// At most `limit` bytes: what is stored doesn't size an allocation.
pub fn unpack(packed: &[u8], limit: u64) -> anyhow::Result<Vec<u8>> {
    let mut raw = Vec::new();
    zstd::stream::Decoder::new(packed)?.take(limit.saturating_add(1)).read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= limit, "an object of the log unpacks to more than it should");
    Ok(raw)
}

pub fn pack_json(v: &impl Serialize) -> anyhow::Result<Bytes> {
    Ok(pack(&serde_json::to_vec(v)?)?.into())
}

impl Versioned for Index {
    fn version(&self) -> Option<u32> {
        self.v
    }
}

/// An index, whose bytes these are.
pub fn unpack_index(packed: &[u8]) -> anyhow::Result<Index> {
    known(|| "an index of the log".into(), &unpack(packed, MAX_JSON)?)
}

pub fn unpack_json<T: for<'a> Deserialize<'a>>(packed: &[u8]) -> anyhow::Result<T> {
    Ok(serde_json::from_slice(&unpack(packed, MAX_JSON)?)?)
}

fn assemble(header: &Header, mut chunks: Vec<Vec<u8>>) -> anyhow::Result<Bytes> {
    let header = pack_json(header)?;
    let mut out = Vec::with_capacity(8 + header.len());
    out.put_slice(MAGIC);
    out.put_u32(header.len() as u32);
    out.put_slice(&header);
    if chunks.len() == 1 && let Some(mut one) = chunks.pop() {
        // It may be a very large frame: it stays where it is.
        one.reserve_exact(out.len());
        one.splice(0..0, out);
        return Ok(one.into());
    }
    out.reserve_exact(chunks.iter().map(Vec::len).sum());
    chunks.iter().for_each(|c| out.put_slice(c));
    Ok(out.into())
}

pub fn encode_fence(fences: Vec<Fence>) -> anyhow::Result<Bytes> {
    assemble(&Header { fences, ..Default::default() }, Vec::new())
}

/// A segment, and its entries with offsets into it.
pub fn encode(batches: &[Batch], notes: &[Note]) -> anyhow::Result<(Bytes, Vec<Entry>)> {
    let (mut chunks, mut entries): (Vec<Vec<u8>>, Vec<Entry>) = (Vec::new(), Vec::new());
    let (mut offset, mut open) = (0u64, Vec::new());
    let mut of_open = 0;
    let mut finish = |open: &[u8], entries: &mut [Entry]| -> anyhow::Result<()> {
        let packed = pack(open)?;
        for e in entries {
            (e.at.offset, e.at.packed, e.at.raw) = (offset, packed.len() as u64, open.len() as u64);
        }
        offset += packed.len() as u64;
        chunks.push(packed);
        Ok(())
    };
    for b in batches {
        // A large one is a chunk by itself, whatever came before it: whoever reads a small one back gets all of its chunk.
        let alone = b.raw.len() >= CHUNK;
        if alone && !open.is_empty() {
            finish(&open, &mut entries[of_open..])?;
            open.clear();
            of_open = entries.len();
        }
        let at = Span { offset: 0, packed: 0, raw: 0, start: open.len() as u64, len: b.raw.len() as u64 };
        entries.push(Entry { tenant: b.id.to_string(), epoch: b.epoch, first: b.first, last: b.last, ms: b.ms, at });
        // (It isn't copied.)
        if !alone {
            open.extend_from_slice(&b.raw);
        }
        if alone || open.len() >= CHUNK {
            finish(if alone { &b.raw } else { &open }, &mut entries[of_open..])?;
            open.clear();
            of_open = entries.len();
        }
    }
    if of_open < entries.len() {
        finish(&open, &mut entries[of_open..])?;
    }
    let mut header = Header { entries, fences: Vec::new(), notes: notes.to_vec() };
    let data = assemble(&header, chunks)?;
    let body = data.len() as u64 - offset;
    for e in &mut header.entries {
        e.at.offset += body;
    }
    Ok((data, header.entries))
}

/// The header at the start of a segment, its offsets made absolute, or how many of the segment's
/// bytes are needed to read it.
pub fn decode_header(data: &[u8]) -> anyhow::Result<Result<Header, u64>> {
    if let [b'T', b'L', b'S', v @ b'2'..=b'9', ..] = data {
        Newer::check("a segment of the log", Some(u32::from(v - b'0')), 1)?;
    }
    if data.len() < 8 || &data[..4] != MAGIC {
        bail!("not a segment of the log");
    }
    let len = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
    let Some(header) = data.get(8..8 + len) else { return Ok(Err(8 + len as u64)) };
    let mut header: Header = unpack_json(header).context("a segment's header")?;
    for e in &mut header.entries {
        e.at.offset = e.at.offset.checked_add(8 + len as u64).context("a segment's header")?;
    }
    Ok(Ok(header))
}

impl Span {
    /// The tenant's frames out of the packed chunk.
    pub fn cut(&self, packed: &[u8]) -> anyhow::Result<Bytes> {
        let raw = Bytes::from(unpack(packed, self.raw)?);
        let end = self.start.checked_add(self.len).filter(|e| *e <= raw.len() as u64).context("a segment's chunk is too short")?;
        Ok(raw.slice(self.start as usize..end as usize))
    }
}

/// A segment's header, and all of the segment if it's small.
pub async fn read_header(objects: &Objects, key: &str) -> anyhow::Result<(Header, Option<Bytes>)> {
    let gone = || format!("{key} is missing");
    let (mut data, size) = objects.get_range_sized(key, 0..HEAD).await?.with_context(gone)?;
    let header = match decode_header(&data)? {
        Ok(h) => h,
        Err(need) => {
            data = objects.get_range(key, 0..need).await?.with_context(gone)?;
            decode_header(&data)?.ok().with_context(|| format!("{key} is cut off"))?
        }
    };
    Ok((header, (data.len() as u64 == size).then_some(data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small batches lie in chunks of their own, also between large ones, and each entry leads to its own frames.
    #[test]
    fn a_small_batch_is_read_without_a_large_one() {
        let batch = |n: u64, bytes: usize| {
            // (Nothing that packs.)
            let mut x = n + 1;
            let noise = std::iter::repeat_with(|| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                (x >> 56) as u8
            });
            Batch { id: format!("kv/{n}").into(), handle: 1, epoch: 1, first: 1, last: (bytes > 0) as u64, ms: 0, raw: noise.take(bytes).collect::<Vec<_>>().into() }
        };
        let large = 1 << 20;
        // One without frames says where a tenant is: it needs none of the segment's.
        for sizes in [vec![400, large, 500], vec![400, 500, large, large, 600], vec![0, large, 400], vec![400, 0, large], vec![large, 0], vec![CHUNK - 1, CHUNK, 1]] {
            let batches: Vec<_> = sizes.iter().enumerate().map(|(n, b)| batch(n as u64, *b)).collect();
            let (data, entries) = encode(&batches, &[]).unwrap();
            assert_eq!(decode_header(&data).unwrap().unwrap().entries.len(), sizes.len());
            for (b, e) in batches.iter().zip(&entries) {
                let packed = &data[e.at.offset as usize..(e.at.offset + e.at.packed) as usize];
                assert_eq!(e.at.cut(packed).unwrap(), b.raw, "{sizes:?}");
                let most = if b.raw.len() < CHUNK { 2 * CHUNK } else { b.raw.len() };
                assert!(b.raw.is_empty() || e.at.raw <= most as u64, "{sizes:?}: {} bytes to read {}", e.at.raw, b.raw.len());
            }
        }
    }
}
