//! ALTER DOMAIN: defaults, NOT NULL and CHECK constraints of an existing domain (checked
//! against the columns already using it).

use super::Ddl;
use super::rights::Done;
use crate::catalog::Domain;
use crate::error::{Error, Result, code};
use crate::sql::binder::place::Place;
use crate::sql::binder::Clause;
use crate::sql::binder::ast::{inner};
use crate::types::Value;
use pg_query::NodeEnum;
use pg_query::protobuf as pb;
use std::sync::Arc;

impl Ddl<'_, '_> {
    /// The domain a name list names (an error for other types).
    fn domain_named(&self, list: &[pb::Node]) -> Result<Arc<Domain>> {
        let tn = pb::TypeName {
            names: list.to_vec(),
            typemod: -1,
            ..Default::default()
        };
        let (ty, domain) =
            crate::sql::binder::resolve_type_name(&self.cat, self.search_path(), &tn).map_err(
                |e| e.without_position(),
            )?;
        match domain.and_then(|o| self.cat.domains.get(&o)) {
            Some(d) => Ok(d.clone()),
            None => Err(Error::new(
                code::WRONG_OBJECT_TYPE,
                format!("{} is not a domain", ty.display()),
            )),
        }
    }

    fn domain_columns(&self, d: &Domain) -> Result<Vec<(Arc<crate::catalog::Table>, usize)>> {
        self.cat.columns_of_domain(d)
    }

    /// `d` as it is once the tables with columns of it are locked against writers, whose rows a new
    /// constraint is then checked against (get_rels_with_domain, ShareLock): one that waited is bound with
    /// the constraint. (Without, another session's row went in unchecked beside a validated CHECK.)
    fn domain_locked(&mut self, d: &Domain) -> Result<Domain> {
        let mut seen = std::collections::BTreeSet::new();
        loop {
            let now = self.cat.domains.get(&d.oid).cloned().ok_or_else(|| {
                Error::new(code::UNDEFINED_OBJECT, format!("type \"{}\" does not exist", d.name))
            })?;
            let found: Vec<_> = self.domain_columns(&now)?.into_iter().map(|(t, _)| t).filter(|t| !seen.contains(&t.oid)).collect();
            if found.is_empty() {
                return Ok((*now).clone());
            }
            for t in found {
                if seen.insert(t.oid) && self.note_lock_ok(t.oid, super::table::lockmode::SHARE)? && t.partkey.is_some() {
                    // (It has no rows of its own.)
                    self.unlock_relation(t.oid, super::table::lockmode::SHARE);
                }
            }
            // (What others committed while a lock was waited for.)
            self.refresh_catalog()?;
        }
    }

    /// No stored value of the domain is NULL.
    fn domain_check_not_null(&self, d: &Domain) -> Result<()> {
        for (t, i) in self.domain_columns(d)? {
            if self.table_rows_at(&t, true)?.iter().any(|(_, r)| r[i].is_null()) {
                return Err(Error::new(
                    code::NOT_NULL_VIOLATION,
                    format!(
                        "column \"{}\" of table \"{}\" contains null values",
                        t.columns[i].name, t.name
                    ),
                )
                .table(self.cat.schema_name(t.schema), &t.name)
                .column(&t.columns[i].name));
            }
        }
        Ok(())
    }

    /// Every stored value of the domain passes `check`.
    fn domain_check_values(&self, d: &Domain, check: &crate::catalog::Def) -> Result<()> {
        let e = self.binder().bind_def_at(Place::Domain(&d.base, d.over()), check)?;
        for (t, i) in self.domain_columns(d)? {
            for (_, r) in self.table_rows_at(&t, true)? {
                if crate::sql::expr::eval(&e, std::slice::from_ref(&r[i]), self.ctx)?
                    == Value::Bool(false)
                {
                    return Err(Error::new(
                        code::CHECK_VIOLATION,
                        format!("column \"{}\" of table \"{}\" contains values that violate the new constraint", t.columns[i].name, t.name),
                    )
                    .table(self.cat.schema_name(t.schema), &t.name)
                    .column(&t.columns[i].name));
                }
            }
        }
        Ok(())
    }

    pub(super) fn alter_domain(&mut self, s: &pb::AlterDomainStmt) -> Result<String> {
        const TAG: &str = "ALTER DOMAIN";
        let d = self.domain_named(&s.type_name)?;
        self.require_type_owner(d.oid)?;
        let mut nd = (*d).clone();
        let missing = |name: &str| {
            Error::new(
                code::UNDEFINED_OBJECT,
                format!(
                    "constraint \"{name}\" of domain \"{}\" does not exist",
                    d.name
                ),
            )
        };
        match s.subtype.as_str() {
            // SET / DROP DEFAULT
            "T" => match s.def.as_deref() {
                Some(e) => {
                    let mut b = self.binder();
                    b.unplanned = true;
                    // (Cooked without the statement's text: errors carry no position.)
                    let x = b.bind_scalar(e, Clause::Default).map_err(|e| super::table::default_error(e).without_position())?;
                    b.coerce_default(x, &d.base, d.parent.or(d.base_domain), &d.name).map_err(Error::without_position)?;
                    let place = Place::Default(&d.base, &d.name);
                    let def = self.store_at(place, e)?;
                    nd.default_text = Some(crate::sql::ruleutils::def_text(self.ctx, place, &def, false)?);
                    nd.default = Some(def);
                }
                None => (nd.default, nd.default_text) = (None, None),
            },
            "N" => {
                nd.not_null = false;
                nd.not_null_name = None;
            }
            "O" => {
                if !d.not_null {
                    nd = self.domain_locked(&d)?;
                    self.domain_check_not_null(&nd)?;
                    nd.not_null = true;
                    nd.not_null_name = Some(self.domain_constraint_name(&nd, "not_null", |_| false));
                }
            }
            "C" => {
                let Some(NodeEnum::Constraint(c)) = s.def.as_deref().and_then(inner) else {
                    return Ok(TAG.into());
                };
                let taken = |n: &str| {
                    d.checks.iter().any(|(x, _)| x == n) || d.not_null_name.as_deref() == Some(n)
                };
                if !c.conname.is_empty() && taken(&c.conname) {
                    return Err(Error::new(
                        code::DUPLICATE_OBJECT,
                        format!(
                            "constraint \"{}\" for domain \"{}\" already exists",
                            c.conname, d.name
                        ),
                    ));
                }
                match pb::ConstrType::try_from(c.contype).unwrap_or(pb::ConstrType::Undefined) {
                    pb::ConstrType::ConstrNotnull => {
                        if !d.not_null {
                            nd = self.domain_locked(&d)?;
                            self.domain_check_not_null(&nd)?;
                            nd.not_null = true;
                            nd.not_null_name = Some(if c.conname.is_empty() {
                                self.domain_constraint_name(&nd, "not_null", |_| false)
                            } else {
                                c.conname.clone()
                            });
                        }
                    }
                    pb::ConstrType::ConstrCheck => {
                        let e = c
                            .raw_expr
                            .as_deref()
                            .ok_or_else(|| crate::error::internal("domain check"))?;
                        // (Parsed without the statement's text: errors carry no position.)
                        let mut b = self.binder();
                        b.unplanned = true;
                        b.bind_domain_check(e, &d.base, d.over())
                            .map_err(|e| e.without_position())?;
                        if !c.skip_validation {
                            nd = self.domain_locked(&d)?;
                        }
                        let sql = self.store_at(Place::Domain(&d.base, d.over()), e)?;
                        let name = if c.conname.is_empty() {
                            self.domain_constraint_name(&nd, "check", |_| false)
                        } else {
                            c.conname.clone()
                        };
                        if c.skip_validation {
                            nd.invalid.push(name.clone());
                        } else {
                            self.domain_check_values(&nd, &sql)?;
                        }
                        nd.checks.push((name, sql));
                    }
                    _ => {
                        return Err(Error::new(
                            code::SYNTAX_ERROR,
                            "unique constraints not possible for domains",
                        ));
                    }
                }
            }
            "X" => {
                let name = s.name.as_str();
                if d.not_null_name.as_deref() == Some(name) {
                    nd.not_null = false;
                    nd.not_null_name = None;
                } else if let Some(i) = d.checks.iter().position(|(x, _)| x == name) {
                    nd.checks.remove(i);
                    nd.invalid.retain(|x| x != name);
                } else if s.missing_ok {
                    self.notice(format!(
                        "constraint \"{name}\" of domain \"{}\" does not exist, skipping",
                        d.name
                    ));
                } else {
                    return Err(missing(name));
                }
            }
            "V" => {
                let name = s.name.as_str();
                if !d.checks.iter().any(|(x, _)| x == name) {
                    return Err(missing(name));
                }
                nd = self.domain_locked(&d)?;
                let sql = nd.checks.iter().find(|(x, _)| x == name).map(|c| c.1.clone()).ok_or_else(|| missing(name))?;
                self.domain_check_values(&nd, &sql)?;
                nd.invalid.retain(|x| x != name);
            }
            _ => return Err(crate::error::unsupported("this ALTER DOMAIN")),
        }
        nd.assign_con_oids(&mut self.cat);
        self.cat.domains.insert(nd.oid, Arc::new(nd));
        self.save()?;
        Ok(TAG.into())
    }

    /// ChooseConstraintName for domain `d`: a name no constraint of its schema has, nor any that is `given`.
    pub(super) fn domain_constraint_name(&self, d: &crate::catalog::Domain, label: &str, given: impl Fn(&str) -> bool) -> String {
        crate::catalog::ObjectName::new(&d.name, None, label).choose(|n| given(n) || self.constraint_named(d.schema, None, n))
    }

    /// ALTER DOMAIN … RENAME CONSTRAINT.
    pub(super) fn rename_domain_constraint(&mut self, s: &pb::RenameStmt) -> Result<Done> {
        let list = match s.object.as_deref().and_then(inner) {
            Some(NodeEnum::List(l)) => l.items.clone(),
            Some(NodeEnum::TypeName(tn)) => tn.names.clone(),
            _ => Vec::new(),
        };
        let d = self.domain_named(&list)?;
        let may = self.require_type_owner(d.oid)?;
        let mut nd = (*d).clone();
        let (old, new) = (s.subname.as_str(), s.newname.as_str());
        let has = |n: &str| d.checks.iter().any(|(x, _)| x == n) || d.not_null_name.as_deref() == Some(n);
        if has(old) && has(new) {
            return Err(Error::new(code::DUPLICATE_OBJECT, format!("constraint \"{new}\" for domain {} already exists", d.name)));
        }
        for x in nd.con_oids.iter_mut().filter(|x| x.0 == old) {
            x.0 = new.to_string();
        }
        if nd.not_null_name.as_deref() == Some(old) {
            nd.not_null_name = Some(new.to_string());
        } else if let Some(c) = nd.checks.iter_mut().find(|(x, _)| x == old) {
            c.0 = new.to_string();
            for x in nd.invalid.iter_mut().filter(|x| *x == old) {
                *x = new.to_string();
            }
        } else {
            return Err(Error::new(
                code::UNDEFINED_OBJECT,
                format!("constraint \"{old}\" for domain {} does not exist", d.name),
            ));
        }
        self.cat.domains.insert(nd.oid, Arc::new(nd));
        self.save()?;
        Ok(may.done("ALTER DOMAIN"))
    }
}
