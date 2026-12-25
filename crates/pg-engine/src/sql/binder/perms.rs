//! Permissions a statement needs (Postgres's RTEPermissionInfo): collected while binding,
//! checked before the plan runs (and again whenever a cached plan runs).

use super::Binder;
use crate::catalog::acl::{self, ObjKind};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::sql::expr::Expr;
use crate::sql::func::{FnCtx, FuncDef};
use crate::sql::plan::Plan;
use crate::txn::locks::{LockMode, WaitPolicy};
use crate::types::{DataType, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

/// What one relation reference needs.
#[derive(Clone, Debug, Default)]
pub struct RelPerm {
    pub oid: u32,
    /// The role to check as (a view's owner for the relations its query reads).
    pub as_user: Option<u32>,
    pub privs: u32,
    pub select_cols: BTreeSet<i16>,
    pub insert_cols: BTreeSet<i16>,
    pub update_cols: BTreeSet<i16>,
}

#[derive(Clone, Debug, Default)]
pub struct Perms {
    pub rels: Vec<RelPerm>,
    /// User functions called (EXECUTE).
    pub funcs: Vec<u32>,
    /// The transition and final functions of the aggregates called, with the aggregate's owner, who is the
    /// one asked for EXECUTE on them (ExecInitAgg).
    pub agg_funcs: Vec<(u32, u32)>,
    /// Where each call being bound began noting `funcs`: EXECUTE is checked in the plan's
    /// expression order, a call before its arguments (ExecInitFunc), so a call's own
    /// function goes in ahead of what its arguments noted.
    pub call_marks: Vec<usize>,
    /// While binding a table's rules: the functions its generated columns call.
    pub gen_funcs: Vec<u32>,
    /// The relations the statement locks before it runs, in order, with their modes
    /// (rellockmode: AccessShare to read, RowShare to lock rows, RowExclusive to change),
    /// then the members its plan scans and their indexes (the planner's and executor's).
    pub locks: Vec<(u32, LockMode)>,
    /// How many of `locks` the statement names (taken before it is analyzed; a wait for
    /// them can change what it means); the rest the planner and executor take.
    pub named_locks: usize,
    /// The statement's command (CreateCommandName: a SELECT with a data-modifying WITH is a
    /// SELECT), for ExecCheckXactReadOnly; None for what isn't a planned query.
    pub command: Option<&'static str>,
    /// The strength of its first row mark and the query level that has it, outermost first
    /// (the planner's finalrowmarks).
    pub row_mark: Option<(usize, &'static str)>,
    /// A data-modifying WITH query (`hasModifyingCTE`).
    pub modifying_cte: bool,
    /// The version of the catalog it was bound over. A statement may run by it only if that is no
    /// older than the transaction's last lock (`current`). (Raised if a plan is found to fit a newer
    /// one as it is: `lock`.)
    pub over: Over,
}

/// A catalog version (see `Perms::over`).
#[derive(Debug, Default)]
pub struct Over(std::sync::atomic::AtomicU64);

impl Clone for Over {
    fn clone(&self) -> Over {
        Over::from(self.get())
    }
}

impl From<u64> for Over {
    fn from(v: u64) -> Over {
        Over(v.into())
    }
}

impl Over {
    fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn raise(&self, v: u64) {
        self.0.fetch_max(v, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Perms {
    /// Of a statement bound over the catalog of version `over`.
    pub fn new(over: u64) -> Perms {
        Perms { over: over.into(), ..Default::default() }
    }

    /// It was bound over the catalog of version `v` with a command's own changes, which has none.
    pub fn bound_over(&self, v: u64) {
        self.over.raise(v);
    }

    /// Whether what the statement was bound to is what its locks found: it was bound over the catalog
    /// of the transaction's last lock, or a later one. (What another session commits after that
    /// changes no relation the transaction has locked.)
    #[inline]
    pub fn current(&self, ctx: &ExecCtx) -> bool {
        self.over.get() >= ctx.txn.borrow().locked_at()
    }

    /// Whether it changes a relation's rows.
    fn writes(&self) -> bool {
        self.locks.iter().any(|l| l.1 >= LockMode::RowExclusive)
    }
    pub fn is_empty(&self) -> bool {
        self.rels.is_empty() && self.funcs.is_empty() && self.agg_funcs.is_empty() && self.locks.is_empty()
    }

    /// The command's tag when it isn't read only (`CommandIsReadOnly`), which a non-volatile
    /// function can't run.
    pub fn not_read_only(&self) -> Option<&'static str> {
        match self.command {
            Some(c @ ("INSERT" | "UPDATE" | "DELETE" | "MERGE")) => Some(c),
            _ => self.row_mark.map(|m| m.1).or(self.modifying_cte.then_some("SELECT")),
        }
    }

    /// What `other` needs, too.
    pub fn add(&mut self, other: &Perms) {
        for r in &other.rels {
            match self.rels.iter_mut().find(|p| p.oid == r.oid && p.as_user == r.as_user) {
                Some(p) => {
                    p.privs |= r.privs;
                    p.select_cols.extend(&r.select_cols);
                    p.insert_cols.extend(&r.insert_cols);
                    p.update_cols.extend(&r.update_cols);
                }
                None => self.rels.push(r.clone()),
            }
        }
        for f in &other.funcs {
            if !self.funcs.contains(f) {
                self.funcs.push(*f);
            }
        }
        for f in &other.agg_funcs {
            if !self.agg_funcs.contains(f) {
                self.agg_funcs.push(*f);
            }
        }
        for (oid, mode) in &other.locks {
            self.note_lock(*oid, *mode);
        }
    }

    /// Note relation `oid` is locked in `mode` (the stronger, when it already is).
    pub fn note_lock(&mut self, oid: u32, mode: LockMode) {
        match self.locks.iter_mut().find(|(o, _)| *o == oid) {
            Some((_, m)) => *m = (*m).max(mode),
            None => self.locks.push((oid, mode)),
        }
    }

    /// The tables `plan` scans or changes that the binding didn't note (inheritance members,
    /// partitions), then the indexes of every table locked, in the table's mode.
    /// (`members`: some table's inheritance members were put in, maybe in a sub-select, whose plans
    /// are looked at only then.)
    pub fn add_plan_locks(&mut self, plan: &Plan, cat: &crate::catalog::Catalog, members: bool) {
        self.named_locks = self.locks.len();
        plan_locks(plan, &mut |oid, mode| self.note_lock(oid, mode));
        if members {
            sub_select_locks(plan, &mut |oid, mode| self.note_lock(oid, mode));
        }
        // (expand_inherited_rtentry: every member in the mode of the table the query names, and the partitioned
        // tables between, each before what is under it.)
        let found = self.locks.split_off(self.named_locks);
        let above = |oid: u32| cat.table(oid).and_then(|t| t.inherits.first().copied());
        for (oid, mode) in found {
            let named = |oid: u32| self.locks[..self.named_locks].iter().find(|l| l.0 == oid).map(|l| l.1);
            let (mut way, mut top) = (vec![oid], None);
            while top.is_none()
                && let Some(p) = above(*way.last().unwrap())
            {
                top = named(p);
                if top.is_none() {
                    way.push(p);
                }
            }
            // (Under no table the query names: its ancestors aren't the statement's.)
            way.truncate(if top.is_some() { way.len() } else { 1 });
            let mode = if top == Some(LockMode::RowShare) { mode.max(LockMode::RowShare) } else { mode };
            way.into_iter().rev().for_each(|oid| self.note_lock(oid, mode));
        }
        let tables: Vec<(u32, LockMode)> = self.locks.clone();
        for (oid, mode) in tables {
            if let Some(t) = cat.table(oid) {
                for ix in t.pkey_index.iter().chain(t.indexes.iter()) {
                    self.note_lock(*ix, mode);
                }
            }
        }
    }
}

/// `plan_locks` of the sub-selects in a plan's expressions. (Not of what a function's own statement
/// reads, which is locked as it runs.)
fn sub_select_locks(plan: &Plan, note: &mut dyn FnMut(u32, LockMode)) {
    let mut exprs = Vec::new();
    crate::sql::explain::node_exprs(plan, &mut exprs);
    for e in exprs {
        e.walk(&mut |x| {
            if let crate::sql::expr::Expr::Subquery(s) = x
                && !matches!(*s.plan, Plan::Context { .. })
            {
                plan_locks(&s.plan, note);
                sub_select_locks(&s.plan, note);
            }
        });
    }
    for p in crate::sql::explain::plan_inputs(plan) {
        sub_select_locks(p, note);
    }
    if let Plan::With { ctes, .. } = plan {
        ctes.iter().for_each(|(_, p)| sub_select_locks(p, note));
    }
}

/// Relations a plan scans (AccessShare, RowShare under a row mark) and changes (RowExclusive).
fn plan_locks(plan: &Plan, note: &mut dyn FnMut(u32, LockMode)) {
    match plan {
        Plan::Scan(s) => note(
            s.table.oid,
            if s.mark.is_some() { LockMode::RowShare } else { LockMode::AccessShare },
        ),
        Plan::Insert(i) => {
            note(i.rules.table.oid, LockMode::RowExclusive);
            plan_locks(&i.source, note);
        }
        Plan::Update(u) => {
            note(u.rules.table.oid, LockMode::RowExclusive);
            for m in &u.members {
                note(m.rules.table.oid, LockMode::RowExclusive);
            }
            plan_locks(&u.source, note);
        }
        Plan::Delete(d) => {
            note(d.table.oid, LockMode::RowExclusive);
            for m in &d.members {
                note(m.table.oid, LockMode::RowExclusive);
            }
            plan_locks(&d.source, note);
        }
        Plan::Merge(m) => {
            note(m.rules.table.oid, LockMode::RowExclusive);
            // (Those of the target's members that the query reads: the others are pruned.)
            plan_locks(&m.source, &mut |oid, mode| {
                let target = m.members.iter().any(|x| x.rules.table.oid == oid);
                note(oid, if target { mode.max(LockMode::RowExclusive) } else { mode });
            });
        }
        Plan::Filter { input, .. }
        | Plan::Project { input, .. }
        | Plan::ProjectSet { input, .. }
        | Plan::Agg { input, .. }
        | Plan::Window { input, .. }
        | Plan::Sort { input, .. }
        | Plan::Limit { input, .. }
        | Plan::Distinct { input, .. }
        | Plan::LockRows { input, .. }
        | Plan::Barrier { input, .. }
        | Plan::Context { input, .. } => plan_locks(input, note),
        Plan::SetOp { left, right, .. } | Plan::Join { left, right, .. } => {
            plan_locks(left, note);
            plan_locks(right, note);
        }
        Plan::Append { inputs, .. } => {
            for p in inputs.iter() {
                plan_locks(p, note);
            }
        }
        Plan::With { ctes, body, .. } => {
            for (_, p) in ctes.iter() {
                plan_locks(p, note);
            }
            plan_locks(body, note);
        }
        Plan::Recursive { base, recursive, .. } => {
            plan_locks(base, note);
            plan_locks(recursive, note);
        }
        _ => {}
    }
}

impl Binder<'_, '_> {
    /// Note that the statement needs `privs` on relation `oid` (as the current check-as role).
    pub(crate) fn require_rel(&mut self, oid: u32, privs: u32) -> usize {
        // Its rellockmode: a target of INSERT / UPDATE / DELETE changes it, a FROM item
        // locked FOR UPDATE / SHARE (UPDATE with SELECT) locks rows of it.
        let mode = if privs & (acl::INSERT | acl::DELETE) != 0
            || (privs & acl::UPDATE != 0 && privs & acl::SELECT == 0)
        {
            LockMode::RowExclusive
        } else if privs & acl::UPDATE != 0 {
            LockMode::RowShare
        } else {
            LockMode::AccessShare
        };
        self.perms.note_lock(oid, mode);
        if self.cat.table(oid).is_some_and(|t| t.temporary) {
            self.ctx.sess.temp_used.set(true);
            self.ctx.sess.temp_ever.set(true);
        }
        let as_user = self.check_as;
        match self
            .perms
            .rels
            .iter()
            .position(|p| p.oid == oid && p.as_user == as_user)
        {
            Some(i) => {
                self.perms.rels[i].privs |= privs;
                i
            }
            None => {
                self.perms.rels.push(RelPerm {
                    oid,
                    as_user,
                    privs,
                    ..Default::default()
                });
                self.perms.rels.len() - 1
            }
        }
    }

    /// A column of `table` is read.
    pub(crate) fn note_col(&mut self, table: u32, attnum: i16) {
        if table == 0 {
            return;
        }
        let as_user = self.check_as;
        if let Some(p) = self
            .perms
            .rels
            .iter_mut()
            .rev()
            .find(|p| p.oid == table && p.as_user == as_user)
        {
            p.select_cols.insert(attnum);
        }
    }

    /// A column of `table` is read, of the relation in scope at level `lvl`: of the one under a view whose
    /// query is being bound for a write, it is the view's to know (`view_reads`).
    pub(crate) fn note_col_at(&mut self, lvl: usize, table: u32, attnum: i16) {
        match &mut self.view_reads {
            Some((at, reads)) if *at == lvl => {
                reads.insert(attnum);
            }
            _ => self.note_col(table, attnum),
        }
    }

    /// `f`, with what it notes for dependencies dropped: expressions the rewriter or
    /// planner adds (generated columns, defaults), not part of the statement's query tree.
    pub(crate) fn unrecorded<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let at = (self.deps.as_ref().map(Vec::len), self.rowtype_deps.len());
        let r = f(self);
        if let (Some(n), Some(d)) = (at.0, self.deps.as_mut()) {
            d.truncate(n);
        }
        self.rowtype_deps.truncate(at.1);
        r
    }

    /// A column of a function's composite result is read: what's collecting dependencies
    /// notes the composite type's relation's column.
    pub(crate) fn note_rowtype_col(&mut self, col: Option<(u32, i16)>) {
        if let Some(c) = col
            && self.deps.is_some()
            && !self.rowtype_deps.contains(&c)
        {
            self.rowtype_deps.push(c);
        }
    }

    pub(crate) fn note_target_cols(&mut self, idx: usize, cols: &[usize], insert: bool) {
        let p = &mut self.perms.rels[idx];
        for c in cols {
            let n = *c as i16 + 1;
            if insert {
                p.insert_cols.insert(n);
            } else {
                p.update_cols.insert(n);
            }
        }
    }

    /// A built-in function is called: its EXECUTE privilege is checked when it isn't PUBLIC's.
    pub(crate) fn note_builtin_call(&mut self, oid: u32) {
        if self.has_acl(oid) {
            self.require_function(oid);
        }
    }

    /// `note_builtin_call` for the call being bound (ahead of its arguments' functions).
    pub(crate) fn note_builtin_call_first(&mut self, oid: u32) {
        if self.has_acl(oid) {
            self.require_call(oid);
        }
    }

    /// Whether not everybody may be able to call function `oid`: it has an ACL.
    pub(crate) fn has_acl(&self, oid: u32) -> bool {
        acl::builtin_proc_acl(oid).is_some() || self.cat.acl(ObjKind::Function, oid, 0).is_some()
    }

    /// An expression the statement's privileges don't cover, a table's: bound by `f`, it asks for
    /// EXECUTE on what it calls when it is evaluated.
    pub(crate) fn asking(&mut self, f: impl FnOnce(&mut Self) -> Result<Expr>) -> Result<Expr> {
        let outer = std::mem::take(&mut self.perms);
        let r = f(self);
        let own = std::mem::replace(&mut self.perms, outer);
        self.perms.add(&own);
        let oids: Vec<u32> = own.funcs.into_iter().filter(|o| self.has_acl(*o)).collect();
        Ok(match r? {
            e if oids.is_empty() || self.deparse || self.unplanned || self.deps.is_some() || self.refs.is_some() => e,
            e => asking(e, &oids),
        })
    }

    /// The statement uses `e`, a column's default (`asking`): it asks for what that calls before it runs.
    pub(crate) fn note_asked(&mut self, e: &Expr) {
        asked_by(e).into_iter().for_each(|oid| self.require_function(oid));
    }

    /// Checks of one row, set up together at the first one (ExecRelCheck): that asks for what all call.
    pub(crate) fn asking_together(checks: &mut [(String, Expr)]) {
        let all: Vec<u32> = checks.iter().flat_map(|c| asked_by(&c.1)).collect();
        if checks.len() > 1 && !all.is_empty() {
            let first = std::mem::replace(&mut checks[0].1, Expr::bool(true));
            checks[0].1 = asking(first, &all);
        }
    }

    pub(crate) fn require_function(&mut self, oid: u32) {
        if !self.perms.funcs.contains(&oid) {
            self.perms.funcs.push(oid);
        }
    }

    /// `require_function` for the call being bound.
    pub(crate) fn require_call(&mut self, oid: u32) {
        if !self.perms.funcs.contains(&oid) {
            let at = self.perms.call_marks.last().copied().unwrap_or(usize::MAX).min(self.perms.funcs.len());
            self.perms.funcs.insert(at, oid);
        }
    }

    /// USAGE on an explicitly named schema (name lookups through it fail otherwise).
    pub(crate) fn check_schema_usage(&self, schema: &str, loc: i32) -> Result<()> {
        let Some(s) = self.cat.schema_by_name(schema) else {
            return Ok(());
        };
        let me = self.ctx.current_user();
        if self.cat.is_superuser(me) {
            return Ok(());
        }
        // pg_namespace_aclcheck: the session's own temporary schema (`pg_temp`) is usable.
        if schema == "pg_temp" || s.name == self.ctx.sess.temp_schema() {
            return Ok(());
        }
        let (p, _) = self
            .cat
            .obj_mask(ObjKind::Schema, s.oid, me, self.ctx.db_owner());
        if p & acl::USAGE == 0 {
            return Err(super::ast::with_pos(
                Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied for schema {schema}"),
                ),
                loc,
            ));
        }
        Ok(())
    }

    /// Check what the bound statement needs, as the current user.
    pub fn check_perms(&self) -> Result<()> {
        check(&self.perms, self.ctx)
    }
}

/// "table", "view", … for "permission denied for …".
pub fn rel_word(cat: &crate::catalog::Catalog, oid: u32) -> (&'static str, String) {
    if let Some(t) = cat.tables.get(&oid) {
        return (if t.is_foreign() { "foreign table" } else { "table" }, t.name.clone());
    }
    if let Some(v) = cat.views.get(&oid) {
        return (
            if v.materialized {
                "materialized view"
            } else {
                "view"
            },
            v.name.clone(),
        );
    }
    if let Some(s) = cat.sequences.get(&oid) {
        return ("sequence", s.name.clone());
    }
    // (An index was "relation <oid>": `Ddl::note_lock` took that for one dropped while its
    // lock was waited for whenever any DDL committed meanwhile, and failed pg_restore -j's
    // foreign keys, REINDEX and ALTER INDEX with "relation <oid> does not exist".)
    if let Some(i) = cat.indexes.get(&oid) {
        return ("index", i.name.clone());
    }
    if let Some((t, index)) = cat.toast_owner(oid) {
        return (if index { "index" } else { "table" }, t.toast_relname(index));
    }
    match crate::catalog::system::SysTable::by_oid(oid) {
        Some(t) => (
            if t.is_view() { "view" } else { "table" },
            t.name().to_string(),
        ),
        None => ("relation", oid.to_string()),
    }
}

/// A SQL function's statement about to run again after `row_security` was turned off
/// (by an earlier call: `set_config('row_security', 'false', true)`): Postgres re-plans it
/// (the plan depends on the setting), and rewriting it fails for a table whose policies
/// apply (check_enable_rls). With the setting on, the plan made at bind time stands.
pub fn check_row_security(perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    if perms.rels.is_empty()
        || ctx.sess.settings.borrow().get_raw("row_security").as_deref() != Some("off")
    {
        return Ok(());
    }
    let cat = ctx.catalog();
    let me = ctx.current_user();
    let db_owner = ctx.db_owner();
    for p in &perms.rels {
        let Some(t) = cat.tables.get(&p.oid) else {
            continue;
        };
        if !t.rls {
            continue;
        }
        let user = p.as_user.unwrap_or(me);
        if cat.is_superuser(user) || cat.roles.get(&user).is_some_and(|r| r.bypass_rls) {
            continue;
        }
        let owner = cat.has_privs_of_role(user, t.owner, db_owner);
        if owner && !ctx.sess.forces_rls(t) {
            continue;
        }
        let e = Error::new(
            code::INSUFFICIENT_PRIVILEGE,
            format!(
                "query would be affected by row-level security policy for table \"{}\"",
                t.name
            ),
        );
        return Err(if owner {
            e.hint("To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW LEVEL SECURITY.")
        } else {
            e
        });
    }
    Ok(())
}

/// The statement's relations are locked, and it is bound to what they are under the locks: every
/// statement is run through here. `made`: it as bound, of which `perms` are its Perms. If a lock let
/// in what another session committed since, `again` binds it again, in a context whose names are the
/// newer catalog's, and the relations it now names are locked. That ends: a round that locks nothing
/// new is the last, whatever others commit meanwhile. (Parse analysis and planning lock each relation
/// before they read it; a plan made earlier is checked once AcquireExecutorLocks has its locks.)
pub fn locked<T>(ctx: &ExecCtx, mut made: T, perms: impl Fn(&T) -> &Perms, mut again: impl FnMut(&ExecCtx) -> Result<T>) -> Result<T> {
    while !lock(perms(&made), ctx)? {
        made = if ctx.names_stale() { again(&ctx.resynced())? } else { again(ctx)? };
    }
    Ok(made)
}

/// `locked`'s step: lock the relations of a statement. False: it is to be bound again.
pub fn lock(perms: &Perms, ctx: &ExecCtx) -> Result<bool> {
    if perms.locks.is_empty() {
        return Ok(true);
    }
    // (The catalog it was planned over, if that is the statement's now.)
    let planned = ctx.catalog();
    if perms.named_locks < perms.locks.len() {
        // (What the tables it names have for members is looked up under their locks.)
        lock_over(&planned, perms, ctx, perms.named_locks)?;
        if !perms.current(ctx) {
            return Ok(false);
        }
    }
    lock_over(&planned, perms, ctx, perms.locks.len())?;
    if perms.current(ctx) {
        return Ok(true);
    }
    // Members of an inheritance tree are found before they are locked: one that another session took
    // out of it meanwhile, or dropped, is still the statement's (`recheck_child`).
    let now = ctx.catalog();
    if perms.over.get() == planned.version && members_left(&planned, &now, perms) {
        perms.over.raise(now.version);
        return Ok(true);
    }
    Ok(false)
}

/// A table's definition without whose child it is (`ALTER TABLE … NO INHERIT` changes no more of it).
fn alone(t: &crate::catalog::Table) -> Option<serde_json::Value> {
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                ["inherits", "inhcount", "islocal"].iter().for_each(|k| drop(m.remove(*k)));
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut v = serde_json::to_value(t).ok()?;
    strip(&mut v);
    Some(v)
}

/// Whether all that changed of the relations of `perms` between `was` and `now` is that some of their
/// inheritance children are gone or no longer children, or that they got others.
fn members_left(was: &crate::catalog::Catalog, now: &crate::catalog::Catalog, perms: &Perms) -> bool {
    use std::sync::Arc;
    let mut left = Vec::new();
    for (i, (oid, _)) in perms.locks.iter().enumerate() {
        let (Some(old), new) = (was.tables.get(oid), now.tables.get(oid)) else {
            // (An index, a view, a sequence: as they were.)
            if was.indexes.get(oid).map(Arc::as_ptr) != now.indexes.get(oid).map(Arc::as_ptr) && !left.iter().any(|t: &Arc<crate::catalog::Table>| t.indexes.contains(oid) || t.pkey_index == Some(*oid)) {
                return false;
            }
            if was.views.get(oid).map(Arc::as_ptr) != now.views.get(oid).map(Arc::as_ptr) {
                return false;
            }
            continue;
        };
        if new.is_some_and(|n| Arc::ptr_eq(old, n)) {
            continue;
        }
        let child = i >= perms.named_locks && old.partbound.is_none() && !old.inherits.is_empty();
        let same = new.is_none_or(|n| n.inherits != old.inherits && alone(n) == alone(old));
        if !(child && same) {
            return false;
        }
        left.push(old.clone());
    }
    let of = |c: &crate::catalog::Catalog, oid: u32| -> Vec<(u32, usize)> {
        (c.triggers.values().filter(|x| x.table == oid).map(|x| (x.oid, Arc::as_ptr(x) as usize)))
            .chain(c.policies.values().filter(|x| x.table == oid).map(|x| (x.oid, Arc::as_ptr(x) as usize)))
            .chain(c.rules.values().filter(|x| x.table == oid).map(|x| (x.oid, Arc::as_ptr(x) as usize)))
            .collect()
    };
    let mut more = false;
    let as_was = perms.locks.iter().all(|(oid, _)| {
        if left.iter().any(|t| t.oid == *oid) {
            return true;
        }
        let (old, new) = (was.children(*oid), now.children(*oid));
        let parted = was.tables.get(oid).is_some_and(|t| t.partkey.is_some());
        more |= new.iter().any(|c| !old.contains(c));
        of(was, *oid) == of(now, *oid)
            && old.iter().all(|c| new.contains(c) || left.iter().any(|t| t.oid == *c))
            && !(parted && new.iter().any(|c| !old.contains(c)))
    });
    as_was && (more || !left.is_empty())
}

/// A statement whose relations another session changed after it was bound, about to run by what it was
/// bound to: it didn't go through `locked`. It would write by definitions that are no more, a unique
/// index unfilled or a CHECK unasked.
#[cold]
fn stale(perms: &Perms) -> Result<()> {
    debug_assert!(false, "a statement bound before its relations were locked: {perms:?}");
    if perms.writes() {
        return Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent schema change"));
    }
    Ok(())
}

/// ExecCheckPermissions, of a statement whose relations are locked (`locked`).
pub fn check(perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    if perms.is_empty() {
        return Ok(());
    }
    if !perms.locks.is_empty() && !perms.current(ctx) {
        stale(perms)?;
    }
    debug_assert!(ctx.txn.borrow().holds_relations(&perms.locks), "a statement whose relations aren't locked: {perms:?}");
    // The system views' columns read (see `ExecCtx::sys_cols`).
    for p in &perms.rels {
        if !p.select_cols.is_empty()
            && p.oid < crate::catalog::FIRST_USER_OID
            && crate::catalog::system::SysTable::by_oid(p.oid).is_some()
        {
            ctx.sys_cols
                .borrow_mut()
                .entry(p.oid)
                .or_default()
                .extend(p.select_cols.iter().copied());
        }
    }
    // (The catalog by reference: a count every session's statements write, three times
    // a statement with the user and the database owner.)
    ctx.with_catalog(|cat| check_privileges(perms, cat, ctx))?;
    check_xact_read_only(perms, ctx)
}

/// ExecInitFunc: the current role may call functions `oids`. For the calls no statement's `check` has:
/// what a table's defaults, checks, triggers' WHEN, indexes, domains and ALTER TABLE run, and what the
/// planner runs (evaluate_function).
pub fn may_execute(oids: &[u32], ctx: &ExecCtx) -> Result<()> {
    let perms = Perms { funcs: oids.to_vec(), ..Default::default() };
    ctx.with_catalog(|cat| check_privileges(&perms, cat, ctx))
}

/// The functions `e` asks for as it is evaluated (`asking`).
fn asked_by(e: &Expr) -> Vec<u32> {
    let mut out = Vec::new();
    e.walk(&mut |x| {
        if let Expr::Call(d, args, _) = x
            && d.oid == 0
            && d.name == MAY_EXECUTE
        {
            out.extend(args.iter().filter_map(|a| if let Expr::Const(Value::Oid(o), _) = a { Some(*o) } else { None }));
        }
    });
    out
}

/// Asks for what `e` calls, before it is evaluated for any row: where PostgreSQL sets the expression up
/// whatever rows there are.
pub fn ask_now(e: &Expr, ctx: &ExecCtx) -> Result<()> {
    match asked_by(e) {
        oids if oids.is_empty() => Ok(()),
        oids => may_execute(&oids, ctx),
    }
}

/// Asks for the calls of `e` that planning it runs: IMMUTABLE ones over constants (evaluate_function).
/// (Bound for a role that may run one, the call is its value already.)
pub fn ask_planned(e: &Expr, ctx: &ExecCtx) -> Result<()> {
    let mut oids = Vec::new();
    e.walk(&mut |x| {
        if let Expr::Subquery(s) = x
            && s.func == Some('i')
            && s.params.iter().all(|p| matches!(p, Expr::Const(..)))
        {
            oids.extend(s.call.as_ref().and_then(|c| c.asks));
        }
    });
    if oids.is_empty() { Ok(()) } else { may_execute(&oids, ctx) }
}

const MAY_EXECUTE: &str = "may_execute";

/// `e`, which asks whether the role may call functions `oids` whenever it is evaluated
/// (`may_execute`).
fn asking(e: Expr, oids: &[u32]) -> Expr {
    fn ask(args: &[Value], c: &FnCtx) -> Result<Value> {
        let oids: Vec<u32> = args.iter().filter_map(|a| if let Value::Oid(o) = a { Some(*o) } else { None }).collect();
        may_execute(&oids, c.exec)?;
        Ok(Value::Bool(true))
    }
    let def = FuncDef {
        oid: 0,
        name: MAY_EXECUTE,
        args: vec![DataType::Oid; oids.len()],
        variadic: false,
        spread: false,
        ret: crate::sql::func::Ret::Fixed(DataType::Bool),
        strict: false,
        volatility: 's',
        imp: ask,
        min_args: oids.len(),
        srf: None,
        out_cols: Vec::new(),
        arg_names: Vec::new(),
        defaults: Vec::new(),
        coll: None,
    };
    let args = oids.iter().map(|o| Expr::Const(Value::Oid(*o), DataType::Oid)).collect();
    let ty = e.ty();
    Expr::Case {
        operand: None,
        whens: vec![(Expr::Call(Arc::new(def), args, DataType::Bool), e)],
        else_: Some(Box::new(Expr::Const(Value::Null, ty.clone()))),
        ty,
    }
}

/// `check`'s privileges of the relations and functions, over `cat`.
pub(crate) fn check_privileges(perms: &Perms, cat: &crate::catalog::Catalog, ctx: &ExecCtx) -> Result<()> {
    let me = ctx.sess.current_role(cat);
    // (Looked up only when a check needs it: a superuser's need none.)
    let owner_cell = std::cell::OnceCell::new();
    let db_owner = || *owner_cell.get_or_init(|| ctx.sess.db_owner(cat));
    for p in &perms.rels {
        let user = p.as_user.unwrap_or(me);
        if cat.is_superuser(user) {
            continue;
        }
        let db_owner = db_owner();
        let Some((held, _)) = cat.rel_mask(p.oid, user, db_owner) else {
            continue;
        };
        let mut need = p.privs;
        if !p.select_cols.is_empty() {
            need |= acl::SELECT;
        }
        let remaining = need & !held;
        if remaining == 0 {
            continue;
        }
        let denied = || {
            let (word, name) = rel_word(cat, p.oid);
            Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for {word} {name}"),
            )
        };
        if remaining & !(acl::SELECT | acl::INSERT | acl::UPDATE) != 0 {
            return Err(denied());
        }
        // Column privileges can stand in for missing table privileges.
        for (bit, cols) in [
            (acl::SELECT, &p.select_cols),
            (acl::INSERT, &p.insert_cols),
            (acl::UPDATE, &p.update_cols),
        ] {
            if remaining & bit == 0 {
                continue;
            }
            let ok = if cols.is_empty() || cols.contains(&0) {
                let all_cols = cols.contains(&0);
                // (With a system catalog's built-in column grants: pg_subscription's.)
                let builtin = crate::catalog::system::SysTable::by_oid(p.oid)
                    .map_or(0, |t| t.columns().len() as i32);
                let col_entries: Vec<i32> = cat
                    .acls
                    .iter()
                    .filter(|a| a.class == 1259 && a.oid == p.oid && a.sub > 0)
                    .map(|a| a.sub)
                    .chain((1..=builtin).filter(|&c| crate::catalog::acl::sys_column_public(p.oid, c)))
                    .collect();
                if all_cols {
                    let live: Vec<i32> = match (cat.tables.get(&p.oid), cat.views.get(&p.oid)) {
                        (Some(t), _) => t.live_columns().map(|(i, _)| i as i32 + 1).collect(),
                        (None, Some(v)) => (1..=v.columns.len() as i32).collect(),
                        (None, None) => Vec::new(),
                    };
                    !live.is_empty() && live.iter().all(|c| cat.col_mask(p.oid, *c, user, db_owner).0 & bit != 0)
                } else {
                    col_entries
                        .into_iter()
                        .any(|c| cat.col_mask(p.oid, c, user, db_owner).0 & bit != 0)
                }
            } else {
                cols.iter()
                    .all(|c| cat.col_mask(p.oid, *c as i32, user, db_owner).0 & bit != 0)
            };
            if !ok {
                return Err(denied());
            }
        }
    }
    let called = perms.funcs.iter().map(|f| (f, me)).chain(perms.agg_funcs.iter().map(|(f, owner)| (f, *owner)));
    for (f, who) in called {
        if cat.is_superuser(who) {
            continue;
        }
        let (held, _) = cat.obj_mask(ObjKind::Function, *f, who, db_owner());
        if held & acl::EXECUTE == 0 {
            let (word, name) = match cat.functions.get(f) {
                Some(f) => (
                    if f.procedure {
                        "procedure"
                    } else if f.agg.is_some() {
                        "aggregate"
                    } else {
                        "function"
                    },
                    f.name.clone(),
                ),
                None => (
                    "function",
                    crate::sql::func::registry()
                        .funcs
                        .values()
                        .flatten()
                        .find(|d| d.oid == *f)
                        .map(|d| d.name.to_string())
                        .or_else(|| {
                            crate::catalog::system::builtin_proc_sigs()
                                .iter()
                                .find(|p| p.oid == *f)
                                .map(|p| p.name.to_string())
                        })
                        .unwrap_or_else(|| f.to_string()),
                ),
            };
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for {word} {name}"),
            ));
        }
    }
    Ok(())
}

/// ExecCheckXactReadOnly: in a read-only transaction, a statement needing more than SELECT
/// on a relation outside the temporary schema fails before it runs, whether or not it would
/// change a row, in a function's statement too.
fn check_xact_read_only(perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    let Some(cmd) = perms.command else { return Ok(()) };
    if !ctx.txn.borrow().read_only {
        return Ok(());
    }
    let cat = ctx.catalog();
    let writes = perms.rels.iter().any(|p| {
        p.privs & !acl::SELECT != 0
            && !cat.table(p.oid).is_some_and(|t| cat.schema_name(t.schema).starts_with("pg_temp"))
    });
    if writes {
        return Err(Error::new(
            code::READ_ONLY_SQL_TRANSACTION,
            format!("cannot execute {cmd} in a read-only transaction"),
        ));
    }
    Ok(())
}

/// Take the locks of the relations the statement names (what parse analysis locks): for one that is
/// only analyzed now.
pub fn lock_named_relations(perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    lock_some(perms, ctx, perms.named_locks)
}

/// The same without what is read through a view, by its owner's rights: a view's definition
/// isn't expanded when a view over it is made.
pub fn lock_directly_named(perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    let direct = |oid: u32| perms.rels.iter().any(|r| r.oid == oid && r.as_user.is_none());
    let mut p = Perms::default();
    p.locks = perms.locks[..perms.named_locks.min(perms.locks.len())].iter().filter(|(o, _)| direct(*o)).copied().collect();
    p.named_locks = p.locks.len();
    lock_some(&p, ctx, p.named_locks)
}

fn lock_some(perms: &Perms, ctx: &ExecCtx, n: usize) -> Result<()> {
    if perms.locks.is_empty() {
        return Ok(());
    }
    lock_over(&ctx.catalog(), perms, ctx, n)
}

/// `cat`: the catalog the statement was planned over.
fn lock_over(cat: &crate::catalog::Catalog, perms: &Perms, ctx: &ExecCtx, n: usize) -> Result<()> {
    for (i, (oid, mode)) in perms.locks[..n.min(perms.locks.len())].iter().enumerate() {
        let name = || rel_word(cat, *oid).1;
        let child = i >= perms.named_locks;
        let before = if child { ctx.catalog_version() } else { 0 };
        ctx.txn
            .borrow_mut()
            .lock_relation(*oid, *mode, WaitPolicy::Block, &name)?;
        // An inheritance child the plan found, locked after a wait (find_all_inheritors):
        // looked at again as other transactions left it.
        if child && ctx.catalog_version() != before {
            recheck_child(cat, *oid, perms, ctx)?;
        }
    }
    Ok(())
}

/// An inheritance child after waiting for its lock: one dropped meanwhile is left out (it
/// reads as empty); one whose columns no longer match a parent the statement reads fails as
/// make_inh_translation_list does.
fn recheck_child(planned: &crate::catalog::Catalog, oid: u32, perms: &Perms, ctx: &ExecCtx) -> Result<()> {
    let Some(old) = planned.tables.get(&oid) else {
        return Ok(());
    };
    if old.inherits.is_empty() || old.partbound.is_some() {
        return Ok(());
    }
    let now = ctx.catalog();
    let Some(child) = now.tables.get(&oid) else {
        ctx.gone_rels.borrow_mut().insert(oid);
        return Ok(());
    };
    for p in &old.inherits {
        if !perms.locks.iter().any(|(o, _)| o == p) {
            continue;
        }
        let Some(parent) = now.tables.get(p) else { continue };
        for pc in parent.columns.iter().filter(|c| !c.dropped) {
            let Some(cc) = child.columns.iter().find(|c| !c.dropped && c.name == pc.name) else {
                return Err(crate::error::internal(format!(
                    "could not find inherited attribute \"{}\" of relation \"{}\"",
                    pc.name, child.name
                )));
            };
            if cc.ty != pc.ty {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "attribute \"{}\" of relation \"{}\" does not match parent's type",
                        pc.name, child.name
                    ),
                ));
            }
            if cc.collation != pc.collation {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "attribute \"{}\" of relation \"{}\" does not match parent's collation",
                        pc.name, child.name
                    ),
                ));
            }
        }
    }
    Ok(())
}
