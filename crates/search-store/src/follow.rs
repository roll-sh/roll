//! Following another cluster's shards in the same object store (cross-cluster replication;
//! docs/search/cross-cluster-replication.md, section 2).
//!
//! A follower shard never copies data: its commit point names its leader's segments and WAL
//! ranges ([`crate::Follow`]), and its state is always **one trusted leader commit point M plus
//! the replay of M's own WAL ranges up to the follower's cursor**. This module is what reads a
//! leader for a follower and says what of it may be trusted; search-server applies it.
//!
//! # What a follower may trust
//!
//! A leader's deposed owner can still land one more WAL object, commit point or cluster state
//! after its successor claimed the cluster (a write lists, checks the fence, then puts). Nobody
//! acknowledged that write and the successor never keeps it, so a follower must not either:
//!
//! - **An object of epoch E is trusted only if, after reading it, ownership marker E exists and
//!   is the newest.** A new owner writes its marker before it lists or reads anything, so an
//!   object read before a newer marker existed is in what the new owner kept. One look
//!   ([`Store::look_at_leader`]) reads, and [`Store::confirm_leader`] lists the markers after
//!   the look's last read finished: everything the look read stands or falls together.
//! - **An object of an epoch below E is trusted only if tenure E's adoption record names its
//!   version** ([`Adoption`], `search/c/<leader>/adopted/<epoch>.json`): what the tenure read
//!   after its claim ([`Store::recover_shards`], [`Store::load_cluster`]), written from what it
//!   kept of that read, never from a new listing. An idle shard keeps the commit point of
//!   whichever tenure last wrote it, and a late commit point of a deposed owner is the newest
//!   key too; only the record tells them apart. When the newest key isn't the one the record
//!   names, the follower reads the named one.
//! - **Without markers** (a cluster no lease ever claimed: one node, or a branch, restore or
//!   kept copy nobody loaded yet) there is one writer, and its objects are those of epoch 0.
//!
//! A commit point belongs to the leader's history only when its history id is the trusted
//! state's, or it has none (it predates ids): a reset writes its shards first and its state
//! last, and until the state carries the new id the follower stays where it is.
//!
//! # Reading the tail
//!
//! Replay ([`crate::wal::Wal::replay`]) freezes another node's open range at what exists, which
//! would turn an upload still in flight into a permanent skip. A follower reads with
//! [`Store::read_follow_tail`] instead: object storage only, the same filters as replay
//! (cluster, index uuid, shard, `since_ms`, epoch, all from the leader's range), and a cursor
//! that is a prefix: the highest file with everything at or below it read. A gap in an open
//! range is an upload in flight: it waits. A closed range is read to its end; a file missing
//! from it is final when the range says so (`skip`, or closed by its writer after shipping,
//! [`crate::WalSource::shipped`]) and waits otherwise, until a later leader commit point passes
//! it. An open range is read only while its tenure is the newest marker's: after a takeover
//! the follower waits for the new tenure's commit point, which freezes the old range.
//!
//! # Stopping
//!
//! [`close_at_cursor`] closes the ranges at exactly what was applied (a pause, a stop);
//! [`Store::drain_ranges`] closes a lost leader's open range at what exists, as a new owner
//! would, so the follower can finish it before it flushes: only the range of the tenure that
//! the look which found the leader gone saw as its newest (no later owner can contradict
//! that one; an earlier tenure's may hold its deposed owner's late objects).

use crate::keys::{self, ShardId, ShardVersion, Version};
use crate::manifest::{ClusterState, ShardManifest};
use crate::wal::WalSource;
use crate::{Store, random_u64};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A new history id: 128 random bits, hex.
pub(crate) fn new_history() -> String {
    format!("{:016x}{:016x}", random_u64(), random_u64())
}

/// What this node read of a cluster after claiming it for an epoch: the one read a tenure
/// makes of its cluster's state and of every shard's newest commit point.
pub(crate) struct Tenure {
    epoch: u64,
    state: Option<Version>,
    shards: Option<Vec<(ShardId, ShardVersion)>>,
}

impl Tenure {
    pub(crate) fn new(epoch: u64) -> Tenure {
        Tenure { epoch, state: None, shards: None }
    }

    pub(crate) fn read_state(&mut self, v: Option<Version>) {
        self.state = v;
    }

    /// Only the first read counts: what the tenure reads later it may have written itself.
    pub(crate) fn read_shards(&mut self, shards: Vec<(ShardId, ShardVersion)>) {
        if self.shards.is_none() {
            self.shards = Some(shards);
        }
    }
}

/// What a tenure of a followed cluster adopted: the versions it read after its claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adoption {
    pub epoch: u64,
    /// The cluster's history then. The record's key has no token, so this is what keeps a
    /// record that outlived a delete and restore under the same name (epochs start over) from
    /// being read as the new cluster's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
    /// The cluster state it loaded (`None`: the cluster had none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Version>,
    /// Each shard's newest commit point then: `(index uuid, shard, version)`.
    pub shards: Vec<(String, u32, ShardVersion)>,
}

impl Adoption {
    fn shard(&self, shard: &ShardId) -> Option<ShardVersion> {
        self.shards.iter().find(|(u, n, _)| *u == shard.index_uuid && *n == shard.shard).map(|(_, _, v)| *v)
    }
}

/// The largest adoption record read (a cluster of 100,000 shards is about 12 MB).
const MAX_ADOPTION: usize = 64 << 20;

/// The newest of `versions` (ascending) a follower may build on, given the newest ownership
/// marker and its tenure's adoption record. `named`: the version the record names for this
/// path.
fn trusted<V: Copy + PartialEq>(versions: &[V], epoch_of: impl Fn(&V) -> u64, marker: Option<u64>, named: Option<V>) -> Option<V> {
    match marker {
        // One writer, never claimed: its objects are those of epoch 0.
        None => versions.iter().rev().find(|v| epoch_of(v) == 0).copied(),
        Some(e) => {
            let top = versions.last()?;
            match epoch_of(top).cmp(&e) {
                std::cmp::Ordering::Equal => Some(*top),
                // An older tenure's: only the one the current tenure says it adopted.
                std::cmp::Ordering::Less => named.filter(|n| versions.contains(n)),
                // No owner writes above the newest marker.
                std::cmp::Ordering::Greater => None,
            }
        }
    }
}

/// A leader shard as one look found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderShard {
    /// Its newest trusted commit point.
    At(Version),
    /// Deleted (its index was): a tombstone the follower may trust.
    Deleted,
    /// It has commit points, none of them trusted yet (a tenure whose adoption record is still
    /// to come, or a deposed owner's late write).
    Untrusted,
    /// No commit point at all (never written, or its history is gone).
    Absent,
}

/// One look at a leader cluster: what existed, and what of it a follower may build on once
/// [`Store::confirm_leader`] says the look stands.
#[derive(Clone, Debug)]
pub struct LeaderView {
    pub cluster: String,
    pub index_uuid: String,
    /// The newest ownership marker when the look began (`None`: no markers).
    pub epoch: Option<u64>,
    adoption: Option<Adoption>,
    states: Vec<Version>,
    shards: BTreeMap<u32, Vec<ShardVersion>>,
    /// The listings of nodes' WAL objects made on this look, one per node: every shard of the
    /// index reads its tail against the same one.
    listings: std::sync::Arc<crate::wal::Listings>,
}

impl LeaderView {
    /// Nothing of the cluster is left: no state, no marker (deleted, or its name never held
    /// this cluster).
    pub fn gone(&self) -> bool {
        self.epoch.is_none() && self.states.is_empty()
    }

    /// Whether the newest marker's tenure wrote its adoption record (always true without
    /// markers: there is nothing to adopt).
    pub fn has_adoption(&self) -> bool {
        self.epoch.is_none() || self.adoption.is_some()
    }

    /// The version of the newest cluster state the follower may trust.
    pub fn state_version(&self) -> Option<Version> {
        trusted(&self.states, |v| v.epoch, self.epoch, self.adoption.as_ref().and_then(|a| a.state))
    }

    pub fn shard(&self, n: u32) -> LeaderShard {
        let Some(versions) = self.shards.get(&n).filter(|v| !v.is_empty()) else { return LeaderShard::Absent };
        let named = self.adoption.as_ref().and_then(|a| a.shard(&ShardId::new(self.index_uuid.clone(), n)));
        match trusted(versions, |v| v.version.epoch, self.epoch, named) {
            Some(v) if v.deleted => LeaderShard::Deleted,
            Some(v) => LeaderShard::At(v.version),
            None => LeaderShard::Untrusted,
        }
    }

    /// The shard numbers of the index that have any commit point.
    pub fn shard_numbers(&self) -> impl Iterator<Item = u32> + '_ {
        self.shards.keys().copied()
    }

    /// Whether an open range of this tenure may be read now: it must be the newest marker's
    /// (or there are no leases at all).
    fn current(&self, src: &WalSource) -> bool {
        src.epoch == self.epoch
    }
}

/// One operation read from a leader's WAL: the payload as the leader logged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowOp {
    pub seq_no: i64,
    /// The version of the leader index's mapping the operation needs (0: not recorded).
    pub mapping_version: u64,
    pub payload: Vec<u8>,
}

/// Where a follower shard is in its leader commit point's ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TailProgress {
    /// Per range, in the commit point's order: the highest file with everything at or below it
    /// applied or known skipped.
    pub cursor: Vec<Option<u64>>,
}

impl TailProgress {
    pub fn new(ranges: usize) -> TailProgress {
        TailProgress { cursor: vec![None; ranges] }
    }

    /// The first file of range `i` still to read.
    fn next(&self, i: usize, src: &WalSource) -> u64 {
        self.cursor.get(i).copied().flatten().map_or(src.from, |c| c.saturating_add(1).max(src.from))
    }
}

/// What one read of a follower shard's tail brought ([`Store::read_follow_tail`]).
#[derive(Debug, Default)]
pub struct FollowBatch {
    /// The files read, in order: `(range, file, operations)`. Applying file by file and moving
    /// the cursor to each file applied keeps the cursor a prefix.
    pub files: Vec<(usize, u64, Vec<FollowOp>)>,
    /// Where the cursor stands once every file above is applied (files known skipped included).
    pub after: TailProgress,
    /// Set when this read reaches the end of every closed range: the index in `files` where
    /// the open range's files start (`files.len()` when there are none). The leader filled its
    /// `seq_no` holes there (after its replay, without a WAL record), and so must the follower:
    /// once per commit point it is based on, after the files before the index and before any
    /// operation of the open range (filling later would take an operation still in flight for
    /// a hole).
    pub boundary: Option<usize>,
    /// Why the read stopped short of everything the commit point names, if it did.
    pub waiting: Option<String>,
    /// The commit point's open range belongs to a tenure that isn't the leader's current one:
    /// nothing past what the follower trusted before was read from it.
    pub stale_tenure: bool,
}

/// The most files one tail read takes (the rest comes with the next read).
const MAX_FILES: usize = 64;

/// The ranges of a following commit point closed at exactly what the follower applied: what a
/// pause, a stop or a branch keeps. Ranges nothing was applied from are dropped.
pub fn close_at_cursor(wal: &[WalSource], progress: &TailProgress) -> Vec<WalSource> {
    wal.iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let applied = progress.cursor.get(i).copied().flatten()?;
            let to = s.to.map_or(applied, |t| t.min(applied));
            (to >= s.from).then(|| WalSource { to: Some(to), ..s.clone() })
        })
        .collect()
}

impl Store {
    // ---- the leader's side ----

    /// Say what this tenure adopted, for the cluster's followers: its adoption record, from
    /// what this node kept of its one read of the cluster after claiming it. Written once per
    /// tenure (later calls find it). Call it after the load's reads ([`Store::load_cluster`],
    /// [`Store::recover_shards`]) and before serving when the cluster is followed, or when its
    /// first follower arrives; never build it from a new listing: that would name a deposed
    /// owner's commit point that landed after the load. `false`: nothing to say (no leases).
    pub async fn write_adoption(&self, cluster: &str) -> anyhow::Result<bool> {
        keys::validate_cluster(cluster)?;
        let epoch = self.epoch(cluster);
        if epoch == 0 {
            return Ok(false);
        }
        let record = {
            let tenures = self.inner.tenures.lock();
            let t = tenures.get(cluster).filter(|t| t.epoch == epoch).ok_or_else(|| anyhow::anyhow!("cluster [{cluster}] wasn't claimed by this node at epoch {epoch}"))?;
            let shards = t.shards.as_ref().ok_or_else(|| anyhow::anyhow!("cluster [{cluster}] wasn't read yet since its claim at epoch {epoch}"))?;
            Adoption { epoch, history: self.history(cluster), state: t.state, shards: shards.iter().map(|(s, v)| (s.index_uuid.clone(), s.shard, *v)).collect() }
        };
        // Create-only: a tenure says it once, and nothing rewrites what a follower read.
        let key = keys::adopted_key(cluster, epoch);
        let data = Bytes::from(serde_json::to_vec(&record)?);
        let _tells = self.tells(cluster, None);
        if self.objects().put_new(&key, data.clone()).await?.is_none() {
            // There is one already: this tenure's own, or one of another history that outlived
            // a delete and restore under the name (epochs start over). The key has no token, so
            // the history id is what tells: that one is replaced.
            let theirs = self.read_adoption(cluster, epoch).await.ok().flatten();
            if theirs.is_none_or(|t| t.history != record.history) {
                self.objects().put(&key, data).await?;
            }
        }
        Ok(true)
    }

    /// The adoption record of `cluster`'s tenure `epoch`, if it wrote one.
    pub async fn read_adoption(&self, cluster: &str, epoch: u64) -> anyhow::Result<Option<Adoption>> {
        let key = keys::adopted_key(cluster, epoch);
        let Some(raw) = self.objects().get(&key).await? else { return Ok(None) };
        anyhow::ensure!(raw.len() <= MAX_ADOPTION, "adoption record {key} is {} bytes", raw.len());
        let a: Adoption = serde_json::from_slice(&raw).map_err(|e| anyhow::anyhow!("adoption record {key} is damaged: {e}"))?;
        anyhow::ensure!(a.epoch == epoch, "adoption record {key} says epoch {}", a.epoch);
        Ok(Some(a))
    }

    // ---- the follower's side ----

    /// Look at leader `cluster` for a follower of its index `index_uuid`: its markers, its
    /// current tenure's adoption record, and which states and commit points exist. Nothing of
    /// it is trusted until [`Store::confirm_leader`] says so, after every read made on the
    /// look's strength (states, commit points, WAL objects) has finished.
    pub async fn look_at_leader(&self, cluster: &str, index_uuid: &str) -> anyhow::Result<LeaderView> {
        keys::validate_cluster(cluster)?;
        keys::validate_shard(&ShardId::new(index_uuid, 0))?;
        let epoch = self.owner_markers(cluster).await?.last().copied();
        let adoption = match epoch {
            Some(e) => self.read_adoption(cluster, e).await?,
            None => None,
        };
        let states = self.list_versions(&keys::state_prefix(cluster), ".json.zst").await?;
        let prefix = format!("{}{index_uuid}/", keys::shards_prefix(cluster));
        let mut shards: BTreeMap<u32, Vec<ShardVersion>> = BTreeMap::new();
        for (k, _) in self.objects().list(&prefix).await? {
            if let Some(keys::ClusterObject::Manifest { cluster: c, index_uuid: u, shard, version, deleted }) = keys::parse_cluster_key(&k)
                && c == cluster
                && u == index_uuid
            {
                shards.entry(shard).or_default().push(ShardVersion { version, deleted });
            }
        }
        for v in shards.values_mut() {
            v.sort_unstable();
        }
        Ok(LeaderView { cluster: cluster.to_string(), index_uuid: index_uuid.to_string(), epoch, adoption, states, shards, listings: Default::default() })
    }

    /// Whether everything read on `view`'s strength may be trusted: the newest ownership marker
    /// is still the one the look began with (a listing that starts now, after those reads).
    pub async fn confirm_leader(&self, view: &LeaderView) -> anyhow::Result<bool> {
        Ok(self.owner_markers(&view.cluster).await?.last().copied() == view.epoch)
    }

    /// The newest cluster state of the leader a follower may trust now, by the look's own
    /// marker and adoption record: a listing made when it is called. The leader saves a mapping
    /// before it logs an operation that needs it, and a look lists the states before it reads
    /// the WAL, so a follower asks again after its tail reads: when this is still the version
    /// the look found ([`LeaderView::state_version`]), the mapping it has is at least as new as
    /// every operation it just read.
    pub async fn leader_state_version(&self, view: &LeaderView) -> anyhow::Result<Option<Version>> {
        let states = self.list_versions(&keys::state_prefix(&view.cluster), ".json.zst").await?;
        Ok(trusted(&states, |v| v.epoch, view.epoch, view.adoption.as_ref().and_then(|a| a.state)))
    }

    /// The leader's cluster state at `v` ([`LeaderView::state_version`]); `None`: gone since
    /// the look.
    pub async fn leader_state(&self, view: &LeaderView, v: Version) -> anyhow::Result<Option<ClusterState>> {
        self.get_state(&view.cluster, v).await
    }

    /// The leader's commit point of shard `n` at `v` ([`LeaderView::shard`]); `None`: gone
    /// since the look.
    pub async fn leader_manifest(&self, view: &LeaderView, n: u32, v: Version) -> anyhow::Result<Option<ShardManifest>> {
        self.get_manifest(&view.cluster, &ShardId::new(view.index_uuid.clone(), n), ShardVersion { version: v, deleted: false }).await
    }

    /// Read the tail of a follower shard: the operations of leader shard `shard` past
    /// `after_seq_no` in the ranges `wal` (a trusted leader commit point's), from where
    /// `progress` stands. `view`: the look the commit point came from, which says whether an
    /// open range's tenure is still the current one; `None` reads closed ranges only (ranges
    /// already closed for good: a stop being finished, a drain). `floor`: what the follower's
    /// durable cursor says it applied before (a follower's new owner continuing from its commit
    /// point): files up to it were trusted when they were applied, so they are read again
    /// whatever tenure the leader is in now. `budget` bytes of operations end the read between
    /// two ranges; within one range it takes up to [`MAX_FILES`] files whatever they hold. See
    /// the module docs for what waits.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_follow_tail(
        &self,
        view: Option<&LeaderView>,
        shard: &ShardId,
        wal: &[WalSource],
        after_seq_no: i64,
        progress: &TailProgress,
        floor: Option<&TailProgress>,
        budget: usize,
    ) -> anyhow::Result<FollowBatch> {
        let w = self.wal();
        let mut out = FollowBatch { after: TailProgress { cursor: (0..wal.len()).map(|i| progress.cursor.get(i).copied().flatten()).collect() }, ..FollowBatch::default() };
        // One listing per node per look, whichever shard asks first.
        let listings = view.map(|v| v.listings.clone()).unwrap_or_default();
        let listings = &*listings;
        let mut bytes = 0usize;
        // Every closed range so far is read to its end.
        let mut closed_done = true;
        let mut open_seen = false;
        for (i, src) in wal.iter().enumerate() {
            if let Some(why) = &out.waiting {
                // Ranges are a history in order: nothing of a later one before an earlier one
                // is finished.
                tracing::trace!(shard = %shard, why, "follower tail waits");
                break;
            }
            let start = progress.next(i, src);
            // From there on, with the marker of the run after the range's: it's past every file of it.
            let listed = w.node_listing(&src.node, start, listings).await?;
            let present = |f: u64| listed.files.binary_search(&f).is_ok();
            // What to read of this range, and how far the cursor may move over what isn't there.
            let mut take: Vec<u64> = Vec::new();
            let mut reach: Option<u64> = None;
            match src.to {
                Some(to) => {
                    let mut f = start;
                    while f <= to && take.len() + out.files.len() < MAX_FILES {
                        if src.skips(f) {
                            reach = Some(f);
                        } else if present(f) {
                            take.push(f);
                            reach = Some(f);
                        } else if src.exact {
                            anyhow::bail!(
                                "WAL file {f} of node [{}] is missing from the range {}..={to} holding operations of leader shard {shard} of cluster [{}]",
                                src.node,
                                src.from,
                                src.cluster
                            );
                        } else if src.shipped {
                            // Its writer shipped everything before closing it: never written.
                            reach = Some(f);
                        } else {
                            out.waiting = Some(format!("file {f} of node [{}] isn't in object storage (yet)", src.node));
                            break;
                        }
                        f += 1;
                    }
                    if out.waiting.is_none() && f <= to {
                        out.waiting = Some("more files than one read takes".into());
                    }
                    if out.waiting.is_some() {
                        closed_done = false;
                    }
                }
                None => {
                    if closed_done && !open_seen {
                        out.boundary = Some(out.files.len());
                    }
                    open_seen = true;
                    if view.is_none_or(|v| !v.current(src)) {
                        // Only what the follower trusted before, when its commit point says so.
                        let trusted_to = floor.and_then(|f| f.cursor.get(i).copied().flatten());
                        let mut f = start;
                        while trusted_to.is_some_and(|t| f <= t) && present(f) && take.len() + out.files.len() < MAX_FILES {
                            take.push(f);
                            reach = Some(f);
                            f += 1;
                        }
                        out.waiting = Some(format!("the range of node [{}] belongs to an earlier tenure: waiting for the leader's commit point that closes it", src.node));
                        out.stale_tenure = true;
                    } else {
                        // The run that opened the range ends where the node's next run starts.
                        let end = listed.run_end(src.from).unwrap_or(u64::MAX);
                        let mut f = start;
                        while f <= end && present(f) && take.len() + out.files.len() < MAX_FILES {
                            take.push(f);
                            reach = Some(f);
                            f += 1;
                        }
                    }
                }
            }
            if !take.is_empty() {
                let seqs: BTreeSet<u64> = take.iter().copied().collect();
                let mut read: BTreeMap<u64, Vec<FollowOp>> = take.iter().map(|f| (*f, Vec::new())).collect();
                // (Both callbacks are told the file: an atomic, since they borrow it at once.)
                let current = std::sync::atomic::AtomicU64::new(0);
                w.read_range(src, shard, after_seq_no, seqs, &mut |file| current.store(file, std::sync::atomic::Ordering::Relaxed), &mut |r| {
                    bytes += r.payload.len();
                    let file = current.load(std::sync::atomic::Ordering::Relaxed);
                    read.entry(file).or_default().push(FollowOp { seq_no: r.seq_no, mapping_version: r.mapping_version, payload: r.payload.to_vec() });
                    Ok(())
                })
                .await?;
                for (f, ops) in read {
                    out.files.push((i, f, ops));
                }
            }
            if let Some(r) = reach {
                out.after.cursor[i] = Some(out.after.cursor[i].map_or(r, |c| c.max(r)));
            }
            if bytes >= budget && out.waiting.is_none() && i + 1 < wal.len() {
                out.waiting = Some("the read's byte budget".into());
            }
        }
        if closed_done && !open_seen && out.waiting.is_none() {
            out.boundary = Some(out.files.len());
        }
        Ok(out)
    }

    /// A lost leader's ranges, closed for good so its follower can finish them before it flushes
    /// (the leader index or cluster is gone: nothing more will be written to them).
    ///
    /// `tenure`: the leader's newest ownership marker in the look that found the leader gone
    /// (`None`: it never had one). Only that tenure's open range is closed at the newest file
    /// that exists, with the files missing below it recorded as skipped, as a new owner's
    /// freeze would: no later owner exists to contradict it. An open range of any other tenure
    /// is closed at what `progress` says the follower applied and trusted, and no further: its
    /// owner was deposed since, and what it shipped after its successor's freeze isn't the
    /// leader's history. A range the leader closed itself stays whole: it is history already.
    pub async fn drain_ranges(&self, wal: &[WalSource], progress: &TailProgress, tenure: Option<u64>) -> anyhow::Result<Vec<WalSource>> {
        let w = self.wal();
        let listings = crate::wal::Listings::default();
        let mut out = Vec::with_capacity(wal.len());
        for (i, src) in wal.iter().enumerate() {
            match src.to {
                Some(to) if to >= src.from => out.push(src.clone()),
                Some(_) => {}
                None if src.epoch == tenure => {
                    if src.node == self.node() {
                        // Whatever this node still holds of the leader's goes to object storage first.
                        w.sync_remote().await?;
                    }
                    out.push(w.freeze_at_listing(src, &listings).await?);
                }
                None => {
                    if let Some(applied) = progress.cursor.get(i).copied().flatten()
                        && applied >= src.from
                    {
                        out.push(WalSource { to: Some(applied), ..src.clone() });
                    }
                }
            }
        }
        Ok(out)
    }

    /// The states the leader's current tenure wrote (without leases: its one writer's), newest
    /// first: where a follower finds the last mapping of an index the newest state no longer
    /// has. Trusted like the rest of the look, once [`Store::confirm_leader`] says so.
    pub async fn leader_tenure_states(&self, view: &LeaderView) -> anyhow::Result<Vec<Version>> {
        let mut states = self.list_versions(&keys::state_prefix(&view.cluster), ".json.zst").await?;
        states.retain(|v| v.epoch == view.epoch.unwrap_or(0));
        states.reverse();
        Ok(states)
    }

    /// Write a follower shard's commit point as given: its segments, WAL ranges and
    /// [`crate::Follow`] section are the caller's (the leader's, while it follows), not
    /// maintained by the store as an attached shard's are. Fenced like any commit point; the
    /// shard must not be attached to this node's WAL.
    pub async fn write_follow_manifest(&self, cluster: &str, shard: &ShardId, m: &ShardManifest) -> anyhow::Result<ShardManifest> {
        keys::validate_cluster(cluster)?;
        keys::validate_shard(shard)?;
        anyhow::ensure!(m.follow.is_some(), "a follower shard's commit point names what it follows");
        anyhow::ensure!(m.local_checkpoint <= m.max_seq_no, "local checkpoint {} is past max seq_no {}", m.local_checkpoint, m.max_seq_no);
        anyhow::ensure!(!self.wal().is_attached(cluster, shard), "shard {shard} of cluster [{cluster}] is attached to this node's WAL: it isn't following");
        let track = self.shard_track(cluster, shard);
        let mut t = track.lock().await;
        anyhow::ensure!(t.wal.is_none(), "shard {shard} of cluster [{cluster}] is attached to this node's WAL: it isn't following");
        self.put_manifest(&mut t, cluster, shard, m.clone(), crate::Put::Next).await
    }
}
