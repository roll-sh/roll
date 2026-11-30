//! Follower indices: a cluster's indices that follow another cluster's in the same object
//! store (cross-cluster replication; docs/search/cross-cluster-replication.md, section 2).
//!
//! search-es keeps each follower index's **follow record** (who it follows, its status) and
//! answers the `_ccr` API; search-store says what of a leader may be trusted and reads its WAL
//! tail. This module is what brings a follower index's shards to what its record says
//! ([`ClusterData::follow_settle`]), from requests that change a record, from a load, and from
//! the cluster's follow task every [`FollowConfig::poll`]:
//!
//! - **Following** (the record says so and the index is open): each shard's state is one trusted
//!   leader commit point M plus the replay of M's WAL ranges up to the shard's cursor.
//!   - When the leader's newest trusted commit point isn't the shard's base (its first one, a
//!     leader flush or merge, a new tenure's freeze, a reset or restore), the follower **rebases**:
//!     it writes a commit point of its own naming M's segments and ranges, then opens the index
//!     again on them. What it had buffered is dropped and replayed from M's ranges: always
//!     correct, and what slice 1a does every time (keeping the buffer when the cursor lies
//!     inside a range the new commit point names is an optimization for later).
//!   - Otherwise it reads the tail past its cursor, confirms the leader's ownership marker
//!     didn't move while it read, and applies the operations as a recovery applies them (by
//!     `seq_no`, so applying one twice is a no-op).
//!   - The follower's commit point always names a range before the first operation of it is
//!     applied (the rebase writes it first), and is rewritten with the cursor when the cursor
//!     moved and [`FollowConfig::checkpoint`] passed. Its `held_at` is when the cursor or the
//!     base last moved: garbage collection lets go of the leader's WAL an hour after a follower
//!     stopped making progress.
//!   - A following shard never takes the ordinary commit path: a `_flush`, the unload's commit
//!     and a snapshot's write the cursor and nothing else. It flushes no segment and writes no
//!     WAL record of its own.
//! - **Stopped** (paused, failed, or the index is closed): the shard first makes the point it
//!   stops at durable (its ranges closed at the cursor, in one commit point), then flushes what
//!   it applied into segments of its own, then writes a commit point without the leader's
//!   ranges. A crash anywhere in between reloads to exactly that point and finishes. A follower
//!   whose leader is gone first reads its leader's last range to its end (a drain), since no
//!   later owner can contradict it. From then on it is an ordinary shard that happens to share
//!   segments: it sleeps safely, and its first write (after unfollow) attaches it lazily.

use super::record;
use super::{ClusterData, Commit, NUMBERS_KEY, PersistError, RETENTION_KEY, ShardState, TOMBSTONES_KEY, TaskGuard};
use anyhow::Context;
use parking_lot::Mutex;
use search_es::engine::IndexEngine;
use search_es::meta::IndexMeta;
use search_es::remote::links::{self, FollowCheck};
use search_es::xpack::ccr::{self, FollowRecord, FollowStatus, FollowStorage, LeaderState};
use search_es::{Cluster, EsError, EsResult};
use search_store::{Follow, FollowBatch, FollowState, LeaderShard, ShardId, ShardManifest, TailProgress, Version, WalSource};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// How a cluster's follower indices are driven.
#[derive(Clone, Copy, Debug)]
pub struct FollowConfig {
    /// How often a following index looks at its leader. Followers poll in slice 1a (the leader's
    /// notification comes with slice 1b), and each look is a handful of listings.
    pub poll: Duration,
    /// How often, at most, a following shard's commit point is rewritten with its cursor.
    pub checkpoint: Duration,
    /// Bytes of operations one tail read buffers per shard before applying them.
    pub read_bytes: usize,
    /// How long a leader's answer to "may I follow" is reused.
    pub check_ttl: Duration,
}

impl Default for FollowConfig {
    fn default() -> Self {
        FollowConfig { poll: Duration::from_secs(1), checkpoint: Duration::from_secs(600), read_bytes: 32 << 20, check_ttl: Duration::from_secs(10) }
    }
}

/// A following shard's tail, in memory.
pub(super) struct FollowShard {
    leader_shard: ShardId,
    base: Version,
    /// The leader commit point's ranges, as the shard's own commit point names them.
    wal: Vec<WalSource>,
    /// The leader commit point's checkpoint: operations at or below it are in its segments.
    after_seq_no: i64,
    /// What this instance of the shard applied.
    progress: TailProgress,
    /// What the shard's commit point says an earlier instance applied.
    floor: TailProgress,
    /// The cursor in the newest commit point written.
    written: TailProgress,
    /// Unix ms the cursor or the base last moved.
    held_at: u64,
    /// The `seq_no` holes at the tenure boundary were filled.
    filled: bool,
    /// The last tail read found the open range's tenure to be the leader's current one: only
    /// then may a lost leader's range be finished to its end.
    open_current: bool,
}

/// What the follow task remembers of one follower index between looks.
#[derive(Default)]
pub(super) struct FollowIndex {
    /// One pass at a time.
    lock: tokio::sync::Mutex<()>,
    check: Mutex<Option<(Instant, FollowCheck)>>,
    /// The leader's state last read: its version, history id and the leader index in it
    /// (`None`: the index isn't in it).
    leader: Mutex<Option<(Version, Option<String>, Option<Arc<IndexMeta>>)>>,
    checkpointed: Mutex<Option<Instant>>,
    /// Why the last pass read nothing, if it failed.
    pub(super) last_error: Mutex<Option<String>>,
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn es(e: anyhow::Error) -> EsError {
    match e.downcast::<EsError>() {
        Ok(e) => e,
        Err(e) => EsError::internal(format!("{e:#}")),
    }
}

/// What a pass over a following index ended with.
enum Pass {
    /// Something moved and more may be waiting: look again now.
    Again,
    Done,
    /// The leader cluster or the leader index is gone.
    LeaderGone(String),
    /// The follower may not read its leader (any more).
    Denied(String),
}

/// A follower shard's commit point on leader commit point `m` (version `v`): the leader's
/// segments and ranges, and what recovery needs of its commit data (field numbering, recent
/// tombstones, the retention lease). Nothing of the leader's running statistics.
fn follower_manifest(m: &ShardManifest, v: Version, leader: &str, leader_shard: &ShardId, history: Option<String>, now: u64) -> ShardManifest {
    let mut out = ShardManifest {
        segments: m.segments.clone(),
        max_seq_no: m.max_seq_no,
        local_checkpoint: m.local_checkpoint,
        primary_term: m.primary_term,
        mapping_version: m.mapping_version,
        wal: m.wal.clone(),
        ..ShardManifest::default()
    };
    for k in [NUMBERS_KEY, TOMBSTONES_KEY, RETENTION_KEY] {
        if let Some(v) = m.user_data.get(k) {
            out.user_data.insert(k.to_string(), v.clone());
        }
    }
    out.follow = Some(Follow {
        leader: leader.to_string(),
        shard: leader_shard.clone(),
        history,
        base: v,
        cursor: vec![None; m.wal.len()],
        held_at: now,
        state: FollowState::Following,
    });
    out
}

impl FollowShard {
    fn of(m: &ShardManifest) -> Option<FollowShard> {
        let f = m.follow.as_ref().filter(|f| f.state == FollowState::Following)?;
        let floor = TailProgress { cursor: (0..m.wal.len()).map(|i| f.cursor.get(i).copied().flatten()).collect() };
        Some(FollowShard {
            leader_shard: f.shard.clone(),
            base: f.base,
            wal: m.wal.clone(),
            after_seq_no: m.local_checkpoint,
            progress: TailProgress::new(m.wal.len()),
            written: floor.clone(),
            floor,
            held_at: f.held_at,
            filled: false,
            open_current: false,
        })
    }
}

impl ClusterData {
    /// The loaded cluster this stores (once, at its load).
    pub fn bind(&self, cluster: &Arc<Cluster>) {
        let _ = self.bound.set(Arc::downgrade(cluster));
    }

    pub fn set_follow_config(&self, cfg: FollowConfig) {
        *self.follow_cfg.lock() = cfg;
    }

    fn follow_config(&self) -> FollowConfig {
        *self.follow_cfg.lock()
    }

    fn follow_index(&self, uuid: &str) -> Arc<FollowIndex> {
        self.follows.lock().entry(uuid.to_string()).or_default().clone()
    }

    fn shard_state(&self, uuid: &str, n: u32) -> Option<Arc<ShardState>> {
        self.shards.lock().get(uuid).and_then(|m| m.get(&n).cloned())
    }

    /// Whether the shard is following (its commit point names its leader's open ranges).
    pub(super) fn is_following(st: &ShardState) -> bool {
        st.follow.lock().is_some()
    }

    /// Whether a follower index keeps the cluster loaded: one that follows (a sleeping follower
    /// would lag without bound), or one whose stop isn't durable yet (its tail must never live
    /// only in its leader's WAL).
    pub fn follow_busy(&self, cluster: &Cluster) -> bool {
        let st = cluster.state();
        ccr::followers(&st).iter().any(|(idx, rec)| {
            (rec.status == FollowStatus::Following && !idx.is_closed())
                || self.shards.lock().get(&idx.uuid).is_some_and(|m| m.values().any(|s| Self::is_following(s) || s.follow_stopping.load(Ordering::SeqCst)))
        })
    }

    /// Brings every follower index (or the one named) to what its record says, once. The first
    /// error is returned after every index had its turn.
    pub async fn follow_settle(&self, cluster: &Cluster, only: Option<&str>) -> EsResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(PersistError::Lost(super::Unloaded.to_string()).to_es(&self.cluster));
        }
        let st = cluster.state();
        let mut first = None;
        for (idx, _) in ccr::followers(&st) {
            if only.is_some_and(|u| u != idx.uuid) {
                continue;
            }
            if let Err(e) = self.settle_index(cluster, &idx.uuid).await {
                first.get_or_insert(e);
            }
        }
        // Follow state of indices that are gone.
        self.follows.lock().retain(|u, _| st.metadata.indices.values().any(|i| &i.uuid == u));
        match first {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    async fn settle_index(&self, cluster: &Cluster, uuid: &str) -> EsResult<()> {
        let fi = self.follow_index(uuid);
        let _g = fi.lock.lock().await;
        // Several passes: a rebase is followed by its tail, a stop by its flush.
        for _ in 0..8 {
            // The record as it is now (a pass may have changed it, and so may a request).
            let st = cluster.state();
            let Some(idx) = st.metadata.indices.values().find(|i| i.uuid == uuid).cloned() else { return Ok(()) };
            let Some(rec) = ccr::record(&st, uuid) else { return Ok(()) };
            if rec.status != FollowStatus::Following || idx.is_closed() {
                // A failed follower finishes its leader's last range first, when it may.
                let drain = rec.status == FollowStatus::Failed;
                let r = self.stop_index(cluster, &idx, drain).await.map_err(|e| self.classify(e).to_es(&self.cluster));
                *fi.last_error.lock() = r.as_ref().err().map(|e| e.reason().to_string());
                return r;
            }
            let pass = match self.follow_pass(cluster, &fi, &idx, &rec).await {
                Ok(p) => p,
                Err(e) => {
                    // A read that failed is tried again by the next look (Elasticsearch's
                    // `read_exceptions`); a lost cluster stops here.
                    let pe = self.classify(e);
                    let e = pe.to_es(&self.cluster);
                    *fi.last_error.lock() = Some(e.reason().to_string());
                    return Err(e);
                }
            };
            *fi.last_error.lock() = None;
            match pass {
                Pass::Again => continue,
                Pass::Done => return Ok(()),
                Pass::LeaderGone(why) => ccr::stop(cluster, uuid, FollowStatus::Failed, &why).await?,
                Pass::Denied(why) => ccr::stop(cluster, uuid, FollowStatus::Paused, &why).await?,
            }
        }
        Ok(())
    }

    /// Whether the follower may read its leader now, and under which name ([`FollowCheck`]),
    /// asked at most every [`FollowConfig::check_ttl`].
    async fn follow_check(&self, cluster: &Cluster, fi: &FollowIndex, rec: &FollowRecord) -> FollowCheck {
        let ttl = self.follow_config().check_ttl;
        if let Some((at, c)) = fi.check.lock().as_ref()
            && at.elapsed() < ttl
        {
            return c.clone();
        }
        let c = match cluster.config.links.as_ref() {
            Some(l) => l.follow_check(links::local_ref(cluster), &rec.remote_cluster, &rec.leader_cluster, &rec.leader_index_uuid).await,
            None => FollowCheck::Denied("this node reaches no linked clusters".into()),
        };
        *fi.check.lock() = Some((Instant::now(), c.clone()));
        c
    }

    /// One look at the leader of a following index: a rebase when a shard's base moved, else
    /// the tail.
    async fn follow_pass(&self, cluster: &Cluster, fi: &FollowIndex, idx: &Arc<IndexMeta>, rec: &FollowRecord) -> anyhow::Result<Pass> {
        // The grant gates everything: bootstraps and rebases, not only batches.
        let leader = match self.follow_check(cluster, fi, rec).await {
            FollowCheck::Granted { leader } => leader,
            FollowCheck::Gone => return Ok(Pass::LeaderGone("index_not_found_exception: the leader cluster was deleted".into())),
            FollowCheck::Denied(why) => return Ok(Pass::Denied(format!("security_exception: {why}"))),
            FollowCheck::Unknown(why) => {
                // Not cached: asked again by the next look, which reads nothing until it is told.
                *fi.check.lock() = None;
                anyhow::bail!("whether the leader may still be followed can't be told now: {why}");
            }
        };
        let store = &self.store;
        let view = store.look_at_leader(&leader, &rec.leader_index_uuid).await?;
        if view.gone() {
            // Its identity check said the cluster exists, and nothing of it is in the store: it
            // is being deleted, or was a moment ago.
            *fi.check.lock() = None;
            return Ok(Pass::LeaderGone("index_not_found_exception: the leader cluster was deleted".into()));
        }
        if !view.has_adoption() {
            // A tenure that doesn't know it's followed (or never served): ask its owner to say
            // what it adopted. Until it does, only what it wrote itself can be trusted.
            self.poke_leader(cluster, rec, &leader).await;
        }
        // The leader's state, when it moved.
        let Some(sv) = view.state_version() else { return Ok(Pass::Done) };
        let known = fi.leader.lock().clone().filter(|(v, _, _)| *v == sv);
        let (history, leader_idx) = match known {
            Some((_, h, i)) => (h, i),
            None => {
                let Some(state) = store.leader_state(&view, sv).await? else { return Ok(Pass::Done) };
                let i = ccr::index_in_state(&state.json, &rec.leader_index_uuid, cluster.dialect).map_err(|e| anyhow::anyhow!("the leader's state: {}", e.reason()))?.map(Arc::new);
                (state.history, i)
            }
        };
        // Which shards' bases moved.
        let mut rebase: Vec<(u32, Version, ShardManifest)> = Vec::new();
        let mut deleted = false;
        let shards = idx.number_of_shards();
        for n in 0..shards {
            let base = self.shard_state(&idx.uuid, n).and_then(|s| s.follow.lock().as_ref().map(|f| f.base));
            match view.shard(n) {
                LeaderShard::At(v) if base != Some(v) => {
                    let Some(m) = store.leader_manifest(&view, n, v).await? else { return Ok(Pass::Done) };
                    // A commit point of another history than the trusted state's (a reset under
                    // way: shards first, state last) isn't the leader's history yet.
                    if m.history.is_some() && m.history != history {
                        continue;
                    }
                    rebase.push((n, v, m));
                }
                LeaderShard::Deleted => deleted = true,
                LeaderShard::At(_) | LeaderShard::Untrusted | LeaderShard::Absent => {}
            }
        }
        // The tails of the shards that stay on their base (read before the look is confirmed).
        let cfg = self.follow_config();
        let mut tails: Vec<(u32, Arc<ShardState>, FollowBatch)> = Vec::new();
        if rebase.is_empty() && !deleted && leader_idx.is_some() {
            for n in 0..shards {
                let Some(st) = self.shard_state(&idx.uuid, n) else { continue };
                let Some((leader_shard, wal, after, progress, floor)) = st.follow.lock().as_ref().map(|f| (f.leader_shard.clone(), f.wal.clone(), f.after_seq_no, f.progress.clone(), f.floor.clone())) else { continue };
                let batch = store.read_follow_tail(Some(&view), &leader_shard, &wal, after, &progress, Some(&floor), cfg.read_bytes).await?;
                tails.push((n, st, batch));
            }
        }
        // Everything above was read on the look's strength: it stands only if the leader's
        // newest marker is still the one the look began with (a listing that starts now).
        if !store.confirm_leader(&view).await? {
            return Ok(Pass::Done);
        }
        *fi.leader.lock() = Some((sv, history.clone(), leader_idx.clone()));
        let Some(leader_idx) = leader_idx else {
            return Ok(Pass::LeaderGone(format!("index_not_found_exception: no such index [{}]", rec.leader_index)));
        };
        if deleted {
            return Ok(Pass::LeaderGone(format!("index_not_found_exception: no such index [{}]", rec.leader_index)));
        }
        if history != rec.leader_history {
            // Another history of the leader (a restore, a reset): the follower moves to it
            // whole. Every shard's base differs there, so the rebase below drops what was
            // buffered; nothing of two histories is ever served together.
            ccr::set_history(cluster, &idx.uuid, history.clone()).await.map_err(|e| anyhow::anyhow!("recording the leader's history: {}", e.reason()))?;
        }
        // The mapping the leader's operations need, before any of them is applied.
        ccr::sync_mapping(cluster, &idx.uuid, &leader_idx).await.map_err(|e| anyhow::anyhow!("copying the leader's mapping: {}", e.reason()))?;
        if !rebase.is_empty() {
            self.rebase_index(cluster, &idx.uuid, &leader, &rec.leader_index_uuid, history, rebase).await?;
            return Ok(Pass::Again);
        }
        let mut again = false;
        for (n, st, batch) in tails {
            again |= self.apply_tail(cluster, &idx.uuid, n, &st, batch, leader_idx.mapping_version)?;
        }
        self.checkpoint_due(fi, &idx.uuid, shards).await?;
        Ok(if again { Pass::Again } else { Pass::Done })
    }

    /// Asks the leader's owner, as the link, to say what its tenure adopted (best effort: the
    /// next look tries again).
    async fn poke_leader(&self, cluster: &Cluster, rec: &FollowRecord, leader: &str) {
        let Some(l) = cluster.config.links.clone() else { return };
        let mut req = links::system_request(cluster, "GET", "/_cluster/state/version");
        let ask = serde_json::json!({ "follower": links::local_ref(cluster), "index_uuid": rec.leader_index_uuid, "refresh": true });
        req.headers.push((ccr::AUTHORIZE_HEADER.into(), ask.to_string()));
        // On a task of its own (a request inside whatever asked the follower to look).
        let (local, alias, to, wait) = (links::local_ref(cluster).to_string(), rec.remote_cluster.clone(), leader.to_string(), links::wait(cluster));
        let sent = tokio::spawn(async move { tokio::time::timeout(wait, l.send(&local, &alias, &to, req)).await });
        match sent.await {
            Ok(Ok(Ok(r))) if r.status < 300 => {}
            Ok(Ok(Ok(r))) => tracing::debug!(cluster = self.cluster, leader, status = r.status, "the leader refused to say what it adopted"),
            Ok(Ok(Err(e))) => tracing::debug!(cluster = self.cluster, leader, error = %e.reason(), "asking the leader what it adopted failed"),
            Ok(Err(_)) => tracing::debug!(cluster = self.cluster, leader, "asking the leader what it adopted timed out"),
            Err(e) => tracing::debug!(cluster = self.cluster, leader, error = %e, "asking the leader what it adopted failed"),
        }
    }

    /// Opens follower index `uuid` again on new leader commit points (`rebase`: shard, version,
    /// commit point): each rebased shard's own commit point is written first, naming the
    /// leader's segments and ranges, so every range is named before an operation of it is
    /// applied. Shards whose base didn't move reopen on the commit point they have.
    async fn rebase_index(&self, cluster: &Cluster, uuid: &str, leader: &str, leader_uuid: &str, history: Option<String>, rebase: Vec<(u32, Version, ShardManifest)>) -> anyhow::Result<()> {
        let _g = self.opening.lock().await;
        let st = cluster.state();
        let Some(idx) = st.metadata.indices.values().find(|i| i.uuid == uuid).cloned() else { return Ok(()) };
        let now = unix_ms();
        // A shard that stopped following may have been committed as an ordinary shard since (a
        // forced flush attaches it): it lets go of this node's WAL before it follows again.
        let attached: Vec<Arc<ShardState>> = self.shards.lock().get(uuid).map(|m| m.values().cloned().collect()).unwrap_or_default();
        for s in attached {
            let _c = s.commit.lock().await;
            let w = s.wal.write().take();
            if let Some(w) = w {
                self.store.detach_shard(w).await?;
            }
        }
        let mut manifests: HashMap<u32, ShardManifest> = HashMap::new();
        for (n, v, m) in rebase {
            let shard = ShardId::new(uuid, n);
            let fm = follower_manifest(&m, v, leader, &ShardId::new(leader_uuid, n), history.clone(), now);
            manifests.insert(n, self.store.write_follow_manifest(&self.cluster, &shard, &fm).await?);
        }
        for n in 0..idx.number_of_shards() {
            if manifests.contains_key(&n) {
                continue;
            }
            // Its base stands: the commit point it has (with the cursor it reached, so a crash
            // after this point continues from there).
            if let Some(s) = self.shard_state(uuid, n) {
                let mut c = s.commit.lock().await;
                self.follow_checkpoint(&mut c, &s).await?;
                manifests.extend(c.manifest.clone().map(|m| (n, m)));
            }
        }
        let mut prepared = Vec::new();
        let mut numbers: Vec<(String, u32)> = Vec::new();
        for (n, m) in manifests {
            let rec = self.store.recovered(&self.cluster, &ShardId::new(uuid, n), m);
            let (key, p) = self.recover_shard(rec).await.with_context(|| format!("opening follower shard [{uuid}][{n}] on its leader's segments"))?;
            if p.numbers.len() > numbers.len() {
                numbers = p.numbers.clone();
            }
            prepared.push((key, p));
        }
        {
            // The shards the engine opens next come from `prepared`; what this instance held of
            // the index is dropped with the old engine.
            let mut p = self.prepared.lock();
            self.shards.lock().remove(uuid);
            for (key, pr) in prepared {
                p.insert(key, pr);
            }
        }
        self.opening_now.store(true, Ordering::SeqCst);
        let opened = cluster.engine.reopen_seeded(cluster, &st, &idx, &numbers);
        self.opening_now.store(false, Ordering::SeqCst);
        // Whatever wasn't opened must not wait for a replay that never comes.
        self.prepared.lock().retain(|(u, _), _| u != uuid);
        opened.map_err(|e| anyhow::anyhow!("opening follower index [{}] on its leader's segments: {}", idx.name, e.reason()))?;
        let states: Vec<Arc<ShardState>> = self.shards.lock().get(uuid).map(|m| m.values().cloned().collect()).unwrap_or_default();
        for s in states {
            let mut c = s.commit.lock().await;
            // Nothing of the node's own WAL to replay: the tail is the leader's.
            c.recovery = None;
            *s.follow.lock() = c.manifest.as_ref().and_then(FollowShard::of);
            s.needs_replay.store(false, Ordering::SeqCst);
        }
        self.has_prepared.store(!self.prepared.lock().is_empty(), Ordering::SeqCst);
        Ok(())
    }

    /// Applies what a tail read brought, file by file, moving the cursor over each file
    /// applied. An operation that needs a newer mapping than the follower has holds its file
    /// (and what follows) for the next look. Returns whether more may be waiting.
    fn apply_tail(&self, cluster: &Cluster, uuid: &str, n: u32, st: &ShardState, batch: FollowBatch, leader_mapping: u64) -> anyhow::Result<bool> {
        let state = cluster.state();
        let Some(idx) = state.metadata.indices.values().find(|i| i.uuid == uuid).cloned() else { return Ok(false) };
        // The engine's field table follows the mapping just copied.
        let ie = cluster.engine.index(cluster, &state, &idx).map_err(|e| anyhow::anyhow!("opening follower index [{}]: {}", idx.name, e.reason()))?;
        let se = ie.shard(n);
        let mut applied = 0u64;
        let mut held = false;
        let files = batch.files.len();
        if let Some(f) = st.follow.lock().as_mut() {
            f.open_current = !batch.stale_tenure;
        }
        let fill = |st: &ShardState| {
            let mut g = st.follow.lock();
            if let Some(f) = g.as_mut()
                && !f.filled
            {
                // The leader filled its holes here, after its replay, without a WAL record.
                se.shard.fill_seq_no_gaps();
                f.filled = true;
            }
        };
        'files: for (i, (range, file, ops)) in batch.files.into_iter().enumerate() {
            if batch.boundary == Some(i) {
                fill(st);
            }
            for op in &ops {
                if op.mapping_version > leader_mapping {
                    held = true;
                    break 'files;
                }
                let logged = record::decode(&op.payload).with_context(|| format!("the leader's WAL record at seq_no {} of shard {}", op.seq_no, st.id))?;
                se.logged(&logged);
                if let Err(e) = cluster.engine.replay(&cluster.scripts, &state, &idx, n, &logged) {
                    if e.reason().contains("the mapping lacks fields") {
                        // The leader's state with the mapping isn't in the store yet (or isn't
                        // trusted yet): hold the record until it is.
                        held = true;
                        break 'files;
                    }
                    // Accepted by the leader once; refusing it here means the shard changed
                    // under it. Keep the rest of the history, as a recovery does.
                    tracing::error!(shard = %st.id, seq_no = op.seq_no, error = %e.reason(), "applying a leader's operation failed");
                    se.shard.mark_seq_no_processed(op.seq_no);
                }
                applied += 1;
            }
            if let Some(f) = st.follow.lock().as_mut() {
                let c = &mut f.progress.cursor[range];
                *c = Some(c.map_or(file, |x| x.max(file)));
                f.held_at = unix_ms();
            }
        }
        if !held {
            if batch.boundary == Some(files) {
                fill(st);
            }
            // Files known skipped move the cursor too.
            if let Some(f) = st.follow.lock().as_mut()
                && f.progress != batch.after
            {
                for (c, a) in f.progress.cursor.iter_mut().zip(&batch.after.cursor) {
                    *c = (*c).max(*a);
                }
                f.held_at = unix_ms();
            }
        }
        if applied > 0 {
            self.replayed.fetch_add(applied, Ordering::Relaxed);
            if se.shard.refresh().map_err(|e| anyhow::anyhow!("refreshing follower shard {}: {e}", st.id))? {
                se.clear_request_cache();
            }
        }
        Ok(!held && files > 0)
    }

    /// Writes the shard's commit point again with its cursor, when the cursor moved since the
    /// last one: what an unload, a `_flush` and the periodic checkpoint do for a following
    /// shard. Nothing else of a following shard is ever committed.
    pub(super) async fn follow_checkpoint(&self, c: &mut Commit, st: &ShardState) -> anyhow::Result<()> {
        let Some((cursor, held_at)) = st.follow.lock().as_ref().filter(|f| f.progress != f.written && f.progress.cursor.iter().zip(&f.written.cursor).any(|(p, w)| p > w)).map(|f| (f.progress.clone(), f.held_at)) else {
            return Ok(());
        };
        let Some(mut m) = c.manifest.clone() else { return Ok(()) };
        let Some(f) = m.follow.as_mut() else { return Ok(()) };
        // Never back: an instance that re-reads from the start has a floor above its progress.
        f.cursor = cursor.cursor.iter().zip(f.cursor.iter().chain(std::iter::repeat(&None))).map(|(p, w)| (*p).max(*w)).collect();
        f.held_at = held_at;
        let written = self.store.write_follow_manifest(&self.cluster, &st.id, &m).await?;
        c.manifest = Some(written);
        if let Some(f) = st.follow.lock().as_mut() {
            f.written = cursor;
        }
        Ok(())
    }

    async fn checkpoint_due(&self, fi: &FollowIndex, uuid: &str, shards: u32) -> anyhow::Result<()> {
        let every = self.follow_config().checkpoint;
        let due = fi.checkpointed.lock().is_none_or(|at| at.elapsed() >= every);
        if !due {
            return Ok(());
        }
        *fi.checkpointed.lock() = Some(Instant::now());
        for n in 0..shards {
            if let Some(s) = self.shard_state(uuid, n) {
                let mut c = s.commit.lock().await;
                self.follow_checkpoint(&mut c, &s).await?;
            }
        }
        Ok(())
    }

    /// Stops the shards of a follower index that still name their leader's WAL: the stop point
    /// first, then what it takes to reach it, then the flush. `drain`: the leader is gone, so
    /// its last range is finished first when no later owner can contradict that.
    async fn stop_index(&self, cluster: &Cluster, idx: &Arc<IndexMeta>, drain: bool) -> anyhow::Result<()> {
        let states: Vec<(u32, Arc<ShardState>)> = self.shards.lock().get(&idx.uuid).map(|m| m.iter().map(|(n, s)| (*n, s.clone())).collect()).unwrap_or_default();
        if states.iter().all(|(_, s)| !Self::is_following(s) && !s.follow_stopping.load(Ordering::SeqCst)) {
            return Ok(());
        }
        let state = cluster.state();
        let ie = cluster.engine.index(cluster, &state, idx).map_err(|e| anyhow::anyhow!("opening follower index [{}]: {}", idx.name, e.reason()))?;
        for (n, st) in states {
            let mut c = st.commit.lock().await;
            if c.deleted || c.detached {
                continue;
            }
            let following = st.follow.lock().as_ref().map(|f| (f.leader_shard.clone(), f.wal.clone(), f.after_seq_no, f.progress.clone(), f.floor.clone(), f.open_current));
            if let Some((leader_shard, wal, after, progress, floor, open_current)) = following {
                // What this instance applied, or an earlier one did (a stop right after a load
                // must not close the ranges below what the shard served before).
                let reach = TailProgress { cursor: progress.cursor.iter().zip(&floor.cursor).map(|(p, f)| (*p).max(*f)).collect() };
                // A drain is sound only for the tenure the follower was reading: an open range
                // of an earlier one may hold a deposed owner's late object.
                let closed = if drain && open_current { self.store.drain_ranges(&wal, &reach, true).await? } else { search_store::close_at_cursor(&wal, &reach) };
                // The stop point, durable before anything else: a crash from here reloads to it.
                let Some(mut m) = c.manifest.clone() else { continue };
                let Some(f) = m.follow.as_mut() else { continue };
                f.state = FollowState::Stopping;
                f.held_at = unix_ms();
                // The cursor in the closed ranges' own order: all of each is the stop point.
                f.cursor = closed.iter().map(|s| s.to).collect();
                m.wal = closed.clone();
                c.manifest = Some(self.store.write_follow_manifest(&self.cluster, &st.id, &m).await?);
                *st.follow.lock() = None;
                st.follow_stopping.store(true, Ordering::SeqCst);
                // What the stop point holds that this instance hasn't applied: the rest of a
                // drained range, or everything when it just loaded.
                let mut at = TailProgress { cursor: closed.iter().map(|s| wal.iter().position(|w| w.node == s.node && w.from == s.from && w.epoch == s.epoch).and_then(|i| progress.cursor.get(i).copied().flatten())).collect() };
                let state = cluster.state();
                let Some(idx) = state.metadata.indices.values().find(|i| i.uuid == idx.uuid).cloned() else { continue };
                let se = ie.shard(n);
                let mut filled = false;
                loop {
                    let batch = self.store.read_follow_tail(None, &leader_shard, &closed, after, &at, None, self.follow_config().read_bytes).await?;
                    let more = batch.waiting.is_some() && !batch.files.is_empty();
                    for (i, (_, _, ops)) in batch.files.iter().enumerate() {
                        if batch.boundary == Some(i) && !filled {
                            se.shard.fill_seq_no_gaps();
                            filled = true;
                        }
                        for op in ops {
                            let logged = record::decode(&op.payload).with_context(|| format!("the leader's WAL record at seq_no {} of shard {}", op.seq_no, st.id))?;
                            se.logged(&logged);
                            // The stored mapping is what there is now: an operation it can't
                            // take is counted as the leader's own replay counts it.
                            if let Err(e) = cluster.engine.replay(&cluster.scripts, &state, &idx, n, &logged) {
                                tracing::error!(shard = %st.id, seq_no = op.seq_no, error = %e.reason(), "applying a leader's operation failed");
                                se.shard.mark_seq_no_processed(op.seq_no);
                            }
                        }
                    }
                    if batch.boundary == Some(batch.files.len()) && !filled {
                        se.shard.fill_seq_no_gaps();
                        filled = true;
                    }
                    at = batch.after;
                    if !more {
                        break;
                    }
                }
                se.shard.refresh().map_err(|e| anyhow::anyhow!("refreshing follower shard {}: {e}", st.id))?;
            }
            if st.follow_stopping.load(Ordering::SeqCst) && !st.needs_replay.load(Ordering::SeqCst) {
                // What it applied goes into segments of its own, and the commit point lets go
                // of the leader's WAL.
                self.full_commit_locked(&mut c, &ie, n, &st, true, None, true).await?;
                st.follow_stopping.store(false, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    /// A shard that just opened (a load): a following one keeps its leader's ranges for the
    /// follow task (replay would freeze another node's open range); one that was stopping
    /// replays its closed ranges as any shard replays its WAL, and finishes stopping after.
    /// Returns whether the ordinary replay should run.
    pub(super) fn opened_follower(&self, c: &mut Commit, st: &ShardState) -> bool {
        let Some(f) = c.manifest.as_ref().and_then(|m| m.follow.as_ref()) else { return true };
        match f.state {
            FollowState::Following => {
                *st.follow.lock() = c.manifest.as_ref().and_then(FollowShard::of);
                c.recovery = None;
                false
            }
            FollowState::Stopping => {
                st.follow_stopping.store(true, Ordering::SeqCst);
                true
            }
            FollowState::Stopped => true,
        }
    }

    /// Starts the cluster's follow task when a follower index has work: it looks at the
    /// leaders every [`FollowConfig::poll`] and ends when nothing follows any more.
    pub fn ensure_follow_task(self: &Arc<Self>, cluster: &Arc<Cluster>) {
        if !self.follow_busy(cluster) || self.follow_task.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        let weak = Arc::downgrade(cluster);
        let guard = TaskGuard::new(&self.tasks);
        tokio::spawn(async move {
            let _guard = guard;
            loop {
                let closing = me.closing.notified();
                if me.closed.load(Ordering::SeqCst) {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(me.follow_config().poll) => {}
                    _ = closing => break,
                }
                let Some(cl) = weak.upgrade() else { break };
                if me.closed.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(e) = me.follow_settle(&cl, None).await {
                    tracing::debug!(cluster = me.cluster, error = %e.reason(), "following failed; trying again");
                }
                if !me.follow_busy(&cl) {
                    me.follow_task.store(false, Ordering::SeqCst);
                    // A follow made while this decided: take the job back.
                    if me.follow_busy(&cl) && !me.follow_task.swap(true, Ordering::SeqCst) {
                        continue;
                    }
                    return;
                }
            }
            me.follow_task.store(false, Ordering::SeqCst);
        });
    }

    /// The leader's side ([`FollowStorage::make_followable`]).
    async fn followable(&self, cluster: &Cluster) -> anyhow::Result<Option<String>> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(super::Unloaded.into());
        }
        if self.store.epoch(&self.cluster) == 0 {
            // No ownership epochs: one writer, nothing to adopt, and the history id is only
            // needed to tell restores apart, which an id given now does as well.
            if self.store.history(&self.cluster).is_none() {
                self.store.roll_history(&self.cluster);
                cluster.update(|_| Ok(())).await.map_err(|e| anyhow::anyhow!("saving the cluster's history id: {}", e.reason()))?;
            }
            return Ok(self.store.history(&self.cluster));
        }
        if self.store.history(&self.cluster).is_none() {
            // A cluster from before history ids gets one at its first followed load; the state
            // written now carries it, and is what makes it the cluster's.
            self.store.roll_history(&self.cluster);
            cluster.update(|_| Ok(())).await.map_err(|e| anyhow::anyhow!("saving the cluster's history id: {}", e.reason()))?;
        }
        // What this tenure read after its claim, from what the store kept of that read.
        self.store.write_adoption(&self.cluster).await?;
        // Shards that replayed a previous tenure's records and wrote nothing since: their
        // freeze is only in memory until they attach. Written now, a follower waits for one
        // write, not for this cluster's next flush.
        for st in self.all_shards() {
            let mut c = st.commit.lock().await;
            if c.deleted || c.detached || c.replayed == 0 || st.wal.read().is_some() || st.needs_replay.load(Ordering::SeqCst) || Self::is_following(&st) || st.follow_stopping.load(Ordering::SeqCst) {
                continue;
            }
            self.attach(&mut c, &st).await?;
        }
        Ok(self.store.history(&self.cluster))
    }
}

#[async_trait::async_trait]
impl FollowStorage for ClusterData {
    async fn make_followable(&self, cluster: &Cluster) -> EsResult<Option<String>> {
        self.followable(cluster).await.map_err(|e| self.classify(e).to_es(&self.cluster))
    }

    async fn leader_state(&self, leader: &str, index_uuid: &str) -> EsResult<LeaderState> {
        let read = async {
            let view = self.store.look_at_leader(leader, index_uuid).await?;
            let Some(v) = view.state_version() else { return Ok(None) };
            let Some(state) = self.store.leader_state(&view, v).await? else { return Ok(None) };
            anyhow::Ok(self.store.confirm_leader(&view).await?.then_some(state))
        };
        match read.await.map_err(es)? {
            Some(s) => Ok(LeaderState { json: s.json, history: s.history }),
            None => Err(EsError::new(503, "status_exception", format!("cluster [{leader}] has no state a follower can trust yet; try again"))),
        }
    }

    async fn settle(&self, cluster: &Cluster, index_uuid: Option<&str>) -> EsResult<()> {
        // On a task of its own: a rebase opens an index and replays operations, a stop flushes,
        // and neither fits on top of the frames of the request that asked.
        let (Some(me), Some(cl)) = (self.me.upgrade(), self.bound.get().and_then(Weak::upgrade)) else { return self.follow_settle(cluster, index_uuid).await };
        let only = index_uuid.map(str::to_string);
        let guard = TaskGuard::new(&self.tasks);
        tokio::spawn(async move {
            let _guard = guard;
            me.follow_settle(&cl, only.as_deref()).await
        })
        .await
        .unwrap_or_else(|e| Err(EsError::internal(format!("settling follower indices failed: {e}"))))
    }

    async fn released(&self, _cluster: &Cluster, index_uuid: &str, shards: u32) -> EsResult<bool> {
        for n in 0..shards {
            let shard = ShardId::new(index_uuid, n);
            if let Some(st) = self.shard_state(index_uuid, n)
                && (Self::is_following(&st) || st.follow_stopping.load(Ordering::SeqCst))
            {
                return Ok(false);
            }
            // The store's word: an unfollow removes the record, and with it whoever would
            // finish a stop.
            let m = self.store.read_manifest(&self.cluster, &shard).await.map_err(es)?;
            if m.as_ref().and_then(|m| m.follow.as_ref()).is_some_and(|f| f.holds_wal()) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The index engine a follower's operations go to (for tests of this module's users).
#[doc(hidden)]
pub fn engine_of(cluster: &Cluster, uuid: &str) -> Option<Arc<IndexEngine>> {
    cluster.engine.loaded(uuid)
}
