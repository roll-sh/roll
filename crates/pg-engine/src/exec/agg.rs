//! Aggregate functions (count, sum, avg, min/max, string_agg, array_agg, json_agg, statistics,
//! ordered-set aggregates) and the grouping node (GROUP BY, grouping sets).

use super::{BoxNode, ExecCtx, Node, Row, eval_all};
use crate::error::{Error, Result, code};
use crate::sql::expr::eval;
use crate::sql::func::{FnCtx, FuncDef, Registry, Ret, call2, registry as fn_registry};
use crate::sql::plan::{AggCall, SortKey, UserAgg};
use crate::types::array::ArrayValue;
use crate::types::json::{Jsonb, write_json_string};
use crate::types::numeric::Numeric;
use super::partial::Partial;
use crate::types::text::format_value;
use crate::types::value::Interval;
use crate::types::{DataType as T, Value};
use crate::{bail, err};
use std::cmp::Ordering;
use super::fasthash::HashMap;
use std::sync::{Arc, OnceLock};

/// What an accumulator is created with.
pub struct AggInit<'a> {
    pub arg_types: &'a [T],
    pub ret: &'a T,
    /// Direct arguments of ordered-set aggregates, evaluated once per group.
    pub direct: Vec<Value>,
    /// `<` for the argument type (min/max over types with custom ordering, e.g. enums).
    pub lt: Option<Arc<FuncDef>>,
    /// A user-defined aggregate's functions.
    pub user: Option<Arc<UserAgg>>,
}

pub trait Accum {
    fn add(&mut self, args: &[Value], ctx: &ExecCtx) -> Result<()>;
    fn result(&self, ctx: &ExecCtx) -> Result<Value>;
    /// A user-defined aggregate's transition state (for another aggregate sharing it).
    fn user_state(&self) -> Option<(Option<Value>, bool)> {
        None
    }
    fn set_user_state(&mut self, _state: (Option<Value>, bool)) {}
    /// The aggregation is split: this state is a partial aggregation's, which a Finalize
    /// Aggregate combines into its own before making the result (a user-defined
    /// aggregate's combine function).
    fn split(&mut self) {}
    /// An empty partial state (`exec::partial`) when this aggregate is exact however its
    /// rows are split (None: it isn't split).
    fn partial(&self) -> Option<Partial> {
        None
    }
    /// Rows aggregated apart (a `partial` state) added, after the rows before them.
    fn merge(&mut self, _p: Partial) -> Result<()> {
        Ok(())
    }
    /// An ordered-set aggregate is about to be fed its sorted values, `n` of them not NULL
    /// (it keeps only the ones its result reads).
    fn sorted_count(&mut self, _n: u64) {}
    /// sum / avg of numeric's exact sum, which takes an argument computed as an exact number
    /// (`kernel::expr_num`) without its value being made (`feed`).
    fn sum_num(&mut self) -> Option<&mut super::partial::SumNum> {
        None
    }
    /// A transition state that is a value of the input itself (min, max): the value, and how
    /// many values were kept before it (a HashAggregate's memory counts each copy,
    /// `HashAggMem::swap`).
    fn held(&self) -> Option<(u32, &Value)> {
        None
    }
    /// A transition state that grows with the values, as a HashAggregate's memory follows
    /// it (`feed_held`). None: no state yet (no row came), or not such a state.
    fn grown(&self) -> Option<Grown<'_>> {
        None
    }
}

/// A growing transition state (`Accum::grown`).
pub enum Grown<'a> {
    /// A StringInfo (string_agg's, json_agg's): the bytes its buffer has room for now, as
    /// enlargeStringInfo doubles it from initStringInfo's 1024; and the bytes of the struct
    /// the state has around it (json_agg's JsonAggState; 0: the StringInfo is the state).
    Room(i64, i64),
    /// An ArrayBuildState (array_agg of a scalar): the elements so far, and the one just
    /// added when it isn't NULL (a by-reference one is copied into the context).
    Elems(u32, Option<&'a Value>),
}

/// The room a StringInfo of `len` bytes has: for them and a NUL, doubled from 1024.
fn string_info_room(len: usize) -> i64 {
    (len as u64 + 1).next_power_of_two().max(1024) as i64
}

pub type MakeAccum = fn(&AggInit) -> Result<Box<dyn Accum>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggKind {
    Normal,
    /// percentile_cont(0.5) WITHIN GROUP (ORDER BY x): the ordered values are the arguments.
    OrderedSet,
    /// rank(3) WITHIN GROUP (ORDER BY x): where a hypothetical row (the direct arguments) would
    /// sort among the ordered values.
    Hypothetical,
}

impl AggKind {
    /// Called with WITHIN GROUP.
    pub fn is_ordered(self) -> bool {
        self != AggKind::Normal
    }
}

pub struct AggDef {
    /// Signature, for overload resolution.
    pub sig: Arc<FuncDef>,
    pub make: MakeAccum,
    pub kind: AggKind,
    /// NULL inputs are skipped (strict transition function).
    pub skip_nulls: bool,
}

impl std::fmt::Debug for AggDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "agg {:?}", self.sig)
    }
}

pub struct AggRegistry {
    pub by_name: HashMap<&'static str, Vec<Arc<AggDef>>>,
}

impl AggRegistry {
    pub fn sigs(&self, name: &str) -> Vec<Arc<FuncDef>> {
        self.by_name
            .get(name)
            .map(|v| v.iter().map(|d| d.sig.clone()).collect())
            .unwrap_or_default()
    }

    pub fn by_sig(&self, sig: &FuncDef) -> Option<Arc<AggDef>> {
        self.by_name
            .get(sig.name)?
            .iter()
            .find(|d| d.sig.oid == sig.oid)
            .cloned()
    }
}

fn dummy(_: &[Value], _: &FnCtx) -> Result<Value> {
    Err(crate::error::internal(
        "aggregate called as a plain function",
    ))
}

struct Builder {
    reg: Registry,
    out: HashMap<&'static str, Vec<Arc<AggDef>>>,
}

impl Builder {
    fn add(
        &mut self,
        name: &'static str,
        args: Vec<T>,
        ret: Ret,
        make: MakeAccum,
        skip_nulls: bool,
        kind: AggKind,
    ) {
        let d = self.reg.func_ret(name, args, ret, dummy);
        d.strict = skip_nulls;
        let sig = Arc::new(FuncDef {
            oid: d.oid,
            name: d.name,
            args: d.args.clone(),
            variadic: d.variadic,
            spread: false,
            ret: d.ret.clone(),
            strict: d.strict,
            closed: false,
            volatility: 'i',
            imp: dummy,
            min_args: d.min_args,
            srf: None,
            out_cols: Vec::new(),
            arg_names: Vec::new(),
            defaults: vec![],
            coll: None,
        });
        self.out.entry(name).or_default().push(Arc::new(AggDef {
            sig,
            make,
            kind,
            skip_nulls,
        }));
    }
    fn norm(&mut self, name: &'static str, args: Vec<T>, ret: T, make: MakeAccum) {
        self.add(name, args, Ret::Fixed(ret), make, true, AggKind::Normal);
    }
}

pub fn agg_registry() -> &'static AggRegistry {
    static R: OnceLock<AggRegistry> = OnceLock::new();
    R.get_or_init(|| {
        let mut b = Builder {
            reg: Registry::default(),
            out: HashMap::default(),
        };
        register(&mut b);
        // Postgres's pg_proc oids, in registration order.
        let mut all: Vec<(&'static str, usize, u32)> = b
            .out
            .iter()
            .flat_map(|(n, v)| v.iter().enumerate().map(move |(i, d)| (*n, i, d.sig.oid)))
            .collect();
        all.sort_by_key(|a| a.2);
        let sigs: Vec<_> = all
            .iter()
            .map(|(n, i, _)| {
                (
                    *n,
                    b.out[n][*i]
                        .sig
                        .args
                        .iter()
                        .map(crate::sql::func::param_oid)
                        .collect(),
                    0,
                )
            })
            .collect();
        let mut next = crate::sql::func::SYNTHETIC_AGG_OIDS;
        for ((n, i, _), oid) in all
            .iter()
            .zip(crate::sql::func::pg_proc_oids(&sigs, &mut next))
        {
            let d = Arc::get_mut(&mut b.out.get_mut(n).unwrap()[*i]).unwrap();
            Arc::get_mut(&mut d.sig).unwrap().oid = oid;
        }
        AggRegistry { by_name: b.out }
    })
}

pub fn is_aggregate(name: &str) -> bool {
    agg_registry().by_name.contains_key(name)
}

// ── accumulators ──

struct Count(i64);
impl Accum for Count {
    fn add(&mut self, _: &[Value], _: &ExecCtx) -> Result<()> {
        self.0 += 1;
        Ok(())
    }
    fn partial(&self) -> Option<Partial> {
        Some(Partial::Count(0))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::Count(n) = p {
            self.0 += n;
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(Value::Int8(self.0))
    }
}

/// sum(int2/int4) → int8
struct SumInt(Option<i64>);
impl Accum for SumInt {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let v = a[0].as_i64().unwrap_or(0);
        self.0 = Some(
            self.0
                .unwrap_or(0)
                .checked_add(v)
                .ok_or_else(|| err!(NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))?,
        );
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.0.map(Value::Int8).unwrap_or(Value::Null))
    }
    // (int2 / int4 values: no sum of fewer than 2^32 of them leaves the i64, in any order.)
    fn partial(&self) -> Option<Partial> {
        Some(Partial::SumInt(None))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::SumInt(Some(v)) = p {
            self.0 = Some(self.0.unwrap_or(0).saturating_add(v));
        }
        Ok(())
    }
}

fn to_num(v: &Value) -> Numeric {
    match v {
        Value::Numeric(n) => (**n).clone(),
        Value::Float4(f) => Numeric::from_f32(*f),
        Value::Float8(f) => Numeric::from_f64(*f),
        v => Numeric::from_i64(v.as_i64().unwrap_or(0)),
    }
}

/// sum(int8 / numeric) → numeric, also the base of avg (`partial::SumNum`: exact, in an
/// i128 while the values fit).
struct SumNum {
    st: super::partial::SumNum,
    avg: bool,
}

impl SumNum {
    fn new(avg: bool) -> SumNum {
        SumNum {
            st: Default::default(),
            avg,
        }
    }
}

impl Accum for SumNum {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        self.st.add(&a[0]);
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        let Some(s) = &self.st.total() else {
            return Ok(Value::Null);
        };
        if self.avg {
            if s.is_nan() {
                return Ok(Value::numeric(Numeric::NaN));
            }
            return Ok(Value::numeric(s.div(&Numeric::from_i64(self.st.n))?));
        }
        Ok(Value::numeric(s.clone()))
    }
    fn partial(&self) -> Option<Partial> {
        Some(Partial::SumNum(Default::default()))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::SumNum(o) = p {
            self.st.merge(o);
        }
        Ok(())
    }
    fn sum_num(&mut self) -> Option<&mut super::partial::SumNum> {
        Some(&mut self.st)
    }
}

struct SumF4(Option<f32>);
impl Accum for SumF4 {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let v = a[0].as_f64().unwrap_or(0.0) as f32;
        // (float4pl from the first value: -0 stays -0.)
        let r = self.0.map_or(v, |s| s + v);
        if r.is_infinite() && !v.is_infinite() && !self.0.unwrap_or(0.0).is_infinite() {
            bail!(NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: overflow");
        }
        self.0 = Some(r);
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.0.map(Value::Float4).unwrap_or(Value::Null))
    }
}

/// Youngs-Cramer accumulation, as float8_accum does: N, Sx, Sxx.
#[derive(Default)]
struct FloatStats {
    n: f64,
    sx: f64,
    sxx: f64,
    /// A value other than -0 was pushed: sum's float8pl starts from the first value, so
    /// only -0s sum to -0 (Sx starts from 0).
    not_neg_zero: bool,
}

impl FloatStats {
    /// `sxx_too`: Sxx is wanted (float8_accum). sum(float8) is float8pl alone: its Sx can't
    /// overflow where only Sxx would (`sum` of 1e300 and 0.5 is 1e300).
    fn push(&mut self, x: f64, sxx_too: bool) -> Result<()> {
        let n = self.n + 1.0;
        let sx = self.sx + x;
        let mut sxx = self.sxx;
        if sxx_too && self.n > 0.0 {
            let tmp = x * n - sx;
            sxx += tmp * tmp / (n * self.n);
            if sxx.is_infinite() && !x.is_infinite() && !self.sx.is_infinite() {
                bail!(NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: overflow");
            }
        } else if sxx_too && (x.is_nan() || x.is_infinite()) {
            sxx = f64::NAN;
        }
        if sx.is_infinite() && !x.is_infinite() && !self.sx.is_infinite() {
            bail!(NUMERIC_VALUE_OUT_OF_RANGE, "value out of range: overflow");
        }
        self.n = n;
        self.sx = sx;
        self.sxx = sxx;
        self.not_neg_zero |= !(x == 0.0 && x.is_sign_negative());
        Ok(())
    }

    /// `push` of each of `xs` in order (the same arithmetic), when Sx and Sxx end finite
    /// (true): an infinite or NaN Sx or Sxx stays so (Sxx only grows), so finite ones never
    /// overflowed on the way. False: nothing changed (`push` decides each value).
    fn push_all(&mut self, xs: &[f64], sxx_too: bool) -> bool {
        let (mut n, mut sx, mut sxx, mut nz) = (self.n, self.sx, self.sxx, false);
        for &x in xs {
            let n1 = n + 1.0;
            sx += x;
            if sxx_too {
                if n > 0.0 {
                    let tmp = x * n1 - sx;
                    sxx += tmp * tmp / (n1 * n);
                } else if !x.is_finite() {
                    sxx = f64::NAN;
                }
            }
            n = n1;
            nz |= x.to_bits() != (-0.0f64).to_bits();
        }
        if !sx.is_finite() || (sxx_too && !sxx.is_finite()) {
            return false;
        }
        (self.n, self.sx, self.sxx) = (n, sx, sxx);
        self.not_neg_zero |= nz;
        true
    }
}

#[derive(Clone, Copy)]
enum StatKind {
    Sum,
    Avg,
    VarSamp,
    VarPop,
    StddevSamp,
    StddevPop,
}

struct FloatAgg {
    st: FloatStats,
    kind: StatKind,
}
impl Accum for FloatAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let sxx = !matches!(self.kind, StatKind::Sum);
        self.st.push(a[0].as_f64().unwrap_or(0.0), sxx)
    }
    // (The values come in their serial order and are pushed in it: the same float sums.)
    fn partial(&self) -> Option<Partial> {
        Some(Partial::Floats(Vec::new()))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::Floats(xs) = p {
            let sxx = !matches!(self.kind, StatKind::Sum);
            if self.st.push_all(&xs, sxx) {
                return Ok(());
            }
            for x in xs {
                self.st.push(x, sxx)?;
            }
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        let FloatStats { n, sx, sxx, not_neg_zero } = self.st;
        if n == 0.0 {
            return Ok(Value::Null);
        }
        Ok(match self.kind {
            StatKind::Sum => Value::Float8(if not_neg_zero { sx } else { -0.0 }),
            StatKind::Avg => Value::Float8(sx / n),
            StatKind::VarPop => Value::Float8(sxx / n),
            StatKind::StddevPop => Value::Float8((sxx / n).sqrt()),
            StatKind::VarSamp => {
                if n <= 1.0 {
                    Value::Null
                } else {
                    Value::Float8(sxx / (n - 1.0))
                }
            }
            StatKind::StddevSamp => {
                if n <= 1.0 {
                    Value::Null
                } else {
                    Value::Float8((sxx / (n - 1.0)).sqrt())
                }
            }
        })
    }
}

/// Numeric variance/stddev, following numeric_stddev_internal's scale rules.
struct NumStats {
    n: i64,
    sx: Numeric,
    sxx: Numeric,
    kind: StatKind,
}
impl Accum for NumStats {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let x = to_num(&a[0]);
        self.n += 1;
        self.sxx = self.sxx.add(&x.mul_exact(&x));
        self.sx = self.sx.add(&x);
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        let n = self.n;
        let samp = matches!(self.kind, StatKind::VarSamp | StatKind::StddevSamp);
        if n == 0 || (samp && n == 1) {
            return Ok(Value::Null);
        }
        if self.sx.is_nan() || !self.sx.is_finite() {
            return Ok(Value::numeric(Numeric::NaN));
        }
        let vn = Numeric::from_i64(n);
        let sumx2 = self.sx.mul_exact(&self.sx);
        let num = vn.mul_exact(&self.sxx).sub(&sumx2);
        if num.is_negative() || num.is_zero() {
            // Roundoff can make the numerator negative; Postgres returns a plain 0.
            return Ok(Value::numeric(Numeric::zero()));
        }
        let denom = if samp {
            vn.mul(&Numeric::from_i64(n - 1))
        } else {
            vn.mul(&vn)
        };
        let rscale = num.div_result_scale(&denom);
        let q = num.div_scale(&denom, rscale)?;
        Ok(Value::numeric(match self.kind {
            StatKind::StddevSamp | StatKind::StddevPop => q.sqrt_rscale(rscale)?,
            _ => q,
        }))
    }
}

/// avg(int) keeps an int128 sum, then divides as numeric.
struct AvgInt {
    sum: i128,
    n: i64,
}
impl Accum for AvgInt {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        self.sum += a[0].as_i64().unwrap_or(0) as i128;
        self.n += 1;
        Ok(())
    }
    fn partial(&self) -> Option<Partial> {
        Some(Partial::AvgInt(0, 0))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::AvgInt(s, n) = p {
            self.sum += s;
            self.n += n;
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if self.n == 0 {
            return Ok(Value::Null);
        }
        Ok(Value::numeric(
            Numeric::from_i128(self.sum).div(&Numeric::from_i64(self.n))?,
        ))
    }
}

/// IntervalAggState: the finite values' sum and count, the infinities counted apart (so a
/// finite sum overflows whatever infinities come with it).
#[derive(Default)]
struct IntervalAgg {
    sum: Interval,
    n: i64,
    pinf: i64,
    ninf: i64,
    avg: bool,
}
impl Accum for IntervalAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let Value::Interval(i) = &a[0] else {
            return Ok(());
        };
        if i.is_neg_inf() {
            self.ninf += 1;
        } else if i.is_pos_inf() {
            self.pinf += 1;
        } else {
            self.sum = crate::types::datetime::interval_add(&self.sum, i)?;
            self.n += 1;
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if self.n + self.pinf + self.ninf == 0 {
            return Ok(Value::Null);
        }
        // (Infinities of both signs: no result.)
        if self.pinf > 0 && self.ninf > 0 {
            return Err(err!(DATETIME_FIELD_OVERFLOW, "interval out of range"));
        }
        if self.pinf > 0 {
            return Ok(Value::Interval(Interval::POS_INF));
        }
        if self.ninf > 0 {
            return Ok(Value::Interval(Interval::NEG_INF));
        }
        if self.avg {
            return Ok(Value::Interval(crate::types::datetime::interval_div(&self.sum, self.n as f64)?));
        }
        Ok(Value::Interval(self.sum))
    }
}

struct MoneySum(Option<i64>);
impl Accum for MoneySum {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        if let Value::Money(m) = a[0] {
            self.0 = Some(
                self.0
                    .unwrap_or(0)
                    .checked_add(m)
                    .ok_or_else(|| err!(NUMERIC_VALUE_OUT_OF_RANGE, "money out of range"))?,
            );
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.0.map(Value::Money).unwrap_or(Value::Null))
    }
}

struct MinMax {
    ty: T,
    best: Option<Value>,
    max: bool,
    lt: Option<Arc<FuncDef>>,
    /// The values kept so far (`Accum::held`).
    kept: u32,
}
impl Accum for MinMax {
    fn add(&mut self, a: &[Value], ctx: &ExecCtx) -> Result<()> {
        let v = &a[0];
        let replace = match &self.best {
            None => true,
            Some(b) => {
                let ord = match &self.lt {
                    Some(lt) => {
                        if call2(lt, v.clone(), b.clone(), &self.ty, ctx)? == Value::Bool(true) {
                            Ordering::Less
                        } else if call2(lt, b.clone(), v.clone(), &self.ty, ctx)?
                            == Value::Bool(true)
                        {
                            Ordering::Greater
                        } else {
                            Ordering::Equal
                        }
                    }
                    None => {
                        // (bpchar_larger / bpchar_smaller: bpcharcmp, trailing spaces aside.)
                        if let (T::Bpchar(_), Value::Text(x), Value::Text(y)) = (&self.ty, v, b) {
                            let ord = x.trim_end_matches(' ').cmp(y.trim_end_matches(' '));
                            return {
                                let replace = if self.max { ord == Ordering::Greater } else { ord == Ordering::Less };
                                if replace {
                                    self.best = Some(v.clone());
                                    self.kept = self.kept.wrapping_add(1);
                                }
                                Ok(())
                            };
                        }
                        // (array_larger / array_smaller over anyarray: btarraycmp.)
                        if let (Value::Array(x), Value::Array(y)) = (v, b)
                            && !x.elem.same_base(&y.elem)
                        {
                            return Err(crate::error::Error::new(
                                crate::error::code::DATATYPE_MISMATCH,
                                "cannot compare arrays of different element types",
                            ));
                        }
                        v.cmp_total(b)
                    }
                };
                // The X_larger / X_smaller transition functions keep the new value on a tie
                // (`cmp > 0 ? old : new`), which values that compare equal show: 1.0 and
                // 1.00, '1 mon' and '30 days', 0 and -0, strings a nondeterministic
                // collation finds equal. Only bpchar's and tid's keep the old one (`>=`).
                let tie = ord == Ordering::Equal && !matches!(self.ty, T::Bpchar(_) | T::Tid);
                tie || if self.max {
                    ord == Ordering::Greater
                } else {
                    ord == Ordering::Less
                }
            }
        };
        if replace {
            self.best = Some(v.clone());
            self.kept = self.kept.wrapping_add(1);
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.best.clone().unwrap_or(Value::Null))
    }
    fn held(&self) -> Option<(u32, &Value)> {
        self.best.as_ref().map(|b| (self.kept, b))
    }
    // (By the type's own order only. A part's best is its rows' best under the same rule,
    // so the parts' bests taken in order give the serial best, ties kept as they would be.)
    fn partial(&self) -> Option<Partial> {
        self.lt.is_none().then_some(Partial::Best(super::partial::Best {
            best: None,
            max: self.max,
            bpchar: matches!(self.ty, T::Bpchar(_)),
            keep_old: matches!(self.ty, T::Bpchar(_) | T::Tid),
        }))
    }
    fn merge(&mut self, p: Partial) -> Result<()> {
        if let Partial::Best(mut b) = p
            && let Some(v) = b.best.take()
        {
            b.best = self.best.take();
            b.add(&v);
            self.best = b.best;
        }
        Ok(())
    }
}

struct BoolAgg {
    v: Option<bool>,
    and: bool,
}
impl Accum for BoolAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let b = a[0].as_bool().unwrap_or(false);
        self.v = Some(match self.v {
            None => b,
            Some(x) => {
                if self.and {
                    x && b
                } else {
                    x || b
                }
            }
        });
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.v.map(Value::Bool).unwrap_or(Value::Null))
    }
}

#[derive(Clone, Copy)]
enum BitOp {
    And,
    Or,
    Xor,
}
struct BitAgg {
    v: Option<i64>,
    op: BitOp,
    ret: T,
}
impl Accum for BitAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let x = a[0].as_i64().unwrap_or(0);
        self.v = Some(match (self.v, self.op) {
            (None, _) => x,
            (Some(v), BitOp::And) => v & x,
            (Some(v), BitOp::Or) => v | x,
            (Some(v), BitOp::Xor) => v ^ x,
        });
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(match self.v {
            None => Value::Null,
            Some(v) => match self.ret {
                T::Int2 => Value::Int2(v as i16),
                T::Int4 => Value::Int4(v as i32),
                _ => Value::Int8(v),
            },
        })
    }
}

/// bit_and / bit_or / bit_xor over bit strings (of equal lengths).
struct BitStrAgg {
    v: Option<Value>,
    op: BitOp,
}
impl Accum for BitStrAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        self.v = Some(match self.v.take() {
            None => a[0].clone(),
            Some(v) => {
                let pair = [v, a[0].clone()];
                match self.op {
                    BitOp::And => crate::sql::func::bits::bitwise(&pair, "AND", |x, y| x & y)?,
                    BitOp::Or => crate::sql::func::bits::bitwise(&pair, "OR", |x, y| x | y)?,
                    BitOp::Xor => crate::sql::func::bits::bitwise(&pair, "XOR", |x, y| x ^ y)?,
                }
            }
        });
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.v.clone().unwrap_or(Value::Null))
    }
}

struct StringAgg {
    out: Option<Vec<u8>>,
    bytea: bool,
    /// The first row's delimiter's bytes: string_agg_transfn appends it to the state too
    /// (the final function skips it, `cursor`), so the state holds them besides `out`.
    lead: usize,
}
impl Accum for StringAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let bytes = |v: &Value| -> Vec<u8> {
            match v {
                Value::Bytea(b) => b.to_vec(),
                Value::Text(t) => t.as_bytes().to_vec(),
                _ => Vec::new(),
            }
        };
        match &mut self.out {
            None => {
                self.lead = match a.get(1) {
                    Some(Value::Bytea(b)) => b.len(),
                    Some(Value::Text(t)) => t.len(),
                    _ => 0,
                };
                self.out = Some(bytes(&a[0]));
            }
            Some(o) => {
                if !a[1].is_null() {
                    o.extend(bytes(&a[1]));
                }
                o.extend(bytes(&a[0]));
            }
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(match &self.out {
            None => Value::Null,
            Some(b) if self.bytea => Value::bytea(b.clone()),
            Some(b) => Value::text(String::from_utf8_lossy(b).into_owned()),
        })
    }
    fn grown(&self) -> Option<Grown<'_>> {
        Some(Grown::Room(string_info_room(self.out.as_ref()?.len() + self.lead), 0))
    }
}

/// `xmlagg`: `xmlconcat2` over the rows.
struct XmlAgg(Option<String>);
impl Accum for XmlAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        let Value::Text(v) = &a[0] else { return Ok(()) };
        match &mut self.0 {
            None => self.0 = Some(v.to_string()),
            Some(st) => crate::types::xml::concat_into(st, v),
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.0.clone().map_or(Value::Null, Value::text))
    }
}

fn array_agg(init: &AggInit) -> Result<Box<dyn Accum>> {
    match first_elem(init) {
        T::Array(elem) => Ok(Box::new(ArrayStack(Arc::new(ArrayValue::empty(*elem))))),
        elem => Ok(Box::new(ArrayAgg { items: Vec::new(), elem })),
    }
}

struct ArrayAgg {
    items: Vec<Value>,
    elem: T,
}
impl Accum for ArrayAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        self.items.push(a[0].clone());
        Ok(())
    }
    fn grown(&self) -> Option<Grown<'_>> {
        if self.items.is_empty() {
            return None;
        }
        Some(Grown::Elems(self.items.len() as u32, self.items.last().filter(|v| !v.is_null())))
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if self.items.is_empty() {
            return Ok(Value::Null);
        }
        Ok(Value::Array(Arc::new(ArrayValue::from_vec(
            self.elem.clone(),
            self.items.clone(),
        ))))
    }
}

/// array_agg(anyarray) checks each input at transition time, in aggregate order.
struct ArrayStack(Arc<ArrayValue>);

impl Accum for ArrayStack {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        Arc::make_mut(&mut self.0).accumulate_array(&a[0])
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if self.0.is_empty() {
            return Ok(Value::Null);
        }
        Ok(Value::Array(self.0.clone()))
    }
}

struct JsonAgg {
    items: Vec<String>,
    /// The items' bytes (json_agg's StringInfo holds them after a `[`, `, ` between).
    bytes: usize,
    jsonb: Vec<Jsonb>,
    binary: bool,
    ty: T,
    any: bool,
    strict: bool,
}
impl Accum for JsonAgg {
    fn add(&mut self, a: &[Value], ctx: &ExecCtx) -> Result<()> {
        // (json_agg_strict's state exists once a row came: all NULLs give `[]`)
        self.any = true;
        if self.strict && a[0].is_null() {
            return Ok(());
        }
        if self.binary {
            self.jsonb.push(crate::sql::func::json::value_to_jsonb(
                &a[0],
                &self.ty,
                ctx.fmt(),
            )?);
        } else {
            let mut s = String::new();
            // Whitespace before an array or row that isn't the first item.
            if !self.items.is_empty()
                && !a[0].is_null()
                && matches!(self.ty, T::Array(_) | T::Row(_) | T::Record)
            {
                s.push_str("\n ");
            }
            crate::sql::func::json::value_to_json_text(&a[0], &self.ty, ctx.fmt(), &mut s)?;
            self.bytes += s.len();
            self.items.push(s);
        }
        Ok(())
    }
    // (json_agg_transfn_worker: a JsonAggState, 64 bytes, and its StringInfo.)
    fn grown(&self) -> Option<Grown<'_>> {
        if !self.any || self.binary {
            return None;
        }
        let len = 1 + self.bytes + 2 * self.items.len().saturating_sub(1);
        Some(Grown::Room(string_info_room(len), 64))
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if !self.any {
            return Ok(Value::Null);
        }
        if self.binary {
            return Ok(Value::Jsonb(Arc::new(Jsonb::Array(self.jsonb.clone()))));
        }
        Ok(Value::Json(format!("[{}]", self.items.join(", ")).into()))
    }
}

struct JsonObjectAgg {
    text: String,
    pairs: Vec<(String, Jsonb)>,
    binary: bool,
    types: (T, T),
    any: bool,
    strict: bool,
    unique: bool,
    /// WITH UNIQUE KEYS, ABSENT ON NULL: the keys of the pairs left out (they count too).
    skipped: Vec<String>,
}
impl Accum for JsonObjectAgg {
    fn add(&mut self, a: &[Value], ctx: &ExecCtx) -> Result<()> {
        if a[0].is_null() {
            if self.binary {
                bail!(INVALID_PARAMETER_VALUE, "field name must not be null");
            }
            bail!(
                NULL_VALUE_NOT_ALLOWED,
                "null value not allowed for object key"
            );
        }
        let skip = self.strict && a[1].is_null();
        if skip && !self.unique {
            return Ok(());
        }
        let key = match &a[0] {
            Value::Text(t) => t.to_string(),
            v => format_value(v, &self.types.0, ctx.fmt()),
        };
        if self.unique
            && (self.pairs.iter().any(|(k, _)| *k == key) || self.skipped.contains(&key))
        {
            if self.binary {
                bail!(
                    DUPLICATE_JSON_OBJECT_KEY_VALUE,
                    "duplicate JSON object key value"
                );
            }
            let mut quoted = String::new();
            crate::types::json::write_json_string(&mut quoted, &key);
            bail!(
                DUPLICATE_JSON_OBJECT_KEY_VALUE,
                "duplicate JSON object key value: {quoted}"
            );
        }
        if skip {
            self.skipped.push(key);
            return Ok(());
        }
        if self.binary {
            self.pairs.push((
                key,
                crate::sql::func::json::value_to_jsonb(&a[1], &self.types.1, ctx.fmt())?,
            ));
        } else {
            if self.any {
                self.text.push_str(", ");
            }
            write_json_string(&mut self.text, &key);
            self.text.push_str(" : ");
            crate::sql::func::json::value_to_json_text(
                &a[1],
                &self.types.1,
                ctx.fmt(),
                &mut self.text,
            )?;
            if self.unique {
                self.pairs.push((key, Jsonb::Null));
            }
        }
        self.any = true;
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        if !self.any {
            return Ok(Value::Null);
        }
        if self.binary {
            return Ok(Value::Jsonb(Arc::new(Jsonb::object(self.pairs.clone()))));
        }
        Ok(Value::Json(format!("{{ {} }}", self.text).into()))
    }
}

/// Two-argument float statistics: corr, covar_*, regr_*.
#[derive(Default)]
struct Float2 {
    n: f64,
    sx: f64,
    sxx: f64,
    sy: f64,
    syy: f64,
    sxy: f64,
}

#[derive(Clone, Copy)]
pub(crate) enum Stat2 {
    Corr,
    CovarPop,
    CovarSamp,
    RegrCount,
    RegrSxx,
    RegrSyy,
    RegrSxy,
    RegrAvgX,
    RegrAvgY,
    RegrSlope,
    RegrIntercept,
    RegrR2,
}

struct Float2Agg {
    st: Float2,
    kind: Stat2,
}
impl Accum for Float2Agg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        // Arguments are (Y, X).
        let y = a[0].as_f64().unwrap_or(0.0);
        let x = a[1].as_f64().unwrap_or(0.0);
        let s = &mut self.st;
        // float8_regr_accum (with its overflow checks and NaN propagation).
        let mut t = [s.n, s.sx, s.sxx, s.sy, s.syy, s.sxy];
        crate::sql::func::math::float8_regr_accum_state(&mut t, y, x)?;
        [s.n, s.sx, s.sxx, s.sy, s.syy, s.sxy] = t;
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        let s = &self.st;
        float2_result(&[s.n, s.sx, s.sxx, s.sy, s.syy, s.sxy], self.kind)
    }
}

/// The final functions over a float8_regr_accum state {N, Sx, Sxx, Sy, Syy, Sxy}.
pub(crate) fn float2_result(st: &[f64; 6], kind: Stat2) -> Result<Value> {
    let [n, sx, sxx, sy, syy, sxy] = *st;
    if let Stat2::RegrCount = kind {
        return Ok(Value::Int8(n as i64));
    }
    if n < 1.0 {
        return Ok(Value::Null);
    }
    let f = |v: f64| Ok(Value::Float8(v));
    match kind {
        Stat2::Corr => {
            if sxx == 0.0 || syy == 0.0 {
                return Ok(Value::Null);
            }
            f(sxy / (sxx * syy).sqrt())
        }
        Stat2::CovarPop => f(sxy / n),
        Stat2::CovarSamp => {
            if n < 2.0 {
                Ok(Value::Null)
            } else {
                f(sxy / (n - 1.0))
            }
        }
        Stat2::RegrSxx => f(sxx),
        Stat2::RegrSyy => f(syy),
        Stat2::RegrSxy => f(sxy),
        Stat2::RegrAvgX => f(sx / n),
        Stat2::RegrAvgY => f(sy / n),
        Stat2::RegrSlope => {
            if sxx == 0.0 {
                Ok(Value::Null)
            } else {
                f(sxy / sxx)
            }
        }
        Stat2::RegrIntercept => {
            if sxx == 0.0 {
                Ok(Value::Null)
            } else {
                f((sy - sx * sxy / sxx) / n)
            }
        }
        Stat2::RegrR2 => {
            if sxx == 0.0 {
                Ok(Value::Null)
            } else if syy == 0.0 {
                f(1.0)
            } else {
                f((sxy * sxy) / (sxx * syy))
            }
        }
        Stat2::RegrCount => unreachable!(),
    }
}

struct AnyValue(Option<Value>);
impl Accum for AnyValue {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        if self.0.is_none() {
            self.0 = Some(a[0].clone());
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        Ok(self.0.clone().unwrap_or(Value::Null))
    }
}

/// Ordered-set aggregates: values arrive already sorted (WITHIN GROUP ORDER BY).
struct Percentile {
    vals: Vec<Value>,
    fractions: Value,
    cont: bool,
    ty: T,
    /// The count of values known before they come (`sorted_count`): only the values at the
    /// positions the fractions read are kept (`vals`, in order of `keep`).
    known: Option<Known>,
}

struct Known {
    n: usize,
    keep: Vec<usize>,
    seen: usize,
}

impl Percentile {
    fn new(fractions: Value, cont: bool, ty: T) -> Percentile {
        Percentile { vals: Vec::new(), fractions, cont, ty, known: None }
    }

    /// The positions fraction `p` of `n` values reads (none for one out of range).
    fn positions(&self, p: f64, n: usize, out: &mut Vec<usize>) {
        if !(0.0..=1.0).contains(&p) || p.is_nan() || n == 0 {
            return;
        }
        if self.cont {
            let pos = p * (n - 1) as f64;
            out.push(pos.floor() as usize);
            out.push(pos.ceil() as usize);
        } else {
            out.push((((p * n as f64).ceil() as usize).max(1) - 1).min(n - 1));
        }
    }

    fn count(&self) -> usize {
        self.known.as_ref().map_or(self.vals.len(), |k| k.n)
    }

    /// The `i`th value in order.
    fn at(&self, i: usize) -> &Value {
        match &self.known {
            Some(k) => &self.vals[k.keep.binary_search(&i).expect("a kept position")],
            None => &self.vals[i],
        }
    }

    fn one(&self, p: f64) -> Result<Value> {
        if !(0.0..=1.0).contains(&p) || p.is_nan() {
            bail!(
                NUMERIC_VALUE_OUT_OF_RANGE,
                "percentile value {} is not between 0 and 1",
                crate::types::text::format_float8(p, 1)
            );
        }
        let n = self.count();
        if n == 0 {
            return Ok(Value::Null);
        }
        if self.cont {
            let pos = p * (n - 1) as f64;
            let lo = pos.floor() as usize;
            let hi = pos.ceil() as usize;
            let frac = pos - lo as f64;
            match (self.at(lo), self.at(hi)) {
                (Value::Interval(a), Value::Interval(b)) => {
                    if lo == hi {
                        return Ok(Value::Interval(*a));
                    }
                    let diff = crate::types::datetime::interval_add(
                        b,
                        &crate::types::datetime::interval_neg(a)?,
                    )?;
                    Ok(Value::Interval(crate::types::datetime::interval_add(
                        a,
                        &crate::types::datetime::interval_mul(&diff, frac)?,
                    )?))
                }
                (a, b) => {
                    let (x, y) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
                    Ok(Value::Float8(if lo == hi { x } else { x + frac * (y - x) }))
                }
            }
        } else {
            let idx = ((p * n as f64).ceil() as usize).max(1) - 1;
            Ok(self.at(idx.min(n - 1)).clone())
        }
    }
}
impl Accum for Percentile {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        if !a[0].is_null() {
            match &mut self.known {
                Some(k) => {
                    if k.keep.binary_search(&k.seen).is_ok() {
                        self.vals.push(a[0].clone());
                    }
                    k.seen += 1;
                }
                None => self.vals.push(a[0].clone()),
            }
        }
        Ok(())
    }
    fn sorted_count(&mut self, n: u64) {
        let n = n as usize;
        let mut keep = Vec::new();
        match &self.fractions {
            Value::Array(arr) => {
                for v in arr.items.iter().filter(|v| !v.is_null()) {
                    self.positions(v.as_f64().unwrap_or(0.0), n, &mut keep);
                }
            }
            Value::Null => {}
            v => self.positions(v.as_f64().unwrap_or(0.0), n, &mut keep),
        }
        keep.sort_unstable();
        keep.dedup();
        self.vals.clear();
        self.known = Some(Known { n, keep, seen: 0 });
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        match &self.fractions {
            Value::Null => Ok(Value::Null),
            Value::Array(arr) => {
                if self.count() == 0 {
                    return Ok(Value::Null);
                }
                let items = arr
                    .items
                    .iter()
                    .map(|v| {
                        if v.is_null() {
                            Ok(Value::Null)
                        } else {
                            self.one(v.as_f64().unwrap_or(0.0))
                        }
                    })
                    .collect::<Result<Vec<_>>>()?;
                let elem = if self.cont {
                    if matches!(self.ty, T::Interval(_)) {
                        self.ty.clone()
                    } else {
                        T::Float8
                    }
                } else {
                    self.ty.clone()
                };
                Ok(Value::Array(Arc::new(ArrayValue {
                    elem,
                    dims: arr.dims.clone(),
                    items,
                })))
            }
            v => self.one(v.as_f64().unwrap_or(0.0)),
        }
    }
}

/// mode(): the values come sorted; the longest run of equal ones so far (the first of
/// the longest) and the current run, each its first value and length.
#[derive(Default)]
struct Mode {
    /// The WITHIN GROUP key: what it finds equal is one value (a bpchar's trailing spaces, a
    /// nondeterministic collation's strings).
    key: Option<SortKey>,
    best: Option<(Value, usize)>,
    run: Option<(Value, usize)>,
}
impl Accum for Mode {
    fn add(&mut self, a: &[Value], ctx: &ExecCtx) -> Result<()> {
        if a[0].is_null() {
            return Ok(());
        }
        let same = match (&self.run, &self.key) {
            (None, _) => false,
            (Some((v, _)), Some(k)) => super::nodes::compare_values(v, &a[0], k, ctx)? == Ordering::Equal,
            (Some((v, _)), None) => v.cmp_total(&a[0]) == Ordering::Equal,
        };
        match &mut self.run {
            Some((_, n)) if same => *n += 1,
            run => {
                if let Some((v, n)) = run.take()
                    && self.best.as_ref().is_none_or(|(_, b)| n > *b)
                {
                    self.best = Some((v, n));
                }
                *run = Some((a[0].clone(), 1));
            }
        }
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        let best = match (&self.best, &self.run) {
            (Some((b, bn)), Some((_, n))) if bn >= n => Some(b),
            (_, Some((v, _))) => Some(v),
            (b, None) => b.as_ref().map(|(v, _)| v),
        };
        Ok(best.cloned().unwrap_or(Value::Null))
    }
}

/// range_agg (into a multirange) and range_intersect_agg.
struct RangeAgg {
    ty: Arc<crate::types::range::RangeType>,
    ranges: Vec<crate::types::range::Range>,
    /// range_intersect_agg's running intersection.
    acc: Option<Vec<crate::types::range::Range>>,
    intersect: bool,
    /// The result is a multirange (else a range).
    multi_out: bool,
    any: bool,
}
impl RangeAgg {
    fn make(init: &AggInit, intersect: bool) -> Result<Box<dyn Accum>> {
        let (T::Range(ty) | T::Multirange(ty)) = init.arg_types.first().cloned().unwrap_or(T::Text)
        else {
            return Err(crate::error::internal(
                "range aggregate over a non-range type",
            ));
        };
        Ok(Box::new(RangeAgg {
            ty,
            ranges: Vec::new(),
            acc: None,
            intersect,
            multi_out: matches!(init.ret, T::Multirange(_)),
            any: false,
        }))
    }
}
impl Accum for RangeAgg {
    fn add(&mut self, a: &[Value], _: &ExecCtx) -> Result<()> {
        use crate::types::range as rg;
        let items: Vec<rg::Range> = match &a[0] {
            Value::Range(r) => vec![(**r).clone()],
            Value::Multirange(m) => (**m).clone(),
            _ => return Ok(()),
        };
        // (The result is NULL until a non-NULL input comes.)
        self.any = true;
        if !self.intersect {
            self.ranges.extend(items.into_iter().filter(|r| !r.empty));
            return Ok(());
        }
        let multi = matches!(a[0], Value::Multirange(_));
        self.acc = Some(match self.acc.take() {
            None => items,
            Some(acc) if multi => rg::multi_intersect(&self.ty, &acc, &items)?,
            Some(acc) => {
                let cur = acc.into_iter().next().unwrap_or_else(rg::Range::empty);
                vec![rg::intersect(&self.ty, &cur, &items[0])?]
            }
        });
        Ok(())
    }
    fn result(&self, _: &ExecCtx) -> Result<Value> {
        use crate::types::range as rg;
        if !self.any {
            return Ok(Value::Null);
        }
        if self.intersect {
            return Ok(match &self.acc {
                None => Value::Null,
                Some(m) if self.multi_out => rg::multi_value(m.clone()),
                Some(m) => rg::value(m.first().cloned().unwrap_or_else(rg::Range::empty)),
            });
        }
        Ok(rg::multi_value(rg::normalize(
            &self.ty,
            self.ranges.clone(),
        )?))
    }
}

fn first_elem(init: &AggInit) -> T {
    init.arg_types.first().cloned().unwrap_or(T::Text)
}

fn register(b: &mut Builder) {
    use T::*;
    b.add(
        "count",
        vec![],
        Ret::Fixed(Int8),
        |_| Ok(Box::new(Count(0))),
        false,
        AggKind::Normal,
    );
    b.norm("count", vec![Any], Int8, |_| Ok(Box::new(Count(0))));
    for t in [Int2, Int4] {
        b.norm("sum", vec![t], Int8, |_| Ok(Box::new(SumInt(None))));
    }
    b.norm("sum", vec![Int8], Numeric(-1), |_| {
        Ok(Box::new(SumNum::new(false)))
    });
    b.norm("sum", vec![Numeric(-1)], Numeric(-1), |_| {
        Ok(Box::new(SumNum::new(false)))
    });
    b.norm("sum", vec![Float4], Float4, |_| Ok(Box::new(SumF4(None))));
    b.norm("sum", vec![Float8], Float8, |_| {
        Ok(Box::new(FloatAgg {
            st: FloatStats::default(),
            kind: StatKind::Sum,
        }))
    });
    b.norm("sum", vec![Interval(-1)], Interval(-1), |_| {
        Ok(Box::new(IntervalAgg::default()))
    });
    b.norm("sum", vec![Money], Money, |_| Ok(Box::new(MoneySum(None))));
    for t in [Int2, Int4, Int8] {
        b.norm("avg", vec![t], Numeric(-1), |_| {
            Ok(Box::new(AvgInt { sum: 0, n: 0 }))
        });
    }
    b.norm("avg", vec![Numeric(-1)], Numeric(-1), |_| {
        Ok(Box::new(SumNum::new(true)))
    });
    for t in [Float4, Float8] {
        b.norm("avg", vec![t], Float8, |_| {
            Ok(Box::new(FloatAgg {
                st: FloatStats::default(),
                kind: StatKind::Avg,
            }))
        });
    }
    b.norm("avg", vec![Interval(-1)], Interval(-1), |_| {
        Ok(Box::new(IntervalAgg { avg: true, ..Default::default() }))
    });
    for (name, kind) in [
        ("variance", StatKind::VarSamp),
        ("var_samp", StatKind::VarSamp),
        ("var_pop", StatKind::VarPop),
        ("stddev", StatKind::StddevSamp),
        ("stddev_samp", StatKind::StddevSamp),
        ("stddev_pop", StatKind::StddevPop),
    ] {
        for t in [Int2, Int4, Int8, Numeric(-1)] {
            let make: MakeAccum = match kind {
                StatKind::VarSamp => |_| {
                    Ok(Box::new(NumStats {
                        n: 0,
                        sx: crate::types::numeric::Numeric::zero(),
                        sxx: crate::types::numeric::Numeric::zero(),
                        kind: StatKind::VarSamp,
                    }))
                },
                StatKind::VarPop => |_| {
                    Ok(Box::new(NumStats {
                        n: 0,
                        sx: crate::types::numeric::Numeric::zero(),
                        sxx: crate::types::numeric::Numeric::zero(),
                        kind: StatKind::VarPop,
                    }))
                },
                StatKind::StddevSamp => |_| {
                    Ok(Box::new(NumStats {
                        n: 0,
                        sx: crate::types::numeric::Numeric::zero(),
                        sxx: crate::types::numeric::Numeric::zero(),
                        kind: StatKind::StddevSamp,
                    }))
                },
                _ => |_| {
                    Ok(Box::new(NumStats {
                        n: 0,
                        sx: crate::types::numeric::Numeric::zero(),
                        sxx: crate::types::numeric::Numeric::zero(),
                        kind: StatKind::StddevPop,
                    }))
                },
            };
            b.norm(name, vec![t], Numeric(-1), make);
        }
        for t in [Float4, Float8] {
            let make: MakeAccum = match kind {
                StatKind::VarSamp => |_| {
                    Ok(Box::new(FloatAgg {
                        st: FloatStats::default(),
                        kind: StatKind::VarSamp,
                    }))
                },
                StatKind::VarPop => |_| {
                    Ok(Box::new(FloatAgg {
                        st: FloatStats::default(),
                        kind: StatKind::VarPop,
                    }))
                },
                StatKind::StddevSamp => |_| {
                    Ok(Box::new(FloatAgg {
                        st: FloatStats::default(),
                        kind: StatKind::StddevSamp,
                    }))
                },
                _ => |_| {
                    Ok(Box::new(FloatAgg {
                        st: FloatStats::default(),
                        kind: StatKind::StddevPop,
                    }))
                },
            };
            b.norm(name, vec![t], Float8, make);
        }
    }
    for name in ["min", "max"] {
        let make: MakeAccum = if name == "max" {
            |i| {
                Ok(Box::new(MinMax {
                    ty: i.arg_types[0].clone(),
                    best: None,
                    max: true,
                    lt: i.lt.clone(),
                    kept: 0,
                }))
            }
        } else {
            |i| {
                Ok(Box::new(MinMax {
                    ty: i.arg_types[0].clone(),
                    best: None,
                    max: false,
                    lt: i.lt.clone(),
                    kept: 0,
                }))
            }
        };
        // Postgres's per-type set: anything else coerces to one (varchar to text) or has none.
        for ty in [
            Int8,
            Int4,
            Int2,
            Oid,
            Float4,
            Float8,
            Date,
            T::TIME,
            Timetz(-1),
            Money,
            T::TIMESTAMP,
            T::TIMESTAMPTZ,
            T::INTERVAL,
            Text,
            T::NUMERIC,
            Bpchar(-1),
            Tid,
            Inet,
            PgLsn,
            Xid8,
            Record,
            Bytea,
        ] {
            b.add(
                name,
                vec![ty.clone()],
                Ret::Fixed(ty),
                make,
                true,
                AggKind::Normal,
            );
        }
        b.add(
            name,
            vec![AnyArray],
            Ret::Fixed(AnyArray),
            make,
            true,
            AggKind::Normal,
        );
        b.add(name, vec![AnyEnum], Ret::Poly, make, true, AggKind::Normal);
    }
    b.add(
        "range_agg",
        vec![AnyRange],
        Ret::Fixed(AnyMultirange),
        |i| RangeAgg::make(i, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "range_agg",
        vec![AnyMultirange],
        Ret::Fixed(AnyMultirange),
        |i| RangeAgg::make(i, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "range_intersect_agg",
        vec![AnyRange],
        Ret::Fixed(AnyRange),
        |i| RangeAgg::make(i, true),
        true,
        AggKind::Normal,
    );
    b.add(
        "range_intersect_agg",
        vec![AnyMultirange],
        Ret::Fixed(AnyMultirange),
        |i| RangeAgg::make(i, true),
        true,
        AggKind::Normal,
    );
    b.norm("bool_and", vec![Bool], Bool, |_| {
        Ok(Box::new(BoolAgg { v: None, and: true }))
    });
    b.norm("every", vec![Bool], Bool, |_| {
        Ok(Box::new(BoolAgg { v: None, and: true }))
    });
    b.norm("bool_or", vec![Bool], Bool, |_| {
        Ok(Box::new(BoolAgg {
            v: None,
            and: false,
        }))
    });
    for t in [Int2, Int4, Int8] {
        b.norm("bit_and", vec![t.clone()], t.clone(), |i| {
            Ok(Box::new(BitAgg {
                v: None,
                op: BitOp::And,
                ret: i.ret.clone(),
            }))
        });
        b.norm("bit_or", vec![t.clone()], t.clone(), |i| {
            Ok(Box::new(BitAgg {
                v: None,
                op: BitOp::Or,
                ret: i.ret.clone(),
            }))
        });
        b.norm("bit_xor", vec![t.clone()], t, |i| {
            Ok(Box::new(BitAgg {
                v: None,
                op: BitOp::Xor,
                ret: i.ret.clone(),
            }))
        });
    }
    b.norm("bit_and", vec![Bit(-1)], Bit(-1), |_| {
        Ok(Box::new(BitStrAgg {
            v: None,
            op: BitOp::And,
        }))
    });
    b.norm("bit_or", vec![Bit(-1)], Bit(-1), |_| {
        Ok(Box::new(BitStrAgg {
            v: None,
            op: BitOp::Or,
        }))
    });
    b.norm("bit_xor", vec![Bit(-1)], Bit(-1), |_| {
        Ok(Box::new(BitStrAgg {
            v: None,
            op: BitOp::Xor,
        }))
    });
    // string_agg skips rows whose value is NULL (the delimiter may be NULL).
    b.add(
        "string_agg",
        vec![Text, Text],
        Ret::Fixed(Text),
        |_| {
            Ok(Box::new(StringAggNullable(StringAgg {
                out: None,
                lead: 0,
                bytea: false,
            })))
        },
        false,
        AggKind::Normal,
    );
    b.add(
        "string_agg",
        vec![Bytea, Bytea],
        Ret::Fixed(Bytea),
        |_| {
            Ok(Box::new(StringAggNullable(StringAgg {
                out: None,
                lead: 0,
                bytea: true,
            })))
        },
        false,
        AggKind::Normal,
    );
    b.norm("xmlagg", vec![Xml], Xml, |_| Ok(Box::new(XmlAgg(None))));
    b.add("array_agg", vec![AnyNonArray], Ret::PolyArray, array_agg, false, AggKind::Normal);
    b.add("array_agg", vec![AnyArray], Ret::Fixed(AnyArray), array_agg, false, AggKind::Normal);
    b.add(
        "json_agg",
        vec![AnyElement],
        Ret::Fixed(Json),
        |i| {
            Ok(Box::new(JsonAgg {
                items: Vec::new(),
                bytes: 0,
                jsonb: Vec::new(),
                binary: false,
                ty: first_elem(i),
                any: false,
                strict: false,
            }))
        },
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_agg",
        vec![AnyElement],
        Ret::Fixed(Jsonb),
        |i| {
            Ok(Box::new(JsonAgg {
                items: Vec::new(),
                bytes: 0,
                jsonb: Vec::new(),
                binary: true,
                ty: first_elem(i),
                any: false,
                strict: false,
            }))
        },
        false,
        AggKind::Normal,
    );
    b.add(
        "json_agg_strict",
        vec![AnyElement],
        Ret::Fixed(Json),
        |i| {
            Ok(Box::new(JsonAgg {
                items: Vec::new(),
                bytes: 0,
                jsonb: Vec::new(),
                binary: false,
                ty: first_elem(i),
                any: false,
                strict: true,
            }))
        },
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_agg_strict",
        vec![AnyElement],
        Ret::Fixed(Jsonb),
        |i| {
            Ok(Box::new(JsonAgg {
                items: Vec::new(),
                bytes: 0,
                jsonb: Vec::new(),
                binary: true,
                ty: first_elem(i),
                any: false,
                strict: true,
            }))
        },
        false,
        AggKind::Normal,
    );
    let obj = |binary: bool, strict: bool, unique: bool| -> MakeAccum {
        match (binary, strict, unique) {
            (false, false, false) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: false,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: false,
                    unique: false,
                    skipped: Vec::new(),
                }))
            },
            (true, false, false) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: true,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: false,
                    unique: false,
                    skipped: Vec::new(),
                }))
            },
            (false, true, false) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: false,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: true,
                    unique: false,
                    skipped: Vec::new(),
                }))
            },
            (true, true, false) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: true,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: true,
                    unique: false,
                    skipped: Vec::new(),
                }))
            },
            (false, false, true) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: false,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: false,
                    unique: true,
                    skipped: Vec::new(),
                }))
            },
            (true, false, true) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: true,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: false,
                    unique: true,
                    skipped: Vec::new(),
                }))
            },
            (false, true, true) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: false,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: true,
                    unique: true,
                    skipped: Vec::new(),
                }))
            },
            (true, true, true) => |i| {
                Ok(Box::new(JsonObjectAgg {
                    text: String::new(),
                    pairs: Vec::new(),
                    binary: true,
                    types: (i.arg_types[0].clone(), i.arg_types[1].clone()),
                    any: false,
                    strict: true,
                    unique: true,
                    skipped: Vec::new(),
                }))
            },
        }
    };
    b.add(
        "json_object_agg",
        vec![Any, Any],
        Ret::Fixed(Json),
        obj(false, false, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_object_agg",
        vec![Any, Any],
        Ret::Fixed(Jsonb),
        obj(true, false, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "json_object_agg_strict",
        vec![Any, Any],
        Ret::Fixed(Json),
        obj(false, true, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_object_agg_strict",
        vec![Any, Any],
        Ret::Fixed(Jsonb),
        obj(true, true, false),
        false,
        AggKind::Normal,
    );
    b.add(
        "json_object_agg_unique",
        vec![Any, Any],
        Ret::Fixed(Json),
        obj(false, false, true),
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_object_agg_unique",
        vec![Any, Any],
        Ret::Fixed(Jsonb),
        obj(true, false, true),
        false,
        AggKind::Normal,
    );
    b.add(
        "json_object_agg_unique_strict",
        vec![Any, Any],
        Ret::Fixed(Json),
        obj(false, true, true),
        false,
        AggKind::Normal,
    );
    b.add(
        "jsonb_object_agg_unique_strict",
        vec![Any, Any],
        Ret::Fixed(Jsonb),
        obj(true, true, true),
        false,
        AggKind::Normal,
    );
    for (name, kind) in [
        ("corr", Stat2::Corr),
        ("covar_pop", Stat2::CovarPop),
        ("covar_samp", Stat2::CovarSamp),
        ("regr_sxx", Stat2::RegrSxx),
        ("regr_syy", Stat2::RegrSyy),
        ("regr_sxy", Stat2::RegrSxy),
        ("regr_avgx", Stat2::RegrAvgX),
        ("regr_avgy", Stat2::RegrAvgY),
        ("regr_slope", Stat2::RegrSlope),
        ("regr_intercept", Stat2::RegrIntercept),
        ("regr_r2", Stat2::RegrR2),
    ] {
        let make: MakeAccum = match kind {
            Stat2::Corr => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::Corr,
                }))
            },
            Stat2::CovarPop => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::CovarPop,
                }))
            },
            Stat2::CovarSamp => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::CovarSamp,
                }))
            },
            Stat2::RegrSxx => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrSxx,
                }))
            },
            Stat2::RegrSyy => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrSyy,
                }))
            },
            Stat2::RegrSxy => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrSxy,
                }))
            },
            Stat2::RegrAvgX => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrAvgX,
                }))
            },
            Stat2::RegrAvgY => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrAvgY,
                }))
            },
            Stat2::RegrSlope => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrSlope,
                }))
            },
            Stat2::RegrIntercept => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrIntercept,
                }))
            },
            Stat2::RegrR2 => |_| {
                Ok(Box::new(Float2Agg {
                    st: Float2::default(),
                    kind: Stat2::RegrR2,
                }))
            },
            Stat2::RegrCount => unreachable!(),
        };
        b.norm(name, vec![Float8, Float8], Float8, make);
    }
    b.norm("regr_count", vec![Float8, Float8], Int8, |_| {
        Ok(Box::new(Float2Agg {
            st: Float2::default(),
            kind: Stat2::RegrCount,
        }))
    });
    b.add(
        "any_value",
        vec![AnyElement],
        Ret::Poly,
        |_| Ok(Box::new(AnyValue(None))),
        true,
        AggKind::Normal,
    );
    // Ordered-set: (direct args..., ordered value)
    let pc: MakeAccum = |i| {
        Ok(Box::new(Percentile::new(i.direct[0].clone(), true, i.arg_types.last().cloned().unwrap_or(T::Float8))))
    };
    let pd: MakeAccum = |i| {
        Ok(Box::new(Percentile::new(i.direct[0].clone(), false, i.arg_types.last().cloned().unwrap_or(T::Float8))))
    };
    b.add(
        "percentile_cont",
        vec![Float8, Float8],
        Ret::Fixed(Float8),
        pc,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "percentile_cont",
        vec![Float8, Interval(-1)],
        Ret::Fixed(Interval(-1)),
        pc,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "percentile_cont",
        vec![T::array_of(Float8), Float8],
        Ret::Fixed(T::array_of(Float8)),
        pc,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "percentile_cont",
        vec![T::array_of(Float8), Interval(-1)],
        Ret::Fixed(T::array_of(Interval(-1))),
        pc,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "percentile_disc",
        vec![Float8, AnyElement],
        Ret::Poly,
        pd,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "percentile_disc",
        vec![T::array_of(Float8), AnyElement],
        Ret::PolyArray,
        pd,
        false,
        AggKind::OrderedSet,
    );
    b.add(
        "mode",
        vec![AnyElement],
        Ret::Poly,
        |_| Ok(Box::new(Mode::default())),
        false,
        AggKind::OrderedSet,
    );
    // Hypothetical-set: computed in `finish` from the sorted values and the direct arguments.
    let hyp: MakeAccum = |_| Ok(Box::new(AnyValue(None)));
    b.add(
        "rank",
        vec![Any],
        Ret::Fixed(Int8),
        hyp,
        false,
        AggKind::Hypothetical,
    );
    b.add(
        "percent_rank",
        vec![Any],
        Ret::Fixed(Float8),
        hyp,
        false,
        AggKind::Hypothetical,
    );
    b.add(
        "cume_dist",
        vec![Any],
        Ret::Fixed(Float8),
        hyp,
        false,
        AggKind::Hypothetical,
    );
    b.add(
        "dense_rank",
        vec![Any],
        Ret::Fixed(Int8),
        hyp,
        false,
        AggKind::Hypothetical,
    );
    let _ = fn_registry;
}

/// string_agg ignores rows whose value is NULL but not ones whose delimiter is NULL.
struct StringAggNullable(StringAgg);
impl Accum for StringAggNullable {
    fn add(&mut self, a: &[Value], ctx: &ExecCtx) -> Result<()> {
        if a[0].is_null() {
            return Ok(());
        }
        self.0.add(a, ctx)
    }
    fn result(&self, ctx: &ExecCtx) -> Result<Value> {
        self.0.result(ctx)
    }
    fn grown(&self) -> Option<Grown<'_>> {
        self.0.grown()
    }
}

/// A user-defined aggregate: its transition function folds the rows into a state, its final
/// function makes the result (as advance_transition_function / finalize_aggregate).
pub fn user_accum(init: &AggInit) -> Result<Box<dyn Accum>> {
    let u = init
        .user
        .clone()
        .ok_or_else(|| crate::error::internal("user aggregate without functions"))?;
    Ok(Box::new(UserAccum {
        u,
        state: None,
        no_value: false,
        split: false,
    }))
}

struct UserAccum {
    u: Arc<UserAgg>,
    /// None until the first row.
    state: Option<Value>,
    /// Strict transition without an initial value: no row has given the state yet.
    no_value: bool,
    /// The state is a partial aggregation's, combined into the Finalize Aggregate's.
    split: bool,
}

impl UserAccum {
    fn initial(&self, ctx: &ExecCtx) -> Result<Value> {
        match &self.u.init {
            Some(e) => eval(e, &[], ctx),
            None => Ok(Value::Null),
        }
    }
}

impl Accum for UserAccum {
    fn add(&mut self, args: &[Value], ctx: &ExecCtx) -> Result<()> {
        if self.state.is_none() {
            self.state = Some(self.initial(ctx)?);
            self.no_value = self.u.init.is_none();
        }
        let st = self.state.as_mut().expect("state");
        if self.u.trans_strict {
            if args.iter().any(Value::is_null) {
                return Ok(());
            }
            if self.no_value {
                *st = args[0].clone();
                self.no_value = false;
                return Ok(());
            }
            if st.is_null() {
                return Ok(());
            }
        }
        let mut row = Vec::with_capacity(args.len() + 1);
        row.push(std::mem::replace(st, Value::Null));
        row.extend_from_slice(args);
        *st = eval(&self.u.trans, &row, ctx)?;
        Ok(())
    }
    fn user_state(&self) -> Option<(Option<Value>, bool)> {
        Some((self.state.clone(), self.no_value))
    }
    fn set_user_state(&mut self, state: (Option<Value>, bool)) {
        (self.state, self.no_value) = state;
    }
    fn split(&mut self) {
        self.split = self.u.combine.is_some();
    }
    fn result(&self, ctx: &ExecCtx) -> Result<Value> {
        let mut st = match &self.state {
            Some(v) => v.clone(),
            None => self.initial(ctx)?,
        };
        // A Finalize Aggregate: its own state (the initial value) combined with the
        // partial aggregation's (advance_combine_function: a strict combine function
        // skips a NULL partial state, takes the first as the state when there is no
        // initial value, and keeps a state that became NULL).
        if self.split
            && let Some((combine, strict)) = &self.u.combine
        {
            let partial = st;
            let mut fin = self.initial(ctx)?;
            if !*strict {
                fin = eval(combine, &[fin, partial], ctx)?;
            } else if !partial.is_null() {
                if self.u.init.is_none() {
                    fin = partial;
                } else if !fin.is_null() {
                    fin = eval(combine, &[fin, partial], ctx)?;
                }
            }
            st = fin;
        }
        match &self.u.final_ {
            Some(_) if self.u.final_strict && st.is_null() => Ok(Value::Null),
            Some(f) => eval(f, &[st], ctx),
            None => Ok(st),
        }
    }
}

// ── per-group state ──

/// How many of a hashed aggregation's first rows are tried against the last row's group
/// before the try is kept or given up (`AggNode::run`'s `last`).
const LAST_TRIED: u32 = 1024;

/// One aggregate's state within a group: DISTINCT / ORDER BY inputs are buffered.
pub struct AggState {
    acc: Box<dyn Accum>,
    /// What only aggregates with DISTINCT / ORDER BY, ordered-set and hypothetical-set ones
    /// keep: none for the others (a grouping keeps 24 bytes a state, with many groups).
    extra: Option<Box<AggExtra>>,
}

#[derive(Default)]
struct AggExtra {
    buffered: Option<Buffered>,
    /// A hypothetical-set aggregate's hypothetical row.
    hypothetical: Vec<Value>,
    /// The input arrives sorted for this aggregate (its DISTINCT / ORDER BY): rows go to
    /// the transition function as they come (DISTINCT: the last one fed, to skip repeats).
    presorted: Option<Option<Vec<Value>>>,
    /// A DISTINCT aggregate whose result doesn't depend on its rows' order (`hash_distinct`):
    /// the values fed so far, each fed once, as they come.
    seen: Option<super::fasthash::HashSet<Value>>,
}

/// An aggregate's input rows kept for its DISTINCT / ORDER BY or ordered set until the group
/// ends.
enum Buffered {
    /// Each row's arguments and sort keys (DISTINCT alone, hypothetical-set aggregates).
    Rows(Vec<(Vec<Value>, Vec<Value>)>),
    /// Sorted as nodeAgg's per-aggregate tuplesort sorts them, within work_mem (spilling
    /// past it). Made at the first row.
    Sort(Option<Box<SortBuf>>),
}

/// An aggregate's rows sorted for it: each its arguments, then the ORDER BY keys that aren't
/// one of them (as the aggregate's input target list has its columns; an ordered set's key is
/// its argument).
struct SortBuf {
    sort: super::extsort::ExtSort,
    /// Each ORDER BY key's column in the rows.
    keys: Vec<usize>,
    /// The keys appended to a row's arguments (those that aren't one of them).
    appended: usize,
    /// The rows whose first argument isn't NULL.
    nonnull: u64,
}

impl Buffered {
    /// The rows of `call` kept for it: sorted within work_mem when it has an ORDER BY to
    /// sort them by (the rows' order is then the sort's).
    fn of(call: &AggCall) -> Buffered {
        if call.def.kind != AggKind::Hypothetical && !call.order_by.is_empty() {
            Buffered::Sort(None)
        } else {
            Buffered::Rows(Vec::new())
        }
    }

    /// The sort of `call`'s rows.
    fn sort(call: &AggCall, ctx: &ExecCtx) -> SortBuf {
        use crate::sql::expr::Expr;
        let mut types: Vec<T> = call.args.iter().map(Expr::ty).collect();
        let cols: Vec<usize> = if call.def.kind == AggKind::OrderedSet {
            vec![0]
        } else {
            call.order_by
                .iter()
                .map(|k| match call.args.iter().position(|a| a.same_as(&k.expr)) {
                    Some(i) => i,
                    None => {
                        types.push(k.expr.ty());
                        types.len() - 1
                    }
                })
                .collect()
        };
        let keys: Vec<SortKey> =
            call.order_by.iter().zip(&cols).map(|(k, &c)| SortKey { expr: Expr::Col(c, types[c].clone()), ..k.clone() }).collect();
        let appended = types.len() - call.args.len();
        SortBuf { sort: super::extsort::ExtSort::new(&keys, types, None, None, false, ctx), keys: cols, appended, nonnull: 0 }
    }
}

impl AggState {
    fn extra(&mut self) -> &mut AggExtra {
        self.extra.get_or_insert_with(Default::default)
    }

    /// Fed as its input comes, sorted for it (`AggExtra::presorted`).
    fn set_presorted(&mut self) {
        let x = self.extra();
        x.buffered = None;
        x.presorted = Some(None);
    }
}

/// Whether the input can't be sorted for the DISTINCT / ORDER BY aggregate `a`: an argument
/// or a key that is volatile would be computed for the sort and again for the aggregate, two
/// values (make_pathkeys_for_groupagg leaves such an aggregate to sort its own values).
fn volatile_keys(a: &AggCall) -> bool {
    a.args.iter().chain(a.order_by.iter().map(|k| &k.expr)).any(crate::sql::expr::Expr::is_volatile)
}

/// Whether DISTINCT aggregate `a` can skip the sort Postgres does for it: its result is the
/// same in any order (counts, exact sums and averages) and its argument's equality is the
/// values' own (`Value`'s, which their hash agrees with: no collation that isn't
/// deterministic, no bpchar padding, scalar types).
pub fn hash_distinct(a: &AggCall) -> bool {
    use crate::types::DataType as D;
    if !a.distinct || !a.order_by.is_empty() || a.user.is_some() || a.args.len() != 1 || a.def.kind.is_ordered() {
        return false;
    }
    if matches!(&a.args[0], crate::sql::expr::Expr::Collate(..)) {
        return false;
    }
    let exact = |t: &D| matches!(t, D::Int2 | D::Int4 | D::Int8 | D::Numeric(_));
    let Some(t) = a.arg_types.first() else { return false };
    match a.def.sig.name {
        "count" => {
            exact(t)
                || matches!(
                    t,
                    D::Float4 | D::Float8 | D::Date | D::Timestamp(_) | D::Timestamptz(_) | D::Bool | D::Uuid | D::Oid
                )
                || matches!(t, D::Text | D::Varchar(_))
        }
        "sum" | "avg" => exact(t),
        _ => false,
    }
}

/// Aggregates that share another's transition state (`find_compatible_trans`): the same
/// user-defined transition function, initial value and inputs. `share[i] = Some(j)`: i
/// takes j's state.
/// (With DISTINCT / ORDER BY only the presorted aggregate's state is there to share.)
pub fn shared_states(aggs: &[AggCall], presorted: Option<usize>) -> Vec<Option<usize>> {
    shared_with(aggs, |j| presorted == Some(j))
}

/// `shared_states` where the aggregates `presorted` says are fed presorted (several: a sorted
/// stream's, `pg_presorted`).
#[inline(always)]
fn shared_with(aggs: &[AggCall], presorted: impl Fn(usize) -> bool) -> Vec<Option<usize>> {
    let mut share: Vec<Option<usize>> = vec![None; aggs.len()];
    for i in 0..aggs.len() {
        let a = &aggs[i];
        let Some(ua) = a.user.as_ref().filter(|u| !u.internal) else { continue };
        if a.def.kind.is_ordered() {
            continue;
        }
        let sorted = a.distinct || !a.order_by.is_empty();
        share[i] = (0..i).find(|&j| {
            let b = &aggs[j];
            share[j].is_none()
                && (!sorted || presorted(j))
                && b.distinct == a.distinct
                && format!("{:?}", b.order_by) == format!("{:?}", a.order_by)
                && b.user.as_ref().is_some_and(|ub| {
                    ub.trans.same_as(&ua.trans)
                        && ub.trans_strict == ua.trans_strict
                        && format!("{:?}", ub.init) == format!("{:?}", ua.init)
                })
                && b.args.len() == a.args.len()
                && b.args.iter().zip(&a.args).all(|(x, y)| x.same_as(y))
                && match (&a.filter, &b.filter) {
                    (None, None) => true,
                    (Some(x), Some(y)) => x.same_as(y),
                    _ => false,
                }
        });
    }
    share
}

/// Give the sharing aggregates their state before the group's results are made.
pub fn copy_shared(share: &[Option<usize>], states: &mut [AggState]) {
    for (i, s) in share.iter().enumerate() {
        if let Some(j) = *s
            && let Some(st) = states[j].acc.user_state()
        {
            states[i].acc.set_user_state(st);
        }
    }
}

pub fn new_state(call: &AggCall, direct: Vec<Value>) -> Result<AggState> {
    let hypothetical = if call.def.kind == AggKind::Hypothetical {
        direct.clone()
    } else {
        Vec::new()
    };
    let init = AggInit {
        arg_types: &call.arg_types,
        ret: &call.ty,
        direct,
        lt: call.cmp.clone(),
        user: call.user.clone(),
    };
    let acc = match call.def.kind == AggKind::OrderedSet && call.def.sig.name == "mode" {
        true => Box::new(Mode { key: call.order_by.first().cloned(), ..Mode::default() }),
        false => (call.def.make)(&init)?,
    };
    let buffered = if call.distinct || !call.order_by.is_empty() || call.def.kind.is_ordered() {
        Some(Buffered::of(call))
    } else {
        None
    };
    let seen = hash_distinct(call).then(Default::default);
    let extra = (buffered.is_some() || seen.is_some() || !hypothetical.is_empty()).then(|| {
        Box::new(AggExtra {
            buffered: if seen.is_some() { None } else { buffered },
            hypothetical,
            presorted: None,
            seen,
        })
    });
    Ok(AggState { acc, extra })
}

/// The aggregates of a HashAggregate whose state the table's memory follows as the rows
/// come (`feed_held`), by aggregate: one that keeps a by-reference value of its input (min,
/// max: `agg_held_values`, Some(whether the value comes packed)), or one whose state is a
/// state that grows (`Accum::grown`: a plain string_agg, json_agg or array_agg of scalars;
/// None inside).
fn followed(aggs: &[AggCall]) -> Vec<Option<Option<bool>>> {
    let held = crate::sql::paths::parallel::agg_held_values(aggs);
    aggs.iter()
        .zip(held)
        .map(|(a, h)| match h {
            Some(packed) => Some(Some(packed)),
            None if a.user.is_none()
                && !a.distinct
                && a.order_by.is_empty()
                && (matches!(a.def.sig.name, "string_agg" | "json_agg" | "json_agg_strict")
                    || (a.def.sig.name == "array_agg" && a.arg_types.first().is_some_and(|t| !t.is_array()))) =>
            {
                Some(None)
            }
            None => None,
        })
        .collect()
}

/// Feed one input row to an aggregate.
/// A row fed to group `gi`'s states in a HashAggregate with `held` aggregates (`followed`:
/// the aggregate, and whether its values come packed, or None for a state that grows): a
/// value one of them keeps, or a step of its buffer's growth, is told to the table's memory
/// (`lens`: every group's values' bytes, or its buffer's room).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn feed_held(
    aggs: &[AggCall],
    states: &mut [AggState],
    share: &[Option<usize>],
    held: &[(usize, Option<bool>)],
    lens: &mut Vec<u32>,
    gi: usize,
    row: &[Value],
    mem: &mut super::workmem::HashAggMem,
    ctx: &ExecCtx,
) -> Result<()> {
    if lens.len() < (gi + 1) * held.len() {
        lens.resize((gi + 1) * held.len(), 0);
    }
    let mut h = 0;
    for (i, ((a, st), sh)) in aggs.iter().zip(states.iter_mut()).zip(share).enumerate() {
        if sh.is_some() {
            continue;
        }
        if held.get(h).is_none_or(|x| x.0 != i) {
            feed(a, st, row, ctx)?;
            continue;
        }
        let Some(packed) = held[h].1 else {
            // (A StringInfo: makeStringInfo's struct and its first 1024 bytes when the
            // group's first value comes, then enlargeStringInfo's repalloc at each
            // doubling: the larger chunk taken, the smaller freed.)
            feed(a, st, row, ctx)?;
            let slot = &mut lens[gi * held.len() + h];
            match st.acc.grown() {
                Some(Grown::Room(room, state)) => {
                    if *slot == 0 {
                        if state > 0 {
                            mem.swap(None, state);
                        }
                        mem.swap(None, 24);
                        mem.swap(None, 1024);
                        *slot = 1024;
                    }
                    if room != *slot as i64 {
                        mem.swap(Some(*slot as i64), room);
                        *slot = room.min(u32::MAX as i64) as u32;
                    }
                }
                // (initArrayResult in the aggregate's context: the ArrayBuildState, 8
                // Datums and 8 flags; accumArrayResult doubles both arrays when they are
                // full, and copies a by-reference element, a varlena with a 4-byte header.)
                Some(Grown::Elems(n, last)) if n != *slot => {
                    let room = |n: u32| (n.max(1) as u64).next_power_of_two().max(8) as i64;
                    if *slot == 0 {
                        mem.swap(None, 48);
                        mem.swap(None, 64);
                        mem.swap(None, 8);
                    }
                    let (old, new) = (room(*slot), room(n));
                    if new != old {
                        mem.swap(Some(8 * old), 8 * new);
                        mem.swap(Some(old), new);
                    }
                    if let Some(v) = last
                        && let Some(t) = a.arg_types.first().filter(|t| !t.by_value())
                    {
                        mem.swap(None, super::workmem::datum_len(v, t, false, ctx));
                    }
                    *slot = n;
                }
                _ => {}
            }
            h += 1;
            continue;
        };
        let before = st.acc.held().map(|(n, _)| n);
        feed(a, st, row, ctx)?;
        if let Some((n, v)) = st.acc.held()
            && before != Some(n)
        {
            let len = super::workmem::datum_len(v, &a.arg_types[0], packed, ctx);
            let slot = &mut lens[gi * held.len() + h];
            mem.swap((*slot != 0).then_some(*slot as i64), len);
            *slot = len as u32;
        }
        h += 1;
    }
    Ok(())
}

pub fn feed(call: &AggCall, st: &mut AggState, row: &[Value], ctx: &ExecCtx) -> Result<()> {
    if let Some(f) = &call.filter
        && !crate::sql::expr::eval_true(f, row, ctx)?
    {
        return Ok(());
    }
    let Some(x) = st.extra.as_deref_mut() else {
        // (One argument straight to the transition: no vector per row; a column not even
        // copied.)
        if call.args.len() == 1 {
            if let crate::sql::expr::Expr::Col(i, _) = &call.args[0]
                && let Some(v) = row.get(*i)
            {
                if call.def.skip_nulls && v.is_null() {
                    return Ok(());
                }
                return st.acc.add(std::slice::from_ref(v), ctx);
            }
            // (numeric's sum of a computed number: its exact value added, none made.)
            if call.def.skip_nulls
                && let Some(sum) = st.acc.sum_num()
                && let Some(n) = super::kernel::expr_num(&call.args[0], row)
            {
                if let Some((v, scale)) = n {
                    sum.add_wide(v, scale);
                }
                return Ok(());
            }
            let v = eval(&call.args[0], row, ctx)?;
            if call.def.skip_nulls && v.is_null() {
                return Ok(());
            }
            return st.acc.add(std::slice::from_ref(&v), ctx);
        }
        let args = eval_all(&call.args, row, ctx)?;
        if call.def.skip_nulls && args.iter().any(Value::is_null) {
            return Ok(());
        }
        return st.acc.add(&args, ctx);
    };
    if let Some(seen) = &mut x.seen {
        let v = eval(&call.args[0], row, ctx)?;
        // (One lookup a row: the value goes into the set, and is fed when it was not there.
        // A failing transition ends the statement, so the set's state then doesn't show.)
        if (call.def.skip_nulls && v.is_null()) || !seen.insert(v.clone()) {
            return Ok(());
        }
        return st.acc.add(std::slice::from_ref(&v), ctx);
    }
    // (One argument straight to the transition: no vector per row; a column not even
    // copied.)
    if call.args.len() == 1 && x.presorted.is_none() && x.buffered.is_none() {
        if let crate::sql::expr::Expr::Col(i, _) = &call.args[0]
            && let Some(v) = row.get(*i)
        {
            if call.def.skip_nulls && v.is_null() {
                return Ok(());
            }
            return st.acc.add(std::slice::from_ref(v), ctx);
        }
        let v = eval(&call.args[0], row, ctx)?;
        if call.def.skip_nulls && v.is_null() {
            return Ok(());
        }
        return st.acc.add(std::slice::from_ref(&v), ctx);
    }
    // A presorted bare column has one value to compare with the last
    // value fed. Only bpchar, composites and COLLATE keys can need
    // normalization (nondeterministic_keys). Keep those on the general path.
    if let Some(last) = &mut x.presorted
        && let [crate::sql::expr::Expr::Col(i, ty)] = call.args.as_slice()
        && !matches!(ty, T::Bpchar(_)) && !ty.may_sort_by_class()
        && let Some(v) = row.get(*i)
    {
        if call.def.skip_nulls && v.is_null() {
            return Ok(());
        }
        if call.distinct {
            match last {
                Some(prev) if prev[0].cmp_total(v) == Ordering::Equal => return Ok(()),
                Some(prev) => prev[0] = v.clone(),
                None => *last = Some(vec![v.clone()]),
            }
        }
        return st.acc.add(std::slice::from_ref(v), ctx);
    }
    // (A sorted aggregate's row is its arguments then the keys that aren't one of them: made
    // with room for both, it never grows.)
    let room = match &x.buffered {
        Some(Buffered::Sort(Some(b))) => b.appended,
        _ => 0,
    };
    let mut args = Vec::with_capacity(call.args.len() + room);
    for e in &call.args {
        args.push(eval(e, row, ctx)?);
    }
    if call.def.skip_nulls && args.iter().any(Value::is_null) {
        return Ok(());
    }
    if let Some(last) = &mut x.presorted {
        if call.distinct {
            let colls = nondeterministic_keys(&call.args, ctx);
            if let Some(l) = last
                && cmp_rows(&group_key(l, &colls), &group_key(&args, &colls)) == Ordering::Equal
            {
                return Ok(());
            }
            *last = Some(args.clone());
        }
        return st.acc.add(&args, ctx);
    }
    match &mut x.buffered {
        Some(Buffered::Sort(buf)) => {
            let b = buf.get_or_insert_with(|| Box::new(Buffered::sort(call, ctx)));
            let mut r = args;
            let n = r.len();
            // (The first row's room, made before the sort was.)
            r.reserve_exact(b.appended);
            for (k, &c) in call.order_by.iter().zip(&b.keys) {
                if c >= n {
                    r.push(eval(&k.expr, row, ctx)?);
                }
            }
            b.nonnull += u64::from(!r[0].is_null());
            b.sort.put(r, None, ctx)
        }
        Some(Buffered::Rows(buf)) => {
            let keys = if call.def.kind.is_ordered() {
                args.clone()
            } else {
                super::nodes::key_values(&call.order_by, row, ctx)?
            };
            buf.push((args, keys));
            Ok(())
        }
        None => st.acc.add(&args, ctx),
    }
}

pub fn compare_keys(a: &[Value], b: &[Value], keys: &[SortKey], ctx: &ExecCtx) -> Result<Ordering> {
    for (i, k) in keys.iter().enumerate() {
        let o = super::nodes::compare_values(&a[i], &b[i], k, ctx)?;
        if o != Ordering::Equal {
            return Ok(o);
        }
    }
    Ok(Ordering::Equal)
}

/// rank / dense_rank / percent_rank / cume_dist of the hypothetical row among `rows`.
fn hypothetical(
    call: &AggCall,
    rows: &[(Vec<Value>, Vec<Value>)],
    hyp: &[Value],
    ctx: &ExecCtx,
) -> Result<Value> {
    let mut before = Vec::new();
    let mut peers = 0usize;
    for (r, _) in rows {
        match compare_keys(r, hyp, &call.order_by, ctx)? {
            Ordering::Less => before.push(r),
            Ordering::Equal => peers += 1,
            Ordering::Greater => {}
        }
    }
    let n = rows.len();
    Ok(match call.def.sig.name {
        "rank" => Value::Int8(before.len() as i64 + 1),
        "dense_rank" => {
            let mut err = None;
            before.sort_by(|a, b| {
                compare_keys(a, b, &call.order_by, ctx).unwrap_or_else(|e| {
                    err = Some(e);
                    Ordering::Equal
                })
            });
            if let Some(e) = err {
                return Err(e);
            }
            let mut groups = 0;
            for (i, r) in before.iter().enumerate() {
                if i == 0 || compare_keys(before[i - 1], r, &call.order_by, ctx)? != Ordering::Equal
                {
                    groups += 1;
                }
            }
            Value::Int8(groups + 1)
        }
        "percent_rank" => Value::Float8(if n == 0 {
            0.0
        } else {
            before.len() as f64 / n as f64
        }),
        _ => Value::Float8((before.len() + peers + 1) as f64 / (n + 1) as f64),
    })
}

pub fn finish(call: &AggCall, mut st: AggState, ctx: &ExecCtx) -> Result<Value> {
    if call.def.kind == AggKind::Hypothetical {
        let x = st.extra();
        let rows = match &x.buffered {
            Some(Buffered::Rows(r)) => &r[..],
            _ => &[],
        };
        return hypothetical(call, rows, &x.hypothetical, ctx);
    }
    match st.extra.as_mut().and_then(|x| x.buffered.take()) {
        Some(Buffered::Sort(buf)) => {
            if let Some(b) = buf {
                let SortBuf { sort, keys: kcols, nonnull, .. } = *b;
                let (mut rows, _, _) = sort.finish(ctx)?;
                let n = call.args.len();
                if call.def.kind == AggKind::OrderedSet {
                    st.acc.sorted_count(nonnull);
                }
                let mut distinct = call.distinct.then(|| Distinct::new(&call.args, ctx));
                // (When every argument is an ORDER BY key, equal arguments come in one run of
                // equal keys: only the run's are kept to compare with.)
                let runs = distinct.is_some()
                    && call.def.kind == AggKind::Normal
                    && call.args.iter().all(|a| call.order_by.iter().any(|k| k.expr.same_as(a)));
                let mut prev: Option<Vec<Value>> = None;
                while let Some(mut r) = rows.next(ctx)? {
                    let keys: Vec<Value> = if runs { kcols.iter().map(|&c| r[c].clone()).collect() } else { Vec::new() };
                    r.truncate(n);
                    match &mut distinct {
                        Some(d) => {
                            if runs {
                                if prev.as_ref().is_some_and(|p| compare_keys(p, &keys, &call.order_by, ctx).ok() != Some(Ordering::Equal)) {
                                    d.new_run();
                                }
                                prev = Some(keys);
                            }
                            d.feed(r, &mut *st.acc, ctx)?
                        }
                        None => st.acc.add(&r, ctx)?,
                    }
                }
            }
            return st.acc.result(ctx);
        }
        Some(Buffered::Rows(buf)) => finish_rows(call, &mut st, buf, ctx)?,
        None => {}
    }
    st.acc.result(ctx)
}

/// A DISTINCT aggregate's arguments fed once each (the first of equal ones), in the order
/// they come: equal under the arguments' collations.
struct Distinct {
    colls: Vec<Option<KeyNorm>>,
    sorts: Vec<Option<Arc<crate::types::collation::Collation>>>,
    /// The values seen, as grouping keys (`group_key`): equal ones are the same then.
    seen: super::fasthash::HashSet<Vec<Value>>,
}

impl Distinct {
    fn new(args: &[crate::sql::expr::Expr], ctx: &ExecCtx) -> Distinct {
        let colls = nondeterministic_keys(args, ctx);
        Distinct { sorts: sort_collations(args, ctx), colls, seen: Default::default() }
    }

    /// The order (and equality) of two argument lists.
    fn cmp(&self, a: &[Value], b: &[Value]) -> Ordering {
        let (colls, sorts) = (&self.colls, &self.sorts);
        if colls.iter().all(Option::is_none) && sorts.iter().all(Option::is_none) {
            return cmp_rows(a, b);
        }
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            let o = match (sorts.get(i).and_then(Option::as_ref), x.is_null() || y.is_null()) {
                (Some(c), false) => crate::types::collation::cmp_values(c, x, y),
                _ => cmp_rows(
                    &group_key(std::slice::from_ref(x), &colls[i.min(colls.len())..]),
                    &group_key(std::slice::from_ref(y), &colls[i.min(colls.len())..]),
                ),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    }

    /// The arguments seen so far can't come again.
    fn new_run(&mut self) {
        self.seen.clear();
    }

    fn feed(&mut self, args: Vec<Value>, acc: &mut dyn Accum, ctx: &ExecCtx) -> Result<()> {
        if self.colls.iter().all(Option::is_none) {
            if !self.seen.contains(&args) {
                acc.add(&args, ctx)?;
                self.seen.insert(args);
            }
        } else if self.seen.insert(group_key(&args, &self.colls)) {
            acc.add(&args, ctx)?;
        }
        Ok(())
    }
}

/// An aggregate's rows kept in memory (`Buffered::Rows`) sorted for it and fed.
fn finish_rows(call: &AggCall, st: &mut AggState, mut buf: Vec<(Vec<Value>, Vec<Value>)>, ctx: &ExecCtx) -> Result<()> {
    // (Sorted as Postgres's tuplesort does: equal keys in its quicksort's order.)
    if call.def.kind == AggKind::OrderedSet {
        let key = call.order_by.first().cloned();
        let mut f = |a: &(Vec<Value>, Vec<Value>), b: &(Vec<Value>, Vec<Value>)| match &key {
            Some(k) => super::nodes::compare_values(&a.0[0], &b.0[0], k, ctx),
            None => Ok(a.0[0].cmp_total(&b.0[0])),
        };
        let mut cmp = super::pgsort::Cmp::new(&mut f);
        super::pgsort::pg_qsort(&mut buf, &mut cmp);
        if let Some(e) = cmp.err {
            return Err(e);
        }
    } else if !call.order_by.is_empty() {
        let mut f = |a: &(Vec<Value>, Vec<Value>), b: &(Vec<Value>, Vec<Value>)| {
            compare_keys(&a.1, &b.1, &call.order_by, ctx)
        };
        let mut cmp = super::pgsort::Cmp::new(&mut f);
        super::pgsort::pg_qsort(&mut buf, &mut cmp);
        if let Some(e) = cmp.err {
            return Err(e);
        }
    }
    if call.distinct {
        // (Arguments under a collation that doesn't sort by bytes sort in its order.)
        let mut d = Distinct::new(&call.args, ctx);
        if call.order_by.is_empty() {
            let mut f = |a: &(Vec<Value>, Vec<Value>), b: &(Vec<Value>, Vec<Value>)| Ok(d.cmp(&a.0, &b.0));
            let mut c = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut buf, &mut c);
        }
        for (args, _) in buf {
            d.feed(args, &mut *st.acc, ctx)?;
        }
    } else {
        for (args, _) in buf {
            st.acc.add(&args, ctx)?;
        }
    }
    Ok(())
}

pub fn cmp_rows(a: &[Value], b: &[Value]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = x.cmp_total(y);
        if o != Ordering::Equal {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// A scan's batch (`Node::next_flat`: `len` values, `width` a row) is of the `asked` columns
/// the aggregation's expressions were made over (`NarrowIn`). The scan said so before its
/// first row; a batch of any other width, the table's say, would be read at the wrong places
/// and give wrong values with no error, so it is one here.
fn flat_batch_fits(len: usize, width: usize, asked: usize) -> Result<()> {
    match width == asked && width != 0 && len.is_multiple_of(width) {
        true => Ok(()),
        false => Err(crate::error::internal(format!(
            "a scan's batch of {len} values, {width} a row, isn't of the {asked} columns the aggregation asked for"
        ))),
    }
}

// ── the grouping node ──

/// An aggregation's input made of the columns it reads alone (a sequential scan's rows from
/// its chunks, `Computed::proj`): the grouping keys and the aggregates over such rows.
struct NarrowIn {
    /// The columns, ascending.
    cols: Box<[u32]>,
    groups: Vec<crate::sql::expr::Expr>,
    aggs: Vec<AggCall>,
    /// `arith_kernels` of `groups`.
    kernels: Option<Box<[Option<super::kernel::K>]>>,
}

/// The tuple of the Sort PostgreSQL's plan has below a grouping (`AggNode::sort_tuple`), as
/// expressions over the input's row and over a row of the columns the sort holds.
pub(super) type SortTuple = (Vec<crate::sql::expr::Expr>, Vec<crate::sql::expr::Expr>);

pub struct AggNode {
    input: Option<BoxNode>,
    groups: Vec<crate::sql::expr::Expr>,
    sets: Option<Vec<Vec<usize>>>,
    aggs: Vec<AggCall>,
    out: std::vec::IntoIter<Row>,
    /// The plan node (its estimated group count sizes the hash table).
    plan: Option<Arc<crate::sql::plan::Plan>>,
    /// Planned as a Finalize Aggregate over partial ones (decided at the first group).
    split: std::cell::OnceCell<bool>,
    /// The caller consumes every group, even when the grouping streams.
    whole: bool,
    /// Running as a GroupAggregate over its input's order (`Stream`).
    stream: Option<Box<Stream>>,
    /// The input a run of a plain aggregation read, for a rescan (ExecReScanAgg) to read
    /// again.
    spent: Option<BoxNode>,
    /// `partial_run` refused this node's input (`partial_run`).
    no_parts: std::cell::Cell<bool>,
    /// The grouping keys that are arithmetic over the row, as kernels (`nodes::arith_kernels`),
    /// made at the first run and kept for the next ones (a correlated SubPlan's).
    key_kernels: std::cell::OnceCell<Option<Box<[Option<super::kernel::K>]>>>,
    /// Whether its input was offered to `nodes::whole_scan` (once: the node it gave stays).
    whole_tried: std::cell::Cell<bool>,
    /// The columns its keys and aggregates read (None: not known, some expression reads
    /// the row whole), and those expressions over rows of just these (`NarrowIn`), each
    /// made once and kept for the next runs: a correlated SubPlan's aggregate runs
    /// thousands of times (TPC-H q20: 8,332; made anew each run, +3.5% of the query).
    read_cols: std::cell::OnceCell<Option<Box<[u32]>>>,
    narrow_in: std::cell::OnceCell<Option<std::rc::Rc<NarrowIn>>>,
    /// By column of the input: the "less than" a sort on it orders by (`coll_lt`), found
    /// once and kept for the next runs (`lt_of`). Found at every run, a correlated SubPlan's
    /// grouping with an ordered aggregate took 1,200 instructions a run more (+2.5%).
    col_lts: std::cell::RefCell<Vec<(usize, Option<Arc<FuncDef>>)>>,
    /// The plan the node's input and expressions are of when they aren't `plan`'s: the same
    /// Aggregate over a projection of the outputs it reads alone (`nodes::narrow_agg`). `plan`
    /// stays for the estimates (its input's width, as PostgreSQL's planner has it).
    narrow: Option<Arc<crate::sql::plan::Plan>>,
}

impl AggNode {
    pub fn new(
        input: BoxNode,
        groups: Vec<crate::sql::expr::Expr>,
        sets: Option<Vec<Vec<usize>>>,
        aggs: Vec<AggCall>,
    ) -> Self {
        AggNode {
            input: Some(input),
            groups,
            sets,
            aggs,
            out: Vec::new().into_iter(),
            plan: None,
            split: std::cell::OnceCell::new(),
            whole: false,
            stream: None,
            spent: None,
            no_parts: std::cell::Cell::new(false),
            key_kernels: std::cell::OnceCell::new(),
            whole_tried: std::cell::Cell::new(false),
            read_cols: std::cell::OnceCell::new(),
            narrow_in: std::cell::OnceCell::new(),
            col_lts: Default::default(),
            narrow: None,
        }
    }

    /// Whether the plan splits the aggregation into partial ones (in the workers) and a
    /// Finalize Aggregate combining their states, as EXPLAIN shows it: asked only when a
    /// user-defined aggregate's combine function could tell (a built-in's combining one
    /// partial state gives the serial result).
    fn split(&self, ctx: &ExecCtx) -> bool {
        *self.split.get_or_init(|| {
            self.aggs.iter().any(|a| a.user.as_ref().is_some_and(|u| u.combine.is_some()))
                && self.sets.is_none()
                && self.plan.as_ref().is_some_and(|p| super::pghash::agg_split(p, ctx))
        })
    }

    /// The keys that group nothing more (EXPLAIN's redundant keys), per key.
    fn redundant_keys(&self, ctx: &ExecCtx) -> Vec<bool> {
        let n = self.groups.len();
        match &self.plan {
            Some(p) if n >= 2 && matches!(&**p, crate::sql::plan::Plan::Agg { groups, .. } if groups.len() == n) => {
                let r = super::pghash::redundant_keys(p, ctx);
                if r.len() == n { r.to_vec() } else { vec![false; n] }
            }
            _ => vec![false; n],
        }
    }

    /// The plan node this runs (for the order its groups come out in).
    pub fn planned(mut self, plan: Arc<crate::sql::plan::Plan>) -> Self {
        self.plan = Some(plan);
        self
    }

    /// Its input and expressions are `narrow`'s (`nodes::narrow_agg`): a rescan opens that
    /// input again, and sorts of it take its columns' types.
    pub fn narrowed(mut self, narrow: Arc<crate::sql::plan::Plan>) -> Self {
        self.narrow = Some(narrow);
        self
    }

    /// The types of the input's columns as the node reads them: `narrow`'s input's, else
    /// `plan_in`'s (the plan's input).
    fn input_types(&self, plan_in: &crate::sql::plan::Plan) -> Vec<crate::types::DataType> {
        match self.narrow.as_deref() {
            Some(crate::sql::plan::Plan::Agg { input, .. }) => crate::sql::paths::analyzejoins::col_types(input),
            _ => crate::sql::paths::analyzejoins::col_types(plan_in),
        }
    }

    /// The order groups come out in: a GroupAggregate's (the input sorted by the group
    /// keys, as for aggregates with DISTINCT / ORDER BY) or a HashAggregate's table's.
    /// Whether `group_order` puts the groups in the hash table's order (`GroupOrder`):
    /// not when they come sorted.
    fn hash_ordered(&self, ctx: &ExecCtx) -> bool {
        if self.aggs.iter().any(|a| a.distinct || !a.order_by.is_empty()) {
            return false;
        }
        match &self.plan {
            Some(plan) => super::pghash::agg_estimate(plan, ctx).sorted.is_none(),
            None => false,
        }
    }

    /// The plan of the input the node's expressions read (`narrow`'s, else the plan's).
    fn below(&self) -> Option<Arc<crate::sql::plan::Plan>> {
        match self.narrow.as_deref().or(self.plan.as_deref()) {
            Some(crate::sql::plan::Plan::Agg { input, .. }) => Some(input.clone()),
            _ => None,
        }
    }

    /// `coll_lt` of `e` over the node's input: a column's kept from the first time it is
    /// asked (a column whose type neither collates nor has an order of its own has none, unasked).
    #[inline(never)]
    fn lt_of(&self, e: &crate::sql::expr::Expr, ctx: &ExecCtx) -> Option<Arc<FuncDef>> {
        let crate::sql::expr::Expr::Col(j, t) = e else {
            return coll_lt(e, self.below().as_deref(), ctx);
        };
        if !t.collatable() && !t.may_sort_by_class() {
            return None;
        }
        if let Some((_, lt)) = self.col_lts.borrow().iter().find(|(c, _)| c == j) {
            return lt.clone();
        }
        let lt = coll_lt(e, self.below().as_deref(), ctx);
        self.col_lts.borrow_mut().push((*j, lt.clone()));
        lt
    }

    /// `group_sort_key` of grouping expression `g` of the node.
    #[inline(never)]
    fn group_key(&self, g: &crate::sql::expr::Expr, desc: bool, nulls_first: bool, ctx: &ExecCtx) -> SortKey {
        SortKey { expr: unmarked(g).clone(), desc, nulls_first, using: self.lt_of(g, ctx) }
    }

    /// Whether `k` is `group_key` of the node's grouping expression `g` (none made).
    fn is_group_key(&self, k: &SortKey, g: &crate::sql::expr::Expr, desc: bool, nulls_first: bool, ctx: &ExecCtx) -> bool {
        let name = |f: &Option<Arc<FuncDef>>| f.as_ref().map(|f| (f.name, f.coll.as_ref().map(|c| c.name.clone())));
        k.expr.same_as(unmarked(g)) && k.desc == desc && k.nulls_first == nulls_first && name(&k.using) == name(&self.lt_of(g, ctx))
    }

    /// `distinct_keys` of an aggregate's arguments over the node's input.
    #[inline(never)]
    fn distinct_keys(&self, args: &[crate::sql::expr::Expr], ctx: &ExecCtx) -> Vec<SortKey> {
        args.iter().map(|e| SortKey { expr: e.clone(), desc: false, nulls_first: false, using: self.lt_of(e, ctx) }).collect()
    }

    fn group_order(
        &self,
        keys: &[(Vec<Value>, Vec<AggState>)],
        hashed: &mut super::pghash::GroupOrder,
        ctx: &ExecCtx,
    ) -> Result<Vec<usize>> {
        let n = keys.len();
        if self.groups.is_empty() || n <= 1 {
            return Ok((0..n).collect());
        }
        let sorted = self
            .aggs
            .iter()
            .any(|a| a.distinct || !a.order_by.is_empty());
        if sorted {
            let sk: Vec<SortKey> = self
                .groups
                .iter()
                .enumerate()
                .map(|(i, g)| SortKey {
                    expr: crate::sql::expr::Expr::Col(i, g.ty()),
                    desc: false,
                    nulls_first: false,
                    using: self.lt_of(g, ctx),
                })
                .collect();
            // (By the keys' order-preserving bytes where every key encodes (`fastsort`, as a
            // Sort node's rows): the quicksort's order below, without `compare_values` for
            // each of its comparisons. No two groups are told the same: with keys that
            // compare equal the quicksort itself runs there, over the bytes.)
            if let Some(order) = super::fastsort::order_with(n, &sk, |i, k| &keys[i].0[k], |_, _| false, None) {
                return Ok(order);
            }
            let mut idx: Vec<usize> = (0..n).collect();
            let mut f = |a: &usize, b: &usize| -> Result<Ordering> {
                for (i, k) in sk.iter().enumerate() {
                    match super::nodes::compare_values(&keys[*a].0[i], &keys[*b].0[i], k, ctx)? {
                        Ordering::Equal => {}
                        o => return Ok(o),
                    }
                }
                Ok(Ordering::Equal)
            };
            let mut cmp = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut idx, &mut cmp);
            if let Some(e) = cmp.err {
                return Err(e);
            }
            return Ok(idx);
        }
        let Some(plan) = &self.plan else {
            return Ok((0..n).collect());
        };
        let e = super::pghash::agg_estimate(plan, ctx);
        if let Some(keys_sorted) = &e.sorted {
            // A GroupAggregate: its groups in the order its input is sorted on.
            let sk: Vec<(usize, SortKey)> = keys_sorted
                .iter()
                .filter(|(i, _, _)| *i < self.groups.len())
                .map(|&(i, desc, nulls_first)| {
                    (
                        i,
                        SortKey {
                            expr: crate::sql::expr::Expr::Col(i, self.groups[i].ty()),
                            desc,
                            nulls_first,
                            using: self.lt_of(&self.groups[i], ctx),
                        },
                    )
                })
                .collect();
            let mut idx: Vec<usize> = (0..n).collect();
            // (One integer key: the groups' keys are distinct numbers (and one NULL at most),
            // so the order sorting by their numbers gives is the only one.)
            if let [(0, k)] = &sk[..]
                && self.groups.len() == 1
                && let Some(nums) = keys
                    .iter()
                    .map(|(key, _)| match &key[0] {
                        Value::Null => Some(None),
                        v @ (Value::Int2(_) | Value::Int4(_) | Value::Int8(_)) => v.as_i64().map(Some),
                        _ => None,
                    })
                    .collect::<Option<Vec<Option<i64>>>>()
            {
                idx.sort_unstable_by(|&a, &b| match (nums[a], nums[b]) {
                    (Some(x), Some(y)) if k.desc => y.cmp(&x),
                    (Some(x), Some(y)) => x.cmp(&y),
                    (None, None) => Ordering::Equal,
                    (None, _) if k.nulls_first => Ordering::Less,
                    (None, _) => Ordering::Greater,
                    (_, None) if k.nulls_first => Ordering::Greater,
                    (_, None) => Ordering::Less,
                });
                return Ok(idx);
            }
            // (By the keys' order-preserving bytes where every key encodes (`fastsort`, as the
            // groups under a DISTINCT aggregate above and a Sort node's rows): the quicksort's
            // order below whenever no two groups' sort keys compare equal, and the quicksort
            // itself over the bytes where two do (the input sorted on some of the keys). TPC-H
            // q10's 40,162 groups by (c_custkey, n_name) cost 0.11 G through `compare_values`,
            // 2.5% of the query.)
            let by: Vec<SortKey> = sk.iter().map(|(_, k)| k.clone()).collect();
            if let Some(order) = super::fastsort::order_with(n, &by, |g, k| &keys[g].0[sk[k].0], |_, _| false, None) {
                return Ok(order);
            }
            let mut f = |a: &usize, b: &usize| -> Result<Ordering> {
                for (i, k) in &sk {
                    match super::nodes::compare_values(&keys[*a].0[*i], &keys[*b].0[*i], k, ctx)? {
                        Ordering::Equal => {}
                        o => return Ok(o),
                    }
                }
                Ok(Ordering::Equal)
            };
            let mut cmp = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut idx, &mut cmp);
            if let Some(e) = cmp.err {
                return Err(e);
            }
            return Ok(idx);
        }
        Ok(hashed.order(self.table_buckets(ctx).unwrap_or(1)))
    }

    /// The planner's estimate of the groups.
    fn estimated_groups(&self, ctx: &ExecCtx) -> f64 {
        self.plan.as_ref().map_or(0.0, |p| super::pghash::agg_estimate(p, ctx).rows)
    }

    /// Before the input's first row, for an aggregation that reads every row in the input's
    /// order: a sequential scan reads its chunks on this thread (`nodes::read_in_chunks`),
    /// and where it can make its rows of the columns read alone (`Computed::proj`) the keys
    /// and aggregates are computed over such rows (Some). The scan's rows of every column
    /// cost a vector of the table's width each (decoded into, moved through `next`, freed):
    /// of the 100,000-group query's 2.24 G, 0.8 G.
    fn narrow_input(&self, input: &mut BoxNode, ctx: &ExecCtx) -> Result<Option<(std::rc::Rc<NarrowIn>, bool)>> {
        input.whole_in_order(ctx);
        // (Only over a plain sequential scan, the one input that makes such rows: asked of
        // anything else, an index scan's range of 100 rows, the columns below were found
        // and the question put for nothing, 300 instructions a run.)
        use crate::sql::plan::{Access, Plan};
        let seq = matches!(
            self.narrow.as_deref().or(self.plan.as_deref()),
            Some(Plan::Agg { input: p, .. })
                if matches!(&**p, Plan::Scan(s) if s.index.is_none() && s.filter.is_none() && s.limit.is_none() && matches!(s.access, Access::Seq | Access::Unplanned))
        );
        if !seq || ctx.instrumented() {
            input.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?;
            return Ok(None);
        }
        let exprs = || {
            self.groups.iter().chain(self.aggs.iter().flat_map(|a| {
                a.args.iter().chain(&a.direct).chain(a.filter.iter()).chain(a.order_by.iter().map(|k| &k.expr))
            }))
        };
        let cols = self.read_cols.get_or_init(|| {
            let mut need = Vec::new();
            for x in exprs() {
                if !super::need::mark(x, &mut need) {
                    return None;
                }
            }
            let cols: Box<[u32]> = (0..need.len()).filter(|&i| need[i]).map(|i| i as u32).collect();
            (!cols.is_empty()).then_some(cols)
        });
        let Some(cols) = cols.as_ref() else {
            input.compute_in_workers(super::Computed { whole: true, ..Default::default() }, ctx)?;
            return Ok(None);
        };
        let c = super::Computed { proj: Some(cols.clone()), whole: true, ..Default::default() };
        // (That many columns: those, or every column of the table when they are all of it,
        // which the expressions over the rows of those columns read as well.)
        match input.compute_in_workers(c, ctx)? {
            Some(w) if w == cols.len() => {}
            _ => return Ok(None),
        }
        let set = self.narrow_in.get_or_init(|| {
            let width = cols.last().map_or(0, |&c| c as usize + 1);
            let mut need = vec![false; width];
            for &c in cols.iter() {
                need[c as usize] = true;
            }
            let n = super::nodes::Narrow::keeping(&need);
            let groups = self.groups.iter().map(|g| n.expr(g)).collect::<Option<Vec<_>>>()?;
            let aggs = self
                .aggs
                .iter()
                .map(|a| {
                    let mut a = a.clone();
                    for x in a.args.iter_mut().chain(a.direct.iter_mut()).chain(a.filter.iter_mut()).chain(a.order_by.iter_mut().map(|k| &mut k.expr)) {
                        *x = n.expr(x)?;
                    }
                    Some(a)
                })
                .collect::<Option<Vec<_>>>()?;
            let kernels = super::nodes::arith_kernels(groups.iter());
            Some(std::rc::Rc::new(NarrowIn { cols: cols.clone(), groups, aggs, kernels }))
        });
        match set {
            Some(set) => Ok(Some((set.clone(), input.has_flat()))),
            // (The scan makes its rows of those columns, and some expression can't be read
            // over them: can't be, each column an expression reads is among them.)
            None => Err(crate::error::internal("an aggregation's expressions over the columns they read")),
        }
    }

    /// nodeAgg's spilling for this HashAggregate: its memory counted from the start, the
    /// limits from the planner's estimates (hash_agg_set_limits).
    fn hash_spill(&self, ctx: &ExecCtx) -> Option<super::hashspill::HashSpill> {
        let plan = self.plan.as_ref()?;
        let crate::sql::plan::Plan::Agg { input, .. } = &**plan else { return None };
        let e = super::pghash::agg_estimate(plan, ctx);
        let (num_trans, trans_space) = crate::sql::paths::parallel::agg_transitions(&self.aggs);
        let sizing = super::pghash::AggSizing {
            input_width: e.input_width,
            num_trans,
            trans_space,
            num_hashes: 1,
            total_groups: e.rows,
        };
        // (The states followed as the rows come aren't counted at a group's start.)
        let held: Vec<Option<bool>> = followed(&self.aggs).into_iter().map(|f| f.map(|p| p.unwrap_or(false))).collect();
        let mut mem = super::workmem::HashAggMem::new(
            super::workmem::work_mem(ctx),
            num_trans,
            crate::sql::paths::parallel::agg_state_chunks_but(&self.aggs, &held),
        );
        // (The columns the aggregation reads; a spilled row keeps only those.)
        let mut need = Vec::new();
        let mut all = false;
        for g in &self.groups {
            all |= !super::need::mark(g, &mut need);
        }
        for a in &self.aggs {
            for x in a.args.iter().chain(&a.direct).chain(a.filter.iter()).chain(a.order_by.iter().map(|k| &k.expr)) {
                all |= !super::need::mark(x, &mut need);
            }
        }
        let types = crate::sql::paths::analyzejoins::col_types(input);
        let need = if all { vec![true; types.len()] } else { need };
        // (The input's target list has the columns read.)
        mem.shape(need.iter().filter(|n| **n).count(), self.groups.len());
        Some(super::hashspill::HashSpill::new(mem, sizing.entry_size(), e.rows, super::pghash::hash_mem(ctx), need, types))
    }

    /// The bucket count PostgreSQL's hash table for this grouping is made with (its
    /// estimated groups in what hash_mem holds).
    fn table_buckets(&self, ctx: &ExecCtx) -> Option<u64> {
        let e = super::pghash::agg_estimate(self.plan.as_ref()?, ctx);
        let (num_trans, trans_space) = crate::sql::paths::parallel::agg_transitions(&self.aggs);
        let sizing = super::pghash::AggSizing {
            input_width: e.input_width,
            num_trans,
            trans_space,
            num_hashes: 1,
            total_groups: e.rows,
        };
        Some(sizing.nbuckets(e.rows, super::pghash::hash_mem(ctx)))
    }

    /// Whether the input's rows come aggregated in parts by a parallel scan (`partial`,
    /// through hash join probes in its workers, `pipe`): when the input is one that can and
    /// every key and aggregate can be: kernels for the keys and arguments, exact
    /// aggregates without DISTINCT, ORDER BY, FILTER or direct arguments.
    fn partial_run(
        &self, input: &mut BoxNode, colls: &[Option<KeyNorm>], seq: bool, streamed: bool,
        bitmap: bool, ctx: &ExecCtx,
    ) -> Result<bool> {
        // (Refused once, refused again: a rescanned input (a correlated SubPlan's, run per
        // outer row: TPC-H q20's 8,332 runs) is the node that refused, its scan started. The
        // keys and aggregates were compiled again for each run, 1.3% of q20.)
        if self.no_parts.get() {
            return Ok(false);
        }
        let r = self.partial_run_once(input, colls, seq, streamed, bitmap, ctx)?;
        self.no_parts.set(!r);
        Ok(r)
    }

    fn partial_run_once(
        &self, input: &mut BoxNode, colls: &[Option<KeyNorm>], seq: bool, streamed: bool,
        bitmap: bool, ctx: &ExecCtx,
    ) -> Result<bool> {
        use super::kernel::compile;
        if ctx.instrumented() || self.split(ctx) {
            return Ok(false);
        }
        // (Through a projection right below: its expressions put in for its columns, the
        // workers run the pipeline below it.)
        let proj: Option<Vec<crate::sql::expr::Expr>> = input.projection().map(<[_]>::to_vec);
        if let Some(p) = &proj
            && !projection_read_always(p, self.groups.iter().chain(self.aggs.iter().flat_map(|a| a.args.iter())))
        {
            return Ok(false);
        }
        let compile = |e: &crate::sql::expr::Expr| match &proj {
            None => compile(e),
            Some(p) => compile(&through_projection(e, p)?),
        };
        let Some(keys) = self.groups.iter().map(compile).collect::<Option<Vec<_>>>() else {
            return Ok(false);
        };
        // (Keys compared under a nondeterministic collation stay on the serial path; bpchar
        // keys group trimmed.)
        let trim: Vec<bool> = (0..keys.len())
            .map(|i| matches!(colls.get(i), Some(Some(KeyNorm::Bpchar(None)))))
            .collect();
        let mut aggs = Vec::with_capacity(self.aggs.len());
        for a in &self.aggs {
            if a.user.is_some()
                || a.distinct
                || !a.order_by.is_empty()
                || a.filter.is_some()
                || !a.direct.is_empty()
                || a.def.kind.is_ordered()
                || a.args.len() > 1
            {
                return Ok(false);
            }
            let Some(empty) = new_state(a, Vec::new())?.acc.partial() else {
                return Ok(false);
            };
            let arg = match a.args.first() {
                Some(e) => match compile(e) {
                    Some(k) => Some(k),
                    None => return Ok(false),
                },
                None => None,
            };
            aggs.push((arg, a.def.skip_nulls, empty));
        }
        let key_types: Vec<_> = self.groups.iter().map(|g| g.ty()).collect();
        // (A streamed grouping's groups come in its input's order: the parts' order.)
        let unordered = !seq && !streamed && self.parts_unordered(&aggs, ctx);
        let mut spec = super::partial::Spec::new(keys, trim, aggs, seq, unordered, &key_types);
        spec.whole_stream = streamed && self.whole;
        spec.total_sums = unordered
            && self.groups.is_empty()
            && self.aggs.iter().all(|a| {
                a.def.sig.name == "sum"
                    && matches!(a.arg_types.as_slice(), [T::Numeric(_)])
                    && match &proj {
                        Some(p) => through_projection(&a.args[0], p).is_some_and(|e| Self::total_sum(&e)),
                        None => Self::total_sum(&a.args[0]),
                    }
            });
        // A direct bitmap can be replayed if a group crosses the real
        // memory limit. Keep fallible expressions on the row path.
        if bitmap {
            if proj.is_some()
                || !matches!(key_types.as_slice(), [T::Int2 | T::Int4 | T::Int8])
                || !matches!(spec.keys.as_slice(), [super::kernel::K::Col(_)])
                || !spec.aggs.iter().zip(&self.aggs).all(|((arg, _, state), a)| match (arg, state) {
                    (None | Some(super::kernel::K::Col(_)), Partial::Count(_)) => true,
                    (Some(_), Partial::SumNum(_)) => Self::bounded_numeric(&a.args[0], 2),
                    _ => false,
                })
            {
                return Ok(false);
            }
            spec.bitmap_groups = true;
        }
        let spec = Arc::new(spec);
        Ok(match proj {
            Some(_) => input.pipeline_projected(spec, ctx)?,
            None => input.pipeline(Vec::new(), Some(spec), ctx)?,
        }
        .is_some())
    }

    /// Whether the parts of a parallel scan's rows may hold any of its rows, coming in any
    /// order (`Spec::unordered`): every aggregate exact whatever the rows' order (counts,
    /// integer and numeric sums and averages, and with no groups a min / max over a type
    /// whose equal values are identical: an integer, a date, a string in its bytes' order;
    /// no float, no min / max that keeps one of equal values that differ, a numeric's, a
    /// float's, a bpchar's), the groups' keys of types whose equal values are identical (no
    /// numeric, float or bpchar: the group would show its first row's), and the groups put
    /// out sorted on all their keys (a GroupAggregate's) or one group.
    fn parts_unordered(&self, aggs: &[(Option<super::kernel::K>, bool, super::partial::Partial)], ctx: &ExecCtx) -> bool {
        use super::partial::Partial as P;
        use crate::types::DataType as T;
        // (A min / max too, where no two equal values differ: which of them a part or
        // another kept can't be seen. A serial scan of a table past the model's size whose
        // rows an UPDATE put out of key order is refused its parts unless they may come in
        // any order (`ScanNode::start_parallel`): its min / max went a row at a time through
        // `next`, 683 ms where a count took 48 over the same million rows.)
        // (Without groups only. A grouping sorted in memory is one of many groups: over
        // 600,000 rows of 300,000 keys the parts cost 15.7% more than the rows through
        // `next` (2.889 -> 3.343 G), and each worker of a parallel plan held `HELD_GROUPS`
        // groups where it had sent a part every `PART_ROWS` rows, 552 -> 668 MB with two.)
        let exact = |i: usize, p: &P| match p {
            P::Count(_) | P::SumInt(_) | P::AvgInt(..) | P::SumNum(_) => true,
            P::Best(b) => {
                self.groups.is_empty()
                    && !b.keep_old
                    && !b.bpchar
                    && self.aggs.get(i).and_then(|a| a.arg_types.first()).is_some_and(|t| {
                        matches!(t, T::Int2 | T::Int4 | T::Int8 | T::Date | T::Timestamp(_) | T::Timestamptz(_) | T::Oid | T::Bool | T::Text | T::Varchar(_))
                    })
            }
            _ => false,
        };
        if !aggs.iter().enumerate().all(|(i, (_, _, p))| exact(i, p)) {
            return false;
        }
        if self.groups.is_empty() {
            return true;
        }
        if !self.groups.iter().all(|g| matches!(g.ty(), T::Int2 | T::Int4 | T::Int8 | T::Date | T::Bool | T::Oid | T::Text | T::Varchar(_))) {
            return false;
        }
        let Some(plan) = &self.plan else { return false };
        let e = super::pghash::agg_estimate(plan, ctx);
        let Some(sorted) = &e.sorted else { return false };
        (0..self.groups.len()).all(|i| sorted.iter().any(|(k, ..)| *k == i))
    }

    /// The input's rows fed to the states of the one group of an aggregation without GROUP
    /// BY (`run`'s, where its rows aren't aggregated in parts): the states made when the first
    /// row comes (None: no row; `run` makes the empty group's then), with no key, hash or
    /// lookup a row. Nothing spills and nothing is modelled without groups: no hash table's
    /// order, no memory of one. `narrow`: the input's rows are of the columns read alone
    /// (`NarrowIn`), in flat batches when true.
    ///
    /// (Its own function, never inlined: as a branch of `run`'s loops it moved their code,
    /// the 100,000 groups +0.87% for a path they don't take.)
    #[inline(never)]
    fn feed_one_group(
        &self,
        input: &mut BoxNode,
        narrow: Option<&(std::rc::Rc<NarrowIn>, bool)>,
        share: &[Option<usize>],
        presorted_agg: Option<usize>,
        ctx: &ExecCtx,
    ) -> Result<Option<Vec<AggState>>> {
        let begin = || -> Result<Vec<AggState>> {
            let mut states = self.states(&[], ctx)?;
            if let Some(p) = presorted_agg {
                states[p].set_presorted();
            }
            Ok(states)
        };
        let fed = |aggs: &[AggCall], states: &mut [AggState], row: &[Value]| -> Result<()> {
            ctx.check()?;
            for ((a, st), sh) in aggs.iter().zip(states.iter_mut()).zip(share) {
                if sh.is_none() {
                    feed(a, st, row, ctx)?;
                }
            }
            Ok(())
        };
        let mut states: Option<Vec<AggState>> = None;
        // A single transition over one column of an index range.
        // Consume values in index order, including for a floating sum.
        if narrow.is_none()
            && presorted_agg.is_none()
            && let [a] = &self.aggs[..]
            && let [crate::sql::expr::Expr::Col(col, _)] = &a.args[..]
            && a.user.is_none() && a.direct.is_empty() && !a.def.kind.is_ordered()
            && a.filter.is_none() && !a.distinct && a.order_by.is_empty()
            && input.each_column(*col, &mut |v| {
                ctx.check()?;
                if states.is_none() {
                    states = Some(begin()?);
                }
                if !a.def.skip_nulls || !v.is_null() {
                    states.as_mut().expect("the group")[0].acc.add(std::slice::from_ref(v), ctx)?;
                }
                Ok(())
            }, ctx)?.is_some()
        {
            return Ok(states);
        }
        match narrow {
            // (A scan's batches of the columns read.)
            Some((n, true)) => {
                while let Some((fvals, fwidth)) = input.next_flat(ctx)? {
                    flat_batch_fits(fvals.len(), fwidth, n.cols.len())?;
                    if fvals.is_empty() {
                        continue;
                    }
                    if states.is_none() {
                        states = Some(begin()?);
                    }
                    let st = states.as_mut().expect("the group");
                    for row in fvals.chunks_exact(fwidth) {
                        fed(&n.aggs, st, row)?;
                    }
                }
            }
            other => {
                let aggs: &[AggCall] = other.map_or(&self.aggs[..], |(n, _)| &n.aggs[..]);
                if let Some(row) = input.next(ctx)? {
                    let st = states.insert(begin()?);
                    fed(aggs, st, &row)?;
                    while let Some(row) = input.next(ctx)? {
                        fed(aggs, st, &row)?;
                    }
                }
            }
        }
        Ok(states)
    }

    /// A new group's aggregate states; direct arguments see the group's key.
    fn states(&self, key: &[Value], ctx: &ExecCtx) -> Result<Vec<AggState>> {
        let split = self.split(ctx);
        self.aggs
            .iter()
            .map(|a| {
                let mut st = new_state(a, eval_all(&a.direct, key, ctx)?)?;
                if split {
                    st.acc.split();
                }
                Ok(st)
            })
            .collect()
    }

    /// Columns and constants, bounded numeric arithmetic and simple
    /// date fields cannot interrupt an outer scan between two matches.
    pub(super) fn batch_projection(mut e: &crate::sql::expr::Expr) -> bool {
        use crate::sql::expr::Expr;
        while let Expr::SqlSyntax(x) = e { e = x; }
        match e {
            Expr::Col(..) | Expr::Const(..) => true,
            Expr::Call(f, args, _) if matches!(args.as_slice(), [Expr::Const(Value::Text(unit), _), Expr::Col(_, T::Date)]
                if crate::sql::func::datetime::extract_date_field(f.imp, unit).is_some()) => true,
            _ => Self::bounded_numeric(e, 3),
        }
    }

    /// A numeric typmod limits precision and scale magnitude to 1000.
    /// Even eight such factors fit numeric's precision and scale limits.
    fn bounded_numeric(e: &crate::sql::expr::Expr, depth: u8) -> bool {
        use crate::sql::expr::Expr;
        match e {
            Expr::Col(_, T::Numeric(m)) => *m >= 4,
            Expr::Const(v, _) => super::kernel::small_num(v).is_some_and(|(_, scale)| scale <= 1000),
            Expr::Cast(a, T::Int2 | T::Int4 | T::Int8, T::Numeric(m), _) if *m < 4 => matches!(&**a, Expr::Col(..) | Expr::Const(..)),
            Expr::Call(f, args, T::Numeric(_)) if depth > 0 && crate::sql::func::ops::num_op(f.imp).is_some() => {
                args.iter().all(|arg| Self::bounded_numeric(arg, depth - 1))
            }
            _ => false,
        }
    }

    /// A summed argument no row can fail: bounded numerics, or a CASE choosing between them
    /// on conditions that raise nothing (stored compares, LIKE patterns matched by bytes: an
    /// escape at a pattern's end is an error on the row that reaches it).
    fn total_sum(e: &crate::sql::expr::Expr) -> bool {
        use super::kernel::{K, StoredCmps, compile};
        use crate::sql::expr::Expr;
        let cond = |c: &Expr| compile(c).is_some_and(|k| match &k {
            K::Like(x, pat, _) => matches!(**x, K::Col(_)) && pat.by_bytes(),
            _ => StoredCmps::of(&k).is_some_and(|c| c.exact()),
        });
        match e {
            Expr::Case { operand: None, whens, else_, .. } => {
                whens.iter().all(|(c, v)| cond(c) && Self::bounded_numeric(v, 3))
                    && else_.as_deref().is_none_or(|v| Self::bounded_numeric(v, 3))
            }
            _ => Self::bounded_numeric(e, 3),
        }
    }

    /// A count over plain columns consumes every probe. A hashed DISTINCT
    /// count can also do so without evaluating a sort expression.
    pub(super) fn counts_columns(&self) -> bool {
        let column = |e: &crate::sql::expr::Expr| matches!(e, crate::sql::expr::Expr::Col(..));
        self.groups.iter().all(column) && self.aggs.iter().all(|a| {
            a.user.is_none() && a.def.sig.name == "count" && a.filter.is_none() && a.order_by.is_empty()
                && a.args.iter().all(column) && (!a.distinct || hash_distinct(a))
        })
    }

    /// Whether no row can stop this aggregation: no groups, and every aggregate a count, or a
    /// sum, average, min or max that no value of its argument (a column, or bounded numeric
    /// arithmetic) is an error for. (Not of floats: their sums overflow with one.)
    pub(super) fn reads_every_row(&self) -> bool {
        use crate::sql::expr::Expr;
        self.groups.is_empty() && self.aggs.iter().all(|a| {
            let plain = a.args.iter().all(|e| matches!(e, Expr::Col(..) | Expr::Const(..)));
            a.user.is_none() && a.filter.is_none() && !a.distinct && a.order_by.is_empty() && match a.def.sig.name {
                "count" => plain,
                "sum" | "avg" => match a.arg_types.as_slice() {
                    [T::Numeric(_)] => Self::bounded_numeric(&a.args[0], 2),
                    [T::Int2 | T::Int4 | T::Int8] => plain,
                    _ => false,
                },
                "min" | "max" => plain && matches!(a.arg_types.as_slice(), [T::Int2 | T::Int4 | T::Int8 | T::Numeric(_) | T::Date]),
                _ => false,
            }
        })
    }

    /// A join may read ahead only if evaluating the groups and
    /// advancing the aggregates cannot stop it partway through a batch.
    pub(super) fn accepts_bitmap_batch(&self) -> bool {
        use crate::sql::expr::Expr;
        let sum = |e: &Expr| match (e, self.below().as_deref()) {
            (Expr::Col(i, _), Some(crate::sql::plan::Plan::Project { exprs, .. })) =>
                exprs.get(*i).is_some_and(|arg| Self::bounded_numeric(arg, 3)),
            _ => Self::bounded_numeric(e, 2),
        };
        let plain = |e: &Expr| matches!(e, Expr::Col(..) | Expr::Const(..));
        self.groups.iter().all(plain) && self.aggs.iter().all(|a| {
            a.user.is_none() && a.filter.is_none() && !a.distinct && a.order_by.is_empty() && match a.def.sig.name {
                "count" => a.args.iter().all(plain),
                "array_agg" => a.args.iter().all(plain) && !a.arg_types[0].is_array(),
                "sum" => matches!(a.arg_types.as_slice(), [T::Numeric(_)]) && sum(&a.args[0]),
                _ => false,
            }
        })
    }

    fn run(&mut self, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let mut input = self.input.take().unwrap();
        // count(*) alone, of no groups: the rows counted by the input itself when it can
        // (a catalog scan's shared rows, `Node::count_rest`), none of them made.
        if self.groups.is_empty()
            && self.sets.is_none()
            && !self.aggs.is_empty()
            && self.aggs.iter().all(|a| {
                a.def.sig.name == "count"
                    && a.args.is_empty()
                    && a.user.is_none()
                    && a.filter.is_none()
                    && !a.distinct
                    && a.order_by.is_empty()
            })
            && let Some(n) = input.count_rest(ctx)?
        {
            self.spent = Some(input);
            return Ok(vec![vec![Value::Int8(n as i64); self.aggs.len()]]);
        }
        let colls = nondeterministic_keys(&self.groups, ctx);
        let Some(sets) = self.sets.clone() else {
            // Plain GROUP BY (or none). Each group's key is kept once, in `groups`; the index
            // holds group numbers (and `hkeys` the keys it compares when they're normalised:
            // nondeterministic collations).
            let mut index = super::fasthash::KeyIndex::default();
            // (The groups of single integer keys by their numbers, as parts' groups find
            // them: a cache of `index`'s lookups, of the groups any integer key equal to the
            // number belongs to.)
            let mut ints = IntGroups::default();
            // (Parts' counts by group and aggregate, added here and merged into the groups'
            // states once, after the input: `Count`'s merge adds.)
            let mut counts: Vec<i64> = Vec::new();
            let naggs = self.aggs.len();
            let mut hkeys: Vec<Vec<Value>> = Vec::new();
            let mut groups: Vec<(Vec<Value>, Vec<AggState>)> = Vec::new();
            // (Keys that group nothing more aren't in the hash table's key.)
            let red = self.redundant_keys(ctx);
            let types: Vec<T> = self
                .groups
                .iter()
                .zip(&red)
                .filter(|(_, r)| !**r)
                .map(|(g, _)| g.ty())
                .collect();
            let mut hashed = super::pghash::GroupOrder::new(types, ctx);
            // Aggregates with DISTINCT / ORDER BY: the input is sorted for the first of
            // them below the aggregation (by the group keys, then its order), so that
            // aggregate finds its rows in order.
            // The first such aggregate gets its input sorted as it needs it (DISTINCT: by
            // its arguments; ORDER BY: by that) and runs on it as it comes.
            // (With a FILTER, only over plain columns and constants: presorting happens before
            // the filter, which might keep rows whose sort keys fail to evaluate.)
            // (Whether a group shows which of its rows came first: a key whose equal values
            // can look different, `shows_alike`.)
            let shown = self
                .groups
                .iter()
                .zip(&colls)
                .any(|(g, c)| !shows_alike(g, c.as_ref(), input.projection()));
            // (A DISTINCT aggregate whose result is the same in any order is fed unsorted,
            // `hash_distinct`, unless a group shows its first row: PostgreSQL's Sort below the
            // GroupAggregate is by the keys and then that aggregate's arguments, and the
            // group's key is its first row's in that order. By the keys alone, 1.00 came
            // before 1 where PostgreSQL 18.6 shows 1.)
            let presortable = |a: &AggCall| {
                (a.distinct || !a.order_by.is_empty())
                    && !(hash_distinct(a) && !shown)
                    && !volatile_keys(a)
                    && (a.filter.is_none()
                        || a.args.iter().chain(a.order_by.iter().map(|k| &k.expr)).all(|e| {
                            let mut e = e;
                            while let crate::sql::expr::Expr::Relabel(x, _) = e {
                                e = x;
                            }
                            matches!(
                                e,
                                crate::sql::expr::Expr::Col(..) | crate::sql::expr::Expr::Const(..)
                            )
                        }))
            };
            let presorted_agg = self
                .aggs
                .iter()
                .position(presortable)
                .filter(|&p| {
                    let a = &self.aggs[p];
                    // (Sorted by bytes: values a nondeterministic collation finds equal
                    // needn't be next to each other.)
                    !a.def.kind.is_ordered()
                        && (a.distinct != !a.order_by.is_empty())
                        && !(a.distinct
                            && nondeterministic_keys(&a.args, ctx).iter().any(Option::is_some))
                });
            let share = shared_states(&self.aggs, presorted_agg);
            // (Without groups, a sort that no aggregate reads presorted orders nothing:
            // PostgreSQL's plan has none, and each aggregate sorts its own rows.)
            let presort: Option<Vec<SortKey>> = self
                .aggs
                .iter()
                .find(|a| presortable(a) && (presorted_agg.is_some() || !self.groups.is_empty()))
                .or_else(|| self.sorted_for_groups())
                .map(|a| {
                    let mut keys: Vec<SortKey> = self
                        .groups
                        .iter()
                        .map(|g| self.group_key(g, false, false, ctx))
                        .collect();
                    if volatile_keys(a) {
                        return keys;
                    }
                    if a.distinct {
                        keys.extend(self.distinct_keys(&a.args, ctx));
                    } else {
                        keys.extend(a.order_by.iter().cloned());
                    }
                    keys
                });
            // A GroupAggregate over a Sort (which the plan here doesn't run): its
            // aggregates see each group's rows in the sort's order, which aggregates whose
            // results depend on their rows' order (float sums, array_agg, ties of min /
            // max) show; and a group shows the key of its first row in that order, which
            // keys whose equal values look different (`1 mon` / `30 days`, 1.0 / 1.00, -0 /
            // 0, under a nondeterministic collation) show.
            let presort = presort.or_else(|| {
                // (Estimated only when it can matter: a plain aggregate has one group.)
                if self.groups.is_empty() || (!shown && self.aggs.iter().all(order_insensitive)) {
                    return None;
                }
                let e = super::pghash::agg_estimate(self.plan.as_ref()?, ctx);
                let sorted = e.presort.as_ref()?;
                Some(
                    sorted
                        .iter()
                        .filter(|(i, _, _)| *i < self.groups.len())
                        .map(|&(i, desc, nulls_first)| self.group_key(&self.groups[i], desc, nulls_first, ctx))
                        .collect(),
                )
            });
            // (Sorted within work_mem as the Sort below PostgreSQL's GroupAggregate is.)
            if let Some(keys) = &presort
                && let Some(crate::sql::plan::Plan::Agg { input: plan_in, .. }) = self.plan.as_deref()
            {
                // (The columns as make_group_input_target lists them: the grouping keys',
                // then each aggregate's direct arguments, arguments, ORDER BY and FILTER, each
                // column at its first appearance.)
                let held = (|| {
                    use crate::sql::expr::Expr as E;
                    let mut cols: Vec<usize> = Vec::new();
                    let mut ok = true;
                    let mut add = |e: &E| {
                        e.walk(&mut |x| match x {
                            E::Col(i, _) => {
                                if !cols.contains(i) {
                                    cols.push(*i);
                                }
                            }
                            E::Xml(_) | E::Srf(..) | E::Agg(..) | E::Window(..) | E::Grouping(_) => ok = false,
                            _ => {}
                        })
                    };
                    for g in &self.groups {
                        add(g);
                    }
                    for a in &self.aggs {
                        if a.user.is_some() {
                            return None;
                        }
                        for e in a.direct.iter().chain(&a.args).chain(a.order_by.iter().map(|k| &k.expr)).chain(a.filter.iter()) {
                            add(e);
                        }
                    }
                    ok.then_some(cols)
                })();
                let target = self.sort_tuple(0, keys, held.as_deref(), ctx);
                let types = self.input_types(plan_in);
                let counted = ctx.instrumented().then_some(Arc::as_ptr(plan_in) as usize);
                input = super::nodes::sort_all_as(input, keys, types, held, target.as_deref(), counted, ctx)?;
            } else if let Some(keys) = presort {
                let mut rows = Vec::new();
                while let Some(r) = input.next(ctx)? {
                    ctx.check()?;
                    rows.push(r);
                }
                let rows = super::nodes::sort_rows(rows, &keys, ctx)?;
                input = Box::new(super::nodes::VecNode::new(rows));
            }
            // (Each group's hash for the hash table's order, computed at its first row: equal
            // keys hash alike.)
            let mut ghash: Vec<u32> = Vec::new();
            let nondet = colls.iter().any(Option::is_some);
            // (Only bpchar keys, compared trimmed: the parts can group them.)
            let trims_only = colls.iter().all(|c| matches!(c, None | Some(KeyNorm::Bpchar(None))));
            // Whether the groups come out in the hash table's order, which the model of it
            // (`hashed`) then follows row by row.
            let hash_order = !self.groups.is_empty() && self.hash_ordered(ctx);
            // (The table modelled as the rows arrive: no lookups kept.)
            if hash_order && let Some(nb) = self.table_buckets(ctx) {
                hashed.size(nb);
            }
            // A parallel scan below aggregating its rows in parts (`partial`).
            // A HashAggregate spilling past hash_mem where nodeAgg does (`hashspill`); not
            // aggregated in parts by a parallel scan when it may.
            let mut spill = match hash_order && presorted_agg.is_none() {
                true => self.hash_spill(ctx),
                false => None,
            };
            // Charge the planner's groups, not the rows the bitmap selects.
            // Only a modelled bitmap can replay the scan, so other paths
            // keep their original safety margin.
            let bitmap = spill.is_some() && hashed.slots() > 0 && input.pending_bitmap(ctx);
            let may_spill = spill.as_ref().is_some_and(|s| {
                let limit = s.mem.mem_limit as f64;
                s.entry_size * self.estimated_groups(ctx) > if bitmap { limit } else { limit / 2.0 }
            });
            let parts = presorted_agg.is_none()
                && trims_only
                && !may_spill
                && self.partial_run(&mut input, &colls, hash_order, false, bitmap, ctx)?;
            let mut narrow: Option<(std::rc::Rc<NarrowIn>, bool)> = None;
            if parts {
                if !bitmap {
                    spill = None;
                }
            } else {
                // (Every row of the input is read before a group goes out: an index scan run
                // again for each enclosing row reads its later runs as a lookup, `WholeScan`.)
                if !self.whole_tried.replace(true) {
                    input = super::nodes::whole_scan(self.narrow.as_deref().or(self.plan.as_deref()), input, ctx);
                }
                input.read_whole_for(Some(self), ctx);
                // (And in the input's order: a sequential scan's from its chunks, its rows of
                // the columns read alone where it makes them so, a batch at a time where it
                // has them, the keys and aggregates computed over such rows: `NarrowIn`.)
                narrow = self.narrow_input(&mut input, ctx)?;
            }
            // (A batch of spilled rows being aggregated.)
            let mut batch: Option<super::hashspill::Batch> = None;
            // min / max of by-reference values, which the table's memory counts as they are
            // copied: the aggregates, and each group's value's bytes now (0: none yet).
            let held: Vec<(usize, Option<bool>)> = match &spill {
                Some(_) => followed(&self.aggs).into_iter().enumerate().filter_map(|(i, f)| f.map(|kind| (i, kind))).collect(),
                None => Vec::new(),
            };
            let mut held_len: Vec<u32> = Vec::new();
            let group_types: Vec<T> = self.groups.iter().map(|g| g.ty()).collect();
            let mut out = Vec::new();
            // The group of hash key `$hk` (hashing to `$h` in `index`).
            macro_rules! find_group {
                ($h:expr, $hk:expr) => {{
                    let hk: &[Value] = $hk;
                    index.find($h, |i| if nondet { hkeys[i][..] == *hk } else { groups[i].0[..] == *hk })
                }};
            }
            // A group's first row (key `$key`, its hash key `$hkey` hashing to `$h`): its index.
            macro_rules! new_group {
                ($h:expr, $key:expr, $hkey:expr) => {{
                    let key: Vec<Value> = $key;
                    let hkey: Vec<Value> = $hkey;
                    // (The key the table hashes: the normalised one, else the key itself.)
                    let hk0: &[Value] = if nondet { &hkey } else { &key };
                    if hash_order {
                        ghash.push(if red.iter().any(|r| *r) {
                            let hk: Vec<Value> =
                                hk0.iter().zip(&red).filter(|(_, r)| !**r).map(|(v, _)| v.clone()).collect();
                            hashed.hash(&hk)
                        } else {
                            hashed.hash(hk0)
                        });
                    }
                    let mut states = self.states(&key, ctx)?;
                    if let Some(p) = presorted_agg {
                        states[p].set_presorted();
                    }
                    groups.push((key, states));
                    index.insert($h, groups.len() - 1);
                    if nondet {
                        hkeys.push(hkey);
                    }
                    groups.len() - 1
                }};
            }
            // (The key is made in one vector, copied only for a new group.)
            let mut key: Vec<Value> = Vec::with_capacity(self.groups.len());
            // (Keys that are arithmetic over the row: by kernels, `a % 100000` at a tenth of
            // `eval`'s cost.)
            let key_kernels = self.key_kernels.get_or_init(|| super::nodes::arith_kernels(self.groups.iter()));
            // (A part's group: its key and states, `GroupsIter::next`.)
            let (mut part_key, mut part_states) = (Vec::new(), Vec::new());
            loop {
            // (The group the row before went to, in this table: a row with that group's own
            // key values is of it, with no normalised key, hash or lookup made. Rows come so
            // from a sorted input and from a join's rows of one outer row: TPC-H q16's
            // 118,568 joined rows come by part, 6.5 a group. Tried on the input's first rows and
            // then kept only where one row in eight or more is such a one (`LAST_TRIED` rows
            // counted): a hash join's rows in its probe side's order, TPC-H q13's 1.5 million
            // by customer in orders' order, paid a key comparison a row for nothing, +1%.)
            let mut last: Option<usize> = None;
            let (mut last_on, mut last_tried, mut last_hit) = (true, 0u32, 0u32);
            // (A row's turn: its key, its group found or made or the row spilled, the
            // aggregates fed. `$row` with the keys `$exprs`, their kernels and the aggregates
            // `$aggs` over rows of its shape; `$cols`: the columns it holds, when not all.)
            macro_rules! turn {
                ($row:expr, $exprs:expr, $kernels:expr, $aggs:expr, $cols:expr) => {{
                    ctx.check()?;
                    key.clear();
                    match $kernels {
                        None => {
                            for g in $exprs {
                                key.push(eval(g, $row, ctx)?);
                            }
                        }
                        Some(ks) => {
                            for (g, k) in $exprs.iter().zip(ks.iter()) {
                                key.push(super::nodes::eval_with(k.as_ref(), g, $row, ctx)?);
                            }
                        }
                    }
                    let again = match last_on {
                        true => last.filter(|&g| !key.is_empty() && groups[g].0 == key),
                        false => None,
                    };
                    if last_on {
                        last_tried += 1;
                        last_hit += again.is_some() as u32;
                        if last_tried == LAST_TRIED {
                            last_on = last_hit >= LAST_TRIED / 8;
                        }
                    }
                    let hkey = if nondet && again.is_none() { Some(group_key(&key, &colls)) } else { None };
                    let h = if again.is_none() { index.hash(hkey.as_ref().unwrap_or(&key)) } else { 0 };
                    let found = match again {
                        Some(g) => Some(g),
                        None => find_group!(h, hkey.as_ref().unwrap_or(&key)),
                    };
                    let gi = match found {
                        Some(i) => i,
                        None if spill.as_ref().is_some_and(|s| s.spilling) => {
                            // Spill mode: the row goes to its partition.
                            let hk = hkey.as_ref().unwrap_or(&key);
                            let pg = if red.iter().any(|r| *r) {
                                let hk: Vec<Value> = hk.iter().zip(&red).filter(|(_, r)| !**r).map(|(v, _)| v.clone()).collect();
                                hashed.hash(&hk)
                            } else {
                                hashed.hash(hk)
                            };
                            spill.as_mut().unwrap().spill(pg, $row, $cols, ctx)?;
                            continue;
                        }
                        None => {
                            let key = key.clone();
                            let hkey = hkey.unwrap_or_default();
                            new_group!(h, key, hkey)
                        }
                    };
                    // (In spill mode nodeAgg only looks a group up, SH_LOOKUP: the table
                    // doesn't grow.)
                    if hash_order && !(found.is_some() && spill.as_ref().is_some_and(|s| s.spilling)) {
                        hashed.lookup(ghash[gi], gi);
                    }
                    if found.is_none() && let Some(sp) = &mut spill {
                        let len = super::workmem::minimal_tuple_len(&groups[gi].0, &group_types, ctx);
                        sp.new_group(len, hashed.slots());
                        if parts && sp.spilling {
                            break;
                        }
                    }
                    last = Some(gi);
                    let states = &mut groups[gi].1;
                    if !held.is_empty() && let Some(sp) = &mut spill {
                        feed_held($aggs, states, &share, &held, &mut held_len, gi, $row, &mut sp.mem, ctx)?;
                        continue;
                    }
                    for ((a, st), sh) in $aggs.iter().zip(states.iter_mut()).zip(&share) {
                        if sh.is_none() {
                            feed(a, st, $row, ctx)?;
                        }
                    }
                }};
            }
            // (The first pass over a scan's rows of the columns read alone, a batch at a
            // time where it has them, `fwidth` values a row: its own loop. In one loop with
            // the rows below, those paid 12 to 27 instructions each for the choice.)
            // (No GROUP BY: one group, each row feeding its states, in a function of its own:
            // `feed_one_group`. Chosen here, once: in the rows' turns below each row made an
            // empty key, hashed it and looked its group up.)
            if self.groups.is_empty() && !parts && spill.is_none() && batch.is_none() {
                if let Some(states) = self.feed_one_group(&mut input, narrow.as_ref(), &share, presorted_agg, ctx)? {
                    groups.push((Vec::new(), states));
                }
            } else if let Some((n, flat)) = narrow.as_ref().filter(|_| batch.is_none()) {
                let (mut fvals, mut fwidth, mut fat): (Vec<Value>, usize, usize) = (Vec::new(), 1, 0);
                loop {
                    let owned: Row;
                    let row: &[Value] = if *flat {
                        if fat >= fvals.len() {
                            match input.next_flat(ctx)? {
                                Some((vals, width)) => (fvals, fwidth, fat) = (vals, width, 0),
                                None => break,
                            }
                            flat_batch_fits(fvals.len(), fwidth, n.cols.len())?;
                            if fvals.is_empty() {
                                continue;
                            }
                        }
                        fat += fwidth;
                        &fvals[fat - fwidth..fat]
                    } else {
                        match input.next(ctx)? {
                            Some(row) => {
                                owned = row;
                                &owned
                            }
                            None => break,
                        }
                    };
                    turn!(row, &n.groups, &n.kernels, &n.aggs, Some(&n.cols[..]));
                }
            } else {
            loop {
                let row = match parts {
                    true => match input.next_item(ctx)? {
                        None => break,
                        Some(super::pipe::Item::Row(row, _)) => row,
                        Some(super::pipe::Item::Part(p)) => {
                            // Its groups in their order of appearance (the serial order:
                            // the part's rows come before the later ones), each one's
                            // states added as it is found; then each row's lookup.
                            let mut map = Vec::with_capacity(if hash_order { p.groups.len() } else { 0 });
                            let mut it = p.groups.into_groups();
                            while it.next(&mut part_key, &mut part_states) {
                                let k = &part_key;
                                // (A single integer key is looked up by its number first.)
                                let int = match (nondet, &k[..]) {
                                    (false, [v @ (Value::Int2(_) | Value::Int4(_) | Value::Int8(_))]) => v.as_i64(),
                                    _ => None,
                                };
                                let gi = match int.and_then(|x| ints.get(x)) {
                                    Some(i) => i as usize,
                                    // (The key compared is the key itself unless normalised.)
                                    None => {
                                        let gi = if nondet {
                                            let hk = group_key(k, &colls);
                                            let h = index.hash(&hk);
                                            match find_group!(h, &hk) {
                                                Some(i) => i,
                                                None => new_group!(h, k.clone(), hk),
                                            }
                                        } else {
                                            let h = index.hash(k);
                                            match find_group!(h, k) {
                                                Some(i) => i,
                                                None => new_group!(h, k.clone(), Vec::new()),
                                            }
                                        };
                                        if let Some(x) = int {
                                            ints.insert(x, gi as u32);
                                        }
                                        gi
                                    }
                                };
                                for (a, x) in part_states.drain(..).enumerate() {
                                    match x {
                                        super::partial::Partial::Count(n) => {
                                            if counts.len() < groups.len() * naggs {
                                                counts.resize(groups.len() * naggs, 0);
                                            }
                                            counts[gi * naggs + a] += n;
                                        }
                                        x => groups[gi].1[a].acc.merge(x)?,
                                    }
                                }
                                if hash_order {
                                    map.push(gi);
                                }
                            }
                            if let Some(sp) = &mut spill {
                                // Replay in first-seen order, including lookups
                                // that grow simplehash before finding an old key.
                                for &l in &p.seq {
                                    let g = map[l as usize];
                                    hashed.lookup(ghash[g], g);
                                    if g as u64 >= sp.mem.ngroups {
                                        let len = super::workmem::minimal_tuple_len(&groups[g].0, &group_types, ctx);
                                        sp.new_group(len, hashed.slots());
                                        if sp.spilling {
                                            break;
                                        }
                                    }
                                }
                                if sp.spilling {
                                    break;
                                }
                            } else if hash_order {
                                for &l in &p.seq {
                                    let g = map[l as usize];
                                    hashed.lookup(ghash[g], g);
                                }
                            }
                            continue;
                        }
                    },
                    false => match (&mut batch, &mut spill) {
                        (Some(b), Some(sp)) => match sp.read(b)? {
                            Some(row) => row,
                            None => break,
                        },
                        _ => match input.next(ctx)? {
                            Some(row) => row,
                            None => break,
                        },
                    },
                };
                turn!(&row, &self.groups, key_kernels, &self.aggs, None);
            }
            }
            if parts && spill.as_ref().is_some_and(|sp| sp.spilling) {
                // Only a bitmap with a saved key set keeps the spill
                // tracker while consuming parts. Retry once without parts,
                // letting the ordinary aggregate partition the original rows.
                input.replay_bitmap(ctx)?;
                self.no_parts.set(true);
                self.input = Some(input);
                drop((groups, index, ints, counts, hashed, ghash));
                return self.run(ctx);
            }
            for (i, n) in std::mem::take(&mut counts).into_iter().enumerate() {
                if n != 0 {
                    groups[i / naggs].1[i % naggs].acc.merge(super::partial::Partial::Count(n))?;
                }
            }
            if groups.is_empty() && self.groups.is_empty() {
                // No GROUP BY: one row even over empty input.
                let states = self.states(&[], ctx)?;
                groups.push((Vec::new(), states));
            }
            if let Some(sp) = &mut spill {
                sp.end_input(batch.is_some(), hashed.slots())?;
            }
            let order = self.group_order(&groups, &mut hashed, ctx)?;
            let mut slots: Vec<Option<(Vec<Value>, Vec<AggState>)>> =
                std::mem::take(&mut groups).into_iter().map(Some).collect();
            out.reserve(slots.len());
            for (key, mut states) in order.into_iter().filter_map(|i| slots[i].take()) {
                copy_shared(&share, &mut states);
                let mut row = key;
                for (a, st) in self.aggs.iter().zip(states) {
                    row.push(finish(a, st, ctx)?);
                }
                out.push(row);
            }
            // The next batch of spilled rows, aggregated in the emptied table (its size
            // kept, as ResetTupleHashTable keeps it).
            let Some(sp) = &mut spill else { break };
            match sp.next_batch() {
                Some(b) => {
                    batch = Some(b);
                    index = Default::default();
                    ints.clear();
                    hkeys.clear();
                    ghash.clear();
                    held_len.clear();
                    hashed.reset();
                }
                None => {
                    if let (Some(instr), Some(plan)) = (ctx.instr.borrow().as_ref(), &self.plan) {
                        instr.update(Arc::as_ptr(plan) as usize, |s| s.hashagg = Some(sp.stats()));
                    }
                    break;
                }
            }
            }
            if self.rescans_plain() {
                self.spent = Some(input);
            }
            return Ok(out);
        };
        // Grouping sets: buffer the input, then group once per set.
        let mut rows = Vec::new();
        while let Some(r) = input.next(ctx)? {
            ctx.check()?;
            rows.push(r);
        }
        let fulls: Vec<Vec<Value>> = rows
            .iter()
            .map(|r| eval_all(&self.groups, r, ctx))
            .collect::<Result<_>>()?;
        let ordered = self
            .aggs
            .iter()
            .any(|a| a.distinct || !a.order_by.is_empty());
        // (Sorted too when hashed aggregation is off.)
        if ordered
            || !crate::sql::paths::Gucs::read(ctx).hashagg
            || self.plan.as_ref().is_some_and(|p| super::pghash::sets_sorted(p, ctx))
        {
            self.sorted_sets(&sets, rows, fulls, &colls, ctx)
        } else {
            self.hashed_sets(&sets, &rows, &fulls, &colls, ctx)
        }
    }

    /// A key in no grouping set: a value passed through from the group's rows (the
    /// binder's pass-through values), not a grouping column.
    fn pass_through(&self, i: usize) -> bool {
        self.sets.as_ref().is_some_and(|ss| !ss.iter().any(|s| s.contains(&i)))
    }

    /// A grouping set's key for a row: its columns, NULL for the others (the pass-through
    /// values: the row's, the group's first row's as the group starts with it).
    fn set_key(&self, set: &[usize], full: &[Value]) -> Vec<Value> {
        (0..self.groups.len())
            .map(|i| {
                if set.contains(&i) || self.pass_through(i) {
                    full[i].clone()
                } else {
                    Value::Null
                }
            })
            .collect()
    }

    /// GROUPING() bitmask: bit set for columns NOT in the set (most significant first).
    fn set_mask(&self, set: &[usize]) -> i64 {
        let mut mask: i64 = 0;
        for i in (0..self.groups.len()).filter(|&i| !self.pass_through(i)) {
            mask = (mask << 1) | if set.contains(&i) { 0 } else { 1 };
        }
        mask
    }

    fn finish_group(
        &self,
        key: Vec<Value>,
        states: Vec<AggState>,
        mask: i64,
        ctx: &ExecCtx,
    ) -> Result<Row> {
        let mut row = key;
        for (a, st) in self.aggs.iter().zip(states) {
            row.push(finish(a, st, ctx)?);
        }
        row.push(Value::Int8(mask));
        Ok(row)
    }

    /// Hashed grouping sets (HashAggregate / MixedAggregate): the empty set's group first
    /// (a sorted phase finishing as the input ends), then each set's hash table in turn.
    fn hashed_sets(
        &self,
        sets: &[Vec<usize>],
        rows: &[Row],
        fulls: &[Vec<Value>],
        colls: &[Option<KeyNorm>],
        ctx: &ExecCtx,
    ) -> Result<Vec<Row>> {
        let input = match self.plan.as_deref() {
            Some(crate::sql::plan::Plan::Agg { input, .. }) => Some(input.clone()),
            _ => None,
        };
        let estimates = self
            .plan
            .as_ref()
            .zip(input.as_ref())
            .map(|(p, i)| super::pghash::set_group_estimates(p, i, &self.groups, sets, ctx));
        // (The empty sets' sorted phase first, then the hash tables in rollup order, each
        // keyed by its columns in that order.)
        let mut order: Vec<(usize, Vec<usize>)> =
            (0..sets.len()).filter(|&i| sets[i].is_empty()).map(|i| (i, Vec::new())).collect();
        order.extend(hashed_sets_order(sets));
        let red = self.redundant_keys(ctx);
        // (The hash tables share the memory limit, sized for all their groups.)
        let width = self.plan.as_ref().map_or(0.0, |p| super::pghash::agg_estimate(p, ctx).input_width);
        let (num_trans, trans_space) = crate::sql::paths::parallel::agg_transitions(&self.aggs);
        let hashed_sets: Vec<usize> = (0..sets.len()).filter(|&i| !sets[i].is_empty()).collect();
        let sizing = |e: &[f64]| super::pghash::AggSizing {
            input_width: width,
            num_trans,
            trans_space,
            num_hashes: hashed_sets.len(),
            total_groups: hashed_sets.iter().map(|&i| e[i]).sum(),
        };
        let mut out = Vec::new();
        for (si, key_cols) in order {
            let set = &key_cols;
            let hset: Vec<usize> = set.iter().copied().filter(|&i| !red[i]).collect();
            let types: Vec<T> = hset.iter().map(|&i| self.groups[i].ty()).collect();
            let mut hashed = super::pghash::GroupOrder::new(types, ctx);
            let mut index: HashMap<Vec<Value>, usize> = HashMap::default();
            let mut groups: Vec<(Vec<Value>, Vec<AggState>)> = Vec::new();
            for (row, full) in rows.iter().zip(fulls) {
                let key = self.set_key(set, full);
                let hkey = group_key(&key, colls);
                let gi = match index.get(&hkey) {
                    Some(i) => *i,
                    None => {
                        let states = self.states(&key, ctx)?;
                        groups.push((key, states));
                        index.insert(hkey.clone(), groups.len() - 1);
                        groups.len() - 1
                    }
                };
                if !set.is_empty() {
                    let hk: Vec<Value> = hset.iter().map(|&i| hkey[i].clone()).collect();
                    hashed.row(&hk, gi);
                }
                for (a, st) in self.aggs.iter().zip(groups[gi].1.iter_mut()) {
                    feed(a, st, row, ctx)?;
                }
            }
            if groups.is_empty() && set.is_empty() {
                let ng = self.groups.len();
                let states = self.states(&vec![Value::Null; ng], ctx)?;
                groups.push((vec![Value::Null; ng], states));
            }
            let idx: Vec<usize> = match &estimates {
                Some(e) if !set.is_empty() && groups.len() > 1 => {
                    hashed.order(sizing(e).nbuckets(e[si], super::pghash::hash_mem(ctx)))
                }
                _ => (0..groups.len()).collect(),
            };
            let mask = self.set_mask(set);
            let mut slots: Vec<Option<(Vec<Value>, Vec<AggState>)>> =
                groups.into_iter().map(Some).collect();
            for i in idx {
                if let Some((key, states)) = slots[i].take() {
                    out.push(self.finish_group(key, states, mask, ctx)?);
                }
            }
        }
        Ok(out)
    }

    /// Sorted grouping sets (GroupAggregate): the sets in rollups (chains of sets each
    /// containing the next), a phase per rollup over the input sorted for it; a phase puts
    /// out its sets' groups as they end, the larger set's first.
    fn sorted_sets(
        &self,
        sets: &[Vec<usize>],
        rows: Vec<Row>,
        fulls: Vec<Vec<Value>>,
        colls: &[Option<KeyNorm>],
        ctx: &ExecCtx,
    ) -> Result<Vec<Row>> {
        let mut items: Vec<(Row, Vec<Value>)> = rows.into_iter().zip(fulls).collect();
        let mut out = Vec::new();
        for (chain, cols) in &rollup_chains(sets) {
            let keys: Vec<SortKey> = cols
                .iter()
                .map(|&c| SortKey {
                    expr: crate::sql::expr::Expr::Col(c, self.groups[c].ty()),
                    desc: false,
                    nulls_first: false,
                    using: self.lt_of(&self.groups[c], ctx),
                })
                .collect();
            let mut f = |a: &(Row, Vec<Value>), b: &(Row, Vec<Value>)| -> Result<Ordering> {
                for (k, &c) in keys.iter().zip(cols.iter()) {
                    match super::nodes::compare_values(&a.1[c], &b.1[c], k, ctx)? {
                        Ordering::Equal => {}
                        o => return Ok(o),
                    }
                }
                Ok(Ordering::Equal)
            };
            let mut cmp = super::pgsort::Cmp::new(&mut f);
            super::pgsort::pg_qsort(&mut items, &mut cmp);
            if let Some(e) = cmp.err {
                return Err(e);
            }
            // The sets of the chain (largest first) and their running groups.
            let mut cur: Vec<Option<(Vec<Value>, Vec<AggState>)>> =
                (0..chain.len()).map(|_| None).collect();
            let mut prev: Option<Vec<Value>> = None;
            for (row, full) in &items {
                ctx.check()?;
                let hk = group_key(full, colls);
                if let Some(p) = &prev {
                    // How many leading sort columns still agree.
                    let same = cols
                        .iter()
                        .take_while(|&&c| super::nodes::same_group(&p[c], &hk[c]))
                        .count();
                    for (ci, &si) in chain.iter().enumerate() {
                        if same < sets[si].len()
                            && let Some((key, states)) = cur[ci].take()
                        {
                            out.push(self.finish_group(key, states, self.set_mask(&sets[si]), ctx)?);
                        }
                    }
                }
                for (ci, &si) in chain.iter().enumerate() {
                    if cur[ci].is_none() {
                        let key = self.set_key(&sets[si], full);
                        let states = self.states(&key, ctx)?;
                        cur[ci] = Some((key, states));
                    }
                    let st = &mut cur[ci].as_mut().unwrap().1;
                    for (a, s) in self.aggs.iter().zip(st.iter_mut()) {
                        feed(a, s, row, ctx)?;
                    }
                }
                prev = Some(hk);
            }
            for (ci, &si) in chain.iter().enumerate() {
                match cur[ci].take() {
                    Some((key, states)) => {
                        out.push(self.finish_group(key, states, self.set_mask(&sets[si]), ctx)?)
                    }
                    None if sets[si].is_empty() => {
                        let ng = self.groups.len();
                        let states = self.states(&vec![Value::Null; ng], ctx)?;
                        out.push(self.finish_group(vec![Value::Null; ng], states, self.set_mask(&sets[si]), ctx)?);
                    }
                    None => {}
                }
            }
        }
        Ok(out)
    }
}

impl AggNode {
    /// A plain aggregation of no groups whose input is read as it comes (no aggregate sorts
    /// it first): a rescan reads the input again and makes the one row again.
    fn rescans_plain(&self) -> bool {
        self.groups.is_empty() && self.sets.is_none() && self.aggs.iter().all(|a| !a.distinct && a.order_by.is_empty())
    }
}

impl Node for AggNode {
    fn read_whole_for(&mut self, _agg: Option<&AggNode>, _ctx: &ExecCtx) {
        self.whole = true;
    }

    /// ExecReScanAgg of a plain aggregation (`rescans_plain`): its input rescanned, its
    /// row made again from what that reads.
    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        if !self.rescans_plain() || self.stream.is_some() {
            return Ok(false);
        }
        let Some(input) = self.input.as_mut().or(self.spent.as_mut()) else {
            return Ok(false);
        };
        if !input.rescan(ctx)? {
            // (An input that can't rescan, a bitmap heap scan's, opened again from the plan:
            // the aggregation's node and what it compiled stay.)
            let Some(crate::sql::plan::Plan::Agg { input: plan, groups, aggs, .. }) = self.narrow.as_deref().or(self.plan.as_deref()) else {
                return Ok(false);
            };
            *input = super::nodes::open_agg_input(plan, groups, aggs, ctx)?;
        }
        if self.input.is_none() {
            self.input = self.spent.take();
        }
        self.out = Vec::new().into_iter();
        Ok(true)
    }

    fn can_rescan(&self) -> bool {
        self.rescans_plain()
            && self.stream.is_none()
            && self.input.as_ref().or(self.spent.as_ref()).is_some_and(|i| i.can_rescan() || matches!(self.plan.as_deref(), Some(crate::sql::plan::Plan::Agg { .. })))
    }

    /// A streaming grouping's groups come in its input's order: by the sorted keys (a
    /// group's key columns first in its row).
    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        let input = self.input.as_ref()?;
        let colls = nondeterministic_keys(&self.groups, ctx);
        if !self.streams(input, &colls, ctx) && self.incr_stream(input, &colls, ctx).is_none() {
            return None;
        }
        super::pghash::agg_estimate(self.plan.as_ref()?, ctx).sorted.clone()
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.input.is_some() {
            match self.start_stream(ctx)? {
                Some(s) => self.stream = Some(Box::new(s)),
                None => {
                    let rows = self.run(ctx)?;
                    self.out = rows.into_iter();
                }
            }
        }
        if let Some(mut s) = self.stream.take() {
            let r = self.stream_step(&mut s, ctx);
            self.stream = Some(s);
            return r;
        }
        Ok(self.out.next())
    }
}

/// A GroupAggregate whose input comes in its groups' order (`Node::key_order`): each group
/// is finished when the next one starts, as Postgres's agg_retrieve_direct does, so one
/// group is held at a time, not every group (TPC-H q18's 1.5M groups over lineitem_pkey).
struct Stream {
    input: BoxNode,
    /// The input comes aggregated in parts by a parallel scan (`partial_run`), in order.
    parts: bool,
    share: Vec<Option<usize>>,
    /// The aggregates whose rows come sorted for them (`AggState::set_presorted`).
    presorted: Vec<usize>,
    /// A row's key, made in one vector (moved into a new group).
    key: Vec<Value>,
    open: Option<(Vec<Value>, Vec<AggState>)>,
    /// The row that ended the last group, fed to the group it starts on the next call.
    pending: Option<Row>,
    /// Groups a part finished, in order.
    ready: std::collections::VecDeque<(Vec<Value>, Vec<AggState>)>,
    done: bool,
}

impl AggNode {
    /// Whether this grouping can run as a `Stream`: a plain GroupAggregate (no Sort below
    /// it in the plan) whose grouping keys are its input's ordered columns, in the order and
    /// directions the GroupAggregate's output takes, and aggregates fed in any order.
    fn streams(&self, input: &BoxNode, colls: &[Option<KeyNorm>], ctx: &ExecCtx) -> bool {
        if self.sets.is_some()
            || self.groups.is_empty()
            || colls.iter().any(Option::is_some)
            || self.aggs.iter().any(|a| a.distinct || !a.order_by.is_empty() || a.def.kind.is_ordered())
            || self.split(ctx)
        {
            return false;
        }
        let (Some(plan), Some(order)) = (&self.plan, input.key_order()) else {
            return false;
        };
        let e = super::pghash::agg_estimate(plan, ctx);
        let (Some(sorted), None) = (&e.sorted, &e.presort) else {
            return false;
        };
        if sorted.is_empty() || sorted.len() > order.len() {
            return false;
        }
        // (Or a column equal to the group key in every row: a nested loop's outer column the
        // inner side's index condition equates with it.)
        let equal = input.equal_cols();
        let in_order = sorted.iter().zip(&order).all(|(&(g, desc, nf), &(col, idesc, inf))| {
            matches!(self.groups.get(g), Some(crate::sql::expr::Expr::Col(c, _))
                if *c == col || equal.contains(&(*c, col)) || equal.contains(&(col, *c)))
                && desc == idesc
                && nf == inf
        });
        // (A key the sorted ones determine groups nothing more: EXPLAIN's redundant keys.)
        let red = self.redundant_keys(ctx);
        in_order && (0..self.groups.len()).all(|g| red.get(g).copied().unwrap_or(false) || sorted.iter().any(|s| s.0 == g))
    }

    /// The plan's grouping reads an Incremental Sort (a path in the order of some of the keys,
    /// the rest sorted within its runs) and the input comes in that path's order: the sort's
    /// keys and how many of them are presorted. The grouping then streams over that sort
    /// (`start_stream`), reading its input a run at a time as PostgreSQL's does, so a LIMIT
    /// above stops it early. Only right under a LIMIT, or under EXPLAIN ANALYZE (the sort's
    /// figures): read to its end, the sort of the whole input `sorted_stream` makes costs
    /// less a row than the Incremental Sort's runs (152 against 188 M instructions for 20,000
    /// rows in 10,000 groups), and gives the groups in the same order.
    fn incr_stream(&self, input: &BoxNode, colls: &[Option<KeyNorm>], ctx: &ExecCtx) -> Option<(Vec<SortKey>, usize)> {
        if self.sets.is_some()
            || self.groups.is_empty()
            || colls.iter().any(Option::is_some)
            || self.aggs.iter().any(|a| a.distinct || !a.order_by.is_empty() || a.def.kind.is_ordered())
            || self.split(ctx)
        {
            return None;
        }
        let (plan, order) = (self.plan.as_ref()?, input.key_order()?);
        let e = super::pghash::agg_estimate(plan, ctx);
        let sorted = e.sorted.as_ref()?;
        if e.incr == 0 || e.incr >= sorted.len() || e.incr > order.len() || e.presort.is_some() {
            return None;
        }
        if !(e.under_limit || ctx.instrumented()) {
            return None;
        }
        let presorted = sorted[..e.incr].iter().zip(&order).all(|(&(g, desc, nf), &(col, idesc, inf))| {
            matches!(self.groups.get(g), Some(crate::sql::expr::Expr::Col(c, _)) if *c == col) && desc == idesc && nf == inf
        });
        let red = self.redundant_keys(ctx);
        if !presorted || !(0..self.groups.len()).all(|g| red.get(g).copied().unwrap_or(false) || sorted.iter().any(|s| s.0 == g)) {
            return None;
        }
        let keys = sorted
            .iter()
            .map(|&(g, desc, nulls_first)| Some(self.group_key(self.groups.get(g)?, desc, nulls_first, ctx)))
            .collect::<Option<Vec<_>>>()?;
        Some((keys, e.incr))
    }

    #[inline(never)]
    fn start_stream(&mut self, ctx: &ExecCtx) -> Result<Option<Stream>> {
        let colls = nondeterministic_keys(&self.groups, ctx);
        match &self.input {
            Some(input) if self.streams(input, &colls, ctx) => {}
            Some(input) => {
                let Some((keys, presorted)) = self.incr_stream(input, &colls, ctx) else {
                    return self.sorted_stream(&colls, ctx);
                };
                let Some(crate::sql::plan::Plan::Agg { input: plan_in, .. }) = self.plan.as_deref() else {
                    return self.sorted_stream(&colls, ctx);
                };
                let types = self.input_types(plan_in);
                // (EXPLAIN shows that sort with its input's key: its sorts' figures go there, the
                // rows it returns to the key after it.)
                let counted = ctx.instrumented().then(|| super::nodes::shown_key(plan_in));
                let input = self.input.take().unwrap();
                let input = super::nodes::sort_presorted(input, &keys, types, self.sort_held(), presorted, counted, ctx);
                return Ok(Some(Stream {
                    input,
                    parts: false,
                    share: shared_states(&self.aggs, None),
                    presorted: Vec::new(),
                    key: Vec::new(),
                    open: None,
                    pending: None,
                    ready: Default::default(),
                    done: false,
                }));
            }
            None => return Ok(None),
        }
        let mut input = self.input.take().unwrap();
        let parts = self.partial_run(&mut input, &colls, false, true, false, ctx)?;
        Ok(Some(Stream {
            input,
            parts,
            share: shared_states(&self.aggs, None),
            presorted: Vec::new(),
            key: Vec::new(),
            open: None,
            pending: None,
            ready: Default::default(),
            done: false,
        }))
    }

    /// A new group's states in a `Stream`: the aggregates fed presorted marked so.
    #[inline(always)]
    fn stream_states(&self, key: &[Value], presorted: &[usize], ctx: &ExecCtx) -> Result<Vec<AggState>> {
        let mut states = self.states(key, ctx)?;
        for &p in presorted {
            states[p].set_presorted();
        }
        Ok(states)
    }

    fn finish_streamed(&self, (key, mut states): (Vec<Value>, Vec<AggState>), share: &[Option<usize>], ctx: &ExecCtx) -> Result<Row> {
        copy_shared(share, &mut states);
        let mut row = key;
        for (a, st) in self.aggs.iter().zip(states) {
            row.push(finish(a, st, ctx)?);
        }
        Ok(row)
    }

    fn stream_feed(&self, s: &mut Stream, row: &[Value], ctx: &ExecCtx) -> Result<()> {
        let Some((_, states)) = s.open.as_mut() else { return Ok(()) };
        for ((a, st), sh) in self.aggs.iter().zip(states.iter_mut()).zip(&s.share) {
            if sh.is_none() {
                feed(a, st, row, ctx)?;
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn stream_step(&self, s: &mut Stream, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if let Some(g) = s.ready.pop_front() {
                return self.finish_streamed(g, &s.share, ctx).map(Some);
            }
            if let Some(row) = s.pending.take() {
                self.stream_feed(s, &row, ctx)?;
                continue;
            }
            if s.done {
                return Ok(None);
            }
            let row = match s.parts {
                true => match s.input.next_item(ctx)? {
                    None => None,
                    Some(super::pipe::Item::Row(row, _)) => Some(row),
                    Some(super::pipe::Item::Part(p)) => {
                        // (Its groups in order; the first may go on with the open one.)
                        let (mut it, mut k, mut st) = (p.groups.into_groups(), Vec::new(), Vec::new());
                        while it.next(&mut k, &mut st) {
                            if s.open.as_ref().is_none_or(|(open, _)| *open != k) {
                                // (Parts: never a sorted stream's, nothing presorted.)
                                let states = self.states(&k, ctx)?;
                                if let Some(g) = s.open.replace((std::mem::take(&mut k), states)) {
                                    s.ready.push_back(g);
                                }
                            }
                            if let Some((_, states)) = s.open.as_mut() {
                                for (a, x) in states.iter_mut().zip(st.drain(..)) {
                                    a.acc.merge(x)?;
                                }
                            }
                        }
                        continue;
                    }
                },
                false => s.input.next(ctx)?,
            };
            // (A grouping with no aggregates is PostgreSQL's Group: ExecGroup returns a group's
            // row at its first row and reads on only when asked for the next, so a LIMIT above
            // stops it a group earlier than a GroupAggregate.)
            let group_only = self.aggs.is_empty() && !s.parts;
            let Some(row) = row else {
                s.done = true;
                let last = s.open.take();
                if !group_only {
                    s.ready.extend(last);
                }
                continue;
            };
            ctx.check()?;
            s.key.clear();
            for g in &self.groups {
                s.key.push(eval(g, &row, ctx)?);
            }
            if s.open.as_ref().is_some_and(|(open, _)| *open == s.key) {
                self.stream_feed(s, &row, ctx)?;
                continue;
            }
            let key = std::mem::replace(&mut s.key, Vec::with_capacity(self.groups.len()));
            if group_only {
                s.open = Some((key.clone(), Vec::new()));
                return Ok(Some(key));
            }
            // (The last group is finished before the new one's first row is fed, as
            // Postgres finalizes it first.)
            let states = self.stream_states(&key, &s.presorted, ctx)?;
            s.pending = Some(row);
            if let Some(g) = s.open.replace((key, states)) {
                return self.finish_streamed(g, &s.share, ctx).map(Some);
            }
        }
    }
}

impl AggNode {
    /// A plain DISTINCT over its input in its keys' order (`nodes::UniqueNode`) read through the
    /// parts path, as a grouping on every column with no aggregates (`SELECT m FROM t GROUP BY m`'s
    /// Group): its groups streamed in the input's order, so its rows are the Unique's, each once.
    /// Refused (`partial_run`: no parts), the input comes back unread for the Unique's own path.
    pub(super) fn parts_for_distinct(input: BoxNode, types: &[crate::types::DataType], ctx: &ExecCtx) -> Result<std::result::Result<BoxNode, BoxNode>> {
        let groups: Vec<crate::sql::expr::Expr> = types.iter().enumerate().map(|(c, t)| crate::sql::expr::Expr::Col(c, t.clone())).collect();
        let colls = nondeterministic_keys(&groups, ctx);
        let mut node = AggNode::new(input, groups, None, Vec::new());
        let mut input = node.input.take().unwrap();
        // (A key compared under a normalisation, a nondeterministic collation's or a trimmed
        // bpchar's: the parts would group on the normalised value, not as the Unique does.)
        if colls.iter().any(Option::is_some) {
            return Ok(Err(input));
        }
        if !node.partial_run(&mut input, &colls, false, true, false, ctx)? {
            return Ok(Err(input));
        }
        node.stream = Some(Box::new(Stream {
            input,
            parts: true,
            share: shared_states(&[], None),
            presorted: Vec::new(),
            key: Vec::new(),
            open: None,
            pending: None,
            ready: Default::default(),
            done: false,
        }));
        Ok(Ok(Box::new(node)))
    }
}

/// The key a sort below a grouping sorts grouping expression `g` on: `g` without the
/// binder's mark of its collation (`Binder::nondeterministic_key`: the sort's tuple holds
/// the column itself, as PostgreSQL's does; left on, the key was a value computed and put
/// after the tuple's columns, 4 bytes a tuple more on tape, and the runs ended elsewhere),
/// ordered under that collation (`coll_lt`). `below`: the grouping's input plan.
pub(super) fn group_sort_key(
    g: &crate::sql::expr::Expr,
    desc: bool,
    nulls_first: bool,
    below: Option<&crate::sql::plan::Plan>,
    ctx: &ExecCtx,
) -> SortKey {
    SortKey { expr: unmarked(g).clone(), desc, nulls_first, using: coll_lt(g, below, ctx) }
}

/// Grouping expression `g` without the binder's mark of its collation.
fn unmarked(g: &crate::sql::expr::Expr) -> &crate::sql::expr::Expr {
    match g {
        crate::sql::expr::Expr::Collate(x, _, -1) => x,
        g => g,
    }
}

/// The "less than" a sort on `e` orders by when `e`'s collation doesn't sort by bytes: the
/// Sort PostgreSQL puts below a grouping orders its keys under their collations, so the
/// groups come in that order, a group's rows in the sort's, and a group of values a
/// nondeterministic collation finds equal shows the first of them so. The collation is the
/// one the binder marked `e` with (a nondeterministic one, `sort_collations`), or, of a
/// column of the plan `below` (the grouping's input) or a value computed of them, what that
/// derives as far as it is found (`paths::colls`). An enum orders by its labels' places, not their names, a composite by its fields under
/// theirs (`collation::for_type`), as the binder gives an ORDER BY key of one. None: by the
/// values' own order (`SortKey::using` unset, the sorts' packed keys).
pub(super) fn coll_lt(e: &crate::sql::expr::Expr, below: Option<&crate::sql::plan::Plan>, ctx: &ExecCtx) -> Option<Arc<FuncDef>> {
    use crate::sql::expr::Expr as E;
    let ty = e.ty();
    let c = match e {
        E::Collate(..) => sort_collations(std::slice::from_ref(e), ctx).pop()??,
        E::Col(j, _) if ty.collatable() => {
            let below = below?;
            let name = super::nodes::column_collation(below, *j, ctx).or_else(|| crate::sql::binder::optimize::output_collation(below, *j));
            // (One that goes by varchar's made class is marked: the binder's `tells_apart`. A semi join's Unique goes by its `=`, text's.)
            string_order(&ctx.catalog(), name.as_deref(), as_text(&ty))?
        }
        e if ty.collatable() => string_order(&ctx.catalog(), crate::sql::paths::colls::run_expr_collation(below?, e, ctx).as_deref(), as_text(&ty))?,
        _ => sort_collations(std::slice::from_ref(e), ctx).pop()??,
    };
    let lt = crate::sql::binder::sort_lt(&ty).ok()?;
    Some(Arc::new(FuncDef { coll: Some(c), ..(*lt).clone() }))
}

/// `coll_lt` of output column `c`, of type `ty`, of `plan`, a DISTINCT or a set operation: by varchar's made class where that is what
/// tells its rows apart (the node says so beside its columns, or on its keys).
pub(super) fn output_lt(plan: &crate::sql::plan::Plan, c: usize, ty: &crate::types::DataType, ctx: &ExecCtx) -> Option<Arc<FuncDef>> {
    use crate::sql::expr::Expr as E;
    use crate::sql::plan::Plan;
    let mark = match plan {
        Plan::Distinct { nondet, on, .. } => nondet.get(c).cloned().flatten().or_else(|| {
            on.iter().flatten().find_map(|k| match k {
                E::Collate(x, n, _) if matches!(**x, E::Col(j, _) if j == c) => Some(n.clone()),
                _ => None,
            })
        }),
        Plan::SetOp { nondet, .. } => nondet.get(c).cloned().flatten(),
        _ => None,
    };
    match mark.and_then(|n| crate::types::collation::by_varchar_class(&ctx.catalog(), Some(&n), ty)) {
        Some(k) => Some(Arc::new(FuncDef { coll: Some(k), ..(*crate::sql::binder::sort_lt(ty).ok()?).clone() })),
        None => coll_lt(&E::Col(c, ty.clone()), Some(plan), ctx),
    }
}

/// The type whose operators compare values of `ty`: varchar has none of its own.
pub(crate) fn as_text(ty: &crate::types::DataType) -> &crate::types::DataType {
    match ty {
        T::Varchar(_) => &T::Text,
        t => t,
    }
}

/// The order of a string (or an array of them) of type `ty` under the collation named `name`
/// (None: none known) when it isn't its bytes'. A bpchar's leaves out the trailing spaces: who has
/// an order compares by it alone.
pub(crate) fn string_order(
    cat: &crate::catalog::Catalog,
    name: Option<&str>,
    ty: &crate::types::DataType,
) -> Option<Arc<crate::types::collation::Collation>> {
    use crate::types::collation;
    if let Some(c) = collation::by_varchar_class(cat, name, ty) {
        return Some(c);
    }
    if matches!(ty, T::Array(_)) && ty.own_order() {
        return collation::for_strings(collation::by_name(cat, name.unwrap_or("default"))?, ty);
    }
    let c = collation::for_order(cat, name?, ty)?;
    Some(if matches!(ty, T::Bpchar(_)) { c.blank_trimmed() } else { c })
}

fn same_key(a: &SortKey, b: &SortKey) -> bool {
    a.expr.same_as(&b.expr)
        && a.desc == b.desc
        && a.nulls_first == b.nulls_first
        && a.using.as_ref().map(|f| (f.name, f.coll.as_ref().map(|c| c.name.clone())))
            == b.using.as_ref().map(|f| (f.name, f.coll.as_ref().map(|c| c.name.clone())))
}

/// The rows the tables under plan `p` hold (pg_class.reltuples; a join's sides added), as a
/// bound of its rows that needs no estimate; None where a leaf isn't a table with statistics.
fn leaf_tuples(p: &crate::sql::plan::Plan, ctx: &ExecCtx) -> Option<f64> {
    use crate::sql::plan::Plan;
    match p {
        Plan::Scan(s) => ctx.catalog().relstats.get(&s.table.oid).map(|r| r.tuples.max(0.0)),
        Plan::One | Plan::Empty { .. } => Some(1.0),
        _ => {
            let ins = crate::sql::explain::plan_inputs(p);
            if ins.is_empty() {
                return None;
            }
            ins.iter().map(|i| leaf_tuples(i, ctx)).sum()
        }
    }
}

/// A grouping run over a Sort of its whole input, its groups streamed (`Stream`, one held at a
/// time) where `run` holds every group to the end: a GroupAggregate over a Sort
/// (`AggEstimate::presort`) whose `run` sorts anyway or whose groups may pass work_mem, and
/// DISTINCT aggregates whose values may pass work_mem or beside an aggregate that sees its rows'
/// order: the input sorted once for the aggregates the order PostgreSQL picks suits
/// (`pg_presorted`; they read it as it comes), the others each sorting its own rows
/// (`Buffered::Sort`), as PostgreSQL's plan runs them. Chosen once, when the node starts; the
/// groups come out in `run`'s order. Nothing here is on `run`'s path.
impl AggNode {
    #[inline(never)]
    fn sorted_stream(&mut self, colls: &[Option<KeyNorm>], ctx: &ExecCtx) -> Result<Option<Stream>> {
        use crate::sql::plan::Plan;
        if self.sets.is_some() || colls.iter().any(Option::is_some) {
            return Ok(None);
        }
        let distinct = self.aggs.iter().any(|a| a.distinct);
        if self.groups.is_empty() && !distinct {
            return Ok(None);
        }
        let Some(plan) = self.plan.clone() else { return Ok(None) };
        let Plan::Agg { input: plan_in, .. } = &*plan else { return Ok(None) };
        if self.split(ctx) {
            return Ok(None);
        }
        let n = self.groups.len();
        // (An index scan's rows may come in a presorted aggregate's order: no Sort there.)
        let mut p: &Plan = plan_in;
        while let Plan::Project { input, .. } | Plan::Filter { input, .. } = p {
            p = input;
        }
        if n == 0 && matches!(p, Plan::Scan(s) if s.index.is_some() || matches!(s.access, crate::sql::plan::Access::Index { .. })) {
            return Ok(None);
        }
        let ordered = self.aggs.iter().any(|a| a.distinct || !a.order_by.is_empty());
        // (PostgreSQL's order also where an aggregate sees it: one whose result depends on
        // its rows' order reads them in the presorted order.)
        // (Under EXPLAIN ANALYZE too: the Sort PostgreSQL's plan has runs, for its figures.)
        let pg_order = distinct
            && (ctx.instrumented() || self.aggs.iter().any(|a| !order_insensitive(a)) || self.distinct_past_work_mem(plan_in, ctx));
        // The planner's estimate only where `run` makes it too (a grouping without DISTINCT /
        // ORDER BY aggregates: its hash table's order) or for PostgreSQL's order; a grouping
        // whose `run` sorts for its aggregates is streamed over the same sort without it.
        let e = if n > 0 && (!ordered || pg_order) { Some(super::pghash::agg_estimate(&plan, ctx)) } else { None };
        if e.as_ref().is_some_and(|e| e.presort.is_none()) {
            return Ok(None);
        }
        let asc: Vec<SortKey> =
            self.groups.iter().map(|g| self.group_key(g, false, false, ctx)).collect();
        let ascending: Vec<(usize, bool, bool)> = (0..n).map(|i| (i, false, false)).collect();
        // The groups' order out of `run` (`group_order`): the sort's must give it.
        let out_order: Option<&Vec<(usize, bool, bool)>> = match &e {
            _ if n > 0 && ordered => Some(&ascending),
            Some(e) => e.sorted.as_ref(),
            None => None,
        };
        if n > 0 && out_order.is_none() {
            return Ok(None);
        }
        let (keys, presorted, aggs) = if pg_order {
            // PostgreSQL's plan: the group keys, then the presorted aggregates' order.
            if e.as_ref().is_some_and(|e| e.presort.as_ref() != Some(&ascending)) {
                return Ok(None);
            }
            let Some((keys, best)) = self.pg_presorted(&asc, ctx) else { return Ok(None) };
            // (A DISTINCT aggregate's arguments as its ORDER BY: one not presorted sorts its own
            // values, none keeps a hash set.)
            let aggs: Vec<AggCall> = self
                .aggs
                .iter()
                .map(|a| {
                    let mut a = a.clone();
                    if a.distinct && a.order_by.is_empty() && a.def.kind == AggKind::Normal {
                        a.order_by = self.distinct_keys(&a.args, ctx);
                    }
                    a
                })
                .collect();
            (keys, best, Some(aggs))
        } else {
            if n == 0 {
                return Ok(None);
            }
            let (keys, presorted) = self.run_presort(ctx);
            let keys = match (keys, &e) {
                (Some(k), _) => k,
                // (`run` hashes the groups: sorted only when they may pass work_mem.)
                // (Under EXPLAIN ANALYZE the Sort PostgreSQL's plan has runs, for its figures.)
                (None, Some(e)) if ctx.instrumented() || self.groups_past_work_mem(e, ctx) => e
                    .presort
                    .iter()
                    .flatten()
                    .map(|&(i, desc, nulls_first)| self.group_key(&self.groups[i], desc, nulls_first, ctx))
                    .collect(),
                _ => return Ok(None),
            };
            (keys, presorted.into_iter().collect(), None)
        };
        // (The groups come out in the sort's order: `run`'s, every key that groups sorted.)
        if let Some(order) = out_order {
            let red = self.redundant_keys(ctx);
            let lead = order.iter().zip(&keys).all(|(&(i, desc, nf), k)| self.is_group_key(k, &self.groups[i], desc, nf, ctx));
            if keys.len() < order.len() || !lead || !(0..n).all(|g| red.get(g).copied().unwrap_or(false) || order.iter().any(|o| o.0 == g)) {
                return Ok(None);
            }
        }
        if let Some(a) = aggs {
            self.aggs = a;
        }
        let mut input = self.input.take().unwrap();
        let types = self.input_types(plan_in);
        // (EXPLAIN shows that Sort with its input's key: the tuplesort's figures go there.)
        let counted = ctx.instrumented().then_some(Arc::as_ptr(plan_in) as usize);
        let held = self.sort_held();
        let target = self.sort_tuple(1, &keys, held.as_deref(), ctx);
        // A single integer column sorted for every transition can stay a
        // one-column row all the way through feed. Only remap the calls
        // once the scan has supplied the sort and no group key needs it.
        use crate::sql::expr::Expr;
        let input = if n == 0 && counted.is_none() && target.is_none()
            && let Some([c]) = held.as_deref()
            && let [key] = keys.as_slice()
            && let Some(ty @ (T::Int2 | T::Int4 | T::Int8)) = types.get(*c)
            && matches!(&key.expr, Expr::Col(i, t) if i == c && t == ty)
            && self.aggs.iter().all(|a| a.distinct && a.filter.is_none() && a.direct.is_empty()
                && matches!(a.args.as_slice(), [Expr::Col(i, t)] if i == c && t == ty))
            && let Some(sorted) = super::nodes::sort_stored_column(&mut input, *c, key, ctx)?
        {
            for a in &mut self.aggs {
                a.args[0] = Expr::Col(0, ty.clone());
                for k in &mut a.order_by {
                    k.expr = a.args[0].clone();
                }
            }
            sorted
        } else {
            super::nodes::sort_all_as(input, &keys, types, held, target.as_deref(), counted, ctx)?
        };
        let share = shared_with(&self.aggs, |j| presorted.contains(&j));
        // (No groups: the one group open from the start, so empty input still makes its row.)
        let open = if n == 0 { Some((Vec::new(), self.stream_states(&[], &presorted, ctx)?)) } else { None };
        Ok(Some(Stream { input, parts: false, share, presorted, key: Vec::new(), open, pending: None, ready: Default::default(), done: false }))
    }

    /// Whether a DISTINCT aggregate's values may pass work_mem as a sort counts them (56
    /// bytes a value: a SortTuple and its datum): the input's estimated rows, every group's
    /// together (the planner's group estimates of computed keys are no bound: `a % 3` over
    /// 20,000 rows estimates 7,000). The tables under the input bound its rows first
    /// (reltuples), so an input over small tables needs no estimate of its own.
    fn distinct_past_work_mem(&self, plan_in: &Arc<crate::sql::plan::Plan>, ctx: &ExecCtx) -> bool {
        let wm = super::workmem::work_mem(ctx) as f64;
        if leaf_tuples(plan_in, ctx).is_some_and(|t| t * 56.0 <= wm) {
            return false;
        }
        super::pghash::input_rows(plan_in, ctx) * 56.0 > wm
    }

    /// Whether a hashed grouping's groups may pass work_mem: its estimated groups' entries
    /// (hash_agg_entry_size, as `hash_spill` sizes them).
    fn groups_past_work_mem(&self, e: &super::pghash::AggEstimate, ctx: &ExecCtx) -> bool {
        // (First with every aggregate a transition of its own: a bound needing none of
        // agg_transitions' matching, which formats each aggregate's expressions.)
        let wm = super::workmem::work_mem(ctx) as f64;
        let space: f64 = self.aggs.iter().map(crate::sql::paths::parallel::agg_call_space).sum();
        let bound = super::pghash::AggSizing { input_width: e.input_width, num_trans: self.aggs.len(), trans_space: space, num_hashes: 1, total_groups: e.rows };
        if bound.entry_size() * e.rows <= wm {
            return false;
        }
        let (num_trans, trans_space) = crate::sql::paths::parallel::agg_transitions(&self.aggs);
        let sizing = super::pghash::AggSizing { input_width: e.input_width, num_trans, trans_space, num_hashes: 1, total_groups: e.rows };
        sizing.entry_size() * e.rows > super::workmem::work_mem(ctx) as f64
    }

    /// The DISTINCT / ORDER BY aggregate over something volatile that has the input sorted by the
    /// grouping keys, no more (a grouping with such an aggregate isn't hashed): what it reads is
    /// computed over the rows in that order.
    fn sorted_for_groups(&self) -> Option<&AggCall> {
        self.aggs.iter().find(|a| !self.groups.is_empty() && (a.distinct || !a.order_by.is_empty()) && !a.def.kind.is_ordered() && volatile_keys(a))
    }

    /// The input sort `run` puts below this grouping for its DISTINCT / ORDER BY aggregates
    /// and the aggregate it feeds presorted, as `run` finds them. (Not the Sort `run` also
    /// makes for keys that show alike or aggregates that see their rows' order: there `run`
    /// runs when the groups fit, its own code untouched; past work_mem the grouping is streamed
    /// over the Sort, the same rows.)
    fn run_presort(&self, ctx: &ExecCtx) -> (Option<Vec<SortKey>>, Option<usize>) {
        let presortable = |a: &AggCall| {
            (a.distinct || !a.order_by.is_empty())
                && !hash_distinct(a)
                && !volatile_keys(a)
                && (a.filter.is_none()
                    || a.args.iter().chain(a.order_by.iter().map(|k| &k.expr)).all(|e| {
                        let mut e = e;
                        while let crate::sql::expr::Expr::Relabel(x, _) = e {
                            e = x;
                        }
                        matches!(e, crate::sql::expr::Expr::Col(..) | crate::sql::expr::Expr::Const(..))
                    }))
        };
        let presorted_agg = self.aggs.iter().position(presortable).filter(|&p| {
            let a = &self.aggs[p];
            !a.def.kind.is_ordered()
                && (a.distinct != !a.order_by.is_empty())
                && !(a.distinct && nondeterministic_keys(&a.args, ctx).iter().any(Option::is_some))
        });
        let presort = self.aggs.iter().find(|a| presortable(a) && (presorted_agg.is_some() || !self.groups.is_empty())).or_else(|| self.sorted_for_groups()).map(|a| {
            let mut keys: Vec<SortKey> =
                self.groups.iter().map(|g| self.group_key(g, false, false, ctx)).collect();
            if volatile_keys(a) {
                return keys;
            }
            if a.distinct {
                keys.extend(self.distinct_keys(&a.args, ctx));
            } else {
                keys.extend(a.order_by.iter().cloned());
            }
            keys
        });
        (presort, presorted_agg)
    }

    /// The tuple of the Sort PostgreSQL's plan has below this grouping, make_group_input_target's
    /// list: the grouping keys as they are computed, then the columns the aggregates read
    /// (and a presorted aggregate's computed sort key after those). A column only a computed
    /// key reads is none of it, and a tuple of one column is sorted as a datum
    /// (`ExtSort::layout`: what the tuplesort counts of a tuple, and so where it leaves
    /// work_mem). `held`: the columns the sort holds (`sort_held`).
    ///
    /// Made once a statement for the pre-sort at `site` (0: `run`'s, 1: the streamed
    /// grouping's; their keys aren't the same, and a node can sort through either) and kept
    /// with the plan node's estimate, in both forms the sort may hold its rows in: a grouping
    /// in a correlated sub-select runs once a row of the enclosing query, its node made anew
    /// each time, and builds nothing again. None where every key is a column: the list is
    /// then the held columns, which is what the sort counts without it.
    fn sort_tuple(
        &self,
        site: usize,
        keys: &[SortKey],
        held: Option<&[usize]>,
        ctx: &ExecCtx,
    ) -> Option<std::rc::Rc<SortTuple>> {
        use crate::sql::expr::Expr as E;
        fn bare(mut e: &E) -> &E {
            while let E::Collate(x, ..) | E::Relabel(x, _) = e {
                e = x;
            }
            e
        }
        // (Asked first, and of the keys alone: the usual grouping needs no list, and no
        // estimate looked up for one.)
        if keys.iter().all(|k| matches!(bare(&k.expr), E::Col(..))) {
            return None;
        }
        let est = super::pghash::agg_estimate(self.plan.as_ref()?, ctx);
        est.sort_tuples[site]
            .get_or_init(|| {
                let held = held?;
                // (The grouping keys lead the sort's; a presorted aggregate's follow them. A
                // computed one of those is a junk entry after the columns, as
                // prepare_sort_from_pathkeys adds it.)
                let ngroups = self.groups.len().min(keys.len());
                let mut t: Vec<E> = Vec::new();
                for k in &keys[..ngroups] {
                    if !t.iter().any(|x| x.same_as(&k.expr)) {
                        t.push(k.expr.clone());
                    }
                }
                for a in &self.aggs {
                    for e in a.direct.iter().chain(&a.args).chain(a.order_by.iter().map(|k| &k.expr)).chain(a.filter.iter()) {
                        e.walk(&mut |x| {
                            if let E::Col(i, _) = x
                                && !t.iter().any(|y| matches!(bare(y), E::Col(j, _) if j == i))
                            {
                                t.push(x.clone());
                            }
                        });
                    }
                }
                for k in &keys[ngroups..] {
                    if !t.iter().any(|x| bare(x).same_as(bare(&k.expr))) {
                        t.push(k.expr.clone());
                    }
                }
                // (And over the held rows, the form the sort usually has them in: each column
                // by its place among `held`, as the sort remaps its keys.)
                let place = |c: usize| held.iter().position(|h| *h == c).unwrap_or(usize::MAX);
                let over_held = t.iter().map(|e| e.clone().remap_cols(&place)).collect();
                Some(std::rc::Rc::new((t, over_held)))
            })
            .clone()
    }

    /// The columns a Sort below this grouping holds, as make_group_input_target lists them:
    /// the grouping keys', then each aggregate's direct arguments, arguments, ORDER BY and
    /// FILTER, each column at its first appearance (`run`'s). None: every column.
    fn sort_held(&self) -> Option<Vec<usize>> {
        use crate::sql::expr::Expr as E;
        let mut cols: Vec<usize> = Vec::new();
        let mut ok = true;
        let mut add = |e: &E| {
            e.walk(&mut |x| match x {
                E::Col(i, _) => {
                    if !cols.contains(i) {
                        cols.push(*i);
                    }
                }
                E::Xml(_) | E::Srf(..) | E::Agg(..) | E::Window(..) | E::Grouping(_) => ok = false,
                _ => {}
            })
        };
        for g in &self.groups {
            add(g);
        }
        for a in &self.aggs {
            if a.user.is_some() {
                return None;
            }
            for e in a.direct.iter().chain(&a.args).chain(a.order_by.iter().map(|k| &k.expr)).chain(a.filter.iter()) {
                add(e);
            }
        }
        ok.then_some(cols)
    }

    /// PostgreSQL's presorted aggregates (adjust_group_pathkeys_for_groupagg): of the DISTINCT
    /// / ORDER BY aggregates (not ordered-set ones; with a FILTER only over plain columns and
    /// constants; none with a volatile key), the order after the group keys that suits the
    /// most, found as its passes find it; the sort's keys and the aggregates fed in that order
    /// (every copy of one). None: one this can't feed so (DISTINCT with ORDER BY, or under a
    /// nondeterministic collation).
    fn pg_presorted(&self, group_keys: &[SortKey], ctx: &ExecCtx) -> Option<(Vec<SortKey>, Vec<usize>)> {
        use crate::sql::expr::Expr as E;
        // (Each distinct aggregate, AggInfo: its copies and its pathkeys, group keys first.)
        let mut cands: Vec<(Vec<usize>, Vec<SortKey>)> = Vec::new();
        for (i, a) in self.aggs.iter().enumerate() {
            if !(a.distinct || !a.order_by.is_empty()) || a.def.kind != AggKind::Normal {
                continue;
            }
            if a.distinct && (!a.order_by.is_empty() || nondeterministic_keys(&a.args, ctx).iter().any(Option::is_some)) {
                return None;
            }
            let id = format!("{a:?}");
            if let Some(c) = cands.iter_mut().find(|c| format!("{:?}", self.aggs[c.0[0]]) == id) {
                c.0.push(i);
                continue;
            }
            if a.filter.is_some()
                && !a.args.iter().all(|e| {
                    let e = match e {
                        E::Relabel(x, _) | E::Cast(x, _, _, false) => &**x,
                        e => e,
                    };
                    matches!(e, E::Col(..) | E::Const(..))
                })
            {
                continue;
            }
            let keys = if a.distinct { self.distinct_keys(&a.args, ctx) } else { a.order_by.clone() };
            if keys.iter().any(|k| k.expr.is_volatile()) {
                continue;
            }
            let mut pk: Vec<SortKey> = group_keys.to_vec();
            for k in keys {
                if (k.expr.columns().is_empty() && !k.expr.has_outer_refs()) || pk.iter().any(|x| same_key(x, &k)) {
                    continue;
                }
                pk.push(k);
            }
            cands.push((vec![i], pk));
        }
        let prefix = |short: &[SortKey], long: &[SortKey]| short.len() <= long.len() && short.iter().zip(long).all(|(a, b)| same_key(a, b));
        let mut unprocessed: Vec<usize> = (0..cands.len()).collect();
        let (mut best, mut best_keys): (Vec<usize>, Vec<SortKey>) = (Vec::new(), group_keys.to_vec());
        while unprocessed.len() > best.len() {
            let mut cur: Option<Vec<SortKey>> = None;
            let mut taken = Vec::new();
            for &c in &unprocessed {
                let pk = &cands[c].1;
                match &cur {
                    None => {
                        cur = Some(pk.clone());
                        taken.push(c);
                    }
                    Some(k) if prefix(k, pk) => {
                        cur = Some(pk.clone());
                        taken.push(c);
                    }
                    Some(k) if prefix(pk, k) => taken.push(c),
                    Some(_) => {}
                }
            }
            unprocessed.retain(|c| !taken.contains(c));
            if taken.len() > best.len() {
                best = taken;
                best_keys = cur.unwrap_or_default();
            }
        }
        let mut aggs: Vec<usize> = best.iter().flat_map(|&c| cands[c].0.iter().copied()).collect();
        aggs.sort_unstable();
        Some((best_keys, aggs))
    }
}

/// Whether every expression of projection `proj` that computes something (not a column or a
/// constant) is read by one of `exprs` whatever the row: so the workers computing those
/// (`through_projection`) compute it for every row, as the projection would, and an error
/// it raises isn't skipped (one read only in a CASE branch or an AND's operand might be).
fn projection_read_always<'a>(proj: &[crate::sql::expr::Expr], exprs: impl Iterator<Item = &'a crate::sql::expr::Expr>) -> bool {
    use crate::sql::expr::Expr;
    let mut read = vec![false; proj.len()];
    for e in exprs {
        let mut cond = false;
        e.walk(&mut |x| {
            if matches!(
                x,
                Expr::And(..) | Expr::Or(..) | Expr::Case { .. } | Expr::Coalesce(..) | Expr::InList(..) | Expr::ArrayOp { .. } | Expr::Subquery(..)
            ) {
                cond = true;
            }
        });
        match e {
            Expr::Col(i, _) => {
                if let Some(r) = read.get_mut(*i) {
                    *r = true;
                }
            }
            _ if !cond => {
                for i in e.columns() {
                    if let Some(r) = read.get_mut(i) {
                        *r = true;
                    }
                }
            }
            _ => {}
        }
    }
    proj.iter().zip(&read).all(|(p, r)| *r || matches!(p, Expr::Col(..) | Expr::Const(..)))
}

/// `e` over a projection's input row: its columns replaced by the projection's expressions
/// (None: a column it doesn't have).
pub(super) fn through_projection(e: &crate::sql::expr::Expr, proj: &[crate::sql::expr::Expr]) -> Option<crate::sql::expr::Expr> {
    use crate::sql::expr::Expr;
    let mut ok = true;
    let out = e
        .clone()
        .transform(&mut |x| {
            Ok(match x {
                Expr::Col(i, t) => match proj.get(i) {
                    // (A column that stays a column keeps its type: the one below may have
                    // been made without it, a join's projection restoring its columns'
                    // order, and `pg_typeof` reads the outer one's.)
                    Some(Expr::Col(j, pt)) => Expr::Col(*j, if matches!(t, crate::types::DataType::Unknown) { pt.clone() } else { t }),
                    Some(p) => p.clone(),
                    None => {
                        ok = false;
                        Expr::Col(i, t)
                    }
                },
                x => x,
            })
        })
        .ok()?;
    ok.then_some(out)
}

/// Whether an aggregate's result is the same whatever order its rows come in (counts,
/// exact sums and averages, min / max of types whose equal values are the same).
/// Whether two equal values of type `t` can look different (interval_eq, numeric_eq,
/// float8eq over -0 / 0, jsonb's numbers, arrays and ranges of them).
/// Whether equal values of group key `g` (compared as `coll` has them) always look alike, so
/// that its group shows the same value whichever of its rows comes first.
fn shows_alike(g: &crate::sql::expr::Expr, coll: Option<&KeyNorm>, proj: Option<&[crate::sql::expr::Expr]>) -> bool {
    match coll {
        None => !key_equal_apart(g, proj),
        // (A char(n) value is always padded to n: equal ones are the same string.)
        Some(KeyNorm::Bpchar(None)) => {
            let ty = match (g, proj) {
                (crate::sql::expr::Expr::Col(i, _), Some(p)) => p.get(*i).map_or_else(|| g.ty(), |e| e.ty()),
                _ => g.ty(),
            };
            matches!(ty, crate::types::DataType::Bpchar(n) if n > 0)
        }
        Some(_) => false,
    }
}

/// Whether a group key's values may be equal and look different (`equal_apart` of its type,
/// unless the expression only makes whole numbers: EXTRACT of a date's field; a column of
/// the projection `proj` below, its expression).
fn key_equal_apart(e: &crate::sql::expr::Expr, proj: Option<&[crate::sql::expr::Expr]>) -> bool {
    // (Under its relabelings and the SQL syntax it was written in: EXTRACT(year FROM d).)
    let mut x = e;
    while let crate::sql::expr::Expr::Relabel(y, _) | crate::sql::expr::Expr::SqlSyntax(y) = x {
        x = y;
    }
    if let (crate::sql::expr::Expr::Col(i, _), Some(p)) = (x, proj)
        && let Some(y) = p.get(*i)
    {
        return key_equal_apart(y, None);
    }
    if let crate::sql::expr::Expr::Call(def, args, _) = x
        && let [_, arg] = &args[..]
        && crate::sql::func::datetime::extracts_whole(def.imp, &arg.ty())
    {
        return false;
    }
    equal_apart(&e.ty())
}

fn equal_apart(t: &crate::types::DataType) -> bool {
    use crate::types::DataType as D;
    match t {
        D::Interval(..) | D::Numeric(_) | D::Float4 | D::Float8 | D::Jsonb => true,
        D::Array(e) => equal_apart(e),
        _ => false,
    }
}

// (Inlined: `run`'s and `sorted_stream`'s.)
#[inline(always)]
fn order_insensitive(a: &AggCall) -> bool {
    use crate::types::DataType as D;
    if a.user.is_some() || a.distinct || !a.order_by.is_empty() {
        return a.user.is_none() && (a.distinct || !a.order_by.is_empty());
    }
    let arg = a.arg_types.first();
    match a.def.sig.name {
        "count" | "bool_and" | "bool_or" | "every" | "bit_and" | "bit_or" | "bit_xor" => true,
        "sum" | "avg" => arg.is_some_and(|t| matches!(t, D::Int2 | D::Int4 | D::Int8 | D::Numeric(_))),
        // (A string by its bytes too, equal ones being the same bytes: with no ordering
        // operator of its own, `AggCall::cmp`, which the binder gives a min / max under a
        // collation that doesn't sort by bytes, a column's or the database's. A varchar's
        // and a name's argument is text by here. Not a bpchar: 'ab' and 'ab  ' are equal.)
        "min" | "max" => arg.is_some_and(|t| {
            matches!(t, D::Int2 | D::Int4 | D::Int8 | D::Date | D::Timestamp(_) | D::Timestamptz(_) | D::Oid | D::Bool)
                || (a.cmp.is_none() && matches!(t, D::Text | D::Bytea))
        }),
        _ => false,
    }
}

/// Sorted grouping sets' rollups (preprocess_grouping_sets): the sets ordered by size
/// (list_sort's quicksort), split into the fewest chains of sets each containing the next
/// (extract_rollup_sets' bipartite matching), the empty sets ending the first; each chain
/// largest set first, with its sort columns (reorder_grouping_sets: the smallest set's
/// columns first, then each larger set's new ones).
pub fn rollup_chains(sets: &[Vec<usize>]) -> Vec<(Vec<usize>, Vec<usize>)> {
    // expand_grouping_sets: list_sort by length.
    let mut order: Vec<usize> = (0..sets.len()).collect();
    let mut f = |a: &usize, b: &usize| -> Result<std::cmp::Ordering> { Ok(sets[*a].len().cmp(&sets[*b].len())) };
    let mut cmp = super::pgsort::Cmp::new(&mut f);
    super::pgsort::pg_qsort(&mut order, &mut cmp);
    let empties: Vec<usize> = order.iter().copied().filter(|&i| sets[i].is_empty()).collect();
    let rest: Vec<usize> = order.iter().copied().filter(|&i| !sets[i].is_empty()).collect();
    if rest.is_empty() {
        return vec![(empties.into_iter().rev().collect(), Vec::new())];
    }
    // Distinct sets, 1-based: their original sets and the smaller ones they contain.
    let mask = |i: usize| -> Vec<usize> {
        let mut m = sets[i].clone();
        m.sort_unstable();
        m.dedup();
        m
    };
    let mut orig: Vec<Vec<usize>> = vec![Vec::new()];
    let mut masks: Vec<Vec<usize>> = vec![Vec::new()];
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new()];
    let (mut j_size, mut j) = (0usize, 0usize);
    for &si in &rest {
        let m = mask(si);
        let len = sets[si].len();
        let i = orig.len();
        let mut dup = 0;
        if j_size == len {
            dup = (j..i).find(|&k| masks[k] == m).unwrap_or(0);
        } else if j_size < len {
            j_size = len;
            j = i;
        }
        if dup > 0 {
            orig[dup].push(si);
            continue;
        }
        let adj: Vec<usize> = (1..j).rev().filter(|&k| masks[k].iter().all(|x| m.contains(x))).collect();
        orig.push(vec![si]);
        masks.push(m);
        adjacency.push(adj);
    }
    let n = orig.len() - 1;
    let (pair_uv, pair_vu) = bipartite_match(n, &adjacency);
    let mut chain_of = vec![0usize; n + 1];
    let mut nchains = 0;
    for i in 1..=n {
        let (u, v) = (pair_vu[i], pair_uv[i]);
        chain_of[i] = if u > 0 && u < i {
            chain_of[u]
        } else if v > 0 && v < i {
            chain_of[v]
        } else {
            nchains += 1;
            nchains
        };
    }
    let mut chains: Vec<Vec<usize>> = vec![Vec::new(); nchains];
    for i in 1..=n {
        chains[chain_of[i] - 1].extend(orig[i].iter().copied());
    }
    for e in empties.into_iter().rev() {
        chains[0].insert(0, e);
    }
    chains
        .into_iter()
        .map(|chain| {
            let mut cols: Vec<usize> = Vec::new();
            for &si in &chain {
                for &c in &sets[si] {
                    if !cols.contains(&c) {
                        cols.push(c);
                    }
                }
            }
            (chain.into_iter().rev().collect(), cols)
        })
        .collect()
}

/// The hashed grouping sets in the order of their hash tables (the rollups' sets, each
/// rollup's largest first), with their key columns in rollup order.
pub fn hashed_sets_order(sets: &[Vec<usize>]) -> Vec<(usize, Vec<usize>)> {
    rollup_chains(sets)
        .into_iter()
        .flat_map(|(chain, cols)| {
            chain
                .into_iter()
                .filter(|&si| !sets[si].is_empty())
                .map(|si| (si, cols.iter().copied().filter(|c| sets[si].contains(c)).collect()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// BipartiteMatch (lib/bipartite_match.c, Hopcroft-Karp) over nodes 1..=n, `adj[u]` the
/// nodes u may pair with: (pair_uv, pair_vu).
fn bipartite_match(n: usize, adj: &[Vec<usize>]) -> (Vec<usize>, Vec<usize>) {
    const INF: usize = usize::MAX;
    let mut pair_uv = vec![0usize; n + 1];
    let mut pair_vu = vec![0usize; n + 1];
    let mut dist = vec![0usize; n + 1];
    // (Adjacency lists are walked from their end.)
    fn bfs(n: usize, adj: &[Vec<usize>], pair_uv: &[usize], pair_vu: &[usize], dist: &mut [usize]) -> bool {
        let mut queue = Vec::new();
        dist[0] = INF;
        for u in 1..=n {
            if pair_uv[u] == 0 {
                dist[u] = 0;
                queue.push(u);
            } else {
                dist[u] = INF;
            }
        }
        let mut qt = 0;
        while qt < queue.len() {
            let u = queue[qt];
            qt += 1;
            if dist[u] < dist[0] {
                for &v in adj[u].iter().rev() {
                    let next = pair_vu[v];
                    if dist[next] == INF {
                        dist[next] = dist[u] + 1;
                        queue.push(next);
                    }
                }
            }
        }
        dist[0] != INF
    }
    fn dfs(u: usize, adj: &[Vec<usize>], pair_uv: &mut [usize], pair_vu: &mut [usize], dist: &mut [usize]) -> bool {
        if u == 0 {
            return true;
        }
        if dist[u] == INF {
            return false;
        }
        let next = dist[u] + 1;
        for &v in adj[u].iter().rev() {
            let w = pair_vu[v];
            if dist[w] == next && dfs(w, adj, pair_uv, pair_vu, dist) {
                pair_vu[v] = u;
                pair_uv[u] = v;
                return true;
            }
        }
        dist[u] = INF;
        false
    }
    while bfs(n, adj, &pair_uv, &pair_vu, &mut dist) {
        for u in 1..=n {
            if pair_uv[u] == 0 {
                dfs(u, adj, &mut pair_uv, &mut pair_vu, &mut dist);
            }
        }
    }
    (pair_uv, pair_vu)
}

/// Error for an aggregate used where it isn't allowed.
pub fn agg_not_allowed(context: &str) -> Error {
    Error::new(
        code::GROUPING_ERROR,
        format!("aggregate functions are not allowed in {context}"),
    )
}

/// Current result of an aggregate without buffered input (window frames growing row by row).
pub fn peek(_call: &AggCall, st: &mut AggState, ctx: &ExecCtx) -> Result<Value> {
    st.acc.result(ctx)
}

/// How a grouping key's values compare for hashing and equality, when not by their bytes.
#[derive(Clone)]
pub(crate) enum KeyNorm {
    /// Strings under a nondeterministic collation: by their sort keys.
    Coll(Arc<crate::types::collation::Collation>),
    /// bpchar: without trailing spaces (bpchareq, hashbpchar), then under the collation.
    Bpchar(Option<Arc<crate::types::collation::Collation>>),
    /// Under a made default class, or something inside is (`Collation::by_function`): by the first value the
    /// function found equal. The values so far, in its order.
    Class(Arc<crate::types::collation::Collation>, Arc<std::sync::Mutex<Vec<Value>>>),
}

impl KeyNorm {
    pub(crate) fn of(c: Option<Arc<crate::types::collation::Collation>>) -> Option<KeyNorm> {
        c.map(KeyNorm::coll)
    }

    pub(crate) fn coll(c: Arc<crate::types::collation::Collation>) -> KeyNorm {
        match c.by_function() {
            true => KeyNorm::Class(c, Default::default()),
            false => KeyNorm::Coll(c),
        }
    }
}

/// The first value of `seen` that `v` equals under `c`, or itself then.
fn first_equal(c: &crate::types::collation::Collation, seen: &std::sync::Mutex<Vec<Value>>, v: &Value) -> Value {
    if v.is_null() {
        return Value::Null;
    }
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    match seen.binary_search_by(|s| crate::types::collation::cmp_values(c, s, v)) {
        Ok(i) => seen[i].clone(),
        Err(i) => {
            seen.insert(i, v.clone());
            v.clone()
        }
    }
}

/// The grouping keys' normalizations: a nondeterministic collation's (the binder marks such
/// a key with its collation as a COLLATE), bpchar's.
pub(crate) fn nondeterministic_keys(
    keys: &[crate::sql::expr::Expr],
    ctx: &ExecCtx,
) -> Vec<Option<KeyNorm>> {
    let mut cat = None;
    keys.iter()
        .map(|k| {
            let coll = match k {
                crate::sql::expr::Expr::Collate(_, name, _) => {
                    let cat = cat.get_or_insert_with(|| ctx.catalog());
                    // (`KeyNorm::Bpchar` leaves out the spaces itself.)
                    string_order(cat, Some(name), &k.ty()).filter(|c| if matches!(k.ty(), T::Bpchar(_)) { !c.exact() } else { !c.deterministic })
                }
                // Composites with fields under nondeterministic collations.
                k if k.ty().may_sort_by_class() => {
                    let cat = cat.get_or_insert_with(|| ctx.catalog());
                    crate::types::collation::for_sort(cat, &k.ty()).filter(|c| !c.deterministic)
                }
                _ => None,
            };
            if matches!(k.ty(), T::Bpchar(_)) {
                Some(KeyNorm::Bpchar(coll))
            } else {
                coll.map(KeyNorm::coll)
            }
        })
        .collect()
}

/// The collations, when they don't sort by bytes, of keys the binder marked with theirs
/// (an implicit COLLATE).
pub(crate) fn sort_collations(
    keys: &[crate::sql::expr::Expr],
    ctx: &ExecCtx,
) -> Vec<Option<Arc<crate::types::collation::Collation>>> {
    let mut cat = None;
    keys.iter()
        .map(|k| match k {
            crate::sql::expr::Expr::Collate(_, name, _) => {
                let cat = cat.get_or_insert_with(|| ctx.catalog());
                string_order(cat, Some(name), &k.ty())
            }
            // (Composites: their fields under theirs.)
            k if k.ty().may_sort_by_class() => {
                let cat = cat.get_or_insert_with(|| ctx.catalog());
                crate::types::collation::for_sort(cat, &k.ty())
            }
            _ => None,
        })
        .collect()
}

/// A grouping key as hashing and equality see it (`KeyNorm`).
pub(crate) fn group_key(key: &[Value], colls: &[Option<KeyNorm>]) -> Vec<Value> {
    if colls.iter().all(Option::is_none) {
        return key.to_vec();
    }
    key.iter()
        .zip(colls.iter().chain(std::iter::repeat(&None)))
        .map(|(v, c)| match c {
            Some(KeyNorm::Coll(c)) => crate::types::collation::key_value(c, v),
            Some(KeyNorm::Class(c, seen)) => first_equal(c, seen, v),
            Some(KeyNorm::Bpchar(c)) => {
                let v = match v {
                    Value::Text(s) if s.ends_with(' ') => Value::text(s.trim_end_matches(' ')),
                    v => v.clone(),
                };
                match c {
                    Some(c) => crate::types::collation::key_value(c, &v),
                    None => v,
                }
            }
            None => v.clone(),
        })
        .collect()
}

/// The groups of single integer keys by their numbers (`AggNode::run`'s parts' lookups): a
/// vector indexed by the number for small non-negative ones as dense as the groups (a
/// table's ids), a map for the others.
#[derive(Default)]
struct IntGroups {
    /// `u32::MAX`: none.
    dense: Vec<u32>,
    map: super::fasthash::HashMap<i64, u32>,
    n: usize,
}

impl IntGroups {
    #[inline]
    fn get(&self, x: i64) -> Option<u32> {
        if let Some(&g) = usize::try_from(x).ok().and_then(|i| self.dense.get(i))
            && g != u32::MAX
        {
            return Some(g);
        }
        if self.map.is_empty() { None } else { self.map.get(&x).copied() }
    }

    fn insert(&mut self, x: i64, g: u32) {
        self.n += 1;
        // (At most 8 slots a group, past the first 64k.)
        let room = (self.n * 8).max(1 << 16);
        match usize::try_from(x) {
            Ok(i) if i < room => {
                if i >= self.dense.len() {
                    let len = (i + 1).max(self.dense.len() * 2).min(room);
                    self.dense.resize(len, u32::MAX);
                }
                self.dense[i] = g;
            }
            _ => {
                self.map.insert(x, g);
            }
        }
    }

    fn clear(&mut self) {
        self.dense.clear();
        self.map.clear();
        self.n = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::{flat_batch_fits, string_info_room};

    /// A StringInfo's room: the bytes and a NUL, doubled from 1024 (enlargeStringInfo).
    #[test]
    fn a_string_infos_room_doubles_from_1024() {
        for (len, room) in [(0, 1024), (1, 1024), (1023, 1024), (1024, 2048), (2047, 2048), (2048, 4096), (8191, 8192), (8192, 16384), (22_000, 32768)] {
            assert_eq!(string_info_room(len), room, "{len} bytes");
        }
    }

    /// A batch is read only when it is of the columns asked, whole rows of them.
    #[test]
    fn a_batch_of_another_width_is_an_error() {
        assert!(flat_batch_fits(0, 2, 2).is_ok());
        assert!(flat_batch_fits(2048, 2, 2).is_ok());
        assert!(flat_batch_fits(3, 3, 3).is_ok());
        // (The table's width, where two columns were asked for.)
        assert!(flat_batch_fits(4096, 4, 2).is_err());
        // (Fewer columns than asked, a row cut short, no width.)
        assert!(flat_batch_fits(1024, 1, 2).is_err());
        assert!(flat_batch_fits(5, 2, 2).is_err());
        assert!(flat_batch_fits(0, 0, 0).is_err());
        let e = flat_batch_fits(4096, 4, 2).unwrap_err();
        assert_eq!(e.code, crate::error::code::INTERNAL_ERROR);
    }
}
