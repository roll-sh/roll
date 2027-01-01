//! What the binder and the planner make, and the executor runs.
//!
//! **Rows.** A query block has one row layout: every table in FROM has a range of slots, given when
//! its names are bound and the same whatever order the planner joins in. A scan fills its table's
//! range, a join fills the ranges of both sides, and an expression reads a slot by number. Grouping
//! and windows begin a new layout.
//!
//! **Subqueries.** Evaluation is synchronous and the store isn't. An expression that meets a
//! subquery whose answer it hasn't got stops and names it; the executor runs that subquery for the
//! row and evaluates again. So a subquery runs only when it is reached (`CASE`, `AND`), and one that
//! reads nothing of the outer row runs once.

use crate::catalog::Table;
use crate::exec::spill::Kept;
use crate::fulltext::Search;
use crate::userlocks::LockCall;
use crate::walk::deeper;
use mysql_types::compare::Comparator;
use mysql_types::func::Call;
use mysql_types::{Coercibility, Type, Value};
use std::collections::BTreeSet;
use std::ops::{Bound, Range};
use std::sync::Arc;

/// What a copy of an expression counts for each of its [`Expr::nodes`]: itself, and what its lists and its call take.
pub const NODE: usize = 2 * size_of::<Expr>();

/// A bound expression: every name is a slot, every node has its type.
#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub ty: Type,
    /// It can be NULL.
    pub nullable: bool,
    /// How strongly it holds on to its collation.
    pub strength: Coercibility,
}

/// By hand: each level asks for stack.
impl Clone for Expr {
    fn clone(&self) -> Expr {
        deeper(|| Expr { kind: self.kind.clone(), ty: self.ty.clone(), nullable: self.nullable, strength: self.strength })
    }
}

/// By hand for the same reason.
impl PartialEq for Expr {
    fn eq(&self, other: &Expr) -> bool {
        self.nullable == other.nullable && self.strength == other.strength && deeper(|| self.kind == other.kind && self.ty == other.ty)
    }
}

/// How two expressions' values are compared. Their types decide it, so two are equal whenever
/// what they stand between is.
#[derive(Clone, Debug)]
pub struct By(pub Comparator);

impl PartialEq for By {
    fn eq(&self, _: &By) -> bool {
        true
    }
}

/// The constants of a long IN list, all compared in one way, by [`crate::exec::key_part`].
#[derive(Debug)]
pub struct Values {
    pub by: By,
    pub keys: std::collections::HashSet<Vec<u8>>,
    pub null: bool,
}

/// They are the list's own.
impl PartialEq for Values {
    fn eq(&self, _: &Values) -> bool {
        true
    }
}

/// A function of mysql-types' registry, bound to its arguments' types: they and its name say all.
#[derive(Clone, Debug)]
pub struct Function(pub Arc<Call>, pub Takes);

impl Function {
    pub fn new(call: Call) -> Function {
        let takes = Takes::of(call.name());
        Function(Arc::new(call), takes)
    }
}

/// Which of a call's arguments are evaluated: a subquery that isn't may have too many rows, and a function that
/// isn't called writes nothing. As 8.4.13 does it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Takes {
    All,
    /// Up to the first that isn't NULL.
    ToValue,
    /// Up to the first NULL, which is the answer.
    ToNull,
    /// None after the first when that is NULL.
    Given,
    /// The second or the third, as the first says.
    If,
    /// The one of that number.
    Nth,
    /// None after a first one that is NULL.
    ToFirstNull,
    /// Those whose bits the first one has.
    Bits,
    /// Up to the one that equals the first, or is greater than it. None after a first one that is NULL.
    ToEqual,
    ToGreater,
}

impl Takes {
    fn of(name: &str) -> Takes {
        match name {
            "coalesce" | "ifnull" => Takes::ToValue,
            "if" => Takes::If,
            "elt" => Takes::Nth,
            "concat_ws" => Takes::Given,
            "nullif" => Takes::ToFirstNull,
            "make_set" => Takes::Bits,
            "field" => Takes::ToEqual,
            "interval" => Takes::ToGreater,
            "concat" | "greatest" | "least" | "replace" | "substring" | "substr" | "mid" | "like" | "date_add" | "date_sub" | "lpad" | "rpad" | "xor" => Takes::ToNull,
            _ => Takes::All,
        }
    }
}

impl PartialEq for Function {
    fn eq(&self, o: &Function) -> bool {
        self.0.name() == o.0.name()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Const(Value),
    /// A slot of the block's row.
    Slot(usize),
    /// A slot of the row an enclosing block is at: 1 is the next one out.
    Outer(usize, usize),
    UserVar(String),
    AssignUserVar(String, Box<Expr>),
    And(Vec<Expr>),
    /// (There once for all copies of the condition, as [`ExprKind::In`]'s list is: it may be long too.)
    Or(Arc<Vec<Expr>>),
    Not(Box<Expr>),
    IsNull(Box<Expr>),
    IsTrue(Box<Expr>),
    IsFalse(Box<Expr>),
    Compare(Compare, Box<Expr>, Box<Expr>, By),
    /// Pairs compared from the left, as `(a, b) < (c, d)` is.
    CompareRows(Compare, Vec<(Expr, Expr, By)>),
    /// Many constants are looked up at once: [`Values`]. (The planner copies conditions, and a list may be most of a
    /// statement: it is there once.)
    In(Box<Expr>, Arc<Vec<(Expr, By)>>, Option<Arc<Values>>),
    /// All of them hold for the one value: BETWEEN, where that isn't a small thing ([`Expr::is_light`]).
    Holds(Box<Expr>, Vec<(Compare, Expr, By)>),
    /// `(a, b) IN ((c, d), …)`: a and b are evaluated once. But a constant is one of its own beside each row, by the type
    /// of what it is compared with.
    InRows(Vec<Expr>, Vec<Vec<RowPair>>),
    /// `CASE WHEN a THEN b`: the values have this node's type.
    Case { whens: Vec<(Expr, Expr)>, otherwise: Option<Box<Expr>> },
    /// `CASE operand WHEN a THEN b`: the operand is evaluated once.
    Switch { operand: Box<Expr>, whens: Vec<(Expr, By, Expr)>, otherwise: Option<Box<Expr>> },
    /// To this node's type.
    Cast(Box<Expr>),
    Call { function: Function, args: Vec<Expr> },
    JsonValue(Box<Expr>, Arc<crate::json::Pick>),
    /// A value that doesn't fit: the error of the row that asks for it.
    Refused(Arc<str>),
    /// `MATCH … AGAINST …`: the rank of the row whose clustered key the expression is.
    Match(Box<Expr>, Arc<Search>),
    /// GET_LOCK and its like: the executor waits, not the evaluation.
    UserLock(LockCall, Vec<Expr>),
    /// A stored function. Its arguments become its parameters' types when it's called.
    Stored(Arc<StoredCall>, Vec<Expr>),
    /// The number of the partition that the values are in, or 1526.
    Partition(Arc<crate::partitions::Placed>, Vec<Expr>),
    /// The one value of [`Query::subqueries`]' nth: NULL without a row, 1242 with two.
    Scalar(usize),
    Exists(usize),
    /// `(left…) op ANY` or `ALL (nth)`; IN is `= ANY`.
    Quantified { op: Compare, all: bool, left: Vec<(Expr, By)>, query: usize, words: Words },
}

/// When a text that is no number ends a strict change that asks whether it is among a query's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Words {
    /// It is compared with each of them.
    Compared,
    /// It is only compared with those that have the number it begins with: an index was asked for that.
    Found,
    /// `NOT IN`.
    Never,
}

/// One column of a row in a list: the left side's own constant for it, if it is one, and what it's compared with.
#[derive(Clone, Debug, PartialEq)]
pub struct RowPair {
    pub left: Option<Expr>,
    pub right: Expr,
    pub by: By,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compare {
    Eq,
    NullSafeEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Compare {
    pub fn sql(self) -> &'static str {
        match self {
            Compare::Eq => "=",
            Compare::NullSafeEq => "<=>",
            Compare::Ne => "<>",
            Compare::Lt => "<",
            Compare::Le => "<=",
            Compare::Gt => ">",
            Compare::Ge => ">=",
        }
    }

    /// The operator with its sides changed: `a < b` is `b > a`.
    pub fn flipped(self) -> Compare {
        match self {
            Compare::Lt => Compare::Gt,
            Compare::Le => Compare::Ge,
            Compare::Gt => Compare::Lt,
            Compare::Ge => Compare::Le,
            same => same,
        }
    }

    pub fn holds(self, o: std::cmp::Ordering) -> bool {
        match self {
            Compare::Eq | Compare::NullSafeEq => o.is_eq(),
            Compare::Ne => o.is_ne(),
            Compare::Lt => o.is_lt(),
            Compare::Le => o.is_le(),
            Compare::Gt => o.is_gt(),
            Compare::Ge => o.is_ge(),
        }
    }
}

/// A whole query, or a subquery.
/// A query that is a join and nothing more, before it was planned: a block that names it in FROM can
/// take its tables in, so that its own conditions choose their indexes.
pub struct Plain {
    pub from: crate::planner::From,
    /// What it answers, over the join's row.
    pub exprs: Vec<Expr>,
}

impl std::fmt::Debug for Plain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Plain")
    }
}

#[derive(Clone, Debug)]
pub struct Query {
    pub plain: Option<Arc<Plain>>,
    /// It answers a table's column that an index can be asked for.
    pub indexed: bool,
    pub root: Node,
    /// Slots of the block's rows.
    pub width: usize,
    /// The columns it answers, from slot 0 on. The row may have more after them (sort keys).
    pub columns: Vec<Output>,
    pub subqueries: Arc<[Subquery]>,
    /// How many steps lie in one another in it, those of the queries inside it too.
    pub depth: usize,
    /// SQL_CALC_FOUND_ROWS: it gives all rows, of which so many are passed over and so many are the answer.
    pub counts: Option<(u64, u64)>,
    /// A common table: it reads no row around it and is the same each time, so that a statement makes it once wherever it
    /// is named. (One inside the next would be made twice for each level otherwise.)
    pub free: bool,
    /// Named in FROM it is a table of its own there, not a part of the query that names it: [`crate::digits`].
    pub apart: bool,
    /// WHERE gives a whole unique key of one of its tables: [`crate::digits::is_by_key`].
    pub by_key: bool,
    /// It has an aggregate, HAVING or a window function: IN and EXISTS can't join it.
    pub gathers: bool,
    /// It reads the row around it otherwise than by `its = around`: [`crate::digits::reads_otherwise`].
    pub otherwise: bool,
    /// And one that takes in a condition from there.
    pub takes: bool,
    /// Branches of it have texts of columns with two collations.
    pub mixed: bool,
    /// Which of its columns decide others.
    pub rules: Option<Arc<crate::bind::depends::Rules>>,
    /// [`Query::reads_out_of_order`]
    pub out_of_order: Option<String>,
}

/// More is refused: common tables that each name the one before nest without a high tree.
pub const DEEPEST: usize = 600;

#[derive(Clone, Debug)]
pub struct Subquery {
    pub query: Arc<Query>,
    /// It reads nothing of the rows around it, and is the same each time: run once.
    pub once: bool,
    /// Nor of any row further out.
    pub free: bool,
    /// It isn't the same each time, whatever the rows around it are: a user variable, a stored function.
    pub varying: bool,
    /// What it finds is kept with the digits its columns show.
    pub shown: bool,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub name: String,
    pub ty: Type,
    /// How much its collation weighs beside another's.
    pub strength: Coercibility,
    pub nullable: bool,
    /// The table column it is, unchanged: its alias, its table, and its position there.
    pub source: Option<Source>,
    pub origin: Origin,
}

/// Where a column that a query answers comes from. `CREATE TABLE … SELECT` makes its columns by it: [`crate::ddl`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Origin {
    /// A function or an operator.
    #[default]
    Computed,
    /// A literal, a window's result, or a column of a query in FROM.
    Named,
    /// IFNULL, MIN, MAX or a set operation: a whole number stays of its type.
    Alike,
    /// MIN or MAX of a column: so does a text.
    Found,
    /// GROUP_CONCAT.
    Joined,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub alias: String,
    pub table: Arc<Table>,
    pub column: usize,
    /// The view it is a column of: its schema, its name, and the column's there.
    pub view: Option<(String, String, String)>,
}

impl Source {
    /// Of a program's variable and a function's answer: a client is told of them as of a table's column,
    /// and of no table.
    pub fn nobodys(o: &Output) -> Source {
        let table = Table { columns: vec![crate::catalog::Column::plain(0, "", &o.ty)], ..Table::NONE };
        Source { alias: String::new(), table: Arc::new(table), column: 0, view: None }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub op: Op,
    /// Rows it is expected to give, for the planner and EXPLAIN.
    pub rows: f64,
    pub cost: f64,
}

#[derive(Clone, Debug)]
pub enum Op {
    /// One row with nothing in it: `SELECT 1`.
    One,
    /// No row: a filter that can't be true.
    Nothing,
    Scan(Arc<Scan>),
    /// A list of rows: VALUES, and tables made in memory (information_schema).
    Rows { slots: Range<usize>, rows: Arc<Kept> },
    /// The rows of a document, from the first slot on.
    JsonTable { doc: Expr, table: Arc<crate::json::JsonTable> },
    /// A derived table, view or CTE, filling `slots`.
    /// `shown`: its rows are kept with the digits its columns show.
    Derived { slots: Range<usize>, query: Arc<Query>, lateral: bool, shown: bool },
    /// `single`: each row that passes goes on before the next is looked at ([`Node::row_by_row`]).
    Filter { input: Arc<Node>, on: Vec<Expr>, single: bool },
    /// For each row of `left`, the rows of `right`, which may read the left row's slots (an index
    /// lookup, a lateral table). They are only read when the left row alone meets `first`.
    NestedLoop { left: Arc<Node>, right: Arc<Node>, kind: Join, first: Vec<Expr>, on: Vec<Expr> },
    /// `right` is read whole, into a table by its keys.
    HashJoin { left: Arc<Node>, right: Arc<Node>, kind: Join, keys: Vec<HashKey>, on: Vec<Expr> },
    /// Out: the keys, then the aggregates. `shown`: they take numbers with the digits those show.
    Aggregate { input: Arc<Node>, keys: Vec<Expr>, aggregates: Vec<Aggregate>, rollup: bool, shown: bool },
    /// Adds a slot for each function, after the input's.
    Window { input: Arc<Node>, windows: Vec<Window> },
    Project { input: Arc<Node>, exprs: Vec<Expr> },
    /// Rows that differ in their first `columns` slots.
    Distinct { input: Arc<Node>, columns: usize },
    Sort { input: Arc<Node>, by: Vec<Order>, top: Option<Limit> },
    Limit { input: Arc<Node>, limit: Limit },
    /// Its arms are blocks beside this one, not inside it: they see the same rows around them.
    Set { first: Arc<Query>, rest: Vec<(SetOp, bool, Arc<Query>)> },
    /// `WITH RECURSIVE`: `step` reads what the round before gave through [`Op::Working`].
    Recursive { base: Arc<Query>, step: Arc<Query>, distinct: bool, id: usize },
    Working { slots: Range<usize>, id: usize },
}

/// The columns of a query that a row gets when it is written, not when it is read.
pub struct Late {
    pub columns: Vec<(usize, Expr)>,
    /// What they read of the block's row, which is so wide: these slots, in the answer from a place on.
    width: usize,
    slots: Vec<usize>,
    from: usize,
}

impl Late {
    /// The block's row as far as it was carried along; it is taken off the answer.
    pub fn row_of(&self, answer: &mut mysql_types::Row) -> mysql_types::Row {
        let mut row = vec![Value::Null; self.width];
        self.slots.iter().zip(answer.split_off(self.from)).for_each(|(slot, v)| row[*slot] = v);
        row
    }
}

impl Query {
    /// The query of an INSERT … SELECT. MySQL evaluates its select list for each row just before that one is written,
    /// after ORDER BY, LIMIT, DISTINCT and the groups, also where the table is its own source: a user variable is what
    /// a trigger made of it, and a function counts the rows written so far. Everything else (conditions, what
    /// aggregates take, the arms of a UNION) is evaluated while the rows are read. So those columns are held back, and
    /// what they need of the row goes along. `None`: there are none, or something above looks at one that may be
    /// evaluated only once.
    pub fn held_back(&self) -> Option<(Query, Late)> {
        let (root, late) = self.root.held_back(self, &mut std::collections::BTreeSet::new())?;
        // The rows it gives are as wide as what goes along with them. (What that is of isn't said.)
        let nothing = crate::typing::constant(Value::Null, Type::new(mysql_types::Kind::Null));
        let mut columns = self.columns.clone();
        columns.resize_with(late.from + late.slots.len(), || Output::plain(String::new(), &nothing));
        Some((Query { root, plain: None, columns, ..self.clone() }, late))
    }

    /// MySQL works a select list out for each row that it gives, after ORDER BY, LIMIT and HAVING: `@n := @n + 1` counts in the order of
    /// the answer, and only the rows that are in it. So the columns with variables come last here too, over what they need of the row.
    pub fn evaluated_last(self) -> Query {
        if !matches!(self.root.op, Op::Sort { .. } | Op::Limit { .. } | Op::Distinct { .. }) {
            return self;
        }
        // One that the sort or DISTINCT looks at is worked out before that, and then all of them are.
        if self.root.looks_at().into_iter().any(|n| n < self.columns.len() && self.sees(&self.root, n)) {
            return self;
        }
        let Some((read, late)) = self.held_back() else { return self };
        let null = Type::new(mysql_types::Kind::Null);
        let (rows, cost) = (self.root.rows, self.root.cost);
        // The block's row again, for subqueries too, and the other columns after it.
        let mut again: Vec<Expr> = (0..late.width).map(|_| crate::typing::constant(Value::Null, null.clone())).collect();
        for (at, slot) in late.slots.iter().enumerate() {
            again[*slot] = crate::typing::column(late.from + at, null.clone(), true);
        }
        let own = |n: usize| crate::typing::column(n, self.columns[n].ty.clone(), self.columns[n].nullable);
        again.extend((0..self.columns.len()).map(own));
        let mut exprs: Vec<Expr> = (0..self.columns.len()).map(|n| Expr { kind: ExprKind::Slot(late.width + n), ..own(n) }).collect();
        for (n, e) in late.columns {
            exprs[n] = e;
        }
        let input = Node { op: Op::Project { input: Arc::new(read.root), exprs: again }, rows, cost };
        Query { root: Node { op: Op::Project { input: Arc::new(input), exprs }, rows, cost }, plain: None, ..self }
    }

    /// Whether the answer's column `n` has a variable in it, below what sorts and limits the answer.
    fn sees(&self, node: &Node, n: usize) -> bool {
        match &node.op {
            Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Distinct { input, .. } => self.sees(input, n),
            Op::Project { exprs, .. } => exprs.get(n).is_some_and(|e| self.varies(e)),
            _ => false,
        }
    }

    /// A condition of this block gives a variable a value while its rows are read: each has to be done with before the next is.
    pub fn assigns_as_it_reads(&self) -> bool {
        self.root.assigns()
    }

    fn varies(&self, e: &Expr) -> bool {
        e.any(&mut |e| match &e.kind {
            ExprKind::UserVar(_) | ExprKind::AssignUserVar(..) | ExprKind::Stored(..) => true,
            ExprKind::Scalar(n) | ExprKind::Exists(n) | ExprKind::Quantified { query: n, .. } => self.subqueries[*n].varying,
            _ => false,
        })
    }
}

/// The user variables that these give a value, or that they read.
fn variables<'e>(all: impl IntoIterator<Item = &'e Expr>, given: bool) -> BTreeSet<&'e str> {
    fn of<'e>(e: &'e Expr, given: bool, out: &mut BTreeSet<&'e str>) {
        match &e.kind {
            ExprKind::AssignUserVar(name, _) if given => _ = out.insert(name),
            ExprKind::UserVar(name) if !given => _ = out.insert(name),
            _ => {}
        }
        e.children().into_iter().for_each(|c| deeper(|| of(c, given, out)));
    }
    let mut out = BTreeSet::new();
    all.into_iter().for_each(|e| of(e, given, &mut out));
    out
}

impl Query {
    /// A user variable that this block gives a value in one place and reads in another, where MySQL's own answer hangs on how it goes
    /// about it: for groups, for windows, for the order, or for the rows of a join. (Not of the queries in it, and as it was
    /// before [`Query::evaluated_last`].) What such a query answers may be shown, but isn't stored.
    pub fn reads_out_of_order(&self) -> Option<String> {
        let mut at = &self.root;
        let (mut listed, mut apart, mut conditions): (&[Expr], Vec<&Expr>, Vec<&Expr>) = (&[], vec![], vec![]);
        loop {
            at = match &at.op {
                Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Distinct { input, .. } => input,
                Op::Project { input, exprs } => {
                    let (answer, sorted) = exprs.split_at(self.columns.len().min(exprs.len()));
                    listed = answer;
                    apart.extend(sorted);
                    input
                }
                Op::Filter { input, on, .. } => {
                    conditions.extend(on);
                    if matches!(input.op, Op::Aggregate { .. }) {
                        apart.extend(on);
                    }
                    input
                }
                // Whatever reads one beside groups.
                Op::Aggregate { keys, aggregates, .. } => {
                    let all = || listed.iter().chain(apart.iter().copied()).chain(keys).chain(aggregates.iter().flat_map(|a| a.args.iter().chain(a.order.iter().map(|o| &o.expr))));
                    return variables(all(), true).intersection(&variables(all(), false)).next().map(|n| n.to_string());
                }
                Op::Window { input, windows } => {
                    let first = windows.iter().flat_map(|w| &w.functions).map(|f| f.slot).min().unwrap_or(usize::MAX);
                    apart.extend(windows.iter().flat_map(Window::exprs));
                    apart.extend(listed.iter().filter(|e| e.slots().iter().any(|s| *s >= first)));
                    input
                }
                Op::NestedLoop { kind: Join::Left, first, on, left, .. } => {
                    apart.extend(first.iter().chain(on));
                    left
                }
                Op::HashJoin { kind: Join::Left, on, left, .. } => {
                    apart.extend(on);
                    left
                }
                // The rows come as the plan has them. (Beside one row, as `(SELECT @n := 0) v` is, they are the other table's.)
                Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => {
                    if !left.gives_one() && !right.gives_one() {
                        let all = || listed.iter().chain(apart.iter().chain(&conditions).copied());
                        return variables(all(), true).intersection(&variables(all(), false)).next().map(|n| n.to_string());
                    }
                    if left.gives_one() { right } else { left }
                }
                Op::Scan(s) => {
                    conditions.extend(&s.filter);
                    break;
                }
                _ => break,
            };
        }
        // (A subquery of a condition may be made a join there, and then it reads what another row gave.)
        let mut asks = |e: &Expr| matches!(&e.kind, ExprKind::Scalar(n) | ExprKind::Exists(n) | ExprKind::Quantified { query: n, .. } if self.subqueries[*n].varying);
        if conditions.iter().any(|e| e.any(&mut asks)) && let Some(name) = variables(conditions.iter().copied(), true).first() {
            return Some(name.to_string());
        }
        let given = variables(apart.iter().copied(), true);
        let others = listed.iter().filter(|e| !apart.iter().any(|a| std::ptr::eq(*a, *e)));
        given.intersection(&variables(others, false)).next().map(|n| n.to_string())
    }

    /// A variable that finding the rows gives a value, and one of these reads.
    pub fn gives_to(&self, all: &[&Expr]) -> Option<String> {
        fn of(n: &Node, read: &BTreeSet<&str>) -> Option<String> {
            let found = |on: &mut dyn Iterator<Item = &Expr>| variables(on, true).intersection(read).next().map(|n| n.to_string());
            match &n.op {
                Op::Scan(s) => found(&mut s.filter.iter()),
                Op::Filter { input, on, .. } => found(&mut on.iter()).or_else(|| of(input, read)),
                Op::Sort { input, by, .. } => found(&mut by.iter().map(|o| &o.expr)).or_else(|| of(input, read)),
                Op::Limit { input, .. } => of(input, read),
                Op::NestedLoop { left, right, first, on, .. } => found(&mut first.iter().chain(on)).or_else(|| of(left, read)).or_else(|| of(right, read)),
                Op::HashJoin { left, right, on, .. } => found(&mut on.iter()).or_else(|| of(left, read)).or_else(|| of(right, read)),
                _ => None,
            }
        }
        let read = variables(all.iter().copied(), false);
        if read.is_empty() {
            return None;
        }
        let mut at = &self.root;
        while let Op::Filter { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } = &at.op {
            at = input;
        }
        let joined = matches!(&at.op, Op::NestedLoop { left, right, kind: Join::Inner, .. } | Op::HashJoin { left, right, kind: Join::Inner, .. } if !left.gives_one() && !right.gives_one());
        let itself = || variables(all.iter().copied(), true).intersection(&read).next().map(|n| n.to_string());
        of(&self.root, &read).or_else(|| if joined { itself() } else { None })
    }

    /// The same of a query whose answer is to be stored, and of all that it reads.
    pub fn is_storable(&self) -> Result<(), mysql_types::Error> {
        if let Some(name) = &self.out_of_order {
            return Err(mysql_types::Error::unsupported(format!(
                "@{name} given a value and read in one query with a join, GROUP BY, a window, ORDER BY @{name} := ... or a subquery in its condition, where the result is stored: write a window function, or number the rows in a derived table with an ORDER BY of its own and join that"
            )));
        }
        fn of(n: &Node) -> Result<(), mysql_types::Error> {
            match &n.op {
                Op::Derived { query, .. } => query.is_storable(),
                Op::Set { first, rest } => std::iter::once(first).chain(rest.iter().map(|(_, _, q)| q)).try_for_each(|q| q.is_storable()),
                Op::Filter { input, .. } | Op::Project { input, .. } | Op::Aggregate { input, .. } | Op::Window { input, .. }
                | Op::Distinct { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => of(input),
                Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => of(left).and_then(|()| of(right)),
                Op::Recursive { base, step, .. } => base.is_storable().and_then(|()| step.is_storable()),
                _ => Ok(()),
            }
        }
        crate::walk::deeper(|| of(&self.root))?;
        self.subqueries.iter().try_for_each(|s| s.query.is_storable())
    }
}

/// One of them gives a user variable a value.
pub fn assign(all: &[Expr]) -> bool {
    all.iter().any(|e| e.any(&mut |e| matches!(e.kind, ExprKind::AssignUserVar(..))))
}

impl Node {
    /// `looked`: the columns that the nodes above this one look at.
    fn held_back(&self, q: &Query, looked: &mut std::collections::BTreeSet<usize>) -> Option<(Node, Late)> {
        let (op, late) = match &self.op {
            Op::Limit { input, limit } => {
                let (input, late) = input.held_back(q, looked)?;
                (Op::Limit { input: Arc::new(input), limit: limit.clone() }, late)
            }
            Op::Sort { input, by, top } => {
                looked.extend(by.iter().flat_map(|o| o.expr.slots()));
                let (input, late) = input.held_back(q, looked)?;
                (Op::Sort { input: Arc::new(input), by: by.clone(), top: top.clone() }, late)
            }
            Op::Distinct { input, columns } => {
                looked.extend(0..*columns);
                let (input, late) = input.held_back(q, looked)?;
                (Op::Distinct { input: Arc::new(input), columns: *columns }, late)
            }
            Op::Project { input, exprs } => {
                let columns: Vec<(usize, Expr)> = exprs.iter().take(q.columns.len()).cloned().enumerate().filter(|(_, e)| q.varies(e)).collect();
                // One that only reads a variable may be read twice.
                let reads_only = |e: &Expr| !e.any(&mut |e| matches!(e.kind, ExprKind::AssignUserVar(..) | ExprKind::Stored(..) | ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. }));
                if columns.is_empty() || columns.iter().any(|(n, e)| looked.contains(n) && !reads_only(e)) {
                    return None;
                }
                let width = input.width_in(q.width);
                let asks = |e: &Expr| e.any(&mut |e| matches!(e.kind, ExprKind::Scalar(_) | ExprKind::Exists(_) | ExprKind::Quantified { .. }));
                // What a subquery reads of the row around it isn't seen from here.
                let slots: Vec<usize> = match columns.iter().any(|(_, e)| asks(e)) {
                    true => (0..width).collect(),
                    false => columns.iter().flat_map(|(_, e)| e.slots()).collect::<std::collections::BTreeSet<_>>().into_iter().collect(),
                };
                let null = Type::new(mysql_types::Kind::Null);
                let mut now = exprs.clone();
                for (n, _) in columns.iter().filter(|(n, _)| !looked.contains(n)) {
                    now[*n] = crate::typing::constant(Value::Null, null.clone());
                }
                now.extend(slots.iter().map(|s| crate::typing::column(*s, null.clone(), true)));
                (Op::Project { input: input.clone(), exprs: now }, Late { columns, width, slots, from: exprs.len() })
            }
            _ => return None,
        };
        Some((Node { op, rows: self.rows, cost: self.cost }, late))
    }

    /// What a condition gives a variable is for the row that it lets through. So where one does, in a statement that gives any a value, the
    /// rows go on one by one. A scan looks at many at once: such a condition, one that reads the variable, and what is asked after them stand
    /// behind it. (One that locks its rows takes them singly.)
    pub fn row_by_row(&mut self) {
        let below = |n: &mut Arc<Node>| crate::walk::deeper(|| Arc::make_mut(n).row_by_row());
        match &mut self.op {
            Op::Scan(s) if assign(&s.filter) => {
                let s = Arc::make_mut(s);
                if s.lock.is_some() {
                    s.single = true;
                    return;
                }
                let given: BTreeSet<String> = variables(&s.filter, true).into_iter().map(String::from).collect();
                let waits = |c: &Expr| assign(std::slice::from_ref(c)) || variables([c], false).iter().any(|n| given.contains(*n));
                let on = s.filter.split_off(s.filter.iter().position(waits).expect("one assigns"));
                let (rows, cost) = (self.rows, self.cost);
                let scan = Node { op: Op::Scan(Arc::new(s.clone())), rows, cost };
                self.op = Op::Filter { input: Arc::new(scan), on, single: true };
            }
            Op::Filter { input, on, single } => {
                *single = assign(on);
                below(input);
            }
            Op::Project { input, .. } | Op::Aggregate { input, .. } | Op::Window { input, .. } | Op::Distinct { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => below(input),
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => {
                below(left);
                below(right);
            }
            _ => {}
        }
    }

    /// The columns of the answer that ORDER BY and DISTINCT look at.
    fn looks_at(&self) -> Vec<usize> {
        match &self.op {
            Op::Limit { input, .. } => input.looks_at(),
            Op::Sort { input, by, .. } => by.iter().flat_map(|o| o.expr.slots()).chain(input.looks_at()).collect(),
            Op::Distinct { input, columns } => (0..*columns).chain(input.looks_at()).collect(),
            _ => vec![],
        }
    }

    fn assigns(&self) -> bool {
        match &self.op {
            Op::Filter { input, single, .. } => *single || input.assigns(),
            Op::Project { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Distinct { input, .. } => input.assigns(),
            Op::NestedLoop { left, right, first, on, .. } => assign(first) || assign(on) || left.assigns() || right.assigns(),
            Op::HashJoin { left, right, on, .. } => assign(on) || left.assigns() || right.assigns(),
            _ => false,
        }
    }

    /// One row at most, and a query in FROM that says so itself too.
    fn gives_one(&self) -> bool {
        match &self.op {
            // (Found by a key that is the same for all rows beside it.)
            Op::Scan(s) => matches!(&s.access, Access::Points(keys) if keys.len() == 1 && keys[0].iter().all(|k| k.slots().is_empty())),
            Op::Derived { query, .. } => query.root.gives_one(),
            Op::Filter { input, .. } | Op::Project { input, .. } | Op::Sort { input, .. } | Op::Distinct { input, .. } | Op::Window { input, .. } => input.gives_one(),
            Op::Aggregate { keys, rollup, .. } => keys.is_empty() && !rollup,
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => left.gives_one() && right.gives_one(),
            _ => self.is_one_row(),
        }
    }

    /// How wide this node's rows are, in a block whose joined rows are `block` wide.
    fn width_in(&self, block: usize) -> usize {
        match &self.op {
            Op::Aggregate { keys, aggregates, .. } => keys.len() + aggregates.len(),
            Op::Window { input, windows } => input.width_in(block) + windows.iter().map(|w| w.functions.len()).sum::<usize>(),
            Op::Filter { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } | Op::Distinct { input, .. } => input.width_in(block),
            Op::Project { exprs, .. } => exprs.len(),
            _ => block,
        }
    }

    /// Each table gives one row at most, found by a whole unique key.
    pub fn is_one_row(&self) -> bool {
        match &self.op {
            Op::One | Op::Nothing => true,
            Op::Scan(s) => matches!(&s.access, Access::Points(keys) if keys.len() == 1),
            Op::Filter { input, .. } | Op::Project { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => input.is_one_row(),
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => crate::walk::deeper(|| left.is_one_row() && right.is_one_row()),
            _ => false,
        }
    }

    /// A table is among those whose rows are joined here.
    pub fn reads(&self, table: u32) -> bool {
        match &self.op {
            Op::Scan(s) => s.table.id == table,
            Op::Filter { input, .. } | Op::Project { input, .. } | Op::Aggregate { input, .. } | Op::Window { input, .. }
            | Op::Distinct { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => input.reads(table),
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => crate::walk::deeper(|| left.reads(table) || right.reads(table)),
            _ => false,
        }
    }

    /// The same for EXISTS, which asks whether there is a row and nothing of what is in it: nobody evaluates the select
    /// list, and neither order nor DISTINCT matters. `None`: it stays as it is. (MySQL drops DISTINCT and GROUP BY where
    /// there is an OFFSET too, and then finds rows that aren't there.)
    pub fn any_row(&self, columns: usize) -> Option<Node> {
        let limited = |input: &Arc<Node>, limit: &Limit| match limit.offset {
            None => Some(Op::Limit { input: Arc::new(input.any_row(columns)?), limit: limit.clone() }),
            Some(_) => None,
        };
        let op = match &self.op {
            Op::Limit { input, limit } | Op::Sort { input, top: Some(limit), .. } => limited(input, limit)?,
            Op::Sort { input, top: None, .. } | Op::Distinct { input, .. } => return input.any_row(columns),
            Op::Project { input, .. } => {
                let nothing = crate::typing::constant(Value::Null, Type::new(mysql_types::Kind::Null));
                Op::Project { input: input.clone(), exprs: vec![nothing; columns] }
            }
            _ => return None,
        };
        Some(Node { op, rows: self.rows, cost: self.cost })
    }
}

/// An aggregate function bound to its arguments' types: they, its kind and its separator say all.
#[derive(Clone, Debug)]
pub struct Collect(pub Arc<mysql_types::agg::Aggregate>);

impl PartialEq for Collect {
    fn eq(&self, o: &Collect) -> bool {
        self.0.kind == o.0.kind && self.0.ty == o.0.ty
    }
}

/// `left = right`: a pair that compares equal has equal keys once both are brought to what `by`
/// compares them as.
#[derive(Clone, Debug)]
pub struct HashKey {
    pub left: Expr,
    pub right: Expr,
    pub by: By,
    /// `<=>`: NULL is a key like any other.
    pub null_safe: bool,
    /// Two numbers are equal with all their digits, not with those of their type.
    pub exact: bool,
}

/// Which rows of a pair a join keeps besides the matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Inner,
    /// The left row with NULLs when nothing matches.
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetOp {
    Union,
    Except,
    Intersect,
}

#[derive(Clone, Debug)]
pub struct Scan {
    pub table: Arc<Table>,
    pub alias: String,
    /// The slot of the table's first column. Only `columns` are filled; nobody reads the others.
    pub first_slot: usize,
    pub columns: Vec<usize>,
    /// A place in [`Table::indexes`].
    pub index: usize,
    pub access: Access,
    /// Of a partitioned table: which of its partitions. The access says nothing of them.
    pub partitions: Option<crate::partitions::Wanted>,
    /// The index has every column asked for: no look at the row itself.
    pub covering: bool,
    /// Where the row's clustered key goes, for a statement that changes the row.
    pub key_slot: Option<usize>,
    pub reverse: bool,
    /// What is left to check of the row, before it leaves the scan.
    pub filter: Vec<Expr>,
    pub lock: Option<Lock>,
    /// As [`Op::Filter`] has it.
    pub single: bool,
}

#[derive(Clone, Debug)]
pub enum Access {
    Full,
    /// The rows a FULLTEXT index finds, the best first. They are read by the clustered one.
    Found(Arc<Search>),
    /// Whole unique keys, one row each at most.
    Points(Vec<Vec<Expr>>),
    /// Ranges in the index's order that don't meet.
    Ranges(Vec<KeyRange>),
}

/// Entries whose first parts equal `prefix`, and whose next is within the bounds. A NULL in
/// `prefix` matches NULL only where `null_safe` says so.
#[derive(Clone, Debug)]
pub struct KeyRange {
    pub prefix: Vec<Expr>,
    pub null_safe: Vec<bool>,
    pub low: Bound<Expr>,
    pub high: Bound<Expr>,
    /// Instead of bounds: the LIKE whose pattern says how the next part begins.
    pub like: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lock {
    pub exclusive: bool,
    pub wait: Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Yes,
    No,
    Skip,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Aggregate {
    /// `None` is the group's first value: of a column that is the same in all of it.
    pub func: Option<Collect>,
    /// GROUPING of these keys, which reads no rows: a bit for each, set where the group stands for all
    /// of its values.
    pub grouping: Vec<usize>,
    pub distinct: bool,
    /// Empty for `COUNT(*)`.
    pub args: Vec<Expr>,
    pub order: Vec<Order>,
    pub separator: Vec<u8>,
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub expr: Expr,
    pub desc: bool,
}

/// Bound at the start of the run: a parameter may be either.
#[derive(Clone, Debug)]
pub struct Limit {
    pub offset: Option<Expr>,
    pub count: Expr,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub partition: Vec<Expr>,
    pub order: Vec<Order>,
    pub functions: Vec<WindowFunction>,
}

#[derive(Clone, Debug)]
pub struct WindowFunction {
    pub kind: WindowKind,
    pub frame: Frame,
    /// Where its value goes in the row.
    pub slot: usize,
}

#[derive(Clone, Debug)]
pub enum WindowKind {
    Aggregate(Aggregate),
    /// With its arguments, and the type of what it gives.
    Ranking(mysql_types::agg::Window, Vec<Expr>, Type),
}

#[derive(Clone, Debug)]
pub struct Frame {
    /// By rows; without it, by the value of the one ORDER BY expression.
    pub rows: bool,
    pub start: Edge,
    pub end: Edge,
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant, reason = "a frame has two")]
pub enum Edge {
    Unbounded,
    Current,
    /// So many rows after this one, or before it.
    Rows(i64),
    /// Where the order's expression has this value, compared so.
    Value(Expr, By),
}

impl Query {
    pub fn new(root: Node, width: usize, columns: Vec<Output>, subqueries: Arc<[Subquery]>) -> Query {
        let mut q = Query { plain: None, indexed: false, root, width, columns, subqueries, depth: 0, counts: None, free: false, apart: true, by_key: false, gathers: false, otherwise: false, takes: true, mixed: false, rules: None, out_of_order: None };
        q.measure();
        q
    }

    pub fn measure(&mut self) {
        self.depth = 1 + self.subqueries.iter().map(|s| s.query.depth).max().unwrap_or(0).max(self.root.depth());
    }
}

impl Node {
    fn depth(&self) -> usize {
        1 + match &self.op {
            Op::Scan(_) | Op::One | Op::Nothing | Op::Rows { .. } | Op::JsonTable { .. } | Op::Working { .. } => 0,
            Op::Derived { query, .. } => query.depth,
            Op::Recursive { base, step, .. } => base.depth.max(step.depth),
            Op::Filter { input, .. } | Op::Project { input, .. } | Op::Aggregate { input, .. } | Op::Window { input, .. }
            | Op::Distinct { input, .. } | Op::Sort { input, .. } | Op::Limit { input, .. } => input.depth(),
            Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => left.depth().max(right.depth()),
            Op::Set { first, rest } => rest.iter().map(|(_, _, q)| q.depth).max().unwrap_or(0).max(first.depth),
        }
    }
}

impl Window {
    pub fn exprs(&self) -> Vec<&Expr> {
        let mut out: Vec<&Expr> = self.partition.iter().chain(self.order.iter().map(|o| &o.expr)).collect();
        for f in &self.functions {
            out.extend(match &f.kind {
                WindowKind::Aggregate(a) => a.args.iter().chain(a.order.iter().map(|o| &o.expr)).collect::<Vec<_>>(),
                WindowKind::Ranking(_, args, _) => args.iter().collect(),
            });
        }
        out
    }

    /// All it evaluates for a row.
    pub fn exprs_mut(&mut self) -> Vec<&mut Expr> {
        let mut out: Vec<&mut Expr> = self.partition.iter_mut().chain(self.order.iter_mut().map(|o| &mut o.expr)).collect();
        for f in &mut self.functions {
            match &mut f.kind {
                WindowKind::Aggregate(a) => out.extend(a.exprs_mut()),
                WindowKind::Ranking(_, args, _) => out.extend(args),
            }
            for e in [&mut f.frame.start, &mut f.frame.end] {
                if let Edge::Value(e, _) = e {
                    out.push(e);
                }
            }
        }
        out
    }
}

impl Aggregate {
    pub fn exprs_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.args.iter_mut().chain(self.order.iter_mut().map(|o| &mut o.expr))
    }
}

/// A call of a stored function, as the statement has it.
#[derive(Debug, PartialEq)]
pub struct StoredCall {
    pub routine: Arc<crate::catalog::Routine>,
    /// `f(1)`: errors about what it answers name the call.
    pub text: String,
    /// The definer of the view that calls it.
    pub by: Option<String>,
}

impl Expr {
    /// The expressions right under this one.
    pub fn children(&self) -> Vec<&Expr> {
        use ExprKind::*;
        match &self.kind {
            Const(_) | Slot(_) | Outer(..) | UserVar(_) | Scalar(_) | Exists(_) | Refused(_) => vec![],
            AssignUserVar(_, e) | Not(e) | IsNull(e) | IsTrue(e) | IsFalse(e) | Cast(e) | JsonValue(e, _) | Match(e, _) => vec![e],
            And(l) | Call { args: l, .. } | UserLock(_, l) | Stored(_, l) | Partition(_, l) => l.iter().collect(),
            Or(l) => l.iter().collect(),
            Quantified { left, .. } => left.iter().map(|(e, _)| e).collect(),
            Compare(_, a, b, _) => vec![a, b],
            CompareRows(_, pairs) => pairs.iter().flat_map(|(a, b, _)| [a, b]).collect(),
            In(e, l, _) => std::iter::once(&**e).chain(l.iter().map(|(e, _)| e)).collect(),
            Holds(e, l) => std::iter::once(&**e).chain(l.iter().map(|(_, e, _)| e)).collect(),
            InRows(l, rows) => l.iter().chain(rows.iter().flatten().flat_map(|p| p.left.iter().chain([&p.right]))).collect(),
            Case { whens, otherwise } => whens.iter().flat_map(|(a, b)| [a, b]).chain(otherwise.as_deref()).collect(),
            Switch { operand, whens, otherwise } => std::iter::once(&**operand)
                .chain(whens.iter().flat_map(|(a, _, b)| [a, b]))
                .chain(otherwise.as_deref())
                .collect(),
        }
    }

    /// Change this expression, and then those under it.
    pub fn change(&mut self, f: &mut impl FnMut(&mut Expr)) {
        deeper(|| self.change_here(f))
    }

    fn change_here(&mut self, f: &mut impl FnMut(&mut Expr)) {
        use ExprKind::*;
        f(self);
        match &mut self.kind {
            Const(_) | Slot(_) | Outer(..) | UserVar(_) | Scalar(_) | Exists(_) | Refused(_) => {}
            AssignUserVar(_, e) | Not(e) | IsNull(e) | IsTrue(e) | IsFalse(e) | Cast(e) | JsonValue(e, _) | Match(e, _) => e.change(f),
            And(l) | Call { args: l, .. } | UserLock(_, l) | Stored(_, l) | Partition(_, l) => l.iter_mut().for_each(|e| e.change(f)),
            Or(l) => Arc::make_mut(l).iter_mut().for_each(|e| e.change(f)),
            Quantified { left, .. } => left.iter_mut().for_each(|(e, _)| e.change(f)),
            Compare(_, a, b, _) => [a, b].into_iter().for_each(|e| e.change(f)),
            CompareRows(_, pairs) => pairs.iter_mut().flat_map(|(a, b, _)| [a, b]).for_each(|e| e.change(f)),
            // (Nothing changes in constants, and `Values` has them as they are.)
            In(e, _, Some(_)) => e.change(f),
            In(e, l, None) => std::iter::once(&mut **e).chain(Arc::make_mut(l).iter_mut().map(|(e, _)| e)).for_each(|e| e.change(f)),
            Holds(e, l) => std::iter::once(&mut **e).chain(l.iter_mut().map(|(_, e, _)| e)).for_each(|e| e.change(f)),
            InRows(l, rows) => l.iter_mut().chain(rows.iter_mut().flatten().flat_map(|p| p.left.iter_mut().chain([&mut p.right]))).for_each(|e| e.change(f)),
            Case { whens, otherwise } => whens.iter_mut().flat_map(|(a, b)| [a, b]).chain(otherwise.as_deref_mut()).for_each(|e| e.change(f)),
            Switch { operand, whens, otherwise } => std::iter::once(&mut **operand)
                .chain(whens.iter_mut().flat_map(|(a, _, b)| [a, b]))
                .chain(otherwise.as_deref_mut())
                .for_each(|e| e.change(f)),
        }
    }

    /// This expression and everything under it. Its height is the parser's to bound.
    pub fn any(&self, f: &mut impl FnMut(&Expr) -> bool) -> bool {
        f(self) || self.children().into_iter().any(|c| deeper(|| c.any(f)))
    }

    /// It may stand in a plan twice: it is small, and gives one value however often it's asked. (What holds a copy of
    /// itself in each level would double with each.)
    pub fn is_light(&self) -> bool {
        let mut left = 64usize;
        !self.any(&mut |e| {
            left = left.saturating_sub(1);
            left == 0 || match &e.kind {
                ExprKind::AssignUserVar(..) | ExprKind::UserLock(..) | ExprKind::Stored(..) => true,
                ExprKind::Call { function, .. } => function.0.volatility() == mysql_types::func::Volatility::Volatile,
                _ => false,
            }
        })
    }

    /// How many expressions it is made of, itself too.
    pub fn nodes(&self) -> usize {
        1 + self.children().into_iter().map(|c| deeper(|| c.nodes())).sum::<usize>()
    }

    pub fn height(&self) -> usize {
        1 + self.children().into_iter().map(|c| deeper(|| c.height())).max().unwrap_or(0)
    }

    /// The slots of the block's own row it reads.
    pub fn slots(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.any(&mut |e| {
            if let ExprKind::Slot(n) = e.kind {
                out.push(n);
            }
            false
        });
        out
    }
}
