//! Bare names of users' objects in definitions older builds stored.
//!
//! A stored definition names the user's objects with their schemas (`session::ddl::stored`). Until
//! names format 1 some were stored as written: routines' argument defaults, columns' defaults of
//! views, domains' defaults, operators in rule conditions. Such a name was (and is) looked for along
//! the search path of whoever uses the object. Opening a database of before gives each the schema of
//! the object with its name, when there is one its author can be taken to have meant: one that the
//! definition's owner or a superuser owns, in one schema. Any other role's never counts: it would
//! become part of someone else's rule for good. What stays bare is reported.

use super::Catalog;
use crate::sql::binder::ast;
use crate::sql::binder::pin::is_pinned;
use pg_query::NodeEnum as E;
use pg_query::protobuf as pb;
use std::sync::Arc;

/// `Catalog::names_format` this build writes.
pub const NAMES_FORMAT: u32 = 1;

fn string(s: &str) -> pb::Node {
    pb::Node { node: Some(E::String(pb::String { sval: s.into() })) }
}

/// Which of the objects with a name is meant.
enum Meant {
    /// No user's object has the name.
    None,
    /// The one in this schema.
    In(u32),
    /// Several, or one beside another role's in its schema (a call could take that one).
    Several,
    /// Only other roles'.
    Others,
}

/// `objects`: (schema, owner). `trusted`: an owner whose object the definition may mean.
fn meant(objects: impl Iterator<Item = (u32, u32)>, trusted: &dyn Fn(u32) -> bool) -> Meant {
    let mut schemas: std::collections::BTreeMap<u32, (bool, bool)> = Default::default();
    for (schema, owner) in objects {
        let s = schemas.entry(schema).or_default();
        *(if trusted(owner) { &mut s.0 } else { &mut s.1 }) = true;
    }
    let mut own = schemas.iter().filter(|s| s.1.0);
    match (own.next(), own.next()) {
        (Some((s, (_, false))), None) => Meant::In(*s),
        (Some(_), _) => Meant::Several,
        (None, _) if schemas.is_empty() => Meant::None,
        (None, _) => Meant::Others,
    }
}

/// The names of `sql`, a definition of role `owner`'s, that have no schema and are no built-in's
/// given one. `unclear`: those left, and those that are a built-in's and a user's.
fn resolved(cat: &Catalog, owner: u32, sql: &str, unclear: &mut Vec<String>) -> Option<String> {
    let trusted = |role: u32| role == owner || cat.is_superuser(role);
    let mut n = ast::parse_expr(sql).ok()?;
    let mut changed = false;
    let mut fix = |names: &mut Vec<pb::Node>, find: &dyn Fn(&str) -> Meant| {
        let pinned = is_pinned(names);
        if names.len() != 1 && !pinned {
            return;
        }
        let Some(name) = ast::names(names).pop() else { return };
        match find(&name) {
            Meant::In(s) if !pinned => {
                names.insert(0, string(cat.schema_name(s)));
                changed = true;
            }
            Meant::None => {}
            Meant::Others if pinned => {}
            _ if !unclear.contains(&name) => unclear.push(name),
            _ => {}
        }
    };
    let functions = |n: &str| meant(cat.functions_named(n).map(|f| (f.schema, f.owner)), &trusted);
    let operators = |n: &str| meant(cat.operators.values().filter(|o| o.name == n).map(|o| (o.schema, o.owner)), &trusted);
    let types = |n: &str| {
        let all = (cat.enums.values().filter(|t| t.name == n).map(|t| (t.schema, t.owner)))
            .chain(cat.domains.values().filter(|t| t.name == n).map(|t| (t.schema, t.owner)))
            .chain(cat.composites.values().filter(|t| t.name == n).map(|t| (t.schema, t.owner)))
            .chain(cat.ranges.values().filter(|t| t.name == n).map(|t| (t.schema, t.owner)))
            .chain(cat.base_types.values().filter(|t| *t.ty.name == *n).map(|t| (t.ty.schema, t.owner)));
        meant(all, &trusted)
    };
    crate::sql::nodewalk::node(&mut n, &mut |n| match &mut n.node {
        Some(E::FuncCall(f)) => fix(&mut f.funcname, &functions),
        Some(E::AExpr(a)) if a.kind == pb::AExprKind::AexprOp as i32 => fix(&mut a.name, &operators),
        Some(E::TypeCast(c)) => {
            // (With an empty path only a built-in type is found.)
            let users = |t: &&mut pb::TypeName| crate::sql::binder::type_from_names(cat, &[], &ast::names(&t.names), -1).is_err();
            if let Some(t) = c.type_name.as_mut().filter(users) {
                fix(&mut t.names, &types)
            }
        }
        _ => {}
    });
    if !changed {
        return None;
    }
    ast::deparse_expr(&n).ok()
}

/// Give the bare names their schemas; the objects some of whose names are unclear, with those.
pub(crate) fn resolve(cat: &mut Catalog) -> Vec<(String, Vec<String>)> {
    let mut left = Vec::new();
    let was = cat.clone();
    let mut fix = |what: &dyn Fn() -> String, owner: u32, texts: &mut dyn Iterator<Item = &mut String>| {
        let (mut unclear, mut changed) = (Vec::new(), false);
        for t in texts {
            if let Some(new) = resolved(&was, owner, t, &mut unclear) {
                *t = new;
                changed = true;
            }
        }
        if !unclear.is_empty() {
            left.push((what(), unclear));
        }
        changed
    };
    let named = |schema: u32, name: &str| format!("{}.{}", super::quote_ident(was.schema_name(schema)), super::quote_ident(name));
    for f in was.functions.values().filter(|f| f.defaults.iter().any(Option::is_some)) {
        let mut f = (**f).clone();
        let what = format!("function {}", named(f.schema, &f.name));
        if fix(&|| what.clone(), f.owner, &mut f.defaults.iter_mut().flatten()) {
            cat.functions.insert(f.oid, Arc::new(f));
        }
    }
    for v in was.views.values().filter(|v| v.defaults.iter().any(Option::is_some)) {
        let mut v = (**v).clone();
        let what = format!("view {}", named(v.schema, &v.name));
        if fix(&|| what.clone(), v.owner, &mut v.defaults.iter_mut().flatten()) {
            cat.put_view(v);
        }
    }
    for d in was.domains.values().filter(|d| d.default.is_some()) {
        let mut d = (**d).clone();
        let what = format!("domain {}", named(d.schema, &d.name));
        if fix(&|| what.clone(), d.owner, &mut d.default.iter_mut()) {
            cat.domains.insert(d.oid, Arc::new(d));
        }
    }
    for r in was.rules.values().filter(|r| r.qual.is_some()) {
        let mut r = (**r).clone();
        // (A rule is its relation's owner's.)
        let Some((on, owner)) = (was.tables.get(&r.table).map(|t| (named(t.schema, &t.name), t.owner)))
            .or_else(|| was.views.get(&r.table).map(|v| (named(v.schema, &v.name), v.owner)))
        else {
            continue;
        };
        let what = format!("rule {} on {on}", super::quote_ident(&r.name));
        if fix(&|| what.clone(), owner, &mut r.qual.iter_mut()) {
            cat.rules.insert(r.oid, Arc::new(r));
        }
    }
    left
}
