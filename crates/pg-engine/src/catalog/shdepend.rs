//! pg_shdepend: objects that refer to roles, as their owner ('o'), in their ACL ('a') or as
//! a policy's target ('r'). Postgres records these rows as objects change; here they're
//! derived from the catalog. Pinned roles (the bootstrap superuser, predefined roles)
//! aren't recorded.

use super::acl::ObjKind;
use super::depend::{NAMESPACE, OPERATOR, POLICY, PROC, REL, STATEXT, TYPE, ts_class};
use super::tsearch::TsKind;
use super::{BOOTSTRAP_SUPERUSER_OID, Catalog};
use std::collections::{BTreeMap, BTreeSet};

pub const OWNER: char = 'o';
pub const ACL: char = 'a';
pub const POLICY_TARGET: char = 'r';

/// pg_default_acl's oid.
pub const DEFACL: u32 = 826;
pub const DATABASE: u32 = 1262;
/// pg_authid's oid.
pub const ROLE: u32 = 1260;
/// pg_tablespace's oid.
pub const TABLESPACE: u32 = 1213;
/// pg_auth_members' oid.
pub const AUTH_MEMBERS: u32 = 1261;

/// One pg_shdepend row (refclassid is always pg_authid).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShDep {
    /// The object lives in this database (false: a shared object, dbid 0).
    pub local: bool,
    pub classid: u32,
    pub objid: u32,
    pub objsubid: i32,
    pub role: u32,
    pub deptype: char,
}

/// Roles below FirstUnpinnedObjectId are pinned: no dependencies on them are recorded.
fn pinned(role: u32) -> bool {
    role < 12000
}

/// The maps of this database's objects that have an owner, or a user like one: `$each!(kind map class,
/// field)` for each. The one list of them, for what depends on a role (`shdepends`) and for what a
/// command makes depend on one (`roles_since`): in one of two lists, an object was left to nobody.
macro_rules! owned {
    ($each:ident) => {
        $each!(chunked tables REL, owner);
        $each!(chunked views REL, owner);
        $each!(chunked sequences REL, owner);
        $each!(chunked functions PROC, owner);
        $each!(shared enums TYPE, owner);
        $each!(shared composites TYPE, owner);
        $each!(shared domains TYPE, owner);
        $each!(shared ranges TYPE, owner);
        $each!(shared operators OPERATOR, owner);
        $each!(shared collations super::depend::COLLATION, owner);
        $each!(plain extension_info super::depend::EXTENSION, owner);
        $each!(shared statistics STATEXT, owner);
        $each!(shared ts_configs ts_class(TsKind::Config), owner);
        $each!(shared ts_dicts ts_class(TsKind::Dict), owner);
        $each!(shared base_types TYPE, owner);
        $each!(shared opfamilies super::depend::OPFAMILY, owner);
        $each!(shared opclasses super::depend::OPCLASS, owner);
        $each!(shared conversions super::depend::CONVERSION, owner);
        $each!(shared languages super::depend::LANGUAGE, owner);
        $each!(shared fdws super::depend::FDW, owner);
        $each!(shared servers super::depend::SERVER, owner);
        $each!(shared event_triggers super::depend::EVENT_TRIGGER, owner);
        // (A user mapping depends on its user like on an owner.)
        $each!(shared user_mappings super::depend::USER_MAPPING, user);
        $each!(shared publications super::depend::PUBLICATION, owner);
    };
}

impl Catalog {
    /// The owner of an object with an ACL, by its class (None: not found or unowned).
    pub fn owner_by_class(&self, class: u32, oid: u32, db_owner: u32) -> Option<u32> {
        match class {
            REL => self.rel_owner(oid).map(|o| o.0),
            NAMESPACE => self.schemas.get(&oid).map(|s| s.owner),
            PROC => self.functions.get(&oid).map(|f| f.owner),
            TYPE => self.obj_owner(ObjKind::Type, oid, db_owner),
            DATABASE => Some(db_owner),
            TABLESPACE => self.tablespaces.get(&oid).map(|t| t.owner),
            super::depend::FDW => self.fdws.get(&oid).map(|f| f.owner),
            super::depend::SERVER => self.servers.get(&oid).map(|f| f.owner),
            super::depend::LANGUAGE => self.languages.get(&oid).map(|f| f.owner),
            _ => None,
        }
    }

    /// `owner_by_class`, of what initdb made and the catalogs here only name too.
    pub fn acl_owner(&self, class: u32, oid: u32, db_owner: u32) -> Option<u32> {
        use super::acl::ObjKind as K;
        self.owner_by_class(class, oid, db_owner).or_else(|| {
            let kind = [K::Function, K::Type, K::Language, K::Tablespace, K::Parameter, K::ForeignDataWrapper, K::ForeignServer].into_iter().find(|k| k.class_oid() == class)?;
            (oid < super::FIRST_USER_OID || kind == K::Parameter).then(|| self.obj_owner(kind, oid, db_owner)).flatten()
        })
    }

    /// Every pg_shdepend row of this database's objects and of the shared objects, given the
    /// large objects (oid, owner, ACL) the transaction sees and the cluster's databases
    /// (oid, owner).
    pub fn shdepends(
        &self,
        dbs: &[(u32, u32)],
        los: &[(u32, u32, Option<&super::acl::Acl>)],
    ) -> Vec<ShDep> {
        let mut out = Vec::new();
        let local = |classid: u32, objid: u32, objsubid: i32, role: u32, deptype: char| ShDep {
            local: true,
            classid,
            objid,
            objsubid,
            role,
            deptype,
        };
        let owner = |out: &mut Vec<ShDep>, class: u32, oid: u32, role: u32| {
            if !pinned(role) {
                out.push(local(class, oid, 0, role, OWNER));
            }
        };
        for s in self
            .schemas
            .values()
            .filter(|s| !s.name.starts_with("pg_temp") && !s.name.starts_with("pg_toast_temp"))
        {
            owner(&mut out, NAMESPACE, s.oid, s.owner);
        }
        macro_rules! each {
            ($kind:ident $map:ident $class:expr, $who:ident) => {
                for (oid, x) in self.$map.iter() {
                    owner(&mut out, $class, *oid, x.$who);
                }
            };
        }
        owned!(each);
        for (oid, lo_owner, _) in los {
            owner(&mut out, crate::largeobj::CLASS_OID, *oid, *lo_owner);
        }
        for d in &self.default_acls {
            owner(&mut out, DEFACL, d.oid, d.role);
        }
        // Tablespaces and subscriptions are shared objects (dbid 0).
        let shared_owner = |out: &mut Vec<ShDep>, class: u32, oid: u32, role: u32| {
            if !pinned(role) {
                out.push(ShDep {
                    local: false,
                    classid: class,
                    objid: oid,
                    objsubid: 0,
                    role,
                    deptype: OWNER,
                });
            }
        };
        for t in self.tablespaces.values() {
            shared_owner(&mut out, TABLESPACE, t.oid, t.owner);
        }
        for x in self.subscriptions.values() {
            shared_owner(&mut out, super::depend::SUBSCRIPTION, x.oid, x.owner);
        }
        // Roles named in ACLs, other than the object's owner.
        let acl_roles = |out: &mut Vec<ShDep>,
                         shared: bool,
                         class: u32,
                         oid: u32,
                         sub: i32,
                         own: Option<u32>,
                         acl: &super::acl::Acl| {
            let mut roles: Vec<u32> = acl
                .iter()
                .flat_map(|i| [i.grantee, i.grantor])
                .filter(|r| *r != 0 && !pinned(*r) && Some(*r) != own)
                .collect();
            roles.sort_unstable();
            roles.dedup();
            out.extend(roles.into_iter().map(|role| ShDep {
                local: !shared,
                classid: class,
                objid: oid,
                objsubid: sub,
                role,
                deptype: ACL,
            }));
        };
        for a in self.acls.iter() {
            let shared = matches!(a.class, DATABASE | 1213 | 6243);
            let own = if a.class == DATABASE {
                let Some(d) = dbs.iter().find(|d| d.0 == a.oid) else {
                    continue;
                };
                Some(d.1)
            } else {
                self.owner_by_class(a.class, a.oid, BOOTSTRAP_SUPERUSER_OID)
            };
            acl_roles(&mut out, shared, a.class, a.oid, a.sub, own, &a.acl);
        }
        for (oid, lo_owner, acl) in los {
            if let Some(acl) = acl {
                acl_roles(
                    &mut out,
                    false,
                    crate::largeobj::CLASS_OID,
                    *oid,
                    0,
                    Some(*lo_owner),
                    acl,
                );
            }
        }
        for d in &self.default_acls {
            acl_roles(&mut out, false, DEFACL, d.oid, 0, Some(d.role), &d.acl);
        }
        for p in self.policies.values() {
            let mut roles: Vec<u32> = p
                .roles
                .iter()
                .copied()
                .filter(|r| *r != 0 && !pinned(*r))
                .collect();
            roles.sort_unstable();
            roles.dedup();
            out.extend(
                roles
                    .into_iter()
                    .map(|r| local(POLICY, p.oid, 0, r, POLICY_TARGET)),
            );
        }
        // A role membership depends on its grantor (an ACL-type dependency).
        for m in self.members.iter() {
            if !pinned(m.grantor) {
                out.push(ShDep {
                    local: false,
                    classid: AUTH_MEMBERS,
                    objid: m.oid,
                    objsubid: 0,
                    role: m.grantor,
                    deptype: ACL,
                });
            }
        }
        for (db, db_owner) in dbs {
            if !pinned(*db_owner) {
                out.push(ShDep {
                    local: false,
                    classid: DATABASE,
                    objid: *db,
                    objsubid: 0,
                    role: *db_owner,
                    deptype: OWNER,
                });
            }
        }
        out
    }
}

/// The entries of `now` that aren't in `was` as they are, each with what `was` has of its key. (Both
/// walked once, in the keys' order.)
fn changed<'a, V>(was: &'a BTreeMap<u32, V>, now: &'a BTreeMap<u32, V>, same: impl Fn(&V, &V) -> bool) -> impl Iterator<Item = (Option<&'a V>, &'a V)> {
    let mut was = was.iter().peekable();
    now.iter().filter_map(move |(k, v)| {
        while was.peek().is_some_and(|w| w.0 < k) {
            was.next();
        }
        let old = was.peek().filter(|w| w.0 == k).map(|w| w.1);
        (!old.is_some_and(|o| same(o, v))).then_some((old, v))
    })
}

/// `changed` of two lists, whose entries `key` names.
fn changed_items<'a, K: Ord, V: PartialEq>(was: &'a [V], now: &'a [V], key: impl Fn(&V) -> K) -> Vec<(Option<&'a V>, &'a V)> {
    let new: Vec<&V> = now.iter().enumerate().filter(|(i, v)| was.get(*i) != Some(v)).map(|x| x.1).collect();
    if new.is_empty() {
        return Vec::new();
    }
    let old: BTreeMap<K, &V> = was.iter().map(|v| (key(v), v)).collect();
    new.into_iter().map(|v| (old.get(&key(v)).copied(), v)).filter(|(o, v)| *o != Some(*v)).collect()
}

impl Catalog {
    /// `shdepends`' rows but large objects': (class, object, sub-object, deptype, role).
    #[cfg(debug_assertions)]
    pub fn role_references(&self) -> BTreeSet<(u32, u32, i32, char, u32)> {
        // (A database whose owner was never changed has none here: its rights are listed all the same, the owner's too.)
        let ids = self.databases.keys().copied().chain(self.acls.iter().filter(|a| a.class == DATABASE).map(|a| a.oid));
        let dbs: Vec<(u32, u32)> = ids.map(|o| (o, self.databases.get(&o).and_then(|d| d.owner).unwrap_or(0))).collect();
        self.shdepends(&dbs, &[]).into_iter().map(|d| (d.classid, d.objid, d.objsubid, d.deptype, d.role)).collect()
    }

    /// The roles that what changed since `was` refers to and referred to not before: each one that
    /// a new pg_shdepend row names (or a pg_auth_members or pg_db_role_setting row: none is to name a
    /// role that isn't one). The ones initdb made are pinned. (O(what changed), but for a walk over
    /// the objects there are few of.)
    pub fn roles_since(&self, was: &Catalog) -> BTreeSet<u32> {
        let mut out = BTreeSet::new();
        let mut add = |new: u32, old: Option<u32>| {
            if !pinned(new) && old != Some(new) {
                out.insert(new);
            }
        };
        macro_rules! each {
            (chunked $map:ident $class:expr, $who:ident) => {
                for (_, o, v) in was.$map.changes(&self.$map) {
                    add(v.map_or(0, |v| v.$who), o.map(|o| o.$who));
                }
            };
            (shared $map:ident $class:expr, $who:ident) => {
                for (o, v) in changed(&was.$map, &self.$map, std::sync::Arc::ptr_eq) {
                    add(v.$who, o.map(|o| o.$who));
                }
            };
            (plain $map:ident $class:expr, $who:ident) => {
                for (o, v) in changed(&was.$map, &self.$map, |a, b| a.$who == b.$who) {
                    add(v.$who, o.map(|o| o.$who));
                }
            };
        }
        owned!(each);
        for (o, v) in changed(&was.schemas, &self.schemas, |a, b| a.owner == b.owner) {
            add(v.owner, o.map(|o| o.owner));
        }
        for (o, v) in changed(&was.tablespaces, &self.tablespaces, |a, b| a.owner == b.owner) {
            add(v.owner, o.map(|o| o.owner));
        }
        for (o, v) in changed(&was.subscriptions, &self.subscriptions, |a, b| a.owner == b.owner) {
            add(v.owner, o.map(|o| o.owner));
        }
        for (o, v) in changed(&was.databases, &self.databases, |a, b| a.owner == b.owner) {
            add(v.owner.unwrap_or(0), o.and_then(|o| o.owner));
        }
        for (o, v) in changed(&was.policies, &self.policies, std::sync::Arc::ptr_eq) {
            for r in v.roles.iter().filter(|r| !o.is_some_and(|o| o.roles.contains(r))) {
                add(*r, None);
            }
        }
        let mut acl = |acl: &super::acl::Acl, old: Option<&super::acl::Acl>, owner: Option<u32>| {
            for r in acl.iter().flat_map(|i| [i.grantee, i.grantor]).filter(|r| Some(*r) != owner) {
                if !old.is_some_and(|o| o.iter().any(|i| i.grantee == r || i.grantor == r)) {
                    add(r, None);
                }
            }
        };
        for (o, a) in changed_items(&was.acls, &self.acls, |a| (a.class, a.oid, a.sub)) {
            acl(&a.acl, o.map(|o| &o.acl), self.owner_by_class(a.class, a.oid, BOOTSTRAP_SUPERUSER_OID));
        }
        let defaults = changed_items(&was.default_acls, &self.default_acls, |d| d.oid);
        for (o, d) in &defaults {
            acl(&d.acl, o.map(|o| &o.acl), None);
        }
        out.extend(defaults.iter().filter(|(o, d)| o.is_none() && !pinned(d.role)).map(|(_, d)| d.role));
        for (_, m) in changed_items(&was.members, &self.members, |m| m.oid) {
            out.extend([m.role, m.member, m.grantor].into_iter().filter(|r| !pinned(*r)));
        }
        for (_, s) in changed_items(&was.role_settings, &self.role_settings, |s| (s.role, s.database.clone())) {
            out.extend(Some(s.role).filter(|r| !pinned(*r)));
        }
        out
    }
}

/// The cluster's databases: (oid, owner).
pub fn databases(sess: &crate::session::state::SessionState, cat: &super::Catalog) -> Vec<(u32, u32)> {
    sess.databases(cat)
        .into_iter()
        .map(|d| (d.0, d.2))
        .collect()
}

/// The pg_shdepend rows of every other database's own objects: (oid, name, rows; None: the
/// database's catalog can't be read).
#[allow(clippy::type_complexity)]
pub fn remote(sess: &crate::session::state::SessionState) -> Vec<(u32, String, Option<Vec<ShDep>>)> {
    let rows = |db: &std::sync::Arc<crate::txn::Database>| {
        let txn = db.begin(
            crate::txn::Isolation::ReadCommitted,
            true,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let los = crate::largeobj::all(&txn).unwrap_or_default();
        let los: Vec<(u32, u32, Option<&super::acl::Acl>)> = los.iter().map(|(o, m)| (*o, m.owner, m.acl.as_ref())).collect();
        txn.catalog().shdepends(&[], &los).into_iter().filter(|d| d.local).collect()
    };
    let mut out = Vec::new();
    sess.cluster.other_databases(sess.database_oid(), &mut |oid, name, db| out.push((oid, name.to_string(), db.map(rows))));
    out
}

/// shared_dependency_comparator: object oid, then class, subid (unsigned) and deptype.
pub fn sort(deps: &mut [ShDep]) {
    deps.sort_by_key(|d| (d.objid, d.classid, d.objsubid as u32, d.deptype));
}
