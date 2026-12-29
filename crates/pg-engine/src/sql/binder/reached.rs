//! Which of the functions the user may not run a finished plan still calls: ExecInitFunc asks for EXECUTE on those, not on
//! what planning took away (a branch that is never reached, a strict call over NULL, a WITH query nobody reads).
//!
//! Only calls that were refused as they were bound (`Binder::refused`) are looked for, and of them only those that run in no
//! other way than as a `PlCall`, by which they ask themselves, so that one missed here is asked for as it runs. What the engine
//! has code for, and any operator's function, is asked for whatever this finds (`Binder::note_refused`).

use crate::catalog::Catalog;
use crate::sql::expr::{DomainCoerce, Expr, SubqueryKind};
use crate::sql::nodeexprs::{Held, each_expr};
use crate::sql::plan::{MergeCmd, Plan, RlsCheck, SetOpKind, TableRules};
use crate::types::DataType;
use std::collections::HashSet;

/// What `plan`, or `exprs` run by themselves, need of functions: the refused ones they call, and those that say which rows
/// are equal where rows are grouped (`Catalog::grouping_function`).
pub(super) fn needs(plan: Option<&Plan>, exprs: &[Expr], cat: &Catalog) -> (HashSet<u32>, Vec<u32>) {
    let mut r = Reached { cat, builtin_acls: cat.has_builtin_function_acls(), funcs: HashSet::new(), grouping: Vec::new(), read: HashSet::new() };
    plan.into_iter().for_each(|p| r.plan(p));
    exprs.iter().for_each(|e| r.expr(e));
    (r.funcs, r.grouping)
}

struct Reached<'a> {
    cat: &'a Catalog,
    builtin_acls: bool,
    funcs: HashSet<u32>,
    /// Asked for as such a node starts, whatever rows there are (ExecBuildGroupingEqual, ExecBuildParamSetEqual).
    grouping: Vec<u32>,
    /// The WITH queries read so far.
    read: HashSet<usize>,
}

/// The types of the columns of what a set operation reads.
fn types(p: &Plan) -> Vec<DataType> {
    match p {
        Plan::SetOp { left, .. } | Plan::Recursive { base: left, .. } => types(left),
        Plan::Append { inputs, .. } => inputs.iter().flat_map(|p| types(p)).collect(),
        Plan::With { body: input, .. } | Plan::Window { input, .. } => types(input),
        p => crate::sql::paths::analyzejoins::col_types(p),
    }
}

impl Reached<'_> {
    fn plan(&mut self, p: &Plan) {
        if crate::stack::check().is_err() {
            return;
        }
        // (A clause that became a join's or an index's key is there as it was written only. Not of a level that is known
        // to have no rows.)
        let held = if matches!(p, Plan::Empty { .. }) { Held::Run } else { Held::All };
        each_expr(p, held, &mut |e| self.expr(e));
        self.groups(p);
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

    /// The equality of what node `p` compares to know its rows' groups. (Not a constant key's: planning drops it.)
    fn groups(&mut self, p: &Plan) {
        match p {
            Plan::Agg { groups, .. } | Plan::Distinct { on: Some(groups), .. } => groups.iter().for_each(|g| self.key(g)),
            Plan::Distinct { input, on: None, .. } => match &**input {
                Plan::Project { exprs, .. } => exprs.iter().for_each(|e| self.key(e)),
                input => self.columns(input),
            },
            // (With a column that can't be hashed an INTERSECT or EXCEPT is sorted, and compares by the class's own function: nobody's
            // right is asked. Whether another one is hashed is a question of cost, which isn't in the plan: it is asked for.)
            Plan::SetOp { kind: SetOpKind::Intersect | SetOpKind::Except, left, .. }
                if types(left).iter().any(|t| *t != DataType::Unknown && !self.cat.type_hashable(t)) => {}
            Plan::SetOp { left, right, .. } => [left, right].iter().for_each(|p| self.columns(p)),
            Plan::Recursive { base, all: false, .. } => self.columns(base),
            Plan::Window { calls, .. } => calls.iter().flat_map(|c| c.key_exprs()).for_each(|e| self.key(e)),
            Plan::Join { meta, .. } => meta.memoize.iter().flat_map(|m| &m.keys).for_each(|e| self.key(e)),
            _ => {}
        }
    }

    fn key(&mut self, e: &Expr) {
        if !matches!(e, Expr::Const(..)) {
            self.equality(&e.ty());
        }
    }

    fn columns(&mut self, p: &Plan) {
        types(p).iter().for_each(|t| self.equality(t));
    }

    fn equality(&mut self, ty: &DataType) {
        // (A built-in type's own `=`, where it isn't everybody's to run.)
        let builtin = || {
            let _open = crate::catalog::seal::seal(false);
            let f = crate::sql::func::resolve_binop("=", ty, ty).ok()?.def.oid;
            self.cat.acl(crate::catalog::acl::ObjKind::Function, f, 0).is_some().then_some(f)
        };
        if let Some(f) = self.cat.grouping_function(ty).or_else(|| if self.builtin_acls { builtin() } else { None })
            && !self.grouping.contains(&f)
        {
            self.grouping.push(f);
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
                    match s.kind {
                        SubqueryKind::Exists => self.plan(any_row(&s.plan)),
                        _ => self.plan(&s.plan),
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

/// What an EXISTS asks of its query: neither the values of its rows nor how they are grouped or ordered
/// (simplify_EXISTS_query).
fn any_row(p: &Plan) -> &Plan {
    match p {
        Plan::Project { input, .. } | Plan::Distinct { input, .. } | Plan::Sort { input, .. } => any_row(input),
        Plan::Agg { input, groups, sets: None, aggs } if aggs.is_empty() && !groups.is_empty() => any_row(input),
        p => p,
    }
}

fn writes(p: &Plan) -> bool {
    matches!(p, Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_)) || crate::sql::explain::plan_children(p).into_iter().any(|c| writes(c))
}
