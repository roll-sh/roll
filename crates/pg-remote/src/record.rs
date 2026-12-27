//! Log records and checkpoints, as objects: a header line of JSON and the bytes its changes
//! name, compressed together (zstd, with its checksum).

use crate::image::{At, Op};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use std::io::Read;

pub const FORMAT: u32 = 1;

/// The most a record unpacks to: far above what a writer makes ([`crate::INLINE`] per file
/// synced at once), so a damaged one can't take the memory.
const MAX_UNPACKED: u64 = 1 << 30;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Header {
    pub format: u32,
    /// Who wrote it: a name no other opening of the directory has.
    pub owner: String,
    /// Unix ms.
    pub at: i64,
    /// The record its writer took the directory over with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claim: bool,
    /// The checkpoint of this record's directory is whole: restores may start from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<u64>,
    /// A checkpoint's: the claims its log still keeps (record, unix ms).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claims: Vec<(u64, i64)>,
    pub ops: Vec<Op>,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub header: Header,
    pub body: Vec<u8>,
}

pub fn encode(header: &Header, body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let head = serde_json::to_vec(header)?;
    let mut z = zstd::stream::write::Encoder::new(Vec::with_capacity(head.len() + body.len() / 2), 1)?;
    z.include_checksum(true)?;
    std::io::Write::write_all(&mut z, &(head.len() as u64).to_le_bytes())?;
    std::io::Write::write_all(&mut z, &head)?;
    std::io::Write::write_all(&mut z, body)?;
    Ok(z.finish()?)
}

pub fn decode(data: &[u8]) -> anyhow::Result<Record> {
    let mut raw = Vec::new();
    zstd::stream::read::Decoder::new(data)?.take(MAX_UNPACKED + 1).read_to_end(&mut raw).context("a damaged record")?;
    ensure!(raw.len() as u64 <= MAX_UNPACKED, "a record over {MAX_UNPACKED} bytes");
    let Some((len, rest)) = raw.split_first_chunk::<8>() else { bail!("a record cut short") };
    let len = usize::try_from(u64::from_le_bytes(*len))?;
    ensure!(len <= rest.len(), "a record cut short");
    let header: Header = serde_json::from_slice(&rest[..len]).context("a damaged record")?;
    ensure!(header.format == FORMAT, "a record of format {}, this build reads {FORMAT}", header.format);
    let body = rest[len..].to_vec();
    for op in &header.ops {
        if let Op::Data { len, at: At::Here { pos }, .. } = op {
            ensure!(pos.checked_add(*len).is_some_and(|end| end <= body.len() as u64), "a record names bytes it doesn't have");
        }
    }
    Ok(Record { header, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_reads_back_and_a_damaged_one_is_refused() {
        let header = Header {
            format: FORMAT,
            owner: "a".into(),
            at: 5,
            ops: vec![Op::Data { id: 1, off: 7, len: 3, at: At::Here { pos: 0 } }],
            ..Default::default()
        };
        let data = encode(&header, b"abc").unwrap();
        let r = decode(&data).unwrap();
        assert_eq!((r.header.ops, r.body), (header.ops.clone(), b"abc".to_vec()));
        for i in 0..data.len() {
            let mut bad = data.clone();
            bad[i] ^= 0x10;
            if let Ok(r) = decode(&bad) {
                assert_eq!((r.header.ops, r.body), (header.ops.clone(), b"abc".to_vec()), "byte {i}");
            }
            assert!(decode(&data[..i]).is_err());
        }
        assert!(decode(&encode(&header, b"ab").unwrap()).is_err());
    }
}
