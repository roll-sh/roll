//! Small helpers for reading pg_query's protobuf parse tree.

use crate::error::{Error, Result, code};
use pg_query::NodeEnum;
use pg_query::protobuf::{self as pb, Node};

/// The enum inside a node.
pub fn inner(n: &Node) -> Option<&NodeEnum> {
    n.node.as_ref()
}

pub fn inner_box(n: &Option<Box<Node>>) -> Option<&NodeEnum> {
    n.as_deref().and_then(inner)
}

/// A `String` node's value.
pub fn sval(n: &Node) -> Option<&str> {
    match inner(n)? {
        NodeEnum::String(s) => Some(&s.sval),
        // (`pg_catalog`, as `pin` adds it.)
        NodeEnum::BitString(b) => Some(&b.bsval),
        _ => None,
    }
}

/// What starts an alias the engine added to a relation of a stored definition when the
/// relation was renamed or moved (`session::ddl::stored`).
pub const IMPLICIT: char = '\u{1}';

/// A FROM item's alias, read through the engine's implicit ones.
pub struct AliasName<'a> {
    /// The range-table name column references use.
    pub name: &'a str,
    /// The schema `schema.table.column` references use (an implicit alias of a relation
    /// named without one).
    pub schema: Option<&'a str>,
    /// Written in the definition (it shows, and the scan is known by it).
    pub written: bool,
    /// An implicit one's relation shows under this alias instead (none: as itself).
    pub shown: Option<&'a str>,
    /// The column aliases were added by the engine (they show only when they differ from
    /// the columns' names).
    pub implicit_cols: bool,
}

/// `\u{1}schema\u{1}name`: the name (and schema) a relation had when it was renamed, kept for
/// the references written against it; `\u{1}\u{1}name`: alias `name` as written, with
/// column aliases the engine added. A further `\u{1}shown`: the relation shows as `shown`.
/// Anything else: an alias as written.
pub fn alias_name(a: &pb::Alias) -> AliasName<'_> {
    if let Some(rest) = a.aliasname.strip_prefix(IMPLICIT)
        && let Some((schema, name)) = rest.split_once(IMPLICIT)
    {
        let (name, shown) = match name.split_once(IMPLICIT) {
            Some((name, shown)) => (name, Some(shown)),
            None => (name, None),
        };
        return AliasName {
            name,
            schema: (!schema.is_empty()).then_some(schema),
            written: schema.is_empty(),
            shown,
            implicit_cols: true,
        };
    }
    AliasName {
        name: &a.aliasname,
        schema: None,
        written: true,
        shown: None,
        implicit_cols: false,
    }
}

/// An alias under which a relation is read as `schema.name`, showing as `shown`, else as itself.
pub fn implicit_alias(schema: &str, name: &str, shown: Option<&str>) -> pb::Alias {
    let mut aliasname = format!("{IMPLICIT}{schema}{IMPLICIT}{name}");
    if let Some(s) = shown {
        aliasname.push(IMPLICIT);
        aliasname.push_str(s);
    }
    pb::Alias { aliasname, colnames: Vec::new() }
}

/// The alias a relation shows under.
pub fn shown_alias(rv: &pb::RangeVar) -> Option<String> {
    let a = alias_name(rv.alias.as_ref()?);
    if a.written { Some(a.name) } else { a.shown }.map(str::to_string)
}

/// A relation's alias as written (None when absent or added by the engine).
pub fn written_alias(rv: &pb::RangeVar) -> Option<&pb::Alias> {
    rv.alias.as_ref().filter(|a| alias_name(a).written)
}

/// A JOIN's USING columns (a NATURAL one's stay with its scopes).
pub fn using(j: &pb::JoinExpr) -> Vec<String> {
    let mut cols = names(&j.using_clause);
    cols.retain(|c| c != IMPLICIT_USING);
    cols
}

/// Where the two sides of a JOIN start in the text: that tells it from the others there, a copy of its tree too.
pub fn join_place(j: &pb::JoinExpr) -> (i32, i32) {
    let first = |n: Option<&Node>| {
        let mut at = -1;
        if let Some(n) = n {
            crate::sql::nodewalk::any(n, &mut |n| {
                at = match n.node.as_ref() {
                    Some(NodeEnum::RangeVar(rv)) => rv.location,
                    _ => location(n),
                };
                at >= 0
            });
        }
        at
    };
    (first(j.larg.as_deref()), first(j.rarg.as_deref()))
}

/// Whether a JOIN was written NATURAL, also where it is stored with the columns it joins on.
pub fn natural(j: &pb::JoinExpr) -> bool {
    j.is_natural || j.using_clause.last().and_then(sval) == Some(IMPLICIT_USING)
}

/// What the engine ends the USING list with that it gives a stored NATURAL JOIN: no column's name, which
/// can't be empty. In the stored text it is the first column once more, which nobody can write either (a
/// column can't be twice in the list): `store_mark` and `read_mark`.
pub const IMPLICIT_USING: &str = "";

fn mark_of(j: &mut pb::JoinExpr) -> Option<(String, &mut String)> {
    let [first, .., last] = &mut j.using_clause[..] else { return None };
    let first = sval(first)?.to_string();
    match last.node.as_mut() {
        Some(NodeEnum::String(s)) => Some((first, &mut s.sval)),
        _ => None,
    }
}

/// The mark as the stored text has it.
pub(super) fn store_mark(j: &mut pb::JoinExpr) {
    if let Some((first, last)) = mark_of(j)
        && last == IMPLICIT_USING
    {
        *last = first;
    }
}

/// The mark as it was before `store_mark`.
fn read_mark(j: &mut pb::JoinExpr) {
    if let Some((first, last)) = mark_of(j)
        && *last == first
    {
        *last = IMPLICIT_USING.into();
    }
}

/// The range-table name of a relation in FROM: its alias (or the one kept for it), else its
/// name.
pub fn rv_refname(rv: &pb::RangeVar) -> &str {
    rv.alias
        .as_ref()
        .map_or(rv.relname.as_str(), |a| alias_name(a).name)
}

/// Names from a list of String nodes (`schema.name`, operator names, column lists).
pub fn names(list: &[Node]) -> Vec<String> {
    list.iter()
        .filter_map(|n| sval(n).map(str::to_string))
        .collect()
}

/// An integer from an Integer / A_Const node.
pub fn ival(n: &Node) -> Option<i64> {
    match inner(n)? {
        NodeEnum::Integer(i) => Some(i.ival as i64),
        NodeEnum::AConst(c) => match &c.val {
            Some(pb::a_const::Val::Ival(i)) => Some(i.ival as i64),
            Some(pb::a_const::Val::Fval(f)) => f.fval.parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

/// A string from a String / A_Const string node.
pub fn const_str(n: &Node) -> Option<String> {
    match inner(n)? {
        NodeEnum::String(s) => Some(s.sval.clone()),
        NodeEnum::AConst(c) => match &c.val {
            Some(pb::a_const::Val::Sval(s)) => Some(s.sval.clone()),
            Some(pb::a_const::Val::Ival(i)) => Some(i.ival.to_string()),
            Some(pb::a_const::Val::Fval(f)) => Some(f.fval.clone()),
            Some(pb::a_const::Val::Boolval(b)) => {
                Some(if b.boolval { "true" } else { "false" }.into())
            }
            _ => None,
        },
        NodeEnum::Integer(i) => Some(i.ival.to_string()),
        NodeEnum::Float(f) => Some(f.fval.clone()),
        NodeEnum::Boolean(b) => Some(b.boolval.to_string()),
        NodeEnum::TypeName(t) => Some(names(&t.names).last().cloned().unwrap_or_default()),
        _ => None,
    }
}

/// A DefElem's argument as text (options like `WITH (fillfactor = 70)`, sequence options).
pub fn def_arg_str(d: &pb::DefElem) -> Option<String> {
    d.arg.as_deref().and_then(const_str)
}

pub fn def_arg_int(d: &pb::DefElem) -> Option<i64> {
    d.arg.as_deref().and_then(ival)
}

/// Integer-valued enum field → the prost enum.
pub fn enum_of<T: TryFrom<i32>>(v: i32) -> Option<T> {
    T::try_from(v).ok()
}

/// Error position: pg_query locations are 0-based byte offsets; Postgres reports 1-based.
/// The session converts bytes to characters.
pub fn pos(loc: i32) -> Option<u32> {
    if loc >= 0 { Some(loc as u32 + 1) } else { None }
}

pub fn with_pos(e: Error, loc: i32) -> Error {
    match (e.position, pos(loc)) {
        (None, Some(p)) => e.position(p),
        _ => e,
    }
}

/// Where an expression node starts in the query (like exprLocation), -1 if unknown.
pub fn location(n: &Node) -> i32 {
    match inner(n) {
        Some(NodeEnum::AConst(c)) => c.location,
        Some(NodeEnum::ColumnRef(c)) => c.location,
        Some(NodeEnum::ParamRef(p)) => p.location,
        Some(NodeEnum::FuncCall(f)) => f.location,
        Some(NodeEnum::TypeCast(t)) => {
            let l = t.arg.as_deref().map(location).unwrap_or(-1);
            if l >= 0 && (t.location < 0 || l < t.location) {
                l
            } else {
                t.location
            }
        }
        Some(NodeEnum::AExpr(a)) => {
            let l = a.lexpr.as_deref().map(location).unwrap_or(-1);
            if l >= 0 { l } else { a.location }
        }
        Some(NodeEnum::BoolExpr(b)) => b
            .args
            .first()
            .map(location)
            .filter(|l| *l >= 0)
            .unwrap_or(b.location),
        // (`x = ANY (SELECT ..)` starts at its operand.)
        Some(NodeEnum::SubLink(s)) => match s.testexpr.as_deref().map(location) {
            Some(l) if l >= 0 && (s.location < 0 || l < s.location) => l,
            _ => s.location,
        },
        Some(NodeEnum::RowExpr(r)) => r.location,
        Some(NodeEnum::AArrayExpr(a)) => a.location,
        Some(NodeEnum::CaseExpr(c)) => c.location,
        Some(NodeEnum::CoalesceExpr(c)) => c.location,
        Some(NodeEnum::MinMaxExpr(m)) => m.location,
        Some(NodeEnum::NullTest(t)) => t.arg.as_deref().map(location).unwrap_or(t.location),
        Some(NodeEnum::BooleanTest(t)) => t.arg.as_deref().map(location).unwrap_or(t.location),
        Some(NodeEnum::SetToDefault(d)) => d.location,
        Some(NodeEnum::ResTarget(r)) => r.val.as_deref().map(location).unwrap_or(r.location),
        Some(NodeEnum::SqlvalueFunction(f)) => f.location,
        Some(NodeEnum::CollateClause(c)) => c.arg.as_deref().map(location).unwrap_or(c.location),
        Some(NodeEnum::JsonObjectConstructor(c)) => c.location,
        Some(NodeEnum::JsonArrayConstructor(c)) => c.location,
        Some(NodeEnum::JsonArrayQueryConstructor(c)) => c.location,
        Some(NodeEnum::JsonParseExpr(c)) => c.location,
        Some(NodeEnum::JsonScalarExpr(c)) => c.location,
        Some(NodeEnum::JsonSerializeExpr(c)) => c.location,
        Some(NodeEnum::JsonIsPredicate(c)) => c.location,
        Some(NodeEnum::JsonFuncExpr(c)) => c.location,
        Some(NodeEnum::JsonArrayAgg(a)) => a.constructor.as_ref().map_or(-1, |c| c.location),
        Some(NodeEnum::JsonObjectAgg(a)) => a.constructor.as_ref().map_or(-1, |c| c.location),
        _ => -1,
    }
}

pub fn syntax(msg: impl Into<String>, loc: i32) -> Error {
    with_pos(Error::new(code::SYNTAX_ERROR, msg), loc)
}

/// The parse-tree version the deparser expects.
pub(crate) fn parse_version() -> i32 {
    static V: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *V.get_or_init(|| {
        pg_query::parse("SELECT 1", 0)
            .map(|r| r.protobuf.version)
            .unwrap_or(0)
    })
}

/// Deparse an expression node back to SQL (stored defaults, checks, index expressions):
/// `crate::sql::deparse`, with libpg_query's deparser for what it doesn't cover.
pub fn deparse_expr(n: &Node) -> Result<String> {
    let n = &*super::pin::unpinned(n);
    let new = match crate::sql::deparse::expression(n) {
        Ok(sql) => Ok(fix_xmlparse(n, sql)),
        Err(_) => deparse_expr_libpg(n),
    };
    deparse_check("expr", n, &new, deparse_expr_libpg);
    new
}

/// Deparse a whole statement node.
pub fn deparse_stmt(n: &Node) -> Result<String> {
    let n = &*super::pin::unpinned(n);
    let new = match crate::sql::deparse::statement(n) {
        Ok(sql) => Ok(fix_xmlparse(n, sql)),
        Err(_) => deparse_stmt_libpg(n),
    };
    deparse_check("stmt", n, &new, deparse_stmt_libpg);
    new
}

/// `deparse_expr` through libpg_query's deparser (`pg_query::deparse` of `SELECT <expr>`,
/// the prefix stripped): what `crate::sql::deparse` must match byte for byte.
pub fn deparse_expr_libpg(n: &Node) -> Result<String> {
    let target = pb::ResTarget {
        name: String::new(),
        indirection: vec![],
        val: Some(Box::new(n.clone())),
        location: -1,
    };
    let sel = pb::SelectStmt {
        target_list: vec![Node {
            node: Some(NodeEnum::ResTarget(Box::new(target))),
        }],
        op: 1,
        limit_option: 1,
        ..Default::default()
    };
    let sql = libpg_deparse(Node {
        node: Some(NodeEnum::SelectStmt(Box::new(sel))),
    })?;
    let sql = fix_xmlparse(n, sql);
    Ok(sql.strip_prefix("SELECT ").unwrap_or(&sql).to_string())
}

/// `deparse_stmt` through libpg_query's deparser.
pub fn deparse_stmt_libpg(n: &Node) -> Result<String> {
    let sql = libpg_deparse(n.clone())?;
    Ok(fix_xmlparse(n, sql))
}

fn libpg_deparse(stmt: Node) -> Result<String> {
    let tree = pb::ParseResult {
        version: parse_version(),
        stmts: vec![pb::RawStmt {
            stmt: Some(Box::new(stmt)),
            stmt_location: 0,
            stmt_len: 0,
        }],
    };
    pg_query::deparse(&tree, Default::default())
        .map_err(|e| crate::error::internal(format!("deparse: {e}")))
}

/// With `ROLL_DEPARSE_CHECK=<file>` set, every deparse is done by libpg_query too, and
/// each difference (and each statement the native deparser left to libpg_query) is
/// appended to the file as a JSON line. Off, it costs one cached lookup.
fn deparse_check(kind: &str, n: &Node, new: &Result<String>, old: fn(&Node) -> Result<String>) {
    static FILE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    let Some(path) = FILE.get_or_init(|| std::env::var_os("ROLL_DEPARSE_CHECK").map(Into::into))
    else {
        return;
    };
    let native = match kind {
        "expr" => crate::sql::deparse::expression(n).is_ok(),
        _ => crate::sql::deparse::statement(n).is_ok(),
    };
    let text = |r: &Result<String>| match r {
        Ok(s) => s.clone(),
        Err(e) => format!("ERROR: {}", e.message),
    };
    let (old, new) = (text(&old(n)), text(new));
    if old == new && native {
        return;
    }
    let line = serde_json::json!({
        "kind": if old == new { format!("{kind}-fallback") } else { format!("{kind}-mismatch") },
        "old": old,
        "new": new,
    });
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// libpg_query's deparser drops XMLPARSE's `PRESERVE WHITESPACE`: put it back into each
/// `xmlparse(…)` that had it, matching them up in source order.
fn fix_xmlparse(tree: &Node, sql: String) -> String {
    if !sql.contains("xmlparse(") {
        return sql;
    }
    fn walk(v: &serde_json::Value, out: &mut Vec<(i64, bool)>) {
        match v {
            serde_json::Value::Object(m) => {
                if let Some(x) = m.get("XmlExpr")
                    && x.get("op").and_then(|o| o.as_i64())
                        == Some(pb::XmlExprOp::IsXmlparse as i64)
                {
                    let preserve = x
                        .get("args")
                        .and_then(|a| a.get(1))
                        .is_some_and(|b| b.to_string().contains("\"boolval\":true"));
                    out.push((
                        x.get("location").and_then(|l| l.as_i64()).unwrap_or(-1),
                        preserve,
                    ));
                }
                m.values().for_each(|c| walk(c, out));
            }
            serde_json::Value::Array(a) => a.iter().for_each(|c| walk(c, out)),
            _ => {}
        }
    }
    let Ok(v) = serde_json::to_value(tree) else {
        return sql;
    };
    let mut found = Vec::new();
    walk(&v, &mut found);
    if !found.iter().any(|f| f.1) {
        return sql;
    }
    found.sort_by_key(|f| f.0);
    // Each "xmlparse(" outside quotes, and its closing parenthesis.
    let b = sql.as_bytes();
    let mut calls = Vec::new();
    let mut stack: Vec<Option<usize>> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"') => {
                let esc = q == b'\'' && i > 0 && matches!(b[i - 1], b'E' | b'e');
                i += 1;
                while i < b.len() {
                    if esc && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == q {
                        if b.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => {
                let is_call = sql[..i].ends_with("xmlparse")
                    && !sql[..i - 8].ends_with(|c: char| c.is_alphanumeric() || c == '_');
                if is_call {
                    calls.push((i, 0));
                    stack.push(Some(calls.len() - 1));
                } else {
                    stack.push(None);
                }
            }
            b')' => {
                if let Some(Some(k)) = stack.pop() {
                    calls[k].1 = i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if calls.len() != found.len() {
        return sql;
    }
    let mut at: Vec<usize> = calls
        .iter()
        .zip(&found)
        .filter(|(c, f)| f.1 && c.1 > 0)
        .map(|(c, _)| c.1)
        .collect();
    at.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = sql;
    for close in at {
        out.insert_str(close, " PRESERVE WHITESPACE");
    }
    out
}

/// `n`, a stored definition's expression, put into a statement a user wrote (a view column's default, a
/// view's WHERE): its names are read as bound before (`Binder::as_bound`), the statement's own as its
/// role asks. The node is one the grammar never makes. (A constant names nothing.)
pub fn bound_expr(n: Node) -> Node {
    if matches!(inner(&n), Some(NodeEnum::AConst(_)) | None) {
        return n;
    }
    mk(NodeEnum::RelabelType(Box::new(pb::RelabelType { arg: Some(Box::new(n)), ..Default::default() })))
}

/// The catalog name of a RangeVar the engine puts into a user's statement for a relation it knows: likewise
/// read as bound before. (No name in SQL holds a NUL.)
pub const BOUND_RELATION: &str = "\0bound";

/// `cached_parse` tags of the stored texts (`stored_parse`, whose errors read differently
/// from `sql::parse`'s): apart from every parser option bit.
const STORED_EXPR: i32 = -1;
const STORED_STMT: i32 = -2;
const WRITTEN: i32 = -3;

/// Parse one stored SQL expression (a default, a CHECK, ...): the built-in objects it names
/// are named in pg_catalog (`pin`).
pub fn parse_expr(sql: &str) -> Result<Node> {
    parse_exprs(sql)?
        .into_iter()
        .next()
        .ok_or_else(|| crate::error::internal("empty expression"))
}

/// Parse a comma-separated list of stored SQL expressions.
pub fn parse_exprs(sql: &str) -> Result<Vec<Node>> {
    let text = format!("SELECT {sql}");
    exprs_of(crate::sql::parse::cached_parse(STORED_EXPR, &text, || stored_parse(&text, "stored expression"))?)
}

/// Parse an expression as the running statement wrote it, or as it prints under the session's
/// search path: its names are found by that path. For `ddl::stored`'s `Ddl::store_*`, which make
/// the stored text of it, and for what is bound at once and never kept: anything read from the
/// catalog is a stored text (`parse_expr`).
pub(crate) fn parse_written_expr(sql: &str) -> Result<Node> {
    parse_written_exprs(sql)?
        .into_iter()
        .next()
        .ok_or_else(|| crate::error::internal("empty expression"))
}

/// `parse_written_expr` of a comma-separated list.
pub(crate) fn parse_written_exprs(sql: &str) -> Result<Vec<Node>> {
    exprs_of(plain_parse(&format!("SELECT {sql}"), "expression")?)
}

/// `parse_written_expr` of a statement.
pub(crate) fn parse_written_stmt(sql: &str) -> Result<Node> {
    stmt_of(plain_parse(sql, "query")?)
}

/// The tree of a stored text (`written`: as this build writes it), kept in the parse cache; `expr`: of an
/// expression, under a SELECT.
pub(super) fn kept_tree(sql: &str, expr: bool, written: bool) -> Result<std::sync::Arc<crate::sql::parse::Trees>> {
    let text = if expr { std::borrow::Cow::Owned(format!("SELECT {sql}")) } else { std::borrow::Cow::Borrowed(sql) };
    let what = if expr { "stored expression" } else { "stored query" };
    let trees = match (written, expr) {
        (true, _) => crate::sql::parse::kept_parse(WRITTEN, &text, || plain_parse(&text, what)),
        (_, true) => crate::sql::parse::kept_parse(STORED_EXPR, &text, || stored_parse(&text, what)),
        _ => crate::sql::parse::kept_parse(STORED_STMT, &text, || stored_parse(&text, what)),
    }?;
    kept_node(&trees, expr).map(|_| ()).ok_or_else(|| crate::error::internal(format!("bad {what}")))?;
    Ok(trees)
}

/// The statement or expression of a `kept_tree`.
pub(super) fn kept_node(trees: &crate::sql::parse::Trees, expr: bool) -> Option<&Node> {
    let stmt = trees.stmts().first()?.stmt.as_deref()?;
    if !expr {
        return Some(stmt);
    }
    match stmt.node.as_ref()? {
        NodeEnum::SelectStmt(s) => match s.target_list.first()?.node.as_ref()? {
            NodeEnum::ResTarget(t) => t.val.as_deref(),
            _ => None,
        },
        _ => None,
    }
}

/// `parse_written_stmt` of each statement of a body.
pub(crate) fn parse_written_stmts(sql: &str) -> Result<Vec<Node>> {
    Ok(plain_parse(sql, "query")?.into_iter().filter_map(|s| s.stmt).map(|n| *n).collect())
}

/// The expressions of `SELECT <exprs>`.
fn exprs_of(stmts: Vec<pb::RawStmt>) -> Result<Vec<Node>> {
    let stmt = stmts
        .into_iter()
        .next()
        .and_then(|s| s.stmt)
        .ok_or_else(|| crate::error::internal("empty expression"))?;
    let Some(NodeEnum::SelectStmt(s)) = stmt.node else {
        return Err(crate::error::internal("bad stored expression"));
    };
    s.target_list
        .into_iter()
        .map(|t| match t.node {
            Some(NodeEnum::ResTarget(rt)) => rt
                .val
                .map(|b| *b)
                .ok_or_else(|| crate::error::internal("empty expression")),
            _ => Err(crate::error::internal("bad stored expression")),
        })
        .collect()
}

/// A stored text, parsed as the statement that made it was (`parse::parse_uncached`): stored
/// texts nest as deep as those statements. (A bare `pg_query::parse` ran with whatever depth
/// limit the thread's last parse left, so a deep view read back only while its tree stayed in
/// the parse cache: f39d3f79's cache bound stopped caching it.) Depth errors are Postgres's;
/// any other is internal, `what: message`.
fn stored_parse(sql: &str, what: &str) -> Result<Vec<pb::RawStmt>> {
    let mut stmts = plain_parse(sql, what)?;
    crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || super::pin::pin(&mut stmts));
    Ok(stmts)
}

/// `read_mark` of every join in a stored text.
fn read_marks(sql: &str, stmts: &mut [pb::RawStmt]) {
    if !sql.contains("USING") {
        return;
    }
    crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || {
        for n in stmts.iter_mut().filter_map(|s| s.stmt.as_deref_mut()) {
            crate::sql::nodewalk::node(n, &mut |n| {
                if let Some(NodeEnum::JoinExpr(j)) = &mut n.node {
                    read_mark(j);
                }
            });
        }
    });
}

/// The statements of a SQL-standard body as this build stores it.
pub(crate) fn parse_written_body(sql: &str) -> Result<Vec<pb::RawStmt>> {
    let mut stmts = crate::sql::parse::parse(sql)?;
    read_marks(sql, &mut stmts);
    Ok(stmts)
}

/// `stored_parse`, the names left as they are.
fn plain_parse(sql: &str, what: &str) -> Result<Vec<pb::RawStmt>> {
    let mut stmts = crate::sql::parse::parse_uncached(sql, 0).map_err(|e| {
        if e.code == crate::error::code::STATEMENT_TOO_COMPLEX {
            e
        } else {
            crate::error::internal(format!("{what}: {}", e.message))
        }
    })?;
    read_marks(sql, &mut stmts);
    Ok(stmts)
}

/// Parse a stored statement (a view's body, a rule's action), as `parse_expr` does.
pub fn parse_stmt(sql: &str) -> Result<Node> {
    stmt_of(crate::sql::parse::cached_parse(STORED_STMT, sql, || stored_parse(sql, "stored query"))?)
}

fn stmt_of(stmts: Vec<pb::RawStmt>) -> Result<Node> {
    stmts
        .into_iter()
        .next()
        .and_then(|s| s.stmt)
        .map(|b| *b)
        .ok_or_else(|| crate::error::internal("empty query"))
}

pub fn mk(n: NodeEnum) -> Node {
    Node { node: Some(n) }
}

/// The INTO clause of a SELECT ... INTO, which a set operation takes from its leftmost
/// SELECT.
pub fn select_into(s: &pb::SelectStmt) -> Option<&pb::IntoClause> {
    match (&s.into_clause, &s.larg) {
        (Some(i), _) => Some(i),
        (None, Some(l)) => select_into(l),
        _ => None,
    }
}

/// SELECT ... INTO t as the CREATE TABLE t AS SELECT ... it stands for.
pub fn select_into_as_ctas(n: &Node) -> Option<Node> {
    let Some(NodeEnum::SelectStmt(s)) = inner(n) else {
        return None;
    };
    select_into(s)?;
    let mut q = s.clone();
    let mut into = None;
    let mut at = &mut *q;
    loop {
        if at.into_clause.is_some() {
            into = at.into_clause.take();
            break;
        }
        match at.larg.as_deref_mut() {
            Some(l) => at = l,
            None => break,
        }
    }
    Some(Node {
        node: Some(NodeEnum::CreateTableAsStmt(Box::new(
            pb::CreateTableAsStmt {
                query: Some(Box::new(Node {
                    node: Some(NodeEnum::SelectStmt(q)),
                })),
                into,
                objtype: pb::ObjectType::ObjectTable as i32,
                is_select_into: true,
                if_not_exists: false,
            },
        ))),
    })
}

/// A DML statement's RETURNING expressions.
pub fn returning(rc: &Option<pg_query::protobuf::ReturningClause>) -> &[Node] {
    rc.as_ref().filter(|r| !is_dropped(r)).map_or(&[], |r| &r.exprs[..])
}

/// Drops the RETURNING of a rule's action, whose statement has none (rewriteRuleAction). What the action
/// needs was collected with it, though: that stays (`dropped_returning`).
pub fn drop_returning(rc: &mut Option<pg_query::protobuf::ReturningClause>) {
    if let Some(r) = rc.as_mut().filter(|r| !is_dropped(r)) {
        let mark = pg_query::protobuf::ReturningOption { value: String::new(), location: -1, ..Default::default() };
        r.options.push(mk(NodeEnum::ReturningOption(mark)));
    }
}

/// (The mark: an option that names neither OLD nor NEW.)
fn is_dropped(r: &pg_query::protobuf::ReturningClause) -> bool {
    r.options.iter().any(|o| matches!(inner(o), Some(NodeEnum::ReturningOption(o)) if o.value.is_empty()))
}

/// A dropped RETURNING, one clause an expression.
pub fn dropped_returning(rc: &Option<pg_query::protobuf::ReturningClause>) -> Vec<pg_query::protobuf::ReturningClause> {
    let Some(r) = rc.as_ref().filter(|r| is_dropped(r)) else { return Vec::new() };
    let mut own = r.clone();
    own.options.retain(|o| !matches!(inner(o), Some(NodeEnum::ReturningOption(o)) if o.value.is_empty()));
    let exprs = std::mem::take(&mut own.exprs);
    exprs.into_iter().map(|e| pg_query::protobuf::ReturningClause { exprs: vec![e], ..own.clone() }).collect()
}

/// Whether `n` refers to the row of `table` as a whole (`table` or `table.*`).
pub fn mentions_whole_row(n: &Node, table: &str) -> bool {
    let Some(ne) = n.node.as_ref() else {
        return false;
    };
    ne.nodes().into_iter().any(|(node, _, _, _)| match node {
        pg_query::NodeRef::ColumnRef(c) => {
            let last_star = matches!(c.fields.last().and_then(inner), Some(NodeEnum::AStar(_)));
            match c.fields.as_slice() {
                [f] => sval(f) == Some(table),
                [f, _] if last_star => sval(f) == Some(table),
                _ => false,
            }
        }
        _ => false,
    })
}

/// `f` on every column reference in `n`, wherever it stands (the library's `nodes_mut` leaves out a sub-link's
/// left side, `CASE x WHEN`, subscripts, `IS TRUE` and more). An error if there is one it doesn't come to.
pub(crate) fn each_column_ref(n: &mut Node, f: &mut dyn FnMut(&mut pb::ColumnRef)) -> Result<()> {
    let all = format!("{n:?}").matches("ColumnRef(ColumnRef {").count();
    let mut w = ColumnRefs { seen: 0, f, mark: None };
    w.node(n);
    match w.seen == all {
        true => Ok(()),
        false => Err(crate::error::unsupported("a column reference in this kind of expression, here,")),
    }
}

/// Every sub-select of `n` that is in no other at location `at`.
pub(crate) fn each_sublink(n: &mut Node, at: i32) {
    ColumnRefs { seen: 0, f: &mut |_| {}, mark: Some(at) }.node(n);
}

struct ColumnRefs<'f> {
    seen: usize,
    mark: Option<i32>,
    f: &'f mut dyn FnMut(&mut pb::ColumnRef),
}

impl ColumnRefs<'_> {
    fn opt(&mut self, n: Option<&mut Node>) {
        if let Some(n) = n {
            self.node(n);
        }
    }
    fn list(&mut self, l: &mut [Node]) {
        l.iter_mut().for_each(|n| self.node(n));
    }
    fn with(&mut self, w: Option<&mut pb::WithClause>) {
        if let Some(w) = w {
            self.list(&mut w.ctes);
        }
    }
    fn returning(&mut self, r: Option<&mut pb::ReturningClause>) {
        if let Some(r) = r {
            self.list(&mut r.exprs);
        }
    }
    fn window(&mut self, w: Option<&mut pb::WindowDef>) {
        if let Some(w) = w {
            self.list(&mut w.partition_clause);
            self.list(&mut w.order_clause);
            self.opt(w.start_offset.as_deref_mut());
            self.opt(w.end_offset.as_deref_mut());
        }
    }
    fn json_value(&mut self, v: Option<&mut pb::JsonValueExpr>) {
        if let Some(v) = v {
            self.opt(v.raw_expr.as_deref_mut());
            self.opt(v.formatted_expr.as_deref_mut());
        }
    }
    fn json_agg(&mut self, c: Option<&mut pb::JsonAggConstructor>) {
        if let Some(c) = c {
            self.opt(c.agg_filter.as_deref_mut());
            self.list(&mut c.agg_order);
            self.window(c.over.as_deref_mut());
        }
    }
    fn select(&mut self, s: &mut pb::SelectStmt) {
        self.with(s.with_clause.as_mut());
        for l in [
            &mut s.distinct_clause,
            &mut s.target_list,
            &mut s.from_clause,
            &mut s.group_clause,
            &mut s.window_clause,
            &mut s.values_lists,
            &mut s.sort_clause,
        ] {
            self.list(l);
        }
        for n in [&mut s.where_clause, &mut s.having_clause, &mut s.limit_offset, &mut s.limit_count] {
            self.opt(n.as_deref_mut());
        }
        for a in [&mut s.larg, &mut s.rarg].into_iter().flatten() {
            self.select(a);
        }
    }

    fn node(&mut self, n: &mut Node) {
        let Some(n) = n.node.as_mut() else { return };
        match n {
            NodeEnum::ColumnRef(c) => {
                self.seen += 1;
                (self.f)(c);
            }
            NodeEnum::SelectStmt(s) => self.select(s),
            NodeEnum::InsertStmt(s) => {
                self.with(s.with_clause.as_mut());
                self.list(&mut s.cols);
                self.opt(s.select_stmt.as_deref_mut());
                if let Some(c) = s.on_conflict_clause.as_deref_mut() {
                    if let Some(i) = c.infer.as_deref_mut() {
                        self.list(&mut i.index_elems);
                        self.opt(i.where_clause.as_deref_mut());
                    }
                    self.list(&mut c.target_list);
                    self.opt(c.where_clause.as_deref_mut());
                }
                self.returning(s.returning_clause.as_mut());
            }
            NodeEnum::UpdateStmt(s) => {
                self.with(s.with_clause.as_mut());
                self.list(&mut s.target_list);
                self.list(&mut s.from_clause);
                self.opt(s.where_clause.as_deref_mut());
                self.returning(s.returning_clause.as_mut());
            }
            NodeEnum::DeleteStmt(s) => {
                self.with(s.with_clause.as_mut());
                self.list(&mut s.using_clause);
                self.opt(s.where_clause.as_deref_mut());
                self.returning(s.returning_clause.as_mut());
            }
            NodeEnum::MergeStmt(s) => {
                self.with(s.with_clause.as_mut());
                self.opt(s.source_relation.as_deref_mut());
                self.opt(s.join_condition.as_deref_mut());
                self.list(&mut s.merge_when_clauses);
                self.returning(s.returning_clause.as_mut());
            }
            NodeEnum::MergeWhenClause(w) => {
                self.opt(w.condition.as_deref_mut());
                self.list(&mut w.target_list);
                self.list(&mut w.values);
            }
            NodeEnum::CommonTableExpr(c) => self.opt(c.ctequery.as_deref_mut()),
            NodeEnum::IndexElem(i) => self.opt(i.expr.as_deref_mut()),
            NodeEnum::List(l) => self.list(&mut l.items),
            NodeEnum::ResTarget(r) => {
                self.list(&mut r.indirection);
                self.opt(r.val.as_deref_mut());
            }
            NodeEnum::MultiAssignRef(m) => self.opt(m.source.as_deref_mut()),
            NodeEnum::JoinExpr(j) => {
                self.opt(j.larg.as_deref_mut());
                self.opt(j.rarg.as_deref_mut());
                self.opt(j.quals.as_deref_mut());
            }
            NodeEnum::RangeSubselect(r) => self.opt(r.subquery.as_deref_mut()),
            NodeEnum::RangeFunction(r) => self.list(&mut r.functions),
            NodeEnum::RangeTableSample(r) => {
                self.opt(r.relation.as_deref_mut());
                self.list(&mut r.args);
                self.opt(r.repeatable.as_deref_mut());
            }
            NodeEnum::RangeTableFunc(r) => {
                self.opt(r.docexpr.as_deref_mut());
                self.opt(r.rowexpr.as_deref_mut());
                self.list(&mut r.namespaces);
                self.list(&mut r.columns);
            }
            NodeEnum::RangeTableFuncCol(c) => {
                self.opt(c.colexpr.as_deref_mut());
                self.opt(c.coldefexpr.as_deref_mut());
            }
            NodeEnum::SubLink(s) => {
                self.opt(s.testexpr.as_deref_mut());
                let mark = self.mark.take();
                s.location = mark.unwrap_or(s.location);
                self.opt(s.subselect.as_deref_mut());
                self.mark = mark;
            }
            NodeEnum::AExpr(a) => {
                self.opt(a.lexpr.as_deref_mut());
                self.opt(a.rexpr.as_deref_mut());
            }
            NodeEnum::BoolExpr(b) => self.list(&mut b.args),
            NodeEnum::FuncCall(c) => {
                self.list(&mut c.args);
                self.list(&mut c.agg_order);
                self.opt(c.agg_filter.as_deref_mut());
                self.window(c.over.as_deref_mut());
            }
            NodeEnum::WindowDef(w) => self.window(Some(w)),
            NodeEnum::SortBy(s) => self.opt(s.node.as_deref_mut()),
            NodeEnum::GroupingSet(g) => self.list(&mut g.content),
            NodeEnum::GroupingFunc(g) => self.list(&mut g.args),
            NodeEnum::TypeCast(t) => self.opt(t.arg.as_deref_mut()),
            // (`bound_expr`'s, of a view below.)
            NodeEnum::RelabelType(r) => self.opt(r.arg.as_deref_mut()),
            NodeEnum::CollateClause(c) => self.opt(c.arg.as_deref_mut()),
            NodeEnum::NullTest(t) => self.opt(t.arg.as_deref_mut()),
            NodeEnum::BooleanTest(t) => self.opt(t.arg.as_deref_mut()),
            NodeEnum::NamedArgExpr(a) => self.opt(a.arg.as_deref_mut()),
            NodeEnum::CaseExpr(c) => {
                self.opt(c.arg.as_deref_mut());
                self.list(&mut c.args);
                self.opt(c.defresult.as_deref_mut());
            }
            NodeEnum::CaseWhen(c) => {
                self.opt(c.expr.as_deref_mut());
                self.opt(c.result.as_deref_mut());
            }
            NodeEnum::CoalesceExpr(c) => self.list(&mut c.args),
            NodeEnum::MinMaxExpr(m) => self.list(&mut m.args),
            NodeEnum::RowExpr(r) => self.list(&mut r.args),
            NodeEnum::AArrayExpr(a) => self.list(&mut a.elements),
            NodeEnum::AIndirection(a) => {
                self.opt(a.arg.as_deref_mut());
                self.list(&mut a.indirection);
            }
            NodeEnum::AIndices(a) => {
                self.opt(a.lidx.as_deref_mut());
                self.opt(a.uidx.as_deref_mut());
            }
            NodeEnum::XmlExpr(x) => {
                self.list(&mut x.named_args);
                self.list(&mut x.args);
            }
            NodeEnum::XmlSerialize(x) => self.opt(x.expr.as_deref_mut()),
            NodeEnum::JsonIsPredicate(p) => self.opt(p.expr.as_deref_mut()),
            NodeEnum::JsonValueExpr(v) => self.json_value(Some(v)),
            NodeEnum::JsonParseExpr(p) => self.json_value(p.expr.as_deref_mut()),
            NodeEnum::JsonScalarExpr(p) => self.opt(p.expr.as_deref_mut()),
            NodeEnum::JsonSerializeExpr(p) => self.json_value(p.expr.as_deref_mut()),
            NodeEnum::JsonArgument(a) => self.json_value(a.val.as_deref_mut()),
            NodeEnum::JsonFuncExpr(j) => {
                self.json_value(j.context_item.as_deref_mut());
                self.opt(j.pathspec.as_deref_mut());
                self.list(&mut j.passing);
                for b in [&mut j.on_empty, &mut j.on_error].into_iter().flatten() {
                    self.opt(b.expr.as_deref_mut());
                }
            }
            NodeEnum::JsonObjectConstructor(c) => self.list(&mut c.exprs),
            NodeEnum::JsonArrayConstructor(c) => self.list(&mut c.exprs),
            NodeEnum::JsonArrayQueryConstructor(c) => self.opt(c.query.as_deref_mut()),
            NodeEnum::JsonKeyValue(k) => {
                self.opt(k.key.as_deref_mut());
                self.json_value(k.value.as_deref_mut());
            }
            NodeEnum::JsonObjectAgg(a) => {
                self.json_agg(a.constructor.as_deref_mut());
                if let Some(k) = a.arg.as_deref_mut() {
                    self.opt(k.key.as_deref_mut());
                    self.json_value(k.value.as_deref_mut());
                }
            }
            NodeEnum::JsonArrayAgg(a) => {
                self.json_agg(a.constructor.as_deref_mut());
                self.json_value(a.arg.as_deref_mut());
            }
            _ => {}
        }
    }
}

/// An AND list's items (`a AND (b AND c)` gives a, b, c).
pub(crate) fn conjuncts(n: &pb::Node, out: &mut Vec<pb::Node>) {
    match inner(n) {
        Some(NodeEnum::BoolExpr(b)) if b.boolop == pb::BoolExprType::AndExpr as i32 => {
            for a in &b.args {
                conjuncts(a, out);
            }
        }
        _ => out.push(n.clone()),
    }
}
