//! Runs a plan.
//!
//! A [`Cursor`] is a plan's node at work; it gives rows in batches. Every row has its block's whole
//! width from the start: a scan begins with the row to its left and fills its own slots, so what is
//! right of a join can read what is left of it.

pub mod aggregate;
mod dedup;
pub mod eval;
mod join;
pub(crate) mod many;
mod near;
pub(crate) mod scan;
mod sort;
pub mod spill;
pub(crate) mod place;
pub mod turns;
mod window;
pub mod work;

use crate::api::Killer;
use budget::computed::Computes;
use crate::engine::Engine;
use crate::fulltext::{Found, Search};
use crate::kept::UserVars;
use crate::plan::{self, By, Limit, Node, Op, Query, SetOp};
use aggregate::Grouping;
use dedup::Dedup;
use crate::session::Session;
use crate::userlocks::{LockCall, UserLocks};
use eval::{Answer, Scope, Set, Stop, Want};
use join::{Hash, Loop};
use many::Held;
use sort::{Sorted, Sorter};
use spill::{Kept, List};
pub use spill::Reader;
use work::{Budget, Charge};
use crate::walk::{Deep, nested};
use kv_store::Tx;
use mysql_types::codec::{KeyPart, encode_key};
use mysql_types::compare::As;
use mysql_types::{Env, Error, Json, Result, Row, Type, Value, cast};
use scan::ScanCursor;
pub use scan::{Place, place};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

/// Sort in one piece, and let others have the thread meanwhile. (Rows of ORDER BY go to a thread of their own.)
fn sort_by<T>(all: &mut [T], work: &mut mysql_types::Work, mut compare: impl FnMut(&T, &T) -> std::cmp::Ordering) -> Result<()> {
    let mut ended = Ok(());
    all.sort_by(|a, b| {
        if ended.is_ok() {
            ended = work.step(16);
        }
        compare(a, b)
    });
    ended
}

/// Rows a cursor gives at once, about.
pub const BATCH: usize = 256;
/// So long a statement works before others have a turn: a thread is every database's.
const SLICE: Duration = Duration::from_millis(5);
/// And bytes: a batch that has so many is given as it is.
const BATCH_BYTES: usize = 4 << 20;

/// What a statement runs with.
pub struct Cx<'a> {
    pub tx: &'a Tx,
    pub env: &'a mut Env,
    pub user_vars: &'a mut UserVars,
    pub killer: &'a Killer,
    /// The session's GET_LOCKs.
    pub locks: Option<&'a mut UserLocks>,
    /// Where the statement's stored functions and triggers run, when it has any.
    pub inner: Option<&'a mut Session>,
    /// A SLEEP that is killed answers 1 and the statement goes on: one of no table, which has one row.
    pub naps: bool,
    /// Plain reads lock what they read (SERIALIZABLE in a transaction).
    pub lock_reads: bool,
    pub budget: Arc<Budget>,
    /// The database's, of long calls.
    turns: Arc<turns::Turns>,
    /// Since it has its thread.
    since: Computes,
    /// `cte_max_recursion_depth`
    pub max_recursion: u64,
    /// The rows of the enclosing blocks, the next one out last.
    outer: Vec<Row>,
    /// Derived tables outside of every subquery, by address: a CTE named twice runs once.
    results: HashMap<usize, Arc<Kept>>,
    /// What each MATCH found, by address.
    searches: HashMap<usize, Arc<Found>>,
    /// Recursive queries at work: what their round before gave.
    working: HashMap<usize, Arc<Kept>>,
}

impl<'a> Cx<'a> {
    pub fn new(tx: &'a Tx, env: &'a mut Env, user_vars: &'a mut UserVars, killer: &'a Killer, engine: &Engine) -> Cx<'a> {
        Cx {
            tx, env, user_vars, killer, locks: None, inner: None, naps: false, lock_reads: false, budget: Budget::of(engine, killer), turns: engine.turns.clone(), since: Computes::begins(), max_recursion: 1000,
            outer: Vec::new(), results: HashMap::new(), searches: HashMap::new(), working: HashMap::new(),
        }
    }

    /// Between bounded pieces of work: a killed statement ends here, and one that has had its thread for
    /// a while lets others have it.
    pub async fn step(&mut self) -> Result<()> {
        self.killer.check()?;
        self.killer.lets_go().await;
        if self.since.had(SLICE) {
            tokio::task::yield_now().await;
            self.since = Computes::begins();
            self.env.work.rested();
        }
        Ok(())
    }

    /// [`Cx::step`] after every so many rows of a loop that takes them one by one.
    async fn row(&mut self, rows: &mut usize) -> Result<()> {
        *rows += 1;
        if rows.is_multiple_of(BATCH) { self.step().await } else { Ok(()) }
    }

    /// Before functions are computed: a statement with long calls has a turn for them. (Whatever it waited for since the last ones, it
    /// has none since then.)
    pub async fn turn(&mut self) -> Result<()> {
        let place = self.killer.place();
        if place.is_long() {
            place.take_turn(&self.turns, self.budget.work.turns(), self.killer).await?;
        }
        Ok(())
    }

    /// What an operator is about to keep in memory is counted in one of these.
    pub fn charge(&self) -> Charge {
        Charge::new(&self.budget)
    }

    /// All rows of a query, each as wide as its columns and with values of their types.
    pub fn all<'s>(&'s mut self, q: &'s Query) -> Deep<'s, Result<Arc<Kept>>> {
        self.collect(q, true)
    }

    /// Its rows as they are: those that UPDATE and DELETE change, which are the tables' own and the query's columns say nothing of, and those
    /// of a table that MySQL would make part of the query around it.
    pub fn joined<'s>(&'s mut self, q: &'s Query) -> Deep<'s, Result<Arc<Kept>>> {
        self.collect(q, false)
    }

    fn collect<'s>(&'s mut self, q: &'s Query, results: bool) -> Deep<'s, Result<Arc<Kept>>> {
        nested(async move {
            let mut run = Run::new(q);
            let mut out = List::new(&self.budget);
            while let Some(batch) = run.next(self).await? {
                for mut r in batch {
                    if results {
                        r.iter_mut().zip(&q.columns).for_each(|(v, c)| stored(v, &c.ty));
                    }
                    out.push(r).await?;
                }
            }
            out.finish().await
        })
    }

    /// The first rows of a query, in memory, and what they take there. No more are made than asked for.
    pub fn first<'s>(&'s mut self, q: &'s Query, most: usize) -> Deep<'s, Result<(Vec<Row>, Charge)>> {
        nested(async move {
            let mut run = Run::new(q);
            let (mut out, mut charge) = (Vec::new(), self.charge());
            while out.len() < most {
                let Some(batch) = run.next(self).await? else { break };
                for mut r in batch.into_iter().take(most - out.len()) {
                    charge.keep(&mut r)?;
                    out.push(r);
                }
            }
            Ok((out, charge))
        })
    }

    /// Of all rows those after `skip`, `limit` at the most; and how many there are.
    pub fn counted<'s>(&'s mut self, q: &'s Query, skip: u64, limit: u64) -> Deep<'s, Result<(Vec<Row>, u64)>> {
        nested(async move {
            let mut run = Run::new(q);
            let (mut out, mut charge, mut met) = (Vec::new(), self.charge(), 0);
            while let Some(batch) = run.next(self).await? {
                for mut r in batch {
                    met += 1;
                    if met > skip && (out.len() as u64) < limit {
                        charge.keep(&mut r)?;
                        out.push(r);
                    }
                }
            }
            Ok((out, met))
        })
    }
}

/// What a row that is kept has of a value: a number has the digits of its type, a quotient no more. (Or those it has, where the
/// type says so: `typing::with_its_digits`.)
pub fn stored(v: &mut Value, ty: &Type) {
    if let Value::Decimal(d) = v
        && ty.scale != mysql_types::types::NOT_FIXED
        && d.scale() != ty.scale
        && let Ok(all) = d.round(ty.scale)
    {
        *d = all;
    }
}

/// A query at work.
pub struct Run {
    root: Cursor,
    block: Block,
    width: usize,
}

/// A block's subqueries, and what they answered for the row it is at.
pub struct Block {
    subqueries: Arc<[plan::Subquery]>,
    answers: Vec<Option<Answer>>,
    /// Its derived tables, by address: the rows around the block are the same while it runs.
    derived: HashMap<usize, Arc<Kept>>,
}

impl Run {
    pub fn new(q: &Query) -> Run {
        let block = Block::new(q.subqueries.clone());
        Run { root: Cursor::new(Arc::new(q.root.clone()), vec![Value::Null; q.width]), block, width: q.columns.len() }
    }

    /// The next rows, at least one; `None` at the end.
    pub async fn next(&mut self, cx: &mut Cx<'_>) -> Result<Option<Vec<Row>>> {
        cx.killer.check()?;
        let Some(mut rows) = self.root.next(cx, &mut self.block).await? else { return Ok(None) };
        rows.iter_mut().for_each(|r| r.truncate(self.width));
        Ok(Some(rows))
    }
}

/// What is asked about a row: one expression's value, or whether all of some hold.
#[derive(Clone, Copy)]
enum Ask<'a> {
    Value(&'a plan::Expr),
    All(&'a [plan::Expr]),
}

impl Block {
    fn new(subqueries: Arc<[plan::Subquery]>) -> Block {
        Block { answers: subqueries.iter().map(|_| None).collect(), subqueries, derived: HashMap::new() }
    }

    /// Evaluate for a row, running the subqueries it comes to.
    async fn ask(&mut self, cx: &mut Cx<'_>, what: Ask<'_>, row: &[Value]) -> Result<Value> {
        for (a, s) in self.answers.iter_mut().zip(self.subqueries.iter()) {
            if !s.once {
                *a = None;
            }
        }
        let mut done = Vec::new();
        loop {
            cx.turn().await?;
            // What is evaluated again warns again.
            let warned = (cx.env.warnings.kept.len(), cx.env.warnings.count);
            let mut scope = Scope { env: &mut *cx.env, user_vars: &mut *cx.user_vars, outer: &cx.outer, answers: &self.answers, subqueries: &self.subqueries, searches: &cx.searches, done: &mut done, met: 0, shows: false };
            let out = crate::walk::ahead(|| match what {
                Ask::Value(e) => scope.eval(e, row),
                Ask::All(on) => scope.all(on, row).map(Value::bool),
            });
            if scope.shows {
                cx.killer.place().no_way_back();
            }
            let stop = match out {
                Ok(v) => return Ok(v),
                Err(Stop::Failed(e)) => return Err(e),
                Err(stop) => stop,
            };
            cx.env.warnings.kept.truncate(warned.0);
            cx.env.warnings.count = warned.1;
            match stop {
                Stop::Failed(e) => return Err(e),
                Stop::Lock(call, name, seconds) => {
                    let Some(all) = &mut cx.locks else { return Err(Error::unsupported("a user lock here")) };
                    if call != LockCall::Sleep {
                        cx.killer.place().no_way_back();
                    }
                    done.push(match all.call(call, name, seconds, cx.killer).await {
                        Err(e) if e.code == 1317 && call == LockCall::Sleep && cx.naps && !cx.killer.connection_killed() => {
                            cx.killer.begin();
                            Value::Int(1)
                        }
                        answer => answer?,
                    });
                }
                Stop::Call(call, args) => {
                    done.push(cx.call(&call, args).await?);
                }
                Stop::Search(s) => drop(self.search(cx, &s, row).await?),
                Stop::Needs(wanted) => for (n, want) in wanted {
                    let query = self.subqueries[n].query.clone();
                    cx.outer.push(row.to_vec());
                    let answer = answer(cx, &query, self.subqueries[n].shown, want).await;
                    cx.outer.pop();
                    self.answers[n] = Some(answer?);
                },
            }
        }
    }

    /// The rows MATCH finds, looked for once in a statement.
    async fn search(&mut self, cx: &mut Cx<'_>, s: &Arc<Search>, row: &[Value]) -> Result<Arc<Found>> {
        // The plan holds the search, so the address stays its own while the statement runs.
        let at = Arc::as_ptr(s) as usize;
        if let Some(found) = cx.searches.get(&at) {
            return Ok(found.clone());
        }
        let found = Arc::new(crate::fulltext::find(s, cx, self, row).await?);
        cx.searches.insert(at, found.clone());
        Ok(found)
    }

    async fn all_hold(&mut self, cx: &mut Cx<'_>, on: &[plan::Expr], row: &[Value]) -> Result<bool> {
        Ok(on.is_empty() || self.ask(cx, Ask::All(on), row).await? == Value::Int(1))
    }

    async fn values(&mut self, cx: &mut Cx<'_>, exprs: &[plan::Expr], row: &[Value]) -> Result<Row> {
        let mut out = Vec::with_capacity(exprs.len());
        for e in exprs {
            out.push(match as_it_is(e, row) {
                Some(v) => v.clone(),
                None => self.ask(cx, Ask::Value(e), row).await?,
            });
        }
        Ok(out)
    }

    pub async fn value(&mut self, cx: &mut Cx<'_>, e: &plan::Expr, row: &[Value]) -> Result<Value> {
        match as_it_is(e, row) {
            Some(v) => Ok(v.clone()),
            None => self.ask(cx, Ask::Value(e), row).await,
        }
    }
}

/// A column of the row or a constant: nothing is computed for it, and nothing can stop it or be noted.
fn as_it_is<'a>(e: &'a plan::Expr, row: &'a [Value]) -> Option<&'a Value> {
    match &e.kind {
        plan::ExprKind::Slot(n) => Some(&row[*n]),
        plan::ExprKind::Const(v) => Some(v),
        _ => None,
    }
}

/// Expressions beside a query: what INSERT and UPDATE give their columns.
pub struct Expressions(Block);

impl Expressions {
    pub fn new(subqueries: Arc<[plan::Subquery]>) -> Expressions {
        Expressions(Block::new(subqueries))
    }

    pub async fn value(&mut self, cx: &mut Cx<'_>, e: &plan::Expr, row: &[Value]) -> Result<Value> {
        self.0.value(cx, e, row).await
    }
}

/// A node at work. `base` is the row its leaves begin with.
struct Cursor {
    node: Arc<Node>,
    base: Row,
    state: State,
    /// So many rows are asked of it at most, by a LIMIT: it looks at none behind them.
    enough: u64,
}

enum State {
    /// Nothing done yet.
    New,
    Done,
    Scan(Box<ScanCursor>),
    /// Rows made already, given out from here; and what they were charged.
    Ready(std::vec::IntoIter<Row>, #[allow(dead_code)] Option<Charge>),
    /// Rows of another query, each to be put in the base row from a slot on.
    Placed(Reader, usize),
    /// Rows that have all slots already.
    Whole(Reader),
    Sorted(Sorted),
    Groups(Box<Grouping>),
    /// One input whose rows go through, and those of its batch that weren't looked at yet.
    Over(Box<Cursor>, std::vec::IntoIter<Row>),
    /// With the rows of the input's batch that are still to be made into others.
    Made(Box<Cursor>, std::vec::IntoIter<Row>),
    Loop(Box<Loop>),
    Hash(Box<Hash>),
    /// `None` once the input has ended.
    Distinct(Option<Box<Cursor>>, Box<Dedup>),
    Limit { input: Box<Cursor>, skip: u64, left: u64 },
    /// UNION ALL: its arms one after the other.
    /// The arms of a UNION ALL, and the types of its columns where a number among them is a DECIMAL.
    Arms(VecDeque<Run>, Vec<Type>),
}

impl Cursor {
    fn new(node: Arc<Node>, base: Row) -> Cursor {
        Cursor { node, base, state: State::New, enough: u64::MAX }
    }

    fn input(&self, node: &Arc<Node>) -> Box<Cursor> {
        Box::new(Cursor::new(node.clone(), self.base.clone()))
    }

    /// The base row with each of `rows` from a slot on.
    fn placed(&self, first: usize, rows: &[Row]) -> Vec<Row> {
        rows.iter().map(|r| {
            let mut row = self.base.clone();
            // A set operation's block has no slots but these.
            row.resize(row.len().max(first + r.len()), Value::Null);
            row[first..first + r.len()].clone_from_slice(r);
            row
        }).collect()
    }

    /// The next rows, at least one; `None` at the end, and after it.
    fn next<'s>(&'s mut self, cx: &'s mut Cx<'_>, block: &'s mut Block) -> Deep<'s, Result<Option<Vec<Row>>>> {
        nested(async move {
            cx.step().await?;
            let before = cx.killer.runs().map(|r| r.doing(self.node.op.name()));
            let begun = match self.state {
                State::New => self.begin(cx, block).await.map(|s| self.state = s),
                _ => Ok(()),
            };
            let out = match begun {
                Ok(()) => self.step(cx, block).await,
                Err(e) => Err(e),
            };
            // (After an error too: a routine may handle it, and go on.)
            if let (Some(runs), Some(before)) = (cx.killer.runs(), before) {
                runs.doing(before);
            }
            let out = out?;
            self.enough = self.enough.saturating_sub(out.as_ref().map_or(0, |r| r.len() as u64));
            if out.is_none() || self.enough == 0 {
                self.state = State::Done;
            }
            Ok(out)
        })
    }

    /// Many kinds of nodes begin in there: once for each, in a frame and with a stack of its own.
    #[inline(never)]
    fn begin<'s>(&'s mut self, cx: &'s mut Cx<'_>, block: &'s mut Block) -> Deep<'s, Result<State>> {
        nested(self.start(cx, block))
    }

    async fn start(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<State> {
        let node = self.node.clone();
        match &node.op {
            Op::One => ready(vec![self.base.clone()], None),
            Op::Nothing => Ok(State::Done),
            Op::Scan(s) => Ok(State::Scan(Box::new(ScanCursor::open(s.clone(), &self.base, cx, block).await?))),
            Op::Rows { slots, rows } => Ok(State::Placed(Reader::new(rows.clone()), slots.start)),
            Op::JsonTable { doc, table } => {
                let v = block.value(cx, doc, &self.base).await?;
                let mut charge = cx.charge();
                let read = crate::json::document(&v, &doc.ty, cx.env);
                let rows = match read.map_err(|e| Error::new(e.code, e.message.replace("cast_as_json", "json_table")))? {
                    Some(j) => table.rows(&j, cx.env, &mut charge)?,
                    None => vec![],
                };
                ready(rows, Some(charge))
            }
            Op::Derived { slots, query, lateral, shown } => {
                // (A query isn't small, so there is no other at the next address.)
                let key = Arc::as_ptr(query) as usize + *shown as usize;
                let known = if *lateral { None } else { cx.results.get(&key).or_else(|| block.derived.get(&key)).cloned() };
                let rows = match known {
                    Some(rows) => rows,
                    None => {
                        // Inside, this row is the next one out.
                        cx.outer.push(self.base.clone());
                        let rows = if *shown { cx.all(query).await } else { cx.joined(query).await };
                        cx.outer.pop();
                        let rows = rows?;
                        // The plan holds the query, so the address stays its own while the statement runs.
                        if !lateral {
                            let at = if (cx.outer.is_empty() || query.free) && cx.working.is_empty() { &mut cx.results } else { &mut block.derived };
                            at.insert(key, rows.clone());
                        }
                        rows
                    }
                };
                Ok(State::Placed(Reader::new(rows), slots.start))
            }
            Op::Working { slots, id } => {
                Ok(match cx.working.get(id) {
                    Some(rows) => State::Placed(Reader::new(rows.clone()), slots.start),
                    None => State::Done,
                })
            }
            Op::Filter { input, .. } => Ok(State::Over(self.input(input), Vec::new().into_iter())),
            Op::Project { input, .. } => {
                let mut input = self.input(input);
                input.enough = self.enough;
                Ok(State::Made(input, Vec::new().into_iter()))
            }
            Op::NestedLoop { left, .. } => Ok(State::Loop(Box::new(Loop::new(*self.input(left))))),
            Op::HashJoin { left, right, keys, .. } => {
                let (left, right) = (*self.input(left), *self.input(right));
                Ok(State::Hash(Box::new(Hash::new(left, right, keys, cx, block).await?)))
            }
            Op::Aggregate { input, keys, aggregates, rollup, shown, .. } => {
                let mut groups = Grouping::new(keys, aggregates, *rollup, &cx.budget);
                let scan = if let Op::Scan(s) = &input.op { Some(s) } else { None };
                let mut input = self.input(input);
                if let Some(s) = scan && keys.is_empty() && aggregates.iter().all(aggregate::counts) {
                    let mut scan = ScanCursor::open(s.clone(), &self.base, cx, block).await?;
                    if scan.is_counted(cx) {
                        groups.add_rows(scan.count(cx).await?);
                        return Ok(State::Groups(Box::new(groups)));
                    }
                    input.state = State::Scan(Box::new(scan));
                }
                while let Some(rows) = input.next(cx, block).await? {
                    cx.killer.check()?;
                    for r in rows {
                        if !*shown {
                            cx.turn().await?;
                            if groups.add_from(&r, aggregates, cx.env)? {
                                continue;
                            }
                        }
                        let mut key = block.values(cx, keys, &r).await?;
                        if *shown {
                            key.iter_mut().zip(keys).for_each(|(v, k)| stored(v, &k.ty));
                        }
                        let mut args = Vec::with_capacity(aggregates.len());
                        for a in aggregates {
                            let mut its = block.values(cx, &a.args, &r).await?;
                            if *shown {
                                its.iter_mut().zip(&a.args).for_each(|(v, e)| stored(v, &e.ty));
                            }
                            for o in &a.order {
                                let mut v = block.value(cx, &o.expr, &r).await?;
                                stored(&mut v, &o.expr.ty);
                                its.push(v);
                            }
                            args.push(its);
                        }
                        // (A long text may be sorted in it, and plain columns were taken without a turn.)
                        cx.turn().await?;
                        groups.add(key, args, aggregates, cx.env).await?;
                    }
                }
                Ok(State::Groups(Box::new(groups)))
            }
            Op::Window { input, windows } => {
                let mut input = self.input(input);
                Ok(State::Whole(window::run(windows, &mut input, cx, block).await?))
            }
            Op::Distinct { input, .. } => Ok(State::Distinct(Some(self.input(input)), Box::new(Dedup::new(&cx.budget)))),
            Op::Sort { input, by, top } => {
                let keep = match top {
                    Some(l) => {
                        let (skip, count) = limits(cx, block, l).await?;
                        usize::try_from(skip.saturating_add(count)).unwrap_or(usize::MAX)
                    }
                    None => usize::MAX,
                };
                let mut sorter = Sorter::new(keep, &cx.budget);
                let mut input = self.input(input);
                while let Some(batch) = input.next(cx, block).await? {
                    cx.killer.check()?;
                    for r in batch {
                        let mut key = Vec::with_capacity(by.len());
                        // (Two quotients that show the same are the same to a sort, and the next key decides.)
                        for o in by {
                            let mut v = block.value(cx, &o.expr, &r).await?;
                            stored(&mut v, &o.expr.ty);
                            key.push(v);
                        }
                        sorter.push(key, r, by).await?;
                    }
                }
                Ok(State::Sorted(sorter.finish(by).await?))
            }
            Op::Limit { input, limit } => {
                let (skip, left) = limits(cx, block, limit).await?;
                if left == 0 {
                    return Ok(State::Done);
                }
                let mut input = self.input(input);
                input.enough = skip.saturating_add(left);
                Ok(State::Limit { input, skip, left })
            }
            Op::Set { first, rest } => {
                if rest.iter().all(|(op, all, _)| *op == SetOp::Union && *all) {
                    let exact = !rest.is_empty() && first.columns.iter().any(|c| c.ty.kind == mysql_types::Kind::Decimal);
                    let types = if exact { first.columns.iter().map(|c| c.ty.clone()).collect() } else { vec![] };
                    return Ok(State::Arms(std::iter::once(first).chain(rest.iter().map(|(_, _, q)| q)).map(|q| Run::new(q)).collect(), types));
                }
                let types: Vec<Type> = first.columns.iter().map(|c| c.ty.clone()).collect();
                let mut rows = cx.all(first).await?;
                for (op, all, q) in rest {
                    rows = combine(*op, *all, rows, q, &types, cx).await?;
                }
                Ok(State::Placed(Reader::new(rows), 0))
            }
            Op::Recursive { base, step, distinct, id } => {
                let types: Vec<Type> = base.columns.iter().map(|c| c.ty.clone()).collect();
                let mut seen = distinct.then(|| Held::new(cx.charge()));
                let mut all = List::new(&cx.budget);
                let mut round = cx.all(base).await?;
                let (mut rounds, mut met) = (0, 0);
                loop {
                    cx.killer.check()?;
                    // The rows that weren't there before, when that counts.
                    let mut fresh = List::new(&cx.budget);
                    let mut rows = Reader::new(round);
                    while let Some(r) = rows.next().await? {
                        cx.row(&mut met).await?;
                        if let Some(seen) = &mut seen {
                            let key = row_key(&r, &types)?;
                            if seen.contains(&key) {
                                continue;
                            }
                            seen.charge.add(key.len() + 48)?;
                            seen.insert(key, ());
                        }
                        all.push(r.clone()).await?;
                        fresh.push(r).await?;
                    }
                    let now = fresh.finish().await?;
                    if now.is_empty() {
                        return Ok(State::Placed(Reader::new(all.finish().await?), 0));
                    }
                    rounds += 1;
                    if rounds > cx.max_recursion {
                        return Err(Error::new(3636, format!("Recursive query aborted after {rounds} iterations. Try increasing @@cte_max_recursion_depth to a larger value.")));
                    }
                    let before = cx.working.insert(*id, now);
                    let next = cx.all(step).await;
                    match before {
                        Some(b) => cx.working.insert(*id, b),
                        None => cx.working.remove(id),
                    };
                    round = next?;
                }
            }
        }
    }

    async fn step(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        let node = self.node.clone();
        match (&mut self.state, &node.op) {
            (State::New, _) => unreachable!("started before"),
            (State::Done, _) => Ok(None),
            (State::Ready(rows, _), _) => {
                let out: Vec<Row> = rows.by_ref().take(BATCH).collect();
                Ok((!out.is_empty()).then_some(out))
            }
            (State::Placed(rows, first), _) => {
                let first = *first;
                let Some(rows) = rows.batch().await? else { return Ok(None) };
                Ok(Some(self.placed(first, &rows)))
            }
            (State::Whole(rows), _) => rows.batch().await,
            (State::Sorted(rows), Op::Sort { by, .. }) => rows.batch(by).await,
            (State::Groups(g), Op::Aggregate { aggregates, .. }) => {
                g.batch(aggregates, cx).await
            }
            (State::Scan(s), _) => {
                s.enough = if s.is_single() { 1 } else { usize::try_from(self.enough).unwrap_or(usize::MAX) };
                s.next(cx, block).await
            }
            (State::Over(input, rest), Op::Filter { on, single, .. }) => {
                let enough = if *single { 1 } else { self.enough };
                loop {
                    if rest.len() == 0 {
                        let Some(rows) = input.next(cx, block).await? else { return Ok(None) };
                        *rest = rows.into_iter();
                    }
                    cx.killer.check()?;
                    let mut out = Vec::with_capacity(rest.len().min(usize::try_from(enough).unwrap_or(usize::MAX)));
                    for r in rest.by_ref() {
                        if block.all_hold(cx, on, &r).await? {
                            out.push(r);
                            if out.len() as u64 >= enough {
                                break;
                            }
                        }
                    }
                    if !out.is_empty() {
                        return Ok(Some(out));
                    }
                }
            }
            (State::Made(input, rest), Op::Project { exprs, .. }) => {
                if rest.len() == 0 {
                    let Some(rows) = input.next(cx, block).await? else { return Ok(None) };
                    *rest = rows.into_iter();
                }
                // What is made of a few small rows may be large, and one of them by itself.
                let (mut out, mut charge, mut bytes) = (Vec::with_capacity(rest.len()), cx.charge(), 0);
                while bytes < BATCH_BYTES {
                    let Some(r) = rest.next() else { break };
                    let mut row = Vec::with_capacity(exprs.len());
                    charge.add(exprs.len() * size_of::<Value>())?;
                    bytes += exprs.len() * size_of::<Value>();
                    let mut its = work::Together::default();
                    for e in exprs {
                        let v = block.value(cx, e, &r).await?;
                        let size = its.passes(&v);
                        if size > 0 {
                            charge.add(size)?;
                            bytes += size;
                        }
                        row.push(v);
                    }
                    out.push(row);
                }
                Ok(Some(out))
            }
            (State::Loop(l), Op::NestedLoop { right, kind, first, on, .. }) => l.next(right, *kind, first, on, cx, block).await,
            (State::Hash(h), Op::HashJoin { kind, keys, on, .. }) => h.next(*kind, keys, on, cx, block).await,
            (State::Distinct(input, seen), Op::Distinct { columns, .. }) => {
                while let Some(from) = input {
                    cx.killer.check()?;
                    let Some(rows) = from.next(cx, block).await? else {
                        *input = None;
                        break;
                    };
                    let mut out = Vec::new();
                    for mut r in rows {
                        let key = self_describing_key(&mut r[..*columns], &node)?;
                        out.extend(seen.offer(key, r).await?);
                    }
                    if !out.is_empty() {
                        return Ok(Some(out));
                    }
                }
                seen.rest().await
            }
            (State::Limit { input, skip, left }, _) => {
                while *left > 0 {
                    let Some(mut rows) = input.next(cx, block).await? else { return Ok(None) };
                    let over = (*skip).min(rows.len() as u64);
                    rows.drain(..over as usize);
                    *skip -= over;
                    rows.truncate(usize::try_from(*left).unwrap_or(usize::MAX));
                    *left -= rows.len() as u64;
                    if !rows.is_empty() {
                        return Ok(Some(rows));
                    }
                }
                Ok(None)
            }
            (State::Arms(arms, types), _) => {
                while let Some(run) = arms.front_mut() {
                    if let Some(mut rows) = run.next(cx).await? {
                        if !types.is_empty() {
                            rows.iter_mut().for_each(|r| r.iter_mut().zip(&*types).for_each(|(v, t)| stored(v, t)));
                        }
                        return Ok(Some(rows));
                    }
                    arms.pop_front();
                }
                Ok(None)
            }
            _ => unreachable!("a node has its own state"),
        }
    }

}

fn ready(rows: Vec<Row>, charge: Option<Charge>) -> Result<State> {
    Ok(State::Ready(rows.into_iter(), charge))
}

/// Run a subquery for as much as the expression wants to know of it.
async fn answer(cx: &mut Cx<'_>, q: &Query, shown: bool, want: Want) -> Result<Answer> {
    let as_kept = |r: &mut Row| if shown {
        r.iter_mut().zip(&q.columns).for_each(|(v, c)| stored(v, &c.ty));
    };
    let (by, ty) = match want {
        Want::Rows(most) => {
            let (mut rows, charge) = cx.first(q, most).await?;
            rows.iter_mut().for_each(as_kept);
            return Ok(Answer::Rows(rows.into(), charge));
        }
        Want::Set(by) => (by, q.columns[0].ty.clone()),
    };
    let (mut keys, mut null) = (Held::new(cx.charge()), false);
    let mut run = Run::new(q);
    while let Some(rows) = run.next(cx).await? {
        for mut r in rows {
            as_kept(&mut r);
            if r[0].is_null() {
                null = true;
                continue;
            }
            let mut key = Vec::new();
            match by.0.by == As::Decimal {
                true => exact_part(&r[0], &mut key),
                false => key_part(&r[0], &ty, &by, cx.env, &mut key)?,
            }
            if !keys.contains(&key) {
                keys.charge.add(key.len() + 48)?;
                keys.insert(key, ());
            }
        }
    }
    Ok(Answer::Set(Set { keys, null }))
}

async fn limits(cx: &mut Cx<'_>, block: &mut Block, l: &Limit) -> Result<(u64, u64)> {
    let mut out = [0, 0];
    for (n, e) in out.iter_mut().zip([l.offset.as_ref(), Some(&l.count)]) {
        let Some(e) = e else { continue };
        *n = match block.value(cx, e, &[]).await? {
            Value::Int(n) if n >= 0 => n as u64,
            Value::UInt(n) => n,
            _ => return Err(Error::new(1210, "Incorrect arguments to LIMIT")),
        };
    }
    Ok((out[0], out[1]))
}

/// Whether two values compare equal just when their [`key_part`]s are: both sides have one type, or
/// compare as integers, or as text of one collation.
pub fn hashes(by: &By, a: &Type, b: &Type) -> bool {
    matches!(by.0.by, As::Int | As::Str(_)) || a == b
}

/// A text beside numbers: both are DOUBLEs, which are equal just when their keys are.
pub fn is_text_in_numbers(by: &By, a: &Type, b: &Type) -> bool {
    by.0.by == As::Real && a.is_string() && !a.literal_bits && a.charset().is_ascii_based() && b.is_numeric()
}

/// One side of a comparison as bytes that are equal when the sides are: see [`hashes`].
pub fn key_part(v: &Value, ty: &Type, by: &By, env: &mut Env, out: &mut Vec<u8>) -> Result<()> {
    if v.is_null() {
        out.push(0);
        return Ok(());
    }
    out.push(1);
    match by.0.by {
        As::Int => out.extend_from_slice(&cast::to_i128(v, ty, env)?.to_be_bytes()),
        As::Str(c) => {
            let text = cast::to_collation(v, ty, c, env)?;
            let from = out.len();
            out.extend_from_slice(&[0; 4]);
            c.sort_key(&text, out);
            let n = (out.len() - from - 4) as u32;
            out[from..from + 4].copy_from_slice(&n.to_be_bytes());
        }
        As::Real => out.extend_from_slice(&(cast::to_f64(v, ty, env)? + 0.0).to_be_bytes()),
        _ => one_key(v, ty, out)?,
    }
    Ok(())
}

/// The same for two numbers that are equal only with all their digits, of which their types may show fewer.
pub fn exact_part(v: &Value, out: &mut Vec<u8>) {
    let Value::Decimal(d) = v else { return out.push(0) };
    let text = d.to_string();
    let digits = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    out.push(1);
    out.extend_from_slice(digits.as_bytes());
    out.push(0);
}

/// Bytes that are equal when two values of the type are: for groups and duplicates, NULL among them.
fn one_key(v: &Value, ty: &Type, out: &mut Vec<u8>) -> Result<()> {
    if let Value::Json(j) = v {
        let mut text = String::new();
        json_key(j, &mut text);
        out.push(1);
        out.extend_from_slice(&(text.len() as u32).to_be_bytes());
        out.extend_from_slice(text.as_bytes());
        return Ok(());
    }
    encode_key(v, &KeyPart { ty: ty.clone(), prefix: None, desc: false }, out)
}

/// A document as text that equal ones share: numbers that are equal are written alike, members are sorted.
fn json_key(j: &Json, out: &mut String) {
    use std::fmt::Write;
    match j {
        Json::Array(list) => {
            out.push('[');
            for x in list {
                json_key(x, out);
                out.push(',');
            }
            out.push(']');
        }
        Json::Object(list) => {
            out.push('{');
            for (k, x) in list {
                let _ = write!(out, "{k:?}:");
                json_key(x, out);
                out.push(',');
            }
            out.push('}');
        }
        // A fraction as the shortest text of the nearest DOUBLE, an integer whole.
        Json::Int(_) | Json::UInt(_) | Json::Decimal(_) | Json::Double(_) => {
            let text = match j {
                Json::Double(d) if d.abs() < 1e60 => format!("{}", d + 0.0),
                _ => j.to_string(),
            };
            let short = if text.contains('.') && !text.contains('e') { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
            out.push_str(if short == "-0" { "0" } else { short });
        }
        _ => {
            let _ = write!(out, "{}:{j}", j.type_name());
        }
    }
}

pub fn row_key(row: &[Value], types: &[Type]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    row.iter().zip(types).try_for_each(|(v, t)| one_key(v, t, &mut out))?;
    Ok(out)
}

/// DISTINCT's key: it stands on the projection that says what the columns are.
fn self_describing_key(row: &mut [Value], n: &Node) -> Result<Vec<u8>> {
    let Op::Distinct { input, .. } = &n.op else { unreachable!("DISTINCT's node") };
    // (Between them is what a query around this one asks of its rows: `digits::move_in`.)
    let made = if let Op::Filter { input, .. } = &input.op { input } else { input };
    let Op::Project { exprs, .. } = &made.op else { unreachable!("DISTINCT stands on a projection") };
    let mut out = Vec::new();
    row.iter_mut().zip(exprs).try_for_each(|(v, e)| {
        stored(v, &e.ty);
        one_key(v, &e.ty, &mut out)
    })?;
    Ok(out)
}

/// UNION, EXCEPT and INTERSECT of rows of one shape. With ALL, a row is there as often as the counts
/// say; without, once.
async fn combine(op: SetOp, all: bool, left: Arc<Kept>, right: &Query, types: &[Type], cx: &mut Cx<'_>) -> Result<Arc<Kept>> {
    let mut out = List::new(&cx.budget);
    let (mut left, mut met) = (Reader::new(left), 0);
    let mut run = Run::new(right);
    if op == SetOp::Union {
        let mut seen = Dedup::new(&cx.budget);
        while let Some(r) = left.next().await? {
            cx.row(&mut met).await?;
            let new = if all { Some(r) } else { seen.offer(row_key(&r, types)?, r).await? };
            if let Some(r) = new {
                out.push(r).await?;
            }
        }
        while let Some(rows) = run.next(cx).await? {
            for mut r in rows {
                r.iter_mut().zip(types).for_each(|(v, t)| stored(v, t));
                let new = if all { Some(r) } else { seen.offer(row_key(&r, types)?, r).await? };
                if let Some(r) = new {
                    out.push(r).await?;
                }
            }
        }
        while let Some(rows) = seen.rest().await? {
            for r in rows {
                out.push(r).await?;
            }
        }
        return out.finish().await;
    }
    let mut counts: Held<usize> = Held::new(cx.charge());
    while let Some(rows) = run.next(cx).await? {
        for mut r in rows {
            r.iter_mut().zip(types).for_each(|(v, t)| stored(v, t));
            let key = row_key(&r, types)?;
            match counts.get_mut(&key) {
                Some(n) => *n += 1,
                None => {
                    counts.charge.add(key.len() + 48)?;
                    counts.insert(key, 1);
                }
            }
        }
    }
    let mut given = Held::new(cx.charge());
    while let Some(r) = left.next().await? {
        cx.row(&mut met).await?;
        let key = row_key(&r, types)?;
        let there = match counts.get_mut(&key) {
            Some(n) if *n > 0 => {
                if all {
                    *n -= 1;
                }
                true
            }
            _ => false,
        };
        if there != (op == SetOp::Intersect) {
            continue;
        }
        if !all {
            if given.contains(&key) {
                continue;
            }
            given.charge.add(key.len() + 48)?;
            given.insert(key, ());
        }
        out.push(r).await?;
    }
    out.finish().await
}
