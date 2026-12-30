//! Which columns a grouped query may name though they aren't in its GROUP BY: those that its keys decide (ONLY_FULL_GROUP_BY; the
//! reference manual, "Detection of Functional Dependence").
//!
//! What is known of a query's FROM and WHERE becomes rules: whoever knows these slots of a row knows those. A table's unique key
//! decides the table's columns, a column that is equal to another one or to a constant is decided by that. [`Rules::known`] begins
//! with the keys and goes on until no rule says more. A rule holds for every row there can be, so a column is never let through by
//! chance. Some that could be known are refused as there: `j = i + 1` with `GROUP BY i`, or a constant that was sent.
//!
//! **Known** is a column that is equal to itself in all rows of a group, in its own collation: 'x' and 'X' are one there, as they are
//! for GROUP BY. So a comparison that finds other texts equal says nothing of a text: `s = 5` is true of '5' and '05' ([`decides`]), and
//! what is made of a text isn't known with it ([`is_exact`]), but only with the row that it's in. (The server goes by any equality, and
//! answers one row's.)
//!
//! **Outer joins.** The columns of a side that may be missing are NULL where it is. Whether it is there is known once all is that
//! the join's condition reads of the other side, and has a number of its own, as a slot has. A rule about such a side needs that
//! number too, unless one of its own columns is never NULL there: then that column says it. If a condition further out isn't met
//! by a NULL of that side, the join is an inner one.
//!
//! **A query in FROM** brings its rules along ([`crate::plan::Query::rules`]), with numbers of their own for what is inside it. What it
//! reads of a query further out, or makes anew each time it runs, is the same for all of its rows and maybe another for its next run:
//! such a rule needs [`FAR`]. A LATERAL query runs for each row beside it, so there it needs the rows of all other tables as well.

use crate::plan::{Compare, Expr, ExprKind, Join, Subquery};
use crate::planner::{From, Item, Tree};
use mysql_types::compare::As;
use mysql_types::func::Volatility;
use mysql_types::{Collation, Kind, Type};
use std::collections::BTreeSet;
use std::ops::Range;

/// Common tables that each name the one before twice have twice its rules: a query with more brings none along, and its columns are
/// refused.
const MOST: usize = 5_000;
/// Each condition with a constant is looked for among those that were sent: with more of these none of them decides anything.
const SENT: usize = 100;
/// From here on: slots of the query around this one.
const AROUND: usize = usize::MAX / 2;
/// The same as long as the query runs once.
const FAR: usize = usize::MAX;

struct Rule {
    of: Vec<usize>,
    then: Range<usize>,
    /// It holds as it is on the side of an outer join that may be missing.
    sure: bool,
}

pub struct Rules {
    list: Vec<Rule>,
    /// Numbers taken so far: the slots, and what has none.
    width: usize,
    /// The tables' slots, and a number for each: its row is known. And the numbers of those that are joined.
    tables: Vec<(Range<usize>, usize)>,
    rows: Vec<usize>,
    /// Slots that a condition of WHERE doesn't take NULL in.
    never_null: BTreeSet<usize>,
    /// Of a query in FROM: the columns it answers, and that the whole row of it is known.
    columns: Range<usize>,
    row: usize,
    /// Any of those columns is known. What is the same in all of its rows is known then, and not before, as the server has it.
    some: usize,
    /// It isn't the same each time it runs.
    varies: bool,
    pub held: super::grown::Held,
}

impl std::fmt::Debug for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} rules", self.list.len())
    }
}

/// Where a join's condition holds.
#[derive(Clone, Copy)]
struct Side<'a> {
    /// The number that says whether it is there.
    there: usize,
    slots: &'a [Range<usize>],
}

impl Rules {
    /// `sent`: conditions whose constant isn't one that the statement says, but a parameter's or a variable's value. `local`: the
    /// session's time zone puts its clock back now and then.
    pub fn of(from: &From, sent: &[Expr], subqueries: &[Subquery], local: bool) -> Rules {
        let mut r = Rules { list: vec![], width: from.width, tables: vec![], rows: vec![], never_null: BTreeSet::new(), columns: 0..0, row: 0, some: 0, varies: false, held: Default::default() };
        // (Slots are counted as tables come, and the width is only written down at the end.)
        r.width = from.items.iter().map(|i| slots_of(i).end).max().unwrap_or(0).max(r.width);
        for i in &from.items {
            let row = r.number();
            r.tables.push((slots_of(i), row));
        }
        let mut b = Build { r, from, sent, subqueries, local };
        let mut never_null = BTreeSet::new();
        from.filter.iter().for_each(|e| refuses_null(e, &mut never_null));
        b.holds(&from.filter, None);
        if let Some(t) = &from.tree {
            b.tree(t, &never_null, None);
        }
        b.r.never_null = never_null;
        b.r
    }

    /// About so many bytes.
    pub fn size(&self) -> usize {
        self.list.iter().map(|r| size_of::<Rule>() + size_of_val(&r.of[..])).sum()
    }

    fn number(&mut self) -> usize {
        self.width += 1;
        self.width - 1
    }

    /// The row that a slot is in.
    fn row_of(&self, slot: usize) -> usize {
        self.tables.iter().find(|(s, _)| s.contains(&slot)).expect("a slot is a table's").1
    }

    /// All that is known where these keys are.
    pub fn known(&self, keys: &[Expr]) -> Vec<bool> {
        let mut known = vec![false; self.width];
        let mut new: Vec<usize> = vec![];
        let mut learn = |then: Range<usize>, new: &mut Vec<usize>| {
            for n in then {
                if !std::mem::replace(&mut known[n], true) {
                    new.push(n);
                }
            }
        };
        // Each rule waits for what it needs.
        let mut needs: Vec<usize> = Vec::with_capacity(self.list.len());
        let mut of: std::collections::HashMap<usize, Vec<usize>> = Default::default();
        for (at, r) in self.list.iter().enumerate() {
            let its: BTreeSet<usize> = r.of.iter().copied().filter(|n| *n < AROUND).collect();
            its.iter().for_each(|n| of.entry(*n).or_default().push(at));
            needs.push(its.len());
            if its.is_empty() {
                learn(r.then.clone(), &mut new);
            }
        }
        for k in keys {
            if let ExprKind::Slot(n) = k.kind {
                learn(n..n + 1, &mut new);
            }
        }
        while let Some(n) = new.pop() {
            for at in of.get(&n).into_iter().flatten() {
                needs[*at] -= 1;
                if needs[*at] == 0 {
                    learn(self.list[*at].then.clone(), &mut new);
                }
            }
        }
        known
    }

    /// The same query as a table in FROM: `exprs` are its columns, over its groups if it has some (`keys`). `varies`: it reads a query
    /// around it, or isn't the same each time.
    pub fn into_table(mut self, exprs: &[Expr], keys: Option<&[Expr]>, varies: bool, subqueries: &[Subquery]) -> Option<Rules> {
        self.varies = varies;
        self.columns = self.width..self.width + exprs.len();
        self.width = self.columns.end;
        (self.row, self.some) = (self.number(), self.number());
        let is_never_null = |r: &Rules, e: &Expr| matches!(e.kind, ExprKind::Slot(n) if !e.nullable || r.never_null.contains(&n));
        let all = |mut of: Vec<usize>, sure: bool, r: &mut Rules| {
            of.extend(varies.then_some(FAR));
            r.list.push(Rule { of: of.clone(), then: r.columns.clone(), sure });
            r.list.push(Rule { of, then: r.row..r.row + 1, sure });
        };
        // What an expression is made of decides it, and a column's copy the column too.
        let made = |r: &mut Rules, e: &Expr, its: usize| match e.kind {
            // (What a window function finds has a slot past all others: only the whole row decides it.)
            ExprKind::Slot(n) if n >= r.width => {}
            ExprKind::Slot(n) => {
                r.list.push(Rule { of: vec![n], then: its..its + 1, sure: true });
                r.list.push(Rule { of: vec![its], then: n..n + 1, sure: true });
            }
            _ if e.slots().iter().all(|n| *n < r.width) && !e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..)) && !is_exact(&e.ty)) && is_steady(e, subqueries) => {
                let sure = e.any(&mut |e| is_never_null(r, e));
                let as_one = is_only_case(e);
                let mut of = vec![];
                e.any(&mut |e| {
                    if let ExprKind::Slot(n) = e.kind {
                        of.push(if as_one || is_exact(&e.ty) { n } else { r.row_of(n) });
                    }
                    false
                });
                // (Of the row beside it alone: the server refuses it.)
                let is_beside = of.is_empty();
                reads_around(e, &mut of);
                if is_beside && !of.is_empty() {
                    return;
                }
                let rule = Rule { of, then: its..its + 1, sure };
                r.list.push(rule);
            }
            _ => {}
        };
        match keys {
            None => {
                let of = std::mem::take(&mut self.rows);
                let sure = !of.is_empty();
                all(of, sure, &mut self);
                for (e, its) in exprs.iter().zip(self.columns.clone()) {
                    made(&mut self, e, its);
                }
            }
            // One row.
            Some([]) => all(vec![], false, &mut self),
            Some(keys) => {
                let first = self.width;
                self.width += keys.len();
                for (n, k) in keys.iter().enumerate() {
                    made(&mut self, k, first + n);
                }
                let sure = keys.iter().any(|k| is_never_null(&self, k));
                all((first..first + keys.len()).collect(), sure, &mut self);
                for (e, its) in exprs.iter().zip(self.columns.clone()) {
                    if let ExprKind::Slot(n) = e.kind && n < keys.len() {
                        self.list.push(Rule { of: vec![first + n], then: its..its + 1, sure: true });
                        self.list.push(Rule { of: vec![its], then: first + n..first + n + 1, sure: true });
                    }
                }
            }
        }
        self.list.iter_mut().filter(|r| r.of.is_empty()).for_each(|r| r.of = vec![self.some]);
        let some = self.some..self.some + 1;
        self.list.extend(self.columns.clone().map(|its| Rule { of: vec![its], then: some.clone(), sure: true }));
        (self.list.len() <= MOST).then_some(self)
    }
}

struct Build<'a> {
    r: Rules,
    from: &'a From,
    sent: &'a [Expr],
    subqueries: &'a [Subquery],
    local: bool,
}

impl Build<'_> {
    /// `never_null`: slots in which a condition around this takes no NULL.
    fn tree(&mut self, t: &Tree, never_null: &BTreeSet<usize>, within: Option<Side>) {
        match t {
            Tree::Item(i) => self.item(*i, never_null, within),
            Tree::Join { left, right, kind, on } => {
                let mut here = never_null.clone();
                on.iter().for_each(|e| refuses_null(e, &mut here));
                let mut missing = vec![];
                self.tables(right, &mut missing);
                let is_of = |n: &usize| missing.iter().any(|s| s.contains(n));
                if *kind != Join::Left || never_null.iter().any(is_of) {
                    self.holds(on, within);
                    return crate::walk::deeper(|| {
                        self.tree(left, &here, within);
                        self.tree(right, &here, within);
                    });
                }
                let there = self.r.number();
                let (mut lateral, mut varies) = (false, false);
                self.of_queries(right, &mut lateral, &mut varies);
                if on.iter().all(|e| is_steady(e, self.subqueries) && !e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..)) && !is_exact(&e.ty))) {
                    let mut of = vec![];
                    on.iter().for_each(|e| each_slot(e, &mut |n, as_one| if !is_of(&n) { of.push(if as_one { n } else { self.r.row_of(n) }) }));
                    // (Where the other side is missing itself, this one is too if the condition takes no NULL from there.)
                    let mut refused = BTreeSet::new();
                    on.iter().for_each(|e| refuses_null(e, &mut refused));
                    let sure = of.iter().any(|n| refused.contains(n));
                    on.iter().for_each(|e| reads_around(e, &mut of));
                    of.extend((varies || lateral).then_some(FAR));
                    if lateral {
                        self.all_but(&is_of, &mut of);
                    }
                    self.rule(of, there..there + 1, sure && !lateral, within);
                }
                let side = Some(Side { there, slots: &missing });
                self.holds(on, side);
                crate::walk::deeper(|| {
                    self.tree(left, never_null, within);
                    self.tree(right, &here, side);
                });
            }
        }
    }

    fn tables(&self, t: &Tree, out: &mut Vec<Range<usize>>) {
        match t {
            Tree::Item(i) => out.push(slots_of(&self.from.items[*i])),
            Tree::Join { left, right, .. } => crate::walk::deeper(|| {
                self.tables(left, out);
                self.tables(right, out);
            }),
        }
    }

    /// The rows of all tables but for some.
    fn all_but(&self, is_of: &impl Fn(&usize) -> bool, of: &mut Vec<usize>) {
        of.extend(self.r.tables.iter().filter(|(slots, _)| !is_of(&slots.start)).map(|(_, row)| row));
    }

    /// Whether there is a LATERAL query on a side, and one that isn't the same each time.
    fn of_queries(&self, t: &Tree, lateral: &mut bool, varies: &mut bool) {
        match t {
            Tree::Item(i) => if let Item::Derived { query, lateral: is, .. } = &self.from.items[*i] {
                *lateral |= is;
                *varies |= query.rules.as_ref().is_none_or(|r| r.varies);
            },
            Tree::Join { left, right, .. } => crate::walk::deeper(|| {
                self.of_queries(left, lateral, varies);
                self.of_queries(right, lateral, varies);
            }),
        }
    }

    fn rule(&mut self, mut of: Vec<usize>, then: Range<usize>, sure: bool, within: Option<Side>) {
        if let (false, Some(s)) = (sure, within) {
            of.push(s.there);
        }
        self.r.list.push(Rule { of, then, sure });
    }

    /// Conditions that every row meets, or every row of a side that is there.
    fn holds(&mut self, conditions: &[Expr], within: Option<Side>) {
        let of_side = |n: &usize| within.is_none_or(|s| s.slots.iter().any(|r| r.contains(n)));
        for e in conditions {
            for (a, b, by) in equal(e) {
                for (a, b) in [(a, b), (b, a)] {
                    let ExprKind::Slot(then) = a.kind else { continue };
                    if !of_side(&then) || !decides(by, &a.ty, self.local) {
                        continue;
                    }
                    match b.kind {
                        ExprKind::Slot(n) if !is_as_one(by, &b.ty) => self.rule(vec![self.r.row_of(n)], then..then + 1, false, within),
                        ExprKind::Outer(..) if !is_as_one(by, &b.ty) => {}
                        ExprKind::Slot(n) => self.rule(vec![n], then..then + 1, of_side(&n), within),
                        ExprKind::Const(_) if self.sent.len() > SENT || self.sent.contains(e) => {}
                        ExprKind::Const(_) => self.rule(vec![], then..then + 1, false, within),
                        ExprKind::Outer(1, n) => self.rule(vec![AROUND + n], then..then + 1, false, within),
                        ExprKind::Outer(..) => self.rule(vec![FAR], then..then + 1, false, within),
                        _ => {}
                    }
                }
            }
        }
    }

    fn item(&mut self, i: usize, never_null: &BTreeSet<usize>, within: Option<Side>) {
        let (slots, row) = self.r.tables[i].clone();
        self.r.rows.push(row);
        match &self.from.items[i] {
            Item::Table { table, first_slot, .. } => {
                for i in table.indexes.iter().filter(|i| i.is_key()) {
                    let its = table.parts(i).iter().map(|p| {
                        let at = table.columns.iter().position(|c| c.id == p.column).filter(|_| p.prefix.is_none())?;
                        let slot = first_slot + at;
                        (!table.columns[at].nullable || never_null.contains(&slot)).then_some(slot)
                    }).collect::<Option<Vec<_>>>();
                    if let Some(its) = its {
                        self.rule(its.clone(), slots.clone(), true, within);
                        self.rule(its, row..row + 1, true, within);
                    }
                }
            }
            Item::Derived { query, lateral, .. } => match &query.rules {
                Some(inner) if self.r.list.len() + inner.list.len() <= 2 * MOST => {
                    let before = self.r.width;
                    self.r.width += inner.width;
                    let here = |n: usize| match n {
                        _ if inner.columns.contains(&n) => slots.start + n - inner.columns.start,
                        _ => before + n,
                    };
                    for r in inner.list.iter().filter(|r| r.sure || within.is_none() || r.of == [inner.some]) {
                        // (Only a LATERAL one reads the tables beside it. Of the others it's a query further out.)
                        let mut of: Vec<usize> = r.of.iter().map(|n| match *n {
                            n if n < AROUND => here(n),
                            n if n < FAR && *lateral => n - AROUND,
                            _ => FAR,
                        }).collect();
                        if *lateral && r.of.contains(&FAR) {
                            self.all_but(&|n| slots.contains(n), &mut of);
                        }
                        let then = here(r.then.start);
                        self.rule(of, then..then + r.then.len(), r.sure, within);
                    }
                    let its = here(inner.row);
                    self.rule(vec![its], row..row + 1, true, within);
                }
                _ => {}
            },
            Item::Working { .. } | Item::Rows { .. } => {}
        }
    }
}

pub(crate) fn slots_of(i: &Item) -> Range<usize> {
    match i {
        Item::Table { table, first_slot, .. } => *first_slot..first_slot + table.columns.len(),
        Item::Derived { slots, .. } | Item::Working { slots, .. } | Item::Rows { slots, .. } => slots.clone(),
    }
}

/// What a condition says is equal, neither of them NULL, and how that is asked.
fn equal(e: &Expr) -> Vec<(&Expr, &Expr, As)> {
    match &e.kind {
        ExprKind::Compare(Compare::Eq, a, b, by) => vec![(a, b, by.0.by)],
        ExprKind::CompareRows(Compare::Eq, pairs) => pairs.iter().map(|(a, b, by)| (a, b, by.0.by)).collect(),
        ExprKind::In(a, list, _) if list.len() == 1 => vec![(a, &list[0].0, list[0].1.0.by)],
        _ => vec![],
    }
}

/// Whether all values of a column that are equal to one thing, compared so, are equal to each other.
fn decides(by: As, column: &Type, local: bool) -> bool {
    let is_text = column.is_string() || matches!(column.kind, Kind::Enum | Kind::Set);
    match by {
        As::Null => true,
        As::Str(c) => is_text && (c == column.collation || is_by_bytes(c)),
        // (An ENUM and a SET have a number.)
        As::Int | As::Decimal => !column.is_string() && column.kind != Kind::Json,
        // (Two large numbers may be one as doubles.)
        As::Real => matches!(column.kind, Kind::TinyInt | Kind::SmallInt | Kind::MediumInt | Kind::Int | Kind::Year | Kind::Float | Kind::Double) || column.kind == Kind::Decimal && column.length <= 15,
        // (Two moments of a TIMESTAMP have one date and time when the clock is put back.)
        As::DateTime => column.is_temporal() && !(local && column.kind == Kind::Timestamp),
        As::Time => column.kind == Kind::Time,
        As::Year => column.kind == Kind::Year,
        As::Json => false,
    }
}

/// Whether a comparison takes all values that are equal in the column's own collation for one.
fn is_as_one(by: As, column: &Type) -> bool {
    is_exact(column) || matches!(by, As::Str(c) if c == column.collation)
}

/// No two texts are equal there. (`utf8mb4_bin` takes 'a' and 'a ' for one.)
fn is_by_bytes(c: Collation) -> bool {
    c.is_bin() && !c.pads()
}

/// Two that are equal are the same: a function finds the same of them.
fn is_exact(ty: &Type) -> bool {
    ty.kind != Kind::Json && (!ty.is_string() || is_by_bytes(ty.collation))
}

/// UPPER and LOWER of texts that are equal are equal as well.
fn is_only_case(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Call { function, args } if matches!(function.0.name(), "upper" | "lower")
        && matches!(args[0].kind, ExprKind::Slot(_)) && args[0].ty.collation == e.ty.collation)
}

/// The slots of a condition, and whether it says the same of all values that are equal there.
fn each_slot(e: &Expr, f: &mut impl FnMut(usize, bool)) {
    let mut within = |e: &Expr, by: As| _ = e.any(&mut |e| {
        if let ExprKind::Slot(n) = e.kind {
            f(n, is_as_one(by, &e.ty));
        }
        false
    });
    match &e.kind {
        ExprKind::Compare(_, a, b, by) => [a, b].into_iter().for_each(|e| within(e, if matches!(e.kind, ExprKind::Slot(_)) { by.0.by } else { As::Null })),
        _ => within(e, As::Null),
    }
}

/// The columns in which a condition takes no NULL.
fn refuses_null(e: &Expr, out: &mut BTreeSet<usize>) {
    let mut column = |e: &Expr| if let ExprKind::Slot(n) = e.kind { _ = out.insert(n) };
    match &e.kind {
        ExprKind::Slot(_) => column(e),
        ExprKind::Compare(op, a, b, _) if *op != Compare::NullSafeEq => [a, b].into_iter().for_each(|e| column(e)),
        ExprKind::CompareRows(Compare::Eq, pairs) => pairs.iter().for_each(|(a, b, _)| [a, b].into_iter().for_each(&mut column)),
        ExprKind::In(a, ..) | ExprKind::Holds(a, _) => column(a),
        ExprKind::Call { function, args } if function.0.name() == "like" => args[..2].iter().for_each(column),
        ExprKind::Not(inner) => match &inner.kind {
            ExprKind::IsNull(a) => column(a),
            // (What is NULL for a NULL is so with a NOT before it too.)
            ExprKind::Compare(..) | ExprKind::In(..) | ExprKind::Slot(_) | ExprKind::Call { .. } => refuses_null(inner, out),
            _ => {}
        },
        _ => {}
    }
}

/// What an expression reads of the queries around this one.
fn reads_around(e: &Expr, of: &mut Vec<usize>) {
    e.any(&mut |e| {
        if let ExprKind::Outer(up, n) = e.kind {
            of.push(if up == 1 { AROUND + n } else { FAR });
        }
        false
    });
}

/// It has one value wherever its columns, and those it reads around its query, have the same ones.
fn is_steady(e: &Expr, subqueries: &[Subquery]) -> bool {
    !e.any(&mut |e| match &e.kind {
        ExprKind::UserVar(_) | ExprKind::AssignUserVar(..) | ExprKind::Stored(..) | ExprKind::UserLock(..) | ExprKind::Match(..) => true,
        ExprKind::Scalar(n) | ExprKind::Exists(n) | ExprKind::Quantified { query: n, .. } => subqueries.get(*n).is_none_or(|q| !q.free || q.varying),
        ExprKind::Call { function, .. } => function.0.volatility() == Volatility::Volatile,
        _ => false,
    })
}
