//! Search structures for the index access methods whose scans don't read their stored
//! entries (GiST, SP-GiST, BRIN, GIN: `scan::reads_entries`): their scans and exclusion
//! checks read the rows the structure places near their
//! conditions, rather than every row of the table. A structure is derived from the table:
//! built from its rows as of a time and kept up with every commit since through
//! `txn::watch` (and the transaction's own writes, read from its buffer each time). It only
//! narrows: every candidate's row is read and its conditions checked as before, so a
//! structure that places a row loosely (bounding boxes, inclusive bounds, a NaN) costs a
//! read, never a result.
//!
//! What it keys: one range, geometric or ordered scalar column (an interval per row, two
//! for a box), and the columns of integer-like types compared by `=` (a partition each).
//! One text column (`Words`, SP-GiST's text_ops and btree_gist's): the rows by their strings' bytes.
//! Other conditions narrow nothing; an index with nothing to key, a scan whose snapshot is
//! older than the structure, or a serializable scan (its predicate locks are the full
//! scan's) reads every row. KNN scans walk a structure nearest-first instead (`near`,
//! `exec/nearest.rs`), serializable ones too: they lock the index relation, as the full
//! scan did, and the rows they fetch.

use super::ExecCtx;
use super::dml::index_values;
use super::scan::decode_table_row;
use crate::catalog::Table;
use crate::error::Result;
use crate::sql::expr::Expr;
use crate::sql::plan::BoundIndex;
use crate::storage::keys::{encode_index_value, index_prefix, prefix_end};
use crate::txn::watch::State;
use crate::types::geo::Geo;
use crate::types::{DataType, Value};
use std::collections::HashMap;
use std::sync::Arc;

mod gin;
mod near;

pub(crate) use gin::jsonpath_entries;
pub use near::Near;

/// Rows' data keys (past the table's prefix), back to back: row `i` of a structure is its
/// `i`th key (4 bytes and the key's own per row, no allocation each).
#[derive(Default)]
struct RowKeys {
    bytes: Vec<u8>,
    ends: Vec<u32>,
}

impl RowKeys {
    fn push(&mut self, k: &[u8]) -> u32 {
        self.bytes.extend_from_slice(k);
        self.ends.push(self.bytes.len() as u32);
        self.ends.len() as u32 - 1
    }
    fn len(&self) -> usize {
        self.ends.len()
    }
    fn get(&self, i: u32) -> &[u8] {
        let i = i as usize;
        let a = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.bytes[a..self.ends[i] as usize]
    }
    /// Row `i`'s data key, after `prefix` (the table's).
    fn key(&self, prefix: &[u8], i: u32) -> Vec<u8> {
        let s = self.get(i);
        let mut k = Vec::with_capacity(prefix.len() + s.len());
        k.extend_from_slice(prefix);
        k.extend_from_slice(s);
        k
    }
    /// Whether another key could overflow its offsets.
    fn full(&self) -> bool {
        self.bytes.len() > (u32::MAX as usize) - (1 << 20)
    }
    fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + 4 * self.ends.capacity()
    }
    fn shrink(&mut self) {
        self.bytes.shrink_to_fit();
        self.ends.shrink_to_fit();
    }
}

/// A posting list: ascending row numbers, each stored as its distance from the one before
/// (7 bits a byte, the high bit set on every byte but a number's last), as GIN compresses
/// its posting lists: a byte or two a row where a list holds many.
#[derive(Default)]
struct Posting {
    bytes: Vec<u8>,
    last: u32,
    len: u32,
}

impl Posting {
    /// Appends `row` (greater than every row in it); the memory it took for it.
    fn push(&mut self, row: u32) -> usize {
        let held = self.bytes.capacity();
        let mut d = if self.len == 0 { row } else { row - self.last };
        while d >= 0x80 {
            self.bytes.push((d as u8) | 0x80);
            d >>= 7;
        }
        self.bytes.push(d as u8);
        self.last = row;
        self.len += 1;
        self.bytes.capacity() - held
    }
    fn len(&self) -> usize {
        self.len as usize
    }
    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        let mut pos = 0;
        let mut at = 0u32;
        std::iter::from_fn(move || {
            let mut d = 0u32;
            let mut shift = 0;
            loop {
                let b = *self.bytes.get(pos)?;
                pos += 1;
                d |= ((b & 0x7F) as u32) << shift;
                if b & 0x80 == 0 {
                    break;
                }
                shift += 7;
            }
            at += d;
            Some(at)
        })
    }
    fn heap_bytes(&self) -> usize {
        self.bytes.capacity()
    }
}

/// The rows of `a` (ascending) also in `b`.
fn intersect_posting(a: &[u32], b: &Posting) -> Vec<u32> {
    let mut out = Vec::new();
    let mut it = b.iter().peekable();
    for &r in a {
        while it.next_if(|x| *x < r).is_some() {}
        match it.peek() {
            Some(x) if *x == r => out.push(r),
            Some(_) => {}
            None => break,
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A range by its bounds, a multirange by its first and last one.
    Range,
    /// An inet or cidr by the first and last address of its network.
    Net,
    Geo,
    Scalar,
}

/// The column the structure orders rows by, and the `=` columns partitioning them (with
/// every key column's type).
#[derive(Clone, Debug, PartialEq)]
struct Shape {
    dim: Option<(usize, Kind)>,
    parts: Vec<usize>,
    tys: Vec<DataType>,
    /// GIN: the columns of `parts` with jsonb_path_ops (`gin::Elements` keys only their paths).
    path_ops: Vec<usize>,
}

fn ordered_scalar(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Date | DataType::Timestamp(_) | DataType::Timestamptz(_)
            | DataType::Float4 | DataType::Float8 | DataType::Time(_) | DataType::Interval(_)
    )
}

/// Whether `v` keys as a value of a column of type `ty` does (`ord_key`'s scale, or
/// `encode_index_value`'s bytes for `=`): an argument of a cross-type operator may not.
fn fits(ty: &DataType, v: &Value) -> bool {
    matches!(
        (ty, v),
        (DataType::Int2 | DataType::Int4 | DataType::Int8, Value::Int2(_) | Value::Int4(_) | Value::Int8(_))
            | (DataType::Float4 | DataType::Float8, Value::Float4(_) | Value::Float8(_))
            | (DataType::Date, Value::Date(_))
            | (DataType::Timestamp(_), Value::Timestamp(_))
            | (DataType::Timestamptz(_), Value::Timestamptz(_))
            | (DataType::Time(_), Value::Time(_))
            | (DataType::Interval(_), Value::Interval(_))
            | (DataType::Bool, Value::Bool(_))
            | (DataType::Uuid, Value::Uuid(_))
            | (DataType::Oid, Value::Oid(_))
    )
}

/// Whether a range type's bounds are ordered as their `ord_key`s are.
fn ordered_bounds(rt: &crate::types::range::RangeType) -> bool {
    rt.subtype_opclass.is_none() && (ordered_scalar(&rt.subtype) || matches!(rt.subtype, DataType::Numeric(_)))
}

fn shape(bix: &BoundIndex) -> Option<Shape> {
    let mut dim = None;
    let mut parts = Vec::new();
    let tys: Vec<DataType> = bix.keys.iter().map(|k| k.ty()).collect();
    for (i, ty) in tys.iter().enumerate() {
        let kind = match ty {
            DataType::Range(rt) | DataType::Multirange(rt) if ordered_bounds(rt) => Some(Kind::Range),
            DataType::Inet | DataType::Cidr => Some(Kind::Net),
            DataType::Point | DataType::GBox | DataType::Polygon | DataType::Circle => Some(Kind::Geo),
            _ => None,
        };
        match kind {
            // (A range tells more rows apart than a network beside it.)
            Some(k) if dim.is_none_or(|(_, d)| d == Kind::Scalar || d == Kind::Net && k != Kind::Net) => dim = Some((i, k)),
            Some(_) => {}
            None => {
                // (Byte-equal exactly when `=`: no collations, no -0, no numeric scales.)
                if matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Bool | DataType::Date | DataType::Uuid | DataType::Oid | DataType::Timestamp(_) | DataType::Timestamptz(_)) {
                    parts.push(i);
                }
                if dim.is_none() && ordered_scalar(ty) {
                    dim = Some((i, Kind::Scalar));
                }
            }
        }
    }
    if let Some((i, Kind::Scalar)) = dim {
        parts.retain(|&p| p != i);
    }
    (dim.is_some() || !parts.is_empty()).then_some(Shape { dim, parts, tys, path_ops: Vec::new() })
}

/// An order-preserving key of an ordered value (None: none, or NaN).
fn ord_key(v: &Value) -> Option<u64> {
    let i = |x: i64| (x as u64) ^ (1 << 63);
    let f = |x: f64| {
        if x.is_nan() {
            return None;
        }
        let b = if x == 0.0 { 0.0f64 } else { x }.to_bits();
        Some(if b >> 63 == 1 { !b } else { b | (1 << 63) })
    };
    match v {
        Value::Int2(x) => Some(i(*x as i64)),
        Value::Int4(x) | Value::Date(x) => Some(i(*x as i64)),
        Value::Int8(x) | Value::Timestamp(x) | Value::Timestamptz(x) | Value::Time(x) => Some(i(*x)),
        Value::Float4(x) => f(*x as f64),
        Value::Float8(x) => f(*x),
        // (By its span, as interval_cmp orders intervals: a float's key, as near as an f64 is.)
        Value::Interval(iv) => f(iv.cmp_key() as f64),
        // (Two next to each other may be one f64, but never the other way round.)
        Value::Numeric(n) => f(n.to_f64()),
        _ => None,
    }
}

/// The float an f64's `ord_key` is (None: a NaN's bits).
fn key_f64(k: u64) -> Option<f64> {
    let x = f64::from_bits(if k >> 63 == 1 { k & !(1 << 63) } else { !k });
    (!x.is_nan()).then_some(x)
}

/// A geometric value's bounding box ((lx, hx), (ly, hy)), widened a little past
/// PostgreSQL's fuzzy comparisons (EPSILON) when `fuzz`.
fn geo_box(v: &Value, fuzz: bool) -> Option<((u64, u64), (u64, u64))> {
    let Value::Geo(g) = v else { return None };
    let (lx, ly, hx, hy) = match &**g {
        Geo::Point(p) => (p.x, p.y, p.x, p.y),
        Geo::Box(b) => (b.low.x, b.low.y, b.high.x, b.high.y),
        Geo::Polygon(p) => (p.boundbox.low.x, p.boundbox.low.y, p.boundbox.high.x, p.boundbox.high.y),
        Geo::Circle(c) => (c.center.x - c.radius, c.center.y - c.radius, c.center.x + c.radius, c.center.y + c.radius),
        _ => return None,
    };
    let w = |x: f64, d: f64| if fuzz { x + d * (1e-5 + x.abs() * 1e-9) } else { x };
    let k = |x: f64| ord_key(&Value::Float8(x));
    Some(((k(w(lx, -1.0))?, k(w(hx, 1.0))?), (k(w(ly, -1.0))?, k(w(hy, 1.0))?)))
}

/// The first and last address of an inet's or cidr's network, IPv4's before IPv6's (of those the first 63 bits).
fn net_keys(v: &Value) -> Option<(u64, u64)> {
    let Value::Inet(a, bits) = v else { return None };
    match a.len() {
        4 => {
            let (x, host) = (u32::from_be_bytes(a[..4].try_into().ok()?), u32::MAX.checked_shr(*bits as u32).unwrap_or(0));
            Some(((x & !host) as u64, (x | host) as u64))
        }
        16 => {
            let (x, host) = (u64::from_be_bytes(a[..8].try_into().ok()?), u64::MAX.checked_shr(*bits as u32).unwrap_or(0));
            let key = |x: u64| 1 << 63 | x >> 1;
            Some((key(x & !host), key(x | host)))
        }
        _ => None,
    }
}

/// A range's bounds as keys (unbounded: the ends of the key space), a multirange's outermost ones; None: empty.
fn range_keys(v: &Value) -> Option<Option<(u64, u64)>> {
    let (first, last) = match v {
        Value::Range(r) if !r.empty => (&**r, &**r),
        Value::Range(_) => return Some(None),
        Value::Multirange(m) => match (m.first(), m.last()) {
            (Some(a), Some(b)) => (a, b),
            _ => return Some(None),
        },
        _ => return None,
    };
    let lo = match &first.lower {
        None => 0,
        Some(b) => ord_key(b)?,
    };
    let hi = match &last.upper {
        None => u64::MAX,
        Some(b) => ord_key(b)?,
    };
    Some(Some((lo, hi)))
}

/// Where a row goes: its partition, its intervals; or always a candidate (None, or a null
/// key), or an empty range.
enum Place {
    At(Vec<u8>, (u64, u64), (u64, u64)),
    Empty(Vec<u8>),
    Always,
    Null,
}

fn place(sh: &Shape, vals: &[Value]) -> Place {
    let mut part = Vec::new();
    for &p in &sh.parts {
        encode_index_value(&mut part, &vals[p], false, false, None);
    }
    let all = (0, u64::MAX);
    let Some((i, kind)) = sh.dim else {
        return Place::At(part, all, all);
    };
    let v = &vals[i];
    if v.is_null() {
        return Place::Null;
    }
    match kind {
        Kind::Range => match range_keys(v) {
            Some(Some(x)) => Place::At(part, x, all),
            Some(None) => Place::Empty(part),
            None => Place::Always,
        },
        Kind::Net => match net_keys(v) {
            Some(x) => Place::At(part, x, all),
            None => Place::Always,
        },
        Kind::Geo => match geo_box(v, false) {
            Some((x, y)) => Place::At(part, x, y),
            None => Place::Always,
        },
        Kind::Scalar => match ord_key(v) {
            Some(k) => Place::At(part, (k, k), all),
            None => Place::Always,
        },
    }
}

/// Bounds on a row's interval in one dimension: its low end in `lo`, its high end in `hi`
/// (inclusive).
#[derive(Clone, Copy, Debug)]
struct Span {
    lo: (u64, u64),
    hi: (u64, u64),
}

const ANY: Span = Span { lo: (0, u64::MAX), hi: (0, u64::MAX) };

impl Span {
    fn lo_max(&mut self, v: u64) {
        self.lo.1 = self.lo.1.min(v);
    }
    fn lo_min(&mut self, v: u64) {
        self.lo.0 = self.lo.0.max(v);
    }
    fn hi_max(&mut self, v: u64) {
        self.hi.1 = self.hi.1.min(v);
    }
    fn hi_min(&mut self, v: u64) {
        self.hi.0 = self.hi.0.max(v);
    }
}

/// The rows a scan's conditions may hold for.
struct Query {
    /// The partition (None: every one).
    part: Option<Vec<u8>>,
    x: Span,
    y: Span,
    /// Whether empty ranges may match.
    empties: bool,
    /// Whether any condition narrowed it.
    narrowed: bool,
    /// A circle the rows' values must come within (overlap or lie in), if any.
    disc: Option<Disc>,
}

/// A circle's center and its radius widened past PostgreSQL's fuzzy comparisons
/// (`Grid::meets_disc`).
#[derive(Clone, Copy, Debug)]
struct Disc {
    x: f64,
    y: f64,
    reach: f64,
}

/// Narrows `q` by `op(row value, arg)` on the ordered column, of kind `kind`. (Bounds are
/// inclusive and geometric ones widened: each test holds for at least the rows the
/// operator holds for.)
fn narrow(q: &mut Query, kind: Kind, op: &str, arg: &Value) {
    match kind {
        Kind::Range => {
            // An element (`@>` a value) is the range [v, v].
            let a = match arg {
                Value::Range(_) | Value::Multirange(_) => match range_keys(arg) {
                    Some(Some(a)) => a,
                    // (Empty, or bounds without keys: nothing narrows.)
                    _ => return,
                },
                v => match ord_key(v) {
                    Some(k) => (k, k),
                    None => return,
                },
            };
            match op {
                "&&" | "-|-" => {
                    q.x.lo_max(a.1);
                    q.x.hi_min(a.0);
                    q.empties = false;
                }
                "@>" => {
                    q.x.lo_max(a.0);
                    q.x.hi_min(a.1);
                    q.empties = false;
                }
                "<@" => {
                    q.x.lo_min(a.0);
                    q.x.hi_max(a.1);
                }
                "=" => {
                    q.x.lo_min(a.0);
                    q.x.lo_max(a.0);
                    q.x.hi_min(a.1);
                    q.x.hi_max(a.1);
                    q.empties = false;
                }
                "<<" | "&<" => {
                    q.x.hi_max(if op == "<<" { a.0 } else { a.1 });
                    q.empties = false;
                }
                ">>" | "&>" => {
                    q.x.lo_min(if op == ">>" { a.1 } else { a.0 });
                    q.empties = false;
                }
                _ => return,
            }
        }
        Kind::Net => {
            let Some((lo, hi)) = net_keys(arg) else { return };
            match op {
                "&&" => {
                    q.x.lo_max(hi);
                    q.x.hi_min(lo);
                }
                "=" | "<<" | "<<=" => {
                    q.x.lo_min(lo);
                    q.x.hi_max(hi);
                }
                ">>" | ">>=" => {
                    q.x.lo_max(lo);
                    q.x.hi_min(hi);
                }
                _ => return,
            }
        }
        Kind::Geo => {
            let Some((ax, ay)) = geo_box(arg, true) else { return };
            if let (Value::Geo(g), "<@" | "@" | "&&") = (arg, op)
                && let Geo::Circle(c) = &**g
                && c.radius.is_finite()
                && c.center.x.is_finite()
                && c.center.y.is_finite()
            {
                let reach = c.radius + 1e-5 + (c.radius.abs() + c.center.x.abs() + c.center.y.abs()) * 1e-9;
                q.disc = Some(Disc { x: c.center.x, y: c.center.y, reach });
            }
            match op {
                "&&" | "@>" | "~" => {
                    q.x.lo_max(ax.1);
                    q.x.hi_min(ax.0);
                    q.y.lo_max(ay.1);
                    q.y.hi_min(ay.0);
                }
                "<@" | "@" | "~=" => {
                    q.x.lo_min(ax.0);
                    q.x.hi_max(ax.1);
                    q.y.lo_min(ay.0);
                    q.y.hi_max(ay.1);
                }
                "<<" | "&<" => q.x.hi_max(ax.1),
                ">>" | "&>" => q.x.lo_min(ax.0),
                "<<|" | "<^" | "&<|" => q.y.hi_max(ay.1),
                "|>>" | ">^" | "|&>" => q.y.lo_min(ay.0),
                _ => return,
            }
        }
        Kind::Scalar => {
            let Some(k) = ord_key(arg) else { return };
            match op {
                "=" => {
                    q.x.lo_min(k);
                    q.x.lo_max(k);
                }
                "<" | "<=" => q.x.lo_max(k),
                ">" | ">=" => q.x.lo_min(k),
                _ => return,
            }
        }
    }
    q.narrowed = true;
}

/// The query of conditions `conds` (index column, operator, argument) on an index of
/// shape `sh`.
fn query(sh: &Shape, conds: &Conds) -> Query {
    let mut q = Query { part: None, x: ANY, y: ANY, empties: true, narrowed: false, disc: None };
    let mut part = Vec::new();
    for &p in &sh.parts {
        match conds.list.iter().find(|(c, op, v)| *c == p && *op == "=" && fits(&sh.tys[p], v)) {
            Some((_, _, v)) => encode_index_value(&mut part, v, false, false, None),
            None => {
                part.clear();
                break;
            }
        }
    }
    if !sh.parts.is_empty() && !part.is_empty() {
        q.part = Some(part);
        q.narrowed = true;
    }
    if let Some((i, kind)) = sh.dim {
        for (c, op, v) in &conds.list {
            // (A range's or a geometric column's argument: keyed by its own type.)
            if *c == i && !v.is_null() && (kind != Kind::Scalar || fits(&sh.tys[i], v)) {
                narrow(&mut q, kind, op, v);
            }
        }
    }
    q
}

#[derive(Clone, Copy)]
struct Ent {
    part: u32,
    lo: u32,
    hi: u32,
    row: u32,
}

/// A monotone map of 64-bit keys onto 32 bits (`Grid`'s entries): keys from `base` on,
/// `shift` bits down, clamped at both ends. A test on mapped keys holds wherever it holds on
/// the keys, so mapped entries place rows a little more loosely, never wrongly.
#[derive(Clone, Copy, Debug)]
struct Quant {
    base: u64,
    shift: u32,
}

impl Quant {
    /// The top 32 bits.
    const TOP: Quant = Quant { base: 0, shift: 32 };

    fn q(self, x: u64) -> u32 {
        (x.saturating_sub(self.base) >> self.shift).min(u32::MAX as u64) as u32
    }

    /// One that keeps most of `keys` apart: from their 0.1th to their 99.9th percentile (unbounded ends
    /// left out) at 24 bits, or each by itself where they span less; and as well what comes past
    /// either end, up to a hundred times as far (rows are added later, and times and numbers that
    /// count up all come past the last one: clamped there, every search found them all).
    fn fit(mut keys: Vec<u64>) -> Quant {
        keys.retain(|&k| k != 0 && k != u64::MAX);
        if keys.is_empty() {
            return Quant::TOP;
        }
        let n = keys.len();
        let lo = *keys.select_nth_unstable(n / 1000).1;
        let hi = *keys.select_nth_unstable(n - 1 - n / 1000).1;
        let shift = (64 - (hi - lo).leading_zeros()).saturating_sub(24).min(32);
        Quant { base: lo.saturating_sub(1 << (shift + 31)), shift }
    }

    /// The least float whose key maps to `q` (an f64 key's, `ord_key`; -inf past the
    /// keys of numbers).
    fn low(self, q: u32) -> f64 {
        let k = if q == 0 { 0 } else { self.base.saturating_add((q as u64) << self.shift) };
        key_f64(k).unwrap_or(f64::NEG_INFINITY)
    }

    /// The greatest float whose key maps to `q` (+inf past the keys of numbers).
    fn high(self, q: u32) -> f64 {
        let k = match q {
            u32::MAX => u64::MAX,
            q => self.base.saturating_add(((q as u64 + 1) << self.shift) - 1),
        };
        key_f64(k).unwrap_or(f64::INFINITY)
    }

    fn span(self, s: &Span) -> QSpan {
        QSpan { lo: (self.q(s.lo.0), self.q(s.lo.1)), hi: (self.q(s.hi.0), self.q(s.hi.1)) }
    }
}

/// A `Span` mapped by a `Quant`.
#[derive(Clone, Copy)]
struct QSpan {
    lo: (u32, u32),
    hi: (u32, u32),
}

impl QSpan {
    fn holds(&self, (lo, hi): (u32, u32)) -> bool {
        self.lo.0 <= lo && lo <= self.lo.1 && self.hi.0 <= hi && hi <= self.hi.1
    }
}

/// A row placed while a `Grid` is built, before its keys are mapped: partition, intervals.
type RawEnt = (u32, (u64, u64), (u64, u64), u32);

/// Entries per block of `Grid::sorted`, whose high ends' range skips it.
const BLOCK: usize = 64;

/// Entries per strip of a two-dimensional `Grid` (`Grid::strips`).
const STRIP: usize = 512;

/// A run of a partition's entries in `Grid::sorted` (x order), walked in their y order:
/// `Grid::yperm[start..end]` (positions in `sorted`), the run's least x low end and greatest x
/// high end, and where its blocks' entries start in `Grid::ypmax`.
#[derive(Clone, Copy)]
struct Strip {
    part: u32,
    start: usize,
    end: usize,
    xmin: u32,
    xmax: u32,
    yblock: usize,
}

/// The rows of a table placed for an index of shape `shape`.
struct Grid {
    shape: Shape,
    /// What the index's definition was (a changed one is a new structure).
    fingerprint: String,
    /// The time its rows were read at: older snapshots can't use it.
    ts: u64,
    parts: HashMap<Vec<u8>, u32>,
    /// The memory of `parts` (`heap_bytes`).
    part_bytes: usize,
    /// Each entry's row: its data key past the table's prefix, and its second interval
    /// (a box's y; two-dimensional shapes only).
    rows: RowKeys,
    ys: Vec<(u32, u32)>,
    /// How its keys are mapped, per dimension; the rows placed as it is built, mapped
    /// once their keys' spread is known.
    qx: Quant,
    qy: Quant,
    raw: Option<Vec<RawEnt>>,
    /// Entries in (partition, low end) order, the high ends' (min, max) per block, and the
    /// entries added since they were last sorted.
    sorted: Vec<Ent>,
    blocks: Vec<(u32, u32)>,
    delta: Vec<Ent>,
    /// Rows always read (values it can't place, and null keys apart) and empty ranges (by
    /// partition).
    always: Vec<u32>,
    nulls: Vec<u32>,
    empties: Vec<(u32, u32)>,
    /// How many times `sorted` was merged (a nearest-first walk's positions in it stay
    /// valid while this does), and the largest high end up to each block.
    merges: u64,
    pmax: Vec<u32>,
    /// A two-dimensional grid's strips (`Strip`) for nearest-first walks: runs of `sorted`
    /// within a partition, each with its entries' positions in their y order (`yperm`, the
    /// strips' runs in turn) and the greatest y high end up to each block of them (`ypmax`).
    strips: Vec<Strip>,
    yperm: Vec<u32>,
    ypmax: Vec<u32>,
    /// Rows when it was built: past twice that (rows written again, deleted) it is rebuilt.
    built: usize,
    /// A point column's grid: each row's point as placed (NaN: not placed), which decides a
    /// condition on it without reading the row (`candidate_points`).
    pts: Option<Vec<(f64, f64)>>,
    /// The entries' keys before they were mapped, of a grid that isn't built at once but grows (a
    /// transaction's own rows): mapped anew as it does (`refit`).
    log: Option<Vec<RawEnt>>,
}

impl Grid {
    fn new(shape: Shape, fingerprint: String, ts: u64) -> Grid {
        Grid {
            shape,
            fingerprint,
            ts,
            parts: HashMap::new(),
            part_bytes: 0,
            rows: RowKeys::default(),
            ys: Vec::new(),
            qx: Quant::TOP,
            qy: Quant::TOP,
            raw: None,
            sorted: Vec::new(),
            blocks: Vec::new(),
            delta: Vec::new(),
            always: Vec::new(),
            nulls: Vec::new(),
            empties: Vec::new(),
            merges: 0,
            pmax: Vec::new(),
            strips: Vec::new(),
            yperm: Vec::new(),
            ypmax: Vec::new(),
            built: 0,
            pts: None,
            log: None,
        }
    }

    fn two_d(&self) -> bool {
        matches!(self.shape.dim, Some((_, Kind::Geo)))
    }

    fn part_id(&mut self, p: Vec<u8>) -> u32 {
        let n = self.parts.len() as u32;
        let held = &mut self.part_bytes;
        *self.parts.entry(p).or_insert_with_key(|k| {
            *held += k.capacity() + std::mem::size_of::<(Vec<u8>, u32)>() + 1;
            n
        })
    }

    /// Adds row `suffix` (its data key past the table's prefix) with index values `vals`
    /// (None: they couldn't be computed).
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        let row = self.rows.push(suffix);
        if let Some((i, Kind::Geo)) = self.shape.dim
            && matches!(self.shape.tys[i], DataType::Point)
        {
            let p = match vals.map(|v| &v[i]) {
                Some(Value::Geo(g)) => match &**g {
                    Geo::Point(p) => (p.x, p.y),
                    _ => (f64::NAN, f64::NAN),
                },
                _ => (f64::NAN, f64::NAN),
            };
            self.pts.get_or_insert_with(Vec::new).push(p);
        }
        let place = vals.map_or(Place::Always, |v| place(&self.shape, v));
        let mut y = (0, u64::MAX);
        match place {
            Place::Always => self.always.push(row),
            Place::Null => self.nulls.push(row),
            Place::Empty(p) => {
                let p = self.part_id(p);
                self.empties.push((p, row));
            }
            Place::At(p, x, yy) => {
                let part = self.part_id(p);
                y = yy;
                if let Some(log) = &mut self.log {
                    log.push((part, x, yy, row));
                }
                match &mut self.raw {
                    Some(raw) => raw.push((part, x, yy, row)),
                    None => self.delta.push(Ent { part, lo: self.qx.q(x.0), hi: self.qx.q(x.1), row }),
                }
            }
        }
        if self.raw.is_some() {
            return;
        }
        if self.two_d() {
            self.ys.push((self.qy.q(y.0), self.qy.q(y.1)));
        }
        if self.delta.len() > 1024.max(self.sorted.len() / 8) {
            self.merge();
        }
    }

    /// The rows placed as it was built, mapped by quantizers fit to them.
    fn map_raw(&mut self) {
        let Some(raw) = self.raw.take() else { return };
        self.qx = Quant::fit(raw.iter().flat_map(|e| [e.1.0, e.1.1]).collect());
        if self.two_d() {
            self.qy = Quant::fit(raw.iter().flat_map(|e| [e.2.0, e.2.1]).collect());
            self.ys = vec![(self.qy.q(0), self.qy.q(u64::MAX)); self.rows.len()];
        }
        self.delta.reserve(raw.len());
        for (part, x, y, row) in raw {
            self.delta.push(Ent { part, lo: self.qx.q(x.0), hi: self.qx.q(x.1), row });
            if self.two_d() {
                self.ys[row as usize] = (self.qy.q(y.0), self.qy.q(y.1));
            }
        }
    }

    /// Every entry mapped again, by quantizers fit to all of them (`log`).
    fn refit(&mut self) {
        self.raw = self.log.clone();
        self.sorted.clear();
        self.delta.clear();
        self.map_raw();
        self.merge();
    }

    fn merge(&mut self) {
        self.sorted.append(&mut self.delta);
        self.sorted.sort_unstable_by_key(|e| (e.part, e.lo, e.row));
        self.blocks = self
            .sorted
            .chunks(BLOCK)
            .map(|c| c.iter().fold((u32::MAX, 0), |(a, b), e| (a.min(e.hi), b.max(e.hi))))
            .collect();
        self.pmax = self.blocks.iter().scan(0, |m, b| { *m = b.1.max(*m); Some(*m) }).collect();
        self.merges += 1;
        if self.two_d() {
            self.make_strips();
        }
    }

    /// `strips`, `yperm` and `ypmax` for the entries just sorted: runs of up to `STRIP` of a
    /// partition's entries, each in its entries' y order.
    fn make_strips(&mut self) {
        let (mut strips, mut yperm, mut ypmax) = (Vec::new(), Vec::with_capacity(self.sorted.len()), Vec::new());
        let s = &self.sorted;
        let mut start = 0;
        while start < s.len() {
            let part = s[start].part;
            let end = (start + STRIP).min(start + s[start..].partition_point(|e| e.part == part));
            let at = yperm.len();
            yperm.extend(start as u32..end as u32);
            let ys = &self.ys;
            yperm[at..].sort_unstable_by_key(|&i| ys[s[i as usize].row as usize].0);
            let xmax = s[start..end].iter().map(|e| e.hi).max().unwrap_or(0);
            let mut m = 0;
            for c in yperm[at..].chunks(BLOCK) {
                m = c.iter().map(|&i| ys[s[i as usize].row as usize].1).fold(m, u32::max);
                ypmax.push(m);
            }
            strips.push(Strip { part, start: at, end: yperm.len(), xmin: s[start].lo, xmax, yblock: ypmax.len() - yperm[at..].len().div_ceil(BLOCK) });
            start = end;
        }
        (self.strips, self.yperm, self.ypmax) = (strips, yperm, ypmax);
    }

    fn ent_ok(&self, x: &QSpan, y: &QSpan, e: &Ent) -> bool {
        x.holds((e.lo, e.hi)) && (!self.two_d() || y.holds(self.ys[e.row as usize]))
    }

    /// The rows `q` may hold for.
    fn search(&self, q: &Query, out: &mut Vec<u32>) {
        let part = match &q.part {
            Some(p) => match self.parts.get(p) {
                Some(&id) => Some(id),
                // (No row of that partition.)
                None => {
                    out.extend(&self.always);
                    out.extend(&self.nulls);
                    return;
                }
            },
            None => None,
        };
        let parts: Vec<u32> = match part {
            Some(p) => vec![p],
            None => (0..self.parts.len() as u32).collect(),
        };
        let (x, y) = (self.qx.span(&q.x), self.qy.span(&q.y));
        let disc = q.disc.filter(|_| self.two_d());
        let keep = |e: &Ent| self.ent_ok(&x, &y, e) && disc.is_none_or(|d| self.meets_disc(&d, e));
        for p in parts {
            let s = &self.sorted;
            // (An interval's low end is at most its high end: bounded by both.)
            let a = s.partition_point(|e| (e.part, e.lo) < (p, x.lo.0));
            let b = s.partition_point(|e| (e.part, e.lo) <= (p, x.lo.1.min(x.hi.1)));
            if self.two_d() && b - a > 2 * STRIP {
                self.search_strips(p, a, b, &x, &y, &keep, out);
            } else {
                let mut i = a;
                while i < b {
                    let blk = i / BLOCK;
                    let end = ((blk + 1) * BLOCK).min(b);
                    let (mn, mx) = self.blocks[blk];
                    if mx >= x.hi.0 && mn <= x.hi.1 {
                        out.extend(s[i..end].iter().filter(|e| keep(e)).map(|e| e.row));
                    }
                    i = end;
                }
            }
            if q.empties {
                out.extend(self.empties.iter().filter(|(ep, _)| *ep == p).map(|(_, r)| *r));
            }
        }
        out.extend(self.delta.iter().filter(|e| part.is_none_or(|p| e.part == p) && keep(e)).map(|e| e.row));
        out.extend(&self.always);
        out.extend(&self.nulls);
    }

    /// `search`'s entries of partition `p` at positions `a..b` of `sorted` in a
    /// two-dimensional grid, read by strips (`Strip`): those whose x high ends `x` admits, in
    /// each only the run of its y order whose low ends `y` admits, less its leading blocks
    /// whose high ends are all below it.
    #[allow(clippy::too_many_arguments)]
    fn search_strips(&self, p: u32, a: usize, b: usize, x: &QSpan, y: &QSpan, keep: &dyn Fn(&Ent) -> bool, out: &mut Vec<u32>) {
        let s = &self.sorted;
        let ylo = |i: u32| self.ys[s[i as usize].row as usize].0;
        let first = self.strips.partition_point(|st| st.end <= a);
        for st in &self.strips[first..] {
            if st.start >= b {
                break;
            }
            if st.part != p || st.xmax < x.hi.0 {
                continue;
            }
            let run = &self.yperm[st.start..st.end];
            let blocks = &self.ypmax[st.yblock..st.yblock + run.len().div_ceil(BLOCK)];
            let from = run.partition_point(|&i| ylo(i) < y.lo.0).max(blocks.partition_point(|&m| m < y.hi.0) * BLOCK);
            let to = run.partition_point(|&i| ylo(i) <= y.lo.1.min(y.hi.1));
            for &i in run.get(from..to).unwrap_or(&[]) {
                let e = &s[i as usize];
                if keep(e) {
                    out.push(e.row);
                }
            }
        }
    }

    /// Whether entry `e`'s cell (the box its mapped keys stand for) comes within disc `d`:
    /// no value outside it overlaps or lies in the disc.
    fn meets_disc(&self, d: &Disc, e: &Ent) -> bool {
        let (ylo, yhi) = self.ys[e.row as usize];
        let (x0, x1) = (self.qx.low(e.lo), self.qx.high(e.hi));
        let (y0, y1) = (self.qy.low(ylo), self.qy.high(yhi));
        let dx = (x0 - d.x).max(d.x - x1).max(0.0);
        let dy = (y0 - d.y).max(d.y - y1).max(0.0);
        // (A NaN distance keeps the entry.)
        dx.hypot(dy).partial_cmp(&d.reach) != Some(std::cmp::Ordering::Greater)
    }
}

/// Rows per zone of `Zones`.
const ZONE: u32 = 128;

/// A BRIN index's structure: the table's rows in data key order cut into zones of about
/// `ZONE` rows, each with the bounds of its rows' intervals (and whether it has an empty
/// range, or a row it can't place). Rows are read by key range, as BRIN reads block ranges:
/// it works as well as the column follows the rows' order, and holds a few bytes per zone.
struct Zones {
    shape: Shape,
    fingerprint: String,
    ts: u64,
    zones: Vec<Zone>,
    rows: usize,
    built: usize,
}

struct Zone {
    first: Box<[u8]>,
    last: Box<[u8]>,
    n: u32,
    /// (min, max) of the rows' low ends and of their high ends, per dimension.
    x: [(u64, u64); 2],
    y: [(u64, u64); 2],
    empties: bool,
    always: bool,
}

const NONE: [(u64, u64); 2] = [(u64::MAX, 0), (u64::MAX, 0)];

fn widen(b: &mut [(u64, u64); 2], (lo, hi): (u64, u64)) {
    b[0] = (b[0].0.min(lo), b[0].1.max(lo));
    b[1] = (b[1].0.min(hi), b[1].1.max(hi));
}

fn meets(b: &[(u64, u64); 2], s: &Span) -> bool {
    b[0].0 <= s.lo.1 && b[0].1 >= s.lo.0 && b[1].0 <= s.hi.1 && b[1].1 >= s.hi.0
}

impl Zones {
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        self.rows += 1;
        let at = self.zones.partition_point(|z| &*z.first <= suffix);
        let fresh = || Zone { first: suffix.into(), last: suffix.into(), n: 0, x: NONE, y: NONE, empties: false, always: false };
        let i = match at {
            // (Before the first zone: it starts earlier.)
            0 => {
                if self.zones.is_empty() {
                    self.zones.push(fresh());
                } else {
                    self.zones[0].first = suffix.into();
                }
                0
            }
            a if a == self.zones.len() && &*self.zones[a - 1].last < suffix && self.zones[a - 1].n >= ZONE => {
                self.zones.push(fresh());
                a
            }
            a => {
                let z = &mut self.zones[a - 1];
                if &*z.last < suffix {
                    z.last = suffix.into();
                }
                a - 1
            }
        };
        let z = &mut self.zones[i];
        z.n += 1;
        match vals.map_or(Place::Always, |v| place(&self.shape, v)) {
            Place::Always | Place::Null => z.always = true,
            Place::Empty(_) => z.empties = true,
            Place::At(_, x, y) => {
                widen(&mut z.x, x);
                widen(&mut z.y, y);
            }
        }
    }

    /// The key ranges (past the table's prefix; inclusive) of the zones `q` may hold in.
    fn search(&self, q: &Query) -> Vec<(&[u8], &[u8])> {
        let mut out: Vec<(&[u8], &[u8])> = Vec::new();
        let mut prev = false;
        for z in &self.zones {
            let hit = z.always || (q.empties && z.empties) || (z.x[0].0 <= z.x[0].1 && meets(&z.x, &q.x) && meets(&z.y, &q.y));
            if hit {
                // (Next to the last one taken: one range.)
                match out.last_mut() {
                    Some(last) if prev => last.1 = &z.last,
                    _ => out.push((&z.first, &z.last)),
                }
            }
            prev = hit;
        }
        out
    }
}

/// The memory one structure may hold: half the block cache, at least 128 MB (a few million
/// rows: 30-60 bytes each placed one by one, a byte or two per trigram or element). Past
/// it, its table's scans read every row.
fn budget(ctx: &ExecCtx) -> usize {
    match BUDGET_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        0 => (ctx.sess.db.store.cache_capacity() / 2).max(128 << 20),
        n => n,
    }
}

/// `budget`, where a test sets another (0: none).
#[doc(hidden)]
pub static BUDGET_FOR_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// An index whose structure would hold more than `budget` (its definition's fingerprint).
struct TooBig(String);

/// What `structure` keeps for an index: rows placed one by one (`Grid`), or by zones
/// (`Zones`, BRIN).
trait Placing: Send + Sized + 'static {
    /// Whether it holds every row (and is kept within `budget`).
    const ROW_CAP: bool;
    fn make(shape: Shape, fingerprint: String, ts: u64) -> Self;
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>);
    fn built(&mut self);
    fn fingerprint(&self) -> &str;
    /// Rows added again (written again, deleted) have piled up: built afresh.
    fn stale(&self) -> bool;
    /// The memory it holds (bytes), kept count of as rows are added: asked after each.
    fn heap_bytes(&self) -> usize;
    /// Whether its row keys are as many bytes as it can address.
    fn full(&self) -> bool {
        false
    }
    /// Whether it holds more than one may (`budget`).
    fn too_big(&self, budget: usize) -> bool {
        Self::ROW_CAP && (self.full() || self.heap_bytes() > budget)
    }
    /// A commit wrote a row of the table since it was built (`structure` passes its writes
    /// on as they are logged; a deletion is passed on only so).
    fn written(&mut self) {}
}

impl Placing for Grid {
    const ROW_CAP: bool = true;
    fn make(shape: Shape, fingerprint: String, ts: u64) -> Grid {
        Grid { raw: Some(Vec::new()), ..Grid::new(shape, fingerprint, ts) }
    }
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        Grid::add(self, suffix, vals);
    }
    fn built(&mut self) {
        self.map_raw();
        self.merge();
        self.built = self.rows.len();
        self.rows.shrink();
        self.sorted.shrink_to_fit();
        self.delta = Vec::new();
        self.ys.shrink_to_fit();
        if let Some(p) = &mut self.pts {
            p.shrink_to_fit();
        }
    }
    fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    fn stale(&self) -> bool {
        // (Sooner while it is small: its keys are mapped by the rows it was built of, and by a
        // handful, or none, every later one may be the same.)
        self.rows.len() > 2 * self.built + self.built.clamp(16, 4096)
    }
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.rows.heap_bytes()
            + self.part_bytes
            + self.ys.capacity() * size_of::<(u32, u32)>()
            + self.raw.as_ref().map_or(0, |r| r.capacity() * size_of::<RawEnt>())
            + (self.sorted.capacity() + self.delta.capacity()) * size_of::<Ent>()
            + (self.blocks.capacity() + self.pmax.capacity() / 2) * size_of::<(u32, u32)>()
            + (self.yperm.capacity() + self.ypmax.capacity()) * size_of::<u32>()
            + self.strips.capacity() * size_of::<Strip>()
            + (self.always.capacity() + self.nulls.capacity()) * 4
            + self.empties.capacity() * 8
            + self.pts.as_ref().map_or(0, |p| p.capacity() * size_of::<(f64, f64)>())
    }
    fn full(&self) -> bool {
        self.rows.full()
    }
}

impl Placing for Zones {
    const ROW_CAP: bool = false;
    fn make(shape: Shape, fingerprint: String, ts: u64) -> Zones {
        Zones { shape, fingerprint, ts, zones: Vec::new(), rows: 0, built: 0 }
    }
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        Zones::add(self, suffix, vals);
    }
    fn built(&mut self) {
        self.built = self.rows;
    }
    fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    fn stale(&self) -> bool {
        self.rows > 2 * self.built + 4096
    }
    fn heap_bytes(&self) -> usize {
        self.zones.capacity() * std::mem::size_of::<Zone>() + self.zones.iter().map(|z| z.first.len() + z.last.len()).sum::<usize>()
    }
}

fn fingerprint(bix: &BoundIndex) -> String {
    format!("{:?}|{:?}", bix.keys, bix.index.columns)
}

/// `bix` without its predicate: a partial index's structure places every row (a row the
/// predicate leaves out is read as every row was before).
fn unpredicated(bix: &BoundIndex) -> BoundIndex {
    BoundIndex { predicate: None, col_list: std::sync::OnceLock::new(), ..bix.clone() }
}

/// The index `bix`'s structure places every row by: without its predicate, and only where the keys are the same whoever
/// computes them (`derive`).
fn placed_by(t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> Option<BoundIndex> {
    match bix.keys.iter().all(|k| matches!(k, Expr::Col(..))) {
        true => Some(unpredicated(bix)),
        false => super::derive::keys_of(t, bix, ctx).map(|b| unpredicated(&b)),
    }
}

/// Whether index `index` of `table` has a structure made of its rows already, or being made.
pub fn has_structure(db: &crate::txn::Database, table: u32, index: u32) -> bool {
    let st = db.watch.state(table, crate::txn::watch::slot(index, false));
    st.is_some_and(|st| st.try_lock().is_none_or(|g| !g.is::<TooBig>()))
}

/// Whether index `index` of `table` has a structure now (for tests).
#[doc(hidden)]
pub fn has_structure_for_test(db: &crate::txn::Database, table: u32, index: u32) -> bool {
    let st = db.watch.state(table, crate::txn::watch::slot(index, false));
    st.is_some_and(|st| {
        let g = st.lock();
        !g.is::<TooBig>() && !g.is::<()>()
    })
}

/// How long a wait for another session goes on before it looks at the statement's cancel and timeouts.
pub(super) const WAIT: std::time::Duration = std::time::Duration::from_millis(20);

/// Structure `st`, once whoever makes it or adds to it is done: a wait the reader's cancel and timeouts end.
pub(super) fn held<'a>(st: &'a State, ctx: &ExecCtx) -> Result<parking_lot::MutexGuard<'a, Box<dyn std::any::Any + Send>>> {
    loop {
        if let Some(g) = st.try_lock_for(WAIT) {
            return Ok(g);
        }
        ctx.check_now()?;
    }
}

/// A committed row as the log has it, with its out-of-line values put back
/// (`storage::toast`: they are written once under keys of their own, so the logged row's
/// pointers still name its values). None: one is gone already (the row is then read by
/// every scan, as a row it can't place).
pub(super) fn spliced(db: &crate::txn::Database, key: &[u8], v: bytes::Bytes) -> Option<bytes::Bytes> {
    if !crate::storage::toast::has_external(&v) {
        return Some(v);
    }
    let mut fetch = |k: &[u8]| db.store.get(k, u64::MAX)?.ok_or_else(|| crate::error::internal("an out-of-line value is missing"));
    crate::storage::toast::splice(key, &v, None, &mut fetch).ok().map(bytes::Bytes::from)
}

/// The values a stored row has for the index (None: its row or values don't decode).
fn row_values(t: &Table, bix: &BoundIndex, bytes: &[u8], ctx: &ExecCtx) -> Option<Vec<Value>> {
    let row = decode_table_row(t, bytes).ok()?;
    index_values(bix, &row, ctx).ok().flatten()
}

/// Index `bix`'s structure, up to date with every commit (None: it can't have one).
fn structure<P: Placing>(t: &Table, bix: &BoundIndex, sh: &Shape, ctx: &ExecCtx) -> Result<Option<State>> {
    let db = &ctx.sess.db;
    let Some(nopred) = placed_by(t, bix, ctx) else { return Ok(None) };
    let fp = fingerprint(&nopred);
    let at = crate::txn::watch::slot(bix.index.oid, false);
    // (Again where somebody else made it anew, or gave it up, while this search waited for it: one makes it, the rest use that.)
    loop {
        let seen = db.watch.state(t.oid, at);
        if let Some(st) = &seen {
            let mut g = held(st, ctx)?;
            if g.downcast_ref::<TooBig>().is_some_and(|b| b.0 == fp) {
                return Ok(None);
            }
            if let Some(p) = g.downcast_mut::<P>()
                && p.fingerprint() == fp
                && let Some(writes) = db.watch.pending(t.oid, at, st)
            {
                let budget = budget(ctx);
                let mut big = false;
                for (k, v) in writes {
                    p.written();
                    if let Some(v) = v {
                        let v = spliced(db, &k, v);
                        p.add(&k[8..], v.and_then(|v| row_values(t, &nopred, &v, ctx)).as_deref());
                        big = p.too_big(budget);
                        if big {
                            break;
                        }
                    }
                }
                if big {
                    // (Given up in a place of its own: a nearest-first walk goes on with the one it has.)
                    let none: State = Arc::new(parking_lot::Mutex::new(Box::new(TooBig(fp.clone()))));
                    if db.watch.replace(t.oid, at, Some(st), none, false) {
                        return Ok(None);
                    }
                    continue;
                }
                if !p.stale() {
                    drop(g);
                    return Ok(Some(st.clone()));
                }
            }
        }
        if let Some(made) = build::<P>(t, &nopred, sh, &fp, seen, ctx)? {
            return Ok(made);
        }
    }
}

/// How many structures were built (for tests).
#[doc(hidden)]
pub static BUILT_FOR_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Registers `st` for what is in `slot` of table `t`, in place of `seen`, so that every commit after is logged for it, and pins
/// the time every commit before is visible at. None: somebody else was first (`Watch::replace`).
pub(super) fn registered(t: &Table, slot: u64, seen: Option<State>, st: &State, ctx: &ExecCtx) -> Result<Option<crate::storage::SnapshotPin>> {
    let db = &ctx.sess.db;
    // (Most who come too late are told without the commit lock.)
    let now = db.watch.state(t.oid, slot);
    if !match (&now, &seen) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    } {
        return Ok(None);
    }
    let last = db.store.with_commit_lock(|last| db.watch.replace(t.oid, slot, seen.as_ref(), st.clone(), true).then_some(last));
    // (What was there goes before the new one grows beside it.)
    drop((now, seen));
    let Some(last) = last else { return Ok(None) };
    if let Err(e) = db.store.wait_visible(last) {
        db.watch.forget_index(t.oid, slot, st);
        return Err(e);
    }
    Ok(Some(db.store.pin_visible()))
}

/// Builds index `bix`'s structure in place of `seen`: registered, then the table's rows read. (`bix`: `placed_by`'s.) Outer None:
/// somebody else is at it. A builder that is cancelled leaves nothing registered: the first of those who waited makes it then.
fn build<P: Placing>(t: &Table, bix: &BoundIndex, sh: &Shape, fp: &str, seen: Option<State>, ctx: &ExecCtx) -> Result<Option<Option<State>>> {
    let db = &ctx.sess.db;
    let at = crate::txn::watch::slot(bix.index.oid, false);
    let st: State = Arc::new(parking_lot::Mutex::new(Box::new(())));
    let mut g = st.lock();
    let Some(pin) = registered(t, at, seen, &st, ctx)? else { return Ok(None) };
    BUILT_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut p = P::make(sh.clone(), fp.to_string(), pin.ts);
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let budget = budget(ctx);
    let read = (|| -> Result<bool> {
        for r in db.store.scan(&start, &end, pin.ts) {
            let (k, v) = r?;
            ctx.check()?;
            p.add(&k[8..], row_values(t, bix, &v, ctx).as_deref());
            if p.too_big(budget) {
                return Ok(false);
            }
        }
        Ok(true)
    })();
    match read {
        Ok(true) => {}
        // (Too big to hold: the scans read every row, as before, without trying again until
        // many more are written. It reads no log.)
        Ok(false) => {
            *g = Box::new(TooBig(fp.to_string()));
            db.watch.replace(t.oid, at, Some(&st), st.clone(), false);
            return Ok(Some(None));
        }
        Err(e) => {
            db.watch.forget_index(t.oid, at, &st);
            return Err(e);
        }
    }
    p.built();
    tracing::debug!(table = t.oid, index = bix.index.oid, bytes = p.heap_bytes(), "search structure built");
    *g = Box::new(p);
    drop(g);
    Ok(Some(Some(st)))
}

/// Conditions on an index's columns as the structures take them: (index column, operator,
/// argument). One they can't take is left out, and `whole` says so: rows found by the others
/// aren't all rows it holds for, so nothing found is exact.
pub struct Conds {
    list: Vec<(usize, &'static str, Value)>,
    whole: bool,
    /// Whether every one of `list` compares strings by their bytes (its own collation does).
    by_bytes: bool,
}

impl Conds {
    pub fn new() -> Conds {
        Conds { list: Vec::new(), whole: true, by_bytes: true }
    }

    /// A condition the structures are told nothing of.
    pub fn leave_out(&mut self) {
        self.whole = false;
    }

    /// Adds condition `e` on index column `col`, `arg` its second operand's value. Left out: what
    /// isn't an operator with an argument, and one under a nondeterministic collation, where
    /// equal strings differ in the bytes the structures go by.
    pub fn add(&mut self, col: usize, e: &Expr, arg: impl FnOnce(&Expr) -> Result<Value>) -> Result<()> {
        match e {
            Expr::Call(def, args, _) if args.len() == 2 && def.coll.as_ref().is_none_or(|c| c.deterministic) => {
                self.by_bytes &= def.coll.as_ref().is_none_or(|c| c.bytewise());
                self.list.push((col, def.name, arg(&args[1])?));
            }
            _ => self.whole = false,
        }
        Ok(())
    }
}

/// The rows of `t` (all of them, and maybe more) for which every one of `conds` may hold, among
/// those committed as of `snapshot` (None: the latest) and the transaction's own writes. None: the
/// index has no structure, or the conditions narrow nothing: every row is to be read.
pub enum Found {
    /// Data keys, ascending.
    Keys(Vec<Vec<u8>>),
    /// Data key ranges [start, end), ascending, and data keys (the transaction's own
    /// writes) besides.
    Ranges(Vec<(Vec<u8>, Vec<u8>)>, Vec<Vec<u8>>),
    /// Data keys, ascending: exactly the rows the snapshot sees that every condition holds
    /// for (the structure's selection is exact and nothing was written to the table since
    /// it read the rows: `element_candidates`). Reading them finds them all, each as the
    /// structure read it.
    Exact(Vec<Vec<u8>>),
}

pub fn candidates(
    t: &Table,
    bix: &BoundIndex,
    conds: &Conds,
    snapshot: Option<u64>,
    ctx: &ExecCtx,
) -> Result<Option<Found>> {
    match prepare(t, bix, conds, snapshot, ctx)? {
        Some(p) => p.candidates(t, bix, snapshot, ctx),
        None => Ok(None),
    }
}

/// What `candidates` searches with, decided before it searches (`prepare`): a structure that
/// keys the conditions, its query; or what a trigram or GIN index's structure found already.
pub struct Prepared(Prep);

enum Prep {
    Found(Found),
    Structure { st: State, sh: Shape, q: Query },
}

/// `candidates`' decision, made before it searches: None exactly where `candidates` is None
/// before searching (no structure for the index, conditions it doesn't narrow by, a structure
/// newer than the snapshot). A scan decides by it as it opens and searches as it begins
/// (`Prepared::candidates`), which is None again only where the structure changed between.
pub fn prepare(
    t: &Table,
    bix: &BoundIndex,
    conds: &Conds,
    snapshot: Option<u64>,
    ctx: &ExecCtx,
) -> Result<Option<Prepared>> {
    if matches!(bix.index.method.as_str(), "gin" | "gist") && trigram_index(bix, ctx) {
        return Ok(trigram_candidates(t, bix, conds, snapshot, ctx)?.map(|f| Prepared(Prep::Found(f))));
    }
    if bix.index.method == "gin" {
        return Ok(element_candidates(t, bix, conds, snapshot, ctx)?.map(|f| Prepared(Prep::Found(f))));
    }
    if words_index(bix) {
        return Ok(word_candidates(t, bix, conds, snapshot, ctx)?.map(|f| Prepared(Prep::Found(f))));
    }
    let Some(sh) = shape(bix) else { return Ok(None) };
    let mut q = query(&sh, conds);
    let zoned = bix.index.method == "brin";
    if zoned {
        q.part = None;
    }
    if !q.narrowed {
        return Ok(None);
    }
    let st = if zoned { structure::<Zones>(t, bix, &sh, ctx)? } else { structure::<Grid>(t, bix, &sh, ctx)? };
    let Some(st) = st else { return Ok(None) };
    if !current(&st, snapshot) {
        return Ok(None);
    }
    Ok(Some(Prepared(Prep::Structure { st, sh, q })))
}

/// Whether structure `st` serves a scan at `snapshot`: one of a kind `candidates` searches,
/// not newer than the snapshot.
fn current(st: &State, snapshot: Option<u64>) -> bool {
    let g = st.lock();
    let ts = if let Some(z) = g.downcast_ref::<Zones>() {
        z.ts
    } else if let Some(grid) = g.downcast_ref::<Grid>() {
        grid.ts
    } else {
        return false;
    };
    !snapshot.is_some_and(|s| s < ts)
}

impl Prepared {
    /// `candidates` of the scan it was prepared for: its structure searched (None: the
    /// structure changed since it was prepared and no longer serves the snapshot).
    pub fn candidates(self, t: &Table, bix: &BoundIndex, snapshot: Option<u64>, ctx: &ExecCtx) -> Result<Option<Found>> {
        let (st, sh, q) = match self.0 {
            Prep::Found(f) => return Ok(Some(f)),
            Prep::Structure { st, sh, q } => (st, sh, q),
        };
        let prefix = index_prefix(t.oid, 0);
        let key = |s: &[u8]| {
            let mut k = prefix.clone();
            k.extend_from_slice(s);
            k
        };
        let mut found = {
            let g = st.lock();
            if let Some(z) = g.downcast_ref::<Zones>() {
                if snapshot.is_some_and(|s| s < z.ts) {
                    return Ok(None);
                }
                // (Ends past the last key: `prefix_end`, as storage ranges are bounded.)
                let ranges = z.search(&q).into_iter().map(|(a, b)| (key(a), prefix_end(&key(b)))).collect();
                Found::Ranges(ranges, Vec::new())
            } else if let Some(grid) = g.downcast_ref::<Grid>() {
                if snapshot.is_some_and(|s| s < grid.ts) {
                    return Ok(None);
                }
                let mut rows = Vec::new();
                grid.search(&q, &mut rows);
                Found::Keys(rows.into_iter().map(|r| grid.rows.key(&prefix, r)).collect())
            } else {
                return Ok(None);
            }
        };
        // The transaction's own writes (not committed: not in the structure).
        let end = prefix_end(&prefix);
        match &mut found {
            Found::Keys(keys) => {
                match own_rows::<Grid>(t, bix, &sh, snapshot.is_none(), ctx, |g, out| g.search(&q, out))? {
                    Some(rows) => keys.extend(rows),
                    None => keys.extend(ctx.txn.borrow().writes_in(&prefix, &end)?.into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k)),
                }
                keys.sort_unstable();
                keys.dedup();
            }
            Found::Ranges(_, keys) => {
                *keys = ctx.txn.borrow().writes_in(&prefix, &end)?.into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k).collect();
            }
            Found::Exact(_) => {}
        }
        Ok(Some(found))
    }
}

/// `candidates` of a GiST or SP-GiST index on a point column (index column `.0`, table column
/// `.1`), each with
/// its point as the structure placed it, on which a condition on the column is decided
/// without reading the row; None: the row is read to decide (the transaction's own rows,
/// rows not placed). The point is that of the newest version committed, which the scan's
/// snapshot may not see: the rows taken by it are checked again against the version the
/// heap side reads (`scan::bitmap_keys`). None: not a point index with a structure.
#[allow(clippy::type_complexity)]
pub fn candidate_points(
    t: &Table,
    bix: &BoundIndex,
    conds: &Conds,
    snapshot: Option<u64>,
    ctx: &ExecCtx,
) -> Result<Option<(usize, usize, Vec<(Vec<u8>, Option<crate::types::geo::Point>)>)>> {
    if !matches!(bix.index.method.as_str(), "gist" | "spgist") || trigram_index(bix, ctx) {
        return Ok(None);
    }
    let Some(sh) = shape(bix) else { return Ok(None) };
    let Some((i, Kind::Geo)) = sh.dim else { return Ok(None) };
    let (DataType::Point, Some(crate::sql::expr::Expr::Col(col, _))) = (&sh.tys[i], bix.keys.get(i)) else {
        return Ok(None);
    };
    let q = query(&sh, conds);
    if !q.narrowed {
        return Ok(None);
    }
    let Some(st) = structure::<Grid>(t, bix, &sh, ctx)? else { return Ok(None) };
    let prefix = index_prefix(t.oid, 0);
    let mut out: Vec<(Vec<u8>, Option<crate::types::geo::Point>)> = {
        let g = st.lock();
        let Some(grid) = g.downcast_ref::<Grid>().filter(|g| snapshot.is_none_or(|s| s >= g.ts)) else {
            return Ok(None);
        };
        let Some(pts) = &grid.pts else { return Ok(None) };
        let mut rows = Vec::new();
        grid.search(&q, &mut rows);
        rows.into_iter()
            .map(|r| {
                let (x, y) = pts[r as usize];
                let p = (!x.is_nan() && !y.is_nan()).then_some(crate::types::geo::Point { x, y });
                (grid.rows.key(&prefix, r), p)
            })
            .collect()
    };
    let end = prefix_end(&prefix);
    let own = match own_rows::<Grid>(t, bix, &sh, snapshot.is_none(), ctx, |g, out| g.search(&q, out))? {
        Some(rows) => rows,
        None => ctx.txn.borrow().writes_in(&prefix, &end)?.into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k).collect(),
    };
    out.extend(own.into_iter().map(|k| (k, None)));
    // (A row placed more than once (written again since the structure was built) or written
    // by the transaction: read.)
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut merged: Vec<(Vec<u8>, Option<crate::types::geo::Point>)> = Vec::with_capacity(out.len());
    for (k, p) in out {
        match merged.last_mut() {
            Some(last) if last.0 == k => last.1 = None,
            _ => merged.push((k, p)),
        }
    }
    Ok(Some((i, *col, merged)))
}

/// A nearest-first walk of index `bix`'s structure for a KNN scan, `ORDER BY` index column
/// `col` `op` `arg` (GiST: `<->` from a point over a geometric column or from a value over
/// an ordered scalar one, as btree_gist; pg_trgm's `<->`, `<->>`, `<->>>`), its candidates
/// narrowed by `conds`, under `snapshot`. None: no structure for it (or one newer than the
/// snapshot): the scan reads every candidate and sorts them.
#[allow(clippy::too_many_arguments)]
pub fn nearest(
    t: &Table,
    bix: &BoundIndex,
    col: usize,
    op: &str,
    arg: &Value,
    conds: &Conds,
    snapshot: Option<u64>,
    ctx: &ExecCtx,
) -> Result<Option<Near>> {
    if bix.index.method != "gist" {
        return Ok(None);
    }
    let prefix = index_prefix(t.oid, 0);
    let walk = if trigram_index(bix, ctx) {
        let Value::Text(s) = arg else { return Ok(None) };
        if col != 0 || !matches!(op, "<->" | "<->>" | "<->>>") {
            return Ok(None);
        }
        let sh = Shape { dim: None, parts: Vec::new(), tys: Vec::new(), path_ops: Vec::new() };
        let Some(st) = structure::<Trigrams>(t, bix, &sh, ctx)? else { return Ok(None) };
        let g = st.lock();
        let Some(tg) = g.downcast_ref::<Trigrams>().filter(|tg| snapshot.is_none_or(|s| s >= tg.ts)) else {
            return Ok(None);
        };
        near::Walk::Trgm(near::TrgmNear::new(st.clone(), tg, prefix.clone(), op, s))
    } else {
        let Some(sh) = shape(bix) else { return Ok(None) };
        let Some((i, kind)) = sh.dim.filter(|(i, _)| *i == col && op == "<->") else { return Ok(None) };
        let (at, float) = match (kind, arg) {
            (Kind::Geo, Value::Geo(g)) => match &**g {
                Geo::Point(p) => ((p.x, p.y), true),
                _ => return Ok(None),
            },
            // (btree_gist's distances of these are numbers; of timestamps, intervals, which
            // `nearest::Dist` orders by their span in microseconds, the timestamps' unit.)
            (Kind::Scalar, v) if fits(&sh.tys[i], v) => match v {
                Value::Int2(x) => ((*x as f64, 0.0), false),
                Value::Int4(x) | Value::Date(x) => ((*x as f64, 0.0), false),
                Value::Int8(x) | Value::Timestamp(x) | Value::Timestamptz(x) | Value::Time(x) => ((*x as f64, 0.0), false),
                // (An interval's distance is an interval: its span in microseconds.)
                Value::Interval(iv) => ((iv.cmp_key() as f64, 0.0), true),
                Value::Float4(x) => ((*x as f64, 0.0), true),
                Value::Float8(x) => ((*x, 0.0), true),
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let at_key = if float { ord_key(&Value::Float8(at.0)) } else { ord_key(arg) };
        let Some(at_key) = at_key.filter(|_| at.0.is_finite() && at.1.is_finite()) else { return Ok(None) };
        let q = query(&sh, conds);
        let Some(st) = structure::<Grid>(t, bix, &sh, ctx)? else { return Ok(None) };
        let g = st.lock();
        let Some(grid) = g.downcast_ref::<Grid>().filter(|g| snapshot.is_none_or(|s| s >= g.ts)) else {
            return Ok(None);
        };
        near::Walk::Grid(near::GridNear::new(st.clone(), grid, prefix.clone(), at, at_key, float, q))
    };
    // (Its own writes, rows written again or deleted too: read first, each by its row.)
    let own: Vec<Vec<u8>> = ctx.txn.borrow().writes_in(&prefix, &prefix_end(&prefix))?.into_keys().collect();
    Ok(Some(Near { own: own.into_iter(), walk }))
}

/// The rows given placed for a GiST or SP-GiST index, to be checked against each other
/// (`dml::first_conflict`).
pub struct Placed {
    sh: Shape,
    grid: Grid,
}

impl Placed {
    /// `rows`: their key values. None: the index's types have no structure.
    pub fn of(bix: &BoundIndex, rows: &[Vec<Value>], ctx: &ExecCtx) -> Result<Option<Placed>> {
        let Some(sh) = shape(bix).filter(|_| matches!(bix.index.method.as_str(), "gist" | "spgist")) else { return Ok(None) };
        let mut grid = <Grid as Placing>::make(sh.clone(), String::new(), 0);
        for vals in rows {
            ctx.check()?;
            grid.add(&[], Some(vals));
        }
        grid.built();
        Ok(Some(Placed { sh, grid }))
    }

    /// The numbers of the rows `conds` may all hold for, ascending. False: they narrow nothing.
    pub fn search(&self, conds: &Conds, out: &mut Vec<u32>) -> bool {
        let q = query(&self.sh, conds);
        if !q.narrowed {
            return false;
        }
        out.clear();
        self.grid.search(&q, out);
        out.sort_unstable();
        out.dedup();
        true
    }
}

/// A transaction's own writes to the table placed for index `bix` (`Txn::derived`), and
/// the journal position it has read them to.
struct Own<P> {
    pos: usize,
    placed: P,
    /// How many rows it had when their keys were last mapped (`Grid::refit`).
    fitted: usize,
    /// It was made after the journal was spilled, of the rows as they were then: for `latest` alone.
    latest: bool,
}

/// A structure that takes a transaction's own writes too (`own_rows`).
trait PlacingOwn: Placing {
    fn of_own(sh: &Shape) -> Self;
    /// Whether it places rows as `sh` has them.
    fn placed_as(&self, sh: &Shape) -> bool;
    /// Rows were added since the last search, or none (`grown`); `fitted`: `Own::fitted`.
    fn before_search(&mut self, _grown: bool, _fitted: &mut usize) {}
    fn rows(&self) -> &RowKeys;
}

impl PlacingOwn for Grid {
    fn of_own(sh: &Shape) -> Grid {
        Grid { log: Some(Vec::new()), ..Grid::new(sh.clone(), String::new(), 0) }
    }
    fn placed_as(&self, sh: &Shape) -> bool {
        self.shape == *sh
    }
    fn before_search(&mut self, grown: bool, fitted: &mut usize) {
        // (A new grid's mapping (`Quant::TOP`) takes whole numbers for one and the same: every search
        // found every row, and a check of each row a statement writes was quadratic.)
        let n = self.rows.len();
        if n >= 2 * (*fitted).max(8) {
            self.refit();
            *fitted = n;
        } else if !grown && !self.delta.is_empty() {
            // (Searched again without a row more: worth sorting.)
            self.merge();
        }
    }
    fn rows(&self) -> &RowKeys {
        &self.rows
    }
}

impl PlacingOwn for Words {
    fn of_own(sh: &Shape) -> Words {
        Words::make(sh.clone(), String::new(), 0)
    }
    fn placed_as(&self, _: &Shape) -> bool {
        true
    }
    fn rows(&self) -> &RowKeys {
        &self.rows
    }
}

/// The data keys of the transaction's own writes `search` finds: every version it wrote
/// placed as it reads them from its journal (so a snapshot of an earlier command finds
/// what it sees too). None: its journal was spilled (every own write is to be read). `latest`: only
/// the rows as they are now are asked for; a spill then costs one read of them, not one each time.
fn own_rows<P: PlacingOwn>(t: &Table, bix: &BoundIndex, sh: &Shape, latest: bool, ctx: &ExecCtx, search: impl FnOnce(&P, &mut Vec<u32>)) -> Result<Option<Vec<Vec<u8>>>> {
    let prefix = index_prefix(t.oid, 0);
    let end = prefix_end(&prefix);
    let fresh = || Own { pos: 0, placed: P::of_own(sh), fitted: 0, latest: false };
    let (mut own, new) = {
        let mut txn = ctx.txn.borrow_mut();
        let own = match txn.derived.remove(&bix.index.oid).and_then(|b| b.downcast::<Own<P>>().ok()) {
            Some(o) if o.placed.placed_as(sh) && (latest || !o.latest) => *o,
            _ => fresh(),
        };
        let pos = txn.journal_pos();
        match txn.written_since(&prefix, &end, own.pos, latest) {
            Some(new) => (Own { pos, ..own }, new),
            None if latest => {
                let now = txn.writes_in(&prefix, &end)?.into_iter().map(|(k, v)| (k, v, None)).collect();
                (Own { pos, latest: true, ..fresh() }, now)
            }
            None => return Ok(None),
        }
    };
    let Some(nopred) = placed_by(t, bix, ctx) else { return Ok(None) };
    let grown = !new.is_empty();
    for (k, now, before) in new {
        ctx.check()?;
        // (With what is stored out of line, a long value of any column: without it no row could be placed.)
        if let Some(v) = now {
            let v = match crate::storage::toast::has_external(&v) {
                true => ctx.txn.borrow().whole_own(&k, v)?,
                false => Some(v),
            };
            own.placed.add(&k[8..], v.and_then(|v| row_values(t, &nopred, &v, ctx)).as_deref());
        }
        // (What a replaced version had out of line may be gone: it is always a candidate, or, where only
        // the rows as they are now are asked for, none.)
        match before {
            Some(v) if latest && crate::storage::toast::has_external(&v) => own.latest = true,
            Some(v) => own.placed.add(&k[8..], row_values(t, &nopred, &v, ctx).as_deref()),
            None => {}
        }
    }
    own.placed.before_search(grown, &mut own.fitted);
    let mut rows = Vec::new();
    search(&own.placed, &mut rows);
    let keys = rows.into_iter().map(|r| own.placed.rows().key(&prefix, r)).collect();
    ctx.txn.borrow_mut().derived.insert(bix.index.oid, Box::new(own));
    Ok(Some(keys))
}

/// pg_trgm's operator classes (gin_trgm_ops, gist_trgm_ops) on a text column: rows by the
/// trigrams of their words, as pg_trgm extracts them (a posting list each).
struct Trigrams {
    fingerprint: String,
    ts: u64,
    rows: RowKeys,
    post: HashMap<[u8; 3], Posting>,
    /// The memory of the lists in `post`.
    list_bytes: usize,
    /// Each row's number of trigrams (at most `u16::MAX`), for KNN's bounds.
    counts: Vec<u16>,
    always: Vec<u32>,
    nulls: Vec<u32>,
    built: usize,
}

impl Placing for Trigrams {
    const ROW_CAP: bool = true;
    fn make(_: Shape, fingerprint: String, ts: u64) -> Trigrams {
        Trigrams {
            fingerprint,
            ts,
            rows: RowKeys::default(),
            post: HashMap::new(),
            list_bytes: 0,
            counts: Vec::new(),
            always: Vec::new(),
            nulls: Vec::new(),
            built: 0,
        }
    }
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        let row = self.rows.push(suffix);
        let mut n = 0;
        match vals.and_then(|v| v.first()) {
            Some(Value::Text(s)) => {
                let ts = crate::ext::pg_trgm::trgm::generate(s);
                n = ts.len().min(u16::MAX as usize) as u16;
                for t in ts {
                    self.list_bytes += self.post.entry(t).or_default().push(row);
                }
            }
            // (NULL: no operator holds for it.)
            Some(Value::Null) => self.nulls.push(row),
            _ => self.always.push(row),
        }
        self.counts.push(n);
    }
    fn built(&mut self) {
        self.built = self.rows.len();
        self.rows.shrink();
        self.post.values_mut().for_each(|l| l.bytes.shrink_to_fit());
        self.list_bytes = self.post.values().map(Posting::heap_bytes).sum();
        self.counts.shrink_to_fit();
    }
    fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    fn stale(&self) -> bool {
        self.rows.len() > 2 * self.built + 4096
    }
    fn heap_bytes(&self) -> usize {
        // (A hash table entry: its key and list, and a control byte.)
        self.rows.heap_bytes()
            + self.post.capacity() * (std::mem::size_of::<([u8; 3], Posting)>() + 1)
            + self.list_bytes
            + self.counts.capacity() * 2
            + (self.always.capacity() + self.nulls.capacity()) * 4
    }
    fn full(&self) -> bool {
        self.rows.full()
    }
}

/// Whether index `bix` is a pg_trgm one on one text column.
fn trigram_index(bix: &BoundIndex, ctx: &ExecCtx) -> bool {
    let [c] = &bix.index.columns[..] else { return false };
    matches!(bix.keys.first().map(|k| k.ty()), Some(DataType::Text | DataType::Varchar(_)))
        && ctx.catalog().opclasses.values().any(|o| o.oid == c.opclass && matches!(o.name.as_str(), "gin_trgm_ops" | "gist_trgm_ops"))
}

/// The trigrams every row a LIKE / ILIKE `pattern` (or `=` a value) matches has: those
/// inside each word of its literal parts (pg_trgm's words: runs of ASCII letters and
/// digits, lowered). Fewer than pg_trgm extracts, never more.
fn required_trigrams(op: &str, v: &Value) -> Vec<[u8; 3]> {
    let Value::Text(s) = v else { return Vec::new() };
    if op == "=" {
        return crate::ext::pg_trgm::trgm::generate(s);
    }
    if !matches!(op, "~~" | "~~*") || s.contains('\\') {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 3) {
        let b = w.to_ascii_lowercase().into_bytes();
        out.extend(b.windows(3).map(|t| [t[0], t[1], t[2]]));
    }
    out
}

/// The least share of a query's trigrams a row has for `op` (`%`, `%>`, `%>>`) to hold at
/// its threshold: similarity and the word similarities are at most the share of the query's
/// trigrams the row has (pg_trgm's GIN consistent function bounds them by it too).
fn similarity_share(op: &str, ctx: &ExecCtx) -> Option<f64> {
    let (name, default) = match op {
        "%" => ("pg_trgm.similarity_threshold", 0.3),
        "%>" => ("pg_trgm.word_similarity_threshold", 0.6),
        "%>>" => ("pg_trgm.strict_word_similarity_threshold", 0.5),
        _ => return None,
    };
    Some(ctx.sess.settings.borrow().get_raw(name).and_then(|v| v.parse().ok()).unwrap_or(default))
}

impl Trigrams {
    fn list(&self, t: &[u8; 3]) -> &Posting {
        self.post.get(t).unwrap_or(&NO_ROWS)
    }

    /// The rows having at least `need` of trigrams `q`.
    fn sharing(&self, q: &[[u8; 3]], need: usize) -> Vec<u32> {
        self.shared(q).into_iter().filter(|(_, c)| *c as usize >= need).map(|(r, _)| r).collect()
    }

    /// The rows having any of trigrams `q` (distinct), ascending, and how many of them.
    fn shared(&self, q: &[[u8; 3]]) -> Vec<(u32, u32)> {
        let lists: Vec<&Posting> = q.iter().map(|t| self.list(t)).collect();
        let total: usize = lists.iter().map(|l| l.len()).sum();
        if total * 4 >= self.rows.len() {
            let mut n = vec![0u32; self.rows.len()];
            for r in lists.iter().flat_map(|l| l.iter()) {
                n[r as usize] += 1;
            }
            return n.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, c)| (i as u32, *c)).collect();
        }
        let mut all: Vec<u32> = lists.iter().flat_map(|l| l.iter()).collect();
        all.sort_unstable();
        all.chunk_by(|a, b| a == b).map(|run| (run[0], run.len() as u32)).collect()
    }

    /// The rows `op arg` may hold for, through a GIN index (`by_gin`) or a GiST one.
    fn select(&self, op: &str, arg: &Value, by_gin: bool, ctx: &ExecCtx) -> gin::Sel {
        if let (Some(share), Value::Text(s)) = (similarity_share(op, ctx), arg) {
            let q = crate::ext::pg_trgm::trgm::generate(s);
            // (A little under the bound: pg_trgm compares in float4.)
            let mut need = (share * q.len() as f64 - 1e-6 * (q.len() as f64 + 1.0)).ceil().max(0.0) as usize;
            // GIN returns only rows with one of the query's trigrams, and none for a query
            // without any (gin_trgm_consistent: false when nkeys is 0), whatever the
            // threshold; GiST every row a threshold of 0 lets through.
            if by_gin {
                if q.is_empty() {
                    return gin::Sel::Rows(Vec::new());
                }
                need = need.max(1);
            }
            return if need >= 1 { gin::Sel::Rows(self.sharing(&q, need)) } else { gin::Sel::All };
        }
        let mut need = required_trigrams(op, arg);
        need.sort_unstable();
        need.dedup();
        if need.is_empty() {
            return gin::Sel::All;
        }
        gin::Sel::Rows(every(need.iter().map(|t| self.list(t)).collect()))
    }
}

/// An empty posting list.
static NO_ROWS: Posting = Posting { bytes: Vec::new(), last: 0, len: 0 };

/// The rows in every one of `lists` (none: no rows).
fn every(mut lists: Vec<&Posting>) -> Vec<u32> {
    lists.sort_by_key(|l| l.len());
    let Some((first, rest)) = lists.split_first() else { return Vec::new() };
    let mut rows: Vec<u32> = first.iter().collect();
    for l in rest {
        if rows.is_empty() {
            break;
        }
        rows = intersect_posting(&rows, l);
    }
    rows
}

/// `candidates` for a pg_trgm index.
fn trigram_candidates(t: &Table, bix: &BoundIndex, conds: &Conds, snapshot: Option<u64>, ctx: &ExecCtx) -> Result<Option<Found>> {
    if !conds.list.iter().any(|(_, op, v)| similarity_share(op, ctx).is_some() || !required_trigrams(op, v).is_empty()) {
        return Ok(None);
    }
    let sh = Shape { dim: None, parts: Vec::new(), tys: Vec::new(), path_ops: Vec::new() };
    let Some(st) = structure::<Trigrams>(t, bix, &sh, ctx)? else { return Ok(None) };
    let g = st.lock();
    let Some(tg) = g.downcast_ref::<Trigrams>() else { return Ok(None) };
    if snapshot.is_some_and(|s| s < tg.ts) {
        return Ok(None);
    }
    let by_gin = bix.index.method == "gin";
    let sel = conds.list.iter().fold(gin::Sel::All, |acc, (_, op, v)| acc.and(tg.select(op, v, by_gin, ctx)));
    selected(t, &tg.rows, sel, &tg.always, false, ctx)
}

/// The rows of one text column by their strings, in the order of the strings' bytes.
struct Words {
    fingerprint: String,
    ts: u64,
    rows: RowKeys,
    words: std::collections::BTreeMap<Box<[u8]>, Posting>,
    /// The memory of `words`: its strings and lists, and a share of its nodes for each.
    word_bytes: usize,
    always: Vec<u32>,
    nulls: Vec<u32>,
    built: usize,
}

impl Placing for Words {
    const ROW_CAP: bool = true;
    fn make(_: Shape, fingerprint: String, ts: u64) -> Words {
        Words { fingerprint, ts, rows: RowKeys::default(), words: Default::default(), word_bytes: 0, always: Vec::new(), nulls: Vec::new(), built: 0 }
    }
    fn add(&mut self, suffix: &[u8], vals: Option<&[Value]>) {
        let row = self.rows.push(suffix);
        match vals.and_then(|v| v.first()) {
            Some(Value::Text(s)) => {
                self.word_bytes += match self.words.get_mut(s.as_bytes()) {
                    Some(l) => l.push(row),
                    None => s.len() + gin::ENTRY + self.words.entry(s.as_bytes().into()).or_default().push(row),
                };
            }
            // (NULL: no operator holds for it.)
            Some(Value::Null) => self.nulls.push(row),
            _ => self.always.push(row),
        }
    }
    fn built(&mut self) {
        self.built = self.rows.len();
        self.rows.shrink();
        self.words.values_mut().for_each(|l| l.bytes.shrink_to_fit());
        self.word_bytes = self.words.iter().map(|(k, l)| k.len() + l.heap_bytes() + gin::ENTRY).sum();
    }
    fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    fn stale(&self) -> bool {
        self.rows.len() > 2 * self.built + 4096
    }
    fn heap_bytes(&self) -> usize {
        self.rows.heap_bytes() + self.word_bytes + (self.always.capacity() + self.nulls.capacity()) * 4
    }
    fn full(&self) -> bool {
        self.rows.full()
    }
}

impl Words {
    /// The rows `op arg` may hold for, where `op` is one of those a string's bytes decide (`narrows`).
    fn select(&self, op: &str, arg: &Value, narrows: bool) -> gin::Sel {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let Value::Text(s) = arg else { return gin::Sel::All };
        if !narrows {
            return gin::Sel::All;
        }
        let b = s.as_bytes();
        let op = match op {
            "~<~" => "<",
            "~<=~" => "<=",
            "~>~" => ">",
            "~>=~" => ">=",
            op => op,
        };
        let after = prefix_end(b);
        let (lo, hi) = match op {
            "=" => (Included(b), Included(b)),
            "<" => (Unbounded, Excluded(b)),
            "<=" => (Unbounded, Included(b)),
            ">" => (Excluded(b), Unbounded),
            ">=" => (Included(b), Unbounded),
            // (No string starts with a byte 0xff, so a prefix has an end; the empty one is every string's.)
            "^@" if b.is_empty() => (Unbounded, Unbounded),
            "^@" => (Included(b), Excluded(&after[..])),
            _ => return gin::Sel::All,
        };
        let mut rows: Vec<u32> = self.words.range::<[u8], _>((lo, hi)).flat_map(|(_, l)| l.iter()).collect();
        rows.sort_unstable();
        gin::Sel::Rows(rows)
    }
}

/// Whether `bix` is a GiST or SP-GiST index of one text column (not pg_trgm's: `trigram_index`).
fn words_index(bix: &BoundIndex) -> bool {
    matches!(bix.index.method.as_str(), "gist" | "spgist")
        && bix.index.columns.len() == 1
        && matches!(bix.keys.first().map(|k| k.ty()), Some(DataType::Text | DataType::Varchar(_)))
}

/// `candidates` for an index of one text column (`Words`).
fn word_candidates(t: &Table, bix: &BoundIndex, conds: &Conds, snapshot: Option<u64>, ctx: &ExecCtx) -> Result<Option<Found>> {
    // (What a string's bytes decide, whatever the index's collation: `<` under one that orders by
    // them, as `~<~` does under any. `=` under any here: `Conds` takes no nondeterministic one.)
    let narrows = |op: &str| match op {
        "=" | "^@" | "~<~" | "~<=~" | "~>~" | "~>=~" => true,
        "<" | "<=" | ">" | ">=" => conds.by_bytes,
        _ => false,
    };
    if !conds.list.iter().any(|(_, op, v)| narrows(op) && matches!(v, Value::Text(_))) {
        return Ok(None);
    }
    let sh = Shape { dim: None, parts: Vec::new(), tys: Vec::new(), path_ops: Vec::new() };
    let Some(st) = structure::<Words>(t, bix, &sh, ctx)? else { return Ok(None) };
    let g = st.lock();
    let Some(w) = g.downcast_ref::<Words>() else { return Ok(None) };
    if snapshot.is_some_and(|s| s < w.ts) {
        return Ok(None);
    }
    let find = |w: &Words, out: &mut Vec<u32>| {
        if let gin::Sel::Rows(sel) = conds.list.iter().fold(gin::Sel::All, |acc, (_, op, v)| acc.and(w.select(op, v, narrows(op)))) {
            out.extend(sel);
            out.extend_from_slice(&w.always);
        }
    };
    let mut rows = Vec::new();
    find(w, &mut rows);
    let prefix = index_prefix(t.oid, 0);
    let mut keys: Vec<Vec<u8>> = rows.into_iter().map(|r| w.rows.key(&prefix, r)).collect();
    drop(g);
    match own_rows::<Words>(t, bix, &sh, snapshot.is_none(), ctx, find)? {
        Some(own) => keys.extend(own),
        None => keys.extend(ctx.txn.borrow().writes_in(&prefix, &prefix_end(&prefix))?.into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k)),
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(Some(Found::Keys(keys)))
}

/// `candidates` for a GIN index over arrays, jsonb or tsvector (`gin::Elements`).
fn element_candidates(t: &Table, bix: &BoundIndex, conds: &Conds, snapshot: Option<u64>, ctx: &ExecCtx) -> Result<Option<Found>> {
    let cols = gin::element_columns(bix, ctx);
    if !conds.list.iter().any(|(c, _, _)| cols.contains(c)) {
        return Ok(None);
    }
    let path_ops = cols.iter().copied().filter(|&c| gin::path_ops(bix, c)).collect();
    let sh = Shape { dim: None, parts: cols, tys: Vec::new(), path_ops };
    let Some(st) = structure::<gin::Elements>(t, bix, &sh, ctx)? else { return Ok(None) };
    let g = st.lock();
    let Some(el) = g.downcast_ref::<gin::Elements>() else { return Ok(None) };
    if snapshot.is_some_and(|s| s < el.ts) {
        return Ok(None);
    }
    let sel = conds.list.iter().fold(gin::Sel::All, |acc, (c, op, v)| {
        acc.and(match (*op, v) {
            // (jsonb `@?` / `@@` jsonpath: the jsonpath's text.)
            ("@?" | "@@", Value::Text(p)) if bix.keys.get(*c).is_some_and(|k| k.ty() == DataType::Jsonb) => {
                el.jsonpath(*c, *op == "@?", p)
            }
            _ => el.select(*c, op, v),
        })
    });
    // (Exact: a selection exact for every condition, of the table as the structure read it,
    // which the snapshot sees as it is: nothing written to it since, by others or by the
    // transaction (`selected`).)
    // (The built-in classes' operators only: intarray's `@>` raises an error on a row's NULL
    // element, which only reading the row finds.)
    let builtin = |c: usize| {
        bix.index.columns.get(c).is_some_and(|ic| {
            ic.opclass == 0 || matches!(crate::catalog::system::opclass_name(ic.opclass).map(|(n, _)| n), Some("array_ops" | "tsvector_ops" | "jsonb_ops" | "jsonb_path_ops"))
        })
    };
    let exact = snapshot.is_some_and(|s| s >= el.ts)
        && !el.written
        && bix.predicate.is_none()
        && conds.whole
        && conds.list.iter().all(|(c, op, v)| builtin(*c) && el.exact(*c, op, v));
    selected(t, &el.rows, sel, &el.always, exact, ctx)
}

/// The data keys of the rows `sel` selects of `rows`, those always read and the
/// transaction's own writes (every one: not in the structure). None: `sel` narrows nothing.
/// `Found::Exact` when `exact` (the selection is exactly the rows the conditions hold for, as
/// the snapshot sees them) and the transaction wrote none of the table's rows.
fn selected(t: &Table, rows: &RowKeys, sel: gin::Sel, always: &[u32], exact: bool, ctx: &ExecCtx) -> Result<Option<Found>> {
    let gin::Sel::Rows(mut sel) = sel else { return Ok(None) };
    sel.extend_from_slice(always);
    let prefix = index_prefix(t.oid, 0);
    let mut keys: Vec<Vec<u8>> = sel.into_iter().map(|r| rows.key(&prefix, r)).collect();
    let own = ctx.txn.borrow().writes_in(&prefix, &prefix_end(&prefix))?;
    let exact = exact && own.is_empty();
    keys.extend(own.into_iter().filter(|(_, v)| v.is_some()).map(|(k, _)| k));
    keys.sort_unstable();
    keys.dedup();
    Ok(Some(if exact { Found::Exact(keys) } else { Found::Keys(keys) }))
}

