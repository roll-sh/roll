//! Varints, a bounded reader, and the values both the log's frames and the tables hold.

use crate::table::Local;
use anyhow::{Context, Result, bail};
use bytes::Bytes;
use std::sync::Arc;
use tenant_log::Newer;

pub fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_uvarint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// Of everything the store writes: the manifest, tables with their indexes and filters, large values, and what a commit has in
/// the log. Who changes how one of them is written, or read, raises it, and still reads the older ones: a database that isn't in
/// use isn't written anew.
pub const FORMAT: u32 = 1;

/// `what` has something that isn't known here, and doesn't say its number: it's newer than [`FORMAT`], by one at least.
pub fn newer(what: impl Into<String>) -> Newer {
    Newer { what: what.into(), version: FORMAT + 1, knows: FORMAT }
}

/// Read JSON that the store wrote. A field that isn't known is a newer release's: no damage, and not to be passed over.
pub fn known<T>(what: &str, read: serde_json::Result<T>) -> Result<T> {
    match read {
        Err(e) if e.to_string().starts_with("unknown field") => Err(newer(what).into()),
        r => r.with_context(|| what.to_string()),
    }
}

/// Reads what was written, never past its end: a length is checked against the bytes present.
pub struct Reader<'a> {
    pub buf: &'a Bytes,
    pub at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a Bytes) -> Self {
        Self { buf, at: 0 }
    }

    pub fn left(&self) -> usize {
        self.buf.len() - self.at
    }

    /// Nothing follows. What does is from a build that has more to say about `what`: not to be passed over.
    pub fn end(&self, what: &str) -> Result<()> {
        if self.left() > 0 { Err(newer(format!("{what}, which has {} bytes more,", self.left())).into()) } else { Ok(()) }
    }

    pub fn u8(&mut self) -> Result<u8> {
        let Some(b) = self.buf.get(self.at) else { bail!("corrupt data: it ends early") };
        self.at += 1;
        Ok(*b)
    }

    pub fn uvarint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        bail!("corrupt data: a number is too long")
    }

    /// Where the next `n` bytes are.
    pub fn take(&mut self, n: u64) -> Result<std::ops::Range<usize>> {
        if n > self.left() as u64 {
            bail!("corrupt data: a length goes past its end");
        }
        let from = self.at;
        self.at += n as usize;
        Ok(from..self.at)
    }

    pub fn bytes(&mut self) -> Result<Bytes> {
        let n = self.uvarint()?;
        let r = self.take(n)?;
        Ok(self.buf.slice(r))
    }
}

/// A row's bytes, in pieces that follow each other: a large value of the row is one as it is, and needn't be copied.
#[derive(Clone, Debug, Default)]
pub struct Pieces(pub Vec<Bytes>);

impl From<Bytes> for Pieces {
    fn from(b: Bytes) -> Self {
        Pieces(vec![b])
    }
}

impl Pieces {
    pub fn size(&self) -> usize {
        self.0.iter().map(Bytes::len).sum()
    }

    /// Whether they are the bytes of `whole`.
    pub fn are(&self, mut whole: &[u8]) -> bool {
        self.0.iter().all(|p| whole.split_off(..p.len()).is_some_and(|w| w == p)) && whole.is_empty()
    }

    pub fn joined(mut self) -> Bytes {
        if self.0.len() == 1 { self.0.remove(0) } else { self.0.concat().into() }
    }
}

/// A value that lives in an object of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Large {
    /// The file it is in, for as long as somebody has this: of a transaction that hasn't committed, whose tables don't
    /// name it yet.
    pub local: Option<Arc<Local>>,
    pub object: Arc<str>,
    pub offset: u64,
    /// As stored: zstd if `raw` differs, then a checksum.
    pub stored: u32,
    pub raw: u32,
}

impl Large {
    /// So much is read at once, as it is stored, and then unpacked.
    pub const WHOLE: u32 = 8 << 20;

    pub fn is_whole(&self) -> bool {
        self.stored <= Large::WHOLE || self.stored.checked_sub(4) == Some(self.raw)
    }

    /// What reading it takes.
    pub fn room(&self) -> usize {
        self.raw as usize + if self.stored < self.raw { self.stored.min(Large::WHOLE) as usize } else { 0 }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.object.len() + 16);
        put_bytes(&mut out, self.object.as_bytes());
        put_uvarint(&mut out, self.offset);
        put_uvarint(&mut out, u64::from(self.stored));
        put_uvarint(&mut out, u64::from(self.raw));
        out
    }

    fn decode(b: &Bytes) -> Result<Self> {
        let mut r = Reader::new(b);
        let object = std::str::from_utf8(&r.bytes()?)?.into();
        let l = Self { local: None, object, offset: r.uvarint()?, stored: u32::try_from(r.uvarint()?)?, raw: u32::try_from(r.uvarint()?)? };
        r.end("where a large value is")?;
        Ok(l)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Put(Bytes),
    Large(Large),
    Delete,
}

impl Value {
    pub fn kind(&self) -> u8 {
        match self {
            Value::Put(_) => 0,
            Value::Large(_) => 1,
            Value::Delete => 2,
        }
    }

    pub fn payload(&self) -> Bytes {
        match self {
            Value::Put(b) => b.clone(),
            Value::Large(l) => l.encode().into(),
            Value::Delete => Bytes::new(),
        }
    }

    pub fn from_parts(kind: u8, payload: Bytes) -> Result<Self> {
        Ok(match kind {
            0 => Value::Put(payload),
            1 => Value::Large(Large::decode(&payload)?),
            2 => Value::Delete,
            // (Checksums say that this was written so.)
            k => return Err(newer(format!("a value or a record of kind {k}")).into()),
        })
    }

    /// The bytes it takes in memory.
    pub fn size(&self) -> usize {
        match self {
            Value::Put(b) => b.len(),
            Value::Large(l) => l.object.len() + 24,
            Value::Delete => 0,
        }
    }
}

/// `body`, zstd if that is smaller, and a checksum of what is stored.
pub fn seal(body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    seal_to(&mut out, body)?;
    Ok(out)
}

/// The same at the end of `out`, with no copy on the way. How many bytes it is.
pub fn seal_to(out: &mut Vec<u8>, body: &[u8]) -> Result<usize> {
    let mut zstd = zstd::bulk::Compressor::new(1)?;
    let at = out.len();
    // No more room than for `body` itself: what gets no smaller fails there, or comes out as large.
    out.reserve(body.len() + 4);
    let mut to = std::io::Cursor::new(std::mem::take(out));
    to.set_position(at as u64);
    let packed = zstd.compress_to_buffer(body, &mut to);
    *out = to.into_inner();
    match packed {
        Ok(n) if n < body.len() => out.truncate(at + n),
        _ => {
            out.truncate(at);
            out.extend_from_slice(body);
        }
    }
    let crc = crc32c::crc32c(&out[at..]);
    out.extend_from_slice(&crc.to_le_bytes());
    Ok(out.len() - at)
}

/// The bytes in front of the checksum of what [`seal`] made, if that is right.
pub fn intact(stored: &[u8]) -> Result<&[u8]> {
    let Some((body, crc)) = stored.split_last_chunk::<4>() else { bail!("corrupt object: a piece is too short") };
    if crc32c::crc32c(body).to_le_bytes() != *crc {
        bail!("corrupt object: a checksum doesn't match");
    }
    Ok(body)
}

/// What [`seal`] made of `raw` bytes.
pub fn unseal(stored: &Bytes, raw: usize) -> Result<Bytes> {
    let body = intact(stored)?;
    if body.len() == raw {
        return Ok(stored.slice(..raw));
    }
    let out = zstd::bulk::decompress(body, raw)?;
    if out.len() != raw {
        bail!("corrupt object: a piece has {} bytes, not {raw}", out.len());
    }
    Ok(out.into())
}

/// The same in memory of its own. (A piece that didn't pack is a part of `stored`, and that of all that was read with it.)
pub fn unseal_own(stored: &Bytes, raw: usize) -> Result<Bytes> {
    let out = unseal(stored, raw)?;
    Ok(if out.as_ptr() == stored.as_ptr() { Bytes::copy_from_slice(&out) } else { out })
}

/// The same of what comes in parts, one after the other.
pub struct Unpack {
    to: zstd::stream::write::Decoder<'static, Room>,
    crc: u32,
    end: Vec<u8>,
    left: usize,
}

/// Takes `most` bytes and no more, whatever was packed.
struct Room {
    out: Vec<u8>,
    most: usize,
}

impl std::io::Write for Room {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if b.len() > self.most - self.out.len() {
            return Err(std::io::Error::other(format!("a piece has more than {} bytes", self.most)));
        }
        self.out.extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Unpack {
    pub fn new(stored: usize, raw: usize) -> Result<Self> {
        let Some(left) = stored.checked_sub(4) else { bail!("corrupt object: a piece is too short") };
        Ok(Self { to: zstd::stream::write::Decoder::new(Room { out: Vec::with_capacity(raw), most: raw })?, crc: 0, end: Vec::new(), left })
    }

    pub fn add(&mut self, part: &[u8]) -> Result<()> {
        use std::io::Write;
        let (body, end) = part.split_at(part.len().min(self.left));
        self.left -= body.len();
        self.crc = crc32c::crc32c_append(self.crc, body);
        self.end.extend_from_slice(end);
        self.to.write_all(body).context("corrupt object")
    }

    pub fn finish(mut self) -> Result<Bytes> {
        use std::io::Write;
        self.to.flush().context("corrupt object")?;
        let Room { out, most } = self.to.into_inner();
        if self.left > 0 || self.end != self.crc.to_le_bytes() {
            bail!("corrupt object: a checksum doesn't match");
        }
        if out.len() != most {
            bail!("corrupt object: a piece has {} bytes, not {most}", out.len());
        }
        Ok(out.into())
    }
}

/// Bytes as base64 in the manifest's JSON.
pub mod b64 {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use bytes::Bytes;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(b: &Bytes, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD_NO_PAD.encode(b))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        let s = String::deserialize(d)?;
        STANDARD_NO_PAD.decode(s).map(Bytes::from).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_comes_in_parts_is_the_same_or_an_error() {
        let raw: Vec<u8> = (0..300_000u32).map(|n| (n.wrapping_mul(n) >> 7) as u8 & 15).collect();
        let stored = seal(&raw).unwrap();
        assert!(stored.len() < raw.len());
        let unpack = |stored: &[u8], raw: usize, part: usize| {
            let mut u = Unpack::new(stored.len(), raw)?;
            stored.chunks(part).try_for_each(|p| u.add(p))?;
            u.finish()
        };
        for part in [1, 3, 1000, stored.len() - 3, stored.len()] {
            assert!(unpack(&stored, raw.len(), part).unwrap() == raw, "in parts of {part}");
        }
        assert_eq!(unpack(&stored, raw.len(), 7).unwrap(), unseal(&stored.clone().into(), raw.len()).unwrap());
        // Damaged anywhere, cut off, or of another length than was said.
        for at in [0, 5, stored.len() / 2, stored.len() - 5, stored.len() - 1] {
            let mut bad = stored.clone();
            bad[at] ^= 1;
            assert!(unpack(&bad, raw.len(), 1000).is_err(), "byte {at}");
        }
        assert!(unpack(&stored[..stored.len() - 1], raw.len(), 1000).is_err());
        assert!(unpack(&stored, raw.len() - 1, 1000).is_err() && unpack(&stored, raw.len() + 1, 1000).is_err());
        assert!(unpack(&stored[..3], raw.len(), 1000).is_err());
    }
}
