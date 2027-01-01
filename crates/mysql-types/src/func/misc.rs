//! Control flow, hashes, addresses, UUIDs, and what a session knows of itself.

use super::string::{ascii, bytes, from_hex, hex_text, int, made, small_int, string, system, text, word};
use super::{Call, Def, Volatility, def};
use crate::cast;
use crate::collation::Collation;
use crate::compare::{Coercibility, Comparator, unify};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::types::{Kind, NOT_FIXED, Type};
use crate::value::Value;
use roll_crypto::legacy::{Use, md5, sha1};
use roll_crypto::sha2::Digest;
use std::cmp::Ordering;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as Atomic};

pub(super) static DEFS: &[Def] = &[
    // The engine evaluates only the branch it needs and asks these for their type alone; called
    // with every value they answer the same.
    def("if", 3, 3, if_type, |c, a, e| { let t = cast::to_bool(&a[0], c.arg(0), e)? == Some(true); give(c, a, if t { 1 } else { 2 }, e) }).nulls(),
    def("ifnull", 2, 2, first_of, coalesce).nulls(),
    def("coalesce", 1, usize::MAX, first_of, coalesce).nulls(),
    def("nullif", 2, 2, nullif_type, nullif).nulls(),
    def("case", 2, usize::MAX, case_type, case).nulls(),
    def("greatest", 2, usize::MAX, extreme_type, |c, a, e| extreme(c, a, e, Ordering::Greater)),
    def("least", 2, usize::MAX, extreme_type, |c, a, e| extreme(c, a, e, Ordering::Less)),
    def("interval", 2, usize::MAX, |c, e| { c.nullable = false; small_int::<2>(c, e) }, interval).nulls(),
    def("isnull", 1, 1, |c, _| { c.ty = super::op::boolean(); c.nullable = false; Ok(()) }, |_, a, _| Ok(Value::bool(a[0].is_null()))).nulls(),
    def("any_value", 1, 1, |c, e| { unified(c, &[0], e)?; c.ty = c.ty.clone().counted().calculated(); Ok(()) }, |c, a, e| give(c, a, 0, e)).nulls(),
    def("name_const", 2, 2, |c, e| { unified(c, &[1], e)?; c.nullable = true; Ok(()) }, |c, a, e| give(c, a, 1, e)).nulls(),
    def("cast", 1, 1, |_, _| Ok(()), |c, a, e| cast::cast_as(&a[0], c.arg(0), c.data::<Type>().expect("cast_to binds it"), &c.text, e)).nulls(),
    def("convert using", 1, 1, |_, _| Ok(()), using),
    def("md5", 1, 1, |c, e| ascii(c, 32, e), |c, a, e| Ok(made(c, &hex_text(&md5(Use::Mysql, bytes(c, a, 0, e)?), false)))),
    def("sha1", 1, 1, |c, e| ascii(c, 40, e), |c, a, e| Ok(made(c, &hex_text(&sha1(Use::Mysql, bytes(c, a, 0, e)?), false)))),
    def("sha", 1, 1, |c, e| ascii(c, 40, e), |c, a, e| Ok(made(c, &hex_text(&sha1(Use::Mysql, bytes(c, a, 0, e)?), false)))),
    def("sha2", 2, 2, |c, e| { let n = match super::string::known(c, 1) { Some(384) => 96, Some(512) | None => 128, Some(224) => 56, _ => 64 }; ascii(c, n, e) }, sha2),
    def("random_bytes", 1, 1, |c, _| string(c, 1024, Collation::BINARY), random_bytes).vol(Volatility::Volatile),
    def("compress", 1, 1, |c, _| { let n = cast::text_width(c.arg(0)).saturating_mul(4).saturating_add(120); string(c, n, Collation::BINARY) }, compress),
    def("uncompress", 1, 1, |c, _| string(c, super::string::LONGEST, Collation::BINARY), uncompress),
    def("uncompressed_length", 1, 1, small_int::<10>, |c, a, e| { let b = bytes(c, a, 0, e)?; Ok(Value::Int(b.first_chunk::<4>().filter(|_| b.len() > 4).map_or(0, |n| (u32::from_le_bytes(*n) & 0x3fff_ffff) as i64))) }),
    def("uuid", 0, 0, |c, _| { system(c, 36)?; c.coercibility = Coercibility::Literal; c.nullable = true; Ok(()) }, |_, _, _| Ok(Value::str(&uuid_text(&uuid_v1())))).vol(Volatility::Volatile),
    def("uuid_short", 0, 0, |c, _| { c.ty = Type::int(Kind::BigInt, true); c.nullable = false; Ok(()) }, |_, _, _| Ok(Value::UInt(uuid_short()))).vol(Volatility::Volatile),
    def("is_uuid", 1, 1, small_int::<1>, |c, a, e| Ok(Value::bool(parse_uuid(&bytes(c, a, 0, e)?).is_some()))),
    def("uuid_to_bin", 1, 2, |c, _| string(c, 16, Collation::BINARY), uuid_to_bin),
    def("bin_to_uuid", 1, 2, |c, e| ascii(c, 36, e), bin_to_uuid),
    def("inet_aton", 1, 1, |c, _| { c.ty = Type { length: 21, ..Type::int(Kind::BigInt, true) }; Ok(()) }, inet_aton),
    def("inet_ntoa", 1, 1, |c, e| ascii(c, 31, e), inet_ntoa),
    def("inet6_aton", 1, 1, |c, _| string(c, 16, Collation::BINARY), inet6_aton),
    def("inet6_ntoa", 1, 1, |c, e| ascii(c, 39, e), inet6_ntoa),
    def("is_ipv4", 1, 1, small_int::<1>, |c, a, e| Ok(Value::bool(word(c, a, 0, e)?.parse::<Ipv4Addr>().is_ok()))),
    def("is_ipv6", 1, 1, small_int::<1>, |c, a, e| Ok(Value::bool(word(c, a, 0, e)?.parse::<Ipv6Addr>().is_ok()))),
    def("is_ipv4_compat", 1, 1, small_int::<1>, |c, a, e| Ok(Value::bool(<[u8; 16]>::try_from(&bytes(c, a, 0, e)?[..]).is_ok_and(|b| b[..12] == [0; 12] && u32::from_be_bytes([b[12], b[13], b[14], b[15]]) > 1)))),
    def("is_ipv4_mapped", 1, 1, small_int::<1>, |c, a, e| Ok(Value::bool(<[u8; 16]>::try_from(&bytes(c, a, 0, e)?[..]).is_ok_and(|b| Ipv6Addr::from(b).to_ipv4_mapped().is_some())))),
    def("connection_id", 0, 0, |c, _| { c.ty = Type { length: 21, ..Type::int(Kind::BigInt, true) }; c.nullable = false; Ok(()) }, |_, _, e| Ok(Value::UInt(e.info.connection_id))).vol(Volatility::Statement),
    def("user", 0, 0, |c, _| system(c, 288), |_, _, e| Ok(Value::str(&e.info.user))).vol(Volatility::Statement),
    def("session_user", 0, 0, |c, _| system(c, 288), |_, _, e| Ok(Value::str(&e.info.user))).vol(Volatility::Statement),
    def("system_user", 0, 0, |c, _| system(c, 288), |_, _, e| Ok(Value::str(&e.info.user))).vol(Volatility::Statement),
    def("current_user", 0, 0, |c, _| system(c, 288), |_, _, e| Ok(Value::str(&e.info.current_user))).vol(Volatility::Statement),
    def("current_role", 0, 0, |c, _| system(c, 32_767), |_, _, e| Ok(Value::str(if e.info.current_role.is_empty() { "NONE" } else { &e.info.current_role }))).vol(Volatility::Statement),
    def("database", 0, 0, |c, _| { system(c, 64)?; c.nullable = true; Ok(()) }, |_, _, e| Ok(e.info.database.as_deref().map_or(Value::Null, Value::str))).vol(Volatility::Statement),
    def("schema", 0, 0, |c, _| { system(c, 64)?; c.nullable = true; Ok(()) }, |_, _, e| Ok(e.info.database.as_deref().map_or(Value::Null, Value::str))).vol(Volatility::Statement),
    def("version", 0, 0, |c, e| system(c, e.info.version.len() as u32), |_, _, e| Ok(Value::str(&e.info.version))).vol(Volatility::Statement),
    def("last_insert_id", 0, 1, |c, _| { c.ty = Type { length: 21, ..Type::int(Kind::BigInt, true) }; c.nullable = c.args.iter().any(|a| a.nullable); Ok(()) }, last_insert_id).nulls().vol(Volatility::Volatile),
    def("row_count", 0, 0, |c, e| { c.nullable = false; small_int::<21>(c, e) }, |_, _, e| Ok(Value::Int(e.info.row_count))).vol(Volatility::Statement),
    def("found_rows", 0, 0, |c, e| { c.nullable = false; small_int::<21>(c, e) }, |_, _, e| Ok(Value::Int(e.info.found_rows as i64))).vol(Volatility::Statement),
];

/// Bytes that aren't text of the character set give NULL.
fn using(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let before = env.warnings.count;
    let b = cast::convert_lossy(&a[0], c.arg(0), c.ty.collation, env)?;
    Ok(if env.warnings.count > before { Value::Null } else { Value::Bytes(b) })
}

/// The result has the type these arguments have together.
fn unified(c: &mut Call, which: &[usize], env: &Env) -> Result<()> {
    if which.iter().any(|&i| c.arg(i).is_string() || matches!(c.arg(i).kind, Kind::Enum | Kind::Set | Kind::Json)) {
        c.mix_args(which, env)?;
    }
    let types: Vec<Type> = which.iter().map(|&i| c.arg(i).as_text()).collect();
    c.ty = unify(&types, c.collation).unwrap_or_else(|| Type::new(Kind::Null)).computed();
    if c.ty.is_real() && c.ty.scale == NOT_FIXED {
        (c.ty.length, c.ty.calculated) = (23, false);
    }
    if c.ty.is_numeric() || c.ty.is_temporal() {
        c.coercibility = crate::compare::Coercibility::Numeric;
    }
    c.nullable = which.iter().any(|&i| c.args[i].nullable);
    Ok(())
}

/// Argument `i` as a value of the result's type.
fn give(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<Value> {
    // A quotient keeps the digits it has beyond those it shows.
    if c.ty.kind == Kind::Decimal && !a[i].is_null() {
        return cast::to_decimal(&a[i], c.arg(i), env).map(Value::Decimal);
    }
    // Bytes among text stay bytes, and a text is never cut to the width it was said to have.
    if a[i].is_null() || c.arg(i) == &c.ty || c.arg(i).is_binary() && c.ty.is_string() {
        Ok(a[i].clone())
    } else if c.ty.is_string() {
        cast::convert_lossy(&a[i], c.arg(i), c.ty.collation, env).map(Value::Bytes)
    } else {
        cast::cast(&a[i], c.arg(i), &c.ty, env)
    }
}

/// What IF takes has the text that it had: a column's room for a DOUBLE, a FLOAT's own digits. (One that takes a FLOAT in some rows and a
/// DOUBLE in others writes both as a DOUBLE. In MySQL each has its own text.)
fn if_type(c: &mut Call, env: &Env) -> Result<()> {
    unified(c, &[1, 2], env)?;
    let real = |of: fn(&Type) -> bool| [1, 2].iter().any(|&i| c.arg(i).is_real() && of(c.arg(i)));
    match c.ty.kind {
        Kind::Float => c.ty.calculated = real(|t| t.calculated),
        Kind::Double if c.ty.scale == NOT_FIXED && !real(|t| cast::real_width(t) != 24) => (c.ty.length, c.ty.loose) = (24, true),
        _ => {}
    }
    Ok(())
}

fn first_of(c: &mut Call, env: &Env) -> Result<()> {
    unified(c, &(0..c.args.len()).collect::<Vec<_>>(), env)?;
    c.ty = c.ty.clone().counted().calculated();
    if c.ty.is_string() {
        c.ty.loose = true;
    }
    c.nullable = c.args.iter().all(|a| a.nullable);
    Ok(())
}

fn coalesce(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    match a.iter().position(|v| !v.is_null()) {
        Some(i) => give(c, a, i, env),
        None => Ok(Value::Null),
    }
}

fn nullif_type(c: &mut Call, env: &Env) -> Result<()> {
    c.mix_args(&[0, 1], env)?;
    let k = c.collation;
    c.data = Some(Arc::new(Comparator::new(&c.args[0], &c.args[1], k)));
    unified(c, &[0], env)?;
    if c.ty.is_real() {
        c.ty = c.arg(0).clone();
    }
    // Of a date, a time and a year: its text.
    if c.ty.is_temporal() || c.ty.kind == Kind::Year {
        let n = cast::text_width(c.arg(0));
        c.ty = Type { dated: c.ty.is_temporal(), ..Type::varchar(n, env.collation) };
    }
    c.collation = c.ty.collation;
    if c.arg(0).is_string() && k != Collation::BINARY && k.charset() != c.ty.charset() {
        // In the character set it is compared in.
        super::string::string(c, cast::text_width(c.arg(0)), k)?;
        c.collation = k;
    }
    c.nullable = true;
    Ok(())
}

fn nullif(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Null);
    }
    let cmp = c.data::<Comparator>().expect("nullif binds it");
    if cmp.compare(&a[0], &a[1], env)? == Some(Ordering::Equal) {
        return Ok(Value::Null);
    }
    if c.ty.is_string() { text(c, a, 0, env).map(Value::Bytes) } else { Ok(a[0].clone()) }
}

/// `case(condition, result, …[, else])`; `CASE x WHEN y` is a condition `x = y`.
fn case_type(c: &mut Call, env: &Env) -> Result<()> {
    let n = c.args.len();
    let mut which: Vec<usize> = (1..n).step_by(2).collect();
    if n % 2 == 1 {
        which.push(n - 1);
    }
    unified(c, &which, env)?;
    c.nullable |= n.is_multiple_of(2);
    Ok(())
}

fn case(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    for i in (0..a.len() - 1).step_by(2) {
        if cast::to_bool(&a[i], c.arg(i), env)? == Some(true) {
            return give(c, a, i + 1, env);
        }
    }
    if a.len() % 2 == 1 { give(c, a, a.len() - 1, env) } else { Ok(Value::Null) }
}

/// GREATEST and LEAST: as numbers when every argument is one, as dates when all are dates and
/// times, otherwise as strings, two at a time, where one with a DATE is compared as dates.
fn extreme_type(c: &mut Call, env: &Env) -> Result<()> {
    unified(c, &(0..c.args.len()).collect::<Vec<_>>(), env)?;
    c.ty = c.ty.clone().counted().calculated();
    // (A date's text: as a number it is that of its digits. But a TEXT is one like any other: the year.)
    let any = |of: fn(&Type) -> bool| (0..c.args.len()).any(|i| of(c.arg(i)));
    c.ty.dated = c.ty.is_string() && !c.ty.is_blob() && (any(Type::has_date) || any(Type::is_temporal) && !any(Type::is_string));
    c.nullable = c.args.iter().any(|a| a.nullable);
    c.data = Some(Arc::new(Comparator::same(&c.ty)));
    Ok(())
}

fn extreme(c: &Call, a: &[Value], env: &mut Env, want: Ordering) -> Result<Value> {
    if c.ty.kind == Kind::Double {
        return extreme_number(c, a, env, want).map(Value::Real);
    }
    if !c.ty.is_temporal() && (0..a.len()).any(|i| c.arg(i).has_date()) && let Some(date) = extreme_date(c, a, env, want)? {
        return Ok(date);
    }
    let by = c.data::<Comparator>().expect("extreme binds it");
    let mut best = give(c, a, 0, env)?;
    for i in 1..a.len() {
        let v = give(c, a, i, env)?;
        // (Of equal ones, as 5 and 5.00 or 'a' and 'A', GREATEST has the last and LEAST the first.)
        let is = by.compare(&v, &best, env)?;
        if is == Some(want) || want == Ordering::Greater && is == Some(Ordering::Equal) {
            best = v;
        }
    }
    Ok(best)
}

/// Dates are compared as dates here too. Where one of them says no date LEAST is 0, as that one is.
fn extreme_number(c: &Call, a: &[Value], env: &mut Env, want: Ordering) -> Result<f64> {
    if (0..a.len()).any(|i| c.arg(i).has_date()) {
        return match extreme_date(c, a, env, want)? {
            Some(date) => cast::to_f64(&date, &Type { dated: true, ..Type::varchar(0, Collation::UTF8MB4_BIN) }, env),
            None => Ok(0.0),
        };
    }
    let mut best = cast::to_f64(&a[0], c.arg(0), env)?;
    for (i, v) in a.iter().enumerate().skip(1) {
        let r = cast::to_f64(v, c.arg(i), env)?;
        if r.partial_cmp(&best) == Some(want) {
            best = r;
        }
    }
    Ok(best)
}

/// Dates among numbers and texts: they are compared as dates, and shown as one, whatever they were written as. Where one of
/// them says no date, LEAST has the least of the texts all of them are (`None` here): `LEAST(2, d)` is 2, and `LEAST(5, d)` the
/// date, as "5" comes after "2024". GREATEST doesn't look at that one. A change ends with it.
fn extreme_date(c: &Call, a: &[Value], env: &mut Env, want: Ordering) -> Result<Option<Value>> {
    let mut scale = (0..a.len()).map(|i| c.arg(i)).filter(|t| matches!(t.kind, Kind::DateTime | Kind::Timestamp)).map(|t| t.scale).max();
    let (mut dates, mut digits) = (Vec::with_capacity(a.len()), 0);
    for (i, v) in a.iter().enumerate() {
        let ty = c.arg(i);
        let before = env.warnings.count;
        // (A time is no date here, though it is one of today elsewhere.)
        let read = if ty.kind == Kind::Time { None } else { cast::to_datetime(v, ty, env)? };
        if read.is_none() {
            // (None of one that is a date but for its zeros.)
            let zeros = matches!(v, Value::Bytes(b) if crate::temporal::parse_datetime(b).is_some_and(|p| b.len() >= 8 && p.value.has_zero_part()));
            digits = digits.max(if zeros { 0 } else if ty.is_string() && !ty.literal_bits || ty.is_real() { 6 } else if ty.kind == Kind::Decimal { ty.scale.min(6) } else { 0 });
        }
        let date = read.filter(|d| ty.is_temporal() || !d.has_zero_part());
        if !ty.is_temporal() && env.writing && env.mode.strict && (env.warnings.count > before || date.is_none()) {
            let text = String::from_utf8_lossy(&cast::to_text(v, ty, env)).into_owned();
            return Err(Error::new(1292, format!("Incorrect {} value: '{text}'", if scale.is_some() { "datetime" } else { "date" })));
        }
        dates.push(date);
    }
    if want == Ordering::Less && dates.contains(&None) {
        return Ok(None);
    }
    // (What isn't looked at leaves its digits after the point: six of a text.)
    scale = scale.map(|s| s.max(digits));
    let Some(date) = dates.into_iter().flatten().reduce(|x, y| if y.cmp(&x) == want { y } else { x }) else { return Ok(None) };
    let ty = scale.map_or(Type::new(Kind::Date), |scale| Type::temporal(Kind::DateTime, scale));
    cast::convert_lossy(&Value::DateTime(date), &ty, c.ty.collation, env).map(|b| Some(Value::Bytes(b)))
}

fn interval(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a[0].is_null() {
        return Ok(Value::Int(-1));
    }
    let x = cast::to_f64(&a[0], c.arg(0), env)?;
    for (i, v) in a.iter().enumerate().skip(1) {
        if !v.is_null() && x < cast::to_f64(v, c.arg(i), env)? {
            return Ok(Value::Int(i as i64 - 1));
        }
    }
    Ok(Value::Int(a.len() as i64 - 1))
}

fn sha2(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    use roll_crypto::sha2::{Sha224, Sha256, Sha384, Sha512};
    let b = bytes(c, a, 0, env)?;
    Ok(made(c, &match int(c, a, 1, env)? {
        224 => hex_text(&Sha224::digest(&b), false),
        0 | 256 => hex_text(&Sha256::digest(&b), false),
        384 => hex_text(&Sha384::digest(&b), false),
        512 => hex_text(&Sha512::digest(&b), false),
        _ => {
            env.warn(1583, "Incorrect parameters in the call to native function 'sha2'");
            return Ok(Value::Null);
        }
    }))
}

fn random_bytes(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let n = int(c, a, 0, env)?;
    if !(1..=1024).contains(&n) {
        return Err(Error::new(1690, "length value is out of range in 'random_bytes'"));
    }
    let mut out = vec![0; n as usize];
    roll_crypto::random(&mut out);
    Ok(Value::bytes(out))
}

fn compress(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    if b.is_empty() {
        return Ok(Value::Bytes(b));
    }
    // What can't be made smaller gets a few bytes for each 16 KB.
    env.work.build(b.len() + b.len() / 1000 + 64)?;
    let mut z = flate2::write::ZlibEncoder::new((b.len() as u32).to_le_bytes().to_vec(), flate2::Compression::default());
    for part in b.chunks(CHUNK) {
        env.work.step(part.len())?;
        if z.write_all(part).is_err() {
            return Ok(Value::Null);
        }
    }
    let done = z.finish();
    Ok(done.map_or(Value::Null, |mut out| {
        // One that would end in a space gets a dot, so that a CHAR column can't cut it.
        if out.last() == Some(&b' ') {
            out.push(b'.');
        }
        Value::bytes(out)
    }))
}

fn uncompress(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    if b.is_empty() {
        return Ok(Value::Bytes(b));
    }
    let Some((head, body)) = b.split_first_chunk::<4>().filter(|(_, body)| !body.is_empty()) else {
        env.warn(1259, "ZLIB: Input data corrupted");
        return Ok(Value::Null);
    };
    let n = (u32::from_le_bytes(*head) & 0x3fff_ffff) as usize;
    if n > env.max_allowed_packet {
        let max = env.max_allowed_packet;
        env.warn(1256, format!("Uncompressed data size too large; the maximum size is {max} (probably, length of uncompressed data was corrupted)"));
        return Ok(Value::Null);
    }
    let mut out = Vec::new();
    // Never more than the header says, whatever the stream holds. A byte more than that is one too many.
    let mut z = flate2::read::ZlibDecoder::new(body).take(n as u64 + 1);
    loop {
        let more = env.work.room(out.len(), out.capacity(), CHUNK.min(n + 1 - out.len().min(n + 1)).max(1))?;
        out.reserve_exact(more);
        env.work.step(CHUNK / 8)?;
        match z.by_ref().take(CHUNK as u64).read_to_end(&mut out) {
            Ok(0) if out.len() <= n => return Ok(Value::bytes(out)),
            Ok(1..) if out.len() <= n => {}
            _ => {
                env.warn(1259, "ZLIB: Input data corrupted");
                return Ok(Value::Null);
            }
        }
    }
}

/// So much is packed or unpacked before the statement is asked whether it goes on.
const CHUNK: usize = 256 << 10;

fn uuid_v1() -> [u8; 16] {
    // 100 ns since 15 October 1582, never the same twice in a process; the node is random.
    static LAST: AtomicU64 = AtomicU64::new(0);
    static NODE: std::sync::LazyLock<[u8; 8]> = std::sync::LazyLock::new(roll_crypto::random_array);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| (d.as_nanos() / 100) as u64) + 0x01b2_1dd2_1381_4000;
    let prev = LAST.fetch_max(now, Atomic::Relaxed);
    let t = if prev >= now { LAST.fetch_add(1, Atomic::Relaxed) + 1 } else { now };
    let mut u = [0; 16];
    u[..4].copy_from_slice(&(t as u32).to_be_bytes());
    u[4..6].copy_from_slice(&((t >> 32) as u16).to_be_bytes());
    u[6..8].copy_from_slice(&((t >> 48) as u16 & 0x0fff | 0x1000).to_be_bytes());
    u[8..].copy_from_slice(&*NODE);
    u[8] = u[8] & 0x3f | 0x80;
    u[10] |= 1;
    u
}

fn uuid_short() -> u64 {
    static NEXT: std::sync::LazyLock<AtomicU64> = std::sync::LazyLock::new(|| {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        AtomicU64::new((roll_crypto::random_array::<1>()[0] as u64) << 56 | (secs & 0xffff_ffff) << 24)
    });
    NEXT.fetch_add(1, Atomic::Relaxed)
}

fn uuid_text(u: &[u8; 16]) -> String {
    let h = hex_text(u, false);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// With or without its dashes, or in braces.
fn parse_uuid(b: &[u8]) -> Option<[u8; 16]> {
    let b = match b {
        [b'{', inner @ .., b'}'] if inner.len() == 36 => inner,
        _ => b,
    };
    let digits: Vec<u8> = match b.len() {
        32 => b.to_vec(),
        36 if [8, 13, 18, 23].iter().all(|&i| b[i] == b'-') => b.iter().enumerate().filter(|(i, _)| ![8, 13, 18, 23].contains(i)).map(|x| *x.1).collect(),
        _ => return None,
    };
    from_hex(&digits)?.try_into().ok()
}

fn uuid_to_bin(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    let Some(u) = parse_uuid(&b) else {
        return Err(Error::new(1411, format!("Incorrect string value: '{}' for function uuid_to_bin", cast::shown(&b, c.arg(0)))));
    };
    let swap = a.len() == 2 && int(c, a, 1, env)? != 0;
    Ok(Value::bytes(if swap { [&u[6..8], &u[4..6], &u[..4], &u[8..]].concat() } else { u.to_vec() }))
}

fn bin_to_uuid(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let b = bytes(c, a, 0, env)?;
    let Ok(u) = <[u8; 16]>::try_from(&b[..]) else {
        return Err(Error::new(1411, format!("Incorrect string value: '{}' for function bin_to_uuid", cast::shown(&b, c.arg(0)))));
    };
    let swap = a.len() == 2 && int(c, a, 1, env)? != 0;
    let u = if swap { <[u8; 16]>::try_from([&u[4..8], &u[2..4], &u[..2], &u[8..]].concat()).unwrap_or(u) } else { u };
    Ok(made(c, &uuid_text(&u)))
}

fn inet_ntoa(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let n = cast::to_i128(&a[0], c.arg(0), env)?;
    let Ok(n) = u32::try_from(n) else {
        let s = c.shown_arg(0, a, env);
        env.strict(1411, format!("Incorrect integer value: '{s}' for function inet_ntoa"))?;
        return Ok(Value::Null);
    };
    Ok(made(c, &Ipv4Addr::from(n).to_string()))
}

fn wrong_address(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = c.shown_arg(0, a, env);
    env.strict(1411, format!("Incorrect string value: '{s}' for function {}", c.def.name))?;
    Ok(Value::Null)
}

/// `10.0.5.9`, and the short forms: `10.1` is 10.0.0.1.
fn inet_aton(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = word(c, a, 0, env)?;
    let parts: Option<Vec<u64>> = s.split('.').map(|p| p.parse::<u8>().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit())).map(u64::from)).collect();
    match parts.as_deref() {
        Some([init @ .., last]) if init.len() <= 3 => {
            let head = init.iter().enumerate().fold(0, |n, (i, p)| n | p << (24 - 8 * i));
            Ok(Value::UInt(head | last))
        }
        _ => wrong_address(c, a, env),
    }
}

fn inet6_aton(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = word(c, a, 0, env)?;
    if let Ok(v4) = s.parse::<Ipv4Addr>() {
        return Ok(Value::bytes(v4.octets().to_vec()));
    }
    match s.parse::<Ipv6Addr>() {
        Ok(v6) => Ok(Value::bytes(v6.octets().to_vec())),
        Err(_) => wrong_address(c, a, env),
    }
}

fn inet6_ntoa(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if !c.arg(0).is_binary() {
        return wrong_address(c, a, env);
    }
    let b = bytes(c, a, 0, env)?;
    if let Ok(v4) = <[u8; 4]>::try_from(&b[..]) {
        return Ok(made(c, &Ipv4Addr::from(v4).to_string()));
    }
    match <[u8; 16]>::try_from(&b[..]) {
        Ok(v6) => {
            let ip = Ipv6Addr::from(v6);
            // ::1.2.3.4, as C's inet_ntop writes an address that ends in an IPv4 one.
            let compat = v6[..12] == [0; 12] && (v6[12], v6[13]) != (0, 0);
            Ok(made(c, &if compat { format!("::{}", Ipv4Addr::new(v6[12], v6[13], v6[14], v6[15])) } else { ip.to_string() }))
        }
        Err(_) => wrong_address(c, a, env),
    }
}

fn last_insert_id(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    if a.is_empty() {
        return Ok(Value::UInt(env.info.last_insert_id));
    }
    if a[0].is_null() {
        env.set_last_insert_id = Some(0);
        return Ok(Value::Null);
    }
    let n = cast::to_i128(&a[0], c.arg(0), env)? as u64;
    env.set_last_insert_id = Some(n);
    Ok(Value::UInt(n))
}

