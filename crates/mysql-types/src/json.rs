//! JSON documents: text in and out, MySQL's order, and a binary form for rows.

use crate::decimal::Decimal;
use crate::error::{Error, Result};
use crate::temporal::{DateTime, Time};
use crate::value::real_text;
use crate::work::{Held, Work};
use std::cmp::Ordering;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

/// So many arrays and objects may be in one another, as in MySQL.
///
/// Everything here goes through a document by calling itself, and so does freeing one. This is what keeps that
/// within a thread's stack, so no [`Doc`] is made of more.
pub const MAX_DEPTH: usize = 100;

pub(crate) fn too_deep() -> Error {
    Error::new(3157, "The JSON document exceeds the maximum depth.")
}

/// A JSON value. Besides JSON's own it holds SQL's dates, decimals and bytes, as MySQL's does.
#[derive(Clone, Debug, Default)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Double(f64),
    Decimal(Decimal),
    String(Box<str>),
    Array(Vec<Json>),
    /// Sorted by the keys' length, then bytes; no key twice.
    Object(Vec<(Box<str>, Json)>),
    Date(DateTime),
    Time(Time),
    DateTime(DateTime),
    /// Bytes, with the protocol's number of the type they had (252 for a BLOB, 16 for BIT).
    /// (A document's bytes are its own.)
    Opaque(u8, Box<[u8]>),
}

/// A document as a [`crate::Value`] has it: with what it takes of its statement's memory, which goes back
/// with its last copy. [`Doc::new`] is the only way to one from outside of here, whatever made it.
#[derive(Debug, Default)]
pub struct Doc {
    json: Json,
    held: Held,
}

impl Doc {
    /// 3157 for more than [`MAX_DEPTH`].
    pub fn new(json: Json, held: Held) -> Result<Doc> {
        json.check_depth()?;
        Ok(Doc { json, held })
    }

    /// The same document, holding nothing of a statement's memory.
    pub(crate) fn unheld(d: Arc<Doc>) -> Doc {
        Doc { json: Arc::try_unwrap(d).map_or_else(|d| d.json.clone(), |d| d.json), held: Held::default() }
    }

    pub fn into_parts(self) -> (Json, Held) {
        (self.json, self.held)
    }

    pub(crate) fn is_held(&self) -> bool {
        !self.held.is_empty()
    }

    pub(crate) fn hold(&mut self, held: Held) {
        self.held = held;
    }
}

impl TryFrom<Json> for Doc {
    type Error = Error;

    fn try_from(json: Json) -> Result<Doc> {
        Doc::new(json, Held::default())
    }
}

impl Deref for Doc {
    type Target = Json;

    fn deref(&self) -> &Json {
        &self.json
    }
}

impl PartialEq for Doc {
    fn eq(&self, o: &Doc) -> bool {
        self.json == o.json
    }
}

pub fn key_order(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

impl Json {
    pub fn string(s: impl Into<Box<str>>) -> Json {
        Json::String(s.into())
    }

    /// An object of these members; of a key given twice the last stays.
    pub fn object(mut members: Vec<(Box<str>, Json)>) -> Json {
        members.sort_by(|a, b| key_order(&a.0, &b.0));
        members.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                std::mem::swap(next, kept);
            }
            same
        });
        Json::Object(members)
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        let Json::Object(m) = self else { return None };
        m.binary_search_by(|(k, _)| key_order(k, key)).ok().map(|i| &m[i].1)
    }

    /// `JSON_TYPE`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "NULL",
            Json::Bool(_) => "BOOLEAN",
            Json::Int(_) => "INTEGER",
            Json::UInt(_) => "UNSIGNED INTEGER",
            Json::Double(_) => "DOUBLE",
            Json::Decimal(_) => "DECIMAL",
            Json::String(_) => "STRING",
            Json::Array(_) => "ARRAY",
            Json::Object(_) => "OBJECT",
            Json::Date(_) => "DATE",
            Json::Time(_) => "TIME",
            Json::DateTime(_) => "DATETIME",
            Json::Opaque(16, _) => "BIT",
            Json::Opaque(249..=252, _) | Json::Opaque(15 | 253 | 254, _) => "BLOB",
            Json::Opaque(..) => "OPAQUE",
        }
    }

    /// 3157 for more than [`MAX_DEPTH`] arrays and objects in one another. It looks no deeper than that.
    pub fn check_depth(&self) -> Result<()> {
        fn within(j: &Json, left: usize) -> bool {
            match j {
                Json::Array(a) => left > 0 && a.iter().all(|x| within(x, left - 1)),
                Json::Object(m) => left > 0 && m.iter().all(|x| within(&x.1, left - 1)),
                _ => true,
            }
        }
        if within(self, MAX_DEPTH) { Ok(()) } else { Err(too_deep()) }
    }

    /// How many arrays and objects are in one another.
    pub(crate) fn nested(&self) -> usize {
        match self {
            Json::Array(a) => 1 + a.iter().map(Json::nested).max().unwrap_or(0),
            Json::Object(m) => 1 + m.iter().map(|x| x.1.nested()).max().unwrap_or(0),
            _ => 0,
        }
    }

    /// `JSON_DEPTH`: a scalar has one.
    pub fn depth(&self) -> usize {
        1 + match self {
            Json::Array(a) => a.iter().map(Json::depth).max().unwrap_or(0),
            Json::Object(m) => m.iter().map(|x| x.1.depth()).max().unwrap_or(0),
            _ => 0,
        }
    }

    pub fn heap_size(&self) -> usize {
        match self {
            Json::String(s) => s.len(),
            Json::Opaque(_, b) => b.len(),
            Json::Array(a) => a.iter().map(|x| x.heap_size() + size_of::<Json>()).sum(),
            Json::Object(m) => m.iter().map(|(k, x)| k.len() + x.heap_size() + size_of::<(Box<str>, Json)>()).sum(),
            _ => 0,
        }
    }

    /// Types' order when they differ, by the manual's list.
    fn rank(&self) -> u8 {
        match self {
            Json::Null => 0,
            Json::Int(_) | Json::UInt(_) | Json::Double(_) | Json::Decimal(_) => 1,
            Json::String(_) => 2,
            Json::Object(_) => 3,
            Json::Array(_) => 4,
            Json::Bool(_) => 5,
            Json::Date(_) => 6,
            Json::Time(_) => 7,
            Json::DateTime(_) => 8,
            Json::Opaque(16, _) => 10,
            Json::Opaque(..) => if self.type_name() == "BLOB" { 11 } else { 9 },
        }
    }

    pub fn compare(&self, o: &Json) -> Ordering {
        match (self, o) {
            (Json::Bool(a), Json::Bool(b)) => a.cmp(b),
            (Json::String(a), Json::String(b)) => a.as_bytes().cmp(b.as_bytes()),
            (Json::Array(a), Json::Array(b)) => {
                a.iter().zip(b).map(|(x, y)| x.compare(y)).find(|c| c.is_ne()).unwrap_or(a.len().cmp(&b.len()))
            }
            (Json::Object(a), Json::Object(b)) => a.len().cmp(&b.len()).then_with(|| {
                a.iter().zip(b).map(|(x, y)| key_order(&x.0, &y.0).then_with(|| x.1.compare(&y.1))).find(|c| c.is_ne()).unwrap_or(Ordering::Equal)
            }),
            (Json::Date(a), Json::Date(b)) | (Json::DateTime(a), Json::DateTime(b)) => a.cmp(b),
            (Json::Time(a), Json::Time(b)) => a.cmp(b),
            (Json::Opaque(a, x), Json::Opaque(b, y)) => self.rank().cmp(&o.rank()).then(x.cmp(y)).then(a.cmp(b)),
            _ => match (self.number(), o.number()) {
                (Some(a), Some(b)) => a.compare(&b),
                _ => self.rank().cmp(&o.rank()),
            },
        }
    }

    /// [`Json::compare`] says equal. In steps: many large parts may be compared with one another.
    pub fn is(&self, o: &Json, work: &mut Work) -> Result<bool> {
        work.step(1)?;
        Ok(match (self, o) {
            (Json::Array(a), Json::Array(b)) => {
                if a.len() != b.len() {
                    return Ok(false);
                }
                for (x, y) in a.iter().zip(b) {
                    if !x.is(y, work)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Json::Object(a), Json::Object(b)) => {
                if a.len() != b.len() {
                    return Ok(false);
                }
                for (x, y) in a.iter().zip(b) {
                    if x.0 != y.0 || !x.1.is(&y.1, work)? {
                        return Ok(false);
                    }
                }
                true
            }
            (Json::String(a), Json::String(b)) if a.len() == b.len() => {
                work.step(a.len() / 64)?;
                a == b
            }
            _ => self.compare(o).is_eq(),
        })
    }

    pub fn number(&self) -> Option<Number> {
        Some(match self {
            Json::Int(v) => Number::Decimal((*v).into()),
            Json::UInt(v) => Number::Decimal((*v).into()),
            Json::Decimal(d) => Number::Decimal(*d),
            Json::Double(d) => Number::Double(*d),
            _ => return None,
        })
    }

    /// Reads text. The error is 3140 with the place, as the server words it, without the column.
    pub fn parse(s: &str) -> Result<Json> {
        Json::parse_in(s, &mut Work::default()).map(|d| d.into_parts().0)
    }

    /// The same, of a statement: a document of small values takes thirty times its text.
    pub fn parse_in(s: &str, work: &mut Work) -> Result<Doc> {
        let held = work.nothing();
        let mut p = Parser { s: s.as_bytes(), at: 0, work, held };
        p.space();
        if p.at == s.len() {
            return Err(invalid("The document is empty.", p.at));
        }
        let v = p.value(1)?;
        p.space();
        if p.at < s.len() {
            return Err(invalid("The document root must not be followed by other values.", p.at));
        }
        p.held.settle();
        Ok(Doc { json: v, held: p.held })
    }

    /// Its text, taken from the statement's memory before it is made.
    pub fn text(&self, work: &mut Work) -> Result<(String, Held)> {
        let n = self.text_size(work)?;
        let held = work.take(n)?;
        let mut out = String::with_capacity(n);
        self.write(&mut out);
        Ok((out, held))
    }

    /// [`Json::unquoted`], taken in the same way.
    pub fn unquoted_text(&self, work: &mut Work) -> Result<(String, Held)> {
        match self {
            Json::Array(_) | Json::Object(_) => self.text(work),
            j => {
                let n = j.text_size(work)?;
                let held = work.take(n)?;
                Ok((j.unquoted(), held))
            }
        }
    }

    /// What [`Json::write`] writes at most.
    pub fn text_size(&self, work: &mut Work) -> Result<usize> {
        work.step(4)?;
        Ok(match self {
            Json::Null | Json::Bool(_) => 5,
            Json::Int(_) | Json::UInt(_) => 20,
            Json::Double(_) => 32,
            Json::Decimal(_) => 100,
            Json::Date(_) | Json::Time(_) | Json::DateTime(_) => 32,
            Json::Opaque(_, b) => b.len().div_ceil(3) * 4 + 32,
            Json::String(s) => quoted_size(s, work)?,
            Json::Array(a) => {
                let mut n = 2;
                for x in a {
                    n += x.text_size(work)? + 2;
                }
                n
            }
            Json::Object(m) => {
                let mut n = 2;
                for (k, x) in m {
                    n += quoted_size(k, work)? + x.text_size(work)? + 4;
                }
                n
            }
        })
    }

    pub fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(v) => out.push_str(&v.to_string()),
            Json::UInt(v) => out.push_str(&v.to_string()),
            Json::Double(v) => {
                let t = real_text(*v);
                out.push_str(&t);
                if !t.contains(['.', 'e']) {
                    out.push_str(".0");
                }
            }
            Json::Decimal(d) => out.push_str(&d.to_string()),
            Json::String(s) => quote(s, out),
            Json::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    x.write(out);
                }
                out.push(']');
            }
            Json::Object(m) => {
                out.push('{');
                for (i, (k, x)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    quote(k, out);
                    out.push_str(": ");
                    x.write(out);
                }
                out.push('}');
            }
            _ => quote(&self.unquoted(), out),
        }
    }

    /// `JSON_UNQUOTE`: a string's text, others' JSON.
    pub fn unquoted(&self) -> String {
        match self {
            Json::String(s) => s.to_string(),
            Json::Date(d) => d.date_text(),
            Json::Time(t) => t.text(6),
            Json::DateTime(d) => d.text(6),
            Json::Opaque(t, b) => {
                use base64::Engine;
                format!("base64:type{t}:{}", base64::engine::general_purpose::STANDARD.encode(b))
            }
            _ => self.to_string(),
        }
    }

    /// The form rows keep.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Json::Null => out.push(0),
            Json::Bool(b) => out.push(1 + *b as u8),
            Json::Int(v) => { out.push(3); out.extend_from_slice(&v.to_le_bytes()) }
            Json::UInt(v) => { out.push(4); out.extend_from_slice(&v.to_le_bytes()) }
            Json::Double(v) => { out.push(5); out.extend_from_slice(&v.to_le_bytes()) }
            Json::Decimal(d) => { out.push(6); out.push(d.scale()); d.key(crate::decimal::MAX_PRECISION, out) }
            Json::String(s) => { out.push(7); put_bytes(s.as_bytes(), out) }
            Json::Array(a) => {
                out.push(8);
                put_len(a.len(), out);
                a.iter().for_each(|x| x.encode(out));
            }
            Json::Object(m) => {
                out.push(9);
                put_len(m.len(), out);
                for (k, x) in m {
                    put_bytes(k.as_bytes(), out);
                    x.encode(out);
                }
            }
            Json::Date(d) => { out.push(10); out.extend_from_slice(&pack_datetime(d).to_le_bytes()) }
            Json::Time(t) => { out.push(11); out.extend_from_slice(&t.0.to_le_bytes()) }
            Json::DateTime(d) => { out.push(12); out.extend_from_slice(&pack_datetime(d).to_le_bytes()) }
            Json::Opaque(t, b) => { out.push(13); out.push(*t); put_bytes(b, out) }
        }
    }

    /// `None` for bytes that [`Json::encode`] didn't write.
    pub fn decode(b: &[u8]) -> Option<Json> {
        Json::decode_in(b, &mut Work::default()).ok()?.map(|d| d.into_parts().0)
    }

    /// The same, of a statement.
    pub fn decode_in(b: &[u8], work: &mut Work) -> Result<Option<Doc>> {
        let mut to = Decoding { held: work.nothing(), work, failed: None };
        let mut at = b;
        let v = Json::decode_from(&mut at, 0, &mut to).filter(|_| at.is_empty());
        if let Some(e) = to.failed {
            return Err(e);
        }
        to.held.settle();
        Ok(v.map(|json| Doc { json, held: to.held }))
    }

    fn decode_from(b: &mut &[u8], depth: usize, to: &mut Decoding<'_>) -> Option<Json> {
        if depth == MAX_DEPTH && matches!(b.first(), Some(8 | 9)) {
            return None;
        }
        let eight = |b: &mut &[u8]| take(b, 8).map(|x| <[u8; 8]>::try_from(x).expect("8 bytes"));
        Some(match take(b, 1)?[0] {
            0 => Json::Null,
            1 => Json::Bool(false),
            2 => Json::Bool(true),
            3 => Json::Int(i64::from_le_bytes(eight(b)?)),
            4 => Json::UInt(u64::from_le_bytes(eight(b)?)),
            5 => Json::Double(f64::from_le_bytes(eight(b)?)),
            6 => {
                let scale = take(b, 1)?[0];
                let (d, n) = Decimal::from_key(b, crate::decimal::MAX_PRECISION, scale)?;
                *b = &b[n..];
                Json::Decimal(d)
            }
            7 => {
                let s = std::str::from_utf8(take_bytes(b)?).ok()?;
                to.room(1, s.len())?;
                Json::String(s.into())
            }
            8 => {
                let n = take_len(b)?;
                let most = n.min(b.len());
                to.room(most, most * size_of::<Json>())?;
                let mut a = Vec::with_capacity(most);
                for _ in 0..n {
                    a.push(Json::decode_from(b, depth + 1, to)?);
                }
                Json::Array(a)
            }
            9 => {
                let n = take_len(b)?;
                let most = n.min(b.len() / 2);
                to.room(most, most * size_of::<(Box<str>, Json)>())?;
                let mut m = Vec::with_capacity(most);
                for _ in 0..n {
                    let k = std::str::from_utf8(take_bytes(b)?).ok()?;
                    to.room(0, k.len())?;
                    m.push((k.into(), Json::decode_from(b, depth + 1, to)?));
                }
                Json::Object(m)
            }
            10 => Json::Date(unpack_datetime(u64::from_le_bytes(eight(b)?))),
            11 => Json::Time(Time(i64::from_le_bytes(eight(b)?))),
            12 => Json::DateTime(unpack_datetime(u64::from_le_bytes(eight(b)?))),
            13 => {
                let t = take(b, 1)?[0];
                let x = take_bytes(b)?;
                to.room(1, x.len())?;
                Json::Opaque(t, x.into())
            }
            _ => return None,
        })
    }
}

struct Decoding<'a> {
    work: &'a mut Work,
    held: Held,
    failed: Option<Error>,
}

impl Decoding<'_> {
    fn room(&mut self, steps: usize, bytes: usize) -> Option<()> {
        let out = self.work.step(steps).and_then(|_| self.held.grow(bytes));
        out.map_err(|e| self.failed = Some(e)).ok()
    }
}

/// Values to find others in that are equal, without a look at each: scalars alone, by kind. Exact
/// numbers and doubles stand apart, because two decimals may both equal one double and not each other.
pub struct Scalars<'a> {
    exact: Vec<Decimal>,
    doubles: Vec<f64>,
    strings: Vec<&'a str>,
    /// NULL, booleans, dates and bytes: few differ, and they are gone through.
    rest: Vec<&'a Json>,
    _held: Held,
}

impl<'a> Scalars<'a> {
    pub fn of(all: impl Iterator<Item = &'a Json> + Clone, work: &mut Work) -> Result<Scalars<'a>> {
        let mut count = [0usize; 4];
        for j in all.clone() {
            work.step(1)?;
            match j {
                Json::Int(_) | Json::UInt(_) | Json::Decimal(_) => count[0] += 1,
                Json::Double(_) => count[1] += 1,
                Json::String(_) => count[2] += 1,
                Json::Array(_) | Json::Object(_) => {}
                _ => count[3] += 1,
            }
        }
        let [exact, doubles, strings, rest] = count;
        let held = work.take(exact * size_of::<Decimal>() + doubles * 8 + strings * 16 + rest * 8)?;
        let mut s = Scalars { exact: Vec::with_capacity(exact), doubles: Vec::with_capacity(doubles), strings: Vec::with_capacity(strings), rest: Vec::with_capacity(rest), _held: held };
        for j in all {
            match (j, j.number()) {
                (_, Some(Number::Decimal(d))) => s.exact.push(d),
                (_, Some(Number::Double(d))) => s.doubles.push(d + 0.0),
                (Json::String(x), _) => s.strings.push(x),
                (Json::Array(_) | Json::Object(_), _) => {}
                _ => s.rest.push(j),
            }
        }
        // (Sorting takes the logarithm of so many times as long.)
        work.step((exact + doubles + strings) * 16)?;
        s.exact.sort_unstable();
        s.exact.dedup();
        s.doubles.sort_unstable_by(f64::total_cmp);
        s.doubles.dedup();
        s.strings.sort_unstable();
        s.strings.dedup();
        s.rest.dedup_by(|a, b| a == b);
        Ok(s)
    }

    pub fn has(&self, j: &Json, work: &mut Work) -> Result<bool> {
        work.step(16)?;
        Ok(match (j, j.number()) {
            (_, Some(Number::Decimal(d))) => {
                let as_double = d.to_f64();
                self.exact.binary_search(&d).is_ok() || self.doubles.binary_search_by(|x| x.total_cmp(&as_double)).is_ok()
            }
            (_, Some(Number::Double(d))) => {
                let d = d + 0.0;
                self.doubles.binary_search_by(|x| x.total_cmp(&d)).is_ok() || self.exact.binary_search_by(|x| x.to_f64().total_cmp(&d)).is_ok()
            }
            (Json::String(x), _) => self.strings.binary_search(&&**x).is_ok(),
            (Json::Array(_) | Json::Object(_), _) => false,
            _ => {
                for x in &self.rest {
                    if x.is(j, work)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }
}

/// JSON's numbers for comparing: exact ones, and doubles.
pub enum Number {
    Decimal(Decimal),
    Double(f64),
}

impl Number {
    pub fn compare(&self, o: &Number) -> Ordering {
        match (self, o) {
            (Number::Decimal(a), Number::Decimal(b)) => a.cmp(b),
            _ => self.as_f64().total_cmp(&o.as_f64()),
        }
    }

    pub fn as_f64(&self) -> f64 {
        match self {
            Number::Decimal(d) => d.to_f64(),
            Number::Double(d) => *d + 0.0,
        }
    }
}

impl PartialEq for Json {
    fn eq(&self, o: &Json) -> bool {
        self.compare(o) == Ordering::Equal
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = String::new();
        self.write(&mut s);
        f.write_str(&s)
    }
}

/// A date and time in 64 bits that sort as it does.
pub fn pack_datetime(d: &DateTime) -> u64 {
    let day = (d.year as u64 * 13 + d.month as u64) << 5 | d.day as u64;
    (day << 17 | (d.hour as u64) << 12 | (d.minute as u64) << 6 | d.second as u64) << 20 | d.micros as u64
}

pub fn unpack_datetime(v: u64) -> DateTime {
    let ym = v >> 42;
    DateTime {
        year: (ym / 13) as u16,
        month: (ym % 13) as u8,
        day: (v >> 37 & 31) as u8,
        hour: (v >> 32 & 31) as u8,
        minute: (v >> 26 & 63) as u8,
        second: (v >> 20 & 63) as u8,
        micros: (v & 0xf_ffff) as u32,
    }
}

pub fn put_len(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

pub fn take_len(b: &mut &[u8]) -> Option<usize> {
    let mut n = 0usize;
    for shift in (0..35).step_by(7) {
        let x = take(b, 1)?[0];
        n |= ((x & 127) as usize) << shift;
        if x < 128 {
            return Some(n);
        }
    }
    None
}

pub fn put_bytes(b: &[u8], out: &mut Vec<u8>) {
    put_len(b.len(), out);
    out.extend_from_slice(b);
}

pub fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (a, rest) = b.split_at_checked(n)?;
    *b = rest;
    Some(a)
}

fn take_bytes<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = take_len(b)?;
    take(b, n)
}

/// The bytes [`quote`] writes at most.
pub fn quoted_size(s: &str, work: &mut Work) -> Result<usize> {
    work.step(s.len() / 16)?;
    let more: usize = s.bytes().map(|b| match b { b'"' | b'\\' => 1, 0..0x20 => 5, _ => 0 }).sum();
    Ok(s.len() + 2 + more)
}

/// `s` in quotes, escaped.
pub fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn invalid(what: &str, at: usize) -> Error {
    Error::new(3140, format!("Invalid JSON text: \"{what}\" at position {at}."))
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    work: &'a mut Work,
    held: Held,
}

/// One more of a list, whose room is taken before it grows.
pub(crate) fn push<T>(list: &mut Vec<T>, one: T, held: &mut Held) -> Result<()> {
    if list.len() == list.capacity() {
        let more = list.len().max(4);
        held.grow(more * size_of::<T>())?;
        list.reserve_exact(more);
    }
    list.push(one);
    Ok(())
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn err<T>(&self, what: &str) -> Result<T> {
        Err(invalid(what, self.at))
    }

    fn word(&mut self, w: &str, v: Json) -> Result<Json> {
        for b in w.bytes() {
            if self.peek() != Some(b) {
                return self.err("Invalid value.");
            }
            self.at += 1;
        }
        Ok(v)
    }

    /// (A level takes 3 KB unoptimised, and nobody knows what is left where a function reads a document.)
    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > 1 && matches!(self.peek(), Some(b'[' | b'{')) {
            return stacker::maybe_grow(64 << 10, 512 << 10, || self.value_here(depth));
        }
        self.value_here(depth)
    }

    fn value_here(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH && matches!(self.peek(), Some(b'[' | b'{')) {
            return Err(too_deep());
        }
        self.work.step(32)?;
        match self.peek() {
            Some(b'n') => self.word("null", Json::Null),
            Some(b't') => self.word("true", Json::Bool(true)),
            Some(b'f') => self.word("false", Json::Bool(false)),
            Some(b'"') => Ok(Json::String(self.string()?.into())),
            Some(b'[') => {
                self.at += 1;
                self.space();
                let mut a = Vec::new();
                if self.peek() == Some(b']') {
                    self.at += 1;
                    return Ok(Json::Array(a));
                }
                loop {
                    let v = self.value(depth + 1)?;
                    push(&mut a, v, &mut self.held)?;
                    self.space();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Json::Array(a));
                        }
                        _ => return self.err("Missing a comma or ']' after an array element."),
                    }
                    self.space();
                }
            }
            Some(b'{') => {
                self.at += 1;
                self.space();
                let mut m = Vec::new();
                if self.peek() == Some(b'}') {
                    self.at += 1;
                    return Ok(Json::Object(m));
                }
                loop {
                    if self.peek() != Some(b'"') {
                        return self.err("Missing a name for object member.");
                    }
                    let k = self.string()?;
                    self.space();
                    if self.peek() != Some(b':') {
                        return self.err("Missing a colon after a name of object member.");
                    }
                    self.at += 1;
                    self.space();
                    let v = self.value(depth + 1)?;
                    push(&mut m, (k.into(), v), &mut self.held)?;
                    self.space();
                    match self.peek() {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            return Ok(Json::object(m));
                        }
                        _ => return self.err("Missing a comma or '}' after an object member."),
                    }
                    self.space();
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => self.err("Invalid value."),
        }
    }

    fn number(&mut self) -> Result<Json> {
        let from = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        let digits = |p: &mut Self| {
            let n = p.s[p.at..].iter().take_while(|b| b.is_ascii_digit()).count();
            p.at += n;
            n
        };
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => { digits(self); }
            _ => return self.err("Invalid value."),
        }
        let mut whole = true;
        if self.peek() == Some(b'.') {
            whole = false;
            self.at += 1;
            if digits(self) == 0 {
                return self.err("Miss fraction part in number.");
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            whole = false;
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) == 0 {
                return self.err("Miss exponent in number.");
            }
        }
        let text = std::str::from_utf8(&self.s[from..self.at]).unwrap_or("0");
        if whole {
            if let Ok(v) = text.parse::<i64>() {
                return Ok(Json::Int(v));
            }
            if let Ok(v) = text.parse::<u64>() {
                return Ok(Json::UInt(v));
            }
        }
        match text.parse::<f64>() {
            Ok(v) if v.is_finite() => Ok(Json::Double(v)),
            _ => Err(invalid("Number too big to be stored in double.", from)),
        }
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let run = self.s[self.at..].iter().take_while(|&&b| b != b'"' && b != b'\\' && b >= 0x20).count();
            self.held.grow(run + 4)?;
            self.work.step(run / 16)?;
            out.push_str(std::str::from_utf8(&self.s[self.at..self.at + run]).unwrap_or(""));
            self.at += run;
            match self.peek() {
                None => return self.err("Missing a closing quotation mark in string."),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    let at = self.at;
                    self.at += 2;
                    out.push(match self.s.get(at + 1) {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => self.unicode(at)?,
                        _ => return Err(invalid("Invalid escape character in string.", at)),
                    });
                }
                Some(_) => return self.err("Invalid encoding in string."),
            }
        }
    }

    fn unicode(&mut self, at: usize) -> Result<char> {
        let hex4 = |p: &mut Self| {
            let h = p.s.get(p.at..p.at + 4).filter(|h| h.iter().all(u8::is_ascii_hexdigit));
            let h = h.ok_or_else(|| invalid("Incorrect hex digit after \\u escape in string.", at))?;
            p.at += 4;
            Ok::<u32, Error>(h.iter().fold(0, |v, &d| v * 16 + (d as char).to_digit(16).unwrap_or(0)))
        };
        let a = hex4(self)?;
        let bad = || invalid("The surrogate pair in string is invalid.", at);
        let c = if (0xd800..0xdc00).contains(&a) {
            if self.s.get(self.at..self.at + 2) != Some(b"\\u") {
                return Err(bad());
            }
            self.at += 2;
            let b = hex4(self)?;
            if !(0xdc00..0xe000).contains(&b) {
                return Err(bad());
            }
            0x10000 + ((a - 0xd800) << 10) + (b - 0xdc00)
        } else {
            a
        };
        char::from_u32(c).ok_or_else(bad)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_binary_round_trip() {
        for (s, want) in [
            (r#"{"b":1,"aa":[1,2.0,"x\n"],"a":null,"b":2}"#, r#"{"a": null, "b": 2, "aa": [1, 2.0, "x\n"]}"#),
            ("[]", "[]"),
            ("18446744073709551615", "18446744073709551615"),
            (r#""\ud83d\ude00""#, "\"😀\""),
        ] {
            let j = Json::parse(s).unwrap();
            assert_eq!(j.to_string(), want);
            let mut b = Vec::new();
            j.encode(&mut b);
            assert_eq!(Json::decode(&b).unwrap().to_string(), want);
            for cut in 0..b.len() {
                assert!(Json::decode(&b[..cut]).is_none());
            }
        }
    }

    #[test]
    fn broken_text_says_where() {
        for (s, what, at) in [("", "The document is empty.", 0), ("{a}", "Missing a name for object member.", 1), ("[1 2]", "Missing a comma or ']' after an array element.", 3), ("1 x", "The document root must not be followed by other values.", 2)] {
            assert_eq!(Json::parse(s).unwrap_err().message, format!("Invalid JSON text: \"{what}\" at position {at}."));
        }
        assert_eq!(Json::parse(&"[".repeat(5000)).unwrap_err().code, 3157);
    }
}
