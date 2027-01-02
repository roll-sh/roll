//! INSERT / UPDATE / DELETE, and the per-table write rules (defaults, generated columns,
//! CHECK and domain constraints, index keys) the executor applies to every written row.

use super::ast::{self, inner, with_pos};
use super::place::Place;
use super::{Binder, Clause, Scope, ScopeRel, table_rel};
use crate::catalog::{ConstraintKind, Identity, Index, IndexKey, Relation, Table};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::expr::{Expr, is_raising};
use crate::sql::plan::{
    Anew, Asked, BoundIndex, BoundTrigger, ConflictAction, DeletePlan, IndexConstraint, InsertPlan, MergeWhen,
    OldNew, OnConflict, OutCol, Plan, ScanPlan, TableRules, UpdatePlan,
};
use crate::types::{DataType, Value};
use pg_query::NodeEnum;
use pg_query::protobuf::{self as pb, Node};
use std::sync::Arc;

/// Indexes of a table with bound key expressions; the primary key comes first.
pub fn bound_indexes(t: &Arc<Table>, ctx: &ExecCtx) -> Result<Vec<BoundIndex>> {
    let mut b = Binder::new(ctx, Vec::new());
    b.bound_indexes(t)
}

/// Whether what fails a definition is its own fault, which may wait for who uses it: not the server's state, a cancel or a
/// timeout meanwhile, which a plan would keep.
fn of_the_definition(e: &Error) -> bool {
    !matches!(&e.code[..2], "XX" | "40" | "53" | "54" | "57" | "58") && e.code != code::LOCK_NOT_AVAILABLE
}

/// The CHECKs of a table as this execution has prepared them, those its plan has not (`TableRules::checks_anew`), by their place there.
pub(crate) struct ChecksNow {
    own: Vec<Option<Expr>>,
    /// The first by name that failed to be prepared: all are before the first is run.
    raising: Option<usize>,
}

impl ChecksNow {
    pub(crate) fn own(&self, i: usize) -> Option<&Expr> {
        self.own.get(i)?.as_ref()
    }

    pub(crate) fn raising(&self) -> Option<&Expr> {
        self.own(self.raising?)
    }
}

/// Whether the CHECKs a plan has are those of now, but for the values of their constant calls.
pub(crate) fn checks_as_planned(rules: &TableRules, ctx: &ExecCtx) -> bool {
    ctx.with_catalog(|c| c.plan_epoch == rules.checks_epoch && c.view.is_none())
}

/// The CHECKs of a row's table for this execution, prepared when it checks its first row.
pub(crate) fn checks_now(rules: &TableRules, ctx: &ExecCtx) -> Result<std::rc::Rc<ChecksNow>> {
    let t = &rules.table;
    if let Some(known) = ctx.checks_now.borrow().get(&t.oid) {
        return Ok(known.clone());
    }
    let mut own: Vec<Option<Expr>> = rules.checks.iter().map(|_| None).collect();
    let as_planned = ctx.checks_planned.borrow().contains(&t.oid) || checks_as_planned(rules, ctx);
    if as_planned && !rules.checks_anew.contains(&Anew::Bind) {
        for (i, (_, e)) in rules.checks.iter().enumerate().filter(|x| rules.checks_anew[x.0] == Anew::Calls) {
            own[i] = Some(match with_calls(e.clone(), &rules.left_calls, ctx) {
                Err(e) if of_the_definition(&e) => {
                    let (code, whole) = (e.code, e.stacked);
                    crate::sql::expr::raising_within(e, code, DataType::Bool, whole)
                }
                e => e?,
            });
        }
    } else {
        let mut b = Binder::new(ctx, Vec::new());
        b.for_a_row = true;
        for (name, e) in b.as_bound(|b| b.bound_checks(t, Some(rules)))?.checks {
            if let Some(i) = rules.checks.iter().position(|c| c.0 == name) {
                own[i] = Some(e);
            }
        }
    }
    let raises = |i: &usize| own[*i].as_ref().is_some_and(is_raising);
    let raising = (0..own.len()).filter(raises).min_by_key(|i| &rules.checks[*i].0);
    let now = std::rc::Rc::new(ChecksNow { own, raising });
    ctx.checks_now.borrow_mut().insert(t.oid, now.clone());
    Ok(now)
}

/// `e`, a CHECK the plan has (`Anew::Calls`), with the values of its constant calls `left`, and what is constant with them: as
/// eval_const_expressions goes through it, AND and OR up to what decides them.
fn with_calls(e: Expr, left: &[crate::sql::plan::LeftCall], ctx: &ExecCtx) -> Result<Expr> {
    crate::stack::check()?;
    let decides = match &e {
        Expr::Or(_) => Some(true),
        Expr::And(_) => Some(false),
        _ => None,
    };
    if let (Some(end), Expr::Or(items) | Expr::And(items)) = (decides, &e) {
        let mut out = Vec::with_capacity(items.len());
        for x in items {
            match with_calls(x.clone(), left, ctx)? {
                Expr::Const(Value::Bool(b), t) if b == end => return Ok(Expr::Const(Value::Bool(b), t)),
                Expr::Const(Value::Bool(_), _) => {}
                x => out.push(x),
            }
        }
        return Ok(match (out.len(), end) {
            (0, _) => Expr::Const(Value::Bool(!end), DataType::Bool),
            (1, _) => out.remove(0),
            (_, true) => Expr::Or(out),
            _ => Expr::And(out),
        });
    }
    let frames = left.iter().find(|l| same_calls(&l.e, &e, left)).map_or(&[][..], |l| &l.frames);
    if call_id(&e, left).is_some() {
        return Ok(Expr::Const(within(frames, ctx, &mut || crate::sql::expr::eval_now(&e, &[], ctx))?, e.ty()));
    }
    let e = e.map_children(&mut |x| with_calls(x, left, ctx))?;
    let constant = match &e {
        // (A constant under a COLLATE is one, for a result without a collation: `Binder::fold_call`.)
        Expr::Call(d, args, ty) => {
            !is_raising(&e) && !d.is_srf() && args.iter().all(|a| a.is_const() || matches!(a, Expr::Collate(x, ..) if x.is_const() && !ty.collatable()))
        }
        Expr::Cast(..) | Expr::Relabel(..) | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..) | Expr::IsDistinct(..)
        | Expr::MinMax(..) | Expr::InList(..) | Expr::ArrayOp { .. } | Expr::Subscript(..) | Expr::Field(..) => e.children().iter().all(|x| x.is_const()),
        _ => false,
    };
    if constant && e.is_immutable() {
        return Ok(Expr::Const(within(frames, ctx, &mut || crate::sql::expr::eval_now(&e, &[], ctx))?, e.ty()));
    }
    Ok(e)
}

/// The id of `e` if it is one of the calls in `left`.
fn call_id(e: &Expr, left: &[crate::sql::plan::LeftCall]) -> Option<usize> {
    match e {
        Expr::Subquery(s) if left.iter().any(|l| l.id() == Some(s.id)) => Some(s.id),
        _ => None,
    }
}

fn call_ids(e: &Expr, left: &[crate::sql::plan::LeftCall]) -> Vec<usize> {
    let mut ids = Vec::new();
    e.walk(&mut |x| ids.extend(call_id(x, left)));
    ids
}

/// Whether `a` and `b` are the same expression, over the same calls of `left`.
fn same_calls(a: &Expr, b: &Expr, left: &[crate::sql::plan::LeftCall]) -> bool {
    match (call_id(a, left), call_id(b, left)) {
        (None, None) => a.same_as(b) && call_ids(a, left) == call_ids(b, left),
        (a, b) => a == b,
    }
}

/// Adds to `left` what `e`, a merged body, makes of nothing but constants and the calls in `left`, with `frames`: not what its
/// arguments `args` or the bodies merged into it made already.
pub(super) fn of_left_calls(e: &Expr, args: &[Expr], frames: &[crate::error::Frame], left: &mut Vec<crate::sql::plan::LeftCall>) {
    if left.is_empty() {
        return;
    }
    let mut own = Vec::new();
    e.walk(&mut |x| {
        let (mut over, mut others) = (false, false);
        x.walk(&mut |y| {
            over |= call_id(y, left).is_some();
            others |= y.children().is_empty() && !y.is_const() && call_id(y, left).is_none();
        });
        if over && !others && call_id(x, left).is_none() {
            own.push(x);
        }
    });
    own.retain(|x| {
        let mut before = left.iter().any(|l| same_calls(&l.e, x, left));
        args.iter().for_each(|a| a.walk(&mut |y| before |= same_calls(y, x, left)));
        !before
    });
    let own: Vec<_> = own.into_iter().map(|x| crate::sql::plan::LeftCall { e: x.clone(), frames: frames.into() }).collect();
    left.extend(own);
}

/// `f` inside `frames`.
fn within(frames: &[crate::error::Frame], ctx: &ExecCtx, f: &mut dyn FnMut() -> Result<Value>) -> Result<Value> {
    match frames {
        [] => f(),
        [one, rest @ ..] => ctx.sess.framed(one.clone(), |_| within(rest, ctx, f)),
    }
}

/// CHECKs in name order (the relcache sorts them: CheckConstraintFetch), and all are prepared before the first is run: what fails
/// there is first.
fn prepared_order(checks: &mut [((String, Expr), Anew)]) {
    checks.sort_by(|((a, x), _), ((b, y), _)| (!is_raising(x), a).cmp(&(!is_raising(y), b)));
}

/// What `Binder::bound_checks` has bound.
struct BoundChecks {
    checks: Vec<(String, Expr)>,
    anew: Vec<Anew>,
    left: Vec<crate::sql::plan::LeftCall>,
}

/// What an execution has to do for CHECK `e`, bound for a plan: `left`, the constant calls that were met and not run; `ran`: a body was.
fn anew(e: &Expr, ran: bool, left: &[crate::sql::plan::LeftCall]) -> Anew {
    // (One that isn't in `left`: not seen, so not known to run once.)
    let call = |x: &Expr| call_id(x, left).is_some() || matches!(x, Expr::Subquery(s) if super::fold::proc_call(s).is_some());
    let (mut calls, mut apart) = (Vec::new(), false);
    e.walk(&mut |x| match x {
        Expr::Subquery(s) if call(x) => calls.push(s.id),
        // (Whether a call is inlined or run depends on its arguments' values, and which arms are simplified on the others'.)
        Expr::Subquery(_) | Expr::Case { .. } | Expr::Coalesce(..) | Expr::NullIf(..) => x.walk(&mut |y| apart |= call(y)),
        _ => {}
    });
    let left: Vec<usize> = left.iter().filter_map(|l| l.id()).collect();
    if !ran && !is_raising(e) && left.is_empty() && calls.is_empty() {
        return Anew::No;
    }
    // (Each once: one that an argument used twice repeats is one call.)
    let all = calls.len() == left.len() && left.iter().all(|l| calls.contains(l));
    if ran || is_raising(e) || apart || !all { Anew::Bind } else { Anew::Calls }
}

/// The checks of the domain of column `i` for this execution, where the plan has none that could be bound
/// (`TableRules::late_domains`).
pub(crate) fn domain_now(rules: &TableRules, i: usize, ctx: &ExecCtx) -> Result<Option<Arc<crate::sql::expr::DomainCoerce>>> {
    let Some(d) = rules.table.columns[i].domain else { return Ok(None) };
    let at = (rules.table.oid, i);
    if let Some(known) = ctx.domains_now.borrow().get(&at) {
        return Ok(known.clone());
    }
    let mut b = Binder::new(ctx, Vec::new());
    b.late_domain = Some(None);
    b.for_a_row = true;
    let bound = b.as_bound(|b| b.domain_coerce(d))?;
    ctx.domains_now.borrow_mut().insert(at, bound.clone());
    Ok(bound)
}

/// Everything the executor checks or computes when writing rows of `t`.
pub fn table_rules(t: &Arc<Table>, ctx: &ExecCtx) -> Result<TableRules> {
    let mut b = Binder::new(ctx, Vec::new());
    b.table_rules(t)
}

/// Routing of rows written to the partitioned table `t`.
pub fn partition_routing(
    t: &Arc<Table>,
    ctx: &ExecCtx,
) -> Result<Option<Arc<crate::sql::plan::PartRouting>>> {
    let mut b = Binder::new(ctx, Vec::new());
    b.partition_routing(t)
}

/// ON CONFLICT names nothing that a unique index enforces.
fn no_arbiter() -> Error {
    Error::new(
        code::INVALID_COLUMN_REFERENCE,
        "there is no unique or exclusion constraint matching the ON CONFLICT specification",
    )
}

impl Binder<'_, '_> {
    /// (Constraints and defaults run with no privilege checks of their own.)
    pub(crate) fn bound_indexes(&mut self, t: &Arc<Table>) -> Result<Vec<BoundIndex>> {
        let saved = std::mem::take(&mut self.perms);
        let r = self.bound_indexes_inner(t, false);
        self.perms = saved;
        r.map(|v| self.bound_as_owner(v))
    }

    /// The key expressions and the predicate of index `ix` of `t` as they are written: calls stay calls,
    /// so that a SQL function whose body no longer binds hides neither a key's type nor the columns
    /// it reads.
    pub(crate) fn index_as_written(&mut self, t: &Arc<Table>, ix: &Index) -> Result<(Vec<Expr>, Option<Expr>)> {
        let perms = std::mem::take(&mut self.perms);
        let deparse = std::mem::replace(&mut self.deparse, true);
        let r = (|| {
            let mut keys = Vec::with_capacity(ix.columns.len());
            for c in &ix.columns {
                keys.push(match &c.key {
                    IndexKey::Column(i) => Expr::Col(*i, t.columns[*i].ty.clone()),
                    IndexKey::Expr(d) => self.bind_def_at(Place::Key(t), d)?,
                });
            }
            let predicate = match &ix.predicate {
                Some(d) => Some(self.bind_def_at(Place::Predicate(t), d)?),
                None => None,
            };
            Ok((keys, predicate))
        })();
        self.perms = perms;
        self.deparse = deparse;
        r
    }

    /// `TableRules::unbuilt` of `t`. An index whose columns aren't known (it doesn't bind, or reads the
    /// row as a whole) reads all of them.
    fn unbuilt_indexes(&mut self, t: &Arc<Table>) -> Vec<(Arc<Index>, Vec<usize>)> {
        if self.cat.unbuilt_indexes.is_empty() {
            return Vec::new();
        }
        let mut all = self.cat.table_indexes(t);
        all.extend(t.pkey_index.and_then(|p| self.cat.index(p)).cloned());
        all.retain(|ix| !ix.valid && self.cat.unbuilt_indexes.contains_key(&ix.oid));
        all.into_iter()
            .map(|ix| {
                let of = |(keys, predicate): (Vec<Expr>, Option<Expr>)| {
                    // (Each expression by itself: `f(t), a` reads more than `a`.)
                    let each: Vec<Vec<usize>> = keys.iter().chain(&predicate).map(|e| BoundIndex::columns_of(std::slice::from_ref(e), None, &[])).collect();
                    (!each.iter().any(Vec::is_empty)).then(|| each.concat())
                };
                let cols = self.index_as_written(t, &ix).ok().and_then(of).unwrap_or_else(|| (0..t.columns.len()).collect());
                (ix, cols)
            })
            .collect()
    }

    /// `bound_indexes`, INVALID ones too (to build them).
    pub(crate) fn bound_indexes_all(&mut self, t: &Arc<Table>) -> Result<Vec<BoundIndex>> {
        let saved = std::mem::take(&mut self.perms);
        let r = self.bound_indexes_inner(t, true);
        self.perms = saved;
        r.map(|v| self.bound_as_owner(v))
    }

    /// `bound_indexes_all`, of index `oid` alone: another of the table's may not bind.
    pub(crate) fn bound_index(&mut self, t: &Arc<Table>, oid: u32) -> Result<Option<BoundIndex>> {
        let mut only = (**t).clone();
        only.indexes.retain(|i| *i == oid);
        only.pkey_index = only.pkey_index.filter(|i| *i == oid);
        Ok(self.bound_indexes_all(&Arc::new(only))?.pop())
    }

    /// `BoundIndex::as_owner` of the indexes just bound.
    fn bound_as_owner(&self, mut v: Vec<BoundIndex>) -> Vec<BoundIndex> {
        if crate::session::maintain::binds_as_owner(self.ctx) {
            v.iter_mut().for_each(|b| b.as_owner = true);
        }
        v
    }

    fn bound_indexes_inner(&mut self, t: &Arc<Table>, invalid: bool) -> Result<Vec<BoundIndex>> {
        let mut ixs = self.cat.table_indexes(t);
        // Writers keep up every index that is ready (indisready), valid or not: a concurrent
        // build's once it is built and before it is validated. One a failed concurrent build
        // left INVALID and not ready isn't kept up. One the index key format 4 upgrade left
        // INVALID on the keys before is (`Catalog::bpchar_legacy_keys`).
        if !invalid && t.partkey.is_none() {
            ixs.retain(|i| i.valid || !i.not_ready || self.cat.bpchar_legacy_keys.contains(&i.oid));
        }
        if let Some(p) = t.pkey_index
            && !ixs.iter().any(|i| i.oid == p)
            && let Some(ix) = self.cat.index(p)
        {
            ixs.push(ix.clone());
        }
        ixs.sort_by_key(|i| (!i.primary, i.oid));
        let mut out = Vec::new();
        for ix in ixs {
            let mut keys = Vec::new();
            for c in &ix.columns {
                keys.push(match &c.key {
                    IndexKey::Column(i) => Expr::Col(*i, t.columns[*i].ty.clone()),
                    IndexKey::Expr(d) => self.bind_def_at(Place::Key(t), d)?,
                });
            }
            let predicate = match &ix.predicate {
                Some(d) => Some(self.bind_def_at(Place::Predicate(t), d)?),
                None => None,
            };
            // (A clustered primary key's entries are its rows' data keys: by bytes.)
            let colls = if ix.id == 0 { Vec::new() } else { key_colls(&self.cat, t, &ix, &keys) };
            let mut op_names = Vec::new();
            let constraint = match t
                .constraints
                .iter()
                .find(|c| c.kind.index() == Some(ix.oid))
            {
                Some(con) => {
                    let exclusion = match &con.kind {
                        ConstraintKind::Exclusion { ops, .. } => {
                            let n = keys.len();
                            let mut out = Vec::with_capacity(n);
                            for (i, op) in ops.iter().enumerate() {
                                let e = self.bind_def_at(Place::Exclude(&keys[i].ty()), op)?;
                                // (Of the row's value and of the one it meets, under the index column's collation:
                                // index_recheck_constraint.)
                                let side = |c: usize, ty: DataType| match ty.collatable() {
                                    true => Expr::Collate(Box::new(Expr::Col(c, ty)), exclusion_collation(t, &ix, &ix.columns[i], &keys[i]), -1),
                                    false => Expr::Col(c, ty),
                                };
                                let e = e.transform(&mut |x| {
                                    Ok(match x {
                                        Expr::Col(0, t) => side(i, t),
                                        Expr::Col(_, t) => side(n + i, t),
                                        x => x,
                                    })
                                })?;
                                op_names.push((op.operator(), op.uses.operator().flatten().is_none()));
                                out.push(match e {
                                    Expr::Call(d, args, ty) => Expr::Call(self.input_collation_def(d, &args), args, ty),
                                    e => e,
                                });
                            }
                            Some(out)
                        }
                        _ => None,
                    };
                    let leading_eq = matches!(&con.kind, ConstraintKind::Exclusion { ops, .. } if ops.first().is_some_and(|o| o.operator() == "="));
                    // (A btree's and a hash index's entries are keyed under the collation. A GiST
                    // index's under a nondeterministic one, else by the value's bytes; no other method keeps any.)
                    let one_key = |i: usize| {
                        let c = &ix.columns[i];
                        self.cat.equal_has_key(&ix.method, c.opclass, &keys[i].ty())
                            && (colls.get(i).is_some_and(Option::is_some) || equal_by_bytes(&self.cat, t, c, &keys[i]))
                    };
                    let by_values = match &con.kind {
                        ConstraintKind::Exclusion { ops, .. } if ix.id != 0 && matches!(ix.method.as_str(), "btree" | "hash" | "gist") => {
                            ops.iter().enumerate().take_while(|(i, o)| o.operator() == "=" && one_key(*i)).count()
                        }
                        _ => 0,
                    };
                    Some(Arc::new(IndexConstraint {
                        oid: con.oid,
                        name: con.name.clone(),
                        deferral: con.deferral(),
                        exclusion,
                        ops: op_names,
                        leading_eq,
                        by_values,
                        without_overlaps: con.without_overlaps(),
                    }))
                }
                None => None,
            };
            let by_class = if ix.unique && ix.method == "btree" && !self.cat.opclasses.is_empty() {
                let by: Vec<_> = ix
                    .columns
                    .iter()
                    .zip(&keys)
                    .map(|(c, k)| {
                        let f = self.cat.index_made_order(c, &k.ty())?;
                        let under = k.ty().collatable().then(|| key_collation(t, c, k));
                        crate::catalog::partition::comparator(f, under.as_deref())
                    })
                    .collect();
                by.iter().any(Option::is_some).then(|| by.into())
            } else {
                None
            };
            out.push(BoundIndex {
                colls,
                by_class,
                index: ix,
                keys,
                predicate,
                constraint,
                col_list: std::sync::OnceLock::new(),
                as_owner: false,
            });
        }
        Ok(out)
    }

    /// The table's triggers, by name, with WHEN conditions bound.
    /// (Constraints and defaults run with no privilege checks of their own.)
    pub(crate) fn bound_triggers(&mut self, t: &Arc<Table>) -> Result<Vec<BoundTrigger>> {
        let saved = std::mem::take(&mut self.perms);
        let r = self.bound_triggers_inner(t);
        self.perms = saved;
        r
    }

    fn bound_triggers_inner(&mut self, t: &Arc<Table>) -> Result<Vec<BoundTrigger>> {
        let mut trigs: Vec<Arc<crate::catalog::Trigger>> = self
            .cat
            .triggers
            .values()
            .filter(|x| x.table == t.oid)
            .cloned()
            .collect();
        trigs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut out = Vec::new();
        for trig in trigs {
            let Some(func) = self
                .cat
                .functions
                .get(&trig.function)
                .cloned()
                .or_else(|| crate::catalog::Function::builtin_trigger(trig.function, ""))
            else {
                continue;
            };
            let when = match &trig.when {
                Some(d) if !self.following => {
                    let (n, mode) = d.look_expr()?.apart();
                    let over = self.cat.when_table(&trig).filter(|w| w.oid != t.oid);
                    Some(match over {
                        None => self.with_mode(mode, |b| b.bind_trigger_when(t, &n, true)).0?,
                        Some(over) => {
                            let of = self.rows_of.replace((over.oid, t.oid));
                            let e = self.with_mode(mode, |b| b.bind_trigger_when(&over, &n, false)).0;
                            self.rows_of = of;
                            let e = e?;
                            self.when_on_partition(e, &over, t)?
                        }
                    })
                }
                _ => None,
            };
            out.push(BoundTrigger {
                trig,
                func,
                when,
                ri: None,
            });
        }
        // The internal triggers of foreign keys fire among them, in name order.
        let ri = crate::exec::trigger::ri_bound(&self.cat, t.oid, false);
        if !ri.is_empty() {
            out.extend(ri);
            out.sort_by(|a, b| a.trig.name.cmp(&b.trig.name));
        }
        Ok(out)
    }

    /// (Constraints and defaults run with no privilege checks of their own.)
    pub(crate) fn table_rules(&mut self, t: &Arc<Table>) -> Result<TableRules> {
        let saved = std::mem::take(&mut self.perms);
        // (Nor are they part of the statement's query tree: what collects dependencies
        // doesn't see them.)
        let deps = (self.deps.as_ref().map(|d| d.len()), self.rowtype_deps.len());
        let r = self.as_bound(|b| b.table_rules_inner(t));
        if let (Some(n), Some(d)) = (deps.0, self.deps.as_mut()) {
            d.truncate(n);
        }
        self.rowtype_deps.truncate(deps.1);
        let gen_funcs = std::mem::take(&mut self.perms.gen_funcs);
        self.perms = saved;
        self.needs_gen_funcs(gen_funcs);
        r
    }

    /// The functions generated columns call are run by the statement: EXECUTE on them is checked (ExecInitFunc).
    pub(super) fn needs_gen_funcs(&mut self, gen_funcs: Vec<u32>) {
        for f in gen_funcs.into_iter().filter(|_| self.deps.is_none()) {
            if !self.perms.funcs.contains(&f) {
                self.perms.funcs.push(f);
            }
        }
    }

    /// Column `i`'s default `d`, of a type and name. One that can't be bound fails the statements that use it
    /// (`TableRules::needs`), no others: Postgres looks at no default of a column that is given (rewriteTargetListIU,
    /// BeginCopyFrom), and a function it calls may name a table that this search_path doesn't have, as in a dump's restore.
    pub(super) fn bind_default(&mut self, ty: &DataType, name: &str, d: &crate::catalog::Def, i: usize, late: &mut Vec<(usize, Error)>) -> Result<Expr> {
        let depth = self.levels.len();
        match self.bind_def_at(Place::Default(ty, name), d) {
            Err(e) if of_the_definition(&e) => {
                self.levels.truncate(depth);
                self.fn_perms = None;
                late.retain(|x| x.0 != i);
                late.push((i, e.clone()));
                let code = e.code;
                Ok(crate::sql::expr::raising_as(e, code, ty.clone()))
            }
            r => r,
        }
    }

    /// A CHECK's expression by `f`. It is prepared when the first row is checked (ExecRelCheck, domain_check_input): an error,
    /// one of folding too, is that row's, with the CONTEXT it has then. An empty table's restore meets none.
    pub(super) fn bind_late(&mut self, f: impl FnOnce(&mut Self) -> Result<Expr>) -> Result<std::result::Result<Expr, Error>> {
        let depth = self.levels.len();
        let folds = self.fold_err.take();
        let defer = std::mem::replace(&mut self.defer_fold, false);
        let outer = std::mem::replace(&mut self.in_check, true);
        let sess = self.ctx.sess;
        // (While a row is checked, that context is there: a notice has it now or never.)
        let frames = (!self.for_a_row).then(|| std::mem::take(&mut *sess.frames.borrow_mut()));
        let r = f(self);
        let r = match frames {
            Some(frames) => {
                *sess.frames.borrow_mut() = frames;
                // (It gets the lines of what runs where it is raised, a row's or the statement's.)
                r.map_err(|mut e| {
                    e.stacked = false;
                    e
                })
            }
            None => r,
        };
        (self.fold_err, self.defer_fold, self.in_check) = (folds, defer, outer);
        match r {
            Err(e) if of_the_definition(&e) => {
                self.levels.truncate(depth);
                self.fn_perms = None;
                Ok(Err(e))
            }
            r => r.map(Ok),
        }
    }

    /// What an INSERT of `target` needs: the defaults of the columns it leaves out, and every column's domain (its value is
    /// coerced to that by the plan: ExecInitCoerceToDomain).
    fn needs_defaults(&self, rules: &TableRules, target: &[usize]) -> Result<()> {
        if let Some((_, e)) = rules.late_domains.first()
            && !(self.unplanned || self.nothing_runs || self.deparse)
        {
            return Err(e.clone());
        }
        let left = (0..rules.table.columns.len()).filter(|i| !target.contains(i) && !rules.table.columns[*i].dropped);
        left.map(|i| self.needs_default(rules, i)).collect()
    }

    /// The columns an UPDATE sets, for `rules`: the domains it coerces to are needed, whatever rows there are.
    fn assign_domains(&self, rules: &mut TableRules, set: &[usize]) -> Result<()> {
        rules.assigned(|i| set.contains(&i));
        match rules.late_domains.iter().find(|x| set.contains(&x.0)) {
            Some((_, e)) if !(self.unplanned || self.nothing_runs || self.deparse) => Err(e.clone()),
            _ => Ok(()),
        }
    }

    /// `TableRules::needs`, in a statement that is planned.
    fn needs_default(&self, rules: &TableRules, i: usize) -> Result<()> {
        if self.unplanned || self.nothing_runs || self.deparse { Ok(()) } else { rules.needs(i) }
    }

    /// The CHECKs of `t`, and which of them an execution has to bind itself (`checks_now`): 18.6 prepares them when it checks its
    /// first row, not in the plan. So what one raises, or a function gives that planning runs, is that execution's alone.
    /// `now`: it does, those of its plan.
    fn bound_checks(&mut self, t: &Arc<Table>, now: Option<&TableRules>) -> Result<BoundChecks> {
        let (mut checks, mut all_left) = (Vec::new(), Vec::new());
        let skip = (self.skip_procs, self.merges_calls);
        self.skip_procs |= now.is_none();
        self.merges_calls = now.is_none();
        let asks = |name: &str| now.is_none_or(|r| r.checks.iter().zip(&r.checks_anew).any(|(c, anew)| *anew != Anew::No && c.0 == name));
        let before = (std::mem::take(&mut self.ran_body), std::mem::take(&mut self.left_calls));
        for (name, d) in t.enforced_checks().filter(|x| asks(x.0)) {
            self.stale_rows.clear();
            let bound = self.bind_late(|b| b.bind_def_at(Place::Check(t), d));
            let mut e = match bound {
                Ok(e) => e.unwrap_or_else(|e| {
                    let (code, whole) = (e.code, self.for_a_row && e.stacked);
                    crate::sql::expr::raising_within(e, code, DataType::Bool, whole)
                }),
                Err(e) => {
                    ((self.skip_procs, self.merges_calls), (self.ran_body, self.left_calls)) = (skip, before);
                    return Err(e);
                }
            };
            // (ExecRelCheck initializes the whole expression, once a row is checked.)
            if let Some(stale) = std::mem::take(&mut self.stale_rows).into_iter().find(|r| r.is_in(&e)) {
                e = crate::sql::expr::raising(stale.error, DataType::Bool);
            }
            let (ran, left) = (std::mem::take(&mut self.ran_body), std::mem::take(&mut self.left_calls));
            let anew = anew(&e, ran, &left);
            all_left.extend(left);
            checks.push(((name.to_string(), e), anew));
        }
        ((self.skip_procs, self.merges_calls), (self.ran_body, self.left_calls)) = (skip, before);
        prepared_order(&mut checks);
        let (checks, anew) = checks.into_iter().unzip();
        Ok(BoundChecks { checks, anew, left: all_left })
    }

    fn table_rules_inner(&mut self, t: &Arc<Table>) -> Result<TableRules> {
        let mut defaults = Vec::new();
        let mut late = Vec::new();
        let mut late_domains = Vec::new();
        let mut generated = Vec::new();
        let mut domain_checks = Vec::new();
        for c in &t.columns {
            if c.dropped {
                defaults.push(None);
                generated.push(None);
                domain_checks.push(None);
                continue;
            }
            let domain = c.domain.and_then(|d| self.cat.domains.get(&d).cloned());
            let default = match (&c.default, &c.identity, c.seq) {
                (Some(d), _, _) => Some(d.clone()),
                (None, Some(_), Some(seq)) => self.cat.sequences.get(&seq).map(|s| {
                    // (By its oid: nothing to look up.)
                    crate::catalog::Def::engine(format!("pg_catalog.nextval('{}'::pg_catalog.regclass)", s.oid))
                }),
                _ => domain.as_ref().and_then(|d| d.default.clone()),
            };
            // A made base type's typdefault: its text through the type's input function.
            let type_default = match &c.ty {
                DataType::Base(b) if default.is_none() && c.generated.is_none() => self
                    .cat
                    .base_types
                    .get(&b.oid)
                    .and_then(|d| d.default.clone()),
                _ => None,
            };
            defaults.push(match default {
                Some(d) if c.generated.is_none() => {
                    // A default is simplified only when a statement uses it: what fails
                    // folding fails then.
                    let defer = std::mem::replace(&mut self.defer_fold, true);
                    let e = self.bind_default(&c.ty, &c.name, &d, defaults.len(), &mut late);
                    self.defer_fold = defer;
                    let e = e?;
                    // An identity column's sequence is read without privileges on it.
                    let e = if c.identity.is_some() && c.default.is_none() {
                        e.transform(&mut |x| {
                            Ok(match x {
                                Expr::Call(d, args, t) if d.name == "nextval" => Expr::Call(
                                    Arc::new(crate::sql::func::system::as_identity_nextval(&d)),
                                    args,
                                    t,
                                ),
                                x => x,
                            })
                        })?
                    } else {
                        e
                    };
                    Some(e)
                }
                _ => match type_default {
                    Some(text) => Some(Expr::Const(
                        crate::types::text::parse_value(&text, &c.ty, self.literal_fmt())?,
                        c.ty.clone(),
                    )),
                    None => None,
                },
            });
            generated.push(match &c.generated {
                Some(d) => {
                    let before = self.perms.funcs.len();
                    let e = self.bind_def_at(Place::Generated(t, &c.ty, &c.name), d)?;
                    let called: Vec<u32> = self.perms.funcs[before.min(self.perms.funcs.len())..].to_vec();
                    self.perms.gen_funcs.extend(called);
                    Some(e)
                }
                None => None,
            });
            domain_checks.push(match c.domain {
                Some(d) => {
                    let outer = self.late_domain.replace(None);
                    let coerce = self.domain_coerce(d);
                    let failed = std::mem::replace(&mut self.late_domain, outer).flatten();
                    late_domains.extend(failed.map(|e| (domain_checks.len(), e)));
                    coerce?
                }
                // (A composite column's fields of domains are checked as the row is formed
                // too: whatever made the value, a field assigned alone or a parameter
                // read by the type's input, it isn't stored unchecked.)
                None => self.composite_coerce(&c.ty)?,
            });
        }
        let BoundChecks { checks, anew: checks_anew, left: left_calls } = self.bound_checks(t, None)?;
        let indexes = self.bound_indexes(t)?;
        let unbuilt = self.unbuilt_indexes(t);
        let triggers = self.bound_triggers(t)?;
        let view = self.cat.views.contains_key(&t.oid);
        let part_check = self.partition_levels(t, None)?;
        for l in part_check.iter().flat_map(|l| l.iter()) {
            self.note_calls(&l.key);
        }
        Ok(TableRules {
            table: t.clone(),
            defaults,
            late,
            late_domains,
            untouched: Vec::new(),
            generated,
            checks,
            checks_anew,
            left_calls,
            checks_epoch: self.cat.plan_epoch,
            indexes,
            unbuilt,
            domain_checks,
            triggers,
            rls_checks: Vec::new(),
            view,
            view_checks: Vec::new(),
            part_check,
        })
    }

    /// The table a DML statement writes; for an automatically updatable view, its base table
    /// and how the view maps onto it. `verbs`: "insert", "update", "delete from" (MERGE may
    /// have several, or none).
    fn dml_target(
        &mut self,
        rv: &pb::RangeVar,
        verbs: &[&str],
        merge: bool,
    ) -> Result<(Arc<Table>, Option<super::views::ViewBase>)> {
        use crate::catalog::acl;
        use crate::catalog::trigger_type as tt;
        let schema = if rv.schemaname.is_empty() {
            None
        } else {
            Some(rv.schemaname.as_str())
        };
        let path = self.relation_path(rv);
        // (A stored definition's was looked up when it was made. The schema may have another name by now.)
        if let Some(s) = schema
            && !matches!(self.mode, super::decisions::Mode::Stored(_))
        {
            path.namespace(&self.cat, s).map_err(|e| super::ast::with_pos(e, rv.location))?;
        }
        // (setTargetTable: a transition table, an ephemeral relation, can't be written.)
        if self.transition_table(rv)?.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!(
                    "relation \"{}\" cannot be the target of a modifying statement",
                    rv.relname
                ),
            ));
        }
        let privs: u32 = verbs
            .iter()
            .map(|v| match *v {
                "insert" => acl::INSERT,
                "update" => acl::UPDATE,
                _ => acl::DELETE,
            })
            .fold(0, |a, b| a | b);
        let event = |v: &str| match v {
            "insert" => tt::INSERT,
            "update" => tt::UPDATE,
            _ => tt::DELETE,
        };
        if self.refs.is_some()
            && let Some(r) = self.target_relation(rv)?
        {
            let aliased = rv.alias.is_some();
            self.note_rel_ref(rv.location, r.oid(), super::refs::RelUse::Target, aliased);
        }
        match self.target_relation(rv)? {
            Some(Relation::Table(t)) if merge && t.is_foreign() => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("cannot execute MERGE on relation \"{}\"", rv.relname),
            )
            .detail("This operation is not supported for foreign tables.")),
            Some(Relation::Table(t)) => {
                self.require_target(t.oid, privs);
                self.check_foreign_scan(&t)?;
                Ok((t, None))
            }
            // The rows of a statement on a view with rules (and CREATE RULE's check of its
            // actions): the view is written as itself. (As one is that nobody can tell the meaning of: `Binder::following`.)
            Some(Relation::View(v))
                if !v.materialized
                    && (self.rule_target == Some(v.oid)
                        || self.rule_validate
                        || self.following && v.query.uses.is_broken()
                        || self.defines() && super::rules::in_ring(self, v.oid)) =>
            {
                self.require_target(v.oid, privs);
                Ok((v.as_table(), None))
            }
            Some(Relation::View(v)) => {
                let has_instead = |b: &Self, ev: u16| {
                    b.cat.triggers.values().any(|x| {
                        x.table == v.oid && x.tgtype & tt::INSTEAD != 0 && x.tgtype & ev != 0
                    })
                };
                // INSTEAD OF row triggers do the work (a MERGE that only does nothing needs
                // none).
                if !v.materialized
                    && (verbs.is_empty() && merge
                        || !verbs.is_empty() && verbs.iter().all(|vb| has_instead(self, event(vb))))
                {
                    self.require_target(v.oid, privs);
                    return Ok((v.as_table(), None));
                }
                if v.materialized && merge {
                    // (transformMergeStmt's relkind check.)
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("cannot execute MERGE on relation \"{}\"", v.name),
                    )
                    .detail("This operation is not supported for materialized views."));
                }
                if v.materialized {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("cannot change materialized view \"{}\"", v.name),
                    ));
                }
                let writes = verbs.iter().any(|vb| *vb != "delete from");
                let saved_events = std::mem::replace(
                    &mut self.view_events,
                    verbs.iter().map(|vb| event(vb)).fold(0, |a, b| a | b),
                );
                let found = self.auto_update_view(&v, writes, self.written_through.cascaded);
                self.view_events = saved_events;
                let (name, why) = {
                    match found? {
                        // This view is updatable itself (whatever is under it): no partial
                        // set of INSTEAD OF triggers then.
                        Ok(_) if merge && verbs.iter().any(|vb| has_instead(self, event(vb))) => {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!("cannot merge into view \"{}\"", v.name),
                            )
                            .detail("MERGE is not supported for views with INSTEAD OF triggers for some actions but not all.")
                            .hint("To enable merging into the view, either provide a full set of INSTEAD OF triggers or drop the existing INSTEAD OF triggers."));
                        }
                        Ok(vb) => {
                            self.require_target(v.oid, privs);
                            // Each view's owner needs the privilege on the relation under it.
                            self.require_view_layers(&vb, privs, None);
                            return Ok((vb.base.clone(), Some(vb)));
                        }
                        Err(e)
                            if merge
                                && e.0 != v.name
                                && verbs.iter().any(|vb| has_instead(self, event(vb))) =>
                        {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!("cannot merge into view \"{}\"", v.name),
                            )
                            .detail("MERGE is not supported for views with INSTEAD OF triggers for some actions but not all.")
                            .hint("To enable merging into the view, either provide a full set of INSTEAD OF triggers or drop the existing INSTEAD OF triggers."));
                        }
                        Err(e) => e,
                    }
                };
                // The first action no trigger on the view at fault handles.
                let fault = if name == v.name {
                    v.oid
                } else {
                    self.cat
                        .views
                        .values()
                        .find(|x| x.name == name && !x.materialized)
                        .map_or(v.oid, |x| x.oid)
                };
                let instead_on = |b: &Self, ev: u16| {
                    b.cat.triggers.values().any(|x| {
                        x.table == fault && x.tgtype & tt::INSTEAD != 0 && x.tgtype & ev != 0
                    })
                };
                let verb = verbs
                    .iter()
                    .copied()
                    .find(|vb| !instead_on(self, event(vb)))
                    .unwrap_or("update");
                let (msg, verb_ing, upper) = match verb {
                    "insert" => (
                        format!("cannot insert into view \"{name}\""),
                        "inserting into",
                        "INSERT",
                    ),
                    "update" => (
                        format!("cannot update view \"{name}\""),
                        "updating",
                        "UPDATE",
                    ),
                    _ => (
                        format!("cannot delete from view \"{name}\""),
                        "deleting from",
                        "DELETE",
                    ),
                };
                let hint = if merge {
                    format!(
                        "To enable {verb_ing} the view using MERGE, provide an INSTEAD OF {upper} trigger."
                    )
                } else {
                    format!(
                        "To enable {verb_ing} the view, provide an INSTEAD OF {upper} trigger or an unconditional ON {upper} DO INSTEAD rule."
                    )
                };
                Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, msg)
                    .detail(why)
                    .hint(hint))
            }
            Some(r) if merge => Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot execute MERGE on relation \"{}\"", rv.relname),
            )
            .detail(format!(
                "This operation is not supported for {}s.",
                r.kind_name()
            ))),
            Some(r) => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("cannot change {} \"{}\"", r.kind_name(), rv.relname),
            )),
            None => {
                // A system catalog (or a catalog's TOAST table): ExecCheckPermissions refuses
                // it, without a position.
                let catalog_toast = schema == Some("pg_toast")
                    && rv
                        .relname
                        .strip_prefix("pg_toast_")
                        .is_some_and(|n| n.parse::<u32>().is_ok_and(|o| o < 16384));
                if catalog_toast
                    || self.named_system(schema, &rv.relname)?.is_some()
                {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!("permission denied for table {}", rv.relname),
                    ));
                }
                Err(with_pos(
                    crate::catalog::no_such_relation(schema, &rv.relname),
                    rv.location,
                ))
            }
        }
    }

    /// RETURNING over the current scope.
    /// RETURNING. `target`: the target's scope entry name, the width of the row RETURNING
    /// sees, where the target's columns start in it, their count, and whether its system columns are in it, for `old` /
    /// `new` (or the names WITH gives them), which read the old and new rows appended after it.
    fn bind_returning(
        &mut self,
        rc: &Option<pb::ReturningClause>,
        target: (&str, usize, usize, usize, bool),
    ) -> Result<(Vec<Expr>, Vec<OutCol>, Option<OldNew>)> {
        let list = crate::sql::binder::ast::returning(rc);
        if list.is_empty() {
            return Ok((Vec::new(), Vec::new(), None));
        }
        let taken = |b: &Self, n: &str| b.scope().rels.iter().any(|r| !r.anonymous && r.alias == n);
        let (mut old, mut new): (Option<String>, Option<String>) = (None, None);
        for o in rc.iter().flat_map(|rc| &rc.options) {
            let Some(NodeEnum::ReturningOption(ro)) = inner(o) else {
                continue;
            };
            let is_old = ro.option == pb::ReturningOptionKind::ReturningOptionOld as i32;
            if (if is_old { &old } else { &new }).is_some() {
                return Err(with_pos(
                    Error::new(
                        code::SYNTAX_ERROR,
                        format!(
                            "{} cannot be specified multiple times",
                            if is_old { "OLD" } else { "NEW" }
                        ),
                    ),
                    ro.location,
                ));
            }
            if taken(self, &ro.value)
                || old.as_deref() == Some(ro.value.as_str())
                || new.as_deref() == Some(ro.value.as_str())
            {
                return Err(with_pos(
                    Error::new(
                        code::DUPLICATE_ALIAS,
                        format!("table name \"{}\" specified more than once", ro.value),
                    ),
                    ro.location,
                ));
            }
            *(if is_old { &mut old } else { &mut new }) = Some(ro.value.clone());
        }
        let (alias, width, start, ncols, has_sys) = target;
        let old_given = old.is_some();
        let old = old.or_else(|| {
            (!taken(self, "old") && new.as_deref() != Some("old")).then(|| "old".to_string())
        });
        let new = new.or_else(|| {
            (!taken(self, "new") && !(old_given && old.as_deref() == Some("new")))
                .then(|| "new".to_string())
        });
        let base = self
            .scope()
            .rels
            .iter()
            .find(|r| !r.anonymous && r.alias == alias)
            .cloned();
        let nrels = self.scope().rels.len();
        let nsys = crate::exec::scan::NUM_SYS_COLS;
        let block = ncols + nsys;
        let sys = start + ncols + (width != block) as usize;
        // A virtual generated column reads as its expression over the row, as the rewriter
        // expands it (computing it can fail: the row written has NULL there).
        let at = self.scope().rels.iter().position(|r| !r.anonymous && r.alias == alias);
        let original = at.map(|at| (at, self.scope().rels[at].clone()));
        let mut base = base;
        if let (Some(b), Some(at)) = (&mut base, at)
            && let Some(t) = b.table.clone().filter(|t| t.columns.iter().any(|c| c.virtual_gen && !c.dropped))
        {
            let mut vr = super::table_rel(&t, &t.name, None);
            self.virtual_columns(&t, &mut vr, has_sys.then_some(ncols))?;
            for c in b.cols.iter_mut().filter(|c| c.table == t.oid && c.attnum > 0) {
                let i = c.attnum as usize - 1;
                if t.columns.get(i).is_some_and(|x| x.virtual_gen && !x.dropped)
                    && let Some(v) = vr.cols.iter().find(|v| v.attnum == c.attnum)
                {
                    c.expr = v.expr.clone().remap_cols(&|i| if i < ncols { start + i } else { sys + i - ncols });
                }
            }
            self.level().scope.rels[at] = b.clone();
        }
        let aliases = (
            crate::sql::func::intern(old.as_deref().unwrap_or("old")),
            crate::sql::func::intern(new.as_deref().unwrap_or("new")),
        );
        if let Some(base) = &base {
            // Each row carries its system columns too. (The statement's row has them behind its columns, after
            // the key when it was read: a view's columns may read them.)
            let placed = |i: usize| match i {
                i if (start..start + ncols).contains(&i) => Some(i - start),
                i if has_sys && (sys..sys + nsys).contains(&i) => Some(i - sys + ncols),
                _ => None,
            };
            for (name, at) in [(old, width), (new, width + block + 1)] {
                let Some(name) = name else { continue };
                let mut r = base.clone();
                r.alias = name;
                r.schema = None;
                r.key_col = None;
                r.sys_col = Some(at + ncols);
                // Only the table's own columns: old / new rows carry no system columns.
                r.cols.retain(|c| c.expr.columns().iter().all(|i| placed(*i).is_some()));
                for c in &mut r.cols {
                    c.expr = c.expr.clone().remap_cols(&|i| at + placed(i).unwrap_or(i));
                    // A view's expression columns: NULL too when there is no such row.
                    if !matches!(c.expr, Expr::Col(..)) {
                        let ty = c.expr.ty();
                        c.expr = Expr::Case {
                            operand: None,
                            whens: vec![(Expr::Col(at + block, DataType::Bool), c.expr.clone())],
                            else_: None,
                            ty,
                        };
                    }
                }
                r.exists_col = Some(at + block);
                r.qualified_only = true;
                self.level().scope.rels.push(r);
            }
        }
        let targets = self.in_clause(Clause::Returning, |b| b.bind_targets(list));
        self.level().scope.rels.truncate(nrels);
        if let Some((at, r)) = original {
            self.level().scope.rels[at] = r;
        }
        let targets = targets?;
        if targets.is_empty() {
            return Err(with_pos(
                Error::new(code::SYNTAX_ERROR, "RETURNING must have at least one column"),
                ast::location(&list[0]),
            ));
        }
        self.level().st = Default::default();
        let mut exprs = Vec::new();
        let mut cols = Vec::new();
        for t in targets {
            let e = if matches!(t.expr.ty(), DataType::Unknown) {
                self.coerce_implicit(t.expr, &DataType::Text)?
            } else {
                t.expr
            };
            let domain = self.expr_domain(&e, t.table, t.attnum);
            cols.push(OutCol {
                name: t.name,
                ty: e.ty(),
                table: t.table,
                attnum: t.attnum,
                domain_array: self.domain_array(domain),
                domain,
                collation: None,
            });
            exprs.push(e);
        }
        // Only when something reads them.
        let reads = exprs
            .iter()
            .any(|e| e.columns().iter().any(|&c| c >= width));
        Ok((
            exprs,
            cols,
            (reads && base.is_some()).then_some(OldNew {
                width,
                ncols: ncols + crate::exec::scan::NUM_SYS_COLS,
                sys: has_sys,
                old_alias: aliases.0,
                new_alias: aliases.1,
            }),
        ))
    }

    // ── INSERT ──

    pub(crate) fn bind_insert(&mut self, s: &pb::InsertStmt) -> Result<(Plan, Vec<OutCol>)> {
        let _looking = self.looking();
        if s.with_clause.is_some() {
            self.count_cte_refs(pg_query::NodeEnum::InsertStmt(Box::new(s.clone())));
        }
        self.writing(s.with_clause.as_ref(), |b| b.bind_insert_body(s))
    }

    /// Bind a writing statement's `body` under its WITH, whose items write on their own account: the views the
    /// statement was rewritten through (`written_through`) aren't theirs.
    fn writing(
        &mut self,
        with: Option<&pb::WithClause>,
        body: impl FnOnce(&mut Self) -> Result<(Plan, Vec<OutCol>)>,
    ) -> Result<(Plan, Vec<OutCol>)> {
        let through = std::mem::take(&mut self.written_through);
        let own = through.clone();
        let noted = std::mem::take(&mut self.target_noted);
        let body = |b: &mut Self| {
            (b.written_through, b.target_noted) = (own, noted);
            let r = b.for_own_target(body);
            (b.written_through, b.target_noted) = Default::default();
            r
        };
        let r = match with {
            Some(w) => self.with_ctes(w, body),
            None => body(self),
        };
        (self.written_through, self.target_noted) = (through, noted);
        r
    }

    /// The check options a row written to `t` through `view` meets, the innermost view's first: its own, then
    /// those of the views above that the statement was rewritten through (`written_through`), over `view`'s
    /// columns, or the table's.
    fn view_checks(&mut self, view: Option<&super::views::ViewBase>, t: &Arc<Table>) -> Result<Vec<(String, Expr)>> {
        let mut checks = view.map_or_else(Vec::new, |v| v.checks());
        let above = self.written_through.checks();
        for (name, cond) in above.iter().rev() {
            let mut rel = match view {
                Some(v) => v.scope_rel(super::rules::TARGET_NAME),
                None => table_rel(t, super::rules::TARGET_NAME, None),
            };
            if view.is_none() && self.cat.tables.contains_key(&t.oid) {
                rel.sys_col = Some(t.columns.len());
            }
            checks.push((name.clone(), self.view_condition(rel, cond)?));
        }
        Ok(checks)
    }

    fn bind_insert_body(&mut self, s: &pb::InsertStmt) -> Result<(Plan, Vec<OutCol>)> {
        let rv = s.relation.as_ref().unwrap();
        let (t, view) = self.dml_target(rv, &["insert"], false)?;
        let alias = rv
            .alias
            .as_ref()
            .map(|a| ast::alias_name(a).name.to_string())
            .unwrap_or_else(|| {
                view.as_ref()
                    .map_or_else(|| t.name.clone(), |v| v.view.name.clone())
            });
        let overriding = pb::OverridingKind::try_from(s.r#override)
            .unwrap_or(pb::OverridingKind::OverridingNotSet);
        let over_system = overriding == pb::OverridingKind::OverridingSystemValue;
        let over_user = overriding == pb::OverridingKind::OverridingUserValue;
        let mut rules = self.statement_rules(&t)?;
        if let Some(v) = &view {
            v.defaults_insertable(&self.cat, "insert into", over_system || over_user)?;
        }
        self.apply_view_defaults(&mut rules, view.as_ref(), over_user)?;
        self.apply_defaults_above(&mut rules, view.as_ref(), (over_system, over_user))?;
        rules.view_checks = self.view_checks(view.as_ref(), &t)?;
        let rules = rules;

        // Target columns. An updatable view without a column list takes as many columns
        // as values are given (with one, fewer values fail first: `insert_targets`).
        // (A `*` there: as many as its query has columns, analyzed for it.)
        let mut analyzed = None;
        let given = match &view {
            Some(_) => {
                let sel = s.select_stmt.as_deref().and_then(|n| match inner(n) {
                    Some(NodeEnum::SelectStmt(sel)) => Some(sel.as_ref()),
                    _ => None,
                });
                match sel {
                    Some(sel) if is_plain_values(sel) => {
                        sel.values_lists.first().and_then(|l| match inner(l) {
                            Some(NodeEnum::List(items)) => Some(items.items.len()),
                            _ => None,
                        })
                    }
                    Some(sel) if s.cols.is_empty() && super::rules::has_star(sel) => {
                        let bound = self.in_sibling(|b| {
                            b.keep_unknown = true;
                            b.bind_select_stmt(sel)
                        })?;
                        Some(analyzed.insert(bound).1.len())
                    }
                    Some(sel) => Some(super::rules::first_arm(sel).target_list.len()),
                    None => Some(0),
                }
                .unwrap_or(0)
            }
            _ => 0,
        };
        let (mut target, paths, view_cols) =
            self.insert_targets(&s.cols, &t, view.as_ref(), given)?;
        let explicit_cols = !s.cols.is_empty();

        // Source rows.
        let sel = s.select_stmt.as_deref().and_then(|n| match inner(n) {
            Some(NodeEnum::SelectStmt(sel)) => Some(sel.as_ref()),
            _ => None,
        });
        let source = match sel {
            None => {
                // DEFAULT VALUES
                target.clear();
                Plan::One
            }
            // A rule action's VALUES, for each of the triggering statement's rows.
            Some(sel) if is_plain_values(sel) && super::rules::is_marked(&sel.from_clause) => {
                let (source, cols) = self.rule_values(
                    sel,
                    &target,
                    &paths,
                    &t,
                    &rules,
                    (over_system, over_user),
                    explicit_cols.then_some(s.cols.as_slice()),
                )?;
                target = cols;
                source
            }
            Some(sel) if is_plain_values(sel) => {
                let mut rows: Vec<Vec<Expr>> = Vec::new();
                let mut width = None;
                let mut merged = None;
                let mut srfs = Vec::new();
                for l in &sel.values_lists {
                    let Some(NodeEnum::List(items)) = inner(l) else {
                        continue;
                    };
                    // A single VALUES row may call set-returning functions.
                    let clause = if sel.values_lists.len() == 1 {
                        Clause::ValuesSingle
                    } else {
                        Clause::Values
                    };
                    // (`x.*` items stand for several: each expression's location.)
                    let (row, locs, found) = self.in_sibling(|b| {
                        let mut row = Vec::new();
                        let mut locs = Vec::new();
                        for item in &items.items {
                            let es = b.in_clause(clause, |b| b.bind_values_item(item))?;
                            locs.extend(std::iter::repeat_n(value_location(item), es.len()));
                            row.extend(es);
                        }
                        Ok((row, locs, std::mem::take(&mut b.level().st.srfs)))
                    })?;
                    if row.len() > target.len() {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "INSERT has more expressions than target columns",
                            ),
                            locs[target.len()],
                        ));
                    }
                    if explicit_cols && row.len() < target.len() {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "INSERT has more target columns than expressions",
                            ),
                            ast::location(&s.cols[row.len()]),
                        ));
                    }
                    if *width.get_or_insert(row.len()) != row.len() {
                        return Err(with_pos(
                            Error::new(code::SYNTAX_ERROR, "VALUES lists must all be the same length"),
                            locs.first().copied().unwrap_or(-1),
                        ));
                    }
                    srfs = found;
                    self.insert_locs = locs.clone();
                    let r = self.insert_row(row, &target, &paths, &t, &rules, over_system, over_user);
                    self.insert_locs.clear();
                    self.insert_domains.clear();
                    let (row, cols) = r?;
                    merged = Some(cols);
                    rows.push(row);
                }
                let w = width.unwrap_or(0);
                target.truncate(w);
                if let Some(cols) = merged {
                    target = cols;
                }
                if srfs.is_empty() {
                    Plan::Values {
                        rows,
                        ncols: target.len(),
                        rti: Default::default(),
                    }
                } else {
                    let tx = |e: Expr| {
                        super::select::replace_placeholders(e, &|p| {
                            if let Expr::Srf(j, t) = p {
                                Some(Expr::Col(*j, t.clone()))
                            } else {
                                None
                            }
                        })
                    };
                    let exprs = rows
                        .pop()
                        .unwrap_or_default()
                        .into_iter()
                        .map(tx)
                        .collect::<Result<_>>()?;
                    Plan::ProjectSet {
                        input: Arc::new(Plan::One),
                        exprs,
                        srfs,
                    }
                }
            }
            Some(sel) => {
                // Untyped literals in the select list take the target columns' types.
                let (plan, cols) = match analyzed.take() {
                    Some(bound) => bound,
                    None => self.in_sibling(|b| {
                        b.keep_unknown = true;
                        b.bind_select_stmt(sel)
                    })?,
                };
                if cols.len() > target.len() {
                    let loc = sel
                        .target_list
                        .get(target.len())
                        // (Past a `*`, which stands for several.)
                        .or(sel.target_list.last())
                        .map(ast::location)
                        .unwrap_or(-1);
                    return Err(with_pos(
                        Error::new(
                            code::SYNTAX_ERROR,
                            "INSERT has more expressions than target columns",
                        ),
                        loc,
                    ));
                }
                if explicit_cols && cols.len() < target.len() {
                    return Err(with_pos(
                        Error::new(
                            code::SYNTAX_ERROR,
                            "INSERT has more target columns than expressions",
                        ),
                        ast::location(&s.cols[cols.len()]),
                    ));
                }
                target.truncate(cols.len());
                // (transformInsertStmt's hack: an unknown-typed constant or parameter of the
                // select list is copied up as it is, not read as the subquery's output, so
                // coercing it to the column's type makes a constant of that type.)
                // (Under the ORDER BY / LIMIT that keep it: `INSERT ... SELECT id, $1 FROM u
                // ORDER BY id` types $1 as its column, Drizzle.)
                fn unknown_output(plan: &Plan, i: usize) -> Option<Expr> {
                    match plan {
                        Plan::Project { exprs, input } => match exprs.get(i)? {
                            e @ (Expr::Const(_, DataType::Unknown) | Expr::Param(_, DataType::Unknown)) => {
                                Some(e.clone())
                            }
                            Expr::Col(j, DataType::Unknown) => unknown_output(input, *j),
                            _ => None,
                        },
                        Plan::Sort { input, .. } | Plan::Limit { input, .. } => unknown_output(input, i),
                        _ => None,
                    }
                }
                // (A plain SELECT is pulled up into the INSERT, pull_up_subqueries: a
                // constant of its select list is then coerced as a constant, folded,
                // `'0'::numeric`; not one under a grouping, ORDER BY, LIMIT, DISTINCT.)
                fn pulled_up_const(plan: &Plan, i: usize) -> Option<Expr> {
                    match plan {
                        Plan::Project { exprs, input }
                            if matches!(&**input, Plan::One | Plan::Scan(_) | Plan::Filter { .. } | Plan::Join { .. }) =>
                        {
                            exprs.get(i).filter(|e| matches!(e, Expr::Const(..))).cloned()
                        }
                        _ => None,
                    }
                }
                let literal = |i: usize| unknown_output(&plan, i).or_else(|| pulled_up_const(&plan, i));
                let vals = cols
                    .iter()
                    .enumerate()
                    .map(|(i, c)| literal(i).unwrap_or_else(|| Expr::Col(i, c.ty.clone())))
                    .collect();
                // (A set operation's columns are at its leftmost leaf's: transformSetOperationStmt.)
                let mut leaf: &pb::SelectStmt = sel;
                while let Some(l) = leaf.larg.as_deref() {
                    leaf = l;
                }
                self.insert_domains = cols.iter().map(|c| c.domain).collect();
                self.insert_locs = leaf
                    .target_list
                    .iter()
                    .map(|n| match inner(n) {
                        Some(NodeEnum::ResTarget(rt)) => {
                            rt.val.as_deref().map_or(rt.location, value_location)
                        }
                        _ => -1,
                    })
                    .collect();
                let r = self.insert_row(vals, &target, &paths, &t, &rules, over_system, over_user);
                self.insert_locs.clear();
                self.insert_domains.clear();
                // (A value of a domain is named by it: the row's columns are bare here.)
                let (exprs, merged) = r.map_err(|mut e| {
                    let of = cols.iter().zip(&target).find_map(|(c, &k)| {
                        let named = format!("column \"{}\" is of type ", t.columns[k].name);
                        c.domain.filter(|_| e.code == code::DATATYPE_MISMATCH && e.message.starts_with(&named)).map(|d| (c, d))
                    });
                    if let Some((c, d)) = of
                        && let Some(at) = e.message.rfind(" but expression is of type ")
                    {
                        e.message.truncate(at);
                        e.message += &format!(" but expression is of type {}", self.cat.format_type(&c.ty.without_typmod(), Some(d), &self.ctx.search_path));
                    }
                    e
                })?;
                target = merged;
                super::optimize::project(plan, exprs)
            }
        };

        match &view {
            Some(v) => {
                let idx = self.require_target(v.view.oid, crate::catalog::acl::INSERT);
                self.note_target_cols(idx, &view_cols, true);
                self.require_view_layers(v, crate::catalog::acl::INSERT, Some((&view_cols, true)));
            }
            None => {
                let idx = self.require_target(t.oid, crate::catalog::acl::INSERT);
                self.note_target_cols(idx, &target, true);
            }
        }
        // Whether the row written has its system columns. (A statement on a view can't name them, the view does.)
        let sys = view.as_ref().map_or_else(|| self.want_sys || self.virtual_reads_tableoid(&t), |v| v.reads_sys());
        // ON CONFLICT and RETURNING see the target table (or view) under its alias.
        let mut rel = match &view {
            Some(v) => v.scope_rel(&alias),
            None => table_rel(&t, &alias, None),
        };
        rel.target = true;
        // (Under its own name, `schema.table.col` reaches it too, as in UPDATE / DELETE.)
        match &view {
            Some(v) if alias == v.view.name => {
                rel.schema = Some(self.cat.schema_name(v.view.schema).to_string())
            }
            None if alias == t.name => rel.schema = Some(self.cat.schema_name(t.schema).to_string()),
            _ => {}
        }
        let saved = std::mem::replace(
            &mut self.level().scope,
            Scope {
                rels: vec![rel.clone()],
            },
        );
        #[allow(clippy::type_complexity)]
        let r = (|| -> Result<(Option<OnConflict>, Vec<Expr>, Vec<OutCol>, Option<OldNew>)> {
            let oc = match &s.on_conflict_clause {
                Some(oc) => Some(self.bind_on_conflict(oc, &t, &rel, view.as_ref(), sys)?),
                None => None,
            };
            if sys && view.is_none() {
                self.level().scope.rels[0].sys_col = Some(t.columns.len());
            }
            let width = t.columns.len()
                + if sys {
                    crate::exec::scan::NUM_SYS_COLS
                } else {
                    0
                };
            // EXCLUDED is in the range table but can't be referenced from RETURNING.
            let k = self.unreachable.len();
            if s.on_conflict_clause.as_ref().is_some_and(|c| {
                c.action == pb::OnConflictAction::OnconflictUpdate as i32
            }) {
                self.unreachable.push(table_rel(&t, "excluded", None).as_excluded());
            }
            let r = self.bind_returning(&s.returning_clause, (&alias, width, 0, t.columns.len(), sys));
            self.unreachable.truncate(k);
            let (returning, cols, old_new) = r?;
            Ok((oc, returning, cols, old_new))
        })();
        self.level().scope = saved;
        // (SELECT is needed on the target, so its SELECT policies apply, to read it in RETURNING and for
        // what ON CONFLICT names: transformOnConflictArbiter.)
        let reads_target = self.reads_target() || s.on_conflict_clause.as_ref().is_some_and(|c| c.infer.is_some());
        let (on_conflict, returning, cols, old_new) = r?;
        let mut rules = rules;
        if let Some(OnConflict { action: ConflictAction::Update { sets, .. }, .. }) = &on_conflict {
            rules.assigned(|i| sets.iter().any(|s| s.0 == i));
        }
        self.as_target_role(view.as_ref(), |b| {
            if b.rls_enabled(&t)? {
                b.rls_checks(&t, super::rls::INSERT, false, false, &mut rules.rls_checks)?;
                if reads_target {
                    b.rls_checks(&t, super::rls::SELECT, true, false, &mut rules.rls_checks)?;
                }
            }
            Ok(())
        })?;
        if let Some(v) = &view {
            self.require_view_bodies(v, true);
        }
        self.needs_defaults(&rules, &target)?;
        let plan_checks = rules.view_checks.clone();
        let plan = InsertPlan {
            rules,
            source: Arc::new(source),
            target,
            values_domains_first: sel.is_some_and(|sel| is_plain_values(sel) && sel.values_lists.len() > 1),
            on_conflict,
            returning,
            old_new,
            overriding_system: over_system,
            overriding_user: over_user,
            sys,
            route: leaf_view_checks(self.partition_routing(&t)?, &plan_checks),
            copy: None,
            // (Through an updatable view: its relation's alias in the view.)
            alias: match &view {
                Some(v) => v.base_alias(),
                None => ast::shown_alias(rv),
            },
        };
        Ok((Plan::Insert(Box::new(plan)), cols))
    }

    /// INSERT target columns: (columns, each one's subscripts / field names with its
    /// position, and for an updatable view the view columns named). Without a column list,
    /// every column (a view: its first `given`).
    #[allow(clippy::type_complexity)]
    fn insert_targets(
        &mut self,
        cols: &[Node],
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        given: usize,
    ) -> Result<(Vec<usize>, Vec<(Vec<Node>, i32)>, Vec<usize>)> {
        let mut target: Vec<usize> = Vec::new();
        // Per target: its subscripts / field names (`INSERT INTO t (a[1]) ...`).
        let mut paths: Vec<(Vec<Node>, i32)> = Vec::new();
        // An updatable view's columns map onto base columns; computed ones can't be written.
        let mut view_cols: Vec<usize> = Vec::new();
        if let Some(v) = view {
            let verb = if self.in_merge {
                "merge into"
            } else {
                "insert into"
            };
            // The columns written, checked view by view as `rewriteTargetView` does.
            let required: Vec<usize> = if cols.is_empty() {
                (0..given.min(v.cols.len())).collect()
            } else {
                cols.iter()
                    .filter_map(|c| match inner(c) {
                        Some(NodeEnum::ResTarget(rt)) => {
                            v.cols.iter().position(|x| x.name == rt.name)
                        }
                        _ => None,
                    })
                    .collect()
            };
            let nonupd = |name: &str| {
                let (view, col, why) = v.first_not_updatable(&required).unwrap_or_else(|| {
                    (v.view.name.clone(), name.to_string(), super::views::NON_COLUMN)
                });
                Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("cannot {verb} column \"{col}\" of view \"{view}\""),
                )
                .detail(why)
            };
            // Two view columns over one base column (`rewriteTargetListIU`).
            let twice = |b: usize| {
                Error::new(
                    code::SYNTAX_ERROR,
                    format!("multiple assignments to same column \"{}\"", t.columns[b].name),
                )
            };
            // (Fewer values than the columns named: parse analysis's error
            // (transformInsertRow) comes before the rewriter's (rewriteTargetView).)
            let fewer = || {
                with_pos(
                    Error::new(code::SYNTAX_ERROR, "INSERT has more target columns than expressions"),
                    ast::location(&cols[given]),
                )
            };
            if cols.is_empty() {
                for (k, c) in v.cols.iter().enumerate().take(given.min(v.cols.len())) {
                    let Some(b) = c.base else {
                        return Err(nonupd(&c.name));
                    };
                    if target.contains(&b) {
                        return Err(twice(b));
                    }
                    target.push(b);
                    view_cols.push(k);
                }
            } else {
                for c in cols {
                    let Some(NodeEnum::ResTarget(rt)) = inner(c) else {
                        continue;
                    };
                    let Some(k) = v.cols.iter().position(|c| c.name == rt.name) else {
                        return Err(with_pos(
                            Error::new(
                                code::UNDEFINED_COLUMN,
                                format!(
                                    "column \"{}\" of relation \"{}\" does not exist",
                                    rt.name, v.view.name
                                ),
                            ).routine_at("checkInsertTargets", 1068),
                            rt.location,
                        ));
                    };
                    self.note_written(rt.location, v.view.oid, k);
                    let Some(i) = v.cols[k].base else {
                        if given > 0 && given < cols.len() {
                            return Err(fewer());
                        }
                        return Err(nonupd(&rt.name));
                    };
                    if let Some(p) = target.iter().position(|c| *c == i)
                        && view_cols.get(p) != Some(&k)
                        && (rt.indirection.is_empty() || paths[p].0.is_empty())
                    {
                        return Err(twice(i));
                    }
                    if let Some(p) = target.iter().position(|c| *c == i)
                        && (rt.indirection.is_empty() || paths[p].0.is_empty())
                    {
                        return Err(with_pos(
                            Error::new(
                                code::DUPLICATE_COLUMN,
                                format!("column \"{}\" specified more than once", rt.name),
                            ),
                            rt.location,
                        ));
                    }
                    target.push(i);
                    view_cols.push(k);
                    paths.push((rt.indirection.clone(), rt.location));
                }
            }
        } else if cols.is_empty() {
            target = t.live_columns().map(|(i, _)| i).collect();
        } else {
            for c in cols {
                let Some(NodeEnum::ResTarget(rt)) = inner(c) else {
                    continue;
                };
                let Some(i) = t.column_index(&rt.name) else {
                    return Err(with_pos(
                        Error::new(
                            code::UNDEFINED_COLUMN,
                            format!(
                                "column \"{}\" of relation \"{}\" does not exist",
                                rt.name, t.name
                            ),
                        ).routine_at("checkInsertTargets", 1068),
                        rt.location,
                    ));
                };
                // `(a[1], a[2])` may name a column more than once; otherwise it's an error.
                if let Some(p) = target.iter().position(|c| *c == i)
                    && (rt.indirection.is_empty() || paths[p].0.is_empty())
                {
                    return Err(with_pos(
                        Error::new(
                            code::DUPLICATE_COLUMN,
                            format!("column \"{}\" specified more than once", rt.name),
                        ),
                        rt.location,
                    ));
                }
                self.note_written(rt.location, t.oid, i);
                // `INSERT INTO t (c.f, a[1])` assigns into a NULL constant of the column's
                // type (transformAssignedExpr), which the statement then depends on.
                if !rt.indirection.is_empty() && self.deps.is_some() {
                    let oid = crate::catalog::system::type_oid(&self.cat, &t.columns[i].ty);
                    if self.cat.user_type_name(oid).is_some()
                        && let Some(deps) = &mut self.deps
                        && !deps.contains(&(1247, oid))
                    {
                        deps.push((1247, oid));
                    }
                }
                target.push(i);
                paths.push((rt.indirection.clone(), rt.location));
            }
        }
        Ok((target, paths, view_cols))
    }

    /// One value for target column `col`: DEFAULT, identity and generated-column rules, then
    /// assignment coercion.
    fn insert_value(
        &mut self,
        e: Expr,
        t: &Table,
        rules: &TableRules,
        col: usize,
        over_system: bool,
        over_user: bool,
    ) -> Result<Expr> {
        let c = &t.columns[col];
        let is_default = matches!(e, Expr::Default(_));
        if c.generated.is_some() {
            if !is_default {
                return Err(Error::new(
                    code::GENERATED_ALWAYS,
                    format!(
                        "cannot insert a non-DEFAULT value into column \"{}\"",
                        c.name
                    ),
                )
                .detail(format!("Column \"{}\" is a generated column.", c.name)));
            }
            return Ok(Expr::null(c.ty.clone()));
        }
        if is_default || (over_user && c.identity.is_some()) {
            self.needs_default(rules, col)?;
            return Ok(rules.defaults[col]
                .clone()
                .unwrap_or_else(|| Expr::null(c.ty.clone())));
        }
        if c.identity == Some(Identity::Always) && !over_system {
            return Err(Error::new(
                code::GENERATED_ALWAYS,
                format!(
                    "cannot insert a non-DEFAULT value into column \"{}\"",
                    c.name
                ),
            )
            .detail(format!(
                "Column \"{}\" is an identity column defined as GENERATED ALWAYS.",
                c.name
            ))
            .hint("Use OVERRIDING SYSTEM VALUE to override."));
        }
        Self::record_to_composite(&e, &c.ty)?;
        let Some(domain) = c.domain else {
            return self.coerce_assign(e, &c.ty, &c.name);
        };
        let lit = e.clone();
        let out = self.coerce_assign_to(e, &c.ty, Some(domain), &c.name)?;
        self.literal_domain_check(&lit, out, Some(domain))
    }

    fn bind_on_conflict(
        &mut self,
        oc: &pb::OnConflictClause,
        t: &Arc<Table>,
        rel: &ScopeRel,
        view: Option<&super::views::ViewBase>,
        sys: bool,
    ) -> Result<OnConflict> {
        let action = pb::OnConflictAction::try_from(oc.action)
            .unwrap_or(pb::OnConflictAction::OnconflictNothing);
        let infer = oc.infer.clone();
        if let (Some(v), Some(inf)) = (view, infer.as_deref()) {
            // (The view is the relation asked for the constraint, and has none.)
            if !inf.conname.is_empty() {
                return Err(Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("constraint \"{}\" for table \"{}\" does not exist", inf.conname, v.view.name),
                ));
            }
        }
        let n = t.columns.len();
        // EXCLUDED: the proposed row (through a view: the view's columns over it).
        let excluded = Scope {
            rels: vec![match view {
                Some(v) => {
                    // (It has no system columns.)
                    let mut r = v.scope_rel("excluded").as_excluded();
                    for c in r.cols.iter_mut().filter(|c| c.expr.columns().iter().any(|i| *i >= n)) {
                        c.expr = Expr::null(c.expr.ty());
                    }
                    r
                }
                None => table_rel(t, "excluded", None).as_excluded(),
            }],
        }
        .shifted(n)
        .rels
        .pop()
        .unwrap();
        // The inference clause is analyzed first (with EXCLUDED in the range table for DO
        // UPDATE); the arbiter indexes are inferred when the statement is planned, after
        // the rest of it is analyzed.
        let inferred = match &infer {
            None => {
                if action == pb::OnConflictAction::OnconflictUpdate {
                    return Err(with_pos(
                        Error::new(code::SYNTAX_ERROR, "ON CONFLICT DO UPDATE requires inference specification or constraint name")
                            .hint("For example, ON CONFLICT (column_name)."),
                        oc.location,
                    ));
                }
                None
            }
            Some(inf) => {
                let update = action == pb::OnConflictAction::OnconflictUpdate;
                let k = self.unreachable.len();
                if update {
                    self.unreachable.push(excluded.clone());
                }
                let r = self.infer_elements(inf, t, view, rel, update);
                self.unreachable.truncate(k);
                Some(r?)
            }
        };
        let action = match action {
            pb::OnConflictAction::OnconflictUpdate => {
                // (The existing row's system columns follow EXCLUDED's columns in the row the
                // action's expressions are evaluated over; EXCLUDED has none.)
                let mut existing = rel.clone();
                if sys && view.is_none() {
                    existing.sys_col = Some(2 * n);
                }
                if let Some(v) = view.and_then(|v| v.at(2 * n)) {
                    existing.cols = v.scope_rel(&rel.alias).cols;
                }
                let scope = Scope {
                    rels: vec![existing, excluded],
                };
                let saved = std::mem::replace(&mut self.level().scope, scope);
                let saved_conflict = std::mem::replace(&mut self.in_conflict, true);
                // (EXCLUDED's target list, exclRelTlist, names every column.)
                if self.deps.is_some() {
                    t.live_columns().filter(|(i, _)| self.knows_column(t.oid, *i as i16 + 1)).map(|x| x.0).collect::<Vec<_>>().into_iter().for_each(|i| self.note_col(t.oid, i as i16 + 1));
                }
                let r = (|| -> Result<ConflictAction> {
                    let sets = self.bind_set_list(&oc.target_list, t, view, 0)?;
                    let set_cols: Vec<usize> = sets.iter().map(|s| s.0).collect();
                    match view {
                        // Through a view: UPDATE on it, and under it as each view's owner,
                        // who reads all it mentions there.
                        Some(v) => {
                            let vcols: Vec<usize> = set_cols
                                .iter()
                                .filter_map(|b| v.cols.iter().position(|c| c.base == Some(*b)))
                                .collect();
                            let idx = self.require_target(v.view.oid, crate::catalog::acl::UPDATE);
                            self.note_target_cols(idx, &vcols, false);
                            self.require_view_layers(
                                v,
                                crate::catalog::acl::UPDATE,
                                Some((&vcols, false)),
                            );
                            self.require_view_reads(v);
                        }
                        None => {
                            let idx = self.require_target(t.oid, crate::catalog::acl::UPDATE);
                            self.note_target_cols(idx, &set_cols, false);
                        }
                    }
                    let filter = match oc.where_clause.as_deref() {
                        Some(w) => {
                            // (No condition of a FROM clause's: no sub-select of it is made a join.)
                            let e = self.in_condition(Clause::Where, false, |b| b.bind_expr(w))?;
                            Some(self.coerce_bool_at(e, "WHERE", w)?)
                        }
                        None => None,
                    };
                    let (mut rls_existing, mut rls_new) = (Vec::new(), Vec::new());
                    // (SELECT's too: what the clause infers its index from is read.)
                    self.as_target_role(view, |b| {
                        use super::rls::{SELECT, UPDATE};
                        if b.rls_enabled(t)? {
                            b.rls_checks(t, UPDATE, true, true, &mut rls_existing)?;
                            b.rls_checks(t, SELECT, true, true, &mut rls_existing)?;
                            b.rls_checks(t, UPDATE, false, false, &mut rls_new)?;
                            b.rls_checks(t, SELECT, true, false, &mut rls_new)?;
                        }
                        Ok(())
                    })?;
                    Ok(ConflictAction::Update {
                        sets,
                        filter,
                        rls_existing,
                        rls_new,
                    })
                })();
                self.level().scope = saved;
                self.in_conflict = saved_conflict;
                r?
            }
            _ => ConflictAction::Nothing,
        };
        let arbiters = match inferred {
            None => Vec::new(),
            Some(Inferred::Indexes(v)) => v,
            Some(Inferred::Elems(elems, where_)) => {
                self.infer_arbiters(t, &elems, where_.as_ref())?
            }
        };
        Ok(OnConflict { arbiters, action })
    }

    /// The column list or SET at `loc` of the text being recorded names column `i` of relation `rel`, a table or a view.
    fn note_written(&mut self, loc: i32, rel: u32, i: usize) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.targets.push((loc, rel, i as i16 + 1));
        }
    }

    /// transformOnConflictArbiter: the named constraint's index, or the inference elements
    /// and WHERE clause.
    fn infer_elements(
        &mut self,
        inf: &pb::InferClause,
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        rel: &ScopeRel,
        update: bool,
    ) -> Result<Inferred> {
        if !inf.conname.is_empty() {
            let con = self.arbiter_constraint(t, &inf.conname)?;
            // The constrained columns are read (SELECT), as if named.
            let con_index = match con.kind {
                ConstraintKind::PrimaryKey { index }
                | ConstraintKind::Unique { index }
                | ConstraintKind::Exclusion { index, .. } => Some(index),
                _ => None,
            };
            if let Some(ix) = con_index.and_then(|o| self.cat.indexes.get(&o).cloned()) {
                // (infer_arbiter_indexes, the planner's, leaves an INVALID one out.)
                if !ix.valid && !self.unplanned {
                    return Err(no_arbiter());
                }
                for c in &ix.columns {
                    if let IndexKey::Column(i) = c.key {
                        self.note_col_of(true, t.oid, i as i16 + 1);
                    }
                }
            }
            return match con.kind {
                ConstraintKind::PrimaryKey { index } | ConstraintKind::Unique { index } => {
                    Ok(Inferred::Indexes(vec![index]))
                }
                ConstraintKind::Exclusion { .. } if update => Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    "ON CONFLICT DO UPDATE not supported with exclusion constraints",
                )),
                ConstraintKind::Exclusion { index, .. } => Ok(Inferred::Indexes(vec![index])),
                _ => Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    "constraint in ON CONFLICT clause has no associated index",
                )),
            };
        }
        // Columns / expressions named in the inference clause, each with the collation and
        // btree operator class it asks for.
        let mut elems: Vec<InferElem> = Vec::new();
        let saved = std::mem::replace(&mut self.level().scope, Scope { rels: vec![rel.clone()] });
        let mut where_ = None;
        let r = (|| -> Result<()> {
            for (at, e) in inf.index_elems.iter().enumerate() {
                let Some(NodeEnum::IndexElem(ie)) = inner(e) else {
                    continue;
                };
                let ex = if !ie.name.is_empty() {
                    // (A column reference at the inference clause's location: of an updatable view, its column.)
                    let found = match view {
                        Some(v) => v.cols.iter().position(|c| c.name == ie.name).map(|k| (v.view.oid, k)),
                        None => t.column_index(&ie.name).map(|i| (t.oid, i)),
                    };
                    let Some((of, k)) = found else {
                        return Err(self.missing_column(None, &ie.name, inf.location));
                    };
                    self.note_col_of(true, of, k as i16 + 1);
                    if let Some(log) = self.ref_log() {
                        log.infers.push((inf.location, at, of, k as i16 + 1));
                    }
                    match view.map(|v| &v.cols[k]) {
                        Some(c) if c.base.is_none() => c.expr.clone(),
                        c => {
                            let i = c.and_then(|c| c.base).unwrap_or(k);
                            if view.is_some() {
                                self.note_col_of(true, t.oid, i as i16 + 1);
                            }
                            Expr::Col(i, t.columns[i].ty.clone())
                        }
                    }
                } else {
                    self.in_clause(Clause::IndexExpr, |b| {
                        b.bind_expr(ie.expr.as_deref().unwrap())
                    })?
                };
                let coll = match super::ast::names(&ie.collation) {
                    n if n.is_empty() => None,
                    n => self.named_collation(&n).map_err(|e| super::ast::with_pos(e, inf.location))?.map(|c| crate::types::collation::identity(&c)),
                };
                let opclass = if ie.opclass.is_empty() {
                    None
                } else {
                    let parts = super::ast::names(&ie.opclass);
                    let c = self
                        .named_opclass(&parts)?
                        .ok_or_else(|| {
                            Error::new(
                                code::UNDEFINED_OBJECT,
                                format!(
                                    "operator class \"{}\" does not exist for access method \"btree\"",
                                    parts.join(".")
                                ),
                            )
                        })?;
                    Some((c.family, c.intype))
                };
                elems.push(InferElem { expr: ex, coll, opclass });
            }
            if let Some(w) = inf.where_clause.as_deref() {
                let e = self.in_clause(Clause::Where, |b| b.bind_expr(w))?;
                where_ = Some(self.coerce_bool_at(e, "WHERE", w)?);
            }
            Ok(())
        })();
        self.level().scope = saved;
        r?;
        Ok(Inferred::Elems(elems, where_))
    }

    /// Constraint `name` of `t`, a conflict target.
    pub(crate) fn arbiter_constraint<'t>(&mut self, t: &'t Table, name: &str) -> Result<&'t crate::catalog::Constraint> {
        use super::decisions::{Answer, Ask, Mode, gone};
        let ask = Ask::Constraint { rel: t.oid, name: name.to_string() };
        let con = match &self.mode {
            Mode::Stored(d) => {
                let Answer::User(oid) = d.answer(&ask)? else {
                    return Err(crate::error::internal("a stored definition doesn't know its constraint"));
                };
                t.constraints.iter().find(|c| c.oid == *oid).ok_or_else(|| gone("constraint", *oid))?
            }
            _ => t.constraints.iter().find(|c| c.name == name).ok_or_else(|| {
                Error::new(code::UNDEFINED_OBJECT, format!("constraint \"{name}\" for table \"{}\" does not exist", t.name))
            })?,
        };
        if matches!(self.mode, Mode::Record(_)) {
            self.write_down(ask, Answer::User(con.oid))?;
        }
        if let Some(deps) = &mut self.deps {
            deps.push((crate::catalog::depend::CONSTRAINT, con.oid));
        }
        Ok(con)
    }

    /// infer_arbiter_indexes: the unique indexes the inference elements and WHERE clause
    /// pick out.
    fn infer_arbiters(
        &mut self,
        t: &Arc<Table>,
        elems: &[InferElem],
        where_: Option<&Expr>,
    ) -> Result<Vec<u32>> {
        // (By the planner: a statement that is only analyzed, to be stored, printed or for what it depends on, may
        // have none. `Binder::stand_in` for a rename.)
        let making = self.rule_validate || matches!(self.mode, super::decisions::Mode::Record(_));
        if making || self.following || self.unplanned || self.deparse {
            return Ok(Vec::new());
        }
        let ixs = self.bound_indexes(t)?;
        let infer_cols: std::collections::BTreeSet<usize> = elems
            .iter()
            .filter_map(|e| match e.expr {
                Expr::Col(i, _) => Some(i),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        for bix in &ixs {
            if !bix.index.unique || !bix.index.valid {
                continue;
            }
            let ncols = bix.index.columns.len().min(bix.keys.len());
            let plain: std::collections::BTreeSet<usize> = bix.index.columns[..ncols]
                .iter()
                .filter_map(|c| match c.key {
                    IndexKey::Column(i) => Some(i),
                    IndexKey::Expr(_) => None,
                })
                .collect();
            // Non-expression attributes must match.
            if plain != infer_cols {
                continue;
            }
            let idx_exprs: Vec<&Expr> = (0..ncols)
                .filter(|&k| matches!(bix.index.columns[k].key, IndexKey::Expr(_)))
                .map(|k| &bix.keys[k])
                .collect();
            let am = crate::catalog::system::access_method_oid(&bix.index.method);
            // infer_collation_opclass_match: some index attribute matches the element and
            // the collation / operator class it asks for.
            let coll_opclass_ok = |e: &InferElem| {
                if e.coll.is_none() && e.opclass.is_none() {
                    return true;
                }
                (0..ncols).any(|k| {
                    let col = &bix.index.columns[k];
                    let key = &bix.keys[k];
                    if let Some((family, intype)) = e.opclass {
                        let oc = match col.opclass {
                            0 => self.cat.default_opclass(am, &key.ty()),
                            o => o,
                        };
                        match self.cat.opclass_info(oc) {
                            Some(c) if c.family == family && c.intype == intype => {}
                            _ => return false,
                        }
                    }
                    if let Some(want) = &e.coll {
                        let have = col.collation.clone().or_else(|| match col.key {
                            IndexKey::Column(i) => t.columns.get(i).and_then(|c| c.collation.clone()),
                            IndexKey::Expr(_) => None,
                        });
                        if have.as_deref().unwrap_or("default") != want {
                            return false;
                        }
                    }
                    match (&e.expr, &col.key) {
                        (Expr::Col(i, _), IndexKey::Column(j)) => i == j,
                        (_, IndexKey::Expr(_)) => !matches!(e.expr, Expr::Col(..)) && e.expr.same_as(key),
                        _ => false,
                    }
                })
            };
            let mut ok = true;
            for e in elems {
                if !coll_opclass_ok(e) {
                    ok = false;
                    break;
                }
                if matches!(e.expr, Expr::Col(..))
                    || e.coll.is_some()
                    || e.opclass.is_some()
                    || idx_exprs.iter().any(|x| x.same_as(&e.expr))
                {
                    continue;
                }
                ok = false;
                break;
            }
            // No cataloged expression may be missing from the inference clause.
            if !ok
                || idx_exprs
                    .iter()
                    .any(|x| !elems.iter().any(|e| e.expr.same_as(x)))
            {
                continue;
            }
            // A partial index's predicate must follow from the inference WHERE clause.
            if let Some(pred) = &bix.predicate {
                match where_ {
                    Some(w) if crate::sql::paths::predicate_implied_by(pred, w) => {}
                    _ => continue,
                }
            }
            out.push(bix.index.oid);
        }
        if out.is_empty() {
            // (infer_arbiter_indexes is the planner's: parse analysis alone, as PREPARE and
            // Parse do, doesn't look.)
            if self.unplanned {
                return Ok(out);
            }
            return Err(no_arbiter());
        }
        Ok(out)
    }

    /// `rls_checks` for a MERGE's target, through a view as what is under it is checked.
    fn merge_rls(
        &mut self,
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        cmd: char,
        force_using: bool,
        conflict: bool,
        out: &mut Vec<crate::sql::plan::RlsCheck>,
    ) -> Result<()> {
        self.as_target_role(view, |b| b.rls_checks(t, cmd, force_using, conflict, out))
    }

    /// `SET a = x, (b, c) = (y, z), d = DEFAULT`: (column, expression) pairs.
    /// `tgt`: the target's position in the scope.
    pub(crate) fn bind_set_list(
        &mut self,
        list: &[Node],
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        tgt: usize,
    ) -> Result<Vec<(usize, Expr)>> {
        let mut rules: Option<TableRules> = None;
        let mut sets: Vec<(usize, Expr)> = Vec::new();
        // Multi-column assignments share one bound subquery per source.
        let mut multi_cache: Option<Vec<Expr>> = None;
        let mut plain_cols: Vec<usize> = Vec::new();
        for item in list {
            let Some(NodeEnum::ResTarget(rt)) = inner(item) else {
                continue;
            };
            if let Some(v) = view
                && let Some(k) = v.cols.iter().position(|c| c.name == rt.name)
            {
                self.note_written(rt.location, v.view.oid, k);
            }
            let col = match view {
                // An updatable view's column: the base column under it.
                Some(v) => match v.cols.iter().position(|c| c.name == rt.name) {
                    Some(k) => v.cols[k].base.ok_or_else(|| {
                        let required: Vec<usize> = list
                            .iter()
                            .filter_map(|c| match inner(c) {
                                Some(NodeEnum::ResTarget(rt)) => {
                                    v.cols.iter().position(|x| x.name == rt.name)
                                }
                                _ => None,
                            })
                            .collect();
                        let (view, col, why) = v.first_not_updatable(&required).unwrap_or_else(
                            || (v.view.name.clone(), rt.name.clone(), v.cols[k].why),
                        );
                        let verb = if self.in_merge {
                            "merge into"
                        } else if self.in_conflict {
                            "insert into"
                        } else {
                            "update"
                        };
                        Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            format!("cannot {verb} column \"{col}\" of view \"{view}\""),
                        )
                        .detail(why)
                    })?,
                    None => {
                        return Err(with_pos(
                            Error::new(
                                code::UNDEFINED_COLUMN,
                                format!(
                                    "column \"{}\" of relation \"{}\" does not exist",
                                    rt.name, v.view.name
                                ),
                            ).routine_at("transformUpdateTargetList", 2589),
                            rt.location,
                        ));
                    }
                },
                None => {
                    match t.column_index(&rt.name) {
                        Some(i) => {
                            self.note_written(rt.location, t.oid, i);
                            i
                        }
                        None => {
                            let mut e = Error::new(
                                code::UNDEFINED_COLUMN,
                                format!(
                                    "column \"{}\" of relation \"{}\" does not exist",
                                    rt.name, t.name
                                ),
                            ).routine_at("transformUpdateTargetList", 2589);
                            if !rt.indirection.is_empty()
                                && self
                                    .scope()
                                    .rels
                                    .get(tgt)
                                    .is_some_and(|r| r.alias == rt.name)
                            {
                                e = e.hint("SET target columns cannot be qualified with the relation name.");
                            }
                            return Err(with_pos(e, rt.location));
                        }
                    }
                }
            };
            // `a[i] = x, a[j] = y` chain; anything else assigning a column twice is an error.
            let prior = sets.iter().position(|(c, _)| *c == col);
            if let Some(p) = prior
                && (rt.indirection.is_empty()
                    || plain_cols.contains(&col)
                    || !(matches!(sets[p].1, Expr::Assign { .. })
                        || matches!(&sets[p].1, Expr::Call(d, ..) if d.name == "subscript" && d.oid == 0)))
            {
                // (Through a view: the base column's name.)
                let name = if view.is_some() {
                    t.columns[col].name.clone()
                } else {
                    rt.name.clone()
                };
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    format!("multiple assignments to same column \"{name}\""),
                ));
            }
            if rt.indirection.is_empty() {
                plain_cols.push(col);
            }
            let c = &t.columns[col];
            let val = rt.val.as_deref().unwrap();
            let e = match inner(val) {
                Some(NodeEnum::MultiAssignRef(m)) => {
                    let src = m.source.as_deref().unwrap();
                    match inner(src) {
                        // `ROW(t.*)`: the row's fields, `.*` expanded (transformRowExpr).
                        Some(NodeEnum::RowExpr(r))
                            if r.args.iter().any(|a| {
                                matches!(inner(a), Some(NodeEnum::ColumnRef(c))
                                    if c.fields.last().is_some_and(|f| matches!(inner(f), Some(NodeEnum::AStar(_)))))
                            }) =>
                        {
                            if m.colno == 1 || multi_cache.is_none() {
                                let row = self.in_clause(Clause::UpdateSet, |b| b.bind_expr(src))?;
                                let fields = match row {
                                    Expr::Row(args, _) => args,
                                    e => vec![e],
                                };
                                if fields.len() as i32 != m.ncolumns {
                                    return Err(with_pos(
                                        Error::new(
                                            code::SYNTAX_ERROR,
                                            "number of columns does not match number of values",
                                        ),
                                        r.location,
                                    ));
                                }
                                multi_cache = Some(fields);
                            }
                            multi_cache.as_ref().unwrap()[m.colno as usize - 1].clone()
                        }
                        Some(NodeEnum::RowExpr(r)) => {
                            if r.args.len() as i32 != m.ncolumns {
                                return Err(with_pos(
                                    Error::new(
                                        code::SYNTAX_ERROR,
                                        "number of columns does not match number of values",
                                    ),
                                    r.location,
                                ));
                            }
                            self.in_clause(Clause::UpdateSet, |b| {
                                b.bind_expr(&r.args[m.colno as usize - 1])
                            })?
                        }
                        Some(NodeEnum::SubLink(_)) => {
                            if m.colno == 1 || multi_cache.is_none() {
                                let Some(NodeEnum::SubLink(sl)) = inner(src) else {
                                    unreachable!()
                                };
                                let (plan, cols, params) =
                                    self.bind_subquery(sl.subselect.as_deref().unwrap())?;
                                if cols.len() as i32 != m.ncolumns {
                                    return Err(with_pos(
                                        Error::new(
                                            code::SYNTAX_ERROR,
                                            "number of columns does not match number of values",
                                        ),
                                        sl.location,
                                    ));
                                }
                                // One subquery (a MULTIEXPR SubPlan, run once per row), each
                                // column a field of its row.
                                let id = self.fresh_id();
                                let one = cols.len() == 1;
                                let sq = Expr::Subquery(Box::new(crate::sql::expr::Subquery {
                                    id,
                                    kind: crate::sql::expr::SubqueryKind::Scalar,
                                    plan: plan.clone(),
                                    params: params.clone(),
                                    left: vec![],
                                    ops: vec![],
                                    ty: if one { cols[0].ty.clone() } else { DataType::Record },
                                    func: None,
                                    call: None,
                                    test_op: None,
                                    names: Default::default(),
                                    qual: false,
                                    tlist: false,
                                    joined: Default::default(),
                                    hashed: None,
                                }));
                                let exprs = if one {
                                    vec![sq]
                                } else {
                                    cols.iter()
                                        .enumerate()
                                        .map(|(i, oc)| {
                                            Expr::Field(Box::new(sq.clone()), i, oc.ty.clone())
                                        })
                                        .collect()
                                };
                                multi_cache = Some(exprs);
                            }
                            multi_cache.as_ref().unwrap()[m.colno as usize - 1].clone()
                        }
                        _ => {
                            return Err(with_pos(
                                Error::new(
                                    code::SYNTAX_ERROR,
                                    "source for a multiple-column UPDATE item must be a sub-SELECT or ROW() expression",
                                ),
                                ast::location(src),
                            ));
                        }
                    }
                }
                _ => self.in_clause(Clause::UpdateSet, |b| b.bind_expr(val))?,
            };
            // (DEFAULT is the relation's that is named.)
            let e = match view {
                Some(v) if matches!(e, Expr::Default(_)) && rt.indirection.is_empty() => self.set_view_default(v, &rt.name)?,
                _ => e,
            };
            let is_default = matches!(e, Expr::Default(_));
            if c.generated.is_some() && !is_default {
                return Err(Error::new(
                    code::GENERATED_ALWAYS,
                    format!("column \"{}\" can only be updated to DEFAULT", c.name),
                )
                .detail(format!("Column \"{}\" is a generated column.", c.name)));
            }
            if c.identity == Some(Identity::Always) && !is_default {
                return Err(Error::new(
                    code::GENERATED_ALWAYS,
                    format!("column \"{}\" can only be updated to DEFAULT", c.name),
                )
                .detail(format!(
                    "Column \"{}\" is an identity column defined as GENERATED ALWAYS.",
                    c.name
                )));
            }
            let e = if is_default && rt.indirection.is_empty() {
                if c.generated.is_some() {
                    // Recomputed anyway.
                    continue;
                }
                if rules.is_none() {
                    rules = Some(self.statement_rules(t)?);
                }
                self.needs_default(rules.as_ref().unwrap(), col)?;
                rules.as_ref().unwrap().defaults[col]
                    .clone()
                    .unwrap_or_else(|| Expr::null(c.ty.clone()))
            } else if rt.indirection.is_empty() {
                let lit = if c.domain.is_some() {
                    e.clone()
                } else {
                    Expr::bool(false)
                };
                // (transformAssignedExpr: a type mismatch points at the expression; of a
                // `(a, b) = (SELECT ...)`, at that column's expression in the sub-select.)
                let at = match inner(val) {
                    Some(NodeEnum::MultiAssignRef(m)) => match m.source.as_deref().and_then(inner) {
                        Some(NodeEnum::SubLink(sl)) => match sl.subselect.as_deref().and_then(inner) {
                            Some(NodeEnum::SelectStmt(sel)) => sel
                                .target_list
                                .get(m.colno as usize - 1)
                                .and_then(|t| match inner(t) {
                                    Some(NodeEnum::ResTarget(r)) => r.val.as_deref().map(ast::location),
                                    _ => None,
                                })
                                .unwrap_or(-1),
                            _ => -1,
                        },
                        _ => ast::location(val),
                    },
                    _ => ast::location(val),
                };
                Self::record_to_composite(&e, &c.ty).map_err(|x| with_pos(x, at))?;
                if c.domain.is_some() && self.domain_of(&e) != c.domain {
                    self.depend_on_type(&c.ty, c.domain);
                }
                let out = self.coerce_assign_to(e, &c.ty, c.domain, &c.name).map_err(|err| {
                    if err.position.is_none() && matches!(err.code, code::DATATYPE_MISMATCH | code::CANNOT_COERCE) {
                        with_pos(err, at)
                    } else {
                        err
                    }
                })?;
                self.literal_domain_check(&lit, out, c.domain)?
            } else {
                // (Through a view the scope has the view's columns, in its order.)
                let at = view.and_then(|v| v.cols.iter().position(|c| c.name == rt.name)).unwrap_or(col);
                let base = match prior {
                    Some(p) => sets.remove(p).1,
                    None => self.level().scope.rels[tgt].cols[at].expr.clone(),
                };
                self.in_clause(Clause::UpdateSet, |b| {
                    b.assign_path(base, &rt.indirection, e, &c.name, rt.location)
                })?
            };
            sets.push((col, e));
        }
        let st = std::mem::take(&mut self.level().st);
        if !st.aggs.is_empty() || !st.windows.is_empty() || !st.srfs.is_empty() {
            return Err(Error::new(
                code::GROUPING_ERROR,
                "aggregate functions are not allowed in UPDATE",
            ));
        }
        Ok(sets)
    }

    /// One source row's values for the INSERT targets: coerced, with `a[i]` / `c.f` targets
    /// folded into one value per column. Returns the values and their columns.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_row(
        &mut self,
        vals: Vec<Expr>,
        target: &[usize],
        paths: &[(Vec<Node>, i32)],
        t: &Arc<Table>,
        rules: &TableRules,
        over_system: bool,
        over_user: bool,
    ) -> Result<(Vec<Expr>, Vec<usize>)> {
        let mut cols: Vec<usize> = Vec::with_capacity(vals.len());
        let mut out: Vec<Expr> = Vec::with_capacity(vals.len());
        for (k, (e, &col)) in vals.into_iter().zip(target).enumerate() {
            let (path, loc) = paths
                .get(k)
                .map(|(p, l)| (p.as_slice(), *l))
                .unwrap_or_default();
            if path.is_empty() {
                let at = self.insert_locs.get(k).copied().unwrap_or(-1);
                let c = &t.columns[col];
                let is = self.insert_domains.get(k).copied().flatten().or_else(|| self.domain_of(&e));
                if c.domain.is_some() && c.domain != is && !matches!(e, Expr::Default(_)) {
                    self.depend_on_type(&c.ty, c.domain);
                }
                let v = self
                    .insert_value(e, t, rules, col, over_system, over_user)
                    .map_err(|err| {
                        if err.position.is_none() && matches!(err.code, code::DATATYPE_MISMATCH | code::CANNOT_COERCE) && at >= 0
                        {
                            with_pos(err, at)
                        } else {
                            err
                        }
                    })?;
                out.push(v);
                cols.push(col);
                continue;
            }
            let c = &t.columns[col];
            let pos = cols.iter().position(|x| *x == col);
            let base = match pos {
                Some(p) => out[p].clone(),
                None => Expr::null(c.ty.clone()),
            };
            let v = self.assign_path(base, path, e, &c.name, loc)?;
            match pos {
                Some(p) => out[p] = v,
                None => {
                    cols.push(col);
                    out.push(v);
                }
            }
        }
        Ok((out, cols))
    }

    /// A subscript of a jsonb target: an integer or text, an unknown literal as text.
    pub(crate) fn jsonb_subscript(&mut self, e: Expr, n: &Node) -> Result<Expr> {
        let implicit = |from: &DataType, to: &DataType| {
            from == to
                || crate::types::cast::cast_context(from, to)
                    == Some(crate::types::cast::CastContext::Implicit)
        };
        let et = e.ty();
        if matches!(et, DataType::Unknown) {
            self.coerce_implicit(e, &DataType::Text)
        } else if implicit(&et, &DataType::Int4) {
            self.coerce_implicit(e, &DataType::Int4)
        } else if implicit(&et, &DataType::Text) {
            self.coerce_implicit(e, &DataType::Text)
        } else {
            Err(with_pos(
                Error::new(
                    code::DATATYPE_MISMATCH,
                    format!("subscript type {} is not supported", et.display()),
                )
                .hint("jsonb subscript must be coercible to either integer or text."),
                ast::location(n),
            ))
        }
    }

    /// jsonb subscript assignment (jsonb_subscript_transform): each subscript an integer or
    /// text, the value jsonb.
    fn assign_jsonb_path(
        &mut self,
        base: Expr,
        path: &[Node],
        value: Expr,
        column: &str,
    ) -> Result<Expr> {
        let mut subs = Vec::with_capacity(path.len());
        for p in path {
            let Some(NodeEnum::AIndices(ix)) = inner(p) else {
                continue;
            };
            if ix.is_slice {
                let at = ix
                    .uidx
                    .as_deref()
                    .or(ix.lidx.as_deref())
                    .map_or(-1, ast::location);
                return Err(with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        "jsonb subscript does not support slices",
                    ),
                    at,
                ));
            }
            let Some(n) = ix.uidx.as_deref() else { continue };
            let e = self.bind_expr(n)?;
            subs.push((Some(self.jsonb_subscript(e, n)?), None, false));
        }
        let value = self.coerce_assign(value, &DataType::Jsonb, column)?;
        Ok(Expr::Assign {
            base: Box::new(base),
            subs,
            field: None,
            value: Box::new(value),
            ty: DataType::Jsonb,
        })
    }

    /// `base` with the element / slice / field named by `path` (a SET target's indirection)
    /// replaced by `value`.
    pub(crate) fn assign_path(
        &mut self,
        base: Expr,
        path: &[Node],
        value: Expr,
        column: &str,
        loc: i32,
    ) -> Result<Expr> {
        let Some(first) = path.first() else {
            let ty = base.ty();
            return self.coerce_assign(value, &ty, column);
        };
        if matches!(value, Expr::Default(_)) {
            let msg = if matches!(inner(first), Some(NodeEnum::String(_))) {
                "cannot set a subfield to DEFAULT"
            } else {
                "cannot set an array element to DEFAULT"
            };
            return Err(with_pos(Error::new(code::FEATURE_NOT_SUPPORTED, msg), loc));
        }
        let ty = base.ty();
        if let Some(NodeEnum::String(f)) = inner(first) {
            let DataType::Row(fields) = &ty else {
                return Err(with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "cannot assign to field \"{}\" of column \"{column}\" because its type {} is not a composite type",
                            f.sval,
                            ty.display()
                        ),
                    ),
                    loc,
                ));
            };
            let Some(i) = self.field_at(fields, &f.sval)? else {
                return Err(with_pos(
                    Error::new(
                        code::UNDEFINED_COLUMN,
                        format!(
                            "cannot assign to field \"{}\" of column \"{column}\" because there is no such column in data type {}",
                            f.sval,
                            ty.display()
                        ),
                    ),
                    loc,
                ));
            };
            // (A FieldStore depends on the composite type's relation's column.)
            if self.deps.is_some() {
                let col = (self.rowtype_attnums(fields.oid))
                    .and_then(|(rel, attnums)| Some((rel, *attnums.get(i)?)));
                self.note_rowtype_col(col);
            }
            let inner_base = Expr::Field(Box::new(base.clone()), i, fields[i].1.clone());
            let value = if path.len() == 1 {
                let fty = fields[i].1.clone();
                let field = f.sval.clone();
                let lit = matches!(value, Expr::Const(Value::Text(_), DataType::Unknown)).then(|| value.clone());
                let v = self.coerce_with(value, &fty, crate::types::cast::CastContext::Assignment, &|from| {
                    with_pos(
                        Error::new(
                            code::DATATYPE_MISMATCH,
                            format!(
                                "subfield \"{field}\" is of type {} but expression is of type {}",
                                fty.without_typmod().display(),
                                from
                            ),
                        )
                        .hint("You will need to rewrite or cast the expression."),
                        loc,
                    )
                })?;
                // (A field of a domain: what is assigned to it is coerced to the domain,
                // constraints and all; a literal for an array of one is read as that type.)
                match self.cat.row_field_domains(&fields).and_then(|d| d.get(i).copied().flatten()) {
                    Some(d) => match &lit {
                        Some(l) if self.cat.domain_type(d).is_some_and(|(_, array)| array) => self.literal_domain_check(l, v, Some(d))?,
                        _ => self.domain_check(v, d)?,
                    },
                    None => v,
                }
            } else {
                self.assign_path(inner_base, &path[1..], value, &f.sval, loc)?
            };
            return Ok(Expr::Assign {
                base: Box::new(base),
                subs: vec![],
                field: Some(i),
                value: Box::new(value),
                ty,
            });
        }
        // A run of subscripts.
        let n = path
            .iter()
            .take_while(|p| matches!(inner(p), Some(NodeEnum::AIndices(_))))
            .count();
        if matches!(ty, DataType::Jsonb) && n == path.len() {
            return self.assign_jsonb_path(base, path, value, column);
        }
        // A type whose SUBSCRIPT handler is native code (hstore): one text subscript, the
        // element assigned as text.
        if let Some(ns) = crate::ext::native_subscript(&self.cat, &ty) {
            let one = match path {
                [p] => match inner(p) {
                    Some(NodeEnum::AIndices(ix)) if !ix.is_slice => ix.uidx.as_deref(),
                    _ => None,
                },
                _ => None,
            };
            let Some(key) = one else {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("{} allows only one subscript", ns.what),
                ));
            };
            let at = super::ast::location(key);
            let key = self.bind_expr(key)?;
            let key = self.coerce_assign(key, &DataType::Text, column).map_err(|_| {
                with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!("{} subscript must have type text", ns.what),
                    ),
                    at,
                )
            })?;
            let col = column.to_string();
            let value = self.coerce_with(value, &DataType::Text, crate::types::cast::CastContext::Assignment, &|from| {
                with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "subscripted assignment to \"{col}\" requires type text but expression is of type {}",
                            from
                        ),
                    )
                    .hint("You will need to rewrite or cast the expression."),
                    loc,
                )
            })?;
            let def = super::expr::native_subscript_def(ns.assign, vec![ty.clone(), DataType::Text, DataType::Text], false);
            return Ok(Expr::Call(def, vec![base, key, value], ty));
        }
        let elem = match &ty {
            DataType::Array(elem) => (**elem).clone(),
            t if t.fixed_elem().is_some() => t.fixed_elem().unwrap(),
            _ => {
                return Err(with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "cannot subscript type {} because it does not support subscripting",
                            ty.display()
                        ),
                    ),
                    loc,
                ));
            }
        };
        let mut subs = Vec::with_capacity(n);
        for p in &path[..n] {
            let Some(NodeEnum::AIndices(ix)) = inner(p) else {
                unreachable!()
            };
            let mut idx = |n: &Option<Box<Node>>| -> Result<Option<Expr>> {
                let Some(n) = n.as_deref() else {
                    return Ok(None);
                };
                let e = self.bind_expr(n)?;
                Ok(Some(
                    self.coerce_assign(e, &DataType::Int4, column)
                        .map_err(|_| {
                            Error::new(
                                code::DATATYPE_MISMATCH,
                                "array subscript must have type integer",
                            )
                        })?,
                ))
            };
            let upper = idx(&ix.uidx)?;
            let lower = idx(&ix.lidx)?;
            subs.push(if ix.is_slice {
                (lower, upper, true)
            } else {
                (upper, None, false)
            });
        }
        let slice = subs.iter().any(|s| s.2);
        if slice && ty.fixed_elem().is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "slices of fixed-length arrays not implemented",
            ));
        }
        let target = if slice { ty.clone() } else { elem };
        let rest = &path[n..];
        let value = if rest.is_empty() {
            let col = column.to_string();
            let tt = target.clone();
            self.coerce_with(value, &target, crate::types::cast::CastContext::Assignment, &|from| {
                with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "subscripted assignment to \"{col}\" requires type {} but expression is of type {}",
                            tt.without_typmod().display(),
                            from
                        ),
                    )
                    .hint("You will need to rewrite or cast the expression."),
                    loc,
                )
            })?
        } else {
            let inner_base = Expr::Subscript(Box::new(base.clone()), subs.clone(), target);
            self.assign_path(inner_base, rest, value, column, loc)?
        };
        Ok(Expr::Assign {
            base: Box::new(base),
            subs,
            field: None,
            value: Box::new(value),
            ty,
        })
    }

    /// Scan of the DML target with the row key, joined with FROM / USING items. Sets the
    /// level's scope; returns the plan, the table-only WHERE (for READ COMMITTED rechecks), and whether the target's
    /// rows have their system columns, behind the key.
    fn dml_source(
        &mut self,
        t: &Arc<Table>,
        alias: &str,
        from: &[Node],
        where_: Option<&Node>,
        updatable: Option<&super::views::ViewBase>,
    ) -> Result<(Plan, Asked, bool)> {
        let n = t.columns.len();
        let view = self.cat.views.get(&t.oid).cloned();
        // (The views an automatically updatable view's statement goes through stay range
        // table entries of their own.)
        if let Some(v) = updatable {
            self.hidden_rtes += v.layers.len();
        }
        // (A statement on a view can't name them, the view does.)
        let placed = updatable.and_then(|v| v.at(n + 1));
        let updatable = placed.as_ref().or(updatable);
        let mut sys = if view.is_some() || updatable.is_some() { placed.is_some() } else { self.want_sys };
        // (For its policies; a statement on a view can't name them.)
        if view.is_none() {
            sys = sys
                || self.virtual_reads_tableoid(t)
                || self.policies_read_sys(t) && self.as_target_role(updatable, |b| b.rls_enabled(t))?;
        }
        let mut rel = match updatable {
            Some(v) => v.scope_rel(alias),
            None => table_rel(t, alias, None),
        };
        rel.key_col = Some(n);
        rel.target = true;
        if sys && updatable.is_none() {
            rel.sys_col = Some(n + 1);
        }
        match updatable {
            Some(v) if alias == v.view.name => {
                rel.schema = Some(self.cat.schema_name(v.view.schema).to_string())
            }
            None if alias == t.name => {
                rel.schema = Some(self.cat.schema_name(t.schema).to_string())
            }
            _ => {}
        }
        self.level().scope = Scope { rels: vec![rel] };
        let mut plan = match &view {
            // A view (with INSTEAD OF triggers): its rows, and an empty key.
            Some(v) => {
                // (Only analyzed, to be rewritten: the view's query isn't run.)
                let noted = (self.unplanned && self.rule_target == Some(v.oid)).then(|| self.perms.clone());
                let (p, cols) = self.bind_view_query(v)?;
                if let Some(p) = noted {
                    self.perms = p;
                }
                let p = self.view_source_level(v, p, &cols, &v.name);
                let mut exprs: Vec<Expr> = cols
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Expr::Col(i, c.ty.clone()))
                    .collect();
                exprs.push(Expr::null(DataType::Bytea));
                super::optimize::project(p, exprs)
            }
            None => {
                let scan = ScanPlan {
                    table: t.clone(),
                    index: None,
                    filter: None,
                    pred_implied: None,
                    with_key: true,
                    reverse: false,
                    mark: None,
                    lock_order: 0,
                    limit: None,
                    sys,
                    // (Through an updatable view: its relation's alias in the view.)
                    alias: match updatable {
                        Some(v) => v.base_alias(),
                        None => (alias != t.name).then(|| alias.to_string()),
                    },
                    current_of: None,
                    sample: None,
                    excl: None,
                    part_excl: None,
                    part: None,
                    access: Default::default(),
                    col_aliases: None,
                    written: Vec::new(),
                    phv_quals: Vec::new(),
                    phv_proj: false,
                    check_as: self.check_as,
                    secured: None,
                    rti: self.next_rti(),
                    useful: Default::default(),
                    params: Default::default(),
                    reltarget: Default::default(),
                    fdw: None,
                    // (The result relation is the level's first range table entry, before
                    // the FROM / USING items: a foreign join names it `r1`.)
                    rtindex: crate::sql::plan::RtIndex(self.add_rte()),
                    est: Default::default(),
                    probed: Default::default(),
                };
                let mut scan = scan;
                if self.dml_inh {
                    // The whole tree: the table's own rows and every member's, over its
                    // columns, through one Append (expand_inherited_rtentry). Through a view
                    // the members are named after the base table.
                    let refname = if updatable.is_some() { t.name.as_str() } else { alias };
                    self.expand_inheritance(scan, refname)?
                } else {
                    if updatable.is_none() && self.exclusion_mode() == "on" {
                        scan.excl = self.exclusion_constraints(t)?;
                        scan.part_excl = self.partition_levels(t, None)?;
                    }
                    Plan::Scan(Box::new(scan))
                }
            }
        };
        // An updatable view's WHERE conditions limit the rows touched.
        let (mut secure, plain) = updatable.map(|v| v.filters_by_security()).unwrap_or_default();
        // (So those of the security barrier views it was rewritten through.)
        if !self.written_through.barriers.is_empty() {
            let rel = self.scope().rels[0].clone();
            let above = self.view_barriers(&rel)?;
            secure.extend(above);
        }
        let mut recheck = Asked { secure: secure.clone(), quals: plain.clone().into_iter().collect() };
        plan = match &view {
            // (A view with INSTEAD OF triggers under a security barrier one.)
            Some(_) => super::optimize::add_view_barriers(&self.cat, plan, secure),
            None => super::optimize::add_view_security(&self.cat, plan, secure),
        };
        if let Some(f) = plain {
            plan = self.dml_where(plan, f);
        }
        for item in from {
            // (FROM items can't reference the target.)
            if let Some(r) = self.level().scope.rels.first_mut() {
                r.lateral = super::LAT_TARGET;
            }
            let r = self.bind_from_item(item, None);
            if let Some(r) = self.level().scope.rels.first_mut() {
                r.lateral = 0;
            }
            let (p, scope, params) = r?;
            if self.names_open() && scope.rels.iter().any(|r| !r.anonymous && r.alias == alias) {
                return Err(Error::new(
                    code::DUPLICATE_ALIAS,
                    format!("table name \"{alias}\" specified more than once"),
                ));
            }
            let nleft = super::optimize::width(&plan);
            let nright = super::optimize::width(&p);
            self.level().scope.extend(scope.shifted(nleft));
            plan = super::optimize::join(
                &self.cat,
                crate::sql::plan::JoinKind::Inner,
                plan,
                p,
                None,
                params,
                nleft,
                nright,
            );
        }
        if let Some(w) = where_ {
            if let Some(NodeEnum::CurrentOfExpr(c)) = inner(w) {
                if view.is_some() || updatable.is_some() {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "WHERE CURRENT OF on a view is not implemented",
                    ));
                }
                let cursor = self.cursor_name(&c.cursor_name);
                if !set_current_of(&mut plan, t.oid, cursor) {
                    return Err(crate::error::unsupported("WHERE CURRENT OF with FROM"));
                }
                return Ok((plan, recheck, sys));
            }
            let pred = self.in_clause(Clause::Where, |b| b.bind_expr(w))?;
            let pred = self.coerce_bool_at(pred, "WHERE", w)?;
            let pred = self.simplify_where(pred);
            super::optimize::mark_gates(&pred);
            let st = std::mem::take(&mut self.level().st);
            if !st.aggs.is_empty() {
                return Err(super::expr::not_allowed("aggregate", Clause::Where));
            }
            recheck.quals.push(pred.clone());
            plan = self.dml_where(plan, pred);
        }
        Ok((plan, recheck, sys))
    }

    /// An UPDATE / DELETE's WHERE clause over its target's scan: EXISTS / IN sublinks
    /// become semi / anti joins with the target (pull_up_sublinks), the rest filters it.
    fn dml_where(&mut self, plan: Plan, pred: Expr) -> Plan {
        let plain_target = !self.deparse
            && !self.unplanned
            && match &plan {
                Plan::Scan(s) => s.current_of.is_none() && s.table.partkey.is_none(),
                // (An inheritance / partition tree's members: the target relation is still
                // one relation of the join tree, its children an appendrel.)
                Plan::Append { inh: Some(_), .. } => true,
                _ => false,
            };
        if !plain_target {
            return super::optimize::add_filter(&self.cat, plan, pred);
        }
        let (p, rest) = super::sublink::pull_up(&self.cat, self.ctx, plan, pred, &self.unplanned_subs, false);
        match rest {
            Some(r) => super::optimize::add_filter(&self.cat, p, r),
            None => p,
        }
    }

    // ── MERGE ──

    pub(crate) fn bind_merge(&mut self, s: &pb::MergeStmt) -> Result<(Plan, Vec<OutCol>)> {
        let _looking = self.looking();
        if s.with_clause.as_ref().is_some_and(|w| w.recursive) {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "WITH RECURSIVE is not supported for MERGE statement",
            ));
        }
        if s.with_clause.is_some() {
            self.count_cte_refs(pg_query::NodeEnum::MergeStmt(Box::new(s.clone())));
        }
        match &s.with_clause {
            Some(w) => self.with_ctes(w, |b| b.for_own_target(|b| b.bind_merge_body(s))),
            None => self.for_own_target(|b| b.bind_merge_body(s)),
        }
    }

    fn bind_merge_body(&mut self, s: &pb::MergeStmt) -> Result<(Plan, Vec<OutCol>)> {
        let whens = merge_whens(s)?;
        // The actions' commands, in WHEN order (what errors about the target name first).
        let mut verbs: Vec<&str> = Vec::new();
        for w in &whens {
            let v = match merge_cmd(w) {
                pb::CmdType::CmdInsert => "insert",
                pb::CmdType::CmdUpdate => "update",
                pb::CmdType::CmdDelete => "delete from",
                _ => continue,
            };
            if !verbs.contains(&v) {
                verbs.push(v);
            }
        }
        let rv = s.relation.as_ref().unwrap();
        let (t, view) = self.dml_target(rv, &verbs, true)?;
        self.scans(&t);
        // DO NOTHING needs SELECT on the target (transformMergeStmt), so that some
        // privilege is always checked.
        if whens.iter().any(|w| merge_cmd(w) == pb::CmdType::CmdNothing) {
            let oid = view.as_ref().map_or(t.oid, |v| v.view.oid);
            self.require_rel(oid, crate::catalog::acl::SELECT);
            // (So its SELECT policies apply, as for a column read.)
            self.target_read = true;
        }
        let alias = rv
            .alias
            .as_ref()
            .map(|a| ast::alias_name(a).name.to_string())
            .unwrap_or_else(|| {
                view.as_ref()
                    .map_or_else(|| t.name.clone(), |v| v.view.name.clone())
            });
        let saved = std::mem::take(&mut self.level().scope);
        let saved_unreachable = std::mem::take(&mut self.unreachable);
        let saved_merge = std::mem::replace(&mut self.in_merge, true);
        // (Whether it reads its target, which decides if the SELECT policies apply, is known once all
        // of it is bound: a MERGE that doesn't after all, a rare one, is bound again.)
        let perms = self.perms.clone();
        let mut r = self.bind_merge_inner(s, &whens, &t, view.as_ref(), &alias, rv, true);
        let analyzed_only = self.deps.is_some() || self.refs.is_some() || self.unplanned || self.deparse;
        if r.is_ok() && !self.target_read && !analyzed_only && self.as_target_role(view.as_ref(), |b| b.rls_enabled(&t))? {
            self.level().scope = Default::default();
            self.unreachable = Vec::new();
            // (Nor what the SELECT policies read: no privilege on it is needed.)
            self.perms = perms;
            r = self.bind_merge_inner(s, &whens, &t, view.as_ref(), &alias, rv, false);
        }
        self.in_merge = saved_merge;
        self.level().scope = saved;
        self.unreachable = saved_unreachable;
        r
    }

    fn bind_merge_inner(
        &mut self,
        s: &pb::MergeStmt,
        whens: &[&pb::MergeWhenClause],
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        alias: &str,
        rv: &pb::RangeVar,
        reads: bool,
    ) -> Result<(Plan, Vec<OutCol>)> {
        use crate::sql::plan::{JoinKind, MergeAction, MergeCmd, MergePlan};
        let n = t.columns.len();
        // The source, with a flag column when NOT MATCHED BY SOURCE must tell rows without
        // one apart.
        // (The target is in the range table, but the source can't see it.)
        let target_rel = match view {
            Some(v) => v.scope_rel(alias),
            None => table_rel(t, alias, None),
        };
        let saved_unreachable = std::mem::replace(&mut self.unreachable, vec![target_rel]);
        let source = self.bind_from_item(s.source_relation.as_deref().unwrap(), None);
        self.unreachable = saved_unreachable;
        let (sp, sscope, _) = source?;
        if self.names_open() && sscope.rels.iter().any(|r| !r.anonymous && r.alias == alias) {
            return Err(Error::new(
                code::DUPLICATE_ALIAS,
                format!("name \"{alias}\" specified more than once"),
            )
            .detail("The name is used both as MERGE target table and data source."));
        }
        let by_source = whens
            .iter()
            .any(|w| merge_when(w) == MergeWhen::NotMatchedBySource);
        let by_target = whens
            .iter()
            .any(|w| merge_when(w) == MergeWhen::NotMatchedByTarget);
        let m = super::optimize::width(&sp);
        let (sp, flag) = if by_source {
            let mut types = vec![DataType::Unknown; m];
            for r in &sscope.rels {
                for c in &r.cols {
                    if let Expr::Col(i, ty) = &c.expr
                        && *i < m
                    {
                        types[*i] = ty.clone();
                    }
                }
            }
            let mut exprs: Vec<Expr> = types
                .into_iter()
                .enumerate()
                .map(|(i, ty)| Expr::Col(i, ty))
                .collect();
            exprs.push(Expr::bool(true));
            (super::optimize::project(sp, exprs), Some(m))
        } else {
            (sp, None)
        };
        let off = m + flag.is_some() as usize;

        // The target, with its storage key (a constant for a view with INSTEAD OF triggers).
        let tview = self.cat.views.get(&t.oid).cloned();
        // (A statement on a view can't name system columns, the view does.)
        let moved = view.and_then(|v| v.at(n + 1));
        let placed = moved.as_ref().or(view);
        let mut sys = if tview.is_some() || view.is_some() { moved.is_some() } else { self.want_sys };
        // A parent's rows come from its children too, which tableoid tells apart.
        // Through a view, whether its own FROM said ONLY.
        let inh = view.map_or(rv.inh, |v| v.base_inh())
            && tview.is_none()
            && (!self.cat.children(t.oid).is_empty() || t.partkey.is_some());
        if inh
            || (tview.is_none()
                && self.policies_read_sys(t)
                && self.as_target_role(view, |b| b.rls_enabled(t))?)
        {
            sys = true;
        }
        let mut trel = match placed {
            Some(v) => v.scope_rel(alias),
            None => table_rel(t, alias, None),
        };
        trel.key_col = Some(n);
        trel.target = true;
        if sys && view.is_none() {
            trel.sys_col = Some(n + 1);
        }
        match view {
            Some(v) if alias == v.view.name => {
                trel.schema = Some(self.cat.schema_name(v.view.schema).to_string())
            }
            None if alias == t.name => {
                trel.schema = Some(self.cat.schema_name(t.schema).to_string())
            }
            _ => {}
        }
        let mut tp = match &tview {
            Some(v) => {
                let (p, cols) = self.bind_view_query(v)?;
                let p = self.view_source_level(v, p, &cols, &v.name);
                let mut exprs: Vec<Expr> = cols
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Expr::Col(i, c.ty.clone()))
                    .collect();
                exprs.push(Expr::Const(
                    Value::Bytea(Arc::from(&[][..])),
                    DataType::Bytea,
                ));
                super::optimize::project(p, exprs)
            }
            None => {
                let scan = ScanPlan {
                    table: t.clone(),
                    index: None,
                    filter: None,
                    pred_implied: None,
                    with_key: true,
                    reverse: false,
                    mark: None,
                    lock_order: 0,
                    limit: None,
                    sys,
                    alias: (view.is_none() && alias != t.name).then(|| alias.to_string()),
                    current_of: None,
                    sample: None,
                    excl: None,
                    part_excl: None,
                    part: None,
                    access: Default::default(),
                    col_aliases: None,
                    written: Vec::new(),
                    phv_quals: Vec::new(),
                    phv_proj: false,
                    check_as: self.check_as,
                    secured: None,
                    rti: self.next_rti(),
                    useful: Default::default(),
                    params: Default::default(),
                    reltarget: Default::default(),
                    fdw: None,
                    rtindex: Default::default(),
                    est: Default::default(),
                    probed: Default::default(),
                };
                if inh {
                    // (Through a view: its relation's name in the view, not the MERGE's
                    // alias of the view.)
                    let base = match view {
                        Some(v) => v.base_alias().unwrap_or_else(|| t.name.clone()),
                        None => alias.to_string(),
                    };
                    self.expand_inheritance(scan, &base)?
                } else {
                    Plan::Scan(Box::new(scan))
                }
            }
        };
        let mut visible = placed.and_then(|v| v.filter());
        if let Some(v) = placed {
            let (secure, plain) = v.filters_by_security();
            tp = match &tview {
                Some(_) => super::optimize::add_view_barriers(&self.cat, tp, secure),
                None => super::optimize::add_view_security(&self.cat, tp, secure),
            };
            if let Some(f) = plain {
                tp = super::optimize::add_filter(&self.cat, tp, f);
            }
        }
        let rls = self.as_target_role(view, |b| b.rls_enabled(t))?;
        if rls && reads && let Some(q) = self.as_target_role(view, |b| b.rls_using(t, super::rls::SELECT, None, sys.then_some(n + 1)))? {
            // Rows the user can't see never match. (Ahead of a view's quals.)
            visible = also(Some(Expr::And(q.clone())), visible);
            tp = super::optimize::add_security_filter(&self.cat, tp, q);
        }
        let nt = super::optimize::width(&tp);
        let trel = Scope { rels: vec![trel] }.shifted(off).rels.pop().unwrap();
        let mut full = sscope.clone();
        full.rels.push(trel.clone());
        let tgt = full.rels.len() - 1;

        // ON
        self.level().scope = full.clone();
        let on = s.join_condition.as_deref().unwrap();
        // (transform_MERGE_to_join: by the actions there are, DO NOTHING ones aside.)
        let acting = |m: MergeWhen| whens.iter().any(|w| merge_when(w) == m && merge_cmd(w) != pb::CmdType::CmdNothing);
        let kind = match (
            by_target && acting(MergeWhen::NotMatchedByTarget),
            by_source && acting(MergeWhen::NotMatchedBySource),
        ) {
            (false, false) => JoinKind::Inner,
            (true, false) => JoinKind::Left,
            (false, true) => JoinKind::Right,
            (true, true) => JoinKind::Full,
        };
        let cond = self.in_on(kind, off, |b| b.bind_expr(on))?;
        // Postgres doesn't coerce MERGE's join condition: a non-boolean value is read as a
        // boolean when it runs (an integer is true when not zero).
        let cond = match cond.ty() {
            DataType::Bool => cond,
            DataType::Unknown => self.coerce_bool_at(cond, "JOIN/ON", on)?,
            DataType::Int4 => self.coerce_with(
                cond,
                &DataType::Bool,
                crate::types::cast::CastContext::Explicit,
                &|_| crate::error::internal("int4 to boolean"),
            )?,
            _ => Expr::IsNull(Box::new(cond), true),
        };
        let plan = super::optimize::join(
            &self.cat,
            kind,
            sp,
            tp,
            Some(cond.clone()),
            Vec::new(),
            off,
            nt,
        );
        let _ = rv;

        // WHEN clauses.
        let mut rules = self.statement_rules(t)?;
        self.apply_view_defaults(&mut rules, view, false)?;
        if let Some(v) = view {
            rules.view_checks = v.checks();
        }
        let mut actions = Vec::new();
        for w in whens {
            let when = merge_when(w);
            let (visible, hidden) = match when {
                MergeWhen::Matched => (full.rels.clone(), Vec::new()),
                MergeWhen::NotMatchedBySource => (vec![trel.clone()], sscope.rels.clone()),
                MergeWhen::NotMatchedByTarget => (sscope.rels.clone(), vec![trel.clone()]),
            };
            let tpos = match when {
                MergeWhen::Matched => tgt,
                MergeWhen::NotMatchedBySource => 0,
                MergeWhen::NotMatchedByTarget => usize::MAX,
            };
            self.level().scope = Scope { rels: visible };
            self.unreachable = hidden;
            let cond = match w.condition.as_deref() {
                Some(c) => {
                    let e = self.in_clause(Clause::MergeWhen, |b| b.bind_expr(c))?;
                    Some(self.coerce_bool_at(e, "WHEN", c)?)
                }
                None => None,
            };
            let cmd = match merge_cmd(w) {
                pb::CmdType::CmdUpdate => {
                    let sets = self.bind_set_list(&w.target_list, t, view, tpos)?;
                    let set_cols: Vec<usize> = sets.iter().map(|s| s.0).collect();
                    self.note_merge_cols(t, view, &set_cols, false);
                    let (mut rls_existing, mut rls_new) = (Vec::new(), Vec::new());
                    if rls {
                        use super::rls::{SELECT, UPDATE};
                        // (The SELECT policies hid the row, or not, where it was read: `visible`.)
                        self.merge_rls(t, view, UPDATE, true, true, &mut rls_existing)?;
                        self.merge_rls(t, view, UPDATE, false, false, &mut rls_new)?;
                        if reads {
                            self.merge_rls(t, view, SELECT, true, false, &mut rls_new)?;
                        }
                    }
                    MergeCmd::Update {
                        sets,
                        rls_existing,
                        rls_new,
                    }
                }
                pb::CmdType::CmdDelete => {
                    let mut rls_existing = Vec::new();
                    if rls {
                        self.merge_rls(t, view, super::rls::DELETE, true, true, &mut rls_existing)?;
                    }
                    MergeCmd::Delete { rls_existing }
                }
                pb::CmdType::CmdInsert => {
                    let overriding = pb::OverridingKind::try_from(w.r#override)
                        .unwrap_or(pb::OverridingKind::OverridingNotSet);
                    let over_system = overriding == pb::OverridingKind::OverridingSystemValue;
                    let over_user = overriding == pb::OverridingKind::OverridingUserValue;
                    // `s.*` items stand for their fields (transformExpressionList): bound first
                    // when there are any, so the target columns count the expanded values.
                    let star = |v: &&Node| {
                        matches!(inner(v), Some(NodeEnum::ColumnRef(c))
                            if c.fields.last().is_some_and(|f| matches!(inner(f), Some(NodeEnum::AStar(_)))))
                    };
                    let expanded = match w.values.iter().any(|v| star(&v)) {
                        true => {
                            let (mut vals, mut locs) = (Vec::new(), Vec::new());
                            for v in &w.values {
                                let es = self.in_clause(Clause::ValuesSingle, |b| b.bind_values_item(v))?;
                                locs.extend(std::iter::repeat_n(ast::location(v), es.len()));
                                vals.extend(es);
                            }
                            Some((vals, locs))
                        }
                        false => None,
                    };
                    let n = expanded.as_ref().map_or(w.values.len(), |e| e.0.len());
                    let loc = |i: usize| expanded.as_ref().map_or_else(|| ast::location(&w.values[i]), |e| e.1[i]);
                    let (mut target, paths, view_cols) =
                        self.insert_targets(&w.target_list, t, view, n)?;
                    if n > target.len() {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "INSERT has more expressions than target columns",
                            ),
                            loc(target.len()),
                        ));
                    }
                    if !w.target_list.is_empty() && n < target.len() {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                "INSERT has more target columns than expressions",
                            ),
                            ast::location(&w.target_list[n]),
                        ));
                    }
                    target.truncate(n);
                    let mut vals = Vec::new();
                    for v in w.values.iter().filter(|_| expanded.is_none()) {
                        vals.push(self.in_clause(Clause::ValuesSingle, |b| b.bind_expr(v))?);
                        if !self.level().st.srfs.is_empty() {
                            // Allowed by the parser, refused when it runs.
                            return Err(with_pos(
                                Error::new(
                                    code::FEATURE_NOT_SUPPORTED,
                                    "set-valued function called in context that cannot accept a set",
                                ),
                                ast::location(v),
                            ));
                        }
                    }
                    if let Some((e, _)) = expanded {
                        vals = e;
                    }
                    let mut own = None;
                    if let Some(v) = view {
                        v.defaults_insertable(&self.cat, "merge into", over_system || over_user)?;
                        if over_user {
                            let mut r = self.statement_rules(t)?;
                            self.apply_view_defaults(&mut r, view, true)?;
                            own = Some(r);
                        }
                    }
                    let (values, target) =
                        self.insert_row(vals, &target, &paths, t, own.as_ref().unwrap_or(&rules), over_system, over_user)?;
                    self.needs_defaults(own.as_ref().unwrap_or(&rules), &target)?;
                    match view {
                        Some(_) => self.note_merge_cols(t, view, &view_cols, true),
                        None => self.note_merge_cols(t, None, &target, true),
                    }
                    let mut rls_new = Vec::new();
                    if rls {
                        self.merge_rls(t, view, super::rls::INSERT, false, false, &mut rls_new)?;
                        if !crate::sql::binder::ast::returning(&s.returning_clause).is_empty()
                            && reads
                        {
                            self.merge_rls(t, view, super::rls::SELECT, true, false, &mut rls_new)?;
                        }
                    }
                    MergeCmd::Insert {
                        target,
                        values,
                        rls_new,
                    }
                }
                _ => MergeCmd::Nothing,
            };
            self.level().st = Default::default();
            actions.push(MergeAction { when, cond, cmd });
        }
        self.unreachable = Vec::new();

        // RETURNING sees both, then merge_action(). The join flag distinguishes a missing
        // source from a real row whose fields are all NULL.
        if let Some(col) = flag {
            for r in &mut full.rels[..tgt] {
                r.exists_col = Some(col);
            }
        }
        self.level().scope = full;
        let width = off + nt;
        let lvl = self.levels.len() - 1;
        let saved_action = self.merge_action.replace((lvl, width));
        let r = self.bind_returning(
            &s.returning_clause,
            (alias, width + 1, off, t.columns.len(), sys),
        );
        self.merge_action = saved_action;
        let (returning, cols, old_new) = r?;
        if let Some(v) = view {
            self.require_view_bodies(v, false);
        }
        let set: Vec<usize> = actions.iter().filter_map(|a| if let MergeCmd::Update { sets, .. } = &a.cmd { Some(sets) } else { None }).flatten().map(|s| s.0).collect();
        self.assign_domains(&mut rules, &set)?;
        let mut members = Vec::new();
        if inh {
            let my_temp = self.cat.schema_unchecked("pg_temp").map(|s| s.oid);
            for oid in self.cat.expansion_in_order(t.oid).into_iter().skip(1) {
                let Some(child) = self.cat.table(oid).cloned() else {
                    continue;
                };
                // (Another session's temporary child isn't one: `inherit::expand`.)
                if child.partkey.is_some() || child.temporary && Some(child.schema) != my_temp && !(t.temporary && t.partkey.is_some()) {
                    continue;
                }
                members.push(self.merge_member(t, &child, &rules, &actions)?);
            }
        }
        // (Through an updatable view, its base table's.)
        let route = if tview.is_none() {
            self.partition_routing(t)?
        } else {
            None
        };
        let plan = MergePlan {
            rules,
            source: Arc::new(plan),
            target: off,
            source_flag: flag,
            actions,
            join_cond: Some(cond),
            visible: visible.map(|v| v.remap_cols(&|c| c + off)),
            returning,
            old_new,
            sys: sys && tview.is_none(),
            members,
            route,
            alias: ast::shown_alias(rv),
        };
        Ok((Plan::Merge(Box::new(plan)), cols))
    }

    /// A MERGE target's child: its rules (row triggers only) and the actions over its rows.
    fn merge_member(
        &mut self,
        parent: &Arc<Table>,
        child: &Arc<Table>,
        main: &TableRules,
        actions: &[crate::sql::plan::MergeAction],
    ) -> Result<crate::sql::plan::MergeMember> {
        use crate::sql::plan::MergeCmd;
        let map: Vec<Option<usize>> = parent
            .columns
            .iter()
            .map(|c| {
                if c.dropped {
                    None
                } else {
                    child.column_index(&c.name)
                }
            })
            .collect();
        let col = |c: usize| map[c].unwrap_or(c);
        let rls = |checks: &[crate::sql::plan::RlsCheck]| -> Vec<crate::sql::plan::RlsCheck> {
            checks
                .iter()
                .map(|c| crate::sql::plan::RlsCheck {
                    expr: super::inherit::to_child(c.expr.clone(), parent, child),
                    ..c.clone()
                })
                .collect()
        };
        let mut rules = self.table_rules(child)?;
        rules
            .triggers
            .retain(|tr| tr.trig.tgtype & crate::catalog::trigger_type::ROW != 0);
        // (The views' check options over its columns, as `update_member`'s.)
        rules.view_checks = main
            .view_checks
            .iter()
            .map(|(n, e)| (n.clone(), super::inherit::to_child(e.clone(), parent, child)))
            .collect();
        let mut update_cols = Vec::new();
        let cmds = actions
            .iter()
            .map(|a| match &a.cmd {
                MergeCmd::Update {
                    sets,
                    rls_existing,
                    rls_new,
                } => {
                    let sets: Vec<(usize, Expr)> =
                        sets.iter().map(|(c, e)| (col(*c), e.clone())).collect();
                    for (c, _) in &sets {
                        if !update_cols.contains(c) {
                            update_cols.push(*c);
                        }
                    }
                    MergeCmd::Update {
                        sets,
                        rls_existing: rls(rls_existing),
                        rls_new: rls(rls_new),
                    }
                }
                MergeCmd::Delete { rls_existing } => MergeCmd::Delete {
                    rls_existing: rls(rls_existing),
                },
                // New rows go into the table named.
                _ => MergeCmd::Nothing,
            })
            .collect();
        rules.assigned(|i| update_cols.contains(&i));
        Ok(crate::sql::plan::MergeMember {
            rules,
            cmds,
            map,
            update_cols,
        })
    }

    /// Columns a MERGE action writes, for column privileges (on the view and its base table).
    fn note_merge_cols(
        &mut self,
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
        cols: &[usize],
        insert: bool,
    ) {
        use crate::catalog::acl;
        let p = if insert { acl::INSERT } else { acl::UPDATE };
        // (find_expr_references looks at an INSERT's and an UPDATE's columns, not at those of a MERGE's actions.)
        let cols = if self.deps.is_some() { &[] } else { cols };
        match view {
            Some(v) => {
                let vcols: Vec<usize> = if insert {
                    cols.to_vec()
                } else {
                    cols.iter()
                        .filter_map(|b| v.cols.iter().position(|c| c.base == Some(*b)))
                        .collect()
                };
                let idx = self.require_target(v.view.oid, p);
                self.note_target_cols(idx, &vcols, insert);
                let _ = t;
                self.require_view_layers(v, p, Some((&vcols, insert)));
            }
            None => {
                let idx = self.require_target(t.oid, p);
                self.note_target_cols(idx, cols, insert);
            }
        }
    }

    // ── UPDATE ──

    pub(crate) fn bind_update(&mut self, s: &pb::UpdateStmt) -> Result<(Plan, Vec<OutCol>)> {
        let _looking = self.looking();
        if s.with_clause.is_some() {
            self.count_cte_refs(pg_query::NodeEnum::UpdateStmt(Box::new(s.clone())));
        }
        self.writing(s.with_clause.as_ref(), |b| b.bind_update_body(s))
    }

    fn bind_update_body(&mut self, s: &pb::UpdateStmt) -> Result<(Plan, Vec<OutCol>)> {
        let rv = s.relation.as_ref().unwrap();
        let (t, view) = self.dml_target(rv, &["update"], false)?;
        self.scans(&t);
        let alias = rv
            .alias
            .as_ref()
            .map(|a| ast::alias_name(a).name.to_string())
            .unwrap_or_else(|| {
                view.as_ref()
                    .map_or_else(|| t.name.clone(), |v| v.view.name.clone())
            });
        let inh = self.dml_inherits(rv, &t, view.as_ref());
        self.dml_inh = inh;
        let r = self.bind_update_one(s, &t, view, &alias);
        self.dml_inh = false;
        r
    }

    /// Whether an UPDATE / DELETE of `t` changes its inheritance tree: not ONLY (through a
    /// view, whether its own FROM said ONLY), and `t` has members or is partitioned.
    /// (relhassubclass still set after the last child went: an inheritance tree of the
    /// parent alone, as Postgres expands it.)
    fn dml_inherits(
        &self,
        rv: &pb::RangeVar,
        t: &Arc<Table>,
        view: Option<&super::views::ViewBase>,
    ) -> bool {
        view.map_or(rv.inh, |v| v.base_inh())
            && !self.cat.views.contains_key(&t.oid)
            && (!self.cat.children(t.oid).is_empty()
                || t.partkey.is_some()
                || self.cat.class_has_subclass.contains(&t.oid))
    }

    /// The members of `t`'s inheritance tree an UPDATE / DELETE's source reads (its
    /// descendants holding rows that pruning and constraint exclusion left), in expansion
    /// order: its result relations besides itself.
    fn dml_members(&self, t: &Arc<Table>, source: &Plan) -> Vec<Arc<Table>> {
        fn scanned(p: &Plan, out: &mut std::collections::HashSet<u32>) {
            if let Plan::Scan(s) = p {
                if s.with_key {
                    out.insert(s.table.oid);
                }
                return;
            }
            for c in crate::sql::explain::plan_inputs(p) {
                scanned(c, out);
            }
        }
        let mut read = std::collections::HashSet::new();
        scanned(source, &mut read);
        self.cat
            .expansion(t.oid)
            .into_iter()
            .skip(1)
            .filter(|oid| read.contains(oid))
            .filter_map(|oid| self.cat.table(oid).cloned())
            .filter(|c| c.partkey.is_none())
            .collect()
    }

    fn bind_update_one(
        &mut self,
        s: &pb::UpdateStmt,
        t: &Arc<Table>,
        view: Option<super::views::ViewBase>,
        alias: &str,
    ) -> Result<(Plan, Vec<OutCol>)> {
        let (t, alias) = (t.clone(), alias.to_string());
        let inh = self.dml_inh;
        let saved = std::mem::take(&mut self.level().scope);
        let r = (|| -> Result<(Plan, Vec<OutCol>)> {
            let (source, recheck, sys) = self.dml_source(
                &t,
                &alias,
                &s.from_clause,
                s.where_clause.as_deref(),
                view.as_ref(),
            )?;
            let sets = self.bind_set_list(&s.target_list, &t, view.as_ref(), 0)?;
            let set_cols: Vec<usize> = sets.iter().map(|s| s.0).collect();
            match &view {
                Some(v) => {
                    let vcols: Vec<usize> = set_cols
                        .iter()
                        .filter_map(|b| v.cols.iter().position(|c| c.base == Some(*b)))
                        .collect();
                    let idx = self.require_target(v.view.oid, crate::catalog::acl::UPDATE);
                    self.note_target_cols(idx, &vcols, false);
                    self.require_view_layers(v, crate::catalog::acl::UPDATE, Some((&vcols, false)));
                }
                None => {
                    let idx = self.require_target(t.oid, crate::catalog::acl::UPDATE);
                    self.note_target_cols(idx, &set_cols, false);
                }
            }
            let width = super::optimize::width(&source);
            let (returning, cols, old_new) =
                self.bind_returning(&s.returning_clause, (&alias, width, 0, t.columns.len(), sys))?;
            if let Some(v) = &view {
                self.require_view_bodies(v, false);
            }
            let mut rules = self.statement_rules(&t)?;
            self.assign_domains(&mut rules, &set_cols)?;
            rules.view_checks = self.view_checks(view.as_ref(), &t)?;
            // The members' rows are checked against the named table's policies.
            let mut source = source;
            let sys_at = sys.then_some(t.columns.len() + 1);
            let reads = self.reads_target();
            let mut recheck = recheck;
            source = self.as_target_role(view.as_ref(), |b| {
                use super::rls::{SELECT, UPDATE};
                let Some(levels) = b.rls_using(&t, UPDATE, reads.then_some(SELECT), sys_at)? else { return Ok(source) };
                b.rls_checks(&t, UPDATE, false, false, &mut rules.rls_checks)?;
                if reads {
                    b.rls_checks(&t, SELECT, true, false, &mut rules.rls_checks)?;
                }
                recheck.secure.splice(0..0, levels.iter().cloned());
                Ok(super::optimize::add_security_filter(&b.cat, source, levels))
            })?;
            let mut members = Vec::new();
            let mut route = None;
            if inh {
                for child in self.dml_members(&t, &source) {
                    members.push(self.update_member(&t, &child, &rules, &sets)?);
                }
                // Rows leaving their partition move through the partitioned table named.
                route = self.partition_routing(&t)?;
            }
            let plan = UpdatePlan {
                rules,
                source: Arc::new(source),
                sets,
                returning,
                old_new,
                recheck,
                sys,
                route,
                inh,
                members,
                alias: view.is_none().then(|| alias.clone()),
            };
            Ok((Plan::Update(Box::new(plan)), cols))
        })();
        self.level().scope = saved;
        r
    }

    /// A member of the inheritance tree an UPDATE of `parent` changes: its own rules (row
    /// triggers only; the parent's row-level security checks and views' check options over
    /// its columns) and the assignments to its columns.
    fn update_member(
        &mut self,
        parent: &Arc<Table>,
        child: &Arc<Table>,
        main: &TableRules,
        sets: &[(usize, Expr)],
    ) -> Result<crate::sql::plan::UpdateMember> {
        let mut rules = self.table_rules(child)?;
        // Statement triggers fire for the table named in the statement only.
        rules
            .triggers
            .retain(|tr| tr.trig.tgtype & crate::catalog::trigger_type::ROW != 0);
        rules.rls_checks = main
            .rls_checks
            .iter()
            .map(|c| crate::sql::plan::RlsCheck {
                expr: super::inherit::to_child(c.expr.clone(), parent, child),
                ..c.clone()
            })
            .collect();
        rules.view_checks = main
            .view_checks
            .iter()
            .map(|(n, e)| (n.clone(), super::inherit::to_child(e.clone(), parent, child)))
            .collect();
        let map = column_map(parent, child);
        let sets: Vec<(usize, Expr)> = sets
            .iter()
            .map(|(c, e)| (map[*c].unwrap_or(*c), e.clone()))
            .collect();
        rules.assigned(|i| sets.iter().any(|s| s.0 == i));
        Ok(crate::sql::plan::UpdateMember { rules, sets, map })
    }

    // ── DELETE ──

    pub(crate) fn bind_delete(&mut self, s: &pb::DeleteStmt) -> Result<(Plan, Vec<OutCol>)> {
        let _looking = self.looking();
        if s.with_clause.is_some() {
            self.count_cte_refs(pg_query::NodeEnum::DeleteStmt(Box::new(s.clone())));
        }
        self.writing(s.with_clause.as_ref(), |b| b.bind_delete_body(s))
    }

    fn bind_delete_body(&mut self, s: &pb::DeleteStmt) -> Result<(Plan, Vec<OutCol>)> {
        let rv = s.relation.as_ref().unwrap();
        let (t, view) = self.dml_target(rv, &["delete from"], false)?;
        self.scans(&t);
        let alias = rv
            .alias
            .as_ref()
            .map(|a| ast::alias_name(a).name.to_string())
            .unwrap_or_else(|| {
                view.as_ref()
                    .map_or_else(|| t.name.clone(), |v| v.view.name.clone())
            });
        let inh = self.dml_inherits(rv, &t, view.as_ref());
        self.dml_inh = inh;
        let r = self.bind_delete_one(s, &t, view, &alias);
        self.dml_inh = false;
        r
    }

    fn bind_delete_one(
        &mut self,
        s: &pb::DeleteStmt,
        t: &Arc<Table>,
        view: Option<super::views::ViewBase>,
        alias: &str,
    ) -> Result<(Plan, Vec<OutCol>)> {
        let (t, alias) = (t.clone(), alias.to_string());
        let inh = self.dml_inh;
        let saved = std::mem::take(&mut self.level().scope);
        let r = (|| -> Result<(Plan, Vec<OutCol>)> {
            let (source, recheck, sys) = self.dml_source(
                &t,
                &alias,
                &s.using_clause,
                s.where_clause.as_deref(),
                view.as_ref(),
            )?;
            let width = super::optimize::width(&source);
            let (returning, cols, old_new) =
                self.bind_returning(&s.returning_clause, (&alias, width, 0, t.columns.len(), sys))?;
            if let Some(v) = &view {
                self.require_view_bodies(v, false);
            }
            let (mut source, mut recheck) = (source, recheck);
            let sys_at = sys.then_some(t.columns.len() + 1);
            let reads = self.reads_target();
            source = self.as_target_role(view.as_ref(), |b| {
                let Some(levels) = b.rls_using(&t, super::rls::DELETE, reads.then_some(super::rls::SELECT), sys_at)? else { return Ok(source) };
                recheck.secure.splice(0..0, levels.iter().cloned());
                Ok(super::optimize::add_security_filter(&b.cat, source, levels))
            })?;
            let indexes = self.bound_indexes(&t)?;
            let triggers = self.bound_triggers(&t)?;
            let shown = view.is_none().then(|| alias.clone());
            let mut members = Vec::new();
            if inh {
                for child in self.dml_members(&t, &source) {
                    let mut triggers = self.bound_triggers(&child)?;
                    // Statement triggers fire for the table named in the statement only.
                    triggers.retain(|tr| tr.trig.tgtype & crate::catalog::trigger_type::ROW != 0);
                    members.push(crate::sql::plan::DeleteMember {
                        indexes: self.bound_indexes(&child)?,
                        triggers,
                        map: column_map(&t, &child),
                        table: child,
                    });
                }
            }
            let view = self.cat.views.contains_key(&t.oid);
            let plan = DeletePlan {
                table: t.clone(),
                triggers,
                source: Arc::new(source),
                returning,
                old_new,
                recheck,
                indexes,
                view,
                sys,
                inh,
                members,
                alias: shown,
            };
            Ok((Plan::Delete(Box::new(plan)), cols))
        })();
        self.level().scope = saved;
        r
    }
}

/// The views' check options of an INSERT routed into foreign partitions, as each foreign
/// leaf's (ExecInitPartitionInfo's mapped WCOs): its server's stored row is what they check.
fn leaf_view_checks(
    route: Option<Arc<crate::sql::plan::PartRouting>>,
    checks: &[(String, crate::sql::expr::Expr)],
) -> Option<Arc<crate::sql::plan::PartRouting>> {
    let route = route?;
    if checks.is_empty() || !route.planned().iter().any(|l| l.rules.table.foreign.is_some()) {
        return Some(route);
    }
    let extra = crate::sql::plan::LeafExtra { view_checks: checks.to_vec(), ..Default::default() };
    Some(Arc::new(Arc::unwrap_or_clone(route).with_extra(extra)))
}

/// `cond`, and then `more`.
fn also(cond: Option<Expr>, more: impl IntoIterator<Item = Expr>) -> Option<Expr> {
    let all: Vec<Expr> = cond.into_iter().chain(more).collect();
    (!all.is_empty()).then_some(Expr::And(all))
}

/// A parent's columns as a member's (by name; none for a dropped column or one the member
/// lacks).
fn column_map(parent: &Table, child: &Table) -> Vec<Option<usize>> {
    parent
        .columns
        .iter()
        .map(|c| {
            if c.dropped {
                None
            } else {
                child.column_index(&c.name)
            }
        })
        .collect()
}

/// A MERGE's WHEN clauses: none may follow an unconditional one of its kind (transformMergeStmt).
pub(super) fn merge_whens(s: &pb::MergeStmt) -> Result<Vec<&pb::MergeWhenClause>> {
    let whens: Vec<&pb::MergeWhenClause> = s
        .merge_when_clauses
        .iter()
        .filter_map(|n| match inner(n) {
            Some(NodeEnum::MergeWhenClause(w)) => Some(&**w),
            _ => None,
        })
        .collect();
    let mut terminal: Vec<MergeWhen> = Vec::new();
    for w in &whens {
        let k = merge_when(w);
        if terminal.contains(&k) {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "unreachable WHEN clause specified after unconditional WHEN clause",
            ));
        }
        if w.condition.is_none() {
            terminal.push(k);
        }
    }
    Ok(whens)
}

fn merge_when(w: &pb::MergeWhenClause) -> MergeWhen {
    match pb::MergeMatchKind::try_from(w.match_kind) {
        Ok(pb::MergeMatchKind::MergeWhenNotMatchedBySource) => MergeWhen::NotMatchedBySource,
        Ok(pb::MergeMatchKind::MergeWhenNotMatchedByTarget) => MergeWhen::NotMatchedByTarget,
        _ => MergeWhen::Matched,
    }
}

fn merge_cmd(w: &pb::MergeWhenClause) -> pb::CmdType {
    pb::CmdType::try_from(w.command_type).unwrap_or(pb::CmdType::CmdNothing)
}

/// `VALUES (...), (...)` with nothing else attached.
fn is_plain_values(s: &pb::SelectStmt) -> bool {
    !s.values_lists.is_empty()
        && s.sort_clause.is_empty()
        && s.limit_count.is_none()
        && s.limit_offset.is_none()
        && s.with_clause.is_none()
}

/// Point the DML target's scan at a cursor's current row.
fn set_current_of(p: &mut Plan, table: u32, cursor: Expr) -> bool {
    match p {
        Plan::Scan(s) if s.with_key && s.table.oid == table => {
            s.current_of = Some(cursor);
            true
        }
        Plan::Join { left, .. } => set_current_of(Arc::make_mut(left), table, cursor),
        Plan::Filter { input, .. } | Plan::Project { input, .. } => {
            set_current_of(Arc::make_mut(input), table, cursor)
        }
        // An inheritance tree: every member's scan (the one holding the cursor's row
        // returns it).
        Plan::Append {
            inh: Some(_),
            inputs,
            ..
        } => {
            fn member(p: &Plan) -> Option<u32> {
                match p {
                    Plan::Scan(s) if s.with_key => Some(s.table.oid),
                    Plan::Filter { input, .. } | Plan::Project { input, .. } => member(input),
                    _ => None,
                }
            }
            let mut any = false;
            for i in inputs.iter_mut() {
                if let Some(oid) = member(i) {
                    any |= set_current_of(Arc::make_mut(i), oid, cursor.clone());
                }
            }
            any
        }
        _ => false,
    }
}

impl Binder<'_, '_> {
    /// `WHERE CURRENT OF name`: in PL/pgSQL `name` is a cursor variable holding the portal's
    /// name; otherwise it is the portal's name.
    fn cursor_name(&mut self, name: &str) -> Expr {
        if let Some(&fl) = self.fn_levels.last()
            && let Some(args) = &self.levels[fl].fn_args
            && let Some(i) = self.levels[fl].fn_arg_index(name)
        {
            let e = Expr::Outer(1, i, args[i].1.clone());
            return self.lift(fl, e);
        }
        Expr::Const(crate::types::Value::Text(name.into()), DataType::Text)
    }
}

/// An ON CONFLICT inference element: a column or expression, with the collation and the
/// btree operator class (family, input type) it asks for.
pub(crate) struct InferElem {
    expr: Expr,
    coll: Option<String>,
    opclass: Option<(u32, u32)>,
}

/// An analyzed ON CONFLICT target.
enum Inferred {
    /// ON CONSTRAINT: its index.
    Indexes(Vec<u32>),
    /// Inference elements and the WHERE clause, matched against the indexes when planned.
    Elems(Vec<InferElem>, Option<Expr>),
}

/// Where a value's transformed expression is (exprLocation after analysis): a row cast to a
/// composite type is a RowExpr at the `::` (coerce_record_to_complex); any other cast's
/// leftmost part (a coerced literal keeps the literal's location, a cast function or
/// relabeling starts at its argument).
fn value_location(n: &Node) -> i32 {
    match inner(n) {
        Some(NodeEnum::TypeCast(tc))
            if tc.location >= 0
                && matches!(tc.arg.as_deref().and_then(inner), Some(NodeEnum::RowExpr(_))) =>
        {
            tc.location
        }
        _ => ast::location(n),
    }
}

/// Per key column of an index, the collation its entries are keyed under when that doesn't
/// sort by bytes or is nondeterministic (`keys::KeyColl`): the index's COLLATE, else the
/// column's, else the expression's (a COLLATE in it, else its columns' one collation), else
/// the database default; a range's, its subtype collation. None: by bytes (btree and hash
/// indexes, and GiST ones' nondeterministic columns; pattern classes, and made ones by a function of a user's, compare bytes:
/// `Catalog::class_keys`).
pub(crate) fn key_colls(
    cat: &crate::catalog::Catalog,
    t: &Table,
    ix: &crate::catalog::Index,
    keys: &[Expr],
) -> Vec<Option<crate::storage::keys::KeyColl>> {
    use crate::types::collation;
    // (GiST's, kept for an exclusion constraint's `=` alone, under a nondeterministic collation: equal values have one key.)
    if ix.method == "gist" {
        let one = |(c, k): (&crate::catalog::IndexColumn, &Expr)| {
            let ty = k.ty();
            let coll = ty.collatable().then(|| collation::by_name(cat, &key_collation(t, c, k)))?.filter(|c| !c.deterministic)?;
            Some(crate::storage::keys::KeyColl { coll: collation::for_strings(coll, &ty)?, bpchar: matches!(ty, DataType::Bpchar(_)) })
        };
        let v: Vec<_> = ix.columns.iter().zip(keys).map(one).collect();
        return if v.iter().any(Option::is_some) { v } else { Vec::new() };
    }
    if !matches!(ix.method.as_str(), "btree" | "hash") {
        return Vec::new();
    }
    // (Index key format 4: bpchar keyed without its trailing spaces under a collation that sorts
    // by bytes too, as bpcharcmp and bpchar_pattern_ops compare it; an index an upgrade couldn't
    // rebuild so, a unique one holding keys equal that way, is left on the keys before
    // (`Catalog::bpchar_legacy_keys`).)
    let trims = !cat.bpchar_legacy_keys.contains(&ix.oid);
    let v: Vec<_> = ix
        .columns
        .iter()
        .zip(keys)
        .map(|(c, k)| {
            match cat.class_keys(c.opclass) {
                crate::catalog::userobj::ClassKeys::Type => {}
                crate::catalog::userobj::ClassKeys::Bytes => return None,
                crate::catalog::userobj::ClassKeys::Trimmed => {
                    return trims.then(|| crate::storage::keys::KeyColl {
                        coll: collation::by_name(cat, "C").expect("the C collation is built in"),
                        bpchar: true,
                    });
                }
            }
            let ty = k.ty();
            let bpchar = matches!(ty, DataType::Bpchar(_));
            let coll = if ty.collatable() {
                let coll = collation::by_name(cat, &key_collation(t, c, k))?;
                match bpchar {
                    true => Some(coll).filter(|c| !c.bytewise() || !c.deterministic || trims),
                    false if trims => collation::for_strings(coll, &ty),
                    false => Some(coll).filter(|c| !c.bytewise() || !c.deterministic),
                }
            } else {
                // Composites by their fields under theirs (index key format 3); enums by their
                // labels' order keys, and what holds enums or bpchar values (format 5).
                collation::for_type(cat, &ty)
            }?;
            Some(crate::storage::keys::KeyColl { coll, bpchar })
        })
        .collect();
    if v.iter().any(Option::is_some) { v } else { Vec::new() }
}

/// `key_colls` of an index over plain columns (its expression keys keyed by bytes).
pub(crate) fn column_key_colls(
    cat: &crate::catalog::Catalog,
    t: &Table,
    ix: &crate::catalog::Index,
) -> Vec<Option<crate::storage::keys::KeyColl>> {
    let keys: Vec<Expr> = ix
        .columns
        .iter()
        .map(|c| match c.key {
            IndexKey::Column(i) => Expr::Col(i, t.columns[i].ty.clone()),
            IndexKey::Expr(_) => Expr::Const(Value::Null, DataType::Int4),
        })
        .collect();
    key_colls(cat, t, ix, &keys)
}

/// For each key column of `ix` how equal values get one key, whatever entries the index itself keeps:
/// as a btree's (inner None: by their bytes). None: they may not.
pub(crate) fn equality_keys(cat: &crate::catalog::Catalog, t: &Table, ix: &crate::catalog::Index, keys: &[Expr]) -> Vec<Option<Option<crate::storage::keys::KeyColl>>> {
    let mut as_btree = crate::catalog::Index { method: "btree".into(), ..ix.clone() };
    for (c, k) in as_btree.columns.iter_mut().zip(keys) {
        c.opclass = 0;
        if k.ty().collatable() {
            c.collation = Some(exclusion_collation(t, ix, c, k));
        }
    }
    let colls = key_colls(cat, t, &as_btree, keys);
    keys.iter()
        .enumerate()
        .map(|(i, k)| match colls.get(i) {
            _ if !cat.equal_has_key(&ix.method, ix.columns[i].opclass, &k.ty()) => None,
            Some(Some(c)) => Some(Some(c.clone())),
            _ => equal_by_bytes(cat, t, &as_btree.columns[i], k).then_some(None),
        })
        .collect()
}

/// The collation of index column `c`, whose key is `k`: its COLLATE, else what the key derives.
fn key_collation(t: &Table, c: &crate::catalog::IndexColumn, k: &Expr) -> String {
    c.collation.clone().or_else(|| expr_collation(t, k)).unwrap_or_else(|| "default".into())
}

/// The collation an exclusion constraint of index `ix` compares its column `c`, whose key is `k`, under. SP-GiST's: by
/// bytes, as spg_text_leaf_consistent finds text's `=` (strategy 3) whatever the column's collation is, so that `A` and `a`
/// go together under one that takes them for equal.
fn exclusion_collation(t: &Table, ix: &crate::catalog::Index, c: &crate::catalog::IndexColumn, k: &Expr) -> String {
    match ix.method.as_str() {
        "spgist" => "C".into(),
        _ => key_collation(t, c, k),
    }
}

/// Whether two values of index column `c` (key `k`) are equal exactly when they are keyed as the
/// same bytes without a `KeyColl`: not under a nondeterministic collation, nor a bpchar without a
/// length, whose trailing spaces don't count, nor what holds one of those.
fn equal_by_bytes(cat: &crate::catalog::Catalog, t: &Table, c: &crate::catalog::IndexColumn, k: &Expr) -> bool {
    use crate::types::collation;
    let ty = k.ty();
    match ty {
        DataType::Enum(..) => true,
        DataType::Bpchar(m) => m >= 0 && collation::by_name(cat, &key_collation(t, c, k)).is_some_and(|c| c.deterministic),
        _ if !ty.equal_keys() => false,
        _ if ty.collatable() => {
            collation::by_name(cat, &key_collation(t, c, k)).is_some_and(|c| c.deterministic && collation::for_strings(c, &ty).is_none_or(|c| c.deterministic))
        }
        _ => collation::for_type(cat, &ty).is_none(),
    }
}

/// The collation of an index expression without a COLLATE clause of its own: what its value is made of derives (a COLLATE in
/// it, a column's; not what a CASE compares). None: the default.
pub(crate) fn expr_collation(t: &Table, k: &Expr) -> Option<String> {
    let colls: Vec<Option<String>> = t.columns.iter().map(|c| c.collation.clone()).collect();
    crate::sql::paths::unnamed_key_collation(&colls, k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineOptions};
    use crate::sql::binder::{Level, VarConflict};

    /// A CHECK and an index expression of an older version's catalog that still name a column dropped since: the name is
    /// nobody's, not the PL/pgSQL variable's in whose function the statement runs.
    #[test]
    fn a_stored_text_never_reaches_the_variables_around_it() {
        let dir = tempfile::tempdir().unwrap();
        let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "old-text-test").unwrap();
        s.query("CREATE TABLE ck (a int, gone int CHECK (gone > 0)); CREATE TABLE ix (a int, gone int); CREATE INDEX ON ix ((gone + 1))").unwrap();
        s.apply_begin();
        for name in ["ck", "ix"] {
            for dropped in [false, true] {
                let r = s.apply_step(|ctx| {
                    let cat = ctx.catalog();
                    let mut t = (**cat.tables.values().find(|t| t.name == name).unwrap()).clone();
                    t.columns[1].dropped = dropped;
                    let mut b = Binder::new(ctx, Vec::new());
                    let mut vars = Level::new();
                    vars.fn_args = Some(vec![(Some("gone".into()), DataType::Int4)]);
                    vars.pl_vars = vec![(None, None)];
                    vars.var_conflict = Some(VarConflict::UseVariable);
                    b.levels = vec![vars, Level::new()];
                    Ok(b.table_rules(&Arc::new(t)).map(|_| ()).map_err(|e| (e.code.to_string(), e.message.to_string())))
                });
                let r = r.unwrap();
                assert_eq!(r.as_ref().map_err(|e| &*e.0).err(), dropped.then_some("XX000"), "{name}, dropped: {dropped}, {r:?}");
            }
        }
    }
}
