//! Aggregates: what a group collects, and window functions over a frame.
//!
//! [`Aggregate::new`] binds one to its arguments' types; [`Aggregate::state`] starts a group. The
//! engine removes duplicates for DISTINCT and sorts for ORDER BY before it feeds a state.

use crate::cast;
use crate::collation::Collation;
use crate::compare::{Coercibility, order};
use crate::decimal::{Decimal, MAX_PRECISION, MAX_SCALE};
use crate::env::Env;
use crate::error::{Error, Result};
use crate::func::Arg;
use crate::json::{Doc, Json};
use crate::types::{Kind, Type};
use crate::value::Value;
use crate::work::owned;
use std::cmp::Ordering;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kinds {
    /// `COUNT(*)` has no argument; `COUNT(a, b)` counts rows without a NULL.
    Count,
    Sum,
    Avg,
    Min,
    Max,
    BitAnd,
    BitOr,
    BitXor,
    /// Population and sample: STD, STDDEV, STDDEV_POP; STDDEV_SAMP; VAR_POP, VARIANCE; VAR_SAMP.
    StdPop,
    StdSamp,
    VarPop,
    VarSamp,
    GroupConcat,
    JsonArray,
    JsonObject,
    AnyValue,
}

/// An aggregate bound to its arguments.
#[derive(Clone, Debug)]
pub struct Aggregate {
    pub kind: Kinds,
    pub ty: Type,
    pub nullable: bool,
    pub coercibility: Coercibility,
    args: Vec<Type>,
    separator: Vec<u8>,
}

/// Whether a name is an aggregate's.
pub fn by_name(name: &str) -> Option<Kinds> {
    Some(match name.to_ascii_lowercase().as_str() {
        "count" => Kinds::Count,
        "sum" => Kinds::Sum,
        "avg" => Kinds::Avg,
        "min" => Kinds::Min,
        "max" => Kinds::Max,
        "bit_and" => Kinds::BitAnd,
        "bit_or" => Kinds::BitOr,
        "bit_xor" => Kinds::BitXor,
        "std" | "stddev" | "stddev_pop" => Kinds::StdPop,
        "stddev_samp" => Kinds::StdSamp,
        "var_pop" | "variance" => Kinds::VarPop,
        "var_samp" => Kinds::VarSamp,
        "group_concat" => Kinds::GroupConcat,
        "json_arrayagg" => Kinds::JsonArray,
        "json_objectagg" => Kinds::JsonObject,
        "any_value" => Kinds::AnyValue,
        _ => return None,
    })
}

fn exact(t: &Type) -> bool {
    t.is_integer() || t.kind == Kind::Decimal
}

impl Aggregate {
    /// `separator` is GROUP_CONCAT's, in UTF-8.
    pub fn new(kind: Kinds, args: &[Arg], separator: Option<&str>, env: &Env) -> Result<Aggregate> {
        let types: Vec<Type> = args.iter().map(|a| a.ty.clone()).collect();
        // Dates and times are summed as the numbers they are.
        let sums = matches!(kind, Kinds::Sum | Kinds::Avg);
        let one = types.first().map_or_else(|| Type::new(Kind::Null), |t| if sums && t.is_temporal() { crate::func::numeric(t) } else { t.clone() });
        let whole = if one.kind == Kind::Decimal { one.length - one.scale as u32 } else { one.length.saturating_sub((!one.unsigned) as u32).max(1) };
        let mut nullable = true;
        let mut coercibility = Coercibility::Numeric;
        let mut sep = Vec::new();
        let ty = match kind {
            Kinds::Count => {
                nullable = false;
                Type { length: 21, ..Type::new(Kind::BigInt) }
            }
            Kinds::Sum if exact(&one) => Type::decimal((whole + 22 + one.scale as u32).min(MAX_PRECISION), one.scale),
            Kinds::Avg if exact(&one) => {
                let scale = (one.scale + env.div_precision_increment).min(MAX_SCALE);
                Type::decimal((whole + scale as u32).min(MAX_PRECISION), scale)
            }
            Kinds::Sum | Kinds::Avg | Kinds::StdPop | Kinds::StdSamp | Kinds::VarPop | Kinds::VarSamp => Type { length: 23, ..Type::double() },
            Kinds::Min | Kinds::Max | Kinds::AnyValue => {
                coercibility = args.first().map_or(Coercibility::Ignorable, |a| a.coercibility);
                if kind == Kinds::AnyValue { one.counted().calculated() } else { one.computed().calculated() }
            }
            Kinds::BitAnd | Kinds::BitOr | Kinds::BitXor if one.is_binary() && !one.literal_bits => {
                nullable = false;
                one
            }
            Kinds::BitAnd | Kinds::BitOr | Kinds::BitXor => {
                nullable = false;
                Type { length: 21, ..Type::int(Kind::BigInt, true) }
            }
            Kinds::GroupConcat => {
                let parts = args.iter().filter(|a| a.ty.is_string() || matches!(a.ty.kind, Kind::Enum | Kind::Set | Kind::Json)).map(|a| (cast::text_collation(&a.ty, env), a.coercibility));
                let (c, s) = crate::func::mix_all(parts, "group_concat")?.unwrap_or((env.collation, Coercibility::Literal));
                coercibility = s;
                sep = c.charset().encode(separator.unwrap_or(","));
                {
                    // As many characters as it may have bytes in the widest ones, each as wide again.
                    let wide = c.charset().max_len() as usize;
                    Type::string(Kind::LongText, env.group_concat_max_len.saturating_mul(wide * wide).min(u32::MAX as usize - 3) as u32, c)
                }
            }
            Kinds::JsonArray | Kinds::JsonObject => Type { collation: Collation::UTF8MB4_BIN, ..Type::new(Kind::Json) },
        };
        // (There a calculated DOUBLE has as much room as a column's, and a FLOAT its own digits.)
        let as_column = |t: Type| match t.kind {
            Kind::Double => Type { length: 22, loose: false, calculated: false, ..t },
            Kind::Float => Type { calculated: false, ..t },
            _ => t,
        };
        let args = types.into_iter().map(|t| if kind == Kinds::GroupConcat { as_column(t) } else { t }).collect();
        Ok(Aggregate { kind, ty, nullable, coercibility, args, separator: sep })
    }

    /// Whether a row can be taken off again ([`State::take_off`]): counts and exact sums. A DOUBLE's would keep another last digit. So would a
    /// DECIMAL's whose values each have digits of their own: its sum has as many as the longest, which may be gone.
    pub fn gives_back(&self) -> bool {
        match self.kind {
            Kinds::Count => true,
            Kinds::Sum | Kinds::Avg => self.ty.kind == Kind::Decimal && ![&self.ty, &self.args[0]].iter().any(|t| t.is_widest() || t.scale == crate::types::NOT_FIXED),
            _ => false,
        }
    }

    pub fn state(&self) -> State {
        match self.kind {
            Kinds::Count => State::Count(0),
            Kinds::Sum | Kinds::Avg if self.ty.kind == Kind::Decimal => State::Exact { sum: Decimal::ZERO, n: 0 },
            Kinds::Sum | Kinds::Avg => State::Real { sum: 0.0, n: 0 },
            Kinds::StdPop | Kinds::StdSamp | Kinds::VarPop | Kinds::VarSamp => State::Spread { n: 0, mean: 0.0, squares: 0.0 },
            Kinds::BitAnd | Kinds::BitOr | Kinds::BitXor if self.ty.is_string() => State::Bytes(None),
            Kinds::BitAnd => State::Bits(u64::MAX),
            Kinds::BitOr | Kinds::BitXor => State::Bits(0),
            Kinds::GroupConcat => State::Text { text: Vec::new(), any: false, cut: false },
            Kinds::JsonArray => State::Array(Vec::new()),
            Kinds::JsonObject => State::Object(Vec::new()),
            _ => State::One(Value::Null),
        }
    }

    /// What a row adds to a text, about: a document is written anew, and another character set may take more.
    pub fn adds(&self, args: &[Value]) -> usize {
        let long = |v: &Value| match v {
            Value::Bytes(b) => b.len(),
            Value::Json(j) => j.heap_size(),
            Value::Decimal(_) => 68,
            _ => 26,
        };
        self.separator.len() + args.iter().map(long).sum::<usize>()
    }
}

/// What a group has collected so far.
#[derive(Clone, Debug)]
pub enum State {
    Count(u64),
    Exact { sum: Decimal, n: u64 },
    Real { sum: f64, n: u64 },
    /// Welford's running mean and sum of squared distances from it.
    Spread { n: u64, mean: f64, squares: f64 },
    Bits(u64),
    Bytes(Option<Vec<u8>>),
    /// `any`: there was a row, so it isn't NULL.
    Text { text: Vec<u8>, any: bool, cut: bool },
    One(Value),
    Array(Vec<Json>),
    Object(Vec<(Box<str>, Json)>),
}

fn sum_overflow() -> Error {
    Error::new(1690, "DECIMAL value is out of range in 'sum'")
}

impl State {
    pub fn add(&mut self, f: &Aggregate, args: &[Value], env: &mut Env) -> Result<()> {
        // JSON's keep NULL; every other skips a row with one.
        let json = matches!(f.kind, Kinds::JsonArray | Kinds::JsonObject);
        if !json && f.kind != Kinds::AnyValue && args.iter().any(Value::is_null) {
            return Ok(());
        }
        match self {
            State::Count(n) => *n += 1,
            State::Exact { sum, n } => {
                *sum = sum.add(&cast::to_decimal(&args[0], &f.args[0], env)?).map_err(|_| sum_overflow())?;
                *n += 1;
            }
            State::Real { sum, n } => {
                *sum += cast::to_f64(&args[0], &f.args[0], env)?;
                *n += 1;
            }
            State::Spread { n, mean, squares } => {
                let x = cast::to_f64(&args[0], &f.args[0], env)?;
                *n += 1;
                let from = x - *mean;
                *mean += from / *n as f64;
                *squares += from * (x - *mean);
            }
            State::Bits(b) => {
                let x = cast::to_i128(&args[0], &f.args[0], env)? as u64;
                match f.kind {
                    Kinds::BitAnd => *b &= x,
                    Kinds::BitOr => *b |= x,
                    _ => *b ^= x,
                }
            }
            State::Bytes(b) => {
                let x = cast::text_of(&args[0], &f.args[0], env)?;
                match b {
                    None => *b = Some(x.to_vec()),
                    Some(b) if b.len() != x.len() => return Err(Error::new(3513, "Binary operands of bitwise operators must be of equal length")),
                    Some(b) => b.iter_mut().zip(x.iter()).for_each(|(b, x)| match f.kind {
                        Kinds::BitAnd => *b &= x,
                        Kinds::BitOr => *b |= x,
                        _ => *b ^= x,
                    }),
                }
            }
            State::Text { cut: true, .. } => {}
            State::Text { text: t, any, cut } => {
                if std::mem::replace(any, true) {
                    t.extend_from_slice(&f.separator);
                }
                for (v, ty) in args.iter().zip(&f.args) {
                    t.extend_from_slice(&cast::to_collation(v, ty, f.ty.collation, env)?);
                }
                if t.len() > env.group_concat_max_len {
                    let keep = f.ty.charset().valid_len(&t[..env.group_concat_max_len]);
                    t.truncate(keep);
                    *cut = true;
                    let row = env.row;
                    env.warn(1260, format!("Row {row} was cut by GROUP_CONCAT()"));
                }
            }
            State::One(best) => {
                let better = match f.kind {
                    _ if best.is_null() => true,
                    Kinds::Min => order(&args[0], best, &f.ty) == Ordering::Less,
                    Kinds::Max => order(&args[0], best, &f.ty) == Ordering::Greater,
                    _ => false,
                };
                if better {
                    *best = args[0].clone();
                }
            }
            State::Array(a) => a.push(collected(&args[0], &f.args[0], env)?),
            State::Object(m) => {
                if args[0].is_null() {
                    return Err(Error::new(3158, "JSON documents may not contain NULL member names."));
                }
                if f.args[0].is_binary() {
                    return Err(Error::new(3144, "Cannot create a JSON value from a string with CHARACTER SET 'binary'."));
                }
                let key = cast::to_collation(&args[0], &f.args[0], Collation::UTF8MB4_BIN, env)?;
                m.push((String::from_utf8_lossy(&key).into(), collected(&args[1], &f.args[1], env)?));
            }
        }
        Ok(())
    }

    /// A row that was added is one of the group no more: then this is what it would be without it. Of what
    /// [`Aggregate::gives_back`]. `false`: the sum has too many digits meanwhile, and has to be made anew.
    pub fn take_off(&mut self, f: &Aggregate, args: &[Value], env: &mut Env) -> Result<bool> {
        if args.iter().any(Value::is_null) {
            return Ok(true);
        }
        match self {
            State::Count(n) => *n -= 1,
            State::Exact { n: 1, .. } => *self = f.state(),
            State::Exact { sum, n } => {
                let Ok(less) = sum.sub(&cast::to_decimal(&args[0], &f.args[0], env)?) else { return Ok(false) };
                *sum = less;
                *n -= 1;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Counts rows of `COUNT(*)` at once.
    pub fn add_rows(&mut self, rows: u64) {
        if let State::Count(n) = self {
            *n += rows;
        }
    }

    /// Joins a part of the same group that came after this one (spilled or parallel).
    pub fn merge(&mut self, f: &Aggregate, o: State, env: &mut Env) -> Result<()> {
        match (&mut *self, o) {
            (State::Count(a), State::Count(b)) => *a += b,
            (State::Exact { sum, n }, State::Exact { sum: s, n: m }) => {
                *sum = sum.add(&s).map_err(|_| sum_overflow())?;
                *n += m;
            }
            (State::Real { sum, n }, State::Real { sum: s, n: m }) => {
                *sum += s;
                *n += m;
            }
            (State::Spread { n, mean, squares }, State::Spread { n: m, mean: other, squares: s }) if m > 0 => {
                let total = (*n + m) as f64;
                let apart = other - *mean;
                *squares += s + apart * apart * *n as f64 * m as f64 / total;
                *mean += apart * m as f64 / total;
                *n += m;
            }
            (State::Bits(a), State::Bits(b)) => match f.kind {
                Kinds::BitAnd => *a &= b,
                Kinds::BitOr => *a |= b,
                _ => *a ^= b,
            },
            (State::Array(a), State::Array(b)) => a.extend(b),
            (State::Object(a), State::Object(b)) => a.extend(b),
            (State::Text { text: t, any, cut }, State::Text { text: b, any: true, cut: c }) if !*cut => {
                if std::mem::replace(any, true) {
                    t.extend_from_slice(&f.separator);
                }
                t.extend_from_slice(&b);
                *cut = c;
                if t.len() > env.group_concat_max_len {
                    let keep = f.ty.charset().valid_len(&t[..env.group_concat_max_len]);
                    t.truncate(keep);
                    *cut = true;
                }
            }
            (State::One(_), State::One(v)) => {
                if !v.is_null() {
                    self.add(f, &[v], env)?;
                }
            }
            (State::Bytes(_), State::Bytes(Some(b))) => self.add(f, &[Value::bytes(b)], env)?,
            _ => {}
        }
        Ok(())
    }

    /// Of the widest DECIMAL it has the digits of its values, for a quotient made of it: who shows it pads it ([`Type::is_widest`]).
    pub fn finish(&self, f: &Aggregate, env: &mut Env) -> Result<Value> {
        let padded = |d: Decimal| if f.ty.is_widest() { d } else { d.padded(f.ty.scale) };
        Ok(match self {
            State::One(Value::Decimal(d)) => Value::Decimal(padded(*d)),
            State::Count(n) => Value::Int(*n as i64),
            State::Exact { n: 0, .. } | State::Real { n: 0, .. } | State::Spread { n: 0, .. } => Value::Null,
            State::Exact { sum, .. } if f.kind == Kinds::Sum => Value::Decimal(padded(*sum)),
            State::Exact { sum, n } => match sum.div(&(*n).into(), crate::func::op::digits_of_quotient(sum, &(*n).into(), env)) {
                Some(Ok(d)) => Value::Decimal(padded(d)),
                _ => return Err(sum_overflow()),
            },
            State::Real { sum, n } => {
                let v = if f.kind == Kinds::Sum { *sum } else { sum / *n as f64 };
                if !v.is_finite() {
                    return Err(Error::new(1690, "DOUBLE value is out of range in 'sum'"));
                }
                Value::Real(v)
            }
            State::Spread { n, squares, .. } => {
                let sample = matches!(f.kind, Kinds::StdSamp | Kinds::VarSamp);
                if sample && *n == 1 {
                    return Ok(Value::Null);
                }
                let var = squares / if sample { *n - 1 } else { *n } as f64;
                Value::Real(if matches!(f.kind, Kinds::StdPop | Kinds::StdSamp) { var.sqrt() } else { var })
            }
            State::Bits(b) => Value::UInt(*b),
            State::Bytes(Some(b)) => Value::bytes(b.clone()),
            State::Bytes(None) => Value::bytes(vec![if f.kind == Kinds::BitAnd { 0xff } else { 0 }; f.ty.length.min(511) as usize]),
            State::Text { any: false, .. } => Value::Null,
            State::Text { text: t, .. } => {
                let held = env.work.take(t.len())?;
                Value::Bytes(env.work.keep(t.clone().into(), held)?)
            }
            State::One(v) => v.clone(),
            State::Array(a) if a.is_empty() => Value::Null,
            State::Array(a) => self.document(|| Json::Array(a.clone()), env)?,
            State::Object(m) if m.is_empty() => Value::Null,
            State::Object(m) => self.document(|| Json::object(m.clone()), env)?,
        })
    }

    /// The same of a group that is over: a text isn't there twice.
    pub fn into_value(self, f: &Aggregate, env: &mut Env) -> Result<Value> {
        match self {
            State::Text { text, any: true, .. } => {
                let held = env.work.take(text.capacity())?;
                Ok(Value::Bytes(env.work.keep(text.into(), held)?))
            }
            s => s.finish(f, env),
        }
    }

    /// A text that has no room for the next row: what its buffer is to have.
    pub fn grows(&self, f: &Aggregate, args: &[Value], env: &Env) -> Option<usize> {
        let State::Text { text, cut: false, .. } = self else { return None };
        let need = text.len() + f.adds(args);
        (need > text.capacity()).then(|| need.max((2 * text.capacity()).min(env.group_concat_max_len)))
    }

    /// Give a text's buffer room for `bytes` in all.
    pub fn room(&mut self, bytes: usize) {
        if let State::Text { text, .. } = self {
            text.reserve_exact(bytes.saturating_sub(text.len()));
        }
    }

    /// The bytes of a text's buffer.
    pub fn buffer(&self) -> usize {
        if let State::Text { text, .. } = self { text.capacity() } else { 0 }
    }

    fn document(&self, make: impl FnOnce() -> Json, env: &mut Env) -> Result<Value> {
        let size = self.heap_size();
        // (The members are copied and sorted in one piece.)
        env.work.begins();
        env.work.makes(size)?;
        if size > env.max_allowed_packet {
            return Err(Error::new(1301, format!("Result of json_binary::serialize() was larger than max_allowed_packet ({}) - truncated", env.max_allowed_packet)));
        }
        let held = env.work.take(size)?;
        Ok(Value::Json(Arc::new(Doc::new(make(), held)?)))
    }

    /// Bytes it holds, about: what a query's memory limit counts.
    pub fn heap_size(&self) -> usize {
        match self {
            State::Text { text: t, .. } | State::Bytes(Some(t)) => t.len(),
            State::One(v) => v.heap_size(),
            State::Array(a) => a.iter().map(|j| j.heap_size() + size_of::<Json>()).sum(),
            State::Object(m) => m.iter().map(|(k, j)| k.len() + j.heap_size() + size_of::<(Box<str>, Json)>()).sum(),
            _ => 0,
        }
    }
}

/// A value in a group's document, which whoever keeps the group counts ([`State::heap_size`]).
fn collected(v: &Value, t: &Type, env: &mut Env) -> Result<Json> {
    Ok(owned(cast::to_json_scalar(v, t, env)?, &env.work)?.0)
}

/// Functions that only stand over a window; the aggregates do too, fed with the frame's rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
}

impl Window {
    pub fn by_name(name: &str) -> Option<Window> {
        Some(match name.to_ascii_lowercase().as_str() {
            "row_number" => Window::RowNumber,
            "rank" => Window::Rank,
            "dense_rank" => Window::DenseRank,
            "percent_rank" => Window::PercentRank,
            "cume_dist" => Window::CumeDist,
            "ntile" => Window::Ntile,
            "lag" => Window::Lag,
            "lead" => Window::Lead,
            "first_value" => Window::FirstValue,
            "last_value" => Window::LastValue,
            "nth_value" => Window::NthValue,
            _ => return None,
        })
    }

    /// It looks at its frame; the others look at the whole partition whatever the frame.
    pub fn uses_frame(self) -> bool {
        matches!(self, Window::FirstValue | Window::LastValue | Window::NthValue)
    }

    /// The result's type and whether it may be NULL, from the first argument's (and, of LAG and
    /// LEAD, the default's).
    pub fn ty(self, args: &[Arg], env: &Env) -> (Type, bool) {
        match self {
            Window::RowNumber | Window::Rank | Window::DenseRank => (Type { length: 21, ..Type::int(Kind::BigInt, true) }, false),
            Window::Ntile => (Type { length: 21, ..Type::int(Kind::BigInt, true) }, args.first().is_some_and(|a| a.nullable)),
            Window::PercentRank | Window::CumeDist => (Type { length: 23, ..Type::double() }, false),
            Window::Lag | Window::Lead if args.len() > 2 => {
                let c = if args[0].ty.is_string() { args[0].ty.collation } else { env.collation };
                (crate::compare::unify([&args[0].ty, &args[2].ty], c).unwrap_or_else(|| args[0].ty.clone()), args[0].nullable || args[2].nullable)
            }
            _ => (args.first().map_or_else(|| Type::new(Kind::Null), |a| a.ty.clone()), true),
        }
    }

    /// The result at row `at` of a partition of `rows` rows. `peers` is the range of rows equal to
    /// this one in the window's order, `groups` how many such ranges came before it.
    pub fn number(self, at: u64, rows: u64, peers: &std::ops::Range<u64>, groups: u64, buckets: u64) -> Value {
        match self {
            Window::RowNumber => Value::UInt(at + 1),
            Window::Rank => Value::UInt(peers.start + 1),
            Window::DenseRank => Value::UInt(groups + 1),
            Window::PercentRank => Value::Real(if rows <= 1 { 0.0 } else { peers.start as f64 / (rows - 1) as f64 }),
            Window::CumeDist => Value::Real(peers.end as f64 / rows.max(1) as f64),
            Window::Ntile => {
                // The first `rows % buckets` buckets have a row more.
                let (small, extra) = (rows / buckets.max(1), rows % buckets.max(1));
                let big = extra * (small + 1);
                Value::UInt(if at < big { at / (small + 1) } else { extra + (at - big) / small.max(1) } + 1)
            }
            _ => Value::Null,
        }
    }

    /// The row a value comes from: of LAG and LEAD in the partition (`n` rows away), of the others
    /// in the frame (`n` is NTH_VALUE's). `None` where there is none.
    pub fn source(self, at: u64, rows: u64, frame: &std::ops::Range<u64>, n: u64) -> Option<u64> {
        let inside = |i: u64| (frame.contains(&i)).then_some(i);
        match self {
            Window::Lag => at.checked_sub(n),
            Window::Lead => at.checked_add(n).filter(|i| *i < rows),
            Window::FirstValue => inside(frame.start),
            Window::LastValue => frame.end.checked_sub(1).and_then(inside),
            Window::NthValue => n.checked_sub(1).and_then(|n| frame.start.checked_add(n)).and_then(inside),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_groups_are_the_whole_group() {
        let mut env = Env::default();
        let values: Vec<Value> = [3, 1, 4, 1, 5, 9, 2, 6].map(Value::Int).to_vec();
        for name in ["count", "sum", "avg", "min", "max", "bit_and", "bit_or", "bit_xor", "std", "stddev_samp", "var_pop", "var_samp", "group_concat", "json_arrayagg"] {
            let f = Aggregate::new(by_name(name).unwrap(), &[Arg::of(Type::int(Kind::Int, false))], None, &env).unwrap();
            let mut whole = f.state();
            let (mut a, mut b) = (f.state(), f.state());
            for (i, v) in values.iter().enumerate() {
                whole.add(&f, std::slice::from_ref(v), &mut env).unwrap();
                if i < 3 { &mut a } else { &mut b }.add(&f, std::slice::from_ref(v), &mut env).unwrap();
            }
            a.merge(&f, b, &mut env).unwrap();
            let (x, y) = (whole.finish(&f, &mut env).unwrap(), a.finish(&f, &mut env).unwrap());
            match (&x, &y) {
                (Value::Real(x), Value::Real(y)) => assert!((x - y).abs() < 1e-12, "{name}"),
                _ => assert_eq!(x, y, "{name}"),
            }
        }
    }

    #[test]
    fn a_row_is_taken_off_again() {
        let mut env = Env::default();
        let of = |digits: &str| Value::Decimal(cast::to_decimal(&Value::str(digits), &Type::varchar(80, Collation::DEFAULT), &mut Env::default()).unwrap());
        let most = "9".repeat(65);
        let f = |name, ty: &Type| Aggregate::new(by_name(name).unwrap(), &[Arg::of(ty.clone())], None, &Env::default()).unwrap();
        let ty = Type::decimal(65, 0);
        for name in ["sum", "avg", "count"] {
            let f = f(name, &ty);
            let mut s = f.state();
            for v in [of("5"), Value::Null, of("-7"), of("9")] {
                s.add(&f, &[v], &mut env).unwrap();
            }
            for (gone, left) in [(of("5"), vec![of("-7"), of("9")]), (Value::Null, vec![of("-7"), of("9")]), (of("-7"), vec![of("9")]), (of("9"), vec![])] {
                assert!(s.take_off(&f, &[gone], &mut env).unwrap());
                let mut new = f.state();
                left.into_iter().for_each(|v| new.add(&f, &[v], &mut env).unwrap());
                assert_eq!(s.finish(&f, &mut env).unwrap(), new.finish(&f, &mut env).unwrap(), "{name}");
            }
        }
        // What is left has more digits than there may be: only all of it is a number again.
        let f = f("sum", &ty);
        let mut s = f.state();
        for v in [format!("-{most}"), most.clone(), most.clone()] {
            s.add(&f, &[of(&v)], &mut env).unwrap();
        }
        assert!(!s.take_off(&f, &[of(&format!("-{most}"))], &mut env).unwrap());
        assert!(!["min", "bit_xor", "std"].iter().any(|name| Aggregate::new(by_name(name).unwrap(), &[Arg::of(Type::int(Kind::Int, false))], None, &env).unwrap().gives_back()));
        assert!(!Aggregate::new(by_name("sum").unwrap(), &[Arg::of(Type::double())], None, &env).unwrap().gives_back());
    }

    #[test]
    fn ranks_and_buckets() {
        // Seven rows in three buckets: 3, 2, 2.
        let n: Vec<Value> = (0..7).map(|i| Window::Ntile.number(i, 7, &(0..7), 0, 3)).collect();
        assert_eq!(n, [1, 1, 1, 2, 2, 3, 3].map(Value::UInt));
        assert_eq!(Window::Rank.number(2, 5, &(1..3), 1, 0), Value::UInt(2));
        assert_eq!(Window::CumeDist.number(2, 5, &(1..3), 1, 0), Value::Real(0.6));
        assert_eq!(Window::Lead.source(3, 5, &(0..5), 2), None);
        assert_eq!(Window::NthValue.source(3, 5, &(1..4), 2), Some(2));
    }
}
