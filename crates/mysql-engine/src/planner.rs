//! From what a block asks to how it is read: indexes, the order of joins, and their kinds.
//!
//! Every condition stays checked by somebody: one an index range answers exactly is dropped, any
//! other is a filter as soon as the slots it reads are there. So a wrong estimate costs time and
//! never a row.

use crate::catalog::{IndexKind, Table};
use crate::exec::spill::Kept;
use crate::plan::{Access, Aggregate, By, Compare, Expr, ExprKind, HashKey, Join, KeyRange, Limit, Lock, Node, Op, Order, Output, Query, Scan, Wait, Window};
use crate::digits;
use crate::partitions::{Chosen, Function, Known, Wanted, few, follows};
use mysql_parser::ast::{IndexHint, IndexHintKind};
use mysql_types::compare::As;
use mysql_types::{Kind, Result, Type, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{Bound, Range};
use std::sync::{Arc, Mutex};

/// How many entries some ranges of indexes have. The planner can't look itself: it notes what it wants to know, and is
/// asked again once somebody has looked ([`Looks::wanted`]). Only for reads that lock and end at a LIMIT, where a
/// guess could lock a whole table.
#[derive(Default)]
pub struct Looks {
    asked: Mutex<Vec<(Vec<kv_store::KeyRange>, Option<Looked>)>>,
    /// Of a query. A change passes rows in order only where that locks fewer: the server asks an index for the ones that
    /// fit, so it never waits for a row of another queue that somebody has locked. A query of its does.
    query: bool,
    /// The transaction lets go of rows that don't fit (READ COMMITTED): passing them keeps nobody else from them.
    lets_go: bool,
}

/// How many there are: at least, as far as they were counted, and about.
#[derive(Clone, Copy)]
pub struct Looked {
    pub least: f64,
    pub about: f64,
}

impl Looks {
    pub fn new(query: bool, lets_go: bool) -> Looks {
        Looks { asked: Mutex::default(), query, lets_go }
    }

    /// So many; `None` the first time.
    fn rows(&self, of: Vec<kv_store::KeyRange>) -> Option<Looked> {
        let mut all = self.asked.lock().unwrap();
        match all.iter().find(|(r, _)| *r == of) {
            Some((_, n)) => *n,
            None => {
                all.push((of, None));
                None
            }
        }
    }

    /// What nobody has looked at yet.
    pub fn wanted(&self) -> Vec<Vec<kv_store::KeyRange>> {
        self.asked.lock().unwrap().iter().filter(|(_, n)| n.is_none()).map(|(r, _)| r.clone()).collect()
    }

    pub fn found(&self, of: Vec<kv_store::KeyRange>, rows: Looked) {
        self.asked.lock().unwrap().iter_mut().filter(|(r, _)| *r == of).for_each(|(_, n)| *n = Some(rows));
    }
}

/// A block's FROM and WHERE, bound.
#[derive(Clone, Default)]
pub struct From {
    pub items: Vec<Item>,
    pub tree: Option<Tree>,
    /// All must hold.
    pub filter: Vec<Expr>,
    pub width: usize,
    /// Slots something above reads. (The conditions here are counted already.)
    pub used: BTreeSet<usize>,
    /// The order asked for, by slot, when an index might give it.
    pub order: Vec<(usize, bool)>,
    /// No more rows than these are wanted, as far as is known now: an order without sorting is worth
    /// more then.
    pub limit: Option<f64>,
    /// The first table is to be read in `order`, whatever that costs.
    pub led: bool,
    /// STRAIGHT_JOIN: the order written is the order.
    pub straight: bool,
    /// The session's time zone puts its clock back now and then.
    pub local: bool,
    /// Its rows are changed: a calculated number is equal to a column's with all its digits, however they are joined.
    pub exact: bool,
    /// Slots of what subqueries of WHERE find ([`unnest`]): the same holds for these.
    pub found: BTreeSet<usize>,
    /// Where to ask how much there is, for a read that locks.
    pub looks: Option<(Arc<Looks>, mysql_types::Env)>,
    pub joined: Joined,
}

/// Plans of the joins inside a join, by their tables. A side is planned twice, once to be looked up for each row and
/// once to be read whole: without these that would double with each join that stands in another's side.
#[derive(Default)]
pub struct Joined(Mutex<HashMap<Vec<usize>, Vec<PlannedJoin>>>);

struct PlannedJoin {
    led: bool,
    /// What of the slots known before it its conditions read.
    known: BTreeSet<usize>,
    conditions: Vec<Expr>,
    node: Node,
}

/// (Another FROM may have other tables of the same numbers.)
impl Clone for Joined {
    fn clone(&self) -> Joined {
        Joined::default()
    }
}

/// What a name in FROM is.
#[derive(Clone)]
pub enum Item {
    Table { table: Arc<Table>, alias: String, first_slot: usize, lock: Option<Lock>, hints: Vec<IndexHint>, key_slot: Option<usize>, partitions: Option<Chosen> },
    /// `shown`: with the digits its columns show ([`crate::digits`]).
    Derived { slots: Range<usize>, query: Arc<Query>, lateral: bool, shown: bool },
    Working { slots: Range<usize>, id: usize },
    /// Rows made already.
    Rows { slots: Range<usize>, rows: Arc<Kept> },
}

#[derive(Clone)]
pub enum Tree {
    /// A place in [`From::items`].
    Item(usize),
    /// `kind` is Inner or Left.
    Join { left: Box<Tree>, right: Box<Tree>, kind: Join, on: Vec<Expr> },
}

pub struct Planned {
    pub node: Node,
    /// Its rows come in the order asked for.
    pub ordered: bool,
}

/// The most tables a join has, as the manual says.
pub const MAX_TABLES: usize = 61;

/// Rows of a table nobody has counted.
const UNKNOWN_ROWS: f64 = 1000.0;
/// What a look at another place of the store costs, in rows read in sequence.
const SEEK: f64 = 4.0;
/// What reading a table from end to end costs whatever is in it: its count may be of a while ago, and
/// it meets every row that others change.
const WHOLE: f64 = 2.0 * SEEK;

pub fn join(mut f: From) -> Planned {
    asks_for_days(&mut f);
    let Some(tree) = f.tree.take() else {
        let one = Node { op: Op::One, rows: 1.0, cost: 0.0 };
        return Planned { node: filter(one, f.filter), ordered: true };
    };
    if f.filter.iter().any(never) {
        return Planned { node: Node { op: Op::Nothing, rows: 0.0, cost: 0.0 }, ordered: true };
    }
    let mut conditions = std::mem::take(&mut f.filter);
    let mut rejected = BTreeSet::new();
    conditions.iter().for_each(|c| rejects(c, &mut rejected));
    let mut tree = simplify(&f, tree, &rejected);
    digits::move_in(&mut f, &mut tree, &mut conditions);
    let order = std::mem::take(&mut f.order);
    let none = BTreeSet::new();
    if matches!(tree, Tree::Item(_)) {
        let node = tree_node(&f, tree, conditions, &none, &order);
        let ordered = !order.is_empty() && gives_order(&node, &order);
        return Planned { node, ordered };
    }
    // The newest twenty of a join: one table read by its index of that order, the others looked up for
    // each row, and all of it ended after so many. Or everything joined, and sorted.
    if let Some(limit) = f.limit.filter(|_| !order.is_empty()) {
        f.led = true;
        let led = tree_node(&f, tree.clone(), conditions.clone(), &none, &order);
        f.led = false;
        let whole = tree_node(&f, tree, conditions, &none, &[]);
        let sorted = whole.cost + whole.rows * whole.rows.max(2.0).log2() * 0.1;
        if gives_order(&led, &order) && led.cost * (limit / led.rows.max(1.0)).min(1.0) < sorted {
            return Planned { node: led, ordered: true };
        }
        return Planned { node: whole, ordered: false };
    }
    Planned { node: tree_node(&f, tree, conditions, &none, &[]), ordered: false }
}

/// Slots of which a NULL makes the condition false or NULL.
fn rejects(c: &Expr, out: &mut BTreeSet<usize>) {
    match &c.kind {
        ExprKind::Compare(op, a, b, _) if *op != Compare::NullSafeEq => {
            strict(a, out);
            strict(b, out);
        }
        ExprKind::In(a, ..) | ExprKind::Holds(a, ..) => strict(a, out),
        ExprKind::Quantified { op, all: false, left, .. } if *op != Compare::NullSafeEq && left.len() == 1 => strict(&left[0].0, out),
        ExprKind::IsTrue(a) => rejects(a, out),
        ExprKind::Not(a) => match &a.kind {
            ExprKind::IsNull(a) => strict(a, out),
            // NOT of a NULL is NULL.
            ExprKind::Compare(..) | ExprKind::In(..) | ExprKind::Holds(..) => rejects(a, out),
            _ => {}
        },
        ExprKind::Call { function, args } if function.0.name() == "like" => strict(&args[0], out),
        ExprKind::And(l) => l.iter().for_each(|e| rejects(e, out)),
        ExprKind::Or(l) => {
            let mut all: Option<BTreeSet<usize>> = None;
            for e in l.iter() {
                let mut its = BTreeSet::new();
                rejects(e, &mut its);
                all = Some(match all {
                    None => its,
                    Some(a) => a.intersection(&its).copied().collect(),
                });
            }
            out.extend(all.unwrap_or_default());
        }
        _ => {}
    }
}

/// Slots of which a NULL makes the expression NULL.
fn strict(e: &Expr, out: &mut BTreeSet<usize>) {
    match &e.kind {
        ExprKind::Slot(n) => drop(out.insert(*n)),
        ExprKind::Cast(a) => strict(a, out),
        ExprKind::Call { function, args } if matches!(function.0.name(), "+" | "-" | "*" | "/" | "%" | "div" | "neg") => args.iter().for_each(|a| strict(a, out)),
        _ => {}
    }
}

/// An outer join whose rows without a match a condition above throws away is an inner join.
fn simplify(f: &From, t: Tree, rejected: &BTreeSet<usize>) -> Tree {
    let Tree::Join { left, right, mut kind, on } = t else { return t };
    if kind == Join::Left {
        let mut its = BTreeSet::new();
        tree_slots(f, &right, &mut its);
        if its.intersection(rejected).next().is_some() {
            kind = Join::Inner;
        }
    }
    // What the join itself asks counts for its right side, and in an inner join for both.
    let mut both = rejected.clone();
    on.iter().for_each(|c| rejects(c, &mut both));
    let left = simplify(f, *left, if kind == Join::Inner { &both } else { rejected });
    Tree::Join { left: Box::new(left), right: Box::new(simplify(f, *right, &both)), kind, on }
}

/// `a = 5 AND a = b` says `b = 5` too: then b's index can be asked for it.
fn implied(conditions: &mut Vec<Expr>) {
    /// Of a machine's thousands there is no use for more.
    const MOST: usize = 64;
    let mut each: Vec<Expr> = Vec::with_capacity(conditions.len());
    for c in conditions.drain(..) {
        // What is said again says nothing; it isn't looked for among very many.
        if each.len() > 1000 || !movable(&c) || !each.contains(&c) {
            each.push(c);
        }
    }
    *conditions = each;
    let mut more: Vec<Expr> = Vec::new();
    for c in conditions.iter() {
        if more.len() >= MOST {
            break;
        }
        let ExprKind::Compare(Compare::Eq, a, b, by) = &c.kind else { continue };
        let (ExprKind::Slot(_), ExprKind::Slot(_)) = (&a.kind, &b.kind) else { continue };
        // One type on both sides: what equals one of them equals the other.
        if a.ty != b.ty || !matches!(by.0.by, As::Int | As::Str(_)) {
            continue;
        }
        for d in conditions.iter() {
            let ExprKind::Compare(Compare::Eq, x, v, how) = &d.kind else { continue };
            if !matches!(v.kind, ExprKind::Const(_)) || how.0.by != by.0.by {
                continue;
            }
            let other = if x.kind == a.kind { b } else if x.kind == b.kind { a } else { continue };
            let new = Expr { kind: ExprKind::Compare(Compare::Eq, other.clone(), v.clone(), how.clone()), nullable: other.nullable, ..d.clone() };
            if more.len() < MOST && !conditions.contains(&new) && !more.contains(&new) {
                more.push(new);
            }
        }
    }
    conditions.extend(more);
}

/// Takes the tables of plain derived tables into the block, in place of what they would have made.
/// What it returns for a slot of such a table is to stand wherever the slot was read; `kept` are
/// slots that must stay (a subquery reads them by number).
///
/// `copies` is asked for room before an expression is copied, for so many nodes.
pub fn merge(f: &mut From, kept: &BTreeSet<usize>, copies: &impl Fn(usize) -> Result<()>) -> Result<BTreeMap<usize, Expr>> {
    let mut out = BTreeMap::new();
    // Of tables that show their digits: what a condition on one alone looks at.
    let mut alone: Vec<(Range<usize>, BTreeMap<usize, Expr>)> = Vec::new();
    let Some(tree) = f.tree.take() else { return Ok(out) };
    let mut optional = BTreeSet::new();
    outer_items(&tree, false, &mut optional);
    let mut trees: BTreeMap<usize, Tree> = BTreeMap::new();
    for i in 0..f.items.len() {
        let Item::Derived { slots, query, lateral: false, shown } = &f.items[i] else { continue };
        let Some(plain) = query.plain.clone().filter(|p| f.items.len() + p.from.items.len() <= MAX_TABLES) else { continue };
        let (columns, shown) = (slots.clone(), *shown);
        // On the side that an outer join may leave out, a constant would be there all the same.
        let columns_alone = plain.exprs.iter().all(|e| matches!(e.kind, ExprKind::Slot(_)));
        if columns.clone().any(|s| kept.contains(&s)) || optional.contains(&i) && !(columns_alone && plain.from.filter.is_empty()) {
            continue;
        }
        let shift = f.width;
        f.width += plain.from.width;
        let moved = |e: &Expr| {
            let mut e = e.clone();
            e.change(&mut |e| if let ExprKind::Slot(n) = &mut e.kind { *n += shift });
            e
        };
        let base = f.items.len();
        for item in &plain.from.items {
            let mut item = item.clone();
            match &mut item {
                Item::Table { first_slot, key_slot, .. } => {
                    *first_slot += shift;
                    key_slot.iter_mut().for_each(|k| *k += shift);
                }
                Item::Derived { slots, .. } | Item::Working { slots, .. } | Item::Rows { slots, .. } => *slots = slots.start + shift..slots.end + shift,
            }
            f.items.push(item);
        }
        fn placed(t: &Tree, base: usize, moved: &impl Fn(&Expr) -> Expr) -> Tree {
            match t {
                Tree::Item(i) => Tree::Item(base + i),
                Tree::Join { left, right, kind, on } => Tree::Join {
                    left: Box::new(placed(left, base, moved)), right: Box::new(placed(right, base, moved)), kind: *kind, on: on.iter().map(moved).collect(),
                },
            }
        }
        let Some(t) = &plain.from.tree else { continue };
        trees.insert(i, placed(t, base, &moved));
        f.filter.extend(plain.from.filter.iter().map(&moved));
        copies(plain.exprs.iter().chain(&plain.from.filter).map(Expr::nodes).sum())?;
        let slots = columns.clone();
        let mut its = BTreeMap::new();
        for (s, e) in columns.zip(&plain.exprs) {
            let mut e = moved(e);
            e.nullable |= optional.contains(&i);
            if shown {
                its.insert(s, e.clone());
                digits::as_shown(&mut e);
            }
            out.insert(s, e);
        }
        if shown {
            alone.push((slots.clone(), its));
        }
    }
    f.tree = Some(replace(tree, &mut trees));
    if !out.is_empty() {
        copies(growth(f.conditions(), &out))?;
        for e in &mut f.filter {
            let its = alone.iter().find(|(slots, its)| digits::is_about(e, slots, |n| its[&(slots.start + n)].ty.kind == mysql_types::Kind::Decimal));
            put(e, its.map_or(&out, |(_, its)| its));
        }
        if let Some(t) = &mut f.tree {
            put_in_tree(t, &out);
        }
    }
    Ok(out)
}

/// The nodes that [`put`] would copy into these.
pub fn growth<'e>(of: impl IntoIterator<Item = &'e Expr>, with: &BTreeMap<usize, Expr>) -> usize {
    if with.is_empty() {
        return 0;
    }
    let sizes: BTreeMap<usize, usize> = with.iter().map(|(s, e)| (*s, e.nodes())).collect();
    of.into_iter().flat_map(|e| e.slots()).filter_map(|s| sizes.get(&s)).filter(|n| **n > 1).sum()
}

impl From {
    /// The conditions, wherever they stand.
    pub fn conditions(&self) -> Vec<&Expr> {
        fn on<'t>(t: &'t Tree, out: &mut Vec<&'t Expr>) {
            if let Tree::Join { left, right, on: its, .. } = t {
                out.extend(its);
                on(left, out);
                on(right, out);
            }
        }
        let mut out: Vec<&Expr> = self.filter.iter().collect();
        self.tree.iter().for_each(|t| on(t, &mut out));
        out
    }

    pub fn conditions_mut(&mut self) -> Vec<&mut Expr> {
        fn on<'t>(t: &'t mut Tree, out: &mut Vec<&'t mut Expr>) {
            if let Tree::Join { left, right, on: its, .. } = t {
                out.extend(its);
                on(left, out);
                on(right, out);
            }
        }
        let mut out: Vec<&mut Expr> = self.filter.iter_mut().collect();
        self.tree.iter_mut().for_each(|t| on(t, &mut out));
        out
    }
}

/// Expressions in the place of slots.
pub fn put(e: &mut Expr, with: &BTreeMap<usize, Expr>) {
    e.change(&mut |e| {
        if let ExprKind::Slot(n) = e.kind && let Some(new) = with.get(&n) {
            *e = new.clone();
        }
    });
}

fn put_in_tree(t: &mut Tree, with: &BTreeMap<usize, Expr>) {
    if let Tree::Join { left, right, on, .. } = t {
        on.iter_mut().for_each(|e| put(e, with));
        put_in_tree(left, with);
        put_in_tree(right, with);
    }
}

fn replace(t: Tree, with: &mut BTreeMap<usize, Tree>) -> Tree {
    match t {
        Tree::Item(i) => with.remove(&i).unwrap_or(Tree::Item(i)),
        Tree::Join { left, right, kind, on } => Tree::Join { left: Box::new(replace(*left, with)), right: Box::new(replace(*right, with)), kind, on },
    }
}

/// Items on the right of an outer join.
fn outer_items(t: &Tree, inside: bool, out: &mut BTreeSet<usize>) {
    match t {
        Tree::Item(i) if inside => drop(out.insert(*i)),
        Tree::Item(_) => {}
        Tree::Join { left, right, kind, .. } => {
            outer_items(left, inside, out);
            outer_items(right, inside || *kind == Join::Left, out);
        }
    }
}

/// `a IN (SELECT b …)` that reads nothing around it is a join with its different values: then either
/// side can lead. So is `(a, b) IN (SELECT c, d …)`: a row with a NULL in one of them isn't taken, whatever is found for the other.
/// The subquery stays where it is, for others may count on its number.
pub fn unnest(f: &mut From, subqueries: &[crate::plan::Subquery]) {
    let Some(mut tree) = f.tree.take() else { return };
    let mut rest = Vec::with_capacity(f.filter.len());
    for c in std::mem::take(&mut f.filter) {
        let ExprKind::Quantified { op: Compare::Eq, all: false, left, query, .. } = &c.kind else {
            rest.push(c);
            continue;
        };
        let (s, columns) = (&subqueries[*query], &subqueries[*query].query.columns[..left.len()]);
        // What is one value there has to be one value to the comparison, and the other way round.
        let is_same = |by: &By, a: &Expr, to: &Output| match by.0.by {
            As::Str(c) => to.ty.is_string() && to.ty.collation == c,
            _ => crate::exec::hashes(by, &a.ty, &to.ty),
        };
        // (A table of the different values has them as they show.)
        let is_calculated = |n: usize| !s.shown && columns[n].ty.kind == Kind::Decimal && !matches!(&s.query.root.op, Op::Project { input, exprs } if matches!(exprs[n].kind, ExprKind::Slot(_)) && digits::are_stored(input));
        let can = |(n, (a, by)): (usize, &(Expr, By))| movable(a) && is_same(by, a, &columns[n]) && !is_calculated(n);
        if !s.once || !s.free || left.iter().all(|(a, _)| a.slots().is_empty()) || !left.iter().enumerate().all(can) {
            rest.push(c);
            continue;
        }
        let slots = f.width..f.width + left.len();
        f.width = slots.end;
        f.found.extend(slots.clone());
        let rows = s.query.root.rows;
        let column = |slot: usize, to: &Output| crate::typing::column(slot, to.ty.clone(), to.nullable);
        // Its values, each once.
        let each = columns.iter().enumerate().map(|(n, to)| column(n, to)).collect();
        let node = distinct(project(derived(s.query.clone(), s.shown), each), left.len());
        let q = Query::new(Node { rows, ..node }, left.len(), columns.to_vec(), Arc::from([]));
        f.items.push(Item::Derived { slots: slots.clone(), query: Arc::new(q), lateral: false, shown: false });
        let on = left.iter().zip(slots.zip(columns)).map(|((a, by), (slot, to))| {
            Expr { kind: ExprKind::Compare(Compare::Eq, Box::new(a.clone()), Box::new(column(slot, to)), by.clone()), ..c.clone() }
        });
        tree = Tree::Join { left: Box::new(tree), right: Box::new(Tree::Item(f.items.len() - 1)), kind: Join::Inner, on: on.collect() };
    }
    f.filter = rest;
    f.tree = Some(tree);
}

fn derived(query: Arc<Query>, shown: bool) -> Node {
    let (rows, cost) = (query.root.rows, query.root.cost);
    let slots = 0..query.columns.len();
    Node { op: Op::Derived { slots, query, lateral: false, shown }, rows, cost }
}

/// A condition that holds for no row.
fn never(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Const(Value::Null | Value::Int(0) | Value::UInt(0)))
}

fn item_slots(i: &Item) -> Range<usize> {
    match i {
        Item::Table { table, first_slot, .. } => *first_slot..first_slot + table.columns.len(),
        Item::Derived { slots, .. } | Item::Working { slots, .. } | Item::Rows { slots, .. } => slots.clone(),
    }
}

fn tree_slots(f: &From, t: &Tree, out: &mut BTreeSet<usize>) {
    match t {
        Tree::Item(i) => {
            out.extend(item_slots(&f.items[*i]));
            if let Item::Table { key_slot, .. } = &f.items[*i] {
                out.extend(key_slot);
            }
        }
        Tree::Join { left, right, .. } => {
            tree_slots(f, left, out);
            tree_slots(f, right, out);
        }
    }
}

/// A piece of a join that is read as one: an item, or the whole of an outer join.
struct Piece {
    tree: Tree,
    slots: BTreeSet<usize>,
    /// Slots of other pieces it reads (LATERAL).
    needs: BTreeSet<usize>,
}

/// The plan of a tree whose rows meet `conditions`. `known` are the slots of rows to the left of
/// it, which it may read.
fn tree_node(f: &From, tree: Tree, conditions: Vec<Expr>, known: &BTreeSet<usize>, order: &[(usize, bool)]) -> Node {
    crate::bounds::step();
    let (mut items, mut reads) = (Vec::new(), BTreeSet::new());
    let nested = matches!(&tree, Tree::Join { left, right, .. } if [left, right].into_iter().any(|t| matches!(**t, Tree::Join { .. })));
    if !nested || !order.is_empty() || crate::bounds::doubles() {
        return crate::walk::deeper(|| tree_node_here(f, tree, conditions, known, order));
    }
    items_and_reads(&tree, &mut items, &mut reads);
    lateral_reads(f, &tree, &mut reads);
    reads.extend(conditions.iter().flat_map(|c| c.slots()));
    let known_here: BTreeSet<usize> = known.intersection(&reads).copied().collect();
    let same = |p: &&PlannedJoin| p.led == f.led && p.known == known_here && p.conditions == conditions;
    if let Some(p) = f.joined.0.lock().unwrap().get(&items).and_then(|all| all.iter().find(same)) {
        return p.node.clone();
    }
    let node = crate::walk::deeper(|| tree_node_here(f, tree, conditions.clone(), known, order));
    f.joined.0.lock().unwrap().entry(items).or_default().push(PlannedJoin { led: f.led, known: known_here, conditions, node: node.clone() });
    node
}

/// The tables of a tree, and all that its conditions read.
fn items_and_reads(t: &Tree, items: &mut Vec<usize>, reads: &mut BTreeSet<usize>) {
    match t {
        Tree::Item(i) => items.push(*i),
        Tree::Join { left, right, on, .. } => {
            reads.extend(on.iter().flat_map(|c| c.slots()));
            crate::walk::deeper(|| items_and_reads(left, items, reads));
            crate::walk::deeper(|| items_and_reads(right, items, reads));
        }
    }
}

fn tree_node_here(f: &From, tree: Tree, conditions: Vec<Expr>, known: &BTreeSet<usize>, order: &[(usize, bool)]) -> Node {
    match tree {
        Tree::Item(i) => item_node(f, i, conditions, known, order),
        Tree::Join { left, right, kind: Join::Left, on } => {
            let (mut ls, mut rs) = (BTreeSet::new(), BTreeSet::new());
            tree_slots(f, &left, &mut ls);
            tree_slots(f, &right, &mut rs);
            ls.extend(known);
            // A condition of WHERE can go into the left side; one on the right side looks at the
            // rows NULLs were put in, so it waits. ON's go to the right side, or stay with the join.
            let (to_left, after): (Vec<_>, Vec<_>) = conditions.into_iter().partition(|c| movable(c) && reads_only(c, &ls));
            // (An order by the right side's columns is none of the left's.)
            let its = order.iter().all(|(s, _)| ls.contains(s));
            let left = tree_node(f, *left, to_left, known, if its { order } else { &[] });
            let join = join_pair(f, left, *right, &rs, on, Join::Left, &ls);
            filter(join, after)
        }
        Tree::Join { left, right, on, .. } => {
            let mut pieces = Vec::new();
            let mut all = conditions;
            all.extend(on);
            flatten(f, *left, &mut pieces, &mut all);
            flatten(f, *right, &mut pieces, &mut all);
            inner_join(f, pieces, all, known, order)
        }
    }
}

/// The pieces of nested inner joins, and all their conditions.
fn flatten(f: &From, tree: Tree, pieces: &mut Vec<Piece>, conditions: &mut Vec<Expr>) {
    match tree {
        Tree::Join { left, right, kind: Join::Inner, on } => {
            conditions.extend(on);
            flatten(f, *left, pieces, conditions);
            flatten(f, *right, pieces, conditions);
        }
        tree => {
            let mut slots = BTreeSet::new();
            tree_slots(f, &tree, &mut slots);
            let mut needs = BTreeSet::new();
            lateral_reads(f, &tree, &mut needs);
            needs.retain(|s| !slots.contains(s));
            pieces.push(Piece { tree, slots, needs });
        }
    }
}

/// A lateral table may read anything before it: it stays behind all of that.
fn lateral_reads(f: &From, t: &Tree, out: &mut BTreeSet<usize>) {
    match t {
        Tree::Item(i) => {
            if let Item::Derived { slots, lateral: true, .. } = &f.items[*i] {
                out.extend(0..slots.start);
            }
        }
        Tree::Join { left, right, .. } => {
            lateral_reads(f, left, out);
            lateral_reads(f, right, out);
        }
    }
}

/// Joins from the left: the cheapest first piece, then always the one that keeps the most work off
/// what follows. Greedy, and tried from each of the first pieces: no exponential search.
fn inner_join(f: &From, pieces: Vec<Piece>, mut conditions: Vec<Expr>, known: &BTreeSet<usize>, by: &[(usize, bool)]) -> Node {
    implied(&mut conditions);
    let leads = pieces.iter().position(|p| !by.is_empty() && by.iter().all(|(s, _)| p.slots.contains(s)));
    let order = if f.straight { (0..pieces.len()).collect() } else { join_order(f, &pieces, &conditions, known, leads) };
    let mut slots = known.clone();
    let mut node: Option<Node> = None;
    let mut pieces: Vec<Option<Piece>> = pieces.into_iter().map(Some).collect();
    for at in order {
        let p = pieces[at].take().expect("each once");
        let mut after = slots.clone();
        after.extend(&p.slots);
        let (now, later): (Vec<_>, Vec<_>) = conditions.into_iter().partition(|c| movable(c) && reads_only(c, &after));
        conditions = later;
        node = Some(match node {
            None => tree_node(f, p.tree, now, known, if leads == Some(at) { by } else { &[] }),
            Some(left) => join_pair(f, left, p.tree, &p.slots, now, Join::Inner, &slots),
        });
        slots = after;
    }
    filter(node.expect("a join has pieces"), conditions)
}

/// So many of the pieces are tried as the first one: those that give the least by themselves.
const FIRSTS: usize = 6;

/// `leads`: the one that is to be first, if it can be.
fn join_order(f: &From, pieces: &[Piece], conditions: &[Expr], known: &BTreeSet<usize>, leads: Option<usize>) -> Vec<usize> {
    let mut e = Estimates::new(f, pieces, conditions);
    let alone: Vec<(f64, f64)> = (0..pieces.len()).map(|n| e.of(n, known)).collect();
    let ready = |p: &Piece, slots: &BTreeSet<usize>| p.needs.iter().all(|s| slots.contains(s) || !pieces.iter().any(|q| q.slots.contains(s)));
    let mut firsts: Vec<usize> = (0..pieces.len()).filter(|n| ready(&pieces[*n], known) && leads.is_none_or(|l| l == *n)).collect();
    if firsts.len() > FIRSTS {
        firsts.sort_by(|a, b| (alone[*a].0 + alone[*a].1).total_cmp(&(alone[*b].0 + alone[*b].1)));
        firsts.truncate(FIRSTS);
        firsts.sort_unstable();
    }
    let mut best: Option<(f64, Vec<usize>)> = None;
    for first in firsts {
        let mut order = vec![first];
        let mut slots = known.clone();
        let (mut rows, mut cost) = alone[first];
        slots.extend(&pieces[first].slots);
        while order.len() < pieces.len() {
            // (Sixty tables that are looked at from each other are many.)
            crate::bounds::long_step();
            let mut next: Option<(usize, f64, f64)> = None;
            for n in 0..pieces.len() {
                if order.contains(&n) || !ready(&pieces[n], &slots) {
                    continue;
                }
                let (r, c) = e.of(n, &slots);
                // By an index for each row, or read once and hashed.
                let (r, step) = ((rows * r).max(1.0), (rows * c).min(alone[n].1 + rows));
                if next.is_none_or(|(_, r0, s0)| r + step < r0 + s0) {
                    next = Some((n, r, step));
                }
            }
            let Some((n, r, c)) = next else { break };
            order.push(n);
            slots.extend(&pieces[n].slots);
            rows = r;
            cost += c + r;
        }
        if order.len() == pieces.len() && best.as_ref().is_none_or(|(c, _)| cost < *c) {
            best = Some((cost, order));
        }
    }
    best.map_or_else(|| (0..pieces.len()).collect(), |(_, o)| o)
}

/// Rows each piece gives for one row of what is known, and what reading them costs. Worked out once for
/// each set of conditions that can be asked.
struct Estimates<'a> {
    f: &'a From,
    pieces: &'a [Piece],
    conditions: &'a [Expr],
    /// By piece: the conditions about it, with all that they read.
    about: Vec<Vec<(usize, BTreeSet<usize>)>>,
    found: std::collections::HashMap<(usize, Vec<usize>), (f64, f64)>,
}

impl<'a> Estimates<'a> {
    fn new(f: &'a From, pieces: &'a [Piece], conditions: &'a [Expr]) -> Estimates<'a> {
        let reads: Vec<(usize, BTreeSet<usize>)> = conditions.iter().enumerate().filter(|(_, c)| movable(c)).map(|(n, c)| (n, c.slots().into_iter().collect())).collect();
        let about = pieces.iter().map(|p| reads.iter().filter(|(_, s)| s.iter().any(|s| p.slots.contains(s))).cloned().collect()).collect();
        Estimates { f, pieces, conditions, about, found: Default::default() }
    }

    fn of(&mut self, n: usize, known: &BTreeSet<usize>) -> (f64, f64) {
        let p = &self.pieces[n];
        let its: Vec<usize> = self.about[n].iter().filter(|(_, reads)| reads.iter().all(|s| p.slots.contains(s) || known.contains(s))).map(|(c, _)| *c).collect();
        if let Some(e) = self.found.get(&(n, its.clone())) {
            return *e;
        }
        let e = match &p.tree {
            Tree::Item(i) => {
                let node = item_node(self.f, *i, its.iter().map(|c| self.conditions[*c].clone()).collect(), known, &[]);
                (node.rows, node.cost)
            }
            Tree::Join { left, .. } => {
                let mut slots = BTreeSet::new();
                tree_slots(self.f, left, &mut slots);
                (UNKNOWN_ROWS, UNKNOWN_ROWS * SEEK)
            }
        };
        self.found.insert((n, its), e);
        e
    }
}

/// `left` joined with a tree it is before: by looking up each left row's matches, or by a hash table.
fn join_pair(f: &From, left: Node, right: Tree, right_slots: &BTreeSet<usize>, on: Vec<Expr>, kind: Join, known: &BTreeSet<usize>) -> Node {
    // Conditions on the right side alone, or on both, can choose its index. In a LEFT join those on
    // the left side alone decide whether there's a match: they stay with the join.
    let mut both = known.clone();
    both.extend(right_slots);
    let (inside, stay): (Vec<_>, Vec<_>) = on.into_iter().partition(|c| movable(c) && reads_only(c, &both) && c.slots().iter().any(|s| right_slots.contains(s)));
    let mut needs = BTreeSet::new();
    lateral_reads(f, &right, &mut needs);
    let lateral = needs.iter().any(|s| known.contains(s));

    let mut keys = Vec::new();
    let mut rest = stay.clone();
    let mut alone = Vec::new();
    for c in &inside {
        match hash_key(c, known, right_slots, f.exact || c.slots().iter().any(|s| f.found.contains(s))) {
            Some(k) => keys.push(k),
            None if reads_only(c, right_slots) => alone.push(c.clone()),
            None => rest.push(c.clone()),
        }
    }
    let hashed = (!keys.is_empty() && !lateral).then(|| {
        let whole = tree_node(f, right.clone(), alone, &BTreeSet::new(), &[]);
        let cost = left.cost + whole.cost + left.rows + whole.rows * 1.5;
        (whole, cost)
    });
    let looked_up = tree_node(f, right, inside, known, &[]);
    let rows = match kind {
        Join::Left => (left.rows * looked_up.rows).max(left.rows),
        _ => left.rows * looked_up.rows,
    };
    let loop_cost = left.cost + left.rows * looked_up.cost.max(1.0);
    match hashed {
        // Reading the whole right side again for each left row is never worth it: a wrong count of the
        // left side would cost minutes, and a hash table costs one reading.
        // (A hash table that doesn't fit goes to disk by pieces, and its rows come in no order.)
        Some((whole, cost)) if cost < loop_cost && !f.led || reads_whole(&looked_up) => {
            let op = Op::HashJoin { left: Arc::new(left), right: Arc::new(whole), kind, keys, on: rest };
            Node { op, rows, cost: cost + rows }
        }
        _ => {
            let (first, on) = stay.into_iter().partition(|c| movable(c) && !c.slots().iter().any(|s| right_slots.contains(s)));
            Node { op: Op::NestedLoop { left: Arc::new(left), right: Arc::new(looked_up), kind, first, on }, rows, cost: loop_cost + rows }
        }
    }
}

/// Nothing of the row to its left narrows it down.
fn reads_whole(n: &Node) -> bool {
    match &n.op {
        Op::Scan(s) => matches!(s.access, Access::Full),
        Op::Filter { input, .. } => reads_whole(input),
        _ => true,
    }
}

/// `left = right` with a side of each, whose equality is the same as their hash keys' equality:
/// both sides have one type, or compare as integers or as text of one collation.
fn hash_key(c: &Expr, known: &BTreeSet<usize>, right: &BTreeSet<usize>, exact: bool) -> Option<HashKey> {
    let ExprKind::Compare(op @ (Compare::Eq | Compare::NullSafeEq), a, b, by) = &c.kind else { return None };
    if !matches!(by.0.by, As::Int | As::Str(_)) && a.ty != b.ty {
        return None;
    }
    let side = |e: &Expr, of: &BTreeSet<usize>| !e.slots().is_empty() && reads_only(e, of);
    let (l, r) = match () {
        _ if side(a, known) && side(b, right) => (a, b),
        _ if side(b, known) && side(a, right) => (b, a),
        _ => return None,
    };
    let exact = exact && a.ty.kind == Kind::Decimal && b.ty.kind == Kind::Decimal;
    Some(HashKey { left: (**l).clone(), right: (**r).clone(), by: by.clone(), null_safe: *op == Compare::NullSafeEq, exact })
}

/// It can be asked where its slots are first known: it changes nothing, and isn't asked anew for a
/// reason (`RAND()`).
/// Whether a column of `ty` has the order of its index in a comparison with this, which becomes a key of that type;
/// and then whether one value of the column at most equals it. (Beside a double an integer is one too, and past 2^53
/// several are the same one.)
fn same_order(by: As, ty: &Type, other: &Expr) -> Option<bool> {
    if matches!(other.kind, ExprKind::Const(Value::Real(r)) if r.is_nan()) || other.any(&mut |e| matches!(e.kind, ExprKind::Refused(_))) {
        return None;
    }
    // Nothing equals it, whatever is compared, or what is NULL.
    if matches!(other.kind, ExprKind::Const(Value::Null)) {
        return Some(true);
    }
    let whole = ty.is_integer() && !matches!(ty.kind, Kind::Year | Kind::Bit);
    let number = match &other.kind {
        ExprKind::Const(Value::Bytes(b)) if other.ty.is_string() && !other.ty.literal_bits && !other.ty.dated => std::str::from_utf8(b).ok().and_then(|s| s.parse::<f64>().ok()),
        ExprKind::Const(Value::Int(n)) => Some(*n as f64),
        ExprKind::Const(Value::UInt(n)) => Some(*n as f64),
        ExprKind::Const(Value::Real(r)) => Some(*r),
        _ => None,
    }.filter(|n| n.is_finite());
    // A text that isn't a number all through is one too as a double: '2 ', '2abc' and ''. The key is made of the same.
    let real = number.or_else(|| match &other.kind {
        ExprKind::Const(v @ Value::Bytes(_)) if other.ty.is_string() && !other.ty.literal_bits && !other.ty.dated => mysql_types::cast::to_f64(v, &other.ty, &mut mysql_types::Env::default()).ok(),
        _ => None,
    });
    let small = real.is_some_and(|n| n.abs() < (1u64 << 53) as f64);
    let same = match by {
        As::Int => ty.is_integer(),
        As::Decimal => ty.kind == Kind::Decimal || ty.is_integer() && other.ty.is_integer() || whole && (other.ty.kind == Kind::Decimal || other.ty.is_string() && number.is_some()),
        As::Str(c) => ty.is_string() && ty.collation == c,
        // (A text may be no date, which is an error, or comes before all of them.)
        As::DateTime => ty.has_date() && other.ty.has_date() && !(ty.kind == Kind::Date && other.ty.kind != Kind::Date),
        As::Time => ty.kind == Kind::Time && other.ty.kind == Kind::Time,
        As::Real => match ty.kind {
            Kind::Double => true,
            Kind::Float => other.ty.is_numeric() || real.is_some(),
            // A decimal of 15 digits is another double than the next one.
            Kind::Decimal if other.ty.is_real() => return Some(ty.length <= 15),
            _ if whole && other.ty.is_real() => return Some(ty.kind != Kind::BigInt || small),
            _ => whole && small,
        },
        // A YEAR is compared by rules of its own for two digits.
        As::Null | As::Json | As::Year => false,
    };
    same.then_some(true)
}

/// These are one column, for which an index can be asked.
pub fn is_indexed(f: &From, exprs: &[Expr]) -> bool {
    let [Expr { kind: ExprKind::Slot(slot), .. }] = exprs else { return false };
    f.items.iter().any(|i| match i {
        Item::Table { table, first_slot, hints, .. } => table.columns.get(slot.wrapping_sub(*first_slot)).is_some_and(|c| {
            let first = |n: usize| table.parts(&table.indexes[n]).first().is_some_and(|p| p.column == c.id && p.prefix.is_none());
            (0..table.indexes.len()).any(|n| usable(table, n, hints) && first(n))
        }),
        _ => false,
    })
}

/// `day = integer` of two tables, where an index has the days: MySQL looks the integer up as a day, and one that is none ends a
/// strict change, whichever row would have been found. (Without an index both are numbers, and nothing is wrong with either;
/// nor where the days come first, on the left side of a LEFT JOIN.)
fn asks_for_days(f: &mut From) {
    let table_of: BTreeMap<usize, usize> = f.items.iter().enumerate().flat_map(|(n, i)| item_slots(i).map(move |s| (s, n))).collect();
    let days: BTreeSet<usize> = f.items.iter().filter_map(|i| if let Item::Table { table, first_slot, hints, .. } = i { Some((table, *first_slot, hints)) } else { None })
        .flat_map(|(table, first, hints)| {
            let leads = |n: usize| usable(table, n, hints).then(|| table.parts(&table.indexes[n]).first().map(|p| p.column)).flatten();
            let led: BTreeSet<u32> = (0..table.indexes.len()).filter_map(leads).collect();
            let day = |c: &crate::catalog::Column| led.contains(&c.id) && matches!(&c.ty.kind[..], "date" | "datetime" | "timestamp" | "time");
            table.columns.iter().enumerate().filter(|(_, c)| day(c)).map(|(n, _)| first + n).collect::<Vec<_>>()
        })
        .collect();
    if days.is_empty() {
        return;
    }
    // What each ON of a LEFT JOIN has on its left side.
    fn lefts(t: &Tree, out: &mut Vec<(BTreeSet<usize>, usize)>) {
        if let Tree::Join { left, right, kind, on } = t {
            let (mut items, mut reads) = (Vec::new(), BTreeSet::new());
            items_and_reads(left, &mut items, &mut reads);
            let items = if *kind == Join::Left { items.into_iter().collect() } else { BTreeSet::new() };
            out.push((items, on.len()));
            crate::walk::deeper(|| lefts(left, out));
            crate::walk::deeper(|| lefts(right, out));
        }
    }
    let mut first = Vec::new();
    f.tree.iter().for_each(|t| lefts(t, &mut first));
    // In the order of `conditions_mut`: those of WHERE, and then each join's.
    let of_where = f.filter.len();
    let first: Vec<BTreeSet<usize>> = std::iter::repeat_n(BTreeSet::new(), of_where).chain(first.into_iter().flat_map(|(items, n)| std::iter::repeat_n(items, n))).collect();
    for (c, first) in f.conditions_mut().into_iter().zip(first) {
        if let ExprKind::Compare(Compare::Eq | Compare::NullSafeEq, a, b, by) = &mut c.kind {
            let is_day = |e: &Expr| matches!(e.kind, ExprKind::Slot(s) if days.contains(&s));
            // (What is the same for every row is nothing that an index is asked for row by row.)
            let varies = |e: &Expr| e.any(&mut |e| matches!(e.kind, ExprKind::Slot(_) | ExprKind::Outer(..)));
            let is_number = |e: &Expr, day: &Expr| {
                let here = day.slots().first().and_then(|s| table_of.get(s));
                e.ty.is_integer() && varies(e) && !e.slots().iter().any(|s| table_of.get(s) == here) && !here.is_some_and(|i| first.contains(i))
            };
            by.0.key = [is_day(a) && is_number(b, a), is_day(b) && is_number(a, b)];
        }
    }
}

/// `number = text` for a text of another row: the rows of the number it says are looked up, 0 for one that says none, and
/// then compared. So a strict change is refused by a text that is no number only where a row has that key, as in MySQL: what
/// is in no table can be cleaned up.
fn is_number_in_text(op: Compare, by: As, ty: &Type, other: &Expr) -> bool {
    let whole = ty.is_integer() && !matches!(ty.kind, Kind::Year | Kind::Bit);
    op == Compare::Eq && by == As::Real && (whole || ty.is_real()) && other.ty.is_string() && !other.ty.literal_bits && !matches!(other.kind, ExprKind::Const(_) | ExprKind::Refused(_))
}

fn movable(e: &Expr) -> bool {
    !e.any(&mut |e| match &e.kind {
        ExprKind::AssignUserVar(..) | ExprKind::UserVar(_) | ExprKind::UserLock(..) => true,
        ExprKind::Stored(call, _) => !call.routine.deterministic,
        ExprKind::Call { function, .. } => function.0.volatility() == mysql_types::func::Volatility::Volatile,
        // It reads this block's row, by slots that aren't seen here.
        ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. } => true,
        _ => false,
    })
}

fn reads_only(e: &Expr, slots: &BTreeSet<usize>) -> bool {
    e.slots().iter().all(|s| slots.contains(s))
}

/// What a condition gives a variable is for the row that it lets through, and a scan looks at many rows at once. So such a condition, one that
/// reads the variable, and what is asked after them stand behind the scan. (One that locks its rows takes them one by one.)
fn item_node(f: &From, i: usize, conditions: Vec<Expr>, known: &BTreeSet<usize>, order: &[(usize, bool)]) -> Node {
    let mut node = item_node_here(f, i, conditions, known, order);
    if let Op::Scan(s) = &mut node.op && s.lock.is_none() && let Some(at) = crate::plan::goes_row_by_row(&s.filter) {
        let last = Arc::make_mut(s).filter.split_off(at);
        return filter(node, last);
    }
    node
}

fn item_node_here(f: &From, i: usize, conditions: Vec<Expr>, known: &BTreeSet<usize>, order: &[(usize, bool)]) -> Node {
    match &f.items[i] {
        Item::Derived { slots, query, lateral, shown } => {
            let (rows, cost) = (query.root.rows, query.root.cost);
            filter(Node { op: Op::Derived { slots: slots.clone(), query: query.clone(), lateral: *lateral, shown: *shown }, rows, cost }, conditions)
        }
        Item::Rows { slots, rows } => {
            let n = rows.len() as f64;
            filter(Node { op: Op::Rows { slots: slots.clone(), rows: rows.clone() }, rows: n, cost: n }, conditions)
        }
        Item::Working { slots, id } => filter(Node { op: Op::Working { slots: slots.clone(), id: *id }, rows: 100.0, cost: 100.0 }, conditions),
        Item::Table { table, alias, first_slot, lock, hints, key_slot, partitions } => {
            let own = item_slots(&f.items[i]);
            let columns: Vec<usize> = own.clone().filter(|s| f.used.contains(s)).map(|s| s - first_slot).collect();
            let mut ask = Ask { table, first: *first_slot, own: &own, conditions: &conditions, known, columns: &columns, order, limit: f.limit, led: f.led && !order.is_empty(), read: (1.0, 1.0), one: true, local: f.local };
            let wanted = partitions.as_ref().map(|chosen| Wanted {
                main: ask.known(&chosen.placed.main),
                sub: chosen.placed.sub.as_ref().map_or(Known::Nothing, |s| ask.known(s)),
                chosen: chosen.clone(),
            });
            if let Some(w) = &wanted {
                (ask.read, ask.one) = (w.about(), w.is_one());
            }
            let allowed = |n: usize| usable(table, n, hints);
            let forced = hints.iter().any(|h| h.kind == IndexHintKind::Force);
            let mut choices: Vec<Choice> = (0..table.indexes.len()).filter(|n| allowed(*n)).filter_map(|n| ask.choice(n)).collect();
            // FORCE INDEX: a scan of the table only when nothing else can be.
            if forced {
                choices.retain(|c| c.index != 0 || !matches!(c.access, Access::Full));
            }
            // An index that has the rows of a condition in the order asked for passes some of those that reading all in that
            // order passes, and no others: whatever is counted, it locks no more.
            let full = |c: &Choice| matches!(c.access, Access::Full);
            if lock.is_some() && choices.iter().any(|c| c.stops && !full(c)) {
                choices.retain(|c| !(c.stops && full(c)));
            }
            // Rows that are read to be locked are locked one and all, so the way that locks the fewest is taken: a
            // condition that an index can ask for, or the order that a LIMIT ends early (the next job of a queue), if
            // so few rows are passed on the way there. And nobody waits for rows it isn't about.
            // How many there are is looked up, not guessed: where fewer than the LIMIT wants, the order is read to its end.
            // Where they are isn't known. The jobs that wait mostly come after all that are done: so at worst.
            let mut about = None;
            if let (Some(_), Some((looks, env)), true) = (lock, &f.looks, choices.iter().any(|c| c.stops)) {
                let mut env = env.clone();
                let mut counted = Vec::new();
                for c in &mut choices {
                    if let Some(n) = crate::exec::scan::constant_ranges(table, c.index, &c.access, &mut env).and_then(|r| looks.rows(r)) {
                        c.reads = n.about.min(ask.table_rows()).max(n.least);
                        // What is only guessed may be far more than there is, and then reading in order looks cheap.
                        counted.push((n.least, c.answered.clone()));
                    }
                }
                // What an index was asked for a condition by itself is its share of the table.
                let share = |n: usize| counted.iter().find(|(_, a)| a[..] == [n]).map(|(rows, _)| (rows / ask.table_rows()).min(1.0));
                // Of those only some hold for the rest of what is asked.
                let hold = |(n, answered): &(f64, Vec<usize>)| n * ask.passes_by(answered, share);
                about = counted.iter().map(hold).reduce(f64::min);
            }
            let narrow = choices.iter().any(|c| !full(c));
            let (query, lets_go) = f.looks.as_ref().map_or((false, false), |(looks, _)| (looks.query, looks.lets_go));
            let asked = choices.iter().filter(|c| !c.stops).map(|c| c.reads).reduce(f64::min).unwrap_or(f64::MAX);
            // Passing a row that somebody else has locked is a wait, for a job of another queue perhaps, but not with SKIP
            // LOCKED. The server risks it too where the other way has many rows; where they are few, neither does.
            let passes = lock.is_some_and(|l| l.wait == Wait::Skip) || asked >= 100.0;
            let locks = |c: &Choice| match (f.limit.filter(|_| c.stops), about) {
                (Some(l), Some(about)) => {
                    let worst = (c.reads - about.min(c.reads) + l).min(c.reads);
                    match query && passes {
                        // It takes time to pass rows, but no locks: as long as that isn't much more than the other way.
                        true if lets_go && worst <= 3.0 * asked => l.min(worst),
                        // Where it is about the same at worst, it is mostly less.
                        true => worst * 0.9,
                        false => worst,
                    }
                }
                (Some(l), None) if !narrow => l.min(c.reads),
                _ => c.reads,
            };
            // Of two that lock as many, not the one that passes rows the condition has nothing to do with: where they
            // are is chance, and it may pass all of them.
            let key = |c: &Choice| if lock.is_some() { (locks(c), full(c) && narrow, c.cost) } else { (0.0, false, c.cost) };
            let mut best = choices.into_iter().reduce(|a, b| if key(&b) < key(&a) { b } else { a });
            // A FULLTEXT index is the way to the rows it finds, whatever else there is.
            let search = conditions.iter().position(|c| matches!(&c.kind, ExprKind::Match(k, _) if key_slot.is_some_and(|s| k.kind == ExprKind::Slot(s))));
            if let Some(ExprKind::Match(_, s)) = search.map(|n| &conditions[n].kind) {
                let answered = vec![search.expect("just found")];
                let rows = (ask.table_rows() * 0.01).max(1.0);
                best = Some(Choice { index: 0, access: Access::Found(s.clone()), covering: true, reverse: false, rows: rows * ask.passes(&answered), answered, cost: rows * SEEK, stops: false, reads: rows });
            }
            let c = best.unwrap_or_else(|| ask.whole());
            let filter = conditions.iter().enumerate().filter(|(n, _)| !c.answered.contains(n)).map(|(_, e)| e.clone()).collect();
            let scan = Scan {
                table: table.clone(),
                alias: alias.clone(),
                first_slot: *first_slot,
                columns: columns.clone(),
                index: c.index,
                access: c.access,
                partitions: wanted,
                covering: c.covering,
                key_slot: *key_slot,
                reverse: c.reverse,
                filter,
                lock: *lock,
            };
            Node { op: Op::Scan(Arc::new(scan)), rows: c.rows, cost: c.cost }
        }
    }
}

/// An index a query may use: not invisible, not FULLTEXT, and as the hints say.
pub fn usable(t: &Table, n: usize, hints: &[IndexHint]) -> bool {
    let i = &t.indexes[n];
    if i.kind == IndexKind::FullText || i.invisible {
        return false;
    }
    let named = |h: &IndexHint| h.indexes.iter().any(|x| crate::catalog::same_name(&x.name, &i.name));
    let ignored = hints.iter().any(|h| h.kind == IndexHintKind::Ignore && named(h));
    let mut chosen = hints.iter().filter(|h| h.kind != IndexHintKind::Ignore && h.scope.is_none()).peekable();
    // The clustered index is the table itself: it can always be read whole.
    n == 0 || !ignored && (chosen.peek().is_none() || chosen.any(named))
}

/// What one table is asked for.
struct Ask<'a> {
    table: &'a Arc<Table>,
    first: usize,
    own: &'a Range<usize>,
    conditions: &'a [Expr],
    known: &'a BTreeSet<usize>,
    columns: &'a [usize],
    order: &'a [(usize, bool)],
    limit: Option<f64>,
    /// Only what gives the order will do.
    led: bool,
    /// About how many partitions are read, and of how many; and that it is one.
    read: (f64, f64),
    one: bool,
    /// [`From::local`]
    local: bool,
}

/// A way to read a table.
struct Choice {
    index: usize,
    access: Access,
    covering: bool,
    reverse: bool,
    /// Conditions the access answers by itself, by number.
    answered: Vec<usize>,
    rows: f64,
    cost: f64,
    /// In the order asked for, and no more of it are read than a LIMIT wants.
    stops: bool,
    /// About how many rows it reads if it goes on to its end, by what is known: bounds may leave them all.
    reads: f64,
}

impl Ask<'_> {
    fn whole(&self) -> Choice {
        let rows = self.read_rows();
        let (_, reverse) = self.order_of(0, 0).unwrap_or((false, false));
        Choice { index: 0, access: Access::Full, covering: true, reverse, answered: vec![], rows: rows * self.passes(&[]), cost: rows + WHOLE, stops: false, reads: rows }
    }

    fn table_rows(&self) -> f64 {
        self.table.stats.as_ref().map_or(UNKNOWN_ROWS, |s| s.rows.max(1) as f64)
    }

    /// Of the partitions that are read.
    fn read_rows(&self) -> f64 {
        (self.table_rows() * self.read.0 / self.read.1).max(1.0)
    }

    /// What the conditions say of the columns that a partitioning function reads.
    fn known(&self, f: &Function) -> Known {
        let mut columns: Vec<usize> = f.args.iter().flat_map(|a| a.slots()).collect();
        columns.sort_unstable();
        columns.dedup();
        // One local time can be two moments, in two partitions.
        let moment = |c: usize| self.table.columns[c].ty.kind == "timestamp";
        let equal = |c: usize| {
            let mut its = self.conditions.iter().filter_map(|x| self.operand(x, c));
            let one = its.find(|(op, _)| matches!(op, Compare::Eq | Compare::NullSafeEq)).map(|(_, e)| vec![e.clone()]);
            one.or_else(|| self.conditions.iter().find_map(|x| self.list(x, c)))
        };
        if !columns.iter().any(|c| moment(*c)) {
            let each: Option<Vec<_>> = columns.iter().map(|c| equal(*c).map(|v| (*c, v))).collect();
            if let Some(each) = each.filter(|e| few(e)) {
                return Known::Equal(each);
            }
        }
        let Some(column) = follows(f).map(|f| f.column) else { return Known::Nothing };
        let (mut low, mut high) = (None, None);
        for (op, e) in self.conditions.iter().filter_map(|x| self.operand(x, column)) {
            let (is_low, is_high) = (matches!(op, Compare::Gt | Compare::Ge | Compare::Eq), matches!(op, Compare::Lt | Compare::Le | Compare::Eq));
            let included = !matches!(op, Compare::Gt | Compare::Lt);
            if is_low && low.is_none() {
                low = Some((e.clone(), included));
            }
            if is_high && high.is_none() {
                high = Some((e.clone(), included));
            }
        }
        if low.is_none() && high.is_none() { Known::Nothing } else { Known::Between { column, low, high } }
    }

    /// The share of rows that conditions let through, but for those `answered`.
    fn passes(&self, answered: &[usize]) -> f64 {
        self.passes_by(answered, |_| None)
    }

    /// [`Ask::passes`], where the share of some is known.
    fn passes_by(&self, answered: &[usize], share: impl Fn(usize) -> Option<f64>) -> f64 {
        self.conditions.iter().enumerate().filter(|(n, _)| !answered.contains(n)).map(|(n, c)| share(n).unwrap_or(match &c.kind {
            ExprKind::Compare(Compare::Eq | Compare::NullSafeEq, ..) => 0.1,
            ExprKind::Compare(Compare::Ne, ..) => 0.9,
            ExprKind::In(..) | ExprKind::InRows(..) => 0.2,
            _ => 0.33,
        })).product::<f64>().max(1e-6)
    }

    /// What it costs to read on in the order asked for until LIMIT has its rows, of the `out` there are.
    fn until_enough(&self, cost: f64, out: f64) -> f64 {
        match self.limit.filter(|_| !self.led) {
            Some(l) => cost * (l / out.max(1.0)).min(1.0) + SEEK,
            None => cost,
        }
    }

    /// Does the index give the order asked for, once its first `fixed` parts have one value? The
    /// second says whether it's read from its end.
    fn order_of(&self, index: usize, fixed: usize) -> Option<(bool, bool)> {
        // Each partition is in order, one after the other.
        if self.order.is_empty() || !self.one {
            return None;
        }
        let i = &self.table.indexes[index];
        let suffix = if index == 0 { vec![] } else { self.table.key_suffix(i).collect() };
        let parts: Vec<_> = self.table.parts(i).iter().chain(suffix).collect();
        let constant: Vec<u32> = parts[..fixed].iter().map(|p| p.column).collect();
        let mut at = fixed;
        let mut reverse = None;
        for (slot, desc) in self.order {
            let column = &self.table.columns[slot - self.first];
            if constant.contains(&column.id) {
                continue;
            }
            let p = parts.get(at)?;
            // An ENUM sorts by its number in both; a prefix sorts by a part of the value.
            if p.column != column.id || p.prefix.is_some() || *reverse.get_or_insert(p.desc != *desc) != (p.desc != *desc) {
                return None;
            }
            at += 1;
        }
        Some((true, reverse.unwrap_or(false)))
    }

    /// The value a condition compares this column with, when an index can be asked for just that: it's
    /// known before the row is, and compares as the index sorts.
    fn operand<'e>(&self, c: &'e Expr, column: usize) -> Option<(Compare, &'e Expr)> {
        self.compared(c, column).filter(|(.., one)| *one).map(|(op, e, _)| (op, e))
    }

    /// [`Ask::operand`], and whether at most one value of the column equals it: see [`same_order`].
    fn compared<'e>(&self, c: &'e Expr, column: usize) -> Option<(Compare, &'e Expr, bool)> {
        let ExprKind::Compare(op, a, b, by) = &c.kind else { return None };
        let slot = ExprKind::Slot(self.first + column);
        let (op, other) = match () {
            _ if a.kind == slot => (*op, &**b),
            _ if b.kind == slot => (op.flipped(), &**a),
            _ => return None,
        };
        let here = self.own.clone();
        let known = other.slots().iter().all(|s| self.known.contains(s) && !here.contains(s));
        let ty = if a.kind == slot { &a.ty } else { &b.ty };
        let one = match is_number_in_text(op, by.0.by, ty, other) {
            true => false,
            false => same_order(by.0.by, ty, other)?,
        };
        (known && movable(other)).then_some((op, other, one))
    }

    /// The best access through an index; `None` when reading it is no better than the table.
    fn choice(&self, index: usize) -> Option<Choice> {
        let i = &self.table.indexes[index];
        let covering = index == 0 || self.covers(index);
        let mut prefix = Vec::new();
        let mut null_safe = Vec::new();
        let mut answered = Vec::new();
        let (mut low, mut high) = (Bound::Unbounded, Bound::Unbounded);
        let mut several: Option<Vec<Expr>> = None;
        let mut like = None;
        // The bounds are one value.
        let mut equal = false;
        let position = |id: u32| self.table.columns.iter().position(|c| c.id == id);
        let parts = self.table.parts(i);
        let within = self.table.within(i);
        for p in parts {
            let Some(column) = position(p.column) else { break };
            // A key of the first characters finds more than the value, and one local time can be
            // two of UTC: the condition stays.
            let exact = p.prefix.is_none() && self.table.columns[column].ty.kind != "timestamp";
            let mut its = self.conditions.iter().enumerate().filter_map(|(n, c)| self.compared(c, column).map(|(op, e, one)| (n, op, e, one)));
            // A local time that was twice is two values.
            let twice = self.local && self.table.columns[column].ty.kind == "timestamp";
            if let Some((n, op, e, _)) = its.clone().find(|(_, op, _, one)| matches!(op, Compare::Eq | Compare::NullSafeEq) && *one && !twice) {
                prefix.push(e.clone());
                null_safe.push(op == Compare::NullSafeEq);
                if exact {
                    answered.push(n);
                }
                continue;
            }
            // `a IN (1, 2)` at the end of a prefix is one range for each value.
            let list = self.conditions.iter().enumerate().find_map(|(n, c)| self.list(c, column).map(|l| (n, l)));
            if let Some((n, list)) = list {
                several = Some(list);
                if exact {
                    answered.push(n);
                }
                break;
            }
            // A unique index has all that its characters weigh, which isn't in the order of whole texts.
            if i.is_unique() && p.prefix.is_some() && self.table.columns[column].ty.to_type().is_ok_and(|t| t.collation.is_unicodes()) {
                break;
            }
            // Bounds of a descending part are its other way round, and NULL sorts first in both.
            for (n, op, e, one) in its.by_ref() {
                let exact = exact && one;
                let bound = if matches!(op, Compare::Lt | Compare::Gt) && exact { Bound::Excluded(e.clone()) } else { Bound::Included(e.clone()) };
                if op == Compare::Eq && matches!((&low, &high), (Bound::Unbounded, Bound::Unbounded)) {
                    (low, high) = (bound.clone(), bound);
                    equal = true;
                    continue;
                }
                let end = match op {
                    Compare::Gt | Compare::Ge => &mut low,
                    Compare::Lt | Compare::Le => &mut high,
                    _ => continue,
                };
                if matches!(end, Bound::Unbounded) {
                    *end = bound;
                    if exact {
                        answered.push(n);
                    }
                }
            }
            // Bounds say as much as a pattern's beginning, or are few.
            if matches!((&low, &high), (Bound::Unbounded, Bound::Unbounded)) {
                like = self.conditions.iter().find(|c| self.begins(c, column)).cloned();
            }
            break;
        }
        let ranged = like.is_some() || !matches!((&low, &high), (Bound::Unbounded, Bound::Unbounded));
        let fixed = prefix.len();
        let (ordered, reverse) = if several.is_some() { (false, false) } else { self.order_of(index, fixed).unwrap_or((false, false)) };
        let rows = self.read_rows();
        if prefix.is_empty() && several.is_none() && !ranged {
            // Read whole: for its order, or because it's narrower than the table.
            if index != 0 && !covering && !(ordered && (self.led || self.limit.is_some())) || self.led && !ordered {
                return None;
            }
            let per_row = if index == 0 { 1.0 } else if covering { 0.7 } else { 1.0 + SEEK };
            let mut cost = rows * per_row + WHOLE;
            let out = rows * self.passes(&[]);
            if ordered {
                cost = self.until_enough(cost, out);
            } else if !self.order.is_empty() {
                cost += rows * rows.log2().max(1.0) * 0.1;
            }
            return Some(Choice { index, access: Access::Full, covering, reverse, answered: vec![], rows: out, cost, stops: ordered && self.limit.is_some(), reads: rows });
        }
        // Conditions a unique key answers, `<=>` of a NULL apart, find one row.
        let whole_key = |fixed: usize| i.is_key() && fixed == parts.len() && parts.iter().all(|p| p.prefix.is_none()) && !null_safe.contains(&true);
        let mut found = match fixed {
            0 => rows,
            n if whole_key(n) => 1.0,
            n => self.table.distinct(i.id, n + within).map(|d| d / self.read.1).map_or((rows * 0.1f64.powi(n as i32)).max(1.0), |d| (rows / d).max(1.0)),
        };
        let mut ranges = 1.0;
        let mut bounded = None;
        let access = match several {
            Some(list) => {
                ranges = list.len() as f64;
                let one = |v: Expr| {
                    let mut key = prefix.clone();
                    key.push(v);
                    key
                };
                let keys: Vec<Vec<Expr>> = list.into_iter().map(one).collect();
                if whole_key(fixed + 1) {
                    found = ranges;
                    Access::Points(keys)
                } else {
                    let each = self.table.distinct(i.id, fixed + 1 + within).map(|d| d / self.read.1).map_or(found * 0.1, |d| rows / d);
                    found = (each.max(1.0) * ranges).min(found);
                    let safe = |n: usize| null_safe.iter().copied().chain(std::iter::repeat(false)).take(n).collect();
                    Access::Ranges(keys.into_iter().map(|k| KeyRange { null_safe: safe(k.len()), prefix: k, low: Bound::Unbounded, high: Bound::Unbounded, like: None }).collect())
                }
            }
            None if whole_key(fixed) => Access::Points(vec![prefix]),
            None => {
                if equal {
                    found = match i.is_key() && fixed + 1 == parts.len() {
                        true => 1.0,
                        false => self.table.distinct(i.id, fixed + 1 + within).map(|d| d / self.read.1).map_or(found * 0.1, |d| rows / d).max(1.0),
                    };
                } else if ranged {
                    bounded = Some(found);
                    let both = like.is_some() || !matches!(low, Bound::Unbounded) && !matches!(high, Bound::Unbounded);
                    found = (found * if both { 0.1 } else { 0.3 }).max(1.0);
                }
                Access::Ranges(vec![KeyRange { prefix, null_safe, low, high, like }])
            }
        };
        let per_row = if covering { 0.7 } else { 1.0 + SEEK };
        let mut cost = SEEK * ranges * self.read.0 + found * per_row;
        let one_row = matches!(&access, Access::Points(p) if p.len() == 1);
        if ordered {
            cost = self.until_enough(cost, found * self.passes(&answered));
        } else if self.led && !one_row {
            return None;
        } else if !self.order.is_empty() {
            cost += found * found.log2().max(1.0) * 0.1;
        }
        Some(Choice { index, access, covering, reverse, rows: (found * self.passes(&answered)).max(0.01), answered, cost, stops: ordered && self.limit.is_some(), reads: bounded.unwrap_or(found) })
    }

    /// `column LIKE pattern`, when the pattern says what the column begins with, in the order of its keys. The
    /// condition stays.
    fn begins(&self, c: &Expr, column: usize) -> bool {
        let ExprKind::Call { function, args } = &c.kind else { return false };
        let ty = &args.first().map_or(&c.ty, |a| &a.ty);
        if function.0.name() != "like" || args[0].kind != ExprKind::Slot(self.first + column) || !matches!(ty.kind, Kind::Char | Kind::VarChar | Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText) || ty.collation != function.0.collation {
            return false;
        }
        let known = |e: &Expr| movable(e) && e.slots().iter().all(|s| self.known.contains(s) && !self.own.contains(s));
        // A pattern that begins with a wildcard finds its rows anywhere.
        let anywhere = |e: &Expr| matches!(&e.kind, ExprKind::Const(Value::Bytes(b)) if matches!(b.first(), None | Some(b'%' | b'_')));
        args[1..].iter().all(known) && !anywhere(&args[1])
    }

    /// The constants of `column IN (…)`, without NULL and each once by its text.
    fn list(&self, c: &Expr, column: usize) -> Option<Vec<Expr>> {
        let ExprKind::In(a, list, _) = &c.kind else { return None };
        if a.kind != ExprKind::Slot(self.first + column) || list.len() > 1000 {
            return None;
        }
        let mut out: Vec<Expr> = Vec::with_capacity(list.len());
        for (e, by) in list.iter() {
            let same = matches!(by.0.by, As::Int | As::Decimal | As::Real | As::Str(_)) && same_order(by.0.by, &a.ty, e) == Some(true);
            match &e.kind {
                ExprKind::Const(Value::Null) => continue,
                // What isn't quite a number is an error only when a row is compared with it.
                ExprKind::Const(Value::Bytes(b)) if a.ty.is_numeric() && !mysql_types::cast::parse_real(b).1 => return None,
                ExprKind::Const(_) if same => {}
                _ => return None,
            }
            out.push(e.clone());
        }
        Some(out)
    }

    /// [`crate::rows::covers`]
    fn covers(&self, index: usize) -> bool {
        crate::rows::covers(self.table, index, self.columns)
    }
}

/// The scan reads in the order asked for.
fn gives_order(n: &Node, order: &[(usize, bool)]) -> bool {
    let s = match &n.op {
        Op::Scan(s) => s,
        // A left row's matches come where it was.
        Op::NestedLoop { left: input, .. } | Op::Filter { input, .. } => return gives_order(input, order),
        _ => return false,
    };
    if order.iter().any(|(slot, _)| !(s.first_slot..s.first_slot + s.table.columns.len()).contains(slot)) {
        return false;
    }
    let none = BTreeSet::new();
    let own = s.first_slot..s.first_slot + s.table.columns.len();
    let ask = Ask { table: &s.table, first: s.first_slot, own: &own, conditions: &[], known: &none, columns: &[], order, limit: None, led: false, read: (1.0, 1.0), one: s.partitions.as_ref().is_none_or(Wanted::is_one), local: false };
    let fixed = match &s.access {
        Access::Full => 0,
        Access::Points(p) if p.len() == 1 => return true,
        Access::Points(_) | Access::Found(_) => return false,
        // NULLs beside a `<=>` are one value too.
        Access::Ranges(r) if r.len() == 1 => r[0].prefix.len(),
        Access::Ranges(_) => return false,
    };
    ask.order_of(s.index, fixed) == Some((true, s.reverse))
}

pub fn filter(input: Node, on: Vec<Expr>) -> Node {
    if on.is_empty() {
        return input;
    }
    let (rows, cost) = (input.rows * 0.33, input.cost + input.rows * 0.1);
    Node { op: Op::Filter { input: Arc::new(input), on }, rows, cost }
}

pub fn project(input: Node, exprs: Vec<Expr>) -> Node {
    let (rows, cost) = (input.rows, input.cost + input.rows * 0.1);
    Node { op: Op::Project { input: Arc::new(input), exprs }, rows, cost }
}

pub fn distinct(input: Node, columns: usize) -> Node {
    let (rows, cost) = (input.rows, input.cost + input.rows);
    Node { op: Op::Distinct { input: Arc::new(input), columns }, rows, cost }
}

pub fn aggregate(input: Node, keys: Vec<Expr>, aggregates: Vec<Aggregate>, rollup: bool, shown: bool) -> Node {
    let rows = if keys.is_empty() { 1.0 } else { (input.rows * 0.1).max(1.0) };
    let cost = input.cost + input.rows;
    Node { op: Op::Aggregate { input: Arc::new(input), keys, aggregates, rollup, shown }, rows, cost }
}

pub fn window(input: Node, windows: Vec<Window>) -> Node {
    let (rows, cost) = (input.rows, input.cost + input.rows * windows.len() as f64);
    Node { op: Op::Window { input: Arc::new(input), windows }, rows, cost }
}

/// A sort that keeps no more rows than LIMIT lets through.
pub fn sort_and_limit(input: Node, by: Vec<Order>, limit: Option<Limit>) -> Node {
    let mut node = input;
    if !by.is_empty() {
        let (rows, cost) = (node.rows, node.cost + node.rows * node.rows.max(2.0).log2() * 0.1);
        node = Node { op: Op::Sort { input: Arc::new(node), by, top: limit.clone() }, rows, cost };
    }
    if let Some(limit) = limit {
        let (rows, cost) = (node.rows, node.cost);
        node = Node { op: Op::Limit { input: Arc::new(node), limit }, rows, cost };
    }
    node
}
