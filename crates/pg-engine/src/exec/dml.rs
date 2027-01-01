//! INSERT / UPDATE / DELETE: defaults, generated columns, NOT NULL / CHECK / domain checks,
//! unique and primary keys, index maintenance, foreign keys (both sides, with referential
//! actions), ON CONFLICT, row locking with READ COMMITTED re-checks, and RETURNING.

use super::ri::{self, Asked, Does, Query};
use super::scan::{
    Locked, NUM_SYS_COLS, data_key, decode_table_row, index_entry_key,
    index_value_prefix, lock_current, sys_values, Xltw,
};
use super::trigger::{self, AfterRow};
use super::{BoxNode, ExecCtx, Node, Row, eval_all};
use crate::catalog::trigger_type as tt;
use crate::catalog::{ConstraintKind, FkAction, IndexKey, Table};
use crate::error::{Error, Frame, Result, code};
use crate::sql::expr::{Expr, eval, eval_bool};
use crate::sql::plan::{
    BoundIndex, ConflictAction, CopyLines, DeletePlan, InsertPlan, OldNew, PartLeaf, PartRouter, PartRouting, PartTarget,
    RowMark, TableRules, UpdatePlan, Wait,
};
use crate::storage::keys::{encode_index_value, encode_value, index_prefix, prefix_end};
use crate::txn::{DeferredFk, Taken};
use crate::txn::locks::{LockMode, RowLockMode, WaitPolicy};
use crate::types::text::format_value;
use crate::types::{DataType, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

thread_local! {
    /// The target of each running INSERT / UPDATE / MERGE (innermost last) and the columns
    /// it assigns: what a failing row's description may show (ExecBuildSlotValueDescription).
    /// (The columns by position, inline: their names are looked up only for a failing row.)
    static DML_TARGETS: std::cell::RefCell<Vec<(Arc<Table>, smallvec::SmallVec<[usize; 8]>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// While alive, `table` is the running statement's target, assigning columns `cols` (its
/// own, by position).
pub struct DmlTarget;

impl DmlTarget {
    pub fn push(table: Arc<Table>, cols: impl IntoIterator<Item = usize>) -> DmlTarget {
        let cols = cols.into_iter().collect();
        DML_TARGETS.with(|s| s.borrow_mut().push((table, cols)));
        DmlTarget
    }
}

impl Drop for DmlTarget {
    fn drop(&mut self) {
        DML_TARGETS.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// ExecBuildSlotValueDescription: "(1, null, abc)", or "(a, c) = (1, abc)" when the user may
/// see only some columns (those with SELECT, or assigned); None when nothing may be shown.
/// A row written to a partition through its partitioned table shows as the root's row.
pub fn failing_row(t: &Table, row: &[Value], ctx: &ExecCtx) -> Option<String> {
    let cat = ctx.catalog();
    let target = DML_TARGETS.with(|s| s.borrow().last().cloned());
    let mut rel: Arc<Table> = Arc::new(t.clone());
    let mut vals: Vec<Value> = row.to_vec();
    let mut modified: Vec<String> = Vec::new();
    if let Some((root, cols)) = target {
        let cols: Vec<String> = cols.iter().filter_map(|&i| root.columns.get(i).map(|c| c.name.clone())).collect();
        if root.oid == t.oid {
            modified = cols;
        } else if cat.inheritors(root.oid).contains(&t.oid) {
            // (A partition written through its partitioned table, or a member of an
            // inheritance tree updated through its parent: ri_RootResultRelInfo's row.)
            let mut v = vec![Value::Null; root.columns.len()];
            for (i, c) in root.live_columns() {
                if let Some(j) = t.column_index(&c.name) {
                    v[i] = row.get(j).cloned().unwrap_or(Value::Null);
                }
            }
            vals = v;
            rel = root;
            modified = cols;
        }
    }
    if rel.rls
        && crate::sql::binder::Binder::new(ctx, Vec::new())
            .rls_enabled(&rel)
            .unwrap_or(true)
    {
        return None;
    }
    let me = ctx.current_user();
    let db_owner = ctx.db_owner();
    let table_perm = cat.is_superuser(me)
        || cat
            .rel_mask(rel.oid, me, db_owner)
            .is_some_and(|m| m.0 & crate::catalog::acl::SELECT != 0);
    let mut names = Vec::new();
    let mut parts = Vec::new();
    for (i, c) in rel.live_columns() {
        if !table_perm {
            let seen = modified.contains(&c.name)
                || cat.col_mask(rel.oid, i as i32 + 1, me, db_owner).0 & crate::catalog::acl::SELECT
                    != 0;
            if !seen {
                continue;
            }
            names.push(c.name.clone());
        }
        let v = match &vals[i] {
            _ if c.virtual_gen => "virtual".to_string(),
            Value::Null => "null".to_string(),
            v => format_value(v, &c.ty, ctx.fmt()),
        };
        // (At most 64 bytes of each value.)
        parts.push(if v.len() <= 64 {
            v
        } else {
            let mut end = 64;
            while !v.is_char_boundary(end) {
                end -= 1;
            }
            format!("{}...", &v[..end])
        });
    }
    if !table_perm && names.is_empty() {
        return None;
    }
    Some(if table_perm {
        format!("Failing row contains ({}).", parts.join(", "))
    } else {
        format!(
            "Failing row contains ({}) = ({}).",
            names.join(", "),
            parts.join(", ")
        )
    })
}

/// `e` with the failing row's description as its detail, if any may be shown.
pub fn with_failing_row(e: Error, t: &Table, row: &[Value], ctx: &ExecCtx) -> Error {
    match failing_row(t, row, ctx) {
        Some(d) => e.detail(d),
        None => e,
    }
}

/// BuildIndexValueDescription's check: whether the user may see the key (not under row-level
/// security; SELECT on the table or on every key column, which must be plain columns).
pub fn key_visible(t: &Table, ix: &BoundIndex, ctx: &ExecCtx) -> bool {
    let cat = ctx.catalog();
    if t.rls
        && crate::sql::binder::Binder::new(ctx, Vec::new())
            .rls_enabled(t)
            .unwrap_or(true)
    {
        return false;
    }
    let me = ctx.current_user();
    let db_owner = ctx.db_owner();
    if cat.is_superuser(me)
        || cat
            .rel_mask(t.oid, me, db_owner)
            .is_some_and(|m| m.0 & crate::catalog::acl::SELECT != 0)
    {
        return true;
    }
    let nkeys = ix.keys.len().min(ix.index.columns.len());
    ix.index.columns[..nkeys].iter().all(|c| match c.key {
        IndexKey::Column(i) => {
            cat.col_mask(t.oid, i as i32 + 1, me, db_owner).0 & crate::catalog::acl::SELECT != 0
        }
        IndexKey::Expr(_) => false,
    })
}

pub fn key_detail(
    t: &Table,
    ix: &BoundIndex,
    vals: &[Value],
    ctx: &ExecCtx,
    suffix: &str,
) -> String {
    let names: Vec<String> = ix
        .index
        .columns
        .iter()
        .map(|c| match &c.key {
            // (pg_get_indexdef_columns: quote_identifier's names.)
            IndexKey::Column(i) => crate::catalog::quote_ident(&t.columns[*i].name),
            IndexKey::Expr(e) => crate::sql::func::system::index_key_text(ctx, t, e),
        })
        .collect();
    let values: Vec<String> = vals
        .iter()
        .zip(&ix.keys)
        .map(|(v, e)| match v {
            Value::Null => "null".into(),
            v => format_value(v, &e.ty(), ctx.fmt()),
        })
        .collect();
    format!(
        "Key ({})=({}) {suffix}",
        names.join(", "),
        values.join(", ")
    )
}

/// Validate a new row: NOT NULL, domains, CHECK constraints.
pub fn check_row(rules: &TableRules, row: &[Value], ctx: &ExecCtx) -> Result<()> {
    check_row_rls(rules, &rules.rls_checks, row, ctx)
}

/// `row` as `exprs` read it: with the system columns behind it (`sys`) when one of them does.
fn with_sys<'a, 'e>(exprs: impl Iterator<Item = &'e Expr>, row: &'a [Value], sys: impl FnOnce() -> Result<[Value; super::scan::NUM_SYS_COLS]>) -> Result<std::borrow::Cow<'a, [Value]>> {
    let mut wide = false;
    exprs.for_each(|e| e.walk(&mut |x| wide |= matches!(x, Expr::Col(i, _) if *i >= row.len())));
    Ok(match wide {
        true => row.iter().cloned().chain(sys()?).collect::<Vec<_>>().into(),
        false => row.into(),
    })
}

/// Row-level security WITH CHECK options (ExecWithCheckOptions): NULL fails too.
pub fn check_rls(
    checks: &[crate::sql::plan::RlsCheck],
    row: &[Value],
    t: &Table,
    ctx: &ExecCtx,
) -> Result<()> {
    // A policy reading the new row's system columns (Postgres's slot for it has no TID yet:
    // ctid is (InvalidBlockNumber,0). It is a datum's tuple: where a stored one has xmin and xmax, that has its
    // length, as a varlena's header, and its typmod, -1.)
    let row = with_sys(checks.iter().map(|c| &c.expr), row, || {
        Ok([
            Value::Tid(u32::MAX, 0),
            Value::Oid((super::sizing::row_tuple_len(t, row, ctx) as u32) << 2),
            Value::Oid(0),
            Value::Oid(u32::MAX),
            Value::Oid(0),
            Value::Oid(t.oid),
        ])
    })?;
    for c in checks {
        if !eval_bool(&c.expr, &row, ctx)? {
            let using = if c.conflict {
                " (USING expression)"
            } else {
                ""
            };
            let msg = match &c.policy {
                Some(p) => format!(
                    "new row violates row-level security policy \"{p}\"{using} for table \"{}\"",
                    c.table
                ),
                None => format!(
                    "new row violates row-level security policy{using} for table \"{}\"",
                    c.table
                ),
            };
            return Err(Error::new(code::INSUFFICIENT_PRIVILEGE, msg));
        }
    }
    Ok(())
}

/// A new row's row-level security checks, and its row as they read it: another's than the one going in when it
/// is routed to a partition, whose BEFORE ROW triggers have it first (ExecInsert).
#[derive(Clone, Copy)]
pub struct RowRls<'a> {
    checks: &'a [crate::sql::plan::RlsCheck],
    as_read: Option<&'a dyn Fn(&[Value]) -> Row>,
}

impl<'a> RowRls<'a> {
    pub fn of(checks: &'a [crate::sql::plan::RlsCheck]) -> Self {
        RowRls { checks, as_read: None }
    }

    /// Row `row` of `t`, the table it goes into.
    fn check(&self, row: &[Value], t: &Table, ctx: &ExecCtx) -> Result<()> {
        match self.as_read {
            _ if self.checks.is_empty() => Ok(()),
            Some(f) => check_rls(self.checks, &f(row), t, ctx),
            None => check_rls(self.checks, row, t, ctx),
        }
    }
}

/// check_row with these row-level security checks instead of the rules' own.
pub fn check_row_rls(
    rules: &TableRules,
    rls: &[crate::sql::plan::RlsCheck],
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    check_row_except(rules, RowRls::of(rls), row, &[], ctx)
}

/// `check_row_rls`, the domains of the columns in `checked` left out (`new_row_checked`
/// checked them as the row was formed).
fn check_row_except(
    rules: &TableRules,
    rls: RowRls,
    row: &[Value],
    checked: &[usize],
    ctx: &ExecCtx,
) -> Result<()> {
    let t = &rules.table;
    rls.check(row, t, ctx)?;
    // The values' domains are checked as the row is formed, before its constraints.
    for (i, d) in rules.domain_checks.iter().enumerate() {
        if let Some(d) = d
            && !checked.contains(&i)
        {
            match rules.late_domains.iter().any(|x| x.0 == i) {
                true => crate::sql::binder::domain_now(rules, i, ctx)?.map_or(Ok(()), |d| d.check(&row[i], ctx))?,
                false => d.check(&row[i], ctx)?,
            }
        }
    }
    // (A foreign table's constraints are the remote server's to enforce: ExecConstraints
    // runs for local tables only.)
    if t.foreign.is_some() {
        return Ok(());
    }
    for (i, c) in t.live_columns() {
        if c.not_null && row[i].is_null() {
            return Err(with_failing_row(
            Error::new(
                code::NOT_NULL_VIOLATION,
                format!(
                    "null value in column \"{}\" of relation \"{}\" violates not-null constraint",
                    c.name, t.name
                ),
            ),
            t,
            row,
            ctx,
        )
            .table(ctx.catalog().schema_name(t.schema), &t.name)
            .column(&c.name));
        }
    }
    let now = rules.asks_anew().then(|| crate::sql::binder::checks_now(rules, ctx)).transpose()?;
    if let Some(raising) = now.as_ref().and_then(|n| n.raising()) {
        eval(raising, row, ctx)?;
    }
    for (i, (name, expr)) in rules.checks.iter().enumerate() {
        let expr = now.as_ref().and_then(|n| n.own(i)).unwrap_or(expr);
        // CHECK passes on NULL (unknown).
        if eval(expr, row, ctx)? == Value::Bool(false) {
            return Err(with_failing_row(
            Error::new(
                code::CHECK_VIOLATION,
                format!(
                    "new row for relation \"{}\" violates check constraint \"{name}\"",
                    t.name
                ),
            ),
            t,
            row,
            ctx,
        )
            .table(ctx.catalog().schema_name(t.schema), &t.name)
            .constraint(name));
        }
    }
    // (The views' check options come after the row is written and its unique keys checked,
    // ExecInsert / ExecUpdate's WCO_VIEW_CHECK: `store_inserted`, `update_row_rls`. A
    // foreign table's row is checked here, before the server writes it.)
    if t.foreign.is_some() {
        return check_view_options(rules, row, (t.oid, &[]), ctx);
    }
    Ok(())
}

/// Refuses a new row, or an update (of `old`) of a column that a unique or exclusion index reads which
/// an index key upgrade couldn't rebuild: it has no entries to find a row in conflict by, and a
/// duplicate would go in unseen. What doesn't touch it goes on: other updates, deletes, reads.
fn refuse_unbuilt(rules: &TableRules, old: Option<&[Value]>, new: &[Value], ctx: &ExecCtx) -> Result<()> {
    for (ix, cols) in &rules.unbuilt {
        let same = |old: &[Value]| cols.iter().all(|&c| old.get(c).zip(new.get(c)).is_some_and(|(a, b)| same_image(Some(a), Some(b))));
        if old.is_some_and(same) {
            continue;
        }
        let cat = ctx.catalog();
        let t = &rules.table;
        let schema = cat.schema_name(t.schema);
        let name = format!("{}.{}", crate::catalog::quote_ident(schema), crate::catalog::quote_ident(&ix.name));
        let why = cat.unbuilt_indexes.get(&ix.oid).cloned().unwrap_or_default();
        return Err(Error::new(
            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("cannot check the new row of \"{}\" against index \"{}\", which could not be rebuilt", t.name, ix.name),
        )
        .detail(format!("The upgrade of the index keys failed for it: {why}"))
        .hint(format!("Mend what the error names, then REINDEX INDEX {name}, or drop the index."))
        .table(schema, &t.name));
    }
    Ok(())
}

/// WITH CHECK OPTION of the views written through (on a row an INSTEAD OF trigger of the
/// view under them returned, too). They fail on NULL too.
/// `at`: the table the row went into, and its key there (none for a foreign table's or a view's), whose system
/// columns are the ones a condition reads.
pub fn check_view_options(rules: &TableRules, row: &[Value], at: (u32, &[u8]), ctx: &ExecCtx) -> Result<()> {
    if rules.view_checks.is_empty() {
        return Ok(());
    }
    let read = with_sys(rules.view_checks.iter().map(|(_, e)| e), row, || {
        let xid = ctx.txn.borrow_mut().cur_xid();
        let mut sys = super::scan::sys_values(at.1, xid, 0, at.0);
        sys[0] = match tid_at(at.1, ctx)? {
            Some(tid) => tid,
            // (A foreign table's, as RETURNING has it.)
            None if ctx.catalog().table(at.0).is_some_and(|t| t.is_foreign()) => {
                crate::ext::postgres_fdw::modify::last_ctid().unwrap_or(Value::Tid(u32::MAX, 0))
            }
            None => Value::Null,
        };
        Ok(sys)
    })?;
    for (view, expr) in &rules.view_checks {
        if !eval_bool(expr, &read, ctx)? {
            return Err(with_failing_row(
            Error::new(
                code::WITH_CHECK_OPTION_VIOLATION,
                format!("new row violates check option for view \"{view}\""),
            ),
            &rules.table,
            row,
            ctx,
        ));
        }
    }
    Ok(())
}

/// Whether a row of a partition satisfies its partition constraint.
pub fn partition_ok(rules: &TableRules, row: &[Value], ctx: &ExecCtx) -> Result<bool> {
    let Some(levels) = &rules.part_check else {
        return Ok(true);
    };
    crate::sql::binder::partition::check_levels(levels, &mut |key| {
        key.iter().map(|e| eval(e, row, ctx)).collect()
    })
}

/// ExecPartitionCheck: the row must belong in the partition it is written to.
pub fn check_partition(rules: &TableRules, row: &[Value], ctx: &ExecCtx) -> Result<()> {
    if partition_ok(rules, row, ctx)? {
        return Ok(());
    }
    let t = &rules.table;
    Err(with_failing_row(
    Error::new(
        code::CHECK_VIOLATION,
        format!(
            "new row for relation \"{}\" violates partition constraint",
            t.name
        ),
    ),
    t,
    row,
    ctx,
)
    .table(ctx.catalog().schema_name(t.schema), &t.name))
}

/// CheckCmdReplicaIdentity for a result relation of an UPDATE / DELETE (or what updates).
pub fn check_replica_identity(
    t: &Table,
    cmd: crate::catalog::pubsub::RiCmd,
    ctx: &ExecCtx,
) -> Result<()> {
    ctx.with_catalog(|cat| {
        if cat.publications.is_empty() {
            return Ok(());
        }
        cat.check_replica_identity(t, cmd)
    })
}

/// ExecBuildSlotPartitionKeyDescription: whether the user may see the partition key's
/// values (not under row-level security; with SELECT on the table, or on every key column
/// when the key has no expressions).
fn partition_key_visible(t: &Table, ctx: &ExecCtx) -> bool {
    if t.rls
        && crate::sql::binder::Binder::new(ctx, Vec::new())
            .rls_enabled(&Arc::new(t.clone()))
            .unwrap_or(true)
    {
        return false;
    }
    let cat = ctx.catalog();
    let me = ctx.current_user();
    let db_owner = ctx.db_owner();
    if cat.is_superuser(me)
        || cat
            .rel_mask(t.oid, me, db_owner)
            .is_some_and(|m| m.0 & crate::catalog::acl::SELECT != 0)
    {
        return true;
    }
    t.partkey.as_ref().is_some_and(|k| {
        k.cols.iter().all(|c| {
            c.col.is_some_and(|i| {
                cat.col_mask(t.oid, i as i32 + 1, me, db_owner).0 & crate::catalog::acl::SELECT != 0
            })
        })
    })
}

/// A partitioned table's partitions as a statement routes rows to them: as it was bound, or bound again
/// under the table's lock.
enum RouterRef<'a> {
    Planned(&'a PartRouter),
    Now(std::rc::Rc<PartRouter>),
}

impl std::ops::Deref for RouterRef<'_> {
    type Target = PartRouter;
    fn deref(&self) -> &PartRouter {
        match self {
            RouterRef::Planned(r) => r,
            RouterRef::Now(r) => r,
        }
    }
}

/// ExecFindPartition: the leaf partition a row (over the root's columns) goes to, locked, for `leaf_of`.
/// The partitioned tables on the way are locked as the first row comes to them, and only then is it looked
/// at what partitions they have (ExecInitPartitionDispatchInfo): one detached or dropped while a lock was
/// waited for takes no row. A row that goes to a default partition is checked against its constraint as
/// it is by now: one attached meanwhile may take it (PostgreSQL doesn't route it again).
pub fn route_row(routing: &PartRouting, row: &[Value], ctx: &ExecCtx) -> Result<usize> {
    let mut at = RouterRef::Planned(&routing.router);
    loop {
        let r = &*at;
        let key: Vec<Value> = r.key.iter().map(|e| eval(e, row, ctx)).collect::<Result<_>>()?;
        crate::catalog::partition::check_hashable(&r.unhashable, &key)?;
        let found = {
            let _g = crate::catalog::partition::under(r.colls.clone());
            crate::catalog::partition::compared(Ok(crate::catalog::partition::route(r.parts.iter().map(|(b, _)| b), &key, &r.types)))?
        };
        let Some(i) = found else { return Err(no_partition(r, &key, ctx)) };
        let (bound, target) = &r.parts[i];
        // (By now: since the statement was bound. An earlier row's wait, or a pause, lets it in too.)
        let moved_to_default = |part: u32| match matches!(bound, crate::catalog::PartBound::Default) && ctx.catalog_version() != routing.over {
            true => recheck_default_partition(routing, r, &key, part, row, ctx),
            false => Ok(()),
        };
        let next = match target {
            PartTarget::Leaf(l) => {
                // (A leaf locked for an earlier row of the statement: nothing it was looked at for has changed.)
                let bit = 1u64.checked_shl(*l as u32).unwrap_or(0);
                let (id, held) = ctx.leaves_held.get();
                if id == routing.id && held & bit != 0 {
                    return Ok(*l);
                }
                lock_leaf(routing, *l, ctx)?;
                let leaf = leaf_of(routing, *l, ctx);
                // A foreign partition's wrapper would take the row (ExecInitRoutingInfo).
                if leaf.rules.table.is_foreign()
                    && let Some(e) = ctx.catalog().fdw_modify_error(&leaf.rules.table, "insert into")
                {
                    return Err(e);
                }
                moved_to_default(leaf.rules.table.oid)?;
                // (Not a default one, whose rows are each looked at.)
                if !matches!(bound, crate::catalog::PartBound::Default) {
                    ctx.leaves_held.set((routing.id, if id == routing.id { held | bit } else { bit }));
                }
                return Ok(*l);
            }
            PartTarget::Sub(s) => {
                let now = lock_router(routing, s, matches!(at, RouterRef::Planned(_)), ctx)?;
                moved_to_default(s.table.oid)?;
                match (now, &at) {
                    (Some(now), _) => RouterRef::Now(now),
                    (None, RouterRef::Planned(p)) => {
                        let PartTarget::Sub(s) = &p.parts[i].1 else { unreachable!() };
                        RouterRef::Planned(s)
                    }
                    (None, RouterRef::Now(_)) => unreachable!("a router bound again has its own below it"),
                }
            }
        };
        at = next;
    }
}

fn no_partition(r: &PartRouter, key: &[Value], ctx: &ExecCtx) -> Error {
    let e = Error::new(code::CHECK_VIOLATION, format!("no partition of relation \"{}\" found for row", r.table.name));
    let e = if partition_key_visible(&r.table, ctx) {
        let vals: Vec<String> = (key.iter().zip(&r.types))
            .map(|(v, ty)| match v {
                Value::Null => "null".into(),
                v => format_value(v, ty, ctx.fmt()),
            })
            .collect();
        e.detail(format!("Partition key of the failing row contains ({}) = ({}).", r.key_names.join(", "), vals.join(", ")))
    } else {
        e
    };
    e.table(ctx.catalog().schema_name(r.table.schema), &r.table.name)
}

/// The partitioned table of `s`, on a row's way, is locked; its partitions are bound again if the lock let
/// in what others committed. None: they are as they were bound (`planned`).
fn lock_router(routing: &PartRouting, s: &PartRouter, planned: bool, ctx: &ExecCtx) -> Result<Option<std::rc::Rc<PartRouter>>> {
    let at = (routing.id, s.table.oid);
    if let Some(r) = ctx.routes_now.borrow().as_ref().and_then(|n| n.routers.get(&at)) {
        return Ok(r.clone());
    }
    let current = {
        let mut txn = ctx.txn.borrow_mut();
        txn.lock_relation(s.table.oid, crate::txn::locks::LockMode::RowExclusive, WaitPolicy::Block, &|| s.table.name.clone())?;
        routing.over >= txn.locked_at()
    };
    ctx.sess.uses_too(s.table.oid);
    let now = match (current, planned) {
        (true, true) => None,
        (true, false) => Some(s.clone()),
        (false, _) => Some(router_now(routing, s.table.oid, ctx)?),
    };
    let now = now.map(std::rc::Rc::new);
    ctx.routes_now.borrow_mut().get_or_insert_default().routers.insert(at, now.clone());
    Ok(now)
}

/// Partitioned table `oid` of `routing`'s tree as it is now. Its leaves keep their places in the routing;
/// those that weren't there when the statement was bound come after them (`RoutesNow::found`).
fn router_now(routing: &PartRouting, oid: u32, ctx: &ExecCtx) -> Result<PartRouter> {
    fn renumber(r: &mut PartRouter, to: &[usize]) {
        for (_, t) in &mut r.parts {
            match t {
                PartTarget::Leaf(l) => *l = to[*l],
                PartTarget::Sub(s) => renumber(s, to),
            }
        }
    }
    let newer = ctx.names_stale().then(|| ctx.resynced());
    let mut b = crate::sql::binder::Binder::new(newer.as_ref().unwrap_or(ctx), Vec::new());
    let table = b.cat.table(oid).cloned().ok_or_else(|| crate::error::internal(format!("could not open relation with OID {oid}")))?;
    let root = &routing.router.table;
    let mut leaves = Vec::new();
    let mut r = b.router(root, &table, &mut leaves)?;
    let mut now = ctx.routes_now.borrow_mut();
    let found = now.get_or_insert_default().found.entry(routing.id).or_default();
    let to: Vec<usize> = (leaves.into_iter())
        .map(|l| {
            let is = |x: &PartLeaf| x.rules.table.oid == l.rules.table.oid;
            let known = routing.planned().iter().position(is).or_else(|| found.iter().position(|x| is(x)).map(|n| routing.planned().len() + n));
            known.unwrap_or_else(|| {
                found.push(std::rc::Rc::new(l));
                routing.planned().len() + found.len() - 1
            })
        })
        .collect();
    renumber(&mut r, &to);
    Ok(r)
}

/// A row over the root's columns as the leaf's (target columns and values).
fn to_leaf(leaf: &PartLeaf, row: Row) -> (Vec<usize>, Row) {
    let mut target = Vec::with_capacity(row.len());
    let mut vals = Vec::with_capacity(row.len());
    for (v, m) in row.into_iter().zip(&leaf.map) {
        if let Some(j) = m {
            target.push(*j);
            vals.push(v);
        }
    }
    (target, vals)
}

/// A leaf's row over the root's columns.
fn from_leaf(leaf: &PartLeaf, row: &[Value]) -> Row {
    leaf.map
        .iter()
        .map(|m| m.map_or(Value::Null, |j| row[j].clone()))
        .collect()
}

/// Insert a row (over the root's columns, defaults applied) through partition routing: the
/// root's own checks, then the leaf it belongs to. AFTER ROW events are queued per leaf.
pub fn insert_routed(
    routing: &PartRouting,
    rls: RowRls,
    row: Row,
    after: &mut Vec<(usize, AfterRow)>,
    ctx: &ExecCtx,
) -> Result<Option<(usize, Row, Vec<u8>)>> {
    match insert_routed_oc(routing, rls, row, None, after, ctx)? {
        Routed::Stored(leaf, row, key) => Ok(Some((leaf, row, key))),
        _ => Ok(None),
    }
}

/// A leaf partition as a statement has it: as it was bound, or bound again under its lock.
pub enum LeafRef<'a> {
    Planned(&'a PartLeaf),
    Now(std::rc::Rc<PartLeaf>),
}

impl std::ops::Deref for LeafRef<'_> {
    type Target = PartLeaf;
    fn deref(&self) -> &PartLeaf {
        match self {
            LeafRef::Planned(l) => l,
            LeafRef::Now(l) => l,
        }
    }
}

/// Leaf `i` of `routing` as it was before its lock.
fn leaf_unlocked<'a>(routing: &'a PartRouting, i: usize, ctx: &ExecCtx) -> LeafRef<'a> {
    match routing.planned().get(i) {
        Some(l) => LeafRef::Planned(l),
        None => LeafRef::Now(ctx.routes_now.borrow().as_ref().expect("a leaf found on a row's way").found[&routing.id][i - routing.planned().len()].clone()),
    }
}

/// Leaf `i` of `routing`, whose lock the statement has (`route_row`, or its own as a table it reads).
pub fn leaf_of<'a>(routing: &'a PartRouting, i: usize, ctx: &ExecCtx) -> LeafRef<'a> {
    let l = match ctx.routes_now.borrow().as_ref().and_then(|n| n.leaves.get(&(routing.id, i))) {
        Some(l) => LeafRef::Now(l.clone()),
        None => leaf_unlocked(routing, i, ctx),
    };
    debug_assert!(ctx.txn.borrow().holds_relations(&[(l.rules.table.oid, crate::txn::locks::LockMode::RowExclusive)]), "partition {} written without its lock", l.rules.table.name);
    l
}

/// The leaf of `routing` that is table `oid`.
fn leaf_at(routing: &PartRouting, oid: u32, ctx: &ExecCtx) -> Option<usize> {
    let now = ctx.routes_now.borrow();
    let is = |l: &PartLeaf| l.rules.table.oid == oid;
    (routing.planned().iter().position(is)).or_else(|| now.as_ref()?.found.get(&routing.id)?.iter().position(|l| is(l)).map(|n| routing.planned().len() + n))
}

/// `leaf_of` each of `which`.
pub fn leaves_of<'a>(routing: Option<&'a PartRouting>, which: impl Iterator<Item = usize>, ctx: &ExecCtx) -> std::collections::BTreeMap<usize, LeafRef<'a>> {
    let mut out = std::collections::BTreeMap::new();
    for k in which {
        out.entry(k).or_insert_with(|| leaf_of(routing.expect("a routed row"), k, ctx));
    }
    out
}

/// ExecInitPartitionInfo opens the leaf a row goes to with RowExclusiveLock (an ATTACH PARTITION
/// changing a default partition holds it off), then makes what an insertion needs of it: its columns'
/// places, indexes, constraints and triggers as they are under the lock. (They were the statement's
/// from before the wait: a row went in without the new index's entry.)
fn lock_leaf(routing: &PartRouting, i: usize, ctx: &ExecCtx) -> Result<()> {
    let was = leaf_unlocked(routing, i, ctx);
    let table = &was.rules.table;
    let current = {
        let mut txn = ctx.txn.borrow_mut();
        txn.lock_relation(table.oid, crate::txn::locks::LockMode::RowExclusive, WaitPolicy::Block, &|| table.name.clone())?;
        routing.over >= txn.locked_at()
    };
    super::sizing::opens(table.oid, ctx)?;
    // (Open until the statement ends, as in ExecInitPartitionInfo: no DDL on it by a function that the statement calls.)
    ctx.sess.uses_too(table.oid);
    if current || ctx.routes_now.borrow().as_ref().is_some_and(|n| n.leaves.contains_key(&(routing.id, i))) {
        return Ok(());
    }
    let newer = ctx.names_stale().then(|| ctx.resynced());
    let mut b = crate::sql::binder::Binder::new(newer.as_ref().unwrap_or(ctx), Vec::new());
    let now = b.cat.table(table.oid).cloned().ok_or_else(|| crate::error::internal(format!("could not open relation with OID {}", table.oid)))?;
    let mut leaf = b.part_leaf(&routing.router.table, &now)?;
    routing.extra.put(&mut leaf, &routing.router.table);
    ctx.routes_now.borrow_mut().get_or_insert_default().leaves.insert((routing.id, i), std::rc::Rc::new(leaf));
    Ok(())
}

/// What became of a routed row.
pub enum Routed {
    Skipped,
    Stored(usize, Row, Vec<u8>),
    /// It collides with a row of the leaf on an arbiter index (the proposed row over the
    /// root's columns).
    Conflict(usize, Row, Conflict),
}

/// The leaf's indexes standing for the arbiter indexes of the partitioned table.
fn leaf_arbiters(leaf: &PartLeaf, arbiters: &[u32], ctx: &ExecCtx) -> Vec<u32> {
    if arbiters.is_empty() {
        return Vec::new();
    }
    let cat = ctx.catalog();
    leaf.rules
        .indexes
        .iter()
        .filter(|b| {
            let mut p = b.index.parent;
            while p != 0 {
                if arbiters.contains(&p) {
                    return true;
                }
                p = cat.indexes.get(&p).map_or(0, |i| i.parent);
            }
            false
        })
        .map(|b| b.index.oid)
        .collect()
}

pub fn insert_routed_oc(
    routing: &PartRouting,
    rls: RowRls,
    row: Row,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    after: &mut Vec<(usize, AfterRow)>,
    ctx: &ExecCtx,
) -> Result<Routed> {
    if let Some(levels) = &routing.check
        && !crate::sql::binder::partition::check_levels(levels, &mut |key| {
            key.iter().map(|e| eval(e, &row, ctx)).collect()
        })?
    {
        let t = &routing.router.table;
        return Err(with_failing_row(
        Error::new(
            code::CHECK_VIOLATION,
            format!(
                "new row for relation \"{}\" violates partition constraint",
                t.name
            ),
        ),
        t,
        &row,
        ctx,
    )
        .table(ctx.catalog().schema_name(t.schema), &t.name));
    }
    let leaf = route_row(routing, &row, ctx)?;
    let l = &*leaf_of(routing, leaf, ctx);
    // ExecInitPartitionInfo's CheckValidResultRel: ON CONFLICT DO UPDATE updates the leaf.
    if on_conflict.is_some_and(|oc| matches!(oc.action, crate::sql::plan::ConflictAction::Update { .. })) {
        check_replica_identity(&l.rules.table, crate::catalog::pubsub::RiCmd::Update, ctx)?;
    }
    let (target, vals) = to_leaf(l, row);
    let mut queue = Vec::new();
    let as_read = |r: &[Value]| {
        let row = from_leaf(l, r);
        rls.as_read.map_or_else(|| row.clone(), |f| f(&row))
    };
    let rls = RowRls { checks: rls.checks, as_read: Some(&as_read) };
    let r = insert_new(&l.rules, &target, vals, rls, leaf_on_conflict(l, on_conflict, ctx).as_ref(), &mut queue, ctx)?;
    after.extend(queue.into_iter().map(|a| (leaf, a)));
    Ok(routed(l, leaf, r))
}

/// ExecPartitionCheck of a row that went to `part`, the default partition of `r`, as other transactions
/// left its constraint.
fn recheck_default_partition(routing: &PartRouting, r: &PartRouter, key: &[Value], part: u32, row: &[Value], ctx: &ExecCtx) -> Result<()> {
    use crate::catalog::partition::{PartBound, accepts, under};
    let cat = ctx.catalog();
    let _g = under(r.colls.clone());
    let mut siblings = cat.children(r.table.oid).iter().filter(|o| **o != part).filter_map(|o| cat.tables.get(o)?.partbound.as_ref());
    if !crate::catalog::partition::compared(Ok(siblings.any(|b| !matches!(b, PartBound::Default) && accepts(b, key, &r.types))))? {
        return Ok(());
    }
    let Some(now) = cat.tables.get(&part) else { return Ok(()) };
    let root = &routing.router.table;
    let place = |c: &crate::catalog::Column| root.columns.iter().position(|rc| !rc.dropped && !c.dropped && rc.name == c.name);
    let as_part: Row = now.columns.iter().map(|c| place(c).and_then(|j| row.get(j).cloned()).unwrap_or(Value::Null)).collect();
    let e = Error::new(code::CHECK_VIOLATION, format!("new row for relation \"{}\" violates partition constraint", now.name));
    Err(with_failing_row(e, now, &as_part, ctx).table(cat.schema_name(now.schema), &now.name))
}

/// The ON CONFLICT clause as a leaf applies it (its own arbiter indexes).
fn leaf_on_conflict(
    l: &PartLeaf,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    ctx: &ExecCtx,
) -> Option<crate::sql::plan::OnConflict> {
    on_conflict.map(|oc| crate::sql::plan::OnConflict {
        arbiters: leaf_arbiters(l, &oc.arbiters, ctx),
        action: ConflictAction::Nothing,
    })
}

fn routed(l: &PartLeaf, leaf: usize, r: Inserted) -> Routed {
    match r {
        Inserted::Stored(r, key) => Routed::Stored(leaf, from_leaf(l, &r), key),
        Inserted::Conflict(r, c) => Routed::Conflict(leaf, from_leaf(l, &r), c),
        Inserted::Skipped => Routed::Skipped,
    }
}

/// An ON CONFLICT insertion into leaf `leaf` starting over from its prepared row (after
/// its conflicting row changed while it waited).
pub fn resume_routed(
    routing: &PartRouting,
    leaf: usize,
    p: Prepared,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    after: &mut Vec<(usize, AfterRow)>,
    ctx: &ExecCtx,
) -> Result<Routed> {
    let l = &*leaf_of(routing, leaf, ctx);
    let mut queue = Vec::new();
    let r = insert_prepared(&l.rules, p, leaf_on_conflict(l, on_conflict, ctx).as_ref(), &mut queue, ctx)?;
    after.extend(queue.into_iter().map(|a| (leaf, a)));
    Ok(routed(l, leaf, r))
}

/// Fire the queued AFTER ROW events of routed rows, leaf by leaf in queue order.
pub fn finish_routed(
    routing: &PartRouting,
    after: Vec<(usize, AfterRow)>,
    ctx: &ExecCtx,
) -> Result<()> {
    let mut run: Vec<AfterRow> = Vec::new();
    let mut cur: Option<usize> = None;
    for (leaf, a) in after {
        if let Some(c) = cur
            && c != leaf
        {
            let l = leaf_of(routing, c, ctx);
            trigger::finish(
                &l.rules.triggers,
                &l.rules.table,
                std::mem::take(&mut run),
                &[],
                &[],
                ctx,
            )?;
        }
        cur = Some(leaf);
        run.push(a);
    }
    if let Some(c) = cur {
        let l = leaf_of(routing, c, ctx);
        trigger::finish(&l.rules.triggers, &l.rules.table, run, &[], &[], ctx)?;
    }
    Ok(())
}

/// Index key values for a row, or None if the row isn't in the (partial) index.
pub fn index_values(ix: &BoundIndex, row: &[Value], ctx: &ExecCtx) -> Result<Option<Vec<Value>>> {
    if let Some(p) = &ix.predicate
        && !eval_bool(p, row, ctx)?
    {
        return Ok(None);
    }
    // (An index of columns, the usual one: their values as `eval` gives them, without its
    // stack check and dispatch a column.)
    let vals = if ix.keys.iter().all(|k| matches!(k, crate::sql::expr::Expr::Col(..))) {
        let mut vals = Vec::with_capacity(ix.keys.len());
        for k in &ix.keys {
            let crate::sql::expr::Expr::Col(i, _) = k else { unreachable!() };
            let v = row.get(*i).ok_or_else(|| crate::error::internal(format!("column #{i} out of range")))?;
            vals.push(v.clone());
        }
        vals
    } else {
        eval_all(&ix.keys, row, ctx)?
    };
    // A made operator class's compress function checks the key it is given (intarray's
    // gist__int_ops refuses arrays too big for its ranges).
    if ix.index.columns.iter().any(|c| c.opclass >= crate::catalog::FIRST_USER_OID) {
        let cat = ctx.catalog();
        for (c, v) in ix.index.columns.iter().zip(&vals) {
            if c.opclass >= crate::catalog::FIRST_USER_OID {
                crate::ext::native::check_key_for(&cat, c.opclass, v, &c.opclass_options)?;
            }
        }
    }
    Ok(Some(vals))
}

/// A unique-key conflict: which index, and the existing row's data key.
pub struct Conflict {
    pub index: usize,
    pub existing: Vec<u8>,
    pub values: Vec<Value>,
    /// The proposed row as the table (the leaf, when routed) takes it, to start over from.
    pub prepared: Prepared,
}

/// How a unique check treats another transaction's in-progress index entry for the key, or
/// its update or delete of a row with the key (what Postgres's dirty snapshot sees).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dirty {
    /// Wait for the writer, then look again (_bt_check_unique; CEOUC_WAIT).
    Wait,
    /// A potential conflict, without waiting (UNIQUE_CHECK_PARTIAL: a speculative
    /// insertion's own entries, a deferrable constraint's).
    Partial,
}

/// A unique check made while adding an index entry for the key: the check takes the key's
/// lock, which stands for the entry until the transaction ends. `token`: the speculative
/// insertion adding it, while unfinished; `row`: the row (for others' index expressions).
pub struct Entering<'a> {
    pub token: Option<u32>,
    pub row: Option<&'a Arc<Vec<Value>>>,
    /// The row's storage key (its heap tuple, named by a wait's CONTEXT).
    pub key: Option<&'a [u8]>,
    /// A load's checks of an initially empty index, with this row's lock key.
    pub fresh: Option<(&'a FreshUnique, &'a [u8])>,
}

/// The lock of a unique key (`locks::UNIQUE_KEY`): per key value, or the whole index under a
/// nondeterministic collation (equal keys needn't be equal bytes).
fn unique_lock_key(t: &Table, bix: &BoundIndex, vals: &[Value], nondet: bool) -> Vec<u8> {
    if nondet {
        let mut lock_key = vec![0, 0, 0, 0, 0, 0, 0, crate::txn::locks::UNIQUE_KEY];
        lock_key.extend(index_prefix(t.oid, bix.index.id));
        return lock_key;
    }
    // (The tag, then the key's prefix made in place: one allocation.)
    let mut lock_key = Vec::with_capacity(48);
    encode_unique_key(&mut lock_key, t, bix, vals);
    lock_key
}

fn encode_unique_key(out: &mut Vec<u8>, t: &Table, bix: &BoundIndex, vals: &[Value]) {
    out.clear();
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, crate::txn::locks::UNIQUE_KEY]);
    super::scan::index_value_prefix_into(out, t, &bix.index, vals, &bix.colls);
}

/// The nondeterministic collations of an index's keys whose entries aren't keyed under
/// them (a clustered primary key's data keys): a unique check looks through the rows. An
/// index's own entries are (`KeyColl`): equal keys share an entry prefix.
fn unkeyed_nondet(t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> Vec<Option<Arc<crate::types::collation::Collation>>> {
    if bix.index.id != 0 {
        return Vec::new();
    }
    crate::types::collation::index_nondet(&ctx.catalog(), t, &bix.index)
}

/// Whether evaluating the index's key or predicate can be seen (anything but columns).
fn index_has_exprs(bix: &BoundIndex) -> bool {
    bix.predicate.is_some() || bix.keys.iter().any(|k| !matches!(k, crate::sql::expr::Expr::Col(..)))
}

/// Look for a row other than `own` with the same unique key, as the index's uniqueness check
/// does over a dirty snapshot: another transaction's in-progress entry for the key (its
/// lock on the key) or its update or delete of the row found is waited for (or, `Partial`,
/// a conflict). `entering`: the check is for an entry being added (it takes the key's
/// lock). `form_existing`: check_exclusion_or_unique_constraint's FormIndexDatum over each
/// row it meets (the index expressions run on it). Some(empty key): an in-progress entry.
#[allow(clippy::too_many_arguments)]
fn find_conflict(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    own: Option<&[u8]>,
    entering: Option<&Entering>,
    dirty: Dirty,
    form_existing: bool,
    ctx: &ExecCtx,
) -> Result<Option<Vec<u8>>> {
    if !bix.index.nulls_not_distinct && vals.iter().any(Value::is_null) {
        return Ok(None);
    }
    let nondet = unkeyed_nondet(t, bix, ctx);
    let owned;
    let (fresh, lock_key) = match entering.and_then(|e| e.fresh) {
        Some((f, key)) => (Some(f), key),
        None => {
            owned = unique_lock_key(t, bix, vals, !nondet.is_empty());
            (None, owned.as_slice())
        }
    };
    let exprs = form_existing && index_has_exprs(bix);
    let what = || format!("unique key in \"{}\"", t.name);
    let report = fresh.is_some_and(|f| f.exact);
    loop {
        ctx.check()?;
        let mut taken = match entering {
            Some(e) => ctx.txn.borrow_mut().lock_unique_key_as(
                lock_key,
                e.token,
                e.row.cloned(),
                WaitPolicy::SkipLocked,
                &what,
                e.key,
                report,
            )?,
            None => Taken::No,
        };
        if taken == Taken::No {
            let holder = ctx.txn.borrow().unique_key_holder(lock_key);
            if let Some(kh) = holder {
                if exprs && let Some(r) = &kh.row {
                    index_values(bix, r, ctx)?;
                }
                if dirty == Dirty::Partial {
                    return Ok(Some(Vec::new()));
                }
                let line = unique_wait_context(t, bix, entering, kh.row_key.as_deref(), ctx);
                ctx.txn.borrow_mut().wait_for_key_holder(&kh, line)?;
                ctx.waited();
                continue;
            }
            if let Some(e) = entering {
                // Free, but others are queued for it: wait in line. (A check that doesn't wait can't
                // enter the key either. A speculative insertion would only ask again at once.)
                if dirty == Dirty::Partial && e.token.is_none() {
                    return Ok(Some(Vec::new()));
                }
                taken = ctx.txn.borrow_mut().lock_unique_key_as(
                    lock_key,
                    e.token,
                    e.row.cloned(),
                    WaitPolicy::Block,
                    &what,
                    e.key,
                    report,
                )?;
            }
        }
        // (A fresh index's key, its lock ours: this statement's rows hold it, or, once
        // another transaction has ended since the statement began, a committed row. Its
        // keys are the locks this transaction holds of it, when it held none before:
        // `exact`.)
        if let Some(f) = fresh {
            if f.exact {
                if taken == Taken::Held {
                    return Ok(Some(Vec::new()));
                }
                if !f.others_ended(ctx) {
                    return Ok(None);
                }
            } else {
                if !f.others_ended(ctx) {
                    return Ok(f.enter(lock_key).then(Vec::new));
                }
                if f.holds(lock_key) {
                    return Ok(Some(Vec::new()));
                }
            }
        }
        // An index with its own entries locks their exact prefix, even
        // under a nondeterministic collation. Reuse it for every retry.
        let found = if bix.index.id != 0 {
            index_prefix_conflict(t, bix, vals, own, &lock_key[8..], ctx)?
        } else {
            committed_conflict(t, bix, vals, own, &nondet, ctx)?
        };
        let Some(dkey) = found else {
            if let Some(f) = fresh.filter(|f| !f.exact) {
                f.add(lock_key);
            }
            return Ok(None);
        };
        let latest = if exprs { ctx.txn.borrow().get_latest(&dkey)? } else { None };
        if let Some((_, Some(bytes))) = latest {
            index_values(bix, &decode_table_row(t, &bytes)?, ctx)?;
        }
        // Being updated or deleted by a transaction in progress: what it does decides.
        let modifier = ctx.txn.borrow().row_modifier(&dkey);
        if let Some(h) = modifier {
            if dirty == Dirty::Partial {
                return Ok(Some(dkey));
            }
            let line = unique_wait_context(t, bix, entering, Some(&dkey), ctx);
            ctx.txn.borrow_mut().wait_for_xact(h).map_err(|e| e.inner_context(line))?;
            ctx.waited();
            continue;
        }
        return Ok(Some(dkey));
    }
}

/// XactLockTableWait's CONTEXT for a unique check's wait (XLTW_InsertIndex): an entry being
/// added names its own heap tuple in the index (_bt_check_unique); ON CONFLICT's pre-check
/// names the tuple it found in the table (check_exclusion_or_unique_constraint; not when
/// that is another transaction's entry in progress, whose row key isn't kept).
fn unique_wait_context(
    t: &Table,
    bix: &BoundIndex,
    entering: Option<&Entering>,
    found: Option<&[u8]>,
    ctx: &ExecCtx,
) -> Option<String> {
    let (rel, key) = match entering {
        Some(e) => (bix.index.name.as_str(), e.key?),
        None => (t.name.as_str(), found?),
    };
    let (b, o) = row_tid(t, key, ctx);
    Some(format!("while inserting index tuple ({b},{o}) in relation \"{rel}\""))
}

/// A row version's heap TID as its ctid shows it: the one stored with it, else where the heap
/// model put it (another transaction's version in progress), else the key's stand-in (a row
/// not written yet: the unique checks run before the heap write).
pub(crate) fn row_tid(t: &Table, key: &[u8], ctx: &ExecCtx) -> (u32, u16) {
    let stored = ctx.txn.try_borrow().ok().and_then(|x| x.get(key).ok().flatten());
    if let Some(tid) = stored.as_deref().and_then(super::scan::stored_tid) {
        return tid;
    }
    if let Some(tid) = super::sizing::modelled_tid(t.oid, key, ctx) {
        return tid;
    }
    if let Some(tid) = super::sizing::estimated_ctid(t.oid, key, &ctx.sess.db) {
        return tid;
    }
    match super::scan::ctid_of(key) {
        Value::Tid(b, o) => (b, o),
        _ => (0, 1),
    }
}

/// How many rows of `leaf` the bounds of the partition of `parent` it is in (or is) don't hold,
/// as the key's type compares: for the index key format 5 upgrade
/// (`Engine::check_partition_order`), as `parent`'s owner, whose expressions its key is.
pub(crate) fn misplaced_rows(leaf: &Arc<Table>, parent: u32, ctx: &ExecCtx) -> Result<u64> {
    let Some(level) = crate::sql::binder::Binder::new(ctx, Vec::new()).partition_level_in(leaf, parent)? else {
        return Ok(0);
    };
    let start = index_prefix(leaf.oid, 0);
    let mut n = 0;
    let rows = ctx.txn.borrow().scan(&start, &prefix_end(&start));
    for r in rows {
        ctx.check()?;
        let row = decode_table_row(leaf, &r?.1)?;
        let fits = crate::sql::binder::partition::check_levels(std::slice::from_ref(&level), &mut |key| {
            key.iter().map(|e| crate::sql::expr::eval(e, &row, ctx)).collect()
        })?;
        n += u64::from(!fits);
    }
    Ok(n)
}

/// Whether a stored row of `t` breaks its CHECK `d`, with the values it has.
pub(crate) fn breaks_check(t: &Arc<Table>, d: &crate::catalog::Def, ctx: &ExecCtx) -> Result<bool> {
    if hold_no_row(std::iter::once(t), ctx)? || t.foreign.is_some() {
        return Ok(false);
    }
    use crate::sql::binder::place::Place;
    let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
    let check = b.bind_def_at(Place::Check(t), d)?;
    // (A virtual column's value is in the row too, as who wrote it computed it. It is what it says now.)
    let mut computed = Vec::new();
    for (i, c) in t.columns.iter().enumerate().filter(|(_, c)| c.virtual_gen && !c.dropped) {
        if let Some(d) = &c.generated {
            computed.push((i, b.bind_def_at(Place::Generated(t, &c.ty, &c.name), d)?));
        }
    }
    let start = index_prefix(t.oid, 0);
    let rows = ctx.txn.borrow().scan(&start, &prefix_end(&start));
    for r in rows {
        ctx.check()?;
        let mut row = decode_table_row(t, &r?.1)?;
        for (i, e) in &computed {
            row[*i] = crate::sql::expr::eval(e, &row, ctx)?;
        }
        if crate::sql::expr::eval(&check, &row, ctx)? == Value::Bool(false) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a dump's restore would find in the rows of a table (`restored`).
#[derive(Default)]
pub(crate) struct Restored {
    /// The constraints a row breaks, by their oids, and how: it is refused, or the constraint raises.
    pub broken: BTreeMap<u32, Option<Error>>,
    /// Those that couldn't be tried, for they name what isn't found without a session's search_path.
    pub unread: BTreeMap<u32, Error>,
    /// The generated column that a row can't be given again, and why: no text of a dump brings the row back.
    pub lost: Option<(String, Error)>,
}

/// Whether `e` says that a name isn't found which another search_path may find: one with its schema (`a.gone`, `s.f(integer)`) is
/// nowhere, and a schema that isn't there isn't on any.
pub(crate) fn finds_no_name(e: &Error) -> bool {
    let with_schema = |m: &str| {
        let name = m.split(['"', ' ']).find(|w| w.contains('.')).unwrap_or_default();
        name.split_once('.').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
    };
    matches!(e.code, code::UNDEFINED_TABLE | code::UNDEFINED_FUNCTION | code::UNDEFINED_COLUMN | code::UNDEFINED_OBJECT) && !with_schema(&e.message)
}

/// Whether `e` says something of the server's state, not of what is computed (`Engine::passing`).
fn of_the_server(e: &Error) -> bool {
    (matches!(&e.code[..2], "53" | "57" | "58" | "40") || e.code == code::LOCK_NOT_AVAILABLE) && e.context.is_none()
}

/// The generated columns of `t`, the stored ones first, with what computes each now.
fn computed_now(t: &Arc<Table>, ctx: &ExecCtx) -> Vec<(usize, Result<Expr>)> {
    use crate::sql::binder::place::Place;
    let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
    let mut of: Vec<usize> = (0..t.columns.len()).filter(|i| !t.columns[*i].dropped && t.columns[*i].generated.is_some()).collect();
    of.sort_by_key(|i| t.columns[*i].virtual_gen);
    let mut bind = |i: usize| {
        let c = &t.columns[i];
        let d = c.generated.as_ref().ok_or_else(|| crate::error::internal("a generated column"))?;
        b.bind_def_at(Place::Generated(t, &c.ty, &c.name), d)
    };
    of.into_iter().map(|i| (i, bind(i))).collect()
}

/// Every row of `t` as a dump's restore writes it, its generated columns computed anew, against the constraints `look` (CHECK and
/// NOT NULL) as they are taken now. As the table's owner, whose functions they call.
pub(crate) fn restored(t: &Arc<Table>, look: &[&crate::catalog::Constraint], ctx: &ExecCtx) -> Result<Restored> {
    use crate::catalog::ConstraintKind;
    use crate::sql::binder::place::Place;
    let mut out = Restored::default();
    if hold_no_row(std::iter::once(t), ctx)? || t.foreign.is_some() {
        return Ok(out);
    }
    let computed = computed_now(t, ctx);
    let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
    let mut checks = Vec::new();
    for c in look {
        match &c.kind {
            ConstraintKind::Check { expr, .. } => checks.push((c.oid, None, b.bind_def_at(Place::Check(t), expr))),
            ConstraintKind::NotNull { column } => checks.push((c.oid, Some(*column), Ok(Expr::Const(Value::Null, DataType::Bool)))),
            _ => {}
        }
    }
    let not_null = |i: usize| t.columns[i].domain.and_then(|d| ctx.catalog().domains.get(&d).cloned()).is_some_and(|d| ctx.catalog().domain_constraints(&d).0);
    let start = index_prefix(t.oid, 0);
    let rows = ctx.txn.borrow().scan(&start, &prefix_end(&start));
    for r in rows {
        ctx.check()?;
        let mut row = decode_table_row(t, &r?.1)?;
        let mut raises: BTreeMap<usize, Error> = BTreeMap::new();
        for (i, e) in &computed {
            let c = &t.columns[*i];
            match e.as_ref().map_err(Clone::clone).and_then(|e| crate::sql::expr::eval(e, &row, ctx)) {
                Ok(Value::Null) if !c.virtual_gen && not_null(*i) => {
                    out.lost.get_or_insert_with(|| (c.name.clone(), Error::new(code::NOT_NULL_VIOLATION, "its domain does not allow null values")));
                }
                Ok(v) => row[*i] = v,
                Err(e) if of_the_server(&e) => return Err(e),
                Err(e) if c.virtual_gen => {
                    raises.insert(*i, e);
                }
                // (With the value it has: another search_path may find the name.)
                Err(e) if finds_no_name(&e) => {}
                Err(e) => {
                    out.lost.get_or_insert_with(|| (c.name.clone(), e));
                }
            }
        }
        for (oid, column, check) in &checks {
            if out.broken.contains_key(oid) {
                continue;
            }
            let found = match (column, check) {
                (Some(i), _) => raises.get(i).cloned().map_or(Ok(row[*i].is_null()), Err),
                (None, Err(e)) => Err(e.clone()),
                (None, Ok(e)) => match e.columns().iter().find_map(|i| raises.get(i)) {
                    Some(e) => Err(e.clone()),
                    None => crate::sql::expr::eval(e, &row, ctx).map(|v| v == Value::Bool(false)),
                },
            };
            match found {
                Ok(false) => {}
                Ok(true) => drop(out.broken.insert(*oid, None)),
                Err(e) if of_the_server(&e) => return Err(e),
                Err(e) if finds_no_name(&e) => drop(out.unread.entry(*oid).or_insert(e)),
                Err(e) => drop(out.broken.insert(*oid, Some(e))),
            }
        }
        if out.lost.is_some() && out.broken.len() == checks.len() {
            break;
        }
    }
    Ok(out)
}

/// Whether a stored value of domain `d` breaks its CHECK `check`, those of generated columns computed anew: as `restored`, as the
/// domain's owner.
pub(crate) fn breaks_domain_check(d: &crate::catalog::Domain, check: &crate::catalog::Def, ctx: &ExecCtx) -> Result<bool> {
    let cat = ctx.catalog();
    // (Those inside arrays, composites and ranges too, where an ALTER DOMAIN doesn't look.)
    let saved = cat.views.values().filter(|v| v.materialized).filter_map(|v| cat.index_table(v.oid));
    let mut columns = Vec::new();
    for t in cat.tables.values().cloned().chain(saved).filter(|t| t.foreign.is_none()) {
        for (i, c) in t.live_columns().filter(|(_, c)| !c.virtual_gen) {
            columns.extend(cat.within(&c.ty, c.domain, d.oid, 0).map(|w| (t.clone(), i, w)));
        }
    }
    let check = crate::sql::binder::Binder::new(ctx, Vec::new()).bind_def_at(crate::sql::binder::place::Place::Domain(&d.base, d.over()), check)?;
    for (t, i, within) in &columns {
        let anew = computed_now(t, ctx).into_iter().find(|x| x.0 == *i).and_then(|x| x.1.ok());
        let start = index_prefix(t.oid, 0);
        let rows = ctx.txn.borrow().scan(&start, &prefix_end(&start));
        for r in rows {
            ctx.check()?;
            let row = decode_table_row(t, &r?.1)?;
            // (One that can't be computed is the table's to tell.)
            let value = match &anew {
                Some(e) => crate::sql::expr::eval(e, &row, ctx).unwrap_or_else(|_| row[*i].clone()),
                None => row[*i].clone(),
            };
            if within.any(&value, &mut |v| Ok(crate::sql::expr::eval(&check, std::slice::from_ref(v), ctx)? == Value::Bool(false)))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether none of `tables` has a row, as far as can be told: not of a foreign one.
pub(crate) fn hold_no_row<'t>(mut tables: impl Iterator<Item = &'t Arc<Table>>, ctx: &ExecCtx) -> Result<bool> {
    let any = |t: &Arc<Table>| -> Result<bool> {
        let start = index_prefix(t.oid, 0);
        Ok(t.foreign.is_some() || ctx.txn.borrow().scan(&start, &prefix_end(&start)).next().transpose()?.is_some())
    };
    while let Some(t) = tables.next() {
        if any(t)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A committed row (or one this transaction wrote) other than `own` with the unique key.
pub(crate) fn committed_conflict(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    own: Option<&[u8]>,
    nondet: &[Option<Arc<crate::types::collation::Collation>>],
    ctx: &ExecCtx,
) -> Result<Option<Vec<u8>>> {
    // Under a nondeterministic collation, equal keys needn't be equal bytes: look through
    // the table's rows.
    if !nondet.is_empty() {
        let start = index_prefix(t.oid, 0);
        let rows: Vec<(Vec<u8>, bytes::Bytes)> = ctx
            .txn
            .borrow()
            .scan_latest(&start, &prefix_end(&start))
            .collect::<Result<_>>()?;
        for (dkey, bytes) in rows {
            ctx.check()?;
            if own == Some(dkey.as_slice()) {
                continue;
            }
            let Some(other) = index_values(bix, &decode_table_row(t, &bytes)?, ctx)? else {
                continue;
            };
            if crate::types::collation::keys_equal(
                vals,
                &other,
                nondet,
                bix.index.nulls_not_distinct,
            ) {
                return Ok(Some(dkey));
            }
        }
        return Ok(None);
    }
    if bix.index.id == 0 {
        // Primary key: the data key itself.
        let mut k = index_prefix(t.oid, 0);
        for v in vals {
            encode_value(&mut k, v, false);
        }
        if own == Some(k.as_slice()) {
            return Ok(None);
        }
        let latest = ctx.txn.borrow().get_latest(&k)?;
        return Ok(match latest {
            Some((_, Some(_))) => Some(k),
            _ => None,
        });
    }
    let prefix = index_value_prefix(t, &bix.index, vals, &bix.colls);
    index_prefix_conflict(t, bix, vals, own, &prefix, ctx)
}

fn index_prefix_conflict(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    own: Option<&[u8]>,
    prefix: &[u8],
    ctx: &ExecCtx,
) -> Result<Option<Vec<u8>>> {
    // record_image_ops columns (pg_opclass 10036) compare images: equal keys under the
    // encoding's record equality may still be distinct entries.
    let image = bix.index.columns.iter().any(|c| c.opclass == RECORD_IMAGE_OPS);
    // An index being built concurrently still has entries of rows as its build read them,
    // until its validation: the row found has to have the value now.
    let unvalidated = !bix.index.valid;
    let end = prefix_end(prefix);
    // (A table a CLUSTER kept as our snapshot sees it: its rows gone since don't conflict,
    // the newer ones the commit puts in do, `RewriteView`.)
    let view = ctx.txn.borrow().rewrite_view(t.oid).is_some();
    let scanned = || -> Result<Option<Vec<u8>>> {
        let mut scan = ctx.txn.borrow().scan_latest(prefix, &end);
        for e in scan.by_ref() {
            let (_, dkey) = e?;
            if own == Some(dkey.as_ref()) || (view && ctx.txn.borrow().rewrite_gone(&dkey).is_some()) {
                continue;
            }
            if unvalidated {
                let latest = ctx.txn.borrow().get_latest(&dkey)?;
                let Some((_, Some(bytes))) = latest else { continue };
                let other = index_values(bix, &decode_table_row(t, &bytes)?, ctx)?;
                if other.is_none_or(|o| index_value_prefix(t, &bix.index, &o, &bix.colls) != prefix) {
                    continue;
                }
            }
            if image {
                let latest = ctx.txn.borrow().get_latest(&dkey)?;
                if let Some((_, Some(bytes))) = latest
                    && let Some(other) = index_values(bix, &decode_table_row(t, &bytes)?, ctx)?
                    && !vals.iter().zip(&other).zip(&bix.index.columns).all(|((a, b), col)| {
                        if col.opclass == RECORD_IMAGE_OPS {
                            crate::sql::func::ops::record_image_equal(a, b)
                        } else {
                            true
                        }
                    })
                {
                    continue;
                }
            }
            return Ok(Some(dkey.to_vec()));
        }
        Ok(None)
    };
    if view {
        if let Some(k) = scanned()? {
            return Ok(Some(k));
        }
        let puts: Arc<[crate::txn::RewritePut]> = ctx.txn.borrow().rewrite_view(t.oid).map_or_else(|| Arc::from(Vec::new()), |v| v.puts.clone());
        for p in puts.iter() {
            if let Some(other) = index_values(bix, &p.row, ctx)?
                && index_value_prefix(t, &bix.index, &other, &bix.colls) == prefix
            {
                return Ok(Some(p.key.clone()));
            }
        }
        return Ok(None);
    }
    // The first entry, read without a merging scan, when it answers: it isn't `own`'s, and
    // no image comparison could pass over it.
    if !image && !unvalidated {
        let first = ctx.txn.borrow().first_latest(prefix, &end)?;
        match first {
            Some(None) => return Ok(None),
            Some(Some((_, dkey))) if own != Some(dkey.as_ref()) => return Ok(Some(dkey.to_vec())),
            _ => {}
        }
    }
    scanned()
}

/// An ON CONFLICT DO UPDATE starting its row over (never reaches a client).
const RETRY_INSERT: &str = "XXRTY";

/// The error COPY FROM's insert stops with when it has inserted every row read so far: the
/// caller reads the next batch into the feed and asks for the next row again
/// (`session::copy`; nothing of the insert's state changes on it).
pub const NEED_COPY_ROWS: &str = "XXCPY";

/// A row COPY FROM hands its insert: its values, or a plain COPY's rows as stored
/// (`CopyRow::Stored`, for `StoredInsert`).
enum Copied {
    Values(Row),
    Stored(crate::sql::plan::StoredLines),
}

/// COPY FROM's next row (its values, line number and text); None: the data has all been
/// read and inserted.
fn next_copied(
    c: &CopyLines,
    taken: &mut std::collections::VecDeque<(crate::sql::plan::CopyRow, usize, crate::sql::plan::CopyRaw)>,
    ctx: &ExecCtx,
) -> Result<Option<(Copied, (usize, crate::sql::plan::CopyRaw))>> {
    loop {
        // (The feed's rows taken a batch at a time: one lock each, not one a row.)
        let mut done = false;
        if taken.is_empty() {
            let mut feed = c.feed.lock().unwrap();
            std::mem::swap(&mut feed.rows, taken);
            done = feed.done;
        }
        match taken.pop_front() {
            Some((crate::sql::plan::CopyRow::Values(row), line, raw)) => {
                return Ok(Some((Copied::Values(row), (line, raw))));
            }
            Some((crate::sql::plan::CopyRow::Stored(rows), line, raw)) => {
                return Ok(Some((Copied::Stored(rows), (line, raw))));
            }
            // (The values read are constants, taken as they are; defaults are evaluated.)
            Some((crate::sql::plan::CopyRow::Exprs(exprs), line, raw)) => {
                let mut row = Vec::with_capacity(exprs.len());
                for e in exprs {
                    row.push(match e {
                        Expr::Const(v, _) => v,
                        e => eval(&e, &[], ctx)?,
                    });
                }
                return Ok(Some((Copied::Values(row), (line, raw))));
            }
            Some((crate::sql::plan::CopyRow::Skipped(exprs, context), _, _)) => {
                for e in exprs {
                    eval(&e, &[], ctx).map_err(|mut e| {
                        e.context = Some(match e.context.take() {
                            Some(inner) => format!("{inner}\n{context}").into_boxed_str(),
                            None => context.clone().into_boxed_str(),
                        });
                        e
                    })?;
                }
            }
            None if done => return Ok(None),
            None => return Err(Error::new(NEED_COPY_ROWS, "COPY FROM needs its next rows")),
        }
    }
}

/// pg_opclass oid of record_image_ops.
const RECORD_IMAGE_OPS: u32 = 10036;

pub(crate) fn unique_violation(t: &Table, bix: &BoundIndex, vals: &[Value], ctx: &ExecCtx) -> Error {
    let name = bix
        .constraint
        .as_ref()
        .map_or(bix.index.name.as_str(), |c| c.name.as_str());
    let e = Error::new(
        code::UNIQUE_VIOLATION,
        format!("duplicate key value violates unique constraint \"{name}\""),
    );
    let e = if key_visible(t, bix, ctx) {
        e.detail(key_detail(t, bix, vals, ctx, "already exists."))
    } else {
        e
    };
    e.table(ctx.catalog().schema_name(t.schema), &t.name)
        .constraint(name)
}

/// How an exclusion check treats a conflicting entry, or a conflicting row's delete, that a
/// transaction in progress is writing (CEOUC_WAIT_MODE).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExclWait {
    /// Wait for the writer, then look again (CEOUC_WAIT).
    Wait,
    /// A potential conflict, without waiting (CEOUC_NOWAIT: a deferrable constraint's
    /// check as the row goes in).
    NoWait,
    /// A speculative insertion's arbiter (CEOUC_LIVELOCK_PREVENTING_WAIT): wait only for
    /// another speculative insertion of a newer transaction; anything else is a conflict.
    Livelock,
}

/// What the entries in progress `exclusion_conflict` looks through are kept under: the exclusion constraint, or
/// the unique index by a made operator class.
fn exclusion_id(bix: &BoundIndex) -> u32 {
    match (&bix.by_class, &bix.constraint) {
        (None, Some(con)) => con.oid,
        _ => bix.index.oid,
    }
}

/// Two keys of a unique index by made operator classes (`BoundIndex::by_class`) compared: a class's column by its
/// function, another by the bytes its entries have. None where a NULL keeps them apart.
pub(crate) fn class_cmp(
    bix: &BoundIndex,
    by: &[Option<Arc<crate::types::collation::Collation>>],
    a: &[Value],
    b: &[Value],
) -> Result<Option<std::cmp::Ordering>> {
    use std::cmp::Ordering;
    let mut distinct = false;
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        let o = match (x.is_null(), y.is_null()) {
            (true, true) => {
                distinct |= !bix.index.nulls_not_distinct;
                Ordering::Equal
            }
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => match by.get(i).and_then(Option::as_ref) {
                Some(c) => {
                    let o = crate::catalog::partition::comparator_cmp(c, x, y);
                    crate::catalog::partition::compared(Ok(o))?.unwrap_or_else(|| x.cmp_total(y))
                }
                None => {
                    let kc = bix.colls.get(i).and_then(Option::as_ref);
                    let (mut p, mut q) = (Vec::new(), Vec::new());
                    encode_index_value(&mut p, x, false, false, kc);
                    encode_index_value(&mut q, y, false, false, kc);
                    p.cmp(&q)
                }
            },
        };
        if o != Ordering::Equal {
            return Ok(Some(o));
        }
    }
    Ok((!distinct).then_some(Ordering::Equal))
}

/// The first of the keys (in the order of their rows) of a new unique index by made operator classes that another
/// one equals. (A merge sort of its own: the class's function can fail, and needn't be a total order, which the
/// standard library's panics over.)
pub(crate) fn class_duplicate(bix: &BoundIndex, keys: Vec<Vec<Value>>, ctx: &ExecCtx) -> Result<Option<Vec<Value>>> {
    use std::cmp::Ordering;
    let Some(by) = bix.by_class.as_deref() else { return Ok(None) };
    let mut runs: Vec<Vec<usize>> = (0..keys.len()).map(|i| vec![i]).collect();
    let mut twice: Option<usize> = None;
    while runs.len() > 1 {
        let mut merged = Vec::with_capacity(runs.len().div_ceil(2));
        let mut pairs = runs.into_iter();
        while let Some(a) = pairs.next() {
            let Some(b) = pairs.next() else {
                merged.push(a);
                break;
            };
            ctx.check()?;
            let mut out = Vec::with_capacity(a.len() + b.len());
            let (mut i, mut j) = (0, 0);
            while i < a.len() && j < b.len() {
                match class_cmp(bix, by, &keys[a[i]], &keys[b[j]])? {
                    Some(Ordering::Greater) => {
                        out.push(b[j]);
                        j += 1;
                    }
                    o => {
                        if o == Some(Ordering::Equal) {
                            twice = Some(twice.map_or(a[i], |t| t.min(a[i])));
                        }
                        out.push(a[i]);
                        i += 1;
                    }
                }
            }
            out.extend_from_slice(&a[i..]);
            out.extend_from_slice(&b[j..]);
            merged.push(out);
        }
        runs = merged;
    }
    Ok(twice.and_then(|i| keys.into_iter().nth(i)))
}

/// Look for a row other than `own` whose key values conflict with `vals` under an exclusion
/// constraint (every operator true). Returns the conflicting row's storage key and key values.
/// check_exclusion_or_unique_constraint over a dirty snapshot: `entering` (the row's storage
/// key) puts the row's entry in first (`Txn::hold_exclusion_entry`, as Postgres inserts its
/// index tuple before checking), so concurrent conflicting writers always see each other;
/// another writer's conflicting entry in progress, or a conflicting row a transaction in
/// progress is deleting, is waited for (XactLockTableWait, XLTW_RecheckExclusionConstr) and
/// the check starts over. Writers whose rows don't conflict don't wait for each other.
pub fn exclusion_conflict(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    own: Option<&[u8]>,
    entering: Option<(&[u8], Option<u32>)>,
    mode: ExclWait,
    ctx: &ExecCtx,
) -> Result<Option<(Vec<u8>, Vec<Value>)>> {
    let by_class = bix.by_class.as_deref();
    let ops: &[Expr] = match bix.constraint.as_ref().and_then(|c| c.exclusion.as_ref()) {
        Some(ops) => ops,
        None if by_class.is_some() => &[],
        None => return Ok(None),
    };
    let con = exclusion_id(bix);
    if vals.iter().any(Value::is_null) && !(by_class.is_some() && bix.index.nulls_not_distinct) {
        return Ok(None);
    }
    // Whether another entry's key values conflict with ours (every operator true).
    let conflicts = |other: &[Value]| -> Result<bool> {
        if let Some(by) = by_class {
            return class_cmp(bix, by, vals, other).map(|o| o == Some(std::cmp::Ordering::Equal));
        }
        if other.iter().any(Value::is_null) {
            return Ok(false);
        }
        let mut pair = vals.to_vec();
        pair.extend(other.iter().cloned());
        for op in ops {
            if eval(op, &pair, ctx)? != Value::Bool(true) {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let check = |dkey: &[u8], row: &[Value]| -> Result<Option<Vec<Value>>> {
        if own == Some(dkey) {
            return Ok(None);
        }
        let Some(other) = index_values(bix, row, ctx)? else {
            return Ok(None);
        };
        Ok(conflicts(&other)?.then_some(other))
    };
    // A unique index's entry goes in after the check, if no other writer's came meanwhile, as _bt_doinsert has it: two
    // writers of equal keys that enter first and look then wait for each other. (A speculative one enters first: it
    // gives its row up instead of waiting.)
    let after = entering.filter(|(_, token)| by_class.is_some() && token.is_none() && mode == ExclWait::Wait);
    if let Some((k, token)) = entering.filter(|_| after.is_none()) {
        ctx.txn.borrow_mut().hold_exclusion_entry(con, k, Arc::new(vals.to_vec()), token)?;
    }
    let wait_context = |dkey: &[u8]| {
        if by_class.is_some() {
            let (key, rel) = entering.map_or((dkey, &t.name), |e| (e.0, &bix.index.name));
            let (b, o) = row_tid(t, key, ctx);
            return Some(format!("while inserting index tuple ({b},{o}) in relation \"{rel}\""));
        }
        let (b, o) = row_tid(t, dkey, ctx);
        Some(format!("while checking exclusion constraint on tuple ({b},{o}) in relation \"{}\"", t.name))
    };
    // How many leading columns tell by themselves which rows can conflict (`IndexConstraint::by_values`).
    let by_values = match by_class {
        Some(by) if bix.index.id != 0 => by.iter().take_while(|c| c.is_none()).count(),
        Some(_) => 0,
        None => bix.constraint.as_ref().map_or(0, |c| c.by_values),
    };
    'retry: loop {
        ctx.check()?;
        // Others' entries in progress (their rows aren't readable yet), taken before the
        // committed rows are read: a writer committing meanwhile is in one or the other.
        let (watched, pending) = match after {
            Some(_) => {
                let (w, pending) = ctx.txn.borrow().watch_exclusion(con);
                (Some(w), pending)
            }
            None => (None, ctx.txn.borrow().exclusion_entries(con)),
        };
        // Committed rows (and ours): only the leading `=` value's when it has one. A
        // conflicting one is a conflict whatever else is in progress (the scan's order
        // decides which Postgres meets first; it reports the same conflict, after waiting
        // for the others when they come first), unless a transaction in progress is
        // deleting or updating it: then what that one does decides.
        let keys = match near_keys(t, bix, by_values, ops, vals, ctx)? {
            Some(keys) => keys.into_iter().map(|k| (k, None)).collect::<Vec<_>>(),
            // (Nothing tells: every row.)
            None => {
                let start = index_prefix(t.oid, 0);
                ctx.txn.borrow().scan_latest(&start, &prefix_end(&start)).map(|r| r.map(|(k, v)| (k, Some(v)))).collect::<Result<_>>()?
            }
        };
        let mut rows = Vec::with_capacity(keys.len());
        for (dkey, row) in keys {
            let row = match row {
                Some(row) => Some(row),
                None => ctx.txn.borrow().get_latest(&dkey)?.and_then(|(_, v)| v),
            };
            if let Some(row) = row {
                rows.push((dkey, row));
            }
        }
        let mut modified = None;
        for (dkey, bytes) in rows {
            ctx.check()?;
            let Some(other) = check(&dkey, &decode_table_row(t, &bytes)?)? else { continue };
            let modifier = ctx.txn.borrow().row_modifier(&dkey);
            match modifier.filter(|_| mode == ExclWait::Wait) {
                Some(h) => modified = modified.or(Some((dkey, h))),
                None => return Ok(Some((dkey, other))),
            }
        }
        if let Some((dkey, h)) = modified {
            let line = wait_context(&dkey);
            drop(watched);
            ctx.txn.borrow_mut().wait_for_xact(h).map_err(|e| e.inner_context(line))?;
            ctx.waited();
            continue 'retry;
        }
        // (Another writer's key values.)
        fn entered<'a>(t: &Table, bix: &BoundIndex, kh: &'a crate::txn::locks::KeyHolder, ctx: &ExecCtx) -> Result<Option<std::borrow::Cow<'a, [Value]>>> {
            Ok(match (&kh.row, &kh.stored) {
                (Some(row), _) => Some(row.as_slice().into()),
                (None, Some(row)) => index_values(bix, &decode_table_row(t, row)?, ctx)?.map(Into::into),
                (None, None) => None,
            })
        }
        for (dkey, kh) in pending {
            let Some(other) = entered(t, bix, &kh, ctx)? else { continue };
            if own != Some(dkey.as_slice()) && conflicts(&other)? {
                let wait = match mode {
                    ExclWait::Wait => true,
                    ExclWait::NoWait => false,
                    // Only an older speculative insertion waits for a newer one; the newer
                    // gives up its row and starts over, so the two never wait for each other.
                    ExclWait::Livelock => kh.token.is_some() && ctx.txn.borrow_mut().cur_xid() < kh.xid,
                };
                if !wait {
                    return Ok(Some((dkey, other.into_owned())));
                }
                let line = wait_context(&dkey);
                drop(watched);
                ctx.txn.borrow_mut().wait_for_key_holder(&kh, line)?;
                ctx.waited();
                continue 'retry;
            }
        }
        // (The class's function runs under no lock: what came in while it did is compared by itself.)
        let mut seen = watched.as_ref().map_or(0, |w| w.seen);
        while let Some((k, _)) = after {
            let new = ctx.txn.borrow_mut().hold_exclusion_entry_after(con, k, Arc::new(vals.to_vec()), seen)?;
            let Some((made, new)) = new else { break };
            for (dkey, kh) in new {
                ctx.check()?;
                if own != Some(dkey.as_slice()) && entered(t, bix, &kh, ctx)?.map_or(Ok(false), |other| conflicts(&other))? {
                    continue 'retry;
                }
            }
            seen = made;
        }
        return Ok(None);
    }
}

/// The data keys of the rows (committed ones and ours) an exclusion constraint's row of key values
/// `vals` can conflict with, and maybe more: by the index's entries of its values in the leading `=`
/// columns, or by the search structure where it has none or where many rows share them and another
/// column may tell those apart. None: nothing tells, every row may.
fn near_keys(t: &Table, bix: &BoundIndex, by_values: usize, ops: &[Expr], vals: &[Value], ctx: &ExecCtx) -> Result<Option<Vec<Vec<u8>>>> {
    let prefix = index_value_prefix(t, &bix.index, &vals[..by_values], &bix.colls);
    let end = prefix_end(&prefix);
    // (Reading a few hundred rows costs less than a structure's first making, which reads the table;
    // where there is one, or in a transaction that writes many rows, a few are many.)
    let all = index_prefix(t.oid, bix.index.id);
    let bulk = || ctx.txn.borrow().own_cut(&all, &prefix_end(&all), 128, false).is_some();
    let many = if super::search::has_structure(&ctx.sess.db, t.oid, bix.index.oid) || bulk() { 16 } else { 256 };
    let entries = |most: usize| -> Result<Vec<Vec<u8>>> {
        let scan = ctx.txn.borrow().scan_latest(&prefix, &end);
        scan.take(most).map(|e| e.map(|(_, d)| d.to_vec())).collect()
    };
    if by_values == vals.len() {
        return entries(usize::MAX).map(Some);
    }
    if by_values > 0
        // (A scan copies all of the transaction's own entries in its range: not to count them.)
        && ctx.txn.borrow().own_cut(&prefix, &end, many, false).is_none()
    {
        let few = entries(many)?;
        if few.len() < many {
            return Ok(Some(few));
        }
    }
    let mut conds = super::search::Conds::new();
    for (i, op) in ops.iter().enumerate() {
        // (One a user made is there as its function's body, whose operator (`abs($1) = abs($2)`) says
        // nothing of the values.)
        match bix.constraint.as_ref().is_some_and(|c| c.told_by_name(i)) {
            true => conds.add(i, op, |_| Ok(vals[i].clone()))?,
            false => conds.leave_out(),
        }
    }
    match super::search::candidates(t, bix, &conds, None, ctx)? {
        Some(super::search::Found::Keys(keys) | super::search::Found::Exact(keys)) => Ok(Some(keys)),
        _ if by_values > 0 => entries(usize::MAX).map(Some),
        _ => Ok(None),
    }
}

/// The first of `rows` (the key values of a table's rows, none with a NULL) that conflicts with another
/// under index `bix`'s exclusion constraint, and that one: all of them checked against each other.
/// Rows are grouped by the `=` columns whose equal values have one key (`keyed`, `equality_keys`), and
/// in a big group those looked at that a structure of all rows places near each other.
pub fn first_conflict(bix: &BoundIndex, keyed: &[Option<Option<crate::storage::keys::KeyColl>>], rows: &[Vec<Value>], ctx: &ExecCtx) -> Result<Option<(usize, usize)>> {
    const MANY: usize = 64;
    let Some((con, ops)) = bix.constraint.as_ref().and_then(|c| Some((c, c.exclusion.as_ref()?))) else { return Ok(None) };
    let same: Vec<(usize, Option<&crate::storage::keys::KeyColl>)> =
        keyed.iter().enumerate().filter(|(i, _)| con.equals(*i)).filter_map(|(i, k)| Some((i, k.as_ref()?.as_ref()))).collect();
    let mut groups: std::collections::HashMap<Vec<u8>, (u32, Vec<u32>)> = Default::default();
    let mut of = Vec::with_capacity(rows.len());
    for (i, vals) in rows.iter().enumerate() {
        ctx.check()?;
        let mut k = Vec::new();
        for (c, coll) in &same {
            encode_index_value(&mut k, &vals[*c], false, false, *coll);
        }
        let n = groups.len() as u32;
        let g = groups.entry(k).or_insert_with(|| (n, Vec::new()));
        g.1.push(i as u32);
        of.push(g.0);
    }
    let mut members = vec![Vec::new(); groups.len()];
    groups.into_values().for_each(|(n, g)| members[n as usize] = g);
    let near = match same.len() < ops.len() && members.iter().any(|g| g.len() > MANY) {
        true => super::search::Placed::of(bix, rows, ctx)?,
        false => None,
    };
    let mut found = Vec::new();
    for (i, vals) in rows.iter().enumerate() {
        let group = &members[of[i] as usize];
        if group.len() < 2 {
            continue;
        }
        let mut among = group;
        if let Some(near) = near.as_ref().filter(|_| group.len() > MANY) {
            let mut conds = super::search::Conds::new();
            for (c, op) in ops.iter().enumerate() {
                match con.told_by_name(c) {
                    true => conds.add(c, op, |_| Ok(vals[c].clone()))?,
                    false => conds.leave_out(),
                }
            }
            if near.search(&conds, &mut found) {
                among = &found;
            }
        }
        for &j in among {
            ctx.check()?;
            if j as usize == i || of[j as usize] != of[i] {
                continue;
            }
            let mut pair = vals.clone();
            pair.extend(rows[j as usize].iter().cloned());
            let mut all = true;
            for op in ops {
                all = all && eval(op, &pair, ctx)? == Value::Bool(true);
            }
            if all {
                return Ok(Some((i, j as usize)));
            }
        }
    }
    Ok(None)
}

/// ExecWithoutOverlapsNotEmpty: the range part of a WITHOUT OVERLAPS key can't be empty
/// (checked before NULLs in the rest of the key let a row pass).
pub fn check_without_overlaps(t: &Table, bix: &BoundIndex, vals: &[Value]) -> Result<()> {
    if !bix.constraint.as_ref().is_some_and(|c| c.without_overlaps) {
        return Ok(());
    }
    let empty = match vals.last() {
        Some(Value::Range(r)) => r.empty,
        Some(Value::Multirange(m)) => m.is_empty(),
        _ => false,
    };
    if !empty {
        return Ok(());
    }
    let col = match bix.index.columns.last().map(|c| &c.key) {
        Some(IndexKey::Column(i)) => t.columns[*i].name.as_str(),
        _ => "",
    };
    Err(Error::new(
        code::CHECK_VIOLATION,
        format!(
            "empty WITHOUT OVERLAPS value found in column \"{col}\" in relation \"{}\"",
            t.name
        ),
    ))
}

fn exclusion_violation(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    other: &[Value],
    ctx: &ExecCtx,
) -> Error {
    let name = bix
        .constraint
        .as_ref()
        .map_or(bix.index.name.as_str(), |c| c.name.as_str());
    let detail = if key_visible(t, bix, ctx) {
        let existing = key_detail(t, bix, other, ctx, "");
        let existing = existing.trim_end().trim_start_matches("Key ");
        key_detail(t, bix, vals, ctx, &format!("conflicts with existing key {existing}."))
    } else {
        "Key conflicts with existing key.".into()
    };
    Error::new(
        code::EXCLUSION_VIOLATION,
        format!("conflicting key value violates exclusion constraint \"{name}\""),
    )
    .detail(detail)
    .table(ctx.catalog().schema_name(t.schema), &t.name)
    .constraint(name)
}

/// What a unique or exclusion index finds for a new row's key values: a conflicting row's
/// key (and, for exclusion constraints, its values). A unique index's check is
/// `find_conflict`'s (`entering`, `dirty`, `form_existing` as there).
#[allow(clippy::too_many_arguments)]
fn index_conflict(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    own: Option<&[u8]>,
    entering: Option<&Entering>,
    dirty: Dirty,
    form_existing: bool,
    ctx: &ExecCtx,
) -> Result<Option<(Vec<u8>, Option<Vec<Value>>)>> {
    if bix.index.unique && bix.by_class.is_none() {
        return Ok(find_conflict(t, bix, vals, own, entering, dirty, form_existing, ctx)?
            .map(|k| (k, None)));
    }
    let mode = match dirty {
        Dirty::Wait => ExclWait::Wait,
        Dirty::Partial => ExclWait::NoWait,
    };
    let entering = entering.and_then(|e| e.key).map(|k| (k, None));
    // (A unique index's violation doesn't show the other row.)
    Ok(exclusion_conflict(t, bix, vals, own, entering, mode, ctx)?.map(|(k, o)| (k, bix.by_class.is_none().then_some(o))))
}

fn index_violation(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    other: Option<&[Value]>,
    ctx: &ExecCtx,
) -> Error {
    match other {
        Some(o) => exclusion_violation(t, bix, vals, o, ctx),
        None => unique_violation(t, bix, vals, ctx),
    }
}

/// Whether the index enforces a unique or exclusion constraint checked as rows are written.
fn checks_rows(bix: &BoundIndex) -> bool {
    bix.index.unique
        || bix
            .constraint
            .as_ref()
            .is_some_and(|c| c.exclusion.is_some())
}

/// A deferrable constraint: if the row with key values `vals` (stored at `dkey`) conflicts
/// now, queue a recheck of it (at statement end, or at commit while deferred) instead of
/// failing. `exclude`: the row's current entry, which isn't a conflict. False: not deferrable.
fn defer_recheck(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    dkey: &[u8],
    exclude: Option<&[u8]>,
    ctx: &ExecCtx,
) -> Result<bool> {
    let Some(con) = bix.constraint.as_ref().filter(|c| c.deferral.0) else {
        return Ok(false);
    };
    if index_conflict(t, bix, vals, exclude, Some(&Entering { token: None, row: None, key: Some(dkey), fresh: None }), Dirty::Partial, false, ctx)?.is_none() {
        return Ok(true);
    }
    let role = ctx.with_catalog(|cat| ctx.sess.current_role(cat));
    let mut txn = ctx.txn.borrow_mut();
    let deferred = txn.is_deferred(con.oid, con.deferral);
    let item = DeferredFk {
        constraint: con.oid,
        table: t.oid,
        parent_side: false,
        values: Vec::new(),
        recheck: Some(dkey.to_vec()),
        stmt_cid: (!deferred).then_some(txn.write_cid()),
        role,
    };
    txn.deferred.push(item);
    Ok(true)
}

/// Recheck a row queued by `defer_recheck`, if it is still there.
fn recheck_row(t: &Table, bix: &BoundIndex, dkey: &[u8], ctx: &ExecCtx) -> Result<()> {
    let Some((_, Some(bytes))) = ctx.txn.borrow().get_latest(dkey)? else {
        return Ok(());
    };
    let row = decode_table_row(t, &bytes)?;
    let Some(vals) = index_values(bix, &row, ctx)? else {
        return Ok(());
    };
    if let Some((_, other)) = index_conflict(t, bix, &vals, Some(dkey), Some(&Entering { token: None, row: None, key: Some(dkey), fresh: None }), Dirty::Wait, false, ctx)? {
        return Err(index_violation(t, bix, &vals, other.as_deref(), ctx));
    }
    Ok(())
}

/// Run the rechecks of deferrable constraints that are due when a statement ends.
pub fn check_statement_rechecks(ctx: &ExecCtx) -> Result<()> {
    // WithNode holds the statement's AFTER events until all modifying CTEs
    // have finished. Any of them can still remove a conflict.
    if ctx.after_running.get() {
        return Ok(());
    }
    // A nested command must leave its caller's partially updated rows alone.
    let txn = ctx.txn.borrow();
    let cid = txn.write_cid();
    let due = |d: &DeferredFk| d.stmt_cid == Some(cid);
    if !txn.deferred.iter().any(due) {
        return Ok(());
    }
    drop(txn);
    run_deferred(ctx, &due, true)
}

/// validate_index's insertion of row `dkey`'s entry in index `bix` (its key values `vals`),
/// when the index lacks it (`Ddl::validate_index`): a row the build's snapshot didn't see,
/// written by a transaction that began before the index was ready. A unique index checks
/// the key as an insertion does (_bt_check_unique), and takes its lock, which stands for the
/// entry until the commit: a writer adding the same key either sees it or is seen. Without
/// `wait` (this transaction holds such locks, which a writer may be waiting for), whatever
/// would have to be waited for is false: nothing is done, try again.
pub(crate) fn validate_entry(t: &Table, bix: &BoundIndex, vals: &[Value], dkey: &[u8], wait: bool, ctx: &ExecCtx) -> Result<bool> {
    let k = index_entry_key(t, &bix.index, vals, dkey, &bix.colls);
    if ctx.txn.borrow().get(&k)?.is_some() {
        return Ok(true);
    }
    let entering = Entering { token: None, row: None, key: Some(dkey), fresh: None };
    let dirty = if wait { Dirty::Wait } else { Dirty::Partial };
    if bix.index.unique
        && (bix.index.nulls_not_distinct || !vals.iter().any(Value::is_null))
        && let Some((_, other)) = index_conflict(t, bix, vals, Some(dkey), Some(&entering), dirty, false, ctx)?
    {
        // (The row gave the value up since: a writer that maintains the index took it out.)
        if ctx.txn.borrow().changed_since_snapshot(&k)? {
            return Ok(true);
        }
        if !wait {
            return Ok(false);
        }
        return Err(index_violation(t, bix, vals, other.as_deref(), ctx));
    }
    ctx.txn.borrow_mut().patch_entry(k, Some(dkey.to_vec()));
    Ok(true)
}

/// Write a row's index entries.
pub fn put_index_entries(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    dkey: &[u8],
    ctx: &ExecCtx,
) -> Result<()> {
    let vals = indexes
        .iter()
        .map(|bix| if bix.index.id == 0 { Ok(None) } else { index_values(bix, row, ctx) })
        .collect::<Result<Vec<_>>>()?;
    put_index_entries_with(t, indexes, &vals, row, dkey, false, None, ctx)
}

/// Write a row's index entries from its index values (one per index). `fresh`: the row's
/// key was never used before, so neither were its entries' (`Txn::put_fresh`).
fn put_index_entries_with(
    t: &Table,
    indexes: &[BoundIndex],
    vals: &[Option<Vec<Value>>],
    row: &[Value],
    dkey: &[u8],
    fresh: bool,
    mut prepared: Option<&mut FreshUnique>,
    ctx: &ExecCtx,
) -> Result<()> {
    for (i, (bix, vals)) in indexes.iter().zip(vals).enumerate() {
        if bix.index.id == 0 {
            continue;
        }
        if am_insert(t, bix, vals.as_deref(), dkey, false, ctx)? {
            if vals.is_some() && !t.temporary && ctx.txn.borrow().serializable_tracked() {
                ssi_entry(bix, &[], row, ctx)?;
            }
            continue;
        }
        if let Some(vals) = vals {
            let tracked = ctx.txn.borrow().serializable_tracked();
            let stored = super::scan::stores_entries(bix);
            if !stored && !tracked {
                continue;
            }
            if fresh && !tracked
                && let Some(key) = prepared.as_deref_mut().and_then(|f| f.prefixes[i].as_mut())
            {
                // After the lock tag comes the entry prefix. Finish it with
                // the row id, then let the sink copy both slices directly.
                key.extend_from_slice(&dkey[8..]);
                debug_assert_eq!(key[8..], index_entry_key(t, &bix.index, vals, dkey, &bix.colls));
                ctx.txn.borrow_mut().put_fresh_parts(&key[8..], dkey, &[])?;
                continue;
            }
            let k = index_entry_key(t, &bix.index, vals, dkey, &bix.colls);
            if tracked && !t.temporary {
                ssi_entry(bix, &k, row, ctx)?;
            }
            if !stored {
                continue;
            }
            if fresh {
                ctx.txn.borrow_mut().put_fresh(k, dkey.to_vec())?;
            } else {
                ctx.txn.borrow_mut().put(k, dkey.to_vec())?;
            }
        }
    }
    Ok(())
}

/// Points an SP-GiST index's root leaf page holds (8 KB pages: 36 bytes a point and its
/// line pointer): the next one splits it, and every insertion after goes through the inner
/// tuples.
pub const SPGIST_ROOT_POINTS: usize = 226;

/// Whether `bix` is an SP-GiST index over points with quad_point_ops (the default class).
pub fn quad_point_index(bix: &BoundIndex, ctx: &ExecCtx) -> bool {
    let [c] = &bix.index.columns[..] else { return false };
    bix.index.method == "spgist"
        && matches!(bix.keys.first().map(|k| k.ty()), Some(crate::types::DataType::Point))
        && (c.opclass == 0 || ctx.catalog().opclasses.values().any(|o| o.oid == c.opclass && o.name == "quad_point_ops"))
}

/// A point with a NaN coordinate: quad_point_ops' getQuadrant places it in no quadrant (nor
/// any point around a centroid computed with it).
pub fn nan_point(v: &Value) -> bool {
    matches!(v, Value::Geo(g) if matches!(&**g, crate::types::geo::Geo::Point(p) if p.x.is_nan() || p.y.is_nan()))
}

/// getQuadrant's error (spgquadtreeproc.c), raised where PostgreSQL meets it: splitting the
/// root leaf page with such a point on it, or choosing a quadrant for one once it is split.
pub fn quadrant_error() -> Error {
    crate::error::internal("getQuadrant: impossible case")
}

/// An SP-GiST quad_point_ops index's root leaf page as PostgreSQL has it (`Database::spgist_roots`,
/// by index and filenode). Each insertion places a tuple on it until it splits, and a tuple stays
/// there when its insertion aborts or its row is deleted, until VACUUM removes it: the page
/// fills with those too, and its split fails (getQuadrant) with a NaN point among them, live or
/// not. Kept while the process runs (a restart starts from the live entries).
#[derive(Clone, Copy, Debug)]
pub struct SpgistRoot {
    /// The index's table (`spgist_vacuumed`).
    table: u32,
    /// The tuples on it, dead ones too.
    tuples: usize,
    /// Whether one of them is a NaN point.
    nan: bool,
    /// Whether it has split: insertions go through its inner tuples since, which a NaN point
    /// fails (PostgreSQL never joins a split root again).
    split: bool,
}

/// An insertion of `vals` into quad_point_ops index `bix`: placed on its root leaf page while
/// that holds fewer than `SPGIST_ROOT_POINTS`; the insertion that finds it full splits it, and
/// fails with a NaN point on it or in hand (the page stays full); once split, a NaN point fails.
fn quad_insert_check(t: &Table, bix: &BoundIndex, vals: Option<&[Value]>, ctx: &ExecCtx) -> Result<()> {
    let Some(v) = vals.and_then(|v| v.first()) else { return Ok(()) };
    if bix.index.method != "spgist" || v.is_null() || !quad_point_index(bix, ctx) {
        return Ok(());
    }
    let oid = bix.index.oid;
    let key = (oid, ctx.catalog().filenodes.get(&oid).copied().unwrap_or(oid));
    let roots = &ctx.sess.db.spgist_roots;
    let known = roots.lock().get(&key).copied();
    let mut root = match known {
        Some(r) => r,
        None => {
            let r = quad_root_of(t, bix, ctx)?;
            // (A root met split is known from here on, as one that splits below is: counted
            // again at each insertion, a transaction's single-row inserts into an index built
            // over more rows than the page holds each read 227 entries and copied the
            // transaction's own buffered entries, 330 s for 32,000.)
            if r.split {
                roots.lock().insert(key, r);
            }
            r
        }
    };
    let nan = nan_point(v);
    if root.split {
        return if nan { Err(quadrant_error()) } else { Ok(()) };
    }
    let failed = if root.tuples >= SPGIST_ROOT_POINTS {
        // (Splitting it: picksplit places every tuple on it, and this one, by quadrant.)
        root.split = !(nan || root.nan);
        !root.split
    } else {
        root.tuples += 1;
        root.nan |= nan;
        false
    };
    roots.lock().insert(key, root);
    if failed { Err(quadrant_error()) } else { Ok(()) }
}

/// Roots counted from their index's entries (`quad_root_of`; tests): once for an index while
/// the process runs, and again after a VACUUM of an unsplit one.
#[doc(hidden)]
pub static SPGIST_ROOT_COUNTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Index `bix`'s root leaf page as its live entries make it: its entries counted to one past
/// what the page holds (more: split), and whether one of them is a NaN point.
fn quad_root_of(t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> Result<SpgistRoot> {
    SPGIST_ROOT_COUNTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let start = index_prefix(t.oid, bix.index.id);
    let nulls = index_value_prefix(t, &bix.index, &[Value::Null], &bix.colls);
    let mut dkeys = Vec::new();
    for r in ctx.txn.borrow().scan(&start, &prefix_end(&start)) {
        let (k, d) = r?;
        if !k.starts_with(&nulls) {
            dkeys.push(d);
            if dkeys.len() > SPGIST_ROOT_POINTS {
                break;
            }
        }
    }
    let mut root = SpgistRoot { table: t.oid, tuples: dkeys.len(), nan: false, split: dkeys.len() > SPGIST_ROOT_POINTS };
    if !root.split {
        for d in &dkeys {
            let Some(bytes) = ctx.txn.borrow().get(d)? else { continue };
            let row = decode_table_row(t, &bytes)?;
            if index_values(bix, &row, ctx)?.as_ref().and_then(|v| v.first()).is_some_and(nan_point) {
                root.nan = true;
                break;
            }
        }
    }
    Ok(root)
}

/// VACUUM of table `table`: its indexes' root leaf pages lose their dead tuples (`SpgistRoot`),
/// counted again from the live entries at their next insertion; a split root stays split.
pub fn spgist_vacuumed(table: u32, db: &crate::txn::Database) {
    db.spgist_roots.lock().retain(|_, r| r.table != table || r.split);
}

/// aminsert for an index of a native access method (`ext::index_am`): whether `bix` is one.
/// Its entries are the method's own; a deleted row's stay until VACUUM, as in PostgreSQL.
/// (`update`: an UPDATE gave the row's key a new value: its older entries no longer hold it.)
pub(crate) fn am_insert(t: &Table, bix: &BoundIndex, vals: Option<&[Value]>, dkey: &[u8], update: bool, ctx: &ExecCtx) -> Result<bool> {
    quad_insert_check(t, bix, vals, ctx)?;
    if crate::ext::index_am::builtin_method(&bix.index.method) {
        return Ok(false);
    }
    let cat = ctx.catalog();
    let Some(r) = crate::ext::index_am::routine_by_name(&cat, &bix.index.method) else {
        return Ok(false);
    };
    let am = crate::ext::index_am::AmIndex::of(&cat, t, &bix.index, &bix.keys, ctx);
    if update {
        am.store.mark_updated(dkey)?;
    }
    if let Some(vals) = vals {
        let xid = ctx.txn.borrow_mut().cur_xid();
        crate::ext::index_am::note_insert(&am.store, dkey, xid, ctx.sess.db.xids().horizon());
        r.am.insert(&am, dkey, vals, ctx)?;
    }
    Ok(true)
}

pub(crate) fn delete_index_entries(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    dkey: &[u8],
    defer: bool,
    ctx: &ExecCtx,
) -> Result<()> {
    for bix in indexes {
        if !super::scan::stores_entries(bix) {
            continue;
        }
        if !crate::ext::index_am::builtin_method(&bix.index.method)
            && crate::ext::index_am::routine_by_name(&ctx.catalog(), &bix.index.method).is_some()
        {
            continue;
        }
        // (A deferred entry of an index of columns made from the row's values in place, as
        // `index_values` would take them: no list of values a row.)
        if defer
            && bix.keys.iter().all(|k| matches!(k, Expr::Col(i, _) if *i < row.len()))
            && bix.index.columns.iter().all(|c| c.opclass < crate::catalog::FIRST_USER_OID)
        {
            if let Some(p) = &bix.predicate
                && !eval_bool(p, row, ctx)?
            {
                continue;
            }
            let vals = bix.keys.iter().map(|k| match k {
                Expr::Col(i, _) => &row[*i],
                _ => unreachable!(),
            });
            let put = |k: &mut Vec<u8>| super::scan::index_entry_key_of(k, t, &bix.index, vals, dkey, &bix.colls);
            ctx.txn.borrow_mut().defer_entry_delete_with(put)?;
            continue;
        }
        if let Some(vals) = index_values(bix, row, ctx)? {
            let k = index_entry_key(t, &bix.index, &vals, dkey, &bix.colls);
            if defer {
                ctx.txn.borrow_mut().defer_entry_delete(k)?;
            } else {
                ctx.txn.borrow_mut().delete(k)?;
            }
        }
    }
    Ok(())
}

// ── foreign keys ──

/// A foreign key, as one of its internal triggers (`trigger::ri_triggers`) sees it.
pub struct RiCon {
    /// The trigger function (`trigger::ri_fn`).
    func: u32,
    /// The referencing table, and the constraint.
    child: Arc<Table>,
    con: crate::catalog::Constraint,
}

impl RiCon {
    pub fn of(trig: &crate::catalog::Trigger, ri: (u32, u32), ctx: &ExecCtx) -> Option<RiCon> {
        let child = ctx.catalog().tables.get(&ri.1)?.clone();
        let con = child.constraints.iter().find(|c| c.oid == ri.0)?.clone();
        Some(RiCon {
            func: trig.function,
            child,
            con,
        })
    }

    /// Whether an event on `t` needs the trigger, when it is queued: a referenced key that
    /// is NULL or unchanged needs no action, a referencing one that is NULL (MATCH SIMPLE) or
    /// unchanged no check (RI_FKey_pk_upd_check_required / RI_FKey_fk_upd_check_required).
    pub fn required(&self, event: u16, ev: &AfterRow, ctx: &ExecCtx) -> bool {
        let ConstraintKind::ForeignKey {
            columns,
            ref_columns,
            match_full,
            ..
        } = &self.con.kind
        else {
            return false;
        };
        let same = |cols: &[usize], a: &Row, b: &Row| {
            cols.iter()
                .all(|c| a[*c].cmp_total(&b[*c]) == std::cmp::Ordering::Equal)
        };
        if trigger::ri_fn::is_check(self.func) {
            let (true, Some(old), Some(new)) = (event == tt::UPDATE, &ev.old, &ev.new) else {
                return true;
            };
            let nulls = columns.iter().filter(|c| new[**c].is_null()).count();
            if nulls > 0 {
                return *match_full && nulls < columns.len();
            }
            // With PERIOD, a period that stayed or shrank needs no check (`new <@ old`).
            if self.con.is_period()
                && let Some((p, scalar)) = columns.split_last()
            {
                if old[*p].is_null() {
                    return true;
                }
                let _coll = period_coll(&self.child, *p, ctx);
                return !same(scalar, old, new)
                    || !period_within(&new[*p], &period_ranges(&old[*p]));
            }
            if !same(columns, old, new) {
                return true;
            }
            // A row this transaction made is checked all the same: its own check, still
            // deferred, will find it gone (RI_FKey_fk_upd_check_required's xmin test).
            let all = |a: &Row, b: &Row| {
                a.len() == b.len()
                    && a.iter().zip(b).all(|(x, y)| x.cmp_total(y) == std::cmp::Ordering::Equal)
            };
            return ctx.txn.borrow().deferred_triggers.iter().any(|d| {
                d.constraint == self.con.oid && d.new.as_ref().is_some_and(|n| all(n, old))
            });
        }
        let Some(old) = &ev.old else {
            return false;
        };
        if ref_columns.iter().any(|c| old[*c].is_null()) {
            return false;
        }
        // (ri_KeysEqual on the referenced side compares images: -0 to 0 is a change.)
        let image = |cols: &[usize], a: &Row, b: &Row| {
            cols.iter().all(|c| format!("{:?}", a[*c]) == format!("{:?}", b[*c]))
        };
        ev.new
            .as_ref()
            .is_none_or(|new| !image(ref_columns, old, new))
    }

    /// Run the trigger for an event on `t`: check a referencing row, or act on the rows
    /// referencing a deleted or updated one.
    pub fn fire(&self, t: &Table, event: u16, ev: &AfterRow, ctx: &ExecCtx) -> Result<()> {
        let ConstraintKind::ForeignKey { columns, .. } = &self.con.kind else {
            return Ok(());
        };
        if trigger::ri_fn::is_check(self.func) {
            let Some(new) = &ev.new else {
                return Ok(());
            };
            // A row deleted or changed since needs no check (of this version).
            if !ev.key.is_empty() {
                let live = match ctx.txn.borrow().get_latest(&ev.key)? {
                    Some((_, Some(bytes))) => {
                        let row = decode_table_row(t, &bytes)?;
                        columns
                            .iter()
                            .all(|c| row[*c].cmp_total(&new[*c]) == std::cmp::Ordering::Equal)
                    }
                    _ => false,
                };
                if !live {
                    return Ok(());
                }
            }
            return check_fk(t, &self.con, new, ctx);
        }
        let Some(old) = &ev.old else {
            return Ok(());
        };
        let new = if event == tt::UPDATE {
            ev.new.as_deref()
        } else {
            None
        };
        let action = match self.func {
            trigger::ri_fn::RESTRICT_DEL | trigger::ri_fn::RESTRICT_UPD => FkAction::Restrict,
            trigger::ri_fn::CASCADE_DEL | trigger::ri_fn::CASCADE_UPD => FkAction::Cascade,
            trigger::ri_fn::SETNULL_DEL | trigger::ri_fn::SETNULL_UPD => FkAction::SetNull,
            trigger::ri_fn::SETDEFAULT_DEL | trigger::ri_fn::SETDEFAULT_UPD => FkAction::SetDefault,
            _ => FkAction::NoAction,
        };
        fk_parent_action(t, &self.child, &self.con, action, old, new, ctx)
    }
}

/// RI_FKey_check: a referencing row's key must have its referenced row (MATCH SIMPLE: a
/// NULL in it passes; MATCH FULL: only all NULL does).
fn check_fk(
    t: &Table,
    con: &crate::catalog::Constraint,
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let ConstraintKind::ForeignKey {
        columns,
        ref_table,
        ref_columns,
        match_full,
        ..
    } = &con.kind
    else {
        return Ok(());
    };
    if con.is_period() {
        let cat = ctx.catalog();
        let Some(parent) = cat.tables.get(ref_table).cloned() else {
            return Ok(());
        };
        return check_fk_period(t, &parent, columns, ref_columns, &con.name, *match_full, row, ctx);
    }
    let vals: Vec<Value> = columns.iter().map(|c| row[*c].clone()).collect();
    let from = column_types(t, columns);
    let nulls = vals.iter().filter(|v| v.is_null()).count();
    if nulls > 0 {
        if *match_full && nulls != vals.len() {
            return Err(Error::new(
                code::FOREIGN_KEY_VIOLATION,
                format!(
                    "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
                    t.name, con.name
                ),
            )
            .detail("MATCH FULL does not allow mixing of null and nonnull key values.")
            .table(ctx.catalog().schema_name(t.schema), &t.name)
            .constraint(&con.name));
        }
        return Ok(());
    }
    // (Its query locks the referenced table and the partition the key belongs to, then looks.)
    let parent = |ctx: &ExecCtx| ctx.with_catalog(|cat| cat.tables.get(ref_table).cloned());
    let Some(before) = parent(ctx) else { return Ok(()) };
    let same = columns.iter().zip(ref_columns).all(|(c, r)| t.columns[*c].ty == before.columns[*r].ty);
    let parents = {
        // (A partition key's operator class may have functions of its own. The rights are asked for once it's locked.)
        let _owner = before.partkey.is_some().then(|| ctx.sess.acting_for_key(before.owner));
        fk_parents(&before, ref_columns, &vals, same, ctx)?
    };
    let cat = ctx.catalog();
    let Some(parent) = parent(ctx) else { return Ok(()) };
    // RI_FKey_check: over the transaction snapshot in REPEATABLE READ unless the referenced
    // table is partitioned (detectNewRows).
    let xact_snapshot = parent.partkey.is_none() && ctx.txn.borrow().isolation.txn_snapshot();
    // (Its query, made only for an error while it looks, such as its lock wait's: the error
    // names it.)
    let query = |cat: &crate::catalog::Catalog| ri_check_query(cat, &parent, t, columns, ref_columns);
    let found = {
        let _owner = ri::as_owner(Asked(con.oid, Query::Check), &parent, ref_columns, Does::Lock, query, ctx)?;
        let look = || {
            for (leaf, cols) in &parents {
                if find_parent(leaf, cols, &vals, &from, xact_snapshot, ctx)? {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        match look() {
            Ok(found) => found,
            Err(e) => return ctx.sess.framed(query(&cat), |_| Err(e)),
        }
    };
    if !found {
        return Err(child_violation(t, con, &parent, &vals, ctx));
    }
    Ok(())
}

/// Whether the owner of `parent` may look a key of `t` up: what each row of a new key asks when it can't be
/// checked at once (`ri::may_check_at_once`).
pub(crate) fn fk_lookup_allowed(t: &Table, parent: &Table, columns: &[usize], ref_columns: &[usize], ctx: &ExecCtx) -> Result<()> {
    ri::as_owner(Asked(0, Query::Check), parent, ref_columns, Does::Lock, |cat| ri_check_query(cat, parent, t, columns, ref_columns), ctx).map(drop)
}

fn child_violation(
    t: &Table,
    con: &crate::catalog::Constraint,
    parent: &Table,
    vals: &[Value],
    ctx: &ExecCtx,
) -> Error {
    let ConstraintKind::ForeignKey { columns, .. } = &con.kind else {
        return crate::error::internal("not a foreign key");
    };
    child_violation_of(t, columns, &con.name, parent, vals, ctx)
}

fn child_violation_of(
    t: &Table,
    columns: &[usize],
    conname: &str,
    parent: &Table,
    vals: &[Value],
    ctx: &ExecCtx,
) -> Error {
    let con_name = conname;
    let names: Vec<&str> = columns
        .iter()
        .map(|c| t.columns[*c].name.as_str())
        .collect();
    let shown: Vec<String> = vals
        .iter()
        .zip(columns)
        .map(|(v, c)| format_value(v, &t.columns[*c].ty, ctx.fmt()))
        .collect();
    Error::new(
        code::FOREIGN_KEY_VIOLATION,
        format!(
            "insert or update on table \"{}\" violates foreign key constraint \"{}\"",
            t.name, con_name
        ),
    )
    .detail(if ri_key_visible(t, columns, ctx) {
        format!(
            "Key ({})=({}) is not present in table \"{}\".",
            names.join(", "),
            shown.join(", "),
            parent.name
        )
    } else {
        format!("Key is not present in table \"{}\".", parent.name)
    })
    .table(ctx.catalog().schema_name(t.schema), &t.name)
    .constraint(con_name)
}

/// ri_ReportViolation's check: the key's values are shown only to a user who may read them
/// (not under row-level security; SELECT on the table or on each key column).
pub(crate) fn ri_key_visible(t: &Table, columns: &[usize], ctx: &ExecCtx) -> bool {
    if t.rls
        && crate::sql::binder::Binder::new(ctx, Vec::new())
            .rls_enabled(t)
            .unwrap_or(true)
    {
        return false;
    }
    may_select(t, columns, ctx)
}

/// `ri_key_visible` for the key of `row`, which a user under row-level security sees too if the policies on `t` let them see the row.
/// What isn't plain to say (a policy with a sub-select, one that fails) counts as hidden.
pub(crate) fn ri_row_visible(t: &Arc<Table>, columns: &[usize], row: &Row, ctx: &ExecCtx) -> bool {
    if !may_select(t, columns, ctx) {
        return false;
    }
    let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
    if matches!(b.rls_enabled(t), Ok(false)) {
        return true;
    }
    let plain = |e: &Expr| {
        let mut plain = true;
        e.walk(&mut |x| plain &= !matches!(x, Expr::Subquery(_)));
        plain
    };
    // (`row` has no system columns: a policy that reads one, by a virtual column too, has nothing true to go by.)
    if b.policies_read_sys(t) || b.virtual_reads_tableoid(t) {
        return false;
    }
    match b.rls_using(t, 'r', None, None) {
        // (A policy's function that they may not run ends their own SELECT. After the sub-selects, whose tables aren't locked here.)
        Ok(Some(quals)) => quals.iter().all(plain) && b.check_perms().is_ok() && quals.iter().all(|q| crate::sql::expr::eval_bool(q, row, ctx).unwrap_or(false)),
        _ => false,
    }
}

/// SELECT on the table or on each key column.
fn may_select(t: &Table, columns: &[usize], ctx: &ExecCtx) -> bool {
    let cat = ctx.catalog();
    let me = ctx.current_user();
    let db_owner = ctx.db_owner();
    cat.is_superuser(me)
        || cat
            .rel_mask(t.oid, me, db_owner)
            .is_some_and(|m| m.0 & crate::catalog::acl::SELECT != 0)
        || columns.iter().all(|c| {
            cat.col_mask(t.oid, *c as i32 + 1, me, db_owner).0 & crate::catalog::acl::SELECT != 0
        })
}

// ── foreign keys using PERIOD ──

/// A period value's ranges: a range (none when empty) or a multirange's.
fn period_ranges(v: &Value) -> Vec<crate::types::range::Range> {
    match v {
        Value::Range(r) if r.empty => Vec::new(),
        Value::Range(r) => vec![(**r).clone()],
        Value::Multirange(m) => (**m).clone(),
        _ => Vec::new(),
    }
}

/// The range type of a period column.
fn period_type(ty: &DataType) -> Option<Arc<crate::types::range::RangeType>> {
    match ty {
        DataType::Range(r) | DataType::Multirange(r) => Some(r.clone()),
        _ => None,
    }
}

/// While it lives, bounds compare as those of period column `col` of `t` do (its range type's
/// collation): held around every comparison of periods below.
fn period_coll(t: &Table, col: usize, ctx: &ExecCtx) -> crate::types::range::CollGuard<'static> {
    crate::types::range::under(crate::types::collation::for_type(&ctx.catalog(), &t.columns[col].ty))
}

/// `a && b` for ranges or multiranges.
fn period_overlaps(a: &Value, b: &Value) -> bool {
    let (a, b) = (period_ranges(a), period_ranges(b));
    a.iter()
        .any(|x| b.iter().any(|y| crate::types::range::overlaps(x, y)))
}

/// `v <@ agg`, `agg` a normalised multirange (range_agg).
fn period_within(v: &Value, agg: &[crate::types::range::Range]) -> bool {
    period_ranges(v)
        .iter()
        .all(|x| agg.iter().any(|y| crate::types::range::contains(y, x)))
}

/// `a * b` (both ranges, or both multiranges).
fn period_intersect(
    rt: &crate::types::range::RangeType,
    a: &Value,
    b: &Value,
) -> Result<Value> {
    use crate::types::range;
    Ok(match (a, b) {
        (Value::Range(x), Value::Range(y)) => range::value(range::intersect(rt, x, y)?),
        _ => range::multi_value(range::multi_intersect(
            rt,
            &period_ranges(a),
            &period_ranges(b),
        )?),
    })
}

/// range_agg of the periods of `parent`'s rows (and its partitions') whose scalar key
/// (`cols` but the last) equals `vals` and whose period (the last of `cols`) overlaps
/// `period`, share-locking them (FOR KEY SHARE). None: no such row (range_agg is NULL).
fn period_agg(
    parent: &Arc<Table>,
    cols: &[usize],
    vals: &[Value],
    from: &[&DataType],
    period: &Value,
    ctx: &ExecCtx,
) -> Result<Option<Vec<crate::types::range::Range>>> {
    let n = cols.len();
    let types = column_types(parent, &cols[..n - 1]);
    let mut key = Vec::with_capacity(n);
    for ((v, f), t) in vals.iter().zip(from).zip(&types) {
        match referenced_value(v, f, t, ctx)? {
            Some(k) => key.push(k),
            None => return Ok(None),
        }
    }
    let Some(rt) = cols.last().and_then(|c| period_type(&parent.columns[*c].ty)) else {
        return Ok(None);
    };
    let _coll = period_coll(parent, *cols.last().unwrap_or(&0), ctx);
    let mut all = Vec::new();
    let mut any = false;
    for (leaf, lcols, rows) in scan_tree(parent, cols, &key, &types, ctx, false)? {
        for (dkey, read) in rows {
            let still = |row: &Row| {
                let p = &row[lcols[n - 1]];
                Ok(!p.is_null() && period_overlaps(p, period) && has_key(&leaf, &lcols, &key, &types, row, ctx)?)
            };
            // (Another period of the key isn't locked.)
            if !still(&read)? {
                continue;
            }
            if let Some(row) = share_row(&leaf, &dkey, still, ctx)? {
                any = true;
                all.extend(period_ranges(&row[lcols[n - 1]]));
            }
        }
    }
    if !any {
        return Ok(None);
    }
    Ok(Some(crate::types::range::normalize(&rt, all)?))
}

/// RI_FKey_check for a foreign key using PERIOD: the referenced rows with the key must
/// together cover the referencing row's period
/// (`HAVING $n <@ range_agg(pkperiod)` over those overlapping it).
#[allow(clippy::too_many_arguments)]
pub fn check_fk_period(
    t: &Table,
    parent: &Arc<Table>,
    columns: &[usize],
    ref_columns: &[usize],
    conname: &str,
    match_full: bool,
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let vals: Vec<Value> = columns.iter().map(|c| row[*c].clone()).collect();
    let nulls = vals.iter().filter(|v| v.is_null()).count();
    if nulls > 0 {
        if match_full && nulls != vals.len() {
            return Err(Error::new(
                code::FOREIGN_KEY_VIOLATION,
                format!(
                    "insert or update on table \"{}\" violates foreign key constraint \"{conname}\"",
                    t.name
                ),
            )
            .detail("MATCH FULL does not allow mixing of null and nonnull key values.")
            .table(ctx.catalog().schema_name(t.schema), &t.name)
            .constraint(conname));
        }
        return Ok(());
    }
    let period = &vals[vals.len() - 1];
    let covered = {
        let _coll = period_coll(parent, ref_columns[vals.len() - 1], ctx);
        let _owner = ri::as_owner(Asked(0, Query::Check), parent, ref_columns, Does::Lock, |cat| ri_check_period_query(cat, parent, ref_columns), ctx)?;
        period_agg(parent, ref_columns, &vals, &column_types(t, columns), period, ctx)?.is_some_and(|agg| period_within(period, &agg))
    };
    if !covered {
        return Err(child_violation_of(t, columns, conname, parent, &vals, ctx));
    }
    Ok(())
}

/// Whether a row of `ft` with `vals` in the columns of its foreign key `con` refers to a row of `part`, a partition of the table the
/// key refers to (`con`: what it has for that partition). Not for one with PERIOD.
pub(crate) fn refers_into(part: &Arc<Table>, ft: &Table, con: &crate::catalog::Constraint, vals: &[Value], ctx: &ExecCtx) -> Result<bool> {
    let ConstraintKind::ForeignKey { columns, ref_columns, .. } = &con.kind else { return Ok(false) };
    if vals.iter().any(Value::is_null) {
        return Ok(false);
    }
    find_parent_tree(part, ref_columns, vals, &column_types(ft, columns), false, ctx)
}

/// One of `refs`, rows of `ft`, that refers to one of `rows` of `part` by foreign key `con` with PERIOD (as `refers_into`):
/// the periods overlap, the rest is equal.
pub(crate) fn refers_to_period(part: &Table, rows: &[Row], ft: &Table, refs: &[Row], con: &crate::catalog::Constraint, ctx: &ExecCtx) -> Result<Option<Row>> {
    let ConstraintKind::ForeignKey { columns, ref_columns, .. } = &con.kind else { return Ok(None) };
    let n = columns.len() - 1;
    let (from, nondet) = (column_types(part, &ref_columns[..n]), ri_colls(ft, &columns[..n], ctx));
    let _coll = period_coll(part, ref_columns[n], ctx);
    for r in rows {
        ctx.txn.borrow().check_cancel()?;
        let vals: Vec<Value> = ref_columns.iter().map(|c| r[*c].clone()).collect();
        for f in refs {
            let p = &f[columns[n]];
            if !p.is_null() && has_key_under(nondet.as_deref(), ft, &columns[..n], &vals[..n], &from, f, ctx)? && period_overlaps(&vals[n], p) {
                return Ok(Some(f.clone()));
            }
        }
    }
    Ok(None)
}

/// ri_restrict (NO ACTION) for a foreign key using PERIOD, after a referenced row with key
/// `oldvals` was deleted or updated: the referencing rows overlapping its old period must
/// still have that part covered by the referenced rows now there.
fn fk_parent_period(
    t: &Table,
    child: &Arc<Table>,
    con: &crate::catalog::Constraint,
    oldvals: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let ConstraintKind::ForeignKey {
        columns,
        ref_table,
        ref_columns,
        ..
    } = &con.kind
    else {
        return Ok(());
    };
    let n = oldvals.len();
    let cat = ctx.catalog();
    let Some(parent) = cat.tables.get(ref_table).cloned() else {
        return Ok(());
    };
    let Some(rt) = period_type(&t.columns[ref_columns[n - 1]].ty) else {
        return Ok(());
    };
    let _coll = period_coll(t, ref_columns[n - 1], ctx);
    let old_period = &oldvals[n - 1];
    let from = column_types(t, ref_columns);
    let mut replacement = None;
    // (One query, of both tables.)
    let query = |cat: &crate::catalog::Catalog| ri_restrict_period_query(cat, t, child, columns, ref_columns);
    let owner = ri::as_owner(Asked(con.oid, Query::Referenced), child, columns, Does::Lock, query, ctx)?;
    ri::require(Asked(con.oid, Query::Covered), child.owner, t, ref_columns, Does::Lock, query, ctx)?;
    for (leaf, lcols, rows) in scan_tree(child, columns, &oldvals[..n - 1], &from, ctx, false)? {
        for (dkey, read) in rows {
            let still = |row: &Row| {
                let p = &row[lcols[n - 1]];
                Ok(!p.is_null() && period_overlaps(old_period, p) && has_key(&leaf, &lcols, &oldvals[..n - 1], &from, row, ctx)?)
            };
            if !still(&read)? {
                continue;
            }
            let Some(crow) = share_row(&leaf, &dkey, still, ctx)? else { continue };
            let p = &crow[lcols[n - 1]];
            if replacement.is_none() {
                replacement = Some(period_agg(&parent, ref_columns, oldvals, &from, old_period, ctx)?);
            }
            let part = period_intersect(&rt, p, old_period)?;
            let ok = replacement
                .as_ref()
                .and_then(|r| r.as_ref())
                .is_some_and(|agg| period_within(&part, agg));
            if !ok {
                drop(owner);
                return Err(parent_violation(t, child, con, oldvals, false, ctx));
            }
        }
    }
    Ok(())
}

fn parent_violation(
    t: &Table,
    child: &Table,
    con: &crate::catalog::Constraint,
    oldvals: &[Value],
    restrict: bool,
    ctx: &ExecCtx,
) -> Error {
    let ConstraintKind::ForeignKey { ref_columns, .. } = &con.kind else {
        return crate::error::internal("not a foreign key");
    };
    let names: Vec<&str> = ref_columns
        .iter()
        .map(|c| t.columns[*c].name.as_str())
        .collect();
    let shown: Vec<String> = oldvals
        .iter()
        .zip(ref_columns)
        .map(|(v, c)| format_value(v, &t.columns[*c].ty, ctx.fmt()))
        .collect();
    let key = if ri_key_visible(t, ref_columns, ctx) {
        format!("Key ({})=({})", names.join(", "), shown.join(", "))
    } else {
        "Key".to_string()
    };
    if restrict {
        return Error::new(
            code::RESTRICT_VIOLATION,
            format!(
                "update or delete on table \"{}\" violates RESTRICT setting of foreign key constraint \"{}\" on table \"{}\"",
                t.name, con.name, child.name
            ),
        )
        .detail(format!("{key} is referenced from table \"{}\".", child.name))
        .table(ctx.catalog().schema_name(child.schema), &child.name)
        .constraint(&con.name);
    }
    Error::new(
        code::FOREIGN_KEY_VIOLATION,
        format!("update or delete on table \"{}\" violates foreign key constraint \"{}\" on table \"{}\"", t.name, con.name, child.name),
    )
    .detail(format!("{key} is still referenced from table \"{}\".", child.name))
    .table(ctx.catalog().schema_name(child.schema), &child.name)
    .constraint(&con.name)
}

/// Run the deferred constraint rechecks (all, or those of `only`), removing them from the
/// queue (`undoable`: `TxnState::take_deferred_checks`).
pub fn check_deferred(ctx: &ExecCtx, only: Option<&HashSet<u32>>, undoable: bool) -> Result<()> {
    run_deferred(ctx, &|d| only.is_none_or(|o| o.contains(&d.constraint)), undoable)
}

fn run_deferred(ctx: &ExecCtx, due: &dyn Fn(&DeferredFk) -> bool, undoable: bool) -> Result<()> {
    let pending = ctx.txn.borrow_mut().take_deferred_checks(due, undoable);
    let cat = ctx.catalog();
    let mut seen = HashSet::new();
    let mut bound: std::collections::HashMap<u32, Option<BoundIndex>> =
        std::collections::HashMap::new();
    for d in pending {
        // (Foreign keys are checked by their triggers, deferred as trigger events.)
        if let Some(dkey) = &d.recheck {
            if !seen.insert((d.constraint, false, format!("{dkey:?}"))) {
                continue;
            }
            let Some(t) = cat.tables.get(&d.table).cloned() else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(e) = bound.entry(d.constraint) {
                let bix = crate::sql::binder::bound_indexes(&t, ctx)?
                    .into_iter()
                    .find(|b| b.constraint.as_ref().is_some_and(|c| c.oid == d.constraint));
                e.insert(bix);
            }
            if let Some(Some(bix)) = bound.get(&d.constraint) {
                let _role = trigger::as_queued(d.role, ctx);
                recheck_row(&t, bix, dkey, ctx)?;
            }
        }
    }
    Ok(())
}

/// A table's leaf partitions (itself when not partitioned), with `cols` as theirs.
fn fk_leaves(t: &Arc<Table>, cols: &[usize], ctx: &ExecCtx) -> Vec<(Arc<Table>, Vec<usize>)> {
    if t.partkey.is_none() {
        return vec![(t.clone(), cols.to_vec())];
    }
    // (ri_PerformCheck plans with a fresh snapshot when the referenced table is
    // partitioned: a partition whose detach is pending is out even for a snapshot
    // transaction that began before.)
    let cat = ctx.txn.borrow().catalog_latest();
    cat.leaves(t.oid)
        .into_iter()
        .filter_map(|l| {
            let m: Option<Vec<usize>> = cols
                .iter()
                .map(|c| l.column_index(&t.columns[*c].name))
                .collect();
            m.map(|m| (l, m))
        })
        .collect()
}

/// The partitions of referenced table `parent` (itself when it isn't partitioned) that can hold the row
/// with key `vals`, locked as the check's query locks them: the tree is gone down by the key, which has
/// every partition key's columns, and what it doesn't pass isn't locked (the query's plan prunes it).
/// `same`: the values are of the referenced columns' own types, by which the bounds compare.
fn fk_parents(parent: &Arc<Table>, cols: &[usize], vals: &[Value], same: bool, ctx: &ExecCtx) -> Result<Vec<(Arc<Table>, Vec<usize>)>> {
    use crate::types::DataType;
    let mode = crate::txn::locks::LockMode::RowShare;
    let lock = |t: &Table| ctx.txn.borrow_mut().lock_relation(t.oid, mode, WaitPolicy::Block, &|| t.name.clone()).map(|_| ());
    let now = |oid: u32| ctx.txn.borrow().catalog_latest().tables.get(&oid).cloned();
    lock(parent)?;
    let mut at = now(parent.oid).unwrap_or_else(|| parent.clone());
    while let Some(part) = &at.partkey {
        let cat = ctx.txn.borrow().catalog_latest();
        // (A partition's columns by the referenced ones' names. Keys of expressions and of made operator
        // classes: every partition.)
        let key: Option<Vec<Value>> = (part.cols.iter())
            .map(|k| {
                let name = &at.columns[k.col.filter(|_| same && k.opclass.is_none())?].name;
                cols.iter().position(|c| parent.columns[*c].name == *name).map(|i| vals[i].clone())
            })
            .collect();
        let Some(key) = key else {
            lock_fk_table(&at, mode, ctx)?;
            return Ok(fk_leaves(parent, cols, ctx).into_iter().filter(|(l, _)| cat.expansion(at.oid).contains(&l.oid)).collect());
        };
        let types: Vec<DataType> = part.cols.iter().map(|k| k.ty.clone()).collect();
        let parts: Vec<Arc<Table>> = cat.partitions_in_order(at.oid).into_iter().filter_map(|o| cat.tables.get(&o).cloned()).collect();
        let found = {
            let _g = crate::catalog::partition::under(crate::catalog::partition::key_collations(&cat, &at));
            crate::catalog::partition::compared(Ok(crate::catalog::partition::route(parts.iter().filter_map(|p| p.partbound.as_ref()), &key, &types)))?
        };
        let Some(i) = found else { return Ok(Vec::new()) };
        lock(&parts[i])?;
        at = now(parts[i].oid).unwrap_or_else(|| parts[i].clone());
    }
    let own: Option<Vec<usize>> = cols.iter().map(|c| at.column_index(&parent.columns[*c].name)).collect();
    Ok(own.map(|m| (at, m)).into_iter().collect())
}

/// find_parent over a partitioned table's partitions.
fn find_parent_tree(parent: &Arc<Table>, cols: &[usize], vals: &[Value], from: &[&DataType], xact_snapshot: bool, ctx: &ExecCtx) -> Result<bool> {
    for (leaf, lcols) in fk_leaves(parent, cols, ctx) {
        if find_parent(&leaf, &lcols, vals, from, xact_snapshot, ctx)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// scan_matching over a partitioned table's partitions: (partition, its columns, rows).
#[allow(clippy::type_complexity)]
fn scan_tree(
    t: &Arc<Table>,
    cols: &[usize],
    vals: &[Value],
    from: &[&DataType],
    ctx: &ExecCtx,
    first_only: bool,
) -> Result<Vec<(Arc<Table>, Vec<usize>, Vec<(Vec<u8>, Row)>)>> {
    let mut out = Vec::new();
    for (leaf, lcols) in fk_leaves(t, cols, ctx) {
        let rows = scan_matching(&leaf, &lcols, vals, from, ctx, first_only)?;
        if !rows.is_empty() {
            out.push((leaf, lcols, rows));
            if first_only {
                break;
            }
        }
    }
    Ok(out)
}

/// `SELECT ... FOR KEY SHARE` of one row, as the queries of foreign keys lock the rows they find, over the latest
/// committed state: the row as it is under the lock, when `still` holds for it. None: it is gone, or another.
fn share_row(t: &Table, dkey: &[u8], still: impl FnOnce(&Row) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<Row>> {
    // (The version the latest snapshot sees, before any wait.)
    let seen = ctx.txn.borrow().get_latest(dkey)?;
    let xact_ctx = super::scan::xltw_context(Xltw::Lock, &t.name, dkey, ctx);
    let got = ctx.txn.borrow_mut().lock_row(t.oid, dkey, RowLockMode::KeyShare, WaitPolicy::Block, &|| t.name.clone(), &xact_ctx)?;
    if !got {
        return Ok(None);
    }
    let latest = ctx.txn.borrow().get_latest(dkey)?;
    let row = match &latest {
        Some((_, Some(b))) => Some(decode_table_row(t, b)?),
        _ => None,
    };
    if row.is_some() {
        super::sizing::row_locked(t, dkey, RowLockMode::KeyShare, ctx)?;
    }
    let ts = |v: &Option<(u64, Option<bytes::Bytes>)>| v.as_ref().map(|v| v.0);
    if ts(&latest) != ts(&seen) {
        let txn = ctx.txn.borrow();
        // REPEATABLE READ: a row deleted, or a key of it changed, by the transaction the lock waited for is
        // ExecLockRows's serialization failure, not a missing row.
        if txn.isolation.txn_snapshot() {
            let kept = match (&seen, &row) {
                (Some((_, Some(old))), Some(new)) => {
                    let old = decode_table_row(t, old)?;
                    !super::scan::any_key_column(t, &txn.catalog(), |i| old.get(i) != new.get(i))
                }
                _ => false,
            };
            if !kept {
                return Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent update"));
            }
        }
        // Moved to another partition by the update it waited for: heap_lock_tuple's error (EvalPlanQual can't
        // follow it).
        if let Some((at, None)) = &latest
            && txn.moved_at(dkey, *at)
        {
            return Err(Error::new(code::SERIALIZATION_FAILURE, super::scan::MOVED_TO_PARTITION));
        }
    }
    match row {
        // (The newest version, rechecked: EvalPlanQual.)
        Some(row) => Ok(still(&row)?.then_some(row)),
        None => Ok(None),
    }
}

/// Whether `row` of `t` has the key `vals`, of types `from`, in its columns `cols`, as the RI queries compare it.
fn has_key(t: &Table, cols: &[usize], vals: &[Value], from: &[&DataType], row: &Row, ctx: &ExecCtx) -> Result<bool> {
    has_key_under(ri_colls(t, cols, ctx).as_deref(), t, cols, vals, from, row, ctx)
}

/// `has_key`, the columns' nondeterministic collations looked up (`ri_colls`).
fn has_key_under(
    nondet: Option<&[Option<Arc<crate::types::collation::Collation>>]>,
    t: &Table,
    cols: &[usize],
    vals: &[Value],
    from: &[&DataType],
    row: &Row,
    ctx: &ExecCtx,
) -> Result<bool> {
    for (i, (c, v)) in cols.iter().zip(vals).enumerate() {
        let coll = nondet.and_then(|n| n[i].as_deref());
        if !keys_equal(coll, from[i], v, &t.columns[*c].ty, &row[*c], ctx)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Find (and share-lock) the parent row with `cols = vals`, as RI_FKey_check's
/// `SELECT 1 FROM ONLY pk WHERE ... FOR KEY SHARE` does. `xact_snapshot`: it runs over the
/// transaction snapshot (REPEATABLE READ / SERIALIZABLE, a referenced table that isn't
/// partitioned: ri_PerformCheck's detectNewRows is false), else over the latest committed
/// rows.
fn find_parent(
    parent: &Table,
    cols: &[usize],
    vals: &[Value],
    from: &[&DataType],
    xact_snapshot: bool,
    ctx: &ExecCtx,
) -> Result<bool> {
    let cat = ctx.catalog();
    // The values of the referenced columns' types that are equal to these, so that keys encode
    // alike: with none, no row has the key (5000000000 in a smallint, 10:00 in a date).
    let types = column_types(parent, cols);
    let mut keys = smallvec::SmallVec::<[Value; 4]>::new();
    for ((v, f), t) in vals.iter().zip(from).zip(&types) {
        match referenced_value(v, f, t, ctx)? {
            Some(k) => keys.push(k),
            None => return Ok(false),
        }
    }
    let vals = keys;
    let nondet = ri_colls(parent, cols, ctx).is_some();
    let lookup = |dkey: &[u8]| -> Result<bool> {
        if xact_snapshot {
            // A row the snapshot doesn't see isn't there; one changed since is
            // ExecLockRows's serialization failure (either way, "concurrent update").
            if ctx.txn.borrow().get(dkey)?.is_none() {
                return Ok(false);
            }
            // (The check is a command of its own in 18.6, after the statement and the actions of its other keys: a
            // row an action wrote just now, of a table that references itself, is there for it. `later`: false.)
            return match super::scan::lock_row_with(parent, dkey, RowLockMode::KeyShare, Wait::Block, Xltw::Lock, false, ctx) {
                Ok(Locked::Same) => {
                    super::sizing::row_locked(parent, dkey, RowLockMode::KeyShare, ctx)?;
                    Ok(true)
                }
                // (Not over a transaction's snapshot: what another one did since is the error below.)
                Ok(Locked::Gone | Locked::Skipped | Locked::Later | Locked::Newer(_)) => {
                    Err(crate::error::internal("a referenced row changed under the transaction's snapshot"))
                }
                Err(e) if e.code == code::SERIALIZATION_FAILURE => Err(Error::new(
                    code::SERIALIZATION_FAILURE,
                    "could not serialize access due to concurrent update",
                )),
                Err(e) => Err(e),
            };
        }
        let has_key = |row: &Row| {
            Ok(nondet || cols.iter().zip(&vals).all(|(c, v)| row.get(*c).is_some_and(|r| ri_equal(None, &parent.columns[*c].ty, r, v))))
        };
        Ok(share_row(parent, dkey, has_key, ctx)?.is_some())
    };
    // Keys under a nondeterministic collation match more than their bytes: scan.
    if nondet {
        for (dkey, _) in scan_matching(parent, cols, &vals, &types, ctx, false)? {
            if lookup(&dkey)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if parent.storage_pkey().map(|p| p.as_slice()) == Some(cols) {
        let mut k = index_prefix(parent.oid, 0);
        for v in &vals {
            encode_value(&mut k, v, false);
        }
        return lookup(&k);
    }
    // (The primary key's index too: `pkey_index` isn't among `indexes`.)
    let pkey = parent.pkey_index.and_then(|p| cat.indexes.get(&p).cloned()).filter(|ix| ix.id != 0);
    for ix in pkey.into_iter().chain(cat.table_indexes(parent)) {
        let ixcols: Vec<Option<usize>> = ix
            .columns
            .iter()
            .map(|c| {
                if let IndexKey::Column(i) = c.key {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        if ix.unique
            && ix.predicate.is_none()
            && ixcols.len() == cols.len()
            && ixcols.iter().zip(cols).all(|(a, b)| *a == Some(*b))
        {
            let colls = crate::sql::binder::column_key_colls(&cat, parent, &ix);
            let prefix = index_value_prefix(parent, &ix, &vals, &colls);
            let entries: Vec<Vec<u8>> = {
                let txn = ctx.txn.borrow();
                let scan = if xact_snapshot {
                    txn.scan(&prefix, &prefix_end(&prefix))
                } else {
                    txn.scan_latest(&prefix, &prefix_end(&prefix))
                };
                scan.map(|e| e.map(|(_, v)| v.to_vec())).collect::<Result<_>>()?
            };
            for dkey in entries {
                if lookup(&dkey)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    // No usable unique index: scan (the row found is locked FOR KEY SHARE as well).
    for (dkey, _) in scan_matching(parent, cols, &vals, &types, ctx, false)? {
        if lookup(&dkey)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The types of `cols` (for each row a foreign key is checked for: not copied).
fn column_types<'t>(t: &'t Table, cols: &[usize]) -> smallvec::SmallVec<[&'t DataType; 4]> {
    cols.iter().map(|c| &t.columns[*c].ty).collect()
}

/// `v` cast to `to`, as an implicit or assignment cast does it; None where `to` has no such value.
fn cast_key(v: &Value, from: &DataType, to: &DataType, ctx: &ExecCtx) -> Result<Option<Value>> {
    if v.is_null() || from.same_base(to) || crate::types::cast::cast_context(from, to).is_none() {
        return Ok(Some(v.clone()));
    }
    match crate::types::cast::cast_value(v.clone(), from, &to.without_typmod(), ctx.fmt(), false) {
        Ok(v) => Ok(Some(v)),
        // (0A000: "cannot convert NaN to bigint".)
        Err(e) if e.code.starts_with("22") || e.code == code::FEATURE_NOT_SUPPORTED => Ok(None),
        Err(e) => Err(e),
    }
}

fn whole(t: &DataType) -> bool {
    matches!(t, DataType::Int2 | DataType::Int4 | DataType::Int8)
}

fn float(t: &DataType) -> bool {
    matches!(t, DataType::Float4 | DataType::Float8)
}

fn moment(t: &DataType) -> bool {
    matches!(t, DataType::Date | DataType::Timestamp(_) | DataType::Timestamptz(_))
}

/// Whether a foreign key's `=` finds `p`, of a referenced column of type `pt`, and `c`, of a
/// referencing one of type `ct`, equal (ATAddForeignKeyConstraint's pfeqop): integers, floats, and
/// dates with timestamps have operators across their types, a value of another type is cast to
/// the referenced column's. Under `coll` where it is nondeterministic.
fn keys_equal(coll: Option<&crate::types::collation::Collation>, pt: &DataType, p: &Value, ct: &DataType, c: &Value, ctx: &ExecCtx) -> Result<bool> {
    if pt.same_base(ct) {
        return Ok(ri_equal(coll, pt, p, c));
    }
    if p.is_null() || c.is_null() {
        return Ok(false);
    }
    if whole(pt) && whole(ct) {
        return Ok(p.as_i64() == c.as_i64());
    }
    let across = match () {
        _ if float(pt) && float(ct) => Some(DataType::Float8),
        _ if moment(pt) && moment(ct) && [pt, ct].iter().any(|t| matches!(t, DataType::Timestamptz(_))) => Some(DataType::Timestamptz(-1)),
        _ if moment(pt) && moment(ct) => Some(DataType::Timestamp(-1)),
        _ => None,
    };
    let to = across.as_ref().unwrap_or(pt);
    Ok(match (cast_key(p, pt, to, ctx)?, cast_key(c, ct, to, ctx)?) {
        (Some(p), Some(c)) => ri_equal(coll, to, &p, &c),
        _ => false,
    })
}

/// The value of a referenced column's type `pt` that is equal to `v`, a referencing row's of type
/// `ct` (`keys_equal`); None: there is none.
pub(crate) fn referenced_value(v: &Value, ct: &DataType, pt: &DataType, ctx: &ExecCtx) -> Result<Option<Value>> {
    let Some(p) = cast_key(v, ct, pt, ctx)? else { return Ok(None) };
    Ok((v.is_null() || ct.same_base(pt) || keys_equal(None, pt, &p, ct, v, ctx)?).then_some(p))
}

/// What finds the rows whose column of type `ct` holds a value equal to `v`, a referenced row's of
/// type `pt`.
enum Referencing {
    /// This value's equals, and no others.
    Key(Value),
    /// No value of the type is.
    None,
    /// Several that aren't equal among themselves may be (0.1 and 0.10000000000000000001 of a
    /// numeric, to a float8): each row is looked at.
    Any,
}

fn referencing(v: &Value, pt: &DataType, ct: &DataType, ctx: &ExecCtx) -> Result<Referencing> {
    use DataType as T;
    let string = |t: &T| matches!(t, T::Text | T::Varchar(_) | T::Name);
    let one = pt.same_base(ct)
        || (whole(ct) && (whole(pt) || matches!(pt, T::Numeric(_))))
        || (float(pt) && float(ct))
        || (string(pt) && (string(ct) || matches!(ct, T::Bpchar(_))))
        || (moment(pt) && moment(ct) && !matches!((pt, ct), (T::Timestamptz(_), T::Timestamp(_))));
    if !one {
        return Ok(Referencing::Any);
    }
    Ok(match cast_key(v, pt, ct, ctx)? {
        Some(c) if pt.same_base(ct) || keys_equal(None, pt, v, ct, &c, ctx)? => Referencing::Key(c),
        _ => Referencing::None,
    })
}

/// Per column of `cols`, the nondeterministic collation its values compare under (the RI
/// queries compare keys under the key columns' collation); None when none has one.
fn ri_colls(
    t: &Table,
    cols: &[usize],
    ctx: &ExecCtx,
) -> Option<Vec<Option<Arc<crate::types::collation::Collation>>>> {
    let cat = ctx.catalog();
    let own = |c: &usize| t.columns.get(*c).is_some_and(|c| c.ty.own_order());
    if cat.collations.values().all(|d| d.deterministic) && !cols.iter().any(own) {
        return None;
    }
    let v: Vec<_> = cols.iter().map(|c| crate::types::collation::equality(&cat, t.columns.get(*c)?)).collect();
    v.iter().any(Option::is_some).then_some(v)
}

/// Whether two non-NULL values of a key column of type `ty` are equal, as the RI queries' `=` has
/// it: under `coll` where it is nondeterministic, a bpchar without its trailing spaces.
fn ri_equal(coll: Option<&crate::types::collation::Collation>, ty: &DataType, a: &Value, b: &Value) -> bool {
    if a.is_null() || b.is_null() {
        return false;
    }
    if let (DataType::Bpchar(_), Value::Text(x), Value::Text(y)) = (ty, a, b) {
        let (x, y) = (crate::types::text::bpchar_trim(x), crate::types::text::bpchar_trim(y));
        return x == y || coll.is_some_and(|c| c.strcoll(x, y) == std::cmp::Ordering::Equal);
    }
    match coll {
        Some(coll) => crate::types::collation::eq_values(coll, a, b),
        None => a.cmp_total(b) == std::cmp::Ordering::Equal,
    }
}

/// Rows of `t` whose `cols` equal `vals`, a referenced row's key of types `from` (latest committed
/// state plus our writes).
fn scan_matching(
    t: &Table,
    cols: &[usize],
    vals: &[Value],
    from: &[&DataType],
    ctx: &ExecCtx,
    first_only: bool,
) -> Result<Vec<(Vec<u8>, Row)>> {
    let cat = ctx.catalog();
    let mut out = Vec::new();
    let nondet = ri_colls(t, cols, ctx);
    let matches = |row: &Row| has_key_under(nondet.as_deref(), t, cols, vals, from, row, ctx);
    // The key as `t`'s columns hold it, for an index on them (None: no index finds it).
    let mut key = Some(smallvec::SmallVec::<[Value; 4]>::new());
    for ((v, f), c) in vals.iter().zip(from).zip(cols) {
        match referencing(v, f, &t.columns[*c].ty, ctx)? {
            Referencing::Key(v) => {
                if let Some(k) = &mut key {
                    k.push(v);
                }
            }
            Referencing::None => return Ok(out),
            Referencing::Any => key = None,
        }
    }
    // An index whose leading columns are exactly `cols`, keyed so that equal values share a key.
    // (The primary key's index is `pkey_index`, not among `indexes`.)
    let pkey = t.pkey_index.and_then(|p| cat.indexes.get(&p).cloned()).filter(|ix| ix.id != 0);
    for ix in pkey.into_iter().chain(cat.table_indexes(t)) {
        let Some(key) = &key else { break };
        // (Only an index whose entries are stored has entries to find rows by, and only a valid one
        // all of them.)
        if !ix.valid || ix.predicate.is_some() || ix.columns.len() < cols.len() || !matches!(ix.method.as_str(), "btree" | "hash") {
            continue;
        }
        let lead = |(c, col): (&crate::catalog::IndexColumn, &usize)| {
            matches!(c.key, IndexKey::Column(i) if i == *col) && !cat.opclasses.get(&c.opclass).is_some_and(|o| !o.default)
        };
        if !ix.columns.iter().zip(cols).all(lead) {
            continue;
        }
        // (Its entries are keyed under the columns' collations, a bpchar's without its trailing
        // spaces: a key made of the value's bytes found none of them.)
        let kcolls = if ix.id == 0 { Vec::new() } else { crate::sql::binder::column_key_colls(&cat, t, &ix) };
        let keyed = |i: usize| kcolls.get(i).and_then(Option::as_ref);
        let ty = |i: usize| &t.columns[cols[i]].ty;
        if !(0..cols.len()).all(|i| match (keyed(i), nondet.as_ref().is_some_and(|n| n[i].is_some())) {
            (None, true) => false,
            (None, false) => ty(i).equal_keys() || ix.id == 0,
            (Some(k), _) => k.bpchar || ty(i).equal_keys(),
        }) {
            continue;
        }
        let mut prefix = index_prefix(t.oid, ix.id);
        for (i, (v, c)) in key.iter().zip(&ix.columns).enumerate() {
            encode_index_value(&mut prefix, v, c.desc, c.nulls_first, keyed(i));
        }
        let entries: Vec<(Vec<u8>, bytes::Bytes)> = ctx
            .txn
            .borrow()
            .scan_latest(&prefix, &prefix_end(&prefix))
            .collect::<Result<_>>()?;
        for (k, v) in entries {
            let (dkey, bytes) = if ix.id == 0 {
                (k, v)
            } else {
                let dkey = v.to_vec();
                match ctx.txn.borrow().get_latest(&dkey)? {
                    Some((_, Some(b))) => (dkey, b),
                    _ => continue,
                }
            };
            let row = decode_table_row(t, &bytes)?;
            if !matches(&row)? {
                continue;
            }
            out.push((dkey, row));
            if first_only {
                return Ok(out);
            }
        }
        return Ok(out);
    }
    let prefix = index_prefix(t.oid, 0);
    let entries: Vec<(Vec<u8>, bytes::Bytes)> = ctx
        .txn
        .borrow()
        .scan_latest(&prefix, &prefix_end(&prefix))
        .collect::<Result<_>>()?;
    for (k, v) in entries {
        ctx.check()?;
        let row = decode_table_row(t, &v)?;
        if matches(&row)? {
            out.push((k, row));
            if first_only {
                break;
            }
        }
    }
    Ok(out)
}

/// The lock a foreign key's query takes of the table it reads, `t`, and of all that is under it.
fn lock_fk_table(t: &Arc<Table>, mode: crate::txn::locks::LockMode, ctx: &ExecCtx) -> Result<()> {
    let lock = |t: &Table| ctx.txn.borrow_mut().lock_relation(t.oid, mode, WaitPolicy::Block, &|| t.name.clone()).map(|_| ());
    lock(t)?;
    if t.partkey.is_some() {
        let now = ctx.txn.borrow().catalog_latest();
        for oid in now.expansion(t.oid) {
            if let Some(p) = now.tables.get(&oid).filter(|p| p.oid != t.oid) {
                lock(p)?;
            }
        }
    }
    Ok(())
}

/// The referential action of foreign key `con` (of `child`) for a row of `t` deleted
/// (new = None) or whose key was updated, as its trigger runs it once the statement is done.
fn fk_parent_action(
    t: &Table,
    child: &Arc<Table>,
    con: &crate::catalog::Constraint,
    action: FkAction,
    old: &[Value],
    new: Option<&[Value]>,
    ctx: &ExecCtx,
) -> Result<()> {
    let ConstraintKind::ForeignKey {
        columns,
        ref_table,
        ref_columns,
        ..
    } = &con.kind
    else {
        return Ok(());
    };
    // (The action's own query locks the referencing table and its partitions as any other: DDL on
    // them waits for this transaction, and this statement for theirs.)
    let mode = match action {
        FkAction::NoAction | FkAction::Restrict => crate::txn::locks::LockMode::RowShare,
        _ => crate::txn::locks::LockMode::RowExclusive,
    };
    lock_fk_table(child, mode, ctx)?;
    let cat = ctx.catalog();
    let child = cat.tables.get(&child.oid).unwrap_or(child);
    // (What the child's rules name may have been made while it was waited for.)
    let newer = ctx.names_stale().then(|| ctx.resynced());
    let bind = newer.as_ref().unwrap_or(ctx);
    let oldvals: Vec<Value> = ref_columns.iter().map(|c| old[*c].clone()).collect();
    let from = column_types(t, ref_columns);
    if con.is_period() {
        return fk_parent_period(t, child, con, &oldvals, ctx);
    }
    // ri_restrict: whether a row references the key still.
    let referenced = |child: &Arc<Table>, action: FkAction| -> Result<bool> {
        if action == FkAction::NoAction && let Some(parent) = cat.tables.get(ref_table) {
            let _owner = ri::as_owner(Asked(con.oid, Query::Again), t, ref_columns, Does::Lock, |cat| ri_check_query(cat, t, child, columns, ref_columns), ctx)?;
            if find_parent_tree(parent, ref_columns, &oldvals, &from, false, ctx)? {
                // Another row has the key now (ri_Check_Pk_Match).
                return Ok(false);
            }
        }
        let query = |cat: &crate::catalog::Catalog| ri_query(cat, t, child, columns, ref_columns, action, true, &[]);
        let _owner = ri::as_owner(Asked(con.oid, Query::Referenced), child, columns, Does::Lock, query, ctx)?;
        // (Mostly the first row found is the answer. One that another transaction was taking away references the key
        // no longer once its lock is held: then the next, if there is one.)
        while let Some((leaf, lcols, rows)) = scan_tree(child, columns, &oldvals, &from, ctx, true)?.pop() {
            for (dkey, _) in rows {
                if share_row(&leaf, &dkey, |row| has_key(&leaf, &lcols, &oldvals, &from, row, ctx), ctx)?.is_some() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };
    if matches!(action, FkAction::NoAction | FkAction::Restrict) {
        if !referenced(child, action)? {
            return Ok(());
        }
        return Err(parent_violation(
            t,
            child,
            con,
            &oldvals,
            action == FkAction::Restrict,
            ctx,
        ));
    }
    // ON DELETE SET NULL / DEFAULT (columns) sets only those (positions in the key).
    let set_pos: Vec<usize> = if new.is_none()
        && matches!(action, FkAction::SetNull | FkAction::SetDefault)
        && !con.del_set_cols.is_empty()
    {
        (0..columns.len())
            .filter(|p| con.del_set_cols.contains(&columns[*p]))
            .collect()
    } else {
        (0..columns.len()).collect()
    };
    let child = child.clone();
    let query = |cat: &crate::catalog::Catalog| ri_query(cat, t, &child, columns, ref_columns, action, new.is_none(), &set_pos);
    let set: Vec<usize> = set_pos.iter().map(|p| columns[*p]).collect();
    let (does, which) = match (new, action) {
        (None, FkAction::Cascade) => (Does::Delete, Query::Delete),
        (None, _) => (Does::Update(&set), Query::Unset),
        _ => (Does::Update(&set), Query::Update),
    };
    let owner = ri::as_owner(Asked(con.oid, which), &child, columns, does, query, ctx)?;
    let found = scan_tree(&child, columns, &oldvals, &from, ctx, false)?;
    // The query runs (its statement triggers fire) even when no row references the key.
    ctx.sess.framed(
        query(&cat),
        |_| ctx.as_command(|| {
            // (RI_FKey_cascade_del and the like are triggers: the child's run one level below.)
            let _depth = crate::plpgsql::TriggerDepth::enter();
            // The referential action runs like its own DELETE / UPDATE on the child, so the
            // child's triggers fire around it: its BEFORE STATEMENT ones once per statement, its
            // AFTER ones queued after the events queued so far (the query runs without firing
            // them: `SPI_execute_snapshot(..., false, ...)`).
            let root_rules = crate::sql::binder::table_rules(&child, bind)?;
            let ev = if new.is_none() && action == FkAction::Cascade {
                tt::DELETE
            } else {
                tt::UPDATE
            };
            let set_cols: Vec<usize> = if ev == tt::UPDATE {
                set_pos.iter().map(|p| columns[*p]).collect()
            } else {
                Vec::new()
            };
            trigger::statement(&root_rules.triggers, &child, true, ev, &set_cols, ctx)?;
            // Rows of a partitioned table may move to another partition.
            let routing = if ev == tt::UPDATE {
                crate::sql::binder::partition_routing(&child, bind)?
            } else {
                None
            };
            let mut routed_after = Vec::new();
            let mut root_done = false;
            // (`SET col = $1`: the new key as an assignment makes it the column's type. Not cast, a
            // bigint column held the numeric 105.4 of the row it refers to.)
            let assigned: Vec<Value> = match new.filter(|_| action == FkAction::Cascade) {
                Some(new) => {
                    let mut b = crate::sql::binder::Binder::new(bind, Vec::new());
                    let one = |(c, r): (&usize, &usize)| {
                        let (col, v) = (&child.columns[*c], &new[*r]);
                        let e = b.coerce_assign_to(Expr::Col(0, t.columns[*r].ty.clone()), &col.ty, None, &col.name)?;
                        eval(&e, std::slice::from_ref(v), ctx)
                    };
                    columns.iter().zip(ref_columns).map(one).collect::<Result<_>>()?
                }
                None => Vec::new(),
            };
            // (The action's UPDATE is on the referencing table itself: its defaults.)
            let root_cols = columns.clone();
            for (leaf, columns, children) in found {
                let columns = &columns;
                let rules = if leaf.oid == root_rules.table.oid {
                    root_rules.clone()
                } else {
                    crate::sql::binder::table_rules(&leaf, bind)?
                };
                let set_cols: Vec<usize> = if ev == tt::UPDATE {
                    set_pos.iter().map(|p| columns[*p]).collect()
                } else {
                    Vec::new()
                };
                let mut queue = Vec::new();
                let (oper, mark) = match ev {
                    // (An action sets the columns to other values than they had: how strong a lock it needs is known before it takes any, `check_ahead`.)
                    tt::UPDATE => {
                        let all = has_before_update(&rules);
                        let set = |i: usize| set_cols.contains(&i) || rules.generated.get(i).and_then(|g| g.as_ref()).is_some_and(|g| all || g.columns().iter().any(|c| set_cols.contains(c)));
                        let keys = ctx.with_catalog(|cat| super::scan::any_key_column(&leaf, cat, set));
                        (Xltw::Update, if keys { RowMark::Update } else { RowMark::NoKeyUpdate })
                    }
                    _ => (Xltw::Delete, RowMark::Update),
                };
                let before = trigger::any(&rules.triggers, true, true, ev, ctx);
                // (A row that a trigger run for an earlier one changed, or its own BEFORE trigger.)
                let untouched = |dkey: &[u8], what: &str| match self_modified(dkey, ctx) {
                    SelfModified::No => Ok(true),
                    SelfModified::ByThis => Ok(false),
                    SelfModified::ByLater => Err(triggered_change(what)),
                };
                for (dkey, read) in children {
                    if !untouched(&dkey, if ev == tt::UPDATE || before { "updated" } else { "deleted" })? {
                        continue;
                    }
                    let mut values: Vec<(usize, Value)> = Vec::new();
                    for (p, c) in columns.iter().enumerate().filter(|(p, _)| ev == tt::UPDATE && set_pos.contains(p)) {
                        let v = match (action, new) {
                            (FkAction::Cascade, Some(_)) => assigned[p].clone(),
                            (FkAction::SetDefault, _) => match &root_rules.defaults[root_cols[p]] {
                                Some(e) => eval(e, &[], ctx)?,
                                None => Value::Null,
                            },
                            _ => Value::Null,
                        };
                        values.push((*c, v));
                    }
                    // (A row that leaves its partition is deleted there, whatever columns are set: that lock from the start, as `check_ahead`
                    // has it. One that stays is locked by the columns set, as is any with a BEFORE trigger, which 18.6 locks for that first.)
                    let mut mark = mark;
                    if routing.is_some() && !before && matches!(mark, RowMark::NoKeyUpdate) {
                        let mut moved = read.clone();
                        values.iter().for_each(|(c, v)| moved[*c] = v.clone());
                        if !partition_ok(&rules, &moved, ctx)? {
                            mark = RowMark::Update;
                        }
                    }
                    let still = |row: &Row| has_key(&leaf, columns, &oldvals, &from, row, ctx);
                    let Some(crow) = lock_current(&leaf, &dkey, read, mark, oper, still, ctx)? else { continue };
                    if ev == tt::DELETE {
                        if before && (!trigger::before_delete(&rules.triggers, &leaf, &crow, ctx)? || !untouched(&dkey, "deleted")?) {
                            continue;
                        }
                        delete_row(&leaf, &rules.indexes, &dkey, &crow, ctx)?;
                        if trigger::wants_after(&rules.triggers, tt::DELETE, ctx) {
                            queue.push(AfterRow {
                                event: tt::DELETE,
                                old: Some(crow),
                                ..Default::default()
                            });
                        }
                        continue;
                    }
                    let mut nrow = crow.clone();
                    for (c, v) in values {
                        nrow[c] = v;
                    }
                    if before {
                        match trigger::before_row(
                            &rules.triggers,
                            &leaf,
                            tt::UPDATE,
                            Some(&crow),
                            nrow,
                            &set_cols,
                            ctx,
                        )? {
                            Some(r) => nrow = r,
                            None => continue,
                        }
                        if !untouched(&dkey, "updated")? {
                            continue;
                        }
                    }
                    if let Some(routing) = &routing {
                        for (i, g) in rules.generated.iter().enumerate() {
                            if let Some(e) = g {
                                nrow[i] = eval(e, &nrow, ctx)?;
                            }
                        }
                        if !partition_ok(&rules, &nrow, ctx)? {
                            move_row(&rules, &[], routing, &dkey, &crow, nrow, &mut routed_after, ctx)?;
                            continue;
                        }
                    }
                    let stored = update_row(&rules, &dkey, &crow, nrow, ctx)?;
                    if trigger::wants_after(&rules.triggers, tt::UPDATE, ctx) {
                        queue.push(AfterRow {
                            event: tt::UPDATE,
                            key: stored_key(&leaf, &stored, &dkey),
                            old: Some(crow),
                            new: Some(stored),
                        });
                    }
                }
                let events: Vec<u16> = if leaf.oid == root_rules.table.oid {
                    root_done = true;
                    vec![ev]
                } else {
                    Vec::new()
                };
                trigger::finish(&rules.triggers, &leaf, queue, &events, &set_cols, ctx)?;
            }
            if let Some(routing) = routing {
                finish_routed(&routing, routed_after, ctx)?;
            }
            if !root_done {
                trigger::finish(
                    &root_rules.triggers,
                    &child,
                    Vec::new(),
                    &[ev],
                    &set_cols,
                    ctx,
                )?;
            }
            Ok(())
        }),
    )?;
    drop(owner);
    // SET DEFAULT may have set a row back to the very key that went: ri_set then runs the
    // NO ACTION check (ri_restrict).
    if action == FkAction::SetDefault && referenced(&child, FkAction::NoAction)? {
        return Err(parent_violation(t, &child, con, &oldvals, false, ctx));
    }
    Ok(())
}

/// The data key a row is stored under after an update (from its primary key, or the row's
/// unchanged key `dkey`).
pub(crate) fn stored_key(t: &Table, row: &[Value], dkey: &[u8]) -> Vec<u8> {
    if t.storage_pkey().is_some() {
        data_key(t, row, None)
    } else {
        dkey.to_vec()
    }
}

/// The query PostgreSQL runs for a referential action on `child` (ri_triggers.c), which
/// errors and notices in it name.
#[allow(clippy::too_many_arguments)]
fn ri_query(
    cat: &crate::catalog::Catalog,
    parent: &Table,
    child: &Table,
    columns: &[usize],
    ref_columns: &[usize],
    action: FkAction,
    delete: bool,
    set_pos: &[usize],
) -> Frame {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let only = if child.partkey.is_some() { "" } else { "ONLY " };
    let rel = format!(
        "{}.{}",
        quote(cat.schema_name(child.schema)),
        quote(&child.name)
    );
    let n = columns.len();
    // ri_GenerateQual: `$i OPERATOR(pg_catalog.=) col`.
    let qual = |first: usize| {
        let parts: Vec<String> = columns
            .iter()
            .zip(ref_columns)
            .enumerate()
            .map(|(i, (c, r))| {
                let (pk, fk) = ri_casts(&parent.columns[*r], &child.columns[*c]);
                format!(
                    "${}{pk} OPERATOR(pg_catalog.=) {}{fk}",
                    first + i,
                    quote(&child.columns[*c].name)
                )
            })
            .collect();
        format!(" WHERE {}", parts.join(" AND "))
    };
    let text = match (action, delete) {
        (FkAction::NoAction | FkAction::Restrict, _) => format!("SELECT 1 FROM {only}{rel} x{} FOR KEY SHARE OF x", qual(1)),
        (FkAction::Cascade, true) => format!("DELETE FROM {only}{rel}{}", qual(1)),
        (FkAction::Cascade, false) => {
            let sets: Vec<String> = columns
                .iter()
                .enumerate()
                .map(|(i, c)| format!(" {} = ${}", quote(&child.columns[*c].name), i + 1))
                .collect();
            format!("UPDATE {only}{rel} SET{}{}", sets.join(","), qual(n + 1))
        }
        _ => {
            let value = if action == FkAction::SetNull {
                "NULL"
            } else {
                "DEFAULT"
            };
            let sets: Vec<String> = set_pos
                .iter()
                .map(|p| format!(" {} = {value}", quote(&child.columns[columns[*p]].name)))
                .collect();
            format!("UPDATE {only}{rel} SET{}{}", sets.join(","), qual(1))
        }
    };
    Frame::Query {
        kind: "SQL statement",
        text,
        shift: 0,
    }
}

/// The query RI_FKey_check runs for a referencing row (`SELECT 1 FROM [ONLY] pk x WHERE
/// pkcol OPERATOR(pg_catalog.=) $i ... FOR KEY SHARE OF x`), which errors raised while it
/// looks for the referenced row (its lock wait's) name.
fn ri_check_query(
    cat: &crate::catalog::Catalog,
    parent: &Table,
    child: &Table,
    columns: &[usize],
    ref_columns: &[usize],
) -> Frame {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let only = if parent.partkey.is_some() { "" } else { "ONLY " };
    let rel = format!("{}.{}", quote(cat.schema_name(parent.schema)), quote(&parent.name));
    let quals: Vec<String> = ref_columns
        .iter()
        .zip(columns)
        .enumerate()
        .map(|(i, (r, c))| {
            let (pk, fk) = ri_casts(&parent.columns[*r], &child.columns[*c]);
            format!("{}{pk} OPERATOR(pg_catalog.=) ${}{fk}", quote(&parent.columns[*r].name), i + 1)
        })
        .collect();
    Frame::Query {
        kind: "SQL statement",
        text: format!("SELECT 1 FROM {only}{rel} x WHERE {} FOR KEY SHARE OF x", quals.join(" AND ")),
        shift: 0,
    }
}

/// The casts ri_GenerateQual writes after a referenced and a referencing column (generate_operator_clause):
/// to the operand types of the key's `=`, where the columns' own are others. A family of types
/// with operators across them takes each as it is, else the referencing one is cast to the referenced one's.
fn ri_casts(pk: &crate::catalog::Column, fk: &crate::catalog::Column) -> (String, String) {
    use DataType as T;
    let family = |t: &T| match t {
        T::Int2 | T::Int4 | T::Int8 => 1,
        T::Float4 | T::Float8 => 2,
        T::Date | T::Timestamp(_) | T::Timestamptz(_) => 3,
        T::Text | T::Varchar(_) | T::Name => 4,
        t => t.oid(),
    };
    // (The usual key: its operator is of its types. The text is made for every row, an error or not.)
    let plain = |c: &crate::catalog::Column| {
        c.domain.is_none() && !matches!(c.ty, T::Varchar(_) | T::Cidr | T::Enum(..) | T::Array(_) | T::Range(_) | T::Multirange(_) | T::Row(_))
    };
    if plain(pk) && plain(fk) && family(&pk.ty) == family(&fk.ty) {
        return (String::new(), String::new());
    }
    // (The type the operator class is declared for.)
    let operand = |t: &T| match t {
        T::Varchar(_) => "text".to_string(),
        T::Cidr => "inet".into(),
        T::Enum(..) => "anyenum".into(),
        T::Array(_) => "anyarray".into(),
        T::Range(_) => "anyrange".into(),
        T::Multirange(_) => "anymultirange".into(),
        T::Row(_) => "record".into(),
        t => t.typname().to_string(),
    };
    let left = operand(&pk.ty);
    let right = if family(&pk.ty) == family(&fk.ty) { operand(&fk.ty) } else { left.clone() };
    let cast = |c: &crate::catalog::Column, to: &str| {
        if c.domain.is_none() && c.ty.typname() == to {
            return String::new();
        }
        format!("::pg_catalog.{}", crate::catalog::quote_ident(to))
    };
    (cast(pk, &left), cast(fk, &right))
}

/// The parts of a key using PERIOD in the queries' text: the comparison of each column but the last, and of the last.
fn period_quals(t: &Table, cols: &[usize], params_first: bool) -> (String, String) {
    let quote = |c: &usize| format!("\"{}\"", t.columns[*c].name.replace('"', "\"\""));
    let any = "::pg_catalog.anyrange";
    let qual = |(i, c): (usize, &usize)| {
        let last = i + 1 == cols.len();
        let (op, cast) = if last { ("&&", any) } else { ("=", "") };
        let (col, param) = (format!("{}{cast}", quote(c)), format!("${}{cast}", i + 1));
        let (a, b) = if params_first { (param, col) } else { (col, param) };
        format!("{a} OPERATOR(pg_catalog.{op}) {b}")
    };
    let quals: Vec<String> = cols.iter().enumerate().map(qual).collect();
    (quals.join(" AND "), quote(&cols[cols.len() - 1]))
}

fn quoted_rel(cat: &crate::catalog::Catalog, t: &Table) -> String {
    let quote = |s: &str| s.replace('"', "\"\"");
    let only = if t.partkey.is_some() { "" } else { "ONLY " };
    format!("{only}\"{}\".\"{}\"", quote(cat.schema_name(t.schema)), quote(&t.name))
}

/// `ri_check_query` with PERIOD.
fn ri_check_period_query(cat: &crate::catalog::Catalog, parent: &Table, ref_columns: &[usize]) -> Frame {
    let (quals, period) = period_quals(parent, ref_columns, false);
    let n = ref_columns.len();
    let rel = quoted_rel(cat, parent);
    let text = format!("SELECT 1 FROM (SELECT {period} AS r FROM {rel} x WHERE {quals} FOR KEY SHARE OF x) x1 HAVING   ${n}::pg_catalog.anyrange OPERATOR(pg_catalog.<@) pg_catalog.range_agg(x1.r)");
    Frame::Query { kind: "SQL statement", text, shift: 0 }
}

/// ri_restrict's query with PERIOD: the rows whose part of the old period nothing covers.
fn ri_restrict_period_query(cat: &crate::catalog::Catalog, parent: &Table, child: &Table, columns: &[usize], ref_columns: &[usize]) -> Frame {
    let (any, n) = ("::pg_catalog.anyrange", columns.len());
    let (quals, period) = period_quals(child, columns, true);
    let (of_key, key_period) = period_quals(parent, ref_columns, true);
    let (fk, pk) = (quoted_rel(cat, child), quoted_rel(cat, parent));
    let part = format!("(  {period}{any} OPERATOR(pg_catalog.*) ${n}{any}){any}");
    let covered = format!("(SELECT pg_catalog.range_agg(r) FROM (SELECT y.{key_period} r FROM {pk} y WHERE {of_key} FOR KEY SHARE OF y) y2)");
    let text = format!("SELECT 1 FROM {fk} x WHERE {quals} AND NOT coalesce(  {part} OPERATOR(pg_catalog.<@) {covered}, false) FOR KEY SHARE OF x");
    Frame::Query { kind: "SQL statement", text, shift: 0 }
}

/// Delete one row (already locked): data and index entries. (Referential actions are AFTER
/// triggers.)
pub fn delete_row(
    t: &Table,
    indexes: &[BoundIndex],
    dkey: &[u8],
    old: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    delete_row_with(t, indexes, dkey, old, false, ctx)
}

/// A postgres_fdw row's DELETE: what its remote statement returns (store_returning_result)
/// goes into the source row's columns RETURNING reads (the named table's columns for a
/// member, by `map`), as the source needn't have fetched them (a join sent the target's
/// ctid only).
#[inline(never)]
fn foreign_delete_returning(
    t: &Table,
    dkey: &[u8],
    back: crate::ext::postgres_fdw::modify::Back,
    map: Option<&[Option<usize>]>,
    src: &mut [Value],
    ctx: &ExecCtx,
) -> Result<()> {
    let cols = back.cols.clone();
    let _back = crate::ext::postgres_fdw::modify::with_back(back);
    let Some(row) = crate::ext::postgres_fdw::modify::delete(t, dkey, ctx)? else { return Ok(()) };
    for c in cols {
        let at = match map {
            Some(m) => m.iter().position(|x| *x == Some(c)),
            None => Some(c),
        };
        if let (Some(at), Some(v)) = (at, row.get(c))
            && let Some(s) = src.get_mut(at)
        {
            *s = v.clone();
        }
    }
    Ok(())
}

/// `delete_row`; its index entries deferred to the statement's end when `defer`
/// (`Txn::defer_entry_delete`, `DeleteNode::defers_entries`), and the row counted for the
/// statistics by the caller then (`DeleteNode::uncounted`).
fn delete_row_with(
    t: &Table,
    indexes: &[BoundIndex],
    dkey: &[u8],
    old: &[Value],
    defer: bool,
    ctx: &ExecCtx,
) -> Result<()> {
    if t.foreign.is_some() && crate::ext::postgres_fdw::scan::is_postgres_fdw(&ctx.catalog(), t) {
        return crate::ext::postgres_fdw::modify::delete(t, dkey, ctx).map(|_| ());
    }
    ssi_change(t, indexes, dkey, old, None, ctx)?;
    // heap_delete sets its xmax: writers of its unique keys wait for us now.
    ctx.txn.borrow_mut().row_modified(dkey);
    super::sizing::deleted(t, indexes, dkey, old, ctx)?;
    if !defer {
        super::pgstat::count_delete(ctx, t.oid, 1);
    }
    super::toast::delete_row(dkey.to_vec(), Some(old), &mut ctx.txn.borrow_mut(), defer)?;
    crate::repl::log::delete(t, old, ctx)?;
    delete_index_entries(t, indexes, old, dkey, defer, ctx)
}

/// A partition with the root's column layout: a routed row needs no conversion.
fn same_layout(l: &PartLeaf) -> bool {
    l.map.len() == l.rules.table.columns.len()
        && l.map.iter().enumerate().all(|(i, m)| *m == Some(i))
}

/// Whether RETURNING reads xmin, cmin, xmax or cmax (the system columns after `base`, the
/// ctid's position).
fn reads_xact_columns(returning: &[crate::sql::expr::Expr], base: usize) -> bool {
    returning
        .iter()
        .any(|e| e.columns().iter().any(|&c| (base + 1..=base + 4).contains(&c)))
}

fn xact_columns_unavailable() -> Error {
    Error::new(
        code::FEATURE_NOT_SUPPORTED,
        "cannot retrieve a system column in this context",
    )
}

/// A generated column's value for a new row. A virtual one is computed when it is read: an
/// error computing it here is the statement's only when a CHECK or NOT NULL constraint reads
/// it (ExecConstraints expands it there; RETURNING reads its expression, `bind_returning`).
fn generated_value(rules: &TableRules, i: usize, e: &crate::sql::expr::Expr, row: &[Value], ctx: &ExecCtx) -> Result<Value> {
    match eval(e, row, ctx) {
        Ok(v) => Ok(v),
        Err(err) => match rules.table.columns.get(i) {
            Some(c) if c.virtual_gen && !c.not_null && !rules.asks_anew() && !rules.checks.iter().any(|(_, x)| x.columns().contains(&i)) => {
                Ok(Value::Null)
            }
            _ => Err(err),
        },
    }
}

/// CheckForSerializableConflictIn for a new row: the relation, and its entries' index pages.
fn ssi_insert(t: &Table, indexes: &[BoundIndex], dkey: &[u8], row: &[Value], ctx: &ExecCtx) -> Result<()> {
    if t.temporary || !ctx.txn.borrow().serializable_tracked() {
        return Ok(());
    }
    let pages = super::sizing::entry_pages(t, indexes, row, ctx)?;
    ctx.txn.borrow_mut().ssi_write(t.oid, dkey, None, &pages)
}

/// CheckForSerializableConflictIn for a row about to be updated or deleted: its tuple,
/// page and relation (and, for an update, the index pages its new entries go to).
fn ssi_change(
    t: &Table,
    indexes: &[BoundIndex],
    dkey: &[u8],
    old: &[Value],
    new: Option<&[Value]>,
    ctx: &ExecCtx,
) -> Result<()> {
    if t.temporary || !ctx.txn.borrow().serializable_tracked() {
        return Ok(());
    }
    let bytes = ctx.txn.borrow().get(dkey)?;
    let tid = bytes.as_deref().and_then(super::scan::stored_tid);
    // (Without tuple ids, the version it replaces: the latest committed one.)
    let version = match tid {
        Some(_) => None,
        None => ctx.txn.borrow().get_latest(dkey)?.map(|(ts, _)| ts),
    };
    // A HOT update (no indexed column changed) adds no index entries.
    let pages = match new {
        Some(r) if !hot_update(indexes, old, r, ctx)? => {
            super::sizing::entry_pages(t, indexes, r, ctx)?
        }
        _ => Vec::new(),
    };
    ctx.txn.borrow_mut().ssi_write_version(t.oid, dkey, tid, &pages, version)
}

/// Entry `k` of index `bix` goes in for the new version `row`: serializable readers of its place
/// before and after (`Ssi::wrote_entry`; `wrote_row` where the index isn't read by its entries).
fn ssi_entry(bix: &BoundIndex, k: &[u8], row: &[Value], ctx: &ExecCtx) -> Result<()> {
    let me = ctx.txn.borrow().id;
    let ssi = &ctx.sess.db.ssi;
    match super::scan::reads_entries(&bix.index) {
        true => ssi.wrote_entry(me, bix.index.oid, k),
        false => {
            let point = match &bix.keys[..] {
                [key] if bix.index.method == "gist" && matches!(key.ty(), DataType::Point) => match index_values(bix, row, ctx)?.as_deref() {
                    Some([Value::Geo(g), ..]) if let crate::types::geo::Geo::Point(p) = &**g => Some((p.x, p.y)),
                    _ => None,
                },
                _ => None,
            };
            ssi.wrote_row(me, bix.index.oid, row, point)
        }
    }
}

/// Whether an update keeps every index's values (heap_update's HOT test).
fn hot_update(indexes: &[BoundIndex], old: &[Value], new: &[Value], ctx: &ExecCtx) -> Result<bool> {
    for bix in indexes {
        if bix.index.id == 0 {
            continue;
        }
        let (a, b) = (index_values(bix, old, ctx)?, index_values(bix, new, ctx)?);
        let same = match (&a, &b) {
            (Some(a), Some(b)) => super::agg::cmp_rows(a, b) == std::cmp::Ordering::Equal,
            (None, None) => true,
            _ => false,
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether two values are the same datum (datumIsEqual: their stored images, so `1.0` and
/// `1.00` differ).
fn same_image(a: Option<&Value>, b: Option<&Value>) -> bool {
    let img = |v: Option<&Value>| {
        let mut out = Vec::new();
        crate::storage::row::encode_value(&mut out, v.unwrap_or(&Value::Null));
        out
    };
    img(a) == img(b)
}

/// Compute generated columns, validate, and write a new version of a row (already locked).
/// Returns the row as stored.
pub fn update_row(
    rules: &TableRules,
    dkey: &[u8],
    old: &[Value],
    new: Row,
    ctx: &ExecCtx,
) -> Result<Row> {
    update_row_rls(rules, &rules.rls_checks, dkey, old, new, ctx)
}

/// update_row, checking these row-level security options (ON CONFLICT DO UPDATE's).
pub fn update_row_rls(
    rules: &TableRules,
    rls: &[crate::sql::plan::RlsCheck],
    dkey: &[u8],
    old: &[Value],
    mut new: Row,
    ctx: &ExecCtx,
) -> Result<Row> {
    check_new_version(rules, rls, old, &mut new, ctx)?;
    update_checked(rules, dkey, old, new, None, ctx)
}

/// A row's new version made whole (its generated columns) and checked, as ExecUpdateAct does before table_tuple_update.
fn check_new_version(rules: &TableRules, rls: &[crate::sql::plan::RlsCheck], old: &[Value], new: &mut Row, ctx: &ExecCtx) -> Result<()> {
    for (i, g) in rules.generated.iter().enumerate() {
        if let Some(e) = g {
            new[i] = generated_value(rules, i, e, new, ctx)?;
        }
    }
    // (Not a foreign partition's row: the remote server has the say, ExecForeignUpdate.)
    if rules.table.foreign.is_none() {
        check_partition(rules, new, ctx)?;
    }
    let kept: Vec<usize> = rules.untouched.iter().copied().filter(|&i| same_image(old.get(i), new.get(i))).collect();
    check_row_except(rules, RowRls::of(rls), new, &kept, ctx)?;
    refuse_unbuilt(rules, Some(old), new, ctx)
}

/// What ExecUpdate does with the new version of a row before heap_update looks whether the row is taken or changed: whether it was
/// checked, and how strong a lock the row is taken with. All before any lock: one taken first and made stronger later would be held in the
/// wait for the stronger one, a deadlock with who changes the row meanwhile. With a BEFORE ROW trigger the row is locked for that first
/// (ExecUpdateLockMode: by the columns `cols` it sets), and one that leaves its partition is deleted there before anything asks about it.
pub(super) fn check_ahead(
    rules: &TableRules,
    rls: &[crate::sql::plan::RlsCheck],
    routed: bool,
    cols: &[usize],
    old: &[Value],
    new: &mut Row,
    ctx: &ExecCtx,
) -> Result<(bool, RowLockMode)> {
    let t = &rules.table;
    let by = |keys: bool| if keys { RowLockMode::Update } else { RowLockMode::NoKeyUpdate };
    if t.foreign.is_some() {
        return Ok((false, by(false)));
    }
    if has_before_update(rules) {
        return Ok((false, by(ctx.with_catalog(|cat| super::scan::any_key_column(t, cat, |i| cols.contains(&i))))));
    }
    if routed {
        let mut whole = new.clone();
        for (i, g) in rules.generated.iter().enumerate() {
            if let Some(e) = g {
                whole[i] = eval(e, &whole, ctx)?;
            }
        }
        if !partition_ok(rules, &whole, ctx)? {
            return Ok((false, by(true)));
        }
    }
    check_new_version(rules, rls, old, new, ctx)?;
    Ok((true, by(ctx.with_catalog(|cat| super::scan::any_key_column(t, cat, |i| old.get(i) != new.get(i))))))
}

/// `update_row_rls` of a new version `check_new_version` has passed. `locked`: the lock `check_ahead` chose for this very version, which the row has.
pub(super) fn update_checked(rules: &TableRules, dkey: &[u8], old: &[Value], new: Row, locked: Option<RowLockMode>, ctx: &ExecCtx) -> Result<Row> {
    let t = &rules.table;
    if t.foreign.is_some() && crate::ext::postgres_fdw::scan::is_postgres_fdw(&ctx.catalog(), t) {
        return crate::ext::postgres_fdw::modify::update(t, dkey, old, new, ctx);
    }
    // heap_update: changing a key column takes the row FOR UPDATE (what FOR KEY SHARE lockers,
    // foreign key checks among them, conflict with), whatever statement changes it: a MERGE, an
    // ON CONFLICT, a BEFORE trigger, a generated column computed anew.
    let keys = match locked {
        Some(mode) => matches!(mode, RowLockMode::Update),
        None => ctx.with_catalog(|cat| super::scan::any_key_column(t, cat, |i| old.get(i) != new.get(i))),
    };
    // (What the heap model's xmax for it says: HEAP_KEYS_UPDATED.)
    super::sizing::note_update_keys(keys);
    if keys && locked.is_none() {
        super::scan::lock_row_key(t, dkey, ctx)?;
    }
    ssi_change(t, &rules.indexes, dkey, old, Some(&new), ctx)?;
    // heap_update sets the old version's xmax: writers of its unique keys wait for us now.
    ctx.txn.borrow_mut().row_modified(dkey);
    let new_key = if t.storage_pkey().is_some() {
        data_key(t, &new, None)
    } else {
        dkey.to_vec()
    };
    // An index none of whose columns changed keeps its entry, its expressions not run again
    // (heap_update's HOT test is by column: index expressions are immutable).
    let changed: Vec<bool> = rules
        .indexes
        .iter()
        .map(|bix| {
            if new_key != dkey {
                return true;
            }
            // (Its columns walked, no set made: one may come twice, which changes no answer.)
            let (mut any, mut differ) = (false, false);
            super::sizing::each_index_column(bix, &mut |c| {
                any = true;
                differ = differ || !same_image(old.get(c), new.get(c));
            });
            !any || differ
        })
        .collect();
    let mut new_vals: Vec<Option<Option<Vec<Value>>>> = vec![None; rules.indexes.len()];
    let mut old_vals: Vec<Option<Option<Vec<Value>>>> = vec![None; rules.indexes.len()];
    // The new version went into the heap before its index entries found a clash or an
    // entry too big (`rowsize`): it stays, dead, where it was put (its TID the error's).
    let dead = || match new_key == dkey {
        true => super::sizing::updated(t, &rules.indexes, dkey, old, &new_key, &new, ctx).ok().and_then(|u| u.tid),
        false => None,
    };
    // Indexes whose key changed: an entry's size as it is formed, a unique or exclusion
    // index's check, then the btree page limit (ExecInsertIndexTuples, index by index).
    for (i, bix) in rules.indexes.iter().enumerate() {
        if !changed[i] {
            continue;
        }
        let nv = index_values(bix, &new, ctx)?;
        new_vals[i] = Some(nv.clone());
        let oversized = super::rowsize::on_form(t, bix, nv.as_deref(), &new, ctx).inspect_err(|_| {
            dead();
        })?;
        'unique: {
            if !checks_rows(bix) {
                break 'unique;
            }
            let ov = index_values(bix, old, ctx)?;
            old_vals[i] = Some(ov.clone());
            let Some(nv) = nv.as_deref() else {
                break 'unique;
            };
            check_without_overlaps(t, bix, nv)?;
            if ov
                .as_ref()
                .is_some_and(|o| super::agg::cmp_rows(o, nv) == std::cmp::Ordering::Equal)
            {
                break 'unique;
            }
            if defer_recheck(t, bix, nv, &new_key, Some(dkey), ctx)? {
                break 'unique;
            }
            let entering = Entering { token: None, row: None, key: Some(new_key.as_slice()), fresh: None };
            if let Some((_, other)) =
                index_conflict(t, bix, nv, Some(dkey), Some(&entering), Dirty::Wait, false, ctx)?
            {
                ssi_change(t, &rules.indexes, dkey, old, Some(&new), ctx)?;
                dead();
                return Err(index_violation(t, bix, nv, other.as_deref(), ctx));
            }
        }
        if let Some(size) = oversized {
            let tid = dead().unwrap_or_else(|| row_tid(t, &new_key, ctx));
            return Err(super::rowsize::btree_error(t, bix, size, tid, ctx));
        }
    }
    let upd = super::sizing::updated(t, &rules.indexes, dkey, old, &new_key, &new, ctx)?;
    let tid = upd.tid;
    super::pgstat::count_update(ctx, t.oid, upd.hot, upd.newpage);
    if new_key != dkey {
        super::toast::delete_row(dkey.to_vec(), Some(old), &mut ctx.txn.borrow_mut(), false)?;
    }
    for (i, bix) in rules.indexes.iter().enumerate() {
        if bix.index.id == 0 || !changed[i] {
            continue;
        }
        let ov = match old_vals[i].take() {
            Some(v) => v,
            None => index_values(bix, old, ctx)?,
        };
        let nv = match new_vals[i].take() {
            Some(v) => v,
            None => index_values(bix, &new, ctx)?,
        };
        let same = new_key == dkey
            && matches!((&ov, &nv), (Some(a), Some(b)) if super::agg::cmp_rows(a, b) == std::cmp::Ordering::Equal);
        if same {
            continue;
        }
        // (An index read by its entries: below, with the key.)
        let tracked = nv.is_some() && !t.temporary && ctx.txn.borrow().serializable_tracked();
        if tracked && !super::scan::reads_entries(&bix.index) {
            ssi_entry(bix, &[], &new, ctx)?;
        }
        // (A native method's index: the new version's entry; the old one's stays.)
        if am_insert(t, bix, nv.as_deref(), &new_key, new_key == dkey, ctx)? || !super::scan::stores_entries(bix) {
            continue;
        }
        if let Some(ov) = ov {
            ctx.txn
                .borrow_mut()
                .delete(index_entry_key(t, &bix.index, &ov, dkey, &bix.colls))?;
        }
        if let Some(nv) = nv {
            let k = index_entry_key(t, &bix.index, &nv, &new_key, &bix.colls);
            if tracked && super::scan::reads_entries(&bix.index) {
                ssi_entry(bix, &k, &new, ctx)?;
            }
            ctx.txn.borrow_mut().put(k, new_key.clone())?;
        }
    }
    let xid = ctx.txn.borrow_mut().cur_xid();
    let stored_at = if rules.view_checks.is_empty() { Vec::new() } else { new_key.clone() };
    {
        // (A row kept under its key keeps its unchanged out-of-line values.)
        let txn = &mut ctx.txn.borrow_mut();
        if new_key != dkey {
            super::toast::put_row(t, new_key, &new, xid, tid, txn)?;
        } else {
            super::toast::replace_row(t, new_key, Some(old), &new, xid, tid, txn)?;
        }
    }
    crate::repl::log::update(t, old, &new, ctx)?;
    check_view_options(rules, &new, (t.oid, &stored_at), ctx)?;
    Ok(new)
}

/// What became of a row offered for insertion.
pub enum Inserted {
    /// A BEFORE (or INSTEAD OF) trigger skipped it.
    Skipped,
    /// The row as stored (or as an INSTEAD OF trigger returned it, with an empty key).
    Stored(Row, Vec<u8>),
    /// It collides with an existing row on an ON CONFLICT arbiter index.
    Conflict(Row, Conflict),
}

/// A new row from values for the `target` columns, the others defaulted.
pub fn new_row(rules: &TableRules, target: &[usize], src: Row, ctx: &ExecCtx) -> Result<Row> {
    let t = &rules.table;
    // With only trailing defaults, extend the input in column order
    // without building a second row and a bitmap of supplied columns.
    if src.len() <= t.columns.len() && target.len() == src.len() && target.iter().enumerate().all(|(i, c)| i == *c) {
        let mut row = src;
        row.reserve_exact(t.columns.len() - row.len());
        for (i, c) in t.columns.iter().enumerate().skip(row.len()) {
            row.push(if !c.dropped && c.generated.is_none() && let Some(d) = &rules.defaults[i] {
                eval(d, &[], ctx)?
            } else {
                Value::Null
            });
        }
        return Ok(row);
    }
    let mut row: Row = vec![Value::Null; t.columns.len()];
    let mut provided: smallvec::SmallVec<[bool; 32]> = smallvec::smallvec![false; t.columns.len()];
    for (v, c) in src.into_iter().zip(target) {
        row[*c] = v;
        provided[*c] = true;
    }
    for (i, c) in t.columns.iter().enumerate() {
        if c.dropped || provided[i] || c.generated.is_some() {
            continue;
        }
        if let Some(d) = &rules.defaults[i] {
            row[i] = eval(d, &[], ctx)?;
        }
    }
    Ok(row)
}

/// Where an INSERT's given values have their domains checked (`new_row_checked`).
#[derive(Clone, Copy, PartialEq)]
enum Given {
    /// A multi-row VALUES list: coerced as its rows are made, before any default.
    First,
    /// Any other source: in column order, among the defaults the rewriter adds to the same
    /// target list (rewriteTargetListIU), one default's sequence moved before a later
    /// column fails, not after an earlier one.
    InColumnOrder,
    /// With the row's other constraints (`check_row_rls`): COPY's are checked as its lines
    /// are read (`session::copy` `prepare`).
    Later,
}

impl Given {
    fn of(plan: &InsertPlan) -> Given {
        if plan.copy.is_some() {
            Given::Later
        } else if plan.values_domains_first {
            Given::First
        } else {
            Given::InColumnOrder
        }
    }
}

/// `new_row` with the given values' domains checked where PostgreSQL's target list checks
/// them (`given`). True: those of the given columns are checked (`check_row_except` leaves
/// them).
fn new_row_checked(
    rules: &TableRules,
    target: &[usize],
    src: Row,
    given: Given,
    ctx: &ExecCtx,
) -> Result<(Row, bool)> {
    let t = &rules.table;
    let all = src.len() == t.columns.len()
        && target.len() == src.len()
        && target.iter().enumerate().all(|(i, c)| i == *c);
    if all {
        return Ok((src, false));
    }
    if given == Given::Later || rules.domain_checks.iter().all(Option::is_none) {
        return Ok((new_row(rules, target, src, ctx)?, false));
    }
    let mut row: Row = vec![Value::Null; t.columns.len()];
    let mut provided = vec![false; t.columns.len()];
    for (v, c) in src.into_iter().zip(target) {
        row[*c] = v;
        provided[*c] = true;
    }
    let check = |i: usize, row: &Row| match rules.domain_checks.get(i) {
        Some(Some(d)) => d.check(&row[i], ctx),
        _ => Ok(()),
    };
    if given == Given::First {
        for i in (0..row.len()).filter(|&i| provided[i]) {
            check(i, &row)?;
        }
    }
    for (i, c) in t.columns.iter().enumerate() {
        if provided[i] {
            if given == Given::InColumnOrder {
                check(i, &row)?;
            }
            continue;
        }
        if c.dropped || c.generated.is_some() {
            continue;
        }
        if let Some(d) = &rules.defaults[i] {
            row[i] = eval(d, &[], ctx)?;
        }
    }
    Ok((row, true))
}

/// A row ready for its unique checks and its write (ExecInsert at its `vlock:` label):
/// defaults, BEFORE ROW triggers, generated columns and checks done, its key chosen. An ON
/// CONFLICT DO UPDATE whose conflicting row changed while it waited starts over from here.
#[derive(Clone)]
pub struct Prepared {
    pub row: Row,
    pub dkey: Vec<u8>,
}

/// Defaults, BEFORE ROW (or INSTEAD OF) triggers, generated columns and checks of a row
/// offered for insertion: Err(what became of it) when a trigger took it over.
fn prepare_insert(
    rules: &TableRules,
    target: &[usize],
    src: Row,
    rls: RowRls,
    given: Given,
    ctx: &ExecCtx,
) -> Result<std::result::Result<Prepared, Inserted>> {
    let t = &rules.table;
    let (mut row, checked) = new_row_checked(rules, target, src, given, ctx)?;
    if rules.view {
        return Ok(Err(
            match trigger::instead(&rules.triggers, t, tt::INSERT, None, Some(row), ctx)? {
                Some(r) => {
                    check_view_options(rules, &r, (t.oid, &[]), ctx)?;
                    Inserted::Stored(r, Vec::new())
                }
                None => Inserted::Skipped,
            },
        ));
    }
    if trigger::any(&rules.triggers, true, true, tt::INSERT, ctx) {
        let fits = |r: &Row| partition_ok(rules, r, ctx);
        let fits: Option<&dyn Fn(&Row) -> Result<bool>> = if rules.part_check.is_some() {
            Some(&fits)
        } else {
            None
        };
        match trigger::before_row_in(&rules.triggers, t, tt::INSERT, None, row, &[], fits, ctx)? {
            Some(r) => row = r,
            None => return Ok(Err(Inserted::Skipped)),
        }
    }
    for (i, g) in rules.generated.iter().enumerate() {
        if let Some(e) = g {
            row[i] = generated_value(rules, i, e, &row, ctx)?;
        }
    }
    check_row_except(rules, rls, &row, if checked { target } else { &[] }, ctx)?;
    refuse_unbuilt(rules, None, &row, ctx)?;
    // (ExecInsert checks a foreign partition's row by its server only.)
    if t.foreign.is_none() {
        check_partition(rules, &row, ctx)?;
    }
    let rowid = if t.has_rowid() {
        Some(
            ctx.sess
                .db
                .nextval_by_one(t.oid, || crate::session::ddl::rowid_sequence(t))?,
        )
    } else {
        None
    };
    let dkey = data_key(t, &row, rowid);
    Ok(Ok(Prepared { row, dkey }))
}

/// Insert one row given values for the `target` columns: defaults, BEFORE ROW triggers,
/// generated columns, checks, unique keys (a collision is an error unless `on_conflict`
/// covers it), foreign keys, the write and its index entries. AFTER ROW events are queued
/// on `after`.
pub fn insert_new(
    rules: &TableRules,
    target: &[usize],
    src: Row,
    rls: RowRls,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    after: &mut Vec<AfterRow>,
    ctx: &ExecCtx,
) -> Result<Inserted> {
    insert_new_given(rules, target, src, rls, on_conflict, Given::Later, after, ctx)
}

/// `insert_new` of an INSERT's row, its given values' domains checked as `given` says.
#[allow(clippy::too_many_arguments)]
fn insert_new_given(
    rules: &TableRules,
    target: &[usize],
    src: Row,
    rls: RowRls,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    given: Given,
    after: &mut Vec<AfterRow>,
    ctx: &ExecCtx,
) -> Result<Inserted> {
    match prepare_insert(rules, target, src, rls, given, ctx)? {
        Ok(p) => insert_prepared(rules, p, on_conflict, after, ctx),
        Err(done) => Ok(done),
    }
}

/// The unique checks and the write of a prepared row. With ON CONFLICT, Postgres's
/// speculative insertion: the arbiters are checked first (waiting for transactions writing
/// the key), then the row goes in under a speculative token, its arbiter entries checked
/// again without waiting; a conflict found then kills the row and starts over.
pub fn insert_prepared(
    rules: &TableRules,
    p: Prepared,
    on_conflict: Option<&crate::sql::plan::OnConflict>,
    after: &mut Vec<AfterRow>,
    ctx: &ExecCtx,
) -> Result<Inserted> {
    let t = &rules.table;
    if super::others::barred(t, ctx) {
        return Err(crate::sql::binder::perms::others_temporary("access"));
    }
    // A postgres_fdw foreign table: the row goes to the remote server.
    if t.foreign.is_some() && crate::ext::postgres_fdw::scan::is_postgres_fdw(&ctx.catalog(), t) {
        crate::ext::postgres_fdw::modify::check_routed_capture()?;
        // (A row routed here from a partitioned table: what this leaf's AFTER ROW triggers
        // and the views' check options read comes back.)
        use crate::ext::postgres_fdw::modify;
        modify::check_update_target(t)?;
        let _back = (!modify::has_back()).then(|| {
            let exprs: Vec<&Expr> = rules.view_checks.iter().map(|(_, e)| e).collect();
            let tg = modify::tgtypes(&rules.triggers);
            modify::with_back(modify::with_routed(t, modify::Back::of(t, &tg, tt::INSERT, &exprs, None)))
        });
        // (ON CONFLICT DO NOTHING goes to the server; other ON CONFLICT specifications
        // found no arbiter index while planning.)
        let do_nothing = on_conflict.is_some_and(|c| matches!(c.action, crate::sql::plan::ConflictAction::Nothing));
        let Some(row) = modify::insert(t, p.row, do_nothing, ctx)? else {
            return Ok(Inserted::Skipped);
        };
        if trigger::wants_after(&rules.triggers, tt::INSERT, ctx) {
            after.push(AfterRow {
                event: tt::INSERT,
                old: None,
                new: Some(row.clone()),
                key: Vec::new(),
            });
        }
        // (The views' check options, on the row as stored there: ExecWithCheckOptions.)
        check_view_options(rules, &row, (t.oid, &[]), ctx)?;
        return Ok(Inserted::Stored(row, Vec::new()));
    }
    // Others' index expressions over our in-progress row (check_exclusion_or_unique_
    // constraint's FormIndexDatum) need it.
    let shared = rules
        .indexes
        .iter()
        .any(|b| checks_rows(b) && index_has_exprs(b))
        .then(|| Arc::new(p.row.clone()));
    let Some(oc) = on_conflict else {
        // SSI: heap_insert's check at the relation, then each btree entry's at its leaf
        // page (before a unique check fails: _bt_check_unique).
        ssi_insert(t, &rules.indexes, &p.dkey, &p.row, ctx)?;
        let vals = index_entries_checked(rules, &p, None, shared.as_ref(), None, ctx)?;
        let (row, dkey) = store_inserted(rules, p, &vals, after, ctx)?;
        return Ok(Inserted::Stored(row, dkey));
    };
    let arbiter_of =
        |bix: &BoundIndex| oc.arbiters.is_empty() || oc.arbiters.contains(&bix.index.oid);
    loop {
        // ExecCheckIndexConstraints: the arbiters, waiting for writers of the key.
        for (n, bix) in rules.indexes.iter().enumerate() {
            if !checks_rows(bix) || !arbiter_of(bix) {
                continue;
            }
            if let Some(c) = bix.constraint.as_ref().filter(|c| c.deferral.0) {
                return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "ON CONFLICT does not support deferrable unique constraints/exclusion constraints as arbiters")
                    .table(ctx.catalog().schema_name(t.schema), &t.name)
                    .constraint(&c.name));
            }
            let Some(vals) = index_values(bix, &p.row, ctx)? else {
                continue;
            };
            check_without_overlaps(t, bix, &vals)?;
            // (check_exclusion_or_unique_constraint scans the index for the key, unless a
            // NULL in it passes the check at once: idx_scan, and the row it finds read and
            // fetched through it.)
            let counted = super::pgstat::scan_counts(ctx)
                && (bix.index.nulls_not_distinct || !vals.iter().any(Value::is_null));
            if counted {
                super::pgstat::count_index_scan(ctx, bix.index.oid);
            }
            if let Some((existing, _)) =
                index_conflict(t, bix, &vals, None, None, Dirty::Wait, true, ctx)?
            {
                if counted {
                    super::pgstat::count_index_tuple(ctx, bix.index.oid);
                }
                return Ok(Inserted::Conflict(
                    p.row.clone(),
                    Conflict {
                        index: n,
                        existing,
                        values: vals,
                        prepared: p,
                    },
                ));
            }
        }
        ssi_insert(t, &rules.indexes, &p.dkey, &p.row, ctx)?;
        let token = ctx.txn.borrow_mut().begin_speculative()?;
        let r = index_entries_checked(rules, &p, Some((token, &arbiter_of)), shared.as_ref(), None, ctx);
        let r = match r {
            Ok(vals) => match vals.conflict {
                // specConflict: the tuple (and its entries) went in and is killed; start
                // over at the pre-check.
                true => {
                    let _ = super::sizing::inserted_with(
                        t,
                        &rules.indexes,
                        &p.dkey,
                        &p.row,
                        Some(&vals.vals),
                        ctx,
                    );
                    super::pgstat::count_insert(ctx, t.oid, 1);
                    super::pgstat::count_delete(ctx, t.oid, 1);
                    for k in &vals.taken {
                        ctx.txn.borrow_mut().unlock(k, LockMode::Exclusive);
                    }
                    for k in &vals.entered {
                        if !vals.taken.contains(k) {
                            ctx.txn.borrow_mut().hold_unique_key(k, None, shared.clone(), Some(&p.dkey));
                        }
                    }
                    None
                }
                false => {
                    // The speculative insertion is complete: its entries stand for the
                    // transaction from now on.
                    for k in &vals.entered {
                        ctx.txn.borrow_mut().hold_unique_key(k, None, shared.clone(), Some(&p.dkey));
                    }
                    for &con in &vals.excl {
                        ctx.txn.borrow().settle_exclusion_entry(con, &p.dkey);
                    }
                    Some(store_inserted(rules, p.clone(), &vals, after, ctx))
                }
            },
            Err(e) => Some(Err(e)),
        };
        ctx.txn.borrow_mut().end_speculative(token);
        match r {
            None => continue,
            Some(r) => {
                let (row, dkey) = r?;
                return Ok(Inserted::Stored(row, dkey));
            }
        }
    }
}

/// A row's index values, one per index, with what its unique checks did.
struct CheckedEntries {
    vals: smallvec::SmallVec<[Option<Vec<Value>>; 2]>,
    /// A speculative insertion's arbiter found a (possible) conflict.
    conflict: bool,
    /// Unique key locks this attempt took, and every one its arbiter entries hold.
    taken: Vec<Vec<u8>>,
    entered: Vec<Vec<u8>>,
    /// The exclusion constraints a speculative insertion's arbiter entries went into.
    excl: Vec<u32>,
}

/// ExecInsertIndexTuples' part before the writes: each index's values (FormIndexDatum, in
/// index order, once) and the unique and exclusion checks, erroring on a violation (the
/// dead tuple left with the entries made before it). `spec`: a speculative insertion (its
/// token, and which indexes are arbiters), whose arbiters' checks don't wait and report a
/// conflict instead.
#[allow(clippy::type_complexity)]
fn index_entries_checked(
    rules: &TableRules,
    p: &Prepared,
    spec: Option<(u32, &dyn Fn(&BoundIndex) -> bool)>,
    shared: Option<&Arc<Vec<Value>>>,
    mut fresh: Option<&mut FreshUnique>,
    ctx: &ExecCtx,
) -> Result<CheckedEntries> {
    let t = &rules.table;
    let mut out = CheckedEntries {
        vals: smallvec::SmallVec::with_capacity(rules.indexes.len()),
        conflict: false,
        taken: Vec::new(),
        entered: Vec::new(),
        excl: Vec::new(),
    };
    // (An entry too big for its index fails as it is formed, and a btree's past a third of
    // a page after its unique check: `rowsize`. The heap tuple stays, dead, as for a
    // unique violation.)
    let dead = |out: &CheckedEntries| {
        if t.has_rowid() {
            super::sizing::inserted_with(t, &rules.indexes, &p.dkey, &p.row, Some(&out.vals), ctx).ok().flatten()
        } else {
            None
        }
    };
    for bix in &rules.indexes {
        let vals = index_values(bix, &p.row, ctx)?;
        let oversized = super::rowsize::on_form(t, bix, vals.as_deref(), &p.row, ctx).inspect_err(|_| {
            dead(&out);
        })?;
        if let Some(v) = &vals
            && checks_rows(bix)
        {
            match spec {
                Some((token, arbiter_of)) if arbiter_of(bix) => {
                    if bix.index.unique && bix.by_class.is_none() {
                        let nondet = unkeyed_nondet(t, bix, ctx);
                        let lk = unique_lock_key(t, bix, v, !nondet.is_empty());
                        let had = ctx.txn.borrow().holds_lock_mode(&lk, LockMode::Exclusive);
                        let entering = Entering { key: Some(p.dkey.as_slice()), token: Some(token), row: shared, fresh: None };
                        let found = find_conflict(t, bix, v, None, Some(&entering), Dirty::Partial, false, ctx)?;
                        if ctx.txn.borrow().holds_lock_mode(&lk, LockMode::Exclusive) {
                            if !had {
                                out.taken.push(lk.clone());
                            }
                            out.entered.push(lk);
                        }
                        out.conflict |= found.is_some();
                    } else {
                        // The speculative row's exclusion entry goes in first, as any
                        // writer's; given up with the row when it conflicts (`taken`).
                        let con = exclusion_id(bix);
                        let lk = crate::txn::locks::excl_entry_key(con, &p.dkey);
                        let had = ctx.txn.borrow().holds_lock_mode(&lk, LockMode::Exclusive);
                        let entering = Some((p.dkey.as_slice(), Some(token)));
                        let found = exclusion_conflict(t, bix, v, None, entering, ExclWait::Livelock, ctx)?;
                        if !had && ctx.txn.borrow().holds_lock_mode(&lk, LockMode::Exclusive) {
                            out.taken.push(lk);
                        }
                        out.excl.push(con);
                        out.conflict |= found.is_some();
                    }
                }
                _ => {
                    check_without_overlaps(t, bix, v)?;
                    if !defer_recheck(t, bix, v, &p.dkey, None, ctx)? {
                        // Prepare even a NULL-distinct key. It needs an entry
                        // although find_conflict will skip taking its lock.
                        let fresh = fresh.as_deref_mut().and_then(|f| f.prepare(out.vals.len(), t, bix, v));
                        let entering = Entering { key: Some(p.dkey.as_slice()), token: None, row: shared, fresh };
                        if let Some((_, other)) =
                            index_conflict(t, bix, v, None, Some(&entering), Dirty::Wait, false, ctx)?
                        {
                            // _bt_check_unique checks for SSI conflicts before it reports
                            // the clash.
                            ssi_insert(t, &rules.indexes, &p.dkey, &p.row, ctx)?;
                            // The heap tuple went in before its index entries found the
                            // clash (ExecInsertIndexTuples): it stays, dead, where it was
                            // put, with the entries made so far.
                            dead(&out);
                            // heap_insert counted it (pgstat_count_heap_insert); the abort
                            // makes it a dead tuple.
                            super::pgstat::count_failed_insert(ctx, t);
                            return Err(index_violation(t, bix, v, other.as_deref(), ctx));
                        }
                    }
                }
            }
        }
        // (The dead tuple's TID is the error's.)
        if let Some(size) = oversized {
            let tid = dead(&out).unwrap_or_else(|| row_tid(t, &p.dkey, ctx));
            return Err(super::rowsize::btree_error(t, bix, size, tid, ctx));
        }
        out.vals.push(vals);
    }
    Ok(out)
}

/// A multi-insert COPY's unique checks of the indexes that held no entry when it started
/// (`start`): a key's check, its lock taken as before (`find_conflict`), finds a conflict in
/// the keys this statement entered (an exact set, `holds`), and reads the index only once
/// another transaction has ended since: until then no row but this statement's can hold the
/// key (`Xids::completions`: a transaction's rows are stored before its end counts, and its
/// key locks released after). PostgreSQL's _bt_check_unique finds the same rows in the index.
/// CREATE TABLE AS rows written as their source's stored values (`stream_new_rows`; tests).
#[doc(hidden)]
pub static CTAS_STORED_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tables CLUSTER sorted in runs (`Ddl::write_cluster_sorted`; tests).
pub static CLUSTERS_SORTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tables an ALTER rewrote row by row (`Ddl::rewrite_streamed`; tests), and those of them it had begun to rewrite in memory.
pub static REWRITES_STREAMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static REWRITES_SWITCHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Rows of ANALYZE's samples read again by their keys, and passes over a sample after the first, for tests.
#[doc(hidden)]
pub static SAMPLED_AGAIN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// INSERT … SELECT statements whose unique checks `FreshUnique` answered (tests).
#[doc(hidden)]
pub static SELECT_FRESH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct FreshUnique {
    /// The current row's lock keys in TableRules index order. None for
    /// indexes whose checks this load cannot answer.
    prefixes: Vec<Option<Vec<u8>>>,
    /// `Xids::completions` when they were found empty.
    completions: u64,
    /// The transaction held no unique key's lock as it started: the keys this statement
    /// entered are those whose locks it holds (`Taken::Held`), and `keys` stays empty.
    exact: bool,
    keys: std::cell::RefCell<FreshKeys>,
}

/// The keys (`unique_lock_key`s past their lock tag) end to end, a table of (offset, length).
#[derive(Default)]
struct FreshKeys {
    bytes: Vec<u8>,
    table: hashbrown::HashTable<(u32, u32)>,
    hasher: hashbrown::DefaultHashBuilder,
}

impl FreshUnique {
    /// For a multi-insert COPY, or an INSERT … SELECT of more than a row that reads only other
    /// tables, into `rules`' table whose row-checking indexes are all unique
    /// btree indexes over columns (no expression, predicate, deferral, exclusion or
    /// record_image_ops column) of a table keyed by row ids, outside serializable tracking:
    /// those of them holding no entry now (None if none).
    fn start(rules: &TableRules, ctx: &ExecCtx) -> Result<Option<FreshUnique>> {
        let t = &rules.table;
        let checked: Vec<_> = rules.indexes.iter().enumerate().filter(|(_, b)| checks_rows(b)).collect();
        if checked.is_empty()
            || !t.has_rowid()
            || ctx.txn.borrow().serializable_tracked()
            || !checked.iter().all(|(_, b)| {
                b.index.unique
                    && b.index.id != 0
                    && b.index.method == "btree"
                    && !index_has_exprs(b)
                    && b.constraint.as_ref().is_none_or(|c| c.exclusion.is_none() && !c.deferral.0)
                    && b.index.columns.iter().all(|c| c.opclass != RECORD_IMAGE_OPS)
            })
        {
            return Ok(None);
        }
        // (The count before the reads: a transaction storing rows meanwhile ends after.)
        let completions = ctx.sess.db.xids().completions();
        let mut prefixes = vec![None; rules.indexes.len()];
        for (i, b) in checked {
            let start = index_prefix(t.oid, b.index.id);
            if ctx.txn.borrow().scan_latest(&start, &prefix_end(&start)).next().transpose()?.is_none() {
                prefixes[i] = Some(Vec::with_capacity(48));
            }
        }
        let exact = ctx.txn.borrow().unique_keys_taken() == 0;
        Ok(prefixes.iter().any(Option::is_some).then(|| FreshUnique { prefixes, completions, exact, keys: Default::default() }))
    }

    /// All covered indexes have their own storage keys, including under
    /// nondeterministic collations. Their locks always use the full prefix.
    fn prepare(&mut self, i: usize, t: &Table, bix: &BoundIndex, vals: &[Value]) -> Option<(&Self, &[u8])> {
        encode_unique_key(self.prefixes[i].as_mut()?, t, bix, vals);
        Some((self, self.prefixes[i].as_deref()?))
    }

    /// Whether a transaction has ended since the indexes were found empty.
    fn others_ended(&self, ctx: &ExecCtx) -> bool {
        ctx.sess.db.xids().completions() != self.completions
    }

    fn holds(&self, lock_key: &[u8]) -> bool {
        let k = &lock_key[8..];
        let keys = self.keys.borrow();
        let h = std::hash::BuildHasher::hash_one(&keys.hasher, k);
        keys.table.find(h, |&(o, l)| &keys.bytes[o as usize..(o + l) as usize] == k).is_some()
    }

    /// `holds`, and the key added when it doesn't (one hash for both).
    fn enter(&self, lock_key: &[u8]) -> bool {
        let k = &lock_key[8..];
        let keys = &mut *self.keys.borrow_mut();
        let h = std::hash::BuildHasher::hash_one(&keys.hasher, k);
        let FreshKeys { bytes, table, hasher } = keys;
        match table.entry(
            h,
            |&(o, l)| &bytes[o as usize..(o + l) as usize] == k,
            |&(o, l)| std::hash::BuildHasher::hash_one(&*hasher, &bytes[o as usize..(o + l) as usize]),
        ) {
            hashbrown::hash_table::Entry::Occupied(_) => true,
            hashbrown::hash_table::Entry::Vacant(v) => {
                v.insert((bytes.len() as u32, k.len() as u32));
                bytes.extend_from_slice(k);
                false
            }
        }
    }

    fn add(&self, lock_key: &[u8]) {
        let k = &lock_key[8..];
        let keys = &mut *self.keys.borrow_mut();
        let h = std::hash::BuildHasher::hash_one(&keys.hasher, k);
        let at = (keys.bytes.len() as u32, k.len() as u32);
        keys.bytes.extend_from_slice(k);
        let (bytes, hasher) = (&keys.bytes, &keys.hasher);
        keys.table.insert_unique(h, at, |&(o, l)| std::hash::BuildHasher::hash_one(hasher, &bytes[o as usize..(o + l) as usize]));
    }
}

/// Open the sink after this many rows unless the source already looks large. Starting
/// with the first row keeps a buffered prefix from spanning the table and all its indexes
/// in one file at commit, which would force the store to compact the sink's runs.
const SINK_AFTER: u64 = 10_000;

fn large_insert_source(p: &crate::sql::plan::Plan) -> bool {
    use crate::sql::plan::Plan as P;
    match p {
        P::Project { input, .. } => large_insert_source(input),
        P::Values { rows, .. } => rows.len() >= SINK_AFTER as usize,
        P::Scan(s) => s.est.1 >= SINK_AFTER as f64 && s.limit.is_none_or(|n| n >= SINK_AFTER as usize),
        P::FunctionScan { calls, .. } => calls.iter().any(|c| crate::sql::costs::call_rows(&c.func, &c.args) >= SINK_AFTER as f64),
        _ => false,
    }
}

/// Write an inserted row and its index entries; its AFTER ROW event queued.
fn store_inserted(
    rules: &TableRules,
    p: Prepared,
    vals: &CheckedEntries,
    after: &mut Vec<AfterRow>,
    ctx: &ExecCtx,
) -> Result<(Row, Vec<u8>)> {
    let t = &rules.table;
    let Prepared { row, dkey } = p;
    let tid = super::sizing::inserted_with(t, &rules.indexes, &dkey, &row, Some(&vals.vals), ctx)?;
    super::pgstat::count_stored(ctx, t);
    let xid = ctx.txn.borrow_mut().cur_xid();
    // (A row of a table keyed by row ids has a key never used before.)
    let fresh = t.has_rowid();
    if fresh {
        super::toast::put_new_row(t, dkey.clone(), &row, xid, tid, &mut ctx.txn.borrow_mut())?;
    } else {
        super::toast::put_row(t, dkey.clone(), &row, xid, tid, &mut ctx.txn.borrow_mut())?;
    }
    crate::repl::log::insert(t, &row, ctx)?;
    put_index_entries_with(t, &rules.indexes, &vals.vals, &row, &dkey, fresh, None, ctx)?;
    if trigger::wants_after(&rules.triggers, tt::INSERT, ctx) {
        after.push(AfterRow {
            event: tt::INSERT,
            old: None,
            new: Some(row.clone()),
            key: dkey.clone(),
        });
    }
    check_view_options(rules, &row, (t.oid, &dkey), ctx)?;
    Ok((row, dkey))
}

/// Whether a plan returns each row of the tables it scans at most once: scans of distinct
/// tables under filters, projections, sorts and appends (no join, set operation or
/// function). An UPDATE or DELETE over one needn't remember the rows it has done.
fn rows_once(p: &crate::sql::plan::Plan) -> bool {
    fn scans(p: &crate::sql::plan::Plan, tables: &mut Vec<u32>) -> bool {
        use crate::sql::plan::Plan as P;
        match p {
            P::Scan(s) => {
                let fresh = !tables.contains(&s.table.oid);
                tables.push(s.table.oid);
                fresh
            }
            P::Filter { .. }
            | P::Project { .. }
            | P::Barrier { .. }
            | P::Context { .. }
            | P::LockRows { .. }
            | P::Limit { .. }
            | P::Sort { .. }
            | P::Append { .. } => crate::sql::explain::plan_inputs(p).iter().all(|c| scans(c, tables)),
            _ => false,
        }
    }
    scans(p, &mut Vec::new())
}

// ── INSERT ──

/// Can this simple INSERT defer its heap model work and use the bulk
/// write paths? Nothing it runs may observe or change the rows or indexes.
/// The sink hides writes until it closes, and FreshUnique only knows the
/// keys the outer load added. A nested INSERT would miss earlier keys. Even
/// an IMMUTABLE function (e.g. an index expression) can call a volatile
/// helper, so require plain indexes and built-in expressions throughout.
fn deferrable_shape(plan: &InsertPlan) -> bool {
    use crate::catalog::FIRST_USER_OID;
    use crate::sql::plan::{Access, Plan};

    // LANGUAGE internal can expose a built-in under another name. Check
    // the implementing OID against the registry for that spelling, including
    // operators (whose pg_proc name differs from the operator symbol).
    fn registered(f: &crate::sql::func::FuncDef) -> bool {
        let r = crate::sql::func::registry();
        f.oid < FIRST_USER_OID && [&r.funcs, &r.binops, &r.prefix].iter().any(|defs| {
            defs.get(f.name).is_some_and(|ds| ds.iter().any(|d| d.oid == f.oid))
        })
    }

    fn safe_call(f: &crate::sql::func::FuncDef) -> bool {
        // Sequence changes go to the sequence manager outside the sink.
        registered(f) && (matches!(f.name, "nextval" | "setval")
            || f.volatility != 'v' && matches!(f.name,
                "+" | "-" | "*" | "/" | "%" | "=" | "<>" | "<" | "<=" | ">" | ">=" | "||"
                | "md5" | "repeat" | "length" | "lower" | "upper" | "char_length" | "octet_length"
                | "abs" | "round" | "btrim" | "ltrim" | "rtrim" | "substring" | "starts_with"
                | "now" | "transaction_timestamp" | "statement_timestamp" | "current_timestamp"
                | "current_date" | "current_time" | "localtime" | "localtimestamp"
                | "pg_current_xact_id_if_assigned"))
    }

    // Even some built-ins invoke user code (pg_input_is_valid runs
    // domain checks). Admit only operations that cannot call back.
    fn expression(e: &Expr) -> bool {
        with_values(e, &[])
    }

    // `calls`: they have their values before the first row goes in.
    fn with_values(e: &Expr, calls: &[crate::sql::plan::LeftCall]) -> bool {
        use DataType::*;
        let scalar = |t: &DataType| matches!(t,
            Bool | Int2 | Int4 | Int8 | Numeric(_) | Float4 | Float8 | Text | Bpchar(_) | Varchar(_) | Unknown
            | Date | Time(_) | Timetz(_) | Timestamp(_) | Timestamptz(_) | Interval(_)
            | Uuid | Json | Jsonb | Bytea | Oid | Regclass);
        let mut safe = true;
        e.walk(&mut |x| {
            safe &= match x {
                Expr::Const(..) | Expr::Col(..) | Expr::Param(..) | Expr::Relabel(..)
                | Expr::And(_) | Expr::Or(_) | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..)
                | Expr::Case { .. } | Expr::CaseTest(_) | Expr::Coalesce(..) => true,
                Expr::Cast(_, from, to, _) => scalar(from) && scalar(to),
                Expr::Call(f, ..) | Expr::IsDistinct(_, _, _, f) | Expr::NullIf(_, _, f, _)
                | Expr::MinMax(_, _, _, f) | Expr::ArrayOp { op: f, .. } => safe_call(f),
                Expr::InList(_, list, _) => list.iter().all(|(_, f)| safe_call(f)),
                Expr::Array(..) | Expr::Collate(..) | Expr::SqlSyntax(_) => true,
                Expr::Subquery(s) => calls.iter().any(|c| c.id() == Some(s.id)),
                _ => false,
            };
        });
        safe
    }

    fn source(p: &Plan, target: &Table) -> bool {
        match p {
            Plan::Project { input, exprs } => exprs.iter().all(expression) && source(input, target),
            Plan::Filter { input, pred } => expression(pred) && source(input, target),
            Plan::FunctionScan { calls, .. } => calls.iter().all(|c| {
                c.func.name == "generate_series" && registered(&c.func)
                    && c.func.volatility != 'v' && c.body.is_none()
                    && c.domains.iter().all(Option::is_none) && c.args.iter().all(expression)
            }),
            Plan::Scan(s) => s.table.oid != target.oid && !target.inherits.contains(&s.table.oid)
                && s.index.is_none() && matches!(s.access, Access::Unplanned | Access::Seq)
                && s.table.foreign.is_none() && !s.table.columns.iter().any(|c| c.virtual_gen)
                && s.part.is_none() && s.part_excl.is_none() && s.phv_quals.is_empty()
                && s.filter.iter().all(expression) && s.excl.iter().flat_map(|es| es.iter()).all(expression)
                && s.current_of.is_none() && s.mark.is_none() && s.sample.is_none(),
            Plan::Values { rows, .. } => rows.iter().flatten().all(expression),
            Plan::One | Plan::Empty { .. } => true,
            _ => false,
        }
    }

    let rules = &plan.rules;
    !rules.view && rules.table.partkey.is_none() && plan.route.is_none()
        && !rules.table.columns.iter().any(|c| c.virtual_gen)
        && rules.domain_checks.iter().all(Option::is_none)
        && rules.defaults.iter().flatten().all(expression)
        && (!rules.asks_anew() || plan.copy.is_none() && !rules.checks_anew.contains(&crate::sql::plan::Anew::Bind))
        && rules.checks.iter().all(|(_, e)| with_values(e, &rules.left_calls))
        && rules.indexes.iter().all(|b| {
            b.index.method == "btree" && !index_has_exprs(b)
                && b.index.columns.iter().all(|c| c.opclass < FIRST_USER_OID)
        })
        && match &plan.copy {
            Some(c) => c.plain,
            None => source(&plan.source, &rules.table),
        }
}

/// Whether an INSERT's source makes at most one row: a single-row VALUES list (or one
/// without a FROM item).
fn at_most_one_row(p: &crate::sql::plan::Plan) -> bool {
    use crate::sql::plan::Plan as P;
    match p {
        P::One => true,
        P::Values { rows, .. } => rows.len() <= 1,
        P::Project { input, .. } => at_most_one_row(input),
        _ => false,
    }
}

pub struct InsertNode {
    plan: super::planref::PlanRef<InsertPlan>,
    source: BoxNode,
    done: bool,
    /// Rows changed by ON CONFLICT DO UPDATE in this command.
    touched: HashSet<Vec<u8>>,
    /// AFTER ROW trigger events, fired when the statement ends.
    after: Vec<AfterRow>,
    /// Those of rows routed to partitions, with their leaf.
    routed_after: Vec<(usize, AfterRow)>,
    /// The table each RETURNING row went to (tableoid).
    last_table: u32,
    /// COPY: the line number and text of the row being inserted.
    copy_line: (usize, crate::sql::plan::CopyRaw),
    /// COPY: the rows taken from its feed, not inserted yet (`next_copied`).
    copy_taken: std::collections::VecDeque<(crate::sql::plan::CopyRow, usize, crate::sql::plan::CopyRaw)>,
    /// COPY's multi-insert buffer as PostgreSQL fills it (rows, line bytes since its last
    /// flush), and a unique or exclusion violation found in it: raised when the buffer would
    /// be flushed (CopyMultiInsertBufferFlush inserts the index entries then), after the rest
    /// of its lines are read and their defaults evaluated.
    copy_buf: (usize, usize),
    copy_err: Option<Error>,
    /// COPY FROM's bulk insert into the table's modelled heap.
    copy_load: Option<super::sizing::CopyLoad>,
    /// Fresh writes through the transaction's sink (`Txn::open_sink`): None, not
    /// for this load; Some(false) once it may, Some(true) while open.
    sink: Option<bool>,
    /// INSERT … SELECT opens the sink on the first actual row at or past this count.
    sink_after: u64,
    /// The last row went to a partition laid out as the root: RETURNING reads it from the
    /// routing's own (virtual) slot, which has no transaction system columns.
    virtual_slot: bool,
    /// The statement's AFTER queue length when this command started (`hoist_row_events`).
    queue_mark: Option<usize>,
    /// ON CONFLICT DO UPDATE starting a row over: (its leaf, when routed; the row as
    /// prepared).
    retry: Option<(Option<usize>, Prepared)>,
    /// A plain COPY or INSERT … SELECT: multi-insert (or a source running nothing volatile),
    /// into a table without BEFORE ROW triggers, RLS, generated columns, partitions, foreign storage,
    /// view checks or unique / exclusion indexes (but a COPY's unique indexes `fresh`
    /// covers), no ON CONFLICT or RETURNING (`insert_plain`).
    plain: bool,
    /// A single-row source with no statement state to rebuild on restart.
    reuse_single: bool,
    /// Keep a plain insert's rows for AFTER triggers or transition tables.
    queue_after: bool,
    /// Its rows not counted in pg_stat yet (`flush_plain_counts`).
    plain_counts: std::cell::Cell<i64>,
    /// A multi-insert COPY on the general path: its rows not counted yet, per table
    /// (`pgstat::count_stored`, `flush_plain_counts`).
    held_counts: std::cell::RefCell<Vec<(u32, i64)>>,
    /// A plain COPY's `StoredInsert` for its stored rows (`CopyRow::Stored`), once decided;
    /// Some(None): not this one.
    copy_stored: Option<Option<StoredInsert>>,
    /// The CHECKs its stored rows are asked for.
    copy_test: RowTest,
    copy_staged: Staged,
    /// Its source handed out all its rows that way (`Node::each_stored`).
    source_done: bool,
    /// A plain multi-insert COPY's unique checks of indexes empty as it started.
    fresh: Option<FreshUnique>,
    heap_scratch: Option<Box<HeapScratch>>,
    /// `deferrable_shape`'s answer, once asked: kept by a restart, which runs the same plan.
    shape: Option<bool>,
}

/// An INSERT … SELECT sink copies both slices before returning. Reuse
/// their storage when no AFTER event needs to keep the key.
struct HeapScratch {
    key: Vec<u8>,
    bytes: Vec<u8>,
}

thread_local! {
    /// Rows placed by StoredInsert on this thread. Other sessions can be loading
    /// generated rows while a test measures the rows of its own INSERT.
    static STORED_INSERTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A plain COPY's rows that went in as stored (`InsertNode::insert_stored_copy`), on the
    /// thread running the statement: a test reads its own session's, not those of the tests
    /// running beside it (`stored_copy_rows`).
    static STORED_COPY_ROWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[doc(hidden)]
pub fn stored_inserts() -> u64 {
    STORED_INSERTS.with(std::cell::Cell::get)
}

/// `STORED_COPY_ROWS` of this thread, for tests.
#[doc(hidden)]
pub fn stored_copy_rows() -> u64 {
    STORED_COPY_ROWS.with(std::cell::Cell::get)
}

/// Whether rows of table `t` (its `rules`; the columns an insert gives, `target`) may go in
/// as stored values (`StoredInsert`): a table keyed by row ids, not temporary, without
/// indexes, domains, generated, dropped or virtual columns, its CHECK constraints asked of the
/// row alone, every column given in order, in a transaction not tracked for serializability, no change stream
/// logging its inserts. (`session::copy` asks it before a COPY's lines are read.)
pub(crate) fn copies_stored(t: &Table, rules: &TableRules, target: &[usize], ctx: &ExecCtx) -> bool {
    !rules.asks_anew() && rules.checks.iter().all(|(_, e)| pure(e, &[])) && takes_stored(t, rules, target, ctx)
}

/// `copies_stored`, whatever the table's CHECKs.
fn takes_stored(t: &Table, rules: &TableRules, target: &[usize], ctx: &ExecCtx) -> bool {
    let n = t.columns.len();
    t.has_rowid()
        && !t.temporary
        && rules.indexes.is_empty()
        && rules.unbuilt.is_empty()
        && rules.triggers.is_empty()
        && rules.domain_checks.iter().all(Option::is_none)
        && t.columns.iter().all(|c| !c.dropped && !c.virtual_gen && c.generated.is_none())
        && target.len() == n
        && target.iter().enumerate().all(|(i, c)| i == *c)
        && !ctx.txn.borrow().serializable_tracked()
        && !crate::repl::log::logs_inserts(t, ctx)
}

/// A plain INSERT … SELECT whose source hands out a table's rows as stored
/// (`Node::each_stored`: its columns as they are, which are the target's, of the same types)
/// into a table keyed by row ids without indexes, domains, RLS or a change stream, whose CHECK
/// constraints are `pure` (`RowTest`): each row's stored values go in as they are under a new header (with the
/// TID the target's model gives it, while modelled), without being decoded and encoded again
/// (`insert`).
struct StoredInsert {
    /// The target is past its model now (`sizing::is_estimated`): it stays so.
    estimated: std::cell::Cell<bool>,
    types: Vec<DataType>,
    /// No column is virtual or dropped (`stored_tuple_len`'s mask).
    none: Vec<bool>,
    not_null: Vec<bool>,
    /// The change stream logs the rows (`logged`).
    logged: std::cell::OnceCell<bool>,
}

impl StoredInsert {
    fn of(plan: &InsertPlan, ctx: &ExecCtx) -> Option<StoredInsert> {
        let rules = &plan.rules;
        let checks = rules.checks.is_empty()
            || !rules.checks_anew.contains(&crate::sql::plan::Anew::Bind)
                && (!rules.asks_anew() || ctx.checks_planned.borrow().contains(&rules.table.oid))
                && rules.checks.iter().all(|(_, e)| pure(e, &rules.left_calls));
        (plan.copy.is_none() && checks && takes_stored(&rules.table, rules, &plan.target, ctx)).then(|| Self::new(&rules.table))
    }

    /// A plain multi-insert COPY's (`CopyRow::Stored`): its rows go in as INSERT … SELECT's
    /// do, each placed as `plain_row` places it.
    fn of_copy(plan: &InsertPlan, ctx: &ExecCtx) -> Option<StoredInsert> {
        (plan.copy.as_ref().is_some_and(|c| c.multi) && copies_stored(&plan.rules.table, &plan.rules, &plan.target, ctx)).then(|| Self::new(&plan.rules.table))
    }

    fn new(t: &Table) -> StoredInsert {
        let n = t.columns.len();
        StoredInsert {
            estimated: std::cell::Cell::new(false),
            types: t.columns.iter().map(|c| c.ty.clone()).collect(),
            none: vec![false; n],
            not_null: t.columns.iter().map(|c| c.not_null).collect(),
            logged: Default::default(),
        }
    }

    /// Whether the change stream logs what goes into `t`, asked as the statement's first row
    /// goes in: a transaction decides it as it takes its id, which it takes now if it has none
    /// (`copies_stored` finds it undecided in one that hasn't written).
    #[inline]
    fn logged(&self, t: &Table, ctx: &ExecCtx) -> bool {
        *self.logged.get_or_init(|| {
            ctx.txn.borrow_mut().cur_xid();
            crate::repl::log::logs_inserts(t, ctx)
        })
    }

    /// A row's stored values (its bytes after the header, none out of line) in
    /// (`plain_counts` counting it): false when it can't go in as stored (`stored_len`), for
    /// the caller to insert decoded.
    fn insert_data(&self, plan: &InsertPlan, data: &[u8], plain_counts: &std::cell::Cell<i64>, ctx: &ExecCtx) -> Result<bool> {
        let t = &plan.rules.table;
        if !self.estimated.get() {
            self.estimated.set(super::sizing::is_estimated(t.oid, &ctx.sess.db));
        }
        let mut pos = 0;
        if crate::storage::sst::get_varint(data, &mut pos)? as usize != self.types.len() {
            return Ok(false);
        }
        // (Sized and checked in one pass: no NULL in a NOT NULL column, and `toast::encode`
        // keeps a value whose encoding is under 128 bytes in line.)
        let not_null = &self.not_null;
        let fits = |c: usize, tag: u8, bytes: usize| bytes < 128 && !(tag == crate::storage::row::tag::NULL && not_null[c]);
        let Some(len) = crate::storage::row::stored_tuple_len_with(data, &self.types, &self.none, fits) else {
            return Ok(false);
        };
        if len > super::sizing::TOAST_THRESHOLD || self.logged(t, ctx) {
            return Ok(false);
        }
        // A modelled target places the row in its model as `plain_row` would (`inserted_with`),
        // the row stored with its TID; one past the model, in its estimate.
        let rowid = ctx.sess.db.nextval_by_one(t.oid, || crate::session::ddl::rowid_sequence(t))?;
        let dkey = data_key(t, &[], Some(rowid));
        let one = [(dkey.as_slice(), len)];
        let tid = if self.estimated.get() && super::sizing::inserted_stored_past(t, &one, ctx) {
            None
        } else {
            match super::sizing::inserted_stored_modelled(t, &dkey, len, ctx)? {
                super::sizing::StoredPlace::Modelled(tid) => tid,
                super::sizing::StoredPlace::Estimated => {
                    self.estimated.set(true);
                    super::sizing::inserted_stored_past(t, &one, ctx);
                    None
                }
            }
        };
        plain_counts.set(plain_counts.get() + 1);
        let mut txn = ctx.txn.borrow_mut();
        let xid = txn.cur_xid();
        let mut row = Vec::with_capacity(data.len() + 31);
        match tid {
            Some((block, off)) => {
                row.push(crate::storage::row::ROW_HEADER_TID);
                crate::storage::sst::put_varint(&mut row, xid);
                crate::storage::sst::put_varint(&mut row, block as u64);
                crate::storage::sst::put_varint(&mut row, off as u64);
            }
            None => {
                row.push(crate::storage::row::ROW_HEADER);
                crate::storage::sst::put_varint(&mut row, xid);
            }
        }
        row.extend_from_slice(data);
        txn.put_fresh(dkey, row)?;
        Ok(true)
    }

    /// The tuple length of a row's stored values `data` when it can go in as stored (None: a
    /// NULL in a NOT NULL column, a value out of line or long enough that it might go out of
    /// line, a row stored before a column was added), as `insert_data` checks and sizes it.
    fn stored_len(&self, data: &[u8]) -> Result<Option<usize>> {
        let mut pos = 0;
        if crate::storage::sst::get_varint(data, &mut pos)? as usize != self.types.len() {
            return Ok(None);
        }
        // (Sized and checked in one pass: no NULL in a NOT NULL column, and `toast::encode`
        // keeps a value whose encoding is under 128 bytes in line.)
        let not_null = &self.not_null;
        let fits = |c: usize, tag: u8, bytes: usize| bytes < 128 && !(tag == crate::storage::row::tag::NULL && not_null[c]);
        Ok(crate::storage::row::stored_tuple_len_with(data, &self.types, &self.none, fits)
            .filter(|&len| len <= super::sizing::TOAST_THRESHOLD))
    }

    /// A row's stored values `data`, none of them out of line, staged to go in with the rows
    /// staged before it (`flush`): false when it can't go in as stored, for the caller to insert
    /// decoded once the staged rows are in.
    fn stage_data(&self, t: &Table, data: &[u8], staged: &mut Staged, ctx: &ExecCtx) -> Result<bool> {
        let Some(len) = self.stored_len(data)? else {
            return Ok(false);
        };
        if self.logged(t, ctx) {
            return Ok(false);
        }
        staged.data.extend_from_slice(data);
        staged.rows.push((staged.data.len() as u32, len as u32));
        Ok(true)
    }

    /// `stored_len` for generated rows. Size each datum while checking that it
    /// can be staged, before encoding would hide its length and numeric parts.
    fn projected_len(&self, row: &[Value]) -> Option<usize> {
        use crate::catalog::relsize::{datum_len_at, scaled_numeric_digits, tuple_header};
        use crate::types::Numeric;
        if row.len() != self.types.len() {
            return None;
        }
        let header = tuple_header(row.len(), false);
        let mut off = header;
        let mut has_null = false;
        for (i, (v, ty)) in row.iter().zip(&self.types).enumerate() {
            let width = match (v, ty) {
                (Value::Null, _) if !self.not_null[i] => {
                    has_null = true;
                    continue;
                }
                (Value::Bool(_), DataType::Bool) => 1,
                (Value::Int2(_), DataType::Int2) => 2,
                (Value::Int4(_), DataType::Int4) | (Value::Float4(_), DataType::Float4)
                | (Value::Date(_), DataType::Date) => 4,
                (Value::Int8(_), DataType::Int8) | (Value::Float8(_), DataType::Float8)
                | (Value::Timestamp(_), DataType::Timestamp(_))
                | (Value::Timestamptz(_), DataType::Timestamptz(_)) => 8,
                // The tag and one-byte length must also fit below 128 bytes.
                (Value::Text(s), DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_))
                    if s.len() < 126 && s.is_ascii() && super::sizing::read_compression(v).is_none() =>
                {
                    let len = match ty {
                        DataType::Bpchar(m) if *m > 4 => s.len().max((*m - 4) as usize),
                        _ => s.len(),
                    };
                    off += datum_len_at(off, ty, Some(len));
                    continue;
                }
                (Value::Numeric(n), DataType::Numeric(_)) => {
                    let digits = match n.as_ref() {
                        Numeric::Finite { int, scale } => scaled_numeric_digits(int.to_i128()?.unsigned_abs(), *scale)?,
                        Numeric::NaN | Numeric::PosInf | Numeric::NegInf => 0,
                    };
                    off += datum_len_at(off, ty, Some(2 + 2 * digits));
                    continue;
                }
                _ => return None,
            };
            off = ((off + width - 1) & !(width - 1)) + width;
        }
        // The bitmap shifts all data by a multiple of MAXALIGN.
        if has_null {
            off += tuple_header(row.len(), true) - header;
        }
        (off <= super::sizing::TOAST_THRESHOLD).then_some(off)
    }

    fn stage_values(&self, t: &Table, row: &[Value], staged: &mut Staged, ctx: &ExecCtx) -> Result<bool> {
        let Some(len) = self.projected_len(row) else { return Ok(false) };
        if self.logged(t, ctx) {
            return Ok(false);
        }
        let start = staged.data.len();
        crate::storage::row::encode_row_into(&mut staged.data, row);
        debug_assert_eq!(self.stored_len(&staged.data[start..])?, Some(len));
        staged.rows.push((staged.data.len() as u32, len as u32));
        Ok(true)
    }

    /// The staged rows in, in their order, as `insert` puts each in: their row ids taken
    /// together, placed in the model as a run (`sizing::inserted_stored_run`) while the
    /// table is modelled, then in its estimate as a run (`inserted_stored_past`), each stored
    /// once with its TID while modelled (straight into an open sink: `put_fresh_parts`).
    fn flush(&self, plan: &InsertPlan, staged: &mut Staged, plain_counts: &std::cell::Cell<i64>, ctx: &ExecCtx) -> Result<()> {
        if staged.rows.is_empty() {
            return Ok(());
        }
        let r = self.flush_staged(plan, staged, plain_counts, ctx);
        // (Staged rows go in once, whether or not that failed.)
        staged.data.clear();
        staged.rows.clear();
        r
    }

    fn flush_staged(&self, plan: &InsertPlan, staged: &mut Staged, plain_counts: &std::cell::Cell<i64>, ctx: &ExecCtx) -> Result<()> {
        let n = staged.rows.len();
        let t = &plan.rules.table;
        let db = &ctx.sess.db;
        let Staged { data, rows, ids, keys, tids } = staged;
        ids.clear();
        db.nextval_by_one_n(t.oid, n, || crate::session::ddl::rowid_sequence(t), ids)?;
        let prefix = index_prefix(t.oid, 0);
        // Every key is an eight-byte heap prefix and a tagged int8 row id.
        // Keep them at a fixed stride rather than recording each end.
        const KEY_LEN: usize = 8 + 9;
        keys.clear();
        keys.reserve(n * KEY_LEN);
        for &id in ids.iter() {
            keys.extend_from_slice(&prefix);
            crate::storage::keys::put_int_key(keys, id);
        }
        debug_assert_eq!(keys.len(), n * KEY_LEN);
        let key = |i: usize| &keys[i * KEY_LEN..][..KEY_LEN];
        let value = |i: usize| &data[if i == 0 { 0 } else { rows[i - 1].0 as usize }..rows[i].0 as usize];
        let runs: Vec<(&[u8], usize)> = (0..n).map(|i| (key(i), rows[i].1 as usize)).collect();
        // (Each row's TID, None: stored without one.)
        tids.clear();
        // (Rows from this one on go one by one: `flush_rest`.)
        let mut rest = None;
        let mut i = 0;
        while i < n {
            if !self.estimated.get() {
                self.estimated.set(super::sizing::is_estimated(t.oid, db));
            }
            if !self.estimated.get() {
                match super::sizing::inserted_stored_run(t, &runs[i..], ctx, tids)? {
                    Some(k) => {
                        i += k;
                        if i < n {
                            self.estimated.set(true);
                        }
                    }
                    None => {
                        // (One by one, as `insert_data` places each.)
                        let tid = match super::sizing::inserted_stored_modelled(t, runs[i].0, runs[i].1, ctx)? {
                            super::sizing::StoredPlace::Modelled(tid) => tid,
                            super::sizing::StoredPlace::Estimated => {
                                self.estimated.set(true);
                                super::sizing::inserted_stored_past(t, &runs[i..=i], ctx);
                                None
                            }
                        };
                        tids.push(tid);
                        i += 1;
                    }
                }
                continue;
            }
            if !super::sizing::inserted_stored_past(t, &runs[i..], ctx) {
                // (Modelled again under it: what's left goes in one by one, as rows the
                // source handed out next, under row ids of their own.)
                rest = Some(i);
                break;
            }
            tids.resize(n, None);
            i = n;
        }
        let xid = ctx.txn.borrow_mut().cur_xid();
        let mut txn = ctx.txn.borrow_mut();
        let mut head = Vec::with_capacity(31);
        for (i, tid) in tids.iter().enumerate() {
            head.clear();
            match tid {
                Some((block, off)) => {
                    head.push(crate::storage::row::ROW_HEADER_TID);
                    crate::storage::sst::put_varint(&mut head, xid);
                    crate::storage::sst::put_varint(&mut head, *block as u64);
                    crate::storage::sst::put_varint(&mut head, *off as u64);
                }
                None => {
                    head.push(crate::storage::row::ROW_HEADER);
                    crate::storage::sst::put_varint(&mut head, xid);
                }
            }
            txn.put_fresh_parts_measured(key(i), &head, value(i), Some((runs[i].1, xid)))?;
        }
        drop(txn);
        plain_counts.set(plain_counts.get() + tids.len() as i64);
        STORED_INSERTS.with(|n| n.set(n.get() + tids.len() as u64));
        if let Some(from) = rest {
            return self.flush_rest(plan, data, rows, from, plain_counts, ctx);
        }
        Ok(())
    }

    /// `flush`'s rows from the `from`th on one by one (`insert_data`), each decoded and
    /// inserted where it can't go in as stored.
    #[cold]
    fn flush_rest(&self, plan: &InsertPlan, data: &[u8], rows: &[(u32, u32)], from: usize, plain_counts: &std::cell::Cell<i64>, ctx: &ExecCtx) -> Result<()> {
        for i in from..rows.len() {
            let v = &data[if i == 0 { 0 } else { rows[i - 1].0 as usize }..rows[i].0 as usize];
            if self.insert_data(plan, v, plain_counts, ctx)? {
                STORED_INSERTS.with(|n| n.set(n.get() + 1));
            } else {
                InsertNode::plain_row(plan, plain_counts, None, None, crate::storage::row::decode_row(v)?, None, ctx)?;
            }
        }
        Ok(())
    }
}

/// A projected value and its encoded representation must produce the same
/// heap placement or both require ordinary insertion.
#[test]
fn projected_lengths_match_stored_rows() {
    use crate::types::{DataType as T, Numeric, Value as V};
    let insert = |types: Vec<T>| StoredInsert {
        estimated: std::cell::Cell::new(false),
        none: vec![false; types.len()],
        not_null: vec![false; types.len()],
        types,
        logged: Default::default(),
    };
    let check = |si: &StoredInsert, row: &[V]| {
        let bytes = crate::storage::row::encode_row(row);
        let len = si.stored_len(&bytes).unwrap();
        assert_eq!(si.projected_len(row), len, "{row:?}");
        len
    };
    // Every subset of NULLs, including a bitmap that grows the header.
    let si = insert(vec![T::Bool, T::Int8, T::Int2, T::Date, T::Text, T::Float8, T::Int4, T::NUMERIC,
                         T::Float4, T::Bpchar(14), T::Timestamp(-1), T::Timestamptz(-1)]);
    let full = [V::Bool(true), V::Int8(8), V::Int2(2), V::Date(0), V::text("ab"), V::Float8(1.0), V::Int4(4),
                V::numeric(Numeric::parse_pg("-10000.00010000").unwrap()), V::Float4(2.0), V::text("x"),
                V::Timestamp(1), V::Timestamptz(2)];
    for mask in 0..1 << full.len() {
        let row: Row = full.iter().enumerate().map(|(i, v)| if mask & (1 << i) == 0 { v.clone() } else { V::Null }).collect();
        assert!(check(&si, &row).is_some());
    }
    let mut si = insert(vec![T::Varchar(-1)]);
    for n in [125, 126, 127, 128] {
        assert_eq!(check(&si, &[V::text("x".repeat(n))]).is_some(), n < 126);
    }
    si.not_null[0] = true;
    for v in [V::Null, V::text("é"), V::Int4(4)] {
        assert_eq!(check(&si, &[v]), None);
    }
    let si = insert(vec![T::NUMERIC]);
    for n in ["NaN", "Infinity", "-Infinity", "0", "1e-36", "1e-37", "1e40"] {
        check(&si, &[V::numeric(Numeric::parse_pg(n).unwrap())]);
    }
    let si = insert(vec![T::Text; 16]);
    for n in [124, 125] {
        assert_eq!(check(&si, &vec![V::text("x".repeat(n)); 16]).is_some(), n == 124);
    }
}

/// An INSERT … SELECT's stored rows staged to go in together (`StoredInsert::stage`,
/// `flush`), and the flush's buffers.
#[derive(Default)]
struct Staged {
    /// The rows' stored values, end to end.
    data: Vec<u8>,
    /// Each row's end in `data` and its tuple length.
    rows: Vec<(u32, u32)>,
    ids: Vec<i64>,
    keys: Vec<u8>,
    tids: Vec<Option<crate::catalog::heapsim::Tid>>,
}

/// After `deferrable_shape` has checked the registered OIDs (including
/// generate_series) and ruled out callbacks, can a projection run ahead
/// of heap placement? Even a stable built-in can see the XID assigned by
/// the previous row. Leave sequence operations and such reads in order.
fn can_stage_generated(mut source: &crate::sql::plan::Plan) -> bool {
    use crate::sql::plan::Plan;
    // (The time a transaction or a statement began is the same for every row.)
    let given = |e: &Expr| pure(e, &[])
        || matches!(e, Expr::Call(f, args, _) if args.is_empty()
            && matches!(f.name, "now" | "transaction_timestamp" | "statement_timestamp"));
    while let Plan::Project { input, exprs } = source {
        if !exprs.iter().all(given) {
            return false;
        }
        source = input;
    }
    matches!(source, Plan::FunctionScan { calls, .. } if calls.iter().all(|c|
        c.func.volatility == 'i' && c.args.iter().all(|e| pure(e, &[]))))
}

/// Whether nothing but the row decides `e`, the values of `calls` given (an execution has them
/// before its first row, `TableRules::left_calls`): it can be computed ahead of the rows before it.
fn pure(e: &Expr, calls: &[crate::sql::plan::LeftCall]) -> bool {
    use DataType::*;
    let scalar = |t: &DataType| matches!(t,
        Bool | Int2 | Int4 | Int8 | Numeric(_) | Float4 | Float8 | Date | Text | Bpchar(_) | Varchar(_) | Unknown);
    let mut safe = true;
    e.walk(&mut |x| {
        safe &= match x {
            Expr::Const(..) | Expr::Col(..) | Expr::Param(..) | Expr::Relabel(..)
            | Expr::And(_) | Expr::Or(_) | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..)
            | Expr::Case { .. } | Expr::CaseTest(_) | Expr::Coalesce(..) => true,
            Expr::Cast(_, from, to, _) => scalar(from) && scalar(to),
            // Even an immutable built-in can execute user SQL through
            // a support function. Stick to pure operators and strings.
            Expr::Call(f, ..) => pure_call(f) || matches!(f.name, "md5" | "repeat") && f.volatility == 'i',
            Expr::InList(_, list, _) => list.iter().all(|(_, f)| pure_call(f)),
            Expr::Subquery(s) => calls.iter().any(|c| c.id() == Some(s.id)),
            _ => false,
        };
    });
    safe
}

fn pure_call(f: &crate::sql::func::FuncDef) -> bool {
    f.volatility == 'i'
        && f.coll.as_deref().is_none_or(|c| crate::catalog::partition::comparator_fn(c).is_none())
        && crate::sql::func::ops::pure(f.imp).is_some()
}

/// The CHECKs of the table of a `StoredInsert`, asked of each row before it is staged. A row that
/// doesn't pass, for whatever reason, isn't staged: `plain_row` says what is wrong with it.
#[derive(Default)]
struct RowTest {
    /// The columns the CHECKs read.
    need: Vec<bool>,
    /// They are prepared: with the first row that has no NULL in a NOT NULL column.
    now: Option<Option<std::rc::Rc<crate::sql::binder::ChecksNow>>>,
    /// Each as a kernel, if it is one; and all as comparisons of a stored row's values.
    kernels: Vec<Option<super::kernel::K>>,
    stored: Option<Vec<super::kernel::StoredCmps>>,
}

impl RowTest {
    #[inline]
    fn passes(&mut self, rules: &TableRules, row: &[Value], si: &StoredInsert, ctx: &ExecCtx) -> Result<bool> {
        if rules.checks.is_empty() {
            return Ok(true);
        }
        if self.now.is_none() {
            if row.iter().zip(&si.not_null).any(|(v, n)| *n && v.is_null()) {
                return Ok(false);
            }
            self.need = vec![false; rules.table.columns.len()];
            for i in rules.checks.iter().flat_map(|(_, e)| e.columns()) {
                if let Some(n) = self.need.get_mut(i) {
                    *n = true;
                }
            }
            let now = rules.asks_anew().then(|| crate::sql::binder::checks_now(rules, ctx)).transpose()?;
            let own = |i| now.as_ref().and_then(|n| n.own(i));
            self.kernels = (rules.checks.iter().enumerate()).map(|(i, (_, e))| super::kernel::compile(own(i).unwrap_or(e))).collect();
            self.stored = self.kernels.iter().map(|k| super::kernel::StoredCmps::of(k.as_ref()?)).collect();
            self.now = Some(now);
        }
        let now = self.now.as_ref().and_then(|n| n.as_ref());
        if now.is_some_and(|n| n.raising().is_some()) {
            return Ok(false);
        }
        Ok((rules.checks.iter().enumerate())
            .all(|(i, (_, e))| match self.kernels[i].as_ref().and_then(|k| k.truth(row)) {
                Some(is) => is != Some(false),
                None => !matches!(eval(now.and_then(|n| n.own(i)).unwrap_or(e), row, ctx), Ok(Value::Bool(false)) | Err(_)),
            }))
    }

    /// `passes` of a row's stored values `data` (after its header), none of them out of line.
    fn passes_stored(&mut self, rules: &TableRules, data: &[u8], si: &StoredInsert, ctx: &ExecCtx) -> Result<bool> {
        if rules.checks.is_empty() {
            return Ok(true);
        }
        // (A NULL doesn't pass a comparison, though it passes a CHECK: decoded.)
        if self.stored.as_ref().is_some_and(|all| all.iter().all(|c| c.passes(data) == Some(true))) {
            return Ok(true);
        }
        // (The first row's NOT NULL columns are looked at too.)
        let row = if self.now.is_none() {
            crate::storage::row::decode_row(data)?
        } else {
            crate::storage::row::decode_row_need(data, &self.need)?
        };
        // (Stored before a column was added: decoded with its default.)
        if row.len() < si.types.len() {
            return Ok(false);
        }
        self.passes(rules, &row, si, ctx)
    }
}

/// Rows an INSERT … SELECT stages before it puts them in (`Staged`).
const STAGED_ROWS: usize = 256;

impl InsertNode {
    pub fn new(plan: super::planref::PlanRef<InsertPlan>, ctx: &ExecCtx) -> Result<Self> {
        Self::start(plan, ctx, None, |p, ctx| super::nodes::open(&p.source, ctx))
    }

    /// `new`, its source made by `source` where `new` opens it (`Node::restart`'s, its
    /// source restarted, with `deferrable_shape`'s answer when the run before asked it).
    fn start(
        plan: super::planref::PlanRef<InsertPlan>,
        ctx: &ExecCtx,
        mut shape: Option<bool>,
        source: impl FnOnce(&InsertPlan, &ExecCtx) -> Result<BoxNode>,
    ) -> Result<Self> {
        // (ExecutorStart: es_output_cid, which the next command moves past.)
        ctx.txn.borrow_mut().output_cid();
        let rules = &plan.rules;
        if let Some(e) = ctx.with_catalog(|cat| cat.fdw_modify_error(&rules.table, "insert into")) {
            return Err(e);
        }
        if !rules.view
            && plan.on_conflict.as_ref().is_some_and(|oc| {
                matches!(oc.action, crate::sql::plan::ConflictAction::Update { .. })
            })
        {
            check_replica_identity(&rules.table, crate::catalog::pubsub::RiCmd::Update, ctx)?;
        }
        let conflict_cols = Self::conflict_cols(&plan);
        for &e in Self::events(&plan) {
            trigger::statement(&rules.triggers, &rules.table, true, e, &conflict_cols, ctx)?;
        }
        super::sizing::opens(rules.table.oid, ctx)?;
        let source = source(&plan, ctx)?;
        let last_table = plan.rules.table.oid;
        let copied = plan.copy.as_ref().filter(|_| !rules.view && rules.table.partkey.is_none());
        let simple = plan.on_conflict.is_none()
            && plan.returning.is_empty()
            // BEFORE STATEMENT has run. AFTER events (including WHEN
            // tests) run in trigger::finish, after closing the sink.
            && !trigger::any(&rules.triggers, true, true, tt::INSERT, ctx)
            && rules.rls_checks.is_empty()
            && rules.view_checks.is_empty()
            && rules.part_check.is_none()
            && rules.table.foreign.is_none()
            && !super::others::barred(&rules.table, ctx)
            && rules.generated.iter().all(Option::is_none);
        let multi = copied.is_some_and(|c| c.multi);
        if multi {
            crate::repl::log::multi_insert(ctx);
        }
        let select = plan.copy.is_none() && !at_most_one_row(&plan.source);
        let unique = rules.indexes.iter().any(checks_rows);
        // Keep single-row INSERTs with unique checks on the ordinary
        // path without walking their expressions.
        let deferrable = simple
            && (multi || select || plan.copy.is_none() && !unique)
            && *shape.get_or_insert_with(|| deferrable_shape(&plan))
            && (!rules.asks_anew() || crate::sql::binder::checks_as_planned(rules, ctx));
        // What it asks of its rows' CHECKs is what the plan has, whatever
        // another session makes of their functions before the first row.
        if deferrable && rules.asks_anew() {
            ctx.checks_planned.borrow_mut().insert(rules.table.oid);
        }
        // Only the outer load's keys may enter an initially empty unique
        // index while FreshUnique answers checks in place of reading it.
        // (Nor what a CHECK's constant calls put in before the first row.)
        let fresh = if deferrable && unique && !rules.asks_anew() {
            let fresh = FreshUnique::start(rules, ctx)?;
            if select {
                SELECT_FRESH.fetch_add(fresh.is_some() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            fresh
        } else {
            None
        };
        let plain = simple && (deferrable || multi && rules.triggers.is_empty())
            && rules.indexes.iter().enumerate().all(|(i, b)| !checks_rows(b) || fresh.as_ref().is_some_and(|f| f.prefixes[i].is_some()));
        // COPY holds its rows until their multi-insert batch has TIDs.
        // INSERT … SELECT stores each row with its TID as it goes.
        let bulk = (multi || select) && deferrable && plain && rules.table.has_rowid() && !ctx.txn.borrow().sink_open();
        let sink = bulk.then_some(false);
        let copy_load = match copied {
            Some(c) => Some(super::sizing::CopyLoad::start(&rules.table, c.multi, c.freeze, bulk, ctx)),
            None if select && deferrable => Some(super::sizing::CopyLoad::deferred_inserts(&rules.table, ctx)),
            _ => None,
        };
        if copy_load.as_ref().is_some_and(|l| l.held()) {
            ctx.txn.borrow_mut().hold_rows(rules.table.oid);
        }
        // Such a COPY into a table this transaction emptied (TRUNCATE, then COPY, as pgbench
        // -i and COPY FREEZE do) measures its rows as they go in: VACUUM finds them as it
        // left them without reading them (`txn::unchanged`).
        if bulk && rules.triggers.is_empty() && ctx.txn.borrow().table_emptied(rules.table.oid)? {
            let t = &rules.table;
            let types = t.columns.iter().map(|c| c.ty.clone()).collect();
            let virt = t.columns.iter().map(|c| c.virtual_gen).collect();
            ctx.txn.borrow_mut().start_load(t.oid, types, virt);
        }
        let sink_after = if bulk && select && large_insert_source(&plan.source) { 0 } else { SINK_AFTER };
        Ok(InsertNode {
            reuse_single: simple && plan.copy.is_none() && !select && plan.route.is_none() && !rules.view && rules.triggers.is_empty(),
            queue_after: plain && trigger::wants_after(&rules.triggers, tt::INSERT, ctx),
            plan,
            source,
            done: false,
            touched: HashSet::new(),
            after: Vec::new(),
            routed_after: Vec::new(),
            last_table,
            copy_line: (0, Default::default()),
            copy_taken: Default::default(),
            copy_buf: (0, 0),
            copy_err: None,
            copy_load,
            sink,
            sink_after,
            virtual_slot: false,
            queue_mark: None,
            retry: None,
            plain,
            plain_counts: Default::default(),
            held_counts: Default::default(),
            copy_stored: None,
            copy_test: RowTest::default(),
            copy_staged: Staged::default(),
            source_done: false,
            heap_scratch: None,
            fresh,
            shape,
        })
    }

    /// Statement-level events: INSERT, plus UPDATE for ON CONFLICT DO UPDATE.
    fn events(plan: &InsertPlan) -> &'static [u16] {
        if matches!(
            plan.on_conflict.as_ref().map(|o| &o.action),
            Some(ConflictAction::Update { .. })
        ) {
            &[tt::INSERT, tt::UPDATE]
        } else {
            &[tt::INSERT]
        }
    }

    fn conflict_cols(plan: &InsertPlan) -> Vec<usize> {
        match plan.on_conflict.as_ref().map(|o| &o.action) {
            Some(ConflictAction::Update { sets, .. }) => sets.iter().map(|(c, _)| *c).collect(),
            _ => Vec::new(),
        }
    }

    /// Insert one source row. Returns the final row (for RETURNING) with its key and the
    /// existing row ON CONFLICT updated, or None if skipped.
    fn insert(&mut self, src: Row, ctx: &ExecCtx) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        // (Only ON CONFLICT DO UPDATE retries, needing the row again.)
        if self.plan.on_conflict.is_none() {
            return self.insert_once(src, None, ctx);
        }
        // ON CONFLICT DO UPDATE found its row changed while it waited for it: start over at
        // the unique checks (its BEFORE ROW triggers don't fire again).
        let mut resume = None;
        loop {
            match self.insert_once(src.clone(), resume.take(), ctx) {
                Err(e) if e.code == RETRY_INSERT => resume = self.retry.take(),
                r => return r,
            }
        }
    }

    fn insert_once(
        &mut self,
        src: Row,
        resume: Option<(Option<usize>, Prepared)>,
        ctx: &ExecCtx,
    ) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        let rules = &self.plan.rules;
        if let Some(routing) = self.plan.route.clone() {
            // (A foreign partition can't give its rows to the transition tables.)
            let _capture = crate::ext::postgres_fdw::modify::routed_capture(trigger::has_transition(&self.plan.rules.triggers, tt::INSERT));
            // (What foreign partitions return for the RETURNING list and the check options.)
            let _routed_back = if self.plan.returning.is_empty() && rules.view_checks.is_empty() {
                None
            } else {
                let exprs: Vec<&Expr> = self.plan.returning.iter().chain(rules.view_checks.iter().map(|(_, e)| e)).collect();
                let b = crate::ext::postgres_fdw::modify::Back::of(&rules.table, &[], tt::INSERT, &exprs, None);
                crate::ext::postgres_fdw::modify::routed_back(&rules.table, b)
            };
            let r = match resume {
                Some((Some(leaf), p)) => resume_routed(
                    &routing,
                    leaf,
                    p,
                    self.plan.on_conflict.as_ref(),
                    &mut self.routed_after,
                    ctx,
                )?,
                _ => {
                    let row = new_row(rules, &self.plan.target, src, ctx)?;
                    insert_routed_oc(
                        &routing,
                        RowRls::of(&rules.rls_checks),
                        row,
                        self.plan.on_conflict.as_ref(),
                        &mut self.routed_after,
                        ctx,
                    )?
                }
            };
            return match r {
                Routed::Skipped => Ok(None),
                Routed::Stored(leaf, row, key) => {
                    self.last_table = leaf_of(&routing, leaf, ctx).rules.table.oid;
                    self.virtual_slot = same_layout(&leaf_of(&routing, leaf, ctx));
                    // The views written through check the row as the root's.
                    check_view_options(&self.plan.rules, &row, (self.last_table, &key), ctx)?;
                    if trigger::has_transition(&self.plan.rules.triggers, tt::INSERT) {
                        self.after.push(AfterRow {
                            event: tt::INSERT | trigger::CAPTURE,
                            new: Some(row.clone()),
                            ..Default::default()
                        });
                    }
                    Ok(Some((row, key, None)))
                }
                Routed::Conflict(leaf, row, c) => {
                    self.last_table = leaf_of(&routing, leaf, ctx).rules.table.oid;
                    Ok(self
                        .on_conflict(c, row, Some((&routing, leaf)), ctx)?
                        .map(|(r, k, o)| (r, k, Some(o))))
                }
            };
        }
        // (A postgres_fdw table's rows come back as the remote server stored them, for
        // RETURNING, the views' check options and AFTER ROW triggers.)
        let _back = rules.table.foreign.is_some().then(|| {
            let n = rules.table.columns.len();
            crate::ext::postgres_fdw::modify::with_back(crate::ext::postgres_fdw::modify::Back::of(
                &rules.table,
                &crate::ext::postgres_fdw::modify::tgtypes(&rules.triggers),
                tt::INSERT,
                &self.plan.returning.iter().chain(rules.view_checks.iter().map(|(_, e)| e)).collect::<Vec<_>>(),
                self.plan.sys.then_some(n),
            ))
        });
        let r = match resume {
            Some((None, p)) => insert_prepared(
                rules,
                p,
                self.plan.on_conflict.as_ref(),
                &mut self.after,
                ctx,
            )?,
            _ => insert_new_given(
                rules,
                &self.plan.target,
                src,
                RowRls::of(&rules.rls_checks),
                self.plan.on_conflict.as_ref(),
                Given::of(&self.plan),
                &mut self.after,
                ctx,
            )?,
        };
        match r {
            Inserted::Skipped => Ok(None),
            Inserted::Stored(row, key) => Ok(Some((row, key, None))),
            Inserted::Conflict(row, c) => Ok(self
                .on_conflict(c, row, None, ctx)?
                .map(|(r, k, o)| (r, k, Some(o)))),
        }
    }

    /// Insert a COPY FROM row under its line's context. Buffered rows reach their indexes
    /// after the line is gone, so a unique violation names only the line number.
    fn insert_copied(&mut self, src: Copied, ctx: &ExecCtx) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        // (What the row needs of the plan's COPY, so the plan isn't held across the insert.)
        let (multi, binary) = match &self.plan.copy {
            Some(c) => (c.multi, c.binary),
            None => return Ok(None),
        };
        // (The sink opens once the rows stored are left alone until the load ends; its writes
        // go to runs once the table is past the model's size, or when its rows are held and
        // so stored with their TIDs: nothing stamps them then. A held load's from its first
        // row: its runs then hold all its keys, a run a table or index, none overlapping
        // another (`txn::sink`); a small load's go to the buffer as it closes.)
        self.copy_sink(ctx.processed.get().is_multiple_of(1024), ctx);
        let (line, raw) = std::mem::take(&mut self.copy_line);
        let raw_len = raw.len();
        let frames = &ctx.sess.frames;
        // (A stored row its `StoredInsert` takes runs nothing that stacks a context of its own
        // (no default, domain, trigger or index): its line's frame is pushed only for an error
        // of it, and for a row it won't take, which goes in decoded.)
        let mut raw = Some(raw);
        let n = {
            let mut f = frames.borrow_mut();
            f.push(Self::copy_frame(&self.plan, line, raw.take(), binary));
            f.len() - 1
        };
        let mut at_flush = false;
        // (A plain row's unique violation leaves a dead tuple counted as the general path's.)
        let hold = multi && (!self.plain || self.fresh.is_some());
        if hold {
            super::pgstat::hold_inserts(ctx);
        }
        let r = match src {
            Copied::Stored(_) => unreachable!("they go in by `insert_stored_lines`"),
            Copied::Values(src) if self.plain => self.insert_plain(src, ctx),
            Copied::Values(src) => self.insert(src, ctx),
        };
        if hold {
            let mut h = self.held_counts.borrow_mut();
            for (rel, n) in super::pgstat::take_held(ctx) {
                match h.iter_mut().find(|e| e.0 == rel) {
                    Some(e) => e.1 += n,
                    None => h.push((rel, n)),
                }
            }
        }
        let r = r.map_err(|e| {
            // (And an index entry too big, `rowsize`: its index insertion is the flush's too.)
            if multi
                && !e.stacked
                && (e.code == code::UNIQUE_VIOLATION || e.code == code::EXCLUSION_VIOLATION || e.code == code::PROGRAM_LIMIT_EXCEEDED)
            {
                at_flush = true;
                if let Frame::Copy { raw, .. } = &mut frames.borrow_mut()[n] {
                    *raw = None;
                }
            }
            e.in_frames(&frames.borrow())
        });
        frames.borrow_mut().truncate(n);
        // (A unique or exclusion violation waits for the buffer's flush; the rows after it go
        // in as before, the statement failing anyway.)
        let r = match r {
            Err(e) if at_flush => {
                self.copy_err.get_or_insert(e);
                if let Some(l) = &self.copy_load {
                    l.clashed();
                }
                Ok(None)
            }
            r => r,
        };
        self.copied_row_done(raw_len, r, ctx)
    }

    /// The CONTEXT frame of a COPY's line (`line`, its text `raw` unless the COPY is binary).
    fn copy_frame(plan: &InsertPlan, line: usize, raw: Option<crate::sql::plan::CopyRaw>, binary: bool) -> Frame {
        let table = plan.copy.as_ref().map_or_else(|| "".into(), |c| c.table.clone());
        Frame::Copy { table, line, raw: raw.filter(|_| !binary) }
    }

    /// A COPY row's insert done (`r`; `raw_len`: its line's length): its multi-insert
    /// buffer's counts, and its flush.
    fn copied_row_done(
        &mut self,
        raw_len: usize,
        r: Result<Option<(Row, Vec<u8>, Option<Row>)>>,
        ctx: &ExecCtx,
    ) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        match r {
            Ok(_) => self.copied_rows_done(1, raw_len, ctx)?,
            Err(_) => {
                // (The row's own error is the statement's.)
                if let Some(l) = &self.copy_load {
                    let _ = l.row_done(raw_len, ctx);
                }
            }
        }
        r
    }

    /// `rows` rows of a COPY in, their lines `bytes` long: they fill its buffer at most.
    fn copied_rows_done(&mut self, rows: usize, bytes: usize, ctx: &ExecCtx) -> Result<()> {
        if let Some(l) = &self.copy_load
            && l.row_done(bytes, ctx)?
        {
            // (The next rows are the next multi-insert's.)
            crate::repl::log::multi_insert(ctx);
        }
        if self.plan.copy.as_ref().is_some_and(|c| c.multi) {
            self.copy_buf = (self.copy_buf.0 + rows, self.copy_buf.1 + bytes);
            if self.copy_buf.0 >= super::sizing::COPY_TUPLES || self.copy_buf.1 >= super::sizing::COPY_BYTES {
                self.copy_buf = (0, 0);
                // (heap_multi_insert counts the buffer's rows as it is flushed.)
                self.flush_plain_counts(ctx);
                if let Some(e) = self.copy_err.take() {
                    if let Some(l) = &self.copy_load {
                        l.flush_failed(ctx);
                    }
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    fn open_select_sink(sink: &mut Option<bool>, ctx: &ExecCtx) {
        let mut txn = ctx.txn.borrow_mut();
        *sink = txn.open_sink().then_some(true);
        if sink.is_some() {
            txn.sink_runs_ok();
        }
    }

    /// `plain_row` of this insert's row.
    fn insert_plain(&mut self, src: Row, ctx: &ExecCtx) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        let open = self.sink == Some(false) && self.plan.copy.is_none() && ctx.processed.get() >= self.sink_after;
        let scratch = (self.sink == Some(true) && self.plan.copy.is_none() && !self.queue_after).then(|| {
            self.heap_scratch.get_or_insert_with(|| Box::new(HeapScratch {
                key: index_prefix(self.plan.rules.table.oid, 0),
                bytes: Vec::new(),
            })).as_mut()
        });
        Self::plain_row(&self.plan, &self.plain_counts, self.fresh.as_mut(), scratch, src, open.then_some(&mut self.sink), ctx)
    }

    /// The sink of a COPY: opened once its rows may go to it; `ask`: whether they may go to runs by now.
    fn copy_sink(&mut self, ask: bool, ctx: &ExecCtx) {
        match self.sink {
            Some(false) if self.copy_load.as_ref().is_some_and(|l| l.rows_wait()) => {
                let mut txn = ctx.txn.borrow_mut();
                self.sink = txn.open_sink().then_some(true);
                if self.sink.is_some() && self.copy_load.as_ref().is_some_and(|l| l.held()) {
                    txn.sink_runs_ok();
                }
            }
            Some(true) if ask && super::sizing::is_estimated(self.plan.rules.table.oid, &ctx.sess.db) => {
                ctx.txn.borrow_mut().sink_runs_ok();
            }
            _ => {}
        }
    }

    /// A plain COPY's rows as stored (`CopyRow::Stored`), the first of line `line`: those its
    /// `StoredInsert` takes staged and put in together, up to where its multi-insert buffer is
    /// full; any other decoded, and inserted as its values would be (`insert_copied`).
    #[inline(never)]
    fn insert_stored_lines(&mut self, lines: &crate::sql::plan::StoredLines, line: usize, ctx: &ExecCtx) -> Result<()> {
        let n = lines.rows.len();
        let mut staged = std::mem::take(&mut self.copy_staged);
        let mut i = 0;
        while i < n {
            ctx.check().inspect_err(|_| self.counts_on_error(ctx))?;
            self.copy_sink(true, ctx);
            let from = i;
            let mut bytes = 0;
            if self.plain && self.copy_stored.get_or_insert_with(|| StoredInsert::of_copy(&self.plan, ctx)).is_some() {
                let InsertNode { plan, plain_counts, copy_stored, copy_test, copy_buf, .. } = &mut *self;
                let si = copy_stored.as_ref().and_then(Option::as_ref).expect("asked for");
                let room = STAGED_ROWS.min(super::sizing::COPY_TUPLES - copy_buf.0);
                let r = (|| {
                    while i < n && i - from < room && copy_buf.1 + bytes < super::sizing::COPY_BYTES {
                        let data = lines.row(i);
                        if !copy_test.passes_stored(&plan.rules, data, si, ctx)? || !si.stage_data(&plan.rules.table, data, &mut staged, ctx)? {
                            break;
                        }
                        bytes += lines.raw_len(i);
                        i += 1;
                    }
                    si.flush(plan, &mut staged, plain_counts, ctx)
                })();
                if let Err(e) = r {
                    let mut f = ctx.sess.frames.borrow_mut();
                    f.push(Self::copy_frame(&self.plan, line + i, (i < n).then(|| lines.raw(i)), false));
                    let e = e.in_frames(&f);
                    f.pop();
                    drop(f);
                    self.counts_on_error(ctx);
                    return Err(e);
                }
            }
            if i > from {
                STORED_COPY_ROWS.with(|c| c.set(c.get() + (i - from) as u64));
                ctx.processed.set(ctx.processed.get() + (i - from) as u64);
                self.copied_rows_done(i - from, bytes, ctx).inspect_err(|_| self.counts_on_error(ctx))?;
                continue;
            }
            self.copy_line = (line + i, lines.raw(i));
            let row = Copied::Values(crate::storage::row::decode_row(lines.row(i))?);
            if self.insert_copied(row, ctx).inspect_err(|_| self.counts_on_error(ctx))?.is_some() {
                ctx.processed.set(ctx.processed.get() + 1);
            }
            i += 1;
        }
        self.copy_staged = staged;
        Ok(())
    }

    /// A plain INSERT … SELECT's rows from its source as stored (`StoredInsert`), each one
    /// that can't go in as stored inserted decoded (`plain_row`), as the rows `next` reads
    /// one by one would go in: the source is then done (`source_done`).
    // Keep staging and projected tuple sizing out of the indexed INSERT loop in `next`.
    #[inline(never)]
    fn insert_each_stored(&mut self, si: &StoredInsert, ctx: &ExecCtx) -> Result<()> {
        let InsertNode { plan, source, plain_counts, sink, sink_after, source_done, .. } = self;
        let (plan, plain_counts): (&InsertPlan, &std::cell::Cell<i64>) = (plan, plain_counts);
        let generated = self.shape == Some(true) && can_stage_generated(&plan.source);
        // (Rows staged go in before anything else does: a decoded row, the sink opening, the
        // source's end or error.)
        let mut staged = Staged::default();
        let mut test = RowTest::default();
        let mut each = |s: super::Stored<'_>| -> Result<bool> {
            // (Its values as stored, if none is out of line.)
            let data = match s {
                super::Stored::Bytes(b) if !crate::storage::toast::has_external(b) => Some(super::scan::row_data(b)?),
                _ => None,
            };
            let passes = match &s {
                super::Stored::Bytes(_) => match data {
                    Some(data) => test.passes_stored(&plan.rules, data, si, ctx)?,
                    None => false,
                },
                super::Stored::Row(r) => test.passes(&plan.rules, r, si, ctx)?,
                super::Stored::Cols(..) => false,
            };
            // Opening the sink assigns the XID, which no constraint of the
            // first row has seen: StoredInsert accepts only complete rows
            // without defaults to evaluate or domains.
            if passes && *sink == Some(false) && ctx.processed.get() >= *sink_after {
                si.flush(plan, &mut staged, plain_counts, ctx)?;
                Self::open_select_sink(sink, ctx);
            }
            match s {
                super::Stored::Bytes(_) => {
                    let Some(data) = data.filter(|_| passes) else { return Ok(false) };
                    if !si.stage_data(&plan.rules.table, data, &mut staged, ctx)? {
                        return Ok(false);
                    }
                }
                super::Stored::Row(ref r) if passes && generated && si.stage_values(&plan.rules.table, r, &mut staged, ctx)? => {}
                super::Stored::Cols(..) => return Ok(false),
                super::Stored::Row(r) => {
                    si.flush(plan, &mut staged, plain_counts, ctx)?;
                    Self::plain_row(plan, plain_counts, None, None, r, None, ctx)?;
                }
            }
            if staged.rows.len() >= STAGED_ROWS {
                si.flush(plan, &mut staged, plain_counts, ctx)?;
            }
            ctx.processed.set(ctx.processed.get() + 1);
            Ok(true)
        };
        let done = if generated {
            // Keep the pending prefix even when evaluation of the next row fails.
            // Its dead tuples and pg_stat counts must survive the statement error.
            (|| loop {
                ctx.check()?;
                let Some(row) = source.next(ctx)? else { return Ok(Some(())) };
                each(super::Stored::Row(row))?;
            })()
        } else {
            source.each_stored(&mut each, ctx)
        };
        drop(each);
        let flushed = si.flush(plan, &mut staged, plain_counts, ctx);
        *source_done = done?.is_some();
        flushed
    }

    /// A plain COPY's or INSERT … SELECT's row (`plain`): what `insert_new` does for a table without
    /// BEFORE ROW triggers, RLS, generated columns, partitions, foreign storage, view checks or unique /
    /// exclusion indexes (but those `fresh` checks, a COPY's), in the same order (defaults,
    /// domains, NOT NULL and CHECK, the row id, SSI, the index values and unique checks, the
    /// model, the write, the entries), without the general
    /// path's per-row checks. A COPY's pg_stat counts go in as its multi-insert buffer is
    /// flushed (CopyMultiInsertBufferFlush's heap_multi_insert): a row failing its
    /// constraints drops the buffer's rows before it uncounted. (A temporary table's I/O
    /// counts follow its model row by row.)
    fn plain_row(
        plan: &InsertPlan,
        plain_counts: &std::cell::Cell<i64>,
        mut prepared: Option<&mut FreshUnique>,
        mut scratch: Option<&mut HeapScratch>,
        src: Row,
        open: Option<&mut Option<bool>>,
        ctx: &ExecCtx,
    ) -> Result<Option<(Row, Vec<u8>, Option<Row>)>> {
        let rules = &plan.rules;
        let t = &rules.table;
        // (A COPY row's defaults and constraints fail it before it is buffered, as
        // ExecConstraints does in CopyFrom: the buffer's rows before it never go in.)
        let (row, checked) = new_row_checked(rules, &plan.target, src, Given::of(plan), ctx)?;
        check_row_except(rules, RowRls::of(&[]), &row, if checked { &plan.target } else { &[] }, ctx)?;
        refuse_unbuilt(rules, None, &row, ctx)?;
        // Opening the sink assigns the XID. Defaults and CHECKs on the
        // first row can still see an unassigned XID until the write.
        if let Some(sink) = open {
            Self::open_select_sink(sink, ctx);
        }
        let rowid = if t.has_rowid() {
            Some(ctx.sess.db.nextval_by_one(t.oid, || crate::session::ddl::rowid_sequence(t))?)
        } else {
            None
        };
        let dkey = if let Some(buf) = scratch.as_deref_mut() {
            let mut k = std::mem::take(&mut buf.key);
            k.truncate(8);
            crate::storage::keys::put_int_key(&mut k, rowid.unwrap());
            debug_assert_eq!(k, data_key(t, &row, rowid));
            k
        } else {
            data_key(t, &row, rowid)
        };
        let p = Prepared { row, dkey };
        ssi_insert(t, &rules.indexes, &p.dkey, &p.row, ctx)?;
        let entries = if rules.indexes.is_empty() {
            None
        } else {
            Some(index_entries_checked(rules, &p, None, None, prepared.as_deref_mut(), ctx)?)
        };
        let Prepared { row, dkey } = p;
        let vals = entries.as_ref().map_or(&[][..], |v| v.vals.as_slice());
        let tid = super::sizing::inserted_with(t, &rules.indexes, &dkey, &row, Some(vals), ctx)?;
        if !t.temporary && (plan.copy.is_some() || rules.checks.is_empty()) {
            plain_counts.set(plain_counts.get() + 1);
        } else {
            super::pgstat::count_insert(ctx, t.oid, 1);
            super::pgstat::io_insert(ctx, t, 1, "normal");
        }
        let xid = ctx.txn.borrow_mut().cur_xid();
        let fresh = t.has_rowid();
        // AFTER events (including foreign keys) and index entries need the key.
        let mut kept = if let Some(buf) = scratch.as_deref_mut() {
            super::toast::put_buffered_row(t, &dkey, &row, xid, tid, &mut buf.bytes, &mut ctx.txn.borrow_mut())?;
            dkey
        } else {
            let kept = if rules.indexes.is_empty() && rules.triggers.is_empty() { Vec::new() } else { dkey.clone() };
            if fresh {
                super::toast::put_new_row(t, dkey, &row, xid, tid, &mut ctx.txn.borrow_mut())?;
            } else {
                super::toast::put_row(t, dkey, &row, xid, tid, &mut ctx.txn.borrow_mut())?;
            }
            kept
        };
        crate::repl::log::insert(t, &row, ctx)?;
        if !vals.is_empty() {
            put_index_entries_with(t, &rules.indexes, vals, &row, &kept, fresh, prepared, ctx)?;
        }
        if let Some(buf) = scratch {
            buf.key = std::mem::take(&mut kept);
        }
        Ok(Some((row, kept, None)))
    }

    /// The pg_stat counts of a plain COPY's rows since the last flush (`insert_plain`), as
    /// `store_inserted` counts each: before the statement returns, raises or reads its next
    /// batch.
    fn flush_plain_counts(&self, ctx: &ExecCtx) {
        let n = self.plain_counts.take();
        if n > 0 {
            super::pgstat::count_insert(ctx, self.plan.rules.table.oid, n);
            super::pgstat::io_insert(ctx, &self.plan.rules.table, n, "normal");
        }
        super::pgstat::count_held(ctx, self.held_counts.take());
    }

    /// The counts of rows not counted yet as an error leaves: an INSERT … SELECT's rows went
    /// in one by one (counted), a multi-insert COPY's buffer is lost before its flush
    /// (CopyMultiInsertBufferFlush never runs: dropped). A unique violation the flush finds
    /// (`copy_err`) is raised after the flush's counts.
    fn counts_on_error(&self, ctx: &ExecCtx) {
        if self.plan.copy.as_ref().is_some_and(|c| c.multi) {
            self.plain_counts.set(0);
            self.held_counts.take();
        } else {
            self.flush_plain_counts(ctx);
        }
    }

    /// ON CONFLICT for a row colliding in the target, or in a leaf partition (`leaf`) when
    /// the target is partitioned: the action's expressions are over the target's columns.
    fn on_conflict(
        &mut self,
        c: Conflict,
        excluded: Row,
        leaf: Option<(&PartRouting, usize)>,
        ctx: &ExecCtx,
    ) -> Result<Option<(Row, Vec<u8>, Row)>> {
        let l = leaf.map(|(r, i)| leaf_of(r, i, ctx));
        let l = l.as_deref();
        let rules = l.map_or(&self.plan.rules, |l| &l.rules);
        let t = &rules.table;
        let oc = self.plan.on_conflict.as_ref().unwrap();
        match &oc.action {
            // ExecCheckTIDVisible: a snapshot transaction can't skip a row its snapshot
            // doesn't see.
            ConflictAction::Nothing => {
                let txn = ctx.txn.borrow();
                if txn.isolation.txn_snapshot()
                    && !self.touched.contains(&c.existing)
                    && txn.changed_since_snapshot(&c.existing)?
                {
                    return Err(Error::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
                Ok(None)
            }
            ConflictAction::Update {
                sets,
                filter,
                rls_existing,
                rls_new,
            } => {
                // (A row this command inserted or updated is invisible to its snapshot.)
                if self.touched.contains(&c.existing)
                    || self_modified(&c.existing, ctx) != SelfModified::No
                {
                    return Err(Error::new(code::CARDINALITY_VIOLATION, "ON CONFLICT DO UPDATE command cannot affect row a second time")
                        .hint("Ensure that no rows proposed for insertion within the same command have duplicate constrained values."));
                }
                let name = t.name.clone();
                // ExecUpdateLockMode: FOR UPDATE when the SET names a key column, or one is generated.
                // (`sets` are the named table's columns.)
                let keys = crate::exec::scan::key_columns(&self.plan.rules.table, &ctx.catalog());
                let set = updated_cols(&self.plan.rules, sets);
                let mode = if set.iter().any(|c| keys.contains(c)) {
                    RowLockMode::Update
                } else {
                    RowLockMode::NoKeyUpdate
                };
                // The version the conflict was found with: changed or gone once the lock is
                // ours (TM_Updated / TM_Deleted), the insertion starts over in READ
                // COMMITTED; a snapshot transaction fails.
                let found = ctx.txn.borrow().get_latest(&c.existing)?.map(|(ts, _)| ts);
                let xact_ctx = super::scan::xltw_context(Xltw::Lock, &name, &c.existing, ctx);
                ctx.txn.borrow_mut().lock_row(
                    t.oid,
                    &c.existing,
                    mode,
                    WaitPolicy::Block,
                    &|| name.clone(),
                    &xact_ctx,
                )?;
                let latest = ctx.txn.borrow().get_latest(&c.existing)?;
                if let Some((_, Some(_))) = &latest {
                    super::sizing::row_locked(t, &c.existing, mode, ctx)?;
                }
                let snapshot = ctx.txn.borrow().isolation.txn_snapshot();
                let Some((ts, Some(bytes))) = latest else {
                    if snapshot {
                        return Err(Error::new(
                            code::SERIALIZATION_FAILURE,
                            "could not serialize access due to concurrent delete",
                        ));
                    }
                    self.retry = Some((leaf.map(|(_, i)| i), c.prepared.clone()));
                    return Err(Error::new(RETRY_INSERT, "retry"));
                };
                if Some(ts) != found {
                    if snapshot {
                        return Err(Error::new(
                            code::SERIALIZATION_FAILURE,
                            "could not serialize access due to concurrent update",
                        ));
                    }
                    self.retry = Some((leaf.map(|(_, i)| i), c.prepared.clone()));
                    return Err(Error::new(RETRY_INSERT, "retry"));
                }
                // ExecCheckTupleVisible.
                if snapshot && ctx.txn.borrow().changed_since_snapshot(&c.existing)? {
                    return Err(Error::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
                let existing = decode_table_row(t, &bytes)?;
                // Over the target's columns.
                let existing_t = l.map_or_else(|| existing.clone(), |l| from_leaf(l, &existing));
                let mut combined = existing_t.clone();
                combined.extend(excluded);
                // The existing row's system columns: after EXCLUDED's columns for the action's
                // expressions, and RETURNING old's below (the version this replaces).
                let sys = if self.plan.sys {
                    let xid = ctx.txn.borrow_mut().cur_xid();
                    let mut sys = super::scan::sys_values(
                        &c.existing,
                        super::scan::row_xmin(&bytes)?,
                        xid,
                        t.oid,
                    );
                    if let Some((b, o)) = super::scan::stored_tid(&bytes) {
                        sys[0] = Value::Tid(b, o);
                    }
                    combined.extend(sys.iter().cloned());
                    Some(sys)
                } else {
                    None
                };
                if let Some(f) = filter
                    && !eval_bool(f, &combined, ctx)?
                {
                    return Ok(None);
                }
                if !rls_existing.is_empty() {
                    // (With the system columns it has.)
                    let there = super::scan::version_sys(t.oid, &c.existing, &bytes, ctx)?;
                    let there: Row = existing_t.iter().cloned().chain(there).collect();
                    check_rls(rls_existing, &there, t, ctx)?;
                }
                let mut new_t = existing_t.clone();
                let mut old_t = existing_t;
                if let Some(sys) = sys {
                    old_t.extend(sys);
                }
                assign(&mut new_t, sets, &combined, ctx)?;
                let mut new = match l {
                    Some(l) => {
                        let mut r = existing.clone();
                        for (v, m) in new_t.into_iter().zip(&l.map) {
                            if let Some(j) = m {
                                r[*j] = v;
                            }
                        }
                        r
                    }
                    None => new_t,
                };
                if trigger::any(&rules.triggers, true, true, tt::UPDATE, ctx) {
                    let cols: Vec<usize> = sets.iter().map(|(c, _)| *c).collect();
                    match trigger::before_row(
                        &rules.triggers,
                        t,
                        tt::UPDATE,
                        Some(&existing),
                        new,
                        &cols,
                        ctx,
                    )? {
                        Some(r) => new = r,
                        None => return Ok(None),
                    }
                }
                // Changed while the new values were computed (by a data-modifying CTE they
                // read, or a trigger): the statement's own change stands.
                match self_modified(&c.existing, ctx) {
                    SelfModified::No => {}
                    SelfModified::ByThis => return Ok(None),
                    SelfModified::ByLater => return Err(triggered_change("updated")),
                }
                let stored = match l {
                    Some(l) => {
                        // The row must stay in its partition.
                        let mut g = new.clone();
                        for (i, e) in rules.generated.iter().enumerate() {
                            if let Some(e) = e {
                                g[i] = eval(e, &g, ctx)?;
                            }
                        }
                        let fits = match &l.check {
                            Some(levels) => {
                                crate::sql::binder::partition::check_levels(levels, &mut |key| {
                                    key.iter().map(|e| eval(e, &g, ctx)).collect()
                                })?
                            }
                            None => true,
                        };
                        if !fits {
                            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "invalid ON UPDATE specification")
                                .detail("The result tuple would appear in a different partition than the original tuple."));
                        }
                        check_rls(rls_new, &from_leaf(l, &g), t, ctx)?;
                        let stored = update_row_rls(rules, &[], &c.existing, &existing, new, ctx)?;
                        // (The views written through check the row as the root's.)
                        if !self.plan.rules.view_checks.is_empty() {
                            check_view_options(&self.plan.rules, &from_leaf(l, &stored), (t.oid, &stored_key(t, &stored, &c.existing)), ctx)?;
                        }
                        stored
                    }
                    None => update_row_rls(rules, rls_new, &c.existing, &existing, new, ctx)?,
                };
                if trigger::wants_after(&rules.triggers, tt::UPDATE, ctx) {
                    let ev = AfterRow {
                        event: tt::UPDATE,
                        old: Some(existing.clone()),
                        new: Some(stored.clone()),
                        key: stored_key(t, &stored, &c.existing),
                    };
                    match leaf {
                        Some((_, i)) => self.routed_after.push((i, ev)),
                        None => self.after.push(ev),
                    }
                }
                // A partition's update goes into the partitioned table's transition tables.
                if let Some(l) = l
                    && trigger::has_transition(&self.plan.rules.triggers, tt::UPDATE)
                {
                    self.after.push(AfterRow {
                        event: tt::UPDATE | trigger::CAPTURE,
                        old: Some(from_leaf(l, &existing)),
                        new: Some(from_leaf(l, &stored)),
                        ..Default::default()
                    });
                }
                let new_key = if t.storage_pkey().is_some() {
                    data_key(t, &stored, None)
                } else {
                    c.existing.clone()
                };
                self.touched.insert(new_key.clone());
                let _ = c.index;
                Ok(Some((
                    l.map_or_else(|| stored.clone(), |l| from_leaf(l, &stored)),
                    new_key,
                    old_t,
                )))
            }
        }
    }
}

impl Node for InsertNode {
    /// (A plain INSERT run to its end, into a table of its own storage: opened, its plan
    /// makes this node again, over its source.)
    fn restartable(&self, ctx: &ExecCtx) -> bool {
        self.done
            && self.plan.copy.is_none()
            && self.plan.rules.table.foreign.is_none()
            && self.source.restartable(ctx)
    }

    fn park(&mut self) {
        self.source.park();
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        // A completed single-row INSERT can keep its node even with
        // unique indexes. Their checks run per row in insert_prepared.
        // Only a multi-row source or COPY starts a bulk load or FreshUnique.
        let rules = &self.plan.rules;
        if self.reuse_single {
            debug_assert!(self.done && self.sink.is_none() && self.fresh.is_none() && self.after.is_empty());
            ctx.txn.borrow_mut().output_cid();
            trigger::statement(&[], &rules.table, true, tt::INSERT, &[], ctx)?;
            self.source.restart(ctx)?;
            self.done = false;
            self.queue_mark = None;
            self.source_done = false;
            return Ok(());
        }
        let mut source = std::mem::replace(&mut self.source, Box::new(super::Taken));
        *self = Self::start(self.plan.clone(), ctx, self.shape, |_, ctx| {
            source.restart(ctx)?;
            Ok(source)
        })?;
        Ok(())
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let _target = DmlTarget::push(self.plan.rules.table.clone(), self.plan.target.iter().copied());
        if self.done {
            return Ok(None);
        }
        if self.queue_mark.is_none() {
            self.queue_mark = Some(ctx.after_queue.borrow().len());
            // One and Values never supply stored rows.
            if self.plain && !at_most_one_row(&self.plan.source) && let Some(si) = StoredInsert::of(&self.plan, ctx) {
                self.insert_each_stored(&si, ctx).inspect_err(|_| self.counts_on_error(ctx))?;
            }
        }
        loop {
            // (Pending counts go in before anything leaves: the next batch, the end; an
            // error drops a multi-insert COPY's, `counts_on_error`.)
            if let Err(e) = ctx.check() {
                self.counts_on_error(ctx);
                return Err(e);
            }
            let next = match &self.plan.copy {
                Some(c) => match next_copied(c, &mut self.copy_taken, ctx).inspect_err(|e| {
                    if e.code != NEED_COPY_ROWS {
                        self.counts_on_error(ctx);
                    }
                })? {
                    Some((row, line)) => {
                        self.copy_line = line;
                        Some(row)
                    }
                    None => None,
                },
                None if self.source_done => None,
                None => self.source.next(ctx).inspect_err(|_| self.flush_plain_counts(ctx))?.map(Copied::Values),
            };
            let Some(src) = next else {
                self.flush_plain_counts(ctx);
                // (The last buffer's flush: its rows stay, dead, when it fails.)
                if let Some(e) = self.copy_err.take() {
                    if let Some(l) = &self.copy_load {
                        l.flush_failed(ctx);
                    }
                    return Err(e);
                }
                self.done = true;
                // (ExecPendingInserts: a batch of remote INSERTs not full yet. COPY's
                // CopyMultiInsertBufferFlush names only the relation: relname_only.)
                crate::ext::postgres_fdw::modify::flush_pending(ctx).map_err(|e| match &self.plan.copy {
                    Some(c) => {
                        let line = format!("COPY {}", c.table);
                        let ctx_lines = e.context.as_deref().map_or(line.clone(), |x| format!("{x}\n{line}"));
                        e.context(ctx_lines)
                    }
                    None => e,
                })?;
                // (Held rows go in with their last batch's TIDs, through the sink while it's
                // open.)
                if let Some(l) = self.copy_load.as_ref().filter(|l| l.held()) {
                    l.finish(ctx)?;
                    ctx.txn.borrow_mut().end_hold()?;
                }
                if self.sink == Some(true) {
                    self.sink = None;
                    let mut txn = ctx.txn.borrow_mut();
                    if super::sizing::is_estimated(self.plan.rules.table.oid, &ctx.sess.db)
                        || self.copy_load.as_ref().is_some_and(|l| l.held())
                        || self.plan.copy.is_none()
                    {
                        txn.sink_runs_ok();
                    }
                    txn.close_sink()?;
                }
                if let Some(l) = self.copy_load.take() {
                    l.finish(ctx)?;
                }
                ctx.txn.borrow_mut().finish_load();
                check_statement_rechecks(ctx)?;
                let rules = &self.plan.rules;
                // Nothing to queue or hoist. Other nodes of the same
                // statement can still have pending AFTER events.
                if self.reuse_single || (self.plain && self.plan.copy.is_none() && rules.triggers.is_empty()) {
                    debug_assert!(self.plan.route.is_none() && self.after.is_empty());
                    trigger::run_queue(ctx)?;
                    return Ok(None);
                }
                // AFTER STATEMENT: UPDATE (ON CONFLICT) before INSERT, as ExecEndPlan fires them.
                let events: &[u16] = match Self::events(&self.plan) {
                    [_, _] => &[tt::UPDATE, tt::INSERT],
                    one => one,
                };
                if let Some(c) = &self.plan.copy {
                    if let Some(p) = ctx.sess.copy_progress.borrow_mut().as_mut() {
                        p.tuples_processed = if rules.view {
                            c.feed.lock().unwrap().fed as i64
                        } else {
                            ctx.processed.get() as i64
                        };
                    }
                    let notice = c.feed.lock().unwrap().skipped_notice.clone();
                    if let Some(msg) = notice {
                        ctx.notice(crate::session::notice(msg));
                    }
                }
                let mark = self.queue_mark.unwrap_or(0);
                trigger::batch(ctx, || {
                    let before = ctx.after_queue.borrow().len();
                    if let Some(routing) = &self.plan.route {
                        finish_routed(routing, std::mem::take(&mut self.routed_after), ctx)?;
                    }
                    trigger::finish(
                        &rules.triggers,
                        &rules.table,
                        std::mem::take(&mut self.after),
                        events,
                        &Self::conflict_cols(&self.plan),
                        ctx,
                    )?;
                    trigger::hoist_row_events(ctx, mark, before);
                    Ok(())
                })?;
                return Ok(None);
            };
            let inserted = match (&self.plan.copy, src) {
                (Some(_), Copied::Stored(lines)) => {
                    let line = std::mem::take(&mut self.copy_line).0;
                    self.insert_stored_lines(&lines, line, ctx)?;
                    continue;
                }
                (Some(_), src) => self.insert_copied(src, ctx).inspect_err(|_| self.counts_on_error(ctx))?,
                (None, Copied::Stored(_)) => unreachable!("only COPY's rows come stored"),
                (None, Copied::Values(src)) => {
                    let r = if self.plain { self.insert_plain(src, ctx) } else { self.insert(src, ctx) };
                    r.inspect_err(|_| self.flush_plain_counts(ctx))?
                }
            };
            let Some((mut row, key, old)) = inserted else {
                continue;
            };
            ctx.processed.set(ctx.processed.get() + 1);
            if self.queue_after {
                self.after.push(AfterRow { event: tt::INSERT, old: None, new: Some(row), key });
                continue;
            }
            if self.plan.returning.is_empty() {
                continue;
            }
            if self.plan.sys && self.virtual_slot && reads_xact_columns(&self.plan.returning, row.len()) {
                return Err(xact_columns_unavailable());
            }
            if self.plan.sys {
                // ON CONFLICT DO UPDATE locks the row first, so its new version has xmax set.
                let xid = ctx.txn.borrow_mut().cur_xid();
                row.extend(sys_values(
                    &key,
                    xid,
                    if old.is_some() { xid } else { 0 },
                    self.last_table,
                ));
                written_tid(&key, &mut row, ctx)?;
                // (A foreign table's row: the ctid its server returned.)
                if self.plan.rules.table.foreign.is_some() {
                    let n = row.len() - super::scan::NUM_SYS_COLS;
                    row[n] = crate::ext::postgres_fdw::modify::last_ctid().unwrap_or(Value::Tid(u32::MAX, 0));
                }
            }
            let row = with_old_new(row.clone(), self.plan.old_new, old.as_deref(), Some(&row));
            return Ok(Some(eval_all(&self.plan.returning, &row, ctx)?));
        }
    }
}

/// Write the assignments' values over `row` into `new` (UPDATE's SET, MERGE's UPDATE SET, ON
/// CONFLICT DO UPDATE SET): a multiple-column assignment's subquery (`SET (a, b) = (SELECT
/// …)`, each column a field of the same subquery: a MULTIEXPR SubPlan) runs once for the row.
pub fn assign(
    new: &mut [Value],
    sets: &[(usize, crate::sql::expr::Expr)],
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<()> {
    use crate::sql::expr::Expr;
    let mut ran: Vec<(usize, Value)> = Vec::new();
    for (col, e) in sets {
        let mut multi = false;
        e.walk(&mut |x| multi |= crate::sql::expr::multi_assign_field(x).is_some());
        new[*col] = if multi {
            // (Its result, a row, in place of the subquery.)
            let mut err = None;
            let e = e.clone().transform(&mut |x| {
                Ok(match crate::sql::expr::multi_assign_field(&x) {
                    Some((sq, k)) => {
                        let v = match ran.iter().find(|(id, _)| *id == sq.id) {
                            Some((_, v)) => v.clone(),
                            None => match ctx.eval_subquery(sq, row) {
                                Ok(v) => {
                                    ran.push((sq.id, v.clone()));
                                    v
                                }
                                Err(e) => {
                                    err.get_or_insert(e);
                                    Value::Null
                                }
                            },
                        };
                        Expr::Field(Box::new(Expr::Const(v, DataType::Record)), k, x.ty())
                    }
                    None => x,
                })
            })?;
            if let Some(e) = err {
                return Err(e);
            }
            eval(&e, row, ctx)?
        } else {
            eval(e, row, ctx)?
        };
    }
    Ok(())
}

/// Beyond the model, the estimate can hold the written version's TID
/// instead of the row itself. Use the same place as a subsequent scan.
pub(super) fn tid_at(key: &[u8], ctx: &ExecCtx) -> Result<Option<Value>> {
    let bytes = ctx.txn.borrow().get(key)?;
    Ok(bytes
        .and_then(|b| super::scan::stored_tid(&b).or_else(|| super::sizing::estimated_ctid(key_table(key), key, &ctx.sess.db)))
        .map(|(b, o)| Value::Tid(b, o)))
}

/// Put the written version's heap TID in the ctid of a RETURNING row (its system columns
/// at the end).
fn written_tid(key: &[u8], row: &mut [Value], ctx: &ExecCtx) -> Result<()> {
    let n = row.len();
    if n >= super::scan::NUM_SYS_COLS
        && let Some(t) = tid_at(key, ctx)?
    {
        row[n - super::scan::NUM_SYS_COLS] = t;
    }
    Ok(())
}

// ── UPDATE ──

/// Whose AFTER ROW events an event of an inheritance tree's UPDATE / DELETE is: the table
/// the statement names, one of its members, or a partition a row moved to (its leaf in the
/// routing).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    Root,
    Member(usize),
    Leaf(usize),
}

/// The table a row's storage key is in (row identity: what an inheritance tree's source row
/// says about which member it came from, as its tableoid does).
fn key_table(dkey: &[u8]) -> u32 {
    dkey.get(..4)
        .map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// The member a row of an inheritance tree's source is in, if not the table named.
fn member_at<T>(members: &[T], table: impl Fn(&T) -> u32, dkey: &[u8]) -> Option<usize> {
    if members.is_empty() {
        return None;
    }
    let oid = key_table(dkey);
    members.iter().position(|m| table(m) == oid)
}

/// An UPDATE's new row for one another session changed: its values come from the plan the row was checked again with.
#[cold]
#[inline(never)]
fn new_values_again(old: &Row, sets: &[(usize, Expr)], src: &[Value], ctx: &ExecCtx) -> Result<Row> {
    let mut new = old.clone();
    ctx.in_recheck(|| assign(&mut new, sets, src, ctx))?;
    Ok(new)
}

/// A member's row as its table holds it (ExecGetUpdateNewTuple's fetch of the old tuple): its
/// own columns may be more than the named table's, in another order, so it is read again by
/// its key, unless its layout is the named table's.
fn member_row(
    t: &Table,
    map: &[Option<usize>],
    src: &[Value],
    dkey: &[u8],
    ctx: &ExecCtx,
) -> Result<Row> {
    let n = map.len();
    if t.columns.len() == n && map.iter().enumerate().all(|(i, m)| *m == Some(i)) {
        return Ok(src[..n].to_vec());
    }
    // (A foreign member's row is its server's: as its target scan returned it whole, else the
    // named table's columns put in place.)
    if t.foreign.is_some() {
        if let Some(row) = crate::ext::postgres_fdw::modify::take_member_row(dkey) {
            return Ok(row);
        }
        let mut row = vec![Value::Null; t.columns.len()];
        for (i, m) in map.iter().enumerate() {
            if let (Some(c), Some(v)) = (m, src.get(i)) {
                row[*c] = v.clone();
            }
        }
        // (Its own columns the named table lacks, when its row triggers see the row or
        // a BEFORE ROW trigger makes the UPDATE send every column.)
        let missing: Vec<usize> = (0..t.columns.len()).filter(|c| !t.columns[*c].dropped && !map.contains(&Some(*c))).collect();
        if !missing.is_empty()
            && crate::ext::postgres_fdw::scan::is_postgres_fdw(&ctx.catalog(), t)
            && crate::ext::postgres_fdw::modify::catalog_tgtypes(&ctx.catalog(), t.oid).iter().any(|ty| ty & crate::catalog::trigger_type::ROW != 0)
        {
            crate::ext::postgres_fdw::modify::fill_member_row(t, &mut row, &missing, dkey, ctx)?;
        }
        return Ok(row);
    }
    // (As the statement sees it: it may not be locked yet.)
    let bytes = ctx.txn.borrow().get(dkey)?;
    match bytes {
        Some(b) => decode_table_row(t, &b),
        None => Err(crate::error::internal("member row not found")),
    }
}

/// Whether a table has a BEFORE ROW UPDATE trigger, even one that is disabled (`trig_update_before_row`): ExecUpdate locks the row for it first.
fn has_before_update(rules: &TableRules) -> bool {
    let before = tt::ROW | tt::BEFORE | tt::UPDATE;
    rules.triggers.iter().any(|b| b.trig.tgtype & (before | tt::INSTEAD) == before)
}

/// The columns an UPDATE assigns, with the generated columns computed from them
/// (ExecGetAllUpdatedCols: UPDATE OF triggers on those fire too). All of those where the table has a BEFORE ROW trigger, even one that is
/// disabled (ExecInitGenerated): it might change any column.
pub(crate) fn updated_cols(rules: &TableRules, sets: &[(usize, crate::sql::expr::Expr)]) -> Vec<usize> {
    let mut cols: Vec<usize> = sets.iter().map(|(c, _)| *c).collect();
    let all = has_before_update(rules);
    for (i, g) in rules.generated.iter().enumerate() {
        if let Some(g) = g
            && !cols.contains(&i)
            && (all || g.columns().iter().any(|c| cols.contains(c)))
        {
            cols.push(i);
        }
    }
    cols
}

/// Whether a table's triggers read transition tables of `event`.
pub(super) fn reads_transition(trigs: &[crate::sql::plan::BoundTrigger], event: u16) -> bool {
    trigs.iter().any(|b| {
        b.trig.tgtype & event != 0 && (b.trig.old_table.is_some() || b.trig.new_table.is_some())
    })
}

pub struct UpdateNode {
    plan: super::planref::PlanRef<UpdatePlan>,
    source: BoxNode,
    /// The rows updated so far, when the source can return a row more than once (a join).
    seen: Option<super::fasthash::HashSet<Vec<u8>>>,
    set_cols: Vec<usize>,
    /// Each member's columns assigned (as `set_cols`).
    member_cols: Vec<Vec<usize>>,
    after: Vec<AfterRow>,
    /// AFTER ROW events of rows moved to other partitions.
    routed_after: Vec<(usize, AfterRow)>,
    /// An inheritance tree's AFTER ROW events, in the order its rows changed.
    ordered: Vec<(Owner, AfterRow)>,
    /// An inheritance tree's rows for the named table's transition tables (as its rows).
    captured: Vec<AfterRow>,
    /// The named table's triggers read those.
    trans: bool,
    done: bool,
    /// A member of an inheritance UPDATE: the Append fires its AFTER triggers.
    deferred: bool,
    /// Keep the rows for the parent's transition tables.
    capture: bool,
    /// No row trigger runs before the update and no assignment is volatile: nothing can
    /// change a row between its self-modified check and its update, which checks it once
    /// (as `DeleteNode::defers_entries` reasons).
    quiet: bool,
    /// What `start` found in the plan alone (`UpdateShape`'s `once` and `volatile_sets`).
    once: bool,
    volatile_sets: bool,
}

/// What `UpdateNode::start` works out of its plan alone: kept by a restart, which runs the
/// same plan (a kept tree goes with its plan, its catalog and its settings:
/// `Session::kept_tree`).
struct UpdateShape {
    set_cols: Vec<usize>,
    member_cols: Vec<Vec<usize>>,
    /// The source gives each row at most once (`rows_once`).
    once: bool,
    /// An assignment of the table or a member is volatile.
    volatile_sets: bool,
}

impl UpdateShape {
    fn of(plan: &UpdatePlan) -> Self {
        UpdateShape {
            set_cols: updated_cols(&plan.rules, &plan.sets),
            member_cols: plan.members.iter().map(|m| updated_cols(&m.rules, &m.sets)).collect(),
            once: rows_once(&plan.source),
            volatile_sets: std::iter::once(&plan.sets)
                .chain(plan.members.iter().map(|m| &m.sets))
                .any(|sets| sets.iter().any(|(_, e)| crate::sql::paths::expr_volatile_deep(e))),
        }
    }
}

/// Captured rows (see `trigger::CAPTURE`) taken out of a queue.
fn take_capture(after: &mut Vec<AfterRow>) -> Vec<AfterRow> {
    let (got, keep) = std::mem::take(after)
        .into_iter()
        .partition(|a| a.event & trigger::CAPTURE != 0);
    *after = keep;
    got
}

impl UpdateNode {
    fn recheck(&self) -> super::epq::Recheck<'_> {
        let p = &self.plan;
        super::epq::Recheck { ncols: p.rules.table.columns.len(), asked: &p.recheck, source: &p.source, sys: p.sys }
    }

    pub fn new(plan: super::planref::PlanRef<UpdatePlan>, ctx: &ExecCtx) -> Result<Self> {
        Self::start(plan, ctx, None, |p, ctx| super::nodes::open(&p.source, ctx))
    }

    /// `new`, its source made by `source` where `new` opens it (`Node::restart`'s, with what
    /// the run before found in the plan: `shape`).
    fn start(
        plan: super::planref::PlanRef<UpdatePlan>,
        ctx: &ExecCtx,
        shape: Option<UpdateShape>,
        source: impl FnOnce(&UpdatePlan, &ExecCtx) -> Result<BoxNode>,
    ) -> Result<Self> {
        // (ExecInitModifyTable: a foreign member can't give its rows to the transition
        // tables.)
        if plan.inh && reads_transition(&plan.rules.triggers, tt::UPDATE) && plan.members.iter().any(|m| m.rules.table.foreign.is_some()) {
            return Err(crate::ext::postgres_fdw::modify::transition_error());
        }
        ctx.txn.borrow_mut().output_cid();
        if !plan.rules.view {
            check_replica_identity(&plan.rules.table, crate::catalog::pubsub::RiCmd::Update, ctx)?;
            for m in &plan.members {
                check_replica_identity(&m.rules.table, crate::catalog::pubsub::RiCmd::Update, ctx)?;
            }
            let tables = std::iter::once(&plan.rules.table).chain(plan.members.iter().map(|m| &m.rules.table));
            if let Some(e) = ctx.with_catalog(|cat| tables.filter_map(|t| cat.fdw_modify_error(t, "update")).next()) {
                return Err(e);
            }
        }
        let deferred = ctx.defer_after.replace(false);
        let capture = ctx.capture.replace(false);
        let UpdateShape { set_cols, member_cols, once, volatile_sets } = shape.unwrap_or_else(|| UpdateShape::of(&plan));
        trigger::statement(
            &plan.rules.triggers,
            &plan.rules.table,
            true,
            tt::UPDATE,
            &set_cols,
            ctx,
        )?;
        let trans = plan.inh && reads_transition(&plan.rules.triggers, tt::UPDATE);
        let source = source(&plan, ctx)?;
        let seen = (!once).then(Default::default);
        let quiet = !plan.rules.view
            && !volatile_sets
            && std::iter::once(&plan.rules)
                .chain(plan.members.iter().map(|m| &m.rules))
                .all(|r| !trigger::any(&r.triggers, true, true, tt::UPDATE, ctx));
        Ok(UpdateNode {
            once,
            volatile_sets,
            quiet,
            plan,
            source,
            seen,
            set_cols,
            member_cols,
            after: Vec::new(),
            routed_after: Vec::new(),
            ordered: Vec::new(),
            captured: Vec::new(),
            trans,
            done: false,
            deferred,
            capture,
        })
    }

    /// An inheritance tree's AFTER events: each table's row events in the order the rows
    /// changed, then the named table's statement events.
    fn finish_tree(&mut self, ctx: &ExecCtx) -> Result<()> {
        let p = &self.plan;
        let mut runs: Vec<trigger::Run> = Vec::new();
        let mut cur: Option<Owner> = None;
        let ordered = std::mem::take(&mut self.ordered);
        let leaves = leaves_of(p.route.as_deref(), ordered.iter().filter_map(|(o, _)| if let Owner::Leaf(k) = o { Some(*k) } else { None }), ctx);
        for (o, a) in ordered {
            if cur != Some(o) {
                cur = Some(o);
                runs.push(match o {
                    Owner::Root => trigger::Run {
                        trigs: &p.rules.triggers,
                        table: &p.rules.table,
                        set_cols: &self.set_cols,
                        rows: Vec::new(),
                        root: true,
                    },
                    Owner::Member(m) => trigger::Run {
                        trigs: &p.members[m].rules.triggers,
                        table: &p.members[m].rules.table,
                        set_cols: &self.member_cols[m],
                        rows: Vec::new(),
                        root: false,
                    },
                    Owner::Leaf(k) => {
                        let l = &leaves[&k];
                        trigger::Run {
                            trigs: &l.rules.triggers,
                            table: &l.rules.table,
                            set_cols: &[],
                            rows: Vec::new(),
                            root: false,
                        }
                    }
                });
            }
            runs.last_mut().expect("a run").rows.push(a);
        }
        trigger::fire_runs(
            &p.rules.triggers,
            &p.rules.table,
            &[tt::UPDATE],
            &self.set_cols,
            &self.captured,
            runs,
            ctx,
        )
    }
}

/// ExecCrossPartitionUpdate: delete the row from its partition (with DELETE triggers) and
/// insert the new version through the routing. Returns it over the partition's columns,
/// with the table it went to and its key.
#[allow(clippy::too_many_arguments)]
pub(super) fn move_row(
    rules: &TableRules,
    rls: &[crate::sql::plan::RlsCheck],
    routing: &PartRouting,
    dkey: &[u8],
    old: &Row,
    new: Row,
    routed_after: &mut Vec<(usize, AfterRow)>,
    ctx: &ExecCtx,
) -> Result<Option<(Row, u32, Vec<u8>)>> {
    let t = &rules.table;
    let Some(mi) = leaf_at(routing, t.oid, ctx)
    else {
        return Err(crate::error::internal(
            "moved row from outside the partition tree",
        ));
    };
    let me = &*leaf_of(routing, mi, ctx);
    // (It is a DELETE there, whatever columns change: heap_delete's lock.)
    super::scan::lock_row_key(t, dkey, ctx)?;
    // (The RLS UPDATE check, `rls` over this partition's row, and the views' check options look at the
    // row as the destination partition's BEFORE INSERT triggers leave it.)
    // ExecCrossPartitionUpdateForeignKey: a foreign key of its own pointing at an ancestor
    // between the source partition and the updated table can't follow the move.
    {
        let cat = ctx.catalog();
        let root = routing.router.table.oid;
        let mut cur = t.inherits.first().copied();
        while let Some(a) = cur
            && a != root
        {
            let Some(at) = cat.tables.get(&a) else {
                break;
            };
            let referenced = cat.tables.values().any(|x| {
                x.constraints.iter().any(|c| {
                    c.parent == 0
                        && matches!(c.kind, ConstraintKind::ForeignKey { ref_table, .. } if ref_table == a)
                })
            });
            if referenced {
                let rname = cat.tables.get(&root).map_or("", |r| r.name.as_str());
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "cannot move tuple across partitions when a non-root ancestor of the source partition is directly referenced in a foreign key",
                )
                .detail(format!(
                    "A foreign key points to ancestor \"{}\" but not the root ancestor \"{rname}\".",
                    at.name
                ))
                .hint(format!("Consider defining the foreign key on table \"{rname}\".")));
            }
            cur = at.inherits.first().copied();
        }
    }
    if trigger::any(&rules.triggers, true, true, tt::DELETE, ctx)
        && !trigger::before_delete(&rules.triggers, t, old, ctx)?
    {
        return Ok(None);
    }
    delete_row(t, &rules.indexes, dkey, old, ctx)?;
    // Queued with the insert's events, which fire after it.
    if trigger::wants_after(&rules.triggers, tt::DELETE, ctx) {
        routed_after.push((
            mi,
            AfterRow {
                event: tt::DELETE | trigger::CROSS,
                old: Some(old.clone()),
                ..Default::default()
            },
        ));
    }
    // This partition's columns as the root's, and back.
    let root_row: Row = me
        .map
        .iter()
        .map(|m| m.map_or(Value::Null, |j| new[j].clone()))
        .collect();
    let as_mine = |row: &[Value]| {
        let mut mine = vec![Value::Null; t.columns.len()];
        for (m, v) in me.map.iter().zip(row) {
            if let Some(j) = m {
                mine[*j] = v.clone();
            }
        }
        mine
    };
    let checks = RowRls { checks: rls, as_read: Some(&as_mine) };
    let Some((leaf, stored, key)) = trigger::moving_row(|| {
        insert_routed(routing, checks, root_row, routed_after, ctx)
    })?
    else {
        return Ok(None);
    };
    check_view_options(rules, &as_mine(&stored), (leaf_of(routing, leaf, ctx).rules.table.oid, &key), ctx)?;
    // Foreign keys referencing the partitioned table act on the move as an UPDATE of it
    // (ExecCrossPartitionUpdateForeignKey).
    if trigger::any(&rules.triggers, true, false, tt::UPDATE, ctx) {
        let root = &routing.router.table;
        let trigs = trigger::ri_bound(&ctx.catalog(), root.oid, true);
        if !trigs.is_empty() {
            let old_root: Row = me
                .map
                .iter()
                .map(|m| m.map_or(Value::Null, |j| old[j].clone()))
                .collect();
            let ev = AfterRow {
                event: tt::UPDATE,
                old: Some(old_root),
                new: Some(stored.clone()),
                key: Vec::new(),
            };
            trigger::queue_after(
                &trigs,
                root,
                vec![ev],
                &[],
                &[],
                true,
                false,
                Vec::new(),
                ctx,
            )?;
        }
    }
    ctx.moved.borrow_mut().insert(key.clone());
    ctx.txn.borrow_mut().moved_out.push(dkey.to_vec());
    let mut out = vec![Value::Null; t.columns.len()];
    for (i, m) in me.map.iter().enumerate() {
        if let Some(j) = m {
            out[*j] = stored[i].clone();
        }
    }
    Ok(Some((out, leaf_of(routing, leaf, ctx).rules.table.oid, key)))
}

/// How this transaction changed a row after the running statement's snapshot, which shows
/// it as it was (heap_update's TM_SelfModified).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SelfModified {
    /// It didn't.
    No,
    /// The statement itself did (a row joined twice, or changed by another part of the
    /// statement): it is changed only once.
    ByThis,
    /// A later command did: one a trigger or a function the statement ran.
    ByLater,
}

pub fn self_modified(dkey: &[u8], ctx: &ExecCtx) -> SelfModified {
    let Some(cid) = ctx.command_id() else {
        return SelfModified::No;
    };
    match ctx.txn.borrow().written_by(dkey) {
        Some(c) if c == cid => SelfModified::ByThis,
        Some(c) if c > cid => SelfModified::ByLater,
        _ => SelfModified::No,
    }
}

/// The error for a row a later command (a trigger's) changed before the statement could:
/// `what` is "updated", "deleted" or "updated or deleted".
pub fn triggered_change(what: &str) -> Error {
    Error::new(
        code::TRIGGERED_DATA_CHANGE_VIOLATION,
        format!(
            "tuple to be {what} was already modified by an operation triggered by the current command"
        ),
    )
    .hint("Consider using an AFTER trigger instead of a BEFORE trigger to propagate changes to other rows.")
}

pub(super) fn key_of(v: &Value) -> Result<Vec<u8>> {
    match v {
        Value::Bytea(b) => Ok(b.to_vec()),
        _ => Err(crate::error::internal("missing row key")),
    }
}

impl Node for UpdateNode {
    /// (An UPDATE of one table of its own storage, run to its end: opened, its plan makes
    /// this node again (`open_update`), over its source.)
    fn restartable(&self, ctx: &ExecCtx) -> bool {
        self.done
            && !self.plan.inh
            && self.plan.members.is_empty()
            && self.plan.route.is_none()
            && self.plan.rules.table.foreign.is_none()
            && self.source.restartable(ctx)
    }

    fn park(&mut self) {
        self.source.park();
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        let mut source = std::mem::replace(&mut self.source, Box::new(super::Taken));
        let shape = UpdateShape {
            set_cols: std::mem::take(&mut self.set_cols),
            member_cols: std::mem::take(&mut self.member_cols),
            once: self.once,
            volatile_sets: self.volatile_sets,
        };
        *self = Self::start(self.plan.clone(), ctx, Some(shape), |_, ctx| {
            source.restart(ctx)?;
            Ok(source)
        })?;
        Ok(())
    }

    fn dml_table(&self) -> Option<Arc<Table>> {
        Some(self.plan.rules.table.clone())
    }

    fn captures(&self) -> bool {
        trigger::has_transition(&self.plan.rules.triggers, tt::UPDATE)
    }

    fn take_captured(&mut self) -> Vec<AfterRow> {
        take_capture(&mut self.after)
    }

    fn add_captured(&mut self, rows: Vec<AfterRow>) {
        self.after.extend(rows);
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        let rules = &self.plan.rules;
        let queue = trigger::take_queue(&rules.triggers, &mut self.after);
        trigger::fire_after(
            &rules.triggers,
            &rules.table,
            queue,
            &[tt::UPDATE],
            &self.set_cols,
            !stmt,
            stmt,
            ctx,
        )?;
        if !stmt && let Some(routing) = &self.plan.route {
            finish_routed(routing, std::mem::take(&mut self.routed_after), ctx)?;
        }
        Ok(())
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let _target = DmlTarget::push(self.plan.rules.table.clone(), self.plan.sets.iter().map(|s| s.0));
        let n = self.plan.rules.table.columns.len();
        if self.done {
            return Ok(None);
        }
        loop {
            ctx.check()?;
            let Some(mut src) = self.source.next(ctx)? else {
                self.done = true;
                crate::ext::postgres_fdw::modify::flush_pending(ctx)?;
                crate::ext::postgres_fdw::modify::forget_member_rows();
                check_statement_rechecks(ctx)?;
                if self.plan.inh {
                    trigger::batch(ctx, || self.finish_tree(ctx))?;
                } else if !self.deferred {
                    trigger::batch(ctx, || {
                        self.end(ctx, false)?;
                        self.end(ctx, true)
                    })?;
                }
                return Ok(None);
            };
            if self.plan.rules.view {
                let rules = &self.plan.rules;
                let t = rules.table.clone();
                let old: Row = src[..n].to_vec();
                let mut new = old.clone();
                assign(&mut new, &self.plan.sets, &src, ctx)?;
                let Some(stored) =
                    trigger::instead(&rules.triggers, &t, tt::UPDATE, Some(&old), Some(new), ctx)?
                else {
                    continue;
                };
                check_view_options(rules, &stored, (t.oid, &[]), ctx)?;
                ctx.processed.set(ctx.processed.get() + 1);
                if self.plan.returning.is_empty() {
                    continue;
                }
                let mut out = stored;
                out.push(Value::Null);
                out.extend(src[n + 1..].iter().cloned());
                let out = with_old_new(out.clone(), self.plan.old_new, Some(&old), Some(&out[..n]));
                return Ok(Some(eval_all(&self.plan.returning, &out, ctx)?));
            }
            let dkey = key_of(&src[n])?;
            // (A member row its remote statement changed already, `FdwPushdown::direct`:
            // counted there, returned here.)
            if crate::ext::postgres_fdw::direct::is_member_key(&dkey) {
                if self.plan.returning.is_empty() {
                    continue;
                }
                let mut out = src[..n].to_vec();
                out.push(Value::Null);
                out.extend(src[n + 1..].iter().cloned());
                return Ok(Some(eval_all(&self.plan.returning, &out, ctx)?));
            }
            // The row is changed in the table it is in: the one named, or a member.
            let member = member_at(&self.plan.members, |m| m.rules.table.oid, &dkey);
            let (rules, msets, map, cols, owner) = match member {
                Some(m) => {
                    let mm = &self.plan.members[m];
                    (&mm.rules, &mm.sets, Some(&mm.map[..]), &self.member_cols[m], Owner::Member(m))
                }
                None => (&self.plan.rules, &self.plan.sets, None, &self.set_cols, Owner::Root),
            };
            let t = rules.table.clone();
            if self.seen.as_mut().is_some_and(|s| !s.insert(dkey.clone()))
                || (self.plan.route.is_some() && ctx.moved.borrow().contains(&dkey))
            {
                // A row joined more than once is updated once; one moved here by this
                // statement isn't updated again.
                continue;
            }
            match self_modified(&dkey, ctx) {
                SelfModified::No => {}
                SelfModified::ByThis => continue,
                SelfModified::ByLater => return Err(triggered_change("updated")),
            }
            let read: Row = match map {
                Some(map) => member_row(&t, map, &src, &dkey, ctx)?,
                None => src[..n].to_vec(),
            };
            // (The new version, and whether it was checked: it stands if the row is still the same once it is locked.)
            let mut new = read.clone();
            assign(&mut new, msets, &src, ctx)?;
            let (checked, mode) = check_ahead(rules, &rules.rls_checks, self.plan.route.is_some(), cols, &read, &mut new, ctx)?;
            let mut ahead = Some((new, checked));
            // (A later command's write is looked for below, once more after the triggers.)
            let old: Row = match super::scan::lock_row_with(&t, &dkey, mode, Wait::Block, Xltw::Update, false, ctx)? {
                Locked::Gone | Locked::Skipped => continue,
                Locked::Later => return Err(triggered_change("updated")),
                Locked::Same => read,
                Locked::Newer(bytes) => {
                    ahead = None;
                    let Some(fresh) = self.recheck().newer(&mut src, (&t, map, &dkey), &bytes, ctx)? else {
                        if let Some(s) = &mut self.seen {
                            s.remove(&dkey);
                        }
                        continue;
                    };
                    super::sizing::scanned_for_change(t.oid, &dkey, super::scan::stored_tid(&bytes), &ctx.sess.db);
                    fresh
                }
            };
            // The rows as the named table's (RETURNING, its transition tables).
            let as_named = |r: &Row| match map {
                Some(map) => crate::sql::plan::row_as_parent(map, r),
                None => r.clone(),
            };
            let checked = ahead.as_ref().is_some_and(|(_, checked)| *checked);
            let mut new = match ahead {
                Some((new, _)) => new,
                None => new_values_again(&old, msets, &src, ctx)?,
            };
            if trigger::any(&rules.triggers, true, true, tt::UPDATE, ctx) {
                match trigger::before_row(
                    &rules.triggers,
                    &t,
                    tt::UPDATE,
                    Some(&old),
                    new,
                    cols,
                    ctx,
                )? {
                    Some(r) => new = r,
                    None => continue,
                }
            }
            // Changed while the new values were computed, or by a BEFORE trigger.
            match if self.quiet { SelfModified::No } else { self_modified(&dkey, ctx) } {
                SelfModified::No => {}
                SelfModified::ByThis => continue,
                SelfModified::ByLater => return Err(triggered_change("updated")),
            }
            // A row leaving its partition moves through the partitioned table updated. (Not
            // a foreign partition's: the remote server updates it in place, ExecForeignUpdate.)
            if let Some(routing) = &self.plan.route
                && t.foreign.is_none()
                && !checked
            {
                for (i, g) in rules.generated.iter().enumerate() {
                    if let Some(e) = g {
                        new[i] = eval(e, &new, ctx)?;
                    }
                }
                if !partition_ok(rules, &new, ctx)? {
                    let mut routed = Vec::new();
                    // (postgresBeginForeignInsert: not into a foreign partition this UPDATE
                    // changes too.)
                    let targets = self.plan.members.iter().filter(|m| m.rules.table.foreign.is_some()).map(|m| m.rules.table.oid).collect();
                    let _targets = crate::ext::postgres_fdw::modify::update_targets(targets);
                    // (A foreign partition's statement returns what RETURNING reads.)
                    let _routed_back = if self.plan.returning.is_empty() {
                        None
                    } else {
                        let named = &self.plan.rules.table;
                        let exprs: Vec<&Expr> = self.plan.returning.iter().collect();
                        let b = crate::ext::postgres_fdw::modify::Back::of(named, &[], tt::UPDATE, &exprs, None);
                        crate::ext::postgres_fdw::modify::routed_back(named, b)
                    };
                    let moved = move_row(rules, &rules.rls_checks, routing, &dkey, &old, new, &mut routed, ctx);
                    if self.plan.inh {
                        self.ordered
                            .extend(routed.into_iter().map(|(k, a)| (Owner::Leaf(k), a)));
                    } else {
                        self.routed_after.extend(routed);
                    }
                    let Some(moved) = moved? else {
                        continue;
                    };
                    ctx.processed.set(ctx.processed.get() + 1);
                    if self.trans {
                        self.captured.push(AfterRow {
                            event: tt::UPDATE,
                            old: Some(as_named(&old)),
                            new: Some(as_named(&moved.0)),
                            key: Vec::new(),
                        });
                    } else if self.capture {
                        self.after.push(AfterRow {
                            event: tt::UPDATE | trigger::CAPTURE,
                            old: Some(old.clone()),
                            new: Some(moved.0.clone()),
                            key: Vec::new(),
                        });
                    }
                    if self.plan.returning.is_empty() {
                        continue;
                    }
                    let (stored, table, new_key) = moved;
                    if self.plan.sys
                        && leaf_at(routing, table, ctx).is_some_and(|l| same_layout(&leaf_of(routing, l, ctx)))
                        && reads_xact_columns(&self.plan.returning, n + 1)
                    {
                        return Err(xact_columns_unavailable());
                    }
                    let mut out = as_named(&stored);
                    out.push(Value::Null);
                    out.extend(src[n + 1..].iter().cloned());
                    if self.plan.sys {
                        let xid = ctx.txn.borrow_mut().cur_xid();
                        for (i, v) in sys_values(&new_key, xid, 0, table).into_iter().enumerate() {
                            out[n + 1 + i] = v;
                        }
                        if let Some(Value::Tid(b, o)) = tid_at(&new_key, ctx)? {
                            out[n + 1] = Value::Tid(b, o);
                        }
                    }
                    let sys = self.plan.sys.then_some(n + 1);
                    let out = with_old_new(
                        out.clone(),
                        self.plan.old_new,
                        Some(&image(&src, n, sys)),
                        Some(&image(&out, n, sys)),
                    );
                    return Ok(Some(eval_all(&self.plan.returning, &out, ctx)?));
                }
            }
            let set_cols = crate::ext::postgres_fdw::modify::target_cols(&t, msets.iter().map(|(c, _)| *c), &rules.generated, &crate::ext::postgres_fdw::modify::tgtypes(&rules.triggers));
            let stored = if t.foreign.is_some() {
                // (A postgres_fdw table's row comes back as the remote server stored it, for
                // RETURNING, the views' check options and AFTER ROW triggers; the views'
                // check options run on it.)
                let exprs: Vec<&Expr> = self.plan.returning.iter().chain(rules.view_checks.iter().map(|(_, e)| e)).collect();
                let back = crate::ext::postgres_fdw::modify::Back::of(&t, &crate::ext::postgres_fdw::modify::tgtypes(&rules.triggers), tt::UPDATE, &exprs, self.plan.sys.then_some(n + 1))
                    .with_old_new(&t, self.plan.old_new.as_ref(), &exprs);
                let _back = crate::ext::postgres_fdw::modify::with_back(back);
                let stored = crate::ext::postgres_fdw::modify::with_set_cols(set_cols, || update_row(rules, &dkey, &old, new, ctx))?;
                check_view_options(rules, &stored, (t.oid, &[]), ctx)?;
                stored
            } else if checked {
                update_checked(rules, &dkey, &old, new, Some(mode), ctx)?
            } else {
                update_row(rules, &dkey, &old, new, ctx)?
            };
            if self.plan.inh {
                if trigger::any(&rules.triggers, true, false, tt::UPDATE, ctx) {
                    self.ordered.push((
                        owner,
                        AfterRow {
                            event: tt::UPDATE,
                            old: Some(old.clone()),
                            new: Some(stored.clone()),
                            key: stored_key(&t, &stored, &dkey),
                        },
                    ));
                }
                if self.trans {
                    self.captured.push(AfterRow {
                        event: tt::UPDATE,
                        old: Some(as_named(&old)),
                        new: Some(as_named(&stored)),
                        key: Vec::new(),
                    });
                }
            } else {
                if trigger::wants_after(&rules.triggers, tt::UPDATE, ctx) {
                    self.after.push(AfterRow {
                        event: tt::UPDATE,
                        old: Some(old.clone()),
                        new: Some(stored.clone()),
                        key: stored_key(&t, &stored, &dkey),
                    });
                }
                if self.capture {
                    self.after.push(AfterRow {
                        event: tt::UPDATE | trigger::CAPTURE,
                        old: Some(old.clone()),
                        new: Some(stored.clone()),
                        key: Vec::new(),
                    });
                }
            }
            ctx.processed.set(ctx.processed.get() + 1);
            if self.plan.returning.is_empty() {
                continue;
            }
            let new_key = if t.storage_pkey().is_some() {
                data_key(&t, &stored, None)
            } else {
                dkey.clone()
            };
            let mut out = as_named(&stored);
            out.push(Value::Null); // key slot
            out.extend(src[n + 1..].iter().cloned());
            if self.plan.sys {
                let xid = ctx.txn.borrow_mut().cur_xid();
                for (i, v) in sys_values(&new_key, xid, 0, t.oid).into_iter().enumerate() {
                    out[n + 1 + i] = v;
                }
                if t.foreign.is_some() {
                    // (A foreign table's row: the ctid its server returned.)
                    out[n + 1] = crate::ext::postgres_fdw::modify::last_ctid().unwrap_or(Value::Tid(u32::MAX, 0));
                } else if let Some(Value::Tid(b, o)) = tid_at(&new_key, ctx)? {
                    out[n + 1] = Value::Tid(b, o);
                }
            }
            let sys = self.plan.sys.then_some(n + 1);
            let out = with_old_new(
                out.clone(),
                self.plan.old_new,
                Some(&image(&src, n, sys)),
                Some(&image(&out, n, sys)),
            );
            return Ok(Some(eval_all(&self.plan.returning, &out, ctx)?));
        }
    }
}

// ── DELETE ──

pub struct DeleteNode {
    plan: super::planref::PlanRef<DeletePlan>,
    source: BoxNode,
    /// The rows deleted so far, when the source can return a row more than once (a join).
    seen: Option<super::fasthash::HashSet<Vec<u8>>>,
    after: Vec<AfterRow>,
    /// An inheritance tree's AFTER ROW events, in the order its rows were deleted.
    ordered: Vec<(Owner, AfterRow)>,
    /// An inheritance tree's rows for the named table's transition tables (as its rows).
    captured: Vec<AfterRow>,
    trans: bool,
    done: bool,
    deferred: bool,
    capture: bool,
    /// Its rows' index entries are deleted together at its end (`defers_entries`).
    defer_entries: bool,
    /// Rows deleted by table not yet counted for the statistics (`pgstat::count_delete`): a
    /// deferring statement, which nothing reads them in before it ends, counts them as each
    /// call of `next` returns.
    uncounted: Vec<(u32, i64)>,
    /// Its rows go in batches (`BulkDelete`), taken when it starts.
    bulk: Option<BulkDelete>,
    /// The table's rows it left, written again as its scan read them (`storage::rewrite`):
    /// the transaction's once its deletions are in (`finish`).
    rewrite: Option<crate::storage::rewrite::Prepared>,
}

/// A bulk DELETE's keeper of the rows it leaves (`storage::rewrite`), shared by the scan's two
/// takers: the rows left go to it, the batches tell it what they deleted.
type Rewriting = std::cell::RefCell<Option<crate::storage::rewrite::Rewrite>>;

/// A bulk DELETE's scan's rows left out, for its rewrite (`Node::each_keyed`'s `rest`).
struct Left<'a>(&'a Rewriting);

impl super::Rest for Left<'_> {
    fn none(&mut self) {
        if let Some(w) = self.0.borrow_mut().as_mut() {
            w.stop("a row not as stored, or a scan of a part");
        }
    }

    fn batch(&mut self, batch: &crate::storage::batch::RowBatch, left: &[u32]) {
        if let Some(w) = self.0.borrow_mut().as_mut() {
            w.keep_batch(batch, left);
        }
    }

    fn end(&mut self, read: crate::storage::rewrite::Marks) {
        if let Some(w) = self.0.borrow_mut().as_mut() {
            w.read(read);
        }
    }
}

/// A DELETE whose rows nothing reads but its own index entries' deletes (`DeleteNode::
/// defers_entries`; no AFTER ROW trigger, foreign key, transition table, inheritance tree,
/// foreign table, view, join or predicate locks): its scan hands it each row as
/// stored with its key (`Node::each_keyed`), and it takes them in batches as INSERT … SELECT
/// does its rows: their row locks in one trip to the lock manager where nothing can conflict
/// (a row another transaction holds, or one the transaction holds the usual way, waits as it
/// does alone, in its place), their locks marked an update's or delete's in one more, the
/// size model once, and only its index entries' columns decoded.
struct BulkDelete {
    /// The columns the table's index entries read (their keys, expressions and predicates).
    need: Vec<bool>,
    /// The table's column types, and none stored as NULL (`stored_tuple_len`'s).
    types: Vec<DataType>,
    none: Vec<bool>,
    /// The TOAST relation is locked (`sizing::deleted_rows`).
    toast_locked: std::cell::Cell<bool>,
    /// How much a tuple of the table may be past its stored row's bytes, when its column types
    /// bound that (`toast_gone`).
    slack: Option<usize>,
    /// Every row's tuple length, when every column is stored, NOT NULL and of a fixed length
    /// (`sizing::deleted_rows`' `sized` needs no row read then).
    fixed: Option<usize>,
    /// The batch: each row's key and stored bytes, one after the other, and where each ends.
    buf: Vec<u8>,
    ends: Vec<(u32, u32)>,
    /// Its deletions so far.
    dels: BulkDels,
}

/// A bulk DELETE's deletions of one keyspace (its table's rows, or one index's entries): the
/// keys one after the other, and where each ends.
#[derive(Default)]
struct Dels {
    buf: Vec<u8>,
    ends: Vec<u32>,
}

impl Dels {
    fn keys(&self) -> impl Iterator<Item = &[u8]> {
        let mut start = 0;
        self.ends.iter().map(move |&e| {
            let k = &self.buf[start..e as usize];
            start = e as usize;
            k
        })
    }

    fn clear(&mut self) {
        self.buf.clear();
        self.ends.clear();
    }
}

/// One index's entries a bulk DELETE deletes (`BulkDels`).
struct IxDels {
    bix: BoundIndex,
    /// Its keys are integer columns: made from a stored row's values in place (`BulkDels::
    /// ints`), each column's place in `BulkDels::read` with its direction and NULLs' place.
    ints: Option<Vec<(usize, bool, bool)>>,
    dels: Dels,
}

/// A bulk DELETE's deletions of its rows and their index entries, kept apart by keyspace
/// until they go in (`put`): the rows' keys in the order the scan read them (the table's
/// key order: not sorted again), each index's sorted by itself, all of them then one sorted
/// list (`Txn::put_sorted_deletes`), where the transaction's list of deferred deletes took a
/// copy of each and sorted them all together. An index whose keys are integer columns has
/// its entries' keys made from the stored row's bytes, without decoding the row.
struct BulkDels {
    rows: Dels,
    /// The table's indexes that store entries, by their ids (their keys' order).
    ixs: Vec<IxDels>,
    /// The columns the integer keys read, in order, and their values in the row at hand.
    read: Vec<usize>,
    vals: Vec<i64>,
    /// Their size as `Txn::defer_entry_delete` counts it.
    bytes: usize,
}

impl BulkDels {
    fn of(t: &Table, indexes: &[BoundIndex], ctx: &ExecCtx) -> BulkDels {
        let mut ixs: Vec<IxDels> = Vec::new();
        let mut read: Vec<usize> = Vec::new();
        for bix in indexes {
            // (`delete_index_entries`' indexes.)
            if !super::scan::stores_entries(bix)
                || (!crate::ext::index_am::builtin_method(&bix.index.method)
                    && crate::ext::index_am::routine_by_name(&ctx.catalog(), &bix.index.method).is_some())
            {
                continue;
            }
            let int_col = |k: &Expr| match k {
                Expr::Col(i, _) if matches!(t.columns.get(*i).map(|c| &c.ty), Some(DataType::Int2 | DataType::Int4 | DataType::Int8)) => Some(*i),
                _ => None,
            };
            let ints = (bix.predicate.is_none()
                && bix.keys.len() == bix.index.columns.len()
                && bix.colls.iter().all(Option::is_none)
                && bix.index.columns.iter().all(|c| c.opclass < crate::catalog::FIRST_USER_OID)
                && bix.keys.iter().all(|k| int_col(k).is_some()))
            .then(|| bix.keys.iter().filter_map(int_col).collect::<Vec<usize>>());
            if let Some(cols) = &ints {
                read.extend(cols);
            }
            ixs.push(IxDels {
                bix: bix.clone(),
                ints: ints.map(|cols| cols.into_iter().zip(&bix.index.columns).map(|(c, ic)| (c, ic.desc, ic.nulls_first)).collect()),
                dels: Dels::default(),
            });
        }
        read.sort_unstable();
        read.dedup();
        for ix in &mut ixs {
            for c in ix.ints.iter_mut().flatten() {
                c.0 = read.binary_search(&c.0).expect("a column read");
            }
        }
        ixs.sort_by_key(|ix| ix.bix.index.id);
        BulkDels {
            rows: Dels::default(),
            ixs,
            vals: vec![0; read.len()],
            read,
            bytes: 0,
        }
    }

    /// The integer columns `read` of stored row `bytes` into `vals`: false when one isn't an
    /// integer there (a NULL, a numeric of a column whose type changed, a column added since).
    fn ints(&mut self, bytes: &[u8]) -> Result<bool> {
        if self.read.is_empty() {
            return Ok(true);
        }
        // (The values past the header, its numbers stepped over unread.)
        let Some(data) = super::scan::row_data_fast(bytes) else { return Ok(false) };
        let mut pos = 0;
        let n = crate::storage::sst::get_varint(data, &mut pos)? as usize;
        let mut col = 0;
        for (j, &c) in self.read.iter().enumerate() {
            if c >= n {
                return Ok(false);
            }
            while col < c {
                crate::storage::cols::skip(data, &mut pos)?;
                col += 1;
            }
            match super::kernel::stored_int(data, pos) {
                Some(Some(v)) => self.vals[j] = v,
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Row `key` and its index entries deleted: its stored bytes `bytes`, or its values `old`
    /// (`need`'s columns decoded, made when an index needs them).
    fn delete(&mut self, t: &Table, key: &[u8], bytes: &[u8], need: &[bool], old: Option<&[Value]>, ctx: &ExecCtx) -> Result<()> {
        if old.is_none() {
            self.rows.buf.extend_from_slice(key);
            self.rows.ends.push(self.rows.buf.len() as u32);
            self.bytes += key.len() + 32;
        }
        let ints = old.is_none() && self.ints(bytes)?;
        let mut decoded: Option<Vec<Value>> = None;
        for ix in &mut self.ixs {
            let start = ix.dels.buf.len();
            let out = &mut ix.dels.buf;
            let put = match (&ix.ints, ints) {
                (Some(cols), true) => {
                    crate::storage::keys::put_u32(out, t.oid);
                    crate::storage::keys::put_u32(out, ix.bix.index.id);
                    // (Never NULL here, so the NULLs' place doesn't matter: `ints`.)
                    for &(j, desc, _) in cols {
                        crate::storage::keys::encode_index_int(out, self.vals[j], desc);
                    }
                    out.extend_from_slice(&key[8..]);
                    #[cfg(debug_assertions)]
                    {
                        let mut k = Vec::new();
                        put_entry_key(&mut k, t, &ix.bix, &super::scan::decode_table_row_need(t, bytes, need)?, key, ctx)?;
                        assert_eq!(&out[start..], &k[..], "an index entry's key made from the stored row");
                    }
                    true
                }
                _ => {
                    let row = match old {
                        Some(row) => row,
                        None => decoded.get_or_insert(super::scan::decode_table_row_need(t, bytes, need)?),
                    };
                    put_entry_key(out, t, &ix.bix, row, key, ctx)?
                }
            };
            if put {
                ix.dels.ends.push(out.len() as u32);
                self.bytes += out.len() - start + 32;
            }
        }
        Ok(())
    }

    /// Its deletions go in, as the transaction's deferred deletes would (`Txn::
    /// put_sorted_deletes`).
    fn put(&mut self, ctx: &ExecCtx) -> Result<()> {
        if self.bytes == 0 {
            return Ok(());
        }
        let mut keys: Vec<&[u8]> = Vec::with_capacity(self.rows.ends.len() + self.ixs.iter().map(|ix| ix.dels.ends.len()).sum::<usize>());
        keys.extend(self.rows.keys());
        // (Rows a table too small to be read in key order gave in heap order: `next_heap_ordered`.)
        if !keys.is_sorted() {
            crate::txn::sort_by_key_after(&mut keys, 8, |k| k);
        }
        for ix in &self.ixs {
            let mut ks: Vec<&[u8]> = ix.dels.keys().collect();
            // (An index in the table's key order, one on a column the rows were loaded in.)
            if !ks.is_sorted() {
                crate::txn::sort_by_key_after(&mut ks, 8, |k| k);
            }
            keys.extend(ks);
        }
        let r = ctx.txn.borrow_mut().put_sorted_deletes(keys, self.bytes);
        self.rows.clear();
        for ix in &mut self.ixs {
            ix.dels.clear();
        }
        self.bytes = 0;
        r
    }
}

/// Index `bix`'s entry key for row `row` (stored under `dkey`), as `delete_index_entries`
/// deletes it, appended to `out`: false when the row has none there (its predicate).
fn put_entry_key(out: &mut Vec<u8>, t: &Table, bix: &BoundIndex, row: &[Value], dkey: &[u8], ctx: &ExecCtx) -> Result<bool> {
    if bix.keys.iter().all(|k| matches!(k, Expr::Col(i, _) if *i < row.len()))
        && bix.index.columns.iter().all(|c| c.opclass < crate::catalog::FIRST_USER_OID)
    {
        if let Some(p) = &bix.predicate
            && !eval_bool(p, row, ctx)?
        {
            return Ok(false);
        }
        let vals = bix.keys.iter().map(|k| match k {
            Expr::Col(i, _) => &row[*i],
            _ => unreachable!(),
        });
        super::scan::index_entry_key_of(out, t, &bix.index, vals, dkey, &bix.colls);
        return Ok(true);
    }
    match index_values(bix, row, ctx)? {
        Some(vals) => {
            out.extend_from_slice(&index_entry_key(t, &bix.index, &vals, dkey, &bix.colls));
            Ok(true)
        }
        None => Ok(false),
    }
}

/// `BulkDelete::row` of its batch `buf`, `ends`.
fn row_at<'a>(buf: &'a [u8], ends: &[(u32, u32)], i: usize) -> (&'a [u8], &'a [u8]) {
    let start = if i == 0 { 0 } else { ends[i - 1].1 as usize };
    let (k, e) = ends[i];
    (&buf[start..k as usize], &buf[k as usize..e as usize])
}

/// The rows a bulk DELETE's batch takes.
const BULK_DELETE_BATCH: usize = 256;

/// Rows deleted in batches (`BulkDelete`), for tests.
pub static BULK_DELETE_ROWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl BulkDelete {
    fn of(plan: &DeletePlan, defer_entries: bool, seen: bool, capture: bool, ctx: &ExecCtx) -> Option<BulkDelete> {
        let t = &plan.table;
        // (Only a sequential scan of the table hands its rows with their keys: `each_keyed`.)
        let seq = matches!(&*plan.source, crate::sql::plan::Plan::Scan(s)
            if s.index.is_none() && matches!(s.access, crate::sql::plan::Access::Seq | crate::sql::plan::Access::Unplanned));
        if !seq
            || !defer_entries
            || seen
            || capture
            || plan.view
            || plan.inh
            || plan.sys
            || !plan.members.is_empty()
            || t.foreign.is_some()
            || trigger::wants_after(&plan.triggers, tt::DELETE, ctx)
            || (!t.temporary && ctx.txn.borrow().serializable_tracked())
        {
            return None;
        }
        let mut need = vec![false; t.columns.len()];
        for bix in &plan.indexes {
            if !super::scan::stores_entries(bix) {
                continue;
            }
            for e in bix.keys.iter().chain(&bix.predicate) {
                if !super::need::mark(e, &mut need) {
                    return None;
                }
            }
        }
        // (Types whose tuple's bytes a stored row's bound, each at most 16 more: a fixed size of
        // up to 8 bytes and its alignment, or a string's 4-byte length and alignment over its
        // stored tag and length.)
        let bounded = t.columns.iter().all(|c| {
            matches!(
                c.ty,
                DataType::Bool
                    | DataType::Int2
                    | DataType::Int4
                    | DataType::Int8
                    | DataType::Float4
                    | DataType::Float8
                    | DataType::Date
                    | DataType::Timestamp(_)
                    | DataType::Timestamptz(_)
                    | DataType::Text
                    | DataType::Varchar(_)
            )
        });
        let n = t.columns.len();
        let fixed = t.columns.iter().all(|c| c.not_null && !c.dropped && !c.virtual_gen).then(|| {
            t.columns.iter().try_fold(crate::catalog::relsize::tuple_header(n, false), |off, c| {
                let (len, align) = crate::catalog::relsize::type_layout(&c.ty);
                (len > 0).then(|| ((off + align - 1) & !(align - 1)) + len as usize)
            })
        });
        Some(BulkDelete {
            need,
            slack: bounded.then_some(32 + n.div_ceil(8) + 16 * n),
            fixed: fixed.flatten(),
            types: t.columns.iter().map(|c| c.ty.clone()).collect(),
            none: vec![false; t.columns.len()],
            toast_locked: std::cell::Cell::new(false),
            buf: Vec::new(),
            ends: Vec::with_capacity(BULK_DELETE_BATCH),
            dels: BulkDels::of(t, &plan.indexes, ctx),
        })
    }

    fn push(&mut self, key: &[u8], bytes: &[u8]) {
        self.buf.extend_from_slice(key);
        let k = self.buf.len() as u32;
        self.buf.extend_from_slice(bytes);
        self.ends.push((k, self.buf.len() as u32));
    }

    /// Row `i`'s key and stored bytes.
    fn row(&self, i: usize) -> (&[u8], &[u8]) {
        row_at(&self.buf, &self.ends, i)
    }

    fn clear(&mut self) {
        self.buf.clear();
        self.ends.clear();
    }

    /// Whether row `i`'s stored values went out of line in its tuple (`sizing::toast_gone_old`,
    /// sized from its stored bytes where they size it: under the threshold, none did).
    fn toast_gone(&self, t: &Table, bytes: &[u8], ctx: &ExecCtx) -> Result<bool> {
        let data = match super::scan::row_data_fast(bytes) {
            Some(d) => d,
            None => super::scan::row_data(bytes)?,
        };
        // (A row with every value in line and every column stored, its tuple under the
        // threshold by its bytes alone: not sized value by value.)
        if let Some(slack) = self.slack
            && bytes.len() + slack <= super::sizing::TOAST_THRESHOLD
            && !crate::storage::toast::has_external(bytes)
            && crate::storage::sst::get_varint(data, &mut 0).is_ok_and(|n| n as usize >= self.types.len())
        {
            debug_assert!(
                crate::storage::row::stored_tuple_len_with(data, &self.types, &self.none, |_, _, _| true)
                    .is_none_or(|len| len <= bytes.len() + self.slack.unwrap_or(0))
            );
            return Ok(false);
        }
        // (`toast::encode` keeps a value whose encoding is under 128 bytes in line.)
        let fits = |_: usize, _: u8, bytes: usize| bytes < 128;
        if crate::storage::row::stored_tuple_len_with(data, &self.types, &self.none, fits)
            .is_some_and(|len| len <= super::sizing::TOAST_THRESHOLD)
        {
            return Ok(false);
        }
        Ok(super::sizing::toast_gone_old(t, &decode_table_row(t, bytes)?, ctx))
    }
}

impl DeleteNode {
    fn recheck(&self) -> super::epq::Recheck<'_> {
        let p = &self.plan;
        super::epq::Recheck { ncols: p.table.columns.len(), asked: &p.recheck, source: &p.source, sys: p.sys }
    }

    /// Whether nothing the statement runs before it ends can read the deleted rows' index
    /// entries through the transaction's writes (its own snapshot doesn't see them): no
    /// BEFORE ROW trigger, RETURNING or anything volatile, so they can wait for its end
    /// (`Txn::defer_entry_delete`). And it is the statement's only part that writes: beside another (a WITH's, a
    /// rule's) it may meet a row that one has updated, which stays (heap_delete's TM_SelfModified).
    fn defers_entries(plan: &DeletePlan, ctx: &ExecCtx) -> bool {
        !plan.view
            && !ctx.after_running.get()
            && plan.returning.is_empty()
            && !trigger::any(&plan.triggers, true, true, tt::DELETE, ctx)
            && plan.members.iter().all(|m| !trigger::any(&m.triggers, true, true, tt::DELETE, ctx))
            && !crate::sql::paths::plan_volatile_deep(&plan.source)
    }

    pub fn new(plan: super::planref::PlanRef<DeletePlan>, ctx: &ExecCtx) -> Result<Self> {
        if plan.inh && reads_transition(&plan.triggers, tt::DELETE) && plan.members.iter().any(|m| m.table.foreign.is_some()) {
            return Err(crate::ext::postgres_fdw::modify::transition_error());
        }
        ctx.txn.borrow_mut().output_cid();
        if !plan.view {
            check_replica_identity(&plan.table, crate::catalog::pubsub::RiCmd::Delete, ctx)?;
            for m in &plan.members {
                check_replica_identity(&m.table, crate::catalog::pubsub::RiCmd::Delete, ctx)?;
            }
            let cat = ctx.catalog();
            let tables = std::iter::once(&plan.table).chain(plan.members.iter().map(|m| &m.table));
            if let Some(e) = tables.filter_map(|t| cat.fdw_modify_error(t, "delete from")).next() {
                return Err(e);
            }
        }
        let deferred = ctx.defer_after.replace(false);
        let capture = ctx.capture.replace(false);
        trigger::statement(&plan.triggers, &plan.table, true, tt::DELETE, &[], ctx)?;
        let trans = plan.inh && reads_transition(&plan.triggers, tt::DELETE);
        let source = super::nodes::open(&plan.source, ctx)?;
        let seen = (!rows_once(&plan.source)).then(Default::default);
        let defer_entries = Self::defers_entries(&plan, ctx);
        let bulk = BulkDelete::of(&plan, defer_entries, seen.is_some(), capture, ctx);
        Ok(DeleteNode {
            bulk,
            rewrite: None,
            defer_entries,
            uncounted: Vec::new(),
            plan,
            source,
            seen,
            after: Vec::new(),
            ordered: Vec::new(),
            captured: Vec::new(),
            trans,
            done: false,
            deferred,
            capture,
        })
    }

    /// An inheritance tree's AFTER events (see `UpdateNode::finish_tree`).
    fn finish_tree(&mut self, ctx: &ExecCtx) -> Result<()> {
        let p = &self.plan;
        let mut runs: Vec<trigger::Run> = Vec::new();
        let mut cur: Option<Owner> = None;
        for (o, a) in std::mem::take(&mut self.ordered) {
            if cur != Some(o) {
                cur = Some(o);
                let (trigs, table) = match o {
                    Owner::Member(m) => (&p.members[m].triggers, &p.members[m].table),
                    _ => (&p.triggers, &p.table),
                };
                runs.push(trigger::Run {
                    trigs,
                    table,
                    set_cols: &[],
                    rows: Vec::new(),
                    root: o == Owner::Root,
                });
            }
            runs.last_mut().expect("a run").rows.push(a);
        }
        trigger::fire_runs(
            &p.triggers,
            &p.table,
            &[tt::DELETE],
            &[],
            &self.captured,
            runs,
            ctx,
        )
    }
}

impl Node for DeleteNode {
    fn dml_table(&self) -> Option<Arc<Table>> {
        Some(self.plan.table.clone())
    }

    fn captures(&self) -> bool {
        trigger::has_transition(&self.plan.triggers, tt::DELETE)
    }

    fn take_captured(&mut self) -> Vec<AfterRow> {
        take_capture(&mut self.after)
    }

    fn add_captured(&mut self, rows: Vec<AfterRow>) {
        self.after.extend(rows);
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        let queue = trigger::take_queue(&self.plan.triggers, &mut self.after);
        trigger::fire_after(
            &self.plan.triggers,
            &self.plan.table,
            queue,
            &[tt::DELETE],
            &[],
            !stmt,
            stmt,
            ctx,
        )
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let r = self.next_rows(ctx);
        self.count_deleted(ctx);
        r
    }
}

impl DeleteNode {
    /// The rows deleted and not yet counted (`uncounted`) go into the statistics.
    fn count_deleted(&mut self, ctx: &ExecCtx) {
        for (rel, n) in self.uncounted.drain(..) {
            super::pgstat::count_delete(ctx, rel, n);
        }
    }

    fn next_rows(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if self.done {
            return Ok(None);
        }
        if let Some(bulk) = self.bulk.take()
            && self.delete_bulk(bulk, ctx)?
        {
            return self.finish(ctx);
        }
        loop {
            ctx.check()?;
            let Some(src) = self.source.next(ctx)? else {
                return self.finish(ctx);
            };
            if let Some(r) = self.delete_one(src, ctx)? {
                return Ok(Some(r));
            }
        }
    }

    /// The statement's rows in batches (`BulkDelete`), where its source hands them with their
    /// keys: false when it can't (nothing was read).
    fn delete_bulk(&mut self, mut bulk: BulkDelete, ctx: &ExecCtx) -> Result<bool> {
        let mut source = std::mem::replace(&mut self.source, Box::new(super::nodes::VecNode::new(Vec::new())));
        // The rows it leaves written as the table's file while it reads them, where the
        // compaction its deletions force would read the table again to write them
        // (`storage::rewrite`: a statement of its own snapshot, the table's files as they
        // have to be; it starts writing only once enough rows went).
        let rewriting: Rewriting = std::cell::RefCell::new({
            let rows = crate::storage::keys::index_prefix(self.plan.table.oid, 0);
            // (A deleted row's deletions: its own and one an index over all the rows.)
            let per_row = 1 + self.plan.indexes.iter().filter(|b| super::scan::stores_entries(b) && b.predicate.is_none()).count() as u64;
            let txn = ctx.txn.borrow();
            match ctx.snapshot() {
                Some(s) if !self.plan.table.temporary => txn.start_rewrite(&rows, &crate::storage::keys::prefix_end(&rows), s.ts(), per_row)?,
                _ => None,
            }
        });
        let mut left = Left(&rewriting);
        let rest: Option<&mut dyn super::Rest> = if rewriting.borrow().is_some() { Some(&mut left) } else { None };
        let r = source.each_keyed(
            &mut |key, row| match row {
                super::Stored::Bytes(bytes) => {
                    bulk.push(key, bytes);
                    if bulk.ends.len() >= BULK_DELETE_BATCH {
                        self.delete_batch(&mut bulk, &rewriting, ctx)?;
                    }
                    Ok(())
                }
                // (A row decoded: those before it first, in their order. Deleted the old
                // way, in the transaction's buffer: no rewrite.)
                super::Stored::Row(src) => {
                    self.delete_batch(&mut bulk, &rewriting, ctx)?;
                    if let Some(w) = rewriting.borrow_mut().as_mut() {
                        w.stop("a row deleted the old way");
                    }
                    self.delete_one(src, ctx).map(|_| ())
                }
                super::Stored::Cols(..) => Err(crate::error::internal("a scan's columns for a DELETE")),
            },
            rest,
            ctx,
        );
        self.source = source;
        match r? {
            Some(()) => {
                self.delete_batch(&mut bulk, &rewriting, ctx)?;
                bulk.dels.put(ctx)?;
                if let Some(w) = rewriting.into_inner() {
                    self.rewrite = w.finish_read();
                }
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Delete the batch's rows, in their order, as `delete_one` deletes each.
    fn delete_batch(&mut self, bulk: &mut BulkDelete, rewriting: &Rewriting, ctx: &ExecCtx) -> Result<()> {
        let r = self.delete_batch_rows(bulk, rewriting, ctx);
        bulk.clear();
        r
    }

    fn delete_batch_rows(&mut self, bulk: &mut BulkDelete, rewriting: &Rewriting, ctx: &ExecCtx) -> Result<()> {
        let n = bulk.ends.len();
        if n == 0 {
            return Ok(());
        }
        ctx.check()?;
        let t = self.plan.table.clone();
        let mode = super::scan::lock_mode(RowMark::Update);
        ctx.txn.borrow_mut().output_cid();
        let keys: Vec<&[u8]> = (0..n).map(|i| bulk.row(i).0).collect();
        // Locked in their order: those nothing can conflict with in one trip, the next one
        // alone (it may wait), and so on. A row locked: unchanged since the snapshot, or its
        // newer version (READ COMMITTED: deleted if it still passes the recheck).
        let mut gone: Vec<usize> = Vec::with_capacity(n);
        // (Each of `gone`'s place in the compact set when `lock_rows_compact` locked it.)
        let mut compact = Vec::with_capacity(n);
        let mut newer: Vec<(usize, Row)> = Vec::new();
        let mut placed = Vec::with_capacity(n);
        let mut i = 0;
        ctx.txn.borrow().room_for_row_locks(n)?;
        while i < n {
            placed.clear();
            let fast = ctx.txn.borrow_mut().lock_rows_compact(keys[i..].iter().copied(), mode, &mut placed);
            let (from, upto) = (i, i + fast);
            while i < n {
                let locked = if i < upto {
                    super::scan::after_lock(&t, keys[i], mode, Xltw::Delete, false, ctx)?
                } else if i == upto {
                    super::scan::lock_row_with(&t, keys[i], mode, Wait::Block, Xltw::Delete, false, ctx)?
                } else {
                    break;
                };
                match locked {
                    Locked::Gone | Locked::Skipped => {}
                    Locked::Later => return Err(triggered_change("deleted")),
                    Locked::Same => {
                        gone.push(i);
                        compact.push(placed.get(i - from).copied().filter(|_| i < upto));
                    }
                    Locked::Newer(bytes) => {
                        let mut read = decode_table_row(&t, bulk.row(i).1)?;
                        let recheck = self.recheck().newer(&mut read, (&t, None, keys[i]), &bytes, ctx)?;
                        if let Some(fresh) = recheck {
                            newer.push((gone.len(), fresh));
                            gone.push(i);
                            compact.push(placed.get(i - from).copied().filter(|_| i < upto));
                        }
                    }
                }
                i += 1;
            }
        }
        // (The rows' rewrite, `storage::rewrite`, holds none of the batch's rows: every one
        // has to go, unchanged since the snapshot, or the file would lose a row kept, or its
        // deletion leave a newer version behind.)
        if let Some(w) = rewriting.borrow_mut().as_mut() {
            match gone.len() == n && newer.is_empty() {
                true => w.deleted_rows(&keys),
                false => w.stop("a row changed since the snapshot"),
            }
            // (Deletions that make the compaction due at commit need no filters: their runs
            // are merged then, with or without the rewrite.)
            ctx.txn.borrow_mut().plain_entry_deletes(w.sure());
        }
        if gone.is_empty() {
            return Ok(());
        }
        let gone_keys: Vec<&[u8]> = gone.iter().map(|&i| keys[i]).collect();
        // heap_delete sets their xmax: writers of their unique keys wait for us now.
        ctx.txn.borrow_mut().rows_modified_compact(gone_keys.iter().copied().zip(compact.iter().copied()));
        let indexes = &self.plan.indexes;
        let mut was_gone = |j: usize| -> Result<bool> {
            if bulk.toast_locked.get() {
                return Ok(false);
            }
            let g = match newer.iter().find(|(at, _)| *at == j) {
                Some((_, fresh)) => super::sizing::toast_gone_old(&t, fresh, ctx),
                None => bulk.toast_gone(&t, bulk.row(gone[j]).1, ctx)?,
            };
            bulk.toast_locked.set(g);
            Ok(g)
        };
        // (Each row's tuple length from its stored bytes where they size it, else from its
        // values, and its stored TID: the page past the model it leaves a dead tuple on.)
        let mut sized = |j: usize| -> Result<(usize, Option<crate::catalog::heapsim::Tid>)> {
            let bytes = bulk.row(gone[j]).1;
            let data = super::scan::row_data_fast(bytes);
            // (A row stored before a column was added has fewer, and a shorter tuple.)
            let whole = || data.is_some_and(|d| crate::storage::sst::get_varint(d, &mut 0).is_ok_and(|n| n as usize >= bulk.types.len()));
            let len = match bulk.fixed.filter(|_| whole()).or_else(|| data.and_then(|d| crate::storage::row::stored_tuple_len(d, &bulk.types, &bulk.none))) {
                Some(len) => len,
                None => super::sizing::row_tuple_len(&t, &decode_table_row(&t, bytes)?, ctx),
            };
            Ok((len, super::scan::stored_tid(bytes)))
        };
        super::sizing::deleted_rows(&t, indexes, &gone_keys, &mut was_gone, &mut sized, ctx)?;
        // (Row logging starts with the transaction's id, which its first write takes: asked
        // once the batch's rows are locked.)
        let logged = crate::repl::log::logs_delete(&t, ctx);
        let mut next_newer = newer.iter().peekable();
        let BulkDelete { buf, ends, dels, need, .. } = &mut *bulk;
        for (j, &i) in gone.iter().enumerate() {
            let (key, bytes) = row_at(buf, ends, i);
            let fresh = match next_newer.peek() {
                Some((at, fresh)) if *at == j => {
                    next_newer.next();
                    Some(fresh)
                }
                _ => None,
            };
            // (A row as stored has nothing out of line; a newer version may.)
            if let Some(f) = fresh {
                super::toast::delete_row(key.to_vec(), Some(f), &mut ctx.txn.borrow_mut(), true)?;
            }
            dels.delete(&t, key, bytes, need, fresh.map(|f| &f[..]), ctx)?;
            if logged {
                match fresh {
                    Some(f) => crate::repl::log::delete(&t, f, ctx)?,
                    None => crate::repl::log::delete(&t, &decode_table_row(&t, bytes)?, ctx)?,
                }
            }
        }
        if dels.bytes >= ctx.txn.borrow().entry_deletes_run_bytes() {
            dels.put(ctx)?;
        }
        match self.uncounted.iter_mut().find(|u| u.0 == t.oid) {
            Some(u) => u.1 += gone.len() as i64,
            None => self.uncounted.push((t.oid, gone.len() as i64)),
        }
        ctx.processed.set(ctx.processed.get() + gone.len() as u64);
        BULK_DELETE_ROWS.fetch_add(gone.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// The source's rows are done: the statement's deferred deletes go in, then its AFTER
    /// triggers fire.
    fn finish(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        self.done = true;
        crate::ext::postgres_fdw::modify::flush_pending(ctx)?;
        crate::ext::postgres_fdw::modify::forget_member_rows();
        if self.defer_entries {
            ctx.txn.borrow_mut().flush_entry_deletes()?;
            // (Its deletions are in: the rows' rewrite goes with the commit.)
            if let Some(p) = self.rewrite.take() {
                ctx.txn.borrow_mut().keep_rewrite(p);
            }
            // (Before the AFTER triggers, which may read them.)
            self.count_deleted(ctx);
        }
        if self.plan.inh {
            trigger::batch(ctx, || self.finish_tree(ctx))?;
        } else if !self.deferred {
            trigger::batch(ctx, || {
                self.end(ctx, false)?;
                self.end(ctx, true)
            })?;
        }
        Ok(None)
    }

    /// Delete the source's row `src` (its columns, then its key): what RETURNING makes of
    /// it, if anything.
    fn delete_one(&mut self, mut src: Row, ctx: &ExecCtx) -> Result<Option<Row>> {
        let n = self.plan.table.columns.len();
        if self.plan.view {
            let t = self.plan.table.clone();
            let old: Row = src[..n].to_vec();
            if trigger::instead(&self.plan.triggers, &t, tt::DELETE, Some(&old), None, ctx)?
                .is_none()
            {
                return Ok(None);
            }
            ctx.processed.set(ctx.processed.get() + 1);
            if self.plan.returning.is_empty() {
                return Ok(None);
            }
            let src = with_old_new(src, self.plan.old_new, Some(&old), None);
            return Ok(Some(eval_all(&self.plan.returning, &src, ctx)?));
        }
        let dkey = key_of(&src[n])?;
        // (A member row its remote statement deleted already, `FdwPushdown::direct`.)
        if crate::ext::postgres_fdw::direct::is_member_key(&dkey) {
            if self.plan.returning.is_empty() {
                return Ok(None);
            }
            return Ok(Some(eval_all(&self.plan.returning, &src, ctx)?));
        }
        // The row is deleted from the table it is in: the one named, or a member.
        let member = member_at(&self.plan.members, |m| m.table.oid, &dkey);
        let (t, triggers, indexes, map, owner) = match member {
            Some(m) => {
                let mm = &self.plan.members[m];
                (&mm.table, &mm.triggers, &mm.indexes, Some(&mm.map[..]), Owner::Member(m))
            }
            None => (
                &self.plan.table,
                &self.plan.triggers,
                &self.plan.indexes,
                None,
                Owner::Root,
            ),
        };
        let t = t.clone();
        if self.seen.as_mut().is_some_and(|s| !s.insert(dkey.clone())) {
            return Ok(None);
        }
        let before = trigger::any(triggers, true, true, tt::DELETE, ctx);
        // (A deferring DELETE runs nothing that writes while it runs, and reads each row
        // once: no row it meets was written by it or by a later command.)
        match if self.defer_entries { SelfModified::No } else { self_modified(&dkey, ctx) } {
            SelfModified::No => {}
            SelfModified::ByThis => return Ok(None),
            // (Found locking the row for its BEFORE triggers: GetTupleForTrigger's.)
            SelfModified::ByLater => {
                return Err(triggered_change(if before { "updated" } else { "deleted" }));
            }
        }
        let mode = super::scan::lock_mode(RowMark::Update);
        let old: Row = match super::scan::lock_row_with(&t, &dkey, mode, Wait::Block, Xltw::Delete, !self.defer_entries, ctx)? {
            Locked::Gone | Locked::Skipped => return Ok(None),
            Locked::Later => return Err(triggered_change("deleted")),
            Locked::Same => match map {
                Some(map) => member_row(&t, map, &src, &dkey, ctx)?,
                None => src[..n].to_vec(),
            },
            Locked::Newer(bytes) => {
                let Some(fresh) = self.recheck().newer(&mut src, (&t, map, &dkey), &bytes, ctx)? else {
                    if let Some(s) = &mut self.seen {
                        s.remove(&dkey);
                    }
                    return Ok(None);
                };
                fresh
            }
        };
        if before && !trigger::before_delete(triggers, &t, &old, ctx)? {
            return Ok(None);
        }
        // (Only a BEFORE trigger, run since the check above, can have changed it.)
        match if before { self_modified(&dkey, ctx) } else { SelfModified::No } {
            SelfModified::No => {}
            SelfModified::ByThis => return Ok(None),
            SelfModified::ByLater => return Err(triggered_change("deleted")),
        }
        {
            // (A postgres_fdw table's statement returns what RETURNING and AFTER ROW
            // triggers read.)
            let back = t.foreign.is_some().then(|| {
                let exprs: Vec<&Expr> = self.plan.returning.iter().collect();
                let n = self.plan.table.columns.len();
                crate::ext::postgres_fdw::modify::Back::of(&t, &crate::ext::postgres_fdw::modify::tgtypes(triggers), tt::DELETE, &exprs, self.plan.sys.then_some(n + 1))
                    .with_old_new(&t, self.plan.old_new.as_ref(), &exprs)
            });
            match back {
                Some(back) if crate::ext::postgres_fdw::scan::is_postgres_fdw(&ctx.catalog(), &t) => {
                    foreign_delete_returning(&t, &dkey, back, map, &mut src, ctx)?
                }
                back => {
                    let _back = back.and_then(crate::ext::postgres_fdw::modify::with_back);
                    delete_row_with(&t, indexes, &dkey, &old, self.defer_entries, ctx)?;
                    if self.defer_entries {
                        match self.uncounted.iter_mut().find(|u| u.0 == t.oid) {
                            Some(u) => u.1 += 1,
                            None => self.uncounted.push((t.oid, 1)),
                        }
                    }
                }
            }
        }
        if self.plan.inh {
            if trigger::any(triggers, true, false, tt::DELETE, ctx) {
                self.ordered.push((
                    owner,
                    AfterRow {
                        event: tt::DELETE,
                        old: Some(old.clone()),
                        ..Default::default()
                    },
                ));
            }
            if self.trans {
                self.captured.push(AfterRow {
                    event: tt::DELETE,
                    old: Some(match map {
                        Some(map) => crate::sql::plan::row_as_parent(map, &old),
                        None => old.clone(),
                    }),
                    ..Default::default()
                });
            }
        } else {
            if trigger::wants_after(triggers, tt::DELETE, ctx) {
                self.after.push(AfterRow {
                    event: tt::DELETE,
                    old: Some(old.clone()),
                    ..Default::default()
                });
            }
            if self.capture {
                self.after.push(AfterRow {
                    event: tt::DELETE | trigger::CAPTURE,
                    old: Some(old.clone()),
                    ..Default::default()
                });
            }
        }
        ctx.processed.set(ctx.processed.get() + 1);
        if self.plan.returning.is_empty() {
            return Ok(None);
        }
        // The deleted version's xmax is this transaction.
        if self.plan.sys && src.len() > n + 4 {
            let xid = ctx.txn.borrow_mut().cur_xid();
            src[n + 4] = Value::Oid(xid as u32);
        }
        let old = image(
            &src,
            n,
            self.plan.old_new.is_some_and(|o| o.sys).then_some(n + 1),
        );
        let src = with_old_new(src, self.plan.old_new, Some(&old), None);
        Ok(Some(eval_all(&self.plan.returning, &src, ctx)?))
    }
}

/// A row's `n` columns, then its system columns when they're at `sys`.
pub(super) fn image(row: &[Value], n: usize, sys: Option<usize>) -> Row {
    let mut r = row[..n].to_vec();
    if let Some(p) = sys {
        r.extend_from_slice(&row[p..p + NUM_SYS_COLS]);
    }
    r
}

/// RETURNING old / new: the row RETURNING sees, padded to its width, then the old and the
/// new row, each followed by a flag saying it exists.
pub(super) fn with_old_new(
    mut row: Row,
    on: Option<OldNew>,
    old: Option<&[Value]>,
    new: Option<&[Value]>,
) -> Row {
    let Some(on) = on else { return row };
    row.resize(on.width, Value::Null);
    for r in [old, new] {
        match r {
            Some(r) => {
                row.extend(r.iter().take(on.ncols).cloned());
                row.resize(row.len() + on.ncols.saturating_sub(r.len()), Value::Null);
                row.push(Value::Bool(true));
            }
            None => {
                row.resize(row.len() + on.ncols, Value::Null);
                row.push(Value::Bool(false));
            }
        }
    }
    row
}

/// TRUNCATE: delete every row and index entry of a table.
pub fn truncate(t: &Arc<Table>, ctx: &ExecCtx) -> Result<()> {
    truncate_rows(t, ctx)?;
    super::sizing::truncated(t, &ctx.sess.db);
    super::sizing::indexes_emptied(t, ctx);
    Ok(())
}

/// Delete the stored rows and entries. ALTER defers resetting the heap
/// layout until all row conversions and index keys have succeeded.
pub(crate) fn truncate_rows(t: &Table, ctx: &ExecCtx) -> Result<()> {
    delete_table_entries(t, ctx)?;
    reset_heap(t, ctx)
}

/// DROP can cover every index file, including abandoned native builds.
pub(crate) fn drop_storage(t: &Arc<Table>, ctx: &ExecCtx) -> Result<()> {
    let start = crate::storage::keys::index_prefix(t.oid, 0);
    ctx.txn.borrow_mut().delete_range(start, super::toast::table_end(t.oid))?;
    reset_heap(t, ctx)?;
    super::sizing::truncated(t, &ctx.sess.db);
    super::sizing::indexes_emptied(t, ctx);
    Ok(())
}

/// A table that survives a TRUNCATE or rewrite can get new native indexes
/// before commit. Their store writes precede the commit's range deletions.
/// Cover only the heap, TOAST and existing built-in indexes. Native methods
/// retire their old files when given new ones (`Ddl::rebuild_am_index`).
pub(crate) fn delete_table_entries(t: &Table, ctx: &ExecCtx) -> Result<()> {
    use crate::storage::keys::{index_prefix, prefix_end};
    let cat = ctx.catalog();
    let mut txn = ctx.txn.borrow_mut();
    let mut start = index_prefix(t.oid, 0);
    let end = index_prefix(t.oid, 1);
    // Older engines emitted a whole-table marker at the heap's start.
    // Recovery keeps only the newest marker per start. Until the wider
    // one is retired, don't narrow it and expose previously deleted keys.
    let marker = crate::storage::rdel::marker_key(&start);
    if txn.get_latest_raw(&marker)?.is_some_and(|prev| prev.as_ref() > end.as_slice()) {
        // Every heap key has a row id or primary key past the prefix.
        // Its first possible suffix gives the heap its own marker without
        // point deletes conflicting with rows newer than our snapshot.
        start.push(0);
    }
    txn.delete_range(start, end)?;
    txn.delete_range(crate::storage::toast::prefix(t.oid), super::toast::table_end(t.oid))?;
    for oid in t.indexes.iter().chain(&t.pkey_index) {
        if let Some(ix) = cat.index(*oid)
            && ix.id != 0 && !crate::ext::index_am::is_native(&cat, &ix.method)
        {
            let start = index_prefix(t.oid, ix.id);
            txn.delete_range(start.clone(), prefix_end(&start))?;
        }
    }
    Ok(())
}

/// Delete the heap's version locks and evict cached index entries.
pub(crate) fn reset_heap(t: &Table, ctx: &ExecCtx) -> Result<()> {
    // (And the xmax kept for its versions: `multixact::XMAX_PREFIX`.)
    let (a, b) = crate::txn::multixact::xmax_range(t.oid);
    ctx.txn.borrow_mut().delete_range(a, b)?;
    // (Its indexes' cached entries go with their records: `index_am::evict`.)
    crate::ext::index_am::evict(ctx.sess.db.instance, &crate::storage::keys::index_prefix(t.oid, 0)[..4]);
    Ok(())
}
