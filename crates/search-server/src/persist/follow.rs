//! Follower indices: a cluster's indices that follow another cluster's in the same object
//! store (cross-cluster replication; docs/search/cross-cluster-replication.md, section 2).
//!
//! search-es keeps each follower index's **follow record** (who it follows, its status) and
//! answers the `_ccr` API; search-store says what of a leader may be trusted and reads its WAL
//! tail. This module is what brings a follower index's shards to what its record says
//! ([`ClusterData::follow_settle`]), from requests that change a record, from a load, and from
//! the cluster's follow task:
//!
//! - **Following** (the record says so and the index is open): each shard's state is one trusted
//!   leader commit point M plus the replay of M's WAL ranges up to the shard's cursor.
//!   - When the leader's newest trusted commit point isn't the shard's base (its first one, a
//!     leader flush or merge, a new tenure's freeze, a reset or restore), the follower **rebases**
//!     ([`ClusterData::rebase_index`]). Its own commit point on the new base is written first,
//!     with the cursor it had carried onto the new base's ranges, so every range is named
//!     before an operation of it is applied and what the follower served is never less than
//!     its durable stop point. The index is then built again on the new base's segments beside
//!     the one that serves, brought to that carried cursor, and only then put in its place: a
//!     search never sees less than the one before it did.
//!   - Otherwise it reads the tail past its cursor, lists the leader's states again (a mapping
//!     is saved before the operation that needs it is logged, so when the newest state is
//!     still the one the look began with, the mapping the follower has is at least as new as
//!     every operation it read), confirms the leader's ownership marker didn't move while it
//!     read, and applies the operations as a recovery applies them (by `seq_no`, so applying
//!     one twice is a no-op). An operation the follower can't apply is **held**, with every
//!     one after it, never skipped: it is applied when a newer mapping arrives, or comes with
//!     the leader's segments at its next commit point.
//!   - The follower's commit point is rewritten with the cursor when the cursor moved and
//!     [`FollowConfig::checkpoint`] passed. Its `held_at` is when the cursor or the base last
//!     moved in a shard that serves it: a rebase that can't open its commit point keeps the
//!     time of the one before, so garbage collection lets go of the leader's WAL an hour after
//!     a follower stopped making progress, however it is stuck.
//!   - A following shard never takes the ordinary commit path: a `_flush`, the unload's commit
//!     and a snapshot's write the cursor and nothing else. It flushes no segment and writes no
//!     WAL record of its own.
//! - **Stopped** (paused, failed, or the index is closed), in three steps a failure can
//!   interrupt and a later look or a load continues ([`ClusterData::stop_follower`]):
//!   1. the stop point: its ranges closed at what the shard served (this instance's cursor or
//!      an earlier one's, whichever is further), in one commit point;
//!   2. every operation up to the stop point applied ([`StopReplay`]): the flush waits for
//!      this, and a read that fails leaves it pending;
//!   3. the flush into segments of its own, and a commit point without the leader's ranges.
//!
//!   A follower whose leader index is gone first reads its leader's last range to its end (a
//!   drain), when the look that finds it gone says the range's tenure was the leader's last
//!   ([`ClusterData::drain_tenure`]): no later owner can contradict that one. From then on it
//!   is an ordinary shard that happens to share segments: it sleeps safely, and its first
//!   write (after unfollow) attaches it lazily.
//!
//! **Pace.** Each follower index is looked at every [`FollowConfig::poll`] while its looks find
//! something, and half as often after each look that finds nothing or fails, down to every
//! [`FollowConfig::idle_poll`]: an idle follower's first new operation waits that long at
//! most, the ones after it a poll. [`FollowConfig::concurrency`] indices are looked at at
//! once, so one slow leader doesn't hold the others back.

use super::record;
use super::{ClusterData, Commit, NUMBERS_KEY, PersistError, RETENTION_KEY, ShardState, TOMBSTONES_KEY, TaskGuard, unix_ms};
use anyhow::Context;
use parking_lot::Mutex;
use search_es::engine::{Engine, IndexEngine, MAPPING_BEHIND};
use search_es::meta::{ClusterState, IndexMeta};
use search_es::remote::links::{self, FollowCheck};
use search_es::xpack::ccr::{self, FollowRecord, FollowStatus, FollowStorage, LeaderState};
use search_es::{Cluster, EsError, EsResult};
use search_store::{Follow, FollowBatch, FollowState, LeaderShard, Reached, ShardId, ShardManifest, TailProgress, Version, WalSource};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// How a cluster's follower indices are driven.
#[derive(Clone, Copy, Debug)]
pub struct FollowConfig {
    /// How often a following index looks at its leader while its looks find something.
    /// Followers poll in slice 1a (the leader's notification comes with slice 1b).
    pub poll: Duration,
    /// The longest a following index waits between looks: the wait doubles after each look
    /// that moved nothing (or failed) up to this, and goes back to `poll` when one moves. An
    /// idle follower's first new operation is this late at most.
    pub idle_poll: Duration,
    /// How often, at most, a following shard's commit point is rewritten with its cursor.
    pub checkpoint: Duration,
    /// Bytes of operations one tail read buffers per shard before applying them.
    pub read_bytes: usize,
    /// How long a leader's answer to "may I follow" is reused.
    pub check_ttl: Duration,
    /// The most follower indices one cluster may have: each costs object-store requests for
    /// as long as it follows.
    pub max_indices: usize,
    /// Follower indices of one cluster looked at at once.
    pub concurrency: usize,
    /// How long a follower goes by its leader's word that there is nothing new
    /// ([`FollowCheck::Granted`]'s `mark`) before it looks for itself.
    pub full_look: Duration,
    /// How often, at most, a node says that its leaders have something new.
    pub raise_every: Duration,
}

impl Default for FollowConfig {
    fn default() -> Self {
        FollowConfig {
            poll: Duration::from_secs(1),
            idle_poll: Duration::from_secs(30),
            checkpoint: Duration::from_secs(600),
            read_bytes: 32 << 20,
            check_ttl: Duration::from_secs(10),
            max_indices: 64,
            concurrency: 4,
            full_look: Duration::from_secs(600),
            raise_every: Duration::from_secs(30),
        }
    }
}

/// How long the leader's owner is left alone after it was asked for its adoption record,
/// doubling from the first to the second.
const POKE_BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// How many files its leader's node may log until a follower looks again, whatever its leader says:
/// a look reads through all of them, everybody's, before it comes to what its leader wrote.
const FILES_BETWEEN: u64 = 600;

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
    /// What the shard's commit point says was applied before (by an earlier instance, or on
    /// the base before this one): the least a stop keeps.
    floor: TailProgress,
    /// The cursor in the newest commit point written.
    written: TailProgress,
    /// Unix ms the cursor or the base last moved.
    held_at: u64,
    /// The `seq_no` holes at the tenure boundary were filled.
    filled: bool,
}

impl FollowShard {
    /// What the shard serves or has served: this instance's cursor or the floor, per range.
    fn reach(&self) -> TailProgress {
        TailProgress { cursor: self.progress.cursor.iter().zip(&self.floor.cursor).map(|(p, f)| (*p).max(*f)).collect() }
    }

    /// Whether this instance applied everything up to the floor.
    fn at_floor(&self) -> bool {
        self.progress.cursor.iter().zip(&self.floor.cursor).all(|(p, f)| p >= f)
    }
}

/// A stopping shard's way to its stop point: the closed ranges of its commit point and how
/// far this instance applied them. The flush runs only once it is gone.
pub(super) struct StopReplay {
    leader_shard: ShardId,
    closed: Vec<WalSource>,
    after_seq_no: i64,
    at: TailProgress,
}

/// An operation of the leader's WAL the follower can't apply: it holds its file and everything
/// after it, and is never dropped. The error of a pass that met one.
#[derive(Debug)]
pub(super) struct Stuck(pub String);

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Stuck {}

/// What holds the follower, when `e` is (or wraps) a [`Stuck`].
fn stuck_of(e: &anyhow::Error) -> Option<String> {
    e.downcast_ref::<Stuck>().map(|s| s.0.clone())
}

/// One warn line for what one shard's stop replay dropped, when the replay ends.
struct DropLine<'a> {
    shard: &'a ShardId,
    count: u64,
    first: Option<i64>,
}

impl Drop for DropLine<'_> {
    fn drop(&mut self) {
        if self.count > 0 {
            tracing::warn!(shard = %self.shard, dropped = self.count, first_seq_no = self.first, "an unfollow dropped operations its follower couldn't apply");
        }
    }
}

/// One follower shard's counters for `_ccr/stats`.
#[derive(Clone, Debug, Default)]
struct Tally {
    leader_checkpoint: Option<i64>,
    read_ms: u64,
    reads_ok: u64,
    reads_failed: u64,
    ops_read: u64,
    bytes_read: u64,
    write_ms: u64,
    writes_ok: u64,
    ops_written: u64,
    last_read: Option<Instant>,
    /// The read that last failed and is tried again: how many times in a row, the error's type
    /// and reason.
    read_error: Option<(u64, String, String)>,
    /// What the shard had applied when last seen: shown while its engine isn't loaded (closed).
    follower: Option<(i64, i64)>,
}

/// What the follow task remembers of one follower index between looks.
#[derive(Default)]
pub(super) struct FollowIndex {
    /// One pass at a time.
    lock: tokio::sync::Mutex<()>,
    check: Mutex<Option<(Instant, FollowCheck)>>,
    /// The leader's state last read.
    leader: Mutex<Option<LeaderSeen>>,
    checkpointed: Mutex<Option<Instant>>,
    /// What holds the follower index: an operation it read and can't apply (while it follows,
    /// at a catch-up, or on the way to a stop point). `_ccr/info` shows it
    /// ([`FollowStorage::stuck`]); a read that fails and is tried again isn't it.
    pub(super) stuck: Mutex<Option<String>>,
    /// Set while an unfollow that chose to drop what holds the follower runs
    /// ([`FollowStorage::drop_held`], cleared when it ends however it ends): a stop then counts
    /// an operation it can't apply and goes on.
    dropping: std::sync::atomic::AtomicBool,
    /// What such stops dropped, until an unfollow answers with it ([`FollowStorage::take_dropped`]):
    /// a count, and the first [`ccr::DROPPED_NAMED`] named. Kept when the stop fails partway,
    /// because what it dropped stays dropped.
    dropped: Mutex<ccr::Dropping>,
    /// Looks in a row that started over because the leader's state moved during them.
    restarts: std::sync::atomic::AtomicU32,
    /// What `_ccr/stats` shows, by shard, since this instance of the index was loaded.
    tallies: Mutex<HashMap<u32, Tally>>,
    /// When this instance began following (`time_since_last_read_millis` before a first read).
    since: Mutex<Option<Instant>>,
    /// When its leader last said it shipped something this index reads
    /// ([`ClusterData::follow_notified`]).
    notified: Mutex<Option<Instant>>,
    /// When it last looked: a notification makes it due no sooner than a poll after that.
    looked: Mutex<Option<Instant>>,
    /// Its last settle stopped with more to read (it used every pass): it looks again a poll
    /// later, whatever notifications say.
    backlog: std::sync::atomic::AtomicBool,
    /// A notification made it due (at its `pace`), not yet looked at: the follow task wakes for
    /// it, not after a poll.
    woken: std::sync::atomic::AtomicBool,
    /// The leader's newest state whose mapping of the leader index the follower copied: a
    /// drain's search for a later mapping stops there.
    mapped: Mutex<Option<Version>>,
    /// Commit points a rebase wrote and then couldn't open, by shard: the next try opens them
    /// again instead of writing them again.
    rebased: Mutex<HashMap<u32, ShardManifest>>,
    /// When the follow task looks next (`None`: now) and how long it waited last.
    pace: Mutex<(Option<Instant>, Duration)>,
    /// When the leader's owner was last asked for its adoption record, and how long to leave
    /// it alone.
    poked: Mutex<Option<(Instant, Duration)>>,
    /// The leader's mark before the last look that left nothing open, and until when it may
    /// stand for a look.
    settled: Mutex<Option<(String, Instant)>>,
    /// Where its shards stood in their leader's open WAL ranges after that look, and when.
    stood: Mutex<Option<(Instant, HashMap<u32, Stand>)>>,
}

/// A place in an open WAL range: the node, where the range starts, the last file passed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stand {
    node: String,
    from: u64,
    file: u64,
}

/// How many files the node behind `now` logged since `before`. None: it can't be told, they aren't
/// of the same ranges.
fn logged_since(before: &HashMap<u32, Stand>, now: &HashMap<u32, Stand>) -> Option<u64> {
    let mut most = 0;
    for (n, s) in now {
        let b = before.get(n).filter(|b| (&b.node, b.from) == (&s.node, s.from))?;
        most = most.max(s.file.saturating_sub(b.file));
    }
    Some(most)
}

/// How long until [`FILES_BETWEEN`] more files, going by `files` in `over`; `most` at most.
fn until_too_many(files: u64, over: Duration, most: Duration) -> Duration {
    match files {
        0 => most,
        n => most.min(over.mul_f64(FILES_BETWEEN as f64 / n as f64)),
    }
}

/// What a follower index kept of its leader's cluster state.
#[derive(Clone)]
struct LeaderSeen {
    version: Version,
    history: Option<String>,
    /// The leader index in it (`None`: it isn't there).
    index: Option<Arc<IndexMeta>>,
}

/// How long index `uuid` may go by its leader's mark from `now_ms` on: until its own moment in
/// every `period`, so that the followers of a node don't all look in the same second.
fn until_full_look(uuid: &str, period: Duration, now_ms: u64) -> Duration {
    let period = (period.as_millis() as u64).max(1);
    let own = uuid.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3)) % period;
    Duration::from_millis(period - (now_ms % period + period - own) % period)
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
    /// An operation is held (and why): nothing after it is applied until it can be.
    Held(String),
    /// The leader cluster or the leader index is gone.
    LeaderGone(String),
    /// The follower may not read its leader (any more).
    Denied(String),
}

/// What applying a batch of a shard's tail came to.
struct Applied {
    /// Files were applied (or passed): more may be waiting.
    moved: bool,
    /// Operations applied.
    applied: u64,
    /// The operation that couldn't be applied, and why: it and everything after it wait.
    held: Option<String>,
}

/// A follower shard's commit point on leader commit point `m` (version `v`): the leader's
/// segments and ranges, and what recovery needs of its commit data (field numbering, recent
/// tombstones, the retention lease). Nothing of the leader's running statistics. `cursor`:
/// where the follower already stands in `m`'s ranges.
fn follower_manifest(m: &ShardManifest, v: Version, leader: &str, leader_shard: &ShardId, history: Option<String>, held_at: u64, cursor: Vec<Option<u64>>) -> ShardManifest {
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
    out.follow = Some(Follow { leader: leader.to_string(), shard: leader_shard.clone(), history, base: v, cursor, held_at, state: FollowState::Following, reached: Vec::new() });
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
        })
    }
}

/// How far a follower shard got in its leader's WAL, from its commit point `m` (and, while it
/// follows in this instance, from `live`), when that was the leader history `history` of
/// leader shard `leader_shard`: what a rebase carries onto its new base.
fn reached_of(m: Option<&ShardManifest>, live: Option<&FollowShard>, history: &Option<String>, leader_shard: &ShardId) -> Vec<Reached> {
    let Some(f) = m.and_then(|m| m.follow.as_ref()) else { return Vec::new() };
    // Another history (a restore, a reset) or another leader shard: nothing carries over.
    if f.history != *history || f.shard != *leader_shard {
        return Vec::new();
    }
    match (live, f.state, m) {
        (Some(l), _, _) => Reached::of(&l.wal, &l.reach().cursor),
        (None, FollowState::Stopped, _) => f.reached.clone(),
        (None, _, Some(m)) => Reached::of(&m.wal, &f.cursor),
        (None, _, None) => Vec::new(),
    }
}

impl ClusterData {
    /// The loaded cluster this stores (once, at its load).
    pub fn bind(&self, cluster: &Arc<Cluster>) {
        let _ = self.bound.set(Arc::downgrade(cluster));
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let _ = self.rt.set(rt);
        }
        // What was logged while it loaded.
        self.notify_followers();
    }

    pub fn set_follow_config(&self, cfg: FollowConfig) {
        *self.follow_cfg.lock() = cfg;
    }

    pub(super) fn follow_config(&self) -> FollowConfig {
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

    /// Brings every follower index (or the one named) to what its record says, once, now. The
    /// first error is returned after every index had its turn.
    pub async fn follow_settle(&self, cluster: &Cluster, only: Option<&str>) -> EsResult<()> {
        let st = cluster.state();
        let uuids: Vec<String> = ccr::followers(&st).into_iter().map(|(idx, _)| idx.uuid.clone()).filter(|u| only.is_none_or(|o| o == u)).collect();
        self.settle_many(cluster, uuids, false).await
    }

    /// One round of the follow task: the follower indices whose look is due.
    async fn follow_round(&self, cluster: &Cluster) -> EsResult<()> {
        let st = cluster.state();
        let now = Instant::now();
        let uuids: Vec<String> = ccr::followers(&st).into_iter().map(|(idx, _)| idx.uuid.clone()).filter(|u| self.follow_index(u).pace.lock().0.is_none_or(|due| due <= now)).collect();
        self.settle_many(cluster, uuids, true).await
    }

    /// How long the follow task sleeps: until the first follower index is due, a poll at least.
    fn next_look(&self, cluster: &Cluster) -> Duration {
        let poll = self.follow_config().poll;
        let now = Instant::now();
        let st = cluster.state();
        let due = |uuid: &str| self.follow_index(uuid).pace.lock().0.map_or(Duration::ZERO, |due| due.saturating_duration_since(now));
        let first = ccr::followers(&st).iter().map(|(idx, _)| due(&idx.uuid)).min();
        // One a notification made due is looked at when it's due, not a poll later.
        let notified = ccr::followers(&st).iter().filter(|(idx, _)| self.follow_index(&idx.uuid).woken.load(Ordering::Relaxed)).map(|(idx, _)| due(&idx.uuid)).min();
        let polled = first.unwrap_or(poll).max(poll);
        notified.map_or(polled, |n| n.min(polled))
    }

    /// Settles follower indices `uuids`, [`FollowConfig::concurrency`] at once. `by_mark`: one
    /// whose leader says it wrote nothing new needn't look.
    async fn settle_many(&self, cluster: &Cluster, uuids: Vec<String>, by_mark: bool) -> EsResult<()> {
        use futures::StreamExt;
        if self.closed.load(Ordering::SeqCst) {
            return Err(PersistError::Lost(super::Unloaded.to_string()).to_es(&self.cluster));
        }
        // (Futures built in a loop, not an iterator closure: those aren't provably `Send` in a
        // spawned request future.)
        let mut futs = Vec::with_capacity(uuids.len());
        for u in &uuids {
            futs.push(self.settle_paced(cluster, u, by_mark));
        }
        let results: Vec<EsResult<bool>> = futures::stream::iter(futs).buffer_unordered(self.follow_config().concurrency.max(1)).collect().await;
        // Follow state of indices that are gone.
        let st = cluster.state();
        self.follows.lock().retain(|u, _| st.metadata.indices.values().any(|i| &i.uuid == u));
        match results.into_iter().find_map(Result::err) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// [`ClusterData::settle_index`], then when the follow task looks at the index next: after
    /// a poll when this look moved something, twice as late as last time when it didn't.
    async fn settle_paced(&self, cluster: &Cluster, uuid: &str, by_mark: bool) -> EsResult<bool> {
        let r = Box::pin(self.settle_index(cluster, uuid, by_mark)).await;
        let cfg = self.follow_config();
        let fi = self.follow_index(uuid);
        *fi.looked.lock() = Some(Instant::now());
        fi.woken.store(false, Ordering::Relaxed);
        let backlog = fi.backlog.load(Ordering::Relaxed);
        let mut pace = fi.pace.lock();
        // A leader that tells this index when it ships something for it says when to look
        // (a notification wakes the task); looking again a poll later is then the fallback, and
        // backs off as a look that finds nothing does. Without notifications, a look that moved
        // something looks again a poll later.
        let told = fi.notified.lock().is_some_and(|t| t.elapsed() < cfg.idle_poll.max(cfg.poll) * 4);
        let wait = match r {
            Ok(true) if !told || backlog => cfg.poll,
            _ => (pace.1.max(cfg.poll) * 2).min(cfg.idle_poll.max(cfg.poll)),
        };
        *pace = (Some(Instant::now() + wait), wait);
        r
    }

    /// Brings one follower index to what its record says. Returns whether anything moved.
    async fn settle_index(&self, cluster: &Cluster, uuid: &str, by_mark: bool) -> EsResult<bool> {
        let fi = self.follow_index(uuid);
        let _g = fi.lock.lock().await;
        // This instance's follow task began here (a load, a follow): what stats count from.
        fi.since.lock().get_or_insert_with(Instant::now);
        let mut moved = false;
        fi.backlog.store(false, Ordering::Relaxed);
        // Several passes: a rebase is followed by its tail, a stop by its flush.
        for _ in 0..8 {
            // The record as it is now (a pass may have changed it, and so may a request).
            let st = cluster.state();
            let Some(idx) = st.metadata.indices.values().find(|i| i.uuid == uuid).cloned() else { return Ok(moved) };
            let Some(rec) = ccr::record(&st, uuid) else { return Ok(moved) };
            if rec.status != FollowStatus::Following || idx.is_closed() {
                return match self.stop_follower(cluster, &fi, &idx, &rec).await {
                    Ok(worked) => {
                        *fi.stuck.lock() = None;
                        Ok(moved || worked)
                    }
                    Err(e) => match stuck_of(&e) {
                        Some(why) => {
                            *fi.stuck.lock() = Some(why.clone());
                            Err(ccr::stuck_error(&why))
                        }
                        None => Err(self.classify(e).to_es(&self.cluster)),
                    },
                };
            }
            let pass = match self.follow_pass(cluster, &fi, &idx, &rec, by_mark && !moved).await {
                Ok(p) => p,
                Err(e) => {
                    // A read that failed is tried again by the next look (Elasticsearch's
                    // `read_exceptions`); a lost cluster stops here.
                    if let Some(why) = stuck_of(&e) {
                        *fi.stuck.lock() = Some(why.clone());
                        return Err(ccr::stuck_error(&why));
                    }
                    return Err(match self.classify(e) {
                        // Nothing was being made durable: a look failed. The node's log has
                        // the store's words (keys, nodes); the answer says what happened.
                        PersistError::Failed(e) => {
                            tracing::warn!(cluster = self.cluster, follower = %idx.name, error = %format!("{e:#}"), "a look at the leader failed; the follow task tries again");
                            EsError::new(503, "status_exception", format!("follower index [{}] can't read its leader now; it tries again", idx.name))
                        }
                        pe => pe.to_es(&self.cluster),
                    });
                }
            };
            match pass {
                Pass::Again => {
                    *fi.stuck.lock() = None;
                    moved = true;
                }
                Pass::Done => {
                    *fi.stuck.lock() = None;
                    return Ok(moved);
                }
                Pass::Held(why) => {
                    *fi.stuck.lock() = Some(why);
                    return Ok(moved);
                }
                Pass::LeaderGone(why) => ccr::stop(cluster, uuid, FollowStatus::Failed, &why).await?,
                Pass::Denied(why) => ccr::stop(cluster, uuid, FollowStatus::Paused, &why).await?,
            }
        }
        // Every pass moved something: more may be waiting (a backlog past the read budget).
        fi.backlog.store(true, Ordering::Relaxed);
        Ok(moved)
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
        let c = Self::ask_follow_check(cluster, rec).await;
        *fi.check.lock() = Some((Instant::now(), c.clone()));
        c
    }

    async fn ask_follow_check(cluster: &Cluster, rec: &FollowRecord) -> FollowCheck {
        match cluster.config.links.as_ref() {
            Some(l) => l.follow_check(links::local_ref(cluster), &rec.remote_cluster, &rec.leader_cluster, &rec.leader_index_uuid).await,
            None => FollowCheck::Denied("this node reaches no linked clusters".into()),
        }
    }

    /// One look at the leader of a following index: a rebase when a shard's base moved, else
    /// the tail. With `by_mark` none if the leader says it has nothing new since the last one.
    async fn follow_pass(&self, cluster: &Cluster, fi: &FollowIndex, idx: &Arc<IndexMeta>, rec: &FollowRecord, by_mark: bool) -> anyhow::Result<Pass> {
        // The grant gates everything: bootstraps and rebases, not only batches.
        let (leader, mark) = match self.follow_check(cluster, fi, rec).await {
            FollowCheck::Granted { leader, mark } => (leader, mark),
            FollowCheck::Gone => return Ok(Pass::LeaderGone("index_not_found_exception: the leader cluster was deleted".into())),
            FollowCheck::Denied(why) => return Ok(Pass::Denied(format!("security_exception: {why}"))),
            FollowCheck::Unknown(why) => {
                // Not cached: asked again by the next look, which reads nothing until it is told.
                *fi.check.lock() = None;
                anyhow::bail!("whether the leader may still be followed can't be told now: {why}");
            }
        };
        // Told of something new, or by a mark it doesn't know, it looks.
        let nothing_new = by_mark && !fi.woken.load(Ordering::Relaxed) && fi.settled.lock().as_ref().is_some_and(|(m, until)| mark.as_ref() == Some(m) && Instant::now() < *until);
        if nothing_new {
            for t in fi.tallies.lock().values_mut() {
                t.last_read = Some(Instant::now());
            }
            self.checkpoint_due(fi, &idx.uuid, idx.number_of_shards()).await?;
            return Ok(Pass::Done);
        }
        *fi.settled.lock() = None;
        self.follow_looks.fetch_add(1, Ordering::Relaxed);
        let store = &self.store;
        let view = store.look_at_leader(&leader, &rec.leader_index_uuid).await?;
        if view.gone() {
            // Its identity check said the cluster exists, and nothing of it is in the store: it
            // is being deleted, or was a moment ago.
            *fi.check.lock() = None;
            return Ok(Pass::LeaderGone("index_not_found_exception: the leader cluster was deleted".into()));
        }
        if view.has_adoption() {
            *fi.poked.lock() = None;
        } else {
            // A tenure that doesn't know it's followed (or never served): ask its owner to say
            // what it adopted. Until it does, only what it wrote itself can be trusted.
            self.poke_leader(cluster, fi, rec, &leader).await;
        }
        // The leader's state, when it moved.
        let Some(sv) = view.state_version() else { return Ok(Pass::Done) };
        let known = fi.leader.lock().clone().filter(|l| l.version == sv);
        let (history, leader_idx) = match known {
            Some(l) => (l.history, l.index),
            None => {
                let Some(state) = store.leader_state(&view, sv).await? else { return Ok(Pass::Done) };
                let i = ccr::index_in_state(&state.json, &rec.leader_index_uuid, cluster.dialect).map_err(|e| anyhow::anyhow!("the leader's state: {}", e.reason()))?.map(Arc::new);
                (state.history, i)
            }
        };
        // Which shards' bases moved.
        let mut rebase: Vec<(u32, Version, ShardManifest)> = Vec::new();
        let mut deleted = false;
        // Something this look sees and can't take yet: the next one looks again.
        let mut open = !view.has_adoption();
        let shards = idx.number_of_shards();
        for n in 0..shards {
            let base = self.shard_state(&idx.uuid, n).and_then(|s| s.follow.lock().as_ref().map(|f| f.base));
            match view.shard(n) {
                LeaderShard::At(v) if base != Some(v) => {
                    let Some(m) = store.leader_manifest(&view, n, v).await? else { return Ok(Pass::Done) };
                    // A commit point of another history than the trusted state's (a reset under
                    // way: shards first, state last) isn't the leader's history yet.
                    if m.history.is_some() && m.history != history {
                        open = true;
                        continue;
                    }
                    rebase.push((n, v, m));
                }
                LeaderShard::Deleted => deleted = true,
                LeaderShard::Untrusted => open = true,
                // (One that has no commit point yet: the first is something new.)
                LeaderShard::At(_) | LeaderShard::Absent => {}
            }
        }
        // The tails of the shards that stay on their base (read before the look is confirmed).
        let cfg = self.follow_config();
        let mut tails: Vec<(u32, Arc<ShardState>, FollowBatch)> = Vec::new();
        // The highest `seq_no` each tail read: the leader's checkpoint in stats, once the look
        // stands.
        let mut tops: Vec<(u32, i64)> = Vec::new();
        if rebase.is_empty() && !deleted && leader_idx.is_some() {
            for n in 0..shards {
                let Some(st) = self.shard_state(&idx.uuid, n) else { continue };
                let Some((leader_shard, wal, after, progress, floor)) = st.follow.lock().as_ref().map(|f| (f.leader_shard.clone(), f.wal.clone(), f.after_seq_no, f.progress.clone(), f.floor.clone())) else { continue };
                let t = Instant::now();
                let read = store.read_follow_tail(Some(&view), &leader_shard, &wal, after, &progress, Some(&floor), cfg.read_bytes).await;
                let ms = t.elapsed().as_millis() as u64;
                let mut tallies = fi.tallies.lock();
                let tally = tallies.entry(n).or_default();
                tally.read_ms += ms;
                match &read {
                    Ok(batch) => {
                        let ops = batch.files.iter().flat_map(|(_, _, ops)| ops);
                        let (count, bytes, top) = ops.fold((0u64, 0u64, after), |(c, b, t), op| (c + 1, b + op.payload.len() as u64, t.max(op.seq_no)));
                        tally.reads_ok += 1;
                        tally.ops_read += count;
                        tally.bytes_read += bytes;
                        tops.push((n, top));
                        tally.last_read = Some(Instant::now());
                        tally.read_error = None;
                    }
                    Err(e) => {
                        tally.reads_failed += 1;
                        // The store's own words name object keys, nodes and buckets that hold
                        // every tenant's records: the node's log has them, the tenant a summary.
                        tracing::warn!(cluster = self.cluster, follower = %idx.name, shard = n, error = %format!("{e:#}"), "reading a leader's write-ahead log failed; the next look tries again");
                        let retries = tally.read_error.as_ref().map_or(0, |r| r.0) + 1;
                        tally.read_error = Some((retries, "illegal_state_exception".to_string(), format!("reading shard [{n}] of leader index [{}] from object storage failed; retrying", rec.leader_index)));
                    }
                }
                drop(tallies);
                let batch = read?;
                open |= batch.waiting.is_some();
                tails.push((n, st, batch));
            }
        }
        // The leader saves a mapping before it logs an operation that needs it, and this look
        // listed the states before it read commit points and WAL objects: when the newest
        // state is no longer the one the look began with, an operation just read may need a
        // mapping this pass doesn't have. Nothing is applied then; the next pass begins with
        // the newer state.
        if store.leader_state_version(&view).await? != Some(sv) {
            // A leader whose state changes during every look starves its follower: said, not
            // silent.
            let n = fi.restarts.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_multiple_of(32) {
                tracing::warn!(cluster = self.cluster, follower = %idx.name, looks = n, "the leader's state changed during each of the follower's last looks: nothing was applied");
            }
            return Ok(Pass::Again);
        }
        fi.restarts.store(0, Ordering::Relaxed);
        // Everything above was read on the look's strength: it stands only if the leader's
        // newest marker is still the one the look began with (a listing that starts now).
        if !store.confirm_leader(&view).await? {
            return Ok(Pass::Done);
        }
        {
            let mut tallies = fi.tallies.lock();
            for (n, top) in tops {
                let t = tallies.entry(n).or_default();
                t.leader_checkpoint = Some(t.leader_checkpoint.unwrap_or(top).max(top));
            }
        }
        *fi.leader.lock() = Some(LeaderSeen { version: sv, history: history.clone(), index: leader_idx.clone() });
        let Some(leader_idx) = leader_idx else {
            return Ok(Pass::LeaderGone(format!("index_not_found_exception: no such index [{}]", rec.leader_index)));
        };
        if deleted {
            return Ok(Pass::LeaderGone(format!("index_not_found_exception: no such index [{}]", rec.leader_index)));
        }
        if history != rec.leader_history {
            // Another history of the leader (a restore, a reset): the follower moves to it
            // whole. Every shard's base differs there, and nothing of where it stood in the
            // old history is carried onto the new one ([`reached_of`]): nothing of two
            // histories is ever served together.
            ccr::set_history(cluster, &idx.uuid, history.clone()).await.map_err(|e| anyhow::anyhow!("recording the leader's history: {}", e.reason()))?;
        }
        // The mapping the leader's operations need, before any of them is applied.
        ccr::sync_metadata(cluster, &idx.uuid, &leader_idx).await.map_err(|e| anyhow::anyhow!("copying the leader's mapping, settings and aliases: {}", e.reason()))?;
        *fi.mapped.lock() = Some(sv);
        if !rebase.is_empty() {
            self.rebase_index(cluster, fi, &idx.uuid, &leader, &rec.leader_index_uuid, history, leader_idx.mapping_version, rebase).await?;
            return Ok(Pass::Again);
        }
        let state = cluster.state();
        let Some(idx) = state.metadata.indices.values().find(|i| i.uuid == idx.uuid).cloned() else { return Ok(Pass::Done) };
        // The engine's field table follows the mapping just copied.
        let ie = cluster.engine.index(cluster, &state, &idx).map_err(|e| anyhow::anyhow!("opening follower index [{}]: {}", idx.name, e.reason()))?;
        let mut again = false;
        let mut held = None;
        for (n, st, batch) in tails {
            let t = Instant::now();
            let a = self.apply_batch(cluster, &state, &ie, &idx, n, &st, batch, leader_idx.mapping_version)?;
            if a.applied > 0 {
                let se = ie.shard(n);
                let mut tallies = fi.tallies.lock();
                let tally = tallies.entry(n).or_default();
                tally.write_ms += t.elapsed().as_millis() as u64;
                tally.writes_ok += 1;
                tally.ops_written += a.applied;
                tally.follower = Some((se.shard.local_checkpoint(), se.shard.max_seq_no()));
            }
            again |= a.moved && a.held.is_none();
            held = held.or(a.held);
        }
        self.checkpoint_due(fi, &idx.uuid, shards).await?;
        if held.is_none() && !again && !open {
            // (The mark from before the look: what came during it has another.)
            let now = Instant::now();
            let stand = self.stand(&idx.uuid, shards);
            let before = fi.stood.lock().replace((now, stand.clone()));
            let own = until_full_look(&idx.uuid, cfg.full_look, unix_ms());
            let wait = match before.and_then(|(at, b)| Some((now - at, logged_since(&b, &stand)?))) {
                Some((over, files)) => until_too_many(files, over, own),
                // The next look tells.
                None => own.min(cfg.idle_poll * 2),
            };
            *fi.settled.lock() = mark.map(|m| (m, now + wait));
        }
        Ok(match held {
            Some(why) => Pass::Held(why),
            None if again => Pass::Again,
            None => Pass::Done,
        })
    }

    /// Where the shards of follower index `uuid` stand in their leader's open ranges.
    fn stand(&self, uuid: &str, shards: u32) -> HashMap<u32, Stand> {
        let of = |n: u32| {
            let st = self.shard_state(uuid, n)?;
            let g = st.follow.lock();
            let f = g.as_ref()?;
            let (i, src) = f.wal.iter().enumerate().rfind(|(_, s)| s.to.is_none())?;
            Some((n, Stand { node: src.node.clone(), from: src.from, file: f.progress.cursor.get(i).copied().flatten().unwrap_or(src.from) }))
        };
        (0..shards).filter_map(of).collect()
    }

    /// Asks the leader's owner, as the link, to say what its tenure adopted (best effort: a
    /// later look tries again, each time after twice as long).
    async fn poke_leader(&self, cluster: &Cluster, fi: &FollowIndex, rec: &FollowRecord, leader: &str) {
        {
            let mut poked = fi.poked.lock();
            if let Some((at, wait)) = *poked
                && at.elapsed() < wait
            {
                return;
            }
            let wait = poked.map_or(POKE_BACKOFF.0, |(_, w)| (w * 2).min(POKE_BACKOFF.1));
            *poked = Some((Instant::now(), wait));
        }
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

    /// Moves follower index `uuid` onto new leader commit points (`rebase`: shard, version,
    /// commit point). See the module docs: the commit point first (with the cursor carried),
    /// then the index built beside the serving one and brought to that cursor, then the swap.
    #[allow(clippy::too_many_arguments)]
    async fn rebase_index(
        &self,
        cluster: &Cluster,
        fi: &FollowIndex,
        uuid: &str,
        leader: &str,
        leader_uuid: &str,
        history: Option<String>,
        leader_mapping: u64,
        rebase: Vec<(u32, Version, ShardManifest)>,
    ) -> anyhow::Result<()> {
        let _g = self.opening.lock().await;
        let st = cluster.state();
        let Some(idx) = st.metadata.indices.values().find(|i| i.uuid == uuid).cloned() else { return Ok(()) };
        let old: Vec<Arc<ShardState>> = self.shards.lock().get(uuid).map(|m| m.values().cloned().collect()).unwrap_or_default();
        // A shard that stopped following may have been committed as an ordinary shard since (a
        // forced flush attaches it): it lets go of this node's WAL before it follows again.
        for s in &old {
            let _c = s.commit.lock().await;
            let w = s.wal.write().take();
            if let Some(w) = w {
                self.store.detach_shard(w).await?;
            }
        }
        let mut manifests: HashMap<u32, ShardManifest> = HashMap::new();
        for (n, v, m) in rebase {
            let shard = ShardId::new(uuid, n);
            let leader_shard = ShardId::new(leader_uuid, n);
            // The commit point an earlier try wrote for this base and couldn't open: opened
            // again as it is, `held_at` included. A follower stuck on a rebase writes nothing,
            // and its hold on its leader's WAL lapses like any other that makes no progress.
            let pending = fi.rebased.lock().get(&n).cloned();
            if let Some(p) = pending.as_ref().filter(|p| p.follow.as_ref().is_some_and(|f| f.base == v && f.history == history)) {
                manifests.insert(n, p.clone());
                continue;
            }
            // Where the shard stands now, carried onto the new base's ranges: its floor there.
            let reached = match old.iter().find(|s| s.id.shard == n) {
                Some(s) => {
                    let c = s.commit.lock().await;
                    reached_of(c.manifest.as_ref(), s.follow.lock().as_ref(), &history, &leader_shard)
                }
                None => Vec::new(),
            };
            // The base moved, which is progress, unless the try before this one never served
            // its base: then the time of the last real progress stands.
            let held_at = pending.as_ref().and_then(|p| p.follow.as_ref()).map_or_else(unix_ms, |f| f.held_at);
            let fm = follower_manifest(&m, v, leader, &leader_shard, history.clone(), held_at, Reached::carry(&reached, &m.wal));
            let written = self.store.write_follow_manifest(&self.cluster, &shard, &fm).await?;
            fi.rebased.lock().insert(n, written.clone());
            manifests.insert(n, written);
        }
        for s in &old {
            if manifests.contains_key(&s.id.shard) {
                continue;
            }
            // Its base stands: the commit point it has (with the cursor it reached, so the
            // shard built below starts from there).
            let mut c = s.commit.lock().await;
            self.follow_checkpoint(&mut c, s).await?;
            manifests.extend(c.manifest.clone().map(|m| (s.id.shard, m)));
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
        // The shards the engine builds next come from `prepared`. The states of the engine
        // that serves stay with it; the map gets the new ones.
        let before = {
            let mut p = self.prepared.lock();
            let before = self.shards.lock().remove(uuid);
            for (key, pr) in prepared {
                p.insert(key, pr);
            }
            before
        };
        self.opening_now.store(true, Ordering::SeqCst);
        let built = cluster.engine.build_seeded(cluster, &st, &idx, &numbers);
        self.opening_now.store(false, Ordering::SeqCst);
        // Whatever wasn't opened must not wait for a replay that never comes.
        self.prepared.lock().retain(|(u, _), _| u != uuid);
        self.has_prepared.store(!self.prepared.lock().is_empty(), Ordering::SeqCst);
        let ie = match built {
            Ok(ie) => ie,
            Err(e) => {
                // The engine that serves goes on as it was, with its states.
                self.put_back(cluster, uuid, before).await;
                anyhow::bail!("opening follower index [{}] on its leader's segments: {}", idx.name, e.reason());
            }
        };
        let states: Vec<Arc<ShardState>> = self.shards.lock().get(uuid).map(|m| m.values().cloned().collect()).unwrap_or_default();
        for s in &states {
            let mut c = s.commit.lock().await;
            // Nothing of the node's own WAL to replay: the tail is the leader's.
            c.recovery = None;
            *s.follow.lock() = c.manifest.as_ref().and_then(FollowShard::of);
            s.needs_replay.store(false, Ordering::SeqCst);
        }
        // To where the follower was, before anything is served from the new base.
        let mut behind = None;
        for s in &states {
            if let Err(e) = self.catch_up(cluster, &st, &ie, &idx, s, leader_mapping).await {
                behind.get_or_insert(e);
            }
        }
        if let Some(e) = behind {
            // Searches never go back: the engine that serves goes on as it was, with its
            // states, and the next look tries again on the commit points written above
            // (`fi.rebased`).
            self.put_back(cluster, uuid, before).await;
            return Err(e.context(format!("follower index [{}] can't get back to where it was on its leader's new commit point", idx.name)));
        }
        // The states of the engine being replaced write nothing any more (a `_flush` or a
        // snapshot that still holds one would write the old base as the newest commit point).
        for s in &old {
            let mut c = s.commit.lock().await;
            *s.follow.lock() = None;
            c.detached = true;
        }
        cluster.engine.install(ie);
        fi.rebased.lock().clear();
        // The leader's checkpoint starts again from the new base's (a reset or a restore takes
        // it down).
        for t in fi.tallies.lock().values_mut() {
            t.leader_checkpoint = None;
        }
        Ok(())
    }

    /// After a rebase that couldn't finish: the states of the engine that serves go back in the
    /// map, unless the follower index was deleted meanwhile (the deletion found the rebase's
    /// states in their place): then they write nothing any more.
    async fn put_back(&self, cluster: &Cluster, uuid: &str, before: Option<HashMap<u32, Arc<ShardState>>>) {
        let gone = {
            let mut shards = self.shards.lock();
            // Read under the lock: a deletion's `reconcile` reads the state before it takes the
            // same lock, so either this sees the index gone or it removes what goes back here.
            let alive = cluster.state().metadata.indices.values().any(|i| i.uuid == uuid);
            match before {
                Some(b) if alive => {
                    shards.insert(uuid.to_string(), b);
                    None
                }
                b => {
                    shards.remove(uuid);
                    b
                }
            }
        };
        for s in gone.into_iter().flat_map(|m| m.into_values()) {
            let mut c = s.commit.lock().await;
            *s.follow.lock() = None;
            c.detached = true;
        }
    }

    /// Brings a shard just built on a new base to its floor (where the follower stood before),
    /// from the new base's ranges: the ranges the leader closed, which are its history
    /// already, and of the open one what the follower had trusted before. Nothing new is read.
    async fn catch_up(&self, cluster: &Cluster, state: &ClusterState, ie: &IndexEngine, idx: &IndexMeta, st: &ShardState, leader_mapping: u64) -> anyhow::Result<()> {
        loop {
            let Some((leader_shard, wal, after, progress, floor, done)) = st.follow.lock().as_ref().map(|f| (f.leader_shard.clone(), f.wal.clone(), f.after_seq_no, f.progress.clone(), f.floor.clone(), f.at_floor())) else { return Ok(()) };
            if done {
                return Ok(());
            }
            let batch = self.store.read_follow_tail(None, &leader_shard, &wal, after, &progress, Some(&floor), self.follow_config().read_bytes).await?;
            let waiting = batch.waiting.clone();
            let a = self.apply_batch(cluster, state, ie, idx, st.id.shard, st, batch, leader_mapping)?;
            if let Some(why) = a.held {
                return Err(Stuck(why).into());
            }
            if !a.moved {
                anyhow::bail!("shard {} can't read its leader's WAL up to where it was: {}", st.id, waiting.unwrap_or_default());
            }
        }
    }

    /// Applies what a tail read brought to shard `n` of engine `ie`, file by file, moving the
    /// cursor over each file applied. An operation that can't be applied (it needs a mapping
    /// the follower doesn't have yet, or the engine refuses it) holds its file and everything
    /// after it: it is never skipped and never applied in part.
    #[allow(clippy::too_many_arguments)]
    fn apply_batch(&self, cluster: &Cluster, state: &ClusterState, ie: &IndexEngine, idx: &IndexMeta, n: u32, st: &ShardState, batch: FollowBatch, leader_mapping: u64) -> anyhow::Result<Applied> {
        let se = ie.shard(n);
        let mut applied = 0u64;
        let mut held = None;
        let files = batch.files.len();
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
                    held = Some(format!("the operation at seq_no {} of shard {} needs version {} of the leader's mapping", op.seq_no, st.id, op.mapping_version));
                    break 'files;
                }
                let logged = record::decode(&op.payload).with_context(|| format!("the leader's WAL record at seq_no {} of shard {}", op.seq_no, st.id))?;
                if let Err(e) = Engine::replay_on(ie, &cluster.scripts, state, idx, n, &logged) {
                    // The leader accepted it, so the follower lacks something: the mapping it
                    // was parsed with (not in the store yet, or not trusted yet), or a state
                    // the leader's next commit point brings whole. Held either way.
                    let lacks = if e.hidden(MAPPING_BEHIND).is_some() { " (its mapping isn't here yet)" } else { "" };
                    tracing::warn!(shard = %st.id, seq_no = op.seq_no, error = %e.reason(), "holding a leader's operation the follower can't apply yet");
                    held = Some(format!("the operation at seq_no {} of shard {} can't be applied yet{lacks}: {}", op.seq_no, st.id, e.reason()));
                    break 'files;
                }
                se.logged(&logged);
                applied += 1;
            }
            if let Some(f) = st.follow.lock().as_mut() {
                let c = &mut f.progress.cursor[range];
                *c = Some(c.map_or(file, |x| x.max(file)));
                f.held_at = unix_ms();
            }
        }
        if held.is_none() {
            if batch.boundary == Some(files) {
                fill(st);
            }
            // Files known skipped move the cursor too.
            if let Some(f) = st.follow.lock().as_mut()
                && f.progress != batch.after
            {
                let before = f.progress.clone();
                for (c, a) in f.progress.cursor.iter_mut().zip(&batch.after.cursor) {
                    *c = (*c).max(*a);
                }
                if f.progress != before {
                    f.held_at = unix_ms();
                }
            }
        }
        if applied > 0 {
            self.replayed.fetch_add(applied, Ordering::Relaxed);
            if se.shard.refresh().map_err(|e| anyhow::anyhow!("refreshing follower shard {}: {e}", st.id))? {
                se.clear_request_cache();
            }
        }
        Ok(Applied { moved: files > 0, applied, held })
    }

    /// Writes the shard's commit point again with its cursor, when the cursor moved since the
    /// last one: what an unload, a `_flush` and the periodic checkpoint do for a following
    /// shard. Nothing else of a following shard is ever committed.
    pub(super) async fn follow_checkpoint(&self, c: &mut Commit, st: &ShardState) -> anyhow::Result<()> {
        let Some((cursor, held_at)) = st.follow.lock().as_ref().filter(|f| f.progress.cursor.iter().zip(&f.written.cursor).any(|(p, w)| p > w)).map(|f| (f.progress.clone(), f.held_at)) else {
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
            f.written = TailProgress { cursor: cursor.cursor.iter().zip(&f.written.cursor).map(|(p, w)| (*p).max(*w)).collect() };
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

    /// Whether a failed follower may finish its leader's last range before it flushes, and of
    /// which tenure: decided by one look that finds the leader index gone, never by an earlier
    /// one. `Some(tenure)`: the leader's newest ownership marker in that look, confirmed after
    /// its reads (`Some(None)`: it has no leases). `None`: don't (the leader cluster is gone
    /// and nothing in the store says which tenure was its last, the follower may not read it,
    /// or the index is there after all): the follower keeps what it applied and trusted.
    ///
    /// The same look brings the leader index's last mapping from the newest state of that
    /// tenure that still has the index, so the operations the drain reads are applied with
    /// the mapping they were written with.
    async fn drain_tenure(&self, cluster: &Cluster, fi: &FollowIndex, idx: &IndexMeta, rec: &FollowRecord) -> anyhow::Result<Option<Option<u64>>> {
        let leader = match Self::ask_follow_check(cluster, rec).await {
            FollowCheck::Granted { leader, .. } => leader,
            FollowCheck::Gone | FollowCheck::Denied(_) => return Ok(None),
            FollowCheck::Unknown(why) => anyhow::bail!("whether the leader may still be read can't be told now: {why}"),
        };
        let store = &self.store;
        let view = store.look_at_leader(&leader, &rec.leader_index_uuid).await?;
        if view.gone() {
            return Ok(None);
        }
        let Some(sv) = view.state_version() else { return Ok(None) };
        let Some(state) = store.leader_state(&view, sv).await? else { return Ok(None) };
        let in_state = |json: &[u8]| ccr::index_in_state(json, &rec.leader_index_uuid, cluster.dialect).map_err(|e| anyhow::anyhow!("the leader's state: {}", e.reason()));
        let present = in_state(&state.json)?.is_some();
        let tombstone = (0..idx.number_of_shards()).any(|n| view.shard(n) == LeaderShard::Deleted);
        if present && !tombstone {
            return Ok(None);
        }
        // The index's last mapping: the newest state of this tenure that still has it, among
        // every one retained (a leader writes states of its own after the delete; past what
        // is retained, an operation that needs a newer mapping holds the stop: `stop_replay`).
        // States at or below the newest one whose mapping the follower copied hold nothing
        // newer than that mapping.
        let seen = *fi.mapped.lock();
        let mut last: Option<IndexMeta> = None;
        if !present {
            for v in store.leader_tenure_states(&view).await?.into_iter().filter(|v| *v != sv).take_while(|v| seen.is_none_or(|s| *v > s)) {
                let Some(state) = store.leader_state(&view, v).await? else { continue };
                last = in_state(&state.json)?;
                if last.is_some() {
                    break;
                }
            }
        }
        if !store.confirm_leader(&view).await? {
            return Ok(None);
        }
        if let Some(leader_idx) = last {
            ccr::sync_metadata(cluster, &idx.uuid, &leader_idx).await.map_err(|e| anyhow::anyhow!("copying the leader's last mapping: {}", e.reason()))?;
        }
        Ok(Some(view.epoch))
    }

    /// Stops the shards of a follower index that still name their leader's WAL (see the module
    /// docs for the three steps). Returns whether there was anything to stop.
    async fn stop_follower(&self, cluster: &Cluster, fi: &FollowIndex, idx: &Arc<IndexMeta>, rec: &FollowRecord) -> anyhow::Result<bool> {
        let states: Vec<(u32, Arc<ShardState>)> = self.shards.lock().get(&idx.uuid).map(|m| m.iter().map(|(n, s)| (*n, s.clone())).collect()).unwrap_or_default();
        if states.iter().all(|(_, s)| !Self::is_following(s) && !s.follow_stopping.load(Ordering::SeqCst)) {
            return Ok(false);
        }
        // A failed follower finishes its leader's last range first, when this look says it may.
        let drain = match rec.status == FollowStatus::Failed && states.iter().any(|(_, s)| Self::is_following(s)) {
            true => self.drain_tenure(cluster, fi, idx, rec).await?,
            false => None,
        };
        *fi.check.lock() = None;
        let state = cluster.state();
        let Some(idx) = state.metadata.indices.values().find(|i| i.uuid == idx.uuid).cloned() else { return Ok(false) };
        let ie = cluster.engine.index(cluster, &state, &idx).map_err(|e| anyhow::anyhow!("opening follower index [{}]: {}", idx.name, e.reason()))?;
        for (n, st) in states {
            let mut c = st.commit.lock().await;
            if c.deleted || c.detached {
                continue;
            }
            // 1. The stop point, durable before anything else: a crash from here reloads to it.
            let following = st.follow.lock().as_ref().map(|f| (f.leader_shard.clone(), f.wal.clone(), f.after_seq_no, f.progress.clone(), f.reach()));
            if let Some((leader_shard, wal, after_seq_no, progress, reach)) = following {
                // What the shard served: this instance's cursor, or the floor of its commit
                // point where this instance hasn't got back to it (just loaded, just rebased).
                let closed = match drain {
                    Some(tenure) => self.store.drain_ranges(&wal, &reach, tenure).await?,
                    None => search_store::close_at_cursor(&wal, &reach),
                };
                let Some(mut m) = c.manifest.clone() else { continue };
                let Some(f) = m.follow.as_mut() else { continue };
                f.state = FollowState::Stopping;
                f.held_at = unix_ms();
                // The cursor in the closed ranges' own order: all of each is the stop point.
                f.cursor = closed.iter().map(|s| s.to).collect();
                m.wal = closed.clone();
                c.manifest = Some(self.store.write_follow_manifest(&self.cluster, &st.id, &m).await?);
                // What of the stop point this instance has applied already.
                let at = TailProgress {
                    cursor: closed
                        .iter()
                        .map(|s| {
                            let applied = wal.iter().position(|w| w.node == s.node && w.from == s.from && w.epoch == s.epoch).and_then(|i| progress.cursor.get(i).copied().flatten());
                            applied.map(|a| s.to.map_or(a, |to| a.min(to)))
                        })
                        .collect(),
                };
                *st.follow_stop.lock() = Some(StopReplay { leader_shard, closed, after_seq_no, at });
                st.follow_stopping.store(true, Ordering::SeqCst);
                *st.follow.lock() = None;
            }
            // 2. Everything up to the stop point, applied. An error leaves it pending.
            self.stop_replay(cluster, fi, &ie, &idx, n, &st).await?;
            // 3. What it applied goes into segments of its own, and the commit point lets go of
            // the leader's WAL. (A shard that loaded a stop point replayed it at the load.)
            if st.follow_stopping.load(Ordering::SeqCst) && st.follow_stop.lock().is_none() && !st.needs_replay.load(Ordering::SeqCst) {
                self.full_commit_locked(&mut c, &ie, n, &st, true, None, true).await?;
                st.follow_stopping.store(false, Ordering::SeqCst);
            }
        }
        Ok(true)
    }

    /// Applies what is left of a stopping shard's closed ranges ([`StopReplay`]). Returns only
    /// once every range is read to its end; a read that fails, or a file that isn't there,
    /// leaves the replay where it is for the next look.
    async fn stop_replay(&self, cluster: &Cluster, fi: &FollowIndex, ie: &IndexEngine, idx: &IndexMeta, n: u32, st: &ShardState) -> anyhow::Result<()> {
        if st.follow_stop.lock().is_none() {
            return Ok(());
        }
        let se = ie.shard(n);
        let state = cluster.state();
        // What this shard drops, said once when the replay ends, however it ends.
        let mut said = DropLine { shard: &st.id, count: 0, first: None };
        loop {
            let Some((leader_shard, closed, after, at)) = st.follow_stop.lock().as_ref().map(|s| (s.leader_shard.clone(), s.closed.clone(), s.after_seq_no, s.at.clone())) else { return Ok(()) };
            let batch = self.store.read_follow_tail(None, &leader_shard, &closed, after, &at, None, self.follow_config().read_bytes).await?;
            let read = batch.files.len();
            for (range, file, ops) in &batch.files {
                for op in ops {
                    let logged = record::decode(&op.payload).with_context(|| format!("the leader's WAL record at seq_no {} of shard {}", op.seq_no, st.id))?;
                    // The leader acknowledged it: an operation the engine refuses (a mapping
                    // nothing retained has any more) holds the stop where it is, and its file
                    // is read again by the next look, unless an unfollow chose to drop what
                    // holds the follower: then it is counted as the leader's own recovery
                    // counts it, and the unfollow's answer counts it (naming the first few).
                    if let Err(e) = Engine::replay_on(ie, &cluster.scripts, &state, idx, n, &logged) {
                        if fi.dropping.load(Ordering::SeqCst) {
                            se.shard.mark_seq_no_processed(op.seq_no);
                            let id = match &logged {
                                search_es::engine::LoggedOp::Index { id, .. } | search_es::engine::LoggedOp::Delete { id, .. } => Some(*id),
                                search_es::engine::LoggedOp::NoOp { .. } => None,
                            };
                            fi.dropped.lock().add(n, op.seq_no, id, || e.reason().to_string());
                            said.count += 1;
                            said.first.get_or_insert(op.seq_no);
                            continue;
                        }
                        let why = format!("follower shard {} can't apply its leader's operation at seq_no {}, so it can't finish stopping: {}", st.id, op.seq_no, e.reason());
                        tracing::warn!(shard = %st.id, seq_no = op.seq_no, error = %e.reason(), "a stopping follower holds an operation it can't apply");
                        return Err(Stuck(why).into());
                    }
                    se.logged(&logged);
                }
                // This file is applied: a retry continues after it.
                if let Some(s) = st.follow_stop.lock().as_mut() {
                    let c = &mut s.at.cursor[*range];
                    *c = Some(c.map_or(*file, |x| x.max(*file)));
                }
            }
            match batch.waiting {
                None => break,
                Some(why) if read == 0 => anyhow::bail!("shard {} hasn't reached its stop point: {why}", st.id),
                Some(_) => {}
            }
        }
        // The leader fills its holes after its replay; so does a shard that has everything up
        // to its stop point and follows no more.
        se.shard.fill_seq_no_gaps();
        if se.shard.refresh().map_err(|e| anyhow::anyhow!("refreshing follower shard {}: {e}", st.id))? {
            se.clear_request_cache();
        }
        *st.follow_stop.lock() = None;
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
                // Its closed ranges are replayed by the stop that loads it (`stop_replay`), which
                // holds an operation it can't apply where the ordinary replay would count it
                // and go on.
                *st.follow_stop.lock() = Some(StopReplay {
                    leader_shard: f.shard.clone(),
                    closed: c.manifest.as_ref().map(|m| m.wal.clone()).unwrap_or_default(),
                    after_seq_no: c.manifest.as_ref().map_or(-1, |m| m.local_checkpoint),
                    at: TailProgress::new(c.manifest.as_ref().map_or(0, |m| m.wal.len())),
                });
                st.follow_stopping.store(true, Ordering::SeqCst);
                c.recovery = None;
                false
            }
            FollowState::Stopped => true,
        }
    }

    /// A leader shipped WAL objects holding operations of its index `leader_index_uuid`: this
    /// cluster's follower indices of it look now (when this node owns the cluster; a message
    /// to a node that doesn't is dropped, and the fallback poll looks anyway).
    pub fn follow_notified(&self, cluster: &Cluster, leader_index_uuid: &str) {
        let st = cluster.state();
        let mut any = false;
        // However fast a leader writes, an index looks at most once a poll (or a second, when
        // the poll is longer: a poll that long means polling is off, not that messages wait).
        let gap = self.follow_config().poll.min(Duration::from_secs(1));
        for (idx, _) in ccr::followers(&st).into_iter().filter(|(_, r)| r.leader_index_uuid == leader_index_uuid && r.status == FollowStatus::Following) {
            let fi = self.follow_index(&idx.uuid);
            let now = Instant::now();
            *fi.notified.lock() = Some(now);
            // Due now, or that gap after its last look.
            let next = fi.looked.lock().map(|t| t + gap).filter(|d| *d > now);
            let mut pace = fi.pace.lock();
            pace.0 = match (pace.0, next) {
                (Some(due), Some(next)) => Some(due.min(next)),
                (_, next) => next,
            };
            fi.woken.store(true, Ordering::Relaxed);
            any = true;
        }
        if any {
            self.follow_wake.notify_one();
        }
    }

    /// As a leader: notes an operation of index `index_uuid` logged at `lsn`, for its followers to be
    /// told once it's in object storage. Whoever wrote it: a request, a task that goes on after its
    /// answer, or the node itself. Nothing for an index without followers.
    pub(super) fn note_followed_write(&self, index_uuid: &str, lsn: u64) {
        if !self.any_followed.load(Ordering::SeqCst) || !self.followed.lock().contains(index_uuid) {
            return;
        }
        {
            let mut n = self.to_notify.lock();
            if !n.0.contains(index_uuid) {
                n.0.insert(index_uuid.to_string());
            }
            n.1 = n.1.max(lsn);
        }
        self.notify_followers();
    }

    /// As a leader: the followers of indices written since they were last told are told once those
    /// writes are in object storage (at the WAL's own pace: telling adds no upload). One task
    /// tells them, a message per follower cluster and index per shipped batch.
    fn notify_followers(&self) {
        if self.to_notify.lock().0.is_empty() || self.notifier.swap(true, Ordering::SeqCst) {
            return;
        }
        let (Some(me), Some(rt), Some(cluster)) = (self.me.upgrade(), self.rt.get(), self.bound.get().and_then(Weak::upgrade)) else {
            self.notifier.store(false, Ordering::SeqCst);
            return;
        };
        let Some(grants) = cluster.config.follow_grants.clone() else {
            self.notifier.store(false, Ordering::SeqCst);
            return;
        };
        let leader = links::local_ref(&cluster).to_string();
        let guard = TaskGuard::new(&self.tasks);
        rt.spawn(async move {
            let _guard = guard;
            loop {
                let (written, lsn) = std::mem::take(&mut *me.to_notify.lock());
                if written.is_empty() {
                    me.notifier.store(false, Ordering::SeqCst);
                    // A write noted while this decided: take the job back.
                    if me.to_notify.lock().0.is_empty() || me.notifier.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    continue;
                }
                if me.closed.load(Ordering::SeqCst) || me.store.wal().shipped(lsn).await.is_err() {
                    me.notifier.store(false, Ordering::SeqCst);
                    return;
                }
                let mut told = HashSet::new();
                for g in grants.held(&leader).into_iter().filter(|g| written.contains(&g.index_uuid)) {
                    if told.insert((g.follower.clone(), g.index_uuid.clone())) {
                        grants.notify(&g.follower, &leader, &g.index_uuid).await;
                    }
                }
                // At most one round of messages per ship interval: where acknowledgements wait
                // for object storage, `shipped` has resolved before this asks, and a leader
                // writing back to back would otherwise send as fast as it writes. What's
                // written meanwhile is told in the next round.
                tokio::time::sleep(me.store.wal().config().ship_interval).await;
            }
        });
    }

    /// As a leader: the indices with followers are those its grants name now (after a request,
    /// and when a grant is recorded: a follow is authorized by a read, which runs no
    /// after-request work).
    pub(super) fn refresh_followed(&self, cluster: &Cluster) {
        let Some(grants) = cluster.config.follow_grants.as_ref() else { return };
        let held = grants.held(links::local_ref(cluster));
        let new: Vec<String> = {
            let mut f = self.followed.lock();
            let new: Vec<String> = held.iter().map(|g| &g.index_uuid).filter(|u| !f.contains(*u)).cloned().collect();
            if new.is_empty() && f.iter().all(|u| held.iter().any(|g| &g.index_uuid == u)) {
                return;
            }
            *f = Arc::new(held.iter().map(|g| g.index_uuid.clone()).collect());
            self.any_followed.store(!f.is_empty(), Ordering::SeqCst);
            new
        };
        // What was logged before it had a follower wasn't noted, and may ship after that one's first look. (An operation raises
        // `last_lsn` before it looks whether its index is followed: it's in here, or noted by itself.)
        let lsn = self.last_lsn.load(Ordering::SeqCst);
        if lsn > 0 && !new.is_empty() {
            {
                let mut n = self.to_notify.lock();
                n.0.extend(new);
                n.1 = n.1.max(lsn);
            }
            self.notify_followers();
        }
    }

    /// Starts the cluster's follow task when a follower index has work: it looks at each
    /// leader when its follower's look is due (see the module docs, "Pace") and ends when
    /// nothing follows any more.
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
                let wait = match weak.upgrade() {
                    Some(cl) => me.next_look(&cl),
                    None => break,
                };
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    // A leader shipped something a follower index reads: it is due now.
                    _ = me.follow_wake.notified() => {}
                    _ = closing => break,
                }
                let Some(cl) = weak.upgrade() else { break };
                if me.closed.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(e) = me.follow_round(&cl).await {
                    // At most one line a look, and looks back off to the idle poll.
                    tracing::warn!(cluster = me.cluster, error = %e.reason(), "following failed; trying again");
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
        // (Every load of a followed leader asks this: its first write already tells them.)
        self.refresh_followed(cluster);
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

    fn grants_changed(&self, cluster: &Cluster) {
        self.refresh_followed(cluster);
    }

    async fn still_owner(&self, _cluster: &Cluster) -> EsResult<()> {
        self.store.check_owner(&self.cluster).await.map_err(|e| self.classify(e).to_es(&self.cluster))
    }

    fn max_followers(&self) -> usize {
        self.follow_config().max_indices
    }

    fn restarted(&self, index_uuid: &str) {
        let fi = self.follow_index(index_uuid);
        fi.tallies.lock().clear();
        *fi.since.lock() = Some(Instant::now());
    }

    fn shard_stats(&self, cluster: &Cluster, index_uuid: &str, shards: u32) -> Vec<ccr::FollowShardStats> {
        let fi = self.follow_index(index_uuid);
        let since = *fi.since.lock().get_or_insert_with(Instant::now);
        let ie = cluster.engine.loaded(index_uuid);
        let tallies = fi.tallies.lock().clone();
        (0..shards)
            .map(|n| {
                let t = tallies.get(&n).cloned().unwrap_or_default();
                // The shard's own checkpoints while its engine serves; what was last seen else.
                let follower = ie.as_ref().filter(|ie| (n as usize) < ie.shards.len()).map(|ie| (ie.shard(n).shard.local_checkpoint(), ie.shard(n).shard.max_seq_no())).or(t.follower).unwrap_or((-1, -1));
                // The leader has at least what its commit point holds.
                let base = self.shard_state(index_uuid, n).and_then(|s| s.follow.lock().as_ref().map(|f| f.after_seq_no));
                let leader = t.leader_checkpoint.into_iter().chain(base).max().unwrap_or(-1).max(follower.0);
                ccr::FollowShardStats {
                    leader_checkpoint: leader,
                    follower_checkpoint: follower.0,
                    follower_max_seq_no: follower.1,
                    total_read_time_millis: t.read_ms,
                    successful_read_requests: t.reads_ok,
                    failed_read_requests: t.reads_failed,
                    operations_read: t.ops_read,
                    bytes_read: t.bytes_read,
                    total_write_time_millis: t.write_ms,
                    successful_write_requests: t.writes_ok,
                    operations_written: t.ops_written,
                    read_exception: t.read_error.map(|(retries, ty, reason)| (follower.0 + 1, retries, ty, reason)),
                    time_since_last_read_millis: t.last_read.unwrap_or(since).elapsed().as_millis() as u64,
                }
            })
            .collect()
    }

    fn stuck(&self, index_uuid: &str) -> Option<String> {
        self.follows.lock().get(index_uuid).and_then(|fi| fi.stuck.lock().clone())
    }

    async fn drop_held(&self, cluster: &Cluster, index_uuid: &str) -> EsResult<()> {
        let fi = self.follow_index(index_uuid);
        // For this request only: cleared when it ends, answered, failed or cancelled (a stop
        // that runs on after a cancel then holds again).
        struct Scope<'a>(&'a FollowIndex);
        impl Drop for Scope<'_> {
            fn drop(&mut self) {
                self.0.dropping.store(false, Ordering::SeqCst);
            }
        }
        fi.dropping.store(true, Ordering::SeqCst);
        let _scope = Scope(&fi);
        self.settle(cluster, Some(index_uuid)).await
    }

    fn take_dropped(&self, index_uuid: &str) -> ccr::Dropping {
        self.follows.lock().get(index_uuid).map(|fi| std::mem::take(&mut *fi.dropped.lock())).unwrap_or_default()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_follower_looks_at_its_own_moment_of_a_period() {
        let period = Duration::from_secs(600);
        let mut moments = std::collections::BTreeSet::new();
        for i in 0..1000 {
            let uuid = format!("index-{i}");
            let now = 1_798_761_600_000 + i * 977;
            let wait = until_full_look(&uuid, period, now);
            assert!(!wait.is_zero() && wait <= period);
            let at = now + wait.as_millis() as u64;
            assert_eq!(until_full_look(&uuid, period, at), period, "then a period later");
            moments.insert(at % 600_000 / 6_000);
        }
        assert!(moments.len() > 90, "in {} of a period's 100 parts", moments.len());
        assert!(!until_full_look("a", Duration::ZERO, 5).is_zero());
    }

    #[test]
    fn a_follower_looks_before_it_has_too_much_to_read_through() {
        let most = Duration::from_secs(600);
        let at = |n: u32, from: u64, file: u64| HashMap::from([(n, Stand { node: "a".into(), from, file })]);
        assert_eq!(logged_since(&at(0, 5, 10), &at(0, 5, 40)), Some(30));
        assert_eq!(logged_since(&at(0, 5, 10), &HashMap::new()), Some(0), "it holds no open range");
        assert_eq!(logged_since(&at(0, 5, 10), &at(0, 9, 40)), None, "another range");
        assert_eq!(logged_since(&HashMap::new(), &at(0, 5, 10)), None);
        assert_eq!(until_too_many(0, Duration::from_secs(30), most), most);
        // 20 a second: as often as without a mark. One a minute: nobody minds.
        assert_eq!(until_too_many(600, Duration::from_secs(30), most), Duration::from_secs(30));
        assert_eq!(until_too_many(1, Duration::from_secs(60), most), most);
        // Two a second over any time: every five minutes.
        assert_eq!(until_too_many(1200, Duration::from_secs(600), most), Duration::from_secs(300));
    }
}
