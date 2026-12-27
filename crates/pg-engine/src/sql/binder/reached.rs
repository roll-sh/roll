//! Which of the functions the user may not run a finished plan still calls: ExecInitFunc asks for EXECUTE on those, not on
//! what planning took away (a branch that is never reached, a strict call over NULL, a WITH query nobody reads).
//!
//! Only calls that were refused as they were bound (`Binder::refused`) are looked for, and of them only those that run in no
//! other way than as a `PlCall`, by which they ask themselves, so that one missed here is asked for as it runs. What the engine
//! has code for, and any operator's function, is asked for whatever this finds (`Binder::note_refused`).

use crate::sql::expr::{DomainCoerce, Expr, SubqueryKind};
use crate::sql::nodeexprs::{Held, each_expr};
use crate::sql::plan::{MergeCmd, Plan, RlsCheck, TableRules};
use std::collections::HashSet;

/// The refused functions `plan` calls.
pub(super) fn refused_in(plan: &Plan) -> HashSet<u32> {
    let mut r = Reached::default();
    r.plan(plan);
    r.funcs
}

/// The refused functions `exprs` call.
pub(super) fn refused_by(exprs: &[Expr]) -> HashSet<u32> {
    let mut r = Reached::default();
    exprs.iter().for_each(|e| r.expr(e));
    r.funcs
}

#[derive(Default)]
struct Reached {
    funcs: HashSet<u32>,
    /// The WITH queries read so far.
    read: HashSet<usize>,
}

impl Reached {
    fn plan(&mut self, p: &Plan) {
        if crate::stack::check().is_err() {
            return;
        }
        // (A clause that became a join's or an index's key is there as it was written only. Not of a level that is known
        // to have no rows.)
        let held = if matches!(p, Plan::Empty { .. }) { Held::Run } else { Held::All };
        each_expr(p, held, &mut |e| self.expr(e));
        match p {
            Plan::CteScan { id, .. } => {
                self.read.insert(*id);
            }
            // (The body first, and each query before those it may read: they come before it.)
            Plan::With { ctes, body, .. } => {
                self.plan(body);
                for (id, c) in ctes.iter().rev() {
                    if self.read.contains(id) || writes(c) {
                        self.plan(c);
                    }
                }
                return;
            }
            // (A function's own statement asks for itself.)
            Plan::Context { perms: Some(_), .. } => return,
            Plan::PlCall { func, refused: Some(None), .. } => {
                self.funcs.insert(func.oid);
            }
            Plan::Insert(i) => self.rules(&i.rules),
            Plan::Update(u) => {
                self.rules(&u.rules);
                u.members.iter().for_each(|m| self.rules(&m.rules));
            }
            Plan::Merge(m) => {
                self.rules(&m.rules);
                m.members.iter().for_each(|x| self.rules(&x.rules));
                for a in &m.actions {
                    match &a.cmd {
                        MergeCmd::Update { rls_existing, rls_new, .. } => self.checks(rls_existing.iter().chain(rls_new)),
                        MergeCmd::Delete { rls_existing } => self.checks(rls_existing),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        for c in crate::sql::explain::plan_children(p) {
            self.plan(c);
        }
    }

    fn rules(&mut self, r: &TableRules) {
        self.checks(&r.rls_checks);
        r.view_checks.iter().for_each(|(_, e)| self.expr(e));
    }

    fn checks<'c>(&mut self, checks: impl IntoIterator<Item = &'c RlsCheck>) {
        checks.into_iter().for_each(|c| self.expr(&c.expr));
    }

    fn expr(&mut self, e: &Expr) {
        e.walk(&mut |x| {
            match x {
                Expr::CoerceToDomain(_, d) => self.domain(d),
                Expr::Subquery(s) => {
                    if let Some(c) = s.call.as_ref().filter(|c| c.refused.is_some()) {
                        self.funcs.insert(c.def.oid);
                    }
                    // (An EXISTS has no use for its rows' values: simplify_EXISTS_query.)
                    match (&*s.plan, s.kind) {
                        (Plan::Project { input, .. }, SubqueryKind::Exists) => self.plan(input),
                        (p, _) => self.plan(p),
                    }
                }
                _ => {}
            }
        });
    }

    fn domain(&mut self, d: &DomainCoerce) {
        self.funcs.extend(d.calls.iter().flat_map(|c| c.iter()));
        d.base.iter().for_each(|b| self.domain(b));
        d.fields.iter().for_each(|(_, f)| self.domain(f));
    }
}

fn writes(p: &Plan) -> bool {
    matches!(p, Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_)) || crate::sql::explain::plan_children(p).into_iter().any(|c| writes(c))
}
