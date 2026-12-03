//! The node's merge budget: the threads and memory its shards' merges take, shared fairly by
//! the people paying for them, their projects, clusters and shards.
//!
//! **Threads.** A shard with merges to do runs one of them on a thread of its own: its *own*
//! thread. At most [`MergeLimits::own`] shards hold one at once, node-wide; a shard past that
//! waits its turn (below). Merges beside a shard's own one each take an *extra* thread from the
//! node's pool ([`MergeLimits::pool`]) for their duration, up to [`MergeLimits::per_shard`]
//! merges per shard. When the own merge ends first, one of the extras becomes the own one and its
//! pool thread goes back at once. A merge's own fan-out (BP reordering's and HNSW graph building's
//! threads) beyond the one it runs on is borrowed from the pool the same way, so the node never
//! runs more than `own + pool` merge threads; a merge on an extra thread fans out to none.
//! Elasticsearch 9.1 runs every shard's merges on one node pool of as many threads as
//! processors; roll's default `own + pool` is the same count, and quiet tenants keep a thread
//! of their own while it isn't contended.
//!
//! **The fairness rule.** Merging shards form a tree: payer (the person a cluster counts
//! toward: its owner, else who made it in a project), tenant (its project, else the person),
//! cluster, shard. A pool of `P` threads is split evenly at each level among the children with a
//! merge running, rounding up: with `T` payers merging, one may hold at most `⌈P / T⌉` pool
//! threads; of those a project with `C` merging siblings at most `⌈⌈P / T⌉ / C⌉`, and so on down
//! to the shard. A person with many projects or clusters gets no more than a person with one. A
//! share is checked when a merge (or a fan-out) starts, never taken away while it runs: when
//! another payer starts merging, the shares shrink and the busy payer's extra threads stop after
//! their current merge, so a newcomer waits at most one merge. Own threads past
//! [`MergeLimits::own`] go to waiting shards by the same tree: the one whose payer holds the
//! fewest own threads first, then in arrival order.
//!
//! **Memory.** Before a merge starts it reserves what it may hold ([`merge_bytes`]): BP's
//! forward index (up to its RAM budget, 512 MiB) and BP's per-document arrays when it reorders,
//! up to 64 MiB in each of the writer's spill streams that grow side by side, and the doc maps.
//! A merge on an extra thread starts only while every running merge's reservation and its own fit
//! in [`MergeLimits::memory`]; a shard's own merge and a forced merge always start, and count. The
//! shard reports what its running merges reserve ([`crate::shard::ShardStats::merges_memory_bytes`]),
//! which a node adds to the cluster's resident memory against its memory budget.
//!
//! **Forced merges** (`_forcemerge`) run on the request's thread, at most [`MergeLimits::forced`]
//! at once per node (Elasticsearch's `force_merge` pool), and borrow their fan-out from the pool.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};

/// What a node's merges may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeLimits {
    /// Pool threads: extra merges and merges' fan-out.
    pub pool: usize,
    /// Shards merging at once (one own thread each).
    pub own: usize,
    /// Merges one shard runs at once (`index.merge.scheduler.max_thread_count`).
    pub per_shard: usize,
    /// Bytes running merges may reserve before an extra merge waits.
    pub memory: usize,
    /// Forced merges running at once.
    pub forced: usize,
}

impl MergeLimits {
    /// For a node with `cores` processors: `cores / 2` pool threads and the rest as own threads
    /// (`cores` merge threads in all, as Elasticsearch 9.1's merge pool), at most
    /// `clamp(cores / 2, 1, 4)` merges per shard (Elasticsearch's `max_thread_count` default),
    /// `max(1, cores / 8)` forced merges (its `force_merge` pool), and no memory limit.
    pub fn for_cores(cores: usize) -> MergeLimits {
        let cores = cores.max(1);
        MergeLimits { pool: cores / 2, own: cores - cores / 2, per_shard: (cores / 2).clamp(1, 4), memory: usize::MAX, forced: (cores / 8).max(1) }
    }

    /// [`MergeLimits::for_cores`] with the processors this process may run on.
    pub fn for_node() -> MergeLimits {
        MergeLimits::for_cores(crate::search::pool::cores())
    }
}

/// Wakes a shard waiting for an own thread.
pub(crate) type Wake = Box<dyn FnOnce() + Send>;

/// The node's merge budget ([module docs](self)).
pub struct MergeBudget {
    limits: MergeLimits,
    tree: Mutex<Tree>,
    forced_free: Condvar,
}

impl std::fmt::Debug for MergeBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let t = self.tree.lock();
        f.debug_struct("MergeBudget")
            .field("limits", &self.limits)
            .field("merging", &t.root.merging)
            .field("lent", &t.root.extra)
            .field("reserved", &t.reserved)
            .field("waiting", &t.waiting.len())
            .finish()
    }
}

#[derive(Default)]
struct Tree {
    root: Level,
    /// Bytes running merges reserved.
    reserved: usize,
    /// Forced merges running.
    forcing: usize,
    /// Shards waiting for an own thread, in arrival order.
    waiting: Vec<(Arc<[Arc<str>]>, Wake)>,
}

/// One level of the tree: what merges under it now.
#[derive(Debug, Default)]
struct Level {
    /// Shards under it holding an own thread.
    merging: usize,
    /// Pool threads held under it.
    extra: usize,
    children: HashMap<Arc<str>, Level>,
}

impl Level {
    fn prune(&mut self) {
        self.children.retain(|_, c| c.merging > 0 || c.extra > 0);
    }
}

/// Applies `f` to every level on `path`, root first, then drops emptied children.
fn walk(level: &mut Level, path: &[Arc<str>], f: &mut impl FnMut(&mut Level)) {
    f(level);
    if let Some((k, rest)) = path.split_first() {
        walk(level.children.entry(k.clone()).or_default(), rest, f);
        level.prune();
    }
}

impl MergeBudget {
    pub fn new(limits: MergeLimits) -> Arc<MergeBudget> {
        let limits = MergeLimits { per_shard: limits.per_shard.max(1), own: limits.own.max(1), forced: limits.forced.max(1), ..limits };
        Arc::new(MergeBudget { limits, tree: Mutex::new(Tree::default()), forced_free: Condvar::new() })
    }

    pub fn limits(&self) -> MergeLimits {
        self.limits
    }

    /// The most merges one shard runs at once ([`crate::ShardConfig::merge_threads`]).
    pub fn per_shard(&self) -> usize {
        self.limits.per_shard
    }

    /// Pool threads lent now.
    pub fn lent(&self) -> usize {
        self.tree.lock().root.extra
    }

    /// Shards holding an own thread now.
    pub fn merging(&self) -> usize {
        self.tree.lock().root.merging
    }

    /// Bytes running merges reserved.
    pub fn reserved(&self) -> usize {
        self.tree.lock().reserved
    }

    /// Shards waiting for an own thread.
    pub fn waiting(&self) -> usize {
        self.tree.lock().waiting.len()
    }

    /// A shard's place in the tree, `[payer, tenant, cluster, shard]` (any depth works; each key
    /// is unique among its siblings).
    pub fn share(self: &Arc<Self>, path: impl IntoIterator<Item = impl Into<Arc<str>>>) -> MergeShare {
        MergeShare { budget: self.clone(), path: path.into_iter().map(Into::into).collect() }
    }
}

/// One shard's handle on the node's [`MergeBudget`].
#[derive(Clone)]
pub struct MergeShare {
    budget: Arc<MergeBudget>,
    path: Arc<[Arc<str>]>,
}

impl std::fmt::Debug for MergeShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MergeShare").field("path", &self.path).finish()
    }
}

impl MergeShare {
    pub fn budget(&self) -> &Arc<MergeBudget> {
        &self.budget
    }

    /// Whether every level's fair share has room for one more pool thread for this shard (one
    /// that holds no own thread yet counts as merging).
    fn fits(&self, tree: &Tree) -> bool {
        let pool = self.budget.limits.pool;
        if tree.root.extra >= pool {
            return false;
        }
        let mut share = pool;
        let mut level = Some(&tree.root);
        for k in self.path.iter() {
            let Some(l) = level else { return true };
            let child = l.children.get(k);
            let joining = child.is_none_or(|c| c.merging == 0);
            let active = l.children.values().filter(|c| c.merging > 0).count() + usize::from(joining);
            share = share.div_ceil(active);
            if child.is_some_and(|c| c.extra >= share) {
                return false;
            }
            level = child;
        }
        true
    }

    /// Whether [`MergeShare::try_take`] of `bytes` would succeed now.
    pub(crate) fn would_lend(&self, bytes: usize) -> bool {
        let t = self.budget.tree.lock();
        self.fits(&t) && t.reserved.saturating_add(bytes) <= self.budget.limits.memory
    }

    /// Takes an own thread for the shard, or queues it to be woken (`wake`) when one frees.
    pub(crate) fn try_enter(&self, wake: impl FnOnce() + Send + 'static) -> bool {
        let mut t = self.budget.tree.lock();
        if t.root.merging >= self.budget.limits.own {
            if !t.waiting.iter().any(|(p, _)| *p == self.path) {
                t.waiting.push((self.path.clone(), Box::new(wake)));
            }
            return false;
        }
        t.waiting.retain(|(p, _)| *p != self.path);
        walk(&mut t.root, &self.path, &mut |l| l.merging += 1);
        true
    }

    /// Gives the shard's own thread back; returns a waiting shard to wake (call it with no lock
    /// held: it starts that shard's merges).
    #[must_use]
    pub(crate) fn leave(&self) -> Option<Wake> {
        let mut t = self.budget.tree.lock();
        walk(&mut t.root, &self.path, &mut |l| l.merging -= 1);
        if t.waiting.is_empty() || t.root.merging >= self.budget.limits.own {
            return None;
        }
        // The waiter whose payer holds the fewest own threads; the earliest among equals.
        let held = |p: &Arc<[Arc<str>]>| p.first().and_then(|k| t.root.children.get(k)).map_or(0, |c| c.merging);
        let i = (0..t.waiting.len()).min_by_key(|&i| (held(&t.waiting[i].0), i))?;
        Some(t.waiting.remove(i).1)
    }

    /// No longer waits for an own thread (the shard stopped merging).
    pub(crate) fn forget(&self) {
        self.budget.tree.lock().waiting.retain(|(p, _)| *p != self.path);
    }

    /// Takes a pool thread and reserves `bytes` for an extra merge, if the pool, every level's
    /// share and the memory limit allow both.
    pub(crate) fn try_take(&self, bytes: usize) -> bool {
        let mut t = self.budget.tree.lock();
        if !self.fits(&t) || t.reserved.saturating_add(bytes) > self.budget.limits.memory {
            return false;
        }
        t.reserved += bytes;
        walk(&mut t.root, &self.path, &mut |l| l.extra += 1);
        true
    }

    /// Borrows up to `n` pool threads for a merge's fan-out, as far as the shares allow.
    pub(crate) fn borrow(&self, n: usize) -> usize {
        let mut t = self.budget.tree.lock();
        let mut got = 0;
        while got < n && self.fits(&t) {
            walk(&mut t.root, &self.path, &mut |l| l.extra += 1);
            got += 1;
        }
        got
    }

    /// Gives back `n` pool threads.
    pub(crate) fn give(&self, n: usize) {
        if n > 0 {
            walk(&mut self.budget.tree.lock().root, &self.path, &mut |l| l.extra -= n);
        }
    }

    /// Reserves `bytes` whatever the limit (an own or forced merge).
    pub(crate) fn reserve(&self, bytes: usize) {
        let mut t = self.budget.tree.lock();
        t.reserved = t.reserved.saturating_add(bytes);
    }

    pub(crate) fn release(&self, bytes: usize) {
        let mut t = self.budget.tree.lock();
        t.reserved = t.reserved.saturating_sub(bytes);
    }

    /// Waits for a forced-merge slot; held until the permit drops.
    pub(crate) fn forced_permit(&self) -> ForcedPermit {
        let mut t = self.budget.tree.lock();
        while t.forcing >= self.budget.limits.forced {
            self.budget.forced_free.wait(&mut t);
        }
        t.forcing += 1;
        ForcedPermit(self.budget.clone())
    }
}

/// A running forced merge's slot ([`MergeShare::forced_permit`]).
pub(crate) struct ForcedPermit(Arc<MergeBudget>);

impl Drop for ForcedPermit {
    fn drop(&mut self) {
        self.0.tree.lock().forcing -= 1;
        self.0.forced_free.notify_one();
    }
}

/// Spill streams a segment writer grows side by side (a field's positions, payloads, term
/// metadata and term index, plus a points field's leaves).
pub const SPILL_STREAMS: usize = 5;

/// What one merge may hold in memory: `docs` and `bytes` are its inputs' (deleted docs
/// included), `bp_ram` BP's RAM budget when it reorders, `spill` the bytes each spill stream
/// keeps in memory.
///
/// - BP: its forward index (at most `bp_ram`), and per document its unit and offset arrays and
///   the bias scratch (about 28 bytes).
/// - The writer: each spill stream holds at most `spill` and never more than the data it
///   writes (`bytes` in all), and the doc maps of the merge and of a reordering (16 bytes a
///   document).
pub fn merge_bytes(docs: u64, bytes: u64, bp_ram: Option<usize>, spill: usize) -> usize {
    let docs = usize::try_from(docs).unwrap_or(usize::MAX);
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    let bp = bp_ram.map_or(0, |ram| ram.saturating_add(docs.saturating_mul(28)));
    let writer = SPILL_STREAMS.saturating_mul(spill).min(bytes).saturating_add(docs.saturating_mul(16));
    bp.saturating_add(writer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(pool: usize, own: usize, memory: usize) -> Arc<MergeBudget> {
        MergeBudget::new(MergeLimits { pool, own, per_shard: 4, memory, forced: 1 })
    }

    fn shard(b: &Arc<MergeBudget>, payer: &str, cluster: &str, shard: &str) -> MergeShare {
        b.share([payer, payer, cluster, shard])
    }

    fn enter(s: &MergeShare) {
        assert!(s.try_enter(|| {}));
    }

    /// Takes pool threads until refused; returns how many it got.
    fn take_all(s: &MergeShare) -> usize {
        let mut n = 0;
        while s.try_take(0) {
            n += 1;
        }
        n
    }

    #[test]
    fn sized_from_cores() {
        let l = MergeLimits::for_cores(8);
        assert_eq!((l.pool, l.own, l.per_shard, l.forced), (4, 4, 4, 1));
        let l = MergeLimits::for_cores(1);
        assert_eq!((l.pool, l.own, l.per_shard, l.forced), (0, 1, 1, 1));
        let l = MergeLimits::for_cores(64);
        assert_eq!((l.pool, l.own, l.per_shard, l.forced), (32, 32, 4, 8));
    }

    #[test]
    fn one_payer_alone_takes_the_whole_pool_and_no_more() {
        let b = budget(4, 8, usize::MAX);
        let s = shard(&b, "p1", "c1", "s0");
        enter(&s);
        assert_eq!(take_all(&s), 4);
        assert_eq!(b.lent(), 4);
        s.give(4);
        assert!(s.leave().is_none());
        assert_eq!((b.lent(), b.merging()), (0, 0));
        assert!(b.tree.lock().root.children.is_empty(), "nothing left in the tree");
    }

    #[test]
    fn a_second_payer_gets_its_share_once_the_first_gives_back() {
        let b = budget(4, 8, usize::MAX);
        let a = shard(&b, "p1", "c1", "s0");
        enter(&a);
        assert_eq!(take_all(&a), 4);
        // A second payer starts merging: the pool is lent out, so it runs on its own thread
        // only, and the first payer's share is now 2.
        let z = shard(&b, "p2", "c1", "s0");
        enter(&z);
        assert!(!z.try_take(0));
        a.give(1);
        assert!(!a.try_take(0), "3 held, over a share of 2");
        a.give(1);
        assert!(!a.try_take(0), "2 held: at its share");
        assert!(z.try_take(0) && z.try_take(0));
        assert!(!z.try_take(0), "the second payer stops at its share too");
        assert_eq!(b.lent(), 4);
    }

    #[test]
    fn many_projects_of_one_person_get_one_persons_share() {
        let b = budget(6, 16, usize::MAX);
        let mut busy = Vec::new();
        for p in 0..5 {
            // One person, five projects with a cluster each.
            let s = b.share(["usr_noisy".to_string(), format!("prj_{p}"), "c".into(), "s0".into()]);
            enter(&s);
            busy.push(s);
        }
        let quiet = shard(&b, "usr_quiet", "c0", "s0");
        enter(&quiet);
        let noisy: usize = busy.iter().map(take_all).sum();
        assert_eq!(noisy, 3, "two people merging: the noisy one's five projects share 3");
        assert_eq!(take_all(&quiet), 3);
        assert_eq!(b.lent(), 6);
    }

    #[test]
    fn shares_split_across_clusters_and_shards() {
        let b = budget(8, 8, usize::MAX);
        let s1 = shard(&b, "p", "c1", "s0");
        let s2 = shard(&b, "p", "c1", "s1");
        let s3 = shard(&b, "p", "c2", "s0");
        for s in [&s1, &s2, &s3] {
            enter(s);
        }
        // The payer's 8 split 4 / 4 across its clusters; c1's 4 split 2 / 2 across its shards.
        assert_eq!(take_all(&s1), 2);
        assert_eq!(take_all(&s2), 2);
        assert_eq!(take_all(&s3), 4);
    }

    #[test]
    fn a_shard_about_to_merge_counts_as_merging() {
        let b = budget(4, 8, usize::MAX);
        let a = shard(&b, "p1", "c1", "s0");
        enter(&a);
        assert!(a.try_take(0) && a.try_take(0));
        assert!(a.would_lend(0), "alone, its share is the whole pool");
        let z = shard(&b, "p2", "c1", "s0");
        assert!(z.would_lend(0));
        enter(&z);
        assert!(!a.would_lend(0), "two payers merging: 2 is the first one's share");
        assert!(z.would_lend(0));
    }

    #[test]
    fn fan_out_is_borrowed_within_the_share() {
        let b = budget(4, 8, usize::MAX);
        let a = shard(&b, "p1", "c1", "s0");
        let z = shard(&b, "p2", "c1", "s0");
        enter(&a);
        enter(&z);
        assert_eq!(a.borrow(7), 2, "BP's fan-out stops at the payer's share");
        assert_eq!(z.borrow(7), 2);
        assert_eq!(a.borrow(7), 0);
        a.give(2);
        z.give(2);
        assert_eq!(b.lent(), 0);
    }

    #[test]
    fn extra_merges_wait_for_memory_and_own_merges_count() {
        let b = budget(4, 8, 100);
        let a = shard(&b, "p", "c", "s0");
        enter(&a);
        a.reserve(70); // its own merge: counted, never refused
        assert!(!a.try_take(40), "70 + 40 is past the limit");
        assert!(a.try_take(30));
        assert_eq!((b.reserved(), b.lent()), (100, 1));
        a.reserve(50);
        assert_eq!(b.reserved(), 150, "an own merge starts past the limit");
        a.release(150);
        a.give(1);
        assert_eq!(b.reserved(), 0);
    }

    #[test]
    fn own_threads_past_the_cap_go_to_the_payer_holding_fewest() {
        let b = budget(0, 2, usize::MAX);
        let woke = Arc::new(Mutex::new(Vec::new()));
        let wake = |name: &'static str| {
            let w = woke.clone();
            move || w.lock().push(name)
        };
        let a1 = shard(&b, "busy", "c1", "s0");
        let a2 = shard(&b, "busy", "c2", "s0");
        enter(&a1);
        enter(&a2);
        let a3 = shard(&b, "busy", "c3", "s0");
        let q = shard(&b, "quiet", "c1", "s0");
        assert!(!a3.try_enter(wake("busy-c3")), "the node's own threads are all held");
        assert!(!q.try_enter(wake("quiet")));
        assert_eq!(b.waiting(), 2);
        // A busy shard ends: the quiet payer holds none, so it goes first though it came later.
        a1.leave().expect("a waiter")();
        assert_eq!(*woke.lock(), ["quiet"]);
        enter(&q);
        a2.leave().expect("a waiter")();
        assert_eq!(*woke.lock(), ["quiet", "busy-c3"]);
        assert_eq!(b.waiting(), 0);
    }

    #[test]
    fn an_empty_pool_lends_nothing() {
        let b = budget(0, 1, usize::MAX);
        let s = shard(&b, "p", "c", "s");
        enter(&s);
        assert!(!s.try_take(0));
        assert!(!s.would_lend(0));
        assert_eq!(s.borrow(7), 0);
    }

    #[test]
    fn merge_bytes_is_bounded_by_its_parts() {
        // A small merge reserves about its own size, not 5 streams of 64 MiB.
        assert_eq!(merge_bytes(1000, 100_000, None, 64 << 20), 100_000 + 16_000);
        // A BP-sized one: the forward index, its arrays, the streams and the doc maps.
        let docs = 1u64 << 18;
        assert_eq!(merge_bytes(docs, 10 << 30, Some(512 << 20), 64 << 20), (512 << 20) + ((5 * 64) << 20) + 44 * (1 << 18));
    }
}
