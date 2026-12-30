//! String functions.

use super::{Call, Def, Volatility, def};
use crate::cast::{self, Utf8};
use crate::charset::Charset;
use crate::collation::Collation;
use crate::compare::{Coercibility, mix};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::{Kind, Type};
use crate::value::Value;
use base64::Engine;
use bytes::Bytes;

pub(super) static DEFS: &[Def] = &[
    def("ascii", 1, 1, small_int::<3>, |c, a, e| Ok(Value::Int(bytes(c, a, 0, e)?.first().copied().unwrap_or(0) as i64))),
    def("ord", 1, 1, small_int::<21>, ord),
    def("bin", 1, 1, |c, e| ascii(c, 65, e), |c, a, e| { let s = number_text(c, a, e)?; Ok(convert_base(c, &s, 10, 2)) }),
    def("oct", 1, 1, |c, e| ascii(c, 65, e), |c, a, e| { let s = number_text(c, a, e)?; Ok(convert_base(c, &s, 10, 8)) }),
    def("hex", 1, 1, hex_type, hex),
    def("unhex", 1, 1, |c, e| { let n = byte_width(c, 0, e) / 2; string(c, n, Collation::BINARY) }, unhex),
    def("bit_length", 1, 1, small_int::<11>, |c, a, e| Ok(Value::Int(bytes(c, a, 0, e)?.len() as i64 * 8))),
    def("char_length", 1, 1, small_int::<10>, char_length),
    def("character_length", 1, 1, small_int::<10>, char_length),
    def("length", 1, 1, small_int::<10>, |c, a, e| Ok(Value::Int(bytes(c, a, 0, e)?.len() as i64))),
    def("octet_length", 1, 1, small_int::<10>, |c, a, e| Ok(Value::Int(bytes(c, a, 0, e)?.len() as i64))),
    def("char", 1, usize::MAX, |c, _| { let n = c.args.len() as u32 * 4; c.nullable = true; string(c, n, Collation::BINARY) }, char).nulls(),
    def("concat", 1, usize::MAX, concat_type, concat),
    def("concat_ws", 2, usize::MAX, concat_type, concat_ws).nulls(),
    def("elt", 2, usize::MAX, |c, e| { c.nullable = true; widest(c, 1, e) }, elt).nulls(),
    def("field", 2, usize::MAX, field_type, field).nulls(),
    def("find_in_set", 2, 2, |c, e| { small_int::<3>(c, e)?; c.mix_args(&[0, 1], e) }, find_in_set),
    def("format", 2, 3, |c, e| { c.nullable = true; let n = width(c, 0); ascii(c, n.saturating_add(n / 3 + 32), e) }, format).nulls(),
    def("from_base64", 1, 1, |c, e| { let n = byte_width(c, 0, e) / 4 * 3; string(c, n, Collation::BINARY) }, from_base64),
    def("to_base64", 1, 1, |c, e| { let n = byte_width(c, 0, e).div_ceil(3).saturating_mul(4); capped(c, n.saturating_add(n / 76), e.collation) }, to_base64),
    def("insert", 4, 4, |c, e| { c.take_collation(0, e); let n = width_in(c, 0, e).saturating_add(width_in(c, 3, e)); let k = c.collation; capped(c, n, k) }, insert),
    def("instr", 2, 2, |c, e| { small_int::<11>(c, e)?; c.take_collation(0, e); Ok(()) }, |c, a, e| locate_at(c, a, (1, 0), None, e)),
    def("locate", 2, 3, |c, e| { small_int::<11>(c, e)?; c.take_collation(1, e); Ok(()) }, |c, a, e| locate_at(c, a, (0, 1), a.get(2), e)),
    def("position", 2, 2, |c, e| { small_int::<11>(c, e)?; c.take_collation(1, e); Ok(()) }, |c, a, e| locate_at(c, a, (0, 1), None, e)),
    def("lower", 1, 1, same_string, |c, a, e| cased(c, a, e, Collation::lower)),
    def("lcase", 1, 1, same_string, |c, a, e| cased(c, a, e, Collation::lower)),
    def("upper", 1, 1, same_string, |c, a, e| cased(c, a, e, Collation::upper)),
    def("ucase", 1, 1, same_string, |c, a, e| cased(c, a, e, Collation::upper)),
    def("left", 2, 2, first_chars, left),
    def("right", 2, 2, first_chars, right),
    def("lpad", 3, 3, pad_type, |c, a, e| pad(c, a, e, true)),
    def("rpad", 3, 3, pad_type, |c, a, e| pad(c, a, e, false)),
    def("ltrim", 1, 2, trim_type, |c, a, e| trim(c, a, e, true, false)),
    def("rtrim", 1, 2, trim_type, |c, a, e| trim(c, a, e, false, true)),
    def("trim", 1, 2, trim_type, |c, a, e| trim(c, a, e, true, true)),
    def("make_set", 2, usize::MAX, |c, e| joined(c, 1, 1, e), make_set).nulls(),
    def("export_set", 3, 5, |c, e| { c.mix_args(&[1, 2, 3], e)?; let n = width(c, 1).max(width(c, 2)).saturating_mul(64).saturating_add(c.args.get(3).map_or(1, |a| cast::text_width(&a.ty)).saturating_mul(63)); let k = c.collation; string(c, n, k) }, export_set),
    def("quote", 1, 1, |c, e| { c.mix_args(&[0], e)?; let (n, k) = (width(c, 0).saturating_mul(2).saturating_add(2), c.collation); c.nullable = true; capped(c, n, k) }, quote).nulls(),
    def("repeat", 2, 2, repeat_type, repeat),
    def("space", 1, 1, |c, e| { let n = known(c, 0).unwrap_or(u32::MAX); ascii(c, n, e) }, space),
    def("replace", 3, 3, replace_type, replace),
    def("reverse", 1, 1, same_string, reverse),
    def("soundex", 1, 1, |c, e| { c.mix_args(&[0], e)?; let (n, k) = (width(c, 0).max(4), c.collation); string(c, n, k) }, soundex),
    def("strcmp", 2, 2, |c, e| { small_int::<2>(c, e)?; c.mix_args(&[0, 1], e) }, |c, a, e| Ok(Value::Int(c.collation.compare(&text(c, a, 0, e)?, &text(c, a, 1, e)?) as i64))),
    def("substring", 2, 3, first_chars, substring),
    def("substr", 2, 3, first_chars, substring),
    def("mid", 2, 3, first_chars, substring),
    def("substring_index", 3, 3, |c, e| { c.take_collation(0, e); let (n, k) = (width(c, 0), c.collation); string(c, n, k) }, substring_index),
    def("weight_string", 1, 1, |c, e| { c.mix_args(&[0], e)?; let n = c.collation.weight_width(width(c, 0)); string(c, n, Collation::BINARY) }, weight_string),
    def("conv", 3, 3, |c, e| ascii(c, 65, e), conv),
    def("charset", 1, 1, |c, _| { system(c, 64)?; c.nullable = true; Ok(()) }, |c, _, e| Ok(Value::str(own_collation(c, e).charset().name()))).nulls(),
    def("collation", 1, 1, |c, _| { system(c, 64)?; c.nullable = true; Ok(()) }, |c, _, e| Ok(Value::str(own_collation(c, e).name()))).nulls(),
    def("coercibility", 1, 1, |c, e| { c.nullable = false; small_int::<10>(c, e) }, |c, _, _| Ok(Value::Int(c.args[0].coercibility as i64))).nulls(),
    def("load_file", 1, 1, |c, _| string(c, u32::MAX, Collation::BINARY), |_, _, _| Ok(Value::Null)).vol(Volatility::Statement),
];

// Types.

pub(super) fn small_int<const N: u32>(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = Type { length: N, ..Type::new(Kind::BigInt) };
    Ok(())
}

/// The characters argument `i`'s text takes at most.
pub(super) fn width(c: &Call, i: usize) -> u32 {
    cast::text_width(c.arg(i))
}

/// A constant count's value; `None` too for a negative one.
pub(super) fn known(c: &Call, i: usize) -> Option<u32> {
    let a = &c.args[i];
    let v = a.value.as_ref().filter(|v| !v.is_null())?;
    let n = cast::to_i64(v, &a.ty, &mut Env::default()).ok()?;
    u32::try_from(n).ok()
}

/// The bytes a string of unknown length is said to have at most.
pub(super) const LONGEST: u32 = 1 << 24;

/// The result is a string of at most `chars` characters: VARCHAR while it fits a row, TEXT after.
pub(super) fn string(c: &mut Call, chars: u32, collation: Collation) -> Result<()> {
    let bytes = chars.saturating_mul(collation.charset().max_len());
    c.ty = if bytes <= 65_535 { Type::varchar(chars, collation) } else { Type::string(Kind::LongText, bytes.min(u32::MAX - 3), collation) };
    // Of a NULL it stays ignorable, so that it never decides a collation.
    if c.coercibility == Coercibility::Numeric {
        c.coercibility = Coercibility::Literal;
    }
    Ok(())
}

/// [`string`], but never said to be longer than [`LONGEST`].
pub(super) fn capped(c: &mut Call, chars: u32, collation: Collation) -> Result<()> {
    string(c, chars.min(LONGEST / collation.charset().max_len()), collation)
}

/// The bytes argument `i`'s text takes at most; a number's or a date's are ASCII.
fn byte_width(c: &Call, i: usize, env: &Env) -> u32 {
    let t = c.arg(i);
    let wide = if t.is_numeric() || t.is_temporal() { 1 } else { cast::text_collation(t, env).charset().max_len() };
    width(c, i).saturating_mul(wide)
}

/// The width of argument `i` in a result in the call's collation: characters, or a text's bytes
/// among bytes.
pub(super) fn width_in(c: &Call, i: usize, env: &Env) -> u32 {
    if c.collation == Collation::BINARY && c.arg(i).is_string() { byte_width(c, i, env) } else { width(c, i) }
}

fn hex_type(c: &mut Call, env: &Env) -> Result<()> {
    let n = if c.arg(0).is_numeric() { 16 } else { byte_width(c, 0, env).saturating_mul(2) };
    ascii(c, n.min(((u32::MAX - 3) / env.collation.charset().max_len()) & !1), env)
}

/// ASCII text the server makes: in the connection's collation.
pub(super) fn ascii(c: &mut Call, chars: u32, env: &Env) -> Result<()> {
    string(c, chars, env.collation)
}

/// Names the server gives: in utf8mb3_general_ci, as strong as a system constant.
pub(super) fn system(c: &mut Call, chars: u32) -> Result<()> {
    c.ty = Type::varchar(chars, Collation::UTF8MB3_GENERAL_CI);
    c.coercibility = Coercibility::System;
    c.nullable = false;
    Ok(())
}

pub(super) fn same_string(c: &mut Call, env: &Env) -> Result<()> {
    c.mix_args(&[0], env)?;
    let (n, k) = (width(c, 0), c.collation);
    string(c, n, k)
}

fn joined(c: &mut Call, from: usize, separators: u32, env: &Env) -> Result<()> {
    let which: Vec<usize> = (from..c.args.len()).collect();
    c.mix_args(&which, env)?;
    let n = which.iter().map(|&i| width_in(c, i, env)).fold(0u32, u32::saturating_add);
    let k = c.collation;
    capped(c, n.saturating_add(separators * which.len().saturating_sub(1) as u32), k)
}

fn concat_type(c: &mut Call, env: &Env) -> Result<()> {
    let extra = if c.def.name == "concat_ws" { width(c, 0).saturating_mul(c.args.len().saturating_sub(3) as u32) } else { 0 };
    joined(c, 0, 0, env)?;
    let (n, k) = (cast::text_width(&c.ty).saturating_add(extra), c.collation);
    capped(c, n, k)?;
    // One past max_allowed_packet is NULL.
    c.nullable = true;
    Ok(())
}

fn widest(c: &mut Call, from: usize, env: &Env) -> Result<()> {
    let which: Vec<usize> = (from..c.args.len()).collect();
    c.mix_args(&which, env)?;
    let n = which.iter().map(|&i| width(c, i)).max().unwrap_or(0);
    let k = c.collation;
    string(c, n, k)
}

fn first_chars(c: &mut Call, env: &Env) -> Result<()> {
    c.mix_args(&[0], env)?;
    let mut n = width(c, 0);
    let signed = |c: &Call, i: usize| c.args.get(i).and_then(|a| Some((a.value.as_ref().filter(|v| !v.is_null())?, &a.ty))).and_then(|(v, t)| cast::to_i64(v, t, &mut Env::default()).ok());
    let mut count = signed(c, 1);
    if !matches!(c.def.name, "left" | "right") {
        // What is left from a constant position on.
        n = match count {
            Some(0) => 0,
            Some(p) if p > 0 => n.saturating_sub((p - 1).min(u32::MAX as i64) as u32),
            Some(p) => n.min(p.unsigned_abs().min(u32::MAX as u64) as u32),
            None => n,
        };
        count = signed(c, 2);
    }
    if let Some(count) = count {
        n = n.min(count.clamp(0, u32::MAX as i64) as u32);
    }
    let k = c.collation;
    string(c, n, k)
}

/// The width of a result whose length nobody knows yet: a NULL's count is characters, oddly.
fn unknown_count(c: &Call, k: Collation) -> u32 {
    if c.args[1].value.as_ref().is_some_and(Value::is_null) { LONGEST } else { LONGEST / k.charset().max_len() }
}

fn pad_type(c: &mut Call, env: &Env) -> Result<()> {
    c.take_collation(0, env);
    let k = c.collation;
    let n = known(c, 1).unwrap_or(unknown_count(c, k));
    string(c, n, k)
}

fn trim_type(c: &mut Call, env: &Env) -> Result<()> {
    c.take_collation(0, env);
    let (n, k) = (width(c, 0), c.collation);
    string(c, n, k)
}

fn repeat_type(c: &mut Call, env: &Env) -> Result<()> {
    c.mix_args(&[0], env)?;
    let k = c.collation;
    let most = unknown_count(c, k);
    let n = known(c, 1).map_or(most, |n| n.saturating_mul(width(c, 0)).min(most));
    string(c, n, k)
}

fn replace_type(c: &mut Call, env: &Env) -> Result<()> {
    c.take_collation(0, env);
    let (n, by, k) = (width(c, 0), width(c, 2), c.collation);
    capped(c, if by > 1 { n.saturating_mul(by) } else { n }, k)
}

fn field_type(c: &mut Call, env: &Env) -> Result<()> {
    small_int::<3>(c, env)?;
    c.nullable = false;
    if c.args.iter().all(|a| a.ty.is_string() || matches!(a.ty.kind, Kind::Null | Kind::Enum | Kind::Set)) {
        c.mix_args(&(0..c.args.len()).collect::<Vec<_>>(), env)?;
    }
    Ok(())
}

// Arguments.

/// Argument `i`'s bytes, in its own character set.
pub(super) fn bytes(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Bytes> {
    cast::text_of(&a[i], c.arg(i), env)
}

/// Argument `i` as text in the call's collation.
pub(super) fn text(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Bytes> {
    cast::to_collation(&a[i], c.arg(i), c.collation, env)
}

pub(super) fn int(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<i64> {
    cast::to_i64(&a[i], c.arg(i), env)
}

/// Text the server made, in the result's character set.
pub(super) fn made(c: &Call, s: &str) -> Value {
    let cs = c.ty.charset();
    if cs.is_ascii_based() && s.is_ascii() { Value::str(s) } else { Value::bytes(cs.encode(s)) }
}

/// The same of a text that may be long.
pub(super) fn given(c: &Call, s: String, env: &mut Env) -> Result<Value> {
    let cs = c.ty.charset();
    if cs == Charset::Utf8mb4 || cs.is_ascii_based() && s.is_ascii() {
        return Ok(Value::bytes(s));
    }
    let _held = env.work.take(s.len())?;
    env.work.build(Charset::Utf8mb4.size_in(s.as_bytes(), cs))?;
    Ok(Value::bytes(cs.encode(&s)))
}

/// NULL and a warning when a result of `len` bytes passes max_allowed_packet; otherwise that much is taken
/// for it.
pub(super) fn too_long(c: &Call, len: usize, env: &mut Env) -> Result<bool> {
    if len <= env.max_allowed_packet {
        env.work.makes(len)?;
        env.work.build(len)?;
        return Ok(false);
    }
    let name = c.def.name;
    let max = env.max_allowed_packet;
    env.warn(1301, format!("Result of {name}() was larger than max_allowed_packet ({max}) - truncated"));
    Ok(true)
}

/// These one after the other, with `between` where they meet.
fn join(c: &Call, parts: &[Bytes], between: &[u8], env: &mut Env) -> Result<Value> {
    let n = parts.iter().map(Bytes::len).sum::<usize>() + between.len() * parts.len().saturating_sub(1);
    if too_long(c, n, env)? {
        return Ok(Value::Null);
    }
    let mut out = Vec::with_capacity(n);
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(between);
        }
        out.extend_from_slice(p);
    }
    Ok(Value::bytes(out))
}

fn cased(c: &Call, a: &[Value], env: &mut Env, f: fn(Collation, &[u8]) -> Vec<u8>) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    env.work.build(b.len())?;
    Ok(Value::bytes(f(c.collation, &b)))
}

/// Numbers weigh as they sort; DECIMAL and DOUBLE have no weight.
fn weight_string(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let t = c.arg(0);
    match &a[0] {
        Value::Int(n) => Ok(Value::bytes((*n as u64 ^ 1 << 63).to_be_bytes().to_vec())),
        Value::UInt(n) if t.kind != Kind::Enum => Ok(Value::bytes(n.to_be_bytes().to_vec())),
        Value::Decimal(_) | Value::Real(_) => Ok(Value::Null),
        _ if t.is_string() || t.kind == Kind::Enum => {
            let s = text(c, a, 0, env)?;
            env.work.build(c.collation.weight_size(&s))?;
            Ok(Value::bytes(c.collation.weight_string(&s)))
        }
        _ => Err(Error::unsupported("WEIGHT_STRING of a date or a document")),
    }
}

/// What CHARSET() and COLLATION() say: numbers and dates are `binary`.
fn own_collation(c: &Call, env: &Env) -> Collation {
    // A JSON column says binary too.
    if c.arg(0).is_numeric() || c.arg(0).is_temporal() || c.arg(0).kind == Kind::Json && c.arg(0).collation == Collation::BINARY { Collation::BINARY } else { c.args[0].collation(env).0 }
}

// Functions.

fn ord(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    let n = cast::text_collation(c.arg(0), env).charset().next(&b).map_or(1, |x| x.1).min(b.len());
    Ok(Value::Int(b[..n].iter().fold(0, |v, x| v << 8 | *x as i64)))
}

fn hex(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let t = c.arg(0);
    if t.is_numeric() {
        let n = cast::to_i128(&a[0], t, env)?;
        return Ok(made(c, &format!("{:X}", n as u64)));
    }
    let b = bytes(c, a, 0, env)?;
    if too_long(c, b.len() * 2, env)? {
        return Ok(Value::Null);
    }
    given(c, hex_text(&b, true), env)
}

pub(super) fn hex_text(b: &[u8], upper: bool) -> String {
    let digits: &[u8; 16] = if upper { b"0123456789ABCDEF" } else { b"0123456789abcdef" };
    let mut out = String::with_capacity(b.len() * 2);
    b.iter().for_each(|x| out.extend([digits[(x >> 4) as usize] as char, digits[(x & 15) as usize] as char]));
    out
}

/// Hexadecimal digits as bytes; an odd one stands first.
pub(super) fn from_hex(b: &[u8]) -> Option<Vec<u8>> {
    let digit = |x: &u8| (*x as char).to_digit(16).map(|d| d as u8);
    let (first, rest) = b.split_at(b.len() % 2);
    let mut out = Vec::with_capacity(b.len().div_ceil(2));
    if let Some(x) = first.first() {
        out.push(digit(x)?);
    }
    for p in rest.as_chunks::<2>().0 {
        out.push(digit(&p[0])? << 4 | digit(&p[1])?);
    }
    Some(out)
}

fn unhex(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    env.work.build(b.len().div_ceil(2))?;
    match from_hex(&b) {
        Some(v) => Ok(Value::bytes(v)),
        None => {
            env.strict(1411, format!("Incorrect string value: '{}' for function unhex", c.shown_arg(0, a, env)))?;
            Ok(Value::Null)
        }
    }
}

fn char_length(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    Ok(Value::Int(cast::text_collation(c.arg(0), env).charset().chars(&b) as i64))
}

fn char(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let mut out = Vec::new();
    for (i, v) in a.iter().enumerate().filter(|(_, v)| !v.is_null()) {
        let n = cast::to_i128(v, c.arg(i), env)? as u32;
        let b = n.to_be_bytes();
        out.extend_from_slice(&b[(n.leading_zeros() as usize / 8).min(3)..]);
    }
    Ok(Value::bytes(out))
}

fn concat(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if let [_] = a {
        return Ok(Value::Bytes(text(c, a, 0, env)?));
    }
    let parts = (0..a.len()).map(|i| text(c, a, i, env)).collect::<Result<Vec<_>>>()?;
    join(c, &parts, b"", env)
}

fn concat_ws(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Null);
    }
    let sep = text(c, a, 0, env)?;
    let parts = (1..a.len()).filter(|&i| !a[i].is_null()).map(|i| text(c, a, i, env)).collect::<Result<Vec<_>>>()?;
    join(c, &parts, &sep, env)
}

fn elt(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Null);
    }
    let n = int(c, a, 0, env)?;
    match usize::try_from(n).ok().filter(|&n| n >= 1 && n < a.len() && !a[n].is_null()) {
        Some(n) => Ok(Value::Bytes(text(c, a, n, env)?)),
        None => Ok(Value::Null),
    }
}

fn field(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Int(0));
    }
    let kinds = |f: fn(&Type) -> bool| c.args.iter().all(|a| f(&a.ty) || a.ty.kind == Kind::Null);
    let strings = kinds(|t| t.is_string() || matches!(t.kind, Kind::Enum | Kind::Set));
    let exact = kinds(|t| t.is_integer() || t.kind == Kind::Decimal);
    // The first one is read once, and warned of once.
    let mut rest = (1..a.len()).filter(|&i| !a[i].is_null());
    let mut at = |same: &mut dyn FnMut(usize) -> Result<bool>| -> Result<Value> {
        for i in &mut rest {
            if same(i)? {
                return Ok(Value::Int(i as i64));
            }
        }
        Ok(Value::Int(0))
    };
    if strings {
        let first = text(c, a, 0, env)?;
        at(&mut |i| Ok(c.collation.eq(&first, &text(c, a, i, env)?)))
    } else if exact {
        let first = cast::to_decimal(&a[0], c.arg(0), env)?;
        at(&mut |i| Ok(first == cast::to_decimal(&a[i], c.arg(i), env)?))
    } else {
        let first = cast::to_f64(&a[0], c.arg(0), env)?;
        at(&mut |i| Ok(first == cast::to_f64(&a[i], c.arg(i), env)?))
    }
}

fn find_in_set(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (needle, set) = (text(c, a, 0, env)?, text(c, a, 1, env)?);
    if set.is_empty() {
        return Ok(Value::Int(0));
    }
    let cs = c.collation.charset();
    let (mut start, mut at, mut n) = (0, 0, 1);
    loop {
        let next = if at < set.len() { cs.next(&set[at..]) } else { None };
        let comma = matches!(next, Some((',', _)));
        if at >= set.len() || comma {
            // (Spaces at the end count here, whatever the collation says of them.)
            if c.collation.same(&set[start..at], &needle) {
                // A needle with a comma in it is no member.
                return Ok(Value::Int(if cs.iter(&needle).any(|c| c == ',') { 0 } else { n }));
            }
            if at >= set.len() {
                return Ok(Value::Int(0));
            }
            n += 1;
            at += next.map_or(1, |x| x.1);
            start = at;
        } else {
            at += cs.step(&set[at..]);
        }
    }
}

/// How a locale writes numbers: what stands between groups of digits, before the fraction, and
/// whether groups past the first have two digits (India). `None` for a name that is no locale.
fn separators(locale: &str) -> Option<(Option<char>, char, bool)> {
    let has = |list: &str| list.split(' ').any(|l| l.eq_ignore_ascii_case(locale));
    if locale.len() != 5 {
        return None;
    }
    Some(if has("ca_ES de_AT el_GR eu_ES fr_BE fr_CA fr_CH fr_FR fr_LU gl_ES hr_HR it_IT nl_BE nl_NL pl_PL pt_BR pt_PT sl_SI") {
        (None, ',', false)
    } else if has("ar_SA sr_RS") {
        (None, '.', false)
    } else if has("it_CH rm_CH") {
        (Some('\''), ',', false)
    } else if has("de_CH") {
        (Some('\''), '.', false)
    } else if has("be_BY da_DK de_BE de_DE de_LU es_AR es_BO es_CL es_CO es_EC es_ES es_PY es_UY es_VE fo_FO hu_HU id_ID is_IS lt_LT mn_MN nb_NO no_NO ro_RO ru_UA sq_AL tr_TR uk_UA vi_VN") {
        (Some('.'), ',', false)
    } else if has("cs_CZ es_CR et_EE fi_FI lv_LV mk_MK ru_RU sk_SK sv_FI sv_SE") {
        (Some(' '), ',', false)
    } else if has("en_IN ta_IN te_IN") {
        (Some(','), '.', true)
    } else if has("ar_AE ar_BH ar_DZ ar_EG ar_IN ar_IQ ar_JO ar_KW ar_LB ar_LY ar_MA ar_OM ar_QA ar_SD ar_SY ar_TN ar_YE en_AU en_CA en_GB en_NZ en_PH en_US en_ZA en_ZW es_DO es_GT es_HN es_MX es_NI es_PA es_PE es_PR es_SV es_US gu_IN he_IL hi_IN ja_JP ko_KR ms_MY ro_MD th_TH ur_PK zh_CN zh_HK zh_TW") {
        (Some(','), '.', false)
    } else if has("bg_BG") {
        // The server puts a zero byte between its groups.
        (Some('\0'), ',', false)
    } else {
        return None;
    })
}

fn format(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() || a[1].is_null() {
        return Ok(Value::Null);
    }
    let digits = int(c, a, 1, env)?.clamp(0, 30) as u8;
    let mut sep = (Some(','), '.', false);
    if let Some(l) = a.get(2) {
        let name = if l.is_null() { "NULL".into() } else { String::from_utf8_lossy(&bytes(c, a, 2, env)?).into_owned() };
        match separators(&name) {
            Some(s) => sep = s,
            None => env.warn(1649, format!("Unknown locale: '{name}'")),
        }
    }
    let plain = if c.arg(0).is_real() || c.arg(0).is_string() {
        let x = cast::to_f64(&a[0], c.arg(0), env)?;
        super::math::fixed(x, digits)
    } else {
        cast::to_decimal(&a[0], c.arg(0), env)?.round(digits).map_err(|_| c.out_of_range("DECIMAL"))?.to_string()
    };
    let (sign, rest) = plain.strip_prefix('-').map_or(("", plain.as_str()), |r| ("-", r));
    let (whole, frac) = rest.split_once('.').unwrap_or((rest, ""));
    let mut out = String::from(sign);
    for (i, d) in whole.chars().enumerate() {
        let left = whole.len() - i;
        if i > 0 && (if sep.2 && left > 3 { (left - 3) % 2 } else { left % 3 }) == 0 {
            out.extend(sep.0);
        }
        out.push(d);
    }
    if !frac.is_empty() {
        out.push(sep.1);
        out.push_str(frac);
    }
    Ok(made(c, &out))
}

fn from_base64(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    let _held = env.work.take(b.len())?;
    let b: Vec<u8> = b.iter().copied().filter(|x| !x.is_ascii_whitespace()).collect();
    env.work.build(b.len() / 4 * 3 + 3)?;
    Ok(base64::engine::general_purpose::STANDARD.decode(b).map_or(Value::Null, Value::bytes))
}

fn to_base64(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    let n = b.len().div_ceil(3) * 4;
    if too_long(c, n, env)? {
        return Ok(Value::Null);
    }
    // A line has 76 characters.
    let n = n + n.saturating_sub(1) / 76;
    env.work.build(n)?;
    let mut out = String::with_capacity(n);
    for (i, line) in b.chunks(57).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        base64::engine::general_purpose::STANDARD.encode_string(line, &mut out);
    }
    given(c, out, env)
}

fn insert(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, new) = (text(c, a, 0, env)?, text(c, a, 3, env)?);
    let (pos, len) = (int(c, a, 1, env)?, int(c, a, 2, env)?);
    let cs = c.collation.charset();
    let chars = cs.chars(&s) as i64;
    if pos < 1 || pos > chars {
        return Ok(Value::Bytes(s));
    }
    let len = if len < 0 || len > chars - pos + 1 { chars - pos + 1 } else { len };
    let from = cs.offset(&s, pos as usize - 1);
    let to = from + cs.offset(&s[from..], len as usize);
    if too_long(c, s.len() - (to - from) + new.len(), env)? {
        return Ok(Value::Null);
    }
    Ok(Value::bytes([&s[..from], &new, &s[to..]].concat()))
}

/// `which` is where the needle and the text are among the arguments.
fn locate_at(c: &Call, a: &[Value], which: (usize, usize), from: Option<&Value>, env: &mut Env) -> Result<Value> {
    let (needle, hay) = (text(c, a, which.0, env)?, text(c, a, which.1, env)?);
    let cs = c.collation.charset();
    let start = match from {
        Some(_) => int(c, a, 2, env)?,
        None => 1,
    };
    let chars = cs.chars(&hay) as i64;
    if start < 1 || start > chars + 1 {
        return Ok(Value::Int(0));
    }
    let offset = cs.offset(&hay, start as usize - 1);
    Ok(Value::Int(c.collation.find(&hay, &needle, offset, &mut env.work)?.map_or(0, |(at, _)| cs.chars(&hay[..at]) as i64 + 1)))
}

/// A part of `s`. If it is the smaller half it is copied, and counted before: a part keeps all of the text.
fn piece(s: &Bytes, range: impl std::ops::RangeBounds<usize>, env: &mut Env) -> Result<Value> {
    let part = s.slice(range);
    if part.len() >= s.len() / 2 {
        return Ok(Value::Bytes(part));
    }
    env.work.build(part.len())?;
    Ok(Value::Bytes(Bytes::copy_from_slice(&part)))
}

fn left(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, n) = (text(c, a, 0, env)?, int(c, a, 1, env)?.max(0) as usize);
    let to = c.collation.charset().offset(&s, n);
    piece(&s, ..to, env)
}

fn right(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, n) = (text(c, a, 0, env)?, int(c, a, 1, env)?.max(0) as usize);
    let cs = c.collation.charset();
    let from = cs.offset(&s, cs.chars(&s).saturating_sub(n));
    piece(&s, from.., env)
}

fn substring(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, pos) = (text(c, a, 0, env)?, int(c, a, 1, env)?);
    let len = if a.len() == 3 { int(c, a, 2, env)? } else { i64::MAX };
    let cs = c.collation.charset();
    let chars = cs.chars(&s) as i64;
    let start = if pos > 0 { pos - 1 } else { chars.saturating_add(pos) };
    if pos == 0 || len <= 0 || start < 0 || start >= chars {
        return Ok(Value::Bytes(Bytes::new()));
    }
    let from = cs.offset(&s, start as usize);
    let to = from + cs.offset(&s[from..], usize::try_from(len).unwrap_or(usize::MAX));
    piece(&s, from..to, env)
}

fn pad(c: &Call, a: &[Value], env: &mut Env, front: bool) -> Result<Value> {
    let (s, n, with) = (text(c, a, 0, env)?, int(c, a, 1, env)?, text(c, a, 2, env)?);
    let Ok(n) = usize::try_from(n) else { return Ok(Value::Null) };
    let cs = c.collation.charset();
    let have = cs.chars(&s);
    if n <= have {
        let to = cs.offset(&s, n);
        return piece(&s, ..to, env);
    }
    let each = cs.chars(&with);
    if each == 0 {
        return Ok(Value::Bytes(Bytes::new()));
    }
    let missing = n - have;
    let part = &with[..cs.offset(&with, missing % each)];
    let size = s.len().saturating_add((missing / each).saturating_mul(with.len())).saturating_add(part.len());
    if too_long(c, size, env)? {
        return Ok(Value::Null);
    }
    let mut out = Vec::with_capacity(size);
    if !front {
        out.extend_from_slice(&s);
    }
    (0..missing / each).for_each(|_| out.extend_from_slice(&with));
    out.extend_from_slice(part);
    if front {
        out.extend_from_slice(&s);
    }
    Ok(Value::bytes(out))
}

fn trim(c: &Call, a: &[Value], env: &mut Env, front: bool, back: bool) -> Result<Value> {
    let s = text(c, a, 0, env)?;
    let cs = c.collation.charset();
    let what = if a.len() == 2 { text(c, a, 1, env)? } else { Bytes::from(cs.encode(" ")) };
    let (mut from, mut to) = (0, s.len());
    if what.is_empty() {
        return Ok(Value::Bytes(s));
    }
    while front && s[from..to].starts_with(&what) {
        from += what.len();
    }
    while back && s[from..to].ends_with(&what) {
        // The bytes must be whole characters: a character's end may look like another one.
        if cs.max_len() > 1 && !cs.is_ascii_based() && (to - what.len() - from) % cs.min_len() != 0 {
            break;
        }
        to -= what.len();
    }
    piece(&s, from..to, env)
}

fn make_set(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Null);
    }
    let bits = cast::to_i128(&a[0], c.arg(0), env)? as u64;
    let parts = (1..a.len().min(65)).filter(|&i| bits >> (i - 1) & 1 == 1 && !a[i].is_null()).map(|i| text(c, a, i, env)).collect::<Result<Vec<_>>>()?;
    join(c, &parts, &c.collation.charset().encode(","), env)
}

fn export_set(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let bits = cast::to_i128(&a[0], c.arg(0), env)? as u64;
    let (on, off) = (text(c, a, 1, env)?, text(c, a, 2, env)?);
    let sep = if a.len() > 3 { text(c, a, 3, env)? } else { Bytes::from(c.collation.charset().encode(",")) };
    let n = if a.len() > 4 { int(c, a, 4, env)? } else { 64 };
    let n = if (0..=64).contains(&n) { n } else { 64 };
    // Refused by what it could be: the longer one everywhere.
    if too_long(c, on.len().max(off.len()) * n as usize + sep.len() * (n as usize).saturating_sub(1), env)? {
        return Ok(Value::Null);
    }
    let pieces: Vec<&[u8]> = (0..n).map(|i| if bits >> i & 1 == 1 { &on[..] } else { &off[..] }).collect();
    Ok(Value::bytes(pieces.join(&sep[..])))
}

fn quote(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(made(c, "NULL"));
    }
    let s = text(c, a, 0, env)?;
    let cs = c.collation.charset();
    // Each of these gets a character more.
    let n = s.len() + cs.min_len() * (2 + cs.iter(&s).filter(|c| matches!(c, '\'' | '\\' | '\0' | '\x1a')).count());
    if too_long(c, n, env)? {
        return Ok(Value::Null);
    }
    let mut out = Vec::with_capacity(n);
    cs.push('\'', &mut out);
    let mut at = 0;
    while at < s.len() {
        let n = cs.step(&s[at..]);
        match cs.next(&s[at..]).map(|x| x.0) {
            Some(q @ ('\'' | '\\')) => {
                cs.push('\\', &mut out);
                cs.push(q, &mut out);
            }
            Some('\0') => { cs.push('\\', &mut out); cs.push('0', &mut out); }
            Some('\x1a') => { cs.push('\\', &mut out); cs.push('Z', &mut out); }
            _ => out.extend_from_slice(&s[at..at + n]),
        }
        at += n;
    }
    cs.push('\'', &mut out);
    Ok(Value::bytes(out))
}

fn repeat(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, n) = (text(c, a, 0, env)?, int(c, a, 1, env)?.max(0) as usize);
    if s.is_empty() || n == 0 {
        return Ok(Value::Bytes(Bytes::new()));
    }
    if too_long(c, s.len().saturating_mul(n), env)? {
        return Ok(Value::Null);
    }
    Ok(Value::bytes(s.repeat(n)))
}

fn space(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let n = int(c, a, 0, env)?.max(0) as usize;
    let one = c.ty.charset().encode(" ");
    if too_long(c, one.len().saturating_mul(n), env)? {
        return Ok(Value::Null);
    }
    Ok(Value::bytes(one.repeat(n)))
}

/// Exact, whatever the collation.
fn replace(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, from, to) = (text(c, a, 0, env)?, text(c, a, 1, env)?, text(c, a, 2, env)?);
    if from.is_empty() || s.is_empty() {
        return Ok(Value::Bytes(s));
    }
    let cs = c.collation.charset();
    let finder = memchr::memmem::Finder::new(&from);
    let next = |mut at: usize| loop {
        let i = at + finder.find(&s[at..])?;
        if i.is_multiple_of(cs.min_len()) {
            return Some(i);
        }
        at = i + 1;
    };
    // First how many there are: that says how long it gets.
    let (mut count, mut at) = (0, 0);
    while let Some(i) = next(at) {
        count += 1;
        at = i + from.len();
    }
    if count == 0 {
        return Ok(Value::Bytes(s));
    }
    let size = (s.len() - count * from.len()).saturating_add(to.len().saturating_mul(count));
    if too_long(c, size, env)? {
        return Ok(Value::Null);
    }
    let mut out = Vec::with_capacity(size);
    let mut done = 0;
    while let Some(i) = next(done) {
        out.extend_from_slice(&s[done..i]);
        out.extend_from_slice(&to);
        done = i + from.len();
    }
    out.extend_from_slice(&s[done..]);
    Ok(Value::bytes(out))
}

fn reverse(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = text(c, a, 0, env)?;
    env.work.build(s.len())?;
    let cs = c.collation.charset();
    if cs.max_len() == 1 {
        return Ok(Value::bytes(s.iter().rev().copied().collect::<Vec<u8>>()));
    }
    let mut out = vec![0; s.len()];
    let (mut at, mut end) = (0, s.len());
    while at < s.len() {
        let n = cs.step(&s[at..]);
        out[end - n..end].copy_from_slice(&s[at..at + n]);
        at += n;
        end -= n;
    }
    Ok(Value::bytes(out))
}

/// As the manual says it: the first letter, then the codes of the others without vowels, a code
/// that repeats once, at least four characters and as many as there are.
fn soundex(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = text(c, a, 0, env)?;
    let code = |c: char| match c {
        'B' | 'F' | 'P' | 'V' => b'1',
        'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => b'2',
        'D' | 'T' => b'3',
        'L' => b'4',
        'M' | 'N' => b'5',
        'R' => b'6',
        _ => b'0',
    };
    let cs = c.collation.charset();
    env.work.build(s.len())?;
    let mut out = String::new();
    // Vowels don't part two letters of one code.
    let mut last = b'0';
    for ch in cs.iter(&s).filter(|c| c.is_alphabetic()) {
        let up = ch.to_ascii_uppercase();
        let k = code(up);
        if out.is_empty() {
            out.push(up);
            last = k;
        } else if up.is_ascii() && k != b'0' && k != last {
            out.push(k as char);
            last = k;
        }
    }
    if out.is_empty() {
        return Ok(Value::Bytes(Bytes::new()));
    }
    while out.chars().count() < 4 {
        out.push('0');
    }
    Ok(Value::bytes(cs.encode(&out)))
}

fn substring_index(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, d, n) = (text(c, a, 0, env)?, text(c, a, 1, env)?, int(c, a, 2, env)?);
    if n == 0 || d.is_empty() || s.is_empty() {
        return Ok(Value::Bytes(Bytes::new()));
    }
    let step = c.collation.charset().min_len();
    if n > 0 {
        let finder = memchr::memmem::Finder::new(&d);
        let (mut at, mut left) = (0, n);
        while let Some(i) = finder.find(&s[at..]) {
            let i = at + i;
            if i % step != 0 {
                at = i + 1;
                continue;
            }
            left -= 1;
            if left == 0 {
                return piece(&s, ..i, env);
            }
            at = i + d.len();
        }
    } else {
        let finder = memchr::memmem::FinderRev::new(&d);
        let (mut end, mut left) = (s.len(), n);
        while let Some(i) = finder.rfind(&s[..end]) {
            if i % step != 0 {
                end = i + d.len() - 1;
                continue;
            }
            left += 1;
            if left == 0 {
                return piece(&s, i + d.len().., env);
            }
            end = i;
        }
    }
    Ok(Value::Bytes(s))
}

fn conv(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = number_text(c, a, env)?;
    let (from, to) = (int(c, a, 1, env)?, int(c, a, 2, env)?);
    Ok(convert_base(c, &s, from, to))
}

/// The first argument as the text of a number: CONV, BIN and OCT read its leading digits.
fn number_text(c: &Call, a: &[Value], env: &mut Env) -> Result<String> {
    Ok(match &a[0] {
        Value::UInt(n) if c.arg(0).kind == Kind::Bit => n.to_string(),
        Value::Bytes(b) if c.arg(0).literal_bits => b[b.len().saturating_sub(8)..].iter().fold(0u64, |n, x| n << 8 | *x as u64).to_string(),
        _ => {
            let b = bytes(c, a, 0, env)?;
            let _held = env.work.take(b.len())?;
            String::from_utf8_lossy(&b).trim_start().to_string()
        }
    })
}

/// NULL for no text and for bases outside 2 to 36; a negative base makes the number signed.
fn convert_base(c: &Call, s: &str, from: i64, to: i64) -> Value {
    let ok = |b: i64| (2..=36).contains(&b.unsigned_abs());
    if !ok(from) || !ok(to) || s.is_empty() {
        return Value::Null;
    }
    let (neg, digits) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let base = from.unsigned_abs() as u32;
    let n = digits.chars().map_while(|d| d.to_digit(base)).fold(0u128, |n, d| (n * base as u128 + d as u128).min(1 << 90));
    let bits = if from < 0 {
        let v = if neg { -(n as i128) } else { n as i128 };
        v.clamp(i64::MIN as i128, i64::MAX as i128) as i64 as u64
    } else if neg {
        if n > u64::MAX as u128 { u64::MAX } else { (n as u64).wrapping_neg() }
    } else {
        n.min(u64::MAX as u128) as u64
    };
    let (sign, mut v) = if to < 0 && (bits as i64) < 0 { ("-", (bits as i64).unsigned_abs()) } else { ("", bits) };
    let to = to.unsigned_abs();
    let mut out = Vec::new();
    loop {
        out.push(char::from_digit((v % to) as u32, 36).unwrap_or('0').to_ascii_uppercase());
        v /= to;
        if v == 0 {
            break;
        }
    }
    made(c, &format!("{sign}{}", out.iter().rev().collect::<String>()))
}

/// `COLLATE`: 1253 for a collation of another character set.
pub(super) fn collate(mut arg: super::Arg, collation: Collation, env: &Env) -> Result<super::Arg> {
    let (have, _) = arg.collation(env);
    if arg.ty.kind != Kind::Null && have.charset() != collation.charset() {
        return Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", collation.name(), have.charset().name())));
    }
    if !arg.ty.is_string() {
        arg.ty = Type::varchar(cast::text_width(&arg.ty), collation);
        arg.value = None;
    }
    arg.ty.collation = collation;
    arg.nullable = true;
    arg.coercibility = Coercibility::Explicit;
    Ok(arg)
}

/// The collation of all of these together, for the engine's own strings (GROUP_CONCAT, UNION).
pub fn mix_all(parts: impl IntoIterator<Item = (Collation, Coercibility)>, what: &str) -> Result<Option<(Collation, Coercibility)>> {
    let mut all = parts.into_iter();
    let Some(first) = all.next() else { return Ok(None) };
    all.try_fold(first, |a, b| mix(a, b, what)).map(Some)
}

/// Argument `i`, whose bytes are `b`, in UTF-8.
pub(super) fn utf8<'a>(c: &Call, i: usize, b: &'a [u8], env: &Env) -> Result<Utf8<'a>> {
    cast::in_utf8(b, cast::text_collation(c.arg(i), env).charset(), env)
}

/// A short argument (a name, a path) in UTF-8.
pub(super) fn word(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<String> {
    let b = bytes(c, a, i, env)?;
    let _held = env.work.take(b.len())?;
    Ok(utf8(c, i, &b, env)?.to_string())
}
