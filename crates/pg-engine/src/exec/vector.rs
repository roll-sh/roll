//! Kernels over column batches (`storage::cols::ColBatch`): a scan's filter and an
//! aggregation's arguments compiled once from their row kernels (`kernel::K`) and run a
//! batch of rows at a time over typed vectors, with a selection of the rows still in play.
//!
//! Every kernel here gives exactly what its row kernel gives for the row, or `Tri::Out` for
//! a row it can't decide (an overflow, a value it doesn't hold): the caller then runs that
//! row through the row path, in its place, so what the row path would do (its kernel's
//! fallback, `eval`, its error) still happens at that row. Kernels are pure, so evaluating
//! one over a batch's rows before the next kernel changes nothing observable.

use super::kernel::{K, NumOp, num_op};
use crate::sql::func::ops::PureFn;
use crate::storage::cols::{Col, ColBatch, ColData};
use crate::types::{DataType, Value};
use std::cmp::Ordering;

/// A condition's outcome for a row: false, true, NULL, or `Out` (the row path decides).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tri {
    F,
    T,
    N,
    Out,
}

/// The bytes of a string of 8 bytes or fewer in a word, the first lowest.
#[inline]
fn word8(x: &[u8]) -> u64 {
    x.iter().enumerate().fold(0, |w, (i, &c)| w | (c as u64) << (8 * i))
}

/// `VB::StrIn`'s items as lengths and words, when none is longer than 8 bytes (NULL items
/// left out: they match nothing).
fn short_items(items: &[Option<Box<[u8]>>]) -> Option<(Box<[(usize, u64)]>, u16)> {
    let ws: Box<[(usize, u64)]> = items.iter().flatten().map(|i| (i.len() <= 8).then(|| (i.len(), word8(i)))).collect::<Option<_>>()?;
    let lens = ws.iter().fold(0u16, |m, &(n, _)| m | 1 << n);
    Some((ws, lens))
}

/// `substring(x FROM start FOR count)` of a string column (`K::Substr`; `trim`: of a bpchar
/// column cast to text, its trailing spaces gone first).
#[derive(Clone, Copy)]
pub struct Sub {
    start: i64,
    count: i64,
    trim: bool,
}

impl Sub {
    /// `x`'s substring (`string::substr_chars` of its characters, by their bytes: `x` is UTF-8).
    #[inline]
    fn of<'x>(&self, x: &'x [u8]) -> &'x [u8] {
        let x = if self.trim { crate::storage::cols::trim_spaces(x) } else { x };
        let end = self.start.saturating_add(self.count);
        let from = self.start.max(1);
        if end <= from {
            return &[];
        }
        // (Where characters `from - 1` and `end - 1` start: a byte not a continuation
        // byte starts one.)
        let (skip, stop) = (from - 1, end - 1);
        let (mut a, mut b, mut n) = (x.len(), x.len(), 0i64);
        for (i, &c) in x.iter().enumerate() {
            if c & 0xC0 != 0x80 {
                if n == skip {
                    a = i;
                }
                if n == stop {
                    b = i;
                    break;
                }
                n += 1;
            }
        }
        &x[a..b]
    }
}

/// An exact number (`K::num`'s): a column, a constant, or + − × of two.
pub enum VN {
    Col(usize),
    /// None: NULL.
    Const(Option<(i128, u32)>),
    Op(NumOp, Box<[VN; 2]>),
}

/// A row's exact number as `VN::eval` gives it (None: `Out`; Some(None): NULL).
pub type Num = Option<Option<(i128, u32)>>;

/// An operand of a date / timestamp comparison (`VB::Instant`): a date column or a
/// constant, as a number (None: NULL).
pub enum Inst {
    Date(usize),
    Const(Option<i64>),
}

/// An operand of a comparison: a column or a constant.
pub enum Leaf {
    Col(usize, DataType),
    Const(Value),
}

/// A condition.
pub enum VB {
    And(Vec<VB>),
    Or(Vec<VB>),
    Not(Box<VB>),
    /// `col IS [NOT] NULL`.
    IsNull(usize, bool),
    /// A boolean column.
    Col(usize),
    /// `K::NumCmp` over exact numbers; `f` where they don't fit (the row path then).
    NumCmp { test: fn(Ordering) -> bool, args: Box<[VN; 2]> },
    /// A string comparison of bytes (`ops::str_cmp`): column against constant, bpchar's
    /// without trailing spaces (the constant trimmed already).
    Str { test: fn(Ordering) -> bool, col: usize, k: Box<[u8]>, bp: bool, col_first: bool },
    /// `col [NOT] IN (strings)` by bytes (each item's `=` a byte comparison), and
    /// `col = ANY (array)` / `col <> ALL (array)` of strings; `sub`: of `substring(col FROM
    /// start FOR count)`'s (a bpchar column's cast to text first: without trailing spaces),
    /// TPC-H q22's country codes.
    /// `short`: every item 8 bytes or shorter, each as its length and its bytes in a word
    /// (`word8`), and the lengths they have (bit n: one of n bytes): a row's string compared
    /// with them without a `memcmp` call each, and none made a word whose length none has.
    StrIn { col: usize, items: Vec<Option<Box<[u8]>>>, short: Option<(Box<[(usize, u64)]>, u16)>, bp: bool, neg: bool, sub: Option<Sub> },
    /// `col [NOT] LIKE 'pattern'` of a text column (`K::Like`).
    Like { col: usize, pat: Box<crate::sql::func::string::LikePattern>, neg: bool },
    /// `col = ANY (array)` / `col <> ALL (array)` of exact numbers (None: a NULL item).
    NumIn { col: usize, items: Vec<Option<(i128, u32)>>, neg: bool },
    /// `col [NOT] IN (integers)` of an integer column (`K::IntIn`): the items sorted, whether
    /// one is NULL.
    IntIn { col: usize, vals: Box<[i64]>, null: bool, neg: bool },
    /// A comparison of dates, or of dates and timestamps (`ts`: as `ops::p_instant`s, a date
    /// its timestamp; else a date's day number), strict: as integers.
    Instant { test: fn(Ordering) -> bool, args: Box<[Inst; 2]>, ts: bool },
    /// Any other pure binary call returning bool over fixed-width columns and constants:
    /// each column's value made (no allocation) and `f` called, as `K::Call` calls it.
    Call { f: PureFn, args: Box<[Leaf; 2]>, strict: bool },
}

impl VN {
    pub fn compile(k: &K) -> Option<VN> {
        Some(match k {
            K::Col(i) => VN::Col(*i),
            K::Const(v) if v.is_null() => VN::Const(None),
            K::Const(v) => VN::Const(Some(super::kernel::small_num(v)?)),
            K::Num { op, args, .. } => VN::Op(*op, Box::new([VN::compile(&args[0])?, VN::compile(&args[1])?])),
            _ => return None,
        })
    }

    /// Each row of `sel`'s number into `out` (by row; None: not one, or past an i128:
    /// `Out`), a column at a time.
    pub fn eval(&self, b: &ColBatch, sel: &[u32], out: &mut [Num]) {
        match self {
            VN::Col(i) => {
                let Some(c) = col_at(b, *i) else {
                    return sel.iter().for_each(|&r| out[r as usize] = None);
                };
                macro_rules! each {
                    ($v:expr, $f:expr) => {
                        for &r in sel {
                            let r = r as usize;
                            out[r] = Some(if c.nulls[r] { None } else { Some($f($v[r])) });
                        }
                    };
                }
                match &c.data {
                    ColData::I32(v) => each!(v, |x: i32| (x as i128, 0)),
                    ColData::I64(v) => each!(v, |x: i64| (x as i128, 0)),
                    ColData::Num(v) => each!(v, |x: (i128, u32)| x),
                    _ => sel.iter().for_each(|&r| out[r as usize] = None),
                }
            }
            VN::Const(k) => sel.iter().for_each(|&r| out[r as usize] = Some(*k)),
            VN::Op(op, args) => {
                args[0].eval(b, sel, out);
                let mut y = vec![None; out.len()];
                args[1].eval(b, sel, &mut y);
                for &r in sel {
                    let r = r as usize;
                    // (Both operands before a NULL one: `K::num`'s order.)
                    out[r] = match (out[r], y[r]) {
                        (Some(Some((x, sx))), Some(Some((y, sy)))) => num_op(*op, x, sx, y, sy).map(Some),
                        (Some(_), Some(_)) => Some(None),
                        _ => None,
                    };
                }
            }
        }
    }
}

impl Inst {
    fn compile(k: &K, types: &[DataType], ts: bool) -> Option<Inst> {
        Some(match k {
            K::Col(i) if matches!(types.get(*i), Some(DataType::Date)) => Inst::Date(*i),
            K::Const(Value::Null) => Inst::Const(None),
            K::Const(Value::Date(d)) => Inst::Const(Some(if ts { crate::sql::func::ops::date_instant(*d) } else { *d as i64 })),
            K::Const(Value::Timestamp(t)) if ts => Inst::Const(Some(*t)),
            _ => return None,
        })
    }

    /// Row `r`'s number (Some(None): NULL; None: not a date column).
    #[inline]
    fn at(&self, b: &ColBatch, r: usize, ts: bool) -> Option<Option<i64>> {
        match self {
            Inst::Const(k) => Some(*k),
            Inst::Date(i) => {
                let c = col_at(b, *i)?;
                let ColData::Date(v) = &c.data else { return None };
                Some((!c.nulls[r]).then(|| if ts { crate::sql::func::ops::date_instant(v[r]) } else { v[r] as i64 }))
            }
        }
    }
}

/// Table column `i` of the batch (None: not decoded).
#[inline]
fn col_at(b: &ColBatch, i: usize) -> Option<&Col> {
    b.cols.get(i)?.as_ref()
}

/// Column `c`'s row `r` as an exact number (`Cols::num`'s).
#[inline]
fn num_at(c: &Col, r: usize) -> Option<Option<(i128, u32)>> {
    if c.nulls[r] {
        return Some(None);
    }
    Some(Some(match &c.data {
        ColData::I32(v) => (v[r] as i128, 0),
        ColData::I64(v) => (v[r] as i128, 0),
        ColData::Num(v) => v[r],
        _ => return None,
    }))
}

/// Column `c`'s row `r` (of type `ty`) as the value the row path reads (None: one this
/// doesn't make without allocating: a string, a numeric).
#[inline]
pub fn value_at(c: &Col, r: usize, ty: &DataType) -> Option<Value> {
    if c.nulls[r] {
        return Some(Value::Null);
    }
    Some(match &c.data {
        ColData::I32(v) if matches!(ty, DataType::Int2) => Value::Int2(v[r] as i16),
        ColData::I32(v) => Value::Int4(v[r]),
        ColData::I64(v) => Value::Int8(v[r]),
        ColData::F64(v) if matches!(ty, DataType::Float4) => Value::Float4(v[r] as f32),
        ColData::F64(v) => Value::Float8(v[r]),
        ColData::Bool(v) => Value::Bool(v[r]),
        ColData::Date(v) => Value::Date(v[r]),
        ColData::Values(v) if plain_const(&v[r]) => v[r].clone(),
        _ => return None,
    })
}

/// Whether a constant can stand in a `VB::Call` (a value made without allocating, or one
/// held: the constant is borrowed).
fn plain_const(v: &Value) -> bool {
    !matches!(v, Value::Ext(..) | Value::Record(_))
}

impl Leaf {
    fn compile(k: &K, types: &[DataType]) -> Option<Leaf> {
        match k {
            K::Col(i) => Some(Leaf::Col(*i, types.get(*i)?.clone())),
            K::Const(v) if plain_const(v) => Some(Leaf::Const(v.clone())),
            _ => None,
        }
    }
}

/// A string constant's bytes for a comparison (bpchar's trimmed; None inside: NULL).
fn text_const(v: &Value, bp: bool) -> Option<Option<Box<[u8]>>> {
    match v {
        Value::Null => Some(None),
        Value::Text(s) if bp => Some(Some(crate::types::text::bpchar_trim(s).as_bytes().into())),
        Value::Text(s) => Some(Some(s.as_bytes().into())),
        _ => None,
    }
}

/// Whether column `i` is a string the row path reads as `Value::Text` (its stored bytes
/// compared: `ops::str_cmp`).
fn text_col(types: &[DataType], i: usize) -> bool {
    matches!(types.get(i), Some(DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_)))
}

/// A string column's row `r` as compared (bpchar's without trailing spaces; None: not a
/// string).
#[inline]
fn text_at<'b>(c: &Col, b: &'b ColBatch, r: usize, bp: bool) -> Option<&'b [u8]> {
    if !matches!(c.data, ColData::Bytes(_)) {
        return None;
    }
    let x = c.bytes(b, r);
    Some(if bp { crate::storage::cols::trim_spaces(x) } else { x })
}

/// What `truthy` makes of a call's value.
#[inline]
fn tri_of(v: &Value) -> Tri {
    match v {
        Value::Null => Tri::N,
        Value::Bool(true) => Tri::T,
        _ => Tri::F,
    }
}

#[inline]
fn fill(sel: &[u32], out: &mut [Tri], t: Tri) {
    for &r in sel {
        out[r as usize] = t;
    }
}

/// `VB::Like` over the selected rows of a string column (out of line: `VB::eval`'s other
/// kernels keep their code). A pattern of literals and `%` only is matched on the stored
/// bytes as they are (`LikePattern::matches_bytes`: a stored string was valid when written).
#[inline(never)]
fn like_rows(c: &Col, b: &ColBatch, pat: &crate::sql::func::string::LikePattern, neg: bool, sel: &[u32], out: &mut [Tri]) {
    let bytes = pat.by_bytes();
    for &r in sel {
        let r = r as usize;
        out[r] = if c.nulls[r] {
            Tri::N
        } else {
            let s = c.bytes(b, r);
            let m = if bytes { pat.matches_bytes(s) } else { std::str::from_utf8(s).ok().and_then(|s| pat.matches(s).ok()) };
            match m {
                Some(m) if m != neg => Tri::T,
                Some(_) => Tri::F,
                None => Tri::Out,
            }
        };
    }
}

/// Two exact numbers compared at the larger scale (None: past an i128: `K::NumCmp` then
/// calls its function).
#[inline]
fn scaled_cmp(x: i128, sx: u32, y: i128, sy: u32) -> Option<Ordering> {
    if sx == sy {
        return Some(x.cmp(&y));
    }
    let s = sx.max(sy);
    let pow = |n: u32| 10i128.checked_pow(n);
    Some(x.checked_mul(pow(s - sx)?)?.cmp(&y.checked_mul(pow(s - sy)?)?))
}

/// A comparison's outcome for each ordering (by `ord`: less, equal, greater): `test` called
/// once a batch, not once a row.
#[inline]
fn outcomes(test: &fn(Ordering) -> bool) -> [Tri; 4] {
    let t = |o| if test(o) { Tri::T } else { Tri::F };
    [t(Ordering::Less), t(Ordering::Equal), t(Ordering::Greater), Tri::Out]
}

/// An ordering's place in `outcomes`.
#[inline(always)]
fn ord(o: Ordering) -> usize {
    (o as i8 + 1) as usize & 3
}

/// `VB::NumCmp` of a numeric or integer column and a constant (either side) a column at a
/// time, as the general loop gives it: a NULL N, rows of the constant's scale (or that
/// scale's, the constant rescaled once) compared as integers, other scales by `scaled_cmp`,
/// `Out` past an i128. False: not that shape, nothing written.
fn num_cmp_col_const(test: &fn(Ordering) -> bool, args: &[VN; 2], b: &ColBatch, sel: &[u32], out: &mut [Tri]) -> bool {
    let (col, k, col_first) = match args {
        [VN::Col(c), VN::Const(k)] => (*c, *k, true),
        [VN::Const(k), VN::Col(c)] => (*c, *k, false),
        _ => return false,
    };
    let Some(c) = col_at(b, col) else { return false };
    if !matches!(c.data, ColData::Num(_) | ColData::I32(_) | ColData::I64(_)) {
        return false;
    }
    let Some((k, sk)) = k else {
        fill(sel, out, Tri::N);
        return true;
    };
    let mut o = outcomes(test);
    if !col_first {
        o.swap(0, 2);
    }
    // (The constant at the scale `ks` (None: not one there), for rows of that scale.)
    let rescaled = |s: u32| if s >= sk { 10i128.checked_pow(s - sk).and_then(|p| k.checked_mul(p)) } else { None };
    let mut at = (sk, Some(k));
    let mut each = |x: i128, sx: u32| {
        if sx != at.0 {
            at = (sx, rescaled(sx));
        }
        match at.1 {
            Some(k) => o[ord(x.cmp(&k))],
            None => match scaled_cmp(x, sx, k, sk) {
                Some(x) => o[ord(x)],
                None => Tri::Out,
            },
        }
    };
    match &c.data {
        ColData::Num(v) => {
            for &r in sel {
                let r = r as usize;
                if c.nulls[r] {
                    out[r] = Tri::N;
                } else {
                    let (x, sx) = v[r];
                    out[r] = each(x, sx);
                }
            }
        }
        ColData::I32(v) => {
            for &r in sel {
                let r = r as usize;
                if c.nulls[r] {
                    out[r] = Tri::N;
                } else {
                    out[r] = each(v[r] as i128, 0);
                }
            }
        }
        ColData::I64(v) => {
            for &r in sel {
                let r = r as usize;
                if c.nulls[r] {
                    out[r] = Tri::N;
                } else {
                    out[r] = each(v[r] as i128, 0);
                }
            }
        }
        _ => unreachable!("checked above"),
    }
    true
}

/// `VB::Instant` a column at a time: each side a date column's days (as instants where `ts`)
/// or a constant, compared as integers. False: a side isn't a decoded date column, nothing
/// written (the general loop then).
fn instant_fast(test: &fn(Ordering) -> bool, args: &[Inst; 2], ts: bool, b: &ColBatch, sel: &[u32], out: &mut [Tri]) -> bool {
    enum Side<'b> {
        Col(&'b [i32], &'b [bool]),
        K(Option<i64>),
    }
    let side = |a: &Inst| match a {
        Inst::Const(k) => Some(Side::K(*k)),
        Inst::Date(i) => match col_at(b, *i) {
            Some(Col { data: ColData::Date(v), nulls, .. }) => Some(Side::Col(v, nulls)),
            _ => None,
        },
    };
    let (Some(x), Some(y)) = (side(&args[0]), side(&args[1])) else { return false };
    let o = outcomes(test);
    let at = |d: i32| if ts { crate::sql::func::ops::date_instant(d) } else { d as i64 };
    match (x, y) {
        (Side::K(None), _) | (_, Side::K(None)) => fill(sel, out, Tri::N),
        (Side::Col(v, n), Side::K(Some(k))) => {
            for &r in sel {
                let r = r as usize;
                out[r] = if n[r] { Tri::N } else { o[ord(at(v[r]).cmp(&k))] };
            }
        }
        (Side::K(Some(k)), Side::Col(v, n)) => {
            for &r in sel {
                let r = r as usize;
                out[r] = if n[r] { Tri::N } else { o[ord(k.cmp(&at(v[r])))] };
            }
        }
        (Side::Col(v, n), Side::Col(w, m)) => {
            for &r in sel {
                let r = r as usize;
                out[r] = if n[r] || m[r] { Tri::N } else { o[ord(at(v[r]).cmp(&at(w[r])))] };
            }
        }
        (Side::K(Some(x)), Side::K(Some(y))) => fill(sel, out, o[ord(x.cmp(&y))]),
    }
    true
}

impl VB {
    pub fn compile(k: &K, types: &[DataType]) -> Option<VB> {
        use crate::sql::func::ops::str_cmp;
        Some(match k {
            K::And(a) => VB::And(a.iter().map(|a| VB::compile(a, types)).collect::<Option<_>>()?),
            K::Or(a) => VB::Or(a.iter().map(|a| VB::compile(a, types)).collect::<Option<_>>()?),
            K::Not(a) => VB::Not(Box::new(VB::compile(a, types)?)),
            K::IsNull(a, neg) => match **a {
                K::Col(i) if i < types.len() => VB::IsNull(i, *neg),
                _ => return None,
            },
            K::Col(i) if matches!(types.get(*i), Some(DataType::Bool)) => VB::Col(*i),
            K::NumCmp { test, args, .. } => {
                VB::NumCmp { test: *test, args: Box::new([VN::compile(&args[0])?, VN::compile(&args[1])?]) }
            }
            K::Call { f, args, strict, ret: DataType::Bool } => {
                let str_arg = match &**args {
                    [K::Col(i), K::Const(c @ Value::Text(_))] if text_col(types, *i) => Some((*i, c, true)),
                    [K::Const(c @ Value::Text(_)), K::Col(i)] if text_col(types, *i) => Some((*i, c, false)),
                    _ => None,
                };
                if let (Some((test, bp)), Some((col, k, col_first)), true) = (str_cmp(*f), str_arg, *strict) {
                    let k = text_const(k, bp)??;
                    return Some(VB::Str { test, col, k, bp, col_first });
                }
                let inst = crate::sql::func::ops::dt_cmp(*f)
                    .map(|t| (t, true))
                    .or_else(|| str_cmp(*f).filter(|(_, bp)| !bp).map(|(t, _)| (t, false)));
                if let (Some((test, ts)), true) = (inst, *strict)
                    && let (Some(x), Some(y)) = (Inst::compile(&args[0], types, ts), Inst::compile(&args[1], types, ts))
                    && (matches!(x, Inst::Date(_)) || matches!(y, Inst::Date(_)))
                {
                    return Some(VB::Instant { test, args: Box::new([x, y]), ts });
                }
                VB::Call { f: *f, args: Box::new([Leaf::compile(&args[0], types)?, Leaf::compile(&args[1], types)?]), strict: *strict }
            }
            K::InList(x, list, neg) => {
                let K::Col(col) = **x else { return None };
                if !text_col(types, col) {
                    return None;
                }
                let mut bp = None;
                let mut items = Vec::with_capacity(list.len());
                for (item, eq) in list {
                    let (test, b) = str_cmp(*eq)?;
                    let is_eq = test(Ordering::Equal) && !test(Ordering::Less) && !test(Ordering::Greater);
                    if !is_eq || *bp.get_or_insert(b) != b {
                        return None;
                    }
                    let K::Const(v) = item else { return None };
                    items.push(text_const(v, b)?);
                }
                VB::StrIn { col, short: short_items(&items), items, bp: bp?, neg: *neg, sub: None }
            }
            K::IntIn(x, vals, null, neg) => {
                let K::Col(col) = **x else { return None };
                if !matches!(types.get(col), Some(DataType::Int2 | DataType::Int4 | DataType::Int8)) {
                    return None;
                }
                VB::IntIn { col, vals: vals.clone(), null: *null, neg: *neg }
            }
            K::Like(a, pat, neg) => match **a {
                K::Col(col) if matches!(types.get(col), Some(DataType::Text | DataType::Varchar(_))) => {
                    VB::Like { col, pat: pat.clone(), neg: *neg }
                }
                _ => return None,
            },
            K::ArrayOp(args, f, all) => {
                // (An empty array is false for ANY even for a NULL: left to the row path.)
                let [x, K::Const(Value::Array(a))] = &**args else { return None };
                if a.items.is_empty() {
                    return None;
                }
                // (A column, or a substring of a text column or of a bpchar one cast to text.)
                let (col, sub) = match x {
                    K::Col(c) => (c, None),
                    K::Substr(y, start, count) => match &**y {
                        K::Col(c) if matches!(types.get(*c), Some(DataType::Text | DataType::Varchar(_))) => {
                            (c, Some(Sub { start: *start, count: *count, trim: false }))
                        }
                        K::Cast(z, ft, _) if matches!(&**ft, (DataType::Bpchar(_), DataType::Text)) => match &**z {
                            K::Col(c) if matches!(types.get(*c), Some(DataType::Bpchar(_))) => {
                                (c, Some(Sub { start: *start, count: *count, trim: true }))
                            }
                            _ => return None,
                        },
                        _ => return None,
                    },
                    _ => return None,
                };
                let (test, bp) = str_cmp(*f)?;
                if sub.is_some() && bp {
                    return None;
                }
                let eq = test(Ordering::Equal) && !test(Ordering::Less) && !test(Ordering::Greater);
                let ne = !test(Ordering::Equal) && test(Ordering::Less) && test(Ordering::Greater);
                let neg = match (*all, eq, ne) {
                    (false, true, _) => false,
                    (true, _, true) => true,
                    _ => return None,
                };
                if text_col(types, *col) {
                    let items: Vec<_> = a.items.iter().map(|v| text_const(v, bp)).collect::<Option<_>>()?;
                    VB::StrIn { col: *col, short: short_items(&items), items, bp, neg, sub }
                } else if sub.is_none() && !bp && matches!(types.get(*col), Some(DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Numeric(_))) {
                    let num = |v: &Value| if v.is_null() { Some(None) } else { super::kernel::small_num(v).map(Some) };
                    VB::NumIn { col: *col, items: a.items.iter().map(num).collect::<Option<_>>()?, neg }
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }

    /// Whether the row path's condition this is raises no error for any row: comparisons of
    /// columns and constants, without arithmetic or other calls. A row it is `Out` for is
    /// then one the row path only decides (a value the vectors don't hold), so leaving a row
    /// out unchecked (`parscan::Pre`'s probe misses) changes nothing observable.
    pub fn total(&self) -> bool {
        let plain = |v: &VN| matches!(v, VN::Col(_) | VN::Const(_));
        match self {
            VB::And(a) | VB::Or(a) => a.iter().all(VB::total),
            VB::Not(a) => a.total(),
            VB::NumCmp { args, .. } => args.iter().all(plain),
            VB::IsNull(..)
            | VB::Col(_)
            | VB::Str { .. }
            | VB::StrIn { .. }
            | VB::Like { .. }
            | VB::NumIn { .. }
            | VB::IntIn { .. }
            | VB::Instant { .. } => true,
            VB::Call { .. } => false,
        }
    }

    /// The condition over the rows `sel` of `b`, into `out` (indexed by row).
    pub fn eval(&self, b: &ColBatch, sel: &[u32], out: &mut [Tri]) {
        match self {
            VB::And(args) | VB::Or(args) => {
                // (A row's outcome so far is the first argument's: F or Out ends an AND, T
                // or Out an OR; else it is the undecided T (F for OR), or N once an argument
                // was NULL. The rows not ended, `live`, go to the next argument, and its
                // outcome is folded in without a branch per row.)
                let (stop, rest) = if matches!(self, VB::And(_)) { (Tri::F, Tri::T) } else { (Tri::T, Tri::F) };
                let Some((first, more)) = args.split_first() else { return fill(sel, out, rest) };
                first.eval(b, sel, out);
                if more.is_empty() {
                    return;
                }
                let mut live: Vec<u32> = Vec::with_capacity(sel.len());
                live.extend(sel.iter().copied().filter(|&r| matches!(out[r as usize], Tri::T | Tri::F | Tri::N) && out[r as usize] != stop));
                let mut tmp = vec![Tri::Out; b.len];
                for a in more {
                    if live.is_empty() {
                        break;
                    }
                    a.eval(b, &live, &mut tmp);
                    let mut w = 0;
                    for i in 0..live.len() {
                        let r = live[i];
                        let (s, t) = (out[r as usize], tmp[r as usize]);
                        let ends = t == stop || t == Tri::Out;
                        out[r as usize] = if t == rest { s } else { t };
                        live[w] = r;
                        w += usize::from(!ends);
                    }
                    live.truncate(w);
                }
            }
            VB::Not(a) => {
                a.eval(b, sel, out);
                for &r in sel {
                    let o = &mut out[r as usize];
                    *o = match *o {
                        Tri::T => Tri::F,
                        Tri::F => Tri::T,
                        x => x,
                    };
                }
            }
            VB::IsNull(c, neg) => {
                let Some(c) = col_at(b, *c) else { return fill(sel, out, Tri::Out) };
                for &r in sel {
                    out[r as usize] = if c.nulls[r as usize] != *neg { Tri::T } else { Tri::F };
                }
            }
            VB::Col(c) => {
                let Some(c) = col_at(b, *c) else { return fill(sel, out, Tri::Out) };
                for &r in sel {
                    let r = r as usize;
                    out[r] = match (&c.data, c.nulls[r]) {
                        (_, true) => Tri::N,
                        (ColData::Bool(v), _) if v[r] => Tri::T,
                        _ => Tri::F,
                    };
                }
            }
            VB::NumCmp { test, args } => {
                if num_cmp_col_const(test, args, b, sel, out) {
                    return;
                }
                let mut x = vec![None; b.len];
                let mut y = vec![None; b.len];
                args[0].eval(b, sel, &mut x);
                args[1].eval(b, sel, &mut y);
                for &r in sel {
                    let r = r as usize;
                    out[r] = match (x[r], y[r]) {
                        (Some(Some((x, sx))), Some(Some((y, sy)))) => match scaled_cmp(x, sx, y, sy) {
                            Some(o) if test(o) => Tri::T,
                            Some(_) => Tri::F,
                            None => Tri::Out,
                        },
                        (Some(_), Some(_)) => Tri::N,
                        _ => Tri::Out,
                    };
                }
            }
            VB::Str { test, col, k, bp, col_first } => {
                let Some(c) = col_at(b, *col) else { return fill(sel, out, Tri::Out) };
                for &r in sel {
                    let r = r as usize;
                    out[r] = match (c.nulls[r], text_at(c, b, r, *bp)) {
                        (true, _) => Tri::N,
                        (false, Some(x)) => {
                            let o = x.cmp(k);
                            if test(if *col_first { o } else { o.reverse() }) { Tri::T } else { Tri::F }
                        }
                        (false, None) => Tri::Out,
                    };
                }
            }
            VB::StrIn { col, items, short, bp, neg, sub } => {
                let Some(c) = col_at(b, *col) else { return fill(sel, out, Tri::Out) };
                let saw_null = items.iter().any(Option::is_none);
                let (hit, miss) = if *neg { (Tri::F, Tri::T) } else { (Tri::T, Tri::F) };
                let found = |x: &[u8]| match short {
                    Some((ws, lens)) => x.len() <= 8 && (*lens >> x.len()) & 1 != 0 && {
                        let w = word8(x);
                        ws.iter().any(|&(n, iw)| n == x.len() && iw == w)
                    },
                    None => items.iter().flatten().any(|i| **i == *x),
                };
                for &r in sel {
                    let r = r as usize;
                    let x = text_at(c, b, r, *bp).map(|x| sub.map_or(x, |s| s.of(x)));
                    out[r] = match (c.nulls[r], x) {
                        (true, _) => Tri::N,
                        (false, Some(x)) if found(x) => hit,
                        (false, Some(_)) if saw_null => Tri::N,
                        (false, Some(_)) => miss,
                        (false, None) => Tri::Out,
                    };
                }
            }
            VB::Like { col, pat, neg } => {
                let Some(c) = col_at(b, *col) else { return fill(sel, out, Tri::Out) };
                if !matches!(c.data, ColData::Bytes(_)) {
                    return fill(sel, out, Tri::Out);
                }
                like_rows(c, b, pat, *neg, sel, out);
            }
            VB::NumIn { col, items, neg } => {
                let Some(c) = col_at(b, *col) else { return fill(sel, out, Tri::Out) };
                let saw_null = items.iter().any(Option::is_none);
                let (hit, miss) = if *neg { (Tri::F, Tri::T) } else { (Tri::T, Tri::F) };
                for &r in sel {
                    let r = r as usize;
                    out[r] = match num_at(c, r) {
                        None => Tri::Out,
                        Some(None) => Tri::N,
                        Some(Some((x, sx))) => {
                            let mut t = if saw_null { Tri::N } else { miss };
                            for &(y, sy) in items.iter().flatten() {
                                match scaled_cmp(x, sx, y, sy) {
                                    Some(Ordering::Equal) => {
                                        t = hit;
                                        break;
                                    }
                                    Some(_) => {}
                                    None => t = Tri::Out,
                                }
                            }
                            t
                        }
                    };
                }
            }
            VB::IntIn { col, vals, null, neg } => {
                let Some(c) = col_at(b, *col) else { return fill(sel, out, Tri::Out) };
                let (hit, miss) = if *neg { (Tri::F, Tri::T) } else { (Tri::T, Tri::F) };
                let miss = if *null { Tri::N } else { miss };
                for &r in sel {
                    let r = r as usize;
                    out[r] = match num_at(c, r) {
                        None => Tri::Out,
                        Some(None) => Tri::N,
                        Some(Some((x, 0))) => match i64::try_from(x) {
                            Ok(x) if vals.len() <= 8 && vals.contains(&x) => hit,
                            Ok(x) if vals.len() > 8 && vals.binary_search(&x).is_ok() => hit,
                            Ok(_) => miss,
                            Err(_) => Tri::Out,
                        },
                        Some(Some(_)) => Tri::Out,
                    };
                }
            }
            VB::Instant { test, args, ts } => {
                if instant_fast(test, args, *ts, b, sel, out) {
                    return;
                }
                for &r in sel {
                    let r = r as usize;
                    out[r] = match (args[0].at(b, r, *ts), args[1].at(b, r, *ts)) {
                        (Some(Some(x)), Some(Some(y))) if test(x.cmp(&y)) => Tri::T,
                        (Some(Some(_)), Some(Some(_))) => Tri::F,
                        (Some(_), Some(_)) => Tri::N,
                        _ => Tri::Out,
                    };
                }
            }
            VB::Call { f, args, strict } => {
                for &r in sel {
                    let r = r as usize;
                    fn leaf<'a>(l: &'a Leaf, b: &ColBatch, r: usize) -> Option<std::borrow::Cow<'a, Value>> {
                        match l {
                            Leaf::Col(i, ty) => value_at(col_at(b, *i)?, r, ty).map(std::borrow::Cow::Owned),
                            Leaf::Const(v) => Some(std::borrow::Cow::Borrowed(v)),
                        }
                    }
                    out[r] = match (leaf(&args[0], b, r), leaf(&args[1], b, r)) {
                        (Some(x), Some(y)) if *strict && (x.is_null() || y.is_null()) => Tri::N,
                        (Some(x), Some(y)) => match f(&x, &y, &DataType::Bool) {
                            Ok(v) => tri_of(&v),
                            Err(_) => Tri::Out,
                        },
                        _ => Tri::Out,
                    };
                }
            }
        }
    }

    /// The columns the condition reads.
    fn cols(&self, out: &mut Vec<usize>) {
        match self {
            VB::And(a) | VB::Or(a) => a.iter().for_each(|a| a.cols(out)),
            VB::Not(a) => a.cols(out),
            VB::IsNull(c, _) | VB::Col(c) | VB::Str { col: c, .. } | VB::StrIn { col: c, .. } | VB::NumIn { col: c, .. } | VB::IntIn { col: c, .. } | VB::Like { col: c, .. } => out.push(*c),
            VB::NumCmp { args, .. } => args.iter().for_each(|a| a.cols(out)),
            VB::Instant { args, .. } => out.extend(args.iter().filter_map(|a| match a {
                Inst::Date(c) => Some(*c),
                Inst::Const(_) => None,
            })),
            VB::Call { args, .. } => out.extend(args.iter().filter_map(|l| match l {
                Leaf::Col(c, _) => Some(*c),
                Leaf::Const(_) => None,
            })),
        }
    }
}

impl VN {
    fn cols(&self, out: &mut Vec<usize>) {
        match self {
            VN::Col(c) => out.push(*c),
            VN::Const(_) => {}
            VN::Op(_, a) => a.iter().for_each(|a| a.cols(out)),
        }
    }
}

/// A batch's exact numbers at one scale (`Lanes`): each live row's unscaled value, by its
/// position in the selection, none of them past `bound` in magnitude, so the loops over
/// them need no overflow checks. Held in 64 bits (`n64`, `narrow`) where every value and
/// every value computed from them fits (an i128 multiply is three, its loads and stores two).
#[derive(Default)]
pub struct Lane {
    /// The values (not `narrow`).
    v: Vec<i128>,
    /// The values (`narrow`).
    n64: Vec<i64>,
    narrow: bool,
    /// By position; empty: no NULL (a NULL's value is 0).
    pub nulls: Vec<bool>,
    pub scale: u32,
    pub bound: u128,
    /// One number for every row (Some(None): NULL), `v` and `nulls` not filled.
    konst: Option<Option<(i128, u32)>>,
}

/// The bound a lane's numbers keep under (`Lane::bound`): sums of a batch of them, and
/// their sum with another, stay well inside an i128.
pub const LANE_LIMIT: u128 = 1 << 100;

/// A lane's values (`Lane::vals`).
pub enum LaneVals<'a> {
    Narrow(&'a [i64]),
    Wide(&'a [i128]),
}

impl Lane {
    /// Its values, by position.
    pub fn vals(&self) -> LaneVals<'_> {
        match self.narrow {
            true => LaneVals::Narrow(&self.n64),
            false => LaneVals::Wide(&self.v),
        }
    }

    /// Its values as i128s (a narrow lane's widened into `tmp`).
    fn wide<'a>(&'a self, tmp: &'a mut Vec<i128>) -> &'a [i128] {
        match self.narrow {
            false => &self.v,
            true => {
                tmp.clear();
                tmp.extend(self.n64.iter().map(|&x| x as i128));
                tmp
            }
        }
    }
}

/// A node of `Lanes`: a column, a constant, or + − × of two nodes before it.
#[derive(Clone, Copy, PartialEq)]
enum LNode {
    Col(usize),
    Const(Option<(i128, u32)>),
    Op(NumOp, usize, usize),
}

/// The aggregates' numeric arguments (`AggArg::Num`) as one graph of their distinct
/// subexpressions, each computed once a batch as a lane (an operator after its operands),
/// into buffers kept from batch to batch.
pub struct Lanes {
    nodes: Vec<LNode>,
    /// By aggregate argument: its node.
    roots: Vec<Option<usize>>,
    out: Vec<Lane>,
}

impl Lanes {
    pub fn new(args: &[AggArg]) -> Lanes {
        fn add(nodes: &mut Vec<LNode>, k: &VN) -> usize {
            let n = match k {
                VN::Col(c) => LNode::Col(*c),
                VN::Const(x) => LNode::Const(*x),
                VN::Op(op, a) => {
                    let x = add(nodes, &a[0]);
                    let y = add(nodes, &a[1]);
                    LNode::Op(*op, x, y)
                }
            };
            nodes.iter().position(|m| *m == n).unwrap_or_else(|| {
                nodes.push(n);
                nodes.len() - 1
            })
        }
        let mut nodes = Vec::new();
        let roots = args
            .iter()
            .map(|a| match a {
                AggArg::Num(k) => Some(add(&mut nodes, k)),
                _ => None,
            })
            .collect();
        Lanes { nodes, roots, out: Vec::new() }
    }

    /// Whether aggregate arguments `i` and `j` are one lane (one expression).
    pub fn same(&self, i: usize, j: usize) -> bool {
        self.roots[i].is_some() && self.roots[i] == self.roots[j]
    }

    /// Aggregate argument `i`'s lane (`eval`'s).
    pub fn arg(&self, i: usize) -> &Lane {
        &self.out[self.roots[i].expect("a numeric argument")]
    }

    /// Every node's numbers over the rows `live` of `b`, exactly as `VN::eval` gives them;
    /// false where some row's isn't one a lane holds (not a number, past `LANE_LIMIT`, a
    /// scale past numeric's): the batch goes the row way then.
    pub fn eval(&mut self, b: &ColBatch, live: &[u32]) -> bool {
        self.out.resize_with(self.nodes.len(), Default::default);
        for (i, node) in self.nodes.iter().enumerate() {
            let (done, rest) = self.out.split_at_mut(i);
            if !node_lane(*node, done, &mut rest[0], b, live) {
                return false;
            }
        }
        // (An argument that is a constant: its numbers made.)
        for r in self.roots.iter().flatten() {
            let l = &mut self.out[*r];
            if let Some(k) = l.konst.take() {
                let (x, s) = k.unwrap_or((0, 0));
                l.v.clear();
                l.n64.clear();
                l.narrow = i64::try_from(x).is_ok();
                match l.narrow {
                    true => l.n64.resize(live.len(), x as i64),
                    false => l.v.resize(live.len(), x),
                }
                l.nulls.clear();
                if k.is_none() {
                    l.nulls.resize(live.len(), true);
                }
                (l.scale, l.bound) = (s, x.unsigned_abs());
            }
            if l.bound >= LANE_LIMIT {
                return false;
            }
        }
        true
    }
}

/// A bound on the magnitudes of `v`: at least the largest, at most twice it plus one (each
/// value, a negative one's magnitude less one, OR-ed together, plus one): one pass without a
/// compare per value.
#[inline]
fn bound_of(v: &[i128]) -> u128 {
    let m = v.iter().fold(0u128, |m, &x| m | (x ^ (x >> 127)) as u128);
    if v.is_empty() { 0 } else { m + 1 }
}

/// `bound_of` of 64-bit values.
#[inline]
fn bound_of64(v: &[i64]) -> u128 {
    let m = v.iter().fold(0u64, |m, &x| m | (x ^ (x >> 63)) as u64);
    if v.is_empty() { 0 } else { m as u128 + 1 }
}

/// Node `node`'s lane into `o` (its operands' in `done`); false: none.
fn node_lane(node: LNode, done: &[Lane], o: &mut Lane, b: &ColBatch, live: &[u32]) -> bool {
    o.konst = None;
    o.v.clear();
    o.n64.clear();
    o.nulls.clear();
    // (A constant's lane, or one computed to a constant, is its `konst`: not narrow.)
    o.narrow = false;
    match node {
        LNode::Const(k) => {
            o.konst = Some(k);
            let (x, s) = k.unwrap_or((0, 0));
            (o.scale, o.bound) = (s, x.unsigned_abs());
            true
        }
        LNode::Col(i) => {
            let Some(c) = col_at(b, i) else { return false };
            // (The column's vectors as slices: read through `c`'s Vecs, their pointer and length
            // were loaded again for every row, as the lane's pushes might have changed them.)
            let cn = c.nulls.as_slice();
            // (A numeric column without a NULL among the rows, an aggregate's usual argument,
            // in one pass: whether any is NULL, the scales, the 64-bit fit and the bound
            // gathered with the values, not in a pass each. One scale, every row's: a
            // product's scale is its operands' sum, so rows of other scales would give it
            // another (`other`: every row's scale xor the first's). `high`: each value's high
            // bits xor its low word's sign, 0 when every one fits 64 bits. With a NULL: the
            // arms below.)
            if let ColData::Num(x) = &c.data {
                let x = x.as_slice();
                let s = live.first().map_or(0, |&r| x[r as usize].1);
                let (mut null, mut other, mut high, mut m) = (false, 0, 0i128, 0u64);
                o.n64.extend(live.iter().map(|&r| {
                    let r = r as usize;
                    let (n, ns) = x[r];
                    null |= cn[r];
                    other |= ns ^ s;
                    high |= n ^ (n as i64 as i128);
                    let n = n as i64;
                    m |= (n ^ (n >> 63)) as u64;
                    n
                }));
                if !null {
                    if other != 0 {
                        return false;
                    }
                    o.scale = s;
                    o.narrow = high == 0;
                    if o.narrow {
                        // (`bound_of64`'s.)
                        o.bound = if live.is_empty() { 0 } else { m as u128 + 1 };
                        debug_assert_eq!(o.bound, bound_of64(&o.n64));
                    } else {
                        o.n64.clear();
                        o.v.extend(live.iter().map(|&r| x[r as usize].0));
                        o.bound = bound_of(&o.v);
                    }
                    return true;
                }
                o.n64.clear();
            }
            if live.iter().any(|&r| cn[r as usize]) {
                o.nulls.extend(live.iter().map(|&r| cn[r as usize]));
            }
            let nulls = &o.nulls;
            let null = |p: usize| !nulls.is_empty() && nulls[p];
            o.scale = 0;
            o.narrow = true;
            match &c.data {
                ColData::I32(x) => {
                    let x = x.as_slice();
                    o.n64.extend(live.iter().map(|&r| x[r as usize] as i64))
                }
                ColData::I64(x) => {
                    let x = x.as_slice();
                    o.n64.extend(live.iter().map(|&r| x[r as usize]))
                }
                // (With a NULL among the rows; without one: above.)
                ColData::Num(x) => {
                    let x = x.as_slice();
                    let mut s = None;
                    o.narrow = false;
                    for (p, &r) in live.iter().enumerate() {
                        let (n, ns) = x[r as usize];
                        if null(p) {
                            o.v.push(0);
                            continue;
                        }
                        if *s.get_or_insert(ns) != ns {
                            return false;
                        }
                        o.v.push(n);
                    }
                    o.scale = s.unwrap_or(0);
                }
                _ => return false,
            }
            o.bound = match o.narrow {
                true => bound_of64(&o.n64),
                false => bound_of(&o.v),
            };
            true
        }
        LNode::Op(op, x, y) => {
            let (x, y) = (&done[x], &done[y]);
            match (x.konst, y.konst) {
                (Some(Some((a, sa))), Some(Some((c, sc)))) => {
                    let Some((k, s)) = num_op(op, a, sa, c, sc) else { return false };
                    (o.konst, o.scale, o.bound) = (Some(Some((k, s))), s, k.unsigned_abs());
                    return true;
                }
                (Some(None), _) | (_, Some(None)) => {
                    (o.konst, o.scale, o.bound) = (Some(None), 0, 0);
                    return true;
                }
                _ => {}
            }
            let (sx, bx, sy, by) = (x.scale, x.bound, y.scale, y.bound);
            let Some((scale, fx, fy, bound)) = (|| match op {
                NumOp::Add | NumOp::Sub => {
                    let s = sx.max(sy);
                    let (fx, fy) = (10i128.checked_pow(s - sx)?, 10i128.checked_pow(s - sy)?);
                    Some((s, fx, fy, bx.checked_mul(fx as u128)?.checked_add(by.checked_mul(fy as u128)?)?))
                }
                NumOp::Mul => {
                    let s = sx + sy;
                    (s as i64 <= crate::types::numeric::DSCALE_MAX).then_some(())?;
                    Some((s, 1, 1, bx.checked_mul(by)?))
                }
            })() else {
                return false;
            };
            if bound >= LANE_LIMIT {
                return false;
            }
            (o.scale, o.bound) = (scale, bound);
            let n = live.len();
            // (In range by the bounds: no check per row. In 64 bits where the operands are
            // and every product and sum stays under 2^63: bound, its factors, a constant.)
            let k64 = |l: &Lane| l.konst.is_some_and(|k| k.is_some_and(|(k, _)| i64::try_from(k).is_ok()));
            o.narrow = bound <= i64::MAX as u128
                && i64::try_from(fx).is_ok()
                && i64::try_from(fy).is_ok()
                && (x.narrow || k64(x))
                && (y.narrow || k64(y));
            macro_rules! ops {
                ($out:expr, $t:ty, $xv:expr, $yv:expr, $fx:expr, $fy:expr) => {
                    match (x.konst, y.konst) {
                        (None, None) => {
                            let (a, c) = ($xv, $yv);
                            match op {
                                NumOp::Mul => $out.extend(a.iter().zip(c).map(|(a, c)| a.wrapping_mul(*c))),
                                NumOp::Add => $out.extend(a.iter().zip(c).map(|(a, c)| a.wrapping_mul($fx).wrapping_add(c.wrapping_mul($fy)))),
                                NumOp::Sub => $out.extend(a.iter().zip(c).map(|(a, c)| a.wrapping_mul($fx).wrapping_sub(c.wrapping_mul($fy)))),
                            }
                        }
                        (Some(Some((k, _))), None) => {
                            let k = (k as $t).wrapping_mul($fx);
                            match op {
                                NumOp::Mul => $out.extend($yv.iter().map(|c| k.wrapping_mul(*c))),
                                NumOp::Add => $out.extend($yv.iter().map(|c| k.wrapping_add(c.wrapping_mul($fy)))),
                                NumOp::Sub => $out.extend($yv.iter().map(|c| k.wrapping_sub(c.wrapping_mul($fy)))),
                            }
                        }
                        (None, Some(Some((k, _)))) => {
                            let k = (k as $t).wrapping_mul($fy);
                            match op {
                                NumOp::Mul => $out.extend($xv.iter().map(|a| a.wrapping_mul(k))),
                                NumOp::Add => $out.extend($xv.iter().map(|a| a.wrapping_mul($fx).wrapping_add(k))),
                                NumOp::Sub => $out.extend($xv.iter().map(|a| a.wrapping_mul($fx).wrapping_sub(k))),
                            }
                        }
                        _ => unreachable!("constants handled above"),
                    }
                };
            }
            if o.narrow {
                ops!(o.n64, i64, &x.n64, &y.n64, fx as i64, fy as i64);
                debug_assert_eq!(o.n64.len(), n);
            } else {
                let (mut tx, mut ty) = (Vec::new(), Vec::new());
                ops!(o.v, i128, x.wide(&mut tx), y.wide(&mut ty), fx, fy);
                debug_assert_eq!(o.v.len(), n);
            }
            let (xn, yn) = (x.konst.is_none() && !x.nulls.is_empty(), y.konst.is_none() && !y.nulls.is_empty());
            match (xn, yn) {
                (true, true) => o.nulls.extend(x.nulls.iter().zip(&y.nulls).map(|(a, c)| *a || *c)),
                (true, false) => o.nulls.extend_from_slice(&x.nulls),
                (false, true) => o.nulls.extend_from_slice(&y.nulls),
                (false, false) => {}
            }
            // (A NULL row's value: 0, as a column's.)
            for (p, null) in o.nulls.iter().enumerate() {
                if *null {
                    match o.narrow {
                        true => o.n64[p] = 0,
                        false => o.v[p] = 0,
                    }
                }
            }
            true
        }
    }
}

/// An aggregate's argument as a batch reads it.
pub enum AggArg {
    /// count(*).
    Star,
    /// count(col): whether it is NULL.
    Count(usize),
    /// A sum's or average's exact number.
    Num(VN),
    /// A float aggregate's column (float4 or float8): its values, in row order.
    Float(usize),
    /// min / max of an integer, date, float or string column (and its type).
    Best(usize, DataType),
}

/// A scan's filter and partial aggregation (`partial::Spec`) over column batches: the
/// filter (None: none), the group key columns, each aggregate's argument, and the columns
/// decoded (a mask over the table's). Or, below a hash join's probe (`probe`: its integer
/// key column, `pipe::Probe::int_key_col`), the filter and the probe's lookup only: a row
/// that passes and has candidates goes through the row path (or is joined from its columns,
/// `joined`), the others are dropped.
pub struct AggPlan {
    pub filter: Option<VB>,
    pub keys: Vec<usize>,
    /// The key columns' types.
    pub key_types: Vec<DataType>,
    pub args: Vec<AggArg>,
    pub need: Vec<bool>,
    /// Some column is needed (`need`): count(*) alone reads none.
    pub reads: bool,
    pub probe: Option<usize>,
    /// The outer columns a passed row is joined and aggregated from, decoded too
    /// (`parscan::joined_cols`; None: the row path joins it).
    pub joined: Option<Vec<usize>>,
}

impl AggPlan {
    /// The plan for a scan of columns `types` filtered by `filter` (`filtered`: it has a
    /// filter, which may be the executor thread's) aggregating by `spec` (or probing by
    /// `probe`); None where some part has no batch kernel (the row path does it all then).
    pub fn compile(
        types: &[DataType],
        filter: Option<&K>,
        filtered: bool,
        spec: Option<&super::partial::Spec>,
        probe: Option<usize>,
    ) -> Option<AggPlan> {
        use super::partial::Partial;
        let filter = match (filter, filtered) {
            (Some(f), true) => Some(VB::compile(f, types)?),
            (None, false) => None,
            _ => return None,
        };
        let (mut keys, mut args) = (Vec::new(), Vec::new());
        if let (None, Some(spec)) = (probe, spec) {
            keys = spec
                .keys
                .iter()
                .map(|k| match k {
                    K::Col(c) => Some(*c),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            for (a, _, p) in &spec.aggs {
                args.push(match (a, p) {
                    (None, Partial::Count(_)) => AggArg::Star,
                    (Some(K::Col(c)), Partial::Count(_)) => AggArg::Count(*c),
                    (Some(k), Partial::SumInt(_) | Partial::AvgInt(..) | Partial::SumNum(_)) => AggArg::Num(VN::compile(k)?),
                    (Some(K::Col(c)), Partial::Floats(_)) if matches!(types.get(*c), Some(DataType::Float4 | DataType::Float8)) => AggArg::Float(*c),
                    (Some(K::Col(c)), Partial::Best(b))
                        if !b.keep_old
                            && !b.bpchar
                            && matches!(
                                types.get(*c),
                                // (Strings too: a `Best` is min / max by the values' own
                                // order, a string's bytes'; one under a collation that
                                // doesn't sort by bytes has an operator and isn't a `Best`.)
                                Some(
                                    DataType::Int2
                                        | DataType::Int4
                                        | DataType::Int8
                                        | DataType::Date
                                        | DataType::Float4
                                        | DataType::Float8
                                        | DataType::Text
                                        | DataType::Varchar(_)
                                )
                            ) =>
                    {
                        AggArg::Best(*c, types[*c].clone())
                    }
                    _ => return None,
                });
            }
        }
        let mut cols = keys.clone();
        cols.extend(probe);
        if let Some(f) = &filter {
            f.cols(&mut cols);
        }
        for a in &args {
            match a {
                AggArg::Star => {}
                AggArg::Count(c) | AggArg::Float(c) | AggArg::Best(c, _) => cols.push(*c),
                AggArg::Num(n) => n.cols(&mut cols),
            }
        }
        // (The row's key column, after the table's, isn't decoded into a batch.)
        if cols.iter().any(|c| *c >= types.len()) {
            return None;
        }
        let mut need = vec![false; types.len()];
        for c in cols {
            need[c] = true;
        }
        let key_types = keys.iter().map(|c| types[*c].clone()).collect();
        let reads = need.contains(&true);
        Some(AggPlan { filter, keys, key_types, args, need, reads, probe, joined: None })
    }

    /// Whether row `r` of `b` misses the probe's table (its key NULL or not one of the
    /// table's): no row comes of it. False where it may match, or the batch can't tell.
    #[inline]
    pub fn misses(&self, probe: &super::pipe::Probe, b: &ColBatch, r: usize) -> bool {
        let Some(c) = self.probe.and_then(|c| col_at(b, c)) else { return false };
        if c.nulls[r] {
            return true;
        }
        let x = match &c.data {
            ColData::I32(v) => v[r] as i64,
            ColData::I64(v) => v[r],
            _ => return false,
        };
        probe.built.int_span(x).is_some_and(|s| s.1 == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::partial::{Best, Partial, Spec};

    /// A min / max is a batch's argument over a column the batch compares as the row path
    /// does: an integer, a string by its bytes. Not a bpchar's, whose equal values differ in
    /// their trailing spaces and whose first is kept: the whole plan is given up, and the row
    /// path aggregates.
    #[test]
    fn a_batch_takes_a_min_max_over_strings_but_not_bpchar() {
        let plan = |ty: DataType, bpchar: bool| {
            let best = Partial::Best(Best { best: None, max: true, bpchar, keep_old: bpchar });
            let spec = Spec::new(Vec::new(), Vec::new(), vec![(Some(K::Col(0)), true, best)], false, false, &[]);
            AggPlan::compile(&[ty], None, false, Some(&spec), None)
        };
        for ty in [DataType::Int4, DataType::Date, DataType::Text, DataType::Varchar(-1), DataType::Varchar(20)] {
            let p = plan(ty.clone(), false).unwrap_or_else(|| panic!("{ty:?}: a batch argument"));
            assert!(matches!(p.args[..], [AggArg::Best(0, _)]), "{ty:?}");
            assert_eq!(p.need, [true], "{ty:?}");
        }
        assert!(plan(DataType::Bpchar(-1), true).is_none(), "bpchar");
        assert!(plan(DataType::Bpchar(4), true).is_none(), "char(4)");
        // (Its state's rule and its column's type each keep it out.)
        assert!(plan(DataType::Bpchar(-1), false).is_none(), "a bpchar column");
        assert!(plan(DataType::Text, true).is_none(), "a state that keeps the first of equal values");
        assert!(plan(DataType::Numeric(-1), false).is_none(), "numeric");
    }
}
