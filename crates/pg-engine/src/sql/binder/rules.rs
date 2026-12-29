//! The rule system for INSERT / UPDATE / DELETE (rewriteHandler.c's RewriteQuery, fireRules,
//! rewriteRuleAction, CopyAndAddInvertedQual): a statement on a relation with rules becomes
//! the rules' actions, run over the statement's rows, and the statement itself unless an
//! unconditional INSTEAD rule replaces it, in Postgres's order (an INSERT before its rules'
//! actions, an UPDATE or DELETE after them).
//!
//! An action reads the statement's rows through a `*RULE*` FROM item put first in its FROM
//! list: the rows the INSERT inserts (NEW), or the rows the UPDATE / DELETE touches (OLD, and
//! NEW: the updated values). OLD and NEW are reachable only qualified, as in Postgres, where
//! they are range-table entries in the relation namespace only.

use super::ast::{self, inner, with_pos};
use super::decisions::Mode;
use super::place::Place;
use super::{Binder, Clause, Level, Scope, ScopeRel, derived_rel, table_rel};
use super::perms::{ASIDE, Perms, RelPerm};
use crate::catalog::{Def, Relation, Rule, Table, acl};
use crate::error::{Error, Result, code};
use crate::sql::expr::{BoolTest, Expr};
use crate::sql::plan::{JoinKind, OutCol, Plan};
use crate::types::DataType;
use pg_query::NodeEnum;
use pg_query::protobuf::{self as pb, Node};
use std::collections::BTreeSet;
use std::sync::Arc;

/// What the query of an INSERT is called among its rules' actions' relations.
pub(crate) const ROWS_QUERY: &str = "*SELECT*";

/// The FROM item an action reads the statement's rows through.
pub(crate) const RULE_RTE: &str = "*RULE*";

/// What a rule action reads OLD / NEW from: the triggering statement's rows.
#[derive(Clone, Debug)]
pub(crate) struct RuleSource {
    pub plan: Arc<Plan>,
    /// The rule's relation (a view as a table).
    pub table: Arc<Table>,
    /// Where OLD's and NEW's columns start in its rows (one per table column).
    pub old: Option<usize>,
    pub new: Option<usize>,
    /// Whether its plan ends in the statement's own target list (not what a query it reads gives).
    pub own_list: bool,
}

/// The columns of a statement's new row that a rule's action or condition reads.
#[derive(Default)]
struct NewRead {
    columns: BTreeSet<String>,
    whole: bool,
}

impl NewRead {
    /// Adds what `n` reads (`bare`: NEW's columns go without its name there, too).
    fn add(&mut self, n: &Node, bare: bool) {
        let read = ast::each_column_ref(&mut n.clone(), &mut |c| match c.fields.as_slice() {
            [q] if ast::sval(q) == Some("new") => self.whole = true,
            [c] if bare => self.columns.extend(ast::sval(c).map(str::to_string)),
            [q, c, ..] if ast::sval(q) == Some("new") => match ast::sval(c) {
                Some(c) => drop(self.columns.insert(c.to_string())),
                None => self.whole = true,
            },
            _ => {}
        });
        self.whole |= read.is_err();
    }

    /// Adds what the generated columns of `table` that are read are made of.
    fn add_generated(&mut self, table: &Table) -> Result<()> {
        for d in table.live_columns().filter(|(_, c)| self.has(&c.name)).filter_map(|(_, c)| c.generated.as_ref()).collect::<Vec<_>>() {
            let mut n: Node = (*d.look_expr()?.apart().0).clone();
            let read = ast::each_column_ref(&mut n, &mut |c| match c.fields.last().and_then(ast::sval) {
                Some(c) => drop(self.columns.insert(c.to_string())),
                None => self.whole = true,
            });
            self.whole |= read.is_err();
        }
        Ok(())
    }

    fn has(&self, column: &str) -> bool {
        self.whole || self.columns.contains(column)
    }
}

/// `plan`'s outputs that aren't `read`, as nothing: they aren't computed. What a query gives (not the statement's `own` target
/// list, nor its one row of `values`) still calls what is volatile in it (remove_unused_subquery_outputs); several rows of
/// VALUES are computed whole, and so are the arms of a UNION ALL that an action joins to update or delete (`joined`).
fn leave_unread(plan: Plan, own: bool, values: bool, joined: bool, read: &dyn Fn(usize) -> bool) -> Plan {
    let bare = |e: &Expr| matches!(e, Expr::Col(..) | Expr::Const(..));
    let volatile = |e: &Expr| {
        let mut v = false;
        e.walk(&mut |x| {
            v |= match x {
                Expr::Call(d, ..) => d.volatility == 'v',
                Expr::Subquery(s) => s.func == Some('v') || s.func.is_none() && crate::sql::paths::plan_volatile_deep(&s.plan),
                Expr::Srf(..) => true,
                _ => false,
            }
        });
        v
    };
    let none = |i: usize, e: Expr, own: bool| if read(i) || bare(&e) || !own && volatile(&e) { e } else { Expr::null(e.ty()) };
    match plan {
        Plan::With { ctes, body, names } => {
            let body = Arc::try_unwrap(body).unwrap_or_else(|a| (*a).clone());
            Plan::With { ctes, body: Arc::new(leave_unread(body, own, values, joined, read)), names }
        }
        Plan::Values { rows, ncols, rti } if rows.len() == 1 => {
            let rows = rows.into_iter().map(|r| r.into_iter().enumerate().map(|(i, e)| none(i, e, values)).collect()).collect();
            Plan::Values { rows, ncols, rti }
        }
        Plan::Project { input, exprs } => {
            // (Those of the lists under it, too, a cast's or the query's own: read there only where they are read here.)
            let mut below = BTreeSet::new();
            let exprs: Vec<Expr> = exprs.into_iter().enumerate().map(|(i, e)| none(i, e, own)).collect();
            for (_, e) in exprs.iter().enumerate().filter(|(i, e)| read(*i) || !bare(e)) {
                below.extend(e.columns());
            }
            let input = match &*input {
                Plan::Project { .. } | Plan::Values { .. } | Plan::Append { inh: None, .. } => {
                    let input = Arc::try_unwrap(input).unwrap_or_else(|a| (*a).clone());
                    Arc::new(leave_unread(input, false, own, joined, &|i| below.contains(&i)))
                }
                _ => input,
            };
            Plan::Project { input, exprs }
        }
        Plan::Append { inputs, inh: None, alias, pw, tree } => {
            // (Merged into the action: pull_up_simple_union_all. One that isn't is a set operation's subquery, computed whole.)
            let plan = Plan::Append { inputs, inh: None, alias, pw, tree };
            if joined || crate::sql::paths::union_apart(&plan) {
                return plan;
            }
            let Plan::Append { inputs, inh, alias, pw, tree } = plan else { unreachable!() };
            let arm = |p: Arc<Plan>| Arc::new(leave_unread(Arc::try_unwrap(p).unwrap_or_else(|a| (*a).clone()), false, false, joined, read));
            Plan::Append { inputs: inputs.into_iter().map(arm).collect(), inh, alias, pw, tree }
        }
        plan => plan,
    }
}

impl RuleSource {
    /// Its rows for an action that reads `read` of NEW: the statement's target list is put where NEW is
    /// (ReplaceVarsFromTargetList), so what isn't read isn't there. (A query of its own level is a relation of the action's: `Binder::query_of_rows`.)
    fn for_reader(mut self, read: &NewRead, joined: bool) -> RuleSource {
        let Some(new) = self.new else { return self };
        let table = self.table.clone();
        let is_read = |i: usize| i.checked_sub(new).and_then(|i| table.columns.get(i)).is_none_or(|c| read.has(&c.name));
        let plan = Arc::try_unwrap(self.plan).unwrap_or_else(|a| (*a).clone());
        self.plan = Arc::new(leave_unread(plan, self.own_list, true, joined, &is_read));
        self
    }

    /// No rows of `table`'s OLD and NEW.
    pub fn none(table: &Arc<Table>) -> RuleSource {
        let n = table.columns.len();
        RuleSource {
            plan: Arc::new(Plan::Empty { ncols: 2 * n, cols: None, info: None }),
            table: table.clone(),
            old: Some(0),
            new: Some(n),
            own_list: false,
        }
    }

    /// OLD and NEW as scope entries (`qualified_only`: as an action sees them; otherwise as
    /// the rule's WHERE condition does).
    pub fn rels(&self, qualified_only: bool) -> Vec<ScopeRel> {
        let mut out = Vec::new();
        for (name, at) in [("old", self.old), ("new", self.new)] {
            let Some(at) = at else { continue };
            let mut r = table_rel(&self.table, name, None);
            for c in &mut r.cols {
                c.expr = c.expr.clone().shift_cols(at as isize);
            }
            r.table = None;
            r.rel = Some(self.table.oid);
            r.qualified_only = qualified_only;
            out.push(r);
        }
        out
    }

    /// The types of its rows' columns.
    fn types(&self) -> Vec<DataType> {
        let n = self.table.columns.len();
        let w = self.old.map_or(0, |o| o + n).max(self.new.map_or(0, |o| o + n));
        let mut out = vec![DataType::Bool; w];
        for at in [self.old, self.new].into_iter().flatten() {
            for (i, c) in self.table.columns.iter().enumerate() {
                out[at + i] = c.ty.clone();
            }
        }
        out
    }
}

/// Where a rewritten statement came from (`QuerySource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QSrc {
    Original,
    Instead,
    QualInstead,
    Also,
}

/// One statement the rule system produced.
pub(crate) struct Piece {
    pub plan: Plan,
    pub cols: Vec<OutCol>,
    pub src: QSrc,
    /// 'i', 'u', 'd', 's' (a SELECT) or 'n' (NOTIFY).
    pub cmd: char,
}

/// The statement's WITH, which came into the action's `plan` with its rows, around the whole of it: what it writes and
/// nothing reads is written after the action has (ExecPostprocessPlan), not once the action has read its rows. Where the
/// action has a WITH of its own the statement's queries go to the end of that (rewriteRuleAction), so that they are
/// written before the action's own, the last one first.
fn with_around(plan: &mut Plan) {
    /// (Over the statement's rows; the action's own is over what the action writes.)
    fn of_statement(p: &Plan) -> bool {
        matches!(p, Plan::With { ctes, body, .. } if ctes.iter().any(|c| c.1.modifies()) && !over_write(body))
    }
    fn over_write(p: &Plan) -> bool {
        match p {
            Plan::Insert(_) | Plan::Update(_) | Plan::Delete(_) | Plan::Merge(_) => true,
            Plan::Project { input, .. } | Plan::Filter { input, .. } | Plan::With { body: input, .. } => over_write(input),
            _ => false,
        }
    }
    fn out(p: &mut Plan) -> Option<Plan> {
        for input in crate::sql::explain::plan_inputs_mut(p) {
            if !input.modifies() {
                continue;
            }
            let i = Arc::make_mut(input);
            if of_statement(i) {
                let mut with = std::mem::replace(i, Plan::One);
                if let Plan::With { body, .. } = &mut with {
                    *i = Arc::try_unwrap(std::mem::replace(body, Arc::new(Plan::One))).unwrap_or_else(|b| (*b).clone());
                }
                return Some(with);
            }
            if let Some(with) = out(i) {
                return Some(with);
            }
        }
        None
    }
    /// The action's own, below what makes the statement's RETURNING.
    fn own(p: &mut Plan) -> Option<(&mut Vec<(usize, Arc<Plan>)>, &mut Vec<String>)> {
        match p {
            Plan::With { ctes, names, .. } => Some((ctes, names)),
            Plan::Project { input, .. } | Plan::Filter { input, .. } => own(Arc::make_mut(input)),
            _ => None,
        }
    }
    let Some(mut with) = out(plan) else { return };
    let Plan::With { ctes, body, names } = &mut with else { return };
    if let Some((own_ctes, own_names)) = own(plan) {
        own_ctes.append(ctes);
        own_names.append(names);
        return;
    }
    *body = Arc::new(std::mem::replace(plan, Plan::One));
    *plan = with;
}

/// The FROM item standing for the statement's rows.
fn marker() -> Node {
    ast::mk(NodeEnum::RangeVar(pb::RangeVar {
        relname: RULE_RTE.into(),
        inh: true,
        relpersistence: "p".into(),
        location: -1,
        ..Default::default()
    }))
}

/// Whether a FROM list starts with the `*RULE*` item.
pub(crate) fn is_marked(from: &[Node]) -> bool {
    from.first().is_some_and(|n| {
        matches!(inner(n), Some(NodeEnum::RangeVar(rv)) if rv.relname == RULE_RTE && rv.schemaname.is_empty())
    })
}

/// Subqueries in FROM that read OLD / NEW are LATERAL references to `*RULE*`, as Postgres
/// takes them.
fn lateral_old_new(from: &mut [Node]) {
    for item in from {
        if let Some(NodeEnum::RangeSubselect(rs)) = item.node.as_mut()
            && !rs.lateral
            && let Some(q) = rs.subquery.as_deref()
            && let Ok(sql) = ast::deparse_stmt(q)
            && old_new_refs(&sql) != (false, false)
        {
            rs.lateral = true;
        }
    }
}

/// Put the `*RULE*` item in an action's FROM list. False when the action has no place for
/// it (a set operation, a utility statement). `last`: it stands for OLD alone (an UPDATE or
/// DELETE without FROM items of its own), which transformRuleStmt appends to the action's
/// FROM list; otherwise it is the statement's own FROM list too, which rewriteRuleAction puts
/// first (adjustJoinTreeList). (First anyway when an item of the action reads OLD / NEW: the
/// items to its left are all it may refer to.)
fn inject(n: &mut Node, last: bool) -> bool {
    fn put(from: &mut Vec<Node>, last: bool) {
        lateral_old_new(from);
        if last && !from.iter().any(item_reads_old_new) {
            from.push(marker());
        } else {
            from.insert(0, marker());
        }
    }
    match n.node.as_mut() {
        Some(NodeEnum::InsertStmt(s)) => match s.select_stmt.as_deref_mut() {
            None => {
                // DEFAULT VALUES: a row of no columns per source row.
                s.select_stmt = Some(Box::new(ast::mk(NodeEnum::SelectStmt(Box::new(
                    pb::SelectStmt {
                        from_clause: vec![marker()],
                        op: pb::SetOperation::SetopNone as i32,
                        limit_option: pb::LimitOption::Default as i32,
                        ..Default::default()
                    },
                )))));
                true
            }
            Some(sel) => inject(sel, last),
        },
        Some(NodeEnum::UpdateStmt(s)) => {
            put(&mut s.from_clause, last);
            true
        }
        Some(NodeEnum::DeleteStmt(s)) => {
            put(&mut s.using_clause, last);
            true
        }
        Some(NodeEnum::SelectStmt(s)) => {
            let op = pb::SetOperation::try_from(s.op).unwrap_or(pb::SetOperation::SetopNone);
            if !matches!(op, pb::SetOperation::SetopNone | pb::SetOperation::Undefined) {
                return false;
            }
            put(&mut s.from_clause, last);
            true
        }
        _ => false,
    }
}

/// Whether a FROM item refers to OLD / NEW (a LATERAL subquery, a function's arguments).
fn item_reads_old_new(item: &Node) -> bool {
    let sel = ast::mk(NodeEnum::SelectStmt(Box::new(pb::SelectStmt {
        target_list: vec![],
        from_clause: vec![item.clone()],
        op: pb::SetOperation::SetopNone as i32,
        limit_option: pb::LimitOption::Default as i32,
        ..Default::default()
    })));
    ast::deparse_stmt(&sel).map_or(true, |sql| old_new_refs(&sql) != (false, false))
}

/// `OLD.*` / `NEW.*` in an action's VALUES lists stand for the relation's columns
/// (`transformExpressionList`'s expansion).
pub(crate) fn expand_old_new_star(n: &mut Node, t: &Table) {
    match n.node.as_mut() {
        Some(NodeEnum::InsertStmt(s)) => {
            if let Some(sel) = s.select_stmt.as_deref_mut() {
                expand_old_new_star(sel, t);
            }
        }
        Some(NodeEnum::SelectStmt(s)) => {
            for l in &mut s.values_lists {
                let Some(NodeEnum::List(items)) = l.node.as_mut() else {
                    continue;
                };
                let mut out = Vec::new();
                for it in std::mem::take(&mut items.items) {
                    if let Some(NodeEnum::ColumnRef(c)) = inner(&it)
                        && let [q, star] = c.fields.as_slice()
                        && matches!(inner(star), Some(NodeEnum::AStar(_)))
                        && let Some(q) = ast::sval(q)
                        && (q == "old" || q == "new")
                    {
                        for col in t.columns.iter().filter(|c| !c.dropped) {
                            out.push(ast::mk(NodeEnum::ColumnRef(pb::ColumnRef {
                                fields: vec![
                                    ast::mk(NodeEnum::String(pb::String { sval: q.to_string() })),
                                    ast::mk(NodeEnum::String(pb::String {
                                        sval: col.name.clone(),
                                    })),
                                ],
                                location: c.location,
                            })));
                        }
                    } else {
                        out.push(it);
                    }
                }
                items.items = out;
            }
        }
        _ => {}
    }
}

/// A top-level VALUES action (`DO ALSO VALUES (...)`) as `SELECT * FROM *RULE*, LATERAL
/// (VALUES ...)`.
fn values_as_select(n: &Node) -> Option<Node> {
    let Some(NodeEnum::SelectStmt(s)) = inner(n) else {
        return None;
    };
    if s.values_lists.is_empty() {
        return None;
    }
    let star = ast::mk(NodeEnum::ResTarget(Box::new(pb::ResTarget {
        val: Some(Box::new(ast::mk(NodeEnum::ColumnRef(pb::ColumnRef {
            fields: vec![ast::mk(NodeEnum::AStar(pb::AStar {}))],
            location: -1,
        })))),
        location: -1,
        ..Default::default()
    })));
    let sub = ast::mk(NodeEnum::RangeSubselect(Box::new(pb::RangeSubselect {
        lateral: true,
        subquery: Some(Box::new(n.clone())),
        alias: Some(pb::Alias {
            aliasname: "*VALUES*".into(),
            colnames: vec![],
        }),
    })));
    Some(ast::mk(NodeEnum::SelectStmt(Box::new(pb::SelectStmt {
        target_list: vec![star],
        from_clause: vec![sub],
        op: pb::SetOperation::SetopNone as i32,
        limit_option: pb::LimitOption::Default as i32,
        ..Default::default()
    }))))
}

/// The tokens of SQL text that matter for name references: identifiers (folded, or as
/// quoted), and single punctuation characters; string literals and comments are skipped.
fn tokens(sql: &str) -> Vec<String> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'\'' {
            i += 1;
            while i < b.len() {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                if b[i] == b'\\' && i > 0 {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            out.push("'".into());
        } else if c == b'"' {
            let mut s = String::new();
            i += 1;
            while i < b.len() {
                if b[i] == b'"' {
                    if b.get(i + 1) == Some(&b'"') {
                        s.push('"');
                        i += 2;
                        continue;
                    }
                    break;
                }
                s.push(b[i] as char);
                i += 1;
            }
            i += 1;
            out.push(format!("\"{s}"));
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'$'
            && let Some(end) = sql[i + 1..].find('$')
            && sql[i + 1..i + 1 + end]
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '_')
            && !sql[i + 1..i + 1 + end].starts_with(|ch: char| ch.is_ascii_digit())
        {
            let tag = &sql[i..i + end + 2];
            match sql[i + tag.len()..].find(tag) {
                Some(close) => i += tag.len() + close + tag.len(),
                None => i = b.len(),
            }
            out.push("'".into());
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$' || b[i] >= 0x80) {
                i += 1;
            }
            out.push(sql[start..i].to_lowercase());
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            out.push("0".into());
        } else {
            out.push((c as char).to_string());
            i += 1;
        }
    }
    out
}

/// The name a token stands for (a quoted identifier's text, a folded one).
fn ident(t: &str) -> Option<&str> {
    if let Some(q) = t.strip_prefix('"') {
        return Some(q);
    }
    t.starts_with(|c: char| c.is_alphabetic() || c == '_').then_some(t)
}

/// Whether SQL text refers to OLD / NEW (`old.x`, `old.*`).
pub(crate) fn old_new_refs(sql: &str) -> (bool, bool) {
    let t = tokens(sql);
    let (mut old, mut new) = (false, false);
    for (i, w) in t.iter().enumerate() {
        if i > 0 && t[i - 1] == "." {
            continue;
        }
        if t.get(i + 1).map(String::as_str) != Some(".") {
            continue;
        }
        match ident(w) {
            Some("old") => old = true,
            Some("new") => new = true,
            _ => {}
        }
    }
    (old, new)
}

/// Whether a WHERE condition (as SQL) refers to the target relation: by its reference name,
/// or by an unqualified name of one of its columns.
fn refers_to(sql: &str, refname: &str, t: &Table) -> bool {
    let tk = tokens(sql);
    for (i, w) in tk.iter().enumerate() {
        let Some(name) = ident(w) else { continue };
        let after_dot = i > 0 && tk[i - 1] == ".";
        let before_dot = tk.get(i + 1).map(String::as_str) == Some(".");
        if before_dot && !after_dot && name == refname {
            return true;
        }
        if !after_dot
            && !before_dot
            && tk.get(i + 1).map(String::as_str) != Some("(")
            && t.column_index(name).is_some()
        {
            return true;
        }
    }
    false
}

/// A statement's target, event and pieces the rewrite needs.
struct Target<'n> {
    rv: &'n pb::RangeVar,
    /// pg_rewrite.ev_type of its command.
    event: char,
    cmd: char,
    returning: &'n [Node],
    with: Option<&'n pb::WithClause>,
}

fn target(n: &Node) -> Option<Target<'_>> {
    Some(match inner(n)? {
        NodeEnum::InsertStmt(s) => Target {
            rv: s.relation.as_ref()?,
            event: '3',
            cmd: 'i',
            returning: ast::returning(&s.returning_clause),
            with: s.with_clause.as_ref(),
        },
        NodeEnum::UpdateStmt(s) => Target {
            rv: s.relation.as_ref()?,
            event: '2',
            cmd: 'u',
            returning: ast::returning(&s.returning_clause),
            with: s.with_clause.as_ref(),
        },
        NodeEnum::DeleteStmt(s) => Target {
            rv: s.relation.as_ref()?,
            event: '4',
            cmd: 'd',
            returning: ast::returning(&s.returning_clause),
            with: s.with_clause.as_ref(),
        },
        _ => return None,
    })
}

/// A statement's command letter (as `Piece::cmd`).
fn command(n: &Node) -> char {
    match inner(n) {
        Some(NodeEnum::InsertStmt(_)) => 'i',
        Some(NodeEnum::UpdateStmt(_)) => 'u',
        Some(NodeEnum::DeleteStmt(_)) => 'd',
        Some(NodeEnum::NotifyStmt(_)) => 'n',
        _ => 's',
    }
}

/// Remove a DML statement's RETURNING (the triggering statement doesn't ask for one).
fn strip_returning(n: &mut Node) {
    match n.node.as_mut() {
        Some(NodeEnum::InsertStmt(s)) => ast::drop_returning(&mut s.returning_clause),
        Some(NodeEnum::UpdateStmt(s)) => ast::drop_returning(&mut s.returning_clause),
        Some(NodeEnum::DeleteStmt(s)) => ast::drop_returning(&mut s.returning_clause),
        _ => {}
    }
}

fn has_returning(n: &Node) -> bool {
    target(n).is_some_and(|t| !t.returning.is_empty())
}

/// Whether a RETURNING list reads OLD or NEW (as `old.x`, `new.*` or a WITH alias).
fn returning_reads_old_new(n: &Node) -> bool {
    let rc = match inner(n) {
        Some(NodeEnum::InsertStmt(s)) => s.returning_clause.as_ref(),
        Some(NodeEnum::UpdateStmt(s)) => s.returning_clause.as_ref(),
        Some(NodeEnum::DeleteStmt(s)) => s.returning_clause.as_ref(),
        _ => None,
    };
    let Some(rc) = rc else { return false };
    if !rc.options.is_empty() {
        return true;
    }
    let mut found = false;
    for e in &rc.exprs {
        let mut e = e.clone();
        let hit = std::cell::Cell::new(false);
        let read = map_colrefs(&mut e, &|fields| {
            if fields.len() == 2
                && let Some(NodeEnum::String(s)) = fields[0].node.as_ref()
                && (s.sval == "old" || s.sval == "new")
            {
                hit.set(true);
            }
        });
        found |= hit.get() || read.is_err();
    }
    found
}

/// Whether an INSERT's RETURNING names OLD or NEW anywhere, the rows themselves too: they are the statement's, in a rule as well.
pub(crate) fn names_old_new(rc: &pb::ReturningClause) -> bool {
    let hit = std::cell::Cell::new(!rc.options.is_empty());
    rc.exprs.iter().any(|e| {
        let read = map_colrefs(&mut e.clone(), &|fields| {
            if let Some(NodeEnum::String(s)) = fields.first().and_then(|f| f.node.as_ref())
                && (s.sval == "old" || s.sval == "new")
            {
                hit.set(true);
            }
        });
        hit.get() || read.is_err()
    })
}

/// The names a rule action's RETURNING reads its own OLD and NEW rows by.
const RULE_OLD: &str = "*OLD ROW*";
const RULE_NEW: &str = "*NEW ROW*";

/// The rules of relation `oid` (for `event`, or any non-SELECT one) that fire under
/// session_replication_role, in name order.
pub(crate) fn firing_rules(
    cat: &crate::catalog::Catalog,
    ctx: &crate::exec::ExecCtx,
    oid: u32,
    event: Option<char>,
) -> Vec<Arc<Rule>> {
    let replica = ctx
        .sess
        .settings
        .borrow()
        .get_raw("session_replication_role")
        .as_deref()
        == Some("replica");
    let mut out: Vec<Arc<Rule>> = cat
        .rules
        .values()
        .filter(|r| r.table == oid && event.is_none_or(|e| r.event == e))
        .filter(|r| match r.enabled {
            'D' => false,
            'A' => true,
            'R' => replica,
            _ => !replica,
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    out
}

impl Binder<'_, '_> {
    /// The relation a statement names as its target.
    pub(crate) fn target_relation(&mut self, rv: &pb::RangeVar) -> Result<Option<Relation>> {
        let schema = (!rv.schemaname.is_empty()).then_some(rv.schemaname.as_str());
        match self.marked_whole(rv.location) {
            // (The rewriter's own words, whatever definition they stand in.)
            true => {
                let _open = crate::catalog::seal::seal(false);
                self.cat.find(schema, &rv.relname, &crate::catalog::names::SearchPath::engine([]))
            }
            false => self.named_relation_of(rv),
        }
    }

    /// The relation a statement writes, for its rules: (oid, its row shape, owner, is a view).
    pub(crate) fn rule_relation(&mut self, rv: &pb::RangeVar) -> Result<Option<(u32, Arc<Table>, u32, bool)>> {
        Ok(match self.target_relation(rv)? {
            Some(Relation::Table(t)) => Some((t.oid, t.clone(), t.owner, false)),
            Some(Relation::View(v)) if !v.materialized => Some((v.oid, v.as_table(), v.owner, true)),
            _ => None,
        })
    }

    /// A rule action's RETURNING list followed by itself over the action's OLD row and then
    /// its NEW row (references to the written relation requalified), so the statement's
    /// RETURNING old / new can read them. False when the action has no relation we know.
    fn returning_with_old_new(&mut self, n: &mut Node) -> Result<bool> {
        let insert = matches!(n.node, Some(NodeEnum::InsertStmt(_)));
        let (rv, rc) = match n.node.as_mut() {
            Some(NodeEnum::InsertStmt(s)) => (s.relation.as_ref(), s.returning_clause.as_mut()),
            Some(NodeEnum::UpdateStmt(s)) => (s.relation.as_ref(), s.returning_clause.as_mut()),
            Some(NodeEnum::DeleteStmt(s)) => (s.relation.as_ref(), s.returning_clause.as_mut()),
            _ => (None, None),
        };
        let (Some(rv), Some(rc)) = (rv, rc) else {
            return Ok(false);
        };
        let Some((_, table, ..)) = self.rule_relation(rv)? else {
            return Ok(false);
        };
        if !rc.options.is_empty() {
            return Ok(false);
        }
        let refname = rv
            .alias
            .as_ref()
            .map_or_else(|| rv.relname.clone(), |a| ast::alias_name(a).name.to_string());
        let names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
        // (OLD and NEW an INSERT's own list names are these rows, never the rule's: by the names they get here.)
        if insert {
            for e in &mut rc.exprs {
                let named = ast::each_column_ref(e, &mut |c| {
                    let row = match c.fields.first().and_then(ast::sval) {
                        Some("old") => RULE_OLD,
                        Some("new") => RULE_NEW,
                        _ => return,
                    };
                    if c.fields.len() > 1 || !names.iter().any(|n| Some(n.as_str()) == c.fields.first().and_then(ast::sval)) {
                        c.fields[0] = ast::mk(NodeEnum::String(pb::String { sval: row.to_string() }));
                        c.location = COPIED;
                    }
                });
                if named.is_err() {
                    return Ok(false);
                }
            }
        }
        let base = rc.exprs.clone();
        if base.iter().any(|e| map_colrefs(&mut e.clone(), &|_| {}).is_err()) {
            return Ok(false);
        }
        for (q, kind) in [
            (RULE_OLD, pb::ReturningOptionKind::ReturningOptionOld),
            (RULE_NEW, pb::ReturningOptionKind::ReturningOptionNew),
        ] {
            rc.options.push(ast::mk(NodeEnum::ReturningOption(pb::ReturningOption {
                option: kind as i32,
                value: q.to_string(),
                location: -1,
            })));
            for e in &base {
                let mut e = e.clone();
                if let Some(NodeEnum::ResTarget(rt)) = e.node.as_mut()
                    && let Some(val) = rt.val.as_deref_mut()
                {
                    map_colrefs(val, &|fields| {
                        let qual = |f: &mut Vec<Node>| {
                            f.insert(0, ast::mk(NodeEnum::String(pb::String { sval: q.to_string() })));
                        };
                        match fields.len() {
                            1 => match fields[0].node.as_ref() {
                                Some(NodeEnum::AStar(_)) => qual(fields),
                                Some(NodeEnum::String(s)) if names.contains(&s.sval) => qual(fields),
                                _ => {}
                            },
                            2 => {
                                if let Some(NodeEnum::String(s)) = fields[0].node.as_mut()
                                    && s.sval == refname
                                {
                                    s.sval = q.to_string();
                                }
                            }
                            _ => {}
                        }
                    })?;
                    // (They stand nowhere in the text, where the column itself does.)
                    ast::each_column_ref(val, &mut |c| {
                        if c.fields.first().and_then(ast::sval) == Some(q) {
                            c.location = COPIED;
                        }
                    })?;
                }
                rc.exprs.push(e);
            }
        }
        Ok(true)
    }

    /// `bind_statement` of an INSERT / UPDATE / DELETE (or MERGE) on a relation with rules:
    /// the statements the rule system makes of it, run in order as one plan. None: no rules
    /// apply.
    pub(crate) fn bind_rewritten(&mut self, n: &Node) -> Result<Option<(Plan, Vec<OutCol>)>> {
        let Some(pieces) = self.rewrite(n, QSrc::Original)? else {
            return Ok(None);
        };
        Ok(Some(self.assemble(command(n), pieces)))
    }

    /// One plan running the pieces in order. The piece that sets the command tag (the
    /// original statement, else the last INSTEAD one of its kind) counts its rows; a SELECT's
    /// rows are returned; the others run with their rows and counts dropped.
    fn assemble(&mut self, cmd: char, pieces: Vec<Piece>) -> (Plan, Vec<OutCol>) {
        let setter = pieces
            .iter()
            .position(|p| p.src == QSrc::Original)
            .or_else(|| {
                pieces.iter().rposition(|p| {
                    p.cmd == cmd && matches!(p.src, QSrc::Instead | QSrc::QualInstead)
                })
            });
        let mut inputs = Vec::new();
        let mut cols: Option<Vec<OutCol>> = None;
        for (i, p) in pieces.into_iter().enumerate() {
            if Some(i) == setter || p.cmd == 's' {
                if !p.cols.is_empty() && cols.is_none() {
                    cols = Some(p.cols.clone());
                }
                inputs.push(Arc::new(p.plan));
            } else if p.cmd != 'n' && !p.cols.is_empty() {
                // The statement's RETURNING, computed by an INSTEAD action of another command
                // (a DELETE done as an UPDATE): its rows, without its count.
                if cols.is_none() {
                    cols = Some(p.cols.clone());
                }
                let (id, ncols) = (self.fresh_id(), p.cols.len());
                inputs.push(Arc::new(Plan::With {
                    ctes: vec![(id, Arc::new(p.plan))],
                    body: Arc::new(Plan::CteScan {
                        id,
                        ncols,
                        name: RULE_RTE.into(),
                        alias: RULE_RTE.into(),
                        cols: vec![String::new(); ncols],
                        rti: Default::default(),
                    }),
                    names: vec![RULE_RTE.into()],
                }));
            } else {
                inputs.push(Arc::new(self.discard(p.plan, p.cols.len())));
            }
        }
        let plan = match inputs.len() {
            0 => Plan::Empty { ncols: 0, cols: None, info: None },
            1 => Arc::try_unwrap(inputs.pop().unwrap()).unwrap_or_else(|a| (*a).clone()),
            _ => Plan::Append { inputs, inh: None, alias: None, pw: None, tree: None },
        };
        (plan, cols.unwrap_or_default())
    }

    /// Run `plan` to completion, dropping its rows and its count of rows processed.
    fn discard(&mut self, plan: Plan, ncols: usize) -> Plan {
        let id = self.fresh_id();
        Plan::With {
            ctes: vec![(id, Arc::new(plan))],
            body: Arc::new(Plan::Filter {
                input: Arc::new(Plan::CteScan {
                    id,
                    ncols,
                    name: RULE_RTE.into(),
                    alias: RULE_RTE.into(),
                    cols: vec![String::new(); ncols],
                    rti: Default::default(),
                }),
                pred: Expr::bool(false),
            }),
            names: vec![RULE_RTE.into()],
        }
    }

    /// A data-modifying statement in WITH on a relation with rules: only an unconditional
    /// single-statement INSTEAD rule can stand in for it.
    pub(crate) fn cte_rewritten(&mut self, n: &Node) -> Result<Option<(Plan, Vec<OutCol>)>> {
        self.single_rewritten(n, "data-modifying statements in WITH", "DO INSTEAD NOTIFY rules are not supported for data-modifying statements in WITH")
    }

    /// COPY (INSERT / UPDATE / DELETE ...) TO on a relation with rules: the same.
    pub(crate) fn copy_rewritten(&mut self, n: &Node) -> Result<Option<(Plan, Vec<OutCol>)>> {
        self.single_rewritten(n, "COPY", "COPY query must not be a utility command")
    }

    fn single_rewritten(
        &mut self,
        n: &Node,
        what: &str,
        utility: &str,
    ) -> Result<Option<(Plan, Vec<OutCol>)>> {
        let Some(mut pieces) = self.rewrite(n, QSrc::Original)? else {
            return Ok(None);
        };
        let unsupported = |m: String| Err(Error::new(code::FEATURE_NOT_SUPPORTED, m));
        match pieces.len() {
            0 => unsupported(format!("DO INSTEAD NOTHING rules are not supported for {what}")),
            1 => {
                let p = pieces.pop().unwrap();
                if p.cmd == 'n' {
                    return unsupported(utility.to_string());
                }
                Ok(Some((p.plan, p.cols)))
            }
            _ => {
                for p in &pieces {
                    if p.src == QSrc::QualInstead {
                        return unsupported(format!(
                            "conditional DO INSTEAD rules are not supported for {what}"
                        ));
                    }
                    if p.src == QSrc::Also {
                        return unsupported(format!("DO ALSO rules are not supported for {what}"));
                    }
                }
                unsupported(format!(
                    "multi-statement DO INSTEAD rules are not supported for {what}"
                ))
            }
        }
    }

    /// The statements `n` becomes under its relation's rules (None: no rules apply). The
    /// statement itself, if it stays, is labelled `src`.
    pub(crate) fn rewrite(&mut self, n: &Node, src: QSrc) -> Result<Option<Vec<Piece>>> {
        if self.cat.rules.is_empty() || self.deparse || self.rule_validate || self.following {
            return Ok(None);
        }
        if let Some(NodeEnum::MergeStmt(s)) = inner(n) {
            if let Some(rv) = s.relation.as_ref()
                && let Some((oid, ..)) = self.rule_relation(rv)?
            {
                // The relation, or the view an updatable view is written through, with rules.
                let with_rules = match firing_rules(&self.cat, self.ctx, oid, None).is_empty() {
                    false => Some(rv.relname.clone()),
                    true => self.ruled_under(oid, None)?,
                };
                if let Some(name) = with_rules {
                    super::dml::merge_whens(s)?;
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        format!("cannot execute MERGE on relation \"{name}\""),
                    )
                    .detail("MERGE is not supported for relations with rules."));
                }
            }
            return Ok(None);
        }
        let Some(tg) = target(n) else {
            return Ok(None);
        };
        let Some((oid, table, owner, is_view)) =
            self.rule_relation(tg.rv)?
        else {
            return Ok(None);
        };
        let rules = firing_rules(&self.cat, self.ctx, oid, Some(tg.event));
        let conflict_ruled = |products: bool| {
            matches!(inner(n), Some(NodeEnum::InsertStmt(s)) if s.on_conflict_clause.is_some())
                && (products || self.cat.rules.values().any(|r| r.table == oid && r.event == '2'))
        };
        let refused = || {
            Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "INSERT with ON CONFLICT clause cannot be used with table that has INSERT or UPDATE rules",
            )
        };
        if rules.is_empty() {
            // (Not of an updatable view: the relation under it is asked.)
            if !is_view && conflict_ruled(false) {
                return Err(refused());
            }
            // An updatable view over a view with rules: the statement on that view
            // (rewriteTargetView), whose rules then apply.
            let before = self.written_through.needs.is_none().then(|| self.perms.clone());
            if let Some(r) = self.rewritten_below(n, &tg, oid, None, src) {
                // (Nothing is left of the statement: nor what it needs.)
                let r = r?;
                if r.is_empty() && let Some(p) = before {
                    self.perms = p;
                }
                return Ok(Some(r));
            }
            if is_view && self.conflict_ruled_below(n, oid)? {
                return Err(refused());
            }
            return Ok(None);
        }
        let products = rules.iter().any(|r| !r.actions.is_empty());
        // (RewriteQuery: an INSERT ... SELECT action can't take a query's data-modifying
        // WITH along.)
        let modifying_with = tg.with.is_some_and(|w| {
            w.ctes.iter().any(|c| {
                matches!(inner(c), Some(NodeEnum::CommonTableExpr(c))
                    if c.ctequery.as_deref().and_then(inner).is_some_and(|q| !matches!(q, NodeEnum::SelectStmt(_))))
            })
        });
        if modifying_with
            && rules.iter().flat_map(|r| &r.actions).any(|a| {
                matches!(
                    a.look().ok().as_ref().and_then(|l| l.kind()),
                    Some(NodeEnum::InsertStmt(i))
                        if i.select_stmt.as_deref().and_then(inner).is_some_and(|q| {
                            matches!(q, NodeEnum::SelectStmt(sel) if sel.values_lists.is_empty())
                        })
                )
            })
        {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "INSERT ... SELECT rule actions are not supported for queries having data-modifying statements in WITH",
            ));
        }
        // (A view that is updated through, no DO INSTEAD rule without a condition in the way, isn't meant: the
        // conflict is the relation's under it.)
        let through = is_view && !rules.iter().any(|r| r.instead && r.qual.is_none());
        if !through && conflict_ruled(products) {
            return Err(refused());
        }
        if products && self.rule_events.contains(&(oid, tg.event)) {
            return Err(ring(&table.name));
        }
        let refname = tg
            .rv
            .alias
            .as_ref()
            .map_or_else(|| tg.rv.relname.clone(), |a| ast::alias_name(a).name.to_string());
        // What the statement needs, whichever of its rules' actions stand for it (none: nothing).
        let stays = products || !rules.iter().any(|r| r.instead && r.qual.is_none());
        let own = match self.written_through.needs.is_none() && stays {
            true => Some(self.statement_needs(n, oid)?),
            false => None,
        };
        let noted = own.is_some() || self.written_through.needs.is_some();
        // The statement's rows, as the actions see them.
        // (For an action that updates or deletes, and for another: what it joins has row marks, or not.)
        let mut full: [Option<RuleSource>; 2] = [None, None];
        let (w_refs, has_from) = match inner(n) {
            Some(NodeEnum::UpdateStmt(s)) => (
                s.where_clause.as_deref().is_some_and(|w| {
                    ast::deparse_expr(w).is_ok_and(|sql| refers_to(&sql, &refname, &table))
                }),
                !s.from_clause.is_empty(),
            ),
            Some(NodeEnum::DeleteStmt(s)) => (
                s.where_clause.as_deref().is_some_and(|w| {
                    ast::deparse_expr(w).is_ok_and(|sql| refers_to(&sql, &refname, &table))
                }),
                !s.using_clause.is_empty(),
            ),
            _ => (true, true),
        };
        // An INSERT's source is a relation of its own unless it's one VALUES row.
        let insert_rte = match inner(n) {
            Some(NodeEnum::InsertStmt(s)) => s.select_stmt.as_deref().is_some_and(|sel| {
                !matches!(inner(sel), Some(NodeEnum::SelectStmt(x)) if x.values_lists.len() == 1)
            }),
            _ => false,
        };
        // (`SET (a, b) = (SELECT ..)`: the sub-select's columns have no expression of their own to put where NEW is.)
        let multiple = match inner(n) {
            Some(NodeEnum::UpdateStmt(s)) => assigned_together(&s.target_list),
            _ => Vec::new(),
        };
        let refuse_multiple = |read: &NewRead| match multiple.iter().any(|c| read.has(c)) {
            true => Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "NEW variables in ON UPDATE rules cannot reference columns that are part of a multiple assignment in the subject UPDATE command",
            )),
            false => Ok(()),
        };
        let mut pieces: Vec<Piece> = Vec::new();
        let mut instead = false;
        let mut quals: Vec<Arc<Rule>> = Vec::new();
        let mut returning = false;
        self.rule_events.push((oid, tg.event));
        let r = (|| -> Result<()> {
            for r in &rules {
                let qsrc = match (r.instead, &r.qual) {
                    (true, Some(_)) => QSrc::QualInstead,
                    (true, None) => {
                        instead = true;
                        QSrc::Instead
                    }
                    (false, _) => QSrc::Also,
                };
                if qsrc == QSrc::QualInstead {
                    quals.push(r.clone());
                }
                // (Put into the statement itself, too, turned round: whatever the rule does.)
                let mut asked = NewRead::default();
                if let Some(q) = &r.qual {
                    asked.add(&q.look_expr()?.apart().0, true);
                    asked.add_generated(&table)?;
                    refuse_multiple(&asked)?;
                }
                for a in &r.actions {
                    let (tree, mode) = a.look()?.apart();
                    let mut node = tree.clone();
                    expand_old_new_star(&mut node, &table);
                    let (uses_old, uses_new) = old_new_refs(&a.sql);
                    let needed = match tg.event {
                        '3' => uses_new || insert_rte || r.qual.is_some(),
                        e => {
                            uses_old
                                || (uses_new && e == '2')
                                || r.qual.is_some()
                                || w_refs
                                || has_from
                        }
                    };
                    // RETURNING: the statement's, computed from the action's.
                    let map_ret = if tg.returning.is_empty() {
                        strip_returning(&mut node);
                        false
                    } else if has_returning(&node) {
                        if returning {
                            return Err(Error::new(
                                code::FEATURE_NOT_SUPPORTED,
                                "cannot have RETURNING lists in multiple rules",
                            ));
                        }
                        returning = true;
                        true
                    } else {
                        false
                    };
                    // The statement's RETURNING old / new: the action's over its own rows.
                    let split = map_ret
                        && returning_reads_old_new(n)
                        && self.with_mode(mode.clone(), |b| b.returning_with_old_new(&mut node)).0?;
                    if let Some(v) = values_as_select(&node) {
                        node = v;
                    }
                    let injected = inject(&mut node, tg.event != '3' && !has_from);
                    if !injected && needed && command(&node) != 'n' {
                        return Err(Error::new(
                            code::FEATURE_NOT_SUPPORTED,
                            "conditional UNION/INTERSECT/EXCEPT statements are not implemented",
                        ));
                    }
                    let joined = matches!(command(&node), 'u' | 'd');
                    let source = if tg.event == '3' || needed {
                        let of = &mut full[usize::from(joined)];
                        match of {
                            Some(rows) => rows.clone(),
                            None => of.insert(self.over_target(noted, |b| b.statement_rows(n, &table, oid, true, joined))?).clone(),
                        }
                    } else {
                        self.over_target(noted, |b| b.statement_rows(n, &table, oid, false, joined))?
                    };
                    let mut read = NewRead::default();
                    read.add(&node, false);
                    read.columns.extend(asked.columns.iter().cloned());
                    read.whole |= asked.whole;
                    read.add_generated(&table)?;
                    refuse_multiple(&read)?;
                    let source = source.for_reader(&read, joined);
                    let source = match &r.qual {
                        Some(q) => {
                            let (n, mode) = q.look_expr()?.apart();
                            self.with_mode(mode, |b| b.rule_qual_rows(source, &n, Some(owner))).0?
                        }
                        None => source,
                    };
                    let mut got = self.with_mode(mode, |b| b.bind_rule_action(&node, source, owner, qsrc)).0?;
                    if map_ret
                        && let Some(p) = got.iter_mut().rev().find(|p| p.cmd != 's' && p.cmd != 'n')
                    {
                        let rows = split.then_some(p.cmd);
                        self.over_target(noted, |b| b.returning_from_rule(p, tg.returning, &refname, &table, tg.event, rows))?;
                    }
                    pieces.extend(got);
                }
            }
            Ok(())
        })();
        self.rule_events.pop();
        r?;
        // (rewriteTargetView's refusal comes before RETURNING's.)
        if !instead
            && is_view
            && !quals.is_empty()
            && !self.view_has_instead_trigger(oid, tg.event)
        {
            let (msg, verb_ing) = match tg.event {
                '3' => (format!("cannot insert into view \"{}\"", table.name), "inserting into"),
                '2' => (format!("cannot update view \"{}\"", table.name), "updating"),
                _ => (format!("cannot delete from view \"{}\"", table.name), "deleting from"),
            };
            let upper = match tg.event {
                '3' => "INSERT",
                '2' => "UPDATE",
                _ => "DELETE",
            };
            return Err(Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, msg)
                .detail("Views with conditional DO INSTEAD rules are not automatically updatable.")
                .hint(format!("To enable {verb_ing} the view, provide an INSTEAD OF {upper} trigger or an unconditional ON {upper} DO INSTEAD rule.")));
        }
        if (instead || !quals.is_empty()) && !tg.returning.is_empty() && !returning {
            let (verb, upper) = match tg.event {
                '3' => ("INSERT", "INSERT"),
                '2' => ("UPDATE", "UPDATE"),
                _ => ("DELETE", "DELETE"),
            };
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                format!(
                    "cannot perform {verb} RETURNING on relation \"{}\"",
                    table.name
                ),
            )
            .hint(format!(
                "You need an unconditional ON {upper} DO INSTEAD rule with a RETURNING clause."
            )));
        }
        // (An updatable view's statement goes on to the relation under it, whose rules may be others.)
        let below = match !instead && is_view {
            true => {
                self.rewritten_below(n, &tg, oid, own, src).transpose()?
            }
            false => None,
        };
        if let Some(ps) = below {
            let at = if tg.event == '3' { 0 } else { pieces.len() };
            pieces.splice(at..at, ps);
        } else if !instead {
            if is_view && self.conflict_ruled_below(n, oid)? {
                return Err(refused());
            }
            let (mut plan, cols) = self.over_target(noted, |b| b.bind_plain(n))?;
            for r in &quals {
                if let Some(q) = &r.qual {
                    self.add_inverted_qual(&mut plan, q, &table, owner)?;
                }
            }
            let p = Piece {
                plan,
                cols,
                src,
                cmd: tg.cmd,
            };
            if tg.event == '3' {
                pieces.insert(0, p);
            } else {
                pieces.push(p);
            }
        }
        if tg.with.is_some() && pieces.iter().filter(|p| p.cmd != 'n').count() > 1 {
            return Err(Error::new(
                code::FEATURE_NOT_SUPPORTED,
                "WITH cannot be used in a query that is rewritten by rules into multiple queries",
            ));
        }
        if modifying_with {
            pieces.iter_mut().filter(|p| p.cmd != 'n').for_each(|p| with_around(&mut p.plan));
        }
        Ok(Some(pieces))
    }

    /// The first relation under view `oid`, down the automatically updatable views, that has rules (for `event`,
    /// or any), if a write comes to it: a view with an INSTEAD OF trigger takes it.
    fn ruled_under(&mut self, oid: u32, event: Option<char>) -> Result<Option<String>> {
        // (Asked again at each view on the way down.)
        let mut passed = Vec::new();
        let found = self.ruled_down(oid, event, &mut passed)?;
        self.ruled.extend(passed.into_iter().map(|o| ((o, event), found.clone())));
        Ok(found)
    }

    fn ruled_down(&mut self, mut oid: u32, event: Option<char>, passed: &mut Vec<u32>) -> Result<Option<String>> {
        while let Some(v) = self.cat.views.get(&oid).cloned() {
            if let Some(known) = self.ruled.get(&(oid, event)) {
                return Ok(known.clone());
            }
            if passed.contains(&oid) {
                return Err(ring(&v.name));
            }
            passed.push(oid);
            let taken = event.as_ref().map_or(['2', '3', '4'].as_slice(), std::slice::from_ref).iter().any(|e| self.view_has_instead_trigger(oid, *e));
            if v.materialized || taken {
                break;
            }
            let Ok(vb) = self.view_update_layer(&v, false, false, true)? else { break };
            if !firing_rules(&self.cat, self.ctx, vb.base.oid, event).is_empty() {
                return Ok(Some(vb.base.name.clone()));
            }
            oid = vb.base.oid;
        }
        Ok(None)
    }

    /// `rewriteTargetView` for an automatically updatable view `oid` whose relation is a
    /// view with rules for the event: the statement written against that view (the view's
    /// WHERE added, its columns renamed to the ones under them). None otherwise.
    /// `own`: what the statement needs of the view, where that was asked (`statement_needs`).
    fn through_view(&mut self, n: &Node, tg: &Target, oid: u32, own: Option<Needs>) -> Result<Option<(Node, WrittenThrough)>> {
        let Some(v) = self.cat.views.get(&oid).cloned() else {
            return Ok(None);
        };
        if v.materialized || self.view_has_instead_trigger(oid, tg.event) {
            return Ok(None);
        }
        let Ok(vb) = self.view_update_layer(&v, false, false, true)? else {
            return Ok(None);
        };
        let map = &vb.layers[0].1;
        // The relation under it: a view, or a table, with rules of its own.
        let (iv_oid, iv_schema, iv_name, iv_cols, iv_live): (
            u32,
            u32,
            String,
            Vec<String>,
            Vec<String>,
        ) = match self.cat.views.get(&vb.base.oid) {
            Some(iv) => {
                let cols: Vec<String> = iv.columns.iter().map(|c| c.0.clone()).collect();
                (iv.oid, iv.schema, iv.name.clone(), cols.clone(), cols)
            }
            None => match self.cat.tables.get(&vb.base.oid) {
                Some(t) => (
                    t.oid,
                    t.schema,
                    t.name.clone(),
                    t.columns.iter().map(|c| c.name.clone()).collect(),
                    t.columns
                        .iter()
                        .filter(|c| !c.dropped)
                        .map(|c| c.name.clone())
                        .collect(),
                ),
                None => return Ok(None),
            },
        };
        // (Or a view over one with rules: the statement on it is rewritten in turn.)
        if firing_rules(&self.cat, self.ctx, iv_oid, Some(tg.event)).is_empty() && self.ruled_under(iv_oid, Some(tg.event))?.is_none() {
            return Ok(None);
        }
        let (query, mode) = v.query.look()?.apart();
        let Some(NodeEnum::SelectStmt(q)) = &query.node else {
            return Ok(None);
        };
        let Some(NodeEnum::RangeVar(from)) = q.from_clause.first().and_then(inner) else {
            return Ok(None);
        };
        let under = |name: &str| -> Option<String> {
            let k = v.columns.iter().position(|c| c.0 == name)?;
            let i = map.get(k).copied().flatten()?;
            iv_cols.get(i).cloned()
        };
        // What the statement needs of the view, as written: of what is under each view, its owner needs as much.
        let mut through = self.written_through.clone();
        let (needs, marked) = match (through.needs.take(), own) {
            (Some(p), _) => (p, None),
            (None, Some(own)) => own,
            (None, None) => self.statement_needs(n, oid)?,
        };
        let role = self.view_role(&v);
        let mapped = |cols: &BTreeSet<i16>| cols.iter().filter_map(|c| Some(map.get(*c as usize - 1)?.as_ref().map(|i| *i as i16 + 1)?)).collect();
        let below = RelPerm {
            oid: iv_oid,
            as_user: role,
            privs: needs.privs,
            select_cols: if needs.privs & acl::SELECT != 0 { vb.reads[0].clone() } else { BTreeSet::new() },
            insert_cols: mapped(&needs.insert_cols),
            update_cols: mapped(&needs.update_cols),
        };
        let saved_as = std::mem::replace(&mut self.check_as, role);
        self.require_rel(iv_oid, needs.privs);
        self.check_as = saved_as;
        self.perms.add(&Perms { rels: vec![below.clone()], ..Default::default() });
        through.needs = Some(below);
        let as_role = self.mark_role(role, true);
        let target = pb::RangeVar {
            schemaname: self.cat.schema_name(iv_schema).to_string(),
            relname: iv_name.clone(),
            inh: from.inh,
            relpersistence: "p".into(),
            // (By a name nothing else in the statement has; it shows as the view's query has it.)
            alias: Some(ast::implicit_alias(
                self.cat.schema_name(iv_schema),
                TARGET_NAME,
                Some(&ast::shown_alias(from).unwrap_or_else(|| from.relname.clone())),
            )),
            location: as_role,
            catalogname: ast::BOUND_RELATION.into(),
            ..Default::default()
        };
        let failed = std::cell::RefCell::new(None);
        let keep = |r: Result<()>| {
            if let Err(e) = r {
                failed.borrow_mut().get_or_insert(e);
            }
        };
        // The view's check option (rewriteTargetView): asked of the new rows, its columns the relation's under
        // it; so are those of the views above. With a cascaded one above, this view has one too.
        let checked = through.cascaded || v.check_option.is_some();
        through.cascaded |= v.check_option.as_deref() == Some("cascaded");
        // The view's WHERE, about the target, and what else it reads read as the view does.
        let vwhere = q.where_clause.as_deref().cloned().map(|mut w| {
            ast::each_sublink(&mut w, as_role);
            let at = (0..vb.base.columns.len()).map(Some).collect();
            self.mark_text(ViewText::Part { node: Arc::new(w), cond: true, of: TARGET_NAME.into(), mode: mode.clone(), over: vb.seen.clone().unwrap_or_default(), reads: vb.cond_reads.clone(), at })
        });
        let and = |a: Option<Box<Node>>, b: Option<Node>| -> Option<Box<Node>> {
            match (a, b) {
                (Some(a), Some(b)) => Some(Box::new(ast::mk(NodeEnum::BoolExpr(Box::new(
                    pb::BoolExpr {
                        boolop: pb::BoolExprType::AndExpr as i32,
                        args: vec![*a, b],
                        location: -1,
                        ..Default::default()
                    },
                ))))),
                (a, None) => a,
                (None, Some(b)) => Some(Box::new(b)),
            }
        };
        // The statement's references to the view's columns, as the ones under them.
        let renames: Vec<(String, String)> = v
            .columns
            .iter()
            .filter_map(|c| under(&c.0).map(|u| (c.0.clone(), u)))
            .collect();
        // (A column the view computes isn't one of the relation's, which may have another of that name.)
        let same_cols = v.columns.len() == iv_live.len()
            && renames.len() == v.columns.len()
            && renames.iter().zip(&iv_live).all(|((c, u), ic)| c == u && u == ic);
        let computed = std::cell::Cell::new(false);
        let (texts, first_text) = (std::cell::RefCell::new(Vec::new()), self.view_texts.len());
        let known_texts = self.view_texts.clone();
        // A column the view computes, of the target as `of`.
        let computes = |name: &str, of: &str| -> Option<Node> {
            let k = v.columns.iter().position(|c| c.0 == name).filter(|_| q.target_list.len() == v.columns.len())?;
            let Some(NodeEnum::ResTarget(rt)) = inner(&q.target_list[k]) else { return None };
            let mut node = (**rt.val.as_ref()?).clone();
            ast::each_sublink(&mut node, as_role);
            let at = (0..vb.base.columns.len()).map(Some).collect();
            let mut texts = texts.borrow_mut();
            texts.push(ViewText::Part { node: Arc::new(node), cond: false, of: of.into(), mode: mode.clone(), over: vb.seen.clone()?, reads: vb.col_reads.get(k)?.clone(), at });
            Some(text_node(first_text + texts.len() - 1))
        };
        let rename = |n: &mut Node| {
            keep(ast::each_column_ref(n, &mut |c| {
                // (A text of a view above: its relation is this view.)
                if let Some(ViewText::Part { node, cond, of, mode, over, reads, at }) = text_number(c.location).and_then(|k| known_texts.get(k)) {
                    let at: Vec<Option<usize>> = at.iter().map(|i| i.and_then(|i| map.get(i).copied().flatten())).collect();
                    let whole = reads.contains(&0);
                    if at.iter().enumerate().any(|(i, to)| to.is_none() && (whole || reads.contains(&(i as i16 + 1)))) {
                        computed.set(true);
                    }
                    let mut texts = texts.borrow_mut();
                    c.location = TEXTS - (first_text + texts.len()) as i32;
                    texts.push(ViewText::Part { node: node.clone(), cond: *cond, of: of.clone(), mode: mode.clone(), over: over.clone(), reads: reads.clone(), at });
                    return;
                }
                if c.location != TARGET {
                    return;
                }
                let k = c.fields.len() - 1;
                let of = if k == 1 { ast::sval(&c.fields[0]).map(str::to_string) } else { None };
                match c.fields[k].node.as_mut() {
                    Some(NodeEnum::String(s)) if k > 0 => match renames.iter().find(|(c, _)| *c == s.sval) {
                        Some((_, u)) => s.sval = u.clone(),
                        None => match of.and_then(|of| computes(&s.sval, &of)).and_then(|n| n.node) {
                            Some(NodeEnum::ColumnRef(text)) => *c = text,
                            _ => computed.set(true),
                        },
                    },
                    // (Its whole row.)
                    _ => computed.set(computed.get() || !same_cols),
                }
            }))
        };
        // RETURNING's columns keep the view's names, and a `*` is its columns.
        let rename_returning = |list: &mut Vec<Node>, others: bool| {
            let mut out = Vec::with_capacity(list.len());
            for mut t in list.drain(..) {
                let Some(NodeEnum::ResTarget(rt)) = t.node.as_mut() else { continue };
                let (fields, ours) = match rt.val.as_deref().and_then(inner) {
                    Some(NodeEnum::ColumnRef(c)) => (c.fields.clone(), c.location == TARGET),
                    _ => (Vec::new(), false),
                };
                let star = matches!(fields.last().and_then(inner), Some(NodeEnum::AStar(_)));
                let of = fields.len().checked_sub(2).and_then(|k| ast::sval(&fields[k]));
                if star && !same_cols && (of.is_none() || ours) {
                    if of.is_none() && others {
                        computed.set(true);
                    }
                    let of = of.unwrap_or(TARGET_NAME);
                    let q = ast::mk(NodeEnum::String(pb::String { sval: of.to_string() }));
                    out.extend(v.columns.iter().map(|(c, _)| {
                        let val = match under(c) {
                            Some(u) => {
                                let col = ast::mk(NodeEnum::String(pb::String { sval: u }));
                                ast::mk(NodeEnum::ColumnRef(pb::ColumnRef { fields: vec![q.clone(), col], location: TARGET }))
                            }
                            None => computes(c, of).unwrap_or_else(|| {
                                computed.set(true);
                                ast::mk(NodeEnum::AConst(pb::AConst { isnull: true, location: -1, val: None }))
                            }),
                        };
                        ast::mk(NodeEnum::ResTarget(Box::new(pb::ResTarget {
                            name: c.clone(),
                            val: Some(Box::new(val)),
                            location: -1,
                            ..Default::default()
                        })))
                    }));
                    continue;
                }
                if rt.name.is_empty()
                    && let Some(c) = fields.last().and_then(ast::sval)
                {
                    rt.name = c.to_string();
                }
                if let Some(val) = rt.val.as_deref_mut() {
                    rename(val);
                }
                out.push(t);
            }
            *list = out;
        };
        // What a view's column takes by default (build_column_default at the view).
        let cat = self.cat.clone();
        let default = |name: &str| -> Option<Node> {
            use super::views::ViewDefault;
            let k = v.columns.iter().position(|c| c.0 == name)?;
            let ty = v.columns[k].1.clone();
            let text = match super::views::view_default(&cat, &v, k)? {
                ViewDefault::Stored(d) => ViewText::Default { def: d.clone(), ty, name: name.to_string() },
                ViewDefault::Text(d) => ViewText::Value { text: d.to_string(), ty },
            };
            let mut texts = texts.borrow_mut();
            texts.push(text);
            Some(text_node(first_text + texts.len() - 1))
        };
        let is_default = |n: &Node| matches!(inner(n), Some(NodeEnum::SetToDefault(_)));
        // A SET list: its columns those under the view's, their values too. Whether each has one.
        let assigned = |list: &mut Vec<Node>| -> Result<bool> {
            let of = |t: &Node| match inner(t) {
                Some(NodeEnum::ResTarget(rt)) => v.columns.iter().position(|c| c.0 == rt.name),
                _ => None,
            };
            let several = |t: &Node| matches!(inner(t), Some(NodeEnum::ResTarget(rt)) if matches!(rt.val.as_deref().and_then(inner), Some(NodeEnum::MultiAssignRef(_))));
            let cols: Vec<Option<usize>> = list.iter().map(of).collect();
            let below = |k: &Option<usize>| k.and_then(|k| under(&v.columns[k].0));
            let one = |i: usize| cols[..i].iter().any(|c| c != &cols[i] && below(c).is_some() && below(c) == below(&cols[i]));
            if (1..cols.len()).any(one) && !list.iter().any(several) {
                list.sort_by_key(of);
            }
            for t in list {
                let Some(NodeEnum::ResTarget(rt)) = t.node.as_mut() else { continue };
                let Some(u) = under(&rt.name) else { return Ok(false) };
                if rt.val.as_deref().is_some_and(is_default) && rt.indirection.is_empty() {
                    let null = || ast::mk(NodeEnum::AConst(pb::AConst { isnull: true, location: -1, val: None }));
                    rt.val = Some(Box::new(default(&rt.name).unwrap_or_else(null)));
                } else if let Some(val) = rt.val.as_deref_mut() {
                    rename(val);
                }
                rt.name = u;
            }
            Ok(true)
        };
        for cond in through.checks.iter_mut().map(|c| &mut c.1).chain(&mut through.barriers) {
            rename(cond);
        }
        if checked && let Some(w) = &vwhere {
            through.checks.push((v.name.clone(), w.clone()));
        }
        // (A security barrier's is asked before anything else is: rewriteTargetView's securityQuals.)
        let vwhere = match vwhere {
            Some(w) if tg.event != '3' && v.option("security_barrier") => {
                through.barriers.push(w);
                None
            }
            w => w,
        };
        let mut node = n.clone();
        if let Some(at) = marked {
            let refname = tg.rv.alias.as_ref().map_or(tg.rv.relname.as_str(), |a| ast::alias_name(a).name);
            let of = |q: &str| q == refname;
            keep(mark_target(&mut node, &at, &of));
            // (An index's expressions and condition read nothing else.)
            if let Some(NodeEnum::InsertStmt(s)) = node.node.as_mut()
                && let Some(i) = s.on_conflict_clause.as_deref_mut().and_then(|c| c.infer.as_deref_mut())
            {
                let exprs = i.index_elems.iter_mut().filter_map(|e| match e.node.as_mut() {
                    Some(NodeEnum::IndexElem(e)) => e.expr.as_deref_mut(),
                    _ => None,
                });
                for e in exprs.chain(i.where_clause.as_deref_mut()) {
                    keep(ast::each_column_ref(e, &mut |c| {
                        c.fields.drain(..c.fields.len() - 1);
                        c.location = TARGET;
                    }));
                }
            }
        }
        match node.node.as_mut() {
            Some(NodeEnum::InsertStmt(s)) => {
                // (Each column with the element or field of it that is given.)
                let names: Vec<(String, Vec<Node>)> = if s.cols.is_empty() {
                    let width = match s.select_stmt.as_deref().and_then(inner) {
                        Some(NodeEnum::SelectStmt(sel)) => match sel.values_lists.first().and_then(inner) {
                            Some(NodeEnum::List(l)) => l.items.len(),
                            _ if has_star(sel) => self.select_width(sel, s.with_clause.as_ref())?,
                            _ => first_arm(sel).target_list.len(),
                        },
                        _ => 0,
                    };
                    v.columns.iter().take(width).map(|c| (c.0.clone(), Vec::new())).collect()
                } else {
                    s.cols
                        .iter()
                        .filter_map(|c| match inner(c) {
                            Some(NodeEnum::ResTarget(rt)) => Some((rt.name.clone(), rt.indirection.clone())),
                            _ => None,
                        })
                        .collect()
                };
                // (A row takes the view's defaults, for DEFAULT and for the columns not given.)
                if let Some(NodeEnum::SelectStmt(sel)) = s.select_stmt.as_deref_mut().and_then(|n| n.node.as_mut()) {
                    for row in &mut sel.values_lists {
                        let Some(NodeEnum::List(l)) = row.node.as_mut() else { continue };
                        for (item, (name, path)) in l.items.iter_mut().zip(&names) {
                            if is_default(item)
                                && path.is_empty()
                                && let Some(d) = default(name)
                            {
                                *item = d;
                            }
                        }
                    }
                }
                let mut missing = std::mem::take(&mut through.defaults);
                for (c, _) in &v.columns {
                    if !names.iter().any(|n| n.0 == *c)
                        && !missing.iter().any(|m| m.0 == *c)
                        && let Some(d) = default(c)
                    {
                        missing.push((c.clone(), d));
                    }
                }
                let mut below: Vec<(String, Node)> = Vec::with_capacity(missing.len());
                for (name, d) in missing {
                    let Some(u) = under(&name) else { return Ok(None) };
                    let given = names.iter().any(|n| under(&n.0).as_ref() == Some(&u));
                    if given || below.iter().any(|b| b.0 == u) {
                        return Err(super::dml::assigned_twice(&u));
                    }
                    below.push((u, d));
                }
                through.defaults = below;
                let mut cols: Vec<Node> = Vec::new();
                let column = |k: &usize| v.columns.iter().position(|c| c.0 == names[*k].0);
                if through.order.len() != names.len() {
                    through.order = (0..names.len()).collect();
                }
                through.order.sort_by_key(column);
                let mut taken: Vec<(String, &str, bool)> = Vec::new();
                for (name, path) in &names {
                    let Some(u) = under(name) else {
                        return Ok(None);
                    };
                    // (The view shows it twice: rewriteTargetListIU at the relation under it.)
                    if taken.iter().any(|t| t.0 == u && t.1 != name && !(t.2 && !path.is_empty())) {
                        return Err(super::dml::assigned_twice(&u));
                    }
                    taken.push((u.clone(), name, !path.is_empty()));
                    cols.push(ast::mk(NodeEnum::ResTarget(Box::new(pb::ResTarget {
                        name: u,
                        indirection: path.clone(),
                        location: -1,
                        ..Default::default()
                    }))));
                }
                s.cols = cols;
                if let Some(c) = s.on_conflict_clause.as_deref_mut() {
                    if let Some(i) = c.infer.as_deref_mut() {
                        for e in &mut i.index_elems {
                            let Some(NodeEnum::IndexElem(e)) = e.node.as_mut() else { continue };
                            if !e.name.is_empty() {
                                let Some(u) = under(&e.name) else { return Ok(None) };
                                e.name = u;
                            }
                            e.expr.as_deref_mut().into_iter().for_each(&rename);
                        }
                        i.where_clause.as_deref_mut().into_iter().for_each(&rename);
                    }
                    if !assigned(&mut c.target_list)? {
                        return Ok(None);
                    }
                    c.where_clause.as_deref_mut().into_iter().for_each(&rename);
                }
                if let Some(r) = s.returning_clause.as_mut() {
                    rename_returning(&mut r.exprs, false);
                }
                s.relation = Some(target);
            }
            Some(NodeEnum::UpdateStmt(s)) => {
                if !assigned(&mut s.target_list)? {
                    return Ok(None);
                }
                if let Some(w) = s.where_clause.as_deref_mut() {
                    rename(w);
                }
                s.where_clause = and(s.where_clause.take(), vwhere);
                if let Some(r) = s.returning_clause.as_mut() {
                    rename_returning(&mut r.exprs, !s.from_clause.is_empty());
                }
                s.relation = Some(target);
            }
            Some(NodeEnum::DeleteStmt(s)) => {
                if let Some(w) = s.where_clause.as_deref_mut() {
                    rename(w);
                }
                s.where_clause = and(s.where_clause.take(), vwhere);
                if let Some(r) = s.returning_clause.as_mut() {
                    rename_returning(&mut r.exprs, !s.using_clause.is_empty());
                }
                s.relation = Some(target);
            }
            _ => return Ok(None),
        }
        self.view_texts.extend(texts.into_inner());
        if let Some(e) = failed.take() {
            return Err(e);
        }
        if computed.get() {
            return Err(crate::error::unsupported(format!(
                "a computed column or the whole row of view \"{}\" in a write to a relation with rules",
                v.name
            )));
        }
        Ok(Some((node, through)))
    }

    /// How many columns a query has.
    fn select_width(&self, sel: &pb::SelectStmt, with: Option<&pb::WithClause>) -> Result<usize> {
        let mut sel = sel.clone();
        if let Some(w) = with {
            match &mut sel.with_clause {
                Some(own) => own.ctes.splice(0..0, w.ctes.iter().cloned()).for_each(drop),
                none => *none = Some(w.clone()),
            }
        }
        let mut b = Binder::new(self.ctx, self.params.clone());
        b.cat = self.cat.clone();
        b.unplanned = true;
        let n = ast::mk(NodeEnum::SelectStmt(Box::new(sel)));
        Ok(b.with_mode(self.mode.clone(), |b| b.bind_statement(&n)).0?.cols.len())
    }

    fn view_has_instead_trigger(&self, oid: u32, event: char) -> bool {
        use crate::catalog::trigger_type as tt;
        let ev = match event {
            '3' => tt::INSERT,
            '2' => tt::UPDATE,
            _ => tt::DELETE,
        };
        self.cat.triggers.values().any(|x| {
            x.table == oid && x.tgtype & tt::INSTEAD != 0 && x.tgtype & ev != 0 && x.tgtype & tt::ROW != 0
        })
    }

    /// A statement bound as written (its relation's rules not applied again).
    fn bind_plain(&mut self, n: &Node) -> Result<(Plan, Vec<OutCol>)> {
        let (mut plan, cols) = match inner(n) {
            Some(NodeEnum::InsertStmt(s)) => self.bind_insert(s)?,
            Some(NodeEnum::UpdateStmt(s)) => self.bind_update(s)?,
            Some(NodeEnum::DeleteStmt(s)) => self.bind_delete(s)?,
            Some(NodeEnum::SelectStmt(s)) => return self.bind_select_stmt(s),
            Some(NodeEnum::NotifyStmt(s)) => return self.bind_notify(s),
            _ => return Err(crate::error::internal("not a rule action")),
        };
        if !self.deparse {
            self.planned_in_analysis += 1;
            self.hidden_rtes += crate::sql::paths::plan_query(self.ctx, &mut plan);
            if !self.unplanned {
                super::check_merge_keys(self.ctx, &mut plan)?;
            }
        }
        Ok((plan, cols))
    }

    /// NOTIFY as a rule action: `SELECT pg_notify(channel, payload)`.
    fn bind_notify(&mut self, s: &pb::NotifyStmt) -> Result<(Plan, Vec<OutCol>)> {
        let lit = |t: &str| format!("'{}'", t.replace('\'', "''"));
        let payload = if s.payload.is_empty() {
            "NULL".to_string()
        } else {
            lit(&s.payload)
        };
        let sql = format!(
            "SELECT pg_catalog.pg_notify({}, {payload})",
            lit(&s.conditionname)
        );
        let node = ast::parse_stmt(&sql)?;
        let Some(NodeEnum::SelectStmt(sel)) = inner(&node) else {
            return Err(crate::error::internal("NOTIFY"));
        };
        let (plan, _) = self.bind_select_stmt(sel)?;
        Ok((plan, Vec::new()))
    }

    /// Bind one rule action reading `source`, as the rule's owner, in a level of its own;
    /// the rules of the relation it writes apply in turn.
    fn bind_rule_action(
        &mut self,
        node: &Node,
        source: RuleSource,
        owner: u32,
        src: QSrc,
    ) -> Result<Vec<Piece>> {
        let saved_src = self.rule_src.replace(source);
        let saved_reach = self.leave_statement();
        // (Another statement: no check option is its.)
        let saved_through = std::mem::take(&mut self.written_through);
        let saved_as = self.check_as.replace(owner);
        let saved_around = std::mem::replace(&mut self.events_around, self.rule_events.len());
        let mut lvl = Level::new();
        lvl.barrier = true;
        self.levels.push(lvl);
        let r = self.as_bound(|b| -> Result<Vec<Piece>> {
            if let Some(ps) = b.rewrite(node, src)? {
                return Ok(ps);
            }
            let (plan, cols) = b.bind_plain(node)?;
            Ok(vec![Piece {
                plan,
                cols,
                src,
                cmd: command(node),
            }])
        });
        self.levels.pop();
        self.check_as = saved_as;
        self.events_around = saved_around;
        self.written_through = saved_through;
        self.back_in_statement(saved_reach);
        self.rule_src = saved_src;
        r.map_err(strip_position)
    }

    /// The statement's rows as its rules' actions read them. `full`: the target's rows
    /// (OLD, and for UPDATE, NEW); otherwise only what else limits the statement (its FROM
    /// items and WHERE), for actions that don't read the target. `joined`: for one that updates or deletes, which
    /// has row marks for its relations.
    fn statement_rows(&mut self, n: &Node, table: &Arc<Table>, oid: u32, full: bool, joined: bool) -> Result<RuleSource> {
        let marks = std::mem::replace(&mut self.row_marks, joined);
        let r = self.statement_rows_here(n, table, oid, full);
        self.row_marks = marks;
        r
    }

    fn statement_rows_here(&mut self, n: &Node, table: &Arc<Table>, oid: u32, full: bool) -> Result<RuleSource> {
        let ncols = table.columns.len();
        match inner(n) {
            Some(NodeEnum::InsertStmt(s)) => {
                let mut s = (**s).clone();
                s.returning_clause = None;
                s.on_conflict_clause = None;
                let saved = self.rule_target.replace(oid);
                // (No row is written here: the views' check options are not asked.)
                let checks = std::mem::take(&mut self.written_through.checks);
                let r = self.bind_insert(&s);
                self.written_through.checks = checks;
                self.rule_target = saved;
                let (plan, _) = r?;
                let (plan, own_list) = new_rows(plan, table)?;
                Ok(RuleSource {
                    plan: Arc::new(plan),
                    table: table.clone(),
                    old: None,
                    new: Some(0),
                    own_list,
                })
            }
            Some(NodeEnum::UpdateStmt(s)) => {
                let plan = self.modified_rows(
                    s.relation.as_ref().unwrap(),
                    &s.from_clause,
                    s.where_clause.as_deref(),
                    Some(&s.target_list),
                    s.with_clause.as_ref(),
                    table,
                    full,
                )?;
                Ok(RuleSource {
                    plan: Arc::new(plan),
                    table: table.clone(),
                    old: full.then_some(0),
                    new: full.then_some(ncols),
                    own_list: true,
                })
            }
            Some(NodeEnum::DeleteStmt(s)) => {
                let plan = self.modified_rows(
                    s.relation.as_ref().unwrap(),
                    &s.using_clause,
                    s.where_clause.as_deref(),
                    None,
                    s.with_clause.as_ref(),
                    table,
                    full,
                )?;
                Ok(RuleSource {
                    plan: Arc::new(plan),
                    table: table.clone(),
                    old: full.then_some(0),
                    new: None,
                    own_list: true,
                })
            }
            _ => Err(crate::error::internal("not a rule event")),
        }
    }

    /// The rows an UPDATE / DELETE touches: OLD's columns, then (UPDATE) NEW's.
    #[allow(clippy::too_many_arguments)]
    fn modified_rows(
        &mut self,
        rv: &pb::RangeVar,
        from: &[Node],
        where_: Option<&Node>,
        sets: Option<&[Node]>,
        with: Option<&pb::WithClause>,
        table: &Arc<Table>,
        full: bool,
    ) -> Result<Plan> {
        let noted = std::mem::take(&mut self.target_noted);
        let mut rv = rv.clone();
        if noted && self.marked_role(rv.location).is_none() {
            rv.location = self.mark_role(self.check_as, false);
        }
        // (Its WITH's items write on their own account: `Binder::writing`.)
        let through = std::mem::take(&mut self.written_through);
        let own = through.clone();
        let body = |b: &mut Self| -> Result<(Plan, Vec<OutCol>)> {
            (b.written_through, b.target_noted) = (own, noted);
            let saved_scope = std::mem::take(&mut b.level().scope);
            let saved_st = std::mem::take(&mut b.level().st);
            let r = (|| -> Result<Plan> {
                let mut items = Vec::new();
                if full {
                    items.push(ast::mk(NodeEnum::RangeVar(rv.clone())));
                }
                items.extend(from.iter().cloned());
                let mut plan = b.bind_from(&items, None)?;
                if full {
                    b.first_is_target();
                }
                if full && !b.written_through.barriers.is_empty() {
                    let rel = b.scope().rels[0].clone();
                    let above = b.view_barriers(&rel)?;
                    // (The target's alone, whatever is joined to it.)
                    let view = b.cat.views.contains_key(&table.oid);
                    plan = at_first(plan, items.len(), &mut |p| match view {
                        true => super::optimize::add_view_barriers(&b.cat, p, above.clone()),
                        false => super::optimize::add_view_security(&b.cat, p, above.clone()),
                    });
                }
                if let Some(w) = where_ {
                    let pred = b.in_clause(Clause::Where, |b| b.bind_expr(w))?;
                    let pred = b.coerce_bool(pred, "WHERE")?;
                    plan = super::optimize::add_filter(&b.cat, plan, pred);
                }
                let mut exprs = Vec::new();
                if full {
                    let rel = b.scope().rels.first().cloned().unwrap_or_default();
                    let old: Vec<Expr> = table
                        .columns
                        .iter()
                        .map(|c| {
                            rel.cols
                                .iter()
                                .find(|x| !x.hidden && !c.dropped && x.name == c.name)
                                .map_or_else(|| Expr::null(c.ty.clone()), |x| x.expr.clone())
                        })
                        .collect();
                    exprs.extend(old.iter().cloned());
                    if let Some(list) = sets {
                        let sets = b.bind_set_list(list, table, None, 0)?;
                        for (i, o) in old.into_iter().enumerate() {
                            exprs.push(
                                sets.iter()
                                    .rev()
                                    .find(|(c, _)| *c == i)
                                    .map_or(o, |(_, e)| e.clone()),
                            );
                        }
                    }
                }
                Ok(super::optimize::project(plan, exprs))
            })();
            b.level().scope = saved_scope;
            b.level().st = saved_st;
            (b.written_through, b.target_noted) = Default::default();
            Ok((r?, Vec::new()))
        };
        let r = match with {
            Some(w) => self.with_ctes(w, body),
            None => body(self),
        };
        self.written_through = through;
        Ok(r?.0)
    }

    /// `source` limited to the rows where the rule's WHERE condition holds.
    fn rule_qual_rows(&mut self, mut source: RuleSource, qual: &Node, owner: Option<u32>) -> Result<RuleSource> {
        let rels = self.rule_rels(&source, false)?;
        let pred = self.bind_over_rels(rels, qual, owner)?;
        let plan = Arc::try_unwrap(std::mem::replace(&mut source.plan, Arc::new(Plan::One)))
            .unwrap_or_else(|a| (*a).clone());
        source.plan = Arc::new(super::optimize::add_filter(&self.cat, plan, pred));
        Ok(source)
    }

    /// A publication's row filter (as stored) over the row of a relation `name` with these columns.
    pub(crate) fn bind_row_filter(&mut self, name: &str, cols: &[OutCol], d: &crate::catalog::Def) -> Result<Expr> {
        self.bind_def_over_rels(None, vec![super::derived_rel(name, cols, 0)], d, None)
    }

    /// The stored condition `d` of `table` over the given scope, in a level of its own (`owner`: `bind_over_rels`).
    fn bind_def_over_rels(&mut self, table: Option<&Arc<Table>>, mut rels: Vec<ScopeRel>, d: &crate::catalog::Def, owner: Option<u32>) -> Result<Expr> {
        let (n, mode) = d.look_expr()?.apart();
        self.with_mode(mode, |b| {
            for r in &mut rels {
                match table {
                    Some(t) => b.own_columns(t, r)?,
                    // (The rows come without their table.)
                    None => (r.own, r.schema) = (true, Some(String::new())),
                }
            }
            b.bind_over_rels(rels, &n, owner)
        })
        .0
    }

    /// A rule's condition over the given scope, in a level of its own. `owner`: the rule's, with whose rights it
    /// reads what it names (setRuleCheckAsUser: its sub-selects' relations; None: only looked at, as it is made).
    /// Its functions are called by whoever runs the statement, as an action's are.
    fn bind_over_rels(&mut self, rels: Vec<ScopeRel>, n: &Node, owner: Option<u32>) -> Result<Expr> {
        let saved_as = owner.map(|o| self.check_as.replace(o));
        let mut lvl = Level::new();
        lvl.barrier = true;
        lvl.scope = Scope { rels };
        self.levels.push(lvl);
        let saved_reach = self.leave_statement();
        let r = (|| {
            // (A rule's that is made is the statement's own text yet.)
            let bind = |b: &mut Self| b.in_clause(Clause::Where, |b| b.bind_expr(n));
            let e = if owner.is_some() { self.as_bound(bind) } else { bind(self) }?;
            self.coerce_bool(e, "WHERE")
        })();
        self.back_in_statement(saved_reach);
        self.levels.pop();
        if let Some(role) = saved_as {
            self.check_as = role;
        }
        r
    }

    /// The statement kept beside qualified INSTEAD rules runs only for rows their
    /// condition isn't true for (`AddInvertedQual`).
    fn add_inverted_qual(&mut self, plan: &mut Plan, qual: &crate::catalog::Def, rel: &Arc<Table>, owner: u32) -> Result<()> {
        match plan {
            Plan::With { body, .. } => {
                let mut b = (**body).clone();
                self.add_inverted_qual(&mut b, qual, rel, owner)?;
                *body = Arc::new(b);
            }
            Plan::Append { inputs, .. } => {
                for i in inputs.iter_mut() {
                    let mut b = (**i).clone();
                    self.add_inverted_qual(&mut b, qual, rel, owner)?;
                    *i = Arc::new(b);
                }
            }
            Plan::Insert(ip) => {
                let t = ip.rules.table.clone();
                // (One VALUES row of constants: its values are NEW's, put in for it
                // (ReplaceVarsFromTargetList), the qualification of no variable then.)
                let row: Option<Vec<Expr>> = match &*ip.source {
                    Plan::Values { rows, .. }
                        if rows.len() == 1
                            && rows[0].iter().all(|e| {
                                let mut plain = e.columns().is_empty() && !e.is_volatile() && !e.has_outer_refs();
                                e.walk(&mut |x| plain &= !matches!(x, Expr::Subquery(_) | Expr::Param(..)));
                                plain
                            }) =>
                    {
                        Some(rows[0].clone())
                    }
                    _ => None,
                };
                let new: Vec<Expr> = rel
                    .columns
                    .iter()
                    .map(|c| {
                        let j = t.column_index(&c.name);
                        match j.and_then(|j| ip.target.iter().position(|x| *x == j)) {
                            Some(p) if row.as_ref().is_some_and(|r| p < r.len()) => {
                                row.as_ref().expect("checked")[p].clone()
                            }
                            Some(p) => Expr::Col(p, c.ty.clone()),
                            None => j
                                .and_then(|j| ip.rules.defaults.get(j).cloned().flatten())
                                .unwrap_or_else(|| Expr::null(c.ty.clone())),
                        }
                    })
                    .collect();
                let pred = self.bind_def_over_rels(Some(rel), vec![expr_rel("new", rel, new)], qual, Some(owner))?;
                let src = (*ip.source).clone();
                ip.source = Arc::new(super::optimize::add_filter(
                    &self.cat,
                    src,
                    Expr::BoolTest(Box::new(pred), BoolTest::IsNotTrue),
                ));
            }
            Plan::Update(up) => {
                let t = up.rules.table.clone();
                let mut old = Vec::new();
                let mut new = Vec::new();
                for c in &rel.columns {
                    let j = t.column_index(&c.name);
                    let o = j.map_or_else(|| Expr::null(c.ty.clone()), |j| Expr::Col(j, c.ty.clone()));
                    new.push(
                        j.and_then(|j| up.sets.iter().rev().find(|(x, _)| *x == j))
                            .map_or_else(|| o.clone(), |(_, e)| e.clone()),
                    );
                    old.push(o);
                }
                // NEW's generated columns are computed from its other columns.
                let new_t: Vec<Expr> = t
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(j, c)| {
                        up.sets
                            .iter()
                            .rev()
                            .find(|(x, _)| *x == j)
                            .map_or_else(|| Expr::Col(j, c.ty.clone()), |(_, e)| e.clone())
                    })
                    .collect();
                for (k, c) in rel.columns.iter().enumerate() {
                    let Some(j) = t.column_index(&c.name) else { continue };
                    let tc = &t.columns[j];
                    let (Some(d), false) = (&tc.generated, tc.dropped) else {
                        continue;
                    };
                    let Some(e) = self.unrecorded(|b| b.bind_generated_of(&t, tc, d))? else {
                        continue;
                    };
                    if let Ok(e) = e.transform(&mut |x| {
                        Ok(match x {
                            Expr::Col(i, ty) => new_t.get(i).cloned().unwrap_or(Expr::Col(i, ty)),
                            x => x,
                        })
                    }) {
                        new[k] = e;
                    }
                }
                let pred = self.bind_def_over_rels(Some(rel), vec![expr_rel("old", rel, old), expr_rel("new", rel, new)], qual, Some(owner))?;
                let src = (*up.source).clone();
                up.source = Arc::new(super::optimize::add_filter(
                    &self.cat,
                    src,
                    Expr::BoolTest(Box::new(pred), BoolTest::IsNotTrue),
                ));
            }
            Plan::Delete(dp) => {
                let t = dp.table.clone();
                let old: Vec<Expr> = rel
                    .columns
                    .iter()
                    .map(|c| {
                        t.column_index(&c.name)
                            .map_or_else(|| Expr::null(c.ty.clone()), |j| Expr::Col(j, c.ty.clone()))
                    })
                    .collect();
                let pred = self.bind_def_over_rels(Some(rel), vec![expr_rel("old", rel, old)], qual, Some(owner))?;
                let src = (*dp.source).clone();
                dp.source = Arc::new(super::optimize::add_filter(
                    &self.cat,
                    src,
                    Expr::BoolTest(Box::new(pred), BoolTest::IsNotTrue),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// The triggering statement's RETURNING, computed from the rule action's (whose list
    /// has the relation's columns, in order).
    fn returning_from_rule(
        &mut self,
        p: &mut Piece,
        list: &[Node],
        refname: &str,
        table: &Arc<Table>,
        event: char,
        rows: Option<char>,
    ) -> Result<()> {
        // With its own OLD / NEW rows (see returning_with_old_new): three times as wide.
        if rows.is_some() {
            p.cols.truncate(p.cols.len() / 3);
        }
        let cols: Vec<OutCol> = p
            .cols
            .iter()
            .zip(table.columns.iter())
            .enumerate()
            .map(|(i, (oc, c))| OutCol {
                name: c.name.clone(),
                ty: oc.ty.clone(),
                table: table.oid,
                attnum: i as i16 + 1,
                domain_array: None,
                domain: c.domain,
                collation: None,
            })
            .collect();
        // OLD and NEW are the rule's row (or its OLD / NEW rows), NULLs where the command
        // has none: an INSERT no OLD, a DELETE no NEW.
        let n = cols.len();
        let input = std::mem::replace(&mut p.plan, Plan::One);
        let col = |i: usize, c: &OutCol| Expr::Col(i, c.ty.clone());
        let mut wide: Vec<Expr> = cols.iter().enumerate().map(|(i, c)| col(i, c)).collect();
        let (old_at, new_at) = match rows {
            Some(cmd) => {
                for (k, missing) in [(1, cmd == 'i'), (2, cmd == 'd')] {
                    wide.extend(cols.iter().enumerate().map(|(i, c)| {
                        if missing { Expr::null(c.ty.clone()) } else { col(k * n + i, c) }
                    }));
                }
                (n, 2 * n)
            }
            None => {
                wide.extend(cols.iter().map(|c| Expr::null(c.ty.clone())));
                match event {
                    '3' => (n, 0),
                    '4' => (0, n),
                    _ => (0, 0),
                }
            }
        };
        p.plan = super::optimize::project(input, wide);
        let mut old = derived_rel("old", &cols, old_at);
        old.qualified_only = true;
        let mut new = derived_rel("new", &cols, new_at);
        new.qualified_only = true;
        let mut lvl = Level::new();
        lvl.barrier = true;
        lvl.scope = Scope {
            rels: vec![derived_rel(refname, &cols, 0), old, new],
        };
        self.levels.push(lvl);
        let saved_reach = self.leave_statement();
        let r = self.in_clause(Clause::Returning, |b| b.bind_targets(list));
        self.back_in_statement(saved_reach);
        self.levels.pop();
        let targets = r?;
        let mut exprs = Vec::new();
        let mut out = Vec::new();
        for t in targets {
            let e = if matches!(t.expr.ty(), DataType::Unknown) {
                self.coerce_implicit(t.expr, &DataType::Text)?
            } else {
                t.expr
            };
            out.push(OutCol {
                name: t.name,
                ty: e.ty(),
                table: t.table,
                attnum: t.attnum,
                domain_array: None,
                domain: None,
                collation: None,
            });
            exprs.push(e);
        }
        let plan = std::mem::replace(&mut p.plan, Plan::One);
        p.plan = super::optimize::project(plan, exprs);
        p.cols = out;
        Ok(())
    }

    /// OLD and NEW of a rule's rows (`RuleSource::rels`), NEW's generated columns computed
    /// from its other columns (the rewriter expands them there).
    fn rule_rels(&mut self, rs: &RuleSource, qualified_only: bool) -> Result<Vec<ScopeRel>> {
        let mut rels = self.rule_scope(rs, qualified_only)?;
        let Some(at) = rs.new else {
            return Ok(rels);
        };
        let t = rs.table.clone();
        for r in rels.iter_mut().filter(|r| r.alias == "new") {
            for (i, c) in t.columns.iter().enumerate() {
                let (Some(d), false) = (&c.generated, c.dropped) else {
                    continue;
                };
                let Some(e) = self.unrecorded(|b| b.bind_generated_of(&t, c, d))? else {
                    continue;
                };
                if let Some(col) = r.cols.get_mut(i) {
                    col.expr = e.shift_cols(at as isize);
                }
            }
        }
        Ok(rels)
    }

    /// The `*RULE*` FROM item of a rule action: its rows, and OLD / NEW over them.
    pub(crate) fn rule_from_item(&mut self) -> Result<(Plan, Scope)> {
        let rs = self.rule_src.clone().ok_or_else(|| crate::error::internal("a rule's rows aren't there"))?;
        let rels = self.rule_rels(&rs, true)?;
        let mut plan = Arc::try_unwrap(rs.plan).unwrap_or_else(|a| (*a).clone());
        // (The statement's views and FROM subqueries are expanded (fireRIRrules) and pulled
        // up after rewriteRuleAction made the action's range table: their relations come
        // after the action's own entries.)
        let depth = self.levels.len();
        self.restamp_rti_below(&mut plan, depth);
        Ok((plan, Scope { rels }))
    }

    /// An INSERT rule action's VALUES rows, evaluated for each of the triggering statement's
    /// rows (a VALUES list joined laterally to `*RULE*`). Returns the source plan and its
    /// columns.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rule_values(
        &mut self,
        sel: &pb::SelectStmt,
        target: &[usize],
        paths: &[super::dml::Placed],
        t: &Arc<Table>,
        rules: &crate::sql::plan::TableRules,
        over: (bool, bool),
        explicit_cols: Option<&[Node]>,
    ) -> Result<(Plan, Vec<usize>)> {
        let rs = self
            .rule_src
            .clone()
            .ok_or_else(|| crate::error::internal("rule action without its rows"))?;
        let rels = self.rule_rels(&rs, true)?;
        let mut rows: Vec<Vec<Expr>> = Vec::new();
        let mut merged: Vec<usize> = Vec::new();
        let mut width = None;
        let parts = sel.values_lists.len() > 1 && paths.iter().any(|p| !p.0.is_empty());
        for l in &sel.values_lists {
            let Some(NodeEnum::List(items)) = inner(l) else {
                continue;
            };
            // OLD.* / NEW.* expand to their columns.
            let mut list: Vec<Node> = Vec::new();
            for it in &items.items {
                if let Some(NodeEnum::ColumnRef(c)) = inner(it)
                    && let [q, star] = c.fields.as_slice()
                    && matches!(inner(star), Some(NodeEnum::AStar(_)))
                    && let Some(q) = ast::sval(q)
                    && (q == "old" && rs.old.is_some() || q == "new" && rs.new.is_some())
                {
                    for col in rs.table.columns.iter().filter(|c| !c.dropped) {
                        list.push(ast::mk(NodeEnum::ColumnRef(pb::ColumnRef {
                            fields: vec![
                                ast::mk(NodeEnum::String(pb::String { sval: q.to_string() })),
                                ast::mk(NodeEnum::String(pb::String {
                                    sval: col.name.clone(),
                                })),
                            ],
                            location: c.location,
                        })));
                    }
                } else {
                    list.push(it.clone());
                }
            }
            if list.len() > target.len() {
                return Err(with_pos(
                    Error::new(
                        code::SYNTAX_ERROR,
                        "INSERT has more expressions than target columns",
                    ),
                    ast::location(&list[target.len()]),
                ));
            }
            if let Some(cols) = explicit_cols
                && list.len() < target.len()
            {
                return Err(with_pos(
                    Error::new(
                        code::SYNTAX_ERROR,
                        "INSERT has more target columns than expressions",
                    ),
                    ast::location(&cols[list.len()]),
                ));
            }
            if *width.get_or_insert(list.len()) != list.len() {
                return Err(Error::new(
                    code::SYNTAX_ERROR,
                    "VALUES lists must all be the same length",
                ));
            }
            let saved = std::mem::replace(
                &mut self.level().scope,
                Scope { rels: rels.clone() },
            );
            let row = (|| -> Result<Vec<Expr>> {
                let mut row = Vec::new();
                for item in &list {
                    row.push(self.in_clause(Clause::Values, |b| b.bind_expr(item))?);
                }
                Ok(row)
            })();
            self.level().scope = saved;
            let row = row?;
            let tgt = &target[..row.len().min(target.len())];
            if parts {
                rows.push(self.row_as_written(row, tgt, paths, t, rules, over)?);
                continue;
            }
            let (row, cols) = self.insert_row(row, tgt, paths, t, rules, over.0, over.1)?;
            merged = cols;
            rows.push(row);
        }
        let plan = Arc::try_unwrap(rs.plan.clone()).unwrap_or_else(|a| (*a).clone());
        if rows.len() == 1 {
            return Ok((super::optimize::project(plan, rows.pop().unwrap()), merged));
        }
        // Several rows: each of them for each source row.
        let types = rs.types();
        let w = types.len();
        let made = match parts {
            true => {
                let n = rows.first().map_or(0, Vec::len).min(target.len());
                let (exprs, cols) = self.rows_put_together(&rows, w, &target[..n], paths, t)?;
                merged = cols;
                Some(exprs)
            }
            false => None,
        };
        let ncols = rows.first().map_or(0, Vec::len);
        let outer = |e: Expr| {
            e.transform(&mut |x| {
                Ok(match x {
                    Expr::Col(i, t) => Expr::Outer(1, i, t),
                    x => x,
                })
            })
        };
        let rows = rows
            .into_iter()
            .map(|r| r.into_iter().map(outer).collect::<Result<Vec<_>>>())
            .collect::<Result<Vec<_>>>()?;
        let params = types
            .iter()
            .enumerate()
            .map(|(i, t)| Expr::Col(i, t.clone()))
            .collect();
        let join = Plan::Join {
            kind: JoinKind::Inner,
            left: Arc::new(plan),
            right: Arc::new(Plan::Values { rows, ncols, rti: Default::default() }),
            cond: None,
            hash: None,
            params,
            nleft: w,
            nright: ncols,
            meta: Default::default(),
        };
        let exprs = made.unwrap_or_else(|| (0..ncols).map(|j| Expr::Col(w + j, t.columns[merged[j]].ty.clone())).collect());
        Ok((super::optimize::project(join, exprs), merged))
    }

    /// CREATE RULE's checks of the rule's WHERE condition and actions on `table` for
    /// `event` (parse analysis, `transformRuleStmt`, and `DefineQueryRewrite`'s RETURNING
    /// checks). Returns each action's text as stored.
    pub(crate) fn check_rule(
        &mut self,
        table: &Arc<Table>,
        event: char,
        qual: Option<&Node>,
        actions: &[Node],
        instead: bool,
    ) -> Result<Vec<String>> {
        let dummy = RuleSource::none(table);
        let qual_sql = qual.map(ast::deparse_expr).transpose()?;
        if let Some(q) = qual {
            // OLD and NEW as the event has them, reachable unqualified too.
            let rels: Vec<ScopeRel> = self
                .rule_scope(&dummy, false)?
                .into_iter()
                .filter(|r| match event {
                    '3' => r.alias == "new",
                    '4' | '1' => r.alias == "old",
                    _ => true,
                })
                .collect();
            self.bind_over_rels(rels, q, None)?;
        }
        let (q_old, q_new) = match (&qual_sql, event) {
            (Some(q), _) => {
                let (o, nw) = old_new_refs(q);
                // Unqualified names in the condition are NEW's (INSERT) or OLD's (DELETE).
                let bare = refers_to(q, "\u{0}", table);
                (o || bare && event == '4', nw || bare && event == '3')
            }
            (None, _) => (false, false),
        };
        let mut have_returning = false;
        let mut out = Vec::new();
        for a in actions {
            let text = ast::deparse_stmt(a)?;
            if matches!(inner(a), Some(NodeEnum::NotifyStmt(_))) {
                if qual.is_some() {
                    return Err(Error::new(
                        code::INVALID_OBJECT_DEFINITION,
                        "rules with WHERE conditions can only have SELECT, INSERT, UPDATE, or DELETE actions",
                    ));
                }
                out.push(text);
                continue;
            }
            let (a_old, a_new) = old_new_refs(&text);
            let (has_old, has_new) = (a_old || q_old, a_new || q_new);
            let mut node = a.clone();
            expand_old_new_star(&mut node, table);
            let text = ast::deparse_stmt(&node)?;
            if let Some(v) = values_as_select(&node) {
                node = v;
            }
            let setop = !inject(&mut node, false);
            if setop && (qual.is_some() || has_old || has_new && event == '2') {
                return Err(Error::new(
                    code::FEATURE_NOT_SUPPORTED,
                    "conditional UNION/INTERSECT/EXCEPT statements are not implemented",
                ));
            }
            match event {
                '3' if has_old => {
                    return Err(Error::new(
                        code::INVALID_OBJECT_DEFINITION,
                        "ON INSERT rule cannot use OLD",
                    ));
                }
                '4' if has_new => {
                    return Err(Error::new(
                        code::INVALID_OBJECT_DEFINITION,
                        "ON DELETE rule cannot use NEW",
                    ));
                }
                _ => {}
            }
            if let Some(w) = with_clause(a) {
                let wsql = w
                    .ctes
                    .iter()
                    .filter_map(|c| match inner(c) {
                        Some(NodeEnum::CommonTableExpr(c)) => {
                            c.ctequery.as_deref().and_then(|q| ast::deparse_stmt(q).ok())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                let (o, nw) = old_new_refs(&wsql);
                if o {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot refer to OLD within WITH query",
                    ));
                }
                if nw {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot refer to NEW within WITH query",
                    ));
                }
            }
            // Bind it over OLD / NEW.
            let saved_src = self.rule_src.replace(dummy.clone());
            let saved_reach = self.leave_statement();
            // (Analysed, never planned: no call in it runs.)
            let saved_v = (std::mem::replace(&mut self.rule_validate, true), std::mem::replace(&mut self.unplanned, true));
            let mut lvl = Level::new();
            lvl.barrier = true;
            self.levels.push(lvl);
            let r = match inner(&node) {
                Some(NodeEnum::InsertStmt(s)) => self.bind_insert(s),
                Some(NodeEnum::UpdateStmt(s)) => self.bind_update(s),
                Some(NodeEnum::DeleteStmt(s)) => self.bind_delete(s),
                Some(NodeEnum::SelectStmt(s)) => self.bind_select_stmt(s),
                _ => Err(crate::error::unsupported("this rule action")),
            };
            self.levels.pop();
            (self.rule_validate, self.unplanned) = saved_v;
            self.back_in_statement(saved_reach);
            self.rule_src = saved_src;
            let (_, cols) = r?;
            // RETURNING: one list at most, in an unconditional INSTEAD rule, matching the
            // relation's columns.
            if has_returning(a) {
                if have_returning {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "cannot have multiple RETURNING lists in a rule",
                    ));
                }
                have_returning = true;
                if qual.is_some() {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "RETURNING lists are not supported in conditional rules",
                    ));
                }
                if !instead {
                    return Err(Error::new(
                        code::FEATURE_NOT_SUPPORTED,
                        "RETURNING lists are not supported in non-INSTEAD rules",
                    ));
                }
                // (As the relation was when the rule was made.)
                if !matches!(self.mode, Mode::Stored(_)) {
                    check_result_list(&cols, table)?;
                }
            }
            out.push(text);
        }
        Ok(out)
    }
}

/// What a statement needs of the relation it names, and where it names its columns.
type Needs = (RelPerm, Option<Vec<i32>>);

/// What a rewritten statement calls the relation it writes.
pub(super) const TARGET_NAME: &str = "\0target";
/// The location of a reference to the relation a rewritten statement writes. (Nothing parsed has one below -1.)
const TARGET: i32 = -3;
/// The location of a sub-select or relation that is a view's, `Binder::view_roles`' first; the others' follow it down.
const ROLES: i32 = -16;

/// A write that comes to a relation again, through its rules or the views over it (RewriteQuery).
pub(super) fn ring(name: &str) -> Error {
    Error::new(code::INVALID_OBJECT_DEFINITION, format!("infinite recursion detected in rules for relation \"{name}\""))
}

/// The relation view `oid` is a write to, if it is one of one relation alone.
fn written_under(b: &Binder, oid: u32) -> Option<u32> {
    let v = b.cat.views.get(&oid)?;
    let (query, mode) = v.query.look().ok()?.apart();
    let Some(NodeEnum::SelectStmt(q)) = &query.node else { return None };
    let Some(NodeEnum::RangeVar(rv)) = q.from_clause.first().and_then(inner) else { return None };
    let Mode::Stored(d) = &mode else { return None };
    let ask = super::decisions::Ask::Relation { schema: (!rv.schemaname.is_empty()).then(|| rv.schemaname.clone()), name: rv.relname.clone() };
    match d.answer(&ask).ok()? {
        super::decisions::Answer::Relation(oid, _) => Some(*oid),
        _ => None,
    }
}

/// Whether the relations under view `oid` come back to one of them.
pub(super) fn in_ring(b: &Binder, mut oid: u32) -> bool {
    let mut passed = Vec::new();
    loop {
        if passed.contains(&oid) {
            return true;
        }
        passed.push(oid);
        match written_under(b, oid) {
            Some(o) => oid = o,
            None => return false,
        }
    }
}

/// The location of a reference to the relation a rule's action writes that is none of its text's (`old.x` made of `x`).
const COPIED: i32 = -2;
/// The location of a reference that stands for a text of a view, `Binder::view_texts`' first; the others' follow it down.
const TEXTS: i32 = -(1 << 30);

/// A stored text that is a part of a rewritten statement: a view's, bound as that definition has it.
#[derive(Clone)]
pub(crate) enum ViewText {
    /// Its WHERE (`cond`) or a column it computes, about the relation under it.
    Part {
        node: Arc<Node>,
        cond: bool,
        /// What that is called in the statement: `TARGET_NAME`, or RETURNING's old or new.
        of: String,
        mode: Mode,
        /// That relation, as the view's query has it.
        over: ScopeRel,
        /// The columns of it that are read (0: its row).
        reads: BTreeSet<i16>,
        /// Where its columns are in the relation written now.
        at: Vec<Option<usize>>,
    },
    /// The default of its column `name`.
    Default { def: Def, ty: DataType, name: String },
    /// The default of a made base type, as its input takes it.
    Value { text: String, ty: DataType },
}

/// Which of `Binder::view_texts` a reference at `loc` stands for.
fn text_number(loc: i32) -> Option<usize> {
    usize::try_from(TEXTS.checked_sub(loc)?).ok()
}

fn text_node(k: usize) -> Node {
    let name = |s: &str| ast::mk(NodeEnum::String(pb::String { sval: s.to_string() }));
    ast::mk(NodeEnum::ColumnRef(pb::ColumnRef { fields: vec![name(TARGET_NAME), name("*TEXT*")], location: TEXTS - k as i32 }))
}

/// See `Binder::written_through`.
#[derive(Clone, Default)]
pub(crate) struct WrittenThrough {
    /// What the statement needs of the relation written now, as the view above it.
    pub needs: Option<RelPerm>,
    /// The WHERE of each security barrier view, as `checks`.
    pub barriers: Vec<Node>,
    /// Each view's name and WHERE, the outermost first, over the columns of the relation written now.
    checks: Vec<(String, Node)>,
    /// Their defaults for columns of the relation written now that an INSERT has nothing for.
    pub defaults: Vec<(String, Node)>,
    /// Which of an INSERT's targets are assigned first, by the columns of these views (rewriteTargetListIU at each).
    pub order: Vec<usize>,
    /// One of them has WITH CASCADED CHECK OPTION: the views under it are checked too.
    pub cascaded: bool,
}

impl WrittenThrough {
    pub fn checks(&self) -> Vec<(String, Node)> {
        self.checks.clone()
    }
}

/// The leftmost query of a set operation, whose columns are the whole's.
pub(super) fn first_arm(mut s: &pb::SelectStmt) -> &pb::SelectStmt {
    while let Some(l) = s.larg.as_deref() {
        s = l;
    }
    s
}

/// Whether a query's select list has a `*` (or it is a TABLE or VALUES one, below a set operation).
pub(super) fn has_star(s: &pb::SelectStmt) -> bool {
    let s = first_arm(s);
    !s.values_lists.is_empty()
        || s.target_list.iter().any(|t| {
            let Some(NodeEnum::ResTarget(rt)) = inner(t) else { return false };
            let fields = match rt.val.as_deref().and_then(inner) {
                Some(NodeEnum::ColumnRef(c)) => &c.fields,
                Some(NodeEnum::AIndirection(i)) => &i.indirection,
                _ => return false,
            };
            matches!(fields.last().and_then(inner), Some(NodeEnum::AStar(_)))
        })
}

/// Marks the references of `n` at `at` as the target's (`TARGET`): qualified by its name, unless by another
/// (`old.x`; `of`: the names that are the target's).
fn mark_target(n: &mut Node, at: &[i32], of: &dyn Fn(&str) -> bool) -> Result<()> {
    if at.contains(&-1) {
        return Err(crate::error::unsupported("a reference the engine made, in a write to a relation with rules,"));
    }
    let name = |s: &str| ast::mk(NodeEnum::String(pb::String { sval: s.to_string() }));
    ast::each_column_ref(n, &mut |c| {
        let last = c.fields.last().cloned();
        let star = matches!(last.as_ref().and_then(inner), Some(NodeEnum::AStar(_)));
        if !at.contains(&c.location) || star && c.fields.len() == 1 {
            return;
        }
        c.location = TARGET;
        let col = last.as_ref().and_then(ast::sval).map(str::to_string);
        let quals = c.fields.len() - 1;
        if let (true, Some(col), Some(l)) = (quals > 0 || col.is_some(), col, c.fields.last_mut()) {
            *l = name(&col);
        } else if quals == 0 {
            // (Its row: `t`, or `old`.)
            if ast::sval(&c.fields[0]).is_some_and(of) {
                c.fields[0] = name(TARGET_NAME);
            }
            return;
        }
        if quals != 1 || ast::sval(&c.fields[0]).is_some_and(of) {
            c.fields.splice(..quals, [name(TARGET_NAME)]);
        }
    })
}

impl Binder<'_, '_> {
    /// The role a view's text in a rewritten statement is bound as, if it is one at `loc`.
    pub(super) fn marked_role(&self, loc: i32) -> Option<Option<u32>> {
        self.view_roles.get(usize::try_from(ROLES.checked_sub(loc)?).ok()?).map(|r| r.0)
    }

    /// Whether the relation at `loc` is named by the rewriter, by its whole name: a definition's names say nothing of it.
    pub(super) fn marked_whole(&self, loc: i32) -> bool {
        let k = ROLES.checked_sub(loc).and_then(|k| usize::try_from(k).ok());
        k.and_then(|k| self.view_roles.get(k)).is_some_and(|r| r.1)
    }

    /// The reference that stands for `text` in a rewritten statement.
    fn mark_text(&mut self, text: ViewText) -> Node {
        self.view_texts.push(text);
        text_node(self.view_texts.len() - 1)
    }

    /// What the reference at `loc` stands for, if it is a text of a view, bound as the view has it.
    pub(super) fn bind_view_text(&mut self, loc: i32) -> Result<Option<Expr>> {
        let Some(text) = text_number(loc).and_then(|k| self.view_texts.get(k)).cloned() else { return Ok(None) };
        match text {
            ViewText::Default { def, ty, name } => self.bind_def_at(Place::Default(&ty, &name), &def),
            ViewText::Value { text, ty } => crate::types::text::parse_value(&text, &ty, self.ctx.fmt()).map(|v| Expr::Const(v, ty)),
            ViewText::Part { node, cond, of, mode, mut over, reads, at } => {
                // (A column may be read further in.)
                let is = |r: &&ScopeRel| r.alias == of && (r.qualified_only || of == TARGET_NAME);
                let found = (0..self.levels.len()).rev().find_map(|l| Some((l, self.levels[l].scope.rels.iter().find(is)?.clone())));
                let (lvl, target) = found.ok_or_else(|| crate::error::internal("a part of a view without its relation"))?;
                for (i, c) in over.cols.iter_mut().enumerate() {
                    let read = reads.contains(&0) || reads.contains(&(i as i16 + 1));
                    let to = at.get(i).copied().flatten().filter(|_| read).and_then(|i| target.cols.iter().find(|c| !c.merged && c.attnum == i as i16 + 1));
                    if let Some(to) = to {
                        c.expr = self.lift(lvl, to.expr.clone());
                    }
                }
                let own = |r: &ScopeRel| r.table.as_ref().map(|t| t.oid).or(r.rel);
                if own(&over) == own(&target) && lvl + 1 == self.levels.len() {
                    over.sys_col = target.sys_col;
                }
                over.target = true;
                self.with_mode(mode, |b| {
                    b.apart(Scope { rels: vec![over] }, |b| {
                        if !cond {
                            return b.bind_expr(&node);
                        }
                        let e = b.in_clause(Clause::Where, |b| b.bind_expr(&node))?;
                        b.coerce_bool(e, "WHERE")
                    })
                })
                .0
            }
        }
        .map(Some)
    }

    /// `conflict_ruled` of the relation in the end under view `oid`, for `n`, an INSERT that no rule of those between
    /// takes: whether it has an ON CONFLICT that the rules there don't allow.
    fn conflict_ruled_below(&mut self, n: &Node, mut oid: u32) -> Result<bool> {
        if !matches!(inner(n), Some(NodeEnum::InsertStmt(s)) if s.on_conflict_clause.is_some()) {
            return Ok(false);
        }
        let mut passed = Vec::new();
        while let Some(v) = self.cat.views.get(&oid).cloned() {
            if v.materialized || self.view_has_instead_trigger(oid, '3') || passed.contains(&oid) {
                return Ok(false);
            }
            passed.push(oid);
            let Ok(vb) = self.view_update_layer(&v, false, false, true)? else { return Ok(false) };
            oid = vb.base.oid;
        }
        // (matchLocks' hasUpdate: one that is disabled, too. An INSERT rule that fires would have taken it.)
        Ok(self.cat.rules.values().any(|r| r.table == oid && r.event == '2'))
    }

    /// `f` binding a view's text, with the rights of `role`: nothing of the statement around it is in its reach but
    /// the relation written.
    pub(super) fn as_view_text<R>(&mut self, role: Option<u32>, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved_as = std::mem::replace(&mut self.check_as, role);
        let reach = self.leave_statement();
        let named = |l: &mut Level| (std::mem::take(&mut l.pl_vars), l.var_conflict.take(), l.fn_args.take());
        let vars: Vec<_> = self.levels.iter_mut().map(named).collect();
        let r = f(self);
        for (l, v) in self.levels.iter_mut().zip(vars) {
            (l.pl_vars, l.var_conflict, l.fn_args) = v;
        }
        self.back_in_statement(reach);
        self.check_as = saved_as;
        r
    }

    /// What statement `n`, as written, needs, noted; of the relation it names, `oid`, apart, and where it names its
    /// columns.
    fn statement_needs(&mut self, n: &Node, oid: u32) -> Result<Needs> {
        // (ON CONFLICT asks for the relation's indexes: through the views, their rules aside.)
        let conflict = matches!(inner(n), Some(NodeEnum::InsertStmt(s)) if s.on_conflict_clause.is_some());
        let outer = std::mem::take(&mut self.perms);
        let saved = (
            std::mem::replace(&mut self.rule_target, (!conflict).then_some(oid)),
            self.refs.take(),
            self.target_refs.replace(Vec::new()),
            std::mem::replace(&mut self.unplanned, true),
            self.planned_in_analysis,
            self.hidden_rtes,
        );
        let r = self.unrecorded(|b| match inner(n) {
            Some(NodeEnum::InsertStmt(s)) => b.bind_insert(s),
            Some(NodeEnum::UpdateStmt(s)) => b.bind_update(s),
            Some(NodeEnum::DeleteStmt(s)) => b.bind_delete(s),
            _ => Err(crate::error::internal("not a rule event")),
        });
        (self.rule_target, self.refs, self.target_refs, self.unplanned, self.planned_in_analysis, self.hidden_rtes) = saved;
        let got = std::mem::replace(&mut self.perms, outer);
        r?;
        let (mut reads, at) = std::mem::take(&mut self.own_target);
        reads |= matches!(inner(n), Some(NodeEnum::InsertStmt(s)) if s.on_conflict_clause.as_ref().is_some_and(|c| c.infer.is_some()));
        let as_user = self.check_as;
        let mut p = got.rels.iter().find(|p| p.oid == oid && p.as_user == as_user).cloned().unwrap_or_default();
        p.privs = p.privs & !acl::SELECT | if reads { acl::SELECT } else { 0 };
        self.perms.add(&got);
        Ok((p, Some(at)))
    }

    /// `f`, which binds the statement over the relation it writes. `noted`: what it needs of that is noted already
    /// (`statement_needs`, `through_view`), and what it is called to do with it here is not the statement's.
    fn over_target<R>(&mut self, noted: bool, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let saved = (std::mem::replace(&mut self.target_noted, noted), self.target_read, self.target_refs.take());
        let r = f(self);
        (self.target_noted, self.target_read, self.target_refs) = saved;
        self.perms.rels.retain(|p| p.as_user != Some(ASIDE));
        r
    }

    /// The statement on the relation under view `oid`, with the rules it has (None: it, and all under it, have none).
    fn rewritten_below(&mut self, n: &Node, tg: &Target, oid: u32, own: Option<Needs>, src: QSrc) -> Option<Result<Vec<Piece>>> {
        // (RewriteQuery's rewrite_events: the statement on the relation under a view is one of the view's.)
        if self.rule_events.contains(&(oid, tg.event)) {
            return Some(Err(ring(&tg.rv.relname)));
        }
        let (n2, through) = self.through_view(n, tg, oid, own).transpose()?.map_or_else(|e| (Err(e), None), |(n, t)| (Ok(n), Some(t)));
        let n2 = match n2 {
            Ok(n2) => n2,
            Err(e) => return Some(Err(e)),
        };
        let saved = std::mem::replace(&mut self.written_through, through.unwrap_or_default());
        self.rule_events.push((oid, tg.event));
        let r = crate::stack::guard(|| self.rewrite(&n2, src));
        self.rule_events.pop();
        self.written_through = saved;
        r.transpose()
    }

    /// The mark of what is bound with the rights of `role` (`marked_role`). `whole`: `marked_whole`.
    fn mark_role(&mut self, role: Option<u32>, whole: bool) -> i32 {
        self.view_roles.push((role, whole));
        ROLES - (self.view_roles.len() as i32 - 1)
    }

    /// `cond`, a view's WHERE rewritten to be about the relation written, over that, `rel`. (What it reads of
    /// anything else it reads as the view; its functions are the statement's to call.)
    pub(super) fn view_condition(&mut self, mut rel: ScopeRel, cond: &Node) -> Result<Expr> {
        rel.alias = TARGET_NAME.into();
        rel.lateral = 0;
        // (Its columns are the view's to read: noted aside.)
        rel.target = true;
        self.apart(Scope { rels: vec![rel] }, |b| {
            let e = b.in_clause(Clause::Where, |b| b.bind_expr(cond))?;
            b.coerce_bool(e, "WHERE")
        })
    }

    /// The conditions of the security barrier views the statement was rewritten through, the innermost's first.
    pub(super) fn view_barriers(&mut self, rel: &ScopeRel) -> Result<Vec<Expr>> {
        let conds = self.written_through.barriers.clone();
        conds.iter().rev().map(|c| self.view_condition(rel.clone(), c)).collect()
    }

    /// `RuleSource::rels` as the names of the rule being bound reach them.
    pub(crate) fn rule_scope(&mut self, rs: &RuleSource, qualified_only: bool) -> Result<Vec<ScopeRel>> {
        let mut rels = rs.rels(qualified_only);
        for r in &mut rels {
            self.own_columns(&rs.table, r)?;
        }
        Ok(rels)
    }

    /// Bind a stored rule's condition and actions (for what they refer to).
    pub(crate) fn rule_refs(&mut self, r: &Rule) -> Result<()> {
        let table = match (self.cat.tables.get(&r.table), self.cat.views.get(&r.table)) {
            (Some(t), _) => t.clone(),
            (None, Some(v)) => v.as_table(),
            _ => return Ok(()),
        };
        if let Some(q) = &r.qual {
            let (n, mode) = q.look_expr()?.apart();
            self.with_mode(mode, |b| b.check_rule(&table, r.event, Some(&*n), &[], r.instead)).0?;
        }
        for a in &r.actions {
            let (n, mode) = a.look()?.apart();
            self.with_mode(mode, |b| b.check_rule(&table, r.event, None, std::slice::from_ref(&*n), r.instead)).0?;
        }
        Ok(())
    }

    /// Bind a rule's condition or action (`qual`, `action`: one of them) as a statement it fires for
    /// does, over no rows: what that asks, its definition's table must know.
    pub(crate) fn fire_rule(&mut self, table: &Arc<Table>, event: char, qual: Option<&Node>, action: Option<&Node>) -> Result<()> {
        let source = RuleSource::none(table);
        if let Some(q) = qual {
            self.rule_qual_rows(source.clone(), q, None)?;
        }
        let Some(action) = action else { return Ok(()) };
        // (Without its RETURNING, with it, and with it over the action's own OLD and NEW rows.)
        for returning in 0..3 {
            let mut node = action.clone();
            expand_old_new_star(&mut node, table);
            match returning {
                0 => strip_returning(&mut node),
                _ if !has_returning(&node) => break,
                1 => {}
                _ => drop(self.returning_with_old_new(&mut node)?),
            }
            if let Some(v) = values_as_select(&node) {
                node = v;
            }
            inject(&mut node, event != '3');
            let owner = self.check_as.unwrap_or_else(|| self.ctx.current_user());
            self.bind_rule_action(&node, source.clone(), owner, QSrc::Also)?;
        }
        Ok(())
    }
}

/// `f` of the first of the `n` FROM items `plan` joins one after another; where the joins aren't there as they
/// were bound, of them all.
fn at_first(plan: Plan, n: usize, f: &mut dyn FnMut(Plan) -> Plan) -> Plan {
    let mut p = &plan;
    for _ in 1..n {
        match p {
            Plan::Join { left, .. } => p = left,
            _ => return f(plan),
        }
    }
    fn go(plan: Plan, n: usize, f: &mut dyn FnMut(Plan) -> Plan) -> Plan {
        match plan {
            Plan::Join { kind, left, right, cond, hash, params, nleft, nright, meta } if n > 1 => {
                let l = Arc::try_unwrap(left).unwrap_or_else(|a| (*a).clone());
                Plan::Join { kind, left: Arc::new(go(l, n - 1, f)), right, cond, hash, params, nleft, nright, meta }
            }
            p => f(p),
        }
    }
    go(plan, n, f)
}

/// Apply `f` to the fields of every column reference in `n`.
fn map_colrefs(n: &mut Node, f: &dyn Fn(&mut Vec<Node>)) -> Result<()> {
    ast::each_column_ref(n, &mut |c| f(&mut c.fields))
}

/// A statement's WITH clause.
fn with_clause(n: &Node) -> Option<&pb::WithClause> {
    match inner(n)? {
        NodeEnum::InsertStmt(s) => s.with_clause.as_ref(),
        NodeEnum::UpdateStmt(s) => s.with_clause.as_ref(),
        NodeEnum::DeleteStmt(s) => s.with_clause.as_ref(),
        NodeEnum::SelectStmt(s) => s.with_clause.as_ref(),
        _ => None,
    }
}

/// `checkRuleResultList` for a RETURNING list.
fn check_result_list(cols: &[OutCol], t: &Table) -> Result<()> {
    let bad = |m: String| Error::new(code::INVALID_OBJECT_DEFINITION, m);
    for (i, oc) in cols.iter().enumerate() {
        let Some(c) = t.columns.get(i) else {
            return Err(bad("RETURNING list has too many entries".into()));
        };
        if c.dropped {
            return Err(bad(
                "cannot create a RETURNING list for a relation containing dropped columns".into(),
            ));
        }
        if oc.ty.oid() != c.ty.oid() {
            return Err(bad(format!(
                "RETURNING list's entry {} has different type from column \"{}\"",
                i + 1,
                c.name
            ))
            .detail(format!(
                "RETURNING list entry has type {}, but column has type {}.",
                oc.ty.display(),
                c.ty.display()
            )));
        }
    }
    if cols.len() != t.columns.len() {
        return Err(bad("RETURNING list has too few entries".into()));
    }
    Ok(())
}

/// A scope entry `name` whose columns (those of `t`) are the given expressions.
fn expr_rel(name: &str, t: &Arc<Table>, exprs: Vec<Expr>) -> ScopeRel {
    let mut r = table_rel(t, name, None);
    for (c, e) in r.cols.iter_mut().zip(exprs) {
        c.expr = e;
    }
    r.table = None;
    r.rel = Some(t.oid);
    r
}

/// An INSERT's NEW rows from its bound plan: one value per table column (the value given,
/// else the column's default, else NULL).
/// (And whether they are a list of their own over the statement's source.)
fn new_rows(plan: Plan, t: &Arc<Table>) -> Result<(Plan, bool)> {
    match plan {
        Plan::With { ctes, body, names } => {
            let body = Arc::try_unwrap(body).unwrap_or_else(|a| (*a).clone());
            let (body, own) = new_rows(body, t)?;
            Ok((Plan::With { ctes, body: Arc::new(body), names }, own))
        }
        Plan::Insert(ip) => {
            let exprs: Vec<Expr> = t
                .columns
                .iter()
                .enumerate()
                .map(|(i, c)| match ip.target.iter().position(|x| *x == i) {
                    Some(p) => Expr::Col(p, c.ty.clone()),
                    None => ip
                        .rules
                        .defaults
                        .get(i)
                        .cloned()
                        .flatten()
                        .unwrap_or_else(|| Expr::null(c.ty.clone())),
                })
                .collect();
            let source = Arc::try_unwrap(ip.source).unwrap_or_else(|a| (*a).clone());
            // (`project` leaves a list out that is the source's.)
            let own = super::optimize::width(&source) != exprs.len() || !exprs.iter().enumerate().all(|(i, e)| matches!(e, Expr::Col(j, _) if i == *j));
            Ok((super::optimize::project(source, exprs), own))
        }
        _ => Err(crate::error::internal("INSERT rule rows")),
    }
}

/// The columns a SET list gives a sub-select's together.
fn assigned_together(list: &[Node]) -> Vec<String> {
    list.iter()
        .filter_map(|t| match inner(t) {
            Some(NodeEnum::ResTarget(rt)) => match rt.val.as_deref().and_then(inner) {
                Some(NodeEnum::MultiAssignRef(m)) if matches!(m.source.as_deref().and_then(inner), Some(NodeEnum::SubLink(_))) => Some(rt.name.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Errors from statements the rule system made point nowhere in the query text.
fn strip_position(mut e: Error) -> Error {
    e.position = None;
    e
}
