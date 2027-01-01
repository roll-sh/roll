//! Expression deparsing the way Postgres's ruleutils.c prints stored trees (`pg_get_expr`,
//! `pg_get_constraintdef`, `pg_get_indexdef`). Introspection tools parse this text, so the
//! constant labels, cast display and parenthesisation follow `get_rule_expr` exactly.
//!
//! The input is an expression bound with `Binder::deparse` set, so casts and calls are kept as
//! written. Anything without a faithful rendering returns `None` and callers fall back to the
//! stored source text.

use super::binder::Clause;
use super::binder::place::Place;
use super::expr::{BoolTest, Expr, XmlExpr, XmlOp};
use super::plan::{AggCall, SortKey};
use crate::catalog::{Catalog, quote_ident};
use crate::exec::ExecCtx;
use crate::types::text::format_value;
use crate::types::{DataType, Value};

mod query;

const INDENT: i32 = 4;

thread_local! {
    /// `print_function_sqlbody`: the function's name and argument names, as its parameters
    /// print.
    static FN_ARGS: std::cell::RefCell<Option<(String, Vec<Option<String>>)>> = const { std::cell::RefCell::new(None) };
    /// Query levels with range tables around what prints (named parameters are qualified
    /// inside one).
    static RTABLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// No `PRETTYFLAG_INDENT`: keywords don't start new lines.
    static NO_INDENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The flags not at rest (`scoped::unsettled_for_test`).
pub(crate) fn unsettled(out: &mut Vec<&'static str>) {
    if FN_ARGS.with_borrow(|a| a.is_some()) {
        out.push("ruleutils::FN_ARGS");
    }
    if RTABLES.get() != 0 {
        out.push("ruleutils::RTABLES");
    }
    if NO_INDENT.get() {
        out.push("ruleutils::NO_INDENT");
    }
}

/// How parameter `$i+1` prints: by name in a SQL function body.
fn param_name(i: usize) -> String {
    let named = FN_ARGS.with_borrow(|a| {
        let (f, args) = a.as_ref()?;
        let n = args.get(i)?.as_deref().filter(|n| !n.is_empty())?;
        Some(if RTABLES.get() > 0 {
            format!("{}.{}", quote_ident(f), quote_ident(n))
        } else {
            quote_ident(n)
        })
    });
    named.unwrap_or_else(|| format!("${}", i + 1))
}

/// Deparse `e` whose `Col(i)` print as `cols[i]` (already quoted / qualified). `pretty` is the
/// functions' `pretty` argument; indentation is always on, as in Postgres.
pub fn deparse(e: &Expr, cols: &[String], ctx: &ExecCtx, pretty: bool) -> Option<String> {
    let cat = ctx.catalog();
    let mut d = Deparser {
        ctx,
        cat: &cat,
        cols,
        aggs: &[],
        pretty,
        indent: 0,
        buf: String::new(),
        outer: &[],
        subplans: None,
        view: None,
        nested: None,
    };
    d.expr(e, false)?;
    Some(d.buf)
}

/// How EXPLAIN shows a subquery: `SubPlan n` / `InitPlan n`, and whether it is hashed.
#[derive(Clone, Debug)]
pub struct SubplanLabel {
    pub name: String,
    pub init: bool,
    pub hashed: bool,
    /// A correlated EXISTS run as its hashed alternative (convert_EXISTS_to_ANY): the
    /// outer expressions and operators of the ANY it became.
    pub exists_any: Option<(Vec<Expr>, Vec<std::sync::Arc<crate::sql::func::FuncDef>>)>,
}

/// Deparse for EXPLAIN: `outer[l - 1]` names the columns of `Outer(l, _)`, and subqueries
/// print as their subplans.
pub fn deparse_explain(
    e: &Expr,
    cols: &[String],
    outer: &[Vec<String>],
    aggs: &[AggCall],
    subplans: &std::collections::HashMap<usize, SubplanLabel>,
    ctx: &ExecCtx,
) -> Option<String> {
    let cat = ctx.catalog();
    let mut d = Deparser {
        ctx,
        cat: &cat,
        cols,
        aggs,
        pretty: false,
        indent: 0,
        buf: String::new(),
        outer,
        subplans: Some(subplans),
        view: None,
        nested: None,
    };
    // (deparse_expression: no PRETTYFLAG_INDENT, CASE stays on one line.)
    {
        let _g = crate::scoped::set(&NO_INDENT, true, "ruleutils::NO_INDENT");
        d.expr(e, false)?;
    }
    Some(d.buf)
}

/// `qual.col` as printed (each part quoted when it needs to be): its parts.
fn split_qualified(s: &str) -> Option<(&str, &str)> {
    let at = if s.ends_with('"') {
        // The column part is quoted: its opening quote.
        let b = s.as_bytes();
        let mut i = b.len() - 1;
        loop {
            i = i.checked_sub(1)?;
            if b[i] == b'"' {
                if i > 0 && b[i - 1] == b'"' {
                    i -= 1;
                    continue;
                }
                break;
            }
        }
        i.checked_sub(1).filter(|&d| b[d] == b'.')?
    } else {
        s.rfind('.')?
    };
    Some((&s[..at], &s[at + 1..]))
}

/// An identifier as printed (maybe quoted): its name.
fn unquote_ident(s: &str) -> String {
    match s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        Some(x) => x.replace("\"\"", "\""),
        None => s.to_string(),
    }
}

/// `looks_like_function`: whether an expression prints as a function's call, which may stand in FROM as it is.
pub fn looks_like_function(e: &Expr) -> bool {
    match e {
        // (A native SUBSCRIPT handler's fetch is a SubscriptingRef, not a call.)
        Expr::Call(def, ..) if def.oid == 0 && def.name == "subscript" => false,
        // (A JsonExpr is one, a JsonConstructorExpr isn't.)
        Expr::Call(def, ..) if crate::sql::func::sqljson::is_sqljson(def) => matches!(def.name, "JSON_VALUE" | "JSON_QUERY" | "JSON_EXISTS"),
        Expr::Call(def, ..) => !is_operator(def.name),
        Expr::NullIf(..) | Expr::SqlSyntax(_) | Expr::Coalesce(..) | Expr::MinMax(..) | Expr::Xml(..) => true,
        _ => false,
    }
}

/// Postgres has cross-type integer and float operators (`int24eq`, `float48gt`, …), so the
/// widening casts our binder inserts for them don't appear in its trees.
fn cross_type_arg<'e>(op: &str, e: &'e Expr) -> &'e Expr {
    if !matches!(
        op,
        "=" | "<>" | "<" | "<=" | ">" | ">=" | "+" | "-" | "*" | "/"
    ) {
        return e;
    }
    match e {
        Expr::Cast(inner, from, to, false)
            if matches!(
                (from, to),
                (DataType::Int2, DataType::Int4 | DataType::Int8)
                    | (DataType::Int4, DataType::Int8)
                    | (DataType::Float4, DataType::Float8)
            ) =>
        {
            inner
        }
        e => e,
    }
}

impl Deparser<'_, '_> {
    fn builtin_op_name(&self, def: &crate::sql::func::FuncDef) -> &'static str {
        let _open = crate::catalog::seal::seal(false);
        let name = def.name;
        if name.starts_with("OPERATOR(") || self.cat.operators.is_empty() || !(1..=2).contains(&def.args.len()) {
            return name;
        }
        // (Only the built-in itself: a CREATE OPERATOR over a built-in function keeps its name.)
        let res = match def.args.as_slice() {
            [l, r] => crate::sql::func::resolve_binop(name, l, r),
            [t] => crate::sql::func::resolve_prefix(name, t),
            _ => return name,
        };
        if !res.is_ok_and(|r| r.def.oid == def.oid) {
            return name;
        }
        let path = self.cat.routine_path(&self.ctx.search_path);
        let Some(pc) = path.iter().position(|&s| s == crate::catalog::PG_CATALOG_OID) else {
            return name;
        };
        let (left, right) = match def.args.as_slice() {
            [l, r] => (Some(l), r),
            [r] => (None, r),
            _ => return name,
        };
        let hidden = self.cat.operators.values().any(|o| {
            o.name == name
                && path.iter().position(|&s| s == o.schema).is_some_and(|i| i < pc)
                && o.left.as_ref().map(|t| t.oid()) == left.map(|t| t.oid())
                && o.right.same_base(right)
        });
        if hidden {
            crate::sql::func::intern(&format!("OPERATOR(pg_catalog.{name})"))
        } else {
            name
        }
    }
}

/// The types of `f`'s parameters that a call with these arguments (`names`: of the last ones, those given by
/// name) fills, the others having defaults; None when it doesn't fit (FuncnameGetCandidates, MatchNamedCall).
fn filled_args(f: &crate::catalog::Function, given: usize, names: &[&str]) -> Option<Vec<DataType>> {
    if names.iter().all(|n| n.is_empty()) {
        if f.is_variadic() || given == f.args.len() {
            return Some(f.args.iter().map(|a| a.1.clone()).collect());
        }
        let rest = f.defaults.get(given..).filter(|d| given < f.args.len() && d.len() == f.args.len() - given)?;
        return rest.iter().all(Option::is_some).then(|| f.args[..given].iter().map(|a| a.1.clone()).collect());
    }
    let mut at = Vec::with_capacity(given);
    for (k, name) in names.iter().enumerate() {
        let i = if name.is_empty() { k } else { f.args.iter().position(|a| a.0.as_deref() == Some(*name))? };
        if i >= f.args.len() || at.contains(&i) {
            return None;
        }
        at.push(i);
    }
    (0..f.args.len()).all(|i| at.contains(&i) || f.defaults.get(i).is_some_and(Option::is_some)).then(|| at.iter().map(|i| f.args[*i].1.clone()).collect())
}

/// generate_function_name: function `oid`, of `schema`, called with `inputs` (`names`: of those given by name,
/// or empty): its bare name when that finds it along the path, else qualified.
pub(crate) fn shown_function(cat: &crate::catalog::Catalog, search_path: &[String], oid: u32, schema: u32, name: &str, inputs: &[DataType], names: &[&str]) -> String {
    let _open = crate::catalog::seal::seal(false);
    use crate::sql::func::{FuncDef, candidate_def, registry, select_candidate};
    use std::sync::Arc;
    let builtin = schema == crate::catalog::PG_CATALOG_OID;
    if cat.functions_named(name).len() <= usize::from(!builtin) && (builtin || !registry().funcs.contains_key(name) && !crate::exec::agg::is_aggregate(name)) {
        return quote_ident(name);
    }
    let path = cat.routine_path(search_path);
    let at = |s: u32| path.iter().position(|p| *p == s);
    let mut cands: Vec<(usize, Arc<FuncDef>)> = Vec::new();
    if let Some(i) = at(crate::catalog::PG_CATALOG_OID) {
        let aggs = crate::exec::agg::agg_registry().sigs(name);
        cands.extend(registry().funcs.get(name).into_iter().flatten().cloned().chain(aggs).map(|d| (i, d)));
    }
    for f in cat.functions_named(name) {
        if let Some(i) = at(f.schema)
            && let Some(args) = filled_args(f, inputs.len(), names)
        {
            let mut d = (*candidate_def(f.oid, args, f.ret.clone())).clone();
            d.variadic = f.is_variadic();
            cands.push((i, Arc::new(d)));
        }
    }
    let seen = |i: usize, d: &FuncDef| !cands.iter().any(|(j, e)| *j < i && e.args == d.args && e.variadic == d.variadic);
    let visible: Vec<Arc<FuncDef>> = cands.iter().filter(|(i, d)| seen(*i, d)).map(|(_, d)| d.clone()).collect();
    let found = crate::types::cast::in_world(crate::types::cast::CastWorld::Catalog, || select_candidate(&visible, inputs, false));
    // (Two of a schema that differ in what they have defaults for: the call would be ambiguous.)
    let twice = |r: &crate::sql::func::Resolved| visible.iter().any(|d| d.oid != r.def.oid && d.args == r.def.args && d.variadic == r.def.variadic);
    match found {
        Ok(Some(r)) if r.def.oid != oid || twice(&r) => {}
        Err(_) => {}
        // (What this resolution doesn't cover: by its visibility.)
        _ if at(schema).is_none() => {}
        _ => return quote_ident(name),
    }
    let schema = cat.schema_name(schema);
    let schema = if schema.starts_with("pg_temp_") { "pg_temp" } else { schema };
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

fn is_operator(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_alphabetic() || c == '_') || name.starts_with("OPERATOR(")
}

/// SQL-standard value functions, printed as keywords.
fn sql_value_function(name: &str) -> Option<&'static str> {
    Some(match name {
        "current_date" => "CURRENT_DATE",
        "current_time" => "CURRENT_TIME",
        "current_timestamp" => "CURRENT_TIMESTAMP",
        "localtime" => "LOCALTIME",
        "localtimestamp" => "LOCALTIMESTAMP",
        "current_role" => "CURRENT_ROLE",
        "current_user" => "CURRENT_USER",
        "user" => "USER",
        "session_user" => "SESSION_USER",
        "current_catalog" => "CURRENT_CATALOG",
        "current_schema" => "CURRENT_SCHEMA",
        _ => return None,
    })
}

/// Node classes `isSimpleNode` distinguishes.
#[derive(Clone, Copy, PartialEq)]
enum Kind<'s> {
    /// Words, function-like syntax and CASE: never need parentheses.
    Simple,
    /// A binary operator, with its symbol.
    BinOp(&'s str),
    /// A prefix operator.
    PrefixOp,
    /// NullTest, BooleanTest, DistinctExpr.
    Test,
    Not,
    And,
    Or,
    /// ScalarArrayOpExpr and anything else Postgres doesn't list.
    Other,
}

/// Parent node classes, for the same decision.
#[derive(Clone, Copy, PartialEq)]
enum Parent<'s> {
    /// A binary operator; whether the child is its left operand.
    BinOp(&'s str, bool),
    /// A cast (FuncExpr / RelabelType / CoerceViaIO with a cast format).
    Cast,
    Not,
    And,
    Or,
    Other,
}

fn kind(e: &Expr) -> Kind<'_> {
    match e {
        Expr::Call(def, args, _) if is_operator(def.name) => {
            if args.len() == 1 {
                Kind::PrefixOp
            } else {
                Kind::BinOp(def.name)
            }
        }
        Expr::IsNull(..) | Expr::BoolTest(..) => Kind::Test,
        Expr::IsDistinct(l, r, not, _) => {
            // (A composite's null test is a test either way.)
            if *not
                && !(matches!(&**r, Expr::Const(Value::Null, _))
                    && matches!(l.ty(), DataType::Row(_) | DataType::Record))
            {
                Kind::Not
            } else {
                Kind::Test
            }
        }
        Expr::Not(_) => Kind::Not,
        Expr::And(_) => Kind::And,
        Expr::Or(_) => Kind::Or,
        Expr::InList(_, list, _) if list.len() == 1 => {
            Kind::BinOp(if matches!(e, Expr::InList(_, _, true)) {
                "<>"
            } else {
                "="
            })
        }
        Expr::InList(..) | Expr::ArrayOp { .. } => Kind::Other,
        Expr::Subquery(_) => Kind::Test,
        _ => Kind::Simple,
    }
}

fn is_simple(node: Kind, parent: Parent, pretty: bool) -> bool {
    // Boolean operators bind looser than anything below them.
    let separated = |p: Parent| matches!(p, Parent::And | Parent::Or | Parent::Not);
    match node {
        Kind::Simple => true,
        Kind::BinOp(op) if pretty && matches!(parent, Parent::BinOp(..)) => {
            let Parent::BinOp(pop, first) = parent else {
                unreachable!()
            };
            let prio = |o: &str| match o {
                "+" | "-" => Some(false),
                "*" | "/" | "%" => Some(true),
                _ => None,
            };
            let (Some(hi), Some(phi)) = (prio(op), prio(pop)) else {
                return false;
            };
            if hi && !phi {
                return true;
            }
            if !hi && phi {
                return false;
            }
            // Same priority: (a - b) - c needs none, a - (b - c) does.
            first
        }
        Kind::PrefixOp if matches!(parent, Parent::BinOp(..)) => false,
        Kind::BinOp(_) | Kind::PrefixOp | Kind::Test => separated(parent),
        Kind::Not | Kind::And | Kind::Or => match parent {
            Parent::Not | Parent::And | Parent::Or => {
                pretty
                    && match node {
                        Kind::Not | Kind::And => matches!(parent, Parent::And | Parent::Or),
                        _ => parent == Parent::Or,
                    }
            }
            _ => false,
        },
        Kind::Other => false,
    }
}

struct Deparser<'d, 'a> {
    ctx: &'d ExecCtx<'a>,
    cat: &'d Catalog,
    cols: &'d [String],
    /// Aggregates `Expr::Agg(i)` stands for.
    aggs: &'d [AggCall],
    pretty: bool,
    indent: i32,
    buf: String,
    /// EXPLAIN: names of enclosing queries' columns, innermost first.
    outer: &'d [Vec<String>],
    /// EXPLAIN: subquery id → its subplan.
    subplans: Option<&'d std::collections::HashMap<usize, SubplanLabel>>,
    /// A view's query level: its window functions and range-table names.
    view: Option<&'d query::ViewLevel>,
    /// A view's query printer, for its sublinks and FROM subqueries.
    nested: Option<&'d mut dyn query::Nested>,
}

impl Deparser<'_, '_> {
    /// The relation a whole-row reference reads (its range-table name), when `e` is one.
    fn whole_row(&self, e: &Expr) -> Option<String> {
        let Expr::Row(items, _) = e else {
            return None;
        };
        if !crate::sql::binder::is_whole_row(e) {
            return None;
        }
        // One of an enclosing query's relations (a LATERAL item's, a sublink's): its
        // columns as that query shows them share the relation's name.
        if let Some(Expr::Outer(l, ..)) = items.first() {
            let names = self.outer.get(l.checked_sub(1)?)?;
            let mut qual = None;
            for x in items {
                let Expr::Outer(m, j, _) = x else {
                    return None;
                };
                let (q, _) = split_qualified(names.get(*j)?)?;
                if m != l || qual.is_some_and(|p| p != q) {
                    return None;
                }
                qual = Some(q);
            }
            return qual.map(unquote_ident);
        }
        let pos: Vec<usize> = items
            .iter()
            .map(|x| match x {
                Expr::Col(i, _) => Some(*i),
                _ => None,
            })
            .collect::<Option<_>>()?;
        if let Some(level) = self.view
            && let Some((n, _)) = level.rows.iter().find(|(_, p)| *p == pos)
        {
            return Some(n.clone());
        }
        // EXPLAIN: a table's whole-row reference is one still (a view's became a ROW()).
        if self.subplans.is_some()
            && !matches!(e.ty(), DataType::Row(rt) if rt.oid != 0
                && self.cat.tables.values().any(|t| t.rowtype == rt.oid))
        {
            return None;
        }
        // A stored expression's whole-row reference to its relation.
        if self.subplans.is_none()
            && self.view.is_none()
            && let DataType::Row(rt) = e.ty()
            && rt.oid != 0
            && let Some(name) = STORED_TABLE.with(|s| {
                s.borrow()
                    .as_ref()
                    .filter(|(o, _)| *o == rt.oid)
                    .map(|(_, n)| n.clone())
            })
        {
            return Some(name);
        }
        // Else (OLD / NEW of a rule, an enclosing query's relation): its columns as shown
        // share the relation's name.
        let mut qual = None;
        for i in &pos {
            let (q, _) = split_qualified(self.cols.get(*i)?)?;
            if qual.is_some_and(|p| p != q) {
                return None;
            }
            qual = Some(q);
        }
        qual.map(unquote_ident)
    }

    /// A subquery as EXPLAIN shows it (ruleutils' SubPlan / InitPlan output).
    fn subplan(&mut self, sq: &crate::sql::expr::Subquery) -> Option<()> {
        use crate::sql::expr::SubqueryKind as K;
        let label = self.subplans?.get(&sq.id)?.clone();
        let reference = if label.init {
            format!("({}).col1", label.name)
        } else if label.hashed {
            format!("(hashed {}).col1", label.name)
        } else {
            format!("({})", label.name)
        };
        if let Some((left, ops)) = &label.exists_any {
            self.buf.push_str("(ANY (");
            // (convert_EXISTS_to_ANY's test expression: one OpExpr, or an AND of them, each
            // parenthesized as a BoolExpr's argument.)
            let many = left.len() > 1;
            for (i, (l, op)) in left.iter().zip(ops).enumerate() {
                if i > 0 {
                    self.buf.push_str(" AND ");
                }
                let r = reference.replace(").col1", &format!(").col{}", i + 1));
                if many {
                    self.buf.push('(');
                }
                self.paren(l, true, Parent::BinOp(op.name, true))?;
                self.buf.push_str(&format!(" {} {r}", op.name));
                if many {
                    self.buf.push(')');
                }
            }
            self.buf.push_str("))");
            return Some(());
        }
        // A user-defined operator's comparison the subquery computes: Postgres's test
        // expression, the operator's function inlined over the left operand and the
        // subquery's column.
        if sq.test_op.is_some()
            && matches!(sq.kind, K::Any | K::All)
            && let crate::sql::plan::Plan::Project { exprs, .. } = &*sq.plan
            && let [test] = &exprs[..]
        {
            let at = self.cols.len();
            let test = test
                .clone()
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Col(0, t) => Expr::Col(at, t),
                        x => x,
                    })
                })
                .ok()?
                .transform(&mut |x| {
                    Ok(match x {
                        Expr::Outer(1, k, t) => sq.params.get(k).cloned().unwrap_or(Expr::Outer(1, k, t)),
                        x => x,
                    })
                })
                .ok()?;
            let mut cols: Vec<String> = self.cols.to_vec();
            cols.push(if label.init || label.hashed {
                reference
            } else {
                format!("({}).col1", label.name)
            });
            let mut d = Deparser {
                ctx: self.ctx,
                cat: self.cat,
                cols: &cols,
                aggs: self.aggs,
                pretty: self.pretty,
                indent: self.indent,
                buf: String::new(),
                outer: self.outer,
                subplans: self.subplans,
                view: self.view,
                nested: None,
            };
            d.expr(&test, true)?;
            let text = d.buf;
            self.buf.push_str(if sq.kind == K::Any { "(ANY " } else { "(ALL " });
            self.buf.push_str(&text);
            self.buf.push(')');
            return Some(());
        }
        match sq.kind {
            K::Scalar => self.buf.push_str(&if label.init {
                reference
            } else {
                format!("({})", label.name)
            }),
            K::Array { .. } => self.buf.push_str(&if label.init {
                reference
            } else {
                format!("ARRAY({})", label.name)
            }),
            // ROWCOMPARE: its test expression, the subquery's columns `(SubPlan n).colk`
            // (parenthesized as a SubPlan's).
            K::RowCompare => {
                let op = sq.ops.first()?.name;
                let col = |i: usize| format!("({}).col{}", label.name, i + 1);
                if !label.init {
                    self.buf.push('(');
                }
                if matches!(op, "=" | "<>") || sq.left.len() == 1 {
                    let many = sq.left.len() > 1;
                    if many {
                        self.buf.push('(');
                    }
                    for (i, (l, o)) in sq.left.iter().zip(&sq.ops).enumerate() {
                        if i > 0 {
                            self.buf.push_str(if op == "=" { " AND " } else { " OR " });
                        }
                        self.buf.push('(');
                        self.paren(l, true, Parent::BinOp(o.name, true))?;
                        self.buf.push_str(&format!(" {} {})", o.name, col(i)));
                    }
                    if many {
                        self.buf.push(')');
                    }
                } else {
                    self.buf.push_str("(ROW(");
                    for (i, l) in sq.left.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.expr(l, true)?;
                    }
                    self.buf.push_str(&format!(") {op} ROW("));
                    for i in 0..sq.left.len() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.buf.push_str(&col(i));
                    }
                    self.buf.push_str("))");
                }
                if !label.init {
                    self.buf.push(')');
                }
            }
            K::Exists if label.init => self.buf.push_str(&reference),
            K::Exists => self.buf.push_str(&format!("EXISTS({})", label.name)),
            K::Any | K::All => {
                // (`true = x` is `x` in a plan, `false = x` its NOT: eval_const_expressions.)
                let folded = |i: usize| match &sq.left[i] {
                    Expr::Const(Value::Bool(b), _) if sq.ops[i].name == "=" && !label.init && !label.hashed => {
                        let col = format!("({}).col{}", label.name, i + 1);
                        Some(if *b { col } else { format!("(NOT {col})") })
                    }
                    _ => None,
                };
                let kind = if sq.kind == K::Any { "ANY" } else { "ALL" };
                if sq.left.len() == 1
                    && let Some(col) = folded(0)
                {
                    self.buf.push_str(&format!("({kind} {col})"));
                    return Some(());
                }
                self.buf.push_str(&format!("({kind} ("));
                // (Several columns: each comparison parenthesized, ANDed.)
                let many = sq.left.len() > 1;
                for (i, (l, op)) in sq.left.iter().zip(&sq.ops).enumerate() {
                    if i > 0 {
                        self.buf.push_str(" AND ");
                    }
                    if let Some(col) = folded(i) {
                        self.buf.push_str(&col);
                        continue;
                    }
                    let r = if label.init || label.hashed {
                        reference.replace(").col1", &format!(").col{}", i + 1))
                    } else {
                        format!("({}).col{}", label.name, i + 1)
                    };
                    if many {
                        self.buf.push('(');
                    }
                    self.paren(l, true, Parent::BinOp(op.name, true))?;
                    self.buf.push_str(&format!(" {} {r}", op.name));
                    if many {
                        self.buf.push(')');
                    }
                }
                self.buf.push_str("))");
            }
        }
        Some(())
    }

    /// `appendContextKeyword`: a new line at the current indentation (plus `plus`).
    fn keyword(&mut self, s: &str, before: i32, after: i32, plus: i32) {
        query::keyword(&mut self.buf, &mut self.indent, s, before, after, plus);
    }

    /// `get_rule_expr_paren`.
    fn paren(&mut self, e: &Expr, showimplicit: bool, parent: Parent) -> Option<()> {
        // (A COLLATE clause is no simple node to isSimpleNode, unless a plan folded it
        // into its constant or relabeled the value.)
        let e = match e {
            Expr::Collate(inner, coll, _) if crate::sql::binder::conflict_of(coll).is_some() => inner,
            e => e,
        };
        let k = match e {
            Expr::Collate(..) if self.subplans.is_none() => Kind::Other,
            _ => kind(e),
        };
        let need = self.pretty && !is_simple(k, parent, self.pretty);
        if need {
            self.buf.push('(');
        }
        self.expr(e, showimplicit)?;
        if need {
            self.buf.push(')');
        }
        Some(())
    }

    /// `get_func_sql_syntax`: the functions a call in SQL-standard syntax shows that way.
    /// False for the others, which show as plain calls.
    fn sql_syntax(&mut self, name: &str, args: &[Expr], ret: &DataType) -> Option<bool> {
        if let Some(kw) = sql_value_function(name) {
            self.buf.push_str(kw);
            if !args.is_empty() {
                self.buf.push_str(&format!("({})", ret.typmod()));
            }
            return Some(true);
        }
        let word = |e: &Expr| match e {
            Expr::Const(Value::Text(s), DataType::Text) => Some(s.to_string()),
            _ => None,
        };
        let ty = |i: usize| args.get(i).map(Expr::ty);
        match (name, args) {
            ("timezone", [zone, v]) => {
                self.buf.push('(');
                self.paren(v, false, Parent::Cast)?;
                self.buf.push_str(" AT TIME ZONE ");
                self.paren(zone, false, Parent::Cast)?;
                self.buf.push(')');
            }
            ("timezone", [v]) => {
                self.buf.push('(');
                self.paren(v, false, Parent::Cast)?;
                self.buf.push_str(" AT LOCAL)");
            }
            ("overlaps", [a, b, c, d]) => {
                self.buf.push_str("((");
                self.expr(a, false)?;
                self.buf.push_str(", ");
                self.expr(b, false)?;
                self.buf.push_str(") OVERLAPS (");
                self.expr(c, false)?;
                self.buf.push_str(", ");
                self.expr(d, false)?;
                self.buf.push_str("))");
            }
            ("extract", [field, v]) => {
                self.buf.push_str("EXTRACT(");
                self.buf.push_str(&quote_ident(&word(field)?));
                self.buf.push_str(" FROM ");
                self.expr(v, false)?;
                self.buf.push(')');
            }
            ("is_normalized", [v, rest @ ..]) => {
                self.buf.push('(');
                self.paren(v, false, Parent::Cast)?;
                self.buf.push_str(" IS");
                if let [form] = rest {
                    self.buf.push(' ');
                    self.buf.push_str(&word(form)?);
                }
                self.buf.push_str(" NORMALIZED)");
            }
            ("pg_collation_for", [v]) => {
                self.buf.push_str("COLLATION FOR (");
                self.expr(v, false)?;
                self.buf.push(')');
            }
            ("xmlexists", [path, doc]) => {
                // Extra parentheses: the arguments are c_exprs.
                self.buf.push_str("XMLEXISTS((");
                self.expr(path, false)?;
                self.buf.push_str(") PASSING (");
                self.expr(doc, false)?;
                self.buf.push_str("))");
            }
            ("normalize", [v, rest @ ..]) => {
                self.buf.push_str("NORMALIZE(");
                self.expr(v, false)?;
                if let [form] = rest {
                    self.buf.push_str(", ");
                    self.buf.push_str(&word(form)?);
                }
                self.buf.push(')');
            }
            ("overlay", [v, placing, from, rest @ ..]) => {
                self.buf.push_str("OVERLAY(");
                self.expr(v, false)?;
                self.buf.push_str(" PLACING ");
                self.expr(placing, false)?;
                self.buf.push_str(" FROM ");
                self.expr(from, false)?;
                if let [count] = rest {
                    self.buf.push_str(" FOR ");
                    self.expr(count, false)?;
                }
                self.buf.push(')');
            }
            ("position", [s, sub]) => {
                self.buf.push_str("POSITION((");
                self.expr(sub, false)?;
                self.buf.push_str(") IN (");
                self.expr(s, false)?;
                self.buf.push_str("))");
            }
            ("substring", [v, from, rest @ ..])
                if ty(1) == Some(DataType::Int4) && rest.len() <= 1 =>
            {
                self.buf.push_str("SUBSTRING(");
                self.expr(v, false)?;
                self.buf.push_str(" FROM ");
                self.expr(from, false)?;
                if let [count] = rest {
                    self.buf.push_str(" FOR ");
                    self.expr(count, false)?;
                }
                self.buf.push(')');
            }
            ("substring", [v, pat, esc]) if ty(1) == Some(DataType::Text) => {
                self.buf.push_str("SUBSTRING(");
                self.expr(v, false)?;
                self.buf.push_str(" SIMILAR ");
                self.expr(pat, false)?;
                self.buf.push_str(" ESCAPE ");
                self.expr(esc, false)?;
                self.buf.push(')');
            }
            ("btrim" | "ltrim" | "rtrim", [v, rest @ ..]) if rest.len() <= 1 => {
                self.buf.push_str(match name {
                    "btrim" => "TRIM(BOTH",
                    "ltrim" => "TRIM(LEADING",
                    _ => "TRIM(TRAILING",
                });
                if let [chars] = rest {
                    self.buf.push(' ');
                    self.expr(chars, false)?;
                }
                self.buf.push_str(" FROM ");
                self.expr(v, false)?;
                self.buf.push(')');
            }
            ("system_user", []) => self.buf.push_str("SYSTEM_USER"),
            _ => return Some(false),
        }
        Some(true)
    }

    fn open(&mut self) {
        if !self.pretty {
            self.buf.push('(');
        }
    }

    fn close(&mut self) {
        if !self.pretty {
            self.buf.push(')');
        }
    }

    /// `get_rule_expr` for an `XmlExpr`.
    fn xml_expr(&mut self, x: &XmlExpr) -> Option<()> {
        use crate::types::xml::map_xml_name_to_sql_identifier as unmap;
        self.buf.push_str(match x.op {
            XmlOp::Concat => "XMLCONCAT(",
            XmlOp::Element => "XMLELEMENT(",
            XmlOp::Forest => "XMLFOREST(",
            XmlOp::Parse => "XMLPARSE(",
            XmlOp::Pi => "XMLPI(",
            XmlOp::Root => "XMLROOT(",
            XmlOp::Serialize => "XMLSERIALIZE(",
            XmlOp::IsDocument => "",
        });
        if matches!(x.op, XmlOp::Parse | XmlOp::Serialize) {
            self.buf
                .push_str(if x.document { "DOCUMENT " } else { "CONTENT " });
        }
        let mut comma = false;
        if let Some(n) = &x.name {
            self.buf.push_str("NAME ");
            self.buf.push_str(&quote_ident(&unmap(n)));
            comma = true;
        }
        if !x.named_args.is_empty() {
            if x.op != XmlOp::Forest {
                if comma {
                    self.buf.push_str(", ");
                }
                self.buf.push_str("XMLATTRIBUTES(");
                comma = false;
            }
            for (e, n) in x.named_args.iter().zip(&x.arg_names) {
                if comma {
                    self.buf.push_str(", ");
                }
                self.expr(e, true)?;
                self.buf.push_str(" AS ");
                self.buf.push_str(&quote_ident(&unmap(n)));
                comma = true;
            }
            if x.op != XmlOp::Forest {
                self.buf.push(')');
            }
        }
        if !x.args.is_empty() {
            if comma {
                self.buf.push_str(", ");
            }
            // A NULL constant, possibly coerced.
            let null_const = |e: &Expr| match e {
                Expr::Const(v, _) => v.is_null(),
                Expr::Cast(inner, ..) => matches!(&**inner, Expr::Const(v, _) if v.is_null()),
                _ => false,
            };
            match x.op {
                XmlOp::Parse => {
                    self.expr(&x.args[0], true)?;
                    let preserve = matches!(x.args.get(1), Some(Expr::Const(Value::Bool(true), _)));
                    self.buf.push_str(if preserve {
                        " PRESERVE WHITESPACE"
                    } else {
                        " STRIP WHITESPACE"
                    });
                }
                XmlOp::Root => {
                    self.expr(&x.args[0], true)?;
                    self.buf.push_str(", VERSION ");
                    if null_const(&x.args[1]) {
                        self.buf.push_str("NO VALUE");
                    } else {
                        self.expr(&x.args[1], false)?;
                    }
                    match x.args.get(2) {
                        Some(Expr::Const(Value::Int4(0), _)) => {
                            self.buf.push_str(", STANDALONE YES")
                        }
                        Some(Expr::Const(Value::Int4(1), _)) => {
                            self.buf.push_str(", STANDALONE NO")
                        }
                        Some(Expr::Const(Value::Int4(2), _)) => {
                            self.buf.push_str(", STANDALONE NO VALUE")
                        }
                        _ => {}
                    }
                }
                XmlOp::IsDocument => {
                    if self.pretty {
                        self.buf.push('(');
                    }
                    for (i, a) in x.args.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.expr(a, false)?;
                    }
                    if self.pretty {
                        self.buf.push(')');
                    }
                }
                _ => self.list(&x.args)?,
            }
        }
        if x.op == XmlOp::Serialize {
            self.buf.push_str(" AS ");
            self.buf.push_str(&self.type_name(&x.target));
            self.buf
                .push_str(if x.indent { " INDENT" } else { " NO INDENT" });
        }
        if x.op == XmlOp::IsDocument {
            self.buf.push_str(" IS DOCUMENT");
        } else {
            self.buf.push(')');
        }
        Some(())
    }

    fn list(&mut self, items: &[Expr]) -> Option<()> {
        for (i, a) in items.iter().enumerate() {
            if i > 0 {
                self.buf.push_str(", ");
            }
            self.expr(a, true)?;
        }
        Some(())
    }

    /// `get_rule_expr_toplevel`: a whole-row reference standing alone (a target, a ROW() or
    /// VALUES item) is cast to its row type, else `t.*` would read as its columns.
    fn expr_toplevel(&mut self, e: &Expr) -> Option<()> {
        self.expr_top(e, true)
    }

    /// `expr_toplevel`, showing implicit coercions or not.
    fn expr_top(&mut self, e: &Expr, showimplicit: bool) -> Option<()> {
        // An enclosing query's whole-row reference.
        if let Expr::Outer(l, i, ty) = e
            && let Some(name) = self.outer.get(l.checked_sub(1)?).and_then(|n| n.get(*i))
            && name.ends_with(".*")
        {
            let ty = match ty {
                t @ DataType::Row(_) if t.row_oid().is_some() => self.type_name(t),
                _ => "record".to_string(),
            };
            self.buf.push_str(&format!("{name}::{ty}"));
            return Some(());
        }
        match self.whole_row(e) {
            Some(name) => {
                let ty = match e.ty() {
                    t @ DataType::Row(_) if t.row_oid().is_some() => self.type_name(&t),
                    _ => "record".to_string(),
                };
                self.buf.push_str(&format!("{}.*::{ty}", quote_ident(&name)));
                Some(())
            }
            None => self.expr(e, showimplicit),
        }
    }

    fn binop(&mut self, op: &str, l: &Expr, r: &Expr) -> Option<()> {
        let (l, r) = (cross_type_arg(op, l), cross_type_arg(op, r));
        self.open();
        self.paren(l, true, Parent::BinOp(op, true))?;
        self.buf.push(' ');
        self.buf.push_str(op);
        self.buf.push(' ');
        self.paren(r, true, Parent::BinOp(op, false))?;
        self.close();
        Some(())
    }

    /// generate_operator_name of the operator `name` over `func`: with pg_catalog's schema when a
    /// user's would be found by the bare name.
    fn op_name(&self, name: &str, func: u32, l: Option<&Expr>, r: &Expr) -> String {
        use crate::types::cast::{CastWorld, in_world};
        if func >= crate::catalog::FIRST_USER_OID || !self.cat.operators.values().any(|o| o.name == name) {
            return name.to_string();
        }
        let l = l.map(Expr::ty);
        // (Read back, it is found in the catalog as it is now, whatever definition is printed.)
        let found = in_world(CastWorld::Catalog, || super::binder::Binder::new(self.ctx, Vec::new()).found_operator(name, l.as_ref(), &r.ty()));
        // (One whose function is the built-in's under another name is planned as that.)
        let runs = |f: u32| self.cat.functions.get(&f).is_some_and(|f| f.language == "internal" && crate::catalog::system::builtin_by_prosrc(&f.body) == Some(func));
        if found.is_some_and(|f| f != func && !runs(f)) { format!("OPERATOR(pg_catalog.{name})") } else { name.to_string() }
    }

    /// `get_rule_expr`.
    fn expr(&mut self, e: &Expr, showimplicit: bool) -> Option<()> {
        crate::stack::grow(|| self.expr_here(e, showimplicit))
    }

    fn expr_here(&mut self, e: &Expr, showimplicit: bool) -> Option<()> {
        if let Some(row) = crate::sql::binder::nullable_whole_row(e) {
            return self.expr(row, showimplicit);
        }
        match e {
            Expr::Const(v, t) => self.constant(v, t, 0),
            Expr::Col(i, _) => self.buf.push_str(self.cols.get(*i)?),
            // A column a stored view reads that has been dropped since: Postgres's name for
            // it, qualified as the other columns of its relation are.
            Expr::Call(d, args, _) if d.oid == 0 && d.name == crate::sql::expr::DROPPED_COLUMN => {
                let (Some(Expr::Col(i, _)), Some(Expr::Const(Value::Text(name), _))) =
                    (args.first(), args.get(1))
                else {
                    return None;
                };
                let shown = self.cols.get(*i)?;
                let own = quote_ident(name);
                let qual = shown.strip_suffix(&own)?;
                if !qual.is_empty() && !qual.ends_with('.') {
                    return None;
                }
                self.buf.push_str(qual);
                self.buf.push_str(&quote_ident(crate::sql::expr::DROPPED_COLUMN));
            }
            // A native SUBSCRIPT handler's fetch (hstore's `h['k']`): a SubscriptingRef.
            Expr::Call(d, args, ty) if d.oid == 0 && d.name == "subscript" && d.strict && args.len() == 2 => {
                let sub = Expr::Subscript(Box::new(args[0].clone()), vec![(Some(args[1].clone()), None, false)], ty.clone());
                self.expr_here(&sub, showimplicit)?;
            }
            Expr::Agg(i, _) => self.aggregate(self.aggs.get(*i)?)?,
            Expr::Param(i, _) => self.buf.push_str(&param_name(*i)),
            // A JOIN USING column coerced to the merged type: shown by name.
            Expr::Cast(_, _, _, false) if self.view.is_some() && self.merged_column(e) => {}
            // JSON_ARRAYAGG / JSON_OBJECTAGG ... RETURNING a type other than json[b].
            Expr::Cast(inner, DataType::Json | DataType::Jsonb, to, _)
                if matches!(&**inner, Expr::Agg(i, _)
                    if self.aggs.get(*i).is_some_and(|a| a.json_ctor)) =>
            {
                let Expr::Agg(i, _) = &**inner else {
                    return None;
                };
                self.json_aggregate_as(self.aggs.get(*i)?, Some(to))?;
            }
            Expr::Cast(inner, from, to, explicit) => {
                // Our binder's implicit length coercions (unified CASE/COALESCE branches) have
                // no counterpart in Postgres's trees.
                if !*explicit && (!showimplicit || from.same_base(to)) {
                    return self.paren(inner, false, Parent::Cast);
                }
                // (A planned CoerceViaIO left unfolded, its input routine not immutable: the
                // value's output routine folded, a cstring, as eval_const_expressions leaves it.)
                if self.subplans.is_some()
                    && let Expr::Const(v, t) = &**inner
                    && !v.is_null()
                    && matches!(t, DataType::Text | DataType::Varchar(_) | DataType::Bpchar(_) | DataType::Name)
                    && crate::sql::costs::io_cast(from, to)
                    && !crate::sql::expr::cast_folds(from, to)
                {
                    self.open();
                    self.constant(v, &DataType::Cstring, 0);
                    self.close();
                } else if let Expr::Const(v, t) = &**inner
                    && t.same_base(to)
                    && t.typmod() < 0
                {
                    self.constant(v, t, -1);
                } else if *explicit
                    && matches!(&**inner, Expr::Row(..))
                    && self.whole_row(inner).is_none()
                {
                    // A RowExpr marked as cast (COERCE_EXPLICIT_CAST): `ROW(...)::t`.
                    self.expr(inner, showimplicit)?;
                } else {
                    self.open();
                    self.paren(inner, false, Parent::Cast)?;
                    self.close();
                }
                self.buf.push_str("::");
                self.buf.push_str(&self.type_name(to));
            }
            Expr::Relabel(inner, to) => {
                // Outside deparsing only a folded CASE keeps its type this way (and a
                // domain's checked value read as its base type, which shows).
                // (So does a nested loop's parameter carrying such a value, a PlaceHolderVar
                // the outer side computes: `(((64)::d))::integer`.)
                // (And an array of a domain's checked elements, `ARRAY[...]::d[]`, read as an
                // array of the base type: `(ARRAY[(1)::d])::integer[]`.)
                if (!showimplicit || self.subplans.is_some())
                    && !(self.subplans.is_some()
                        && matches!(&**inner, Expr::CoerceToDomain(_, d) if !d.transparent() || d.tag && d.array)
                        || self.subplans.is_some() && matches!(&**inner, Expr::Outer(1, ..)))
                {
                    return self.paren(inner, false, Parent::Cast);
                }
                self.open();
                self.paren(inner, false, Parent::Cast)?;
                self.close();
                self.buf.push_str("::");
                self.buf.push_str(&self.type_name(to));
            }
            // (A merged body under no collation is itself: `under_call`.)
            Expr::Collate(inner, coll, _) if crate::sql::binder::conflict_of(coll).is_some() => return self.expr(inner, showimplicit),
            // The planner folds a COLLATE into its constant, or relabels the value.
            Expr::Collate(inner, coll, _) if self.subplans.is_some() => match &**inner {
                Expr::Const(v, t) => {
                    self.constant(v, t, 0);
                    if t.default_collation() != Some(coll.as_str()) {
                        self.buf.push_str(" COLLATE ");
                        self.buf.push_str(&crate::types::collation::shown(self.cat, &self.ctx.search_path, coll));
                    }
                }
                inner if showimplicit => {
                    self.open();
                    self.paren(inner, false, Parent::Cast)?;
                    self.close();
                    self.buf.push_str("::");
                    self.buf.push_str(&self.type_name(&inner.ty()));
                }
                inner => self.paren(inner, false, Parent::Cast)?,
            },
            Expr::Collate(inner, coll, _) => {
                self.open();
                self.paren(inner, showimplicit, Parent::Cast)?;
                self.buf.push_str(" COLLATE ");
                self.buf.push_str(&crate::types::collation::shown(self.cat, &self.ctx.search_path, coll));
                self.close();
            }
            Expr::SqlSyntax(inner) => match &**inner {
                Expr::Call(def, args, ty) if self.sql_syntax(def.name, args, ty)? => {}
                inner => self.expr(inner, showimplicit)?,
            },
            // A binary-coercible cast (RelabelType): shown as written.
            Expr::Call(def, args, ty)
                if (def.name == crate::sql::binder::BINARY_COERCION
                    || def.name == crate::sql::binder::BINARY_COERCION_EXPLICIT)
                    && args.len() == 1 =>
            {
                let explicit = def.name == crate::sql::binder::BINARY_COERCION_EXPLICIT;
                return self.expr(
                    &Expr::Cast(Box::new(args[0].clone()), args[0].ty(), ty.clone(), explicit),
                    showimplicit,
                );
            }
            // A hash key that can't be hashed shows as the key.
            Expr::Call(def, args, _)
                if def.name == crate::sql::binder::INDETERMINATE_HASH
                    || def.name == crate::sql::binder::NONDETERMINISTIC_HASH =>
            {
                return self.expr(&args[0], showimplicit);
            }
            Expr::Call(def, args, ty) if crate::sql::func::sqljson::is_sqljson(def) => {
                self.sqljson(def.name, args, ty)?
            }
            Expr::Call(def, args, _) => {
                if is_operator(def.name) {
                    // generate_operator_name: a built-in one the search path wouldn't find
                    // by its name (a user operator of the same name and types earlier on
                    // the path) is qualified.
                    let shown = self.builtin_op_name(def);
                    let def = &std::sync::Arc::new(crate::sql::func::FuncDef { name: shown, ..(**def).clone() });
                    match args.as_slice() {
                        [a] => {
                            self.open();
                            self.buf.push_str(&self.op_name(def.name, def.oid, None, a));
                            self.buf.push(' ');
                            self.paren(a, true, Parent::Other)?;
                            self.close();
                        }
                        // anytextcat / textanycat are SQL functions (`$1::text || $2`) the
                        // planner inlines: a plan shows the other side cast to text.
                        [l, r]
                            if def.name == "||"
                                && self.subplans.is_some()
                                && def.args.iter().any(|t| matches!(t, DataType::AnyNonArray)) =>
                        {
                            let as_text = |x: &Expr| -> Expr {
                                if x.ty() == DataType::Text {
                                    return x.clone();
                                }
                                match x {
                                    Expr::Const(v, t) if !v.is_null() => Expr::Const(
                                        Value::text(format_value(v, t, self.ctx.fmt())),
                                        DataType::Text,
                                    ),
                                    x => Expr::Cast(
                                        Box::new(x.clone()),
                                        x.ty(),
                                        DataType::Text,
                                        true,
                                    ),
                                }
                            };
                            let (l, r) = (as_text(l), as_text(r));
                            self.binop(def.name, &l, &r)?
                        }
                        [l, r] => self.binop(&self.op_name(def.name, def.oid, Some(l), r), l, r)?,
                        _ => return None,
                    }
                    return Some(());
                }
                // A range type's constructors: qualified unless their schema is searched.
                let ctor = self
                    .cat
                    .ranges
                    .values()
                    .find_map(|r| {
                        let i = r.fn_oids.iter().take(5).position(|o| *o == def.oid)?;
                        Some(if i < 2 { r.schema } else { self.cat.multirange_schema(r) })
                    });
                let inputs = || args.iter().map(Expr::ty).collect::<Vec<_>>();
                let named: &[&str] = if def.arg_names.len() == args.len() { &def.arg_names } else { &[] };
                let name = match self.cat.functions.get(&def.oid) {
                    Some(f) if f.name == def.name => {
                        match self.cat.function_name(f, &self.ctx.search_path) {
                            n if n == quote_ident(&f.name) => shown_function(self.cat, &self.ctx.search_path, f.oid, f.schema, &f.name, &inputs(), named),
                            n => n,
                        }
                    }
                    None if let Some(schema) = ctor => {
                        self.cat.qualified_name(schema, def.name, &self.ctx.search_path)
                    }
                    // (information_schema's own, qualified unless it is on the search path:
                    // generate_function_name.)
                    _ if crate::sql::func::monitor::INFORMATION_SCHEMA_FUNCS.contains(&def.name)
                        && !self.ctx.search_path.iter().any(|s| s == "information_schema") =>
                    {
                        format!("information_schema.{}", quote_ident(def.name))
                    }
                    // (A user's function in language internal, planned as the built-in it runs but
                    // under its own name: `Binder::user_call`.)
                    _ if !super::binder::pin::builtin_function(def.name) => {
                        let _open = crate::catalog::seal::seal(false);
                        let user = self.cat.functions_named(def.name).find(|f| f.args.iter().map(|a| &a.1).eq(def.args.iter()));
                        user.map_or_else(|| quote_ident(def.name), |f| self.cat.function_name(f, &self.ctx.search_path))
                    }
                    _ => shown_function(self.cat, &self.ctx.search_path, def.oid, crate::catalog::PG_CATALOG_OID, def.name, &inputs(), named),
                };
                self.buf.push_str(&name);
                self.buf.push('(');
                // (A user's VARIADIC function takes the array it is bound with: said so, whether it was written as
                // one or as its elements, or the call wouldn't be read back.)
                let array = (self.cat.functions.get(&def.oid))
                    .is_some_and(|f| f.is_variadic() && args.len() == f.args.len() && def.arg_names.iter().all(|n| n.is_empty()));
                if (def.spread || array)
                    && let Some((last, rest)) = args.split_last()
                {
                    self.list(rest)?;
                    if !rest.is_empty() {
                        self.buf.push_str(", ");
                    }
                    self.buf.push_str("VARIADIC ");
                    self.expr(last, true)?;
                } else if self.cat.functions.contains_key(&def.oid)
                    && def.arg_names.len() == args.len()
                    && def.arg_names.iter().any(|n| !n.is_empty())
                {
                    // A call in named notation (`f(a, flag => x)`).
                    for (i, (a, n)) in args.iter().zip(&def.arg_names).enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        if !n.is_empty() {
                            self.buf.push_str(&format!("{} => ", quote_ident(n)));
                        }
                        self.expr(a, true)?;
                    }
                } else if self.subplans.is_some()
                    && !self.cat.functions.contains_key(&def.oid)
                    && args.len() < def.args.len()
                    && def.args.len() - args.len() <= def.defaults.len()
                {
                    // A plan's call has the defaults of the arguments left out
                    // (expand_function_arguments).
                    let from = def.defaults.len() - (def.args.len() - args.len());
                    let mut all = args.to_vec();
                    for (v, t) in def.defaults[from..].iter().zip(&def.args[args.len()..]) {
                        all.push(Expr::Const(v.clone(), t.clone()));
                    }
                    self.list(&all)?;
                } else {
                    self.list(args)?;
                }
                self.buf.push(')');
            }
            Expr::And(args) | Expr::Or(args) => {
                let (word, parent) = if matches!(e, Expr::And(_)) {
                    (" AND ", Parent::And)
                } else {
                    (" OR ", Parent::Or)
                };
                self.open();
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(word);
                    }
                    self.paren(a, false, parent)?;
                }
                self.close();
            }
            Expr::Not(a) => {
                self.open();
                self.buf.push_str("NOT ");
                self.paren(a, false, Parent::Not)?;
                self.close();
            }
            Expr::IsNull(a, not) => {
                self.open();
                self.paren(a, true, Parent::Other)?;
                self.buf
                    .push_str(if *not { " IS NOT NULL" } else { " IS NULL" });
                self.close();
            }
            Expr::BoolTest(a, t) => {
                self.open();
                self.paren(a, false, Parent::Other)?;
                self.buf.push_str(match t {
                    BoolTest::IsTrue => " IS TRUE",
                    BoolTest::IsNotTrue => " IS NOT TRUE",
                    BoolTest::IsFalse => " IS FALSE",
                    BoolTest::IsNotFalse => " IS NOT FALSE",
                    BoolTest::IsUnknown => " IS UNKNOWN",
                    BoolTest::IsNotUnknown => " IS NOT UNKNOWN",
                });
                self.close();
            }
            // A composite's null test (NullTest, argisrow false).
            Expr::IsDistinct(l, r, not, _)
                if matches!(&**r, Expr::Const(Value::Null, _))
                    && matches!(l.ty(), DataType::Row(_) | DataType::Record) =>
            {
                self.open();
                self.paren(l, true, Parent::Other)?;
                self.buf.push_str(if *not {
                    " IS NOT DISTINCT FROM NULL"
                } else {
                    " IS DISTINCT FROM NULL"
                });
                self.close();
            }
            Expr::IsDistinct(l, r, not, _) => {
                // IS NOT DISTINCT FROM is stored as NOT (… IS DISTINCT FROM …).
                if *not {
                    self.open();
                    self.buf.push_str("NOT ");
                }
                self.open();
                self.paren(l, true, Parent::Other)?;
                self.buf.push_str(" IS DISTINCT FROM ");
                self.paren(r, true, Parent::Other)?;
                self.close();
                if *not {
                    self.close();
                }
            }
            Expr::InList(x, list, not) => {
                let op = if *not { "<>" } else { "=" };
                let shown = match list.first() {
                    Some((v, eq)) if eq.oid < crate::catalog::FIRST_USER_OID => self.op_name(op, eq.oid, Some(x), v),
                    _ => op.to_string(),
                };
                let op = shown.as_str();
                if let [(only, _)] = list.as_slice() {
                    return self.binop(op, x, only);
                }
                self.open();
                self.paren(cross_type_arg(op, x), true, Parent::Other)?;
                self.buf.push_str(&format!(
                    " {op} {} (ARRAY[",
                    if *not { "ALL" } else { "ANY" }
                ));
                for (i, (a, _)) in list.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.expr(a, true)?;
                }
                self.buf.push_str("])");
                self.close();
            }
            Expr::ArrayOp {
                left,
                right,
                op,
                all,
            } => {
                self.open();
                self.paren(cross_type_arg(op.name, left), true, Parent::Other)?;
                let elem = right.ty().elem().cloned().unwrap_or(DataType::Unknown);
                self.buf.push_str(&format!(
                    " {} {} (",
                    self.op_name(op.name, op.oid, Some(left), &Expr::Const(Value::Null, elem)),
                    if *all { "ALL" } else { "ANY" }
                ));
                self.paren(right, true, Parent::Other)?;
                // A bare scalar sub-SELECT would read back as an ANY/ALL sublink: Postgres
                // adds a dummy coercion. (A plan's SubPlan or InitPlan Param isn't one.)
                if self.subplans.is_none()
                    && let Expr::Subquery(sq) = &**right
                    && matches!(sq.kind, crate::sql::expr::SubqueryKind::Scalar)
                {
                    let ty = self.type_name(&sq.ty);
                    self.buf.push_str("::");
                    self.buf.push_str(&ty);
                }
                self.buf.push(')');
                self.close();
            }
            Expr::Case {
                operand,
                whens,
                else_,
                ty,
            } => {
                self.keyword("CASE", 0, INDENT, 0);
                if let Some(o) = operand {
                    self.buf.push(' ');
                    self.expr(o, true)?;
                }
                let space = |d: &mut Self| {
                    if NO_INDENT.get() {
                        d.buf.push(' ');
                    }
                };
                for (w, r) in whens {
                    space(self);
                    self.keyword("WHEN ", 0, 0, 0);
                    match (operand, w) {
                        // Only the right side of the `CASE x WHEN v` comparison.
                        // (An implicit coercion of the CaseTestExpr stripped.)
                        (Some(_), Expr::Call(_, args, _))
                            if args.len() == 2 && case_test_under(&args[0]) =>
                        {
                            self.expr(&args[1], false)?
                        }
                        (Some(_), _) => return None,
                        (None, w) => self.expr(w, false)?,
                    }
                    self.buf.push_str(" THEN ");
                    self.expr(r, true)?;
                }
                space(self);
                self.keyword("ELSE ", 0, 0, 0);
                match else_ {
                    Some(x) => self.expr(x, true)?,
                    None => self.constant(&Value::Null, ty, 0),
                }
                space(self);
                self.keyword("END", -INDENT, 0, 0);
            }
            Expr::Coalesce(..) if self.merged_column(e) => {}
            Expr::Xml(x) => self.xml_expr(x)?,
            Expr::RowCompare(rc) => {
                let (ls, rs) = rc.sides();
                self.buf.push_str("(ROW(");
                for (i, a) in ls.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.expr_toplevel(a)?;
                }
                // (The name of the first pair's operator does for all: get_rule_expr.)
                let op = match rc.cmps.first()? {
                    Expr::Call(d, args, _) if args.len() == 2 => self.op_name(self.builtin_op_name(d), d.oid, Some(&args[0]), &args[1]),
                    _ => rc.op.to_string(),
                };
                self.buf.push_str(&format!(") {op} ROW("));
                for (i, a) in rs.iter().enumerate() {
                    if i > 0 {
                        self.buf.push_str(", ");
                    }
                    self.expr_toplevel(a)?;
                }
                self.buf.push_str("))");
            }
            Expr::Coalesce(args, _) => {
                self.buf.push_str("COALESCE(");
                self.list(args)?;
                self.buf.push(')');
            }
            Expr::MinMax(args, greatest, _, _) => {
                self.buf
                    .push_str(if *greatest { "GREATEST(" } else { "LEAST(" });
                self.list(args)?;
                self.buf.push(')');
            }
            Expr::NullIf(a, b, _, _) => {
                self.buf.push_str("NULLIF(");
                self.expr(a, true)?;
                self.buf.push_str(", ");
                self.expr(b, true)?;
                self.buf.push(')');
            }
            Expr::Array(items, ty) => {
                self.buf.push_str("ARRAY");
                self.array_items(items)?;
                // An empty ARRAY[] needs its type spelled out.
                if items.is_empty() {
                    self.buf.push_str("::");
                    self.buf.push_str(&self.type_name(ty));
                }
            }
            // (The planner's eval_const_expressions makes a ROW() of constants one.)
            Expr::Row(_, ty) if self.subplans.is_some() && const_row(e).is_some() => {
                self.constant(&const_row(e)?, ty, 0);
            }
            Expr::Row(items, ty) => match self.whole_row(e) {
                // (A partitioned table's whole row in a plan: its partition's row converted
                // to the parent's type, a ConvertRowtypeExpr.)
                Some(name)
                    if self.subplans.is_some()
                        && matches!(ty, DataType::Row(rt) if rt.oid != 0
                            && self.cat.tables.values().any(|t| t.rowtype == rt.oid && t.partkey.is_some())) =>
                {
                    let tn = self.type_name(ty);
                    self.buf.push_str(&format!("(({}.*)::{tn})", quote_ident(&name)));
                }
                Some(name) => {
                    self.buf.push_str(&quote_ident(&name));
                    self.buf.push_str(".*");
                }
                None => {
                    self.buf.push_str("ROW(");
                    for (i, a) in items.iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        match a {
                            // (A column the type got since: `Binder::coerce_unchecked`.)
                            Expr::Const(Value::Null, DataType::Void) => self.buf.push_str("NULL"),
                            a => self.expr_toplevel(a)?,
                        }
                    }
                    self.buf.push(')');
                }
            },
            Expr::Subscript(base, idx, _) => {
                // (A domain CHECK's VALUE is no Var: `(VALUE)[1]`. It prints as the bare
                // word, which a column's quoted name never is.)
                let bare = match &**base {
                    Expr::Col(i, _) => self.cols.get(*i).map(String::as_str) != Some("VALUE"),
                    Expr::Field(..) => true,
                    _ => false,
                };
                if !bare {
                    self.buf.push('(');
                }
                self.expr(base, true)?;
                if !bare {
                    self.buf.push(')');
                }
                for (lo, hi, slice) in idx {
                    self.buf.push('[');
                    if let Some(lo) = lo {
                        self.expr(lo, true)?;
                    }
                    if *slice {
                        self.buf.push(':');
                        if let Some(hi) = hi {
                            self.expr(hi, true)?;
                        }
                    }
                    self.buf.push(']');
                }
            }
            // A multiple-column assignment's subquery's column (EXPLAIN): `(SubPlan n).colk`.
            Expr::Field(_, i, _)
                if self.subplans.is_some() && crate::sql::expr::multi_assign_field(e).is_some() =>
            {
                let (sq, _) = crate::sql::expr::multi_assign_field(e)?;
                let label = self.subplans?.get(&sq.id)?;
                self.buf.push_str(&format!("({}).col{}", label.name, i + 1));
            }
            Expr::Field(base, i, _) => {
                let DataType::Row(fields) = base.ty() else {
                    return None;
                };
                let name = quote_ident(&fields.get(*i)?.0);
                let bare = matches!(**base, Expr::Subscript(..) | Expr::Field(..));
                if !bare {
                    self.buf.push('(');
                }
                self.expr(base, true)?;
                if !bare {
                    self.buf.push(')');
                }
                self.buf.push('.');
                self.buf.push_str(&name);
            }
            // An assignment SubscriptingRef / FieldStore (an UPDATE's new value): the
            // container (in parentheses unless a column), its subscripts or field, those of
            // the assignments nested in the value (processIndirection), ` := `, the value.
            Expr::Assign {
                base,
                subs,
                field,
                value,
                ..
            } => {
                let bare = matches!(**base, Expr::Col(..) | Expr::Outer(..) | Expr::Field(..));
                if !bare {
                    self.buf.push('(');
                }
                self.expr(base, true)?;
                if !bare {
                    self.buf.push(')');
                }
                let mut at: (&Expr, &[(Option<Expr>, Option<Expr>, bool)], Option<usize>, &Expr) =
                    (base, subs, *field, value);
                loop {
                    let (b, ss, f, v) = at;
                    for (lo, hi, slice) in ss {
                        self.buf.push('[');
                        if let Some(lo) = lo {
                            self.expr(lo, true)?;
                        }
                        if *slice {
                            self.buf.push(':');
                            if let Some(hi) = hi {
                                self.expr(hi, true)?;
                            }
                        }
                        self.buf.push(']');
                    }
                    if let Some(f) = f {
                        let DataType::Row(fields) = b.ty() else {
                            return None;
                        };
                        self.buf.push('.');
                        self.buf.push_str(&quote_ident(&fields.get(f)?.0));
                    }
                    match v {
                        Expr::Assign {
                            base, subs, field, value, ..
                        } => at = (base, subs, *field, value),
                        v => {
                            self.buf.push_str(" := ");
                            self.expr(v, true)?;
                            break;
                        }
                    }
                }
            }
            Expr::Default(_) => self.buf.push_str("DEFAULT"),
            Expr::CoerceToDomain(inner, d) if d.transparent() => self.expr(inner, showimplicit)?,
            Expr::CoerceToDomain(inner, d) => {
                match &**inner {
                    // (A constant of an array-of-domain type is that type's own: array_in
                    // read the literal as it, `'{1}'::d[]`, `NULL::d[]`.)
                    Expr::Const(v, t) if d.array => self.constant(v, t, -1),
                    // (In a plan, a constant coerced to a domain without constraints is a
                    // constant of the domain, the coercion a relabel 18.6's planner folds:
                    // `'1'::d`.)
                    Expr::Const(v, t)
                        if self.subplans.is_some()
                            && !v.is_null()
                            && !d.tag
                            && !d.not_null
                            && d.checks.is_empty()
                            && d.base.is_none()
                            && d.fields.is_empty() =>
                    {
                        let text = format_value(v, t, self.ctx.fmt());
                        self.buf.push_str(&format!("'{}'", text.replace('\'', "''")));
                    }
                    _ => {
                        self.open();
                        self.paren(inner, false, Parent::Cast)?;
                        self.close();
                    }
                }
                self.buf.push_str("::");
                let name = match self.cat.domain_type(d.oid) {
                    Some((x, array)) => format!(
                        "{}{}",
                        self.cat
                            .qualified_name(x.schema, &x.name, &self.ctx.search_path),
                        if array { "[]" } else { "" }
                    ),
                    None => quote_ident(&d.name),
                };
                self.buf.push_str(&name);
            }
            Expr::Outer(level, i, _) => self
                .buf
                .push_str(self.outer.get(level.checked_sub(1)?)?.get(*i)?),
            Expr::Subquery(sq) if self.subplans.is_none() => self.sublink(sq)?,
            Expr::Subquery(sq) => self.subplan(sq)?,
            Expr::Window(i, _) => self.window_func(*i)?,
            Expr::Grouping(pos) => self.grouping(pos)?,
            Expr::Srf(i, _) => self.srf(*i)?,
            _ => return None,
        }
        Some(())
    }

    /// `get_agg_expr`.
    /// A SQL/JSON value argument: `text FORMAT JSON` where it is read as json.
    fn json_value_arg(&mut self, e: &Expr) -> Option<()> {
        match e {
            // bytea FORMAT JSON [ENCODING …]: read through convert_from (a `name` encoding
            // was written, a `text` one is the default).
            Expr::Cast(inner, DataType::Text, DataType::Json, explicit)
                if matches!(&**inner, Expr::Call(d, a, _) if d.name == "convert_from" && a.len() == 2) =>
            {
                let explicit = *explicit;
                let Expr::Call(_, a, _) = &**inner else {
                    return None;
                };
                self.expr(&a[0], false)?;
                self.buf.push_str(" FORMAT JSON");
                // (The default, UTF8, isn't shown when not written: the window path's
                // explicit cast.)
                if let Expr::Const(Value::Text(enc), DataType::Name) = &a[1]
                    && (!explicit || !enc.eq_ignore_ascii_case("utf8"))
                {
                    self.buf.push_str(" ENCODING ");
                    self.buf.push_str(enc);
                }
            }
            Expr::Cast(inner, DataType::Text, DataType::Json, false) => {
                self.expr(inner, false)?;
                self.buf.push_str(" FORMAT JSON");
            }
            e => self.expr(e, false)?,
        }
        Some(())
    }

    /// An object key: a literal shows without its type.
    fn json_key(&mut self, e: &Expr) -> Option<()> {
        match e {
            Expr::Const(v, t) if matches!(t, DataType::Text) => self.constant(v, t, -1),
            e => self.expr(e, false)?,
        }
        Some(())
    }

    /// `get_json_constructor` / `get_json_expr` and IS JSON.
    fn sqljson(&mut self, name: &str, args: &[Expr], ty: &DataType) -> Option<()> {
        use crate::sql::func::sqljson::{self as sj, Behavior, FuncOpts, Op, Wrapper};
        let flags = |e: &Expr| match e {
            Expr::Const(Value::Int8(i), _) => *i,
            _ => 0,
        };
        let returning = |d: &mut Self| {
            d.buf.push_str(" RETURNING ");
            d.buf.push_str(&d.type_name(ty));
        };
        match name {
            "JSON_OBJECT" | "JSON_ARRAY" => {
                let f = flags(&args[0]);
                self.buf.push_str(name);
                self.buf.push('(');
                if name == "JSON_OBJECT" {
                    for (i, pair) in args[1..].chunks(2).enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.json_key(&pair[0])?;
                        self.buf.push_str(" : ");
                        self.json_value_arg(pair.get(1)?)?;
                    }
                    if f & sj::ABSENT_ON_NULL != 0 {
                        self.buf.push_str(" ABSENT ON NULL");
                    }
                } else {
                    for (i, a) in args[1..].iter().enumerate() {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.json_value_arg(a)?;
                    }
                    if f & sj::ABSENT_ON_NULL == 0 {
                        self.buf.push_str(" NULL ON NULL");
                    }
                }
                if f & sj::UNIQUE_KEYS != 0 {
                    self.buf.push_str(" WITH UNIQUE KEYS");
                }
                returning(self);
                self.buf.push(')');
            }
            "JSON" => {
                self.buf.push_str("JSON(");
                self.json_value_arg(&args[1])?;
                if flags(&args[0]) & sj::UNIQUE_KEYS != 0 {
                    self.buf.push_str(" WITH UNIQUE KEYS");
                }
                self.buf.push(')');
            }
            "JSON_SCALAR" => {
                self.buf.push_str("JSON_SCALAR(");
                self.expr(&args[0], false)?;
                self.buf.push(')');
            }
            "JSON_SERIALIZE" => {
                self.buf.push_str("JSON_SERIALIZE(");
                self.json_value_arg(&args[0])?;
                returning(self);
                self.buf.push(')');
            }
            "IS JSON" => {
                let f = flags(&args[0]);
                self.open();
                self.paren(&args[1], false, Parent::Other)?;
                self.buf.push_str(" IS JSON");
                self.buf.push_str(match f & 3 {
                    sj::IS_OBJECT => " OBJECT",
                    sj::IS_ARRAY => " ARRAY",
                    sj::IS_SCALAR => " SCALAR",
                    _ => "",
                });
                if f & 4 != 0 {
                    self.buf.push_str(" WITH UNIQUE KEYS");
                }
                self.close();
            }
            _ => {
                let o = FuncOpts::unpack(flags(&args[2]));
                self.buf.push_str(name);
                self.buf.push('(');
                match &args[0] {
                    // EXPLAIN shows the planned tree, where a constant context item is
                    // already jsonb.
                    Expr::Const(Value::Text(t) | Value::Json(t), _) if self.subplans.is_some() => {
                        let j = crate::types::json::parse_jsonb(t).ok()?;
                        self.constant(&Value::Jsonb(std::sync::Arc::new(j)), &DataType::Jsonb, 0);
                    }
                    e => self.json_value_arg(e)?,
                }
                self.buf.push_str(", ");
                match &args[1] {
                    Expr::Const(v, t) => self.constant(v, t, -1),
                    e => self.expr(e, false)?,
                }
                if let Expr::Const(Value::Array(names), _) = &args[5]
                    && !names.items.is_empty()
                {
                    self.buf.push_str(" PASSING ");
                    for (i, (n, v)) in names
                        .items
                        .iter()
                        .zip(&args[sj::FUNC_FIXED_ARGS..])
                        .enumerate()
                    {
                        if i > 0 {
                            self.buf.push_str(", ");
                        }
                        self.json_value_arg(v)?;
                        self.buf.push_str(" AS ");
                        self.buf
                            .push_str(&quote_ident(n.as_str().unwrap_or_default()));
                    }
                }
                if o.op != Op::Exists || !matches!(ty, DataType::Bool) {
                    returning(self);
                }
                if o.op == Op::Query {
                    self.buf.push_str(match o.wrapper {
                        Wrapper::Conditional => " WITH CONDITIONAL WRAPPER",
                        Wrapper::Unconditional => " WITH UNCONDITIONAL WRAPPER",
                        _ => " WITHOUT WRAPPER",
                    });
                    self.buf.push_str(if o.omit_quotes {
                        " OMIT QUOTES"
                    } else {
                        " KEEP QUOTES"
                    });
                }
                let default = FuncOpts::default_behavior(o.op);
                for (b, e, word) in [
                    (o.on_empty, &args[3], "EMPTY"),
                    (o.on_error, &args[4], "ERROR"),
                ] {
                    if b == default {
                        continue;
                    }
                    self.buf.push(' ');
                    self.buf.push_str(b.word());
                    if b == Behavior::Default {
                        self.buf.push(' ');
                        self.expr(e, false)?;
                    }
                    self.buf.push_str(" ON ");
                    self.buf.push_str(word);
                }
                self.buf.push(')');
            }
        }
        Some(())
    }

    /// The name a call of the user's function `oid` with these arguments shows (generate_function_name). None: there is none.
    pub(super) fn user_function(&self, oid: u32, args: &[Expr]) -> Option<String> {
        let f = self.cat.functions.get(&oid)?;
        let name = self.cat.function_name(f, &self.ctx.search_path);
        if name != quote_ident(&f.name) {
            return Some(name);
        }
        let inputs: Vec<DataType> = args.iter().map(Expr::ty).collect();
        Some(shown_function(self.cat, &self.ctx.search_path, f.oid, f.schema, &f.name, &inputs, &[]))
    }

    fn aggregate(&mut self, a: &AggCall) -> Option<()> {
        // An ordered-set aggregate: its direct arguments (casts shown), then WITHIN GROUP.
        // (`mode()` has none.)
        if !a.direct.is_empty() || a.user.is_none() && a.def.sig.name == "mode" {
            if a.user.is_some() {
                self.buf.push_str(a.def.sig.name);
            } else {
                self.buf.push_str(&quote_ident(a.def.sig.name));
            }
            self.buf.push('(');
            self.list(&a.direct)?;
            self.buf.push_str(") WITHIN GROUP (ORDER BY ");
            if a.order_by.is_empty() {
                self.list(&a.args)?;
            }
            for (i, k) in a.order_by.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(&k.expr, false)?;
                self.sort_suffix(k);
            }
            self.buf.push(')');
            if let Some(f) = &a.filter {
                self.buf.push_str(" FILTER (WHERE ");
                self.expr(f, false)?;
                self.buf.push(')');
            }
            return Some(());
        }
        if a.json_ctor {
            return self.json_aggregate(a);
        }
        if a.user.is_some() {
            let shown = self.user_function(a.def.sig.oid, &a.args).unwrap_or_else(|| a.def.sig.name.to_string());
            self.buf.push_str(&shown);
        } else {
            let inputs: Vec<DataType> = a.args.iter().map(Expr::ty).collect();
            let sig = &a.def.sig;
            self.buf.push_str(&shown_function(self.cat, &self.ctx.search_path, sig.oid, crate::catalog::PG_CATALOG_OID, sig.name, &inputs, &[]));
        }
        self.buf.push('(');
        if a.distinct {
            self.buf.push_str("DISTINCT ");
        }
        if a.args.is_empty() {
            self.buf.push('*');
        } else if a.def.sig.spread
            && let Some((last, rest)) = a.args.split_last()
        {
            // (aggvariadic: the variadic arguments' array, as written or as built.)
            self.list(rest)?;
            if !rest.is_empty() {
                self.buf.push_str(", ");
            }
            self.buf.push_str("VARIADIC ");
            self.expr(last, true)?;
        } else {
            self.list(&a.args)?;
        }
        if !a.order_by.is_empty() {
            self.buf.push_str(" ORDER BY ");
            for (i, k) in a.order_by.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(&k.expr, true)?;
                self.sort_suffix(k);
            }
        }
        self.buf.push(')');
        if let Some(f) = &a.filter {
            self.buf.push_str(" FILTER (WHERE ");
            self.expr(f, false)?;
            self.buf.push(')');
        }
        Some(())
    }

    /// JSON_ARRAYAGG / JSON_OBJECTAGG.
    fn json_aggregate(&mut self, a: &AggCall) -> Option<()> {
        self.json_aggregate_as(a, None)
    }

    /// JSON_ARRAYAGG / JSON_OBJECTAGG, RETURNING `ret` when its json is cast to that.
    fn json_aggregate_as(&mut self, a: &AggCall, ret: Option<&DataType>) -> Option<()> {
        let name = a.def.sig.name;
        let object = name.contains("object");
        self.buf.push_str(if object {
            "JSON_OBJECTAGG("
        } else {
            "JSON_ARRAYAGG("
        });
        if object {
            self.expr(a.args.first()?, false)?;
            self.buf.push_str(" : ");
            self.json_value_arg(a.args.get(1)?)?;
        } else {
            self.json_value_arg(a.args.first()?)?;
        }
        if !a.order_by.is_empty() {
            self.buf.push_str(" ORDER BY ");
            for (i, k) in a.order_by.iter().enumerate() {
                if i > 0 {
                    self.buf.push_str(", ");
                }
                self.expr(&k.expr, true)?;
                self.sort_suffix(k);
            }
        }
        let strict = name.ends_with("_strict");
        if object && strict {
            self.buf.push_str(" ABSENT ON NULL");
        } else if !object && !strict {
            self.buf.push_str(" NULL ON NULL");
        }
        if name.contains("_unique") {
            self.buf.push_str(" WITH UNIQUE KEYS");
        }
        match ret {
            Some(t) => {
                self.buf.push_str(" RETURNING ");
                self.buf.push_str(&self.type_name(t));
            }
            None => self.buf.push_str(if name.starts_with("jsonb") {
                " RETURNING jsonb"
            } else {
                " RETURNING json"
            }),
        }
        self.buf.push(')');
        if let Some(f) = &a.filter {
            self.buf.push_str(" FILTER (WHERE ");
            self.expr(f, false)?;
            self.buf.push(')');
        }
        Some(())
    }

    fn sort_suffix(&mut self, k: &SortKey) {
        // A user operator class's ordering operator (generate_operator_name: qualified
        // when its schema isn't searched).
        if let Some(o) = (k.ordering_op().filter(|oid| !self.cat.is_default_order(*oid, &k.expr.ty())))
            .and_then(|oid| self.cat.operators.get(&oid).cloned())
        {
            let name = self.cat.operator_name(&o, &self.ctx.search_path);
            self.buf.push_str(" USING ");
            if name.contains('.') {
                self.buf.push_str(&format!("OPERATOR({name})"));
            } else {
                self.buf.push_str(&name);
            }
            self.buf.push_str(if k.nulls_first { " NULLS FIRST" } else { " NULLS LAST" });
            return;
        }
        // A non-default family's ordering operator (text_pattern_ops, record_image_ops).
        if let Some(op) = &k.using
            && op.coll.is_none()
            && matches!(op.name, "~<~" | "*<")
        {
            let shown = match (op.name, k.desc) {
                ("~<~", true) => "~>~",
                ("*<", true) => "*>",
                (n, _) => n,
            };
            self.buf.push_str(" USING ");
            self.buf.push_str(shown);
            self.buf.push_str(if k.nulls_first { " NULLS FIRST" } else { " NULLS LAST" });
            return;
        }
        if k.desc {
            self.buf.push_str(" DESC");
            if !k.nulls_first {
                self.buf.push_str(" NULLS LAST");
            }
        } else if k.nulls_first {
            self.buf.push_str(" NULLS FIRST");
        }
    }

    /// `get_rule_sortgroupclause`: GROUP BY / ORDER BY items. Constants get a type label and
    /// function-like expressions parentheses, so they can't be read as output-column references.
    fn sort_group_item(&mut self, e: &Expr) -> Option<()> {
        match e {
            Expr::Col(..) | Expr::Outer(..) => self.expr(e, false),
            Expr::Const(v, t) => {
                self.constant(v, t, 1);
                Some(())
            }
            e => {
                let paren = self.pretty
                    || matches!(e, Expr::Call(d, ..) if !is_operator(d.name))
                    || matches!(e, Expr::Agg(..) | Expr::Window(..))
                    || matches!(e, Expr::SqlSyntax(c) if !matches!(&**c, Expr::Call(d, ..) if sql_value_function(d.name).is_some()));
                if paren {
                    self.buf.push('(');
                }
                self.expr(e, true)?;
                if paren {
                    self.buf.push(')');
                }
                Some(())
            }
        }
    }

    /// The elements of an ARRAY[] (nested ones are ArrayExprs too, so they print as
    /// `ARRAY[...]`).
    fn array_items(&mut self, items: &[Expr]) -> Option<()> {
        self.buf.push('[');
        self.list(items)?;
        self.buf.push(']');
        Some(())
    }

    /// `format_type_with_typemod`: like `display`, except that `bpchar` without a length
    /// stays `bpchar` (`character` alone would mean `character(1)`).
    fn type_name(&self, t: &DataType) -> String {
        match t {
            DataType::Bpchar(m) if *m < 0 => "bpchar".into(),
            // (`bit` alone would read back as bit(1).)
            DataType::Bit(m) if *m < 0 => "\"bit\"".into(),
            DataType::Array(e) if matches!(**e, DataType::Bit(m) if m < 0) => "\"bit\"[]".into(),
            DataType::Array(e) if matches!(**e, DataType::Bpchar(m) if m < 0) => "bpchar[]".into(),
            // (User types qualified unless visible, as format_type_be has them.)
            t => self.cat.format_type(t, None, &self.ctx.search_path),
        }
    }

    /// `get_const_expr`: `showtype` -1 never labels, 0 labels when the literal alone would be
    /// read as another type.
    fn constant(&mut self, v: &Value, t: &DataType, showtype: i32) {
        if v.is_null() {
            self.buf.push_str("NULL");
            if showtype >= 0 {
                self.buf.push_str("::");
                self.buf.push_str(&self.type_name(t));
            }
            return;
        }
        let text = {
            // (How an object's name shows now, whatever definition is printed.)
            let _open = crate::catalog::seal::seal(false);
            format_value(v, t, self.ctx.fmt())
        };
        let mut label = match t {
            DataType::Int4 => {
                if text.starts_with('-') {
                    self.buf.push_str(&format!("'{text}'"));
                    true
                } else {
                    self.buf.push_str(&text);
                    false
                }
            }
            DataType::Numeric(_) => {
                if text.starts_with(|c: char| c.is_ascii_digit()) && text.contains(['e', 'E', '.'])
                {
                    self.buf.push_str(&text);
                    false
                } else {
                    self.buf.push_str(&format!("'{text}'"));
                    true
                }
            }
            DataType::Bool => {
                self.buf.push_str(if matches!(v, Value::Bool(true)) {
                    "true"
                } else {
                    "false"
                });
                false
            }
            _ => {
                self.buf.push('\'');
                self.buf.push_str(&text.replace('\'', "''"));
                self.buf.push('\'');
                true
            }
        };
        if showtype < 0 {
            return;
        }
        match t {
            DataType::Bool | DataType::Unknown => label = false,
            DataType::Int4 => {}
            DataType::Numeric(m) => label |= *m >= 0,
            _ => label = true,
        }
        if label || showtype > 0 {
            self.buf.push_str("::");
            self.buf.push_str(&self.type_name(t));
        }
    }
}

/// The definition `d`, printed as Postgres prints its stored tree; an error when its table has no
/// answer to a question of the printer's.
pub fn def_text(ctx: &ExecCtx, place: Place, d: &crate::catalog::Def, pretty: bool) -> crate::Result<String> {
    let _looking = crate::sql::binder::look();
    use super::binder::decisions::take_missed;
    // (One that can't be told what it means: as it is.)
    if let Some(why) = untold(ctx, &d.uses) {
        return Ok(stand_in(ctx, place, d, &why));
    }
    let (node, mode) = d.look_expr()?.apart();
    take_missed();
    let mut b = super::binder::Binder::new(ctx, vec![]);
    let (shown, _) = b.with_mode(mode, |b| Ok(print_at(b, ctx, place, &node, pretty)));
    match (shown?, take_missed()) {
        (Some(t), _) => Ok(t),
        (None, Some(m)) => Err(crate::error::internal(m)),
        (None, None) => Err(unprintable()),
    }
}

/// What is shown in the place of definition `d`, which can't be: a text closed in itself that fails wherever it is read
/// (`failing`), for pg_dump writes it into a statement as it is. But a table restored without a restrictive policy shows what that
/// hid: that one hides all.
fn stand_in(ctx: &ExecCtx, place: Place, d: &crate::catalog::Def, why: &str) -> String {
    let is = |x: &crate::catalog::Def| std::sync::Arc::ptr_eq(&x.uses, &d.uses);
    if let Place::Policy(t) = place
        && ctx.catalog().policies.values().any(|p| !p.permissive && p.table == t.oid && p.qual.iter().chain(&p.with_check).any(is))
    {
        return format!("false {}", remark(&format!("{why}. It was: {}", d.sql)));
    }
    // (In the middle of CREATE TABLE: the table would be missing after a restore, with its rows.)
    match place {
        Place::Default(ty, _) => return fails_when_used(ctx, ty, &d.sql, why, None),
        Place::Generated(t, ty, name) | Place::Virtual(t, ty, name, _) if t.columns.iter().any(|c| c.name == *name && !c.dropped && c.virtual_gen) => {
            if let Some(c) = t.columns.iter().find(|c| !c.dropped && c.generated.is_none()) {
                return fails_when_used(ctx, ty, &d.sql, why, Some(&c.name));
            }
        }
        _ => {}
    }
    failing(&d.sql, why)
}

/// An expression of type `ty` that every server takes, and that fails where its value is asked for, with why it does: no text of
/// this kind is a boolean. (`over`: a column it is made to depend on. A generated column's is planned as its table is made, and
/// over constants alone it would fail there.)
fn fails_when_used(ctx: &ExecCtx, ty: &DataType, text: &str, why: &str, over: Option<&str>) -> String {
    let mut said = quoted(&format!("{why}. It was: {text}"));
    if let Some(c) = over {
        said = format!("({said} || CASE WHEN {} IS NULL THEN ''::text ELSE ''::text END)", crate::catalog::quote_ident(c));
    }
    format!("CASE WHEN ({said}::text)::boolean THEN NULL::{} END", ctx.catalog().format_type(ty, None, &ctx.search_path))
}

/// Says that `what` can't be printed, in a warning; and why a text stands there instead.
fn cannot_print(ctx: &ExecCtx, what: &str) -> String {
    let what = format!("{what} can't be printed");
    ctx.notice(crate::session::warning(crate::error::code::FEATURE_NOT_SUPPORTED, what.clone()));
    format!("{what}: this is how it is stored")
}

/// `def_text` for a catalog's column and pg_get_expr and its kin: never an error, and never an error's message, which would be read
/// as the definition (its apostrophe opened a string in a dump, and took the statements after it along).
pub fn def_shown(ctx: &ExecCtx, place: Place, d: &crate::catalog::Def, pretty: bool) -> String {
    def_text(ctx, place, d, pretty).unwrap_or_else(|_| {
        let of = place.table().map_or_else(String::new, |t| format!(" of {}", t.name));
        stand_in(ctx, place, d, &cannot_print(ctx, &format!("a definition{of}")))
    })
}

/// A part of rule `r`, its condition or an action, as `print` has it, or what stands for it.
fn rule_part(ctx: &ExecCtx, r: &crate::catalog::Rule, d: &crate::catalog::Def, print: impl FnOnce() -> Option<String>) -> String {
    if let Some(shown) = as_stored(ctx, &d.uses, &d.sql) {
        return shown;
    }
    match known(print) {
        Ok(Some(shown)) => shown,
        _ => failing(&d.sql, &cannot_print(ctx, &format!("rule {}", r.name))),
    }
}

/// An exclusion constraint's operator over a key of type `ty`: its pg_operator oid and
/// generate_operator_name's name for it.
pub fn exclusion_operator(ctx: &ExecCtx, ty: &DataType, d: &crate::catalog::Def) -> Option<(u32, String)> {
    let Expr::Call(def, ..) = def_tree(ctx, Place::Exclude(ty), d)? else { return None };
    let cat = ctx.catalog();
    // (The one it means, never one that has the same function: anybody may have made that.)
    if let Some(o) = d.uses.operator()?.map(|oid| cat.operators.get(&oid)) {
        let o = o?;
        let shown = cat.operator_name(o, &ctx.search_path);
        return Some((o.oid, if shown == o.name { shown } else { format!("OPERATOR({shown})") }));
    }
    let hidden = super::binder::Binder::new(ctx, Vec::new()).found_operator(def.name, Some(ty), ty).is_some();
    let shown = if hidden { format!("OPERATOR(pg_catalog.{})", def.name) } else { def.name.to_string() };
    Some((crate::sql::func::oper_row(def.name, &def).oid, shown))
}

/// Partition `t`'s constraint as a definition over it: the keys in it mean what they do in their tables,
/// the rest is the engine's own, so of the users' functions, operators and casts only those of the keys are
/// there to be found. `folded`: as eval_const_expressions leaves it.
pub fn partition_constraint(
    ctx: &ExecCtx,
    cat: &std::sync::Arc<Catalog>,
    t: &std::sync::Arc<crate::catalog::Table>,
    folded: bool,
) -> crate::Result<Option<crate::catalog::Def>> {
    use super::binder::decisions::{Decisions, Mode};
    use crate::catalog::partition;
    let sql = if folded { partition::constraint_sql_folded(cat, t.oid) } else { partition::constraint_sql(cat, t.oid) };
    let Some(sql) = sql else { return Ok(None) };
    let node = super::binder::ast::parse_written_expr(&sql)?;
    let keys = partition::constraint_uses(cat, t.oid)?;
    let theirs: std::collections::HashSet<u32> = keys.users().map(|(_, oid)| oid).collect();
    let others = (cat.functions.values().map(|f| f.oid)).chain(cat.operators.keys().copied()).filter(|o| !theirs.contains(o)).collect();
    let mut known = (**cat).clone();
    known.casts.retain(|_, c| keys.casts.iter().any(|(from, to, _)| (*from, *to) == (c.source, c.target)));
    let known = std::sync::Arc::new(known);
    let nctx = ctx.child_with_path(ctx.params, crate::catalog::names::SearchPath::engine([]));
    let mode = {
        let _hide = crate::catalog::seal::hide(others);
        bind_expr_every_way(&nctx.child_over(known.clone()), &known, Place::Check(t), &node, Mode::Record(Decisions::recording()))
    };
    super::binder::note_catalog(cat);
    let Mode::Record(uses) = mode? else { return Err(crate::error::internal("definition not recorded")) };
    let uses = uses.answered_as(&keys).unwrap_or(uses);
    Ok(Some(crate::catalog::Def { sql, uses: std::sync::Arc::new(uses) }))
}

/// The definition `d` bound as it is printed.
pub fn def_tree(ctx: &ExecCtx, place: Place, d: &crate::catalog::Def) -> Option<Expr> {
    let _looking = crate::sql::binder::look();
    let (node, mode) = d.look_expr().ok()?.apart();
    let mut b = super::binder::Binder::new(ctx, vec![]);
    b.with_mode(mode, |b| Ok(bind_shown(b, place, &node))).0.ok()?
}

/// An expression bound for display. (A condition without its coercion to boolean, which isn't shown.)
fn bind_shown(b: &mut super::binder::Binder, place: Place, node: &pg_query::protobuf::Node) -> Option<Expr> {
    b.deparse = true;
    match place {
        Place::Check(t) | Place::Predicate(t) => b.bind_here_over(t, node, Clause::Check).ok(),
        Place::Policy(t) => b.bind_here_over(t, node, Clause::Policy).ok(),
        _ => b.bind_at(place, node).ok(),
    }
}

/// An expression where it stands, printed; None when it can't be faithfully.
pub(crate) fn print_at<'b, 'a>(
    b: &mut super::binder::Binder<'b, 'a>,
    ctx: &ExecCtx<'a>,
    place: Place,
    node: &pg_query::protobuf::Node,
    pretty: bool,
) -> Option<String> {
    let Some(table) = place.table() else {
        let value = ["VALUE".to_string()];
        let operands = ["a".to_string(), "b".to_string()];
        let cols: &[String] = match place {
            Place::Domain(..) => &value,
            Place::Exclude(_) => &operands,
            _ => &[],
        };
        return deparse(&bind_shown(b, place, node)?, cols, ctx, pretty);
    };
    if matches!(place, Place::When(_)) {
        // (pg_get_triggerdef: columns as `old.x` / `new.x`.)
        let cols: Vec<String> =
            ["old", "new"].iter().flat_map(|r| table.columns.iter().map(move |c| format!("{r}.{}", quote_ident(&c.name)))).collect();
        return deparse(&bind_shown(b, place, node)?, &cols, ctx, pretty);
    }
    // (System columns, `tableoid`, follow the table's: `bind_here_over`.)
    let mut cols = column_names(table);
    cols.extend(crate::exec::scan::SYS_COLS.iter().map(|(n, _)| n.to_string()));
    // (Its whole-row reference shows as `table.*`.)
    let prev = STORED_TABLE.replace(Some((table.rowtype, table.name.clone())));
    let _restore = Restore(prev);
    match bind_shown(b, place, node).and_then(|e| deparse(&e, &cols, ctx, pretty)) {
        Some(t) => Some(t),
        // With a subquery (a policy's), printed as the view printer prints one.
        None => query::stored_expr_query(b, ctx, table, node, pretty),
    }
}

/// `bind_every_way` of an expression where it stands.
pub(crate) fn bind_expr_every_way<'b, 'a>(
    ctx: &'b ExecCtx<'a>,
    cat: &std::sync::Arc<crate::catalog::Catalog>,
    place: Place,
    node: &pg_query::protobuf::Node,
    mode: super::binder::decisions::Mode,
) -> crate::Result<super::binder::decisions::Mode> {
    use super::binder::Binder;
    type Way<'w, 'b, 'a> = &'w dyn Fn(&mut Binder<'b, 'a>) -> crate::Result<()>;
    let ways: [Way<'_, 'b, 'a>; 6] = [
        &|b| b.bind_at(place, node).map(|_| ()),
        &|b| {
            b.unplanned = true;
            b.bind_at(place, node).map(|_| ())
        },
        &|b| {
            (b.deparse, b.deps) = (true, Some(Vec::new()));
            b.bind_at(place, node).map(|_| ())
        },
        // (A trigger fired.)
        &|b| match place {
            Place::When(t) => b.bind_trigger_when(t, node, true).map(|_| ()),
            _ => Ok(()),
        },
        &|b| {
            print_at(b, ctx, place, node, false);
            Ok(())
        },
        &|b| {
            super::nodetree::tree_at(b, place, node);
            Ok(())
        },
    ];
    run_ways(ctx, cat, &ways, mode)
}

/// An expression already printed under the session's search path (what pg_attrdef.adbin shows), printed
/// again.
pub fn printed_expr(ctx: &ExecCtx, table: &std::sync::Arc<crate::catalog::Table>, shown: &str, pretty: bool) -> Option<String> {
    let _looking = crate::sql::binder::look();
    let mut b = super::binder::Binder::new(ctx, vec![]);
    let nodes = super::binder::ast::parse_written_exprs(shown).ok()?;
    let texts: Option<Vec<String>> = nodes.iter().map(|n| print_at(&mut b, ctx, Place::Key(table), n, pretty)).collect();
    Some(texts?.join(", "))
}

thread_local! {
    /// The relation (row type, name) a stored expression being printed is over.
    static STORED_TABLE: std::cell::RefCell<Option<(u32, String)>> =
        const { std::cell::RefCell::new(None) };
}

/// Puts `STORED_TABLE` back when dropped.
struct Restore(Option<(u32, String)>);

impl Drop for Restore {
    fn drop(&mut self) {
        STORED_TABLE.set(self.0.take());
    }
}

pub fn column_names(t: &crate::catalog::Table) -> Vec<String> {
    t.columns.iter().map(|c| quote_ident(&c.name)).collect()
}

/// `text`, which must fail wherever it is read: a comment says why, and an operator without an operand sees to it.
/// It is shown as a string, for psql takes a script apart by itself, and otherwise than the server: it sends what comes
/// before a `;`, a function's body ends for it where it has counted as many `end`s as `begin`s and `case`s, names or not, and
/// `:name` is a variable of its own. In a string it finds nothing.
fn failing(text: &str, why: &str) -> String {
    format!("{} {} <>", quoted(text), remark(why))
}

fn quoted(text: &str) -> String {
    let quoted = text.replace('\\', "\\\\").replace('\'', "\'\'");
    format!("{}'{quoted}'", if quoted.contains('\\') { "E" } else { "" })
}

/// A comment that ends where it ends.
fn remark(text: &str) -> String {
    format!("/* {} */", text.replace("*/", "* /").replace("/*", "/ *"))
}

/// A query of the columns `types` that every server takes, and that fails as it is planned or run, whatever is read of it: with
/// `why`, and `text`, what stood there. (Its table, function or view is made in a dump's restore: a CHECK that calls the function
/// stands in a CREATE TABLE, and without that the rows are lost.)
fn failing_query(types: &[String], names: &[String], text: &str, why: &str) -> String {
    let columns = types.iter().enumerate().map(|(i, t)| match names.get(i) {
        Some(n) => format!("NULL::{t} AS {}", quote_ident(n)),
        None => format!("NULL::{t}"),
    });
    format!("SELECT {} WHERE ({}::text)::boolean", columns.collect::<Vec<_>>().join(", "), quoted(&format!("{why}. It was: {}", text.trim())))
}

/// `failing_query` as the body of function `f`.
pub(crate) fn failing_body(ctx: &ExecCtx, f: &crate::catalog::Function, why: &str) -> String {
    let cat = ctx.catalog();
    let shown = |t: &DataType, domain: Option<u32>| cat.format_type(t, domain, &ctx.search_path);
    let types: Vec<String> = match &f.ret {
        _ if !f.out_cols.is_empty() => f.out_cols.iter().enumerate().map(|(i, (_, t))| shown(t, f.out_domains.get(i).copied().flatten())).collect(),
        // (Anything will do.)
        DataType::Void | DataType::Record => vec!["text".into()],
        t => vec![shown(t, f.ret_domain)],
    };
    format!("BEGIN ATOMIC\n {};\nEND", failing_query(&types, &[], &f.body, why))
}

/// `failing_query` in the place of view `v`'s.
fn failing_view(ctx: &ExecCtx, v: &crate::catalog::ViewDef, why: &str) -> String {
    let cat = ctx.catalog();
    let types: Vec<String> = v.columns.iter().enumerate().map(|(i, (_, t))| cat.format_type(t, v.domains.get(i).copied().flatten(), &ctx.search_path)).collect();
    let names: Vec<String> = v.columns.iter().map(|c| c.0.clone()).collect();
    format!(" {};", failing_query(&types, &names, &v.query.sql, why))
}

const STD: i32 = 8;
const JOIN: i32 = 4;

/// A view's definition as `pg_get_viewdef` prints it (`get_query_def`): one select-list item per
/// line, FROM / WHERE / GROUP BY … on their own lines. `None` for query shapes it doesn't cover.
pub fn view_def(ctx: &ExecCtx, v: &crate::catalog::ViewDef, pretty: bool) -> Option<String> {
    view_def_wrap(ctx, v, pretty, 0)
}

/// The text of an older build's definition whose names nobody can tell the meaning of (None: another's). It says so
/// itself, in a comment that names the object, and in a warning: pg_dump shows no warnings, and what it dumps with an
/// empty search path fails to restore there. The operator at its end, which has nothing to apply to, sees to that whatever
/// the text says: nobody can tell that it means there what it meant here, and a statement of a body must not run by itself.
fn as_stored(ctx: &ExecCtx, uses: &crate::sql::binder::decisions::Decisions, text: &str) -> Option<String> {
    Some(failing(text, &untold(ctx, uses)?))
}

/// Why nobody can tell what a definition means (None: somebody can), said in a warning as well.
fn untold(ctx: &ExecCtx, uses: &crate::sql::binder::decisions::Decisions) -> Option<String> {
    let why = uses.trouble()?;
    let said = format!("can't be told what it means: {}", why.detail.as_deref().unwrap_or_default());
    ctx.notice(why.at_severity(crate::error::Severity::Warning));
    Some(said)
}

/// The error of a definition with a shape the printer doesn't cover: never the text it is stored as.
fn unprintable() -> crate::error::Error {
    crate::error::internal("a stored definition can't be printed")
}

/// `view_def_wrap`; a text that fails when it can't be printed, as a body's (`function_body`): an error would stop a dump of the
/// whole database.
pub fn view_text(ctx: &ExecCtx, v: &crate::catalog::ViewDef, pretty: bool, wrap: usize) -> crate::Result<String> {
    if let Some(why) = untold(ctx, &v.query.uses) {
        return Ok(failing_view(ctx, v, &why));
    }
    if let Ok(Some(shown)) = known(|| view_def_wrap(ctx, v, pretty, wrap)) {
        return Ok(shown);
    }
    Ok(failing_view(ctx, v, &cannot_print(ctx, &format!("the query of view {}", v.name))))
}

/// `view_def` wrapping select-list and FROM items only past column `wrap` (0: always).
pub fn view_def_wrap(
    ctx: &ExecCtx,
    v: &crate::catalog::ViewDef,
    pretty: bool,
    wrap: usize,
) -> Option<String> {
    query::view_query(
        ctx,
        v.query.look().ok()?.apart(),
        v.columns.iter().map(|c| c.0.clone()).collect(),
        pretty,
        wrap,
        (!v.rowtype_cols.is_empty()).then(|| std::sync::Arc::new(v.rowtype_cols.clone())),
    )
}

/// The query of a view being made, as `pg_get_viewdef` will print it, `cols` being the view's column
/// names.
pub fn query_def(ctx: &ExecCtx, sql: &str, cols: Vec<String>, pretty: bool) -> Option<String> {
    let node = super::binder::ast::parse_written_stmt(sql).ok()?;
    query::view_query(ctx, (&node, super::binder::decisions::Mode::Free), cols, pretty, 0, None)
}

/// Bind a view's query (`cols`: its columns' names) in every way it is bound later: planned, only
/// analyzed, for its dependencies, printed and as its rule's tree, always in this order: with
/// `Mode::Record` everything it will ask is written down, and what follows a rename asks in the order
/// it was traced. Errors are those of a question; what fails to plan fails when it is used.
pub(crate) fn bind_every_way<'b, 'a>(
    ctx: &'b ExecCtx<'a>,
    cat: &std::sync::Arc<crate::catalog::Catalog>,
    node: &pg_query::protobuf::Node,
    cols: &[String],
    mode: super::binder::decisions::Mode,
) -> crate::Result<super::binder::decisions::Mode> {
    use super::binder::Binder;
    type Way<'w, 'b, 'a> = &'w dyn Fn(&mut Binder<'b, 'a>) -> crate::Result<()>;
    let ways: [Way<'_, 'b, 'a>; 5] = [
        &|b| b.analyze_statement(node).map(|_| ()),
        &|b| {
            b.unplanned = true;
            b.analyze_statement(node).map(|_| ())
        },
        &|b| {
            (b.deparse, b.deps) = (true, Some(Vec::new()));
            b.analyze_statement(node).map(|_| ())
        },
        &|b| {
            query::view_query_in(b, ctx, node, cols.to_vec(), true, 0);
            Ok(())
        },
        &|b| {
            super::nodetree::view_rule_tree_in(b, node, cols);
            Ok(())
        },
    ];
    run_ways(ctx, cat, &ways, mode)
}

/// Each way of binding a definition in turn, with one mode through them all.
fn run_ways<'b, 'a>(
    ctx: &'b ExecCtx<'a>,
    cat: &std::sync::Arc<crate::catalog::Catalog>,
    ways: &[&dyn Fn(&mut super::binder::Binder<'b, 'a>) -> crate::Result<()>],
    mode: super::binder::decisions::Mode,
) -> crate::Result<super::binder::decisions::Mode> {
    use super::binder::Binder;
    let mut mode = mode;
    // (`alone`: an older build's definition may stand beside one nobody can tell the meaning of, or a rule its
    // statement can't run with. Its own names are asked for all the same.)
    let reading = crate::catalog::old_defs::reading();
    let mut left: std::collections::VecDeque<_> = ways.iter().map(|w| (w, false)).collect();
    let mut lost = None;
    while let Some((way, alone)) = left.pop_front() {
        let mut b = Binder::new(ctx, Vec::new());
        b.following = alone;
        b.cat = cat.clone();
        // (No function runs for it: CREATE VIEW plans nothing. Nor is what was said of the text said again.)
        (b.skip_procs, b.nothing_runs) = (true, true);
        b.closed_bodies = mode.renames();
        let (r, m) = ctx.unheard(|| super::binder::only_looking(|| b.with_mode(mode, way)));
        mode = m;
        if let Err(e) = r {
            if std::env::var_os("ROLL_SEAL_TRACE").is_some() {
                eprintln!("a way to bind a definition ended with {}: {}", e.code, e.message);
            }
            if e.code == crate::error::code::INTERNAL_ERROR {
                return Err(e);
            }
            if reading && !alone {
                left.push_front((way, true));
            }
            lost.get_or_insert(e);
        }
    }
    // (An older build's definition is kept as it is.)
    if let super::binder::decisions::Mode::Record(d) = &mode
        && !crate::catalog::old_defs::reading()
    {
        d.storable()?;
        // (A way may end in an error that is the text's own: a sub-select in a CHECK. But one that isn't there when the
        // definition is read, a missing right, kept the names after it from being asked for.)
        if let Some(e) = lost {
            use super::binder::decisions::take_missed;
            take_missed();
            for way in ways {
                let mut b = Binder::new(ctx, Vec::new());
                b.cat = cat.clone();
                (b.skip_procs, b.nothing_runs) = (true, true);
                let _ = ctx.unheard(|| super::binder::only_looking(|| b.with_mode(d.stored(), way))).0;
            }
            if take_missed().is_some() {
                return Err(e);
            }
        }
    }
    Ok(mode)
}

pub(crate) use query::{bind_body, body_every_way, rule_every_way, rule_part_text};

/// A rule's condition and actions as they print, for pg_rewrite's row.
pub fn rule_parts(ctx: &ExecCtx, r: &crate::catalog::Rule) -> (Option<String>, Vec<String>) {
    query::rule_parts(ctx, r)
}

/// `pg_get_ruledef` of a CREATE RULE rule (`make_ruledef`). `None` for actions it can't print.
pub fn rule_def(ctx: &ExecCtx, r: &crate::catalog::Rule, pretty: bool) -> crate::Result<Option<String>> {
    known(|| query::rule_def(ctx, r, pretty))
}

/// What `print` prints of a stored definition; an error when its table has no answer to a question of
/// the printer's.
fn known(print: impl FnOnce() -> Option<String>) -> crate::Result<Option<String>> {
    super::binder::decisions::take_missed();
    match (print(), super::binder::decisions::take_missed()) {
        (None, Some(m)) => Err(crate::error::internal(m)),
        (shown, _) => Ok(shown),
    }
}

/// `pg_get_function_sqlbody`: a SQL-standard function body (`RETURN …` / `BEGIN ATOMIC … END`).
pub fn function_body(ctx: &ExecCtx, f: &crate::catalog::Function) -> crate::Result<String> {
    if let Some(why) = untold(ctx, &f.uses) {
        return Ok(failing_body(ctx, f, &why));
    }
    if let Ok(Some(shown)) = known(|| query::function_body(ctx, f)) {
        return Ok(shown);
    }
    // (Of a shape the printer doesn't cover, a column that is gone. Not an error: that would stop a dump of the whole database.)
    Ok(failing_body(ctx, f, &cannot_print(ctx, &format!("the body of function {}", f.name))))
}

/// `get_json_table`: a JSON_TABLE call's text. `show` renders its expressions; `pretty`, the
/// indentation level it starts at when laid out over lines; `planned`, EXPLAIN's view (a
/// constant context item is already jsonb).
pub(crate) fn json_table_text(
    call: &super::plan::SrfCall,
    show: &mut dyn FnMut(&Expr) -> Option<String>,
    type_name: &dyn Fn(&DataType) -> String,
    pretty: Option<i32>,
    planned: bool,
) -> Option<String> {
    use crate::sql::func::sqljson::{Behavior, FuncOpts, Op, PathSpec, TableSpec, Wrapper};
    let Expr::Const(Value::Text(spec), _) = call.args.get(1)? else {
        return None;
    };
    let spec: TableSpec = serde_json::from_str(spec).ok()?;
    let lit = |path: &str| {
        let p = crate::types::jsonpath::normalize(path).unwrap_or_else(|_| path.to_string());
        format!("'{}'", p.replace('\'', "''"))
    };
    struct Out<'s> {
        buf: String,
        pretty: Option<i32>,
        level: i32,
        show: &'s mut dyn FnMut(&Expr) -> Option<String>,
    }
    impl Out<'_> {
        /// appendContextKeyword: a new line at the current indentation when pretty.
        fn kw(&mut self, s: &str) {
            if self.pretty.is_some() {
                while self.buf.ends_with(' ') {
                    self.buf.pop();
                }
                self.buf.push('\n');
                self.buf.push_str(&" ".repeat(self.level.max(0) as usize));
            }
            self.buf.push_str(s);
        }
    }
    let mut o = Out {
        buf: String::from("JSON_TABLE("),
        pretty,
        level: pretty.unwrap_or(0) + 4,
        show,
    };
    o.kw("");
    let ctx = match &call.args[0] {
        Expr::Const(Value::Text(t) | Value::Json(t), _) if planned => {
            let j = crate::types::json::parse_jsonb(t).ok()?;
            format!("'{}'::jsonb", j.to_string().replace('\'', "''"))
        }
        e => (o.show)(e)?,
    };
    o.buf.push_str(&ctx);
    o.buf.push_str(", ");
    o.buf.push_str(&lit(&spec.root.path));
    o.buf
        .push_str(&format!(" AS {}", quote_ident(&spec.root.name)));
    if let Expr::Const(Value::Array(names), _) = &call.args[2]
        && !names.items.is_empty()
    {
        o.buf.push(' ');
        o.kw("PASSING ");
        o.level += 4;
        for (i, n) in names.items.iter().enumerate() {
            if i > 0 {
                o.buf.push_str(", ");
            }
            o.kw("");
            let v = (o.show)(call.args.get(3 + i)?)?;
            o.buf.push_str(&format!(
                "{v} AS {}",
                quote_ident(n.as_str().unwrap_or_default())
            ));
        }
        o.level -= 4;
    }
    fn columns(
        o: &mut Out,
        p: &PathSpec,
        call: &super::plan::SrfCall,
        type_name: &dyn Fn(&DataType) -> String,
        lit: &dyn Fn(&str) -> String,
    ) -> Option<()> {
        o.buf.push(' ');
        o.kw("COLUMNS (");
        o.level += 4;
        for (i, c) in p.columns.iter().enumerate() {
            if i > 0 {
                o.buf.push(',');
            }
            if o.pretty.is_some() {
                o.kw("");
            } else if i > 0 {
                o.buf.push(' ');
            }
            o.buf.push_str(&quote_ident(&c.name));
            let Some(q) = &c.query else {
                o.buf.push_str(" FOR ORDINALITY");
                continue;
            };
            o.buf.push(' ');
            match &c.type_shown {
                Some(t) => o.buf.push_str(t),
                None => o.buf.push_str(&type_name(&c.ty)),
            }
            let opts = FuncOpts::unpack(q.opts);
            if opts.op == Op::Exists {
                o.buf.push_str(" EXISTS");
            } else if opts.op == Op::Query && c.ty.category() == crate::types::Category::String {
                o.buf.push_str(" FORMAT JSON");
            }
            o.buf.push_str(" PATH ");
            o.buf.push_str(&lit(&q.path));
            if opts.op == Op::Query {
                o.buf.push_str(match opts.wrapper {
                    Wrapper::Conditional => " WITH CONDITIONAL WRAPPER",
                    Wrapper::Unconditional => " WITH UNCONDITIONAL WRAPPER",
                    _ => " WITHOUT WRAPPER",
                });
                o.buf.push_str(if opts.omit_quotes {
                    " OMIT QUOTES"
                } else {
                    " KEEP QUOTES"
                });
            }
            let default = FuncOpts::default_behavior(opts.op);
            for (b, d, word) in [
                (opts.on_empty, q.empty_default, "EMPTY"),
                (opts.on_error, q.error_default, "ERROR"),
            ] {
                if b == default {
                    continue;
                }
                o.buf.push(' ');
                o.buf.push_str(b.word());
                if b == Behavior::Default {
                    let e = (o.show)(call.args.get(d?)?)?;
                    o.buf.push(' ');
                    o.buf.push_str(&e);
                }
                o.buf.push_str(" ON ");
                o.buf.push_str(word);
            }
        }
        for (i, n) in p.nested.iter().enumerate() {
            if i > 0 || !p.columns.is_empty() {
                o.buf.push(',');
            }
            o.buf.push(' ');
            o.kw("NESTED PATH ");
            o.buf.push_str(&lit(&n.path));
            o.buf.push_str(&format!(" AS {}", quote_ident(&n.name)));
            columns(o, n, call, type_name, lit)?;
        }
        o.level -= 4;
        o.kw(")");
        Some(())
    }
    columns(&mut o, &spec.root, call, type_name, &lit)?;
    if spec.error_on_error {
        o.buf.push_str(" ERROR ON ERROR");
    }
    o.level -= 4;
    o.kw(")");
    Some(o.buf)
}

/// A ROW() of constants (nested ones too) as the record value it makes.
fn const_row(e: &Expr) -> Option<Value> {
    match e {
        Expr::Const(v, _) => Some(v.clone()),
        Expr::Row(items, _) => Some(Value::Record(std::sync::Arc::new(
            items.iter().map(const_row).collect::<Option<Vec<_>>>()?,
        ))),
        _ => None,
    }
}

/// A CASE operand's placeholder under implicit coercions (strip_implicit_coercions).
fn case_test_under(e: &Expr) -> bool {
    match e {
        Expr::CaseTest(_) => true,
        Expr::Cast(x, _, _, false) | Expr::Relabel(x, _) => case_test_under(x),
        _ => false,
    }
}

