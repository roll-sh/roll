//! Storage format 5 (agent 282's design, HANDOFF "Storage format 5: column blocks"): a bottom
//! level block of a table's rows may store its values as columns instead of the rows' bytes.
//! Only a store whose data directory has them switched on writes them (`StoreOptions::
//! colblocks`, off by default); every build since reads them.
//!
//! A format 2 block is its entries (keys and value lengths), then its values (the rows' bytes,
//! in entry order), then its restarts and trailer. A column block keeps the entries, restarts
//! and trailer as they are and replaces the values with a column section: per column of the
//! block's rows, its values in one of a few layouts (`Kind`), each value at a place computed
//! from its row number. The section is lossless: `ColDir::row` makes each row's bytes back
//! exactly (the writer checks this before it writes a block so), so every reader that wants
//! rows gets the same bytes as from a format 4 block, and value offsets in the entries keep
//! meaning what they meant (offsets into the rows' bytes, `vbase` where they start).
//!
//! A block becomes one only when every entry is a row (a stored value, not a deletion or a
//! derived index value) with the same header kind (`ROW_HEADER` or `ROW_HEADER_TID`, none with
//! values stored out of line) and the same column count; any other block stays format 2.
//!
//! A block whose keys are of one length, sharing all but at most 8 bytes before their 8 bytes of
//! version, also has them as a key column (`KeyCol`): a seek there is a search of numbers
//! (`ColDir::key_seek`), not a walk of the entries.
//!
//! Section layout (all offsets in a parsed `ColDir` are into the block's buffer):
//! `MAGIC, varint n, varint ncols, varint vlen, flags byte (bit 0: TIDs; bit 1: a key column), then
//! the header columns (xmin, and with TIDs the block and offset: each `Ints`: width byte, varint
//! base), with a key column its key length (varint), its prefix's length (varint) and bytes, and its
//! words' and versions' `Ints`; then per column its kind byte and parameters and a has-NULLs byte;
//! then the payloads in that order; 8 zero bytes; u32 vbase`.

use super::row::{ROW_HEADER, ROW_HEADER_TID, tag};
use super::sst::{get_varint, put_varint};

pub const MAGIC: u8 = 0xC5;
const NONE: u32 = u32::MAX;

/// How a column's values are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Every row NULL.
    Null,
    /// A value of tag `tag` and `w` bytes after it in every row not NULL: `n * w` bytes.
    Fixed { tag: u8, w: u8 },
    /// Booleans: a byte per row (the tag).
    Bool,
    /// Numerics of one scale, the unscaled value in `w` bytes (two's complement, sign-extended
    /// on read); each row stores the shortest form (`i128_signed_le`).
    Num { scale: u32, w: u8 },
    /// Strings of tag `tag`: `n + 1` offsets of `ow` bytes (into the bytes after them), the bytes.
    Str { tag: u8, ow: u8 },
    /// Strings of tag `tag` out of `k` distinct ones: a code byte per row, `k + 1` u16 offsets,
    /// the distinct strings' bytes.
    Dict { tag: u8, k: u16 },
    /// Each row's value as the row stores it (tag and payload): `n + 1` offsets of `ow` bytes,
    /// the bytes.
    Raw { ow: u8 },
}

/// A column's layout and where its parts are.
#[derive(Clone, Copy, Debug)]
pub struct Col {
    pub kind: Kind,
    /// The NULL bitmap (bit r: row r), or `NONE`.
    pub nulls: u32,
    /// The values (`Fixed`, `Bool`, `Num`), the offsets (`Str`, `Raw`), the codes (`Dict`).
    pub at: u32,
    /// `Str`, `Raw`: the bytes after the offsets; `Dict`: the dictionary's offsets.
    pub aux: u32,
    /// `Dict`: the dictionary's bytes.
    pub aux2: u32,
}

/// Header numbers: `base` plus a `w`-byte number per row (`w` 0: `base` in every row).
#[derive(Clone, Copy, Debug, Default)]
struct Ints {
    w: u8,
    base: u64,
    at: u32,
}

/// A block's keys as numbers (format 5's key column): every key `len` bytes, its first `c` the
/// prefix at `pre`, then the user key's other bytes (at most 8) as a big-endian number (`word`),
/// then its version's 8 (`ver`). Equal-length keys compare as those pairs do.
#[derive(Clone, Copy, Debug)]
pub struct KeyCol {
    len: u32,
    c: u32,
    pre: u32,
    word: Ints,
    ver: Ints,
}

/// The big-endian number of `b` (at most 8 bytes).
#[inline(always)]
fn be(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |a, &x| a << 8 | x as u64)
}

/// `keys` (ascending) as a key column, when they are of its form: (key length, prefix, words,
/// versions).
fn key_col<'a>(keys: &[&'a [u8]]) -> Option<(usize, &'a [u8], Vec<u64>, Vec<u64>)> {
    let (first, last) = (*keys.first()?, *keys.last()?);
    let l = first.len();
    if l < 8 || keys.iter().any(|k| k.len() != l) {
        return None;
    }
    // (Ascending keys all share what the first and last share.)
    let c = first.iter().zip(last).take_while(|(a, b)| a == b).count().min(l - 8);
    if l - 8 - c > 8 {
        return None;
    }
    Some((l, &first[..c], keys.iter().map(|k| be(&k[c..l - 8])).collect(), keys.iter().map(|k| be(&k[l - 8..])).collect()))
}

/// A key column's rows as a pass by keys needs them known (`ColDir::key_facts`).
#[derive(Clone, Copy, Debug)]
pub struct KeyFacts {
    /// No two rows have one user key.
    pub distinct: bool,
    /// The newest version of the rows.
    pub newest: u64,
}

/// A parsed column section.
#[derive(Debug)]
pub struct ColDir {
    pub n: u32,
    pub ncols: u32,
    pub tid: bool,
    xmin: Ints,
    tb: Ints,
    to: Ints,
    /// The block's keys as a column (None: not of its form, or written before it).
    keys: Option<KeyCol>,
    /// The key column's facts, once a scan passing rows over by their keys asked (`key_facts`).
    facts: std::sync::OnceLock<Option<KeyFacts>>,
    pub cols: Vec<Col>,
    /// The rows' bytes, all of them (what the values took in format 2).
    pub vlen: u32,
    /// Where the rows' bytes would start (the entries' end).
    pub vbase: u32,
}

#[inline(always)]
fn word(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

/// The `w`-byte (1-8) little-endian number at `at`, read as a word (the section ends in 8 zero
/// bytes, so the word is always there).
#[inline(always)]
pub fn uint(d: &[u8], at: usize, w: u8) -> u64 {
    if w == 0 {
        return 0;
    }
    word(d, at) & (u64::MAX >> (64 - 8 * w as u32))
}

/// `uint` sign-extended from its `w` bytes.
#[inline(always)]
pub fn sint(d: &[u8], at: usize, w: u8) -> i64 {
    let sh = 64 - 8 * w as u32;
    ((word(d, at) << sh) as i64) >> sh
}

#[inline(always)]
pub fn is_null(d: &[u8], nulls: u32, r: usize) -> bool {
    nulls != NONE && d[nulls as usize + r / 8] >> (r % 8) & 1 != 0
}

fn width_of(max: u64) -> u8 {
    match max {
        0 => 0,
        1..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 4,
        _ => 8,
    }
}

fn varint_len(v: u64) -> usize {
    (64 - (v | 1).leading_zeros()).div_ceil(7) as usize
}

/// `put_varint` at `o[*p..]`, `p` moved past it.
#[inline(always)]
fn varint_at(o: &mut [u8], p: &mut usize, mut v: u64) {
    while v >= 0x80 {
        o[*p] = v as u8 | 0x80;
        *p += 1;
        v >>= 7;
    }
    o[*p] = v as u8;
    *p += 1;
}

/// The bytes of a numeric's unscaled value `x` as a row stores it: its shortest two's
/// complement form (`i128_signed_le`).
#[inline(always)]
fn num_len(x: i64) -> usize {
    (64 - (x ^ (x >> 63)).leading_zeros() + 8) as usize / 8
}

impl Ints {
    fn get(&self, d: &[u8], r: usize) -> u64 {
        self.base.wrapping_add(uint(d, self.at as usize + r * self.w as usize, self.w))
    }
}

/// The rows' header numbers and their values' spans (within each row), as the writer splits them.
struct Split<'a> {
    rows: &'a [&'a [u8]],
    tid: bool,
    hdr: Vec<[u64; 3]>,
    /// Per column, per row: (start, end) in the row, a column's together.
    spans: Vec<(u32, u32)>,
    /// Per column, per row: the value's tag (its first byte), a column's together.
    tags: Vec<u8>,
    ncols: usize,
}

/// `split`'s step for a column of strings (text, bytea) of a length under 128: its tag, a
/// length byte, the bytes.
const STR_STEP: u8 = 0xFE;

fn split<'a>(rows: &'a [&'a [u8]]) -> Option<Split<'a>> {
    let first = *rows.first()?.first()?;
    let tid = match first {
        ROW_HEADER => false,
        ROW_HEADER_TID => true,
        _ => return None,
    };
    let n = rows.len();
    let mut hdr = Vec::with_capacity(n);
    let mut spans = Vec::new();
    let mut tags = Vec::new();
    let mut ncols = None;
    let mut plan: Vec<(u8, u8)> = Vec::new();
    for (r, v) in rows.iter().enumerate() {
        if v.first() != Some(&first) {
            return None;
        }
        let mut p = 1;
        let mut h = [0u64; 3];
        h[0] = shortest_varint(v, &mut p)?;
        if tid {
            h[1] = shortest_varint(v, &mut p)?;
            h[2] = shortest_varint(v, &mut p)?;
        }
        hdr.push(h);
        let c = shortest_varint(v, &mut p)? as usize;
        if ncols.is_none() {
            spans.resize(n * c, (0, 0));
            tags.resize(n * c, 0);
        }
        if *ncols.get_or_insert(c) != c {
            return None;
        }
        if r == 0 {
            for x in 0..c {
                let s = p;
                super::cols::skip(v, &mut p).ok()?;
                spans[x * n] = (s as u32, p as u32);
                tags[x * n] = v[s];
            }
            // (Each column's step by its first row's tag: a value of that tag is stepped over
            // by one compare, any other by `cols::skip`.)
            plan.extend((0..c).map(|x| {
                let t = tags[x * n];
                (t, match t {
                    tag::TEXT | tag::BYTEA => STR_STEP,
                    _ => fixed_width(t).unwrap_or(0),
                })
            }));
        } else {
            for (x, &(pt, w)) in plan.iter().enumerate() {
                let s = p;
                let t = *v.get(s)?;
                p = match w {
                    STR_STEP if t == pt && v.get(s + 1).is_some_and(|&l| l < 0x80) => s + 2 + v[s + 1] as usize,
                    1..=8 if t == pt => s + 1 + w as usize,
                    _ => {
                        let mut q = s;
                        super::cols::skip(v, &mut q).ok()?;
                        q
                    }
                };
                spans[x * n + r] = (s as u32, p as u32);
                tags[x * n + r] = t;
            }
        }
        if p != v.len() {
            return None;
        }
    }
    Some(Split { rows, tid, hdr, spans, tags, ncols: ncols.unwrap_or(0) })
}

/// `get_varint` of a number written as `put_varint` writes it (shortest, under 2^63), the form
/// `rows_into` writes a row's header numbers back in. None: any other (a longer form of the
/// number: the rows are no section, `encode_in`).
#[inline(always)]
fn shortest_varint(v: &[u8], p: &mut usize) -> Option<u64> {
    let s = *p;
    let x = get_varint(v, p).ok()?;
    (*p - s == varint_len(x) && x >> 63 == 0).then_some(x)
}

fn put_ints(dir: &mut Vec<u8>, pay: &mut Vec<u8>, vals: impl Iterator<Item = u64> + Clone) {
    let base = vals.clone().min().unwrap_or(0);
    let w = width_of(vals.clone().map(|v| v - base).max().unwrap_or(0));
    dir.push(w);
    put_varint(dir, base);
    if w > 0 {
        for v in vals {
            pay.extend_from_slice(&(v - base).to_le_bytes()[..w as usize]);
        }
    }
}

/// A fixed-width column's values (`W` bytes after the tag; a NULL `W` zero bytes) onto `pay`,
/// the `n` rows' in order. False: a value not of `W` bytes (not a column block).
#[inline(always)]
fn fixed_into<'a, const W: usize>(pay: &mut Vec<u8>, n: usize, tags: &[u8], val: impl Fn(usize) -> &'a [u8]) -> bool {
    let at = pay.len();
    pay.resize(at + n * W, 0);
    let out = &mut pay[at..];
    for (r, dst) in out.as_chunks_mut::<W>().0.iter_mut().enumerate() {
        if tags[r] == tag::NULL {
            continue;
        }
        let Some(b) = val(r).get(1..).and_then(|b| <&[u8; W]>::try_from(b).ok()) else { return false };
        dst.copy_from_slice(b);
    }
    true
}

fn fixed_width(t: u8) -> Option<u8> {
    Some(match t {
        tag::INT2 => 2,
        tag::INT4 | tag::DATE | tag::FLOAT4 | tag::OID => 4,
        tag::INT8 | tag::FLOAT8 | tag::TIMESTAMP | tag::TIMESTAMPTZ | tag::TIME | tag::MONEY | tag::LSN | tag::XID8 => 8,
        _ => return None,
    })
}

/// A string's bytes in a word that equal strings share: its length, its first 8 bytes and its
/// last 8 (fewer: zeros), mixed (`encode_in`'s dictionary: unequal words, unequal strings).
#[inline(always)]
fn str_key(b: &[u8]) -> u64 {
    let n = b.len();
    // (Two loads of 8 bytes, or the bytes of a shorter one a byte at a time: no copy call.)
    let (head, tail) = match n {
        8.. => (word_at(b, 0), word_at(b, n - 8)),
        _ => {
            let x = le_bytes(b);
            (x, x)
        }
    };
    (head ^ tail.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ n as u64
}

/// The 8 bytes of `b` from `at` (`at + 8 <= b.len()`), little-endian.
#[inline(always)]
fn word_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

/// Up to 8 bytes, little-endian, the rest zero.
#[inline(always)]
fn le_bytes(s: &[u8]) -> u64 {
    s.iter().take(8).enumerate().fold(0, |x, (i, &c)| x | (c as u64) << (8 * i))
}

/// A string value's bytes when it is `tag`, its length as `put_varint` writes it, then them.
fn str_body(v: &[u8]) -> Option<&[u8]> {
    // (A length under 128: its one byte, and the body the rest.)
    if let Some(&l) = v.get(1)
        && l < 0x80
    {
        return (v.len() == 2 + l as usize).then(|| &v[2..]);
    }
    let mut p = 1;
    let n = get_varint(v, &mut p).ok()? as usize;
    (p == 1 + varint_len(n as u64) && p + n == v.len()).then(|| &v[p..])
}

/// A numeric value's (scale, unscaled) when it is stored shortest in 1-8 bytes.
fn num_parts(v: &[u8]) -> Option<(u32, i64, usize)> {
    let mut p = 1;
    let scale = get_varint(v, &mut p).ok()?;
    if p != 1 + varint_len(scale) || scale > u32::MAX as u64 {
        return None;
    }
    let n = *v.get(p)? as usize;
    p += 1;
    if !(1..=8).contains(&n) || p + n != v.len() {
        return None;
    }
    // (Its `n` bytes, the value's last, sign-extended: one load of the value's last 8 bytes
    // where it has them, no copy call.)
    let raw = match v.len() {
        8.. => word_at(v, v.len() - 8) >> (8 * (8 - n)),
        _ => le_bytes(&v[p..]),
    };
    let sh = 64 - 8 * n as u32;
    let x = ((raw << sh) as i64) >> sh;
    // (The shortest form, as the row encoder writes it: else the row wouldn't come back. Its
    // length from the bits the value needs with its sign, `decint::i128_signed_le`'s.)
    let bits = 65 - if x < 0 { (!x).leading_zeros() } else { x.leading_zeros() } as usize;
    (bits.div_ceil(8).max(1) == n).then_some((scale as u32, x, n))
}

/// `encode` of rows given as their bytes one after another (`vals`) and their lengths, with
/// their keys (`keys`, ends in `kends`; none: no key column).
pub fn encode_lens(vals: &[u8], lens: &[u32], keys: &[u8], kends: &[u32], vbase: usize, out: &mut Vec<u8>) -> bool {
    let mut rows: Vec<&[u8]> = Vec::with_capacity(lens.len());
    let mut o = 0usize;
    for l in lens {
        rows.push(&vals[o..o + *l as usize]);
        o += *l as usize;
    }
    let ks: Vec<&[u8]> = kends.iter().scan(0usize, |a, &e| Some(&keys[std::mem::replace(a, e as usize)..e as usize])).collect();
    encode_with(&rows, &ks, Some(&vals[..o]), vbase, out)
}

/// The rows (`rows`, each a stored row's bytes) as a column section appended to `out` (the block's
/// buffer, whose entries end at `vbase`). False, `out` as it was: the rows don't fit a column block.
pub fn encode(rows: &[&[u8]], vbase: usize, out: &mut Vec<u8>) -> bool {
    encode_keyed(rows, &[], vbase, out)
}

/// `encode`, with the rows' keys (`keys`, ascending, one a row; empty: none) as a key column
/// when they are of its form.
pub fn encode_keyed(rows: &[&[u8]], keys: &[&[u8]], vbase: usize, out: &mut Vec<u8>) -> bool {
    encode_with(rows, keys, None, vbase, out)
}

/// `encode_keyed`; `whole`: the rows one after another (`encode_lens`'), compared at once.
fn encode_with(rows: &[&[u8]], keys: &[&[u8]], whole: Option<&[u8]>, vbase: usize, out: &mut Vec<u8>) -> bool {
    let start = out.len();
    let ok = encode_in(rows, keys, whole, vbase, out);
    if !ok {
        out.truncate(start);
    }
    ok
}

fn encode_in(rows: &[&[u8]], keys: &[&[u8]], whole: Option<&[u8]>, vbase: usize, out: &mut Vec<u8>) -> bool {
    let Some(s) = split(rows) else { return false };
    let n = rows.len();
    let vlen: usize = rows.iter().map(|r| r.len()).sum();
    if vlen > u32::MAX as usize / 2 {
        return false;
    }
    let kc = if keys.len() == n { key_col(keys) } else { None };
    let mut dir = vec![MAGIC];
    put_varint(&mut dir, n as u64);
    put_varint(&mut dir, s.ncols as u64);
    put_varint(&mut dir, vlen as u64);
    dir.push(s.tid as u8 | (kc.is_some() as u8) << 1);
    let mut pay = Vec::with_capacity(vlen);
    for h in 0..if s.tid { 3 } else { 1 } {
        put_ints(&mut dir, &mut pay, s.hdr.iter().map(move |x| x[h]));
    }
    if let Some((l, pre, words, vers)) = &kc {
        put_varint(&mut dir, *l as u64);
        put_varint(&mut dir, pre.len() as u64);
        dir.extend_from_slice(pre);
        put_ints(&mut dir, &mut pay, words.iter().copied());
        put_ints(&mut dir, &mut pay, vers.iter().copied());
    }
    let val = |r: usize, c: usize| {
        let (a, b) = s.spans[c * n + r];
        &s.rows[r][a as usize..b as usize]
    };
    // (Kept from column to column: a numeric column's parts, a string column's bodies.)
    let mut parts: Vec<(u32, i64, usize)> = Vec::new();
    let mut bodies: Vec<&[u8]> = Vec::new();
    for c in 0..s.ncols {
        // (The column's tags in one pass over them, `Split::tags`: any NULL, the first other, all
        // that one, all booleans.)
        let tags = &s.tags[c * n..(c + 1) * n];
        let null = |r: usize| tags[r] == tag::NULL;
        let any_null = tags.contains(&tag::NULL);
        let first = tags.iter().copied().find(|&t| t != tag::NULL);
        let (mut same, mut bools) = (true, true);
        if let Some(f) = first {
            for &t in tags {
                same &= t == f || t == tag::NULL;
                bools &= matches!(t, tag::TRUE | tag::FALSE | tag::NULL);
            }
        }
        let put_nulls = |pay: &mut Vec<u8>| {
            if any_null {
                let at = pay.len();
                pay.resize(at + n.div_ceil(8), 0);
                for r in (0..n).filter(|&r| null(r)) {
                    pay[at + r / 8] |= 1 << (r % 8);
                }
            }
        };
        let raw = |dir: &mut Vec<u8>, pay: &mut Vec<u8>| {
            let total: usize = (0..n).map(|r| val(r, c).len()).sum();
            let ow: u8 = if total <= 0xFFFF { 2 } else { 4 };
            dir.extend_from_slice(&[6, ow, 0]);
            let mut o = 0usize;
            for r in 0..=n {
                pay.extend_from_slice(&(o as u32).to_le_bytes()[..ow as usize]);
                if r < n {
                    o += val(r, c).len();
                }
            }
            for r in 0..n {
                pay.extend_from_slice(val(r, c));
            }
        };
        let Some(t) = first else {
            dir.extend_from_slice(&[0, 0]);
            continue;
        };
        if bools {
            dir.extend_from_slice(&[2, any_null as u8]);
            put_nulls(&mut pay);
            pay.extend_from_slice(tags);
            continue;
        }
        if !same {
            raw(&mut dir, &mut pay);
            continue;
        }
        if let Some(w) = fixed_width(t) {
            dir.extend_from_slice(&[1, t, w, any_null as u8]);
            put_nulls(&mut pay);
            // (Each value's bytes moved as `w` bytes, not a copy call a value.)
            let ok = match w {
                2 => fixed_into::<2>(&mut pay, n, tags, |r| val(r, c)),
                4 => fixed_into::<4>(&mut pay, n, tags, |r| val(r, c)),
                _ => fixed_into::<8>(&mut pay, n, tags, |r| val(r, c)),
            };
            if !ok {
                return false;
            }
            continue;
        }
        if t == tag::NUMERIC {
            parts.clear();
            let mut fits = true;
            for r in 0..n {
                if null(r) {
                    continue;
                }
                match num_parts(val(r, c)) {
                    Some(p) if parts.first().is_none_or(|f| f.0 == p.0) => parts.push(p),
                    _ => {
                        fits = false;
                        break;
                    }
                }
            }
            if fits {
                let w = parts.iter().map(|p| p.2).max().unwrap_or(1) as u8;
                dir.push(3);
                put_varint(&mut dir, parts[0].0 as u64);
                dir.extend_from_slice(&[w, any_null as u8]);
                put_nulls(&mut pay);
                // (Each value's 8 bytes written, its last `8 - w` cut off: no copy of `w` bytes.)
                let cut = 8 - w as usize;
                let mut it = parts.iter();
                for r in 0..n {
                    let x = if null(r) { 0 } else { it.next().unwrap().1 };
                    pay.extend_from_slice(&x.to_le_bytes());
                    pay.truncate(pay.len() - cut);
                }
                continue;
            }
            raw(&mut dir, &mut pay);
            continue;
        }
        if matches!(t, tag::TEXT | tag::BYTEA) {
            bodies.clear();
            let mut fits = true;
            for r in 0..n {
                match null(r) {
                    true => bodies.push(&[]),
                    false => match str_body(val(r, c)) {
                        Some(b) => bodies.push(b),
                        None => {
                            fits = false;
                            break;
                        }
                    },
                }
            }
            if !fits {
                raw(&mut dir, &mut pay);
                continue;
            }
            // (Few distinct strings: a dictionary. Each distinct one's `str_key` beside it, the
            // bytes compared only where the keys are equal: a column of strings all different
            // gives up after 33 rows, which were ~500 compares of their bytes.)
            let mut distinct: Vec<&[u8]> = Vec::new();
            let mut dkeys: Vec<u64> = Vec::new();
            let mut codes = Vec::with_capacity(n);
            for (r, b) in bodies.iter().enumerate() {
                if null(r) {
                    codes.push(0u8);
                    continue;
                }
                let key = str_key(b);
                let k = match dkeys.iter().zip(&distinct).position(|(&x, d)| x == key && d == b) {
                    Some(k) => k,
                    None if distinct.len() < 32 => {
                        distinct.push(b);
                        dkeys.push(key);
                        distinct.len() - 1
                    }
                    None => {
                        distinct.clear();
                        break;
                    }
                };
                codes.push(k as u8);
            }
            let dbytes: usize = distinct.iter().map(|d| d.len()).sum();
            if !distinct.is_empty() && codes.len() == n && dbytes <= 0xFFFF {
                dir.push(5);
                dir.push(t);
                dir.extend_from_slice(&(distinct.len() as u16).to_le_bytes());
                dir.push(any_null as u8);
                put_nulls(&mut pay);
                pay.extend_from_slice(&codes);
                let mut o = 0u16;
                for d in distinct.iter() {
                    pay.extend_from_slice(&o.to_le_bytes());
                    o += d.len() as u16;
                }
                pay.extend_from_slice(&o.to_le_bytes());
                for d in &distinct {
                    pay.extend_from_slice(d);
                }
                continue;
            }
            let total: usize = bodies.iter().map(|b| b.len()).sum();
            let ow: u8 = if total <= 0xFFFF { 2 } else { 4 };
            dir.extend_from_slice(&[4, t, ow, any_null as u8]);
            put_nulls(&mut pay);
            let mut o = 0usize;
            pay.extend_from_slice(&0u32.to_le_bytes()[..ow as usize]);
            for b in &bodies {
                o += b.len();
                pay.extend_from_slice(&(o as u32).to_le_bytes()[..ow as usize]);
            }
            for b in &bodies {
                pay.extend_from_slice(b);
            }
            continue;
        }
        raw(&mut dir, &mut pay);
    }
    out.extend_from_slice(&dir);
    out.extend_from_slice(&pay);
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&(vbase as u32).to_le_bytes());
    // (Every value is taken in the form its column's layout writes back, or as its bytes: the
    // header's numbers shortest (`shortest_varint`), a fixed-width value of its width
    // (`fixed_into`), a numeric's shortest parts (`num_parts`), a string's length shortest
    // (`str_body`), a NULL or boolean its tag alone (`cols::skip`'s), and a raw column's bytes as
    // they are; so every row made back from the section is the row it was. Release builds check
    // the section where a layout's mistake would show at its cheapest: its directory read back,
    // every row's header and length as the section gives them (`lens_back`: a row's readers take
    // its place in a block from its length) and the rows of a sample made back (`sampled_back`: the first, every
    // 64th, the last). Debug builds make every row back (`made_back`): every test that writes a
    // column block checks the encoder so. Making every block's rows back in release builds too
    // was about a third of the encoder, 2% of a TPC-H load (HANDOFF "Storage format 5: the
    // encoder's round trip of every row in debug builds").)
    let Some(d) = ColDir::parse(out, vbase, out.len()) else { return false };
    if !lens_back(&d, out, rows) || !sampled_back(&d, out, rows) {
        return false;
    }
    debug_assert!(made_back(&d, out, rows, whole), "a column block's rows made back unlike the rows encoded");
    if kc.is_some() && !d.keys_are(out, keys) {
        return false;
    }
    true
}

/// Whether section `d` (in `out`) gives every row of `rows` its header and its length, and
/// their sum as its `vlen`: each row's header as `rows_into` writes it (against the row's first
/// bytes) and its columns' values' lengths as `rows_into` sizes them, no value made.
/// `encode_in`'s release check, with `sampled_back`.
#[cold]
#[inline(never)]
fn lens_back(d: &ColDir, out: &[u8], rows: &[&[u8]]) -> bool {
    let n = rows.len();
    if d.n as usize != n || d.vlen as usize != rows.iter().map(|r| r.len()).sum::<usize>() {
        return false;
    }
    CHECK.with(|c| {
        let (all, _, lens) = &mut *c.borrow_mut();
        if all.len() < n {
            all.extend(all.len() as u32..n as u32);
        }
        // (Each row's header as `rows_into` writes it, against the row's first bytes: its tag,
        // xmin, TID and column count.)
        let first = if d.tid { ROW_HEADER_TID } else { ROW_HEADER };
        let mut h = [0u8; 48];
        lens.clear();
        for (r, row) in rows.iter().enumerate() {
            h[0] = first;
            let mut p = 1;
            varint_at(&mut h, &mut p, d.xmin.get(out, r));
            if d.tid {
                varint_at(&mut h, &mut p, d.tb.get(out, r));
                varint_at(&mut h, &mut p, d.to.get(out, r));
            }
            varint_at(&mut h, &mut p, d.ncols as u64);
            if row.get(..p) != Some(&h[..p]) {
                return false;
            }
            lens.push(p);
        }
        for c in 0..d.ncols as usize {
            d.col_lens(out, c, &all[..n], lens);
        }
        lens.iter().zip(rows).all(|(&l, r)| l == r.len())
    })
}

/// Whether the rows of a sample of section `d` (in `out`), the first, every 64th and the last,
/// made back are those rows of `rows`. `encode_in`'s release check, with `lens_back`.
#[cold]
#[inline(never)]
fn sampled_back(d: &ColDir, out: &[u8], rows: &[&[u8]]) -> bool {
    let n = rows.len();
    let pick: smallvec::SmallVec<[u32; 8]> = (0..n).step_by(64).chain((n % 64 != 1).then_some(n - 1)).map(|r| r as u32).collect();
    CHECK.with(|c| {
        let (_, buf, ends) = &mut *c.borrow_mut();
        buf.clear();
        ends.clear();
        d.rows_into(out, &pick, None, buf, ends);
        let same = pick.iter().zip(&*ends).scan(0, |a, (&r, &e)| Some((r, std::mem::replace(a, e), e))).all(|(r, a, e)| buf[a..e] == *rows[r as usize]);
        if buf.capacity() > CHECK_KEEP {
            *buf = Vec::new();
        }
        same
    })
}

/// Whether every row made back from the section `d` (in `out`) is the row it was (`rows`, one
/// after another in `whole` when given): all of them a column at a time (`rows_into`), in the
/// thread's buffers (`CHECK`). `encode_in`'s debug check.
fn made_back(d: &ColDir, out: &[u8], rows: &[&[u8]], whole: Option<&[u8]>) -> bool {
    let n = rows.len();
    let vlen: usize = rows.iter().map(|r| r.len()).sum();
    CHECK.with(|c| {
        // (The row numbers, the rows made and their ends: kept from block to block.)
        let (all, buf, ends) = &mut *c.borrow_mut();
        if all.len() < n {
            all.extend(all.len() as u32..n as u32);
        }
        buf.clear();
        ends.clear();
        buf.reserve(vlen + n * 8);
        d.rows_into(out, &all[..n], None, buf, ends);
        let mut e = 0;
        let same = ends.iter().zip(rows).all(|(&x, r)| {
            e += r.len();
            x == e
        }) && match whole {
            Some(w) => buf[..] == *w,
            None => rows.iter().zip(std::iter::once(0).chain(ends.iter().copied())).all(|(r, a)| buf[a..a + r.len()] == **r),
        };
        if buf.capacity() > CHECK_KEEP {
            *buf = Vec::new();
        }
        same
    })
}

/// The bytes a numeric of scale `scale` and unscaled value `v` takes at offset `off` of a heap
/// tuple, as `row::stored_tuple_len` sizes a stored one (`row::numeric_len`): its digits from its
/// parts (`relsize::scaled_numeric_digits`), a short numeric's 2-byte header and 2 bytes a
/// digit, a short varlena unaligned, else aligned to 4. None: digits counted from its text.
#[inline(never)]
fn num_datum(v: i64, scale: u32, off: usize) -> Option<usize> {
    let payload = 2 + 2 * crate::catalog::relsize::scaled_numeric_digits(v.unsigned_abs() as u128, scale)?;
    Some(if payload < 127 { payload + 1 } else { ((off + 3) & !3) - off + payload + 4 })
}

thread_local! {
    /// `ColDir::row_vec`'s buffer.
    static ROW: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A block's buffer the encoder's check keeps between blocks, at most.
const CHECK_KEEP: usize = 1 << 20;

thread_local! {
    /// The encoder's check's buffers (`encode_in`).
    static CHECK: std::cell::RefCell<(Vec<u32>, Vec<u8>, Vec<usize>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new(), Vec::new())) };
}

impl ColDir {
    /// The heap bytes it holds beside the block's buffer (its box and columns), at the
    /// allocator's sizes.
    pub fn mem_bytes(&self) -> usize {
        use crate::storage::cache::alloc_bytes;
        alloc_bytes(std::mem::size_of::<crate::storage::sst::ColBlk>()) + alloc_bytes(self.cols.capacity() * std::mem::size_of::<Col>())
    }

    /// The section in `d[at..end]` (its last 4 bytes `vbase`).
    pub fn parse(d: &[u8], at: usize, end: usize) -> Option<ColDir> {
        let s = d.get(..end)?;
        if s.get(at) != Some(&MAGIC) || end < at + 13 {
            return None;
        }
        let vbase = u32::from_le_bytes(s[end - 4..end].try_into().unwrap());
        let mut p = at + 1;
        let n = get_varint(s, &mut p).ok()? as usize;
        let ncols = get_varint(s, &mut p).ok()? as usize;
        let vlen = get_varint(s, &mut p).ok()? as u32;
        let flags = *s.get(p)?;
        if flags > 3 {
            return None;
        }
        let tid = flags & 1 != 0;
        p += 1;
        let mut ints = [Ints::default(); 3];
        let ints_at = |x: &mut Ints, p: &mut usize| -> Option<()> {
            x.w = *s.get(*p)?;
            *p += 1;
            x.base = get_varint(s, p).ok()?;
            (x.w <= 8).then_some(())
        };
        for x in ints.iter_mut().take(if tid { 3 } else { 1 }) {
            ints_at(x, &mut p)?;
        }
        let mut keys = None;
        if flags & 2 != 0 {
            let len = get_varint(s, &mut p).ok()? as usize;
            let c = get_varint(s, &mut p).ok()? as usize;
            if len < 8 || c > len - 8 || len - 8 - c > 8 || p + c > end {
                return None;
            }
            let pre = p as u32;
            p += c;
            let (mut word, mut ver) = (Ints::default(), Ints::default());
            ints_at(&mut word, &mut p)?;
            ints_at(&mut ver, &mut p)?;
            keys = Some(KeyCol { len: len as u32, c: c as u32, pre, word, ver });
        }
        // (The directory first, the payloads after it in its order.)
        let mut kinds = Vec::with_capacity(ncols);
        fn b(s: &[u8], p: &mut usize) -> Option<u8> {
            let x = *s.get(*p)?;
            *p += 1;
            Some(x)
        }
        for _ in 0..ncols {
            let k = b(s, &mut p)?;
            let kind = match k {
                0 => Kind::Null,
                1 => {
                    let t = b(s, &mut p)?;
                    Kind::Fixed { tag: t, w: b(s, &mut p)? }
                }
                2 => Kind::Bool,
                3 => {
                    let scale = get_varint(s, &mut p).ok()? as u32;
                    Kind::Num { scale, w: b(s, &mut p)? }
                }
                4 => {
                    let t = b(s, &mut p)?;
                    Kind::Str { tag: t, ow: b(s, &mut p)? }
                }
                5 => {
                    let t = b(s, &mut p)?;
                    let lo = b(s, &mut p)?;
                    Kind::Dict { tag: t, k: u16::from_le_bytes([lo, b(s, &mut p)?]) }
                }
                6 => Kind::Raw { ow: b(s, &mut p)? },
                _ => return None,
            };
            let nulls = b(s, &mut p)?;
            kinds.push((kind, nulls != 0));
        }
        for x in ints.iter_mut().take(if tid { 3 } else { 1 }) {
            x.at = p as u32;
            p += n * x.w as usize;
        }
        if let Some(k) = &mut keys {
            for x in [&mut k.word, &mut k.ver] {
                x.at = p as u32;
                p += n * x.w as usize;
            }
        }
        let mut cols = Vec::with_capacity(ncols);
        let off = |s: &[u8], at: usize, ow: u8| uint(s, at, ow) as usize;
        for (kind, has_nulls) in kinds {
            let nulls = if has_nulls {
                let x = p as u32;
                p += n.div_ceil(8);
                x
            } else {
                NONE
            };
            let at = p as u32;
            let (aux, aux2) = match kind {
                Kind::Null => (0, 0),
                Kind::Fixed { w, .. } | Kind::Num { w, .. } => {
                    p += n * w as usize;
                    (0, 0)
                }
                Kind::Bool => {
                    p += n;
                    (0, 0)
                }
                Kind::Str { ow, .. } | Kind::Raw { ow } => {
                    let aux = p + (n + 1) * ow as usize;
                    if aux + 8 > end {
                        return None;
                    }
                    p = aux + off(s, at as usize + n * ow as usize, ow);
                    (aux as u32, 0)
                }
                Kind::Dict { k, .. } => {
                    let aux = p + n;
                    let aux2 = aux + (k as usize + 1) * 2;
                    if aux2 + 8 > end {
                        return None;
                    }
                    p = aux2 + off(s, aux + k as usize * 2, 2);
                    (aux as u32, aux2 as u32)
                }
            };
            if p + 12 > end {
                return None;
            }
            cols.push(Col { kind, nulls, at, aux, aux2 });
        }
        (p + 12 == end).then_some(ColDir { n: n as u32, ncols: ncols as u32, tid, xmin: ints[0], tb: ints[1], to: ints[2], keys, facts: std::sync::OnceLock::new(), cols, vlen, vbase })
    }

    /// Whether it has its block's keys as a column.
    #[inline]
    pub fn has_keys(&self) -> bool {
        self.keys.is_some()
    }

    /// What a pass by keys needs of the key column (`wanted_rows`), read once a block and kept
    /// (`facts`): whether its rows' user keys are all different (their words ascend strictly:
    /// one version a key), and the newest version among them. None: no key column.
    pub fn key_facts(&self, d: &[u8]) -> Option<KeyFacts> {
        *self.facts.get_or_init(|| self.read_key_facts(d))
    }

    fn read_key_facts(&self, d: &[u8]) -> Option<KeyFacts> {
        let k = self.keys.as_ref()?;
        let n = self.n as usize;
        let (mut distinct, mut newest) = (true, 0u64);
        let mut last = 0u64;
        for r in 0..n {
            let w = k.word.get(d, r);
            distinct &= r == 0 || last < w;
            last = w;
            // (A key ends with its version's complement: `sst::key_ts`.)
            newest = newest.max(!k.ver.get(d, r));
        }
        Some(KeyFacts { distinct, newest })
    }

    /// The rows from `from` on whose user keys are among `words` (keys of `ulen` bytes that
    /// start with `prefix`'s 8, each one's other bytes a big-endian number in a word's high
    /// bytes, ascending and distinct: `batch::KeyWords`), ascending onto `out`, by the key
    /// column: a binary search a key, no row's entry read. `at`: the first of `words` not
    /// below the last key asked for, moved past this block's. False, nothing done: no key
    /// column, keys of another form, or more than `room` of them. (The rows' user keys must
    /// be all different, `key_facts`.)
    #[allow(clippy::too_many_arguments)]
    pub fn wanted_rows(&self, d: &[u8], from: usize, prefix: u64, ulen: usize, words: &[u128], at: &mut usize, room: usize, out: &mut Vec<u32>) -> bool {
        let Some(k) = self.keys.as_ref() else { return false };
        let (l, c, n) = (k.len as usize, k.c as usize, self.n as usize);
        if l != ulen + 8 || !(9..=24).contains(&ulen) || c < 8 || from >= n {
            return false;
        }
        let pre = &d[k.pre as usize..k.pre as usize + c];
        if u64::from_ne_bytes(pre[..8].try_into().unwrap()) != prefix {
            return false;
        }
        // (A key's bytes after its first 8, `nb` of them: the prefix's own after the 8, then
        // the row's word of `cw` bytes. As one number, not shifted to a word's top.)
        let (nb, cw) = (ulen - 8, ulen - c);
        let high = pre[8..].iter().fold(0u128, |a, &x| a << 8 | x as u128);
        let whole = |r: usize| (high << (8 * cw)) | k.word.get(d, r) as u128;
        let down = |w: u128| w >> (128 - 8 * nb);
        let (lo, hi) = (whole(from), whole(n - 1));
        let mut a = *at;
        if a > words.len() || (a > 0 && down(words[a - 1]) >= lo) {
            a = words.partition_point(|w| down(*w) < lo);
        } else {
            // (The next few words, then a search of the rest: `KeySet::has`.)
            let mut steps = 0;
            while a < words.len() && down(words[a]) < lo {
                a += 1;
                steps += 1;
                if steps == 8 {
                    a += words[a..].partition_point(|w| down(*w) < lo);
                    break;
                }
            }
        }
        let start = out.len();
        let mask = if cw >= 8 { u64::MAX } else { (1u64 << (8 * cw)) - 1 };
        let mut r = from;
        while a < words.len() {
            let x = down(words[a]);
            if x > hi {
                break;
            }
            // (Between the block's first and last key: its high bytes are theirs.)
            let w = x as u64 & mask;
            let (mut lo_r, mut hi_r) = (r, n);
            while lo_r < hi_r {
                let m = lo_r + (hi_r - lo_r) / 2;
                match k.word.get(d, m) < w {
                    true => lo_r = m + 1,
                    false => hi_r = m,
                }
            }
            r = lo_r;
            if r < n && k.word.get(d, r) == w {
                if out.len() - start == room {
                    out.truncate(start);
                    return false;
                }
                out.push(r as u32);
                r += 1;
            }
            a += 1;
        }
        *at = a;
        true
    }

    /// Whether the key column holds `keys`, row by row, ascending (the encoder's check of the
    /// column it wrote: then `key_seek` finds each key at its row).
    fn keys_are(&self, d: &[u8], keys: &[&[u8]]) -> bool {
        let Some(k) = self.keys.as_ref() else { return false };
        let (l, c) = (k.len as usize, k.c as usize);
        let pre = &d[k.pre as usize..k.pre as usize + c];
        let num = |r: usize| (k.word.get(d, r), k.ver.get(d, r));
        keys.len() == self.n as usize
            && keys.iter().enumerate().all(|(r, sk)| sk.len() == l && &sk[..c] == pre && num(r) == (be(&sk[c..l - 8]), be(&sk[l - 8..])))
            && (1..keys.len()).all(|r| num(r - 1) < num(r))
    }

    /// The first row whose key is at or after `sk` (a store key: user key, then version), by the
    /// key column: (row, whether its user key is `sk`'s, its commit ts). None: no key column, `sk`
    /// not of its length, or after the last row.
    #[inline]
    /// Row `r`'s user key, from the key column (its shared bytes, then its word's, big-endian)
    /// into `out`. False: no key column, or not of a form a key is made from.
    pub fn user_key_into(&self, d: &[u8], r: usize, out: &mut Vec<u8>) -> bool {
        let Some(k) = self.keys.as_ref() else { return false };
        let (ulen, c) = ((k.len as usize).saturating_sub(8), k.c as usize);
        if c > ulen || ulen - c > 8 {
            return false;
        }
        out.clear();
        out.extend_from_slice(&d[k.pre as usize..k.pre as usize + c]);
        out.extend_from_slice(&k.word.get(d, r).to_be_bytes()[8 - (ulen - c)..]);
        true
    }

    pub fn key_seek(&self, d: &[u8], sk: &[u8]) -> Option<(u32, bool, u64)> {
        self.key_seek_from(d, sk, 0)
    }

    /// `key_seek` of a key not before row `from`'s (a sorted multi-get's next key in the same
    /// block, `PointReader::get_sorted_keyed`): the rows from `from` on looked at a few at a
    /// time, then by steps doubling, then a binary search between the last two looked at.
    #[inline]
    pub fn key_seek_from(&self, d: &[u8], sk: &[u8], from: usize) -> Option<(u32, bool, u64)> {
        let k = self.keys.as_ref()?;
        let (l, c) = (k.len as usize, k.c as usize);
        if sk.len() != l {
            return None;
        }
        match sk[..c].cmp(&d[k.pre as usize..k.pre as usize + c]) {
            std::cmp::Ordering::Less => return Some((0, false, 0)),
            std::cmp::Ordering::Greater => return None,
            std::cmp::Ordering::Equal => {}
        }
        let (tw, tv) = (be(&sk[c..l - 8]), be(&sk[l - 8..]));
        let n = self.n as usize;
        let below = |m: usize| (k.word.get(d, m), k.ver.get(d, m)) < (tw, tv);
        // (From `from`: the first row not below the key's is at or after it, often near it.)
        let (mut lo, mut len) = (0usize, n);
        if from > 0 && from < n {
            let (mut a, mut step) = (from, 1usize);
            while a < n && below(a) {
                a += step;
                step *= 2;
            }
            // (Not below at `a` (or past the end); below at the one looked at before it.)
            let prev = if step == 1 { from } else { a - step / 2 + 1 };
            lo = prev.min(n);
            len = a.min(n) - lo;
        }
        // (The first row whose (word, version) is not below the key's.)
        while len > 0 {
            let half = len / 2;
            let m = lo + half;
            if below(m) {
                lo = m + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        if lo == n {
            return None;
        }
        Some((lo as u32, k.word.get(d, lo) == tw, !k.ver.get(d, lo)))
    }

    /// Row `r`'s stored values for a lookup's comparisons over stored values (`StoredCmps::
    /// compact`'s, `passes_with`), onto `out`: the count of the columns `cols` (ascending), then
    /// each one's value (`value`); one past the row's columns: a count of 0, which leaves the
    /// row to the kernel.
    pub fn cmp_cols_into(&self, d: &[u8], r: usize, cols: &[usize], out: &mut Vec<u8>) {
        if cols.last().is_some_and(|&c| c >= self.ncols as usize) {
            put_varint(out, 0);
            return;
        }
        put_varint(out, cols.len() as u64);
        for &c in cols {
            self.value(d, c, r, out);
        }
    }

    /// Column `c`'s value in row `r` decoded, as `row::decode_value` decodes what `value`
    /// writes: from the column's layout where it is a plain one (integers, dates, timestamps,
    /// floats, numerics of one scale, text, booleans), else through `value` (`scratch`).
    pub fn decoded(&self, d: &[u8], c: usize, r: usize, scratch: &mut Vec<u8>) -> crate::error::Result<crate::types::Value> {
        use crate::types::Value as V;
        let col = &self.cols[c];
        if is_null(d, col.nulls, r) || col.kind == Kind::Null {
            return Ok(V::Null);
        }
        let at = col.at as usize;
        let le = |w: usize| -> [u8; 8] {
            let mut b = [0u8; 8];
            b[..w].copy_from_slice(&d[at + r * w..at + (r + 1) * w]);
            b
        };
        let text = |b: &[u8]| std::str::from_utf8(b).map(std::sync::Arc::<str>::from).map_err(|_| crate::error::internal("invalid UTF-8 in stored row"));
        Ok(match col.kind {
            Kind::Fixed { tag: tag::INT4, w: 4 } => V::Int4(i32::from_le_bytes(le(4)[..4].try_into().unwrap())),
            Kind::Fixed { tag: tag::INT8, w: 8 } => V::Int8(i64::from_le_bytes(le(8))),
            Kind::Fixed { tag: tag::INT2, w: 2 } => V::Int2(i16::from_le_bytes(le(2)[..2].try_into().unwrap())),
            Kind::Fixed { tag: tag::DATE, w: 4 } => V::Date(i32::from_le_bytes(le(4)[..4].try_into().unwrap())),
            Kind::Fixed { tag: tag::FLOAT8, w: 8 } => V::Float8(f64::from_le_bytes(le(8))),
            Kind::Fixed { tag: tag::TIMESTAMP, w: 8 } => V::Timestamp(i64::from_le_bytes(le(8))),
            Kind::Fixed { tag: tag::TIMESTAMPTZ, w: 8 } => V::Timestamptz(i64::from_le_bytes(le(8))),
            Kind::Fixed { tag: tag::OID, w: 4 } => V::Oid(u32::from_le_bytes(le(4)[..4].try_into().unwrap())),
            Kind::Bool if matches!(d[at + r], tag::TRUE | tag::FALSE) => V::Bool(d[at + r] == tag::TRUE),
            Kind::Num { scale, w } if (1..=8).contains(&w) => {
                let x = sint(d, at + r * w as usize, w);
                V::numeric(crate::types::numeric::Numeric::from_parts(crate::types::decint::DecInt::from(x), scale))
            }
            Kind::Str { tag: tag::TEXT, .. } => {
                let (a, b) = self.str_span(d, c, r);
                V::Text(text(&d[a..b])?)
            }
            Kind::Dict { tag: tag::TEXT, .. } => V::Text(text(self.dict(d, c, d[at + r]))?),
            _ => {
                scratch.clear();
                self.value(d, c, r, scratch);
                super::row::decode_value(scratch, &mut 0)?
            }
        })
    }

    /// `row::stored_tuple_len` of row `r` (the heap tuple's length its values give, the columns
    /// `null` marks taken as nulls), from the columns' layouts, where every value is of a kind
    /// sized so: a NULL, a fixed-size value of its column's own type, a boolean, ASCII text in a
    /// text, varchar or char(n) column, a numeric of one scale (`Kind::Num`). None: one isn't (the
    /// row is made and sized as stored).
    pub fn tuple_len(&self, d: &[u8], r: usize, types: &[crate::types::DataType], null: &[bool]) -> Option<usize> {
        match self.tuple_len_in::<false>(d, r, types, null) {
            Some(len) => Some(len),
            None => self.tuple_len_num(d, r, types, null),
        }
    }

    /// `tuple_len` of a row the loop without numerics (`NUM` false: the code every other row
    /// runs, as it was before numerics were sized here; `measure_rows_with` inlines it) left
    /// unsized, again with them: None at once where no column is a numeric of one scale. Out
    /// of line, so the first loop's code is as it was (a numeric case in it cost VACUUM's measure
    /// +0.5%).
    #[inline(never)]
    fn tuple_len_num(&self, d: &[u8], r: usize, types: &[crate::types::DataType], null: &[bool]) -> Option<usize> {
        if !self.cols.iter().any(|c| matches!(c.kind, Kind::Num { .. })) {
            return None;
        }
        self.tuple_len_in::<true>(d, r, types, null)
    }

    /// `tuple_len`'s loop: with `NUM`, numerics of one scale sized too (`num_datum`), else
    /// left unsized (None) as any value of a kind not sized here.
    #[inline(always)]
    fn tuple_len_in<const NUM: bool>(&self, d: &[u8], r: usize, types: &[crate::types::DataType], null: &[bool]) -> Option<usize> {
        use crate::catalog::relsize::tuple_header;
        use crate::types::DataType as T;
        if (self.ncols as usize) < types.len() {
            return None;
        }
        // (As `stored_tuple_len_with` lays them out: after a header without a null bitmap.)
        let mut off = tuple_header(types.len(), false);
        let mut has_null = false;
        for (c, ty) in types.iter().enumerate() {
            let col = &self.cols[c];
            if col.kind == Kind::Null || is_null(d, col.nulls, r) {
                has_null = true;
                continue;
            }
            let as_null = null.get(c).copied().unwrap_or(false);
            let at = col.at as usize;
            let (len, al) = match (col.kind, ty) {
                (Kind::Bool, T::Bool) if matches!(d[at + r], tag::TRUE | tag::FALSE) => (1, 1),
                (Kind::Fixed { tag: t, .. }, _) => match (ty, t) {
                    (T::Int2, tag::INT2) => (2, 2),
                    (T::Int4, tag::INT4) | (T::Date, tag::DATE) | (T::Float4, tag::FLOAT4) => (4, 4),
                    (T::Int8, tag::INT8) | (T::Float8, tag::FLOAT8) | (T::Timestamp(_), tag::TIMESTAMP) | (T::Timestamptz(_), tag::TIMESTAMPTZ) => (8, 8),
                    _ => return None,
                },
                (Kind::Str { tag: tag::TEXT, .. } | Kind::Dict { tag: tag::TEXT, .. }, T::Text | T::Varchar(_) | T::Bpchar(_)) => {
                    let v = match col.kind {
                        Kind::Str { .. } => {
                            let (a, b) = self.str_span(d, c, r);
                            &d[a..b]
                        }
                        _ => self.dict(d, c, d[at + r]),
                    };
                    if !v.is_ascii() {
                        return None;
                    }
                    // (A char(n)'s value is sized padded to n characters; a short varlena
                    // unaligned, else aligned to 4.)
                    let payload = match ty {
                        T::Bpchar(m) if *m > 4 => v.len().max((*m - 4) as usize),
                        _ => v.len(),
                    };
                    match as_null {
                        true => has_null = true,
                        false if payload < 127 => off += payload + 1,
                        false => off = ((off + 3) & !3) + payload + 4,
                    }
                    continue;
                }
                // (Anything else isn't sized here, but with `NUM` a numeric of one scale: its
                // datum's bytes from its parts, `num_datum`.)
                _ => {
                    if !NUM {
                        return None;
                    }
                    let n = match (col.kind, ty) {
                        (Kind::Num { scale, w }, T::Numeric(_)) => num_datum(sint(d, at + r * w as usize, w), scale, off),
                        _ => None,
                    };
                    let n = n?;
                    match as_null {
                        true => has_null = true,
                        false => off += n,
                    }
                    continue;
                }
            };
            match as_null {
                true => has_null = true,
                false => off = ((off + al - 1) & !(al - 1)) + len,
            }
        }
        if has_null {
            off += tuple_header(types.len(), true) - tuple_header(types.len(), false);
        }
        Some(off)
    }

    /// Row `r`'s TID (heap block, offset), in a block of rows that keep theirs.
    pub fn tid_of(&self, d: &[u8], r: usize) -> Option<(u32, u16)> {
        self.tid.then(|| (self.tb.get(d, r) as u32, self.to.get(d, r) as u16))
    }

    /// Row `r`'s values of the columns `cols` (each below `ncols`), in that order, onto `out`
    /// as the stored values of a row of those columns alone are (after a row's header: their
    /// count, then each value as `value` writes it).
    pub fn picked_into(&self, d: &[u8], r: usize, cols: &[u32], out: &mut Vec<u8>) {
        put_varint(out, cols.len() as u64);
        for &c in cols {
            self.value(d, c as usize, r, out);
        }
    }

    /// Column `c`'s value in row `r` as the row stores it (tag and payload) onto `out`.
    #[inline]
    pub fn value(&self, d: &[u8], c: usize, r: usize, out: &mut Vec<u8>) {
        let col = &self.cols[c];
        if is_null(d, col.nulls, r) || col.kind == Kind::Null {
            out.push(tag::NULL);
            return;
        }
        let at = col.at as usize;
        match col.kind {
            Kind::Null => unreachable!(),
            Kind::Fixed { tag: t, w } => {
                out.push(t);
                out.extend_from_slice(&d[at + r * w as usize..at + (r + 1) * w as usize]);
            }
            Kind::Bool => out.push(d[at + r]),
            Kind::Num { scale, w } => {
                let x = sint(d, at + r * w as usize, w);
                // (The shortest two's complement form, as `i128_signed_le` finds it.)
                let len = (64 - (x ^ (x >> 63)).leading_zeros() + 8) as usize / 8;
                out.push(tag::NUMERIC);
                match scale {
                    0..0x80 => out.push(scale as u8),
                    _ => put_varint(out, scale as u64),
                }
                out.push(len as u8);
                out.extend_from_slice(&x.to_le_bytes()[..len]);
            }
            Kind::Str { tag: t, ow } => {
                let (a, b) = (uint(d, at + r * ow as usize, ow) as usize, uint(d, at + (r + 1) * ow as usize, ow) as usize);
                out.push(t);
                match b - a {
                    n @ 0..0x80 => out.push(n as u8),
                    n => put_varint(out, n as u64),
                }
                let x = col.aux as usize;
                out.extend_from_slice(&d[x + a..x + b]);
            }
            Kind::Dict { tag: t, .. } => {
                let s = self.dict(d, c, d[at + r]);
                out.push(t);
                match s.len() {
                    n @ 0..0x80 => out.push(n as u8),
                    n => put_varint(out, n as u64),
                }
                out.extend_from_slice(s);
            }
            Kind::Raw { ow } => {
                let (a, b) = (uint(d, at + r * ow as usize, ow) as usize, uint(d, at + (r + 1) * ow as usize, ow) as usize);
                let x = col.aux as usize;
                out.extend_from_slice(&d[x + a..x + b]);
            }
        }
    }

    /// Dictionary entry `k` of column `c` (`Kind::Dict`), its (start, end) in `d`.
    #[inline(always)]
    pub fn dict_span(&self, d: &[u8], c: usize, k: u8) -> (usize, usize) {
        let col = &self.cols[c];
        let o = col.aux as usize + k as usize * 2;
        let (a, b) = (u16::from_le_bytes([d[o], d[o + 1]]) as usize, u16::from_le_bytes([d[o + 2], d[o + 3]]) as usize);
        (col.aux2 as usize + a, col.aux2 as usize + b)
    }

    fn dict<'a>(&self, d: &'a [u8], c: usize, k: u8) -> &'a [u8] {
        let (a, b) = self.dict_span(d, c, k);
        &d[a..b]
    }

    /// Row `r`'s value of column `c` as a text's bytes, where it is a text stored as such (a
    /// string of tag TEXT, in place or by its dictionary) and not NULL. None: another kind or a
    /// NULL (`decoded` makes it).
    #[inline(always)]
    pub fn text_bytes<'a>(&self, d: &'a [u8], c: usize, r: usize) -> Option<&'a [u8]> {
        let col = &self.cols[c];
        if is_null(d, col.nulls, r) {
            return None;
        }
        match col.kind {
            Kind::Str { tag: tag::TEXT, .. } => {
                let (a, b) = self.str_span(d, c, r);
                Some(&d[a..b])
            }
            Kind::Dict { tag: tag::TEXT, .. } => Some(self.dict(d, c, d[col.at as usize + r])),
            _ => None,
        }
    }

    /// `Kind::Str`'s row `r`: its bytes' (start, end) in `d`.
    #[inline(always)]
    pub fn str_span(&self, d: &[u8], c: usize, r: usize) -> (usize, usize) {
        let col = &self.cols[c];
        let (Kind::Str { ow, .. } | Kind::Raw { ow }) = col.kind else { return (0, 0) };
        let at = col.at as usize;
        let (a, b) = (uint(d, at + r * ow as usize, ow) as usize, uint(d, at + (r + 1) * ow as usize, ow) as usize);
        (col.aux as usize + a, col.aux as usize + b)
    }

    /// Row `r`'s bytes as format 2 stores them, onto `out` (`rows_into` of the one row: a
    /// column's layout matched once, no push per value).
    pub fn row(&self, d: &[u8], r: usize, out: &mut Vec<u8>) {
        self.rows_into(d, &[r as u32], None, out, &mut Vec::new());
    }

    /// Every row's bytes, in order (`vlen` of them).
    pub fn rows(&self, d: &[u8]) -> Vec<u8> {
        let all: Vec<u32> = (0..self.n).collect();
        let mut out = Vec::with_capacity(self.vlen as usize);
        self.rows_into(d, &all, None, &mut out, &mut Vec::with_capacity(all.len()));
        debug_assert_eq!(out.len(), self.vlen as usize);
        out
    }

    /// Rows `rows` (in that order) as `row` makes each, onto `out`, each one's end in `out`
    /// pushed onto `ends`: a column at a time, one loop of its layout per column (`row` takes
    /// a value at a time, a layout's match and a push each). Each row's length first, its
    /// place then known, so every value is written where it goes. With `mask`, a column it
    /// doesn't mark (or past its end) NULL: rows for a reader of those columns alone.
    pub fn rows_into(&self, d: &[u8], rows: &[u32], mask: Option<&[bool]>, out: &mut Vec<u8>, ends: &mut Vec<usize>) {
        if let [r] = rows {
            self.row_one(d, *r as usize, mask, out);
            ends.push(out.len());
            return;
        }
        let read = |c: usize| mask.is_none_or(|m| m.get(c) == Some(&true));
        // (Per row its length, then where its next byte goes.)
        let hdr = 1 + varint_len(self.ncols as u64);
        // (On the stack for a few rows: a lookup's run is often one row.)
        // (The header's fixed bytes for every row first, then its numbers': a loop of its own, no
        // iterator's call a row.)
        let mut at: smallvec::SmallVec<[usize; 8]> = smallvec::smallvec![hdr; rows.len()];
        for (a, &r) in at.iter_mut().zip(rows) {
            let r = r as usize;
            *a += varint_len(self.xmin.get(d, r));
        }
        if self.tid {
            for (a, &r) in at.iter_mut().zip(rows) {
                let r = r as usize;
                *a += varint_len(self.tb.get(d, r)) + varint_len(self.to.get(d, r));
            }
        }
        // (A run of columns not read: a NULL each, the run at once.)
        let unread = |c: usize| (c..self.ncols as usize).take_while(|&x| !read(x)).count();
        let mut c = 0;
        while c < self.ncols as usize {
            match unread(c) {
                0 => {
                    self.col_lens(d, c, rows, &mut at);
                    c += 1;
                }
                k => {
                    at.iter_mut().for_each(|l| *l += k);
                    c += k;
                }
            }
        }
        let mut end = out.len();
        for a in at.iter_mut() {
            let len = *a;
            *a = end;
            end += len;
            ends.push(end);
        }
        out.resize(end, 0);
        let o = &mut out[..];
        let first = if self.tid { ROW_HEADER_TID } else { ROW_HEADER };
        for (p, &r) in at.iter_mut().zip(rows) {
            let r = r as usize;
            o[*p] = first;
            *p += 1;
            varint_at(o, p, self.xmin.get(d, r));
            if self.tid {
                varint_at(o, p, self.tb.get(d, r));
                varint_at(o, p, self.to.get(d, r));
            }
            varint_at(o, p, self.ncols as u64);
        }
        let mut c = 0;
        while c < self.ncols as usize {
            match unread(c) {
                0 => {
                    self.col_write(d, c, rows, o, &mut at);
                    c += 1;
                }
                k => {
                    at.iter_mut().for_each(|p| {
                        o[*p..*p + k].fill(tag::NULL);
                        *p += k;
                    });
                    c += k;
                }
            }
        }
        debug_assert!(at.iter().zip(&ends[ends.len() - rows.len()..]).all(|(a, e)| a == e));
    }

    /// Row `r` as `rows_into` makes it, onto `out`, with no end pushed: a row taken alone (a
    /// lookup's, a keyed fetch's) into a buffer the caller keeps.
    pub fn row_into(&self, d: &[u8], r: usize, mask: Option<&[bool]>, out: &mut Vec<u8>) {
        self.row_one(d, r, mask, out);
    }

    /// Row `r` as `rows_into` makes it, in a buffer of its length: a row kept on its own
    /// (ANALYZE's sample), made in a thread's buffer kept for it and copied out once, not grown
    /// a value at a time.
    pub fn row_vec(&self, d: &[u8], r: usize) -> Vec<u8> {
        ROW.with(|b| {
            let mut b = b.borrow_mut();
            b.clear();
            self.row_one(d, r, None, &mut b);
            b.to_vec()
        })
    }

    /// Row `r`'s values as `row::decode_row_need` decodes the row made (`rows_into`): the
    /// columns `need` marks decoded (`decoded`), the others NULL, none read after the last one
    /// marked; as many values as the row has columns.
    pub fn decode_need(&self, d: &[u8], r: usize, need: &[bool], scratch: &mut Vec<u8>) -> crate::error::Result<Vec<crate::types::Value>> {
        use crate::types::Value;
        let n = self.ncols as usize;
        let mut row = Vec::with_capacity(n.max(need.len()));
        let last = need[..need.len().min(n)].iter().rposition(|&x| x).map_or(0, |i| i + 1);
        for (c, &want) in need[..last].iter().enumerate() {
            row.push(if want { self.decoded(d, c, r, scratch)? } else { Value::Null });
        }
        row.resize(n, Value::Null);
        Ok(row)
    }

    /// Row `r`'s xmin, as its header holds it (`exec::scan::row_xmin` of the row made).
    pub fn xmin_of(&self, d: &[u8], r: usize) -> u64 {
        self.xmin.get(d, r)
    }

    /// `rows_into` of one row (a keyed fetch's, often alone in its block): its header, then each
    /// column's value onto `out` as it goes (`value`), with no pass for the lengths first.
    /// (Inlined in `rows_into` as before `row_into` and `row_vec` called it too.)
    #[inline(always)]
    fn row_one(&self, d: &[u8], r: usize, mask: Option<&[bool]>, out: &mut Vec<u8>) {
        out.push(if self.tid { ROW_HEADER_TID } else { ROW_HEADER });
        put_varint(out, self.xmin.get(d, r));
        if self.tid {
            put_varint(out, self.tb.get(d, r));
            put_varint(out, self.to.get(d, r));
        }
        put_varint(out, self.ncols as u64);
        for c in 0..self.ncols as usize {
            match mask.is_none_or(|m| m.get(c) == Some(&true)) {
                true => self.value(d, c, r, out),
                false => out.push(tag::NULL),
            }
        }
    }

    /// `rows_into`'s lengths: column `c`'s value's bytes in each of `rows` added to `lens`.
    fn col_lens(&self, d: &[u8], c: usize, rows: &[u32], lens: &mut [usize]) {
        let col = &self.cols[c];
        let at = col.at as usize;
        // (One loop per layout, its value's length inlined in it.)
        #[inline(always)]
        fn each(d: &[u8], nulls: u32, rows: &[u32], lens: &mut [usize], f: impl Fn(usize) -> usize) {
            for (l, &r) in lens.iter_mut().zip(rows) {
                let r = r as usize;
                *l += if is_null(d, nulls, r) { 1 } else { f(r) };
            }
        }
        let nl = col.nulls;
        match col.kind {
            Kind::Null | Kind::Bool => lens.iter_mut().for_each(|l| *l += 1),
            Kind::Fixed { w, .. } if nl == NONE => lens.iter_mut().for_each(|l| *l += 1 + w as usize),
            Kind::Fixed { w, .. } => each(d, nl, rows, lens, |_| 1 + w as usize),
            Kind::Num { scale, w } => {
                let sl = if scale < 0x80 { 1 } else { varint_len(scale as u64) };
                each(d, nl, rows, lens, |r| 2 + sl + num_len(sint(d, at + r * w as usize, w)))
            }
            Kind::Str { ow, .. } => each(d, nl, rows, lens, |r| {
                let n = uint(d, at + (r + 1) * ow as usize, ow) as usize - uint(d, at + r * ow as usize, ow) as usize;
                1 + varint_len(n as u64) + n
            }),
            Kind::Dict { .. } => each(d, nl, rows, lens, |r| {
                let (a, b) = self.dict_span(d, c, d[at + r]);
                1 + varint_len((b - a) as u64) + b - a
            }),
            Kind::Raw { ow } => each(d, nl, rows, lens, |r| uint(d, at + (r + 1) * ow as usize, ow) as usize - uint(d, at + r * ow as usize, ow) as usize),
        }
    }

    /// `rows_into`'s values of column `c`: each of `rows`' written at its place in `o`
    /// (`at`, moved past it), as `value` writes it.
    fn col_write(&self, d: &[u8], c: usize, rows: &[u32], o: &mut [u8], at: &mut [usize]) {
        let col = &self.cols[c];
        let x = col.at as usize;
        // (One loop per layout, its value's writer inlined in it.)
        #[inline(always)]
        fn each(d: &[u8], nulls: u32, rows: &[u32], o: &mut [u8], at: &mut [usize], f: impl Fn(&mut [u8], &mut usize, usize)) {
            for (p, &r) in at.iter_mut().zip(rows) {
                let r = r as usize;
                if is_null(d, nulls, r) {
                    o[*p] = tag::NULL;
                    *p += 1;
                } else {
                    f(o, p, r);
                }
            }
        }
        let nl = col.nulls;
        match col.kind {
            Kind::Null => {
                for p in at.iter_mut() {
                    o[*p] = tag::NULL;
                    *p += 1;
                }
            }
            Kind::Fixed { tag: t, w } => {
                // (The usual widths' copies of a constant length: a move each, no call.)
                #[inline(always)]
                fn fixed<const W: usize>(d: &[u8], nl: u32, rows: &[u32], o: &mut [u8], at: &mut [usize], t: u8, x: usize) {
                    each(d, nl, rows, o, at, |o, p, r| {
                        o[*p] = t;
                        let v: [u8; W] = d[x + r * W..x + (r + 1) * W].try_into().unwrap();
                        o[*p + 1..*p + 1 + W].copy_from_slice(&v);
                        *p += 1 + W;
                    })
                }
                match w {
                    2 => fixed::<2>(d, nl, rows, o, at, t, x),
                    4 => fixed::<4>(d, nl, rows, o, at, t, x),
                    8 => fixed::<8>(d, nl, rows, o, at, t, x),
                    _ => each(d, nl, rows, o, at, |o, p, r| {
                        let w = w as usize;
                        o[*p] = t;
                        o[*p + 1..*p + 1 + w].copy_from_slice(&d[x + r * w..x + (r + 1) * w]);
                        *p += 1 + w;
                    }),
                }
            }
            Kind::Bool => each(d, nl, rows, o, at, |o, p, r| {
                o[*p] = d[x + r];
                *p += 1;
            }),
            Kind::Num { scale, w } => each(d, nl, rows, o, at, |o, p, r| {
                let v = sint(d, x + r * w as usize, w);
                let len = num_len(v);
                o[*p] = tag::NUMERIC;
                *p += 1;
                varint_at(o, p, scale as u64);
                o[*p] = len as u8;
                for (i, b) in v.to_le_bytes()[..len].iter().enumerate() {
                    o[*p + 1 + i] = *b;
                }
                *p += 1 + len;
            }),
            Kind::Str { tag: t, ow } => each(d, nl, rows, o, at, |o, p, r| {
                let (a, b) = (uint(d, x + r * ow as usize, ow) as usize, uint(d, x + (r + 1) * ow as usize, ow) as usize);
                o[*p] = t;
                *p += 1;
                varint_at(o, p, (b - a) as u64);
                let y = col.aux as usize;
                o[*p..*p + b - a].copy_from_slice(&d[y + a..y + b]);
                *p += b - a;
            }),
            Kind::Dict { tag: t, .. } => each(d, nl, rows, o, at, |o, p, r| {
                let (a, b) = self.dict_span(d, c, d[x + r]);
                o[*p] = t;
                *p += 1;
                varint_at(o, p, (b - a) as u64);
                o[*p..*p + b - a].copy_from_slice(&d[a..b]);
                *p += b - a;
            }),
            Kind::Raw { ow } => each(d, nl, rows, o, at, |o, p, r| {
                let (a, b) = (uint(d, x + r * ow as usize, ow) as usize, uint(d, x + (r + 1) * ow as usize, ow) as usize);
                let y = col.aux as usize;
                o[*p..*p + b - a].copy_from_slice(&d[y + a..y + b]);
                *p += b - a;
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::row;
    use crate::types::Value;
    use crate::types::numeric::Numeric;

    fn stored(r: &[Value], tid: bool, xmin: u64) -> Vec<u8> {
        let mut b = vec![if tid { ROW_HEADER_TID } else { ROW_HEADER }];
        put_varint(&mut b, xmin);
        if tid {
            put_varint(&mut b, xmin / 3);
            put_varint(&mut b, xmin % 300);
        }
        b.extend(row::encode_row(r));
        b
    }

    /// Rows of every kind of column (NULLs, mixed tags, numerics past a word and of two scales,
    /// strings long and few) come back from their section byte for byte, with and without TIDs.
    #[test]
    fn sections_give_their_rows_back() {
        let num = |s: &str| Value::numeric(Numeric::parse_pg(s).unwrap());
        for tid in [false, true] {
            for n in [1usize, 2, 7, 60, 300] {
                let rows: Vec<Vec<Value>> = (0..n)
                    .map(|i| {
                        let i = i as i64;
                        vec![
                            Value::Int4(i as i32 * 7 - 100),
                            if i % 5 == 0 { Value::Null } else { num(&format!("{}.{:02}", i * 37 - 500, i % 100)) },
                            Value::Text(["A", "N", "R"][(i % 3) as usize].into()),
                            Value::Text("x".repeat((i * 13 % 300) as usize).into()),
                            Value::Date(9000 + i as i32),
                            if i % 4 == 0 { Value::Bool(true) } else if i % 4 == 1 { Value::Null } else { Value::Bool(false) },
                            if i % 3 == 0 { Value::Int8(i) } else { Value::Int4(i as i32) },
                            num(if i % 2 == 0 { "123456789012345678901234567890.5" } else { "1.5" }),
                            num(&format!("{}", i - 3)),
                            Value::Null,
                            Value::Float8(i as f64 / 7.0),
                            Value::Interval(crate::types::Interval { months: i as i32, days: 2, micros: 3 }),
                            if i % 2 == 0 { num("1.50") } else { num("2.5") },
                        ]
                    })
                    .collect();
                let enc: Vec<Vec<u8>> = rows.iter().enumerate().map(|(i, r)| stored(r, tid, 1000 + i as u64 * 7)).collect();
                let refs: Vec<&[u8]> = enc.iter().map(|v| v.as_slice()).collect();
                let mut out = vec![9u8; 5];
                assert!(encode(&refs, 5, &mut out), "n {n} tid {tid}");
                let d = ColDir::parse(&out, 5, out.len()).unwrap();
                let all: Vec<u8> = enc.concat();
                assert_eq!(d.rows(&out), all);
                assert_eq!(d.vlen as usize, all.len());
                // (Some rows, out of order, onto bytes there already.)
                let pick: Vec<u32> = [n - 1, 0, n / 2, n / 3].into_iter().map(|r| r as u32).collect();
                let (mut got, mut ends) = (b"ab".to_vec(), Vec::new());
                d.rows_into(&out, &pick, None, &mut got, &mut ends);
                let want: Vec<u8> = b"ab".iter().copied().chain(pick.iter().flat_map(|&r| enc[r as usize].iter().copied())).collect();
                assert_eq!(got, want);
                assert_eq!(*ends.last().unwrap(), want.len());
                // (Each row's columns decoded straight from the section as `decode_row_need`
                // decodes the row made, for masks of all, some, none and more than its columns;
                // and its xmin.)
                let ncols = rows[0].len();
                let masks: Vec<Vec<bool>> = vec![vec![true; ncols], (0..ncols).map(|c| c % 3 == 1).collect(), vec![false; ncols], vec![true; ncols + 2], vec![false, true]];
                let mut scratch = Vec::new();
                for (r, row_vals) in rows.iter().enumerate() {
                    let data = row::encode_row(row_vals);
                    for m in &masks {
                        assert_eq!(d.decode_need(&out, r, m, &mut scratch).unwrap(), row::decode_row_need(&data, m).unwrap(), "n {n} row {r} mask {m:?}");
                    }
                    assert_eq!(d.xmin_of(&out, r), 1000 + r as u64 * 7);
                }
            }
        }
        // (Rows of two column counts, or a row with values stored out of line: not a section.)
        let a = stored(&[Value::Int4(1)], false, 1);
        let b = stored(&[Value::Int4(1), Value::Int4(2)], false, 1);
        let mut out = Vec::new();
        assert!(!encode(&[&a, &b], 0, &mut out) && out.is_empty());
        let mut c = a.clone();
        c[0] = row::ROW_HEADER_EXT;
        assert!(!encode(&[&c], 0, &mut out) && out.is_empty());
    }

    /// A row with numerics is sized from its column block (`ColDir::tuple_len`) and from its
    /// stored bytes (`row::stored_tuple_len`) as its values size it (`relsize::heap_tuple_len`),
    /// with and without columns taken as NULL: numerics of scales 0 to 8 at base-10000 digit
    /// boundaries (9,999 / 10,000 and past them, in the integer part and the fraction), zero,
    /// negative, NULL, up to i64's; and from stored bytes alone NaN, the infinities and values
    /// past i64, and values at the edges of each stored length (-128 / -129, 32,767 / 32,768 ...),
    /// whose bytes are checked to be their shortest two's complement. Their digits are counted as
    /// from their text (`relsize::numeric_digits`).
    #[test]
    fn numerics_are_sized_from_their_parts() {
        use crate::catalog::relsize;
        use crate::types::DataType;
        let dec = |u: i128, s: usize| {
            let a = u.unsigned_abs().to_string();
            let a = if a.len() <= s { "0".repeat(s + 1 - a.len()) + &a } else { a };
            let (i, f) = a.split_at(a.len() - s);
            let n: Numeric = format!("{}{i}{}{f}", if u < 0 { "-" } else { "" }, if s > 0 { "." } else { "" }).parse().unwrap();
            Value::numeric(n)
        };
        let text = |v: &Value, _: &DataType| match v {
            Value::Numeric(n) => n.to_string(),
            other => panic!("{other:?}"),
        };
        let mags: [i128; 20] = [0, 1, 9, 10, 127, 128, 9_999, 10_000, 10_001, 32_767, 32_768, 99_999_999, 100_000_000, 100_010_000, 999_999_999_999, 1_000_000_000_000, 1_000_000_000_000_001, 999_999_999_999_999_999, 9_223_372_036_854_775_807, 5];
        let scales = [0usize, 1, 2, 3, 4, 5, 8];
        // (Every value's digits as its text gives them.)
        for &s in &scales {
            for &m in &mags {
                for u in [m, -m] {
                    let Value::Numeric(n) = dec(u, s) else { unreachable!() };
                    let want = relsize::numeric_digits(&n.to_string());
                    assert_eq!(relsize::scaled_numeric_digits(u.unsigned_abs(), s as u32), Some(want), "{u} scale {s}");
                }
            }
        }
        // (A stored numeric's bytes are its unscaled value's shortest little-endian two's
        // complement (`decint::i128_signed_le`): the sign is its last byte's top bit, which the
        // sizing sign-extends from, at every length's edges.)
        for &u in &[127i128, 128, 129, -127, -128, -129, 32_767, 32_768, -32_768, -32_769, 8_388_607, -8_388_608, -8_388_609, i64::MAX as i128, i64::MIN as i128, -(1i128 << 100)] {
            let b = row::encode_row(&[dec(u, 0)]);
            // (Its column count, its tag, its scale, then its bytes' length and the bytes.)
            let mut p = 0;
            assert_eq!(get_varint(&b, &mut p).unwrap(), 1);
            assert_eq!(b[p], tag::NUMERIC, "{u}");
            p += 1;
            assert_eq!(get_varint(&b, &mut p).unwrap(), 0);
            let n = get_varint(&b, &mut p).unwrap() as usize;
            let v = &b[p..p + n];
            let fits = |k: usize| k >= 16 || (-(1i128 << (8 * k - 1))..1i128 << (8 * k - 1)).contains(&u);
            assert!(fits(n) && (n == 1 || !fits(n - 1)), "{u}: {n} bytes");
            let mut w = [if v[n - 1] & 0x80 != 0 { 0xFF } else { 0 }; 16];
            w[..n].copy_from_slice(v);
            assert_eq!(i128::from_le_bytes(w), u);
            let want = relsize::heap_tuple_len(&[DataType::Numeric(-1)], &[dec(u, 0)], &text);
            assert_eq!(row::stored_tuple_len(&b, &[DataType::Numeric(-1)], &[]), Some(want), "{u}");
        }
        let mut types = vec![DataType::Int4];
        types.extend(scales.iter().map(|_| DataType::Numeric(-1)));
        types.extend([DataType::Numeric(-1), DataType::Text]);
        let rows: Vec<Vec<Value>> = (0..2 * mags.len())
            .map(|i| {
                let sign = if i % 2 == 1 { -1 } else { 1 };
                let mut r = vec![Value::Int4(i as i32)];
                r.extend(scales.iter().enumerate().map(|(c, &s)| dec(sign * mags[(i / 2 + 3 * c) % mags.len()], s)));
                r.push(if i % 4 == 0 { Value::Null } else { dec(mags[i % mags.len()], 2) });
                r.push(Value::Text("x".repeat(i * 7).into()));
                r
            })
            .collect();
        let enc: Vec<Vec<u8>> = rows.iter().enumerate().map(|(i, r)| stored(r, false, 1000 + i as u64)).collect();
        let refs: Vec<&[u8]> = enc.iter().map(|v| v.as_slice()).collect();
        let mut out = Vec::new();
        assert!(encode(&refs, 0, &mut out));
        let d = ColDir::parse(&out, 0, out.len()).unwrap();
        for c in 1..=scales.len() + 1 {
            assert!(matches!(d.cols[c].kind, Kind::Num { .. }), "column {c}: {:?}", d.cols[c].kind);
        }
        let masks: Vec<Vec<bool>> = vec![Vec::new(), (0..types.len()).map(|c| c == 2 || c == types.len() - 1).collect()];
        for null in &masks {
            for (r, vals) in rows.iter().enumerate() {
                let as_valued: Vec<Value> = vals.iter().enumerate().map(|(c, v)| if null.get(c) == Some(&true) { Value::Null } else { v.clone() }).collect();
                let want = relsize::heap_tuple_len(&types, &as_valued, &text);
                assert_eq!(row::stored_tuple_len(&row::encode_row(vals), &types, null), Some(want), "row {r} mask {null:?}");
                assert_eq!(d.tuple_len(&out, r, &types, null), Some(want), "row {r} mask {null:?}");
            }
        }
        // (From stored bytes: NaN and the infinities, a value past i64 within an i128; a value
        // past an i128, and one whose digits are counted from its text, aren't sized there.)
        let ty = [DataType::Numeric(-1)];
        for (v, sized) in [
            (Value::numeric(Numeric::NaN), true),
            (Value::numeric(Numeric::PosInf), true),
            (Value::numeric(Numeric::NegInf), true),
            (dec(-123_456_789_012_345_678_901_234_567_890, 2), true),
            (dec(1, 40), false),
        ] {
            let want = relsize::heap_tuple_len(&ty, std::slice::from_ref(&v), &text);
            let got = row::stored_tuple_len(&row::encode_row(std::slice::from_ref(&v)), &ty, &[]);
            assert_eq!(got, sized.then_some(want), "{v:?}");
        }
        let big: Numeric = format!("1{}", "0".repeat(45)).parse().unwrap();
        assert_eq!(row::stored_tuple_len(&row::encode_row(&[Value::numeric(big)]), &ty, &[]), None);
    }

    /// A numeric's shortest form is told by its bits as `decint::i128_signed_le` tells it.
    #[test]
    fn numeric_parts_take_the_shortest_form() {
        let mut xs: Vec<i64> = vec![0, 1, -1, i64::MIN, i64::MAX];
        for s in 0..63 {
            for d in [-1i64, 0, 1] {
                xs.push((1i64 << s).wrapping_add(d));
                xs.push((-(1i64 << s)).wrapping_add(d));
            }
        }
        for x in xs {
            let (b, n) = crate::types::decint::i128_signed_le(x as i128);
            let mut v = vec![tag::NUMERIC, 2, n as u8];
            v.extend_from_slice(&b[..n]);
            assert_eq!(num_parts(&v), Some((2, x, n)), "{x}");
            if n < 8 {
                // (A longer form of the same value is not the row encoder's.)
                let mut w = vec![tag::NUMERIC, 2, n as u8 + 1];
                w.extend_from_slice(&b[..n + 1]);
                assert_eq!(num_parts(&w), None, "{x}");
            }
        }
    }

    /// Rows with a number or value written longer than the form a section writes it back in: a
    /// header number (xmin, a TID's block or offset) or the column count make no section; a
    /// string's length or a numeric's bytes are kept as the column's bytes (a raw column). Either
    /// way no row comes back changed (release builds don't make the rows back to check).
    #[test]
    fn rows_in_longer_forms_come_back_as_they_were() {
        let num = |s: &str| Value::numeric(Numeric::parse_pg(s).unwrap());
        let val = |v: Value| row::encode_row(&[v])[1..].to_vec();
        let vals = |i: u8| vec![val(Value::Int4(i as i32)), val(Value::Text(format!("t{i}").into())), val(num(&format!("{i}.5")))];
        let make = |hdr: &[u8], ncols: &[u8], vs: &[Vec<u8>]| -> Vec<u8> { [hdr, ncols, &vs.concat()].concat() };
        let back = |rows: &[Vec<u8>]| -> bool {
            let refs: Vec<&[u8]> = rows.iter().map(|v| v.as_slice()).collect();
            let mut out = Vec::new();
            if !encode(&refs, 0, &mut out) {
                assert!(out.is_empty());
                return false;
            }
            let d = ColDir::parse(&out, 0, out.len()).unwrap();
            assert_eq!(d.rows(&out), rows.concat());
            true
        };
        for tid in [false, true] {
            // (A TID's block and offset as `stored` writes them from the xmin.)
            let hdr = |i: u8| if tid { vec![ROW_HEADER_TID, 5 + i, (5 + i) / 3, 5 + i] } else { vec![ROW_HEADER, 5 + i] };
            let rows: Vec<Vec<u8>> = (0..8).map(|i| make(&hdr(i), &[3], &vals(i))).collect();
            let i = 3u8;
            assert_eq!(rows[i as usize], stored(&[Value::Int4(3), Value::Text("t3".into()), num("3.5")], tid, 8));
            assert!(back(&rows));
            let with = |r: Vec<u8>| {
                let mut rs = rows.clone();
                rs[i as usize] = r;
                rs
            };
            // (Header numbers and the column count two bytes long.)
            let mut longer = vec![[hdr(i)[0], 0x80 | (5 + i), 0x00].as_slice(), &hdr(i)[2..]].concat();
            assert!(!back(&with(make(&longer, &[3], &vals(i)))), "xmin tid {tid}");
            if tid {
                longer = vec![ROW_HEADER_TID, 5 + i, 0x81, 0x00, 2];
                assert!(!back(&with(make(&longer, &[3], &vals(i)))), "TID block");
                longer = vec![ROW_HEADER_TID, 5 + i, 1, 0x82, 0x00];
                assert!(!back(&with(make(&longer, &[3], &vals(i)))), "TID offset");
            }
            assert!(!back(&with(make(&hdr(i), &[0x83, 0x00], &vals(i)))), "column count tid {tid}");
            // (A row of the other header among them, `[FE, 8, 3, 0, 1, int4]`: also the bytes of a
            // row without a TID of three columns, NULL, false and an int4.)
            if !tid {
                let rs: Vec<Vec<u8>> = (0..8u8).map(|j| make(&hdr(j), &[3], &[vec![tag::NULL], vec![tag::FALSE], val(Value::Int4(j as i32))])).collect();
                assert!(back(&rs));
                let mut mixed = rs.clone();
                mixed[3] = [vec![ROW_HEADER_TID, 8, 3, 0, 1], val(Value::Int4(9))].concat();
                assert!(!back(&mixed), "rows with and without TIDs");
            }
            // (A string's length in two bytes; a numeric's unscaled value in two.)
            let mut vs = vals(i);
            vs[1] = vec![tag::TEXT, 0x82, 0x00, b't', b'3'];
            assert!(back(&with(make(&hdr(i), &[3], &vs))), "string tid {tid}");
            let mut vs = vals(i);
            assert_eq!(vs[2], vec![tag::NUMERIC, 1, 1, 35]);
            vs[2] = vec![tag::NUMERIC, 1, 2, 35, 0];
            assert!(back(&with(make(&hdr(i), &[3], &vs))), "numeric tid {tid}");
        }
    }

    /// Every block of rows the encoder takes comes back from its section byte for byte, and it
    /// takes exactly the blocks whose header numbers are under 2^63. 3,000 random blocks (a fixed
    /// seed), both entry points (`encode`, and `encode_lens`, a compaction's), columns of every
    /// layout and the values at their edges: NULLs (none, some, all), empty strings, strings of
    /// 127 / 128 bytes and of 70,000, few distinct strings (a dictionary) and all distinct,
    /// numerics NaN / ±Infinity / zero / of up to 40 digits and of one scale or several, fixed
    /// widths at their limits and NaN floats, booleans, columns of mixed types (char, interval,
    /// timetz, macaddr, tid among them); xmin and a TID's block and offset at every varint
    /// length's edge up to u64::MAX. This, not a round trip of every block, is what checks the
    /// encoder in release builds (`made_back` runs in debug builds alone).
    #[test]
    fn random_blocks_come_back_or_stay_rows() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                // (splitmix64.)
                self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = self.0;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^ (z >> 31)
            }
            fn below(&mut self, n: u64) -> u64 {
                self.next() % n
            }
            fn pick<T: Clone>(&mut self, xs: &[T]) -> T {
                xs[self.below(xs.len() as u64) as usize].clone()
            }
        }
        let mut g = Rng(0x0356_5EED);
        // (Each varint length's edges below 2^63.)
        let edges: Vec<u64> = [0u64, 1, 127, 128, (1 << 14) - 1, 1 << 14, (1 << 21) - 1, 1 << 21, (1 << 28) - 1, 1 << 28, 1 << 35, 1 << 42, 1 << 49, (1 << 56) - 1, 1 << 56, (1 << 63) - 1].to_vec();
        let text = |g: &mut Rng| -> String {
            let len = match g.below(400) {
                0 => 70_000,
                1..=40 => 0,
                41..=80 => g.pick(&[1, 7, 8, 9, 127, 128, 129, 255, 256]),
                _ => g.below(300) as usize,
            };
            (0..len).map(|_| (b'a' + g.below(26) as u8) as char).collect()
        };
        let numeric = |g: &mut Rng, scale: u32| -> Value {
            let n = match g.below(30) {
                0 => Numeric::NaN,
                1 => Numeric::PosInf,
                2 => Numeric::NegInf,
                3 => Numeric::parse_pg(&format!("0.{}", "0".repeat(scale as usize))).unwrap(),
                _ => {
                    let most = if g.below(4) == 0 { 40 } else { 12 };
                    let digits = 1 + g.below(most) as usize;
                    let mut d: String = (0..digits).map(|_| (b'0' + g.below(10) as u8) as char).collect();
                    let sc = (scale as usize).min(digits);
                    if sc > 0 {
                        d.insert(digits - sc, '.');
                    }
                    let sign = if g.below(3) == 0 { "-" } else { "" };
                    Numeric::parse_pg(&format!("{sign}{d}")).unwrap()
                }
            };
            Value::numeric(n)
        };
        let mut sections = 0;
        for case in 0..3000u32 {
            let most = if g.below(8) == 0 { 300 } else { 40 };
            let n = 1 + g.below(most) as usize;
            let ncols = 1 + g.below(12) as usize;
            let tid = g.below(2) == 0;
            // (One block in 20 has a header number of 2^63 or more: no section.)
            let huge = g.below(20) == 0;
            let kinds: Vec<(u64, u64, u32, Vec<String>)> = (0..ncols)
                .map(|_| {
                    let pool: Vec<String> = (0..1 + g.below(40)).map(|_| text(&mut g)).collect();
                    (g.below(15), g.pick(&[0, 0, 10, 50, 100]), g.below(9) as u32, pool)
                })
                .collect();
            let value = |g: &mut Rng, kind: u64, scale: u32, pool: &[String]| -> Value {
                let (x, y, z) = (g.next(), g.next(), g.next());
                match kind {
                    0 => Value::Int2(g.pick(&[i16::MIN, -1, 0, 1, i16::MAX, x as i16])),
                    1 => Value::Int4(g.pick(&[i32::MIN, -1, 0, 1, i32::MAX, x as i32])),
                    2 => Value::Int8(g.pick(&[i64::MIN, -1, 0, 1, i64::MAX, x as i64])),
                    3 => Value::Float4(g.pick(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, f32::from_bits(x as u32)])),
                    4 => Value::Float8(g.pick(&[f64::NAN, f64::INFINITY, -0.0, f64::from_bits(x)])),
                    5 => Value::Date(x as i32),
                    6 => g.pick(&[Value::Timestamp(x as i64), Value::Timestamptz(y as i64), Value::Time(z as i64 & 0xFF_FFFF_FFFF)]),
                    7 => g.pick(&[Value::Oid(x as u32), Value::Money(y as i64), Value::PgLsn(z), Value::Xid8(x ^ y)]),
                    8 => {
                        let sc = if g.below(5) == 0 { g.below(9) as u32 } else { scale };
                        numeric(g, sc)
                    }
                    9 => Value::Text(g.pick(pool).into()),
                    10 => Value::Text(text(g).into()),
                    11 => Value::Bytea(text(g).into_bytes().into()),
                    12 => Value::Bool(g.below(2) == 0),
                    13 => Value::Null,
                    _ => match g.below(8) {
                        0 => Value::Char(x as u8),
                        1 => Value::Interval(crate::types::Interval { months: x as i32, days: y as i32, micros: z as i64 }),
                        2 => Value::Timetz(x as i64 & 0xFF_FFFF_FFFF, (y % 100_000) as i32 - 50_000),
                        3 => Value::Macaddr(x.to_le_bytes()[..6].try_into().unwrap()),
                        4 => Value::Tid(x as u32, y as u16),
                        5 => Value::Text(text(g).into()),
                        6 => {
                            let sc = g.below(9) as u32;
                            numeric(g, sc)
                        }
                        _ => Value::Int4(x as i32),
                    },
                }
            };
            let num = |g: &mut Rng| {
                if g.below(10) == 0 {
                    return g.pick(&edges);
                }
                let bits = g.below(40);
                g.below(1 << bits)
            };
            let mut rows: Vec<Vec<u8>> = Vec::with_capacity(n);
            let big_row = g.below(n as u64) as usize;
            for r in 0..n {
                let mut b = vec![if tid { ROW_HEADER_TID } else { ROW_HEADER }];
                let mut h = [num(&mut g), num(&mut g), num(&mut g)];
                if huge && r == big_row {
                    h[g.below(if tid { 3 } else { 1 }) as usize] = g.pick(&[1u64 << 63, u64::MAX]);
                }
                for x in &h[..if tid { 3 } else { 1 }] {
                    put_varint(&mut b, *x);
                }
                let vals: Vec<Value> = kinds.iter().map(|(k, nulls, sc, pool)| if g.below(100) < *nulls { Value::Null } else { value(&mut g, *k, *sc, pool) }).collect();
                b.extend(row::encode_row(&vals));
                rows.push(b);
            }
            let vbase = g.below(16) as usize;
            let mut out = vec![7u8; vbase];
            let refs: Vec<&[u8]> = rows.iter().map(|v| v.as_slice()).collect();
            let ok = match case % 2 {
                0 => encode(&refs, vbase, &mut out),
                _ => {
                    let lens: Vec<u32> = rows.iter().map(|r| r.len() as u32).collect();
                    encode_lens(&rows.concat(), &lens, &[], &[], vbase, &mut out)
                }
            };
            assert_eq!(ok, !huge, "case {case}: n {n} ncols {ncols} tid {tid}");
            if !ok {
                assert_eq!(out, vec![7u8; vbase], "case {case}");
                continue;
            }
            sections += 1;
            let d = ColDir::parse(&out, vbase, out.len()).unwrap();
            assert_eq!(d.rows(&out), rows.concat(), "case {case}: n {n} ncols {ncols} tid {tid}");
            let r = g.below(n as u64) as usize;
            let mut one = Vec::new();
            d.row(&out, r, &mut one);
            assert_eq!(one, rows[r], "case {case} row {r}");
        }
        assert!(sections > 2500, "{sections}");
    }

    /// A block's keys written as a key column (table rows' keys: a prefix, a row id, a version)
    /// are found by a seek at their rows, and from any row before (`key_seek_from`); keys out of
    /// order never make a key column.
    #[test]
    fn keyed_sections_find_their_keys() {
        for n in [1usize, 2, 60, 300] {
            let enc: Vec<Vec<u8>> = (0..n).map(|i| stored(&[Value::Int4(i as i32), Value::Text("k".into())], true, 1000 + i as u64)).collect();
            let keys: Vec<Vec<u8>> = (0..n)
                .map(|i| {
                    let mut k = b"\x01tbl".to_vec();
                    k.extend_from_slice(&(i as u64 * 3 + 5).to_be_bytes());
                    k.extend_from_slice(&(!(77 + (i % 2) as u64)).to_be_bytes());
                    k
                })
                .collect();
            let refs: Vec<&[u8]> = enc.iter().map(|v| v.as_slice()).collect();
            let krefs: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
            let mut out = Vec::new();
            assert!(encode_keyed(&refs, &krefs, 0, &mut out), "n {n}");
            let d = ColDir::parse(&out, 0, out.len()).unwrap();
            assert!(d.has_keys(), "n {n}");
            for (r, k) in keys.iter().enumerate() {
                assert_eq!(d.key_seek(&out, k).map(|(x, same, _)| (x, same)), Some((r as u32, true)), "n {n} row {r}");
            }
            // (From any row not after the answer, `key_seek_from` finds what `key_seek` does: the
            // rows' keys, the keys between them, the one past the last.)
            for x in 0..n as u64 * 3 + 8 {
                let mut k = b"\x01tbl".to_vec();
                k.extend_from_slice(&x.to_be_bytes());
                k.extend_from_slice(&(!77u64).to_be_bytes());
                let want = d.key_seek(&out, &k);
                let upto = want.map_or(n, |w| w.0 as usize);
                for from in 0..=upto {
                    assert_eq!(d.key_seek_from(&out, &k, from), want, "n {n} key {x} from {from}");
                }
            }
            assert_eq!(d.rows(&out), enc.concat());
            if n > 1 {
                let rev: Vec<&[u8]> = krefs.iter().rev().copied().collect();
                let mut out = Vec::new();
                let ok = encode_keyed(&refs, &rev, 0, &mut out);
                assert!(!ok || !ColDir::parse(&out, 0, out.len()).unwrap().has_keys(), "n {n}");
            }
        }
    }
}
