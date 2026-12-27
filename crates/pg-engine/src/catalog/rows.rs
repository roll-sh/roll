//! The system catalog rows that a command's changes update or delete, derived from the catalog
//! before and after it: what PostgreSQL's heap_update and heap_delete lock (`Ddl::lock_rows`).
//! Of the objects that are one row each, their ACL in it; a relation's rows aren't here (its lock
//! keeps DDL apart).

use super::Catalog;
use super::depend::*;
use super::shdepend::{AUTH_MEMBERS, DATABASE, DEFACL, TABLESPACE};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const ROLE: u32 = 1260;
/// pg_ts_config_map: all the rows of the configuration of the oid.
pub const TSCONFIG_MAP: u32 = 3603;
/// pg_db_role_setting's oid.
pub const ROLE_SETTING: u32 = 2964;
/// pg_parameter_acl's oid.
pub const PARAMETER_ACL: u32 = 6243;

/// A row: its catalog, and its object (a hash of the key of one that has no oid).
pub type Row = (u32, u32);

/// The values of `was` that aren't in `now` as they are, with what `now` has of the key.
fn gone_or_changed<'a, V>(was: &'a BTreeMap<u32, V>, now: &'a BTreeMap<u32, V>, same: impl Fn(&V, &V) -> bool) -> Vec<(u32, &'a V, Option<&'a V>)> {
    let mut now = now.iter().peekable();
    let mut out = Vec::new();
    for (k, v) in was {
        while now.peek().is_some_and(|n| n.0 < k) {
            now.next();
        }
        let new = now.peek().filter(|n| n.0 == k).map(|n| n.1);
        if !new.is_some_and(|n| same(v, n)) {
            out.push((*k, v, new));
        }
    }
    out
}

/// The objects of `now` that `was` doesn't have as they are, with what it has. (Both walked once: a look-up of
/// each made a command in a catalog of 20,000 objects take a quarter longer.)
pub fn made_or_changed<'a, V>(was: &'a BTreeMap<u32, Arc<V>>, now: &'a BTreeMap<u32, Arc<V>>) -> Vec<(u32, Option<&'a Arc<V>>, &'a Arc<V>)> {
    gone_or_changed(now, was, Arc::ptr_eq).into_iter().map(|(oid, new, old)| (oid, old, new)).collect()
}

fn items<'a, K: Ord, V: PartialEq>(was: &'a [V], now: &'a [V], key: impl Fn(&V) -> K) -> Vec<&'a V> {
    if was.len() == now.len() && was.iter().zip(now).all(|(a, b)| a == b) {
        return Vec::new();
    }
    let new: BTreeMap<K, &V> = now.iter().map(|v| (key(v), v)).collect();
    was.iter().filter(|v| new.get(&key(v)).is_none_or(|n| *n != *v)).collect()
}

/// What of a list `now` has under a key that `was` has nothing under.
pub fn added<'a, K: Ord, V: PartialEq>(was: &[V], now: &'a [V], key: impl Fn(&V) -> K) -> Vec<&'a V> {
    if was == now {
        return Vec::new();
    }
    let old: BTreeSet<K> = was.iter().map(&key).collect();
    now.iter().filter(|v| !old.contains(&key(v))).collect()
}

/// Whether two versions of an object store the same.
fn alike<T: serde::Serialize>(a: &T, b: &T) -> bool {
    serde_json::to_vec(a).ok() == serde_json::to_vec(b).ok()
}

/// The rows of `was` that `now` doesn't have as they are.
pub fn updated(was: &Catalog, now: &Catalog) -> BTreeSet<Row> {
    let mut out = BTreeSet::new();
    // (What a row holds of an object: the fields compared.)
    macro_rules! part {
        ($map:ident: $t:ty, $class:expr, $($f:ident),+) => { part!(@ $map, $class, |x: &$t| ($(x.$f.clone()),+)) };
        (@ $map:ident, $class:expr, $of:expr) => {
            for (oid, a, b) in gone_or_changed(&was.$map, &now.$map, Arc::ptr_eq) {
                let of = $of;
                if b.is_none_or(|b| of(a) != of(b)) {
                    out.insert(($class, oid));
                }
            }
        };
    }
    macro_rules! whole {
        ($($map:ident $class:expr),*) => {$(
            for (oid, a, b) in gone_or_changed(&was.$map, &now.$map, Arc::ptr_eq) {
                if b.is_none_or(|b| !alike(&**a, &**b)) {
                    out.insert(($class, oid));
                }
            }
        )*};
    }
    whole!(operators OPERATOR, opfamilies OPFAMILY, opclasses OPCLASS, conversions CONVERSION, languages LANGUAGE, fdws FDW, servers SERVER,
        event_triggers EVENT_TRIGGER, user_mappings USER_MAPPING, ts_dicts TSDICT, collations COLLATION, ranges TYPE, base_types TYPE);
    part!(ts_configs: crate::types::tsearch::config::TsConfigDef, TSCONFIG, name, namespace, owner);
    // (Its mappings, and the pg_depend rows each change of them writes again: any two changes of them meet there, of two token
    // types too, and SET SCHEMA, which writes one of those rows.)
    // (OWNER TO as well, by the owner's row of pg_shdepend, which the built-in superuser has none of.)
    for (oid, a, b) in gone_or_changed(&was.ts_configs, &now.ts_configs, Arc::ptr_eq) {
        if b.is_none_or(|b| a.namespace != b.namespace || a.map != b.map || a.owner != b.owner && a.owner != super::BOOTSTRAP_SUPERUSER_OID) {
            out.insert((TSCONFIG_MAP, oid));
        }
    }
    part!(enums: super::EnumType, TYPE, name, schema, owner);
    part!(composites: super::CompositeType, TYPE, name, schema, owner);
    part!(statistics: super::StatExt, STATEXT, name, schema, owner, stattarget);
    part!(@ publications, PUBLICATION, |p: &super::pubsub::Publication| (p.name.clone(), p.owner, [p.all_tables, p.insert, p.update, p.delete, p.truncate, p.via_root], p.gencols));
    // (A domain's constraints: rows of their own.)
    for (oid, a, b) in gone_or_changed(&was.domains, &now.domains, Arc::ptr_eq) {
        if b.is_none_or(|b| (&a.name, a.schema, a.owner, &a.default, a.not_null) != (&b.name, b.schema, b.owner, &b.default, b.not_null)) {
            out.insert((TYPE, oid));
        }
        let state = |d: &super::Domain, name: &str| (d.checks.iter().find(|c| c.0 == name).cloned(), d.invalid.iter().any(|i| i == name));
        for (name, con) in &a.con_oids {
            let same = b.is_some_and(|b| b.con_oids.iter().any(|c| c.1 == *con && c.0 == *name) && state(a, name) == state(b, name));
            if !same {
                out.insert((CONSTRAINT, *con));
            }
        }
    }
    // (One made again as it was too, which CatalogTupleUpdate writes all the same, and `catmerge` sees as a change.)
    out.extend(was.functions.changes(&now.functions).into_iter().filter(|(_, a, _)| a.is_some()).map(|(oid, _, _)| (PROC, oid)));
    for (oid, a, b) in gone_or_changed(&was.schemas, &now.schemas, |a, b| (&a.name, a.owner) == (&b.name, b.owner)) {
        let _ = (a, b);
        out.insert((NAMESPACE, oid));
    }
    if !was.roles.is(&now.roles) {
        out.extend(gone_or_changed(&was.roles, &now.roles, PartialEq::eq).iter().map(|r| (ROLE, r.0)));
    }
    for (oid, _, _) in gone_or_changed(&was.tablespaces, &now.tablespaces, PartialEq::eq) {
        out.insert((TABLESPACE, oid));
    }
    for (oid, _, _) in gone_or_changed(&was.subscriptions, &now.subscriptions, PartialEq::eq) {
        out.insert((SUBSCRIPTION, oid));
    }
    // (A database's row is there before ALTER DATABASE gives it anything.)
    if was.databases != now.databases {
        out.extend(now.databases.iter().filter(|(k, v)| was.databases.get(k) != Some(v)).map(|(k, _)| (DATABASE, *k)));
    }
    // An object's ACL is a column of its row, there before and after it has one.
    if !was.acls.is(&now.acls) {
        let acls: BTreeSet<Row> = (items(&was.acls, &now.acls, |a| (a.class, a.oid, a.sub)).into_iter())
            .chain(items(&now.acls, &was.acls, |a| (a.class, a.oid, a.sub)))
            .filter(|a| a.class != REL)
            .map(|a| (a.class, a.oid))
            .collect();
        // (pg_parameter_acl has a row only for a parameter that has one.)
        out.extend(acls.into_iter().filter(|r| r.0 != PARAMETER_ACL || was.acls.iter().any(|a| (a.class, a.oid) == *r)));
    }
    if !was.members.is(&now.members) {
        out.extend(items(&was.members, &now.members, |m| m.oid).iter().map(|m| (AUTH_MEMBERS, m.oid)));
    }
    out.extend(items(&was.default_acls, &now.default_acls, |d| d.oid).iter().map(|d| (DEFACL, d.oid)));
    out.extend(items(&was.role_settings, &now.role_settings, |s| (s.role, s.database.clone())).iter().map(|s| (ROLE_SETTING, setting_key(s.role, s.database.as_deref()))));
    out
}

/// What names a role's settings (in `database`): no oid does.
pub fn setting_key(role: u32, database: Option<&str>) -> u32 {
    let mut h = 0x811c_9dc5u32 ^ role;
    for b in database.unwrap_or("").bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    h
}

/// Whether `class` is one of the cluster's own catalogs.
pub fn shared(class: u32) -> bool {
    matches!(class, ROLE | AUTH_MEMBERS | DATABASE | TABLESPACE | SUBSCRIPTION | ROLE_SETTING | PARAMETER_ACL)
}

/// Whether `c` has the row (of a class whose rows a command can find deleted under it).
pub fn there(c: &Catalog, (class, oid): Row) -> bool {
    match class {
        // (What initdb made isn't in every one of these maps, and can't be dropped.)
        _ if oid < super::FIRST_USER_OID => true,
        PROC => c.functions.contains_key(&oid),
        TYPE => c.enums.contains_key(&oid) || c.composites.contains_key(&oid) || c.domains.contains_key(&oid) || c.ranges.contains_key(&oid) || c.base_types.contains_key(&oid),
        NAMESPACE => c.schemas.contains_key(&oid),
        ROLE => c.roles.contains_key(&oid),
        SERVER => c.servers.contains_key(&oid),
        FDW => c.fdws.contains_key(&oid),
        USER_MAPPING => c.user_mappings.contains_key(&oid),
        PUBLICATION => c.publications.contains_key(&oid),
        STATEXT => c.statistics.contains_key(&oid),
        TSCONFIG | TSCONFIG_MAP => c.ts_configs.contains_key(&oid),
        COLLATION => c.collations.contains_key(&oid),
        TSDICT => c.ts_dicts.contains_key(&oid),
        AM => c.access_methods.contains_key(&oid),
        OPERATOR => c.operators.contains_key(&oid),
        OPFAMILY => c.opfamilies.contains_key(&oid),
        OPCLASS => c.opclasses.contains_key(&oid),
        LANGUAGE => c.languages.contains_key(&oid),
        CONVERSION => c.conversions.contains_key(&oid),
        EVENT_TRIGGER => c.event_triggers.contains_key(&oid),
        CONSTRAINT => c.domains.values().any(|d| d.con_oids.iter().any(|x| x.1 == oid)),
        AUTH_MEMBERS => c.members.iter().any(|m| m.oid == oid),
        _ => true,
    }
}
