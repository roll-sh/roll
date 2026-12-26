//! Comparing two values, whatever their types.

use crate::cast;
use crate::collation::Collation;
use crate::decimal::Decimal;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::json::Json;
use crate::types::{Kind, Type};
use crate::value::{Value, timestamp_local};
use std::cmp::Ordering;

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

/// The collation two strings are compared or joined in. 1267 when they don't mix.
pub fn mix(a: (Collation, Coercibility), b: (Collation, Coercibility), what: &str) -> Result<(Collation, Coercibility)> {
    use Coercibility::*;
    if a.0 == b.0 {
        return Ok((a.0, a.1.min(b.1)));
    }
    let clash = || {
        let name = |c: Coercibility| match c {
            Explicit => "EXPLICIT",
            None => "NONE",
            Implicit => "IMPLICIT",
            System => "SYSCONST",
            Literal => "COERCIBLE",
            Numeric => "NUMERIC",
            Ignorable => "IGNORABLE",
        };
        Error::new(1267, format!("Illegal mix of collations ({},{}) and ({},{}) for operation '{what}'", a.0.name(), name(a.1), b.0.name(), name(b.1)))
    };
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
    /// A string or number against a DATE, DATETIME or TIMESTAMP that isn't text.
    DateTime,
    Time,
    Json,
}

/// Compares values of two types; made once for a query, used for each row.
#[derive(Clone, Debug)]
pub struct Comparator {
    pub by: As,
    a: Type,
    b: Type,
}

impl Comparator {
    /// `collation` is what [`mix`] answered, for when both sides are strings.
    pub fn new(a: &Type, b: &Type, collation: Collation) -> Comparator {
        let textual = |t: &Type| t.is_string() || matches!(t.kind, Kind::Enum | Kind::Set);
        let by = if a.kind == Kind::Null || b.kind == Kind::Null {
            As::Null
        } else if a.kind == Kind::Json || b.kind == Kind::Json {
            As::Json
        } else if a.has_date() || b.has_date() {
            As::DateTime
        } else if a.kind == Kind::Time || b.kind == Kind::Time {
            As::Time
        } else if textual(a) && textual(b) || a.kind == Kind::Geometry && b.kind == Kind::Geometry {
            As::Str(collation)
        } else if a.is_integer() && b.is_integer() {
            As::Int
        } else if (a.is_integer() || a.kind == Kind::Decimal) && (b.is_integer() || b.kind == Kind::Decimal) {
            As::Decimal
        } else {
            As::Real
        };
        Comparator { by, a: a.clone(), b: b.clone() }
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
        Comparator { by, a: t.clone(), b: t.clone() }
    }

    /// `None` when a side is NULL.
    pub fn compare(&self, a: &Value, b: &Value, env: &mut Env) -> Result<Option<Ordering>> {
        // The cases a scan is made of.
        match (a, b) {
            (Value::Null, _) | (_, Value::Null) => return Ok(None),
            (Value::Int(x), Value::Int(y)) if self.by == As::Int => return Ok(Some(x.cmp(y))),
            (Value::UInt(x), Value::UInt(y)) if self.by == As::Int => return Ok(Some(x.cmp(y))),
            (Value::Bytes(x), Value::Bytes(y)) => {
                if let As::Str(c) = self.by {
                    if self.a.charset() == c.charset() && self.b.charset() == c.charset() {
                        return Ok(Some(c.compare(x, y)));
                    }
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
                let (x, y) = (cast::to_f64(a, &self.a, env)?, cast::to_f64(b, &self.b, env)?);
                x.partial_cmp(&y).unwrap_or(Ordering::Equal)
            }
            As::Str(c) => {
                let x = cast::to_collation(a, &self.a, c, env)?;
                let y = cast::to_collation(b, &self.b, c, env)?;
                c.compare(&x, &y)
            }
            As::DateTime => {
                let x = date_side(a, &self.a, self.b.kind, env)?;
                let y = date_side(b, &self.b, self.a.kind, env)?;
                x.cmp(&y)
            }
            As::Time => {
                match (cast::to_time(a, &self.a, env)?, cast::to_time(b, &self.b, env)?) {
                    (Some(x), Some(y)) => x.cmp(&y),
                    _ => return Ok(None),
                }
            }
            As::Json => json_side(a, &self.a, env)?.compare(&*json_side(b, &self.b, env)?),
        }))
    }
}

fn date_side(v: &Value, t: &Type, other: Kind, env: &mut Env) -> Result<crate::temporal::DateTime> {
    match v {
        Value::DateTime(d) => Ok(*d),
        Value::Timestamp(x) => Ok(timestamp_local(*x, &env.zone)),
        // The server refuses a text that is no date here rather than guess (8.0.16 on).
        _ => cast::to_datetime_checked(v, t, other, env),
    }
}

fn json_side(v: &Value, t: &Type, env: &mut Env) -> Result<std::sync::Arc<Json>> {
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

fn digits(t: &Type) -> (u32, u8) {
    match t.kind {
        Kind::Decimal => (t.length - t.scale as u32, t.scale),
        Kind::TinyInt => (3, 0),
        Kind::SmallInt => (5, 0),
        Kind::MediumInt => (if t.unsigned { 8 } else { 7 }, 0),
        Kind::Int => (10, 0),
        Kind::Year => (4, 0),
        Kind::Bit => (20, 0),
        _ => (if t.unsigned { 20 } else { 19 }, 0),
    }
}

fn unify2(a: &Type, b: &Type, collation: Collation) -> Type {
    if a.kind == Kind::Null {
        return b.clone();
    }
    if b.kind == Kind::Null || a == b {
        return a.clone();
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
        let rank = nullless(s.kind).max(nullless(u.kind) + 1);
        return match rank {
            2 => Type::new(Kind::SmallInt),
            3 => Type::new(Kind::MediumInt),
            4 => Type::new(Kind::Int),
            5 => Type::new(Kind::BigInt),
            _ => Type::decimal(20, 0),
        };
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
        let both_float = a.kind == Kind::Float && b.kind == Kind::Float;
        return if both_float { Type::new(Kind::Float) } else { Type::double() };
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
    let c = if a.is_binary() || b.is_binary() { Collation::BINARY } else { collation };
    if a.is_blob() || b.is_blob() || a.kind == Kind::Json || b.kind == Kind::Json {
        let bytes = [a, b].iter().map(|t| if t.is_blob() { t.length } else { cast::text_width(t).saturating_mul(c.charset().max_len()) }).max().unwrap_or(0);
        return cast::text_type(bytes, c);
    }
    let n = chars(a).max(chars(b));
    let both_char = a.kind == Kind::Char && b.kind == Kind::Char && a.length == b.length;
    Type::string(if both_char { Kind::Char } else { Kind::VarChar }, n, c)
}
