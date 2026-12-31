//! Permissions a statement needs (Postgres's RTEPermissionInfo): collected while binding,
//! checked before the plan runs (and again whenever a cached plan runs).

use super::Binder;
use crate::catalog::acl::{self, ObjKind};
use crate::error::{Error, Result, code};
use crate::exec::ExecCtx;
use crate::session::state::Use;
use crate::sql::plan::Plan;
use crate::txn::locks::{LockMode, WaitPolicy};
use std::collections::BTreeSet;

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

/// Nobody's: a role what is needed of a target is noted for when that isn't to be asked.
pub(crate) const ASIDE: u32 = u32::MAX;

#[derive(Clone, Debug, Default)]
pub struct Perms {
    pub rels: Vec<RelPerm>,
    /// User functions called (EXECUTE).
    pub funcs: Vec<u32>,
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
    /// Those of `locks` that it only reads and its plan doesn't: a join that was removed, a part that is never true, the
    /// parent of the partitions that are read. They are locked, not open (`open`).
    pub unread: Vec<u32>,
    /// How many of `locks` the statement names (taken before it is analyzed; a wait for
    /// them can change what it means); the rest the planner and executor take.
    pub named_locks: usize,
    /// The statement's command (CreateCommandName: a SELECT with a data-modifying WITH is a
    /// SELECT), for ExecCheckXactReadOnly; None for what isn't a planned query.
    pub command: Option<&'static str>,
    /// The strength of its first row mark and the query level that has it, outermost first
    /// (the planner's finalrowmarks).
    pub row_mark: Option<(usize, &'static str)>,
    /// It reads or changes a temporary relation, maybe another session's (`check_temporary`).
    pub temporary: bool,
    /// Of the temporary tables, those that planning looks at to scan them (`planned_temporary`), and whether it is for a sub-select in an
    /// expression, or one in FROM that isn't merged into the query above, which isn't planned if it is folded away or nothing is read of it.
    pub scanned: Vec<(u32, bool)>,
    /// Then, the tables that the plan scans, unless a condition on one calls an SQL function: PostgreSQL, which merges that into the
    /// condition, may know by it that no row is asked for.
    pub scans: Vec<u32>,
    /// A data-modifying WITH query (`hasModifyingCTE`).
    pub modifying_cte: bool,
    /// The version of the catalog it was bound over. A statement may run by it only if that is no
    /// older than the transaction's last lock (`current`). (Raised if a plan is found to fit a newer
    /// one as it is: `lock`.)
    pub over: Over,
    /// Of the functions it calls whose statements it holds the plans of (`Plan::Context::folds`).
    pub folds: Vec<std::sync::Arc<crate::sql::plan::Folds>>,
}

/// A catalog version (see `Perms::over`).
#[derive(Debug, Default)]
pub struct Over(std::sync::atomic::AtomicU64);

/// A catalog as a statement is bound over it: its version, and whether the transaction had changes of its own in it
/// (`TxnState::bound`). Versions only grow, whoever makes them; but one with changes of the transaction's own is taken back
/// by a ROLLBACK or ROLLBACK TO (`Undone`), and is higher than what is read then.
#[derive(Debug, Clone, Copy)]
pub struct Bound {
    pub version: u64,
    pub own: bool,
}

/// The catalog versions that a session's transactions made and that were taken back: by ROLLBACK, ROLLBACK TO, a COMMIT that
/// failed, or a PREPARE TRANSACTION, whose changes are others' from then on. Only what is bound over a version with a
/// transaction's own changes (`Bound::own`) is looked up here: others' commits get versions in between.
#[derive(Debug, Default)]
pub struct Undone {
    any: std::sync::atomic::AtomicBool,
    /// Above the first, up to the second.
    ranges: std::sync::Mutex<Vec<(u64, u64)>>,
}

impl Undone {
    /// More than this aren't told apart: the oldest become one, with what lies between. (A plan as old as that is bound again.)
    const MOST: usize = 64;

    pub fn add(&self, above: u64, upto: u64) {
        let mut r = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        // (Back to an earlier savepoint, or the transaction's start: with what was taken back since.)
        r.retain(|x| x.0 < above || x.1 > upto);
        r.push((above, upto));
        if r.len() > Self::MOST {
            let first = r.remove(0);
            r[0].0 = r[0].0.min(first.0);
            r[0].1 = r[0].1.max(first.1);
        }
        self.any.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn has(&self, version: u64) -> bool {
        self.any.load(std::sync::atomic::Ordering::Relaxed)
            && self.ranges.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(above, upto)| above < version && version <= upto)
    }
}

impl Clone for Over {
    fn clone(&self) -> Over {
        Over(self.0.load(std::sync::atomic::Ordering::Relaxed).into())
    }
}

impl From<Bound> for Over {
    fn from(b: Bound) -> Over {
        Over(Self::pack(b).into())
    }
}

impl Over {
    fn pack(b: Bound) -> u64 {
        b.version << 1 | b.own as u64
    }
    fn get(&self) -> Bound {
        let v = self.0.load(std::sync::atomic::Ordering::Relaxed);
        Bound { version: v >> 1, own: v & 1 != 0 }
    }
    /// It stands over `b` too. (Several sessions may say so of a plan they share, of committed versions: the newest stays.)
    fn set(&self, b: Bound) {
        use std::sync::atomic::Ordering::Relaxed;
        match b.own || self.get().own {
            true => self.0.store(Self::pack(b), Relaxed),
            false => _ = self.0.fetch_max(Self::pack(b), Relaxed),
        }
    }
}

impl Perms {
    /// Of a statement bound over the catalog `over`.
    pub fn new(over: Bound) -> Perms {
        Perms { over: over.into(), ..Default::default() }
    }

    /// It was bound over catalog `b` with a command's own changes, which have no version; or it stays, over `b`, as it is.
    pub fn bound_over(&self, b: Bound) {
        self.over.set(b);
    }

    /// Whether what the statement was bound to is what its locks found: it was bound over the catalog
    /// of the transaction's last lock, or a later one, that wasn't taken back since. (What another session commits
    /// after that changes no relation the transaction has locked: it never makes a statement stale, nor does the
    /// transaction's own catalog following it, which gives that a new version.)
    #[inline]
    pub fn current(&self, ctx: &ExecCtx) -> bool {
        let (over, txn) = (self.over.get(), ctx.txn.borrow());
        over.version >= txn.locked_at() && !(over.own && txn.undone.has(over.version))
    }

    /// Whether planning a function's statement in it failed: the statement is bound again to run again.
    pub fn bind_again(&self) -> bool {
        self.folds.iter().any(|f| f.bind_again())
    }

    /// Whether it changes a relation's rows.
    fn writes(&self) -> bool {
        self.locks.iter().any(|l| l.1 >= LockMode::RowExclusive)
    }
    pub fn is_empty(&self) -> bool {
        self.rels.is_empty() && self.funcs.is_empty() && self.locks.is_empty()
    }

    /// The command's tag when it isn't read only (`CommandIsReadOnly`), which a non-volatile
    /// function can't run.
    pub fn not_read_only(&self) -> Option<&'static str> {
        match self.command {
            Some(c @ ("INSERT" | "UPDATE" | "DELETE" | "MERGE")) => Some(c),
            _ => self.row_mark.map(|m| m.1).or(self.modifying_cte.then_some("SELECT")),
        }
    }

    /// The built-ins it calls that not everybody may (`ExecCtx::closed_asked`).
    pub fn closed(&self) -> impl Iterator<Item = u32> + '_ {
        self.funcs.iter().copied().filter(|f| *f < crate::catalog::FIRST_USER_OID && acl::restricted_proc(*f))
    }

    /// What `other` needs, too.
    pub fn add(&mut self, other: &Perms) {
        self.unread.retain(|o| other.unread.contains(o) || !other.locks.iter().any(|l| l.0 == *o));
        self.unread.extend(other.unread.iter().filter(|o| !self.locks.iter().any(|l| l.0 == **o)));
        self.temporary |= other.temporary;
        self.scanned.extend(&other.scanned);
        self.scans.extend(&other.scans);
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
        for (oid, mode) in &other.locks {
            self.note_lock(*oid, *mode);
        }
        self.folds.extend(other.folds.iter().cloned());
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
        // (Mostly each is in the plan itself; the sub-selects are looked at if one isn't.)
        let only_read = |l: &&(u32, LockMode)| l.1 <= LockMode::RowShare && cat.table(l.0).is_some();
        let mut read = Vec::new();
        plan_reads(plan, false, &mut read);
        if self.locks.iter().filter(only_read).any(|l| !read.contains(&l.0)) {
            plan_reads(plan, true, &mut read);
        }
        self.unread = self.locks.iter().filter(only_read).map(|l| l.0).filter(|o| !read.contains(o)).collect();
        if self.temporary {
            sure_scans(plan, &mut self.scans);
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

impl Perms {
    /// The relations the statement has open while it runs, and what it does with them. (What it changes always is, also where its plan has none of it: DDL on
    /// that is what leaves wrong rows.)
    pub fn open(&self) -> impl Iterator<Item = (u32, Use)> + '_ {
        let does = |m: LockMode| if m >= LockMode::RowExclusive { Use::Writes } else { Use::Reads };
        self.locks.iter().filter(|l| !self.unread.contains(&l.0)).map(move |l| (l.0, does(l.1)))
    }
}

/// The relations `plan` reads or changes, with those of its expressions' sub-selects (`subs`). Not what a function's own
/// statement does, which says so itself as it runs.
pub(crate) fn plan_reads(plan: &Plan, subs: bool, out: &mut Vec<u32>) {
    match plan {
        Plan::Scan(s) => out.push(s.table.oid),
        Plan::Insert(i) => out.push(i.rules.table.oid),
        Plan::Update(u) => out.extend(u.members.iter().map(|m| m.rules.table.oid).chain([u.rules.table.oid])),
        Plan::Delete(d) => out.extend(d.members.iter().map(|m| m.table.oid).chain([d.table.oid])),
        Plan::Merge(m) => out.extend(m.members.iter().map(|x| x.rules.table.oid).chain([m.rules.table.oid])),
        Plan::Context { perms: Some(_), .. } => return,
        _ => {}
    }
    if subs {
        let mut exprs = Vec::new();
        crate::sql::explain::node_exprs(plan, &mut exprs);
        for e in exprs {
            e.walk(&mut |x| {
                if let crate::sql::expr::Expr::Subquery(s) = x {
                    plan_reads(&s.plan, true, out);
                }
            });
        }
    }
    crate::sql::explain::plan_children(plan).into_iter().for_each(|p| plan_reads(p, subs, out));
}

/// What `Perms::scans` has of `plan`.
fn sure_scans(plan: &Plan, out: &mut Vec<u32>) {
    let calls = |e: &crate::sql::expr::Expr| {
        let mut found = false;
        e.walk(&mut |x| found |= matches!(x, crate::sql::expr::Expr::Subquery(s) if s.func.is_some()));
        found
    };
    match plan {
        Plan::Scan(s) if !s.filter.as_ref().is_some_and(calls) => out.push(s.table.oid),
        Plan::Filter { pred, .. } if calls(pred) => return,
        Plan::Context { perms: Some(_), .. } => return,
        _ => {}
    }
    let mut exprs = Vec::new();
    crate::sql::explain::node_exprs(plan, &mut exprs);
    for e in exprs {
        e.walk(&mut |x| {
            if let crate::sql::expr::Expr::Subquery(s) = x {
                sure_scans(&s.plan, out);
            }
        });
    }
    crate::sql::explain::plan_children(plan).into_iter().for_each(|p| sure_scans(p, out));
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
            self.perms.temporary = true;
        } else if self.cat.sequences.get(&oid).is_some_and(|s| self.cat.schema_name(s.schema).starts_with("pg_temp")) {
            self.perms.temporary = true;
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

    /// Whom what the statement being bound needs of its target is noted for. (`ASIDE`: it is noted already, and this,
    /// of whichever relation it writes now, is dropped. By the reference, not the relation: another reference to it
    /// needs what it needs.)
    pub(crate) fn target_as(&self) -> Option<u32> {
        if self.target_noted { Some(ASIDE) } else { self.check_as }
    }

    /// What was noted of `oid` for `check_as` since `before`, the target's own: dropped.
    pub(crate) fn noted_aside(&mut self, oid: u32, before: Vec<RelPerm>) {
        let as_user = self.check_as;
        let of = |p: &RelPerm| p.oid == oid && p.as_user == as_user;
        let had = before.into_iter().find(|p| of(p));
        self.perms.rels.retain_mut(|p| match &had {
            _ if !of(p) => true,
            Some(q) => {
                p.clone_from(q);
                true
            }
            None => false,
        });
    }

    /// The statement's plan scans `t`, a table of its FROM list or one whose rows it changes.
    pub(crate) fn scans(&mut self, t: &crate::catalog::Table) {
        if t.temporary {
            self.perms.scanned.push((t.oid, false));
        }
    }

    /// What was bound since there were `from` of `Perms::scanned` is a query of its own: a sub-select in an expression, or one in FROM that isn't
    /// merged into the query above.
    pub(crate) fn scans_apart(&mut self, from: usize) {
        self.perms.scanned.iter_mut().skip(from).for_each(|t| t.1 = true);
    }

    /// `require_rel` of the target.
    pub(crate) fn require_target(&mut self, oid: u32, privs: u32) -> usize {
        let to = self.target_as();
        let saved = std::mem::replace(&mut self.check_as, to);
        let at = self.require_rel(oid, privs);
        self.check_as = saved;
        at
    }

    /// `note_col` of the target, or of another relation (`of_target` false).
    pub(crate) fn note_col_of(&mut self, of_target: bool, table: u32, attnum: i16) {
        let to = if of_target { self.target_as() } else { self.check_as };
        let saved = std::mem::replace(&mut self.check_as, to);
        self.note_col(table, attnum);
        self.check_as = saved;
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
        if acl::builtin_proc_acl(oid).is_some() || self.cat.acl(ObjKind::Function, oid, 0).is_some()
        {
            self.require_function(oid);
        }
    }

    /// `note_builtin_call` for the call being bound (ahead of its arguments' functions).
    pub(crate) fn note_builtin_call_first(&mut self, oid: u32) {
        if acl::builtin_proc_acl(oid).is_some() || self.cat.acl(ObjKind::Function, oid, 0).is_some()
        {
            self.require_call(oid);
        }
    }

    /// The built-in functions `exprs` call, bound on their own account, are the statement's to run.
    pub(crate) fn note_calls(&mut self, exprs: &[crate::sql::expr::Expr]) {
        for e in exprs {
            let mut called = Vec::new();
            e.walk(&mut |x| {
                if let crate::sql::expr::Expr::Call(d, ..) = x {
                    called.push(d.oid);
                }
            });
            called.into_iter().for_each(|oid| self.note_builtin_call(oid));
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
    let mut rounds = Rounds::default();
    while !lock(perms(&made), ctx)? {
        rounds.again(ctx)?;
        made = if ctx.names_stale() { again(&ctx.resynced())? } else { again(ctx)? };
    }
    Ok(made)
}

/// How often a statement was bound again because its locks found another catalog than it was bound over. **Every loop
/// around `lock` counts its rounds by one.**
#[derive(Default)]
pub struct Rounds {
    over: Option<u64>,
    n: u32,
}

impl Rounds {
    /// Over one catalog this many are enough to know that no binding fits it.
    const MOST: u32 = 8;

    /// One more. A cancel, a timeout or the end of the session ends it here: the locks may be held already, so that nothing
    /// waits where that is looked for. True: it is the second over the same catalog, where one is enough; what is kept for the
    /// statement was taken for bound over it, and has to go.
    pub fn again(&mut self, ctx: &ExecCtx) -> Result<bool> {
        ctx.txn.borrow().check_cancel()?;
        let now = Some(ctx.catalog_version());
        self.n = if std::mem::replace(&mut self.over, now) == now { self.n + 1 } else { 1 };
        match self.n {
            1 => Ok(false),
            n if n <= Self::MOST => Ok(true),
            _ => Err(crate::error::internal("a statement bound again and again over the same catalog")),
        }
    }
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
    if perms.over.get().version == planned.version && members_left(&planned, &now, perms) {
        perms.over.set(ctx.bound(now.version));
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
    ctx.sess.uses(perms.open());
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
    if perms.temporary {
        ctx.with_catalog(|cat| planned_temporary(perms, cat, ctx))?;
    }
    ctx.with_catalog(|cat| check_privileges(perms, cat, ctx))?;
    if perms.temporary {
        ctx.with_catalog(|cat| check_temporary(perms, cat, ctx))?;
    }
    ctx.closed_asked.borrow_mut().extend(perms.closed());
    check_xact_read_only(perms, ctx)
}

/// Another session's temporary relations aren't read or written, whoever asks: Postgres keeps their rows in that
/// session's local buffers (ReadBufferExtended). A table's are refused as the statement comes to them (`exec::others`).
fn check_temporary(perms: &Perms, cat: &crate::catalog::Catalog, ctx: &ExecCtx) -> Result<()> {
    if perms.rels.iter().any(|p| cat.sequences.get(&p.oid).is_some_and(|s| ctx.sess.others_temp(cat, s.schema))) {
        return Err(others_temporary("access"));
    }
    if perms.rels.iter().any(|p| cat.tables.get(&p.oid).is_some_and(|t| ctx.sess.others_temp(cat, t.schema))) {
        ctx.sess.others_named.set(true);
    }
    Ok(())
}

/// And what planning finds of them before the caller's rights are asked, but for those on views (they are asked as a view is expanded): a
/// partition that is left to be scanned (expand_partitioned_rtentry), the root of each btree index of a table that is (get_relation_info).
fn planned_temporary(perms: &Perms, cat: &crate::catalog::Catalog, ctx: &ExecCtx) -> Result<()> {
    let theirs = |o: &u32| cat.tables.get(o).filter(|t| ctx.sess.others_temp(cat, t.schema));
    let of_a_scan = |t: &crate::catalog::Table| perms.scanned.iter().any(|o| cat.inheritors(o.0).contains(&t.oid));
    let named = |t: &crate::catalog::Table| perms.rels.iter().any(|p| p.oid == t.oid);
    let partition = perms.scans.iter().filter_map(theirs).any(|t| t.partbound.is_some() && !named(t) && of_a_scan(t));
    let btree = |t: &crate::catalog::Table| {
        t.partkey.is_none() && t.pkey_index.iter().chain(&t.indexes).any(|i| cat.indexes.get(i).is_some_and(|i| i.method == "btree"))
    };
    let index = perms.scanned.iter().filter(|o| !(o.1 && perms.unread.contains(&o.0))).filter_map(|o| theirs(&o.0)).any(|t| btree(t));
    if !partition && !index {
        return Ok(());
    }
    let views = Perms { rels: perms.rels.iter().filter(|p| cat.views.contains_key(&p.oid)).cloned().collect(), ..Default::default() };
    check_privileges(&views, cat, ctx)?;
    Err(if partition { crate::error::internal("temporary relation from another session found as partition") } else { others_temporary("access") })
}

/// What a session is told that would `act` on another's temporary table.
pub(crate) fn others_temporary(act: &str) -> Error {
    Error::new(code::FEATURE_NOT_SUPPORTED, format!("cannot {act} temporary tables of other sessions"))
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
                    let n = cat
                        .tables
                        .get(&p.oid)
                        .map_or(0, |t| t.columns.iter().filter(|c| !c.dropped).count());
                    n > 0
                        && (1..=n as i32)
                            .all(|c| cat.col_mask(p.oid, c, user, db_owner).0 & bit != 0)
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
    for f in &perms.funcs {
        if cat.is_superuser(me) {
            break;
        }
        let (held, _) = cat.obj_mask(ObjKind::Function, *f, me, db_owner());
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

/// EXECUTE on function `oid`, of the current user.
pub(crate) fn may_run(oid: u32, ctx: &ExecCtx) -> Result<()> {
    check_privileges(&Perms { funcs: vec![oid], ..Perms::default() }, &ctx.catalog(), ctx)
}
