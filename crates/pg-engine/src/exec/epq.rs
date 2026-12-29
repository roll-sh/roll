//! EvalPlanQual: what a statement does with a row that another transaction changed while the statement waited for its
//! lock (READ COMMITTED). The row's newest version is put beside the same rows of the other tables, and everything the
//! statement asked of the pair is asked again: UPDATE and DELETE (`Recheck`), MERGE (`put_newer`), SELECT ... FOR
//! UPDATE / SHARE (`relocked`). A foreign key's actions, of one table each, take theirs from `scan::lock_current`.

use super::{ExecCtx, Row};
use crate::catalog::Table;
use crate::error::Result;
use crate::sql::expr::{Expr, Joined, Subquery, SubqueryKind, eval, eval_bool};
use crate::sql::plan::{Asked, Plan};
use crate::types::Value;
use std::rc::Rc;
use std::sync::Arc;

/// What a table's scans give in a recheck.
#[derive(Clone)]
pub enum Test {
    /// One row, by its key: its newest version when the lock found one, else the version the statement read.
    Row(Vec<u8>, Option<bytes::Bytes>),
    /// None: it had no row there (an outer join's nullable side).
    Absent,
    /// What they read without one.
    Reads,
}

impl Test {
    /// The row as it was read, by its key as a scan returns it.
    fn of(key: &Value) -> Test {
        match key {
            Value::Bytea(k) => Test::Row(k.to_vec(), None),
            _ => Test::Absent,
        }
    }
}

pub fn key_table(key: &[u8]) -> u32 {
    key.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// The first row that `take` takes of `plan` run with `tests`, one for each of its tables (`level_scans`).
pub fn run(plan: &Arc<Plan>, tests: Vec<Test>, ctx: &ExecCtx, mut take: impl FnMut(&Row) -> Result<bool>) -> Result<Option<Row>> {
    let groups = if tests.is_empty() { Vec::new() } else { crate::sql::paths::level_scans(plan) };
    if groups.len() != tests.len() {
        return Err(crate::error::internal("EvalPlanQual: row marks and scans differ"));
    }
    let snap = ctx.snapshot();
    let mut rows = super::EpqRows::default();
    for (scans, test) in groups.iter().zip(tests) {
        let test = match test {
            Test::Reads => continue,
            Test::Absent => None,
            Test::Row(k, Some(b)) => Some((k, b)),
            // (A foreign table's mark is a copy of its row, ROW_MARK_COPY: the key holds
            // it, `scan::copy_key`; nothing to read.)
            Test::Row(k, None) if scans.iter().any(|s| s.table.foreign.is_some() && s.table.oid == key_table(&k)) => {
                Some((k, bytes::Bytes::new()))
            }
            Test::Row(k, None) => {
                let b = match snap.as_deref() {
                    Some(s) => ctx.txn.borrow().get_snap(&k, s)?,
                    None => ctx.txn.borrow().get(&k)?,
                };
                b.map(|b| (k, b))
            }
        };
        for s in scans {
            let mine = test.clone().filter(|(k, _)| key_table(k) == s.table.oid);
            rows.insert(*s as *const crate::sql::plan::ScanPlan as usize, mine);
        }
    }
    let prev = ctx.epq.replace(Some(Rc::new(rows)));
    // (Not counted in EXPLAIN ANALYZE's numbers.)
    let instr = ctx.instr.borrow_mut().take();
    let r = super::nodes::open(plan, ctx).and_then(|mut n| {
        while let Some(row) = n.next(ctx)? {
            if take(&row)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    });
    *ctx.instr.borrow_mut() = instr;
    *ctx.epq.borrow_mut() = prev;
    r
}

/// A target row's newest version `bytes` in place of the one read in the joined row `src`, from `at`: its columns, as
/// the named table's (`map`: it is a member's), and with `sys` its system columns after the key. Returns the version.
pub fn put_newer(src: &mut Row, at: usize, sys: bool, (t, map, key): (&Table, Option<&[Option<usize>]>, &[u8]), bytes: &[u8], ctx: &ExecCtx) -> Result<Row> {
    let fresh = super::scan::decode_table_row(t, bytes)?;
    let named = match map {
        Some(map) => crate::sql::plan::row_as_parent(map, &fresh),
        None => fresh.clone(),
    };
    let n = named.len();
    src.splice(at..at + n, named);
    if sys {
        src.splice(at + n + 1..at + n + 1 + super::scan::NUM_SYS_COLS, super::scan::version_sys(t.oid, key, bytes, ctx)?);
    }
    Ok(fresh)
}

/// What an UPDATE or DELETE asks again of a row changed meanwhile.
pub struct Recheck<'p> {
    /// The columns of the table named.
    pub ncols: usize,
    /// Over the source's row (`UpdatePlan::recheck`).
    pub asked: &'p Asked,
    pub source: &'p Plan,
    pub sys: bool,
}

impl Recheck<'_> {
    /// `src`, the source's row, gets the newest version (`bytes`) of its target's row, beside the same rows of the
    /// other tables, and the condition is checked again. The version, or None: the statement passes this pair over
    /// (the row may come again beside other rows).
    pub fn newer(&self, src: &mut Row, target: (&Table, Option<&[Option<usize>]>, &[u8]), bytes: &bytes::Bytes, ctx: &ExecCtx) -> Result<Option<Row>> {
        ctx.begin_recheck();
        let read = self.asked.quals.iter().any(finds).then(|| src.clone());
        let fresh = put_newer(src, 0, self.sys, target, bytes, ctx)?;
        // (A policy's sub-selects are never joins: pull_up_sublinks doesn't look at securityQuals.)
        for q in &self.asked.secure {
            if !ctx.in_recheck_apart(|| eval_bool(q, src, ctx))? {
                return Ok(None);
            }
        }
        Ok(ctx.in_recheck(|| self.holds(src, read, target, bytes, ctx))?.then_some(fresh))
    }

    /// Whether the condition holds for `src` with the newest version in it (`read`: as it was).
    fn holds(&self, src: &Row, read: Option<Row>, target: (&Table, Option<&[Option<usize>]>, &[u8]), bytes: &bytes::Bytes, ctx: &ExecCtx) -> Result<bool> {
        for q in &self.asked.quals {
            if !holds(q, src, ctx)? {
                return Ok(false);
            }
        }
        // (A TID scan's condition, on the new version's TID.)
        if let Some(tid) = super::scan::stored_tid(bytes)
            && super::scan::tid_recheck(self.source, target.0.oid, tid, ctx)? == Some(false)
        {
            return Ok(false);
        }
        if let Some(read) = read {
            for q in &self.asked.quals {
                if !found_again(q, &read, src, ctx)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// Whether a sub-select of `e` has a WITH that reads the row. A recheck reads it as it stands, and in PostgreSQL that is at the row waited for
/// where `e` was asked for it last: a condition as far as its scan was read, a new value before the lock. Where ours is read further, or not
/// yet, `e` is asked once more for the version that was read, before the recheck.
pub(super) fn with_by_row(e: &Expr) -> bool {
    let mut with = false;
    e.walk(&mut |x| {
        if let Expr::Subquery(s) = x {
            with = with || super::anywhere(&s.plan, 0, false, &|p| matches!(p, Plan::With { ctes, .. } if ctes.iter().any(|(_, c)| super::reads_enclosing(c, 0))), &|_, _| false);
        }
    });
    with
}

/// Whether condition `q` has a sub-select that pull_up_sublinks makes a join (`found_again`).
pub fn finds(q: &Expr) -> bool {
    match q {
        Expr::And(all) => all.iter().any(finds),
        Expr::Subquery(s) => found_by(s).is_some(),
        _ => false,
    }
}

/// Whether PostgreSQL makes a join of EXISTS or ANY sub-select `s`: `Subquery::joined`, and what only the bound expressions tell. Its test, or an EXISTS's
/// conditions, read this query's rows, and no test nor condition is volatile (convert_EXISTS_sublink_to_join,
/// convert_ANY_sublink_to_join).
pub(crate) fn joins(s: &Subquery) -> bool {
    let reads = |e: &[Expr]| e.iter().any(|e| !e.columns().is_empty());
    s.joined != Joined::No
        && s.func.is_none()
        && match s.kind {
            SubqueryKind::Any => reads(&s.left) && !s.left.iter().any(crate::sql::paths::expr_volatile_deep),
            SubqueryKind::Exists => reads(&s.params) && !crate::sql::paths::plan_volatile_deep(&s.plan),
            _ => false,
        }
}

/// Whether an expression of `p`'s own, its FROM functions' aside, calls something volatile, or a sub-select in one does, its FROM too
/// (contain_volatile_functions of a WHERE clause: it walks the whole query of a sub-select).
fn asks_volatile(p: &Plan) -> bool {
    use crate::sql::explain::{node_exprs, plan_inputs};
    match p {
        Plan::FunctionScan { .. } | Plan::PlCall { .. } => return false,
        Plan::Join { meta, .. } if meta.from_call.is_some() => return false,
        _ => {}
    }
    let mut exprs = Vec::new();
    node_exprs(p, &mut exprs);
    let asked = |e: &Expr| {
        let mut v = crate::sql::paths::expr_volatile_deep(e);
        e.walk(&mut |x| v = v || matches!(x, Expr::Subquery(s) if s.func.is_none() && crate::sql::paths::plan_volatile_deep(&s.plan)));
        v
    };
    exprs.iter().any(|e| asked(e)) || plan_inputs(p).iter().any(|c| asks_volatile(c))
}

/// Whether PostgreSQL makes a join of EXISTS or IN sub-select `s`, for a recheck: unlike `joins`, which plans are made by, a volatile function in
/// its FROM doesn't count against it, and in an IN's sub-select nothing does.
fn made_join(s: &Subquery) -> bool {
    let reads = |e: &[Expr]| e.iter().any(|e| !e.columns().is_empty());
    !matches!(s.joined, Joined::No | Joined::Union)
        && s.func.is_none()
        && match s.kind {
            SubqueryKind::Any => reads(&s.left) && !s.left.iter().any(crate::sql::paths::expr_volatile_deep),
            SubqueryKind::Exists => reads(&s.params) && !asks_volatile(&s.plan),
            _ => false,
        }
}

/// `made_join` of one whose run can be seen: a recheck has the rows it was joined with, not new ones (ROW_MARK_COPY).
pub(super) fn joined_with_rows(s: &Subquery) -> bool {
    made_join(s) && crate::sql::explain::plan_observable(&s.plan)
}

/// The sub-select of a top-level EXISTS or IN / ANY that is `made_join`, whose rows the statement has; None for one that is asked again whole for the new
/// version: a sub-plan, or a UNION ALL.
fn found_by(s: &Subquery) -> Option<&Arc<Plan>> {
    if !made_join(s) {
        return None;
    }
    let mut p = &s.plan;
    if s.kind == SubqueryKind::Any {
        // (A list of values is `= ANY (ARRAY[...])`, or `=`: no sub-select at all.)
        while let Plan::Project { input, .. } = &**p {
            p = input;
        }
        return (!matches!(**p, Plan::Values { ncols: 1, .. }) || !s.params.is_empty()).then_some(&s.plan);
    }
    // (simplify_EXISTS_query: the select list, DISTINCT, ORDER BY and a LIMIT don't matter.)
    while let Plan::Project { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, offset: None, .. } = &**p {
        p = input;
    }
    Some(p)
}

/// Whether the statement has a copy of a row of sub-select `s`: not run again, but the row found again (`found_again`).
fn copied(s: &Subquery) -> bool {
    s.joined == Joined::Copy && found_by(s).is_some()
}

/// Whether the row of `plan`, a joined sub-select's, can't be told by running it again: a condition of it is volatile, or a function in it
/// reads the rows of its other tables, and has others each time (`kept::call_node` has those of any other).
fn forgets(plan: &Plan) -> bool {
    asks_volatile(plan) || super::kept::lateral_call(plan)
}

/// Whether `q`, a condition of the statement or of a MERGE's join, holds for `now`, but for its parts that `found_again` answers alone.
pub fn holds(q: &Expr, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    match q {
        Expr::And(all) => all.iter().try_fold(true, |held, q| Ok(held && holds(q, now, ctx)?)),
        Expr::Subquery(s) if copied(s) || joined_with_rows(s) && found_by(s).is_some() => Ok(true),
        q => eval_bool(q, now, ctx),
    }
}

/// An EXISTS or IN of `q` that PostgreSQL makes a join has found a row for the version `read`, and it is that row which
/// the new version, `now`, is checked beside: that there is another for it doesn't count.
pub fn found_again(q: &Expr, read: &Row, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    let s = match q {
        Expr::And(all) => {
            for q in all {
                if !found_again(q, read, now, ctx)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Expr::Subquery(s) => s,
        _ => return Ok(true),
    };
    let Some(plan) = found_by(s) else { return Ok(true) };
    // (The same version, for all that it reads: the row it found is there, unless a condition on it is another now.)
    if (copied(s) || !asks_volatile(plan)) && q.columns().iter().all(|&c| read[c] == now[c]) {
        return Ok(true);
    }
    // (The copy was equal to these values, and is.)
    if copied(s) && s.ops.iter().all(|o| o.name == "=") && values(&s.left, read, ctx)?.iter().zip(&values(&s.left, now, ctx)?).all(|(a, b)| a.same_image(b)) {
        return Ok(true);
    }
    match partner(s, plan, read, ctx)? {
        Some(p) => p.beside(s, now, ctx),
        None => Ok(false),
    }
}

fn values(es: &[Expr], row: &[Value], ctx: &ExecCtx) -> Result<Row> {
    es.iter().map(|e| eval(e, row, ctx)).collect()
}

/// `f` with the values that `s` reads of `row`.
fn framed<T>(s: &Subquery, row: &[Value], ctx: &ExecCtx, f: impl FnOnce() -> Result<T>) -> Result<T> {
    match s.params.is_empty() {
        true => f(),
        false => ctx.with_outer(Rc::new(values(&s.params, row, ctx)?), f),
    }
}

/// The row of a joined sub-select that a row of the statement was joined with.
#[derive(Clone)]
pub struct Partner {
    /// None: `row` is the sub-select's own.
    of: Option<Rc<Found>>,
    row: Row,
}

impl Partner {
    /// Whether it is joined with `now` too.
    fn beside(&self, s: &Subquery, now: &[Value], ctx: &ExecCtx) -> Result<bool> {
        let left = values(&s.left, now, ctx)?;
        match &self.of {
            Some(found) if !found.copy => ctx.in_recheck(|| found.beside(s, &self.row, now, &left, ctx)),
            _ => Ok(ctx.any_row(s, &left, &self.row)? == Some(true)),
        }
    }
}

/// The row of `s` (`plan`: `found_by`) that the version `read` was joined with: the one the statement remembers, or found again by the rows it
/// has of functions; not where that would lock rows, or may find another.
fn partner(s: &Subquery, plan: &Arc<Plan>, read: &[Value], ctx: &ExecCtx) -> Result<Option<Partner>> {
    let left = values(&s.left, read, ctx)?;
    let kept = ctx.subplans().pairs.get(&s.id).cloned().flatten();
    if let Some(f) = kept {
        let row = match s.params.is_empty() {
            true if f.all.get().is_some() => Some(f.of(s, &left, read, true, ctx)?.pop()),
            true => None,
            false => {
                let mut key = values(&s.params, read, ctx)?;
                key.extend_from_slice(&left);
                f.joined.borrow().get(&key).cloned().map(Some)
            }
        };
        if let Some(row) = row {
            return Ok(row.map(|row| Partner { row, of: Some(f) }));
        }
    }
    let asks = asks_volatile(plan);
    if copied(s) && asks || crate::sql::paths::locks_rows(plan) {
        return Ok(None);
    }
    if copied(s) {
        let row = ctx.as_statement(|| ctx.again(|| framed(s, read, ctx, || run(plan, Vec::new(), ctx, |r| Ok(ctx.any_row(s, &left, r)? == Some(true))))))?;
        return Ok(row.map(|row| Partner { of: None, row }));
    }
    let found = match s.params.is_empty() {
        true => ctx.found(s.id, || Found::new(plan)),
        false => Found::new(plan),
    };
    let Some(found) = found else { return Ok(None) };
    let rows = found.of(s, &left, read, !asks, ctx)?;
    let row = the_one(&rows, |r| given(&found.marks, r, ctx), |r| ctx.as_statement(|| ctx.again(|| found.beside(s, r, read, &left, ctx))))?.cloned();
    Ok(row.map(|row| Partner { of: Some(found), row }))
}

/// A SELECT ... FOR UPDATE's plan runs again (`relocked`): first beside the versions read (`choosing`), which tells the row that each joined
/// sub-select had for them, then beside the newest, with those rows.
#[derive(Default)]
pub struct Pairing {
    choosing: bool,
    had: std::collections::HashMap<usize, Option<Partner>>,
}

impl ExecCtx<'_> {
    /// Joined sub-select `s` as the statement runs it, where a recheck couldn't tell the row it found again (`forgets`): with the marks of its
    /// rows, remembered. (18.6 has them in the row it changes or locks: ROW_MARK_REFERENCE, ROW_MARK_COPY.)
    pub(super) fn remembered(&self, s: &Subquery) -> Option<Rc<Found>> {
        if s.joined == Joined::No || !self.calls_kept() || self.rechecks_now() || self.replays.get() || !self.outer.borrow().is_empty() {
            return None;
        }
        if let Some(f) = self.subplans().pairs.get(&s.id) {
            return f.clone();
        }
        let plan = found_by(s).filter(|p| joined_with_rows(s) && forgets(p) && !crate::sql::paths::locks_rows(p));
        let found = plan.and_then(|p| match copied(s) {
            true => Some(Rc::new(Found::copy(p))),
            // (One with a join of a sub-select of its own: its marked plan gives a row for each that one finds.)
            false => (!crate::sql::paths::pulled_up(p)).then(|| Found::new(p)).flatten(),
        });
        if let (Some(f), Some(i)) = (&found, &*self.instr.borrow()) {
            i.made_of.borrow_mut().extend(f.marks.copies.nodes.iter().copied());
        }
        self.subplans().pairs.insert(s.id, found.clone());
        found
    }

    /// Joined sub-select `s` asked for `row` while a level's plan runs again: whether it has the row it had. None: it is asked as any other.
    pub(super) fn paired(&self, s: &Subquery, row: &[Value]) -> Result<Option<Value>> {
        let Some(choosing) = self.subplans().pairing.as_ref().map(|p| p.choosing) else { return Ok(None) };
        let Some(plan) = found_by(s).filter(|_| joined_with_rows(s)) else { return Ok(None) };
        let held = if choosing {
            let had = partner(s, plan, row, self)?;
            let held = had.is_some();
            if let Some(p) = self.subplans().pairing.as_mut() {
                p.had.insert(s.id, had);
            }
            held
        } else {
            let had = self.subplans().pairing.as_ref().and_then(|p| p.had.get(&s.id).cloned());
            match had {
                None => return Ok(None),
                Some(None) => false,
                Some(Some(p)) => p.beside(s, row, self)?,
            }
        };
        Ok(Some(Value::Bool(held)))
    }
}

/// The inner side of a semi join with a volatile condition in it: the rows it gave, by their tables' rows' keys, for the rechecks to tell which of
/// them a row was joined with.
pub struct Given {
    /// The side, by address, and with its rows' marks.
    side: usize,
    plan: Arc<Plan>,
    marks: crate::sql::paths::RowMarks,
    tables: std::cell::RefCell<std::collections::HashSet<u32>>,
    rows: std::cell::RefCell<std::collections::HashSet<Vec<Vec<u8>>>>,
}

/// Notes the semi joins of `source` whose inner sides have a volatile condition (`Given`).
pub(super) fn note_inner(source: &Plan, ctx: &ExecCtx) {
    let mut note = |side: &Arc<Plan>| {
        // (One made unique: the rows it is made of.)
        let mut side = side;
        while let Plan::Distinct { input, .. } | Plan::Project { input, .. } = &**side
            && !matches!(&**side, Plan::Project { .. } if !matches!(&**input, Plan::Distinct { .. } | Plan::Project { .. }))
        {
            side = input;
        }
        if !asks_volatile(side) || crate::sql::paths::locks_rows(side) || crate::sql::paths::pulled_up(side) {
            return;
        }
        if let Some((plan, marks)) = crate::sql::paths::with_rows(side) {
            if let Some(i) = &*ctx.instr.borrow() {
                i.made_of.borrow_mut().extend(marks.copies.nodes.iter().copied());
            }
            let g = Given { side: Arc::as_ptr(side) as usize, plan, marks, tables: Default::default(), rows: Default::default() };
            ctx.subplans().given.push(Rc::new(g));
        }
    };
    fn walk(p: &Plan, note: &mut dyn FnMut(&Arc<Plan>)) {
        match p {
            Plan::Join { kind, left, right, meta, .. } if meta.from_call.is_none() => {
                if *kind == crate::sql::plan::JoinKind::Semi || meta.unique_inner {
                    note(right);
                }
                if meta.unique_outer {
                    note(left);
                }
                walk(left, note);
                walk(right, note);
            }
            Plan::Filter { input, .. } | Plan::Project { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::Context { input, .. } | Plan::With { body: input, .. } => walk(input, note),
            _ => {}
        }
    }
    walk(source, &mut note);
}

/// `plan`'s node where it is such a side, as the statement runs it.
pub(super) fn given_node(plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<Option<super::BoxNode>> {
    if ctx.rechecks_now() || ctx.replays.get() {
        return Ok(None);
    }
    let of = ctx.subplans().given.iter().find(|g| g.side == Arc::as_ptr(plan) as usize).cloned();
    let Some(of) = of else { return Ok(None) };
    // (Not `open`: EXPLAIN ANALYZE counts the side as the node it stands for.)
    let node = super::nodes::open_node(&of.plan, None, ctx)?;
    Ok(Some(Box::new(GivenNode { node, width: crate::sql::binder::plan_width(plan), of })))
}

struct GivenNode {
    of: Rc<Given>,
    node: super::BoxNode,
    width: usize,
}

impl super::Node for GivenNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let Some(r) = self.node.next(ctx)? else { return Ok(None) };
        let mut keys: Vec<Vec<u8>> = self.of.marks.keys(&r).map(<[u8]>::to_vec).collect();
        keys.sort_unstable();
        self.of.tables.borrow_mut().extend(keys.iter().map(|k| key_table(k)));
        self.of.rows.borrow_mut().insert(keys);
        Ok(Some((0..self.width).map(|c| self.of.marks.column(c).map_or(Value::Null, |k| r[k].clone())).collect()))
    }
}

/// Whether the statement had row `r`, with marks `marks`, of such a side. None: it has none.
fn given(marks: &crate::sql::paths::RowMarks, r: &Row, ctx: &ExecCtx) -> Option<bool> {
    let sides = ctx.subplans().given.clone();
    let mut any = sides.iter().filter(|g| !g.rows.borrow().is_empty()).peekable();
    any.peek()?;
    Some(any.any(|g| {
        let mut keys: Vec<Vec<u8>> = marks.keys(r).filter(|k| g.tables.borrow().contains(&key_table(k))).map(<[u8]>::to_vec).collect();
        keys.sort_unstable();
        !keys.is_empty() && g.rows.borrow().contains(&keys)
    }))
}

/// The row a version of the target's was joined with, of `rows`, those that all but the volatile conditions held for: the first. Where there
/// are more, those conditions took one of them: the first that the statement was given (`given`), or else that they hold for (`held`), asked again
/// beside the version read; the first of all if they hold for none now. Not any that the new version could be joined with: PostgreSQL has the one.
fn the_one<'r>(rows: &'r [Row], given: impl Fn(&Row) -> Option<bool>, held: impl Fn(&Row) -> Result<bool>) -> Result<Option<&'r Row>> {
    if rows.len() > 1 {
        if let Some(r) = rows.iter().find(|r| given(r) == Some(true)) {
            return Ok(Some(r));
        }
        for r in rows {
            if held(r)? {
                return Ok(Some(r));
            }
        }
    }
    Ok(rows.first())
}

/// A sub-select that PostgreSQL makes a join, with the rows it gives (`with_rows`).
pub struct Found {
    /// It, with its rows' marks.
    plan: Arc<Plan>,
    /// `plan` but for its volatile conditions: they held for the row the statement found, and what they say now isn't what tells which it was.
    steady: Arc<Plan>,
    marks: crate::sql::paths::RowMarks,
    /// Its rows are copies (`copied`): their conditions aren't asked again.
    copy: bool,
    /// Of one without parameters: every row, the statement's (`read_whole`) or read once for all rechecks, and an IN's by the values of its
    /// columns, where equal ones are the same.
    all: std::cell::OnceCell<Vec<Row>>,
    by: std::cell::OnceCell<std::collections::HashMap<Vec<Value>, Vec<usize>>>,
    /// Of several rows it matches, a row was joined with the last (`last`).
    last: std::cell::OnceCell<bool>,
    /// Of one with parameters: the row the statement found, by the values of those and of an IN's left side.
    joined: std::cell::RefCell<std::collections::HashMap<Vec<Value>, Row>>,
}

impl Found {
    fn new(plan: &Arc<Plan>) -> Option<Rc<Found>> {
        let (plan, marks) = crate::sql::paths::with_rows(plan)?;
        let steady = Arc::new(steady(&plan, false));
        Some(Rc::new(Found { plan, steady, marks, copy: false, all: Default::default(), by: Default::default(), last: Default::default(), joined: Default::default() }))
    }

    fn copy(plan: &Arc<Plan>) -> Found {
        let marks = crate::sql::paths::RowMarks::whole(crate::sql::binder::plan_width(plan));
        Found { plan: plan.clone(), steady: plan.clone(), marks, copy: true, all: Default::default(), by: Default::default(), last: Default::default(), joined: Default::default() }
    }

    /// The sub-select's own first `n` columns of row `r`.
    fn output(&self, n: usize, r: &Row) -> Row {
        (0..n).map(|c| self.marks.column(c).map_or(Value::Null, |k| r[k].clone())).collect()
    }

    /// `s`, which has no parameters, run for the statement: its rows.
    pub(super) fn read_whole(&self, s: &Subquery, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let all = super::collect(&self.plan, ctx, None)?;
        let n = crate::sql::binder::plan_width(&s.plan);
        let rows = all.iter().map(|r| self.output(n, r)).collect();
        let _ = self.all.set(all);
        Ok(rows)
    }

    /// `s`, which has some, run for `row` of the statement: its value.
    pub(super) fn joined(&self, s: &Subquery, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
        super::widths::passed_as_named(&self.plan, &s.params, ctx);
        let mut key = values(&s.params, row, ctx)?;
        let exists = s.kind == SubqueryKind::Exists;
        let rows = ctx.with_outer_again(Rc::new(key.clone()), ctx.passed_to(s).as_ref(), || super::collect(&self.plan, ctx, exists.then_some(1)))?;
        // (Over no rows the left side is never evaluated.)
        let left = if rows.is_empty() { Row::new() } else { values(&s.left, row, ctx)? };
        key.extend_from_slice(&left);
        let mut null = false;
        for r in rows {
            match if exists { Some(true) } else { ctx.any_row(s, &left, &self.output(left.len(), &r))? } {
                Some(true) => {
                    self.joined.borrow_mut().insert(key, r);
                    return Ok(Value::Bool(true));
                }
                Some(false) => {}
                None => null = true,
            }
        }
        Ok(if null { Value::Null } else { Value::Bool(false) })
    }

    /// Whether 18.6 has the last of several rows of IN `s` with equal values, not the first: where its semi join hashes them, the last one put
    /// into a bucket is the first found there. (Ours is no join: the planner is asked for one.)
    fn last(&self, s: &Subquery, ctx: &ExecCtx) -> bool {
        *self.last.get_or_init(|| {
            let source = ctx.subplans().source.clone();
            let Some(mut plan) = source.and_then(|p| with_semi_join(&p, s.id, ctx)) else { return false };
            crate::sql::paths::plan_query(ctx, &mut plan);
            // (Its join is the one with its tables or calls on the inner side: the statement may have others.)
            fn hashed(p: &Plan, of: &[usize]) -> Option<bool> {
                match p {
                    Plan::Join { kind: crate::sql::plan::JoinKind::Semi, right, meta, .. } if sources(right).iter().any(|s| of.contains(s)) => {
                        Some(meta.method == Some(crate::sql::plan::JoinMethod::Hash) && !meta.swapped)
                    }
                    p => crate::sql::explain::plan_inputs(p).into_iter().find_map(|c| hashed(c, of)),
                }
            }
            hashed(&plan, &sources(&s.plan)).unwrap_or(false)
        })
    }

    fn holds(&self, s: &Subquery, left: &Row, r: &Row, ctx: &ExecCtx) -> Result<bool> {
        Ok(s.kind != SubqueryKind::Any || ctx.any_row(s, left, &self.output(left.len(), r))? == Some(true))
    }

    /// Whether row `r` of it is joined with `row`, whose test's values are `left`, all its conditions asked again.
    fn beside(&self, s: &Subquery, r: &Row, row: &[Value], left: &Row, ctx: &ExecCtx) -> Result<bool> {
        let pinned = Arc::new(crate::sql::paths::pinned(&self.plan, &self.marks.copies, r));
        Ok(framed(s, row, ctx, || run(&pinned, self.marks.tests(&[], |col| Test::of(&r[col])), ctx, |r| self.holds(s, left, r, ctx)))?.is_some())
    }

    /// The rows the version `read` could have found, `left` its test's values; `first`: that one alone.
    fn of(&self, s: &Subquery, left: &Row, read: &[Value], first: bool, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let every = |first: bool, take: &mut dyn FnMut(&Row) -> Result<bool>| -> Result<Vec<Row>> {
            let mut rows = Vec::new();
            ctx.as_statement(|| ctx.again(|| framed(s, read, ctx, || {
                run(&self.steady, self.marks.tests(&[], |_| Test::Reads), ctx, |r| {
                    if take(r)? {
                        rows.push(r.clone());
                    }
                    Ok(first && !rows.is_empty())
                })
            })))?;
            Ok(rows)
        };
        if !s.params.is_empty() {
            return every(first, &mut |r| self.holds(s, left, r, ctx));
        }
        if self.all.get().is_none() {
            let rows = every(false, &mut |_| Ok(true))?;
            let _ = self.all.set(rows);
        }
        let all = self.all.get().expect("the rows");
        let same = |op: &Arc<crate::sql::func::FuncDef>, l: &Expr| {
            let t = l.ty().without_typmod();
            op.name == "=" && op.args.len() == 2 && op.args.iter().all(|a| a.without_typmod() == t) && crate::sql::binder::optimize::hashable_type(&t) && op.coll.as_ref().is_none_or(|c| c.deterministic)
        };
        if s.kind != SubqueryKind::Any || !s.ops.iter().zip(&s.left).all(|(op, l)| same(op, l)) {
            let mut rows = Vec::new();
            for r in all {
                if self.holds(s, left, r, ctx)? {
                    rows.push(r.clone());
                    if first {
                        break;
                    }
                }
            }
            return Ok(rows);
        }
        let by = self.by.get_or_init(|| {
            let mut by: std::collections::HashMap<Vec<Value>, Vec<usize>> = Default::default();
            all.iter().enumerate().for_each(|(i, r)| by.entry(self.output(s.left.len(), r)).or_default().push(i));
            by
        });
        // (A NULL equals nothing.)
        let null = left.iter().any(Value::is_null);
        let n = if first { 1 } else { usize::MAX };
        let Some(rows) = by.get(left).filter(|_| !null) else { return Ok(Vec::new()) };
        let row = |&i: &usize| all[i].clone();
        Ok(if rows.len() > 1 && self.last(s, ctx) { rows.iter().rev().take(n).map(row).collect() } else { rows.iter().take(n).map(row).collect() })
    }
}

/// What tells the tables and other sources of `p` from the statement's others: their places in the range table, and the calls (`kept::call`).
fn sources(p: &Plan) -> Vec<usize> {
    let rti = match p {
        Plan::Scan(s) => s.rti.0,
        Plan::FunctionScan { rti, .. } | Plan::Values { rti, .. } | Plan::CteScan { rti, .. } | Plan::Barrier { rti, .. } => rti.0,
        _ => 0,
    };
    let mut all: Vec<usize> = Some(rti).filter(|&r| r != 0).into_iter().chain(super::kept::call(p)).collect();
    crate::sql::explain::plan_inputs(p).into_iter().for_each(|c| all.extend(sources(c)));
    all
}

/// `p` with IN `id`, a condition of one of its nodes, as a semi join of that node (`semi_join`), and that node's others of the kind too: what
/// each leaves tells how the next is joined.
fn with_semi_join(p: &Plan, id: usize, ctx: &ExecCtx) -> Option<Plan> {
    let rest = |e: &Expr| {
        let mut parts = Vec::new();
        crate::sql::binder::optimize::conjuncts(e.clone(), &mut parts);
        let (joins, mut parts): (Vec<Expr>, Vec<Expr>) =
            parts.into_iter().partition(|e| matches!(e, Expr::Subquery(s) if s.kind == SubqueryKind::Any && s.params.is_empty() && found_by(s).is_some()));
        joins.iter().any(|e| matches!(e, Expr::Subquery(s) if s.id == id)).then(|| (joins, if parts.len() > 1 { Some(Expr::And(parts)) } else { parts.pop() }))
    };
    let joined = |beside: Plan, joins: Vec<Expr>| {
        joins.iter().try_fold(beside, |p, e| match e {
            Expr::Subquery(s) => semi_join(p, s, ctx),
            _ => None,
        })
    };
    match p {
        Plan::Scan(scan) if let Some((joins, filter)) = scan.filter.as_ref().and_then(rest) => {
            let mut scan = scan.clone();
            scan.filter = filter;
            joined(Plan::Scan(scan), joins)
        }
        Plan::Filter { input, pred } if let Some((joins, pred)) = rest(pred) => {
            let beside = match pred {
                Some(pred) => Plan::Filter { input: input.clone(), pred },
                None => (**input).clone(),
            };
            joined(beside, joins)
        }
        p => {
            let mut p = p.clone();
            let with = crate::sql::explain::plan_inputs_mut(&mut p).into_iter().find_map(|c| {
                let with = with_semi_join(c, id, ctx)?;
                *c = Arc::new(with);
                Some(())
            });
            with.map(|_| p)
        }
    }
}

/// `left` with IN `s`, which has no parameters, as the semi join that convert_ANY_sublink_to_join makes of it.
fn semi_join(left: Plan, s: &Subquery, ctx: &ExecCtx) -> Option<Plan> {
    let (mut right, mut list) = (&*s.plan, None::<Vec<Expr>>);
    while let Plan::Project { input, exprs } = right {
        list = Some(match list {
            None => exprs.clone(),
            Some(above) => {
                let of = |x: Expr| Ok(if let Expr::Col(i, _) = &x { exprs.get(*i).cloned().unwrap_or(x) } else { x });
                above.into_iter().map(|e| e.transform(&mut { of })).collect::<Result<_>>().ok()?
            }
        });
        right = input;
    }
    let (nleft, nright) = (crate::sql::binder::plan_width(&left), crate::sql::binder::plan_width(right));
    let of = |i: usize, op: &crate::sql::func::FuncDef| match &list {
        Some(l) => l.get(i).cloned(),
        None => op.args.get(1).map(|t| Expr::Col(i, t.clone())),
    };
    let tests = s.left.iter().zip(&s.ops).enumerate().map(|(i, (l, op))| {
        let r = of(i, op)?.shift_cols(nleft as isize);
        Some(Expr::Call(op.clone(), vec![l.clone(), r], crate::types::DataType::Bool))
    });
    let cond = Expr::And(tests.collect::<Option<_>>()?);
    Some(crate::sql::binder::optimize::join(&ctx.catalog(), crate::sql::plan::JoinKind::Semi, left, right.clone(), Some(cond), Vec::new(), nleft, nright))
}

/// `p` without the conditions of its level that are volatile, or have a sub-select run for each row that is. `pairs`: with the sub-selects that
/// are joins, whose rows are looked for (`Pairing`), and without the volatile values it gives.
fn steady(p: &Plan, pairs: bool) -> Plan {
    let volatile = |e: &Expr| {
        if pairs && matches!(e, Expr::Subquery(s) if joined_with_rows(s)) {
            return false;
        }
        // (The value of one that is run once is the statement's.)
        let mut each = false;
        e.walk(&mut |x| each = each || matches!(x, Expr::Subquery(s) if s.func.is_none() && !s.params.is_empty() && crate::sql::paths::plan_volatile_deep(&s.plan)));
        each || e.is_volatile() || {
            let mut call = false;
            e.walk(&mut |x| call = call || matches!(x, Expr::Subquery(s) if s.func == Some('v')));
            call
        }
    };
    let rest = |e: &Expr| {
        let mut parts = Vec::new();
        crate::sql::binder::optimize::conjuncts(e.clone(), &mut parts);
        parts.retain(|e| !volatile(e));
        match parts.len() {
            0 => None,
            1 => parts.pop(),
            _ => Some(Expr::And(parts)),
        }
    };
    let mut p = p.clone();
    match &mut p {
        // (A function's call is the node it is.)
        Plan::Join { meta, .. } if meta.from_call.is_some() => return p,
        Plan::FunctionScan { .. } | Plan::PlCall { .. } | Plan::Barrier { .. } => return p,
        Plan::Scan(s) => s.filter = s.filter.as_ref().and_then(rest),
        Plan::Filter { pred, .. } => *pred = rest(pred).unwrap_or(Expr::Const(Value::Bool(true), crate::types::DataType::Bool)),
        Plan::Join { cond, .. } => *cond = cond.as_ref().and_then(rest),
        Plan::Project { exprs, .. } if pairs => {
            for e in exprs.iter_mut().filter(|e| crate::sql::paths::expr_volatile_deep(e)) {
                *e = Expr::Const(Value::Null, e.ty());
            }
        }
        _ => {}
    }
    for c in crate::sql::explain::plan_inputs_mut(&mut p) {
        // (Not made another where nothing in it changes: a call's rows are kept by the call, a WITH's by its id.)
        *c = Arc::new(steady(c, pairs));
    }
    p
}

/// EvalPlanQual for SELECT ... FOR UPDATE / SHARE: the level's plan run again with `tests`, one for each table with a row
/// mark, beside the same rows of its other sources (`copies`, in `row`); its semi joins with the rows they had found.
pub fn relocked(plan: &Arc<Plan>, copies: &crate::sql::paths::Copies, row: &Row, tests: Vec<Test>, ctx: &ExecCtx) -> Result<Option<Row>> {
    ctx.begin_recheck();
    ctx.in_recheck(|| relocked_now(plan, copies, row, tests, ctx))
}

fn relocked_now(plan: &Arc<Plan>, copies: &crate::sql::paths::Copies, row: &Row, tests: Vec<Test>, ctx: &ExecCtx) -> Result<Option<Row>> {
    let read: Vec<Test> = tests.iter().map(|t| match t {
        Test::Row(k, _) => Test::Row(k.clone(), None),
        t => t.clone(),
    }).collect();
    let found = crate::sql::paths::pulled_up(plan) && !crate::sql::paths::locks_rows(plan);
    if let Some((joined, marks)) = found.then(|| crate::sql::paths::with_rows(plan)).flatten() {
        let col = |r: &Row, c: usize| marks.column(c).map_or(Value::Null, |k| r[k].clone());
        // (Which rows it was joined with: by those the statement has, functions' too, and without the conditions that are volatile. Several may
        // have given this row then, and the conditions tell.)
        let all = asks_volatile(plan);
        let mut rows = Vec::new();
        let was = Arc::new(steady(&joined, false));
        ctx.as_statement(|| ctx.again(|| run(&was, marks.tests(&read, |_| Test::Reads), ctx, |r| {
            if (0..row.len()).all(|c| col(r, c) == row[c]) {
                rows.push(r.clone());
            }
            Ok(!all && !rows.is_empty())
        })))?;
        let beside = |r: &Row, tests: &[Test]| {
            let pinned = Arc::new(crate::sql::paths::pinned(&joined, &marks.copies, r));
            run(&pinned, marks.tests(tests, |col| Test::of(&r[col])), ctx, |_| Ok(true))
        };
        // (None: a volatile column, which has another value now.)
        if let Some(was) = the_one(&rows, |r| given(&marks, r, ctx), |r| ctx.as_statement(|| ctx.again(|| Ok(beside(r, &read)?.is_some()))))? {
            let pinned = Arc::new(crate::sql::paths::pinned(&joined, &marks.copies, was));
            let tests = [&read, &tests].map(|t| marks.tests(t, |col| Test::of(&was[col])));
            return Ok(with_pairs(&pinned, tests, ctx)?.map(|r| (0..row.len()).map(|c| col(&r, c)).collect()));
        }
    }
    with_pairs(&Arc::new(crate::sql::paths::pinned(plan, copies, row)), [read, tests], ctx)
}

/// `plan` run with `tests`, the versions read and then the newest, its joined sub-selects each with the row it had for the first (`Pairing`).
fn with_pairs(plan: &Arc<Plan>, [read, tests]: [Vec<Test>; 2], ctx: &ExecCtx) -> Result<Option<Row>> {
    fn any(p: &Plan) -> bool {
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(p, &mut exprs);
        let mut had = false;
        exprs.iter().for_each(|e| e.walk(&mut |x| had = had || matches!(x, Expr::Subquery(s) if joined_with_rows(s))));
        had || crate::sql::explain::plan_inputs(p).into_iter().any(|c| any(c))
    }
    if !any(plan) {
        return run(plan, tests, ctx, |_| Ok(true));
    }
    let outer = ctx.subplans().pairing.replace(Pairing { choosing: true, ..Default::default() });
    let r = run(&Arc::new(steady(plan, true)), read, ctx, |_| Ok(true)).and_then(|_| {
        if let Some(p) = ctx.subplans().pairing.as_mut() {
            p.choosing = false;
        }
        run(plan, tests, ctx, |_| Ok(true))
    });
    ctx.subplans().pairing = outer;
    r
}
