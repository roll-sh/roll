//! The compressed protocol: frames of a 3-byte length, a sequence number and the length before
//! compression (0: the frame isn't compressed), around the stream of packets, zlib or zstd.

use crate::{Error, MAX_PAYLOAD};
use bytes::{Buf, BytesMut};
use std::io::Read as _;

const HEADER: usize = 7;
/// Frames smaller than this are sent as they are, as MySQL does.
const MIN: usize = 50;
/// The highest zstd level roll compresses at: a client may ask for 22, which costs hundreds of
/// megabytes and is no other format.
const MAX_ZSTD: i32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    Zlib,
    Zstd { level: u8 },
}

/// What the next frame in `raw` holds once it is unpacked; `None` while it isn't whole. Whoever counts
/// memory asks before [`decode`].
pub fn next_size(raw: &[u8]) -> Option<usize> {
    let h = raw.get(..HEADER)?;
    let len = length(&h[..3]);
    let size = length(&h[4..]);
    (raw.len() >= HEADER + len).then_some(if size == 0 { len } else { size })
}

fn length(b: &[u8]) -> usize {
    u32::from_le_bytes([b[0], b[1], b[2], 0]) as usize
}

/// Take one frame out of `raw` and append what it holds to `plain`; `false` while it isn't whole. One
/// at a time, when its packets are wanted: 16 MB may come out of a few hundred bytes. `seq` is the
/// frame number expected next.
pub fn decode(algorithm: Algorithm, seq: &mut u8, raw: &mut BytesMut, plain: &mut BytesMut) -> Result<bool, Error> {
    let Some(h) = raw.get(..HEADER) else { return Ok(false) };
    if h[3] != *seq {
        return Err(Error::OutOfOrder);
    }
    let (len, size) = (length(&h[..3]), length(&h[4..]));
    if raw.len() < HEADER + len {
        return Ok(false);
    }
    raw.advance(HEADER);
    let body = raw.split_to(len);
    *seq = seq.wrapping_add(1);
    if size == 0 {
        plain.extend_from_slice(&body);
        return Ok(true);
    }
    // `size` is under 16 MB (3 bytes), and only the bytes that really come out are touched.
    let out = match algorithm {
        Algorithm::Zlib => {
            let mut out = Vec::new();
            flate2::read::ZlibDecoder::new(&body[..]).take(size as u64 + 1).read_to_end(&mut out).map_err(|_| Error::Compression)?;
            out
        }
        Algorithm::Zstd { .. } => zstd::bulk::decompress(&body, size).map_err(|_| Error::Compression)?,
    };
    if out.len() != size {
        return Err(Error::Compression);
    }
    plain.extend_from_slice(&out);
    Ok(true)
}

/// Append `plain` (packets) to `out` as frames.
pub fn encode(algorithm: Algorithm, seq: &mut u8, plain: &[u8], out: &mut Vec<u8>) {
    for part in plain.chunks(MAX_PAYLOAD) {
        let squeezed = if part.len() < MIN { None } else { squeeze(algorithm, part).filter(|s| s.len() < part.len()) };
        let (body, size) = match &squeezed {
            Some(s) => (&s[..], part.len() as u32),
            None => (part, 0),
        };
        out.extend_from_slice(&(body.len() as u32).to_le_bytes()[..3]);
        out.push(*seq);
        out.extend_from_slice(&size.to_le_bytes()[..3]);
        out.extend_from_slice(body);
        *seq = seq.wrapping_add(1);
    }
}

/// `None` when it can't be compressed: it goes as it is.
fn squeeze(algorithm: Algorithm, part: &[u8]) -> Option<Vec<u8>> {
    match algorithm {
        Algorithm::Zlib => {
            let mut out = Vec::new();
            flate2::read::ZlibEncoder::new(part, flate2::Compression::default()).read_to_end(&mut out).ok()?;
            Some(out)
        }
        Algorithm::Zstd { level } => zstd::bulk::compress(part, (level as i32).clamp(1, MAX_ZSTD)).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [Algorithm; 2] = [Algorithm::Zlib, Algorithm::Zstd { level: 3 }];

    #[test]
    fn frames_come_back_and_what_is_cut_waits() {
        for algorithm in BOTH {
            let (mut seq, mut out) = (0, Vec::new());
            let long = b"abcdefgh".repeat(1000);
            encode(algorithm, &mut seq, b"short", &mut out);
            encode(algorithm, &mut seq, &long, &mut out);
            assert!(out.len() < 300, "{algorithm:?}: {} bytes", out.len());
            let want = [b"short", &long[..]].concat();
            for cut in 0..=out.len() {
                let (mut seq, mut raw, mut plain) = (0, BytesMut::from(&out[..cut]), BytesMut::new());
                while decode(algorithm, &mut seq, &mut raw, &mut plain).unwrap() {}
                assert!(plain.len() < want.len() || cut == out.len());
                raw.extend_from_slice(&out[cut..]);
                while next_size(&raw).is_some() {
                    assert!(decode(algorithm, &mut seq, &mut raw, &mut plain).unwrap());
                }
                assert!(plain == want && raw.is_empty() && seq == 2);
            }
        }
    }

    #[test]
    fn a_frame_that_isnt_what_it_says_is_refused() {
        for algorithm in BOTH {
            let mut out = Vec::new();
            encode(algorithm, &mut 0, &[7; 5000], &mut out);
            for claimed in [1u32, 4999, 5001, 0xff_ffff] {
                let mut raw = BytesMut::from(&out[..]);
                raw[4..7].copy_from_slice(&claimed.to_le_bytes()[..3]);
                assert_eq!(decode(algorithm, &mut 0, &mut raw, &mut BytesMut::new()), Err(Error::Compression), "{algorithm:?} {claimed}");
            }
            let mut garbage = BytesMut::from(&b"\x05\0\0\0\xff\xff\xffabcde"[..]);
            assert_eq!(decode(algorithm, &mut 0, &mut garbage, &mut BytesMut::new()), Err(Error::Compression));
        }
    }

    /// What MySQL 8.4.13 answered `select repeat('a',200)` with, zlib and zstd.
    #[test]
    fn the_real_servers_frames_are_read() {
        for (algorithm, frame) in [
            (Algorithm::Zlib, "48000001060100789c636460606454656060624e494d636060e02f4a2d484d2cd1504f54d7313230d064e0f9cfa0c0ccc0f09781419e81e1240303f389c46102d8191858fe017d0ef43500be48565c"),
            (Algorithm::Zstd { level: 3 }, "5100000106010028b52ffd6006003d0200f403010000010125000002036465660000000f726570656174282761272c32303029000cff0020030000fd00001f0000c9000003c86107000004fe000002000000010044a40014"),
        ] {
            let (mut raw, mut plain) = (BytesMut::from(&hex::decode(frame).unwrap()[..]), BytesMut::new());
            decode(algorithm, &mut 1, &mut raw, &mut plain).unwrap();
            let mut p = crate::Packets::at(1);
            assert_eq!(p.next(&mut plain, 1000).unwrap().unwrap(), &b"\x01"[..]);
            p.next(&mut plain, 1000).unwrap().unwrap();
            assert_eq!(p.next(&mut plain, 1000).unwrap().unwrap()[1..], [b'a'; 200]);
        }
    }
}
