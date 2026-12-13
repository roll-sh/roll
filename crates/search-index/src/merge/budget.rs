//! The node's merge budget: the threads and memory its shards' merges take, shared fairly by
//! the people paying for them, their projects, clusters and shards.
//!
//! **Threads.** A shard with merges to do runs one of them on a thread of its own: its *own*
//! thread. At most [`MergeLimits::own`] shards hold one at once, node-wide; a shard past that
//! waits its turn (below). Merges beside a shard's own one each take a *pool* thread from the
//! node's pool ([`MergeLimits::pool`]) for their duration, up to [`MergeLimits::per_shard`]
//! merges per shard; a pool thread takes the shard's smallest queued merge, so the pool turns
//! over quickly and a max-sized merge waits for the own thread. When the own merge ends first,
//! one of the pool merges becomes the own one and its pool thread goes back at once. A merge's
//! fan-out (BP reordering's and HNSW graph building's threads) beyond the one it runs on is
//! borrowed from the pool the same way, and a merge on a pool thread fans out to none. Forced
//! merges run on their request's thread, at most [`MergeLimits::forced`] at once. So a node
//! runs at most `own + pool + forced` merge threads (`cores + max(1, cores / 8)` by default);
//! Elasticsearch 9.1 runs background merges on a pool of `cores` and forced ones on a
//! `force_merge` pool of `max(1, cores / 8)`.
//!
//! **The fairness rule.** Merging shards form a tree: payer (the person a cluster counts
//! toward: its owner, else who made it in a project), tenant (its project, else the person),
//! cluster, shard. A pool of `P` threads is split evenly at each level among the children with a
//! merge running, rounding up: with `T` payers merging, one may hold at most `⌈P / T⌉` pool
//! threads; of those a project with `C` merging siblings at most `⌈⌈P / T⌉ / C⌉`, and so on down
//! to the shard. A person with many projects or clusters gets no more than a person with one. A
//! share is checked when a merge (or a fan-out) starts, never taken away while it runs: when
//! another payer starts merging, the shares shrink and the busy payer's pool threads stop after
//! their current merge, so a newcomer waits at most one (pool merges being the small ones). Own
//! threads go to waiters by the payer level: the one whose payer holds the fewest first, then in
//! arrival order. Forced-merge slots too, except that among payers holding equally few the one
//! granted a slot longest ago goes first: payers take turns, however many calls one has queued.
//!
//! **Memory.** Before a merge starts it reserves what it may hold ([`merge_bytes`]): the larger
//! of BP's phase and the writer's (BP frees its forward index before writing starts), plus 16
//! bytes a document of doc maps. BP's phase is its forward index, whose RAM budget is the
//! reservation so it can't hold more ([`bp_budget`]: 4 bytes a posting it is expected to keep,
//! at most 768 MiB), and 24 bytes a document; the writer's is its
//! spill streams that grow side by side (64 MiB each, never more than the data) and, for vector
//! fields, the HNSW graph.
//!
//! An eighth of [`MergeLimits::memory`] is kept for *small* merges, those reserving at most half
//! of that, so a large merge never stops the small ones that keep a written shard's segment count
//! down. A natural merge is planned to fit the rest, [`MergeBudget::largest`] ([`fit_merge`]): BP
//! is left out when its phase doesn't fit (the merge is written in its merge order, as when BP
//! outgrows its budget), then its spill streams keep less in memory. A large merge starts only
//! while it fits in [`MergeBudget::largest`] beside the large and forced merges running and the
//! small ones past their room, or alone among large merges (one always may: only HNSW graphs and
//! doc maps can still be past it). A small one starts while it fits in the small merges' room or
//! in what the large ones leave of theirs. So natural merges hold at most the limit, except one
//! large merge alone past [`MergeBudget::largest`], beside which small ones hold at most their
//! room. Forced merges always start (bounded by their slots) and count against the large merges'
//! share. A shard waiting for memory waits like one waiting for an own thread. The shard reports
//! what its running merges reserve ([`crate::shard::ShardStats::merges_memory_bytes`]), which a
//! node counts against its memory budget.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Condvar, Mutex};

/// What a node's merges may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeLimits {
    /// Pool threads: merges beside a shard's own, and merges' fan-out.
    pub pool: usize,
    /// Shards merging at once (one own thread each).
    pub own: usize,
    /// Merges one shard runs at once (`index.merge.scheduler.max_thread_count`).
    pub per_shard: usize,
    /// Bytes running merges may reserve before another waits.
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

/// Wakes a shard waiting for an own thread; false when the shard is gone (the next waiter is
/// woken instead).
pub(crate) type Wake = Box<dyn FnOnce() -> bool + Send>;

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
            .field("reserved", &t.reserved())
            .field("small", &t.small)
            .field("waiting", &t.waiting.len())
            .field("forcing", &t.forcing)
            .finish()
    }
}

#[derive(Default)]
struct Tree {
    root: Level,
    /// Bytes running merges reserved: small ones, large ones, and forced (and inline) ones,
    /// which start whatever the limit.
    small: usize,
    large: usize,
    unlimited: usize,
    /// Forced merges running, in all and by payer.
    forcing: usize,
    forcing_by: HashMap<Arc<str>, usize>,
    /// Forced merges waiting for a slot (ticket, payer), and tickets granted one.
    forced_waiting: Vec<(u64, Arc<str>)>,
    forced_granted: Vec<u64>,
    next_ticket: u64,
    /// When each payer with a forced merge running or waiting was last granted a slot (a count
    /// of grants): ties go to the one granted longest ago, so payers take turns.
    forced_last: HashMap<Arc<str>, u64>,
    forced_grants: u64,
    /// Shards waiting for an own thread or memory, in arrival order (share token, payer, wake).
    waiting: Vec<(u64, Option<Arc<str>>, Wake)>,
}

impl Tree {
    fn reserved(&self) -> usize {
        self.small.saturating_add(self.large).saturating_add(self.unlimited)
    }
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

/// Each [`MergeBudget::share`] gets its own: a shard closed and opened again at the same path is
/// another waiter.
static TOKENS: AtomicU64 = AtomicU64::new(1);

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
        self.tree.lock().reserved()
    }

    /// Bytes running small merges reserved (part of [`MergeBudget::reserved`]).
    pub fn reserved_small(&self) -> usize {
        self.tree.lock().small
    }

    /// Memory kept for small merges: an eighth of the limit.
    fn room(&self) -> usize {
        self.limits.memory / 8
    }

    /// The most a natural merge is planned to reserve ([`fit_merge`]), and what large merges
    /// hold together: the limit less the small merges' room.
    pub fn largest(&self) -> usize {
        self.limits.memory - self.room()
    }

    /// Whether a merge reserving `bytes` is small: at most half the small merges' room.
    fn is_small(&self, bytes: usize) -> bool {
        bytes <= self.room() / 2
    }

    /// Whether a merge reserving `bytes` may start now ([module docs](self)).
    fn admits(&self, t: &Tree, bytes: usize) -> bool {
        let (room, largest) = (self.room(), self.largest());
        let held = t.large.saturating_add(t.unlimited);
        if self.is_small(bytes) {
            // Their room, and what large merges leave of theirs.
            t.small.saturating_add(bytes) <= room.saturating_add(largest.saturating_sub(held))
        } else {
            // Small merges past their room hold part of the large merges' share.
            let over = t.small.saturating_sub(room);
            held.saturating_add(over).saturating_add(bytes) <= largest || (t.large == 0 && over == 0)
        }
    }

    /// Counts `bytes` a merge admitted reserves.
    fn hold(&self, t: &mut Tree, bytes: usize) {
        if self.is_small(bytes) {
            t.small = t.small.saturating_add(bytes);
        } else {
            t.large = t.large.saturating_add(bytes);
        }
    }

    /// Shards waiting for an own thread or memory.
    pub fn waiting(&self) -> usize {
        self.tree.lock().waiting.len()
    }

    /// Forced merges running now.
    pub fn forcing(&self) -> usize {
        self.tree.lock().forcing
    }

    /// Takes every own thread the node has free and keeps them until the guard is dropped, as
    /// that many shards with a merge running would: no shard starts a merge meanwhile (each
    /// waits its turn, its merges queued), and the drop wakes them. For a test of what a shard
    /// does while its merges are held up: only with the `test-hooks` feature, which no
    /// production build has (it would stop every tenant's merges on the node).
    #[cfg(feature = "test-hooks")]
    pub fn hold_own_threads(self: &Arc<Self>) -> OwnThreads {
        let mut t = self.tree.lock();
        let held = self.limits.own.saturating_sub(t.root.merging);
        t.root.merging += held;
        OwnThreads { budget: self.clone(), held }
    }

    /// A shard's place in the tree, `[payer, tenant, cluster, shard]` (any depth works; each key
    /// is unique among its siblings).
    pub fn share(self: &Arc<Self>, path: impl IntoIterator<Item = impl Into<Arc<str>>>) -> MergeShare {
        MergeShare { budget: self.clone(), path: path.into_iter().map(Into::into).collect(), token: TOKENS.fetch_add(1, Ordering::Relaxed) }
    }

    /// Wakes waiting shards while an own thread may be free: the one whose payer holds the
    /// fewest own threads first, the earliest among equals; one that is gone doesn't count.
    /// Call with no lock held (a wake starts that shard's merges).
    pub(crate) fn wake_waiters(&self) {
        loop {
            let wake = {
                let mut t = self.tree.lock();
                if t.waiting.is_empty() || t.root.merging >= self.limits.own {
                    return;
                }
                let held = |p: &Option<Arc<str>>| p.as_ref().and_then(|k| t.root.children.get(k)).map_or(0, |c| c.merging);
                let Some(i) = (0..t.waiting.len()).min_by_key(|&i| (held(&t.waiting[i].1), i)) else { return };
                t.waiting.remove(i).2
            };
            if wake() {
                return;
            }
        }
    }
}

/// The node's free own threads, held ([`MergeBudget::hold_own_threads`]).
#[cfg(feature = "test-hooks")]
pub struct OwnThreads {
    budget: Arc<MergeBudget>,
    held: usize,
}

#[cfg(feature = "test-hooks")]
impl Drop for OwnThreads {
    fn drop(&mut self) {
        self.budget.tree.lock().root.merging -= self.held;
        // One waiter a free thread.
        for _ in 0..self.held {
            self.budget.wake_waiters();
        }
    }
}

/// One shard's handle on the node's [`MergeBudget`].
#[derive(Clone)]
pub struct MergeShare {
    budget: Arc<MergeBudget>,
    path: Arc<[Arc<str>]>,
    token: u64,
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

    fn payer(&self) -> Option<Arc<str>> {
        self.path.first().cloned()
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
        self.fits(&t) && self.budget.admits(&t, bytes)
    }

    /// Takes an own thread for the shard and reserves `bytes` for its merge, or queues the shard
    /// to be woken (`wake`) when one may be free. The memory limit doesn't hold back a large
    /// merge alone among large ones, nor a small one in the small merges' room.
    pub(crate) fn try_enter(&self, bytes: usize, wake: impl FnOnce() -> bool + Send + 'static) -> bool {
        let mut t = self.budget.tree.lock();
        if t.root.merging >= self.budget.limits.own || !self.budget.admits(&t, bytes) {
            let payer = self.payer();
            match t.waiting.iter_mut().find(|(tok, _, _)| *tok == self.token) {
                Some(w) => w.2 = Box::new(wake),
                None => t.waiting.push((self.token, payer, Box::new(wake))),
            }
            return false;
        }
        t.waiting.retain(|(tok, _, _)| *tok != self.token);
        self.budget.hold(&mut t, bytes);
        walk(&mut t.root, &self.path, &mut |l| l.merging += 1);
        true
    }

    /// Gives the shard's own thread back. Then call [`MergeBudget::wake_waiters`] with no lock
    /// held.
    pub(crate) fn leave(&self) {
        walk(&mut self.budget.tree.lock().root, &self.path, &mut |l| l.merging -= 1);
    }

    /// No longer waits for an own thread (the shard stopped merging, or is gone).
    pub(crate) fn forget(&self) {
        self.budget.tree.lock().waiting.retain(|(tok, _, _)| *tok != self.token);
    }

    /// Takes a pool thread and reserves `bytes` for a merge beside the shard's own, if the pool,
    /// every level's share and the memory limit allow both.
    pub(crate) fn try_take(&self, bytes: usize) -> bool {
        let mut t = self.budget.tree.lock();
        if !self.fits(&t) || !self.budget.admits(&t, bytes) {
            return false;
        }
        self.budget.hold(&mut t, bytes);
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

    /// Gives back `bytes` that [`MergeShare::try_enter`] or [`MergeShare::try_take`] reserved.
    /// Then call [`MergeBudget::wake_waiters`] with no lock held.
    pub(crate) fn release(&self, bytes: usize) {
        let mut t = self.budget.tree.lock();
        if self.budget.is_small(bytes) {
            t.small = t.small.saturating_sub(bytes);
        } else {
            t.large = t.large.saturating_sub(bytes);
        }
    }

    /// Reserves `bytes` whatever the limit: a forced merge (bounded by its slots instead) or one
    /// on its caller's thread. They count against the large merges' share.
    pub(crate) fn reserve_unlimited(&self, bytes: usize) {
        let mut t = self.budget.tree.lock();
        t.unlimited = t.unlimited.saturating_add(bytes);
    }

    /// Gives back what [`MergeShare::reserve_unlimited`] reserved. Then call
    /// [`MergeBudget::wake_waiters`] with no lock held.
    pub(crate) fn release_unlimited(&self, bytes: usize) {
        let mut t = self.budget.tree.lock();
        t.unlimited = t.unlimited.saturating_sub(bytes);
    }

    /// Waits for a forced-merge slot, held until the permit drops. Slots go to waiters by payer:
    /// the one whose payer runs the fewest forced merges first, then the payer granted one
    /// longest ago (payers take turns, whatever one has queued), then the earliest. Blocks: never
    /// call it on an async runtime's worker.
    pub(crate) fn forced_permit(&self) -> ForcedPermit {
        let payer = self.payer().unwrap_or_else(|| Arc::from(""));
        let mut t = self.budget.tree.lock();
        if t.forcing < self.budget.limits.forced && t.forced_waiting.is_empty() {
            grant_forced(&mut t, payer.clone());
        } else {
            let ticket = t.next_ticket;
            t.next_ticket += 1;
            t.forced_waiting.push((ticket, payer.clone()));
            loop {
                self.budget.forced_free.wait(&mut t);
                if let Some(i) = t.forced_granted.iter().position(|&g| g == ticket) {
                    t.forced_granted.swap_remove(i);
                    break;
                }
            }
        }
        ForcedPermit { budget: self.budget.clone(), payer }
    }
}

/// A running forced merge's slot ([`MergeShare::forced_permit`]).
pub(crate) struct ForcedPermit {
    budget: Arc<MergeBudget>,
    payer: Arc<str>,
}

impl Drop for ForcedPermit {
    fn drop(&mut self) {
        let mut t = self.budget.tree.lock();
        t.forcing -= 1;
        if let Some(n) = t.forcing_by.get_mut(&self.payer) {
            *n -= 1;
            if *n == 0 {
                t.forcing_by.remove(&self.payer);
            }
        }
        if t.forcing < self.budget.limits.forced && !t.forced_waiting.is_empty() {
            let held = |p: &Arc<str>| t.forcing_by.get(p).copied().unwrap_or(0);
            let last = |p: &Arc<str>| t.forced_last.get(p).copied().unwrap_or(0);
            let i = (0..t.forced_waiting.len())
                .min_by_key(|&i| (held(&t.forced_waiting[i].1), last(&t.forced_waiting[i].1), i))
                .expect("not empty");
            let (ticket, payer) = t.forced_waiting.remove(i);
            grant_forced(&mut t, payer);
            t.forced_granted.push(ticket);
        }
        if !t.forcing_by.contains_key(&self.payer) && !t.forced_waiting.iter().any(|(_, p)| *p == self.payer) {
            // Neither running nor waiting: its turn is forgotten.
            t.forced_last.remove(&self.payer);
        }
        drop(t);
        self.budget.forced_free.notify_all();
    }
}

/// Gives `payer` a forced-merge slot.
fn grant_forced(t: &mut Tree, payer: Arc<str>) {
    t.forcing += 1;
    t.forced_grants += 1;
    let n = t.forced_grants;
    t.forced_last.insert(payer.clone(), n);
    *t.forcing_by.entry(payer).or_default() += 1;
}

/// Spill streams a segment writer grows side by side (a field's positions, payloads, term
/// metadata and term index, plus a points field's leaves).
pub const SPILL_STREAMS: usize = 5;

/// The most BP's forward index may take ([`search_codec::BpOptions`]'s default budget).
pub const BP_MAX_BYTES: usize = 768 << 20;

/// BP's RAM budget for a merge expected to keep `postings` postings (its inputs' frequent terms'
/// doc freqs, deleted docs included: [`crate::shard`]'s estimate, never below what BP keeps).
/// BP's forward index holds a `u32` term id per kept posting, allocated once at its exact
/// length, so the budget is 4 bytes a posting (at least 64Ki). BP can't hold more than the
/// budget (it leaves a merge unordered first).
///
/// Capped at [`BP_MAX_BYTES`] when the inputs have deleted docs (the live postings may still
/// fit). Without deletes the estimate is exact, so a budget past the cap is returned as it is and
/// [`fit_merge`] leaves BP out, rather than BP reading the postings up to the cap to find out.
pub fn bp_budget(postings: u64, deletes: bool) -> usize {
    let ram = usize::try_from(postings).unwrap_or(usize::MAX).max(1 << 16).saturating_mul(4);
    if deletes { ram.min(BP_MAX_BYTES) } else { ram }
}

/// The HNSW graph of `vectors` vectors with `m` connections: level 0 holds `2m` neighbours a
/// node, upper levels about `m / (m - 1)` more in all, plus each node's lists and the builders'
/// visited sets (about 48 bytes).
pub fn hnsw_bytes(vectors: u64, m: u16) -> usize {
    let per = 8 * usize::from(m.max(2)) + 4 * usize::from(m.max(2)) / usize::from(m.max(2) - 1) + 48;
    usize::try_from(vectors).unwrap_or(usize::MAX).saturating_mul(per)
}

/// What one merge may hold in memory: `docs` and `bytes` are its inputs' (deleted docs
/// included), `bp_ram` BP's budget when it reorders ([`bp_budget`]), `spill` the bytes each
/// spill stream keeps in memory, `hnsw` its vector fields' graphs ([`hnsw_bytes`]).
///
/// BP runs, and frees its forward index, before the writer starts, so the merge holds the
/// larger of the two phases:
/// - BP: its forward index's term ids (at most `bp_ram`), a 128th of that for the per-thread
///   term arrays, and 24 bytes a document. BP's peak is its bisection, which holds per unit (a
///   document, or a block of nested ones) its offset (4 bytes), its start (4) and its place in
///   the order (4), and the bias scratch: 12 bytes a unit of the partition being split, and once
///   the top levels split across threads, each thread holds the scratch of its own part only,
///   12 bytes a unit for all threads together. Each of up to 8 threads also holds 12 bytes a
///   kept term (both halves' doc freqs and the gains), and a kept term has at least 4,096
///   postings, so they are at most `bp_ram / 170`. The other phases hold less: pass one holds
///   the offsets and a term's postings while it is read (12 bytes a document beside the starts,
///   16 with nested documents); pass two the term ids beside the offsets and the rows' ends (12
///   bytes a document beside them with the starts, 16 nested); and the reordering's doc map is
///   built after the term ids and offsets are freed (16). `search_codec`'s
///   `tests/merge_bench.rs::bp_holds_its_term_ids_and_24_bytes_a_document_at_any_thread_count`
///   checks the 24 at 1 and 8 threads;
/// - the writer: each spill stream holds at most `spill` and never more than the data it writes
///   (`bytes` in all), and the HNSW graphs;
///
/// plus, through both, the doc maps of the merge and of a reordering (16 bytes a document).
pub fn merge_bytes(docs: u64, bytes: u64, bp_ram: Option<usize>, spill: usize, hnsw: usize) -> usize {
    let docs = usize::try_from(docs).unwrap_or(usize::MAX);
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    let bp = bp_ram.map_or(0, |ram| ram.saturating_add(ram / 128).saturating_add(docs.saturating_mul(24)));
    let writer = SPILL_STREAMS.saturating_mul(spill).min(bytes).saturating_add(hnsw);
    bp.max(writer).saturating_add(docs.saturating_mul(16))
}

/// How a merge runs within what it reserves ([`fit_merge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergePlan {
    /// What it reserves ([`merge_bytes`]).
    pub bytes: usize,
    /// BP's RAM budget, when it reorders.
    pub bp: Option<usize>,
    /// BP was left out to fit: the merge is written in its merge order.
    pub bp_dropped: bool,
    /// Bytes each spill stream keeps in memory.
    pub spill: usize,
}

/// The least a spill stream keeps in memory when a merge is fitted ([`fit_merge`]).
pub const MIN_SPILL: usize = 1 << 20;

/// Plans a merge ([`merge_bytes`]'s arguments, `bp` from [`bp_budget`] when it reorders) to
/// reserve at most `cap` ([`MergeBudget::largest`]), with spill streams of `spill` bytes at most:
/// the streams keep less in memory if the writer's phase doesn't fit (at least [`MIN_SPILL`]),
/// and BP is left out if its phase doesn't, or if its budget is past [`BP_MAX_BYTES`] (BP would
/// run out of it). Only HNSW graphs and doc maps past `cap` can leave it over.
pub fn fit_merge(docs: u64, bytes: u64, bp: Option<usize>, spill: usize, hnsw: usize, cap: usize) -> MergePlan {
    let maps = usize::try_from(docs).unwrap_or(usize::MAX).saturating_mul(16);
    let mut spill = spill;
    if merge_bytes(docs, bytes, None, spill, hnsw) > cap {
        spill = (cap.saturating_sub(hnsw).saturating_sub(maps) / SPILL_STREAMS).clamp(MIN_SPILL, spill.max(MIN_SPILL));
    }
    // BP's phase alone: its forward index, its arrays and the doc maps.
    let dropped = bp.is_some_and(|ram| ram > BP_MAX_BYTES || merge_bytes(docs, 0, Some(ram), 0, 0) > cap);
    let bp = if dropped { None } else { bp };
    MergePlan { bytes: merge_bytes(docs, bytes, bp, spill, hnsw), bp, bp_dropped: dropped, spill }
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
        assert!(s.try_enter(0, || true));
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
        s.leave();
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
        // A limit of 800: small merges' room 100, a small merge 50 at most, large ones 700.
        let b = budget(4, 8, 800);
        assert_eq!(b.largest(), 700);
        let a = shard(&b, "p", "c", "s0");
        assert!(a.try_enter(400, || true));
        assert!(!a.try_take(400), "400 + 400 is past the large merges' 700");
        assert!(a.try_take(300));
        assert_eq!((b.reserved(), b.lent()), (700, 1));
        assert!(!a.try_take(60), "a large one waits however little it needs");
        assert!(a.try_take(50) && a.try_take(50), "small ones use their room");
        assert_eq!((b.reserved(), b.reserved_small()), (800, 100));
        a.reserve_unlimited(500);
        assert_eq!(b.reserved(), 1300, "a forced merge reserves past the limit");
        a.release(50);
        assert!(a.try_take(50), "beside it the small ones keep their room");
        a.release_unlimited(500);
        for n in [400, 300, 50, 50] {
            a.release(n);
        }
        a.give(4);
        a.leave();
        assert_eq!((b.reserved(), b.reserved_small()), (0, 0));
    }

    #[test]
    fn own_threads_past_the_cap_go_to_the_payer_holding_fewest() {
        let b = budget(0, 2, usize::MAX);
        let woke = Arc::new(Mutex::new(Vec::new()));
        let wake = |name: &'static str| {
            let w = woke.clone();
            move || {
                w.lock().push(name);
                true
            }
        };
        let a1 = shard(&b, "busy", "c1", "s0");
        let a2 = shard(&b, "busy", "c2", "s0");
        enter(&a1);
        enter(&a2);
        let a3 = shard(&b, "busy", "c3", "s0");
        let q = shard(&b, "quiet", "c1", "s0");
        assert!(!a3.try_enter(0, wake("busy-c3")), "the node's own threads are all held");
        assert!(!q.try_enter(0, wake("quiet")));
        assert_eq!(b.waiting(), 2);
        // A busy shard ends: the quiet payer holds none, so it goes first though it came later.
        a1.leave();
        b.wake_waiters();
        assert_eq!(*woke.lock(), ["quiet"]);
        enter(&q);
        a2.leave();
        b.wake_waiters();
        assert_eq!(*woke.lock(), ["quiet", "busy-c3"]);
        assert_eq!(b.waiting(), 0);
    }

    #[test]
    fn a_gone_waiter_passes_its_turn_and_a_reopened_shard_waits_anew() {
        let b = budget(0, 1, usize::MAX);
        let holder = shard(&b, "x", "c", "s0");
        enter(&holder);
        // The same path twice: a shard closed while waiting, and the one opened after it.
        let old = shard(&b, "p", "c", "s1");
        let new = shard(&b, "p", "c", "s1");
        let woke = Arc::new(Mutex::new(0));
        assert!(!old.try_enter(0, || false), "gone by the time it's woken");
        let w = woke.clone();
        assert!(!new.try_enter(0, move || {
            *w.lock() += 1;
            true
        }));
        assert_eq!(b.waiting(), 2, "a reopened shard queues though its path waits already");
        holder.leave();
        b.wake_waiters();
        assert_eq!(*woke.lock(), 1, "the gone waiter didn't take the wake");
        assert_eq!(b.waiting(), 0);
        // And a shard that forgets (stops merging) leaves no entry behind.
        enter(&new);
        assert!(!old.try_enter(0, || true));
        old.forget();
        assert_eq!(b.waiting(), 0);
    }

    #[test]
    fn own_merges_wait_for_memory_unless_alone() {
        let b = budget(0, 4, 800);
        let a = shard(&b, "p1", "c", "s0");
        let z = shard(&b, "p2", "c", "s0");
        let y = shard(&b, "p3", "c", "s0");
        assert!(a.try_enter(1000, || true), "a large merge alone among large ones starts past the limit");
        assert!(!z.try_enter(60, || true), "another large one waits for memory");
        assert!(y.try_enter(50, || true), "a small one starts in the small merges' room");
        assert_eq!(b.reserved(), 1050, "at most one large merge past the largest, plus the room");
        a.release(1000);
        a.leave();
        b.wake_waiters();
        assert!(z.try_enter(60, || true));
        assert_eq!(b.reserved(), 110);
    }

    /// #2133's stall: at 34,000 docs/s one merge reserved 483-512 MiB of the node's 512 MiB and
    /// every other merge waited for it for over 55 s, while segments went from 35 to 305. Now a
    /// large merge planned to fit holds at most the largest reservation, and one that can't be
    /// fitted (an HNSW graph) runs alone past it; either way the small merges arriving beside it
    /// (on its shard's pool threads and on another shard's own thread) start and finish again and
    /// again while it runs, within the limit, or within the large one plus the small merges' room.
    #[test]
    fn small_merges_run_beside_a_large_one_within_the_limit() {
        let limit = 512 << 20;
        let b = budget(4, 4, limit);
        let room = limit / 8;
        let big_shard = shard(&b, "p1", "c1", "s0");
        let other = shard(&b, "p2", "c2", "s0");
        // What run 1's large merge would reserve, planned to fit: its BP phase (about 95M kept
        // postings, 380 MB of term ids plus 40 bytes a document) is left out, and the writer's
        // is within the largest.
        let fitted = fit_merge(5_000_000, 700 << 20, Some(bp_budget(95_000_000, true)), 64 << 20, 0, b.largest());
        assert!(fitted.bp_dropped && fitted.bytes <= b.largest() && fitted.bytes > limit / 2, "{fitted:?}");
        let small = 14 << 20; // a first-tier merge's reservation in that run
        for (big, bound) in [(fitted.bytes, limit), (510 << 20, (510 << 20) + room)] {
            assert!(big_shard.try_enter(big, || true));
            let mut most = 0;
            for _ in 0..100 {
                // Up to 3 beside the shard's own merge (it runs `per_shard`, 4, at most).
                let mut pool = 0;
                while pool < 3 && big_shard.try_take(small) {
                    pool += 1;
                }
                assert!(pool >= 1, "no pool merge started beside the large one ({big} reserved)");
                assert!(other.try_enter(small, || true), "another shard's small merge waited for the large one ({big} reserved)");
                most = most.max(b.reserved());
                assert!(b.reserved() <= bound, "{} reserved past {bound}", b.reserved());
                for _ in 0..pool {
                    big_shard.release(small);
                }
                big_shard.give(pool);
                other.release(small);
                other.leave();
                b.wake_waiters();
            }
            assert!(most > big, "the small merges ran beside it");
            assert!(!other.try_enter(room, || true), "a second large merge waits for it");
            other.forget();
            big_shard.release(big);
            big_shard.leave();
            assert_eq!((b.reserved(), b.lent(), b.merging()), (0, 0, 0));
        }
    }

    #[test]
    fn forced_slots_go_to_the_payer_running_fewest() {
        let b = MergeBudget::new(MergeLimits { pool: 0, own: 1, per_shard: 1, memory: usize::MAX, forced: 2 });
        let busy = shard(&b, "busy", "c", "s0");
        let quiet = shard(&b, "quiet", "c", "s0");
        let (first, second) = (busy.forced_permit(), busy.forced_permit());
        let order = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|sc| {
            let (o1, o2) = (order.clone(), order.clone());
            let (busy2, quiet2) = (busy.clone(), quiet.clone());
            sc.spawn(move || {
                let _p = busy2.forced_permit();
                o1.lock().push("busy");
            });
            // The busy payer's third call queues first.
            while b.tree.lock().forced_waiting.is_empty() {
                std::thread::yield_now();
            }
            sc.spawn(move || {
                let p = quiet2.forced_permit();
                o2.lock().push("quiet");
                drop(p);
            });
            while b.tree.lock().forced_waiting.len() < 2 {
                std::thread::yield_now();
            }
            // A slot frees while busy still runs one: quiet runs none, so it goes first.
            drop(first);
            while order.lock().is_empty() {
                std::thread::yield_now();
            }
            drop(second);
        });
        assert_eq!(*order.lock(), ["quiet", "busy"]);
        assert_eq!(b.forcing(), 0);
    }

    /// With one slot (every node under 16 cores), a payer's backlog doesn't hold another payer
    /// back: payers take turns.
    #[test]
    fn one_forced_slot_takes_turns_across_payers() {
        let b = MergeBudget::new(MergeLimits { pool: 0, own: 1, per_shard: 1, memory: usize::MAX, forced: 1 });
        let busy = shard(&b, "busy", "c", "s0");
        let quiet = shard(&b, "quiet", "c", "s0");
        let first = busy.forced_permit();
        let order = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|sc| {
            for k in 0..3 {
                let (o, x) = (order.clone(), busy.clone());
                sc.spawn(move || {
                    let p = x.forced_permit();
                    o.lock().push(format!("busy{k}"));
                    drop(p);
                });
                while b.tree.lock().forced_waiting.len() < k + 1 {
                    std::thread::yield_now();
                }
            }
            let (o, x) = (order.clone(), quiet.clone());
            sc.spawn(move || {
                let p = x.forced_permit();
                o.lock().push("quiet".to_string());
                drop(p);
            });
            while b.tree.lock().forced_waiting.len() < 4 {
                std::thread::yield_now();
            }
            drop(first);
        });
        assert_eq!(order.lock()[0], "quiet", "the payer queued behind another's backlog goes next: {:?}", order.lock());
        assert_eq!(b.forcing(), 0);
        assert!(b.tree.lock().forced_last.is_empty(), "turns of payers gone are forgotten");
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
    fn bp_budget_covers_the_estimate_up_to_the_cap() {
        // BP's forward index is 4 bytes a kept posting, allocated at its exact length
        // (search_codec's `the_two_pass_forward_index_is_the_transposed_one`).
        assert_eq!(bp_budget(8_000_000, false), 32_000_000);
        assert_eq!(bp_budget(0, false), 4 << 16);
        // Past the cap: kept with deletes (the live postings may fit), certain to overflow
        // without, so the plan leaves BP out (`a_merge_is_fitted_to_the_largest_reservation`).
        assert_eq!(bp_budget(1_000_000_000, true), BP_MAX_BYTES);
        assert_eq!(bp_budget(1_000_000_000, false), 4_000_000_000);
        assert_eq!(hnsw_bytes(1000, 16), 1000 * (128 + 4 + 48));
    }

    #[test]
    fn a_merge_is_fitted_to_the_largest_reservation() {
        let docs = 1u64 << 18;
        let maps = 16 * (1usize << 18);
        // Fits as it is.
        let p = fit_merge(docs, 10 << 30, Some(8 << 20), 64 << 20, 0, 1 << 30);
        assert_eq!(p, MergePlan { bytes: (320 << 20) + maps, bp: Some(8 << 20), bp_dropped: false, spill: 64 << 20 });
        // BP's phase past the cap: left out, the writer's fits.
        let p = fit_merge(docs, 10 << 30, Some(512 << 20), 64 << 20, 0, 400 << 20);
        assert!(p.bp_dropped && p.bp.is_none() && p.spill == 64 << 20 && p.bytes == (320 << 20) + maps, "{p:?}");
        // The writer's past it too: its streams keep less in memory.
        let p = fit_merge(docs, 10 << 30, None, 64 << 20, 0, 200 << 20);
        assert!(p.spill < 64 << 20 && p.bytes <= 200 << 20 && !p.bp_dropped, "{p:?}");
        // Only HNSW graphs and doc maps stay past it.
        let p = fit_merge(docs, 10 << 30, None, 64 << 20, 300 << 20, 200 << 20);
        assert_eq!(p.spill, MIN_SPILL);
        assert_eq!(p.bytes, 5 * MIN_SPILL + (300 << 20) + maps);
        // A forced merge is fitted to nothing, but BP past its cap is left out.
        let p = fit_merge(docs, 10 << 30, Some(512 << 20), 64 << 20, 0, usize::MAX);
        assert!(!p.bp_dropped && p.bp.is_some());
        let p = fit_merge(docs, 10 << 30, Some(BP_MAX_BYTES + 4), 64 << 20, 0, usize::MAX);
        assert!(p.bp_dropped && p.bp.is_none(), "{p:?}");
    }

    #[test]
    fn merge_bytes_is_bounded_by_its_parts() {
        // A small merge reserves about its own size, not 5 streams of 64 MiB.
        assert_eq!(merge_bytes(1000, 100_000, None, 64 << 20, 0), 100_000 + 16_000);
        // BP and the writer run one after the other: the larger counts, with the doc maps.
        // A BP-sized one: the forward index, its arrays, the streams and the doc maps.
        let docs = 1u64 << 18;
        assert_eq!(merge_bytes(docs, 10 << 30, Some(512 << 20), 64 << 20, 7), (512 << 20) + (4 << 20) + 40 * (1 << 18));
        assert_eq!(merge_bytes(docs, 10 << 30, Some(1 << 20), 64 << 20, 7), ((5 * 64) << 20) + 7 + 16 * (1 << 18));
    }
}
