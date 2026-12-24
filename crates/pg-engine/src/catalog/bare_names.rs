//! Bare names of users' objects in definitions older builds stored.
//!
//! A stored definition names the user's objects with their schemas (`session::ddl::stored`). Until
//! names format 1 some were stored as written: routines' argument defaults, columns' defaults of
//! views, domains' defaults, operators in rule conditions. Such a name was (and is) looked for along
//! the search path of whoever uses the object. Opening a database of before gives each the schema of
//! the only object with its name; with several, nobody can tell any more which one its author meant,
//! and it is reported.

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

/// The only one of `schemas`.
fn only(schemas: impl Iterator<Item = u32>) -> Option<Option<u32>> {
    let mut s: Vec<u32> = schemas.collect();
    s.sort_unstable();
    s.dedup();
    match s[..] {
        [] => None,
        [one] => Some(Some(one)),
        _ => Some(None),
    }
}

/// The names of `sql` that have no schema and are no built-in's given one. `unclear`: those that
/// could be several objects', or a built-in's and a user's.
fn resolved(cat: &Catalog, sql: &str, unclear: &mut Vec<String>) -> Option<String> {
    let mut n = ast::parse_expr(sql).ok()?;
    let mut changed = false;
    let mut fix = |names: &mut Vec<pb::Node>, schemas: &dyn Fn(&str) -> Option<Option<u32>>| {
        let pinned = is_pinned(names);
        if names.len() != 1 && !pinned {
            return;
        }
        let Some(name) = ast::names(names).pop() else { return };
        match schemas(&name) {
            Some(Some(s)) if !pinned => {
                names.insert(0, string(cat.schema_name(s)));
                changed = true;
            }
            Some(_) if !unclear.contains(&name) => unclear.push(name),
            _ => {}
        }
    };
    let functions = |n: &str| only(cat.functions_named(n).map(|f| f.schema));
    let operators = |n: &str| only(cat.operators.values().filter(|o| o.name == n).map(|o| o.schema));
    let types = |n: &str| {
        only((cat.enums.values().filter(|t| t.name == n).map(|t| t.schema))
            .chain(cat.domains.values().filter(|t| t.name == n).map(|t| t.schema))
            .chain(cat.composites.values().filter(|t| t.name == n).map(|t| t.schema))
            .chain(cat.ranges.values().filter(|t| t.name == n).map(|t| t.schema))
            .chain(cat.base_types.values().filter(|t| *t.ty.name == *n).map(|t| t.ty.schema)))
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
    let mut fix = |what: &dyn Fn() -> String, texts: &mut dyn Iterator<Item = &mut String>| {
        let (mut unclear, mut changed) = (Vec::new(), false);
        for t in texts {
            if let Some(new) = resolved(&was, t, &mut unclear) {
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
        if fix(&|| what.clone(), &mut f.defaults.iter_mut().flatten()) {
            cat.functions.insert(f.oid, Arc::new(f));
        }
    }
    for v in was.views.values().filter(|v| v.defaults.iter().any(Option::is_some)) {
        let mut v = (**v).clone();
        let what = format!("view {}", named(v.schema, &v.name));
        if fix(&|| what.clone(), &mut v.defaults.iter_mut().flatten()) {
            cat.put_view(v);
        }
    }
    for d in was.domains.values().filter(|d| d.default.is_some()) {
        let mut d = (**d).clone();
        let what = format!("domain {}", named(d.schema, &d.name));
        if fix(&|| what.clone(), &mut d.default.iter_mut()) {
            cat.domains.insert(d.oid, Arc::new(d));
        }
    }
    for r in was.rules.values().filter(|r| r.qual.is_some()) {
        let mut r = (**r).clone();
        let on = (was.tables.get(&r.table).map(|t| named(t.schema, &t.name)))
            .or_else(|| was.views.get(&r.table).map(|v| named(v.schema, &v.name)))
            .unwrap_or_default();
        let what = format!("rule {} on {on}", super::quote_ident(&r.name));
        if fix(&|| what.clone(), &mut r.qual.iter_mut()) {
            cat.rules.insert(r.oid, Arc::new(r));
        }
    }
    left
}
