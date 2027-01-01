//! CREATE TABLE, CREATE TABLE AS, ALTER TABLE, TRUNCATE, LOCK, and the constraint and
//! table-rewrite machinery they share.

use super::rights::{Done, Mine};
use super::stored::{Reprint, Written};
use crate::session::maintain::{AsOwner, Operation};
use super::{Ddl, def_elems};
use crate::catalog::system;
use crate::catalog::{
    Catalog, Column, Constraint, ConstraintKind, FkAction, Identity, Index, IndexColumn, IndexKey,
    Relation, Sequence, Table, ViewDef, quote_ident,
};
use crate::error::{Error, Result, code};
use crate::exec::scan::{data_key, index_entry_key, index_value_prefix};
use crate::exec::heldrows::HeldRows;
use crate::exec::workmem::Held;
use crate::exec::{Row, Stored, collect};
use crate::sql::binder::place::Place;
use crate::sql::binder::ast::{self, inner, names, with_pos};
use crate::sql::binder::{Clause, Transitions, resolve_type_name, serial_type};
use crate::sql::expr::{Expr, eval};
use crate::sql::plan::{BoundIndex, OutCol};
use crate::txn::catmerge;
use crate::types::text::format_value;
use crate::types::{DataType, Value};
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::collections::HashSet;
use std::sync::Arc;

/// The error for not-null declarations of a column that disagree about NO INHERIT
/// (transformColumnDefinition's when both are in the column definition,
/// AddRelationNotNullConstraints' when one is a table constraint).
fn no_inherit_conflict(table_level: bool, column: &str) -> Error {
    Error::new(
        code::SYNTAX_ERROR,
        if table_level {
            format!("conflicting NO INHERIT declaration for not-null constraint on column \"{column}\"")
        } else {
            format!("conflicting NO INHERIT declarations for not-null constraints on column \"{column}\"")
        },
    )
}

/// CREATE TABLE's not-null declarations, one per column: a name given once is the
/// constraint's, two different names or disagreeing NO INHERIT are errors.
fn merge_not_nulls(not_nulls: Vec<Pending>, t: &Table) -> Result<Vec<Pending>> {
    let mut merged: Vec<Pending> = Vec::new();
    for p in not_nulls {
        let Pending::NotNull {
            col,
            name,
            no_inherit,
            table_level,
            ..
        } = &p
        else {
            merged.push(p);
            continue;
        };
        let Some(Pending::NotNull {
            name: n0,
            no_inherit: ni0,
            table_level: tl0,
            ..
        }) = merged
            .iter_mut()
            .find(|m| matches!(m, Pending::NotNull { col: c, .. } if c == col))
        else {
            merged.push(p);
            continue;
        };
        if let (Some(a), Some(b)) = (n0.as_ref(), name.as_ref())
            && a != b
        {
            return Err(Error::new(
                code::INTERNAL_ERROR,
                format!("conflicting not-null constraint names \"{a}\" and \"{b}\""),
            ));
        }
        if *ni0 != *no_inherit {
            return Err(no_inherit_conflict(*table_level || *tl0, &t.columns[*col].name));
        }
        if n0.is_none() {
            *n0 = name.clone();
        }
    }
    Ok(merged)
}

/// Placeholder attrdef oid of a column default copied by LIKE: allocated once the TOAST
/// table exists.
const LIKE_DEF: u32 = u32::MAX;

/// A pending CHECK's expression.
#[derive(Clone)]
pub(super) enum CheckExpr {
    /// As the statement wrote it.
    Written(Box<pb::Node>),
    /// Another table's (LIKE), as stored.
    Stored(crate::catalog::Def),
}

impl CheckExpr {
    pub(super) fn written(c: &pb::Constraint) -> CheckExpr {
        CheckExpr::Written(c.raw_expr.clone().unwrap())
    }
}

/// A constraint waiting for its table's columns to exist.
pub(super) enum Pending {
    NotNull {
        col: usize,
        name: Option<String>,
        no_inherit: bool,
        /// ALTER TABLE ... ADD CONSTRAINT ... NOT NULL ... NOT VALID.
        not_valid: bool,
        /// Declared as a table constraint (not in a column definition).
        table_level: bool,
    },
    Check {
        name: Option<String>,
        expr: CheckExpr,
        col: Option<usize>,
        not_valid: bool,
        no_inherit: bool,
        enforced: bool,
    },
    Index {
        primary: bool,
        name: Option<String>,
        cols: Vec<usize>,
        include: Vec<usize>,
        nulls_not_distinct: bool,
        loc: i32,
        deferrable: bool,
        initially_deferred: bool,
        options: Vec<String>,
        /// USING INDEX TABLESPACE.
        space: String,
    },
    Exclusion(Box<PendingExclusion>),
    Fk(Box<PendingFk>),
    /// LIKE src INCLUDING ...: what is copied once the table exists (expandTableLikeClause,
    /// after the TOAST table): the copied defaults' attrdefs (`defaults`, column indexes),
    /// the checks (by name), then indexes, statistics and comments.
    Like {
        src: Arc<Table>,
        defaults: Vec<usize>,
        checks: Vec<Pending>,
        indexes: bool,
        comments: bool,
        constraints: bool,
        statistics: bool,
    },
}

pub(super) struct PendingExclusion {
    name: Option<String>,
    method: String,
    /// IndexElem nodes, with their operators' names.
    elems: Vec<pb::Node>,
    ops: Vec<Vec<String>>,
    including: Vec<pb::Node>,
    predicate: Option<pb::Node>,
    options: Vec<pb::Node>,
    deferrable: bool,
    initially_deferred: bool,
    /// PRIMARY KEY ('p') or UNIQUE ('u') ... WITHOUT OVERLAPS.
    period: Option<char>,
}

pub(super) struct PendingFk {
    name: Option<String>,
    pub(super) cols: Vec<usize>,
    ref_rv: pb::RangeVar,
    ref_cols: Vec<String>,
    on_delete: FkAction,
    on_update: FkAction,
    match_full: bool,
    deferrable: bool,
    initially_deferred: bool,
    not_valid: bool,
    enforced: bool,
    /// FOREIGN KEY (..., PERIOD col) / REFERENCES t (..., PERIOD col).
    period: bool,
    pk_period: bool,
    /// ON DELETE SET NULL / DEFAULT (columns).
    del_set_cols: Vec<String>,
}

/// transformConstraintAttrs: a column's constraints with DEFERRABLE / INITIALLY ... /
/// [NOT] ENFORCED folded into the constraint they follow.
pub(super) fn transform_constraint_attrs(list: &[pb::Node]) -> Result<Vec<pb::Constraint>> {
    use pb::ConstrType as C;
    let mut out: Vec<pb::Constraint> = Vec::new();
    let (mut saw_deferrability, mut saw_initially, mut saw_enforced) = (false, false, false);
    let misplaced = |what: &str, loc: i32| {
        with_pos(
            Error::new(code::SYNTAX_ERROR, format!("misplaced {what} clause")),
            loc,
        )
    };
    let multiple = |what: &str, loc: i32| {
        with_pos(
            Error::new(
                code::SYNTAX_ERROR,
                format!("multiple {what} clauses not allowed"),
            ),
            loc,
        )
    };
    let must_defer = |loc: i32| {
        with_pos(
            Error::new(
                code::SYNTAX_ERROR,
                "constraint declared INITIALLY DEFERRED must be DEFERRABLE",
            ),
            loc,
        )
    };
    for n in list {
        let Some(NodeEnum::Constraint(con)) = inner(n) else {
            continue;
        };
        let loc = con.location;
        let kind = C::try_from(con.contype).unwrap_or(C::Undefined);
        let last = out.last_mut();
        let supports = last.as_ref().is_some_and(|l| {
            matches!(
                C::try_from(l.contype),
                Ok(C::ConstrPrimary | C::ConstrUnique | C::ConstrExclusion | C::ConstrForeign)
            )
        });
        let enforceable = last.as_ref().is_some_and(|l| {
            matches!(
                C::try_from(l.contype),
                Ok(C::ConstrCheck | C::ConstrForeign)
            )
        });
        match kind {
            C::ConstrAttrDeferrable | C::ConstrAttrNotDeferrable => {
                let word = if kind == C::ConstrAttrDeferrable {
                    "DEFERRABLE"
                } else {
                    "NOT DEFERRABLE"
                };
                let Some(last) = last.filter(|_| supports) else {
                    return Err(misplaced(word, loc));
                };
                if saw_deferrability {
                    return Err(multiple("DEFERRABLE/NOT DEFERRABLE", loc));
                }
                saw_deferrability = true;
                last.deferrable = kind == C::ConstrAttrDeferrable;
                if !last.deferrable && saw_initially && last.initdeferred {
                    return Err(must_defer(loc));
                }
            }
            C::ConstrAttrDeferred | C::ConstrAttrImmediate => {
                let word = if kind == C::ConstrAttrDeferred {
                    "INITIALLY DEFERRED"
                } else {
                    "INITIALLY IMMEDIATE"
                };
                let Some(last) = last.filter(|_| supports) else {
                    return Err(misplaced(word, loc));
                };
                if saw_initially {
                    return Err(multiple("INITIALLY IMMEDIATE/DEFERRED", loc));
                }
                saw_initially = true;
                last.initdeferred = kind == C::ConstrAttrDeferred;
                if last.initdeferred {
                    if !saw_deferrability {
                        last.deferrable = true;
                    } else if !last.deferrable {
                        return Err(must_defer(loc));
                    }
                }
            }
            C::ConstrAttrEnforced | C::ConstrAttrNotEnforced => {
                let word = if kind == C::ConstrAttrEnforced {
                    "ENFORCED"
                } else {
                    "NOT ENFORCED"
                };
                let Some(last) = last.filter(|_| enforceable) else {
                    return Err(misplaced(word, loc));
                };
                if saw_enforced {
                    return Err(multiple("ENFORCED/NOT ENFORCED", loc));
                }
                saw_enforced = true;
                last.is_enforced = kind == C::ConstrAttrEnforced;
                if !last.is_enforced {
                    last.skip_validation = true;
                    last.initially_valid = false;
                }
            }
            _ => {
                out.push((**con).clone());
                (saw_deferrability, saw_initially, saw_enforced) = (false, false, false);
            }
        }
    }
    Ok(out)
}

fn fk_action(s: &str) -> FkAction {
    match s {
        "r" => FkAction::Restrict,
        "c" => FkAction::Cascade,
        "n" => FkAction::SetNull,
        "d" => FkAction::SetDefault,
        _ => FkAction::NoAction,
    }
}

/// Rows available for ALTER's final measure and, when computed at
/// placement, the live heap pages they pack into. Or no rows (they weren't held), and what the index builds measured of them.
pub(crate) struct RewrittenRows {
    pub(super) rows: Vec<(Vec<u8>, Row)>,
    pub(super) live: Option<i32>,
    pub(super) measure: Option<super::vacuum::RowMeasure>,
    /// What `rows` take.
    _held: Option<Held>,
}

/// A rewrite waits for every row to pass before storing any. Keep the entries
/// in insertion order, with the number in each row (a partial index can skip it).
struct RewriteEntries {
    data: Vec<u8>,
    ends: Vec<usize>,
    counts: Vec<usize>,
}

impl RewriteEntries {
    /// With every index represented in every row, each column of the packed
    /// entries is a whole index. Each entry is fresh and ends in its row id.
    /// The sink must have accepted the heap, excluding savepoints and SSI.
    fn runs_ok(&self, t: &Table, indexes: &[BoundIndex], ctx: &crate::exec::ExecCtx) -> Result<bool> {
        use crate::storage::keys::{index_prefix, prefix_end};
        if indexes.is_empty() || self.counts.is_empty() || self.counts.iter().any(|&n| n != indexes.len()) {
            return Ok(false);
        }
        let txn = ctx.txn.borrow();
        for bix in indexes {
            let start = index_prefix(t.oid, bix.index.id);
            if !txn.index_runs_direct(&start, &prefix_end(&start))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The heap sink has closed, so its journal place is past all earlier
    /// snapshots. Write each index at that place, sorting its entries here
    /// without copying them and their data keys through the sink again.
    fn write_runs(&self, width: usize, first: &[u8], ctx: &crate::exec::ExecCtx) -> Result<()> {
        let key = |i: usize| {
            let start = if i == 0 { 0 } else { self.ends[i - 1] };
            &self.data[start..self.ends[i]]
        };
        let mut order = Vec::with_capacity(self.counts.len());
        for col in 0..width {
            order.clear();
            for i in (col..self.ends.len()).step_by(width) {
                ctx.check()?;
                let prefix = crate::exec::sizing::btest::key_prefix(&key(i)[8..]);
                order.push(([(prefix >> 64) as u64, prefix as u64], i));
            }
            crate::sort::radix_sort_by(&mut order, |e| e.0, |a, b| a.0.cmp(&b.0).then_with(|| key(a.1).cmp(key(b.1))));
            debug_assert!(order.windows(2).all(|p| key(p[0].1) < key(p[1].1)));
            ctx.txn.borrow_mut().put_index_run(&first[..8], &mut |emit| {
                for &(_, i) in &order {
                    emit(key(i), first.len() - 8)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

impl Ddl<'_, '_> {
    // ── CREATE TABLE ──

    /// The stand-alone composite type of CREATE TABLE ... OF / ALTER TABLE ... OF.
    fn typed_table_type(&mut self, tn: &pb::TypeName) -> Result<Arc<crate::catalog::CompositeType>> {
        let (mut ty, _) = resolve_type_name(&self.cat, self.search_path(), tn)?;
        // (check_of_type: the type's relation is locked, against a change that wouldn't reach the table.)
        if let DataType::Row(rt) = &ty
            && let Some(relid) = self.cat.composites.get(&rt.oid).map(|c| c.relid)
        {
            self.note_lock(relid, lockmode::ACCESS_SHARE)?;
            self.refresh_catalog()?;
            ty = resolve_type_name(&self.cat, self.search_path(), tn)?.0;
        }
        let comp = match &ty {
            DataType::Row(rt) => self.cat.composites.get(&rt.oid).cloned(),
            _ => None,
        };
        match comp {
            Some(c) => Ok(c),
            _ if matches!(ty, DataType::Row(_)) => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("type {} is the row type of another table", ty.display()),
            )
            .detail(
                "A typed table must use a stand-alone composite type created with CREATE TYPE.",
            )),
            _ => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("type {} is not a composite type", ty.display()),
            )),
        }
    }

    /// ON COMMIT: only for temporary tables.
    fn check_on_commit(&self, action: i32, rv: &pb::RangeVar) -> Result<()> {
        use pb::OnCommitAction as A;
        let action = A::try_from(action).unwrap_or(A::OncommitNoop);
        if !matches!(action, A::OncommitNoop | A::Undefined) && rv.relpersistence != "t" {
            return Err(Error::new(
                code::INVALID_TABLE_DEFINITION,
                "ON COMMIT can only be used on temporary tables",
            ));
        }
        Ok(())
    }

    /// Remember what commits do to a new temporary table (register_on_commit_action).
    fn register_on_commit(&self, action: i32, oid: u32) {
        use pb::OnCommitAction as A;
        match A::try_from(action) {
            Ok(A::OncommitDeleteRows) => self.ctx.sess.on_commit.borrow_mut().push((oid, false)),
            Ok(A::OncommitDrop) => self.ctx.sess.on_commit.borrow_mut().push((oid, true)),
            _ => {}
        }
    }

    pub(super) fn create_table(&mut self, s: &pb::CreateStmt) -> Result<String> {
        let rv = s.relation.as_ref().unwrap();
        let of_type = match &s.of_typename {
            Some(tn) => Some(self.typed_table_type(tn)?),
            None => None,
        };
        let (schema, name) = self
            .create_target(rv)
            // (A schema lookup's error points at the name; heap_create's system-catalog
            // check doesn't.)
            .map_err(|e| {
                if e.message.starts_with("permission denied to create") {
                    e
                } else {
                    crate::sql::binder::ast::with_pos(e, rv.location)
                }
            })?;
        if s.partspec.is_some()
            && !s.inh_relations.is_empty()
            && s.partbound.is_none()
            && !(s.if_not_exists && self.cat.name_taken(schema, &name))
        {
            return Err(Error::new(
                code::INVALID_OBJECT_DEFINITION,
                "cannot create partitioned table as inheritance child",
            ));
        }
        self.check_on_commit(s.oncommit, rv)?;
        if s.partspec.is_some() && rv.relpersistence == "u" {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "partitioned tables cannot be unlogged",
            ));
        }
        // DefineRelation's tablespace: named, a partition's parent's, or the default (a
        // foreign table has none).
        let spc = {
            let inherited = if s.partbound.is_some() {
                s.inh_relations
                    .first()
                    .and_then(|n| match inner(n) {
                        Some(NodeEnum::RangeVar(p)) => self.lookup(p).ok().flatten(),
                        _ => None,
                    })
                    .map(|r| self.cat.rel_tablespace(r.oid()))
                    .filter(|o| *o != 0)
            } else {
                None
            };
            let spc = self.choose_tablespace(
                &s.tablespacename,
                s.partspec.is_some(),
                rv.relpersistence == "t",
                inherited,
            )?;
            if self.creating_foreign.is_some() { 0 } else { spc }
        };
        if self.cat.name_taken(schema, &name) {
            if s.if_not_exists {
                self.notice_code(
                    code::DUPLICATE_TABLE,
                    format!("relation \"{name}\" already exists, skipping"),
                );
                return Ok("CREATE TABLE".into());
            }
            return Err(Error::new(
                code::DUPLICATE_TABLE,
                format!("relation \"{name}\" already exists"),
            ));
        }
        // As DefineRelation allocates them: the serial and identity columns' sequences, the
        // table and its row type, then (below) defaults, checks, not-nulls and indexes.
        let own_seqs = s
            .table_elts
            .iter()
            .filter(|e| match inner(e) {
                Some(NodeEnum::ColumnDef(cd)) => {
                    cd.type_name.as_ref().and_then(serial_type).is_some()
                        || cd.constraints.iter().any(|c| matches!(inner(c), Some(NodeEnum::Constraint(c)) if c.contype == pb::ConstrType::ConstrIdentity as i32))
                }
                _ => false,
            })
            .count();
        self.seq_oids = (0..own_seqs).map(|_| self.cat.alloc_oid()).collect();
        let oid = self.cat.alloc_oid();
        self.register_on_commit(s.oncommit, oid);
        let (rowtype, rowarray) = self.cat.alloc_rowtype();
        let mut t = Table {
            oid,
            schema,
            name: name.clone(),
            owner: self.me(),
            columns: Vec::new(),
            pkey: None,
            pkey_index: None,
            pkey_unkeyed: false,
            indexes: Vec::new(),
            constraints: Vec::new(),
            next_index_id: 1,
            rowid_seq: None,
            // (RangeVarAdjustRelationPersistence: made in a temporary schema, it is
            // temporary.)
            temporary: rv.relpersistence == "t"
                || self
                    .cat
                    .schemas
                    .get(&schema)
                    .is_some_and(|s| s.name.starts_with("pg_temp")),
            unlogged: rv.relpersistence == "u",
            comment: None,
            rowtype,
            rowarray,
            toast: 0,
            toast_relname: None,
            toast_indname: None,
            rls: false,
            rls_force: false,
            of_type: 0,
            inherits: Vec::new(),
            partkey: None,
            partbound: None,
            options: Vec::new(),
            replident: None,
            foreign: self.creating_foreign.take(),
            detach_pending: false,
        };
        t.options = heap_options(&s.options, &[], false)?;
        if s.partspec.is_some() && partitioned_refuses(&t.options) {
            return Err(partitioned_options());
        }
        let mut pending = Vec::new();
        let mut seqs = Vec::new();
        // (Parse analysis locks the relations LIKE names, before the parents; `like_clause`
        // reads them and reports what is wrong with one.)
        for e in &s.table_elts {
            if let Some(NodeEnum::TableLikeClause(l)) = inner(e)
                && let Some(rv) = &l.relation
            {
                const INDEXES: u32 = 1 << 6;
                if self.lookup(rv).is_ok()
                    && let Some(Relation::Table(src)) = self.open_rel_locked(rv, lockmode::ACCESS_SHARE)?
                    && l.options & INDEXES != 0
                {
                    // (Each opened and let go again: index_close with its lock.)
                    let mark = self.ctx.txn.borrow().lock_mark();
                    for i in src.indexes.iter().chain(&src.pkey_index) {
                        self.note_lock(*i, lockmode::ACCESS_SHARE)?;
                    }
                    self.ctx.txn.borrow_mut().release_locks_since(mark);
                }
            }
        }
        // PARTITION OF: the parent's columns, and a bound against its key.
        let mut bound = None;
        let parents = match &s.partbound {
            Some(spec) => {
                let Some(NodeEnum::RangeVar(prv)) = s.inh_relations.first().and_then(inner) else {
                    return Err(crate::error::internal("partition without parent"));
                };
                let parent = self.partitioned_parent(prv)?;
                self.name_free(schema, &name)?;
                if t.temporary && !parent.temporary {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!(
                            "cannot create a temporary relation as partition of permanent relation \"{}\"",
                            parent.name
                        ),
                    ));
                }
                if !t.temporary && parent.temporary {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!(
                            "cannot create a permanent relation as partition of temporary relation \"{}\"",
                            parent.name
                        ),
                    ));
                }
                if self.ctx.sess.others_temp(&self.cat, parent.schema) {
                    return Err(Error::new(code::WRONG_OBJECT_TYPE, "cannot create as partition of temporary relation of another session"));
                }
                self.require_owner(parent.owner, "table", &parent.name)?;
                self.not_in_use(parent.oid, "CREATE TABLE .. PARTITION OF", &parent.name)?;
                // (Its rows' partition constraint changes with every new partition.)
                if let Some(d) = self.cat.default_partition(parent.oid) {
                    self.note_lock(d, lockmode::ACCESS_EXCLUSIVE)?;
                }
                self.default_not_being_written(parent.oid, "CREATE TABLE .. PARTITION OF")?;
                // (The partition's indexes are attached to the parent's.)
                for i in parent.indexes.iter().chain(&parent.pkey_index) {
                    self.note_lock(*i, lockmode::SHARE_UPDATE_EXCLUSIVE)?;
                }
                bound = Some((crate::catalog::partition::compared(self.partition_bound(&parent, spec))?, spec, parent.clone()));
                vec![parent]
            }
            None => self.inherit_parents(&s.inh_relations, t.temporary)?,
        };
        self.name_free(schema, &name)?;
        // A partitioned table's `roll_pk_clustered` passes to its new partitions (unless
        // the partition's own WITH names it).
        if bound.is_some()
            && !t.is_foreign()
            && parents[0].pk_clustered()
            && !names_pk_clustered(&t.options)
        {
            t.options.push(format!("{}=true", crate::catalog::PK_CLUSTERED));
        }
        let mut inh = if parents.is_empty() {
            None
        } else {
            Some(self.inherit_from(&mut t, &parents)?)
        };
        // (Defaults are cooked once every column exists, with positions: ADD COLUMN's have none.)
        let outer_defaults = self.defer_defaults.replace(Vec::new());
        if bound.is_some() {
            // A partition's identity columns share their partitioned table's sequence.
            share_identity(&parents[0], &mut t);
        }
        let mut local_pos = 0;
        if let Some(comp) = &of_type {
            // The type's attributes are the columns; `name WITH OPTIONS ...` adds to one.
            t.of_type = comp.oid;
            let mut seen = std::collections::HashSet::new();
            for e in &s.table_elts {
                if let Some(NodeEnum::ColumnDef(cd)) = inner(e) {
                    if !comp.fields.iter().any(|(n, _)| *n == cd.colname) {
                        return Err(Error::new(
                            code::UNDEFINED_COLUMN,
                            format!("column \"{}\" does not exist", cd.colname),
                        ));
                    }
                    // (MergeAttributes: one set of options merges into the type's column.)
                    if !seen.insert(cd.colname.as_str()) {
                        return Err(Error::new(
                            code::DUPLICATE_COLUMN,
                            format!("column \"{}\" specified more than once", cd.colname),
                        ));
                    }
                }
            }
            for (fname, _) in &comp.fields {
                let opts = s.table_elts.iter().find_map(|e| match inner(e) {
                    Some(NodeEnum::ColumnDef(cd)) if cd.colname == *fname => Some((**cd).clone()),
                    _ => None,
                });
                let cd = opts.unwrap_or_else(|| pb::ColumnDef {
                    colname: fname.clone(),
                    is_local: true,
                    ..Default::default()
                });
                self.column_def(&mut t, &cd, &mut pending, &mut seqs)?;
            }
        }
        let mut late_not_nulls: Vec<pb::Constraint> = Vec::new();
        // Generated columns are checked after the loop, once every column exists (cookDefault
        // runs after the columns are made).
        // MergeAttributes: a partition's column list names each column once.
        if bound.is_some() {
            let mut seen = std::collections::HashSet::new();
            for e in &s.table_elts {
                if let Some(NodeEnum::ColumnDef(cd)) = inner(e)
                    && !seen.insert(cd.colname.as_str())
                {
                    return Err(Error::new(
                        code::DUPLICATE_COLUMN,
                        format!("column \"{}\" specified more than once", cd.colname),
                    ));
                }
            }
        }
        let outer_deferred = self.defer_generated.replace(Vec::new());
        // Table constraints, with where they come among the columns' own: transformed once
        // every column is known (transformCreateStmt only collects them), so a key may name
        // a column defined after it.
        let mut table_cons: Vec<(usize, &pb::Constraint)> = Vec::new();
        for e in &s.table_elts {
            match inner(e) {
                Some(NodeEnum::ColumnDef(_)) if of_type.is_some() => {}
                Some(NodeEnum::ColumnDef(cd)) if bound.is_some() => {
                    self.partition_column_def(&mut t, cd, &mut pending)?
                }
                Some(NodeEnum::ColumnDef(cd)) => match &mut inh {
                    Some(inh) => {
                        local_pos += 1;
                        self.child_column_def(&mut t, inh, cd, local_pos, &mut pending, &mut seqs)?
                    }
                    None => self.column_def(&mut t, cd, &mut pending, &mut seqs)?,
                },
                // A table NOT NULL constraint may name a column defined after it.
                Some(NodeEnum::Constraint(c))
                    if c.contype == pb::ConstrType::ConstrNotnull as i32 =>
                {
                    late_not_nulls.push((**c).clone());
                }
                Some(NodeEnum::Constraint(c)) => table_cons.push((pending.len(), c)),
                Some(NodeEnum::TableLikeClause(l)) => {
                    self.like_clause(&mut t, l, &mut pending, &mut seqs)?
                }
                _ => return Err(crate::error::unsupported("this table element")),
            }
        }
        let mut added = 0;
        for (at, c) in table_cons {
            if let Some(p) = self.table_constraint(&t, c, None)? {
                pending.insert(at + added, p);
                added += 1;
            }
        }
        let deferred =
            std::mem::replace(&mut self.defer_generated, outer_deferred).unwrap_or_default();
        let defaults =
            std::mem::replace(&mut self.defer_defaults, outer_defaults).unwrap_or_default();
        // The expressions are cooked once the relation exists (its name may be in them),
        // in column order, defaults and generation expressions alike.
        if (!deferred.is_empty() || !defaults.is_empty()) && !self.cat.tables.contains_key(&t.oid)
        {
            self.cat.put_table(t.clone());
            // (Their pg_attrdef rows' oids, taken here, are theirs once stored too.)
            for (c, put) in t.columns.iter_mut().zip(&self.cat.tables[&t.oid].columns) {
                c.def_oid = put.def_oid;
            }
        }
        // (So are the serial columns' sequences, which transformColumnDefinition creates
        // before the table: a default may name one, nextval('t_id_seq').)
        if !defaults.is_empty() {
            for sq in &seqs {
                if !self.cat.sequences.contains_key(&sq.oid) {
                    self.cat.put_sequence(sq.clone());
                }
            }
        }
        // (Column, expression, a default's type.)
        let mut cook: Vec<(usize, pb::Node, Option<DataType>, String)> = Vec::new();
        for (name, e) in deferred {
            // (Merged into an inherited column, it may have moved.)
            if let Some(idx) = t.column_index(&name) {
                cook.push((idx, e, None, name));
            }
        }
        for (name, e, ty) in defaults {
            if let Some(idx) = t.column_index(&name) {
                cook.push((idx, e, Some(ty), name));
            }
        }
        cook.sort_by_key(|c| c.0);
        for (idx, e, default, name) in cook {
            match default {
                Some(ty) => {
                    self.check_default(&e, &ty, t.columns[idx].domain, &name)?;
                    // (A NULL one isn't kept.)
                    if t.columns[idx].default.as_ref().is_some_and(crate::catalog::Def::is_unstored) {
                        t.columns[idx].default = Some(self.store_column_default(&e, &ty, t.columns[idx].domain, &name)?);
                    }
                }
                None if t.columns[idx].generated.is_some() => {
                    self.check_generated(&t, idx, &e, true)?;
                    t.columns[idx].generated = Some(self.store_generated(&t, idx, &e)?);
                }
                None => {}
            }
        }
        debug_assert!(!t.columns.iter().any(|c| c.default.iter().chain(&c.generated).any(crate::catalog::Def::is_unstored)));
        for c in &late_not_nulls {
            if let Some(p) = self.table_constraint(&t, c, None)? {
                pending.push(p);
            }
        }
        if let Some(inh) = &inh {
            self.check_inherited(&t, inh)?;
        }
        if t.columns.len() > 1600 {
            return Err(Error::new(
                code::TOO_MANY_COLUMNS,
                "tables can have at most 1600 columns",
            ));
        }
        if let Some((b, spec, parent)) = bound {
            crate::catalog::partition::compared(self.check_new_bound(&parent, &t.name, &b, spec, None))?;
            self.check_default_rows(&parent, &b, None)?;
            t.partbound = Some(b);
        }
        if let Some(spec) = &s.partspec {
            // The key may use the table's own row type, which exists by then.
            if t.rowtype == 0 {
                (t.rowtype, t.rowarray) = self.cat.alloc_rowtype();
            }
            self.cat.put_table(t.clone());
            t.partkey = Some(self.partition_spec(&t, spec)?);
        }
        self.seq_oids.clear();
        self.cat.put_table(t.clone());
        self.cat.set_rel_tablespace(t.oid, spc);
        for sq in seqs {
            self.cat.put_sequence(sq);
        }
        // Checks, then not-nulls (a primary key's columns last), then the rest as written.
        let (mut checks, mut not_nulls, mut rest) = (Vec::new(), Vec::new(), Vec::new());
        for p in pending {
            match p {
                Pending::Check { .. } => checks.push(p),
                Pending::NotNull { .. } => not_nulls.push(p),
                _ => rest.push(p),
            }
        }
        // (A partitioned table's CHECK NO INHERIT, a LIKE's too, is refused before its NOT
        // NULLs are looked at.)
        let no_inherit_check = |p: &Pending| matches!(p, Pending::Check { no_inherit: true, .. });
        if t.partkey.is_some()
            && (checks.iter().any(no_inherit_check)
                || rest.iter().any(|p| {
                    matches!(p, Pending::Like { checks, constraints: true, .. }
                        if checks.iter().any(no_inherit_check))
                }))
        {
            return Err(Error::new(
                code::INVALID_TABLE_DEFINITION,
                format!(
                    "cannot add NO INHERIT constraint to partitioned table \"{}\"",
                    t.name
                ),
            ));
        }
        // transformIndexConstraints: the primary key's index comes first of the indexes the
        // constraints make (its oid is the lowest).
        if let Some(pk) = rest
            .iter()
            .position(|p| matches!(p, Pending::Index { primary: true, .. }))
            && let Some(first) = rest
                .iter()
                .position(|p| matches!(p, Pending::Index { .. } | Pending::Exclusion(_)))
            && first < pk
        {
            let p = rest.remove(pk);
            rest.insert(first, p);
        }
        // transformIndexConstraints: a key with the columns and properties of an earlier one
        // (the primary key first) is redundant and goes; its name, if the earlier has none,
        // passes to it.
        let mut kept: Vec<Pending> = Vec::with_capacity(rest.len());
        for p in rest {
            if let Pending::Index { primary: false, name, cols, include, nulls_not_distinct, deferrable, initially_deferred, .. } = &p
                && let Some(Pending::Index { name: prior_name, .. }) = kept.iter_mut().find(|k| {
                    matches!(k, Pending::Index { cols: c, include: i, nulls_not_distinct: n, deferrable: d, initially_deferred: id, .. }
                        if c == cols && i == include && n == nulls_not_distinct && d == deferrable && id == initially_deferred)
                })
            {
                if prior_name.is_none() {
                    *prior_name = name.clone();
                }
                continue;
            }
            kept.push(p);
        }
        let mut rest = kept;
        let not_nulls = merge_not_nulls(not_nulls, &t)?;
        let mut not_nulls = not_nulls;
        for p in &rest {
            if let Pending::Index {
                primary: true,
                cols,
                ..
            } = p
            {
                for &c in cols {
                    // A primary key's column can't have a NO INHERIT not-null.
                    if let Some(Pending::NotNull { table_level, .. }) = not_nulls.iter().find(
                        |n| matches!(n, Pending::NotNull { col, no_inherit: true, .. } if *col == c),
                    ) {
                        return Err(no_inherit_conflict(*table_level, &t.columns[c].name));
                    }
                    let declared = not_nulls
                        .iter()
                        .any(|n| matches!(n, Pending::NotNull { col, .. } if *col == c));
                    // (An inherited one becomes local too.)
                    if !declared {
                        not_nulls.push(Pending::NotNull {
                            col: c,
                            name: None,
                            no_inherit: false,
                            not_valid: false,
                            table_level: false,
                        });
                    }
                }
            }
        }
        // In DefineRelation's order: a partition's copies of its parent's indexes, triggers
        // and foreign keys, the checks, then the not-nulls (the table's own, then inherited
        // ones not merged into those).
        if t.partbound.is_some()
            && let Some(parent) = t
                .inherits
                .first()
                .and_then(|p| self.cat.tables.get(p))
                .cloned()
        {
            t = self.clone_indexes(&parent, t, false)?;
            self.clone_triggers(&parent, &t)?;
            self.partition_fks(&parent, &mut t, false)?;
        }
        let t = self.apply_pending(t, checks, false)?;
        let mut t = self.apply_pending(t, not_nulls, false)?;
        // Inherited not-nulls not merged into the table's own, in order: one whose name
        // is taken by then (the table's own, or another parent's) gets a name of its own.
        for i in 0..t.constraints.len() {
            if t.constraints[i].oid != 0 {
                continue;
            }
            let taken = t.constraints.iter().enumerate().any(|(j, k)| {
                j != i && k.oid != 0 && k.name == t.constraints[i].name
            });
            if taken && let ConstraintKind::NotNull { column } = t.constraints[i].kind {
                let col = t.columns[column].name.clone();
                t.constraints[i].name = self.constraint_name(&t, &[col.as_str()], "not_null");
            }
            t.constraints[i].oid = self.cat.alloc_oid();
        }
        // The TOAST table comes before the indexes (ProcessUtilitySlow makes it right after
        // DefineRelation), then the LIKE clauses' copies, then the foreign keys.
        self.cat.add_toast(&mut t);
        rest.sort_by_key(|p| match p {
            Pending::Like { .. } => 1,
            Pending::Fk(_) => 2,
            _ => 0,
        });
        let mut t = self.apply_pending(t, rest, false)?;
        for c in t.columns.iter_mut().filter(|c| c.def_oid == LIKE_DEF) {
            c.def_oid = self.cat.alloc_oid();
        }
        // (Each of its constraints' indexes is built by a scan of the new, empty table:
        // index_build's, which seq_scan counts.)
        if t.partkey.is_none() && t.foreign.is_none() {
            for _ in t.indexes.iter().chain(&t.pkey_index) {
                crate::exec::pgstat::count_seqscan(self.ctx, t.oid);
            }
        }
        // (The table, its TOAST table and index, then its constraints' indexes.)
        self.lock_new_relation(t.oid)?;
        if t.toast != 0 {
            self.lock_new_relation(t.toast)?;
            self.lock_new_relation(t.toast + 1)?;
        }
        for &ix in t.indexes.iter().chain(&t.pkey_index) {
            self.lock_new_relation(ix)?;
        }
        self.cat.put_table(t);
        self.save()?;
        Ok("CREATE TABLE".into())
    }

    /// Have the ALTER TABLE rewrite table `oid` at its end, for `reason` (AT_REWRITE_*:
    /// 1 persistence, 2 a default's values, 4 a column's values, 8 access method).
    pub(super) fn rewrite_later(&mut self, oid: u32, reason: i32) {
        if !self.rewrites.contains(&oid) {
            self.rewrites.push(oid);
        }
        match self.rewrite_why.iter_mut().find(|w| w.0 == oid) {
            Some(w) => w.1 |= reason,
            None => self.rewrite_why.push((oid, reason)),
        }
    }

    /// table_rewrite event triggers, before table `oid` is rewritten (after ATRewriteTables'
    /// check of a user catalog table).
    pub(super) fn fire_table_rewrite(&mut self, oid: u32) -> Result<()> {
        if let Some(t) = self.cat.tables.get(&oid)
            && t.options.iter().any(|o| {
                o.split_once('=').is_some_and(|(k, v)| {
                    k == "user_catalog_table" && crate::types::text::parse_bool(v.trim_matches('\'')).unwrap_or(false)
                })
            })
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot rewrite table \"{}\" used as a catalog table", t.name),
            ));
        }
        let reason = self
            .rewrite_why
            .iter()
            .find(|w| w.0 == oid)
            .map_or(0, |w| w.1);
        self.rewrite_why.retain(|w| w.0 != oid);
        if !self.cat.event_triggers.values().any(|e| e.event == "table_rewrite") {
            return Ok(());
        }
        // The triggers see the catalog as the command left it so far.
        self.save()?;
        super::event_trigger::table_rewrite(self.ctx, oid, reason)
    }

    /// Add a column from its definition (CREATE TABLE / ALTER TABLE ADD COLUMN).
    pub(super) fn column_def(
        &mut self,
        t: &mut Table,
        cd: &pb::ColumnDef,
        pending: &mut Vec<Pending>,
        seqs: &mut Vec<Sequence>,
    ) -> Result<()> {
        let colname = crate::catalog::truncate_ident(&cd.colname);
        system_name(&colname)?;
        if t.column_index(&colname).is_some() {
            return Err(Error::new(
                code::DUPLICATE_COLUMN,
                format!("column \"{colname}\" specified more than once"),
            ));
        }
        let serial = cd.type_name.as_ref().and_then(serial_type);
        let (ty, domain) = match (&serial, cd.type_name.as_ref()) {
            (Some(ty), _) => (ty.clone(), None),
            (None, Some(tn)) => resolve_type_name(&self.cat, self.search_path(), tn)?,
            // A typed table's column: the type's attribute.
            (None, None) => {
                let field = self.cat.composites.get(&t.of_type).and_then(|c| {
                    c.fields
                        .iter()
                        .find(|(n, _)| *n == colname)
                        .map(|f| f.1.clone())
                });
                (
                    field.ok_or_else(|| crate::error::internal("column without type"))?,
                    None,
                )
            }
        };
        if matches!(ty, DataType::Unknown | DataType::Record | DataType::Void)
            || ty.is_polymorphic()
        {
            return Err(Error::new(
                code::INVALID_TABLE_DEFINITION,
                format!("column \"{colname}\" has pseudo-type {}", ty.display()),
            ));
        }
        check_not_self_member(t, &ty)?;
        let idx = t.columns.len();
        let mut col = Column::new(colname.clone(), ty.clone());
        col.domain = domain;
        col.ndims = Some(if serial.is_some() {
            0
        } else {
            cd.type_name
                .as_ref()
                .map_or(0, |tn| tn.array_bounds.len() as i16)
        });
        if !cd.storage_name.is_empty() {
            col.storage = storage_kind(&cd.storage_name, &ty)?;
        }
        if !cd.compression.is_empty() {
            // (GetAttributeCompression: "default" before the type is looked at.)
            if cd.compression != "default" && ty.typlen() != -1 {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!(
                        "column data type {} does not support compression",
                        ty.sql_name()
                    ),
                ));
            }
            col.compression = compression_method(&cd.compression)?;
        }
        if let Some(c) = self.column_collation(cd, &ty, col.domain)? {
            col.collation = Some(c);
        }
        if serial.is_some() {
            let seq = self.owned_sequence(t, &colname, idx, &ty, &[])?;
            col.default = Some(self.serial_default(&seq, &ty, &colname)?);
            col.seq = Some(seq.oid);
            col.not_null = true;
            pending.push(Pending::NotNull {
                col: idx,
                name: None,
                no_inherit: false,
                not_valid: false,
                table_level: false,
            });
            seqs.push(seq);
        }
        let mut saw_null = false;
        let mut gen_raw = None;
        let constraints = transform_constraint_attrs(&cd.constraints)?;
        let (mut saw_default, mut saw_identity, mut last_loc) = (false, false, -1);
        for c in &constraints {
            last_loc = c.location;
            use pb::ConstrType as C;
            let conname = if c.conname.is_empty() {
                None
            } else {
                Some(c.conname.clone())
            };
            match C::try_from(c.contype).unwrap_or(C::Undefined) {
                C::ConstrNull => {
                    if col.not_null {
                        return Err(with_pos(conflicting_null(&colname, &t.name), c.location));
                    }
                    saw_null = true;
                }
                C::ConstrNotnull => {
                    if saw_null {
                        return Err(with_pos(conflicting_null(&colname, &t.name), c.location));
                    }
                    col.not_null = true;
                    pending.push(Pending::NotNull {
                        col: idx,
                        name: conname,
                        no_inherit: c.is_no_inherit,
                        not_valid: false,
                        table_level: false,
                    });
                }
                C::ConstrDefault => {
                    if saw_default || col.default.is_some() && serial.is_some() {
                        let msg = format!(
                            "multiple default values specified for column \"{colname}\" of table \"{}\"",
                            t.name
                        );
                        // (Serial's own default comes last, without a place in the statement.)
                        return Err(with_pos(Error::new(code::SYNTAX_ERROR, msg), if saw_default { c.location } else { -1 }));
                    }
                    let e = c.raw_expr.as_deref().unwrap();
                    let deferred = match &mut self.defer_defaults {
                        Some(v) => {
                            v.push((colname.clone(), e.clone(), ty.clone()));
                            true
                        }
                        // (ADD COLUMN: without the statement's text, so without a position.)
                        None => {
                            self.check_default(e, &ty, col.domain, &colname).map_err(|e| e.without_position())?;
                            false
                        }
                    };
                    // (AddRelationNewConstraints: a NULL constant isn't stored, as the
                    // column's default is NULL anyway; over a domain it is a CoerceToDomain.)
                    if col.domain.is_none() && self.is_null_default(e, &ty) {
                        saw_default = true;
                        continue;
                    }
                    col.default = Some(if deferred {
                        crate::catalog::Def::default()
                    } else {
                        self.store_column_default(e, &ty, col.domain, &colname)?
                    });
                    saw_default = true;
                }
                C::ConstrIdentity => {
                    if t.of_type != 0 {
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            "identity columns are not supported on typed tables",
                        ));
                    }
                    if saw_identity {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                format!(
                                    "multiple identity specifications for column \"{colname}\" of table \"{}\"",
                                    t.name
                                ),
                            ),
                            c.location,
                        ));
                    }
                    saw_identity = true;
                    // Identity columns are NOT NULL: an explicit NULL conflicts.
                    if saw_null {
                        return Err(with_pos(conflicting_null(&colname, &t.name), c.location));
                    }
                    if !matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8) {
                        return Err(Error::new(
                            code::INVALID_PARAMETER_VALUE,
                            "identity column type must be smallint, integer, or bigint",
                        ));
                    }
                    col.identity = Some(if c.generated_when == "a" {
                        Identity::Always
                    } else {
                        Identity::ByDefault
                    });
                    let seq = self.owned_sequence(t, &colname, idx, &ty, &c.options)?;
                    col.seq = Some(seq.oid);
                    col.not_null = true;
                    pending.push(Pending::NotNull {
                        col: idx,
                        name: None,
                        no_inherit: false,
                        not_valid: false,
                        table_level: false,
                    });
                    seqs.push(seq);
                }
                C::ConstrGenerated => {
                    if t.of_type != 0 {
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            "generated columns are not supported on typed tables",
                        ));
                    }
                    if col.generated.is_some() {
                        return Err(with_pos(
                            Error::new(
                                code::SYNTAX_ERROR,
                                format!(
                                    "multiple generation clauses specified for column \"{colname}\" of table \"{}\"",
                                    t.name
                                ),
                            ),
                            c.location,
                        ));
                    }
                    let e = c.raw_expr.as_deref().unwrap();
                    col.generated = Some(crate::catalog::Def::default());
                    col.virtual_gen = c.generated_kind != "s";
                    gen_raw = Some(e);
                }
                C::ConstrCheck => pending.push(Pending::Check {
                    name: conname,
                    expr: CheckExpr::written(c),
                    col: Some(idx),
                    not_valid: c.skip_validation || !c.is_enforced,
                    no_inherit: c.is_no_inherit,
                    enforced: c.is_enforced,
                }),
                C::ConstrPrimary | C::ConstrUnique => {
                    let include = self.column_list(t, &c.including, Some((&colname, idx)))?;
                    pending.push(Pending::Index {
                        primary: C::try_from(c.contype) == Ok(C::ConstrPrimary),
                        name: if c.indexname.is_empty() {
                            conname
                        } else {
                            Some(c.indexname.clone())
                        },
                        cols: vec![idx],
                        include,
                        nulls_not_distinct: c.nulls_not_distinct,
                        loc: c.location,
                        deferrable: c.deferrable,
                        initially_deferred: c.initdeferred,
                        options: super::objects::index_options(&self.cat, "btree", &c.options)?,
                        space: c.indexspace.clone(),
                    });
                }
                C::ConstrForeign => {
                    pending.push(Pending::Fk(Box::new(self.fk_pending(c, vec![idx])?)))
                }
                C::ConstrExclusion => {
                    return Err(crate::error::unsupported("exclusion constraints"));
                }
                _ => {}
            }
        }
        // transformColumnDefinition: a serial's default comes after the column's own
        // constraints (with no position).
        if saw_identity && (saw_default || serial.is_some()) {
            let loc = if serial.is_some() { -1 } else { last_loc };
            return Err(with_pos(
                Error::new(
                    code::SYNTAX_ERROR,
                    format!(
                        "both default and identity specified for column \"{colname}\" of table \"{}\"",
                        t.name
                    ),
                ),
                loc,
            ));
        }
        if col.generated.is_some() && (saw_default || serial.is_some()) {
            let loc = if serial.is_some() { -1 } else { last_loc };
            return Err(with_pos(
                Error::new(
                    code::SYNTAX_ERROR,
                    format!(
                        "both default and generation expression specified for column \"{colname}\" of table \"{}\"",
                        t.name
                    ),
                ),
                loc,
            ));
        }
        if col.generated.is_some() && saw_identity {
            return Err(with_pos(
                Error::new(
                    code::SYNTAX_ERROR,
                    format!(
                        "both identity and generation expression specified for column \"{colname}\" of table \"{}\"",
                        t.name
                    ),
                ),
                last_loc,
            ));
        }
        if col.virtual_gen {
            // (A type with a domain inside, a range over one say, counts.)
            let in_domain = |ty: &DataType| {
                fn go(t: &DataType, cat: &crate::catalog::Catalog, depth: usize) -> bool {
                    depth < 16
                        && match t {
                            DataType::Array(e) => go(e, cat, depth + 1),
                            DataType::Range(rt) | DataType::Multirange(rt) => {
                                rt.subtype_domain.is_some() || go(&rt.subtype, cat, depth + 1)
                            }
                            DataType::Row(rt) if rt.oid != 0 => {
                                cat.composite_domains.get(&rt.oid).is_some_and(|m| !m.is_empty())
                                    || rt.fields.iter().any(|(_, f)| go(f, cat, depth + 1))
                            }
                            _ => false,
                        }
                }
                go(ty, &self.cat, 0)
            };
            if col.domain.is_some() || in_domain(&ty) {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!("virtual generated column \"{colname}\" cannot have a domain type"),
                ));
            }
            if ty.oid() >= crate::catalog::FIRST_USER_OID {
                return Err(Error::new(code::FEATURE_NOT_SUPPORTED, format!("virtual generated column \"{colname}\" cannot have a user-defined type"))
                    .detail("Virtual generated columns that make use of user-defined types are not yet supported."));
            }
        }
        t.columns.push(col);
        // Generated expressions may reference any column (but not other generated ones):
        // CREATE TABLE checks them once all are there.
        if let Some(e) = gen_raw {
            match &mut self.defer_generated {
                Some(v) => v.push((t.columns[idx].name.clone(), e.clone())),
                // (ALTER TABLE ADD COLUMN cooks it without the statement's text.)
                None => {
                    self.check_generated(t, idx, e, false)?;
                    t.columns[idx].generated = Some(self.store_generated(t, idx, e)?);
                }
            }
        }
        Ok(())
    }

    /// Whether default `e` of a column of type `ty` cooks to a bare NULL constant (`NULL`,
    /// `NULL::<the column's type>`), which Postgres doesn't store (AddRelationNewConstraints).
    /// A column with a type modifier (`varchar(254)`, `numeric(5,2)`) gets its length
    /// coercion over the NULL, no bare constant: stored, shown as `NULL::character varying`
    /// (Metabase's Liquibase changelog has such defaults).
    pub(super) fn is_null_default(&self, e: &pb::Node, ty: &DataType) -> bool {
        if ty.catalog_typmod() >= 0 {
            return false;
        }
        match inner(e) {
            Some(NodeEnum::AConst(c)) => c.isnull,
            Some(NodeEnum::TypeCast(tc)) => {
                tc.arg.as_deref().is_some_and(|a| matches!(inner(a), Some(NodeEnum::AConst(c)) if c.isnull))
                    && tc.type_name.as_ref().is_some_and(|tn| {
                        matches!(
                            crate::sql::binder::resolve_type_name(&self.cat, self.search_path(), tn),
                            Ok((t, None)) if t.same_base(ty)
                        )
                    })
            }
            _ => false,
        }
    }

    pub(super) fn check_default(&self, e: &pb::Node, ty: &DataType, domain: Option<u32>, colname: &str) -> Result<()> {
        // Over the catalog as the statement has it so far: names (regclass input) of a
        // relation being created resolve.
        let cat = Arc::new(self.cat.clone());
        let nctx = self.names_over(self.ctx, &cat);
        let mut b = crate::sql::binder::Binder::new(&nctx, self.params.clone());
        (b.cat, b.no_params) = (cat, self.no_params());
        // cookDefault doesn't simplify the expression: what fails folding fails when used.
        b.unplanned = true;
        let ex = b.bind_scalar(e, Clause::Default).map_err(default_error)?;
        b.coerce_default(ex, ty, domain, colname)?;
        Ok(())
    }

    /// `Ddl::store_at` of a column's default (of a domain type: `domain`).
    fn store_column_default(&self, e: &pb::Node, ty: &DataType, domain: Option<u32>, colname: &str) -> Result<crate::catalog::Def> {
        let place = Place::Default(ty, colname);
        match null_default_text(e, ty).filter(|_| domain.is_none()) {
            Some(null) => self.store_at(place, Written::Printed(null)),
            None => self.store_at(place, e),
        }
    }

    /// Check a generation expression the statement wrote. Its errors point into the statement
    /// (`at_stmt`) or carry no position, as for ALTER COLUMN SET EXPRESSION in Postgres.
    fn check_generated(&self, t: &Table, idx: usize, n: &pb::Node, at_stmt: bool) -> Result<()> {
        // System columns (but tableoid) and whole-row references can't be used
        // (cookDefault's checks on the transformed expression).
        if let Some(ne) = n.node.as_ref() {
            for (node, _, _, _) in ne.nodes() {
                let pg_query::NodeRef::ColumnRef(c) = node else {
                    continue;
                };
                let last = c.fields.last().and_then(inner);
                let name = match last {
                    Some(NodeEnum::String(s)) => Some(s.sval.as_str()),
                    _ => None,
                };
                let star = matches!(last, Some(NodeEnum::AStar(_)));
                let at = if at_stmt { c.location } else { -1 };
                let whole = star || (c.fields.len() == 1 && name.is_some_and(|n| n == t.name && t.column_index(n).is_none()));
                if whole {
                    return Err(with_pos(
                        Error::new(
                            code::INVALID_OBJECT_DEFINITION,
                            "cannot use whole-row variable in column generation expression",
                        )
                        .detail("This would cause the generated column to depend on its own value."),
                        at,
                    ));
                }
                if let Some(n) = name
                    && matches!(n, "ctid" | "xmin" | "cmin" | "xmax" | "cmax")
                    && t.column_index(n).is_none()
                {
                    return Err(with_pos(
                        Error::new(
                            code::INVALID_COLUMN_REFERENCE,
                            format!("cannot use system column \"{n}\" in column generation expression"),
                        ),
                        at,
                    ));
                }
            }
        }
        // Cooked once the relation exists: names (regclass input) resolve through it.
        let cat = Arc::new(self.cat.clone());
        let nctx = self.names_over(self.ctx, &cat);
        let mut b = crate::sql::binder::Binder::new(&nctx, self.params.clone());
        (b.cat, b.no_params) = (cat, self.no_params());
        let ta = Arc::new(t.clone());
        let e = b.bind_over_table(&ta, n, Clause::Generated).map_err(|e| {
            if at_stmt { e } else { e.without_position() }
        })?;
        for c in e.columns() {
            if t.columns[c].generated.is_some() {
                return Err(Error::new(
                    code::INVALID_OBJECT_DEFINITION,
                    "cannot use generated column \"".to_string()
                        + &t.columns[c].name
                        + "\" in column generation expression",
                )
                .detail("A generated column cannot reference another generated column."));
            }
        }
        if !e.is_immutable_after_planning() {
            return Err(Error::new(
                code::INVALID_OBJECT_DEFINITION,
                "generation expression is not immutable",
            ));
        }
        let col = &t.columns[idx];
        // Virtual columns are computed with the reader's privileges: no user-defined code.
        if col.virtual_gen
            && let Some(loc) = b.user_fn_loc
        {
            let err = Error::new(code::FEATURE_NOT_SUPPORTED, "generation expression uses user-defined function")
                .detail("Virtual generated columns that make use of user-defined functions are not yet supported.");
            return Err(if at_stmt {
                ast::with_pos(err, loc)
            } else {
                err
            });
        }
        // (A column of a domain type reads as the domain: a user-defined type.)
        let domain_col = e.columns().iter().any(|&i| t.columns.get(i).is_some_and(|c| c.domain.is_some()));
        if col.virtual_gen && (uses_user_type(&e) || domain_col) {
            let err = Error::new(code::FEATURE_NOT_SUPPORTED, "generation expression uses user-defined type")
                .detail("Virtual generated columns that make use of user-defined types are not yet supported.");
            return Err(if at_stmt {
                ast::with_pos(err, ast::location(n))
            } else {
                err
            });
        }
        b.coerce_default(e, &col.ty, col.domain, &col.name)?;
        Ok(())
    }

    /// ChooseRelationName for a constraint's index: a name no relation and no constraint in
    /// the schema has (the table's own constraints included).
    fn choose_constraint_index_name(&self, t: &Table, base: &crate::catalog::ObjectName) -> String {
        // (`choose_rel_name`: those other transactions gave meanwhile too.)
        base.choose(|n| self.cat.name_taken(t.schema, n) || self.constraint_named(t.schema, Some(t), n) || self.name_elsewhere(t.schema, n))
    }

    /// The sequence behind a serial or identity column.
    fn owned_sequence(
        &mut self,
        t: &Table,
        col: &str,
        idx: usize,
        ty: &DataType,
        opts: &[pb::Node],
    ) -> Result<Sequence> {
        let base = Catalog::object_name(&t.name, &[col], "seq");
        let mut name = self.choose_rel_name(t.schema, &base);
        let oid = match self.seq_oids.pop_front() {
            Some(o) => o,
            None => self.cat.alloc_oid(),
        };
        let mut sq = Sequence {
            oid,
            schema: t.schema,
            name: String::new(),
            owner: t.owner,
            ty: ty.clone(),
            start: 1,
            increment: 1,
            min: 1,
            max: type_max(ty),
            cache: 1,
            cycle: false,
            owned_by: Some((t.oid, idx)),
            unlogged: None,
        };
        let mut logged: Option<&pb::DefElem> = None;
        for d in def_elems(opts) {
            if d.defname == "sequence_name"
                && let Some(NodeEnum::List(l)) = d.arg.as_deref().and_then(inner)
            {
                name = names(&l.items).last().cloned().unwrap_or(name);
            }
            // generateSerialExtraStmts: LOGGED / UNLOGGED (pg_dump's, for a sequence whose
            // persistence isn't its table's) is the sequence's own persistence.
            if d.defname == "logged" || d.defname == "unlogged" {
                if logged.is_some() {
                    return Err(crate::sql::binder::ast::with_pos(
                        Error::new(code::SYNTAX_ERROR, "conflicting or redundant options"),
                        d.location,
                    ));
                }
                logged = Some(d);
            }
        }
        if let Some(d) = logged {
            let unlogged = d.defname == "unlogged";
            sq.unlogged = (unlogged != t.unlogged).then_some(unlogged);
        }
        let opts: Vec<pb::Node> = opts
            .iter()
            .filter(|o| {
                !matches!(inner(o), Some(NodeEnum::DefElem(d)) if d.defname == "logged" || d.defname == "unlogged")
            })
            .cloned()
            .collect();
        self.apply_seq_options(&mut sq, &opts, true)?;
        // generateSerialExtraStmts's DEBUG1 (CREATE TABLE's, while the table isn't in the
        // catalog yet; else ALTER TABLE's).
        let stmt = if self.cat.tables.contains_key(&t.oid) {
            "ALTER TABLE"
        } else {
            "CREATE TABLE"
        };
        let mut e = crate::session::notice(format!(
            "{stmt} will create implicit sequence \"{name}\" for serial column \"{}.{col}\"",
            t.name
        ));
        e.severity = crate::error::Severity::Debug;
        self.ctx.notice(e);
        sq.name = name;
        Ok(sq)
    }

    /// Column names → positions.
    pub(super) fn column_list(
        &self,
        t: &Table,
        list: &[pb::Node],
        extra: Option<(&str, usize)>,
    ) -> Result<Vec<usize>> {
        let mut out = Vec::new();
        for n in names(list) {
            let i = match (t.column_index(&n), extra) {
                (Some(i), _) => i,
                (None, Some((e, i))) if e == n => i,
                _ => {
                    return Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{n}\" named in key does not exist"),
                    ));
                }
            };
            if out.contains(&i) {
                return Err(Error::new(
                    code::DUPLICATE_COLUMN,
                    format!("column \"{n}\" appears twice in primary key constraint"),
                ));
            }
            out.push(i);
        }
        Ok(out)
    }

    fn fk_pending(&self, c: &pb::Constraint, cols: Vec<usize>) -> Result<PendingFk> {
        Ok(PendingFk {
            name: if c.conname.is_empty() {
                None
            } else {
                Some(c.conname.clone())
            },
            cols,
            ref_rv: c
                .pktable
                .clone()
                .ok_or_else(|| crate::error::internal("FK without table"))?,
            ref_cols: names(&c.pk_attrs),
            on_delete: fk_action(&c.fk_del_action),
            on_update: fk_action(&c.fk_upd_action),
            match_full: c.fk_matchtype == "f",
            deferrable: c.deferrable,
            initially_deferred: c.initdeferred,
            not_valid: c.skip_validation || !c.is_enforced,
            enforced: c.is_enforced,
            period: c.fk_with_period,
            pk_period: c.pk_with_period,
            del_set_cols: names(&c.fk_del_set_cols),
        })
    }

    /// PRIMARY KEY / UNIQUE (cols, period WITHOUT OVERLAPS) (transformIndexConstraint): a
    /// GiST exclusion constraint, `=` on each column and `&&` on the range or multirange
    /// last one.
    fn without_overlaps_pending(
        &self,
        t: &Table,
        c: &pb::Constraint,
        name: Option<String>,
    ) -> Result<PendingExclusion> {
        let primary = c.contype == pb::ConstrType::ConstrPrimary as i32;
        let keys = names(&c.keys);
        let mut cols: Vec<usize> = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            let Some(ci) = t.column_index(k) else {
                return Err(with_pos(
                    Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{k}\" named in key does not exist"),
                    ),
                    c.location,
                ));
            };
            if cols.contains(&ci) {
                let what = if primary { "primary key" } else { "unique" };
                return Err(with_pos(
                    Error::new(
                        code::DUPLICATE_COLUMN,
                        format!("column \"{k}\" appears twice in {what} constraint"),
                    ),
                    c.location,
                ));
            }
            if i + 1 == keys.len()
                && !matches!(t.columns[ci].ty, DataType::Range(_) | DataType::Multirange(_))
            {
                return Err(with_pos(
                    Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "column \"{k}\" in WITHOUT OVERLAPS is not a range or multirange type"
                        ),
                    ),
                    c.location,
                ));
            }
            cols.push(ci);
        }
        if keys.len() < 2 {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "constraint using WITHOUT OVERLAPS needs at least two columns",
            ));
        }
        let elems = keys
            .iter()
            .map(|k| pb::Node {
                node: Some(NodeEnum::IndexElem(Box::new(pb::IndexElem {
                    name: k.clone(),
                    ..Default::default()
                }))),
            })
            .collect();
        // (The operator classes': the built-in ones.)
        let builtin = |op: &str| vec!["pg_catalog".to_string(), op.to_string()];
        let mut ops = vec![builtin("="); keys.len() - 1];
        ops.push(builtin("&&"));
        Ok(PendingExclusion {
            name,
            method: "gist".into(),
            elems,
            ops,
            including: c.including.clone(),
            predicate: None,
            options: c.options.clone(),
            deferrable: c.deferrable,
            initially_deferred: c.initdeferred,
            period: Some(if primary { 'p' } else { 'u' }),
        })
    }

    /// A table-level constraint (or one from ALTER TABLE ADD CONSTRAINT).
    pub(super) fn table_constraint(
        &self,
        t: &Table,
        c: &pb::Constraint,
        _col: Option<usize>,
    ) -> Result<Option<Pending>> {
        use pb::ConstrType as C;
        let conname = if c.conname.is_empty() {
            None
        } else {
            Some(c.conname.clone())
        };
        Ok(Some(match C::try_from(c.contype).unwrap_or(C::Undefined) {
            C::ConstrCheck => Pending::Check {
                name: conname,
                expr: CheckExpr::written(c),
                col: None,
                not_valid: c.skip_validation || !c.is_enforced,
                no_inherit: c.is_no_inherit,
                enforced: c.is_enforced,
            },
            C::ConstrPrimary | C::ConstrUnique if c.without_overlaps => {
                Pending::Exclusion(Box::new(self.without_overlaps_pending(t, c, conname)?))
            }
            C::ConstrPrimary | C::ConstrUnique => {
                if !c.indexname.is_empty() && c.keys.is_empty() {
                    return Err(with_pos(
                        Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            "cannot use an existing index in CREATE TABLE",
                        ),
                        c.location,
                    ));
                }
                Pending::Index {
                    primary: C::try_from(c.contype) == Ok(C::ConstrPrimary),
                    name: conname,
                    cols: self.column_list(t, &c.keys, None)?,
                    include: self.column_list(t, &c.including, None)?,
                    nulls_not_distinct: c.nulls_not_distinct,
                    loc: c.location,
                    deferrable: c.deferrable,
                    initially_deferred: c.initdeferred,
                    options: super::objects::index_options(&self.cat, "btree", &c.options)?,
                    space: c.indexspace.clone(),
                }
            }
            C::ConstrExclusion => {
                let mut elems = Vec::new();
                let mut ops = Vec::new();
                for x in &c.exclusions {
                    let Some(NodeEnum::List(pair)) = inner(x) else {
                        continue;
                    };
                    let (Some(elem), Some(op)) = (pair.items.first(), pair.items.get(1)) else {
                        continue;
                    };
                    let Some(NodeEnum::List(op)) = inner(op) else {
                        continue;
                    };
                    elems.push(elem.clone());
                    let op = names(&op.items);
                    self.search_path().may_name(&self.cat, &op)?;
                    ops.push(op);
                }
                Pending::Exclusion(Box::new(PendingExclusion {
                    name: conname,
                    method: if c.access_method.is_empty() {
                        "btree".into()
                    } else {
                        c.access_method.clone()
                    },
                    elems,
                    ops,
                    including: c.including.clone(),
                    predicate: c.where_clause.as_deref().cloned(),
                    options: c.options.clone(),
                    deferrable: c.deferrable,
                    initially_deferred: c.initdeferred,
                    period: None,
                }))
            }
            C::ConstrForeign => {
                let cols = names(&c.fk_attrs)
                    .iter()
                    .map(|n| {
                        t.column_index(n).ok_or_else(|| fk_column_missing(n))
                    })
                    .collect::<Result<Vec<_>>>()?;
                Pending::Fk(Box::new(self.fk_pending(c, cols)?))
            }
            C::ConstrNotnull => {
                let n = names(&c.keys);
                let col = n.first().and_then(|n| t.column_index(n)).ok_or_else(|| {
                    Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{}\" of relation \"{}\" does not exist", n.first().map_or("", String::as_str), t.name),
                    )
                })?;
                Pending::NotNull {
                    col,
                    name: conname,
                    no_inherit: c.is_no_inherit,
                    not_valid: c.skip_validation,
                    table_level: true,
                }
            }
            _ => return Ok(None),
        }))
    }

    /// LIKE other_table [INCLUDING ...]
    fn like_clause(
        &mut self,
        t: &mut Table,
        l: &pb::TableLikeClause,
        pending: &mut Vec<Pending>,
        seqs: &mut Vec<Sequence>,
    ) -> Result<()> {
        let rv = l.relation.as_ref().unwrap();
        // (Errors opening the relation point at it.)
        let pos = |e: Error| crate::sql::binder::ast::with_pos(e, rv.location);
        let src = match self.lookup(rv).map_err(pos)? {
            Some(Relation::Table(s)) => {
                // transformTableLikeClause: SELECT on the relation.
                self.require_rel_priv(s.oid, crate::catalog::acl::SELECT, false)?;
                s
            }
            Some(Relation::View(v)) => {
                self.require_rel_priv(v.oid, crate::catalog::acl::SELECT, false)?;
                for (n, ty) in &v.columns {
                    t.columns.push(Column::new(n.clone(), ty.clone()));
                }
                return Ok(());
            }
            Some(r @ (Relation::Sequence(_) | Relation::Index(_))) => {
                let what = if matches!(r, Relation::Sequence(_)) {
                    "sequences"
                } else {
                    "indexes"
                };
                return Err(pos(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("relation \"{}\" is invalid in LIKE clause", rv.relname),
                )
                .detail(format!("This operation is not supported for {what}."))));
            }
            _ => {
                // A composite type's attributes.
                let schema = Self::rv_schema(rv);
                let comp = self.cat.composites.values().find(|c| {
                    c.name == rv.relname
                        && schema.is_none_or(|s| self.cat.schema_name(c.schema) == s)
                        && (schema.is_some()
                            || self.cat.effective_path(self.search_path()).contains(&c.schema))
                });
                if let Some(c) = comp.cloned() {
                    for (n, ty) in &c.fields {
                        t.columns.push(Column::new(n.clone(), ty.clone()));
                    }
                    return Ok(());
                }
                return Err(pos(crate::catalog::no_such_relation(schema, &rv.relname)));
            }
        };
        const DEFAULTS: u32 = 1 << 3;
        const GENERATED: u32 = 1 << 4;
        const IDENTITY: u32 = 1 << 5;
        const INDEXES: u32 = 1 << 6;
        const STATISTICS: u32 = 1 << 7;
        const CONSTRAINTS: u32 = 1 << 2;
        const COMPRESSION: u32 = 1 << 1;
        const COMMENTS: u32 = 1 << 0;
        const STORAGE: u32 = 1 << 8;
        const ALL: u32 = 0x7FFF_FFFF;
        let o = if l.options == ALL {
            u32::MAX
        } else {
            l.options
        };
        // A foreign table copies no indexes, identity, compression or storage.
        let o = if self.creating_foreign.is_some() || t.is_foreign() {
            o & !(INDEXES | IDENTITY | COMPRESSION | STORAGE)
        } else {
            o
        };
        let mut defaults = Vec::new();
        for (i, c) in src.live_columns() {
            if let Some(ei) = t.column_index(&c.name) {
                // A column inherited only merges with LIKE's, as with a local definition.
                let ex = &t.columns[ei];
                if ex.islocal || ex.inhcount == 0 {
                    return Err(Error::new(
                        code::DUPLICATE_COLUMN,
                        format!("column \"{}\" specified more than once", c.name),
                    ));
                }
                if ex.ty != c.ty {
                    return Err(Error::new(
                        code::DATATYPE_MISMATCH,
                        format!("column \"{}\" has a type conflict", c.name),
                    )
                    .detail(format!("{} versus {}", ex.ty.display(), c.ty.display())));
                }
                self.notice(format!(
                    "merging column \"{}\" with inherited definition",
                    c.name
                ));
                let ex = &mut t.columns[ei];
                ex.islocal = true;
                if o & STORAGE != 0 {
                    let storage = |x: &Column| {
                        x.storage
                            .unwrap_or_else(|| crate::catalog::system::typstorage(&x.ty))
                    };
                    if storage(ex) != storage(c) {
                        return Err(Error::new(
                            code::DATATYPE_MISMATCH,
                            format!("column \"{}\" has a storage parameter conflict", c.name),
                        )
                        .detail(format!(
                            "{} versus {}",
                            storage_name(storage(ex)),
                            storage_name(storage(c))
                        )));
                    }
                    ex.storage = c.storage;
                }
                if o & COMPRESSION != 0 {
                    ex.compression = c.compression;
                }
                if c.not_null {
                    let src_nn = src.constraints.iter().find(
                        |k| matches!(k.kind, ConstraintKind::NotNull { column } if column == i),
                    );
                    pending.push(Pending::NotNull {
                        col: ei,
                        name: src_nn.map(|k| k.name.clone()),
                        no_inherit: src_nn.is_some_and(|k| k.no_inherit),
                        not_valid: false,
                        table_level: false,
                    });
                }
                continue;
            }
            let mut nc = Column::new(c.name.clone(), c.ty.clone());
            nc.not_null = c.not_null;
            nc.domain = c.domain;
            nc.collation = c.collation.clone();
            if o & DEFAULTS != 0 {
                nc.default = c.default.clone();
            }
            if o & GENERATED != 0 {
                nc.generated = c.generated.clone();
                nc.virtual_gen = c.virtual_gen;
            }
            if o & IDENTITY != 0 && c.identity.is_some() {
                nc.identity = c.identity.clone();
                // A sequence of its own, with the original's parameters.
                let mut sq = self.owned_sequence(t, &c.name, t.columns.len(), &c.ty, &[])?;
                if let Some(old) = c.seq.and_then(|o| self.cat.sequences.get(&o)) {
                    // (sequence_options has no AS: it is a bigint one, whose bounds are the original's.)
                    sq.ty = DataType::Int8;
                    sq.start = old.start;
                    sq.increment = old.increment;
                    sq.min = old.min;
                    sq.max = old.max;
                    sq.cache = old.cache;
                    sq.cycle = old.cycle;
                }
                nc.seq = Some(sq.oid);
                seqs.push(sq);
            }
            if o & COMPRESSION != 0 {
                nc.compression = c.compression;
            }
            if o & STORAGE != 0 {
                nc.storage = c.storage;
            }

            let idx = t.columns.len();
            if nc.default.is_some() || nc.generated.is_some() {
                // Its attrdef comes after the TOAST table.
                nc.def_oid = LIKE_DEF;
                defaults.push(idx);
            }
            if nc.not_null {
                // The NOT NULL constraint keeps its name.
                let src_nn = src
                    .constraints
                    .iter()
                    .find(|k| matches!(k.kind, ConstraintKind::NotNull { column } if column == i));
                let (name, no_inherit) = (
                    src_nn.map(|k| k.name.clone()),
                    src_nn.is_some_and(|k| k.no_inherit),
                );
                pending.push(Pending::NotNull {
                    col: idx,
                    name,
                    no_inherit,
                    not_valid: false,
                    table_level: false,
                });
            }
            t.columns.push(nc);
        }
        let mut checks = Vec::new();
        if o & CONSTRAINTS != 0 {
            // The relcache's order: by name.
            let mut src_checks: Vec<_> = src
                .constraints
                .iter()
                .filter(|c| matches!(c.kind, ConstraintKind::Check { .. }))
                .collect();
            src_checks.sort_by(|a, b| a.name.cmp(&b.name));
            for c in src_checks {
                if let ConstraintKind::Check { expr, no_inherit } = &c.kind {
                    self.copyable_check(&src, &c.name, expr)?;
                    // (expandTableLikeClause makes them valid ones.)
                    let (not_valid, no_inherit, enforced) = (false, *no_inherit, c.enforced);
                    checks.push(Pending::Check {
                        name: Some(c.name.clone()),
                        expr: CheckExpr::Stored(expr.clone()),
                        col: None,
                        not_valid,
                        no_inherit,
                        enforced,
                    });
                }
            }
        }
        if o & (INDEXES | COMMENTS | STATISTICS) != 0 || !defaults.is_empty() || !checks.is_empty()
        {
            let statistics = o & STATISTICS != 0;
            pending.push(Pending::Like {
                src: src.clone(),
                defaults,
                checks,
                indexes: o & INDEXES != 0,
                comments: o & COMMENTS != 0,
                constraints: o & CONSTRAINTS != 0,
                statistics,
            });
        }
        Ok(())
    }

    /// Turn pending constraints into catalog entries. `existing`: the table may already have
    /// rows (ALTER TABLE), so new constraints are checked against them.
    pub(super) fn apply_pending(
        &mut self,
        mut t: Table,
        pending: Vec<Pending>,
        existing: bool,
    ) -> Result<Table> {
        let mut rewrite_for_pk = false;
        for p in pending {
            match p {
                Pending::NotNull {
                    col,
                    name,
                    no_inherit,
                    not_valid,
                    ..
                } => {
                    if no_inherit && t.partkey.is_some() {
                        return Err(Error::new(
                            code::INVALID_TABLE_DEFINITION,
                            "not-null constraints on partitioned tables cannot be NO INHERIT",
                        ));
                    }
                    t.columns[col].not_null = true;
                    let tname = t.name.clone();
                    let colname = t.columns[col].name.clone();
                    if let Some(c) = t.constraints.iter_mut().find(
                        |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == col),
                    ) {
                        // AdjustNotNullInheritance: an existing one is kept, if it agrees.
                        if existing && c.oid != 0 {
                            if c.no_inherit != no_inherit {
                                return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("cannot change NO INHERIT status of NOT NULL constraint \"{}\" on relation \"{tname}\"", c.name))
                                    .hint("You might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT."));
                            }
                            // SET NOT NULL validates an invalid one.
                            if !not_valid && !c.validated && name.is_none() {
                                c.validated = true;
                                c.islocal = true;
                                self.check_not_null(&t, col)?;
                                continue;
                            }
                            if !not_valid && !c.validated {
                                return Err(Error::new(
                                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                    format!("incompatible NOT VALID constraint \"{}\" on relation \"{tname}\"", c.name),
                                )
                                .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
                            }
                            if let Some(n) = &name
                                && *n != c.name
                            {
                                return Err(Error::new(
                                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                    format!("cannot create not-null constraint \"{n}\" on column \"{colname}\" of table \"{tname}\""),
                                )
                                .detail(format!(
                                    "A not-null constraint named \"{}\" already exists for this column.",
                                    c.name
                                )));
                            }
                            c.islocal = true;
                            continue;
                        }
                        if c.no_inherit && !no_inherit {
                            return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("cannot change NO INHERIT status of NOT NULL constraint \"{}\" on relation \"{tname}\"", c.name))
                                .hint("You might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT."));
                        }
                        // CREATE TABLE: an inherited one merged into the table's own is made
                        // with those, under the local name (AddRelationNotNullConstraints).
                        if c.oid == 0 {
                            if no_inherit {
                                return Err(Error::new(
                                    code::DATATYPE_MISMATCH,
                                    format!(
                                        "cannot define not-null constraint with NO INHERIT on column \"{}\"",
                                        t.columns[col].name
                                    ),
                                )
                                .detail("The column has an inherited not-null constraint."));
                            }
                            c.oid = self.cat.alloc_oid();
                            if !c.islocal {
                                c.name = String::new();
                            }
                        }
                        c.islocal = true;
                        if c.name.is_empty() {
                            let n = match name {
                                Some(n) if t.constraints.iter().any(|c| c.name == n && !unnamed(c)) => {
                                    return Err(Error::new(code::DUPLICATE_OBJECT, format!("constraint \"{n}\" for relation \"{tname}\" already exists")));
                                }
                                Some(n) => n,
                                None => {
                                    let colname = t.columns[col].name.clone();
                                    self.constraint_name(&t, &[colname.as_str()], "not_null")
                                }
                            };
                            if let Some(c) = t.constraints.iter_mut().find(|c| {
                                matches!(c.kind, ConstraintKind::NotNull { column } if column == col)
                            }) {
                                c.name = n;
                            }
                        }
                    } else {
                        if let Some(n) = &name
                            && !existing
                            && t.constraints.iter().any(|c| &c.name == n && matches!(c.kind, ConstraintKind::Check { .. }))
                        {
                            return Err(two_kinds_named(&t, n));
                        }
                        if let Some(n) = &name
                            && t.constraints.iter().any(|c| &c.name == n && !unnamed(c))
                        {
                            return Err(Error::new(
                                code::DUPLICATE_OBJECT,
                                format!("constraint \"{n}\" for relation \"{tname}\" already exists"),
                            ));
                        }
                        let name = match name {
                            Some(n) => n,
                            None => self.constraint_name(
                                &t,
                                &[t.columns[col].name.as_str()],
                                "not_null",
                            ),
                        };
                        let oid = self.cat.alloc_oid();
                        let mut c = Constraint::new(
                            oid,
                            name,
                            ConstraintKind::NotNull { column: col },
                            true,
                        );
                        c.no_inherit = no_inherit;
                        // NOT VALID: existing rows aren't checked (new ones are).
                        c.validated = !(existing && not_valid);
                        t.constraints.push(c);
                        if existing && not_valid {
                            continue;
                        }
                    }
                    if existing {
                        self.check_not_null(&t, col)?;
                    }
                }
                Pending::Check {
                    name,
                    expr: def,
                    col: _,
                    not_valid,
                    no_inherit,
                    enforced,
                } => {
                    if no_inherit && t.partkey.is_some() {
                        return Err(Error::new(
                            code::INVALID_TABLE_DEFINITION,
                            format!(
                                "cannot add NO INHERIT constraint to partitioned table \"{}\"",
                                t.name
                            ),
                        ));
                    }
                    // A local copy of an inherited check constraint merges into it
                    // (MergeWithExistingConstraint); CREATE TABLE ignores NOT VALID.
                    let initially_valid = enforced && (!not_valid || !existing);
                    let partition = t.partbound.is_some();
                    let tname = t.name.clone();
                    // (What doesn't bind fails below, after the name's own errors.)
                    let expr = match &def {
                        CheckExpr::Written(n) => {
                            let ta = Arc::new(t.clone());
                            self.store_at(Place::Check(&ta), &**n)
                        }
                        CheckExpr::Stored(s) => Ok(s.clone()),
                    };
                    let pos = expr.as_ref().ok().and_then(|expr| t.constraints.iter().position(|c| {
                        !c.islocal && name.as_deref() == Some(c.name.as_str()) && matches!(&c.kind, ConstraintKind::Check { expr: e, .. } if e.same_as(expr))
                    }));
                    if let Some(c) = pos.map(|i| &mut t.constraints[i]) {
                        let conflict = |what: &str| {
                            Error::new(
                                code::INVALID_OBJECT_DEFINITION,
                                format!(
                                    "constraint \"{}\" conflicts with {what} constraint on relation \"{tname}\"",
                                    c.name
                                ),
                            )
                        };
                        if matches!(c.kind, ConstraintKind::Check { no_inherit: true, .. }) {
                            return Err(conflict("non-inherited"));
                        }
                        if c.inhcount > 0 && no_inherit {
                            return Err(conflict("inherited"));
                        }
                        if initially_valid && c.enforced && !c.validated {
                            return Err(conflict("NOT VALID"));
                        }
                        if !enforced && c.enforced {
                            return Err(conflict("NOT ENFORCED"));
                        }
                        self.notice(format!("merging constraint \"{}\" with inherited definition", c.name));
                        // A partition's constraint is inherited once and never local.
                        c.islocal = !partition;
                        if no_inherit
                            && let ConstraintKind::Check { no_inherit: n, .. } = &mut c.kind
                        {
                            *n = true;
                        }
                        if enforced && !c.enforced {
                            c.enforced = true;
                            c.validated = true;
                        }
                        continue;
                    }
                    // Only CREATE TABLE's errors point into the statement (ALTER TABLE's
                    // carry no position).
                    if let CheckExpr::Written(n) = &def {
                        let r = self.bind_check_written(&t, n);
                        if existing { r.map_err(Error::without_position)? } else { r? };
                    }
                    let expr = expr?;
                    let name = match name {
                        Some(n) => {
                            // (AddRelationNewConstraints: two of the statement's own.)
                            if !existing && t.constraints.iter().any(|c| c.name == n && c.islocal && matches!(c.kind, ConstraintKind::Check { .. })) {
                                return Err(Error::new(code::DUPLICATE_OBJECT, format!("check constraint \"{n}\" already exists")));
                            }
                            if !existing && t.constraints.iter().any(|c| c.name == n && !unnamed(c) && matches!(c.kind, ConstraintKind::NotNull { .. })) {
                                return Err(two_kinds_named(&t, &n));
                            }
                            if t.constraints.iter().any(|c| c.name == n && !unnamed(c)) {
                                return Err(Error::new(
                                    code::DUPLICATE_OBJECT,
                                    format!(
                                        "constraint \"{n}\" for relation \"{}\" already exists",
                                        t.name
                                    ),
                                ));
                            }
                            n
                        }
                        None => {
                            let col = self.sole_column(&t, &expr);
                            let refs: Vec<&str> = col.iter().map(String::as_str).collect();
                            self.constraint_name(&t, &refs, "check")
                        }
                    };
                    // (Planned to look at the rows, no sooner: a function it calls may not be ready to run here.)
                    if existing && !not_valid && enforced {
                        self.validate_check(&t, &name, &expr)?;
                    }
                    let oid = self.cat.alloc_oid();
                    let mut c = Constraint::new(
                        oid,
                        name,
                        ConstraintKind::Check { expr, no_inherit },
                        initially_valid,
                    );
                    c.enforced = enforced;
                    t.constraints.push(c);
                }
                Pending::Exclusion(x) => {
                    self.require_schema_create(t.schema)?;
                    self.in_index_build(|d| d.exclusion_constraint(&mut t, *x, existing))?
                }
                Pending::Index {
                    primary,
                    name,
                    cols,
                    include,
                    nulls_not_distinct,
                    loc,
                    deferrable,
                    initially_deferred,
                    options,
                    space,
                } => {
                    // (DefineIndex asks, of a table there for long too.)
                    self.require_schema_create(t.schema)?;
                    if primary
                        && (t.pkey.is_some()
                            || t.constraints.iter().any(|c| c.period == Some('p')))
                    {
                        // (CREATE TABLE points at the clause; ALTER TABLE doesn't, nor
                        // a key a partition got from its parent: index_check_primary_key.)
                        let cloned = t.constraints.iter().any(|c| {
                            matches!(c.kind, ConstraintKind::PrimaryKey { .. }) && c.parent != 0
                        });
                        let existing = existing || cloned;
                        return Err(with_pos(
                            Error::new(
                                code::INVALID_TABLE_DEFINITION,
                                format!(
                                    "multiple primary keys for table \"{}\" are not allowed",
                                    t.name
                                ),
                            ),
                            if existing { -1 } else { loc },
                        ));
                    }
                    if cols
                        .iter()
                        .chain(&include)
                        .any(|&c| t.columns[c].virtual_gen)
                    {
                        let what = if primary {
                            "primary keys"
                        } else {
                            "unique constraints"
                        };
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            format!("{what} on virtual generated columns are not supported"),
                        ));
                    }
                    let compared: Vec<_> = cols.iter().map(|c| (*c, 0, None)).collect();
                    self.check_unique_partkey(
                        &t,
                        &compared,
                        if primary { "PRIMARY KEY" } else { "UNIQUE" },
                    )?;
                    if primary && existing {
                        self.children_not_null(&t, &cols)?;
                    }
                    // A primary key's columns need inheritable, valid not-null constraints.
                    if primary && existing {
                        // (A partitioned table's partitions too: they get the not-nulls.)
                        let mut rels: Vec<Arc<Table>> = vec![Arc::new(t.clone())];
                        if t.partkey.is_some() || self.only {
                            let under = if self.only { self.cat.children(t.oid).to_vec() } else { self.cat.inheritors(t.oid).split_off(1) };
                            rels.extend(
                                under
                                    .into_iter()
                                    .filter_map(|o| self.cat.tables.get(&o).cloned()),
                            );
                        }
                        for (&c, rel) in cols
                            .iter()
                            .flat_map(|c| rels.iter().map(move |r| (c, r)))
                        {
                            let Some(rc) = rel.column_index(&t.columns[c].name) else {
                                continue;
                            };
                            let Some(k) = rel.constraints.iter().find(|k| {
                                matches!(k.kind, ConstraintKind::NotNull { column } if column == rc)
                            }) else {
                                continue;
                            };
                            let (what, hint) = if k.no_inherit {
                                ("NO INHERIT", "You might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT.")
                            } else if !k.validated {
                                ("NOT VALID", "You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT.")
                            } else {
                                continue;
                            };
                            return Err(Error::new(
                                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                format!("cannot create primary key on column \"{}\"", t.columns[c].name),
                            )
                            .detail(format!(
                                "The constraint \"{}\" on column \"{}\" of table \"{}\", marked {what}, is incompatible with a primary key.",
                                k.name, t.columns[c].name, rel.name
                            ))
                            .hint(hint));
                        }
                    }
                    // (ChooseIndexColumnNames names INCLUDE columns too.)
                    let colnames = super::objects::unlike(cols.iter().chain(&include).map(|c| t.columns[*c].name.clone()));
                    let colnames: Vec<&str> = colnames.iter().map(String::as_str).collect();
                    let name = match name {
                        Some(n) => {
                            if self.cat.name_taken(t.schema, &n) {
                                return Err(Error::new(
                                    code::DUPLICATE_TABLE,
                                    format!("relation \"{n}\" already exists"),
                                ));
                            }
                            // (index_create: ConstraintNameIsUsed.)
                            if t.constraints.iter().any(|c| c.name == n) {
                                return Err(Error::new(
                                    code::DUPLICATE_OBJECT,
                                    format!("constraint \"{n}\" for relation \"{}\" already exists", t.name),
                                ));
                            }
                            n
                        }
                        None if primary => self.choose_constraint_index_name(
                            &t,
                            &Catalog::object_name(&t.name, &[], "pkey"),
                        ),
                        None => self.choose_constraint_index_name(
                            &t,
                            &Catalog::object_name(&t.name, &colnames, "key"),
                        ),
                    };
                    // A primary key's columns get their not-nulls first.
                    if primary {
                        for c in &cols {
                            if existing && !self.not_null_holds(&t, *c) {
                                self.check_not_null(&t, *c)?;
                            }
                            t.columns[*c].not_null = true;
                            if !t.constraints.iter().any(|k| matches!(k.kind, ConstraintKind::NotNull { column } if column == *c)) {
                                let nn = self.constraint_name(&t, &[t.columns[*c].name.as_str()], "not_null");
                                let o = self.cat.alloc_oid();
                                t.constraints.push(Constraint::new(o, nn, ConstraintKind::NotNull { column: *c }, true));
                            }
                        }
                    }
                    // Same columns as an existing unique constraint: Postgres still makes a new one.
                    let spc =
                        self.choose_tablespace(&space, t.partkey.is_some(), t.temporary, None)?;
                    let ix_oid = self.cat.alloc_oid();
                    self.cat.set_rel_tablespace(ix_oid, spc);
                    // A primary key is an index of its own: rows are stored under a
                    // hidden row id, in heap order (a deferrable key's values may clash
                    // until it is checked, too). Only `roll_pk_clustered` (or the legacy
                    // layout) keys rows by it.
                    let keyed = primary && pk_keys_rows(&t, deferrable)?;
                    if keyed && t.pk_clustered() && cols.iter().any(|c| self.cat.made_order(self.cat.default_opclass(403, &t.columns[*c].ty)).is_some()) {
                        return Err(pk_clustered_unusable(&t, "would have a primary key by an operator class of its own"));
                    }
                    let id = if keyed { 0 } else { t.new_index_id(ix_oid) };
                    let index = Index {
                        oid: ix_oid,
                        name: name.clone(),
                        table: t.oid,
                        id,
                        columns: cols
                            .iter()
                            .map(|c| IndexColumn {
                                key: IndexKey::Column(*c),
                                desc: false,
                                nulls_first: false,
                                // (A made default class, as it is now: the type's may be another one later.)
                                opclass: Some(self.cat.default_opclass(403, &t.columns[*c].ty)).filter(|c| self.cat.made_order(*c).is_some()).unwrap_or(0),
                                collation: None,
                                stattarget: None,
                                storage: None,
                                opclass_options: Vec::new(),
                            })
                            .collect(),
                        include,
                        unique: true,
                        primary,
                        nulls_not_distinct,
                        predicate: None,
                        method: "btree".into(),
                        // ALTER TABLE ONLY on a partitioned table with partitions: invalid
                        // until each partition's index is attached.
                        valid: !(self.only
                            && t.partkey.is_some()
                            && !self.cat.partitions(t.oid).is_empty()),
                        options,
                        parent: 0,
                        clustered: false,
                        replident: false,
                        not_ready: false,
                        dead: false,
                        check_xmin: 0,
                    };
                    for c in &cols {
                        if self.cat.default_opclass(403, &t.columns[*c].ty) == 0 {
                            return Err(Error::new(
                                code::UNDEFINED_OBJECT,
                                format!("data type {} has no default operator class for access method \"btree\"", self.cat.format_type(&t.columns[*c].ty, t.columns[*c].domain, self.search_path())),
                            )
                            .hint("You must specify an operator class for the index or define a default operator class for the data type."));
                        }
                    }
                    let con_oid = self.cat.alloc_con_oid(deferrable);
                    if primary {
                        t.pkey = Some(cols.clone());
                        t.pkey_index = Some(ix_oid);
                        t.pkey_unkeyed = !keyed;
                        let mut con = Constraint::new(
                            con_oid,
                            name,
                            ConstraintKind::PrimaryKey { index: ix_oid },
                            true,
                        );
                        (con.deferrable, con.initially_deferred) = (deferrable, initially_deferred);
                        t.constraints.push(con);
                        rewrite_for_pk = existing && keyed;
                    } else {
                        t.indexes.push(ix_oid);
                        let mut con = Constraint::new(
                            con_oid,
                            name,
                            ConstraintKind::Unique { index: ix_oid },
                            true,
                        );
                        (con.deferrable, con.initially_deferred) = (deferrable, initially_deferred);
                        t.constraints.push(con);
                    }
                    self.cat.put_table(t.clone());
                    self.cat.put_index(index.clone());
                    if existing && !keyed && t.partkey.is_none() {
                        self.build_index(&t, &index)?;
                        self.check_xmin_after_build(&t, index.oid, None)?;
                    }
                    // Partitions get theirs (not under ONLY).
                    for p in self.cat.partitions(t.oid) {
                        if self.only {
                            break;
                        }
                        let Some(part) = self.cat.tables.get(&p).cloned() else {
                            continue;
                        };
                        let part = self.clone_index(&t, &index, (*part).clone(), true)?;
                        self.cat.put_table(part);
                    }
                }
                Pending::Like {
                    src,
                    defaults,
                    checks,
                    indexes,
                    comments,
                    constraints,
                    statistics,
                } => {
                    for i in defaults {
                        if let Some(c) = t.columns.get_mut(i)
                            && c.def_oid == LIKE_DEF
                        {
                            c.def_oid = self.cat.alloc_oid();
                        }
                    }
                    t = self.apply_pending(t, checks, existing)?;
                    if indexes {
                        t = self.like_indexes(&src, t, comments)?;
                    }
                    if statistics {
                        self.like_statistics(&src, &t, comments);
                    }
                    if comments {
                        let mut copied = Vec::new();
                        // (The source's comments in pg_description's order: its columns',
                        // its constraints'.)
                        let mut theirs: Vec<(u64, u32, i32, String)> = (self.cat.comments_of(src.oid).iter())
                            .map(|(sub, tick, text)| (*tick, src.oid, *sub, text.clone()))
                            .collect();
                        for c in &src.constraints {
                            theirs.extend(
                                (self.cat.comments_of(c.oid).iter())
                                    .map(|(sub, tick, text)| (*tick, c.oid, *sub, text.clone())),
                            );
                        }
                        theirs.sort_by_key(|c| (c.0, c.1, c.2));
                        for (_, o, sub, text) in &theirs {
                            let (o, sub) = (o, sub);
                            if *o == src.oid && *sub > 0 {
                                let Some(c) = src.columns.get(*sub as usize - 1) else {
                                    continue;
                                };
                                if let Some(i) = t.column_index(&c.name) {
                                    copied.push((t.oid, i as i32 + 1, text.clone()));
                                }
                            } else if constraints
                                && *sub == 0
                                && let Some(sc) = src.constraints.iter().find(|c| {
                                    c.oid == *o && matches!(c.kind, ConstraintKind::Check { .. })
                                })
                                && let Some(tc) = t.constraints.iter().find(|c| c.name == sc.name)
                            {
                                copied.push((tc.oid, 0, text.clone()));
                            } else if *sub == 0
                                && let Some(ConstraintKind::NotNull { column }) = src
                                    .constraints
                                    .iter()
                                    .find(|c| c.oid == *o)
                                    .map(|c| &c.kind)
                                && let Some(i) = src
                                    .columns
                                    .get(*column)
                                    .and_then(|c| t.column_index(&c.name))
                                && let Some(tc) = t.constraints.iter().find(|c| {
                                    matches!(c.kind, ConstraintKind::NotNull { column } if column == i)
                                })
                            {
                                // (Not-null constraints' comments come along with them.)
                                copied.push((tc.oid, 0, text.clone()));
                            }
                        }
                        for (tc, sub, text) in copied {
                            self.cat.set_comment(tc, sub, text);
                        }
                    }
                }
                Pending::Fk(f) => {
                    // ATAddForeignKeyConstraint: actions that would write a generated column.
                    for &c in &f.cols {
                        let Some(col) = t.columns.get(c) else { continue };
                        if col.generated.is_none() {
                            continue;
                        }
                        if matches!(f.on_update, FkAction::SetNull | FkAction::SetDefault | FkAction::Cascade) {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "invalid ON UPDATE action for foreign key constraint containing generated column",
                            ));
                        }
                        if matches!(f.on_delete, FkAction::SetNull | FkAction::SetDefault) {
                            return Err(Error::new(
                                code::SYNTAX_ERROR,
                                "invalid ON DELETE action for foreign key constraint containing generated column",
                            ));
                        }
                    }
                    let mut con = self.fk_constraint(&t, *f, existing)?;
                    t.constraints.push(con.clone());
                    // Partitions of the referenced table get a derived constraint each, then
                    // this table gets its check triggers; its partitions, a copy.
                    self.fk_ref_parts(&mut t, &con)?;
                    self.fk_check_trigger_oids(&mut t, &mut con);
                    for p in self.cat.partitions(t.oid) {
                        let Some(part) = self.cat.tables.get(&p).cloned() else {
                            continue;
                        };
                        let mut part = (*part).clone();
                        // (addFkRecurseReferencing takes over an equal key a partition has.)
                        self.clone_fk(&t, &con, &mut part, true)?;
                        self.cat.put_table(part);
                    }
                }
            }
        }
        if rewrite_for_pk {
            // Rows were keyed by a hidden rowid: re-key them by the primary key.
            self.relayout(&t, &t)?;
        }
        Ok(t)
    }

    /// Whether operator `def` can be an exclusion constraint's over a key of type `ty` (ComputeIndexAttrs). `named`: an error names it
    /// as the caller's search_path finds it, not under the restricted one an index is made with.
    pub(super) fn check_exclusion_operator(&self, method: &str, opclass: u32, ty: &DataType, def: &crate::catalog::Def, named: bool) -> Result<()> {
        let Some(Expr::Call(f, ..)) = crate::sql::ruleutils::def_tree(self.ctx, Place::Exclude(ty), def) else { return Ok(()) };
        let op = def.operator();
        let users = def.uses.operator().flatten().and_then(|oid| self.cat.operators.get(&oid)).cloned();
        // (format_operator.)
        let oid = users.as_ref().map_or_else(|| crate::sql::func::oper_row(&op, &f).oid, |o| o.oid);
        let pathless = self.pathless();
        let shown = format_value(&Value::Oid(oid), &DataType::Regoperator, if named { self.ctx.fmt() } else { pathless.fmt() });
        if !users.as_ref().map_or_else(|| exclusion_commutative(&op), |o| o.commutator == o.oid) {
            return Err(Error::new(code::WRONG_OBJECT_TYPE, format!("operator {shown} is not commutative"))
                .detail("Only commutative operators can be used in exclusion constraints."));
        }
        // (An extension's class may be the type's default: btree_gist's.)
        let opclass = if opclass != 0 { opclass } else { self.cat.default_opclass(system::access_method_oid(method), ty) };
        let builtin = system::OPCLASSES.iter().find(|c| c.0 == opclass);
        let Some(family) = builtin.map(|c| c.3).or_else(|| self.cat.opclass_info(opclass).map(|c| c.family)) else { return Ok(()) };
        // (citext falls to btree_gist's class for text, which has text's operators. `<->` orders, it isn't searched by.)
        if self.cat.opfamily_searches(family, oid) {
            return Ok(());
        }
        let fname = (system::OPFAMILIES.iter().find(|f| f.0 == family).map(|f| f.2.to_string()))
            .or_else(|| self.cat.opfamilies.get(&family).map(|f| f.name.clone()))
            .unwrap_or_default();
        Err(Error::new(code::WRONG_OBJECT_TYPE, format!("operator {shown} is not a member of operator family \"{fname}\""))
            .detail("The exclusion operator must be related to the index operator class for the constraint."))
    }

    /// ALTER TABLE ONLY adding a primary key over `cols` of `t`: the children's columns must be NOT NULL already, as nothing is
    /// added to them (ATPrepAddPrimaryKey).
    fn children_not_null(&self, t: &Table, cols: &[usize]) -> Result<()> {
        if !self.only {
            return Ok(());
        }
        for part in self.cat.children(t.oid).iter().filter_map(|p| self.cat.tables.get(p)) {
            for name in cols.iter().map(|&c| &t.columns[c].name) {
                if part.column_index(name).is_some_and(|rc| !part.columns[rc].not_null) {
                    return Err(Error::new(code::INTERNAL_ERROR, format!("column \"{name}\" of table \"{}\" is not marked NOT NULL", part.name)));
                }
            }
        }
        Ok(())
    }

    /// EXCLUDE [USING method] (key WITH op, ...): an index plus the constraint.
    fn exclusion_constraint(
        &mut self,
        t: &mut Table,
        x: PendingExclusion,
        existing: bool,
    ) -> Result<()> {
        let method = x.method.as_str();
        if !matches!(
            method,
            "btree" | "hash" | "gin" | "gist" | "brin" | "spgist"
        ) {
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("access method \"{method}\" does not exist"),
            ));
        }
        if matches!(method, "gin" | "brin") {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!("access method \"{method}\" does not support exclusion constraints"),
            ));
        }
        let parts = self.index_parts(
            t,
            method,
            &x.elems,
            &x.including,
            x.predicate.as_ref(),
            true,
        )?;
        let primary = x.period == Some('p');
        if primary
            && (t.pkey.is_some() || t.constraints.iter().any(|c| c.period == Some('p')))
        {
            return Err(Error::new(
                code::INVALID_TABLE_DEFINITION,
                format!("multiple primary keys for table \"{}\" are not allowed", t.name),
            ));
        }
        // (Its values don't key rows: they may be equal where the periods don't overlap.)
        if primary && t.pk_clustered() {
            return Err(pk_clustered_unusable(t, "would have a primary key WITHOUT OVERLAPS"));
        }
        // WITHOUT OVERLAPS: the operators come from the opclasses (always `=` and `&&`).
        let mut ops = Vec::with_capacity(x.ops.len());
        for ((names, ty), col) in x.ops.iter().zip(&parts.key_types).zip(&parts.columns) {
            let place = Place::Exclude(ty);
            let def = self.store_at(place, super::stored::Written::Printed(crate::sql::binder::place::exclusion_text(names)))?;
            if x.period.is_none() {
                self.check_exclusion_operator(method, col.opclass, ty, &def, false)?;
            }
            ops.push(def);
        }
        self.check_exclusion_partkey(t, &parts.columns, &ops, super::partition::exclusion_kind(x.period))?;
        let name = match x.name {
            Some(n) => {
                if t.constraints.iter().any(|c| c.name == n) {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "constraint \"{n}\" for relation \"{}\" already exists",
                            t.name
                        ),
                    ));
                }
                if self.cat.name_taken(t.schema, &n) {
                    return Err(Error::new(
                        code::DUPLICATE_TABLE,
                        format!("relation \"{n}\" already exists"),
                    ));
                }
                n
            }
            None if primary => {
                self.choose_constraint_index_name(t, &Catalog::object_name(&t.name, &[], "pkey"))
            }
            None if x.period.is_some() => {
                let refs: Vec<&str> = parts.name_parts.iter().map(String::as_str).collect();
                self.choose_constraint_index_name(t, &Catalog::object_name(&t.name, &refs, "key"))
            }
            None => {
                let refs: Vec<&str> = parts.name_parts.iter().map(String::as_str).collect();
                self.choose_rel_name(t.schema, &Catalog::object_name(&t.name, &refs, "excl"))
            }
        };
        // A primary key's columns get their not-nulls first.
        if primary {
            let cols: Vec<usize> = parts
                .columns
                .iter()
                .filter_map(|c| match c.key {
                    IndexKey::Column(i) => Some(i),
                    _ => None,
                })
                .collect();
            if existing {
                self.children_not_null(t, &cols)?;
            }
            for c in cols {
                if existing && !self.not_null_holds(t, c) {
                    self.check_not_null(t, c)?;
                }
                t.columns[c].not_null = true;
                if !t.constraints.iter().any(
                    |k| matches!(k.kind, ConstraintKind::NotNull { column } if column == c),
                ) {
                    let nn = self.constraint_name(t, &[t.columns[c].name.as_str()], "not_null");
                    let o = self.cat.alloc_oid();
                    t.constraints.push(Constraint::new(
                        o,
                        nn,
                        ConstraintKind::NotNull { column: c },
                        true,
                    ));
                }
            }
        }
        let options = super::objects::index_options(&self.cat, method, &x.options)?;
        // (Under ONLY with partitions there, invalid until each has one attached.)
        let mut partitions = if t.partkey.is_some() { self.cat.partitions(t.oid) } else { Vec::new() };
        let lacking = self.only && !partitions.is_empty();
        if self.only {
            partitions.clear();
        }
        let ix_oid = self.cat.alloc_oid();
        let index = Index {
            oid: ix_oid,
            name: name.clone(),
            table: t.oid,
            id: t.new_index_id(ix_oid),
            columns: parts.columns,
            include: parts.include,
            unique: false,
            primary: false,
            nulls_not_distinct: false,
            predicate: parts.predicate,
            method: method.into(),
            valid: !lacking,
            options,
            parent: 0,
            clustered: false,
            replident: false,
            not_ready: false,
            dead: false,
            check_xmin: 0,
        };
        t.indexes.push(ix_oid);
        let con_oid = self.cat.alloc_con_oid(x.deferrable);
        let mut con = Constraint::new(
            con_oid,
            name.clone(),
            ConstraintKind::Exclusion {
                index: ix_oid,
                ops,
            },
            true,
        );
        (con.deferrable, con.initially_deferred) = (x.deferrable, x.initially_deferred);
        con.period = x.period;
        t.constraints.push(con);
        self.cat.put_table(t.clone());
        self.cat.put_index(index.clone());
        if existing {
            self.build_index(t, &index)?;
            self.check_xmin_after_build(t, index.oid, None)?;
        } else {
            crate::exec::sizing::index_created(t.oid, ix_oid, crate::exec::sizing::models_build(&index.method), self.ctx);
        }
        // Partitions get theirs, down the tree (not under ONLY).
        for p in partitions {
            if let Some(part) = self.cat.tables.get(&p).cloned() {
                let part = self.clone_index(t, &index, (*part).clone(), true)?;
                self.cat.put_table(part);
            }
        }
        Ok(())
    }

    /// IndexCheckExclusion, for a table whose rows or whose index's values are new: where index
    /// `ix_oid` is an exclusion constraint's (or a WITHOUT OVERLAPS key's), they must not conflict
    /// with each other. (As the table's owner: it is in index_build.)
    fn check_exclusion(&mut self, t: &Table, ix_oid: u32) -> Result<()> {
        // (The upgrade's, over rows that conflict: `building_unchecked`. New rows are checked all the same.)
        if super::BUILD_UNCHECKED.with(std::cell::Cell::get) {
            return Ok(());
        }
        let con = t.constraints.iter().find(|k| matches!(k.kind, ConstraintKind::Exclusion { index, .. } if index == ix_oid));
        match con.filter(|_| t.partkey.is_none()).map(|k| k.name.clone()) {
            Some(name) => self.at_its_time(t, |d, owner| d.as_owner(owner, |d| d.validate_exclusion(t, ix_oid, &name))).map(|_| ()),
            None => Ok(()),
        }
    }

    fn validate_exclusion(&self, t: &Table, ix_oid: u32, name: &str) -> Result<()> {
        let ta = Arc::new(t.clone());
        let mut b = self.binder();
        b.cat = Arc::new(self.cat.clone());
        let Some(bix) = b.bound_index(&ta, ix_oid)? else {
            return Ok(());
        };
        // (The newest rows: the table is locked, and an older snapshot may miss some.)
        let mut rows = Vec::new();
        for (_, row) in self.table_rows_at(t, true)? {
            self.ctx.check()?;
            let Some(vals) = crate::exec::dml::index_values(&bix, &row, self.ctx)? else {
                continue;
            };
            crate::exec::dml::check_without_overlaps(t, &bix, &vals)?;
            if !vals.iter().any(Value::is_null) {
                rows.push(vals);
            }
        }
        let keyed = crate::sql::binder::equality_keys(&self.cat, t, &bix.index, &bix.keys);
        if let Some((i, j)) = crate::exec::dml::first_conflict(&bix, &keyed, &rows, self.ctx)? {
            let detail = if crate::exec::dml::key_visible(t, &bix, self.ctx) {
                let other = crate::exec::dml::key_detail(t, &bix, &rows[j], self.ctx, "");
                let other = other.trim_end().trim_start_matches("Key ");
                crate::exec::dml::key_detail(t, &bix, &rows[i], self.ctx, &format!("conflicts with key {other}."))
            } else {
                "Key conflicts exist.".into()
            };
            return Err(Error::new(
                code::EXCLUSION_VIOLATION,
                format!("could not create exclusion constraint \"{name}\""),
            )
            .detail(detail)
            .table(self.cat.schema_name(t.schema), &t.name)
            .constraint(name));
        }
        Ok(())
    }

    /// ChooseConstraintName: `{table}_{cols}_{suffix}`, unique among the schema's constraints.
    pub(super) fn constraint_name(&self, t: &Table, cols: &[&str], suffix: &str) -> String {
        Catalog::object_name(&t.name, cols, suffix).choose(|n| self.constraint_named(t.schema, Some(t), n))
    }

    /// ConstraintNameExists: whether a table or a domain of schema `schema` has a constraint `name`; `t`: a table being made or
    /// changed, as it is now.
    pub(super) fn constraint_named(&self, schema: u32, t: Option<&Table>, name: &str) -> bool {
        let has = |t: &Table| t.constraints.iter().filter(|c| c.name == name).count();
        if t.is_some_and(|t| has(t) > 0) || self.cat.domains.values().any(|d| d.schema == schema && d.constraint_names().any(|n| n == name)) {
            return true;
        }
        // (The tables map's index of the schema's constraint names: `relindex`.)
        let all = self.cat.tables.ix().con_names.get(&(schema, name.to_string())).map_or(0, |n| *n as usize);
        let before = t.and_then(|t| self.cat.tables.get(&t.oid)).filter(|t| t.schema == schema).map_or(0, |t| has(t));
        debug_assert_eq!(
            all,
            self.cat.tables.values().filter(|x| x.schema == schema).map(|x| has(x)).sum::<usize>(),
            "constraint name index"
        );
        all > before
    }

    pub(super) fn bind_check(&self, t: &Table, d: &crate::catalog::Def) -> Result<Expr> {
        // (Errors in the stored text carry no position.)
        let e = self.looking(|b| b.bind_def_at(Place::Check(&Arc::new(t.clone())), d)).map_err(|e| e.without_position())?;
        no_subquery(e)
    }

    /// The one column a CHECK reads, which its made name has (AddRelationNewConstraints: a whole row or a
    /// system column is a column of its own).
    fn sole_column(&self, t: &Table, d: &crate::catalog::Def) -> Option<String> {
        // (With the table, one being created too: a whole row's type is its.)
        let mut cat = self.cat.clone();
        cat.put_table(t.clone());
        let ctx = self.ctx.reading_catalog(Arc::new(cat));
        match crate::catalog::depend::check_columns(&ctx, &Arc::new(t.clone()), d)?[..] {
            [n] => crate::catalog::depend::attribute_name(t, n),
            _ => None,
        }
    }

    /// The expression of generated column `idx` of `t`, as the statement leaves the table, to be computed by the statement. (That
    /// alone: another definition of the table that can't be read any more is no reason not to mend this one.)
    fn generation_of(&self, t: &Arc<Table>, idx: usize) -> Result<Expr> {
        let c = &t.columns[idx];
        let d = c.generated.as_ref().ok_or_else(|| crate::error::internal("a generated column without its expression"))?;
        self.over_table(t, |b| b.bind_def_at(Place::Generated(t, &c.ty, &c.name), d))
    }

    /// The default of column `idx` of `t`, its type's or its identity too, to be computed by the statement. (That alone, too.)
    fn default_of(&self, t: &Arc<Table>, idx: usize) -> Result<Option<Expr>> {
        let mut only = Table { oid: 0, partbound: None, partkey: None, pkey_index: None, indexes: Vec::new(), constraints: Vec::new(), ..(**t).clone() };
        for (_, c) in only.columns.iter_mut().enumerate().filter(|(i, _)| *i != idx) {
            c.dropped = true;
        }
        let mut rules = self.over_table(t, |b| b.table_rules(&Arc::new(only)))?;
        // (Without a row as well: it is planned.)
        rules.needs(idx)?;
        Ok(rules.defaults[idx].take())
    }

    /// The checks that the values of column `idx` of `t` owe their domain, to be computed by the statement.
    fn domain_checks_of(&self, t: &Arc<Table>, idx: usize) -> Result<Option<Arc<crate::sql::expr::DomainCoerce>>> {
        let c = &t.columns[idx];
        self.over_table(t, |b| match c.domain {
            Some(d) => b.domain_coerce(d),
            None => b.composite_coerce(&c.ty),
        })
    }

    /// `f` with a binder whose catalog has `t` as the statement leaves it: for what the statement computes, as whoever gives it
    /// (ExecPrepareExpr, which evaluates constant calls once and for all rows). Nothing else of the table is bound with it.
    fn over_table<R>(&self, t: &Arc<Table>, f: impl FnOnce(&mut crate::sql::binder::Binder) -> R) -> R {
        let mut cat = self.cat.clone();
        cat.put_table((**t).clone());
        let cat = Arc::new(cat);
        let ctx = self.names_over(self.ctx, &cat);
        let mut b = crate::sql::binder::Binder::new(&ctx, Vec::new());
        b.cat = cat;
        f(&mut b)
    }

    /// What writes to `t` check and compute, as the statement leaves the table: to look at. What of it the statement computes is
    /// bound by itself (`default_of`, `run_check` ..).
    fn rules_of(&self, t: &Arc<Table>) -> Result<crate::sql::plan::TableRules> {
        crate::sql::binder::only_looking(|| self.over_table(t, |b| b.table_rules(t)))
    }

    /// `bind_check` of a CHECK as the statement wrote it, whose errors point into it.
    pub(super) fn bind_check_written(&self, t: &Table, n: &pb::Node) -> Result<Expr> {
        let mut b = self.binder();
        // (CREATE / ALTER analyzes the constraint as written without planning it: its
        // PL/pgSQL calls run only when a statement checks it.)
        (b.skip_procs, b.unplanned) = (true, true);
        let e = no_subquery(b.bind_over_table(&Arc::new(t.clone()), n, Clause::Check)?)?;
        b.coerce_bool_at(e, "CHECK", n)
    }

    /// CHECK `d` of `t`, to be computed by the statement.
    fn run_check(&self, t: &Arc<Table>, d: &crate::catalog::Def) -> Result<Expr> {
        no_subquery(self.over_table(t, |b| b.bind_def_at(Place::Check(t), d)).map_err(|e| e.without_position())?)
    }

    pub(super) fn validate_check(&self, t: &Table, name: &str, d: &crate::catalog::Def) -> Result<()> {
        let e = &self.run_check(&Arc::new(t.clone()), d)?;
        for r in self.scan_rows(t) {
            self.ctx.check()?;
            let (_, row) = r?;
            self.check_existing_row(t, &row, name, e)?;
        }
        Ok(())
    }

    /// ATRewriteTable reports the constraint name without the failing row.
    fn check_existing_row(&self, t: &Table, row: &[Value], name: &str, e: &Expr) -> Result<()> {
        if eval(e, row, self.ctx)? == Value::Bool(false) {
            return Err(Error::new(
                code::CHECK_VIOLATION,
                format!("check constraint \"{name}\" of relation \"{}\" is violated by some row", t.name),
            )
            .table(self.cat.schema_name(t.schema), &t.name)
            .constraint(name));
        }
        Ok(())
    }

    /// Whether column `col` of `t` had a validated NOT NULL constraint before this statement,
    /// so no stored row can hold a null there: a primary key over it needn't read the table
    /// (PostgreSQL's set_attnotnull leaves a valid attnotnull alone).
    fn not_null_holds(&self, t: &Table, col: usize) -> bool {
        let before = self.ctx.txn.borrow().catalog();
        let Some(old) = before.tables.get(&t.oid) else {
            return false;
        };
        old.columns.get(col).is_some_and(|c| c.not_null && !c.dropped)
            && old.constraints.iter().any(|k| {
                matches!(k.kind, ConstraintKind::NotNull { column } if column == col) && k.validated && k.oid != 0
            })
    }

    pub(super) fn check_not_null(&self, t: &Table, col: usize) -> Result<()> {
        for r in self.scan_rows(t) {
            self.ctx.check()?;
            let (_, row) = r?;
            if row[col].is_null() {
                return Err(Error::new(
                    code::NOT_NULL_VIOLATION,
                    format!(
                        "column \"{}\" of relation \"{}\" contains null values",
                        t.columns[col].name, t.name
                    ),
                )
                .table(self.cat.schema_name(t.schema), &t.name)
                .column(&t.columns[col].name));
            }
        }
        Ok(())
    }

    fn fk_constraint(&mut self, t: &Table, f: PendingFk, existing: bool) -> Result<Constraint> {
        // The referenced table may be the one being defined.
        let parent: Table = if f.ref_rv.relname == t.name
            && (f.ref_rv.schemaname.is_empty()
                || self.schema_named(&f.ref_rv.schemaname).ok() == Some(t.schema))
        {
            t.clone()
        } else {
            // (ATAddForeignKeyConstraint: the referenced table is locked as it is opened, a key
            // CREATE TABLE makes too. Unlocked, it could be dropped meanwhile, and the key left
            // pointing at nothing, never checked.)
            let found = self.open_rel_locked(&f.ref_rv, lockmode::SHARE_ROW_EXCLUSIVE)?;
            (*self.as_table(&f.ref_rv, found)?).clone()
        };
        if self.only && t.partkey.is_some() {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!(
                    "cannot use ONLY for foreign key on partitioned table \"{}\" referencing relation \"{}\"",
                    t.name, parent.name
                ),
            ));
        }
        let refused = if t.temporary && parent.temporary && self.ctx.sess.others_temp(&self.cat, parent.schema) {
            Some("constraints on temporary tables must involve temporary tables of this session")
        } else if t.temporary {
            (!parent.temporary).then_some("constraints on temporary tables may reference only temporary tables")
        } else if t.unlogged {
            parent.temporary.then_some("constraints on unlogged tables may reference only permanent or unlogged tables")
        } else {
            (parent.temporary || parent.unlogged).then_some("constraints on permanent tables may reference only permanent tables")
        };
        if let Some(m) = refused {
            return Err(Error::new(code::INVALID_TABLE_DEFINITION, m));
        }
        // validateFkOnDeleteSetColumns: the SET NULL / DEFAULT columns must be the key's.
        let mut del_set_cols: Vec<usize> = Vec::new();
        for n in &f.del_set_cols {
            let i = t.column_index(n).ok_or_else(|| fk_column_missing(n))?;
            if !f.cols.contains(&i) {
                return Err(Error::new(
                    code::INVALID_COLUMN_REFERENCE,
                    format!("column \"{n}\" referenced in ON DELETE SET action must be part of foreign key"),
                ));
            }
            if !del_set_cols.contains(&i) {
                del_set_cols.push(i);
            }
        }
        let with_period = f.period || f.pk_period;
        let period_err = |msg: &str| Error::new(code::INVALID_FOREIGN_KEY, msg.to_string());
        if with_period && !f.period {
            return Err(period_err(
                "foreign key uses PERIOD on the referenced table but not the referencing table",
            ));
        }
        // The referenced table's exclusion constraints (WITHOUT OVERLAPS ones among them):
        // (index, its plain columns, constraint).
        let exclusions: Vec<(u32, Option<Vec<usize>>, &Constraint)> = parent
            .constraints
            .iter()
            .filter(|c| matches!(c.kind, ConstraintKind::Exclusion { .. }))
            .filter_map(|c| {
                let ix = self.cat.indexes.get(&c.kind.index()?).filter(|ix| ix.valid)?;
                let cols: Option<Vec<usize>> = ix
                    .columns
                    .iter()
                    .map(|k| match k.key {
                        IndexKey::Column(i) => Some(i),
                        _ => None,
                    })
                    .collect();
                Some((ix.oid, cols.filter(|_| ix.predicate.is_none()), c))
            })
            .collect();
        let temporal_pk = exclusions.iter().find(|(_, _, c)| c.period == Some('p'));
        // (An INVALID index answers for nothing: transformFkeyCheckAttrs.)
        let valid = |ix: Option<u32>| ix.and_then(|o| self.cat.index(o)).is_none_or(|ix| ix.valid);
        let ref_cols: Vec<usize> = if f.ref_cols.is_empty() {
            if let Some((_, cols, c)) = temporal_pk {
                if c.deferrable {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "cannot use a deferrable primary key for referenced table \"{}\"",
                            parent.name
                        ),
                    ));
                }
                if !f.period {
                    return Err(period_err(
                        "foreign key uses PERIOD on the referenced table but not the referencing table",
                    ));
                }
                cols.clone().unwrap_or_default()
            } else {
                parent.pkey.clone().filter(|_| valid(parent.pkey_index)).ok_or_else(|| {
                    Error::new(
                        code::UNDEFINED_OBJECT,
                        format!(
                            "there is no primary key for referenced table \"{}\"",
                            parent.name
                        ),
                    )
                })?
            }
        } else {
            let cols: Vec<usize> = f
                .ref_cols
                .iter()
                .map(|n| parent.column_index(n).ok_or_else(|| fk_column_missing(n)))
                .collect::<Result<_>>()?;
            if with_period && !f.pk_period {
                return Err(period_err(
                    "foreign key uses PERIOD on the referencing table but not the referenced table",
                ));
            }
            if (1..cols.len()).any(|i| cols[..i].contains(&cols[i])) {
                return Err(period_err(
                    "foreign key referenced-columns list must not contain duplicates",
                ));
            }
            cols
        };
        if ref_cols.len() != f.cols.len() {
            return Err(Error::new(
                code::INVALID_FOREIGN_KEY,
                "number of referencing and referenced columns for foreign key disagree",
            ));
        }
        // A unique constraint on exactly the referenced columns, not a deferrable one
        // (transformFkeyGetPrimaryKey, transformFkeyCheckAttrs); with PERIOD, an exclusion
        // constraint ending in the period column.
        let deferrable_index = |ix: u32| {
            parent
                .constraints
                .iter()
                .any(|c| c.kind.index() == Some(ix) && c.deferrable)
        };
        if f.ref_cols.is_empty() && parent.pkey_index.is_some_and(deferrable_index) {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!(
                    "cannot use a deferrable primary key for referenced table \"{}\"",
                    parent.name
                ),
            ));
        }
        let mut set: Vec<usize> = ref_cols.clone();
        set.sort();
        let same_set = |cols: &[usize]| {
            let mut c = cols.to_vec();
            c.sort();
            c == set
        };
        // (index oid, deferrable, WITHOUT OVERLAPS), in index oid order.
        let mut matches: Vec<(u32, bool, bool)> = Vec::new();
        if with_period {
            for (oid, cols, c) in &exclusions {
                if let Some(cols) = cols
                    && same_set(cols)
                    && cols.last() == ref_cols.last()
                {
                    matches.push((*oid, c.deferrable, true));
                }
            }
        } else {
            if let (Some(p), Some(pix)) = (&parent.pkey, parent.pkey_index)
                && same_set(p)
                && valid(Some(pix))
            {
                matches.push((pix, deferrable_index(pix), false));
            }
            for ix in self.cat.table_indexes(&parent) {
                let cols: Vec<usize> = ix
                    .columns
                    .iter()
                    .filter_map(|c| {
                        if let IndexKey::Column(i) = c.key {
                            Some(i)
                        } else {
                            None
                        }
                    })
                    .collect();
                if ix.unique
                    && ix.valid
                    && ix.predicate.is_none()
                    && cols.len() == ix.columns.len()
                    && same_set(&cols)
                {
                    matches.push((ix.oid, deferrable_index(ix.oid), false));
                }
            }
            // A WITHOUT OVERLAPS key is unique too (indisunique), but needs PERIOD.
            for (oid, cols, c) in &exclusions {
                if c.without_overlaps()
                    && let Some(cols) = cols
                    && same_set(cols)
                {
                    matches.push((*oid, c.deferrable, true));
                }
            }
            matches.sort_by_key(|m| m.0);
        }
        let Some(&(_, _, pk_without_overlaps)) = matches.iter().find(|m| !m.1) else {
            if !matches.is_empty() {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!(
                        "cannot use a deferrable unique constraint for referenced table \"{}\"",
                        parent.name
                    ),
                ));
            }
            return Err(Error::new(
                code::INVALID_FOREIGN_KEY,
                format!(
                    "there is no unique constraint matching given keys for referenced table \"{}\"",
                    parent.name
                ),
            ));
        };
        if pk_without_overlaps && !with_period {
            return Err(period_err(
                "foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS",
            ));
        }
        self.may_refer(t, &parent, &ref_cols)?;
        if f.cols.iter().any(|&c| t.columns[c].virtual_gen) {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "foreign key constraints on virtual generated columns are not supported",
            ));
        }
        // Only NO ACTION is supported with PERIOD.
        if f.period {
            for (what, a) in [("ON UPDATE", f.on_update), ("ON DELETE", f.on_delete)] {
                if a != FkAction::NoAction {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!("unsupported {what} action for foreign key constraint using PERIOD"),
                    ));
                }
            }
        }
        let colnames: Vec<&str> = f.cols.iter().map(|c| t.columns[*c].name.as_str()).collect();
        let name = match f.name {
            Some(n) => n,
            None => self.constraint_name(t, &colnames, "fkey"),
        };
        self.fk_keys_fit(&name, t, &f.cols, &parent, &ref_cols)?;
        if matches!(f.on_delete, FkAction::SetNull) || matches!(f.on_update, FkAction::SetNull) {
            for c in &f.cols {
                if t.columns[*c].generated.is_some() {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        "invalid ON DELETE action for foreign key constraint containing generated column",
                    ));
                }
            }
        }
        if existing && !f.not_valid && f.enforced {
            self.validate_fk(t, &parent, &f.cols, &ref_cols, &name, f.match_full, f.period)?;
        }
        Ok(Constraint {
            deferrable: false,
            initially_deferred: false,
            inhcount: 0,
            islocal: true,
            parent: 0,
            // Referencing a partitioned table, the check triggers come after the constraints
            // derived for its partitions (`fk_ref_parts`).
            oid: self.alloc_fk_oid(if parent.partkey.is_some() { 2 } else { 4 }),
            name,
            kind: ConstraintKind::ForeignKey {
                columns: f.cols,
                ref_table: parent.oid,
                ref_columns: ref_cols,
                on_delete: f.on_delete,
                on_update: f.on_update,
                match_full: f.match_full,
                deferrable: f.deferrable,
                initially_deferred: f.initially_deferred,
            },
            validated: !f.not_valid && f.enforced,
            enforced: f.enforced,
            no_inherit: false,
            ri_enabled: Vec::new(),
            ri_check: 0,
            period: f.period.then_some('f'),
            del_set_cols,
            from_parent: false,
        })
    }

    /// ALTER TABLE ... ADD [CONSTRAINT name] PRIMARY KEY | UNIQUE USING INDEX index
    /// (transformIndexConstraint's checks, then ATExecAddIndexConstraint): an existing unique
    /// index becomes the constraint's, renamed after it; a primary key's columns get their
    /// not-null constraints first.
    fn add_index_constraint(&mut self, mut t: Table, c: &pb::Constraint) -> Result<Table> {
        let primary = c.contype == pb::ConstrType::ConstrPrimary as i32;
        if t.partkey.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "ALTER TABLE / ADD CONSTRAINT USING INDEX is not supported on partitioned tables",
            ));
        }
        let at = |e: Error| with_pos(e, c.location);
        let ix = match self.cat.relation_in(t.schema, &c.indexname) {
            Some(Relation::Index(ix)) => ix,
            Some(_) => {
                return Err(at(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{}\" is not an index", c.indexname),
                )));
            }
            None => {
                return Err(at(Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("index \"{}\" does not exist", c.indexname),
                )));
            }
        };
        let prereq = |msg: String| at(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, msg));
        if ix.table != t.oid {
            return Err(prereq(format!(
                "index \"{}\" does not belong to table \"{}\"",
                ix.name, t.name
            )));
        }
        if t.constraints.iter().any(|k| k.kind.index() == Some(ix.oid)) {
            return Err(prereq(format!(
                "index \"{}\" is already associated with a constraint",
                ix.name
            )));
        }
        if !ix.valid {
            return Err(prereq(format!("index \"{}\" is not valid", ix.name)));
        }
        let unusable = |msg: String| {
            at(Error::new(code::WRONG_OBJECT_TYPE, msg)
                .detail("Cannot create a primary key or unique constraint using such an index."))
        };
        if !ix.unique {
            return Err(unusable(format!("\"{}\" is not a unique index", ix.name)));
        }
        if ix.columns.iter().any(|k| matches!(k.key, IndexKey::Expr(_))) {
            return Err(unusable(format!("index \"{}\" contains expressions", ix.name)));
        }
        if ix.predicate.is_some() {
            return Err(unusable(format!("\"{}\" is a partial index", ix.name)));
        }
        if ix.method != "btree" {
            return Err(unusable(format!("index \"{}\" is not a btree", ix.name)));
        }
        let mut cols = Vec::new();
        for (n, k) in ix.columns.iter().enumerate() {
            let IndexKey::Column(i) = k.key else {
                continue;
            };
            let col = &t.columns[i];
            let default_op = self.cat.default_opclass(403, &col.ty);
            let coll_ok = k.collation.as_deref().is_none_or(|x| {
                x == col.collation.as_deref().unwrap_or("default")
            });
            if k.desc || k.nulls_first || (k.opclass != 0 && k.opclass != default_op) || !coll_ok
            {
                return Err(unusable(format!(
                    "index \"{}\" column number {} does not have default sorting behavior",
                    ix.name,
                    n + 1
                )));
            }
            cols.push(i);
        }
        // A primary key's columns are made NOT NULL first (an earlier pass).
        if primary {
            for col in &cols {
                self.check_not_null(&t, *col)?;
                t.columns[*col].not_null = true;
                if !t.constraints.iter().any(
                    |k| matches!(k.kind, ConstraintKind::NotNull { column } if column == *col),
                ) {
                    let nn =
                        self.constraint_name(&t, &[t.columns[*col].name.as_str()], "not_null");
                    let o = self.cat.alloc_oid();
                    t.constraints.push(Constraint::new(
                        o,
                        nn,
                        ConstraintKind::NotNull { column: *col },
                        true,
                    ));
                }
            }
            if t.pkey.is_some() || t.constraints.iter().any(super::partition::is_primary) {
                return Err(Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    format!("multiple primary keys for table \"{}\" are not allowed", t.name),
                ));
            }
            // (index_check_primary_key)
            if ix.nulls_not_distinct {
                return Err(Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    "primary keys cannot use NULLS NOT DISTINCT indexes",
                ));
            }
        }
        let name = if c.conname.is_empty() {
            ix.name.clone()
        } else {
            c.conname.clone()
        };
        let mut nix = (*ix).clone();
        if name != ix.name {
            self.notice(format!(
                "ALTER TABLE / ADD CONSTRAINT USING INDEX will rename index \"{}\" to \"{name}\"",
                ix.name
            ));
            if self.cat.name_taken(t.schema, &name) {
                return Err(Error::new(
                    code::DUPLICATE_TABLE,
                    format!("relation \"{name}\" already exists"),
                ));
            }
            self.cat.remove_name(t.schema, &ix.name);
            nix.name = name.clone();
        }
        let con_oid = self.cat.alloc_con_oid(c.deferrable);
        let kind = if primary {
            ConstraintKind::PrimaryKey { index: ix.oid }
        } else {
            ConstraintKind::Unique { index: ix.oid }
        };
        let mut con = Constraint::new(con_oid, name, kind, true);
        (con.deferrable, con.initially_deferred) = (c.deferrable, c.initdeferred);
        t.constraints.push(con);
        if primary {
            // The index keeps its own entries (only `roll_pk_clustered` or the legacy layout
            // keys the rows by it).
            nix.primary = true;
            let keyed = pk_keys_rows(&t, c.deferrable)?;
            if keyed {
                nix.id = 0;
            }
            t.indexes.retain(|i| *i != ix.oid);
            t.pkey = Some(cols);
            t.pkey_index = Some(ix.oid);
            t.pkey_unkeyed = !keyed;
            self.cat.put_index(nix);
            self.cat.put_table(t.clone());
            if keyed {
                self.relayout(&t, &t)?;
            }
        } else {
            self.cat.put_index(nix);
        }
        Ok(t)
    }

    /// A foreign key referencing a partitioned table takes its check triggers' oids after
    /// its derived constraints' (addFkRecurseReferenced, then addFkRecurseReferencing).
    pub(super) fn fk_check_trigger_oids(&mut self, t: &mut Table, con: &mut Constraint) {
        let ConstraintKind::ForeignKey { ref_table, .. } = &con.kind else {
            return;
        };
        let partitioned = if *ref_table == t.oid {
            t.partkey.is_some()
        } else {
            self.cat.tables.get(ref_table).is_some_and(|r| r.partkey.is_some())
        };
        if !partitioned {
            return;
        }
        con.ri_check = self.cat.alloc_oids(2) - 1;
        if let Some(c) = t.constraints.iter_mut().find(|c| c.oid == con.oid) {
            c.ri_check = con.ri_check;
        }
    }

    /// A foreign key's oid, then `n` more for its internal triggers (`trigger::ri_triggers`
    /// derives them from the constraint's: one block, so that no other session's DDL takes
    /// one in between from the cluster's counter).
    pub(super) fn alloc_fk_oid(&mut self, n: u32) -> u32 {
        self.cat.alloc_oids(n + 1)
    }

    /// Check a foreign key's existing rows, as adding it does (the referenced table locked
    /// SHARE ROW EXCLUSIVE: addFkConstraint).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn validate_fk(
        &self,
        t: &Table,
        parent: &Table,
        cols: &[usize],
        ref_cols: &[usize],
        name: &str,
        match_full: bool,
        period: bool,
    ) -> Result<()> {
        self.validate_fk_locking(t, parent, cols, ref_cols, name, match_full, period, lockmode::SHARE_ROW_EXCLUSIVE)
    }

    /// checkFkeyPermissions: the right to refer to `ref_cols` of `parent` from `t`.
    fn may_refer(&self, t: &Table, parent: &Table, ref_cols: &[usize]) -> Result<()> {
        if parent.oid != t.oid && !self.is_superuser() {
            // checkFkeyPermissions: REFERENCES on the table or on every referenced column.
            let (me, dbo) = (self.me(), self.db_owner());
            let ok = self
                .cat
                .rel_mask(parent.oid, me, dbo)
                .is_none_or(|(p, _)| p & crate::catalog::acl::REFERENCES != 0)
                || ref_cols.iter().all(|c| {
                    self.cat.col_mask(parent.oid, *c as i32 + 1, me, dbo).0
                        & crate::catalog::acl::REFERENCES
                        != 0
                });
            if !ok {
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied for table {}", parent.name),
                ));
            }
        }
        Ok(())
    }

    /// Whether foreign key `name` of `cols` of `t` can refer to `ref_cols` of `parent`: their types and collations.
    fn fk_keys_fit(&self, name: &str, t: &Table, cols: &[usize], parent: &Table, ref_cols: &[usize]) -> Result<()> {
        for (c, r) in cols.iter().zip(ref_cols) {
            let (a, b) = (&t.columns[*c].ty, &parent.columns[*r].ty);
            let compatible = fk_types_compatible(a, b);
            if !compatible {
                return Err(Error::new(code::DATATYPE_MISMATCH, format!("foreign key constraint \"{name}\" cannot be implemented")).detail(format!(
                    "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table are of incompatible types: {} and {}.",
                    t.columns[*c].name,
                    parent.columns[*r].name,
                    // (format_type_be: no typmod.)
                    a.without_typmod().display(),
                    b.without_typmod().display()
                )));
            }
            // Different collations only when both are deterministic: the keys need one
            // notion of equality.
            if a.collatable() && b.collatable() {
                let coll = |col: &crate::catalog::Column| {
                    col.collation.clone().unwrap_or_else(|| {
                        col.ty.default_collation().unwrap_or("default").to_string()
                    })
                };
                let (fc, pc) = (coll(&t.columns[*c]), coll(&parent.columns[*r]));
                let det = |n: &str| {
                    crate::types::collation::by_name(&self.cat, n).is_none_or(|k| k.deterministic)
                };
                if fc != pc && (!det(&fc) || !det(&pc)) {
                    return Err(Error::new(code::COLLATION_MISMATCH, format!("foreign key constraint \"{name}\" cannot be implemented")).detail(format!(
                        "Key columns \"{}\" of the referencing table and \"{}\" of the referenced table have incompatible collations: \"{}\" and \"{}\".  If either collation is nondeterministic, then both collations have to be the same.",
                        t.columns[*c].name,
                        parent.columns[*r].name,
                        crate::types::collation::plain_name(&self.cat, &fc),
                        crate::types::collation::plain_name(&self.cat, &pc),
                    )));
                }
            }
        }
        Ok(())
    }

    /// `validate_fk`, locking the referenced table in `ref_mode` (VALIDATE CONSTRAINT:
    /// ROW SHARE).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn validate_fk_locking(
        &self,
        t: &Table,
        parent: &Table,
        cols: &[usize],
        ref_cols: &[usize],
        name: &str,
        match_full: bool,
        period: bool,
        ref_mode: i32,
    ) -> Result<()> {
        if t.partkey.is_some() {
            // Each partition checks its own rows.
            for leaf in self.cat.leaves(t.oid) {
                // (A column being added isn't there yet: its rows are checked with the copy of the key, `inh_recurse`.)
                let Some(lcols) = cols.iter().map(|c| leaf.column_index(&t.columns[*c].name)).collect::<Option<Vec<usize>>>() else {
                    continue;
                };
                // (Each partition's copy of the key is checked under its own name.)
                let lname = leaf
                    .constraints
                    .iter()
                    .find(|c| {
                        c.parent != 0
                            && matches!(&c.kind, ConstraintKind::ForeignKey { columns, ref_table, .. }
                                if *columns == lcols && *ref_table == parent.oid)
                    })
                    .map_or(name.to_string(), |c| c.name.clone());
                self.validate_fk_locking(&leaf, parent, &lcols, ref_cols, &lname, match_full, period, ref_mode)?;
            }
            return Ok(());
        }
        if period {
            // Row by row, as the check trigger does (RI_Initial_Check isn't used).
            let parent = Arc::new(parent.clone());
            for r in self.scan_rows(t) {
                self.ctx.check()?;
                let (_, row) = r?;
                crate::exec::dml::check_fk_period(t, &parent, cols, ref_cols, name, match_full, &row, self.ctx)?;
            }
            return Ok(());
        }
        // addFkConstraint: SHARE ROW EXCLUSIVE on the referenced table and (partitioned) its
        // partitions, so its rows' writers are out; RI_Initial_Check then reads over the
        // latest snapshot (what they committed while this waited).
        self.note_lock(parent.oid, ref_mode)?;
        if parent.partkey.is_some() {
            for p in self.cat.inheritors(parent.oid) {
                self.note_lock(p, ref_mode)?;
            }
        }
        // Keys compare under the referenced columns' collations: a nondeterministic one by
        // its sort keys.
        let colls: Vec<_> = ref_cols
            .iter()
            .map(|c| crate::types::collation::equality(&self.cat, parent.columns.get(*c)?))
            .collect();
        let key_of = |vals: &[Value]| -> Vec<u8> {
            let vals: Vec<Value> = vals
                .iter()
                .zip(&colls)
                .zip(ref_cols)
                .map(|((v, c), r)| {
                    // (A bpchar's trailing spaces don't count.)
                    let v = match v {
                        Value::Text(s) if matches!(parent.columns[*r].ty, DataType::Bpchar(_)) => Value::text(crate::types::text::bpchar_trim(s)),
                        v => v.clone(),
                    };
                    match c {
                        Some(c) => crate::types::collation::key_value(c, &v),
                        None => v,
                    }
                })
                .collect();
            key_bytes(&vals)
        };
        let parents: HashSet<Vec<u8>> = self
            .tree_rows_at(parent, true)?
            .into_iter()
            .map(|r| key_of(&ref_cols.iter().map(|c| r[*c].clone()).collect::<Vec<_>>()))
            .collect();
        let mut each = !(crate::exec::ri::may_check_at_once(parent, ref_cols, self.ctx) && crate::exec::ri::may_check_at_once(t, cols, self.ctx));
        for r in self.scan_rows(t) {
            self.ctx.check()?;
            let (_, row) = r?;
            let vals: Vec<Value> = cols.iter().map(|c| row[*c].clone()).collect();
            let nulls = vals.iter().filter(|v| v.is_null()).count();
            // RI_Initial_Check: MATCH FULL takes all or none of the key NULL.
            if match_full && nulls > 0 && nulls < vals.len() {
                return Err(Error::new(code::FOREIGN_KEY_VIOLATION, format!("insert or update on table \"{}\" violates foreign key constraint \"{name}\"", t.name))
                    .detail("MATCH FULL does not allow mixing of null and nonnull key values.")
                    .table(self.cat.schema_name(t.schema), &t.name)
                    .constraint(name));
            }
            if nulls > 0 {
                continue;
            }
            if std::mem::take(&mut each) {
                crate::exec::dml::fk_lookup_allowed(t, parent, cols, ref_cols, self.ctx)?;
            }
            // (Compared as the referenced columns' type: an int key can reference numeric.)
            let as_ref: Option<Vec<Value>> = vals
                .iter()
                .zip(cols.iter().zip(ref_cols))
                .map(|(v, (c, r))| crate::exec::dml::referenced_value(v, &t.columns[*c].ty, &parent.columns[*r].ty, self.ctx))
                .collect::<Result<_>>()?;
            if !as_ref.is_some_and(|k| parents.contains(&key_of(&k))) {
                let fmt = self.ctx.fmt();
                let cn: Vec<&str> = cols.iter().map(|c| t.columns[*c].name.as_str()).collect();
                let shown: Vec<String> = vals
                    .iter()
                    .zip(cols)
                    .map(|(v, c)| format_value(v, &t.columns[*c].ty, fmt))
                    .collect();
                return Err(Error::new(code::FOREIGN_KEY_VIOLATION, format!("insert or update on table \"{}\" violates foreign key constraint \"{name}\"", t.name))
                    .detail(match crate::exec::dml::ri_key_visible(t, cols, self.ctx) {
                        true => format!("Key ({})=({}) is not present in table \"{}\".", cn.join(", "), shown.join(", "), parent.name),
                        false => format!("Key is not present in table \"{}\".", parent.name),
                    })
                    .table(self.cat.schema_name(t.schema), &t.name)
                    .constraint(name));
            }
        }
        Ok(())
    }

    /// A concurrent build's validation (validate_index), of index `oid` of `table`, which was
    /// built as `built` says: in a transaction that began when every writer that didn't maintain
    /// the index had ended (`WaitForLockers`). The index's entries are made those of the rows its
    /// snapshot sees. It has committed when this returns, in several transactions when the table
    /// changed a lot (their writes stay in memory until the commit: `Txn::patch_entry`).
    ///
    /// Only what was written since the build's snapshot can differ (`Store::keys_changed_since`),
    /// where 18.6's table_index_validate_scan reads the table and merges it with the index's
    /// sorted TIDs. First the entries go that a row doesn't have any more (`Built`, `Since`): 18.6
    /// leaves them, as their tuples are dead, and here an entry says what its row holds. Then
    /// each changed row that lacks its entry gets it (`Lacking`).
    pub(super) fn validate_built(&mut self, table: u32, oid: u32, built: &BuiltAt, relock: &[(u32, i32)]) -> Result<()> {
        const ROWS: usize = 1 << 17;
        let (t, ix) = self.phase_objects(table, oid)?;
        use crate::storage::keys::{index_prefix, prefix_end};
        let store = self.ctx.sess.db.store.clone();
        let since = |id: u32, ts: u64| store.keys_changed_since(&index_prefix(table, id), &prefix_end(&index_prefix(table, id)), ts);
        // (An index whose entries are the rows, or whose entries aren't stored, lacks none.)
        if crate::ext::index_am::is_native(&self.cat, &ix.method) {
            for part in since(0, built.read.ts)?.chunks(ROWS) {
                let (t, ix) = self.phase_objects(table, oid)?;
                self.validate_index(&t, &ix, Validate::Native(part), built.read.ts)?;
            }
        } else if ix.id != 0 && self.as_owner(t.owner, |d| d.concurrent_bound(&t, &ix).map(|b| crate::exec::scan::stores_entries(&b)))? {
            // The rows with a version committed after the build's snapshot, and the entries
            // committed after the build's: a writer that didn't maintain the index can have
            // changed a row after one that did.
            let (rows, mut entries) = (since(0, built.read.ts)?, since(ix.id, built.since)?);
            // (All of them: those of rows that haven't changed are right, and nothing is computed for them.)
            if built.since == 0 {
                let changed: HashSet<&[u8]> = rows.iter().map(Vec::as_slice).collect();
                let txn = self.ctx.txn.borrow();
                let mut of_changed = Vec::new();
                for k in entries {
                    if txn.get(&k)?.is_some_and(|dkey| changed.contains(&dkey[..])) {
                        of_changed.push(k);
                    }
                }
                entries = of_changed;
            }
            let work = rows.chunks(ROWS).map(Validate::Built).chain(entries.chunks(ROWS).map(Validate::Since)).chain(rows.chunks(ROWS).map(Validate::Lacking));
            // (How many looked at in this transaction; whether it holds keys' locks; the rows whose
            // keys others held.)
            let (mut n, mut locks, mut busy) = (0, false, Vec::new());
            if !rows.is_empty() {
                crate::exec::pgstat::count_seqscan(self.ctx, t.oid);
            }
            for w in work {
                let (k, lacking) = (w.len(), matches!(w, Validate::Lacking(_)));
                if n > 0 && n + k > 3 * ROWS || lacking && locks {
                    self.next_phase(relock)?;
                    n = 0;
                }
                n += k;
                locks = lacking && ix.unique;
                let (t, ix) = self.phase_objects(table, oid)?;
                let (mut done, held) = self.validate_index(&t, &ix, w, built.read.ts)?;
                busy.extend(held);
                // (A round of a unique index can end before its rows do: `LOCKED`.)
                while let Validate::Lacking(k) = w && done < k.len() {
                    self.next_phase(relock)?;
                    let (t, ix) = self.phase_objects(table, oid)?;
                    let (more, held) = self.validate_index(&t, &ix, Validate::Lacking(&k[done..]), built.read.ts)?;
                    done += more;
                    busy.extend(held);
                }
            }
            // (Each round waits for its first row's key, holding none.)
            while !busy.is_empty() {
                self.next_phase(relock)?;
                let (t, ix) = self.phase_objects(table, oid)?;
                let (done, held) = self.validate_index(&t, &ix, Validate::Lacking(&busy), built.read.ts)?;
                busy.drain(..done);
                busy.extend(held);
            }
        }
        self.next_phase(relock)?;
        Ok(())
    }

    /// Index `ix`, INVALID as it is, bound from this command's catalog (`build_index`'s way).
    fn concurrent_bound(&mut self, t: &Table, ix: &Index) -> Result<BoundIndex> {
        let mut b = self.binder();
        b.cat = Arc::new(self.cat.clone());
        b.bound_index(&Arc::new(t.clone()), ix.oid)?.ok_or_else(|| crate::error::internal("index not found"))
    }

    /// One step of `validate_built`; the build read the rows at `read`. As the table's owner, as the build is.
    /// How many of its rows it saw to, and those among them whose keys others held.
    fn validate_index(&mut self, t: &Table, ix: &Index, w: Validate, read: u64) -> Result<(usize, Vec<Vec<u8>>)> {
        self.as_owner(t.owner, |d| d.validate_entries(t, ix, w, read))
    }

    fn validate_entries(&mut self, t: &Table, ix: &Index, w: Validate, read: u64) -> Result<(usize, Vec<Vec<u8>>)> {
        /// How long a unique index's keys stay locked at most, and the commit: a writer that adds
        /// one of them waits that long, where 18.6 refuses it at once.
        const LOCKED: std::time::Duration = std::time::Duration::from_millis(50);
        let (mut done, mut busy) = (w.len(), Vec::new());
        let bix = self.concurrent_bound(t, ix)?;
        let values = |row: Option<bytes::Bytes>| match row {
            Some(b) => index_values(&bix, &crate::exec::scan::decode_table_row(t, &b)?, self),
            None => Ok(None),
        };
        let entry = |row: Option<bytes::Bytes>, dkey: &[u8]| -> Result<Option<Vec<u8>>> {
            Ok(values(row)?.map(|v| index_entry_key(t, ix, &v, dkey, &bix.colls)))
        };
        // (As the transaction's snapshot sees the row.)
        let now = |dkey: &[u8]| self.ctx.txn.borrow().get(dkey);
        let leave = |old: Vec<u8>, dkey: &[u8]| -> Result<()> {
            if entry(now(dkey)?, dkey)?.is_none_or(|k| k != old) {
                self.ctx.txn.borrow_mut().patch_entry(old, None);
            }
            Ok(())
        };
        match w {
            Validate::Built(rows) => {
                for dkey in rows {
                    self.ctx.check()?;
                    if let Some(old) = entry(self.ctx.sess.db.store.get(dkey, read)?, dkey)? {
                        leave(old, dkey)?;
                    }
                }
            }
            Validate::Since(entries) => {
                for k in entries {
                    self.ctx.check()?;
                    if let Some(dkey) = now(k)? {
                        leave(k.clone(), &dkey)?;
                    }
                }
            }
            Validate::Lacking(rows) => {
                // (From the first row on: that one may have waited, with nothing locked.)
                let mut since = None;
                for (i, dkey) in rows.iter().enumerate() {
                    self.ctx.check()?;
                    if ix.unique && i > 0 && since.get_or_insert_with(std::time::Instant::now).elapsed() > LOCKED {
                        done = i;
                        break;
                    }
                    let Some(row) = now(dkey)? else { continue };
                    crate::exec::pgstat::count_returned(self.ctx, t.oid, 1);
                    if let Some(vals) = values(Some(row))? {
                        if !crate::exec::dml::validate_entry(t, &bix, &vals, dkey, i == 0, self.ctx)? {
                            busy.push(dkey.clone());
                        }
                    }
                }
            }
            // (Such a method's scan checks a row marked updated against its value, and returns it once:
            // an entry more, of a writer that maintains the index, does no harm.)
            Validate::Native(rows) => {
                for dkey in rows {
                    self.ctx.check()?;
                    let Some(row) = now(dkey)? else { continue };
                    crate::exec::dml::am_insert(t, &bix, values(Some(row))?.as_deref(), dkey, true, self.ctx)?;
                }
            }
        }
        // (A snapshot older than these changes plans without the index.)
        self.ctx.txn.borrow_mut().note_index_built(ix.oid, true, false);
        Ok((done, busy))
    }

    /// A concurrent build: `build_index`, the index made ready, and its transaction's commit.
    pub(super) fn build_concurrently(&mut self, t: &Table, ix: &Index, relock: &[(u32, i32)]) -> Result<BuiltAt> {
        let at = |d: &Self| d.ctx.txn.borrow().snapshot_ts();
        let read = self.ctx.sess.db.store.pin(at(self));
        self.build_index(t, ix)?;
        // (An index's function that does DDL of its own moves the snapshot on while the rows are read:
        // some of them can be newer than the first snapshot, so any entry may be one of theirs.)
        let moved = at(self) != read.ts;
        self.cat.put_index(Index { not_ready: false, ..(*self.cat.indexes[&ix.oid]).clone() });
        let committed = self.next_phase(relock)?.max(read.ts);
        Ok(BuiltAt { read, since: if moved { 0 } else { committed } })
    }

    /// Fill a new index from the table's rows, checking uniqueness and its exclusion constraint.
    pub(super) fn build_index(&mut self, t: &Table, ix: &Index) -> Result<()> {
        self.build_index_from(t, ix, None)?;
        self.check_exclusion(t, ix.oid)
    }

    /// The same build from a CLUSTER's rows when the parallel btree build can take
    /// them. Its measure, when it took one in its own pass: with CLUSTER's rows it is
    /// for the heap swap, else CLUSTER measures the stored rows as usual. (index_build: the whole of it as the table's owner.)
    pub(super) fn build_index_from(
        &mut self,
        t: &Table,
        ix: &Index,
        given: Option<&super::parbuild::ClusterRows>,
    ) -> Result<Option<super::vacuum::RowMeasure>> {
        // (Of a table that the ALTER rewrites, 18.6 builds it after that: ATExecAddIndex's skip_build.)
        self.at_its_time(t, |d, owner| d.as_owner(owner, |d| d.build_index_rows(t, ix, given))).map(Option::flatten)
    }

    fn build_index_rows(
        &mut self,
        t: &Table,
        ix: &Index,
        given: Option<&super::parbuild::ClusterRows>,
    ) -> Result<Option<super::vacuum::RowMeasure>> {
        // (The build reads the table with a sequential scan: pg_stat_*_tables' seq_scan,
        // last_seq_scan and seq_tup_read count it, as heapam_index_build_range_scan's.)
        crate::exec::pgstat::count_seqscan(self.ctx, t.oid);
        let ta = Arc::new(t.clone());
        let bix = self
            .binder()
            .bound_index(&ta, ix.oid)?
            .ok_or_else(|| crate::error::internal("index not found"))?;
        // (pg_stat_progress_create_index: the table's blocks as known without modelling it.)
        let blocks = crate::exec::sizing::heap_blocks_for_build(t, self.ctx)?;
        let progress = super::idxprogress::IndexProgress::start(self, t, ix, blocks);
        if let Some(r) = crate::ext::index_am::routine_by_name(&self.cat, &ix.method) {
            progress.scanning();
            self.build_am_index(r, t, ix, &bix)?;
            self.note_index_built(t, ix)?;
            return Ok(None);
        }
        // (The rows scanned that have entries: the blocks done, then the tuples sorted.)
        let mut entries = 0u64;
        // (By a made operator class: every key, compared when the rows are read.)
        let mut by_class: Vec<Vec<Value>> = Vec::new();
        // (Duplicates are keys equal under their collations, a nondeterministic one's too:
        // the same entry prefix.)
        let colls = dup_colls(&self.cat, t, &bix);
        // (A row at a time: nothing of the table is held but maintenance_work_mem of its entries.)
        let measures = self.measures_in_build(t, ix);
        let mut made = super::parbuild::SerialBuild::new(
            self,
            ix,
            &bix,
            colls,
            measures && ix.method == "btree",
            crate::exec::scan::stores_entries(&bix),
            ix.unique && bix.by_class.is_none(),
        );
        let own = made.measures();
        // (An SP-GiST quad_point_ops build: the points so far, and whether one has a NaN.)
        let quad = crate::exec::dml::quad_point_index(&bix, self.ctx);
        let (mut points, mut nan) = (0usize, false);
        let counts = self.ctx;
        let mut sizes = crate::exec::rowsize::BuildSizes::default();
        let mut step = |dkey: &[u8], vals: &[Value], row: &[Value]| -> Result<()> {
            crate::exec::pgstat::count_returned(counts, t.oid, 1);
            entries += 1;
            progress.scanned(entries);
            sizes.row(t, &bix, vals, row, dkey, counts)?;
            if quad && let Some(v) = vals.first().filter(|v| !v.is_null()) {
                points += 1;
                nan |= crate::exec::dml::nan_point(v);
                if nan && points > crate::exec::dml::SPGIST_ROOT_POINTS {
                    return Err(crate::exec::dml::quadrant_error());
                }
            }
            if bix.by_class.is_some() {
                by_class.push(vals.to_vec());
            }
            made.row(t, ix, dkey, vals, counts.fmt())?;
            Ok(())
        };
        // (A table too big to model is measured in the same pass: its rows read and its keys
        // computed once.)
        progress.scanning();
        // (With workers, as max_parallel_maintenance_workers has it: `parbuild`.)
        // The parallel build makes the btree model during the merge for integer
        // keys, or from the workers' separate keys for other types.
        let ctx = self.ctx;
        let writes = (ix.method == "btree").then(|| crate::exec::sizing::heap_writes(t.oid, &ctx.sess.db)).flatten();
        let parallel = match ((measures && ix.method == "btree") || (writes.is_some() && ix.id != 0)) && !quad && bix.by_class.is_none() {
            true => match super::parbuild::index_workers(self, t, blocks.unwrap_or(0)) {
                // A modelled row-id heap of at least 64 KiB can amortize a linked
                // run even below the worker threshold. Keep small builds buffered.
                0 if measures || !t.has_rowid() || blocks.unwrap_or(0) < 8 => None,
                w => self.build_index_parallel(t, ix, &bix, w, &progress, if measures { None } else { writes }, given)?,
            },
            false => None,
        };
        // (A BRIN or GIN index measured in workers too, as PostgreSQL 18 builds them.)
        let parallel = match parallel {
            None if measures && matches!(ix.method.as_str(), "brin" | "gin") => match super::parbuild::index_workers(self, t, blocks.unwrap_or(0)) {
                0 => None,
                w => self.measure_am_parallel(t, ix, &bix, w, &progress)?,
            },
            p => p,
        };
        // (A parallel build reports its own scan's end and its load.)
        let serial = parallel.is_none();
        let mut model_keys = writes.map(|w| (w, Vec::new()));
        let mut par_counted = None;
        let mut par_tree = None;
        let mut measured = match parallel {
            Some(super::parbuild::ParBuilt::Measured(m)) => {
                if let Some(g) = given {
                    crate::exec::pgstat::count_returned(self.ctx, t.oid, g.rows.len() as i64);
                }
                Some(m)
            }
            Some(super::parbuild::ParBuilt::Modelled { rows, tuples, tree }) => {
                par_counted = Some((rows, tuples));
                model_keys = None;
                par_tree = tree.map(|b| *b);
                None
            }
            None if measures => self.measure_rows_with(t, Some(Some(ix.oid)), Some(&mut step), own)?,
            None => None,
        };
        let mut rows = 0usize;
        // (A modelled table's btree: its model from this pass's keys, not from a second read
        // of the rows: `sizing::btree_from_build`.)
        if measured.is_some() {
            model_keys = None;
        }
        if measured.is_none() && par_counted.is_none() {
            // (Only the columns its keys, predicate and INCLUDE columns read are decoded.)
            let mut cols = std::collections::HashSet::new();
            crate::exec::sizing::each_index_column(&bix, &mut |c| {
                cols.insert(c);
            });
            let need = (0..t.columns.len()).map(|i| cols.contains(&i)).collect();
            for r in self.scan_rows_need(t, need) {
                self.ctx.check()?;
                let (dkey, row) = r?;
                rows += 1;
                if let Some(vals) = index_values(&bix, &row, self)? {
                    step(&dkey, &vals, &row)?;
                    if let Some((_, keys)) = &mut model_keys {
                        keys.push((crate::exec::sizing::btree_key(t, &bix, vals, &row, ctx), dkey));
                    }
                }
            }
        }
        if serial {
            progress.scanned_all(entries);
        }
        // (PostgreSQL forms every heap row before its unique sort: one that can't be formed has failed by now.)
        if serial
            && let Some((pages, est)) = made.finish(self, t, ix, &bix)?
            && let Some(m) = &mut measured
        {
            crate::exec::sizing::btree_estimated(t.oid, ix.oid, est, &self.ctx.sess.db);
            m.set_pages(ix.oid, pages);
        }
        // (The upgrade's over rows that conflict, `building_unchecked`: new rows are checked all the same.)
        if !super::BUILD_UNCHECKED.with(std::cell::Cell::get)
            && let Some(key) = crate::exec::dml::class_duplicate(&bix, by_class, self.ctx)?
        {
            return Err(self.duplicate_key(t, &bix, &key, &ix.name));
        }
        sizes.finish(t, &bix, self.ctx)?;
        if serial {
            progress.loaded(entries);
        }
        let counted = par_counted.or_else(|| measured.is_none().then_some((rows, entries as usize)));
        let prebuilt = par_tree.or_else(|| model_keys.and_then(|(w, keys)| crate::exec::sizing::btree_from_build(t, &bix, keys, w, &ctx.sess.db)));
        self.note_index_built(t, ix)?;
        if let Some(m) = &measured
            && let Some((_, r)) = self.laid_out_rows.iter_mut().find(|(o, r)| *o == t.oid && r.rows.is_empty())
        {
            super::vacuum::RowMeasure::add(&mut r.measure, m);
        }
        self.index_built_from(t, ix, measured.clone(), counted, prebuilt)?;
        Ok(measured)
    }

    /// An index's entries were made from the rows the statement reads (the newest ones:
    /// `Txn::begin_latest_reads`): older snapshots, and this transaction's own when its
    /// snapshot doesn't see those rows, don't use it (`Txn::note_index_built`).
    pub(super) fn note_index_built(&self, t: &Table, ix: &Index) -> Result<()> {
        let fresh = !self.ctx.sess.db.catalog().indexes.get(&ix.oid).is_some_and(|b| b.id == ix.id);
        let stale = {
            let txn = self.ctx.txn.borrow();
            let start = crate::storage::keys::index_prefix(t.oid, 0);
            txn.isolation.txn_snapshot() && txn.snapshot_misses(&start, &crate::storage::keys::prefix_end(&start))?
        };
        self.ctx.txn.borrow_mut().note_index_built(ix.oid, fresh, stale);
        Ok(())
    }

    /// A rewrite of `t`'s rows from the newest ones (`Txn::adopt_latest`): true when the
    /// transaction's snapshot misses changes to them (it sees the rewrite's rows only).
    pub(super) fn adopt_latest(&self, t: &Table) -> Result<bool> {
        let start = crate::storage::keys::index_prefix(t.oid, 0);
        self.ctx.txn.borrow_mut().adopt_latest(&start, &crate::exec::toast::table_end(t.oid))
    }

    pub(super) fn duplicate_key(&self, t: &Table, bix: &BoundIndex, vals: &[Value], name: &str) -> Error {
        let detail = if crate::exec::dml::key_visible(t, bix, self.ctx) {
            crate::exec::dml::key_detail(t, bix, vals, self.ctx, "is duplicated.")
        } else {
            "Duplicate keys exist.".into()
        };
        Error::new(
            code::UNIQUE_VIOLATION,
            format!("could not create unique index \"{name}\""),
        )
        .detail(detail)
        .table(self.cat.schema_name(t.schema), &t.name)
        .constraint(name)
    }

    /// The same snapshot and TOAST resolution as table_rows, taking a batch of
    /// stored rows at a time before any rewrite expressions run. With each row's xmin and
    /// heap TID, as stored with it. `streams`: once they are more than may be held, the scan goes on after them.
    #[allow(clippy::type_complexity)]
    fn rewrite_input(&self, t: &Table, held: &mut Held, streams: bool) -> Result<(Vec<(Vec<u8>, Row)>, Vec<(u64, Option<(u32, u16)>)>, Option<crate::txn::TxnScan>)> {
        let mut scan = self.scan_rows(t).scan;
        let mut batch = crate::storage::batch::RowBatch::default();
        let (mut rows, mut headers) = (Vec::new(), Vec::new());
        let mut full = false;
        loop {
            if full && streams {
                // (None of them is kept: a slow expression would have them wait for as long as it takes.)
                held.now(0);
                return Ok((Vec::new(), Vec::new(), Some(self.scan_rows(t).scan)));
            }
            batch.clear();
            scan.fill_batch(&mut batch, 256)?;
            if batch.is_empty() {
                return Ok((rows, headers, None));
            }
            for i in 0..batch.len() {
                self.ctx.check()?;
                let (key, bytes) = batch.get(i);
                let row = crate::exec::scan::decode_table_row(t, bytes)?;
                full = held.add(rewrite_row_memory(&row));
                rows.push((key.to_vec(), row));
                let (xmin, tid, _) = crate::exec::scan::split_header_tid(bytes)?;
                headers.push((xmin, tid));
            }
        }
    }

    /// A rewrite of one column may keep the other columns' indexes when
    /// their values and the rows' keys stay the same. Only plain, valid
    /// btrees, and only arithmetic expressions which cannot consult the
    /// indexes or run another statement while the heap is being replaced.
    fn keep_entries(&self, old: &Table, new: &Table, col: usize, expr: &Expr) -> bool {
        if old.oid != new.oid || !old.has_rowid() || !new.has_rowid()
            || old.pkey_index.is_some() || new.pkey_index.is_some()
            || old.indexes.is_empty() || old.indexes != new.indexes
            || new.columns.iter().any(|c| c.dropped || c.generated.is_some() || c.missing.is_some())
        {
            return false;
        }
        let mut local = true;
        expr.walk(&mut |e| {
            let number = |t: &DataType| matches!(t, DataType::Int2 | DataType::Int4 | DataType::Int8
                | DataType::Float4 | DataType::Float8 | DataType::Numeric(_));
            local &= match e {
                Expr::Const(_, t) | Expr::Col(_, t) => number(t),
                Expr::Cast(_, from, to, _) => number(from) && number(to),
                Expr::Call(f, _, t) => number(t) && matches!(f.name, "random" | "+" | "-" | "*" | "/" | "%" | "abs" | "round" | "floor" | "ceil"),
                _ => false,
            };
        });
        // (As others see it: entries this transaction made itself are written again.)
        let committed = self.ctx.sess.db.catalog();
        local && old.indexes.iter().all(|&oid| self.cat.index(oid).is_some_and(|ix| {
            ix.valid && !ix.not_ready && ix.check_xmin == 0 && ix.method == "btree" && ix.predicate.is_none()
                && ix.id != 0 && committed.indexes.get(&oid).is_some_and(|prev| prev.id == ix.id && prev.valid)
                && ix.columns.iter().all(|c| matches!(c.key, IndexKey::Column(i) if i != col && i < old.columns.len()))
                && !ix.include.contains(&col)
        }))
    }

    /// Rewrite every row of `old` into the layout of `new` (re-keying and rebuilding all
    /// indexes). `f` maps an old row to a new one. (`reads`: it may read the table, `reads_tables`.)
    pub(super) fn rewrite(
        &mut self,
        old: &Table,
        new: &Table,
        reads: bool,
        f: impl Fn(Row) -> Result<Row>,
    ) -> Result<()> {
        self.rewrite_column(old, new, None, reads, f)
    }

    fn rewrite_column(
        &mut self,
        old: &Table,
        new: &Table,
        change: Option<(usize, &Expr)>,
        reads: bool,
        f: impl Fn(Row) -> Result<Row>,
    ) -> Result<()> {
        // (Its range deletion hides every row the transaction's snapshot saw.)
        self.adopt_latest(old)?;
        if new.oid != old.oid {
            self.adopt_latest(new)?;
        }
        let (mut held, streams) = (Held::new(self.ctx), self.can_stream_rewrite(old, new));
        let (mut rows, stored, rest) = self.rewrite_input(old, &mut held, streams)?;
        let mut room = Room { old: held.bytes(), held, made: 0, streams };
        if let Some(rest) = rest {
            return self.rewrite_streamed(old, new, change, reads, f, RowsLeft::Scan(rest));
        }
        // The rows keep their places in the heap: the rewrite PostgreSQL does too happens at
        // the end of the ALTER TABLE (ATRewriteTables), which lays the heap out afresh from
        // them. When this ALTER will (`rewrite_later`), they are laid out so here, as they are
        // written (`fresh`): read in heap order, written with their new heap TIDs, so the
        // end of the ALTER needn't read and stamp every row again (`laid_out`). Where it won't,
        // PostgreSQL doesn't write the rows at all: each keeps its xmin and heap TID (`stored`).
        let fresh = self.rewrites.contains(&new.oid);
        if fresh {
            crate::exec::sizing::in_heap_order(old, &mut rows, self.ctx);
        }
        // So it keeps its key as well, and the table's layout, row locks and indexes' shapes
        // are what they were.
        let stay = !fresh && new.oid == old.oid && old.has_rowid() && new.has_rowid();
        self.laid_out.retain(|(o, _)| *o != new.oid && *o != old.oid);
        self.laid_out_rows.retain(|(o, _)| *o != new.oid && *o != old.oid);
        let rekey = !stay && crate::exec::sizing::needs_rekey(old, &self.ctx.sess.db);
        let replacement = if fresh
            && change.is_some_and(|(i, e)| self.keep_entries(old, new, i, e))
            && !rekey && crate::exec::sizing::can_reuse_rowids(old.oid, rows.len(), &self.ctx.sess.db)
            && rows.is_sorted_by(|a, b| a.0 < b.0)
        {
            self.ctx.txn.borrow_mut().begin_heap_replacement(old.oid)?
        } else {
            None
        };
        let mut cat2 = self.cat.clone();
        // A scratch copy: oids it would give out aren't taken from the cluster's counter.
        cat2.oids = None;
        cat2.put_table(new.clone());
        let nt = Arc::new(new.clone());
        // (Its rows are made as the caller, its indexes' values as its owner: reindex_relation's.)
        let owner = self.index_operation(new);
        let bixs = owner.bound_indexes(&nt, Arc::new(cat2))?;
        let mut written = rekey.then(|| Vec::with_capacity(rows.len()));
        let invalid_nn = unchecked_not_nulls(new);
        let checked = |r| self.rewritten_row(new, &invalid_nn, f(r)?);
        if let Some(run) = replacement {
            crate::exec::dml::reset_heap(old, self.ctx)?;
            for i in 0..rows.len() {
                self.ctx.check()?;
                rows[i].1 = checked(std::mem::take(&mut rows[i].1))?;
                if room.full(&rows[i].1, 0) {
                    return self.rewrite_streamed(old, new, change, reads, f, RowsLeft::held(rows, i + 1, Some(run), room));
                }
            }
            crate::exec::sizing::estkeep::before_rewrite(old, self.ctx);
            crate::exec::sizing::rekey_rewrite(old, new, None, self.ctx);
            let (tids, live) = crate::exec::sizing::loaded_rewrite(new, &rows, self.ctx);
            crate::exec::toast::replace_heap(new, &rows, &tids, run, self.ctx)?;
            self.laid_out.push((new.oid, nt));
            self.laid_out_rows.push((new.oid, RewrittenRows { rows, live, measure: None, _held: Some(room.held) }));
            return Ok(());
        }
        // With new row ids the heap and all its index entries are fresh. (The old rows stay until all of the new ones are made: a
        // function called for one of them may read the table.)
        let entries = match self.rewrite_rows(new, &mut rows, stay, &checked, &bixs, &owner, written.as_mut(), &mut room)? {
            Ok(entries) => entries,
            Err(made) => {
                drop(stored);
                return self.rewrite_streamed(old, new, change, reads, f, RowsLeft::held(rows, made, None, room));
            }
        };
        if stay {
            crate::exec::dml::delete_table_entries(old, self.ctx)?;
        } else {
            crate::exec::dml::truncate_rows(old, self.ctx)?;
        }
        let failed = owner.failed();
        if let Some(p) = &mut self.passes {
            // (All of its indexes are computed anew: what an earlier pass's rows failed with doesn't count.)
            p.late.retain(|l| l.table != new.oid || !l.rows);
            p.late.extend(failed.map(|error| Late { table: new.oid, rows: true, error }));
        }
        // ATRewriteTables has drained the pending rewrites by the time it
        // materializes missing values or adopts a newer snapshot. It already
        // marked the new storage, but the old estimate is still here.
        if !stay {
            if fresh || self.ctx.txn.borrow().storage_new_here(old.oid) {
                crate::exec::sizing::estkeep::before_rewrite(old, self.ctx);
            }
            crate::exec::sizing::rekey_rewrite(old, new, written.as_deref(), self.ctx);
        }
        drop(written);
        // (The end of the ALTER's layout: `rewrite_heap_rows`.)
        let keep = fresh && new.has_rowid();
        let (tids, live) = if keep {
            crate::exec::sizing::loaded_rewrite(new, &rows, self.ctx)
        } else if fresh {
            (crate::exec::sizing::loaded(new, &rows, false, self.ctx), None)
        } else {
            (Vec::new(), None)
        };
        let ctx = self.ctx;
        // (Written again for a rewrite whose end lays them out: new versions, new files.)
        let renewed = ctx.txn.borrow().storage_new_here(new.oid);
        // (Keys with older versions don't go through the sink: its writes are fresh ones.)
        let direct = with_bulk_sink(ctx, new.has_rowid() && !stay, |sink| {
            let direct = sink && live.is_some() && entries.runs_ok(new, &bixs, ctx)?;
            let xid = ctx.txn.borrow_mut().cur_xid();
            let mut start = 0;
            let mut ends = entries.ends.iter();
            for (i, (dkey, nr)) in rows.iter_mut().enumerate() {
                let mut txn = ctx.txn.borrow_mut();
                if !direct {
                    for _ in 0..entries.counts[i] {
                        let end = *ends.next().expect("an entry for this row");
                        let key = &entries.data[start..end];
                        if sink {
                            txn.put_fresh_parts(key, dkey, &[])?;
                        } else {
                            txn.put(key.to_vec(), dkey.clone())?;
                        }
                        start = end;
                    }
                }
                let dkey = if keep { dkey.clone() } else { std::mem::take(dkey) };
                let (xid, tid) = match stored[i] {
                    _ if fresh || new.oid != old.oid => (xid, tids.get(i).copied()),
                    (xmin, tid) if stay && !renewed && xmin != 0 => (xmin, tid),
                    (_, tid) => (xid, tid),
                };
                if sink {
                    crate::exec::toast::put_new_row(new, dkey, nr, xid, tid, &mut txn)?;
                } else {
                    crate::exec::toast::put_row(new, dkey, nr, xid, tid, &mut txn)?;
                }
                if !keep {
                    *nr = Vec::new();
                }
            }
            Ok(direct)
        })?;
        if direct {
            entries.write_runs(bixs.len(), &rows[0].0, ctx)?;
        }
        drop(entries);
        if fresh {
            self.laid_out.push((new.oid, Arc::new(new.clone())));
        }
        if keep {
            self.laid_out_rows.push((new.oid, RewrittenRows { rows, live, measure: None, _held: Some(room.held) }));
        }
        Ok(())
    }

    /// Whether a rewrite of `old` as `new` too big to be held (`rewrite_memory`) can go row by row (`rewrite_streamed`): its end lays the
    /// heap out afresh, under new row ids or the same.
    fn can_stream_rewrite(&self, old: &Table, new: &Table) -> bool {
        self.rewrites.contains(&new.oid) && new.oid == old.oid && old.has_rowid() && new.has_rowid()
    }

    /// The rows of `scan`, which are in key order: as they come where that is the heap's order, else sorted by their places in it
    /// (`in_heap_order`), which the keys alone tell.
    fn in_order(&self, old: &Table, mut scan: crate::txn::TxnScan) -> Result<RowsLeft> {
        let mut keys: Vec<(Vec<u8>, usize)> = Vec::new();
        // (They stay in memory however many there are: a table whose places are known has no more than `sizing::max_versions`.)
        if crate::exec::sizing::needs_rekey(old, &self.ctx.sess.db) {
            for r in self.scan_rows(old).scan.raw() {
                self.ctx.check()?;
                keys.push((r?.0, keys.len()));
            }
            crate::exec::sizing::in_heap_order(old, &mut keys, self.ctx);
        }
        if keys.is_sorted_by_key(|k| k.1) {
            return Ok(RowsLeft::Scan(scan));
        }
        let mut place = vec![0u32; keys.len()];
        keys.iter().enumerate().for_each(|(i, k)| place[k.1] = i as u32);
        drop(keys);
        let mut sort = crate::exec::bytesort::ByteSort::new(crate::exec::workmem::rewrite_sort_memory(self.ctx), self.ctx)?;
        let mut places = place.into_iter();
        let mut push = |row: &Row| {
            let place = places.next().ok_or_else(|| crate::error::internal("a rewrite reads a row its first look at the keys didn't"))?;
            sort.push(&place.to_be_bytes(), [&crate::storage::row::encode_row(row), &[]])
        };
        let mut batch = crate::storage::batch::RowBatch::default();
        loop {
            batch.clear();
            scan.fill_batch(&mut batch, 256)?;
            if batch.is_empty() {
                return Ok(RowsLeft::Sorted(sort));
            }
            for i in 0..batch.len() {
                self.ctx.check()?;
                push(&crate::exec::scan::decode_table_row(old, batch.get(i).1)?)?;
            }
        }
    }

    /// `rewrite_column` of a table whose rows aren't held: each of `rest` is written before the next is read. The scan
    /// began before the old heap went and goes on reading it; where making a row may read the table too (`reads`), they are all made
    /// first, into a file. The indexes are built from the new one, as reindex_relation does: what one fails with comes after what a row fails with.
    fn rewrite_streamed(
        &mut self,
        old: &Table,
        new: &Table,
        change: Option<(usize, &Expr)>,
        reads: bool,
        f: impl Fn(Row) -> Result<Row>,
        mut rest: RowsLeft,
    ) -> Result<()> {
        use crate::exec::sizing;
        let (mut made, mut run) = (0, None);
        match &mut rest {
            RowsLeft::Held { made: n, run: r, .. } => {
                crate::exec::dml::REWRITES_SWITCHED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (made, run) = (*n, r.take());
            }
            RowsLeft::Sorted(_) | RowsLeft::New(_) => {}
            RowsLeft::Scan(_) => {
                let RowsLeft::Scan(scan) = rest else { unreachable!() };
                rest = self.in_order(old, scan)?;
            }
        }
        crate::exec::dml::REWRITES_STREAMED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.laid_out.retain(|(o, _)| *o != new.oid);
        self.laid_out_rows.retain(|(o, _)| *o != new.oid);
        let ctx = self.ctx;
        let invalid_nn = unchecked_not_nulls(new);
        let each = |rest: RowsLeft, put: &mut dyn FnMut(&[u8], Row) -> Result<()>| -> Result<()> {
            let mut rest = match rest {
                RowsLeft::Scan(scan) => scan,
                RowsLeft::Held { rows, mut held, .. } => {
                    for (i, (key, row)) in rows.into_iter().enumerate() {
                        ctx.check()?;
                        // (It is in the hands of `put` now, or gone.)
                        held.now(held.bytes() - rewrite_row_memory(&row));
                        put(&key, if i < made { row } else { self.rewritten_row(new, &invalid_nn, f(row)?)? })?;
                    }
                    return Ok(());
                }
                RowsLeft::New(mut file) => {
                    let end = file.mark()?;
                    let mut rows = file.read(0, end)?;
                    while let Some(row) = rows.next()? {
                        ctx.check()?;
                        put(&[], crate::storage::row::decode_row(row)?)?;
                    }
                    return Ok(());
                }
                RowsLeft::Sorted(sort) => {
                    return sort.each(|row| {
                        ctx.check()?;
                        put(&[], self.rewritten_row(new, &invalid_nn, f(crate::storage::row::decode_row(row)?)?)?)
                    });
                }
            };
            let mut batch = crate::storage::batch::RowBatch::default();
            loop {
                batch.clear();
                rest.fill_batch(&mut batch, 256)?;
                if batch.is_empty() {
                    return Ok(());
                }
                for i in 0..batch.len() {
                    ctx.check()?;
                    let (key, bytes) = batch.get(i);
                    put(key, self.rewritten_row(new, &invalid_nn, f(crate::exec::scan::decode_table_row(old, bytes)?)?)?)?;
                }
            }
        };
        if reads {
            let mut file = crate::exec::blockfile::BlockFile::create(ctx)?;
            each(rest, &mut |_, row| file.push(|b| crate::storage::row::encode_row_into(b, &row)))?;
            rest = RowsLeft::New(file);
        }
        let replacement = if made > 0 || reads {
            None
        } else if change.is_some_and(|(i, e)| self.keep_entries(old, new, i, e))
            && sizing::can_reuse_rowids(old.oid, if sizing::is_estimated(old.oid, &ctx.sess.db) { usize::MAX } else { 0 }, &ctx.sess.db)
        {
            ctx.txn.borrow_mut().begin_heap_replacement(old.oid)?
        } else {
            None
        };
        match (&run, &replacement) {
            // (The old rows went before the first was made.)
            (Some(_), _) => {}
            (None, Some(_)) => crate::exec::dml::reset_heap(old, ctx)?,
            (None, None) => crate::exec::dml::truncate_rows(old, ctx)?,
        }
        let replacement = run.or(replacement);
        sizing::estkeep::before_rewrite(old, ctx);
        if sizing::needs_rekey(old, &ctx.sess.db) {
            let layout = sizing::detach(old, &ctx.sess.db);
            ctx.txn.borrow_mut().rewriting(old.oid, layout);
        }
        sizing::rekey_rewrite(old, new, None, ctx);
        let reuses = replacement.is_some();
        if let Some(mut run) = replacement {
            let mut load = sizing::Loading::start(new, false, true);
            load.begin_estimate(ctx);
            let xid = ctx.txn.borrow_mut().cur_xid();
            each(rest, &mut |key, row| {
                let (len, _) = load.measure(key, &row, ctx);
                let tid = load.place(key, len);
                crate::exec::toast::append_row(new, key, &row, xid, tid, &mut run, &mut ctx.txn.borrow_mut())
            })?;
            ctx.txn.borrow_mut().finish_heap_replacement(run)?;
            load.finish(ctx);
        } else {
            self.stream_rows(new, Streamed::Rewrite, false, |put| {
                let mut logged = made;
                each(rest, &mut |_, row| {
                    // (Those made before are logged.)
                    match logged {
                        0 => crate::repl::log::rewrite_insert(new, &row, ctx)?,
                        _ => logged -= 1,
                    }
                    put(Stored::Row(row)).map(|_| ())
                })
            })?;
        }
        self.laid_out.push((new.oid, Arc::new(new.clone())));
        if reuses {
            return Ok(());
        }
        // (An earlier pass's rows failed for indexes that are all computed anew.)
        let before = match &mut self.passes {
            Some(p) => {
                p.late.retain(|l| l.table != new.oid || !l.rows);
                p.late.len()
            }
            None => 0,
        };
        // (Over the table as it is now, which the command puts into the catalog after this.)
        let was = self.cat.tables.get(&new.oid).cloned();
        self.cat.put_table(new.clone());
        let native = |ix: &Index| crate::ext::index_am::is_native(&self.cat, &ix.method);
        let indexes: Vec<Index> = new.indexes.iter().chain(&new.pkey_index).filter_map(|o| self.cat.index(*o).map(|i| (**i).clone())).filter(|ix| !native(ix)).collect();
        // (Their measures are kept there, and those of the indexes ALTER COLUMN TYPE makes again later.)
        self.laid_out_rows.push((new.oid, RewrittenRows { rows: Vec::new(), live: None, measure: None, _held: None }));
        let built = indexes.iter().try_for_each(|ix| self.build_index_from(new, ix, None).map(|_| ()));
        if let Some(was) = was {
            self.cat.put_table((*was).clone());
        }
        if let Some(p) = &mut self.passes {
            p.late[before..].iter_mut().for_each(|l| l.rows = true);
        }
        built
    }

    /// Row `r` as a rewrite writes it into `new`: with all of its columns, and none NULL that may not be.
    fn rewritten_row(&self, new: &Table, unchecked: &[usize], mut r: Row) -> Result<Row> {
        r.resize(new.columns.len(), Value::Null);
        for (i, c) in new.columns.iter().enumerate() {
            if c.not_null && !c.dropped && !unchecked.contains(&i) && r[i].is_null() {
                return Err(Error::new(code::NOT_NULL_VIOLATION, format!("column \"{}\" of relation \"{}\" contains null values", c.name, new.name))
                    .table(self.cat.schema_name(new.schema), &new.name)
                    .column(&c.name));
            }
        }
        Ok(r)
    }

    /// Map the rows in place and collect their index entries. The caller only
    /// stores them once every row has passed. A modelled heap also needs the
    /// old-to-new keys to move its existing rows and TOAST records. (`stay`: under the keys
    /// they have.) Err: the new rows and their entries take more than `room` after so many of them.
    #[allow(clippy::too_many_arguments)]
    fn rewrite_rows(
        &self,
        new: &Table,
        rows: &mut [(Vec<u8>, Row)],
        stay: bool,
        f: &impl Fn(Row) -> Result<Row>,
        bixs: &[BoundIndex],
        owner: &Operation,
        mut written: Option<&mut Vec<(Vec<u8>, Vec<u8>)>>,
        room: &mut Room,
    ) -> Result<std::result::Result<RewriteEntries, usize>> {
        let rowid_seq = rowid_sequence(new);
        let mut entries = RewriteEntries { data: Vec::new(), ends: Vec::new(), counts: Vec::with_capacity(rows.len()) };
        let mut indexes: Vec<_> = bixs.iter().map(|b| {
            let stores = crate::exec::scan::stores_entries(b) && !crate::ext::index_am::is_native(&self.cat, &b.index.method);
            let columns = if stores && b.predicate.is_none() && b.by_class.is_none() {
                b.keys.iter().map(|k| match k {
                    Expr::Col(i, _) if *i < new.columns.len() => Some(*i),
                    _ => None,
                }).collect::<Option<Vec<_>>>()
            } else {
                None
            };
            // A partial or nullable unique index may see few keys.
            let full = b.index.unique && columns.as_ref().is_some_and(|cols| {
                b.index.nulls_not_distinct || cols.iter().all(|&i| new.columns[i].not_null)
            });
            let seen = hashbrown::HashSet::with_capacity(if full { rows.len() } else { 0 });
            let dup = (b.index.unique && columns.is_none()).then(|| dup_colls(&self.cat, new, b));
            (b, stores, columns, dup, seen)
        }).collect();
        // (Of a unique index by a made operator class: every key.)
        let mut by_class: Vec<Vec<Vec<Value>>> = vec![Vec::new(); bixs.len()];
        for (made, (okey, row)) in rows.iter_mut().enumerate() {
            self.ctx.check()?;
            let nr = f(std::mem::take(row))?;
            let dkey = if stay {
                okey.clone()
            } else {
                let rowid = if new.has_rowid() {
                    Some(self.ctx.sess.db.nextval(&rowid_seq)?)
                } else {
                    None
                };
                data_key(new, &nr, rowid)
            };
            let before = entries.ends.len();
            for ((bix, stores, columns, dup, seen), all) in indexes.iter_mut().zip(&mut by_class) {
                let ix = &bix.index;
                if let Some(cols) = columns {
                    // A stored index has a nonzero id, so its unique key has the
                    // entry's collations and ends just before the data key suffix.
                    let start = entries.data.len();
                    let vals = || cols.iter().map(|&i| &nr[i]);
                    crate::exec::scan::index_entry_key_of(&mut entries.data, new, ix, vals(), &dkey, &bix.colls);
                    let end = entries.data.len();
                    if ix.unique && (ix.nulls_not_distinct || !vals().any(Value::is_null))
                        && !seen.insert(entries.data[start..end - (dkey.len() - 8)].to_vec())
                    {
                        let values: Vec<_> = vals().cloned().collect();
                        return Err(self.duplicate_key(new, bix, &values, &ix.name));
                    }
                    entries.ends.push(end);
                    continue;
                }
                let Some(vals) = owner.index_values(bix, &nr)? else {
                    continue;
                };
                if bix.by_class.is_some() {
                    all.push(vals.clone());
                } else if let Some(colls) = dup
                    && (ix.nulls_not_distinct || !vals.iter().any(Value::is_null))
                    && !seen.insert(index_value_prefix(new, ix, &vals, colls))
                {
                    return Err(self.duplicate_key(new, bix, &vals, &ix.name));
                }
                if *stores {
                    crate::exec::scan::index_entry_key_into(&mut entries.data, new, ix, &vals, &dkey, &bix.colls);
                    entries.ends.push(entries.data.len());
                }
            }
            crate::repl::log::rewrite_insert(new, &nr, self.ctx)?;
            if let Some(keys) = written.as_deref_mut() {
                keys.push((std::mem::take(okey), dkey.clone()));
            }
            let full = room.full(&nr, 2 * entries.data.len());
            *okey = dkey;
            *row = nr;
            entries.counts.push(entries.ends.len() - before);
            if full {
                return Ok(Err(made + 1));
            }
        }
        for (bix, keys) in bixs.iter().zip(by_class) {
            if let Some(key) = owner.class_duplicate(bix, keys)? {
                return Err(self.duplicate_key(new, bix, &key, &bix.index.name));
            }
        }
        Ok(Ok(entries))
    }

    /// Store `new`'s rows under the keys its layout gives them: by its primary key's
    /// values (`storage_pkey`), or by new row ids in their heap order; its indexes'
    /// entries are made again (a primary key keying the rows has none). Unlike `rewrite`
    /// the stored rows are kept as they are (xmin, heap TID), and so are their places in
    /// the modelled heap: only the keys change. Two rows with the same key values are a
    /// unique violation of the primary key. (`old`: the table as its models know it.)
    pub(super) fn relayout(&mut self, old: &Table, new: &Table) -> Result<()> {
        use crate::storage::keys::{index_prefix, prefix_end};
        // (Its rows keep their places, not a rewrite's layout: the ALTER's end lays them out.)
        self.laid_out.retain(|(o, _)| *o != new.oid);
        self.laid_out_rows.retain(|(o, _)| *o != new.oid);
        let start = index_prefix(new.oid, 0);
        let mut rows: Vec<(Vec<u8>, bytes::Bytes)> = self
            .ctx
            .txn
            .borrow()
            .scan(&start, &prefix_end(&start))
            .collect::<Result<_>>()?;
        crate::exec::sizing::in_heap_order(new, &mut rows, self.ctx);
        // (The models stay as they are, the rows' keys aside: nothing moves in the heap.)
        self.ctx.txn.borrow_mut().mark_rekeyed(new.oid);
        let saved = crate::exec::sizing::detach(old, &self.ctx.sess.db);
        // (A snapshot missing changes to the rows read: none it sees stays, not just those
        // read now.)
        if self.adopt_latest(new)? {
            crate::exec::dml::delete_table_entries(old, self.ctx)?;
        }
        let keys: Vec<Vec<u8>> = self
            .ctx
            .txn
            .borrow()
            .scan(&start, &crate::exec::toast::table_end(new.oid))
            .raw()
            .map(|e| e.map(|(k, _)| k))
            .collect::<Result<_>>()?;
        for k in keys {
            self.ctx.txn.borrow_mut().delete(k)?;
        }
        let mut cat2 = self.cat.clone();
        // A scratch copy: oids it would give out aren't taken from the cluster's counter.
        cat2.oids = None;
        cat2.put_table(new.clone());
        let nt = Arc::new(new.clone());
        // (Its rows are made as the caller, its indexes' values as its owner: reindex_relation's.)
        let owner = Operation::new(self.ctx, new.owner);
        let bixs = owner.bound_indexes(&nt, Arc::new(cat2))?;
        let rowid_seq = rowid_sequence(new);
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        let mut written = Vec::with_capacity(rows.len());
        for (okey, bytes) in rows {
            self.ctx.check()?;
            let row = crate::exec::scan::decode_table_row(new, &bytes)?;
            let dkey = if new.has_rowid() {
                let id = self.ctx.sess.db.nextval_by_one(new.oid, || rowid_seq.clone())?;
                data_key(new, &row, Some(id))
            } else {
                let cols = new.storage_pkey().cloned().unwrap_or_default();
                if let Some(&c) = cols.iter().find(|&&c| row[c].is_null()) {
                    let name = &new.columns[c].name;
                    return Err(Error::new(
                        code::NOT_NULL_VIOLATION,
                        format!("column \"{name}\" of relation \"{}\" contains null values", new.name),
                    )
                    .table(self.cat.schema_name(new.schema), &new.name)
                    .column(name));
                }
                let dkey = data_key(new, &row, None);
                // (Duplicates are keys equal under their collations, a nondeterministic one's
                // too: the key's entry prefix, not the data key's bytes.)
                let vals: Vec<Value> = cols.iter().map(|&c| row[c].clone()).collect();
                let pk = bixs.iter().find(|b| Some(b.index.oid) == new.pkey_index);
                let dup = match pk {
                    Some(pk) => index_value_prefix(new, &pk.index, &vals, &dup_colls(&self.cat, new, pk)),
                    None => dkey.clone(),
                };
                if !seen.insert(dup) {
                    if let Some(pk) = pk {
                        return Err(self.duplicate_key(new, pk, &vals, &pk.index.name));
                    }
                    return Err(crate::error::internal("primary key index not found"));
                }
                dkey
            };
            for bix in bixs.iter().filter(|b| crate::exec::scan::stores_entries(b) && !crate::ext::index_am::is_native(&self.cat, &b.index.method)) {
                if let Some(vals) = owner.index_values(bix, &row)? {
                    self.ctx
                        .txn
                        .borrow_mut()
                        .put(index_entry_key(new, &bix.index, &vals, &dkey, &bix.colls), dkey.clone())?;
                }
            }
            self.ctx.txn.borrow_mut().put(dkey.clone(), bytes.to_vec())?;
            written.push((okey, dkey));
        }
        crate::exec::sizing::reattach(new, saved, &written, &self.ctx.sess.db);
        crate::exec::sizing::gin_rekeyed(new, &written, &self.ctx.sess.db);
        Ok(())
    }

    /// ALTER TABLE SET / RESET gives `t` the options `opts`. Where that turns
    /// `roll_pk_clustered` on or off, its rows are laid out again with its primary key
    /// keying them or an index of its own. A partitioned table's partitions follow when the
    /// command names the option (`named`; not under ONLY). The table as it is then.
    pub(super) fn pk_clustered_change(
        &mut self,
        mut t: Table,
        opts: Vec<String>,
        named: bool,
    ) -> Result<Table> {
        let on = crate::catalog::pk_clustered_option(&opts);
        let was = t.pk_clustered();
        t.options = opts;
        let partitions = if named && t.partkey.is_some() && !self.only {
            self.cat.partitions(t.oid)
        } else {
            Vec::new()
        };
        if on == was && partitions.is_empty() {
            return Ok(t);
        }
        let pk = t.pkey_index.and_then(|i| self.cat.indexes.get(&i).cloned());
        if on && !was {
            if t.constraints.iter().any(|c| c.period == Some('p')) {
                return Err(pk_clustered_unusable(&t, "has a primary key WITHOUT OVERLAPS"));
            }
            let Some(pk) = &pk else {
                return Err(pk_clustered_unusable(&t, "has no primary key"));
            };
            if pk.columns.iter().any(|c| self.cat.made_order(c.opclass).is_some()) {
                return Err(pk_clustered_unusable(&t, "has a primary key by an operator class of its own"));
            }
            if t.constraints.iter().any(|c| c.kind.index() == Some(pk.oid) && c.deferrable) {
                return Err(pk_clustered_unusable(
                    &t,
                    &format!("has a deferrable primary key \"{}\"", pk.name),
                ));
            }
        }
        // The key keys the rows, or has entries of its own. (A partitioned table stores no
        // rows: its key just follows. A legacy table keyed by its key is already keyed.)
        if let Some(pk) = pk
            && t.pkey_unkeyed == on
        {
            let mut ix = (*pk).clone();
            if on {
                ix.id = 0;
            } else {
                ix.id = t.new_index_id(ix.oid);
            }
            t.pkey_unkeyed = !on;
            self.cat.put_index(ix);
            self.cat.put_table(t.clone());
            if t.partkey.is_none() {
                self.relayout(&t, &t)?;
            }
        }
        self.cat.put_table(t.clone());
        let set = format!("{}={on}", crate::catalog::PK_CLUSTERED);
        for p in partitions {
            let Some(part) = self.cat.tables.get(&p).map(|p| (**p).clone()) else {
                continue;
            };
            let mut popts: Vec<String> = part
                .options
                .iter()
                .filter(|o| !names_pk_clustered(std::slice::from_ref(o)))
                .cloned()
                .collect();
            if on {
                popts.push(set.clone());
            }
            if part.is_foreign() {
                continue;
            }
            let part = self.pk_clustered_change(part, popts, true)?;
            self.cat.put_table(part);
        }
        Ok(t)
    }

    /// The primary key of `t` went: the rows it keyed under `roll_pk_clustered` are going
    /// back to the default layout (the caller re-keys them), and the option with it.
    pub(super) fn pk_clustered_dropped(&self, t: &mut Table) {
        if t.pk_clustered() {
            t.options.retain(|o| !names_pk_clustered(std::slice::from_ref(o)));
        }
    }

    // ── CREATE TABLE AS / SELECT INTO / CREATE MATERIALIZED VIEW ──

    /// The rows of a utility statement's query (CREATE TABLE AS, SELECT INTO, a materialized
    /// view's creation and refresh), run as the executor runs any query: its Gathers start
    /// (`parallel_part::start`), their workers seen by other backends while it runs and each
    /// one's scans of the parts counted. Run without it, a Parallel Seq Scan under a Gather of
    /// two workers counted one scan of its table in pg_stat_user_tables where PostgreSQL's
    /// leader and workers count three. (pg_stat_statements counts no workers for a utility
    /// statement.)
    pub(super) fn run_query(&mut self, bq: &crate::sql::binder::BoundQuery) -> Result<Vec<crate::exec::Row>> {
        let alone = self.ctx.sess.settings.borrow().workers_alone();
        let mut workers = 0i64;
        let _launched = crate::exec::parallel_part::start(
            &bq.plan,
            &bq.perms.locks,
            self.ctx,
            false,
            alone,
            &mut workers,
            &bq.gathers,
            &bq.found,
        );
        collect(&bq.plan, self.ctx, None)
    }

    /// `run_query` for a command that writes the rows, of so many `columns`, once the query has ended.
    pub(super) fn run_query_held(&mut self, bq: &crate::sql::binder::BoundQuery, columns: usize) -> Result<HeldRows> {
        let alone = self.ctx.sess.settings.borrow().workers_alone();
        let mut workers = 0i64;
        let _launched = crate::exec::parallel_part::start(&bq.plan, &bq.perms.locks, self.ctx, false, alone, &mut workers, &bq.gathers, &bq.found);
        let mut held = HeldRows::new(self.ctx);
        crate::exec::run_each(&bq.plan, self.ctx, |mut r| {
            r.truncate(columns);
            held.push(r, self.ctx)
        })?;
        Ok(held)
    }

    /// `perms::locked` for a query that a command runs, whose catalog has the command's own changes:
    /// `bind` binds it over that, brought up to date first.
    pub(super) fn locked_query(&mut self, mut bq: crate::sql::binder::BoundQuery, mut bind: impl FnMut(&mut Self) -> Result<crate::sql::binder::BoundQuery>) -> Result<crate::sql::binder::BoundQuery> {
        let mut rounds = crate::sql::binder::perms::Rounds::default();
        while !crate::sql::binder::perms::lock(&bq.perms, self.ctx)? {
            rounds.again(self.ctx)?;
            self.refresh_catalog()?;
            bq = bind(self)?;
            bq.perms.bound_over(self.ctx.bound(self.ctx.catalog_version()));
        }
        Ok(bq)
    }

    pub(super) fn create_table_as(&mut self, s: &pb::CreateTableAsStmt) -> Result<String> {
        let into = s.into.as_ref().unwrap();
        let rv = into.rel.as_ref().unwrap();
        let matview = pb::ObjectType::try_from(s.objtype) == Ok(pb::ObjectType::ObjectMatview);
        let q = s.query.as_deref().unwrap();
        let mut b = self.query_binder();
        // WITH NO DATA isn't planned. A materialized view is created WITH NO DATA and then
        // refreshed, which plans its query: what fails then has taken the view's oids.
        // (The query is analyzed, then the target looked for, then the query planned: where the target can't be made, only the
        // first is done here.)
        let refused = !matches!(self.ctx.unheard(|| self.target_exists(rv, true)), Ok(false));
        let unplanned = into.skip_data || matview || refused;
        b.unplanned = unplanned;
        (b.persistent, b.transitions) = (matview, Transitions::Seen);
        let mark = self.ctx.txn.borrow().lock_mark();
        let mut bq = b.bind_statement(q)?;
        // Parse analysis locks what the query names, and reads it as it is then (`create_view`).
        crate::sql::binder::perms::lock_directly_named(&bq.perms, self.ctx)?;
        while self.moved_on() {
            drop(b);
            self.ctx.check()?;
            self.refresh_catalog()?;
            b = self.query_binder();
            b.unplanned = unplanned;
            (b.persistent, b.transitions) = (matview, Transitions::Seen);
            let was = std::mem::replace(&mut bq, b.bind_statement(q)?);
            if was.perms.locks != bq.perms.locks {
                self.ctx.txn.borrow_mut().release_locks_since(mark);
                crate::sql::binder::perms::lock_directly_named(&bq.perms, self.ctx)?;
            }
        }
        // (A stored query can't have them.)
        if matview && b.caller_vars_used {
            return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "materialized views may not be defined using bound parameters"));
        }
        // (By the path as it is after the wait.)
        if self.target_exists(rv, s.if_not_exists)? {
            return Ok(if matview { "CREATE MATERIALIZED VIEW".into() } else { "CREATE TABLE AS".into() });
        }
        if refused && !into.skip_data && !matview {
            // (Another took the target away meanwhile.)
            drop(b);
            b = self.query_binder();
            b.transitions = Transitions::Seen;
            bq = b.bind_statement(q)?;
        }
        // What the query names is locked: READ COMMITTED reads what the transactions waited for
        // committed (CREATE TABLE AS is analyzed, and those relations locked, before PostgreSQL takes
        // the snapshot it runs with). What lies under them is locked after it.
        self.ctx.txn.borrow_mut().refresh_read_committed_snapshot();
        let mut kept = self.ctx.txn.borrow().keep_snapshot();
        if !into.skip_data {
            // (`locked_query`, keeping the binder.)
            let mut rounds = crate::sql::binder::perms::Rounds::default();
            while !crate::sql::binder::perms::lock(&bq.perms, self.ctx)? {
                rounds.again(self.ctx)?;
                drop(b);
                self.refresh_catalog()?;
                b = self.query_binder();
                b.unplanned = matview;
                (b.persistent, b.transitions) = (matview, Transitions::Seen);
                bq = b.bind_statement(q)?;
                bq.perms.bound_over(self.ctx.bound(self.ctx.catalog_version()));
            }
            bq.check_perms(self.ctx)?;
        }
        let colnames = names(&into.col_names);
        if colnames.len() > bq.cols.len() {
            return Err(Error::new(
                code::SYNTAX_ERROR,
                "too many column names were specified",
            ));
        }
        let mut cols: Vec<OutCol> = bq.cols.to_vec();
        for (c, n) in cols.iter_mut().zip(&colnames) {
            c.name = n.clone();
        }
        let mut collations = Vec::with_capacity(cols.len());
        for (i, c) in cols.iter().enumerate() {
            let ty = if matches!(c.ty, DataType::Unknown) {
                DataType::Text
            } else {
                c.ty.clone()
            };
            // (The type's own said, where the column's domain has another: a column of a domain without a COLLATE has the domain's.)
            let other = || c.domain.filter(|_| ty.collatable()).and_then(|d| b.cat.typcollation(d));
            let own = || other().map(|_| ty.default_collation().unwrap_or("default").to_string());
            let coll = b.stored_collation(c, &ty, true).or_else(|e| {
                // (Where the call of a merged function has none its body does: it is taken from what is planned.)
                let planned = crate::sql::paths::colls::plan_col_collation(&bq.plan, i).ok_or(e)?;
                Ok::<_, Error>(Some(planned).filter(|n| ty.default_collation() != Some(n.as_str())))
            })?;
            collations.push(coll.or_else(own));
        }
        // (DefineRelation: who may make it there.)
        self.check_on_commit(into.on_commit, rv)?;
        let (schema, name) = self.create_target(rv)?;
        super::super::super::sql::binder::check_unique_names(
            cols.iter().map(|c| c.name.as_str()),
            |n| {
                Error::new(
                    code::DUPLICATE_COLUMN,
                    format!("column \"{n}\" specified more than once"),
                )
            },
        )?;
        for c in &cols {
            system_name(&c.name)?;
        }
        for c in &cols {
            super::objects::check_column_type(&c.name, &c.ty)?;
        }
        let spc = self.choose_tablespace(
            &into.table_space_name,
            false,
            rv.relpersistence == "t",
            None,
        )?;
        let oid = self.cat.alloc_oid();
        self.cat.set_rel_tablespace(oid, spc);
        self.register_on_commit(into.on_commit, oid);
        let mut t = Table {
            oid,
            schema,
            name: name.clone(),
            owner: self.me(),
            columns: cols
                .iter()
                .map(|c| {
                    let mut col = Column::new(
                        c.name.clone(),
                        if matches!(c.ty, DataType::Unknown) {
                            DataType::Text
                        } else {
                            c.ty.clone()
                        },
                    );
                    col.domain = c.domain;
                    col
                })
                .zip(collations)
                .map(|(mut col, coll)| {
                    col.collation = coll;
                    col
                })
                .collect(),
            pkey: None,
            pkey_index: None,
            pkey_unkeyed: false,
            indexes: Vec::new(),
            constraints: Vec::new(),
            next_index_id: 1,
            rowid_seq: None,
            // (RangeVarAdjustRelationPersistence: made in a temporary schema, it is
            // temporary.)
            temporary: rv.relpersistence == "t"
                || self
                    .cat
                    .schemas
                    .get(&schema)
                    .is_some_and(|s| s.name.starts_with("pg_temp")),
            unlogged: rv.relpersistence == "u",
            comment: None,
            rowtype: 0,
            rowarray: 0,
            toast: 0,
            toast_relname: None,
            toast_indname: None,
            rls: false,
            rls_force: false,
            of_type: 0,
            inherits: Vec::new(),
            partkey: None,
            partbound: None,
            options: heap_options(&into.options, &[], false)?,
            replident: None,
            foreign: None,
            detach_pending: false,
        };
        if matview && names_pk_clustered(&t.options) {
            return Err(pk_clustered_unusable(&t, "is a materialized view"));
        }
        // A materialized view's query as its rule has it, its names qualified. Its first contents are a REFRESH's
        // (RefreshMatViewByOid), made by its owner to be: that plans and runs the query as stored, the names in its
        // functions found in pg_catalog. (EXPLAIN ANALYZE runs the query as written, as EXPLAIN of a query.)
        let stored = match matview {
            true => {
                let names: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
                Some(self.store_view_query(q, &bq.cols, &names)?)
            }
            false => None,
        };
        let as_stored = stored.clone().filter(|_| !into.skip_data && self.ctx.instr.borrow().is_none());
        // The relation exists (with its row type, TOAST table and, for a materialized view,
        // its rule) before the query runs (intorel_startup), so a query failing then has
        // taken their oids.
        self.no_type_named(schema, &name)?;
        let (rowtype, rowarray) = self.cat.alloc_rowtype();
        self.cat.add_toast(&mut t);
        let rule = if matview { self.cat.alloc_oid() } else { 0 };
        // A large rule action goes to pg_rewrite's TOAST table (an oid for the value).
        if let Some(query) = &stored {
            let names: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
            let cat = Arc::new(self.cat.clone());
            if crate::sql::nodetree::view_rule_tree(self.ctx, &cat, query, &names)
                .is_some_and(|t| crate::sql::nodetree::rule_action_toasted(&t))
            {
                self.cat.alloc_oid();
            }
        }
        if !matview {
            (t.rowtype, t.rowarray) = (rowtype, rowarray);
        } else if !into.skip_data {
            // The refresh's new heap, which the query fills; then the query is planned.
            self.cat.rewrite_heap(&mut t, false);
            if as_stored.is_none() {
                bq = self.binder().bind_statement(q)?;
            }
        }
        if self.ctx.instr.borrow().is_some() {
            *self.ctx.explained.borrow_mut() = Some((bq.plan.clone(), bq.hidden_rtes));
        }
        if !into.skip_data && as_stored.is_none() {
            // (What lies under a view it reads is waited for only now: planned over it as it is.)
            bq = self.locked_query(bq, |me| me.binder().bind_statement(q))?;
            // (Not by a snapshot of a lock's: DDL's SHARE lock refreshes it.)
            self.ctx.txn.borrow_mut().restore_snapshot(kept.take());
        }
        // (A plain CREATE TABLE AS writes its rows as its query returns them: `stream_new_rows`.
        // So does CREATE MATERIALIZED VIEW. One WITH NO DATA has none, and one whose inserts a change stream logs
        // collects them: a record's description reads the table from the catalog, which holds it only after
        // the save below.)
        let stream = !into.skip_data && !matview && {
            // The first write assigns the XID and starts logical capture.
            self.ctx.txn.borrow_mut().cur_xid();
            !crate::repl::log::logs_inserts(&t, self.ctx)
        };
        let rows = if into.skip_data || stream {
            Vec::new()
        } else if matview {
            // (Bound before the view is there, whose name something else it reads may have; run once it is.)
            if let Some(query) = &as_stored {
                bq = self.as_owner(self.me(), |d| {
                    let bq = d.binder().bind_def(query)?;
                    let bq = d.locked_query(bq, |d| d.binder().bind_def(query))?;
                    d.ctx.txn.borrow_mut().restore_snapshot(kept.take());
                    Ok::<_, Error>(bq)
                })?;
            }
            Vec::new()
        } else {
            self.run_query(&bq)?
        };
        let mut n = rows.len();
        let tag = |n: usize| if into.skip_data && !s.is_select_into {
            if matview {
                "CREATE MATERIALIZED VIEW".to_string()
            } else {
                "CREATE TABLE AS".to_string()
            }
        } else {
            format!("SELECT {n}")
        };
        if let Some(query) = stored {
            let view = ViewDef {
                oid,
                schema,
                name: name.clone(),
                owner: t.owner,
                query,
                columns: t
                    .columns
                    .iter()
                    .map(|c| (c.name.clone(), c.ty.clone()))
                    .collect(),
                domains: t.columns.iter().map(|c| c.domain).collect(),
                collations: t.columns.iter().map(|c| c.collation.clone()).collect(),
                defaults: Vec::new(),
                default_oids: Vec::new(),
                materialized: true,
                check_option: None,
                storage: Some(Arc::new(t.clone())),
                old_deps: Vec::new(),
                rowtype,
                rowarray,
                rule,
                options: Vec::new(),
                populated: !into.skip_data,
                rowtype_cols: Vec::new(),
            };
            self.cat.put_view(view);
        } else {
            t.name = name;
            self.cat.put_table(t.clone());
        }
        // (Streamed before the save: the query reads the catalog as it was before the table, as
        // the collected rows' query did. PostgreSQL's runs at the command id before the one
        // intorel_startup's catalog rows take: a query over pg_class or pg_stat_user_tables
        // doesn't see the new table.)
        if stream {
            n = self.stream_new_rows(&t, &bq, Streamed::Inserts)? as usize;
        } else if matview && !into.skip_data {
            // (A materialized view's as its owner.)
            n = match &as_stored {
                Some(_) => self.as_owner(self.me(), |d| d.stream_new_rows(&t, &bq, Streamed::Frozen))?,
                None => {
                    let _owner = AsOwner::new(self.ctx.sess, self.me());
                    self.stream_new_rows(&t, &bq, Streamed::Frozen)?
                }
            } as usize;
        }
        self.save()?;
        if !stream && (!matview || into.skip_data) {
            self.write_new_rows(&t, rows, true)?;
        }
        Ok(tag(n))
    }

    /// ATRewriteTable: the rows copied into a new heap in the order a sequential scan of
    /// the old one reads them, each recording its new place.
    /// finish_heap_swap's reindex_relation after a rewrite: each index built anew measures
    /// it and its table (index_update_stats), where the swapped-in heap had no statistics.
    fn reindexed(&mut self, t: &Table) -> Result<()> {
        self.rewritten_check_xmin(t);
        // (The primary key's index too: `pkey_index`, apart from `indexes`. Measured in one
        // pass over the rows, `indexes_built`.)
        let ixs: Vec<Index> = t.indexes.iter().chain(t.pkey_index.iter()).filter_map(|o| self.cat.index(*o).map(|i| (**i).clone())).collect();
        // (From the rows its rewrite wrote and laid out, where the end of the ALTER kept that
        // layout: `laid_out_rows`.)
        let rows = self.laid_out_rows.iter().position(|(o, _)| *o == t.oid).map(|i| self.laid_out_rows.swap_remove(i).1);
        self.as_owner(t.owner, |d| d.indexes_built(t, &ixs, rows))
    }

    /// pg_index.indcheckxmin after index `oid` of `t` was built (index_build) or rebuilt
    /// (`reindex`, whether it was valid: reindex_index). A new index whose build found a
    /// broken HOT chain (`sizing::broken_hot_chain`) is one snapshots whose xmin isn't past
    /// this transaction's id don't use (`Index::check_xmin`); a rebuild that finds none clears
    /// that, and a rebuild of an invalid index that finds one sets it. (Not after a concurrent
    /// build, which waits out the older snapshots instead.)
    pub(super) fn check_xmin_after_build(&mut self, t: &Table, oid: u32, reindex: Option<bool>) -> Result<()> {
        let Some(ix) = self.cat.index(oid).map(|i| (**i).clone()) else { return Ok(()) };
        if reindex == Some(true) && ix.check_xmin == 0 {
            return Ok(());
        }
        let broken = crate::exec::sizing::broken_hot_chain(t, self.ctx)?;
        let x = match reindex {
            None | Some(false) if broken => self.ctx.txn.borrow_mut().xid(),
            None | Some(true) if broken => return Ok(()),
            _ => 0,
        };
        if x != ix.check_xmin {
            self.ctx.sess.db.index_since.note_check_xmin(x);
            self.cat.put_index(Index { check_xmin: x, ..ix });
        }
        Ok(())
    }

    /// A rewrite leaves no HOT chain (rewrite_heap_tuple clears the bits): reindex_relation's
    /// rebuilds clear every index's indcheckxmin.
    pub(super) fn rewritten_check_xmin(&mut self, t: &Table) {
        for ixo in t.indexes.iter().chain(t.pkey_index.iter()) {
            if let Some(ix) = self.cat.index(*ixo).filter(|ix| ix.check_xmin != 0).map(|i| (**i).clone()) {
                self.cat.put_index(Index { check_xmin: 0, ..ix });
            }
        }
    }

    /// `rewrite_heap_rows` of the newest rows; where the transaction's snapshot misses
    /// changes to them, every row and index entry written again (`rewrite`), so the rows it
    /// sees afterwards are the rewrite's (`adopt_latest`).
    fn rewrite_rows_latest(&mut self, t: &Table) -> Result<()> {
        if self.adopt_latest(t)? {
            self.rewrite(t, t, false, Ok)?;
        }
        // (Laid out by this ALTER's rewrite as it wrote them, from a table that reads as this
        // one does: columns and options the same.)
        let same = |l: &Table| l.options == t.options && serde_json::to_vec(&l.columns).ok() == serde_json::to_vec(&t.columns).ok();
        if self.laid_out.iter().any(|(o, l)| *o == t.oid && same(l)) {
            return Ok(());
        }
        // (Laid out again here: the rewrite's rows aren't the heap's to measure.)
        self.laid_out_rows.retain(|(o, _)| *o != t.oid);
        self.rewrite_heap_rows(t)
    }

    fn rewrite_heap_rows(&self, t: &Table) -> Result<()> {
        let mut rows = self.table_rows(t)?;
        crate::exec::sizing::in_heap_order(t, &mut rows, self.ctx);
        crate::exec::sizing::estkeep::before_rewrite(t, self.ctx);
        let tids = crate::exec::sizing::loaded(t, &rows, false, self.ctx);
        let keys: Vec<Vec<u8>> = rows.into_iter().map(|(k, _)| k).collect();
        crate::exec::sizing::stamp_tids(&keys, &tids, self.ctx)
    }

    /// Insert rows into a table with no indexes (fresh CTAS / matview storage); `logged`:
    /// into the change stream too (CREATE TABLE AS).
    /// CREATE TABLE AS's rows written as its query returns them (`exec::run_each_stored`), not
    /// collected first: through the transaction's sink, buffering row ids and lengths until
    /// the row count decides between a model and an estimate (`sizing::Loading`).
    /// A row of a source table laid out as the new one is, byte for byte
    /// (a scan's stored rows: the same columns, types and typmods in the same order, none dropped,
    /// virtual or generated), whose values are all in line and short (`TOAST_THRESHOLD`, each
    /// under 128 bytes: as `dml::StoredInsert` takes one), goes in as its stored values under a
    /// new header, not decoded and encoded again; any other row, decoded, as `write_rows_as`
    /// writes it. Run before the catalog holds the table (`create_table_as`), so nothing here
    /// reads it there; not where a change stream logs the table's inserts (its records'
    /// descriptions would). How many rows.
    fn stream_new_rows(&mut self, t: &Table, bq: &crate::sql::binder::BoundQuery, what: Streamed) -> Result<u64> {
        let alone = self.ctx.sess.settings.borrow().workers_alone();
        let mut workers = 0i64;
        let _launched = crate::exec::parallel_part::start(&bq.plan, &bq.perms.locks, self.ctx, false, alone, &mut workers, &bq.gathers, &bq.found);
        let ctx = self.ctx;
        debug_assert!(what == Streamed::Frozen || !crate::repl::log::logs_inserts(t, ctx), "a logged CREATE TABLE AS collects its rows");
        let stored_ok = !ctx.txn.borrow().serializable_tracked() && same_stored_layout(&bq.plan, t);
        self.stream_rows(t, what, stored_ok, |f| crate::exec::run_each_stored(&bq.plan, ctx, f))
    }

    /// A materialized view's rows, their query over: as `write_new_rows` writes them where they stayed in memory, else streamed out of
    /// their file.
    pub(super) fn write_held_rows(&self, t: &Table, held: HeldRows) -> Result<()> {
        match held.in_memory() {
            Ok((rows, _held)) => self.write_new_rows(t, rows, false),
            Err(held) => self
                .stream_rows(t, Streamed::Frozen, false, |f| {
                    held.each(|r| {
                        self.ctx.check()?;
                        f(Stored::Row(r)).map(|_| ())
                    })
                })
                .map(|_| ()),
        }
    }

    /// The rows `source` hands out written to `t`, new and empty (`stream_new_rows`). `stored_ok`: a stored row it offers may go in as it is.
    fn stream_rows(
        &self,
        t: &Table,
        what: Streamed,
        stored_ok: bool,
        source: impl FnOnce(&mut dyn FnMut(Stored<'_>) -> Result<bool>) -> Result<()>,
    ) -> Result<u64> {
        use std::collections::VecDeque;
        let ctx = self.ctx;
        let types: Vec<crate::types::DataType> = t.columns.iter().map(|c| c.ty.clone()).collect();
        let none = vec![false; types.len()];
        enum Input<'a> {
            Decoded(Row),
            Stored(&'a [u8]),
        }
        let mut shape = crate::storage::row::ShortTuple::default();
        // Keep only one queue of (row id, tuple length, stored byte count).
        // Zero bytes marks a decoded row: even an empty stored tuple starts
        // with its column count. Only decoded rows can have TOAST metadata.
        let mut pending = Vec::<(i64, usize, usize)>::new();
        let mut decoded = VecDeque::new();
        let model_limit = crate::exec::sizing::max_versions();
        // (The rows waiting for that are written before it once they take too much: each goes where the load places it, which is where
        // the model puts it. That is made at the end then, from `placed`: each row's id, length and out-of-line values' sizes, and TID.)
        let (mut held, mut out) = (Held::new(ctx), false);
        let mut placed: Vec<(i64, usize, Vec<crate::exec::sizing::NewExt>, Tid)> = Vec::new();
        let mut bytes = Vec::new();
        let mut ids = VecDeque::new();
        let mut n = 0u64;
        let mut load = crate::exec::sizing::Loading::start(t, what == Streamed::Frozen, true);
        let xid = ctx.txn.borrow_mut().cur_xid();
        let mut key = crate::storage::keys::index_prefix(t.oid, 0);
        let set_key = |key: &mut Vec<u8>, id| {
            key.truncate(8);
            crate::storage::keys::encode_index_int(key, id, false);
        };
        let start = key.clone();
        let mut head = Vec::with_capacity(31);
        head.push(crate::storage::row::ROW_HEADER_TID);
        crate::storage::sst::put_varint(&mut head, xid);
        let prefix = head.len();
        use crate::catalog::heapsim::Tid;
        use crate::txn::spill::FreshRun;
        let limit = ctx.sess.db.store.txn_spill_bytes().max(1) as u64;
        let mut write = |key: &[u8], input: Input<'_>, tid: Tid, run: &mut Option<FreshRun>| {
            if let Some(full) = run.take_if(|r| r.heap_full(limit)) {
                let mut txn = ctx.txn.borrow_mut();
                txn.finish_heap_run(full)?;
                *run = txn.load_heap_run()?;
            }
            match input {
                Input::Decoded(r) => {
                    let mut txn = ctx.txn.borrow_mut();
                    match run {
                        Some(out) => crate::exec::toast::append_row(t, key, &r, xid, tid, out, &mut txn),
                        None => crate::exec::toast::put_new_row(t, key.to_vec(), &r, xid, Some(tid), &mut txn),
                    }
                }
                Input::Stored(data) => {
                    head.truncate(prefix);
                    crate::storage::sst::put_varint(&mut head, tid.0 as u64);
                    crate::storage::sst::put_varint(&mut head, tid.1 as u64);
                    if let Some(out) = run {
                        head.extend_from_slice(data);
                        out.push_row(key, &head)
                    } else {
                        ctx.txn.borrow_mut().put_fresh_parts(key, &head, data)
                    }
                }
            }
        };
        let mut next = || -> Result<i64> {
            if ids.is_empty() {
                let mut v = Vec::with_capacity(1024);
                ctx.sess.db.nextval_by_one_n(t.oid, 1024, || rowid_sequence(t), &mut v)?;
                ids.extend(v);
            }
            Ok(ids.pop_front().expect("a batch of row ids"))
        };
        with_bulk_sink(ctx, true, |sink| {
            let mut run = None;
            // Keep the first batch until its row count decides between
            // modelling and estimating. Once past that batch, place each
            // new row immediately. None finishes a load that stayed small.
            let mut put = |input: Option<(i64, Input<'_>, usize)>| -> Result<()> {
                let tids;
                if let Some((id, row, len)) = input {
                    let (len, exts) = match &row {
                        Input::Decoded(r) => {
                            set_key(&mut key, id);
                            load.measure(&key, r, ctx)
                        }
                        Input::Stored(_) => (len, Vec::new()),
                    };
                    n += 1;
                    if out {
                        if matches!(row, Input::Stored(_)) {
                            set_key(&mut key, id);
                        }
                        let tid = load.place(&key, len);
                        match n <= model_limit as u64 {
                            true => placed.push((id, len, exts, tid)),
                            false => placed = Vec::new(),
                        }
                        return write(&key, row, tid, &mut run);
                    }
                    let full = held.add(48 + match &row {
                        Input::Decoded(r) => crate::exec::workmem::row_memory(r),
                        Input::Stored(data) => 2 * data.len(),
                    });
                    let size = match row {
                        Input::Decoded(r) => {
                            decoded.push_back((r, exts));
                            0
                        }
                        Input::Stored(data) => {
                            bytes.extend_from_slice(data);
                            data.len()
                        }
                    };
                    pending.push((id, len, size));
                    if pending.len() <= model_limit && !full {
                        return Ok(());
                    }
                    out = true;
                    if sink && !bytes.is_empty() {
                        run = ctx.txn.borrow_mut().load_heap_run()?;
                    }
                    load.begin_estimate(ctx);
                    tids = Vec::new();
                } else {
                    if out {
                        return Ok(());
                    }
                    // Only the small case needs the model's full keys and
                    // external values. It hands back all TIDs at once.
                    let mut rows = decoded.iter_mut();
                    let layouts = pending.iter().map(|&(id, len, size)| {
                        set_key(&mut key, id);
                        let exts = if size == 0 {
                            std::mem::take(&mut rows.next().expect("a decoded row").1)
                        } else {
                            Vec::new()
                        };
                        (smallvec::SmallVec::from_slice(&key), len, exts)
                    });
                    tids = crate::exec::sizing::Loading::model(t, what == Streamed::Frozen, layouts, ctx);
                }
                let mut data = &bytes[..];
                for (i, (id, len, size)) in std::mem::take(&mut pending).into_iter().enumerate() {
                    set_key(&mut key, id);
                    let tid = if tids.is_empty() { load.place(&key, len) } else { tids[i] };
                    let (row, exts) = if size == 0 {
                        let (row, exts) = decoded.pop_front().expect("a decoded row");
                        (Input::Decoded(row), exts)
                    } else {
                        let (row, rest) = data.split_at(size);
                        data = rest;
                        (Input::Stored(row), Vec::new())
                    };
                    if out && n <= model_limit as u64 {
                        placed.push((id, len, exts, tid));
                    }
                    write(&key, row, tid, &mut run)?;
                }
                debug_assert!(data.is_empty() && decoded.is_empty());
                bytes = Vec::new();
                decoded = VecDeque::new();
                held.now(0);
                Ok(())
            };
            source(&mut |st| {
                match st {
                    Stored::Bytes(b) if stored_ok && !crate::storage::toast::has_external(b) => {
                        // Skip the old xmin and TID. Longer headers go through
                        // the full parser so it still reports varint overflow.
                        let data = match crate::exec::scan::row_data_fast(b) {
                            Some(data) if b.len() - data.len() <= 11 => data,
                            _ => crate::exec::scan::row_data(b)?,
                        };
                        let mut pos = 0;
                        if crate::storage::sst::get_varint(data, &mut pos)? as usize != types.len() {
                            return Ok(false);
                        }
                        let Some(len) = shape.size(data, pos, &types, &none) else {
                            return Ok(false);
                        };
                        if len > crate::exec::sizing::TOAST_THRESHOLD {
                            return Ok(false);
                        }
                        #[cfg(debug_assertions)]
                        {
                            let vals = crate::storage::row::decode_row(data)?;
                            debug_assert_eq!(crate::exec::sizing::layout(t, &vals, ctx, &Default::default()).0, len, "a stored row's length");
                        }
                        put(Some((next()?, Input::Stored(data), len)))?;
                        crate::exec::dml::CTAS_STORED_ROWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        Ok(true)
                    }
                    Stored::Bytes(_) | Stored::Cols(..) => Ok(false),
                    Stored::Row(r) => {
                        put(Some((next()?, Input::Decoded(r), 0)))?;
                        Ok(true)
                    }
                }
            })?;
            put(None)?;
            if out && n <= model_limit as u64 {
                let mut key = start.clone();
                let layouts = placed.iter_mut().map(|(id, len, exts, _)| {
                    set_key(&mut key, *id);
                    (smallvec::SmallVec::from_slice(&key), *len, std::mem::take(exts))
                });
                let tids = crate::exec::sizing::Loading::model(t, what == Streamed::Frozen, layouts, ctx);
                let same = tids.iter().zip(&placed).all(|(a, b)| *a == b.3);
                debug_assert!(same, "the rows of {} written before its heap was modelled aren't where the model has them", t.name);
                if !same {
                    load.finish(ctx);
                }
            } else if out {
                load.finish(ctx);
            }
            if let Some(run) = run {
                ctx.txn.borrow_mut().finish_heap_run(run)?;
            }
            Ok(())
        })?;
        // (A heap swap copies existing versions.)
        if what != Streamed::Rewrite {
            crate::exec::pgstat::count_insert(ctx, t.oid, n as i64);
            crate::exec::pgstat::io_insert(ctx, t, n as i64, "bulkwrite");
        }
        Ok(n)
    }

    pub(super) fn write_new_rows(&self, t: &Table, rows: Vec<Row>, logged: bool) -> Result<()> {
        self.put_rows(t, rows, logged, None, true).map(|_| ())
    }

    /// CLUSTER's copy keeps the rows' xmins and returns the rows with their new keys,
    /// in storage order. Only a copy with no versions held for commit can use the sink.
    pub(super) fn write_rows_clustered(
        &self,
        t: &Table,
        rows: Vec<Row>,
        xmins: &[u64],
        bulk: bool,
    ) -> Result<(Vec<(Vec<u8>, Row)>, bool, Option<i32>)> {
        self.put_rows(t, rows, false, Some(xmins), bulk)
    }

    /// The heap's row ids taken at once. For CLUSTER (`xmins`), lay the heap out
    /// before writing where possible (`rewritten_given`), returning true then.
    fn put_rows(
        &self,
        t: &Table,
        rows: Vec<Row>,
        logged: bool,
        xmins: Option<&[u64]>,
        bulk: bool,
    ) -> Result<(Vec<(Vec<u8>, Row)>, bool, Option<i32>)> {
        let mut ids = Vec::with_capacity(rows.len());
        self.ctx.sess.db.nextval_by_one_n(t.oid, rows.len(), || rowid_sequence(t), &mut ids)?;
        let mut written = Vec::with_capacity(rows.len());
        for (r, id) in rows.into_iter().zip(ids) {
            written.push((data_key(t, &r, Some(id)), r));
        }
        // A heap swap copies existing versions. Only the other callers insert rows.
        if xmins.is_none() {
            crate::exec::pgstat::count_insert(self.ctx, t.oid, written.len() as i64);
        }
        crate::exec::pgstat::io_insert(self.ctx, t, written.len() as i64, "bulkwrite");
        // A bulk insert into the new heap; a materialized view's rows are frozen. Each row
        // records the heap TID it got (its ctid).
        let frozen = self.cat.views.get(&t.oid).is_some_and(|v| v.materialized);
        let (tids, laid, live) = if xmins.is_some() && bulk
            && let Some((tids, live)) = crate::exec::sizing::clustered_estimate(t, &written, self.ctx)?
        {
            (tids, true, Some(live))
        } else {
            let tids = crate::exec::sizing::loaded(t, &written, frozen, self.ctx);
            if xmins.is_some() && let Some(at) = crate::exec::sizing::rewritten_given(t, &written, self.ctx)? {
                (at, true, None)
            } else {
                (tids, false, None)
            }
        };
        let xid = self.ctx.txn.borrow_mut().cur_xid();
        with_bulk_sink(self.ctx, bulk, |sink| {
            let store = |i: usize, k: Vec<u8>, r: &Row, xmin: u64| {
                let tid = tids.get(i).copied();
                let mut txn = self.ctx.txn.borrow_mut();
                if sink {
                    crate::exec::toast::put_new_row(t, k, r, xmin, tid, &mut txn)
                } else {
                    crate::exec::toast::put_row(t, k, r, xmin, tid, &mut txn)
                }
            };
            if let Some(xmins) = xmins {
                for (i, (k, r)) in written.iter().enumerate() {
                    store(i, k.clone(), r, xmins[i])?;
                }
            } else {
                for (i, (k, r)) in written.drain(..).enumerate() {
                    store(i, k, &r, xid)?;
                    // CREATE TABLE AS logs its inserts. A refresh copies frozen rows.
                    if logged && !frozen {
                        crate::repl::log::insert(t, &r, self.ctx)?;
                    }
                }
            }
            Ok(())
        })?;
        Ok((written, laid, live))
    }

    /// heap_create_with_catalog's look for the name, once CREATE TABLE holds its parents' locks:
    /// another transaction may have taken it while they were waited for.
    fn name_free(&self, schema: u32, name: &str) -> Result<()> {
        if self.cat.relation_entry(schema, name).is_some() {
            return Err(Error::new(code::DUPLICATE_TABLE, format!("relation \"{name}\" already exists")));
        }
        self.no_type_named(schema, name)
    }

    // ── ALTER TABLE ──

    pub(super) fn alter_table(&mut self, s: &pb::AlterTableStmt) -> Result<String> {
        let rv = s.relation.as_ref().unwrap();
        let kind = pb::ObjectType::try_from(s.objtype).unwrap_or(pb::ObjectType::ObjectTable);
        match kind {
            pb::ObjectType::ObjectIndex => return self.alter_index(s),
            pb::ObjectType::ObjectSequence => return self.alter_sequence_cmds(s),
            pb::ObjectType::ObjectView | pb::ObjectType::ObjectMatview => {
                return self.alter_view(s, kind);
            }
            pb::ObjectType::ObjectType => return self.alter_composite(s),
            _ => {}
        }
        // AlterTableLookupRelation: the strongest lock its subcommands need, once the table is
        // known to be the current user's. (A view or an index: the commands for those, below.)
        let level = alter_level(&s.cmds);
        let found = self.open_locked(
            rv,
            |r| if matches!(r, Relation::Table(_)) { level } else { 0 },
            |d, r| match r {
                Relation::Table(t) => d.require_owner(t.owner, if t.is_foreign() { "foreign table" } else { "table" }, &t.name).map(drop),
                _ => Ok(()),
            },
        )?;
        let t = match found {
            Some(Relation::Table(t)) => t,
            None if s.missing_ok => {
                self.notice(format!(
                    "relation \"{}\" does not exist, skipping",
                    rv.relname
                ));
                return Ok(if kind == pb::ObjectType::ObjectForeignTable {
                    "ALTER FOREIGN TABLE".into()
                } else {
                    "ALTER TABLE".into()
                });
            }
            Some(_) if kind == pb::ObjectType::ObjectForeignTable => {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{}\" is not a foreign table", rv.relname),
                ));
            }
            // ALTER TABLE takes a view too, for what applies to one (ATSimplePermissions).
            Some(Relation::View(v)) if kind == pb::ObjectType::ObjectTable => {
                use pb::AlterTableType as A;
                let word = if v.materialized { "materialized view" } else { "view" };
                self.require_owner(v.owner, word, &v.name)?;
                for c in &s.cmds {
                    let Some(NodeEnum::AlterTableCmd(cmd)) = inner(c) else {
                        continue;
                    };
                    let sub = A::try_from(cmd.subtype).unwrap_or(A::Undefined);
                    let ok = if v.materialized {
                        matches!(
                            sub,
                            A::AtSetRelOptions
                                | A::AtResetRelOptions
                                | A::AtReplaceRelOptions
                                | A::AtChangeOwner
                                | A::AtSetTableSpace
                                | A::AtClusterOn
                                | A::AtDropCluster
                                | A::AtSetStatistics
                                | A::AtSetOptions
                                | A::AtResetOptions
                                | A::AtSetStorage
                                | A::AtSetCompression
                                | A::AtSetAccessMethod
                        )
                    } else {
                        matches!(
                            sub,
                            A::AtColumnDefault
                                | A::AtSetRelOptions
                                | A::AtResetRelOptions
                                | A::AtReplaceRelOptions
                                | A::AtChangeOwner
                        )
                    };
                    if !ok && let Some(action) = super::foreign::alter_action(sub) {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!(
                                "ALTER action {action} cannot be performed on relation \"{}\"",
                                v.name
                            ),
                        )
                        .detail(format!("This operation is not supported for {word}s.")));
                    }
                }
                self.alter_view(
                    s,
                    if v.materialized {
                        pb::ObjectType::ObjectMatview
                    } else {
                        pb::ObjectType::ObjectView
                    },
                )?;
                return Ok("ALTER TABLE".into());
            }
            // ALTER TABLE on an index: what applies to a table only fails as Postgres's
            // checks do (transformPartitionCmd, ATSimplePermissions).
            Some(Relation::Index(ix)) if kind == pb::ObjectType::ObjectTable => {
                use pb::AlterTableType as A;
                let partitioned = self
                    .cat
                    .index_table(ix.table)
                    .is_some_and(|t| t.partkey.is_some());
                for c in &s.cmds {
                    let Some(NodeEnum::AlterTableCmd(cmd)) = inner(c) else {
                        continue;
                    };
                    match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
                        A::AtAttachPartition if partitioned => {
                            return Err(Error::new(
                                code::INVALID_OBJECT_DEFINITION,
                                format!("\"{}\" is not a partitioned table", rv.relname),
                            ));
                        }
                        sub @ (A::AtDetachPartition | A::AtDetachPartitionFinalize) => {
                            let action = super::foreign::alter_action(sub).unwrap_or("DETACH PARTITION");
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                format!(
                                    "ALTER action {action} cannot be performed on relation \"{}\"",
                                    ix.name
                                ),
                            )
                            .detail(if partitioned {
                                "This operation is not supported for partitioned indexes."
                            } else {
                                "This operation is not supported for indexes."
                            }));
                        }
                        _ => {}
                    }
                }
                self.table(rv)?
            }
            // (RangeVarCallbackForAlterRelation: the owner, and then not a system catalog.)
            None if system::SysTable::lookup(Self::rv_schema(rv), &rv.relname, self.search_path())
                .is_some() =>
            {
                if !self.is_superuser() {
                    return Err(Error::new(
                        code::INSUFFICIENT_PRIVILEGE,
                        format!("must be owner of table {}", rv.relname),
                    ));
                }
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied: \"{}\" is a system catalog", rv.relname),
                ));
            }
            other => self.as_table(rv, other)?,
        };
        self.require_owner(
            t.owner,
            if t.is_foreign() { "foreign table" } else { "table" },
            &t.name,
        )?;
        if kind == pb::ObjectType::ObjectForeignTable && !t.is_foreign() {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("\"{}\" is not a foreign table", rv.relname),
            ));
        }
        self.not_others(t.schema, "alter")?;
        self.not_in_use(t.oid, "ALTER TABLE", &t.name)?;
        self.note_alter_locks(&t, &s.cmds, rv.inh)?;
        // The table as others left it once its locks are held (`lock_and_reread`).
        let t = self.reread(t.oid)?;
        let mut t = self.mine(&t)?;
        let orig = t.clone();
        // Several ALTER COLUMN TYPEs: their USINGs all read the row as it was, converted
        // in one rewrite.
        {
            use pb::AlterTableType as A;
            let kinds: Vec<A> = s
                .cmds
                .iter()
                .filter_map(|c| match inner(c) {
                    Some(NodeEnum::AlterTableCmd(cmd)) => {
                        Some(A::try_from(cmd.subtype).unwrap_or(A::Undefined))
                    }
                    _ => None,
                })
                .collect();
            if kinds.iter().filter(|k| **k == A::AtAlterColumnType).count() > 1
                && kinds
                    .iter()
                    .all(|k| matches!(k, A::AtAlterColumnType | A::AtDropColumn))
                && t.partkey.is_none()
                && t.inherits.is_empty()
                && self.cat.inheritors(t.oid).len() <= 1
            {
                self.combined_types = Some((Arc::new(Table::clone(&t)), Vec::new()));
            }
        }
        // (ATRewriteCatalogs: pass by pass, as written in each. A constraint may name a column the statement adds after it.)
        let mut cmds: Vec<&pb::AlterTableCmd> = (s.cmds.iter())
            .filter_map(|c| match inner(c) {
                Some(NodeEnum::AlterTableCmd(cmd)) => Some(&**cmd),
                _ => None,
            })
            .collect();
        cmds.sort_by_key(|c| alter_pass(c));
        let around = self.passes.replace(self.passes_of(&t, &cmds));
        for cmd in cmds {
            // ATPrepCmd: a partition pending detach takes nothing but FINALIZE.
            if t.detach_pending
                && t.partbound.is_some()
                && cmd.subtype != pb::AlterTableType::AtDetachPartitionFinalize as i32
            {
                return Err(super::partition::pending_detach_error(
                    format!("cannot alter partition \"{}\" with an incomplete detach", t.name),
                    None,
                ));
            }
            self.foreign_alter_check(&t, cmd)?;
            self.inh_precheck(&t, cmd, rv.inh)?;
            if !before_old_index_pass(cmd) {
                self.failed_in_pass()?;
            }
            // What ALTER COLUMN TYPE re-creates comes back before the later passes' work.
            if !self.type_rebuilds.is_empty() && !before_old_index_pass(cmd) {
                self.flush_type_rebuilds(Some(&mut t))?;
            }
            // (Those of other tables that read a field of its row type: before it gets another one.)
            if !self.row_readers.is_empty() && pb::AlterTableType::try_from(cmd.subtype).ok() == Some(pb::AlterTableType::AtAddColumn) {
                self.cat.put_table(Table::clone(&t));
                self.retype_relation_rows(&orig)?;
                self.store_row_readers(true)?;
            }
            let before = t.clone();
            self.only = !rv.inh;
            let r = self.alter_cmd(t, cmd);
            self.only = false;
            t = r?;
            self.inh_recurse(&before, &t, cmd, rv.inh)?;
        }
        if let Some((from, convs)) = self.combined_types.take()
            && !convs.is_empty()
        {
            self.store_reprints(&mut t)?;
            self.combined_rewrite(&from, &t, &convs)?;
        }
        self.flush_type_rebuilds(Some(&mut t))?;
        self.flush_stat_rebuilds(Some(&t))?;
        for n in std::mem::take(&mut self.merge_notices) {
            self.notice(n);
        }
        // (What the rewrites failed with: 18.6 comes to them only here.)
        let rewritten = self.rewritten_at_end(t.oid);
        if let Some(Late { error, .. }) = std::mem::replace(&mut self.passes, around).and_then(|p| p.late.into_iter().next()) {
            return Err(error);
        }
        self.ctx.txn.borrow_mut().rewritten();
        self.owner_before = (!rewritten && t.owner != orig.owner).then_some((t.oid, orig.owner));
        // The end of ATRewriteCatalogs: a TOAST table if the table now needs one; then the
        // rewrites (ATRewriteTables), the table's and those of inheritors the commands reached.
        self.cat.add_toast(&mut t);
        if !self.rewrites.is_empty()
            && self.cat.event_triggers.values().any(|e| e.event == "table_rewrite")
        {
            self.cat.put_table(Table::clone(&t));
        }
        let rewritten: Vec<(u32, bool)> = std::mem::take(&mut self.rewrites)
            .into_iter()
            .map(|oid| (oid, self.rewrite_why.iter().any(|w| w.0 == oid && w.1 & 4 != 0)))
            .collect();
        for &(oid, _) in &rewritten {
            self.fire_table_rewrite(oid)?;
            // (finish_heap_swap builds its indexes again: reindex_relation.)
            if let Some(r) = self.cat.tables.get(&oid).cloned() {
                for i in r.indexes.iter().chain(&r.pkey_index) {
                    self.note_lock(*i, lockmode::ACCESS_EXCLUSIVE)?;
                }
            }
            self.ctx.txn.borrow_mut().mark_new_storage(oid);
            let xmin = self.recent_xmin();
            if oid == t.oid {
                // The rewrite writes every value out: no column keeps a "missing" value
                // (atthasmissing goes off).
                if t.columns.iter().any(|c| c.missing.is_some()) {
                    if self.has_rows(&t)? {
                        let cur = t.clone();
                        self.rewrite(&cur, &cur, false, Ok)?;
                    }
                    for c in &mut t.columns {
                        c.missing = None;
                    }
                }
                self.cat.rewrite_heap(&mut t, false);
                self.set_frozen_xid(&t.clone(), xmin);
                self.rewrite_rows_latest(&t)?;
                self.reindexed(&t)?;
            } else if let Some(c) = self.cat.tables.get(&oid).cloned() {
                let mut c = (*c).clone();
                self.cat.add_toast(&mut c);
                self.cat.rewrite_heap(&mut c, false);
                self.set_frozen_xid(&c, xmin);
                self.rewrite_rows_latest(&c)?;
                self.reindexed(&c)?;
                self.cat.put_table(c);
            }
        }
        self.cat.put_table(t.into_table());
        // (Each index over a column of a new type or with other values, AT_REWRITE_COLUMN_REWRITE: its
        // exclusion constraint's rows as they are now. PostgreSQL looks after every rewrite, a new
        // column's or SET LOGGED's too, which leave the values as they are.)
        for (oid, changed) in rewritten {
            if let Some(t) = self.cat.tables.get(&oid).cloned() {
                self.rebuild_invalid_indexes(&t, true)?;
                for &i in t.indexes.iter().filter(|_| changed) {
                    self.check_exclusion(&t, i)?;
                }
            }
        }
        // Values of its row type stored elsewhere take its new columns.
        self.retype_relation_rows(&orig)?;
        self.store_row_readers(false)?;
        self.flush_stat_rebuilds(None)?;
        self.build_retyped()?;
        self.owner_before = None;
        self.save()?;
        Ok(if kind == pb::ObjectType::ObjectForeignTable {
            "ALTER FOREIGN TABLE".into()
        } else {
            "ALTER TABLE".into()
        })
    }

    /// The indexes a column's or an attribute's new type left to be built.
    pub(super) fn build_retyped(&mut self) -> Result<()> {
        if self.type_built.is_empty() && self.checks_again.is_empty() && self.retyped.is_empty() {
            return Ok(());
        }
        // (Functions are run for it, and a PL/pgSQL one sees the types of the transaction's catalog.)
        self.save()?;
        let built = std::mem::take(&mut self.type_built);
        for &(oid, i) in &built {
            if let Some(t) = self.cat.index_table(oid) {
                self.rebuild_if_invalid(&t, i)?;
                self.check_exclusion(&t, i)?;
            }
        }
        // (An exclusion constraint's: two rows that its new entries find equal.)
        for (oid, i) in built {
            let Some(t) = self.cat.tables.get(&oid).cloned() else { continue };
            if let Some(c) = t.constraints.iter().find(|c| matches!(c.kind, ConstraintKind::Exclusion { index, .. } if index == i)) {
                self.as_owner(self.owner_in_pass(&t), |d| d.validate_exclusion(&t, i, &c.name))?;
            }
        }
        self.check_retyped_keys()?;
        // (ATRewriteTables: after every pass.)
        for (table, con) in std::mem::take(&mut self.checks_again) {
            self.check_again(table, con)?;
        }
        Ok(())
    }

    pub(super) fn alter_cmd(&mut self, t: Mine, cmd: &pb::AlterTableCmd) -> Result<Mine> {
        t.change(|t| self.alter_cmd_unasked(t, cmd))
    }

    /// `alter_cmd` of a table whose owner needn't be asked: what a command does to the children on its own.
    pub(super) fn alter_cmd_unasked(&mut self, mut t: Table, cmd: &pb::AlterTableCmd) -> Result<Table> {
        use pb::AlterTableType as A;
        self.foreign_alter_check(&t, cmd)?;
        // A foreign table takes no primary key, unique, exclusion or foreign key constraint.
        if t.is_foreign() {
            match cmd.def.as_deref().and_then(inner) {
                Some(NodeEnum::Constraint(c)) => super::foreign::foreign_constraint_check(c)?,
                Some(NodeEnum::ColumnDef(cd)) if cmd.subtype == A::AtAddColumn as i32 => {
                    for c in &cd.constraints {
                        if let Some(NodeEnum::Constraint(c)) = inner(c) {
                            super::foreign::foreign_constraint_check(c)?;
                        }
                    }
                }
                _ => {}
            }
        }
        let col_idx = |t: &Table, name: &str| -> Result<usize> {
            t.column_index(name).ok_or_else(|| {
                Error::new(
                    code::UNDEFINED_COLUMN,
                    format!(
                        "column \"{name}\" of relation \"{}\" does not exist",
                        t.name
                    ),
                )
            })
        };
        // A typed table's columns follow its type (ALTER TYPE ... CASCADE changes them).
        if t.of_type != 0 && !self.typed_cascade {
            let typed = |msg: &str| Error::new(code::WRONG_OBJECT_TYPE, msg.to_string());
            match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
                A::AtAddColumn => return Err(typed("cannot add column to typed table")),
                A::AtDropColumn => return Err(typed("cannot drop column from typed table")),
                A::AtAlterColumnType => {
                    let loc = match cmd.def.as_deref().and_then(inner) {
                        Some(NodeEnum::ColumnDef(cd)) => cd.location,
                        _ => -1,
                    };
                    return Err(with_pos(
                        typed("cannot alter column type of typed table"),
                        loc,
                    ));
                }
                _ => {}
            }
        }
        match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
            A::AtAddOf => {
                let Some(NodeEnum::TypeName(tn)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                let comp = self.typed_table_type(tn).map_err(Error::without_position)?;
                if !t.inherits.is_empty() {
                    return Err(Error::new(code::WRONG_OBJECT_TYPE, "typed tables cannot inherit"));
                }
                let mismatch = |msg: String| Error::new(code::DATATYPE_MISMATCH, msg);
                let live: Vec<&crate::catalog::Column> = t.live_columns().map(|(_, c)| c).collect();
                for (k, (fname, fty)) in comp.fields.iter().enumerate() {
                    let Some(c) = live.get(k) else {
                        return Err(mismatch(format!("table is missing column \"{fname}\"")));
                    };
                    if c.name != *fname {
                        return Err(mismatch(format!(
                            "table has column \"{}\" where type requires \"{fname}\"",
                            c.name
                        )));
                    }
                    if c.ty != *fty {
                        return Err(mismatch(format!(
                            "table \"{}\" has different type for column \"{fname}\"",
                            t.name
                        )));
                    }
                }
                if let Some(c) = live.get(comp.fields.len()) {
                    return Err(mismatch(format!("table has extra column \"{}\"", c.name)));
                }
                t.of_type = comp.oid;
            }
            A::AtDropOf => {
                if t.of_type == 0 {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("\"{}\" is not a typed table", t.name),
                    ));
                }
                t.of_type = 0;
            }
            A::AtAddColumn => {
                let Some(NodeEnum::ColumnDef(cd)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                if t.column_index(&cd.colname).is_some() {
                    if cmd.missing_ok {
                        self.notice_code(
                            code::DUPLICATE_COLUMN,
                            format!(
                                "column \"{}\" of relation \"{}\" already exists, skipping",
                                cd.colname, t.name
                            ),
                        );
                        return Ok(t);
                    }
                    return Err(Error::new(
                        code::DUPLICATE_COLUMN,
                        format!(
                            "column \"{}\" of relation \"{}\" already exists",
                            cd.colname, t.name
                        ),
                    ));
                }
                let mut pending = Vec::new();
                let mut seqs = Vec::new();
                let old = t.clone();
                self.column_def(&mut t, cd, &mut pending, &mut seqs)?;
                let idx = t.columns.len() - 1;
                // Composite values of the row type stored elsewhere can't get a non-null
                // value for the new column (find_composite_type_dependencies).
                let c = &t.columns[idx];
                let valued = c.identity.is_some()
                    || c.generated.as_ref().is_some_and(|_| !c.virtual_gen)
                    || c.default.as_ref().is_some_and(|d| !d.sql.eq_ignore_ascii_case("null"));
                if valued
                    && t.partbound.is_none()
                    && let Some((tn, cn)) = self.column_using(t.rowtype)
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!(
                            "cannot alter table \"{}\" because column \"{tn}.{cn}\" uses its row type",
                            t.name
                        ),
                    ));
                }
                // A partition's identity column is its partitioned table's: same sequence.
                let shared = t.partbound.is_some() && t.columns[idx].identity.is_some();
                if shared
                    && let Some(parent) = t.inherits.first().and_then(|p| self.cat.tables.get(p).cloned())
                    && let Some(pc) = parent.column_index(&t.columns[idx].name).map(|j| parent.columns[j].clone())
                    && pc.identity.is_some()
                {
                    let own = t.columns[idx].seq;
                    seqs.retain(|s| Some(s.oid) != own);
                    t.columns[idx].identity = pc.identity.clone();
                    t.columns[idx].seq = pc.seq;
                }
                // A serial column that comes from a parent draws from the parent's sequence, and its NOT NULL comes after it
                // (`new_constraints_to_children`).
                let from_parent = cd.type_name.as_ref().and_then(serial_type).and_then(|_| self.serial_above(&t, &t.columns[idx].name));
                if let Some((default, seq)) = &from_parent {
                    let c = &mut t.columns[idx];
                    seqs.retain(|s| Some(s.oid) != c.seq);
                    pending.retain(|p| !matches!(p, Pending::NotNull { .. }));
                    (c.default, c.seq, c.not_null) = (Some(default.clone()), Some(*seq), false);
                }
                for sq in seqs {
                    self.cat.put_sequence(sq);
                }
                if t.is_foreign() && !cd.fdwoptions.is_empty() {
                    self.foreign_column_options(&mut t, &cd.colname, &cd.fdwoptions)?;
                }
                let before = Arc::new(self.cat.clone());
                self.cat.put_table(t.clone());
                let added = super::stored::Change::AddColumn(t.oid, t.columns[idx].name.clone());
                self.follow_renames(&before, &[added])?;
                self.fill_new_column(&old, &mut t, idx)?;
                if from_parent.is_some() {
                    // (Which the parent's column owns.)
                    t.columns[idx].seq = None;
                }
                // The rows' new values are of the column's domain: checked
                // (ATRewriteTable's domain constraint checks).
                if t.columns[idx].domain.is_some() {
                    let nt = Arc::new(t.clone());
                    if let Some(d) = self.domain_checks_of(&nt, idx)? {
                        for (_, row) in self.table_rows(&t)? {
                            d.check(row.get(idx).unwrap_or(&Value::Null), self.ctx)?;
                        }
                    }
                }
                t = self.apply_pending(t, pending, true)?;
            }
            A::AtDropColumn => {
                let Some(idx) = t.column_index(&cmd.name) else {
                    if matches!(cmd.name.as_str(), "tableoid" | "ctid" | "xmin" | "cmin" | "xmax" | "cmax") {
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            format!("cannot drop system column \"{}\"", cmd.name),
                        ));
                    }
                    if cmd.missing_ok {
                        self.notice(format!(
                            "column \"{}\" of relation \"{}\" does not exist, skipping",
                            cmd.name, t.name
                        ));
                        return Ok(t);
                    }
                    return Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!(
                            "column \"{}\" of relation \"{}\" does not exist",
                            cmd.name, t.name
                        ),
                    )
                    .routine_at("ATExecDropColumn", 9326));
                };
                let cascade = cmd.behavior == pb::DropBehavior::DropCascade as i32;
                t = self.drop_column(t, idx, cascade)?;
            }
            A::AtColumnDefault => {
                let idx = col_idx(&t, &cmd.name)?;
                if t.columns[idx].identity.is_some() {
                    let e = Error::new(
                        code::SYNTAX_ERROR,
                        format!(
                            "column \"{}\" of relation \"{}\" is an identity column",
                            cmd.name, t.name
                        ),
                    );
                    return Err(if cmd.def.is_some() {
                        e
                    } else {
                        e.hint("Use ALTER TABLE ... ALTER COLUMN ... DROP IDENTITY instead.")
                    });
                }
                if t.columns[idx].generated.is_some() {
                    let e = Error::new(
                        code::SYNTAX_ERROR,
                        format!(
                            "column \"{}\" of relation \"{}\" is a generated column",
                            cmd.name, t.name
                        ),
                    );
                    return Err(if cmd.def.is_some() {
                        e.hint("Use ALTER TABLE ... ALTER COLUMN ... SET EXPRESSION instead.")
                    } else if !t.columns[idx].virtual_gen {
                        e.hint("Use ALTER TABLE ... ALTER COLUMN ... DROP EXPRESSION instead.")
                    } else {
                        e
                    });
                }
                match cmd.def.as_deref() {
                    Some(e) => {
                        let ty = t.columns[idx].ty.clone();
                        // (ATExecColumnDefault cooks it without the query text: no position.)
                        self.check_default(e, &ty, t.columns[idx].domain, &cmd.name)
                            .map_err(|e| e.without_position())?;
                        // (SET DEFAULT NULL removes the default: a NULL constant isn't stored.)
                        t.columns[idx].default = if t.columns[idx].domain.is_none()
                            && self.is_null_default(e, &ty)
                        {
                            None
                        } else {
                            Some(self.store_column_default(e, &ty, t.columns[idx].domain, &cmd.name)?)
                        };
                        // A new pg_attrdef row replaces the old.
                        t.columns[idx].def_oid = self.cat.alloc_oid();
                    }
                    None => {
                        // Dropping the pg_attrdef row is what sql_drop triggers see.
                        if t.columns[idx].default.is_some() {
                            use crate::catalog::depend::{ATTRDEF, flag};
                            super::event_trigger::note_dropped(
                                &self.cat,
                                &[((ATTRDEF, t.columns[idx].def_oid, 0), flag::ORIGINAL)],
                            );
                        }
                        t.columns[idx].default = None
                    }
                }
            }
            A::AtSetNotNull => {
                let idx = col_idx(&t, &cmd.name)?;
                // A NO INHERIT one can't become inherited by recursing.
                if !self.only
                    && let Some(k) = t.constraints.iter().find(|k| {
                        k.no_inherit && matches!(k.kind, ConstraintKind::NotNull { column } if column == idx)
                    })
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!(
                            "cannot change NO INHERIT status of NOT NULL constraint \"{}\" on relation \"{}\"",
                            k.name, t.name
                        ),
                    ));
                }
                // An inherited one is the table's own too then, no more; a NOT VALID one of its own gets validated.
                let mut invalid = false;
                if let Some(c) = t.constraints.iter_mut().find(|c| matches!(c.kind, ConstraintKind::NotNull { column } if column == idx)) {
                    invalid = c.islocal && !c.validated;
                    c.islocal = true;
                    if !invalid {
                        return Ok(t);
                    }
                }
                // (ONLY of a table with children: they needn't have it.)
                let no_inherit = self.only && t.partkey.is_none() && !invalid && !self.cat.children(t.oid).is_empty();
                if !t.columns[idx].not_null || invalid {
                    t = self.apply_pending(
                        t,
                        vec![Pending::NotNull {
                            col: idx,
                            name: None,
                            no_inherit,
                            not_valid: false,
                            table_level: false,
                        }],
                        true,
                    )?;
                }
            }
            A::AtDropNotNull => {
                let idx = col_idx(&t, &cmd.name)?;
                if t.columns[idx].identity.is_some() {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        format!(
                            "column \"{}\" of relation \"{}\" is an identity column",
                            cmd.name, t.name
                        ),
                    ));
                }
                not_null_droppable(&self.cat, &t, idx)?;
                t.columns[idx].not_null = false;
                t.constraints.retain(
                    |c| !matches!(c.kind, ConstraintKind::NotNull { column } if column == idx),
                );
            }
            A::AtAlterColumnType => {
                // (ATPrepAlterColumnType: a system column can't change, at the type.)
                if t.column_index(&cmd.name).is_none()
                    && matches!(cmd.name.as_str(), "tableoid" | "ctid" | "xmin" | "cmin" | "xmax" | "cmax")
                {
                    let loc = match cmd.def.as_deref().and_then(inner) {
                        Some(NodeEnum::ColumnDef(cd)) => cd.location,
                        _ => -1,
                    };
                    return Err(with_pos(
                        Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            format!("cannot alter system column \"{}\"", cmd.name),
                        ),
                        loc,
                    ));
                }
                let idx = col_idx(&t, &cmd.name)?;
                let Some(NodeEnum::ColumnDef(cd)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                if t.is_foreign() && cd.raw_default.is_some() {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("\"{}\" is not a table", t.name),
                    ));
                }
                if t.columns[idx].virtual_gen
                    && let Some(tn) = cd.type_name.as_ref()
                    && resolve_type_name(&self.cat, self.search_path(), tn)?.1.is_some()
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!(
                            "virtual generated column \"{}\" cannot have a domain type",
                            cmd.name
                        ),
                    ));
                }
                if t.columns[idx].generated.is_some() && cd.raw_default.is_some() {
                    return Err(with_pos(
                        Error::new(
                            code::INVALID_COLUMN_DEFINITION,
                            "cannot specify USING when altering type of generated column",
                        )
                        .detail(format!("Column \"{}\" is a generated column.", cmd.name)),
                        cd.location,
                    ));
                }
                let was = t.clone();
                t = self.alter_column_type(t, idx, cd)?;
                self.rebuild_column_statistics(&was, idx)?;
                // The column's statistics, and those of indexes rebuilt over it, go.
                let name = t.columns[idx].name.clone();
                let mut rels = vec![t.oid];
                for i in t.indexes.iter().chain(&t.pkey_index) {
                    if self.cat.indexes.get(i).is_some_and(|ix| {
                        ix.columns.iter().any(|c| match &c.key {
                            IndexKey::Column(k) => *k == idx,
                            IndexKey::Expr(e) => view_mentions(&e.sql, &name),
                        }) || ix.include.contains(&idx)
                            || ix
                                .predicate
                                .as_ref()
                                .is_some_and(|p| view_mentions(&p.sql, &name))
                    }) {
                        rels.push(*i);
                    }
                }
                for r in rels {
                    if let Some(rows) = self.cat.colstats.get_mut(&r) {
                        let rows = Arc::make_mut(rows);
                        rows.retain(|s| r != t.oid || s.attnum != idx as i16 + 1);
                        if r != t.oid {
                            rows.clear();
                        }
                    }
                }
            }
            A::AtAddConstraint => {
                let Some(NodeEnum::Constraint(c)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                if !c.indexname.is_empty() {
                    return self.add_index_constraint(t, c);
                }
                // An index-backed one's name is its index's: a relation of the name is the
                // clash reported.
                if !c.conname.is_empty()
                    && matches!(
                        pb::ConstrType::try_from(c.contype),
                        Ok(pb::ConstrType::ConstrPrimary | pb::ConstrType::ConstrUnique | pb::ConstrType::ConstrExclusion)
                    )
                    && self.cat.name_taken(t.schema, &c.conname)
                {
                    return Err(Error::new(
                        code::DUPLICATE_TABLE,
                        format!("relation \"{}\" already exists", c.conname),
                    ));
                }
                // (A CHECK's expression is read first, and it may merge into an inherited one; a NOT NULL's column is, and what it
                // has: `apply_pending`.)
                let read_first = [pb::ConstrType::ConstrCheck as i32, pb::ConstrType::ConstrNotnull as i32].contains(&c.contype);
                if !c.conname.is_empty() && !read_first && t.constraints.iter().any(|x| x.name == c.conname)
                {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "constraint \"{}\" for relation \"{}\" already exists",
                            c.conname, t.name
                        ),
                    ));
                }
                // A primary key's columns are made NOT NULL first (a missing one is
                // reported as ALTER COLUMN would).
                if c.contype == pb::ConstrType::ConstrPrimary as i32
                    && c.indexname.is_empty()
                    && let Some(k) = names(&c.keys).into_iter().find(|k| t.column_index(k).is_none())
                {
                    return Err(Error::new(
                        code::UNDEFINED_COLUMN,
                        format!("column \"{k}\" of relation \"{}\" does not exist", t.name),
                    ));
                }
                if let Some(p) = self.table_constraint(&t, c, None)? {
                    t = self.apply_pending(t, vec![p], true)?;
                }
            }
            A::AtDropConstraint => {
                let cascade = cmd.behavior == pb::DropBehavior::DropCascade as i32;
                t = self.drop_constraint(t, &cmd.name, cmd.missing_ok, cascade)?;
            }
            A::AtValidateConstraint => {
                let Some(i) = t.constraints.iter().position(|c| c.name == cmd.name) else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!(
                            "constraint \"{}\" of relation \"{}\" does not exist",
                            cmd.name, t.name
                        ),
                    ));
                };
                if !matches!(
                    t.constraints[i].kind,
                    ConstraintKind::Check { .. }
                        | ConstraintKind::ForeignKey { .. }
                        | ConstraintKind::NotNull { .. }
                ) {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!(
                            "cannot validate constraint \"{}\" of relation \"{}\"",
                            cmd.name, t.name
                        ),
                    )
                    .detail("This operation is not supported for this type of constraint."));
                }
                if !t.constraints[i].enforced {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cannot validate NOT ENFORCED constraint",
                    ));
                }
                if !t.constraints[i].validated {
                    match t.constraints[i].kind.clone() {
                        ConstraintKind::Check { expr, .. } => {
                            self.validate_check(&t, &cmd.name, &expr)?;
                        }
                        ConstraintKind::ForeignKey {
                            columns,
                            ref_table,
                            ref_columns,
                            match_full,
                            ..
                        } => {
                            let parent = self
                                .cat
                                .tables
                                .get(&ref_table)
                                .cloned()
                                .ok_or_else(|| crate::error::internal("parent"))?;
                            // (ATExecValidateConstraint: ROW SHARE on the referenced table.)
                            self.validate_fk_locking(
                                &t,
                                &parent,
                                &columns,
                                &ref_columns,
                                &cmd.name,
                                match_full,
                                t.constraints[i].is_period(),
                                lockmode::ROW_SHARE,
                            )?;
                        }
                        ConstraintKind::NotNull { column } => {
                            self.check_not_null(&t, column)?;
                        }
                        _ => {}
                    }
                    t.constraints[i].validated = true;
                    // QueueFKConstraintValidation: the constraints derived from a foreign
                    // key for a partitioned referenced table's partitions are valid with it.
                    if matches!(t.constraints[i].kind, ConstraintKind::ForeignKey { .. }) {
                        let mut done = vec![t.constraints[i].oid];
                        loop {
                            let more: Vec<usize> = (0..t.constraints.len())
                                .filter(|k| {
                                    done.contains(&t.constraints[*k].parent)
                                        && !done.contains(&t.constraints[*k].oid)
                                })
                                .collect();
                            if more.is_empty() {
                                break;
                            }
                            for k in more {
                                t.constraints[k].validated = true;
                                done.push(t.constraints[k].oid);
                            }
                        }
                        // (Its partitions' too, whose rows were read with it: the partitioned ones come before theirs.)
                        for p in self.cat.inheritors(t.oid).into_iter().skip(1).filter(|_| t.partkey.is_some()) {
                            let Some(mut part) = self.cat.tables.get(&p).map(|p| (**p).clone()) else { continue };
                            let mut changed = false;
                            for c in &mut part.constraints {
                                if done.contains(&c.parent) {
                                    changed |= !c.validated;
                                    c.validated = true;
                                    done.push(c.oid);
                                }
                            }
                            if changed {
                                self.cat.put_table(part);
                            }
                        }
                    }
                }
            }
            A::AtAddIdentity | A::AtDropIdentity | A::AtSetIdentity if t.partbound.is_some() => {
                return Err(Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    match A::try_from(cmd.subtype) {
                        Ok(A::AtAddIdentity) => "cannot add identity to a column of a partition",
                        Ok(A::AtDropIdentity) => {
                            "cannot drop identity from a column of a partition"
                        }
                        _ => "cannot change identity column of a partition",
                    },
                ));
            }
            A::AtAddIdentity => {
                let idx = col_idx(&t, &cmd.name)?;
                let Some(NodeEnum::Constraint(c)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                let ty = t.columns[idx].ty.clone();
                // (The sequence's CREATE checks the type: DefineSequence.)
                if !matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8) {
                    return Err(Error::new(
                        code::INVALID_PARAMETER_VALUE,
                        "identity column type must be smallint, integer, or bigint",
                    ));
                }
                let seq = self.owned_sequence(&t, &cmd.name, idx, &ty, &c.options)?;
                if let Some(k) = t.constraints.iter().find(|k| {
                    !k.validated && matches!(k.kind, ConstraintKind::NotNull { column } if column == idx)
                }) {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!("incompatible NOT VALID constraint \"{}\" on relation \"{}\"", k.name, t.name),
                    )
                    .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
                }
                // The sequence is made first (transformAlterTableStmt), then checked.
                if !t.columns[idx].not_null {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "column \"{}\" of relation \"{}\" must be declared NOT NULL before identity can be added",
                            cmd.name, t.name
                        ),
                    ));
                }
                if t.columns[idx].identity.is_some() {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "column \"{}\" of relation \"{}\" is already an identity column",
                            cmd.name, t.name
                        ),
                    ));
                }
                if t.columns[idx].default.is_some() || t.columns[idx].generated.is_some() {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "column \"{}\" of relation \"{}\" already has a default value",
                            cmd.name, t.name
                        ),
                    ));
                }
                // (ATExecAddIdentity recurses to the partitions with these same checks; only a default can be their own.)
                for p in self.cat.inheritors(t.oid).into_iter().skip(1).filter(|_| t.partkey.is_some()) {
                    if let Some(part) = self.cat.tables.get(&p)
                        && part.column_index(&cmd.name).is_some_and(|i| part.columns[i].default.is_some())
                    {
                        return Err(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            format!("column \"{}\" of relation \"{}\" already has a default value", cmd.name, part.name),
                        ));
                    }
                }
                t.columns[idx].identity = Some(if c.generated_when == "a" {
                    Identity::Always
                } else {
                    Identity::ByDefault
                });
                t.columns[idx].seq = Some(seq.oid);
                self.cat.put_sequence(seq);
                self.identity_to_partitions(&t);
            }
            A::AtDropIdentity => {
                let idx = col_idx(&t, &cmd.name)?;
                if t.columns[idx].identity.is_none() {
                    if cmd.missing_ok {
                        self.notice(format!(
                            "column \"{}\" of relation \"{}\" is not an identity column, skipping",
                            cmd.name, t.name
                        ));
                        return Ok(t);
                    }
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "column \"{}\" of relation \"{}\" is not an identity column",
                            cmd.name, t.name
                        ),
                    ));
                }
                t.columns[idx].identity = None;
                if let Some(s) = t.columns[idx].seq.take() {
                    self.note_lock_ok(s, lockmode::ACCESS_EXCLUSIVE)?;
                    self.refresh_catalog()?;
                    if let Some(seq) = self.cat.sequences.remove(&s) {
                        self.cat.remove_name(seq.schema, &seq.name);
                    }
                }
                self.identity_to_partitions(&t);
            }
            A::AtSetIdentity => {
                let idx = col_idx(&t, &cmd.name)?;
                let Some(seq_oid) = t.columns[idx].seq else {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "column \"{}\" of relation \"{}\" is not an identity column",
                            cmd.name, t.name
                        ),
                    ));
                };
                let opts: Vec<pb::Node> = match cmd.def.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => l.items.clone(),
                    _ => Vec::new(),
                };
                for d in def_elems(&opts) {
                    if d.defname == "generated" {
                        let v = ast::def_arg_int(d).unwrap_or(0);
                        t.columns[idx].identity = Some(if v == 'a' as i64 {
                            Identity::Always
                        } else {
                            Identity::ByDefault
                        });
                    }
                }
                self.identity_to_partitions(&t);
                let rest: Vec<pb::Node> = opts.into_iter().filter(|n| !matches!(inner(n), Some(NodeEnum::DefElem(d)) if d.defname == "generated")).collect();
                if !rest.is_empty()
                    && self.cat.sequences.contains_key(&seq_oid)
                {
                    let seq = self.lock_sequence(seq_oid, lockmode::SHARE_ROW_EXCLUSIVE)?;
                    let mut sq = (*seq).clone();
                    let restart = self.apply_seq_options(&mut sq, &rest, false)?;
                    // AlterSequence rewrites it into a new file.
                    self.new_seq_file(&seq, restart, Self::keeps_log_cnt(&rest))?;
                    self.cat.put_sequence(sq);
                }
            }
            A::AtSetExpression | A::AtDropExpression => {
                let idx = col_idx(&t, &cmd.name)?;
                let c = &t.columns[idx];
                let virtual_detail = format!(
                    "Column \"{}\" of relation \"{}\" is a virtual generated column.",
                    cmd.name, t.name
                );
                let not_generated = format!(
                    "column \"{}\" of relation \"{}\" is not a generated column",
                    cmd.name, t.name
                );
                if A::try_from(cmd.subtype) == Ok(A::AtDropExpression) {
                    if c.virtual_gen {
                        return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "ALTER TABLE / DROP EXPRESSION is not supported for virtual generated columns").detail(virtual_detail));
                    }
                    if c.generated.is_none() {
                        if cmd.missing_ok {
                            self.notice(format!("{not_generated}, skipping"));
                            return Ok(t);
                        }
                        return Err(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            not_generated,
                        ));
                    }
                    t.columns[idx].generated = None;
                } else {
                    if c.generated.is_none() {
                        return Err(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            not_generated,
                        ));
                    }
                    if c.virtual_gen
                        && t.constraints
                            .iter()
                            .any(|c| matches!(c.kind, ConstraintKind::Check { .. }))
                    {
                        return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "ALTER TABLE / SET EXPRESSION is not supported for virtual generated columns in tables with check constraints")
                            .detail(virtual_detail));
                    }
                    // GetRelationPublications: publications naming the table.
                    if c.virtual_gen
                        && self
                            .cat
                            .publications
                            .values()
                            .any(|p| p.rels.iter().any(|r| r.rel == t.oid))
                    {
                        return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "ALTER TABLE / SET EXPRESSION is not supported for virtual generated columns in tables that are part of a publication")
                            .detail(virtual_detail));
                    }
                    let e = cmd.def.as_deref().unwrap();
                    let old = t.clone();
                    self.check_generated(&t, idx, e, false)?;
                    t.columns[idx].generated = Some(self.store_generated(&t, idx, e)?);
                    t.columns[idx].def_oid = self.cat.alloc_oid();
                    if !t.columns[idx].virtual_gen {
                        // A rewrite can't convert rows stored in other tables' columns.
                        if let Some((tn, c)) = self.column_using(t.rowtype) {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!(
                                    "cannot alter table \"{}\" because column \"{tn}.{c}\" uses its row type",
                                    t.name
                                ),
                            ));
                        }
                        self.rewrite_later(t.oid, 4);
                    }
                    self.lock_retyped_keys(&old, idx)?;
                    let g = self.generation_of(&Arc::new(t.clone()), idx)?;
                    // (A virtual one is computed when read: an error computing it now isn't
                    // the statement's, `exec::dml::generated_value`.)
                    let virt = t.columns[idx].virtual_gen;
                    self.rewrite(&old, &t, reads_tables(&g), |mut r| {
                        r[idx] = match eval(&g, &r, self.ctx) {
                            Err(_) if virt => Value::Null,
                            v => v?,
                        };
                        Ok(r)
                    })?;
                    if t.columns[idx].virtual_gen && t.columns[idx].not_null {
                        self.check_not_null(&t, idx)?;
                    }
                    // The constraints on the column are rebuilt, so checked again
                    // (RememberAllDependentForRebuilding). (The keys on it at the statement's end: `check_retyped_keys`.)
                    self.retyped(&old, &[idx]);
                    for c in t.constraints.clone() {
                        if let ConstraintKind::Check { expr, .. } = &c.kind
                            && c.validated
                            && c.enforced
                        {
                            let e = self.bind_check(&t, expr)?;
                            if e.columns().contains(&idx) {
                                self.validate_check(&t, &c.name, expr)?;
                            }
                        }
                    }
                }
            }
            A::AtChangeOwner => {
                if let Some(o) = &cmd.newowner {
                    let new = self.role_oid(o)?;
                    self.change_rel_owner(t.oid, t.owner, t.schema, "table", &t.name, new)?;
                    // Sequences the table owns follow it.
                    for q in self
                        .cat
                        .sequences
                        .values()
                        .filter(|q| q.owned_by.is_some_and(|(o, _)| o == t.oid))
                        .map(|q| q.oid)
                        .collect::<Vec<_>>()
                    {
                        let seq = self.cat.sequences[&q].clone();
                        self.reown_acls(crate::catalog::acl::ObjKind::Sequence, q, seq.owner, new);
                        self.cat.sequences.insert(
                            q,
                            Arc::new(crate::catalog::Sequence {
                                owner: new,
                                ..(*seq).clone()
                            }),
                        );
                    }
                    t.owner = new;
                }
            }
            A::AtSetLogged | A::AtSetUnLogged if t.partkey.is_some() => {
                let what = if A::try_from(cmd.subtype) == Ok(A::AtSetLogged) {
                    "SET LOGGED"
                } else {
                    "SET UNLOGGED"
                };
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!(
                        "ALTER action {what} cannot be performed on relation \"{}\"",
                        t.name
                    ),
                )
                .detail("This operation is not supported for partitioned tables."));
            }
            A::AtSetLogged => {
                if t.unlogged {
                    // ATPrepChangePersistence: a permanent table can't reference an
                    // unlogged one (its keys in name order).
                    let mut fks: Vec<&Constraint> = t
                        .constraints
                        .iter()
                        .filter(|c| matches!(c.kind, ConstraintKind::ForeignKey { .. }))
                        .collect();
                    fks.sort_by(|a, b| a.name.cmp(&b.name));
                    for c in fks {
                        if let ConstraintKind::ForeignKey { ref_table, .. } = c.kind
                            && ref_table != t.oid
                            && let Some(r) = self.cat.tables.get(&ref_table)
                            && (r.unlogged || r.temporary)
                        {
                            return Err(Error::new(
                                code::INVALID_TABLE_DEFINITION,
                                format!(
                                    "could not change table \"{}\" to logged because it references unlogged table \"{}\"",
                                    t.name, r.name
                                ),
                            )
                            .table(self.cat.schema_name(t.schema), &t.name)
                            .constraint(&c.name));
                        }
                    }
                    self.rewrite_later(t.oid, 1);
                    self.owned_seqs_follow(t.oid)?;
                }
                t.unlogged = false;
            }
            A::AtSetUnLogged => {
                if !t.unlogged {
                    if self.cat.publications.values().any(|p| p.rels.iter().any(|r| r.rel == t.oid)) {
                        return Err(Error::new(
                            code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            format!("cannot change table \"{}\" to unlogged because it is part of a publication", t.name),
                        )
                        .detail("Unlogged relations cannot be replicated."));
                    }
                    // ... nor can a permanent table referencing this one stay so.
                    let mut refs: Vec<(u32, String, String)> = self
                        .cat
                        .tables
                        .values()
                        .filter(|o| o.oid != t.oid && !o.unlogged && !o.temporary)
                        .flat_map(|o| {
                            o.constraints.iter().filter_map(move |c| match c.kind {
                                ConstraintKind::ForeignKey { ref_table, .. }
                                    if ref_table == t.oid =>
                                {
                                    Some((c.oid, o.name.clone(), c.name.clone()))
                                }
                                _ => None,
                            })
                        })
                        .collect();
                    refs.sort();
                    if let Some((_, other, conname)) = refs.first() {
                        return Err(Error::new(
                            code::INVALID_TABLE_DEFINITION,
                            format!(
                                "could not change table \"{}\" to unlogged because it references logged table \"{other}\"",
                                t.name
                            ),
                        )
                        .table(self.cat.schema_name(t.schema), &t.name)
                        .constraint(conname));
                    }
                    self.rewrite_later(t.oid, 1);
                    self.owned_seqs_follow(t.oid)?;
                }
                t.unlogged = true;
            }
            A::AtSetRelOptions | A::AtResetRelOptions | A::AtReplaceRelOptions => {
                let opts: Vec<pb::Node> = match cmd.def.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => l.items.clone(),
                    _ => Vec::new(),
                };
                let sub = A::try_from(cmd.subtype);
                let base = if sub == Ok(A::AtReplaceRelOptions) {
                    Vec::new()
                } else {
                    t.options.clone()
                };
                let named = def_elems(&opts)
                    .any(|d| d.defnamespace.is_empty() && d.defname == crate::catalog::PK_CLUSTERED);
                let opts = heap_options(&opts, &base, sub == Ok(A::AtResetRelOptions))?;
                if t.partkey.is_some() && partitioned_refuses(&opts) {
                    return Err(partitioned_options());
                }
                if t.is_foreign() && names_pk_clustered(&opts) {
                    return Err(pk_clustered_unusable(&t, "is a foreign table"));
                }
                t = self.pk_clustered_change(t, opts, named)?;
            }
            A::AtEnableTrig => self.enable_trigger(&mut t, Some(&cmd.name), false, 'O')?,
            A::AtEnableRule => self.set_rule_enabled(t.oid, &cmd.name, 'O')?,
            A::AtEnableAlwaysRule => self.set_rule_enabled(t.oid, &cmd.name, 'A')?,
            A::AtEnableReplicaRule => self.set_rule_enabled(t.oid, &cmd.name, 'R')?,
            A::AtDisableRule => self.set_rule_enabled(t.oid, &cmd.name, 'D')?,
            A::AtEnableAlwaysTrig => self.enable_trigger(&mut t, Some(&cmd.name), false, 'A')?,
            A::AtEnableReplicaTrig => self.enable_trigger(&mut t, Some(&cmd.name), false, 'R')?,
            A::AtDisableTrig => self.enable_trigger(&mut t, Some(&cmd.name), false, 'D')?,
            A::AtEnableTrigAll => self.enable_trigger(&mut t, None, true, 'O')?,
            A::AtEnableTrigUser => self.enable_trigger(&mut t, None, false, 'O')?,
            A::AtDisableTrigAll => self.enable_trigger(&mut t, None, true, 'D')?,
            A::AtDisableTrigUser => self.enable_trigger(&mut t, None, false, 'D')?,
            A::AtEnableRowSecurity => t.rls = true,
            A::AtDisableRowSecurity => t.rls = false,
            A::AtForceRowSecurity => t.rls_force = true,
            A::AtNoForceRowSecurity => t.rls_force = false,
            A::AtClusterOn => self.cluster_on(&t, Some(&cmd.name))?,
            A::AtDropCluster => self.cluster_on(&t, None)?,
            A::AtSetStatistics
            | A::AtSetOptions
            | A::AtResetOptions
            | A::AtSetStorage
            | A::AtSetCompression => {
                if cmd.name.is_empty() {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot refer to non-index column by number",
                    ));
                }
                if crate::exec::scan::SYS_COLS
                    .iter()
                    .any(|(n, _)| *n == cmd.name)
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!("cannot alter system column \"{}\"", cmd.name),
                    ));
                }
                let i = col_idx(&t, &cmd.name)?;
                let c = &mut t.columns[i];
                match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
                    A::AtSetStatistics => {
                        if c.virtual_gen {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!(
                                    "cannot alter statistics on virtual generated column \"{}\"",
                                    c.name
                                ),
                            ));
                        }
                        c.stattarget = self.stat_target(cmd.def.as_deref())?
                    }
                    A::AtSetStorage => {
                        c.storage = storage_kind(
                            cmd.def.as_deref().and_then(ast::sval).unwrap_or(""),
                            &c.ty,
                        )?;
                        // (Its plain index columns take it too, as SetIndexStorageProperties
                        // gives them: an override an UPDATE of pg_attribute set goes.)
                        use crate::catalog::IndexKey;
                        for o in t.indexes.iter().chain(&t.pkey_index) {
                            if let Some(x) = self.cat.indexes.get(o)
                                && x.columns.iter().any(|k| k.storage.is_some() && matches!(k.key, IndexKey::Column(j) if j == i))
                            {
                                let mut x = (**x).clone();
                                for k in &mut x.columns {
                                    if matches!(k.key, IndexKey::Column(j) if j == i) {
                                        k.storage = None;
                                    }
                                }
                                self.cat.put_index(x);
                            }
                        }
                    }
                    A::AtSetCompression => {
                        let name = cmd
                            .def
                            .as_deref()
                            .and_then(ast::sval)
                            .unwrap_or("")
                            .to_string();
                        if name != "default" && c.ty.typlen() != -1 {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                format!(
                                    "column data type {} does not support compression",
                                    c.ty.sql_name()
                                ),
                            ));
                        }
                        c.compression = compression_method(&name)?;
                    }
                    sub => {
                        let items: Vec<pb::Node> = match cmd.def.as_deref().and_then(inner) {
                            Some(NodeEnum::List(l)) => l.items.clone(),
                            _ => Vec::new(),
                        };
                        c.options = attribute_options(
                            &items,
                            std::mem::take(&mut c.options),
                            sub == A::AtResetOptions,
                        )?;
                    }
                }
            }
            A::AtReplicaIdentity => {
                let Some(NodeEnum::ReplicaIdentityStmt(r)) = cmd.def.as_deref().and_then(inner)
                else {
                    return Ok(t);
                };
                let chosen = if r.identity_type == "i" {
                    Some(self.replica_index(&t, &r.name)?)
                } else {
                    None
                };
                t.replident = match r.identity_type.as_str() {
                    "d" => None,
                    k => k.chars().next(),
                };
                for i in t.indexes.iter().chain(&t.pkey_index) {
                    if let Some(x) = self.cat.indexes.get(i)
                        && x.replident != (Some(*i) == chosen)
                    {
                        let x = crate::catalog::Index {
                            replident: Some(*i) == chosen,
                            check_xmin: 0,
                            ..(**x).clone()
                        };
                        self.cat.put_index(x);
                    }
                }
            }
            A::AtSetAccessMethod => {
                // DEFAULT: the default access method, or none for a partitioned table.
                let am = match cmd.name.as_str() {
                    "" if t.partkey.is_some() => None,
                    "" => Some(self.default_table_am()?),
                    n => Some(self.table_am(n)?),
                };
                match am {
                    Some(a) if a != 2 || t.partkey.is_some() => {
                        self.cat.rel_am.insert(t.oid, a);
                    }
                    _ => {
                        self.cat.rel_am.remove(&t.oid);
                    }
                }
            }
            A::AtSetTableSpace => {
                let before = self.cat.rel_tablespace.get(&t.oid).copied();
                self.move_to_tablespace(t.oid, &cmd.name)?;
                // (ATExecSetTableSpace: a new relfilenode, RelationAssumeNewRelfilelocator.)
                if t.partkey.is_none() && self.cat.rel_tablespace.get(&t.oid).copied() != before {
                    self.ctx.txn.borrow_mut().mark_new_storage(t.oid);
                }
                crate::exec::pgstat::io_rewrite(self.ctx, t.oid);
            }
            A::AtAlterConstraint => {
                let Some(NodeEnum::AtalterConstraint(ac)) = cmd.def.as_deref().and_then(inner)
                else {
                    return Ok(t);
                };
                self.alter_constraint(&mut t, ac)?;
            }
            A::AtAttachPartition | A::AtDetachPartition => {
                let Some(NodeEnum::PartitionCmd(pc)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                t = if A::try_from(cmd.subtype) == Ok(A::AtAttachPartition) {
                    self.attach_partition(t, pc)?
                } else {
                    self.detach_partition(t, pc)?
                };
            }
            A::AtDetachPartitionFinalize => {
                let Some(NodeEnum::PartitionCmd(pc)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                t = self.detach_partition_finalize(t, pc)?;
            }
            A::AtAddInherit | A::AtDropInherit => {
                let Some(NodeEnum::RangeVar(prv)) = cmd.def.as_deref().and_then(inner) else {
                    return Ok(t);
                };
                if t.partbound.is_some() {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        "cannot change inheritance of a partition",
                    ));
                }
                // (ATPrepAddInherit's: NO INHERIT looks for the parent.)
                if t.partkey.is_some() && A::try_from(cmd.subtype) == Ok(A::AtAddInherit) {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        "cannot change inheritance of partitioned table",
                    ));
                }
                // (ATExecAddInherit / ATExecDropInherit: the parent in the table's place, SHARE
                // UPDATE EXCLUSIVE or ACCESS SHARE.)
                let mode = match A::try_from(cmd.subtype) {
                    Ok(A::AtAddInherit) => lockmode::SHARE_UPDATE_EXCLUSIVE,
                    _ => lockmode::ACCESS_SHARE,
                };
                let found = self.open_rel_locked(prv, mode)?;
                let parent = self.as_table(prv, found)?;
                if A::try_from(cmd.subtype) == Ok(A::AtAddInherit) {
                    if parent.partkey.is_some() {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("cannot inherit from partitioned table \"{}\"", parent.name),
                        ));
                    }
                    if parent.partbound.is_some() {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            "cannot inherit from a partition".to_string(),
                        ));
                    }
                }
                t = if A::try_from(cmd.subtype) == Ok(A::AtAddInherit) {
                    self.add_inherit(t, &parent)?
                } else {
                    self.drop_inherit(t, &parent)?
                };
            }
            // SET WITHOUT OIDS: tables have no OIDs any more.
            A::AtDropOids => {}
            A::AtGenericOptions => {
                let opts = match cmd.def.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => l.items.clone(),
                    _ => Vec::new(),
                };
                self.foreign_table_options(&mut t, &opts)?;
            }
            A::AtAlterColumnGenericOptions => {
                let opts = match cmd.def.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => l.items.clone(),
                    _ => Vec::new(),
                };
                self.foreign_column_options(&mut t, &cmd.name, &opts)?;
            }
            _ => return Err(crate::error::unsupported("this ALTER TABLE command")),
        }
        Ok(t)
    }

    /// The default and the sequence of a serial column `name` of one of `t`'s ancestors.
    fn serial_above(&self, t: &Table, name: &str) -> Option<(crate::catalog::Def, u32)> {
        let mut up = t.inherits.clone();
        while let Some(p) = up.pop().and_then(|p| self.cat.tables.get(&p)) {
            if let Some(c) = p.column_index(name).map(|i| &p.columns[i])
                && let (Some(d), Some(s)) = (&c.default, c.seq)
            {
                return Some((d.clone(), s));
            }
            up.extend(&p.inherits);
        }
        None
    }

    /// After ADD COLUMN: existing rows get the default (stored as the column's "missing"
    /// value when it's a constant, otherwise computed per row).
    fn fill_new_column(&mut self, old: &Table, t: &mut Table, idx: usize) -> Result<()> {
        // A serial or identity column: each row takes the next value of the sequence this
        // statement made (which name resolution can't see until the statement ends).
        if let Some(seq) = t.columns[idx]
            .seq
            .and_then(|o| self.cat.sequences.get(&o).cloned())
        {
            self.rewrite_later(t.oid, 2);
            if self.has_rows(old)? {
                let ty = t.columns[idx].ty.clone();
                let ctx = self.ctx;
                self.rewrite(old, t, false, |mut r| {
                    let v = ctx.sess.db.nextval(&seq)?;
                    ctx.sess.currval.borrow_mut().insert(seq.oid, v);
                    ctx.sess.lastval.set(Some(v));
                    ctx.sess.lastval_seq.set(seq.oid);
                    r.resize(idx + 1, Value::Null);
                    r[idx] = crate::types::cast::cast_value(
                        Value::Int8(v),
                        &DataType::Int8,
                        &ty,
                        ctx.fmt(),
                        false,
                    )?;
                    Ok(r)
                })?;
            }
            return Ok(());
        }
        // Defaults reading sequences made by earlier commands of this statement can't be
        // bound yet (and only this column's default is needed).
        let known = self.ctx.catalog();
        let mut bindable = t.clone();
        for c in &mut bindable.columns {
            if c.seq.is_some_and(|o| !known.sequences.contains_key(&o)) {
                c.default = None;
            }
        }
        let nt = Arc::new(bindable);
        let generated = nt.columns[idx].generated.is_some().then(|| self.generation_of(&nt, idx)).transpose()?;
        let default = if generated.is_none() { self.default_of(&nt, idx)? } else { None };
        let has_rows = self.has_rows(old)?;
        // Postgres rewrites the table (rows or not) unless the value can be kept as the
        // column's missing value: for a stored generated column, a volatile default, or a
        // domain with constraints.
        let col = &t.columns[idx];
        let domain_checked = col
            .domain
            .and_then(|d| self.cat.domains.get(&d))
            .is_some_and(|d| {
                let (not_null, checks) = self.cat.domain_constraints(d);
                not_null || !checks.is_empty()
            });
        if t.partkey.is_none()
            && (col.generated.is_some() && !col.virtual_gen
                || col.identity.is_some()
                || col.seq.is_some()
                || default
                    .as_ref()
                    .is_some_and(|d| d.is_volatile())
                || domain_checked)
        {
            self.rewrite_later(t.oid, 2);
        }
        if let Some(g) = generated {
            // (A virtual one is computed when read: an expression failing for some row fails
            // only the queries reading it, `exec::dml::generated_value`.)
            let virt = t.columns[idx].virtual_gen;
            if has_rows {
                self.rewrite(old, t, reads_tables(&g), |mut r| {
                    r.resize(idx + 1, Value::Null);
                    r[idx] = match eval(&g, &r, self.ctx) {
                        Err(_) if virt => Value::Null,
                        v => v?,
                    };
                    Ok(r)
                })?;
            }
            return Ok(());
        }
        let Some(d) = default else {
            if t.columns[idx].not_null && has_rows {
                return Err(Error::new(
                    code::NOT_NULL_VIOLATION,
                    format!(
                        "column \"{}\" of relation \"{}\" contains null values",
                        t.columns[idx].name, t.name
                    ),
                )
                .table(self.cat.schema_name(t.schema), &t.name)
                .column(&t.columns[idx].name));
            }
            return Ok(());
        };
        if !d.is_volatile() {
            let v = eval(&d, &[], self.ctx)?;
            if v.is_null() && t.columns[idx].not_null && has_rows {
                return Err(Error::new(
                    code::NOT_NULL_VIOLATION,
                    format!(
                        "column \"{}\" of relation \"{}\" contains null values",
                        t.columns[idx].name, t.name
                    ),
                )
                .table(self.cat.schema_name(t.schema), &t.name)
                .column(&t.columns[idx].name));
            }
            // (Only a plain table's: StoreAttrMissingVal. A partitioned one's partitions have theirs.)
            t.columns[idx].missing = Some(v).filter(|v| !v.is_null() && t.partkey.is_none() && !t.is_foreign());
            return Ok(());
        }
        if has_rows {
            self.rewrite_column(old, t, Some((idx, &d)), reads_tables(&d), |mut r| {
                r.resize(idx + 1, Value::Null);
                r[idx] = eval(&d, &[], self.ctx)?;
                Ok(r)
            })?;
        }
        Ok(())
    }

    /// ALTER TABLE DROP COLUMN: the column, the inheriting children's copies (unless ONLY or
    /// defined elsewhere too), and whatever depends on them, in one deletion.
    pub(super) fn drop_column(&mut self, t: Table, idx: usize, cascade: bool) -> Result<Table> {
        let mut roots = Vec::new();
        self.child_column_roots(t.oid, &t.columns[idx].name.clone(), !self.only, &mut roots)?;
        roots.push((crate::catalog::depend::REL, t.oid, idx as i32 + 1));
        let oid = t.oid;
        self.cat.put_table(t);
        self.drop_objects(&roots, cascade)?;
        self.cat
            .tables
            .get(&oid)
            .map(|t| (**t).clone())
            .ok_or_else(|| crate::error::internal("table"))
    }

    /// `ATExecDropColumn` recursing: children's columns of the name that go too (theirs
    /// first); the others stop inheriting it.
    fn child_column_roots(
        &mut self,
        parent: u32,
        name: &str,
        recurse: bool,
        roots: &mut Vec<crate::catalog::depend::Addr>,
    ) -> Result<()> {
        let kids: Vec<u32> = self.child_tables(parent).iter().map(|c| c.oid).collect();
        for oid in kids {
            // Fresh: an earlier child's recursion may have reached it (multiple inheritance).
            let Some(mut child) = self.cat.table(oid).map(|c| (**c).clone()) else {
                continue;
            };
            let Some(i) = child.column_index(name) else {
                continue;
            };
            let c = &mut child.columns[i];
            if recurse && c.inhcount == 1 && !c.islocal {
                self.mine(&child)?;
                self.child_column_roots(child.oid, name, true, roots)?;
                roots.push((crate::catalog::depend::REL, child.oid, i as i32 + 1));
                continue;
            }
            c.inhcount = c.inhcount.saturating_sub(1);
            if !recurse {
                c.islocal = true;
            }
            self.cat.put_table(child);
        }
        Ok(())
    }

    /// Remove column `idx` itself (its dependents are gone): its indexes, constraints,
    /// statistics and owned sequence go with it.
    pub(super) fn remove_column(&mut self, mut t: Table, idx: usize) -> Result<Table> {
        let name = t.columns[idx].name.clone();
        // Statistics objects on it go silently.
        self.drop_column_statistics(&t, idx);
        // Indexes and constraints over the column go with it.
        let uses = |sql: &str| view_mentions(sql, &name);
        let mut drop_indexes = Vec::new();
        for ix in self
            .cat
            .table_indexes(&t)
            .into_iter()
            .chain(t.pkey_index.and_then(|p| self.cat.index(p).cloned()))
        {
            let hit = ix.columns.iter().any(|c| match &c.key {
                IndexKey::Column(i) => *i == idx,
                IndexKey::Expr(e) => uses(&e.sql),
            }) || ix.include.contains(&idx)
                || ix.predicate.as_ref().is_some_and(|p| uses(&p.sql));
            if hit {
                drop_indexes.push(ix.oid);
            }
        }
        let old = t.clone();
        let mut pk_dropped = false;
        for oid in &drop_indexes {
            if t.pkey_index == Some(*oid) {
                t.pkey = None;
                t.pkey_index = None;
                // (Rows under the rowid already stay there.)
                pk_dropped = !t.pkey_unkeyed;
                t.pkey_unkeyed = false;
            }
            t.indexes.retain(|i| i != oid);
            if let Some(ix) = self.cat.indexes.remove(oid) {
                self.cat.unbuilt_indexes.remove(oid);
                self.cat.remove_name(t.schema, &ix.name);
                self.delete_index_entries(&old, &ix)?;
            }
        }
        t.constraints.retain(|c| match &c.kind {
            ConstraintKind::PrimaryKey { index }
            | ConstraintKind::Unique { index }
            | ConstraintKind::Exclusion { index, .. } => !drop_indexes.contains(index),
            ConstraintKind::Check { expr, .. } => !uses(&expr.sql),
            ConstraintKind::ForeignKey { columns, .. } => !columns.contains(&idx),
            ConstraintKind::NotNull { column } => *column != idx,
        });
        // Owned sequence.
        if let Some(s) = t.columns[idx].seq
            && let Some(seq) = self.cat.sequences.remove(&s)
        {
            self.cat.remove_name(seq.schema, &seq.name);
        }
        let c = &mut t.columns[idx];
        c.dropped = true;
        c.name = format!("........pg.dropped.{}........", idx + 1);
        c.not_null = false;
        c.default = None;
        c.generated = None;
        c.identity = None;
        c.seq = None;
        // (One added later may have its name.)
        self.own_columns_now(t.oid, Some(&mut t), &|c| (c != name).then(|| c.to_string()));
        if pk_dropped {
            // Re-key by rowid.
            self.pk_clustered_dropped(&mut t);
            self.relayout(&old, &t)?;
        }
        Ok(t)
    }

    fn delete_index_entries(&self, t: &Table, ix: &Index) -> Result<()> {
        self.delete_index_storage(t, ix)
    }

    pub(super) fn alter_column_type(
        &mut self,
        mut t: Table,
        idx: usize,
        cd: &pb::ColumnDef,
    ) -> Result<Table> {
        let tn = cd.type_name.as_ref().unwrap();
        let (ty, domain) = resolve_type_name(&self.cat, self.search_path(), tn)?;
        check_not_self_member(&t, &ty)?;
        let collation = self.column_collation(cd, &ty, domain)?;
        let old = t.clone();
        let from = t.columns[idx].ty.clone();
        let colname = t.columns[idx].name.clone();
        // An identity column's sequence follows its type (ALTER SEQUENCE ... AS).
        if t.columns[idx].identity.is_some() {
            if !matches!(ty, DataType::Int2 | DataType::Int4 | DataType::Int8) {
                return Err(Error::new(
                    code::INVALID_PARAMETER_VALUE,
                    "identity column type must be smallint, integer, or bigint",
                ));
            }
            if let Some(sq) = t.columns[idx]
                .seq
                .and_then(|s| self.cat.sequences.get(&s).cloned())
                && sq.ty != ty
            {
                // (AlterSequence's AS.)
                let sq = self.lock_sequence(sq.oid, lockmode::SHARE_ROW_EXCLUSIVE)?;
                let mut q = (*sq).clone();
                let (old_max, new_max) = (type_max(&q.ty), type_max(&ty));
                if q.max == old_max {
                    q.max = new_max;
                }
                if q.min == -old_max - 1 {
                    q.min = -new_max - 1;
                }
                q.ty = ty.clone();
                self.new_seq_file(&sq, None, false)?;
                self.cat.put_sequence(q);
            }
        }
        // A foreign table has no rows to convert; its row type mustn't be used (for other
        // tables that is checked when they are rewritten).
        // Conversion: USING expression over the old row, or an assignment cast. (With several
        // in the statement, over the row as the statement found it.)
        let ot = Arc::new(old.clone());
        let row_of = match &self.combined_types {
            Some((orig, _)) => orig.clone(),
            None => ot.clone(),
        };
        let from_type = row_of.columns[idx].ty.clone();
        let mut b = self.binder();
        let conv = match cd.raw_default.as_deref() {
            _ if t.is_foreign() => Expr::Col(idx, from.clone()),
            Some(using) => {
                // ATPrepAlterColumnType: a whole-row reference to the table can't convert.
                let whole_row = using.node.as_ref().is_some_and(|n| {
                    n.nodes().iter().any(|(x, ..)| match x {
                        pg_query::NodeRef::ColumnRef(c) => {
                            let f: Vec<&str> = c.fields.iter().filter_map(ast::sval).collect();
                            matches!(f.as_slice(), [n] if *n == t.name && t.column_index(n).is_none())
                                || matches!(c.fields.last().and_then(inner), Some(NodeEnum::AStar(_)))
                        }
                        _ => false,
                    })
                });
                if whole_row {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot convert whole-row table reference",
                    )
                    .detail("USING expression contains a whole-row table reference."));
                }
                let e = b.bind_over_table(&row_of, using, Clause::Other)?;
                b.coerce_assign(e, &ty, &colname).map_err(|e| {
                    if e.code == code::DATATYPE_MISMATCH {
                        Error::new(code::DATATYPE_MISMATCH, format!("result of USING clause for column \"{colname}\" cannot be cast automatically to type {}", ty.display()))
                            .hint("You might need to add an explicit cast.")
                    } else {
                        e
                    }
                })?
            }
            None => {
                let e = Expr::Col(idx, from_type.clone());
                b.coerce_assign(e, &ty, &colname).map_err(|e| {
                    if e.code == code::DATATYPE_MISMATCH {
                        Error::new(
                            code::DATATYPE_MISMATCH,
                            format!(
                                "column \"{colname}\" cannot be cast automatically to type {}",
                                ty.display()
                            ),
                        )
                        .hint(format!(
                            "You might need to specify \"USING {}::{}\".",
                            quote_ident(&colname),
                            ty.display()
                        ))
                    } else {
                        e
                    }
                })?
            }
        };
        // (What uses the column, ATExecAlterColumnType's RememberAllDependentForRebuilding:
        // after the conversion is known to exist, ATPrepAlterColumnType's.)
        if t.columns[idx].generated.is_some() && cd.raw_default.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot alter type of a column used by a generated column",
            ));
        }
        // (The one whose dependency was made first: pg_depend's order.)
        let uses = |(j, c): &(usize, &crate::catalog::Column)| *j != idx && !c.dropped && c.generated.as_ref().is_some_and(|g| view_mentions(&g.sql, &colname));
        if let Some(g) = t.columns.iter().enumerate().filter(uses).min_by_key(|(_, c)| c.def_oid) {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "cannot alter type of a column used by a generated column",
            )
            .detail(format!(
                "Column \"{colname}\" is used by generated column \"{}\".",
                g.1.name
            )));
        }
        self.column_type_dependents(t.oid, idx, &colname)?;
        if t.columns[idx].ty != ty || t.columns[idx].collation != collation {
            let k = t.live_columns().position(|(i, _)| i == idx).unwrap_or(idx);
            self.print_row_readers(t.rowtype, k, t.oid)?;
        }
        // find_composite_type_dependencies (for a table, when ATRewriteTables would convert
        // its rows).
        if let Some((tn, c)) = self.column_using(t.rowtype) {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!(
                    "cannot alter {} \"{}\" because column \"{tn}.{c}\" uses its row type",
                    if t.is_foreign() { "foreign table" } else { "table" },
                    t.name
                ),
            ));
        }
        // What the column's constraints and indexes say is made anew from their definitions
        // as printed under the old type, by the statement's search path (ATPostAlterTypeParse): the
        // casts it needed stay.
        // (Of several columns the statement converts, one that uses two is printed once, with
        // the types of both as they were; `store_reprints` puts them back.)
        let reprint = |d: &mut Self, at: Reprint, def: &crate::catalog::Def, place: Place| -> bool {
            let print = || {
                let look = |b: &mut crate::sql::binder::Binder| {
                    b.deparse = true;
                    b.bind_def_at(place, def)
                };
                let e = d.looking(look).ok()?;
                if !e.columns().contains(&idx) || d.reprints.iter().any(|r| r.0 == at) {
                    return None;
                }
                crate::sql::ruleutils::def_text(d.ctx, place, def, false).ok()
            };
            let new = print();
            let found = new.is_some();
            d.reprints.extend(new.map(|s| (at, s)));
            found
        };
        for i in 0..t.constraints.len() {
            if let ConstraintKind::Check { expr, .. } = &t.constraints[i].kind
                && reprint(self, Reprint::Check(t.constraints[i].oid), expr, Place::Check(&row_of))
            {
                // Made anew, it merges again with a child's own same-named constraint
                // (which outlived the drop).
                let c = &t.constraints[i];
                if c.islocal && !c.no_inherit {
                    for ch in self.cat.children(t.oid).to_vec() {
                        if self.cat.tables.get(&ch).is_some_and(|x| {
                            x.constraints.iter().any(|k| {
                                k.name == c.name
                                    && k.islocal
                                    && k.inhcount > 0
                                    && matches!(k.kind, ConstraintKind::Check { .. })
                            })
                        }) {
                            self.merge_notices.push(format!(
                                "merging constraint \"{}\" with inherited definition",
                                c.name
                            ));
                        }
                    }
                }
            }
        }
        for ixo in t.indexes.clone() {
            let Some(ix) = self.cat.indexes.get(&ixo).cloned() else {
                continue;
            };
            for (k, c) in ix.columns.iter().enumerate() {
                if let IndexKey::Expr(e) = &c.key {
                    reprint(self, Reprint::Key(ixo, k), e, Place::Key(&row_of));
                }
            }
            if let Some(p) = &ix.predicate {
                reprint(self, Reprint::Predicate(ixo), p, Place::Predicate(&row_of));
            }
        }
        for con in t.constraints.clone() {
            let ConstraintKind::Exclusion { index, ops } = &con.kind else { continue };
            let types = self.exclusion_types(&row_of, *index);
            let retyped = self.reprints.iter().filter_map(|r| if let Reprint::Key(i, k) = r.0 { (i == *index).then_some(k) } else { None }).collect::<Vec<_>>();
            let columns = self.cat.indexes.get(index).map(|x| x.columns.clone()).unwrap_or_default();
            for (k, op) in ops.iter().enumerate() {
                let here = matches!(columns.get(k).map(|c| &c.key), Some(IndexKey::Column(i)) if *i == idx) || retyped.contains(&k);
                let at = Reprint::Operator(con.oid, k);
                if here && !self.reprints.iter().any(|r| r.0 == at)
                    && let Some(Some(ty)) = types.get(k)
                    && let Some((_, shown)) = crate::sql::ruleutils::exclusion_operator(self.ctx, ty, op)
                {
                    self.reprints.push((at, format!("a {shown} b")));
                }
            }
        }
        t.columns[idx].ty = ty.clone();
        t.columns[idx].domain = domain;
        t.columns[idx].collation = collation;
        t.columns[idx].ndims = Some(tn.array_bounds.len() as i16);
        let missing = t.columns[idx].missing.take();
        // The default must still convert; it is stored anew. PostgreSQL keeps the cooked
        // expression and coerces it to the new type, implicitly (deparsed without the cast):
        // it is the default as it showed under the old type (`''::character varying` of a
        // varchar column made text; Supabase Auth's phone_change), and converts from that type.
        // (A generation expression is as it was too.)
        if let Some(d) = t.columns[idx].default.clone().or_else(|| t.columns[idx].generated.clone()) {
            // (`StoreAttrDefault` of the tree it had: what its names mean stays.)
            let generated = t.columns[idx].generated.is_some();
            let was = if generated { Place::Generated(&row_of, &from, &colname) } else { Place::Default(&from, &colname) };
            // (The coercion to the old type on top of it isn't shown, nor in the way of the new one: strip_implicit_coercions. A
            // default 5 of a text column goes back to integer, a default 5::text doesn't.)
            let shown = crate::sql::ruleutils::def_text(&self.pathless(), was, &d, false)?;
            let ta = Arc::new(t.clone());
            let converts = |r: Result<crate::catalog::Def>| {
                r.map_err(|e| match e.code {
                    code::DATATYPE_MISMATCH => Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "{} for column \"{colname}\" cannot be cast automatically to type {}",
                            if generated { "generation expression" } else { "default" },
                            ty.display()
                        ),
                    ),
                    _ => e,
                })
            };
            if generated {
                t.columns[idx].generated = Some(converts(self.store_anew(Place::Generated(&ta, &ty, &colname), shown, &d.uses))?);
            } else {
                t.columns[idx].default = Some(converts(self.store_anew(Place::Default(&ty, &colname), shown, &d.uses))?);
            }
            t.columns[idx].def_oid = self.cat.alloc_oid();
        }
        // ATPostAlterTypeCleanup makes anew what depends on the column, taking new oids (in
        // the later passes: flush_type_rebuilds); the table is rewritten unless the new type
        // is binary compatible.
        self.lock_retyped_keys(&old, idx)?;
        self.remember_type_rebuilds(&old, idx);
        let domain_checked = domain
            .and_then(|d| self.cat.domains.get(&d))
            .is_some_and(|d| {
                let (not_null, checks) = self.cat.domain_constraints(d);
                not_null || !checks.is_empty()
            });
        // timestamp <-> timestamptz keeps the values when the session's zone is always UTC
        // (TimestampTimestampTzRequiresRewrite).
        let utc_swap = matches!(
            (&from, &ty),
            (DataType::Timestamp(_), DataType::Timestamptz(_))
                | (DataType::Timestamptz(_), DataType::Timestamp(_))
        ) && from.typmod() == ty.typmod()
            && crate::types::tz::pg_get_timezone_offset(self.ctx.fmt().tz.pg()) == Some(0);
        // ATColumnChangeRequiresRewrite: a USING that is the column under casts that keep
        // its values (as the planner simplifies them) doesn't rewrite; a virtual generated
        // column has no values stored.
        let using_rewrites = cd.raw_default.is_some() && {
            let mut e = &conv;
            loop {
                match e {
                    Expr::Col(i, _) if *i == idx => break false,
                    Expr::Cast(inner, f, to, _) if !type_change_rewrites(f, to) => e = inner,
                    _ => break true,
                }
            }
        };
        if t.partkey.is_none()
            && !t.is_foreign()
            && !t.columns[idx].virtual_gen
            && (using_rewrites
                || domain_checked
                || !utc_swap && type_change_rewrites(&from, &ty))
        {
            self.rewrite_later(t.oid, 4);
        }
        // Without a rewrite, what rows stored before the column was added show stays too.
        // (Of a plain table: older catalogs have one of a partitioned or foreign table too.)
        if let Some(m) = missing.filter(|_| t.partkey.is_none() && !t.is_foreign() && !self.rewrites.contains(&t.oid)) {
            let mut row = vec![Value::Null; old.columns.len()];
            row[idx] = m;
            t.columns[idx].missing = Some(eval(&conv, &row, self.ctx)?);
        }
        // The column's indexes are made anew over the new type before any row converts
        // (ATPostAlterTypeCleanup in ATRewriteCatalogs, ahead of ATRewriteTables): one whose
        // access method has no default operator class for it fails first.
        let (was, now) = (Arc::new(old.clone()), Arc::new(t.clone()));
        for ixo in t.indexes.iter().chain(t.pkey_index.iter()) {
            let Some(ix) = self.cat.index(*ixo).cloned() else { continue };
            if let Some(classes) = self.classes_of_new_type(&ix, idx, &was, &now)? {
                let mut nix = (*ix).clone();
                nix.columns.iter_mut().zip(classes).for_each(|(c, new)| (c.opclass, c.collation) = new);
                self.cat.put_index(nix);
            }
        }
        // Converted with the statement's others, in one rewrite at its end.
        if let Some((_, convs)) = &mut self.combined_types {
            convs.push((idx, conv));
            return Ok(t);
        }
        self.store_reprints(&mut t)?;
        if !self.stored_alike(&old, &t, &[idx]) {
            self.rewrite_column(&old, &t, Some((idx, &conv)), reads_tables(&conv), |mut r| {
                r[idx] = eval(&conv, &r, self.ctx)?;
                Ok(r)
            })?;
        }
        // Re-validate constraints with the new type (made anew from their text: errors
        // carry no position).
        self.retyped(&old, &[idx]);
        self.check_rewritten_rows(&t, &[idx])?;
        Ok(t)
    }

    /// The one rewrite of an ALTER TABLE with several ALTER COLUMN TYPEs: each converted
    /// column computed from the row as stored before the statement (`from`), then the
    /// constraints checked over the new rows.
    fn combined_rewrite(
        &mut self,
        from: &Table,
        t: &Table,
        convs: &[(usize, Expr)],
    ) -> Result<()> {
        let columns: Vec<usize> = convs.iter().map(|(i, _)| *i).collect();
        if !self.stored_alike(from, t, &columns) {
            self.rewrite(from, t, convs.iter().any(|(_, e)| reads_tables(e)), |r| {
                let mut out = r.clone();
                for (idx, conv) in convs {
                    out[*idx] = eval(conv, &r, self.ctx)?;
                }
                Ok(out)
            })?;
        }
        self.retyped(from, &columns);
        self.check_rewritten_rows(t, &columns)
    }

    /// Whether `old`'s stored rows and index entries are `new`'s as they are, byte for byte,
    /// `columns` having changed their types: PostgreSQL doesn't rewrite the table (`rewrites`)
    /// and the types store a value alike (a longer varchar, varchar to text, the same type
    /// again), sorted alike. The rows then keep their keys, xmin, ctid and row locks, and the
    /// table its layout, whether the ALTER commits or not. (An index that isn't whole is built
    /// anew with its rows.)
    fn stored_alike(&self, old: &Table, new: &Table, columns: &[usize]) -> bool {
        use DataType::{Text, Varchar};
        !self.rewrites.contains(&new.oid)
            && columns.iter().all(|&i| {
                let (a, b) = (&old.columns[i], &new.columns[i]);
                !b.virtual_gen
                    && a.collation == b.collation
                    && (a.ty == b.ty || a.ty.oid() == b.ty.oid() && !a.ty.is_array() || matches!((&a.ty, &b.ty), (Text | Varchar(_), Text | Varchar(_))))
            })
            // (An index with an expression or a predicate over a column is built again, as
            // CheckIndexCompatible has it: `f(v)` can be another function for the new type,
            // or one replaced since.)
            && old.indexes.iter().chain(&old.pkey_index).all(|i| {
                self.cat.index(*i).is_some_and(|ix| {
                    let uses = |e: &crate::catalog::Def| columns.iter().any(|&c| view_mentions(&e.sql, &old.columns[c].name));
                    ix.valid && !ix.not_ready && ix.check_xmin == 0
                        && !ix.predicate.as_ref().is_some_and(uses)
                        && !ix.columns.iter().any(|c| matches!(&c.key, IndexKey::Expr(e) if uses(e)))
                })
            })
    }

    /// `columns` of `t` have new types: their domains, and the valid CHECK constraints on them, made anew over those types,
    /// are checked (ATPostAlterTypeCleanup). (The rewrite has checked the valid NOT NULLs. The others aren't looked at: a
    /// NOT VALID one's rows may be bad, and a function may say something else by now.)
    fn check_rewritten_rows(&self, t: &Table, columns: &[usize]) -> Result<()> {
        let rules = self.rules_of(&Arc::new(t.clone())).map_err(|e| e.without_position())?;
        if t.is_foreign() {
            return Ok(());
        }
        // (By what they depend on: a whole row is none of its columns, and one whose text calls a function may show it only there.)
        // (One that can't be told says nothing of its columns: it may be over these, and is refused.)
        let ta = Arc::new(t.clone());
        let ctx = self.ctx.reading_catalog(Arc::new({
            let mut cat = self.cat.clone();
            cat.put_table(t.clone());
            cat
        }));
        let on_them = |name: &str| {
            t.constraints.iter().any(|c| {
                c.validated
                    && c.name == name
                    && matches!(&c.kind, ConstraintKind::Check { expr, .. } if crate::catalog::depend::check_columns(&ctx, &ta, expr).is_none_or(|of| of.iter().any(|a| columns.iter().any(|&i| *a as usize == i + 1))))
            })
        };
        // (To be computed now, each once more for that.)
        let mut checks = Vec::new();
        for (name, _) in rules.checks.iter().filter(|(name, _)| on_them(name)) {
            let def = t.constraints.iter().find_map(|c| match &c.kind {
                ConstraintKind::Check { expr, .. } if c.name == *name => Some(expr),
                _ => None,
            });
            if let Some(d) = def {
                checks.push((name.clone(), self.run_check(&ta, d)?));
            }
        }
        let mut domains = Vec::new();
        for &i in columns.iter().filter(|&&i| rules.domain_checks[i].is_some()) {
            domains.extend(self.domain_checks_of(&ta, i)?.map(|d| (i, d)));
        }
        if checks.is_empty() && domains.is_empty() {
            return Ok(());
        }
        for (_, row) in self.table_rows(t)? {
            for (i, d) in &domains {
                d.check(&row[*i], self.ctx)?;
            }
            // (With the diagnostics of VALIDATE CONSTRAINT.)
            for (name, expr) in &checks {
                self.check_existing_row(t, &row, name, expr)?;
            }
        }
        Ok(())
    }

    /// Column `idx` of `t` gets another type: the tables at the other end of the foreign keys on it are locked, before any row is
    /// written, whether the key is checked again or not (ATPostAlterTypeCleanup drops the key and makes it anew).
    fn lock_retyped_keys(&mut self, t: &Table, idx: usize) -> Result<()> {
        let mut others: Vec<u32> = Vec::new();
        for c in &t.constraints {
            if let ConstraintKind::ForeignKey { columns, ref_table, .. } = &c.kind
                && columns.contains(&idx)
            {
                others.push(*ref_table);
            }
        }
        let on = |c: &Constraint| matches!(&c.kind, ConstraintKind::ForeignKey { ref_columns, .. } if ref_columns.contains(&idx));
        others.extend(self.cat.referencing_fks(t.oid).into_iter().filter(|(_, c)| on(c)).map(|(t, _)| t.oid));
        let mut seen = HashSet::from([t.oid]);
        for &o in &others {
            let parted = self.cat.tables.get(&o).is_some_and(|t| t.partkey.is_some());
            for o in if parted { self.cat.inheritors(o) } else { vec![o] } {
                if seen.insert(o) {
                    self.note_lock_ok(o, lockmode::ACCESS_EXCLUSIVE)?;
                }
            }
        }
        // (What others did to one that was waited for.)
        self.refresh_catalog()?;
        // (dropconstraint_internal, of the partitions whose copies of the key go with it.)
        others.into_iter().filter(|o| *o != t.oid).try_for_each(|o| self.inheritors_not_in_use(o, "ALTER TABLE"))
    }

    fn retyped(&mut self, old: &Table, columns: &[usize]) {
        let rewritten = self.rewrites.contains(&old.oid);
        if let Some(r) = self.retyped.iter_mut().find(|r| r.table == old.oid) {
            r.columns.extend(columns);
            r.rewritten |= rewritten;
            return;
        }
        let old_cols = old.columns.iter().map(|c| (c.ty.clone(), c.collation.clone())).collect();
        let was = self.retyped.first().map_or_else(|| self.synced.clone(), |r| r.was.clone());
        self.retyped.push(Retyped { table: old.oid, columns: columns.to_vec(), rewritten, old_cols, was });
    }

    /// The end of an ALTER TABLE that gave columns other types, once every table of the statement has its new rows and indexes:
    /// a foreign key on them, from either side, is still possible; and the valid ones and the exclusion constraints hold, where
    /// a value may be another (the table was written anew) or equal to others than before (ATPostAlterTypeCleanup makes them
    /// anew, and TryReuseIndex and TryReuseForeignKey say which needn't be checked).
    pub(super) fn check_retyped_keys(&mut self) -> Result<()> {
        // (Table, constraint, whether its table or the referenced one was written anew.)
        let mut keys: Vec<(u32, u32, bool)> = Vec::new();
        let Some(before) = self.retyped.first().map(|r| r.was.clone()) else { return Ok(()) };
        for r in std::mem::take(&mut self.retyped) {
            let Some(t) = self.cat.tables.get(&r.table).cloned() else { continue };
            let on = |cols: &[usize]| cols.iter().any(|c| r.columns.contains(c));
            for c in &t.constraints {
                match &c.kind {
                    ConstraintKind::ForeignKey { columns, .. } if on(columns) => keys.push((t.oid, c.oid, r.rewritten)),
                    ConstraintKind::Exclusion { index, ops } if t.partkey.is_none() => {
                        let anew = |ix: &Index| index_reads(ix, &t, &r.columns) && (r.rewritten || !index_compatible(ix, &r.old_cols, &t, Some(ops)));
                        if self.cat.index(*index).is_some_and(|ix| anew(ix)) {
                            self.as_owner(self.owner_in_pass(&t), |d| d.validate_exclusion(&t, *index, &c.name))?;
                        }
                    }
                    _ => {}
                }
            }
            let refs = self.cat.referencing_fks(t.oid).into_iter();
            keys.extend(refs.filter(|(_, c)| matches!(&c.kind, ConstraintKind::ForeignKey { ref_columns, .. } if on(ref_columns))).map(|(t, c)| (t.oid, c.oid, r.rewritten)));
        }
        let mut checks: Vec<(u32, u32, bool)> = Vec::new();
        for (oid, con, rewritten) in keys {
            let Some(t) = self.cat.tables.get(&oid).cloned() else { continue };
            // An entry for one partition of the referenced table: the key itself is on the whole of it.
            let mut key = t.constraints.iter().find(|c| c.oid == con);
            while let Some(up) = key.and_then(|k| t.constraints.iter().find(|c| c.oid == k.parent)) {
                key = Some(up);
            }
            let Some(key) = key else { continue };
            match checks.iter_mut().find(|c| (c.0, c.1) == (oid, key.oid)) {
                Some(c) => c.2 |= rewritten,
                None => checks.push((oid, key.oid, rewritten)),
            }
        }
        for (oid, con, rewritten) in checks {
            let Some(t) = self.cat.tables.get(&oid).cloned() else { continue };
            let Some(key) = t.constraints.iter().find(|c| c.oid == con) else { continue };
            let ConstraintKind::ForeignKey { columns, ref_table, ref_columns, match_full, .. } = &key.kind else { continue };
            let Some(parent) = self.cat.tables.get(ref_table).cloned() else { continue };
            // (A partition's copy: its table's key has been looked at.)
            if key.parent == 0 {
                self.may_refer(&t, &parent, ref_columns)?;
                self.fk_keys_fit(&key.name, &t, columns, &parent, ref_columns)?;
            }
            // (A partitioned table's rows are its partitions', whose copies of the key are here too.)
            if !key.validated || !key.enforced || t.partkey.is_some() || self.pending_detach(oid) {
                continue;
            }
            if rewritten || self.key_compares_otherwise(&before, &t, key, columns, &parent, ref_columns) {
                self.validate_fk(&t, &parent, columns, ref_columns, &key.name, *match_full, key.is_period())?;
            }
        }
        Ok(())
    }

    /// Whether foreign key `key` of `t` may find another row of `parent` equal, or none, than in catalog `was`, the stored
    /// values the same (ATAddForeignKeyConstraint's old_check_ok): by another operator, another cast to its operand, or a
    /// nondeterministic collation.
    fn key_compares_otherwise(&self, was: &Catalog, t: &Table, key: &Constraint, columns: &[usize], parent: &Table, ref_columns: &[usize]) -> bool {
        let (Some(t0), Some(p0)) = (was.tables.get(&t.oid), was.tables.get(&parent.oid)) else { return true };
        let ops = |cat: &Catalog, t: &Table| {
            let index = crate::catalog::depend::fk_index(cat, parent.oid, ref_columns)?;
            system::fk_eq_ops(cat, t, columns, parent.oid, ref_columns, index, key.is_period()).map(|o| o.0)
        };
        let (Some(old), Some(new)) = (ops(was, t0), ops(&self.cat, t)) else { return true };
        let operand = |op: u32| match crate::sql::func::operator_by_oid(op) {
            Some(o) => Some(system::type_oid(&self.cat, &o.right)),
            None => self.cat.operators.get(&op).map(|o| system::type_oid(&self.cat, &o.right)),
        };
        // (A polymorphic operand is of the column's type.)
        let relabeled = |ty: u32, op: u32| {
            operand(op).is_some_and(|o| !matches!(o, 2249 | 2277 | 2283 | 2776 | 3500 | 3831 | 4537 | 4538 | 5077..=5080) && self.binary_coercible(ty, o).is_some())
        };
        let nondeterministic = |cat: &Catalog, c: &crate::catalog::Column| crate::types::collation::equality(cat, c).is_some();
        columns.iter().zip(ref_columns).zip(old.iter().zip(&new)).any(|((c, r), (o, n))| {
            let (from, to) = (system::type_oid(was, &t0.columns[*c].ty), system::type_oid(&self.cat, &t.columns[*c].ty));
            let sides = [(&t0.columns[*c], &t.columns[*c]), (&p0.columns[*r], &parent.columns[*r])];
            o != n
                || from != to && !(relabeled(from, *n) && relabeled(to, *n))
                || sides.into_iter().any(|(a, b)| a.collation != b.collation && (nondeterministic(was, a) || nondeterministic(&self.cat, b)))
        })
    }

    /// ALTER TABLE DROP CONSTRAINT: the constraint and whatever depends on it.
    pub(super) fn drop_constraint(
        &mut self,
        t: Table,
        name: &str,
        missing_ok: bool,
        cascade: bool,
    ) -> Result<Table> {
        let Some(con) = t.constraints.iter().find(|c| c.name == name).cloned() else {
            if missing_ok {
                self.notice(format!(
                    "constraint \"{name}\" of relation \"{}\" does not exist, skipping",
                    t.name
                ));
                return Ok(t);
            }
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!(
                    "constraint \"{name}\" of relation \"{}\" does not exist",
                    t.name
                ),
            ));
        };
        if let ConstraintKind::NotNull { column } = con.kind {
            not_null_droppable(&self.cat, &t, column)?;
            if t.columns[column].identity.is_some() {
                return Err(Error::new(
                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    format!("column \"{}\" of relation \"{}\" is an identity column", t.columns[column].name, t.name),
                ));
            }
        }
        // (dropconstraint_internal: the referenced table must be safe to alter too, and
        // the partitions whose copies go with it.)
        if let ConstraintKind::ForeignKey { ref_table, .. } = con.kind {
            if ref_table != t.oid
                && let Some(r) = self.cat.tables.get(&ref_table)
            {
                self.not_in_use(r.oid, "ALTER TABLE", &r.name)?;
            }
            let mut under = vec![con.oid];
            let mut i = 0;
            while i < under.len() {
                let p = under[i];
                i += 1;
                for x in self.cat.tables.values() {
                    for k in x.constraints.iter().filter(|k| k.parent == p) {
                        if x.oid != t.oid {
                            self.not_in_use(x.oid, "ALTER TABLE", &x.name)?;
                        }
                        under.push(k.oid);
                    }
                }
            }
        }
        let oid = t.oid;
        self.cat.put_table(t);
        self.drop_objects(&[(crate::catalog::depend::CONSTRAINT, con.oid, 0)], cascade)?;
        self.cat
            .tables
            .get(&oid)
            .map(|t| (**t).clone())
            .ok_or_else(|| crate::error::internal("table"))
    }

    /// Remove constraint `oid` itself (its dependents are gone), with its index.
    pub(super) fn remove_constraint(&mut self, mut t: Table, oid: u32) -> Result<Table> {
        let Some(i) = t.constraints.iter().position(|c| c.oid == oid) else {
            return Ok(t);
        };
        let con = t.constraints.remove(i);
        match con.kind {
            ConstraintKind::PrimaryKey { index }
            | ConstraintKind::Unique { index }
            | ConstraintKind::Exclusion { index, .. } => {
                if let Some(ix) = self.cat.indexes.remove(&index) {
                    self.cat.unbuilt_indexes.remove(&index);
                    let old = t.clone();
                    self.cat.remove_name(t.schema, &ix.name);
                    t.indexes.retain(|i| *i != ix.oid);
                    if t.pkey_index == Some(ix.oid) && !t.pkey_unkeyed {
                        t.pkey = None;
                        t.pkey_index = None;
                        self.pk_clustered_dropped(&mut t);
                        self.relayout(&old, &t)?;
                    } else {
                        if t.pkey_index == Some(ix.oid) {
                            t.pkey = None;
                            t.pkey_index = None;
                            t.pkey_unkeyed = false;
                        }
                        self.delete_index_entries(&t, &ix)?;
                    }
                }
            }
            ConstraintKind::NotNull { column } => t.columns[column].not_null = false,
            _ => {}
        }
        Ok(t)
    }

    // ── RENAME / SET SCHEMA ──

    /// RENAME COLUMN of these tables' columns (a tree's, the descendants first): the columns, then every
    /// stored definition naming one, which reads the whole tree.
    fn rename_table_columns(&mut self, columns: Vec<(Mine, usize)>, newname: &str) -> Result<()> {
        let before = Arc::new(self.cat.clone());
        let mut changes = Vec::with_capacity(columns.len());
        for (t, idx) in columns {
            let mut t = t.into_table();
            if t.column_index(newname).is_some() {
                return Err(Error::new(
                    code::DUPLICATE_COLUMN,
                    format!("column \"{newname}\" of relation \"{}\" already exists", t.name),
                ));
            }
            t.columns[idx].name = newname.to_string();
            changes.push(super::stored::Change::Column(t.oid, idx as i16 + 1));
            self.cat.put_table(t);
        }
        self.follow_renames(&before, &changes)
    }

    /// ALTER TABLE / INDEX ... RENAME of a TOAST table or its index (`index`) of table `t`:
    /// RangeVarCallbackForAlterRelation's checks (owner, then IsSystemClass, which only
    /// allow_system_table_mods lets through), RenameRelation's lock.
    fn rename_toast(
        &mut self,
        kind: pb::ObjectType,
        t: &Table,
        index: bool,
        name: &str,
        newname: &str,
    ) -> Result<Done> {
        use pb::ObjectType as O;
        let tag = format!("ALTER {}", super::object_type_word(kind));
        let may = self.require_owner(t.owner, if index { "index" } else { "table" }, name)?;
        let wrong = |what: &str| {
            Err(Error::new(code::WRONG_OBJECT_TYPE, format!("\"{name}\" is not {what}")))
        };
        match kind {
            O::ObjectView => return wrong("a view"),
            O::ObjectMatview => return wrong("a materialized view"),
            O::ObjectSequence => return wrong("a sequence"),
            O::ObjectForeignTable => return wrong("a foreign table"),
            _ => {}
        }
        if !self.ctx.sess.settings.borrow().bool("allow_system_table_mods") {
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!("permission denied: \"{name}\" is a system catalog"),
            ));
        }
        let oid = t.toast + index as u32;
        self.note_lock(
            oid,
            if kind == O::ObjectIndex {
                lockmode::SHARE_UPDATE_EXCLUSIVE
            } else {
                lockmode::ACCESS_EXCLUSIVE
            },
        )?;
        let schema = self.cat.toast_schema(t);
        let schema_name = self.cat.schema_name(schema).to_string();
        if self.cat.name_taken(schema, newname)
            || self.cat.find_toast(Some(&schema_name), newname, &self.search_path().as_bound())?.is_some()
        {
            return Err(Error::new(
                code::DUPLICATE_TABLE,
                format!("relation \"{newname}\" already exists"),
            ));
        }
        let Some(cur) = self.cat.index_table(t.oid) else {
            return Ok(Done::unchanged(tag));
        };
        let mut cur = (*cur).clone();
        let given = (newname != crate::catalog::toast_name(cur.oid, index)).then(|| newname.to_string());
        if index {
            cur.toast_indname = given;
        } else {
            cur.toast_relname = given;
        }
        self.cat.put_storage(cur);
        self.save()?;
        Ok(may.done(tag))
    }

    pub(super) fn rename(&mut self, s: &pb::RenameStmt) -> Result<Done> {
        use pb::ObjectType as O;
        let kind = O::try_from(s.rename_type).unwrap_or(O::ObjectTable);
        if let Some(k) = super::tsearch::ts_kind(kind) {
            return self.rename_ts(k, s);
        }
        let newname = crate::catalog::truncate_ident(&s.newname);
        match kind {
            O::ObjectTable
            | O::ObjectView
            | O::ObjectMatview
            | O::ObjectSequence
            | O::ObjectIndex
            | O::ObjectForeignTable => {
                let rv = s.relation.as_ref().unwrap();
                let check = |d: &Self, r: &Relation| {
                    d.may_rename_rel(r, &rv.relname)?;
                    altered_kind_check(r, kind, &rv.relname)
                };
                // RenameRelation's lock: an index renamed by ALTER INDEX takes SHARE UPDATE
                // EXCLUSIVE.
                let mode = |r: &Relation| match r {
                    Relation::Index(_) if kind == O::ObjectIndex => lockmode::SHARE_UPDATE_EXCLUSIVE,
                    _ => lockmode::ACCESS_EXCLUSIVE,
                };
                let Some(rel) = self.open_locked(rv, mode, check)? else {
                    if let Some((t, index)) =
                        self.cat.find_toast(Self::rv_schema(rv), &rv.relname, self.search_path())?
                    {
                        return self.rename_toast(kind, &t, index, &rv.relname, &newname);
                    }
                    if s.missing_ok {
                        self.notice(format!(
                            "relation \"{}\" does not exist, skipping",
                            rv.relname
                        ));
                        return Ok(Done::unchanged(format!("ALTER {}", super::object_type_word(kind))));
                    }
                    return Err(crate::catalog::no_such_relation(
                        Self::rv_schema(rv),
                        &rv.relname,
                    ));
                };
                let may = self.may_rename_rel(&rel, &rv.relname)?;
                let schema = match &rel {
                    Relation::Table(t) => t.schema,
                    Relation::View(v) => v.schema,
                    Relation::Sequence(q) => q.schema,
                    Relation::Index(i) => self
                        .cat
                        .index_table(i.table)
                        .map(|t| t.schema)
                        .unwrap_or(crate::catalog::PUBLIC_OID),
                };
                if self.cat.name_taken(schema, &newname) {
                    return Err(Error::new(
                        code::DUPLICATE_TABLE,
                        format!("relation \"{newname}\" already exists"),
                    ));
                }
                // (RenameTypeInternal, for its row type.)
                if matches!(rel, Relation::Table(_) | Relation::View(_)) {
                    self.type_name_free(schema, &newname, false)?;
                }
                let before = Arc::new(self.cat.clone());
                let renamed = (!matches!(rel, Relation::Index(_))).then(|| rel.oid());
                match rel {
                    Relation::Table(t) => {
                        let mut t = (*t).clone();
                        // (RenameTypeInternal: an array type called that moves aside; the
                        // row type's own array type is named anew.)
                        self.cat.move_array_type_name(t.schema, &newname, t.array_type());
                        self.cat.remove_name(t.schema, &t.name);
                        t.name = newname.clone();
                        let (schema, array) = (t.schema, t.array_type());
                        self.cat.put_table(t);
                        self.cat.rename_array_type(schema, array, &newname);
                    }
                    Relation::View(v) => {
                        let mut v = (*v).clone();
                        self.cat.move_array_type_name(v.schema, &newname, v.array_type());
                        self.cat.remove_name(v.schema, &v.name);
                        v.name = newname.clone();
                        let (schema, array) = (v.schema, v.array_type());
                        self.cat.put_view(v);
                        self.cat.rename_array_type(schema, array, &newname);
                    }
                    Relation::Sequence(q) => {
                        let mut q = (*q).clone();
                        self.cat.remove_name(q.schema, &q.name);
                        q.name = newname.clone();
                        self.cat.put_sequence(q.clone());
                    }
                    Relation::Index(i) => {
                        let mut i = (*i).clone();
                        self.cat.remove_name(schema, &i.name);
                        let old = i.name.clone();
                        i.name = newname.clone();
                        // A constraint backed by the index is renamed with it.
                        if let Some(t) = self.cat.index_table(i.table) {
                            let mut t = (*t).clone();
                            for c in &mut t.constraints {
                                if c.name == old && c.kind.index().is_some() {
                                    c.name = newname.clone();
                                }
                            }
                            self.cat.put_storage(t);
                        }
                        self.cat.put_index(i);
                    }
                }
                if let Some(oid) = renamed {
                    self.follow_renames(&before, &[super::stored::Change::Rel(oid)])?;
                }
                self.save()?;
                Ok(may.done(format!("ALTER {}", super::object_type_word(kind))))
            }
            O::ObjectCollation => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let may = self.rename_collation(&parts, &newname)?;
                self.save()?;
                Ok(may.done("ALTER COLLATION"))
            }
            O::ObjectStatisticExt => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let Some(st) = self.statistics_object(&parts, s.missing_ok)? else {
                    return Ok(Done::unchanged("ALTER STATISTICS"));
                };
                let may = self.may_rename(st.owner, Some(st.schema), "statistics object", &st.name)?;
                if self
                    .cat
                    .statistics
                    .values()
                    .any(|x| x.schema == st.schema && x.name == newname)
                {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "statistics object \"{newname}\" already exists in schema \"{}\"",
                            self.cat.schema_name(st.schema)
                        ),
                    ));
                }
                self.cat.statistics.insert(
                    st.oid,
                    Arc::new(crate::catalog::StatExt {
                        name: newname,
                        ..(*st).clone()
                    }),
                );
                self.save()?;
                Ok(may.done("ALTER STATISTICS"))
            }
            O::ObjectAttribute => self.rename_attribute(s, newname),
            O::ObjectColumn => {
                let rv = s.relation.as_ref().unwrap();
                let tag = format!(
                    "ALTER {}",
                    super::object_type_word(O::try_from(s.relation_type).unwrap_or(O::ObjectTable))
                );
                let check = |d: &Self, r: &Relation| {
                    d.require_rel_owner(r.oid(), r.kind_name(), &rv.relname)?;
                    foreign_kind_check(r, kind, s.relation_type, &rv.relname)
                };
                let Some(rel) = self.open_locked(rv, |_| lockmode::ACCESS_EXCLUSIVE, check)? else {
                    if s.missing_ok {
                        self.notice(format!(
                            "relation \"{}\" does not exist, skipping",
                            rv.relname
                        ));
                        return Ok(Done::unchanged(tag));
                    }
                    return Err(crate::catalog::no_such_relation(
                        Self::rv_schema(rv),
                        &rv.relname,
                    ));
                };
                let may = self.require_rel_owner(rel.oid(), rel.kind_name(), &rv.relname)?;
                // (renameatt_internal: the children are renamed with it.)
                if rv.inh && matches!(rel, Relation::Table(_)) {
                    self.lock_inheritors(rel.oid(), lockmode::ACCESS_EXCLUSIVE)?;
                }
                match rel {
                    Relation::Table(t) => {
                        if t.of_type != 0 && !self.typed_cascade {
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                "cannot rename column of typed table",
                            ));
                        }
                        // (renameatt_internal: without recursion there must be no children,
                        // checked before the column.)
                        let all = self.cat.inheritors(t.oid);
                        if !rv.inh && all.len() > 1 {
                            return Err(Error::new(
                                code::INVALID_TABLE_DEFINITION,
                                format!(
                                    "inherited column \"{}\" must be renamed in child tables too",
                                    s.subname
                                ),
                            ));
                        }
                        let idx = t.column_index(&s.subname).ok_or_else(|| {
                            Error::new(
                                code::UNDEFINED_COLUMN,
                                format!("column \"{}\" does not exist", s.subname),
                            )
                        })?;
                        system_name(&newname)?;
                        if t.columns[idx].inhcount > 0 {
                            return Err(Error::new(
                                code::INVALID_TABLE_DEFINITION,
                                format!("cannot rename inherited column \"{}\"", s.subname),
                            ));
                        }
                        // A child column inherited from outside this tree too can't be
                        // renamed (renameatt_internal's expected_parents).
                        for oid in all.iter().skip(1) {
                            let Some(c) = self.cat.table(*oid) else {
                                continue;
                            };
                            // (renameatt_check, of each.)
                            self.mine(c)?;
                            let parents = c.inherits.iter().filter(|p| all.contains(p)).count();
                            if let Some(i) = c.column_index(&s.subname)
                                && c.columns[i].inhcount as usize > parents
                            {
                                return Err(Error::new(
                                    code::INVALID_TABLE_DEFINITION,
                                    format!("cannot rename inherited column \"{}\"", s.subname),
                                ));
                            }
                        }
                        // (renameatt_internal renames the descendants first, then the table.)
                        let mut columns = Vec::with_capacity(all.len());
                        for oid in all.into_iter().skip(1) {
                            let Some(c) = self.cat.table(oid).cloned() else {
                                continue;
                            };
                            let c = self.mine(&c)?;
                            if let Some(i) = c.column_index(&s.subname) {
                                columns.push((c, i));
                            }
                        }
                        columns.push((self.mine(&t)?, idx));
                        self.rename_table_columns(columns, &newname)?;
                    }
                    Relation::View(v) => {
                        let mut v = (*v).clone();
                        let Some(i) = v.columns.iter().position(|(n, _)| *n == s.subname) else {
                            return Err(Error::new(
                                code::UNDEFINED_COLUMN,
                                format!("column \"{}\" does not exist", s.subname),
                            ));
                        };
                        if v.columns.iter().any(|(n, _)| *n == newname) {
                            return Err(Error::new(
                                code::DUPLICATE_COLUMN,
                                format!(
                                    "column \"{newname}\" of relation \"{}\" already exists",
                                    v.name
                                ),
                            ));
                        }
                        let before = Arc::new(self.cat.clone());
                        v.columns[i].0 = newname.clone();
                        if let Some(st) = &v.storage {
                            let mut st = (**st).clone();
                            if let Some(j) = st.column_index(&s.subname) {
                                st.columns[j].name = newname;
                            }
                            v.storage = Some(Arc::new(st));
                        }
                        let change = super::stored::Change::Column(v.oid, i as i16 + 1);
                        self.cat.put_view(v);
                        self.follow_renames(&before, &[change])?;
                    }
                    _ => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("\"{}\" is not a table", rv.relname),
                        ));
                    }
                }
                self.save()?;
                Ok(may.done(tag))
            }
            O::ObjectTabconstraint => {
                let rv = s.relation.as_ref().unwrap();
                // (RangeVarCallbackForRenameAttribute.)
                let check = |d: &Self, r: &Relation| d.require_rel_owner(r.oid(), r.kind_name(), &rv.relname).map(drop);
                let found = self.open_locked(rv, |_| lockmode::ACCESS_EXCLUSIVE, check)?;
                if s.missing_ok && found.is_none() {
                    self.notice(format!(
                        "relation \"{}\" does not exist, skipping",
                        rv.relname
                    ));
                    return Ok(Done::unchanged("ALTER TABLE"));
                }
                let mut t = (*self.as_table(rv, found)?).clone();
                let may = self.require_rel_owner(t.oid, "table", &t.name)?;
                let Some(i) = t.constraints.iter().position(|c| c.name == s.subname) else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!(
                            "constraint \"{}\" for table \"{}\" does not exist",
                            s.subname, t.name
                        ),
                    ));
                };
                // Inherited check constraints are renamed through the parent, in every child.
                if matches!(
                    t.constraints[i].kind,
                    ConstraintKind::Check {
                        no_inherit: false,
                        ..
                    } | ConstraintKind::NotNull { .. }
                ) {
                    if t.constraints[i].inhcount > 0 {
                        return Err(Error::new(
                            code::INVALID_TABLE_DEFINITION,
                            format!("cannot rename inherited constraint \"{}\"", s.subname),
                        ));
                    }
                    if rv.inh {
                        self.lock_inheritors(t.oid, lockmode::ACCESS_EXCLUSIVE)?;
                    }
                    let all = self.cat.inheritors(t.oid);
                    if all.len() > 1 && !rv.inh {
                        return Err(Error::new(
                            code::INVALID_TABLE_DEFINITION,
                            format!(
                                "inherited constraint \"{}\" must be renamed in child tables too",
                                s.subname
                            ),
                        ));
                    }
                    for oid in all.into_iter().skip(1) {
                        let Some(c) = self.cat.table(oid).cloned() else {
                            continue;
                        };
                        let mut c = self.mine(&c)?;
                        let taken = c.constraints.iter().any(|k| k.name == newname);
                        let cname = c.name.clone();
                        if let Some(k) = c
                            .constraints
                            .iter_mut()
                            .find(|k| k.name == s.subname && k.inhcount > 0)
                        {
                            if taken {
                                return Err(Error::new(code::DUPLICATE_OBJECT, format!("constraint \"{newname}\" for relation \"{cname}\" already exists")));
                            }
                            k.name = newname.clone();
                            self.cat.put_table(c.into_table());
                        }
                    }
                }
                if t.constraints.iter().any(|c| c.name == newname) {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "constraint \"{newname}\" for relation \"{}\" already exists",
                            t.name
                        ),
                    ));
                }
                if let Some(index) = t.constraints[i].kind.index()
                    && let Some(ix) = self.cat.indexes.get(&index).cloned()
                {
                    if self.cat.name_taken(t.schema, &newname) {
                        return Err(Error::new(
                            code::DUPLICATE_TABLE,
                            format!("relation \"{newname}\" already exists"),
                        ));
                    }
                    let mut ix = (*ix).clone();
                    self.cat.remove_name(t.schema, &ix.name);
                    ix.name = newname.clone();
                    self.cat.put_index(ix);
                }
                t.constraints[i].name = newname;
                self.cat.put_table(t);
                self.save()?;
                Ok(may.done("ALTER TABLE"))
            }
            O::ObjectSchema => {
                let Some(sc) = self.cat.schema_unchecked(&s.subname).cloned() else {
                    return Err(Error::new(
                        code::UNDEFINED_SCHEMA,
                        format!("schema \"{}\" does not exist", s.subname),
                    ));
                };
                if self.cat.schema_unchecked(&newname).is_some() {
                    return Err(Error::new(
                        code::DUPLICATE_SCHEMA,
                        format!("schema \"{newname}\" already exists"),
                    ));
                }
                let may = self.may_rename_schema(&sc)?;
                if newname.starts_with("pg_") {
                    return Err(Error::new(
                        code::RESERVED_NAME,
                        format!("unacceptable schema name \"{newname}\""),
                    )
                    .detail("The prefix \"pg_\" is reserved for system schemas."));
                }
                let before = Arc::new(self.cat.clone());
                self.cat.schemas.get_mut(&sc.oid).unwrap().name = newname;
                self.follow_renames(&before, &[super::stored::Change::Schema(sc.oid)])?;
                self.save()?;
                Ok(may.done("ALTER SCHEMA"))
            }
            O::ObjectType | O::ObjectDomain => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let tname = parts.last().cloned().unwrap_or_default();
                let schema = if parts.len() > 1 {
                    Some(self.schema_to_look_in(&parts[parts.len() - 2])?)
                } else {
                    None
                };
                let Some(oid) = self.cat.type_by_name(schema, &tname, self.search_path()) else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!("type \"{}\" does not exist", parts.join(".")),
                    ));
                };
                // (RenameType: no right on the schema.)
                let may = self.require_type_owner(oid)?;
                self.require_domain(kind, oid)?;
                // (A composite type is a relation too: RenameRelationInternal's check comes first.)
                let at = self.cat.obj_schema_of_type(oid);
                if self.cat.composites.contains_key(&oid) && self.cat.name_taken(at, &newname) {
                    return Err(Error::new(code::DUPLICATE_TABLE, format!("relation \"{newname}\" already exists")));
                }
                self.type_name_free(at, &newname, false)?;
                let before = Arc::new(self.cat.clone());
                if let Some(e) = self.cat.enums.get(&oid).cloned() {
                    let mut e = (*e).clone();
                    e.name = newname;
                    self.cat.enums.insert(oid, Arc::new(e));
                } else if let Some(d) = self.cat.domains.get(&oid).cloned() {
                    let mut d = (*d).clone();
                    d.name = newname;
                    self.cat.domains.insert(oid, Arc::new(d));
                } else if let Some(c) = self.cat.composites.get(&oid).cloned() {
                    let mut c = (*c).clone();
                    c.name = newname;
                    self.cat.composites.insert(oid, Arc::new(c));
                } else if let Some(r) = self
                    .cat
                    .ranges
                    .values()
                    .find(|r| r.oid == oid || r.multi_oid == oid)
                    .cloned()
                {
                    let mut r = (*r).clone();
                    if r.oid == oid {
                        r.name = newname
                    } else {
                        r.multi_name = newname
                    }
                    self.cat.ranges.insert(r.oid, Arc::new(r));
                }
                self.follow_renames(&before, &[super::stored::Change::Type(oid)])?;
                self.save()?;
                Ok(may.done(format!("ALTER {}", super::object_type_word(kind))))
            }
            O::ObjectFunction | O::ObjectProcedure | O::ObjectRoutine | O::ObjectAggregate => {
                let tag = format!("ALTER {}", super::object_type_word(kind));
                let Some(NodeEnum::ObjectWithArgs(owa)) = s.object.as_deref().and_then(inner)
                else {
                    return Ok(Done::unchanged(tag));
                };
                let Some(f) = self.find_routine(owa, kind)? else {
                    return Err(Error::new(
                        code::UNDEFINED_FUNCTION,
                        format!(
                            "{} {} does not exist",
                            super::object_type_word(kind).to_lowercase(),
                            self.function_sig(owa)
                        ),
                    ));
                };
                let may = self.may_rename(f.owner, Some(f.schema), "function", &f.name)?;
                if self.cat.functions_named(&newname).any(|o| o.schema == f.schema && o.same_params(&f)) {
                    let sig = self.cat.param_type_names(&f, self.search_path()).join(", ");
                    let schema = self.cat.schema_name(f.schema).to_string();
                    return Err(Error::new(
                        code::DUPLICATE_FUNCTION,
                        format!(
                            "{} {newname}({sig}) already exists in schema \"{schema}\"",
                            if f.procedure { "procedure" } else { "function" }
                        ),
                    ));
                }
                let before = Arc::new(self.cat.clone());
                let mut f = (*f).clone();
                f.name = newname;
                let oid = f.oid;
                self.cat.functions.insert(f.oid, Arc::new(f));
                self.follow_renames(&before, &[super::stored::Change::Func(oid)])?;
                self.save()?;
                Ok(may.done(tag))
            }
            O::ObjectRole => {
                let Some(r) = self
                    .cat
                    .roles
                    .values()
                    .find(|r| r.name == s.subname)
                    .cloned()
                else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!("role \"{}\" does not exist", s.subname),
                    ));
                };
                // RenameRole's checks.
                if r.oid == self.ctx.sess.session_role(&self.cat) {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "session user cannot be renamed",
                    ));
                }
                if r.oid == self.me() {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "current user cannot be renamed",
                    ));
                }
                for n in [&r.name, &newname] {
                    if n.starts_with("pg_") {
                        return Err(Error::new(
                            code::RESERVED_NAME,
                            format!("role name \"{n}\" is reserved"),
                        )
                        .detail("Role names starting with \"pg_\" are reserved."));
                    }
                }
                if self.cat.role_by_name(&newname).is_some() {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!("role \"{newname}\" already exists"),
                    ));
                }
                let may = self.may_rename_role(&r)?;
                let mut r = r;
                r.name = newname;
                // An MD5 hash is salted with the name.
                if r.password.as_deref().is_some_and(|p| p.starts_with("md5")) {
                    r.password = None;
                    self.notice("MD5 password cleared because of role rename");
                }
                self.cat.roles.insert(r.oid, r);
                self.save()?;
                Ok(may.done("ALTER ROLE"))
            }
            O::ObjectDatabase => {
                let Some((oid, name, owner)) = self.ctx.sess.databases(&self.cat).into_iter().find(|d| d.1 == s.subname) else {
                    return Err(Error::new(
                        code::UNDEFINED_DATABASE,
                        format!("database \"{}\" does not exist", s.subname),
                    ));
                };
                let may = self.may_rename_database(owner, &name)?;
                self.ctx.sess.cluster.rename_database(oid, &newname)?;
                Ok(may.done("ALTER DATABASE"))
            }
            O::ObjectTrigger => self.rename_trigger(s),
            O::ObjectDomconstraint => self.rename_domain_constraint(s),
            O::ObjectPolicy => self.rename_policy(s),
            O::ObjectRule => self.rename_rule(s),
            O::ObjectEventTrigger => self.rename_event_trigger(s),
            O::ObjectOpclass | O::ObjectOpfamily => self.rename_opc(kind == O::ObjectOpfamily, s),
            O::ObjectConversion | O::ObjectLanguage => self.rename_misc(kind, s),
            O::ObjectFdw | O::ObjectForeignServer => {
                self.rename_fdw(kind == O::ObjectForeignServer, s)
            }
            O::ObjectTablespace => self.rename_tablespace(&s.subname, &newname),
            O::ObjectPublication => {
                let old = s.object.as_deref().and_then(ast::sval).unwrap_or_default();
                self.rename_publication(old, &newname)
            }
            O::ObjectSubscription => {
                let old = s.object.as_deref().and_then(ast::sval).unwrap_or_default();
                self.rename_subscription(old, &newname)
            }
            _ => Err(crate::error::unsupported("this RENAME")),
        }
    }

    pub(super) fn set_schema(&mut self, s: &pb::AlterObjectSchemaStmt) -> Result<Done> {
        use pb::ObjectType as O;
        let kind = O::try_from(s.object_type).unwrap_or(O::ObjectTable);
        if let Some(k) = super::tsearch::ts_kind(kind) {
            return self.set_schema_ts(k, s);
        }
        match kind {
            O::ObjectTable
            | O::ObjectView
            | O::ObjectMatview
            | O::ObjectSequence
            | O::ObjectForeignTable => {
                let rv = s.relation.as_ref().unwrap();
                let check = |d: &Self, r: &Relation| {
                    d.require_rel_owner(r.oid(), r.kind_name(), &rv.relname)?;
                    altered_kind_check(r, kind, &rv.relname)
                };
                let Some(rel) = self.open_locked(rv, |_| lockmode::ACCESS_EXCLUSIVE, check)? else {
                    if s.missing_ok {
                        self.notice(format!(
                            "relation \"{}\" does not exist, skipping",
                            rv.relname
                        ));
                        return Ok(Done::unchanged(format!("ALTER {}", super::object_type_word(kind))));
                    }
                    return Err(crate::catalog::no_such_relation(
                        Self::rv_schema(rv),
                        &rv.relname,
                    ));
                };
                let may = self.require_rel_owner(rel.oid(), rel.kind_name(), &rv.relname)?;
                let name = rv.relname.clone();
                // An owned sequence moves only with its table.
                if let Relation::Sequence(q) = &rel
                    && let Some(t) = q.owned_by.and_then(|o| self.cat.tables.get(&o.0))
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot move an owned sequence into another schema",
                    )
                    .detail(format!(
                        "Sequence \"{}\" is linked to table \"{}\".",
                        q.name, t.name
                    )));
                }
                let new_schema = self.schema_to_create_in(&s.newschema)?;
                self.not_others_temp(new_schema)?;
                // Already there: nothing to do (AlterRelationNamespaceInternal).
                let current = match &rel {
                    Relation::Table(t) => Some(t.schema),
                    Relation::View(v) => Some(v.schema),
                    Relation::Sequence(q) => Some(q.schema),
                    Relation::Index(_) => None,
                };
                if let Some(from) = current {
                    self.check_set_namespace(from, new_schema)?;
                }
                if current == Some(new_schema) {
                    return Ok(Done::unchanged(format!("ALTER {}", super::object_type_word(kind))));
                }
                if self.cat.name_taken(new_schema, &name) {
                    return Err(Error::new(
                        code::DUPLICATE_TABLE,
                        format!(
                            "relation \"{name}\" already exists in schema \"{}\"",
                            s.newschema
                        ),
                    ));
                }
                if matches!(rel, Relation::Table(_) | Relation::View(_)) {
                    self.type_name_free(new_schema, &name, true)?;
                }
                let before = Arc::new(self.cat.clone());
                let mut moved = vec![super::stored::Change::Rel(rel.oid())];
                match rel {
                    Relation::Table(t) => {
                        let mut t = (*t).clone();
                        self.cat.remove_name(t.schema, &t.name);
                        let old_schema = t.schema;
                        t.schema = new_schema;
                        // Indexes and owned sequences move along.
                        for i in t.indexes.iter().chain(t.pkey_index.iter()) {
                            if let Some(ix) = self.cat.indexes.get(i).cloned() {
                                self.cat.remove_name(old_schema, &ix.name);
                            }
                        }
                        let toid = t.oid;
                        self.cat.put_table(t.clone());
                        for i in t.indexes.iter().chain(t.pkey_index.iter()) {
                            if let Some(ix) = self.cat.indexes.get(i).cloned() {
                                self.cat.put_index((*ix).clone());
                            }
                        }
                        let owned: Vec<Arc<Sequence>> = self
                            .cat
                            .sequences
                            .values()
                            .filter(|q| q.owned_by.map(|o| o.0) == Some(toid))
                            .cloned()
                            .collect();
                        for q in owned {
                            // (AlterSeqNamespaces, in the table's mode.)
                            self.note_lock(q.oid, lockmode::ACCESS_EXCLUSIVE)?;
                            let mut q = (*q).clone();
                            self.cat.remove_name(q.schema, &q.name);
                            q.schema = new_schema;
                            moved.push(super::stored::Change::Rel(q.oid));
                            self.cat.put_sequence(q.clone());
                        }
                    }
                    Relation::View(v) => {
                        let mut v = (*v).clone();
                        self.cat.remove_name(v.schema, &v.name);
                        let old_schema = v.schema;
                        v.schema = new_schema;
                        let indexes = v
                            .storage
                            .as_ref()
                            .map(|t| t.indexes.clone())
                            .unwrap_or_default();
                        self.cat.put_view(v);
                        // A materialized view's indexes move with it.
                        for i in indexes {
                            if let Some(ix) = self.cat.indexes.get(&i).cloned() {
                                self.cat.remove_name(old_schema, &ix.name);
                                self.cat.put_index((*ix).clone());
                            }
                        }
                    }
                    Relation::Sequence(q) => {
                        let mut q = (*q).clone();
                        self.cat.remove_name(q.schema, &q.name);
                        q.schema = new_schema;
                        self.cat.put_sequence(q.clone());
                    }
                    Relation::Index(_) => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            "cannot change schema of index",
                        ));
                    }
                }
                self.follow_renames(&before, &moved)?;
                self.save()?;
                Ok(may.done(format!("ALTER {}", super::object_type_word(kind))))
            }
            O::ObjectFunction | O::ObjectProcedure | O::ObjectRoutine | O::ObjectAggregate => {
                let tag = format!("ALTER {}", super::object_type_word(kind));
                let Some(NodeEnum::ObjectWithArgs(owa)) = s.object.as_deref().and_then(inner)
                else {
                    return Ok(Done::unchanged(tag));
                };
                let Some(f) = self.find_routine(owa, kind)? else {
                    if s.missing_ok {
                        self.notice(format!(
                            "{} {} does not exist, skipping",
                            super::object_type_word(kind).to_lowercase(),
                            self.function_sig(owa)
                        ));
                        return Ok(Done::unchanged(tag));
                    }
                    return Err(Error::new(
                        code::UNDEFINED_FUNCTION,
                        format!(
                            "{} {} does not exist",
                            super::object_type_word(kind).to_lowercase(),
                            self.function_sig(owa)
                        ),
                    ));
                };
                let owns = |d: &Self| d.require_owner(f.owner, "function", &f.name);
                let Some((new_schema, may)) = self.may_move(f.schema, &s.newschema, owns)? else {
                    return Ok(Done::unchanged(tag));
                };
                if self.cat.functions.values().any(|o| {
                    o.oid != f.oid
                        && o.name == f.name
                        && o.schema == new_schema
                        && o.same_params(&f)
                }) {
                    let sig = self.cat.param_type_names(&f, self.search_path()).join(", ");
                    return Err(Error::new(
                        code::DUPLICATE_FUNCTION,
                        format!(
                            "{} {}({sig}) already exists in schema \"{}\"",
                            if f.procedure { "procedure" } else { "function" },
                            f.name,
                            s.newschema
                        ),
                    ));
                }
                let before = Arc::new(self.cat.clone());
                let mut f = (*f).clone();
                f.schema = new_schema;
                let oid = f.oid;
                self.cat.functions.insert(f.oid, Arc::new(f));
                self.follow_renames(&before, &[super::stored::Change::Func(oid)])?;
                self.save()?;
                Ok(may.done(tag))
            }
            O::ObjectOperator => {
                let Some(NodeEnum::ObjectWithArgs(owa)) = s.object.as_deref().and_then(inner)
                else {
                    return Ok(Done::unchanged("ALTER OPERATOR"));
                };
                let done = self.operator_set_schema(owa, &s.newschema)?;
                self.save()?;
                Ok(done)
            }
            O::ObjectCollation => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let done = self.collation_set_schema(&parts, &s.newschema)?;
                self.save()?;
                Ok(done)
            }
            O::ObjectStatisticExt => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let Some(st) = self.statistics_object(&parts, s.missing_ok)? else {
                    return Ok(Done::unchanged("ALTER STATISTICS"));
                };
                let owns = |d: &Self| d.require_owner(st.owner, "statistics object", &st.name);
                let Some((new_schema, may)) = self.may_move(st.schema, &s.newschema, owns)? else {
                    return Ok(Done::unchanged("ALTER STATISTICS"));
                };
                if self.cat.statistics.values().any(|x| x.schema == new_schema && x.name == st.name) {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "statistics object \"{}\" already exists in schema \"{}\"",
                            st.name, s.newschema
                        ),
                    ));
                }
                self.cat.statistics.insert(
                    st.oid,
                    Arc::new(crate::catalog::StatExt {
                        schema: new_schema,
                        ..(*st).clone()
                    }),
                );
                self.save()?;
                Ok(may.done("ALTER STATISTICS"))
            }
            O::ObjectType | O::ObjectDomain => {
                let parts = match s.object.as_deref().and_then(inner) {
                    Some(NodeEnum::List(l)) => names(&l.items),
                    _ => Vec::new(),
                };
                let tname = parts.last().cloned().unwrap_or_default();
                let schema = if parts.len() > 1 {
                    Some(self.schema_to_look_in(&parts[parts.len() - 2])?)
                } else {
                    None
                };
                let Some(oid) = self.cat.type_by_name(schema, &tname, self.search_path()) else {
                    return Err(Error::new(
                        code::UNDEFINED_OBJECT,
                        format!("type \"{}\" does not exist", parts.join(".")),
                    ));
                };
                self.require_domain(kind, oid)?;
                // (AlterTypeNamespace: the owner's, also when it is there already.)
                let new_schema = self.schema_to_create_in(&s.newschema)?;
                let may = self.require_type_owner(oid)?;
                let from = self.cat.obj_schema_of_type(oid);
                if from == new_schema {
                    return Ok(Done::unchanged(format!("ALTER {}", super::object_type_word(kind))));
                }
                self.check_set_namespace(from, new_schema)?;
                self.type_name_free(new_schema, &tname, true)?;
                let before = Arc::new(self.cat.clone());
                // (A multirange type alone. It was left where it was, and went with that schema.)
                if self.cat.ranges.values().any(|r| r.multi_oid == oid) {
                    self.cat.multirange_schemas.insert(oid, new_schema);
                }
                if let Some(e) = self.cat.enums.get(&oid).cloned() {
                    let mut e = (*e).clone();
                    e.schema = new_schema;
                    self.cat.enums.insert(oid, Arc::new(e));
                } else if let Some(d) = self.cat.domains.get(&oid).cloned() {
                    let mut d = (*d).clone();
                    d.schema = new_schema;
                    self.cat.domains.insert(oid, Arc::new(d));
                } else if let Some(c) = self.cat.composites.get(&oid).cloned() {
                    let mut c = (*c).clone();
                    c.schema = new_schema;
                    self.cat.composites.insert(oid, Arc::new(c));
                } else if let Some(r) = self.cat.ranges.get(&oid).cloned() {
                    let mut r = (*r).clone();
                    // (Its multirange type stays where it is.)
                    self.cat.multirange_schemas.entry(r.multi_oid).or_insert(r.schema);
                    r.schema = new_schema;
                    self.cat.ranges.insert(oid, Arc::new(r));
                }
                self.follow_renames(&before, &[super::stored::Change::Type(oid)])?;
                self.save()?;
                Ok(may.done(format!("ALTER {}", super::object_type_word(kind))))
            }
            O::ObjectOpclass | O::ObjectOpfamily => {
                self.set_schema_opc(kind == O::ObjectOpfamily, s)
            }
            O::ObjectConversion => self.set_schema_conversion(s),
            _ => Err(crate::error::unsupported("this ALTER ... SET SCHEMA")),
        }
    }

    // ── TRUNCATE / LOCK ──

    pub(super) fn truncate(&mut self, s: &pb::TruncateStmt) -> Result<String> {
        let mut tables: Vec<Arc<Table>> = Vec::new();
        for r in &s.relations {
            let Some(NodeEnum::RangeVar(rv)) = inner(r) else {
                continue;
            };
            // (RangeVarCallbackForTruncate.)
            let check = |d: &Self, r: &Relation| match r {
                Relation::Table(t) => d.require_rel_priv(t.oid, crate::catalog::acl::TRUNCATE, false),
                _ => Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{}\" is not a table", rv.relname),
                )),
            };
            let Some(Relation::Table(t)) = self.open_locked(rv, |_| lockmode::ACCESS_EXCLUSIVE, check)? else {
                return Err(crate::catalog::no_such_relation(
                    Self::rv_schema(rv),
                    &rv.relname,
                ));
            };
            if !rv.inh && t.partkey.is_some() {
                return Err(Error::new(code::WRONG_OBJECT_TYPE, "cannot truncate only a partitioned table")
                    .hint("Do not specify the ONLY keyword, or use TRUNCATE ONLY on the partitions directly."));
            }
            self.not_others(t.schema, "truncate")?;
            // Without ONLY, the inheritance children too.
            let all = if rv.inh {
                self.lock_inheritors(t.oid, lockmode::ACCESS_EXCLUSIVE)?;
                self.cat.inheritors(t.oid)
            } else {
                vec![t.oid]
            };
            let my_temp = self.cat.schema_unchecked("pg_temp").map(|s| s.oid);
            for oid in all {
                let Some(t) = self.cat.table(oid).cloned() else {
                    continue;
                };
                if tables.iter().any(|x| x.oid == oid) {
                    continue;
                }
                // (Another session's temporary child is left alone.)
                if t.temporary && Some(t.schema) != my_temp {
                    self.unlock_relation(oid, lockmode::ACCESS_EXCLUSIVE);
                    continue;
                }
                // (Inherited TRUNCATE checks the parent's privileges only.)
                self.not_in_use(t.oid, "TRUNCATE", &t.name)?;
                // truncate_check_rel: a foreign table's wrapper would do it.
                if let Some(e) = self.cat.fdw_modify_error(&t, "truncate") {
                    return Err(e);
                }
                // (restrict_nonsystem_relation_kind, as GetFdwRoutineForRelation checks it.)
                if t.foreign.is_some() && crate::session::settings::restricted_kinds(&self.ctx.sess.settings.borrow()).1 {
                    return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "access to non-system foreign table is restricted"));
                }
                tables.push(t);
            }
        }
        let cascade = s.behavior == pb::DropBehavior::DropCascade as i32;
        // Tables referencing these through foreign keys, round by round as
        // heap_truncate_find_FKs finds them (each round's in OID order); a referencing
        // partitioned table's partitions reference them too (their clones of its key).
        loop {
            let mut found: Vec<Arc<Table>> = Vec::new();
            for t in tables.clone() {
                for (child, _) in self.cat.referencing_fks(t.oid) {
                    if tables.iter().chain(&found).any(|x| x.oid == child.oid) {
                        continue;
                    }
                    if !cascade {
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            "cannot truncate a table referenced in a foreign key constraint",
                        )
                        .detail(format!(
                            "Table \"{}\" references \"{}\".",
                            child.name, t.name
                        ))
                        .hint(format!(
                            "Truncate table \"{}\" at the same time, or use TRUNCATE ... CASCADE.",
                            child.name
                        )));
                    }
                    for oid in self.cat.inheritors(child.oid) {
                        if let Some(p) = self.cat.table(oid).cloned()
                            && (oid == child.oid || p.partbound.is_some())
                            && !tables.iter().chain(&found).any(|x| x.oid == oid)
                        {
                            found.push(p);
                        }
                    }
                }
            }
            if found.is_empty() {
                break;
            }
            found.sort_by_key(|t| t.oid);
            for child in found {
                self.require_rel_priv(child.oid, crate::catalog::acl::TRUNCATE, false)?;
                self.note_lock(child.oid, lockmode::ACCESS_EXCLUSIVE)?;
                self.notice(format!("truncate cascades to table \"{}\"", child.name));
                self.not_in_use(child.oid, "TRUNCATE", &child.name)?;
                tables.push(child);
            }
        }
        // (Each table's statistics are reset below: `refresh_after_locks`.)
        let locked: Vec<u32> = tables.iter().map(|t| t.oid).collect();
        self.refresh_after_locks(&locked)?;
        let tables: Vec<Arc<Table>> =
            tables.into_iter().map(|t| self.cat.tables.get(&t.oid).cloned().unwrap_or(t)).collect();
        if s.restart_seqs {
            // (Before a trigger runs or a row goes: object_ownercheck of every sequence.)
            for oid in tables.iter().flat_map(|t| self.owned_seqs(t.oid)).collect::<Vec<u32>>() {
                if let Some(q) = self.cat.sequences.get(&oid).cloned() {
                    self.require_owner(q.owner, "sequence", &q.name)?;
                }
            }
        }
        // BEFORE TRUNCATE triggers of every table fire first, AFTER ones once all are empty.
        use crate::catalog::trigger_type as tt;
        let mut trigs = Vec::with_capacity(tables.len());
        for t in &tables {
            trigs.push(self.looking(|b| b.bound_triggers(t))?);
        }
        for (t, b) in tables.iter().zip(&trigs) {
            crate::exec::trigger::statement(b, t, true, tt::TRUNCATE, &[], self.ctx)?;
        }
        // (Foreign tables go to their wrappers afterwards, a server's all in one call:
        // ExecuteTruncateGuts's per-server lists.)
        let mut foreign: Vec<(u32, Vec<Arc<Table>>)> = Vec::new();
        for t in &tables {
            if let Some(f) = &t.foreign {
                match foreign.iter_mut().find(|(s, _)| *s == f.server) {
                    Some((_, v)) => v.push(t.clone()),
                    None => foreign.push((f.server, vec![t.clone()])),
                }
                continue;
            }
            // ExecuteTruncateGuts gives the TOAST table new files too, under its own
            // AccessExclusiveLock (and its index's).
            if t.toast != 0 {
                self.note_lock(t.toast, lockmode::ACCESS_EXCLUSIVE)?;
                self.note_lock(t.toast + 1, lockmode::ACCESS_EXCLUSIVE)?;
            }
            // (reindex_relation, or RelationTruncateIndexes.)
            if t.partkey.is_none() {
                for i in t.indexes.iter().chain(&t.pkey_index) {
                    self.note_lock(*i, lockmode::ACCESS_EXCLUSIVE)?;
                }
            }
            if t.partkey.is_none() && !self.ctx.txn.borrow().storage_new_here(t.oid) {
                crate::exec::sizing::estkeep::before_truncate(t, self.ctx);
            }
            // (ExecuteTruncateGuts', for a table others may have read.)
            if !t.temporary && !self.ctx.txn.borrow().storage_new_here(t.oid) {
                self.ctx.txn.borrow().ssi_write_table(t.oid)?;
            }
            crate::exec::dml::truncate(t, self.ctx)?;
            crate::exec::pgstat::count_truncate(self.ctx, t.oid);
            // (Its indexes are built again, each by a scan of the emptied table:
            // RelationTruncateIndexes' or reindex_relation's index_build.)
            if t.partkey.is_none() {
                for _ in t.indexes.iter().chain(&t.pkey_index) {
                    crate::exec::pgstat::count_seqscan(self.ctx, t.oid);
                }
            }
            if t.partkey.is_none() {
                // ON COMMIT DELETE ROWS, or a table given its files in this subtransaction:
                // emptied in place (heap_truncate_one_rel), its statistics as the index
                // rebuilds leave them.
                let in_place = self.ctx.sess.on_commit_truncating.get()
                    || self.ctx.txn.borrow().storage_new_here(t.oid);
                if in_place {
                    self.truncated_in_place(t);
                } else {
                    self.reset_stats(t);
                }
                // New files for the heap, its TOAST table and index, and its indexes; unless
                // it was created or given new files in this subtransaction, when it's emptied
                // in place (heap_truncate_one_rel).
                let mut txn = self.ctx.txn.borrow_mut();
                if !txn.storage_new_here(t.oid) {
                    txn.mark_new_storage(t.oid);
                    drop(txn);
                    self.cat.truncate_files(t);
                    let xmin = self.recent_xmin();
                    self.set_frozen_xid(t, xmin);
                    self.rebuild_invalid_indexes(t, false)?;
                } else {
                    // In-place TRUNCATE has no file change to trigger the
                    // native rebuild at statement end. Empty its pages now.
                    drop(txn);
                    for oid in &t.indexes {
                        if let Some(ix) = self.cat.indexes.get(oid).cloned()
                            && crate::ext::index_am::is_native(&self.cat, &ix.method)
                        {
                            self.build_index(t, &ix)?;
                        }
                    }
                }
            }
        }
        // One change stream record for the tables logically logged (xl_heap_truncate).
        {
            let logged: Vec<&Table> = tables.iter().map(|t| &**t).collect();
            crate::repl::log::truncate(&logged, cascade, s.restart_seqs, self.ctx)?;
        }
        // Then the foreign tables, by server (ExecForeignTruncate).
        for (_, rels) in &foreign {
            crate::ext::postgres_fdw::modify::truncate(rels, cascade, s.restart_seqs, self.ctx)?;
        }
        // Then the sequences, each with a new file too.
        if s.restart_seqs {
            // The sequences their columns own: serial and identity ones, and any made theirs
            // with ALTER SEQUENCE ... OWNED BY. (Not the one a partition's identity column
            // draws from: that is its parent's.)
            let seqs: Vec<u32> = tables.iter().flat_map(|t| self.owned_seqs(t.oid)).collect();
            for oid in seqs {
                let sq = self.lock_sequence(oid, lockmode::ACCESS_EXCLUSIVE)?;
                self.new_seq_file(&sq, Some(sq.start), false)?;
            }
        }
        // A hash partitioned table of an older build that lost all of its rows is as a new one.
        for t in tables.iter().filter(|t| t.partkey.is_some()) {
            let emptied = |o: &u32| tables.iter().any(|x| x.oid == *o && x.foreign.is_none());
            if let Some(new) = self.cat.table(t.oid).and_then(|t| crate::catalog::partition::with_key_hash(&self.cat, t))
                && self.cat.inheritors(t.oid).iter().all(emptied)
            {
                self.cat.partition_old_order.remove(&t.oid);
                self.cat.put_table(new);
            }
        }
        for (t, b) in tables.iter().zip(&trigs) {
            crate::exec::trigger::statement(b, t, false, tt::TRUNCATE, &[], self.ctx)?;
        }
        self.save()?;
        Ok("TRUNCATE TABLE".into())
    }

    pub(super) fn lock(&mut self, s: &pb::LockStmt) -> Result<String> {
        self.lock_nowait = s.nowait;
        let r = self.lock_tables(s);
        self.lock_nowait = false;
        r
    }

    fn lock_tables(&mut self, s: &pb::LockStmt) -> Result<String> {
        for r in &s.relations {
            let Some(NodeEnum::RangeVar(rv)) = inner(r) else {
                continue;
            };
            // RangeVarCallbackForLockTable: tables and views only.
            let check = |d: &Self, rel: &Relation| {
                let kind = match rel {
                    Relation::Table(t) => t.relkind(),
                    Relation::View(v) if v.materialized => 'm',
                    Relation::View(_) => 'v',
                    Relation::Sequence(_) => 'S',
                    Relation::Index(i) => {
                        if d.cat.tables.get(&i.table).is_some_and(|t| t.partkey.is_some()) {
                            'I'
                        } else {
                            'i'
                        }
                    }
                };
                if !matches!(kind, 'r' | 'p' | 'v') {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!("cannot lock relation \"{}\"", rv.relname),
                    )
                    .detail(format!(
                        "This operation is not supported for {}.",
                        super::foreign::relkind_plural(kind)
                    )));
                }
                d.require_rel_priv(rel.oid(), lock_acl_mask(s.mode), true)
            };
            let Some(rel) = self.open_locked(rv, |_| s.mode, check)? else {
                // A system catalog or view (pg_dump --schema=pg_catalog locks them all).
                if let Some(t) =
                    system::SysTable::lookup(Self::rv_schema(rv), &rv.relname, self.search_path())
                {
                    self.require_rel_priv(t.oid(), lock_acl_mask(s.mode), true)?;
                    self.note_lock(t.oid(), s.mode)?;
                    continue;
                }
                return Err(crate::catalog::no_such_relation(
                    Self::rv_schema(rv),
                    &rv.relname,
                ));
            };
            match &rel {
                Relation::View(v) => self.lock_view(v, s.mode, &mut vec![v.oid])?,
                _ if rv.inh => {
                    // (LockTableRecurse goes over the children there were when it began.)
                    for c in self.cat.inheritors(rel.oid()).into_iter().skip(1) {
                        if !self.note_lock_ok(c, s.mode)? {
                            self.unlock_relation(c, s.mode);
                        }
                    }
                    self.refresh_catalog()?;
                }
                _ => {}
            }
        }
        Ok("LOCK TABLE".into())
    }

    /// Lock relation `oid` in `mode` (a lockdefs.h number) unless it isn't free (SKIP
    /// LOCKED): Ok(false) then.
    pub(super) fn try_lock(&self, oid: u32, mode: i32) -> Result<bool> {
        let Some(lm) = crate::txn::locks::LockMode::from_number(mode) else {
            return Ok(true);
        };
        let rel = crate::sql::binder::perms::rel_word(&self.cat, oid).1;
        self.ctx.txn.borrow_mut().lock_relation(
            oid,
            lm,
            crate::txn::locks::WaitPolicy::SkipLocked,
            &|| rel.clone(),
        )
    }

    /// After waiting for a lock: the catalog as other transactions left it (what Postgres
    /// sees through the invalidations its lock acquisition accepts), with this command's edits
    /// so far carried onto it (an ANALYZE's relations before the one it waited for), and
    /// `synced` moved along. (It took `cur` without them, and kept the old base: the
    /// edits were lost, and the commit merged from the old base, so a record the other
    /// transaction and this command both changed since, an autovacuum worker's statistics of a
    /// table this command then rewrote or dropped, failed as a "concurrent schema change".)
    pub(super) fn refresh_catalog(&mut self) -> Result<()> {
        let cur = self.ctx.txn.borrow().catalog();
        if cur.version != self.synced.version {
            let cat = catmerge::merge(&self.synced, &self.cat, &cur)?;
            self.path = self.path.over(&cur);
            (self.cat, self.synced) = (cat, cur);
        }
        Ok(())
    }

    /// After locking relations `rels` whose statistics the command then writes (CREATE INDEX's
    /// table, TRUNCATE's tables): what others committed while the locks were waited for (an
    /// autovacuum worker's statistics of one of them) is seen, as AcceptInvalidationMessages
    /// does at every lock, unless one of them is gone meanwhile (that still fails at commit).
    /// Without it the command's statistics merged from the catalog before the wait, and the
    /// commit failed as a "concurrent schema change". (Nothing to do when nothing committed
    /// meanwhile: `refresh_catalog` compares versions.)
    pub(super) fn refresh_after_locks(&mut self, rels: &[u32]) -> Result<()> {
        let cur = self.ctx.catalog();
        if rels.iter().all(|r| cur.tables.contains_key(r)) {
            self.refresh_catalog()?;
        }
        Ok(())
    }

    /// table_open(oid, mode) of a command that then rewrites the table or writes its catalog
    /// entries (REINDEX, CLUSTER, ALTER TABLE; VACUUM's loop and CREATE INDEX / TRUNCATE refresh
    /// the same way): the lock, then the catalog as others left it once the lock is held
    /// (`refresh_catalog`, the AcceptInvalidationMessages of LockRelationOid), and the table (or
    /// materialized view's storage) read again from it. What the command copied before the lock
    /// is stale: a copy written back would undo what was committed meanwhile, or fail the commit
    /// as a concurrent schema change (a statistics target set, an autovacuum worker's ANALYZE).
    /// Only the command's own relations are read again, never the whole catalog: the refresh
    /// costs nothing when nothing committed meanwhile, and what did is merged by pointer.
    pub(super) fn lock_and_reread(&mut self, oid: u32, mode: i32) -> Result<Arc<Table>> {
        self.note_lock(oid, mode)?;
        self.reread(oid)
    }

    /// `lock_and_reread` of a table the command rewrites, ACCESS EXCLUSIVE, with its indexes, which
    /// it builds again (finish_heap_swap's reindex_relation).
    pub(super) fn lock_to_rewrite(&mut self, oid: u32) -> Result<Arc<Table>> {
        let t = self.lock_and_reread(oid, lockmode::ACCESS_EXCLUSIVE)?;
        for i in t.indexes.iter().chain(&t.pkey_index) {
            self.note_lock(*i, lockmode::ACCESS_EXCLUSIVE)?;
        }
        self.reread(oid)
    }

    /// The table `oid` read again once the command's locks are held (`lock_and_reread`).
    pub(super) fn reread(&mut self, oid: u32) -> Result<Arc<Table>> {
        let name = crate::sql::binder::perms::rel_word(&self.cat, oid).1;
        self.refresh_catalog()?;
        self.cat
            .index_table(oid)
            .ok_or_else(|| crate::catalog::no_such_relation(None, &name))
    }

    /// Lock relation `oid` in `mode` (a lockdefs.h number) until the transaction ends;
    /// pg_locks shows it.
    /// The AccessExclusiveLock a new relation's creator holds on it (heap_create_with_catalog's
    /// and index_create's LockRelationOid): no one else can see it to wait for it.
    pub(super) fn lock_new_relation(&self, oid: u32) -> Result<()> {
        self.ctx.txn.borrow_mut().lock_relation(
            oid,
            crate::txn::locks::LockMode::AccessExclusive,
            crate::txn::locks::WaitPolicy::Block,
            &|| oid.to_string(),
        )?;
        Ok(())
    }

    pub(super) fn note_lock(&self, oid: u32, mode: i32) -> Result<()> {
        if !self.lock_seen(oid, mode, false)? {
            let rel = crate::sql::binder::perms::rel_word(&self.cat, oid).1;
            return Err(crate::catalog::no_such_relation(None, &rel));
        }
        Ok(())
    }

    /// `note_lock`, false where it fails as "relation does not exist" (another transaction
    /// dropped it while its lock was waited for): for a command that skips such a relation,
    /// as vacuum_open_relation's caller and ReindexMultipleInternal (REINDEXOPT_MISSING_OK) do.
    pub(super) fn note_lock_ok(&self, oid: u32, mode: i32) -> Result<bool> {
        self.lock_seen(oid, mode, false)
    }

    /// Lock relation `oid` in `mode`, true when it is still there once the lock is held: under
    /// the name it had if the command found it by that (`named`), under any if by its oid (a
    /// child, a partition, an index: relation_open doesn't look at names).
    pub(super) fn lock_seen(&self, oid: u32, mode: i32, named: bool) -> Result<bool> {
        const MODES: [&str; 9] = [
            "",
            "AccessShareLock",
            "RowShareLock",
            "RowExclusiveLock",
            "ShareUpdateExclusiveLock",
            "ShareLock",
            "ShareRowExclusiveLock",
            "ExclusiveLock",
            "AccessExclusiveLock",
        ];
        let Some(&name) = MODES.get(mode as usize).filter(|n| !n.is_empty()) else {
            return Ok(true);
        };
        let Some(lm) = crate::txn::locks::LockMode::from_number(mode) else {
            return Ok(true);
        };
        let rel = crate::sql::binder::perms::rel_word(&self.cat, oid).1;
        let policy = if self.lock_nowait {
            crate::txn::locks::WaitPolicy::NoWait
        } else {
            crate::txn::locks::WaitPolicy::Block
        };
        crate::engine::hold_at(|| format!("relation lock {rel} {name}"));
        self.ctx.txn.borrow_mut().lock_relation(oid, lm, policy, &|| rel.clone())?;
        // RangeVarGetRelidExtended: the name looked up again once the lock is held; a
        // relation another transaction dropped or renamed meanwhile isn't there by it. What
        // others changed is what the transaction's catalog took in since this command read it.
        let now = self.ctx.txn.borrow().catalog();
        if now.version != self.synced.version && oid >= crate::catalog::FIRST_USER_OID {
            let (was, was_name) = crate::sql::binder::perms::rel_word(&self.synced, oid);
            let (word, name) = crate::sql::binder::perms::rel_word(&now, oid);
            if was != "relation" && (word == "relation" || named && name != was_name) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// LockViewRecurse: the relations a view's query reads are locked too, checked as the
    /// view's owner (as the user, for a security_invoker view).
    fn lock_view(
        &self,
        v: &crate::catalog::ViewDef,
        mode: i32,
        ancestors: &mut Vec<u32>,
    ) -> Result<()> {
        let user = if v.option("security_invoker") { self.me() } else { v.owner };
        let q = v.query.look()?;
        let Some(ne) = q.kind() else {
            return Ok(());
        };
        let mut ctes = HashSet::new();
        for (node, _, _, _) in ne.nodes() {
            if let pg_query::NodeRef::CommonTableExpr(c) = node {
                ctes.insert(c.ctename.clone());
            }
        }
        for (node, _, _, _) in ne.nodes() {
            let pg_query::NodeRef::RangeVar(rv) = node else {
                continue;
            };
            if rv.schemaname.is_empty() && ctes.contains(&rv.relname) {
                continue;
            }
            let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
            // (By the names the view was stored with, which nobody is asked USAGE for again.)
            let found = match v.query.has_table() {
                true => v.query.uses.relation(schema, &rv.relname).and_then(|oid| self.cat.relation_by_oid(oid)),
                false => self.cat.lookup(schema, &rv.relname, &self.search_path().as_bound())?,
            };
            let Some(rel) = found else {
                continue;
            };
            let oid = rel.oid();
            let view = match &rel {
                Relation::Table(t) if matches!(t.relkind(), 'r' | 'p') => None,
                Relation::View(w) if !w.materialized => Some(w.clone()),
                _ => continue,
            };
            if ancestors.contains(&oid) {
                continue;
            }
            if !self.cat.is_superuser(user)
                && self
                    .cat
                    .rel_mask(oid, user, self.db_owner())
                    .is_some_and(|(p, _)| p & lock_acl_mask(mode) == 0)
            {
                let (word, name) = crate::sql::binder::perms::rel_word(&self.cat, oid);
                return Err(Error::new(
                    code::INSUFFICIENT_PRIVILEGE,
                    format!("permission denied for {word} {name}"),
                ));
            }
            self.note_lock(oid, mode)?;
            match view {
                Some(w) => {
                    ancestors.push(oid);
                    crate::stack::guard(|| self.lock_view(&w, mode, ancestors))?;
                    ancestors.pop();
                }
                None if rv.inh => {
                    for c in self.cat.inheritors(oid).into_iter().skip(1) {
                        self.note_lock(c, mode)?;
                    }
                }
                None => {}
            }
        }
        Ok(())
    }
}

/// CheckAttributeType: a table's column can't hold its own row type (directly, in an
/// array, a domain or another composite).
fn check_not_self_member(t: &Table, ty: &DataType) -> Result<()> {
    fn contains(ty: &DataType, target: u32) -> bool {
        match ty {
            DataType::Row(r) => {
                r.oid == target || r.fields.iter().any(|(_, f)| contains(f, target))
            }
            DataType::Array(e) => contains(e, target),
            _ => false,
        }
    }
    if t.rowtype != 0 && contains(ty, t.rowtype) {
        return Err(Error::new(
            code::INVALID_TABLE_DEFINITION,
            format!("composite type {} cannot be made a member of itself", t.name),
        ));
    }
    Ok(())
}

/// Lock modes (as LOCK TABLE numbers them).
pub(super) mod lockmode {
    pub const ACCESS_SHARE: i32 = 1;
    pub const ROW_SHARE: i32 = 2;
    pub const ROW_EXCLUSIVE: i32 = 3;
    pub const SHARE_UPDATE_EXCLUSIVE: i32 = 4;
    pub const SHARE: i32 = 5;
    pub const SHARE_ROW_EXCLUSIVE: i32 = 6;
    pub const EXCLUSIVE: i32 = 7;
    pub const ACCESS_EXCLUSIVE: i32 = 8;
}

/// AlterTableGetRelOptionsLockLevel: what changing these options locks.
fn reloptions_lock(def: Option<&pb::Node>) -> i32 {
    let items: Vec<pb::Node> = match def.and_then(inner) {
        Some(NodeEnum::List(l)) => l.items.clone(),
        _ => Vec::new(),
    };
    let mut level = 0;
    for d in def_elems(&items) {
        let name = if d.defnamespace.is_empty() {
            d.defname.clone()
        } else {
            format!("{}.{}", d.defnamespace, d.defname)
        };
        let l = match name.as_str() {
            "security_barrier" | "security_invoker" | "check_option" | "user_catalog_table" => {
                lockmode::ACCESS_EXCLUSIVE
            }
            n if n.starts_with("toast.")
                || n.starts_with("autovacuum_")
                || matches!(
                    n,
                    "fillfactor"
                        | "parallel_workers"
                        | "toast_tuple_target"
                        | "vacuum_index_cleanup"
                        | "vacuum_truncate"
                        | "vacuum_max_eager_freeze_failure_rate"
                        | "log_autovacuum_min_duration"
                ) =>
            {
                lockmode::SHARE_UPDATE_EXCLUSIVE
            }
            _ => lockmode::ACCESS_EXCLUSIVE,
        };
        level = level.max(l);
    }
    if level == 0 { lockmode::ACCESS_EXCLUSIVE } else { level }
}

/// AlterTableGetLockLevel for one subcommand.
pub(super) fn alter_cmd_lock(cmd: &pb::AlterTableCmd) -> i32 {
    use pb::AlterTableType as A;
    match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
        A::AtSetStatistics
        | A::AtClusterOn
        | A::AtDropCluster
        | A::AtSetOptions
        | A::AtResetOptions
        | A::AtValidateConstraint
        | A::AtAttachPartition
        | A::AtDetachPartitionFinalize => lockmode::SHARE_UPDATE_EXCLUSIVE,
        A::AtDetachPartition => match cmd.def.as_deref().and_then(inner) {
            Some(NodeEnum::PartitionCmd(p)) if p.concurrent => lockmode::SHARE_UPDATE_EXCLUSIVE,
            _ => lockmode::ACCESS_EXCLUSIVE,
        },
        A::AtEnableTrig
        | A::AtEnableAlwaysTrig
        | A::AtEnableReplicaTrig
        | A::AtEnableTrigAll
        | A::AtEnableTrigUser
        | A::AtDisableTrig
        | A::AtDisableTrigAll
        | A::AtDisableTrigUser => lockmode::SHARE_ROW_EXCLUSIVE,
        A::AtAddConstraint | A::AtReAddConstraint => match cmd.def.as_deref().and_then(inner) {
            Some(NodeEnum::Constraint(c)) if c.contype == pb::ConstrType::ConstrForeign as i32 => {
                lockmode::SHARE_ROW_EXCLUSIVE
            }
            _ => lockmode::ACCESS_EXCLUSIVE,
        },
        A::AtSetRelOptions | A::AtResetRelOptions => reloptions_lock(cmd.def.as_deref()),
        _ => lockmode::ACCESS_EXCLUSIVE,
    }
}

impl Ddl<'_, '_> {
    /// The tables below `t` that a form of ALTER TABLE on it asks CheckAlterTableIsSafe of: all of them, only as far down as
    /// the change goes on (a child that keeps its column or constraint stops it), or none (a key, a NO INHERIT constraint,
    /// identity, triggers).
    fn descendants_checked(&self, t: &Table, c: &pb::AlterTableCmd) -> Vec<u32> {
        use pb::AlterTableType as A;
        let column = |t: &Table, name: &str| t.columns.iter().position(|k| k.name == name && !k.dropped);
        let not_null = |t: &Table, name: &str| {
            let at = column(t, name)?;
            t.constraints.iter().find(|k| matches!(k.kind, ConstraintKind::NotNull { column } if column == at)).cloned()
        };
        // Level by level, below the tables `goes_on` says the change reaches further from.
        let walk = |goes_on: &dyn Fn(&Table) -> bool| {
            let (mut out, mut from) = (Vec::new(), vec![t.oid]);
            while let Some(p) = from.pop() {
                for &k in self.cat.children(p) {
                    if !out.contains(&k) {
                        out.push(k);
                        if self.cat.tables.get(&k).is_some_and(|k| goes_on(k)) {
                            from.push(k);
                        }
                    }
                }
            }
            out
        };
        let all = || self.cat.inheritors(t.oid).split_off(1);
        let gains_not_null = |col: &str| match not_null(t, col) {
            None if column(t, col).is_some() => walk(&|k| not_null(k, col).is_none()),
            _ => Vec::new(),
        };
        let inherited_only = |k: &Constraint| k.inhcount == 1 && !k.islocal;
        let loses_not_null = |col: &str| match not_null(t, col) {
            Some(k) if !k.no_inherit => walk(&|k| not_null(k, col).is_some_and(|k| inherited_only(&k))),
            _ => Vec::new(),
        };
        match A::try_from(c.subtype).unwrap_or(A::Undefined) {
            A::AtAddColumn => match c.def.as_deref().and_then(inner) {
                Some(NodeEnum::ColumnDef(d)) if column(t, &d.colname).is_none() => walk(&|k| column(k, &d.colname).is_none()),
                _ => Vec::new(),
            },
            // (A column of the partition key can't go: that is said first.)
            A::AtDropColumn => match column(t, &c.name) {
                Some(i) if !self.partkey_uses(t, i) => walk(&|k| column(k, &c.name).is_some_and(|i| k.columns[i].inhcount == 1 && !k.columns[i].islocal)),
                _ => Vec::new(),
            },
            // (ATExecSetNotNull looks for the constraint first, set_attnotnull asks: a child that has one isn't asked.)
            A::AtSetNotNull => {
                let mut out = gains_not_null(&c.name);
                out.retain(|k| self.cat.tables.get(k).is_some_and(|k| not_null(k, &c.name).is_none()));
                out
            }
            A::AtDropNotNull => loses_not_null(&c.name),
            A::AtAlterColumnType if column(t, &c.name).is_none() => Vec::new(),
            A::AtColumnDefault | A::AtSetExpression | A::AtDropExpression | A::AtSetStatistics | A::AtSetStorage | A::AtAlterColumnType => all(),
            A::AtAddConstraint => {
                let Some(NodeEnum::Constraint(k)) = c.def.as_deref().and_then(inner) else { return Vec::new() };
                match pb::ConstrType::try_from(k.contype) {
                    Ok(pb::ConstrType::ConstrCheck) if !k.is_no_inherit => {
                        walk(&|t: &Table| k.conname.is_empty() || !t.constraints.iter().any(|x| x.name == k.conname))
                    }
                    Ok(pb::ConstrType::ConstrNotnull) if !k.is_no_inherit => names(&k.keys).first().map_or(Vec::new(), |c| gains_not_null(c)),
                    // (A primary key makes its columns NOT NULL first.)
                    Ok(pb::ConstrType::ConstrPrimary) => names(&k.keys).iter().flat_map(|c| gains_not_null(c)).collect(),
                    Ok(pb::ConstrType::ConstrForeign) if t.partkey.is_some() => all(),
                    _ => Vec::new(),
                }
            }
            // (ATCheckPartitionsNotInUse looks at every partition before it looks for the constraint.)
            A::AtDropConstraint if t.partkey.is_some() => all(),
            A::AtDropConstraint => match t.constraints.iter().find(|k| k.name == c.name) {
                Some(Constraint { kind: ConstraintKind::Check { no_inherit: false, .. }, .. }) => {
                    walk(&|t| t.constraints.iter().any(|k| k.name == c.name && inherited_only(k)))
                }
                Some(Constraint { kind: ConstraintKind::NotNull { column }, .. }) => loses_not_null(&t.columns[*column].name),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Schema `schema` isn't another session's for temporary objects, whose tables nobody else may `act` on.
    pub(super) fn not_others(&self, schema: u32, act: &str) -> Result<()> {
        if self.ctx.sess.others_temp(&self.cat, schema) {
            return Err(crate::sql::binder::perms::others_temporary(act));
        }
        Ok(())
    }

    /// CheckTableNotInUse: not while this session's queries use the table, nor with
    /// trigger events on it still pending (deferred). A deferred unique or exclusion
    /// constraint's recheck of a row is one (unique_key_recheck): what the statement does to
    /// the rows would leave it nothing to look at.
    pub(super) fn not_in_use(&self, oid: u32, stmt: &str, name: &str) -> Result<()> {
        self.ctx.sess.check_not_in_use(oid, stmt, name)?;
        let txn = self.ctx.txn.borrow();
        if txn.deferred_triggers.iter().any(|d| d.table == oid) || txn.deferred.iter().any(|d| d.table == oid && d.recheck.is_some()) {
            return Err(Error::new(
                code::OBJECT_IN_USE,
                format!("cannot {stmt} \"{name}\" because it has pending trigger events"),
            ));
        }
        Ok(())
    }

    /// `not_in_use` of all under table `oid`, which a command goes on to. A check of a row there that waits for COMMIT has the
    /// row as it was: a rewrite would lose it.
    pub(super) fn inheritors_not_in_use(&self, oid: u32, stmt: &str) -> Result<()> {
        for o in self.cat.inheritors(oid).into_iter().skip(1) {
            if let Some(x) = self.cat.table(o) {
                self.not_in_use(o, stmt, &x.name)?;
            }
        }
        Ok(())
    }

    /// The relation locks an ALTER TABLE takes (for pg_locks): the table at the strongest
    /// level its subcommands need, and what they open besides.
    fn note_alter_locks(&mut self, t: &Table, cmds: &[pb::Node], recurse: bool) -> Result<()> {
        use pb::AlterTableType as A;
        let level = alter_level(cmds);
        let cmds: Vec<&pb::AlterTableCmd> = cmds
            .iter()
            .filter_map(|c| match inner(c) {
                Some(NodeEnum::AlterTableCmd(c)) => Some(&**c),
                _ => None,
            })
            .collect();
        let indexes = |tb: &Table| -> Vec<u32> {
            let mut v: Vec<u32> = tb.indexes.clone();
            v.extend(tb.pkey_index);
            v
        };
        for c in cmds {
            // What recurses locks the descendants as the table (find_all_inheritors).
            let recurses = match A::try_from(c.subtype).unwrap_or(A::Undefined) {
                A::AtAddColumn
                | A::AtDropColumn
                | A::AtColumnDefault
                | A::AtSetNotNull
                | A::AtDropNotNull
                | A::AtSetExpression
                | A::AtDropExpression
                | A::AtSetStatistics
                | A::AtSetStorage
                | A::AtAlterColumnType
                | A::AtAddConstraint => true,
                // (Identity isn't inherited by plain inheritance children.)
                A::AtAddIdentity | A::AtSetIdentity | A::AtDropIdentity => t.partkey.is_some(),
                // (Nor is a constraint that is NO INHERIT, as keys and foreign keys of a plain table are.)
                A::AtDropConstraint | A::AtAlterConstraint => {
                    let name = match c.def.as_deref().and_then(inner) {
                        Some(NodeEnum::AtalterConstraint(a)) => &a.conname,
                        Some(NodeEnum::Constraint(k)) => &k.conname,
                        _ => &c.name,
                    };
                    let k = t.constraints.iter().find(|k| k.name == *name);
                    t.partkey.is_some()
                        || k.is_none_or(|k| match k.kind {
                            ConstraintKind::Check { no_inherit, .. } => !no_inherit,
                            ConstraintKind::NotNull { .. } => !k.no_inherit,
                            _ => false,
                        })
                }
                // (One already validated isn't looked at again.)
                A::AtValidateConstraint => {
                    let k = t.constraints.iter().find(|k| k.name == c.name);
                    k.is_some_and(|k| !k.validated && (t.partkey.is_some() || !matches!(k.kind, ConstraintKind::ForeignKey { .. })))
                }
                A::AtEnableTrig
                | A::AtEnableAlwaysTrig
                | A::AtEnableReplicaTrig
                | A::AtEnableTrigAll
                | A::AtEnableTrigUser
                | A::AtDisableTrig
                | A::AtDisableTrigAll
                | A::AtDisableTrigUser => t.partkey.is_some(),
                _ => false,
            };
            if recurse && recurses {
                self.lock_inheritors(t.oid, level)?;
                if new_index(c) {
                    // (18.6 doesn't ask. Its executor finds an index made meanwhile; here a statement that is writing the
                    // partition doesn't, and the index had only the rows from before. Who only reads it, and a check that waits for
                    // COMMIT, are in nobody's way.)
                    for o in self.cat.inheritors(t.oid).into_iter().skip(1) {
                        if let Some(x) = self.cat.table(o) {
                            self.ctx.sess.check_no_use(crate::session::state::Use::goes_on, o, "ALTER TABLE", &x.name)?;
                        }
                    }
                }
                let mine = self.cat.schema_unchecked("pg_temp").map(|s| s.oid);
                let theirs = |c: &u32| self.cat.table(*c).is_some_and(|c| c.temporary && Some(c.schema) != mine);
                if self.cat.inheritors(t.oid).iter().skip(1).any(theirs) {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot alter temporary tables of other sessions",
                    ));
                }
                for oid in self.descendants_checked(t, c) {
                    if let Some(child) = self.cat.tables.get(&oid) {
                        self.not_in_use(oid, "ALTER TABLE", &child.name)?;
                    }
                }
            }
            match A::try_from(c.subtype).unwrap_or(A::Undefined) {
                // ATExecChangeOwner goes on to the indexes, the TOAST table and the sequences
                // the table owns, in the same mode.
                A::AtChangeOwner => {
                    for i in indexes(t).into_iter().chain((t.toast != 0).then_some(t.toast)).chain(self.owned_seqs(t.oid)) {
                        self.note_lock(i, level)?;
                    }
                }
                // check_index_is_clusterable opens the index.
                A::AtClusterOn => {
                    if let Some(ix) = indexes(t)
                        .into_iter()
                        .find(|i| self.cat.indexes.get(i).is_some_and(|x| x.name == c.name))
                    {
                        self.note_lock(ix, lockmode::SHARE_UPDATE_EXCLUSIVE)?;
                    }
                }
                // ATExecSetRelOptions changes the TOAST table's too.
                A::AtSetRelOptions | A::AtResetRelOptions | A::AtReplaceRelOptions
                    if t.toast != 0 =>
                {
                    self.note_lock(t.toast, alter_cmd_lock(c))?;
                }
                // A foreign key locks the referenced table; checking existing rows plans a
                // query over both tables (opening their indexes).
                A::AtAddConstraint => {
                    let Some(NodeEnum::Constraint(k)) = c.def.as_deref().and_then(inner) else {
                        continue;
                    };
                    if k.contype != pb::ConstrType::ConstrForeign as i32 {
                        continue;
                    }
                    let Some(rv) = k.pktable.as_ref() else {
                        continue;
                    };
                    let r = match self.open_rel_locked(rv, lockmode::SHARE_ROW_EXCLUSIVE)? {
                        Some(Relation::Table(r)) => r,
                        Some(_) => continue,
                        None => return Err(crate::catalog::no_such_relation(Self::rv_schema(rv), &rv.relname)),
                    };
                    let ref_ix: Vec<u32> = indexes(&r)
                        .into_iter()
                        .filter(|i| self.cat.indexes.get(i).is_some_and(|x| x.unique))
                        .collect();
                    if k.skip_validation {
                        if let Some(i) = ref_ix.first() {
                            self.note_lock(*i, lockmode::ACCESS_SHARE)?;
                        }
                        continue;
                    }
                    for i in indexes(t).into_iter().chain(indexes(&r)) {
                        self.note_lock(i, lockmode::ACCESS_SHARE)?;
                    }
                }
                A::AtValidateConstraint => {
                    let Some(ConstraintKind::ForeignKey { ref_table, .. }) = t
                        .constraints
                        .iter()
                        .find(|k| k.name == c.name && !k.validated)
                        .map(|k| &k.kind)
                    else {
                        continue;
                    };
                    let Some(r) = self.cat.tables.get(ref_table).cloned() else {
                        continue;
                    };
                    self.note_lock(r.oid, lockmode::ROW_SHARE)?;
                    for i in indexes(t).into_iter().chain(indexes(&r)) {
                        self.note_lock(i, lockmode::ACCESS_SHARE)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// AlterTableGetLockLevel: the strongest lock ALTER TABLE's subcommands need (0: none).
pub(super) fn alter_level(cmds: &[pb::Node]) -> i32 {
    let level = |c| match inner(c) {
        Some(NodeEnum::AlterTableCmd(c)) => Some(alter_cmd_lock(c)),
        _ => None,
    };
    cmds.iter().filter_map(level).max().unwrap_or(0)
}

/// transformColumnNameList: a key column that isn't there (a system column can't be one).
fn fk_column_missing(n: &str) -> Error {
    if matches!(n, "tableoid" | "ctid" | "xmin" | "cmin" | "xmax" | "cmax") {
        return Error::new(
            code::FEATURE_NOT_SUPPORTED,
            "system columns cannot be used in foreign keys",
        );
    }
    Error::new(
        code::UNDEFINED_COLUMN,
        format!("column \"{n}\" referenced in foreign key constraint does not exist"),
    )
}

/// LockTableAclCheck: any of these privileges allows any lock mode; SELECT also ACCESS
/// SHARE, INSERT also up to ROW EXCLUSIVE.
fn lock_acl_mask(mode: i32) -> u32 {
    use crate::catalog::acl::{DELETE, INSERT, MAINTAIN, SELECT, TRUNCATE, UPDATE};
    let mut need = MAINTAIN | UPDATE | DELETE | TRUNCATE;
    if mode <= 1 {
        need |= SELECT;
    }
    if mode <= 3 {
        need |= INSERT;
    }
    need
}

/// The column a CHECK expression is named after: the only one it mentions, if it mentions
/// exactly one.
impl Ddl<'_, '_> {
    /// ALTER COLUMN TYPE: remember what depends on column `idx` of `t` for re-creation
    /// (RememberAllDependentForRebuilding), in pg_depend order (taken as oid order): each
    /// constraint on it (a not-null one goes first, as lcons puts it), foreign keys of other
    /// tables to it, and plain indexes. What a partition or inheritor has from its parent
    /// comes back when the parent's is re-created.
    fn remember_type_rebuilds(&mut self, t: &Table, idx: usize) {
        let name = t.columns[idx].name.as_str();
        let index_uses = |ix: &Index| {
            ix.include.contains(&idx)
                || ix.columns.iter().any(|c| match &c.key {
                    IndexKey::Column(c) => *c == idx,
                    IndexKey::Expr(e) => view_mentions(&e.sql, name),
                })
                || ix.predicate.as_ref().is_some_and(|p| view_mentions(&p.sql, name))
        };
        // (owner table, constraint oid), and plain index oids.
        let mut cons: Vec<(u32, u32, bool)> = Vec::new();
        let mut ixs: Vec<u32> = Vec::new();
        for c in &t.constraints {
            // Inherited constraints come back with their parent's (a merged local one merges
            // into that again, taking no oid), as do a partition's copies of its partitioned
            // table's keys and the constraints derived from a foreign key.
            if !c.islocal || c.parent != 0 || c.inhcount > 0 {
                continue;
            }
            let uses = match &c.kind {
                ConstraintKind::Check { expr, .. } => view_mentions(&expr.sql, name),
                ConstraintKind::NotNull { column } => *column == idx,
                ConstraintKind::ForeignKey { columns, .. } => columns.contains(&idx),
                k => k
                    .index()
                    .and_then(|i| self.cat.indexes.get(&i))
                    .is_some_and(|ix| index_uses(ix)),
            };
            if uses {
                cons.push((t.oid, c.oid, matches!(c.kind, ConstraintKind::NotNull { .. })));
            }
        }
        for o in self.cat.tables.values().filter(|o| o.oid != t.oid) {
            for c in &o.constraints {
                if let ConstraintKind::ForeignKey {
                    ref_table,
                    ref_columns,
                    ..
                } = &c.kind
                    && *ref_table == t.oid
                    && ref_columns.contains(&idx)
                    && c.parent == 0
                {
                    cons.push((o.oid, c.oid, false));
                }
            }
        }
        for i in t.indexes.iter().chain(&t.pkey_index) {
            // A partition's index of its partitioned table's comes back with that one.
            if let Some(ix) = self.cat.indexes.get(i)
                && !t.constraints.iter().any(|c| c.kind.index() == Some(ix.oid))
                && index_uses(ix)
                && ix.parent == 0
            {
                ixs.push(ix.oid);
            }
        }
        cons.sort_by_key(|c| c.1);
        ixs.sort();
        let pos = match self.type_rebuilds.iter().position(|r| r.table == t.oid) {
            Some(p) => p,
            None => {
                self.type_rebuilds.push(TypeRebuild {
                    table: t.oid,
                    cons: Vec::new(),
                    indexes: Vec::new(),
                    old_cols: (t.columns.iter())
                        .map(|c| (c.ty.clone(), c.collation.clone()))
                        .collect(),
                    local_not_nulls: Vec::new(),
                });
                self.type_rebuilds.len() - 1
            }
        };
        let r = &mut self.type_rebuilds[pos];
        if t.partbound.is_none() {
            for c in &t.constraints {
                if let ConstraintKind::NotNull { column } = c.kind
                    && column == idx
                    && c.islocal
                    && c.inhcount > 0
                    && !r.local_not_nulls.iter().any(|x| x.0 == column)
                {
                    r.local_not_nulls.push((column, c.name.clone()));
                }
            }
        }
        for (owner, oid, not_null) in cons {
            if r.cons.iter().any(|c| c.1 == oid) {
                continue;
            }
            if not_null {
                r.cons.insert(0, (owner, oid));
            } else {
                r.cons.push((owner, oid));
            }
        }
        for i in ixs {
            if !r.indexes.contains(&i) {
                r.indexes.push(i);
            }
        }
    }

    /// The types of index column `c`'s key before and after column `idx` of `old` got the type it has in `new`, where they differ. An
    /// expression's too: `(i + 0)` is a bigint once `i` is.
    fn key_types(&self, c: &crate::catalog::IndexColumn, idx: usize, old: &Arc<Table>, new: &Arc<Table>) -> Option<(DataType, DataType)> {
        let (from, to) = match &c.key {
            IndexKey::Column(k) if *k == idx => (old.columns[idx].ty.clone(), new.columns[idx].ty.clone()),
            IndexKey::Expr(e) if view_mentions(e.text(), &old.columns[idx].name) => {
                // (Over the new type it may not mean what it did, before `store_reprints` has it say so: then as it is printed, a
                // literal with its type, which is what 18.6 reads again.)
                let written = |t: &Arc<Table>| {
                    let node = {
                        let shown = crate::sql::ruleutils::def_text(self.ctx, Place::Key(old), e, false);
                        ast::parse_written_expr(shown.as_deref().unwrap_or(e.text())).ok()?
                    };
                    self.looking(|b| b.as_bound(|b| b.bind_over_table(t, &node, Clause::IndexExpr))).ok()
                };
                let ty = |t: &Arc<Table>| self.bound_def(Place::Key(t), e).ok().or_else(|| written(t)).map(|e| e.ty());
                (ty(old)?, ty(new)?)
            }
            _ => return None,
        };
        (from != to || matches!(c.key, IndexKey::Column(_))).then_some((from, to))
    }

    /// The operator classes and collations of index `ix`'s columns as column `idx` turns from its type in `old` into the one in `new`
    /// (None: as they are). The index is made again from its definition, which names no class that is its type's default one
    /// (get_opclass_name) and no collation that is its key's own: they become the new type's and the key's new ones. A class or a
    /// collation it names must go with the new type (ComputeIndexAttrs).
    fn classes_of_new_type(&self, ix: &crate::catalog::Index, idx: usize, old: &Arc<Table>, new: &Arc<Table>) -> Result<Option<Vec<(u32, Option<String>)>>> {
        let am = self.cat.access_method_by_name(&ix.method).map_or_else(|| system::access_method_oid(&ix.method), |a| a.oid);
        let mut out: Vec<(u32, Option<String>)> = ix.columns.iter().map(|c| (c.opclass, c.collation.clone())).collect();
        for (c, (o, coll)) in ix.columns.iter().zip(&mut out) {
            if match &c.key {
                IndexKey::Column(k) => *k == idx,
                IndexKey::Expr(e) => view_mentions(e.text(), &old.columns[idx].name),
            } {
                *coll = crate::sql::func::system::named_collation(self.ctx, old, c).map(str::to_string);
            }
            let Some((from, to)) = &self.key_types(c, idx, old, new) else { continue };
            let shown = self.cat.format_type(&to.without_typmod(), None, self.search_path());
            // (Its definition names a collation that isn't the key's own: nothing a type without one takes, before the class.)
            if system::type_collation(to) == 0 && coll.is_some() {
                return Err(Error::new(code::DATATYPE_MISMATCH, format!("collations are not supported by type {shown}")));
            }
            let was = self.cat.default_opclass(am, from);
            let class = if c.opclass != 0 { c.opclass } else { was };
            // (With options it is named all the same.)
            if class != was || !c.opclass_options.is_empty() {
                if let Some(oc) = self.cat.opclass_info(class)
                    && !self.cat.class_accepts(oc.intype, to)
                {
                    let name = match self.cat.opclass_visible(&oc, self.search_path()) {
                        true => oc.name.clone(),
                        false => format!("{}.{}", self.cat.schema_name(oc.schema), oc.name),
                    };
                    return Err(Error::new(code::DATATYPE_MISMATCH, format!("operator class \"{name}\" does not accept data type {shown}")));
                }
                *o = class;
                continue;
            }
            let now = self.cat.default_opclass(am, to);
            if now == 0 {
                return Err(Error::new(code::UNDEFINED_OBJECT, format!("data type {shown} has no default operator class for access method \"{}\"", ix.method))
                    .hint("You must specify an operator class for the index or define a default operator class for the data type."));
            }
            // (A made default class is recorded; Postgres's are implied.)
            *o = if self.cat.opclasses.contains_key(&now) { now } else { 0 };
        }
        Ok((!out.iter().zip(&ix.columns).all(|((o, coll), c)| *o == c.opclass && *coll == c.collation)).then_some(out))
    }

    /// Stored definition `d` bound over the catalog as this statement has made it, for its type and what it may call: nothing runs.
    fn bound_def(&self, place: Place, d: &crate::catalog::Def) -> Result<Expr> {
        crate::sql::binder::only_looking(|| self.planned_def(place, d))
    }

    /// `bound_def`, the calls that planning computes being computed: for the table's owner, in `as_owner`.
    fn planned_def(&self, place: Place, d: &crate::catalog::Def) -> Result<Expr> {
        let cat = Arc::new(self.cat.clone());
        let over = self.over(self.ctx, &cat);
        let mut b = crate::sql::binder::Binder::new(&over, Vec::new());
        b.cat = cat.clone();
        b.bind_own_def_at(place, d)
    }

    /// ComputeIndexAttrs and CheckPredicate, of index `ix` of `t` made anew once every column of the statement has its new type:
    /// `ts + interval` depends on the session's time zone where `ts` is a timestamptz now.
    fn index_stays_immutable(&mut self, t: &Table, ix: u32) -> Result<()> {
        let Some(ix) = self.cat.index(ix).cloned() else { return Ok(()) };
        let exprs = ix.columns.iter().filter_map(|c| match &c.key {
            IndexKey::Expr(e) => Some((e, "expression")),
            _ => None,
        });
        let parts: Vec<_> = exprs.chain(ix.predicate.iter().map(|p| (p, "predicate"))).collect();
        if parts.is_empty() {
            return Ok(());
        }
        let ta = Arc::new(t.clone());
        for (d, what) in parts {
            let place = if what == "predicate" { Place::Predicate(&ta) } else { Place::Key(&ta) };
            // (A call that is a constant once it is computed may call anything itself: computed as the index's build does, by its owner.)
            if !self.bound_def(place, d)?.is_immutable_after_planning()
                && !self.as_owner(t.owner, |own| own.planned_def(place, d))?.is_immutable_after_planning()
            {
                return Err(Error::new(code::INVALID_OBJECT_DEFINITION, format!("functions in index {what} must be marked IMMUTABLE")));
            }
        }
        Ok(())
    }

    /// Re-create what ALTER COLUMN TYPE remembered (ATPostAlterTypeCleanup's re-added
    /// definitions), each object taking new oids: the AT_PASS_OLD_INDEX pass (per table,
    /// index-backed constraints, the index's oid before the constraint's, then plain indexes),
    /// then AT_PASS_OLD_CONSTR (per table, the other constraints, a foreign key with its four
    /// triggers, a check or not-null one recursing to the children inheriting it; then the
    /// foreign keys of other tables). `t` is the table in hand, if any.
    pub(super) fn flush_type_rebuilds(&mut self, mut t: Option<&mut Table>) -> Result<()> {
        let rebuilds = std::mem::take(&mut self.type_rebuilds);
        if rebuilds.is_empty() {
            return Ok(());
        }
        // Work on catalog copies of the tables; the one in hand is put back at the end.
        let mut tables: Vec<Table> = Vec::new();
        let get = get_table;
        let mut remap: Vec<(u32, u32)> = Vec::new();
        // AT_PASS_OLD_INDEX.
        for r in &rebuilds {
            let Some(ti) = get(&self.cat, &t, &mut tables, r.table) else {
                continue;
            };
            let index_cons = r.cons.iter().filter(|c| c.0 == r.table).filter_map(|c| {
                let con = tables[ti].constraints.iter().find(|x| x.oid == c.1)?;
                con.kind.index().map(|i| (c.1, i))
            });
            let mut items: Vec<(Option<u32>, u32)> =
                index_cons.map(|(c, i)| (Some(c), i)).collect();
            items.extend(r.indexes.iter().map(|i| (None, *i)));
            for (con, ix) in items {
                self.index_stays_immutable(&tables[ti], ix)?;
                // Without a rewrite, an index that still fits keeps its file.
                let excl = con.and_then(|c| {
                    tables[ti].constraints.iter().find(|x| x.oid == c).and_then(|x| match &x.kind {
                        ConstraintKind::Exclusion { ops, .. } => Some(ops.clone()),
                        _ => None,
                    })
                });
                let reuse = !self.rewrites.contains(&r.table)
                    && (self.cat.indexes.get(&ix)).is_some_and(|o| {
                        index_compatible(o, &r.old_cols, &tables[ti], excl.as_deref())
                    });
                let tb = &mut tables[ti];
                let Some(new) = self.renumber_index(tb, ix) else {
                    continue;
                };
                if reuse {
                    let node = self.cat.filenodes.get(&ix).copied().unwrap_or(ix);
                    self.cat.filenodes.insert(new, node);
                } else if tb.partkey.is_none() {
                    self.type_built.push((tb.oid, new));
                }
                let mut new_con = 0;
                if let Some(con) = con {
                    let deferrable = tb.constraints.iter().any(|x| x.oid == con && x.deferrable);
                    new_con = self.cat.alloc_con_oid(deferrable);
                    if let Some(c) = tb.constraints.iter_mut().find(|x| x.oid == con) {
                        c.oid = new_con;
                    }
                    remap.push((con, new_con));
                }
                // A partitioned index makes its partitions' anew (DefineIndex recursing, depth
                // first in bound order), each named as a new one and with its constraint.
                if tb.partkey.is_none() {
                    continue;
                }
                let mut stack: Vec<(u32, u32, u32)> = (self.cat.partitions(tb.oid).into_iter())
                    .rev()
                    .map(|p| (p, new, new_con))
                    .collect();
                while let Some((part, pix, pcon)) = stack.pop() {
                    let Some(ci) = get(&self.cat, &t, &mut tables, part) else {
                        continue;
                    };
                    let Some(old) = (self.cat.indexes.values())
                        .find(|x| x.parent == pix && x.table == part)
                        .cloned()
                    else {
                        continue;
                    };
                    let ct = &mut tables[ci];
                    let Some(cnew) = self.renumber_index(ct, old.oid) else {
                        continue;
                    };
                    if ct.partkey.is_none() {
                        self.type_built.push((ct.oid, cnew));
                    }
                    // (Made anew by DefineIndex's recursion: no comment comes along.)
                    self.cat.drop_comments(cnew);
                    self.cat.drop_comments(old.oid);
                    let con = ct.constraints.iter().find(|c| c.kind.index() == Some(cnew));
                    let (con_kind, primary) = (con.map(|c| c.kind.clone()), con.is_some_and(|c| c.period == Some('p')));
                    let refs = super::partition::index_name_parts(ct, &old);
                    let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
                    let base = match &con_kind {
                        Some(k) if primary || matches!(k, ConstraintKind::PrimaryKey { .. }) => {
                            Catalog::object_name(&ct.name, &[], "pkey")
                        }
                        Some(ConstraintKind::Exclusion { .. }) => {
                            Catalog::object_name(&ct.name, &refs, "excl")
                        }
                        Some(_) => Catalog::object_name(&ct.name, &refs, "key"),
                        None => Catalog::object_name(&ct.name, &refs, "idx"),
                    };
                    self.cat.remove_name(ct.schema, &old.name);
                    let name = self.cat.choose_name(ct.schema, &base);
                    if let Some(ix) = self.cat.indexes.get(&cnew) {
                        let mut ix = (**ix).clone();
                        ix.name = name.clone();
                        self.cat.put_index(ix);
                    }
                    let mut ccon = 0;
                    if let Some(c) = ct.constraints.iter_mut().find(|c| c.kind.index() == Some(cnew)) {
                        let o = c.oid;
                        self.cat.drop_comments(o);
                        ccon = self.cat.alloc_con_oid(c.deferrable);
                        c.oid = ccon;
                        c.name = name;
                        c.parent = pcon;
                        remap.push((o, ccon));
                    }
                    if ct.partkey.is_some() {
                        let subs = self.cat.partitions(part);
                        stack.extend(subs.into_iter().rev().map(|p| (p, cnew, ccon)));
                    }
                }
            }
        }
        // AT_PASS_OLD_CONSTR: the altered tables', then other tables' foreign keys.
        let mut order: Vec<u32> = rebuilds.iter().map(|r| r.table).collect();
        for r in &rebuilds {
            for c in &r.cons {
                if !order.contains(&c.0) {
                    order.push(c.0);
                }
            }
        }
        for owner in order {
            for r in &rebuilds {
                for &(o, con) in &r.cons {
                    if o != owner {
                        continue;
                    }
                    let Some(ti) = get(&self.cat, &t, &mut tables, owner) else {
                        continue;
                    };
                    let Some(c) = tables[ti].constraints.iter_mut().find(|x| x.oid == con)
                    else {
                        continue;
                    };
                    if c.kind.index().is_some() {
                        continue;
                    }
                    let fk = matches!(c.kind, ConstraintKind::ForeignKey { .. });
                    if fk {
                        self.rebuild_fk(&mut tables, &t, ti, con, &mut remap);
                        continue;
                    }
                    let new = self.cat.alloc_oid();
                    c.oid = new;
                    remap.push((con, new));
                    // ATAddCheckNNConstraint recurses: the children's inherited copies.
                    let (kind, cname) = (c.kind.clone(), c.name.clone());
                    let col = match &kind {
                        ConstraintKind::NotNull { column } => {
                            Some(tables[ti].columns[*column].name.clone())
                        }
                        _ => None,
                    };
                    let mut stack: Vec<u32> =
                        self.cat.children(owner).iter().rev().copied().collect();
                    while let Some(child) = stack.pop() {
                        stack.extend(self.cat.children(child).iter().rev().copied());
                        let Some(ci) = get(&self.cat, &t, &mut tables, child) else {
                            continue;
                        };
                        let ct = &mut tables[ci];
                        let found = ct.constraints.iter().position(|x| {
                            x.inhcount > 0
                                && match (&x.kind, &col) {
                                    (ConstraintKind::NotNull { column }, Some(n)) => {
                                        ct.columns[*column].name == *n
                                    }
                                    (ConstraintKind::Check { .. }, None) => x.name == cname,
                                    _ => false,
                                }
                        });
                        if let Some(k) = found {
                            let old = ct.constraints[k].oid;
                            let new = self.cat.alloc_oid();
                            ct.constraints[k].oid = new;
                            // A not-null constraint is made anew under the parent's name.
                            if col.is_some() {
                                ct.constraints[k].name = cname.clone();
                            }
                            remap.push((old, new));
                        }
                    }
                }
            }
        }
        // An inheritor's own not-null constraint merged with its parent's is added again
        // (ADD CONSTRAINT name NOT NULL), after the parent's came back under the parent's name.
        for r in &rebuilds {
            for (col, name) in &r.local_not_nulls {
                let Some(ti) = get(&self.cat, &t, &mut tables, r.table) else {
                    continue;
                };
                let tb = &tables[ti];
                if let Some(c) = (tb.constraints.iter()).find(
                    |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == *col),
                ) && c.name != *name
                {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!(
                            "cannot create not-null constraint \"{name}\" on column \"{}\" of table \"{}\"",
                            tb.columns[*col].name, tb.name
                        ),
                    )
                    .detail(format!(
                        "A not-null constraint named \"{}\" already exists for this column.",
                        c.name
                    )));
                }
            }
        }
        for (old, new) in remap {
            self.cat.move_comments(old, new);
        }
        for tb in tables {
            match &mut t {
                Some(t) if t.oid == tb.oid => **t = tb,
                _ => self.cat.put_table(tb),
            }
        }
        Ok(())
    }
}

impl Ddl<'_, '_> {
    /// Re-create foreign key `con` of `tables[ti]` with new oids (ATAddForeignKeyConstraint):
    /// the key and its action triggers, the constraints derived for the referenced table's
    /// partitions (each with its action triggers), its check triggers, then its partitions'
    /// copies (each with check triggers). `get` finds or loads a table's working copy.
    fn rebuild_fk(
        &mut self,
        tables: &mut Vec<Table>,
        t: &Option<&mut Table>,
        ti: usize,
        con: u32,
        remap: &mut Vec<(u32, u32)>,
    ) {
        let Some(k) = tables[ti].constraints.iter().position(|x| x.oid == con) else {
            return;
        };
        // (One that isn't enforced has no triggers, but the oids for them: it can be enforced again, and what is made meanwhile
        // would have them.)
        let ri_check = tables[ti].constraints[k].ri_check;
        // Derived constraints, in creation (oid) order, of this one transitively.
        let mut derived: Vec<u32> = Vec::new();
        let mut frontier = vec![con];
        while let Some(p) = frontier.pop() {
            for c in tables[ti].constraints.iter().filter(|c| c.parent == p) {
                derived.push(c.oid);
                frontier.push(c.oid);
            }
        }
        derived.sort_unstable();
        let mut map: Vec<(u32, u32)> = Vec::new();
        let new = if ri_check != 0 || !derived.is_empty() {
            self.cat.alloc_oids(3)
        } else {
            self.cat.alloc_oids(5)
        };
        map.push((con, new));
        for d in &derived {
            map.push((*d, self.cat.alloc_oids(3)));
        }
        let new_check = if ri_check != 0 || !derived.is_empty() {
            self.cat.alloc_oids(2) - 1
        } else {
            0
        };
        let look = |m: &[(u32, u32)], o: u32| m.iter().find(|x| x.0 == o).map(|x| x.1);
        for c in tables[ti].constraints.iter_mut() {
            let Some(n) = look(&map, c.oid) else {
                continue;
            };
            let o = c.oid;
            // (Its triggers are made anew: enabled ones.)
            c.ri_enabled.clear();
            c.oid = n;
            if o == con {
                c.ri_check = new_check;
            }
            if let Some(p) = look(&map, c.parent) {
                c.parent = p;
            }
            remap.push((o, n));
        }
        // The partitions' copies, depth first in bound order.
        let owner = tables[ti].oid;
        let mut stack: Vec<(u32, u32, u32)> = (self.cat.partitions(owner).into_iter())
            .rev()
            .map(|p| (p, con, new))
            .collect();
        while let Some((part, pold, pnew)) = stack.pop() {
            let Some(ci) = get_table(&self.cat, t, tables, part) else {
                continue;
            };
            let Some(c) = tables[ci].constraints.iter_mut().find(|c| c.parent == pold) else {
                continue;
            };
            let o = c.oid;
            let n = self.cat.alloc_oids(3);
            c.ri_enabled.clear();
            c.ri_check = 0;
            c.oid = n;
            c.parent = pnew;
            remap.push((o, n));
            if tables[ci].partkey.is_some() {
                let subs = self.cat.partitions(part);
                stack.extend(subs.into_iter().rev().map(|p| (p, o, n)));
            }
        }
    }

    /// Give index `ix` of `tb` a new oid, as re-creating it does (its comment and statistics
    /// follow; a constraint it backs points at it anew). None: no such index.
    pub(super) fn renumber_index(&mut self, tb: &mut Table, ix: u32) -> Option<u32> {
        let old = self.cat.indexes.remove(&ix)?;
        let new = self.cat.alloc_oid();
        if let Some(why) = self.cat.unbuilt_indexes.remove(&ix) {
            self.cat.unbuilt_indexes.insert(new, why);
        }
        for i in tb.indexes.iter_mut().chain(tb.pkey_index.iter_mut()) {
            if *i == ix {
                *i = new;
            }
        }
        for c in &mut tb.constraints {
            match &mut c.kind {
                ConstraintKind::PrimaryKey { index }
                | ConstraintKind::Unique { index }
                | ConstraintKind::Exclusion { index, .. }
                    if *index == ix =>
                {
                    *index = new
                }
                _ => {}
            }
        }
        // Partitions' indexes attached to it.
        let children: Vec<Arc<Index>> = (self.cat.indexes.values())
            .filter(|c| c.parent == ix)
            .cloned()
            .collect();
        for c in children {
            self.cat.put_index(Index {
                parent: new,
                ..(*c).clone()
            });
        }
        self.cat.put_index(Index {
            oid: new,
            ..(*old).clone()
        });
        self.cat.move_comments(ix, new);
        if let Some(s) = self.cat.relstats.remove(&ix) {
            self.cat.relstats.insert(new, s);
        }
        if let Some(s) = self.cat.colstats.remove(&ix) {
            self.cat.colstats.insert(new, s);
        }
        if let Some(s) = self.cat.rel_tablespace.remove(&ix) {
            self.cat.rel_tablespace.insert(new, s);
        }
        Some(new)
    }

    /// REINDEX: each index gets a new file (an oid), a table's TOAST index too; CONCURRENTLY
    /// builds a copy of each index, which takes the original's place with its new oid.
    /// Partitioned tables and indexes reindex their partitions'. System catalogs' indexes get
    /// new files too (REINDEX SYSTEM, or naming one), never concurrently.
    /// REINDEX TABLE / INDEX naming a user table's TOAST table or TOAST index (`index_stmt`:
    /// REINDEX INDEX). None: `rv` names neither. Its locks are reindex_relation's /
    /// ReindexRelationConcurrently's on the TOAST table and its index; a TOAST table dropped
    /// while the lock was waited for is gone (RangeVarGetRelidExtended looks again).
    fn reindex_toast(
        &mut self,
        rv: &pb::RangeVar,
        index_stmt: bool,
        concurrently: bool,
        verbose: bool,
        spc: Option<u32>,
    ) -> Result<Option<String>> {
        let schema = Self::rv_schema(rv);
        let Some((t, index)) = self.cat.find_toast(schema, &rv.relname, self.search_path())? else {
            return Ok(None);
        };
        if index_stmt && !index {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("\"{}\" is not an index", rv.relname),
            ));
        }
        if !index_stmt && index {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("\"{}\" is not a table or materialized view", rv.relname),
            ));
        }
        // MAINTAIN on the TOAST relation: its table's owner's (it has no ACL of its own).
        let me = self.me();
        if !self.cat.is_superuser(me)
            && !self.cat.has_privs_of_role(me, t.owner, self.db_owner())
            && !self.cat.has_privs_of_role(me, crate::catalog::acl::PG_MAINTAIN, self.db_owner())
        {
            return Err(Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!(
                    "permission denied for {} {}",
                    if index { "index" } else { "table" },
                    rv.relname
                ),
            ));
        }
        let (toast, toast_index) = (t.toast, t.toast + 1);
        if spc.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot move system relation \"{}\"", t.toast_relname(true)),
            ));
        }
        let (heap_mode, index_mode) = if concurrently {
            (lockmode::SHARE_UPDATE_EXCLUSIVE, lockmode::SHARE_UPDATE_EXCLUSIVE)
        } else {
            (lockmode::SHARE, lockmode::ACCESS_EXCLUSIVE)
        };
        let relname = t.toast_relname(false);
        self.ctx.txn.borrow_mut().lock_relation(
            toast,
            crate::txn::locks::LockMode::from_number(heap_mode).expect("a lock mode"),
            crate::txn::locks::WaitPolicy::Block,
            &|| relname.clone(),
        )?;
        // (Dropped, or renamed, while the lock was waited for.)
        self.refresh_catalog()?;
        let still = self
            .cat
            .find_toast(schema, &rv.relname, self.search_path())?
            .is_some_and(|(t2, ix)| t2.toast == toast && ix == index);
        if !still {
            return Err(crate::catalog::no_such_relation(schema, &rv.relname));
        }
        self.note_lock(toast_index, index_mode)?;
        let info = |d: &Self, msg: String| {
            let mut e = crate::session::notice(msg);
            e.severity = crate::error::Severity::Info;
            d.ctx.notice(e);
        };
        let name = t.toast_relname(true);
        if concurrently && !t.temporary {
            // ReindexRelationConcurrently's phases: writers out (ShareLock), then every
            // transaction using the TOAST table before the swap (AccessExclusiveLock).
            use crate::txn::locks::LockMode as L;
            self.ctx.txn.borrow_mut().wait_for_lockers(toast, L::Share)?;
            self.ctx.txn.borrow_mut().wait_for_lockers(toast, L::AccessExclusive)?;
            // (The copy built takes an oid; the engine's TOAST index keeps its own.)
            self.cat.alloc_oid();
            self.cat.new_filenode(toast_index);
            if verbose {
                let sch = self.cat.schema_name(self.cat.toast_schema(&t)).to_string();
                info(self, format!("index \"{sch}.{name}\" was reindexed"));
            }
        } else {
            self.cat.new_filenode(toast_index);
            if verbose {
                info(self, format!("index \"{name}\" was reindexed"));
            }
        }
        // (Built again: its size model laid out from the TOAST table's chunks.)
        crate::exec::sizing::toast_index_rebuilt(&t, self.ctx);
        self.save()?;
        Ok(Some("REINDEX".into()))
    }

    /// Table `t`'s indexes that aren't being dropped (RelationGetIndexList), by oid.
    fn live_indexes(&self, t: &Table) -> Vec<u32> {
        let mut v: Vec<u32> = t.indexes.iter().chain(&t.pkey_index).copied().filter(|i| self.cat.indexes.get(i).is_none_or(|x| !x.dead)).collect();
        v.sort();
        v
    }

    pub(super) fn reindex(&mut self, s: &pb::ReindexStmt) -> Result<String> {
        use pb::ReindexObjectType as K;
        let concurrently = def_elems(&s.params).any(|d| {
            d.defname == "concurrently"
                && !matches!(
                    d.arg.as_deref().and_then(inner),
                    Some(NodeEnum::String(v)) if v.sval == "false"
                )
        });
        if concurrently {
            super::prevent_in_block("REINDEX CONCURRENTLY")?;
        }
        // (PROGRESS_CREATEIDX_COMMAND_REINDEX / _REINDEX_CONCURRENTLY.)
        let sess = self.ctx.sess;
        let _progress = super::idxprogress::command(&sess.index_progress, if concurrently { 4 } else { 3 });
        let verbose = def_elems(&s.params).any(|d| {
            d.defname == "verbose"
                && !matches!(
                    d.arg.as_deref().and_then(inner),
                    Some(NodeEnum::String(v)) if v.sval == "false"
                )
        });
        // ReindexMultipleTables runs outside transaction blocks only.
        if !concurrently {
            match K::try_from(s.kind).unwrap_or(K::Undefined) {
                K::ReindexObjectSchema => super::prevent_in_block("REINDEX SCHEMA")?,
                K::ReindexObjectSystem => super::prevent_in_block("REINDEX SYSTEM")?,
                K::ReindexObjectDatabase => super::prevent_in_block("REINDEX DATABASE")?,
                _ => {}
            }
        }
        // (RangeVarCallbackForReindexIndex / ReindexTable: a system relation needs MAINTAIN,
        // which only superusers and pg_maintain have.)
        let may_maintain_system = self.cat.is_superuser(self.me())
            || self.cat.has_privs_of_role(
                self.me(),
                crate::catalog::acl::PG_MAINTAIN,
                self.db_owner(),
            );
        let spc = self.reindex_tablespace_param(&s.params)?;
        // A system relation can't move (RelationIsMapped / IsSystemRelation).
        let no_move = |rel: u32| -> Result<()> {
            match spc {
                Some(_) => Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    format!(
                        "cannot move system relation \"{}\"",
                        super::tblspc::system_index_name(rel)
                    ),
                )),
                None => Ok(()),
            }
        };
        // reindex_index / ReindexRelationConcurrently: SHARE on the table and ACCESS EXCLUSIVE on
        // its indexes (CONCURRENTLY: SHARE UPDATE EXCLUSIVE on both).
        let (heap_mode, index_mode) = if concurrently {
            (lockmode::SHARE_UPDATE_EXCLUSIVE, lockmode::SHARE_UPDATE_EXCLUSIVE)
        } else {
            (lockmode::SHARE, lockmode::ACCESS_EXCLUSIVE)
        };
        // (table, its indexes to rebuild, with its TOAST index).
        let mut work: Vec<(u32, Vec<u32>, bool)> = Vec::new();
        // (ReindexMultipleTables / ReindexPartitions: each relation in a transaction of its own.)
        let mut multi = false;
        let leaves = |cat: &Catalog, t: &Table| -> Vec<Table> {
            if t.partkey.is_some() {
                cat.leaves(t.oid).iter().map(|l| (**l).clone()).collect()
            } else {
                vec![t.clone()]
            }
        };
        match K::try_from(s.kind).unwrap_or(K::Undefined) {
            K::ReindexObjectIndex => {
                let rv = s.relation.as_ref().unwrap();
                // RangeVarCallbackForReindexIndex: the table's lock comes before the index's.
                let found = self.open_locked(
                    rv,
                    |r| if matches!(r, Relation::Index(_)) { index_mode } else { 0 },
                    |d, r| match r {
                        Relation::Index(ix) => {
                            if d.require_rel_priv(ix.table, crate::catalog::acl::MAINTAIN, false).is_err() {
                                return Err(Error::new(
                                    code::INSUFFICIENT_PRIVILEGE,
                                    format!("permission denied for index {}", ix.name),
                                ));
                            }
                            d.note_lock_ok(ix.table, heap_mode).map(|_| ())
                        }
                        _ => Ok(()),
                    },
                )?;
                let ix = match found {
                    Some(Relation::Index(ix)) => ix,
                    Some(_) => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!("\"{}\" is not an index", rv.relname),
                        ));
                    }
                    None => {
                        if let Some(r) = self.reindex_toast(rv, true, concurrently, verbose, spc)? {
                            return Ok(r);
                        }
                        match system_relation(&self.cat, rv) {
                        Some((oid, b'i')) => {
                            if !may_maintain_system {
                                return Err(Error::new(
                                    code::INSUFFICIENT_PRIVILEGE,
                                    format!("permission denied for index {}", rv.relname),
                                ));
                            }
                            if concurrently {
                                return Err(system_concurrently());
                            }
                            no_move(oid)?;
                            self.cat.new_filenode(oid);
                            self.save()?;
                            return Ok("REINDEX".into());
                        }
                        Some(_) => {
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                format!("\"{}\" is not an index", rv.relname),
                            ));
                        }
                        None => {
                            return Err(crate::catalog::no_such_relation(
                                Self::rv_schema(rv),
                                &rv.relname,
                            ));
                        }
                        }
                    }
                };
                let Some(t) = self.cat.index_table(ix.table) else {
                    return Ok("REINDEX".into());
                };
                self.not_others(t.schema, "reindex")?;
                // (index_concurrently_create_copy: no exclusion constraints.)
                if concurrently
                    && !t.temporary
                    && t.constraints.iter().any(|c| {
                        c.kind.index() == Some(ix.oid)
                            && matches!(c.kind, ConstraintKind::Exclusion { .. })
                    })
                {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "concurrent index creation for exclusion constraints is not supported",
                    ));
                }
                if t.partkey.is_some() && !concurrently {
                    super::prevent_in_block("REINDEX INDEX").map_err(|e| {
                        e.context(format!(
                            "while reindexing partitioned index \"{}.{}\"",
                            self.cat.schema_name(t.schema),
                            ix.name
                        ))
                    })?;
                }
                multi |= t.partkey.is_some();
                for l in leaves(&self.cat, &t) {
                    // (Named, one being dropped too.)
                    let mut all: Vec<u32> = l.indexes.iter().chain(&l.pkey_index).copied().collect();
                    all.sort();
                    let mine: Vec<u32> = all
                        .into_iter()
                        .filter(|i| {
                            let mut cur = Some(*i);
                            while let Some(c) = cur {
                                if c == ix.oid {
                                    return true;
                                }
                                cur = (self.cat.indexes.get(&c))
                                    .map(|x| x.parent)
                                    .filter(|p| *p != 0);
                            }
                            false
                        })
                        .collect();
                    work.push((l.oid, mine, false));
                }
            }
            K::ReindexObjectTable => {
                let rv = s.relation.as_ref().unwrap();
                // (RangeVarCallbackMaintainsTable.)
                let takes = |r: &Relation| match r {
                    Relation::Table(t) => t.foreign.is_none(),
                    Relation::View(v) => v.storage.is_some(),
                    _ => false,
                };
                let found = self.open_locked(rv, |r| if takes(r) { heap_mode } else { 0 }, |d, r| match takes(r) {
                    true => d.require_rel_priv(r.oid(), crate::catalog::acl::MAINTAIN, false),
                    false => Ok(()),
                })?;
                let t = match found {
                    // (A foreign table has no storage to reindex.)
                    Some(Relation::Table(t)) if t.foreign.is_none() => (*t).clone(),
                    Some(Relation::View(v)) if v.storage.is_some() => {
                        (**v.storage.as_ref().unwrap()).clone()
                    }
                    Some(_) => {
                        return Err(Error::new(
                            code::WRONG_OBJECT_TYPE,
                            format!(
                                "\"{}\" is not a table or materialized view",
                                rv.relname
                            ),
                        ));
                    }
                    None => {
                        if let Some(r) = self.reindex_toast(rv, false, concurrently, verbose, spc)? {
                            return Ok(r);
                        }
                        match system_relation(&self.cat, rv) {
                        Some((oid, b'r' | b't')) => {
                            if !may_maintain_system {
                                return Err(Error::new(
                                    code::INSUFFICIENT_PRIVILEGE,
                                    format!("permission denied for table {}", rv.relname),
                                ));
                            }
                            if concurrently {
                                return Err(system_concurrently());
                            }
                            no_move(oid)?;
                            for ix in system_reindex_order(oid) {
                                self.cat.new_filenode(ix);
                            }
                            self.save()?;
                            return Ok("REINDEX".into());
                        }
                        Some(_) => {
                            return Err(Error::new(
                                code::WRONG_OBJECT_TYPE,
                                format!(
                                    "\"{}\" is not a table or materialized view",
                                    rv.relname
                                ),
                            ));
                        }
                        None => {
                            return Err(crate::catalog::no_such_relation(
                                Self::rv_schema(rv),
                                &rv.relname,
                            ));
                        }
                        }
                    }
                };
                self.not_others(t.schema, "reindex")?;
                self.require_rel_priv(t.oid, crate::catalog::acl::MAINTAIN, false)?;
                if t.partkey.is_some() && !concurrently {
                    super::prevent_in_block("REINDEX TABLE").map_err(|e| {
                        e.context(format!(
                            "while reindexing partitioned table \"{}.{}\"",
                            self.cat.schema_name(t.schema),
                            t.name
                        ))
                    })?;
                }
                multi |= t.partkey.is_some();
                let ls = leaves(&self.cat, &t);
                // ReindexRelationConcurrently skips the indexes a failed concurrent build
                // left INVALID.
                let mut skip: Vec<u32> = Vec::new();
                if concurrently && t.partkey.is_none() && !t.temporary {
                    for i in self.live_indexes(&t) {
                        if t.constraints.iter().any(|c| {
                            c.kind.index() == Some(i)
                                && matches!(c.kind, ConstraintKind::Exclusion { .. })
                        }) && let Some(ix) = self.cat.indexes.get(&i)
                        {
                            self.ctx.notice(crate::session::warning(
                                code::FEATURE_NOT_SUPPORTED,
                                format!(
                                    "cannot reindex exclusion constraint index \"{}.{}\" concurrently, skipping",
                                    self.cat.schema_name(t.schema),
                                    ix.name
                                ),
                            ));
                            skip.push(i);
                            continue;
                        }
                        if let Some(ix) = self.cat.indexes.get(&i).filter(|x| !x.valid) {
                            self.ctx.notice(
                                crate::session::warning(
                                    code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                                    format!(
                                        "skipping reindex of invalid index \"{}.{}\"",
                                        self.cat.schema_name(t.schema),
                                        ix.name
                                    ),
                                )
                                .hint("Use DROP INDEX or REINDEX INDEX."),
                            );
                            skip.push(i);
                        }
                    }
                }
                let has = self.live_indexes(&t).iter().any(|i| !skip.contains(i));
                if t.partkey.is_none() && !has && t.toast == 0 {
                    self.notice(if concurrently {
                        format!(
                            "table \"{}\" has no indexes that can be reindexed concurrently",
                            t.name
                        )
                    } else {
                        format!("table \"{}\" has no indexes to reindex", t.name)
                    });
                }
                for l in ls {
                    let ixs = self.live_indexes(&l).into_iter().filter(|i| !skip.contains(i)).collect();
                    work.push((l.oid, ixs, l.toast != 0));
                }
            }
            K::ReindexObjectSystem => {
                if concurrently {
                    return Err(system_concurrently());
                }
                if !s.name.is_empty() && s.name != self.ctx.sess.database {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "can only reindex the currently open database",
                    ));
                }
                for t in system_catalogs() {
                    for ix in system_reindex_order(t) {
                        self.cat.new_filenode(ix);
                    }
                }
            }
            K::ReindexObjectSchema | K::ReindexObjectDatabase => {
                multi = true;
                let database = K::try_from(s.kind) == Ok(K::ReindexObjectDatabase);
                if database && !s.name.is_empty() && s.name != self.ctx.sess.database {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "can only reindex the currently open database",
                    ));
                }
                // REINDEX SCHEMA pg_catalog: the system catalogs (in pg_class order), none
                // concurrently.
                if !database && s.name == "pg_catalog" {
                    if concurrently {
                        self.ctx.notice(crate::session::warning(
                            code::FEATURE_NOT_SUPPORTED,
                            "cannot reindex system catalogs concurrently, skipping all",
                        ));
                    } else {
                        for t in system_catalogs() {
                            for ix in system_reindex_order(t) {
                                self.cat.new_filenode(ix);
                            }
                        }
                    }
                }
                let schema = if K::try_from(s.kind) == Ok(K::ReindexObjectSchema) {
                    match self.cat.schema_unchecked(&s.name).cloned() {
                        Some(sc) => {
                            if !self.cat.has_privs_of_role(
                                self.me(),
                                crate::catalog::acl::PG_MAINTAIN,
                                self.db_owner(),
                            ) {
                                self.require_owner(sc.owner, "schema", &sc.name)?;
                            }
                            Some(sc.oid)
                        }
                        None => {
                            return Err(Error::new(
                                code::UNDEFINED_SCHEMA,
                                format!("schema \"{}\" does not exist", s.name),
                            ));
                        }
                    }
                } else {
                    None
                };
                // information_schema's tables (not system catalogs) come first.
                if !concurrently {
                    for t in builtin_tables(schema) {
                        for ix in system_reindex_order(t) {
                            self.cat.new_filenode(ix);
                        }
                    }
                }
                let tables: Vec<Table> = (self.cat.tables.values())
                    .map(|t| (**t).clone())
                    .chain(
                        (self.cat.views.values())
                            .filter_map(|v| v.storage.as_ref().map(|t| (**t).clone())),
                    )
                    .filter(|t| t.partkey.is_none() && schema.is_none_or(|sc| t.schema == sc))
                    .collect();
                // In the order a pg_class heap scan returns them.
                let mut tables = tables;
                tables.sort_by_key(|t| self.cat.class_scan_key(t.oid));
                for t in tables {
                    work.push((t.oid, self.live_indexes(&t), t.toast != 0));
                }
            }
            _ => {}
        }
        // (The tables among them: a materialized view's storage is never in `tables`.)
        let heaps: std::collections::HashSet<u32> =
            work.iter().map(|w| w.0).filter(|o| self.cat.tables.contains_key(o)).collect();
        for (table, indexes, toast) in work {
            // (ReindexMultipleInternal: the list's transaction commits, then each relation's,
            // its locks with it.)
            if multi {
                self.next_phase(&[])?;
            }
            // (ReindexMultipleInternal's REINDEXOPT_MISSING_OK: a relation dropped while its lock
            // was waited for is skipped. One named alone was locked as it was looked up.)
            if !self.note_lock_ok(table, heap_mode)? {
                if multi {
                    continue;
                }
                let name = crate::sql::binder::perms::rel_word(&self.cat, table).1;
                return Err(crate::catalog::no_such_relation(None, &name));
            }
            // (ReindexMultipleTables: a table dropped while we waited for it is skipped. An
            // earlier table's lock may have taken the drop into the command's catalog
            // already, `refresh_after_locks`: it's gone from there too, and its indexes must
            // not get new file numbers.)
            if heaps.contains(&table) && !self.ctx.catalog().tables.contains_key(&table) {
                continue;
            }
            for &i in &indexes {
                self.note_lock(i, index_mode)?;
            }
            // Its TOAST table and index (reindex_relation's recursion, or
            // ReindexRelationConcurrently's toast indexes).
            let toast_rel = if toast { self.cat.index_table(table).map_or(0, |t| t.toast) } else { 0 };
            if toast_rel != 0 {
                self.note_lock(toast_rel, heap_mode)?;
                self.note_lock(toast_rel + 1, index_mode)?;
            }
            // (What others committed while the locks were waited for: `lock_and_reread`.)
            self.refresh_after_locks(&[table])?;
            // (reindex_index, ReindexRelationConcurrently.)
            // (A system catalog's: the bootstrap superuser.)
            let owner = self.cat.index_table(table).map_or(crate::catalog::BOOTSTRAP_SUPERUSER_OID, |t| t.owner);
            self.as_owner(owner, |d| -> Result<()> {
                // ReindexRelationConcurrently for a table that isn't temporary, in its own
                // transactions (`reindex_concurrently`); a temporary one's indexes are rebuilt in
                // place, as reindex_relation does.
                if concurrently {
                    match d.cat.index_table(table).map(|t| t.temporary) {
                        None => return Ok(()),
                        Some(false) => {
                            d.reindex_concurrently(table, &indexes, toast_rel, spc, verbose)?;
                            return Ok(());
                        }
                        Some(true) => {}
                    }
                }
                if let Some(spc) = spc {
                    d.reindex_move(&indexes, spc, concurrently)?;
                }
                // Each index is built again from the table's rows (reindex_index's index_build),
                // a valid one too: its entries are what its expressions and collations say now
                // (a function redefined, a collation library changed, an entry lost or bloat).
                // An INVALID one is made valid, or fails as it did. (CONCURRENTLY: a temporary
                // table's, in place.)
                if let Some(t) = d.cat.index_table(table).map(|t| (*t).clone())
                    && t.partkey.is_none()
                {
                    let valid: Vec<u32> = indexes
                        .iter()
                        .copied()
                        .filter(|i| d.cat.indexes.get(i).is_some_and(|x| x.valid))
                        .collect();
                    for &i in &indexes {
                        let Some(ix) = d.cat.indexes.get(&i).cloned() else {
                            continue;
                        };
                        let ix = (*ix).clone();
                        d.ctx.sess.check_no_use(crate::session::state::Use::has_indexes, t.oid, "REINDEX INDEX", &ix.name)?;
                        let was_valid = ix.valid;
                        // (One the index key format 4 upgrade left on the bpchar keys before is built
                        // on the new ones: it fails as the upgrade's rebuild did while the rows
                        // still hold keys equal without their trailing spaces. Saved first: the build
                        // binds the index from the transaction's catalog. A failed build rolls it back.)
                        if d.cat.bpchar_legacy_keys.remove(&ix.oid) {
                            d.save()?;
                        }
                        d.cat.unbuilt_indexes.remove(&ix.oid);
                        // (The upgrade's, of a unique index over duplicates: `building_unchecked`.)
                        if super::BUILD_UNCHECKED.with(std::cell::Cell::get) {
                            d.delete_index_storage(&t, &ix)?;
                            d.build_index(&t, &Index { unique: false, ..ix.clone() })?;
                            d.cat.put_index(Index { valid: false, not_ready: false, dead: false, ..ix });
                            continue;
                        }
                        // (`build_index` lays its size model out afresh and takes its statistics,
                        // as index_build's index_update_stats.)
                        // A native method writes outside the transaction. Build
                        // it once, after assigning its new file below, so that
                        // rollback still finds the original graph or pages.
                        if !crate::ext::index_am::is_native(&d.cat, &ix.method) {
                            d.delete_index_storage(&t, &ix)?;
                            d.build_index(&t, &ix)?;
                        }
                        let oid = ix.oid;
                        d.cat.put_index(Index { valid: true, not_ready: false, dead: false, ..ix });
                        if !was_valid {
                            d.check_xmin_after_build(&t, oid, (!concurrently).then_some(false).or(Some(true)))?;
                        }
                    }
                    // (reindex_index's indcheckxmin.)
                    for &i in &valid {
                        d.check_xmin_after_build(&t, i, Some(true))?;
                    }
                }
                let info = |d: &Ddl, msg: String| {
                    let mut e = crate::session::notice(msg);
                    e.severity = crate::error::Severity::Info;
                    d.ctx.notice(e);
                };
                // reindex_relation does the TOAST table's index first.
                let toast_rel = d.cat.index_table(table).map_or(0, |t| t.toast);
                if toast && toast_rel != 0 {
                    d.cat.new_filenode(toast_rel + 1);
                    if let Some(t) = d.cat.index_table(table).map(|t| (*t).clone()) {
                        crate::exec::sizing::toast_index_rebuilt(&t, d.ctx);
                    }
                    if verbose {
                        info(d, format!("index \"pg_toast_{table}_index\" was reindexed"));
                    }
                }
                for ix in indexes {
                    let old = d.cat.index(ix)
                        .filter(|i| crate::ext::index_am::is_native(&d.cat, &i.method))
                        .map(|i| (i.id, d.cat.relfilenode(ix).unwrap_or(ix)));
                    d.cat.new_filenode(ix);
                    if let Some(old) = old {
                        d.rebuild_am_index(ix, old)?;
                    }
                    if verbose && let Some(x) = d.cat.indexes.get(&ix) {
                        info(d, format!("index \"{}\" was reindexed", x.name));
                    }
                }
                Ok(())
            })?;
        }
        // (And the last one's: the statement ends in a transaction of its own.)
        if multi {
            self.next_phase(&[])?;
        }
        self.save()?;
        Ok("REINDEX".into())
    }
}

/// RangeVarCallbackForAlterRelation: ALTER FOREIGN TABLE names a foreign table (`kind` is
/// the statement's object type, `relkind` the relation type of a column rename).
/// The relation is of the kind the command names.
pub(super) fn relation_is(rel: &Relation, kind: pb::ObjectType, name: &str) -> Result<()> {
    use pb::ObjectType as O;
    let (is, what) = match kind {
        O::ObjectTable => (matches!(rel, Relation::Table(t) if !t.is_foreign()), "a table"),
        O::ObjectView => (matches!(rel, Relation::View(v) if !v.materialized), "a view"),
        O::ObjectMatview => (matches!(rel, Relation::View(v) if v.materialized), "a materialized view"),
        O::ObjectSequence => (matches!(rel, Relation::Sequence(_)), "a sequence"),
        O::ObjectIndex => (matches!(rel, Relation::Index(_)), "an index"),
        O::ObjectForeignTable => (matches!(rel, Relation::Table(t) if t.is_foreign()), "a foreign table"),
        _ => (true, ""),
    };
    crate::catalog::ensure(is, || Error::new(code::WRONG_OBJECT_TYPE, format!("\"{name}\" is not {what}")))
}

/// RangeVarCallbackForAlterRelation: `relation_is`, but ALTER TABLE and ALTER INDEX .. RENAME take any.
fn altered_kind_check(rel: &Relation, kind: pb::ObjectType, name: &str) -> Result<()> {
    match kind {
        pb::ObjectType::ObjectTable | pb::ObjectType::ObjectIndex => Ok(()),
        _ => relation_is(rel, kind, name),
    }
}

fn foreign_kind_check(rel: &Relation, kind: pb::ObjectType, relkind: i32, name: &str) -> Result<()> {
    let foreign_stmt = kind == pb::ObjectType::ObjectForeignTable
        || relkind == pb::ObjectType::ObjectForeignTable as i32;
    if foreign_stmt && !matches!(rel, Relation::Table(t) if t.is_foreign()) {
        return Err(Error::new(
            code::WRONG_OBJECT_TYPE,
            format!("\"{name}\" is not a foreign table"),
        ));
    }
    Ok(())
}

/// A system catalog relation (or TOAST table, or index) named by `rv`: (oid, relkind).
fn system_relation(cat: &Catalog, rv: &pb::RangeVar) -> Option<(u32, u8)> {
    use crate::catalog::static_rows::{oid_at, rows, text_at};
    let ns = if rv.schemaname.is_empty() {
        crate::catalog::PG_CATALOG_OID
    } else {
        cat.schema_unchecked(&rv.schemaname)?.oid
    };
    rows(system::SysTable::PgClass)
        .iter()
        .find(|r| oid_at(r, 2) == ns && text_at(r, 1) == rv.relname)
        .map(|r| {
            let kind = match r.get(17) {
                Some(Value::Char(c)) => *c,
                _ => 0,
            };
            (oid_at(r, 0), kind)
        })
}

/// The system catalogs REINDEX SYSTEM goes through: pg_catalog's tables, in pg_class order.
fn system_catalogs() -> Vec<u32> {
    use crate::catalog::static_rows::{oid_at, rows};
    rows(system::SysTable::PgClass)
        .iter()
        .filter(|r| {
            oid_at(r, 2) == crate::catalog::PG_CATALOG_OID
                && matches!(r.get(17), Some(Value::Char(b'r')))
        })
        .map(|r| oid_at(r, 0))
        .collect()
}

/// The built-in tables that aren't system catalogs (information_schema's), in pg_class
/// order; only those in `schema` if given.
fn builtin_tables(schema: Option<u32>) -> Vec<u32> {
    use crate::catalog::static_rows::{oid_at, rows};
    rows(system::SysTable::PgClass)
        .iter()
        .filter(|r| {
            let ns = oid_at(r, 2);
            ns != crate::catalog::PG_CATALOG_OID
                && ns != crate::catalog::PG_TOAST_OID
                && schema.is_none_or(|s| s == ns)
                && matches!(r.get(17), Some(Value::Char(b'r')))
        })
        .map(|r| oid_at(r, 0))
        .collect()
}

/// The indexes reindex_relation gives new files for a system table (or TOAST table): its
/// TOAST table's index first, then its own in oid order.
fn system_reindex_order(table: u32) -> Vec<u32> {
    use crate::catalog::static_rows::{oid_at, rows};
    let class = rows(system::SysTable::PgClass);
    let toast = class
        .iter()
        .find(|r| oid_at(r, 0) == table)
        .map_or(0, |r| oid_at(r, 13));
    let indexes = |rel: u32| -> Vec<u32> {
        let mut v: Vec<u32> = rows(system::SysTable::PgIndex)
            .iter()
            .filter(|r| oid_at(r, 1) == rel)
            .map(|r| oid_at(r, 0))
            .collect();
        v.sort_unstable();
        v
    };
    let mut out = if toast != 0 { indexes(toast) } else { Vec::new() };
    out.extend(indexes(table));
    out
}

fn system_concurrently() -> Error {
    Error::new(
        code::FEATURE_NOT_SUPPORTED,
        "cannot reindex system catalogs concurrently",
    )
}

/// What ALTER COLUMN TYPE re-creates for one altered table (an AlteredTableInfo's
/// changedConstraintOids and changedIndexOids).
pub(crate) struct TypeRebuild {
    table: u32,
    /// (owner table, constraint oid): constraints of the table, and other tables' foreign keys
    /// to it.
    cons: Vec<(u32, u32)>,
    indexes: Vec<u32>,
    /// The table's column types and collations before the first type change.
    old_cols: Vec<(DataType, Option<String>)>,
    /// (column, name) of an inheritor's not-null constraints of its own also inherited, which
    /// are added again by name.
    local_not_nulls: Vec<(usize, String)>,
}

/// A table with columns that an ALTER COLUMN TYPE gave other types: `Ddl::check_retyped_keys`.
pub struct Retyped {
    table: u32,
    columns: Vec<usize>,
    /// Its rows were written anew: the values may be others.
    rewritten: bool,
    /// Its columns' types and collations before the statement.
    old_cols: Vec<(DataType, Option<String>)>,
    /// The catalog before the statement, which saves its own before the keys are looked at.
    was: Arc<Catalog>,
}

/// The position of table `oid`'s working copy in `tables`, taken from the table in hand or the
/// catalog first if needed.
fn get_table(
    cat: &Catalog,
    t: &Option<&mut Table>,
    tables: &mut Vec<Table>,
    oid: u32,
) -> Option<usize> {
    if let Some(i) = tables.iter().position(|x| x.oid == oid) {
        return Some(i);
    }
    let tb = match t {
        Some(t) if t.oid == oid => (**t).clone(),
        _ => (**cat.tables.get(&oid)?).clone(),
    };
    tables.push(tb);
    Some(tables.len() - 1)
}

/// Whether index `ix` still fits its columns' new types, so re-creating it without a rewrite
/// keeps its file (TryReuseIndex, CheckIndexCompatible: the same operator classes and
/// collations; an expression's type isn't tracked, so it never does).
fn index_compatible(
    ix: &Index,
    old: &[(DataType, Option<String>)],
    t: &Table,
    excl: Option<&[crate::catalog::Def]>,
) -> bool {
    // A predicate isn't assessed, nor is an invalid index reused.
    if ix.predicate.is_some() || !ix.valid {
        return false;
    }
    let am = match ix.method.as_str() {
        "hash" => 405,
        "gist" => 783,
        "gin" => 2742,
        "spgist" => 4000,
        "brin" => 3580,
        _ => 403,
    };
    // The exclusion operators, as the new types resolve their names (a polymorphic one
    // needs the same type).
    if let Some(ops) = excl {
        for (c, op) in ix.columns.iter().zip(ops) {
            let IndexKey::Column(i) = c.key else {
                return false;
            };
            let (Some((oty, _)), Some(col)) = (old.get(i), t.columns.get(i)) else {
                return false;
            };
            if *oty == col.ty {
                continue;
            }
            let (a, b) = (
                crate::sql::nodetree::operator_oid(&op.operator(), oty),
                crate::sql::nodetree::operator_oid(&op.operator(), &col.ty),
            );
            if a.is_none() || a != b || a.is_some_and(|(_, poly)| poly) {
                return false;
            }
        }
    }
    ix.columns.iter().all(|c| {
        let IndexKey::Column(i) = c.key else {
            return false;
        };
        let (Some((oty, ocoll)), Some(col)) = (old.get(i), t.columns.get(i)) else {
            return false;
        };
        // An explicit COLLATE stays; else the column's.
        let same_coll = c.collation.is_some() || !col.ty.collatable() || *ocoll == col.collation;
        if *oty == col.ty {
            return same_coll;
        }
        let (a, b) = (
            crate::catalog::system::default_opclass(am, oty),
            crate::catalog::system::default_opclass(am, &col.ty),
        );
        // A polymorphic operator class's input type changes with the column's.
        let polymorphic = matches!(
            oty,
            DataType::Array(_) | DataType::Enum(..) | DataType::Range(_) | DataType::Multirange(_)
        );
        (c.opclass != 0 || (a == b && a != 0)) && !polymorphic && same_coll
    })
}

/// An ALTER TABLE while its passes run. 18.6 rewrites its tables after them, and builds the indexes of these then: as the owner the table has by
/// then, and what fails there comes after what fails in any pass. Here the rows are written in the pass that changes them.
pub(super) struct Passes {
    table: u32,
    /// Whom its (last) OWNER TO names.
    owner: Option<pb::RoleSpec>,
    /// It is rewritten whatever the passes do (ATPrepChangePersistence, ATPrepSetAccessMethod).
    rewrites: bool,
    late: Vec<Late>,
}

/// What an index of table `table` failed with: its values as the rows were written (`rows`), or the build of a new one.
struct Late {
    table: u32,
    rows: bool,
    error: Error,
}

impl<'c> Ddl<'c, '_> {
    fn passes_of(&self, t: &Table, cmds: &[&pb::AlterTableCmd]) -> Passes {
        use pb::AlterTableType as A;
        let of = |a: A| cmds.iter().filter(move |c| c.subtype == a as i32);
        // (A name that is none fails in its pass.)
        let another_am = |c: &&pb::AlterTableCmd| {
            let am = if c.name.is_empty() { self.default_table_am() } else { self.table_am(&c.name) };
            am.is_ok_and(|am| am != self.cat.rel_am.get(&t.oid).copied().unwrap_or(2))
        };
        let rewrites = of(if t.unlogged { A::AtSetLogged } else { A::AtSetUnLogged }).next().is_some() || of(A::AtSetAccessMethod).any(|c| another_am(c));
        Passes {
            table: t.oid,
            owner: of(A::AtChangeOwner).next_back().and_then(|c| c.newowner.clone()),
            rewrites: t.partkey.is_none() && rewrites,
            late: Vec::new(),
        }
    }

    /// As whom the indexes of `t` are built where it isn't rewritten: 18.6 does that in a pass before OWNER TO's (`owner_before`).
    fn owner_in_pass(&self, t: &Table) -> u32 {
        self.owner_before.filter(|o| o.0 == t.oid).map_or(t.owner, |o| o.1)
    }

    /// Whether the ALTER TABLE running rewrites table `oid` after its passes, as far as they have come.
    fn rewritten_at_end(&self, oid: u32) -> bool {
        self.passes.as_ref().is_some_and(|p| self.rewrites.contains(&oid) || p.rewrites && p.table == oid)
    }

    /// As whom an index of `t` is computed. The owner the ALTER gives it is asked for first whether they may have it, as OWNER TO does.
    fn index_owner(&self, t: &Table) -> Result<u32> {
        let to = self.passes.as_ref().filter(|p| p.table == t.oid && self.rewritten_at_end(t.oid)).and_then(|p| p.owner.as_ref());
        let Some(to) = to else { return Ok(t.owner) };
        let new = self.role_oid(to)?;
        if new != t.owner {
            self.require_owner(t.owner, "table", &t.name)?;
            self.check_new_owner(new, Some(t.schema))?;
        }
        Ok(new)
    }

    fn index_operation(&self, t: &Table) -> Operation<'c> {
        if self.passes.is_none() {
            return Operation::new(self.ctx, t.owner);
        }
        match self.index_owner(t) {
            Ok(o) => Operation::or_later(self.ctx, o, None),
            Err(e) => Operation::or_later(self.ctx, t.owner, Some(e)),
        }
    }

    /// `f`, work on an index of `t` that is given whom it runs as. Of a table that is rewritten at the end it fails there (None).
    fn at_its_time<R>(&mut self, t: &Table, f: impl FnOnce(&mut Self, u32) -> Result<R>) -> Result<Option<R>> {
        if !self.rewritten_at_end(t.oid) {
            return f(self, self.owner_in_pass(t)).map(Some);
        }
        match (self.index_owner(t).and_then(|o| f(self, o)), &mut self.passes) {
            (Err(error), Some(p)) => {
                p.late.push(Late { table: t.oid, rows: false, error });
                Ok(None)
            }
            (r, _) => r.map(Some),
        }
    }

    /// AT_PASS_OLD_INDEX is over: an index of a table that isn't rewritten has been built in it.
    fn failed_in_pass(&mut self) -> Result<()> {
        let at = self.passes.as_ref().and_then(|p| p.late.iter().position(|l| !self.rewritten_at_end(l.table)));
        match (at, &mut self.passes) {
            (Some(i), Some(p)) => Err(p.late.remove(i).error),
            _ => Ok(()),
        }
    }
}

/// The pass an ALTER TABLE subcommand runs in (AlterTablePass; an added constraint's by its kind: ATParseTransformCmd).
fn alter_pass(cmd: &pb::AlterTableCmd) -> u8 {
    use pb::AlterTableType as A;
    use pb::ConstrType as C;
    match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
        A::AtDropColumn | A::AtDropConstraint | A::AtDropNotNull | A::AtDropIdentity | A::AtDropExpression => 0,
        A::AtColumnDefault if cmd.def.is_none() => 0,
        A::AtAlterColumnType => 1,
        A::AtAddColumn => 2,
        A::AtSetExpression => 3,
        A::AtSetNotNull => 7,
        A::AtAddIndexConstraint => 8,
        A::AtAddIndex => 9,
        A::AtColumnDefault | A::AtCookedColumnDefault | A::AtAddIdentity => 10,
        A::AtAddConstraint => match cmd.def.as_deref().and_then(inner) {
            Some(NodeEnum::Constraint(c)) => match C::try_from(c.contype) {
                Ok(C::ConstrNotnull) => 7,
                Ok(C::ConstrPrimary | C::ConstrUnique | C::ConstrExclusion) => 9 - u8::from(!c.indexname.is_empty()),
                _ => 10,
            },
            _ => 10,
        },
        _ => 11,
    }
}

/// Whether index `ix` of `t` has one of `columns`: as a key, or in an expression or its predicate.
fn index_reads(ix: &Index, t: &Table, columns: &[usize]) -> bool {
    let uses = |e: &str| columns.iter().any(|&c| view_mentions(e, &t.columns[c].name));
    ix.predicate.as_ref().is_some_and(|d| uses(&d.sql))
        || ix.columns.iter().any(|c| match &c.key {
            IndexKey::Column(i) => columns.contains(i),
            IndexKey::Expr(e) => uses(&e.sql),
        })
}

/// Whether an ALTER TABLE subcommand runs in a pass before AT_PASS_OLD_INDEX (dropping,
/// changing a column's type, adding a column, SET EXPRESSION).
fn before_old_index_pass(cmd: &pb::AlterTableCmd) -> bool {
    use pb::AlterTableType as A;
    matches!(
        A::try_from(cmd.subtype).unwrap_or(A::Undefined),
        A::AtDropColumn
            | A::AtDropConstraint
            | A::AtAlterColumnType
            | A::AtAddColumn
            | A::AtSetExpression
    )
}

/// Whether changing a column's type from `from` to `to` rewrites the table
/// (ATColumnChangeRequiresRewrite): not when the conversion is binary (pg_cast's method `b`)
/// to an unconstrained type, or only relaxes the type modifier (a longer varchar, a wider
/// numeric of the same scale, a finer time precision).
fn type_change_rewrites(from: &DataType, to: &DataType) -> bool {
    use DataType as T;
    let (fm, tm) = (from.typmod(), to.typmod());
    if from == to {
        return false;
    }
    if from.oid() == to.oid() && !from.is_array() {
        return match to {
            T::Varchar(_) | T::Varbit(_) => tm >= 0 && (fm < 0 || tm < fm),
            // (precision << 16 | scale) + 4
            T::Numeric(_) => {
                let (fm, tm) = (fm - 4, tm - 4);
                tm >= 0 && (fm < 0 || (tm & 0xffff) != (fm & 0xffff) || tm >> 16 < fm >> 16)
            }
            // (6 is what the type has without: TemporalSimplify.)
            T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) => {
                (0..6).contains(&tm) && (fm < 0 || tm < fm)
            }
            // (interval_support: the least field kept, 0 a second, and its precision.)
            T::Interval(_) => {
                let least = |m: i32| match (m >> 16) & 0x7fff {
                    _ if m < 0 => 0,
                    r if r & 1 << 12 != 0 => 0,
                    r if r & 1 << 11 != 0 => 1,
                    r if r & 1 << 10 != 0 => 2,
                    r if r & 1 << 3 != 0 => 3,
                    r if r & 1 << 1 != 0 => 4,
                    _ => 5,
                };
                let precision = |m: i32| if m < 0 { 0xffff } else { m & 0xffff };
                tm >= 0
                    && !(least(tm) <= least(fm)
                        && (least(fm) > 0 || precision(tm) >= 6 || precision(tm) >= precision(fm)))
            }
            _ => true,
        };
    }
    !(tm < 0 && system::builtin_cast_method(from.oid(), to.oid()).is_some_and(|(m, _)| m == 'b'))
}

fn conflicting_null(col: &str, table: &str) -> Error {
    Error::new(
        code::SYNTAX_ERROR,
        format!("conflicting NULL/NOT NULL declarations for column \"{col}\" of table \"{table}\""),
    )
}

pub(super) fn type_max(ty: &DataType) -> i64 {
    match ty {
        DataType::Int2 => i16::MAX as i64,
        DataType::Int4 => i32::MAX as i64,
        _ => i64::MAX,
    }
}

/// What a held row costs a rewrite besides itself (`row_memory`), from above: its old key, xmin and TID, its new TID, its number of index
/// entries, and its place in the order they are sorted into.
const REWRITE_ROW: usize = 160;

fn rewrite_row_memory(row: &[Value]) -> usize {
    REWRITE_ROW + crate::exec::workmem::row_memory(row)
}

/// What a rewrite holds of its rows: `old` bytes of the old ones, which the new ones take the places of and may be bigger than. `streams`:
/// whether it can go on without holding them.
struct Room {
    held: Held,
    old: usize,
    made: usize,
    streams: bool,
}

impl Room {
    /// Whether `row` is one too many, with `more` bytes held beside the rows.
    fn full(&mut self, row: &[Value], more: usize) -> bool {
        self.made += rewrite_row_memory(row);
        self.held.now(self.old.max(self.made + more)) && self.streams
    }
}

/// Whether computing `e` may read a table, as a function somebody made can: everything but the built-in functions that compute, and those
/// of a row's own (`nextval`).
fn reads_tables(e: &Expr) -> bool {
    let mut reads = false;
    e.walk(&mut |x| {
        reads |= match x {
            Expr::Subquery(_) | Expr::CoerceToDomain(..) => true,
            Expr::Call(f, ..) => f.oid >= crate::catalog::FIRST_USER_OID || f.volatility == 'v'
                && !matches!(f.name, "nextval" | "random" | "random_normal" | "gen_random_uuid" | "uuidv4" | "uuidv7" | "clock_timestamp" | "timeofday"),
            _ => false,
        }
    });
    reads
}

/// Where the rows of a rewrite that go one by one come from (`Ddl::rewrite_streamed`).
enum RowsLeft {
    Scan(crate::txn::TxnScan),
    /// It holds all of them (`held`: what they take, less with each that goes), `made` of them new rows already: these took more than
    /// it may hold. (`run`: the heap that takes the old one's place, if it is that kind of rewrite.)
    Held { rows: Vec<(Vec<u8>, Row)>, made: usize, run: Option<crate::txn::spill::FreshRun>, held: Held },
    Sorted(crate::exec::bytesort::ByteSort),
    /// The new rows, all of them.
    New(crate::exec::blockfile::BlockFile),
}

impl RowsLeft {
    fn held(rows: Vec<(Vec<u8>, Row)>, made: usize, run: Option<crate::txn::spill::FreshRun>, room: Room) -> RowsLeft {
        let mut held = room.held;
        held.now(rows.iter().map(|(_, r)| rewrite_row_memory(r)).sum());
        RowsLeft::Held { rows, made, run, held }
    }
}

/// Whose rows `stream_rows` writes: CREATE TABLE AS's, a materialized view's, which are frozen, or a table's own, rewritten.
#[derive(Clone, Copy, PartialEq)]
enum Streamed {
    Inserts,
    Frozen,
    Rewrite,
}

/// The columns whose NOT NULL isn't valid yet: a rewrite doesn't check it.
fn unchecked_not_nulls(t: &Table) -> Vec<usize> {
    let of = |k: &crate::catalog::Constraint| match k.kind {
        ConstraintKind::NotNull { column } if !k.validated => Some(column),
        _ => None,
    };
    t.constraints.iter().filter_map(of).collect()
}

/// `f` with the transaction's sink open for its fresh writes when `want` and none is open
/// already (another load's: not taken over), as a load's (`Txn::open_sink`: sorted runs linked
/// at commit, not the write buffer, its journal and a compaction over the table's old files);
/// `f` is told whether it is. Closed after `f` whatever it returned: what follows reads the rows.
pub(super) fn with_bulk_sink<T>(ctx: &crate::exec::ExecCtx, want: bool, f: impl FnOnce(bool) -> Result<T>) -> Result<T> {
    let sink = want && {
        let mut txn = ctx.txn.borrow_mut();
        let open = !txn.sink_open() && txn.open_sink();
        if open {
            txn.sink_runs_ok();
        }
        open
    };
    let r = f(sink);
    if sink {
        ctx.txn.borrow_mut().close_sink()?;
    }
    r
}

/// Whether query `plan` hands its rows out as a table's stored rows laid out as `t`'s are, byte
/// for byte (`stream_new_rows`): a plain scan of a table whose columns, all stored (none
/// dropped, virtual or generated), are `t`'s, of the same types and typmods, in the same order.
/// Anything else: false (its rows go in decoded).
fn same_stored_layout(plan: &crate::sql::plan::Plan, t: &Table) -> bool {
    let crate::sql::plan::Plan::Scan(s) = plan else { return false };
    let src = &s.table;
    let plain = |c: &crate::catalog::Column| !c.dropped && !c.virtual_gen && c.generated.is_none();
    src.columns.len() == t.columns.len()
        && src.columns.iter().all(plain)
        && t.columns.iter().all(plain)
        && src.columns.iter().zip(&t.columns).all(|(a, b)| a.ty == b.ty)
}

/// The per-table counter behind hidden row ids (keyed by the table's oid).
pub(crate) fn rowid_sequence(t: &Table) -> Sequence {
    Sequence {
        oid: t.oid,
        schema: t.schema,
        name: t.name.clone(),
        owner: t.owner,
        ty: DataType::Int8,
        start: 1,
        increment: 1,
        min: 1,
        max: i64::MAX,
        // (Logged ahead in large steps: every insert takes a value; one skipped after a
        // crash is harmless.)
        cache: crate::txn::ROWID_CACHE,
        cycle: false,
        owned_by: None,
        unlogged: None,
    }
}

/// The key collations duplicates of an index's keys are found under: its entries' (a
/// clustered primary key's data keys are bytes, but its duplicates are equal keys too).
fn dup_colls(cat: &crate::catalog::Catalog, t: &Table, bix: &BoundIndex) -> Vec<Option<crate::storage::keys::KeyColl>> {
    if bix.index.id == 0 {
        crate::sql::binder::column_key_colls(cat, t, &bix.index)
    } else {
        bix.colls.clone()
    }
}

/// Order-preserving bytes for a tuple of values (for duplicate detection).
pub(super) fn key_bytes(vals: &[Value]) -> Vec<u8> {
    let mut k = Vec::new();
    key_bytes_into(&mut k, vals);
    k
}

/// `key_bytes` into `out` (emptied first).
pub(super) fn key_bytes_into(out: &mut Vec<u8>, vals: &[Value]) {
    out.clear();
    for v in vals {
        crate::storage::keys::encode_value(out, v, false);
    }
}

/// The snapshot a concurrent build read the rows at (the first, if it moved on), held until its
/// validation has compared them with the rows then; and the time its validation looks at the
/// index's entries from: the build's commit, or 0, all of them.
pub(super) struct BuiltAt {
    read: crate::storage::SnapshotPin,
    since: u64,
}

/// What a step of a concurrent build's validation looks at (`Ddl::validate_built`).
#[derive(Clone, Copy)]
enum Validate<'a> {
    /// The entries the build made of these rows, changed since.
    Built(&'a [Vec<u8>]),
    /// These entries, written since the build.
    Since(&'a [Vec<u8>]),
    /// The entries these rows should have.
    Lacking(&'a [Vec<u8>]),
    /// These rows in an index of a native access method (pgvector's).
    Native(&'a [Vec<u8>]),
}

impl Validate<'_> {
    fn len(self) -> usize {
        let (Validate::Built(k) | Validate::Since(k) | Validate::Lacking(k) | Validate::Native(k)) = self;
        k.len()
    }
}

/// Index `ix`'s values of a row (None: it leaves the row out), computed as the table's owner: the command is in
/// `Ddl::as_owner`, and `ix` was bound there.
pub(super) fn index_values(ix: &BoundIndex, row: &[Value], d: &Ddl) -> Result<Option<Vec<Value>>> {
    crate::session::maintain::check_bound_as_owner(ix, d.ctx)?;
    if let Some(p) = &ix.predicate
        && !crate::sql::expr::eval_bool(p, row, d.ctx)?
    {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(ix.keys.len());
    for k in &ix.keys {
        out.push(eval(k, row, d.ctx)?);
    }
    Ok(Some(out))
}

/// Whether SQL text mentions an identifier (a cheap dependency test), in any kind of node. (`NodeEnum::nodes` passes over several:
/// a subscript's or a field selection's argument, COLLATE's, an array's elements, a simple CASE's argument, XML and JSON.)
pub(super) fn view_mentions(sql: &str, ident: &str) -> bool {
    let Ok(stmts) = crate::sql::parse::parse(&format!("SELECT {sql}"))
        .or_else(|_| crate::sql::parse::parse(sql))
    else {
        return sql.contains(ident);
    };
    let mut names_it = |n: &pb::Node| matches!(&n.node, Some(NodeEnum::ColumnRef(c)) if c.fields.iter().any(|f| ast::sval(f) == Some(ident)));
    stmts.iter().filter_map(|s| s.stmt.as_deref()).any(|n| crate::sql::nodewalk::any(n, &mut names_it))
}

/// User columns can't take a system column's name.
fn system_name(name: &str) -> Result<()> {
    if name == "tableoid" || crate::exec::scan::SYS_COLS.iter().any(|(n, _)| *n == name) {
        return Err(Error::new(
            code::DUPLICATE_COLUMN,
            format!("column name \"{name}\" conflicts with a system column name"),
        ));
    }
    Ok(())
}

/// Operators that are their own commutator (exclusion constraints accept only these).
fn exclusion_commutative(op: &str) -> bool {
    matches!(
        op,
        "=" | "<>" | "&&" | "~=" | "-|-" | "?#" | "?||" | "?-|" | "#" | "+" | "*" | "&" | "|"
    )
}

/// Whether `op` belongs to the operator family of opclass `opclass` of access method `method`.
/// The primary key's columns: the one keying the rows, or one WITHOUT OVERLAPS.
/// The columns of the index REPLICA IDENTITY USING INDEX chose (none: no such index).
pub(super) fn replident_columns(cat: &Catalog, t: &Table) -> Vec<usize> {
    if t.replident != Some('i') {
        return Vec::new();
    }
    cat.indexes
        .values()
        .filter(|i| i.table == t.oid && i.replident)
        .flat_map(|i| i.columns.iter())
        .filter_map(|c| match c.key {
            IndexKey::Column(i) => Some(i),
            _ => None,
        })
        .collect()
}

/// CREATE TABLE's inherited not-null constraints until they are made, after the table's own: a name one of those took isn't theirs
/// (AddRelationNotNullConstraints).
fn unnamed(c: &Constraint) -> bool {
    c.oid == 0 && !c.islocal && matches!(c.kind, ConstraintKind::NotNull { .. })
}

/// A CHECK and a NOT NULL constraint of one name in a CREATE TABLE: only pg_constraint's index tells.
fn two_kinds_named(t: &Table, name: &str) -> Error {
    Error::new(code::UNIQUE_VIOLATION, "duplicate key value violates unique constraint \"pg_constraint_conrelid_contypid_conname_index\"")
        .detail(format!("Key (conrelid, contypid, conname)=({}, 0, {name}) already exists.", t.oid))
}

/// dropconstraint_internal: a not-null constraint can't go from a primary key's column,
/// or one in the replica identity index.
fn not_null_droppable(cat: &Catalog, t: &Table, column: usize) -> Result<()> {
    if pk_columns(cat, t).is_some_and(|p| p.contains(&column)) {
        return Err(Error::new(
            code::INVALID_TABLE_DEFINITION,
            format!("column \"{}\" is in a primary key", t.columns[column].name),
        ));
    }
    if replident_columns(cat, t).contains(&column) {
        return Err(Error::new(
            code::INVALID_TABLE_DEFINITION,
            format!("column \"{}\" is in index used as replica identity", t.columns[column].name),
        ));
    }
    Ok(())
}

pub(super) fn pk_columns(cat: &Catalog, t: &Table) -> Option<Vec<usize>> {
    if let Some(p) = &t.pkey {
        return Some(p.clone());
    }
    let con = t.constraints.iter().find(|c| c.period == Some('p'))?;
    let ix = cat.indexes.get(&con.kind.index()?)?;
    Some(
        ix.columns
            .iter()
            .filter_map(|c| match c.key {
                IndexKey::Column(i) => Some(i),
                _ => None,
            })
            .collect(),
    )
}

/// A partition's columns take their partitioned table's identity (and its sequence).
pub(super) fn share_identity(parent: &Table, part: &mut Table) {
    for c in part.columns.iter_mut().filter(|c| !c.dropped) {
        if let Some(pc) = parent.column_index(&c.name).map(|j| &parent.columns[j]) {
            c.identity = pc.identity.clone();
            c.seq = if pc.identity.is_some() { pc.seq } else { None };
        }
    }
}

impl Ddl<'_, '_> {
    /// After an identity change on a partitioned table: its partitions follow.
    fn identity_to_partitions(&mut self, t: &Table) {
        if t.partkey.is_none() {
            return;
        }
        for p in self.cat.partitions(t.oid) {
            let Some(part) = self.cat.tables.get(&p).cloned() else {
                continue;
            };
            let mut part = (*part).clone();
            share_identity(t, &mut part);
            self.cat.put_table(part.clone());
            self.identity_to_partitions(&part);
        }
    }
}

/// A table's storage parameters (heap_reloptions): `opts` set over `base` (ALTER TABLE
/// SET), or removed from it (`reset`). Values are kept as written.
pub(super) fn heap_options(opts: &[pb::Node], base: &[String], reset: bool) -> Result<Vec<String>> {
    use crate::session::ddl::def_elems;
    enum Kind {
        Int(i64, i64),
        Real(f64, f64),
        Bool,
        Cleanup,
    }
    const AV: &[(&str, Kind)] = &[
        ("autovacuum_enabled", Kind::Bool),
        ("autovacuum_vacuum_threshold", Kind::Int(0, i32::MAX as i64)),
        (
            "autovacuum_vacuum_max_threshold",
            Kind::Int(-1, i32::MAX as i64),
        ),
        (
            "autovacuum_vacuum_insert_threshold",
            Kind::Int(-1, i32::MAX as i64),
        ),
        (
            "autovacuum_analyze_threshold",
            Kind::Int(0, i32::MAX as i64),
        ),
        ("autovacuum_vacuum_cost_limit", Kind::Int(1, 10000)),
        ("autovacuum_freeze_min_age", Kind::Int(0, 1_000_000_000)),
        (
            "autovacuum_freeze_max_age",
            Kind::Int(100_000, 2_000_000_000),
        ),
        ("autovacuum_freeze_table_age", Kind::Int(0, 2_000_000_000)),
        (
            "autovacuum_multixact_freeze_min_age",
            Kind::Int(0, 1_000_000_000),
        ),
        (
            "autovacuum_multixact_freeze_max_age",
            Kind::Int(10_000, 2_000_000_000),
        ),
        (
            "autovacuum_multixact_freeze_table_age",
            Kind::Int(0, 2_000_000_000),
        ),
        (
            "log_autovacuum_min_duration",
            Kind::Int(-1, i32::MAX as i64),
        ),
        ("autovacuum_vacuum_cost_delay", Kind::Real(0.0, 100.0)),
        ("autovacuum_vacuum_scale_factor", Kind::Real(0.0, 100.0)),
        (
            "autovacuum_vacuum_insert_scale_factor",
            Kind::Real(0.0, 100.0),
        ),
        ("autovacuum_analyze_scale_factor", Kind::Real(0.0, 100.0)),
        ("vacuum_index_cleanup", Kind::Cleanup),
        ("vacuum_truncate", Kind::Bool),
        ("vacuum_max_eager_freeze_failure_rate", Kind::Real(0.0, 1.0)),
    ];
    const HEAP: &[(&str, Kind)] = &[
        ("fillfactor", Kind::Int(10, 100)),
        ("toast_tuple_target", Kind::Int(128, 8160)),
        ("parallel_workers", Kind::Int(0, 1024)),
        ("user_catalog_table", Kind::Bool),
        // roll's own, not Postgres's: `roll_pk_clustered = true` stores the rows keyed by
        // a non-deferrable primary key (no index entries of its own: faster writes and key
        // lookups) instead of under a hidden row id in heap order, so scans come out in key
        // order. Partitioned tables take it too (only it), and pass it to new partitions.
        // A table without a primary key keeps it until one is added (as pg_dump adds
        // keys); ALTER TABLE SET / RESET lays the rows out again; dropping the key ends
        // it. See `pk_clustered_change` and tests/regress/STATUS.md (By design).
        (crate::catalog::PK_CLUSTERED, Kind::Bool),
    ];
    let bad = |msg: String| Error::new(code::INVALID_PARAMETER_VALUE, msg);
    let mut out: Vec<String> = base.to_vec();
    let mut seen: Vec<(String, String)> = Vec::new();
    for d in def_elems(opts) {
        let key = if d.defnamespace.is_empty() {
            d.defname.clone()
        } else {
            format!("{}.{}", d.defnamespace, d.defname)
        };
        if reset {
            if d.arg.is_some() {
                return Err(bad("RESET must not include values for parameters".to_string()));
            }
            out.retain(|o| o.split_once('=').map_or(o.as_str(), |(k, _)| k) != key);
            continue;
        }
        if !d.defnamespace.is_empty() && d.defnamespace != "toast" {
            return Err(bad(format!(
                "unrecognized parameter namespace \"{}\"",
                d.defnamespace
            )));
        }
        if d.defnamespace.is_empty() && d.defname == "oids" {
            let v = ast::def_arg_str(d).unwrap_or_else(|| "true".into());
            if crate::types::text::parse_bool(&v).unwrap_or(false) {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "tables declared WITH OIDS are not supported",
                ));
            }
            continue;
        }
        let kind = AV
            .iter()
            .chain(if d.defnamespace.is_empty() { HEAP } else { &[] })
            .find(|(n, _)| *n == d.defname)
            .map(|(_, k)| k);
        let Some(kind) = kind else {
            return Err(bad(format!("unrecognized parameter \"{}\"", d.defname)));
        };
        if seen.iter().any(|(k, _)| *k == key) {
            return Err(bad(format!(
                "parameter \"{}\" specified more than once",
                d.defname
            )));
        }
        let v = ast::def_arg_str(d).unwrap_or_else(|| "true".into());
        match kind {
            Kind::Int(lo, hi) => {
                // (parse_int: a fractional value rounds.)
                let n: i64 = v
                    .trim()
                    .parse()
                    .ok()
                    .or_else(|| {
                        let f: f64 = v.trim().parse().ok()?;
                        (f.is_finite() && f.abs() < 1e18).then(|| f.round_ties_even() as i64)
                    })
                    .ok_or_else(|| {
                        bad(format!(
                            "invalid value for integer option \"{}\": {v}",
                            d.defname
                        ))
                    })?;
                if n < *lo || n > *hi {
                    return Err(bad(format!(
                        "value {v} out of bounds for option \"{}\"",
                        d.defname
                    ))
                    .detail(format!("Valid values are between \"{lo}\" and \"{hi}\".")));
                }
            }
            Kind::Real(lo, hi) => {
                let n: f64 = v.trim().parse().map_err(|_| {
                    bad(format!(
                        "invalid value for floating point option \"{}\": {v}",
                        d.defname
                    ))
                })?;
                if n < *lo || n > *hi {
                    return Err(bad(format!(
                        "value {v} out of bounds for option \"{}\"",
                        d.defname
                    ))
                    .detail(format!(
                        "Valid values are between \"{lo:.6}\" and \"{hi:.6}\"."
                    )));
                }
            }
            Kind::Bool => {
                if crate::types::text::parse_bool(&v).is_err() {
                    return Err(bad(format!(
                        "invalid value for boolean option \"{}\": {v}",
                        d.defname
                    )));
                }
            }
            Kind::Cleanup => {
                if v != "auto" && crate::types::text::parse_bool(&v).is_err() {
                    return Err(bad(format!(
                        "invalid value for enum option \"{}\": {v}",
                        d.defname
                    ))
                    .detail("Valid values are \"on\", \"off\", and \"auto\"."));
                }
            }
        }
        seen.push((key, v));
    }
    // (Toast parameters, kept as `toast.name`, are the TOAST table's.)
    for (k, v) in seen {
        out.retain(|o| o.split_once('=').map_or(o.as_str(), |(n, _)| n) != k);
        out.push(format!("{k}={v}"));
    }
    Ok(out)
}

/// Storage parameters a partitioned table can't have: all of Postgres's (roll's
/// `roll_pk_clustered` it keeps for its partitions).
fn partitioned_refuses(opts: &[String]) -> bool {
    opts.iter()
        .any(|o| o.split_once('=').map_or(o.as_str(), |(k, _)| k) != crate::catalog::PK_CLUSTERED)
}

/// Whether reloptions name `roll_pk_clustered` at all (on or off).
fn names_pk_clustered(opts: &[String]) -> bool {
    opts.iter()
        .any(|o| o.split_once('=').map_or(o.as_str(), |(k, _)| k) == crate::catalog::PK_CLUSTERED)
}

/// `roll_pk_clustered` on a table whose primary key can't key its rows.
fn pk_clustered_unusable(t: &Table, why: &str) -> Error {
    Error::new(
        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
        format!(
            "storage parameter \"{}\" requires a non-deferrable primary key",
            crate::catalog::PK_CLUSTERED
        ),
    )
    .detail(format!("Relation \"{}\" {why}.", t.name))
}

/// Whether a new primary key of `t` keys its rows (index id 0) rather than having entries
/// of its own: under `roll_pk_clustered` (a deferrable key can't), or in the legacy layout.
pub(super) fn pk_keys_rows(t: &Table, deferrable: bool) -> Result<bool> {
    if crate::storage::keys::primary_key_keys_rows() {
        return Ok(true);
    }
    if !t.pk_clustered() {
        return Ok(false);
    }
    if deferrable {
        return Err(pk_clustered_unusable(t, "would have a deferrable primary key"));
    }
    Ok(true)
}

fn partitioned_options() -> Error {
    Error::new(
        code::WRONG_OBJECT_TYPE,
        "cannot specify storage parameters for a partitioned table",
    )
    .hint("Specify storage parameters for its leaf partitions instead.")
}

/// STORAGE plain | external | extended | main | default (None: the type's).
pub(super) fn storage_kind(name: &str, ty: &DataType) -> Result<Option<char>> {
    let name = name.to_ascii_lowercase();
    let storage = match name.as_str() {
        "plain" => Some('p'),
        "external" => Some('e'),
        "extended" => Some('x'),
        "main" => Some('m'),
        "default" => None,
        _ => {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("invalid storage type \"{name}\""),
            ));
        }
    };
    if ty.typlen() != -1 && storage.is_some_and(|s| s != 'p') {
        return Err(Error::new(
            code::FEATURE_NOT_SUPPORTED,
            format!(
                "column data type {} can only have storage PLAIN",
                ty.sql_name()
            ),
        ));
    }
    Ok(storage)
}

pub(super) fn storage_name(c: char) -> &'static str {
    match c {
        'p' => "PLAIN",
        'e' => "EXTERNAL",
        'm' => "MAIN",
        _ => "EXTENDED",
    }
}

pub(super) fn compression_name(c: Option<char>) -> &'static str {
    match c {
        Some('p') => "pglz",
        Some('l') => "lz4",
        _ => "",
    }
}

/// COMPRESSION pglz | lz4 | default.
pub(super) fn compression_method(name: &str) -> Result<Option<char>> {
    match name {
        "pglz" => Ok(Some('p')),
        "lz4" => Ok(Some('l')),
        "default" => Ok(None),
        _ => Err(Error::new(
            code::INVALID_PARAMETER_VALUE,
            format!("invalid compression method \"{name}\""),
        )),
    }
}

/// Column options (ALTER COLUMN SET / RESET (n_distinct = …)) over `base`, as `name=value`.
fn attribute_options(opts: &[pb::Node], mut base: Vec<String>, reset: bool) -> Result<Vec<String>> {
    for d in super::def_elems(opts) {
        if reset {
            if d.arg.is_some() {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    "RESET must not include values for parameters",
                ));
            }
            base.retain(|o| o.split_once('=').map_or(o.as_str(), |(k, _)| k) != d.defname);
            continue;
        }
        if !matches!(d.defname.as_str(), "n_distinct" | "n_distinct_inherited")
            || !d.defnamespace.is_empty()
        {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("unrecognized parameter \"{}\"", d.defname),
            ));
        }
        let v = ast::def_arg_str(d).unwrap_or_default();
        let n: f64 = v.trim().parse().map_err(|_| {
            Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!(
                    "invalid value for floating point option \"{}\": {v}",
                    d.defname
                ),
            )
        })?;
        if n < -1.0 {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("value {v} out of bounds for option \"{}\"", d.defname),
            )
            .detail(format!(
                "Valid values are between \"-1.000000\" and \"{DBL_MAX}\"."
            )));
        }
        base.retain(|o| o.split_once('=').map_or(o.as_str(), |(k, _)| k) != d.defname);
        base.push(format!("{}={v}", d.defname));
    }
    Ok(base)
}

/// DBL_MAX as printf's %f writes it.
const DBL_MAX: &str = "179769313486231570814527423731704356798070567525844996598917476803157260780028538760589558632766878171540458953514382464234321326889464182768467546703537516986049910576551282076245490090389328944075868508455133942304583236903222948165808559332123348274797826204144723168738177180919299881250404026184124858368.000000";

impl Ddl<'_, '_> {
    /// SET STATISTICS n | DEFAULT: None for the default (-1).
    pub(super) fn stat_target(&self, def: Option<&pb::Node>) -> Result<Option<i16>> {
        let Some(n) = def.and_then(ast::ival) else {
            return Ok(None);
        };
        if n < -1 {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("statistics target {n} is too low"),
            ));
        }
        if n > 10000 {
            self.ctx.notice(crate::session::warning(
                code::INVALID_PARAMETER_VALUE,
                "lowering statistics target to 10000",
            ));
            return Ok(Some(10000));
        }
        Ok(if n == -1 { None } else { Some(n as i16) })
    }

    /// REPLICA IDENTITY USING INDEX: a unique, immediate, plain, complete index over NOT NULL
    /// columns of `t`.
    fn replica_index(&self, t: &Table, name: &str) -> Result<u32> {
        let ix = match self.cat.relation_in(t.schema, name) {
            Some(Relation::Index(i)) if i.table == t.oid => i,
            Some(Relation::Index(_)) => {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("\"{name}\" is not an index for table \"{}\"", t.name),
                ));
            }
            _ => {
                return Err(Error::new(
                    code::UNDEFINED_OBJECT,
                    format!("index \"{name}\" for table \"{}\" does not exist", t.name),
                ));
            }
        };
        let bad = |c: &'static str, m: String| Err(Error::new(c, m));
        // (A WITHOUT OVERLAPS key's index is unique for the catalogs.)
        let temporal = t
            .constraints
            .iter()
            .any(|c| c.kind.index() == Some(ix.oid) && c.without_overlaps());
        if !temporal && (!ix.unique || ix.method != "btree") {
            return bad(
                code::WRONG_OBJECT_TYPE,
                format!("cannot use non-unique index \"{name}\" as replica identity"),
            );
        }
        if t.constraints
            .iter()
            .any(|c| c.kind.index() == Some(ix.oid) && c.deferral().0)
        {
            return bad(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot use non-immediate index \"{name}\" as replica identity"),
            );
        }
        if ix
            .columns
            .iter()
            .any(|c| matches!(c.key, IndexKey::Expr(_)))
        {
            return bad(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot use expression index \"{name}\" as replica identity"),
            );
        }
        if ix.predicate.is_some() {
            return bad(
                code::FEATURE_NOT_SUPPORTED,
                format!("cannot use partial index \"{name}\" as replica identity"),
            );
        }
        for c in &ix.columns {
            if let IndexKey::Column(i) = c.key
                && !t.columns[i].not_null
            {
                return bad(
                    code::WRONG_OBJECT_TYPE,
                    format!(
                        "index \"{name}\" cannot be used as replica identity because column \"{}\" is nullable",
                        t.columns[i].name
                    ),
                );
            }
        }
        // (An invalid one will do: ALTER TABLE ONLY on a partitioned table makes those.)
        Ok(ix.oid)
    }

    /// ALTER CONSTRAINT name [NOT] DEFERRABLE [INITIALLY …] of a foreign key, with its
    /// clones on partitions and the constraints derived from it.
    /// ALTER CONSTRAINT: a foreign key's deferrability or enforceability, or whether a
    /// not-null constraint is inherited.
    fn alter_constraint(&mut self, t: &mut Table, ac: &pb::AtAlterConstraint) -> Result<()> {
        let name = ac.conname.as_str();
        let Some(c) = t.constraints.iter().find(|c| c.name == name).cloned() else {
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!(
                    "constraint \"{name}\" of relation \"{}\" does not exist",
                    t.name
                ),
            ));
        };
        let fk = matches!(c.kind, ConstraintKind::ForeignKey { .. });
        if ac.alter_deferrability && !fk {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!(
                    "constraint \"{name}\" of relation \"{}\" is not a foreign key constraint",
                    t.name
                ),
            ));
        }
        if ac.alter_enforceability && !fk {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!(
                    "cannot alter enforceability of constraint \"{name}\" of relation \"{}\"",
                    t.name
                ),
            ));
        }
        let ConstraintKind::NotNull { column } = c.kind else {
            if ac.alter_inheritability {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!(
                        "constraint \"{name}\" of relation \"{}\" is not a not-null constraint",
                        t.name
                    ),
                ));
            }
            return self.alter_fk(t, &c, ac);
        };
        if ac.alter_inheritability && ac.noinherit && c.inhcount > 0 {
            return Err(Error::new(
                code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                format!(
                    "cannot alter inherited constraint \"{name}\" on relation \"{}\"",
                    t.name
                ),
            ));
        }
        if ac.noinherit && t.partkey.is_some() {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!(
                    "not-null constraint \"{name}\" on partitioned table \"{}\" cannot be NO INHERIT",
                    t.name
                ),
            ));
        }
        if c.no_inherit == ac.noinherit {
            return Ok(());
        }
        for x in t.constraints.iter_mut().filter(|x| x.oid == c.oid) {
            x.no_inherit = ac.noinherit;
        }
        // The children's copies stop (or start again) being inherited from here.
        let colname = t.columns[column].name.clone();
        if !ac.noinherit {
            return self.not_null_children(t.oid, &colname, &c.name);
        }
        for child in self.cat.children(t.oid).to_vec() {
            let Some(ch) = self.cat.tables.get(&child).cloned() else {
                continue;
            };
            let Some(ci) = ch.column_index(&colname) else {
                continue;
            };
            let mut ch = (*ch).clone();
            if let Some(x) = ch
                .constraints
                .iter_mut()
                .find(|x| matches!(x.kind, ConstraintKind::NotNull { column } if column == ci))
            {
                // The direct children keep it as their own.
                x.inhcount = x.inhcount.saturating_sub(1);
                x.islocal = true;
            }
            self.cat.put_table(ch);
        }
        Ok(())
    }

    /// ALTER CONSTRAINT of a foreign key, applied to the copies in partitions too.
    fn alter_fk(
        &mut self,
        t: &mut Table,
        c: &Constraint,
        ac: &pb::AtAlterConstraint,
    ) -> Result<()> {
        let name = c.name.as_str();
        if c.parent != 0 {
            // (The topmost constraint it derives from.)
            let find = |oid: u32| {
                self.cat.tables.values().find_map(|x| {
                    x.constraints
                        .iter()
                        .find(|p| p.oid == oid)
                        .map(|p| (p.parent, p.name.clone(), x.name.clone()))
                })
            };
            let (mut pname, mut ptable) = (String::new(), String::new());
            let mut cur = c.parent;
            while let Some((up, n, tn)) = find(cur) {
                (pname, ptable) = (n, tn);
                if up == 0 {
                    break;
                }
                cur = up;
            }
            return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("cannot alter constraint \"{name}\" on relation \"{}\"", t.name))
                .detail(format!("Constraint \"{name}\" is derived from constraint \"{pname}\" of relation \"{ptable}\"."))
                .hint("You may alter the constraint it derives from instead."));
        }
        // Enforcing it again checks the rows.
        if ac.alter_enforceability
            && ac.is_enforced
            && !c.enforced
            && let ConstraintKind::ForeignKey {
                columns,
                ref_table,
                ref_columns,
                match_full,
                ..
            } = &c.kind
        {
            let parent = self
                .cat
                .tables
                .get(ref_table)
                .cloned()
                .ok_or_else(|| crate::error::internal("parent"))?;
            self.validate_fk(t, &parent, columns, ref_columns, name, *match_full, c.is_period())?;
        }
        let set = |c: &mut Constraint| {
            if ac.alter_deferrability
                && let ConstraintKind::ForeignKey {
                    deferrable: d,
                    initially_deferred: i,
                    ..
                } = &mut c.kind
            {
                (*d, *i) = (ac.deferrable, ac.initdeferred);
            }
            if ac.alter_enforceability {
                // (Its triggers go, or are made: enabled ones.)
                if c.enforced != ac.is_enforced {
                    c.ri_enabled.clear();
                }
                c.enforced = ac.is_enforced;
                c.validated = ac.is_enforced;
            }
        };
        let root = c.oid;
        for c in t.constraints.iter_mut().filter(|c| c.oid == root) {
            set(c);
        }
        // Everything descending from it, wherever it lives.
        let mut family = vec![root];
        let mut i = 0;
        while i < family.len() {
            let p = family[i];
            for x in self.cat.tables.values() {
                for c in &x.constraints {
                    if c.parent == p && !family.contains(&c.oid) {
                        family.push(c.oid);
                    }
                }
            }
            i += 1;
        }
        let owners: Vec<u32> = self
            .cat
            .tables
            .values()
            .filter(|x| {
                x.oid != t.oid && x.constraints.iter().any(|c| family[1..].contains(&c.oid))
            })
            .map(|x| x.oid)
            .collect();
        for o in owners {
            let mut x = (*self.cat.tables[&o]).clone();
            for c in x
                .constraints
                .iter_mut()
                .filter(|c| family[1..].contains(&c.oid))
            {
                set(c);
            }
            self.cat.put_table(x);
        }
        for c in t
            .constraints
            .iter_mut()
            .filter(|c| family[1..].contains(&c.oid))
        {
            set(c);
        }
        if ac.alter_enforceability && ac.is_enforced && !c.enforced && self.fk_trigger_oids_taken(t, &family) {
            let mut tables = vec![t.clone()];
            let mut remap = Vec::new();
            self.rebuild_fk(&mut tables, &None, 0, root, &mut remap);
            for (old, new) in remap {
                self.cat.move_comments(old, new);
            }
            for tb in tables {
                match tb.oid == t.oid {
                    true => *t = tb,
                    false => self.cat.put_table(tb),
                }
            }
        }
        Ok(())
    }

    /// Whether the oids that `trigger::ri_triggers` makes up for the triggers of foreign key `family` (`t`'s own first, then
    /// what comes from it), which is enforced again, are another trigger's too, or two of its own have the same. ALTER TYPE
    /// made it anew meanwhile, with no more oids than the constraints' own.
    fn fk_trigger_oids_taken(&self, t: &Table, family: &[u32]) -> bool {
        let others = self.cat.tables.values().filter(|x| x.oid != t.oid).flat_map(|x| &x.constraints);
        let mut oids: Vec<u32> = Vec::new();
        for c in t.constraints.iter().chain(others).filter(|c| family.contains(&c.oid)) {
            oids.extend(c.oid + 1..=c.oid + if c.oid == family[0] && c.ri_check == 0 { 4 } else { 2 });
            if c.ri_check != 0 {
                oids.extend(c.ri_check + 1..=c.ri_check + 2);
            }
        }
        oids.sort_unstable();
        let anothers = |o: &u32| {
            self.cat.triggers.contains_key(o)
                || crate::exec::trigger::ri_trigger(&self.cat, *o).is_some_and(|r| !family.contains(&r.constraint))
        };
        oids.windows(2).any(|w| w[0] == w[1]) || oids.last().is_some_and(|o| *o >= self.cat.next_oid) || oids.iter().any(anothers)
    }
}

/// Whether an ALTER TABLE subcommand adds a constraint with an index: UNIQUE, PRIMARY KEY or EXCLUDE.
fn new_index(c: &pb::AlterTableCmd) -> bool {
    use pb::ConstrType as K;
    let Some(NodeEnum::Constraint(k)) = c.def.as_deref().and_then(inner) else { return false };
    matches!(K::try_from(k.contype), Ok(K::ConstrUnique | K::ConstrPrimary | K::ConstrExclusion))
}

/// Whether an expression computes or produces a value of a user-defined type.
fn uses_user_type(e: &Expr) -> bool {
    let mut found = false;
    e.walk(&mut |x| {
        if !matches!(
            x,
            Expr::Agg(..) | Expr::Window(..) | Expr::Grouping(_) | Expr::Srf(..)
        ) && x.ty().oid() >= crate::catalog::FIRST_USER_OID
        {
            found = true;
        }
    });
    found
}

/// Whether a foreign key's referencing column type `a` works with its referenced key's type
/// `b` (ATAddForeignKeyConstraint: an equality operator of the key's opfamily, or an
/// implicit cast to the key's type).
fn fk_types_compatible(a: &DataType, b: &DataType) -> bool {
    a.same_base(b)
        || matches!(
            (a, b),
            (
                DataType::Int2 | DataType::Int4 | DataType::Int8,
                DataType::Int2 | DataType::Int4 | DataType::Int8
            )
        )
        || matches!(
            (a, b),
            (
                DataType::Text
                    | DataType::Varchar(_)
                    | DataType::Name
                    | DataType::Bpchar(_),
                DataType::Text
                    | DataType::Varchar(_)
                    | DataType::Name
                    | DataType::Bpchar(_)
            )
        )
        // (Cross-type equality in the opfamily: float_ops, datetime_ops.)
        || matches!(
            (a, b),
            (DataType::Float4 | DataType::Float8, DataType::Float4 | DataType::Float8)
                | (
                    DataType::Date | DataType::Timestamp(_) | DataType::Timestamptz(_),
                    DataType::Date | DataType::Timestamp(_) | DataType::Timestamptz(_)
                )
        )
        // Else an implicit cast from the referencing type to the key's type does
        // (with the key's own equality).
        || crate::sql::func::can_coerce(a, b)
}

/// A name a DEFAULT doesn't find is taken for a column reference, which it can't have.
pub(super) fn default_error(err: Error) -> Error {
    // (A relation name's input — 'x'::regclass — fails as itself.)
    if err.code != code::UNDEFINED_COLUMN && (err.code != code::UNDEFINED_TABLE || err.message.starts_with("relation \"")) {
        return err;
    }
    let mut e = Error::new(code::FEATURE_NOT_SUPPORTED, "cannot use column reference in DEFAULT expression");
    e.position = err.position;
    e
}

/// A bare NULL default of a column with a type modifier as Postgres stores it: the NULL cast
/// to the type without its modifier, under the column's length coercion (pg_get_expr shows
/// `NULL::character varying` for a `varchar(254)` column). None: another default.
fn null_default_text(e: &pb::Node, ty: &DataType) -> Option<String> {
    let bare = matches!(inner(e), Some(NodeEnum::AConst(c)) if c.isnull);
    let base = match ty {
        DataType::Array(el) => el.as_ref(),
        t => t,
    };
    (bare && ty.catalog_typmod() >= 0 && !matches!(base, DataType::Base(_)))
        .then(|| format!("NULL::pg_catalog.{}", ty.without_typmod().typname()))
}

/// A CHECK has no subquery (a user function's body isn't one of the constraint's).
fn no_subquery(e: Expr) -> Result<Expr> {
    let mut sub = false;
    e.walk(&mut |x| sub |= matches!(x, Expr::Subquery(q) if q.func.is_none()));
    if sub {
        return Err(Error::new(code::FEATURE_NOT_SUPPORTED, "cannot use subquery in check constraint"));
    }
    Ok(e)
}
