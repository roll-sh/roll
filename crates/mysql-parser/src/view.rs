//! What the server makes of a view's query before it keeps it, as far as the text alone decides:
//! conditions are compared with 0 (`WHERE a` is `(0 <> a)`), NOT is pushed inward, comparisons of rows
//! are taken apart, and what a view can't have is dropped.
//!
//! Names are the binder's: it says every column's table, resolves `*`, and puts `ON` for `USING` and
//! `NATURAL`. Three things need types, which only the engine knows: the character set that `CAST(x AS
//! CHAR)` takes from the connection, the digits of `TIME(x)` and `TIMESTAMP(x)` (which the server prints
//! as casts), and those of `JSON_VALUE` without RETURNING.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::parser::binary;

/// Rewrites a view's query, and all that is in it, as the server keeps it.
pub fn canonical(view: &mut Query) {
    query(view);
    let mut first = &mut view.body;
    while let QueryBody::SetOperation(operation) = first {
        first = &mut operation.first;
    }
    if let QueryBody::Select(select) = first {
        name_columns(&mut select.items);
    }
}

/// A view's columns need names of their own that can be a table's: where an expression's text can't,
/// or another column has it, the server makes one up.
fn name_columns(items: &mut [SelectItem]) {
    let mut taken: HashSet<String> = HashSet::with_capacity(items.len());
    // How often a made-up name was wanted: `Name_exp_1`, `Name_exp_1_1`, `Name_exp_1_2`.
    let mut wanted: HashMap<String, usize> = HashMap::new();
    for (i, item) in items.iter_mut().enumerate() {
        let SelectItem::Expr { expr, alias, name } = item else { continue };
        if alias.is_none() && !matches!(expr.kind, ExprKind::Column(_)) {
            let has = |name: &str| taken.contains(&name.to_lowercase());
            let fits = !name.is_empty() && name.chars().count() <= 64 && !name.ends_with(char::is_whitespace);
            if !fits || has(name) {
                let made = if fits { format!("Name_exp_{name}") } else { format!("Name_exp_{}", i + 1) };
                let next = wanted.entry(made.to_lowercase()).or_insert(0);
                let mut other = if *next == 0 { made.clone() } else { format!("{made}_{next}") };
                *next += 1;
                while has(&other) {
                    other = format!("{made}_{next}");
                    *next += 1;
                }
                *name = other;
            }
        }
        taken.insert(name.to_lowercase());
    }
}

fn query(query: &mut Query) {
    if let Some(with) = &mut query.with {
        with.tables.iter_mut().for_each(|t| self::query(&mut t.query));
    }
    query.locking.clear();
    body(&mut query.body);
    query.order_by.iter_mut().for_each(|o| value(&mut o.expr));
}

fn body(body: &mut QueryBody) {
    crate::deeper(|| body_here(body));
}

fn body_here(query: &mut QueryBody) {
    match query {
        QueryBody::Select(s) => select(s),
        QueryBody::Values(rows) => rows.iter_mut().flatten().for_each(value),
        QueryBody::Table(_) => {}
        QueryBody::Nested(query) => self::query(query),
        QueryBody::SetOperation(operation) => {
            body(&mut operation.first);
            operation.rest.iter_mut().for_each(|arm| body(&mut arm.body));
        }
    }
}

fn select(select: &mut Select) {
    // The server keeps those of indexes; they change no answer.
    select.hints.clear();
    select.options.calc_found_rows = false;
    select.options.no_cache = false;
    for item in &mut select.items {
        if let SelectItem::Expr { expr, .. } = item {
            // Only here does the server keep NOT EXISTS as it is.
            match &mut expr.kind {
                ExprKind::Not(inner) if matches!(inner.kind, ExprKind::Exists(_)) => value(inner),
                _ => value(expr),
            }
        }
    }
    select.from.iter_mut().for_each(table);
    select.filter.iter_mut().for_each(condition);
    select.group_by.iter_mut().for_each(value);
    select.having.iter_mut().for_each(condition);
    select.windows.iter_mut().for_each(|(_, spec)| spec.children_mut(&mut value));
}

fn table(table: &mut TableRef) {
    crate::deeper(|| table_here(table));
}

fn table_here(table_ref: &mut TableRef) {
    match &mut table_ref.kind {
        TableRefKind::Table(_) => {}
        TableRefKind::Derived { query, .. } => self::query(query),
        TableRefKind::JsonTable(json) => value(&mut json.doc),
        TableRefKind::List(tables) => tables.iter_mut().for_each(table),
        TableRefKind::Join(join) => {
            table(&mut join.left);
            table(&mut join.right);
            // The server knows left joins only.
            if join.kind == JoinKind::Right && !join.natural {
                std::mem::swap(&mut join.left, &mut join.right);
                join.kind = JoinKind::Left;
            }
            if let Some(JoinOn::On(on)) = &mut join.on {
                condition(on);
            }
        }
    }
}

/// An expression whose value is used.
pub fn value(expr: &mut Expr) {
    crate::deeper(|| value_here(expr));
}

fn value_here(expr: &mut Expr) {
    if let Some(query) = expr.query_mut() {
        self::query(query);
    }
    match &mut expr.kind {
        ExprKind::And(parts) | ExprKind::Or(parts) => {
            parts.iter_mut().for_each(condition);
            return flatten(expr);
        }
        ExprKind::Binary { op: BinaryOp::Xor, left, right } => {
            condition(left);
            return condition(right);
        }
        ExprKind::Not(inner) => {
            let mut inner = take(inner);
            negate(&mut inner);
            *expr = inner;
            return;
        }
        ExprKind::IsTruth { expr: inner, value: truth, not } => {
            if truth.is_none() {
                let not = *not;
                value(inner);
                let inner = Box::new(take(inner));
                expr.kind = ExprKind::IsNull { expr: inner, not };
                return;
            }
            return condition(inner);
        }
        _ => {}
    }
    expr.children_mut(&mut value);
    let zero = Expr { kind: ExprKind::Literal(Literal::Int(0)), span: expr.span };
    match &mut expr.kind {
        // `a IN (1)`
        ExprKind::InList { expr: left, list, not } if list.len() == 1 => {
            let op = if *not { BinaryOp::Ne } else { BinaryOp::Eq };
            let kind = binary(op, take(left), list.remove(0));
            expr.kind = kind;
            rows(expr);
        }
        ExprKind::Binary { .. } => rows(expr),
        // `= ANY` is IN, `<> ALL` is NOT IN.
        ExprKind::Quantified { op, all, left, query }
            if *op == BinaryOp::Eq && !*all || *op == BinaryOp::Ne && *all =>
        {
            let not = *all;
            let query = std::mem::replace(query, Box::new(empty_query(expr.span)));
            expr.kind = ExprKind::InQuery { expr: Box::new(take(left)), query, not };
        }
        ExprKind::Like { not, .. } if *not => {
            *not = false;
            expr.kind = ExprKind::Not(Box::new(take(expr)));
        }
        ExprKind::Func { name, args }
            if name.schema.is_none() && args.len() == 1 && matches!(name.name.name.as_str(), "round" | "week" | "yearweek") =>
        {
            args.push(zero);
        }
        ExprKind::Exists(query) => exists(query),
        _ => {}
    }
}

/// What became an AND within an AND is a part of it, and so for OR.
fn flatten(expr: &mut Expr) {
    let and = matches!(expr.kind, ExprKind::And(_));
    let (ExprKind::And(parts) | ExprKind::Or(parts)) = &mut expr.kind else { return };
    let same = |e: &Expr| if and { matches!(e.kind, ExprKind::And(_)) } else { matches!(e.kind, ExprKind::Or(_)) };
    if parts.iter().any(same) {
        *parts = std::mem::take(parts)
            .into_iter()
            .flat_map(|part| match part.kind {
                ExprKind::And(inner) if and => inner,
                ExprKind::Or(inner) if !and => inner,
                kind => vec![Expr { kind, span: part.span }],
            })
            .collect();
    }
}

/// `EXISTS (SELECT * …)` selects nothing.
fn exists(query: &mut Query) {
    if let QueryBody::Select(select) = &mut query.body
        && let [SelectItem::Wildcard { span, .. }] = select.items.as_slice()
    {
        let expr = Expr { kind: ExprKind::Literal(Literal::Int(1)), span: *span };
        select.items = vec![SelectItem::Expr { expr, alias: None, name: "1".to_owned() }];
    }
}

/// `(a, b) = (1, 2)` is `a = 1 AND b = 2`.
fn rows(expr: &mut Expr) {
    let ExprKind::Binary { op: op @ (BinaryOp::Eq | BinaryOp::Ne | BinaryOp::NullSafeEq), left, right } = &mut expr.kind
    else {
        return;
    };
    let op = *op;
    let (ExprKind::Row(left), ExprKind::Row(right)) = (&mut left.kind, &mut right.kind) else { return };
    if left.len() != right.len() {
        return;
    }
    let mut parts = Vec::with_capacity(left.len());
    for (left, right) in left.drain(..).zip(right.drain(..)) {
        let mut part = Expr { span: left.span, kind: binary(op, left, right) };
        crate::deeper(|| rows(&mut part));
        parts.push(part);
    }
    expr.kind = if op == BinaryOp::Ne { ExprKind::Or(parts) } else { ExprKind::And(parts) };
}

/// An expression only whose truth is used.
pub fn condition(expr: &mut Expr) {
    value(expr);
    if !is_truth(expr) {
        compare_with_zero(expr, BinaryOp::Ne);
    }
}

fn compare_with_zero(expr: &mut Expr, op: BinaryOp) {
    let zero = Expr { kind: ExprKind::Literal(Literal::Int(0)), span: expr.span };
    let kind = binary(op, zero, take(expr));
    expr.kind = kind;
}

/// Makes `expr` the negation of its truth, as deep as that goes.
fn negate(expr: &mut Expr) {
    crate::deeper(|| negate_here(expr));
}

fn negate_here(expr: &mut Expr) {
    match &mut expr.kind {
        ExprKind::Not(inner) => {
            *expr = take(inner);
            return condition(expr);
        }
        ExprKind::And(parts) | ExprKind::Or(parts) => {
            parts.iter_mut().for_each(negate);
            let parts = std::mem::take(parts);
            let was_and = matches!(expr.kind, ExprKind::And(_));
            expr.kind = if was_and { ExprKind::Or(parts) } else { ExprKind::And(parts) };
            return flatten(expr);
        }
        ExprKind::Binary { op: BinaryOp::Xor, left, right } => {
            negate(left);
            return condition(right);
        }
        ExprKind::Quantified { op, all, .. } if !(*op == BinaryOp::Eq && !*all || *op == BinaryOp::Ne && *all) => {
            *all = !*all;
            *op = opposite(*op).unwrap_or(*op);
            return value(expr);
        }
        _ => value(expr),
    }
    let truth = is_truth(expr);
    match &mut expr.kind {
        ExprKind::Binary { op, .. } if opposite(*op).is_some() => *op = opposite(*op).unwrap_or(*op),
        // Rows that were taken apart.
        ExprKind::And(_) | ExprKind::Or(_) => negate(expr),
        ExprKind::IsNull { not, .. }
        | ExprKind::IsTruth { not, .. }
        | ExprKind::Between { not, .. }
        | ExprKind::InList { not, .. }
        | ExprKind::InQuery { not, .. } => *not = !*not,
        ExprKind::Not(inner) => *expr = take(inner),
        ExprKind::Exists(_) => {
            let exists = Box::new(take(expr));
            expr.kind = ExprKind::IsTruth { expr: exists, value: Some(false), not: false };
        }
        _ if truth => expr.kind = ExprKind::Not(Box::new(take(expr))),
        _ => compare_with_zero(expr, BinaryOp::Eq),
    }
}

fn opposite(op: BinaryOp) -> Option<BinaryOp> {
    Some(match op {
        BinaryOp::Eq => BinaryOp::Ne,
        BinaryOp::Ne => BinaryOp::Eq,
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Ge => BinaryOp::Lt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Le => BinaryOp::Gt,
        _ => return None,
    })
}

/// Its value is 0, 1 or NULL already.
fn is_truth(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(Literal::Bool(_))
        | ExprKind::And(_)
        | ExprKind::Or(_)
        | ExprKind::Not(_)
        | ExprKind::Quantified { .. }
        | ExprKind::IsNull { .. }
        | ExprKind::IsTruth { .. }
        | ExprKind::Between { .. }
        | ExprKind::InList { .. }
        | ExprKind::InQuery { .. }
        | ExprKind::Like { .. }
        | ExprKind::MemberOf { .. }
        | ExprKind::Match { .. }
        | ExprKind::Exists(_) => true,
        ExprKind::Binary { op, .. } => op.is_comparison() || *op == BinaryOp::Xor,
        ExprKind::Func { name, .. } => name.schema.is_none() && TRUTHS.contains(&name.name.name.as_str()),
        _ => false,
    }
}

/// The functions the server doesn't compare with 0 (asked of 8.4.13 for each it has).
const TRUTHS: &[&str] = &[
    "gtid_subset", "is_ipv4", "is_ipv4_compat", "is_ipv4_mapped", "is_ipv6", "is_uuid", "json_contains",
    "json_contains_path", "json_overlaps", "json_schema_valid", "json_valid", "mbrcontains", "mbrcoveredby",
    "mbrcovers", "mbrdisjoint", "mbrequals", "mbrintersects", "mbroverlaps", "mbrtouches", "mbrwithin",
    "regexp_like", "st_contains", "st_crosses", "st_disjoint", "st_equals", "st_intersects", "st_isclosed",
    "st_isempty", "st_issimple", "st_isvalid", "st_overlaps", "st_touches", "st_within", "strcmp",
];

/// The expression, leaving a NULL in its place.
fn take(expr: &mut Expr) -> Expr {
    let null = Expr { kind: ExprKind::Literal(Literal::Null), span: expr.span };
    std::mem::replace(expr, null)
}

fn empty_query(span: Span) -> Query {
    let body = QueryBody::Values(Vec::new());
    Query { with: None, body, order_by: Vec::new(), limit: None, locking: Vec::new(), into: None, span }
}
