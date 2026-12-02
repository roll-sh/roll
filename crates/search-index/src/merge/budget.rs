//! The node's budget of merge threads, shared fairly by its tenants, their clusters and their
//! shards.
//!
//! Every shard with merges to do runs one of them at a time on a thread of its own, whatever
//! the budget, as it always has: no shard waits for another tenant's merges, and a shard's own
//! thread never waits for anything. Merges beyond that one, up to the shard's
//! [`crate::ShardConfig::merge_threads`], each take an *extra* thread from the node's pool,
//! and give it back when they end. Elasticsearch 9.1 runs every shard's merges on one node pool
//! of as many threads as processors; roll keeps each shard's own thread so that a quiet tenant
//! never queues behind a noisy one, and pools only the extras.
//!
//! **The fairness rule.** Merging shards form a tree: tenant (the cluster's owner), cluster,
//! shard. A pool of `P` extra threads is split evenly at each level among the children that
//! have a merge running, rounding up: with `T` tenants merging, a tenant may hold at most
//! `⌈P / T⌉` extras; of those, a cluster with `C` merging siblings holds at most
//! `⌈⌈P / T⌉ / C⌉`, and so on down to the shard. A tenant with many clusters gets no more
//! than a tenant with one. A share is checked when a merge starts, never taken away while it
//! runs: when another tenant starts merging, the shares shrink and the busy tenant's extra
//! threads stop after their current merge.
//!
//! **Memory.** A merge holds at most its spill budget in memory (`search_codec::SpillOptions`,
//! 64 MiB) and writes the rest to the shard's directory, so the node's merge memory is bounded
//! by the merges running: one per merging shard plus the pool.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;

/// The node's pool of extra merge threads ([module docs](self)).
#[derive(Debug)]
pub struct MergeBudget {
    pool: usize,
    per_shard: usize,
    tree: Mutex<Level>,
}

/// One level of the tree: what merges under it now.
#[derive(Debug, Default)]
struct Level {
    /// Shards under it with a merge running.
    merging: usize,
    /// Extra threads held under it.
    extra: usize,
    children: HashMap<Arc<str>, Level>,
}

impl Level {
    fn prune(&mut self) {
        self.children.retain(|_, c| c.merging > 0 || c.extra > 0);
    }
}

impl MergeBudget {
    /// A pool of `pool` extra threads; shards merge on at most `per_shard` threads each.
    pub fn new(pool: usize, per_shard: usize) -> Arc<MergeBudget> {
        Arc::new(MergeBudget { pool, per_shard: per_shard.max(1), tree: Mutex::new(Level::default()) })
    }

    /// The budget for a node with `cores` processors: a shard merges on at most
    /// `clamp(cores / 2, 1, 4)` threads (Elasticsearch's `index.merge.scheduler.max_thread_count`
    /// default), and the node lends `cores / 2` extra threads beyond each merging shard's own.
    pub fn for_cores(cores: usize) -> Arc<MergeBudget> {
        MergeBudget::new(cores / 2, (cores / 2).clamp(1, 4))
    }

    /// [`MergeBudget::for_cores`] with the processors this process may run on.
    pub fn for_node() -> Arc<MergeBudget> {
        MergeBudget::for_cores(crate::search::pool::cores())
    }

    /// The most threads one shard merges on ([`crate::ShardConfig::merge_threads`]).
    pub fn per_shard(&self) -> usize {
        self.per_shard
    }

    /// Extra threads in the pool.
    pub fn pool(&self) -> usize {
        self.pool
    }

    /// Extra threads lent now.
    pub fn lent(&self) -> usize {
        self.tree.lock().extra
    }

    /// Shards with a merge running now.
    pub fn merging(&self) -> usize {
        self.tree.lock().merging
    }

    /// A shard's place in the tree: `[tenant, cluster, shard]` (any depth works; each key is
    /// unique among its siblings).
    pub fn share(self: &Arc<Self>, path: impl IntoIterator<Item = impl Into<Arc<str>>>) -> MergeShare {
        MergeShare { budget: self.clone(), path: path.into_iter().map(Into::into).collect() }
    }
}

/// One shard's handle on the node's [`MergeBudget`].
#[derive(Clone, Debug)]
pub struct MergeShare {
    budget: Arc<MergeBudget>,
    path: Arc<[Arc<str>]>,
}

impl MergeShare {
    pub fn budget(&self) -> &Arc<MergeBudget> {
        &self.budget
    }

    /// The shard started merging (its first merge running).
    pub(crate) fn enter(&self) {
        let mut tree = self.budget.tree.lock();
        let mut level = &mut *tree;
        level.merging += 1;
        for k in self.path.iter() {
            level = level.children.entry(k.clone()).or_default();
            level.merging += 1;
        }
    }

    /// The shard's last running merge ended.
    pub(crate) fn leave(&self) {
        fn down(level: &mut Level, path: &[Arc<str>]) {
            level.merging -= 1;
            if let Some((k, rest)) = path.split_first() {
                if let Some(c) = level.children.get_mut(k) {
                    down(c, rest);
                }
                level.prune();
            }
        }
        down(&mut self.budget.tree.lock(), &self.path);
    }

    /// Whether every level's fair share has room for one more extra thread for this shard (one
    /// that hasn't entered yet counts as merging).
    fn fits(&self, tree: &Level) -> bool {
        if tree.extra >= self.budget.pool {
            return false;
        }
        let mut share = self.budget.pool;
        let mut level = Some(tree);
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

    /// Whether [`MergeShare::try_take`] would lend a thread now.
    pub(crate) fn would_lend(&self) -> bool {
        self.fits(&self.budget.tree.lock())
    }

    /// Takes an extra thread if the pool has one and every level's fair share allows it.
    pub(crate) fn try_take(&self) -> bool {
        let mut tree = self.budget.tree.lock();
        if !self.fits(&tree) {
            return false;
        }
        let mut level = &mut *tree;
        level.extra += 1;
        for k in self.path.iter() {
            level = level.children.entry(k.clone()).or_default();
            level.extra += 1;
        }
        true
    }

    /// Gives back an extra thread [`MergeShare::try_take`] took.
    pub(crate) fn give(&self) {
        fn down(level: &mut Level, path: &[Arc<str>]) {
            level.extra -= 1;
            if let Some((k, rest)) = path.split_first() {
                if let Some(c) = level.children.get_mut(k) {
                    down(c, rest);
                }
                level.prune();
            }
        }
        down(&mut self.budget.tree.lock(), &self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shard(b: &Arc<MergeBudget>, tenant: &str, cluster: &str, shard: &str) -> MergeShare {
        b.share([tenant, cluster, shard])
    }

    /// Takes extras until refused; returns how many it got.
    fn take_all(s: &MergeShare) -> usize {
        let mut n = 0;
        while s.try_take() {
            n += 1;
        }
        n
    }

    #[test]
    fn sized_from_cores() {
        let b = MergeBudget::for_cores(8);
        assert_eq!((b.pool(), b.per_shard()), (4, 4));
        let b = MergeBudget::for_cores(1);
        assert_eq!((b.pool(), b.per_shard()), (0, 1));
        let b = MergeBudget::for_cores(64);
        assert_eq!((b.pool(), b.per_shard()), (32, 4));
    }

    #[test]
    fn one_tenant_alone_takes_the_whole_pool_and_no_more() {
        let b = MergeBudget::new(4, 4);
        let s = shard(&b, "t1", "c1", "s0");
        s.enter();
        assert_eq!(take_all(&s), 4);
        assert_eq!(b.lent(), 4);
        for _ in 0..4 {
            s.give();
        }
        s.leave();
        assert_eq!((b.lent(), b.merging()), (0, 0));
        assert!(b.tree.lock().children.is_empty(), "nothing left in the tree");
    }

    #[test]
    fn a_second_tenant_gets_its_share_once_the_first_gives_back() {
        let b = MergeBudget::new(4, 4);
        let a = shard(&b, "t1", "c1", "s0");
        a.enter();
        assert_eq!(take_all(&a), 4);
        // A second tenant starts merging: the pool is lent out, so it runs on its own thread
        // only, and the first tenant's share is now 2.
        let z = shard(&b, "t2", "c1", "s0");
        z.enter();
        assert!(!z.try_take());
        // The first tenant's merges end one by one; it may not take another past its share.
        a.give();
        assert!(!a.try_take(), "4 - 1 = 3 held, over a share of 2");
        a.give();
        assert!(!a.try_take(), "2 held: at its share");
        assert!(z.try_take());
        assert!(z.try_take());
        assert!(!z.try_take(), "the second tenant stops at its share too");
        assert_eq!(b.lent(), 4);
    }

    #[test]
    fn many_clusters_of_one_tenant_get_one_tenants_share() {
        let b = MergeBudget::new(6, 4);
        let mut busy = Vec::new();
        for c in 0..5 {
            let s = shard(&b, "noisy", &format!("c{c}"), "s0");
            s.enter();
            busy.push(s);
        }
        let quiet = shard(&b, "quiet", "c0", "s0");
        quiet.enter();
        let noisy: usize = busy.iter().map(take_all).sum();
        assert_eq!(noisy, 3, "two tenants merging: the noisy one's five clusters share 3");
        assert_eq!(take_all(&quiet), 3);
        assert_eq!(b.lent(), 6);
    }

    #[test]
    fn shares_split_across_a_tenants_clusters_and_a_clusters_shards() {
        let b = MergeBudget::new(8, 4);
        let s1 = shard(&b, "t", "c1", "s0");
        let s2 = shard(&b, "t", "c1", "s1");
        let s3 = shard(&b, "t", "c2", "s0");
        for s in [&s1, &s2, &s3] {
            s.enter();
        }
        // The tenant's 8 split 4 / 4 across its clusters; c1's 4 split 2 / 2 across its shards.
        assert_eq!(take_all(&s1), 2);
        assert_eq!(take_all(&s2), 2);
        assert_eq!(take_all(&s3), 4);
    }

    #[test]
    fn an_idle_tenant_doesnt_hold_a_share() {
        let b = MergeBudget::new(4, 4);
        let a = shard(&b, "t1", "c1", "s0");
        let z = shard(&b, "t2", "c1", "s0");
        z.enter();
        z.leave();
        a.enter();
        assert_eq!(take_all(&a), 4, "a tenant that stopped merging no longer counts");
    }

    #[test]
    fn an_empty_pool_lends_nothing() {
        let b = MergeBudget::new(0, 1);
        let s = shard(&b, "t", "c", "s");
        s.enter();
        assert!(!s.try_take());
        assert!(!s.would_lend());
    }

    #[test]
    fn a_shard_about_to_merge_counts_as_merging() {
        let b = MergeBudget::new(4, 4);
        let a = shard(&b, "t1", "c1", "s0");
        a.enter();
        assert!(a.try_take() && a.try_take());
        assert!(a.would_lend(), "alone, its share is the whole pool");
        // Another tenant's shard about to start its workers is judged as if it merged already.
        let z = shard(&b, "t2", "c1", "s0");
        assert!(z.would_lend());
        z.enter();
        assert!(!a.would_lend(), "two tenants merging: 2 is the first one's share");
        assert!(z.would_lend());
    }
}
