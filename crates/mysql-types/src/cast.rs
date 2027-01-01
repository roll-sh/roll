//! Conversions: what an expression does to its arguments, `CAST`, and storing into a column.
//!
//! Reading (`to_*`) never fails for a bad value: it warns and takes what it can, as MySQL does.
//! `store` is an assignment: `sql_mode` and [`Env::writing`] decide between an error and a warning.

use crate::collation::Collation;
use crate::decimal::Decimal;
use crate::env::Env;
use crate::error::{Error, Level, Result};
use crate::json::{Doc, Json};
use crate::temporal::{self, DateTime, MAX_TIME, MICROS, Time, days_in_month};
use crate::types::{Kind, NOT_FIXED, Type};
use crate::held_text::Text;
use crate::value::{Value, float_text, real_text_within, text, timestamp_local};
use std::borrow::Cow;
use std::sync::Arc;

/// A string's characters as a message shows them.
pub fn shown(b: &[u8], t: &Type) -> String {
    // (128 characters take 512 bytes at most, and it may be a long text.)
    let b = &b[..b.len().min(1024)];
    let s = t.charset().decode_lossy(b);
    let mut s: String = if t.is_binary() { b.iter().map(|&x| if (32..127).contains(&x) { (x as char).to_string() } else { format!("\\x{x:02X}") }).collect() } else { s.into_owned() };
    if s.chars().count() > 128 {
        s = s.chars().take(128).collect();
    }
    s
}

/// A string's bytes as ASCII, to read numbers and dates from.
fn ascii<'a>(b: &'a [u8], t: &Type) -> Cow<'a, [u8]> {
    if t.charset().is_ascii_based() { Cow::Borrowed(b) } else { Cow::Owned(t.charset().iter(b).map(|c| if c.is_ascii() { c as u8 } else { 0xff }).collect()) }
}

fn trim(b: &[u8]) -> &[u8] {
    b.trim_ascii()
}

/// The length of the number at the start of `s` (which has no leading space).
fn number_len(s: &[u8]) -> usize {
    let digits = |from: usize| s[from.min(s.len())..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut i = matches!(s.first(), Some(b'+' | b'-')) as usize;
    let whole = digits(i);
    i += whole;
    let mut frac = 0;
    if s.get(i) == Some(&b'.') {
        frac = digits(i + 1);
        if whole + frac > 0 {
            i += 1 + frac;
        }
    }
    if whole + frac == 0 {
        return 0;
    }
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let sign = matches!(s.get(i + 1), Some(b'+' | b'-')) as usize;
        let n = digits(i + 1 + sign);
        if n > 0 {
            i += 1 + sign + n;
        }
    }
    i
}

/// The double at the start of a text, and whether that is all of the text. Of one that is too large for any it's the largest,
/// and that isn't all of it.
pub fn parse_real(b: &[u8]) -> (f64, bool) {
    let (v, all) = parse_any_real(b);
    if v.is_infinite() { (f64::MAX.copysign(v), false) } else { (v, all) }
}

/// The same, infinite where it is too large.
fn parse_any_real(b: &[u8]) -> (f64, bool) {
    let s = b.trim_ascii_start();
    let n = number_len(s);
    let v = std::str::from_utf8(&s[..n]).ok().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
    (v, n > 0 && trim(&s[n..]).is_empty())
}

/// The integer at the start of a text (its digits only: `1.9` is 1), and whether all was read.
/// Past 64 bits it is the nearest end, and not all was read.
fn parse_int(b: &[u8]) -> (i128, bool) {
    let s = b.trim_ascii_start();
    let sign = matches!(s.first(), Some(b'+' | b'-')) as usize;
    let n = s[sign..].iter().take_while(|c| c.is_ascii_digit()).count();
    let v = s[sign..sign + n].iter().fold(0i128, |v, c| (v * 10 + (c - b'0') as i128).min(1 << 100));
    let v = if s.first() == Some(&b'-') { -v } else { v };
    let clamped = v.clamp(i64::MIN as i128, u64::MAX as i128);
    (clamped, n > 0 && v == clamped && trim(&s[sign + n..]).is_empty())
}

fn incorrect(env: &mut Env, what: &str, b: &[u8], t: &Type) -> Result<()> {
    let s = shown(b, t);
    env.strict(1292, format!("Truncated incorrect {what} value: '{s}'"))
}

/// What a user variable has now, for a statement that began when it was a `ty`: an integer is what the text begins with or the number
/// rounded, whatever it says, and a text is the number's own. (A variable has integers, exact numbers, doubles and texts only.)
pub fn as_begun(v: Value, ty: &Type, env: &mut Env) -> Result<Value> {
    let is = |v: &Value| match v {
        Value::Int(_) => Type::int(Kind::BigInt, false),
        Value::UInt(_) => Type::int(Kind::BigInt, true),
        Value::Decimal(d) => Type::decimal(65, d.scale()),
        Value::Real(_) => Type::double(),
        _ => Type { kind: Kind::LongText, ..Type::varchar(0, if ty.is_string() { ty.collation } else { Collation::UTF8MB4_BIN }) },
    };
    let its = is(&v);
    Ok(match (&v, ty.kind) {
        (Value::Null, _) => v,
        _ if ty.is_integer() => {
            let n = match &v {
                // (An exact number past BIGINT is an error, for an unsigned one too.)
                Value::Decimal(d) if d.abs() > Decimal::from(i64::MAX) => {
                    env.strict(1292, format!("Truncated incorrect DECIMAL value: '{d}'"))?;
                    if d.is_negative() { i64::MIN as i128 } else { i64::MAX as i128 }
                }
                Value::Bytes(b) => parse_int(b).0,
                // (Cut, and no larger than a BIGINT: rounded it would be another one.)
                Value::Real(r) => *r as i64 as i128,
                v => to_i128(v, &its, env)?,
            };
            // (One that is too large is the end of its type, but a BIGINT UNSIGNED is taken bit by bit, and a text that says one.)
            let most = if ty.unsigned || matches!(v, Value::UInt(_) | Value::Bytes(_)) { u64::MAX as i128 } else { i64::MAX as i128 };
            let n = n.clamp(i64::MIN as i128, most);
            if ty.unsigned { Value::UInt(n as u64) } else { Value::Int(n as i64) }
        }
        (Value::Bytes(b), Kind::Decimal) => match Decimal::parse_clamped(b.trim_ascii()) {
            Some((d, read, _)) if read > 0 => Value::Decimal(d),
            _ => {
                env.strict(1366, "Incorrect DECIMAL value: '0' for column '' at row -1")?;
                Value::Decimal(Decimal::ZERO)
            }
        },
        (_, Kind::Decimal) => Value::Decimal(to_decimal(&v, &its, env)?),
        _ if ty.is_real() => Value::Real(to_f64(&v, &its, env)?),
        (Value::Bytes(_), _) => v,
        // (A double in the 15 digits that a text's calculation has.)
        _ if ty.is_string() => Value::Bytes(text(&v, ty, &env.zone).unwrap_or_default()),
        _ => v,
    })
}

/// The number an `x'…'` literal's last eight bytes are.
fn literal_number(b: &[u8]) -> u64 {
    b[b.len().saturating_sub(8)..].iter().fold(0, |n, x| n << 8 | *x as u64)
}

/// The number that a date's or a time's text is: its digits.
fn undated(b: &[u8]) -> Value {
    let marks = |(at, c): &(usize, u8)| !(matches!(c, b':' | b' ') || *c == b'-' && *at > 0);
    Value::bytes(b.iter().copied().enumerate().filter(marks).map(|x| x.1).collect::<Vec<u8>>())
}

/// A number as the arithmetic of doubles sees it. NULL is 0: ask [`Value::is_null`] first.
pub fn to_f64(v: &Value, t: &Type, env: &mut Env) -> Result<f64> {
    Ok(match v {
        Value::Null => 0.0,
        Value::Int(n) => *n as f64,
        Value::UInt(n) if matches!(t.kind, Kind::Enum | Kind::Set) => *n as f64,
        Value::UInt(n) => *n as f64,
        Value::Real(r) => *r,
        Value::Decimal(d) => d.to_f64(),
        Value::DateTime(_) | Value::Timestamp(_) | Value::Time(_) => to_decimal(v, t, env)?.to_f64(),
        Value::Bytes(b) if t.literal_bits => literal_number(b) as f64,
        Value::Bytes(b) if t.dated => return to_f64(&undated(b), &Type { dated: false, ..t.clone() }, env),
        Value::Bytes(b) => {
            let (r, all) = parse_real(&ascii(b, t));
            if !all && !b.is_empty() && !t.loose {
                incorrect(env, "DOUBLE", b, t)?;
            }
            r
        }
        Value::Json(j) => match &***j {
            Json::Bool(b) => *b as u8 as f64,
            Json::String(s) => {
                let (r, all) = parse_real(s.as_bytes());
                if !all {
                    env.strict(3156, "Invalid JSON value for CAST to DOUBLE from column json at row 1")?;
                }
                r
            }
            j => match j.number() {
                Some(n) => n.as_f64(),
                None => {
                    env.strict(3156, "Invalid JSON value for CAST to DOUBLE from column json at row 1")?;
                    0.0
                }
            },
        },
    })
}

pub fn to_decimal(v: &Value, t: &Type, env: &mut Env) -> Result<Decimal> {
    Ok(match v {
        Value::Null => Decimal::ZERO,
        Value::Int(n) => (*n).into(),
        Value::UInt(n) => (*n).into(),
        Value::Decimal(d) => *d,
        Value::Real(r) => Decimal::from_f64(*r).unwrap_or_else(|| if *r < 0.0 { -Decimal::max(65, 0) } else { Decimal::max(65, 0) }),
        Value::DateTime(d) if t.kind == Kind::Date => d.date_number().into(),
        Value::DateTime(_) | Value::Timestamp(_) => {
            let d = local(v, env);
            Decimal::from_i128(d.number() as i128 * MICROS as i128 + d.micros as i128, 6).truncate(t.scale).unwrap_or(Decimal::ZERO)
        }
        Value::Time(x) => {
            let us = (x.0 % MICROS) as i128;
            Decimal::from_i128(x.number() as i128 * MICROS as i128 + us, 6).truncate(t.scale).unwrap_or(Decimal::ZERO)
        }
        Value::Bytes(b) if t.literal_bits => literal_number(b).into(),
        Value::Bytes(b) if t.dated => return to_decimal(&undated(b), &Type { dated: false, ..t.clone() }, env),
        Value::Bytes(b) => {
            let a = ascii(b, t);
            let s = a.trim_ascii_start();
            let (d, n) = match Decimal::parse_clamped(s) {
                Some((d, n, over)) => (d, if over { 0 } else { n }),
                None => (Decimal::ZERO, 0),
            };
            if n == 0 || !trim(&s[n..]).is_empty() {
                incorrect(env, "DECIMAL", b, t)?;
            }
            d
        }
        Value::Json(j) => match &***j {
            Json::Bool(b) => (*b as i64).into(),
            Json::Int(n) => (*n).into(),
            Json::UInt(n) => (*n).into(),
            Json::Decimal(d) => *d,
            Json::Double(r) => Decimal::from_f64(*r).unwrap_or(Decimal::ZERO),
            Json::String(s) => to_decimal(&Value::str(s), &Type::varchar(0, Collation::DEFAULT), env)?,
            _ => {
                env.strict(3156, "Invalid JSON value for CAST to DECIMAL from column json at row 1")?;
                Decimal::ZERO
            }
        },
    })
}

/// A whole number between the ends of BIGINT and BIGINT UNSIGNED. Fractions round (doubles to the
/// even one, decimals away from zero); a text gives its leading digits.
pub fn to_i128(v: &Value, t: &Type, env: &mut Env) -> Result<i128> {
    Ok(match v {
        Value::Null => 0,
        Value::Int(n) => *n as i128,
        Value::UInt(n) => *n as i128,
        // Past BIGINT's ends a double is its end, without a word.
        Value::Real(r) => (r.round_ties_even() as i128).clamp(i64::MIN as i128, i64::MAX as i128),
        // A time is rounded as a time is: 23:59:59.5 is 240000, and not 235960.
        Value::Time(x) => x.round(0, env.mode.time_truncate_fractional).number() as i128,
        Value::DateTime(d) if t.kind == Kind::Date => d.date_number() as i128,
        Value::DateTime(_) | Value::Timestamp(_) => match local(v, env).round(0, env.mode.time_truncate_fractional) {
            Some(d) => d.number() as i128,
            None => {
                past_9999(env)?;
                0
            }
        },
        Value::Decimal(_) => {
            let d = to_decimal(v, t, env)?;
            let n = d.to_i128().unwrap_or(if d.is_negative() { i128::MIN } else { i128::MAX });
            let c = n.clamp(i64::MIN as i128, u64::MAX as i128);
            if c != n {
                env.strict(1292, format!("Truncated incorrect DECIMAL value: '{d}'"))?;
            }
            c
        }
        Value::Bytes(b) if t.literal_bits => literal_number(b) as i128,
        Value::Bytes(b) if t.dated => return to_i128(&undated(b), &Type { dated: false, ..t.clone() }, env),
        Value::Bytes(b) => {
            let (n, all) = parse_int(&ascii(b, t));
            if !all {
                incorrect(env, "INTEGER", b, t)?;
            }
            n
        }
        Value::Json(j) => match &***j {
            Json::Bool(b) => *b as i128,
            Json::Int(n) => *n as i128,
            Json::UInt(n) => *n as i128,
            Json::Double(r) => to_i128(&Value::Real(*r), &Type::double(), env)?,
            Json::Decimal(d) => to_i128(&Value::Decimal(*d), &Type::decimal(65, d.scale()), env)?,
            Json::String(s) => to_i128(&Value::str(s), &Type::varchar(0, Collation::DEFAULT), env)?,
            _ => {
                env.strict(3156, "Invalid JSON value for CAST to INTEGER from column json at row 1")?;
                0
            }
        },
    })
}

/// The 64 bits `&`, `|` and their like work on.
pub fn to_bits(v: &Value, t: &Type, env: &mut Env) -> Result<u64> {
    let n = to_i128(v, t, env)?;
    // A decimal goes through BIGINT.
    Ok(if matches!(v, Value::Decimal(_)) { n.min(i64::MAX as i128) as u64 } else { n as u64 })
}

/// As a signed argument of a function (a position, a count): clamped to BIGINT.
pub fn to_i64(v: &Value, t: &Type, env: &mut Env) -> Result<i64> {
    Ok(to_i128(v, t, env)?.min(i64::MAX as i128) as i64)
}

/// A condition: NULL is `None`.
pub fn to_bool(v: &Value, t: &Type, env: &mut Env) -> Result<Option<bool>> {
    Ok(Some(match v {
        Value::Null => return Ok(None),
        Value::Int(n) => *n != 0,
        Value::UInt(n) => *n != 0,
        Value::Real(r) => *r != 0.0,
        Value::Decimal(d) => !d.is_zero(),
        Value::DateTime(d) => !d.is_zero(),
        Value::Timestamp(x) => *x != 0,
        Value::Time(x) => x.0 != 0,
        Value::Json(_) | Value::Bytes(_) => to_f64(v, t, env)? != 0.0,
    }))
}

/// How long the text of a number with an exponent may be before it's written with one: a column's, or a calculated one's.
pub fn real_width(t: &Type) -> usize {
    match t.length {
        n if t.loose => n as usize,
        _ if t.calculated => 22,
        _ if t.kind == Kind::Float => 12,
        22 => 24,
        _ => 22,
    }
}

/// A value's text in its own character set (`collation_connection`'s for what isn't a string).
/// NULL is empty.
pub fn to_text(v: &Value, t: &Type, env: &Env) -> Text {
    let b = match v {
        Value::Real(r) if t.is_real() && t.scale == NOT_FIXED => {
            let shown = if t.kind == Kind::Float && !t.loose && !t.calculated { float_text(*r as f32).parse().unwrap_or(*r) } else { *r };
            Text::from(real_text_within(shown, real_width(t)))
        }
        _ => text(v, t, &env.zone).unwrap_or_default(),
    };
    let ascii = !(t.is_string() || matches!(t.kind, Kind::Enum | Kind::Set | Kind::Geometry | Kind::Bit));
    let cs = env.collation.charset();
    if !ascii {
        return b;
    }
    if t.kind != Kind::Json && !cs.is_ascii_based() {
        return crate::charset::Charset::Utf8mb4.convert(&b, cs).0.into();
    }
    b
}

/// [`to_text`] for whatever goes on with the text: a document's is taken from the statement's memory.
pub fn text_of(v: &Value, t: &Type, env: &mut Env) -> Result<Text> {
    let Value::Json(j) = v else { return Ok(to_text(v, t, env)) };
    let (s, held) = j.text(&mut env.work)?;
    env.work.keep(s.into(), held)
}

/// `b` in another character set, and whether something was lost.
fn converted(b: &[u8], from: crate::charset::Charset, to: crate::charset::Charset, env: &mut Env) -> Result<(Text, bool)> {
    env.work.before(b.len())?;
    let held = env.work.take(from.size_in(b, to))?;
    let (out, lost) = from.convert(b, to);
    Ok((env.work.keep(out.into(), held)?, lost))
}

/// Text of a character set in UTF-8, with what a copy takes of the statement's memory.
pub fn in_utf8<'a>(b: &'a [u8], cs: crate::charset::Charset, env: &Env) -> Result<Utf8<'a>> {
    // Of a character set that isn't UTF-8 a byte is three at most, as a byte that is no text is.
    let copied = b.len() >= crate::work::LARGE && if cs.is_ascii_based() { !b.is_ascii() && std::str::from_utf8(b).is_err() } else { true };
    let held = env.work.take(if copied { b.len() * 3 } else { 0 })?;
    Ok(Utf8 { text: if cs == crate::charset::Charset::Binary { String::from_utf8_lossy(b) } else { cs.decode_lossy(b) }, _held: held })
}

pub struct Utf8<'a> {
    text: std::borrow::Cow<'a, str>,
    _held: crate::work::Held,
}

impl std::ops::Deref for Utf8<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// The collation [`to_text`]'s result has.
pub fn text_collation(t: &Type, env: &Env) -> Collation {
    match t.kind {
        _ if t.is_string() || matches!(t.kind, Kind::Enum | Kind::Set | Kind::Geometry) => t.collation,
        Kind::Bit => Collation::BINARY,
        Kind::Json => Collation::UTF8MB4_BIN,
        _ => env.collation,
    }
}

/// A value's text in `c`'s character set. 3854 when it can't hold a character.
pub fn to_collation(v: &Value, t: &Type, c: Collation, env: &mut Env) -> Result<Text> {
    let b = text_of(v, t, env)?;
    let from = text_collation(t, env).charset();
    let to = c.charset();
    if from == to || to == crate::charset::Charset::Binary || from.is_ascii_based() && to.is_ascii_based() && b.is_ascii() {
        return Ok(b);
    }
    let (out, lost) = converted(&b, from, to, env)?;
    if lost {
        return Err(Error::new(3854, format!("Cannot convert string '{}' from {} to {}", hex_shown(&b), from.name(), to.name())));
    }
    Ok(out)
}

/// Up to six bytes as messages show those that aren't text: `\xE9a`.
fn hex_shown(b: &[u8]) -> String {
    let mut s: String = b.iter().take(6).map(|&x| if (32..127).contains(&x) { (x as char).to_string() } else { format!("\\x{x:02X}") }).collect();
    if b.len() > 6 {
        s.push_str("...");
    }
    s
}

fn local(v: &Value, env: &Env) -> DateTime {
    match v {
        Value::DateTime(d) => *d,
        Value::Timestamp(t) => timestamp_local(*t, &env.zone),
        _ => DateTime::ZERO,
    }
}

/// A fraction of a second that rounds up to the year 10000.
fn past_9999(env: &mut Env) -> Result<()> {
    env.strict(1441, "Datetime function: datetime field overflow")
}

/// Whether `sql_mode` lets a date be: zero parts, and days a month hasn't got.
fn allowed(d: &DateTime, env: &Env) -> bool {
    if d.is_zero_date() {
        return !env.mode.no_zero_date;
    }
    if d.has_zero_part() {
        return !env.mode.no_zero_in_date && d.month <= 12 && d.day <= 31;
    }
    d.day as u32 <= if env.mode.allow_invalid_dates { 31 } else { days_in_month(d.year as u32, d.month as u32) }
}

/// The date and time a value means. `None` with a warning when it means none.
pub fn to_datetime(v: &Value, t: &Type, env: &mut Env) -> Result<Option<DateTime>> {
    datetime_for(v, t, "datetime", env)
}

/// [`to_datetime`], where what's after the value is a wrong `kind`.
fn datetime_for(v: &Value, t: &Type, kind: &str, env: &mut Env) -> Result<Option<DateTime>> {
    match read_datetime(v, t, env) {
        None if matches!(v, Value::Json(_)) => json_is_no_date(env).map(|_| None),
        Some((d, truncated)) => {
            if truncated {
                let s = shown(&to_text(v, t, env), t);
                env.strict(1292, format!("Truncated incorrect {kind} value: '{s}'"))?;
            }
            Ok(Some(d))
        }
        None if v.is_null() => Ok(None),
        None => {
            let s = shown(&to_text(v, t, env), t);
            env.strict(1292, format!("Incorrect datetime value: '{s}'"))?;
            Ok(None)
        }
    }
}

/// For a comparison with a date: a constant that isn't one is an error (1525), another value
/// comes before every date. `kind` is the date's type.
pub fn to_datetime_checked(v: &Value, t: &Type, kind: Kind, constant: bool, env: &mut Env) -> Result<DateTime> {
    let (upper, lower) = match kind {
        Kind::Date => ("DATE", "date"),
        Kind::Timestamp => ("TIMESTAMP", "datetime"),
        _ => ("DATETIME", "datetime"),
    };
    let read = read_datetime(v, t, env);
    if let Some((d, false)) = read {
        return Ok(d);
    }
    let s = shown(&to_text(v, t, env), t);
    match read {
        Some((d, _)) => {
            env.warn(1292, format!("Truncated incorrect {lower} value: '{s}'"));
            Ok(d)
        }
        None if constant => Err(Error::new(1525, format!("Incorrect {upper} value: '{s}'"))),
        None => {
            env.warn(1292, format!("Incorrect datetime value: '{s}'"));
            Ok(DateTime::ZERO)
        }
    }
}

/// A constant that is a date or a date and time: a comparison with a column reads it so.
pub(crate) fn reads_as_date(v: &Value) -> bool {
    let t = Type::varchar(0, Collation::DEFAULT);
    matches!(read_datetime(v, &t, &mut Env::default()), Some((_, false)))
}

pub(crate) fn reads_as_time(v: &Value) -> bool {
    let t = Type::varchar(0, Collation::DEFAULT);
    matches!(read_time(v, &t, &Env::default()), Some((_, false)))
}

fn from_parsed(text: &[u8], env: &mut Env) -> Option<(DateTime, bool)> {
    let p = temporal::parse_datetime(text)?;
    if let Some((at, is, should)) = p.odd {
        let s = String::from_utf8_lossy(text).into_owned();
        env.warn(4095, format!("Delimiter '{is}' in position {at} in datetime value '{s}' at row {} is deprecated. Prefer the standard '{should}'.", env.row));
    }
    if !allowed(&p.value, env) {
        return None;
    }
    let d = match p.offset {
        Some(o) if !p.value.has_zero_part() => {
            let utc = crate::zone::unix_micros(&p.value) - o as i64 * MICROS;
            env.zone.to_local(utc)
        }
        Some(_) => return None,
        None => p.value,
    };
    Some((d, p.truncated))
}

/// The value as a date and time, and whether something after it was ignored.
fn read_datetime(v: &Value, t: &Type, env: &mut Env) -> Option<(DateTime, bool)> {
    match v {
        Value::Null => None,
        Value::UInt(_) if matches!(t.kind, Kind::Enum | Kind::Set) => from_parsed(&ascii(&to_text(v, t, env), t), env),
        Value::DateTime(_) | Value::Timestamp(_) => Some((local(v, env), false)),
        // A time is of today.
        Value::Time(x) => DateTime::from_linear(env.now().date_part().linear() + x.0).map(|d| (d, false)),
        Value::Bytes(b) => from_parsed(&ascii(b, t), env),
        Value::Int(n) => number_datetime(u64::try_from(*n).ok()?, 0, env),
        Value::UInt(n) => number_datetime(*n, 0, env),
        Value::Decimal(_) | Value::Real(_) => {
            let d = match v {
                Value::Real(r) => Decimal::from_f64(*r)?,
                Value::Decimal(d) => *d,
                _ => return None,
            };
            if d.is_negative() {
                return None;
            }
            let micros = d.round(6).ok()?.to_scaled(6)?;
            number_datetime(u64::try_from(micros / MICROS as i128).ok()?, (micros % MICROS as i128) as u32, env)
        }
        Value::Json(j) => match &***j {
            Json::Date(d) | Json::DateTime(d) => Some((*d, false)),
            Json::Time(x) => read_datetime(&Value::Time(*x), t, env),
            Json::String(s) => from_parsed(s.as_bytes(), env),
            _ => None,
        },
    }
}

fn number_datetime(n: u64, micros: u32, env: &Env) -> Option<(DateTime, bool)> {
    let mut d = temporal::datetime_of_number(n)?;
    d.micros = micros;
    allowed(&d, env).then_some((d, false))
}

/// The TIME a value means. `None` with a warning when it means none; past 838 hours, the end.
pub fn to_time(v: &Value, t: &Type, env: &mut Env) -> Result<Option<Time>> {
    match read_time(v, t, env) {
        Some((x, truncated)) => {
            let c = Time(x.0.clamp(-MAX_TIME, MAX_TIME));
            if truncated || c != x {
                let s = shown(&to_text(v, t, env), t);
                env.strict(1292, format!("Truncated incorrect time value: '{s}'"))?;
            }
            // (A text past the end is the end.)
            Ok((c == x || !t.is_numeric()).then_some(c))
        }
        None if v.is_null() => Ok(None),
        None if matches!(v, Value::Json(_)) => json_is_no_date(env).map(|_| None),
        None => {
            let s = shown(&to_text(v, t, env), t);
            env.strict(1292, format!("Truncated incorrect time value: '{s}'"))?;
            Ok(None)
        }
    }
}

/// `2024-02-30 10:00:00`, by its looks.
fn is_day_and_time(b: &[u8]) -> bool {
    let b = b.trim_ascii();
    b.iter().position(|c| *c == b' ').is_some_and(|at| at >= 6 && b[1..at].contains(&b'-') && b[at..].contains(&b':'))
}

fn read_time(v: &Value, t: &Type, env: &Env) -> Option<(Time, bool)> {
    match v {
        Value::Null => None,
        Value::UInt(_) if matches!(t.kind, Kind::Enum | Kind::Set) => temporal::parse_time(&ascii(&to_text(v, t, env), t)).map(|p| (p.value, p.truncated)),
        Value::Time(x) => Some((*x, false)),
        Value::DateTime(_) | Value::Timestamp(_) => Some((Time(local(v, env).time_part()), false)),
        // (After a day that isn't there comes no time.)
        Value::Bytes(b) if is_day_and_time(&ascii(b, t)) && temporal::parse_datetime(&ascii(b, t)).is_none_or(|p| !p.value.is_real() && !p.value.has_zero_part()) => None,
        Value::Bytes(b) => temporal::parse_time(&ascii(b, t)).map(|p| (p.value, p.truncated)),
        Value::Int(n) => temporal::time_of_number(*n).map(|x| (x, false)),
        Value::UInt(n) => temporal::time_of_number(*n as i64).map(|x| (x, false)),
        Value::Decimal(_) | Value::Real(_) => {
            let d = match v {
                Value::Real(r) => Decimal::from_f64(*r)?,
                Value::Decimal(d) => *d,
                _ => return None,
            };
            let micros = d.round(6).ok()?.to_scaled(6)?;
            let whole = temporal::time_of_number(i64::try_from(micros / MICROS as i128).ok()?)?;
            Some((Time(whole.0 + (micros % MICROS as i128) as i64), false))
        }
        Value::Json(j) => match &***j {
            Json::Time(x) => Some((*x, false)),
            Json::DateTime(d) => Some((Time(d.time_part()), false)),
            Json::Date(_) => Some((Time(0), false)),
            Json::String(s) => temporal::parse_time(s.as_bytes()).map(|p| (p.value, p.truncated)),
            _ => None,
        },
    }
}

/// An SQL value as a JSON scalar (no parsing: a text is a JSON string).
pub fn to_json_scalar(v: &Value, t: &Type, env: &mut Env) -> Result<Arc<Doc>> {
    Ok(Arc::new(Doc::try_from(match v {
        Value::Null => Json::Null,
        // TRUE and FALSE, and what a condition gives.
        Value::Int(n) if t.kind == Kind::BigInt && t.length == 1 => Json::Bool(*n != 0),
        Value::Int(n) => Json::Int(*n),
        Value::UInt(n) => match t.kind {
            Kind::Bit => Json::Opaque(16, crate::value::bit_bytes(*n, t.length)[..].into()),
            Kind::Enum | Kind::Set => {
                let b = to_text(v, t, env);
                Json::string(t.charset().decode_lossy(&b))
            }
            Kind::Year => Json::Opaque(13, to_text(v, t, env)[..].into()),
            _ => Json::UInt(*n),
        },
        Value::Real(r) => Json::Double(*r),
        Value::Decimal(d) => Json::Decimal(*d),
        Value::DateTime(d) if t.kind == Kind::Date => Json::Date(*d),
        Value::DateTime(_) | Value::Timestamp(_) => Json::DateTime(local(v, env)),
        Value::Time(x) => Json::Time(*x),
        Value::Json(j) => return Ok(j.clone()),
        // (A document counts its own bytes.)
        Value::Bytes(b) if t.is_binary() => Json::Opaque(protocol_type(t), b[..].into()),
        Value::Bytes(b) if t.kind == Kind::Geometry => Json::Opaque(255, b[..].into()),
        Value::Bytes(b) => {
            let held = env.work.take(b.len())?;
            let s = Json::string(&*in_utf8(b, t.charset(), env)?);
            return Ok(Arc::new(Doc::new(s, held)?));
        }
    })?))
}

/// The protocol's number of a binary string type.
fn protocol_type(t: &Type) -> u8 {
    match t.kind {
        Kind::Char => 254,
        Kind::VarChar => 15,
        Kind::TinyText => 249,
        Kind::MediumText => 250,
        Kind::LongText => 251,
        _ => 252,
    }
}

/// Storing into a JSON column: a text is parsed, bytes can't be one.
pub fn to_json(v: &Value, t: &Type, env: &mut Env) -> Result<Arc<Doc>> {
    match v {
        Value::Bytes(_) if t.is_binary() => Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'.")),
        Value::Bytes(b) if t.is_string() => {
            let s = in_utf8(b, t.charset(), env)?;
            Json::parse_in(&s, &mut env.work).map(Arc::new)
        }
        _ => to_json_scalar(v, t, env),
    }
}

/// How many characters a type's text takes at most.
pub fn text_width(t: &Type) -> u32 {
    match t.kind {
        Kind::Null => 0,
        Kind::Decimal => t.length + (t.scale > 0) as u32 + (!t.unsigned) as u32 + (t.length == t.scale as u32) as u32,
        // A computed one that is unlikely wider: -1.7976931348623157e308 has 23.
        Kind::Double => 22,
        // A computed one counts bytes of the widest characters; a column's bytes may each be one.
        Kind::LongText if t.length != u32::MAX => t.length / t.charset().max_len(),
        _ => t.length,
    }
}

/// The string type a result of `bytes` bytes has: TEXT kinds by their capacity.
pub fn text_type(bytes: u32, c: Collation) -> Type {
    let (kind, length) = match bytes {
        0..=255 => (Kind::TinyText, 255),
        256..=65_535 => (Kind::Text, 65_535),
        65_536..=16_777_215 => (Kind::MediumText, 16_777_215),
        _ => (Kind::LongText, bytes),
    };
    Type::string(kind, length, c)
}

/// `CAST(v AS to)`, and the conversion of results that must be of one type. NULL stays. (Its errors name no column, as
/// those of one inside an expression do.)
pub fn cast(v: &Value, from: &Type, to: &Type, env: &mut Env) -> Result<Value> {
    cast_as(v, from, to, "(null)", env)
}

/// [`cast`] of what a row has. A constant is cast before: `CAST(1e20 AS SIGNED)` is the end of BIGINT without a word.
pub fn cast_of_a_row(v: &Value, from: &Type, to: &Type, env: &mut Env) -> Result<Value> {
    if let Value::Real(r) = v && to.is_integer() && from.kind == Kind::Double && r.abs() >= 9_223_372_036_854_775_808.0 {
        let text = shown(&to_text(v, from, env), from);
        env.strict(1292, format!("Truncated incorrect INTEGER value: '{text}'"))?;
    }
    cast(v, from, to, env)
}

/// [`cast`]; `what` is the expression, for messages that name it.
pub fn cast_as(v: &Value, from: &Type, to: &Type, what: &str, env: &mut Env) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    Ok(match to.kind {
        Kind::Null => Value::Null,
        _ if to.is_integer() && to.kind != Kind::Year && to.kind != Kind::Bit => {
            let before = env.warnings.count;
            let n = to_i128(v, from, env)?;
            let whole = env.warnings.count == before;
            if to.unsigned {
                if n < 0 && whole && matches!(v, Value::Bytes(_)) {
                    env.warn(1105, "Cast to unsigned converted negative integer to its positive complement");
                }
                Value::UInt(n as u64)
            } else {
                if n > i64::MAX as i128 && whole && matches!(v, Value::Bytes(_)) {
                    env.warn(1105, "Cast to signed converted positive out-of-range integer to its negative complement");
                }
                if let (Value::Decimal(d), true) = (v, n > i64::MAX as i128) {
                    if whole {
                        env.strict(1292, format!("Truncated incorrect DECIMAL value: '{d}'"))?;
                    }
                    return Ok(Value::Int(i64::MAX));
                }
                Value::Int(n as i64)
            }
        }
        Kind::Year => {
            if from.is_temporal() {
                return Ok(read_datetime(v, from, env).map_or(Value::Null, |(d, _)| Value::UInt(d.year as u64)));
            }
            let shown = |env: &Env| shown(&to_text(v, from, env), from);
            let (n, all, text) = match v {
                Value::Bytes(b) if !from.literal_bits => {
                    let (n, all) = parse_int(&ascii(b, from));
                    if n <= 0 && !all {
                        let s = shown(env);
                        env.warn(1525, format!("Incorrect YEAR value: '{s}'"));
                        return Ok(Value::Null);
                    }
                    (n, all, true)
                }
                _ => (to_i128(v, from, env)?, true, false),
            };
            let year = year_of(n, text);
            if year.is_none() || !all {
                let s = shown(env);
                env.strict(1292, format!("Truncated incorrect YEAR value: '{s}'"))?;
            }
            year.map_or(Value::Null, Value::UInt)
        }
        Kind::Bit => Value::UInt(to_i128(v, from, env)? as u64),
        Kind::Decimal => {
            let d = to_decimal(v, from, env)?;
            let r = d.round(to.scale).unwrap_or(d);
            if r.fits(to.length, to.scale) && !(to.unsigned && r.is_negative()) {
                Value::Decimal(r)
            } else {
                env.strict(1264, format!("Out of range value for column '{what}' at row 1"))?;
                Value::Decimal(clamp_decimal(&r, to))
            }
        }
        Kind::Float => {
            let r = to_f64(v, from, env)?;
            if r.abs() > f32::MAX as f64 {
                return Err(Error::new(1690, format!("DOUBLE value is out of range in '{what}'")));
            }
            Value::Real(r as f32 as f64)
        }
        Kind::Double => Value::Real(to_f64(v, from, env)?),
        Kind::Date => match datetime_for(v, from, "date", env)? {
            Some(d) => Value::DateTime(d.date_part()),
            None => Value::Null,
        },
        Kind::DateTime => match to_datetime(v, from, env)? {
            Some(d) => match d.round(to.scale, env.mode.time_truncate_fractional) {
                Some(d) => Value::DateTime(d),
                None => {
                    past_9999(env)?;
                    Value::Null
                }
            },
            None => Value::Null,
        },
        Kind::Timestamp => match (v, to_datetime(v, from, env)?) {
            (Value::Timestamp(_), _) => v.clone(),
            (_, Some(d)) if d.is_zero() => Value::Timestamp(0),
            (_, Some(d)) => Value::Timestamp(env.zone.to_utc(&d).0),
            _ => Value::Null,
        },
        Kind::Time => match to_time(v, from, env)? {
            Some(x) => Value::Time(Time(x.round(to.scale, env.mode.time_truncate_fractional).0.clamp(-MAX_TIME, MAX_TIME))),
            None => Value::Null,
        },
        // Bytes become an opaque value here, which a column refuses.
        Kind::Json if from.is_binary() => Value::Json(to_json_scalar(v, from, env)?),
        Kind::Json => Value::Json(to_json(v, from, env).map_err(|e| in_function(e, "cast_as_json"))?),
        Kind::Geometry => match v {
            Value::Bytes(_) => v.clone(),
            _ => return Err(Error::new(1416, "Cannot get geometry object from data you send to the GEOMETRY field")),
        },
        Kind::Enum | Kind::Set => store(v, from, to, "", env)?,
        _ => {
            let b = convert_lossy(v, from, to.collation, env)?;
            // (A number that becomes a text of its own width, in CASE or CONVERT, isn't cut: a DOUBLE column's may be longer than that says.)
            let whole = to.is_blob() || from.is_real() && from.scale == NOT_FIXED && to.length == text_width(from);
            let limit = if whole { b.len() } else { to.charset().offset(&b, to.length as usize) };
            let mut out = b;
            if limit < out.len() {
                let what = if to.is_binary() { format!("BINARY({})", to.length) } else { format!("CHAR({})", to.length) };
                incorrect(env, &what, &out, to)?;
                out = out.part(..limit);
                // (Of each row in a batch it may be a few characters of a megabyte.)
                out.keep();
            }
            // CAST(x AS BINARY(n)) fills up with zero bytes; CHAR(n) doesn't fill up.
            if to.is_binary() && to.kind == Kind::Char && out.len() < to.length as usize {
                if to.length as usize > env.max_allowed_packet {
                    env.strict(1301, format!("Result of cast_as_binary() was larger than max_allowed_packet ({}) - truncated", env.max_allowed_packet))?;
                    return Ok(Value::Null);
                }
                let held = env.work.take(to.length as usize)?;
                let mut p = Vec::with_capacity(to.length as usize);
                p.extend_from_slice(&out);
                p.resize(to.length as usize, 0);
                out = env.work.keep(p.into(), held)?;
            }
            Value::Bytes(out)
        }
    })
}

/// 3140 of a JSON text, with the function's name: "… in argument 1 to function f."
pub fn in_function(mut e: Error, name: &str) -> Error {
    if e.code == 3140 {
        let at = e.message.find('"').unwrap_or(0);
        e = Error::new(3141, format!("Invalid JSON text in argument 1 to function {name}: {}", &e.message[at..]));
    }
    e
}

/// `CONVERT(x USING cs)`: what the character set hasn't got becomes `?`.
pub fn convert_lossy(v: &Value, from: &Type, to: Collation, env: &mut Env) -> Result<Text> {
    let b = text_of(v, from, env)?;
    let cs = text_collation(from, env).charset();
    if cs == to.charset() || to == Collation::BINARY {
        return Ok(b);
    }
    let (out, lost) = converted(&b, cs, to.charset(), env)?;
    if lost && cs == crate::charset::Charset::Binary {
        env.strict(1300, format!("Invalid {} character string: '{}'", to.charset().name(), hex_plain(&b)))?;
        let mut whole = out.part(..to.charset().valid_len(&out));
        whole.keep();
        return Ok(whole);
    }
    Ok(out)
}

fn hex_plain(b: &[u8]) -> String {
    let mut s: String = b.iter().take(6).map(|x| format!("{x:02X}")).collect();
    if b.len() > 6 {
        s.push_str("...");
    }
    s
}

/// 1901 to 2155 and 0; one or two digits are 1970 to 2069 (0 as a number is 0000, as text 2000).
/// The year a constant stands for beside a column of years: `1` is 2001, as if it were stored there.
/// `None` for one that no such column holds: that compares as it is.
pub fn year_beside(v: &Value, t: &Type, env: &Env) -> Option<u64> {
    let (n, text) = match v {
        Value::Null => return None,
        Value::Json(j) if matches!(***j, Json::Array(_) | Json::Object(_)) => return None,
        Value::Json(_) => return year_beside(&Value::Bytes(to_text(v, t, env)), &Type::varchar(0, Collation::UTF8MB4_BIN), env),
        _ if t.is_temporal() => return None,
        Value::Real(r) if *r >= 0.0 => (r.trunc() as i128, false),
        Value::Real(_) => return None,
        Value::Bytes(b) if !t.literal_bits => {
            let a = ascii(b, t);
            let s = a.trim_ascii_start();
            let (d, _, _) = Decimal::parse_clamped(&s[..Some(number_len(s)).filter(|n| *n > 0)?])?;
            (Some(d).filter(|d| !d.is_negative()).map(|d| whole(&d))?, trim(b).len() < 4)
        }
        _ => (to_decimal(v, t, &mut env.clone()).ok().filter(|d| !d.is_negative()).map(|d| whole(&d))?, false),
    };
    year_of(n, text)
}

fn year_of(n: i128, text: bool) -> Option<u64> {
    match n {
        0 if text => Some(2000),
        0 => Some(0),
        1..=69 => Some(n as u64 + 2000),
        70..=99 => Some(n as u64 + 1900),
        1901..=2155 => Some(n as u64),
        _ => None,
    }
}

fn clamp_decimal(d: &Decimal, t: &Type) -> Decimal {
    let max = Decimal::max(t.length, t.scale);
    match (d.is_negative(), t.unsigned) {
        (true, true) => Decimal::from_i128(0, t.scale),
        (true, false) => -max,
        _ => max,
    }
}

/// Assigns `v` to column `name`: INSERT, UPDATE, and a changed column type's old values. The result is
/// a value of `to`. NULL stays (NOT NULL is the table's concern).
pub fn store(v: &Value, from: &Type, to: &Type, name: &str, env: &mut Env) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    if let (Value::Bytes(b), true, true) = (v, from.literal_bits, to.is_numeric()) {
        return store(&Value::UInt(literal_number(b)), &Type::int(Kind::BigInt, true), to, name, env);
    }
    if from.is_temporal() && to.is_integer() {
        match v {
            _ if from.dated && to.kind != Kind::Bit => return store(&Value::Bytes(text_of(v, from, env)?), &Type::varchar(0, Collation::UTF8MB4_BIN), to, name, env),
            Value::DateTime(d) if from.kind == Kind::Date && !from.calculated && to.kind != Kind::Year => {
                return store(&Value::Int(d.date_number() as i64 * 1_000_000), &Type::int(Kind::BigInt, false), to, name, env);
            }
            _ => {}
        }
    }
    let at = |env: &Env| format!("for column '{name}' at row {}", env.row);
    let range = |env: &mut Env| {
        let m = format!("Out of range value {}", at(env));
        env.strict(1264, m)
    };
    let cut = |env: &mut Env| {
        let m = format!("Data truncated {}", at(env));
        env.strict(1265, m)
    };
    // (Blanks after a number are nothing in a text, but bytes are bytes.)
    let is_end = |b: &[u8]| if from.is_binary() { b.is_empty() } else { trim(b).is_empty() };
    let note = |env: &mut Env| {
        let m = format!("Data truncated {}", at(env));
        env.warnings.push(Level::Note, 1265, m);
    };
    Ok(match to.kind {
        Kind::Null => Value::Null,
        Kind::TinyInt | Kind::SmallInt | Kind::MediumInt | Kind::Int | Kind::BigInt => {
            let n = match v {
                Value::Int(n) => *n as i128,
                Value::UInt(n) => *n as i128,
                // (Also one that would be 0 once it's rounded. A double is.)
                Value::Decimal(d) if to.unsigned && d.is_negative() => {
                    range(env)?;
                    0
                }
                Value::Bytes(b) => {
                    let a = ascii(b, from);
                    let s = a.trim_ascii_start();
                    let len = number_len(s);
                    if len == 0 {
                        let m = format!("Incorrect integer value: '{}' {}", shown(b, from), at(env));
                        env.strict(1366, m)?;
                        0
                    } else {
                        let n = Decimal::parse_clamped(&s[..len]).map_or(0, |(d, _, _)| whole(&d));
                        let (lo, hi) = to.int_range();
                        // Out of range says more than what was cut off.
                        if !is_end(&s[len..]) && (lo as i128..=hi as i128).contains(&n) {
                            cut(env)?;
                        }
                        n
                    }
                }
                Value::Real(r) => r.round_ties_even() as i128,
                Value::Json(_) => json_integer(v, from, name, env)?,
                Value::Decimal(d) => whole(d),
                _ => to_i128(v, from, env)?,
            };
            let (lo, hi) = to.int_range();
            let c = n.clamp(lo as i128, hi as i128);
            if c != n {
                range(env)?;
            }
            if to.unsigned { Value::UInt(c as u64) } else { Value::Int(c as i64) }
        }
        Kind::Year | Kind::Bit if matches!(v, Value::Json(_)) => {
            return store(&Value::Bytes(text_of(v, from, env)?), &Type::varchar(0, Collation::UTF8MB4_BIN), to, name, env);
        }
        Kind::Year => {
            let mut zero = false;
            let (n, text) = match v {
                Value::Bytes(b) => {
                    let a = ascii(b, from);
                    let s = a.trim_ascii_start();
                    let len = number_len(s);
                    if len == 0 {
                        let m = format!("Incorrect integer value: '{}' {}", shown(b, from), at(env));
                        env.strict(1366, m)?;
                        zero = true;
                    } else if !is_end(&s[len..]) {
                        cut(env)?;
                    }
                    (Decimal::parse_clamped(&s[..len]).map_or(0, |(d, _, _)| whole(&d)), trim(b).len() < 4)
                }
                _ if from.is_temporal() && from.calculated => (read_datetime(v, from, env).map_or(0, |(d, _)| d.year as i128), false),
                _ if is_negative(v) => (-1, false),
                _ => (rounded(v, from, env)?, false),
            };
            match year_of(n, text) {
                _ if zero => Value::UInt(0),
                Some(y) => Value::UInt(y),
                None => {
                    range(env)?;
                    Value::UInt(0)
                }
            }
        }
        Kind::Bit => {
            let n = match v {
                Value::Decimal(d) if d.is_negative() || whole(d) > u64::MAX as i128 => {
                    range(env)?;
                    Some(if d.is_negative() { 0 } else { to.int_range().1 })
                }
                Value::Bytes(b) => {
                    let sig = b.iter().skip_while(|x| **x == 0).count();
                    if sig > 8 { None } else { Some(b[b.len() - sig..].iter().fold(0u64, |n, x| n << 8 | *x as u64)) }
                }
                _ => Some(rounded(v, from, env)? as u64),
            };
            let max = to.int_range().1;
            match n.filter(|n| *n <= max) {
                Some(n) => Value::UInt(n),
                None if env.writing && env.mode.strict => return Err(Error::new(1406, format!("Data too long {}", at(env)))),
                None => {
                    range(env)?;
                    Value::UInt(max)
                }
            }
        }
        Kind::Float | Kind::Double => {
            let mut r = match v {
                Value::Bytes(b) => {
                    let (r, all) = parse_any_real(&ascii(b, from));
                    if r.is_infinite() {
                        range(env)?;
                    } else if !all {
                        cut(env)?;
                    }
                    r.clamp(f64::MIN, f64::MAX)
                }
                Value::Json(_) => json_number(v, from, "DOUBLE", name, env)?,
                _ => to_f64(v, from, env)?,
            };
            // Only a parameter can be one: no column holds NaN or an infinity.
            if !r.is_finite() {
                range(env)?;
                r = 0.0;
            }
            if to.unsigned && r < 0.0 {
                range(env)?;
                r = 0.0;
            }
            if to.scale != NOT_FIXED {
                let p = 10f64.powi(to.scale as i32);
                // (What is after the point is rounded by itself, and a half of it to the even digit: 1.5 is 1 without digits, and -0.5 is -1.)
                let whole = r.floor();
                let rounded = whole + ((r - whole) * p).round_ties_even() / p;
                let max = 10f64.powi(to.length as i32 - to.scale as i32) - 1.0 / p;
                r = rounded.clamp(-max, max);
                if r != rounded {
                    range(env)?;
                }
            }
            if to.kind == Kind::Float {
                if r.abs() > f32::MAX as f64 {
                    range(env)?;
                    r = (f32::MAX as f64).copysign(r);
                }
                r = r as f32 as f64;
            }
            Value::Real(r)
        }
        Kind::Decimal => {
            let d = match v {
                Value::Bytes(b) => {
                    let a = ascii(b, from);
                    let s = a.trim_ascii_start();
                    match Decimal::parse_clamped(s) {
                        Some((d, _, true)) => {
                            range(env)?;
                            return Ok(Value::Decimal(clamp_decimal(&d, to)));
                        }
                        Some((d, n, false)) => {
                            if !trim(&s[n..]).is_empty() {
                                if env.writing && env.mode.strict {
                                    return Err(Error::new(1366, format!("Incorrect decimal value: '{}' {}", shown(b, from), at(env))));
                                }
                                note(env);
                            }
                            d
                        }
                        None => {
                            let m = format!("Incorrect decimal value: '{}' {}", shown(b, from), at(env));
                            env.strict(1366, m)?;
                            Decimal::ZERO
                        }
                    }
                }
                Value::Json(_) => to_json_decimal(v, from, name, env)?,
                _ => to_decimal(v, from, env)?,
            };
            let r = d.round(to.scale).unwrap_or(d);
            if to.unsigned && d.is_negative() || !r.fits(to.length, to.scale) {
                range(env)?;
                return Ok(Value::Decimal(clamp_decimal(&r, to)));
            }
            if r != d {
                note(env);
            }
            Value::Decimal(r)
        }
        Kind::Date | Kind::DateTime | Kind::Timestamp => {
            let what = match to.kind {
                Kind::Date => "date",
                _ => "datetime",
            };
            let zero = |to: &Type| if to.kind == Kind::Timestamp { Value::Timestamp(0) } else { Value::DateTime(DateTime::ZERO) };
            let strict = env.writing && env.mode.strict;
            let bad = |env: &mut Env| -> Result<()> {
                if !strict {
                    // Something like a date is out of range; anything else is cut off.
                    let like = match v {
                        Value::Bytes(b) => temporal::parse_datetime(&ascii(b, from)).is_some(),
                        Value::Int(n) => *n < 0,
                        Value::Decimal(d) => d.is_negative(),
                        Value::Real(r) => *r < 0.0,
                        _ => true,
                    };
                    return if like { range(env) } else { cut(env) };
                }
                let s = shown(&to_text(v, from, env), from);
                let m = format!("Incorrect {what} value: '{s}' {}", at(env));
                env.strict(1292, m)
            };
            if let (Value::Timestamp(x), Kind::Timestamp) = (v, to.kind) {
                let x = round_micros(*x, to.scale, env.mode.time_truncate_fractional);
                // (2038-01-19 03:14:07.999 rounds to a second past the end.)
                if x >= (1i64 << 31) * MICROS {
                    if strict {
                        let rounded = timestamp_local(x, &env.zone).text(to.scale);
                        return Err(Error::new(1292, format!("Incorrect datetime value: '{rounded}' {}", at(env))));
                    }
                    range(env)?;
                    return Ok(Value::Timestamp(0));
                }
                return Ok(Value::Timestamp(x));
            }
            let read = read_datetime(v, from, env);
            if read.is_none() && matches!(v, Value::Json(_)) {
                return json_is_no_date(env);
            }
            let Some((d, truncated)) = read else {
                bad(env)?;
                return Ok(zero(to));
            };
            if truncated {
                if strict { bad(env)? } else { cut(env)? }
            }
            // (A text was looked at where it was read.)
            if strict && from.has_date() && !allowed(&d, env) {
                bad(env)?;
            }
            if to.kind == Kind::Date {
                // 23:59:59.9 is the next day.
                let whole = d.round(0, env.mode.time_truncate_fractional);
                if whole.is_none() && from.is_temporal() {
                    past_9999(env)?;
                }
                let whole = whole.unwrap_or(d);
                if whole.time_part() != 0 && !matches!(v, Value::Time(_)) {
                    if strict {
                        let text = if from.is_temporal() { whole.text(0) } else { shown(&to_text(v, from, env), from) };
                        let m = format!("Incorrect date value: '{text}' {}", at(env));
                        env.warnings.push(Level::Note, 1292, m);
                    } else if !truncated {
                        note(env);
                    }
                }
                return Ok(Value::DateTime(whole.date_part()));
            }
            let Some(d) = d.round(to.scale, env.mode.time_truncate_fractional) else {
                if from.is_temporal() { past_9999(env)? } else { bad(env)? }
                return Ok(zero(to));
            };
            if to.kind == Kind::DateTime {
                return Ok(Value::DateTime(d));
            }
            if d.is_zero() {
                return Ok(Value::Timestamp(0));
            }
            let (utc, exists) = env.zone.to_utc(&d);
            // 1970-01-01 00:00:01 to 2038-01-19 03:14:07.999999 in UTC.
            if d.has_zero_part() || !(MICROS..(1i64 << 31) * MICROS).contains(&utc) {
                bad(env)?;
                return Ok(Value::Timestamp(0));
            }
            if !exists {
                bad(env)?;
            }
            Value::Timestamp(utc)
        }
        Kind::Time => {
            if matches!(v, Value::Bytes(b) if b.is_empty()) {
                return Ok(Value::Time(Time(0)));
            }
            let read = read_time(v, from, env);
            if read.is_none() && matches!(v, Value::Json(_)) {
                return json_is_no_date(env);
            }
            // A number that is no time is past TIME's end.
            let number = from.is_numeric();
            let end = Time(MAX_TIME + 1);
            let (x, truncated) = match read {
                Some((x, _)) if number && matches!(v, Value::UInt(n) if *n > i64::MAX as u64) => (Time(x.0.abs().max(end.0)), false),
                Some(r) => r,
                // '70' has no such minutes: past the end only when it is.
                None if number && to_f64(v, from, env)?.abs() <= 8_385_959.0 => (Time(0), true),
                None if number => (end, false),
                None => (Time(0), true),
            };
            if truncated || x.0.abs() > MAX_TIME {
                let s = shown(&to_text(v, from, env), from);
                let m = format!("Incorrect time value: '{s}' {}", at(env));
                if env.writing && env.mode.strict {
                    return Err(Error::new(1292, m));
                }
                if read.is_none() && !number {
                    env.warn(1292, m);
                    return Ok(Value::Time(Time(0)));
                }
                if truncated {
                    cut(env)?;
                }
            }
            if from.has_date() && local(v, env).date_part() != DateTime::ZERO {
                note(env);
            }
            let r = x.round(to.scale, env.mode.time_truncate_fractional);
            let c = Time(r.0.clamp(-MAX_TIME, MAX_TIME));
            if c != r {
                range(env)?;
            }
            Value::Time(c)
        }
        Kind::Enum => {
            let members = to.members.as_deref().unwrap_or(&[]);
            let n = match v {
                Value::Int(_) | Value::UInt(_) | Value::Real(_) | Value::Decimal(_) if !matches!(from.kind, Kind::Enum | Kind::Set) => {
                    let n = cut_to_whole(v, from, env)?;
                    if n >= 1 && n <= members.len() as i128 { Some(n as u64) } else { None }
                }
                _ => {
                    let b = member_text(v, from, to, env)?;
                    let cs = to.charset();
                    let end = trimmed(&b, cs);
                    members.iter().position(|m| to.collation.eq(m, &b[..end])).map(|i| i as u64 + 1).or_else(|| {
                        // A number in quotes is a member's place when no member reads so.
                        let n: u64 = std::str::from_utf8(&ascii(&b, to)).ok()?.parse().ok()?;
                        (0..=members.len() as u64).contains(&n).then_some(n)
                    })
                }
            };
            match n {
                Some(n) => Value::UInt(n),
                None => {
                    cut(env)?;
                    Value::UInt(0)
                }
            }
        }
        Kind::Set => {
            let members = to.members.as_deref().unwrap_or(&[]);
            let all = if members.len() >= 64 { u64::MAX } else { (1 << members.len()) - 1 };
            let (bits, ok) = match v {
                Value::Int(_) | Value::UInt(_) | Value::Real(_) | Value::Decimal(_) if !matches!(from.kind, Kind::Enum | Kind::Set) => {
                    let n = cut_to_whole(v, from, env)? as u64;
                    (n & all, n & !all == 0)
                }
                _ => {
                    let b = member_text(v, from, to, env)?;
                    set_bits(&b, to, members, all)
                }
            };
            if !ok {
                cut(env)?;
            }
            Value::UInt(bits)
        }
        Kind::Json => {
            let read = match v {
                Value::Json(_) => return Ok(v.clone()),
                Value::Bytes(_) => to_json(v, from, env),
                _ => Err(Error::new(3140, "Invalid JSON text: \"not a JSON text, may need CAST\" at position 0.")),
            };
            Value::Json(read.map_err(|mut e| {
                if e.code == 3140 {
                    e.message.pop();
                    e.message.push_str(&format!(" in value for column '{}.{name}'.", env.table));
                }
                e
            })?)
        }
        Kind::Geometry => match v {
            Value::Bytes(_) if from.kind == Kind::Geometry => v.clone(),
            _ => return Err(Error::new(1416, "Cannot get geometry object from data you send to the GEOMETRY field")),
        },
        _ => Value::Bytes(store_string(v, from, to, name, env)?),
    })
}

/// A text as ENUM and SET look for it; bytes stay bytes.
fn member_text(v: &Value, from: &Type, to: &Type, env: &mut Env) -> Result<Text> {
    if from.is_binary() { Ok(to_text(v, from, env)) } else { convert_lossy(v, from, to.collation, env) }
}

/// A document that is no date: an error, or NULL.
fn json_is_no_date(env: &mut Env) -> Result<Value> {
    let row = env.row;
    env.strict(3156, format!("Invalid JSON value for CAST to DATE/TIME/DATETIME/TIMESTAMP from column json at row {row}"))?;
    Ok(Value::Null)
}

/// What BIT and YEAR take of a number: a decimal rounded, a double without its fraction.
fn rounded(v: &Value, from: &Type, env: &mut Env) -> Result<i128> {
    match v {
        Value::Decimal(d) => Ok(whole(d)),
        _ => cut_to_whole(v, from, env),
    }
}

fn is_negative(v: &Value) -> bool {
    match v {
        Value::Real(r) => *r < 0.0,
        Value::Decimal(d) => d.is_negative(),
        _ => false,
    }
}

/// A number without its fraction, and past BIGINT's ends the end: what ENUM and SET take of it.
fn cut_to_whole(v: &Value, from: &Type, env: &mut Env) -> Result<i128> {
    match v {
        Value::Real(r) => Ok(*r as i64 as i128),
        Value::Decimal(d) => Ok(whole(&d.truncate(0).unwrap_or(*d)).clamp(i64::MIN as i128, i64::MAX as i128)),
        _ => to_i128(v, from, env),
    }
}

fn whole(d: &Decimal) -> i128 {
    d.to_i128().unwrap_or(if d.is_negative() { i128::MIN } else { i128::MAX })
}

fn round_micros(x: i64, fsp: u8, truncate: bool) -> i64 {
    Time(x).round(fsp, truncate).0
}

/// What a column of whole numbers takes of a document: a double rounded to the even one, a text only if it is a whole number.
fn json_integer(v: &Value, from: &Type, name: &str, env: &mut Env) -> Result<i128> {
    let Value::Json(j) = v else { return to_i128(v, from, env) };
    Ok(match &***j {
        Json::Decimal(d) => whole(d),
        Json::Double(r) => {
            if !(i64::MIN as f64..=u64::MAX as f64).contains(r) {
                env.strict(3155, format!("Out of range JSON value for CAST to INTEGER from column {name} at row {}", env.row))?;
            }
            r.round_ties_even() as i128
        }
        Json::String(s) => {
            let (n, all) = parse_int(s.as_bytes());
            if !all {
                env.strict(3156, format!("Invalid JSON value for CAST to INTEGER from column {name} at row {}", env.row))?;
            }
            n
        }
        _ => json_number(v, from, "INTEGER", name, env)? as i128,
    })
}

fn json_number(v: &Value, from: &Type, what: &str, name: &str, env: &mut Env) -> Result<f64> {
    let Value::Json(j) = v else { return to_f64(v, from, env) };
    match &***j {
        Json::Bool(b) => Ok(*b as u8 as f64),
        Json::String(s) => {
            let (r, all) = parse_real(s.as_bytes());
            if !all {
                env.strict(3156, format!("Invalid JSON value for CAST to {what} from column {name} at row {}", env.row))?;
            }
            Ok(r)
        }
        j => match j.number() {
            Some(n) => Ok(n.as_f64()),
            None => {
                env.strict(3156, format!("Invalid JSON value for CAST to {what} from column {name} at row {}", env.row))?;
                Ok(0.0)
            }
        },
    }
}

fn to_json_decimal(v: &Value, from: &Type, name: &str, env: &mut Env) -> Result<Decimal> {
    match v {
        Value::Json(j) if j.number().is_some() || matches!(***j, Json::Bool(_)) => to_decimal(v, from, env),
        _ => Ok(Decimal::from_f64(json_number(v, from, "DECIMAL", name, env)?).unwrap_or(Decimal::ZERO)),
    }
}

/// The end of a string without the spaces it ends with.
fn trimmed(b: &[u8], cs: crate::charset::Charset) -> usize {
    let mut space = Vec::new();
    cs.push(' ', &mut space);
    let mut end = b.len();
    while end >= space.len() && b[..end].ends_with(&space) {
        end -= space.len();
    }
    end
}

fn set_bits(b: &[u8], t: &Type, members: &[Arc<[u8]>], all: u64) -> (u64, bool) {
    if b.is_empty() {
        return (0, true);
    }
    let cs = t.charset();
    let mut comma = Vec::new();
    cs.push(',', &mut comma);
    let (mut bits, mut ok) = (0, true);
    let mut rest = b;
    loop {
        let cut = memchr::memmem::find(rest, &comma).unwrap_or(rest.len());
        let one = &rest[..cut];
        match members.iter().position(|m| t.collation.eq(m, &one[..trimmed(one, cs)])) {
            Some(i) => bits |= 1 << i,
            None => ok = false,
        }
        if cut == rest.len() {
            break;
        }
        rest = &rest[cut + comma.len()..];
    }
    if !ok && bits == 0 {
        // A number in quotes is the bits themselves.
        if let Some(n) = std::str::from_utf8(b).ok().and_then(|s| s.parse::<u64>().ok()) {
            return if n & !all == 0 { (n, true) } else { (0, false) };
        }
    }
    (bits, ok)
}

fn store_string(v: &Value, from: &Type, to: &Type, name: &str, env: &mut Env) -> Result<Text> {
    let b = match v {
        // (With as much room as the column has, and a FLOAT with the digits of its DOUBLE. A TEXT takes what it is elsewhere.)
        Value::Real(r) if from.is_real() && from.scale == NOT_FIXED && matches!(to.kind, Kind::Char | Kind::VarChar) => Text::from(real_text_within(*r, to.length as usize)),
        _ => text_of(v, from, env)?,
    };
    let (cs, target) = (text_collation(from, env).charset(), to.charset());
    let mut out = b.clone();
    if cs != target && target != crate::charset::Charset::Binary && cs != crate::charset::Charset::Binary {
        let (conv, lost) = converted(&b, cs, target, env)?;
        if lost {
            let bad = first_lost(&b, cs, target);
            let m = format!("Incorrect string value: '{}' for column '{name}' at row {}", hex_shown(&b[bad..]), env.row);
            env.strict(1366, m)?;
        }
        out = conv;
    } else if target != crate::charset::Charset::Binary {
        let ok = target.valid_len(&out);
        if ok < out.len() {
            let m = format!("Incorrect string value: '{}' for column '{name}' at row {}", hex_shown(&out[ok..]), env.row);
            env.strict(1366, m)?;
            out = out.part(..ok);
        }
    }
    let limit = if to.is_blob() {
        let max = to.length as usize;
        if out.len() <= max { out.len() } else { max - (max - target.valid_len(&out[..max])) }
    } else {
        target.offset(&out, to.length as usize)
    };
    if limit < out.len() {
        let spaces_only = !to.is_binary() && trimmed(&out, target) <= limit;
        if spaces_only {
            if to.kind != Kind::Char {
                let m = format!("Data truncated for column '{name}' at row {}", env.row);
                env.warnings.push(Level::Note, 1265, m);
            }
        } else {
            let (code, m) = if env.writing && env.mode.strict {
                (1406, format!("Data too long for column '{name}' at row {}", env.row))
            } else {
                (1265, format!("Data truncated for column '{name}' at row {}", env.row))
            };
            env.strict(code, m)?;
        }
        out = out.part(..limit);
    }
    if to.kind == Kind::Char {
        if to.is_binary() {
            if out.len() < to.length as usize {
                let mut p = out.to_vec();
                p.resize(to.length as usize, 0);
                return Ok(p.into());
            }
        } else if !env.mode.pad_char_to_full_length {
            // CHAR comes back without the spaces it was filled up with.
            let end = trimmed(&out, target);
            return Ok(out.part(..end));
        }
    }
    Ok(out)
}

fn first_lost(b: &[u8], from: crate::charset::Charset, to: crate::charset::Charset) -> usize {
    let mut at = 0;
    while at < b.len() {
        match from.next(&b[at..]) {
            Some((c, n)) if to.push(c, &mut Vec::new()) => at += n,
            _ => return at,
        }
    }
    0
}
