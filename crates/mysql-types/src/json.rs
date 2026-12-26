//! JSON documents: text in and out, MySQL's order, and a binary form for rows.

use crate::decimal::Decimal;
use crate::error::{Error, Result};
use crate::temporal::{DateTime, Time};
use crate::value::real_text;
use bytes::Bytes;
use std::cmp::Ordering;
use std::fmt;

/// How deep documents may nest.
pub const MAX_DEPTH: usize = 100;

/// A JSON value. Besides JSON's own it holds SQL's dates, decimals and bytes, as MySQL's does.
#[derive(Clone, Debug)]
pub enum Json {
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
    Opaque(u8, Bytes),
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
        let mut out: Vec<(Box<str>, Json)> = Vec::with_capacity(members.len());
        for m in members {
            match out.last_mut() {
                Some(last) if last.0 == m.0 => *last = m,
                _ => out.push(m),
            }
        }
        Json::Object(out)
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
        let mut p = Parser { s: s.as_bytes(), at: 0 };
        p.space();
        if p.at == s.len() {
            return Err(invalid("The document is empty.", p.at));
        }
        let v = p.value(1)?;
        p.space();
        if p.at < s.len() {
            return Err(invalid("The document root must not be followed by other values.", p.at));
        }
        Ok(v)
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
        let mut at = b;
        let v = Json::decode_from(&mut at, 0)?;
        at.is_empty().then_some(v)
    }

    fn decode_from(b: &mut &[u8], depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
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
            7 => Json::String(std::str::from_utf8(take_bytes(b)?).ok()?.into()),
            8 => {
                let n = take_len(b)?;
                let mut a = Vec::with_capacity(n.min(b.len()));
                for _ in 0..n {
                    a.push(Json::decode_from(b, depth + 1)?);
                }
                Json::Array(a)
            }
            9 => {
                let n = take_len(b)?;
                let mut m = Vec::with_capacity(n.min(b.len() / 2));
                for _ in 0..n {
                    let k = std::str::from_utf8(take_bytes(b)?).ok()?.into();
                    m.push((k, Json::decode_from(b, depth + 1)?));
                }
                Json::Object(m)
            }
            10 => Json::Date(unpack_datetime(u64::from_le_bytes(eight(b)?))),
            11 => Json::Time(Time(i64::from_le_bytes(eight(b)?))),
            12 => Json::DateTime(unpack_datetime(u64::from_le_bytes(eight(b)?))),
            13 => {
                let t = take(b, 1)?[0];
                Json::Opaque(t, Bytes::copy_from_slice(take_bytes(b)?))
            }
            _ => return None,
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

    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_DEPTH {
            return Err(Error::new(3157, "The JSON document exceeds the maximum depth."));
        }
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
                    a.push(self.value(depth + 1)?);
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
                    m.push((k.into(), self.value(depth + 1)?));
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
