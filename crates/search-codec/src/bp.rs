//! Recursive graph bisection ("BP") doc reordering, as in Lucene's `BPIndexReorderer`
//! (Dhulipala et al., *Compressing Graphs and Indexes with Recursive Graph Bisection*, with the
//! simulated-annealing stop rule of Mackenzie et al., *Tradeoff Options for Bipartite Graph
//! Partitioning*).
//!
//! Docs that share terms are moved next to each other, which shrinks doc-id gaps (smaller
//! postings) and clusters matches into fewer blocks (better block-max pruning) — the biggest
//! single win measured by search benchmarks after block-max scoring. It runs when merging
//! segments without an index sort:
//!
//! 1. Build a forward index (unit → ids of its terms) over the inverted fields, keeping terms
//!    whose doc freq is in `[min_doc_freq, max_doc_freq_ratio * max_doc]` (rare terms do not
//!    help and frequent ones cost the most). It is built unit-major in two passes over the
//!    postings: the first counts each unit's kept postings, the second writes every kept term's
//!    id into its units' rows. That is one `u32` per kept posting plus an offset per unit, and
//!    the postings of kept terms are read twice. When the kept postings would exceed
//!    `ram_budget_bytes` (4 bytes each) the segment is left as is, so the budget bounds the
//!    forward index.
//! 2. Split the units in two halves. Each iteration computes every unit's bias
//!    `Σ log2(df_right(t)) - log2(df_left(t))` over its terms (negative: drawn to the left), and
//!    if the most right-leaning unit on the left and the most left-leaning unit on the right
//!    differ by more than the iteration number, moves the lowest-bias half to the left (a
//!    linear-time selection) and updates the two doc-freq tables for the units that changed side.
//! 3. Recurse into both halves (each sorted by doc id first, keeping locality for ties) until
//!    partitions are smaller than `min_partition_size`. The top levels run on separate threads,
//!    each with its own doc-freq tables, which are cleared by touching only the terms of the
//!    partition.
//!
//! A unit is one doc, or with `parents` (nested documents) one block: the child docs followed by
//! their parent. Blocks move as a whole, so block joins keep working after reordering.
//!
//! The result is a [`DocMap`] to apply with [`RemappedSource`](crate::RemappedSource).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::NO_MORE_DOCS;
use crate::error::{Result, invalid};
use crate::source::{DocMap, SegmentSource};

/// BP parameters (Lucene's defaults).
#[derive(Clone, Debug)]
pub struct BpOptions {
    /// Ignore terms in fewer docs than this.
    pub min_doc_freq: u32,
    /// Ignore terms in more than this fraction of docs.
    pub max_doc_freq_ratio: f32,
    /// Stop recursing below this many units.
    pub min_partition_size: usize,
    /// Swap iterations per bisection.
    pub max_iters: usize,
    /// Fields to use (`None`: every inverted field).
    pub fields: Option<Vec<u32>>,
    /// Threads for the top levels of the recursion.
    pub threads: usize,
    /// Memory the forward index's term ids may use, 4 bytes a kept posting (a bound); larger
    /// segments are not reordered.
    pub ram_budget_bytes: usize,
    /// Set, the reordering stops at its next check (building the forward index, each bisection
    /// and each swap iteration) and returns `None`: Lucene's `OneMerge.checkAborted`.
    pub abort: Option<Arc<AtomicBool>>,
    /// Set when the reordering returns `None` because its forward index wouldn't fit
    /// `ram_budget_bytes` (the segment is then written in its merge order).
    pub over_budget: Option<Arc<AtomicBool>>,
    /// Nested documents: a bitset (`max_doc` bits, little-endian words) of parent docs. Each
    /// parent and the non-parent docs right before it form a block that is never split. Docs
    /// after the last parent form a final block.
    pub parents: Option<Vec<u64>>,
}

impl Default for BpOptions {
    fn default() -> BpOptions {
        BpOptions {
            min_doc_freq: 4096,
            max_doc_freq_ratio: 1.0,
            min_partition_size: 32,
            max_iters: 20,
            fields: None,
            threads: std::thread::available_parallelism().map_or(1, |n| n.get()).min(8),
            ram_budget_bytes: 768 << 20,
            parents: None,
            abort: None,
            over_budget: None,
        }
    }
}

/// Unit → term ids, in compressed sparse row form, plus the doc range of every unit.
struct Forward {
    /// `u32`: the kept postings are at most `u32::MAX` (BP leaves a larger segment as is).
    offsets: Vec<u32>,
    terms: Vec<u32>,
    num_terms: usize,
    /// `unit_start[u]..unit_start[u + 1]` are the docs of unit `u`.
    unit_start: Vec<u32>,
}

impl Forward {
    #[inline]
    fn terms(&self, unit: u32) -> &[u32] {
        let u = unit as usize;
        &self.terms[self.offsets[u] as usize..self.offsets[u + 1] as usize]
    }

    fn num_units(&self) -> usize {
        self.unit_start.len() - 1
    }
}

/// Unit boundaries: one unit per doc, or one per parent block.
fn unit_starts(max_doc: u32, parents: Option<&[u64]>) -> Result<Vec<u32>> {
    let Some(bits) = parents else {
        return Ok((0..=max_doc).collect());
    };
    if bits.len() < (max_doc as usize).div_ceil(64) {
        return Err(invalid("parents bitset is shorter than max_doc"));
    }
    let mut starts = vec![0u32];
    for d in 0..max_doc {
        if bits[(d >> 6) as usize] >> (d & 63) & 1 != 0 {
            starts.push(d + 1);
        }
    }
    if *starts.last().unwrap() != max_doc {
        starts.push(max_doc);
    }
    Ok(starts)
}

/// `None` when the forward index would exceed the RAM budget.
///
/// Pass one reads every term's postings, keeps the terms whose doc freq is in range, and counts
/// each unit's kept postings; pass two reads the kept terms' postings again and writes the term
/// ids straight into each unit's row. A unit's row lists its terms in term order (a unit of
/// several docs lists a term once per doc that holds it), as a term-major list transposed would.
fn build_forward(src: &dyn SegmentSource, opts: &BpOptions) -> Result<Option<Forward>> {
    let max_doc = src.max_doc();
    let unit_start = unit_starts(max_doc, opts.parents.as_deref())?;
    let units = unit_start.len() - 1;
    let mut unit_of = Vec::new();
    if units != max_doc as usize {
        unit_of = vec![0u32; max_doc as usize];
        for u in 0..units {
            unit_of[unit_start[u] as usize..unit_start[u + 1] as usize].fill(u as u32);
        }
    }
    let unit = |d: u32| if unit_of.is_empty() { d } else { unit_of[d as usize] };
    let min_df = u64::from(opts.min_doc_freq);
    let max_df = ((opts.max_doc_freq_ratio as f64 * max_doc as f64) as u64).max(1);
    let fields: Vec<u32> = src
        .field_infos()
        .iter()
        .filter(|f| f.index.is_indexed() && opts.fields.as_ref().is_none_or(|fs| fs.contains(&f.number)))
        .map(|f| f.number)
        .collect();
    // Pass one: `offsets[u + 1]` counts unit `u`'s kept postings; `kept` holds each kept term's
    // place among the terms the iterator returns, and its doc freq.
    let budget = (opts.ram_budget_bytes as u64).min(4 * u64::from(u32::MAX));
    let mut offsets = vec![0u32; units + 1];
    let mut kept: Vec<(u64, u32)> = Vec::new();
    let mut scratch: Vec<u32> = Vec::new();
    let (mut seen, mut total) = (0u64, 0u64);
    for &field in &fields {
        let Some(mut terms) = src.terms_docs_only(field)? else { continue };
        while terms.next_term_min_doc_freq(min_df)?.is_some() {
            scratch.clear();
            let p = terms.postings()?;
            // Postings strictly increase, so a term holds at most `max_doc` and so does `scratch`.
            let mut next = 0u32;
            loop {
                let d = p.next_doc();
                if d == NO_MORE_DOCS {
                    break;
                }
                if d < next || d >= max_doc {
                    return Err(invalid(format!("postings doc {d} out of order or >= max_doc {max_doc}")));
                }
                next = d + 1;
                scratch.push(unit(d));
            }
            if aborted(opts) {
                return Ok(None);
            }
            let df = scratch.len() as u64;
            if df >= min_df && df <= max_df {
                total += df;
                if total.saturating_mul(4) > budget {
                    return Ok(over_budget(opts));
                }
                for &u in &scratch {
                    offsets[u as usize + 1] += 1;
                }
                kept.push((seen, df as u32));
            }
            seen += 1;
        }
    }
    drop(scratch);
    // `offsets[u + 1]` becomes unit `u`'s start, the cursor pass two moves to its end; `ends[u]`
    // is that end (unit `u + 1`'s start), so a row never runs into the next one.
    let mut sum = 0u32;
    for o in &mut offsets[1..] {
        (*o, sum) = (sum, sum + *o);
    }
    let ends: Vec<u32> = offsets[2..].iter().copied().chain(std::iter::once(total as u32)).collect();
    let changed = || invalid("BP: a merge's postings changed between the forward index's passes");
    let mut terms_out = vec![0u32; total as usize];
    let (mut at_term, mut next_kept, mut t) = (0u64, 0usize, 0u32);
    for &field in &fields {
        let Some(mut terms) = src.terms_docs_only(field)? else { continue };
        while terms.next_term_min_doc_freq(min_df)?.is_some() {
            let here = at_term;
            at_term += 1;
            let Some(&(_, df)) = kept.get(next_kept).filter(|k| k.0 == here) else { continue };
            next_kept += 1;
            let p = terms.postings()?;
            let mut n = 0u32;
            loop {
                let d = p.next_doc();
                if d == NO_MORE_DOCS {
                    break;
                }
                if d >= max_doc {
                    return Err(invalid(format!("postings doc {d} >= max_doc {max_doc}")));
                }
                let u = unit(d) as usize;
                let at = offsets[u + 1];
                if at >= ends[u] {
                    return Err(changed());
                }
                terms_out[at as usize] = t;
                offsets[u + 1] = at + 1;
                n += 1;
            }
            if n != df {
                return Err(changed());
            }
            if aborted(opts) {
                return Ok(None);
            }
            t += 1;
        }
    }
    // No row ran past its end and the kept postings add up, so every row is exactly full.
    if at_term != seen || next_kept != kept.len() || offsets[units] as u64 != total {
        return Err(changed());
    }
    Ok(Some(Forward { offsets, terms: terms_out, num_terms: t as usize, unit_start }))
}

/// A forward index past the budget: reported, and no reordering.
fn over_budget<T>(opts: &BpOptions) -> Option<T> {
    if let Some(f) = &opts.over_budget {
        f.store(true, Ordering::Relaxed);
    }
    None
}

fn aborted(opts: &BpOptions) -> bool {
    opts.abort.as_ref().is_some_and(|a| a.load(Ordering::Relaxed))
}

/// `log2` with 8 bits of mantissa precision (Lucene's `fastLog2`); `log2(0)` is taken as 0.
struct Log2 {
    table: [f32; 256],
}

impl Log2 {
    fn new() -> Log2 {
        let mut table = [0f32; 256];
        for (i, t) in table.iter_mut().enumerate() {
            *t = (1.0 + i as f64 / 256.0).log2() as f32;
        }
        Log2 { table }
    }

    #[inline]
    fn get(&self, i: u32) -> f32 {
        if i == 0 {
            return 0.0;
        }
        let floor = 31 - i.leading_zeros();
        let idx = ((i << (31 - floor)) << 1 >> 24) as usize;
        floor as f32 + self.table[idx]
    }
}

/// Computes a BP reordering of `src`'s docs; `None` when there is nothing to gain (too few docs,
/// no qualifying terms, or a forward index over the RAM budget).
pub fn bp_reorder(src: &dyn SegmentSource, opts: &BpOptions) -> Result<Option<DocMap>> {
    let max_doc = src.max_doc();
    let min_part = opts.min_partition_size.max(1);
    if (max_doc as usize) < min_part * 2 {
        return Ok(None);
    }
    let Some(fwd) = build_forward(src, opts)? else {
        return Ok(None);
    };
    if fwd.num_terms == 0 || fwd.num_units() < min_part * 2 {
        return Ok(None);
    }
    let mut units: Vec<u32> = (0..fwd.num_units() as u32).collect();
    let depth_threads = opts.threads.max(1).next_power_of_two().trailing_zeros() as usize;
    let ctx = Ctx { fwd: &fwd, opts, min_part, log2: Log2::new() };
    let mut bufs = Bufs::new(fwd.num_terms);
    ctx.bisect(&mut units, &mut bufs, depth_threads);
    drop(bufs);
    if aborted(opts) || units.iter().enumerate().all(|(i, &u)| i as u32 == u) {
        return Ok(None);
    }
    // The term ids and offsets go before the doc map is built: BP's peak stays the bisection's.
    let Forward { unit_start, .. } = fwd;
    let mut new_to_old = Vec::with_capacity(max_doc as usize);
    for &u in &units {
        new_to_old.extend(unit_start[u as usize]..unit_start[u as usize + 1]);
    }
    Ok(Some(DocMap::from_new_to_old(new_to_old, max_doc)?))
}

/// Per-thread scratch: doc freqs of both halves, every term's gain and the bias array.
struct Bufs {
    left: Vec<u32>,
    right: Vec<u32>,
    /// `log2(right[t]) - log2(left[t])`, kept current for the terms of the partition being
    /// split: a unit's bias is then one load per term instead of two logarithms, and a term's
    /// gain changes only when a unit holding it moves (far fewer postings than a bias pass
    /// reads). The bias sums the very same `f32` differences in the same order, so the
    /// reordering is bit-identical to computing them in place.
    gain: Vec<f32>,
    /// (bias, unit, position before the move)
    biases: Vec<(f32, u32, u32)>,
}

impl Bufs {
    fn new(num_terms: usize) -> Bufs {
        Bufs { left: vec![0; num_terms], right: vec![0; num_terms], gain: vec![0.0; num_terms], biases: Vec::new() }
    }
}

struct Ctx<'a> {
    fwd: &'a Forward,
    opts: &'a BpOptions,
    min_part: usize,
    log2: Log2,
}

impl Ctx<'_> {
    fn bisect(&self, units: &mut [u32], bufs: &mut Bufs, parallel_levels: usize) {
        if units.len() < self.min_part * 2 || aborted(self.opts) {
            return;
        }
        self.partition(units, bufs);
        let mid = units.len() / 2;
        let (l, r) = units.split_at_mut(mid);
        l.sort_unstable();
        r.sort_unstable();
        if parallel_levels > 0 && l.len() > 4096 {
            // Each half's thread sizes its own bias scratch to its half: this one, sized for the
            // whole partition, goes, so all threads together hold one scratch's worth of units.
            bufs.biases = Vec::new();
            std::thread::scope(|s| {
                s.spawn(|| {
                    let mut own = Bufs::new(self.fwd.num_terms);
                    self.bisect(l, &mut own, parallel_levels - 1);
                });
                self.bisect(r, bufs, parallel_levels - 1);
            });
        } else {
            self.bisect(l, bufs, 0);
            self.bisect(r, bufs, 0);
        }
    }

    /// Moves units between the two halves of `units` to minimize the log-gap cost.
    fn partition(&self, units: &mut [u32], bufs: &mut Bufs) {
        let fwd = self.fwd;
        let mid = units.len() / 2;
        let Bufs { left, right, gain, biases } = bufs;
        let log2 = &self.log2;
        for &u in &units[..mid] {
            for &t in fwd.terms(u) {
                left[t as usize] += 1;
            }
        }
        for &u in &units[mid..] {
            for &t in fwd.terms(u) {
                right[t as usize] += 1;
            }
        }
        for &u in units.iter() {
            for &t in fwd.terms(u) {
                let t = t as usize;
                gain[t] = log2.get(right[t]) - log2.get(left[t]);
            }
        }
        for iter in 0..self.opts.max_iters {
            if aborted(self.opts) {
                break;
            }
            biases.clear();
            // Exactly the partition's length: doubling would hold up to twice it (the merge's
            // reservation counts 12 bytes a unit of bias scratch, all threads together).
            biases.reserve_exact(units.len());
            let (mut max_left, mut min_right) = (f32::NEG_INFINITY, f32::INFINITY);
            for (i, &u) in units.iter().enumerate() {
                let mut b = 0f32;
                for &t in fwd.terms(u) {
                    b += gain[t as usize];
                }
                if i < mid {
                    max_left = max_left.max(b);
                } else {
                    min_right = min_right.min(b);
                }
                biases.push((b, u, i as u32));
            }
            if max_left - min_right <= iter as f32 {
                break;
            }
            biases.select_nth_unstable_by(mid, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            for (i, &(_, u, was)) in biases.iter().enumerate() {
                let (now_left, was_left) = (i < mid, (was as usize) < mid);
                if now_left != was_left {
                    for &t in fwd.terms(u) {
                        let t = t as usize;
                        let (l, r) = if was_left { (left[t] - 1, right[t] + 1) } else { (left[t] + 1, right[t] - 1) };
                        left[t] = l;
                        right[t] = r;
                        gain[t] = log2.get(r) - log2.get(l);
                    }
                }
                units[i] = u;
            }
        }
        // Clear only what this partition touched.
        for &u in units.iter() {
            for &t in fwd.terms(u) {
                left[t as usize] = 0;
                right[t as usize] = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_log2_is_close() {
        let l = Log2::new();
        assert_eq!(l.get(0), 0.0);
        assert_eq!(l.get(1), 0.0);
        for i in [2u32, 3, 7, 100, 4097, 1 << 20, u32::MAX] {
            let want = (i as f64).log2() as f32;
            assert!((l.get(i) - want).abs() < 0.01, "{i}: {} vs {want}", l.get(i));
        }
        for i in 1..5000u32 {
            assert!(l.get(i + 1) >= l.get(i));
        }
    }

    #[test]
    fn units_follow_parent_blocks() {
        let mut bits = vec![0u64; 1];
        for p in [2u32, 3, 7] {
            bits[0] |= 1 << p;
        }
        assert_eq!(unit_starts(10, Some(&bits)).unwrap(), vec![0, 3, 4, 8, 10]);
        assert_eq!(unit_starts(8, Some(&bits)).unwrap(), vec![0, 3, 4, 8]);
        assert_eq!(unit_starts(3, None).unwrap(), vec![0, 1, 2, 3]);
        assert!(unit_starts(100, Some(&bits)).is_err());
    }

    /// The bisection as first written: both logarithms of every term of every unit on every
    /// iteration, no kept gains.
    fn reference_bisect(fwd: &Forward, opts: &BpOptions, log2: &Log2, units: &mut [u32]) {
        if units.len() < opts.min_partition_size * 2 {
            return;
        }
        let (mut left, mut right) = (vec![0u32; fwd.num_terms], vec![0u32; fwd.num_terms]);
        let mid = units.len() / 2;
        for (i, &u) in units.iter().enumerate() {
            for &t in fwd.terms(u) {
                if i < mid { left[t as usize] += 1 } else { right[t as usize] += 1 }
            }
        }
        for iter in 0..opts.max_iters {
            let mut biases = Vec::new();
            let (mut max_left, mut min_right) = (f32::NEG_INFINITY, f32::INFINITY);
            for (i, &u) in units.iter().enumerate() {
                let mut b = 0f32;
                for &t in fwd.terms(u) {
                    b += log2.get(right[t as usize]) - log2.get(left[t as usize]);
                }
                if i < mid { max_left = max_left.max(b) } else { min_right = min_right.min(b) }
                biases.push((b, u, i as u32));
            }
            if max_left - min_right <= iter as f32 {
                break;
            }
            biases.select_nth_unstable_by(mid, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            for (i, &(_, u, was)) in biases.iter().enumerate() {
                if (i < mid) != ((was as usize) < mid) {
                    for &t in fwd.terms(u) {
                        let t = t as usize;
                        if (was as usize) < mid { (left[t], right[t]) = (left[t] - 1, right[t] + 1) } else { (left[t], right[t]) = (left[t] + 1, right[t] - 1) }
                    }
                }
                units[i] = u;
            }
        }
        let (l, r) = units.split_at_mut(mid);
        l.sort_unstable();
        r.sort_unstable();
        reference_bisect(fwd, opts, log2, l);
        reference_bisect(fwd, opts, log2, r);
    }

    /// One indexed field per entry of `fields`, each a list of `(term, docs)` in term order.
    struct Fixture {
        max_doc: u32,
        fields: Vec<Vec<(Vec<u8>, Vec<u32>)>>,
    }

    struct FixtureTerms<'a> {
        terms: &'a [(Vec<u8>, Vec<u32>)],
        next: usize,
        postings: FixturePostings<'a>,
    }

    struct FixturePostings<'a> {
        docs: &'a [u32],
        at: usize,
    }

    impl crate::source::PostingsSource for FixturePostings<'_> {
        fn next_doc(&mut self) -> u32 {
            let d = self.docs.get(self.at).copied().unwrap_or(NO_MORE_DOCS);
            self.at += 1;
            d
        }
        fn freq(&mut self) -> u32 {
            1
        }
        fn next_position(&mut self) -> u32 {
            0
        }
    }

    impl crate::source::TermsSource for FixtureTerms<'_> {
        fn next_term(&mut self) -> Result<Option<&[u8]>> {
            let Some((term, docs)) = self.terms.get(self.next) else { return Ok(None) };
            self.next += 1;
            self.postings = FixturePostings { docs, at: 0 };
            Ok(Some(term))
        }
        fn postings(&mut self) -> Result<&mut dyn crate::source::PostingsSource> {
            Ok(&mut self.postings)
        }
    }

    impl SegmentSource for Fixture {
        fn segment_id(&self) -> [u8; 16] {
            [0; 16]
        }
        fn max_doc(&self) -> u32 {
            self.max_doc
        }
        fn field_infos(&self) -> Vec<crate::info::FieldInfo> {
            (0..self.fields.len() as u32)
                .map(|n| crate::info::FieldInfo { index: crate::info::IndexOptions::Docs, ..crate::info::FieldInfo::new(n, format!("f{n}")) })
                .collect()
        }
        fn terms(&self, field: u32) -> Result<Option<Box<dyn crate::source::TermsSource + '_>>> {
            Ok(self.fields.get(field as usize).map(|terms| -> Box<dyn crate::source::TermsSource + '_> {
                Box::new(FixtureTerms { terms, next: 0, postings: FixturePostings { docs: &[], at: 0 } })
            }))
        }
        fn norms(&self, _: u32) -> Result<Option<crate::source::NormsIter<'_>>> {
            Ok(None)
        }
        fn doc_values(&self, _: u32) -> Result<Option<crate::source::DocValuesSource<'_>>> {
            Ok(None)
        }
        fn points(&self, _: u32) -> Result<Option<Box<dyn crate::source::BytesSource + '_>>> {
            Ok(None)
        }
        fn vectors(&self, _: u32) -> Result<Option<Box<dyn crate::source::BytesSource + '_>>> {
            Ok(None)
        }
        fn stored(&self, _: u32, _: &mut Vec<u8>) -> Result<()> {
            Ok(())
        }
    }

    /// The forward index as first built: a term-major list of units, transposed (8 bytes a
    /// kept posting).
    fn reference_forward(src: &dyn SegmentSource, opts: &BpOptions) -> Forward {
        let max_doc = src.max_doc();
        let unit_start = unit_starts(max_doc, opts.parents.as_deref()).unwrap();
        let units = unit_start.len() - 1;
        let mut unit_of = vec![0u32; max_doc as usize];
        for u in 0..units {
            unit_of[unit_start[u] as usize..unit_start[u + 1] as usize].fill(u as u32);
        }
        let max_df = ((opts.max_doc_freq_ratio as f64 * max_doc as f64) as u64).max(1);
        let (mut flat, mut term_ends) = (Vec::new(), Vec::new());
        for f in src.field_infos() {
            let mut terms = src.terms_docs_only(f.number).unwrap().unwrap();
            while terms.next_term_min_doc_freq(u64::from(opts.min_doc_freq)).unwrap().is_some() {
                let p = terms.postings().unwrap();
                let start = flat.len();
                loop {
                    let d = p.next_doc();
                    if d == NO_MORE_DOCS {
                        break;
                    }
                    flat.push(unit_of[d as usize]);
                }
                let df = (flat.len() - start) as u64;
                if df >= opts.min_doc_freq as u64 && df <= max_df { term_ends.push(flat.len()) } else { flat.truncate(start) }
            }
        }
        let mut offsets = vec![0u32; units + 1];
        for &u in &flat {
            offsets[u as usize + 1] += 1;
        }
        for i in 0..units {
            offsets[i + 1] += offsets[i];
        }
        let mut fill = offsets.clone();
        let mut terms = vec![0u32; flat.len()];
        let mut start = 0;
        for (t, &end) in term_ends.iter().enumerate() {
            for &u in &flat[start..end] {
                terms[fill[u as usize] as usize] = t as u32;
                fill[u as usize] += 1;
            }
            start = end;
        }
        Forward { offsets, terms, num_terms: term_ends.len(), unit_start }
    }

    /// The two-pass forward index is the transposed one, entry for entry, so BP's permutation
    /// is the same; it needs exactly 4 bytes a kept posting, and one byte less is over budget.
    #[test]
    fn the_two_pass_forward_index_is_the_transposed_one() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let max_doc = 6000u32;
        // Two topics, interleaved; some terms too rare to keep, one in every doc.
        let fields: Vec<Vec<(Vec<u8>, Vec<u32>)>> = (0..2)
            .map(|f: u64| {
                (0..40u32)
                    .map(|t| {
                        let docs = (0..max_doc)
                            .filter(|&d| match t {
                                0 => true,
                                1..=5 => next(400) == 0,
                                _ => (d % 2 == t % 2) && next(4 + f) == 0,
                            })
                            .collect();
                        (format!("t{t:02}").into_bytes(), docs)
                    })
                    .collect()
            })
            .collect();
        let src = Fixture { max_doc, fields };
        let mut parents = vec![0u64; (max_doc as usize).div_ceil(64)];
        for d in 0..max_doc {
            if next(3) == 0 {
                parents[(d >> 6) as usize] |= 1 << (d & 63);
            }
        }
        for (parents, ratio) in [(None, 1.0f32), (None, 0.9), (Some(parents), 1.0)] {
            let opts = BpOptions { min_doc_freq: 64, max_doc_freq_ratio: ratio, parents, threads: 1, ..BpOptions::default() };
            let want = reference_forward(&src, &opts);
            let got = build_forward(&src, &opts).unwrap().unwrap();
            assert!(want.num_terms > 30 && want.num_terms < 80, "{} terms kept", want.num_terms);
            assert_eq!((&got.offsets, &got.terms, got.num_terms, &got.unit_start), (&want.offsets, &want.terms, want.num_terms, &want.unit_start));
            // The same permutation: the reference index through the same bisection.
            let mut units: Vec<u32> = (0..want.num_units() as u32).collect();
            let ctx = Ctx { fwd: &want, opts: &opts, min_part: opts.min_partition_size, log2: Log2::new() };
            ctx.bisect(&mut units, &mut Bufs::new(want.num_terms), 0);
            let new_to_old: Vec<u32> = units.iter().flat_map(|&u| want.unit_start[u as usize]..want.unit_start[u as usize + 1]).collect();
            let map = bp_reorder(&src, &opts).unwrap().expect("reordering expected");
            assert_eq!(map, DocMap::from_new_to_old(new_to_old, max_doc).unwrap());
            // The budget: exactly the term ids.
            let flag = Arc::new(AtomicBool::new(false));
            let exact = BpOptions { ram_budget_bytes: 4 * want.terms.len(), over_budget: Some(flag.clone()), ..opts.clone() };
            assert!(build_forward(&src, &exact).unwrap().is_some() && !flag.load(Ordering::Relaxed));
            let short = BpOptions { ram_budget_bytes: 4 * want.terms.len() - 1, ..exact };
            assert!(build_forward(&src, &short).unwrap().is_none() && flag.load(Ordering::Relaxed));
        }
    }

    /// The shard runs BP on a `MergeSource`, whose `next_term_min_doc_freq` skips terms by the
    /// inputs' dictionary doc freqs (deleted docs included) while BP keeps or drops a term by its
    /// live doc freq: pass two must see exactly the terms pass one did. Three inputs, deletes in
    /// one, a term whose dictionary df passes `min_doc_freq` but whose live df doesn't, rare
    /// terms the dictionary skips; then every term dropped, and a single unit.
    #[test]
    fn the_two_pass_forward_index_is_the_transposed_one_on_a_merge_with_deletes() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let per = 3000u32;
        let min_doc_freq = 600u32;
        let mut readers = Vec::new();
        for seg in 0..3u32 {
            let fields: Vec<Vec<(Vec<u8>, Vec<u32>)>> = (0..2u64)
                .map(|f| {
                    let mut terms: Vec<(Vec<u8>, Vec<u32>)> = (0..30u32)
                        .map(|t| {
                            let docs = (0..per)
                                .filter(|&d| match t {
                                    0 => true,
                                    1..=5 => next(400) == 0,
                                    _ => (d % 2 == t % 2) && next(4 + f) == 0,
                                })
                                .collect();
                            (format!("t{t:02}").into_bytes(), docs)
                        })
                        .collect();
                    // Only in input 0, in its first 700 docs: dictionary df 700 >= 600, live df
                    // 350 after input 0's deletes.
                    if seg == 0 {
                        terms.push((b"zedge".to_vec(), (0..700).collect()));
                    }
                    terms
                })
                .collect();
            let fx = Fixture { max_doc: per, fields };
            let mut out = Vec::new();
            crate::write_segment_with(&fx, &mut out, &crate::WriteOptions { vector_threads: 1, ..crate::WriteOptions::default() }).unwrap();
            readers.push(crate::SegmentReader::open(crate::Slice::from(out)).unwrap());
        }
        let mut live = crate::LiveDocs::all_live(per);
        for d in (0..per).step_by(2) {
            live.delete(d);
        }
        let inputs = readers
            .iter()
            .enumerate()
            .map(|(i, r)| crate::MergeInput { reader: r.clone(), live: (i == 0).then(|| Arc::new(live.clone())) })
            .collect();
        let ms = crate::MergeSource::new(inputs, [3; 16]).unwrap();
        for ratio in [1.0f32, 0.9] {
            let opts = BpOptions { min_doc_freq, max_doc_freq_ratio: ratio, threads: 1, ..BpOptions::default() };
            let want = reference_forward(&ms, &opts);
            let got = build_forward(&ms, &opts).unwrap().unwrap();
            assert!(want.num_terms > 10, "{} terms kept", want.num_terms);
            assert_eq!((&got.offsets, &got.terms, got.num_terms, &got.unit_start), (&want.offsets, &want.terms, want.num_terms, &want.unit_start));
        }
        // Every term dropped: an empty forward index, and no reordering.
        let none = BpOptions { min_doc_freq: 1 << 20, threads: 1, ..BpOptions::default() };
        let f = build_forward(&ms, &none).unwrap().unwrap();
        assert_eq!((f.num_terms, f.terms.len()), (0, 0));
        assert!(f.offsets.iter().all(|&o| o == 0));
        assert!(bp_reorder(&ms, &none).unwrap().is_none());
        // One unit (the last doc is the only parent): built, and nothing to reorder.
        let max_doc = crate::source::SegmentSource::max_doc(&ms);
        let mut parents = vec![0u64; (max_doc as usize).div_ceil(64)];
        parents[((max_doc - 1) >> 6) as usize] |= 1 << ((max_doc - 1) & 63);
        let one = BpOptions { min_doc_freq, parents: Some(parents), threads: 1, ..BpOptions::default() };
        let f = build_forward(&ms, &one).unwrap().unwrap();
        assert_eq!(f.num_units(), 1);
        assert_eq!(f.offsets[1] as usize, f.terms.len());
        assert!(f.terms.windows(2).all(|w| w[0] <= w[1]), "a unit's row lists its terms in term order");
        assert!(bp_reorder(&ms, &one).unwrap().is_none());
    }

    #[test]
    fn kept_gains_reorder_exactly_like_recomputed_logarithms() {
        // Splitmix64: deterministic without a dev-dependency.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        for (units, num_terms, threads) in [(70usize, 5usize, 1usize), (1000, 60, 1), (9000, 300, 4), (20_000, 1500, 8)] {
            let mut offsets = vec![0u32];
            let mut terms = Vec::new();
            for _ in 0..units {
                // Skewed term choice: low ids are frequent, so halves really trade units.
                let n = 1 + next() % 24;
                let mut ts: Vec<u32> = (0..n).map(|_| ((next() % num_terms as u64) * (next() % num_terms as u64) / num_terms as u64) as u32).collect();
                ts.sort_unstable();
                ts.dedup();
                terms.extend(ts);
                offsets.push(terms.len() as u32);
            }
            let fwd = Forward { offsets, terms, num_terms, unit_start: (0..=units as u32).collect() };
            let opts = BpOptions { threads, ..BpOptions::default() };
            let ctx = Ctx { fwd: &fwd, opts: &opts, min_part: opts.min_partition_size, log2: Log2::new() };
            let mut got: Vec<u32> = (0..units as u32).collect();
            ctx.bisect(&mut got, &mut Bufs::new(num_terms), threads.next_power_of_two().trailing_zeros() as usize);
            let mut want: Vec<u32> = (0..units as u32).collect();
            reference_bisect(&fwd, &opts, &ctx.log2, &mut want);
            assert_eq!(got, want, "{units} units, {num_terms} terms");
            assert!(got.iter().enumerate().any(|(i, &u)| i as u32 != u), "nothing moved: the case tests nothing");
        }
    }
}
