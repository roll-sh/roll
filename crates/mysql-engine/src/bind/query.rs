//! Queries: FROM, grouping, the select list, ORDER BY, set operations, WITH.

use super::*;
use crate::planner::{self, From, Item, Tree};
use crate::plan::{Join, Plain, Limit, Lock, Node, Op, Order, Origin, Output, SetOp, Wait};
use super::parts::{put_part, put_parts};
use super::depends::Rules;
use crate::{digits, plan, typing, walk};
use mysql_parser::ast::{JoinKind, JoinOn, Literal, QueryBody, SelectItem, TableRefKind};
use mysql_types::Coercibility;
use mysql_types::agg::Kinds;
use mysql_types::compare::mix;
use mysql_types::{Kind, Value};
use std::borrow::Cow;
use std::ops::Range;

/// Its names are the same in any case.
const INFORMATION: &str = "information_schema";

/// A query, and those that can be in one another in it: subqueries, derived and common tables, views. As in MySQL.
pub(super) const LEVELS: usize = 1 + 63;

pub(super) fn too_deep() -> Fail {
    Error::new(1473, "Too high level of nesting for select").into()
}

/// The highest expression of a derived table that is taken into the query around it.
const MERGED: usize = 24;
/// The nodes of the largest expression of a derived table that is taken in, and of all of its; a view's as far as they
/// come from other views. Where each level names the one below twice they double: beyond this it stays a table,
/// whose columns are slots.
pub(super) const LARGEST: usize = 4_000;
pub(super) const LARGE: usize = 8 * LARGEST;

impl Binder<'_> {
    /// A statement's own query. [`Fail::Missing`] when relations are to be loaded first.
    pub fn query(&mut self, q: &ast::Query) -> Bound<Query> {
        let counting = match first(&q.body) {
            Some((s, true)) if s.options.calc_found_rows => return Err(Error::unsupported("SQL_CALC_FOUND_ROWS in parentheses with a LIMIT of their own").into()),
            Some((s, _)) if s.options.calc_found_rows => Some(s.span),
            _ => None,
        };
        self.hands_out = self.settings.said && q.into.is_none() && matches!(&q.body, QueryBody::Select(s) if !s.options.distinct);
        let out = match counting {
            None => self.nested(q).map(|(q, _)| q),
            // All its rows are asked for.
            Some(at) => {
                self.first = Some(Resolved::key(at));
                self.blocks.push(Block::default());
                let limit = q.limit.as_ref().map(|l| self.limit(l)).transpose();
                self.blocks.pop();
                let window = match limit? {
                    None => (0, u64::MAX),
                    Some(l) => (l.offset.as_ref().map_or(Ok(0), number)?, number(&l.count)?),
                };
                self.nested(&ast::Query { limit: None, ..q.clone() }).map(|(q, _)| Query { counts: Some(window), ..q })
            }
        };
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => out,
            names => Err(Fail::Missing(names)),
        }
    }

    /// A query in the blocks there are now, and which of them it reads.
    pub(super) fn nested(&mut self, q: &ast::Query) -> Bound<(Query, BTreeSet<usize>)> {
        if self.level >= LEVELS {
            return Err(too_deep());
        }
        self.level += 1;
        if q.with.is_some() {
            self.exists = Stands::Within;
        }
        let ctes = self.ctes.len();
        let around = (std::mem::take(&mut self.changing), std::mem::take(&mut self.optional_side), std::mem::take(&mut self.valued));
        let out = walk::deeper(|| self.with(q));
        (self.changing, self.optional_side, self.valued) = around;
        self.ctes.truncate(ctes);
        self.level -= 1;
        match out {
            Ok((q, _)) if q.depth > crate::plan::DEEPEST => Err(too_deep()),
            out => out,
        }
    }

    fn with(&mut self, q: &ast::Query) -> Bound<(Query, BTreeSet<usize>)> {
        if let Some(w) = &q.with {
            let (into, which, hands_out) = (std::mem::take(&mut self.goes_into), std::mem::take(&mut self.which), std::mem::take(&mut self.hands_out));
            self.common(w, Some(q))?;
            (self.goes_into, self.which, self.hands_out) = (into, which, hands_out);
        }
        self.body(&q.body, &q.order_by, q.limit.as_ref(), &q.locking)
    }

    /// WITH's tables, in sight until `ctes` is cut to what it was.
    /// `of`: the query they stand before, if it is one.
    pub(super) fn common(&mut self, w: &ast::With, of: Option<&ast::Query>) -> Bound<()> {
        self.apart += 1;
        let out = self.common_tables(w, of);
        self.apart -= 1;
        out
    }

    fn common_tables(&mut self, w: &ast::With, of: Option<&ast::Query>) -> Bound<()> {
        for t in &w.tables {
            if w.tables.iter().filter(|o| same_name(&o.name.name, &t.name.name)).count() > 1 {
                return Err(Error::new(1066, format!("Not unique table/alias: '{}'", t.name.name)).into());
            }
            let before = (self.varying, self.varying_ctes);
            let query = match w.recursive.then(|| self.recursive(t)).transpose()?.flatten() {
                Some(found) => found,
                None => self.nested(&t.query)?,
            };
            // It is bound out here and run in there, where the rows around it are others.
            if !query.1.is_empty() {
                return Err(Error::unsupported("a common table expression that reads an outer query").into());
            }
            let query = Query { free: self.assigns || (self.varying, self.varying_ctes) == before, ..renamed(query.0, &t.columns)? };
            // Read twice it is made once, and has no reader's condition in it.
            let twice = query.apart && query.columns.iter().any(|c| c.ty.kind == Kind::Decimal) && of.is_some_and(|q| walk::named(q, &t.name.name) > 1);
            let query = Query { takes: query.takes && !twice, ..query };
            self.ctes.push(Cte { name: t.name.name.clone(), what: CteIs::Query(Arc::new(query)) });
        }
        Ok(())
    }

    fn body(&mut self, body: &QueryBody, order: &[ast::OrderItem], limit: Option<&ast::Limit>, locking: &[ast::Locking]) -> Bound<(Query, BTreeSet<usize>)> {
        walk::deeper(|| self.body_here(body, order, limit, locking))
    }

    fn body_here(&mut self, body: &QueryBody, order: &[ast::OrderItem], limit: Option<&ast::Limit>, locking: &[ast::Locking]) -> Bound<(Query, BTreeSet<usize>)> {
        match body {
            QueryBody::Select(s) => self.select(s, order, limit, locking),
            // `(SELECT … LIMIT 1) LIMIT 2`: each has its own.
            QueryBody::Nested(q) => {
                // (Parentheses alone are no level.)
                self.level -= 1;
                let inner = self.nested(q);
                self.level += 1;
                let (inner, reads) = inner?;
                self.ordered(inner, reads, order, limit)
            }
            QueryBody::Table(name) => {
                let span = name.name.span;
                let table = ast::NamedTable { name: name.clone(), partitions: vec![], alias: None, index_hints: vec![] };
                let all = ast::Select {
                    hints: vec![],
                    options: Default::default(),
                    items: vec![SelectItem::Wildcard { schema: None, table: None, span }],
                    from: vec![ast::TableRef { kind: TableRefKind::Table(table), span }],
                    filter: None,
                    group_by: vec![],
                    rollup: false,
                    having: None,
                    windows: vec![],
                    span,
                };
                self.select(&all, order, limit, locking)
            }
            QueryBody::Values(rows) => {
                self.which = false;
                let (query, reads) = self.values(rows)?;
                self.ordered(query, reads, order, limit)
            }
            QueryBody::SetOperation(s) => {
                let mut reads = BTreeSet::new();
                let mut arms = Vec::with_capacity(s.rest.len() + 1);
                // (EXCEPT ALL and INTERSECT ALL count how often a value comes.)
                let which = self.which && s.rest.iter().all(|a| a.op == ast::SetOp::Union);
                let into = std::mem::take(&mut self.goes_into);
                for body in std::iter::once(&s.first).chain(s.rest.iter().map(|a| &a.body)) {
                    (self.goes_into, self.which) = (into.clone(), which);
                    let (q, r) = self.body(body, &[], None, &[])?;
                    reads.extend(r);
                    arms.push(q);
                }
                (self.goes_into, self.which) = (GoesInto::default(), false);
                let mixed = arms.iter().any(|a| a.mixed) || is_mixed(&arms);
                let columns = one_shape(&mut arms, self.types)?;
                let mut arms = arms.into_iter().map(Arc::new);
                let first = arms.next().unwrap();
                let rest = s.rest.iter().zip(arms).map(|(a, q)| {
                    let op = match a.op {
                        ast::SetOp::Union => SetOp::Union,
                        ast::SetOp::Except => SetOp::Except,
                        ast::SetOp::Intersect => SetOp::Intersect,
                    };
                    (op, a.all, q)
                }).collect::<Vec<_>>();
                let rows = first.root.rows + rest.iter().map(|(_, _, q)| q.root.rows).sum::<f64>();
                let root = Node { op: Op::Set { first, rest }, rows, cost: rows };
                self.ordered(Query { mixed, ..Query::new(root, 0, columns, Arc::from([])) }, reads, order, limit)
            }
        }
    }

    /// ORDER BY and LIMIT after a set operation, VALUES or a query in parentheses: names are the
    /// columns it answers.
    fn ordered(&mut self, mut q: Query, reads: BTreeSet<usize>, order: &[ast::OrderItem], limit: Option<&ast::Limit>) -> Bound<(Query, BTreeSet<usize>)> {
        if order.is_empty() && limit.is_none() {
            return Ok((q, reads));
        }
        // What the query was becomes the input of a block of its own.
        let width = q.columns.len();
        let columns = q.columns.clone();
        let inner_reads = !matches!(q.root.op, Op::Set { .. });
        let mut b = Block { width, ..Block::default() };
        b.tables.push(Table { of: None, asks: None, asks_by: None, schema: None, alias: String::new(), columns: Columns::new(columns.iter().map(Column::of).collect(), Default::default()), joined: BTreeSet::new(), first_slot: 0, optional: false, hidden: false, merged: None });
        self.blocks.push(b);
        let bound = (|| -> Bound<_> {
            let mut by = Vec::new();
            for o in order {
                let expr = match position(&o.expr, width, "order clause")? {
                    Some(n) => slot(n, &columns[n]),
                    None => self.during("order clause", Phase::Input, |s| s.expr(&o.expr))?,
                };
                by.push(Order { expr, desc: o.desc });
            }
            Ok((by, limit.map(|l| self.limit(l)).transpose()?))
        })();
        let b = self.blocks.pop().unwrap();
        let (by, limit) = bound?;
        if inner_reads {
            let mixed = q.mixed;
            // Its expressions number their own subqueries: it stays a query of its own.
            let rows = q.root.rows;
            let op = Op::Set { first: Arc::new(q), rest: vec![] };
            q = Query { mixed, ..Query::new(Node { op, rows, cost: rows }, 0, columns, Arc::from([])) };
        }
        q.subqueries = b.subqueries.into();
        q.root = planner::sort_and_limit(q.root, by, limit);
        q.measure();
        let mut reads = reads;
        reads.extend(b.reads);
        Ok((q, reads))
    }

    fn values(&mut self, rows: &[Vec<ast::Expr>]) -> Bound<(Query, BTreeSet<usize>)> {
        let width = rows[0].len();
        let mut arms = Vec::with_capacity(rows.len());
        let mut reads = BTreeSet::new();
        for row in rows {
            if row.len() != width {
                return Err(Error::new(1136, "Column count doesn't match value count at row 1").into());
            }
            self.blocks.push(Block { clause: "field list", ..Block::default() });
            let exprs = self.exprs(row);
            let b = self.blocks.pop().unwrap();
            let exprs = exprs?;
            let columns = exprs.iter().enumerate().map(|(i, e)| Output::plain(format!("column_{i}"), e)).collect();
            reads.extend(b.reads);
            let one = Node { op: Op::One, rows: 1.0, cost: 0.0 };
            arms.push(Query::new(planner::project(one, exprs), 0, columns, b.subqueries.into()));
        }
        let columns = one_shape(&mut arms, self.types)?;
        let mut arms = arms.into_iter().map(Arc::new);
        let first = arms.next().unwrap();
        let rest: Vec<_> = arms.map(|q| (SetOp::Union, true, q)).collect();
        let n = (rest.len() + 1) as f64;
        Ok((Query { takes: false, ..Query::new(Node { op: Op::Set { first, rest }, rows: n, cost: n }, 0, columns, Arc::from([])) }, reads))
    }

    fn select(&mut self, s: &ast::Select, order: &[ast::OrderItem], limit: Option<&ast::Limit>, locking: &[ast::Locking]) -> Bound<(Query, BTreeSet<usize>)> {
        let depth = self.blocks.len();
        self.blocks.push(Block { select: true, ..Block::default() });
        let at = Resolved::key(s.span);
        let (into, which) = (self.goes_into.clone(), self.which);
        let mut out = self.select_in(s, order, limit, locking, self.grouped.contains(&at));
        let mut b = self.blocks.pop().unwrap();
        if self.regroup.take_if(|at| *at == depth).is_some() {
            self.grouped.insert(at);
            self.blocks.push(Block { select: true, ..Block::default() });
            (self.goes_into, self.which) = (into, which);
            out = self.select_in(s, order, limit, locking, true);
            b = self.blocks.pop().unwrap();
        }
        out.map(|(mut root, columns, plain)| {
            // (Most statements give no variable a value, and stay as they are.)
            if self.assigns {
                root.row_by_row(&|name| self.given_vars.contains_key(name));
            }
            let q = Query { plain, indexed: b.indexed, apart: b.apart, by_key: b.by_key, settled: b.settled, gathers: b.gathers, otherwise: b.otherwise, rules: b.rules, ..Query::new(root, b.width, columns, b.subqueries.into()) };
            if !self.assigns {
                return (q, b.reads);
            }
            (q.evaluated_last(), b.reads)
        })
    }

    fn select_in(&mut self, s: &ast::Select, order: &[ast::OrderItem], limit: Option<&ast::Limit>, locking: &[ast::Locking], grouped: bool) -> Bound<(Node, Vec<Output>, Option<Arc<Plain>>)> {
        let varying = self.varying;
        let goes_into = std::mem::take(&mut self.goes_into);
        let (exists, unwritten, which) = (std::mem::take(&mut self.exists), std::mem::take(&mut self.unwritten), std::mem::take(&mut self.which));
        self.block().unmerged = s.hints.iter().filter_map(|h| match h {
            ast::Hint::Other { name, args } if name == "NO_MERGE" => Some(args.clone()),
            _ => None,
        }).collect();
        if s.options.calc_found_rows && self.first != Some(Resolved::key(s.span)) {
            return Err(Error::new(1234, "Incorrect usage/placement of 'SQL_CALC_FOUND_ROWS'").into());
        }
        if let Some((code, message)) = crate::old::in_select(s) {
            self.note(s.span, code, message);
        }
        let hands_out = std::mem::take(&mut self.hands_out);
        let mut from = From::default();
        let star = self.tables_of(&s.from, &mut from)?;
        from.filter.append(&mut self.block().filter);
        self.lock_items(locking, &mut from.items)?;

        // (MySQL binds the select list before WHERE.)
        let given = self.given_vars.clone();
        if s.filter.is_some() && self.opened {
            let mut listed = |e: &ast::Expr| {
                if let ast::ExprKind::AssignUserVar { name, .. } = &e.kind {
                    self.given_vars.entry(name.name.to_lowercase()).or_insert(self.types.env.collation);
                }
                false
            };
            for i in &s.items {
                if let SelectItem::Expr { expr, .. } = i {
                    walk::any(expr, &mut listed);
                }
            }
        }
        if let Some(f) = &s.filter {
            let e = self.during("where clause", Phase::Input, |b| {
                b.stands = Stands::Itself;
                b.truth(f)
            })?;
            self.types.constants_hold(&e)?;
            conjuncts(e, &mut from.filter);
        }

        let items = match self.given {
            Some(list) if s.items.is_empty() => list.iter().map(|e| ListItem { name: String::new(), ast: Cow::Borrowed(e), aliased: false }).collect(),
            _ => self.items(&s.items, &star)?,
        };
        if items.len() > MOST_COLUMNS {
            return Err(Error::new(1117, "Too many columns").into());
        }
        // What the items are called and what they were, for whoever may ask: a long list isn't kept for nobody.
        let once_more = !s.group_by.is_empty() || s.having.is_some() || !order.is_empty();
        if once_more {
            self.block().aliases = items.iter().map(|i| (i.name.clone(), i.ast.clone().into_owned())).collect();
        }

        let given = std::mem::replace(&mut self.given_vars, given);
        self.block().window_names = s.windows.clone();
        let groups = grouped || !s.group_by.is_empty()
            || items.iter().any(|i| self.groups(&i.ast))
            || s.having.as_ref().is_some_and(|h| self.groups(h))
            || order.iter().any(|o| self.groups(&o.expr));
        for g in &s.group_by {
            let e = match position(g, items.len(), "group statement")? {
                Some(n) if self.groups(&items[n].ast) => return Err(cant_group(&items[n].name).into()),
                Some(n) => items[n].ast.clone().into_owned(),
                None => self.group_name(g, &items)?,
            };
            let key = self.during("group statement", Phase::Input, |b| b.expr(&e))?;
            let keys = &mut self.block().keys;
            let n = keys.iter().position(|k| *k == key).filter(|_| !s.rollup).unwrap_or(keys.len());
            if n == keys.len() {
                keys.push(key);
            }
            if !walk::is_plain(&e) && !crate::bounds::doubles() {
                self.block().item_keys.push(((e.span.start, e.span.end), n));
            }
        }
        // Groups that nothing is asked of say nothing of which values there are: all rows are looked at, as the server has it.
        let over = |e: &ast::Expr| matches!(&e.kind, ast::ExprKind::Window(_)) || matches!(&e.kind, ast::ExprKind::Aggregate(a) if a.over.is_some());
        let asked = |b: &Self, e: &ast::Expr| b.groups(e) || walk::any(e, &mut |e| over(e));
        let unasked = which && groups && !grouped && !s.rollup && s.having.is_none();
        let groups = if unasked && !items.iter().map(|i| &*i.ast).chain(order.iter().map(|o| &o.expr)).any(|e| asked(self, e)) {
            let b = self.block();
            (b.keys, b.item_keys) = (vec![], vec![]);
            false
        } else {
            groups
        };
        self.block().rollup = s.rollup;
        // Whoever names this query in FROM wants to know as well. (A total's row has NULL in the place of keys: they decide nothing.)
        let named = self.apart > 0 || self.views > 0;
        let mut rules = None;
        if self.settings.only_full_group_by && !s.rollup && (groups || named) {
            let local = matches!(self.settings.env.zone, mysql_types::Zone::Named(_));
            let b = self.blocks.last_mut().unwrap();
            let its = Rules::of(&from, &b.sent, &b.subqueries, local);
            if groups {
                b.decided = its.known(&b.keys);
            }
            rules = named.then_some(its);
        }
        let phase = if groups { Phase::Group } else { Phase::Input };

        // Rows that MySQL keeps before it sends them, for a window or for the order of a join, have the DECIMAL in them.
        let is_kept = groups || s.options.buffer_result || items.iter().map(|i| &*i.ast).chain(order.iter().map(|o| &o.expr)).any(|e| walk::any(e, &mut |e| over(e)))
            || !order.is_empty() && !matches!(from.items[..], [] | [Item::Table { .. }]);
        let hands_out = hands_out && !is_kept;
        let mut exprs = Vec::with_capacity(items.len());
        for (n, i) in items.iter().enumerate() {
            let into = goes_into.types.get(n);
            self.hands_out = hands_out;
            let e = self.during("field list", phase, |b| b.keeping(into.is_some() && goes_into.at_once || goes_into.types.is_empty() && b.through, |b| match into {
                Some(ty) if !matches!(i.ast.kind, ast::ExprKind::Param(_)) => b.expr_as(&i.ast, ty),
                _ => b.expr(&i.ast),
            })).map_err(|e| nth(e, n + 1, "SELECT list"))?;
            // `DATE(d)` of a DATE is nothing to do, but no column's as it is for where it goes ([`digits::origin`]).
            let goes_on = into.is_some() || goes_into.types.is_empty() && self.through;
            let e = match e.kind {
                // (But one that is a key of the groups is in their table.)
                ExprKind::Slot(n) if goes_on && e.ty.is_temporal() && matches!(i.ast.kind, ast::ExprKind::Cast { .. })
                    && !(groups && self.block().keys.get(n).is_some_and(|k| !matches!(k.kind, ExprKind::Slot(_)))) => Expr { kind: ExprKind::Cast(Box::new(e.clone())), ..e },
                _ => e,
            };
            if once_more && !walk::is_plain(&i.ast) && !window::has_window(&e) && !crate::bounds::doubles() {
                self.block().made.push((n, phase, e.clone()));
            }
            exprs.push(e);
        }
        self.hands_out = false;
        self.given_vars.extend(given);
        let mut columns = Vec::with_capacity(items.len());
        for (i, e) in items.iter().zip(&exprs) {
            let mut o = Output { origin: origin(&i.ast), ..Output::plain(i.name.clone(), e) };
            let local = matches!(&i.ast.kind, ast::ExprKind::Column(c) if self.is_local(c));
            if local || matches!(e.kind, ExprKind::Stored(..)) {
                o = Output { source: Some(Source::nobodys(&o)), nullable: true, ..o };
            }
            if let (ast::ExprKind::Column(name), false) = (&i.ast.kind, local) {
                o.source = self.source(name);
                // information_schema's columns are called what they are, however they're written.
                if let Some(s) = o.source.as_ref().filter(|s| !i.aliased && s.view.is_none() && s.table.schema == INFORMATION) {
                    o.name = s.table.columns[s.column].name.clone();
                }
            }
            if self.hands_defaults.is_some() {
                o.handed = self.handed(&i.ast, s.rollup, &o);
            }
            columns.push(o);
        }

        let mut having = Vec::new();
        if let Some(h) = &s.having {
            conjuncts(self.during("having clause", phase, |b| {
                b.stands = Stands::Part;
                b.truth(h)
            })?, &mut having);
        }

        let varies = self.varying != varying;
        let b = self.blocks.last_mut().unwrap();
        let varies = varies || !b.reads.is_empty();
        if let Some(mut r) = rules.and_then(|r| r.into_table(&exprs, groups.then_some(&b.keys[..]), varies, &b.subqueries)) {
            r.held = self.settings.grown.hold(r.size())?;
            b.rules = Some(Arc::new(r));
        }

        // What ORDER BY sorts by is a column of the answer, or one more after them.
        let width = exprs.len();
        let mut by = Vec::with_capacity(order.len());
        for (n, o) in order.iter().enumerate() {
            // The name of a window's result is that one: made once more it would be another.
            let named = |c: &ast::ColumnName| c.table.is_none() && !self.is_local(c);
            let window = match &o.expr.kind {
                ast::ExprKind::Column(c) if named(c) => (0..width).find(|n| items[*n].aliased && items[*n].name.eq_ignore_ascii_case(&c.name.name) && window::has_window(&exprs[*n])),
                _ => None,
            };
            let at = match position(&o.expr, width, "order clause")?.or(window) {
                Some(at) if !(hands_out && expr::is_choice(&items[at].ast)) => at,
                // (A text that is handed on is sorted as the DECIMAL, by whichever name.)
                item => {
                    let sorted = item.map_or(&o.expr, |at| &*items[at].ast);
                    let e = match self.during("order clause", phase, |b| b.expr(sorted)) {
                        // The one row of aggregates without GROUP BY is in order whatever is asked.
                        Err(Fail::Error(e)) if e.code == 1140 && s.group_by.is_empty() => continue,
                        e => e.map_err(|e| nth(e, n + 1, "ORDER BY"))?,
                    };
                    exprs.iter().position(|x| *x == e).unwrap_or_else(|| {
                        exprs.push(e);
                        exprs.len() - 1
                    })
                }
            };
            let listed = |n: usize| exprs[..width].iter().any(|e| e.kind == ExprKind::Slot(n));
            // (With all keys listed no two rows are the same.)
            let of_listed = || {
                let b = self.blocks.last().unwrap();
                let reads_a_row = |e: &Expr| matches!(e.kind, ExprKind::Scalar(n) | ExprKind::Exists(n) | ExprKind::Quantified { query: n, .. } if !b.subqueries[n].once);
                groups && (0..b.keys.len()).all(listed) || exprs[at].slots().into_iter().all(listed) && !exprs[at].any(&mut |e| reads_a_row(e))
            };
            // (Of a query that is only asked which values there are nobody sees the order.)
            if at >= width && s.options.distinct && self.settings.only_full_group_by && !which && !of_listed() {
                let b = self.block();
                // Over groups a slot is a key's, or an aggregate's.
                let named = exprs[at].slots().iter().find(|s| !listed(**s)).and_then(|s| if groups { b.keys.get(*s)?.slots().first().copied() } else { Some(*s) }).filter(|s| *s < b.width);
                let named = named.map_or(String::new(), |s| format!("'{}' ", b.name_of(s)));
                return Err(Error::new(3065, format!("Expression #{} of ORDER BY clause is not in SELECT list, references column {named}which is not in SELECT list; this is incompatible with DISTINCT", n + 1)).into());
            }
            let e = &exprs[at];
            by.push(Order { expr: Expr { kind: ExprKind::Slot(at), ..e.clone() }, desc: o.desc });
        }
        let limit = limit.map(|l| self.limit(l)).transpose()?;

        self.place_keys(&mut from.items)?;
        let parts = self.part_values(&from.items)?;
        let types = self.types;
        let reads_only = self.only_reads();
        let b = self.blocks.last_mut().unwrap();
        from.width = b.width;
        from.limit = limit.as_ref().map(wanted);
        from.straight = s.options.straight_join;
        from.local = matches!(self.settings.env.zone, mysql_types::Zone::Named(_));
        let (mut keys, mut aggregates) = (std::mem::take(&mut b.keys), std::mem::take(&mut b.aggregates));
        let mut windows = std::mem::take(&mut b.windows);

        if !groups && !s.options.distinct && windows.is_empty() {
            for o in &by {
                if let ExprKind::Slot(at) = o.expr.kind {
                    put_part(&mut exprs[at], &parts);
                }
            }
        }

        // Everything that reads a row of the join: what stands over groups reads theirs.
        let grown = self.settings.grown;
        let merged = planner::merge(&mut from, &b.lent, &|nodes| grown.copies(nodes))?;
        b.otherwise = exists == Stands::Within && exprs[..width].iter().any(|e| e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..))));
        b.gathers = aggregates.iter().any(|a| a.func.is_some()) || s.having.is_some() || !windows.is_empty();
        let mut over: Vec<&mut Expr> = keys.iter_mut().chain(aggregates.iter_mut().flat_map(|a| a.exprs_mut())).collect();
        if !groups {
            over.extend(exprs.iter_mut().chain(&mut having).chain(windows.iter_mut().flat_map(|w| w.exprs_mut())));
        }
        grown.copies(planner::growth(over.iter().map(|e| &**e), &merged))?;
        over.iter_mut().for_each(|e| planner::put(e, &merged));
        put_parts(&mut from, &parts, types);
        b.by_key = digits::is_by_key(&from);
        b.otherwise |= digits::reads_otherwise(&from);
        if !b.gathers && (exists == Stands::Not || exists == Stands::Itself && !b.by_key) {
            let found = match (b.otherwise, reads_only) {
                (true, true) => Some(digits::Found::Joined),
                (true, false) => None,
                (false, true) if exists == Stands::Itself => Some(digits::Found::Both),
                (false, _) => Some(digits::Found::Kept),
            };
            if let Some(found) = found {
                digits::of_exists(&mut from.filter, found);
            }
        }
        let read: Vec<usize> = over.iter().flat_map(|e| e.slots()).collect();
        // (HAVING with a LIMIT: which digits those have is the plan's choice there, docs/mysql.)
        digits::keep_constants(&mut from, if limit.is_some() { &mut [] } else { &mut having }, &mut b.subqueries, reads_only);
        planner::unnest(&mut from, &b.subqueries);
        from.used = read.into_iter().chain(from.conditions().into_iter().flat_map(|e| e.slots())).chain(b.lent.iter().copied()).filter(|s| *s < from.width).collect();
        b.width = from.width;
        b.apart = groups || s.options.distinct || !windows.is_empty() || s.having.is_some() || limit.is_some() || from.tree.is_none() || digits::stays_apart(&exprs[..width]);

        // Rows are sorted for these, not put into a table of the groups.
        let sorts = |a: &plan::Aggregate| a.distinct || a.func.as_ref().is_some_and(|f| matches!(f.0.kind, Kinds::GroupConcat | Kinds::JsonArray | Kinds::JsonObject));
        // (GROUP BY without an aggregate says nothing to IN, and is left out where it's asked anew.)
        let unwritten = unwritten && !aggregates.iter().any(|a| a.func.is_some());
        let shown = !unwritten && !keys.is_empty() && !s.rollup && !s.options.big_result && !aggregates.iter().any(sorts) && !digits::in_order(&from, &keys)
            && (aggregates.iter().any(|a| a.func.is_some()) || !digits::never_twice(&from, &keys, None));
        if shown {
            digits::of_groups(&mut exprs, &mut having, keys.len(), &aggregates);
        }
        let mut written = plan::Written::Yes;
        // (Of a query inside one that stores, which has no dates itself, it's asked too.)
        let has_dates = exprs.iter().any(|e| e.ty.is_temporal());
        if has_dates || self.types.env.writing {
            b.settled = digits::settled(&from, &b.subqueries, b.straight || s.options.straight_join);
            written = if shown && has_dates { digits::are_written(&from, &keys, &b.settled) } else { written };
        }
        // (MySQL looks for a key in the table that is named, and not in one behind a view or a derived table.)
        let named = groups || from.items.len() == 1 && b.tables.iter().all(|t| t.merged.is_none());
        let differ = !s.rollup && named && digits::never_twice(&from, &exprs[..width], groups.then_some(keys.len()));
        // An index can give the order when every key is a column as it is stored.
        if !groups && !s.options.distinct && windows.is_empty() {
            from.order = by.iter().map(|o| match (&o.expr.kind, o.desc) {
                (ExprKind::Slot(at), desc) => match exprs[*at].kind {
                    ExprKind::Slot(n) => Some((n, desc)),
                    _ => None,
                },
                _ => None,
            }).collect::<Option<Vec<_>>>().unwrap_or_default();
        }
        // `SELECT MAX(id) FROM t` is the last entry of an index, where there is one of that order.
        let mut first = false;
        if let ([a], [], false, [Item::Table { .. }], true) = (&aggregates[..], &keys[..], s.rollup, &from.items[..], windows.is_empty()) {
            let desc = a.func.as_ref().and_then(|f| match f.0.kind {
                Kinds::Min => Some(false),
                Kinds::Max => Some(true),
                _ => None,
            });
            if let (Some(desc), [Expr { kind: ExprKind::Slot(n), nullable, .. }]) = (desc, &a.args[..]) {
                first = true;
                (from.order, from.limit) = (vec![(*n, desc)], Some(1.0));
                if *nullable {
                    let null = typing::truth(ExprKind::IsNull(Box::new(a.args[0].clone())), false);
                    from.filter.push(typing::truth(ExprKind::Not(Box::new(null)), false));
                }
            }
        }
        window::settle(&mut exprs, &mut windows, if groups { keys.len() + aggregates.len() } else { b.width });

        // A block that names this one in FROM may take it in, when it is a join and nothing more.
        let simple = !groups && !s.options.distinct && !s.options.straight_join && windows.is_empty() && having.is_empty() && by.is_empty() && limit.is_none();
        let alone = b.subqueries.is_empty() && b.reads.is_empty() && self.varying == varying && from.tree.is_some()
            && from.items.iter().all(|i| matches!(i, Item::Table { lock: None, .. } | Item::Derived { lateral: false, .. } | Item::Working { .. } | Item::Rows { .. }));
        // (Expressions taken in stand inside others: they may not be high themselves.)
        let alone = alone && exprs.iter().chain(from.conditions()).all(|e| e.height() <= MERGED) && {
            let sizes: Vec<usize> = exprs.iter().chain(from.conditions()).map(Expr::nodes).collect();
            sizes.iter().all(|n| *n <= LARGEST) && sizes.iter().sum::<usize>() <= LARGE
        };
        let plain = (simple && alone && !self.rereads).then(|| Arc::new(Plain { from: from.clone(), exprs: exprs.clone() }));

        self.block().indexed = simple && planner::is_indexed(&from, &exprs);
        self.may_look(&mut from);
        let planner::Planned { mut node, ordered } = planner::join(from);
        if first && ordered {
            let one = Limit { offset: None, count: typing::constant(Value::UInt(1), Type::int(Kind::BigInt, true)) };
            node = planner::sort_and_limit(node, vec![], Some(one));
        }
        if groups {
            node = planner::aggregate(node, keys, aggregates, s.rollup, (shown, written));
        }
        node = planner::filter(node, having);
        if !windows.is_empty() {
            node = planner::window(node, windows);
        }
        // To IN and its like DISTINCT says nothing, and it may take a value away that they look for: of 'a' and 'A' in a column without case one is left, and
        // a column that is compared by its bytes asks for the other. (A calculated DECIMAL has the digits then that it shows.)
        let is_calculated = |e: &Expr| e.ty.kind == Kind::Decimal && !matches!(e.kind, ExprKind::Slot(_));
        let unasked = which && limit.is_none() && exprs[..width].iter().any(|e| e.ty.is_string()) && !exprs[..width].iter().any(is_calculated);
        node = planner::project(node, exprs);
        if s.options.distinct && !differ && !unasked {
            node = planner::distinct(node, width);
        }
        if ordered {
            by.clear();
        }
        Ok((planner::sort_and_limit(node, by, limit), columns, plain))
    }

    /// The tables between commas, joined; and the columns `*` has of them, in order.
    pub(super) fn tables_of(&mut self, tables: &[ast::TableRef], from: &mut From) -> Bound<Vec<(usize, usize)>> {
        let mut star = Vec::new();
        for t in tables {
            let (tree, visible) = self.table_ref(t, &mut from.items)?;
            star.extend(visible);
            from.tree = Some(match from.tree.take() {
                None => tree,
                Some(left) => Tree::Join { left: Box::new(left), right: Box::new(tree), kind: Join::Inner, on: vec![] },
            });
        }
        // Every table of the block is known now: ask for all that are missing together.
        match std::mem::take(&mut self.missing) {
            names if names.is_empty() => Ok(star),
            names => Err(Fail::Missing(names)),
        }
    }

    /// The select list with `*` written out.
    pub(super) fn items<'a>(&mut self, items: &'a [SelectItem], star: &[(usize, usize)]) -> Bound<Vec<ListItem<'a>>> {
        let mut out = Vec::with_capacity(items.len());
        for i in items {
            let from = out.len();
            self.item_of(i, star, &mut out)?;
            if let (SelectItem::Wildcard { span, .. }, Some(r)) = (i, &mut self.resolved) {
                let all = out[from..].iter().filter_map(|i: &ListItem| match &i.ast.kind {
                    ast::ExprKind::Column(c) => Some((c.table.as_ref()?.name.clone(), c.name.name.clone())),
                    _ => None,
                });
                r.stars.insert(Resolved::key(*span), all.collect());
            }
        }
        Ok(out)
    }

    fn item_of<'a>(&mut self, i: &'a SelectItem, star: &[(usize, usize)], out: &mut Vec<ListItem<'a>>) -> Bound<()> {
        {
            let (schema, table) = match i {
                SelectItem::Expr { expr, name, alias } => {
                    out.push(ListItem { name: name.clone(), ast: Cow::Borrowed(expr), aliased: alias.is_some() });
                    return Ok(());
                }
                SelectItem::Wildcard { schema, table, .. } => (schema, table),
            };
            let b = self.blocks.last().unwrap();
            let Some(t) = table else {
                if b.tables.is_empty() {
                    return Err(Error::new(1096, "No tables used").into());
                }
                for t in star.iter().map(|(t, _)| *t).collect::<BTreeSet<_>>() {
                    self.may_read_all(&b.tables[t])?;
                }
                out.extend(star.iter().map(|&(t, c)| b.tables[t].item(c)));
                return Ok(());
            };
            let its = |x: &&Table| !x.hidden && x.alias == t.name && schema.as_ref().is_none_or(|s| x.schema.as_deref() == Some(canonical(&s.name)));
            let Some(found) = b.tables.iter().find(its) else {
                let full = schema.as_ref().map_or(String::new(), |s| format!("{}.", s.name));
                return Err(Error::new(1051, format!("Unknown table '{full}{}'", t.name)).into());
            };
            self.may_read_all(found)?;
            out.extend((0..found.columns.len()).filter(|c| !found.columns[*c].hidden).map(|c| found.item(c)));
        }
        Ok(())
    }

    /// `*`: each column of it.
    fn may_read_all(&self, t: &Table) -> Bound<()> {
        let Some(n) = &t.asks else { return Ok(()) };
        if self.naming == Naming::Any {
            return (0..t.columns.len()).try_for_each(|c| self.may_read(t, c));
        }
        Ok(self.settings.reader.rights.every_column(n, t.columns.iter().map(|c| c.name.as_str()), Privileges::SELECT)?)
    }

    /// GROUP BY's names are the tables' columns, and then the select list's.
    fn group_name(&mut self, e: &ast::Expr, items: &[ListItem<'_>]) -> Bound<ast::Expr> {
        if let ast::ExprKind::Column(name) = &e.kind
            && name.table.is_none() && find(self.blocks.last().unwrap(), name, "group statement")?.is_none()
            && let Some(i) = items.iter().find(|i| same_name(&i.name, &name.name.name)) {
            if self.groups(&i.ast) {
                return Err(cant_group(&i.name).into());
            }
            return Ok(i.ast.clone().into_owned());
        }
        Ok(e.clone())
    }

    /// A name is a program's variable.
    pub(super) fn is_local(&self, name: &ast::ColumnName) -> bool {
        self.settings.locals.is_some_and(|f| matches!(f.value(name), Ok(Some(_))))
    }

    pub(super) fn source(&self, name: &ast::ColumnName) -> Option<Source> {
        let b = self.blocks.last()?;
        let (t, c) = find(b, name, "").ok()??;
        let s = b.tables[t].columns[c].source.clone()?;
        Some(Source { alias: b.tables[t].alias.clone(), ..s })
    }

    /// What an item of a select list has for a default. MIN and MAX of a column have none either, if that has none.
    pub(super) fn handed(&self, e: &ast::Expr, rollup: bool, o: &Output) -> Option<Box<plan::Handed>> {
        let of = |name: &ast::ColumnName| {
            let (b, (t, c)) = self.blocks.iter().rev().find_map(|b| Some((b, find(b, name, "").ok()??)))?;
            let c = &b.tables[t].columns[c];
            Output { source: c.source.clone(), handed: c.handed.clone(), ..o.clone() }.handed()
        };
        let handed = match &e.kind {
            ast::ExprKind::Column(_) if rollup => plan::Handed { default: Some(crate::catalog::DefaultValue::Null), merged: false },
            ast::ExprKind::Column(name) => of(name)?,
            ast::ExprKind::Aggregate(a) if o.origin == Origin::Found && a.over.is_none() => match &a.args[..] {
                [ast::Expr { kind: ast::ExprKind::Column(name), .. }] => of(name).filter(|h| h.default.is_none() && !h.merged)?,
                _ => return None,
            },
            _ => return None,
        };
        Some(Box::new(handed))
    }

    pub(super) fn limit(&mut self, l: &ast::Limit) -> Bound<Limit> {
        let mut one = |e: &ast::Expr| -> Bound<Expr> {
            match &e.kind {
                // A program's variable: less than none is all of them.
                ast::ExprKind::Column(name) if self.settings.locals.is_some() => {
                    let local = self.local(name)?;
                    let n = match local {
                        Some((Value::Int(n), _)) => u64::try_from(n).unwrap_or(u64::MAX),
                        Some((Value::UInt(n), _)) => n,
                        Some((Value::Null, ty)) if ty.is_integer() => 0,
                        Some(_) => return Err(Error::new(1691, "A variable of a non-integer based type in LIMIT clause").into()),
                        None => return Err(Error::new(1327, format!("Undeclared variable: {}", name.name.name)).into()),
                    };
                    Ok(typing::constant(Value::UInt(n), Type::int(Kind::BigInt, true)))
                }
                ast::ExprKind::Param(n) => {
                    self.described.insert(*n, params::whole(true));
                    let v = match self.params.get(*n as usize) {
                        Some((v, _)) => v,
                        None if self.settings.executes == PREPARE => &Value::Null,
                        None => return Err(unbound(self.settings.executes).into()),
                    };
                    Ok(typing::constant(Value::UInt(limit_of(v, self.settings.executes)?), Type::int(Kind::BigInt, true)))
                }
                ast::ExprKind::Literal(Literal::Int(_)) => self.expr(e),
                _ => Err(Error::unsupported("this expression in LIMIT").into()),
            }
        };
        Ok(Limit { offset: l.offset.as_ref().map(&mut one).transpose()?, count: one(&l.count)? })
    }

    /// An expression where only an integer can be: see [`whole`].
    pub(super) fn integer(&mut self, e: &ast::Expr) -> Bound<Expr> {
        let mut out = self.expr(e)?;
        if let ast::ExprKind::Param(n) = e.kind {
            self.described.insert(n, params::whole(false));
        }
        if let (ast::ExprKind::Param(_), ExprKind::Const(v)) = (&e.kind, &out.kind) && !v.is_null() {
            let v = whole(v, self.settings.executes)?;
            out = typing::constant(v.clone(), Type::int(Kind::BigInt, matches!(v, Value::UInt(_))));
        }
        Ok(out)
    }

    /// The scans that give the clustered keys MATCH needs.
    pub(super) fn place_keys(&mut self, items: &mut [Item]) -> Bound<()> {
        for (first, key) in &self.block().row_keys {
            let its = items.iter_mut().find_map(|i| match i {
                Item::Table { first_slot, key_slot, .. } if first_slot == first => Some(key_slot),
                _ => None,
            });
            *its.ok_or_else(|| Error::new(1214, "The used table type doesn't support FULLTEXT indexes"))? = Some(*key);
        }
        Ok(())
    }

    fn lock_items(&mut self, locking: &[ast::Locking], items: &mut [Item]) -> Bound<()> {
        self.locks |= !locking.is_empty();
        for l in locking {
            let lock = Lock {
                exclusive: l.strength == ast::LockStrength::Update,
                wait: match l.wait {
                    ast::LockWait::Wait => Wait::Yes,
                    ast::LockWait::NoWait => Wait::No,
                    ast::LockWait::SkipLocked => Wait::Skip,
                },
            };
            for name in &l.of {
                if !self.block().tables.iter().any(|t| !t.hidden && t.alias == name.name.name) {
                    return Err(Error::new(3568, format!("Unresolved table name `{}` in locking clause.", name.name.name)).into());
                }
            }
            let b = self.blocks.last().unwrap();
            let named = |t: &Table| !t.hidden && (l.of.is_empty() || l.of.iter().any(|n| n.name.name == t.alias));
            for at in (0..b.tables.len()).filter(|at| named(&b.tables[*at])) {
                if let (true, Some(n)) = (lock.exclusive && self.naming != Naming::Free, &b.tables[at].of) {
                    self.settings.reader.rights.lock_rows(n)?;
                }
                for (n, i) in items.iter_mut().enumerate() {
                    if !super::view::locks(b, at, i, n) {
                        continue;
                    }
                    if let Item::Table { lock: its, .. } = i {
                        *its = Some(lock);
                    }
                }
            }
        }
        Ok(())
    }

    /// A table reference: its place in the join, and the columns `*` has of it, in order.
    fn table_ref(&mut self, t: &ast::TableRef, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        walk::deeper(|| self.table_ref_here(t, items))
    }

    fn table_ref_here(&mut self, t: &ast::TableRef, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        match &t.kind {
            TableRefKind::Table(n) => self.named(n, items),
            TableRefKind::Derived { lateral, query, alias, columns } => {
                let (q, reads) = self.derived(*lateral, |s| s.nested(query))?;
                self.derived_item(renamed(q, columns)?, reads, alias.name.clone(), items)
            }
            TableRefKind::JsonTable(j) => self.json_table(j, items),
            TableRefKind::List(list) => {
                let mut out: Option<(Tree, Vec<_>)> = None;
                for t in list {
                    let (tree, star) = self.table_ref(t, items)?;
                    out = Some(match out {
                        None => (tree, star),
                        Some((left, mut all)) => {
                            all.extend(star);
                            (Tree::Join { left: Box::new(left), right: Box::new(tree), kind: Join::Inner, on: vec![] }, all)
                        }
                    });
                }
                Ok(out.expect("two or more"))
            }
            TableRefKind::Join(j) => {
                // Its conditions see the tables of this join and no others.
                let start = self.block().tables.len();
                let (left, left_star) = self.on_side(j.kind == JoinKind::Right, &j.left, items)?;
                let middle = self.block().tables.len();
                let (right, right_star) = self.on_side(j.kind == JoinKind::Left, &j.right, items)?;
                let end = self.block().tables.len();
                if !self.missing.is_empty() {
                    // Names can't be looked up yet. The binder comes here again.
                    return Ok((left, left_star));
                }
                let mut on = Vec::new();
                let shared: Vec<String> = match &j.on {
                    Some(JoinOn::Using(names)) => names.iter().map(|n| n.name.clone()).collect(),
                    _ if j.natural => {
                        let b = self.block();
                        let name = |&(t, c): &(usize, usize)| b.tables[t].columns[c].name.clone();
                        let right: Vec<String> = right_star.iter().map(name).collect();
                        // (Each name goes through all of the other side's, here and below: tables may be wide.)
                        left_star.iter().map(name).filter(|n| {
                            crate::bounds::step();
                            right.iter().any(|r| same_name(n, r))
                        }).collect()
                    }
                    Some(JoinOn::On(e)) => {
                        let hidden = self.hide(0..start);
                        let bound = self.during("on clause", Phase::Input, |b| {
                            // (An inner join's is as good as in WHERE.)
                            b.stands = if j.kind == JoinKind::Inner { Stands::Itself } else { Stands::Part };
                            b.truth(e)
                        });
                        self.show(hidden);
                        conjuncts(bound?, &mut on);
                        vec![]
                    }
                    None => vec![],
                };
                if j.natural || matches!(j.on, Some(JoinOn::Using(_))) {
                    let pairs = shared.iter().map(|name| {
                        crate::bounds::step();
                        Ok((self.named_in(&left_star, name)?, self.named_in(&right_star, name)?))
                    }).collect::<Bound<Vec<_>>>()?;
                    if let Some(r) = &mut self.resolved {
                        r.joins.insert(Resolved::key(j.right.span), pairs);
                    }
                }
                let keep_right = j.kind == JoinKind::Right;
                let mut star = Vec::new();
                let (mut l, mut r) = (left_star, right_star);
                for name in &shared {
                    crate::bounds::step();
                    let (a, b) = (self.shared(&mut l, name)?, self.shared(&mut r, name)?);
                    for (t, c) in [a, b] {
                        self.may_read(&self.blocks.last().unwrap().tables[t], c)?;
                    }
                    let (x, y) = (self.at(a)?, self.at(b)?);
                    on.push(self.types.compare(crate::plan::Compare::Eq, x, y)?);
                    let (kept, gone) = if keep_right { (b, a) } else { (a, b) };
                    self.block().tables[gone.0].joined.insert(gone.1);
                    star.push(kept);
                }
                star.extend(l);
                star.extend(r);
                let optional = match j.kind {
                    JoinKind::Left => middle..end,
                    JoinKind::Right => start..middle,
                    _ => 0..0,
                };
                for t in optional {
                    self.block().tables[t].optional = true;
                }
                self.block().straight |= j.kind == JoinKind::Straight;
                let (left, right, kind) = match j.kind {
                    JoinKind::Right => (right, left, Join::Left),
                    JoinKind::Left => (left, right, Join::Left),
                    _ => (left, right, Join::Inner),
                };
                Ok((Tree::Join { left: Box::new(left), right: Box::new(right), kind, on }, star))
            }
        }
    }

    /// A query as a table of the block, and which blocks it reads.
    pub(super) fn derived_item(&mut self, q: Query, reads: BTreeSet<usize>, alias: String, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        let its_name = alias.clone();
        let me = self.blocks.len() - 1;
        let (lateral, outer) = (reads.contains(&me), !reads.is_empty());
        let alone = q.apart || self.keeps_tables() || self.is_unmerged(&its_name);
        let shown = alone || lateral;
        let columns = self.columns_of(&q, !alone);
        let slots = self.add(None, alias, columns)?;
        self.block().reads.extend(reads.into_iter().filter(|r| *r != me));
        // (One with `:=` is made once in a statement, as MySQL makes it, also where a subquery is asked for each row.)
        let mut q = q;
        if self.assigns {
            q.free = !outer;
            self.lateral |= outer;
        }
        Ok(self.item(items, Item::Derived { slots, query: Arc::new(q), lateral, shown }))
    }

    pub(super) fn columns_of(&self, q: &Query, merged: bool) -> Vec<Column> {
        q.columns.iter().map(|o| self.column_of(o, merged)).collect()
    }

    /// Of a query in FROM or a view. `merged`: MySQL takes it into the query around it.
    pub(super) fn column_of(&self, o: &Output, merged: bool) -> Column {
        let handed = match self.hands_defaults {
            None => None,
            Some(merges) => o.handed().and_then(|h| h.on(merged && merges)),
        };
        Column { handed, ..Column::of(o) }
    }

    /// In a subquery of a change every table that is made is a table of its own. (A view's query isn't.)
    fn keeps_tables(&self) -> bool {
        self.changes.is_some() && self.asked > 0
    }

    /// `/*+ NO_MERGE(t) */`, of the block; without a name it is all of them.
    pub(super) fn is_unmerged(&mut self, alias: &str) -> bool {
        let names = |args: &String| args.trim().is_empty() || args.split(',').any(|n| same_name(n.trim().trim_matches('`'), alias));
        self.block().unmerged.iter().any(names)
    }

    /// A side of a join, which may be the one that may be missing.
    fn on_side(&mut self, optional: bool, t: &ast::TableRef, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        let before = self.optional_side;
        self.optional_side |= optional;
        let out = self.table_ref(t, items);
        self.optional_side = before;
        out
    }

    /// The table and the name of a side's column.
    fn named_in(&mut self, side: &[(usize, usize)], name: &str) -> Bound<(String, String)> {
        let (t, c) = self.shared(&mut side.to_vec(), name)?;
        let t = &self.block().tables[t];
        Ok((t.alias.clone(), t.columns[c].name.clone()))
    }

    /// The one column of a side that USING names; it leaves the side's list.
    fn shared(&mut self, side: &mut Vec<(usize, usize)>, name: &str) -> Bound<(usize, usize)> {
        let b = self.blocks.last().unwrap();
        let mut its = side.iter().enumerate().filter(|(_, (t, c))| same_name(&b.tables[*t].columns[*c].name, name));
        let Some((at, _)) = its.next() else {
            return Err(Error::new(1054, format!("Unknown column '{name}' in 'from clause'")).into());
        };
        if its.next().is_some() {
            return Err(Error::new(1052, format!("Column '{name}' in from clause is ambiguous")).into());
        }
        Ok(side.remove(at))
    }

    /// A column of the block by its place, as an input row has it.
    pub(super) fn at(&mut self, (t, c): (usize, usize)) -> Bound<Expr> {
        self.copies(self.blocks.len() - 1, t, c)?;
        Ok(self.block().input(t, c))
    }

    fn named(&mut self, n: &ast::NamedTable, items: &mut Vec<Item>) -> Bound<(Tree, Vec<(usize, usize)>)> {
        let alias = n.alias.as_ref().map_or(&n.name.name.name, |a| &a.name).clone();
        if n.name.schema.is_none() && let Some(cte) = self.ctes.iter().rev().find(|c| same_name(&c.name, &n.name.name.name)) {
            let what = cte.what.clone();
            if let Some(r) = &mut self.resolved {
                r.ctes.insert(Resolved::key(n.name.name.span));
            }
            if !n.partitions.is_empty() {
                return Err(super::partitions::not_partitioned());
            }
            return match what {
                CteIs::Query(query) => {
                    self.varying_ctes += !query.free as usize;
                    let shown = query.apart || self.keeps_tables() || self.is_unmerged(&alias);
                    let columns = self.columns_of(&query, !shown);
                    let slots = self.add(None, alias, columns)?;
                    Ok(self.item(items, Item::Derived { slots, query, lateral: false, shown }))
                }
                CteIs::Working(id, columns) => {
                    let slots = self.add(None, alias, columns.iter().map(Column::of).collect())?;
                    Ok(self.item(items, Item::Working { slots, id }))
                }
            };
        }
        let name = self.name(&n.name)?;
        self.may_name(&name)?;
        self.may_use(&name, &alias, false)?;
        let called = self.called(&name);
        let relation = match self.relations.get(&called) {
            Some(Some(r)) => r.clone(),
            Some(None) => return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", name.schema, name.name)).into()),
            None => {
                if !self.missing.contains(&called) {
                    self.missing.push(called);
                }
                return Ok((Tree::Item(usize::MAX), vec![]));
            }
        };
        if !n.partitions.is_empty() && !matches!(&*relation, Relation::Table(_)) {
            return Err(super::partitions::not_partitioned());
        }
        match &*relation {
            Relation::Table(t) => {
                if self.rereads && self.apart == 0 && self.blocks.len() > 1 {
                    self.reread.push((t.id, alias.clone()));
                }
                let partitions = self.chosen(t, &n.partitions)?;
                for i in n.index_hints.iter().flat_map(|h| &h.indexes) {
                    if t.index(&i.name).is_none() {
                        return Err(Error::new(1176, format!("Key '{}' doesn't exist in table '{alias}'", i.name)).into());
                    }
                }
                let table = t.clone();
                let asks = self.asks(&name);
                let slots = self.add_table(&table, alias.clone(), Some(name.schema.clone()))?;
                let t = self.block().tables.last_mut().unwrap();
                (t.of, t.asks) = (Some(name.clone()), asks.then_some(name));
                let hints = n.index_hints.clone();
                Ok(self.item(items, Item::Table { table, alias, first_slot: slots.start, lock: None, hints, key_slot: None, partitions }))
            }
            Relation::Made(t, rows) => {
                let asks = self.asks(&name);
                let slots = self.add_table(t, alias, Some(name.schema.clone()))?;
                self.block().tables.last_mut().unwrap().asks = asks.then_some(name);
                Ok(self.item(items, Item::Rows { slots, rows: rows.clone() }))
            }
            Relation::View(v) => {
                if self.naming != Naming::Free && self.settings.reader.asker.as_ref().is_some_and(|a| !a.sees_view(&name)) {
                    return Err(behind_view().into());
                }
                let (asks, before) = (self.asks(&name), self.block().tables.len());
                let bound = self.view(v, name.clone(), alias, items)?;
                // It isn't there while something it names is still to be loaded.
                if self.block().tables.len() > before {
                    let t = self.block().tables.last_mut().unwrap();
                    (t.of, t.asks) = (Some(name.clone()), asks.then_some(name));
                }
                Ok(bound)
            }
        }
    }

    /// `WITH RECURSIVE t AS (base UNION step)`; `None` when it doesn't name itself.
    fn recursive(&mut self, t: &ast::CommonTable) -> Bound<Option<(Query, BTreeSet<usize>)>> {
        let QueryBody::SetOperation(s) = &t.query.body else { return Ok(None) };
        let itself = |b: &QueryBody| names_table(b, &t.name.name);
        let Some(split) = s.rest.iter().position(|a| itself(&a.body)) else { return Ok(None) };
        if itself(&s.first) || split + 1 < s.rest.len() || s.rest.iter().any(|a| a.op != ast::SetOp::Union) {
            return Err(Error::unsupported("this form of a recursive common table expression").into());
        }
        if !t.query.order_by.is_empty() || t.query.limit.is_some() {
            return Err(Error::unsupported("ORDER BY / LIMIT / SELECT DISTINCT in recursive query block of Common Table Expression").into());
        }
        let base = match split {
            0 => s.first.clone(),
            _ => QueryBody::SetOperation(Box::new(ast::SetOperation { first: s.first.clone(), rest: s.rest[..split].to_vec() })),
        };
        let (base, mut reads) = self.body(&base, &[], None, &[])?;
        // Its types are the first part's, and any of its columns can be NULL.
        let mut base = renamed(base, &t.columns)?;
        base.columns.iter_mut().for_each(|c| (c.nullable, c.source, c.handed) = (true, None, None));
        let id = self.ctes.len();
        self.ctes.push(Cte { name: t.name.name.clone(), what: CteIs::Working(id, Arc::new(base.columns.clone())) });
        let step = self.body(&s.rest[split].body, &[], None, &[]);
        self.ctes.pop();
        let (step, r) = step?;
        reads.extend(r);
        if step.columns.len() != base.columns.len() {
            return Err(different_widths().into());
        }
        let step = step.cast_to(&base.columns, self.types)?;
        let columns = base.columns.clone();
        let rows = base.root.rows * 10.0;
        let op = Op::Recursive { base: Arc::new(base), step: Arc::new(step), distinct: !s.rest[split].all, id };
        Ok(Some((Query::new(Node { op, rows, cost: rows }, 0, columns, Arc::from([])), reads)))
    }

    /// Bind a derived table: it sees the block's tables only when it is LATERAL.
    pub(super) fn derived<T>(&mut self, lateral: bool, f: impl FnOnce(&mut Self) -> Bound<T>) -> Bound<T> {
        self.apart += 1;
        let hidden = if lateral { vec![] } else { self.hide(0..self.blocks.last().unwrap().tables.len()) };
        let b = self.block();
        let phase = std::mem::replace(&mut b.phase, Phase::Input);
        let out = f(self);
        self.apart -= 1;
        self.block().phase = phase;
        self.show(hidden);
        out
    }

    /// Take names out of sight for a while: slots stay as they are.
    fn hide(&mut self, tables: Range<usize>) -> Vec<(usize, Arc<Columns>)> {
        let b = self.block();
        tables.map(|t| (t, std::mem::take(&mut b.tables[t].columns))).collect()
    }

    fn show(&mut self, hidden: Vec<(usize, Arc<Columns>)>) {
        let b = self.block();
        for (t, columns) in hidden {
            b.tables[t].columns = columns;
        }
    }

    pub(super) fn item(&mut self, items: &mut Vec<Item>, item: Item) -> (Tree, Vec<(usize, usize)>) {
        items.push(item);
        let t = self.block().tables.len() - 1;
        let columns = &self.block().tables[t].columns;
        let star = (0..columns.len()).filter(|c| !columns[*c].hidden).map(|c| (t, c)).collect();
        (Tree::Item(items.len() - 1), star)
    }

    /// A base table under a name, and its slots.
    pub(super) fn add_table(&mut self, table: &Arc<crate::catalog::Table>, alias: String, schema: Option<String>) -> Bound<Range<usize>> {
        if let Some((_, columns)) = self.shapes.get(&(Arc::as_ptr(table) as usize)) {
            let columns = columns.clone();
            return self.add_shared(schema, alias, columns);
        }
        // (Not collected: a Result doesn't say how many there will be, and there may be thousands.)
        let mut columns = Vec::with_capacity(table.columns.len());
        for (at, c) in table.columns.iter().enumerate() {
            let ty = c.ty.to_type()?;
            columns.push(Column {
                name: c.name.clone(),
                strength: typing::strength(&ty),
                ty,
                nullable: c.nullable,
                source: Some(Source { alias: String::new(), table: table.clone(), column: at, view: None }),
                hidden: c.invisible,
                handed: None,
            });
        }
        let columns = self.held(columns)?;
        // (The table stays, or another could be where it was.)
        self.shapes.insert(Arc::as_ptr(table) as usize, (table.clone(), columns.clone()));
        self.add_shared(schema, alias, columns)
    }

    /// (A wide one has its names twice: `Columns::places`.)
    fn held(&self, columns: Vec<Column>) -> Result<Arc<Columns>, Error> {
        let size = columns.iter().map(|c| 3 * c.name.len() + size_of::<Column>() + 72).sum();
        Ok(Columns::new(columns, self.settings.grown.hold(size)?))
    }

    /// The planner may ask how much there is of what a read locks up to its LIMIT.
    pub(super) fn may_look(&self, f: &mut From) {
        if f.limit.is_some() && f.items.iter().any(|i| matches!(i, Item::Table { lock: Some(_), .. })) {
            f.looks = Some((self.settings.looks.clone(), self.settings.env.clone()));
        }
    }

    /// A new table of the block, and its slots.
    pub(super) fn add(&mut self, schema: Option<String>, alias: String, columns: Vec<Column>) -> Bound<Range<usize>> {
        let columns = self.held(columns)?;
        self.add_shared(schema, alias, columns)
    }

    fn add_shared(&mut self, schema: Option<String>, alias: String, columns: Arc<Columns>) -> Bound<Range<usize>> {
        let b = self.block();
        if b.tables.iter().any(|t| !t.hidden && t.alias == alias && (t.schema == schema || t.schema.is_none() || schema.is_none())) {
            return Err(Error::new(1066, format!("Not unique table/alias: '{alias}'")).into());
        }
        if b.tables.len() == planner::MAX_TABLES {
            return Err(Error::new(1116, format!("Too many tables; MySQL can only use {} tables in a join", planner::MAX_TABLES)).into());
        }
        self.work.step(1 << 12)?;
        self.settings.grown.add(size_of::<Table>() + alias.len())?;
        let b = self.block();
        let slots = b.width..b.width + columns.len();
        b.width = slots.end;
        b.tables.push(Table { of: None, asks: None, asks_by: None, schema, alias, columns, joined: BTreeSet::new(), first_slot: slots.start, optional: false, hidden: false, merged: None });
        Ok(slots)
    }
}

/// What a query answers has as many columns as a table can, at most.
const MOST_COLUMNS: usize = 4096;

pub(super) struct ListItem<'a> {
    name: String,
    pub ast: Cow<'a, ast::Expr>,
    aliased: bool,
}

impl Table {
    /// A column as if it had been written with its table's name.
    fn item(&self, c: usize) -> ListItem<'static> {
        let ident = |n: &str| Ident { name: n.into(), span: Default::default() };
        let name = self.columns[c].name.clone();
        let column = ast::ColumnName { schema: self.schema.as_deref().map(ident), table: Some(ident(&self.alias)), name: ident(&name) };
        ListItem { name, ast: Cow::Owned(ast::Expr { kind: ast::ExprKind::Column(column), span: Default::default() }), aliased: false }
    }
}

impl Column {
    pub(super) fn of(o: &Output) -> Column {
        Column { name: o.name.clone(), ty: o.ty.clone(), strength: o.strength, nullable: o.nullable, source: None, hidden: false, handed: None }
    }

}

impl Output {
    pub(crate) fn plain(name: String, e: &Expr) -> Output {
        Output { name, ty: e.ty.clone().given_out(), strength: e.strength, nullable: e.nullable, source: None, origin: Origin::Computed, handed: None }
    }
}

/// The characters of the longest DECIMAL: 65 digits, a sign, a point and a zero before it.
const DIGITS: u32 = 68;

impl Query {
    /// The same rows with other types: another projection on top.
    fn cast_to(mut self, columns: &[Output], types: Typing) -> Result<Query, Error> {
        if self.columns.iter().zip(columns).all(|(a, b)| a.ty == b.ty) {
            return Ok(self);
        }
        let exprs = self.columns.iter().zip(columns).enumerate()
            .map(|(n, (a, b))| {
                let mut e = slot(n, a);
                // (A number among texts is a text with all its digits. Those that the column has no room for are cut off, and nothing is said.)
                if b.ty.is_string() {
                    typing::with_its_digits(&mut e);
                    // (A DOUBLE or FLOAT is written into the room that they have together: [`mysql_types::cast::real_width`].)
                    if e.ty.is_real() && e.ty.scale == mysql_types::types::NOT_FIXED && !b.ty.is_blob() {
                        (e.ty.length, e.ty.loose) = (b.ty.length, true);
                    }
                }
                if e.ty.kind == Kind::Decimal && e.ty.scale == mysql_types::types::NOT_FIXED && b.ty.length < DIGITS {
                    let all = types.cast(e, Type { length: DIGITS, ..b.ty.clone() })?;
                    let room = typing::constant(Value::Int(b.ty.length as i64), Type::int(Kind::BigInt, false));
                    return Ok(Expr { ty: b.ty.clone(), ..types.call("left", vec![all, room])? });
                }
                types.cast(e, b.ty.clone())
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (a, b) in self.columns.iter_mut().zip(columns) {
            a.ty = b.ty.clone();
        }
        self.root = planner::project(self.root, exprs);
        self.plain = None;
        Ok(self)
    }
}

fn origin(e: &ast::Expr) -> Origin {
    use ast::AggregateFunc as F;
    match &e.kind {
        ast::ExprKind::Literal(_) | ast::ExprKind::Column(_) | ast::ExprKind::Window(_) => Origin::Named,
        ast::ExprKind::Aggregate(a) if matches!(a.func, F::Min | F::Max) => match a.args[..] {
            [ast::Expr { kind: ast::ExprKind::Column(_), .. }] => Origin::Found,
            _ => Origin::Alike,
        },
        ast::ExprKind::Aggregate(a) if a.func == F::GroupConcat => Origin::Joined,
        ast::ExprKind::Func { name, .. } if name.schema.is_none() && name.name.name == "ifnull" => Origin::Alike,
        _ => Origin::Computed,
    }
}

fn slot(n: usize, o: &Output) -> Expr {
    Expr { strength: o.strength, ..typing::column(n, o.ty.clone(), o.nullable) }
}

/// A column of theirs has texts of tables' columns, or with COLLATE, of two collations.
fn is_mixed(arms: &[Query]) -> bool {
    (0..arms[0].columns.len()).any(|n| {
        let mut its = arms.iter().filter_map(|a| a.columns.get(n)).filter(|c| c.ty.is_string() && c.strength <= Coercibility::Implicit).map(|c| c.ty.collation);
        its.next().is_some_and(|one| its.any(|o| o != one))
    })
}

/// It has an EXCEPT or an INTERSECT, whose rows aren't simply those of its branches.
pub(super) fn takes_away(b: &QueryBody) -> bool {
    match b {
        QueryBody::SetOperation(s) => takes_away(&s.first) || s.rest.iter().any(|a| a.op != ast::SetOp::Union || takes_away(&a.body)),
        QueryBody::Nested(q) => walk::deeper(|| takes_away(&q.body)),
        _ => false,
    }
}

/// The arms of a set operation with the types that hold all of theirs. Names are the first's.
fn one_shape(arms: &mut Vec<Query>, types: Typing) -> Result<Vec<Output>, Error> {
    let mut columns = arms[0].columns.clone();
    if arms.iter().any(|a| a.columns.len() != columns.len()) {
        return Err(different_widths());
    }
    for (n, c) in columns.iter_mut().enumerate() {
        let its: Vec<Expr> = arms.iter().map(|a| slot(n, &a.columns[n])).collect();
        c.ty = types.unify(its.iter(), "UNION")?;
        // Texts of two columns' collations have none together here.
        let texts = || its.iter().filter(|e| e.ty.is_string());
        c.strength = its.iter().map(|e| e.strength).min().unwrap_or(c.strength);
        let one = |e: &Expr| (e.ty.collation, e.strength);
        let mixed = texts().map(one).map(Some).reduce(|a, b| mix(a?, b?, "UNION").ok().filter(|m| m.1 != Coercibility::None));
        if mixed.is_some_and(|m| m.is_none_or(|m| m.1 == Coercibility::None)) {
            return Err(Error::new(1271, "Illegal mix of collations for operation 'UNION'"));
        }
        c.nullable = arms.iter().any(|a| a.columns[n].nullable);
        (c.source, c.origin, c.handed) = (None, Origin::Alike, None);
    }
    *arms = std::mem::take(arms).into_iter().map(|a| a.cast_to(&columns, types)).collect::<Result<_, _>>()?;
    Ok(columns)
}

fn different_widths() -> Error {
    Error::new(1222, "The used SELECT statements have a different number of columns")
}

/// `t (a, b)`: other names for a query's columns.
pub(super) fn renamed(mut q: Query, names: &[Ident]) -> Result<Query, Error> {
    if !names.is_empty() {
        if names.len() != q.columns.len() {
            return Err(Error::new(1353, "In definition of view, derived table or common table expression, SELECT list and column names list have different column counts"));
        }
        for (c, n) in q.columns.iter_mut().zip(names) {
            c.name = n.name.clone();
        }
    }
    for (n, c) in q.columns.iter().enumerate() {
        if q.columns[..n].iter().any(|o| same_name(&o.name, &c.name)) {
            return Err(Error::new(1060, format!("Duplicate column name '{}'", c.name)));
        }
    }
    Ok(q)
}

/// A parameter where only an integer can be. The protocol's texts are read as one, and its doubles are when they have no
/// fraction (a driver that knows no integers sends them); `EXECUTE … USING` takes neither.
pub(super) fn whole(v: &Value, by: &str) -> Result<Value, Error> {
    let wrong = || Error::new(1210, format!("Incorrect arguments to {by}"));
    match v {
        Value::Int(_) | Value::UInt(_) | Value::Null => Ok(v.clone()),
        _ if by == "EXECUTE" => Err(wrong()),
        Value::Real(r) if *r >= 0.0 && r.fract() == 0.0 && *r < u64::MAX as f64 => Ok(Value::UInt(*r as u64)),
        Value::Bytes(b) => {
            let b = b.trim_ascii_start();
            let b = b.strip_prefix(b"+").unwrap_or(b);
            let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
            // One below 0 or past the end is as large as can be: all rows.
            let below = b.starts_with(b"-") && b[1..].iter().take_while(|c| c.is_ascii_digit()).any(|c| *c != b'0');
            Ok(Value::UInt(match std::str::from_utf8(&b[..digits]) {
                _ if below => u64::MAX,
                Ok("") => 0,
                Ok(n) => n.parse().unwrap_or(u64::MAX),
                Err(_) => 0,
            }))
        }
        _ => Err(wrong()),
    }
}

/// A parameter that whoever runs the statement gave no value: never a NULL, which nobody would notice.
pub(crate) fn unbound(by: &str) -> Error {
    Error::new(1210, format!("Incorrect arguments to {by}"))
}

/// The number of a LIMIT that is a parameter.
fn limit_of(v: &Value, by: &str) -> Result<u64, Error> {
    match whole(v, by)? {
        Value::Null => Ok(0),
        Value::UInt(n) => Ok(n),
        Value::Int(n) => u64::try_from(n).map_err(|_| Error::new(1690, format!("{} integer value is out of range in '{by}'", if by == "EXECUTE" { "unsigned" } else { "signed" }))),
        _ => unreachable!("an integer"),
    }
}

/// A bound LIMIT's number.
fn number(e: &Expr) -> Result<u64, Error> {
    match e.kind {
        ExprKind::Const(Value::Int(n)) => Ok(n.max(0) as u64),
        ExprKind::Const(Value::UInt(n)) => Ok(n),
        _ => Err(Error::unsupported("this expression in LIMIT")),
    }
}

/// Whether FOUND_ROWS() is all there are without the LIMIT.
pub(crate) fn counts(b: &QueryBody) -> bool {
    first(b).is_some_and(|(s, _)| s.options.calc_found_rows)
}

/// The first SELECT of a query, and whether it stands in parentheses that have clauses of their own.
fn first(b: &QueryBody) -> Option<(&ast::Select, bool)> {
    match b {
        QueryBody::Select(s) => Some((s, false)),
        QueryBody::SetOperation(s) => first(&s.first),
        QueryBody::Nested(q) => walk::deeper(|| first(&q.body)).map(|(s, _)| (s, true)),
        QueryBody::Values(_) | QueryBody::Table(_) => None,
    }
}

/// How many rows a LIMIT lets through and passes over, when it says so by itself.
pub(super) fn wanted(l: &Limit) -> f64 {
    let n = |e: &Expr| match e.kind {
        ExprKind::Const(Value::Int(n)) => n.max(0) as f64,
        ExprKind::Const(Value::UInt(n)) => n as f64,
        _ => 100.0,
    };
    n(&l.count) + l.offset.as_ref().map_or(0.0, n)
}

/// `ORDER BY 2`: a column's place, from 0.
fn position(e: &ast::Expr, width: usize, clause: &str) -> Result<Option<usize>, Error> {
    let ast::ExprKind::Literal(Literal::Int(n)) = e.kind else { return Ok(None) };
    match (n as usize).checked_sub(1).filter(|at| *at < width) {
        Some(at) => Ok(Some(at)),
        None => Err(Error::new(1054, format!("Unknown column '{n}' in '{clause}'"))),
    }
}

pub(super) fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e.kind {
        ExprKind::And(list) => list.into_iter().for_each(|e| conjuncts(e, out)),
        ExprKind::Const(Value::Int(1)) => {}
        _ => out.push(e),
    }
}

fn cant_group(name: &str) -> Error {
    Error::new(1056, format!("Can't group on '{name}'"))
}

fn nth(e: Fail, n: usize, list: &str) -> Fail {
    match e {
        Fail::Error(e) => Fail::Error(Error { message: e.message.replace(NTH, &format!("#{n} of {list}")), ..e }),
        missing => missing,
    }
}

/// Does a query read the table of this name? (In its own FROM, or a subquery's, whatever hides it.)
fn names_table(b: &QueryBody, name: &str) -> bool {
    match b {
        QueryBody::Table(t) => t.schema.is_none() && same_name(&t.name.name, name),
        QueryBody::Values(_) => false,
        QueryBody::Nested(q) => walk::deeper(|| names_table(&q.body, name)),
        QueryBody::SetOperation(s) => names_table(&s.first, name) || s.rest.iter().any(|a| names_table(&a.body, name)),
        QueryBody::Select(s) => s.from.iter().any(|t| walk::deeper(|| ref_names(t, name))),
    }
}

fn ref_names(t: &ast::TableRef, name: &str) -> bool {
    match &t.kind {
        TableRefKind::Table(t) => t.name.schema.is_none() && same_name(&t.name.name.name, name),
        TableRefKind::Derived { query, .. } => names_table(&query.body, name),
        TableRefKind::JsonTable(_) => false,
        TableRefKind::Join(j) => [&j.left, &j.right].into_iter().any(|t| walk::deeper(|| ref_names(t, name))),
        TableRefKind::List(l) => l.iter().any(|t| ref_names(t, name)),
    }
}
