//! What one commit puts in the log: the changed pages, each as its difference to the version
//! before it where that was in memory (SQLite changes few bytes of a page), or whole. The log
//! compresses its segments, so nothing is compressed here.
//!
//! ```text
//! 1, varint page count, then for each page: varint number - previous number,
//!     varint 0 and the 4096 bytes, or varint length and a delta of that length
//! 2, JSON: a transaction that was written to layers of its own ([`Spilled`])
//! ```
//!
//! A delta says which bytes became what (`varint gap, varint length, bytes` for each run), not
//! what to add to them: applying a suffix of a page's deltas twice, or over a base that has some of
//! them already, gives the same page.

use crate::layer::Meta;
use crate::{Error, MAX_PAGES, PAGE, Result};
use bytes::{Buf, Bytes};
use serde::{Deserialize, Serialize};
use tenant_log::Newer;

/// A longer delta isn't worth the page's history: the page goes in whole.
const MAX_DELTA: usize = 3000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Change {
    Full(Bytes),
    Delta(Bytes),
}

#[derive(Debug)]
pub(crate) enum Frame {
    Pages { count: u32, pages: Vec<(u32, Change)> },
    Layers(Spilled),
}

/// A transaction larger than memory: its pages are in these layers, the newest first. (A reader passes over a field it doesn't know, here and in
/// [`Meta`]: only the recorded files stop whoever adds one without another kind of commit.)
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Spilled {
    pub count: u32,
    pub layers: Vec<Meta>,
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub(crate) fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

/// Builds a [`Frame::Pages`]; pages come in ascending order.
pub(crate) struct Encoder {
    out: Vec<u8>,
    last: u32,
}

impl Encoder {
    pub fn new(count: u32) -> Self {
        let mut out = vec![1];
        put_varint(&mut out, count.into());
        Self { out, last: 0 }
    }

    /// `old`: the page's version before this one, when it's known. Nothing if it's the same.
    pub fn page(&mut self, page: u32, old: Option<&[u8]>, new: &[u8]) {
        let mut delta = Vec::new();
        let full = match old {
            Some(old) if old == new => return,
            Some(old) => !diff(old, new, &mut delta),
            None => true,
        };
        put_varint(&mut self.out, (page - self.last).into());
        self.last = page;
        put_varint(&mut self.out, delta.len() as u64);
        self.out.extend_from_slice(if full { new } else { &delta });
    }

    pub fn finish(self) -> Bytes {
        self.out.into()
    }
}

pub(crate) fn encode_layers(s: &Spilled) -> Bytes {
    let mut out = vec![2];
    serde_json::to_writer(&mut out, s).expect("plain data");
    out.into()
}

/// The highest kind of a commit there is. A release that adds one reads it first, and only a later one writes it
/// (docs/databases/README.md, "What a release may write").
const LAST: u8 = 2;

pub(crate) fn decode(frame: &Bytes) -> Result<Frame> {
    let bad = || Error::Corrupt("a commit in the log".into());
    let (kind, mut b) = frame.split_first().ok_or_else(bad)?;
    if *kind == 2 {
        return Ok(Frame::Layers(serde_json::from_slice(b).map_err(|_| bad())?));
    }
    if *kind > LAST {
        return Err(anyhow::Error::from(Newer { what: "a commit in the log".into(), version: (*kind).into(), knows: LAST.into() }).into());
    }
    if *kind != 1 {
        return Err(bad());
    }
    let count = varint(&mut b).and_then(|v| u32::try_from(v).ok()).filter(|c| *c <= MAX_PAGES).ok_or_else(bad)?;
    let (mut pages, mut page) = (Vec::new(), 0u32);
    while !b.is_empty() {
        let step = varint(&mut b).and_then(|v| u32::try_from(v).ok()).filter(|s| *s > 0).ok_or_else(bad)?;
        page = page.checked_add(step).filter(|p| *p <= count).ok_or_else(bad)?;
        let len = varint(&mut b).ok_or_else(bad)? as usize;
        let n = if len == 0 { PAGE } else { len };
        if n > b.len() {
            return Err(bad());
        }
        let bytes = frame.slice_ref(&b[..n]);
        b.advance(n);
        pages.push((page, if len == 0 { Change::Full(bytes) } else { Change::Delta(bytes) }));
    }
    Ok(Frame::Pages { count, pages })
}

/// Append to `out` what turns `old` into `new`. False (and `out` empty) when it's too long.
fn diff(old: &[u8], new: &[u8], out: &mut Vec<u8>) -> bool {
    let word = |b: &[u8], i: usize| u64::from_ne_bytes(b[i..i + 8].try_into().expect("8 bytes"));
    let (mut i, mut end) = (0, 0);
    while i < PAGE {
        if i + 8 <= PAGE && word(old, i) == word(new, i) {
            i += 8;
            continue;
        }
        if old[i] == new[i] {
            i += 1;
            continue;
        }
        // A run goes on over up to three equal bytes: a new one costs as much.
        let start = i;
        let mut last = i;
        while i < PAGE && i - last <= 3 {
            if old[i] != new[i] {
                last = i;
            }
            i += 1;
        }
        put_varint(out, (start - end) as u64);
        put_varint(out, (last + 1 - start) as u64);
        out.extend_from_slice(&new[start..=last]);
        end = last + 1;
        i = end;
        if out.len() > MAX_DELTA {
            out.clear();
            return false;
        }
    }
    true
}

pub(crate) fn apply(image: &mut [u8], mut delta: &[u8]) -> Result<()> {
    let bad = || Error::Corrupt("a page's change".into());
    let mut at = 0usize;
    while !delta.is_empty() {
        let gap = varint(&mut delta).ok_or_else(bad)? as usize;
        let len = varint(&mut delta).ok_or_else(bad)? as usize;
        let start = at.checked_add(gap).ok_or_else(bad)?;
        at = start.checked_add(len).filter(|e| *e <= image.len()).ok_or_else(bad)?;
        image[start..at].copy_from_slice(delta.get(..len).ok_or_else(bad)?);
        delta = &delta[len..];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[test]
    fn a_commit_comes_back_as_it_was() {
        let mut rng = StdRng::seed_from_u64(1);
        for changed in [0usize, 1, 5, 60, 900, 4096] {
            let old: Vec<u8> = (0..PAGE).map(|_| rng.gen_range(0..4)).collect();
            let mut new = old.clone();
            for _ in 0..changed {
                new[rng.gen_range(0..PAGE)] = rng.r#gen();
            }
            let mut e = Encoder::new(9);
            e.page(3, Some(&old), &new);
            e.page(9, None, &new);
            let frame = e.finish();
            let Frame::Pages { count: 9, pages } = decode(&frame).unwrap() else { panic!() };
            assert_eq!(pages.last().unwrap(), &(9, Change::Full(new.clone().into())));
            match &pages[..] {
                [_] => assert_eq!(old, new),
                [(3, Change::Full(f)), _] => assert_eq!(f, &new),
                [(3, Change::Delta(d)), _] => {
                    let mut image = old.clone();
                    apply(&mut image, d).unwrap();
                    assert_eq!(image, new);
                    apply(&mut image, d).unwrap();
                    assert_eq!(image, new, "twice is once");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn damaged_commits_are_errors() {
        let mut e = Encoder::new(9);
        e.page(3, Some(&[0; PAGE]), &[1; PAGE]);
        let whole = e.finish();
        for cut in 0..whole.len() {
            let _ = decode(&whole.slice(..cut));
        }
        assert!(decode(&whole.slice(..whole.len() - 1)).is_err());
        assert!(decode(&Bytes::from_static(&[1, 2, 3, 1, 0])).is_err(), "a page past the end");
        assert!(apply(&mut [0; PAGE], &[0xff, 0x1f, 0x10, 1]).is_err(), "past the page");
    }
}
