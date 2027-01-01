//! Operators: arithmetic, bits, comparison, logic, LIKE.

use super::{Call, Def, def};
use crate::cast;
use crate::collation::Like;
use crate::compare::{As, Comparator};
use crate::decimal::{Decimal, MAX_PRECISION, MAX_SCALE};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::{Kind, NOT_FIXED, Type};
use crate::value::Value;
use std::cmp::Ordering;
use std::sync::Arc;

pub(super) static DEFS: &[Def] = &[
    def("+", 2, 2, arithmetic, add),
    def("-", 2, 2, arithmetic, sub),
    def("*", 2, 2, arithmetic, mul),
    def("/", 2, 2, arithmetic, div),
    def("div", 2, 2, int_div_type, int_div),
    def("%", 2, 2, arithmetic, rem),
    def("mod", 2, 2, arithmetic, rem),
    def("neg", 1, 1, neg_type, neg),
    def("&", 2, 2, bits_type, bit_and),
    def("|", 2, 2, bits_type, bit_or),
    def("^", 2, 2, bits_type, bit_xor),
    def("<<", 2, 2, bits_type, shift_left),
    def(">>", 2, 2, bits_type, shift_right),
    def("~", 1, 1, bits_type, bit_not),
    def("=", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_eq)),
    def("<>", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_ne)),
    def("<", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_lt)),
    def("<=", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_le)),
    def(">", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_gt)),
    def(">=", 2, 2, comparison, |c, a, e| compared(c, a, e, Ordering::is_ge)),
    def("<=>", 2, 2, comparison, null_safe).nulls(),
    def("between", 3, 3, between_type, between).nulls(),
    def("in", 2, usize::MAX, in_type, is_in).nulls(),
    def("and", 2, usize::MAX, logic, and).nulls(),
    def("or", 2, usize::MAX, logic, or).nulls(),
    def("xor", 2, 2, logic, xor),
    def("not", 1, 1, logic, not),
    def("is null", 1, 1, never_null, |_, a, _| Ok(Value::bool(a[0].is_null()))).nulls(),
    def("is not null", 1, 1, never_null, |_, a, _| Ok(Value::bool(!a[0].is_null()))).nulls(),
    def("is true", 1, 1, never_null, |c, a, e| Ok(Value::bool(cast::to_bool(&a[0], c.arg(0), e)? == Some(true)))).nulls(),
    def("is false", 1, 1, never_null, |c, a, e| Ok(Value::bool(cast::to_bool(&a[0], c.arg(0), e)? == Some(false)))).nulls(),
    def("like", 2, 3, like_type, like),
];

fn logic(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = boolean();
    c.nullable = c.args.iter().any(|a| a.nullable);
    Ok(())
}

pub(super) fn boolean() -> Type {
    Type { length: 1, ..Type::new(Kind::BigInt) }
}

fn never_null(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = boolean();
    c.nullable = false;
    Ok(())
}

/// What arithmetic makes of an operand: dates and times are numbers.
pub(crate) fn numeric(t: &Type) -> Type {
    match t.kind {
        Kind::Null => Type { length: 23, scale: 0, ..Type::double() },
        _ if t.literal_bits => Type { length: (t.length * 2).clamp(3, 20) + (!t.unsigned) as u32, ..Type::int(Kind::BigInt, t.unsigned) },
        Kind::Date => Type { length: 9, ..Type::new(Kind::BigInt) },
        Kind::DateTime | Kind::Timestamp if t.scale > 0 => Type::decimal(14 + t.scale as u32, t.scale),
        Kind::Time if t.scale > 0 => Type::decimal(7 + t.scale as u32, t.scale),
        Kind::DateTime | Kind::Timestamp => Type { length: 15, ..Type::new(Kind::BigInt) },
        Kind::Time => Type { length: 8, ..Type::new(Kind::BigInt) },
        _ if t.is_integer() || t.kind == Kind::Decimal => t.clone(),
        // A number of decimals that was asked for goes on.
        _ if t.is_real() => Type { length: 23, scale: t.scale, ..Type::double() },
        _ => real_type(),
    }
}

/// A computed DOUBLE.
pub(super) fn real_type() -> Type {
    Type { length: 23, ..Type::double() }
}

/// Digits before the point an exact operand has at most.
fn whole_digits(t: &Type) -> u32 {
    if t.kind == Kind::Decimal { t.length - t.scale as u32 } else { t.length.saturating_sub((!t.unsigned) as u32).clamp(1, 21) }
}

fn arithmetic(c: &mut Call, env: &Env) -> Result<()> {
    let (a, b) = (numeric(c.arg(0)), numeric(c.arg(1)));
    let op = c.def.name;
    let unsigned = a.unsigned || b.unsigned;
    if a.is_real() || b.is_real() {
        let mut t = real_type();
        if a.scale != NOT_FIXED && b.scale != NOT_FIXED {
            t.scale = match op {
                "/" => a.scale + env.div_precision_increment,
                _ => a.scale.max(b.scale),
            }.min(NOT_FIXED);
        }
        t.unsigned = matches!(op, "%" | "mod") && a.unsigned;
        c.ty = t;
        return Ok(());
    }
    let (wa, wb) = (whole_digits(&a), whole_digits(&b));
    if op == "/" {
        let scale = (a.scale as u32 + env.div_precision_increment as u32).min(MAX_SCALE as u32) as u8;
        c.ty = Type::decimal((wa + b.scale as u32 + scale as u32).min(MAX_PRECISION), scale);
        return Ok(());
    }
    if a.is_integer() && b.is_integer() {
        c.ty = Type::int(Kind::BigInt, match op {
            "-" => unsigned && !env.mode.no_unsigned_subtraction,
            "%" | "mod" => a.unsigned,
            _ => unsigned,
        });
        // A remainder's sign has a place even where it can't have one.
        c.ty.length = match op {
            "*" => wa + wb + (!c.ty.unsigned) as u32,
            "%" | "mod" => wa.max(wb) + 1,
            _ => wa.max(wb) + 1 + (!c.ty.unsigned) as u32,
        };
        return Ok(());
    }
    let scale = if op == "*" { (a.scale + b.scale).min(MAX_SCALE) } else { a.scale.max(b.scale) };
    let precision = match op {
        "*" => wa + wb + scale as u32,
        "%" | "mod" => (wa + a.scale as u32).max(wb + b.scale as u32),
        _ => wa.max(wb) + 1 + scale as u32,
    };
    c.ty = Type::decimal(precision.min(MAX_PRECISION), scale);
    c.ty.unsigned = a.unsigned && (b.unsigned || matches!(op, "%" | "mod"));
    Ok(())
}

fn integer(c: &Call, v: i128) -> Result<Value> {
    if c.ty.unsigned {
        u64::try_from(v).map(Value::UInt).map_err(|_| c.out_of_range("BIGINT UNSIGNED"))
    } else {
        i64::try_from(v).map(Value::Int).map_err(|_| c.out_of_range("BIGINT"))
    }
}

pub(super) fn real(c: &Call, v: f64) -> Result<Value> {
    if v.is_finite() { Ok(Value::Real(v)) } else { Err(c.out_of_range("DOUBLE")) }
}

type Ints = fn(i128, i128) -> i128;
type Reals = fn(f64, f64) -> f64;
type Decimals = fn(&Decimal, &Decimal) -> Result<Decimal, crate::decimal::Overflow>;

fn compute(c: &Call, a: &[Value], env: &mut Env, ints: Ints, reals: Reals, decimals: Decimals) -> Result<Value> {
    if c.ty.is_real() {
        let (x, y) = (cast::to_f64(&a[0], c.arg(0), env)?, cast::to_f64(&a[1], c.arg(1), env)?);
        return real(c, reals(x, y));
    }
    if let (Value::Int(x), Value::Int(y), true) = (&a[0], &a[1], c.ty.is_integer()) {
        return integer(c, ints(*x as i128, *y as i128));
    }
    // (In a text column a moment with parts of a second has all six digits of them, and one without has none.)
    let mut side = |n: usize| match c.arg(n) {
        t if c.kept && t.scale > 0 && matches!(t.kind, Kind::DateTime | Kind::Timestamp) => {
            let all = cast::to_decimal(&a[n], &Type { scale: 6, ..t.clone() }, env)?;
            Ok(all.truncate(0).ok().filter(|whole| *whole == all).unwrap_or(all))
        }
        t => cast::to_decimal(&a[n], t, env),
    };
    let (x, y) = (side(0)?, side(1)?);
    if c.ty.is_integer() {
        return integer(c, ints(x.to_i128().unwrap_or(0), y.to_i128().unwrap_or(0)));
    }
    decimals(&x, &y).map(Value::Decimal).map_err(|_| c.out_of_range("DECIMAL"))
}

fn add(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    compute(c, a, env, |x, y| x + y, |x, y| x + y, Decimal::add)
}

fn sub(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    compute(c, a, env, |x, y| x - y, |x, y| x - y, Decimal::sub)
}

fn mul(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    compute(c, a, env, |x, y| x.saturating_mul(y), |x, y| x * y, Decimal::mul)
}

pub(super) fn by_zero(env: &mut Env) -> Result<Value> {
    if env.mode.error_for_division_by_zero {
        env.strict(1365, "Division by 0")?;
    }
    Ok(Value::Null)
}

fn div(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if c.ty.is_real() {
        let (x, y) = (cast::to_f64(&a[0], c.arg(0), env)?, cast::to_f64(&a[1], c.arg(1), env)?);
        return if y == 0.0 { by_zero(env) } else { real(c, x / y) };
    }
    let (x, y) = (cast::to_decimal(&a[0], c.arg(0), env)?, cast::to_decimal(&a[1], c.arg(1), env)?);
    match x.div(&y, digits_of_quotient(&x, &y, env)) {
        None => by_zero(env),
        Some(r) => r.map(Value::Decimal).map_err(|_| c.out_of_range("DECIMAL")),
    }
}

/// Digits past the type's are kept for what is computed with it: 1/3*3 is 1.0000. The server
/// keeps them in groups of nine, and what is free in the operands' last groups counts for the
/// increment. (Measured: 2,400 pairs of scales and increments.) The digits that count are those the values have: one that was sent, or that
/// COALESCE chose, may have fewer than its type says, and the quotient then too.
pub(crate) fn digits_of_quotient(x: &Decimal, y: &Decimal, env: &Env) -> u8 {
    let groups = |s: u32| s.div_ceil(9) * 9;
    let (a, b) = (x.scale() as u32, y.scale() as u32);
    let whole = groups(a) + groups(b);
    let more = (env.div_precision_increment as u32).saturating_sub(whole - a - b);
    (whole + groups(more)).min(MAX_SCALE as u32) as u8
}

fn int_div_type(c: &mut Call, _: &Env) -> Result<()> {
    let (a, b) = (numeric(c.arg(0)), numeric(c.arg(1)));
    c.ty = Type::int(Kind::BigInt, a.unsigned || b.unsigned);
    // The dividend's digits before the point and the divisor's after it; of a text all it has.
    let whole = |t: &Type, n: &Type| if t.kind == Kind::Null { 0 } else if t.is_string() && !t.literal_bits || matches!(t.kind, Kind::Enum | Kind::Set) { cast::text_width(t) } else { whole_digits(n) };
    let after = |t: &Type, n: &Type| if t.is_string() && !t.literal_bits { cast::text_width(t) } else if n.scale == NOT_FIXED { 0 } else { n.scale as u32 };
    let real = |t: &Type| t.is_real() || t.kind == Kind::Json;
    let digits = whole(c.arg(0), &a).saturating_add(after(c.arg(1), &b)).saturating_add((!c.ty.unsigned) as u32);
    c.ty.length = if real(c.arg(0)) || real(c.arg(1)) { 21 + (!c.ty.unsigned) as u32 } else { digits.min(21 + (!c.ty.unsigned) as u32) };
    Ok(())
}

fn int_div(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (x, y) = (cast::to_decimal(&a[0], c.arg(0), env)?, cast::to_decimal(&a[1], c.arg(1), env)?);
    match x.div(&y, 0) {
        None => by_zero(env),
        Some(q) => integer(c, q.ok().and_then(|q| q.to_i128()).unwrap_or(i128::MAX)),
    }
}

fn rem(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if c.ty.is_real() {
        let (x, y) = (cast::to_f64(&a[0], c.arg(0), env)?, cast::to_f64(&a[1], c.arg(1), env)?);
        return if y == 0.0 { by_zero(env) } else { real(c, x % y) };
    }
    let (x, y) = (cast::to_decimal(&a[0], c.arg(0), env)?, cast::to_decimal(&a[1], c.arg(1), env)?);
    match x.rem(&y) {
        None => by_zero(env),
        Some(Ok(r)) if c.ty.is_integer() => integer(c, r.to_i128().unwrap_or(0)),
        Some(r) => r.map(Value::Decimal).map_err(|_| c.out_of_range("DECIMAL")),
    }
}

fn neg_type(c: &mut Call, _: &Env) -> Result<()> {
    let t = c.arg(0);
    let a = if t.literal_bits || t.is_temporal() { Type { length: 17 + t.scale as u32, scale: t.scale, ..Type::double() } } else { numeric(t) };
    c.ty = match a.kind {
        Kind::Decimal => Type { unsigned: false, zerofill: false, ..a },
        _ if a.is_real() => Type { unsigned: false, ..a },
        // -9223372036854775808 is a BIGINT though its digits alone are not.
        _ => {
            let big = matches!(&c.args[0].value, Some(Value::UInt(n)) if *n >= 1 << 63) || matches!(&c.args[0].value, Some(Value::Int(i64::MIN)));
            if big { Type::decimal(a.length.max(20), 0) } else { Type { length: a.length + a.unsigned as u32, ..Type::new(Kind::BigInt) } }
        }
    };
    Ok(())
}

fn neg(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if c.ty.is_real() {
        return Ok(Value::Real(-cast::to_f64(&a[0], c.arg(0), env)?));
    }
    let d = -cast::to_decimal(&a[0], c.arg(0), env)?;
    if c.ty.is_integer() { integer(c, d.to_i128().unwrap_or(i128::MAX)) } else { Ok(Value::Decimal(d)) }
}

/// Bits of two binary strings (not literals) are worked on byte by byte, others as 64-bit numbers.
fn bits_type(c: &mut Call, _: &Env) -> Result<()> {
    let binary = |i: usize| c.args.get(i).is_some_and(|a| a.ty.is_binary());
    let shift = matches!(c.def.name, "<<" | ">>");
    let one = shift || c.args.len() == 1;
    let literals = c.args.iter().take(if one { 1 } else { 2 }).all(|a| a.ty.literal_bits);
    c.ty = if !literals && binary(0) && (one || binary(1)) {
        Type { literal_bits: false, unsigned: false, ..c.args[0].ty.clone() }
    } else {
        Type { length: 21, ..Type::int(Kind::BigInt, true) }
    };
    Ok(())
}

fn bits(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<u64> {
    cast::to_bits(&a[i], c.arg(i), env)
}

fn bitwise(c: &Call, a: &[Value], env: &mut Env, f: fn(u64, u64) -> u64) -> Result<Value> {
    if let (true, Value::Bytes(x), Value::Bytes(y)) = (c.ty.is_string(), &a[0], &a[1]) {
        if x.len() != y.len() {
            return Err(Error::new(3513, "Binary operands of bitwise operators must be of equal length"));
        }
        return Ok(Value::Bytes(x.iter().zip(y.iter()).map(|(x, y)| f(*x as u64, *y as u64) as u8).collect::<Vec<u8>>().into()));
    }
    Ok(Value::UInt(f(bits(c, a, 0, env)?, bits(c, a, 1, env)?)))
}

fn bit_and(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    bitwise(c, a, env, |x, y| x & y)
}

fn bit_or(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    bitwise(c, a, env, |x, y| x | y)
}

fn bit_xor(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    bitwise(c, a, env, |x, y| x ^ y)
}

fn bit_not(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let (true, Value::Bytes(x)) = (c.ty.is_string(), &a[0]) {
        return Ok(Value::Bytes(x.iter().map(|b| !b).collect::<Vec<u8>>().into()));
    }
    Ok(Value::UInt(!bits(c, a, 0, env)?))
}

fn shift(c: &Call, a: &[Value], env: &mut Env, left: bool) -> Result<Value> {
    let n = bits(c, a, 1, env)?;
    if let (true, Value::Bytes(x)) = (c.ty.is_string(), &a[0]) {
        let (skip, part) = ((n / 8).min(x.len() as u64) as usize, (n % 8) as u32);
        let at = |i: Option<usize>| i.and_then(|i| x.get(i)).copied().unwrap_or(0) as u32;
        let out: Vec<u8> = (0..x.len()).map(|i| {
            if left {
                ((at(Some(i + skip)) << part) | (at(Some(i + skip + 1)) >> (8 - part))) as u8
            } else {
                ((at(i.checked_sub(skip)) >> part) | (at(i.checked_sub(skip + 1)) << (8 - part))) as u8
            }
        }).collect();
        return Ok(Value::bytes(out));
    }
    let x = bits(c, a, 0, env)?;
    Ok(Value::UInt(match u32::try_from(n) {
        Ok(n) if n < 64 => if left { x << n } else { x >> n },
        _ => 0,
    }))
}

fn shift_left(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    shift(c, a, env, true)
}

fn shift_right(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    shift(c, a, env, false)
}

fn comparison(c: &mut Call, env: &Env) -> Result<()> {
    c.ty = boolean();
    c.nullable = c.def.null_in && c.args.iter().any(|a| a.nullable);
    c.mix_args(&[0, 1], env)?;
    c.data = Some(Arc::new(comparator(c, 0, 1)));
    c.coercibility = crate::compare::Coercibility::Numeric;
    Ok(())
}

/// Compares argument `i` with argument `j`.
fn comparator(c: &Call, i: usize, j: usize) -> Comparator {
    Comparator::new(&c.args[i], &c.args[j], c.collation)
}

fn compared(c: &Call, a: &[Value], env: &mut Env, test: fn(Ordering) -> bool) -> Result<Value> {
    let cmp = c.data::<Comparator>().expect("comparison binds it");
    Ok(cmp.compare(&a[0], &a[1], env)?.map_or(Value::Null, |o| Value::bool(test(o))))
}

fn null_safe(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() || a[1].is_null() {
        return Ok(Value::bool(a[0].is_null() && a[1].is_null()));
    }
    compared(c, a, env, Ordering::is_eq)
}

fn between_type(c: &mut Call, env: &Env) -> Result<()> {
    c.ty = boolean();
    c.mix_args(&[0, 1, 2], env)?;
    c.data = Some(Arc::new(Comparator::between(&c.args[0], &c.args[1], &c.args[2], c.collation)));
    Ok(())
}

fn between(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let [lo, hi] = c.data::<[Comparator; 2]>().expect("between binds it");
    let x = lo.compare(&a[0], &a[1], env)?.map(Ordering::is_ge);
    let y = hi.compare(&a[0], &a[2], env)?.map(Ordering::is_le);
    Ok(match (x, y) {
        (Some(false), _) | (_, Some(false)) => Value::bool(false),
        (Some(true), Some(true)) => Value::bool(true),
        _ => Value::Null,
    })
}

fn in_type(c: &mut Call, env: &Env) -> Result<()> {
    c.ty = boolean();
    c.mix_args(&(0..c.args.len()).collect::<Vec<_>>(), env)?;
    c.data = Some(Arc::new((1..c.args.len()).map(|i| if c.args.len() > 2 { comparator(c, 0, i).lenient() } else { comparator(c, 0, i) }).collect::<Vec<_>>()));
    Ok(())
}

fn is_in(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Null);
    }
    let cmps = c.data::<Vec<Comparator>>().expect("in binds it");
    let mut null = false;
    for (cmp, v) in cmps.iter().zip(&a[1..]) {
        match cmp.compare(&a[0], v, env)? {
            Some(Ordering::Equal) => return Ok(Value::bool(true)),
            None => null = true,
            _ => {}
        }
    }
    Ok(if null { Value::Null } else { Value::bool(false) })
}

fn and(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut null = false;
    for (v, t) in a.iter().zip(&c.args) {
        match cast::to_bool(v, &t.ty, env)? {
            Some(false) => return Ok(Value::bool(false)),
            None => null = true,
            _ => {}
        }
    }
    Ok(if null { Value::Null } else { Value::bool(true) })
}

fn or(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut null = false;
    for (v, t) in a.iter().zip(&c.args) {
        match cast::to_bool(v, &t.ty, env)? {
            Some(true) => return Ok(Value::bool(true)),
            None => null = true,
            _ => {}
        }
    }
    Ok(if null { Value::Null } else { Value::bool(false) })
}

fn xor(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    Ok(Value::bool(cast::to_bool(&a[0], c.arg(0), env)? != cast::to_bool(&a[1], c.arg(1), env)?))
}

fn not(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let Value::Json(j) = &a[0] {
        env.warn(3986, "Evaluating a JSON value in SQL boolean context does an implicit comparison against JSON integer 0; if this is not what you want, consider converting JSON to a SQL numeric type with JSON_VALUE RETURNING");
        return Ok(Value::bool(***j == crate::json::Json::Int(0)));
    }
    Ok(Value::bool(cast::to_bool(&a[0], c.arg(0), env)? == Some(false)))
}

/// `like(text, pattern[, escape])`: a constant pattern is read once.
fn like_type(c: &mut Call, env: &Env) -> Result<()> {
    c.ty = boolean();
    c.mix_args(&[0, 1], env)?;
    let (Some(p), e) = (c.args[1].value.clone(), c.args.get(2)) else { return Ok(()) };
    if p.is_null() || e.is_some_and(|e| e.value.as_ref().is_none_or(Value::is_null)) {
        return Ok(());
    }
    let mut scratch = env.clone();
    let values = [Value::Null, p, e.and_then(|e| e.value.clone()).unwrap_or_default()];
    c.data = Some(Arc::new(pattern(c, &values, &mut scratch)?));
    Ok(())
}

fn pattern(c: &Call, a: &[Value], env: &mut Env) -> Result<Like> {
    let p = cast::to_collation(&a[1], c.arg(1), c.collation, env)?;
    let escape = match c.args.get(2) {
        None => Some('\\'),
        Some(e) => {
            let s = cast::text_of(&a[2], &e.ty, env)?;
            let mut chars = cast::text_collation(&e.ty, env).charset().iter(&s);
            let first = chars.next();
            if chars.next().is_some() {
                return Err(Error::new(1210, "Incorrect arguments to ESCAPE"));
            }
            first
        }
    };
    Like::new_in(&p, escape, c.collation, &mut env.work)
}

impl Call {
    /// Of LIKE: what every text that matches begins with, in the call's collation, whatever the text is
    /// (`args[0]` isn't looked at). `None`: nothing matches, as the pattern is NULL. Of any other function nothing.
    pub fn begins(&self, args: &[Value], env: &mut Env) -> Result<Option<Vec<u8>>> {
        if self.def.name != "like" {
            return Ok(Some(Vec::new()));
        }
        if args[1..].iter().any(Value::is_null) {
            return Ok(None);
        }
        Ok(Some(match self.data::<Like>() {
            Some(p) => p.prefix().0,
            None => pattern(self, args, env)?.prefix().0,
        }))
    }
}

fn like(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = cast::to_collation(&a[0], c.arg(0), c.collation, env)?;
    Ok(Value::bool(match c.data::<Like>() {
        Some(p) => p.matches_in(&s, &mut env.work)?,
        None => pattern(c, a, env)?.matches_in(&s, &mut env.work)?,
    }))
}

/// Loops without a call for each row, for what filters and sums are mostly made of. False when it
/// has none for this call: nothing was appended then.
pub(super) fn batch(c: &Call, columns: &[&[Value]], rows: usize, out: &mut Vec<Value>) -> bool {
    let [a, b] = columns else { return false };
    let at = |col: &&[Value], i: usize| if col.len() == 1 { 0 } else { i };
    let test: fn(Ordering) -> bool = match c.def.name {
        "=" => Ordering::is_eq,
        "<>" => Ordering::is_ne,
        "<" => Ordering::is_lt,
        "<=" => Ordering::is_le,
        ">" => Ordering::is_gt,
        ">=" => Ordering::is_ge,
        "+" | "-" | "*" if c.ty.kind == Kind::BigInt && !c.ty.unsigned => {
            let f: fn(i64, i64) -> Option<i64> = match c.def.name {
                "+" => i64::checked_add,
                "-" => i64::checked_sub,
                _ => i64::checked_mul,
            };
            let start = out.len();
            for i in 0..rows {
                let v = match (&a[at(a, i)], &b[at(b, i)]) {
                    (Value::Int(x), Value::Int(y)) => f(*x, *y).map(Value::Int),
                    (Value::Null, _) | (_, Value::Null) => Some(Value::Null),
                    _ => None,
                };
                // An overflow, or a type this loop isn't for: the ordinary way says what it is.
                let Some(v) = v else {
                    out.truncate(start);
                    return false;
                };
                out.push(v);
            }
            return true;
        }
        _ => return false,
    };
    let Some(by) = c.data::<Comparator>().map(|c| c.by) else { return false };
    let same = |i: usize| c.arg(i).charset() == c.collation.charset();
    let strings = matches!(by, As::Str(_)) && same(0) && same(1);
    let start = out.len();
    for i in 0..rows {
        let o = match (&a[at(a, i)], &b[at(b, i)]) {
            (Value::Int(x), Value::Int(y)) if by == As::Int => x.cmp(y),
            (Value::UInt(x), Value::UInt(y)) if by == As::Int => x.cmp(y),
            (Value::Bytes(x), Value::Bytes(y)) if strings => c.collation.compare(x, y),
            (Value::DateTime(x), Value::DateTime(y)) => x.cmp(y),
            (Value::Decimal(x), Value::Decimal(y)) if by == As::Decimal => x.cmp(y),
            (Value::Null, _) | (_, Value::Null) => {
                out.push(Value::Null);
                continue;
            }
            _ => {
                out.truncate(start);
                return false;
            }
        };
        out.push(Value::bool(test(o)));
    }
    true
}
