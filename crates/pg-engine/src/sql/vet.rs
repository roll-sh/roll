//! A finished plan looked through before any of it runs, and each scan again as it is opened.
//!
//! Whether a scan under row security asks its policies' conditions, and no other one ahead of them
//! (`optimize::check_security_order`). The planner keeps to it. Were it to fail, a row that a policy hides would show, by an
//! error or by what a function does with it, and nothing would tell.
//!
//! - `vet`: of every scan a plan has, wherever it is, before the statement does anything. Whoever makes a plan to be run
//!   asks it: a statement, a function's or a call's own, an expression bound by itself (`exprs`), a partition's rules that
//!   weren't there when the statement was bound (`rules`).
//! - `scanned`: the scan at hand, as a run opens it, once a plan. What reads a table without opening its scan comes by
//!   `opened`, from the node above it. Nothing is read past these two, whoever made the plan. In a build with debug
//!   assertions a scan that no `vet` has seen fails there: that is how a place that forgot to ask shows.

use crate::error::Result;
use crate::exec::ExecCtx;
use crate::sql::expr::{DomainCoerce, Expr};
use crate::sql::nodeexprs::{Held, each_expr};
use crate::sql::plan::{
    Policed, AggCall, Asked, BoundIndex, BoundTrigger, ConflictAction, DeleteMember, DeletePlan, InsertPlan, LeafExtra, MergeAction, MergeCmd, MergeMember, MergePlan,
    OnConflict, PartLeaf, PartRouting, Plan, RlsCheck, ScanPlan, SrfCall, TableRules, UpdateMember, UpdatePlan, UserAgg,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

#[cfg(test)]
#[path = "vet_tests.rs"]
pub(crate) mod tests;

/// Every scan of `plan`: the statement fails, before it reads a row, for one that may show what a policy hides.
///
/// Every part a run may take is looked at: a WITH query, a sub-select wherever it is written, a function's body, what a DML
/// statement reads and checks, and the other trees of a join (`explain::run_plan` puts one in the plan's place). It doesn't
/// matter whether this run comes to it.
pub(crate) fn vet(plan: &Plan, ctx: &ExecCtx) -> Result<()> {
    Vet::new(ctx).plan(plan)
}

/// `vet` of the plans in expressions that are evaluated by themselves.
pub(crate) fn exprs<'e>(l: impl IntoIterator<Item = &'e Expr>, ctx: &ExecCtx) -> Result<()> {
    let mut v = Vet::new(ctx);
    l.into_iter().try_for_each(|e| v.expr(e))
}

/// `vet` of what a table's rows are checked by, where it is bound as they come.
pub(crate) fn rules(r: &TableRules, ctx: &ExecCtx) -> Result<()> {
    let mut v = Vet::new(ctx);
    let mut held = Vec::new();
    table_rules(r, &mut held);
    held.into_iter().try_for_each(|e| v.expr(e))
}

/// The tables node `p` reads by itself, their scans not opened: a join by the index of its inner side, an aggregate by the
/// blocks of its input.
pub(crate) fn opened(p: &Plan, ctx: &ExecCtx) -> Result<()> {
    let below = |c: &Arc<Plan>| {
        let mut c = &**c;
        loop {
            match c {
                Plan::Scan(s) => return scanned(s, ctx),
                Plan::Project { input, .. } | Plan::Filter { input, .. } => c = input,
                _ => return Ok(()),
            }
        }
    };
    match p {
        Plan::Join { left, right, .. } => {
            below(left)?;
            below(right)
        }
        Plan::Agg { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } | Plan::Limit { input, .. } | Plan::Window { input, .. } => below(input),
        _ => Ok(()),
    }
}

/// Scan `s`, which a run is about to read.
#[inline]
pub(crate) fn scanned(s: &ScanPlan, ctx: &ExecCtx) -> Result<()> {
    if s.policed == Policed::Free && s.secured.is_none() || s.vetted.sound.load(Relaxed) {
        return Ok(());
    }
    scanned_first(s, ctx)
}

/// Scan `s` asks its policies' conditions, before the others, and it is known that it has all of them.
/// `runs`: it is about to be read, not only planned. (The same in every build: what only one with assertions refuses, no test of
/// it shows the others letting by.)
fn asks_its_policies(s: &ScanPlan, runs: bool, ctx: &ExecCtx) -> Result<()> {
    // (Without its list it looks like one of a table without policies.)
    let known = match s.policed {
        Policed::Listed => crate::sql::binder::optimize::has_conditions(s),
        Policed::Free => true,
        Policed::Analyzed => !runs,
        Policed::Unasked => false,
    };
    if !known {
        return Err(crate::error::internal(format!("a scan of {} doesn't know its row security", s.table.name)));
    }
    if s.secured.is_some() { crate::sql::binder::optimize::check_security_order(&ctx.catalog(), s) } else { Ok(()) }
}

#[cold]
fn scanned_first(s: &ScanPlan, ctx: &ExecCtx) -> Result<()> {
    #[cfg(debug_assertions)]
    if s.secured.is_some() && !s.vetted.seen.load(Relaxed) {
        return Err(crate::error::internal(format!("a scan of {} under row security runs that wasn't looked at before", s.table.name)));
    }
    #[cfg(not(test))]
    asks_its_policies(s, true, ctx)?;
    #[cfg(test)]
    asks_its_policies(&tests::fault_as_opened(s), true, ctx)?;
    s.vetted.sound.store(true, Relaxed);
    Ok(())
}

struct Vet<'a, 'c> {
    ctx: &'a ExecCtx<'c>,
    /// The sub-selects looked at: one is in a scan's filter and in its index's conditions, or in two trees of a join.
    seen: HashSet<*const Plan>,
    /// In a join's other tree.
    #[cfg(test)]
    other_tree: bool,
}

impl<'a, 'c> Vet<'a, 'c> {
    fn new(ctx: &'a ExecCtx<'c>) -> Self {
        Vet {
            ctx,
            seen: HashSet::new(),
            #[cfg(test)]
            other_tree: false,
        }
    }

    fn plan(&mut self, p: &Plan) -> Result<()> {
        crate::stack::grow(|| self.node(p))
    }

    fn below(&mut self, p: &Arc<Plan>) -> Result<()> {
        if self.seen.insert(Arc::as_ptr(p)) { self.plan(p) } else { Ok(()) }
    }

    /// The plans in expression `e`.
    fn expr(&mut self, e: &Expr) -> Result<()> {
        let mut plans = Vec::new();
        plans_in(e, &mut plans);
        plans.iter().try_for_each(|p| self.below(p))
    }

    fn node(&mut self, p: &Plan) -> Result<()> {
        if let Plan::Scan(s) = p {
            s.vetted.seen.store(true, Relaxed);
            #[cfg(test)]
            let s = &tests::fault(s, self.other_tree);
            asks_its_policies(s, false, self.ctx)?;
        }
        let mut plans: Vec<Arc<Plan>> = Vec::new();
        each_expr(p, Held::Run, &mut |e| plans_in(e, &mut plans));
        let mut held = Vec::new();
        written(p, &mut held);
        held.into_iter().for_each(|e| plans_in(e, &mut plans));
        if let Plan::ProjectSet { srfs: calls, .. } | Plan::FunctionScan { calls, .. } = p {
            for SrfCall { func: _, args: _, ty: _, ncols: _, body, domains: _ } in calls {
                plans.extend(body.iter().cloned());
            }
        }
        plans.iter().try_for_each(|p| self.below(p))?;
        if let Plan::Join { meta, .. } = p {
            for alt in [&meta.fdw_alt, &meta.par_alt, &meta.ord_alt, &meta.ord_alt_start] {
                if let Some(a) = &alt.0 {
                    #[cfg(test)]
                    let around = std::mem::replace(&mut self.other_tree, true);
                    self.plan(a)?;
                    #[cfg(test)]
                    {
                        self.other_tree = around;
                    }
                }
            }
        }
        crate::sql::explain::plan_children(p).into_iter().try_for_each(|c| self.plan(c))
    }
}

/// The plans of `e`'s sub-selects and of the functions it calls, a domain's checks with them.
fn plans_in(e: &Expr, out: &mut Vec<Arc<Plan>>) {
    e.walk(&mut |x| match x {
        Expr::Subquery(s) => out.push(s.plan.clone()),
        Expr::CoerceToDomain(_, d) => domain(d, &mut |c| plans_in(c, out)),
        _ => {}
    });
}

fn domain<'p>(d: &'p DomainCoerce, f: &mut dyn FnMut(&'p Expr)) {
    d.checks.iter().for_each(|(_, c)| f(c));
    d.base.iter().for_each(|b| domain(b, f));
    d.fields.iter().for_each(|(_, b)| domain(b, f));
}

// What a node evaluates that `each_expr` leaves out, since EXPLAIN and the planner have no part in it: what is written is
// checked by it. Every field is named: a new one has to be placed here before it compiles.

fn written<'p>(p: &'p Plan, out: &mut Vec<&'p Expr>) {
    match p {
        Plan::Insert(i) => {
            let InsertPlan {
                rules, source: _, target: _, values_domains_first: _, on_conflict, returning: _, old_new: _, overriding_system: _, overriding_user: _, sys: _, route, copy: _,
                alias: _,
            } = &**i;
            table_rules(rules, out);
            if let Some(OnConflict { arbiters: _, action: ConflictAction::Update { sets: _, filter: _, rls_existing, rls_new } }) = on_conflict {
                checks(rls_existing, out);
                checks(rls_new, out);
            }
            routing(route, out);
        }
        Plan::Update(u) => {
            let UpdatePlan { rules, source: _, sets: _, returning: _, old_new: _, recheck, sys: _, route, inh: _, members, alias: _ } = &**u;
            table_rules(rules, out);
            asked(recheck, out);
            routing(route, out);
            for UpdateMember { rules, sets, map: _ } in members {
                table_rules(rules, out);
                out.extend(sets.iter().map(|(_, e)| e));
            }
        }
        Plan::Delete(d) => {
            let DeletePlan {
                table: _, triggers, source: _, returning: _, old_new: _, recheck, indexes, view: _, sys: _, inh: _, members, alias: _,
            } = &**d;
            fired(triggers, out);
            asked(recheck, out);
            indexed(indexes, out);
            for DeleteMember { table: _, triggers, indexes, map: _ } in members {
                fired(triggers, out);
                indexed(indexes, out);
            }
        }
        Plan::Merge(m) => {
            let MergePlan {
                rules, source: _, target: _, source_flag: _, actions, join_cond, visible, returning: _, old_new: _, sys: _, members, route, alias: _,
            } = &**m;
            table_rules(rules, out);
            for MergeAction { when: _, cond: _, cmd } in actions {
                command(cmd, out);
            }
            out.extend(join_cond.iter().chain(visible));
            for MergeMember { rules, cmds, map: _, update_cols: _ } in members {
                table_rules(rules, out);
                cmds.iter().for_each(|c| command(c, out));
            }
            routing(route, out);
        }
        Plan::Agg { aggs, .. } => {
            for AggCall { def: _, args: _, distinct: _, filter: _, order_by: _, direct: _, ty: _, arg_types: _, cmp: _, json_ctor: _, user } in aggs {
                user.iter().for_each(|u| aggregate(u, out));
            }
        }
        _ => {}
    }
}

fn aggregate<'p>(u: &'p UserAgg, out: &mut Vec<&'p Expr>) {
    let UserAgg {
        trans, trans_strict: _, final_, final_strict: _, init, moving, inverse, combine, internal: _, trans_fn: _, trans_cost: _, final_cost: _,
    } = u;
    out.push(trans);
    out.extend(final_.iter().chain(init).chain(inverse.iter().chain(combine).map(|(e, _)| e)));
    moving.iter().for_each(|m| aggregate(m, out));
}

fn command<'p>(c: &'p MergeCmd, out: &mut Vec<&'p Expr>) {
    match c {
        MergeCmd::Update { sets, rls_existing, rls_new } => {
            out.extend(sets.iter().map(|(_, e)| e));
            checks(rls_existing, out);
            checks(rls_new, out);
        }
        MergeCmd::Delete { rls_existing } => checks(rls_existing, out),
        MergeCmd::Insert { target: _, values, rls_new } => {
            out.extend(values);
            checks(rls_new, out);
        }
        MergeCmd::Nothing => {}
    }
}

fn checks<'p>(l: &'p [RlsCheck], out: &mut Vec<&'p Expr>) {
    out.extend(l.iter().map(|RlsCheck { policy: _, table: _, expr, conflict: _ }| expr));
}

fn asked<'p>(a: &'p Asked, out: &mut Vec<&'p Expr>) {
    let Asked { secure, quals } = a;
    out.extend(secure.iter().chain(quals));
}

fn fired<'p>(l: &'p [BoundTrigger], out: &mut Vec<&'p Expr>) {
    out.extend(l.iter().filter_map(|BoundTrigger { trig: _, func: _, when, ri: _ }| when.as_ref()));
}

fn indexed<'p>(l: &'p [BoundIndex], out: &mut Vec<&'p Expr>) {
    for BoundIndex { index: _, keys, predicate, constraint: _, colls: _, by_class: _, col_list: _, as_owner: _ } in l {
        out.extend(keys.iter().chain(predicate));
    }
}

fn routing<'p>(r: &'p Option<Arc<PartRouting>>, out: &mut Vec<&'p Expr>) {
    if let Some(r) = r {
        for PartLeaf { rules, check: _, map: _ } in r.planned() {
            table_rules(rules, out);
        }
        let LeafExtra { view_checks, generated_domains: _ } = &r.extra;
        out.extend(view_checks.iter().map(|(_, e)| e));
    }
}

fn table_rules<'p>(r: &'p TableRules, out: &mut Vec<&'p Expr>) {
    // (Of an index not built yet, `unbuilt`, and of the partitions, `part_check`, no function of a user's is called with rows of
    // a table; what they call comes by `scanned`.)
    let TableRules {
        table: _, defaults, generated, checks: own, indexes, unbuilt: _, domain_checks, triggers, rls_checks, view: _, view_checks, part_check: _,
    } = r;
    out.extend(defaults.iter().chain(generated).flatten());
    out.extend(own.iter().chain(view_checks).map(|(_, e)| e));
    indexed(indexes, out);
    domain_checks.iter().flatten().for_each(|d| domain(d, &mut |e| out.push(e)));
    fired(triggers, out);
    checks(rls_checks, out);
}
