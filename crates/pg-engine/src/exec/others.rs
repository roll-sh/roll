//! Another session's temporary tables. PostgreSQL keeps their rows in that session's local buffers, and refuses whoever else comes to
//! read or write one (ReadBufferExtended, read_stream_begin_relation): not a statement that never gets that far. So a scan of one fails
//! at its first read here, and a row that is to go into one as it is stored, triggers and routing done (`dml::insert_prepared`).
//! (`perms::check` has refused what planning reads by then.)
//!
//! No node gets to see such a scan: a plan with one is opened as a copy in which the table is a foreign one, which has no rows of its own
//! to read in some shorter way, and `scan::open_scan` knows it.

use super::nodes::{gates_of, gating};
use super::{ExecCtx, Node, Row};
use crate::catalog::{ForeignTableDef, Table};
use crate::error::{Error, Result};
use crate::sql::binder::partition::{Known, pruned_at};
use crate::sql::expr::{Expr, eval, eval_bool};
use crate::sql::explain::{node_exprs, plan_children, plan_inputs_mut};
use crate::sql::plan::{Access, PartLevel, Plan, ScanPlan};
use crate::types::Value;
use std::sync::Arc;

/// Whether `t`'s rows are another session's alone. (A partitioned table has none.)
pub(crate) fn barred(t: &Table, ctx: &ExecCtx) -> bool {
    t.temporary && t.partkey.is_none() && ctx.sess.others_named.get() && ctx.with_catalog(|cat| ctx.sess.others_temp(cat, t.schema))
}

/// A plan of a context that is opened as a copy, that, and each node of it with the one it was made of (`Instr::made_of`).
pub struct Copied {
    plan: Arc<Plan>,
    copy: Arc<Plan>,
    made_of: Vec<(usize, usize)>,
}

/// `plan` as it is opened: itself (None), or a copy without the scans of others' temporary tables. (One copy for a context: what a plan's
/// nodes keep goes by where it is.)
pub(super) fn opened(plan: &Arc<Plan>, ctx: &ExecCtx) -> Option<Arc<Plan>> {
    if !ctx.sess.others_named.get() {
        return None;
    }
    let known = ctx.others.borrow().iter().position(|c| Arc::ptr_eq(&c.plan, plan));
    if known.is_none() {
        if !reads(plan, ctx) {
            return None;
        }
        let (mut copy, mut made_of) = (plan.clone(), Vec::new());
        replace(&mut copy, &mut made_of, ctx);
        ctx.others.borrow_mut().push(Copied { plan: plan.clone(), copy, made_of });
    }
    let all = ctx.others.borrow();
    let c = known.map_or_else(|| all.last(), |i| all.get(i))?;
    if let Some(i) = &*ctx.instr.borrow() {
        i.made_of.borrow_mut().extend(c.made_of.iter().copied());
    }
    Some(c.copy.clone())
}

/// A scan of another session's temporary table: its rows are refused, once the conditions that no row of it changes have let it begin
/// (a Result's One-Time Filter), and those on a partition's key ask for some of it (the only one, which no Append prunes).
pub(super) struct Refused {
    gates: Vec<Expr>,
    quals: Vec<Expr>,
    part: Option<Arc<Vec<PartLevel>>>,
    error: Option<Error>,
}

impl Refused {
    pub(super) fn of(s: &ScanPlan, error: Error) -> Refused {
        let gates = s.filter.as_ref().filter(|f| gating(f)).map(gates_of).unwrap_or_default();
        Refused { gates, quals: s.filter.iter().cloned().collect(), part: s.part.clone(), error: Some(error) }
    }
}

impl Node for Refused {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        for g in &self.gates {
            if !eval_bool(g, &[], ctx)? {
                return Ok(None);
            }
        }
        if let Some(levels) = &self.part
            && pruned_at(&self.quals, levels, Known::Exec, &mut |e| eval(e, &[], ctx))
        {
            return Ok(None);
        }
        self.error.take().map_or(Ok(None), Err)
    }
}

/// Whether `plan` scans another session's temporary table. (Not in a function's own statement, which is opened by itself.)
pub(super) fn reads(plan: &Plan, ctx: &ExecCtx) -> bool {
    match plan {
        Plan::Scan(s) if s.table.foreign.is_none() && barred(&s.table, ctx) => return true,
        Plan::Context { perms: Some(_), .. } => return false,
        _ => {}
    }
    let mut exprs = Vec::new();
    node_exprs(plan, &mut exprs);
    let mut found = false;
    for e in exprs {
        e.walk(&mut |x| {
            if let Expr::Subquery(s) = x {
                found = found || reads(&s.plan, ctx);
            }
        });
    }
    found || plan_children(plan).into_iter().any(|p| reads(p, ctx))
}

fn replace(plan: &mut Arc<Plan>, made_of: &mut Vec<(usize, usize)>, ctx: &ExecCtx) {
    if !reads(plan, ctx) {
        return;
    }
    let at = |p: &Arc<Plan>| {
        let scan = if let Plan::Scan(s) = &**p { Some(&**s as *const ScanPlan as usize) } else { None };
        (Arc::as_ptr(p) as usize, scan)
    };
    let was = at(plan);
    // (Always another one: the original is held as well.)
    Arc::make_mut(plan);
    let now = at(plan);
    made_of.extend(std::iter::once((now.0, was.0)).chain(now.1.zip(was.1)));
    let p = Arc::make_mut(plan);
    if let Plan::Scan(s) = p
        && barred(&s.table, ctx)
    {
        let foreign = Some(ForeignTableDef { server: 0, options: None, col_options: Vec::new() });
        s.table = Arc::new(Table { foreign, ..(*s.table).clone() });
        (s.index, s.access, s.pred_implied, s.reverse, s.limit) = (None, Access::Seq, None, false, None);
        // (Its bounds as a partition stay: it may be pruned yet, as the statement starts.)
        (s.sample, s.excl, s.secured) = (None, None, None);
        return;
    }
    crate::sql::nodeexprs::node_exprs_mut(p, &mut |e| {
        let was = std::mem::replace(e, Expr::Const(Value::Null, crate::types::DataType::Unknown));
        let now = was.transform(&mut |x| {
            Ok(match x {
                Expr::Subquery(mut s) => {
                    replace(&mut s.plan, made_of, ctx);
                    Expr::Subquery(s)
                }
                x => x,
            })
        });
        *e = now.expect("a sub-select's plan is replaced");
    });
    plan_inputs_mut(p).into_iter().for_each(|c| replace(c, made_of, ctx));
}
