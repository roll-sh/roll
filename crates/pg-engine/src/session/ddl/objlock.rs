//! What a DDL command locks but relations (those: `Ddl::open_locked`), as PostgreSQL 18.6 does.
//!
//! - The object it names (get_object_address's LockDatabaseObject), before anything else: held by
//!   another transaction it is waited for, then looked up again by its name (`lock_named`).
//! - The catalog rows it changes (heap_update's and heap_delete's tuple lock), as it stores them
//!   (`lock_rows`): a row another transaction is changing is waited for, and if that committed the
//!   command fails, "tuple concurrently updated". So nobody else's change can be in the row under the
//!   lock, and the merge of two transactions' catalogs (`txn::catmerge`) has none to decide.
//! - The unique keys of the rows it makes (`reserve_keys`, and `reserve_names` for relations, schemas and
//!   types): another transaction that made one first is waited for, and once it has committed the key is
//!   taken, 23505.

use super::Ddl;
use crate::catalog::depend::*;
use crate::catalog::rows;
use crate::error::{Error, Result, code};
use crate::sql::binder::ast::{inner, names};
use crate::txn::locks::{LockMode, RowLockMode};
use pg_query::NodeEnum as N;
use pg_query::protobuf as pb;
use pb::ObjectType as O;

/// Kinds whose ALTER ... OWNER TO, RENAME TO and SET SCHEMA go the generic way, through
/// get_object_address (alter.c's ExecRenameStmt, ExecAlterObjectSchemaStmt and ExecAlterOwnerStmt);
/// the others' own functions lock nothing but the row.
fn generic(kind: O) -> bool {
    matches!(
        kind,
        O::ObjectAggregate
            | O::ObjectCollation
            | O::ObjectConversion
            | O::ObjectFunction
            | O::ObjectLanguage
            | O::ObjectOperator
            | O::ObjectOpclass
            | O::ObjectOpfamily
            | O::ObjectProcedure
            | O::ObjectRoutine
            | O::ObjectStatisticExt
            | O::ObjectTablespace
            | O::ObjectTsconfiguration
            | O::ObjectTsdictionary
            | O::ObjectTsparser
            | O::ObjectTstemplate
    )
}

/// The objects `node` names and the mode 18.6 locks them in, relations aside.
fn named(node: &N) -> Option<(O, LockMode, Vec<&pb::Node>)> {
    let kind = |k: i32| O::try_from(k).unwrap_or(O::ObjectTable);
    fn one(o: &Option<Box<pb::Node>>) -> Vec<&pb::Node> {
        o.as_deref().into_iter().collect()
    }
    Some(match node {
        N::CommentStmt(s) => (kind(s.objtype), LockMode::ShareUpdateExclusive, one(&s.object)),
        N::DropStmt(s) => (kind(s.remove_type), LockMode::AccessExclusive, s.objects.iter().collect()),
        N::AlterOwnerStmt(s) if generic(kind(s.object_type)) => (kind(s.object_type), LockMode::AccessExclusive, one(&s.object)),
        N::AlterObjectSchemaStmt(s) if generic(kind(s.object_type)) => (kind(s.object_type), LockMode::AccessExclusive, one(&s.object)),
        N::RenameStmt(s)
            if generic(kind(s.rename_type))
                || matches!(kind(s.rename_type), O::ObjectEventTrigger | O::ObjectFdw | O::ObjectForeignServer | O::ObjectPublication | O::ObjectSubscription) =>
        {
            (kind(s.rename_type), LockMode::AccessExclusive, one(&s.object))
        }
        N::AlterExtensionContentsStmt(s) if !matches!(kind(s.objtype), O::ObjectTable | O::ObjectView | O::ObjectMatview | O::ObjectSequence | O::ObjectForeignTable) => {
            (kind(s.objtype), LockMode::ShareUpdateExclusive, one(&s.object))
        }
        N::GrantStmt(s) if s.targtype == pb::GrantTargetType::AclTargetObject as i32 => (kind(s.objtype), LockMode::AccessShare, s.objects.iter().collect()),
        _ => return None,
    })
}

fn column(n: &pb::Node) -> Option<&pb::ColumnDef> {
    match inner(n) {
        Some(N::ColumnDef(c)) => Some(c),
        _ => None,
    }
}

impl Ddl<'_, '_> {
    /// Lock the objects `node` names, but relations and what is part of one. (One that isn't there is
    /// the command's to refuse, or to skip.)
    pub(super) fn lock_named(&mut self, node: &N) -> Result<()> {
        let Some((kind, mode, objects)) = named(node) else { return Ok(()) };
        for o in objects {
            let mut last = None;
            while let Some(found) = self.named_object(kind, o) {
                if last == Some(found) {
                    break;
                }
                if let Some((class, oid)) = last {
                    self.unlock_object(class, oid, mode);
                }
                self.lock_object(found.0, found.1, mode)?;
                last = Some(found);
                if !self.moved_on() {
                    break;
                }
                self.refresh_catalog()?;
            }
        }
        Ok(())
    }

    /// The object of `kind` that `obj` names (get_object_address's lookup): (class, oid). It asks for no rights but those the name
    /// takes: the lock comes first, so an object of somebody else's is locked too.
    pub(super) fn object_named(&mut self, kind: pb::ObjectType, obj: Option<&pb::Node>) -> Result<(u32, u32)> {
        let list = || match obj.and_then(inner) {
            Some(N::List(l)) => names(&l.items),
            Some(N::String(s)) => vec![s.sval.clone()],
            _ => Vec::new(),
        };
        let unsupported = || crate::error::unsupported("this kind of object here");
        Ok(match kind {
            O::ObjectTable | O::ObjectView | O::ObjectMatview | O::ObjectSequence | O::ObjectForeignTable => {
                let parts = list();
                let name = parts.last().cloned().unwrap_or_default();
                let schema = (parts.len() > 1).then(|| parts[parts.len() - 2].clone());
                let r = self
                    .cat
                    .lookup(schema.as_deref(), &name, self.search_path())?
                    .ok_or_else(|| crate::catalog::no_such_relation(schema.as_deref(), &name))?;
                (REL, r.oid())
            }
            O::ObjectSchema => {
                let n = list().pop().unwrap_or_default();
                (NAMESPACE, self.schema_named(&n)?)
            }
            O::ObjectType | O::ObjectDomain => {
                let names = match obj.and_then(inner) {
                    Some(N::TypeName(tn)) => &tn.names,
                    // (GRANT's.)
                    Some(N::List(l)) => &l.items,
                    _ => return Err(unsupported()),
                };
                (TYPE, self.type_oid(names)?)
            }
            O::ObjectFunction | O::ObjectProcedure | O::ObjectRoutine | O::ObjectAggregate => {
                let Some(N::ObjectWithArgs(owa)) = obj.and_then(inner) else {
                    return Err(unsupported());
                };
                match self.find_routine(owa, kind)? {
                    Some(f) => (PROC, f.oid),
                    None => return Err(self.no_routine(owa, kind)),
                }
            }
            O::ObjectOperator => {
                let Some(N::ObjectWithArgs(owa)) = obj.and_then(inner) else {
                    return Err(unsupported());
                };
                match self.operator_object(owa, false)? {
                    Some(o) => (OPERATOR, o.oid),
                    None => return Err(unsupported()),
                }
            }
            O::ObjectOpclass | O::ObjectOpfamily => {
                let (am, parts) = self.opc_object(&list())?;
                if kind == O::ObjectOpfamily {
                    (OPFAMILY, self.opfamily_named(&am, &parts)?.oid)
                } else {
                    (OPCLASS, self.opclass_named(&am, &parts)?.oid)
                }
            }
            O::ObjectCast => match obj {
                Some(n) => (CAST, self.cast_to_drop(n, false)?.ok_or_else(unsupported)?.address().1),
                None => return Err(unsupported()),
            },
            O::ObjectAccessMethod | O::ObjectLanguage | O::ObjectConversion | O::ObjectTransform => match obj {
                Some(n) => {
                    let (c, o, _) = self.misc_to_drop(kind, n, false)?.ok_or_else(unsupported)?.address();
                    (c, o)
                }
                None => return Err(unsupported()),
            },
            O::ObjectTsconfiguration | O::ObjectTsdictionary | O::ObjectTsparser | O::ObjectTstemplate => {
                let k = super::tsearch::ts_kind(kind).ok_or_else(unsupported)?;
                let oid = self.ts_object(k, &list(), false)?.ok_or_else(unsupported)?;
                (ts_class(k), oid)
            }
            O::ObjectExtension => {
                let n = list().pop().unwrap_or_default();
                (
                    EXTENSION,
                    self.extension_oid(&n)
                        .ok_or_else(|| Error::new(code::UNDEFINED_OBJECT, format!("extension \"{n}\" does not exist")))?,
                )
            }
            O::ObjectCollation => (crate::catalog::depend::COLLATION, self.collation_object(&list(), false)?.ok_or_else(unsupported)?.oid),
            O::ObjectStatisticExt => (crate::catalog::depend::STATEXT, self.statistics_object(&list(), false)?.ok_or_else(unsupported)?.oid),
            O::ObjectPublication => (crate::catalog::depend::PUBLICATION, self.publication_named(&list().pop().unwrap_or_default())?.oid),
            O::ObjectSubscription => (crate::catalog::depend::SUBSCRIPTION, self.subscription_named(&list().pop().unwrap_or_default())?.oid),
            O::ObjectFdw => (crate::catalog::depend::FDW, self.fdw_named(&list().pop().unwrap_or_default())?.oid),
            O::ObjectForeignServer => (crate::catalog::depend::SERVER, self.server_named(&list().pop().unwrap_or_default())?.oid),
            O::ObjectTablespace => (crate::catalog::shdepend::TABLESPACE, self.tablespace_named(&list().pop().unwrap_or_default())?),
            O::ObjectEventTrigger => {
                let n = list().pop().unwrap_or_default();
                (crate::catalog::depend::EVENT_TRIGGER, self.cat.event_triggers.values().find(|e| e.name == n).ok_or_else(unsupported)?.oid)
            }
            O::ObjectRole => {
                let n = list().pop().unwrap_or_default();
                (super::ROLE_CLASS, self.cat.role_by_name(&n).ok_or_else(unsupported)?.oid)
            }
            O::ObjectDatabase => {
                let n = list().pop().unwrap_or_default();
                (crate::catalog::shdepend::DATABASE, self.database_entry(&n).ok_or_else(unsupported)?.0)
            }
            _ => return Err(unsupported()),
        })
    }

    /// The composite types `node` names: the relation behind one it renames, gives away or drops, locked as
    /// that of a table is, for who may do that (asked before the wait, as there); and behind a new column's
    /// type, waited for while another transaction alters it (CheckAttributeType), not held.
    pub(super) fn lock_composites(&mut self, node: &N) -> Result<()> {
        let of_type = |k: i32| k == O::ObjectType as i32;
        let relid = |d: &Self, oid: u32| d.cat.composites.get(&oid).map(|c| c.relid);
        let mut named: Vec<(&pb::Node, bool)> = Vec::new();
        match node {
            N::RenameStmt(s) if of_type(s.rename_type) => named.extend(s.object.as_deref().map(|o| (o, true))),
            N::AlterOwnerStmt(s) if of_type(s.object_type) => named.extend(s.object.as_deref().map(|o| (o, true))),
            N::DropStmt(s) if of_type(s.remove_type) => named.extend(s.objects.iter().map(|o| (o, false))),
            _ => {}
        }
        let mut waited = false;
        for (o, change) in named {
            let Ok((_, oid)) = self.object_named(O::ObjectType, Some(o)) else { continue };
            let may = match inner(o) {
                Some(N::TypeName(tn)) if !change => matches!(self.type_to_drop(O::ObjectType, tn, false), Ok(Some(_))),
                _ => self.require_type_owner(oid).is_ok(),
            };
            if let Some(rel) = relid(self, oid).filter(|_| may) {
                self.note_lock_ok(rel, super::table::lockmode::ACCESS_EXCLUSIVE)?;
                waited = true;
            }
        }
        let columns: Vec<&pb::ColumnDef> = match node {
            N::CreateStmt(s) => s.table_elts.iter().filter_map(column).collect(),
            N::CompositeTypeStmt(s) => s.coldeflist.iter().filter_map(column).collect(),
            N::AlterTableStmt(s) => (s.cmds.iter())
                .filter_map(|c| match inner(c) {
                    Some(N::AlterTableCmd(c)) => c.def.as_deref().and_then(column),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut types = Vec::new();
        if !self.cat.composites.is_empty() {
            for tn in columns.iter().filter_map(|c| c.type_name.as_ref()) {
                if let Ok((ty, _)) = crate::sql::binder::resolve_type_name(&self.cat, self.search_path(), tn) {
                    self.composites_in(&ty, &mut types);
                }
            }
        }
        for rel in types {
            if self.note_lock_ok(rel, super::table::lockmode::ACCESS_SHARE)? {
                self.unlock_relation(rel, super::table::lockmode::ACCESS_SHARE);
            }
            waited = true;
        }
        if waited && self.moved_on() {
            self.refresh_catalog()?;
        }
        Ok(())
    }

    /// The relations of the composite types that a value of `ty` has inside.
    fn composites_in(&self, ty: &crate::types::DataType, out: &mut Vec<u32>) {
        use crate::types::DataType as T;
        match ty {
            T::Array(e) => self.composites_in(e, out),
            T::Range(r) | T::Multirange(r) => self.composites_in(&r.subtype, out),
            T::Row(r) => {
                if let Some(rel) = self.cat.composites.get(&r.oid).map(|c| c.relid)
                    && !out.contains(&rel)
                {
                    out.push(rel);
                    r.fields.iter().for_each(|(_, f)| self.composites_in(f, out));
                }
            }
            _ => {}
        }
    }

    /// The object (class, oid) of `kind` that `o` names, if it is of a kind that is locked and there.
    fn named_object(&mut self, kind: O, o: &pb::Node) -> Option<(u32, u32)> {
        match kind {
            O::ObjectTable
            | O::ObjectView
            | O::ObjectMatview
            | O::ObjectSequence
            | O::ObjectForeignTable
            | O::ObjectIndex
            | O::ObjectColumn
            | O::ObjectAttribute
            | O::ObjectRule
            | O::ObjectTrigger
            | O::ObjectPolicy
            | O::ObjectTabconstraint
            | O::ObjectDomconstraint => None,
            _ => self.object_named(kind, Some(o)).ok(),
        }
    }

    fn unlock_object(&self, class: u32, oid: u32, mode: LockMode) {
        let key = crate::txn::locks::object_key(self.object_database(class), class, oid, 0);
        self.ctx.txn.borrow_mut().unlock(&key, mode);
    }

    /// Lock the rows this command's changes update, as heap_update and heap_delete do (`rows`). One that
    /// another transaction changed since the command read it, waited for or committed just before:
    /// "tuple concurrently updated" (or deleted).
    pub(super) fn lock_rows(&mut self) -> Result<()> {
        if crate::txn::twophase::old_build() {
            return Ok(());
        }
        let mine = rows::updated(&self.synced, &self.cat);
        for &(class, oid) in &mine {
            if rows::shared(class) {
                // (In every database: `sharedlocks`. `sub` 1: the row, not the object.)
                let key = crate::txn::locks::object_key(0, class, oid, 1);
                self.ctx.sess.cluster.lock_shared(&mut self.ctx.txn.borrow_mut(), &key, LockMode::Exclusive)?;
            } else {
                self.ctx.txn.borrow_mut().lock_catalog_row(class, oid, RowLockMode::NoKeyUpdate, true)?;
            }
        }
        if mine.is_empty() || !self.moved_on() {
            return Ok(());
        }
        let now = self.ctx.catalog();
        let theirs = rows::updated(&self.synced, &now);
        if let Some(row) = mine.iter().find(|r| theirs.contains(r)) {
            // (A changed mapping deletes the configuration's pg_depend rows and makes them again; before that it makes its own.)
            if let (rows::TSCONFIG_MAP, Some(was), Some(now), mine) = (row.0, self.synced.ts_configs.get(&row.1), now.ts_configs.get(&row.1), self.cat.ts_configs.get(&row.1))
                && was.map != now.map
            {
                let has = |c: &crate::types::tsearch::config::TsConfigDef, t: usize| c.map.get(t).is_some_and(|d| !d.is_empty());
                let twice = (0..now.map.len()).find(|&t| !has(was, t) && has(now, t) && mine.is_some_and(|m| has(m, t)));
                return Err(twice.map_or_else(
                    || Error::new(code::INTERNAL_ERROR, "tuple concurrently deleted"),
                    |t| {
                        Error::new(code::UNIQUE_VIOLATION, "duplicate key value violates unique constraint \"pg_ts_config_map_index\"")
                            .detail(format!("Key (mapcfg, maptokentype, mapseqno)=({}, {t}, 1) already exists.", row.1))
                    },
                ));
            }
            // (A configuration given to the built-in superuser: the owner's row of pg_shdepend is gone.)
            let unowned = row.0 == rows::TSCONFIG_MAP
                && now.ts_configs.get(&row.1).is_some_and(|c| c.owner == crate::catalog::BOOTSTRAP_SUPERUSER_OID && self.synced.ts_configs.get(&row.1).is_some_and(|w| w.owner != c.owner));
            let what = if rows::there(&now, *row) && !unowned { "updated" } else { "deleted" };
            return Err(Error::new(code::INTERNAL_ERROR, format!("tuple concurrently {what}")));
        }
        Ok(())
    }

    /// The unique keys of the rows this command makes, or gives another key, each locked as PostgreSQL's
    /// index entry of the uncommitted row is, and not taken by what has committed since.
    pub(super) fn reserve_keys(&mut self) -> Result<()> {
        use crate::catalog::Catalog;
        /// (The index's oid and name; what of the key its error shows; whether it is the cluster's.)
        const PROC: (u32, &str, &str, bool) = (2691, "pg_proc_proname_args_nsp_index", "proname, proargtypes, pronamespace", false);
        const AMOP: (u32, &str, &str, bool) = (2653, "pg_amop_fam_strat_index", "amopfamily, amoplefttype, amoprighttype, amopstrategy", false);
        const AMPROC: (u32, &str, &str, bool) = (2655, "pg_amproc_fam_proc_index", "amprocfamily, amproclefttype, amprocrighttype, amprocnum", false);
        const EXTENSION: (u32, &str, &str, bool) = (3081, "pg_extension_name_index", "extname", false);
        const CONSTRAINT: (u32, &str, &str, bool) = (2665, "pg_constraint_conrelid_contypid_conname_index", "conrelid, contypid, conname", false);
        const DEFAULTS: (u32, &str, &str, bool) = (827, "pg_default_acl_role_nsp_obj_index", "defaclrole, defaclnamespace, defaclobjtype", false);
        const ROLE: (u32, &str, &str, bool) = (2676, "pg_authid_rolname_index", "rolname", true);
        const SETTING: (u32, &str, &str, bool) = (2965, "pg_db_role_setting_databaseid_rol_index", "setdatabase, setrole", true);
        const PARAMETER: (u32, &str, &str, bool) = (6246, "pg_parameter_acl_parname_index", "parname", true);
        type Key = (&'static (u32, &'static str, &'static str, bool), String);
        // Every key of `c` whose row isn't in `was` under it, with its row's oid (0: none).
        let new = |was: &Catalog, c: &Catalog| -> Vec<(Key, u32)> {
            let mut out: Vec<(Key, u32)> = Vec::new();
            let args = |f: &crate::catalog::Function| f.args.iter().map(|(_, t)| crate::catalog::system::type_oid(c, t).to_string()).collect::<Vec<_>>().join(" ");
            for (oid, a, b) in was.functions.changes(&c.functions) {
                let Some(f) = b else { continue };
                if a.is_none_or(|a| a.name != f.name || a.schema != f.schema || a.args.len() != f.args.len()) {
                    out.push(((&PROC, format!("{}, {}, {}", f.name, args(f), f.schema)), oid));
                }
            }
            // (Names that are a catalog's alone, or a schema's.)
            macro_rules! named {
                ($($map:ident $index:expr, $key:expr;)*) => {$(
                    for (oid, w, x) in rows::made_or_changed(&was.$map, &c.$map) {
                        let key = $key;
                        if w.is_none_or(|w| key(w) != key(x)) {
                            const I: &(u32, &str, &str, bool) = &$index;
                            out.push(((I, key(x)), oid));
                        }
                    }
                )*};
            }
            named! {
                publications (6111, "pg_publication_pubname_index", "pubname", false), |p: &std::sync::Arc<crate::catalog::pubsub::Publication>| p.name.clone();
                servers (549, "pg_foreign_server_name_index", "srvname", false), |p: &std::sync::Arc<crate::catalog::userobj::ForeignServer>| p.name.clone();
                fdws (548, "pg_foreign_data_wrapper_name_index", "fdwname", false), |p: &std::sync::Arc<crate::catalog::userobj::ForeignDataWrapper>| p.name.clone();
                user_mappings (175, "pg_user_mapping_user_server_index", "umuser, umserver", false), |p: &std::sync::Arc<crate::catalog::userobj::UserMapping>| format!("{}, {}", p.user, p.server);
                event_triggers (3467, "pg_event_trigger_evtname_index", "evtname", false), |p: &std::sync::Arc<crate::catalog::EventTrigger>| p.name.clone();
                statistics (3997, "pg_statistic_ext_name_index", "stxname, stxnamespace", false), |p: &std::sync::Arc<crate::catalog::StatExt>| format!("{}, {}", p.name, p.schema);
                languages (2681, "pg_language_name_index", "lanname", false), |p: &std::sync::Arc<crate::catalog::userobj::Language>| p.name.clone();
                access_methods (2651, "pg_am_name_index", "amname", false), |p: &std::sync::Arc<crate::catalog::userobj::AccessMethod>| p.name.clone();
                collations (3164, "pg_collation_name_enc_nsp_index", "collname, collencoding, collnamespace", false), |p: &std::sync::Arc<crate::types::collation::CollationDef>| format!("{}, {}, {}", p.name, p.encoding, p.namespace);
                conversions (2669, "pg_conversion_name_nsp_index", "conname, connamespace", false), |p: &std::sync::Arc<crate::catalog::userobj::Conversion>| format!("{}, {}", p.name, p.schema);
                casts (2661, "pg_cast_source_target_index", "castsource, casttarget", false), |p: &std::sync::Arc<crate::catalog::userobj::Cast>| format!("{}, {}", p.source, p.target);
                operators (2689, "pg_operator_oprname_l_r_n_index", "oprname, oprleft, oprright, oprnamespace", false), |p: &std::sync::Arc<crate::catalog::Operator>| {
                    let ty = |t: &crate::types::DataType| crate::catalog::system::type_oid(c, t);
                    format!("{}, {}, {}, {}", p.name, p.left.as_ref().map_or(0, ty), ty(&p.right), p.schema)
                };
                opfamilies (2754, "pg_opfamily_am_name_nsp_index", "opfmethod, opfname, opfnamespace", false), |p: &std::sync::Arc<crate::catalog::userobj::OpFamily>| format!("{}, {}, {}", p.method, p.name, p.schema);
                opclasses (2686, "pg_opclass_am_name_nsp_index", "opcmethod, opcname, opcnamespace", false), |p: &std::sync::Arc<crate::catalog::userobj::OpClass>| format!("{}, {}, {}", p.method, p.name, p.schema);
                ts_configs (3608, "pg_ts_config_cfgname_index", "cfgname, cfgnamespace", false), |p: &std::sync::Arc<crate::types::tsearch::config::TsConfigDef>| format!("{}, {}", p.name, p.namespace);
                ts_dicts (3604, "pg_ts_dict_dictname_index", "dictname, dictnamespace", false), |p: &std::sync::Arc<crate::types::tsearch::config::TsDictDef>| format!("{}, {}", p.name, p.namespace);
                ts_parsers (3606, "pg_ts_parser_prsname_index", "prsname, prsnamespace", false), |p: &std::sync::Arc<crate::types::tsearch::config::TsParserDef>| format!("{}, {}", p.name, p.namespace);
                ts_templates (3766, "pg_ts_template_tmplname_index", "tmplname, tmplnamespace", false), |p: &std::sync::Arc<crate::types::tsearch::config::TsTemplateDef>| format!("{}, {}", p.name, p.namespace);
            }
            for (oid, old, m) in rows::made_or_changed(&was.opmembers, &c.opmembers) {
                if old.is_none() {
                    out.push(((if m.func { &AMPROC } else { &AMOP }, format!("{}, {}, {}, {}", m.family, m.left, m.right, m.number)), oid));
                }
            }
            // (A domain's constraints.)
            for (oid, old, d) in rows::made_or_changed(&was.domains, &c.domains) {
                for (name, con) in d.con_oids.iter().filter(|x| !old.is_some_and(|o| o.con_oids.iter().any(|w| w.0 == x.0))) {
                    out.push(((&CONSTRAINT, format!("0, {oid}, {name}")), *con));
                }
            }
            for x in rows::added(&was.extensions, &c.extensions, |x| x.0) {
                out.push(((&EXTENSION, x.1.clone()), x.0));
            }
            for d in rows::added(&was.default_acls, &c.default_acls, |d| d.oid) {
                out.push(((&DEFAULTS, format!("{}, {}, {}", d.role, d.schema, d.objtype)), d.oid));
            }
            if !was.roles.is(&c.roles) {
                for r in c.roles.values().filter(|r| was.roles.get(&r.oid).is_none_or(|w| w.name != r.name)) {
                    out.push(((&ROLE, r.name.clone()), r.oid));
                }
            }
            for s in rows::added(&was.role_settings, &c.role_settings, |s| (s.role, s.database.clone())) {
                out.push(((&SETTING, format!("{}, {}", s.database.as_deref().unwrap_or("0"), s.role)), 0));
            }
            for p in rows::added(&was.parameters, &c.parameters, |p| p.0) {
                out.push(((&PARAMETER, p.1.clone()), p.0));
            }
            out
        };
        if crate::txn::twophase::old_build() {
            return Ok(());
        }
        let mine = new(&self.synced, &self.cat);
        for ((index, key), _) in &mine {
            let mut txn = self.ctx.txn.borrow_mut();
            if index.3 {
                let k = crate::txn::locks::object_key(0, index.0, rows::setting_key(index.0, Some(key)), 2);
                self.ctx.sess.cluster.lock_shared(&mut txn, &k, LockMode::Exclusive)?;
            } else {
                let k = crate::txn::locks::catalog_name_key(index.0, 0, key);
                txn.lock_unique_key(&k, None, None, crate::txn::locks::WaitPolicy::Block, &|| format!("the key ({key})"), None)?;
            }
        }
        if mine.is_empty() {
            return Ok(());
        }
        let now = self.ctx.sess.db.latest_catalog();
        if now.version == self.synced.version {
            return Ok(());
        }
        let mut theirs = new(&self.synced, &now);
        // (Not what this transaction dropped itself, there until it commits.)
        let (base, own) = (self.ctx.txn.borrow().catalog_base(), self.ctx.txn.borrow().changed_catalog());
        if let (Some(base), Some(own)) = (base, own) {
            let dropped = new(&own, &base);
            let dropped: std::collections::HashSet<(u32, &str, u32)> = dropped.iter().map(|((i, k), o)| (i.0, k.as_str(), *o)).collect();
            theirs.retain(|((i, k), o)| !dropped.contains(&(i.0, k.as_str(), *o)));
        }
        let theirs: std::collections::HashMap<(u32, &str), u32> = theirs.iter().map(|((i, k), o)| ((i.0, k.as_str()), *o)).collect();
        for ((index, key), oid) in &mine {
            if theirs.get(&(index.0, key.as_str())).is_some_and(|o| *o == 0 || o != oid) {
                return Err(Error::new(code::UNIQUE_VIOLATION, format!("duplicate key value violates unique constraint \"{}\"", index.1))
                    .detail(format!("Key ({})=({key}) already exists.", index.2)));
            }
        }
        Ok(())
    }

    /// Lock enum `oid` against the other commands that change its labels, and read it again.
    pub(super) fn lock_enum(&mut self, oid: u32) -> Result<()> {
        self.lock_object(super::TYPE_CLASS, oid, LockMode::Exclusive)?;
        self.refresh_catalog()
    }
}
