//! The executor: plans run as pull-based iterators over rows.

pub mod agg;
pub(crate) mod blockfile;
pub(crate) mod bytesort;
pub mod derive;
pub mod dml;
pub mod epq;
pub mod extsort;
pub mod fasthash;
pub mod fastsort;
pub mod groupsets;
pub mod hashjoin;
pub mod hashspill;
pub mod heldrows;
pub mod merge;
mod mergesim;
pub mod kernel;
pub mod lookup;
pub mod nearest;
pub mod need;
pub mod parallel_part;
mod heaporder;
mod kept;
pub mod parscan;
pub mod partial;
mod placed;
pub mod planref;
pub(crate) mod others;
pub mod nodes;
pub mod scan;
pub mod pghash;
pub mod pipe;
pub mod pgstat;
pub mod pgsort;
pub mod search;
mod setop_sorted;
pub mod setspill;
pub mod sizing;
pub mod skipcount;
pub mod spill;
mod storedrow;
pub mod replication;
pub(crate) mod ri;
pub mod rowsize;
pub mod toast;
pub mod trigger;
pub mod tuplestore;
pub mod vector;
#[cfg_attr(not(debug_assertions), allow(dead_code))]
mod widths;
pub mod window;
mod winstream;
pub mod workmem;

use crate::catalog::Catalog;
use crate::catalog::names::CatalogNames;
use crate::error::{Error, Result, code};
use crate::session::state::SessionState;
use crate::sql::expr::{Expr, Subquery, SubqueryKind, array_op, eval};
use crate::sql::plan::Plan;
use crate::txn::Txn;
use crate::types::array::ArrayValue;
use crate::types::text::FormatCtx;
use crate::types::{DataType, Value};
use std::cell::{Cell, RefCell};
use fasthash::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

pub type Row = Vec<Value>;

/// Values a parallel scan's workers compute over its rows for the node above
/// (`Node::compute_in_workers`).
#[derive(Default)]
pub struct Computed {
    /// The values, put after each row's columns.
    pub extra: Vec<kernel::K>,
    /// Columns a row with the values doesn't need any more (read by nothing but them): NULL.
    pub drop: Vec<usize>,
    /// Of those, the ones each value reads as a distance's column argument and nothing else
    /// reads: not decoded, the distance computed over the stored bytes (`K::dist_raw`).
    pub raw: Vec<usize>,
    /// A bounded sort's wish over value `topk.t.col` (`Node::topk_below`).
    pub topk: Option<TopWish>,
    /// Nothing reads the rows' order (a Parallel Hash's inner side, whose participants
    /// insert in no set order): a modelled heap's rows may come as stored, not put in heap
    /// order first.
    pub any_order: bool,
    /// The rows wanted with these columns alone (ascending), in this order, the values after
    /// them: a hash join's inner rows as its table holds them (`nodes::Narrow`). A scan that
    /// makes them so says it by the length it returns (`Node::compute_in_workers`).
    pub proj: Option<Box<[u32]>>,
    /// Nothing but the rows is asked for, by a reader of every one of them in the scan's
    /// order (a sort, an aggregation of them all; `nodes::read_in_chunks`): an unfiltered
    /// sequential scan reads its chunks on this thread, with workers on or off, where its
    /// serial path makes each row at a higher cost. With `proj`, of those columns alone.
    pub whole: bool,
}

/// A batch of a scan's rows as they are stored (`Node::next_stored_batch`): each row's encoded
/// values (`storage::row::encode_row`'s bytes: its header gone, its out-of-line values put
/// back, every column of the table there) one after another, and where each ends.
#[derive(Default)]
pub struct StoredBatch {
    pub bytes: Vec<u8>,
    pub ends: Vec<u32>,
}

impl StoredBatch {
    /// The rows, in the scan's order.
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        let mut from = 0;
        self.ends.iter().map(move |&e| {
            let r = &self.bytes[from..e as usize];
            from = e as usize;
            r
        })
    }
}

/// What a bounded sort wants of the rows below it (`Node::topk_below`): its bound, and its
/// first key, a column compared by the type's order (no USING operator).
#[derive(Clone, Copy, Debug)]
pub struct TopK {
    pub col: usize,
    pub desc: bool,
    pub nulls_first: bool,
    pub k: usize,
    /// Equal first keys may win on a later sort key, so must reach the full sort.
    pub keep_ties: bool,
}

impl TopK {
    /// `nodes::compare_values` of two values of the key without a USING operator.
    pub fn cmp(&self, a: &Value, b: &Value) -> std::cmp::Ordering {
        use std::cmp::Ordering::{Equal, Greater, Less};
        match (a.is_null(), b.is_null()) {
            (true, true) => Equal,
            (true, false) => if self.nulls_first { Less } else { Greater },
            (false, true) => if self.nulls_first { Greater } else { Less },
            _ => {
                let o = a.cmp_total(b);
                if self.desc { o.reverse() } else { o }
            }
        }
    }
}

/// A bounded sort's wish with its word on when it holds (`Node::topk_below`): `heap` is set
/// once the sort's bounded heap is in use. Until then no row may be dropped for the wish:
/// the sort may still quicksort all its rows (its input ending early) or go to tape (its
/// bound not fitting work_mem), and either takes every row.
#[derive(Clone, Debug)]
pub struct TopWish {
    pub t: TopK,
    pub heap: Arc<std::sync::atomic::AtomicBool>,
}

/// What is known of a plan in `ExecCtx::kept_calls`.
#[derive(Clone)]
enum CallPlan {
    /// Nobody has looked yet.
    New,
    /// It isn't one expression: it is run.
    Run,
    Is(Rc<KeptCall>),
}

/// The statement of a SQL function that computes one row from its arguments alone (`ExecCtx::kept_call`).
struct KeptCall {
    /// The catalog and the user its constant calls were computed over and as.
    over: (u64, u32),
    /// Over the arguments (`Expr::Outer(1, i)`).
    value: Expr,
    /// What the function returns of it, over `value` as column 0; None: `value`.
    result: Option<Expr>,
}

impl KeptCall {
    /// Of a scalar call's statement: `Project [result] <- Limit 1 <- Project [value] <- One`.
    fn of(plan: &crate::sql::plan::Plan) -> Option<KeptCall> {
        use crate::sql::plan::Plan as P;
        let P::Project { input, exprs } = plan else { return None };
        let P::Limit { input: body, limit: Some(Expr::Const(Value::Int8(1), _)), offset: None, with_ties: None, .. } = &**input else { return None };
        let P::Project { input: one, exprs: values } = &**body else { return None };
        let ([result], [value], P::One) = (&exprs[..], &values[..], &**one) else { return None };
        // (No sub-select but calls: what those keep for the statement is by its number in this plan.)
        let mut plain = true;
        for e in [result, value] {
            e.walk(&mut |x| plain &= !matches!(x, Expr::Subquery(s) if s.call.is_none()));
        }
        plain.then(|| KeptCall { over: (0, 0), value: value.clone(), result: (!matches!(result, Expr::Col(0, _))).then(|| result.clone()) })
    }

    /// With the values of its constant calls, which making the generic plan computes. (One that fails is left to who comes to it.)
    fn folded(&self, ctx: &ExecCtx) -> KeptCall {
        let fold = |e: &Expr| {
            e.clone().transform(&mut |x| {
                let call = matches!(&x, Expr::Subquery(s) if crate::sql::binder::fold::proc_call(s).is_some());
                Ok(match call.then(|| crate::sql::expr::eval_now(&x, &[], ctx)) {
                    Some(Ok(v)) => Expr::Const(v, x.ty()),
                    _ => x,
                })
            })
        };
        KeptCall {
            over: ctx.kept_over(),
            value: fold(&self.value).unwrap_or_else(|_| self.value.clone()),
            result: self.result.as_ref().map(|r| fold(r).unwrap_or_else(|_| r.clone())),
        }
    }
}

/// A row as `Node::each_stored` hands it out.
pub enum Stored<'a> {
    /// As stored (header and values, `storage::row`).
    Bytes(&'a [u8]),
    /// A stored row's values (after its header, `storage::row`), the row being its columns
    /// `cols` in this order (`Node::each_picked`).
    Cols(&'a [u8], &'a [u32]),
    /// Decoded, as `next` makes it.
    Row(Row),
}

/// `Node::each_keyed`'s taker of the rows its filter leaves out, as stored: shown in the
/// store's batches, so no row is copied for it.
pub trait Rest {
    /// The scan can't give them so (a row not as stored, or a scan that isn't of all the
    /// table's rows in key order): nothing more is taken.
    fn none(&mut self);
    /// A batch of the store's the scan has read to its end: its rows `left` (their indexes,
    /// ascending) are the ones left out. (The batch is the scan's to fill again after.)
    fn batch(&mut self, batch: &crate::storage::batch::RowBatch, left: &[u32]);
    /// The scan is done, and these are all the rows it read, left out or not.
    fn end(&mut self, read: crate::storage::rewrite::Marks);
}

/// A running plan node.
pub trait Node {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>>;

    /// `next` up to `n` times, the rows thrown away (an OFFSET's): how many there were, fewer
    /// than `n` at the node's end. A node whose rows nothing else reads may pass them over
    /// unmade (a sequential scan: read and counted as `next` counts them, not decoded;
    /// PostgreSQL's Limit fetches a skipped tuple and deforms nothing of it).
    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        let mut k = 0;
        while k < n && self.next(ctx)?.is_some() {
            k += 1;
        }
        Ok(k)
    }

    /// `next`'s row and, after it, the rows the node holds ready that the next calls of
    /// `next` would give (a parallel scan: the rest of the batch its workers sent), pushed to
    /// `out` in that order: what `next` alone gives, a run at a call. False: no row is left.
    fn next_run(&mut self, out: &mut Vec<Row>, ctx: &ExecCtx) -> Result<bool> {
        Ok(match self.next(ctx)? {
            Some(r) => {
                out.push(r);
                true
            }
            None => false,
        })
    }

    /// Take the rest of the projected rows for the outer row of a nested loop's
    /// last `next`. A reader that asks must consume the whole run in order.
    fn projected_tail(&mut self) -> Option<nodes::ProjectedTail<'_>> {
        None
    }

    /// How many rows `next` would still return, counted without making them, by a node that
    /// can (its filter evaluated on each as `next` would; None: it can't, and nothing was
    /// read). What `count(*)` over a catalog scan reads.
    fn count_rest(&mut self, _ctx: &ExecCtx) -> Result<Option<u64>> {
        Ok(None)
    }

    /// The rows `next` would return, in its order, handed to `f` as their stored bytes
    /// (`Stored::Bytes`) by a node that can (a plain sequential scan with nothing to evaluate,
    /// lock or count per row but the scan's own counts: COPY TO's of a table); a row `f`
    /// doesn't take (false) comes again decoded (`Stored::Row`). None: this node can't, and
    /// nothing was read.
    fn each_stored(&mut self, _f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, _ctx: &ExecCtx) -> Result<Option<()>> {
        Ok(None)
    }

    /// The rows `next` would return, in its order, each handed to `f` with its data key: as
    /// stored (`Stored::Bytes`) where `next` would only have counted and decoded it (its
    /// filter decided over the stored values, nothing out of line), else decoded as `next`
    /// makes it (`Stored::Row`, the key after the columns). A plain sequential scan with its
    /// key, under a DELETE (`DeleteNode`'s batches). None: this node can't, and nothing was
    /// read. `rest` (when given) gets every other row the scan read, as stored, in the
    /// store's batches (`Rest`): the rows the statement leaves, for the table's file
    /// (`storage::rewrite`).
    fn each_keyed(&mut self, _f: &mut dyn FnMut(&[u8], Stored<'_>) -> Result<()>, _rest: Option<&mut dyn Rest>, _ctx: &ExecCtx) -> Result<Option<()>> {
        Ok(None)
    }

    /// The rows `next` would return, in its order, handed to `f` as the stored values of the
    /// columns they are (`Stored::Cols`) by a node that can (a plain index scan, and the
    /// projections over one that keep its columns as they are: what a query's rows go to the
    /// client from); a row `f` doesn't take (false) comes again decoded (`Stored::Row`), as
    /// one the node can't offer that way does. None: this node can't, and nothing was read.
    fn each_picked(&mut self, _f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, _ctx: &ExecCtx) -> Result<Option<()>> {
        Ok(None)
    }

    /// One column of every row in the same order as `next`, for a
    /// reader that needs only that column. None means nothing was read.
    fn each_column(&mut self, _col: usize, _f: &mut dyn FnMut(&Value) -> Result<()>, _ctx: &ExecCtx) -> Result<Option<()>> {
        Ok(None)
    }

    /// ExecReScan: read again from the start, under the enclosing rows the caller pushed
    /// now (`ExecCtx::with_outer`), whose values a parameterized scan's conditions read.
    /// False: this node can't, and nothing changed (the caller opens the plan again).
    fn rescan(&mut self, _ctx: &ExecCtx) -> Result<bool> {
        Ok(false)
    }

    /// Whether `rescan` may succeed on this node as it is now (what it would ask of the
    /// context aside): a SubPlan's tree that can't is dropped after its run, not kept.
    fn can_rescan(&self) -> bool {
        false
    }

    /// Whether `restart` can make this node, which ran to its end, what opening its plan
    /// node again would (ExecutorStart over a kept tree: `collect_kept`), this node and
    /// every node below it. Asked before anything restarts: false changes nothing.
    fn restartable(&self, _ctx: &ExecCtx) -> bool {
        false
    }

    /// Let go of what an execution that ran to its end holds (its snapshot's iterators and
    /// rows, what is queued until the node goes), as dropping the node would: kept now for a
    /// next execution to `restart`, it holds only what its plan decides.
    fn park(&mut self) {}

    /// Start over as a new execution of the statement (`restartable` said it can): what
    /// opening the plan node does, in its order (errors, counts, statement triggers), over
    /// the node's state; per-execution state as a new node has it.
    fn restart(&mut self, _ctx: &ExecCtx) -> Result<()> {
        Err(crate::error::internal("restart of a node that can't"))
    }

    /// Of a tree parked for its next execution (`park`): take `plan` as its plan from now
    /// on, a plan of the same shape as its own made for other values (a custom plan's scan
    /// chosen again, `Analyzed::rechosen`: the nodes above the scan the same, the scan of the
    /// same table, access and index, its bounds, filter and estimates of other constants),
    /// for `restart` to run it as opening it would. False: it can't, and nothing changed.
    fn adopt(&mut self, _plan: &Arc<Plan>) -> bool {
        false
    }

    /// Before its first row: a node that can may leave out the rows whose column `col` (an
    /// oid) is none of `keys`, which nothing above can match (an inner or semi hash join's
    /// outer side, its inner side built: a catalog scan then reads the matching rows through
    /// its hash instead of every row). Nothing it leaves out would have shown in any way.
    fn restrict_keys(&mut self, _col: usize, _keys: &[u32], _ctx: &ExecCtx) -> Result<()> {
        Ok(())
    }

    /// A deferred DML node's AFTER triggers, once the whole statement's rows are done: the
    /// row events, then (`stmt`) the statement's.
    fn end(&mut self, _ctx: &ExecCtx, _stmt: bool) -> Result<()> {
        Ok(())
    }

    /// An Async Foreign Scan's first request (ExecAsyncRequest): sent now, its rows read
    /// later, while the Append runs its other members.
    fn prefetch(&mut self, _ctx: &ExecCtx) -> Result<()> {
        Ok(())
    }

    /// A DML node's target table.
    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        None
    }

    /// Whether this DML node's statement triggers want the rows its inheritance children
    /// change (transition tables).
    fn captures(&self) -> bool {
        false
    }

    /// The rows a member of an inheritance DML kept for its parent's transition tables.
    fn take_captured(&mut self) -> Vec<trigger::AfterRow> {
        Vec::new()
    }

    /// Rows of the children for this (parent) DML node's transition tables.
    fn add_captured(&mut self, _rows: Vec<trigger::AfterRow>) {}

    /// Run this node's rows as a pipeline in a parallel scan's workers (`pipe`), when it
    /// can (a parallel scan below that hasn't started, through nodes that can be stages):
    /// the scan's workers run the hash join probes `above` (bottom first) after this
    /// node's own, and aggregate the rows coming out of the last as `spec` says
    /// (`partial`). Some(the level of this node's own rows): then `next_item` gives them.
    fn pipeline(
        &mut self,
        _above: Vec<Arc<pipe::Stage>>,
        _spec: Option<Arc<partial::Spec>>,
        _ctx: &ExecCtx,
    ) -> Result<Option<u8>> {
        Ok(None)
    }

    /// Compute `c.extra` over this scan's rows in a parallel scan's workers, when it can (a
    /// sequential scan that hasn't started reading and can go parallel). Some(the row's
    /// length without them): a row with the values computed (all of them: none where a
    /// kernel left one to `eval`) has them after its columns (`Computed`). The length of
    /// `c.proj` where the rows are made of those columns alone, the table's width where not.
    fn compute_in_workers(&mut self, _c: Computed, _ctx: &ExecCtx) -> Result<Option<usize>> {
        Ok(None)
    }

    /// Whether this node's rows come as batches (`next_flat`): a scan that said, by the
    /// length `compute_in_workers` returned, that it makes its rows of `Computed::proj`'s
    /// columns alone, with nothing left to do to a row on this thread.
    fn has_flat(&self) -> bool {
        false
    }

    /// The next batch of this node's rows, their values side by side in one vector, and the
    /// rows' width; None: the end. Asked only of a node with `has_flat`, and then for every
    /// row from the first: no row of it is made a vector.
    fn next_flat(&mut self, _ctx: &ExecCtx) -> Result<Option<(Vec<Value>, usize)>> {
        Err(crate::error::internal("a node without batches was asked for one"))
    }

    /// Before this node's first row, asked by a reader of every row in the scan's order that
    /// holds them as bytes (a Sort, `ExtSort::put_stored`): whether its rows come as they are
    /// stored, a batch at a time (`next_stored_batch`), no value made of them here. An unfiltered
    /// sequential scan that reads its chunks on this thread (`Computed::whole`) says yes;
    /// its rows are then read through `next_stored_batch` alone. False: nothing was changed but
    /// what `Computed::whole` changes (`nodes::read_in_chunks` need not ask again).
    fn stored_rows(&mut self, _ctx: &ExecCtx) -> Result<bool> {
        Ok(false)
    }

    /// `stored_rows` asked by a reader that takes out of each row the columns this node was
    /// opened to make and no other (a projection that moves columns,
    /// `ProjectNode::stored_rows`): a column it wasn't asked for may be there as stored where
    /// a made row has a NULL. False: nothing was changed but what `Computed::whole` changes,
    /// and not that where the node can tell before it asks (a scan with a filter or a limit:
    /// its reader goes on to ask for its columns, `project_columns`, as one that never asked).
    fn stored_rows_picked(&mut self, _ctx: &ExecCtx) -> Result<bool> {
        Ok(false)
    }

    /// The next batch of this node's rows as stored; None: the end. Asked only of a node
    /// that said yes to `stored_rows`, and then for every row.
    fn next_stored_batch(&mut self, _ctx: &ExecCtx) -> Result<Option<StoredBatch>> {
        Err(crate::error::internal("a node without stored rows was asked for them"))
    }

    /// A bounded sort above reads this node's rows (before its first) and wants only those
    /// that may be among its first `k` by column `col` (`TopK`): a parallel scan's workers
    /// computing that column may drop rows its bounded heap would discard as they come
    /// (`take_skipped` counts them). True when this node passes it on.
    fn topk_below(&mut self, _t: TopWish) -> bool {
        false
    }

    /// The rows dropped for `topk_below`, so far.
    fn take_skipped(&mut self) -> usize {
        0
    }

    /// Grouped parts of an exact bitmap keep its selected keys until
    /// the hash aggregate knows it will not spill.
    fn pending_bitmap(&self, _ctx: &ExecCtx) -> bool {
        false
    }

    /// Discard the partial aggregates and read the selected rows from
    /// the start, without reading or charging the bitmap index again.
    fn replay_bitmap(&mut self, _ctx: &ExecCtx) -> Result<()> {
        Err(crate::error::internal("a scan without a bitmap to replay"))
    }

    /// The next row, with the stages it has been through, or part (after `pipeline`).
    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<pipe::Item>> {
        Ok(self.next(ctx)?.map(|r| pipe::Item::Row(r, pipe::ALL)))
    }

    /// The columns this node's rows come ordered by, each with its direction and NULLs
    /// placement (an index scan's key columns, in the index's order), before its first row:
    /// rows with equal values of the first k of them come one after another, for every k.
    /// By their places in the rows `next` gives now: a node that makes its rows of some columns
    /// only (`project_columns`) says where each is among those, and ends at one that isn't.
    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        None
    }

    /// Pairs of this node's columns that hold equal values in every row it returns (a nested
    /// loop's outer column and the inner column an index condition equates with it), before
    /// its first row: its rows' order by one is their order by the other.
    fn equal_cols(&self) -> Vec<(usize, usize)> {
        Vec::new()
    }

    /// `key_order` of a node whose order depends on how it will run (a grouping that streams
    /// its sorted groups), before its first row.
    fn output_order(&self, _ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        self.key_order()
    }

    /// Before its first row: a node that can makes its rows only of its columns `cols`
    /// (ascending), in that order, as a projection of them above would (true); what it reads
    /// and checks is unchanged.
    fn project_columns(&mut self, _cols: &[u32], _ctx: &ExecCtx) -> bool {
        false
    }

    /// The columns of the rows `next` gives, where the node knows them (a table's scan, a
    /// join of both sides' rows): what `project_columns` could leave out. None: not known.
    fn row_width(&self) -> Option<usize> {
        None
    }

    /// Before its first row: every row of this node will be read, by a reader that stops for
    /// nothing but an error (a hash join's build): a node that can may read ahead of the rows
    /// it gives, where that shows in nothing (a nested loop its outer rows, a batch's inner
    /// index scans read together: `NestLoopNode::ahead`).
    fn read_whole(&mut self, ctx: &ExecCtx) {
        self.read_whole_for(None, ctx);
    }

    /// As read_whole, with the consuming aggregate when no intervening
    /// expression can fail. A bitmap join needs that stronger guarantee
    /// before it charges scans for rows its reader has yet to see.
    fn read_whole_for(&mut self, _agg: Option<&agg::AggNode>, _ctx: &ExecCtx) {}

    /// Asked by a projection whose every row is read (`whole_in_order`), before
    /// `project_columns`: this node gives such a reader the columns from its chunks
    /// (`compute_in_workers`, `Computed::whole` with `proj`), which costs less a row than
    /// rows made of them one at a time. A sequential scan.
    fn chunks_for_whole(&self) -> bool {
        false
    }

    /// Before its first row: every row of this node will be read, in its order
    /// (`nodes::read_in_chunks`). A projection over a sequential scan then has the scan make
    /// its rows of the columns the expressions read, a chunk at a time on this thread
    /// (`Computed::whole` with `proj`): the same rows in the same order.
    fn whole_in_order(&mut self, _ctx: &ExecCtx) {}

    /// A projection's expressions, before its first row: an aggregation above may read its
    /// rows through them (`pipeline_projected`).
    fn projection(&self) -> Option<&[Expr]> {
        None
    }

    /// `pipeline` with no stages above, for an aggregation whose `spec` reads this
    /// projection's input rows (its keys and arguments with the projection's expressions
    /// put in for its columns): the rows the workers leave to the serial path come out
    /// projected, the parts as they are.
    fn pipeline_projected(&mut self, _spec: Arc<partial::Spec>, _ctx: &ExecCtx) -> Result<Option<u8>> {
        Ok(None)
    }

    /// A right semi join on one integer column, with no residual condition.
    /// Return each matching candidate range once, in first-probe order.
    /// None leaves the input ready for the join's ordinary row loop.
    fn semi_matches(&mut self, _col: usize, _built: &pipe::Built, _ctx: &ExecCtx) -> Result<Option<Vec<(u32, u32)>>> {
        Ok(None)
    }
}

pub type BoxNode = Box<dyn Node>;

/// A source taken out of a node while it restarts (`Node::restart`), until it is put back
/// (a unit struct: no allocation).
pub(crate) struct Taken;

impl Node for Taken {
    fn next(&mut self, _ctx: &ExecCtx) -> Result<Option<Row>> {
        Err(crate::error::internal("a node's source taken out"))
    }
}

/// Executor trees restarted (`reopen`), for tests.
#[doc(hidden)]
pub static TREE_RESTARTS: crate::counter::Counter = crate::counter::Counter::new();

/// `node`, restarted when it can be (`Node::restartable`), else `plan` opened anew.
fn reopen(plan: &Arc<Plan>, node: Option<BoxNode>, ctx: &ExecCtx) -> Result<BoxNode> {
    match node {
        Some(mut n) if n.restartable(ctx) => {
            n.restart(ctx)?;
            TREE_RESTARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(n)
        }
        _ => nodes::open(plan, ctx),
    }
}

thread_local! {
    /// The notice lists of the statement contexts alive on this thread, outermost first; the
    /// ones after the last alive are free (only this list holds them), taken again by the next
    /// contexts: no list allocated and freed per statement.
    static LIVE_NOTICES: RefCell<Vec<Rc<RefCell<Vec<Error>>>>> = const { RefCell::new(Vec::new()) };
    /// Where notices go out before the statement ends (a server connection's socket).
    static NOTICE_SINK: RefCell<Option<Box<dyn FnMut(&[Error])>>> = const { RefCell::new(None) };
}

/// A context's notice list, registered so a lock wait can send it.
fn live_notices() -> Rc<RefCell<Vec<Error>>> {
    LIVE_NOTICES.with(|l| {
        let mut l = l.borrow_mut();
        let next = l.iter().rposition(|n| Rc::strong_count(n) > 1).map_or(0, |i| i + 1);
        match l.get(next) {
            // (What a context that ended in an error left unread goes with it, as when its
            // list was dropped.)
            Some(n) => {
                n.borrow_mut().clear();
                n.clone()
            }
            None => {
                let n = Rc::new(RefCell::new(Vec::new()));
                l.push(n.clone());
                n
            }
        }
    })
}

/// Send the notices raised so far, as Postgres has by the time a statement waits (it
/// flushes every notice to the client): what a session blocked on a lock said is seen while
/// it waits.
pub fn flush_live_notices() {
    if !has_notice_sink() {
        return;
    }
    let pending: Vec<Error> = LIVE_NOTICES.with(|l| {
        l.borrow()
            .iter()
            .filter(|n| Rc::strong_count(n) > 1)
            .flat_map(|n| n.try_borrow_mut().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default())
            .collect()
    });
    if pending.is_empty() {
        return;
    }
    NOTICE_SINK.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(f) = s.as_mut()
        {
            f(&pending);
        }
    });
}

/// Why this thread's session is over although a statement of it runs: it was terminated, or its client is gone.
pub struct ClientEnd {
    /// FATAL: no handler catches it.
    pub error: Error,
    /// Something raised or made by the open transaction couldn't be sent for it: the transaction doesn't commit.
    pub unsent: bool,
}

thread_local! {
    /// `ClientEnd` of the connection this thread serves, as of now.
    static CLIENT_END: RefCell<Option<Box<dyn Fn() -> Option<ClientEnd>>>> = const { RefCell::new(None) };
}

/// Install (or remove, for a session's own work as it ends) what says whether this thread's client is gone.
pub fn set_client_end(f: Option<Box<dyn Fn() -> Option<ClientEnd>>>) {
    CLIENT_END.with(|c| *c.borrow_mut() = f);
}

/// Whether this thread serves a connection.
pub(crate) fn serves_client() -> bool {
    CLIENT_END.with(|c| c.borrow().is_some())
}

/// Whether this thread's session is over (None: it isn't, or the thread serves no connection).
pub fn client_end() -> Option<ClientEnd> {
    CLIENT_END.with(|c| c.borrow().as_ref().and_then(|f| f()))
}

/// Run `f`, the server's own work, which the client's end neither ends nor keeps from committing.
pub fn without_client<T>(f: impl FnOnce() -> T) -> T {
    struct Back(Option<Box<dyn Fn() -> Option<ClientEnd>>>);
    impl Drop for Back {
        fn drop(&mut self) {
            set_client_end(self.0.take());
        }
    }
    let _back = Back(CLIENT_END.with(|c| c.borrow_mut().take()));
    f()
}

/// Install (or remove) this thread's notice sink.
pub fn set_notice_sink(sink: Option<Box<dyn FnMut(&[Error])>>) {
    NOTICE_SINK.with(|s| *s.borrow_mut() = sink);
}

thread_local! {
    /// A statement is running whose notices go out as they are raised (`streaming_notices`).
    static STREAMING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` (a server connection's statement) with each notice it raises sent to the client
/// at once, through the notice sink, as Postgres sends and flushes every one
/// (send_message_to_frontend). Outside it notices are collected and go out after the
/// statement (an embedder's session, a protocol message that isn't a statement).
pub fn streaming_notices<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            STREAMING.with(|s| s.set(self.0));
        }
    }
    let _back = Back(STREAMING.with(|s| s.replace(true)));
    f()
}

/// Run `f` with its notices collected, not sent as they are raised (inside
/// `streaming_notices` too): work whose notices the caller may drop, a plan made a second
/// time to check one (`session::litplan`).
pub fn collected_notices<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            STREAMING.with(|s| s.set(self.0));
        }
    }
    let _back = Back(STREAMING.with(|s| s.replace(false)));
    f()
}

/// Whether notices go to the client as they are raised now.
pub fn notices_stream() -> bool {
    STREAMING.with(|s| s.get()) && has_notice_sink()
}

/// Send a notice to the client now, when notices stream (false: collect it).
pub fn send_notice_now(e: &Error) -> bool {
    if !STREAMING.with(|s| s.get()) {
        return false;
    }
    NOTICE_SINK.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => match s.as_mut() {
            Some(f) => {
                f(std::slice::from_ref(e));
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

/// Whether notices can go out early on this thread.
pub fn has_notice_sink() -> bool {
    NOTICE_SINK.with(|s| s.try_borrow().is_ok_and(|s| s.is_some()))
}

/// What planning a statement only being prepared left for its execution
/// (`ExecCtx::defer_estimates`): a function called for an estimate, a column's end read.
#[derive(Clone, Copy, Default)]
pub struct EstWaits {
    pub call: bool,
    pub end: bool,
}

/// `ExecCtx::own_planning`.
pub(crate) struct OwnPlanning<'c> {
    of: (&'c RefCell<Option<Error>>, &'c RefCell<Option<Error>>),
    around: (Option<Error>, Option<Error>),
}

impl Drop for OwnPlanning<'_> {
    fn drop(&mut self) {
        let (est, fault) = std::mem::take(&mut self.around);
        self.of.0.replace(est);
        self.of.1.replace(fault);
    }
}

/// Estimates held back (`ExecCtx::hold_estimates`).
pub(crate) struct HeldEstimates<'a> {
    of: &'a std::cell::Cell<(bool, EstWaits)>,
    /// How it was before; None: they were held back already.
    was: Option<(bool, EstWaits)>,
}

impl Drop for HeldEstimates<'_> {
    fn drop(&mut self) {
        if let Some(was) = self.was {
            self.of.set(was);
        }
    }
}

/// The partitions a statement routed rows to, as they are under their locks, by `PartRouting::id`.
#[derive(Default)]
pub struct RoutesNow {
    /// The partitioned tables below the root that are locked, by oid (None: they are as they were bound).
    pub routers: HashMap<(u64, u32), Option<Rc<crate::sql::plan::PartRouter>>>,
    /// The leaves that had changed, by their place in the routing.
    pub leaves: HashMap<(u64, usize), Rc<crate::sql::plan::PartLeaf>>,
    /// Those that weren't there when the statement was bound: their places are after the planned ones'.
    pub found: HashMap<u64, Vec<Rc<crate::sql::plan::PartLeaf>>>,
}

/// statement_timeout is over.
pub(crate) fn timed_out(deadline: Option<Instant>) -> Result<()> {
    match deadline {
        Some(d) if Instant::now() > d => Err(Error::new(code::QUERY_CANCELED, "canceling statement due to statement timeout")),
        _ => Ok(()),
    }
}

/// Whether conditions are asked again for a row another session changed (`ExecCtx::in_recheck`), and where.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rechecking {
    No,
    /// In the conditions of the row's own query level, or an UPDATE's new values.
    Level,
    /// In a sub-plan of those.
    SubPlan,
}

/// Everything a statement's execution needs.
pub struct ExecCtx<'a> {
    pub txn: &'a RefCell<Txn>,
    pub sess: &'a SessionState,
    /// A catalog scan's opened version, only while its deferred rows are generated.
    catalog_snapshot: Option<Arc<Catalog>>,
    pub(crate) temp_cleanup: Rc<spill::TempCleanup>,
    fmt: FormatCtx,
    pub params: &'a [Value],
    pub search_path: crate::catalog::names::SearchPath,
    /// The role whose USAGE privileges `search_path` was filtered by.
    path_role: u32,
    outer: RefCell<Vec<Rc<Row>>>,
    /// The plan running now runs for one outer row after another (`kept`).
    reruns: std::cell::Cell<bool>,
    /// The rows of `outer` some of whose values are a row's further out (`kept::Passed`).
    passed: RefCell<Vec<(Rc<Row>, Rc<kept::Passed>)>>,
    case_vals: RefCell<Vec<Value>>,
    subq_cache: RefCell<HashMap<usize, Rc<Vec<Row>>>>,
    /// STABLE calls a scan's run-time keys ran as it bound them (`bind_call`), by subquery id:
    /// the value its conditions are checked with on each row until it binds again.
    bound_calls: RefCell<HashMap<usize, (Vec<Value>, Rc<Vec<Row>>)>>,
    /// A statement only being prepared (PostgreSQL analyzes it, plans nothing): the planner's
    /// calls for its estimates aren't run (`defer_estimates`), and whether one was asked for,
    /// or a column's end read.
    est_defer: std::cell::Cell<(bool, EstWaits)>,
    /// The first error a user function's call raised while the planner ran it for an
    /// estimate (`estimate_call`): the planning's error (`take_estimate_error`).
    est_error: RefCell<Option<Error>>,
    /// The first fault of the planner's own (`fail_estimate`): a plan it made is wrong, and nobody may run it. Apart from
    /// `est_error`, which says nothing of the plan: a function's error is the statement's only where 18.6 plans that part too.
    plan_fault: RefCell<Option<Error>>,
    /// The variables of the function that runs a command, for the command's query (`Binder::of_caller`). A context made for
    /// anything else hasn't them.
    pub caller_vars: Option<Rc<crate::sql::binder::CallerVars>>,
    /// The tree made for the plan this statement runs, for what its nodes ask of it
    /// (`explain::KeptLevel`).
    pub(crate) kept_level: RefCell<Option<crate::sql::explain::KeptLevel>>,
    /// Sub-selects' plans estimated so far (`explain::estimate_subquery`): the planner costs
    /// the filter they are in once per path of its relation. By address: a plan changed in
    /// place moves (`Arc::make_mut` under a `Weak`), and one's address isn't used again
    /// while its entry is here. Each with the settings' generation it was made under.
    pub(crate) subquery_estimates: RefCell<Vec<(std::sync::Weak<Plan>, u64, crate::sql::explain::SubqueryEstimate)>>,
    /// Initplans reading the enclosing queries' rows: the rows of each with the outer rows
    /// they were made for (`outer`'s, kept alive so they are told apart by address).
    enclosing_cache: RefCell<HashMap<usize, (Vec<Rc<Row>>, Rc<Vec<Row>>)>>,
    /// The generic plans that calls of SQL functions run by now, by where they are in memory (`kept_call`). A plan may be gone
    /// before the statement is, one made for a call of the function around it: its `Weak` keeps the place from being another's.
    kept_calls: RefCell<HashMap<usize, (std::sync::Weak<crate::sql::plan::Plan>, CallPlan)>>,
    /// Likewise the calls in conditions that no row changes (`FnShow::gates`).
    gate_cache: RefCell<Gates>,
    /// What correlated SubPlans keep between their runs in the statement (`Subplans`),
    /// made by the first one: a statement without one sets one pointer, not two maps.
    subplans: SubplansBox,
    /// What the statement's rechecks of rows changed meanwhile keep between them (`in_recheck`).
    rechecks: RefCell<Option<Box<Run>>>,
    rechecking: Cell<Rechecking>,
    /// In a recheck: of conditions whose sub-selects are no joins (`in_recheck_apart`).
    none_joined: Cell<bool>,
    /// A data-modifying WITH's statement runs (`in_with`).
    in_with: Cell<bool>,
    /// The ANY / ALL sub-selects read a row at a time (`rows_in_turn`), by id; None for one that isn't.
    in_turn: RefCell<HashMap<usize, Option<Rc<RefCell<InTurn>>>>>,
    pub ctes: RefCell<HashMap<usize, Rc<RefCell<nodes::CteState>>>>,
    /// The plans of the running WITHs' CTEs by id, with what the planner makes of a CTE Scan
    /// of each, for the estimates a run makes (`explain::cte_estimate`).
    pub cte_plans: RefCell<HashMap<usize, Rc<crate::sql::explain::CtePlan>>>,
    /// The orders readers count on, by plan node (`widths::expect`): checked builds.
    pub expected: RefCell<HashMap<usize, (Arc<Plan>, widths::Order)>>,
    /// Checked builds: the plans whose values of the row outside were checked (by address).
    pub named: RefCell<HashMap<usize, ()>>,
    pub work: RefCell<HashMap<usize, Rc<Vec<Row>>>>,
    /// Shared with child contexts: a COMMIT inside a procedure starts a new transaction time.
    txn_time: Rc<Cell<i64>>,
    stmt_time: i64,
    /// Rows processed by the statement (the command tag's count).
    pub processed: Cell<u64>,
    pub deadline: Option<Instant>,
    /// Notices raised and not yet sent (shared with `LIVE_NOTICES`, which a lock wait
    /// sends them from).
    pub notices: Rc<RefCell<Vec<Error>>>,
    ticks: Cell<u32>,
    /// Ephemeral named relations: a trigger's transition tables.
    pub enrs: RefCell<Vec<Rc<Enr>>>,
    /// EXPLAIN ANALYZE: per-node counters (nested statements aren't instrumented).
    pub instr: RefCell<Option<Rc<Instr>>>,
    /// Gather parts' startup work and worker-only lock ownership for this execution.
    pub worker_parts: RefCell<Vec<parallel_part::Part>>,
    /// Whether its scans may start threads (`parallel_part::helpers`).
    pub help: Cell<parallel_part::Help>,
    /// The Parallel Hash Joins of the Gather parts (`parallel_part::prepare`).
    pub parallel_hashes: RefCell<Vec<crate::sql::explain::ParallelHash>>,
    /// The Gather parts' Merge Joins run as their Parallel Hash Joins (`parallel_part`).
    pub merge_hashes: RefCell<Vec<usize>>,
    /// EXPLAIN ANALYZE of a utility statement (CREATE TABLE AS): the plan it ran, with its
    /// hidden range-table count.
    pub explained: RefCell<Option<(Arc<Plan>, usize)>>,
    /// Keys of rows an UPDATE moved to another partition: the statement doesn't see them
    /// again when it scans that partition.
    pub moved: RefCell<std::collections::HashSet<Vec<u8>>>,
    /// The CHECKs of the tables written, by table, and the domains of their columns, that this execution bound itself
    /// (`binder::dml::checks_now`, `domain_now`).
    pub(crate) checks_now: RefCell<HashMap<u32, Rc<crate::sql::binder::ChecksNow>>>,
    /// The tables whose CHECKs a bulk insert has found to be as its plan has them (`InsertNode::start`).
    pub(crate) checks_planned: RefCell<std::collections::HashSet<u32>>,
    #[allow(clippy::type_complexity)]
    pub(crate) domains_now: RefCell<HashMap<(u32, usize), Option<Arc<crate::sql::expr::DomainCoerce>>>>,
    /// Set while an inheritance DML Append opens a member: its AFTER triggers wait for the
    /// Append to end them.
    pub defer_after: Cell<bool>,
    /// Set while a DML Append opens a member whose parent keeps transition tables.
    pub capture: Cell<bool>,
    /// The statement's queue of AFTER trigger events (`trigger::fire_after`), and whether it
    /// is being run.
    pub after_queue: RefCell<std::collections::VecDeque<trigger::Pending>>,
    pub after_running: Cell<bool>,
    /// (table, event)s whose BEFORE STATEMENT triggers fired in this statement: referential
    /// actions on the table don't fire them again.
    /// (A statement touches a table or two: a short list, no hashing or allocation.)
    pub stmt_fired: RefCell<smallvec::SmallVec<[(u32, u16); 4]>>,
    /// The statement's transition table data (AfterTriggersTableData), shared by its
    /// commands and their referential actions until a trigger reads one.
    pub trans_data: RefCell<Vec<Rc<trigger::TransData>>>,
    /// The running statement's snapshot (`statement`), or a cursor's (as of its OPEN): its
    /// table scans read through it. None: no statement runs in this context, reads see the
    /// latest (utility commands, which see each step's writes as after a
    /// CommandCounterIncrement). Not passed to child contexts.
    snap: RefCell<Option<Rc<crate::txn::Snap>>>,
    /// Inside a non-volatile function: the snapshot of the query calling it, which the
    /// function's statements use instead of their own (passed to child contexts).
    stable_snap: RefCell<Option<Rc<crate::txn::Snap>>>,
    /// Set while a LIMIT opens its input: the bound a sort right below it gets.
    pub sort_bound: Cell<Option<usize>>,
    /// Set while a LIMIT (or an EXISTS's or a scalar subquery's read) opens its input: the
    /// scan right below it (through projections), by its plan's address, and the rows it is
    /// read for: its choice of workers counts that fraction of its rows (`ScanNode::reads_little`).
    pub scan_bound: Cell<Option<(usize, usize)>>,
    /// Set right before opening a plan node (`nodes::open_need`), taken as it opens: the
    /// columns of its rows anything above reads (None: all). A scan leaves the others
    /// undecoded (NULL).
    pub need: Cell<Option<Rc<[bool]>>>,
    /// `need` under EXPLAIN ANALYZE (which reads whole rows): what a Sort counts its
    /// tuples by all the same (`extsort`), set and taken as `need` is.
    pub logical_need: Cell<Option<Rc<[bool]>>>,
    /// Set right before opening a Sort the executor puts under a window, taken as it opens:
    /// the tuple PostgreSQL's Sort holds there (`window::sort_tuple`), which it counts its
    /// tuples by (`extsort::ExtSort::layout`).
    pub sort_target: Cell<Option<Rc<[crate::sql::expr::Expr]>>>,
    /// Planner estimates the executor sizes hash tables by, per plan node.
    pub estimates: RefCell<HashMap<usize, f64>>,
    /// The planner's view of aggregation and grouping nodes (`pghash::agg_estimate`).
    pub agg_estimates: RefCell<HashMap<usize, Rc<pghash::AggEstimate>>>,
    /// Correlated EXISTS subqueries run as hashed lookups (by subquery id; None: not
    /// convertible).
    exists_hash: RefCell<HashMap<usize, Option<Rc<ExistsHash>>>>,
    /// Uncorrelated `= ANY (subquery)`s run as set lookups (by subquery id; None: not).
    any_hash: RefCell<HashMap<usize, Option<Rc<AnyHash>>>>,
    /// Correlated scalar subqueries over a sequentially scanned table, run as hashed
    /// lookups of its rows by the correlated columns.
    scalar_hash: RefCell<HashMap<usize, Option<Rc<ScalarHash>>>>,
    /// Columns of system views (by oid) the statements checked in this context read
    /// (their permission checks note them): a view column Postgres computes with a function
    /// that can fail (pg_relation_is_updatable) fails only when read.
    pub sys_cols: RefCell<HashMap<u32, std::collections::BTreeSet<i16>>>,
    /// The built-ins not everybody may run (`FuncDef::closed`) that the statement's start allowed: they aren't
    /// asked for again as they run, whoever is the current user by then (a cursor's: until it is closed).
    pub closed_asked: RefCell<Vec<u32>>,
    /// Inheritance children the statement planned that were dropped while it waited for
    /// their locks (find_inheritance_children leaves them out): scanned as empty.
    pub gone_rels: RefCell<std::collections::HashSet<u32>>,
    /// Plans that scan other sessions' temporary tables, opened as copies.
    pub others: RefCell<Vec<others::Copied>>,
    /// The partitions rows were routed to that had changed by the time they were locked (`dml::route_row`).
    /// (None: none had, as in most statements.)
    pub routes_now: RefCell<Option<Box<RoutesNow>>>,
    /// A routing (`PartRouting::id`) and which of its first 64 leaves the statement has locked and looked at.
    pub leaves_held: Cell<(u64, u64)>,
    /// EvalPlanQual: while a LockRows rechecks a row a concurrent update changed, the test
    /// row each of its level's scans returns instead of reading its table (by the scan's
    /// address; None: no row).
    pub epq: RefCell<Option<Rc<EpqRows>>>,
    /// Catalogs a statement scans again and again (`nodes::sys_rescan`): each one's rows,
    /// generated once, by catalog oid.
    pub sys_rescans: RefCell<HashMap<u32, Rc<nodes::SysRescan>>>,
    /// How many times the statement generated one relation's rows of a catalog for a rescan
    /// (`nodes::sys_rescan`), by catalog oid: past a few, the whole catalog is generated.
    pub sys_rel_scans: RefCell<HashMap<u32, u32>>,
    /// FROM subqueries whose join trees hold semi / anti joins, as their levels had them
    /// before planning (`paths::BoundTree`): the query above pulls such a subquery up from
    /// that (pull_up_subqueries comes before any planning), not from the planned tree,
    /// whose semi joins may be unique-ified already.
    pub bound_trees: RefCell<Vec<crate::sql::paths::BoundTree>>,
}

/// The path the current role looks names up through, and that role: `raw` less the schemas it may not use.
pub(crate) fn usable_path(
    catalog: &Catalog,
    sess: &SessionState,
    raw: &crate::catalog::names::RawPath,
) -> (crate::catalog::names::SearchPath, u32) {
    use crate::catalog::names::SearchPath;
    let me = sess.current_role(catalog);
    if catalog.is_superuser(me) {
        return (SearchPath::of_role(raw, catalog, me, me), me);
    }
    let db_owner = sess.db_owner(catalog);
    // (Worked out once per catalog version, role and path: every statement filters it.)
    if let Some((v, r, o, from, to)) = &*sess.usable_path_memo.borrow()
        && (*v, *r, *o) == (catalog.version, me, db_owner)
        && Arc::ptr_eq(from, raw)
    {
        return (to.clone(), me);
    }
    let path = SearchPath::of_role(raw, catalog, me, db_owner);
    *sess.usable_path_memo.borrow_mut() = Some((catalog.version, me, db_owner, raw.clone(), path.clone()));
    (path, me)
}

/// EvalPlanQual's test rows (`ExecCtx::epq`): per scan, its row's key and stored data.
pub type EpqRows = HashMap<usize, Option<(Vec<u8>, bytes::Bytes)>>;

/// A correlated scalar subquery's rows by the values of the columns its parameters
/// equal (read once instead of a scan per outer row).
pub struct ScalarHash {
    params: Vec<usize>,
    rows: HashMap<Vec<Value>, Vec<Row>>,
}

/// A correlated EXISTS as a hash table of its correlated columns' values
/// (convert_EXISTS_to_ANY): the subquery's parameters each key column compares with.
pub struct ExistsHash {
    params: Vec<usize>,
    keys: std::collections::HashSet<Vec<Value>>,
}

/// The rows of an ANY / ALL sub-select, read as far as they were asked for (a Materialize over it).
struct InTurn {
    node: Option<BoxNode>,
    rows: Vec<Rc<Row>>,
}

/// An uncorrelated `x = ANY (subquery)` of a type whose `=` is equality of the values, as
/// a hashed SubPlan runs it (ExecHashSubPlan): the subquery's values in a set, whether one
/// of them is NULL, and whether there are none.
pub struct AnyHash {
    set: std::collections::HashSet<Value>,
    null: bool,
    empty: bool,
}

/// EXPLAIN ANALYZE's counters for one plan node.
#[derive(Clone, Copy, Debug, Default)]
pub struct NodeStats {
    pub loops: u64,
    pub rows: u64,
    /// Rows a scan read but its filter rejected.
    pub removed: u64,
    /// Index descents of an index scan.
    pub searches: u64,
    /// Heap fetches of an index-only scan.
    pub fetches: u64,
    /// Heap pages a bitmap heap scan read.
    pub pages: u64,
    /// A Memoize's cache hits and misses, and the bytes its cache holds.
    pub cache_hits: u64,
    pub cache_misses: u64,
    /// (Its peak.)
    pub cache_bytes: u64,
    pub cache_evictions: u64,
    /// Seconds until the first row, and in total, summed over loops.
    pub startup: f64,
    pub total: f64,
    /// A hash join's inner side: the most rows sharing one key (what no batching splits).
    pub hash_max_group: u64,
    /// And the rows it hashed, with each column's bytes over them (the first 32 columns'):
    /// what the values the table keeps take, which decides a batch's size.
    pub hash_rows: u64,
    pub hash_col_bytes: [u64; 32],
    /// A MERGE's source (counted under its key): rows inserted, updated and deleted.
    pub merged: [u64; 3],
    /// An Incremental Sort's sorts.
    pub incr: pgsort::IncrStats,
    /// A Sort's tuplesort_get_stats (its last loop's): the method and its space in kB.
    pub sort: Option<(extsort::SortMethod, u64)>,
    /// A HashAggregate's batches, peak memory and disk use in kB (`hashspill`).
    pub hashagg: Option<(u64, u64, u64)>,
    /// A serial hash join's Hash (`hashjoin`): the most of each over its loops.
    pub hashjoin: Option<HashStats>,
    /// A Materialize's tuplestore (`workmem::StoreMem`): on disk, and its maximum bytes.
    pub material: Option<(bool, u64)>,
    /// A WindowAgg's tuplestore (`workmem::WinStore`), by window from the bottom (the
    /// WindowAggs over one input share its key): on disk, and its maximum bytes.
    pub winstore: [Option<(bool, u64)>; 4],
}

/// A Hash node's HashInstrumentation.
#[derive(Clone, Copy, Debug, Default)]
pub struct HashStats {
    pub nbuckets: u32,
    pub nbuckets_original: u32,
    pub nbatch: u32,
    pub nbatch_original: u32,
    pub space_peak: u64,
    /// The tuples hashed (partialTuples: the Hash node's rows).
    pub tuples: u64,
}

impl HashStats {
    /// ExecHashAccumInstrumentation.
    pub fn accum(a: Option<HashStats>, b: HashStats) -> HashStats {
        let a = a.unwrap_or_default();
        HashStats {
            nbuckets: a.nbuckets.max(b.nbuckets),
            nbuckets_original: a.nbuckets_original.max(b.nbuckets_original),
            nbatch: a.nbatch.max(b.nbatch),
            nbatch_original: a.nbatch_original.max(b.nbatch_original),
            space_peak: a.space_peak.max(b.space_peak),
            tuples: a.tuples.max(b.tuples),
        }
    }
}

/// The counters a CTE's tuplestore is counted under (its CTE Scans' "Storage": a scan's own
/// counters may be its Filter's): no plan node's address.
pub fn cte_key(id: usize) -> usize {
    usize::MAX - id
}

/// Counters per plan node, keyed by the node's address (`Arc::as_ptr`; a scan's filter by its
/// `ScanPlan`).
#[derive(Debug, Default)]
pub struct Instr {
    pub nodes: RefCell<HashMap<usize, NodeStats>>,
    /// A hash join's inner tuples as its Hash hashed them, (hash value, t_len), a list a
    /// build, keyed by the Hash's node (a Parallel Hash's Memory Usage in EXPLAIN:
    /// `hashjoin::parallel_memory_kb`).
    pub hash_tuples: RefCell<HashMap<usize, Vec<Arc<[(u32, u32)]>>>>,
    /// Nodes run in place of the plan's own, which they count as (`rowmarks::with_copies`).
    pub made_of: RefCell<HashMap<usize, usize>>,
}

impl Instr {
    pub fn get(&self, key: usize) -> Option<NodeStats> {
        self.nodes.borrow().get(&key).copied()
    }

    /// The plan's node that `key` runs for.
    pub(crate) fn own(&self, key: usize) -> usize {
        self.made_of.borrow().get(&key).copied().unwrap_or(key)
    }

    pub(crate) fn update(&self, key: usize, f: impl FnOnce(&mut NodeStats)) {
        let key = self.own(key);
        f(self.nodes.borrow_mut().entry(key).or_default())
    }

    /// Counts contributed by one collected inner run, including nested cached runs.
    pub(crate) fn rescan_delta(&self, before: &HashMap<usize, NodeStats>) -> Vec<(usize, NodeStats)> {
        let nodes = self.nodes.borrow();
        before.iter().filter_map(|(&key, old)| {
            let now = nodes.get(&key).copied().unwrap_or_default();
            let delta = NodeStats {
                loops: now.loops.saturating_sub(old.loops),
                rows: now.rows.saturating_sub(old.rows),
                removed: now.removed.saturating_sub(old.removed),
                searches: now.searches.saturating_sub(old.searches),
                fetches: now.fetches.saturating_sub(old.fetches),
                pages: now.pages.saturating_sub(old.pages),
                ..Default::default()
            };
            (delta.loops != 0 || delta.rows != 0 || delta.removed != 0 || delta.searches != 0 || delta.fetches != 0 || delta.pages != 0)
                .then_some((key, delta))
        }).collect()
    }

    pub(crate) fn repeat_rescan(&self, deltas: &[(usize, NodeStats)]) {
        for &(key, d) in deltas {
            self.update(key, |s| {
                s.loops = s.loops.saturating_add(d.loops);
                s.rows = s.rows.saturating_add(d.rows);
                s.removed = s.removed.saturating_add(d.removed);
                s.searches = s.searches.saturating_add(d.searches);
                s.fetches = s.fetches.saturating_add(d.fetches);
                s.pages = s.pages.saturating_add(d.pages);
            });
        }
    }
}

/// A node under EXPLAIN ANALYZE: counts its loops and rows and times its `next` calls.
pub struct InstrNode {
    inner: BoxNode,
    key: usize,
    instr: Rc<Instr>,
    /// This loop: rows so far and seconds spent.
    rows: u64,
    spent: f64,
    /// Whether this loop has called it: a loop is counted at the node's first call in it, as
    /// PostgreSQL's InstrStartNode / InstrEndLoop count one only for a node called, so a node
    /// opened and never read (a hash join's outer side over an empty inner side, a Limit 0's
    /// input, an InitPlan never needed) shows "never executed". (Every rescan here opens the
    /// node again: `Node::rescan` isn't forwarded, so a wrap is a loop's start.)
    called: bool,
}

impl InstrNode {
    pub fn wrap(inner: BoxNode, key: usize, instr: Rc<Instr>) -> BoxNode {
        Box::new(InstrNode {
            inner,
            key,
            instr,
            rows: 0,
            spent: 0.0,
            called: false,
        })
    }
}

impl Node for InstrNode {
    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        self.inner.end(ctx, stmt)
    }

    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        self.inner.dml_table()
    }

    fn captures(&self) -> bool {
        self.inner.captures()
    }

    fn take_captured(&mut self) -> Vec<trigger::AfterRow> {
        self.inner.take_captured()
    }

    fn add_captured(&mut self, rows: Vec<trigger::AfterRow>) {
        self.inner.add_captured(rows)
    }

    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.key_order()
    }

    fn equal_cols(&self) -> Vec<(usize, usize)> {
        self.inner.equal_cols()
    }

    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.output_order(ctx)
    }

    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let start = Instant::now();
        let r = self.inner.next(ctx)?;
        let t = start.elapsed().as_secs_f64();
        self.spent += t;
        let first = self.rows == 0 && r.is_some();
        if r.is_some() {
            self.rows += 1;
        }
        let (spent, has) = (self.spent, r.is_some());
        let loop_start = !std::mem::replace(&mut self.called, true);
        self.instr.update(self.key, |s| {
            s.loops += loop_start as u64;
            s.total += t;
            if first {
                s.startup += spent;
            }
            s.rows += has as u64;
        });
        Ok(r)
    }
}

/// What a plan running in a context keeps there between rows, for a cursor's query run a
/// few rows at a time: CTE and work tables, cached subquery results, ephemeral relations.
#[derive(Default)]
pub struct Kept {
    run: Run,
    enrs: Vec<Rc<Enr>>,
    pub closed_asked: Vec<u32>,
}

/// `ExecCtx::gate_cache`.
pub type Gates = HashMap<usize, (Vec<Rc<Row>>, Rc<Vec<Row>>)>;

/// What one run of a query keeps in its context, by what its plan names it: the answers of its sub-selects, the sets
/// made of them, its WITH queries, the calls its scans bound, the rows it moved. A SQL function's statement runs in
/// the context of the one that calls it, but is a run of its own, each call another (fmgr_sql's, ExecutorStart to
/// ExecutorEnd): it has these to itself (`ExecCtx::in_run`).
#[derive(Default)]
pub struct Run {
    subq_cache: HashMap<usize, Rc<Vec<Row>>>,
    bound_calls: HashMap<usize, (Vec<Value>, Rc<Vec<Row>>)>,
    enclosing_cache: HashMap<usize, (Vec<Rc<Row>>, Rc<Vec<Row>>)>,
    gate_cache: Gates,
    subplans: SubplansBox,
    rechecks: Option<Box<Run>>,
    /// Rows of ANY / ALL sub-selects without parameters the rechecks ran (in `ExecCtx::rechecks` only).
    asked_again: HashMap<usize, Rc<Vec<Row>>>,
    /// The recheck (`begun`) that first made each of those (there too).
    made_at: HashMap<usize, u32>,
    /// The rechecks begun, of one row each (there too).
    begun: u32,
    ctes: HashMap<usize, Rc<RefCell<nodes::CteState>>>,
    cte_plans: HashMap<usize, Rc<crate::sql::explain::CtePlan>>,
    work: HashMap<usize, Rc<Vec<Row>>>,
    exists_hash: HashMap<usize, Option<Rc<ExistsHash>>>,
    in_turn: HashMap<usize, Option<Rc<RefCell<InTurn>>>>,
    any_hash: HashMap<usize, Option<Rc<AnyHash>>>,
    scalar_hash: HashMap<usize, Option<Rc<ScalarHash>>>,
    moved: std::collections::HashSet<Vec<u8>>,
    sys_rescans: HashMap<u32, Rc<nodes::SysRescan>>,
    sys_rel_scans: HashMap<u32, u32>,
}

/// What correlated SubPlans keep between their runs in a statement (`ExecCtx::subplans`).
#[derive(Default)]
struct Subplans {
    /// Executor trees, by subquery id, kept from one run to the next and rescanned
    /// (ExecReScan) for the next outer row: the plan and the snapshot each was opened for
    /// (another plan at the id's address, or another snapshot, opens its own).
    trees: HashMap<usize, KeptSubplan>,
    /// Scalar and EXISTS SubPlans' rows by their parameters' values, for the plan and
    /// snapshot each was made for (`memo_rows`).
    memo: HashMap<usize, SubplanMemo>,
    /// What plans run again for another outer row keep of their runs, by the plan's address.
    kept: HashMap<usize, kept::Kept>,
    /// Where each one's parameters come from (`kept::passed`), by subquery id.
    passed: HashMap<usize, Option<Rc<kept::Passed>>>,
}

/// `ExecCtx::subplans`: its drop is one test of the pointer, inlined, the box's own out of
/// line (an `Option<Box<_>>` field's drop glue is a call every statement makes).
#[derive(Default)]
struct SubplansBox(RefCell<Option<std::mem::ManuallyDrop<Box<Subplans>>>>);

impl Drop for SubplansBox {
    #[inline]
    fn drop(&mut self) {
        #[cold]
        #[inline(never)]
        fn drop_subplans(b: std::mem::ManuallyDrop<Box<Subplans>>) {
            drop(std::mem::ManuallyDrop::into_inner(b));
        }
        if let Some(b) = self.0.get_mut().take() {
            drop_subplans(b);
        }
    }
}

/// A correlated SubPlan's rows by its parameters' values (`ExecCtx::memo_rows`): None when
/// its plan can't be remembered so.
struct SubplanMemo {
    plan: Arc<Plan>,
    snap: Rc<crate::txn::Snap>,
    rows: Option<HashMap<Vec<Value>, Rc<Vec<Row>>>>,
    /// Its lookups and how many found their values.
    asked: u32,
    found: u32,
}

/// The most parameter values a SubPlan's memo keeps (each with the one or two rows a scalar
/// or EXISTS sub-select reads).
const SUBPLAN_MEMO_KEYS: usize = 1 << 14;
/// A memo that found fewer than one in `SUBPLAN_MEMO_RARE` of its first `SUBPLAN_MEMO_TRY`
/// lookups is dropped: the parameters seldom repeat (TPC-H q20's part and supplier), and
/// keeping each run's rows costs more than it saves.
const SUBPLAN_MEMO_TRY: u32 = 1024;
const SUBPLAN_MEMO_RARE: u32 = 8;

/// Whether a SubPlan's plan reads the same rows for the same parameter values all through a
/// statement under one snapshot, and does nothing else a client could tell from running it
/// once: only these nodes (no row locks, sampling, catalog, foreign or function scans, CTEs
/// or writes), built-in aggregates, and expressions of built-in, non-volatile functions and
/// operators (no sub-select, domain check, user function: one could raise a NOTICE each run).
fn memo_safe(p: &Plan) -> bool {
    use crate::sql::plan::Access;
    let mut es: Vec<&Expr> = Vec::new();
    match p {
        Plan::One | Plan::Empty { .. } | Plan::Values { .. } | Plan::Barrier { .. } | Plan::Filter { .. }
        | Plan::Project { .. } | Plan::Sort { .. } | Plan::Limit { .. } | Plan::Join { .. } | Plan::Append { .. }
        | Plan::SetOp { .. } => {}
        Plan::Agg { aggs, .. } => {
            if aggs.iter().any(|a| a.user.is_some() || !a.order_by.is_empty() || !a.direct.is_empty()) {
                return false;
            }
        }
        Plan::Scan(sc) => {
            if sc.sample.is_some() || sc.mark.is_some() || sc.current_of.is_some() || sc.sys || sc.fdw.is_some() {
                return false;
            }
            if let Some((_, b)) = &sc.index {
                es.extend(b.eq.iter().chain(&b.any));
                es.extend(b.lower.iter().chain(&b.upper).map(|x| &x.0));
            }
            if let Access::Index { quals, .. } = &sc.access {
                es.extend(quals.iter().map(|q| &q.expr));
            }
            es.extend(&sc.phv_quals);
            es.extend(sc.excl.iter().flat_map(|e| e.iter()));
        }
        _ => return false,
    }
    crate::sql::explain::node_exprs(p, &mut es);
    es.iter().all(|e| memo_expr(e)) && crate::sql::explain::plan_children(p).into_iter().all(|c| memo_safe(c))
}

/// `memo_safe`'s expressions.
fn memo_expr(e: &Expr) -> bool {
    // (Built-in functions have oids below FirstNormalObjectId.)
    let builtin = |d: &crate::sql::func::FuncDef| d.oid < 16384 && d.volatility != 'v';
    let plain = |t: &DataType| {
        matches!(
            t,
            DataType::Bool | DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Oid | DataType::Numeric(_)
                | DataType::Float4 | DataType::Float8 | DataType::Text | DataType::Varchar(_) | DataType::Date
        )
    };
    let mut ok = true;
    e.walk(&mut |x| match x {
        Expr::Const(..) | Expr::Col(..) | Expr::Outer(..) | Expr::Param(..) | Expr::And(_) | Expr::Or(_)
        | Expr::Not(_) | Expr::IsNull(..) | Expr::BoolTest(..) | Expr::Case { .. } | Expr::CaseTest(_)
        | Expr::Coalesce(..) | Expr::Agg(..) | Expr::Relabel(..) => {}
        Expr::Call(d, ..) | Expr::IsDistinct(.., d) | Expr::MinMax(.., d) | Expr::NullIf(_, _, d, _) => ok &= builtin(d),
        Expr::InList(_, items, _) => ok &= items.iter().all(|(_, d)| builtin(d)),
        Expr::Cast(_, from, to, _) => ok &= plain(from) && plain(to),
        _ => ok = false,
    });
    ok
}

/// A correlated SubPlan's tree between its runs (`Subplans::trees`).
struct KeptSubplan {
    plan: Arc<Plan>,
    snap: Rc<crate::txn::Snap>,
    node: BoxNode,
}

/// A named set of rows visible to queries like a table (REFERENCING OLD / NEW TABLE).
#[derive(Debug)]
pub struct Enr {
    pub name: String,
    pub cols: Vec<(String, crate::types::DataType)>,
    /// Their collations, where they aren't their types'.
    pub colls: Vec<Option<String>>,
    pub rows: Rc<Vec<Row>>,
}

/// Whether any part of what `p` runs, its CTEs and the sub-selects in its expressions with it, is
/// what's asked for: `node`, of each plan node; `value`, of each part of each expression and how
/// many rows deep it is read (a join that passes values in, and a sub-select with parameters, put
/// a row between). `written`: a scan's clauses as they were written too.
fn anywhere(
    p: &crate::sql::plan::Plan,
    depth: usize,
    written: bool,
    node: &dyn Fn(&crate::sql::plan::Plan) -> bool,
    value: &dyn Fn(&crate::sql::expr::Expr, usize) -> bool,
) -> bool {
    use crate::sql::nodeexprs::{Held, each_expr};
    use crate::sql::plan::Plan;
    if node(p) {
        return true;
    }
    let mut found = false;
    let held = if written && matches!(p, Plan::Scan(_)) { Held::All } else { Held::Run };
    each_expr(p, held, &mut |e| {
        if !found {
            e.walk(&mut |x| {
                found = found || value(x, depth);
                if let crate::sql::expr::Expr::Subquery(s) = x {
                    found = found || anywhere(&s.plan, depth + usize::from(!s.params.is_empty()), written, node, value);
                }
            });
        }
    });
    found
        || match p {
            Plan::Join { left, right, params, .. } => {
                anywhere(left, depth, written, node, value) || anywhere(right, depth + usize::from(!params.is_empty()), written, node, value)
            }
            _ => crate::sql::explain::plan_children(p).into_iter().any(|c| anywhere(c, depth, written, node, value)),
        }
}

/// Whether `p` (run `depth` rows deep) reads a value of a query level enclosing it
/// (`Expr::Outer` past its own levels).
pub(crate) fn reads_enclosing(p: &crate::sql::plan::Plan, depth: usize) -> bool {
    anywhere(p, depth, false, &|_| false, &|x, d| matches!(x, crate::sql::expr::Expr::Outer(l, ..) if *l > d))
}

/// `reads_enclosing` for the planner, which plans a scan again from its clauses as written.
pub(crate) fn written_reads_enclosing(p: &crate::sql::plan::Plan) -> bool {
    anywhere(p, 0, true, &|_| false, &|x, d| matches!(x, crate::sql::expr::Expr::Outer(l, ..) if *l > d))
}

/// Whether `p` reads a CTE of a WITH above it.
fn reads_cte(p: &crate::sql::plan::Plan) -> bool {
    use crate::sql::plan::Plan;
    let (read, own) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
    anywhere(
        p,
        0,
        false,
        &|p| {
            match p {
                Plan::CteScan { id, .. } => read.borrow_mut().push(*id),
                Plan::With { ctes, .. } => own.borrow_mut().extend(ctes.iter().map(|c| c.0)),
                _ => {}
            }
            false
        },
        &|_, _| false,
    );
    let own = own.into_inner();
    read.into_inner().iter().any(|id| !own.contains(id))
}

/// A statement starts: statement_timeout's deadline from now, before anything it does can wait (its snapshot: a SERIALIZABLE
/// READ ONLY DEFERRABLE transaction's wait for a safe one). It only counts when it is shorter than transaction_timeout
/// (enable_statement_timeout). A change while the statement runs is for the next one, unlike those of `Limits`.
pub fn arm_statement_timeout(t: &mut crate::txn::Txn, settings: &crate::session::settings::Settings) {
    let (st, tt) = (settings.statement_timeout(), settings.hot().transaction_timeout);
    t.deadline = (st > 0 && (tt <= 0 || st < tt)).then(|| Instant::now() + std::time::Duration::from_millis(st as u64));
    crate::txn::Ends::with(t);
}

impl<'a> ExecCtx<'a> {
    pub fn new(
        txn: &'a RefCell<Txn>,
        sess: &'a SessionState,
        params: &'a [Value],
        txn_time: i64,
        stmt_time: i64,
    ) -> ExecCtx<'a> {
        Self::with_search_path(txn, sess, params, txn_time, stmt_time, sess.shared_search_path())
    }

    /// `new`, given the session's search path (`SessionState::search_path`).
    pub fn with_search_path(
        txn: &'a RefCell<Txn>,
        sess: &'a SessionState,
        params: &'a [Value],
        txn_time: i64,
        stmt_time: i64,
        search_path: impl Into<crate::catalog::names::RawPath>,
    ) -> ExecCtx<'a> {
        let settings = sess.settings.borrow();
        let mut fmt = settings.format_ctx(crate::types::datetime::Clock::at(txn_time));
        drop(settings);
        let catalog = txn.borrow().catalog();
        let (search_path, path_role) = usable_path(&catalog, sess, &search_path.into());
        let settings = sess.settings.borrow();
        // statement_timeout's deadline: armed when it started (`arm_statement_timeout`, before
        // its snapshot: a safe-snapshot wait is ended by it too).
        let deadline = txn.try_borrow().ok().and_then(|t| t.deadline);
        crate::stack::set_max_depth_kb(match settings.max_stack_depth() {
            0 => 2048,
            kb => kb,
        });
        drop(settings);
        fmt.names = Some(Arc::new(CatalogNames::new(catalog, search_path.clone())));
        ExecCtx {
            txn,
            sess,
            catalog_snapshot: None,
            temp_cleanup: Rc::default(),
            fmt,
            params,
            search_path,
            path_role,
            outer: RefCell::new(Vec::new()),
            reruns: Default::default(),
            passed: RefCell::default(),
            case_vals: RefCell::new(Vec::new()),
            subq_cache: RefCell::new(HashMap::default()),
            bound_calls: RefCell::new(HashMap::default()),
            est_error: RefCell::new(None),
            plan_fault: RefCell::new(None),
            caller_vars: None,
            subquery_estimates: Default::default(),
            kept_level: Default::default(),
            est_defer: Default::default(),
            enclosing_cache: RefCell::new(HashMap::default()),
            kept_calls: RefCell::new(HashMap::default()),
            gate_cache: RefCell::default(),
            subplans: SubplansBox(RefCell::new(None)),
            rechecks: RefCell::new(None),
            rechecking: Cell::new(Rechecking::No),
            none_joined: Cell::new(false),
            in_with: Cell::new(false),
            in_turn: RefCell::default(),
            ctes: RefCell::new(HashMap::default()),
            cte_plans: RefCell::default(),
            expected: RefCell::default(),
            named: RefCell::default(),
            work: RefCell::new(HashMap::default()),
            txn_time: Rc::new(Cell::new(txn_time)),
            stmt_time,
            processed: Cell::new(0),
            deadline,
            notices: live_notices(),
            ticks: Cell::new(0),
            enrs: RefCell::new(Vec::new()),
            instr: RefCell::new(None),
            worker_parts: RefCell::new(Vec::new()),
            help: Cell::default(),
            parallel_hashes: RefCell::new(Vec::new()),
            merge_hashes: RefCell::new(Vec::new()),
            explained: RefCell::new(None),
            moved: RefCell::default(),
            checks_now: RefCell::default(),
            checks_planned: RefCell::default(),
            domains_now: RefCell::default(),
            defer_after: Cell::new(false),
            capture: Cell::new(false),
            after_queue: RefCell::default(),
            after_running: Cell::new(false),
            stmt_fired: RefCell::default(),
            trans_data: RefCell::default(),
            snap: RefCell::new(None),
            stable_snap: RefCell::new(None),
            sort_bound: Cell::new(None),
            scan_bound: Cell::new(None),
            need: Cell::new(None),
            logical_need: Cell::new(None),
            sort_target: Cell::new(None),
            estimates: RefCell::default(),
            agg_estimates: RefCell::default(),
            exists_hash: RefCell::default(),
            any_hash: RefCell::default(),
            scalar_hash: RefCell::default(),
            sys_cols: RefCell::default(),
            closed_asked: RefCell::default(),
            gone_rels: RefCell::default(),
            others: RefCell::default(),
            routes_now: RefCell::default(),
            leaves_held: Cell::default(),
            epq: RefCell::new(None),
            sys_rescans: RefCell::default(),
            sys_rel_scans: Default::default(),
            bound_trees: RefCell::default(),
        }
    }

    /// The search path a statement starting now resolves names through: the session's
    /// `search_path` setting as it is now (a function's SET clause, `SET` or `set_config`
    /// earlier in the routine), less the schemas the current role may not use. PL/pgSQL
    /// and SQL functions bind each statement under it, as plancache revalidates a cached
    /// plan whose search_path no longer matches (`SearchPathMatchesCurrentEnvironment`).
    pub fn session_path(&self) -> crate::catalog::names::SearchPath {
        self.session_path_role().0
    }

    /// `session_path`, and the role whose privileges it was filtered by.
    fn session_path_role(&self) -> (crate::catalog::names::SearchPath, u32) {
        usable_path(&self.catalog(), self.sess, &self.sess.shared_search_path())
    }

    /// Whether the session's settings or current role may have changed what
    /// `session_path` gives since this context's path was made (a statement starting now
    /// may resolve names otherwise; `path_stale` says whether it does).
    pub fn path_unsure(&self) -> bool {
        self.sess.settings.borrow().generation() != self.fmt.settings
            || self.current_user() != self.path_role
    }

    /// The session's search path (`session_path`) is no longer this context's: the
    /// settings changed since it was made (a SET, `set_config`, a function's SET clause), or
    /// the current role did (a SECURITY DEFINER function: schemas are filtered by USAGE).
    pub fn path_stale(&self) -> bool {
        self.path_unsure() && self.session_path() != self.search_path
    }

    /// This context's names (reg* input, constants) resolve through another catalog than
    /// the transaction's: DDL ran since it was made (an earlier statement of a routine).
    pub fn names_stale(&self) -> bool {
        self.fmt
            .names
            .as_ref()
            .and_then(|n| n.catalog_version())
            .is_some_and(|v| v != self.txn.borrow().catalog_version())
    }

    /// Another transaction's end was waited for: what the statement looks up by name from here on, it finds
    /// as that left it.
    #[cold]
    pub fn waited(&self) {
        self.follow_names(&self.catalog());
    }

    /// What is bound over `cat` in this context resolves names (reg* input, constants, enum labels)
    /// through it too, then and as it runs: they are the catalog's as others' DDL left it at the last
    /// lock, and as this transaction's own did.
    #[inline]
    pub fn follow_names(&self, cat: &Arc<Catalog>) {
        if let Some(n) = &self.fmt.names
            && n.catalog_version().is_some_and(|v| v != cat.version)
        {
            n.follow(cat);
        }
    }

    /// A child context (as `child`, with this one's parameters and snapshot) whose names and
    /// formatting follow the session as it is now (`session_path`, the settings' current
    /// values): what a routine's next statements run in once a statement changed them.
    pub fn resynced(&self) -> ExecCtx<'_> {
        let c = self.refreshed();
        *c.snap.borrow_mut() = self.snap.borrow().clone();
        c
    }

    pub fn fmt(&self) -> &FormatCtx {
        &self.fmt
    }

    /// `f`, a part of the run of a query that isn't this context's own but keeps `run` (see `Run`): the context has that
    /// while `f` runs, and its own again after it, however it ends. (`run` is made when there is something to keep:
    /// most calls of a function neither keep anything nor come from a statement that did.)
    pub fn in_run<T>(&self, run: &mut Option<Box<Run>>, f: impl FnOnce() -> T) -> T {
        struct Back<'c, 'a>(&'c ExecCtx<'a>, &'c mut Option<Box<Run>>, bool, Rechecking, bool, bool);
        impl Drop for Back<'_, '_> {
            fn drop(&mut self) {
                self.0.reruns.set(self.2);
                self.0.none_joined.set(self.5);
                self.0.rechecking.set(self.3);
                self.0.in_with.set(self.4);
                if self.1.is_some() || !self.0.keeps_nothing() {
                    self.0.swap_run(self.1.get_or_insert_default());
                }
            }
        }
        if run.is_some() || !self.keeps_nothing() {
            self.swap_run(run.get_or_insert_default());
        }
        let _back = Back(self, run, self.reruns.replace(false), self.rechecking.replace(Rechecking::No), self.in_with.replace(false), self.none_joined.replace(false));
        f()
    }

    /// `f`, which asks a row's conditions again after another session changed it (EvalPlanQual): its sub-plans are its own, with what
    /// they keep (EvalPlanQualStart makes them anew, in an execution state that is there for all rechecks of the statement). So a function
    /// in one runs again and sees what the other session did, once for all of them. (What PostgreSQL joins is asked as before: `epq::made_join`.)
    /// What an InitPlan gave is the statement's
    /// (`subq_cache`: the parent's es_param_exec_vals are copied), and so are a WITH's rows, but not those of one that reads the row: it is computed for
    /// the row as it is now. (18.6 goes by the rows it was last read with. For which row that was depends on the order its plan asks in, which ours isn't.)
    pub fn in_recheck<T>(&self, f: impl FnOnce() -> T) -> T {
        self.rechecks_state(Rechecking::Level, f)
    }

    /// `f`, a data-modifying WITH's statement: its rechecks are its own (each ModifyTable has an EPQState), and it is a sub-plan of the
    /// statement, so they make its InitPlans anew.
    pub(super) fn in_with<T>(&self, rechecks: &mut Option<Box<Run>>, f: impl FnOnce() -> T) -> T {
        struct Back<'c, 'a>(&'c ExecCtx<'a>, &'c mut Option<Box<Run>>, bool);
        impl Drop for Back<'_, '_> {
            fn drop(&mut self) {
                std::mem::swap(&mut *self.0.rechecks.borrow_mut(), self.1);
                self.0.in_with.set(self.2);
            }
        }
        std::mem::swap(&mut *self.rechecks.borrow_mut(), rechecks);
        let _back = Back(self, rechecks, self.in_with.replace(true));
        f()
    }

    /// `in_recheck` of a MERGE's condition whose sub-selects PostgreSQL leaves sub-plans, an EXISTS and an IN too: pull_up_sublinks makes no join of
    /// those in an outer join's condition that don't read its nullable side alone.
    pub(super) fn in_recheck_apart<T>(&self, f: impl FnOnce() -> T) -> T {
        struct Back<'c>(&'c Cell<bool>, bool);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        let _back = Back(&self.none_joined, self.none_joined.replace(true));
        self.in_recheck(f)
    }

    /// Rows `make` gives, kept under `key` as long as the statement runs, for a recheck's sub-plans apart as long as those last.
    pub(super) fn kept_rows(&self, key: usize, make: impl FnOnce() -> Result<Vec<Row>>) -> Result<Rc<Vec<Row>>> {
        let own = self.rechecking.get() == Rechecking::SubPlan;
        let kept = match own {
            true => self.rechecks.borrow().as_ref().and_then(|r| r.asked_again.get(&key).cloned()),
            false => self.subq_cache.borrow().get(&key).cloned(),
        };
        if let Some(r) = kept {
            return Ok(r);
        }
        let rows = Rc::new(make()?);
        match own {
            true => drop(self.rechecks.borrow_mut().get_or_insert_default().asked_again.insert(key, rows.clone())),
            false => drop(self.subq_cache.borrow_mut().insert(key, rows.clone())),
        }
        Ok(rows)
    }

    /// Whether what a plan opened now reads of a UNION ALL is read again whole (`epq::joined_state`): in the plan a recheck runs.
    pub(super) fn rechecks_level(&self) -> bool {
        self.rechecking.get() == Rechecking::Level
    }

    /// `f` as a sub-plan of the recheck.
    pub(super) fn as_recheck_subplan<T>(&self, f: impl FnOnce() -> T) -> T {
        self.rechecks_state(Rechecking::SubPlan, f)
    }

    /// Another row is to be asked again.
    pub fn begin_recheck(&self) {
        self.rechecks.borrow_mut().get_or_insert_default().begun += 1;
    }

    /// `f` in state `to`. In a sub-plan's, what sub-plans keep is the rechecks' own; `rechecks` holds the other one.
    fn rechecks_state<T>(&self, to: Rechecking, f: impl FnOnce() -> T) -> T {
        struct Back<'c, 'a> {
            ctx: &'c ExecCtx<'a>,
            was: Rechecking,
            swapped: bool,
        }
        impl Drop for Back<'_, '_> {
            fn drop(&mut self) {
                if self.swapped {
                    self.ctx.swap_rechecks();
                }
                self.ctx.rechecking.set(self.was);
            }
        }
        let was = self.rechecking.get();
        // (What is joined in a plan keeps the statement's rows: a sub-plan alone has a state of its own.)
        let swapped = (was == Rechecking::SubPlan) != (to == Rechecking::SubPlan);
        let _back = Back { ctx: self, was, swapped };
        if swapped {
            self.swap_rechecks();
        }
        self.rechecking.set(to);
        f()
    }

    fn swap_rechecks(&self) {
        let mut other = self.rechecks.borrow_mut().take().unwrap_or_default();
        self.swap_subplans(&mut other);
        *self.rechecks.borrow_mut() = Some(other);
    }

    pub(super) fn rechecks_now(&self) -> bool {
        self.rechecking.get() != Rechecking::No
    }

    /// `f`, which opens or reads a WITH: its rows are the statement's at a recheck too, in a sub-plan as well (ExecInitCteScan finds the
    /// scan that has them by the parameter EvalPlanQualStart copied).
    pub(super) fn as_statement<T>(&self, f: impl FnOnce() -> T) -> T {
        self.rechecks_state(Rechecking::No, f)
    }

    /// What sub-plans keep, for another run's.
    fn swap_subplans(&self, run: &mut Run) {
        std::mem::swap(&mut *self.bound_calls.borrow_mut(), &mut run.bound_calls);
        std::mem::swap(&mut *self.enclosing_cache.borrow_mut(), &mut run.enclosing_cache);
        std::mem::swap(&mut *self.subplans.0.borrow_mut(), run.subplans.0.get_mut());
        std::mem::swap(&mut *self.exists_hash.borrow_mut(), &mut run.exists_hash);
        std::mem::swap(&mut *self.in_turn.borrow_mut(), &mut run.in_turn);
        std::mem::swap(&mut *self.any_hash.borrow_mut(), &mut run.any_hash);
        std::mem::swap(&mut *self.scalar_hash.borrow_mut(), &mut run.scalar_hash);
    }

    /// Whether nothing of what a `Run` has is kept.
    fn keeps_nothing(&self) -> bool {
        self.subq_cache.borrow().is_empty()
            && self.bound_calls.borrow().is_empty()
            && self.enclosing_cache.borrow().is_empty()
            && self.gate_cache.borrow().is_empty()
            && self.subplans.0.borrow().is_none()
            && self.rechecks.borrow().is_none()
            && self.ctes.borrow().is_empty()
            && self.cte_plans.borrow().is_empty()
            && self.work.borrow().is_empty()
            && self.exists_hash.borrow().is_empty()
            && self.in_turn.borrow().is_empty()
            && self.any_hash.borrow().is_empty()
            && self.scalar_hash.borrow().is_empty()
            && self.moved.borrow().is_empty()
            && self.sys_rescans.borrow().is_empty()
            && self.sys_rel_scans.borrow().is_empty()
    }

    /// `f`, run with the answers `gates` of the conditions no row changes: a recursive term asks its own again in each
    /// round (a Result's One-Time Filter, at each rescan).
    pub fn with_gates<T>(&self, gates: &mut Gates, f: impl FnOnce() -> T) -> T {
        std::mem::swap(&mut *self.gate_cache.borrow_mut(), gates);
        let r = f();
        std::mem::swap(&mut *self.gate_cache.borrow_mut(), gates);
        r
    }

    fn swap_run(&self, run: &mut Run) {
        self.swap_subplans(run);
        std::mem::swap(&mut *self.rechecks.borrow_mut(), &mut run.rechecks);
        std::mem::swap(&mut *self.subq_cache.borrow_mut(), &mut run.subq_cache);
        std::mem::swap(&mut *self.gate_cache.borrow_mut(), &mut run.gate_cache);
        std::mem::swap(&mut *self.ctes.borrow_mut(), &mut run.ctes);
        std::mem::swap(&mut *self.cte_plans.borrow_mut(), &mut run.cte_plans);
        std::mem::swap(&mut *self.work.borrow_mut(), &mut run.work);
        std::mem::swap(&mut *self.moved.borrow_mut(), &mut run.moved);
        std::mem::swap(&mut *self.sys_rescans.borrow_mut(), &mut run.sys_rescans);
        std::mem::swap(&mut *self.sys_rel_scans.borrow_mut(), &mut run.sys_rel_scans);
    }

    /// Take what a running plan keeps in this context (see `Kept`).
    pub fn keep(&self) -> Kept {
        let mut run = Run::default();
        self.swap_run(&mut run);
        Kept { run, enrs: self.enrs.borrow().clone(), closed_asked: self.closed_asked.borrow().clone() }
    }

    /// Give a running plan back what it kept (see `Kept`).
    pub fn restore(&self, mut k: Kept) {
        self.swap_run(&mut k.run);
        *self.enrs.borrow_mut() = k.enrs;
        *self.closed_asked.borrow_mut() = k.closed_asked;
    }

    /// A context for running a nested statement (PL/pgSQL): same transaction, clock and
    /// deadline, but its own parameters, caches, row count and notices, and fresh names.
    pub fn child<'b>(&'b self, params: &'b [Value]) -> ExecCtx<'b> {
        let mut fmt = self.fmt.clone();
        fmt.names = Some(Arc::new(CatalogNames::new(
            self.catalog(),
            self.search_path.clone(),
        )));
        ExecCtx {
            txn: self.txn,
            sess: self.sess,
            catalog_snapshot: self.catalog_snapshot.clone(),
            temp_cleanup: self.temp_cleanup.clone(),
            fmt,
            params,
            search_path: self.search_path.clone(),
            path_role: self.path_role,
            outer: RefCell::new(Vec::new()),
            reruns: Default::default(),
            passed: RefCell::default(),
            case_vals: RefCell::new(Vec::new()),
            subq_cache: RefCell::new(HashMap::default()),
            bound_calls: RefCell::new(HashMap::default()),
            est_error: RefCell::new(None),
            plan_fault: RefCell::new(None),
            caller_vars: None,
            subquery_estimates: Default::default(),
            kept_level: Default::default(),
            est_defer: Default::default(),
            enclosing_cache: RefCell::new(HashMap::default()),
            kept_calls: RefCell::new(HashMap::default()),
            gate_cache: RefCell::default(),
            subplans: SubplansBox(RefCell::new(None)),
            rechecks: RefCell::new(None),
            rechecking: Cell::new(Rechecking::No),
            none_joined: Cell::new(false),
            in_with: Cell::new(false),
            in_turn: RefCell::default(),
            ctes: RefCell::new(HashMap::default()),
            cte_plans: RefCell::default(),
            expected: RefCell::default(),
            named: RefCell::default(),
            work: RefCell::new(HashMap::default()),
            txn_time: self.txn_time.clone(),
            stmt_time: self.stmt_time,
            processed: Cell::new(0),
            deadline: self.deadline,
            notices: live_notices(),
            ticks: Cell::new(0),
            enrs: RefCell::new(self.enrs.borrow().clone()),
            instr: RefCell::new(None),
            worker_parts: RefCell::new(Vec::new()),
            help: Cell::default(),
            parallel_hashes: RefCell::new(Vec::new()),
            merge_hashes: RefCell::new(Vec::new()),
            explained: RefCell::new(None),
            moved: RefCell::default(),
            checks_now: RefCell::default(),
            checks_planned: RefCell::default(),
            domains_now: RefCell::default(),
            defer_after: Cell::new(false),
            capture: Cell::new(false),
            after_queue: RefCell::default(),
            after_running: Cell::new(false),
            stmt_fired: RefCell::default(),
            trans_data: RefCell::default(),
            snap: RefCell::new(None),
            stable_snap: RefCell::new(self.stable_snap.borrow().clone()),
            sort_bound: Cell::new(None),
            scan_bound: Cell::new(None),
            need: Cell::new(None),
            logical_need: Cell::new(None),
            sort_target: Cell::new(None),
            estimates: RefCell::default(),
            agg_estimates: RefCell::default(),
            exists_hash: RefCell::default(),
            any_hash: RefCell::default(),
            scalar_hash: RefCell::default(),
            sys_cols: RefCell::default(),
            closed_asked: RefCell::default(),
            gone_rels: RefCell::default(),
            others: RefCell::default(),
            routes_now: RefCell::default(),
            leaves_held: Cell::default(),
            epq: RefCell::new(None),
            sys_rescans: RefCell::default(),
            sys_rel_scans: Default::default(),
            bound_trees: RefCell::default(),
        }
    }

    /// A child context (as `child`) resolving names (regclass input, …) through `cat`: the
    /// catalog as a DDL statement has changed it so far.
    pub fn child_over(&self, cat: Arc<Catalog>) -> ExecCtx<'_> {
        self.child_over_by(cat, self.search_path.clone())
    }

    /// `child_over`, names looked up through `path`.
    pub fn child_over_by(&self, cat: Arc<Catalog>, path: crate::catalog::names::SearchPath) -> ExecCtx<'_> {
        let mut c = self.child(self.params);
        c.fmt.names = Some(Arc::new(CatalogNames::over(cat, path.clone())));
        c.search_path = path;
        c
    }

    /// The statement's path, for a command that waits for locks.
    pub(crate) fn live_path(&self) -> crate::catalog::names::LivePath {
        crate::catalog::names::LivePath::new(&self.search_path, self.sess.shared_search_path(), &self.catalog())
    }

    /// This context, reading dates, times and intervals under the settings of `f`.
    pub(crate) fn reading_as(mut self, f: &FormatCtx) -> Self {
        self.fmt.tz = f.tz.clone();
        (self.fmt.date_style, self.fmt.interval_style, self.fmt.tz_abbrevs) = (f.date_style, f.interval_style, f.tz_abbrevs);
        self
    }

    /// Generate an opened catalog scan's rows after a nested statement changed the
    /// transaction's catalog. The transaction and the caller's context keep that change.
    pub(crate) fn reading_catalog(&self, cat: Arc<Catalog>) -> ExecCtx<'_> {
        let mut c = self.child(self.params);
        c.fmt.names = Some(Arc::new(CatalogNames::new(
            cat.clone(),
            self.search_path.clone(),
        )));
        c.catalog_snapshot = Some(cat);
        c
    }

    /// A child context (as `child`) that resolves names through `search_path`.
    pub fn child_with_path<'b>(&'b self, params: &'b [Value], search_path: crate::catalog::names::SearchPath) -> ExecCtx<'b> {
        let mut c = self.child(params);
        c.fmt.names = Some(Arc::new(CatalogNames::new(
            self.catalog(),
            search_path.clone(),
        )));
        c.search_path = search_path;
        c
    }

    /// A child context (as `child`) seeing the session's settings as they are now: a
    /// function's SET clauses (search_path, DateStyle, …) apply inside it.
    pub fn refreshed(&self) -> ExecCtx<'_> {
        let mut c = self.child(self.params);
        let mut fmt = self.sess.settings.borrow().format_ctx(self.fmt.clock);
        (c.search_path, c.path_role) = self.session_path_role();
        fmt.names = Some(Arc::new(CatalogNames::new(
            self.catalog(),
            c.search_path.clone(),
        )));
        c.fmt = fmt;
        c
    }

    /// The catalog as this transaction sees it (including its own DDL), or an opened
    /// catalog scan's version while its deferred rows are generated.
    pub fn catalog(&self) -> Arc<Catalog> {
        self.catalog_snapshot
            .clone()
            .unwrap_or_else(|| self.txn.borrow().catalog())
    }

    /// The catalog that says what a role may do now (`Txn::rights_catalog`).
    pub fn rights_catalog(&self) -> Arc<Catalog> {
        self.txn.borrow().rights_catalog()
    }

    /// `f` of `catalog()`, without a reference of its own (a count every session's
    /// statements write): `f` runs with the transaction borrowed, so it must not borrow it
    /// mutably.
    pub fn with_catalog<R>(&self, f: impl FnOnce(&Arc<Catalog>) -> R) -> R {
        match &self.catalog_snapshot {
            Some(c) => f(c),
            None => self.txn.borrow().with_catalog(f),
        }
    }

    /// Whether `catalog` is a snapshot kept for the statement, not the transaction's.
    pub fn has_catalog_snapshot(&self) -> bool {
        self.catalog_snapshot.is_some()
    }

    /// `TxnState::bound`.
    pub fn bound(&self, version: u64) -> crate::sql::binder::perms::Bound {
        self.txn.borrow().bound(version)
    }

    /// `catalog().version`, without a reference to the catalog (`Txn::with_catalog`).
    pub fn catalog_version(&self) -> u64 {
        match &self.catalog_snapshot {
            Some(c) => c.version,
            None => self.txn.borrow().catalog_version(),
        }
    }

    /// current_user's oid.
    pub fn current_user(&self) -> u32 {
        self.sess.current_role(&self.catalog())
    }

    /// session_user's oid.
    pub fn session_user(&self) -> u32 {
        self.sess.session_role(&self.catalog())
    }

    pub fn db_owner(&self) -> u32 {
        self.sess.db_owner(&self.catalog())
    }

    /// Name of a role (its oid as text if it no longer exists).
    pub fn role_name(&self, oid: u32) -> String {
        self.catalog()
            .roles
            .get(&oid)
            .map_or_else(|| oid.to_string(), |r| r.name.clone())
    }

    /// Refresh name resolution after DDL inside the statement (e.g. a function creating a table).
    pub fn refresh_names(&mut self) {
        let c = self.catalog();
        self.fmt.names = Some(Arc::new(CatalogNames::new(c, self.search_path.clone())));
    }

    pub fn txn_time(&self) -> i64 {
        self.txn_time.get()
    }

    pub fn set_txn_time(&self, t: i64) {
        self.txn_time.set(t);
    }

    pub fn stmt_time(&self) -> i64 {
        self.stmt_time
    }

    pub fn random(&self) -> f64 {
        self.sess.random()
    }

    pub fn random_normal(&self) -> f64 {
        self.sess.random_normal()
    }

    pub fn random_i64_range(&self, rmin: i64, rmax: i64) -> i64 {
        self.sess.random_i64_range(rmin, rmax)
    }

    pub fn random_u64_range(&self, rmin: u64, rmax: u64) -> u64 {
        self.sess.random_u64_range(rmin, rmax)
    }

    pub fn set_seed(&self, seed: f64) {
        self.sess.set_seed(seed)
    }

    pub fn random_bytes(&self, out: &mut [u8]) {
        self.sess.random_bytes(out)
    }

    /// Report a notice; it gets the CONTEXT lines of what is running.
    pub fn notice(&self, e: Error) {
        self.take_input_notices();
        if !self.notice_wanted(e.severity) {
            // (The server log may still want it: elog's log_min_messages is its own.)
            // (A session no server drains keeps at most a statement's worth.)
            let mut l = self.sess.log_only.borrow_mut();
            if matches!(e.severity, crate::error::Severity::Log | crate::error::Severity::Warning) && crate::log::active() && l.len() < 10_000 {
                l.push(e.in_frames(&self.sess.frames.borrow()));
            }
            return;
        }
        let e = e.in_frames(&self.sess.frames.borrow());
        self.raise_notice(e);
    }

    /// A notice goes to the client as it is raised when the session streams them (after
    /// what this context collected before, so they keep their order); else it is collected.
    fn raise_notice(&self, e: Error) {
        if !self.notices.borrow().is_empty() && self.sess.notice_hold.get() == 0 {
            let queued = std::mem::take(&mut *self.notices.borrow_mut());
            let mut it = queued.into_iter();
            for q in it.by_ref() {
                if !self.sess.stream_notice(&q) {
                    let mut n = self.notices.borrow_mut();
                    n.push(q);
                    n.extend(it);
                    n.push(e);
                    return;
                }
            }
        }
        if !self.sess.stream_notice(&e) {
            self.notices.borrow_mut().push(e);
        }
    }

    /// What `f` gives, its notices dropped: it does again what has said them.
    pub(crate) fn unheard<T>(&self, f: impl FnOnce() -> T) -> T {
        let _held = self.sess.hold_notices();
        self.take_input_notices();
        let said = self.notices.borrow().len();
        let r = f();
        crate::types::tsearch::take_notices();
        self.notices.borrow_mut().truncate(said);
        r
    }

    /// Whether a message of this severity reaches the client (client_min_messages; INFO
    /// always does).
    fn notice_wanted(&self, sev: crate::error::Severity) -> bool {
        use crate::error::Severity as S;
        let rank = match sev {
            S::Info => return true,
            S::Debug => 4,
            S::Log => 5,
            S::Notice => 6,
            S::Warning => 7,
            S::Error | S::Fatal => 8,
        };
        let st = self.sess.settings.borrow();
        let min_rank = match st.get_str("client_min_messages") {
            Some("debug5") => 0,
            Some("debug4") => 1,
            Some("debug3") => 2,
            Some("debug2") => 3,
            Some("debug1" | "debug") => 4,
            Some("log") => 5,
            Some("warning") => 7,
            Some("error") => 8,
            _ => 6,
        };
        rank >= min_rank
    }

    /// Move the NOTICEs input functions queued (they run without a context) into ours.
    pub fn take_input_notices(&self) {
        let lexed = crate::sql::scs::take_warnings();
        let lexed = lexed.into_iter().filter(|e| self.notice_wanted(e.severity));
        for e in crate::types::tsearch::take_notices().into_iter().chain(lexed) {
            let e = e.in_frames(&self.sess.frames.borrow());
            self.raise_notice(e);
        }
    }

    /// Cancellation and statement_timeout, checked every so often by long-running nodes.
    /// EXPLAIN ANALYZE: a scan's filter rejected a row.
    pub fn filtered(&self, key: usize) {
        if let Some(i) = &*self.instr.borrow() {
            i.update(key, |s| s.removed += 1);
        }
    }

    /// EXPLAIN ANALYZE: an index scan descends its index `n` times.
    pub fn searched(&self, key: usize, n: usize) {
        if let Some(i) = &*self.instr.borrow() {
            i.update(key, |s| s.searches += n as u64);
        }
    }

    /// EXPLAIN ANALYZE: update the counters of node `key` (one not run as a node itself,
    /// like a bitmap index scan).
    pub fn count(&self, key: usize, f: impl FnOnce(&mut NodeStats)) {
        if let Some(i) = &*self.instr.borrow() {
            i.update(key, f);
        }
    }

    /// Whether EXPLAIN ANALYZE is counting.
    pub fn instrumented(&self) -> bool {
        self.instr.borrow().is_some()
    }

    #[inline]
    pub fn check(&self) -> Result<()> {
        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        if !t.is_multiple_of(256) {
            return Ok(());
        }
        self.check_now()
    }

    /// `check`'s look at cancellation and the deadline, every 256th call.
    #[cold]
    #[inline(never)]
    pub(crate) fn check_now(&self) -> Result<()> {
        self.txn.borrow().check_cancel()?;
        crate::lastnet::check()?;
        timed_out(self.deadline)
    }

    /// `check_now` for who holds the transaction meanwhile (`Txn::interrupts`).
    pub(crate) fn interrupts(&self) -> impl Fn() -> Result<()> + use<> {
        let (txn, deadline) = (self.txn.borrow().interrupts(), self.deadline);
        move || {
            txn()?;
            timed_out(deadline)
        }
    }

    pub fn param(&self, i: usize) -> Result<Value> {
        self.params.get(i).cloned().ok_or_else(|| {
            Error::new(
                code::UNDEFINED_PARAMETER,
                format!("there is no parameter ${}", i + 1),
            )
        })
    }

    pub fn outer_value(&self, level: usize, i: usize) -> Result<Value> {
        let o = self.outer.borrow();
        let idx = o
            .len()
            .checked_sub(level)
            .ok_or_else(|| crate::error::internal("outer reference without an outer row"))?;
        // (A value the planner named and no join passes in (`deepen::OWN`): an error, not a NULL.)
        if i >= crate::sql::paths::deepen::OWN {
            return Err(crate::error::internal(format!("no join passes in column {}", i - crate::sql::paths::deepen::OWN)));
        }
        Ok(o[idx].get(i).cloned().unwrap_or(Value::Null))
    }

    /// Run `f` with `row` as the innermost outer row (for subqueries and LATERAL).
    pub fn with_outer<T>(&self, row: Rc<Row>, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.outer.borrow_mut().push(row);
        let r = f();
        self.outer.borrow_mut().pop();
        r
    }

    pub fn with_case_value<T>(&self, v: Value, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.case_vals.borrow_mut().push(v);
        let r = f();
        self.case_vals.borrow_mut().pop();
        r
    }

    pub fn case_value(&self) -> Result<Value> {
        Ok(self
            .case_vals
            .borrow()
            .last()
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// Cast errors keep their own message (Postgres reports the input function's error).
    pub fn cast_error(&self, e: Error, _from: &DataType, _to: &DataType) -> Error {
        e
    }

    /// Rows of a subquery: cached for uncorrelated ones.
    fn subquery_rows(
        &self,
        s: &Subquery,
        row: &[Value],
        limit: Option<usize>,
    ) -> Result<Rc<Vec<Row>>> {
        crate::stack::guard(|| self.subquery_rows_here(s, row, limit))
    }

    fn subquery_rows_here(
        &self,
        s: &Subquery,
        row: &[Value],
        limit: Option<usize>,
    ) -> Result<Rc<Vec<Row>>> {
        // A STABLE call a scan bound as a run-time key (`bind_call`): the value it was run for,
        // as PostgreSQL's scan key holds it, on each row the scan checks its conditions on.
        // (Only for the very arguments it was run with, `1` not being `1.0`: the same call evaluated for another outer
        // row, by the scan before it binds again or by another node, runs.)
        let bound = if s.func == Some('s') { self.bound_calls.borrow().get(&s.id).cloned() } else { None };
        if let Some((args, rows)) = bound
            && args.len() == s.params.len()
            && s.params.iter().zip(&args).try_fold(true, |same, (p, a)| Ok::<_, Error>(same && eval(p, row, self)?.same_image(a)))?
        {
            return Ok(rows);
        }
        // A STABLE function's call with no argument from the row (a call the binder runs as a
        // subquery, `Subquery::func`): run for every row it is evaluated for, as PostgreSQL's
        // FuncExpr is, not once per statement like an uncorrelated sub-select's InitPlan. (A
        // VOLATILE one has a parameter for it already; an IMMUTABLE one PostgreSQL folds once.)
        // (But once as the scan starts in a condition no row changes, `FnShow::gates`: below.)
        let gates = s.call.as_ref().is_some_and(|c| c.gates.get().is_some());
        if s.params.is_empty() && s.func == Some('s') && !gates {
            return Ok(Rc::new(self.run_with_params(s, row, limit)?));
        }
        // An initplan reading a CTE, inside a correlated subquery: the CTE may read the
        // outer row, so it is redone with it (its chgParam).
        if s.params.is_empty() && !self.outer.borrow().is_empty() && reads_cte(&s.plan) {
            return Ok(Rc::new(collect(&s.plan, self, limit)?));
        }
        // An initplan reading the enclosing subquery's values (a MIN / MAX over an index
        // inside a correlated subquery): redone when they change (its chgParam), not for
        // every row of the scan it is in.
        // So is one whose parameters read only the enclosing queries' rows (PostgreSQL's
        // InitPlan of a correlated sub-select).
        let outer_only = |p: &Expr| {
            let mut only = true;
            p.walk(&mut |x| match x {
                Expr::Col(..) | Expr::Subquery(_) => only = false,
                Expr::Call(d, ..) if d.volatility == 'v' => only = false,
                _ => {}
            });
            only
        };
        // (An IMMUTABLE call over constants is folded as 18.6 plans; one still here has one value as well.)
        let fixed = s.func.is_some_and(|v| v != 'v')
            && (gates && s.params.iter().all(outer_only) || s.func == Some('i') && s.params.iter().all(|p| matches!(p, Expr::Const(..))));
        // (ANY / ALL sub-selects are SubPlans, rescanned at every call: ExecScanSubPlan. A function's call is none of
        // these but a FuncExpr, run for each row it is evaluated for, whatever its arguments read: inside a function
        // there is always an outer row, its variables.)
        if fixed && (gates || !s.params.is_empty())
            || !self.outer.borrow().is_empty()
            && !matches!(s.kind, SubqueryKind::Any | SubqueryKind::All)
            && (if s.params.is_empty() { reads_enclosing(&s.plan, 0) } else { s.func.is_none() && s.params.iter().all(outer_only) })
        {
            // (Whatever row is outside: the function is IMMUTABLE and is given constants.)
            let constant = fixed && !gates;
            let same = |frames: &[Rc<Row>]| {
                if constant {
                    return true;
                }
                let outer = self.outer.borrow();
                frames.len() == outer.len() && frames.iter().zip(outer.iter()).all(|(a, b)| Rc::ptr_eq(a, b))
            };
            let cache = if gates { &self.gate_cache } else { &self.enclosing_cache };
            if let Some((frames, rows)) = cache.borrow().get(&s.id)
                && same(frames)
            {
                return Ok(rows.clone());
            }
            let rows = Rc::new(self.run_with_params(s, row, limit)?);
            let frames = self.outer.borrow().clone();
            cache.borrow_mut().insert(s.id, (frames, rows.clone()));
            return Ok(rows);
        }
        if s.params.is_empty() {
            // (A recheck has its own rows of one whose run can be seen, `in_recheck`.)
            if self.rechecking.get() == Rechecking::SubPlan && crate::sql::explain::plan_observable(&s.plan) {
                // (The InitPlan of a sub-plan has a value of the rechecks' in the one that first asks for it: EvalPlanQualBegin copies the
                // statement's down for each later one, but one not made yet is still to be made, whatever is copied.)
                let init = !matches!(s.kind, SubqueryKind::Any | SubqueryKind::All);
                if init
                    && self.rechecks.borrow().as_ref().is_some_and(|r| r.made_at.get(&s.id).is_some_and(|at| *at < r.begun))
                    && let Some(r) = self.subq_cache.borrow().get(&s.id)
                {
                    return Ok(r.clone());
                }
                let kept = self.rechecks.borrow().as_ref().filter(|_| !epq::read_in_part(s)).and_then(|r| r.asked_again.get(&s.id).cloned());
                if let Some(r) = kept {
                    return Ok(r);
                }
                let rows = Rc::new(collect(&s.plan, self, limit)?);
                if let Some(r) = self.rechecks.borrow_mut().as_mut() {
                    r.asked_again.insert(s.id, rows.clone());
                    r.made_at.entry(s.id).or_insert(r.begun);
                }
                return Ok(rows);
            }
            if let Some(r) = self.subq_cache.borrow().get(&s.id) {
                return Ok(r.clone());
            }
            // (Read as far as its kind needs, as ExecSetParamPlan does: an EXISTS initplan
            // stops at its first row. Every use of one subquery is of its one kind, so it
            // always asks for as many.)
            let rows = Rc::new(self.count_call(s, || collect(&s.plan, self, limit))?);
            self.subq_cache.borrow_mut().insert(s.id, rows.clone());
            return Ok(rows);
        }
        if let Some(rows) = self.memo_rows(s, row, limit)? {
            return Ok(rows);
        }
        Ok(Rc::new(self.run_with_params(s, row, limit)?))
    }

    /// A correlated scalar or EXISTS SubPlan of the statement's own query level, run once
    /// for each set of its parameters' values and its rows remembered for the statement (its
    /// snapshot): a SubPlan in a join's filter runs for every joined row, many with the same
    /// values (TPC-H q17's average for each part, once a lineitem row of it). Only for plans
    /// that read the same rows for the same values (`memo_safe`), parameters of types whose
    /// equal values are the same value, and not under EXPLAIN ANALYZE (it counts each run's
    /// loops, as PostgreSQL's SubPlan reruns its plan). None: not remembered, run it.
    fn memo_rows(&self, s: &Subquery, row: &[Value], limit: Option<usize>) -> Result<Option<Rc<Vec<Row>>>> {
        if !matches!(s.kind, SubqueryKind::Scalar | SubqueryKind::Exists)
            || limit.is_none()
            || s.func.is_some()
            || s.call.is_some()
            || !self.outer.borrow().is_empty()
            || self.instrumented()
        {
            return Ok(None);
        }
        let Some(snap) = self.snapshot().filter(|_| self.temp_cleanup.active()) else {
            return Ok(None);
        };
        {
            let mut sp = self.subplans();
            let memo = &mut sp.memo;
            let fresh = memo.get(&s.id).is_none_or(|m| !Arc::ptr_eq(&m.plan, &s.plan) || !Rc::ptr_eq(&m.snap, &snap));
            if fresh {
                let exact = |e: &Expr| {
                    matches!(e.ty(), DataType::Bool | DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Oid | DataType::Date)
                };
                let ok = s.params.iter().all(exact) && !s.plan.writes() && memo_safe(&s.plan);
                memo.insert(s.id, SubplanMemo { plan: s.plan.clone(), snap, rows: ok.then(HashMap::default), asked: 0, found: 0 });
            }
            if memo.get(&s.id).is_some_and(|m| m.rows.is_none()) {
                return Ok(None);
            }
        }
        let mut params = Vec::with_capacity(s.params.len());
        for p in &s.params {
            params.push(eval(p, row, self)?);
        }
        let keep = {
            let mut sp = self.subplans();
            let Some(m) = sp.memo.get_mut(&s.id) else { return Ok(None) };
            m.asked = m.asked.saturating_add(1);
            if let Some(r) = m.rows.as_ref().and_then(|rows| rows.get(&params)) {
                m.found = m.found.saturating_add(1);
                return Ok(Some(r.clone()));
            }
            if m.rows.is_some() && m.asked >= SUBPLAN_MEMO_TRY && m.found.saturating_mul(SUBPLAN_MEMO_RARE) < m.asked {
                m.rows = None;
            }
            m.rows.as_ref().is_some_and(|r| r.len() < SUBPLAN_MEMO_KEYS)
        };
        if !keep {
            return Ok(Some(Rc::new(self.with_outer_again(Rc::new(params), self.passed_to(s).as_ref(), || self.subplan_rows(s, limit))?)));
        }
        let rows = Rc::new(self.with_outer_again(Rc::new(params.clone()), None, || self.subplan_rows(s, limit))?);
        if let Some(m) = self.subplans().memo.get_mut(&s.id).and_then(|m| m.rows.as_mut()) {
            m.insert(params, rows.clone());
        }
        Ok(Some(rows))
    }

    /// `subplans`, made now if no SubPlan made it yet.
    fn subplans(&self) -> std::cell::RefMut<'_, Subplans> {
        std::cell::RefMut::map(self.subplans.0.borrow_mut(), |s| &mut ***s.get_or_insert_with(|| std::mem::ManuallyDrop::new(Box::default())))
    }

    /// estimate_expression_value over a user function's call that isn't inlined (`s`, STABLE,
    /// its arguments constants): the planner runs it to estimate the clause it is in, as
    /// PostgreSQL 18.6 does (a NOTICE it raises shows under a plain EXPLAIN too). Once for
    /// the planned statement: the value stays with the call (`FnShow::est`) for the
    /// estimates made again as the plan is shown and run, in other contexts, and for a kept
    /// plan's later runs (a generic plan isn't planned again). The statement's own run of
    /// the call doesn't read this value, nor this one that run's (`subq_cache`): 18.6 calls
    /// the function again as it executes.
    /// None: the call didn't return one value, or it failed: its error is the planning's, as
    /// in 18.6 (an EXPLAIN of the statement raises it), kept for `take_estimate_error`.
    pub fn estimate_call(&self, s: &Subquery) -> Option<Value> {
        // (Nor in a planning that is for nothing to be run.)
        if crate::sql::binder::looks_only() {
            return None;
        }
        let call = s.call.as_ref()?;
        if let Some(v) = call.est.get() {
            return v.clone();
        }
        if self.est_defer.get().0 {
            self.est_defer.set((true, EstWaits { call: true, ..self.est_defer.get().1 }));
            return None;
        }
        let v = match self.run_with_params(s, &[], Some(2)) {
            Ok(rows) => match rows.as_slice() {
                [] => Some(Value::Null),
                [r] if r.len() == 1 => Some(r[0].clone()),
                _ => None,
            },
            Err(e) => {
                self.est_error.borrow_mut().get_or_insert(e);
                None
            }
        };
        call.est.set(v.clone()).ok();
        v
    }

    /// While a statement is only prepared, the planner's calls for its estimates wait
    /// (`on`); turned off, what was asked for meanwhile: the binding is then one to make again
    /// when the statement is planned for an execution (`Procs::deferred`, `Procs::ends`).
    pub fn defer_estimates(&self, on: bool) -> EstWaits {
        self.est_defer.replace((on, EstWaits::default())).1
    }

    /// While it lives, what is planned is only analyzed, as under `defer_estimates`; then as it was before.
    pub(crate) fn hold_estimates(&self) -> HeldEstimates<'_> {
        let was = self.est_defer.get();
        if !was.0 {
            self.est_defer.set((true, EstWaits::default()));
        }
        HeldEstimates { of: &self.est_defer, was: (!was.0).then_some(was) }
    }

    /// Whether the statement is only being prepared (`defer_estimates`): a planning
    /// PostgreSQL doesn't do (it only analyzes), whose end probes count nothing. Asked while
    /// it is, the binding is `Procs::ends`: PostgreSQL plans it, and probes, for an execution.
    pub fn estimates_deferred(&self) -> bool {
        let (on, waits) = self.est_defer.get();
        if on {
            self.est_defer.set((true, EstWaits { end: true, ..waits }));
        }
        on
    }

    /// A scan's run-time key that is STABLE call `s`, run now as the scan binds its keys
    /// (ExecIndexEvalRuntimeKeys, at its start and each rescan): its value then stands for it
    /// wherever the scan evaluates the call again (its range, its conditions checked on each
    /// row) until it binds again, for the arguments it was run with.
    pub fn bind_call(&self, s: &Subquery) -> Result<()> {
        self.bound_calls.borrow_mut().remove(&s.id);
        let args = s.params.iter().map(|p| eval(p, &[], self)).collect::<Result<Vec<_>>>()?;
        let rows = self.subquery_rows(s, &[], Some(2))?;
        self.bound_calls.borrow_mut().insert(s.id, (args, rows));
        Ok(())
    }

    /// Whether an estimate made now is the statement's: not while it is only prepared
    /// (`defer_estimates`), nor once a function's call failed (`estimate_call`).
    pub(crate) fn estimates_settled(&self) -> bool {
        !self.est_defer.get().0 && self.est_error.borrow().is_none() && self.plan_fault.borrow().is_none()
    }

    /// Planning can't go on: it fails with `e` (`take_plan_fault`).
    pub(crate) fn fail_estimate(&self, e: impl FnOnce() -> Error) {
        self.plan_fault.borrow_mut().get_or_insert_with(e);
    }

    /// The planner's own fault (`fail_estimate`), taken: every plan it may be in fails with it, one of a part of the statement
    /// 18.6 doesn't plan too.
    pub(crate) fn take_plan_fault(&self) -> Option<Error> {
        self.plan_fault.borrow_mut().take()
    }

    /// While it lives, a statement of its own is analyzed and planned, a function's or a client's: what its planning keeps
    /// (`est_error`, `plan_fault`) is that statement's alone, raised or not, and goes with it; what a planning around it keeps
    /// is put aside, and there again afterwards.
    pub(crate) fn own_planning(&self) -> OwnPlanning<'_> {
        OwnPlanning { of: (&self.est_error, &self.plan_fault), around: (self.est_error.take(), self.plan_fault.take()) }
    }

    /// The error a user function's call raised while the planner ran it for an estimate
    /// (`estimate_call`), taken: the statement's planning fails with it.
    pub fn take_estimate_error(&self) -> Option<Error> {
        self.take_plan_fault().or_else(|| self.est_error.borrow_mut().take())
    }

    /// The error a partition key's comparison function raised while the statement was planned
    /// (`partition::compared`), pruning mostly. A statement only being prepared isn't planned by
    /// PostgreSQL: this plan is then one to make again for an execution, which raises it.
    pub fn compared_in_planning(&self) -> Result<()> {
        let r = crate::catalog::partition::compared(Ok(()));
        let (prepared, waits) = self.est_defer.get();
        if r.is_err() && prepared {
            self.est_defer.set((true, EstWaits { call: true, ..waits }));
            return Ok(());
        }
        r
    }

    /// The rows of subquery `s` (its parameters, if any, evaluated over `row`).
    fn run_with_params(&self, s: &Subquery, row: &[Value], limit: Option<usize>) -> Result<Vec<Row>> {
        if s.func.is_some() {
            crate::sql::binder::may_compute_now()?;
        }
        if s.params.is_empty() {
            return self.count_call(s, || collect(&s.plan, self, limit));
        }
        widths::passed_as_named(&s.plan, &s.params, self);
        let mut params = Vec::with_capacity(s.params.len());
        for p in &s.params {
            params.push(eval(p, row, self)?);
        }
        // (A STRICT function isn't called with a NULL among its arguments, all of them computed first: ExecEvalFuncExprStrict.)
        if s.call.as_ref().is_some_and(|c| c.def.strict && params.iter().take(c.nargs).any(Value::is_null)) {
            return Ok(Vec::new());
        }
        self.count_call(s, || self.with_outer_again(Rc::new(params), self.passed_to(s).as_ref(), || self.subplan_rows(s, limit)))
    }

    /// `run`, which runs the statement of `s`; a SQL function's is counted by pg_stat_statements, one level down.
    fn count_call(&self, s: &Subquery, run: impl FnOnce() -> Result<Vec<Row>>) -> Result<Vec<Row>> {
        let Some((text, vars)) = s.call.as_ref().and_then(|c| c.pgss.as_ref()) else { return run() };
        let started = std::time::Instant::now();
        let rows = run()?;
        crate::ext::pg_stat_statements::nested(self.sess, text, vars, rows.len() as u64, started.elapsed());
        Ok(rows)
    }

    /// `collect` of a correlated SubPlan's plan under the outer row pushed now, through the
    /// tree its last run in this statement read, rescanned (ExecReScan, as ExecScanSubPlan
    /// rescans its plan for each outer row) when it can be; else opened, and kept for the
    /// next run when it can rescan. Not under EXPLAIN ANALYZE (each open counts its loops),
    /// outside a running statement, or for a plan that writes or frames a function's context.
    fn subplan_rows(&self, s: &Subquery, limit: Option<usize>) -> Result<Vec<Row>> {
        let Some(snap) = self.snapshot().filter(|_| {
            !self.instrumented()
                && self.temp_cleanup.active()
                && !s.plan.writes()
                && !matches!(s.plan.as_ref(), crate::sql::plan::Plan::Context { .. })
        }) else {
            return collect(&s.plan, self, limit);
        };
        if let Some(rows) = nodes::called(&s.plan, self)? {
            return Ok(rows);
        }
        let kept = self.subplans().trees.remove(&s.id);
        let rescanned = match kept {
            Some(mut k) if Arc::ptr_eq(&k.plan, &s.plan) && Rc::ptr_eq(&k.snap, &snap) => k.node.rescan(self)?.then_some(k.node),
            _ => None,
        };
        let mut node = match rescanned {
            Some(n) => n,
            None => nodes::open_bounded(&s.plan, limit, self)?,
        };
        let mut out = Vec::new();
        while let Some(r) = node.next(self)? {
            out.push(r);
            if limit.is_some_and(|l| out.len() >= l) {
                break;
            }
        }
        if node.can_rescan() {
            self.subplans().trees.insert(s.id, KeptSubplan { plan: s.plan.clone(), snap, node });
        }
        Ok(out)
    }
    /// The rows of ANY / ALL sub-select `s` of no row outside where PostgreSQL makes no hash table of them, so reads them only as far as the test needs, and
    /// that shows. Its test must be equalities of columns: `x = true` isn't, eval_const_expressions makes it `x`.
    fn rows_in_turn(&self, s: &Subquery) -> Result<Option<Rc<RefCell<InTurn>>>> {
        // (One of equalities that is made a join is read whole by that, whatever else is in its test; one of a `<` by a nested loop, as far as a match.)
        let equal = s.ops.iter().all(|o| o.name == "=");
        if equal && (!epq::read_in_part(s) || epq::made_join(s)) || s.test_op.is_some() || !s.params.is_empty() || !self.outer.borrow().is_empty() && reads_enclosing(&s.plan, 0) {
            return Ok(None);
        }
        // (A recheck keeps none of them: EvalPlanQualStart has no plan of a sub-select rewind, so ExecReScanMaterial reads it anew each time.)
        let anew = self.rechecks_now();
        if !anew && let Some(known) = self.in_turn.borrow().get(&s.id) {
            return Ok(known.clone());
        }
        let rows = match crate::sql::explain::plan_observable(&s.plan) {
            true => Some(Rc::new(RefCell::new(InTurn { node: Some(nodes::open(&s.plan, self)?), rows: Vec::new() }))),
            false => None,
        };
        if !anew {
            self.in_turn.borrow_mut().insert(s.id, rows.clone());
        }
        Ok(rows)
    }

    /// `s` over `rows`, read as far as the first that decides it.
    fn any_in_turn(&self, s: &Subquery, row: &[Value], rows: &RefCell<InTurn>, all: bool) -> Result<Value> {
        let (mut left, mut null): (Option<Row>, bool) = (None, false);
        let anew = s.left.iter().any(crate::sql::paths::expr_volatile_deep);
        for i in 0.. {
            let had = rows.borrow().rows.get(i).cloned();
            let r = match had {
                Some(r) => r,
                None => {
                    let mut rows = rows.borrow_mut();
                    let next = match &mut rows.node {
                        Some(n) => crate::stack::guard(|| n.next(self))?,
                        None => None,
                    };
                    let Some(r) = next else {
                        rows.node = None;
                        break;
                    };
                    rows.rows.push(Rc::new(r));
                    rows.rows[i].clone()
                }
            };
            // (Not evaluated where there is no row to test.)
            // (And for each row anew: the test expression has it.)
            if left.is_none() || anew {
                left = Some(s.left.iter().map(|l| eval(l, row, self)).collect::<Result<Row>>()?);
            }
            match self.any_row(s, left.as_deref().unwrap_or_default(), &r)? {
                Some(held) if held != all => return Ok(Value::Bool(held)),
                None => null = true,
                _ => {}
            }
        }
        Ok(if null { Value::Null } else { Value::Bool(all) })
    }


    /// An uncorrelated `x = ANY (subquery)` whose `=` compares equal values of one type
    /// exactly (`hashable_type`): its values in a set, read once (the subquery's cached rows).
    fn any_hashed(&self, s: &Subquery, row: &[Value]) -> Result<Option<Rc<AnyHash>>> {
        if let Some(h) = self.any_hash.borrow().get(&s.id) {
            return Ok(h.clone());
        }
        let op = &s.ops[0];
        let t = s.left[0].ty().without_typmod();
        let ok = s.kind == SubqueryKind::Any
            && s.left.len() == 1
            && s.params.is_empty()
            && self.outer.borrow().is_empty()
            && op.name == "="
            && op.args.len() == 2
            && op.args.iter().all(|a| a.without_typmod() == t)
            && crate::sql::binder::optimize::hashable_type(&t)
            && op.coll.as_ref().is_none_or(|c| c.deterministic)
            && !crate::sql::binder::no_collation(op)
            && !self.instrumented();
        let made = if ok {
            let rows = self.subquery_rows(s, row, None)?;
            let mut set = std::collections::HashSet::with_capacity(rows.len());
            let mut null = false;
            for r in rows.iter() {
                match r.first() {
                    Some(Value::Null) | None => null = true,
                    Some(v) => {
                        set.insert(v.clone());
                    }
                }
            }
            Some(Rc::new(AnyHash { set, null, empty: rows.is_empty() }))
        } else {
            None
        };
        self.any_hash.borrow_mut().insert(s.id, made.clone());
        Ok(made)
    }

    /// A correlated EXISTS whose correlation is equalities of plain parameters with
    /// columns of types `=` compares exactly: its column values, read once.
    fn exists_hashed(&self, s: &Subquery) -> Result<Option<Rc<ExistsHash>>> {
        if let Some(h) = self.exists_hash.borrow().get(&s.id) {
            return Ok(h.clone());
        }
        let mut made = None;
        if let Some((plan, keys)) = crate::sql::explain::exists_hashed(&s.plan) {
            let inner: Vec<DataType> = match &plan {
                crate::sql::plan::Plan::Project { exprs, .. } => exprs.iter().map(|e| e.ty()).collect(),
                _ => Vec::new(),
            };
            let params: Option<Vec<usize>> = keys
                .iter()
                .zip(&inner)
                .map(|((o, op), it)| match o {
                    crate::sql::expr::Expr::Outer(1, i, t)
                        if op.name == "="
                            && t.without_typmod() == it.without_typmod()
                            && crate::sql::binder::optimize::hashable_type(it)
                            && op.coll.as_ref().is_none_or(|c| c.deterministic)
                            && !crate::sql::binder::no_collation(op) =>
                    {
                        Some(*i)
                    }
                    _ => None,
                })
                .collect();
            if let Some(params) = params.filter(|p| p.len() == keys.len()) {
                let rows = collect(&Arc::new(plan), self, None)?;
                let keys = rows
                    .into_iter()
                    .filter(|r| !r.iter().any(Value::is_null))
                    .collect();
                made = Some(Rc::new(ExistsHash { params, keys }));
            }
        }
        self.exists_hash.borrow_mut().insert(s.id, made.clone());
        Ok(made)
    }

    /// A correlated scalar subquery as a hash of its rows (see `ScalarHash`).
    fn scalar_hashed(&self, s: &Subquery) -> Result<Option<Rc<ScalarHash>>> {
        if let Some(h) = self.scalar_hash.borrow().get(&s.id) {
            return Ok(h.clone());
        }
        let mut made = None;
        if let Some((plan, keys, nkeys)) = crate::sql::explain::scalar_hashed(&s.plan) {
            let inner: Vec<DataType> = match &plan {
                crate::sql::plan::Plan::Project { exprs, .. } => exprs.iter().map(|e| e.ty()).collect(),
                _ => Vec::new(),
            };
            let params: Option<Vec<usize>> = keys
                .iter()
                .zip(&inner)
                .map(|((o, op), it)| match o {
                    crate::sql::expr::Expr::Outer(1, i, t)
                        if op.name == "="
                            && t.without_typmod() == it.without_typmod()
                            && crate::sql::binder::optimize::hashable_type(it)
                            && op.coll.as_ref().is_none_or(|c| c.deterministic)
                            && !crate::sql::binder::no_collation(op) =>
                    {
                        Some(*i)
                    }
                    _ => None,
                })
                .collect();
            // (A function's call computes every argument, one its statement doesn't read too.)
            let all = |p: &Vec<usize>| s.call.is_none() || (0..s.params.len()).all(|i| p.contains(&i));
            if let Some(params) = params.filter(|p| p.len() == nkeys && all(p)) {
                let mut rows: HashMap<Vec<Value>, Vec<Row>> = HashMap::default();
                for r in collect(&Arc::new(plan), self, None)? {
                    if r[..nkeys].iter().any(Value::is_null) {
                        continue;
                    }
                    let (k, v) = r.split_at(nkeys);
                    rows.entry(k.to_vec()).or_default().push(v.to_vec());
                }
                made = Some(Rc::new(ScalarHash { params, rows }));
            }
        }
        self.scalar_hash.borrow_mut().insert(s.id, made.clone());
        Ok(made)
    }

    pub fn eval_subquery(&self, s: &Subquery, row: &[Value]) -> Result<Value> {
        // (An EXISTS run once for all rows; without a match it is false, for a NULL too: unknownEqFalse.)
        if let Some(h) = s.hashed.as_ref().filter(|h| h.runs()) {
            let params = s.params.iter().map(|e| crate::sql::expr::eval(e, row, self)).collect::<Result<Row>>()?;
            return Ok(Value::Bool(self.eval_subquery(&h.any, &params)? == Value::Bool(true)));
        }
        // (An InitPlan's value is the statement's; one of a sub-plan's own is made anew with it.)
        if self.rechecking.get() == Rechecking::Level {
            let init = !self.in_with.get() && s.func.is_none() && s.params.is_empty() && !matches!(s.kind, SubqueryKind::Any | SubqueryKind::All);
            // (What PostgreSQL joins is no sub-plan: `epq::found_again` has the say about its row.)
            let to = if init {
                Rechecking::No
            } else if !self.none_joined.get() && epq::made_join(s) {
                epq::joined_state(s)
            } else {
                Rechecking::SubPlan
            };
            if to != Rechecking::Level {
                return self.rechecks_state(to, || self.eval_subquery(s, row));
            }
        }
        // (A sub-select's frames count towards the calls inside it; a SQL function's call,
        // which is one here, frames itself.)
        let _frame = s.func.is_none().then(|| crate::stack::FnFrame::hold(crate::stack::PG_SUBPLAN_FRAME));
        crate::stack::guard(|| self.eval_subquery_here(s, row))
    }

    /// The SQL function's statement `plan` runs as its generic plan.
    pub(crate) fn keeps_generic(&self, plan: &Arc<crate::sql::plan::Plan>) {
        let mut kept = self.kept_calls.borrow_mut();
        if kept.len() >= 64 && kept.len().is_power_of_two() {
            kept.retain(|_, k| k.0.strong_count() > 0);
        }
        kept.entry(Arc::as_ptr(plan) as usize).or_insert_with(|| (Arc::downgrade(plan), CallPlan::New));
    }

    fn kept_over(&self) -> (u64, u32) {
        (self.catalog_version(), self.current_user())
    }

    /// The value of a call of a SQL function that isn't inlined, whose generic plan is chosen and is one expression over its
    /// arguments: computed as it is, in the frame and with the rights it runs with, no plan opened for it. None: run its plan.
    fn kept_call(&self, s: &Subquery, row: &[Value]) -> Result<Option<Value>> {
        use crate::sql::plan::Plan;
        let Plan::Context { input, frame, perms, volatile: false, scan: false, definer: None, custom: Some(_), .. } = &*s.plan else {
            return Ok(None);
        };
        let key = Arc::as_ptr(input) as usize;
        let known = match self.kept_calls.borrow().get(&key) {
            None | Some((_, CallPlan::Run)) => return Ok(None),
            Some((_, CallPlan::Is(k))) => Some(k.clone()).filter(|k| k.over == self.kept_over()),
            Some((_, CallPlan::New)) => None,
        };
        if self.instrumented() || crate::log::logs_nested() || s.call.as_ref().is_some_and(|c| c.pgss.is_some() || c.gates.get().is_some()) {
            return Ok(None);
        }
        let new = known.is_none();
        let Some(k) = known.or_else(|| KeptCall::of(input).map(Rc::new)) else {
            self.keep_call(key, CallPlan::Run);
            return Ok(None);
        };
        crate::sql::binder::may_compute_now()?;
        widths::passed_as_named(&s.plan, &s.params, self);
        let args = s.params.iter().map(|p| eval(p, row, self)).collect::<Result<Row>>()?;
        // (As `run_with_params`: a STRICT function isn't called with a NULL among them.)
        if s.call.as_ref().is_some_and(|c| c.def.strict && args.iter().take(c.nargs).any(Value::is_null)) {
            return Ok(Some(Value::Null));
        }
        self.with_outer_again(Rc::new(args), self.passed_to(s).as_ref(), || {
            let _caller = self.sess.still_uses();
            self.sess.framed(frame.clone(), |_| {
                let _frame = crate::stack::FnFrame::enter(crate::stack::PG_SQL_FN_FRAME)?;
                if let Some(p) = perms {
                    crate::sql::binder::perms::check(p, self)?;
                    crate::sql::binder::perms::check_row_security(p, self)?;
                }
                // (What it keeps by a sub-select's number is its own, as an opened plan's.)
                self.in_run(&mut None, || {
                    let k = if new {
                        let k = Rc::new(k.folded(self));
                        self.keep_call(key, CallPlan::Is(k.clone()));
                        k
                    } else {
                        k
                    };
                    let v = eval(&k.value, &[], self)?;
                    match &k.result {
                        Some(r) => eval(r, &[v], self),
                        None => Ok(v),
                    }
                })
            })
        })
        .map(Some)
    }

    fn keep_call(&self, key: usize, is: CallPlan) {
        if let Some(k) = self.kept_calls.borrow_mut().get_mut(&key) {
            k.1 = is;
        }
    }

    fn eval_subquery_here(&self, s: &Subquery, row: &[Value]) -> Result<Value> {
        match s.kind {
            SubqueryKind::Scalar => {
                if s.call.is_some()
                    && !self.kept_calls.borrow().is_empty()
                    && let Some(v) = self.kept_call(s, row)?
                {
                    return Ok(v);
                }
                let hashed = if !s.params.is_empty() && !self.instrumented() {
                    self.scalar_hashed(s)?
                } else {
                    None
                };
                let rows = match hashed {
                    Some(h) => {
                        let mut key = Vec::with_capacity(h.params.len());
                        let mut null = false;
                        for &i in &h.params {
                            let v = eval(&s.params[i], row, self)?;
                            null |= v.is_null();
                            key.push(v);
                        }
                        Rc::new(if null {
                            Vec::new()
                        } else {
                            h.rows.get(&key).cloned().unwrap_or_default()
                        })
                    }
                    None => self.subquery_rows(s, row, Some(2))?,
                };
                if rows.len() > 1 {
                    return Err(Error::new(
                        code::CARDINALITY_VIOLATION,
                        "more than one row returned by a subquery used as an expression",
                    ));
                }
                Ok(match rows.first() {
                    None => Value::Null,
                    Some(r) if r.len() == 1 => r[0].clone(),
                    Some(r) => Value::Record(Arc::new(r.clone())),
                })
            }
            SubqueryKind::Exists => {
                if !s.params.is_empty()
                    && !self.instrumented()
                    && let Some(h) = self.exists_hashed(s)?
                {
                    let mut key = Vec::with_capacity(h.params.len());
                    for &i in &h.params {
                        let v = eval(&s.params[i], row, self)?;
                        if v.is_null() {
                            return Ok(Value::Bool(false));
                        }
                        key.push(v);
                    }
                    return Ok(Value::Bool(h.keys.contains(&key)));
                }
                let rows = self.subquery_rows(s, row, Some(1))?;
                Ok(Value::Bool(!rows.is_empty()))
            }
            SubqueryKind::Array { nested } => {
                let rows = self.subquery_rows(s, row, None)?;
                let elem = s.ty.elem().cloned().unwrap_or(DataType::Text);
                let items = rows.iter().map(|r| r.first().unwrap_or(&Value::Null));
                let array = if nested {
                    let mut array = ArrayValue::empty(elem);
                    for v in items {
                        array.accumulate_array(v)?;
                    }
                    array
                } else {
                    ArrayValue::from_vec(elem, items.cloned().collect())
                };
                Ok(Value::Array(Arc::new(array)))
            }
            SubqueryKind::Any | SubqueryKind::All | SubqueryKind::RowCompare => {
                let all = s.kind == SubqueryKind::All;
                // A row comparison's one row (NULL without one), compared as by ANY.
                let one = if s.kind == SubqueryKind::RowCompare {
                    let rows = self.subquery_rows(s, row, Some(2))?;
                    if rows.len() > 1 {
                        return Err(Error::new(
                            code::CARDINALITY_VIOLATION,
                            "more than one row returned by a subquery used as an expression",
                        ));
                    }
                    if rows.is_empty() {
                        return Ok(Value::Null);
                    }
                    Some(rows)
                } else {
                    None
                };
                // The subquery's rows first: over none the left side is never evaluated
                // (ExecHashSubPlan's empty table, ExecScanSubPlan's no row to test), so what
                // fails in it doesn't fail the comparison.
                let listed = one.is_none();
                if listed && let Some(rows) = self.rows_in_turn(s)? {
                    return self.any_in_turn(s, row, &rows, all);
                }
                let rows = match one {
                    Some(rows) => rows,
                    None => self.subquery_rows(s, row, None)?,
                };
                if rows.is_empty() {
                    return Ok(Value::Bool(all));
                }
                let mut left = Vec::with_capacity(s.left.len());
                for l in &s.left {
                    left.push(eval(l, row, self)?);
                }
                if listed
                    && !all
                    && let Some(h) = self.any_hashed(s, row)?
                {
                    // (array_op's answers over rows: a NULL, NULL; a match, true.)
                    let x = &left[0];
                    return Ok(if h.empty {
                        Value::Bool(false)
                    } else if x.is_null() {
                        Value::Null
                    } else if h.set.contains(x) {
                        Value::Bool(true)
                    } else if h.null {
                        Value::Null
                    } else {
                        Value::Bool(false)
                    });
                }
                if s.left.len() == 1 {
                    let items: Vec<Value> = rows.iter().map(|r| r[0].clone()).collect();
                    return array_op(&left[0], &items, &s.ops[0], &s.left[0].ty(), all, self);
                }
                // Row comparison: (a, b) IN (SELECT x, y ...); `<>` is true where any column
                // differs, an ordering operator compares the rows column by column
                // (RowCompareExpr).
                let ordering = matches!(s.ops[0].name, "<" | "<=" | ">" | ">=");
                let differs = s.ops[0].name == "<>";
                let mut saw_null = false;
                for r in rows.iter() {
                    if ordering || differs {
                        let res = self.row_compare(s, &left, r, ordering)?;
                        match (res, all) {
                            (Some(true), false) => return Ok(Value::Bool(true)),
                            (Some(false), true) => return Ok(Value::Bool(false)),
                            (None, _) => saw_null = true,
                            _ => {}
                        }
                        continue;
                    }
                    let mut res = Some(true);
                    for (i, op) in s.ops.iter().enumerate() {
                        let (x, y) = (&left[i], &r[i]);
                        if x.is_null() || y.is_null() {
                            res = res.and(None);
                            if res.is_none() {
                                continue;
                            }
                        }
                        match crate::sql::func::call2(
                            op,
                            x.clone(),
                            y.clone(),
                            &s.left[i].ty(),
                            self,
                        )? {
                            Value::Bool(true) => {}
                            Value::Bool(false) => {
                                res = Some(false);
                                break;
                            }
                            _ => res = None,
                        }
                    }
                    match (res, all) {
                        (Some(true), false) => return Ok(Value::Bool(true)),
                        (Some(false), true) => return Ok(Value::Bool(false)),
                        (None, _) => saw_null = true,
                        _ => {}
                    }
                }
                Ok(if saw_null {
                    Value::Null
                } else {
                    Value::Bool(all)
                })
            }
        }
    }
}

thread_local! {
    /// The rows `collect` has returned on this thread: plans run to their end with every row
    /// held.
    static COLLECTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Testing: how many rows `collect` has held and returned on this thread (a node that reads
/// an input as it comes adds none).
#[doc(hidden)]
pub fn rows_collected_for_test() -> usize {
    COLLECTED.with(|n| n.get())
}

/// Run a plan to completion (as a statement of its own when none runs in `ctx`).
pub fn collect(plan: &Arc<Plan>, ctx: &ExecCtx, limit: Option<usize>) -> Result<Vec<Row>> {
    let run = || ctx.statement(|| {
        let mut node = nodes::open_bounded(plan, limit, ctx)?;
        let mut out = Vec::new();
        while let Some(r) = node.next(ctx)? {
            out.push(r);
            if limit.is_some_and(|l| out.len() >= l) {
                // A data-modifying query runs to completion all the same.
                if plan.modifies() {
                    while node.next(ctx)?.is_some() {}
                }
                break;
            }
        }
        COLLECTED.with(|n| n.set(n.get() + out.len()));
        Ok(out)
    });
    // A materialized SQL-function call ends its executor before returning its value.
    if let crate::sql::plan::Plan::Context { frame, .. } = plan.as_ref() {
        ctx.temp_cleanup.statement_framed(ctx, frame.clone(), run)
    } else {
        ctx.temp_cleanup.run(run)
    }
}

/// `collect`'s run of `plan` with its node handed to `f`, which reads the rows as they come
/// (a hashed UNION's arms), none kept.
pub fn for_rows(plan: &Arc<Plan>, ctx: &ExecCtx, f: impl FnOnce(&mut BoxNode) -> Result<()>) -> Result<()> {
    let run = || ctx.statement(|| f(&mut nodes::open_bounded(plan, None, ctx)?));
    if let crate::sql::plan::Plan::Context { frame, .. } = plan.as_ref() {
        ctx.temp_cleanup.statement_framed(ctx, frame.clone(), run)
    } else {
        ctx.temp_cleanup.run(run)
    }
}

/// `collect` with each row dropped as it comes, none kept: EXPLAIN ANALYZE's run (its
/// DestNone receiver; holding the rows, a million-row window's held 55 MB more than its plain
/// run).
pub fn run_discard(plan: &Arc<Plan>, ctx: &ExecCtx) -> Result<()> {
    let run = || ctx.statement(|| {
        let mut node = nodes::open_bounded(plan, None, ctx)?;
        while node.next(ctx)?.is_some() {}
        Ok(())
    });
    if let crate::sql::plan::Plan::Context { frame, .. } = plan.as_ref() {
        ctx.temp_cleanup.statement_framed(ctx, frame.clone(), run)
    } else {
        ctx.temp_cleanup.run(run)
    }
}

/// `collect` (every row) of a prepared statement's plan over `kept`, the tree an earlier
/// execution of the plan ran to its end, restarted rather than opened again when it can be
/// (`Session::kept_tree`). Returns the tree too, run to its end and parked, for the next
/// execution, when it can restart. (Not a SQL function's framed plan, which `collect` gives
/// its context.)
pub fn collect_kept(plan: &Arc<Plan>, kept: Option<BoxNode>, ctx: &ExecCtx) -> Result<(Vec<Row>, Option<BoxNode>)> {
    debug_assert!(!matches!(plan.as_ref(), crate::sql::plan::Plan::Context { .. }));
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = reopen(plan, kept, ctx)?;
        let mut out = Vec::new();
        while let Some(r) = node.next(ctx)? {
            out.push(r);
        }
        Ok((out, keep(node, ctx)))
    }))
}

/// `run_each` over `kept` (`collect_kept`).
pub fn run_each_kept(plan: &Arc<Plan>, kept: Option<BoxNode>, ctx: &ExecCtx, mut f: impl FnMut(Row) -> Result<()>) -> Result<Option<BoxNode>> {
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = reopen(plan, kept, ctx)?;
        while let Some(r) = node.next(ctx)? {
            f(r)?;
        }
        Ok(keep(node, ctx))
    }))
}

/// `run_each_kept`, the rows offered to `f` as their stored values first
/// (`Node::each_picked`), else each as `next` makes it (`f`'s answer to a decoded row is
/// ignored).
pub fn run_each_kept_picked(plan: &Arc<Plan>, kept: Option<BoxNode>, ctx: &ExecCtx, mut f: impl FnMut(Stored<'_>) -> Result<bool>) -> Result<Option<BoxNode>> {
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = reopen(plan, kept, ctx)?;
        // (The rows of a tree that can't, as `run_each_kept` hands them out: `f` called
        // directly.)
        if node.each_picked(&mut f, ctx)?.is_none() {
            while let Some(r) = node.next(ctx)? {
                f(Stored::Row(r))?;
            }
        }
        Ok(keep(node, ctx))
    }))
}

/// A tree run to its end, parked for the next execution when it can restart; else dropped
/// here, where `collect` drops it (what its nodes do as they go, a hash join's temporary
/// space accounted, is the statement's).
fn keep(mut node: BoxNode, ctx: &ExecCtx) -> Option<BoxNode> {
    if !node.restartable(ctx) {
        return None;
    }
    node.park();
    Some(node)
}

/// `collect` of a plan whose rows' columns outside `need` nothing reads (they may be NULL),
/// each row through `f` as it comes (`nodes::Narrow::shrink`).
pub fn collect_need(plan: &Arc<Plan>, need: Option<Vec<bool>>, ctx: &ExecCtx, mut f: impl FnMut(Row) -> Row) -> Result<Vec<Row>> {
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = nodes::open_need(plan, need, ctx)?;
        // (Collected: read to its end.)
        node.read_whole(ctx);
        let mut out = Vec::new();
        while let Some(r) = node.next(ctx)? {
            out.push(f(r));
        }
        Ok(out)
    }))
}

/// Run a query, handing each row to `f` as the executor returns it (a DestReceiver's
/// receiveSlot): the rows before an error have been handed over; an error of `f` ends it.
pub fn run_each(plan: &Arc<Plan>, ctx: &ExecCtx, mut f: impl FnMut(Row) -> Result<()>) -> Result<()> {
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = nodes::open(plan, ctx)?;
        while let Some(r) = node.next(ctx)? {
            f(r)?;
        }
        Ok(())
    }))
}

/// `run_each`, the root's rows offered to `f` as stored first (`Node::each_stored`), else
/// each as `next` makes it (`f`'s answer to a decoded row is ignored).
pub fn run_each_stored(plan: &Arc<Plan>, ctx: &ExecCtx, f: &mut dyn FnMut(Stored<'_>) -> Result<bool>) -> Result<()> {
    ctx.temp_cleanup.run(|| ctx.statement(|| {
        let mut node = nodes::open(plan, ctx)?;
        if node.each_stored(f, ctx)?.is_some() {
            return Ok(());
        }
        while let Some(r) = node.next(ctx)? {
            f(Stored::Row(r))?;
        }
        Ok(())
    }))
}

impl ExecCtx<'_> {
    /// The snapshot table scans read through (None: the latest).
    pub fn snapshot(&self) -> Option<Rc<crate::txn::Snap>> {
        self.snap.borrow().clone()
    }

    /// The command id of the statement running in this context (its snapshot's), which
    /// its writes carry.
    pub fn command_id(&self) -> Option<u32> {
        self.snap.borrow().as_ref().map(|s| s.cid)
    }

    /// Run `f` as a statement (ExecutorStart .. ExecutorEnd): after a
    /// CommandCounterIncrement, with a snapshot of its own (or, in a non-volatile function,
    /// its caller's), so it sees what earlier commands wrote and nothing it writes itself.
    /// Within a statement already running in this context, `f` just runs.
    pub fn statement<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.snap.borrow().is_some() {
            return f();
        }
        self.new_statement(f)
    }

    /// `statement`, even when one runs in this context already (a volatile SQL function's
    /// statements, run in its caller's context).
    pub fn new_statement<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let stable = self.stable_snap.borrow().clone();
        let snap = match stable {
            Some(s) => s,
            None => {
                // (A caller still reading the transaction: run as before, on the latest.)
                let Ok(mut txn) = self.txn.try_borrow_mut() else {
                    return f();
                };
                let cid = txn.next_cid();
                Rc::new(txn.snap_for(cid))
            }
        };
        self.with_snapshot(snap, f)
    }

    /// Run `f` reading through `snap`, its writes stamped with its command id.
    pub fn with_snapshot<T>(
        &self,
        snap: Rc<crate::txn::Snap>,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let cid = snap.cid;
        let Ok(outer_cid) = self.txn.try_borrow_mut().map(|mut t| t.set_write_cid(cid)) else {
            return f();
        };
        let outer = self.snap.replace(Some(snap));
        // A query of its own: its statement triggers and AFTER trigger events are its own.
        let fired = self.stmt_fired.take();
        let trans = self.trans_data.take();
        let queue = self.after_queue.take();
        let running = self.after_running.replace(false);
        let r = crate::catalog::partition::compared(f());
        *self.stmt_fired.borrow_mut() = fired;
        *self.trans_data.borrow_mut() = trans;
        *self.after_queue.borrow_mut() = queue;
        self.after_running.set(running);
        if let Ok(mut t) = self.txn.try_borrow_mut() {
            t.set_write_cid(outer_cid);
        }
        *self.snap.borrow_mut() = outer;
        r
    }

    /// Run `f` as a command after the running statement (CommandCounterIncrement), as the query of a foreign key's
    /// action is: what it writes is that command's, and a row the statement itself wrote is one like any other to it.
    /// Its AFTER trigger events are still the statement's (SPI_execute_snapshot without `fire_triggers`).
    pub fn as_command<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let (snap, cid, outer_cid, had) = {
            let mut t = self.txn.borrow_mut();
            let cid = t.next_cid();
            (Rc::new(t.snap_for(cid)), cid, t.set_write_cid(cid), t.deferred.len())
        };
        let outer = self.snap.replace(Some(snap));
        let r = f();
        let mut t = self.txn.borrow_mut();
        t.set_write_cid(outer_cid);
        // (So are the checks of its deferrable unique keys. One missed would wait for COMMIT.)
        t.deferred.iter_mut().skip(had).filter(|d| d.stmt_cid == Some(cid)).for_each(|d| d.stmt_cid = Some(outer_cid));
        drop(t);
        *self.snap.borrow_mut() = outer;
        r
    }

    /// A routine's next command, run by `f`: in a volatile one it reads what is committed by now
    /// (GetTransactionSnapshot, under READ COMMITTED a new one each time), not the snapshot of the
    /// statement that called the routine, which that goes on with after it.
    pub fn routine_command<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if self.stable_snap.borrow().is_some() {
            return f();
        }
        let kept = {
            // (A caller still reading the transaction: its snapshot.)
            let Ok(mut t) = self.txn.try_borrow_mut() else { return f() };
            t.snapshot_behind().then(|| {
                let kept = (t.id, t.keep_snapshot());
                t.refresh_read_committed_snapshot();
                kept
            })
        };
        let Some(kept) = kept else { return f() };
        let r = f();
        let mut t = self.txn.borrow_mut();
        if t.id == kept.0 {
            t.restore_snapshot(kept.1);
        }
        r
    }

    /// A snapshot for a routine's new command (CommandCounterIncrement first).
    pub fn fresh_snapshot(&self) -> Rc<crate::txn::Snap> {
        let snap = self.routine_command(|| {
            let mut txn = self.txn.borrow_mut();
            let cid = txn.next_cid();
            Ok(Rc::new(txn.snap_for(cid)))
        });
        snap.expect("taking a snapshot can't fail")
    }

    /// A cursor's snapshot for a command of its own, as the transaction reads now (in a non-volatile
    /// function: the calling query's).
    pub fn cursor_snapshot(&self) -> Rc<crate::txn::Snap> {
        if let Some(s) = self.stable_snap.borrow().clone() {
            return s;
        }
        let mut txn = self.txn.borrow_mut();
        let cid = txn.next_cid();
        Rc::new(txn.snap_for(cid))
    }

    /// CommandCounterIncrement between the queries of a statement the rule system made
    /// several of: the next one sees what the earlier ones wrote.
    pub fn next_command(&self) {
        if self.snap.borrow().is_none() || self.stable_snap.borrow().is_some() {
            return;
        }
        let Ok(mut txn) = self.txn.try_borrow_mut() else {
            return;
        };
        let cid = txn.next_cid();
        txn.set_write_cid(cid);
        let snap = Rc::new(txn.snap_for(cid));
        drop(txn);
        *self.snap.borrow_mut() = Some(snap);
        self.stmt_fired.borrow_mut().clear();
        self.trans_data.borrow_mut().clear();
    }

    /// Run `f` (a function's body) with its statements using the calling query's snapshot
    /// (`stable`: a STABLE or IMMUTABLE function) or each their own (VOLATILE).
    pub fn in_function<T>(&self, stable: bool, f: impl FnOnce() -> T) -> T {
        let snap = if stable {
            self.snapshot().or_else(|| self.stable_snap.borrow().clone())
        } else {
            None
        };
        let outer = self.stable_snap.replace(snap);
        let _own = NoTransitions::enter(self);
        let _caller = self.sess.still_uses();
        let r = crate::catalog::partition::apart(f);
        *self.stable_snap.borrow_mut() = outer;
        r
    }
}

/// Keeps the transition tables of the trigger function that is running from what it calls, until dropped.
pub(crate) struct NoTransitions<'a>(&'a RefCell<Vec<Rc<Enr>>>, Vec<Rc<Enr>>);

impl NoTransitions<'_> {
    pub fn enter<'a>(ctx: &'a ExecCtx) -> NoTransitions<'a> {
        NoTransitions(&ctx.enrs, ctx.enrs.take())
    }
}

impl Drop for NoTransitions<'_> {
    fn drop(&mut self) {
        self.0.replace(std::mem::take(&mut self.1));
    }
}

/// Evaluate a list of expressions over a row.
pub fn eval_all(exprs: &[Expr], row: &[Value], ctx: &ExecCtx) -> Result<Row> {
    let mut out = Vec::with_capacity(exprs.len());
    for e in exprs {
        out.push(eval(e, row, ctx)?);
    }
    Ok(out)
}

impl ExecCtx<'_> {
    /// `left op right` over rows: an ordering operator decides at the first column whose
    /// values aren't equal (NULL if a NULL comes first); `<>` is true if any column differs.
    /// Whether the left operands `left` of an ANY sub-select's comparison match its row `right` (None: NULL).
    pub fn any_row(&self, s: &crate::sql::expr::Subquery, left: &[Value], right: &[Value]) -> Result<Option<bool>> {
        let ordering = s.ops.len() > 1 && matches!(s.ops[0].name, "<" | "<=" | ">" | ">=");
        if ordering || s.ops.len() > 1 && s.ops[0].name == "<>" {
            return self.row_compare(s, left, right, ordering);
        }
        let mut res = Some(true);
        for (i, op) in s.ops.iter().enumerate() {
            if left[i].is_null() || right[i].is_null() {
                res = None;
                continue;
            }
            match crate::sql::func::call2(op, left[i].clone(), right[i].clone(), &s.left[i].ty(), self)? {
                Value::Bool(true) => {}
                Value::Bool(false) => return Ok(Some(false)),
                _ => res = None,
            }
        }
        Ok(res)
    }

    fn row_compare(
        &self,
        s: &crate::sql::expr::Subquery,
        left: &[Value],
        right: &[Value],
        ordering: bool,
    ) -> Result<Option<bool>> {
        let n = s.ops.len();
        let call = |i: usize, x: &Value, y: &Value| -> Result<Option<bool>> {
            Ok(
                match crate::sql::func::call2(&s.ops[i], x.clone(), y.clone(), &s.left[i].ty(), self)? {
                    Value::Bool(b) => Some(b),
                    _ => None,
                },
            )
        };
        if !ordering {
            // `<>`: any column differing; NULL if none does but a NULL leaves it open.
            let mut unknown = false;
            for i in 0..n {
                match call(i, &left[i], &right[i])? {
                    Some(true) => return Ok(Some(true)),
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            return Ok(if unknown { None } else { Some(false) });
        }
        for i in 0..n {
            let (x, y) = (&left[i], &right[i]);
            if x.is_null() || y.is_null() {
                return Ok(None);
            }
            if i + 1 == n {
                return call(i, x, y);
            }
            let (xy, yx) = (call(i, x, y)?, call(i, y, x)?);
            match (xy, yx) {
                (Some(a), Some(b)) if a == b => continue,
                (Some(a), Some(_)) => return Ok(Some(a)),
                _ => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// `stmt_fired`'s insert: false when `f` was there already.
pub(crate) fn note_fired(fired: &mut smallvec::SmallVec<[(u32, u16); 4]>, f: (u32, u16)) -> bool {
    if fired.contains(&f) {
        return false;
    }
    fired.push(f);
    true
}
