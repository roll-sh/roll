//! Runs a plan.
//!
//! A [`Cursor`] is a plan's node at work; it gives rows in batches. Every row has its block's whole
//! width from the start: a scan begins with the row to its left and fills its own slots, so what is
//! right of a join can read what is left of it.

pub mod aggregate;
pub mod eval;
mod scan;
mod window;

use crate::api::Killer;
use crate::plan::{self, HashKey, Join, Limit, Node, Op, Order, Query, SetOp};
use aggregate::Groups;
use crate::session::Session;
use crate::userlocks::{LockCall, UserLocks};
use eval::{Answer, Scope, Stop};
use futures::future::BoxFuture;
use kv_store::Tx;
use mysql_types::codec::{KeyPart, encode_key};
use mysql_types::compare::{As, order};
use mysql_types::{Env, Error, Result, Row, Type, Value, cast};
use scan::ScanCursor;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

/// Rows a cursor gives at once, about.
pub const BATCH: usize = 256;

/// What a statement runs with.
pub struct Cx<'a> {
    pub tx: &'a Tx,
    pub env: &'a mut Env,
    pub user_vars: &'a mut HashMap<String, (Value, Type)>,
    pub killer: &'a Killer,
    /// The session's GET_LOCKs.
    pub locks: Option<&'a mut UserLocks>,
    /// Where the statement's stored functions and triggers run, when it has any.
    pub inner: Option<&'a mut Session>,
    /// A SLEEP that is killed answers 1 and the statement goes on: one of no table, which has one row.
    pub naps: bool,
    /// Plain reads lock what they read (SERIALIZABLE in a transaction).
    pub lock_reads: bool,
    pub memory: Memory,
    /// `cte_max_recursion_depth`
    pub max_recursion: u64,
    /// The rows of the enclosing blocks, the next one out last.
    outer: Vec<Row>,
    /// Queries that read nothing around them, by address: a CTE named twice runs once.
    results: HashMap<usize, Arc<Vec<Row>>>,
    /// Recursive queries at work: what their round before gave.
    working: HashMap<usize, Arc<Vec<Row>>>,
}

/// What a statement keeps at once: over the limit it's an error, not the node's trouble.
pub struct Memory {
    pub used: usize,
    pub limit: usize,
}

impl Memory {
    pub fn take(&mut self, bytes: usize) -> Result<()> {
        self.used += bytes;
        if self.used > self.limit {
            return Err(Error::new(3170, format!("Memory capacity of {} bytes for 'statement' exceeded. The query needs more memory than one may use.", self.limit)));
        }
        Ok(())
    }

    pub fn row(&mut self, row: &[Value]) -> Result<()> {
        self.take(row_size(row))
    }

    fn give(&mut self, rows: &[Row]) {
        self.used = self.used.saturating_sub(rows.iter().map(|r| row_size(r)).sum());
    }
}

pub(crate) fn row_size(row: &[Value]) -> usize {
    size_of::<Row>() + std::mem::size_of_val(row) + row.iter().map(Value::heap_size).sum::<usize>()
}

impl<'a> Cx<'a> {
    pub fn new(tx: &'a Tx, env: &'a mut Env, user_vars: &'a mut HashMap<String, (Value, Type)>, killer: &'a Killer, limit: usize) -> Cx<'a> {
        Cx {
            tx, env, user_vars, killer, locks: None, inner: None, naps: false, lock_reads: false, memory: Memory { used: 0, limit }, max_recursion: 1000,
            outer: Vec::new(), results: HashMap::new(), working: HashMap::new(),
        }
    }

    /// All rows of a query, each as wide as its columns.
    pub fn all<'s>(&'s mut self, q: &'s Query) -> BoxFuture<'s, Result<Vec<Row>>> {
        self.first(q, usize::MAX)
    }

    /// Its first rows, `enough` or some more.
    pub fn first<'s>(&'s mut self, q: &'s Query, enough: usize) -> BoxFuture<'s, Result<Vec<Row>>> {
        Box::pin(async move {
            let mut run = Run::new(q);
            let mut out = Vec::new();
            while out.len() < enough {
                let Some(batch) = run.next(self).await? else { break };
                for r in &batch {
                    self.memory.row(r)?;
                }
                out.extend(batch);
            }
            Ok(out)
        })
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

impl Ask<'_> {
    fn assigns(self) -> bool {
        let mut is = |e: &plan::Expr| matches!(e.kind, plan::ExprKind::AssignUserVar(..));
        match self {
            Ask::Value(e) => e.any(&mut is),
            Ask::All(on) => on.iter().any(|e| e.any(&mut is)),
        }
    }
}

impl Block {
    fn new(subqueries: Arc<[plan::Subquery]>) -> Block {
        Block { answers: vec![None; subqueries.len()], subqueries }
    }

    /// Evaluate for a row, running the subqueries it comes to.
    async fn ask(&mut self, cx: &mut Cx<'_>, what: Ask<'_>, row: &[Value]) -> Result<Value> {
        for (a, s) in self.answers.iter_mut().zip(self.subqueries.iter()) {
            if !s.once {
                *a = None;
            }
        }
        let mut called = Vec::new();
        loop {
            let mut scope = Scope { env: &mut *cx.env, user_vars: &mut *cx.user_vars, outer: &cx.outer, answers: &self.answers, called: &called, met: 0 };
            let out = match what {
                Ask::Value(e) => scope.eval(e, row),
                Ask::All(on) => scope.all(on, row).map(Value::bool),
            };
            match out {
                Ok(v) => return Ok(v),
                Err(Stop::Failed(e)) => return Err(e),
                Err(Stop::Lock(call, name, seconds)) => {
                    let Some(all) = &mut cx.locks else { return Err(Error::unsupported("a user lock here")) };
                    called.push(match all.call(call, name, seconds, cx.killer).await {
                        Err(e) if e.code == 1317 && call == LockCall::Sleep && cx.naps && !cx.killer.connection_killed() => {
                            cx.killer.begin();
                            Value::Int(1)
                        }
                        answer => answer?,
                    });
                }
                Err(Stop::Call(call, args)) => {
                    // Evaluation begins again after each call, and would assign again.
                    if what.assigns() {
                        return Err(Error::unsupported("a stored function and := in one expression"));
                    }
                    called.push(cx.call(&call, args).await?);
                }
                Err(Stop::Needs(n)) => {
                    let s = self.subqueries[n].clone();
                    cx.outer.push(row.to_vec());
                    let rows = cx.all(&s.query).await;
                    cx.outer.pop();
                    let rows = rows?;
                    if !s.once {
                        cx.memory.give(&rows);
                    }
                    self.answers[n] = Some(Answer { rows: Arc::new(rows) });
                }
            }
        }
    }

    async fn all_hold(&mut self, cx: &mut Cx<'_>, on: &[plan::Expr], row: &[Value]) -> Result<bool> {
        Ok(on.is_empty() || self.ask(cx, Ask::All(on), row).await? == Value::Int(1))
    }

    async fn values(&mut self, cx: &mut Cx<'_>, exprs: &[plan::Expr], row: &[Value]) -> Result<Row> {
        let mut out = Vec::with_capacity(exprs.len());
        for e in exprs {
            out.push(self.ask(cx, Ask::Value(e), row).await?);
        }
        Ok(out)
    }

    async fn value(&mut self, cx: &mut Cx<'_>, e: &plan::Expr, row: &[Value]) -> Result<Value> {
        self.ask(cx, Ask::Value(e), row).await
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
}

enum State {
    /// Nothing done yet.
    New,
    Done,
    Scan(Box<ScanCursor>),
    /// Rows made already, given out from here.
    Ready(std::vec::IntoIter<Row>),
    /// One input whose rows go through.
    Over(Box<Cursor>),
    Loop(Box<Loop>),
    Hash(Box<Hash>),
    Distinct(Box<Cursor>, HashSet<Vec<u8>>),
    Limit { input: Box<Cursor>, skip: u64, left: u64 },
    /// UNION ALL: its arms one after the other.
    Arms(VecDeque<Run>),
}

struct Loop {
    left: Cursor,
    rows: VecDeque<Row>,
    /// The left row, its matches, and whether there was one.
    at: Option<(Row, Cursor, bool)>,
}

struct Hash {
    left: Cursor,
    /// The right rows by key.
    table: HashMap<Vec<u8>, Vec<Row>>,
    /// The slots the right side fills.
    slots: Vec<std::ops::Range<usize>>,
}

impl Cursor {
    fn new(node: Arc<Node>, base: Row) -> Cursor {
        Cursor { node, base, state: State::New }
    }

    fn input(&self, node: &Arc<Node>) -> Box<Cursor> {
        Box::new(Cursor::new(node.clone(), self.base.clone()))
    }

    /// The base row with each of `rows` from a slot on.
    fn placed(&self, first: usize, rows: &[Row]) -> Vec<Row> {
        rows.iter().map(|r| {
            let mut row = self.base.clone();
            row[first..first + r.len()].clone_from_slice(r);
            row
        }).collect()
    }

    /// The next rows, at least one; `None` at the end, and after it.
    fn next<'s>(&'s mut self, cx: &'s mut Cx<'_>, block: &'s mut Block) -> BoxFuture<'s, Result<Option<Vec<Row>>>> {
        Box::pin(async move {
            if let State::New = self.state {
                self.state = self.start(cx, block).await?;
            }
            let out = self.step(cx, block).await?;
            if out.is_none() {
                self.state = State::Done;
            }
            Ok(out)
        })
    }

    async fn drain(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<Vec<Row>> {
        let mut out = Vec::new();
        while let Some(rows) = self.next(cx, block).await? {
            cx.killer.check()?;
            for r in &rows {
                cx.memory.row(r)?;
            }
            out.extend(rows);
        }
        Ok(out)
    }

    async fn start(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<State> {
        let node = self.node.clone();
        match &node.op {
            Op::One => ready(vec![self.base.clone()]),
            Op::Nothing => Ok(State::Done),
            Op::Scan(s) => Ok(State::Scan(Box::new(ScanCursor::open(s.clone(), &self.base, cx, block).await?))),
            Op::Rows { first_slot, rows } => ready(self.placed(*first_slot, rows)),
            Op::Derived { slots, query, lateral } => {
                let key = Arc::as_ptr(query) as usize;
                let rows = match cx.results.get(&key) {
                    Some(rows) if !lateral => rows.clone(),
                    _ => {
                        // Inside, this row is the next one out.
                        cx.outer.push(self.base.clone());
                        let rows = cx.all(query).await;
                        cx.outer.pop();
                        let rows = Arc::new(rows?);
                        // Held by the plan, so the address stays its own while the statement runs.
                        // One that reads rows further out is a new one for each of them.
                        if !lateral && cx.outer.is_empty() {
                            cx.results.insert(key, rows.clone());
                        }
                        rows
                    }
                };
                ready(self.placed(slots.start, &rows))
            }
            Op::Working { slots, id } => {
                let rows = cx.working.get(id).cloned().unwrap_or_default();
                ready(self.placed(slots.start, &rows))
            }
            Op::Filter { input, .. } | Op::Project { input, .. } => Ok(State::Over(self.input(input))),
            Op::NestedLoop { left, .. } => Ok(State::Loop(Box::new(Loop { left: *self.input(left), rows: VecDeque::new(), at: None }))),
            Op::HashJoin { left, right, keys, .. } => {
                let mut table: HashMap<Vec<u8>, Vec<Row>> = HashMap::new();
                let mut input = self.input(right);
                while let Some(rows) = input.next(cx, block).await? {
                    for r in rows {
                        if let Some(key) = hash_of(cx, block, keys, Side::Right, &r).await? {
                            cx.memory.row(&r)?;
                            cx.memory.take(key.len())?;
                            table.entry(key).or_default().push(r);
                        }
                    }
                }
                let mut slots = Vec::new();
                filled(right, &mut slots);
                Ok(State::Hash(Box::new(Hash { left: *self.input(left), table, slots })))
            }
            Op::Aggregate { input, keys, aggregates, .. } => {
                let mut groups = Groups::new(keys, aggregates);
                let mut input = self.input(input);
                while let Some(rows) = input.next(cx, block).await? {
                    cx.killer.check()?;
                    for r in rows {
                        let key = block.values(cx, keys, &r).await?;
                        let mut args = Vec::with_capacity(aggregates.len());
                        for a in aggregates {
                            let mut its = block.values(cx, &a.args, &r).await?;
                            for o in &a.order {
                                its.push(block.value(cx, &o.expr, &r).await?);
                            }
                            args.push(its);
                        }
                        groups.add(key, args, cx.env, &mut cx.memory)?;
                    }
                }
                ready(groups.finish(cx.env)?)
            }
            Op::Window { input, windows } => {
                let mut input = self.input(input);
                let rows = input.drain(cx, block).await?;
                ready(window::run(windows, rows, cx, block).await?)
            }
            Op::Distinct { input, .. } => Ok(State::Distinct(self.input(input), HashSet::new())),
            Op::Sort { input, by, top } => {
                let keep = match top {
                    Some(l) => {
                        let (skip, count) = limits(cx, block, l).await?;
                        usize::try_from(skip.saturating_add(count)).unwrap_or(usize::MAX)
                    }
                    None => usize::MAX,
                };
                let rows = self.sorted(input, by, keep, cx, block).await?;
                ready(rows)
            }
            Op::Limit { input, limit } => {
                let (skip, left) = limits(cx, block, limit).await?;
                if left == 0 {
                    return Ok(State::Done);
                }
                Ok(State::Limit { input: self.input(input), skip, left })
            }
            Op::Set { first, rest } => {
                if rest.iter().all(|(op, all, _)| *op == SetOp::Union && *all) {
                    return Ok(State::Arms(std::iter::once(first).chain(rest.iter().map(|(_, _, q)| q)).map(|q| Run::new(q)).collect()));
                }
                let types: Vec<Type> = first.columns.iter().map(|c| c.ty.clone()).collect();
                let mut rows = cx.all(first).await?;
                for (op, all, q) in rest {
                    let right = cx.all(q).await?;
                    rows = combine(*op, *all, rows, right, &types)?;
                }
                ready(rows)
            }
            Op::Recursive { base, step, distinct, id } => {
                let types: Vec<Type> = base.columns.iter().map(|c| c.ty.clone()).collect();
                let mut seen = distinct.then(HashSet::new);
                let mut round = unseen(cx.all(base).await?, &mut seen, &types)?;
                let mut all = Vec::new();
                let mut rounds = 0;
                while !round.is_empty() {
                    cx.killer.check()?;
                    rounds += 1;
                    if rounds > cx.max_recursion {
                        return Err(Error::new(3636, format!("Recursive query aborted after {rounds} iterations. Try increasing @@cte_max_recursion_depth to a larger value.")));
                    }
                    let now = Arc::new(round);
                    let before = cx.working.insert(*id, now.clone());
                    let next = cx.all(step).await;
                    match before {
                        Some(b) => cx.working.insert(*id, b),
                        None => cx.working.remove(id),
                    };
                    round = unseen(next?, &mut seen, &types)?;
                    all.extend(Arc::unwrap_or_clone(now));
                }
                ready(all)
            }
        }
    }

    async fn step(&mut self, cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        let node = self.node.clone();
        match (&mut self.state, &node.op) {
            (State::New, _) => unreachable!("started before"),
            (State::Done, _) => Ok(None),
            (State::Ready(rows), _) => {
                let out: Vec<Row> = rows.by_ref().take(BATCH).collect();
                Ok((!out.is_empty()).then_some(out))
            }
            (State::Scan(s), _) => s.next(cx, block).await,
            (State::Over(input), Op::Filter { on, .. }) => {
                while let Some(rows) = input.next(cx, block).await? {
                    cx.killer.check()?;
                    let mut out = Vec::with_capacity(rows.len());
                    for r in rows {
                        if block.all_hold(cx, on, &r).await? {
                            out.push(r);
                        }
                    }
                    if !out.is_empty() {
                        return Ok(Some(out));
                    }
                }
                Ok(None)
            }
            (State::Over(input), Op::Project { exprs, .. }) => {
                let Some(rows) = input.next(cx, block).await? else { return Ok(None) };
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    out.push(block.values(cx, exprs, &r).await?);
                }
                Ok(Some(out))
            }
            (State::Loop(l), Op::NestedLoop { right, kind, on, .. }) => l.next(right, *kind, on, cx, block).await,
            (State::Hash(h), Op::HashJoin { kind, keys, on, .. }) => h.next(*kind, keys, on, cx, block).await,
            (State::Distinct(input, seen), Op::Distinct { columns, .. }) => {
                while let Some(rows) = input.next(cx, block).await? {
                    let mut out = Vec::new();
                    for r in rows {
                        let key = self_describing_key(&r[..*columns], &node)?;
                        if !seen.contains(&key) {
                            cx.memory.take(key.len() + 48)?;
                            seen.insert(key);
                            out.push(r);
                        }
                    }
                    if !out.is_empty() {
                        return Ok(Some(out));
                    }
                }
                Ok(None)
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
            (State::Arms(arms), _) => {
                while let Some(run) = arms.front_mut() {
                    if let Some(rows) = run.next(cx).await? {
                        return Ok(Some(rows));
                    }
                    arms.pop_front();
                }
                Ok(None)
            }
            _ => unreachable!("a node has its own state"),
        }
    }

    /// The input's rows in order; only the first `keep` when no more are wanted.
    async fn sorted(&self, input: &Arc<Node>, by: &[Order], keep: usize, cx: &mut Cx<'_>, block: &mut Block) -> Result<Vec<Row>> {
        let mut input = self.input(input);
        let mut rows: Vec<(Row, Row)> = Vec::new();
        while let Some(batch) = input.next(cx, block).await? {
            cx.killer.check()?;
            for r in batch {
                let mut key = Vec::with_capacity(by.len());
                for o in by {
                    key.push(block.value(cx, &o.expr, &r).await?);
                }
                cx.memory.row(&r)?;
                cx.memory.row(&key)?;
                rows.push((key, r));
            }
            // Twice what is wanted and a batch: sorting then costs a few comparisons for each row.
            if rows.len() > keep.saturating_mul(2).saturating_add(4 * BATCH) {
                sort(&mut rows, by);
                for (k, r) in rows.drain(keep..) {
                    cx.memory.give(&[k, r]);
                }
            }
        }
        sort(&mut rows, by);
        rows.truncate(keep);
        Ok(rows.into_iter().map(|(_, r)| r).collect())
    }
}

impl Loop {
    async fn next(&mut self, right: &Arc<Node>, kind: Join, on: &[plan::Expr], cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        let mut out = Vec::new();
        loop {
            cx.killer.check()?;
            let Some((left, cursor, matched)) = &mut self.at else {
                if self.rows.is_empty() {
                    match self.left.next(cx, block).await? {
                        Some(rows) => self.rows.extend(rows),
                        None => return Ok((!out.is_empty()).then_some(out)),
                    }
                }
                let left = self.rows.pop_front().expect("a batch isn't empty");
                let cursor = Cursor::new(right.clone(), left.clone());
                self.at = Some((left, cursor, false));
                continue;
            };
            let ended = match cursor.next(cx, block).await? {
                Some(rows) => {
                    for r in rows {
                        if !block.all_hold(cx, on, &r).await? {
                            continue;
                        }
                        *matched = true;
                        match kind {
                            Join::Inner | Join::Left => out.push(r),
                            Join::Semi | Join::Anti => break,
                        }
                    }
                    *matched && matches!(kind, Join::Semi | Join::Anti)
                }
                None => true,
            };
            if ended {
                // The left row's slots of the right side are NULL still.
                let alone = match kind {
                    Join::Inner => false,
                    Join::Left | Join::Anti => !*matched,
                    Join::Semi => *matched,
                };
                if alone {
                    out.push(std::mem::take(left));
                }
                self.at = None;
            }
            if out.len() >= BATCH {
                return Ok(Some(out));
            }
        }
    }
}

impl Hash {
    async fn next(&mut self, kind: Join, keys: &[HashKey], on: &[plan::Expr], cx: &mut Cx<'_>, block: &mut Block) -> Result<Option<Vec<Row>>> {
        while let Some(rows) = self.left.next(cx, block).await? {
            cx.killer.check()?;
            let mut out = Vec::new();
            for left in rows {
                let found = match hash_of(cx, block, keys, Side::Left, &left).await? {
                    Some(key) => self.table.get(&key).map_or(&[][..], |v| v),
                    None => &[],
                };
                let mut matched = false;
                for right in found {
                    let mut row = left.clone();
                    for s in &self.slots {
                        row[s.clone()].clone_from_slice(&right[s.clone()]);
                    }
                    if !block.all_hold(cx, on, &row).await? {
                        continue;
                    }
                    matched = true;
                    match kind {
                        Join::Inner | Join::Left => out.push(row),
                        Join::Semi | Join::Anti => break,
                    }
                }
                match kind {
                    Join::Left | Join::Anti if !matched => out.push(left),
                    Join::Semi if matched => out.push(left),
                    _ => {}
                }
            }
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
        Ok(None)
    }
}

/// Rows behind their sort keys, in order. Equal ones stay as they came.
fn sort(rows: &mut [(Row, Row)], by: &[Order]) {
    rows.sort_by(|(a, _), (b, _)| {
        let mut each = by.iter().zip(a.iter().zip(b)).map(|(o, (a, b))| {
            let c = order(a, b, &o.expr.ty);
            if o.desc { c.reverse() } else { c }
        });
        each.find(|c| c.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn ready(rows: Vec<Row>) -> Result<State> {
    Ok(State::Ready(rows.into_iter()))
}

/// The rows that weren't there before, when that counts.
fn unseen(rows: Vec<Row>, seen: &mut Option<HashSet<Vec<u8>>>, types: &[Type]) -> Result<Vec<Row>> {
    let Some(seen) = seen else { return Ok(rows) };
    let mut out = Vec::new();
    for r in rows {
        if seen.insert(row_key(&r, types)?) {
            out.push(r);
        }
    }
    Ok(out)
}

/// The slots a node's leaves fill.
fn filled(n: &Node, out: &mut Vec<std::ops::Range<usize>>) {
    match &n.op {
        Op::Scan(s) => {
            out.push(s.first_slot..s.first_slot + s.table.columns.len());
            out.extend(s.key_slot.map(|k| k..k + 1));
        }
        Op::Rows { first_slot, rows } => out.push(*first_slot..first_slot + rows.first().map_or(0, |r| r.len())),
        Op::Derived { slots, .. } | Op::Working { slots, .. } => out.push(slots.clone()),
        Op::Filter { input, .. } => filled(input, out),
        Op::NestedLoop { left, right, .. } | Op::HashJoin { left, right, .. } => {
            filled(left, out);
            filled(right, out);
        }
        _ => {}
    }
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

#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
}

/// The key of a row's side of a hash join; `None` when a NULL in it can't match.
async fn hash_of(cx: &mut Cx<'_>, block: &mut Block, keys: &[HashKey], side: Side, row: &[Value]) -> Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    for k in keys {
        let e = match side {
            Side::Left => &k.left,
            Side::Right => &k.right,
        };
        let v = block.value(cx, e, row).await?;
        if v.is_null() {
            if !k.null_safe {
                return Ok(None);
            }
            out.push(0);
            continue;
        }
        out.push(1);
        match k.by.0.by {
            As::Int => out.extend_from_slice(&cast::to_i128(&v, &e.ty, cx.env)?.to_be_bytes()),
            As::Str(c) => {
                let text = cast::to_collation(&v, &e.ty, c, cx.env)?;
                let from = out.len();
                out.extend_from_slice(&[0; 4]);
                c.sort_key(&text, &mut out);
                let n = (out.len() - from - 4) as u32;
                out[from..from + 4].copy_from_slice(&n.to_be_bytes());
            }
            _ => one_key(&v, &e.ty, &mut out)?,
        }
    }
    Ok(Some(out))
}

/// Bytes that are equal when two values of the type are: for groups and duplicates, NULL among them.
fn one_key(v: &Value, ty: &Type, out: &mut Vec<u8>) -> Result<()> {
    if let Value::Json(j) = v {
        // Equal numbers are written alike, and members are sorted.
        let text = j.to_string();
        out.push(1);
        out.extend_from_slice(&(text.len() as u32).to_be_bytes());
        out.extend_from_slice(text.as_bytes());
        return Ok(());
    }
    encode_key(v, &KeyPart { ty: ty.clone(), prefix: None, desc: false }, out)
}

pub fn row_key(row: &[Value], types: &[Type]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    row.iter().zip(types).try_for_each(|(v, t)| one_key(v, t, &mut out))?;
    Ok(out)
}

/// DISTINCT's key: it stands on the projection that says what the columns are.
fn self_describing_key(row: &[Value], n: &Node) -> Result<Vec<u8>> {
    let Op::Distinct { input, .. } = &n.op else { unreachable!("DISTINCT's node") };
    let Op::Project { exprs, .. } = &input.op else { unreachable!("DISTINCT stands on a projection") };
    let mut out = Vec::new();
    row.iter().zip(exprs).try_for_each(|(v, e)| one_key(v, &e.ty, &mut out))?;
    Ok(out)
}

/// UNION, EXCEPT and INTERSECT of rows of one shape. With ALL, a row is there as often as the counts
/// say; without, once.
fn combine(op: SetOp, all: bool, left: Vec<Row>, right: Vec<Row>, types: &[Type]) -> Result<Vec<Row>> {
    if op == SetOp::Union {
        let rows = left.into_iter().chain(right);
        if all {
            return Ok(rows.collect());
        }
        return unseen(rows.collect(), &mut Some(HashSet::new()), types);
    }
    let mut counts: HashMap<Vec<u8>, usize> = HashMap::new();
    for r in &right {
        *counts.entry(row_key(r, types)?).or_default() += 1;
    }
    let mut given = HashSet::new();
    let mut out = Vec::new();
    for r in left {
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
        if there == (op == SetOp::Intersect) && (all || given.insert(key)) {
            out.push(r);
        }
    }
    Ok(out)
}
