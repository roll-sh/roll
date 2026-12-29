//! A finished plan looked through before any of it runs.

use crate::error::Result;
use crate::exec::ExecCtx;
use crate::sql::expr::Expr;
use crate::sql::nodeexprs::{Held, each_expr};
use crate::sql::plan::Plan;
use std::collections::HashSet;
use std::sync::Arc;

#[cfg(test)]
#[path = "vet_tests.rs"]
mod tests;

/// Whether each scan of `plan` under row security asks its policies' conditions, and no other one ahead of them
/// (`optimize::check_security_order`). The planner keeps to it. Were it to fail, a row that a policy hides would show, by an
/// error or by what a function does with it, and nothing would tell: so the statement fails, before it reads a row.
///
/// Every part a run may take is looked at: a WITH query, a sub-select wherever it is written, what a DML statement reads and
/// checks, and the other trees of a join (`explain::run_plan` puts one in the plan's place). It doesn't matter whether this
/// run comes to it.
pub(crate) fn vet(plan: &Plan, ctx: &ExecCtx) -> Result<()> {
    Vet {
        ctx,
        seen: HashSet::new(),
        #[cfg(test)]
        other_tree: false,
    }
    .plan(plan)
}

struct Vet<'a, 'c> {
    ctx: &'a ExecCtx<'c>,
    /// The sub-selects looked at: one is in a scan's filter and in its index's conditions, or in two trees of a join.
    seen: HashSet<*const Plan>,
    /// In a join's other tree.
    #[cfg(test)]
    other_tree: bool,
}

impl Vet<'_, '_> {
    fn plan(&mut self, p: &Plan) -> Result<()> {
        crate::stack::grow(|| self.node(p))
    }

    fn node(&mut self, p: &Plan) -> Result<()> {
        if let Plan::Scan(s) = p
            && s.secured.is_some()
        {
            #[cfg(test)]
            let s = &tests::fault(s, self.other_tree);
            crate::sql::binder::optimize::check_security_order(&self.ctx.catalog(), s)?;
        }
        let mut subs: Vec<Arc<Plan>> = Vec::new();
        each_expr(p, Held::Run, &mut |e| {
            e.walk(&mut |x| {
                if let Expr::Subquery(s) = x {
                    subs.push(s.plan.clone());
                }
            })
        });
        for s in subs {
            if self.seen.insert(Arc::as_ptr(&s)) {
                self.plan(&s)?;
            }
        }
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
