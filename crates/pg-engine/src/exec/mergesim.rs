//! What ExecMergeJoin reads of its inputs (nodeMergejoin.c's state machine), for EXPLAIN
//! ANALYZE. The engine's merge join reads its inner side whole and probes it; PostgreSQL's
//! walks the two sorted inputs together, so its inner plan returns the rows the walk asks
//! for: fewer than the input when the join ends first, more when rows are read again
//! after a restore to the mark (an outer row with the last one's key). Those are the
//! inner node's `actual rows`. A Materialize over the inner side (create_mergejoin_plan's,
//! for an input that can't mark and restore cheaply) keeps the rows from the mark on
//! only (ExecMaterialMarkPos trims its tuplestore): its `Storage` line.
//!
//! `Walk` runs the state machine as the join feeds it its outer rows, over the inner
//! rows by number; a join's other clauses (its join filter) are asked for each pair the
//! merge clauses match (`qual`), as EXEC_MJ_JOINTUPLES asks them.

use super::{ExecCtx, Instr};
use crate::error::Result;
use crate::sql::plan::SortKey;
use crate::types::Value;
use std::cmp::Ordering;
use std::rc::Rc;

/// MJEvalOuterValues / MJEvalInnerValues of a row: its keys can match, can't (a NULL
/// key), or end the join (a NULL first key that sorts last, on a side whose unmatched
/// rows aren't filled in).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Eval {
    Matchable,
    NonMatchable,
    EndOfJoin,
}

/// The join as create_mergejoin_plan and ExecInitMergeJoin set it up.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    /// A left or anti join (mj_FillOuter).
    pub fill_outer: bool,
    /// An anti join: an outer row is done at its first match.
    pub anti: bool,
    /// A semi join or a unique inner side (single_match).
    pub single_match: bool,
    /// No mark and restore: single_match with every join clause a merge clause.
    pub skip_mark_restore: bool,
    /// The inner plan is a Materialize (mj_ExtraMarks): marked as it is skipped too.
    pub extra_marks: bool,
}

/// What the inner plan is asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Inner {
    /// It returns row `n` (ExecProcNode).
    Fetch(usize),
    /// ExecMarkPos, the next row to return being `n`.
    Mark(usize),
    /// ExecRestrPos to the mark.
    Restore,
}

/// The rows each input returned, the inner side's re-reads counted, and how far into the
/// inner input the walk got (the rows a Materialize over it read from below).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Reads {
    pub outer: u64,
    pub inner: u64,
    pub inner_far: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    InitOuter,
    InitInner,
    JoinTuples,
    NextInner,
    NextOuter,
    TestOuter,
    SkipTest,
    SkipOuterAdvance,
    SkipInnerAdvance,
    EndInner,
}

/// ExecMergeJoin's walk, fed its outer rows as the join reads them: after each it stands
/// where PostgreSQL's join would ask its outer plan for the next row, so `reads` is what
/// the inputs returned so far (a join not read to its end has read that much).
#[derive(Debug)]
pub struct Walk {
    f: Flags,
    ni: usize,
    st: St,
    /// The current inner row (None: the input's end), the inner plan's next row, its mark,
    /// and the marked row.
    i: Option<usize>,
    ipos: usize,
    mark_pos: usize,
    marked: Option<usize>,
    done: bool,
    /// `outer` reached a joined row the join has not returned yet.
    pending: bool,
    pub reads: Reads,
}

impl Walk {
    /// Over `ni` inner rows.
    pub fn new(ni: usize, f: Flags) -> Walk {
        Walk { f, ni, st: St::InitOuter, i: None, ipos: 0, mark_pos: 0, marked: None, done: false, pending: false, reads: Reads::default() }
    }

    fn fetch_inner(&mut self, iev: &dyn Fn(usize) -> Eval, ask: &mut dyn FnMut(Inner)) -> Eval {
        self.i = (self.ipos < self.ni).then_some(self.ipos);
        match self.i {
            Some(n) => {
                ask(Inner::Fetch(n));
                self.ipos += 1;
                self.reads.inner += 1;
                self.reads.inner_far = self.reads.inner_far.max(self.ipos);
                iev(n)
            }
            None => Eval::EndOfJoin,
        }
    }

    fn mark(&mut self, ask: &mut dyn FnMut(Inner)) {
        self.mark_pos = self.ipos;
        ask(Inner::Mark(self.ipos));
    }

    /// The outer plan returned a row whose keys evaluate to `row` (None: its end); the walk
    /// goes on to the first joined row it returns (kept for `joined`), or to where it asks
    /// for the next outer row. `iev` evaluates an inner row's keys, `cmp(i)` compares this
    /// outer row's with inner row `i`'s (MJCompare: Less when the outer row sorts first),
    /// `ask` hears what the inner plan is asked. Call `rest` before, with the last outer
    /// row's `cmp`. False once the join has ended: PostgreSQL reads no outer row after.
    pub fn outer(
        &mut self,
        row: Option<Eval>,
        iev: &dyn Fn(usize) -> Eval,
        cmp: &mut dyn FnMut(usize) -> Ordering,
        qual: &mut dyn FnMut(usize) -> bool,
        ask: &mut dyn FnMut(Inner),
    ) -> bool {
        if self.done {
            return false;
        }
        if row.is_some() {
            self.reads.outer += 1;
        }
        // The state that asked for the row.
        match (self.st, row.unwrap_or(Eval::EndOfJoin)) {
            (St::EndInner, _) if row.is_some() => return true,
            (_, Eval::EndOfJoin) => {
                self.done = true;
                return false;
            }
            (_, Eval::NonMatchable) => return true,
            (St::InitOuter, Eval::Matchable) => self.st = St::InitInner,
            (St::NextOuter, Eval::Matchable) => self.st = St::TestOuter,
            (St::SkipOuterAdvance, Eval::Matchable) => self.st = St::SkipTest,
            // (`rest` was not called: the walk is not where the join is.)
            _ => {
                self.done = true;
                return false;
            }
        }
        self.pending = self.run(iev, cmp, qual, ask) == Stop::Joined;
        !self.done
    }

    /// The join returned a joined row of the current outer row: the walk goes on to it (the
    /// first one `outer` reached already).
    pub fn joined(
        &mut self,
        iev: &dyn Fn(usize) -> Eval,
        cmp: &mut dyn FnMut(usize) -> Ordering,
        qual: &mut dyn FnMut(usize) -> bool,
        ask: &mut dyn FnMut(Inner),
    ) {
        if !std::mem::take(&mut self.pending) && !self.done && !self.wants_outer() {
            self.run(iev, cmp, qual, ask);
        }
    }

    /// The join is done with the current outer row: the walk goes on to where it asks for
    /// the next.
    pub fn rest(
        &mut self,
        iev: &dyn Fn(usize) -> Eval,
        cmp: &mut dyn FnMut(usize) -> Ordering,
        qual: &mut dyn FnMut(usize) -> bool,
        ask: &mut dyn FnMut(Inner),
    ) {
        self.pending = false;
        while !self.done && !self.wants_outer() {
            self.run(iev, cmp, qual, ask);
        }
    }

    fn wants_outer(&self) -> bool {
        matches!(self.st, St::InitOuter | St::NextOuter | St::SkipOuterAdvance | St::EndInner)
    }

    /// To the next row the join returns, the next outer row it asks for, or its end.
    /// `qual(i)`: the join's other clauses hold for the current outer row and inner row `i`.
    fn run(
        &mut self,
        iev: &dyn Fn(usize) -> Eval,
        cmp: &mut dyn FnMut(usize) -> Ordering,
        qual: &mut dyn FnMut(usize) -> bool,
        ask: &mut dyn FnMut(Inner),
    ) -> Stop {
        loop {
            match self.st {
                St::InitOuter | St::NextOuter | St::SkipOuterAdvance | St::EndInner => return Stop::Outer,
                St::InitInner => match self.fetch_inner(iev, ask) {
                    Eval::Matchable => self.st = St::SkipTest,
                    Eval::NonMatchable => {
                        if self.f.extra_marks {
                            self.mark(ask);
                        }
                    }
                    Eval::EndOfJoin if self.f.fill_outer => self.st = St::EndInner,
                    Eval::EndOfJoin => break,
                },
                St::JoinTuples => {
                    // (A pair the join filter rejects is passed over: the next inner row.)
                    if !qual(self.i.expect("an inner row")) {
                        self.st = St::NextInner;
                        continue;
                    }
                    self.st = if self.f.anti || self.f.single_match { St::NextOuter } else { St::NextInner };
                    // (An anti join returns nothing for a match.)
                    if !self.f.anti {
                        return Stop::Joined;
                    }
                }
                St::NextInner => match self.fetch_inner(iev, ask) {
                    Eval::Matchable => {
                        self.st = match cmp(self.i.expect("an inner row")) {
                            Ordering::Equal => St::JoinTuples,
                            _ => St::NextOuter,
                        }
                    }
                    Eval::NonMatchable => self.st = St::NextOuter,
                    Eval::EndOfJoin => {
                        self.i = None;
                        self.st = St::NextOuter;
                    }
                },
                St::TestOuter => {
                    let m = self.marked.expect("a marked inner row");
                    if cmp(m) == Ordering::Equal {
                        if !self.f.skip_mark_restore {
                            self.ipos = self.mark_pos;
                            ask(Inner::Restore);
                            self.i = Some(m);
                        }
                        self.st = St::JoinTuples;
                    } else {
                        match self.i.map_or(Eval::EndOfJoin, iev) {
                            Eval::Matchable => self.st = St::SkipTest,
                            Eval::NonMatchable => self.st = St::SkipInnerAdvance,
                            Eval::EndOfJoin if self.f.fill_outer => self.st = St::EndInner,
                            Eval::EndOfJoin => break,
                        }
                    }
                }
                St::SkipTest => match cmp(self.i.expect("an inner row")) {
                    Ordering::Equal => {
                        if !self.f.skip_mark_restore {
                            self.mark(ask);
                        }
                        self.marked = self.i;
                        self.st = St::JoinTuples;
                    }
                    Ordering::Less => self.st = St::SkipOuterAdvance,
                    Ordering::Greater => self.st = St::SkipInnerAdvance,
                },
                St::SkipInnerAdvance => {
                    if self.f.extra_marks {
                        self.mark(ask);
                    }
                    match self.fetch_inner(iev, ask) {
                        Eval::Matchable => self.st = St::SkipTest,
                        Eval::NonMatchable => {}
                        Eval::EndOfJoin if self.f.fill_outer => self.st = St::EndInner,
                        Eval::EndOfJoin => break,
                    }
                }
            }
        }
        self.done = true;
        Stop::End
    }
}

#[derive(PartialEq, Eq)]
enum Stop {
    Outer,
    Joined,
    End,
}

/// The walk of one merge join under EXPLAIN ANALYZE, told to the instrumentation as it
/// goes (so a join its parent stops reading shows what it read till then): the inner
/// node's rows are the rows the walk had it return, in place of the whole input the engine
/// read (`n` rows, taken off once); under a Materialize that node's rows are those, with
/// the rows it read from below for the node under it and its tuplestore's figures
/// (counted at the inner plan's key + 2, `explain::ExNode::counted_at`).
pub struct Run {
    keys: Vec<SortKey>,
    /// The inner rows' keys in the input's order, and the current outer row's.
    ikeys: Vec<Vec<Value>>,
    okey: Vec<Value>,
    fill_outer: bool,
    nulls_first: bool,
    walk: Walk,
    store: Option<MarkStore>,
    instr: Rc<Instr>,
    inner_key: usize,
    /// What the instrumentation was told so far: rows returned, rows read from below.
    told: (u64, usize),
}

impl Run {
    /// `lens`: the inner rows' tuple lengths when a Materialize is over them.
    pub fn new(
        keys: Vec<SortKey>,
        ikeys: Vec<Vec<Value>>,
        lens: Option<Vec<i64>>,
        f: Flags,
        inner_key: usize,
        instr: Rc<Instr>,
        ctx: &ExecCtx,
    ) -> Run {
        let n = ikeys.len() as u64;
        instr.update(inner_key, |s| s.rows = s.rows.saturating_sub(n));
        if lens.is_some() {
            instr.update(inner_key + 2, |s| s.loops += 1);
        }
        Run {
            nulls_first: keys.first().is_some_and(|k| k.nulls_first),
            keys,
            walk: Walk::new(ikeys.len(), f),
            ikeys,
            okey: Vec::new(),
            fill_outer: f.fill_outer,
            store: lens.map(|l| MarkStore::new(super::workmem::work_mem(ctx), l)),
            instr,
            inner_key,
            told: (0, 0),
        }
    }

    /// The join read an outer row with these keys (None: the outer side's end). False once
    /// PostgreSQL's join has ended. `qual(i)`: the join filter over this outer row and inner
    /// row `i` (a join with one calls `rest` when it is done with an outer row: what is left
    /// of the last one's walk here asks no filter).
    pub fn outer(&mut self, k: Option<&[Value]>, qual: Qual, ctx: &ExecCtx) -> Result<bool> {
        self.go(Go::Rest, &mut |_| Ok(true), ctx)?;
        if let Some(k) = k {
            self.okey.clear();
            self.okey.extend_from_slice(k);
        }
        self.go(Go::Outer(k.is_some()), qual, ctx)
    }

    /// The join returned a joined row of the outer row.
    pub fn joined(&mut self, qual: Qual, ctx: &ExecCtx) -> Result<()> {
        self.go(Go::Joined, qual, ctx).map(|_| ())
    }

    /// The join is done with the outer row: the walk passes the pairs of it that are left.
    pub fn rest(&mut self, qual: Qual, ctx: &ExecCtx) -> Result<()> {
        self.go(Go::Rest, qual, ctx).map(|_| ())
    }

    fn go(&mut self, go: Go, qual: Qual, ctx: &ExecCtx) -> Result<bool> {
        let Run { keys, ikeys, okey, walk, store, .. } = self;
        let (fill_outer, nulls_first) = (self.fill_outer, self.nulls_first);
        let eval = |k: &[Value], fill: bool| {
            if !k.iter().any(Value::is_null) {
                Eval::Matchable
            } else if k[0].is_null() && !nulls_first && !fill {
                Eval::EndOfJoin
            } else {
                Eval::NonMatchable
            }
        };
        let iev = |i: usize| eval(&ikeys[i], false);
        let err = std::cell::RefCell::new(None);
        let mut cmp = |i: usize| {
            for (x, sk) in keys.iter().enumerate() {
                match super::nodes::compare_values(&okey[x], &ikeys[i][x], sk, ctx) {
                    Ok(Ordering::Equal) => {}
                    Ok(c) => return c,
                    Err(e) => {
                        err.borrow_mut().get_or_insert(e);
                        return Ordering::Equal;
                    }
                }
            }
            Ordering::Equal
        };
        let mut holds = |i: usize| match qual(i) {
            Ok(b) => b,
            Err(e) => {
                err.borrow_mut().get_or_insert(e);
                true
            }
        };
        let mut ask = |a: Inner| {
            if let Some(s) = store.as_mut() {
                s.ask(a)
            }
        };
        let more = match go {
            Go::Rest => {
                walk.rest(&iev, &mut cmp, &mut holds, &mut ask);
                true
            }
            Go::Joined => {
                walk.joined(&iev, &mut cmp, &mut holds, &mut ask);
                true
            }
            Go::Outer(row) => walk.outer(row.then(|| eval(okey, fill_outer)), &iev, &mut cmp, &mut holds, &mut ask),
        };
        if let Some(e) = err.into_inner() {
            return Err(e);
        }
        let reads = walk.reads;
        let (rows, far) = (reads.inner - self.told.0, (reads.inner_far - self.told.1) as u64);
        self.told = (reads.inner, reads.inner_far);
        match &self.store {
            None if rows > 0 => self.instr.update(self.inner_key, |s| s.rows += rows),
            None => {}
            Some(store) => {
                let (disk, bytes) = store.mem.stats();
                if far > 0 {
                    self.instr.update(self.inner_key, |s| s.rows += far);
                }
                self.instr.update(self.inner_key + 2, |s| {
                    s.rows += rows;
                    let (d0, b0) = s.material.unwrap_or_default();
                    s.material = Some((d0 || disk, b0.max(bytes as u64)));
                });
            }
        }
        Ok(more)
    }
}

/// A join filter's verdict on the current outer row and an inner row, by its number.
pub type Qual<'q> = &'q mut dyn FnMut(usize) -> Result<bool>;

enum Go {
    Rest,
    Joined,
    /// (With a row, or at the outer side's end.)
    Outer(bool),
}

/// A Materialize's tuplestore under the walk (ExecMaterial with EXEC_FLAG_MARK, no rewind):
/// a row is stored as it is first read, and every ExecMarkPos frees the rows before the one
/// ahead of the mark (tuplestore_trim keeps one), moving the rest down once an eighth of
/// them or more went. `lens`: the rows' t_len. (On disk nothing is trimmed.)
pub struct MarkStore {
    pub mem: super::workmem::StoreMem,
    lens: Vec<i64>,
    /// Rows stored, freed, and moved out of the pointer array (by number).
    stored: usize,
    freed: usize,
    shift: usize,
}

impl MarkStore {
    pub fn new(allowed: i64, lens: Vec<i64>) -> Self {
        MarkStore { mem: super::workmem::StoreMem::new(allowed, false), lens, stored: 0, freed: 0, shift: 0 }
    }

    pub fn ask(&mut self, a: Inner) {
        match a {
            Inner::Fetch(n) if n == self.stored => {
                self.stored += 1;
                if self.mem.put(self.lens[n]) {
                    for &l in &self.lens[self.freed..=n] {
                        self.mem.dumped(l);
                    }
                }
            }
            Inner::Mark(next) if self.mem.disk.is_none() => {
                // (The oldest read pointer is the mark: the rows before the one ahead of it.)
                let upto = next.saturating_sub(1).min(self.stored);
                if upto <= self.freed {
                    return;
                }
                let nremove = upto - self.shift;
                let compact = if nremove < self.mem.count() / 8 { 0 } else { nremove };
                self.mem.trim(&self.lens[self.freed..upto], compact);
                self.freed = upto;
                self.shift += compact;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(outer: &[Option<i32>], inner: &[Option<i32>], f: Flags, store: Option<&mut MarkStore>) -> (Reads, Vec<Inner>) {
        run_with(outer, inner, f, store, &|_, _| true)
    }

    /// `qual(outer row, inner row)`: the join filter, by the rows' numbers.
    fn run_with(
        outer: &[Option<i32>],
        inner: &[Option<i32>],
        f: Flags,
        store: Option<&mut MarkStore>,
        qual: &dyn Fn(usize, usize) -> bool,
    ) -> (Reads, Vec<Inner>) {
        let ev = |k: Option<i32>, fill: bool| match k {
            Some(_) => Eval::Matchable,
            None if !fill => Eval::EndOfJoin,
            None => Eval::NonMatchable,
        };
        let mut asked = Vec::new();
        let mut store = store;
        let mut w = Walk::new(inner.len(), f);
        let iev = |i: usize| ev(inner[i], false);
        let mut last: Option<Option<i32>> = None;
        for (on, o) in outer.iter().map(Some).chain([None]).enumerate() {
            let mut ask = |a| {
                asked.push(a);
                if let Some(s) = store.as_deref_mut() {
                    s.ask(a)
                }
            };
            w.rest(&iev, &mut |i| last.unwrap().cmp(&inner[i]), &mut |i| qual(on.wrapping_sub(1), i), &mut ask);
            last = o.copied().or(last);
            if !w.outer(o.map(|k| ev(*k, f.fill_outer)), &iev, &mut |i| o.unwrap().cmp(&inner[i]), &mut |i| qual(on, i), &mut ask) {
                break;
            }
        }
        (w.reads, asked)
    }

    #[test]
    fn inner_join_reads() {
        // Four inner rows a key, forty outer keys of five thousand: the inner side is read to
        // the first row past the last outer key.
        let outer: Vec<Option<i32>> = (1..=40).map(Some).collect();
        let inner: Vec<Option<i32>> = (0..20000).map(|i| Some(i / 4)).collect();
        let (r, _) = run(&outer, &inner, Flags::default(), None);
        assert_eq!((r.outer, r.inner, r.inner_far), (40, 165, 165));
        // Four outer rows a key over unique inner rows: each outer row reads one row on (the
        // first of the next key), the same one again after a restore.
        let outer: Vec<Option<i32>> = (4..164).map(|i| Some(i / 4)).collect();
        let inner: Vec<Option<i32>> = (1..=5000).map(Some).collect();
        let (r, asked) = run(&outer, &inner, Flags::default(), None);
        assert_eq!((r.outer, r.inner, r.inner_far), (160, 161, 41));
        assert_eq!(asked.iter().filter(|a| **a == Inner::Restore).count(), 120);
    }

    #[test]
    fn a_join_not_read_to_its_end() {
        // The inner side is read as far as the rows the join returned need it.
        let inner: Vec<Option<i32>> = (0..40).map(|i| Some(i / 4)).collect();
        let iev = |_: usize| Eval::Matchable;
        let mut w = Walk::new(inner.len(), Flags::default());
        let mut cmp = |i: usize| Some(1).cmp(&inner[i]);
        assert!(w.outer(Some(Eval::Matchable), &iev, &mut cmp, &mut |_| true, &mut |_| {}));
        assert_eq!(w.reads.inner, 5);
        w.joined(&iev, &mut cmp, &mut |_| true, &mut |_| {});
        assert_eq!(w.reads.inner, 5);
        w.joined(&iev, &mut cmp, &mut |_| true, &mut |_| {});
        assert_eq!(w.reads.inner, 6);
        w.rest(&iev, &mut cmp, &mut |_| true, &mut |_| {});
        assert_eq!(w.reads.inner, 9);
    }

    #[test]
    fn single_match_and_outer_joins() {
        let outer: Vec<Option<i32>> = vec![Some(1), Some(1), Some(2), Some(5), None];
        let inner: Vec<Option<i32>> = vec![Some(1), Some(2), Some(2), Some(3)];
        // A semi join without mark and restore: an outer row is done at its first match.
        let f = Flags { single_match: true, skip_mark_restore: true, ..Flags::default() };
        let (r, asked) = run(&outer, &inner, f, None);
        assert_eq!((r.outer, r.inner), (4, 4));
        assert!(!asked.iter().any(|a| matches!(a, Inner::Mark(_) | Inner::Restore)));
        // A left join reads its outer side to the end once the inner side is out.
        let f = Flags { fill_outer: true, ..Flags::default() };
        let (r, _) = run(&outer, &inner, f, None);
        assert_eq!((r.outer, r.inner), (5, 5));
    }

    #[test]
    fn a_join_filter_passes_pairs_over() {
        // Two outer rows of one key over three inner rows of it and one past it. A filter
        // that takes nothing: each outer row reads its three and the row that ends them, the
        // second from the marked row it is restored to (4 + 3 inner rows returned).
        let (outer, inner) = (vec![Some(1), Some(1)], vec![Some(1), Some(1), Some(1), Some(2)]);
        let f = Flags::default();
        let (r, _) = run_with(&outer, &inner, f, None, &|_, _| false);
        assert_eq!((r.outer, r.inner, r.inner_far), (2, 7, 4));
        // A semi join whose filter takes the third pair only: with a filter the walk marks
        // and restores (no skip_mark_restore), and an outer row is done at that pair.
        let semi = Flags { single_match: true, ..Flags::default() };
        let (r, _) = run_with(&outer, &inner, semi, None, &|_, i| i == 2);
        assert_eq!((r.outer, r.inner, r.inner_far), (2, 5, 3));
    }

    #[test]
    fn mark_store_trims() {
        // Every row its own key: each mark frees the rows before the one ahead of it, so the
        // store never holds more than a few.
        let keys: Vec<Option<i32>> = (0..3000).map(Some).collect();
        let mut store = MarkStore::new(64 * 1024, vec![28i64; 3000]);
        let f = Flags { extra_marks: true, ..Flags::default() };
        let (r, _) = run(&keys, &keys, f, Some(&mut store));
        assert_eq!((r.outer, r.inner), (3000, 3000));
        let (disk, bytes) = store.mem.stats();
        assert!(!disk && bytes < 17 * 1024, "{disk} {bytes}");
    }
}
