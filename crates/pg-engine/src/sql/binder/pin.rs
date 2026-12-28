//! Stored definitions keep the objects they were made with.
//!
//! PostgreSQL stores the oids of the functions, operators, types and collations a view, policy,
//! CHECK, default, rule, trigger condition or SQL-standard body uses. The engine stores text: a
//! user's objects are named with their schema when the definition is made
//! (`ddl::stored::qualify_text`), built-in ones by their bare name. Bound under the search path
//! of whoever uses the object, a bare name could find that user's function, and so switch off
//! a policy someone else wrote. So a stored text is read with every built-in object it names
//! named in pg_catalog: `ast::parse_expr`, `ast::parse_stmt` and `parse::parse_body` do this to
//! the tree they keep, once per text.
//!
//! Operators a construct implies (`IN`, `BETWEEN`, `IS DISTINCT FROM`, `NULLIF`, `CASE x WHEN`,
//! `JOIN ... USING`) have no name to give a schema: their nodes are marked, and
//! `Binder::implied_ops` looks only in the operands' own types' schemas (an extension type's
//! `=`) and pg_catalog.
//!
//! (A built-in type's bare name is that type whatever the path, `types::type_from_names`.)
//!
//! What a statement writes is a tree (its names found by the search path), never a stored text:
//! `Ddl::store_expr` and its kin (`session::ddl::stored`) bind it once and make the text the
//! catalog keeps, before anything can evaluate it. So every text in the catalog, also in the one
//! a running DDL statement is changing, is a stored one, and is read pinned.

use super::ast::{self, names};
use pg_query::NodeEnum as E;
use pg_query::protobuf as pb;
use std::borrow::Cow;

/// The schema name `pin` puts before a bare one: `names` reads it as `pg_catalog`, `unpinned`
/// takes it out again.
fn schema() -> pb::Node {
    pb::Node { node: Some(E::BitString(pb::BitString { bsval: "pg_catalog".into() })) }
}

/// `FuncCall.funcformat` of a call a stored text makes (no raw tree has it): literals it
/// reads as reg* types name built-in objects too.
pub(crate) const STORED_CALL: i32 = 77;
/// `CaseExpr.casecollid` and `JoinExpr.rtindex` (unset in raw trees) of a stored one.
pub(crate) const STORED: u32 = 11;

/// `name` -> `pg_catalog.name`, when it has no schema.
fn qualify(names: &mut Vec<pb::Node>) {
    if names.len() == 1 {
        names.insert(0, schema());
    }
}

/// Whether `pin` gave these names their schema.
pub(crate) fn is_pinned(names: &[pb::Node]) -> bool {
    matches!(names, [pb::Node { node: Some(E::BitString(_)) }, ..])
}

fn single(names: &[pb::Node]) -> Option<&str> {
    match names {
        [pb::Node { node: Some(E::String(s)) }] => Some(&s.sval),
        _ => None,
    }
}

pub(crate) fn builtin_function(name: &str) -> bool {
    use crate::sql::func::{function_exists, monitor::INFORMATION_SCHEMA_FUNCS};
    !INFORMATION_SCHEMA_FUNCS.contains(&name)
        && (function_exists(name) || crate::exec::agg::is_aggregate(name) || super::expr::is_window_function(name))
}

fn builtin_operator(name: &str) -> bool {
    let r = crate::sql::func::registry();
    r.binops.contains_key(name) || r.prefix.contains_key(name)
}

/// The built-in object a reg* type's literal names without a schema: its name with one.
pub(crate) fn builtin_reg(ty: &str, name: &str) -> Option<String> {
    use crate::types::tsearch::config::{builtin_configs, builtin_dicts};
    let builtin = match ty {
        "regclass" => crate::catalog::system::SysTable::lookup(Some("pg_catalog"), name, &[]).is_some(),
        "regproc" => builtin_function(name),
        // (Its name, then its arguments.)
        "regprocedure" | "regoperator" => {
            let (f, args) = name.split_at(name.find('(')?);
            let f = f.trim();
            let known = if ty == "regprocedure" { builtin_function(f) } else { builtin_operator(f) };
            return known.then(|| format!("pg_catalog.{f}{args}"));
        }
        "regoper" => return builtin_operator(name).then(|| format!("pg_catalog.{name}")),
        "regconfig" => builtin_configs().iter().any(|c| c.name == name),
        "regdictionary" => builtin_dicts().iter().any(|d| d.name == name),
        _ => false,
    };
    builtin.then(|| format!("pg_catalog.{}", crate::catalog::quote_ident(name)))
}

/// A literal cast to a reg* type (`'english'::regconfig`): a built-in object's name.
fn reg_literal(c: &mut pb::TypeCast) {
    let Some(ty) = c.type_name.as_ref().and_then(|t| names(&t.names).pop()) else { return };
    let Some(E::AConst(k)) = c.arg.as_deref_mut().and_then(|a| a.node.as_mut()) else { return };
    let Some(pb::a_const::Val::Sval(s)) = &mut k.val else { return };
    if let Some(name) = builtin_reg(&ty, &s.sval) {
        s.sval = name;
    }
}

/// Name the built-in objects of a stored text's tree in pg_catalog.
pub(crate) fn pin(stmts: &mut [pb::RawStmt]) {
    for raw in stmts {
        if let Some(n) = raw.stmt.as_deref_mut() {
            pin_node(n);
        }
    }
}

fn pin_node(root: &mut pb::Node) {
    crate::sql::nodewalk::node(root, &mut |n| {
        let Some(e) = &mut n.node else { return };
        match e {
            E::FuncCall(f) => {
                if single(&f.funcname).is_some_and(builtin_function) {
                    qualify(&mut f.funcname);
                }
                if f.funcformat != pb::CoercionForm::CoerceSqlSyntax as i32 {
                    f.funcformat = STORED_CALL;
                }
            }
            E::AExpr(a) => {
                use pb::AExprKind as K;
                let implied = matches!(
                    K::try_from(a.kind),
                    Ok(K::AexprDistinct | K::AexprNotDistinct | K::AexprNullif | K::AexprIn | K::AexprLike | K::AexprIlike
                        | K::AexprSimilar | K::AexprBetween | K::AexprNotBetween | K::AexprBetweenSym | K::AexprNotBetweenSym)
                );
                if implied || single(&a.name).is_some_and(builtin_operator) {
                    qualify(&mut a.name);
                }
            }
            E::SubLink(s) => {
                // (`x IN (SELECT ...)` has no operator name.)
                if s.oper_name.is_empty() && s.sub_link_type == pb::SubLinkType::AnySublink as i32 {
                    s.oper_name = vec![schema(), pb::Node { node: Some(E::String(pb::String { sval: "=".into() })) }];
                    s.sub_link_id = STORED as i32;
                } else if single(&s.oper_name).is_some_and(builtin_operator) {
                    qualify(&mut s.oper_name);
                }
            }
            E::SortBy(s) if single(&s.use_op).is_some_and(builtin_operator) => qualify(&mut s.use_op),
            E::CaseExpr(c) => c.casecollid = STORED,
            E::JoinExpr(j) => j.rtindex = STORED as i32,
            E::TypeCast(c) => reg_literal(c),
            E::CollateClause(c) if single(&c.collname).is_some_and(|n| crate::catalog::system::collation_oid(n).is_some()) => {
                qualify(&mut c.collname);
            }
            _ => {}
        }
    });
}

/// `n` as written: what `pin` put into its tree taken out, for printing it.
pub(crate) fn unpinned(n: &pb::Node) -> Cow<'_, pb::Node> {
    let marked = crate::sql::nodewalk::any(n, &mut |n| match &n.node {
        Some(E::FuncCall(f)) => f.funcformat == STORED_CALL,
        Some(E::AExpr(a)) => is_pinned(&a.name),
        Some(E::SubLink(s)) => is_pinned(&s.oper_name),
        Some(E::SortBy(s)) => is_pinned(&s.use_op),
        Some(E::CollateClause(c)) => is_pinned(&c.collname),
        Some(E::CaseExpr(c)) => c.casecollid == STORED,
        Some(E::JoinExpr(j)) => j.rtindex == STORED as i32 || ast::natural(j) && !j.is_natural,
        _ => false,
    });
    if !marked {
        return Cow::Borrowed(n);
    }
    let mut n = n.clone();
    let clear = |names: &mut Vec<pb::Node>| {
        if is_pinned(names) {
            names.remove(0);
        }
    };
    crate::sql::nodewalk::node(&mut n, &mut |n| match &mut n.node {
        Some(E::FuncCall(f)) => {
            clear(&mut f.funcname);
            if f.funcformat == STORED_CALL {
                f.funcformat = pb::CoercionForm::CoerceExplicitCall as i32;
            }
        }
        Some(E::AExpr(a)) => clear(&mut a.name),
        Some(E::SubLink(s)) => {
            clear(&mut s.oper_name);
            if s.sub_link_id == STORED as i32 {
                (s.sub_link_id, s.oper_name) = (0, Vec::new());
            }
        }
        Some(E::SortBy(s)) => clear(&mut s.use_op),
        Some(E::CollateClause(c)) => clear(&mut c.collname),
        Some(E::CaseExpr(c)) => c.casecollid = 0,
        Some(E::JoinExpr(j)) => {
            j.rtindex = 0;
            ast::store_mark(j);
        }
        _ => {}
    });
    Cow::Owned(n)
}

#[cfg(test)]
mod tests {
    use crate::sql::binder::ast;

    /// Every built-in name of a stored text gets its schema, and the tree prints as written.
    #[test]
    fn a_pinned_tree_prints_as_written() {
        for sql in [
            "lower(a) || upper('x')",
            "a = ANY (b) AND a <> ALL (ARRAY[1, 2])",
            "a IN (1, 2) AND a NOT IN (SELECT 1) AND a BETWEEN 1 AND 2 AND a NOT BETWEEN SYMMETRIC 1 AND 2",
            "a IS DISTINCT FROM b AND NULLIF(a, b) IS NULL AND a LIKE 'x' AND a ILIKE 'y'",
            "CASE a WHEN 1 THEN 'one' ELSE max(b) OVER (ORDER BY c USING <) END",
            "'english'::regconfig, 'lower(text)'::regprocedure, a COLLATE \"C\"",
            "EXTRACT(year FROM a), a AT TIME ZONE 'UTC', OVERLAY(a PLACING 'x' FROM 1)",
            "public.lower(a) OPERATOR(public.=) 1, nosuch(a) === 2",
            "(SELECT count(*) FROM t JOIN u USING (id) WHERE t.a = u.a)",
        ] {
            let text = format!("SELECT {sql}");
            let written = ast::deparse_stmt(&crate::sql::parse::parse(&text).unwrap().remove(0).stmt.unwrap()).unwrap();
            let pinned = ast::parse_stmt(&text).unwrap();
            assert_eq!(ast::deparse_stmt(&pinned).unwrap().replace("pg_catalog.lower(text)", "lower(text)").replace("'pg_catalog.english'", "'english'"), written);
            let bare = format!("{pinned:?}");
            for name in ["sval: \"lower\"", "sval: \"=\"", "sval: \"<>\"", "sval: \"max\""] {
                for (i, _) in bare.match_indices(name) {
                    let before = &bare[i.saturating_sub(120)..i];
                    assert!(before.contains("pg_catalog") || before.contains("public"), "{sql}: {name} in {before}");
                }
            }
        }
    }
}
