//! Postgres's planner estimates, for EXPLAIN: relation sizes (estimate_rel_size), column
//! widths, restriction and join selectivities (selfuncs.c) and the cost formulas of
//! costsize.c with the default cost parameters.

mod rangesel;

use crate::catalog::{Catalog, ColStats, IndexKey, Table};
use crate::exec::ExecCtx;
use crate::exec::fasthash::HashMap;
use crate::sql::expr::Expr;
use crate::types::text::FormatCtx;
use crate::types::{DataType, Value};
use std::cmp::Ordering;
use std::sync::Arc;

pub const SEQ_PAGE_COST: f64 = 1.0;
pub const CPU_TUPLE_COST: f64 = 0.01;
pub const CPU_OPERATOR_COST: f64 = 0.0025;

/// `self * b + c` as PostgreSQL's build computes `c += self * b` in its cost functions: GCC
/// contracts it into one fused multiply-add on aarch64 (its default -ffp-contract=fast,
/// with fmadd in the base ISA) and not on x86-64 (no FMA in the baseline ISA). The two
/// round differently, and EXPLAIN's two decimals show it at a boundary (mw.py's 3M-row
/// `Bitmap Index Scan on mw1_k`: 197.595 fused prints 197.59, unfused 197.60).
pub trait PgMulAdd {
    fn pg_mul_add(self, b: f64, c: f64) -> f64;
}

impl PgMulAdd for f64 {
    #[inline]
    fn pg_mul_add(self, b: f64, c: f64) -> f64 {
        if cfg!(target_arch = "aarch64") { self.mul_add(b, c) } else { self * b + c }
    }
}
const DEFAULT_EQ_SEL: f64 = 0.005;
const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
const DEFAULT_RANGE_INEQ_SEL: f64 = 0.005;
const DEFAULT_MATCH_SEL: f64 = 0.005;
const DEFAULT_UNK_SEL: f64 = 0.005;
const DEFAULT_NOT_UNK_SEL: f64 = 1.0 - DEFAULT_UNK_SEL;

/// The fixed estimates of the restriction functions (pg_operator.oprrest) of geometric,
/// array, text search, range, network and jsonb operators, for an operator the estimates
/// here don't otherwise handle: geo_selfuncs.c's contsel, areasel and positionsel, and
/// the defaults arraycontsel, tsmatchsel, rangesel, networksel and matchingsel use without
/// statistics.
fn restrict_default(d: &crate::sql::func::FuncDef) -> Option<f64> {
    let row = crate::sql::func::oper_row(d.name, d);
    Some(match row.rest {
        // contsel, areasel, positionsel.
        1302 => 0.001,
        139 => 0.005,
        1300 => 0.1,
        // arraycontsel: && overlaps, else containment.
        3817 => {
            if d.name == "&&" {
                0.01
            } else {
                0.005
            }
        }
        // tsmatchsel.
        3686 => 0.005,
        // rangesel / multirangesel (default_range_selectivity).
        3169 | 4243 => match d.name {
            "&&" => 0.01,
            "@>" | "<@" => 0.005,
            "=" => 0.005,
            _ => DEFAULT_INEQ_SEL,
        },
        // networksel.
        3560 => {
            if d.name == "&&" {
                0.01
            } else {
                0.005
            }
        }
        // matchingsel.
        5040 => 0.010,
        _ => return None,
    })
}
pub const DEFAULT_NUM_DISTINCT: f64 = 200.0;
const BLCKSZ: f64 = 8192.0;
/// work_mem (4MB), in bytes.
pub const WORK_MEM: f64 = 4096.0 * 1024.0;

thread_local! {
    /// work_mem (bytes) of the session whose statement is being planned: the settings
    /// readers (`Gucs::read`, `JoinGucs::read`, `ParCfg::read`) set it as planning starts.
    static PLAN_WORK_MEM: std::cell::Cell<f64> = const { std::cell::Cell::new(WORK_MEM) };
}

/// The planning session's work_mem, in kB (`PLAN_WORK_MEM`).
pub fn set_work_mem(kb: f64) {
    PLAN_WORK_MEM.with(|c| c.set(kb.max(64.0) * 1024.0));
}

/// work_mem in bytes, as the statement being planned has it.
pub fn work_mem() -> f64 {
    PLAN_WORK_MEM.with(|c| c.get())
}

/// clamp_row_est.
pub fn clamp_rows(r: f64) -> f64 {
    if r.is_nan() || r <= 1.0 {
        1.0
    } else {
        r.round_ties_even().min(1e100)
    }
}

/// A LATERAL subquery's Subquery Scan checks the join clauses of its parameterized path,
/// and cost_subqueryscan estimates them with clauselist_selectivity(varRelid 0, no
/// SpecialJoinInfo): restriction estimators over Vars of two relations of the level, not
/// a Var against a parameter (eqsel's get_restriction_variable fails: DEFAULT_EQ_SEL).
/// `e` with the values `level` says are that level's (`Outer(d, ..)`) as columns without
/// statistics, so `Est` takes them so.
pub fn level_vars_hidden(e: &Expr, level: &dyn Fn(usize) -> bool) -> Expr {
    e.clone()
        .transform(&mut |x| {
            Ok(match x {
                Expr::Outer(d, k, t) if level(d) => Expr::Col(usize::MAX / 4 + k, t),
                x => x,
            })
        })
        .expect("hiding a level's values")
}

/// get_typavgwidth: a type's typical width.
pub fn type_width(ty: &DataType) -> u32 {
    let len = crate::catalog::relsize::typlen(ty);
    if len > 0 {
        return len as u32;
    }
    let max = match ty {
        DataType::Varchar(m) | DataType::Bpchar(m) if *m > 4 => Some((*m as i64 - 4) * 4 + 4),
        DataType::Numeric(m) if *m > 4 => {
            let precision = ((*m - 4) >> 16) & 0xffff;
            Some(8 + 2 * ((precision as i64 + 6) / 4))
        }
        // (type_maximum_size: the bits in bytes, and two int32 headers.)
        DataType::Bit(m) | DataType::Varbit(m) if *m > 0 => Some((*m as i64 + 7) / 8 + 8),
        _ => None,
    };
    match max {
        Some(m) if matches!(ty, DataType::Bpchar(_)) => m as u32,
        Some(m) if m <= 32 => m as u32,
        Some(m) if m < 1000 => (32 + (m - 32) / 2) as u32,
        Some(_) => 32 + (1000 - 32) / 2,
        None => 32,
    }
}

/// A column's statistics (pg_statistic, not inherited).
pub fn col_stats(cat: &Catalog, table: u32, col: usize) -> Option<&ColStats> {
    // An extended statistics object's expression (pg_statistic_ext_data.stxdexpr).
    if let Some(st) = cat.statistics.get(&table) {
        return st
            .data
            .iter()
            .find(|d| !d.inherit)?
            .exprs
            .as_ref()?
            .get(col)?
            .as_ref();
    }
    // (A partitioned table has only its inherited statistics: those, for its Append.)
    // A system catalog's column has initdb's until an ANALYZE of the catalog.
    let initdb = || {
        (table < crate::catalog::FIRST_USER_OID)
            .then(|| crate::catalog::system::initdb_colstats(table, col as i16 + 1))
            .flatten()
    };
    let Some(all) = cat.colstats.get(&table) else {
        return initdb();
    };
    all.iter()
        .find(|s| s.attnum as usize == col + 1 && !s.inherit)
        .or_else(|| all.iter().find(|s| s.attnum as usize == col + 1 && s.inherit))
        .or_else(initdb)
}

/// The statistics of a variable (a column, or an index expression).
pub fn col_stats_of<'c>(cat: &'c Catalog, v: &VarRef) -> Option<&'c ColStats> {
    v.stats(cat)
}

/// A column's width: ANALYZE's average, else the type's.
pub fn col_width(cat: &Catalog, t: &Table, col: usize) -> u32 {
    match col_stats(cat, t.oid, col) {
        Some(s) if s.width > 0 => s.width as u32,
        // (A domain's column has no typmod of its own, atttypmod -1: get_typavgwidth's
        // default for a varying type, whatever the base's typmod.)
        _ if t.columns[col].domain.is_some() => type_width(&t.columns[col].ty.without_typmod()),
        _ => type_width(&t.columns[col].ty),
    }
}

/// A relation's size as the planner sees it: pages and tuples.
#[derive(Clone, Copy, Debug)]
pub struct RelSize {
    pub pages: f64,
    pub tuples: f64,
}

/// postgresGetForeignRelSize of a never-analyzed table: 10 pages of rows of `width` (its
/// reltarget's) plus a tuple header.
fn unanalyzed_size(width: u32) -> RelSize {
    RelSize { pages: 10.0, tuples: ((10 * BLCKSZ as u32) / (width + 24)) as f64 }
}

/// A never-analyzed foreign table's size by the width of the columns its scan returns
/// (None: it has statistics).
pub fn fdw_unanalyzed_size(t: &Table, width: u32, ctx: &ExecCtx) -> Option<RelSize> {
    let cat = ctx.catalog();
    cat.relstats.get(&t.oid).is_none_or(|s| s.tuples < 0.0).then(|| unanalyzed_size(width))
}

/// estimate_rel_size (table_block_relation_estimate_size): the current page count, with
/// the tuple density pg_class gives (or, never analyzed, the one the row width suggests).
pub fn rel_size(t: &Table, ctx: &ExecCtx) -> RelSize {
    if t.oid < crate::catalog::FIRST_USER_OID
        && t.next_index_id == u32::MAX
        && let Some(st) = crate::catalog::system::SysTable::by_oid(t.oid)
    {
        return crate::sql::paths::sys_size(st, ctx);
    }
    let cat = ctx.catalog();
    // A foreign table: file_fdw's estimate (by its file); else pg_class's statistics
    // (postgresGetForeignRelSize), else 10 pages of rows of its width.
    if t.foreign.is_some() {
        let width: u32 = (0..t.columns.len()).filter(|&i| !t.columns[i].dropped).map(|i| col_width(&cat, t, i)).sum();
        if let Some(s) = crate::ext::file_fdw::estimate(t, width, ctx) {
            return s;
        }
        if let Some(s) = cat.relstats.get(&t.oid).filter(|s| s.tuples >= 0.0) {
            return RelSize { pages: s.pages.max(0) as f64, tuples: s.tuples };
        }
        return unanalyzed_size(width);
    }
    let curpages = crate::exec::sizing::planned_heap_blocks(t, ctx)
        .ok()
        .flatten()
        .unwrap_or(0);
    crate::sql::literals::note_read(|| crate::sql::literals::SizeRead::Heap(t.oid, curpages));
    let mut curpages = curpages as f64;
    let (relpages, reltuples) = cat
        .relstats
        .get(&t.oid)
        .map_or((0.0, -1.0), |s| (s.pages as f64, s.tuples));
    // (Not for a table with inheritance children: relhassubclass, which stays set after
    // the last child is dropped, until a VACUUM.)
    if curpages < 10.0
        && reltuples < 0.0
        && cat.children(t.oid).is_empty()
        && !cat.class_has_subclass.contains(&t.oid)
    {
        curpages = 10.0;
    }
    if curpages == 0.0 {
        return RelSize {
            pages: 0.0,
            tuples: 0.0,
        };
    }
    let density = if reltuples >= 0.0 && relpages > 0.0 {
        reltuples / relpages
    } else {
        let width: u32 = (0..t.columns.len())
            .filter(|&i| !t.columns[i].dropped)
            .map(|i| col_width(&cat, t, i))
            .sum();
        // MAXALIGN(SizeofHeapTupleHeader) + sizeof(ItemIdData); the page's usable bytes
        // to its fillfactor (integer division), at least one row on every page.
        (((BLCKSZ as u32 - 24) * fillfactor(t) / 100 / (width + 28)) as f64).max(1.0)
    };
    RelSize {
        pages: curpages,
        tuples: (density * curpages).round_ties_even(),
    }
}

/// estimate_rel_size's tuples for a table just given new, empty files (relpages 0,
/// reltuples -1): ten pages at the density its columns' widths give.
pub fn empty_rel_tuples(t: &Table, ctx: &ExecCtx) -> f64 {
    let cat = ctx.catalog();
    if !cat.children(t.oid).is_empty() {
        return 0.0;
    }
    let width: u32 = (0..t.columns.len())
        .filter(|&i| !t.columns[i].dropped)
        .map(|i| col_width(&cat, t, i))
        .sum();
    let density = (((BLCKSZ as u32 - 24) * fillfactor(t) / 100 / (width + 28)) as f64).max(1.0);
    (density * 10.0).round_ties_even()
}

/// The table's fillfactor (RelationGetFillFactor; 100 by default).
fn fillfactor(t: &Table) -> u32 {
    t.options
        .iter()
        .find_map(|o| {
            let (k, v) = o.split_once('=')?;
            (k.trim().eq_ignore_ascii_case("fillfactor")).then(|| v.trim().parse::<u32>().ok())?
        })
        .filter(|f| (10..=100).contains(f))
        .unwrap_or(100)
}

/// A column of a base relation, as selectivity estimation needs it.
#[derive(Clone)]
pub struct VarRef {
    pub table: Arc<Table>,
    pub col: usize,
    /// The relation's tuples (RelOptInfo.tuples).
    pub tuples: f64,
    /// An index expression: the index's oid, its column and the type (its statistics are
    /// the index column's).
    pub expr: Option<(u32, usize, DataType)>,
    /// The relation's rows after its restrictions (RelOptInfo.rows; 0: not known).
    pub rows: f64,
    /// An inheritance parent's column over its whole tree: its inherited statistics.
    pub inh: bool,
    /// Read through a subquery's or a CTE's output (examine_simple_variable's recursion
    /// into it): its statistics only, never unique (the subquery may join it to
    /// duplicates; isunique stays false).
    pub sub: bool,
}

impl VarRef {
    pub fn column(table: Arc<Table>, col: usize, tuples: f64) -> VarRef {
        VarRef {
            table,
            col,
            tuples,
            expr: None,
            rows: 0.0,
            inh: false,
            sub: false,
        }
    }

    /// What the statistics are of: (relation, column).
    fn key(&self) -> (u32, usize) {
        match &self.expr {
            Some((ix, c, _)) => (*ix, *c),
            None => (self.table.oid, self.col),
        }
    }

    fn stats<'c>(&self, cat: &'c Catalog) -> Option<&'c ColStats> {
        let (rel, col) = self.key();
        if self.inh
            && self.expr.is_none()
            && let Some(s) = cat
                .colstats
                .get(&rel)
                .and_then(|all| all.iter().find(|s| s.attnum as usize == col + 1 && s.inherit))
        {
            return Some(s);
        }
        col_stats(cat, rel, col)
    }

    pub(super) fn ty(&self) -> &DataType {
        match &self.expr {
            Some((_, _, t)) => t,
            None => &self.table.columns[self.col].ty,
        }
    }

    /// A unique index on just this column (no predicate), a valid one (get_relation_info leaves
    /// the others out).
    fn unique(&self, cat: &Catalog) -> bool {
        if self.sub {
            return false;
        }
        // (An index expression: unique when the index is, on that one expression
        // (examine_variable's isunique).)
        if let Some((ix, k, _)) = &self.expr {
            return *k == 0
                && cat.indexes.get(ix).is_some_and(|ix| {
                    ix.unique && ix.valid && ix.predicate.is_none() && ix.columns.len() == 1
                });
        }
        if crate::sql::paths::sys_unique_col(&self.table, self.col) {
            return true;
        }
        self.table
            .indexes
            .iter()
            .chain(&self.table.pkey_index)
            .filter_map(|o| cat.indexes.get(o))
            .any(|ix| {
                ix.unique
                    && (ix.valid || self.table.partkey.is_some())
                    && ix.predicate.is_none()
                    && ix.columns.len() == 1
                    && matches!(ix.columns[0].key, IndexKey::Column(c) if c == self.col)
            })
    }

    /// get_variable_numdistinct: (estimate, is it the default).
    pub fn ndistinct(&self, cat: &Catalog) -> (f64, bool) {
        let s = self.stats(cat);
        let nullfrac = s.map_or(0.0, |s| s.nullfrac as f64);
        let mut d = match s {
            Some(s) => s.distinct as f64,
            None if matches!(self.ty(), DataType::Bool) => 2.0,
            None => 0.0,
        };
        if self.unique(cat) {
            d = -(1.0 - nullfrac);
        }
        if d > 0.0 {
            return (clamp_rows(d), false);
        }
        if self.tuples <= 0.0 {
            return (DEFAULT_NUM_DISTINCT, true);
        }
        if d < 0.0 {
            return (clamp_rows(-d * self.tuples), false);
        }
        if self.tuples < DEFAULT_NUM_DISTINCT {
            return (clamp_rows(self.tuples), false);
        }
        (DEFAULT_NUM_DISTINCT, true)
    }
}

impl VarRef {
    /// estimate_array_length of an array column: its average count of distinct elements (STATISTIC_KIND_DECHIST's last number).
    pub fn array_length(&self, cat: &Catalog) -> Option<f64> {
        const DECHIST: i16 = 5;
        let slot = self.stats(cat)?.slots.iter().find(|x| x.kind == DECHIST)?;
        slot.numbers.as_ref()?.iter().last().map(|n| clamp_rows(*n as f64))
    }
}

/// A statistics slot's values (parsed) and numbers.
fn slot(
    s: &ColStats,
    kind: i16,
    fmt: &FormatCtx,
) -> Option<(Arc<Vec<Value>>, Vec<f64>)> {
    if VALUES_HIDDEN.get() {
        return None;
    }
    let sl = s.slots.iter().find(|x| x.kind == kind)?;
    let numbers = sl
        .numbers
        .as_ref()
        .map(|n| n.iter().map(|x| *x as f64).collect())
        .unwrap_or_default();
    let values = match &sl.values {
        Some((ty, vals)) => slot_values(sl, ty, vals, fmt)?,
        None => Arc::default(),
    };
    Some((values, numbers))
}

/// `slot`'s values alone (no copy of its numbers made).
fn slot_vals(s: &ColStats, kind: i16, fmt: &FormatCtx) -> Option<Arc<Vec<Value>>> {
    if VALUES_HIDDEN.get() {
        return None;
    }
    let sl = s.slots.iter().find(|x| x.kind == kind)?;
    match &sl.values {
        Some((ty, vals)) => slot_values(sl, ty, vals, fmt),
        None => Some(Arc::default()),
    }
}

thread_local! {
    /// Statistics slots' values parsed lately, of types whose input reads the settings
    /// (dates and times; every estimate of a clause over a column parses its histogram or
    /// MCV list, which planning a custom plan per execution does again and again): by the
    /// settings' generation, the type and the texts.
    static SLOT_VALUES: std::cell::RefCell<std::collections::VecDeque<(u64, DataType, Vec<String>, Arc<Vec<Value>>)>> =
        Default::default();
}

const SLOT_VALUES_CACHED: usize = 64;

/// Slot `sl`'s values (`vals`, of type `ty`) parsed as the column's type under `fmt` (None:
/// one doesn't parse).
pub(crate) fn slot_values(
    sl: &crate::catalog::StatSlot,
    ty: &DataType,
    vals: &[String],
    fmt: &FormatCtx,
) -> Option<Arc<Vec<Value>>> {
    let parse = || {
        vals.iter()
            .map(|v| crate::types::text::parse_value(v, ty, fmt))
            .collect::<crate::error::Result<Vec<_>>>()
            .ok()
            .map(Arc::new)
    };
    // Types whose input reads nothing but the text are parsed once per slot, for every
    // session (`StatSlot::parsed`). (Not enums, reg* types, domains or composites, whose
    // input reads the catalog.)
    use DataType as T;
    if matches!(
        ty,
        T::Bool
            | T::Int2
            | T::Int4
            | T::Int8
            | T::Float4
            | T::Float8
            | T::Numeric(_)
            | T::Text
            | T::Varchar(_)
            | T::Bpchar(_)
            | T::Name
            | T::Uuid
            | T::Oid
    ) {
        let v = sl.parsed.0.get_or_init(parse);
        #[cfg(debug_assertions)]
        assert_eq!(
            format!("{:?}", v.as_deref()),
            format!("{:?}", parse()),
            "a statistics slot's values parsed for another text"
        );
        return v.clone();
    }
    // Those whose input reads the settings too, by the settings.
    let by_settings = matches!(
        ty,
        T::Date | T::Time(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_)
    );
    if fmt.settings == 0 || !by_settings {
        return parse();
    }
    let hit = SLOT_VALUES.with(|c| {
        c.borrow()
            .iter()
            .find(|(g, t, v, _)| *g == fmt.settings && t == ty && v.as_slice() == vals)
            .map(|e| e.3.clone())
    });
    if let Some(v) = hit {
        return Some(v);
    }
    let parsed = parse()?;
    SLOT_VALUES.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= SLOT_VALUES_CACHED {
            c.pop_front();
        }
        c.push_back((fmt.settings, ty.clone(), vals.to_vec(), parsed.clone()));
    });
    Some(parsed)
}

/// Compare as the column's type does: bpchar ignores trailing spaces.
fn cmp_as(a: &Value, b: &Value, ty: &DataType) -> Ordering {
    // (Integers first: a statistics slot's hundred values are compared one by one.)
    match (a, b) {
        (Value::Int4(x), Value::Int4(y)) => return x.cmp(y),
        (Value::Int8(x), Value::Int8(y)) => return x.cmp(y),
        _ => {}
    }
    if let (Value::Text(x), Value::Text(y)) = (a, b) {
        let (x, y) = match ty {
            DataType::Bpchar(_) => (x.trim_end_matches(' '), y.trim_end_matches(' ')),
            _ => (&**x, &**y),
        };
        // (Under the operator's collation, the statistics' values as its function compares.)
        return OP_COLL.with(|c| match &*c.borrow() {
            Some(Some(c)) if !c.bytewise() || !c.deterministic => c.cmp(x, y),
            _ => x.cmp(y),
        });
    }
    // (A date against a timestamp: the cross-type operators compare the date as the
    // timestamp of its midnight, infinite dates as infinite timestamps.)
    use crate::sql::func::ops::date_instant;
    match (a, b) {
        (Value::Date(d), Value::Timestamp(t) | Value::Timestamptz(t)) => return date_instant(*d).cmp(t),
        (Value::Timestamp(t) | Value::Timestamptz(t), Value::Date(d)) => return t.cmp(&date_instant(*d)),
        _ => {}
    }
    // (An enum's, a composite's, an array's or a range's own order: the operator carries it.)
    if !a.is_null() && !b.is_null() && ty.own_order()
        && let Some(Some(c)) = OP_COLL.with(|c| c.borrow().clone())
    {
        return crate::types::collation::cmp_values(&c, a, b);
    }
    cmp(a, b)
}

thread_local! {
    /// The collation of the operator whose selectivity is being estimated (see `op_coll`;
    /// None: no operator's, Some(None): an operator without one).
    static OP_COLL: std::cell::RefCell<Option<Option<std::sync::Arc<crate::types::collation::Collation>>>> =
        const { std::cell::RefCell::new(None) };
}

/// While the guard lives, statistics' strings compare under operator `d`'s collation.
fn op_coll(d: &crate::sql::func::FuncDef) -> crate::scoped::RefGuard<Option<Option<std::sync::Arc<crate::types::collation::Collation>>>> {
    crate::scoped::set_ref(&OP_COLL, Some(d.coll.clone()), "costs::OP_COLL")
}

/// Microseconds in a day: a date on the timestamps' scale.
const USECS_PER_DAY: i64 = 86_400_000_000;

fn cmp(a: &Value, b: &Value) -> Ordering {
    crate::exec::agg::cmp_rows(std::slice::from_ref(a), std::slice::from_ref(b))
}

/// Estimation context: the catalog, and how column references resolve.
pub struct Est<'a> {
    pub cat: &'a Catalog,
    pub fmt: &'a FormatCtx,
    pub vars: &'a dyn Fn(usize) -> Option<VarRef>,
    /// Expressions with statistics of their own (index expressions).
    pub exprs: &'a [(Expr, VarRef)],
    /// get_actual_variable_range: a column's current minimum (true) or maximum, read from
    /// the data when an index has it as its first column.
    /// The column's actual end (`min`: its least), read for the clause `clause` names (its
    /// constant and operator): PostgreSQL reads it once a clause, its selectivity kept with it
    /// (`RestrictInfo::norm_selec`), so two clauses of a column read it twice.
    pub endpoint: Option<&'a dyn Fn(&VarRef, bool, &str) -> Option<Value>>,
    /// A column without statistics of a small relation (a CTE's, VALUES'): its distinct
    /// count, the relation's tuples (get_variable_numdistinct).
    pub distinct: Option<&'a dyn Fn(usize) -> Option<f64>>,
    /// What clauses of user-defined operators need (None: they get no estimate of their
    /// own).
    pub user: Option<&'a UserOps<'a>>,
    /// The clauses are one relation's restrictions: `var = var` of it is no join clause
    /// (eqsel's get_restriction_variable fails: DEFAULT_EQ_SEL).
    pub same_rel: bool,
}

/// Estimating a clause of a user-defined operator (CREATE OPERATOR ... RESTRICT = eqsel,
/// scalarltsel, ...): selfuncs.c calls the operator's function on the statistics' values.
pub struct UserOps<'a> {
    pub ctx: &'a ExecCtx<'a>,
}

thread_local! {
    /// The function being estimated may not see the statistics' values (statistic_proc_security_check):
    /// `slot` has none for it. An estimate tells of the values it is made from, by EXPLAIN or by the plan.
    static VALUES_HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// acl_ok of the statement's tables as `Planner::rel` found it, where it isn't plain: whether statistics may
    /// reach a function that isn't leakproof (all_rows_selectable: SELECT as the user the scan checks as, and
    /// no policies): any (None), or those of these columns only.
    static READABLE: std::cell::RefCell<HashMap<u32, Option<Vec<bool>>>> = std::cell::RefCell::default();
}

/// Per-statement scratch back at rest (`scoped::reset_statement_scratch`).
pub(crate) fn reset_scratch() {
    VALUES_HIDDEN.set(false);
    READABLE.with_borrow_mut(HashMap::clear);
}

/// acl_ok of `table` (`READABLE`): named more than once, for each as the least of them may.
pub(crate) fn note_readable(table: u32, cols: Option<Vec<bool>>) {
    READABLE.with_borrow_mut(|r| {
        let had = r.entry(table).or_insert(None);
        match (had, cols) {
            (Some(had), Some(cols)) => had.iter_mut().zip(cols).for_each(|(a, b)| *a &= b),
            (had, Some(cols)) => *had = Some(cols),
            (_, None) => {}
        }
    });
}

/// Whether `v`'s statistics may reach any function. (Of a table no scan was planned of, a kept plan's: not if
/// it has policies.)
pub(crate) fn readable(v: &VarRef) -> bool {
    READABLE.with_borrow(|r| match r.get(&v.table.oid) {
        Some(None) => true,
        Some(Some(cols)) => v.expr.is_none() && cols.get(v.col) == Some(&true),
        None => !v.table.rls,
    })
}

/// `readable` of statistics on several columns of `t`, by a clause that reads `cols` of them.
pub(crate) fn all_readable(t: &Table, cols: &[usize]) -> bool {
    READABLE.with_borrow(|r| match r.get(&t.oid) {
        Some(None) => true,
        Some(Some(may)) => !cols.is_empty() && cols.iter().all(|c| may.get(*c) == Some(&true)),
        None => !t.rls,
    })
}

/// Whether the comparisons of a type's btree operator class are leakproof (pg_proc.proleakproof of its
/// operators' functions and of its support function).
pub(crate) fn compares_leakproof(ty: &DataType) -> bool {
    !matches!(
        ty,
        DataType::Numeric(_) | DataType::Array(_) | DataType::Enum(..) | DataType::Jsonb | DataType::Row(_) | DataType::Record | DataType::Range(..)
            | DataType::Multirange(..) | DataType::Base(_) | DataType::TsVector | DataType::TsQuery | DataType::GBox | DataType::Line | DataType::Path | DataType::Aclitem
    )
}

/// While the guard lives `v`'s values are hidden, if its type's own comparisons may not see them.
fn compared(v: &VarRef) -> Option<crate::scoped::CellGuard<bool>> {
    (!VALUES_HIDDEN.get() && !compares_leakproof(v.ty()) && !readable(v)).then(|| crate::scoped::set(&VALUES_HIDDEN, true, "costs::VALUES_HIDDEN"))
}

fn nullfrac_of(s: Option<&ColStats>) -> f64 {
    s.map_or(0.0, |s| s.nullfrac as f64)
}

/// The user-defined operator (pg_operator) a binary call shows as, with a function.
pub(crate) fn user_operator<'c>(
    cat: &'c Catalog,
    d: &crate::sql::func::FuncDef,
) -> Option<&'c crate::catalog::Operator> {
    if cat.operators.is_empty() || d.args.len() != 2 || crate::sql::func::oper_row(d.name, d).oid != 0 {
        return None;
    }
    let (schema, name) = match d.name.strip_prefix("OPERATOR(").and_then(|x| x.strip_suffix(')')) {
        Some(q) => {
            let (sc, n) = q.rsplit_once('.')?;
            (Some(sc), n)
        }
        None => (None, d.name),
    };
    cat.operators
        .values()
        .find(|o| {
            o.name == name
                && o.func != 0
                && o.left.as_ref().is_some_and(|l| l.same_base(&d.args[0]))
                && o.right.same_base(&d.args[1])
                && schema.is_none_or(|sc| cat.schema_name(o.schema) == sc)
        })
        .map(|o| &**o)
}

/// A comparison operator: (`<`-like?, includes equality?).
fn ineq(op: &str) -> Option<(bool, bool)> {
    Some(match op {
        "<" | "~<~" => (false, false),
        "<=" | "~<=~" => (false, true),
        ">" | "~>~" => (true, false),
        ">=" | "~>=~" => (true, true),
        _ => return None,
    })
}

/// The text_pattern_ops comparisons: the histogram (sorted by `<`) can't serve them.
fn pattern_cmp(op: &str) -> bool {
    matches!(op, "~<~" | "~<=~" | "~>~" | "~>=~")
}

fn commute(op: &str) -> &str {
    match op {
        "<" => ">",
        ">" => "<",
        "<=" => ">=",
        ">=" => "<=",
        o => o,
    }
}

/// An expression stripped of no-op relabelings.
pub(crate) fn strip(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(x, _) => strip(x),
        Expr::Cast(x, from, to, _) if binary_coercible(from, to) => strip(x),
        e => e,
    }
}

/// A cast to or from a string type that pg_cast has no function for: CoerceViaIO.
pub(crate) fn io_cast(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    let string = |t: &DataType| matches!(t, T::Text | T::Varchar(_) | T::Bpchar(_));
    let with_function = |t: &DataType| {
        matches!(
            t,
            T::Bool | T::Char | T::Name | T::Inet | T::Cidr | T::Xml | T::Regclass
        ) || string(t)
    };
    // (pg_cast's functions from a string type: "char", name, xml and regclass only;
    // bool, inet and cidr read one through their input functions.)
    let from_string = |t: &DataType| matches!(t, T::Char | T::Name | T::Xml | T::Regclass) || string(t);
    // (regclass has text's input function, text(regclass) no cast: CoerceViaIO.)
    (string(to) && !(with_function(from) && !matches!(from, T::Regclass))) || (string(from) && !from_string(to))
}

/// The function a cast to a type with a modifier runs after its conversion to the type
/// (coerce_type_typmod: the type's length coercion, `varchar(varchar, int4, bool)` and the
/// like, over the value once it is of the type: a relabeled text, or the result of the
/// cast's own function or I/O conversion), which `relabels` and `io_cast` don't count.
/// Not for a varchar known to fit (varchar_support drops the call), nor where the cast
/// counted is that coercion already (the type's own values, a string to bpchar(n), bit
/// strings among themselves).
pub(crate) fn length_coercion(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    if to.typmod() < 0 {
        return false;
    }
    match (from, to) {
        (T::Varchar(m), T::Varchar(n)) => *m < 0 || m > n,
        (_, T::Varchar(_)) => true,
        (T::Text | T::Varchar(_) | T::Xml, T::Bpchar(_)) => false,
        (T::Bit(_) | T::Varbit(_), T::Bit(_) | T::Varbit(_)) => false,
        // (`bit(int4, int4)` takes the length itself.)
        (T::Int4 | T::Int8, T::Bit(_)) => false,
        (
            _,
            T::Bpchar(_) | T::Numeric(_) | T::Bit(_) | T::Varbit(_) | T::Time(_) | T::Timetz(_) | T::Timestamp(_)
            | T::Timestamptz(_) | T::Interval(_),
        ) => !from.same_base(to),
        _ => false,
    }
}

/// A cast that leaves the value as it is (a RelabelType): its types are binary-coercible
/// and no length coercion follows.
pub(crate) fn binary_coercible(from: &DataType, to: &DataType) -> bool {
    relabels(from, to) && !length_coercion(from, to)
}

/// pg_cast's castmethod 'b' pairs (and a type to itself without its modifier): the
/// conversion itself runs no function.
fn relabels(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    // (pg_cast's castmethod 'b': integer, oid and the reg* types among themselves, through
    // integer or oid, and regproc / regprocedure, regoper / regoperator.)
    let reg = |t: &DataType| {
        matches!(
            t,
            T::Regclass
                | T::Regtype
                | T::Regproc
                | T::Regprocedure
                | T::Regnamespace
                | T::Regrole
                | T::Regconfig
                | T::Regdictionary
                | T::Regoper
                | T::Regoperator
                | T::Regcollation
        )
    };
    let oidish = |t: &DataType| matches!(t, T::Int4 | T::Oid);
    // (The length coercions their support functions drop, the value known to fit:
    // numeric_support for a precision no smaller at the same scale, TemporalSimplify for
    // a precision no smaller or the type's most, varbit_support for a length no smaller.)
    let fits = match (from, to) {
        (T::Numeric(m), T::Numeric(n)) => {
            *m >= 4 && *n >= 4 && ((m - 4) & 0xffff) == ((n - 4) & 0xffff) && ((n - 4) >> 16) >= ((m - 4) >> 16)
        }
        (T::Timestamp(m), T::Timestamp(n))
        | (T::Timestamptz(m), T::Timestamptz(n))
        | (T::Time(m), T::Time(n))
        | (T::Timetz(m), T::Timetz(n)) => *n >= 6 || (*m >= 0 && n >= m),
        (T::Varbit(m), T::Varbit(n)) => *m > 0 && m <= n,
        _ => false,
    };
    from == to
        || fits
        // (Dropping a length modifier is a relabeling.)
        || (from.same_base(to) && to.typmod() < 0)
        || matches!(
            (from, to),
            (T::Varchar(_) | T::Text, T::Varchar(_) | T::Text)
                | (T::Name, T::Text)
                | (T::Xml, T::Text | T::Varchar(_))
                | (T::Cidr, T::Inet)
                | (T::Regproc, T::Regprocedure)
                | (T::Regprocedure, T::Regproc)
                | (T::Regoper, T::Regoperator)
                | (T::Regoperator, T::Regoper)
        )
        // (To a length, the length coercion function runs all the same.)
        || (matches!(from, T::Text | T::Varchar(_) | T::Xml) && matches!(to, T::Bpchar(m) if *m < 0))
        || (matches!(from, T::Bit(_) | T::Varbit(_)) && matches!(to, T::Bit(m) | T::Varbit(m) if *m < 0))
        || (oidish(from) && (oidish(to) || reg(to)))
        || (reg(from) && oidish(to))
}

/// A constant (after folding): Some(None) for a non-constant one that is still a
/// pseudo-constant (a parameter).
fn constant(e: &Expr) -> Option<Option<Value>> {
    match strip(e) {
        Expr::Const(v, _) => Some(Some(v.clone())),
        Expr::Cast(x, _, _, _) => match strip(x) {
            Expr::Const(..) => Some(None),
            _ => None,
        },
        Expr::Param(..) | Expr::Outer(..) => Some(None),
        // Any other pseudo-constant: a value known only when run.
        e if crate::sql::binder::optimize::pseudo_constant(e) => Some(None),
        _ => None,
    }
}

/// An expression over no column whose value isn't the statement's one value: it calls a
/// VOLATILE function (a user's, not inlined, is a subquery).
fn volatile_value(e: &Expr) -> bool {
    let (mut vars, mut volatile) = (false, false);
    e.walk(&mut |x| match x {
        Expr::Col(..) | Expr::Agg(..) | Expr::Window(..) | Expr::Srf(..) | Expr::Grouping(..) => vars = true,
        Expr::Call(d, ..) if d.volatility == 'v' => volatile = true,
        Expr::Subquery(s) if s.func == Some('v') => volatile = true,
        Expr::Subquery(s) if s.func.is_none() => vars = true,
        _ => {}
    });
    volatile && !vars
}

impl Est<'_> {
    /// `constant`, a cast of a constant left to run (a custom plan's value through a stable
    /// input routine) evaluated as estimate_expression_value evaluates it; so is a call of a
    /// built-in immutable or stable function of constants (`to_tsquery('a')`, `now()`),
    /// where the planner's context is at hand (`UserOps`). (A call that fails is left to
    /// run, which raises its error.)
    fn constant(&self, e: &Expr) -> Option<Option<Value>> {
        if let Expr::Cast(x, from, to, explicit) = strip(e)
            && let Some(Some(v)) = self.constant(x)
            && !v.is_null()
        {
            return Some(crate::types::cast::cast_value(v, from, to, self.fmt, *explicit).ok());
        }
        if let (Some(u), e @ Expr::Call(def, args, _)) = (self.user, strip(e))
            && def.oid > 0
            && def.oid < crate::catalog::FIRST_USER_OID
            && def.volatility != 'v'
            && def.srf.is_none()
            && let Some(vals) = args.iter().map(|a| self.constant(a).flatten()).collect::<Option<Vec<Value>>>()
        {
            // (Over the arguments' values as estimated: one that is a user function's call
            // was run for the estimate once, `estimate_call`, and isn't run again here.)
            let plain = args.iter().all(|a| matches!(strip(a), Expr::Const(..)));
            let over;
            let e = if plain {
                e
            } else {
                let Expr::Call(_, _, ty) = e else { unreachable!() };
                over = Expr::Call(def.clone(), args.iter().zip(vals).map(|(a, v)| Expr::Const(v, a.ty())).collect(), ty.clone());
                &over
            };
            if let Ok(v) = crate::sql::expr::eval_now(e, &[], u.ctx) {
                return Some(Some(v));
            }
        }
        // (A user's STABLE function called with constants and not inlined: run for the
        // estimate, `ExecCtx::estimate_call`. One that returns no single value stays the
        // pseudo-constant it was; one that fails fails the planning.)
        if let (Some(u), Expr::Subquery(s)) = (self.user, strip(e))
            && s.func == Some('s')
            && s.kind == crate::sql::expr::SubqueryKind::Scalar
            && s.call.as_ref().is_some_and(|c| !c.inline)
            && s.params.iter().all(|a| matches!(a, Expr::Const(..)))
        {
            return Some(u.ctx.estimate_call(s));
        }
        constant(e)
    }

    fn var(&self, e: &Expr) -> Option<VarRef> {
        match strip(e) {
            Expr::Col(i, _) => (self.vars)(*i),
            // (A COLLATE is a RelabelType once constants are folded, which examine_variable
            // looks through.)
            Expr::Collate(x, ..) => self.var(x),
            // (Postgres compares a bpchar through bpchar operators: no cast.)
            Expr::Cast(x, DataType::Bpchar(_), DataType::Text, false) => self.var(x),
            e => self
                .exprs
                .iter()
                .find(|(x, _)| x.same_as(e))
                .map(|(_, v)| v.clone()),
        }
    }

    /// get_variable_numdistinct of an expression without statistics: a boolean's 2 values, else the tuples of
    /// the relation whose columns it reads (examine_variable's vardata->rel) when they are fewer than the default.
    fn expr_distinct(&self, e: &Expr) -> Option<f64> {
        let cols = e.columns();
        let first = *cols.first()?;
        if e.ty() == DataType::Bool {
            return Some(2.0);
        }
        // (Two columns at a join may be of two relations, of one table too.)
        if !self.same_rel && cols.iter().any(|c| *c != first) {
            return None;
        }
        let tuples = match (self.vars)(first) {
            Some(v) if !v.sub => v.tuples,
            _ => self.distinct.and_then(|d| d(first))?,
        };
        (tuples > 0.0 && tuples < DEFAULT_NUM_DISTINCT).then(|| clamp_rows(tuples))
    }

    /// clauselist_selectivity: the product, with `a > x AND a < y` pairs taken as a range.
    pub fn clauses(&self, list: &[Expr]) -> f64 {
        let mut s = 1.0;
        // (var key, lo sel, hi sel) of range pairs.
        let mut ranges: Vec<((u32, usize), Option<f64>, Option<f64>, VarRef)> = Vec::new();
        for e in list {
            if let Some((v, gt, sel)) = self.ineq_clause(e) {
                let key = v.key();
                match ranges.iter_mut().find(|r| r.0 == key) {
                    Some(r) => {
                        // addRangeClause: of two bounds on one side the tighter stays.
                        let slot = if gt { &mut r.1 } else { &mut r.2 };
                        match slot {
                            Some(x) => {
                                if *x > sel {
                                    *x = sel;
                                }
                            }
                            None => *slot = Some(sel),
                        }
                    }
                    None => ranges.push((key, gt.then_some(sel), (!gt).then_some(sel), v)),
                }
                continue;
            }
            s *= self.clause(e);
        }
        for (_, lo, hi, var) in ranges {
            let nullsel = match var.stats(self.cat) {
                Some(st) => st.nullfrac as f64,
                None => DEFAULT_UNK_SEL,
            };
            let _ = &nullsel;
            match (lo, hi) {
                (Some(lo), Some(hi)) => {
                    // (A default on either side means the estimator punted.)
                    let r = if lo == DEFAULT_INEQ_SEL || hi == DEFAULT_INEQ_SEL {
                        DEFAULT_RANGE_INEQ_SEL
                    } else {
                        // (Both bounds exclude the NULLs: add them back once.)
                        let r = hi + lo - 1.0 + nullsel;
                        if r <= 0.0 {
                            if r < -0.01 { DEFAULT_RANGE_INEQ_SEL } else { 1.0e-10 }
                        } else {
                            r
                        }
                    };
                    s *= r;
                }
                (Some(x), None) | (None, Some(x)) => s *= x,
                (None, None) => {}
            }
        }
        s
    }

    /// A `var < const`-like clause: (var, is it a lower bound (`>`), selectivity).
    fn ineq_clause(&self, e: &Expr) -> Option<(VarRef, bool, f64)> {
        let Expr::Call(d, args, _) = e else {
            return None;
        };
        // (addRangeClause takes only the operators scalarltsel, scalarlesel, scalargtsel or
        // scalargesel estimate: a box's `<=` is areasel's. Asked before a side is estimated,
        // as clauselist_selectivity asks oprrest first: a user's STABLE call on the other side
        // of `p <@ f()` isn't run for it, `estimate_call`.)
        if args.len() != 2 || ineq(d.name).is_none() || crate::sql::func::ineq_rest_unlike_scalar(d.name, d).is_some() {
            return None;
        }
        let (var, c, op) = match (self.var(&args[0]), self.constant(&args[1])) {
            (Some(v), Some(c)) => (v, c, d.name),
            _ => match (self.constant(&args[0]), self.var(&args[1])) {
                (Some(c), Some(v)) => (v, c, commute(d.name)),
                _ => return None,
            },
        };
        let (gt, eq) = ineq(op)?;
        let _g = op_coll(d);
        Some((
            var.clone(),
            gt,
            self.scalar_ineq(&var, c.as_ref(), gt, eq, !pattern_cmp(op)),
        ))
    }

    /// clause_selectivity.
    pub fn clause(&self, e: &Expr) -> f64 {
        if !VALUES_HIDDEN.get() && self.hides(e) {
            let _hidden = crate::scoped::set(&VALUES_HIDDEN, true, "costs::VALUES_HIDDEN");
            return self.clause(e);
        }
        match e {
            Expr::And(list) => self.clauses(list),
            Expr::Or(list) => {
                let mut s = 0.0;
                for x in list {
                    let s2 = self.clause(x);
                    s = s + s2 - s * s2;
                }
                s
            }
            Expr::Not(x) => 1.0 - self.clause(x),
            // (A DistinctExpr: its `=` estimated as an OpExpr, negated, clause_selectivity_ext;
            // IS NOT DISTINCT FROM is a NOT over it.)
            // (Against a NULL constant: the NullTest it stands for, make_nulltest_from_distinct.)
            Expr::IsDistinct(a, b, not, _) if matches!(**b, Expr::Const(Value::Null, _)) => {
                self.clause(&Expr::IsNull(a.clone(), !*not))
            }
            Expr::IsDistinct(a, b, not, op) => {
                let s = 1.0 - self.clause(&Expr::Call(op.clone(), vec![(**a).clone(), (**b).clone()], DataType::Bool));
                if *not { 1.0 - s } else { s }
            }
            // rowcomparesel: the first pair's comparison.
            Expr::RowCompare(rc) => rc.cmps.first().map_or(DEFAULT_INEQ_SEL, |c| self.clause(c)),
            Expr::Const(Value::Bool(b), _) => {
                if *b {
                    1.0
                } else {
                    0.0
                }
            }
            Expr::Const(Value::Null, _) => 0.0,
            Expr::IsNull(x, not) => {
                let Some(v) = self.var(x) else {
                    return if *not { DEFAULT_NOT_UNK_SEL } else { DEFAULT_UNK_SEL };
                };
                match v.stats(self.cat) {
                    Some(s) => {
                        let nf = s.nullfrac as f64;
                        if *not { 1.0 - nf } else { nf }
                    }
                    None if *not => DEFAULT_NOT_UNK_SEL,
                    None => DEFAULT_UNK_SEL,
                }
            }
            Expr::Col(..) | Expr::Relabel(..) if self.var(e).is_some() => {
                let v = self.var(e).unwrap();
                if v.stats(self.cat).is_some() {
                    self.eq_const(&v, Some(&Value::Bool(true)))
                } else {
                    0.5
                }
            }
            // (IS JSON is a JsonIsPredicate, no function: boolvarsel's default.)
            Expr::Call(d, _, _) if d.oid == 0 && d.name == "IS JSON" => 0.5,
            // function_selectivity: a function called by name (not an operator), without a
            // support function, has its default.
            Expr::Call(d, _, _) if d.name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') => 0.3333333,
            Expr::Call(d, args, _) if args.len() == 2 => {
                // (An equality under a nondeterministic collation: the most common values
                // compared by it, var_eq_const with the operator's collation.)
                if matches!(d.name, "=" | "<>")
                    && let Some(coll) = d.coll.as_ref().filter(|c| !c.deterministic)
                    && let Some((var, Some(c))) = match (self.var(&args[0]), self.constant(&args[1])) {
                        (Some(v), Some(c)) => Some((v, c)),
                        _ => match (self.constant(&args[0]), self.var(&args[1])) {
                            (Some(c), Some(v)) => Some((v, c)),
                            _ => None,
                        },
                    }
                {
                    let sel = self.eq_const_coll(&var, &c, coll);
                    return if d.name == "=" {
                        sel
                    } else {
                        let nf = var.stats(self.cat).map_or(0.0, |s| s.nullfrac as f64);
                        (1.0 - sel - nf).clamp(0.0, 1.0)
                    };
                }
                if let Some(o) = user_operator(self.cat, d)
                    && let Some(sel) = self.user_op(self.user, o, d, &args[0], &args[1])
                {
                    return sel;
                }
                // (An operator eqsel or neqsel estimates under another name: point `~=`.)
                match crate::sql::func::eq_rest_under_other_name(d.name, d).unwrap_or(0) {
                    101 => {
                        let _g = op_coll(d);
                        return self.binary_op("=", &args[0], &args[1]);
                    }
                    102 => {
                        let _g = op_coll(d);
                        return self.binary_op("<>", &args[0], &args[1]);
                    }
                    _ => {}
                }
                if d.name == "@@"
                    && crate::sql::func::oper_row(d.name, d).rest == 3686
                    && let Some(sel) = self.tsmatchsel(&args[0], &args[1])
                {
                    return sel;
                }
                if matches!(d.name, "@>" | "&&" | "<@")
                    && crate::sql::func::oper_row(d.name, d).rest == 3817
                    && let Some(sel) = self.arraycontsel(d.name, &args[0], &args[1])
                {
                    return sel;
                }
                if crate::sql::func::oper_row(d.name, d).rest == 5040
                    && let Some(sel) = self.matchingsel(d.name, &args[0], &args[1])
                {
                    return sel;
                }
                if matches!(crate::sql::func::oper_row(d.name, d).rest, 3169 | 4243)
                    && let Some(sel) = self.rangesel(d.name, &args[0], &args[1])
                {
                    return sel;
                }
                match restrict_default(d) {
                    Some(sel) => sel,
                    None => {
                        let _g = op_coll(d);
                        self.binary_op(d.name, &args[0], &args[1])
                    }
                }
            }
            Expr::Call(..) => DEFAULT_INEQ_SEL,
            // function_selectivity of a function called (not inlined): its default.
            // (An operator's: one without a RESTRICT function holds for half the rows, restriction_selectivity.)
            Expr::Subquery(sq) if sq.call.is_some() => {
                let c = sq.call.as_ref().expect("checked");
                let estimated = |op: &str| {
                    let name = op.strip_prefix("OPERATOR(").and_then(|x| x.strip_suffix(')')).and_then(|q| q.rsplit_once('.')).map_or(op, |q| q.1);
                    self.cat.operators.values().any(|o| o.func == c.def.oid && o.name == name && o.restrict.is_some())
                };
                if c.oper.is_some_and(|op| !estimated(op)) { 0.5 } else { DEFAULT_INEQ_SEL }
            }
            // (A STRICT one, in its NULL check.)
            Expr::Case { else_: Some(el), .. } if matches!(&**el, Expr::Subquery(sq) if sq.call.as_ref().is_some_and(|c| c.def.strict)) => {
                self.clause(el)
            }
            Expr::ArrayOp {
                left, right, op, all,
            } => {
                if let Some(s) = self.array_containment(left, right, op, *all) {
                    return s;
                }
                // scalararraysel: equality ANY of disjoint values sums, else combine.
                let folded = match strip(right) {
                    Expr::Cast(..) => self.constant(right).flatten().map(|v| Expr::Const(v, right.ty())),
                    _ => None,
                };
                let items: Vec<Expr> = match strip(folded.as_ref().unwrap_or(&**right)) {
                    Expr::Array(items, _) => items.clone(),
                    Expr::Const(Value::Array(a), ty) => {
                        let et = ty.elem().cloned().unwrap_or(DataType::Unknown);
                        a.items.iter().map(|v| Expr::Const(v.clone(), et.clone())).collect()
                    }
                    r => {
                        // (An array known only when run: the operator's estimate against a
                        // value not a constant, for an assumed 10 elements, their
                        // probabilities not taken as disjoint.)
                        let Some(et) = r.ty().elem().cloned() else {
                            return if *all { DEFAULT_INEQ_SEL } else { 0.5 };
                        };
                        let _g = op_coll(op);
                        let s2 = self.binary_op(op.name, left, &Expr::CaseTest(et));
                        let mut s = if *all { 1.0 } else { 0.0 };
                        for _ in 0..10 {
                            s = if *all { s * s2 } else { s + s2 - s * s2 };
                        }
                        return s;
                    }
                };
                // (= ANY and <> ALL of distinct values: disjoint probabilities.)
                let disjoint = if *all { op.name == "<>" } else { op.name == "=" };
                let mut s = if *all { 1.0 } else { 0.0 };
                let mut sd = s;
                let _g = op_coll(op);
                for item in &items {
                    let s2 = self.binary_op(op.name, left, item);
                    if *all {
                        s *= s2;
                        sd += s2 - 1.0;
                    } else {
                        s = s + s2 - s * s2;
                        sd += s2;
                    }
                }
                if disjoint && (0.0..=1.0).contains(&sd) { sd } else { s }
            }
            Expr::InList(x, list, not) => {
                // scalararraysel of `x = ANY (items)` (`x <> ALL (items)`).
                let (mut s, mut sd) = if *not { (1.0, 1.0) } else { (0.0, 0.0) };
                for (item, _) in list {
                    if *not {
                        let s2 = self.binary_op("<>", x, item);
                        s *= s2;
                        sd += s2 - 1.0;
                    } else {
                        let s2 = self.binary_op("=", x, item);
                        s = s + s2 - s * s2;
                        sd += s2;
                    }
                }
                if (0.0..=1.0).contains(&sd) { sd } else { s }
            }
            _ => 0.5,
        }
    }

    /// A user-defined operator's clause by its restriction estimator: eqsel / neqsel
    /// (var_eq_const) and scalarltsel / scalarlesel / scalargtsel / scalargesel
    /// (scalarineqsel), the most common values and the histogram's entries tested with the
    /// operator's function (a histogram not sorted by it: the fraction it accepts). Without
    /// acl_ok only a leakproof function sees them. None: another estimator.
    /// statistic_proc_security_check: whether clause `e`'s operator may not see the values its column's
    /// statistics hold.
    fn hides(&self, e: &Expr) -> bool {
        use crate::sql::binder::optimize::leakproof_call;
        let asks = |op: &crate::sql::func::FuncDef, a: &Expr, b: &Expr| {
            let var = self.var(a).or_else(|| self.var(b));
            var.is_some_and(|v| !readable(&v)) && !leakproof_call(self.cat, op, &[a, b])
        };
        match e {
            Expr::Call(d, args, _) if args.len() == 2 => asks(d, &args[0], &args[1]),
            Expr::ArrayOp { left, right, op, .. } => asks(op, left, right),
            Expr::InList(x, items, _) => items.first().is_some_and(|(i, op)| asks(op, x, i)),
            _ => false,
        }
    }

    fn user_op(
        &self,
        u: Option<&UserOps<'_>>,
        o: &crate::catalog::Operator,
        d: &Arc<crate::sql::func::FuncDef>,
        l: &Expr,
        r: &Expr,
    ) -> Option<f64> {
        let rest = o.restrict.as_deref()?;
        // geo_selfuncs.c's fixed estimates (cube's and seg's operators name them).
        match rest {
            "contsel" => return Some(0.001),
            "areasel" => return Some(0.005),
            "positionsel" => return Some(0.1),
            _ => {}
        }
        let (neg, ineq) = match rest {
            "eqsel" => (false, false),
            "neqsel" => (true, false),
            "scalarltsel" | "scalarlesel" | "scalargtsel" | "scalargesel" => (false, true),
            _ => return None,
        };
        let default = match (ineq, neg) {
            (true, _) => DEFAULT_INEQ_SEL,
            (false, false) => DEFAULT_EQ_SEL,
            (false, true) => 1.0 - DEFAULT_EQ_SEL,
        };
        let (var, c, varonleft) = match (self.var(l), self.constant(r)) {
            (Some(v), Some(c)) => (v, c, true),
            _ => match (self.constant(l), self.var(r)) {
                (Some(c), Some(v)) => (v, c, false),
                _ => return Some(default),
            },
        };
        // (scalarineqsel with the var on the right: the commutator's estimate, the default
        // without one.)
        if ineq && !varonleft && o.commutator == 0 {
            return Some(default);
        }
        // neqsel: the negator's eqsel, the default without one.
        if neg && o.negator == 0 {
            return Some(default);
        }
        let Some(c) = c else {
            // (A value known only when run: var_eq_non_const; scalarineqsel's default.)
            if ineq {
                return Some(default);
            }
            let stats = var.stats(self.cat);
            let sel = self.eq_const(&var, None);
            return Some(if neg { (1.0 - sel - nullfrac_of(stats)).clamp(0.0, 1.0) } else { sel });
        };
        if c.is_null() {
            return Some(0.0);
        }
        let stats = var.stats(self.cat);
        // (Without the means to call the function: as if it may not see them.)
        let Some(u) = u else {
            return Some(if ineq {
                match stats {
                    Some(s) => (1.0 - s.nullfrac as f64) * 0.5,
                    None => DEFAULT_INEQ_SEL,
                }
            } else if var.unique(self.cat) && var.tuples >= 1.0 {
                let sel = 1.0 / var.tuples;
                if neg { 1.0 - sel - nullfrac_of(stats) } else { sel }
            } else {
                let sel = (1.0 / var.ndistinct(self.cat).0).clamp(0.0, 1.0);
                if neg { (1.0 - sel - nullfrac_of(stats)).clamp(0.0, 1.0) } else { sel }
            });
        };
        let allowed = stats.is_some() && !VALUES_HIDDEN.get();
        let cty = if varonleft { d.args[1].clone() } else { d.args[0].clone() };
        let vty = if varonleft { d.args[0].clone() } else { d.args[1].clone() };
        let call = |x: &Value| -> Option<bool> {
            let (a, b) = (Expr::Const(x.clone(), vty.clone()), Expr::Const(c.clone(), cty.clone()));
            let args = if varonleft { vec![a, b] } else { vec![b, a] };
            match crate::sql::expr::eval_now(&Expr::Call(d.clone(), args, DataType::Bool), &[], u.ctx) {
                Ok(Value::Bool(b)) => Some(b),
                _ => None,
            }
        };
        let nullfrac = stats.map_or(0.0, |s| s.nullfrac as f64);
        if ineq {
            let Some(s) = stats else {
                return Some(DEFAULT_INEQ_SEL);
            };
            let (mut mcv_sel, mut sumcommon) = (0.0, 0.0);
            let mut hist = -1.0;
            if allowed {
                if let Some((vals, nums)) = slot(s, 1, self.fmt) {
                    for (x, n) in vals.iter().zip(&nums) {
                        if call(x) == Some(true) {
                            mcv_sel += n;
                        }
                        sumcommon += n;
                    }
                }
                if let Some((vals, _)) = slot(s, 2, self.fmt)
                    && vals.len() > 1
                {
                    let n = vals.len() as f64;
                    let hits = vals.iter().filter(|x| call(x) == Some(true)).count() as f64;
                    let cutoff = 0.01 / (n - 1.0);
                    hist = (hits / n).clamp(cutoff, 1.0 - cutoff);
                }
            }
            let mut sel = 1.0 - s.nullfrac as f64 - sumcommon;
            sel *= if hist >= 0.0 { hist } else { 0.5 };
            sel += mcv_sel;
            return Some(sel.clamp(0.0, 1.0));
        }
        // var_eq_const.
        let mut sel = if var.unique(self.cat) && var.tuples >= 1.0 {
            1.0 / var.tuples
        } else if allowed {
            let s = stats.unwrap();
            let mcv = slot(s, 1, self.fmt);
            let (vals, nums) = mcv.unwrap_or_default();
            let hit = vals.iter().position(|x| call(x).map(|b| b != neg) == Some(true));
            match hit {
                Some(i) => nums[i],
                None => {
                    let sumcommon: f64 = nums.iter().sum();
                    let mut sel = (1.0 - sumcommon - nullfrac).clamp(0.0, 1.0);
                    let other = var.ndistinct(self.cat).0 - nums.len() as f64;
                    if other > 1.0 {
                        sel /= other;
                    }
                    if let Some(last) = nums.last()
                        && sel > *last
                    {
                        sel = *last;
                    }
                    sel
                }
            }
        } else {
            1.0 / var.ndistinct(self.cat).0
        };
        sel = sel.clamp(0.0, 1.0);
        if neg {
            sel = 1.0 - sel - nullfrac;
        }
        Some(sel.clamp(0.0, 1.0))
    }

    /// tsmatchsel of `l @@ r`, a tsvector column against a constant tsquery: tsquerysel over
    /// the column's most common lexemes (None: a default it doesn't know better than).
    fn tsmatchsel(&self, l: &Expr, r: &Expr) -> Option<f64> {
        let (v, c) = match (self.var(l), self.constant(r)) {
            (Some(v), Some(c)) => (v, c),
            _ => match (self.constant(l), self.var(r)) {
                (Some(c), Some(v)) => (v, c),
                _ => return None,
            },
        };
        // (A value known only when run: DEFAULT_TS_MATCH_SEL. `@@` is strict: none for NULL.)
        let c = c?;
        if c.is_null() {
            return Some(0.0);
        }
        let (DataType::TsVector, Value::TsQuery(q)) = (v.ty(), &c) else {
            return None;
        };
        if q.items.is_empty() {
            return Some(0.0);
        }
        let Some(st) = v.stats(self.cat) else {
            return Some(ts_opr_selec(&q.items, 0, None, 0.0));
        };
        let (vals, nums) = slot(st, 4, self.fmt).unwrap_or_default();
        let sel = if !vals.is_empty() && nums.len() == vals.len() + 2 {
            let lookup: Vec<(&str, f64)> = vals
                .iter()
                .zip(&nums)
                .map(|(v, n)| (if let Value::Text(t) = v { &**t } else { "" }, *n))
                .collect();
            ts_opr_selec(&q.items, 0, Some(&lookup), nums[nums.len() - 2])
        } else {
            ts_opr_selec(&q.items, 0, None, 0.0)
        };
        Some(sel * (1.0 - st.nullfrac as f64))
    }

    /// matchingsel (generic_restriction_selectivity) of jsonb operator `op` between a column
    /// and a constant: the operator applied to the column's most common values and to its
    /// histogram's inner entries, the default 0.010 weighed in for a histogram under 100
    /// entries. None: not a column against a constant, or an operator not modelled.
    fn matchingsel(&self, op: &str, l: &Expr, r: &Expr) -> Option<f64> {
        const DEFAULT_MATCHING_SEL: f64 = 0.010;
        let test = crate::sql::func::json::matching_test(op)?;
        let (v, c, varonleft) = match (self.var(l), self.constant(r)) {
            (Some(v), Some(c)) => (v, c, true),
            _ => match (self.constant(l), self.var(r)) {
                (Some(c), Some(v)) => (v, c, false),
                _ => return None,
            },
        };
        let Some(c) = c else {
            return Some(0.0);
        };
        let holds = |x: &Value| if varonleft { test(x, &c, self.fmt) } else { test(&c, x, self.fmt) };
        let s = v.stats(self.cat);
        let (mut mcvsel, mut mcvsum) = (0.0, 0.0);
        if let Some((vals, nums)) = s.and_then(|s| slot(s, 1, self.fmt)) {
            for (x, f) in vals.iter().zip(&nums) {
                if holds(x) {
                    mcvsel += f;
                }
                mcvsum += f;
            }
        }
        // histogram_selectivity (at least 10 entries, the first and last skipped).
        let (hist, hist_size) = match s.and_then(|s| slot(s, 2, self.fmt)) {
            Some((vals, _)) if vals.len() >= 10 => {
                let n = vals.len();
                let hits = vals[1..n - 1].iter().filter(|x| holds(x)).count();
                (hits as f64 / (n - 2) as f64, n)
            }
            Some((vals, _)) => (-1.0, vals.len()),
            None => (-1.0, 0),
        };
        let mut selec = if hist < 0.0 {
            DEFAULT_MATCHING_SEL
        } else if hist_size < 100 {
            let w = hist_size as f64 / 100.0;
            hist.pg_mul_add(w, DEFAULT_MATCHING_SEL * (1.0 - w))
        } else {
            hist
        };
        selec = selec.clamp(0.0001, 0.9999);
        let nullfrac = s.map_or(0.0, |s| s.nullfrac as f64);
        Some(selec.pg_mul_add(1.0 - nullfrac - mcvsum, mcvsel).clamp(0.0, 1.0))
    }

    /// arraycontsel of `l op r` (`@>`, `&&`, `<@`) for an array column against a constant
    /// array: calc_arraycontsel from the column's most common elements (None: the operator's
    /// default, which `<@` keeps, mcelem_array_contained_selec not being modelled).
    fn arraycontsel(&self, op: &str, l: &Expr, r: &Expr) -> Option<f64> {
        let (v, c, op) = match (self.var(l), self.constant(r)) {
            (Some(v), Some(c)) => (v, c, op),
            _ => match (self.constant(l), self.var(r)) {
                (Some(c), Some(v)) => (
                    v,
                    c,
                    match op {
                        "@>" => "<@",
                        "<@" => "@>",
                        o => o,
                    },
                ),
                _ => return None,
            },
        };
        let Some(c) = c else {
            return Some(0.0);
        };
        let (DataType::Array(et), Value::Array(a)) = (v.ty(), &c) else {
            return None;
        };
        if **et != a.elem || op == "<@" {
            return None;
        }
        // (A NULL in the constant: `@>` matches nothing, `&&` ignores it.)
        let mut items: Vec<&Value> = Vec::with_capacity(a.items.len());
        for x in &a.items {
            if x.is_null() {
                if op == "@>" {
                    return Some(0.0);
                }
            } else {
                items.push(x);
            }
        }
        let ty = a.elem.clone();
        // (Its elements are compared, calc_arraycontsel: by their type's function.)
        let _seen = compares_leakproof(&ty).then(|| crate::scoped::set(&VALUES_HIDDEN, false, "costs::VALUES_HIDDEN"));
        items.sort_by(|x, y| cmp_as(x, y, &ty));
        // mcelem_array_contain_overlap_selec.
        let stats = v.stats(self.cat);
        let (vals, nums) = stats.and_then(|st| slot(st, 4, self.fmt)).unwrap_or_default();
        let numbers = !vals.is_empty() && nums.len() == vals.len() + 3;
        let minfreq = if numbers { nums[vals.len()] } else { 2.0 * 0.005 };
        let mut selec: f64 = if op == "@>" { 1.0 } else { 0.0 };
        let mut at = 0;
        for (i, x) in items.iter().enumerate() {
            if i > 0 && cmp_as(items[i - 1], x, &ty) == Ordering::Equal {
                continue;
            }
            let mut matched = false;
            while at < vals.len() {
                match cmp_as(&vals[at], x, &ty) {
                    Ordering::Less => at += 1,
                    o => {
                        matched = o == Ordering::Equal;
                        break;
                    }
                }
            }
            let elem = if matched && numbers {
                at += 1;
                nums[at - 1]
            } else {
                0.005_f64.min(minfreq / 2.0)
            };
            selec = if op == "@>" { selec * elem } else { selec + elem - selec * elem };
            selec = selec.clamp(0.0, 1.0);
        }
        if let Some(st) = stats {
            selec *= 1.0 - st.nullfrac as f64;
        }
        Some(selec.clamp(0.0, 1.0))
    }

    /// scalararraysel_containment: `const = ANY (array column)` estimated as `column @>
    /// ARRAY[const]` from the column's most common elements (`<> ALL`: the complement).
    fn array_containment(
        &self,
        left: &Expr,
        right: &Expr,
        op: &crate::sql::func::FuncDef,
        all: bool,
    ) -> Option<f64> {
        let eq = match (op.name, all) {
            ("=", false) => true,
            ("<>", true) => false,
            _ => return None,
        };
        let Expr::Const(c, _) = strip(left) else {
            return None;
        };
        let v = self.var(right)?;
        if !matches!(v.ty(), DataType::Array(_)) {
            return None;
        }
        if c.is_null() {
            return Some(0.0);
        }
        // mcelem_array_contain_overlap_selec of one element.
        let contains = |vals: &[Value], nums: &[f64]| {
            let numbers = nums.len() == vals.len() + 3;
            let minfreq = if numbers { nums[vals.len()] } else { 2.0 * 0.005 };
            match vals.iter().position(|x| cmp(x, c) == Ordering::Equal) {
                Some(i) if numbers => nums[i],
                _ => (minfreq / 2.0).min(0.005),
            }
        };
        let mut selec = match v.stats(self.cat) {
            Some(st) => {
                let (vals, nums) = slot(st, 4, self.fmt).unwrap_or_default();
                contains(&vals, &nums) * (1.0 - st.nullfrac as f64)
            }
            None => contains(&[], &[]),
        };
        if !eq {
            selec = 1.0 - selec;
        }
        Some(selec)
    }

    fn binary_op(&self, op: &str, l: &Expr, r: &Expr) -> f64 {
        let mut varonleft = true;
        // (get_restriction_variable takes any other side that reads none of the relation's
        // columns: a VOLATILE call too, a value not known, var_eq_non_const.)
        let other = |x: &Expr| self.constant(x).or_else(|| volatile_value(x).then_some(None));
        let (var, c, op) = match (self.var(l), other(r)) {
            (Some(v), Some(c)) => (v, c, op),
            _ => match (other(l), self.var(r)) {
                (Some(c), Some(v)) => {
                    varonleft = false;
                    (v, c, commute(op))
                }
                _ => {
                    // An expression without statistics against a NULL: the (strict)
                    // operator never holds.
                    let null = |x: &Expr| matches!(strip(x), Expr::Const(Value::Null, _));
                    let var_side = |x: &Expr| self.constant(x).is_none();
                    if ((null(r) && var_side(l)) || (null(l) && var_side(r)))
                        && (matches!(op, "=" | "<>") || ineq(op).is_some())
                    {
                        return 0.0;
                    }
                    // (A column of a small relation without statistics against a
                    // constant: one of its tuples' values, var_eq_const.)
                    let small = |x: &Expr| match strip(x) {
                        Expr::Col(i, _) => self.distinct.and_then(|d| d(*i)),
                        x => self.expr_distinct(x),
                    };
                    let nd = match op {
                        "=" | "<>" => (self.constant(r).and_then(|_| small(l)))
                            .or_else(|| self.constant(l).and_then(|_| small(r)))
                            .map(|d| d.max(1.0)),
                        _ => None,
                    };
                    if let Some(d) = nd {
                        match op {
                            "=" => return 1.0 / d,
                            "<>" => return 1.0 - 1.0 / d,
                            _ => {}
                        }
                    }
                    return match op {
                        "=" => {
                            // var = var of the same relation, or an expression.
                            let bare = |x: &Expr| matches!(strip(x), Expr::Col(..));
                            match (self.var(l), self.var(r)) {
                                (Some(a), Some(_)) if !self.same_rel => 1.0 / a.ndistinct(self.cat).0.max(1.0),
                                // (eqjoinsel_inner against another relation's value without
                                // statistics, a PlaceHolderVar: its distinct count the
                                // default, DEFAULT_NUM_DISTINCT.)
                                (Some(a), None) | (None, Some(a))
                                    if !self.same_rel && bare(l) && bare(r) =>
                                {
                                    let nf = nullfrac_of(a.stats(self.cat));
                                    (1.0 - nf) / a.ndistinct(self.cat).0.max(200.0)
                                }
                                _ => DEFAULT_EQ_SEL,
                            }
                        }
                        "<>" => 1.0 - DEFAULT_EQ_SEL,
                        // patternsel over an expression without statistics: a pattern
                        // without a fixed prefix by its heuristic selectivity.
                        "~~" | "~~*" | "~" | "~*" | "!~~" | "!~~*" | "!~" | "!~*"
                            if !strip(l).columns().is_empty()
                                && matches!(l.ty(), DataType::Text | DataType::Varchar(_) | DataType::Name | DataType::Bpchar(_))
                                && let Some(Some(Value::Text(t))) = self.constant(r) =>
                        {
                            let negate = op.starts_with('!');
                            let ptype = match op.trim_start_matches('!') {
                                "~~" => Ptype::Like,
                                "~~*" => Ptype::LikeIc,
                                "~" => Ptype::Regex,
                                _ => Ptype::RegexIc,
                            };
                            let (status, _, rest) = pattern_prefix(t.as_ref(), ptype);
                            let sel = if status == PrefixStatus::None {
                                rest.clamp(0.0001, 0.9999)
                            } else {
                                DEFAULT_MATCH_SEL
                            };
                            if negate { 1.0 - sel } else { sel }
                        }
                        "~~" | "~~*" | "~" | "~*" | "^@" => DEFAULT_MATCH_SEL,
                        "!~~" | "!~~*" | "!~" | "!~*" => 1.0 - DEFAULT_MATCH_SEL,
                        o if ineq(o).is_some() => DEFAULT_INEQ_SEL,
                        _ => 0.5,
                    };
                }
            },
        };
        match op {
            "=" => self.eq_const(&var, c.as_ref()),
            "<>" => {
                let nf = var.stats(self.cat).map_or(0.0, |s| s.nullfrac as f64);
                if matches!(c, Some(Value::Null)) {
                    return 0.0;
                }
                (1.0 - self.eq_const(&var, c.as_ref()) - nf).clamp(0.0, 1.0)
            }
            "~~" | "~~*" | "~" | "~*" | "!~~" | "!~~*" | "!~" | "!~*" | "^@" => {
                let negate = op.starts_with('!');
                let ptype = match op.trim_start_matches('!') {
                    "~~" => Ptype::Like,
                    "~~*" => Ptype::LikeIc,
                    "~" => Ptype::Regex,
                    "^@" => Ptype::Prefix,
                    _ => Ptype::RegexIc,
                };
                match (varonleft, &c) {
                    (true, Some(v)) => self.patternsel(&var, v, ptype, negate),
                    _ if negate => 1.0 - DEFAULT_MATCH_SEL,
                    _ => DEFAULT_MATCH_SEL,
                }
            }
            o => match ineq(o) {
                Some((gt, eq)) => self.scalar_ineq(&var, c.as_ref(), gt, eq, !pattern_cmp(o)),
                None => 0.5,
            },
        }
    }

    /// var_eq_const under a nondeterministic collation: the first most common value equal
    /// to the constant under it gives the frequency.
    fn eq_const_coll(&self, v: &VarRef, c: &Value, coll: &crate::types::collation::Collation) -> f64 {
        if c.is_null() {
            return 0.0;
        }
        let Some(s) = v.stats(self.cat) else {
            return self.eq_const(v, Some(c));
        };
        let nullfrac = s.nullfrac as f64;
        if let Some((vals, nums)) = slot(s, 1, self.fmt) {
            if let Some(i) = vals
                .iter()
                .position(|x| crate::types::collation::cmp_values(coll, x, c) == Ordering::Equal)
            {
                return nums.get(i).copied().unwrap_or(0.0);
            }
            let sumcommon: f64 = nums.iter().sum();
            let mut sel = (1.0 - sumcommon - nullfrac).clamp(0.0, 1.0);
            let other = v.ndistinct(self.cat).0 - nums.len() as f64;
            if other > 1.0 {
                sel /= other;
            }
            if let Some(last) = nums.last()
                && sel > *last
            {
                sel = *last;
            }
            return sel.clamp(0.0, 1.0);
        }
        self.eq_const(v, Some(c))
    }

    /// var_eq_const / var_eq_non_const.
    fn eq_const(&self, v: &VarRef, c: Option<&Value>) -> f64 {
        if matches!(c, Some(Value::Null)) {
            return 0.0;
        }
        if v.unique(self.cat) && v.tuples >= 1.0 {
            return 1.0 / v.tuples;
        }
        let Some(s) = v.stats(self.cat) else {
            return 1.0 / v.ndistinct(self.cat).0;
        };
        let nullfrac = s.nullfrac as f64;
        let Some(c) = c else {
            let (nd, _) = v.ndistinct(self.cat);
            let mut sel = (1.0 - nullfrac) / nd;
            // (How often the most common value occurs, not which it is: var_eq_non_const asks nobody.)
            if let Some(first) = s.slots.iter().find(|x| x.kind == 1).and_then(|x| x.numbers.as_ref()?.first())
                && sel > *first as f64
            {
                sel = *first as f64;
            }
            return sel.clamp(0.0, 1.0);
        };
        let _hidden = compared(v);
        if VALUES_HIDDEN.get() {
            return 1.0 / v.ndistinct(self.cat).0;
        }
        let mcv = slot(s, 1, self.fmt);
        if let Some((vals, nums)) = &mcv {
            if let Some(i) = vals
                .iter()
                .position(|x| cmp_as(x, c, v.ty()) == Ordering::Equal)
            {
                return nums.get(i).copied().unwrap_or(0.0);
            }
            let sumcommon: f64 = nums.iter().sum();
            let mut sel = (1.0 - sumcommon - nullfrac).clamp(0.0, 1.0);
            let other = v.ndistinct(self.cat).0 - nums.len() as f64;
            if other > 1.0 {
                sel /= other;
            }
            if let Some(last) = nums.last()
                && sel > *last
            {
                sel = *last;
            }
            return sel.clamp(0.0, 1.0);
        }
        let sel = (1.0 - nullfrac) / v.ndistinct(self.cat).0;
        sel.clamp(0.0, 1.0)
    }

    /// scalarineqsel.
    pub fn scalar_ineq(
        &self,
        v: &VarRef,
        c: Option<&Value>,
        gt: bool,
        eq: bool,
        hist_ok: bool,
    ) -> f64 {
        let (Some(s), Some(c)) = (v.stats(self.cat), c) else {
            return DEFAULT_INEQ_SEL;
        };
        if c.is_null() {
            return 0.0;
        }
        let _hidden = if hist_ok { compared(v) } else { None };
        let holds = |x: &Value| {
            let o = cmp_as(x, c, v.ty());
            match (gt, eq) {
                (false, false) => o == Ordering::Less,
                (false, true) => o != Ordering::Greater,
                (true, false) => o == Ordering::Greater,
                (true, true) => o != Ordering::Less,
            }
        };
        let (mut mcv_sel, mut sumcommon) = (0.0, 0.0);
        if let Some(vals) = slot_vals(s, 1, self.fmt) {
            let nums = s.slots.iter().find(|x| x.kind == 1).and_then(|x| x.numbers.as_deref()).unwrap_or(&[]);
            for (x, n) in vals.iter().zip(nums) {
                let n = *n as f64;
                if holds(x) {
                    mcv_sel += n;
                }
                sumcommon += n;
            }
        }
        // (A histogram sorted under another collation than the operator's isn't in its
        // order: ineq_histogram_selectivity's stacoll check.)
        let order = |c: Option<std::sync::Arc<crate::types::collation::Collation>>| {
            c.filter(|c| !c.bytewise() || !c.deterministic).map(|c| c.oid)
        };
        let stacoll = s.slots.iter().find(|x| x.kind == 2).map_or(0, |x| x.coll);
        let hist_ok = hist_ok
            && (stacoll == 0 || v.ty().own_order()
                || OP_COLL.with(|c| c.borrow().clone()).is_none_or(|op| {
                    order(crate::types::collation::by_oid(self.cat, stacoll)) == order(op)
                }));
        let hist = if hist_ok {
            self.hist_ineq(v, s, c, gt, eq)
        } else {
            // A histogram not sorted the operator's way: count the entries it accepts.
            match slot(s, 2, self.fmt) {
                Some((vals, _)) if vals.len() > 1 => {
                    let n = vals.len() as f64;
                    let hits = vals.iter().filter(|x| holds(x)).count() as f64;
                    let cutoff = 0.01 / (n - 1.0);
                    (hits / n).clamp(cutoff, 1.0 - cutoff)
                }
                _ => -1.0,
            }
        };
        let mut sel = 1.0 - s.nullfrac as f64 - sumcommon;
        sel *= if hist >= 0.0 { hist } else { 0.5 };
        sel += mcv_sel;
        sel.clamp(0.0, 1.0)
    }

    /// ineq_histogram_selectivity (-1: no histogram).
    fn hist_ineq(&self, v: &VarRef, s: &ColStats, c: &Value, gt: bool, eq: bool) -> f64 {
        let Some((vals, _)) = slot(s, 2, self.fmt) else {
            return -1.0;
        };
        let n = vals.len();
        if n < 2 {
            return -1.0;
        }
        let mut ends = [None, None];
        fn at<'a>(vals: &'a [Value], ends: &'a [Option<Value>; 2], i: usize) -> &'a Value {
            if i == 0 {
                ends[0].as_ref().unwrap_or(&vals[i])
            } else if i == vals.len() - 1 {
                ends[1].as_ref().unwrap_or(&vals[i])
            } else {
                &vals[i]
            }
        }
        // The histogram's end values give way to the column's actual ones.
        // (The clause, named for the planner's reads of ends: `endpoint`.)
        let clause = std::cell::OnceCell::new();
        let end = |min: bool| self.endpoint.and_then(|f| f(v, min, clause.get_or_init(|| format!("{c:?} {gt} {eq}"))));
        let mut have_end = false;
        if n == 2
            && let (Some(a), Some(b)) = (end(true), end(false))
        {
            ends = [Some(a), Some(b)];
            have_end = true;
        }
        let lt = |x: &Value| {
            let o = cmp_as(x, c, v.ty());
            let r = if gt {
                // the operator `x > c` (or >=)
                if eq { o != Ordering::Less } else { o == Ordering::Greater }
            } else if eq {
                o != Ordering::Greater
            } else {
                o == Ordering::Less
            };
            if gt { !r } else { r }
        };
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let probe = (lo + hi) / 2;
            if probe == 0 && n > 2 {
                have_end = false;
                if let Some(a) = end(true) {
                    ends[0] = Some(a);
                    have_end = true;
                }
            } else if probe == n - 1 && n > 2 {
                have_end = false;
                if let Some(b) = end(false) {
                    ends[1] = Some(b);
                    have_end = true;
                }
            }
            if lt(at(&vals, &ends, probe)) {
                lo = probe + 1;
            } else {
                hi = probe;
            }
        }
        let histfrac = if lo == 0 {
            0.0
        } else if lo >= n {
            1.0
        } else {
            let i = lo;
            let mut eq_sel = 0.0;
            if i == 1 || gt == eq {
                let mut other = v.ndistinct(self.cat).0;
                if let Some((_, nums)) = slot(s, 1, self.fmt) {
                    other -= nums.len() as f64;
                }
                if other > 1.0 {
                    eq_sel = 1.0 / other;
                }
            }
            let binfrac = match scalars(c, at(&vals, &ends, i - 1), at(&vals, &ends, i), self.fmt) {
                Some((val, low, high)) => {
                    if high <= low {
                        0.5
                    } else if val <= low {
                        0.0
                    } else if val >= high {
                        1.0
                    } else {
                        let b = (val - low) / (high - low);
                        if b.is_nan() || !(0.0..=1.0).contains(&b) { 0.5 } else { b }
                    }
                }
                None => 0.5,
            };
            let mut h = ((i - 1) as f64 + binfrac) / (n - 1) as f64;
            if i == 1 {
                h += eq_sel * (1.0 - binfrac);
            }
            if gt == eq {
                h -= eq_sel;
            }
            h
        };
        let mut sel = if gt { 1.0 - histfrac } else { histfrac };
        // Unbelievably small or large: clamped, unless the ends are the actual ones.
        if have_end {
            sel = sel.clamp(0.0, 1.0);
        } else {
            let cutoff = 0.01 / (n - 1) as f64;
            if sel < cutoff {
                sel = cutoff;
            } else if sel > 1.0 - cutoff {
                sel = 1.0 - cutoff;
            }
        }
        sel
    }
}

impl Est<'_> {
    /// get_variable_range: a column's minimum and maximum from its statistics, the
    /// histogram's ends and the most common values. (Never the actual ones through an index:
    /// PostgreSQL leaves that out of mergejoinscansel, `#ifdef NOT_USED`, for planning speed.)
    pub fn var_range(&self, v: &VarRef) -> Option<(Value, Value)> {
        let s = v.stats(self.cat)?;
        let mut range: Option<(Value, Value)> = None;
        if let Some(vals) = slot_vals(s, 2, self.fmt)
            && let (Some(a), Some(b)) = (vals.first(), vals.last())
        {
            range = Some((a.clone(), b.clone()));
        }
        if let Some(vals) = slot_vals(s, 1, self.fmt) {
            // (The least and the greatest by reference: two values copied, not the list.)
            let ty = v.ty();
            let mut ends: Option<(&Value, &Value)> = range.as_ref().map(|(lo, hi)| (lo, hi));
            for x in vals.iter() {
                if x.is_null() {
                    continue;
                }
                ends = Some(match ends {
                    None => (x, x),
                    Some((lo, hi)) => (
                        if cmp_as(x, lo, ty).is_lt() { x } else { lo },
                        if cmp_as(x, hi, ty).is_gt() { x } else { hi },
                    ),
                });
            }
            return ends.map(|(lo, hi)| (lo.clone(), hi.clone()));
        }
        range
    }
}

/// A pattern-match operator's kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ptype {
    Like,
    LikeIc,
    Regex,
    RegexIc,
    /// `^@` (starts_with): prefixsel.
    Prefix,
}

/// What a pattern says about the start of the strings it matches.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrefixStatus {
    None,
    Partial,
    Exact,
}

const FIXED_CHAR_SEL: f64 = 0.20;
const CHAR_RANGE_SEL: f64 = 0.25;
const ANY_CHAR_SEL: f64 = 0.9;
const FULL_WILDCARD_SEL: f64 = 5.0;
const PARTIAL_WILDCARD_SEL: f64 = 2.0;

/// like_selectivity.
fn like_selectivity(patt: &[u8]) -> f64 {
    let mut sel = 1.0;
    let mut pos = 0;
    while pos < patt.len() && (patt[pos] == b'%' || patt[pos] == b'_') {
        pos += 1;
    }
    while pos < patt.len() {
        match patt[pos] {
            b'%' => sel *= FULL_WILDCARD_SEL,
            b'_' => sel *= ANY_CHAR_SEL,
            b'\\' => {
                pos += 1;
                if pos >= patt.len() {
                    break;
                }
                sel *= FIXED_CHAR_SEL;
            }
            _ => sel *= FIXED_CHAR_SEL,
        }
        pos += 1;
    }
    sel.min(1.0)
}

/// regex_selectivity_sub.
fn regex_selectivity_sub(patt: &[u8]) -> f64 {
    let mut sel = 1.0;
    let mut depth = 0;
    let mut paren_pos = 0;
    let mut pos = 0;
    while pos < patt.len() {
        let ch = patt[pos];
        if ch == b'(' {
            if depth == 0 {
                paren_pos = pos;
            }
            depth += 1;
        } else if ch == b')' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                sel *= regex_selectivity_sub(&patt[paren_pos + 1..pos]);
            }
        } else if ch == b'|' && depth == 0 {
            sel += regex_selectivity_sub(&patt[pos + 1..]);
            break;
        } else if ch == b'[' {
            let mut neg = false;
            pos += 1;
            if patt.get(pos) == Some(&b'^') {
                neg = true;
                pos += 1;
            }
            if patt.get(pos) == Some(&b']') {
                pos += 1;
            }
            while pos < patt.len() && patt[pos] != b']' {
                pos += 1;
            }
            if depth == 0 {
                sel *= if neg { 1.0 - CHAR_RANGE_SEL } else { CHAR_RANGE_SEL };
            }
        } else if ch == b'.' {
            if depth == 0 {
                sel *= ANY_CHAR_SEL;
            }
        } else if matches!(ch, b'*' | b'?' | b'+') {
            if depth == 0 {
                sel *= PARTIAL_WILDCARD_SEL;
            }
        } else if ch == b'{' {
            while pos < patt.len() && patt[pos] != b'}' {
                pos += 1;
            }
            if depth == 0 {
                sel *= PARTIAL_WILDCARD_SEL;
            }
        } else if ch == b'\\' {
            pos += 1;
            if pos >= patt.len() {
                break;
            }
            if depth == 0 {
                sel *= FIXED_CHAR_SEL;
            }
        } else if depth == 0 {
            sel *= FIXED_CHAR_SEL;
        }
        pos += 1;
    }
    sel.min(1.0)
}

/// regex_selectivity.
fn regex_selectivity(patt: &[u8], fixed_prefix_len: usize) -> f64 {
    let n = patt.len();
    let mut sel = if n > 0 && patt[n - 1] == b'$' && (n == 1 || patt[n - 2] != b'\\') {
        regex_selectivity_sub(&patt[..n - 1])
    } else {
        regex_selectivity_sub(patt) * FULL_WILDCARD_SEL
    };
    if fixed_prefix_len > 0 {
        let p = FIXED_CHAR_SEL.powi(fixed_prefix_len as i32);
        if p > 0.0 {
            sel /= p;
        }
    }
    sel.clamp(0.0, 1.0)
}

/// pattern_fixed_prefix: (status, prefix, the rest's selectivity).
pub fn pattern_prefix(patt: &str, ptype: Ptype) -> (PrefixStatus, String, f64) {
    match ptype {
        // (pattern_fixed_prefix's Pattern_Type_Prefix: the pattern is the prefix.)
        Ptype::Prefix => (PrefixStatus::Partial, patt.to_string(), 1.0),
        Ptype::Like | Ptype::LikeIc => {
            let ci = ptype == Ptype::LikeIc;
            let b = patt.as_bytes();
            let mut out: Vec<u8> = Vec::new();
            let mut pos = 0;
            while pos < b.len() {
                if b[pos] == b'%' || b[pos] == b'_' {
                    break;
                }
                if b[pos] == b'\\' {
                    pos += 1;
                    if pos >= b.len() {
                        break;
                    }
                }
                // (A letter varies in case: it is sort of a wildcard.)
                if ci && b[pos].is_ascii_alphabetic() {
                    break;
                }
                // Non-ASCII may vary too (the multibyte case of pattern_char_isalpha).
                if ci && b[pos] >= 0x80 {
                    break;
                }
                out.push(b[pos]);
                pos += 1;
            }
            let rest = like_selectivity(&b[pos.min(b.len())..]);
            let prefix = String::from_utf8_lossy(&out).into_owned();
            let status = if pos >= b.len() {
                PrefixStatus::Exact
            } else if !out.is_empty() {
                PrefixStatus::Partial
            } else {
                PrefixStatus::None
            };
            (status, prefix, rest)
        }
        Ptype::Regex | Ptype::RegexIc => {
            use crate::types::regex as rx;
            let ci = ptype == Ptype::RegexIc;
            let mut cflags = rx::REG_ADVANCED | rx::REG_NOSUB;
            if ci {
                cflags |= rx::REG_ICASE;
            }
            let found = rx::compile(patt, cflags, rx::default_strategy())
                .map(|re| re.fixed_prefix())
                .unwrap_or(rx::Prefix::None);
            let text = |cs: &[u32]| cs.iter().filter_map(|c| char::from_u32(*c)).collect::<String>();
            match found {
                rx::Prefix::None => (
                    PrefixStatus::None,
                    String::new(),
                    regex_selectivity(patt.as_bytes(), 0),
                ),
                rx::Prefix::Exact(cs) => (PrefixStatus::Exact, text(&cs), 1.0),
                rx::Prefix::Prefix(cs) => {
                    let p = text(&cs);
                    let rest = regex_selectivity(patt.as_bytes(), p.len());
                    (PrefixStatus::Partial, p, rest)
                }
            }
        }
    }
}

/// make_greater_string (C collation, UTF-8): the smallest-ish string greater than every
/// string starting with `s`.
pub fn greater_string(s: &str) -> Option<String> {
    let mut chars: Vec<char> = s.chars().collect();
    while let Some(last) = chars.pop() {
        let mut c = last as u32;
        loop {
            // pg_utf8_increment: the next code point of the same encoded length.
            let len = last.len_utf8();
            c += 1;
            let Some(n) = char::from_u32(c) else {
                if c > 0x10FFFF {
                    break;
                }
                continue;
            };
            if n.len_utf8() != len || (len == 1 && c >= 0x80) {
                break;
            }
            let mut out: String = chars.iter().collect();
            out.push(n);
            if out.as_str() > s {
                return Some(out);
            }
        }
    }
    None
}

impl Est<'_> {
    /// patternsel_common: LIKE / ILIKE / regular expression match selectivity.
    pub fn patternsel(&self, v: &VarRef, patt: &Value, ptype: Ptype, negate: bool) -> f64 {
        let result = if negate {
            1.0 - DEFAULT_MATCH_SEL
        } else {
            DEFAULT_MATCH_SEL
        };
        let p = match patt {
            Value::Null => return 0.0,
            Value::Text(t) => t.to_string(),
            v => match v.as_str() {
                Some(t) => t.to_string(),
                None => return result,
            },
        };
        if !matches!(
            v.ty(),
            DataType::Text | DataType::Varchar(_) | DataType::Name | DataType::Bpchar(_)
        ) {
            return result;
        }
        let s = v.stats(self.cat);
        let nullfrac = s.map_or(0.0, |s| s.nullfrac as f64);
        let (status, prefix, rest) = pattern_prefix(&p, ptype);
        let matches = |x: &Value| -> bool {
            let Some(t) = x.as_str() else {
                return false;
            };
            match ptype {
                Ptype::Like | Ptype::LikeIc => {
                    crate::sql::func::string::like_match(t, &p, Some('\\'), ptype == Ptype::LikeIc)
                        .unwrap_or(false)
                }
                Ptype::Prefix => t.starts_with(p.as_str()),
                Ptype::Regex | Ptype::RegexIc => {
                    use crate::types::regex as rx;
                    let mut cflags = rx::REG_ADVANCED;
                    if ptype == Ptype::RegexIc {
                        cflags |= rx::REG_ICASE;
                    }
                    rx::compile_and_match(&p, t, cflags, rx::default_strategy()).unwrap_or(false)
                }
            }
        };
        let mut result = if status == PrefixStatus::Exact {
            // (By the text's equality.)
            let _seen = crate::scoped::set(&VALUES_HIDDEN, false, "costs::VALUES_HIDDEN");
            self.eq_const(v, Some(&Value::Text(prefix.as_str().into())))
        } else {
            // histogram_selectivity (at least 10 entries, the first and last skipped).
            let (mut selec, hist_size) = match s.and_then(|s| slot(s, 2, self.fmt)) {
                Some((vals, _)) => {
                    let n = vals.len();
                    if n >= 10 {
                        let hits = vals[1..n - 1].iter().filter(|x| matches(x)).count();
                        (hits as f64 / (n - 2) as f64, n)
                    } else {
                        (-1.0, n)
                    }
                }
                None => (-1.0, 0),
            };
            if hist_size < 100 {
                let prefixsel = if status == PrefixStatus::Partial {
                    self.prefix_selectivity(v, &prefix)
                } else {
                    1.0
                };
                let heursel = prefixsel * rest;
                if selec < 0.0 {
                    selec = heursel;
                } else {
                    let w = hist_size as f64 / 100.0;
                    selec = selec.pg_mul_add(w, heursel * (1.0 - w));
                }
            }
            selec = selec.clamp(0.0001, 0.9999);
            let (mut mcv, mut sumcommon) = (0.0, 0.0);
            if let Some((vals, nums)) = s.and_then(|s| slot(s, 1, self.fmt)) {
                for (x, f) in vals.iter().zip(&nums) {
                    if matches(x) {
                        mcv += f;
                    }
                    sumcommon += f;
                }
            }
            selec.pg_mul_add(1.0 - nullfrac - sumcommon, mcv)
        };
        if negate {
            result = 1.0 - result - nullfrac;
        }
        result.clamp(0.0, 1.0)
    }

    /// prefix_selectivity: `x >= prefix AND x < greater(prefix)` over the histogram, at
    /// least `x = prefix`.
    fn prefix_selectivity(&self, v: &VarRef, prefix: &str) -> f64 {
        let Some(s) = v.stats(self.cat) else {
            return DEFAULT_MATCH_SEL;
        };
        // (By the text's comparisons, leakproof ones.)
        let _seen = crate::scoped::set(&VALUES_HIDDEN, false, "costs::VALUES_HIDDEN");
        let pv = Value::Text(prefix.into());
        let mut sel = self.hist_ineq(v, s, &pv, true, true);
        if sel < 0.0 {
            return DEFAULT_MATCH_SEL;
        }
        if let Some(g) = greater_string(prefix) {
            let top = self.hist_ineq(v, s, &Value::Text(g.as_str().into()), false, false);
            sel = top + sel - 1.0;
        }
        let eq = self.eq_const(v, Some(&pv));
        sel.max(eq)
    }
}

/// convert_to_scalar: a value and a histogram bin's bounds on one numeric scale.
fn scalars(v: &Value, lo: &Value, hi: &Value, fmt: &FormatCtx) -> Option<(f64, f64, f64)> {
    let num = |x: &Value| -> Option<f64> {
        Some(match x {
            Value::Int2(i) => *i as f64,
            Value::Int4(i) => *i as f64,
            Value::Int8(i) => *i as f64,
            Value::Float4(f) => *f as f64,
            Value::Float8(f) => *f,
            Value::Bool(b) => *b as u8 as f64,
            Value::Numeric(_) => crate::types::text::format_value(x, &DataType::NUMERIC, fmt)
                .parse()
                .ok()?,
            Value::Oid(o) => *o as f64,
            // (convert_timevalue_to_scalar: a date as its midnight's timestamp, so a date
            // column's histogram and a timestamp constant share one scale; an infinite date
            // at the end of the doubles, date2timestamp_no_overflow.)
            Value::Date(i32::MIN) => -f64::MAX,
            Value::Date(i32::MAX) => f64::MAX,
            Value::Date(d) => *d as f64 * USECS_PER_DAY as f64,
            Value::Timestamp(t) | Value::Timestamptz(t) | Value::Time(t) => *t as f64,
            Value::Timetz(t, zone) => *t as f64 + *zone as f64 * 1_000_000.0,
            // (A month as 365.25 / 12 days; an infinite interval's fields at their ends put it
            // past every finite one.)
            Value::Interval(iv) => {
                iv.micros as f64
                    + iv.days as f64 * USECS_PER_DAY as f64
                    + iv.months as f64 * (365.25 / 12.0 * USECS_PER_DAY as f64)
            }
            _ => return None,
        })
    };
    if let (Some(a), Some(b), Some(c)) = (num(v), num(lo), num(hi)) {
        return Some((a, b, c));
    }
    let (Value::Text(a), Value::Text(b), Value::Text(c)) = (v, lo, hi) else {
        return None;
    };
    // (convert_string_datum: under a collation other than C, the strings' strxfrm, ICU's
    // sort keys without their terminating NUL.)
    let coll = OP_COLL.with(|c| c.borrow().clone()).flatten().filter(|c| !c.collate_is_c && !c.bytewise());
    // (convert_to_scalar knows no enums.)
    if coll.as_ref().is_some_and(|c| c.labels.is_some()) {
        return None;
    }
    if let Some(coll) = coll {
        let x = |s: &str| {
            let mut k = coll.sort_key(s);
            if k.last() == Some(&0) {
                k.pop();
            }
            k
        };
        return Some(strings(&x(a), &x(b), &x(c)));
    }
    Some(strings(a.as_bytes(), b.as_bytes(), c.as_bytes()))
}

/// convert_string_to_scalar (C collation).
fn strings(value: &[u8], lo: &[u8], hi: &[u8]) -> (f64, f64, f64) {
    let (mut rlo, mut rhi) = (hi.first().copied().unwrap_or(0), hi.first().copied().unwrap_or(0));
    for &c in lo.iter().chain(hi) {
        rlo = rlo.min(c);
        rhi = rhi.max(c);
    }
    if rlo <= b'Z' && rhi >= b'A' {
        rlo = rlo.min(b'A');
        rhi = rhi.max(b'Z');
    }
    if rlo <= b'z' && rhi >= b'a' {
        rlo = rlo.min(b'a');
        rhi = rhi.max(b'z');
    }
    if rlo <= b'9' && rhi >= b'0' {
        rlo = rlo.min(b'0');
        rhi = rhi.max(b'9');
    }
    if (rhi as i32) - (rlo as i32) < 9 {
        rlo = b' ';
        rhi = 127;
    }
    let mut k = 0;
    while k < lo.len() && k < hi.len() && k < value.len() && lo[k] == hi[k] && lo[k] == value[k] {
        k += 1;
    }
    let one = |s: &[u8]| {
        let s = &s[k.min(s.len())..];
        let base = (rhi as f64) - (rlo as f64) + 1.0;
        let (mut num, mut denom) = (0.0, base);
        for &ch in s.iter().take(12) {
            let ch = if ch < rlo {
                rlo as f64 - 1.0
            } else if ch > rhi {
                rhi as f64 + 1.0
            } else {
                ch as f64
            };
            num += (ch - rlo as f64) / denom;
            denom *= base;
        }
        num
    };
    (one(value), one(lo), one(hi))
}

/// `ROW(...)::composite`: the parser gives the row constructor the named type and converts
/// each field to its column's (coerce_record_to_complex; the binder's field casts are in the
/// constructor's items, costed where they are): no cast of the row itself runs.
fn row_cast(x: &Expr, from: &DataType, to: &DataType) -> bool {
    matches!((x, from, to), (Expr::Row(..), DataType::Row(_), DataType::Row(_)))
}

/// The operators and functions an expression runs per evaluation (cost_qual_eval: each is
/// cpu_operator_cost times its procost, 1 for built-ins).
pub fn ops(e: &Expr) -> usize {
    let mut n = 0;
    e.walk(&mut |x| match x {
        Expr::Call(..) => n += 1,
        Expr::Cast(x, from, to, _) if row_cast(x, from, to) => {}
        Expr::Cast(_, from, to, _) => n += !relabels(from, to) as usize + length_coercion(from, to) as usize,
        Expr::InList(_, list, _) => n += list.len(),
        _ => {}
    });
    n
}

/// convert_saop_to_hashed_saop: `x = ANY (array)` (or `x <> ALL`, its negator hashing)
/// over a constant array of at least 9 elements, whose `=` hashes the left operand's type
/// as it does the elements': the array's length, the executor's hash table built once.
pub fn hashed_saop(left: &Expr, right: &Expr, op: &crate::sql::func::FuncDef, all: bool) -> Option<usize> {
    const MIN_ARRAY_SIZE_FOR_HASHED_SAOP: usize = 9;
    let n = match strip(right) {
        Expr::Const(Value::Array(a), _) => a.items.len(),
        Expr::Array(items, _) if items.iter().all(|x| matches!(x, Expr::Const(..))) => items.len(),
        _ => return None,
    };
    let elem = right.ty().elem().cloned()?;
    let hashes = if all { op.name == "<>" } else { op.name == "=" };
    (hashes
        && n >= MIN_ARRAY_SIZE_FOR_HASHED_SAOP
        && left.ty().without_typmod() == elem.without_typmod()
        && crate::catalog::userobj::type_hashable(&elem, &|_| false))
    .then_some(n)
}

/// cost_qual_eval's startup of an expression: building the hash tables of its hashed
/// `= ANY (array)`s, a hash function call per element.
pub fn qual_startup(e: &Expr) -> f64 {
    let mut n = 0.0;
    e.walk(&mut |x| {
        if let Expr::ArrayOp { left, right, op, all } = x
            && let Some(len) = hashed_saop(left, right, op, *all)
        {
            n += len as f64;
        }
    });
    n * CPU_OPERATOR_COST
}

/// cost_qual_eval's operator count with `x op ANY (array)` charged for half the array (a
/// hashed one: a hash and a comparison).
pub fn qual_cost(e: &Expr) -> f64 {
    let mut n = 0.0;
    e.walk(&mut |x| match x {
        // (anytextcat / textanycat are SQL functions the planner inlines, `$1::text || $2`:
        // textcat, and the other side's cast to text unless a constant folds it.)
        Expr::Call(d, args, _) if d.name == "||" && d.args.iter().any(|t| matches!(t, DataType::AnyNonArray)) => {
            n += 1.0;
            for a in args {
                let from = a.ty();
                if from == DataType::Text || matches!(a, Expr::Const(..)) {
                    continue;
                }
                if io_cast(&from, &DataType::Text) {
                    n += 2.0;
                } else if !binary_coercible(&from, &DataType::Text) {
                    n += 1.0;
                }
            }
        }
        // (IS JSON is a JsonIsPredicate, which cost_qual_eval charges nothing of its own.)
        Expr::Call(d, ..) if d.oid == 0 && d.name == "IS JSON" => {}
        // (Its function's procost: 10 or 100 for some built-ins, the text search, XML and
        // privilege functions.)
        Expr::Call(d, ..) => n += builtin_proc(d.oid).map_or(1.0, |(_, _, cost)| cost),
        // (GREATEST / LEAST: a MinMaxExpr, cost_qual_eval_walker's one operator.)
        Expr::MinMax(..) => n += 1.0,
        // (NULLIF and IS DISTINCT FROM: a NullIfExpr / DistinctExpr, their `=`'s function
        // as an OpExpr's.)
        // (Against a NULL constant, IS DISTINCT FROM is a NullTest: free.)
        Expr::IsDistinct(_, b, ..) if matches!(**b, Expr::Const(Value::Null, _)) => {}
        Expr::NullIf(..) | Expr::IsDistinct(..) => n += 1.0,
        // (A row comparison checks every pair, once: its `=`s aren't calls of their own.)
        Expr::RowCompare(rc) => n -= rc.eqs.len() as f64,
        // A user-defined function called (not inlined): its procost.
        Expr::Subquery(s) if s.call.as_ref().is_some_and(|c| !c.inline) => {
            n += s.call.as_ref().map_or(0.0, |c| c.cost)
        }
        Expr::Cast(x, from, to, _) if row_cast(x, from, to) => {}
        // An I/O conversion (no pg_cast function) runs an output and an input function.
        Expr::Cast(_, from, to, _) if io_cast(from, to) => n += 2.0 + length_coercion(from, to) as u8 as f64,
        Expr::Cast(_, from, to, _) if !binary_coercible(from, to) => {
            n += !relabels(from, to) as u8 as f64 + length_coercion(from, to) as u8 as f64
        }
        // (A ScalarArrayOpExpr over an ArrayExpr of the values: half its operator a value,
        // cost_qual_eval_walker's estimate_array_length * 0.5; one value alone is the operator.)
        Expr::InList(_, list, _) => n += (list.len() as f64 * 0.5).max(1.0),
        // (A domain with constraints checked: cost_qual_eval_walker's one operator. One
        // without any is a RelabelType after eval_const_expressions.)
        Expr::CoerceToDomain(_, d)
            if d.tag || d.array || d.not_null || !d.checks.is_empty() || d.base.is_some() =>
        {
            n += 1.0
        }
        Expr::ArrayOp { left, right, op, all } if hashed_saop(left, right, op, *all).is_some() => n += 2.0,
        Expr::ArrayOp { right, .. } => {
            let len = match strip(right) {
                Expr::Array(items, _) => items.len(),
                Expr::Const(Value::Array(a), _) => a.items.len(),
                _ => 10,
            };
            n += len as f64 * 0.5;
        }
        _ => {}
    });
    n * CPU_OPERATOR_COST
}

/// tsquery_opr_selec: a tsquery's selectivity from its lexemes' frequencies among the most
/// common lexemes (sorted by length, then bytes), item `i` on (polish notation).
fn ts_opr_selec(items: &[crate::types::tsearch::QueryItem], i: usize, lookup: Option<&[(&str, f64)]>, minfreq: f64) -> f64 {
    use crate::types::tsearch::{OP_AND, OP_NOT, OP_OR, OP_PHRASE, QueryItem};
    const DEFAULT_TS_MATCH_SEL: f64 = 0.005;
    let sel = match items.get(i) {
        Some(QueryItem::Val(op)) if op.prefix => {
            let Some(lk) = lookup.filter(|l| l.len() >= 100) else {
                return DEFAULT_TS_MATCH_SEL * 4.0;
            };
            let (mut matched, mut all, mut n) = (0.0f64, 0.0f64, 0usize);
            for (w, f) in lk {
                if w.len() >= op.word.len() && w.as_bytes()[..op.word.len()] == *op.word.as_bytes() {
                    matched += f - matched * f;
                    n += 1;
                }
                all += f - all * f;
            }
            let (matched, all) = (matched.clamp(0.0, 1.0), all.clamp(0.0, 1.0));
            let s = matched + (1.0 - all) * (n as f64 / lk.len() as f64);
            s.max(DEFAULT_TS_MATCH_SEL.min(minfreq / 2.0))
        }
        Some(QueryItem::Val(op)) => {
            let Some(lk) = lookup else {
                return DEFAULT_TS_MATCH_SEL;
            };
            let key = op.word.as_bytes();
            match lk.binary_search_by(|(w, _)| w.len().cmp(&key.len()).then_with(|| w.as_bytes().cmp(key))) {
                Ok(j) => lk[j].1,
                Err(_) => DEFAULT_TS_MATCH_SEL.min(minfreq / 2.0),
            }
        }
        Some(QueryItem::Opr { oper, left, .. }) => {
            let s1 = ts_opr_selec(items, i + 1, lookup, minfreq);
            match *oper {
                OP_NOT => 1.0 - s1,
                OP_AND | OP_PHRASE => s1 * ts_opr_selec(items, i + *left as usize, lookup, minfreq),
                OP_OR => {
                    let s2 = ts_opr_selec(items, i + *left as usize, lookup, minfreq);
                    s1 + s2 - s1 * s2
                }
                _ => 0.0,
            }
        }
        _ => 0.0,
    };
    sel.clamp(0.0, 1.0)
}

/// eqjoinsel without MCV matching: (1 - nullfrac) products over the larger ndistinct.
/// A side's column may instead come with a known distinct count (a VALUES list's).
pub fn eq_join_sel(
    cat: &Catalog,
    a: (Option<&VarRef>, Option<f64>),
    b: (Option<&VarRef>, Option<f64>),
) -> f64 {
    let nd = |(v, known): (Option<&VarRef>, Option<f64>)| match v {
        Some(v) => {
            let nf = v.stats(cat).map_or(0.0, |s| s.nullfrac as f64);
            (v.ndistinct(cat).0, nf)
        }
        None => (known.unwrap_or(DEFAULT_NUM_DISTINCT), 0.0),
    };
    let (nd1, nf1) = nd(a);
    let (nd2, nf2) = nd(b);
    let mut sel = (1.0 - nf1) * (1.0 - nf2);
    sel /= nd1.max(nd2);
    sel.clamp(0.0, 1.0)
}

/// cost_sort: (startup, total) over an input (total cost, rows, width), `limit` bounding
/// the output.
pub fn sort_cost(input_total: f64, rows: f64, width: u32, limit: Option<f64>) -> (f64, f64) {
    let tuples = rows.max(2.0);
    let comparison = 2.0 * CPU_OPERATOR_COST;
    let input_bytes = relation_byte_size(tuples, width);
    let (output, output_bytes) = match limit {
        Some(l) if l > 0.0 && l < tuples => (l, relation_byte_size(l, width)),
        _ => (tuples, input_bytes),
    };
    let mut startup = input_total;
    let work_mem = work_mem();
    if output_bytes > work_mem {
        let npages = (input_bytes / BLCKSZ).ceil();
        let nruns = input_bytes / work_mem;
        // tuplesort_merge_order: a tape's buffer and its merge buffer each.
        let mergeorder = (work_mem / (2.0 * BLCKSZ + 32.0 * BLCKSZ)).floor().clamp(6.0, 500.0);
        let log_runs = if nruns > mergeorder {
            (nruns.ln() / mergeorder.ln()).ceil()
        } else {
            1.0
        };
        let npageaccesses = 2.0 * npages * log_runs;
        startup += comparison * tuples * tuples.log2();
        startup += npageaccesses * (SEQ_PAGE_COST * 0.75 + 4.0 * 0.25);
    } else if tuples > 2.0 * output || input_bytes > work_mem {
        // A bounded heap sort.
        startup += comparison * tuples * (2.0 * output).log2();
    } else {
        startup += comparison * tuples * tuples.log2();
    }
    (startup, startup + CPU_OPERATOR_COST * tuples)
}

/// relation_byte_size: rows of `width` with their tuple headers.
pub fn relation_byte_size(rows: f64, width: u32) -> f64 {
    let w = (width as usize).div_ceil(8) * 8 + 24;
    rows * w as f64
}

/// cost_material: (startup, total) over an input (startup, total, rows, width).
pub fn material_cost(startup: f64, total: f64, rows: f64, width: u32) -> (f64, f64) {
    let mut run = total - startup + 2.0 * CPU_OPERATOR_COST * rows;
    let bytes = relation_byte_size(rows, width);
    if bytes > work_mem() {
        run += SEQ_PAGE_COST * (bytes / BLCKSZ).ceil();
    }
    (startup, startup + run)
}

/// A built-in function's proretset, prorows and procost, as pg_proc has them (None: not one
/// of PostgreSQL's).
/// A built-in function's procost (1 when it isn't known).
pub fn procost(oid: u32) -> f64 {
    builtin_proc(oid).map_or(1.0, |(_, _, cost)| cost)
}

fn builtin_proc(oid: u32) -> Option<(bool, f64, f64)> {
    static PROCS: std::sync::OnceLock<std::collections::HashMap<u32, (bool, f64, f64)>> = std::sync::OnceLock::new();
    PROCS
        .get_or_init(|| {
            crate::catalog::system::builtin_proc_sigs()
                .iter()
                .map(|s| (s.oid, (s.retset, s.rows as f64, s.cost as f64)))
                .collect()
        })
        .get(&oid)
        .copied()
}

fn builtin_rows(oid: u32) -> Option<(bool, f64)> {
    builtin_proc(oid).map(|(set, rows, _)| (set, rows))
}

/// What calling `def` once costs (its procost: a built-in's as pg_proc has it, else one
/// cpu_operator_cost): a Function Scan's call (cost_functionscan).
pub fn call_cost(def: &crate::sql::func::FuncDef) -> f64 {
    builtin_proc(def.oid).map_or(1.0, |(_, _, cost)| cost) * CPU_OPERATOR_COST
}

/// Whether function `def` returns a set as pg_proc has it (proretset): a built-in returning
/// one composite row (`pg_create_logical_replication_slot`) runs as a set-returning one
/// (`FuncDef::srf`) but is planned as giving one row.
pub fn returns_set(def: &crate::sql::func::FuncDef) -> bool {
    def.srf.is_some() && builtin_rows(def.oid).is_none_or(|(set, _)| set)
}

/// The rows a call of `def` in FROM gives (`function_rows`): a built-in's own estimate where
/// its support function has one, else its prorows; one for a function returning no set.
pub fn call_rows(def: &crate::sql::func::FuncDef, args: &[Expr]) -> f64 {
    if !returns_set(def) {
        return function_rows(def.name, args, false);
    }
    match builtin_rows(def.oid) {
        Some((_, rows)) if rows > 0.0 && !matches!(def.name, "generate_series" | "unnest") => rows,
        _ => function_rows(def.name, args, true),
    }
}

/// The rows a set-returning function in FROM gives: generate_series and unnest over
/// constants say exactly (their support functions), others their prorows.
pub fn function_rows(name: &str, args: &[Expr], srf: bool) -> f64 {
    let c = |e: &Expr| match strip(e) {
        Expr::Const(v, _) => Some(v.clone()),
        _ => None,
    };
    let int = |v: &Value| match v {
        Value::Int2(i) => Some(*i as f64),
        Value::Int4(i) => Some(*i as f64),
        Value::Int8(i) => Some(*i as f64),
        _ => None,
    };
    match name {
        "generate_series" if (2..=3).contains(&args.len()) => {
            let vals: Option<Vec<f64>> = args.iter().map(|a| c(a).as_ref().and_then(int)).collect();
            if let Some(v) = vals {
                let step = v.get(2).copied().unwrap_or(1.0);
                if step != 0.0 {
                    return ((v[1] - v[0]) / step + 1.0).floor().max(0.0);
                }
            }
            // generate_series_numeric_support: finite constants, a non-zero step.
            let num = |v: &Value| match v {
                Value::Numeric(n) => Some(n.to_f64()),
                _ => None,
            };
            let vals: Option<Vec<f64>> = args.iter().map(|a| c(a).as_ref().and_then(num)).collect();
            if let Some(v) = vals {
                let step = v.get(2).copied().unwrap_or(1.0);
                if step != 0.0 && v.iter().all(|x| x.is_finite()) {
                    let res = ((v[1] - v[0]) / step).trunc();
                    return if res < 0.0 { 0.0 } else { res + 1.0 };
                }
            }
            timestamp_series_rows(args).unwrap_or(1000.0)
        }
        // (With a time zone.)
        "generate_series" if args.len() == 4 => timestamp_series_rows(&args[..3]).unwrap_or(1000.0),
        // (array_unnest_support: estimate_array_length, whose default guess is 10.)
        "unnest" if args.len() == 1 => match (c(&args[0]), strip(&args[0])) {
            (Some(Value::Array(a)), _) => a.items.len() as f64,
            (Some(Value::Null), _) => 0.0,
            (_, Expr::Array(items, _)) => items.len() as f64,
            _ => 10.0,
        },
        _ if srf => 1000.0,
        _ => 1.0,
    }
}

/// generate_series_timestamp_support: constant finite bounds and step, the step taken as
/// microseconds (a month as 30 days).
fn timestamp_series_rows(args: &[Expr]) -> Option<f64> {
    let ts = |e: &Expr| match strip(e) {
        Expr::Const(Value::Timestamp(t) | Value::Timestamptz(t), _)
            if *t != i64::MIN && *t != i64::MAX =>
        {
            Some(*t as f64)
        }
        _ => None,
    };
    let (start, finish) = (ts(args.first()?)?, ts(args.get(1)?)?);
    let Expr::Const(Value::Interval(iv), _) = strip(args.get(2)?) else {
        return None;
    };
    let step = iv.micros as f64
        + iv.days as f64 * crate::types::value::USECS_PER_DAY as f64
        + iv.months as f64 * 30.0 * crate::types::value::USECS_PER_DAY as f64;
    if step == 0.0 || !step.is_finite() {
        return None;
    }
    Some(((finish - start + step) / step).floor().max(0.0))
}

pub(crate) const RANDOM_PAGE_COST: f64 = 4.0;
const CPU_INDEX_TUPLE_COST: f64 = 0.005;
/// effective_cache_size (4GB), in pages.
const EFFECTIVE_CACHE_SIZE: f64 = 524288.0;

/// index_pages_fetched (Mackert and Lohman), one table and its index in the query.
fn index_pages_fetched(tuples: f64, pages: f64, index_pages: f64) -> f64 {
    let t = if pages > 1.0 { pages } else { 1.0 };
    let total = (pages + index_pages).max(1.0);
    let b = (EFFECTIVE_CACHE_SIZE * t / total).max(1.0).ceil();
    if t <= b {
        let p = (2.0 * t * tuples) / (2.0 * t + tuples);
        if p >= t { t } else { p.ceil() }
    } else {
        let lim = (2.0 * t * b) / (2.0 * t - b);
        let p = if tuples <= lim {
            (2.0 * t * tuples) / (2.0 * t + tuples)
        } else {
            b + (tuples - lim) * (t - b) / t
        };
        p.ceil()
    }
}

/// What an index scan's estimate needs.
pub struct IndexScan {
    pub heap: RelSize,
    pub index_pages: f64,
    pub tree_height: u32,
    /// The index quals' selectivity, and the leading (boundary) ones'.
    pub index_sel: f64,
    pub boundary_sel: f64,
    /// A unique index with every key column compared for equality.
    pub unique_eq: bool,
    pub nquals: usize,
    pub correlation: f64,
    /// The other quals' cost per row.
    pub filter_cost: f64,
}

/// btcostestimate + cost_index (one scan, no index-only): (startup, total).
pub fn index_scan_cost(s: &IndexScan) -> (f64, f64) {
    let tuples = s.heap.tuples;
    let mut n_index_tuples = if s.unique_eq { 1.0 } else { s.boundary_sel * tuples };
    n_index_tuples = n_index_tuples.round_ties_even();
    if n_index_tuples < 1.0 {
        n_index_tuples = 1.0;
    }
    let index_pages = if s.index_pages > 1.0 && tuples > 1.0 {
        (n_index_tuples * s.index_pages / tuples).ceil()
    } else {
        1.0
    };
    let mut index_startup = 0.0;
    let mut index_total = index_pages * RANDOM_PAGE_COST
        + n_index_tuples * (CPU_INDEX_TUPLE_COST + CPU_OPERATOR_COST * s.nquals as f64);
    if tuples > 1.0 {
        let descent = tuples.log2().ceil() * CPU_OPERATOR_COST;
        index_startup += descent;
        index_total += descent;
    }
    let descent = (s.tree_height as f64 + 1.0) * 50.0 * CPU_OPERATOR_COST;
    index_startup += descent;
    index_total += descent;
    // The heap.
    let fetched = clamp_rows(s.index_sel * tuples);
    let pages = s.heap.pages;
    let max_io = index_pages_fetched(fetched, pages, s.index_pages) * RANDOM_PAGE_COST;
    let pf = index_pages_fetched((s.index_sel * pages).ceil(), pages, s.index_pages);
    let min_io = if pf > 0.0 {
        RANDOM_PAGE_COST + (pf - 1.0) * SEQ_PAGE_COST
    } else {
        0.0
    };
    let csq = s.correlation * s.correlation;
    let run = index_total - index_startup
        + max_io
        + csq * (min_io - max_io)
        + (CPU_TUPLE_COST + s.filter_cost) * fetched;
    (index_startup, index_startup + run)
}

/// The correlation ANALYZE found for a column (0 without one).
pub fn correlation(cat: &Catalog, table: u32, col: usize) -> f64 {
    col_stats(cat, table, col)
        .and_then(|s| s.slots.iter().find(|x| x.kind == 3))
        .and_then(|x| x.numbers.as_ref()?.first().copied())
        .map_or(0.0, |c| c as f64)
}

/// cost_incremental_sort: (startup, total) sorting groups of `groups` presorted runs.
pub fn incremental_sort_cost(
    input_startup: f64,
    input_total: f64,
    rows: f64,
    width: u32,
    groups: f64,
    limit: Option<f64>,
) -> (f64, f64) {
    let tuples = rows.max(2.0);
    let groups = groups.clamp(1.0, tuples);
    let group_tuples = tuples / groups;
    let group_input_run = (input_total - input_startup) / groups;
    let (gs, gt) = sort_cost(0.0, group_tuples, width, limit);
    let group_run = gt - gs;
    let startup = gs + input_startup + group_input_run;
    let mut run = group_run + (group_run + gs) * (groups - 1.0) + group_input_run * (groups - 1.0);
    run += CPU_TUPLE_COST * tuples;
    run += 2.0 * CPU_TUPLE_COST * groups;
    (startup, startup + run)
}

#[cfg(test)]
mod hist_ineq_tests {
    use super::*;
    use crate::catalog::{Column, StatSlot};
    use std::cell::RefCell;

    fn with_histogram(bounds: &[i32], test: impl FnOnce(&Est<'_>, &VarRef, &ColStats)) {
        let mut table: Table = serde_json::from_value(serde_json::json!({
            "oid": 100000, "schema": 2200, "name": "hist", "owner": 10,
            "columns": [], "constraints": [], "next_index_id": 1
        }))
        .unwrap();
        table.columns.push(Column::new("v", DataType::Int4));
        let v = VarRef::column(Arc::new(table), 0, 100.0);
        let s = ColStats {
            attnum: 1,
            inherit: false,
            nullfrac: 0.0,
            width: 4,
            distinct: 100.0,
            slots: vec![StatSlot {
                kind: 2,
                op: 97,
                coll: 0,
                numbers: None,
                values: Some((
                    DataType::Int4,
                    bounds.iter().map(ToString::to_string).collect(),
                )),
                parsed: Default::default(),
            }],
        };
        let mut cat = Catalog::default();
        cat.colstats.insert(v.table.oid, Arc::new(vec![s]));
        let fmt = FormatCtx::default();
        let est = Est {
            cat: &cat,
            fmt: &fmt,
            vars: &|_| None,
            exprs: &[],
            endpoint: None,
            distinct: None,
            user: None,
            same_rel: false,
        };
        test(&est, &v, &cat.colstats.get(&v.table.oid).unwrap()[0]);
    }

    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
    }

    #[test]
    fn missing_or_short_histograms_do_not_fetch_endpoints() {
        for bounds in [&[][..], &[10][..]] {
            with_histogram(bounds, |base, v, s| {
                let endpoint =
                    |_: &VarRef, _: bool, _: &str| -> Option<Value> { panic!("no usable histogram") };
                let est = Est {
                    endpoint: Some(&endpoint),
                    ..*base
                };
                let missing = ColStats {
                    slots: vec![],
                    ..s.clone()
                };
                for stats in [s, &missing] {
                    for gt in [false, true] {
                        for eq in [false, true] {
                            assert_eq!(est.hist_ineq(v, stats, &Value::Int4(10), gt, eq), -1.0);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn cached_histogram_boundaries_keep_equality_and_cutoffs() {
        for n in [2, 3, 4, 5, 8, 101] {
            let bounds: Vec<i32> = (0..n).map(|i| i * 10).collect();
            with_histogram(&bounds, |est, v, s| {
                let cutoff = 0.01 / (n - 1) as f64;
                // Expected order: <, <=, >, >=; 100 distinct values.
                for (c, expected) in [
                    (i32::MIN, [cutoff, cutoff, 1.0 - cutoff, 1.0 - cutoff]),
                    (-1, [cutoff, cutoff, 1.0 - cutoff, 1.0 - cutoff]),
                    (0, [cutoff, 0.01, 0.99, 1.0 - cutoff]),
                    ((n - 1) * 10, [0.99, 1.0 - cutoff, cutoff, 0.01]),
                    (
                        (n - 1) * 10 + 1,
                        [1.0 - cutoff, 1.0 - cutoff, cutoff, cutoff],
                    ),
                    (i32::MAX, [1.0 - cutoff, 1.0 - cutoff, cutoff, cutoff]),
                ] {
                    for ((gt, eq), expected) in
                        [(false, false), (false, true), (true, false), (true, true)]
                            .into_iter()
                            .zip(expected)
                    {
                        close(est.hist_ineq(v, s, &Value::Int4(c), gt, eq), expected);
                    }
                }
            });
        }
    }

    #[test]
    fn two_entries_replace_both_endpoints_or_neither() {
        with_histogram(&[10, 20], |base, v, s| {
            let cached = slot(s, 2, base.fmt).unwrap().0;
            for ends in [
                [None, None],
                [Some(0), None],
                [None, Some(30)],
                [Some(0), Some(30)],
            ] {
                let calls = RefCell::new(Vec::new());
                let endpoint = |_: &VarRef, min: bool, _: &str| {
                    calls.borrow_mut().push(min);
                    ends[usize::from(!min)].map(Value::Int4)
                };
                let est = Est {
                    endpoint: Some(&endpoint),
                    ..*base
                };
                for (c, expected) in [
                    (i32::MIN, [0.0, 0.0, 1.0, 1.0]),
                    (0, [0.0, 0.01, 0.99, 1.0]),
                    (15, [0.495, 0.505, 0.495, 0.505]),
                    (30, [0.99, 1.0, 0.0, 0.01]),
                    (i32::MAX, [1.0, 1.0, 0.0, 0.0]),
                ] {
                    for ((gt, eq), expected) in
                        [(false, false), (false, true), (true, false), (true, true)]
                            .into_iter()
                            .zip(expected)
                    {
                        calls.borrow_mut().clear();
                        let original = base.hist_ineq(v, s, &Value::Int4(c), gt, eq);
                        let actual = est.hist_ineq(v, s, &Value::Int4(c), gt, eq);
                        assert_eq!(*calls.borrow(), [true, false]);
                        if ends.iter().all(Option::is_some) {
                            close(actual, expected);
                        } else {
                            assert_eq!(actual.to_bits(), original.to_bits());
                        }
                        assert_eq!(
                            base.hist_ineq(v, s, &Value::Int4(c), gt, eq).to_bits(),
                            original.to_bits()
                        );
                    }
                }
            }
            assert_eq!(cached.as_slice(), &[Value::Int4(10), Value::Int4(20)]);
        });
    }

    #[test]
    fn larger_histograms_refresh_only_probed_ends_and_interpolate_them() {
        for n in [3, 4, 5, 8, 101] {
            let bounds: Vec<i32> = (1..=n).map(|i| i * 10).collect();
            with_histogram(&bounds, |base, v, s| {
                let cached = slot(s, 2, base.fmt).unwrap().0;
                for available in [false, true] {
                    let calls = RefCell::new(Vec::new());
                    let endpoint = |_: &VarRef, min: bool, _: &str| {
                        calls.borrow_mut().push(min);
                        available.then_some(Value::Int4(if min { 0 } else { (n + 1) * 10 }))
                    };
                    let est = Est {
                        endpoint: Some(&endpoint),
                        ..*base
                    };
                    for (c, min, fraction) in [
                        (i32::MIN, true, 0.0),
                        (5, true, 0.25 / (n - 1) as f64 + 0.0075),
                        (n * 10 + 5, false, (n as f64 - 1.25) / (n - 1) as f64),
                        (i32::MAX, false, 1.0),
                    ] {
                        for (gt, eq) in [(false, false), (false, true), (true, false), (true, true)]
                        {
                            calls.borrow_mut().clear();
                            let actual = est.hist_ineq(v, s, &Value::Int4(c), gt, eq);
                            assert_eq!(*calls.borrow(), [min]);
                            let h = if c != i32::MIN && c != i32::MAX && gt == eq {
                                fraction - 0.01
                            } else {
                                fraction
                            };
                            if available {
                                close(actual, (if gt { 1.0 - h } else { h }).clamp(0.0, 1.0));
                            } else {
                                assert_eq!(
                                    actual.to_bits(),
                                    base.hist_ineq(v, s, &Value::Int4(c), gt, eq).to_bits()
                                );
                            }
                            if n >= 5 {
                                calls.borrow_mut().clear();
                                let c = Value::Int4(n / 2 * 10 + 5);
                                assert_eq!(
                                    est.hist_ineq(v, s, &c, gt, eq).to_bits(),
                                    base.hist_ineq(v, s, &c, gt, eq).to_bits()
                                );
                                assert!(calls.borrow().is_empty());
                            }
                        }
                    }
                }
                let expected: Vec<_> = bounds.iter().copied().map(Value::Int4).collect();
                assert_eq!(cached.as_slice(), expected.as_slice());
            });
        }
    }
}
