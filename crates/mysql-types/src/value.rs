//! A value, and its text.

use crate::decimal::Decimal;
use crate::json::Doc;
use crate::temporal::{DateTime, Time};
use crate::types::{Kind, NOT_FIXED, Type};
use bytes::Bytes;
use std::sync::Arc;

/// A value of some [`Type`], which decides the variant:
///
/// | type | variant |
/// | --- | --- |
/// | signed integers | `Int` |
/// | unsigned integers, BIT, YEAR, ENUM (its number, 0 for the empty error value), SET (its bits) | `UInt` |
/// | FLOAT (already rounded to one), DOUBLE | `Real` |
/// | DECIMAL; a computed one may carry more digits than the type's scale | `Decimal` |
/// | DATE (its time is zero), DATETIME | `DateTime` |
/// | TIMESTAMP: microseconds since 1970 in UTC, 0 for the zero date | `Timestamp` |
/// | TIME | `Time` |
/// | CHAR to LONGTEXT, their binary twins, GEOMETRY | `Bytes`, in the type's character set |
/// | JSON | `Json` |
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Int(i64),
    UInt(u64),
    Real(f64),
    Decimal(Decimal),
    DateTime(DateTime),
    Timestamp(i64),
    Time(Time),
    Bytes(Bytes),
    Json(Arc<Doc>),
}

pub type Row = Vec<Value>;

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn bytes(b: impl Into<Bytes>) -> Value {
        Value::Bytes(b.into())
    }

    pub fn str(s: &str) -> Value {
        Value::Bytes(Bytes::copy_from_slice(s.as_bytes()))
    }

    /// The same, in a buffer of its own size: what is a part of a buffer keeps all of it. For whatever
    /// is kept for longer than its statement: nothing of the statement's memory is held on to.
    pub fn own(self) -> Value {
        match self {
            Value::Bytes(b) => Value::Bytes(Bytes::copy_from_slice(&b)),
            Value::Json(d) if d.is_held() => Value::Json(Arc::new(Doc::unheld(d))),
            v => v,
        }
    }

    pub fn bool(b: bool) -> Value {
        Value::Int(b as i64)
    }

    /// Whether it is a value of this type, by the table above. NULL is one of every type.
    pub fn is_of(&self, t: &Type) -> bool {
        match self {
            Value::Null => true,
            Value::Int(_) => t.is_integer() && !t.unsigned,
            Value::UInt(_) => t.is_integer() && t.unsigned || matches!(t.kind, Kind::Enum | Kind::Set),
            Value::Real(_) => t.is_real(),
            Value::Decimal(_) => t.kind == Kind::Decimal,
            Value::DateTime(d) => matches!(t.kind, Kind::Date | Kind::DateTime) && (t.kind != Kind::Date || d.time_part() == 0),
            Value::Timestamp(_) => t.kind == Kind::Timestamp,
            Value::Time(_) => t.kind == Kind::Time,
            Value::Bytes(_) => t.is_string() || t.kind == Kind::Geometry,
            Value::Json(_) => t.kind == Kind::Json,
        }
    }

    pub fn as_bytes(&self) -> Option<&Bytes> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// The bytes of heap it holds, about: what a query's memory limit counts.
    pub fn heap_size(&self) -> usize {
        match self {
            Value::Bytes(b) => b.len(),
            Value::Json(j) => j.heap_size(),
            _ => 0,
        }
    }
}

/// A part of `b`, copied if it is the smaller half: a part keeps all of the buffer, which
/// [`Value::heap_size`] doesn't see.
pub fn part(b: &Bytes, range: impl std::ops::RangeBounds<usize>) -> Bytes {
    let p = b.slice(range);
    if p.len() < b.len() / 2 { Bytes::copy_from_slice(&p) } else { p }
}

/// A DOUBLE as MySQL writes it: the shortest digits that read back, with an exponent below 1e-15
/// and from 1e15 on.
pub fn real_text(v: f64) -> String {
    text_of(v, format!("{v:e}"))
}

/// The same where it becomes a text that has room for so many characters: with an exponent if it's too long without, and then with as
/// many digits as there is room for.
pub fn real_text_within(v: f64, width: usize) -> String {
    let plain = real_text(v);
    if plain.len() <= width {
        return plain;
    }
    let short = |sci: String| {
        let (m, e) = sci.split_once('e').unwrap_or((&sci, "0"));
        let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
        format!("{m}e{e}")
    };
    let all = short(format!("{v:e}"));
    match all.len().saturating_sub(width) {
        0 => all,
        over => {
            let digits = all.split('e').next().unwrap_or("").chars().filter(char::is_ascii_digit).count();
            short(format!("{v:.*e}", digits.saturating_sub(over + 1)))
        }
    }
}

/// A FLOAT: six significant digits.
pub fn float_text(v: f32) -> String {
    text_of(v as f64, format!("{v:.5e}"))
}

/// A double with so many digits after the point: its shortest digits, rounded or filled up.
pub fn fixed_text(r: f64, digits: u8) -> String {
    if let Some(Ok(d)) = Decimal::from_f64(r).map(|d| d.round(digits)) {
        return d.to_string();
    }
    // Too large for a decimal.
    let sci = format!("{r:e}");
    let (m, e) = sci.split_once('e').unwrap_or((&sci, "0"));
    let (sign, m) = m.strip_prefix('-').map_or(("", m), |m| ("-", m));
    let whole = m.replace('.', "");
    let zeros = (e.parse::<usize>().unwrap_or(0) + 1).saturating_sub(whole.len());
    let point = if digits > 0 { "." } else { "" };
    format!("{sign}{whole}{}{point}{}", "0".repeat(zeros), "0".repeat(digits as usize))
}

fn text_of(v: f64, sci: String) -> String {
    if v == 0.0 {
        return if v.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let neg = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = digits.trim_end_matches('0');
    let mut s = String::from(if neg { "-" } else { "" });
    // (One of 1e15 and more only if it has a fraction.)
    if (-15..15).contains(&exp) || exp == 15 && digits.len() > 16 {
        if exp < 0 {
            s.push_str("0.");
            s.push_str(&"0".repeat(-exp as usize - 1));
            s.push_str(digits);
        } else if digits.len() as i32 <= exp + 1 {
            s.push_str(digits);
            s.push_str(&"0".repeat((exp + 1) as usize - digits.len()));
        } else {
            let (a, b) = digits.split_at(exp as usize + 1);
            s.push_str(a);
            s.push('.');
            s.push_str(b);
        }
    } else {
        s.push_str(&digits[..1]);
        if digits.len() > 1 {
            s.push('.');
            s.push_str(&digits[1..]);
        }
        s.push_str(&format!("e{exp}"));
    }
    s
}

/// A value's text in the type's character set where it is a string, in ASCII where it isn't: what
/// a client reads in the text protocol, and what a conversion to a string starts from. `None` for
/// NULL. A TIMESTAMP is shown in `zone`.
pub fn text(v: &Value, ty: &Type, zone: &crate::zone::Zone) -> Option<Bytes> {
    let s = match v {
        Value::Null => return None,
        Value::Bytes(b) => return Some(b.clone()),
        Value::UInt(n) => match ty.kind {
            Kind::Enum => return Some(member(ty, *n)),
            Kind::Set => return Some(set_text(ty, *n)),
            Kind::Bit => return Some(bit_bytes(*n, ty.length)),
            _ if ty.zerofill => format!("{n:0w$}", w = ty.length as usize),
            _ => n.to_string(),
        },
        Value::Int(n) => n.to_string(),
        Value::Real(r) if ty.scale != NOT_FIXED => fixed_text(*r, ty.scale),
        Value::Real(r) if ty.kind == Kind::Float => float_text(*r as f32),
        Value::Real(r) => real_text(*r),
        // A quotient carries more digits than its type shows.
        Value::Decimal(d) => {
            let d = if d.scale() > ty.scale && ty.scale != NOT_FIXED { d.round(ty.scale).unwrap_or(*d) } else { *d }.to_string();
            let w = if ty.zerofill { ty.length as usize + (ty.scale > 0) as usize } else { 0 };
            format!("{d:0>w$}")
        }
        Value::DateTime(d) if ty.kind == Kind::Date => d.date_text(),
        Value::DateTime(d) => d.text(ty.scale),
        Value::Timestamp(t) => timestamp_local(*t, zone).text(ty.scale),
        Value::Time(t) => t.text(ty.scale),
        Value::Json(j) => j.to_string(),
    };
    Some(Bytes::from(s))
}

/// A TIMESTAMP's date and time in a zone; 0 is the zero date.
pub fn timestamp_local(t: i64, zone: &crate::zone::Zone) -> DateTime {
    if t == 0 { DateTime::ZERO } else { zone.to_local(t) }
}

/// A BIT's bytes, big-endian, as wide as the type.
pub fn bit_bytes(n: u64, bits: u32) -> Bytes {
    let w = bits.div_ceil(8).clamp(1, 8) as usize;
    Bytes::copy_from_slice(&n.to_be_bytes()[8 - w..])
}

/// An ENUM's text; the empty string for 0.
pub fn member(ty: &Type, n: u64) -> Bytes {
    let members = ty.members.as_deref().unwrap_or(&[]);
    match (n as usize).checked_sub(1).and_then(|i| members.get(i)) {
        Some(m) => Bytes::copy_from_slice(m),
        None => Bytes::new(),
    }
}

fn set_text(ty: &Type, bits: u64) -> Bytes {
    let mut out = Vec::new();
    for (i, m) in ty.members.as_deref().unwrap_or(&[]).iter().enumerate().take(64) {
        if bits >> i & 1 == 1 {
            if !out.is_empty() {
                ty.charset().push(',', &mut out);
            }
            out.extend_from_slice(m);
        }
    }
    Bytes::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reals_are_written_as_the_server_does() {
        for (v, s) in [(0.0, "0"), (1.0, "1"), (0.1, "0.1"), (-1.5, "-1.5"), (1e14, "100000000000000"), (1e15, "1e15"), (1.5e20, "1.5e20"), (1e-15, "0.000000000000001"), (1e-16, "1e-16"), (123456.789, "123456.789")] {
            assert_eq!(real_text(v), s);
        }
        assert_eq!(float_text(0.1), "0.1");
        assert_eq!(float_text(1234567.0), "1234570");
        assert_eq!(float_text(2.7654321), "2.76543");
        assert_eq!(real_text(1.2345678901234567e15), "1234567890123456.8");
        for (v, width, s) in [
            (-1.2345678901234567e-10, 24, "-1.2345678901234568e-10"), (-1.2345678901234567e-10, 22, "-1.234567890123457e-10"), (1.5e-10, 22, "0.00000000015"),
            (0.0000000000000012345678, 24, "0.0000000000000012345678"), (0.00000000000000123456789, 24, "1.23456789e-15"), (-0.00012345678901234567, 22, "-1.2345678901234567e-4"),
            (-1.7976931348623157e308, 22, "-1.797693134862316e308"), (-1.7976931348623157e308, 24, "-1.7976931348623157e308"), (1e15, 22, "1e15"),
        ] {
            assert_eq!(real_text_within(v, width), s);
        }
    }
}
