//! Rows and keys as bytes.
//!
//! A row is compact and read by column; a key's byte order is the values' order. Both are read back
//! with the types they were written with. Nothing here depends on the session: a TIMESTAMP is UTC.

use crate::collation::Collation;
use crate::decimal::Decimal;
use crate::error::{Error, Result};
use crate::json::{Json, pack_datetime, put_len, take, take_len, unpack_datetime};
use crate::temporal::{DateTime, MICROS, Time};
use crate::types::{Kind, Type};
use crate::held_text::Text;
use crate::value::Value;
use crate::work::Work;
use bytes::Bytes;
use std::sync::Arc;

fn corrupt() -> Error {
    Error::new(1712, "A stored row or key can't be read with its table's types")
}

fn put_varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take_varint(b: &mut &[u8]) -> Option<u64> {
    let mut n = 0u64;
    for shift in (0..70).step_by(7) {
        let x = take(b, 1)?[0];
        n |= ((x & 127) as u64).checked_shl(shift).unwrap_or(0);
        if x < 128 {
            return Some(n);
        }
    }
    None
}

fn zigzag(n: i64) -> u64 {
    (n << 1 ^ n >> 63) as u64
}

fn unzigzag(n: u64) -> i64 {
    (n >> 1) as i64 ^ -((n & 1) as i64)
}

/// Whole seconds are kept as such where the type has no fraction.
fn unit(t: &Type) -> i64 {
    if t.scale == 0 { MICROS } else { 1 }
}

/// Appends a row: how many columns, which are NULL, then the others' values. A row may be read
/// with more types than it was written with ([`decode`] says which columns it hasn't got), so a
/// column can be added without rewriting rows.
pub fn encode(values: &[Value], types: &[Type], out: &mut Vec<u8>) {
    debug_assert_eq!(values.len(), types.len());
    put_len(values.len(), out);
    let nulls = out.len();
    out.resize(nulls + values.len().div_ceil(8), 0);
    for (i, (v, t)) in values.iter().zip(types).enumerate() {
        match v {
            Value::Null => out[nulls + i / 8] |= 1 << (i % 8),
            v => encode_value(v, t, out),
        }
    }
}

/// The same in pieces that follow each other: a text of `large` bytes or more is one as it is, and not copied; and a JSON
/// document that takes so much is one too.
pub fn encode_pieces(values: &[Value], types: &[Type], large: usize) -> Vec<Bytes> {
    debug_assert_eq!(values.len(), types.len());
    let (mut all, mut out) = (Vec::new(), Vec::new());
    put_len(values.len(), &mut out);
    let nulls = out.len();
    out.resize(nulls + values.len().div_ceil(8), 0);
    values.iter().enumerate().filter(|(_, v)| v.is_null()).for_each(|(i, _)| out[nulls + i / 8] |= 1 << (i % 8));
    for (v, t) in values.iter().zip(types) {
        let apart = match v {
            Value::Bytes(b) if b.len() >= large => Bytes::clone(b),
            Value::Json(j) if j.heap_size() >= large => {
                let mut b = Vec::new();
                j.encode(&mut b);
                b.into()
            }
            v => {
                encode_value(v, t, &mut out);
                continue;
            }
        };
        put_len(apart.len(), &mut out);
        all.extend([std::mem::take(&mut out).into(), apart]);
    }
    if !out.is_empty() {
        all.push(out.into());
    }
    all
}

#[inline]
fn encode_value(v: &Value, t: &Type, out: &mut Vec<u8>) {
    match v {
        Value::Null => {}
        Value::Int(n) => put_varint(zigzag(*n), out),
        Value::UInt(n) => put_varint(*n, out),
        Value::Real(r) if t.kind == Kind::Float => out.extend_from_slice(&(*r as f32).to_le_bytes()),
        Value::Real(r) => out.extend_from_slice(&r.to_le_bytes()),
        Value::Decimal(d) => d.round(t.scale).unwrap_or(*d).key(t.length, out),
        Value::DateTime(d) if t.kind == Kind::Date => out.extend_from_slice(&date_bytes(d)),
        Value::DateTime(d) if t.scale == 0 => out.extend_from_slice(&(pack_datetime(d) >> 20).to_be_bytes()[2..]),
        Value::DateTime(d) => out.extend_from_slice(&pack_datetime(d).to_be_bytes()),
        Value::Timestamp(x) => put_varint(zigzag(x / unit(t)), out),
        Value::Time(x) => put_varint(zigzag(x.0 / unit(t)), out),
        Value::Bytes(b) => {
            put_len(b.len(), out);
            out.extend_from_slice(b);
        }
        Value::Json(j) => {
            let mut b = Vec::new();
            j.encode(&mut b);
            put_len(b.len(), out);
            out.extend_from_slice(&b);
        }
    }
}

fn date_bytes(d: &DateTime) -> [u8; 3] {
    let v = (pack_datetime(d) >> 37) as u32;
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// How many columns a row was written with.
pub fn columns(row: &[u8]) -> Result<usize> {
    take_len(&mut { row }).ok_or_else(corrupt)
}

/// Reads the columns `wanted` (rising) of a row into `out`, in that order; `None` for a column the
/// row was written without. Strings share the row's memory.
pub fn decode(row: &Bytes, types: &[Type], wanted: &[usize], out: &mut Vec<Option<Value>>) -> Result<()> {
    decode_with(row, types, wanted, out, &mut Work::default())
}

/// The same for a statement: documents are read into its memory.
pub fn decode_with(row: &Bytes, types: &[Type], wanted: &[usize], out: &mut Vec<Option<Value>>, work: &mut Work) -> Result<()> {
    let mut b: &[u8] = row;
    let n = take_len(&mut b).ok_or_else(corrupt)?;
    let nulls = take(&mut b, n.div_ceil(8)).ok_or_else(corrupt)?;
    let mut wanted = wanted.iter().copied().peekable();
    for (i, t) in types.iter().enumerate() {
        let Some(&next) = wanted.peek() else { return Ok(()) };
        let want = next == i;
        if want {
            wanted.next();
        }
        if i >= n {
            if want {
                out.push(None);
            }
            continue;
        }
        if nulls[i / 8] >> (i % 8) & 1 == 1 {
            if want {
                out.push(Some(Value::Null));
            }
            continue;
        }
        let v = match read_value(row, &mut b, t, want).ok_or_else(corrupt)? {
            // (A row that was written without a value has no bytes here. It is the document `null`, which such a row gets today.)
            Value::Bytes(x) if t.kind == Kind::Json && x.is_empty() => Value::Json(Default::default()),
            Value::Bytes(x) if t.kind == Kind::Json => Value::Json(Arc::new(Json::decode_in(&x, work)?.ok_or_else(corrupt)?)),
            v => v,
        };
        if want {
            out.push(Some(v));
        }
    }
    Ok(())
}

/// The value at the start of `b`, a part of `row`; NULL in its place when it isn't wanted. A document is
/// its bytes still.
fn read_value(row: &Bytes, b: &mut &[u8], t: &Type, want: bool) -> Option<Value> {
    Some(match t.kind {
        Kind::Null => Value::Null,
        Kind::Bit | Kind::Year | Kind::Enum | Kind::Set => Value::UInt(take_varint(b)?),
        _ if t.is_integer() && t.unsigned => Value::UInt(take_varint(b)?),
        _ if t.is_integer() => Value::Int(unzigzag(take_varint(b)?)),
        Kind::Float => Value::Real(f32::from_le_bytes(take(b, 4)?.try_into().ok()?) as f64),
        Kind::Double => Value::Real(f64::from_le_bytes(take(b, 8)?.try_into().ok()?)),
        Kind::Decimal => {
            let (d, n) = Decimal::from_key(b, t.length, t.scale)?;
            *b = &b[n..];
            Value::Decimal(d)
        }
        Kind::Date => {
            let x = take(b, 3)?;
            Value::DateTime(unpack_datetime(((x[0] as u64) << 16 | (x[1] as u64) << 8 | x[2] as u64) << 37))
        }
        Kind::DateTime if t.scale == 0 => {
            let mut x = [0; 8];
            x[2..].copy_from_slice(take(b, 6)?);
            Value::DateTime(unpack_datetime(u64::from_be_bytes(x) << 20))
        }
        Kind::DateTime => Value::DateTime(unpack_datetime(u64::from_be_bytes(take(b, 8)?.try_into().ok()?))),
        Kind::Timestamp => Value::Timestamp(unzigzag(take_varint(b)?).checked_mul(unit(t))?),
        Kind::Time => Value::Time(Time(unzigzag(take_varint(b)?).checked_mul(unit(t))?)),
        _ => {
            let n = take_len(b)?;
            let x = take(b, n)?;
            if want { Value::Bytes(Text::read(row, row.slice_ref(x))) } else { Value::Null }
        }
    })
}

/// One column of a key.
#[derive(Clone, Debug)]
pub struct KeyPart {
    pub ty: Type,
    pub prefix: Option<Prefix>,
    pub desc: bool,
}

/// `INDEX (c(10))`: what of a text is in the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// So many characters, or bytes of a binary string, and all of their key: what a unique index allows once. Whole
    /// texts may compare otherwise ('az' is behind 'áb', 'ß' is 'ss').
    Characters(u32),
    /// So many of the text's weights: a key isn't less than another when its text isn't, and equal texts have equal ones.
    Weights(u32),
}

/// Appends a value so that bytes sort as `ORDER BY` does (`desc` turned round), NULL first. Every
/// part ends itself: keys of several columns are parts one after the other.
pub fn encode_key(v: &Value, part: &KeyPart, out: &mut Vec<u8>) -> Result<()> {
    let from = out.len();
    let t = &part.ty;
    if v.is_null() {
        out.push(0);
    } else {
        out.push(1);
        match v {
            Value::Null => {}
            // Cut to its width it would be another number's key.
            Value::Int(n) if n << (64 - 8 * int_width(t)) >> (64 - 8 * int_width(t)) != *n => return Err(no_key(n)),
            Value::UInt(n) if int_width(t) < 8 && n >> (8 * int_width(t)) != 0 => return Err(no_key(n)),
            Value::Int(n) => {
                let w = int_width(t);
                out.extend_from_slice(&((*n as u64) ^ 1 << (w * 8 - 1)).to_be_bytes()[8 - w..]);
            }
            Value::UInt(n) => out.extend_from_slice(&n.to_be_bytes()[8 - int_width(t)..]),
            Value::Real(r) => {
                // -0 and 0 are the same number.
                let b = (*r + 0.0).to_bits();
                out.extend_from_slice(&(if b >> 63 == 1 { !b } else { b | 1 << 63 }).to_be_bytes());
            }
            Value::Decimal(d) => d.round(t.scale).unwrap_or(*d).key(t.length, out),
            Value::DateTime(d) if t.kind == Kind::Date => out.extend_from_slice(&date_bytes(d)),
            Value::DateTime(d) => out.extend_from_slice(&pack_datetime(d).to_be_bytes()),
            Value::Timestamp(x) | Value::Time(Time(x)) => out.extend_from_slice(&((*x as u64) ^ 1 << 63).to_be_bytes()),
            Value::Bytes(b) => {
                let mut k = Vec::new();
                match part.first(b) {
                    (b, None) => t.collation.sort_key(b, &mut k),
                    (b, Some(n)) => t.collation.first_weights(b, n, &mut k),
                }
                put_text(&k, out);
                out.extend_from_slice(&[0, 0]);
            }
            Value::Json(_) => return Err(Error::new(3152, "JSON column supports indexing only via generated columns on a specified JSON path.")),
        }
    }
    if part.desc {
        out[from..].iter_mut().for_each(|b| *b = !*b);
    }
    Ok(())
}

/// A zero is followed by 255, so that two zeros end it.
fn put_text(k: &[u8], out: &mut Vec<u8>) {
    for &x in k {
        out.push(x);
        if x == 0 {
            out.push(0xff);
        }
    }
}

/// What the keys of all texts begin with that begin with this one, as LIKE has it. (Not for a unique part of first
/// characters in a collation of Unicode's: [`Prefix`].)
pub fn encode_beginning(text: &[u8], part: &KeyPart, out: &mut Vec<u8>) {
    let from = out.len();
    let (text, n) = part.first(text);
    let mut k = Vec::new();
    part.ty.collation.prefix_key(text, n.unwrap_or(usize::MAX), &mut k);
    out.push(1);
    put_text(&k, out);
    if part.desc {
        out[from..].iter_mut().for_each(|b| *b = !*b);
    }
}

impl KeyPart {
    /// What of a text is in the key, and how many weights of that, if not all.
    pub fn first<'a>(&self, b: &'a [u8]) -> (&'a [u8], Option<usize>) {
        match self.prefix {
            None => (b, None),
            Some(Prefix::Weights(n)) if self.ty.collation.is_unicodes() => (b, Some(n as usize)),
            Some(Prefix::Characters(n) | Prefix::Weights(n)) if self.ty.is_binary() => (&b[..b.len().min(n as usize)], None),
            Some(Prefix::Characters(n) | Prefix::Weights(n)) => (&b[..self.ty.charset().offset(b, n as usize)], None),
        }
    }
}

fn no_key(n: impl std::fmt::Display) -> Error {
    Error::new(1264, format!("Out of range value for a key: {n}"))
}

fn int_width(t: &Type) -> usize {
    match t.kind {
        Kind::TinyInt => 1,
        Kind::SmallInt | Kind::Year | Kind::Enum => 2,
        Kind::MediumInt => 3,
        Kind::Int => 4,
        Kind::Bit => t.length.div_ceil(8).max(1) as usize,
        _ => 8,
    }
}

/// The value can be read back from the key, so an index alone answers for the column.
pub fn key_holds_value(part: &KeyPart) -> bool {
    match part.ty.kind {
        Kind::Json | Kind::Geometry => false,
        _ if part.ty.is_string() => part.prefix.is_none() && (part.ty.collation == Collation::BINARY || part.ty.collation.id() == 309),
        _ => true,
    }
}

/// Reads one part from the start of `b` and moves past it: its value, or `None` when the key
/// doesn't hold it ([`key_holds_value`]).
pub fn decode_key(b: &mut &[u8], part: &KeyPart) -> Result<Option<Value>> {
    let t = &part.ty;
    let flip = if part.desc { 0xff } else { 0 };
    let fixed = |b: &mut &[u8], n: usize| -> Result<[u8; 8]> {
        let mut x = [0; 8];
        for (d, s) in x[8 - n..].iter_mut().zip(take(b, n).ok_or_else(corrupt)?) {
            *d = s ^ flip;
        }
        Ok(x)
    };
    if fixed(b, 1)?[7] == 0 {
        return Ok(Some(Value::Null));
    }
    Ok(Some(match t.kind {
        Kind::Null => Value::Null,
        Kind::Enum | Kind::Set | Kind::Bit | Kind::Year => Value::UInt(u64::from_be_bytes(fixed(b, int_width(t))?)),
        _ if t.is_integer() => {
            let w = int_width(t);
            let n = u64::from_be_bytes(fixed(b, w)?);
            if t.unsigned {
                Value::UInt(n)
            } else {
                Value::Int(n.wrapping_sub(1 << (w * 8 - 1)) as i64)
            }
        }
        Kind::Float | Kind::Double => {
            let n = u64::from_be_bytes(fixed(b, 8)?);
            Value::Real(f64::from_bits(if n >> 63 == 1 { n & !(1 << 63) } else { !n }))
        }
        Kind::Decimal => {
            let plain: Vec<u8> = b.iter().take(33).map(|x| x ^ flip).collect();
            let (d, n) = Decimal::from_key(&plain, t.length, t.scale).ok_or_else(corrupt)?;
            *b = &b[n..];
            Value::Decimal(d)
        }
        Kind::Date => Value::DateTime(unpack_datetime(u64::from_be_bytes(fixed(b, 3)?) << 37)),
        Kind::DateTime => Value::DateTime(unpack_datetime(u64::from_be_bytes(fixed(b, 8)?))),
        Kind::Timestamp => Value::Timestamp((u64::from_be_bytes(fixed(b, 8)?) ^ 1 << 63) as i64),
        Kind::Time => Value::Time(Time((u64::from_be_bytes(fixed(b, 8)?) ^ 1 << 63) as i64)),
        _ => {
            let mut s = Vec::new();
            loop {
                let x = take(b, 1).ok_or_else(corrupt)?[0] ^ flip;
                if x != 0 {
                    s.push(x);
                    continue;
                }
                match take(b, 1).ok_or_else(corrupt)?[0] ^ flip {
                    0 => break,
                    _ => s.push(0),
                }
            }
            if !key_holds_value(part) {
                return Ok(None);
            }
            Value::bytes(s)
        }
    }))
}

/// The first key after every key that starts with `prefix`; `None` when there is none.
pub fn after_prefix(prefix: &[u8]) -> Option<Vec<u8>> {
    let keep = prefix.iter().rposition(|&b| b != 0xff)?;
    let mut k = prefix[..=keep].to_vec();
    k[keep] += 1;
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::order;
    use std::cmp::Ordering;

    #[test]
    fn a_row_in_pieces_is_the_same_row() {
        let (types, values): (Vec<_>, Vec<_>) = samples().into_iter().flat_map(|(t, all)| all.into_iter().chain([Value::Null]).map(move |v| (t.clone(), v))).unzip();
        let mut whole = Vec::new();
        encode(&values, &types, &mut whole);
        for large in [0, 1, 2, 5, 1000] {
            let pieces = encode_pieces(&values, &types, large);
            assert_eq!(pieces.concat(), whole, "from {large} bytes on");
            assert_eq!(pieces.len() > 1, large < 1000);
        }
        // What is one isn't copied.
        let v = Value::bytes(vec![7; 100]);
        let Value::Bytes(b) = &v else { unreachable!() };
        assert_eq!(encode_pieces(std::slice::from_ref(&v), &types[..1], 100)[1].as_ptr(), b.as_ptr());
    }

    fn samples() -> Vec<(Type, Vec<Value>)> {
        let d = |s: &str| Value::DateTime(crate::temporal::parse_datetime(s.as_bytes()).unwrap().value);
        let s = |list: &[&str]| list.iter().map(|s| Value::str(s)).collect::<Vec<_>>();
        let strings = ["", " ", "a", "a ", "A", "a\t", "a b", "a  b", "ab", "b", "é", "ß", "ss", "中", "각", "😀", "a\0"];
        let mut all = vec![
            (Type::int(Kind::TinyInt, false), vec![Value::Int(-128), Value::Int(-1), Value::Int(0), Value::Int(127)]),
            (Type::int(Kind::BigInt, false), vec![Value::Int(i64::MIN), Value::Int(-1), Value::Int(i64::MAX)]),
            (Type::int(Kind::BigInt, true), vec![Value::UInt(0), Value::UInt(u64::MAX)]),
            (Type::int(Kind::MediumInt, true), vec![Value::UInt(0), Value::UInt(0xff_ffff)]),
            (Type::double(), vec![Value::Real(-1e300), Value::Real(-0.5), Value::Real(0.0), Value::Real(1e-300), Value::Real(2.0)]),
            (Type::new(Kind::Float), vec![Value::Real(-1.5), Value::Real(0.25)]),
            (Type::decimal(10, 2), ["-99999999.99", "-0.01", "0.00", "12.30"].iter().map(|s| Value::Decimal(Decimal::parse(s.as_bytes()).unwrap().0)).collect()),
            (Type::new(Kind::Date), vec![d("0000-00-00"), d("1999-12-31"), d("9999-12-31")]),
            (Type::temporal(Kind::DateTime, 0), vec![d("2024-01-02 03:04:05"), d("2024-01-02 03:04:06")]),
            (Type::temporal(Kind::DateTime, 6), vec![d("2024-01-02 03:04:05.000001"), d("2024-01-02 03:04:05.5")]),
            (Type::temporal(Kind::Timestamp, 0), vec![Value::Timestamp(0), Value::Timestamp(1_700_000_000 * MICROS)]),
            (Type::temporal(Kind::Time, 3), vec![Value::Time(Time(-5_000)), Value::Time(Time(0)), Value::Time(Time(7_000))]),
            (Type::varchar(20, Collation::BINARY), s(&strings)),
            (Type::new(Kind::Json), vec![Value::Json(Arc::new(Json::parse(r#"{"a":[1,"x"]}"#).unwrap().try_into().unwrap()))]),
        ];
        for c in ["utf8mb4_0900_ai_ci", "utf8mb4_0900_as_cs", "utf8mb4_bin", "utf8mb4_general_ci", "utf8mb4_unicode_ci", "utf8mb4_0900_bin"] {
            all.push((Type::varchar(20, Collation::by_name(c).unwrap()), s(&strings)));
        }
        all
    }

    #[test]
    fn rows_come_back() {
        for (t, values) in samples() {
            let types = [t.clone(), Type::int(Kind::Int, false), t];
            for v in values {
                let mut b = Vec::new();
                encode(&[v.clone(), Value::Null, v.clone()], &types, &mut b);
                let row = Bytes::from(b);
                let mut out = Vec::new();
                decode(&row, &types, &[0, 1, 2], &mut out).unwrap();
                assert_eq!(out, [Some(v.clone()), Some(Value::Null), Some(v.clone())]);
                let mut longer = types.to_vec();
                longer.push(Type::double());
                out.clear();
                decode(&row, &longer, &[2, 3], &mut out).unwrap();
                assert_eq!(out, [Some(v), None]);
                for cut in 0..row.len() {
                    let _ = decode(&row.slice(..cut), &types, &[0, 1, 2], &mut Vec::new());
                }
            }
        }
    }

    /// Rows were written like that once, for a column without a value. They have to be read, or nobody gets at the table.
    #[test]
    fn a_document_without_bytes_is_null() {
        let types = [Type::new(Kind::Json), Type::int(Kind::Int, false)];
        let mut row = Vec::new();
        encode(&[Value::bytes(Vec::new()), Value::Int(7)], &types, &mut row);
        let mut out = Vec::new();
        decode(&Bytes::from(row), &types, &[0, 1], &mut out).unwrap();
        assert_eq!(out, [Some(Value::Json(Default::default())), Some(Value::Int(7))]);
    }

    #[test]
    fn keys_sort_as_values_do() {
        for (t, mut values) in samples() {
            if t.kind == Kind::Json {
                continue;
            }
            values.push(Value::Null);
            for desc in [false, true] {
                let part = KeyPart { ty: t.clone(), prefix: None, desc };
                let keys: Vec<Vec<u8>> = values.iter().map(|v| {
                    let mut k = Vec::new();
                    encode_key(v, &part, &mut k).unwrap();
                    k
                }).collect();
                for (i, a) in values.iter().enumerate() {
                    for (j, b) in values.iter().enumerate() {
                        let want = if desc { order(b, a, &t) } else { order(a, b, &t) };
                        assert_eq!(keys[i].cmp(&keys[j]), want, "{t:?} {a:?} {b:?}");
                        // No key starts another, so parts can follow each other.
                        assert!(want == Ordering::Equal || !keys[i].starts_with(&keys[j]), "{a:?} {b:?}");
                    }
                    let mut b: &[u8] = &keys[i];
                    let back = decode_key(&mut b, &part).unwrap();
                    assert!(b.is_empty());
                    if key_holds_value(&part) {
                        assert_eq!(back.as_ref(), Some(a));
                    }
                }
            }
        }
    }
}
