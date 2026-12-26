//! The accounts as tables to read: the family of `mysql.user`, and information_schema's about
//! privileges and roles. Whoever may not read the schema `mysql` finds their own rows and no others.

use super::account::{Account, Known};
use super::privilege::Privileges as P;
use super::rights::Rights;
use super::show::json;
use crate::catalog::Table;
use mysql_types::{Row, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

fn s(v: impl AsRef<str>) -> Value {
    Value::str(v.as_ref())
}

fn yes(b: bool) -> Value {
    s(if b { "YES" } else { "NO" })
}

fn y(b: bool) -> Value {
    s(if b { "Y" } else { "N" })
}

/// The rows of a table, if it is one of these.
pub fn rows(known: &Known, rights: &Rights, t: &Table) -> Option<Vec<Row>> {
    let mut all: Vec<Arc<Account>> = known.accounts.values().cloned().collect();
    if known.get(&rights.who).is_none() {
        all.push(rights.account().clone());
    }
    if !rights.sees_accounts() {
        all.retain(|a| a.who == rights.who);
    }
    // As the server keeps them.
    all.sort_by(|a, b| (&a.who.host, &a.who.user).cmp(&(&b.who.host, &b.who.user)));
    let mut out = Vec::new();
    // Who and when isn't kept.
    let (grantor, when) = (s(""), Value::Timestamp(0));
    match (t.schema.as_str(), t.name.as_str()) {
        ("mysql", "user") => out.extend(all.iter().map(|a| t.columns.iter().map(|c| user_column(a, &c.name, c.nullable, c.ty.kind == "int")).collect())),
        ("mysql", "db") => for a in &all {
            out.extend(a.grants.schemas.iter().map(|(db, p)| t.columns.iter().map(|c| match c.name.as_str() {
                "Host" => s(&a.who.host),
                "User" => s(&a.who.user),
                "Db" => s(db),
                name => y(P::of_column(name).is_some_and(|c| p.has(c))),
            }).collect()));
        },
        ("mysql", "tables_priv") => for (a, db, name, g) in tables(&all) {
            let columns = g.columns.values().fold(P::NONE, |a, p| a | *p);
            out.push(vec![s(&a.who.host), s(db), s(&a.who.user), s(name), grantor.clone(), when.clone(), s(g.all.members()), s(columns.members())]);
        },
        ("mysql", "columns_priv") => for (a, db, name, g) in tables(&all) {
            out.extend(g.columns.iter().map(|(c, p)| vec![s(&a.who.host), s(db), s(&a.who.user), s(name), s(c), when.clone(), s(p.members())]));
        },
        ("mysql", "procs_priv") => for a in &all {
            out.extend(a.grants.routines.iter().map(|r| {
                let kind = if r.function { "FUNCTION" } else { "PROCEDURE" };
                vec![s(&a.who.host), s(&r.schema), s(&a.who.user), s(&r.name), s(kind), grantor.clone(), s(r.privileges.members()), when.clone()]
            }));
        },
        ("mysql", "global_grants") => for a in &all {
            out.extend(a.grants.dynamic.iter().map(|(d, grant)| vec![s(&a.who.user), s(&a.who.host), s(d), y(*grant)]));
        },
        ("mysql", "role_edges") => {
            for a in &all {
                out.extend(a.roles.iter().map(|(r, admin)| vec![s(&r.host), s(&r.user), s(&a.who.host), s(&a.who.user), y(*admin)]));
            }
            out.sort_by_key(|r: &Row| r[..4].iter().map(|v| v.as_bytes().map(|b| b.to_vec())).collect::<Vec<_>>());
        }
        ("mysql", "default_roles") => for a in &all {
            out.extend(a.default_roles.iter().map(|r| vec![s(&a.who.host), s(&a.who.user), s(&r.host), s(&r.user)]));
        },

        ("information_schema", "USER_PRIVILEGES") => for a in &all {
            let grant = a.grants.global.has(P::GRANT);
            out.extend(names(a.grants.global).into_iter().map(|p| vec![s(a.who.quoted()), s("def"), s(p), yes(grant)]));
            out.extend(a.grants.dynamic.iter().map(|(d, grant)| vec![s(a.who.quoted()), s("def"), s(d), yes(*grant)]));
        },
        ("information_schema", "SCHEMA_PRIVILEGES") => for a in &all {
            for (db, p) in &a.grants.schemas {
                out.extend(names(*p).into_iter().map(|n| vec![s(a.who.quoted()), s("def"), s(db), s(n), yes(p.has(P::GRANT))]));
            }
        },
        ("information_schema", "TABLE_PRIVILEGES") => for (a, db, name, g) in tables(&all).filter(|t| !t.3.all.is_empty()) {
            out.extend(names(g.all).into_iter().map(|n| vec![s(a.who.quoted()), s("def"), s(db), s(name), s(n), yes(g.all.has(P::GRANT))]));
        },
        ("information_schema", "COLUMN_PRIVILEGES") => for (a, db, name, g) in tables(&all) {
            for (c, p) in &g.columns {
                out.extend(p.names().map(|n| vec![s(a.who.quoted()), s("def"), s(db), s(name), s(c), s(n), yes(g.all.has(P::GRANT))]));
            }
        },
        ("information_schema", "USER_ATTRIBUTES") => out.extend(all.iter().map(|a| {
            vec![s(&a.who.user), s(&a.who.host), a.attributes.as_ref().map_or(Value::Null, |m| s(json(m)))]
        })),
        ("information_schema", "APPLICABLE_ROLES" | "ADMINISTRABLE_ROLE_AUTHORIZATIONS") => {
            let only_mine = t.name != "APPLICABLE_ROLES";
            let (mut seen, mut next) = (BTreeSet::new(), vec![rights.account().clone()]);
            while let Some(a) = next.pop() {
                for (r, admin) in &a.roles {
                    let Some(role) = known.get(r) else { continue };
                    if *admin || !only_mine {
                        let default = rights.account().default_roles.contains(r);
                        out.push(vec![
                            s(&rights.who.user), s(&rights.who.host), s(&a.who.user), s(&a.who.host), s(&r.user), s(&r.host),
                            yes(*admin), yes(default), yes(known.is_mandatory(r)),
                        ]);
                    }
                    if seen.insert(r.clone()) {
                        next.push(role.clone());
                    }
                }
            }
        }
        ("information_schema", "ENABLED_ROLES") => {
            let default = &rights.account().default_roles;
            out.extend(known.closure(rights.roles.iter().cloned()).iter().map(|r| {
                vec![s(&r.who.user), s(&r.who.host), yes(default.contains(&r.who)), yes(known.is_mandatory(&r.who))]
            }));
        }
        ("information_schema", "ROLE_TABLE_GRANTS") => for (r, db, name, g) in tables(&known.closure(rights.roles.iter().cloned())).filter(|t| !t.3.all.is_empty()) {
            out.push(vec![Value::Null, Value::Null, s(&r.who.user), s(&r.who.host), s("def"), s(db), s(name), s((g.all - P::GRANT).members()), yes(g.all.has(P::GRANT))]);
        },
        ("information_schema", "ROLE_COLUMN_GRANTS") => for (r, db, name, g) in tables(&known.closure(rights.roles.iter().cloned())) {
            out.extend(g.columns.iter().map(|(c, p)| {
                vec![Value::Null, Value::Null, s(&r.who.user), s(&r.who.host), s("def"), s(db), s(name), s(c), s(p.members()), yes(g.all.has(P::GRANT))]
            }));
        },
        ("information_schema", "ROLE_ROUTINE_GRANTS") => for a in known.closure(rights.roles.iter().cloned()) {
            out.extend(a.grants.routines.iter().map(|r| vec![
                Value::Null, Value::Null, s(&a.who.user), s(&a.who.host), s("def"), s(&r.schema), s(&r.name), s("def"), s(&r.schema), s(&r.name),
                s((r.privileges - P::GRANT).members()), yes(r.privileges.has(P::GRANT)),
            ]));
        },
        _ => return None,
    }
    Some(out)
}

/// `USAGE` when there is none.
fn names(p: P) -> Vec<&'static str> {
    let own = p - P::GRANT;
    if own.is_empty() { vec!["USAGE"] } else { own.names().collect() }
}

fn tables(all: &[Arc<Account>]) -> impl Iterator<Item = (&Account, &String, &String, &super::account::TableGrant)> {
    all.iter().flat_map(|a| a.grants.tables.iter().flat_map(move |(db, t)| t.iter().map(move |(name, g)| (&**a, db, name, g))))
}

fn user_column(a: &Account, column: &str, nullable: bool, number: bool) -> Value {
    if let Some(p) = P::of_column(column) {
        return y(a.grants.global.has(p));
    }
    match column {
        "Host" => s(&a.who.host),
        "User" => s(&a.who.user),
        "ssl_type" => s(if a.require_tls { "ANY" } else { "" }),
        "max_user_connections" => Value::UInt(a.max_user_connections as u64),
        "plugin" => s("caching_sha2_password"),
        // Never what checks a password.
        "authentication_string" => s(""),
        "password_expired" => y(a.expired),
        "password_last_changed" => Value::Timestamp(a.password_ms / 1000 * 1_000_000),
        "password_lifetime" => a.lifetime_days.map_or(Value::Null, |d| Value::UInt(d as u64)),
        "account_locked" => y(a.locked),
        "User_attributes" => attributes(a).map_or(Value::Null, s),
        _ if nullable => Value::Null,
        _ if number => Value::UInt(0),
        _ => s(""),
    }
}

fn attributes(a: &Account) -> Option<String> {
    let mut all = serde_json::Map::new();
    if let Some(m) = &a.attributes {
        all.insert("metadata".into(), m.clone().into());
    }
    if !a.grants.revoked.is_empty() {
        let list: Vec<_> = a.grants.revoked.iter().map(|(db, p)| serde_json::json!({ "Database": db, "Privileges": p.names().collect::<Vec<_>>() })).collect();
        all.insert("Restrictions".into(), list.into());
    }
    (!all.is_empty()).then(|| json(&all))
}
