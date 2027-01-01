//! Which digits a calculated number has where it is read. `1 / 3` shows 0.3333, and MySQL goes on with 0.333333333; so
//! `x = 0.3333` holds for one of them and not for the other, and a DOUBLE is given one of them or the other.
//!
//! What it writes into a table of its own on the way has the digits its column shows, everything else has all of them. That is
//! asked and answered in tests/compat/sql/query/calculated_digits.sql. A table of its own is, whatever is in the tables:
//!
//! - a derived table, a view or a common table that isn't made part of the query around it: [`Query::apart`], and where the
//!   binder says so (inside a subquery of a change; NO_MERGE). A condition of WHERE on it alone goes into it ([`move_in`]), and
//!   there compares all digits.
//! - the rows of a DISTINCT, of a UNION (whose column is a DECIMAL), of windows, and of INSERT … SELECT out of the table itself
//!   ([`Query::goes_into_columns`]); but not one row that is found by a whole key.
//! - the groups of GROUP BY where no index has their order ([`in_order`]); but without an aggregate, of a whole key of the only
//!   table and whatever else, each row is a group and stands in none.
//! - what rows are sorted by, and what window functions take: where these are written down (`exec`).
//!
//! What a subquery finds is such a table too, where MySQL finds it once and keeps it ([`Subquery::shown`]); the value beside it has
//! all its digits, but in a SELECT whose WHERE has the IN or EXISTS as a condition by itself: there MySQL joins the two, and both have
//! as many digits as either shows, unless the subquery has its own from a table that is apart or from an aggregate. It is kept
//!
//! - for IN, `= ANY`, NOT IN and `<> ALL`, where the subquery reads nothing of the row around it and is no UNION, and
//! - for IN and EXISTS that are a condition of WHERE by themselves, also where it does read that row by `its = around` alone, if it has no aggregate, HAVING or
//!   window function; but not where a
//!   whole unique key of a table in it is given (`IN (SELECT a / b FROM t WHERE t.id = …)`): that is a join, and all digits count.
//!
//! In an UPDATE or DELETE with an ORDER BY or a LIMIT it never is, nor for a value beside IN that reads no row: there, and in all
//! other places, it is asked anew for each row
//! and has all its digits. An ENUM or a SET beside its numbers goes by the same: its member's number beside what is kept, else the
//! number that its text says. (On tables of a few rows MySQL's plan may be another one, and with it the digits: docs/mysql.)
//!
//! [`Subquery::shown`]: crate::plan::Subquery::shown

use crate::plan::{Access, Aggregate, Compare, Expr, ExprKind, Join, Node, Op, Query, SetOp, Subquery, Written};
use crate::bind::depends::slots_of;
use crate::planner::{self, From, Item, Tree};
use mysql_types::agg::Kinds;
use mysql_types::types::NOT_FIXED;
use mysql_types::{Kind, Type, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

/// The expression with the digits that a column of it shows. (What isn't calculated has those already.)
pub fn as_shown(e: &mut Expr) {
    if e.ty.kind == Kind::Decimal && e.ty.scale != NOT_FIXED && matches!(e.kind, ExprKind::Call { .. } | ExprKind::Case { .. } | ExprKind::Switch { .. }) {
        let nothing = crate::typing::constant(Value::Null, e.ty.clone());
        let all = std::mem::replace(e, nothing);
        *e = Expr { ty: all.ty.clone(), nullable: all.nullable, strength: all.strength, kind: ExprKind::Cast(Box::new(all)) };
    }
}

/// The same beside `other`, which may show more digits.
pub fn as_shown_beside(e: &mut Expr, other: &Type) {
    if !(other.is_integer() || other.kind == Kind::Decimal && other.scale != NOT_FIXED) {
        return;
    }
    as_shown(e);
    if other.kind == Kind::Decimal && other.scale > e.ty.scale && matches!(e.kind, ExprKind::Cast(_)) {
        e.ty.length = (e.ty.length + (other.scale - e.ty.scale) as u32).min(65);
        e.ty.scale = other.scale;
    }
}

/// **Constants of a condition**, `IF(id > 0, 1 / 3, 5.5) IN (SELECT …)`. Where a condition is asked for each row, MySQL has put its constants into values of
/// their own before the first one, and what a choice hands on of them has the digits the choice shows. They have all of theirs where nothing is asked for
/// each row: where IN or NOT IN is made a join, and where all columns are known before that the left side reads. (There the subquery's have all of theirs
/// too.) `reads_only`: over a column with an index it's the plan's choice then, and all digits here.
pub fn keep_constants(from: &mut From, having: &mut [Expr], subqueries: &mut [Subquery], reads_only: bool) {
    // (Most statements have none, and pay nothing for this.)
    let is_in = |e: &Expr| matches!(&e.kind, ExprKind::Quantified { op: Compare::Eq, all: false, .. });
    if !from.conditions().into_iter().chain(&*having).any(|e| e.any(&mut |e| is_in(e))) {
        return;
    }
    let fixed = fixed(from, subqueries);
    let mut whole = vec![];
    let mut keep = |e: &mut Expr, by_plan: bool| e.change(&mut |e| if let ExprKind::Quantified { op: Compare::Eq, all: false, left, query, .. } = &mut e.kind {
        let s = &subqueries[*query];
        // (One that reads the row around it, and a UNION, have all digits in any case, and so has a left side that reads nothing.)
        let [(e, _)] = &mut left[..] else { return };
        let slots = e.slots();
        if !s.free || matches!(s.query.root.op, Op::Set { .. }) || slots.is_empty() {
            return;
        }
        if slots.iter().all(|s| fixed.contains(s)) {
            whole.push(*query);
        } else if !(by_plan && s.query.indexed) {
            as_chosen(e);
        }
    });
    let yes = Taken { yes: true, no: false, unknown: false };
    // (What only reads compares the shown digits of both sides in a join, whatever is known.)
    let nothing = BTreeSet::new();
    let known = if reads_only { &nothing } else { &fixed };
    from.conditions_mut().into_iter().for_each(|e| unless_joined(e, yes, (subqueries, known), &mut |e| keep(e, reads_only)));
    having.iter_mut().for_each(|e| keep(e, false));
    for n in whole {
        subqueries[n].shown = false;
        if subqueries[n].query.columns.iter().any(|c| c.ty.kind == Kind::Decimal) {
            with_all(Arc::make_mut(&mut subqueries[n].query), false);
        }
    }
}

/// By which answers of a condition a row is taken.
#[derive(Clone, Copy, PartialEq)]
struct Taken {
    yes: bool,
    no: bool,
    unknown: bool,
}

/// `then` for this condition, but for the parts of it that MySQL makes a join of: IN if it takes the row for yes, and NOT IN if it does for no and there's no
/// unknown (neither side can be NULL) or that is a yes too (`(… IN …) IS NOT TRUE`). Not over groups, nor of what is known before.
fn unless_joined(e: &mut Expr, taken: Taken, about: (&[Subquery], &BTreeSet<usize>), then: &mut impl FnMut(&mut Expr)) {
    let Taken { yes, no, unknown } = taken;
    let mut each = |e: &mut Expr, taken| crate::walk::deeper(|| unless_joined(e, taken, about, then));
    match &mut e.kind {
        ExprKind::Not(e) => return each(e, Taken { yes: no, no: yes, unknown }),
        ExprKind::IsTrue(e) => return each(e, Taken { yes, no, unknown: no }),
        ExprKind::IsFalse(e) => return each(e, Taken { yes: no, no: yes, unknown: no }),
        // All of them have to be so.
        ExprKind::And(l) if yes && !no && !unknown => return l.iter_mut().for_each(|e| each(e, taken)),
        ExprKind::Or(l) if no && !yes && !unknown => return Arc::make_mut(l).iter_mut().for_each(|e| each(e, taken)),
        ExprKind::Quantified { op: Compare::Eq, all: false, left, query, .. } => {
            let q = &about.0[*query].query;
            let is_known = left.iter().all(|(e, _)| e.slots().iter().all(|s| about.1.contains(s)));
            let is_never_null = left.iter().zip(&q.columns).all(|((e, _), c)| !e.nullable && !c.nullable);
            if !q.gathers && !is_known && if yes { !no && (!unknown || is_never_null) } else { no && (unknown || is_never_null) } {
                return;
            }
        }
        _ => {}
    }
    then(e)
}

/// The tables of a join that give one row, and MySQL knows it before its plan is made: it reads that row at once, and writes nothing of it into a table on
/// the way. (Asked for dates only: [`origin`]. Not that a table has just one row, which it counts.)
#[derive(Clone, Debug, Default)]
pub struct Settled {
    /// Their slots.
    of: Vec<Range<usize>>,
    /// They are all that there is.
    all: bool,
    /// And the slots of others that WHERE says the value of.
    slots: BTreeSet<usize>,
    /// STRAIGHT_JOIN: to DISTINCT they are like any other.
    straight: bool,
}

impl Settled {
    /// It reads nothing but these tables.
    fn has(&self, e: &Expr) -> bool {
        let slots = e.slots();
        !slots.is_empty() && slots.iter().all(|s| self.of.iter().any(|r| r.contains(s)))
    }
}

/// A table is one of them if a whole unique key of it is given, by what is known before or by others of them, whatever a subquery there does; and if it's made by a
/// query that gives one row. A side of a join that may be missing is, once all of the other side are.
pub fn settled(f: &From, subqueries: &[Subquery], straight: bool) -> Settled {
    // What is asked of all rows that are left, and what an EXISTS compares with them.
    let (asked, mut compared): (Vec<&Expr>, _) = (f.filter.iter().collect(), BTreeSet::new());
    for e in &f.filter {
        if let ExprKind::Exists(n) = e.kind {
            around(&subqueries[n].query.root, &mut compared);
        }
    }
    let mut out = Settled { straight, ..Settled::default() };
    let same = of_one_value(f);
    loop {
        let (mut items, mut on) = (vec![], f.filter.iter().collect());
        if let Some(t) = &f.tree {
            in_sight(f, t, (&asked, &compared), &out, &mut items, &mut on);
        }
        let before = (out.of.len(), out.slots.len());
        let is_known = |e: &Expr, out: &Settled| !varies(e) && (is_constant(e, subqueries)
            || e.slots().iter().all(|s| out.slots.contains(s)) && !e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..) | ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. })));
        let mut equal = vec![];
        on.into_iter().for_each(|e| equalities(e, &mut equal));
        equal.extend(same.iter().cloned());
        equal.retain(|(_, to, ..)| is_known(to, &out));
        out.slots.extend(equal.iter().map(|(slot, ..)| *slot));
        for item in items {
            let its = slots_of(item);
            let is_one = match item {
                _ if out.of.contains(&its) => false,
                Item::Table { table, first_slot, .. } => {
                    // (As an index can be asked for it: a text in another collation is no key. Nor is `<=> NULL`, which several rows may meet.)
                    let gives = |c: &crate::catalog::Column, at: usize| c.ty.to_type().is_ok_and(|ty| equal.iter().any(|(slot, to, by, null_safe)| {
                        *slot == first_slot + at && !(*null_safe && c.nullable && to.nullable)
                            && (planner::same_order(by.0.by, &ty, to) == Some(true) || by.0.by == mysql_types::compare::As::DateTime && ty.has_date() && to.ty.has_date())
                    }));
                    let has = |id: u32| table.columns.iter().enumerate().any(|(at, c)| c.id == id && gives(c, at));
                    table.indexes.iter().any(|i| i.is_key() && table.parts(i).iter().all(|p| has(p.column)))
                }
                Item::Derived { query, lateral: false, .. } => is_alone(&query.root, &query.settled),
                _ => false,
            };
            if is_one {
                out.slots.extend(its.clone());
                out.of.push(its);
            }
        }
        if (out.of.len(), out.slots.len()) == before {
            out.all = joined(f).into_iter().all(|i| out.of.contains(&slots_of(i)));
            return out;
        }
    }
}

type Equal<'e> = (usize, &'e Expr, &'e crate::plan::By, bool);

/// What slots are equal to where the condition holds, how that is compared, and whether by `<=>`.
fn equalities<'e>(e: &'e Expr, out: &mut Vec<Equal<'e>>) {
    let mut pair = |a: &'e Expr, b: &'e Expr, by: &'e crate::plan::By, null_safe: bool| {
        for (a, b) in [(a, b), (b, a)] {
            if let ExprKind::Slot(n) = a.kind {
                out.push((n, b, by, null_safe));
            }
        }
    };
    match &e.kind {
        ExprKind::Compare(op @ (Compare::Eq | Compare::NullSafeEq), a, b, by) => pair(a, b, by, *op == Compare::NullSafeEq),
        ExprKind::CompareRows(op @ (Compare::Eq | Compare::NullSafeEq), pairs) => pairs.iter().for_each(|(a, b, by)| pair(a, b, by, *op == Compare::NullSafeEq)),
        ExprKind::In(a, list, _) if list.len() == 1 => pair(a, &list[0].0, &list[0].1, false),
        ExprKind::Holds(a, of) => if let [(Compare::Ge, l, by), (Compare::Le, h, _)] = &of[..] && l == h { pair(a, l, by, false) },
        ExprKind::And(l) => l.iter().for_each(|e| crate::walk::deeper(|| equalities(e, out))),
        ExprKind::Or(l) if l.windows(2).all(|two| two[0] == two[1]) => if let Some(e) = l.first() { crate::walk::deeper(|| equalities(e, out)) },
        _ => {}
    }
}

/// `id BETWEEN 4 AND 4` is `id >= 4 AND id <= 4` in WHERE.
fn of_one_value(f: &From) -> Vec<Equal<'_>> {
    let mut least: Vec<(usize, &Expr)> = vec![];
    let mut out = vec![];
    for e in &f.filter {
        let ExprKind::Compare(op, a, b, by) = &e.kind else { continue };
        let ExprKind::Slot(n) = a.kind else { continue };
        match op {
            Compare::Ge => least.push((n, b)),
            Compare::Le if least.iter().any(|(slot, l)| *slot == n && **l == **b) => out.push((n, &**b, by, false)),
            _ => {}
        }
    }
    out
}

/// The tables of this part of a join whose rows aren't missing for all that is known, and what is asked of them. Whether all of it is settled.
fn in_sight<'f>(f: &'f From, t: &'f Tree, (asked, compared): (&[&'f Expr], &BTreeSet<usize>), known: &Settled, items: &mut Vec<&'f Item>, on: &mut Vec<&'f Expr>) -> bool {
    match t {
        Tree::Item(i) => f.items.get(*i).is_none_or(|i| {
            items.push(i);
            known.of.contains(&slots_of(i))
        }),
        Tree::Join { left, right, kind, on: its } => crate::walk::deeper(|| {
            // (No row that misses what an inner join asks for is left after it.)
            let asked = if *kind == Join::Inner { [asked, &its.iter().collect::<Vec<_>>()].concat() } else { asked.to_vec() };
            let is_settled = in_sight(f, left, (&asked, compared), known, items, on);
            let (mut others, mut theirs) = (vec![], vec![]);
            let all = in_sight(f, right, (&asked, compared), known, &mut others, &mut theirs);
            // (None is missing where WHERE asks for one of its values. And MySQL doesn't look into a join in brackets there.)
            let isnt_missing = |its: &Range<usize>| compared.range(its.clone()).next().is_some() || asked.iter().any(|e| rejects(e, its));
            let is_there = *kind == Join::Inner || others.iter().any(|i| isnt_missing(&slots_of(i)));
            if is_there || is_settled && matches!(**right, Tree::Item(_)) {
                items.extend(others);
                on.extend(theirs);
                on.extend(its);
            }
            is_settled && all
        }),
    }
}

/// It isn't true of a row that has nothing but NULL in these slots.
fn rejects(e: &Expr, its: &Range<usize>) -> bool {
    match &e.kind {
        ExprKind::Or(l) => l.iter().all(|e| crate::walk::deeper(|| rejects(e, its))),
        ExprKind::And(l) => l.iter().any(|e| crate::walk::deeper(|| rejects(e, its))),
        _ => {
            let mut out = BTreeSet::new();
            planner::rejects(e, &mut out);
            out.range(its.clone()).next().is_some()
        }
    }
}

/// The slots of the row around it that an EXISTS compares with something.
fn around(n: &Node, out: &mut BTreeSet<usize>) {
    let slot = |e: &Expr| if let ExprKind::Outer(1, n) = e.kind { Some(n) } else { None };
    let compared = |on: &[Expr], out: &mut BTreeSet<usize>| for e in on {
        if let ExprKind::Compare(op, a, b, _) = &e.kind && *op != Compare::NullSafeEq {
            out.extend([a, b].into_iter().filter_map(|e| slot(e)));
        }
    };
    crate::walk::deeper(|| match &n.op {
        Op::Scan(s) => {
            compared(&s.filter, out);
            match &s.access {
                Access::Points(keys) if keys.len() == 1 => out.extend(keys[0].iter().filter_map(slot)),
                Access::Ranges(of) if of.len() == 1 && !of[0].null_safe.contains(&true) => out.extend(of[0].prefix.iter().filter_map(slot)),
                _ => {}
            }
        }
        Op::Filter { input, on, .. } => {
            compared(on, out);
            around(input, out);
        }
        Op::Project { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Distinct { input, .. } => around(input, out),
        _ => {}
    })
}

/// It may be another value each time it's asked for.
fn varies(e: &Expr) -> bool {
    e.any(&mut |e| match &e.kind {
        ExprKind::Stored(..) | ExprKind::AssignUserVar(..) => true,
        ExprKind::Call { function, .. } => function.0.volatility() == mysql_types::func::Volatility::Volatile,
        _ => false,
    })
}

/// Whether the groups by these are written into a table, where [`in_order`] says that they are: not if it's known what each of these is, and nobody knows
/// where an index of any table begins with them, as MySQL's plan may lead with that one.
pub fn are_written(f: &From, keys: &[Expr], known: &Settled) -> Written {
    let has_order = |i: &Item| matches!(i, Item::Table { table, first_slot, .. } if begins_with(table, *first_slot, keys, |_| true));
    match () {
        _ if keys.iter().all(|k| is_same(k) || !k.slots().is_empty() && k.slots().iter().all(|s| known.slots.contains(s))) => Written::No,
        _ if joined(f).into_iter().any(has_order) => Written::Unsure,
        _ => Written::Yes,
    }
}

/// It's the same in every row, and reads none.
fn is_same(e: &Expr) -> bool {
    !varies(e) && !e.any(&mut |e| matches!(e.kind, ExprKind::Slot(_) | ExprKind::Outer(..) | ExprKind::Scalar(_)))
}

/// Where a date or a time comes from: a YEAR and a whole number ask, and take another of each ([`Type::stored`], [`Type::dated`]).
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    /// It stands in a table as it is, of the database or of MySQL's own on the way.
    Stored,
    /// IF, MAX, a subquery and the like hand it on.
    Handed,
    /// It's written, or a function's, or nobody knows.
    Made,
}

fn origin(e: &Expr, input: &Node, known: &Settled) -> Origin {
    match e.kind {
        ExprKind::Slot(s) => of_slot(s, input, known).unwrap_or(Origin::Made),
        ExprKind::Outer(..) => Origin::Stored,
        // (As MAX is.)
        ExprKind::Call { ref function, .. } if function.0.name() == "any_value" => of_groups_in(input, known).unwrap_or(Origin::Handed),
        _ if crate::typing::hands_a_date_on(e) => Origin::Handed,
        _ => Origin::Made,
    }
}

/// What the groups of these rows give of a value that is one for all of a group. `None`: there are none.
fn of_groups_in(n: &Node, known: &Settled) -> Option<Origin> {
    match &n.op {
        Op::Filter { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => of_groups_in(input, known),
        Op::Aggregate { input, keys, aggregates, rollup, shown, written } => {
            let sorts = aggregates.iter().any(|a| a.distinct || a.func.as_ref().is_some_and(|f| matches!(f.0.kind, Kinds::GroupConcat | Kinds::JsonArray | Kinds::JsonObject)));
            Some(match () {
                _ if keys.is_empty() || *rollup || *written == Written::No || is_alone(input, known) => Origin::Handed,
                _ if *shown && *written == Written::Yes => Origin::Stored,
                _ if sorts => Origin::Handed,
                // (An index has the order of the groups. MySQL may still write them into a table.)
                _ => Origin::Made,
            })
        }
        _ => None,
    }
}

/// There is one row at most, and MySQL knows it before it reads any: it writes that one nowhere.
fn is_alone(n: &Node, known: &Settled) -> bool {
    let is_one = |l: &crate::plan::Limit| l.offset.is_none() && matches!(l.count.kind, ExprKind::Const(Value::UInt(0 | 1) | Value::Int(0 | 1)));
    match &n.op {
        // (A UNION is written first, whatever its LIMIT.)
        Op::Limit { input, limit } | Op::Sort { input, top: Some(limit), .. } => is_one(limit) && !is_union(input) || is_alone(input, known),
        Op::Filter { input, .. } | Op::Sort { input, .. } | Op::Project { input, .. } | Op::Distinct { input, .. } | Op::Window { input, .. } => is_alone(input, known),
        Op::Aggregate { input, keys, rollup, written, .. } => keys.is_empty() || !rollup && (*written == Written::No || keys.iter().all(is_same) || is_alone(input, known)),
        // (`VALUES ROW(1)`)
        Op::Set { first, rest } => rest.is_empty() && is_alone(&first.root, &first.settled),
        Op::Recursive { .. } => false,
        _ => known.all || n.is_one_row(),
    }
}

fn is_union(n: &Node) -> bool {
    match &n.op {
        Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Project { input, .. } => is_union(input),
        Op::Set { .. } => true,
        _ => false,
    }
}

fn of_column(query: &Query, n: usize) -> Origin {
    match &query.root.op {
        Op::Project { input, exprs } => exprs.get(n).map_or(Origin::Made, |e| origin(e, input, &query.settled)),
        _ => Origin::Made,
    }
}

/// `None`: the slot isn't one of these tables'.
fn of_slot(slot: usize, n: &Node, known: &Settled) -> Option<Origin> {
    match &n.op {
        Op::Filter { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => of_slot(slot, input, known),
        Op::Scan(s) => (s.first_slot..s.first_slot + s.table.columns.len()).contains(&slot).then_some(Origin::Stored),
        // (A LATERAL is always apart here. In MySQL it's a part of the query around it, where it can be.)
        Op::Derived { slots, query, lateral: true, .. } if !query.apart => slots.contains(&slot).then(|| of_column(query, slot - slots.start)),
        Op::Rows { slots, .. } | Op::Working { slots, .. } | Op::Derived { slots, shown: true, .. } => slots.contains(&slot).then_some(Origin::Stored),
        // (MySQL has made it a part of the query around it.)
        Op::Derived { slots, query, shown: false, .. } => slots.contains(&slot).then(|| of_column(query, slot - slots.start)),
        Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => crate::walk::deeper(|| of_slot(slot, left, known).or_else(|| of_slot(slot, right, known))),
        // (It's asked for one row, else all that windows look at is in a table.)
        Op::Window { input, .. } => of_slot(slot, input, known).or(Some(Origin::Handed)),
        Op::Aggregate { input, keys, aggregates, rollup, .. } => {
            let of_groups = of_groups_in(n, known)?;
            Some(match keys.get(slot) {
                // (What is the same in every row is written nowhere on the way.)
                Some(k) if is_same(k) || known.has(k) => origin(k, input, known),
                _ if of_groups == Origin::Stored => of_groups,
                Some(_) if *rollup => Origin::Handed,
                Some(k) => origin(k, input, known),
                None => match aggregates.get(slot - keys.len())? {
                    // A column beside the groups.
                    a if a.func.is_none() => a.args.first().map_or(Origin::Made, |e| origin(e, input, known)),
                    _ => of_groups,
                },
            })
        }
        _ => None,
    }
}

/// The slots whose values are known before a row is read: those that are equal to a constant or to another one of these, and all of a table once they have a
/// whole unique key of it, or if it has one row.
fn fixed(f: &From, subqueries: &[Subquery]) -> BTreeSet<usize> {
    // The tables' slots. Of a side that may be missing its own condition only fixes its own. (None is missing where WHERE asks for one of its values.)
    type Its = Vec<Range<usize>>;
    let is_of = |its: &Its, slot: usize| its.iter().any(|r| r.contains(&slot));
    fn given<'f>(f: &'f From, t: &'f Tree, asked: &BTreeSet<usize>, out: &mut Vec<(&'f Expr, Option<Its>)>) -> Its {
        match t {
            Tree::Item(i) => f.items.get(*i).map(slots_of).into_iter().collect(),
            Tree::Join { left, right, kind, on } => crate::walk::deeper(|| {
                let (mut all, its) = (given(f, left, asked, out), given(f, right, asked, out));
                let only = *kind == Join::Left && !its.iter().any(|r| asked.range(r.clone()).next().is_some());
                out.extend(on.iter().map(|e| (e, only.then(|| its.clone()))));
                all.extend(its);
                all
            }),
        }
    }
    let asked: BTreeSet<usize> = f.filter.iter().flat_map(equal_to).map(|(n, _)| n).collect();
    let mut conditions: Vec<(&Expr, Option<Its>)> = f.filter.iter().map(|e| (e, None)).collect();
    f.tree.iter().for_each(|t| drop(given(f, t, &asked, &mut conditions)));
    // Each equality is looked at once: a constant is a beginning, and another slot leads on from there.
    let (mut new, mut leads): (Vec<usize>, BTreeMap<usize, Vec<usize>>) = Default::default();
    for (e, only) in &conditions {
        for (slot, to) in equal_to(e) {
            match to.kind {
                _ if only.as_ref().is_some_and(|o| !is_of(o, slot)) => {}
                ExprKind::Slot(n) => leads.entry(n).or_default().push(slot),
                _ if is_known_before(to, subqueries) => new.push(slot),
                _ => {}
            }
        }
    }
    // (`id BETWEEN 4 AND 4` is `id >= 4 AND id <= 4` here.)
    let mut least = BTreeMap::new();
    for e in &f.filter {
        let ExprKind::Compare(op, a, b, _) = &e.kind else { continue };
        let (ExprKind::Slot(n), ExprKind::Const(v)) = (&a.kind, &b.kind) else { continue };
        if *op == Compare::Ge {
            least.entry(*n).or_insert(v);
        } else if *op == Compare::Le && least.get(n) == Some(&v) {
            new.push(*n);
        }
    }
    // A table with one row, and one of which a whole unique key is known.
    let mut keys: Vec<(Range<usize>, Vec<usize>)> = vec![];
    for i in joined(f) {
        let Item::Table { table, first_slot, .. } = i else { continue };
        if table.stats.as_ref().is_some_and(|s| s.rows == 1) {
            new.extend(slots_of(i));
        }
        let slot = |id: u32| table.columns.iter().position(|c| c.id == id).map(|at| first_slot + at);
        for k in table.indexes.iter().filter(|k| k.is_key() && table.parts(k).iter().all(|p| p.prefix.is_none())) {
            keys.push((slots_of(i), table.parts(k).iter().filter_map(|p| slot(p.column)).collect()));
        }
    }
    let mut fixed = BTreeSet::new();
    while let Some(n) = new.pop() {
        if !fixed.insert(n) {
            continue;
        }
        new.extend(leads.remove(&n).unwrap_or_default());
        let is_whole = |key: &[usize]| key.contains(&n) && key.iter().all(|s| fixed.contains(s));
        if let Some(its) = keys.iter().find(|(_, key)| is_whole(key)).map(|(its, _)| its.clone()) {
            keys.retain(|(of, _)| *of != its);
            new.extend(its);
        }
    }
    fixed
}

/// A slot and what it is equal to where the condition holds.
fn equal_to(e: &Expr) -> Vec<(usize, &Expr)> {
    let pair = |a: &Expr| if let ExprKind::Slot(n) = a.kind { Some(n) } else { None };
    match &e.kind {
        ExprKind::Compare(Compare::Eq | Compare::NullSafeEq, a, b, _) => [(a, b), (b, a)].into_iter().filter_map(|(a, b)| Some((pair(a)?, &**b))).collect(),
        ExprKind::In(a, list, _) => match &list[..] {
            [(b, _)] => pair(a).map(|n| (n, b)).into_iter().collect(),
            _ => vec![],
        },
        // BETWEEN one and the same, and the same condition twice.
        ExprKind::Holds(a, of) => match &of[..] {
            [(_, l, _), (_, h, _)] if l == h => pair(a).map(|n| (n, l)).into_iter().collect(),
            _ => vec![],
        },
        ExprKind::And(l) => l.iter().flat_map(|e| crate::walk::deeper(|| equal_to(e))).collect(),
        ExprKind::Or(l) if l.windows(2).all(|two| two[0] == two[1]) => l.first().map_or_else(Vec::new, |e| crate::walk::deeper(|| equal_to(e))),
        _ => vec![],
    }
}

/// The same for every row, and known before the first.
fn is_known_before(e: &Expr, subqueries: &[Subquery]) -> bool {
    !e.any(&mut |e| match &e.kind {
        ExprKind::Scalar(n) => !(subqueries[*n].free && !subqueries[*n].query.gathers && subqueries[*n].query.root.rows <= 1.0),
        ExprKind::Slot(_) | ExprKind::Outer(..) | ExprKind::Exists(_) | ExprKind::Quantified { .. } | ExprKind::Stored(..) | ExprKind::AssignUserVar(..) => true,
        _ => false,
    })
}

/// A choice whose constants have the digits that it shows itself; anything else as it is.
fn as_chosen(e: &mut Expr) {
    if e.ty.kind == Kind::Decimal && e.ty.scale != NOT_FIXED {
        cut_constants(e, e.ty.scale);
    }
}

fn cut_constants(e: &mut Expr, scale: u8) {
    let of = |e: &mut Expr| match &mut e.kind {
        ExprKind::Const(Value::Decimal(d)) if d.scale() > scale => *d = d.round(scale).unwrap_or(*d),
        _ => crate::walk::deeper(|| cut_constants(e, scale)),
    };
    match &mut e.kind {
        ExprKind::Call { function, args } => match function.0.name() {
            "if" => args.iter_mut().skip(1).for_each(of),
            "coalesce" | "ifnull" | "greatest" | "least" => args.iter_mut().for_each(of),
            _ => {}
        },
        ExprKind::Case { whens, otherwise } => whens.iter_mut().map(|w| &mut w.1).chain(otherwise.as_deref_mut()).for_each(of),
        ExprKind::Switch { whens, otherwise, .. } => whens.iter_mut().map(|w| &mut w.2).chain(otherwise.as_deref_mut()).for_each(of),
        _ => {}
    }
}

/// How MySQL finds the rows of IN or EXISTS that is a condition by itself.
#[derive(Clone, Copy, PartialEq)]
pub enum Found {
    /// It keeps what the subquery finds, as that shows.
    Kept,
    /// The same in a SELECT, whose own value shows its digits too ([`as_shown_beside`]).
    Both,
    /// A SELECT joins the two, by as many digits as the wider shows.
    Joined,
}

/// `EXISTS (SELECT … WHERE its = around)` is `around IN (SELECT its …)`, for each such condition of it.
pub fn of_exists(filter: &mut [Expr], found: Found) {
    let around = |e: &Expr| e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..) | ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. }));
    for c in filter {
        let ExprKind::Compare(crate::plan::Compare::Eq, a, b, _) = &mut c.kind else { continue };
        let (outer, its) = match (around(a), around(b)) {
            (true, false) => (a, b),
            (false, true) => (b, a),
            _ => continue,
        };
        let shows = its.ty.clone();
        match found {
            Found::Joined => as_shown_beside(its, &outer.ty),
            _ => as_shown(its),
        }
        if found != Found::Kept {
            as_shown_beside(outer, &shows);
        }
    }
}

/// It reads the row around it by something else than `its = around`. MySQL can't keep what it finds then. (A condition on that row alone it
/// takes out of the subquery.)
pub fn reads_otherwise(f: &From) -> bool {
    let outer = |e: &Expr| e.any(&mut |e| matches!(e.kind, ExprKind::Outer(..)));
    let sides = |a: &Expr, b: &Expr| outer(a) && a.slots().is_empty() && !outer(b);
    f.conditions().into_iter().any(|c| outer(c) && !c.slots().is_empty() && !matches!(&c.kind, ExprKind::Compare(crate::plan::Compare::Eq, a, b, _) if sides(a, b) || sides(b, a)))
}

/// Its slots are columns of tables, as they are stored: none is calculated.
pub fn are_stored(n: &Node) -> bool {
    match &n.op {
        Op::Scan(_) | Op::Derived { shown: true, .. } => true,
        Op::Filter { input, .. } => are_stored(input),
        Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => crate::walk::deeper(|| are_stored(left) && are_stored(right)),
        _ => false,
    }
}

fn write_nothing(n: &mut Node) {
    if let Op::Distinct { input, .. } = &n.op {
        *n = Node::clone(input);
    }
    // (Nor for groups without an aggregate, whose rows are their keys.)
    if let Op::Project { input, .. } = &mut n.op {
        let input = if let Op::Filter { input, .. } = &mut Arc::make_mut(input).op { input } else { input };
        if let Op::Aggregate { input: rows, keys, aggregates, rollup: false, .. } = &input.op && aggregates.is_empty() {
            *input = Arc::new(planner::project(Node::clone(rows), keys.clone()));
        } else if let Op::Aggregate { aggregates, rollup: false, shown, .. } = &mut Arc::make_mut(input).op && aggregates.iter().all(|a| a.func.is_none()) {
            // (Its columns beside the keys, one row's of each group.)
            *shown = false;
        }
    }
}

/// What a subquery finds that is asked anew for each row has all its digits: nothing is written down for a DISTINCT or a UNION, each
/// row is compared by itself, and nothing is grouped. (That a value comes twice makes no difference to IN.) `further`: what is compared
/// with it goes into a derived table there too, unless that is apart for a reason of its own.
pub fn with_all(query: &mut Query, further: bool) {
    write_nothing(&mut query.root);
    if further && let Op::Project { input, exprs } = &mut query.root.op && matches!(exprs[0].kind, ExprKind::Slot(_)) {
        let input = if let Op::Filter { input, .. } = &mut Arc::make_mut(input).op { input } else { input };
        if let Op::Derived { query, shown, .. } = &mut Arc::make_mut(input).op && (!query.apart || takes_conditions(query)) {
            *shown = false;
            crate::walk::deeper(|| with_all(Arc::make_mut(query), true));
        }
    }
    let Op::Set { first, rest } = &mut query.root.op else { return };
    if rest.iter().any(|(op, ..)| *op != SetOp::Union) {
        return;
    }
    rest.iter_mut().for_each(|(_, all, _)| *all = true);
    for arm in std::iter::once(first).chain(rest.iter_mut().map(|(_, _, q)| q)) {
        let arm = Arc::make_mut(arm);
        crate::walk::deeper(|| with_all(arm, further));
        // An arm that is made to fit the others.
        if let Op::Project { input, exprs } = &mut arm.root.op && matches!(input.op, Op::Project { .. } | Op::Distinct { .. }) {
            write_nothing(Arc::make_mut(input));
            // (Nor is it cut to a column of texts.)
            for e in exprs.iter_mut().filter(|e| e.ty.is_string()) {
                if let ExprKind::Call { function, args } = &e.kind && function.0.name() == "left" && matches!(&args[0].kind, ExprKind::Cast(its) if its.ty.kind == Kind::Decimal && matches!(its.kind, ExprKind::Slot(_))) {
                    *e = args[0].clone();
                }
            }
            for e in exprs.iter_mut().filter(|e| e.ty.kind == Kind::Decimal) {
                if let ExprKind::Cast(its) = &e.kind && its.ty.kind == Kind::Decimal && matches!(its.kind, ExprKind::Slot(_)) {
                    *e = Expr::clone(its);
                }
            }
        }
        arm.columns.iter_mut().filter(|c| c.ty.kind == Kind::Decimal).for_each(|c| c.ty.scale = NOT_FIXED);
    }
}

/// MySQL asks `constant = column` inside this derived table, before anything of it is written down: not where that would find other rows, with a
/// LIMIT, over a window or of a group's aggregate, and not of a UNION whose arms aren't all DECIMALs.
fn takes_conditions(query: &Query) -> bool {
    let root = if let Op::Distinct { input, .. } = &query.root.op { input } else { &query.root };
    match &root.op {
        Op::Project { input, exprs } => {
            let of_decimals = !matches!(&exprs[0].kind, ExprKind::Cast(its) if its.ty.kind != Kind::Decimal);
            let input = if let Op::Filter { input, .. } = &input.op { input } else { input };
            of_decimals && match &input.op {
                Op::Aggregate { keys, aggregates, .. } => keys.is_empty() || aggregates.iter().all(|a| a.func.is_none()),
                Op::Window { .. } | Op::Limit { .. } | Op::Sort { .. } => false,
                _ => true,
            }
        }
        Op::Set { first, rest } => rest.iter().all(|(op, _, q)| *op == SetOp::Union && crate::walk::deeper(|| takes_conditions(q))) && takes_conditions(first),
        _ => false,
    }
}

/// What a subquery finds is a column of a table that is apart.
pub fn is_from_apart(query: &Query) -> bool {
    fn has(n: &Node, slot: usize) -> bool {
        match &n.op {
            Op::Derived { slots, .. } => slots.contains(&slot),
            Op::Filter { input, .. } => has(input, slot),
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => crate::walk::deeper(|| has(left, slot) || has(right, slot)),
            _ => false,
        }
    }
    let root = if let Op::Distinct { input, .. } = &query.root.op { input } else { &query.root };
    matches!(&root.op, Op::Project { input, exprs } if matches!(exprs[0].kind, ExprKind::Slot(s) if has(input, s)))
}

/// WHERE gives a whole unique key of one of its tables, by constants or by the row around it.
pub fn is_by_key(f: &From) -> bool {
    joined(f).iter().any(|i| {
        let Item::Table { table, first_slot, .. } = i else { return false };
        let named = |id: u32| table.columns.iter().position(|c| c.id == id).is_some_and(|at| f.filter.iter().any(|c| {
            let ExprKind::Compare(crate::plan::Compare::Eq, a, b, _) = &c.kind else { return false };
            [(a, b), (b, a)].iter().any(|(a, b)| a.kind == ExprKind::Slot(first_slot + at) && b.slots().is_empty())
        }));
        table.indexes.iter().any(|i| i.is_key() && table.parts(i).iter().all(|p| p.prefix.is_none() && named(p.column)))
    })
}

/// Whether the select list alone keeps a query from being made part of the one around it.
pub fn stays_apart(list: &[Expr]) -> bool {
    list.iter().any(|e| e.any(&mut |e| matches!(e.kind, ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. } | ExprKind::AssignUserVar(..))))
}

/// The tables that are joined, from the left. (Among `items` are those too whose own tables were taken in for them.)
fn joined(f: &From) -> Vec<&Item> {
    fn of<'f>(f: &'f From, t: &Tree, out: &mut Vec<&'f Item>) {
        match t {
            Tree::Item(i) => out.extend(f.items.get(*i)),
            Tree::Join { left, right, .. } => crate::walk::deeper(|| {
                of(f, left, out);
                of(f, right, out);
            }),
        }
    }
    let mut out = Vec::new();
    f.tree.iter().for_each(|t| of(f, t, &mut out));
    out
}

/// The rows are read in the order of their groups: an index of the first table begins with what they are grouped by, named in
/// that order. (MySQL's plan may lead with another table, or read an index that WHERE asks for.)
pub fn in_order(f: &From, keys: &[Expr]) -> bool {
    let Some(Item::Table { table, first_slot, hints, .. }) = joined(f).first() else { return false };
    begins_with(table, *first_slot, keys, |n| planner::usable(table, n, hints))
}

/// An index of the table, of those that are asked for, begins with these.
fn begins_with(table: &crate::catalog::Table, first_slot: usize, keys: &[Expr], usable: impl Fn(usize) -> bool) -> bool {
    let is = |id: u32, k: &Expr| table.columns.iter().position(|c| c.id == id).is_some_and(|at| k.kind == ExprKind::Slot(first_slot + at));
    (0..table.indexes.len()).filter(|n| usable(*n)).any(|n| {
        let parts = table.parts(&table.indexes[n]);
        parts.len() >= keys.len() && parts.iter().zip(keys).all(|(p, k)| p.prefix.is_none() && is(p.column, k))
    })
}

/// DISTINCT of rows that are never the same: all that they are grouped by is among them, or there is one group; or without
/// groups a key of the only table.
pub fn never_twice(f: &From, list: &[Expr], groups: Option<usize>) -> bool {
    if let Some(keys) = groups {
        return (0..keys).all(|n| list.iter().any(|e| e.kind == ExprKind::Slot(n)));
    }
    let [Item::Table { table, first_slot, .. }] = joined(f)[..] else { return false };
    let named = |id| table.columns.iter().position(|c| c.id == id && !c.nullable).is_some_and(|at| list.iter().any(|e| e.kind == ExprKind::Slot(first_slot + at)));
    table.indexes.iter().any(|i| i.is_key() && table.parts(i).iter().all(|p| p.prefix.is_none() && named(p.column)))
}

/// Of WHERE, and of the ON of inner joins: what looks at a calculated number of one table that is apart, and at nothing else,
/// goes into that table's query.
pub fn move_in(f: &mut From, tree: &mut Tree, conditions: &mut Vec<Expr>) {
    let mut items = Vec::new();
    sides(tree, &mut |t| if let Tree::Item(i) = t { items.push(*i) });
    let is_number = |q: &Query| q.columns.iter().any(|c| c.ty.kind == Kind::Decimal);
    items.retain(|i| matches!(&f.items[*i], Item::Derived { query, shown: true, .. } if query.takes && is_number(query)));
    if items.is_empty() {
        return;
    }
    let mut take = |conditions: &mut Vec<Expr>| conditions.retain(|c| !items.iter().any(|i| {
        let Item::Derived { slots, query, .. } = &mut f.items[*i] else { return false };
        let Some(inside) = into(query, c, slots) else { return false };
        *query = Arc::new(inside);
        true
    }));
    take(conditions);
    sides(tree, &mut |t| if let Tree::Join { kind: Join::Inner, on, .. } = t { take(on) });
}

/// The parts of a tree whose rows are there or not as WHERE says: none that an outer join may leave out.
fn sides(t: &mut Tree, f: &mut impl FnMut(&mut Tree)) {
    f(t);
    if let Tree::Join { left, right, kind, .. } = t {
        sides(left, f);
        if *kind == Join::Inner {
            sides(right, f);
        }
    }
}

/// Whether a condition is about these slots alone, and one that is about a number.
pub fn is_about(c: &Expr, slots: &Range<usize>, is_number: impl Fn(usize) -> bool) -> bool {
    let its = c.slots();
    let other = |e: &Expr| match &e.kind {
        ExprKind::Outer(..) | ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. } | ExprKind::AssignUserVar(..) | ExprKind::UserLock(..) | ExprKind::Stored(..) | ExprKind::Match(..) => true,
        ExprKind::Call { function, .. } => function.0.volatility() == mysql_types::func::Volatility::Volatile,
        _ => false,
    };
    its.iter().all(|s| slots.contains(s)) && its.iter().any(|s| is_number(s - slots.start)) && !c.any(&mut |e| other(e))
}

/// The query with one more condition, about the slots its columns fill.
fn into(q: &Query, on: &Expr, slots: &Range<usize>) -> Option<Query> {
    if !is_about(on, slots, |n| q.columns[n].ty.kind == Kind::Decimal) {
        return None;
    }
    let mut on = on.clone();
    on.change(&mut |e| if let ExprKind::Slot(n) = &mut e.kind { *n -= slots.start });
    of_rows(q, &on)
}

fn of_rows(q: &Query, on: &Expr) -> Option<Query> {
    if !q.takes {
        return None;
    }
    // (A block has it that takes this query in as it was.)
    let mut out = Query { root: under(&q.root, on)?, plain: None, ..q.clone() };
    out.measure();
    Some(out)
}

fn under(n: &Node, on: &Expr) -> Option<Node> {
    let op = match &n.op {
        Op::Project { input, exprs } => {
            let read: Vec<Expr> = on.slots().iter().map(|s| exprs[*s].clone()).collect();
            let assigns = exprs.iter().any(|e| e.any(&mut |e| matches!(e.kind, ExprKind::AssignUserVar(..))));
            if stays_apart(&read) || assigns || matches!(input.op, Op::Window { .. }) {
                return None;
            }
            // An arm of a UNION, made to fit the others: it is asked about what it was, and not at all if that wasn't a DECIMAL.
            if matches!(input.op, Op::Project { .. }) {
                let was = |s: usize| match &exprs[s].kind {
                    ExprKind::Cast(its) if exprs[s].ty.kind == Kind::Decimal => (its.ty.kind == Kind::Decimal).then(|| (s, Expr::clone(its))),
                    _ => Some((s, exprs[s].clone())),
                };
                let mut on = on.clone();
                let below = on.slots().into_iter().map(was).collect::<Option<_>>()?;
                planner::put(&mut on, &below);
                return Some(Node { op: Op::Project { input: Arc::new(under(input, &on)?), exprs: exprs.clone() }, ..n.clone() });
            }
            // What it only hands on from a table that is apart too goes further in.
            if read.iter().all(|e| matches!(e.kind, ExprKind::Slot(_))) {
                let mut on = on.clone();
                let below = on.slots().into_iter().map(|s| (s, exprs[s].clone())).collect();
                planner::put(&mut on, &below);
                if let Some(input) = through(input, &on) {
                    return Some(Node { op: Op::Project { input: Arc::new(input), exprs: exprs.clone() }, ..n.clone() });
                }
            }
            return Some(planner::filter(n.clone(), vec![on.clone()]));
        }
        Op::Filter { input, on: before, single } => Op::Filter { input: input.clone(), on: before.iter().chain([on]).cloned().collect(), single: *single },
        Op::Sort { input, by, top: None } => Op::Sort { input: Arc::new(under(input, on)?), by: by.clone(), top: None },
        Op::Distinct { input, columns } => Op::Distinct { input: Arc::new(under(input, on)?), columns: *columns },
        Op::Set { first, rest } if rest.iter().all(|(op, _, _)| *op == SetOp::Union) => {
            let rest = rest.iter().map(|(op, all, q)| Some((*op, *all, Arc::new(of_rows(q, on)?)))).collect::<Option<_>>()?;
            Op::Set { first: Arc::new(of_rows(first, on)?), rest }
        }
        _ => return None,
    };
    Some(Node { op, ..n.clone() })
}

fn through(n: &Node, on: &Expr) -> Option<Node> {
    let op = match &n.op {
        Op::Filter { input, on: before, single } => Op::Filter { input: Arc::new(through(input, on)?), on: before.clone(), single: *single },
        Op::Derived { slots, query, lateral, shown: true } => Op::Derived { slots: slots.clone(), query: Arc::new(into(query, on, slots)?), lateral: *lateral, shown: true },
        _ => return None,
    };
    Some(Node { op, ..n.clone() })
}

/// In a table of groups stands what is calculated of the groups' columns alone, as it shows; what has an aggregate in it is
/// calculated after that. HAVING reads the first there too.
pub fn of_groups(list: &mut [Expr], having: &mut [Expr], keys: usize, aggregates: &[Aggregate]) {
    let is_aggregate = |s: usize| s.checked_sub(keys).is_some_and(|n| aggregates.get(n).is_none_or(|a| a.func.is_some()));
    let mut kept = BTreeMap::new();
    for (n, e) in list.iter_mut().enumerate() {
        let its = e.slots();
        if its.is_empty() || its.iter().any(|s| is_aggregate(*s)) || stays_apart(std::slice::from_ref(e)) {
            continue;
        }
        let all = e.clone();
        as_shown(e);
        if *e != all {
            // (A place that no slot has, until they are all found.)
            let place = usize::MAX - n;
            having.iter_mut().for_each(|h| h.change(&mut |h| if *h == all { h.kind = ExprKind::Slot(place) }));
            kept.insert(place, e.clone());
        }
    }
    having.iter_mut().for_each(|h| planner::put(h, &kept));
}

impl Query {
    /// Its first `n` columns are stored in a table's: numbers go there as they were calculated ([`typing::with_its_digits`]), but for
    /// those that stand in a table of MySQL's own before. `kept`: there is one for a reason of the statement around it.
    ///
    /// [`typing::with_its_digits`]: crate::typing::with_its_digits
    pub fn goes_into_columns(&mut self, n: usize, kept: bool) {
        let (subqueries, known) = (self.subqueries.clone(), self.settled.clone());
        let (mut at, mut distinct) = (&mut self.root, false);
        let (input, exprs) = loop {
            match &mut at.op {
                Op::Project { input, exprs } => break (input, exprs),
                Op::Sort { input, .. } | Op::Limit { input, .. } => at = Arc::make_mut(input),
                Op::Distinct { input, .. } => (at, distinct) = (Arc::make_mut(input), true),
                // A UNION is written into a table first.
                Op::Set { .. } => return self.columns.iter_mut().take(n).for_each(|c| c.ty.stored = c.ty.is_temporal()),
                _ => return,
            }
        };
        let kept = kept || matches!(input.op, Op::Window { .. });
        let averages = averages(input);
        let one = input.is_one_row();
        // (What it reads of a table that is a part of it is calculated in there.)
        if let Op::Derived { query, shown: false, .. } = &mut Arc::make_mut(input).op {
            let query = Arc::make_mut(query);
            query.goes_into_columns(query.columns.len(), false);
        }
        // What is the same in every row is written nowhere on the way.
        let constant = |e: &Expr| is_constant(e, &subqueries);
        let constants = exprs.iter().take(n).all(constant);
        for (e, c) in exprs.iter_mut().zip(&mut self.columns).take(n) {
            let shown = match distinct {
                true => !constants && !one && !matches!(e.kind, ExprKind::Slot(s) if averages.contains(&s)),
                false => kept && !constant(e),
            };
            if c.ty.is_temporal() {
                let alone = if distinct && known.straight { input.is_one_row() } else { is_alone(input, &known) };
                // (Behind groups its slots are theirs.)
                let is_settled = distinct && !known.straight && of_groups_in(input, &known).is_none() && known.has(e);
                let origin = if shown && !alone && !constant(e) && !is_settled { Origin::Stored } else { origin(e, input, &known) };
                (c.ty.stored, c.ty.dated) = (origin == Origin::Stored, origin == Origin::Handed);
            }
            if !shown {
                crate::typing::with_its_digits(e);
                if c.ty.kind == Kind::Decimal {
                    c.ty.scale = NOT_FIXED;
                }
            }
        }
    }
}

fn is_constant(e: &Expr, subqueries: &[Subquery]) -> bool {
    !e.any(&mut |e| match &e.kind {
        ExprKind::Slot(_) | ExprKind::Outer(..) => true,
        ExprKind::Scalar(n) | ExprKind::Exists(n) | ExprKind::Quantified { query: n, .. } => !subqueries[*n].once,
        _ => false,
    })
}

/// The slots of the averages of groups: they are divided after the table of the groups is read, also by DISTINCT.
fn averages(n: &Node) -> Vec<usize> {
    match &n.op {
        Op::Filter { input, .. } => averages(input),
        Op::Aggregate { keys, aggregates, rollup: false, shown: true, .. } => {
            let is_average = |a: &Aggregate| a.func.as_ref().is_some_and(|f| matches!(f.0.kind, Kinds::Avg));
            aggregates.iter().enumerate().filter(|(_, a)| is_average(a)).map(|(n, _)| keys.len() + n).collect()
        }
        _ => vec![],
    }
}
