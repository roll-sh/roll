//! Varints, a bounded reader, and the values both the log's frames and the tables hold.

use anyhow::{Result, bail};
use bytes::Bytes;
use std::sync::Arc;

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

/// A value that lives in an object of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Large {
    pub object: Arc<str>,
    pub offset: u64,
    /// As stored: zstd if `raw` differs, then a checksum.
    pub stored: u32,
    pub raw: u32,
}

impl Large {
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
        Ok(Self { object, offset: r.uvarint()?, stored: u32::try_from(r.uvarint()?)?, raw: u32::try_from(r.uvarint()?)? })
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
            k => bail!("corrupt data: unknown kind of value {k}"),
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
