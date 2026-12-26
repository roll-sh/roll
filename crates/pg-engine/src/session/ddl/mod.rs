//! DDL: schema changes run inside the transaction. Each statement edits a copy of the catalog
//! and stores it in the transaction, so DDL commits or rolls back with everything else.

mod am_index;
mod am_measure;
mod composite;
mod inherit;
mod objects;
mod partition;
mod privs;
pub(crate) use objects::EXTENSIONS;
mod aggregate;
mod catalog_dml;
mod description_dml;
pub(crate) use description_dml::{is_pg_description_dml, pg_description_dml};
pub(crate) use catalog_dml::{
    apply_depend_update, catalog_dml_query, depend_update_query, is_pg_class_update, is_pg_depend_delete,
    is_pg_depend_insert, is_pg_depend_update, merge_pg_class,
    might_merge_pg_class, pg_depend_dml,
};
mod collation;
pub(crate) mod database;
mod analyze;
mod domain;
mod basetype;
mod opclass;
mod operator;
mod policy;
mod rights;
mod rule;
pub(crate) mod event_trigger;
pub(crate) mod extension;
mod stats;
pub(crate) mod stats_import;
mod table;
mod trigger;
mod userobj;
mod fdw;
pub(crate) use fdw::closest_match;
mod foreign;
mod give;
mod publication;
mod subscription;
mod tblspc;
pub(crate) mod temp;
pub(crate) mod stored;
#[cfg(test)]
mod stored_tests;
mod tsearch;
mod vacuum;
#[doc(hidden)]
pub use vacuum::MEASURED_FROM_ROWS;
pub use vacuum::apply_rewrite_views;
mod vacreport;
mod parbuild;
mod idxprogress;
mod reindexcc;

pub(crate) use stored::mentions;
pub(crate) use table::rowid_sequence;

use crate::catalog::{Catalog, Relation, Table};
use crate::error::{Error, Result, code};
use crate::exec::scan::decode_table_row;
use crate::exec::{ExecCtx, Row};
use crate::sql::binder::Binder;
use crate::sql::binder::ast::inner;
use crate::storage::keys::{index_prefix, prefix_end};
use crate::session::maintain::AsOwner;
use crate::txn::TxnState;
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::sync::Arc;

const NAMESPACE_CLASS: u32 = 2615;
const TYPE_CLASS: u32 = 1247;
const PROC_CLASS: u32 = 1255;
const FDW_CLASS: u32 = 2328;
pub(crate) const ROLE_CLASS: u32 = 1260;
/// pg_auth_members (role memberships, shared).
pub(super) const AUTH_MEMBERS_CLASS: u32 = 1261;

/// What `lock_references` locks of an object (`class`, `oid`) that others may refer to, a type by the one that is dropped for it; None: of
/// a kind nothing refers to, or initdb's.
fn locked_as(c: &Catalog, class: u32, oid: u32) -> Option<(u32, u32)> {
    match class {
        TYPE_CLASS => type_behind(c, oid).map(|t| (class, t)),
        NAMESPACE_CLASS | PROC_CLASS | FDW_CLASS => Some((class, oid)).filter(|_| oid >= crate::catalog::FIRST_USER_OID),
        _ => lockable(c, class, oid).filter(|there| *there).map(|_| (class, oid)),
    }
}

/// The kinds of objects `expression_references` locks beside functions and types, and what they are called.
const LOCKABLE: [(u32, &str); 9] = [
    (crate::catalog::depend::OPERATOR, "operator"),
    (crate::catalog::depend::OPCLASS, "operator class"),
    (crate::catalog::depend::OPFAMILY, "operator family"),
    (crate::catalog::depend::COLLATION, "collation"),
    (crate::catalog::depend::TSCONFIG, "text search configuration"),
    (crate::catalog::depend::TSDICT, "text search dictionary"),
    (crate::catalog::depend::SERVER, "foreign server"),
    (crate::catalog::depend::LANGUAGE, "language"),
    (crate::catalog::depend::AM, "access method"),
];

/// How many made objects of the `LOCKABLE` kinds `c` has.
fn lockables(c: &Catalog) -> usize {
    c.operators.len() + c.opclasses.len() + c.opfamilies.len() + c.collations.len() + c.ts_configs.len() + c.ts_dicts.len() + c.servers.len() + c.languages.len() + c.access_methods.len()
}

/// Whether `c` has object `oid` of a `LOCKABLE` kind (None: of another).
fn lockable(c: &Catalog, class: u32, oid: u32) -> Option<bool> {
    use crate::catalog::depend as d;
    Some(match class {
        d::OPERATOR => c.operators.contains_key(&oid),
        d::OPCLASS => c.opclasses.contains_key(&oid),
        d::OPFAMILY => c.opfamilies.contains_key(&oid),
        d::COLLATION => c.collations.contains_key(&oid),
        d::TSCONFIG => c.ts_configs.contains_key(&oid),
        d::TSDICT => c.ts_dicts.contains_key(&oid),
        d::SERVER => c.servers.contains_key(&oid),
        d::LANGUAGE => c.languages.contains_key(&oid),
        d::AM => c.access_methods.contains_key(&oid),
        _ => return None,
    })
}

/// The user type of `c` that goes when `oid` does, which DROP TYPE locks: itself, an array's element
/// type, a multirange's range type. (None: a built-in type, or one `c` doesn't have.)
fn type_behind(c: &Catalog, oid: u32) -> Option<u32> {
    if oid < crate::catalog::FIRST_USER_OID {
        return None;
    }
    if c.enums.contains_key(&oid) || c.composites.contains_key(&oid) || c.ranges.contains_key(&oid) || c.domains.contains_key(&oid) || c.base_types.contains_key(&oid) {
        return Some(oid);
    }
    (c.enums.values().map(|e| (e.oid, [e.array_oid, 0, 0])))
        .chain(c.composites.values().map(|t| (t.oid, [t.array_oid, 0, 0])))
        .chain(c.domains.values().map(|d| (d.oid, [d.array_oid, 0, 0])))
        .chain(c.base_types.values().map(|b| (b.ty.oid, [b.ty.array_oid, 0, 0])))
        .chain(c.ranges.values().map(|r| (r.oid, [r.array_oid, r.multi_oid, r.multi_array_oid])))
        .find(|(_, of)| of.contains(&oid))
        .map(|x| x.0)
        // (A table's or view's row type.)
        .or_else(|| {
            let (schema, name, _) = c.user_type_name(oid)?;
            let rel = c.relation_entry(schema, name)?.1;
            c.tables.get(&rel).map(|t| t.rowtype).or_else(|| c.views.get(&rel).map(|v| v.rowtype))
        })
}

thread_local! {
    /// While a client's utility statement runs on this thread: whether it is inside a
    /// transaction block. None: not at top level (inside a function).
    static TOP_LEVEL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Whether a REINDEX on this thread is `building_unchecked`.
    static BUILD_UNCHECKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`'s language validator, called by name.
pub(crate) fn validate_body(ctx: &ExecCtx, f: &crate::catalog::Function) -> Result<()> {
    Ddl::new(ctx, "").validate_by_name(f)
}

/// Run `f`, whose REINDEX of a unique index builds it with the duplicates its rows hold and leaves
/// it INVALID but ready: no query reads it, but writers keep it up and new rows are checked
/// against it (as a CREATE UNIQUE INDEX CONCURRENTLY has it before its validation).
pub(crate) fn building_unchecked<T>(f: impl FnOnce() -> T) -> T {
    let _g = crate::scoped::set(&BUILD_UNCHECKED, true, "ddl::BUILD_UNCHECKED");
    f()
}

/// Run `f` as a client's top-level utility statement, `in_block` or not.
pub(crate) fn run_top_level<T>(in_block: bool, f: impl FnOnce() -> T) -> T {
    let _g = crate::scoped::set(&TOP_LEVEL, Some(in_block), "ddl::TOP_LEVEL");
    f()
}

/// Run `f` as a utility statement inside a function (not at top level).
pub(crate) fn run_nested<T>(f: impl FnOnce() -> T) -> T {
    let _g = crate::scoped::set(&TOP_LEVEL, None, "ddl::TOP_LEVEL.nested");
    f()
}

/// The flags not at rest (`scoped::unsettled_for_test`).
pub(crate) fn unsettled(out: &mut Vec<&'static str>) {
    extension::unsettled(out);
    if TOP_LEVEL.get().is_some() {
        out.push("ddl::TOP_LEVEL");
    }
    if BUILD_UNCHECKED.get() {
        out.push("ddl::BUILD_UNCHECKED");
    }
}

/// PreventInTransactionBlock: `what` runs only at top level, outside a transaction block.
pub(crate) fn prevent_in_block(what: &str) -> Result<()> {
    match TOP_LEVEL.with(|t| t.get()) {
        Some(false) => Ok(()),
        Some(true) => Err(Error::new(
            code::ACTIVE_SQL_TRANSACTION,
            format!("{what} cannot run inside a transaction block"),
        )),
        None => Err(Error::new(
            code::ACTIVE_SQL_TRANSACTION,
            format!("{what} cannot be executed from a function"),
        )),
    }
}

/// Run one DDL (or other utility) statement; returns the command tag.
/// `sql` is the statement's text, for positions inside function bodies ("" when unknown).
pub fn execute(ctx: &ExecCtx, node: &NodeEnum, sql: &str) -> Result<String> {
    execute_typed(ctx, node, sql, &[])
}

/// `execute` of an EXECUTE ... USING: the context's parameters have these types.
pub fn execute_typed(ctx: &ExecCtx, node: &NodeEnum, sql: &str, params: &[crate::types::DataType]) -> Result<String> {
    crate::session::maintain::check_utility(ctx.sess, node)?;
    match node {
        NodeEnum::NotifyStmt(s) => {
            crate::notify::check(&s.conditionname, &s.payload)?;
            ctx.txn.borrow_mut().notify(&s.conditionname, &s.payload);
            return Ok("NOTIFY".into());
        }
        NodeEnum::ListenStmt(s) => {
            ctx.sess
                .listen_actions
                .borrow_mut()
                .push((true, Some(s.conditionname.clone())));
            return Ok("LISTEN".into());
        }
        NodeEnum::UnlistenStmt(s) => {
            // (Async_Unlisten: a backend that couldn't be listening queues nothing.)
            if !ctx.sess.listen_actions.borrow().is_empty() || ctx.sess.ever_listened.get() {
                ctx.sess.listen_actions.borrow_mut().push((
                    false,
                    (!s.conditionname.is_empty()).then(|| s.conditionname.clone()),
                ));
            }
            return Ok("UNLISTEN".into());
        }
        // SET in a routine (EXECUTE, a SQL function's body, an extension script): the
        // statements after it see the value.
        NodeEnum::VariableSetStmt(s) => {
            crate::session::routine_set(ctx, s)?;
            return Ok("SET".into());
        }
        NodeEnum::ConstraintsSetStmt(s) => {
            crate::session::set_constraints(ctx, s)?;
            return Ok("SET CONSTRAINTS".into());
        }
        _ => {}
    }
    if let Some(r) = crate::session::cursor::spi_cursor_stmt(ctx, node, sql, &[]) {
        return r;
    }
    crate::sql::binder::note_catalog(&ctx.catalog());
    // Event triggers fire around the command (ddl_command_start, sql_drop, ddl_command_end).
    let evt = event_trigger::begin(ctx, node)?;
    // (What a CLUSTER held for the commit goes in first, but for an index build or
    // another CLUSTER: the statement reads the table, or changes it, as it is then.)
    if !matches!(node, NodeEnum::ClusterStmt(_) | NodeEnum::IndexStmt(_) | NodeEnum::ReindexStmt(_)) {
        apply_rewrite_views(ctx, None)?;
    }
    let mut d = Ddl::new(ctx, sql);
    d.params = params.to_vec();
    // REINDEX rebuilds before its per-table commit. CLUSTER and REFRESH
    // rebuild as the relation owner. VACUUM FULL rebuilds in index order.
    let am_before = match node {
        NodeEnum::ReindexStmt(_) | NodeEnum::ClusterStmt(_) | NodeEnum::RefreshMatViewStmt(_)
        | NodeEnum::VacuumStmt(_) => Vec::new(),
        _ => d.am_index_storage(),
    };
    let latest = LatestReads::begin(ctx, node);
    let tag = d.run(node).and_then(|t| d.rebuild_renewed_am_indexes(&am_before).map(|_| t));
    drop(latest);
    let tag = match tag {
        Ok(t) => t,
        Err(e) => {
            if let Some(b) = evt {
                event_trigger::abort(b);
            }
            return Err(e);
        }
    };
    if let Some(b) = evt {
        event_trigger::finish(ctx, b, node)?;
    }
    Ok(tag)
}

/// A statement that builds indexes, rewrites tables or checks their rows reads what
/// PostgreSQL's do (`Txn::begin_latest_reads`): the newest committed rows, as its index builds
/// (SnapshotAny), rewrites and validations (GetLatestSnapshot) and ANALYZE's sample
/// (acquire_sample_rows) read them, also in a REPEATABLE READ or SERIALIZABLE transaction.
struct LatestReads<'c, 'a>(Option<&'c ExecCtx<'a>>);

impl<'c, 'a> LatestReads<'c, 'a> {
    fn begin(ctx: &'c ExecCtx<'a>, node: &NodeEnum) -> Self {
        use NodeEnum as N;
        let reads = match node {
            N::IndexStmt(_) | N::ReindexStmt(_) | N::ClusterStmt(_) | N::VacuumStmt(_) | N::AlterTableStmt(_) | N::AlterDomainStmt(_) => true,
            // (CREATE TABLE ... PARTITION OF checks the default partition's rows.)
            N::CreateStmt(c) => c.partbound.is_some(),
            _ => false,
        };
        LatestReads((reads && ctx.txn.borrow_mut().begin_latest_reads()).then_some(ctx))
    }

    /// Until it drops, what is committed now is read.
    fn now(ctx: &'c ExecCtx<'a>) -> Self {
        LatestReads(ctx.txn.borrow_mut().begin_latest_reads().then_some(ctx))
    }
}

impl Drop for LatestReads<'_, '_> {
    fn drop(&mut self) {
        if let Some(ctx) = self.0 {
            ctx.txn.borrow_mut().end_latest_reads();
        }
    }
}

/// `execute`, for a statement whose `$n` (with these types) are the context's parameters.
pub fn execute_with_params(
    ctx: &ExecCtx,
    node: &NodeEnum,
    params: &[crate::types::DataType],
    param_domains: &[(usize, u32)],
) -> Result<String> {
    let mut d = Ddl::new(ctx, "");
    d.params = params.to_vec();
    d.param_domains = param_domains.to_vec();
    d.run(node)
}

/// CreateTableAsRelExists: EXPLAIN of CREATE TABLE AS checks its target before planning;
/// true (after a notice) when IF NOT EXISTS finds it taken.
pub fn ctas_rel_exists(ctx: &ExecCtx, s: &pb::CreateTableAsStmt) -> Result<bool> {
    let Some(rv) = s.into.as_ref().and_then(|i| i.rel.as_ref()) else {
        return Ok(false);
    };
    let d = Ddl::new(ctx, "");
    // (The query was analyzed before: what is wrong with it comes first.)
    if let Some(q) = s.query.as_deref().filter(|q| !matches!(inner(q), Some(NodeEnum::ExecuteStmt(_))))
        && !matches!(ctx.unheard(|| d.target_exists(rv, true)), Ok(false))
    {
        let mut b = d.query_binder();
        b.unplanned = true;
        b.bind_statement(q).map(drop).or_else(|e| if e.code == code::UNDEFINED_PARAMETER { Ok(()) } else { Err(e) })?;
    }
    d.target_exists(rv, s.if_not_exists)
}

/// PROC_IN_SAFE_IC for the transaction that took it (a concurrent build's on plain columns), or
/// a plain VACUUM's PROC_IN_VACUUM: others' WaitForOlderSnapshots skip it until this drops,
/// on an error's return too.
pub(super) struct SafeIc(Arc<crate::txn::xids::Xids>, u64);

impl SafeIc {
    /// None when `on` is false.
    pub(super) fn mark(d: &Ddl, on: bool) -> Option<SafeIc> {
        on.then(|| {
            let xids = d.ctx.sess.db.xids().clone();
            let owner = d.ctx.txn.borrow().id;
            xids.set_safe_ic(owner, true);
            SafeIc(xids, owner)
        })
    }
}

impl Drop for SafeIc {
    fn drop(&mut self) {
        self.0.set_safe_ic(self.1, false);
    }
}

/// Relations a statement's session holds beyond its transactions (`Ddl::session_locks`),
/// released as this drops.
pub(super) struct SessionLocks {
    db: Arc<crate::txn::Database>,
    owner: u64,
    keys: Vec<(Vec<u8>, crate::txn::locks::LockMode)>,
}

impl Drop for SessionLocks {
    fn drop(&mut self) {
        for (k, m) in self.keys.drain(..) {
            self.db.locks.release(&k, self.owner, m);
        }
    }
}

/// shdepLockAndCheckObject: role `oid`, which an object of the transaction is to refer to, is locked
/// against DROP ROLE, and still there. (Not one that initdb made.)
pub(crate) fn lock_role(ctx: &ExecCtx, oid: u32) -> Result<()> {
    if oid < crate::catalog::FIRST_USER_OID {
        return Ok(());
    }
    let key = crate::txn::locks::object_key(0, ROLE_CLASS, oid, 0);
    ctx.sess.cluster.lock_shared(&mut ctx.txn.borrow_mut(), &key, crate::txn::locks::LockMode::AccessShare)?;
    if ctx.txn.borrow().with_catalog(|c| c.roles.contains_key(&oid)) {
        return Ok(());
    }
    Err(Error::new(code::UNDEFINED_OBJECT, format!("role {oid} was concurrently dropped")))
}

pub(crate) struct Ddl<'c, 'a> {
    pub ctx: &'c ExecCtx<'a>,
    /// LOCK TABLE ... NOWAIT: the relation locks it takes don't wait.
    pub lock_nowait: bool,
    pub cat: Catalog,
    /// The catalog `cat` holds this command's edits against: the one the transaction had when
    /// `cat` was copied from it, last took in what others committed, or was saved. Not the one
    /// the statement reads now: a lock taken since (`Txn::accept_catalog`) moved that on to what
    /// other sessions committed meanwhile, and a relation one of them dropped, still in `cat`,
    /// read as this command's: its column types locked and found dropped ("referenced type was
    /// concurrently dropped"), a TOAST table or default privileges given to it, which the
    /// commit's merge then found changed here and dropped there ("could not serialize access
    /// due to concurrent schema change"), on DDL of unrelated objects (grouped regress).
    synced: Arc<Catalog>,
    /// The schemas names are looked up in: the statement's, worked out again as `refresh_catalog` takes in what others
    /// committed (a schema closed or opened to the caller while a lock was waited for).
    path: crate::catalog::names::LivePath,
    pub sql: &'c str,
    /// The types of `$n` in the statement (CREATE TABLE AS EXECUTE: the prepared one's).
    pub params: Vec<crate::types::DataType>,
    /// Those of them of a domain type (the prepared statement's `param_oids`): a bare `$n`
    /// is a column of the domain.
    pub param_domains: Vec<(usize, u32)>,
    /// Changing a typed table as part of ALTER TYPE ... CASCADE (its own column changes are
    /// refused otherwise).
    pub typed_cascade: bool,
    /// ALTER TYPE ... DROP ATTRIBUTE is dropping what depends on the attribute
    /// (`drop_objects`): it installs the type's new fields and rewrites the stored rows
    /// itself, once, when all its commands are done, so the attribute's own removal
    /// (`Dep::Attribute`) leaves the rows alone.
    /// (The type it alters, by oid: an attribute of another type the cascade reaches, one of
    /// a view's row type with the view reading the dropped attribute, has its rows rewritten
    /// there as in any cascade.)
    pub altering_attributes: Option<u32>,
    /// OIDs taken ahead for the sequences of the table being created (Postgres creates them
    /// before the table).
    pub seq_oids: std::collections::VecDeque<u32>,
    /// ALTER TABLE ONLY: subcommands don't recurse to inheriting children.
    pub only: bool,
    /// Tables the ALTER TABLE rewrites into a new heap, which happens at its end
    /// (ATRewriteTables).
    pub rewrites: Vec<u32>,
    /// Why each table in `rewrites` is rewritten (AT_REWRITE_* bits, for table_rewrite
    /// event triggers).
    pub rewrite_why: Vec<(u32, i32)>,
    /// Tables a rewrite of this ALTER laid out afresh as it wrote them (heap order, each row
    /// with its new heap TID), with what the layout read of the table (`Ddl::rewrite`): the
    /// end of the ALTER doesn't lay them out again while it reads the same.
    pub laid_out: Vec<(u32, Arc<Table>)>,
    /// The rows of a table in `laid_out` keyed by row ids, as its rewrite wrote them (data
    /// key and row, in key order, which is the heap's): what the end of the ALTER measures
    /// it and its indexes from (`reindexed`), instead of reading and decoding them again.
    pub laid_out_rows: Vec<(u32, table::RewrittenRows)>,
    /// What ALTER COLUMN TYPE re-creates (ATPostAlterTypeCleanup), per altered table in
    /// work-queue order: the constraints (owner table, oid) in changedConstraintOids order,
    /// and the plain indexes.
    pub type_rebuilds: Vec<table::TypeRebuild>,
    /// The indexes among them that don't keep their file, by table: an invalid one is built (at the
    /// end), and an exclusion constraint's rows are checked again.
    pub type_built: Vec<(u32, u32)>,
    /// Extended statistics ALTER COLUMN TYPE re-creates (in the last pass).
    /// (Each with its expressions as they printed under the old types.)
    pub stat_rebuilds: Vec<(u32, Vec<String>)>,
    /// Definitions elsewhere that read a field of the row type an ALTER .. TYPE changes, as they printed before.
    pub(super) row_readers: Vec<(stored::RowReader, String)>,
    /// The CHECKs among them (table, constraint), whose rows are looked at again.
    pub(super) checks_again: Vec<(u32, u32)>,
    /// CREATE FOREIGN TABLE: what the table `create_table` makes is (taken by it).
    pub creating_foreign: Option<crate::catalog::ForeignTableDef>,
    /// CREATE TABLE: generated columns whose expressions are checked once every column
    /// exists (column name, expression as written).
    pub defer_generated: Option<Vec<(String, pb::Node)>>,
    /// CREATE TABLE: column defaults, cooked once the relation exists (cookDefault in
    /// AddRelationNewConstraints): (column, expression as written, its type).
    pub defer_defaults: Option<Vec<(String, pb::Node, crate::types::DataType)>>,
    /// ALTER COLUMN TYPE: NOTICEs of constraints made anew merging with a child's, sent
    /// once the statement's constraints are all back (ATPostAlterTypeCleanup).
    pub merge_notices: Vec<String>,
    /// An ALTER TABLE of several ALTER COLUMN TYPEs (and DROP COLUMNs): the table as the
    /// statement found it, which every USING reads, and the conversions (column, over that
    /// row) made in its one rewrite at the end (ATRewriteTable).
    pub combined_types: Option<(Arc<crate::catalog::Table>, Vec<(usize, crate::sql::expr::Expr)>)>,
    /// ALTER COLUMN TYPE: the definitions that use the columns, as they printed under the old
    /// types, stored anew once the new ones are all in place (`Ddl::store_reprints`).
    pub(super) reprints: Vec<(stored::Reprint, String)>,
    /// ATTACH PARTITION matching the partition's indexes to its parent's
    /// (AttachPartitionEnsureIndexes): an invalid one isn't taken. (CREATE INDEX on the
    /// parent takes it, and is invalid itself then.)
    pub attaching: bool,
    /// The oldest row xmin at or past the table's frozen xid that VACUUM's measure of it saw:
    /// (table, that frozen xid, the xmin; u64::MAX: none), so `advance_frozen_xid` doesn't
    /// read the table again; with a TOAST table, the same of the rows with values stored out
    /// of line (its frozen xid, the xmin).
    pub measured_xmin: std::cell::Cell<Option<(u32, u64, u64, Option<(u64, u64)>)>>,
    /// What the last lazy VACUUM's measure of a table found, for VACUUM VERBOSE's report:
    /// (table, its report, its TOAST table's).
    pub vacuumed: Option<(u32, crate::exec::sizing::VacuumReport, Option<crate::exec::sizing::VacuumReport>)>,
    /// The rows the last ANALYZE's sample takes at most (acquire_sample_rows' targrows).
    pub targrows: usize,
}

/// The command `$from` is, with the context `$ctx`.
macro_rules! moved {
    ($from:expr, $ctx:expr, $sql:expr) => {
        Ddl {
            ctx: $ctx,
            sql: $sql,
            lock_nowait: std::mem::take(&mut $from.lock_nowait),
            cat: std::mem::take(&mut $from.cat),
            synced: $from.synced.clone(),
            path: $ctx.live_path(),
            params: std::mem::take(&mut $from.params),
            param_domains: std::mem::take(&mut $from.param_domains),
            typed_cascade: std::mem::take(&mut $from.typed_cascade),
            altering_attributes: std::mem::take(&mut $from.altering_attributes),
            seq_oids: std::mem::take(&mut $from.seq_oids),
            only: std::mem::take(&mut $from.only),
            rewrites: std::mem::take(&mut $from.rewrites),
            rewrite_why: std::mem::take(&mut $from.rewrite_why),
            laid_out: std::mem::take(&mut $from.laid_out),
            laid_out_rows: std::mem::take(&mut $from.laid_out_rows),
            type_rebuilds: std::mem::take(&mut $from.type_rebuilds),
            type_built: std::mem::take(&mut $from.type_built),
            stat_rebuilds: std::mem::take(&mut $from.stat_rebuilds),
            row_readers: std::mem::take(&mut $from.row_readers),
            checks_again: std::mem::take(&mut $from.checks_again),
            creating_foreign: std::mem::take(&mut $from.creating_foreign),
            defer_generated: std::mem::take(&mut $from.defer_generated),
            defer_defaults: std::mem::take(&mut $from.defer_defaults),
            merge_notices: std::mem::take(&mut $from.merge_notices),
            combined_types: std::mem::take(&mut $from.combined_types),
            reprints: std::mem::take(&mut $from.reprints),
            attaching: std::mem::take(&mut $from.attaching),
            measured_xmin: std::mem::take(&mut $from.measured_xmin),
            vacuumed: std::mem::take(&mut $from.vacuumed),
            targrows: std::mem::take(&mut $from.targrows),
        }
    };
}

impl<'c, 'a> Ddl<'c, 'a> {
    fn new(ctx: &'c ExecCtx<'a>, sql: &'c str) -> Self {
        let synced = ctx.catalog();
        Ddl {
            ctx,
            cat: (*synced).clone(),
            synced,
            path: ctx.live_path(),
            sql,
            typed_cascade: false,
            altering_attributes: None,
            seq_oids: Default::default(),
            only: false,
            rewrites: Vec::new(),
            rewrite_why: Vec::new(),
            laid_out: Vec::new(),
            laid_out_rows: Vec::new(),
            type_rebuilds: Vec::new(),
            type_built: Vec::new(),
            stat_rebuilds: Vec::new(),
            row_readers: Vec::new(),
            checks_again: Vec::new(),
            params: Vec::new(),
            param_domains: Vec::new(),
            creating_foreign: None,
            defer_generated: None,
            defer_defaults: None,
            merge_notices: Vec::new(),
            combined_types: None,
            reprints: Vec::new(),
            attaching: false,
            lock_nowait: false,
            measured_xmin: Default::default(),
            vacuumed: None,
            targrows: 0,
        }
    }

    fn run(&mut self, node: &NodeEnum) -> Result<String> {
        use NodeEnum as N;
        // An object put in `pg_temp` creates the session's temporary schema first.
        let d = crate::stack::with_tree_headroom(|| format!("{node:?}"));
        let names_temp =
            d.contains("sval: \"pg_temp\"") || d.contains("schemaname: \"pg_temp\"");
        // (A statement naming one of the session's temporary tables uses it too.)
        let temp_rel = || {
            let Some(t) = self.cat.schema_unchecked("pg_temp").map(|s| s.oid) else {
                return false;
            };
            d.split("relname: \"")
                .skip(1)
                .chain(d.split("sval: \"").skip(1))
                .any(|rest| {
                    let name = rest.split('"').next().unwrap_or("");
                    self.cat.relation_in(t, name).is_some()
                })
        };
        if names_temp || d.contains("relpersistence: \"t\"") || temp_rel() {
            self.ctx.sess.temp_used.set(true);
            self.ctx.sess.temp_ever.set(true);
        }
        // (Naming `pg_temp` makes or uses the session's own: LookupExplicitNamespace's
        // AccessTempTableNamespace.)
        if names_temp {
            self.ctx.sess.temp_ns.set(true);
        }
        if !matches!(node, N::CreateStmt(_) | N::ViewStmt(_) | N::CreateSeqStmt(_))
            && names_temp
            && self.cat.schema_unchecked("pg_temp").is_none()
        {
            // (LookupCreationNamespace: made for whoever may. A command on what is there just doesn't find it.)
            if matches!(
                node,
                N::CreateFunctionStmt(_)
                    | N::CreateEnumStmt(_)
                    | N::CompositeTypeStmt(_)
                    | N::CreateRangeStmt(_)
                    | N::CreateDomainStmt(_)
                    | N::DefineStmt(_)
            ) {
                self.require_temp()?;
            }
            self.temp_schema()?;
        }
        Ok(match node {
            N::CreateStmt(s) => {
                let rv = s.relation.as_ref().unwrap();
                let parent = if s.partbound.is_some() {
                    s.inh_relations.first().and_then(|n| match inner(n) {
                        Some(NodeEnum::RangeVar(p)) => self.lookup(p).ok().flatten().map(|r| r.oid()),
                        _ => None,
                    })
                } else {
                    None
                };
                let am = self.new_rel_am(&s.access_method, s.partspec.is_some(), parent)?;
                let tag = self.create_table(s)?;
                if am.is_some()
                    && let Some(r) = self.lookup(rv)?
                {
                    self.set_rel_am(r.oid(), am)?;
                }
                tag
            }
            N::CreateTableAsStmt(s) => {
                let explicit = s.into.as_ref().map(|i| i.access_method.clone()).unwrap_or_default();
                let am = self.new_rel_am(&explicit, false, None)?;
                let tag = self.create_table_as(s)?;
                if am.is_some()
                    && let Some(rv) = s.into.as_ref().and_then(|i| i.rel.as_ref())
                    && let Some(r) = self.lookup(rv)?
                {
                    self.set_rel_am(r.oid(), am)?;
                }
                tag
            }
            N::AlterTableStmt(s) => {
                let n = s
                    .cmds
                    .iter()
                    .filter(|c| {
                        matches!(inner(c), Some(NodeEnum::AlterTableCmd(c))
                            if c.subtype == pb::AlterTableType::AtSetAccessMethod as i32)
                    })
                    .count();
                if n > 1 {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        "cannot have multiple SET ACCESS METHOD subcommands",
                    ));
                }
                // ALTER MATERIALIZED VIEW ... SET ACCESS METHOD.
                if n == 1
                    && s.cmds.len() == 1
                    && s.objtype == pb::ObjectType::ObjectMatview as i32
                    && let Some(rv) = s.relation.as_ref()
                    && let Some(Relation::View(v)) = self.lookup(rv)?
                    && v.materialized
                {
                    self.require_owner(v.owner, "materialized view", &v.name)?;
                    let name = match inner(&s.cmds[0]) {
                        Some(NodeEnum::AlterTableCmd(c)) => c.name.clone(),
                        _ => String::new(),
                    };
                    let am = if name.is_empty() {
                        self.default_table_am()?
                    } else {
                        self.table_am(&name)?
                    };
                    // A new access method rewrites it (AT_REWRITE_ACCESS_METHOD).
                    if self.cat.rel_am.get(&v.oid).copied().unwrap_or(2) != am {
                        self.rewrite_why.push((v.oid, 8));
                        self.fire_table_rewrite(v.oid)?;
                    }
                    self.set_rel_am(v.oid, (am != 2).then_some(am))?;
                    return Ok("ALTER MATERIALIZED VIEW".into());
                }
                self.alter_table(s)?
            }
            N::RenameStmt(s) => self.rename(s)?.tag(),
            N::AlterObjectSchemaStmt(s) => self.set_schema(s)?.tag(),
            N::IndexStmt(s) => self.create_index(s)?,
            N::ViewStmt(s) => self.create_view(s)?,
            N::RefreshMatViewStmt(s) => self.refresh_matview(s)?,
            N::CreateSeqStmt(s) => self.create_sequence(s)?,
            N::AlterSeqStmt(s) => self.alter_sequence(s)?,
            N::CreateSchemaStmt(s) => self.create_schema(s)?,
            N::CreateEnumStmt(s) => self.create_enum(s)?,
            N::AlterEnumStmt(s) => self.alter_enum(s)?,
            N::CreateDomainStmt(s) => self.create_domain(s)?,
            N::CompositeTypeStmt(s) => self.create_composite(s)?,
            N::CreateRangeStmt(s) => self.create_range(s)?,
            N::CreateFunctionStmt(s) => self.create_function(s)?,
            N::CreateExtensionStmt(s) if crate::ext::control(&s.extname).is_some() => {
                self.create_extension_script(s)?
            }
            N::CreateExtensionStmt(s) => self.create_extension(s)?,
            N::AlterExtensionStmt(s) => self.alter_extension(s)?,
            N::AlterExtensionContentsStmt(s) => self.alter_extension_contents(s)?.tag(),
            N::CommentStmt(s) => self.comment(s)?.tag(),
            N::DropStmt(s) => self.drop(s)?,
            N::TruncateStmt(s) => self.truncate(s)?,
            N::CreateRoleStmt(s) => self.create_role(s)?,
            N::AlterRoleStmt(s) => self.alter_role(s)?,
            N::DropRoleStmt(s) => self.drop_role(s)?,
            N::LockStmt(s) => self.lock(s)?,
            N::GrantStmt(g) => self.grant(g)?,
            N::GrantRoleStmt(g) => self.grant_role(g)?,
            N::AlterDefaultPrivilegesStmt(s) => self.alter_default_privileges(s)?,
            N::AlterOwnerStmt(s) => self.alter_owner(s)?.tag(),
            N::ReassignOwnedStmt(s) => self.reassign_owned(s)?,
            N::DropOwnedStmt(s) => self.drop_owned(s)?,
            N::AlterDatabaseSetStmt(s) => self.alter_database_set(s)?,
            N::AlterDatabaseStmt(s) => self.alter_database(s)?,
            N::AlterRoleSetStmt(s) => self.alter_role_set(s)?,
            N::VacuumStmt(s) => self.vacuum(s)?,
            N::ClusterStmt(s) => self.cluster(s)?,
            N::ReindexStmt(s) => self.reindex(s)?,
            N::CreateStatsStmt(s) => self.create_statistics(s)?,
            N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectOperator as i32 => {
                self.create_operator(s)?
            }
            N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectAggregate as i32 => {
                self.create_aggregate(s)?
            }
            N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectCollation as i32 => {
                self.create_collation(s)?
            }
            N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectType as i32 => {
                self.define_base_type(s)?
            }
            N::AlterTypeStmt(s) => self.alter_base_type(s)?,
            N::AlterCollationStmt(s) => self.alter_collation(s)?,
            N::AlterDatabaseRefreshCollStmt(s) => self.refresh_database_collation(&s.dbname)?,
            N::DefineStmt(s)
                if tsearch::ts_kind(pb::ObjectType::try_from(s.kind).unwrap_or_default())
                    .is_some() =>
            {
                self.create_ts(
                    tsearch::ts_kind(pb::ObjectType::try_from(s.kind).unwrap_or_default()).unwrap(),
                    s,
                )?
            }
            N::AlterTsdictionaryStmt(s) => self.alter_ts_dictionary(s)?,
            N::AlterTsconfigurationStmt(s) => self.alter_ts_configuration(s)?,
            N::AlterOperatorStmt(s) => self.alter_operator(s)?,
            N::CreateOpFamilyStmt(s) => self.create_opfamily(s)?,
            N::CreateCastStmt(s) => self.create_cast(s)?,
            N::CreateConversionStmt(s) => self.create_conversion(s)?,
            N::CreateAmStmt(s) => self.create_am(s)?,
            N::CreatePlangStmt(s) => self.create_language(s)?,
            N::CreateTransformStmt(s) => self.create_transform(s)?,
            N::CreateOpClassStmt(s) => self.create_opclass(s)?,
            N::AlterOpFamilyStmt(s) => self.alter_opfamily(s)?,
            N::AlterStatsStmt(s) => self.alter_statistics(s)?,
            N::AlterFunctionStmt(s) => self.alter_function(s)?,
            N::AlterDomainStmt(s) => self.alter_domain(s)?,
            N::CreateTrigStmt(s) => self.create_trigger(s)?,
            N::CreatePolicyStmt(s) => self.create_policy(s)?,
            N::AlterPolicyStmt(s) => self.alter_policy(s)?,
            N::UpdateStmt(s) if catalog_dml::is_pg_class_update(s) => self.update_pg_class(s)?,
            N::RuleStmt(s) => self.create_rule(s)?,
            N::CreateEventTrigStmt(s) => self.create_event_trigger(s)?,
            N::AlterEventTrigStmt(s) => self.alter_event_trigger(s)?,
            N::CreatePublicationStmt(s) => self.create_publication(s)?,
            N::AlterPublicationStmt(s) => self.alter_publication(s)?,
            N::CreateSubscriptionStmt(s) => self.create_subscription(s)?,
            N::AlterSubscriptionStmt(s) => self.alter_subscription(s)?,
            N::DropSubscriptionStmt(s) => self.drop_subscription(s)?,
            // (A top-level ALTER SYSTEM is the session's: `Session::alter_system`.)
            N::AlterSystemStmt(_) => {
                return Err(Error::new(
                    code::ACTIVE_SQL_TRANSACTION,
                    "ALTER SYSTEM cannot be executed from a function",
                ));
            }
            N::CreateTableSpaceStmt(s) => self.create_tablespace(s)?,
            N::DropTableSpaceStmt(s) => self.drop_tablespace(s)?,
            N::AlterTableSpaceOptionsStmt(s) => self.alter_tablespace_options(s)?,
            N::AlterTableMoveAllStmt(s) => self.move_all(s)?,
            N::CreateFdwStmt(s) => self.create_fdw(s)?,
            N::AlterFdwStmt(s) => self.alter_fdw(s)?,
            N::CreateForeignServerStmt(s) => self.create_server(s)?,
            N::AlterForeignServerStmt(s) => self.alter_server(s)?,
            N::CreateUserMappingStmt(s) => self.create_user_mapping(s)?,
            N::AlterUserMappingStmt(s) => self.alter_user_mapping(s)?,
            N::DropUserMappingStmt(s) => self.drop_user_mapping(s)?,
            N::CreateForeignTableStmt(s) => self.create_foreign_table(s)?,
            N::ImportForeignSchemaStmt(s) => self.import_foreign_schema(s)?,
            N::SecLabelStmt(s) => {
                // No label provider is ever loaded.
                return Err(Error::new(
                    code::INVALID_PARAMETER_VALUE,
                    if s.provider.is_empty() {
                        "no security label providers have been loaded".to_string()
                    } else {
                        format!("security label provider \"{}\" is not loaded", s.provider)
                    },
                ));
            }
            _ => return Err(crate::error::unsupported("this statement")),
        })
    }

    /// Start over from the transaction's catalog as it is now.
    /// The session locks a statement of several transactions takes (LockRelationIdForSession:
    /// DefineIndex's, ReindexRelationConcurrently's, DETACH PARTITION CONCURRENTLY's): each of
    /// `rels` (an oid and a lockdefs.h mode) locked by the session's own lock owner, which this
    /// session's transactions don't conflict with and the commits between them don't release,
    /// so another session's DROP, ALTER or concurrent build waits for the statement, not for
    /// one of its transactions. Released when the guard drops (the statement's end, or its
    /// error).
    pub(super) fn session_locks(&self, rels: &[(u32, i32)]) -> Result<SessionLocks> {
        let sess = self.ctx.sess;
        let mut held = SessionLocks { db: sess.db.clone(), owner: sess.lock_owner, keys: Vec::new() };
        for &(oid, mode) in rels {
            let Some(m) = crate::txn::locks::LockMode::from_number(mode) else { continue };
            let key = crate::txn::locks::relation_key_bytes(sess.db.oid, oid);
            let name = crate::sql::binder::perms::rel_word(&sess.db.catalog(), oid).1;
            {
                let t = self.ctx.txn.borrow();
                let w = t.waits(crate::txn::locks::WaitPolicy::Block);
                sess.db.locks.acquire(&key, held.owner, held.owner, m, &w, &|| format!("relation \"{name}\""))?;
            }
            held.keys.push((key.to_vec(), m));
        }
        Ok(held)
    }

    pub(super) fn reload_catalog(&mut self) {
        self.synced = self.ctx.catalog();
        self.cat = (*self.synced).clone();
    }

    /// The next of a statement's own transactions (DefineIndex's and
    /// ReindexRelationConcurrently's, as DETACH PARTITION CONCURRENTLY's): this command's
    /// catalog saved, the transaction committed and a new one begun, `relock`'s relations
    /// locked again (an oid and a lockdefs.h mode each, as the session locks PostgreSQL takes
    /// hold them across the transactions: one that is gone meanwhile isn't), and the catalog
    /// read afresh. The commit's timestamp. A relation dropped meanwhile is the caller's to
    /// find: it is no longer in `self.cat`.
    pub(super) fn next_phase(&mut self, relock: &[(u32, i32)]) -> Result<u64> {
        // (Held across the commit by the session itself, `session_locks`: the caller keeps
        // them for the whole statement.)
        self.save()?;
        let ts = crate::session::end_txn_midway(self.ctx, true, false)?.unwrap_or(0);
        self.reload_catalog();
        for &(oid, mode) in relock {
            let exists = {
                let cat = self.ctx.sess.db.catalog();
                cat.index_table(oid).is_some() || cat.indexes.contains_key(&oid)
            };
            if exists {
                self.lock_relation_oid(oid, mode)?;
            }
        }
        self.reload_catalog();
        Ok(ts)
    }

    /// After running user code that may itself run DDL (a function a partition bound
    /// calls): when the transaction's catalog is no longer `before`, carry this command's
    /// edits so far onto it, so neither its changes nor the nested commands' are lost.
    pub(super) fn absorb_nested(&mut self, before: &Arc<Catalog>) -> Result<()> {
        if self.ctx.catalog().version == before.version {
            return Ok(());
        }
        self.refresh_catalog()
    }

    /// After waiting for a lock: start over from the catalog other transactions committed
    /// meanwhile (what Postgres's lock acquisition accepts invalidations for). True if they did.
    pub(super) fn reload_after_wait(&mut self) -> bool {
        let moved = self.moved_on();
        if moved {
            self.reload_catalog();
        }
        moved
    }

    /// Store the edited catalog in the transaction.
    fn save(&mut self) -> Result<()> {
        self.reserve_names()?;
        // (Before the references are locked: a new object gets rights by default privileges here, and those of
        // one that is gone go.)
        self.prepare_save()?;
        self.lock_references()?;
        self.cat.dodge_array_type_names_since(&self.synced);
        self.check_new_type_usage()?;
        self.store(TxnState::set_catalog_from)
    }

    /// The edited catalog made the transaction's by `set`. What others committed that the
    /// transaction took in since `synced`, at a lock, is in it, and in `cat` from here on.
    fn store(&mut self, set: fn(&mut TxnState, Catalog, &Arc<Catalog>) -> Result<()>) -> Result<()> {
        let mut txn = self.ctx.txn.borrow_mut();
        let moved = txn.changed_catalog().is_some_and(|own| own.version != self.synced.with_detached().version);
        set(&mut txn, self.cat.clone(), &self.synced)?;
        if let Some(own) = txn.changed_catalog() {
            if moved {
                self.cat = (*own).clone();
            }
            self.synced = own;
        }
        Ok(())
    }

    /// Lock database object (`class`, `oid`) in `mode` (LockDatabaseObject; a role's
    /// is a shared object's, LockSharedObject) until the transaction ends.
    pub(super) fn lock_object(&self, class: u32, oid: u32, mode: crate::txn::locks::LockMode) -> Result<()> {
        if matches!(class, ROLE_CLASS | AUTH_MEMBERS_CLASS | 1262 | 1213 | 6100) {
            let key = crate::txn::locks::object_key(0, class, oid, 0);
            return self.ctx.sess.cluster.lock_shared(&mut self.ctx.txn.borrow_mut(), &key, mode);
        }
        let key = crate::txn::locks::object_key(self.ctx.sess.db.oid, class, oid, 0);
        self.ctx
            .txn
            .borrow_mut()
            .lock(&key, mode, crate::txn::locks::WaitPolicy::Block, &|| format!("object {oid}"))?;
        Ok(())
    }

    /// The names this command gave schemas and relations (made or renamed), each reserved as
    /// PostgreSQL's catalog unique index entry of the uncommitted row is: another transaction
    /// that made the name first and hasn't ended yet is waited for, and once it has committed
    /// the name is taken (the unique violation PostgreSQL's index raises; CREATE ... IF NOT
    /// EXISTS checked before the wait, as there). Concurrent commits of one name used to
    /// both succeed, merged (Flyway's concurrent migrates ran their first version twice).
    fn reserve_names(&mut self) -> Result<()> {
        use crate::catalog::RelKind;
        const NSPNAME: u32 = 2684;
        const TYPNAME: u32 = 2704;
        const RELNAME: u32 = 2663;
        // (`synced`, not the catalog the statement reads now: a relation another transaction
        // dropped since, still in `cat`, would read as a name made here. An index build then
        // failed on pg_type_typname_nsp_index once the other session had made the name again.)
        let before = self.synced.clone();
        // (index, namespace, name, the object given it)
        let mut names: Vec<(u32, u32, String, u32)> = Vec::new();
        for (oid, s) in &self.cat.schemas {
            if before.schemas.get(oid).is_none_or(|b| b.name != s.name) {
                names.push((NSPNAME, 0, s.name.clone(), *oid));
            }
        }
        let rel = |names: &mut Vec<(u32, u32, String, u32)>, oid: u32, schema: u32, name: &str, rowtype: bool| {
            if rowtype {
                names.push((TYPNAME, schema, name.to_string(), oid));
            }
            names.push((RELNAME, schema, name.to_string(), oid));
        };
        for (_, was, now) in before.tables.changes(&self.cat.tables) {
            let Some(t) = now.filter(|t| !t.temporary) else { continue };
            // (Its indexes move to the new schema with it.)
            if was.is_some_and(|w| w.schema != t.schema) {
                for i in t.indexes.iter().chain(&t.pkey_index).filter_map(|i| self.cat.indexes.get(i)) {
                    rel(&mut names, i.oid, t.schema, &i.name, false);
                }
            }
            if was.is_none_or(|w| w.name != t.name || w.schema != t.schema) {
                rel(&mut names, t.oid, t.schema, &t.name, t.rowtype != 0);
            }
        }
        for (_, was, now) in before.views.changes(&self.cat.views) {
            if let Some(v) = now.filter(|v| was.is_none_or(|w| w.name != v.name || w.schema != v.schema)) {
                rel(&mut names, v.oid, v.schema, &v.name, true);
            }
        }
        for (_, was, now) in before.sequences.changes(&self.cat.sequences) {
            if let Some(s) = now.filter(|s| was.is_none_or(|w| w.name != s.name || w.schema != s.schema)) {
                rel(&mut names, s.oid, s.schema, &s.name, false);
            }
        }
        for (_, was, now) in before.indexes.changes(&self.cat.indexes) {
            if let Some(i) = now.filter(|i| was.is_none_or(|w| w.name != i.name))
                && let Some(t) = self.cat.index_table(i.table).filter(|t| !t.temporary)
            {
                rel(&mut names, i.oid, t.schema, &i.name, false);
            }
        }
        // (A composite type is a relation of its own.)
        for (oid, c) in &self.cat.composites {
            if before.composites.get(oid).is_none_or(|b| !Arc::ptr_eq(b, c) && (b.name != c.name || b.schema != c.schema)) {
                rel(&mut names, c.oid, c.schema, &c.name, true);
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        let temp = |s: u32| self.cat.schemas.get(&s).is_some_and(|x| x.name.starts_with("pg_temp"));
        names.retain(|(_, s, ..)| !temp(*s));
        for (index, ns, name, _) in &names {
            let key = crate::txn::locks::catalog_name_key(*index, *ns, name);
            let what = || format!("the name \"{name}\"");
            self.ctx
                .txn
                .borrow_mut()
                .lock_unique_key(&key, None, None, crate::txn::locks::WaitPolicy::Block, &what, None)?;
        }
        // What committed meanwhile (the transaction waited for, or one that committed after
        // this statement's catalog was taken).
        let now = self.ctx.sess.db.latest_catalog();
        let known = |oid: u32| self.knew(oid);
        for (index, ns, name, mine) in &names {
            let taken = match *index {
                NSPNAME => now.schema_unchecked(name).is_some_and(|s| !known(s.oid)),
                _ => now.relation_entry(*ns, name).is_some_and(|(kind, oid)| {
                    let rowtype = !matches!(kind, RelKind::Sequence | RelKind::Index);
                    // (Or one this command read only after it had looked for the name, once it
                    // had waited for a lock: still there under it here.)
                    let beside = || *mine != oid && self.cat.relation_place(oid) == Some((*ns, name.as_str()));
                    (!known(oid) || beside()) && (*index == RELNAME || rowtype)
                }) || now.composites.values().any(|c| c.schema == *ns && c.name == *name && c.oid != *mine && !known(c.oid)),
            };
            if taken {
                let (index_name, detail) = match *index {
                    NSPNAME => ("pg_namespace_nspname_index", format!("Key (nspname)=({name}) already exists.")),
                    TYPNAME => ("pg_type_typname_nsp_index", format!("Key (typname, typnamespace)=({name}, {ns}) already exists.")),
                    _ => ("pg_class_relname_nsp_index", format!("Key (relname, relnamespace)=({name}, {ns}) already exists.")),
                };
                return Err(Error::new(
                    code::UNIQUE_VIOLATION,
                    format!("duplicate key value violates unique constraint \"{index_name}\""),
                )
                .detail(detail));
            }
        }
        Ok(())
    }

    /// recordDependencyOn's LockNotPinnedObject (and shdepend's for roles): what the
    /// objects this command created or changed refer to is locked (AccessShareLock), so a
    /// concurrent DROP of it waits, and checked to be there still once that lock is held.
    fn lock_references(&mut self) -> Result<()> {
        let before = self.synced.clone();
        let mut refs: Vec<(u32, u32)> = Vec::new();
        // (IsPinnedObject: what initdb made is pinned, but the public schema.)
        let mut add = |class: u32, oid: u32| {
            if (oid >= crate::catalog::FIRST_USER_OID || (class == NAMESPACE_CLASS && oid == 2200)) && !refs.contains(&(class, oid)) {
                refs.push((class, oid));
            }
        };
        let ty = |t: &crate::types::DataType| crate::catalog::system::type_oid(&self.cat, t);
        // (Only what this command changed: the maps' differences, not every object.)
        for (_, _, f) in before.functions.changes(&self.cat.functions) {
            let Some(f) = f else { continue };
            add(NAMESPACE_CLASS, f.schema);
            for (i, (_, t)) in f.args.iter().enumerate() {
                add(TYPE_CLASS, f.arg_domains.get(i).copied().flatten().unwrap_or_else(|| ty(t)));
            }
            add(TYPE_CLASS, f.ret_domain.unwrap_or_else(|| ty(&f.ret)));
            if f.sql_body.is_some() {
                for (class, o, _) in crate::catalog::depend::sql_body_refs(self.ctx, &before, f) {
                    if class == PROC_CLASS {
                        add(PROC_CLASS, o);
                    }
                }
            }
        }
        for (oid, d) in self.cat.domains.iter() {
            if before.domains.get(oid).is_some_and(|b| Arc::ptr_eq(b, d)) {
                continue;
            }
            add(NAMESPACE_CLASS, d.schema);
            add(TYPE_CLASS, d.parent.or(d.base_domain).unwrap_or_else(|| ty(&d.base)));
        }
        for (oid, c) in self.cat.composites.iter() {
            let was = before.composites.get(oid);
            if was.is_some_and(|b| Arc::ptr_eq(b, c)) {
                continue;
            }
            if was.is_none() {
                add(NAMESPACE_CLASS, c.schema);
            }
            let domains = |c: &Catalog, f: &str| c.composite_domains.get(oid).and_then(|d| d.get(f).copied());
            for (f, t) in &c.fields {
                let d = domains(&self.cat, f);
                if !was.is_some_and(|w| w.fields.iter().any(|(n, x)| n == f && x == t) && domains(&before, f) == d) {
                    add(TYPE_CLASS, d.unwrap_or_else(|| ty(t)));
                }
            }
        }
        for (oid, r) in self.cat.ranges.iter() {
            if !before.ranges.contains_key(oid) {
                add(NAMESPACE_CLASS, r.schema);
                add(TYPE_CLASS, r.subtype_domain.unwrap_or_else(|| ty(&r.subtype)));
            }
        }
        for (class, oid) in crate::catalog::defs::new_references(&before, &self.cat) {
            add(class, oid);
        }
        for (_, was, t) in before.tables.changes(&self.cat.tables) {
            let Some(t) = t.filter(|t| !t.temporary) else { continue };
            if was.is_none() {
                add(NAMESPACE_CLASS, t.schema);
            }
            // (The columns it made, or gave another type.)
            for (i, c) in t.columns.iter().enumerate().filter(|(_, c)| !c.dropped) {
                if !was.and_then(|w| w.columns.get(i)).is_some_and(|w| w.ty == c.ty && w.domain == c.domain) {
                    add(TYPE_CLASS, c.domain.unwrap_or_else(|| ty(&c.ty)));
                }
            }
        }
        for (oid, sv) in self.cat.servers.iter() {
            if before.servers.get(oid).is_some_and(|b| Arc::ptr_eq(b, sv)) {
                continue;
            }
            add(FDW_CLASS, sv.fdw);
        }
        for (class, oid) in self.expression_references(&before) {
            add(class, oid);
        }
        // (A role: whatever refers to one, an owner, an ACL, a policy, a membership. The owner's too who
        // makes it, whom another session may be dropping.)
        let roles = self.cat.roles_since(&before);
        #[cfg(debug_assertions)]
        if self.cat.tables.len() + self.cat.acls.len() < 300 {
            let (was, now) = (before.role_references(), self.cat.role_references());
            let new = now.difference(&was).find(|d| !roles.contains(&d.4));
            debug_assert!(new.is_none(), "a reference to a role that roles_since leaves out: {new:?}");
        }
        for role in roles {
            add(ROLE_CLASS, role);
        }
        // (Types made with this command's objects, a table's row type, aren't others'.)
        let mut refs: Vec<(u32, u32)> = refs
            .into_iter()
            .filter_map(|(class, o)| if class == TYPE_CLASS { type_behind(&before, o).map(|t| (class, t)) } else { Some((class, o)) })
            .collect();
        // (Nor is what else it makes.)
        refs.retain(|(class, o)| *class != crate::catalog::depend::REL || before.relation_place(*o).is_some() || before.composite_of_rel(*o).is_some());
        // (But a new table's row type: its array type's dependency on it locks it.)
        let mut made: Vec<(u32, u32)> = Vec::new();
        for (oid, _, t) in before.tables.changes(&self.cat.tables) {
            if let Some(t) = t.filter(|t| !t.temporary && t.rowtype != 0)
                && !before.tables.contains_key(&oid)
            {
                made.push((TYPE_CLASS, t.rowtype));
            }
        }
        for &(class, oid) in &made {
            self.lock_object(class, oid, crate::txn::locks::LockMode::AccessShare)?;
        }
        // (One order for every command: by class, then oid.)
        refs.sort_unstable();
        refs.dedup();
        for (class, oid) in refs {
            if class == crate::catalog::depend::REL {
                self.lock_relation_oid(oid, table::lockmode::ACCESS_SHARE)?;
            } else {
                self.lock_object(class, oid, crate::txn::locks::LockMode::AccessShare)?;
            }
            let now = self.ctx.catalog();
            let exists = |c: &Catalog| match class {
                NAMESPACE_CLASS => c.schemas.contains_key(&oid),
                TYPE_CLASS => type_behind(c, oid).is_some(),
                PROC_CLASS => c.functions.contains_key(&oid),
                crate::catalog::depend::OPERATOR => c.operators.contains_key(&oid),
                crate::catalog::depend::COLLATION => c.collations.contains_key(&oid),
                crate::catalog::depend::OPCLASS => c.opclasses.contains_key(&oid),
                FDW_CLASS => c.fdws.contains_key(&oid),
                crate::catalog::depend::REL => c.relation_place(oid).is_some() || c.composite_of_rel(oid).is_some(),
                _ => lockable(c, class, oid).unwrap_or(true),
            };
            if class == ROLE_CLASS {
                self.check_role(&before, oid)?;
                continue;
            }
            // (A composite type others changed since this command read its columns: what it stores knows the old ones.)
            if let (Some(was), Some(is)) = (self.synced.composite_of_rel(oid), now.composite_of_rel(oid))
                && class == crate::catalog::depend::REL
                && was.fields != is.fields
            {
                return Err(crate::txn::catmerge::conflict());
            }
            // (Dropped by another transaction since this command read it, before or while its lock was
            // waited for. One this command makes isn't in `synced` yet.)
            if !exists(&now) && exists(&self.synced) {
                return Err(Error::new(
                    code::UNDEFINED_OBJECT,
                    format!(
                        "referenced {} was concurrently dropped",
                        match class {
                            NAMESPACE_CLASS => "schema",
                            TYPE_CLASS => "type",
                            PROC_CLASS => "function",
                            crate::catalog::depend::REL => "relation",
                            FDW_CLASS => "foreign-data wrapper",
                            _ => LOCKABLE.iter().find(|k| k.0 == class).map_or("object", |k| k.1),
                        }
                    ),
                ));
            }
        }
        Ok(())
    }

    /// What this command's objects refer to in expressions, or by an operator class, a collation, a server, a language: the kinds in
    /// `LOCKABLE`, functions and types. Of an object it only changed, what is new. (Derived as pg_depend is, for those
    /// objects alone, and only where the database has something of these kinds.)
    fn expression_references(&self, before: &Arc<Catalog>) -> Vec<(u32, u32)> {
        use crate::catalog::depend::{self, Scope};
        use crate::catalog::{ConstraintKind, IndexKey};
        let any = !(before.functions.is_empty() && lockables(before) == 0);
        if !any || extension::creating_extension().is_some() {
            return Vec::new();
        }
        let own = |o: &u32| *o >= crate::catalog::FIRST_USER_OID;
        let collated = |c: &Option<String>| c.as_deref().and_then(crate::types::collation::identity_oid).is_some();
        let mut scope = Scope::default();
        for (oid, _, t) in before.tables.changes(&self.cat.tables) {
            let Some(t) = t.filter(|t| !t.temporary) else { continue };
            let key = |k: &crate::catalog::PartKeyCol| k.opclass.is_some() || k.expr.is_some() || collated(&k.collation);
            if t.foreign.is_some()
                || t.partkey.as_ref().is_some_and(|k| k.cols.iter().any(key))
                || t.constraints.iter().any(|c| matches!(c.kind, ConstraintKind::Check { .. }))
                || t.live_columns().any(|(_, c)| collated(&c.collation) || c.default.is_some() || c.generated.is_some())
            {
                scope.tables.insert(oid);
            }
        }
        for (oid, _, ix) in before.indexes.changes(&self.cat.indexes) {
            let key = |c: &crate::catalog::IndexColumn| own(&c.opclass) || collated(&c.collation) || matches!(c.key, IndexKey::Expr(_));
            let exclusion = |ix: &crate::catalog::Index| self.cat.tables.get(&ix.table).is_some_and(|t| t.constraints.iter().any(|c| matches!(c.kind, ConstraintKind::Exclusion { index, .. } if index == ix.oid)));
            if ix.is_some_and(|ix| ix.predicate.is_some() || ix.columns.iter().any(key) || exclusion(ix)) {
                scope.indexes.insert(oid);
            }
        }
        scope.views.extend(before.views.changes(&self.cat.views).into_iter().filter(|(_, _, v)| v.is_some()).map(|x| x.0));
        let builtin = |l: &str| matches!(l, "sql" | "plpgsql" | "c" | "internal");
        for (oid, _, f) in before.functions.changes(&self.cat.functions) {
            if f.is_some_and(|f| f.sql_body.is_some() || f.agg.is_some() || f.support != 0 || !builtin(&f.language)) {
                scope.functions.insert(oid);
            }
        }
        fn changed<T>(was: &std::collections::BTreeMap<u32, Arc<T>>, now: &std::collections::BTreeMap<u32, Arc<T>>) -> impl Iterator<Item = u32> {
            let new: Vec<u32> = now.iter().filter(|(o, x)| !was.get(o).is_some_and(|w| Arc::ptr_eq(w, x))).map(|(o, _)| *o).collect();
            new.into_iter()
        }
        scope.domains.extend(changed(&before.domains, &self.cat.domains));
        scope.triggers.extend(changed(&before.triggers, &self.cat.triggers));
        scope.rules.extend(changed(&before.rules, &self.cat.rules));
        scope.policies.extend(changed(&before.policies, &self.cat.policies));
        scope.statistics.extend(changed(&before.statistics, &self.cat.statistics));
        // (Objects of the other kinds, made or changed: a dictionary in a configuration's mapping, a member of an operator family.)
        let mut objects = std::collections::HashSet::new();
        macro_rules! note {
            ($($class:expr => $map:ident),* $(,)?) => { $( objects.extend(changed(&before.$map, &self.cat.$map).map(|o| ($class, o))); )* };
        }
        note! {
            TYPE_CLASS => ranges, TYPE_CLASS => base_types, depend::CAST => casts, depend::CONVERSION => conversions, depend::OPERATOR => operators,
            depend::OPCLASS => opclasses, depend::OPFAMILY => opfamilies, depend::AMPROC => opmembers, depend::AMOP => opmembers, depend::TSCONFIG => ts_configs,
            depend::TSDICT => ts_dicts, depend::SERVER => servers, depend::LANGUAGE => languages, depend::AM => access_methods, depend::EVENT_TRIGGER => event_triggers,
        }
        let empty = scope.tables.len() + scope.indexes.len() + scope.views.len() + scope.functions.len() + scope.domains.len() + scope.triggers.len() + scope.rules.len() + scope.policies.len() + scope.statistics.len() == 0;
        if empty && objects.is_empty() {
            return Vec::new();
        }
        let made = |class: u32, oid: u32| objects.contains(&(class, oid));
        let mut refs = depend::references(self.ctx, &Arc::new(self.cat.clone()), &scope, made);
        refs.retain(|r| r.0 == PROC_CLASS || r.0 == TYPE_CLASS || LOCKABLE.iter().any(|k| k.0 == r.0));
        if !refs.is_empty() {
            for r in depend::references(self.ctx, before, &scope, made) {
                refs.remove(&r);
            }
        }
        refs.into_iter().collect()
    }

    /// shdepLockAndCheckObject's check of role `oid`, locked: there still, or made by this command
    /// (`before`: the catalog it began with).
    fn check_role(&self, before: &Catalog, oid: u32) -> Result<()> {
        let made = self.cat.roles.contains_key(&oid) && !before.roles.contains_key(&oid);
        if made || self.ctx.txn.borrow().with_catalog(|c| c.roles.contains_key(&oid)) {
            return Ok(());
        }
        Err(Error::new(code::UNDEFINED_OBJECT, format!("role {oid} was concurrently dropped")))
    }

    /// USAGE on a type a command stores (aclcheck_error_type): `ty`, or domain `domain`.
    pub(super) fn require_type_usage(
        &self,
        ty: &crate::types::DataType,
        domain: Option<u32>,
    ) -> Result<()> {
        if self.is_superuser() {
            return Ok(());
        }
        let elem_ty = match ty {
            crate::types::DataType::Array(e) if domain.is_none() => e.as_ref(),
            t => t,
        };
        let oid = domain.unwrap_or_else(|| crate::catalog::system::type_oid(&self.cat, elem_ty));
        if oid < crate::catalog::FIRST_USER_OID {
            return Ok(());
        }
        // A multirange has its range type's privileges.
        let acl_oid = self
            .cat
            .ranges
            .values()
            .find(|r| r.multi_oid == oid)
            .map_or(oid, |r| r.oid);
        let (p, _) = self.cat.obj_mask(
            crate::catalog::acl::ObjKind::Type,
            acl_oid,
            self.me(),
            self.db_owner(),
        );
        if p & crate::catalog::acl::USAGE == 0 {
            let name = self.cat.format_type(
                &crate::types::DataType::Unknown,
                Some(oid),
                self.search_path(),
            );
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied for type {name}"),
            ));
        }
        Ok(())
    }

    /// check_usage_on_types (and the commands' own checks of the types they store): each
    /// dependency the statement adds on a user type needs USAGE on it (an array's: on its
    /// element type).
    fn check_new_type_usage(&self) -> Result<()> {
        use crate::catalog::depend::{REL, TYPE, depends};
        if self.is_superuser() {
            return Ok(());
        }
        let before = self.synced.clone();
        let after = Arc::new(self.cat.clone());
        let on_type = |d: &crate::catalog::depend::Depend| {
            d.refobj.0 == TYPE && d.kind == 'n' && d.refobj.1 >= crate::catalog::FIRST_USER_OID
        };
        // A constraint is known by its table and name: one made anew from its definition
        // (ALTER COLUMN TYPE's rebuild) isn't a new use of a type.
        let ident = |cat: &crate::catalog::Catalog, obj: crate::catalog::depend::Addr| {
            if obj.0 == crate::catalog::depend::CONSTRAINT
                && let Some((t, c)) = cat.tables.values().find_map(|t| {
                    t.constraints.iter().find(|c| c.oid == obj.1).map(|c| (t.oid, c.name.clone()))
                })
            {
                return (obj.0, t, c);
            }
            (obj.0, obj.1, obj.2.to_string())
        };
        let fresh: Vec<crate::catalog::depend::Depend> = {
            let new: Vec<_> = depends(self.ctx, &after).into_iter().filter(on_type).collect();
            if new.is_empty() {
                return Ok(());
            }
            let old: std::collections::HashSet<_> = depends(self.ctx, &before)
                .into_iter()
                .filter(on_type)
                .map(|d| (ident(&before, d.obj), d.refobj))
                .collect();
            new.into_iter()
                .filter(|d| !old.contains(&(ident(&after, d.obj), d.refobj)))
                .collect()
        };
        let me = self.me();
        let db_owner = self.db_owner();
        for d in fresh {
            let oid = d.refobj.1;
            let c = &self.cat;
            let elem = c
                .enums
                .values()
                .map(|e| (e.oid, e.array_oid))
                .chain(c.composites.values().map(|x| (x.oid, x.array_oid)))
                .chain(c.domains.values().map(|x| (x.oid, x.array_oid)))
                .chain(c.base_types.values().map(|b| (b.ty.oid, b.ty.array_oid)))
                .chain(c.ranges.values().map(|r| (r.oid, r.array_oid)))
                .chain(c.ranges.values().map(|r| (r.multi_oid, r.multi_array_oid)))
                .find(|(_, a)| *a == oid && *a != 0)
                .map_or(oid, |(e, _)| e);
            // A multirange has its range type's privileges.
            let acl_oid = c
                .ranges
                .values()
                .find(|r| r.multi_oid == elem)
                .map_or(elem, |r| r.oid);
            let (p, _) = c.obj_mask(crate::catalog::acl::ObjKind::Type, acl_oid, me, db_owner);
            if p & crate::catalog::acl::USAGE == 0 {
                // (An index's expressions are recorded under a restricted search_path.)
                let index = d.obj.0 == REL && c.indexes.contains_key(&d.obj.1);
                let path: &[String] = if index { &[] } else { self.search_path() };
                let name = c.format_type(&crate::types::DataType::Unknown, Some(elem), path);
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied for type {name}"),
                ));
            }
        }
        Ok(())
    }

    /// Save with in-place catalog updates only (plain VACUUM's), which take no transaction
    /// id.
    fn save_inplace(&mut self) -> Result<()> {
        self.prepare_save()?;
        self.store(TxnState::set_catalog_inplace)
    }

    fn prepare_save(&mut self) -> Result<()> {
        extension::prune_members(&mut self.cat);
        let before = self.synced.clone();
        self.add_toast_tables(&before);
        self.apply_default_privileges(&before);
        self.prune_acls(&before);
        self.prune_colstats();
        self.keep_had_triggers(&before);
        self.stamp_frozen_xids(&before);
        // A changed foreign-data wrapper or server row goes last in its catalog's heap.
        {
            let next = self
                .cat
                .fdws
                .values()
                .map(|f| f.heap_order)
                .chain(self.cat.servers.values().map(|x| x.heap_order))
                .max()
                .unwrap_or(0)
                + 1;
            let mut n = next;
            for (oid, f) in self.cat.fdws.clone() {
                if before.fdws.get(&oid).is_none_or(|b| !Arc::ptr_eq(b, &f)) {
                    let mut x = (*f).clone();
                    x.heap_order = n;
                    n += 1;
                    self.cat.fdws.insert(oid, Arc::new(x));
                }
            }
            for (oid, f) in self.cat.servers.clone() {
                if before.servers.get(&oid).is_none_or(|b| !Arc::ptr_eq(b, &f)) {
                    let mut x = (*f).clone();
                    x.heap_order = n;
                    n += 1;
                    self.cat.servers.insert(oid, Arc::new(x));
                }
            }
        }
        // Access methods and file numbers of relations that are gone (only those this
        // statement removed are looked for: every statement built a set of every relation).
        if !self.cat.rel_am.is_empty() || !self.cat.filenodes.is_empty() {
            let mut gone: Vec<u32> = Vec::new();
            for (oid, was, now) in before.tables.changes(&self.cat.tables) {
                if now.is_none() {
                    gone.push(oid);
                }
                // (Its TOAST table, when it went or was replaced: a rewrite's new one.)
                if let Some(t) = was.filter(|t| t.toast != 0 && now.is_none_or(|n| n.toast != t.toast)) {
                    gone.extend([t.toast, t.toast + 1]);
                }
            }
            for (oid, was, now) in before.views.changes(&self.cat.views) {
                if now.is_none() {
                    gone.push(oid);
                }
                let toast = |v: Option<&Arc<crate::catalog::ViewDef>>| {
                    v.and_then(|v| v.storage.as_ref()).map_or(0, |t| t.toast)
                };
                if toast(was) != 0 && toast(now) != toast(was) {
                    gone.extend([toast(was), toast(was) + 1]);
                }
            }
            for (oid, _, now) in before.indexes.changes(&self.cat.indexes) {
                if now.is_none() {
                    gone.push(oid);
                }
            }
            for (oid, _, now) in before.sequences.changes(&self.cat.sequences) {
                if now.is_none() {
                    gone.push(oid);
                }
            }
            for o in gone {
                self.cat.rel_am.remove(&o);
                if o >= crate::catalog::FIRST_USER_OID {
                    self.cat.filenodes.remove(&o);
                }
            }
            // (Checked against every relation in debug builds, over catalogs small enough not
            // to hide the statement's own cost: tests/ddl_scaling.rs.)
            #[cfg(debug_assertions)]
            if self.cat.tables.len() < 500 {
                let cat = &self.cat;
                debug_assert!(
                    cat.rel_am.keys().all(|o| {
                        cat.tables.contains_key(o) || cat.views.contains_key(o) || cat.indexes.contains_key(o)
                    }),
                    "access methods of relations that are gone"
                );
                let live: std::collections::HashSet<u32> = cat.storage_oids().into_iter().collect();
                debug_assert!(
                    cat.filenodes.keys().all(|o| *o < crate::catalog::FIRST_USER_OID || live.contains(o)),
                    "file numbers of relations that are gone"
                );
            }
        }
        Ok(())
    }

    /// RecentXmin: the oldest transaction still running (ours included), or the next one
    /// to start. New storage gets it as its relfrozenxid; VACUUM's OldestXmin too.
    pub(super) fn recent_xmin(&self) -> u64 {
        let txn = self.ctx.txn.borrow();
        txn.db.xids().snapshot(txn.xid_if_assigned()).xmin
    }

    /// Relations (and TOAST tables) the statement made get RecentXmin as relfrozenxid; the
    /// dropped ones' go.
    ///
    /// Only the relations the statement changed are visited (and the entries it set): the
    /// others are in both catalogs, with storage and entries as before.
    fn stamp_frozen_xids(&mut self, before: &Catalog) {
        // A relation with storage of its own (a table or materialized view): its TOAST table.
        fn rel(c: &Catalog, oid: u32) -> Option<u32> {
            match c.tables.get(&oid) {
                Some(t) => Some(t.toast),
                None => c.views.get(&oid)?.storage.as_ref().map(|t| t.toast),
            }
        }
        let touched: std::collections::BTreeSet<u32> = (before.tables.changes(&self.cat.tables))
            .into_iter()
            .map(|(o, _, _)| o)
            .chain(before.views.changes(&self.cat.views).into_iter().map(|(o, _, _)| o))
            .collect();
        let mut xmin = None;
        for &o in &touched {
            let Some(toast) = rel(&self.cat, o) else { continue };
            let had = rel(before, o);
            for x in [o, toast] {
                // (In the old catalog: as a relation, or as its TOAST table; oids aren't reused.)
                let old = if x == o { had.is_some() } else { had == Some(x) };
                if x != 0 && !old && !self.cat.frozen_xids.contains_key(&x) {
                    let v = *xmin.get_or_insert_with(|| self.recent_xmin());
                    self.cat.frozen_xids.insert(x, v);
                    self.stamp_min_mxid(x);
                }
            }
        }
        // Entries that may have lost their relation: the changed relations' (and TOAST
        // tables', which only their own relation has), and the others this statement set.
        let mut maybe: Vec<(u32, Option<u32>)> = Vec::new();
        for &o in &touched {
            maybe.push((o, Some(o)));
            if let Some(t) = rel(before, o).filter(|t| *t != 0) {
                maybe.push((t, Some(o)));
            }
        }
        before
            .frozen_xids
            .diff(&self.cat.frozen_xids, |a, b| a == b, |k, _, now| {
                if now.is_some() {
                    maybe.push((k, None))
                }
            });
        let cat = &self.cat;
        let live = |x: u32, owner: Option<u32>| match owner {
            Some(o) if o == x => rel(cat, o).is_some(),
            Some(o) => rel(cat, o) == Some(x),
            None => {
                rel(cat, x).is_some()
                    || touched.iter().any(|o| rel(cat, *o) == Some(x))
                    || cat.toasted().any(|t| t.toast == x)
            }
        };
        let gone: Vec<u32> = maybe
            .into_iter()
            .filter(|(x, o)| cat.frozen_xids.contains_key(x) && !live(*x, *o))
            .map(|(x, _)| x)
            .collect();
        for x in gone {
            self.cat.frozen_xids.remove(&x);
            self.cat.min_mxids.remove(&x);
        }
        #[cfg(debug_assertions)]
        {
            let live: std::collections::HashSet<u32> = (self.cat.tables.values())
                .map(|t| (t.oid, t.toast))
                .chain(
                    (self.cat.views.values())
                        .filter_map(|v| v.storage.as_ref().map(|t| (v.oid, t.toast))),
                )
                .flat_map(|(o, t)| [o, t])
                .collect();
            let stale: Vec<u32> =
                self.cat.frozen_xids.keys().copied().filter(|o| !live.contains(o)).collect();
            let old_live: std::collections::HashSet<u32> = (before.tables.values())
                .map(|t| (t.oid, t.toast))
                .chain(
                    (before.views.values())
                        .filter_map(|v| v.storage.as_ref().map(|t| (v.oid, t.toast))),
                )
                .flat_map(|(o, t)| [o, t])
                .collect();
            let old_stale = before.frozen_xids.keys().any(|o| !old_live.contains(o));
            // (A catalog stored by an older build may hold stale entries: they go once
            // their relation is touched again.)
            debug_assert!(old_stale || stale.is_empty(), "stale frozen xids {stale:?}");
            let missing: Vec<u32> = live
                .iter()
                .copied()
                .filter(|o| *o != 0 && !old_live.contains(o) && !self.cat.frozen_xids.contains_key(o))
                .collect();
            debug_assert!(missing.is_empty(), "frozen xids missing for {missing:?}");
        }
    }

    /// A relation's new storage (TRUNCATE, a rewrite) is frozen up to `xid`; a new TOAST
    /// table goes with it.
    pub(super) fn set_frozen_xid(&mut self, t: &Table, xid: u64) {
        self.cat.frozen_xids.insert(t.oid, xid);
        self.stamp_min_mxid(t.oid);
        if t.toast != 0 {
            self.cat.frozen_xids.insert(t.toast, xid);
            self.stamp_min_mxid(t.toast);
        }
    }

    /// GetOldestMultiXactId: the oldest MultiXactId a running transaction may still need
    /// (the next one when none may).
    pub(super) fn oldest_mxact(&self) -> u32 {
        let db = &self.ctx.sess.db;
        let xids = db.xids();
        let running = xids.oldest_running();
        db.multis.lock().oldest_needed((running < xids.next()).then_some(running))
    }

    /// New storage's relminmxid: GetOldestMultiXactId (kept only when it isn't the first).
    fn stamp_min_mxid(&mut self, rel: u32) {
        let m = self.oldest_mxact();
        if m == crate::txn::multixact::FIRST_MULTI {
            self.cat.min_mxids.remove(&rel);
        } else {
            self.cat.min_mxids.insert(rel, m as u64);
        }
    }

    /// Tables that had triggers before the statement keep relhastriggers (until VACUUM).
    fn keep_had_triggers(&mut self, before: &Catalog) {
        // (Those that still have triggers show relhastriggers anyway: only the tables that
        // lose their last trigger in this statement need remembering, and only the tables
        // it changed, and the ones their foreign keys reference, can.)
        let changed: std::collections::BTreeSet<u32> = (before.tables.changes(&self.cat.tables))
            .into_iter()
            .map(|(o, _, _)| o)
            .collect();
        #[cfg(debug_assertions)]
        let had_in = self.cat.had_triggers.clone();
        let lost = crate::exec::trigger::lost_triggers(before, &self.cat, &changed);
        let cat = &mut self.cat;
        cat.had_triggers.extend(lost);
        for o in &changed {
            if !cat.tables.contains_key(o) {
                cat.had_triggers.remove(o);
            }
        }
        #[cfg(debug_assertions)]
        {
            // As keeping every table that had triggers before the statement would show them.
            let now = crate::exec::trigger::triggered_tables(cat, false);
            let all: Vec<u32> = (had_in.iter().copied())
                .chain(crate::exec::trigger::triggered_tables(before, false))
                .filter(|t| cat.tables.contains_key(t) && !now.contains(t))
                .filter(|t| !cat.had_triggers.contains(t))
                .collect();
            debug_assert!(all.is_empty(), "relhastriggers lost for {all:?}");
        }
    }

    /// Tables the statement made or changed that came to need a TOAST table get one at its
    /// end, in oid order (ALTER TABLE's AlterTableCreateToastTable, CREATE TABLE AS).
    fn add_toast_tables(&mut self, before: &Catalog) {
        let need: Vec<u32> = before
            .tables
            .changes(&self.cat.tables)
            .into_iter()
            .filter_map(|(_, _, t)| t)
            .filter(|t| t.toast == 0 && t.needs_toast())
            .map(|t| t.oid)
            .collect();
        for oid in need {
            let mut t = (*self.cat.tables[&oid]).clone();
            self.cat.add_toast(&mut t);
            self.cat.put_table(t);
        }
    }

    /// pg_statistic rows go with their relation and column (RemoveStatistics). (A system
    /// catalog's, from an ANALYZE of it, stay: its columns don't change.)
    fn prune_colstats(&mut self) {
        let cat = &mut self.cat;
        let live = |rel: &u32, attnum: i16| -> bool {
            if *rel < crate::catalog::FIRST_USER_OID && crate::catalog::system::SysTable::by_oid(*rel).is_some() {
                return true;
            }
            if let Some(t) = cat
                .tables
                .get(rel)
                .cloned()
                .or_else(|| cat.views.get(rel).and_then(|v| v.storage.clone()))
            {
                return t
                    .columns
                    .get(attnum as usize - 1)
                    .is_some_and(|c| !c.dropped);
            }
            cat.indexes.contains_key(rel)
        };
        let gone: Vec<(u32, i16)> = cat
            .colstats
            .iter()
            .flat_map(|(r, rows)| rows.iter().map(move |s| (*r, s.attnum)))
            .filter(|(r, a)| !live(r, *a))
            .collect();
        for (r, a) in gone {
            if let Some(rows) = cat.colstats.get_mut(&r) {
                let rows = std::sync::Arc::make_mut(rows);
                rows.retain(|s| s.attnum != a);
                if rows.is_empty() {
                    cat.colstats.remove(&r);
                }
            }
        }
    }

    fn notice(&self, msg: impl Into<String>) {
        self.ctx.notice(super::notice(msg));
    }

    /// A notice with a SQLSTATE ("already exists, skipping" carries the duplicate-object code).
    fn notice_code(&self, c: &'static str, msg: impl Into<String>) {
        let mut e = super::notice(msg);
        e.code = c;
        self.ctx.notice(e);
    }

    /// Whether the statement was given no values, and so has no parameters: `CREATE VIEW v AS SELECT $1`.
    fn no_params(&self) -> bool {
        self.params.is_empty() && self.ctx.params.is_empty()
    }

    /// A binder over the catalog being edited.
    fn binder(&self) -> Binder<'c, 'a> {
        let mut b = Binder::new(self.ctx, self.params.clone());
        b.cat = Arc::new(self.cat.clone());
        b.param_domains = self.param_domains.clone();
        b.no_params = self.no_params();
        b.path = Some((*self.path).clone());
        b
    }

    /// `binder` for the query the command itself has: it sees the variables of the function the command runs in.
    fn query_binder(&self) -> Binder<'c, 'a> {
        self.binder().of_caller()
    }

    fn search_path(&self) -> &crate::catalog::names::SearchPath {
        &self.path
    }

    /// does_not_exist_skipping for an object on a relation (DROP TRIGGER / POLICY / RULE IF
    /// EXISTS): true, after the NOTICE, when the relation's schema or the relation is missing.
    fn skip_missing_relation(&self, rel: &[String]) -> bool {
        let (schema, table) = match rel {
            [s, t] => (Some(s.as_str()), t.as_str()),
            [t] => (None, t.as_str()),
            _ => return false,
        };
        if let Some(s) = schema
            && self.cat.schema_unchecked(s).is_none()
        {
            self.notice(format!("schema \"{s}\" does not exist, skipping"));
            return true;
        }
        if matches!(self.cat.lookup(schema, table, self.search_path()), Ok(None)) {
            self.notice(format!(
                "relation \"{}\" does not exist, skipping",
                rel.join(".")
            ));
            return true;
        }
        false
    }

    /// LookupExplicitNamespace: a schema an object is looked up in by its qualified name.
    fn schema_to_look_in(&self, name: &str) -> Result<u32> {
        self.search_path().namespace_oid(&self.cat, name)
    }

    /// get_namespace_oid: a schema a statement names as itself, which takes no right on it. (Objects in it
    /// are for `schema_to_look_in` and `schema_to_create_in`.)
    fn schema_named(&self, name: &str) -> Result<u32> {
        self.cat.schema_unchecked(name).map(|s| s.oid).ok_or_else(|| crate::catalog::no_such_schema(name))
    }

    /// Schema and name of a new object by its name as written (QualifiedNameGetCreationNamespace), the
    /// role's right to make one there checked.
    fn creation_target(&mut self, parts: &[String]) -> Result<(u32, String)> {
        let (schema, name) = self.creation_target_unchecked(parts)?;
        self.require_schema_create(schema)?;
        Ok((schema, name))
    }

    /// `creation_target` for a statement that looks whether the name is taken before it asks for CREATE on
    /// the schema: it calls `require_schema_create` itself.
    fn creation_target_unchecked(&mut self, parts: &[String]) -> Result<(u32, String)> {
        let schema = match parts {
            [.., sc, _] if sc == "pg_temp" => self.temp_schema()?,
            [.., sc, _] => self.schema_named(sc)?,
            [_] => self.default_schema()?,
            [] => return Err(crate::error::internal("object name")),
        };
        Ok((schema, crate::catalog::truncate_ident(&parts[parts.len() - 1])))
    }

    /// Where an unqualified non-relation CREATE goes: the first schema of the path, which is
    /// the session's temporary schema when the path names `pg_temp` first.
    fn default_schema(&self) -> Result<u32> {
        let raw = self
            .ctx
            .sess
            .settings
            .borrow()
            .get_raw("search_path")
            .unwrap_or_default();
        let first = crate::session::settings::parse_search_path(&raw, "");
        if first.first().is_some_and(|s| s == "pg_temp")
            && let Some(t) = self.cat.schema_unchecked("pg_temp")
        {
            return Ok(t.oid);
        }
        self.cat.creation_schema(self.search_path())
    }

    /// CreateTableAsRelExists: whether CREATE TABLE AS's target is there already; an error, or a notice `if_not_exists`. (Nobody's
    /// right to make one is asked yet.)
    fn target_exists(&self, rv: &pb::RangeVar, if_not_exists: bool) -> Result<bool> {
        let schema = match rv.schemaname.as_str() {
            _ if rv.relpersistence == "t" => self.cat.schema_unchecked("pg_temp").map(|s| s.oid),
            "pg_temp" => self.cat.schema_unchecked("pg_temp").map(|s| s.oid),
            "" => Some(self.cat.creation_schema(self.search_path())?),
            named => Some(self.schema_named(named)?),
        };
        let name = crate::catalog::truncate_ident(&rv.relname);
        if !schema.is_some_and(|s| self.cat.name_taken(s, &name)) {
            return Ok(false);
        }
        if !if_not_exists {
            return Err(Error::new(code::DUPLICATE_TABLE, format!("relation \"{name}\" already exists")));
        }
        self.notice_code(code::DUPLICATE_TABLE, format!("relation \"{name}\" already exists, skipping"));
        Ok(true)
    }

    /// Schema and name for a new relation. Temporary relations go to the session's schema.
    fn create_target(&mut self, rv: &pb::RangeVar) -> Result<(u32, String)> {
        let temp = rv.relpersistence == "t";
        let name = crate::catalog::truncate_ident(&rv.relname);
        if temp {
            if !rv.schemaname.is_empty() && rv.schemaname != "pg_temp" {
                let schema = self.schema_named(&rv.schemaname)?;
                if !self.own_temp(schema) {
                    self.require_schema_create(schema)?;
                    self.not_others_temp(schema)?;
                    return Err(Error::new(
                        code::INVALID_TABLE_DEFINITION,
                        "cannot create temporary relation in non-temporary schema",
                    ));
                }
            }
            self.require_temp_create()?;
            crate::session::maintain::check_temp(self.ctx.sess)?;
            return Ok((self.temp_schema()?, name));
        }
        let schema = if rv.schemaname.is_empty() {
            self.cat.creation_schema(self.search_path())?
        } else if rv.schemaname == "pg_temp" {
            self.temp_schema()?
        } else {
            self.schema_named(&rv.schemaname)?
        };
        if rv.relpersistence == "u"
            && self
                .cat
                .schemas
                .get(&schema)
                .is_some_and(|s| s.name.starts_with("pg_temp") || s.name.starts_with("pg_toast_temp"))
        {
            return Err(crate::sql::binder::ast::with_pos(
                Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    "only temporary relations may be created in temporary schemas",
                ),
                rv.location,
            ));
        }
        if schema == crate::catalog::PG_CATALOG_OID
            || schema == crate::catalog::INFORMATION_SCHEMA_OID
        {
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!(
                    "permission denied to create \"{}.{}\"",
                    self.cat.schema_name(schema),
                    name
                ),
            )
            .detail("System catalog modifications are currently disallowed."));
        }
        if self.own_temp(schema) {
            self.require_temp_create()?;
            crate::session::maintain::check_temp(self.ctx.sess)?;
        }
        self.require_schema_create(schema)?;
        self.not_others_temp(schema)?;
        Ok((schema, name))
    }

    /// RangeVarAdjustRelationPersistence: no relation goes into another session's temporary schema.
    fn not_others_temp(&self, schema: u32) -> Result<()> {
        let name = self.cat.schema_name(schema);
        if (name.starts_with("pg_temp_") || name.starts_with("pg_toast_temp_")) && !self.own_temp(schema) {
            return Err(Error::new(
                code::INVALID_TABLE_DEFINITION,
                "cannot create relations in temporary schemas of other sessions",
            ));
        }
        Ok(())
    }

    /// This session's temporary schema, created on first use together with the schema of
    /// its TOAST tables (InitTempTableNamespace).
    fn temp_schema(&mut self) -> Result<u32> {
        let name = self.ctx.sess.temp_schema();
        self.ctx.sess.temp_ns.set(true);
        let toast = name.replacen("pg_temp_", "pg_toast_temp_", 1);
        let mut found = None;
        for n in [name, toast] {
            if let Some(s) = self.cat.schema_unchecked(&n) {
                found = found.or(Some(s.oid));
                continue;
            }
            let oid = self.cat.alloc_oid();
            self.cat.schemas.insert(
                oid,
                crate::catalog::Schema {
                    oid,
                    name: n,
                    owner: crate::catalog::BOOTSTRAP_SUPERUSER_OID,
                },
            );
            found = found.or(Some(oid));
        }
        Ok(found.unwrap())
    }

    /// Runs `f`, this command's work on what `owner` owns, as its owner (`session::maintain`): what `f` binds and what
    /// it runs, both. (`f` has a context made inside the operation. The command's own resolves names by the caller's
    /// search_path: the body of an owner's SQL function bound there called what the caller has under its names.)
    fn as_owner<R>(&mut self, owner: u32, f: impl for<'x> FnOnce(&mut Ddl<'x, 'x>) -> R) -> R {
        let _owner = AsOwner::new(self.ctx.sess, owner);
        self.afresh(f)
    }

    /// Runs `f` in a context made now, which sees what the command saved so far; as whoever runs the command.
    fn afresh<R>(&mut self, f: impl for<'x> FnOnce(&mut Ddl<'x, 'x>) -> R) -> R {
        let caller = self.ctx;
        let ctx = caller.resynced();
        // (An owner's operation has a path of its own, the caller's is this command's again after it.)
        let (path, was) = (self.path.clone(), self.synced.version);
        let mut d = moved!(self, &ctx, self.sql);
        let r = f(&mut d);
        *self = moved!(d, caller, self.sql);
        self.path = if self.synced.version == was { path } else { path.over(&self.synced) };
        ctx.take_input_notices();
        caller.notices.borrow_mut().append(&mut ctx.notices.borrow_mut());
        if ctx.processed.get() != 0 {
            caller.processed.set(ctx.processed.get());
        }
        r
    }

    fn rv_schema(rv: &pb::RangeVar) -> Option<&str> {
        if rv.schemaname.is_empty() {
            None
        } else {
            Some(rv.schemaname.as_str())
        }
    }

    fn lookup(&self, rv: &pb::RangeVar) -> Result<Option<Relation>> {
        if rv.catalogname == crate::sql::binder::ast::BOUND_RELATION {
            return self.cat.lookup(Self::rv_schema(rv), &rv.relname, &self.search_path().as_bound());
        }
        self.cat
            .lookup(Self::rv_schema(rv), &rv.relname, self.search_path())
    }

    /// RangeVarGetRelidExtended: the relation `rv` names, locked until the transaction ends in the
    /// mode (a lockdefs.h number) `mode` gives for it, as the catalog has it once the lock is held.
    /// `check` is the command's callback: what it refuses doesn't wait for the lock. The name is
    /// looked up again after the lock: one that another transaction's DDL gave another relation
    /// meanwhile is let go and that one locked, one it dropped or renamed is None.
    fn open_locked(
        &mut self,
        rv: &pb::RangeVar,
        mode: impl Fn(&Relation) -> i32,
        check: impl Fn(&Self, &Relation) -> Result<()>,
    ) -> Result<Option<Relation>> {
        let mark = self.ctx.txn.borrow().lock_mark();
        let mut last: Option<u32> = None;
        loop {
            // (In the path as it is after the wait: `refresh_catalog`.)
            let found = self.lookup(rv)?;
            if let Some(oid) = last {
                if let Some(r) = found.as_ref().filter(|r| r.oid() == oid) {
                    // (The callback runs on every lookup: the owner may have changed meanwhile.)
                    check(self, r)?;
                    return Ok(found);
                }
                self.ctx.txn.borrow_mut().release_locks_since(mark);
            }
            let Some(r) = found else {
                return Ok(None);
            };
            check(self, &r)?;
            let (oid, mode) = (r.oid(), mode(&r));
            self.lock_seen(oid, mode, true)?;
            self.refresh_catalog()?;
            last = Some(oid);
        }
    }

    /// ChooseRelationName: `base`'s first name no relation in the schema has, those of
    /// transactions still running included (its snapshot is a dirty one). It is reserved as it is
    /// chosen, as `reserve_names` does when the command is saved.
    pub(super) fn choose_rel_name(&self, schema: u32, base: &crate::catalog::ObjectName) -> String {
        base.choose(|n| self.cat.name_taken(schema, n) || self.name_elsewhere(schema, n))
    }

    /// Whether another transaction gave a relation in `schema` this name: one still running, or
    /// one that committed since this command's catalog.
    fn name_elsewhere(&self, schema: u32, name: &str) -> bool {
        const RELNAME: u32 = 2663;
        let key = crate::txn::locks::catalog_name_key(RELNAME, schema, name);
        let skip = crate::txn::locks::WaitPolicy::SkipLocked;
        let ours = self.ctx.txn.borrow_mut().lock_unique_key(&key, None, None, skip, &|| name.to_string(), None);
        if !matches!(ours, Ok(true)) {
            return true;
        }
        let now = self.ctx.sess.db.latest_catalog();
        now.relation_entry(schema, name).is_some_and(|(_, oid)| !self.knew(oid))
    }

    /// Whether committed object `oid` (a schema, a relation or a composite type) isn't news to
    /// this command: it was there as the command read the catalog, or this transaction dropped
    /// it (it's in the catalog the transaction's was made from, and no longer in its own).
    fn knew(&self, oid: u32) -> bool {
        let has = |c: &Catalog| {
            c.schemas.contains_key(&oid)
                || c.tables.contains_key(&oid)
                || c.views.contains_key(&oid)
                || c.sequences.contains_key(&oid)
                || c.indexes.contains_key(&oid)
                || c.composites.contains_key(&oid)
        };
        let txn = self.ctx.txn.borrow();
        has(&self.synced)
            || txn.catalog_base().is_some_and(|b| has(&b)) && txn.changed_catalog().is_some_and(|own| !has(&own))
    }

    /// `open_locked` in `mode` with no check before the lock (relation_openrv).
    fn open_rel_locked(&mut self, rv: &pb::RangeVar, mode: i32) -> Result<Option<Relation>> {
        self.open_locked(rv, |_| mode, |_, _| Ok(()))
    }

    /// Whether others committed DDL since this command's catalog, which `refresh_catalog` would
    /// take in (after a lock that may have been waited for).
    fn moved_on(&self) -> bool {
        self.ctx.txn.borrow().catalog().version != self.synced.version
    }

    /// find_all_inheritors(oid, mode): `oid`'s descendants, each locked. One dropped while its
    /// lock was waited for is left out.
    fn lock_inheritors(&mut self, oid: u32, mode: i32) -> Result<()> {
        let mut seen = std::collections::HashSet::from([oid]);
        loop {
            let new: Vec<u32> = self.cat.inheritors(oid).into_iter().filter(|c| seen.insert(*c)).collect();
            for c in &new {
                let held = self.holds_relation(*c, mode);
                if !self.note_lock_ok(*c, mode)? && !held {
                    self.unlock_relation(*c, mode);
                }
            }
            let moved = self.moved_on();
            self.refresh_catalog()?;
            if new.is_empty() || !moved {
                return Ok(());
            }
        }
    }

    /// Whether the transaction holds relation `oid`'s lock in `mode` (a lockdefs.h number).
    fn holds_relation(&self, oid: u32, mode: i32) -> bool {
        let key = crate::txn::locks::relation_key_bytes(self.ctx.sess.db.oid, oid);
        crate::txn::locks::LockMode::from_number(mode).is_some_and(|m| self.ctx.txn.borrow().holds_lock_mode(&key, m))
    }

    /// UnlockRelationOid: a lock this command took on a relation it leaves alone after all.
    fn unlock_relation(&self, oid: u32, mode: i32) {
        let key = crate::txn::locks::relation_key_bytes(self.ctx.sess.db.oid, oid);
        if let Some(m) = crate::txn::locks::LockMode::from_number(mode) {
            self.ctx.txn.borrow_mut().unlock(&key, m);
        }
    }

    /// A RangeVar of a dotted name.
    fn name_rv(parts: &[String]) -> pb::RangeVar {
        pb::RangeVar {
            schemaname: if parts.len() > 1 { parts[parts.len() - 2].clone() } else { String::new() },
            relname: parts.last().cloned().unwrap_or_default(),
            inh: true,
            relpersistence: "p".into(),
            ..Default::default()
        }
    }

    /// The table named by `rv`, or an error naming what it is instead.
    fn table(&self, rv: &pb::RangeVar) -> Result<Arc<Table>> {
        let r = self.lookup(rv)?;
        self.as_table(rv, r)
    }

    /// `table`, of what `rv` was found to name.
    fn as_table(&self, rv: &pb::RangeVar, found: Option<Relation>) -> Result<Arc<Table>> {
        match found {
            Some(Relation::Table(t)) => Ok(t),
            Some(r) => {
                let e = Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{}\" is not a table", rv.relname),
                );
                Err(match r {
                    Relation::View(v) if v.materialized => {
                        e.hint("Use ALTER MATERIALIZED VIEW instead.")
                    }
                    Relation::View(_) => e.hint("Use ALTER VIEW instead."),
                    Relation::Sequence(_) => e.hint("Use ALTER SEQUENCE instead."),
                    _ => e,
                })
            }
            None => Err(crate::catalog::no_such_relation(
                Self::rv_schema(rv),
                &rv.relname,
            )),
        }
    }

    /// Every stored row of a table (as of this transaction), with its storage key.
    fn table_rows(&self, t: &Table) -> Result<Vec<(Vec<u8>, Row)>> {
        let mut out = Vec::new();
        for r in self.scan_rows(t) {
            self.ctx.check()?;
            out.push(r?);
        }
        Ok(out)
    }

    /// `table_rows`, or (`latest`) the newest committed rows plus this transaction's
    /// (GetLatestSnapshot: what a check made after waiting for a lock reads).
    fn table_rows_at(&self, t: &Table, latest: bool) -> Result<Vec<(Vec<u8>, Row)>> {
        if !latest || t.foreign.is_some() {
            return self.table_rows(t);
        }
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        let entries: Vec<(Vec<u8>, bytes::Bytes)> =
            self.ctx.txn.borrow().scan_latest(&start, &end).collect::<Result<_>>()?;
        let mut out = Vec::with_capacity(entries.len());
        for (k, v) in entries {
            self.ctx.check()?;
            out.push((k, decode_table_row(t, &v)?));
        }
        Ok(out)
    }

    /// `table_rows` a row at a time: nothing but the row being read is held (the scan
    /// holds no borrow of the transaction, so the caller may write as it reads).
    fn scan_rows(&self, t: &Table) -> TableRows {
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        TableRows {
            scan: self.ctx.txn.borrow().scan(&start, &end),
            table: Arc::new(t.clone()),
            need: None,
        }
    }

    /// `scan_rows` decoding only the columns `need` marks (the others NULL).
    fn scan_rows_need(&self, t: &Table, need: Vec<bool>) -> TableRows {
        TableRows {
            need: Some(need),
            ..self.scan_rows(t)
        }
    }

    /// How many rows a table stores (as of this transaction), none decoded.
    fn count_rows(&self, t: &Table) -> Result<usize> {
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        let mut n = 0;
        for r in self.ctx.txn.borrow().scan(&start, &end) {
            r?;
            n += 1;
        }
        Ok(n)
    }

    /// A table's rows with its partitions' (over its columns).
    fn tree_rows(&self, t: &Table) -> Result<Vec<Row>> {
        self.tree_rows_at(t, false)
    }

    /// `tree_rows`, or (`latest`) over the newest committed rows (`table_rows_at`).
    fn tree_rows_at(&self, t: &Table, latest: bool) -> Result<Vec<Row>> {
        if t.partkey.is_none() {
            return Ok(self.table_rows_at(t, latest)?.into_iter().map(|(_, r)| r).collect());
        }
        let mut out = Vec::new();
        for leaf in self.cat.leaves(t.oid) {
            let map: Vec<Option<usize>> = t
                .columns
                .iter()
                .map(|c| {
                    if c.dropped {
                        None
                    } else {
                        leaf.column_index(&c.name)
                    }
                })
                .collect();
            for (_, r) in self.table_rows_at(&leaf, latest)? {
                out.push(
                    map.iter()
                        .map(|m| m.map_or(crate::types::Value::Null, |j| r[j].clone()))
                        .collect(),
                );
            }
        }
        Ok(out)
    }

    /// Whether a table has any rows.
    fn has_rows(&self, t: &Table) -> Result<bool> {
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        Ok(self
            .ctx
            .txn
            .borrow()
            .scan(&start, &end)
            .next()
            .transpose()?
            .is_some())
    }

    fn qualified(&self, schema: u32, name: &str) -> String {
        self.cat.qualified_name(schema, name, self.search_path())
    }
}

/// A table's stored rows, decoded as they are read (`Ddl::scan_rows`).
pub(super) struct TableRows {
    scan: crate::txn::TxnScan,
    table: Arc<Table>,
    need: Option<Vec<bool>>,
}

impl Iterator for TableRows {
    type Item = Result<(Vec<u8>, Row)>;

    fn next(&mut self) -> Option<Self::Item> {
        let r = self.scan.next()?;
        Some(r.and_then(|(k, v)| {
            let row = match &self.need {
                Some(need) => crate::exec::scan::decode_table_row_need(&self.table, &v, need)?,
                None => decode_table_row(&self.table, &v)?,
            };
            Ok((k, row))
        }))
    }
}

/// The command name of a statement that writes (for "cannot execute X in a read-only
/// transaction"); None for statements a read-only transaction may run.
pub(crate) fn write_command(node: &NodeEnum) -> Option<String> {
    use NodeEnum as N;
    let ot = |t: i32| {
        object_type_word(pb::ObjectType::try_from(t).unwrap_or(pb::ObjectType::ObjectTable))
    };
    Some(match node {
        N::InsertStmt(_) => "INSERT".into(),
        N::UpdateStmt(_) => "UPDATE".into(),
        N::DeleteStmt(_) => "DELETE".into(),
        // Only DO NOTHING actions: nothing is written.
        N::MergeStmt(m)
            if m.merge_when_clauses.iter().all(|w| matches!(w.node.as_ref(), Some(N::MergeWhenClause(w)) if w.command_type == pb::CmdType::CmdNothing as i32)) =>
        {
            return None;
        }
        N::MergeStmt(_) => "MERGE".into(),
        N::SelectStmt(s) if crate::sql::binder::ast::select_into(s).is_some() => "SELECT INTO".into(),
        N::CreateTableAsStmt(s) if s.is_select_into => "SELECT INTO".into(),
        N::CreateStmt(_) => "CREATE TABLE".into(),
        N::CreateTableAsStmt(s) if s.objtype == pb::ObjectType::ObjectMatview as i32 => "CREATE MATERIALIZED VIEW".into(),
        N::CreateTableAsStmt(_) => "CREATE TABLE AS".into(),
        N::AlterTableStmt(s) => format!("ALTER {}", ot(s.objtype)),
        N::RenameStmt(s) => format!("ALTER {}", ot(s.rename_type)),
        N::AlterObjectSchemaStmt(s) => format!("ALTER {}", ot(s.object_type)),
        N::IndexStmt(_) => "CREATE INDEX".into(),
        N::ViewStmt(_) => "CREATE VIEW".into(),
        N::RefreshMatViewStmt(_) => "REFRESH MATERIALIZED VIEW".into(),
        N::CreateSeqStmt(_) => "CREATE SEQUENCE".into(),
        N::AlterSeqStmt(_) => "ALTER SEQUENCE".into(),
        N::CreateSchemaStmt(_) => "CREATE SCHEMA".into(),
        N::CreateEnumStmt(_) | N::CompositeTypeStmt(_) | N::CreateRangeStmt(_) => "CREATE TYPE".into(),
        N::AlterEnumStmt(_) => "ALTER TYPE".into(),
        N::CreateDomainStmt(_) => "CREATE DOMAIN".into(),
        N::CreateFunctionStmt(s) => (if s.is_procedure { "CREATE PROCEDURE" } else { "CREATE FUNCTION" }).into(),
        N::CreateExtensionStmt(_) => "CREATE EXTENSION".into(),
        N::CommentStmt(_) => "COMMENT".into(),
        N::DropStmt(s) => format!("DROP {}", ot(s.remove_type)),
        N::TruncateStmt(_) => "TRUNCATE TABLE".into(),
        N::CreateRoleStmt(_) => "CREATE ROLE".into(),
        N::AlterRoleStmt(_) => "ALTER ROLE".into(),
        N::DropRoleStmt(_) => "DROP ROLE".into(),
        N::GrantStmt(g) => (if g.is_grant { "GRANT" } else { "REVOKE" }).into(),
        N::CreatePolicyStmt(_) => "CREATE POLICY".into(),
        N::AlterPolicyStmt(_) => "ALTER POLICY".into(),
        N::CreateTrigStmt(_) => "CREATE TRIGGER".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectOperator as i32 => "CREATE OPERATOR".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectAggregate as i32 => "CREATE AGGREGATE".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectCollation as i32 => "CREATE COLLATION".into(),
        N::AlterCollationStmt(_) => "ALTER COLLATION".into(),
        N::AlterDatabaseRefreshCollStmt(_) => "ALTER DATABASE".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectTsdictionary as i32 => "CREATE TEXT SEARCH DICTIONARY".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectTsconfiguration as i32 => "CREATE TEXT SEARCH CONFIGURATION".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectTsparser as i32 => "CREATE TEXT SEARCH PARSER".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectTstemplate as i32 => "CREATE TEXT SEARCH TEMPLATE".into(),
        N::AlterTsdictionaryStmt(_) => "ALTER TEXT SEARCH DICTIONARY".into(),
        N::AlterTsconfigurationStmt(_) => "ALTER TEXT SEARCH CONFIGURATION".into(),
        N::AlterOperatorStmt(_) => "ALTER OPERATOR".into(),
        N::CreateOpFamilyStmt(_) => "CREATE OPERATOR FAMILY".into(),
        N::CreateOpClassStmt(_) => "CREATE OPERATOR CLASS".into(),
        N::AlterOpFamilyStmt(_) => "ALTER OPERATOR FAMILY".into(),
        N::CreateCastStmt(_) => "CREATE CAST".into(),
        N::CreateFdwStmt(_) => "CREATE FOREIGN DATA WRAPPER".into(),
        N::AlterFdwStmt(_) => "ALTER FOREIGN DATA WRAPPER".into(),
        N::CreateForeignServerStmt(_) => "CREATE SERVER".into(),
        N::AlterForeignServerStmt(_) => "ALTER SERVER".into(),
        N::CreateUserMappingStmt(_) => "CREATE USER MAPPING".into(),
        N::AlterUserMappingStmt(_) => "ALTER USER MAPPING".into(),
        N::DropUserMappingStmt(_) => "DROP USER MAPPING".into(),
        N::CreateConversionStmt(_) => "CREATE CONVERSION".into(),
        N::CreateAmStmt(_) => "CREATE ACCESS METHOD".into(),
        N::CreatePlangStmt(_) => "CREATE LANGUAGE".into(),
        N::CreateTransformStmt(_) => "CREATE TRANSFORM".into(),
        N::DefineStmt(s) if s.kind == pb::ObjectType::ObjectType as i32 => "CREATE TYPE".into(),
        N::AlterTypeStmt(_) => "ALTER TYPE".into(),
        _ => return None,
    })
}

/// `ALTER <word>` / `DROP <word>` for an object type.
pub(crate) fn object_type_word(t: pb::ObjectType) -> &'static str {
    use pb::ObjectType as O;
    match t {
        O::ObjectTable => "TABLE",
        O::ObjectView => "VIEW",
        O::ObjectMatview => "MATERIALIZED VIEW",
        O::ObjectIndex => "INDEX",
        O::ObjectSequence => "SEQUENCE",
        O::ObjectSchema => "SCHEMA",
        O::ObjectType => "TYPE",
        O::ObjectDomain => "DOMAIN",
        O::ObjectFunction => "FUNCTION",
        O::ObjectProcedure => "PROCEDURE",
        O::ObjectRoutine => "ROUTINE",
        O::ObjectAggregate => "AGGREGATE",
        O::ObjectExtension => "EXTENSION",
        O::ObjectDatabase => "DATABASE",
        O::ObjectRole => "ROLE",
        O::ObjectTrigger => "TRIGGER",
        O::ObjectPolicy => "POLICY",
        O::ObjectRule => "RULE",
        O::ObjectCollation => "COLLATION",
        O::ObjectForeignTable => "FOREIGN TABLE",
        O::ObjectTabconstraint => "TABLE",
        O::ObjectColumn => "TABLE",
        O::ObjectPublication => "PUBLICATION",
        O::ObjectSubscription => "SUBSCRIPTION",
        O::ObjectTablespace => "TABLESPACE",
        O::ObjectStatisticExt => "STATISTICS",
        O::ObjectOperator => "OPERATOR",
        O::ObjectTsdictionary => "TEXT SEARCH DICTIONARY",
        O::ObjectLargeobject => "LARGE OBJECT",
        O::ObjectTsconfiguration => "TEXT SEARCH CONFIGURATION",
        O::ObjectTsparser => "TEXT SEARCH PARSER",
        O::ObjectTstemplate => "TEXT SEARCH TEMPLATE",
        O::ObjectOpclass => "OPERATOR CLASS",
        O::ObjectOpfamily => "OPERATOR FAMILY",
        O::ObjectCast => "CAST",
        O::ObjectConversion => "CONVERSION",
        O::ObjectAccessMethod => "ACCESS METHOD",
        O::ObjectLanguage => "LANGUAGE",
        O::ObjectTransform => "TRANSFORM",
        O::ObjectFdw => "FOREIGN DATA WRAPPER",
        O::ObjectForeignServer => "SERVER",
        O::ObjectEventTrigger => "EVENT TRIGGER",
        _ => "OBJECT",
    }
}

/// Dotted name from a list of String nodes, for messages.
pub(crate) fn dotted(names: &[pb::Node]) -> String {
    crate::sql::binder::ast::names(names).join(".")
}

/// The DefElem options of a statement.
pub(crate) fn def_elems(list: &[pb::Node]) -> impl Iterator<Item = &pb::DefElem> {
    list.iter().filter_map(|n| match inner(n) {
        Some(NodeEnum::DefElem(d)) => Some(d.as_ref()),
        _ => None,
    })
}

/// A transaction statement's command name.
pub(crate) fn transaction_tag(t: &pb::TransactionStmt) -> &'static str {
    use pb::TransactionStmtKind as K;
    match K::try_from(t.kind).unwrap_or(K::TransStmtBegin) {
        K::TransStmtStart => "START TRANSACTION",
        K::TransStmtCommit => "COMMIT",
        K::TransStmtRollback | K::TransStmtRollbackTo => "ROLLBACK",
        K::TransStmtSavepoint => "SAVEPOINT",
        K::TransStmtRelease => "RELEASE",
        K::TransStmtPrepare => "PREPARE TRANSACTION",
        K::TransStmtCommitPrepared => "COMMIT PREPARED",
        K::TransStmtRollbackPrepared => "ROLLBACK PREPARED",
        _ => "BEGIN",
    }
}
