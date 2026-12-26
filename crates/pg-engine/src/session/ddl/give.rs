//! Giving an object to another role: ALTER .. OWNER TO one, REASSIGN OWNED all of a role's. Both come here
//! with the object's address, so that a right the one asks for the other can't leave out.

use super::Ddl;
use crate::catalog::acl::new_owner_acl;
use super::rights::Checked;
use crate::catalog::acl::{self, ObjKind};
use crate::catalog::depend::{
    COLLATION, CONVERSION, EVENT_TRIGGER, EXTENSION, FDW, LANGUAGE, NAMESPACE, OPCLASS, OPERATOR, OPFAMILY, PROC, PUBLICATION, SERVER,
    STATEXT, SUBSCRIPTION, TSCONFIG, TSDICT, TYPE,
};
use crate::catalog::shdepend::{DATABASE, TABLESPACE};
use crate::catalog::tsearch::TsKind;
use crate::error::{Error, Result, code};
use crate::types::tsearch::config::{TsConfigDef, TsDictDef};
use std::sync::Arc;

fn denied(message: String) -> Error {
    Error::new(code::INSUFFICIENT_PRIVILEGE, message)
}

fn gone(class: u32, oid: u32) -> Error {
    crate::error::internal(format!("cache lookup failed for object {oid} of catalog {class}"))
}

/// An object initdb made, of a kind whose built-in rows the catalog doesn't keep.
fn built_in() -> Error {
    Error::new(code::FEATURE_NOT_SUPPORTED, "cannot change the owner of a built-in object of this kind")
}

impl Ddl<'_, '_> {
    /// AlterObjectOwner_internal, and AlterSchemaOwner_internal, AlterForeignServerOwner_internal, .. for the
    /// kinds with rules of their own: the object goes to `new`. None: it is theirs already. (Not a relation,
    /// which ALTER TABLE gives.)
    pub(super) fn give(&mut self, class: u32, oid: u32, new: u32) -> Result<Option<Checked>> {
        let gone = || gone(class, oid);
        macro_rules! object {
            ($map:ident) => {{
                let x = self.cat.$map.get(&oid).cloned().ok_or_else(gone)?;
                if x.owner == new {
                    return Ok(None);
                }
                x
            }};
        }
        // The object as it is, of the new owner.
        macro_rules! put {
            ($map:ident, $x:ident) => {{
                let mut n = (*$x).clone();
                n.owner = new;
                self.cat.$map.insert(oid, Arc::new(n));
            }};
        }
        Ok(Some(match class {
            NAMESPACE => {
                let s = object!(schemas);
                let may = self.may_give(s.owner, new, None, "schema", &s.name)?;
                // (Of the role that gives it, as for making one.)
                self.require_database_priv(acl::CREATE)?;
                self.reown_acls(ObjKind::Schema, oid, s.owner, new);
                self.cat.schemas.insert(oid, crate::catalog::Schema { owner: new, ..s });
                may
            }
            PROC => {
                let f = object!(functions);
                let may = self.may_give(f.owner, new, Some(f.schema), "function", &f.name)?;
                self.reown_acls(ObjKind::Function, oid, f.owner, new);
                put!(functions, f);
                may
            }
            TYPE => {
                let owner = self.cat.obj_owner(ObjKind::Type, oid, 0).ok_or_else(gone)?;
                if owner == new {
                    return Ok(None);
                }
                let may = self.require_type_owner(oid)?;
                self.check_new_owner(new, Some(self.cat.obj_schema_of_type(oid)))?;
                self.reown_acls(ObjKind::Type, oid, owner, new);
                self.set_type_owner(oid, new);
                may
            }
            OPERATOR => {
                let o = object!(operators);
                let may = self.may_give(o.owner, new, Some(o.schema), "operator", &o.name)?;
                put!(operators, o);
                may
            }
            STATEXT => {
                let s = object!(statistics);
                let may = self.may_give(s.owner, new, Some(s.schema), "statistics object", &s.name)?;
                put!(statistics, s);
                may
            }
            COLLATION => {
                let d = crate::types::collation::def_by_oid(&self.cat, oid).ok_or_else(gone)?;
                if d.owner == new {
                    return Ok(None);
                }
                let may = self.may_give(d.owner, new, Some(d.namespace), "collation", &d.name)?;
                let d = self.cat.collations.get(&oid).cloned().ok_or_else(built_in)?;
                put!(collations, d);
                may
            }
            CONVERSION => {
                let c = self.cat.conversions_all().into_iter().find(|c| c.oid == oid).ok_or_else(gone)?;
                if c.owner == new {
                    return Ok(None);
                }
                let may = self.may_give(c.owner, new, Some(c.schema), "conversion", &c.name)?;
                self.update_conversion(oid, |x| x.owner = new)?;
                may
            }
            LANGUAGE => {
                let l = self.cat.languages_all().into_iter().find(|l| l.oid == oid).ok_or_else(gone)?;
                if l.owner == new {
                    return Ok(None);
                }
                let may = self.may_give(l.owner, new, None, "language", &l.name)?;
                self.reown_acls(ObjKind::Language, oid, l.owner, new);
                self.update_language(oid, |x| x.owner = new)?;
                may
            }
            OPCLASS | OPFAMILY => {
                let family = class == OPFAMILY;
                let (what, found) = if family {
                    let f = self.cat.opfamilies_all().into_iter().find(|f| f.oid == oid);
                    ("operator family", f.map(|f| (f.owner, f.schema, f.name)))
                } else {
                    let c = self.cat.opclasses_all().into_iter().find(|c| c.oid == oid);
                    ("operator class", c.map(|c| (c.owner, c.schema, c.name)))
                };
                let (owner, schema, name) = found.ok_or_else(gone)?;
                if owner == new {
                    return Ok(None);
                }
                let may = self.may_give(owner, new, Some(schema), what, &name)?;
                self.opc_update(family, oid, |_, _, o| *o = new)?;
                may
            }
            TSCONFIG | TSDICT => {
                let kind = if class == TSCONFIG { TsKind::Config } else { TsKind::Dict };
                let (schema, name) = self.cat.ts_ident(kind, oid).ok_or_else(gone)?;
                let owner = self.cat.ts_owner(kind, oid);
                if owner == new {
                    return Ok(None);
                }
                let may = self.may_give(owner, new, Some(schema), kind.noun(), &name)?;
                if let Some(c) = self.cat.ts_config(oid).filter(|_| class == TSCONFIG) {
                    self.cat.ts_put_config(TsConfigDef { owner: new, ..c });
                } else if let Some(d) = self.cat.ts_dict(oid) {
                    self.cat.ts_put_dict(TsDictDef { owner: new, ..d });
                }
                may
            }
            SERVER => {
                let x = object!(servers);
                let may = self.may_give(x.owner, new, None, "foreign server", &x.name)?;
                // (The new owner's right, as for making one.)
                if !self.is_superuser()
                    && self.cat.obj_mask(ObjKind::ForeignDataWrapper, x.fdw, new, self.db_owner()).0 & acl::USAGE == 0
                {
                    let fdw = self.cat.fdws.get(&x.fdw).map(|f| f.name.clone()).unwrap_or_default();
                    return Err(denied(format!("permission denied for foreign-data wrapper {fdw}")));
                }
                self.reown_acls(ObjKind::ForeignServer, oid, x.owner, new);
                put!(servers, x);
                may
            }
            FDW => {
                let x = self.cat.fdws.get(&oid).cloned().ok_or_else(gone)?;
                let refused = format!("permission denied to change owner of foreign-data wrapper \"{}\"", x.name);
                let may = self
                    .require_superuser(refused.clone())
                    .map_err(|e| e.hint("Must be superuser to change owner of a foreign-data wrapper."))?;
                if !self.cat.is_superuser(new) {
                    return Err(denied(refused).hint("The owner of a foreign-data wrapper must be a superuser."));
                }
                if x.owner == new {
                    return Ok(None);
                }
                self.reown_acls(ObjKind::ForeignDataWrapper, oid, x.owner, new);
                put!(fdws, x);
                may
            }
            EVENT_TRIGGER => {
                let e = object!(event_triggers);
                let may = self.require_owner(e.owner, "event trigger", &crate::catalog::quote_ident(&e.name))?;
                if !self.cat.is_superuser(new) {
                    return Err(denied(format!("permission denied to change owner of event trigger \"{}\"", e.name))
                        .hint("The owner of an event trigger must be a superuser."));
                }
                put!(event_triggers, e);
                may
            }
            PUBLICATION => {
                let p = object!(publications);
                let may = self.may_give(p.owner, new, None, "publication", &p.name)?;
                if !self.is_superuser() && !self.cat.is_superuser(new) {
                    let db = self.database_oid();
                    if self.cat.obj_mask(ObjKind::Database, db, new, self.db_owner()).0 & acl::CREATE == 0 {
                        return Err(denied(format!("permission denied for database {}", self.ctx.sess.database)));
                    }
                    let kind = if p.all_tables {
                        Some("FOR ALL TABLES")
                    } else {
                        (!p.schemas.is_empty()).then_some("FOR TABLES IN SCHEMA")
                    };
                    if let Some(kind) = kind {
                        return Err(denied(format!("permission denied to change owner of publication \"{}\"", p.name))
                            .hint(format!("The owner of a {kind} publication must be a superuser.")));
                    }
                }
                put!(publications, p);
                may
            }
            SUBSCRIPTION => {
                let x = object!(subscriptions);
                let may = self.require_owner(x.owner, "subscription", &x.name)?;
                if !x.password_required && !self.is_superuser() {
                    return Err(super::subscription::superuser_only());
                }
                self.check_new_owner(new, None)?;
                self.require_database_priv(acl::CREATE)?;
                self.cat.subscriptions.insert(oid, crate::catalog::Subscription { owner: new, ..x });
                may
            }
            EXTENSION => {
                let name = self.cat.extensions.iter().find(|e| e.0 == oid).map(|e| e.1.clone()).ok_or_else(gone)?;
                let mut x = self.cat.extension_info.get(&oid).cloned().ok_or_else(gone)?;
                if x.owner == new {
                    return Ok(None);
                }
                let may = self.may_give(x.owner, new, None, "extension", &name)?;
                x.owner = new;
                self.cat.extension_info.insert(oid, x);
                may
            }
            TABLESPACE => {
                let owner = self.cat.tablespace_owner(oid);
                if owner == new {
                    return Ok(None);
                }
                let name = self.cat.tablespace_name(oid).unwrap_or_default();
                let may = self.may_give(owner, new, None, "tablespace", &name)?;
                self.set_tablespace_owner(oid, new);
                may
            }
            // (ALTER DATABASE asks for CREATEDB besides, REASSIGN OWNED doesn't.)
            DATABASE => {
                let (_, name, owner) = self.ctx.sess.databases(&self.cat).into_iter().find(|d| d.0 == oid).ok_or_else(gone)?;
                if owner == new {
                    return Ok(None);
                }
                let may = self.may_give(owner, new, None, "database", &name)?;
                self.set_database_owner(oid, owner, new);
                may
            }
            crate::largeobj::CLASS_OID => {
                crate::largeobj::lock_meta(&mut self.ctx.txn.borrow_mut(), oid)?;
                let mut m = self.lo_meta(oid)?;
                if m.owner == new {
                    return Ok(None);
                }
                let may = self.may_give(m.owner, new, None, "large object", &oid.to_string())?;
                // (Written at once, not with the catalog, whose new owners `lock_references` locks.)
                super::lock_role(self.ctx, new)?;
                m.acl = m.acl.map(|a| new_owner_acl(&a, m.owner, new));
                m.owner = new;
                self.lo_put(oid, &m)?;
                may
            }
            _ => return Err(crate::error::internal(format!("no way to give an object of catalog {class} away"))),
        }))
    }

    pub(super) fn set_type_owner(&mut self, oid: u32, new: u32) {
        macro_rules! own {
            ($($map:ident)*) => {
                $(if let Some(x) = self.cat.$map.get(&oid) {
                    let mut n = (**x).clone();
                    n.owner = new;
                    self.cat.$map.insert(oid, Arc::new(n));
                })*
            };
        }
        own!(enums composites domains ranges base_types);
    }
}
