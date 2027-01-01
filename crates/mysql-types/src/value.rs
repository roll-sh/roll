//! A value, and its text.

use crate::decimal::Decimal;
use crate::held_text::Text;
use crate::json::Doc;
use crate::temporal::{DateTime, Time};
use crate::types::{Kind, NOT_FIXED, Type};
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
    Bytes(Text),
    Json(Arc<Doc>),
}

pub type Row = Vec<Value>;

/// Every row has as many of these as it has columns.
const _: () = assert!(size_of::<Value>() == 40);

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn bytes(b: impl Into<Text>) -> Value {
        Value::Bytes(b.into())
    }

    pub fn str(s: &str) -> Value {
        Value::Bytes(Text::copied(s.as_bytes()))
    }

    /// The same, in a buffer of its own size: what is a part of a buffer keeps all of it. For whatever
    /// is kept for longer than its statement: nothing of the statement's memory is held on to.
    pub fn own(self) -> Value {
        match self {
            Value::Bytes(b) => Value::Bytes(Text::copied(&b)),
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

    pub fn as_bytes(&self) -> Option<&Text> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// The bytes it has on the heap, about, of a value that is on its way: what it is a part of is somebody else's yet.
    pub fn heap_size(&self) -> usize {
        match self {
            Value::Bytes(b) => b.len(),
            Value::Json(j) => j.heap_size(),
            _ => 0,
        }
    }

    /// What stays for as long as it does. That is what whoever keeps it counts.
    pub fn holds(&self) -> usize {
        match self {
            Value::Bytes(b) => b.holds(),
            v => v.heap_size(),
        }
    }

    /// [`Text::leave`].
    pub fn leave(&mut self) {
        if let Value::Bytes(b) = self {
            b.leave();
        }
    }

    /// Before it is kept for longer than its row: [`Text::keep`].
    pub fn keep(&mut self) {
        if let Value::Bytes(b) = self {
            b.keep();
        }
    }
}

/// A DOUBLE as MySQL writes it: the shortest digits that read back, with an exponent below 1e-15
/// and from 1e15 on.
pub fn real_text(v: f64) -> String {
    text_of(v, shortest(v))
}

/// `1.5e-7`: the shortest digits that read back. Of two such texts that are equally near, MySQL has the one whose last digit is even.
pub(crate) fn shortest(v: f64) -> String {
    let text = format!("{v:e}");
    let Some((at, exp)) = text.split_once('e').and_then(|(m, e)| Some((m.len(), e.parse::<i32>().ok()?))) else { return text };
    let last = text.as_bytes()[at - 1];
    if v == 0.0 || last % 2 == 0 {
        return text;
    }
    // v is `odd * 2^by`. In the middle it is an odd number of halves of the last digit's place, 10^place. (Only a fraction can be: beside
    // a whole number that large the next doubles are nearer than such a text.)
    let place = exp + 1 - text[..at].bytes().filter(u8::is_ascii_digit).count() as i32;
    let bits = v.to_bits();
    let (field, fraction) = ((bits >> 52 & 0x7ff) as i32, bits & ((1 << 52) - 1));
    let whole = if field == 0 { fraction } else { fraction | 1 << 52 };
    let by = field.max(1) - 1075 + whole.trailing_zeros() as i32;
    if by != place - 1 {
        return text;
    }
    // (Below a power of two only half as much reads back as it.)
    let even = format!("{}{}{}", &text[..at - 1], (last - 1) as char, &text[at..]);
    if even.parse() == Ok(v) { even } else { text }
}

/// The same where it becomes a text that has room for so many characters. If the plain form is longer it's written with an exponent, or
/// plainly with fewer digits, whichever has room for more of them. One that doesn't fit at all is as [`real_text`] writes it.
/// (What 8.4.13 wrote of 168 numbers into columns of 1 to 26 characters. Not the same: next to a power of ten 0.0001 may be 1e-4,
/// and 0.1 has no text of two characters, where MySQL stores a 0.)
pub fn real_text_within(v: f64, width: usize) -> String {
    let plain = real_text(v);
    if plain.len() <= width || !v.is_finite() { plain } else { fitted(v, width).unwrap_or(plain) }
}

fn fitted(v: f64, width: usize) -> Option<String> {
    let sign = if v < 0.0 { "-" } else { "" };
    let room = width.checked_sub(sign.len())? as i32;
    let (digits, exp) = digits_of(&shortest(v.abs()));
    let all = digits.len() as i32;
    let with_exponent = room - format!("e{exp}").len() as i32 - (all > 1) as i32;
    let plainly = match exp {
        -15..0 => room - 1 + exp,
        0..15 if room >= exp + 3 => room - 1,
        0..15 if room > exp => exp + 1,
        _ => 0,
    };
    let rounded = |n: i32| digits_of(&format!("{:.*e}", n.min(all) as usize - 1, v.abs()));
    let fits = |s: String| (s.len() as i32 <= room).then(|| format!("{sign}{s}"));
    if plainly > 0 && plainly.min(all) >= with_exponent.min(all) {
        let (d, e) = rounded(plainly);
        return fits(plain_form(&d, e)).or_else(|| fits(exponent_form(&d, e)));
    }
    // (With no room for a point, only what is one digit.)
    let (d, e) = rounded(if with_exponent > 0 { with_exponent } else { 2 });
    if with_exponent > 0 || d.len() == 1 { fits(exponent_form(&d, e)) } else { None }
}

/// `1.230e-7`: its digits without zeros at the end, and the exponent.
fn digits_of(sci: &str) -> (String, i32) {
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let kept = digits.trim_end_matches('0').len().max(1);
    (digits[..kept].into(), exp.parse().unwrap_or(0))
}

fn plain_form(digits: &str, exp: i32) -> String {
    match exp {
        ..0 => format!("0.{}{digits}", "0".repeat(-exp as usize - 1)),
        _ if digits.len() as i32 <= exp + 1 => format!("{digits}{}", "0".repeat((exp + 1) as usize - digits.len())),
        _ => format!("{}.{}", &digits[..exp as usize + 1], &digits[exp as usize + 1..]),
    }
}

fn exponent_form(digits: &str, exp: i32) -> String {
    let (first, rest) = digits.split_at(1);
    if rest.is_empty() { format!("{first}e{exp}") } else { format!("{first}.{rest}e{exp}") }
}

/// A FLOAT: six significant digits.
pub fn float_text(v: f32) -> String {
    text_of(v as f64, format!("{v:.5e}"))
}

/// A double with so many digits after the point: its shortest digits, filled up, or rounded as what it is exactly, a half to the even
/// digit. Without any, one that is rounded to nothing is `0.`, or `-0.`.
pub fn fixed_text(r: f64, digits: u8) -> String {
    if let Some(d) = Decimal::from_f64(r) {
        if d.scale() > digits {
            let out = format!("{r:.0$}", digits as usize);
            return if matches!(&*out, "0" | "-0") { out + "." } else { out };
        }
        if let Ok(d) = d.round(digits) {
            return d.to_string();
        }
    }
    // Too large for a decimal.
    let sci = shortest(r);
    let (m, e) = sci.split_once('e').unwrap_or((&sci, "0"));
    let (sign, m) = m.strip_prefix('-').map_or(("", m), |m| ("-", m));
    let whole = m.replace('.', "");
    let zeros = (e.parse::<usize>().unwrap_or(0) + 1).saturating_sub(whole.len());
    let point = if digits > 0 { "." } else { "" };
    format!("{sign}{whole}{}{point}{}", "0".repeat(zeros), "0".repeat(digits as usize))
}

fn text_of(v: f64, sci: String) -> String {
    let sign = if v.is_sign_negative() { "-" } else { "" };
    if v == 0.0 {
        return format!("{sign}0");
    }
    let (digits, exp) = digits_of(&sci);
    // (One of 1e15 and more plainly only if it has a fraction.)
    let is_plain = (-15..15).contains(&exp) || exp == 15 && digits.len() > 16;
    format!("{sign}{}", if is_plain { plain_form(&digits, exp) } else { exponent_form(&digits, exp) })
}

/// A value's text in the type's character set where it is a string, in ASCII where it isn't: what
/// a client reads in the text protocol, and what a conversion to a string starts from. `None` for
/// NULL. A TIMESTAMP is shown in `zone`.
pub fn text(v: &Value, ty: &Type, zone: &crate::zone::Zone) -> Option<Text> {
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
        // (In a variable that was a text, or had no value yet, when its statement began.)
        Value::Real(r) if ty.is_string() => real_text_within(*r, 22),
        Value::Decimal(d) if ty.is_string() => d.to_string(),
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
    Some(s.into())
}

/// A TIMESTAMP's date and time in a zone; 0 is the zero date.
pub fn timestamp_local(t: i64, zone: &crate::zone::Zone) -> DateTime {
    if t == 0 { DateTime::ZERO } else { zone.to_local(t) }
}

/// A BIT's bytes, big-endian, as wide as the type.
pub fn bit_bytes(n: u64, bits: u32) -> Text {
    let w = bits.div_ceil(8).clamp(1, 8) as usize;
    Text::copied(&n.to_be_bytes()[8 - w..])
}

/// An ENUM's text; the empty string for 0.
pub fn member(ty: &Type, n: u64) -> Text {
    let members = ty.members.as_deref().unwrap_or(&[]);
    match (n as usize).checked_sub(1).and_then(|i| members.get(i)) {
        Some(m) => Text::copied(m),
        None => Text::default(),
    }
}

fn set_text(ty: &Type, bits: u64) -> Text {
    let mut out = Vec::new();
    for (i, m) in ty.members.as_deref().unwrap_or(&[]).iter().enumerate().take(64) {
        if bits >> i & 1 == 1 {
            if !out.is_empty() {
                ty.charset().push(',', &mut out);
            }
            out.extend_from_slice(m);
        }
    }
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reals_are_written_as_the_server_does() {
        for (v, s) in [(0.0, "0"), (1.0, "1"), (0.1, "0.1"), (-1.5, "-1.5"), (1e14, "100000000000000"), (1e15, "1e15"), (1.5e20, "1.5e20"), (1e-15, "0.000000000000001"), (1e-16, "1e-16"), (123456.789, "123456.789")] {
            assert_eq!(real_text(v), s);
        }
        // In the middle of two: the even one, up or down.
        for (v, s) in [
            (4208670871.0 + 0.23828125, "4208670871.2382812"), (-4210173645.0 - 0.23828125, "-4210173645.2382812"),
            (2248906765.0 + 0.58984375, "2248906765.5898438"), (2221831358595051.0 + 0.75, "2221831358595051.8"), (1227114214673988.0 + 0.25, "1227114214673988.2"),
        ] {
            assert_eq!(real_text(v), s);
        }
        assert_eq!(float_text(0.1), "0.1");
        assert_eq!(float_text(1234567.0), "1234570");
        assert_eq!(float_text(2.7654321), "2.76543");
        assert_eq!(real_text(1.2345678901234567e15), "1234567890123456.8");
        for (v, width, s) in [
            (-1.2345678901234567e-10, 24, "-1.2345678901234568e-10"), (-1.2345678901234567e-10, 22, "-1.234567890123457e-10"), (1.5e-10, 22, "0.00000000015"),
            (0.0000000000000012345678, 24, "0.0000000000000012345678"), (0.00000000000000123456789, 24, "1.23456789e-15"), (-0.00012345678901234567, 22, "-1.2345678901234567e-4"),
            (0.1f32 as f64, 10, "0.1"), (0.1f32 as f64, 12, "0.1000000015"), (0.12345678901234567, 10, "0.12345679"), (-0.00012345678901234567, 10, "-1.2346e-4"),
            (1234567890123456.8, 10, "1.23457e15"), (12345.678901234567, 5, "12346"), (12345.678901234567, 4, "1e4"), (99999.99999999999, 5, "1e5"),
            (999999.5, 3, "1e6"), (19.99f32 as f64, 5, "19.99"), (0.30000000000000004, 10, "0.3"), (123456789.0, 3, "123456789"),
            (-1.7976931348623157e308, 22, "-1.797693134862316e308"), (-1.7976931348623157e308, 24, "-1.7976931348623157e308"), (1e15, 22, "1e15"),
        ] {
            assert_eq!(real_text_within(v, width), s);
        }
    }
}
