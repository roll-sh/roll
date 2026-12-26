//! The relations a file holds keys of, and each one's first and last key in it.
//!
//! A file above the last level (a flushed memtable's, an L0 merge's, a commit's own) is small
//! and holds what was written lately: a few relations' keys, each in one stretch of the
//! relation's range. Its first and last key say little: the catalog's keys sort before every
//! table's, so one catalog row written with a table's rows makes the file's range span every
//! table between them. A point read of any of those tables then asked the file's filter for its
//! key, and a lookup that could have read the last level by one seek searched every source
//! (`point::PointReader`). `Rels` is the file's keys by relation (`hot::PREFIX`, a table's
//! rows or one index's entries): a read of a relation the file has no key of, or of keys
//! before its first or after its last key of that relation, leaves the file alone.
//!
//! It is exact where it says no: made from every key of the file (`SstReader::rels`, once a
//! reader: the block index gives each block's last key, and only a block whose keys go from
//! one relation to another is read), a deletion's key as any other. A file it is not made for
//! (`MAX_READS`, `MAX_SPANS`, a key without a relation's prefix, a read that failed) may hold
//! every key.

use super::hot::{PREFIX, Prefix, covering};
use super::sst::{BlockPos, SstReader, user_key};

/// Blocks read to make one file's `Rels`, and relations kept: a file past either (thousands of
/// small relations' keys: a schema being made) is not summed up.
const MAX_READS: usize = 64;
const MAX_SPANS: usize = 1024;

const WORDS: usize = 4;

/// A relation's keys in a file: all of them are from `first` to `last` (user keys, both in it).
struct Span {
    prefix: Prefix,
    first: Box<[u8]>,
    last: Box<[u8]>,
}

pub(super) struct Rels {
    /// The relations' prefixes as bits (`bit`): a clear bit is a relation not in the file.
    /// (All set: not known, see the module's comment.)
    bits: [u64; WORDS],
    /// By prefix.
    spans: Box<[Span]>,
}

/// A prefix's word and bit in `Rels::bits`.
#[inline(always)]
fn bit(p: &Prefix) -> (usize, u64) {
    let h = (u64::from_ne_bytes(*p).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
    (h / 64 % WORDS, 1 << (h % 64))
}

impl Rels {
    /// A file that may hold every key.
    fn unknown() -> Rels {
        Rels { bits: [u64::MAX; WORDS], spans: Box::default() }
    }

    fn known(&self) -> bool {
        self.bits != [u64::MAX; WORDS]
    }

    /// The span of prefix `p`'s relation: Err(false) none (no key of it), Err(true) not known.
    #[inline(never)]
    fn span(&self, p: &Prefix) -> Result<&Span, bool> {
        if !self.known() {
            return Err(true);
        }
        self.spans.binary_search_by(|s| s.prefix.cmp(p)).map(|i| &self.spans[i]).map_err(|_| false)
    }

    /// Whether the file may hold a version of user key `key`.
    #[inline]
    pub(super) fn may_hold_key(&self, key: &[u8]) -> bool {
        let Some(p) = key.first_chunk::<PREFIX>() else { return true };
        let (w, b) = bit(p);
        self.bits[w] & b != 0 && self.span(p).map_or_else(|unknown| unknown, |s| *s.first <= *key && *key <= *s.last)
    }

    /// Whether the file may hold a user key in [start, end) (an empty `end`: unbounded): not
    /// when the range lies in one relation (`hot::covering`) and the file has no key of it
    /// there.
    pub(super) fn may_hold_range(&self, start: &[u8], end: &[u8]) -> bool {
        if end.is_empty() {
            return true;
        }
        let Some(p) = covering(start, end) else { return true };
        let (w, b) = bit(&p);
        self.bits[w] & b != 0 && self.span(&p).map_or_else(|unknown| unknown, |s| *s.last >= *start && *s.first < *end)
    }

    /// Whether the file may hold a user key from `lo` to `hi` (both included; `lo` <= `hi`):
    /// not when both are one relation's and the file has no key of it between them.
    pub(super) fn may_hold_span(&self, lo: &[u8], hi: &[u8]) -> bool {
        let (Some(p), Some(q)) = (lo.first_chunk::<PREFIX>(), hi.first_chunk::<PREFIX>()) else { return true };
        if p != q {
            return true;
        }
        let (w, b) = bit(p);
        self.bits[w] & b != 0 && self.span(p).map_or_else(|unknown| unknown, |s| *s.last >= *lo && *s.first <= *hi)
    }

    /// Where the file's next key at or after `start` (a user key with a relation's prefix) can be
    /// at the earliest: Some(Some(k)): it holds no key in [start, k); Some(None): none at or after
    /// `start`; None: not told here (it may hold one there, or `Rels` is not known). A walk keeps
    /// the answer as a seek's (`walk::EntryWalk::above_clear`).
    pub(super) fn clear_from(&self, start: &[u8]) -> Option<Option<Vec<u8>>> {
        let p = start.first_chunk::<PREFIX>()?;
        let past = || Some(prefix_after(p));
        let (w, b) = bit(p);
        if self.bits[w] & b == 0 {
            return past();
        }
        match self.span(p) {
            Err(true) => None,
            Err(false) => past(),
            Ok(s) if *start > *s.last => past(),
            Ok(s) if *start <= *s.first => Some(Some(s.first.to_vec())),
            Ok(_) => None,
        }
    }

    /// The relations of `f`'s keys (see the module's comment).
    pub(super) fn of(f: &SstReader) -> Rels {
        let mut b = Builder { spans: Vec::new(), last: Vec::new() };
        // (The key the entries read so far end with: the file's first to begin with.)
        let mut prev = user_key(&f.meta.first_key).to_vec();
        if f.block_count() == 0 || !b.note(&prev) {
            return Rels::unknown();
        }
        let mut reads = 0;
        let mut pos = BlockPos::default();
        for i in 0..f.block_count() {
            let last = user_key(f.block_last_key(i));
            // (A block between two keys of one relation holds that relation's keys alone: a
            // key between them starts as they do.)
            let same = prev.len() >= PREFIX && last.len() >= PREFIX && prev[..PREFIX] == last[..PREFIX];
            if !same {
                reads += 1;
                // (Not into the cache: read once.)
                let Ok(block) = f.block_with(i, false) else { return Rels::unknown() };
                if reads > MAX_READS || block.is_cols() {
                    return Rels::unknown();
                }
                block.at(0, &mut pos);
                while pos.index() < block.len() {
                    if !b.note(user_key(pos.key())) {
                        return Rels::unknown();
                    }
                    block.step(&mut pos);
                }
            }
            // (The block's last key as its index has it: of a dead entry too, which a block
            // read leaves out. The span is then wider than the keys read, never narrower.)
            if !b.note(last) {
                return Rels::unknown();
            }
            prev.clear();
            prev.extend_from_slice(last);
        }
        b.close();
        let mut bits = [0; WORDS];
        for s in &b.spans {
            let (w, x) = bit(&s.prefix);
            bits[w] |= x;
        }
        Rels { bits, spans: b.spans.into() }
    }

    /// The relations and their first and last keys, for tests.
    #[cfg(test)]
    pub(super) fn spans(&self) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
        self.known().then(|| self.spans.iter().map(|s| (s.first.to_vec(), s.last.to_vec())).collect())
    }
}

/// `Rels::of`'s spans as the keys come, in order.
struct Builder {
    spans: Vec<Span>,
    /// The last key of the newest span (put into it when the next begins).
    last: Vec<u8>,
}

/// The first 8 bytes past every key with prefix `p` (None: `p` is the last prefix).
fn prefix_after(p: &Prefix) -> Option<Vec<u8>> {
    let n = u64::from_be_bytes(*p).checked_add(1)?;
    Some(n.to_be_bytes().to_vec())
}

impl Builder {
    /// The next key (at or after the one before); false: not to be summed up.
    fn note(&mut self, key: &[u8]) -> bool {
        let Some(p) = key.first_chunk::<PREFIX>() else { return false };
        if self.spans.last().is_none_or(|s| s.prefix != *p) {
            if self.spans.len() == MAX_SPANS {
                return false;
            }
            self.close();
            self.spans.push(Span { prefix: *p, first: key.into(), last: Box::default() });
        }
        self.last.clear();
        self.last.extend_from_slice(key);
        true
    }

    fn close(&mut self) {
        if let Some(s) = self.spans.last_mut() {
            s.last = self.last.as_slice().into();
        }
    }
}
