//! What one ES|QL query holds in memory, charged to the circuit breakers as it is built.
//!
//! Elasticsearch charges every block of a query's pages to the `request` breaker through its
//! `BlockFactory` (aggregation hashes and states through `BigArrays`, as `<reused_arrays>`), and
//! releases each when the block is closed; past the limit the query fails with a
//! `circuit_breaking_exception` (429). roll does the same per structure: a [`Memory`] is the
//! query's account (one per request, [`Memory::for_query`]), and each page of rows, group table,
//! aggregate state, sort buffer, join table and result table holds a [`Held`] sized from what it
//! allocated (vector capacities times element sizes, string capacities, never a factor of the
//! bytes read), grown as the structure grows and released when it drops. Whatever is still held
//! when the account drops (the result table, kept until the response is built) is released then,
//! so a query that fails or is cancelled gives everything back.
//!
//! Each charge goes to the cluster's `request` breaker, whose limit a tenant sets
//! (`indices.breaker.request.limit`) up to the operator's maximum, and through it to the node's
//! budget ([`crate::breaker`]), which only the operator sets: either one refuses a charge past
//! its limit.

use super::value::{Acc, V};
use crate::error::EsResult;
use parking_lot::Mutex;
use search_aggs::memory::MemoryBudget;
use search_codec::automaton::steps;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Elasticsearch's label for what ES|QL's operators allocate (`BigArrays`).
pub const REUSED_ARRAYS: &str = "<reused_arrays>";
/// Elasticsearch's label for pages of values read from the source (`ValuesSourceReaderOperator`).
pub const LOAD_BLOCKS: &str = "load blocks";

/// How often a structure that grows row by row settles its charge: every this many bytes.
const SETTLE_BYTES: usize = 64 * 1024;

/// One query's memory account (cheap to clone: every clone is the same account).
#[derive(Clone, Default)]
pub struct Memory(Option<Arc<Account>>);

struct Account {
    request: Arc<MemoryBudget>,
    /// Everything charged through this account and not yet released.
    held: AtomicU64,
    /// The steps the query's patterns have left.
    steps: Mutex<u64>,
}

impl Drop for Account {
    fn drop(&mut self) {
        self.request.release(*self.held.get_mut());
    }
}

impl Memory {
    /// An account charging `request` (and its parent, the node's budget).
    pub fn new(request: Arc<MemoryBudget>) -> Memory {
        Memory(Some(Arc::new(Account { request, held: AtomicU64::new(0), steps: Mutex::new(steps::REQUEST) })))
    }

    /// The account of a query on `cluster`: its `request` breaker, limit brought up to date.
    pub fn for_query(cluster: &crate::cluster::Cluster) -> Memory {
        let st = cluster.state();
        Memory::new(cluster.breakers.request(cluster, &st))
    }

    /// Bytes this account holds now.
    pub fn used(&self) -> u64 {
        self.0.as_ref().map_or(0, |a| a.held.load(Ordering::Relaxed))
    }

    fn reserve(&self, bytes: u64, label: &str) -> EsResult<()> {
        let Some(a) = &self.0 else { return Ok(()) };
        if bytes == 0 {
            return Ok(());
        }
        a.request.reserve(bytes, label).map_err(crate::search::aggs::agg_error)?;
        a.held.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }

    fn release(&self, bytes: u64) {
        let Some(a) = &self.0 else { return };
        if bytes == 0 {
            return;
        }
        a.held.fetch_sub(bytes, Ordering::Relaxed);
        a.request.release(bytes);
    }

    /// Gives back `bytes` of what results kept on the account hold, once their rows moved into
    /// another table that is charged on its own (`FORK` branches, subqueries).
    pub fn give_back(&self, bytes: usize) {
        if let Some(a) = &self.0 {
            let bytes = (bytes as u64).min(a.held.load(Ordering::Relaxed));
            self.release(bytes);
        }
    }

    /// Runs `f` with the automata it builds charged to the query's breaker
    /// ([`crate::breaker::charging_automata`]) and to the steps all of the query's share.
    pub fn charging_automata<T>(&self, f: impl FnOnce() -> T) -> EsResult<T> {
        match &self.0 {
            Some(a) => crate::breaker::charging_automata(|| a.request.clone(), || steps::within(&mut a.steps.lock(), f)),
            None => Ok(steps::within(&mut { steps::REQUEST }, f)),
        }
    }

    /// A structure of `bytes`, charged under `label` until the [`Held`] drops.
    pub fn hold(&self, bytes: usize, label: &'static str) -> EsResult<Held> {
        let mut h = Held { mem: self.clone(), bytes: 0, label };
        h.set(bytes)?;
        Ok(h)
    }
}

/// One structure's charge, released when dropped.
pub struct Held {
    mem: Memory,
    bytes: u64,
    label: &'static str,
}

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held").field("bytes", &self.bytes).field("label", &self.label).finish_non_exhaustive()
    }
}

impl Held {
    /// Brings the charge to `total` bytes: more is charged (and may break), less is released.
    pub fn set(&mut self, total: usize) -> EsResult<()> {
        let total = total as u64;
        if total > self.bytes {
            self.mem.reserve(total - self.bytes, self.label)?;
        } else {
            self.mem.release(self.bytes - total);
        }
        self.bytes = total;
        Ok(())
    }

    /// Charges `more` bytes.
    pub fn grow(&mut self, more: usize) -> EsResult<()> {
        self.set(self.bytes as usize + more)
    }

    /// Leaves the charge on the account until the query ends (a result handed up and out).
    pub fn keep(mut self) {
        self.bytes = 0;
    }

    /// Takes over what `t` charged on the same account, settling it first.
    pub fn absorb(&mut self, mut t: Tally) -> EsResult<()> {
        t.settle()?;
        self.bytes += std::mem::take(&mut t.held.bytes);
        Ok(())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.mem.release(self.bytes);
    }
}

/// A charge that grows in small steps (a group table, a join's lookup map), settled with the
/// budgets every [`SETTLE_BYTES`] so the hot loop only adds.
pub struct Tally {
    held: Held,
    pending: usize,
}

impl Tally {
    pub fn new(mem: &Memory) -> EsResult<Tally> {
        Ok(Tally { held: mem.hold(0, REUSED_ARRAYS)?, pending: 0 })
    }

    /// A new tally on the same account.
    pub fn fresh(&self) -> EsResult<Tally> {
        Tally::new(&self.held.mem)
    }

    /// Adds `bytes`, charged at the next [`Tally::check`] or [`Tally::settle`].
    #[inline]
    pub fn note(&mut self, bytes: usize) {
        self.pending += bytes;
    }

    /// Charges what was added once enough has piled up.
    #[inline]
    pub fn check(&mut self) -> EsResult<()> {
        if self.pending >= SETTLE_BYTES {
            self.settle()?;
        }
        Ok(())
    }

    #[inline]
    pub fn add(&mut self, bytes: usize) -> EsResult<()> {
        self.note(bytes);
        self.check()
    }

    /// Charges what was added since the last settling.
    pub fn settle(&mut self) -> EsResult<()> {
        self.held.grow(std::mem::take(&mut self.pending))
    }

    /// Settles, then leaves the charge on the account until the query ends.
    pub fn keep(mut self) -> EsResult<()> {
        self.settle()?;
        self.held.keep();
        Ok(())
    }
}

/// Rows being built one at a time (a join's or an expansion's output, an `INLINE STATS`
/// table): [`Growth::track`] after each push charges what the new rows hold.
pub struct Growth {
    tally: Tally,
    counted: usize,
}

impl Growth {
    pub fn new(mem: &Memory) -> EsResult<Growth> {
        Ok(Growth { tally: Tally::new(mem)?, counted: 0 })
    }

    /// Counts the rows of `out` added since the last call.
    #[inline]
    pub fn track(&mut self, out: &[Vec<V>]) -> EsResult<()> {
        if out.len() > self.counted {
            let bytes = out[self.counted..].iter().map(row_bytes).sum::<usize>();
            self.counted = out.len();
            self.tally.add(bytes)?;
        }
        Ok(())
    }

    /// Takes over a page's charge for rows now kept (`len` of them in all), so they aren't
    /// measured again.
    pub fn take_page(&mut self, mut page: Held, len: usize) {
        self.tally.held.bytes += std::mem::take(&mut page.bytes);
        self.counted = len;
    }

    /// Leaves what the rows hold on the account until the query ends.
    pub fn keep(self) -> EsResult<()> {
        self.tally.keep()
    }

    /// The rows' whole charge, settled, for whoever keeps the rows (no walk to measure them).
    pub fn into_held(mut self) -> EsResult<Held> {
        self.tally.settle()?;
        Ok(self.tally.held)
    }
}

/// What a value holds outside the row's slot for it (inlined where rows are measured; only a
/// multi-value goes out of line).
#[inline]
pub fn value_heap(v: &V) -> usize {
    match v {
        V::Str(s) | V::Ip(s) => s.capacity(),
        V::Multi(vs) => multi_heap(vs),
        _ => 0,
    }
}

#[inline(never)]
fn multi_heap(vs: &Vec<V>) -> usize {
    vs.capacity() * size_of::<V>() + vs.iter().map(value_heap).sum::<usize>()
}

/// What a row holds: its vector and its values.
#[inline]
pub fn row_bytes(r: &Vec<V>) -> usize {
    size_of::<Vec<V>>() + r.capacity() * size_of::<V>() + r.iter().map(value_heap).sum::<usize>()
}

/// What a page or table of rows holds.
pub fn rows_bytes(rows: &Vec<Vec<V>>) -> usize {
    (rows.capacity() - rows.len()) * size_of::<Vec<V>>() + rows.iter().map(row_bytes).sum::<usize>()
}

/// What an aggregate state holds outside its slot; O(1), so it can be read around every value
/// added (states that keep values count their strings as they take them).
#[inline]
pub fn acc_heap(a: &Acc) -> usize {
    match a {
        Acc::Values { index, chain, out, heap } => out.capacity() * size_of::<V>() + index.capacity() * (size_of::<(u64, u32)>() + 1) + chain.capacity() * size_of::<u32>() + heap,
        Acc::Top { buf, heap, .. } | Acc::Sample { buf, heap, .. } => buf.capacity() * size_of::<V>() + heap,
        Acc::Quantile(d) => size_of::<search_aggs::metrics::tdigest::TDigest>() + d.heap_bytes(),
        Acc::Points(points) => points.capacity() * size_of::<(i64, V)>(),
        Acc::Distinct { hll, .. } => size_of::<search_aggs::metrics::cardinality::Hll>() + hll.heap_bytes(),
        Acc::MinMax(Some(v)) | Acc::Edge { v: Some(v), .. } => value_heap(v),
        _ => 0,
    }
}

/// What `a`'s result holds outside its slot, from the state, before it is made: the values a
/// state keeps (`VALUES`, `TOP`, `SAMPLE`, `FIRST`/`LAST`, `MIN`/`MAX`) are handed out as copies;
/// every other result is a number.
#[inline]
pub fn acc_result_heap(a: &Acc) -> usize {
    match a {
        Acc::Values { out, heap, .. } => out.len() * size_of::<V>() + heap,
        Acc::Top { buf, heap, .. } | Acc::Sample { buf, heap, .. } => buf.len() * size_of::<V>() + heap,
        Acc::MinMax(Some(v)) | Acc::Edge { v: Some(v), .. } => value_heap(v),
        _ => 0,
    }
}

/// Whether adding to `a` can grow it.
#[inline]
pub fn acc_grows(a: &Acc) -> bool {
    matches!(a, Acc::Values { .. } | Acc::Top { .. } | Acc::Sample { .. } | Acc::Quantile(_) | Acc::Points(_) | Acc::Distinct { .. } | Acc::MinMax(_) | Acc::Edge { .. })
}

pub use crate::breaker::json_bytes;

/// What a value's text takes once rendered (JSON string or text cell).
fn text_len(v: &V) -> usize {
    match v {
        V::Str(s) | V::Ip(s) => s.len(),
        V::Multi(vs) => vs.iter().map(text_len).sum::<usize>() + vs.len(),
        V::Null => 4,
        _ => 24,
    }
}

/// What the response's `values` tree for `t` will hold, from the table, before it is built.
pub fn json_estimate(t: &super::exec::Table) -> usize {
    let node = size_of::<crate::json::Value>();
    fn value(v: &V, node: usize) -> usize {
        node + match v {
            V::Str(s) | V::Ip(s) => s.len(),
            V::Date(_) => 24,
            V::Multi(vs) => vs.iter().map(|x| value(x, node)).sum::<usize>(),
            _ => 0,
        }
    }
    (t.rows.len() + t.cols.len()) * node + t.rows.iter().flat_map(|r| r.iter()).map(|v| value(v, node)).sum::<usize>()
}

/// What rendering `t` as text, CSV or TSV holds: every cell's string, then the body.
pub fn text_estimate(t: &super::exec::Table) -> usize {
    t.rows.iter().map(|r| size_of::<Vec<String>>() + r.iter().map(|v| size_of::<String>() + 2 * text_len(v)).sum::<usize>()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_budgets_and_release() {
        let node = MemoryBudget::new(1000);
        let request = MemoryBudget::with_parent(1 << 20, Some(node.clone()));
        let mem = Memory::new(request.clone());
        let mut h = mem.hold(600, REUSED_ARRAYS).unwrap();
        let e = h.grow(600).unwrap_err();
        assert_eq!((e.status, &*e.kind), (429, "circuit_breaking_exception"));
        assert_eq!((request.used(), node.used()), (600, 600), "a refused charge leaves neither budget holding it");
        mem.hold(100, REUSED_ARRAYS).unwrap().keep();
        drop(h);
        assert_eq!((request.used(), node.used()), (100, 100));
        drop(mem);
        assert_eq!((request.used(), node.used()), (0, 0), "what was kept goes back when the query ends");
    }

    #[test]
    fn the_patterns_of_a_query_share_their_steps() {
        use search_codec::automaton::{dfa::DEFAULT_WORK_LIMIT, regexp};
        let mem = Memory::new(MemoryBudget::new(1 << 20));
        let steps = || mem.0.as_ref().unwrap().steps.lock();
        let compile = || mem.charging_automata(|| regexp::compile("(logs|metrics)-.*", regexp::ALL, false, DEFAULT_WORK_LIMIT)).unwrap();
        assert!(compile().is_ok());
        let one = steps::REQUEST - *steps();
        assert!(one > 0);
        assert!(compile().is_ok());
        assert_eq!(*steps(), steps::REQUEST - 2 * one);
        *steps() = one - 1;
        assert!(compile().is_err());
    }
}
