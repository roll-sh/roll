//! `pg_get_ruledef` of a CREATE RULE rule (`make_ruledef`): its event, WHERE condition and
//! actions, printed over OLD and NEW (a level enclosing the actions, whose columns show as
//! `old.x` / `new.x`).

use super::super::{NO_INDENT, RTABLES};
use super::{Nest, Nested, Views, keyword};
use crate::catalog::{Rule, quote_ident};
use crate::exec::ExecCtx;
use crate::sql::binder::rules::{RuleSource, expand_old_new_star};
use crate::sql::binder::{Binder, Clause, Level, Scope};
use pg_query::NodeEnum;
use std::sync::Arc;

/// The rule's definition; `pretty`: pg_get_ruledef(oid, true) (fewer parentheses, the
/// relation named as the search path shows it).
pub(in crate::sql::ruleutils) fn rule_def(ctx: &ExecCtx, r: &Rule, pretty: bool) -> Option<String> {
    // Names resolve on the session's search path (pg_rules runs over pg_catalog's).
    let child = ctx.refreshed();
    let ctx = &child;
    let cat = ctx.catalog();
    let (table, schema) = match (cat.tables.get(&r.table), cat.views.get(&r.table)) {
        (Some(t), _) => (t.clone(), t.schema),
        (None, Some(v)) => (v.as_table(), v.schema),
        _ => return None,
    };
    let rel = if pretty {
        cat.qualified_name(schema, &table.name, &ctx.search_path)
    } else {
        format!(
            "{}.{}",
            quote_ident(cat.schema_name(schema)),
            quote_ident(&table.name)
        )
    };
    let event = match r.event {
        '1' => "SELECT",
        '2' => "UPDATE",
        '3' => "INSERT",
        _ => "DELETE",
    };
    let mut out = format!(
        "CREATE RULE {} AS\n    ON {event} TO {rel}",
        quote_ident(&r.name)
    );
    let mut b = Binder::new(ctx, vec![]);
    if let Some(q) = &r.qual {
        // (The range table names are those of the first action: make_ruledef prints the condition in
        // its context, where its target's name is taken.)
        let used: Vec<String> = r
            .actions
            .first()
            .and_then(|a| a.look().ok())
            .and_then(|l| match l.kind() {
                Some(NodeEnum::InsertStmt(s)) => s.relation.clone(),
                Some(NodeEnum::UpdateStmt(s)) => s.relation.clone(),
                Some(NodeEnum::DeleteStmt(s)) => s.relation.clone(),
                _ => None,
            })
            .map(|rv| vec![rv.alias.map_or(rv.relname, |a| a.aliasname)])
            .unwrap_or_default();
        let text = match super::super::as_stored(ctx, &q.uses, &q.sql) {
            Some(t) => t,
            None => {
                let (node, mode) = q.look_expr().ok()?.apart();
                b.with_mode(mode, |b| Ok(qual_text(b, ctx, &table, r.event, &node, used, pretty))).0.ok()??
            }
        };
        out.push_str("\n   WHERE ");
        out.push_str(&text);
    }
    out.push_str(" DO ");
    if r.instead {
        out.push_str("INSTEAD ");
    }
    if r.actions.is_empty() {
        out.push_str("NOTHING;");
        return Some(out);
    }
    let mut texts = Vec::new();
    for a in &r.actions {
        if let Some(t) = super::super::as_stored(ctx, &a.uses, &a.sql) {
            texts.push(t);
            continue;
        }
        let (node, mode) = a.look().ok()?.apart();
        texts.push(b.with_mode(mode, |b| Ok(action_text(b, ctx, &table, &node, pretty))).0.ok()??);
    }
    // Appended as Postgres appends to one buffer: a keyword starting a new line trims the
    // spaces before it.
    let append = |out: &mut String, t: &str| {
        if t.starts_with('\n') {
            while out.ends_with(' ') {
                out.pop();
            }
        }
        out.push_str(t);
    };
    if texts.len() > 1 {
        out.push('(');
        for t in texts {
            append(&mut out, &t);
            // (pg_get_ruledef always indents: PRETTYFLAG_INDENT.)
            out.push_str(";\n");
        }
        out.push_str(");");
    } else {
        append(&mut out, &texts[0]);
        out.push(';');
    }
    Some(out)
}

/// The rule's condition and actions, each printed alone.
pub(in crate::sql::ruleutils) fn rule_parts(ctx: &ExecCtx, r: &Rule) -> (Option<String>, Vec<String>) {
    let cat = ctx.catalog();
    let table = cat.tables.get(&r.table).cloned().or_else(|| cat.views.get(&r.table).map(|v| v.as_table()));
    let mut b = Binder::new(ctx, vec![]);
    let mut part = |d: &crate::catalog::Def, qual: bool| {
        let shown = table.as_ref().and_then(|t| {
            let (n, mode) = if qual { d.look_expr() } else { d.look() }.ok()?.apart();
            b.with_mode(mode, |b| Ok(if qual { qual_text(b, ctx, t, r.event, &n, Vec::new(), false) } else { action_text(b, ctx, t, &n, false) })).0.ok()?
        });
        // (One that can't be told what it means: as it is.)
        shown.or_else(|| super::super::as_stored(ctx, &d.uses, &d.sql)).unwrap_or_else(|| super::super::unprintable().message.to_string())
    };
    (r.qual.as_ref().map(|q| part(q, true)), r.actions.iter().map(|a| part(a, false)).collect())
}

/// OLD and NEW as the parts of a rule on `table` print them.
fn old_new_names(table: &crate::catalog::Table) -> Vec<String> {
    ["old", "new"].iter().flat_map(|w| table.columns.iter().map(move |c| format!("{w}.{}", quote_ident(&c.name)))).collect()
}

/// A rule's WHERE. `used`: the range table names taken in its context.
fn qual_text<'b, 'a>(
    b: &mut Binder<'b, 'a>,
    ctx: &ExecCtx<'a>,
    table: &Arc<crate::catalog::Table>,
    event: char,
    node: &pg_query::protobuf::Node,
    used: Vec<String>,
    pretty: bool,
) -> Option<String> {
    b.deparse = true;
    b.want_sys = crate::sql::binder::mentions_sys_column(node, None);
    b.level().barrier = true;
    let names = old_new_names(table);
    let rels = (b.rule_scope(&RuleSource::none(table), false).ok()?.into_iter())
        .filter(|x| match event {
            '3' => x.alias == "new",
            '4' => x.alias == "old",
            _ => true,
        })
        .collect();
    b.level_of_its_own(Scope { rels }, |b| {
        let e = b.in_clause(Clause::Where, |b| {
            let e = b.bind_expr(node)?;
            b.coerce_bool(e, "WHERE")
        })?;
        if let Some(t) = super::super::deparse(&e, &names, ctx, pretty) {
            return Ok(Some(t));
        }
        // With a subquery: printed with the view printer, over OLD and NEW.
        let mut v = Views { b, ctx, pretty, wrap: 0, used, enclosing: vec![Vec::new()] };
        let level = super::ViewLevel { cols: names.clone(), qual: names.clone(), refs: vec!["old".into(), "new".into()], ..super::ViewLevel::default() };
        let mut buf = String::new();
        let _g = crate::scoped::set(&RTABLES, RTABLES.get() + 1, "ruleutils::RTABLES.rule_qual");
        // (The condition's level stays pushed: the subqueries bind again in it.)
        Ok(v.print(&level, super::STD, &mut buf, &[], |d| d.expr(&e, false)).map(|()| buf))
    })
    .ok()
    .flatten()
}

/// A rule's WHERE, or one of its actions, as it prints (`decisions::as_written` compares two).
pub(crate) fn rule_part_text<'b, 'a>(
    b: &mut Binder<'b, 'a>,
    ctx: &ExecCtx<'a>,
    table: &Arc<crate::catalog::Table>,
    event: char,
    qual: Option<&pg_query::protobuf::Node>,
    action: Option<&pg_query::protobuf::Node>,
) -> crate::Result<String> {
    let text = match (qual, action) {
        (Some(q), _) => qual_text(b, ctx, table, event, q, Vec::new(), false),
        (None, Some(a)) => action_text(b, ctx, table, a, false),
        (None, None) => None,
    };
    text.ok_or_else(|| crate::error::internal("a rule that doesn't print"))
}

/// One action of a rule.
fn action_text<'b, 'a>(
    b: &mut Binder<'b, 'a>,
    ctx: &ExecCtx<'a>,
    table: &Arc<crate::catalog::Table>,
    node: &pg_query::protobuf::Node,
    pretty: bool,
) -> Option<String> {
    b.deparse = true;
    b.want_sys = crate::sql::binder::mentions_sys_column(node, None);
    b.level().barrier = true;
    // A level whose OLD / NEW the action's below reads.
    let rels = b.rule_scope(&RuleSource::none(table), true).ok()?;
    b.level_of_its_own(Scope { rels }, |b| {
        b.levels.push(Level::new());
        let text = action_here(b, ctx, table, node, pretty);
        b.levels.pop();
        Ok(text)
    })
    .ok()
    .flatten()
}

fn action_here<'b, 'a>(
    b: &mut Binder<'b, 'a>,
    ctx: &ExecCtx<'a>,
    table: &Arc<crate::catalog::Table>,
    node: &pg_query::protobuf::Node,
    pretty: bool,
) -> Option<String> {
    let mut v = Views { b, ctx, pretty, wrap: 0, used: Vec::new(), enclosing: vec![Vec::new(), old_new_names(table)] };
    let mut node = node.clone();
    expand_old_new_star(&mut node, table);
    let mut buf = String::new();
    match node.node.as_ref()? {
        NodeEnum::InsertStmt(_) | NodeEnum::UpdateStmt(_) | NodeEnum::DeleteStmt(_) => {
            v.dml(&node, &mut buf, 0)?
        }
        NodeEnum::SelectStmt(_) => {
            let _g = crate::scoped::set(&RTABLES, RTABLES.get() + 1, "ruleutils::RTABLES.rule");
            v.query(&node, &mut buf, 0, &[], Nest::Action)?
        }
        NodeEnum::NotifyStmt(s) => {
            let mut indent = 0;
            if !NO_INDENT.get() {
                keyword(&mut buf, &mut indent, "", 0, super::STD, 1);
            }
            buf.push_str(&format!("NOTIFY {}", quote_ident(&s.conditionname)));
            if !s.payload.is_empty() {
                buf.push_str(&format!(", '{}'", s.payload.replace('\'', "''")));
            }
        }
        _ => return None,
    }
    Some(buf)
}

/// `bind_every_way` of a rule's condition or action (one of them).
#[allow(clippy::too_many_arguments)]
pub(crate) fn rule_every_way<'b, 'a>(
    ctx: &'b ExecCtx<'a>,
    cat: &Arc<crate::catalog::Catalog>,
    table: &Arc<crate::catalog::Table>,
    (event, instead): (char, bool),
    qual: Option<&pg_query::protobuf::Node>,
    action: Option<&pg_query::protobuf::Node>,
    mode: crate::sql::binder::decisions::Mode,
) -> crate::Result<crate::sql::binder::decisions::Mode> {
    let check = |b: &mut Binder<'b, 'a>| b.check_rule(table, event, qual, action.map_or(&[], std::slice::from_ref), instead).map(|_| ());
    let ways: [&dyn Fn(&mut Binder<'b, 'a>) -> crate::Result<()>; 5] = [
        &check,
        &|b| {
            b.unplanned = true;
            check(b)
        },
        &|b| {
            (b.deparse, b.deps) = (true, Some(Vec::new()));
            check(b)
        },
        &|b| b.fire_rule(table, event, qual, action),
        &|b| {
            if let Some(q) = qual {
                qual_text(b, ctx, table, event, q, Vec::new(), false);
            }
            if let Some(a) = action {
                action_text(b, ctx, table, a, false);
            }
            Ok(())
        },
    ];
    super::super::run_ways(ctx, cat, &ways, mode)
}
