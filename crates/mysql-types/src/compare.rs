//! Comparing two values, whatever their types.

use crate::cast;
use crate::collation::Collation;
use crate::decimal::Decimal;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::func::Arg;
use crate::json::Doc;
use crate::types::{Kind, NOT_FIXED, Type};
use crate::value::{Value, timestamp_local};
use std::cmp::Ordering;
use std::sync::Arc;

/// How strongly an expression holds on to its collation: the lower wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Coercibility {
    /// `COLLATE x`.
    Explicit = 0,
    /// Two implicit collations that don't agree.
    None = 1,
    /// A column, a stored routine's variable.
    Implicit = 2,
    /// `USER()`, `VERSION()`.
    System = 3,
    /// A literal.
    Literal = 4,
    /// A number or a date.
    Numeric = 5,
    /// NULL.
    Ignorable = 6,
}

/// The error of collations that don't mix: 1267, 1270 and 1271 for two, three and more.
pub fn illegal_mix(parts: &[(Collation, Coercibility)], what: &str) -> Error {
    let one = |(c, s): &(Collation, Coercibility)| {
        let s = match s {
            Coercibility::Explicit => "EXPLICIT",
            Coercibility::None => "NONE",
            Coercibility::Implicit => "IMPLICIT",
            Coercibility::System => "SYSCONST",
            Coercibility::Literal => "COERCIBLE",
            Coercibility::Numeric => "NUMERIC",
            Coercibility::Ignorable => "IGNORABLE",
        };
        format!("({},{s})", c.name())
    };
    match parts {
        [a, b] => Error::new(1267, format!("Illegal mix of collations {} and {} for operation '{what}'", one(a), one(b))),
        [a, b, c] => Error::new(1270, format!("Illegal mix of collations {}, {}, {} for operation '{what}'", one(a), one(b), one(c))),
        _ => Error::new(1271, format!("Illegal mix of collations for operation '{what}'")),
    }
}

/// The collation two strings are compared or joined in. 1267 when they don't mix.
pub fn mix(a: (Collation, Coercibility), b: (Collation, Coercibility), what: &str) -> Result<(Collation, Coercibility)> {
    use Coercibility::*;
    if a.0 == b.0 {
        return Ok((a.0, a.1.min(b.1)));
    }
    let clash = || illegal_mix(&[a, b], what);
    // Binary strings win over text of the same strength or less.
    for (x, y) in [(a, b), (b, a)] {
        if x.0 == Collation::BINARY && x.1 <= y.1 {
            return Ok(x);
        }
    }
    let (strong, weak) = if a.1 <= b.1 { (a, b) } else { (b, a) };
    if strong.1 < weak.1 {
        return Ok(strong);
    }
    if strong.1 == Explicit {
        return Err(clash());
    }
    let (ca, cb) = (a.0.charset(), b.0.charset());
    if ca == cb {
        // In one character set a _bin collation wins; otherwise nobody does.
        return match (a.0.is_bin(), b.0.is_bin()) {
            (true, false) => Ok(a),
            (false, true) => Ok(b),
            _ if strong.1 == Implicit || strong.1 == None => Ok((Collation::bin_of(ca), None)),
            _ => Err(clash()),
        };
    }
    // Unicode holds what the other says.
    let unicode = |c: Collation| matches!(c.charset().name(), "utf8mb4" | "utf8mb3" | "ucs2" | "utf16" | "utf16le" | "utf32");
    let wide = |c: Collation| c.charset().max_len() == 4;
    match (unicode(a.0), unicode(b.0)) {
        (true, false) => Ok(a),
        (false, true) => Ok(b),
        (true, true) if wide(a.0) && !wide(b.0) => Ok(a),
        (true, true) if wide(b.0) && !wide(a.0) => Ok(b),
        _ => Err(clash()),
    }
}

/// What two types are compared as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum As {
    Null,
    Int,
    Decimal,
    Real,
    /// Strings of both sides brought into this collation.
    Str(Collation),
    DateTime,
    Time,
    /// A YEAR beside a constant date or time, of which only the year counts. (Beside a column it's a date without a month, or
    /// the time that its digits say.)
    Year,
    Json,
}

/// Compares values of two types; made once for a query, used for each row.
#[derive(Clone, Debug)]
pub struct Comparator {
    pub by: As,
    /// (Shared where many compare alike: [`Comparator::share`].)
    a: Arc<Type>,
    b: Arc<Type>,
    /// That side is a constant: a text there that is no date is an error, not just before all dates.
    constant: [bool; 2],
    /// That side isn't the same in every row. What is no date or time there ends a change (a constant was looked at before).
    varies: [bool; 2],
    /// That side is a column of dates or times whose index is asked for the other, a number: one that says none ends a change.
    pub key: Option<usize>,
    /// That side is a query's one value: beside a number its text is the number it begins with, and ends no change.
    pub query: [bool; 2],
}

impl Comparator {
    /// `collation` is what [`mix`] answered, for when both sides are strings.
    pub fn new(a: &Arg, b: &Arg, collation: Collation) -> Comparator {
        Comparator { by: by(a, b, collation), a: Arc::new(a.ty.clone()), b: Arc::new(b.ty.clone()), constant: [a.value.is_some(), b.value.is_some()], varies: [a.value.is_none(), b.value.is_none()], key: None, query: [false; 2] }
    }

    /// `x BETWEEN low AND high`: as the three are compared together. Numbers among texts make all of
    /// them numbers, and so do numbers that are no dates beside a date.
    pub fn between(x: &Arg, low: &Arg, high: &Arg, collation: Collation) -> [Comparator; 2] {
        let all = [x, low, high];
        let number = |a: &Arg| a.ty.is_numeric();
        let text = |a: &Arg| a.ty.is_string() || matches!(a.ty.kind, Kind::Enum | Kind::Set);
        let dated = |a: &Arg| a.value.as_ref().is_some_and(cast::reads_as_date);
        let as_numbers = if all.iter().any(|a| a.ty.kind == Kind::Null) {
            false
        } else if all.iter().any(|a| a.ty.kind == Kind::Json) {
            true
        } else if x.ty.has_date() {
            [low, high].iter().any(|a| number(a) && !(x.column && dated(a))) && ![low, high].iter().any(|a| text(a) && dated(a))
        } else {
            all.iter().any(|a| number(a)) && (x.ty.kind == Kind::Time || all.iter().any(|a| text(a)))
        };
        [low, high].map(|b| {
            let c = Comparator::new(x, b, collation).lenient();
            if as_numbers { Comparator { by: As::Real, ..c } } else { c }
        })
    }

    /// A constant that is no date comes before all dates, and is no error: in lists.
    pub fn lenient(self) -> Comparator {
        Comparator { constant: [false; 2], ..self }
    }

    /// Have the types that are the same there once: they are most of what a comparison takes, and a long list has one for
    /// each of its values.
    pub fn share(&mut self, with: &Comparator) {
        for (mine, its) in [(&mut self.a, &with.a), (&mut self.b, &with.b)] {
            if *mine == *its {
                *mine = its.clone();
            }
        }
    }

    /// Both sides of one type: ORDER BY, GROUP BY, DISTINCT, MIN and MAX.
    pub fn same(t: &Type) -> Comparator {
        let by = match t.kind {
            Kind::Null => As::Null,
            Kind::Decimal => As::Decimal,
            Kind::Float | Kind::Double => As::Real,
            Kind::Date | Kind::DateTime | Kind::Timestamp => As::DateTime,
            Kind::Time => As::Time,
            Kind::Json => As::Json,
            // An ENUM sorts by its number, a SET by its bits.
            _ if t.is_string() || t.kind == Kind::Geometry => As::Str(t.collation),
            _ => As::Int,
        };
        let t = Arc::new(t.clone());
        Comparator { by, a: t.clone(), b: t, constant: [false; 2], varies: [false; 2], key: None, query: [false; 2] }
    }

    /// `None` when a side is NULL.
    pub fn compare(&self, a: &Value, b: &Value, env: &mut Env) -> Result<Option<Ordering>> {
        if let Some(side) = self.key && env.writing && env.mode.strict {
            let (number, its, column) = if side == 0 { (b, &self.b, &self.a) } else { (a, &self.a, &self.b) };
            says_a(column.kind, number, its, env)?;
        }
        // The cases a scan is made of.
        match (a, b) {
            // The left side is made a date before the other is looked at: what is none ends a change beside a NULL too.
            (Value::Bytes(_) | Value::Int(_) | Value::UInt(_) | Value::Decimal(_) | Value::Real(_), Value::Null) if self.by == As::DateTime && env.writing => {
                fitting(self.varies[0], env, |env| date_side(a, &self.a, self.b.kind, self.constant[0], env))?;
                return Ok(None);
            }
            (Value::Null, _) | (_, Value::Null) => return Ok(None),
            (Value::Int(x), Value::Int(y)) if self.by == As::Int => return Ok(Some(x.cmp(y))),
            (Value::UInt(x), Value::UInt(y)) if self.by == As::Int => return Ok(Some(x.cmp(y))),
            (Value::Bytes(x), Value::Bytes(y)) => {
                if let As::Str(c) = self.by
                    && self.a.charset() == c.charset() && self.b.charset() == c.charset() {
                        return Ok(Some(c.compare(x, y)));
                    }
            }
            (Value::DateTime(x), Value::DateTime(y)) => return Ok(Some(x.cmp(y))),
            (Value::Timestamp(x), Value::Timestamp(y)) => return Ok(Some(x.cmp(y))),
            (Value::Time(x), Value::Time(y)) => return Ok(Some(x.cmp(y))),
            _ => {}
        }
        Ok(Some(match self.by {
            As::Null => return Ok(None),
            As::Int => cast::to_i128(a, &self.a, env)?.cmp(&cast::to_i128(b, &self.b, env)?),
            As::Decimal => cast::to_decimal(a, &self.a, env)?.cmp(&cast::to_decimal(b, &self.b, env)?),
            As::Real => {
                let mut read = |v: &Value, t: &Type, query: bool| {
                    let writing = env.writing;
                    env.writing = writing && !query;
                    let x = cast::to_f64(v, t, env);
                    env.writing = writing;
                    x
                };
                let (x, y) = (read(a, &self.a, self.query[0])?, read(b, &self.b, self.query[1])?);
                // (No column has a NaN, but a parameter can be one. It equals nothing.)
                x.partial_cmp(&y).unwrap_or(Ordering::Greater)
            }
            As::Str(c) => {
                let x = cast::to_collation(a, &self.a, c, env)?;
                let y = cast::to_collation(b, &self.b, c, env)?;
                c.compare(&x, &y)
            }
            As::DateTime => {
                let x = fitting(self.varies[0], env, |env| date_side(a, &self.a, self.b.kind, self.constant[0], env))?;
                let y = fitting(self.varies[1], env, |env| date_side(b, &self.b, self.a.kind, self.constant[1], env))?;
                x.cmp(&y)
            }
            As::Time => {
                let x = fitting(self.varies[0], env, |env| cast::to_time(a, &self.a, env))?;
                match (x, fitting(self.varies[1], env, |env| cast::to_time(b, &self.b, env))?) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    _ => return Ok(None),
                }
            }
            As::Year => year_side(a, &self.a, env)?.cmp(&year_side(b, &self.b, env)?),
            As::Json => json_side(a, &self.a, env)?.compare(&*json_side(b, &self.b, env)?),
        }))
    }
}

fn by(a: &Arg, b: &Arg, collation: Collation) -> As {
    let (x, y) = (&a.ty, &b.ty);
    let textual = |t: &Type| t.is_string() || matches!(t.kind, Kind::Enum | Kind::Set);
    let exact = |t: &Type| t.is_integer() || t.kind == Kind::Decimal || t.literal_bits;
    let numbers = if exact(x) && exact(y) || (exact(x) || x.is_temporal()) && (exact(y) || y.is_temporal()) { As::Decimal } else { As::Real };
    if x.kind == Kind::Null || y.kind == Kind::Null {
        return As::Null;
    }
    if x.kind == Kind::Json || y.kind == Kind::Json {
        return As::Json;
    }
    if x.is_temporal() && y.is_temporal() {
        return if x.kind == Kind::Time && y.kind == Kind::Time { As::Time } else { As::DateTime };
    }
    if x.is_temporal() || y.is_temporal() {
        let (t, o) = if x.is_temporal() { (a, b) } else { (b, a) };
        // A constant beside a column is read as the column's type if it can be.
        let reads = |f: fn(&Value) -> bool| t.column && o.value.as_ref().is_some_and(f);
        if o.ty.kind == Kind::Year {
            return match t.ty.kind {
                _ if t.value.is_some() && o.column => As::Year,
                // (A time is the number of its digits.)
                Kind::Time => As::Decimal,
                _ if t.value.is_none() && (o.column || t.column) => As::DateTime,
                _ => As::Decimal,
            };
        }
        if o.ty.is_numeric() {
            return match t.ty.kind {
                Kind::Time if reads(cast::reads_as_time) => As::Time,
                Kind::Time => numbers,
                _ if reads(cast::reads_as_date) => As::DateTime,
                _ => numbers,
            };
        }
        return match t.ty.kind {
            Kind::Time if reads(cast::reads_as_time) => As::Time,
            Kind::Time => As::Str(collation),
            _ => As::DateTime,
        };
    }
    if textual(x) && textual(y) || x.kind == Kind::Geometry && y.kind == Kind::Geometry {
        return As::Str(collation);
    }
    if x.is_integer() && y.is_integer() {
        return As::Int;
    }
    // An integer column and a constant text of an integer: exact, past 2^53 too.
    let whole = |c: &Arg, k: &Arg| c.column && c.ty.is_integer() && matches!(&k.value, Some(Value::Bytes(v)) if std::str::from_utf8(v).is_ok_and(|s| s.parse::<i128>().is_ok()));
    let decimal = |c: &Arg, k: &Arg| c.column && c.ty.kind == Kind::Decimal && k.ty.is_string() && k.value.is_some();
    if whole(a, b) || whole(b, a) || decimal(a, b) || decimal(b, a) { As::Decimal } else { numbers }
}

/// What `read` makes of a value of a row. When it warns that the value doesn't fit, a strict change ends: it must not take
/// or leave a row for a value that says nothing.
fn fitting<T>(varies: bool, env: &mut Env, read: impl FnOnce(&mut Env) -> Result<T>) -> Result<T> {
    let before = env.warnings.count;
    let made = read(env)?;
    if varies && env.writing && env.mode.strict && env.warnings.count > before {
        let said = env.warnings.kept.last().map_or_else(|| "Incorrect datetime value".into(), |w| w.message.clone());
        return Err(Error::new(1292, said));
    }
    Ok(made)
}

/// A number that is looked for among dates or times has to be one, in a strict change. (0 is the zero date.)
fn says_a(kind: Kind, v: &Value, t: &Type, env: &mut Env) -> Result<()> {
    if v.is_null() {
        return Ok(());
    }
    // (A year is the number it is there.)
    let t = if t.kind == Kind::Year { &Type::new(Kind::BigInt) } else { t };
    if cast::to_f64(v, t, env)? == 0.0 {
        return Ok(());
    }
    let said = std::mem::take(&mut env.warnings);
    env.writing = false;
    let made = if kind == Kind::Time { cast::to_time(v, t, env).map(|t| t.is_some()) } else { cast::to_datetime(v, t, env).map(|d| d.is_some()) };
    env.writing = true;
    let doubts = std::mem::replace(&mut env.warnings, said).count;
    if made? && doubts == 0 {
        return Ok(());
    }
    let what = match kind {
        Kind::Date => "date",
        Kind::Time => "time",
        _ => "datetime",
    };
    let text = String::from_utf8_lossy(&cast::to_text(v, t, env)).into_owned();
    Err(Error::new(1292, format!("Incorrect {what} value: '{text}'")))
}

fn date_side(v: &Value, t: &Type, other: Kind, constant: bool, env: &mut Env) -> Result<crate::temporal::DateTime> {
    match v {
        Value::DateTime(d) => Ok(*d),
        Value::Timestamp(x) => Ok(timestamp_local(*x, &env.zone)),
        // A year is before all its days, and equals none.
        Value::UInt(y) if t.kind == Kind::Year => Ok(crate::temporal::DateTime { year: *y as u16, month: 0, day: 0, hour: 0, minute: 0, second: 0, micros: 0 }),
        _ => cast::to_datetime_checked(v, t, other, constant, env),
    }
}

fn year_side(v: &Value, t: &Type, env: &mut Env) -> Result<i128> {
    if t.is_temporal() { Ok(cast::to_datetime(v, t, env)?.map_or(0, |d| d.year as i128)) } else { cast::to_i128(v, t, env) }
}

fn json_side(v: &Value, t: &Type, env: &mut Env) -> Result<std::sync::Arc<Doc>> {
    match v {
        Value::Json(j) => Ok(j.clone()),
        _ => cast::to_json_scalar(v, t, env),
    }
}

/// `ORDER BY`'s order of two values of one type: NULL first.
pub fn order(a: &Value, b: &Value, t: &Type) -> Ordering {
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Less,
        (_, Value::Null) => Ordering::Greater,
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::UInt(x), Value::UInt(y)) => x.cmp(y),
        (Value::Real(x), Value::Real(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Value::Decimal(x), Value::Decimal(y)) => x.cmp(y),
        (Value::Bytes(x), Value::Bytes(y)) => t.collation.compare(x, y),
        (Value::DateTime(x), Value::DateTime(y)) => x.cmp(y),
        (Value::Timestamp(x), Value::Timestamp(y)) => x.cmp(y),
        (Value::Time(x), Value::Time(y)) => x.cmp(y),
        (Value::Json(x), Value::Json(y)) => x.compare(y),
        // Never of one type; a number is all that can still be compared.
        _ => number(a).cmp(&number(b)),
    }
}

fn number(v: &Value) -> Decimal {
    match v {
        Value::Int(x) => (*x).into(),
        Value::UInt(x) => (*x).into(),
        Value::Decimal(d) => *d,
        Value::Real(r) => Decimal::from_f64(*r).unwrap_or(Decimal::ZERO),
        _ => Decimal::ZERO,
    }
}

/// The type two or more expressions have together: UNION's columns, CASE's and COALESCE's results.
/// `None` for no types.
pub fn unify<'a>(types: impl IntoIterator<Item = &'a Type>, collation: Collation) -> Option<Type> {
    types.into_iter().cloned().reduce(|a, b| unify2(&a, &b, collation))
}

/// Digits before and after the point an exact number has at most.
fn digits(t: &Type) -> (u32, u8) {
    match t.kind {
        Kind::Decimal => (t.length - t.scale as u32, t.scale),
        Kind::Bit => (t.length, 0),
        _ => (t.length.saturating_sub((!t.unsigned) as u32).max(1), 0),
    }
}

fn unify2(a: &Type, b: &Type, collation: Collation) -> Type {
    if a.kind == Kind::Null {
        return b.clone();
    }
    if b.kind == Kind::Null || a == b {
        return a.clone();
    }
    if a.kind == Kind::Bit && b.kind == Kind::Bit {
        return if a.length >= b.length { a.clone() } else { b.clone() };
    }
    let nullless = |k: Kind| -> u8 {
        match k {
            Kind::TinyInt => 1,
            Kind::Year | Kind::SmallInt => 2,
            Kind::MediumInt => 3,
            Kind::Int => 4,
            _ => 5,
        }
    };
    if a.is_integer() && b.is_integer() && a.kind != Kind::Bit && b.kind != Kind::Bit {
        if a.unsigned == b.unsigned {
            let mut t = if nullless(a.kind) >= nullless(b.kind) { a.clone() } else { b.clone() };
            t.length = a.length.max(b.length);
            t.zerofill = false;
            return t;
        }
        // The signed one must also hold the unsigned one's range.
        let (s, u) = if a.unsigned { (b, a) } else { (a, b) };
        let kind = match nullless(s.kind).max(nullless(u.kind) + 1) {
            2 => Kind::SmallInt,
            3 => Kind::MediumInt,
            4 => Kind::Int,
            5 => Kind::BigInt,
            _ => return Type::decimal(20, 0),
        };
        return Type { length: a.length.max(b.length), ..Type::new(kind) };
    }
    let exact = |t: &Type| t.is_integer() || t.kind == Kind::Decimal;
    if exact(a) && exact(b) {
        let ((ai, asc), (bi, bsc)) = (digits(a), digits(b));
        let scale = asc.max(bsc);
        let mut t = Type::decimal((ai.max(bi) + scale as u32).min(65), scale);
        t.unsigned = a.unsigned && b.unsigned;
        return t;
    }
    if a.is_numeric() && b.is_numeric() {
        // A FLOAT holds the integers of few digits.
        let float = |t: &Type| t.kind == Kind::Float || t.is_integer() && digits(t).0 <= 7;
        let decimals = if a.scale == NOT_FIXED || b.scale == NOT_FIXED { NOT_FIXED } else { a.scale.max(b.scale) };
        return Type { scale: decimals, ..Type::new(if float(a) && float(b) { Kind::Float } else { Kind::Double }) };
    }
    if a.is_temporal() && b.is_temporal() {
        if a.kind == b.kind {
            return if a.scale >= b.scale { a.clone() } else { b.clone() };
        }
        return Type::temporal(Kind::DateTime, a.scale.max(b.scale));
    }
    if a.kind == Kind::Json && b.kind == Kind::Json {
        return a.clone();
    }
    // Anything else is a string wide enough for either's text.
    let chars = |t: &Type| if t.is_blob() { t.length / t.charset().max_len() } else { cast::text_width(t) };
    let c = if a.is_string() && b.is_string() || !(a.is_binary() || b.is_binary()) { collation } else { Collation::BINARY };
    if a.is_blob() || b.is_blob() || a.kind == Kind::Json || b.kind == Kind::Json {
        let bytes = [a, b].iter().map(|t| if t.kind == Kind::LongText { t.length } else { cast::text_width(t).saturating_mul(c.charset().max_len()) }).max().unwrap_or(0);
        return if bytes > 65_535 { Type::string(Kind::LongText, bytes.min(u32::MAX - 3), c) } else { cast::text_type(bytes, c) };
    }
    // Characters of the other set, as bytes.
    let wide = |t: &Type| if c == Collation::BINARY && t.is_string() { chars(t).saturating_mul(t.charset().max_len()) } else { chars(t) };
    let n = wide(a).max(wide(b));
    let both_char = a.kind == Kind::Char && b.kind == Kind::Char && a.length == b.length;
    Type::string(if both_char { Kind::Char } else { Kind::VarChar }, n, c)
}
