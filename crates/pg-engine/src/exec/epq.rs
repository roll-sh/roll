//! EvalPlanQual: what a statement does with a row that another transaction changed while the statement waited for its
//! lock (READ COMMITTED). The row's newest version is put beside the same rows of the other tables, and everything the
//! statement asked of the pair is asked again: UPDATE and DELETE (`Recheck`), MERGE (`put_newer`), SELECT ... FOR
//! UPDATE / SHARE (`relocked`). A foreign key's actions, of one table each, take theirs from `scan::lock_current`.

use super::{ExecCtx, Row};
use crate::catalog::Table;
use crate::error::Result;
use crate::sql::expr::{Expr, Subquery, SubqueryKind, eval, eval_bool};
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
        let read = self.asked.quals.iter().any(finds).then(|| src.clone());
        let fresh = put_newer(src, 0, self.sys, target, bytes, ctx)?;
        for q in &self.asked.secure {
            if !eval_bool(q, src, ctx)? {
                return Ok(None);
            }
        }
        for q in &self.asked.quals {
            if !holds(q, src, ctx)? {
                return Ok(None);
            }
        }
        // (A TID scan's condition, on the new version's TID.)
        if let Some(tid) = super::scan::stored_tid(bytes)
            && super::scan::tid_recheck(self.source, target.0.oid, tid, ctx)? == Some(false)
        {
            return Ok(None);
        }
        if let Some(read) = read {
            for q in &self.asked.quals {
                if !found_again(q, &read, src, ctx)? {
                    return Ok(None);
                }
            }
        }
        Ok(Some(fresh))
    }
}

/// Whether condition `q` has a sub-select that pull_up_sublinks makes a join (`found_again`).
pub fn finds(q: &Expr) -> bool {
    match q {
        Expr::And(all) => all.iter().any(finds),
        Expr::Subquery(s) => found_by(s).is_some(),
        _ => false,
    }
}

/// The sub-select of a top-level EXISTS or IN / ANY that PostgreSQL makes a semi join, whose rows it joins; None for one
/// that stays a sub-select, run again for the new version (convert_EXISTS_sublink_to_join, convert_ANY_sublink_to_join).
fn found_by(s: &Subquery) -> Option<&Arc<Plan>> {
    if s.func.is_some() || s.held {
        return None;
    }
    let reads = |e: &[Expr]| e.iter().any(|e| !e.columns().is_empty());
    if s.kind == SubqueryKind::Any {
        // (A list of values is `= ANY (ARRAY[...])`, or `=`: no sub-select at all.)
        let mut p = &s.plan;
        while let Plan::Project { input, .. } = &**p {
            p = input;
        }
        if matches!(**p, Plan::Values { ncols: 1, .. }) && s.params.is_empty() {
            return None;
        }
        return (reads(&s.left) && !s.left.iter().any(crate::sql::paths::expr_volatile_deep)).then_some(&s.plan);
    }
    if s.kind != SubqueryKind::Exists || !reads(&s.params) {
        return None;
    }
    // (simplify_EXISTS_query: the select list, DISTINCT, ORDER BY and a LIMIT don't matter.)
    let mut p = &s.plan;
    while let Plan::Project { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, offset: None, .. } = &**p {
        p = input;
    }
    let simple = simple(p) && matches!(**p, Plan::Scan(_) | Plan::Filter { .. } | Plan::Join { .. } | Plan::Append { .. } | Plan::Barrier { .. } | Plan::Values { .. } | Plan::FunctionScan { .. });
    (simple && !crate::sql::paths::plan_volatile_deep(p) && !crate::sql::paths::locks_rows(p)).then_some(p)
}

/// is_simple_subquery: whether a sub-select's own query is pulled up, its tables and conditions the statement's. Of any other the
/// statement has a row alone (ROW_MARK_COPY), and what is in it isn't asked again.
fn simple(p: &Plan) -> bool {
    match p {
        // (A MIN / MAX over an index, planned as a sub-select of a query without FROM: an aggregate.)
        Plan::Project { input, exprs } => {
            let made = |e: &Expr| {
                let mut found = false;
                e.walk(&mut |x| found |= matches!(x, Expr::Subquery(s) if s.id >= crate::sql::paths::PLANNER_SUBQUERY_BASE));
                found
            };
            !exprs.iter().any(crate::sql::paths::expr_volatile_deep) && !(matches!(**input, Plan::One) && exprs.iter().any(made)) && simple(input)
        }
        Plan::Filter { input, .. } => simple(input),
        Plan::Scan(s) => s.limit.is_none() && s.mark.is_none(),
        Plan::SetOp { kind, all, .. } => *all && *kind == crate::sql::plan::SetOpKind::Union,
        Plan::Distinct { .. } | Plan::Limit { .. } | Plan::Sort { .. } | Plan::Agg { .. } | Plan::Window { .. } | Plan::With { .. } | Plan::ProjectSet { .. } | Plan::LockRows { .. } => false,
        _ => true,
    }
}

/// Whether the join `q` was made has a copy of a row of the sub-select (`simple`): not run again, but the row found again
/// (`found_again`).
fn copied(q: &Expr) -> bool {
    matches!(q, Expr::Subquery(s) if s.kind == SubqueryKind::Any && found_by(s).is_some_and(|p| !simple(p) || crate::sql::binder::outer_join_reads(p)))
}

/// Whether `q`, a condition of the statement or of a MERGE's join, holds for `now`, but for its parts that `found_again` answers alone.
pub fn holds(q: &Expr, now: &Row, ctx: &ExecCtx) -> Result<bool> {
    match q {
        Expr::And(all) => all.iter().try_fold(true, |held, q| Ok(held && holds(q, now, ctx)?)),
        q => Ok(copied(q) || eval_bool(q, now, ctx)?),
    }
}

/// An EXISTS or IN of `q` that PostgreSQL makes a join has found a row for the version `read`, and it is that row which
/// the new version, `now`, is checked beside: that there is another for it doesn't count. (Whether there is one at all
/// is asked before, `holds`, but where the row is a copy.)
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
    // (The same version, for all that it reads: the row it found is there.)
    if q.columns().iter().all(|&c| read[c] == now[c]) {
        return Ok(true);
    }
    let values = |es: &[Expr], row: &Row| es.iter().map(|e| eval(e, row, ctx)).collect::<Result<Row>>();
    let left = (values(&s.left, read)?, values(&s.left, now)?);
    // (The copy was equal to these values, and is.)
    if copied(q) && s.ops.iter().all(|o| o.name == "=") && left.0.iter().zip(&left.1).all(|(a, b)| a.same_image(b)) {
        return Ok(true);
    }
    // Which row it was is found again from the version read; not where that would lock rows, or may find another. (What
    // an `=` had found isn't what it finds now.)
    if crate::sql::paths::plan_volatile_deep(plan) || crate::sql::paths::locks_rows(plan) {
        return Ok(false);
    }
    let framed = |row: &Row, f: &mut dyn FnMut() -> Result<Option<Row>>| match s.params.is_empty() {
        true => f(),
        false => ctx.with_outer(Rc::new(values(&s.params, row)?), f),
    };
    if copied(q) {
        let mut found = framed(read, &mut || run(plan, Vec::new(), ctx, |r| Ok(ctx.any_row(s, &left.0, r)? == Some(true))))?;
        return found.take().map_or(Ok(false), |r| Ok(ctx.any_row(s, &left.1, &r)? == Some(true)));
    }
    let Some((plan, marks)) = crate::sql::paths::with_rows(plan) else { return Ok(false) };
    let plan = Arc::new(plan);
    let holds = |left: &Row, r: &Row| {
        let right: Row = (0..left.len()).map(|c| marks.column(c).map_or(Value::Null, |k| r[k].clone())).collect();
        Ok(s.kind != SubqueryKind::Any || ctx.any_row(s, left, &right)? == Some(true))
    };
    let Some(found) = framed(read, &mut || run(&plan, marks.tests(&[], |_| Test::Reads), ctx, |r| holds(&left.0, r)))? else { return Ok(false) };
    let pinned = Arc::new(crate::sql::paths::pinned(&plan, &marks.copies, &found));
    Ok(framed(now, &mut || run(&pinned, marks.tests(&[], |col| Test::of(&found[col])), ctx, |r| holds(&left.1, r)))?.is_some())
}

/// EvalPlanQual for SELECT ... FOR UPDATE / SHARE: the level's plan run again with `tests`, one for each table with a row
/// mark, beside the same rows of its other sources (`copies`, in `row`); its semi joins with the rows they had found.
pub fn relocked(plan: &Arc<Plan>, copies: &crate::sql::paths::Copies, row: &Row, tests: Vec<Test>, ctx: &ExecCtx) -> Result<Option<Row>> {
    let found = crate::sql::paths::pulled_up(plan) && !crate::sql::paths::plan_volatile_deep(plan) && !crate::sql::paths::locks_rows(plan);
    let Some((joined, marks)) = found.then(|| crate::sql::paths::with_rows(plan)).flatten() else {
        return run(&Arc::new(crate::sql::paths::pinned(plan, copies, row)), tests, ctx, |_| Ok(true));
    };
    let joined = Arc::new(joined);
    let col = |r: &Row, c: usize| marks.column(c).map_or(Value::Null, |k| r[k].clone());
    let read: Vec<Test> = tests.iter().map(|t| match t {
        Test::Row(k, _) => Test::Row(k.clone(), None),
        t => t.clone(),
    }).collect();
    let same = |r: &Row| Ok((0..row.len()).all(|c| col(r, c) == row[c]));
    let Some(found) = run(&joined, marks.tests(&read, |_| Test::Reads), ctx, same)? else { return Ok(None) };
    let pinned = Arc::new(crate::sql::paths::pinned(&joined, &marks.copies, &found));
    let now = run(&pinned, marks.tests(&tests, |col| Test::of(&found[col])), ctx, |_| Ok(true))?;
    Ok(now.map(|r| (0..row.len()).map(|c| col(&r, c)).collect()))
}
