//! Sorts that come out exactly as Postgres's quicksort's (`pgsort`) would, done faster:
//! when every sort key's values encode as bytes that order as `compare_values` orders them
//! (no USING operator; integers, floats, numerics, dates and times, booleans, text compared
//! as its bytes), the rows are sorted by those bytes with Rust's sort. That gives the
//! quicksort's order whenever no two rows with equal keys differ (how equal, identical rows
//! are arranged can't be seen), which is checked after sorting; when some do, Postgres's
//! sort runs from the rows as they were, comparing their bytes (the same comparisons'
//! outcomes as comparing the values: the same order).

use super::{ExecCtx, Row};
use crate::error::Result;
use crate::sql::plan::SortKey;
use crate::types::Value;
use std::cmp::Ordering;

/// What a key column's values are, for one encoding to cover them all.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Int,
    Float,
    Bool,
    Date,
    Micros,
    Text,
    Numeric,
}

fn class(v: &Value) -> Option<Class> {
    Some(match v {
        Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Oid(_) | Value::Char(_) => Class::Int,
        Value::Float4(_) | Value::Float8(_) => Class::Float,
        Value::Bool(_) => Class::Bool,
        Value::Date(_) => Class::Date,
        Value::Time(_) | Value::Timestamp(_) | Value::Timestamptz(_) => Class::Micros,
        Value::Text(s) if !s.as_bytes().contains(&0) => Class::Text,
        Value::Numeric(_) => Class::Numeric,
        _ => return None,
    })
}

/// `encode` of a bpchar key's value: a text without its trailing spaces (bpcharcmp).
fn encode_bpchar(v: &Value, desc: bool, nulls_first: bool, out: &mut Vec<u8>) {
    let Value::Text(s) = v else { return encode(v, desc, nulls_first, out) };
    out.push(1);
    let start = out.len();
    out.extend_from_slice(crate::types::text::bpchar_trim(s).as_bytes());
    out.push(0);
    if desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// Append `v`'s order-preserving bytes (ascending; inverted for DESC; NULLs placed as
/// `compare_values` places them whatever the direction).
fn encode(v: &Value, desc: bool, nulls_first: bool, out: &mut Vec<u8>) {
    if v.is_null() {
        out.push(if nulls_first { 0 } else { 2 });
        return;
    }
    out.push(1);
    let start = out.len();
    match v {
        Value::Float4(_) | Value::Float8(_) => {
            let f = v.as_f64().unwrap_or(0.0);
            // (float_cmp: NaN above everything, -0 equal to 0.)
            let bits = if f.is_nan() {
                u64::MAX
            } else {
                let f = if f == 0.0 { 0.0 } else { f };
                let b = f.to_bits();
                if b >> 63 == 1 { !b } else { b | (1 << 63) }
            };
            out.extend_from_slice(&bits.to_be_bytes());
        }
        Value::Bool(b) => out.push(*b as u8),
        Value::Date(d) => out.extend_from_slice(&((*d as u32) ^ (1 << 31)).to_be_bytes()),
        Value::Time(t) | Value::Timestamp(t) | Value::Timestamptz(t) => {
            out.extend_from_slice(&((*t as u64) ^ (1 << 63)).to_be_bytes())
        }
        Value::Text(s) => {
            out.extend_from_slice(s.as_bytes());
            out.push(0);
        }
        Value::Numeric(n) => numeric_key(n, out),
        v => {
            let i = v.as_i64().unwrap_or(0);
            out.extend_from_slice(&((i as u64) ^ (1 << 63)).to_be_bytes());
        }
    }
    if desc {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// A numeric's order-preserving bytes, equal for equal values (1.0 and 1.00): -Infinity,
/// negatives, zero, positives, Infinity, NaN; a finite value's decimal exponent then its
/// significant digits (trailing zeros dropped), inverted for negatives.
fn numeric_key(n: &crate::types::numeric::Numeric, out: &mut Vec<u8>) {
    use crate::types::numeric::Numeric as N;
    let (int, scale) = match n {
        N::NegInf => return out.push(0),
        N::PosInf => return out.push(4),
        N::NaN => return out.push(5),
        N::Finite { int, scale } => (int, *scale),
    };
    if int.is_zero() {
        return out.push(2);
    }
    let digits = int.abs().to_string();
    let sig = digits.trim_end_matches('0');
    let exp = digits.len() as i64 - scale as i64;
    let neg = int.is_negative();
    out.push(if neg { 1 } else { 3 });
    let start = out.len();
    out.extend_from_slice(&((exp.clamp(i32::MIN as i64, i32::MAX as i64) as i32 as u32) ^ (1 << 31)).to_be_bytes());
    out.extend_from_slice(sig.as_bytes());
    out.push(0);
    if neg {
        for b in &mut out[start..] {
            *b = !*b;
        }
    }
}

/// The bytes a numeric's packed key takes (`numeric_bits`).
const NUMERIC_KEY_BYTES: u32 = 11;

/// A finite numeric `v * 10^-scale` as a number of eleven bytes that orders as
/// `numeric_key`'s bytes do, equal for equal values (1.0 and 1.00): its class (1 a negative,
/// 2 zero, 3 a positive; `numeric_special`'s between and around them), then for a nonzero
/// value its decimal exponent (the place of its first digit, two bytes) and its digits as
/// one number of nineteen, the first digit first (eight bytes), both inverted for a
/// negative. None: more than nineteen significant digits, or an exponent past two bytes;
/// such a value's key is compared as a value.
#[inline(never)]
fn numeric_bits(v: i128, scale: u32) -> Option<u128> {
    if v == 0 {
        return Some(2 << 80);
    }
    let mut m = v.unsigned_abs();
    let mut digits = m.ilog10() + 1;
    let exp = digits as i64 - scale as i64;
    // (Trailing zeros say nothing: 1.0 is 1.)
    while digits > 19 {
        if m % 10 != 0 {
            return None;
        }
        m /= 10;
        digits -= 1;
    }
    let exp = i16::try_from(exp).ok()?;
    let body = ((((exp as u16) ^ 0x8000) as u128) << 64) | (m as u64 * 10u64.pow(19 - digits)) as u128;
    Some(if v < 0 { (1 << 80) | (!body & ((1 << 80) - 1)) } else { (3 << 80) | body })
}

/// `numeric_bits` of a numeric that isn't finite: -Infinity under every number, Infinity
/// over them, NaN over that (numeric_cmp).
fn numeric_special(n: &crate::types::numeric::Numeric) -> Option<u128> {
    use crate::types::numeric::Numeric as N;
    Some(match n {
        N::NegInf => 0,
        N::PosInf => 4 << 80,
        N::NaN => 5 << 80,
        N::Finite { .. } => return None,
    })
}

/// `numeric_bits` of a value (None: not a numeric, or one that doesn't pack: its integer
/// past an i128 too, agent 351's review).
#[inline(never)]
fn numeric_bits_of(v: &Value) -> Option<u128> {
    let Value::Numeric(n) = v else { return None };
    match n.as_ref() {
        crate::types::numeric::Numeric::Finite { int, scale } => numeric_bits(int.to_i128()?, *scale),
        n => numeric_special(n),
    }
}

/// `numeric_bits` of a numeric as it is stored, from its tag (`storage::row`: a scale and
/// the integer's bytes): no value made. None: not a numeric's tag, one stored by its limbs
/// (over sixteen bytes), or one that doesn't pack.
#[inline(never)]
fn numeric_bits_stored(b: &[u8]) -> Option<u128> {
    use crate::storage::row::tag;
    match *b.first()? {
        tag::NUM_NINF => Some(0),
        tag::NUM_PINF => Some(4 << 80),
        tag::NUM_NAN => Some(5 << 80),
        tag::NUMERIC => {
            let mut pos = 1;
            let scale = u32::try_from(crate::storage::sst::get_varint(b, &mut pos).ok()?).ok()?;
            let len = crate::storage::sst::get_varint(b, &mut pos).ok()? as usize;
            let v = b.get(pos..pos.checked_add(len)?)?;
            if v.is_empty() || v.len() > 16 {
                return None;
            }
            // (Its bytes sign-extended, as `decode_value` makes its integer.)
            let mut w = [if v[v.len() - 1] & 0x80 != 0 { 0xFF } else { 0 }; 16];
            w[..v.len()].copy_from_slice(v);
            numeric_bits(i128::from_le_bytes(w), scale)
        }
        _ => None,
    }
}

/// The bytes a non-NULL value of a fixed-width class packs into (`fixed_bits`): `encode`'s,
/// but an integer's own width, where `encode` gives every integer eight (None: text and
/// numerics, whose bytes vary).
fn fixed_width(v: &Value) -> Option<u32> {
    Some(match v {
        Value::Bool(_) => 1,
        Value::Int2(_) => 2,
        Value::Int4(_) | Value::Date(_) => 4,
        Value::Int8(_) | Value::Oid(_) | Value::Char(_) | Value::Float4(_) | Value::Float8(_) => 8,
        Value::Time(_) | Value::Timestamp(_) | Value::Timestamptz(_) => 8,
        _ => return None,
    })
}

/// A non-NULL value of a fixed-width class as a number of `width` bytes (its own width or
/// more, `fixed_width`) that orders as `encode`'s bytes after the marker do: a float's as
/// there; a signed integer's, date's or time's with its sign bit flipped at that width.
#[inline]
fn fixed_bits(v: &Value, width: u32, desc: bool) -> u64 {
    let mask = if width == 8 { u64::MAX } else { (1u64 << (8 * width)) - 1 };
    let bits = match v {
        Value::Float4(_) | Value::Float8(_) => {
            let f = v.as_f64().unwrap_or(0.0);
            if f.is_nan() {
                u64::MAX
            } else {
                let f = if f == 0.0 { 0.0 } else { f };
                let b = f.to_bits();
                if b >> 63 == 1 { !b } else { b | (1 << 63) }
            }
        }
        Value::Bool(b) => *b as u64,
        Value::Date(d) => (*d as i64 as u64).wrapping_add(1 << (8 * width - 1)) & mask,
        Value::Time(t) | Value::Timestamp(t) | Value::Timestamptz(t) => (*t as u64) ^ (1 << 63),
        v => (v.as_i64().unwrap_or(0) as u64).wrapping_add(1 << (8 * width - 1)) & mask,
    };
    if desc { !bits & mask } else { bits }
}

/// How items' keys pack into one number each that orders as their `encode`d bytes do: per
/// key its width in bytes (its widest value's; 0: NULL in every item) and whether it has
/// its marker byte (some item's value is NULL: with none, the byte is 1 in every item and
/// decides nothing). None: more than 16 bytes in all.
fn packing(keys: &[(u32, bool)]) -> Option<(Vec<(u32, bool)>, u32)> {
    let total: u32 = keys.iter().map(|&(w, nulls)| w + u32::from(nulls)).sum();
    (total <= 16).then(|| (keys.to_vec(), total))
}

/// Item `i`'s keys packed (`packing`): each key's marker, where the key has one, then its
/// value's bytes (zeros for a NULL, which `encode` leaves out: every NULL of a key packs
/// alike, and its marker alone orders it against the others).
#[inline]
fn pack<'a>(i: usize, keys: &[SortKey], fields: &[(u32, bool)], key: &impl Fn(usize, usize) -> &'a Value) -> u128 {
    let mut acc: u128 = 0;
    for (k, (sk, &(w, nulls))) in keys.iter().zip(fields).enumerate() {
        let v = key(i, k);
        if nulls {
            let m = if !v.is_null() { 1 } else if sk.nulls_first { 0 } else { 2 };
            acc = (acc << 8) | m;
        }
        if w > 0 {
            let bits = if v.is_null() { 0 } else { fixed_bits(v, w, sk.desc) };
            acc = (acc << (8 * w)) | bits as u128;
        }
    }
    acc
}

/// Rows' sort keys packed one row at a time (a merge of sorted runs compares the rows at its
/// heap's top, not a batch): the keys are columns of types whose values are of one
/// fixed-width class, every key with its marker byte (a NULL may come), 16 bytes or fewer in
/// all. Two rows' numbers compare as `compare_values` compares their keys in turn.
pub struct Packer {
    /// Per key: its column, its values' class and width, DESC, NULLS FIRST.
    fields: Vec<(usize, Class, u32, bool, bool)>,
    /// A key is a numeric: `key` and `key_stored` have no key for its rows (a numeric is of
    /// no fixed width); `key_numeric` packs them, a function of its own that a caller goes
    /// to where `key` gave None. `key` and `key_stored` are the code they were, and so are
    /// the loops they are inlined in. (The class tested inside `key`'s loop cost a sort by
    /// two int keys 9 to 13 instructions a row, +0.4% to +0.5%; a flag tested before it 5 a
    /// call; `key_numeric` called from the loop's own exit 5 a row still, in the registers
    /// its callers' loops then kept: an exact count each time, release builds side by side.)
    numeric: bool,
}

/// A non-NULL integer with its marker byte, as in `Packer::key`.
#[inline]
fn integer_key(x: i64, w: u32, desc: bool) -> u128 {
    let mask = if w == 8 { u64::MAX } else { (1u64 << (8 * w)) - 1 };
    let bits = (x as u64).wrapping_add(1 << (8 * w - 1)) & mask;
    (1u128 << (8 * w)) | (if desc { !bits & mask } else { bits }) as u128
}

impl Packer {
    /// An integer datum at the start of `data`. Return its key and the
    /// number of bytes to keep, including its tag. Other columns may follow.
    #[inline]
    pub(super) fn stored_integer(&self, data: &[u8]) -> Option<(u128, usize)> {
        use crate::storage::row::tag;
        let [(0, Class::Int, w, desc, nulls_first)] = self.fields[..] else { return None };
        let (x, len) = match *data.first()? {
            tag::NULL => return Some(((if nulls_first { 0u128 } else { 2 }) << (8 * w), 1)),
            tag::INT2 => (i16::from_le_bytes(data.get(1..3)?.try_into().ok()?) as i64, 3),
            tag::INT4 if w >= 4 => (i32::from_le_bytes(data.get(1..5)?.try_into().ok()?) as i64, 5),
            tag::INT8 if w == 8 => (i64::from_le_bytes(data.get(1..9)?.try_into().ok()?), 9),
            _ => return None,
        };
        Some((integer_key(x, w, desc), len))
    }

    pub fn of(keys: &[SortKey]) -> Option<Packer> {
        use crate::types::DataType as T;
        let mut total = 0;
        let mut fields = Vec::with_capacity(keys.len());
        for k in keys {
            if k.using.is_some() {
                return None;
            }
            let crate::sql::expr::Expr::Col(c, ty) = &k.expr else { return None };
            let (class, w) = match ty {
                T::Int2 => (Class::Int, 2),
                T::Int4 => (Class::Int, 4),
                T::Int8 | T::Oid => (Class::Int, 8),
                T::Float4 | T::Float8 => (Class::Float, 8),
                T::Bool => (Class::Bool, 1),
                T::Date => (Class::Date, 4),
                T::Time(_) | T::Timestamp(_) | T::Timestamptz(_) => (Class::Micros, 8),
                // (A numeric's class, exponent and nineteen digits: `numeric_bits`. One
                // of more digits doesn't pack, as a value of another class doesn't.)
                T::Numeric(_) => (Class::Numeric, NUMERIC_KEY_BYTES),
                _ => return None,
            };
            total += w + 1;
            fields.push((*c, class, w, k.desc, k.nulls_first));
        }
        let numeric = fields.iter().any(|f| f.1 == Class::Numeric);
        (total <= 16 && !fields.is_empty()).then_some(Packer { fields, numeric })
    }

    /// A key is a numeric: its rows' keys are `key_numeric`'s, where `key` has none.
    pub(super) fn numeric(&self) -> bool {
        self.numeric
    }

    /// `row`'s keys as one number (None: a key's value isn't of its column's class or is
    /// wider than its type, or the row has no such column: compare the values).
    #[inline]
    pub fn key(&self, row: &[Value]) -> Option<u128> {
        // (One integer key, the commonest: its marker and bits at once, what the loop below
        // makes of them. A merge packs the key of every row it reads from tape: the loop's
        // class and width tests and shifts were 115 instructions a row.)
        if let [(c, Class::Int, w, desc, nulls_first)] = self.fields[..] {
            let x = match row.get(c)? {
                Value::Int4(x) if w >= 4 => Some(*x as i64),
                Value::Int8(x) if w == 8 => Some(*x),
                Value::Int2(x) => Some(*x as i64),
                Value::Null => return Some((if nulls_first { 0u128 } else { 2 }) << (8 * w)),
                _ => None,
            };
            if let Some(x) = x {
                return Some(integer_key(x, w, desc));
            }
        }
        let mut acc: u128 = 0;
        for &(c, cl, w, desc, nulls_first) in &self.fields {
            let v = row.get(c)?;
            if v.is_null() {
                acc = ((acc << 8) | if nulls_first { 0 } else { 2 }) << (8 * w);
            } else {
                if class(v) != Some(cl) || fixed_width(v).is_none_or(|vw| vw > w) {
                    return None;
                }
                acc = (((acc << 8) | 1) << (8 * w)) | fixed_bits(v, w, desc) as u128;
            }
        }
        Some(acc)
    }

    /// `key_numeric` of a row as it is stored, where every key is a numeric (a sort of one
    /// numeric column's datums, `ExtSort::put_stored_datum`): each from its whole stored
    /// value (`storedrow::Col`: from its tag), no value made. None: a key of another class,
    /// or a numeric that doesn't pack.
    #[inline(never)]
    pub(super) fn key_stored_numeric(&self, data: &[u8], cols: &[super::storedrow::Col]) -> Option<u128> {
        use crate::storage::row::tag;
        let mut acc: u128 = 0;
        for &(c, cl, w, desc, nulls_first) in &self.fields {
            let col = cols.get(c)?;
            if col.tag == tag::NULL {
                acc = ((acc << 8) | if nulls_first { 0 } else { 2 }) << (8 * w);
            } else if cl == Class::Numeric {
                let b = data.get(col.at as usize..(col.at + col.len) as usize)?;
                let bits = numeric_bits_stored(b)?;
                let mask = (1u128 << (8 * w)) - 1;
                acc = (((acc << 8) | 1) << (8 * w)) | if desc { !bits & mask } else { bits };
            } else {
                return None;
            }
        }
        Some(acc)
    }

    /// `key` where a key is a numeric (`numeric`; None where none is: the value `key` met
    /// was of another class than its column's).
    #[cold]
    #[inline(never)]
    pub(super) fn key_numeric(&self, row: &[Value]) -> Option<u128> {
        if !self.numeric {
            return None;
        }
        let mut acc: u128 = 0;
        for &(c, cl, w, desc, nulls_first) in &self.fields {
            let v = row.get(c)?;
            if v.is_null() {
                acc = ((acc << 8) | if nulls_first { 0 } else { 2 }) << (8 * w);
            } else if cl == Class::Numeric {
                let bits = numeric_bits_of(v)?;
                let mask = (1u128 << (8 * w)) - 1;
                acc = (((acc << 8) | 1) << (8 * w)) | if desc { !bits & mask } else { bits };
            } else {
                if class(v) != Some(cl) || fixed_width(v).is_none_or(|vw| vw > w) {
                    return None;
                }
                acc = (((acc << 8) | 1) << (8 * w)) | fixed_bits(v, w, desc) as u128;
            }
        }
        Some(acc)
    }
}

impl Packer {
    /// `key` of a row as it is stored, its columns found already (`storedrow::measure`'s
    /// `cols` over `data`): the same number, from each key column's tag and bytes, no value
    /// made. None where `key` gives None (a value of another class than its column's, or
    /// wider), and for a tag the walk doesn't take.
    #[inline]
    pub(super) fn key_stored(&self, data: &[u8], cols: &[super::storedrow::Col]) -> Option<u128> {
        use crate::storage::row::tag;
        let mut acc: u128 = 0;
        for &(c, cl, w, desc, nulls_first) in &self.fields {
            let col = cols.get(c)?;
            if col.tag == tag::NULL {
                acc = ((acc << 8) | if nulls_first { 0 } else { 2 }) << (8 * w);
                continue;
            }
            let b = data.get(col.at as usize..(col.at + col.len) as usize)?;
            let mask = if w == 8 { u64::MAX } else { (1u64 << (8 * w)) - 1 };
            // (A signed number's bits with its sign flipped at the key's width: `fixed_bits`.)
            let signed = |x: i64| (x as u64).wrapping_add(1 << (8 * w - 1)) & mask;
            let bits = match (cl, col.tag) {
                (Class::Int, tag::INT2) => signed(i16::from_le_bytes(b.try_into().ok()?) as i64),
                (Class::Int, tag::INT4) if w >= 4 => signed(i32::from_le_bytes(b.try_into().ok()?) as i64),
                (Class::Int, tag::INT8) if w == 8 => signed(i64::from_le_bytes(b.try_into().ok()?)),
                (Class::Int, tag::OID) if w == 8 => signed(u32::from_le_bytes(b.try_into().ok()?) as i64),
                (Class::Float, tag::FLOAT4 | tag::FLOAT8) if w == 8 => {
                    let f = if col.tag == tag::FLOAT4 {
                        f32::from_le_bytes(b.try_into().ok()?) as f64
                    } else {
                        f64::from_le_bytes(b.try_into().ok()?)
                    };
                    if f.is_nan() {
                        u64::MAX
                    } else {
                        let b = (if f == 0.0 { 0.0 } else { f }).to_bits();
                        if b >> 63 == 1 { !b } else { b | (1 << 63) }
                    }
                }
                (Class::Bool, tag::FALSE) => 0,
                (Class::Bool, tag::TRUE) => 1,
                (Class::Date, tag::DATE) if w >= 4 => signed(i32::from_le_bytes(b.try_into().ok()?) as i64),
                (Class::Micros, tag::TIME | tag::TIMESTAMP | tag::TIMESTAMPTZ) if w == 8 => {
                    (i64::from_le_bytes(b.try_into().ok()?) as u64) ^ (1 << 63)
                }
                _ => return None,
            };
            acc = (((acc << 8) | 1) << (8 * w)) | (if desc { !bits & mask } else { bits }) as u128;
        }
        Some(acc)
    }
}

/// The order of items by their packed keys `k` (`Packer::key`'s numbers), as `order_with`
/// gives it: sorted, items of one key in PostgreSQL's sort's order where they differ
/// (`same`: two items are the same in every way).
pub(super) fn order_keys(k: Vec<u128>, same: impl Fn(usize, usize) -> bool, ctx: &ExecCtx) -> Result<Vec<usize>> {
    // A stored int4 and its NULL marker use at most 40 bits. Put
    // the position in the low bits so the sort moves one word per
    // item and orders equal keys just as sorting (key, position) does.
    const SLOTS: usize = 1 << 24;
    if k.len() > SLOTS || k.iter().any(|&x| x >= 1 << 40) {
        return order_packed(k, same, None, ctx);
    }
    let mut pairs: Vec<u64> = k.iter().enumerate().map(|(i, &x)| ((x as u64) << 24) | i as u64).collect();
    sort_numbers(&mut pairs, ctx)?;
    let pos = |p: u64| (p as usize) & (SLOTS - 1);
    if pairs.windows(2).any(|p| p[0] >> 24 == p[1] >> 24 && !same(pos(p[0]), pos(p[1]))) {
        drop(pairs);
        return order_ties(&k, None, ctx);
    }
    Ok(pairs.into_iter().map(pos).collect())
}

/// `sort_parts`' longest part sorted in one: of items compared as they lie there, and of items whose comparison reads
/// elsewhere (64 K texts take 0.1 s).
const PACKED: usize = 1 << 18;
const READ: usize = 1 << 16;

/// `sort(v)`, one of Rust's unstable sorts by `less`, which nothing can stop on its way: a long list is first split as a
/// quicksort splits it, by the median of a sample, until its parts are no longer than `part`, with a look at the
/// statement's cancel and timeouts before each and in between. It costs about what one sort costs (runs that are merged
/// cost a tenth more). Equal items may lie otherwise than in one sort: `less` tells all apart whose order is seen.
/// (Items that are numbers: `sort_unstable` itself. By a closure of `Ord::cmp` it took a tenth more.)
fn sort_parts<T: Copy>(v: &mut [T], part: usize, less: &impl Fn(&T, &T) -> bool, sort: &impl Fn(&mut [T]), ctx: &ExecCtx) -> Result<()> {
    if v.len() > part {
        ctx.check_now()?;
        // (Rust's sort knows a list that is in order already, or the other way round.)
        if v.is_sorted_by(|a, b| !less(b, a)) {
            return Ok(());
        }
        if v.is_sorted_by(|a, b| less(b, a)) {
            v.reverse();
            return Ok(());
        }
    }
    split_and_sort(v, part, less, sort, ctx)
}

fn split_and_sort<T: Copy>(mut v: &mut [T], part: usize, less: &impl Fn(&T, &T) -> bool, sort: &impl Fn(&mut [T]), ctx: &ExecCtx) -> Result<()> {
    const LOOK: usize = 1 << 16;
    const SAMPLE: usize = 101;
    while v.len() > part {
        let step = v.len() / SAMPLE;
        let mut some: [T; SAMPLE] = std::array::from_fn(|i| v[i * step + step / 2]);
        sort(&mut some);
        let pivot = some[SAMPLE / 2];
        let (mut below, mut i) = (0, 0);
        while i < v.len() {
            ctx.check_now()?;
            let end = v.len().min(i + LOOK);
            while i < end {
                let x = v[i];
                v[i] = v[below];
                v[below] = x;
                below += less(&x, &pivot) as usize;
                i += 1;
            }
        }
        // (Most of it is one value, which Rust's sort is quick with, or the sample misled: that sort does without looks.)
        if below.min(v.len() - below) < v.len() / 16 {
            break;
        }
        let (a, b) = v.split_at_mut(below);
        split_and_sort(a, part, less, sort, ctx)?;
        v = b;
    }
    ctx.check_now()?;
    sort(v);
    Ok(())
}

/// `sort_parts` of numbers.
fn sort_numbers<T: Copy + Ord>(v: &mut [T], ctx: &ExecCtx) -> Result<()> {
    sort_parts(v, PACKED, &|a, b| a < b, &|v| v.sort_unstable(), ctx)
}

/// `sort_parts` by a comparison that reads elsewhere.
fn sort_reading<T: Copy>(v: &mut [T], by: &impl Fn(&T, &T) -> Ordering, ctx: &ExecCtx) -> Result<()> {
    sort_parts(v, READ, &|a, b| by(a, b).is_lt(), &|v| v.sort_unstable_by(by), ctx)
}

/// `order_with`'s sort and tie check over items' packed keys `k` (numbers ordering as the
/// items' encoded bytes: `pack`), the item's index beside each: Rust's sort of the pairs,
/// no bytes reached through an index for a comparison. As the bytes' path below.
fn order_packed<K: Ord + Copy>(k: Vec<K>, same: impl Fn(usize, usize) -> bool, bound: Option<usize>, ctx: &ExecCtx) -> Result<Vec<usize>> {
    let n = k.len();
    let mut pairs: Vec<(K, u32)> = k.iter().copied().zip(0..n as u32).collect();
    let want = match bound {
        Some(b) if b < n => {
            if b == 0 {
                return Ok(Vec::new());
            }
            pairs.select_nth_unstable(b);
            // (A tie across the cut: which of the tied rows are kept can be seen.)
            let cut = pairs[b].0;
            pairs.truncate(b);
            sort_numbers(&mut pairs, ctx)?;
            if pairs[b - 1].0 == cut { None } else { Some(b) }
        }
        _ => {
            sort_numbers(&mut pairs, ctx)?;
            Some(n)
        }
    };
    if let Some(want) = want
        && !pairs[..want].windows(2).any(|w| w[0].0 == w[1].0 && !same(w[0].1 as usize, w[1].1 as usize))
    {
        return Ok(pairs.into_iter().map(|p| p.1 as usize).collect());
    }
    drop(pairs);
    order_ties(&k, bound, ctx)
}

/// Rows with equal keys that differ. Run PostgreSQL's sort from the
/// original row order, comparing packed keys as the values compare.
fn order_ties<K: Ord>(k: &[K], bound: Option<usize>, ctx: &ExecCtx) -> Result<Vec<usize>> {
    let n = k.len();
    let mut f = |a: &u32, b: &u32| Ok(k[*a as usize].cmp(&k[*b as usize]));
    let mut cmp = super::pgsort::Cmp::new(&mut f).stops(ctx);
    let sorted = super::pgsort::tuplesort((0..n as u32).collect(), bound, &mut cmp);
    cmp.err.map_or(Ok(()), Err)?;
    Ok(sorted.into_iter().map(|i| i as usize).collect())
}

/// Two values the same in every way (not just comparing equal: 1.0 and 1.00 differ).
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int2(x), Value::Int2(y)) => x == y,
        (Value::Int4(x), Value::Int4(y)) => x == y,
        (Value::Int8(x), Value::Int8(y)) => x == y,
        (Value::Oid(x), Value::Oid(y)) => x == y,
        (Value::Char(x), Value::Char(y)) => x == y,
        (Value::Float4(x), Value::Float4(y)) => x.to_bits() == y.to_bits(),
        (Value::Float8(x), Value::Float8(y)) => x.to_bits() == y.to_bits(),
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::Time(x), Value::Time(y)) => x == y,
        (Value::Timestamp(x), Value::Timestamp(y)) => x == y,
        (Value::Timestamptz(x), Value::Timestamptz(y)) => x == y,
        (Value::Numeric(x), Value::Numeric(y)) => format!("{x:?}") == format!("{y:?}"),
        _ => false,
    }
}

fn same_row(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_value(x, y))
}

/// The order (a permutation of `0..n`) Postgres's sort of `n` items gives, when it can be
/// told without it: `key(i, k)` is item i's value of sort key k, `row(i)` the whole item.
/// With `bound`, only the first `bound` places are wanted (they come first). None: sort
/// as Postgres does.
pub fn order<'a>(
    n: usize,
    keys: &[SortKey],
    key: impl Fn(usize, usize) -> &'a Value,
    row: impl Fn(usize) -> &'a [Value],
    bound: Option<usize>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<usize>>> {
    order_with(n, keys, key, |a, b| same_row(row(a), row(b)), bound, ctx)
}

/// The bytes of a single text column are the entire row, so ties
/// cannot be seen. Sort by an eight-byte prefix and compare the full
/// text only on a collision. Keep NULLs separate from empty strings.
#[inline(never)]
pub(super) fn text_datums<'a>(
    n: usize,
    desc: bool,
    nulls_first: bool,
    text: impl Fn(usize) -> Option<&'a [u8]>,
    ctx: &ExecCtx,
) -> Result<Vec<usize>> {
    let mut keys = Vec::with_capacity(n);
    let mut nulls = Vec::new();
    for i in 0..n {
        ctx.check()?;
        let Some(s) = text(i) else {
            nulls.push(i);
            continue;
        };
        let prefix = match s.first_chunk::<8>() {
            Some(p) => *p,
            None => {
                let mut p = [0; 8];
                p[..s.len()].copy_from_slice(s);
                p
            }
        };
        keys.push((u64::from_be_bytes(prefix), i));
    }
    sort_reading(&mut keys, &|a: &(u64, usize), b: &(u64, usize)| a.0.cmp(&b.0).then_with(|| text(a.1).cmp(&text(b.1))), ctx)?;
    if desc {
        keys.reverse();
    }
    let mut order = Vec::with_capacity(n);
    if nulls_first {
        order.append(&mut nulls);
    }
    order.extend(keys.into_iter().map(|(_, i)| i));
    order.append(&mut nulls);
    Ok(order)
}

/// `order`, with `same(i, j)` telling whether items i and j are the same in every way (so
/// their order can't be seen); it may say no for items that are.
pub fn order_with<'a>(
    n: usize,
    keys: &[SortKey],
    key: impl Fn(usize, usize) -> &'a Value,
    same: impl Fn(usize, usize) -> bool,
    bound: Option<usize>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<usize>>> {
    // (A bpchar key's values encoded without trailing spaces: a copy of its own, the usual one
    // as it was.)
    if keys.iter().any(|k| k.expr.is_bpchar()) {
        return order_bpchar(n, keys, key, same, bound, ctx);
    }
    order_as::<false>(n, keys, key, same, bound, ctx)
}

/// `order_with` where a key is of type bpchar (a char(n)'s sort is no rare one: not cold).
#[inline(never)]
fn order_bpchar<'a>(
    n: usize,
    keys: &[SortKey],
    key: impl Fn(usize, usize) -> &'a Value,
    same: impl Fn(usize, usize) -> bool,
    bound: Option<usize>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<usize>>> {
    order_as::<true>(n, keys, key, same, bound, ctx)
}

/// `order_with`; `BPCHAR`: some key is of type bpchar (`encode_bpchar` for its values).
#[inline(always)]
fn order_as<'a, const BPCHAR: bool>(
    n: usize,
    keys: &[SortKey],
    key: impl Fn(usize, usize) -> &'a Value,
    same: impl Fn(usize, usize) -> bool,
    bound: Option<usize>,
    ctx: &ExecCtx,
) -> Result<Option<Vec<usize>>> {
    if n < 2 || n > u32::MAX as usize || keys.is_empty() || keys.iter().any(|k| k.using.is_some()) {
        return Ok(None);
    }
    // Every key's non-NULL values of one class that encodes; where the class is of fixed
    // widths, its values' widest (`fixed`: None once a key's isn't), and whether it has NULLs.
    let mut fixed: Option<Vec<(u32, bool)>> = Some(Vec::with_capacity(keys.len()));
    for k in 0..keys.len() {
        let mut c: Option<Class> = None;
        let mut nulls = false;
        for i in 0..n {
            let v = key(i, k);
            if v.is_null() {
                nulls = true;
                continue;
            }
            let Some(vc) = class(v) else { return Ok(None) };
            if c.is_some_and(|c| c != vc) {
                return Ok(None);
            }
            c = Some(vc);
        }
        let width = match c {
            // (NULL in every item: its marker alone.)
            None => Some(0),
            Some(Class::Bool) => Some(1),
            Some(Class::Date) => Some(4),
            Some(Class::Float | Class::Micros) => Some(8),
            // (Integers of two, four or eight bytes: the widest among them.)
            Some(Class::Int) if fixed.is_some() => {
                (0..n).map(|i| key(i, k)).filter(|v| !v.is_null()).try_fold(0, |w: u32, v| Some(w.max(fixed_width(v)?)))
            }
            Some(Class::Int | Class::Text | Class::Numeric) => None,
        };
        fixed = fixed.and_then(|mut f| {
            f.push((width?, nulls));
            Some(f)
        });
    }
    // Keys of fixed widths, 16 bytes or fewer in all (integers, floats, dates and times,
    // booleans): each item's as one number, sorted beside its index. (A run of a spilling
    // sort by an integer spent three quarters of its time comparing nine-byte slices
    // through their indexes.)
    if let Some((fields, total)) = fixed.as_deref().and_then(packing) {
        let packed = |i: usize| pack(i, keys, &fields, &key);
        return Ok(Some(match total <= 8 {
            true => order_packed((0..n).map(|i| packed(i) as u64).collect(), same, bound, ctx)?,
            false => order_packed((0..n).map(packed).collect::<Vec<u128>>(), same, bound, ctx)?,
        }));
    }
    let mut buf: Vec<u8> = Vec::with_capacity(n * 10 * keys.len());
    let mut ends: Vec<usize> = Vec::with_capacity(n);
    for i in 0..n {
        ctx.check()?;
        for (k, sk) in keys.iter().enumerate() {
            if BPCHAR && sk.expr.is_bpchar() {
                encode_bpchar(key(i, k), sk.desc, sk.nulls_first, &mut buf);
            } else {
                encode(key(i, k), sk.desc, sk.nulls_first, &mut buf);
            }
        }
        ends.push(buf.len());
    }
    let bytes = |i: u32| {
        let i = i as usize;
        let s = if i == 0 { 0 } else { ends[i - 1] };
        &buf[s..ends[i]]
    };
    let mut idx: Vec<u32> = (0..n as u32).collect();
    let by = |a: &u32, b: &u32| bytes(*a).cmp(bytes(*b));
    let want = match bound {
        Some(b) if b < n => {
            if b == 0 {
                return Ok(Some(Vec::new()));
            }
            idx.select_nth_unstable_by(b, by);
            // (A tie across the cut: which of the tied rows are kept can be seen.)
            let cut = idx[b];
            idx.truncate(b);
            sort_reading(&mut idx, &by, ctx)?;
            if bytes(idx[b - 1]) == bytes(cut) { None } else { Some(b) }
        }
        _ => {
            sort_reading(&mut idx, &by, ctx)?;
            Some(n)
        }
    };
    let ties = |idx: &[u32], want: usize| {
        idx[..want].windows(2).any(|w| {
            bytes(w[0]).cmp(bytes(w[1])) == Ordering::Equal && !same(w[0] as usize, w[1] as usize)
        })
    };
    if let Some(want) = want
        && !ties(&idx, want)
    {
        return Ok(Some(idx.into_iter().map(|i| i as usize).collect()));
    }
    // Rows with equal keys that differ: Postgres's sort, from the rows' order, comparing
    // their bytes.
    let mut f = |a: &u32, b: &u32| Ok(bytes(*a).cmp(bytes(*b)));
    let mut cmp = super::pgsort::Cmp::new(&mut f).stops(ctx);
    let sorted = super::pgsort::tuplesort((0..n as u32).collect(), bound, &mut cmp);
    cmp.err.map_or(Ok(()), Err)?;
    Ok(Some(sorted.into_iter().map(|i| i as usize).collect()))
}

/// `rows` put in `order` (a permutation, or its first places).
pub fn permute(rows: Vec<Row>, order: &[usize], ctx: &ExecCtx) -> Result<Vec<Row>> {
    let mut slots: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
    let mut placed = Vec::with_capacity(order.len());
    for &i in order {
        ctx.check()?;
        placed.extend(slots[i].take());
    }
    Ok(placed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::storedrow::tests::with_ctx;

    /// `compare_values` without a USING operator.
    fn compare(a: &Value, b: &Value, desc: bool, nulls_first: bool) -> Ordering {
        match (a.is_null(), b.is_null()) {
            (true, true) => Ordering::Equal,
            (true, false) => {
                if nulls_first { Ordering::Less } else { Ordering::Greater }
            }
            (false, true) => {
                if nulls_first { Ordering::Greater } else { Ordering::Less }
            }
            _ => {
                let o = a.cmp_total(b);
                if desc { o.reverse() } else { o }
            }
        }
    }

    #[test]
    fn text_prefixes_break_ties_with_the_full_value() {
        with_ctx(|ctx| {
            let rows: Vec<Row> = ["12345678b", "é", "12345678", "12345678a", "", "12345678b", "1234567", "1234567é"]
                .into_iter().map(|s| vec![Value::text(s)]).chain([vec![Value::Null]]).collect();
            for desc in [false, true] {
                for nulls_first in [false, true] {
                    let order = text_datums(rows.len(), desc, nulls_first, |i| match &rows[i][0] {
                        Value::Text(s) => Some(s.as_bytes()),
                        _ => None,
                    }, ctx).unwrap();
                    let mut expected = rows.clone();
                    expected.sort_by(|x, y| compare(&x[0], &y[0], desc, nulls_first));
                    assert_eq!(permute(rows.clone(), &order, ctx).unwrap(), expected);
                }
            }
        });
    }

    /// A numeric's packed key (`numeric_bits`, through `Packer::key_numeric` where
    /// `Packer::key` has none) orders as numeric_cmp orders the values, equal for equal
    /// values of different scales; one of more than nineteen significant digits has none.
    #[test]
    fn numeric_keys_pack_as_their_values_compare() {
        use crate::sql::expr::Expr;
        use crate::types::DataType as T;
        let num = |s: &str| Value::numeric(s.parse::<crate::types::numeric::Numeric>().unwrap());
        let vals: Vec<Value> = [
            "-Infinity", "-1e30", "-9999999999999999999", "-12.5", "-12.50", "-12.4", "-1.2", "-1.23", "-0.001", "-1e-40", "0", "0.000",
            "1e-40", "1e-20", "0.001", "0.0010", "0.5", "1", "1.0", "1.00", "1.2", "1.23", "1.230", "9.99", "10", "10.0", "12", "120",
            "123456789.123456789", "9999999999999999999", "10000000000000000000", "1e30", "170141183460469231731687303715884105727", "Infinity",
            "NaN",
        ]
        .iter()
        .map(|s| num(s))
        .collect();
        let ty = T::Numeric(-1);
        for desc in [false, true] {
            for nf in [false, true] {
                let p = Packer::of(&[SortKey { expr: Expr::Col(0, ty.clone()), desc, nulls_first: nf, using: None }]).unwrap();
                assert!(p.numeric());
                // (As a merge packs a row: `key`, which has none for a numeric, then `key_numeric`.)
                let key = |v: &Value| {
                    let row = std::slice::from_ref(v);
                    assert_eq!(p.key(row).is_some(), v.is_null(), "{v:?}: the fixed-width walk takes a NULL alone");
                    p.key(row).or_else(|| p.key_numeric(row))
                };
                let mut all = vals.clone();
                all.push(Value::Null);
                for a in &all {
                    // (From its stored bytes, `key_stored_numeric`: the same number.)
                    let data = crate::storage::row::encode_row(std::slice::from_ref(a));
                    let col = super::super::storedrow::Col { tag: data[1], at: 1, len: data.len() as u32 - 1 };
                    assert_eq!(p.key_stored_numeric(&data, &[col]), key(a), "{a:?} stored, desc={desc} nf={nf}");
                    for b in &all {
                        let (Some(x), Some(y)) = (key(a), key(b)) else { continue };
                        assert_eq!(x.cmp(&y), compare(a, b, desc, nf), "{a:?} {b:?} desc={desc} nf={nf}");
                    }
                }
                // (Only the one of thirty-nine digits has no key.)
                let unpacked: Vec<String> = all.iter().filter(|v| key(v).is_none()).map(|v| format!("{v:?}")).collect();
                assert_eq!(unpacked.len(), 1, "{unpacked:?}");
            }
        }
        // (More than nineteen significant digits, a twentieth that isn't zero: no key. And a
        // numeric key with an int2 packs, with an int4 it is too wide.)
        assert_eq!(numeric_bits(12345678901234567891, 0), None);
        assert!(numeric_bits(12345678901234567890, 3).is_some());
        let k = |c: usize, t: T| SortKey { expr: Expr::Col(c, t), desc: false, nulls_first: false, using: None };
        assert!(Packer::of(&[k(0, ty.clone()), k(1, T::Int2)]).is_some());
        assert!(Packer::of(&[k(0, ty.clone()), k(1, T::Int4)]).is_none());
    }

    #[test]
    fn encodings_order_as_compare_values() {
        let sets: Vec<Vec<Value>> = vec![
            [i64::MIN, -5, -1, 0, 1, 7, i64::MAX].iter().map(|&i| Value::Int8(i)).collect(),
            [i32::MIN, -3, 0, 2, i32::MAX].iter().map(|&i| Value::Int4(i)).collect(),
            [f64::NEG_INFINITY, -2.5, -0.0, 0.0, 1e-300, 3.0, f64::INFINITY, f64::NAN]
                .iter()
                .map(|&f| Value::Float8(f))
                .collect(),
            [i32::MIN, -1, 0, 1, i32::MAX].iter().map(|&d| Value::Date(d)).collect(),
            [i64::MIN, -1, 0, 1, i64::MAX].iter().map(|&t| Value::Timestamp(t)).collect(),
            ["", "a", "ab", "abc", "b", "\u{e9}", "\u{ff}x"].iter().map(|s| Value::text(*s)).collect(),
            [
                "-Infinity", "-1e30", "-12.5", "-12.50", "-12.4", "-1.2", "-1.23", "-0.001", "0", "0.000", "1e-20",
                "0.001", "0.0010", "1.2", "1.23", "1.230", "9.99", "10", "10.0", "12", "120", "1e30", "Infinity", "NaN",
            ]
            .iter()
            .map(|s| Value::Numeric(std::sync::Arc::new(s.parse::<crate::types::numeric::Numeric>().unwrap())))
            .collect(),
            vec![Value::Bool(false), Value::Bool(true)],
        ];
        for mut set in sets {
            set.push(Value::Null);
            for desc in [false, true] {
                for nf in [false, true] {
                    for a in &set {
                        for b in &set {
                            let (mut x, mut y) = (Vec::new(), Vec::new());
                            encode(a, desc, nf, &mut x);
                            encode(b, desc, nf, &mut y);
                            assert_eq!(x.cmp(&y), compare(a, b, desc, nf), "{a:?} {b:?} desc={desc} nf={nf}");
                        }
                    }
                }
            }
        }
    }

    /// Fixed-width keys packed into a number order as their bytes do: every pair of rows of
    /// two keys, with and without NULLs among them (the marker byte kept or dropped), each
    /// direction and NULL place.
    #[test]
    fn packed_keys_order_as_their_bytes() {
        let ints: Vec<Value> = [i64::MIN, -5, 0, 1, i64::MAX].iter().map(|&i| Value::Int8(i)).collect();
        let floats: Vec<Value> = [f64::NEG_INFINITY, -2.5, -0.0, 0.0, 3.0, f64::NAN].iter().map(|&f| Value::Float8(f)).collect();
        let dates: Vec<Value> = [i32::MIN, -1, 0, 7, i32::MAX].iter().map(|&d| Value::Date(d)).collect();
        let bools = vec![Value::Bool(false), Value::Bool(true)];
        let ints4: Vec<Value> = [i32::MIN, -5, 0, 1, i32::MAX].iter().map(|&i| Value::Int4(i)).collect();
        let ints2: Vec<Value> = [i16::MIN, -5, 0, 1, i16::MAX].iter().map(|&i| Value::Int2(i)).collect();
        // (Integers of two widths in one key: packed at the wider.)
        let mixed: Vec<Value> = ints2.iter().chain(&ints4).cloned().collect();
        let sk = |desc, nulls_first| SortKey { expr: crate::sql::expr::Expr::Col(0, crate::types::DataType::Int8), desc, nulls_first, using: None };
        let mut packed = 0;
        for (xs, ys) in [(&ints, &floats), (&dates, &ints), (&bools, &dates), (&floats, &bools), (&ints4, &floats), (&mixed, &ints2), (&ints2, &ints)] {
            for with_nulls in [false, true] {
                let (mut xs, mut ys) = (xs.clone(), ys.clone());
                if with_nulls {
                    xs.push(Value::Null);
                    ys.push(Value::Null);
                }
                let rows: Vec<[Value; 2]> = xs.iter().flat_map(|x| ys.iter().map(move |y| [x.clone(), y.clone()])).collect();
                for (d0, n0, d1, n1) in [(false, false, false, false), (true, false, false, true), (false, true, true, false), (true, true, true, true)] {
                    let keys = [sk(d0, n0), sk(d1, n1)];
                    let widths: Vec<(u32, bool)> =
                        (0..2).map(|k| (rows.iter().filter_map(|r| fixed_width(&r[k])).max().unwrap(), with_nulls)).collect();
                    // (Two eight-byte keys with their markers: 18 bytes, not packed.)
                    let Some((fields, total)) = packing(&widths) else {
                        assert!(widths.iter().map(|&(w, n)| w + u32::from(n)).sum::<u32>() > 16);
                        continue;
                    };
                    assert!(total <= 16);
                    packed += 1;
                    let key = |i: usize, k: usize| &rows[i][k];
                    for a in 0..rows.len() {
                        for b in 0..rows.len() {
                            let (mut x, mut y) = (Vec::new(), Vec::new());
                            for k in 0..2 {
                                encode(&rows[a][k], keys[k].desc, keys[k].nulls_first, &mut x);
                                encode(&rows[b][k], keys[k].desc, keys[k].nulls_first, &mut y);
                            }
                            // (Rows of one key's NULL and another's value differ in length: the
                            // bytes' order is still the keys' order, the marker deciding first.)
                            let want = compare(&rows[a][0], &rows[b][0], d0, n0).then(compare(&rows[a][1], &rows[b][1], d1, n1));
                            assert_eq!(x.cmp(&y), want, "{:?} {:?}", rows[a], rows[b]);
                            assert_eq!(pack(a, &keys, &fields, &key).cmp(&pack(b, &keys, &fields, &key)), want, "{:?} {:?} nulls={with_nulls}", rows[a], rows[b]);
                        }
                    }
                }
            }
        }
        assert_eq!(packed, 52, "every pair but the two eight-byte keys with NULLs");
    }

    /// A row's keys packed alone (`Packer`, a merge's) order as `compare_values` orders them.
    #[test]
    fn a_rows_packed_keys_order_as_its_values() {
        use crate::types::DataType as T;
        let col = |c, ty, desc, nulls_first| SortKey { expr: crate::sql::expr::Expr::Col(c, ty), desc, nulls_first, using: None };
        let ints: Vec<Value> = [i32::MIN, -5, 0, 1, i32::MAX].iter().map(|&i| Value::Int4(i)).chain([Value::Null]).collect();
        let floats: Vec<Value> = [f64::NEG_INFINITY, -2.5, -0.0, 0.0, 3.0, f64::NAN].iter().map(|&f| Value::Float8(f)).chain([Value::Null]).collect();
        let rows: Vec<Vec<Value>> = ints.iter().flat_map(|x| floats.iter().map(move |y| vec![x.clone(), y.clone()])).collect();
        for (d0, n0, d1, n1) in [(false, false, false, false), (true, false, false, true), (false, true, true, false), (true, true, true, true)] {
            let p = Packer::of(&[col(0, T::Int4, d0, n0), col(1, T::Float8, d1, n1)]).expect("two fixed-width keys");
            for a in &rows {
                for b in &rows {
                    let want = compare(&a[0], &b[0], d0, n0).then(compare(&a[1], &b[1], d1, n1));
                    assert_eq!(p.key(a).unwrap().cmp(&p.key(b).unwrap()), want, "{a:?} {b:?}");
                }
            }
        }
        // (A text key, a value of another class than its column's, three eight-byte keys: not packed.)
        assert!(Packer::of(&[col(0, T::Text, false, false)]).is_none());
        assert!(Packer::of(&[col(0, T::Int8, false, false), col(1, T::Int8, false, false)]).is_none());
        let p = Packer::of(&[col(0, T::Int4, false, false)]).unwrap();
        assert!(p.key(&[Value::text("x")]).is_none());
        assert!(p.key(&[Value::Int8(1)]).is_none() && p.key(&[Value::Int2(1)]).is_some());
    }

    /// One integer key (`Packer::key`'s own path) orders as `compare_values` orders it, at
    /// each width and with NULLs; a narrower value in a wider column packs as that value.
    #[test]
    fn one_integer_key_packs_in_order() {
        use crate::types::DataType as T;
        let col = |ty, desc, nulls_first| SortKey { expr: crate::sql::expr::Expr::Col(0, ty), desc, nulls_first, using: None };
        let sets: [(T, Vec<Value>); 3] = [
            (T::Int2, [i16::MIN, -1, 0, 1, i16::MAX].iter().map(|&i| Value::Int2(i)).collect()),
            (T::Int4, [i32::MIN, -70_000, -1, 0, 1, 70_000, i32::MAX].iter().map(|&i| Value::Int4(i)).collect()),
            (T::Int8, [i64::MIN, -(1 << 40), -1, 0, 1, 1 << 40, i64::MAX].iter().map(|&i| Value::Int8(i)).collect()),
        ];
        for (ty, vals) in sets {
            let vals: Vec<Value> = vals.into_iter().chain([Value::Null]).collect();
            for (desc, nulls_first) in [(false, false), (true, false), (false, true), (true, true)] {
                let p = Packer::of(&[col(ty.clone(), desc, nulls_first)]).unwrap();
                for a in &vals {
                    for b in &vals {
                        let (ka, kb) = (p.key(std::slice::from_ref(a)).unwrap(), p.key(std::slice::from_ref(b)).unwrap());
                        assert_eq!(ka.cmp(&kb), compare(a, b, desc, nulls_first), "{a:?} {b:?} {desc} {nulls_first}");
                    }
                }
            }
        }
        let p = Packer::of(&[col(T::Int8, true, false)]).unwrap();
        assert_eq!(p.key(&[Value::Int4(-5)]), p.key(&[Value::Int8(-5)]));
        assert_eq!(p.key(&[Value::Int2(9)]), p.key(&[Value::Int8(9)]));
        // (Not an integer value of the column's width or less: left to the values' comparison.)
        assert!(Packer::of(&[col(T::Int2, false, false)]).unwrap().key(&[Value::Int4(1)]).is_none());
        assert!(p.key(&[Value::Float8(1.0)]).is_none());
    }

    #[test]
    fn stored_positions_preserve_wide_keys_and_visible_ties() {
        with_ctx(|ctx| {
            for high in [(1u128 << 40) - 1, 1 << 40, u128::MAX] {
                let keys: Vec<u128> = (0..4096).map(|i| if i % 11 == 0 { high } else { i % 17 }).collect();
                for identical in [true, false] {
                    let got = order_keys(keys.clone(), |_, _| identical, ctx).unwrap();
                    assert_eq!(got, order_packed(keys.clone(), |_, _| identical, None, ctx).unwrap());
                }
            }
        });
    }

    #[test]
    fn ties_between_different_rows_are_left_to_postgres_order() {
        with_ctx(|ctx| {
            let key = |desc| SortKey {
                expr: crate::sql::expr::Expr::Col(0, crate::types::DataType::Int4),
                desc,
                nulls_first: false,
                using: None,
            };
            let rows: Vec<Row> = vec![
                vec![Value::Int4(2), Value::text("x")],
                vec![Value::Int4(1), Value::text("y")],
                vec![Value::Int4(2), Value::text("x")],
            ];
            // Equal keys, the same rows: sorted here.
            let o = order(3, &[key(false)], |i, _| &rows[i][0], |i| &rows[i], None, ctx).unwrap().unwrap();
            assert_eq!(o[0], 1);
            // Equal keys, different rows: Postgres's order (its sort over the bytes, which is
            // its sort over the values).
            let mut rows2 = rows.clone();
            rows2[2][1] = Value::text("z");
            let pg = |keys: &[SortKey], rows: &[Row], bound: Option<usize>| -> Vec<usize> {
                let mut f = |a: &usize, b: &usize| {
                    let k = &keys[0];
                    let o = rows[*a][0].cmp_total(&rows[*b][0]);
                    Ok(if k.desc { o.reverse() } else { o })
                };
                let mut c = super::super::pgsort::Cmp::new(&mut f);
                super::super::pgsort::tuplesort((0..rows.len()).collect(), bound, &mut c)
            };
            for (desc, bound) in [(false, None), (true, Some(1)), (true, Some(2)), (false, Some(2))] {
                let k = [key(desc)];
                assert_eq!(
                    order(3, &k, |i, _| &rows2[i][0], |i| &rows2[i], bound, ctx).unwrap().unwrap(),
                    pg(&k, &rows2, bound),
                    "desc={desc} bound={bound:?}"
                );
            }
            let o = order(3, &[key(false)], |i, _| &rows2[i][0], |i| &rows2[i], Some(1), ctx).unwrap().unwrap();
            assert_eq!(o, vec![1]);
        });
    }

    /// A sort of texts ends soon after the cancel that comes while it compares.
    #[test]
    fn a_sort_of_texts_ends_when_told() {
        with_ctx(|ctx| {
            let n = 200_000usize;
            let texts: Vec<String> = (0..n).map(|i| format!("the same {:08}", (i as u32).wrapping_mul(2_654_435_761) >> 5)).collect();
            let read = std::cell::Cell::new(0usize);
            let order = |cancel_at: usize| {
                read.set(0);
                text_datums(n, false, false, |i| {
                    read.set(read.get() + 1);
                    if read.get() == cancel_at {
                        ctx.txn.borrow().cancel.ask();
                    }
                    Some(texts[i].as_bytes())
                }, ctx)
            };
            let sorted = order(0).unwrap();
            let all = read.get();
            assert!(sorted.windows(2).all(|w| texts[w[0]] < texts[w[1]]));
            let at = n + (all - n) / 4;
            assert!(order(at).is_err());
            // (Two texts a comparison, some 20 of them an item of the part it was at.)
            assert!(read.get() <= at + READ * 40, "{} read of {all}, told at {at}", read.get());
        });
    }

    /// A sort long enough to be cut in parts gives the order of one sort, and ends when the statement is told to.
    #[test]
    fn a_sort_in_parts_is_the_sort_and_ends_when_told() {
        with_ctx(|ctx| {
            let n = 2_700_000u32; // (Ten times the longest part.)
            let mix = |i: u32| (i.wrapping_mul(2_654_435_761) >> 7) as u128;
            for keys in [
                (0..n).map(mix).collect::<Vec<_>>(),
                (0..n).map(|i| mix(i % 5)).collect(),
                (0..n).map(|i| (n - i) as u128).collect(),
                (0..n).map(|i| i as u128).collect(),
                (0..n).map(|i| if i % 50 == 0 { mix(i) } else { 7 }).collect(),
                (0..n).map(|i| if i < n / 2 { i as u128 } else { mix(i) }).collect(),
            ] {
                let mut want: Vec<usize> = (0..n as usize).collect();
                want.sort_by_key(|&i| keys[i]);
                assert!(order_keys(keys, |_, _| true, ctx).unwrap() == want);
            }
            let keys: Vec<u128> = (0..n).map(mix).collect();
            let rows: Vec<u32> = (0..n).collect();
            ctx.txn.borrow().cancel.ask();
            assert!(order_keys(keys.clone(), |_, _| true, ctx).is_err());
            let mut asked = 0u64;
            let mut f = |a: &u32, b: &u32| {
                asked += 1;
                Ok(keys[*a as usize].cmp(&keys[*b as usize]))
            };
            let mut cmp = crate::exec::pgsort::Cmp::new(&mut f).stops(ctx);
            crate::exec::pgsort::tuplesort(rows, None, &mut cmp);
            assert!(cmp.err.is_some());
            assert!(asked < 10_000, "{asked} comparisons after the cancel");
        });
    }
}
