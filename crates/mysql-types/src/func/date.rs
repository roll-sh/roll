//! Date and time functions.

use super::string::{ascii, given, int, made, small_int, word};
use super::{Call, Def, Volatility, def};
use crate::cast;
use crate::decimal::Decimal;
use crate::env::Env;
use crate::error::{Error, Result};
use crate::temporal::{self, DateTime, MAX_TIME, MICROS, Time, date_of_day, day_number, days_in_month};
use crate::types::{Kind, NOT_FIXED, Type};
use crate::value::Value;
use crate::zone::Zone;
use std::sync::Arc;

const DAY: i64 = 86_400 * MICROS;

pub(super) static DEFS: &[Def] = &[
    def("now", 0, 1, now_type, |c, _, e| Ok(Value::DateTime(cut(e.now(), c.ty.scale)))).vol(Volatility::Statement),
    def("current_timestamp", 0, 1, now_type, |c, _, e| Ok(Value::DateTime(cut(e.now(), c.ty.scale)))).vol(Volatility::Statement),
    def("localtime", 0, 1, now_type, |c, _, e| Ok(Value::DateTime(cut(e.now(), c.ty.scale)))).vol(Volatility::Statement),
    def("localtimestamp", 0, 1, now_type, |c, _, e| Ok(Value::DateTime(cut(e.now(), c.ty.scale)))).vol(Volatility::Statement),
    def("utc_timestamp", 0, 1, now_type, |c, _, e| Ok(Value::DateTime(cut(Zone::utc().to_local(e.now_utc), c.ty.scale)))).vol(Volatility::Statement),
    def("sysdate", 0, 1, now_type, sysdate).vol(Volatility::Volatile),
    def("curdate", 0, 0, today_type, |_, _, e| Ok(Value::DateTime(e.now().date_part()))).vol(Volatility::Statement),
    def("current_date", 0, 0, today_type, |_, _, e| Ok(Value::DateTime(e.now().date_part()))).vol(Volatility::Statement),
    def("utc_date", 0, 0, today_type, |_, _, e| Ok(Value::DateTime(Zone::utc().to_local(e.now_utc).date_part()))).vol(Volatility::Statement),
    def("curtime", 0, 1, now_type, |c, _, e| Ok(Value::Time(Time(cut(e.now(), c.ty.scale).time_part())))).vol(Volatility::Statement),
    def("current_time", 0, 1, now_type, |c, _, e| Ok(Value::Time(Time(cut(e.now(), c.ty.scale).time_part())))).vol(Volatility::Statement),
    def("utc_time", 0, 1, now_type, |c, _, e| Ok(Value::Time(Time(cut(Zone::utc().to_local(e.now_utc), c.ty.scale).time_part())))).vol(Volatility::Statement),
    def("date", 1, 1, date_type, |c, a, e| Ok(day_of(c, a, 0, e, Zeros::Refused)?.map_or(Value::Null, |d| Value::DateTime(d.date_part())))),
    def("time", 1, 1, |c, _| { c.ty = Type::temporal(Kind::Time, fsp(c, 0)); Ok(()) }, |c, a, e| Ok(cast::to_time(&a[0], c.arg(0), e)?.map_or(Value::Null, Value::Time))),
    def("timestamp", 1, 2, timestamp_type, timestamp),
    def("year", 1, 1, |c, _| { c.ty = Type { zerofill: false, ..Type::new(Kind::Year) }; Ok(()) }, |c, a, e| Ok(day_of(c, a, 0, e, Zeros::Allowed)?.map_or(Value::Null, |d| Value::UInt(d.year as u64)))),
    def("month", 1, 1, small_int::<3>, |c, a, e| part(c, a, e, Zeros::Allowed, |d, _| d.month as i64)),
    def("day", 1, 1, small_int::<3>, |c, a, e| part(c, a, e, Zeros::Allowed, |d, _| d.day as i64)),
    def("dayofmonth", 1, 1, small_int::<3>, |c, a, e| part(c, a, e, Zeros::Allowed, |d, _| d.day as i64)),
    def("quarter", 1, 1, small_int::<2>, |c, a, e| part(c, a, e, Zeros::Allowed, |d, _| (d.month as i64 + 2) / 3)),
    def("hour", 1, 1, small_int::<4>, |c, a, e| clock(c, a, e, |t| t.1 as i64)),
    def("minute", 1, 1, small_int::<3>, |c, a, e| clock(c, a, e, |t| t.2 as i64)),
    def("second", 1, 1, small_int::<3>, |c, a, e| clock(c, a, e, |t| t.3 as i64)),
    def("microsecond", 1, 1, small_int::<21>, |c, a, e| clock(c, a, e, |t| t.4 as i64)),
    def("dayofweek", 1, 1, small_int::<2>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| (d.weekday() as i64 + 1) % 7 + 1)),
    def("weekday", 1, 1, small_int::<2>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| d.weekday() as i64)),
    def("dayofyear", 1, 1, small_int::<4>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| d.day_of_year() as i64)),
    def("weekofyear", 1, 1, small_int::<3>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| d.week(3).0 as i64)),
    def("week", 1, 2, small_int::<3>, |c, a, e| week(c, a, e, |d, m| d.week(m).0 as i64)),
    def("yearweek", 1, 2, small_int::<7>, |c, a, e| week(c, a, e, |d, m| { let (w, y) = d.week(m | 2); y as i64 * 100 + w as i64 })),
    def("dayname", 1, 1, |c, e| ascii(c, 9, e), |c, a, e| named(c, a, e, Zeros::Refused, |d| Some(DAYS[d.weekday() as usize]))),
    def("monthname", 1, 1, |c, e| ascii(c, 9, e), |c, a, e| named(c, a, e, Zeros::Allowed, |d| (d.month as usize).checked_sub(1).map(|m| MONTHS[m]))),
    def("last_day", 1, 1, date_type, last_day),
    def("to_days", 1, 1, small_int::<8>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| d.day_number())),
    def("to_seconds", 1, 1, small_int::<21>, |c, a, e| part(c, a, e, Zeros::Refused, |d, _| d.linear() / MICROS)),
    def("from_days", 1, 1, date_type, |c, a, e| match int(c, a, 0, e)? {
        // (Of the days after 9999 only these are too many. Others are no days.)
        3_652_425..=3_652_499 => overflowed(e, "from_days"),
        n => Ok(Value::DateTime(date_of_day(n).unwrap_or(DateTime::ZERO))),
    }),
    def("datediff", 2, 2, small_int::<9>, datediff),
    def("timediff", 2, 2, |c, _| { c.ty = Type::temporal(Kind::Time, fsp(c, 0).max(fsp(c, 1))); Ok(()) }, timediff),
    def("time_to_sec", 1, 1, small_int::<10>, |c, a, e| Ok(cast::to_time(&a[0], c.arg(0), e)?.map_or(Value::Null, |t| Value::Int(t.0 / MICROS)))),
    def("sec_to_time", 1, 1, |c, _| { c.ty = Type::temporal(Kind::Time, if c.arg(0).is_string() && !c.arg(0).literal_bits { 6 } else { fsp(c, 0) }); Ok(()) }, sec_to_time),
    def("makedate", 2, 2, date_type, makedate),
    def("maketime", 3, 3, |c, _| { c.ty = Type::temporal(Kind::Time, fsp(c, 2)); Ok(()) }, maketime),
    def("period_add", 2, 2, small_int::<21>, |c, a, e| { let n = int(c, a, 1, e)?; Ok(Value::Int(of_period(period(c, a, 0, e)?.saturating_add(n)))) }),
    def("period_diff", 2, 2, small_int::<21>, |c, a, e| Ok(Value::Int(period(c, a, 0, e)? - period(c, a, 1, e)?))),
    def("unix_timestamp", 0, 1, unix_type, unix_timestamp).vol(Volatility::Statement),
    def("from_unixtime", 1, 2, from_unix_type, from_unixtime),
    def("convert_tz", 3, 3, |c, _| { c.ty = Type::temporal(Kind::DateTime, fsp(c, 0)); Ok(()) }, convert_tz),
    def("date_add", 3, 3, add_type, |c, a, e| add(c, a, e, 1)).nulls(),
    def("date_sub", 3, 3, add_type, |c, a, e| add(c, a, e, -1)).nulls(),
    // With two arguments they count days.
    def("adddate", 2, 3, add_type, |c, a, e| add(c, a, e, 1)).nulls(),
    def("subdate", 2, 3, add_type, |c, a, e| add(c, a, e, -1)).nulls(),
    def("timestampadd", 3, 3, add_type, timestampadd),
    def("timestampdiff", 3, 3, |c, e| { unit_arg(c, 0)?; small_int::<21>(c, e) }, timestampdiff),
    def("extract", 2, 2, |c, _| { let n = unit_arg(c, 0)?.digits() + 1; c.ty = Type { length: n, ..Type::new(Kind::BigInt) }; Ok(()) }, extract),
    def("addtime", 2, 2, addtime_type, |c, a, e| addtime(c, a, e, 1)),
    def("subtime", 2, 2, addtime_type, |c, a, e| addtime(c, a, e, -1)),
    def("date_format", 2, 2, format_type, date_format),
    def("time_format", 2, 2, format_type, time_format),
    def("str_to_date", 2, 2, str_to_date_type, str_to_date),
    def("get_format", 2, 2, |c, e| ascii(c, 17, e), get_format),
];

pub(super) const DAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub(super) const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// [`fsp`] where only a date and time will do: a text that is none has six digits.
fn date_fsp(c: &Call, i: usize) -> u8 {
    match &c.args[i].value {
        Some(Value::Bytes(b)) if c.arg(i).is_string() && !temporal::parse_datetime(b).is_some_and(|p| p.value.is_real()) => 6,
        _ => fsp(c, i),
    }
}

/// Digits of fraction argument `i` brings into a result.
fn fsp(c: &Call, i: usize) -> u8 {
    let t = c.arg(i);
    match (&c.args[i].value, t.kind) {
        // A constant text says how many; one that says no time has them all.
        (Some(Value::Bytes(b)), _) if t.is_string() && (temporal::parse_datetime(b).is_some_and(|p| p.value.is_real()) || temporal::parse_time(b).is_some()) => b.iter().rposition(|x| *x == b'.').map_or(0, |p| b[p + 1..].iter().take_while(|x| x.is_ascii_digit()).count().min(6) as u8),
        (_, Kind::Float | Kind::Double) if t.scale != NOT_FIXED => t.scale.min(6),
        (_, Kind::Decimal | Kind::Time | Kind::DateTime | Kind::Timestamp) => t.scale.min(6),
        _ if t.is_integer() || t.literal_bits || matches!(t.kind, Kind::Date | Kind::Null) => 0,
        _ => 6,
    }
}

fn now_type(c: &mut Call, _: &Env) -> Result<()> {
    let n = match c.args.first().map(|a| &a.value) {
        None => 0,
        Some(Some(Value::Int(n))) => *n,
        Some(Some(Value::UInt(n))) => (*n).min(100) as i64,
        Some(_) => return Err(Error::unsupported(format_args!("{} with a precision that is no constant", c.def.name))),
    };
    if !(0..=6).contains(&n) {
        return Err(Error::new(1426, format!("Too-big precision {n} specified for '{}'. Maximum is 6.", c.def.name)));
    }
    let kind = if matches!(c.def.name, "curtime" | "current_time" | "utc_time") { Kind::Time } else { Kind::DateTime };
    c.ty = Type::temporal(kind, n as u8);
    if kind == Kind::Time {
        // The time of day has no sign and no third digit of hours.
        c.ty.length -= 2;
    }
    c.nullable = false;
    Ok(())
}

fn today_type(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = Type::new(Kind::Date);
    c.nullable = false;
    Ok(())
}

fn date_type(c: &mut Call, _: &Env) -> Result<()> {
    c.ty = Type::new(Kind::Date);
    Ok(())
}

fn cut(d: DateTime, fsp: u8) -> DateTime {
    d.round(fsp, true).unwrap_or(d)
}

fn sysdate(c: &Call, _: &[Value], env: &mut Env) -> Result<Value> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64);
    Ok(Value::DateTime(cut(env.zone.to_local(now), c.ty.scale)))
}

/// Whether a date with a zero month or day will do: YEAR('2024-00-00') is 2024, whatever sql_mode.
#[derive(Clone, Copy, PartialEq)]
enum Zeros {
    Allowed,
    Refused,
}

fn day_of(c: &Call, a: &[Value], i: usize, env: &mut Env, zeros: Zeros) -> Result<Option<DateTime>> {
    let mode = env.mode;
    if zeros == Zeros::Allowed {
        // The number 0 is the zero date; the text '0000-00-00' only where sql_mode has it.
        env.mode.no_zero_date &= matches!(a[i], Value::Bytes(_));
        env.mode.no_zero_in_date = false;
    }
    let d = cast::to_datetime(&a[i], c.arg(i), env);
    env.mode = mode;
    Ok(d?.filter(|d| zeros == Zeros::Allowed || !d.has_zero_part()))
}

fn part(c: &Call, a: &[Value], env: &mut Env, zeros: Zeros, f: fn(&DateTime, &Env) -> i64) -> Result<Value> {
    Ok(day_of(c, a, 0, env, zeros)?.map_or(Value::Null, |d| Value::Int(f(&d, env))))
}

type Parts = (bool, u32, u32, u32, u32);

fn clock(c: &Call, a: &[Value], env: &mut Env, f: fn(Parts) -> i64) -> Result<Value> {
    Ok(cast::to_time(&a[0], c.arg(0), env)?.map_or(Value::Null, |t| Value::Int(f(t.parts()))))
}

fn week(c: &Call, a: &[Value], env: &mut Env, f: fn(&DateTime, u8) -> i64) -> Result<Value> {
    let mode = match a.get(1) {
        Some(_) => int(c, a, 1, env)? as u8 & 7,
        None if c.def.name == "week" => env.default_week_format & 7,
        None => 0,
    };
    Ok(day_of(c, a, 0, env, Zeros::Refused)?.map_or(Value::Null, |d| Value::Int(f(&d, mode))))
}

fn named(c: &Call, a: &[Value], env: &mut Env, zeros: Zeros, f: fn(&DateTime) -> Option<&'static str>) -> Result<Value> {
    Ok(day_of(c, a, 0, env, zeros)?.and_then(|d| f(&d)).map_or(Value::Null, |s| made(c, s)))
}

fn last_day(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    Ok(match day_of(c, a, 0, env, Zeros::Allowed)? {
        Some(d) if d.month > 0 => Value::DateTime(DateTime::date(d.year, d.month, days_in_month(d.year as u32, d.month as u32) as u8)),
        _ => Value::Null,
    })
}

fn datediff(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (x, y) = (day_of(c, a, 0, env, Zeros::Refused)?, day_of(c, a, 1, env, Zeros::Refused)?);
    Ok(match (x, y) {
        (Some(x), Some(y)) => Value::Int(x.day_number() - y.day_number()),
        _ => Value::Null,
    })
}

/// A result past 838 hours is the end, with a warning; a strict change ends with it.
fn clamp_time(t: i64, env: &mut Env) -> Result<Value> {
    past_the_end(t, env, || Time(t).text(if t % MICROS == 0 { 0 } else { 6 }))
}

fn past_the_end(t: i64, env: &mut Env, shown: impl FnOnce() -> String) -> Result<Value> {
    if t.abs() > MAX_TIME {
        env.strict(1292, format!("Truncated incorrect time value: '{}'", shown()))?;
    }
    Ok(Value::Time(Time(t.clamp(-MAX_TIME, MAX_TIME))))
}

/// Whether a value is a date and time: a text or number decides by what it says. A DATE isn't.
fn dated(v: &Value, t: &Type) -> bool {
    let long = |n: u64| n >= 10_000_000_000;
    match v {
        Value::Bytes(b) => temporal::parse_datetime(b).is_some_and(|p| p.has_time) && b.trim_ascii().len() >= 12,
        Value::Int(n) => long(n.max(&0).unsigned_abs()),
        Value::UInt(n) => long(*n),
        Value::Decimal(d) => long(d.to_i128().and_then(|n| u64::try_from(n).ok()).unwrap_or(0)),
        Value::Real(r) => long(*r as u64),
        _ => matches!(t.kind, Kind::DateTime | Kind::Timestamp),
    }
}

/// Both must be of a kind: times, dates, or dates with a time.
fn timediff(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let full = [0, 1].map(|i| dated(&a[i], c.arg(i)));
    let day = [0, 1].map(|i| c.arg(i).kind == Kind::Date);
    let clock = [0, 1].iter().any(|&i| c.arg(i).kind == Kind::Time);
    if full[0] != full[1] || (full[0] || clock) && (day[0] || day[1]) {
        return Ok(Value::Null);
    }
    if full[0] || day[0] || day[1] {
        let (Some(x), Some(y)) = (day_of(c, a, 0, env, Zeros::Refused)?, day_of(c, a, 1, env, Zeros::Refused)?) else { return Ok(Value::Null) };
        return clamp_time(x.linear() - y.linear(), env);
    }
    let (Some(x), Some(y)) = (cast::to_time(&a[0], c.arg(0), env)?, cast::to_time(&a[1], c.arg(1), env)?) else { return Ok(Value::Null) };
    clamp_time(x.0 - y.0, env)
}

/// A number of seconds in microseconds.
fn seconds(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<i64> {
    let d = cast::to_decimal(&a[i], c.arg(i), env)?;
    let v = d.to_scaled(6).unwrap_or(if d.is_negative() { i128::MIN } else { i128::MAX });
    Ok(v.clamp(-(1 << 62), 1 << 62) as i64)
}

fn sec_to_time(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = seconds(c, a, 0, env)?;
    let shown = match &a[0] {
        Value::Real(_) => cast::to_decimal(&a[0], c.arg(0), env)?.to_string(),
        v => cast::shown(&cast::to_text(v, c.arg(0), env), c.arg(0)),
    };
    past_the_end(s, env, || shown)
}

fn makedate(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (y, n) = (int(c, a, 0, env)?, int(c, a, 1, env)?);
    let y = match y {
        0..=69 => y + 2000,
        70..=99 => y + 1900,
        _ => y,
    };
    if !(0..=9999).contains(&y) || n < 1 {
        return Ok(Value::Null);
    }
    Ok(date_of_day(day_number(y as u32, 1, 1).saturating_add(n - 1)).map_or(Value::Null, Value::DateTime))
}

fn maketime(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (h, m, s) = (int(c, a, 0, env)?, int(c, a, 1, env)?, seconds(c, a, 2, env)?);
    if !(0..60).contains(&m) || !(0..60 * MICROS).contains(&s) {
        return Ok(Value::Null);
    }
    let t = h.unsigned_abs().min(1 << 30) as i64 * 3600 * MICROS + m * 60 * MICROS + s;
    // (All of its hours are shown.)
    let rest = Time(m * 60 * MICROS + s).text(c.ty.scale);
    past_the_end(if h < 0 { -t } else { t }, env, || format!("{}{:02}{}", if h < 0 { "-" } else { "" }, h.unsigned_abs(), &rest[2..]))
}

/// Months since year 0 of `YYMM` or `YYYYMM`.
fn period(c: &Call, a: &[Value], i: usize, env: &mut Env) -> Result<i64> {
    let p = int(c, a, i, env)?;
    let (y, m) = (p / 100, p % 100);
    if p <= 0 || !(1..=12).contains(&m) {
        return Err(Error::new(1210, format!("Incorrect arguments to {}", c.def.name)));
    }
    let y = if y < 70 { y + 2000 } else if y < 100 { y + 1900 } else { y };
    Ok(y.saturating_mul(12).saturating_add(m - 1))
}

fn of_period(m: i64) -> i64 {
    if m <= 0 { 0 } else { (m / 12).saturating_mul(100).saturating_add(m % 12 + 1) }
}

fn unix_type(c: &mut Call, _: &Env) -> Result<()> {
    let f = if c.args.is_empty() { 0 } else { date_fsp(c, 0) };
    c.ty = if f == 0 { Type { length: 21, ..Type::new(Kind::BigInt) } } else { Type::decimal(11 + f as u32, f) };
    Ok(())
}

fn unix_timestamp(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let utc = match a.first() {
        None => env.now_utc,
        Some(Value::Timestamp(t)) => *t,
        Some(_) => match day_of(c, a, 0, env, Zeros::Allowed)? {
            None => return Ok(if c.ty.is_integer() { Value::Int(0) } else { Value::Decimal(Decimal::from_i128(0, c.ty.scale)) }),
            Some(d) if d.has_zero_part() => 0,
            Some(d) => env.zone.to_utc(&d).0,
        },
    };
    // Outside 1970-01-01 00:00:00 to 3001-01-18 23:59:59 it is 0.
    let utc = if (0..32_536_771_200 * MICROS).contains(&utc) { utc } else { 0 };
    if c.ty.is_integer() {
        return Ok(Value::Int(utc / MICROS));
    }
    Ok(Value::Decimal(Decimal::from_i128(utc as i128, 6).truncate(c.ty.scale).unwrap_or(Decimal::ZERO)))
}

fn from_unix_type(c: &mut Call, env: &Env) -> Result<()> {
    if c.args.len() == 2 {
        return format_type(c, env);
    }
    c.ty = Type::temporal(Kind::DateTime, fsp(c, 0));
    Ok(())
}

fn from_unixtime(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let s = seconds(c, a, 0, env)?;
    if !(0..32_536_771_200 * MICROS).contains(&s) {
        return Ok(Value::Null);
    }
    let d = env.zone.to_local(s);
    if a.len() == 1 {
        return Ok(d.round(c.ty.scale, false).map_or(Value::Null, Value::DateTime));
    }
    Ok({
        let f = word(c, a, 1, env)?;
        formatted(&d, d.time_part(), &f, env, false)?.map_or(Value::Null, |s| made(c, &s))
    })
}

fn convert_tz(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let Some(d) = day_of(c, a, 0, env, Zeros::Refused)? else { return Ok(Value::Null) };
    let (Ok(from), Ok(to)) = (Zone::parse(&word(c, a, 1, env)?), Zone::parse(&word(c, a, 2, env)?)) else { return Ok(Value::Null) };
    let utc = from.to_utc(&d).0;
    // What a TIMESTAMP can't hold stays as it is.
    if !(MICROS..32_536_771_200 * MICROS).contains(&utc) {
        return Ok(Value::DateTime(d));
    }
    Ok(Value::DateTime(to.to_local(utc)))
}

/// A unit of INTERVAL, EXTRACT and TIMESTAMPDIFF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Microsecond, Second, Minute, Hour, Day, Week, Month, Quarter, Year,
    SecondMicrosecond, MinuteMicrosecond, MinuteSecond, HourMicrosecond, HourSecond, HourMinute,
    DayMicrosecond, DaySecond, DayMinute, DayHour, YearMonth,
}

impl Unit {
    /// `DAY`, `SQL_TSI_DAY`, `DAY_HOUR`… in any case.
    pub fn parse(s: &str) -> Option<Unit> {
        use Unit::*;
        let up = s.to_ascii_uppercase();
        Some(match up.strip_prefix("SQL_TSI_").unwrap_or(&up) {
            "MICROSECOND" | "FRAC_SECOND" => Microsecond,
            "SECOND" => Second,
            "MINUTE" => Minute,
            "HOUR" => Hour,
            "DAY" => Day,
            "WEEK" => Week,
            "MONTH" => Month,
            "QUARTER" => Quarter,
            "YEAR" => Year,
            "SECOND_MICROSECOND" => SecondMicrosecond,
            "MINUTE_MICROSECOND" => MinuteMicrosecond,
            "MINUTE_SECOND" => MinuteSecond,
            "HOUR_MICROSECOND" => HourMicrosecond,
            "HOUR_SECOND" => HourSecond,
            "HOUR_MINUTE" => HourMinute,
            "DAY_MICROSECOND" => DayMicrosecond,
            "DAY_SECOND" => DaySecond,
            "DAY_MINUTE" => DayMinute,
            "DAY_HOUR" => DayHour,
            "YEAR_MONTH" => YearMonth,
            _ => return None,
        })
    }

    /// The parts a compound unit has, the largest first: microseconds each, or 0 for the fraction.
    fn parts(self) -> &'static [i64] {
        use Unit::*;
        const S: i64 = MICROS;
        const M: i64 = 60 * S;
        const H: i64 = 60 * M;
        match self {
            SecondMicrosecond => &[S, 0],
            MinuteMicrosecond => &[M, S, 0],
            MinuteSecond => &[M, S],
            HourMicrosecond => &[H, M, S, 0],
            HourSecond => &[H, M, S],
            HourMinute => &[H, M],
            DayMicrosecond => &[DAY, H, M, S, 0],
            DaySecond => &[DAY, H, M, S],
            DayMinute => &[DAY, H, M],
            DayHour => &[DAY, H],
            _ => &[],
        }
    }

    /// The digits EXTRACT's number has at most.
    fn digits(self) -> u32 {
        use Unit::*;
        match self {
            Quarter => 1,
            Second | Minute | Day | Week | Month => 2,
            Hour => 3,
            Year | MinuteSecond => 4,
            Microsecond | YearMonth => 6,
            HourMinute => 5,
            HourSecond => 7,
            SecondMicrosecond | DayHour => 8,
            MinuteMicrosecond | DayMinute => 10,
            DaySecond => 12,
            HourMicrosecond => 13,
            DayMicrosecond => 19,
        }
    }

    /// It is counted in months, or in whole days.
    fn is_date(self) -> bool {
        matches!(self, Unit::Day | Unit::Week | Unit::Month | Unit::Quarter | Unit::Year | Unit::YearMonth)
    }

    fn has_day(self) -> bool {
        self.is_date() || matches!(self, Unit::DayMicrosecond | Unit::DaySecond | Unit::DayMinute | Unit::DayHour)
    }

    fn has_micros(self) -> bool {
        matches!(self, Unit::Microsecond | Unit::SecondMicrosecond | Unit::MinuteMicrosecond | Unit::HourMicrosecond | Unit::DayMicrosecond)
    }
}

/// What an INTERVAL adds: months, or microseconds.
#[derive(Clone, Copy, Debug)]
enum Span {
    Months(i64),
    Micros(i128),
}

/// The unit is a constant: argument `i`'s text.
fn unit_arg(c: &mut Call, i: usize) -> Result<Unit> {
    let name = match &c.args[i].value {
        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        _ => String::new(),
    };
    let u = Unit::parse(&name).ok_or_else(|| Error::new(1064, format!("You have an error in your SQL syntax near '{name}'")))?;
    Ok(bind_unit(c, u))
}

fn bind_unit(c: &mut Call, u: Unit) -> Unit {
    c.data = Some(Arc::new(u));
    u
}

fn unit(c: &Call) -> Unit {
    *c.data::<Unit>().expect("bound with a unit")
}

/// `date_add(date, amount, unit)`: a DATE stays one while the unit has no time in it.
fn add_type(c: &mut Call, env: &Env) -> Result<()> {
    let stamp = c.def.name == "timestampadd";
    let (d, n, u) = if stamp { (2, 1, unit_arg(c, 0)?) } else if c.args.len() == 2 { (0, 1, bind_unit(c, Unit::Day)) } else { (0, 1, unit_arg(c, 2)?) };
    let t = c.arg(d).clone();
    c.nullable = true;
    let amount = match u {
        Unit::Second => fsp(c, n),
        _ if u.has_micros() => 6,
        _ => 0,
    };
    c.ty = match t.kind {
        Kind::Date if u.is_date() => Type::new(Kind::Date),
        Kind::Date => Type::temporal(Kind::DateTime, amount),
        Kind::DateTime | Kind::Timestamp => Type::temporal(Kind::DateTime, t.scale.max(amount)),
        // A TIME stays one while the unit has no day in it.
        Kind::Time if !stamp && !u.has_day() => Type::temporal(Kind::Time, t.scale.max(amount)),
        Kind::Time => Type::temporal(Kind::DateTime, t.scale.max(amount)),
        // A text or number gives a text: a date's or a date and time's.
        _ => Type::string(Kind::Char, 29, env.collation),
    };
    Ok(())
}

fn span(c: &Call, a: &[Value], i: usize, u: Unit, env: &mut Env) -> Result<Option<Span>> {
    let t = c.arg(i);
    if u == Unit::Second {
        let d = cast::to_decimal(&a[i], t, env)?;
        return Ok(d.to_scaled(6).map(Span::Micros));
    }
    let parts = u.parts();
    if parts.is_empty() && u != Unit::YearMonth {
        let n = cast::to_i64(&a[i], t, env)?;
        return Ok(Some(match u {
            Unit::Microsecond => Span::Micros(n as i128),
            Unit::Minute => Span::Micros(n as i128 * 60 * MICROS as i128),
            Unit::Hour => Span::Micros(n as i128 * 3600 * MICROS as i128),
            Unit::Day => Span::Micros(n as i128 * DAY as i128),
            Unit::Week => Span::Micros(n as i128 * 7 * DAY as i128),
            Unit::Quarter => Span::Months(n.saturating_mul(3)),
            Unit::Year => Span::Months(n.saturating_mul(12)),
            _ => Span::Months(n),
        }));
    }
    // '1:30', '1 02:03': numbers with anything between them; what's missing is on the left.
    let s = String::from_utf8_lossy(&cast::text_of(&a[i], t, env)?).into_owned();
    let s = s.trim_start();
    let neg = s.starts_with('-');
    let count = if u == Unit::YearMonth { 2 } else { parts.len() };
    let mut fields: Vec<&str> = s.split(|c: char| !c.is_ascii_digit()).filter(|f| !f.is_empty()).collect();
    if fields.len() > count {
        fields.truncate(count);
    }
    let mut n = vec![0i128; count];
    let from = count - fields.len();
    for (k, f) in fields.iter().enumerate() {
        n[from + k] = f.parse::<i64>().unwrap_or(i64::MAX) as i128;
    }
    if u == Unit::YearMonth {
        let m = (n[0] * 12 + n[1]).min(i64::MAX as i128) as i64;
        return Ok(Some(Span::Months(if neg { -m } else { m })));
    }
    let mut total = 0i128;
    for (k, size) in parts.iter().enumerate() {
        total += if *size == 0 {
            // A fraction is read as digits after the point: '1.5' is half a second.
            let digits = fields.last().map_or(6, |f| f.len()).min(6) as u32;
            n[k] * 10i128.pow(6 - digits)
        } else {
            n[k].saturating_mul(*size as i128)
        };
    }
    Ok(Some(Span::Micros(if neg { -total } else { total })))
}

/// A date and time moved by a span; `None` outside years 0 to 9999.
fn moved(d: &DateTime, by: Span, sign: i128) -> Option<DateTime> {
    match by {
        Span::Micros(n) => {
            let v = d.linear() as i128 + n.checked_mul(sign)?;
            DateTime::from_linear(i64::try_from(v).ok()?)
        }
        Span::Months(n) => {
            let m = d.year as i128 * 12 + d.month as i128 - 1 + n as i128 * sign;
            if !(0..120_000).contains(&m) {
                return None;
            }
            let (year, month) = ((m / 12) as u32, (m % 12) as u32 + 1);
            Some(DateTime { year: year as u16, month: month as u8, day: d.day.min(days_in_month(year, month) as u8), ..*d })
        }
    }
}

fn overflowed(env: &mut Env, what: &str) -> Result<Value> {
    env.strict(1441, format!("Datetime function: {what} field overflow"))?;
    Ok(Value::Null)
}

fn add(c: &Call, a: &[Value], env: &mut Env, sign: i128) -> Result<Value> {
    let u = unit(c);
    if c.ty.kind != Kind::Time {
        return add_to_date(c, a, (0, 1), sign, u, env);
    }
    if a.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let Some(t) = cast::to_time(&a[0], c.arg(0), env)? else { return Ok(Value::Null) };
    let Some(Span::Micros(n)) = span(c, a, 1, u, env)? else { return overflowed(env, "time") };
    let v = t.0 as i128 + n * sign;
    if v.abs() > MAX_TIME as i128 { overflowed(env, "time") } else { Ok(Value::Time(Time(v as i64))) }
}

/// `which` is where the date and the amount are among the arguments. The date is looked at first,
/// and says so when it is none.
fn add_to_date(c: &Call, a: &[Value], which: (usize, usize), sign: i128, u: Unit, env: &mut Env) -> Result<Value> {
    let (i, n) = which;
    let Some(d) = day_of(c, a, i, env, Zeros::Refused)? else { return Ok(Value::Null) };
    if a[n].is_null() {
        return Ok(Value::Null);
    }
    let Some(r) = span(c, a, n, u, env)?.and_then(|by| moved(&d, by, sign)) else { return overflowed(env, "datetime") };
    if !c.ty.is_string() {
        return Ok(Value::DateTime(if c.ty.kind == Kind::Date { r.date_part() } else { r }));
    }
    let has_time = !u.is_date() || match &a[i] {
        Value::Bytes(b) => temporal::parse_datetime(b).is_some_and(|p| p.has_time),
        v => cast::to_i128(v, c.arg(i), env)? > 99_999_999,
    };
    Ok(made(c, &if !has_time { r.date_text() } else { r.text(if r.micros == 0 { 0 } else { 6 }) }))
}

fn timestampadd(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    add_to_date(c, a, (2, 1), 1, unit(c), env)
}

fn timestampdiff(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (Some(x), Some(y)) = (day_of(c, a, 1, env, Zeros::Refused)?, day_of(c, a, 2, env, Zeros::Refused)?) else { return Ok(Value::Null) };
    let micros = y.linear() - x.linear();
    let months = || {
        let (early, late, sign) = if y >= x { (&x, &y, 1) } else { (&y, &x, -1) };
        let mut m = (late.year as i64 * 12 + late.month as i64) - (early.year as i64 * 12 + early.month as i64);
        if (late.day, late.time_part()) < (early.day, early.time_part()) {
            m -= 1;
        }
        m * sign
    };
    Ok(Value::Int(match unit(c) {
        Unit::Microsecond => micros,
        Unit::Second => micros / MICROS,
        Unit::Minute => micros / (60 * MICROS),
        Unit::Hour => micros / (3600 * MICROS),
        Unit::Day => micros / DAY,
        Unit::Week => micros / (7 * DAY),
        Unit::Month => months(),
        Unit::Quarter => months() / 3,
        _ => months() / 12,
    }))
}

fn extract(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    use Unit::*;
    let u = unit(c);
    if u.is_date() {
        let zeros = if u == Week { Zeros::Refused } else { Zeros::Allowed };
        let mode = env.default_week_format;
        return Ok(day_of(c, a, 1, env, zeros)?.map_or(Value::Null, |d| Value::Int(match u {
            Year => d.year as i64,
            YearMonth => d.year as i64 * 100 + d.month as i64,
            Quarter => (d.month as i64 + 2) / 3,
            Month => d.month as i64,
            Week => d.week(mode).0 as i64,
            _ => d.day as i64,
        })));
    }
    let days = matches!(u, DayMicrosecond | DaySecond | DayMinute | DayHour);
    let (neg, day, t) = if days && dated(&a[1], c.arg(1)) {
        let Some(d) = day_of(c, a, 1, env, Zeros::Allowed)? else { return Ok(Value::Null) };
        (false, d.day as i64, Time(d.time_part()))
    } else {
        let Some(t) = cast::to_time(&a[1], c.arg(1), env)? else { return Ok(Value::Null) };
        (t.0 < 0, 0, t)
    };
    let (_, h, m, s, us) = t.parts();
    let (h, m, s, us) = (day * 100 + h as i64, m as i64, s as i64, us as i64);
    let v = match u {
        Microsecond => us,
        Second => s,
        Minute => m,
        Hour | DayHour => h,
        SecondMicrosecond => s * 1_000_000 + us,
        MinuteMicrosecond => (m * 100 + s) * 1_000_000 + us,
        MinuteSecond => m * 100 + s,
        HourMicrosecond | DayMicrosecond => (h * 10_000 + m * 100 + s) * 1_000_000 + us,
        HourSecond | DaySecond => h * 10_000 + m * 100 + s,
        _ => h * 100 + m,
    };
    Ok(Value::Int(if neg { -v } else { v }))
}

fn timestamp_type(c: &mut Call, _: &Env) -> Result<()> {
    let f = date_fsp(c, 0).max(if c.args.len() == 2 { fsp(c, 1) } else { 0 });
    c.ty = Type::temporal(Kind::DateTime, f);
    Ok(())
}

fn timestamp(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let Some(d) = cast::to_datetime(&a[0], c.arg(0), env)? else { return Ok(Value::Null) };
    if a.len() == 1 {
        return Ok(Value::DateTime(d));
    }
    if !c.arg(1).is_temporal() && dated(&a[1], c.arg(1)) {
        return Ok(Value::Null);
    }
    let Some(t) = cast::to_time(&a[1], c.arg(1), env)? else { return Ok(Value::Null) };
    DateTime::from_linear(d.linear() + t.0).map_or_else(|| overflowed(env, "add_time"), |d| Ok(Value::DateTime(d)))
}

fn addtime_type(c: &mut Call, env: &Env) -> Result<()> {
    let f = fsp(c, 0).max(fsp(c, 1));
    c.ty = match c.arg(0).kind {
        Kind::Time => Type::temporal(Kind::Time, f),
        Kind::Date | Kind::DateTime | Kind::Timestamp => Type::temporal(Kind::DateTime, f),
        _ => Type::string(Kind::Char, 29, env.collation),
    };
    Ok(())
}

fn addtime(c: &Call, a: &[Value], env: &mut Env, sign: i64) -> Result<Value> {
    // The second one must be a time; of a DATETIME it is the time.
    if !c.arg(1).is_temporal() && dated(&a[1], c.arg(1)) {
        return Ok(Value::Null);
    }
    let Some(by) = cast::to_time(&a[1], c.arg(1), env)? else { return Ok(Value::Null) };
    if c.arg(0).has_date() || dated(&a[0], c.arg(0)) {
        let Some(d) = day_of(c, a, 0, env, Zeros::Refused)? else { return Ok(Value::Null) };
        let Some(r) = DateTime::from_linear(d.linear() + by.0 * sign) else {
            // (Before the first day it is just nothing.)
            return if by.0 * sign < 0 { Ok(Value::Null) } else { overflowed(env, "add_time") };
        };
        return Ok(if c.ty.is_string() { made(c, &r.text(if r.micros == 0 { 0 } else { 6 })) } else { Value::DateTime(r) });
    }
    let Some(t) = cast::to_time(&a[0], c.arg(0), env)? else { return Ok(Value::Null) };
    let r = clamp_time(t.0 + by.0 * sign, env)?;
    Ok(match r {
        Value::Time(t) if c.ty.is_string() => made(c, &t.text(if t.0 % MICROS == 0 { 0 } else { 6 })),
        r => r,
    })
}

fn format_type(c: &mut Call, env: &Env) -> Result<()> {
    let n = match &c.args[1].value {
        Some(Value::Bytes(b)) => {
            let format = cast::text_collation(c.arg(1), env).charset().decode_lossy(b).into_owned();
            let mut chars = format.chars();
            let mut n = 0;
            while let Some(ch) = chars.next() {
                n += if ch != '%' { 1 } else {
                    match chars.next() {
                        Some('M' | 'W') => 64,
                        Some('a' | 'b') => 32,
                        Some('D' | 'Y' | 'x' | 'X') => 4,
                        Some('c' | 'd' | 'e' | 'h' | 'i' | 'I' | 'l' | 'm' | 'p' | 's' | 'S' | 'u' | 'U' | 'v' | 'V' | 'y') => 2,
                        Some('H' | 'k') => 7,
                        Some('j') => 3,
                        Some('f') => 6,
                        Some('r') => 11,
                        Some('T') => 8,
                        _ => 1,
                    }
                };
            }
            n
        }
        _ => cast::text_width(c.arg(1)).saturating_mul(10),
    };
    c.collation = env.collation;
    ascii(c, n, env)
}

fn suffix(day: u8) -> &'static str {
    match (day / 10, day % 10) {
        (1, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    }
}

/// `DATE_FORMAT`, and with `time_only` `TIME_FORMAT`, whose hours may pass 23. `None` where a
/// part the format wants isn't there: a month's name of month 0.
fn formatted(d: &DateTime, time: i64, format: &str, env: &mut Env, time_only: bool) -> Result<Option<String>> {
    // `%W` is nine letters, `%r` eleven.
    let parts = format.bytes().filter(|&b| b == b'%').count();
    env.work.build(format.len() + parts * 10)?;
    Ok(written(d, time, format, time_only))
}

fn written(d: &DateTime, time: i64, format: &str, time_only: bool) -> Option<String> {
    let (neg, h, m, s, us) = Time(time).parts();
    let mut out = String::new();
    if time_only && neg {
        out.push('-');
    }
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(f) = chars.next() else {
            out.push('%');
            break;
        };
        let h12 = (h + 11) % 12 + 1;
        let half = if h % 24 < 12 { "AM" } else { "PM" };
        match f {
            'H' => out.push_str(&format!("{h:02}")),
            'k' => out.push_str(&h.to_string()),
            'h' | 'I' => out.push_str(&format!("{h12:02}")),
            'l' => out.push_str(&h12.to_string()),
            'i' => out.push_str(&format!("{m:02}")),
            's' | 'S' => out.push_str(&format!("{s:02}")),
            'f' => out.push_str(&format!("{us:06}")),
            'p' => out.push_str(half),
            'r' => out.push_str(&format!("{h12:02}:{m:02}:{s:02} {half}")),
            'T' => out.push_str(&format!("{h:02}:{m:02}:{s:02}")),
            // TIME_FORMAT has no date: its parts are zero, and the names are nothing.
            'Y' if time_only => out.push_str("0000"),
            'y' | 'm' | 'd' if time_only => out.push_str("00"),
            'c' | 'e' if time_only => out.push('0'),
            'M' | 'b' | 'W' | 'a' | 'D' | 'j' | 'U' | 'u' | 'V' | 'v' | 'X' | 'x' | 'w' if time_only => return None,
            'Y' => out.push_str(&format!("{:04}", d.year)),
            'y' => out.push_str(&format!("{:02}", d.year % 100)),
            'M' => out.push_str(MONTHS.get((d.month as usize).checked_sub(1)?)?),
            'b' => out.push_str(&MONTHS.get((d.month as usize).checked_sub(1)?)?[..3]),
            'm' => out.push_str(&format!("{:02}", d.month)),
            'c' => out.push_str(&d.month.to_string()),
            'd' => out.push_str(&format!("{:02}", d.day)),
            'e' => out.push_str(&d.day.to_string()),
            'D' => out.push_str(&format!("{}{}", d.day, suffix(d.day))),
            'W' | 'a' | 'w' | 'j' | 'U' | 'u' | 'V' | 'v' | 'X' | 'x' if d.is_zero_date() || (d.month == 0 && d.year == 0) => return None,
            'W' => out.push_str(DAYS[d.weekday() as usize]),
            'a' => out.push_str(&DAYS[d.weekday() as usize][..3]),
            'w' => out.push_str(&((d.weekday() + 1) % 7).to_string()),
            'j' => out.push_str(&format!("{:03}", d.day_of_year() as i32)),
            'U' => out.push_str(&format!("{:02}", d.week(0).0)),
            'u' => out.push_str(&format!("{:02}", d.week(1).0)),
            'V' => out.push_str(&format!("{:02}", d.week(2).0)),
            'v' => out.push_str(&format!("{:02}", d.week(3).0)),
            'X' => out.push_str(&format!("{:04}", d.week(2).1)),
            'x' => out.push_str(&format!("{:04}", d.week(3).1)),
            other => out.push(other),
        }
    }
    Some(out)
}

fn date_format(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let Some(d) = day_of(c, a, 0, env, Zeros::Allowed)? else { return Ok(Value::Null) };
    let f = word(c, a, 1, env)?;
    if f.is_empty() {
        return Ok(Value::Null);
    }
    formatted(&d, d.time_part(), &f, env, false)?.map_or(Ok(Value::Null), |s| given(c, s, env))
}

fn time_format(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let Some(t) = cast::to_time(&a[0], c.arg(0), env)? else { return Ok(Value::Null) };
    let f = word(c, a, 1, env)?;
    if f.is_empty() {
        return Ok(Value::Null);
    }
    formatted(&DateTime::ZERO, t.0, &f, env, true)?.map_or(Ok(Value::Null), |s| given(c, s, env))
}

const DATE_PARTS: &str = "YyMbmcdeDWawjUuVvXx";
const TIME_PARTS: &str = "HkhIlisSfprT";

/// A constant format says whether the result is a DATE, a TIME or both.
fn str_to_date_type(c: &mut Call, _: &Env) -> Result<()> {
    let f = match &c.args[1].value {
        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
        _ => {
            c.ty = Type::temporal(Kind::DateTime, 6);
            return Ok(());
        }
    };
    let specs: Vec<char> = f.split('%').skip(1).filter_map(|s| s.chars().next()).collect();
    let has = |set: &str| specs.iter().any(|s| set.contains(*s));
    let fsp = if specs.contains(&'f') { 6 } else { 0 };
    c.ty = match (has(DATE_PARTS), has(TIME_PARTS)) {
        (true, false) => Type::new(Kind::Date),
        (false, true) => Type::temporal(Kind::Time, fsp),
        (true, true) => Type::temporal(Kind::DateTime, fsp),
        _ => Type::new(Kind::Date),
    };
    Ok(())
}

/// What STR_TO_DATE collects.
#[derive(Default)]
struct Read {
    d: DateTime,
    hour: u32,
    pm: Option<bool>,
    twelve: bool,
    day_of_year: Option<u32>,
    weekday: Option<u32>,
    week: Option<(u32, char)>,
    week_year: Option<u32>,
}

fn str_to_date(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (s, f) = (word(c, a, 0, env)?, word(c, a, 1, env)?);
    let read = read_format(&s, &f).filter(|(d, t, _)| {
        let mode = &env.mode;
        let whole = c.ty.kind == Kind::Time || if d.is_zero_date() { !mode.no_zero_date } else { !(d.has_zero_part() && mode.no_zero_in_date) };
        whole && d.is_real() && (*t < DAY || c.ty.kind == Kind::Time)
    });
    let Some((d, t, rest)) = read else {
        let what = match c.ty.kind {
            Kind::Time => "time",
            _ => "datetime",
        };
        env.strict(1411, format!("Incorrect {what} value: '{s}' for function str_to_date"))?;
        return Ok(Value::Null);
    };
    if rest {
        let what = match c.ty.kind {
            Kind::Date => "date",
            Kind::Time => "time",
            _ => "datetime",
        };
        env.strict(1292, format!("Truncated incorrect {what} value: '{s}'"))?;
    }
    Ok(match c.ty.kind {
        Kind::Date => Value::DateTime(d),
        Kind::Time => Value::Time(Time(t)),
        _ => Value::DateTime(d.with_time(t)),
    })
}

/// The date, the time of day, and whether text was left over.
fn read_format(text: &str, format: &str) -> Option<(DateTime, i64, bool)> {
    let mut r = Read::default();
    let rest = read_parts(text, format, &mut r)?;
    let mut hour = r.hour;
    if r.twelve {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if r.pm == Some(true) { 12 } else { 0 };
    } else if r.pm.is_some() {
        return None;
    }
    let mut d = DateTime { hour: 0, minute: 0, second: 0, micros: 0, ..r.d };
    if let Some(n) = r.day_of_year {
        d = date_of_day(day_number(d.year as u32, 1, 1) + n as i64 - 1)?;
    }
    if let (Some((week, kind)), Some(weekday)) = (r.week, r.weekday) {
        // %U and %V count weeks from Sunday, %u and %v from Monday; %V and %v go with %X and %x.
        let strict = matches!(kind, 'V' | 'v');
        let sunday = matches!(kind, 'U' | 'V');
        let year = if strict { r.week_year? } else { d.year as u32 };
        let first = day_number(year, 1, 1);
        let wd = if sunday { (first + 6) % 7 } else { (first + 5) % 7 };
        let start = if sunday { if wd == 0 { first } else { first + 7 - wd } } else if wd <= 3 { first - wd } else { first + 7 - wd };
        // `weekday` is 0 for Monday.
        let into = if sunday { (weekday + 1) % 7 } else { weekday };
        d = date_of_day(start + (week as i64 - 1) * 7 + into as i64)?;
    }
    if hour > 23 || r.d.minute > 59 || r.d.second > 59 {
        return None;
    }
    let t = Time::new(false, hour, r.d.minute as u32, r.d.second as u32, r.d.micros).0;
    Some((d, t, !rest.trim_start().is_empty()))
}

fn read_parts<'a>(mut s: &'a str, format: &str, r: &mut Read) -> Option<&'a str> {
    let mut f = format.chars();
    let number = |s: &mut &'a str, max: usize| -> Option<u32> {
        let n = s.bytes().take(max).take_while(u8::is_ascii_digit).count();
        let v = s[..n].parse().ok()?;
        *s = &s[n..];
        Some(v)
    };
    let word = |s: &mut &'a str, list: &[&str], short: bool| -> Option<u32> {
        let i = list.iter().position(|w| {
            let w = if short { &w[..3] } else { w };
            s.get(..w.len()).is_some_and(|x| x.eq_ignore_ascii_case(w))
        })?;
        *s = &s[if short { 3 } else { list[i].len() }..];
        Some(i as u32)
    };
    while let Some(ch) = f.next() {
        if ch.is_whitespace() {
            s = s.trim_start();
            continue;
        }
        s = s.trim_start();
        if ch != '%' {
            s = s.strip_prefix(ch)?;
            continue;
        }
        let spec = f.next()?;
        if s.is_empty() && spec != '%' {
            // The text may end before the format does.
            return Some(s);
        }
        match spec {
            'Y' => {
                let n = s.bytes().take(4).take_while(u8::is_ascii_digit).count();
                let y = number(&mut s, 4)?;
                r.d.year = if n <= 2 { if y < 70 { y + 2000 } else { y + 1900 } } else { y } as u16;
            }
            'y' => {
                let y = number(&mut s, 2)?;
                r.d.year = if y < 70 { y + 2000 } else { y + 1900 } as u16;
            }
            'm' | 'c' => r.d.month = number(&mut s, 2).filter(|m| *m <= 12)? as u8,
            'M' => r.d.month = word(&mut s, &MONTHS, false)? as u8 + 1,
            'b' => r.d.month = word(&mut s, &MONTHS, true)? as u8 + 1,
            'd' | 'e' => r.d.day = number(&mut s, 2).filter(|d| *d <= 31)? as u8,
            'D' => {
                r.d.day = number(&mut s, 2).filter(|d| *d <= 31)? as u8;
                s = s.get(2..)?;
            }
            'H' | 'k' => r.hour = number(&mut s, 2)?,
            'h' | 'I' | 'l' => {
                r.hour = number(&mut s, 2)?;
                r.twelve = true;
            }
            'i' => r.d.minute = number(&mut s, 2)? as u8,
            's' | 'S' => r.d.second = number(&mut s, 2)? as u8,
            'f' => {
                let n = s.bytes().take(6).take_while(u8::is_ascii_digit).count();
                r.d.micros = number(&mut s, 6)? * 10u32.pow(6 - n as u32);
            }
            'p' => {
                let two = s.get(..2)?.to_ascii_uppercase();
                r.pm = Some(match two.as_str() {
                    "AM" => false,
                    "PM" => true,
                    _ => return None,
                });
                s = &s[2..];
            }
            'W' => r.weekday = Some(word(&mut s, &DAYS, false)?),
            'a' => r.weekday = Some(word(&mut s, &DAYS, true)?),
            'w' => r.weekday = Some((number(&mut s, 1).filter(|w| *w <= 6)? + 6) % 7),
            'j' => r.day_of_year = Some(number(&mut s, 3).filter(|n| (1..=366).contains(n))?),
            'U' | 'u' | 'V' | 'v' => r.week = Some((number(&mut s, 2).filter(|w| *w <= 53)?, spec)),
            'X' | 'x' => r.week_year = Some(number(&mut s, 4)?),
            'r' => s = read_parts(s, "%I:%i:%S %p", r)?,
            'T' => s = read_parts(s, "%H:%i:%S", r)?,
            '%' => s = s.strip_prefix('%')?,
            '.' => s = s.trim_start_matches(|c: char| c.is_ascii_punctuation()),
            '@' => s = s.trim_start_matches(|c: char| c.is_ascii_alphabetic()),
            '#' => s = s.trim_start_matches(|c: char| c.is_ascii_digit()),
            _ => return None,
        }
    }
    Some(s)
}

fn get_format(c: &Call, a: &[Value], env: &mut Env) -> Result<Value> {
    let (kind, place) = (word(c, a, 0, env)?.to_ascii_uppercase(), word(c, a, 1, env)?.to_ascii_uppercase());
    let kind = if kind == "TIMESTAMP" { "DATETIME" } else { &kind };
    let f = match (kind, place.as_str()) {
        ("DATE", "USA") => "%m.%d.%Y",
        ("DATE", "JIS" | "ISO") => "%Y-%m-%d",
        ("DATE", "EUR") => "%d.%m.%Y",
        ("DATE", "INTERNAL") => "%Y%m%d",
        ("DATETIME", "USA" | "EUR") => "%Y-%m-%d %H.%i.%s",
        ("DATETIME", "JIS" | "ISO") => "%Y-%m-%d %H:%i:%s",
        ("DATETIME", "INTERNAL") => "%Y%m%d%H%i%s",
        ("TIME", "USA") => "%h:%i:%s %p",
        ("TIME", "JIS" | "ISO") => "%H:%i:%s",
        ("TIME", "EUR") => "%H.%i.%s",
        ("TIME", "INTERNAL") => "%H%i%s",
        _ => return Ok(Value::Null),
    };
    Ok(made(c, f))
}

