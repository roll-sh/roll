//! Grouping sets (GROUPING SETS, ROLLUP, CUBE): a node of its own, opened for a `Plan::Agg`
//! with sets, so that no line of it is in `AggNode::run` or in what that function inlines
//! (HANDOFF "Query memory, round 10": three forms inside `AggNode` each cost the plain GROUP
//! BY more than the gate allows). It runs them as nodeAgg.c does:
//!
//! - **Hashed sets** (HashAggregate / MixedAggregate): each row goes into every set's hash
//!   table as it comes (lookup_hash_entries), no row is kept; the empty sets' groups are the
//!   sorted phase advanced beside them. The tables share hash_mem and spill past it
//!   (`setspill`), their batches read back a set at a time.
//! - **Sorted sets** (GroupAggregate): a phase per rollup over its input sorted, each row
//!   fed to the next phase's sort as it is read (agg_retrieve_direct's sort_out), a group put
//!   out when it closes. While the input fits work_mem it is sorted in memory, as before.
//!
//! What it calls outside this file has callers of its own already; what had one caller (the
//! planner's questions, the spill, the tape set, `AggNode`'s methods) is written here or in
//! `setspill` again: a second caller would change how the first one is compiled.

use super::agg::{AggState, KeyNorm, feed, finish, group_key, hashed_sets_order, new_state, nondeterministic_keys, rollup_chains};
use super::extsort::{ExtSort, Sorted};
use super::fasthash::KeyIndex;
use super::pghash::{AggSizing, GroupOrder};
use super::setspill::SetsSpill;
use super::{BoxNode, ExecCtx, Node, Row, eval_all, workmem};
use crate::error::Result;
use crate::sql::expr::{Expr, eval};
use crate::sql::plan::{AggCall, Plan, SortKey};
use crate::types::{DataType as T, Value};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::Arc;

/// A group: its key (the set's columns and the passed-through ones, NULL for the others)
/// and its aggregates' states (a boxed slice: 40 bytes a group, and a type of its own
/// layout, which LLVM can't merge with `AggNode`'s group tuples' functions).
struct Group {
    key: Vec<Value>,
    states: Box<[AggState]>,
}

pub struct GroupingSetsNode {
    /// The input, until the first row is asked for.
    input: Option<BoxNode>,
    groups: Vec<Expr>,
    sets: Vec<Vec<usize>>,
    aggs: Vec<AggCall>,
    /// The plan node and its input's.
    plan: Arc<Plan>,
    plan_in: Arc<Plan>,
    /// Per set: the key's columns a group of it keeps (its own and the ones in no grouping
    /// set: values passed through from the group's rows, the binder's pass-through values,
    /// not grouping columns), and GROUPING()'s bitmask (a bit set for each grouping column not in the set,
    /// most significant first).
    keeps: Vec<Vec<bool>>,
    masks: Vec<i64>,
    colls: Vec<Option<KeyNorm>>,
    state: State,
}

enum State {
    /// Finished rows (sorted sets that fitted work_mem; nothing before the first row).
    Rows(std::vec::IntoIter<Row>),
    Hashed(Box<Hashed>),
    Phases(Box<Phases>),
}

/// The node for `plan`, an aggregation over `input` with grouping sets `sets`. (Out of
/// `open_node`, whose frame is on every plan level's stack. The plan's vectors are taken as
/// vectors and cloned as `open_node` clones them for an `AggNode`: `to_vec` of the sets
/// made a second user of the helper `Vec<Vec<usize>>::clone` inlines, that clone a wrapper
/// then inlined into `AggNode::run`, whose code changed.)
#[inline(never)]
#[allow(clippy::ptr_arg)]
pub(super) fn open(
    plan: &Arc<Plan>,
    input: &Arc<Plan>,
    groups: &Vec<Expr>,
    sets: &Vec<Vec<usize>>,
    aggs: &Vec<AggCall>,
    ctx: &ExecCtx,
) -> Result<BoxNode> {
    let ng = groups.len();
    let pass: Vec<bool> = (0..ng).map(|i| !sets.iter().any(|s| s.contains(&i))).collect();
    let keeps = sets.iter().map(|s| (0..ng).map(|i| s.contains(&i) || pass[i]).collect()).collect();
    let masks = sets
        .iter()
        .map(|s| (0..ng).filter(|&i| !pass[i]).fold(0i64, |m, i| (m << 1) | if s.contains(&i) { 0 } else { 1 }))
        .collect();
    Ok(Box::new(GroupingSetsNode {
        input: Some(super::nodes::open_agg_input(input, groups, aggs, ctx)?),
        groups: groups.clone(),
        sets: sets.clone(),
        aggs: aggs.clone(),
        plan: plan.clone(),
        plan_in: input.clone(),
        keeps,
        masks,
        colls: Vec::new(),
        state: State::Rows(Vec::new().into_iter()),
    }))
}

impl Node for GroupingSetsNode {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(input) = self.input.take() {
            self.state = self.start(input, ctx)?;
        }
        match &mut self.state {
            State::Rows(rows) => Ok(rows.next()),
            _ => self.step(ctx),
        }
    }
}

impl GroupingSetsNode {
    /// How the sets run, decided at the first row asked for: sorted when an aggregate sorts
    /// its input, when hashed aggregation is off or when the plan EXPLAIN shows is sorted.
    fn start(&mut self, input: BoxNode, ctx: &ExecCtx) -> Result<State> {
        self.colls = nondeterministic_keys(&self.groups, ctx);
        let ordered = self.aggs.iter().any(|a| a.distinct || !a.order_by.is_empty());
        if !ordered && crate::sql::paths::Gucs::read(ctx).hashagg {
            let (sorted, width) = super::pghash::sets_strategy(&self.plan, ctx);
            if !sorted {
                return Ok(State::Hashed(Box::new(self.hashed(input, width, ctx)?)));
            }
        }
        self.sorted(input, ctx)
    }

    /// The next row of a state that makes its rows as they are asked for.
    #[inline(never)]
    fn step(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let mut state = std::mem::replace(&mut self.state, State::Rows(Vec::new().into_iter()));
        let r = match &mut state {
            State::Rows(rows) => Ok(rows.next()),
            State::Hashed(h) => self.hashed_next(h, ctx),
            State::Phases(p) => self.phases_next(p, ctx),
        };
        self.state = state;
        r
    }

    /// A new group's aggregate states; direct arguments see the group's key.
    fn states(&self, key: &[Value], ctx: &ExecCtx) -> Result<Box<[AggState]>> {
        let mut states = Vec::with_capacity(self.aggs.len());
        for a in &self.aggs {
            states.push(new_state(a, eval_all(&a.direct, key, ctx)?)?);
        }
        Ok(states.into_boxed_slice())
    }

    /// A group's key for a row of grouping values `full`: the columns `keep` marks, NULL
    /// for the others.
    fn set_key(keep: &[bool], full: &[Value]) -> Vec<Value> {
        keep.iter().zip(full).map(|(k, v)| if *k { v.clone() } else { Value::Null }).collect()
    }

    /// A group's row: its key, its aggregates' results, GROUPING()'s bitmask.
    fn finish_group(&self, g: Group, mask: i64, ctx: &ExecCtx) -> Result<Row> {
        let mut row = g.key;
        row.reserve_exact(self.aggs.len() + 1);
        for (a, st) in self.aggs.iter().zip(g.states.into_vec()) {
            row.push(finish(a, st, ctx)?);
        }
        row.push(Value::Int8(mask));
        Ok(row)
    }

    /// An empty set's group over no rows: one row all the same, its key NULLs.
    fn empty_group(&self, ctx: &ExecCtx) -> Result<Group> {
        let key = vec![Value::Null; self.groups.len()];
        let states = self.states(&key, ctx)?;
        Ok(Group { key, states })
    }
}

// ── hashed sets ──

/// One grouping set's hash table.
struct Table {
    /// Its set's place in the node's sets.
    si: usize,
    /// The key columns PostgreSQL's table hashes (rollup order, without the keys that group
    /// nothing more), and its tuple's columns in the tuple's order (those, then the rest).
    hcols: Vec<usize>,
    tuple: Vec<usize>,
    /// The model of PostgreSQL's table (the groups' order), each group's hash in it.
    order: GroupOrder,
    ghash: Vec<u32>,
    index: KeyIndex,
    groups: Vec<Group>,
    /// The groups' keys as compared (normalised), when a collation normalises them.
    hkeys: Vec<Vec<Value>>,
}

struct Hashed {
    input: Option<BoxNode>,
    /// The empty sets (the sorted phase, finishing as the input ends): each one's place in
    /// the node's sets and its group, once a row came.
    plain: Vec<(usize, Option<Group>)>,
    tables: Vec<Table>,
    spill: SetsSpill,
    /// A collation normalises a key (`colls`).
    nondet: bool,
    /// The grouping values' types, a row's grouping values and (normalised) compared ones.
    types: Vec<T>,
    full: Vec<Value>,
    norm: Vec<Value>,
    out: std::vec::IntoIter<Row>,
}

/// Whether `a` and `b` agree on the columns `keep` marks.
#[inline(always)]
fn kept_eq(keep: &[bool], a: &[Value], b: &[Value]) -> bool {
    keep.iter().zip(a.iter().zip(b)).all(|(k, (x, y))| !*k || x == y)
}

/// A row's grouping values under a set's `keep`: hashed as the kept ones.
struct Kept<'a>(&'a [bool], &'a [Value]);

impl std::hash::Hash for Kept<'_> {
    #[inline(always)]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for (k, v) in self.0.iter().zip(self.1) {
            if *k {
                v.hash(state);
            }
        }
    }
}

impl GroupingSetsNode {
    /// The hash tables, as build_hash_tables makes them: one a non-empty set in rollup
    /// order, each sized for its estimated groups in its share of hash_mem, the memory of
    /// all counted together from the first group.
    fn hashed(&self, input: BoxNode, width: f64, ctx: &ExecCtx) -> Result<Hashed> {
        let ng = self.groups.len();
        let (est, red) = super::pghash::sets_tables(&self.plan, &self.plan_in, &self.groups, &self.sets, ctx);
        let (num_trans, trans_space) = crate::sql::paths::parallel::agg_transitions(&self.aggs);
        let order = hashed_sets_order(&self.sets);
        let sizing = AggSizing {
            input_width: width,
            num_trans,
            trans_space,
            num_hashes: order.len(),
            total_groups: order.iter().map(|(si, _)| est[*si]).sum(),
        };
        let hash_mem = super::pghash::hash_mem(ctx);
        let tables: Vec<Table> = order
            .into_iter()
            .map(|(si, cols)| {
                let hcols: Vec<usize> = cols.iter().copied().filter(|&i| !red[i]).collect();
                let mut tuple = cols.clone();
                tuple.extend((0..ng).filter(|i| !cols.contains(i)));
                let mut order = GroupOrder::new(hcols.iter().map(|&i| self.groups[i].ty()).collect(), ctx);
                order.size(sizing.nbuckets(est[si], hash_mem));
                Table { si, hcols, tuple, order, ghash: Vec::new(), index: KeyIndex::default(), groups: Vec::new(), hkeys: Vec::new() }
            })
            .collect();
        let mem = workmem::HashAggMem::new(workmem::work_mem(ctx), num_trans, state_chunks(&self.aggs));
        // (The columns of the input a spilled row keeps: those the aggregation reads; the
        // others go to disk as NULLs.)
        let mut need = Vec::new();
        let mut all = false;
        for g in &self.groups {
            all |= !super::need::mark(g, &mut need);
        }
        for a in &self.aggs {
            for x in a.args.iter().chain(&a.direct).chain(a.filter.iter()).chain(a.order_by.iter().map(|k| &k.expr)) {
                all |= !super::need::mark(x, &mut need);
            }
        }
        let types = crate::sql::paths::analyzejoins::col_types(&self.plan_in);
        let need = if all { vec![true; types.len()] } else { need };
        let slots: Vec<u64> = tables.iter().map(|t| t.order.slots()).collect();
        let spill = SetsSpill::new(mem, sizing.entry_size(), tables.iter().map(|t| est[t.si]).collect(), &slots, hash_mem, need, types);
        Ok(Hashed {
            input: Some(input),
            plain: (0..self.sets.len()).filter(|&i| self.sets[i].is_empty()).map(|i| (i, None)).collect(),
            tables,
            spill,
            nondet: self.colls.iter().any(Option::is_some),
            types: self.groups.iter().map(|g| g.ty()).collect(),
            full: Vec::with_capacity(ng),
            norm: Vec::new(),
            out: Vec::new().into_iter(),
        })
    }

    /// A row into the tables (lookup_hash_entries, advance_aggregates): every table's and
    /// the empty sets' groups (`only` None: a row of the input), or one table's (a row of
    /// its batch).
    #[inline(always)]
    fn hashed_row(&self, h: &mut Hashed, only: Option<usize>, row: &Row, ctx: &ExecCtx) -> Result<()> {
        h.full.clear();
        for g in &self.groups {
            h.full.push(eval(g, row, ctx)?);
        }
        if h.nondet {
            h.norm = group_key(&h.full, &self.colls);
        }
        if only.is_none() {
            for (si, g) in h.plain.iter_mut() {
                if g.is_none() {
                    let key = Self::set_key(&self.keeps[*si], &h.full);
                    let states = self.states(&key, ctx)?;
                    *g = Some(Group { key, states });
                }
                for (a, st) in self.aggs.iter().zip(g.as_mut().unwrap().states.iter_mut()) {
                    feed(a, st, row, ctx)?;
                }
            }
        }
        // (The values compared: the normalised ones under a normalising collation.)
        let nondet = h.nondet;
        let probe: &[Value] = if nondet { &h.norm } else { &h.full };
        for (ti, t) in h.tables.iter_mut().enumerate() {
            if only.is_some_and(|o| o != ti) {
                continue;
            }
            let keep = &self.keeps[t.si][..];
            let hash = t.index.hash(&Kept(keep, probe));
            let found = t.index.find(hash, |i| kept_eq(keep, probe, if nondet { &t.hkeys[i] } else { &t.groups[i].key }));
            let gi = match found {
                Some(gi) => {
                    // (In spill mode nodeAgg only looks a group up, SH_LOOKUP: the table
                    // doesn't grow.)
                    if !h.spill.spilling {
                        t.order.lookup(t.ghash[gi], gi);
                    }
                    gi
                }
                None => {
                    let hk: Vec<Value> = t.hcols.iter().map(|&i| probe[i].clone()).collect();
                    let pg = t.order.hash(&hk);
                    if h.spill.spilling {
                        // Spill mode: the row goes to the table's partition.
                        h.spill.spill(ti, pg, row, ctx)?;
                        continue;
                    }
                    let key = Self::set_key(keep, &h.full);
                    let states = self.states(&key, ctx)?;
                    if nondet {
                        t.hkeys.push(Self::set_key(keep, probe));
                    }
                    t.groups.push(Group { key, states });
                    let gi = t.groups.len() - 1;
                    t.index.insert(hash, gi);
                    t.ghash.push(pg);
                    t.order.lookup(pg, gi);
                    let len = workmem::minimal_tuple_len_order(&h.full, &h.types, &t.tuple, ctx);
                    h.spill.new_group(ti, len, t.order.slots());
                    gi
                }
            };
            for (a, st) in self.aggs.iter().zip(t.groups[gi].states.iter_mut()) {
                feed(a, st, row, ctx)?;
            }
        }
        Ok(())
    }

    /// A table's groups in its order, finished into `out`; the table left empty.
    fn table_out(&self, t: &mut Table, out: &mut Vec<Row>, ctx: &ExecCtx) -> Result<()> {
        let idx = t.order.order(1);
        let mut slots: Vec<Option<Group>> = std::mem::take(&mut t.groups).into_iter().map(Some).collect();
        out.reserve(slots.len());
        for i in idx {
            if let Some(g) = slots[i].take() {
                out.push(self.finish_group(g, self.masks[t.si], ctx)?);
            }
        }
        Ok(())
    }

    /// The input read into the tables: the empty sets' groups, then each table's.
    #[inline(never)]
    fn hashed_fill(&self, h: &mut Hashed, mut input: BoxNode, ctx: &ExecCtx) -> Result<()> {
        while let Some(row) = input.next(ctx)? {
            ctx.check()?;
            self.hashed_row(h, None, &row, ctx)?;
        }
        drop(input);
        h.spill.end_input(false)?;
        let mut out = Vec::new();
        for (si, g) in std::mem::take(&mut h.plain) {
            let g = match g {
                Some(g) => g,
                None => self.empty_group(ctx)?,
            };
            out.push(self.finish_group(g, self.masks[si], ctx)?);
        }
        for t in h.tables.iter_mut() {
            self.table_out(t, &mut out, ctx)?;
        }
        h.out = out.into_iter();
        Ok(())
    }

    /// The next batch of spilled rows aggregated in its table (agg_refill_hash_table: every
    /// table emptied, its size kept), that table's groups made rows; false: none left.
    #[cold]
    #[inline(never)]
    fn hashed_batch(&self, h: &mut Hashed, ctx: &ExecCtx) -> Result<bool> {
        let Some(mut b) = h.spill.next_batch() else {
            if let Some(instr) = ctx.instr.borrow().as_ref() {
                instr.update(Arc::as_ptr(&self.plan) as usize, |s| s.hashagg = Some(h.spill.stats()));
            }
            return Ok(false);
        };
        for t in h.tables.iter_mut() {
            t.index = KeyIndex::default();
            t.groups.clear();
            t.hkeys.clear();
            t.ghash.clear();
            t.order.reset();
        }
        while let Some(row) = h.spill.read(&mut b)? {
            ctx.check()?;
            self.hashed_row(h, Some(b.table), &row, ctx)?;
        }
        h.spill.end_input(true)?;
        let mut out = Vec::new();
        self.table_out(&mut h.tables[b.table], &mut out, ctx)?;
        h.out = out.into_iter();
        Ok(true)
    }

    fn hashed_next(&self, h: &mut Hashed, ctx: &ExecCtx) -> Result<Option<Row>> {
        if let Some(input) = h.input.take() {
            self.hashed_fill(h, input, ctx)?;
        }
        loop {
            ctx.check()?;
            if let Some(r) = h.out.next() {
                return Ok(Some(r));
            }
            if !self.hashed_batch(h, ctx)? {
                return Ok(None);
            }
        }
    }
}

/// The chunks a group's by-reference transition states take (`HashAggMem::trans_chunks`).
fn state_chunks(aggs: &[AggCall]) -> Vec<i64> {
    crate::sql::paths::parallel::agg_state_chunks(aggs)
}

// ── sorted sets ──

/// A buffered row with its grouping values (a boxed slice: 40 bytes to swap in a sort,
/// and a type of its own layout, as `Group`).
struct Held {
    row: Row,
    full: Box<[Value]>,
}

/// Sorted sets past work_mem: the phase being read, the next one's sort being fed.
struct Phases {
    /// The rollups (`rollup_chains`): each one's sets, largest first, and its sort columns.
    chains: Vec<(Vec<usize>, Vec<usize>)>,
    /// The phase being read, its rows, and the sort of the next one's.
    pi: usize,
    sorted: Sorted,
    next: Option<ExtSort>,
    /// The phase's sets' running groups; the row's grouping values and the last row's
    /// compared ones (two vectors, swapped a row: none made), once the phase has a row.
    cur: Vec<Option<Group>>,
    full: Vec<Value>,
    prev: Vec<Value>,
    has_prev: bool,
    /// A collation normalises a key (`colls`).
    nondet: bool,
    ready: VecDeque<Row>,
    /// The input's column types, and the columns the aggregates read (the others count as
    /// NULLs in a sort's tuple).
    types: Vec<T>,
    mask: Option<Vec<bool>>,
    done: bool,
}

/// Whether two grouping values are in one group (NULLs are).
#[inline(always)]
fn same_group(a: &Value, b: &Value) -> bool {
    match (a.is_null(), b.is_null()) {
        (true, true) => true,
        (false, false) => a == b,
        _ => false,
    }
}

impl GroupingSetsNode {
    /// Sorted sets: the input buffered while it fits work_mem (sized as its buffer fills:
    /// its rows times the last one's tuple, a test only as often as the buffer grows) and
    /// then grouped in memory; past it, grouped over the rest of the input as it comes
    /// (`Phases`).
    fn sorted(&self, mut input: BoxNode, ctx: &ExecCtx) -> Result<State> {
        let work_mem = workmem::work_mem(ctx);
        let mut types: Option<Vec<T>> = None;
        let mut rows: Vec<Row> = Vec::with_capacity(4);
        'read: loop {
            while rows.len() < rows.capacity() {
                let Some(r) = input.next(ctx)? else { break 'read };
                ctx.check()?;
                rows.push(r);
            }
            let types = types.get_or_insert_with(|| crate::sql::paths::analyzejoins::col_types(&self.plan_in));
            let t = workmem::minimal_tuple_len_cols(rows.last().expect("a buffered row"), types, None, ctx);
            if rows.len() as i64 * (workmem::maxalign(t) + 16) > work_mem {
                let types = std::mem::take(types);
                return Ok(State::Phases(Box::new(self.phases(rows, input, types, ctx)?)));
            }
            rows.reserve(1);
        }
        drop(input);
        Ok(State::Rows(self.sorted_in_memory(rows, ctx)?.into_iter()))
    }

    /// Sorted sets over a buffered input: a phase per rollup over the rows sorted for it; a
    /// phase puts out its sets' groups as they end, the larger set's first.
    fn sorted_in_memory(&self, rows: Vec<Row>, ctx: &ExecCtx) -> Result<Vec<Row>> {
        let mut items: Vec<Held> = Vec::with_capacity(rows.len());
        for row in rows {
            let full = eval_all(&self.groups, &row, ctx)?.into_boxed_slice();
            items.push(Held { row, full });
        }
        let nondet = self.colls.iter().any(Option::is_some);
        let mut out = Vec::new();
        for (chain, cols) in &rollup_chains(&self.sets) {
            let keys: Vec<SortKey> = cols
                .iter()
                .map(|&c| SortKey { expr: Expr::Col(c, self.groups[c].ty()), desc: false, nulls_first: false, using: super::agg::coll_lt(&self.groups[c], Some(&self.plan_in), ctx) })
                .collect();
            let mut f = |a: &Held, b: &Held| -> Result<Ordering> {
                for (k, &c) in keys.iter().zip(cols.iter()) {
                    match super::nodes::compare_values(&a.full[c], &b.full[c], k, ctx)? {
                        Ordering::Equal => {}
                        o => return Ok(o),
                    }
                }
                Ok(Ordering::Equal)
            };
            let mut cmp = super::pgsort::Cmp::new(&mut f).stops(ctx);
            super::pgsort::pg_qsort(&mut items, &mut cmp);
            if let Some(e) = cmp.err {
                return Err(e);
            }
            let mut cur: Vec<Option<Group>> = (0..chain.len()).map(|_| None).collect();
            // (A row is compared with the one before it over their grouping values where
            // they lie: no key vector made and freed a row. That pair of an allocation and a
            // free a row took the allocator's slow path whenever the block size's page was
            // nearly full, which follows what earlier statements left: the sorted query read
            // 2-4% more after hashed ones. Normalised keys, under a normalising collation,
            // are still made a row.)
            let mut last: Option<Vec<Value>> = None;
            for i in 0..items.len() {
                ctx.check()?;
                let Held { row, full } = &items[i];
                let norm = nondet.then(|| group_key(full, &self.colls));
                let (prev, hk): (Option<&[Value]>, &[Value]) = match &norm {
                    Some(n) => (last.as_deref(), &n[..]),
                    None => (i.checked_sub(1).map(|j| &items[j].full[..]), &full[..]),
                };
                self.phase_row(chain, cols, &mut cur, prev, hk, full, row, &mut out, ctx)?;
                if norm.is_some() {
                    last = norm;
                }
            }
            self.phase_end(chain, &mut cur, &mut out, ctx)?;
        }
        Ok(out)
    }

    /// A row of a phase (rollup `chain`, sorted on `cols`): the sets whose group ended with
    /// the last row (`prev`, the row's normalised grouping values `hk`) put out, the larger
    /// set's first; then the row into each set's running group.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn phase_row(
        &self,
        chain: &[usize],
        cols: &[usize],
        cur: &mut [Option<Group>],
        prev: Option<&[Value]>,
        hk: &[Value],
        full: &[Value],
        row: &Row,
        out: &mut impl Extend<Row>,
        ctx: &ExecCtx,
    ) -> Result<()> {
        if let Some(p) = prev {
            // How many leading sort columns still agree.
            let same = cols.iter().take_while(|&&c| same_group(&p[c], &hk[c])).count();
            for (ci, &si) in chain.iter().enumerate() {
                if same < self.sets[si].len()
                    && let Some(g) = cur[ci].take()
                {
                    out.extend([self.finish_group(g, self.masks[si], ctx)?]);
                }
            }
        }
        // (The chain's largest set starts a group with this row: every smaller set's group
        // that goes on shows this row's values from here. nodeAgg projects a group of any set
        // from grp_firstTuple, the first tuple of the largest set's current group, so a
        // subtotal shows the key as its last finer group's first row has it: of 1.0, 1.00 and
        // 1.000 under ROLLUP (n, y), the row of n alone shows the n of the last (n, y).)
        let fresh = cur.first().is_some_and(Option::is_none);
        for (ci, &si) in chain.iter().enumerate() {
            match &mut cur[ci] {
                None => {
                    let key = Self::set_key(&self.keeps[si], full);
                    let states = self.states(&key, ctx)?;
                    cur[ci] = Some(Group { key, states });
                }
                Some(g) if fresh => {
                    for ((v, keep), f) in g.key.iter_mut().zip(&self.keeps[si]).zip(full) {
                        if *keep {
                            v.clone_from(f);
                        }
                    }
                }
                Some(_) => {}
            }
            for (a, st) in self.aggs.iter().zip(cur[ci].as_mut().unwrap().states.iter_mut()) {
                feed(a, st, row, ctx)?;
            }
        }
        Ok(())
    }

    /// A phase's input ended: its running groups put out (an empty set's over no rows too).
    fn phase_end(&self, chain: &[usize], cur: &mut [Option<Group>], out: &mut impl Extend<Row>, ctx: &ExecCtx) -> Result<()> {
        for (ci, &si) in chain.iter().enumerate() {
            let g = match cur[ci].take() {
                Some(g) => g,
                None if self.sets[si].is_empty() => self.empty_group(ctx)?,
                None => continue,
            };
            out.extend([self.finish_group(g, self.masks[si], ctx)?]);
        }
        Ok(())
    }

    /// The sort of a phase's input: on its rollup's columns `cols` (the grouping
    /// expressions, a sorted tuple's resjunk columns), within work_mem as tuplesort counts it.
    #[allow(clippy::ptr_arg)]
    fn sorter(&self, cols: &[usize], types: &Vec<T>, mask: &Option<Vec<bool>>, ctx: &ExecCtx) -> ExtSort {
        let keys: Vec<SortKey> = cols
            .iter()
            .map(|&c| super::agg::group_sort_key(&self.groups[c], false, false, Some(&self.plan_in), ctx))
            .collect();
        ExtSort::new(&keys, types.clone(), mask.clone(), None, false, ctx)
    }

    /// Sorted sets past work_mem, as PostgreSQL's GroupAggregate runs them: the first
    /// phase's input (`rows` read so far, then the rest of `input`) sorted through extsort
    /// (runs on disk, counted as tuplesort's), read by `phases_next`.
    #[cold]
    #[inline(never)]
    fn phases(&self, rows: Vec<Row>, mut input: BoxNode, mut types: Vec<T>, ctx: &ExecCtx) -> Result<Phases> {
        // (The sorts' keys go after the rows' columns: types for as many as they have.)
        types.resize(rows.first().map_or(types.len(), |r| r.len()), T::Unknown);
        // (The input's columns the aggregates read; the others count as NULLs.)
        let mut read = Vec::new();
        let marked = self.aggs.iter().all(|a| {
            a.args.iter().chain(&a.filter).chain(a.order_by.iter().map(|k| &k.expr)).all(|e| super::need::mark(e, &mut read))
        });
        let mask = marked.then(|| (0..types.len()).map(|i| read.get(i).copied().unwrap_or(false)).collect::<Vec<bool>>());
        // (The columns neither the aggregates nor the grouping expressions read: PostgreSQL's
        // sorted tuple doesn't have them, a held row has them as NULLs.)
        let unread: Vec<usize> = match marked && self.groups.iter().all(|g| super::need::mark(g, &mut read)) {
            true => (0..types.len()).filter(|&i| !read.get(i).copied().unwrap_or(false)).collect(),
            false => Vec::new(),
        };
        let chains = rollup_chains(&self.sets);
        let mut p = Phases {
            pi: 0,
            sorted: Sorted::default(),
            next: None,
            cur: Vec::new(),
            full: Vec::with_capacity(self.groups.len()),
            prev: Vec::with_capacity(self.groups.len()),
            has_prev: false,
            nondet: self.colls.iter().any(Option::is_some),
            ready: VecDeque::new(),
            types,
            mask,
            done: chains.is_empty(),
            chains,
        };
        let Some((chain, cols)) = p.chains.first() else { return Ok(p) };
        let mut sort = self.sorter(cols, &p.types, &p.mask, ctx);
        for mut r in rows {
            for &i in &unread {
                r[i] = Value::Null;
            }
            sort.put(r, None, ctx)?;
        }
        while let Some(mut r) = input.next(ctx)? {
            ctx.check()?;
            for &i in &unread {
                r[i] = Value::Null;
            }
            sort.put(r, None, ctx)?;
        }
        drop(input);
        p.sorted = sort.finish(ctx)?.0;
        p.cur = (0..chain.len()).map(|_| None).collect();
        p.next = p.chains.get(1).map(|(_, c)| self.sorter(c, &p.types, &p.mask, ctx));
        Ok(p)
    }

    /// The next group of the phases: a phase's rows read in its order, each fed to the next
    /// phase's sort (agg_retrieve_direct's sort_out); when it ends, the next phase's sort
    /// is finished and read.
    fn phases_next(&self, p: &mut Phases, ctx: &ExecCtx) -> Result<Option<Row>> {
        loop {
            if let Some(r) = p.ready.pop_front() {
                return Ok(Some(r));
            }
            if p.done {
                return Ok(None);
            }
            let (chain, cols) = &p.chains[p.pi];
            match p.sorted.next(ctx)? {
                Some(row) => {
                    ctx.check()?;
                    p.full.clear();
                    for g in &self.groups {
                        p.full.push(eval(g, &row, ctx)?);
                    }
                    let norm = p.nondet.then(|| group_key(&p.full, &self.colls));
                    let hk: &[Value] = norm.as_deref().unwrap_or(&p.full);
                    let prev = p.has_prev.then_some(&p.prev[..]);
                    self.phase_row(chain, cols, &mut p.cur, prev, hk, &p.full, &row, &mut p.ready, ctx)?;
                    // (The row's compared values are the last row's now.)
                    match norm {
                        Some(n) => p.prev = n,
                        None => std::mem::swap(&mut p.prev, &mut p.full),
                    }
                    p.has_prev = true;
                    if let Some(n) = p.next.as_mut() {
                        n.put(row, None, ctx)?;
                    }
                }
                None => {
                    self.phase_end(chain, &mut p.cur, &mut p.ready, ctx)?;
                    match p.next.take() {
                        Some(sort) => {
                            p.sorted = sort.finish(ctx)?.0;
                            p.pi += 1;
                            p.cur = (0..p.chains[p.pi].0.len()).map(|_| None).collect();
                            p.has_prev = false;
                            p.next = p.chains.get(p.pi + 1).map(|(_, c)| self.sorter(c, &p.types, &p.mask, ctx));
                        }
                        None => p.done = true,
                    }
                }
            }
        }
    }
}
