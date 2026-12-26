//! Functions of pg_proc that PostgreSQL calls itself, for the binary protocol, windows,
//! aggregates, casts with a length and indexes, and that a query may call by name too.

use super::math::{self, num};
use super::{FnCtx, FnImpl, Registry};
use crate::error::{Error, Result, code};
use crate::types::{DataType, Value};
use bytes::BytesMut;

/// `<type>send`: the value as the wire's binary format has it.
fn send(a: &[Value], c: &FnCtx) -> Result<Value> {
    let ty = c.arg_type(0);
    if !crate::types::binary::supports_binary(&ty) {
        return Err(Error::new(
            code::UNDEFINED_FUNCTION,
            format!("no binary output function available for type {}", ty.display()),
        ));
    }
    let mut out = BytesMut::new();
    crate::types::binary::encode(&a[0], &ty, c.exec.fmt(), &mut out)?;
    Ok(Value::Bytea(out.to_vec().into()))
}

/// in_range(val, base, offset, sub, less): whether `val` is within `offset` of `base`.
fn in_range(a: &[Value], c: &FnCtx) -> Result<Value> {
    let flag = |i: usize| a[i].as_bool() == Some(true);
    Ok(Value::Bool(crate::exec::window::in_range(&a[0], &a[1], &a[2], flag(3), flag(4), c.exec)?))
}

/// A type's length cast, `numeric(numeric, integer)`: the value under that modifier, as an
/// explicit cast's when the third argument says so (or there is none).
fn length_cast(a: &[Value], c: &FnCtx) -> Result<Value> {
    let m = a[1].as_i64().unwrap_or(-1) as i32;
    let explicit = a.get(2).is_none_or(|x| x.as_bool() == Some(true));
    let to = crate::storage::row::with_typmod(c.ret.clone(), m);
    // (bitfromint4, bitfromint8: a length that isn't one is 1.)
    if let Value::Int4(_) | Value::Int8(_) = &a[0] {
        let to = DataType::Bit(if m <= 0 { 1 } else { m });
        return crate::types::cast::cast_value(a[0].clone(), &c.arg_type(0), &to, c.exec.fmt(), true);
    }
    crate::types::cast::apply_typmod(a[0].clone(), &to, explicit)
}

fn float8_final(a: &[Value], which: crate::exec::agg::Stat2, name: &str) -> Result<Value> {
    crate::exec::agg::float2_result(&math::float8_regr_state(&a[0], name)?, which)
}

fn int8_sum(a: &[Value], _: &FnCtx) -> Result<Value> {
    let n = |v: &Value| crate::types::numeric::Numeric::from_i64(v.as_i64().unwrap_or(0));
    Ok(match (&a[0], &a[1]) {
        (Value::Null, Value::Null) => Value::Null,
        (Value::Null, x) => Value::numeric(n(x)),
        (s, Value::Null) => s.clone(),
        (s, x) => Value::numeric(num(s).add(&n(x))),
    })
}

fn no_longer(name: &'static str) -> Error {
    Error::new(code::FEATURE_NOT_SUPPORTED, format!("{name} is no longer supported"))
}

/// ArrayGetIntegerTypmods: a type modifier's numbers as a typmodin function gets them.
fn modifiers(v: &Value) -> Result<Vec<i32>> {
    let Value::Array(a) = v else { return Err(crate::error::internal("a type modifier's array")) };
    if a.dims.len() != 1 {
        return Err(Error::new(code::ARRAY_SUBSCRIPT_ERROR, "typmod array must be one-dimensional"));
    }
    if a.items.iter().any(Value::is_null) {
        return Err(Error::new(code::NULL_VALUE_NOT_ALLOWED, "typmod array must not contain nulls"));
    }
    let number = |v: &Value| match v {
        Value::Text(s) => crate::types::text::parse_int(s, "integer", i32::MIN as i64, i32::MAX as i64).map(|n| n as i32),
        _ => Err(crate::error::internal("a type modifier's array")),
    };
    a.items.iter().map(number).collect()
}

fn bad_modifier(msg: impl Into<String>) -> Error {
    Error::new(code::INVALID_PARAMETER_VALUE, msg)
}

/// The one number a type's modifier is.
fn one_modifier(v: &Value) -> Result<i32> {
    match modifiers(v)?[..] {
        [n] => Ok(n),
        _ => Err(bad_modifier("invalid type modifier")),
    }
}

/// bpchartypmodin, varchartypmodin, bittypmodin, varbittypmodin: a length up to `most`, `header` added.
fn length_typmodin(v: &Value, name: &str, most: i32, header: i32) -> Result<Value> {
    match one_modifier(v)? {
        n if n < 1 => Err(bad_modifier(format!("length for type {name} must be at least 1"))),
        n if n > most => Err(bad_modifier(format!("length for type {name} cannot exceed {most}"))),
        n => Ok(Value::Int4(n + header)),
    }
}

/// anytime_typmodin, anytimestamp_typmodin.
fn time_typmodin(v: &Value, name: &str, zone: &str, c: &FnCtx) -> Result<Value> {
    Ok(Value::Int4(precision(one_modifier(v)?, name, zone, c)?))
}

/// Seconds' digits, at most 6.
fn precision(n: i32, name: &str, zone: &str, c: &FnCtx) -> Result<i32> {
    if n < 0 {
        return Err(bad_modifier(format!("{name}({n}){zone} precision must not be negative")));
    }
    if n > 6 {
        c.exec.notice(crate::session::warning(code::INVALID_PARAMETER_VALUE, format!("{name}({n}){zone} precision reduced to maximum allowed, 6")));
    }
    Ok(n.min(6))
}

fn numeric_typmodin(a: &[Value], _: &FnCtx) -> Result<Value> {
    let (p, s) = match modifiers(&a[0])?[..] {
        [p] => (p, 0),
        [p, s] => (p, s),
        _ => return Err(bad_modifier("invalid NUMERIC type modifier")),
    };
    if !(1..=1000).contains(&p) {
        return Err(bad_modifier(format!("NUMERIC precision {p} must be between 1 and 1000")));
    }
    if !(-1000..=1000).contains(&s) {
        return Err(bad_modifier(format!("NUMERIC scale {s} must be between -1000 and 1000")));
    }
    Ok(Value::Int4(((p << 16) | (s & 0x7ff)) + 4))
}

fn interval_typmodin(a: &[Value], c: &FnCtx) -> Result<Value> {
    const FULL: i32 = 0x7fff;
    let m = modifiers(&a[0])?;
    let invalid = || bad_modifier("invalid INTERVAL type modifier");
    // (The fields' bits: MONTH 1, YEAR 2, DAY 3, HOUR 10, MINUTE 11, SECOND 12.)
    let (year, month, day, hour, minute, second) = (1 << 2, 1 << 1, 1 << 3, 1 << 10, 1 << 11, 1 << 12);
    let ranges = [
        year, month, day, hour, minute, second, year | month, day | hour, day | hour | minute, day | hour | minute | second,
        hour | minute, hour | minute | second, minute | second, FULL,
    ];
    if m.first().is_some_and(|r| !ranges.contains(r)) {
        return Err(invalid());
    }
    let typmod = |p: i32, r: i32| ((r & FULL) << 16) | (p & 0xffff);
    Ok(Value::Int4(match m[..] {
        [FULL] => -1,
        [r] => typmod(0xffff, r),
        [r, p] => typmod(precision(p, "INTERVAL", "", c)?, r),
        _ => return Err(invalid()),
    }))
}

/// A language's validator (`validator`, its oid) called by name on function `a[0]`:
/// CheckFunctionValidatorAccess, then the body's checks unless check_function_bodies is off.
fn validate(a: &[Value], validator: u32, c: &FnCtx) -> Result<Value> {
    let oid = a[0].as_i64().unwrap_or(0) as u32;
    let cat = c.exec.catalog();
    let made = cat.functions.get(&oid).cloned();
    let (language, source) = match &made {
        // (An aggregate is an internal function.)
        Some(f) if f.agg.is_some() => (12, "aggregate_dummy".to_string()),
        Some(f) => (
            match f.language.as_str() {
                "internal" => 12,
                "c" => 13,
                "sql" => 14,
                "plpgsql" => crate::catalog::depend::PLPGSQL_LANG,
                _ => 0,
            },
            f.body.clone(),
        ),
        None => match crate::catalog::system::builtin_language(oid) {
            Some((l, s)) => (l, s),
            None => return Err(Error::new(code::UNDEFINED_FUNCTION, format!("function with OID {oid} does not exist"))),
        },
    };
    let own = match language {
        12 => 2246,
        13 => 2247,
        14 => 2248,
        _ => 13680,
    };
    if own != validator {
        return Err(Error::new(
            code::INSUFFICIENT_PRIVILEGE,
            format!("language validation function {validator} called for language {language} instead of {own}"),
        ));
    }
    match &made {
        // (fmgrtab has no aggregate_dummy.)
        _ if language == 12 && (source == "aggregate_dummy" || crate::catalog::system::builtin_by_prosrc(source.trim()).is_none()) => {
            return Err(Error::new(code::UNDEFINED_FUNCTION, format!("there is no built-in function named \"{source}\"")));
        }
        Some(f) => {
            // (Of the language too: it is trusted, PUBLIC's.)
            let me = c.exec.current_user();
            let held = cat.obj_mask(crate::catalog::acl::ObjKind::Function, oid, me, 0).0;
            if held & crate::catalog::acl::EXECUTE == 0 {
                return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, format!("permission denied for function {}", f.name)));
            }
            crate::session::ddl::validate_body(c.exec, f)?;
        }
        None => {}
    }
    Ok(Value::Null)
}

/// Function `oid` as pg_proc has it, unless there is one with its name and arguments already.
fn add(r: &mut Registry, oid: u32, imp: FnImpl) {
    let there = super::builtin_signature(oid)
        .is_some_and(|s| r.funcs.get(s.name).is_some_and(|l| l.iter().any(|f| super::param_oids(&f.args) == s.args)));
    if !there {
        r.from_pg(oid, Some(imp), None);
    }
}

pub fn register(r: &mut Registry) {
    use crate::exec::agg::Stat2;
    // The send functions, of the types there are.
    for (typ, procs) in crate::catalog::type_procs::TYPE_PROCS {
        let known = DataType::from_oid(*typ).is_some_and(|t| crate::types::binary::supports_binary(&t));
        if procs[4] != 0 && known {
            add(r, procs[4], send);
        }
    }
    // (array_send, record_send, enum_send, range_send, multirange_send.)
    for oid in [2401, 2403, 3533, 3837, 4234] {
        add(r, oid, send);
    }
    for oid in 4126..=4141 {
        add(r, oid, in_range);
    }
    for oid in [668, 669, 1200, 1683, 1685, 1687, 1703, 1961, 1967, 1968, 1969, 2075] {
        add(r, oid, length_cast);
    }
    let finals: [(u32, FnImpl); 11] = [
        (2807, |a, _| float8_final(a, Stat2::RegrSxx, "float8_regr_sxx")),
        (2808, |a, _| float8_final(a, Stat2::RegrSyy, "float8_regr_syy")),
        (2809, |a, _| float8_final(a, Stat2::RegrSxy, "float8_regr_sxy")),
        (2810, |a, _| float8_final(a, Stat2::RegrAvgX, "float8_regr_avgx")),
        (2811, |a, _| float8_final(a, Stat2::RegrAvgY, "float8_regr_avgy")),
        (2812, |a, _| float8_final(a, Stat2::RegrR2, "float8_regr_r2")),
        (2813, |a, _| float8_final(a, Stat2::RegrSlope, "float8_regr_slope")),
        (2814, |a, _| float8_final(a, Stat2::RegrIntercept, "float8_regr_intercept")),
        (2815, |a, _| float8_final(a, Stat2::CovarPop, "float8_covar_pop")),
        (2816, |a, _| float8_final(a, Stat2::CovarSamp, "float8_covar_samp")),
        (2817, |a, _| float8_final(a, Stat2::Corr, "float8_corr")),
    ];
    let others: [(u32, FnImpl); 14] = [
        // Transition functions of sum and count, and avg's inverse sum.
        (766, |a, _| match a[0].as_i64().map(|v| (v as i32).checked_add(1)) {
            Some(Some(v)) => Ok(Value::Int4(v)),
            _ => Err(Error::new(code::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")),
        }),
        (1842, int8_sum),
        (2805, math::int8inc),
        (3572, |a, _| {
            let [n, sum] = math::int8_avg_state(&a[0])?;
            Ok(if n == 0 { Value::Null } else { Value::Int8(sum) })
        }),
        // Index and hash support.
        (3480, super::btcmp::memcmp_style),
        (5051, |_, _| Ok(Value::Bool(true))),
        // (It asks for its input collation, which a call with an oid never has.)
        (5050, |_, _| {
            Err(Error::new(code::INDETERMINATE_COLLATION, "could not determine which collation to use for string comparison")
                .hint("Use the COLLATE clause to set the collation explicitly."))
        }),
        (6419, super::btcmp::hash32),
        (6420, super::btcmp::hash64),
        (6423, super::btcmp::hash32),
        (6424, super::btcmp::hash64),
        // (In pg_proc still, and refused.)
        (1035, |_, _| Err(no_longer("aclinsert"))),
        (1036, |_, _| Err(no_longer("aclremove"))),
        // (No extension there is calls it in its script.)
        (3086, |_, _| {
            Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "pg_extension_config_dump() can only be called from an SQL script executed by CREATE EXTENSION",
            ))
        }),
    ];
    let typmodins: [(u32, FnImpl); 10] = [
        (2913, |a, _| length_typmodin(&a[0], "char", 10_485_760, 4)),
        (2915, |a, _| length_typmodin(&a[0], "varchar", 10_485_760, 4)),
        (2919, |a, _| length_typmodin(&a[0], "bit", 83_886_080, 0)),
        (2902, |a, _| length_typmodin(&a[0], "varbit", 83_886_080, 0)),
        (2909, |a, c| time_typmodin(&a[0], "TIME", "", c)),
        (2911, |a, c| time_typmodin(&a[0], "TIME", " WITH TIME ZONE", c)),
        (2905, |a, c| time_typmodin(&a[0], "TIMESTAMP", "", c)),
        (2907, |a, c| time_typmodin(&a[0], "TIMESTAMP", " WITH TIME ZONE", c)),
        (2917, numeric_typmodin),
        (2903, interval_typmodin),
    ];
    let validators: [(u32, FnImpl); 4] = [
        (2246, |a, c| validate(a, 2246, c)),
        (2247, |a, c| validate(a, 2247, c)),
        (2248, |a, c| validate(a, 2248, c)),
        (13680, |a, c| validate(a, 13680, c)),
    ];
    for (oid, f) in typmodins.into_iter().chain(validators) {
        add(r, oid, f);
    }
    for (oid, f) in finals.into_iter().chain(others) {
        add(r, oid, f);
    }
}
