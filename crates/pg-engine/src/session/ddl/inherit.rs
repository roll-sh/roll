//! Table inheritance: CREATE TABLE ... INHERITS (merging the parents' columns and constraints
//! with the local definitions, as Postgres's MergeAttributes does).

use super::Ddl;
use super::table::Pending;
use crate::catalog::{Column, Constraint, ConstraintKind, Relation, Sequence, Table};
use crate::error::{Error, Result, code};
use pg_query::protobuf as pb;
use std::sync::Arc;

/// Columns gathered from the parents, before the local definitions are merged in.
pub(super) struct Inherited {
    /// Number of inherited columns (they come first).
    pub ncols: usize,
    /// Per inherited column: the parents' defaults disagree.
    conflict_default: Vec<bool>,
    conflict_generated: Vec<bool>,
}

impl Ddl<'_, '_> {
    /// The INHERITS list, checked: tables only, each once, owned by the current user.
    pub(super) fn inherit_parents(&mut self, list: &[pb::Node], temp: bool) -> Result<Vec<Arc<Table>>> {
        let mut out: Vec<Arc<Table>> = Vec::new();
        for n in list {
            let Some(pg_query::NodeEnum::RangeVar(rv)) = crate::sql::binder::ast::inner(n) else {
                continue;
            };
            // (DefineRelation's parentLockmode.)
            let t = match self.open_rel_locked(rv, super::table::lockmode::SHARE_UPDATE_EXCLUSIVE)? {
                Some(Relation::Table(t)) if !self.cat.views.contains_key(&t.oid) => t,
                Some(_) => {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        format!(
                            "inherited relation \"{}\" is not a table or foreign table",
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
            };
            if t.partkey.is_some() {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("cannot inherit from partitioned table \"{}\"", t.name),
                ));
            }
            if t.partbound.is_some() {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("cannot inherit from partition \"{}\"", t.name),
                ));
            }
            if t.temporary && !temp {
                return Err(Error::new(
                    code::WRONG_OBJECT_TYPE,
                    format!("cannot inherit from temporary relation \"{}\"", t.name),
                ));
            }
            if self.ctx.sess.others_temp(&self.cat, t.schema) {
                return Err(Error::new(code::WRONG_OBJECT_TYPE, "cannot inherit from temporary relation of another session"));
            }
            self.require_owner(t.owner, "table", &t.name)?;
            if out.iter().any(|p| p.oid == t.oid) {
                return Err(Error::new(
                    code::DUPLICATE_TABLE,
                    format!(
                        "relation \"{}\" would be inherited from more than once",
                        t.name
                    ),
                ));
            }
            out.push(t);
        }
        Ok(out)
    }

    /// Start a child table with its parents' columns and inheritable constraints.
    pub(super) fn inherit_from(
        &mut self,
        t: &mut Table,
        parents: &[Arc<Table>],
    ) -> Result<Inherited> {
        let mut conflict_default = Vec::new();
        let mut conflict_generated = Vec::new();
        for p in parents {
            for (pi, pc) in p.live_columns() {
                // A NO INHERIT not-null stays with the parent.
                let inh_not_null = pc.not_null
                    && !p.constraints.iter().any(|k| {
                        k.no_inherit
                            && matches!(k.kind, ConstraintKind::NotNull { column } if column == pi)
                    });
                match t.column_index(&pc.name) {
                    Some(i) => {
                        self.notice(format!(
                            "merging multiple inherited definitions of column \"{}\"",
                            pc.name
                        ));
                        let c = &mut t.columns[i];
                        if c.ty != pc.ty || c.domain != pc.domain {
                            return Err(Error::new(
                                code::DATATYPE_MISMATCH,
                                format!("inherited column \"{}\" has a type conflict", pc.name),
                            )
                            .detail(format!(
                                "{} versus {}",
                                self.column_type(c),
                                self.column_type(pc)
                            )));
                        }
                        if collation_of(c) != collation_of(pc) {
                            return Err(Error::new(
                                code::COLLATION_MISMATCH,
                                format!(
                                    "inherited column \"{}\" has a collation conflict",
                                    pc.name
                                ),
                            )
                            .detail(format!(
                                "\"{}\" versus \"{}\"",
                                crate::types::collation::label(collation_of(c)),
                                crate::types::collation::label(collation_of(pc))
                            )));
                        }
                        let storage = |c: &Column| {
                            c.storage
                                .unwrap_or_else(|| crate::catalog::system::typstorage(&c.ty))
                        };
                        if storage(c) != storage(pc) {
                            return Err(Error::new(
                                code::DATATYPE_MISMATCH,
                                format!(
                                    "inherited column \"{}\" has a storage parameter conflict",
                                    pc.name
                                ),
                            )
                            .detail(format!(
                                "{} versus {}",
                                super::table::storage_name(storage(c)),
                                super::table::storage_name(storage(pc))
                            )));
                        }
                        // (A parent with no compression method set takes the other's.)
                        match (c.compression, pc.compression) {
                            (None, m) => c.compression = m,
                            (Some(a), Some(b)) if a != b => {
                                return Err(Error::new(
                                    code::DATATYPE_MISMATCH,
                                    format!(
                                        "column \"{}\" has a compression method conflict",
                                        pc.name
                                    ),
                                )
                                .detail(format!(
                                    "{} versus {}",
                                    super::table::compression_name(c.compression),
                                    super::table::compression_name(pc.compression)
                                )));
                            }
                            _ => {}
                        }
                        c.not_null |= inh_not_null;
                        // (MergeAttributes: the default of the parents that have one.)
                        match (&c.default, &pc.default) {
                            (None, d) => c.default.clone_from(d),
                            // (Two are compared by their trees: 11 and '11' are the same int.)
                            (Some(a), Some(b)) if !a.same_as(b) => {
                                let place = crate::sql::binder::place::Place::Default(&pc.ty, &pc.name);
                                let tree = |d| crate::sql::nodetree::def_node_tree(self.ctx, place, d);
                                if tree(a).is_none_or(|a| Some(a) != tree(b)) {
                                    conflict_default[i] = true;
                                }
                            }
                            _ => {}
                        }
                        // One parent's column generated and another's not: an error now
                        // (two expressions are resolved by the child's own).
                        if (c.generated.is_some(), c.virtual_gen) != (pc.generated.is_some(), pc.virtual_gen) {
                            return Err(Error::new(
                                code::DATATYPE_MISMATCH,
                                format!("inherited column \"{}\" has a generation conflict", pc.name),
                            ));
                        }
                        if let (Some(a), Some(b)) = (&c.generated, &pc.generated)
                            && !a.same_as(b)
                        {
                            conflict_generated[i] = true;
                        }
                        c.inhcount += 1;
                    }
                    None => {
                        let mut c = Column::new(pc.name.clone(), pc.ty.clone());
                        c.not_null = inh_not_null;
                        c.default = pc.default.clone();
                        c.generated = pc.generated.clone();
                        c.virtual_gen = pc.virtual_gen;
                        c.collation = pc.collation.clone();
                        c.domain = pc.domain;
                        c.storage = pc.storage;
                        c.compression = pc.compression;
                        c.inhcount = 1;
                        c.islocal = false;
                        t.columns.push(c);
                        conflict_default.push(false);
                        conflict_generated.push(false);
                    }
                }
            }
        }
        // Inherited defaults are stored with the table, before inherited checks (cooked
        // constraints, in StoreConstraints); local ones come after.
        for (i, c) in t.columns.iter_mut().enumerate() {
            if (c.default.is_some() || c.generated.is_some())
                && !conflict_default[i]
                && !conflict_generated[i]
            {
                c.def_oid = self.cat.alloc_oid();
            }
        }
        for p in parents {
            // A parent's constraints in name order (as the relcache and the
            // pg_constraint_conrelid_contypid_conname_index scan give them).
            let mut cons: Vec<&Constraint> = p.constraints.iter().collect();
            cons.sort_by(|a, b| a.name.cmp(&b.name));
            for pc in cons {
                match &pc.kind {
                    ConstraintKind::Check {
                        expr,
                        no_inherit: false,
                    } => {
                        let same = t.constraints.iter().find(|c| c.name == pc.name).is_some_and(|c| {
                            matches!(&c.kind, ConstraintKind::Check { expr: e, .. } if e.same_as(expr))
                        });
                        if let Some(c) = t.constraints.iter_mut().find(|c| c.name == pc.name) {
                            match &c.kind {
                                ConstraintKind::Check { .. } if same => {
                                    // (MergeCheckConstraint: enforced if any parent's is.)
                                    if pc.enforced && !c.enforced {
                                        c.enforced = true;
                                        c.validated = true;
                                    }
                                    c.inhcount += 1
                                }
                                _ => {
                                    return Err(Error::new(
                                        code::DUPLICATE_OBJECT,
                                        format!(
                                            "check constraint name \"{}\" appears multiple times but with different expressions",
                                            pc.name
                                        ),
                                    ));
                                }
                            }
                            continue;
                        }
                        self.copyable_check(p, &pc.name, expr)?;
                        // (A new table has no rows: an enforced copy is valid.)
                        let mut c = Constraint::new(
                            self.cat.alloc_oid(),
                            pc.name.clone(),
                            pc.kind.clone(),
                            pc.enforced,
                        );
                        c.enforced = pc.enforced;
                        c.inhcount = 1;
                        c.islocal = false;
                        t.constraints.push(c);
                    }
                    ConstraintKind::NotNull { column } if !pc.no_inherit => {
                        let Some(i) = t.column_index(&p.columns[*column].name) else {
                            continue;
                        };
                        if let Some(c) = t.constraints.iter_mut().find(
                            |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i),
                        ) {
                            c.inhcount += 1;
                            continue;
                        }
                        // Its oid comes after the table's own not-nulls' (create_table gives
                        // it, and a name of its own if another took this one by then).
                        let cname = pc.name.clone();
                        // A new child's copy is valid even under a NOT VALID one (its
                        // rows are new).
                        let mut c = Constraint::new(
                            0,
                            cname,
                            ConstraintKind::NotNull { column: i },
                            true,
                        );
                        c.inhcount = 1;
                        c.islocal = false;
                        t.constraints.push(c);
                    }
                    _ => {}
                }
            }
        }
        t.inherits = parents.iter().map(|p| p.oid).collect();
        Ok(Inherited {
            ncols: t.columns.len(),
            conflict_default,
            conflict_generated,
        })
    }

    /// A local column definition of a child table: merged into the inherited column of the
    /// same name, or added after them. `pos` is its 1-based position among the local columns.
    pub(super) fn child_column_def(
        &mut self,
        t: &mut Table,
        inh: &mut Inherited,
        cd: &pb::ColumnDef,
        pos: usize,
        pending: &mut Vec<Pending>,
        seqs: &mut Vec<Sequence>,
    ) -> Result<()> {
        let name = crate::catalog::truncate_ident(&cd.colname);
        let Some(e) = t
            .column_index(&name)
            .filter(|e| *e < inh.ncols && !t.columns[*e].islocal)
        else {
            return self.column_def(t, cd, pending, seqs);
        };
        if e + 1 == pos {
            self.notice(format!(
                "merging column \"{name}\" with inherited definition"
            ));
        } else {
            self.ctx.notice(
                crate::session::notice(format!(
                    "moving and merging column \"{name}\" with inherited definition"
                ))
                .detail("User-specified column moved to the position of the inherited column."),
            );
        }
        // Build the local definition on its own, then fold it into the inherited column.
        let mut scratch = t.clone();
        scratch.columns[e].dropped = true;
        let n = scratch.columns.len();
        let (np, ns) = (pending.len(), seqs.len());
        self.column_def(&mut scratch, cd, pending, seqs)?;
        let local = scratch.columns.pop().expect("new column");
        for p in &mut pending[np..] {
            p.remap_column(n, e);
        }
        for s in &mut seqs[ns..] {
            if let Some((_, c)) = &mut s.owned_by
                && *c == n
            {
                *c = e;
            }
        }
        let c = &t.columns[e];
        if local.ty != c.ty || local.domain != c.domain {
            return Err(Error::new(
                code::DATATYPE_MISMATCH,
                format!("column \"{name}\" has a type conflict"),
            )
            .detail(format!(
                "{} versus {}",
                self.column_type(c),
                self.column_type(&local)
            )));
        }
        if local.collation.is_some() && collation_of(&local) != collation_of(c) {
            return Err(Error::new(
                code::COLLATION_MISMATCH,
                format!("column \"{name}\" has a collation conflict"),
            )
            .detail(format!(
                "\"{}\" versus \"{}\"",
                crate::types::collation::label(collation_of(c)),
                crate::types::collation::label(collation_of(&local))
            )));
        }
        // MergeChildAttribute: a compression method given must agree. (A STORAGE clause is
        // only resolved later, so the inherited storage stays, unchecked.)
        if let (Some(a), Some(b)) = (c.compression, local.compression)
            && a != b
        {
            return Err(Error::new(
                code::DATATYPE_MISMATCH,
                format!("column \"{name}\" has a compression method conflict"),
            )
            .detail(format!(
                "{} versus {}",
                super::table::compression_name(c.compression),
                super::table::compression_name(local.compression)
            )));
        }
        if c.generated.is_some() {
            if local.generated.is_some() && local.virtual_gen != c.virtual_gen {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!("column \"{name}\" inherits from generated column of different kind"),
                )
                .detail(kind_detail(c, &local)));
            }
            if local.default.is_some() {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "column \"{name}\" inherits from generated column but specifies default"
                    ),
                ));
            }
            if local.identity.is_some() {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "column \"{name}\" inherits from generated column but specifies identity"
                    ),
                ));
            }
        } else if local.generated.is_some() {
            return Err(Error::new(
                code::INVALID_COLUMN_DEFINITION,
                format!("child column \"{name}\" specifies generation expression"),
            )
            .hint("A child table column cannot be generated unless its parent column is."));
        }
        let c = &mut t.columns[e];
        c.not_null |= local.not_null;
        // (DEFAULT NULL too, which is none.)
        let says = cd.raw_default.is_some()
            || cd.constraints.iter().any(|k| {
                matches!(crate::sql::binder::ast::inner(k), Some(pg_query::NodeEnum::Constraint(k)) if k.contype == pb::ConstrType::ConstrDefault as i32)
            });
        if local.default.is_some() || says {
            c.default = local.default;
            c.def_oid = 0;
            inh.conflict_default[e] = false;
        }
        if local.generated.is_some() {
            c.generated = local.generated;
            c.def_oid = 0;
            c.virtual_gen = local.virtual_gen;
            inh.conflict_generated[e] = false;
        }
        if local.identity.is_some() {
            c.identity = local.identity;
        }
        if local.seq.is_some() {
            c.seq = local.seq;
        }
        if local.collation.is_some() {
            c.collation = local.collation;
        }
        if c.compression.is_none() {
            c.compression = local.compression;
        }
        c.islocal = true;
        Ok(())
    }

    /// After the local columns: inherited columns whose parents disagree must be resolved.
    pub(super) fn check_inherited(&self, t: &Table, inh: &Inherited) -> Result<()> {
        for i in 0..inh.ncols {
            if inh.conflict_generated[i] {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "column \"{}\" inherits conflicting generation expressions",
                        t.columns[i].name
                    ),
                )
                .hint("To resolve the conflict, specify a generation expression explicitly."));
            }
            if inh.conflict_default[i] {
                return Err(Error::new(
                    code::INVALID_COLUMN_DEFINITION,
                    format!(
                        "column \"{}\" inherits conflicting default values",
                        t.columns[i].name
                    ),
                )
                .hint("To resolve the conflict, specify a default explicitly."));
            }
        }
        Ok(())
    }

    /// A column's declared type, as error details show it.
    fn column_type(&self, c: &Column) -> String {
        match c.domain.and_then(|d| self.cat.domains.get(&d)) {
            Some(d) => d.name.clone(),
            None => c.ty.display(),
        }
    }
}

fn collation_of(c: &Column) -> &str {
    c.collation.as_deref().unwrap_or("default")
}

impl Pending {
    /// Point a pending constraint at column `to` instead of `from`.
    pub(super) fn remap_column(&mut self, from: usize, to: usize) {
        let fix = |c: &mut usize| {
            if *c == from {
                *c = to;
            }
        };
        match self {
            Pending::NotNull { col, .. } => fix(col),
            Pending::Check { col, .. } => {
                if let Some(c) = col {
                    fix(c);
                }
            }
            Pending::Index { cols, include, .. } => {
                cols.iter_mut().chain(include.iter_mut()).for_each(fix)
            }
            Pending::Fk(f) => f.cols.iter_mut().for_each(fix),
            Pending::Exclusion(_) | Pending::Like { .. } => {}
        }
    }
}

/// "Parent column is VIRTUAL, child column is STORED."
pub(super) fn kind_detail(parent: &Column, child: &Column) -> String {
    let kind = |c: &Column| if c.virtual_gen { "VIRTUAL" } else { "STORED" };
    format!(
        "Parent column is {}, child column is {}.",
        kind(parent),
        kind(child)
    )
}

fn inherited(msg: String) -> Error {
    Error::new(code::INVALID_TABLE_DEFINITION, msg)
}

impl Ddl<'_, '_> {
    pub(super) fn child_tables(&self, oid: u32) -> Vec<Table> {
        self.cat
            .children(oid)
            .iter()
            .filter_map(|c| self.cat.table(*c))
            .map(|t| (**t).clone())
            .collect()
    }

    /// Checks before an ALTER TABLE subcommand runs on the named table: inherited columns and
    /// constraints belong to the parent, and ONLY can't leave the children inconsistent.
    /// Whether a partitioned table's key uses a column (directly or in an expression).
    pub(super) fn partkey_uses(&self, t: &Table, col: usize) -> bool {
        let Some(key) = &t.partkey else { return false };
        key.cols.iter().any(|k| match (k.col, &k.expr) {
            (Some(i), _) => i == col,
            (_, Some(e)) => {
                let ta = Arc::new(t.clone());
                self.binder()
                    .bind_def_at(crate::sql::binder::place::Place::Key(&ta), e)
                    .is_ok_and(|x| x.columns().contains(&col))
            }
            _ => false,
        })
    }

    /// The relation whose partition key uses column `col` of `t` — `t`, or (recursing) a
    /// partitioned descendant's of the same name.
    fn partkey_user(&self, t: &Table, col: &str, recurse: bool) -> Option<String> {
        if let Some(i) = t.column_index(col)
            && self.partkey_uses(t, i)
        {
            return Some(t.name.clone());
        }
        if !recurse {
            return None;
        }
        self.cat.inheritors(t.oid).into_iter().skip(1).find_map(|o| {
            let c = self.cat.tables.get(&o)?;
            let i = c.column_index(col)?;
            (c.partkey.is_some() && self.partkey_uses(c, i)).then(|| c.name.clone())
        })
    }

    pub(super) fn inh_precheck(
        &self,
        t: &Table,
        cmd: &pb::AlterTableCmd,
        recurse: bool,
    ) -> Result<()> {
        use pb::AlterTableType as A;
        let has_children = !self.cat.children(t.oid).is_empty();
        let col = t.column_index(&cmd.name).map(|i| &t.columns[i]);
        match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
            A::AtAddColumn => {
                let Some(pg_query::NodeEnum::ColumnDef(cd)) =
                    cmd.def.as_deref().and_then(crate::sql::binder::ast::inner)
                else {
                    return Ok(());
                };
                if t.partbound.is_some() {
                    return Err(Error::new(
                        code::WRONG_OBJECT_TYPE,
                        "cannot add column to a partition",
                    ));
                }
                if has_children && t.column_index(&cd.colname).is_none() {
                    if !recurse {
                        return Err(inherited("column must be added to child tables too".into()));
                    }
                    let identity = cd.constraints.iter().any(|c| matches!(crate::sql::binder::ast::inner(c), Some(pg_query::NodeEnum::Constraint(k)) if k.contype == pb::ConstrType::ConstrIdentity as i32));
                    // (A partitioned table's partitions share its identity column.)
                    if identity && t.partkey.is_none() {
                        return Err(inherited(
                            "cannot recursively add identity column to table that has child tables"
                                .into(),
                        ));
                    }
                }
            }
            A::AtAddIdentity | A::AtSetIdentity | A::AtDropIdentity
                if t.partkey.is_some() && !recurse =>
            {
                return Err(Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    match A::try_from(cmd.subtype) {
                        Ok(A::AtAddIdentity) => {
                            "cannot add identity to a column of only the partitioned table"
                        }
                        Ok(A::AtDropIdentity) => {
                            "cannot drop identity from a column of only the partitioned table"
                        }
                        _ => "cannot change identity column of only the partitioned table",
                    },
                )
                .hint("Do not specify the ONLY keyword."));
            }
            A::AtDropExpression => {
                if !recurse && has_children {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "ALTER TABLE / DROP EXPRESSION must be applied to child tables too",
                    ));
                }
                if col.is_some_and(|c| c.inhcount > 0) {
                    return Err(inherited(
                        "cannot drop generation expression from inherited column".into(),
                    ));
                }
            }
            A::AtDropColumn => {
                if !recurse && has_children && t.partkey.is_some() && col.is_some() {
                    return Err(Error::new(
                        code::INVALID_TABLE_DEFINITION,
                        "cannot drop column from only the partitioned table when partitions exist",
                    )
                    .hint("Do not specify the ONLY keyword."));
                }
                if col.is_some_and(|c| c.inhcount > 0) {
                    return Err(inherited(format!(
                        "cannot drop inherited column \"{}\"",
                        cmd.name
                    )));
                }
                if let Some(name) = self.partkey_user(t, &cmd.name, recurse) {
                    return Err(inherited(format!(
                        "cannot drop column \"{}\" because it is part of the partition key of relation \"{name}\"",
                        cmd.name
                    )));
                }
            }
            A::AtAlterColumnType => {
                let loc = match cmd.def.as_deref().and_then(crate::sql::binder::ast::inner) {
                    Some(pg_query::NodeEnum::ColumnDef(cd)) => cd.location,
                    _ => -1,
                };
                if col.is_some_and(|c| c.inhcount > 0) {
                    return Err(crate::sql::binder::ast::with_pos(
                        inherited(format!("cannot alter inherited column \"{}\"", cmd.name)),
                        loc,
                    ));
                }
                if let Some(name) = self.partkey_user(t, &cmd.name, recurse) {
                    return Err(crate::sql::binder::ast::with_pos(
                        inherited(format!(
                            "cannot alter column \"{}\" because it is part of the partition key of relation \"{name}\"",
                            cmd.name
                        )),
                        loc,
                    ));
                }
                if col.is_some() && has_children && !recurse {
                    return Err(inherited(format!(
                        "type of inherited column \"{}\" must be changed in child tables too",
                        cmd.name
                    )));
                }
                // A child may inherit the column from outside this hierarchy too.
                if col.is_some() && has_children && recurse {
                    let all = self.cat.inheritors(t.oid);
                    for c in all.iter().skip(1) {
                        let Some(ct) = self.cat.tables.get(c) else { continue };
                        let numparents = ct.inherits.iter().filter(|p| all.contains(p)).count();
                        if let Some(j) = ct.column_index(&cmd.name)
                            && ct.columns[j].inhcount as usize > numparents
                        {
                            return Err(inherited(format!(
                                "cannot alter inherited column \"{}\" of relation \"{}\"",
                                cmd.name, ct.name
                            )));
                        }
                    }
                }
            }
            A::AtDropNotNull => {
                // ATExecDropNotNull refuses an identity column first.
                if col.is_some_and(|c| c.identity.is_some()) {
                    return Err(Error::new(
                        code::SYNTAX_ERROR,
                        format!(
                            "column \"{}\" of relation \"{}\" is an identity column",
                            cmd.name, t.name
                        ),
                    ));
                }
                // A partition's column stays NOT NULL while its parent's is.
                if let Some(c) = col
                    && c.not_null
                    && c.identity.is_none()
                    && t.partbound.is_some()
                    && let Some(p) = t.inherits.first().and_then(|p| self.cat.tables.get(p))
                    && p.column_index(&cmd.name)
                        .is_some_and(|j| p.columns[j].not_null)
                {
                    return Err(inherited(format!(
                        "column \"{}\" is marked NOT NULL in parent table",
                        cmd.name
                    )));
                }
                if let Some(i) = t.column_index(&cmd.name)
                    && let Some(c) = t.constraints.iter().find(
                        |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i),
                    )
                    && c.inhcount > 0
                {
                    return Err(inherited(format!(
                        "cannot drop inherited constraint \"{}\" of relation \"{}\"",
                        c.name, t.name
                    )));
                }
            }
            // ATExecSetNotNull: a partitioned table's new not-null needs its partitions'.
            A::AtSetNotNull
                if !recurse
                    && has_children
                    && t.partkey.is_some()
                    && t.column_index(&cmd.name).is_some_and(|i| {
                        !t.constraints.iter().any(
                            |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i),
                        )
                    }) =>
            {
                return Err(Error::new(
                    code::INVALID_TABLE_DEFINITION,
                    "constraint must be added to child tables too",
                )
                .hint("Do not specify the ONLY keyword."));
            }
            A::AtAlterConstraint if t.partkey.is_some() && !recurse => {
                return Err(inherited("constraint must be altered in child tables too".into()).hint("Do not specify the ONLY keyword."));
            }
            // QueueCheckConstraintValidation, QueueNNConstraintValidation (SET NOT NULL's too, for one of the table's own).
            A::AtValidateConstraint | A::AtSetNotNull
                if !recurse
                    && has_children
                    && t.constraints.iter().any(|k| {
                        !k.validated
                            && k.enforced
                            && match k.kind {
                                ConstraintKind::Check { no_inherit, .. } => !no_inherit && k.name == cmd.name,
                                ConstraintKind::NotNull { column } => {
                                    !k.no_inherit
                                        && if cmd.subtype == A::AtSetNotNull as i32 {
                                            k.islocal && t.columns[column].name == cmd.name
                                        } else {
                                            k.name == cmd.name
                                        }
                                }
                                _ => false,
                            }
                    }) =>
            {
                return Err(inherited("constraint must be validated on child tables too".into()));
            }
            A::AtAddConstraint => {
                let Some(pg_query::NodeEnum::Constraint(c)) =
                    cmd.def.as_deref().and_then(crate::sql::binder::ast::inner)
                else {
                    return Ok(());
                };
                // (ATAddCheckNNConstraint. A not-null one that is there already is only adjusted.)
                let new_not_null = || {
                    crate::sql::binder::ast::names(&c.keys).first().and_then(|n| t.column_index(n)).is_some_and(|i| {
                        !t.constraints.iter().any(|k| matches!(k.kind, ConstraintKind::NotNull { column } if column == i))
                    })
                };
                // (Its name is looked at first: one in use is refused, or merged into, for what it is.)
                let named = !c.conname.is_empty() && t.constraints.iter().any(|k| k.name == c.conname);
                if !c.is_no_inherit
                    && has_children
                    && !recurse
                    && !named
                    && (c.contype == pb::ConstrType::ConstrCheck as i32
                        || c.contype == pb::ConstrType::ConstrNotnull as i32 && new_not_null())
                {
                    return Err(inherited(
                        "constraint must be added to child tables too".into(),
                    ));
                }
            }
            A::AtDropConstraint => {
                if let Some(c) = t.constraints.iter().find(|c| c.name == cmd.name)
                    && c.inhcount > 0
                {
                    return Err(inherited(format!(
                        "cannot drop inherited constraint \"{}\" of relation \"{}\"",
                        c.name, t.name
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether partition `oid` is pending detach (find_inheritance_children leaves it out).
    pub(super) fn pending_detach(&self, oid: u32) -> bool {
        self.cat.tables.get(&oid).is_some_and(|t| t.detach_pending && t.partbound.is_some())
    }

    /// Whether `oid`, or one of its ancestors below `top`, is a partition pending detach.
    fn below_pending_detach(&self, oid: u32, top: u32) -> bool {
        let mut cur = oid;
        while cur != top {
            if self.pending_detach(cur) {
                return true;
            }
            match self.cat.tables.get(&cur).and_then(|t| t.inherits.first().copied()) {
                Some(p) => cur = p,
                None => return false,
            }
        }
        false
    }

    /// After a subcommand ran on the named table (`before` → `t`): carry it to the children.
    pub(super) fn inh_recurse(
        &mut self,
        before: &Table,
        t: &Table,
        cmd: &pb::AlterTableCmd,
        recurse: bool,
    ) -> Result<()> {
        use pb::AlterTableType as A;
        if self.cat.children(t.oid).is_empty() {
            return Ok(());
        }
        let cascade = cmd.behavior == pb::DropBehavior::DropCascade as i32;
        match A::try_from(cmd.subtype).unwrap_or(A::Undefined) {
            A::AtAddColumn if recurse && t.columns.len() > before.columns.len() => {
                self.add_column_children(t, cmd)?;
                // (transformAlterTableStmt makes its CHECK and NOT NULL constraints subcommands of their own, which
                // recurse as any: to a child's own column of the name too, whose rows are read for them.)
                self.new_constraints_to_children(before, t, cmd)?;
                // A partitioned table's new column with a foreign key: `apply_pending` made the key before the partitions had
                // the column, which it needs there.
                for c in t.constraints.iter().filter(|c| c.parent == 0 && !before.constraints.iter().any(|b| b.oid == c.oid)) {
                    if t.partkey.is_none() || !matches!(c.kind, ConstraintKind::ForeignKey { .. }) {
                        continue;
                    }
                    for p in self.cat.partitions(t.oid) {
                        let Some(mut part) = self.cat.tables.get(&p).map(|p| (**p).clone()) else {
                            continue;
                        };
                        self.clone_fk(t, c, &mut part, true)?;
                        self.cat.put_table(part);
                    }
                }
            }
            // (ALTER COLUMN SET / RESET ( options ) and SET COMPRESSION never recurse.)
            A::AtAlterColumnType
            | A::AtColumnDefault
            | A::AtSetStatistics
            | A::AtSetStorage
            | A::AtSetExpression
            | A::AtDropExpression
                if recurse =>
            {
                // (find_all_inheritors leaves out a partition pending detach, and what is below it.)
                for oid in self.cat.inheritors(t.oid).into_iter().skip(1) {
                    let Some(child) = self.cat.table(oid).cloned() else {
                        continue;
                    };
                    if child.column_index(&cmd.name).is_none() || self.below_pending_detach(oid, t.oid) {
                        continue;
                    }
                    let child = self.mine(&child)?;
                    let child = self.alter_cmd(child, cmd)?;
                    self.cat.put_table(child.into_table());
                }
            }
            A::AtSetNotNull if recurse => {
                let Some(i) = t.column_index(&cmd.name) else {
                    return Ok(());
                };
                let name = t
                    .constraints
                    .iter()
                    .find(|c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i))
                    .map(|c| c.name.clone());
                let had = before.constraints.iter().find(|c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i));
                if let Some(c) = had {
                    // The children have it already: SET NOT NULL validates their copies, if it did the table's.
                    if !c.validated && c.islocal {
                        self.validate_not_null_children(t.oid, &cmd.name)?;
                    }
                } else if let Some(name) = name {
                    self.not_null_children(t.oid, &cmd.name, &name)?;
                }
            }
            A::AtDropNotNull => {
                let Some(i) = before.column_index(&cmd.name) else {
                    return Ok(());
                };
                if let Some(c) = before
                    .constraints
                    .iter()
                    .find(|c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i))
                    && !c.no_inherit
                    && !t.constraints.iter().any(|x| x.oid == c.oid)
                {
                    self.drop_constraint_children(t.oid, &c.name, Some(&cmd.name), recurse, cascade)?;
                }
            }
            // (Without recursing: a primary key's NOT NULL, which the children have. Any other constraint was refused.)
            A::AtAddConstraint => self.new_constraints_to_children(before, t, cmd)?,
            A::AtDropConstraint => {
                // (A NO INHERIT one has no copies to drop.)
                if let Some(c) = before.constraints.iter().find(|c| c.name == cmd.name)
                    && matches!(
                        c.kind,
                        ConstraintKind::Check {
                            no_inherit: false,
                            ..
                        } | ConstraintKind::NotNull { .. }
                    )
                    && !c.no_inherit
                {
                    let col = match c.kind {
                        ConstraintKind::NotNull { column } => Some(before.columns[column].name.clone()),
                        _ => None,
                    };
                    self.drop_constraint_children(t.oid, &cmd.name, col.as_deref(), recurse, cascade)?;
                }
            }
            // QueueCheckConstraintValidation: the children's copies are validated too.
            A::AtValidateConstraint if recurse => {
                let was_valid = before
                    .constraints
                    .iter()
                    .find(|c| c.name == cmd.name)
                    .is_none_or(|c| {
                        c.validated
                            || !matches!(
                                c.kind,
                                ConstraintKind::Check {
                                    no_inherit: false,
                                    ..
                                } | ConstraintKind::NotNull { .. }
                            )
                            || c.no_inherit
                    });
                if was_valid {
                    return Ok(());
                }
                for oid in self.cat.inheritors(t.oid).into_iter().skip(1) {
                    let Some(child) = self.cat.table(oid).map(|c| (**c).clone()) else {
                        continue;
                    };
                    if child.constraints.iter().any(|c| c.name == cmd.name) {
                        // (QueueCheckConstraintValidation asks nobody: only the rows are read.)
                        let child = self.alter_cmd_unasked(child, cmd)?;
                        self.cat.put_table(child);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The CHECK and NOT NULL constraints `t` has beyond those of `before`, which `cmd` made, go to its children.
    fn new_constraints_to_children(&mut self, before: &Table, t: &Table, cmd: &pb::AlterTableCmd) -> Result<()> {
        use pg_query::NodeEnum as N;
        let added: Vec<&Constraint> = t.constraints.iter().filter(|c| !before.constraints.iter().any(|b| b.oid == c.oid)).collect();
        // Its CHECKs as written, in their order.
        let check = |n: &pb::Node| match crate::sql::binder::ast::inner(n) {
            Some(N::Constraint(c)) if c.contype == pb::ConstrType::ConstrCheck as i32 => c.raw_expr.clone(),
            _ => None,
        };
        let mut written: std::collections::VecDeque<Box<pb::Node>> = match cmd.def.as_deref().and_then(crate::sql::binder::ast::inner) {
            Some(N::ColumnDef(cd)) => cd.constraints.iter().filter_map(check).collect(),
            _ => cmd.def.as_deref().and_then(check).into_iter().collect(),
        };
        if written.len() != added.iter().filter(|c| matches!(c.kind, ConstraintKind::Check { .. })).count() {
            written.clear();
        }
        for c in added {
            let written = if matches!(c.kind, ConstraintKind::Check { .. }) { written.pop_front() } else { None };
            match c.kind {
                ConstraintKind::Check { no_inherit: false, .. } => self.check_children(t.oid, c, written.as_deref())?,
                // (A partitioned table's new identity column has brought its own to the partitions.)
                ConstraintKind::NotNull { column }
                    if !c.no_inherit && (column < before.columns.len() || t.columns[column].identity.is_none()) =>
                {
                    let col = t.columns[column].name.clone();
                    self.not_null_children_valid(t.oid, &col, &c.name, c.validated, true)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// ADD COLUMN on a parent: each child gets the column (or merges its own of the name), without its CHECK and NOT NULL
    /// constraints (`new_constraints_to_children`).
    fn add_column_children(
        &mut self,
        parent: &Table,
        cmd: &pb::AlterTableCmd,
    ) -> Result<()> {
        let Some(pg_query::NodeEnum::ColumnDef(cd)) =
            cmd.def.as_deref().and_then(crate::sql::binder::ast::inner)
        else {
            return Ok(());
        };
        let pcol = parent.columns.last().expect("added column").clone();
        let column = parent.columns.len() - 1;
        let not_null = (parent.constraints.iter())
            .find(|c| matches!(c.kind, ConstraintKind::NotNull { column: i } if i == column))
            .map(|c| c.name.clone());
        // Children don't get the parent's indexes or foreign keys.
        let mut ccmd = cmd.clone();
        let mut ccd = (**cd).clone();
        // (A partitioned table's partitions share its identity column and sequence.)
        let partitioned = parent.partkey.is_some();
        ccd.constraints.retain(|c| {
            use pb::ConstrType as C;
            matches!(crate::sql::binder::ast::inner(c), Some(pg_query::NodeEnum::Constraint(k))
                if (matches!(C::try_from(k.contype), Ok(C::ConstrNull | C::ConstrDefault | C::ConstrGenerated))
                    || partitioned && C::try_from(k.contype) == Ok(C::ConstrIdentity))
                    && !k.is_no_inherit)
        });
        ccmd.def = Some(Box::new(pb::Node {
            node: Some(pg_query::NodeEnum::ColumnDef(Box::new(ccd))),
        }));
        // (find_inheritance_children leaves out a partition pending detach: the column is the
        // parent's alone, and the detach's last step fails, `partition::detach_attr_map`.)
        let child_oids: Vec<u32> = self.cat.children(parent.oid).iter().copied().filter(|c| !self.pending_detach(*c)).collect();
        for coid in child_oids {
            // (As it is now: a diamond's child may have got the column on the way.)
            let Some(child) = self.cat.table(coid).cloned() else {
                continue;
            };
            let mut child = self.mine(&child)?;
            if let Some(i) = child.column_index(&pcol.name) {
                if child.columns[i].ty != pcol.ty || child.columns[i].domain != pcol.domain {
                    return Err(Error::new(
                        code::DATATYPE_MISMATCH,
                        format!(
                            "child table \"{}\" has different type for column \"{}\"",
                            child.name, pcol.name
                        ),
                    ));
                }
                self.notice(format!(
                    "merging definition of column \"{}\" for child \"{}\"",
                    pcol.name, child.name
                ));
                child.columns[i].inhcount += 1;
                self.cat.put_table(child.into_table());
                continue;
            }
            let old = child.clone();
            let mut child = self.alter_cmd(child, &ccmd)?;
            let idx = child.columns.len() - 1;
            child.columns[idx].inhcount = 1;
            child.columns[idx].islocal = false;
            for c in child
                .constraints
                .iter_mut()
                .filter(|c| !old.constraints.iter().any(|b| b.oid == c.oid))
            {
                // (A shared identity column's NOT NULL, which comes with it.)
                if let Some(n) = &not_null {
                    c.name.clone_from(n);
                }
                c.inhcount = 1;
                c.islocal = false;
            }
            self.cat.put_table(Table::clone(&child));
            if !self.cat.children(child.oid).is_empty() {
                self.add_column_children(&child, &ccmd)?;
            }
        }
        Ok(())
    }

    /// SET NOT NULL on a parent: the children get the constraint (named as the parent's).
    pub(super) fn not_null_children(&mut self, parent: u32, col: &str, name: &str) -> Result<()> {
        self.not_null_children_valid(parent, col, name, true, false)
    }

    /// SET NOT NULL over an existing (perhaps NOT VALID) not-null: the children's copies
    /// are checked and become valid.
    fn validate_not_null_children(&mut self, parent: u32, col: &str) -> Result<()> {
        for mut child in self.child_tables(parent) {
            let Some(i) = child.column_index(col) else {
                continue;
            };
            let Some(k) = child.constraints.iter().position(
                |c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i),
            ) else {
                continue;
            };
            if !child.constraints[k].validated {
                self.check_not_null(&child, i)?;
                child.constraints[k].validated = true;
            }
            let oid = child.oid;
            self.cat.put_table(child);
            self.validate_not_null_children(oid, col)?;
        }
        Ok(())
    }

    /// `not_null_children`; `valid` false for a NOT VALID one (the children's rows aren't
    /// checked, and their new copies are NOT VALID too).
    pub(super) fn not_null_children_valid(
        &mut self,
        parent: u32,
        col: &str,
        name: &str,
        valid: bool,
        hint: bool,
    ) -> Result<()> {
        let kids: Vec<u32> = self.child_tables(parent).iter().map(|c| c.oid).collect();
        for oid in kids {
            // Fresh: an earlier child's recursion may have reached it (multiple inheritance).
            let Some(child) = self.cat.table(oid).cloned() else {
                continue;
            };
            let mut child = self.mine(&child)?;
            let Some(i) = child.column_index(col) else {
                continue;
            };
            let cname = child.name.clone();
            if let Some(c) = child
                .constraints
                .iter_mut()
                .find(|c| matches!(c.kind, ConstraintKind::NotNull { column } if column == i))
            {
                if c.no_inherit {
                    let e = Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, format!("cannot change NO INHERIT status of NOT NULL constraint \"{}\" on relation \"{cname}\"", c.name));
                    return Err(if hint {
                        e.hint("You might need to make the existing constraint inheritable using ALTER TABLE ... ALTER CONSTRAINT ... INHERIT.")
                    } else {
                        e
                    });
                }
                // (ADD CONSTRAINT's: AdjustNotNullInheritance. SET NOT NULL only counts it.)
                if hint && valid && !c.validated {
                    return Err(Error::new(
                        code::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        format!("incompatible NOT VALID constraint \"{}\" on relation \"{cname}\"", c.name),
                    )
                    .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
                }
                c.inhcount += 1;
                self.cat.put_table(child.into_table());
                continue;
            }
            if child.constraints.iter().any(|c| c.name == name) {
                return Err(Error::new(code::DUPLICATE_OBJECT, format!("constraint \"{name}\" for relation \"{cname}\" already exists")));
            }
            if valid {
                self.check_not_null(&child, i)?;
            }
            child.columns[i].not_null = true;
            let mut c = Constraint::new(
                self.cat.alloc_oid(),
                name.to_string(),
                ConstraintKind::NotNull { column: i },
                true,
            );
            c.inhcount = 1;
            c.islocal = false;
            c.validated = valid;
            child.constraints.push(c);
            let oid = child.oid;
            self.cat.put_table(child.into_table());
            self.not_null_children_valid(oid, col, name, valid, hint)?;
        }
        Ok(())
    }

    /// ADD CONSTRAINT ... CHECK on a parent: each child gets it (or merges its own).
    fn check_children(&mut self, parent: u32, con: &Constraint, written: Option<&pb::Node>) -> Result<()> {
        let ConstraintKind::Check { expr, .. } = &con.kind else {
            return Ok(());
        };
        let kids: Vec<u32> = self.child_tables(parent).iter().map(|c| c.oid).collect();
        for oid in kids {
            // Fresh: an earlier child's recursion may have reached it (multiple inheritance).
            let Some(child) = self.cat.table(oid).cloned() else {
                continue;
            };
            let mut child = self.mine(&child)?;
            // (Each child analyzes it as written: the parent's name isn't there.)
            if let Some(n) = written {
                self.bind_check_written(&child, n).map_err(|e| e.without_position())?;
            }
            let tc = Arc::new(Table::clone(&child));
            let partition = child.partbound.is_some();
            let same = child.constraints.iter().find(|c| c.name == con.name).is_some_and(|c| {
                matches!(&c.kind, ConstraintKind::Check { expr: e, .. } if e.same_as(expr))
            });
            if let Some(c) = child.constraints.iter_mut().find(|c| c.name == con.name) {
                match &c.kind {
                    ConstraintKind::Check { no_inherit, .. } if same => {
                        // (MergeWithExistingConstraint, for an inherited copy.)
                        let what = if *no_inherit {
                            Some("non-inherited")
                        } else if con.enforced && con.validated && c.enforced && !c.validated {
                            Some("NOT VALID")
                        } else if con.enforced && !c.enforced {
                            Some("NOT ENFORCED")
                        } else {
                            None
                        };
                        if let Some(what) = what {
                            return Err(Error::new(
                                code::INVALID_OBJECT_DEFINITION,
                                format!(
                                    "constraint \"{}\" conflicts with {what} constraint on relation \"{}\"",
                                    con.name, tc.name
                                ),
                            ));
                        }
                        self.notice(format!(
                            "merging constraint \"{}\" with inherited definition",
                            con.name
                        ));
                        c.inhcount += 1;
                        // A partition's constraint is inherited once and never local.
                        if partition {
                            c.inhcount = 1;
                            c.islocal = false;
                        }
                        self.cat.put_table(child.into_table());
                        continue;
                    }
                    _ => {
                        return Err(Error::new(
                            code::DUPLICATE_OBJECT,
                            format!(
                                "constraint \"{}\" for relation \"{}\" already exists",
                                con.name, tc.name
                            ),
                        ));
                    }
                }
            }
            if con.validated {
                let e = self.bind_check(&child, expr)?;
                self.validate_check(&child, &con.name, &e)?;
            }
            let mut c = Constraint::new(
                self.cat.alloc_oid(),
                con.name.clone(),
                con.kind.clone(),
                con.validated,
            );
            c.enforced = con.enforced;
            c.inhcount = 1;
            c.islocal = false;
            child.constraints.push(c);
            let oid = child.oid;
            self.cat.put_table(child.into_table());
            self.check_children(oid, con, written)?;
        }
        Ok(())
    }

    /// DROP CONSTRAINT (or DROP NOT NULL) on a parent, for the children's copies: those of its name, or column `not_null`'s,
    /// which may have another name there (dropconstraint_internal).
    fn drop_constraint_children(
        &mut self,
        parent: u32,
        name: &str,
        not_null: Option<&str>,
        recurse: bool,
        cascade: bool,
    ) -> Result<()> {
        let kids: Vec<u32> = self.child_tables(parent).iter().map(|c| c.oid).collect();
        for oid in kids {
            // Fresh: an earlier child's recursion may have reached it (multiple inheritance).
            let Some(mut child) = self.cat.table(oid).map(|c| (**c).clone()) else {
                continue;
            };
            let Some(i) = child
                .constraints
                .iter()
                .position(|c| {
                    c.inhcount > 0
                        && match (not_null, &c.kind) {
                            (Some(col), ConstraintKind::NotNull { column }) => child.columns[*column].name == col,
                            (Some(_), _) => false,
                            (None, _) => c.name == name,
                        }
                })
            else {
                continue;
            };
            if recurse && child.constraints[i].inhcount == 1 && !child.constraints[i].islocal {
                // (dropconstraint_internal checks a child it drops from, when recursing.)
                let mut child = self.mine(&child)?;
                if let ConstraintKind::NotNull { column } = child.constraints[i].kind {
                    child.columns[column].not_null = false;
                }
                let own = child.constraints[i].name.clone();
                let child = child.change(|t| self.drop_constraint(t, &own, false, cascade))?;
                let oid = child.oid;
                self.cat.put_table(child.into_table());
                self.drop_constraint_children(oid, &own, not_null, true, cascade)?;
                continue;
            }
            let c = &mut child.constraints[i];
            c.inhcount -= 1;
            if !recurse {
                c.islocal = true;
            }
            self.cat.put_table(child);
        }
        Ok(())
    }
}

impl Ddl<'_, '_> {
    /// ALTER TABLE ... INHERIT parent: the table must already have the parent's columns and
    /// inheritable constraints.
    pub(super) fn add_inherit(&mut self, mut t: Table, parent: &Table) -> Result<Table> {
        self.require_owner(parent.owner, "table", &parent.name)?;
        if t.of_type != 0 {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                "cannot change inheritance of typed table",
            ));
        }
        if parent.temporary && !t.temporary {
            return Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("cannot inherit from temporary relation \"{}\"", parent.name),
            ));
        }
        if self.ctx.sess.others_temp(&self.cat, parent.schema) {
            return Err(Error::new(code::WRONG_OBJECT_TYPE, "cannot inherit from temporary relation of another session"));
        }
        if t.inherits.contains(&parent.oid) {
            return Err(Error::new(
                code::DUPLICATE_TABLE,
                format!(
                    "relation \"{}\" would be inherited from more than once",
                    parent.name
                ),
            ));
        }
        if self.cat.inheritors(t.oid).contains(&parent.oid) {
            return Err(
                Error::new(code::DUPLICATE_TABLE, "circular inheritance not allowed").detail(
                    format!("\"{}\" is already a child of \"{}\".", parent.name, t.name),
                ),
            );
        }
        if t.partbound.is_none()
            && let Some(x) = self.transition_row_trigger(t.oid)
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!(
                    "trigger \"{x}\" prevents table \"{}\" from becoming an inheritance child",
                    t.name
                ),
            )
            .detail(
                "ROW triggers with transition tables are not supported in inheritance hierarchies.",
            ));
        }
        let mismatch = |msg: String| Error::new(code::DATATYPE_MISMATCH, msg);
        for (pi, pc) in parent.live_columns() {
            let Some(i) = t.column_index(&pc.name) else {
                return Err(mismatch(format!(
                    "child table is missing column \"{}\"",
                    pc.name
                )));
            };
            // Only an inheritable not-null must be matched.
            let inh_not_null = pc.not_null
                && !parent.constraints.iter().any(|k| {
                    k.no_inherit && matches!(k.kind, ConstraintKind::NotNull { column } if column == pi)
                });
            let c = &t.columns[i];
            if c.ty != pc.ty || c.domain != pc.domain {
                return Err(mismatch(format!(
                    "child table \"{}\" has different type for column \"{}\"",
                    t.name, pc.name
                )));
            }
            if collation_of(c) != collation_of(pc) {
                return Err(mismatch(format!(
                    "child table \"{}\" has different collation for column \"{}\"",
                    t.name, pc.name
                )));
            }
            if inh_not_null && !c.not_null {
                return Err(mismatch(format!(
                    "column \"{}\" in child table \"{}\" must be marked NOT NULL",
                    pc.name, t.name
                )));
            }
            if pc.generated.is_some() && c.generated.is_none() {
                return Err(mismatch(format!(
                    "column \"{}\" in child table must be a generated column",
                    pc.name
                )));
            }
            if pc.generated.is_none() && c.generated.is_some() {
                return Err(mismatch(format!(
                    "column \"{}\" in child table must not be a generated column",
                    pc.name
                )));
            }
            if pc.generated.is_some() && pc.virtual_gen != c.virtual_gen {
                return Err(mismatch(format!(
                    "column \"{}\" inherits from generated column of different kind",
                    pc.name
                ))
                .detail(kind_detail(pc, c)));
            }
        }
        // MergeConstraintsIntoExisting: each of the parent's inheritable check and not-null
        // constraints (in name order) must have a compatible counterpart, whose inheritance
        // count goes up (a partition's isn't its own any more).
        let mut pcons: Vec<&Constraint> = (parent.constraints.iter())
            .filter(|c| match &c.kind {
                ConstraintKind::Check { no_inherit, .. } => !no_inherit,
                ConstraintKind::NotNull { .. } => !c.no_inherit,
                _ => false,
            })
            .collect();
        pcons.sort_by(|a, b| a.name.cmp(&b.name));
        let conflict = |what: &str, name: &str, t: &Table| {
            Error::new(
                code::INVALID_OBJECT_DEFINITION,
                format!(
                    "constraint \"{name}\" conflicts with {what} constraint on child table \"{}\"",
                    t.name
                ),
            )
        };
        let mut matched: Vec<usize> = Vec::new();
        for pc in pcons {
            let found = match &pc.kind {
                ConstraintKind::Check { .. } => t.constraints.iter().position(|c| {
                    matches!(c.kind, ConstraintKind::Check { .. }) && c.name == pc.name
                }),
                ConstraintKind::NotNull { column } => {
                    let i = t.column_index(&parent.columns[*column].name);
                    t.constraints.iter().position(|c| {
                        matches!(c.kind, ConstraintKind::NotNull { column } if Some(column) == i)
                    })
                }
                _ => None,
            };
            let Some(k) = found else {
                return Err(match &pc.kind {
                    ConstraintKind::NotNull { column } => mismatch(format!(
                        "column \"{}\" in child table \"{}\" must be marked NOT NULL",
                        parent.columns[*column].name, t.name
                    )),
                    _ => mismatch(format!("child table is missing constraint \"{}\"", pc.name)),
                });
            };
            let c = &t.constraints[k];
            let c_no_inherit = match &c.kind {
                ConstraintKind::Check { no_inherit, .. } => *no_inherit,
                _ => c.no_inherit,
            };
            if let (ConstraintKind::Check { expr, .. }, ConstraintKind::Check { expr: e, .. }) =
                (&pc.kind, &c.kind)
                && !self.prints_same((&Arc::new(parent.clone()), expr), (&Arc::new(t.clone()), e))?
            {
                return Err(mismatch(format!(
                    "child table \"{}\" has different definition for check constraint \"{}\"",
                    t.name, pc.name
                )));
            }
            if c_no_inherit {
                return Err(conflict("non-inherited", &c.name, &t));
            }
            if pc.validated && c.enforced && !c.validated {
                return Err(conflict("NOT VALID", &c.name, &t));
            }
            if pc.enforced && !c.enforced {
                return Err(conflict("NOT ENFORCED", &c.name, &t));
            }
            matched.push(k);
        }
        // Everything matches: the columns and constraints now come from the parent too.
        for (_, pc) in parent.live_columns() {
            let i = t.column_index(&pc.name).expect("checked");
            t.columns[i].inhcount += 1;
            // (A partition's columns are never its own: MergeAttributesIntoExisting.)
            if parent.partkey.is_some() {
                t.columns[i].islocal = false;
            }
        }
        for k in matched {
            let c = &mut t.constraints[k];
            c.inhcount += 1;
            if parent.partkey.is_some() {
                c.islocal = false;
            }
        }
        t.inherits.push(parent.oid);
        Ok(t)
    }

    /// ALTER TABLE ... NO INHERIT parent: what came only from the parent becomes the table's own.
    pub(super) fn drop_inherit(&mut self, mut t: Table, parent: &Table) -> Result<Table> {
        if !t.inherits.contains(&parent.oid) {
            return Err(Error::new(
                code::UNDEFINED_TABLE,
                match parent.partkey {
                    Some(_) => format!("relation \"{}\" is not a partition of relation \"{}\"", t.name, parent.name),
                    None => format!("relation \"{}\" is not a parent of relation \"{}\"", parent.name, t.name),
                },
            ));
        }
        for (_, pc) in parent.live_columns() {
            if let Some(i) = t.column_index(&pc.name) {
                let c = &mut t.columns[i];
                c.inhcount = c.inhcount.saturating_sub(1);
                if c.inhcount == 0 {
                    c.islocal = true;
                }
            }
        }
        for pc in &parent.constraints {
            let found = match &pc.kind {
                ConstraintKind::Check {
                    no_inherit: false, ..
                } => t
                    .constraints
                    .iter_mut()
                    .find(|c| c.name == pc.name && c.inhcount > 0),
                ConstraintKind::NotNull { column } => {
                    match t.column_index(&parent.columns[*column].name) {
                        Some(i) => t.constraints.iter_mut().find(|c| {
                            matches!(c.kind, ConstraintKind::NotNull { column } if column == i)
                                && c.inhcount > 0
                        }),
                        None => None,
                    }
                }
                _ => None,
            };
            if let Some(c) = found {
                c.inhcount -= 1;
                if c.inhcount == 0 {
                    c.islocal = true;
                }
            }
        }
        t.inherits.retain(|p| *p != parent.oid);
        Ok(t)
    }
}
