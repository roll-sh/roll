//! Numeric functions.

use super::op::real;
use super::string::{ascii, int};
use super::{Call, Def, Volatility, def};
use crate::cast;
use crate::decimal::{Decimal, MAX_PRECISION};
use crate::env::Env;
use crate::error::Result;
use crate::types::{Kind, NOT_FIXED, Type};
use crate::value::Value;

pub(super) static DEFS: &[Def] = &[
    def("abs", 1, 1, abs_type, abs),
    def("ceil", 1, 1, whole_type, |c, a, e| whole(c, a, e, f64::ceil, Decimal::ceil)),
    def("ceiling", 1, 1, whole_type, |c, a, e| whole(c, a, e, f64::ceil, Decimal::ceil)),
    def("floor", 1, 1, whole_type, |c, a, e| whole(c, a, e, f64::floor, Decimal::floor)),
    def("round", 1, 2, round_type, |c, a, e| round(c, a, e, true)),
    def("truncate", 2, 2, round_type, |c, a, e| round(c, a, e, false)),
    def("sign", 1, 1, |c, _| { c.ty = Type { length: 21, ..Type::new(Kind::BigInt) }; Ok(()) }, sign),
    def("sqrt", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; if x < 0.0 { Ok(Value::Null) } else { Ok(Value::Real(x.sqrt())) } }),
    def("pow", 2, 2, double, pow),
    def("power", 2, 2, double, pow),
    def("exp", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; real(c, x.exp()) }),
    def("ln", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; log_of(x, f64::ln, e) }),
    def("log", 1, 2, double, log),
    def("log2", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; log_of(x, f64::log2, e) }),
    def("log10", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; log_of(x, f64::log10, e) }),
    def("pi", 0, 0, |c, _| { c.ty = Type { length: 8, scale: 6, ..Type::double() }; c.nullable = false; Ok(()) }, |_, _, _| Ok(Value::Real(std::f64::consts::PI))),
    def("sin", 1, 1, double, |c, a, e| Ok(Value::Real(num(c, a, 0, e)?.sin()))),
    def("cos", 1, 1, double, |c, a, e| Ok(Value::Real(num(c, a, 0, e)?.cos()))),
    def("tan", 1, 1, double, |c, a, e| Ok(Value::Real(num(c, a, 0, e)?.tan()))),
    def("cot", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; real(c, 1.0 / x.tan()) }),
    def("asin", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; Ok(if x.abs() > 1.0 { Value::Null } else { Value::Real(x.asin()) }) }),
    def("acos", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; Ok(if x.abs() > 1.0 { Value::Null } else { Value::Real(x.acos()) }) }),
    def("atan", 1, 2, double, atan),
    def("atan2", 2, 2, double, atan),
    def("degrees", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; real(c, x * (180.0 / std::f64::consts::PI)) }),
    def("radians", 1, 1, double, |c, a, e| { let x = num(c, a, 0, e)?; real(c, x * (std::f64::consts::PI / 180.0)) }),
    def("rand", 0, 1, |c, e| { c.nullable = false; double(c, e) }, rand).nulls().vol(Volatility::Volatile),
    def("bit_count", 1, 1, super::string::small_int::<21>, bit_count),
    def("crc32", 1, 1, |c, _| { c.ty = Type::int(Kind::BigInt, true); c.ty.length = 10; Ok(()) }, crc32),
    def("format_bytes", 1, 1, |c, e| ascii(c, 11, e), format_bytes),
    def("format_pico_time", 1, 1, |c, e| ascii(c, 11, e), format_time),
];

fn double(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = super::op::real_type();
    Ok(())
}

fn num(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<f64> {
    cast::to_f64(&a[i], c.arg(i), env)
}

/// A double with `digits` after the point: rounded as ROUND does it, then its shortest digits.
pub(super) fn fixed(x: f64, digits: u8) -> String {
    crate::value::fixed_text(round_real(x, digits as i64, true), digits)
}

/// ROUND (or TRUNCATE) of a double: by way of a power of ten, halves to the even digit.
fn round_real(x: f64, n: i64, up: bool) -> f64 {
    if n > 308 || !x.is_finite() {
        return x;
    }
    if n < -308 {
        return 0.0;
    }
    let p = 10f64.powi(n.unsigned_abs() as i32);
    let scaled = if n >= 0 { x * p } else { x / p };
    if !scaled.is_finite() {
        return x;
    }
    let w = if up { scaled.round_ties_even() } else { scaled.trunc() };
    if n >= 0 { w / p } else { w * p }
}

fn abs_type(c: &mut Call, _: &Env) -> Result<()> {
    let t = c.arg(0);
    c.ty = if t.is_integer() {
        Type { kind: Kind::BigInt, zerofill: false, ..t.clone() }
    } else if t.kind == Kind::Decimal {
        t.clone()
    } else if t.is_real() && t.scale != NOT_FIXED {
        Type { length: 17 + t.scale as u32, unsigned: false, kind: Kind::Double, ..t.clone() }
    } else if t.literal_bits || t.kind == Kind::Null || t.is_temporal() {
        Type { length: 17 + t.scale as u32, scale: t.scale, unsigned: t.unsigned, ..Type::double() }
    } else {
        super::op::real_type()
    };
    Ok(())
}

fn abs(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    Ok(match &a[0] {
        Value::Int(n) => Value::Int(n.checked_abs().ok_or_else(|| c.out_of_range("BIGINT"))?),
        Value::UInt(_) if c.ty.is_integer() => a[0].clone(),
        Value::Decimal(d) => Value::Decimal(d.abs()),
        v => Value::Real(cast::to_f64(v, c.arg(0), env)?.abs()),
    })
}

fn exact(t: &Type) -> bool {
    t.is_integer() || t.kind == Kind::Decimal
}

fn whole_type(c: &mut Call, _: &Env) -> Result<()> {
    let t = c.arg(0).clone();
    c.ty = if t.is_integer() {
        Type { kind: Kind::BigInt, zerofill: false, length: 21, ..t }
    } else if t.kind == Kind::Decimal {
        let digits = t.length - t.scale as u32;
        if digits + (t.scale > 0) as u32 > 18 {
            Type::decimal((digits + (t.scale > 0) as u32).min(MAX_PRECISION), 0)
        } else {
            Type { length: 21, unsigned: t.unsigned, ..Type::new(Kind::BigInt) }
        }
    } else {
        super::op::real_type()
    };
    Ok(())
}

fn whole(c: &Call, a: &[Value], env: &mut Env, reals: fn(f64) -> f64, decimals: fn(&Decimal) -> Decimal) -> Result<Value> {
    if !exact(c.arg(0)) {
        return Ok(Value::Real(reals(num(c, a, 0, env)?)));
    }
    number(c, decimals(&cast::to_decimal(&a[0], c.arg(0), env)?))
}

/// A whole decimal as the result's type.
fn number(c: &Call, d: Decimal) -> Result<Value> {
    if c.ty.kind == Kind::Decimal {
        return Ok(Value::Decimal(d));
    }
    let n = d.to_i128().unwrap_or(i128::MAX);
    if c.ty.unsigned {
        u64::try_from(n).map(Value::UInt).map_err(|_| c.out_of_range("BIGINT UNSIGNED"))
    } else {
        i64::try_from(n).map(Value::Int).map_err(|_| c.out_of_range("BIGINT"))
    }
}

fn round_type(c: &mut Call, _: &Env) -> Result<()> {
    let t = c.arg(0).clone();
    let digits = match c.args.get(1).map(|a| &a.value) {
        None => Some(0),
        Some(Some(Value::Int(n))) => Some(*n),
        Some(Some(Value::UInt(n))) => Some((*n).min(i64::MAX as u64) as i64),
        Some(_) => None,
    };
    c.ty = if t.is_integer() {
        Type { kind: Kind::BigInt, zerofill: false, length: 21, ..t }
    } else if t.kind == Kind::Decimal {
        let whole = t.length - t.scale as u32;
        match digits {
            Some(n) => {
                // More digits than there are change nothing.
                let scale = n.clamp(0, t.scale as i64) as u8;
                let up = c.def.name == "round" && scale < t.scale;
                Type { unsigned: t.unsigned, ..Type::decimal((whole + scale as u32 + up as u32).clamp(1, MAX_PRECISION), scale) }
            }
            None => t,
        }
    } else {
        super::op::real_type()
    };
    Ok(())
}

fn round(c: &Call, a: &[Value], env: &mut Env, up: bool) -> Result<Value> {
    let n = if a.len() > 1 { int(c, a, 1, env)? } else { 0 };
    if !exact(c.arg(0)) {
        let x = num(c, a, 0, env)?;
        return real(c, round_real(x, n, up));
    }
    let d = cast::to_decimal(&a[0], c.arg(0), env)?;
    let r = if n < 0 {
        d.round_tens(n.unsigned_abs().min(100) as u32, up)
    } else {
        // More digits than there are change nothing, but a quotient loses those it doesn't show.
        let scale = n.min(c.arg(0).scale as i64) as u8;
        if scale >= d.scale() { Ok(d) } else if up { d.round(scale) } else { d.truncate(scale) }
    };
    let r = r.map_err(|_| c.out_of_range("DECIMAL"))?;
    if c.ty.kind == Kind::Decimal { Ok(Value::Decimal(r)) } else { number(c, r) }
}

fn sign(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let x = num(c, a, 0, env)?;
    Ok(Value::Int(if x > 0.0 { 1 } else if x < 0.0 { -1 } else { 0 }))
}

fn pow(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (x, y) = (num(c, a, 0, env)?, num(c, a, 1, env)?);
    real(c, x.powf(y))
}

fn log_of(x: f64, f: fn(f64) -> f64, env: &mut Env) -> Result<Value> {
    if x <= 0.0 {
        if env.mode.error_for_division_by_zero {
            env.strict(3020, "Invalid argument for logarithm")?;
        } else {
            env.warn(3020, "Invalid argument for logarithm");
        }
        return Ok(Value::Null);
    }
    Ok(Value::Real(f(x)))
}

fn log(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let x = num(c, a, 0, env)?;
    if a.len() == 1 {
        return log_of(x, f64::ln, env);
    }
    let y = num(c, a, 1, env)?;
    if x <= 0.0 || y <= 0.0 {
        return log_of(0.0, f64::ln, env);
    }
    if x == 1.0 {
        return log_of(0.0, f64::ln, env);
    }
    Ok(Value::Real(y.ln() / x.ln()))
}

fn atan(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let x = num(c, a, 0, env)?;
    Ok(Value::Real(if a.len() == 2 { x.atan2(num(c, a, 1, env)?) } else { x.atan() }))
}

/// `RAND()`, and `RAND(n)` with a sequence of its own for each n. The sequence is roll's, not
/// MySQL's: it only promises to be the same again.
fn rand(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let seed = match a.first() {
        None => u64::from_le_bytes(roll_crypto::random_array()),
        Some(v) => {
            let n = cast::to_i128(v, c.arg(0), env)? as u64;
            let step = env.rand.entry(n).or_insert(0);
            *step += 1;
            n.wrapping_add(step.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        }
    };
    // SplitMix64's finalizer (public domain, Sebastiano Vigna).
    let mut z = seed;
    z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    Ok(Value::Real((z >> 11) as f64 / (1u64 << 53) as f64))
}

fn bit_count(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let (Value::Bytes(b), true, false) = (&a[0], c.arg(0).is_binary(), c.arg(0).literal_bits) {
        return Ok(Value::Int(b.iter().map(|x| x.count_ones() as i64).sum()));
    }
    Ok(Value::Int(cast::to_bits(&a[0], c.arg(0), env)?.count_ones() as i64))
}

fn crc32(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    Ok(Value::UInt(crc32fast::hash(&cast::text_of(&a[0], c.arg(0), env)?) as u64))
}

fn scaled(c: &Call, x: f64, units: &[(f64, &str)], whole: &str) -> Value {
    let s = match units.iter().find(|u| x.abs() >= u.0) {
        Some((size, name)) if x.abs() / size >= 100_000.0 => format!("{:.2e} {name}", x / size),
        Some((size, name)) => format!("{:4.2} {name}", x / size),
        None => format!("{:4} {whole}", x as i64),
    };
    super::string::made(c, &s)
}

fn format_bytes(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let k = 1024f64;
    let units = [(k.powi(6), "EiB"), (k.powi(5), "PiB"), (k.powi(4), "TiB"), (k.powi(3), "GiB"), (k.powi(2), "MiB"), (k, "KiB")];
    Ok(scaled(c, num(c, a, 0, env)?, &units, "bytes"))
}

fn format_time(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let units = [(864e14, "d"), (36e14, "h"), (6e13, "min"), (1e12, "s"), (1e9, "ms"), (1e6, "us"), (1e3, "ns")];
    Ok(scaled(c, num(c, a, 0, env)?, &units, "ps"))
}
