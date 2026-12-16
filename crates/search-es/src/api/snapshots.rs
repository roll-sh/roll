//! Snapshot and repository APIs (`/_snapshot`): register, get, verify, clean up and delete
//! repositories; create, get, status, clone, delete and restore snapshots; the
//! `repositories.default_repository` setting.
//!
//! Repositories follow Elasticsearch's rules for names, types (`fs` under `path.repo`, `url`
//! within `path.repo` or `repositories.url.allowed_urls`, `source` over a delegate type; other
//! types answer as on a node without their plugin) and read-only flags. Contents are kept per
//! location ([`crate::meta::snapshots`]): a snapshot captures index and data stream metadata
//! and, with `include_global_state`, templates, pipelines, scripts and persistent settings.
//!
//! Shard contents: a snapshot keeps each shard's searcher as of the snapshot (immutable
//! segments, shared rather than copied, as Elasticsearch's incremental snapshots reuse files)
//! in [`SnapshotData`], and a restore indexes those documents into the restored index with
//! their ids, routing, versions and sequence numbers, logged like any write so the restored
//! data is durable. A durable server keeps them in object storage instead
//! ([`crate::engine::SnapshotStorage`]): taking a snapshot commits each shard and pins that
//! commit point (its segments stay shared with the index), before the snapshot is recorded, so
//! a restore after an unload, a crash or on another node gets the same documents; deleting
//! the snapshot drops the pins. Because copies exist before their snapshot is recorded, a copy
//! no recorded snapshot uses is only garbage when its snapshot can never be recorded, or once
//! it outlived [`LEFTOVER_GRACE`] (what a crash between the two leaves); snapshots being taken
//! and restores running here are tracked in [`SnapshotData`], so concurrent deletions neither
//! drop an unfinished snapshot's copies nor the ones a restore is reading (Elasticsearch's
//! `SnapshotsInProgress` and `RestoreInProgress`). Without one they live with the process:
//! after a restart a snapshot restores its metadata only.
//!
//! `s3` repositories ([`s3`]) keep their snapshots in a bucket the tenant names instead: shard
//! contents are uploaded as documents and the repository data lives there, the cluster keeping
//! a copy. roll's default repository ([`install_default_repository`]) is an `s3` repository on
//! roll's side, kept like the others in the cluster's own storage.
//!
//! While a snapshot is being taken it is visible as Elasticsearch shows a `SnapshotsInProgress`
//! entry: `IN_PROGRESS` to `GET _snapshot` (and `_current`), `STARTED` with per-shard stages to
//! `_status`, and its name is taken. Each shard's files (what its copy references and what it
//! added since the latest earlier snapshot of the shard in the repository) are recorded with
//! the snapshot, for `_status` and `index_details`.

use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::meta::names::random_uuid;
use crate::meta::resolve::{self, IndicesOptions};
use crate::meta::settings::Settings;
use crate::meta::snapshots::{Repository, RepositoryData, ShardFiles, Snapshot};
use crate::meta::{ClusterState, IndexMeta, IndexState, Metadata};
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xcontent::filter::glob_match;
use std::sync::Arc;

mod analyze;
mod cloud;
mod elastic;
mod elastic_restore;
mod refs;
mod s3;
mod transfer;
pub use analyze::analyze_repository;
pub use elastic::decode_id as decode_elasticsearch_id;
pub use elastic_restore::{ShardView as RestoringShard, resume as resume_elasticsearch_restores};
pub use s3::ALLOW_PRIVATE as S3_ALLOW_PRIVATE;
pub(crate) use cloud::{AZURE_CONTAINER, seal_stored_secrets, secret_kind};

/// The settings of repository type `ty` that are credentials (`s3`'s `access_key`, …): any of
/// them may be a roll secrets reference, set only through roll's control plane.
pub fn credential_settings(ty: &str) -> &'static [&'static str] {
    cloud::secret_names(ty)
}

/// The shard contents of this process's snapshots, by snapshot uuid and index name (one
/// searcher per shard), and the snapshot operations running here.
#[derive(Default)]
pub struct SnapshotData {
    by_snapshot: parking_lot::Mutex<std::collections::HashMap<String, SnapshotIndices>>,
    /// Uuids of the snapshots being taken or cloned here. Their durable copies are written
    /// before they are recorded: no sweep may take those copies for leftovers.
    taking: parking_lot::Mutex<std::collections::HashSet<String>>,
    /// Restores running here (Elasticsearch's `RestoreInProgress`): their snapshots can't be
    /// deleted until they finish, or the copies they are reading would go.
    restoring: parking_lot::Mutex<Vec<Restoring>>,
    /// Snapshots being taken here, as `GET _snapshot` and `_status` show them until they are
    /// recorded (Elasticsearch's `SnapshotsInProgress`).
    running: parking_lot::Mutex<Vec<Arc<Running>>>,
    /// Told whenever a snapshot stops running here (a deletion waits for them).
    running_ended: tokio::sync::Notify,
    /// Deletions and cleanups running here, by repository (Elasticsearch's
    /// `SnapshotDeletionsInProgress` and `RepositoryCleanupInProgress`): a snapshot starts in a
    /// repository only while none runs there, or it could take as its base a snapshot one is
    /// removing, or upload what one is about to call unreferenced. Kept under `running`'s lock.
    deleting: parking_lot::Mutex<Vec<String>>,
    /// Told whenever a deletion or cleanup ends here (a snapshot starting waits for them).
    deletion_ended: tokio::sync::Notify,
    /// Each repository's bucket traffic here, by name: throttles and counters.
    io: parking_lot::Mutex<std::collections::HashMap<String, Arc<transfer::RepoIo>>>,
    /// The cluster's `indices.recovery.max_bytes_per_sec`, which restores also pay.
    recovery: Arc<transfer::RateLimiter>,
    /// Repositories' resolved credential references, kept while their digests stay the same.
    refs: refs::KeptRefs,
    /// Restores from repositories Elasticsearch wrote, running here.
    elastic: elastic_restore::Running,
    /// The repository data last parsed of each Elasticsearch repository, by location: a
    /// generation is written once, so the same generation isn't read and parsed again.
    elastic_data: parking_lot::Mutex<std::collections::HashMap<String, elastic::CachedData>>,
}

impl SnapshotData {
    /// Repository `name`'s traffic, its limits set from `r`'s settings.
    fn repo_io(&self, name: &str, r: &Repository, st: &ClusterState) -> Arc<transfer::RepoIo> {
        let io = self.io.lock().entry(name.to_string()).or_default().clone();
        transfer::apply_rates(&io, &r.settings);
        self.recovery.set(transfer::recovery_rate(st));
        io
    }

    /// The shards of index `uuid` while a restore from an Elasticsearch repository fills them
    /// (`_recovery`).
    pub fn elastic_shards(&self, uuid: &str) -> Option<Vec<elastic_restore::ShardView>> {
        self.elastic.progress(uuid).map(|p| p.iter().map(|s| s.view()).collect())
    }

    /// `_nodes/stats` `repositories.<name>`.
    pub fn repository_stats(&self, name: &str, human: bool) -> Value {
        match self.io.lock().get(name) {
            Some(io) => io.stats(human),
            None => transfer::idle_stats(human),
        }
    }
}

/// A snapshot being taken: what it will record, and how far each shard got.
struct Running {
    repo: String,
    /// The snapshot as planned (state `IN_PROGRESS`, no end time).
    snapshot: Snapshot,
    /// `(index name, index uuid, shard stages)`, by index name.
    shards: parking_lot::Mutex<Vec<(String, String, Vec<ShardRun>)>>,
}

/// One shard of a running snapshot (`SnapshotsInProgress.ShardState` as `_status` maps it).
#[derive(Clone, Copy, Debug)]
enum ShardRun {
    /// Not started (`INIT`).
    Queued,
    Started { start_ms: i64 },
    Done(ShardFiles),
}

impl Running {
    fn set(&self, index_uuid: &str, shard: u32, run: ShardRun) {
        let mut g = self.shards.lock();
        if let Some(slot) = g.iter_mut().find(|(_, u, _)| u == index_uuid).and_then(|(_, _, v)| v.get_mut(shard as usize)) {
            *slot = run;
        }
    }

    /// The snapshot as `GET _snapshot` shows it now (`SnapshotInfo.inProgress`): no end time,
    /// the shards done so far successful, no index details.
    fn info(&self) -> Snapshot {
        let done = self.shards.lock().iter().flat_map(|(_, _, v)| v.iter()).filter(|r| matches!(r, ShardRun::Done(_))).count() as i64;
        Snapshot { end_ms: 0, successful_shards: done, index_meta: Default::default(), ..self.snapshot.clone() }
    }
}

/// Marks a snapshot as running while alive.
struct RunningGuard<'a> {
    data: &'a SnapshotData,
    entry: Arc<Running>,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        self.data.running.lock().retain(|r| !Arc::ptr_eq(r, &self.entry));
        self.data.running_ended.notify_waiters();
    }
}

/// Marks a deletion or cleanup as running in a repository while alive.
struct DeletionGuard<'a> {
    data: &'a SnapshotData,
    repo: String,
}

impl Drop for DeletionGuard<'_> {
    fn drop(&mut self) {
        let mut d = self.data.deleting.lock();
        if let Some(i) = d.iter().position(|r| *r == self.repo) {
            d.remove(i);
        }
        drop(d);
        self.data.deletion_ended.notify_waiters();
    }
}

/// A running restore: `(restore uuid, repository, snapshot name)`.
type Restoring = (String, String, String);

/// Marks a snapshot uuid as being taken while alive.
struct Taking<'a> {
    data: &'a SnapshotData,
    uuid: String,
}

impl Drop for Taking<'_> {
    fn drop(&mut self) {
        self.data.taking.lock().remove(&self.uuid);
    }
}

/// Marks a restore as running while alive.
struct RestoreGuard<'a> {
    data: &'a SnapshotData,
    id: String,
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        self.data.restoring.lock().retain(|(id, _, _)| *id != self.id);
    }
}

/// One snapshot's shard searchers, by index name.
type SnapshotIndices = std::collections::HashMap<String, Arc<Vec<search_index::Searcher>>>;

impl SnapshotData {
    fn put(&self, snapshot: &str, index: &str, shards: Vec<search_index::Searcher>) {
        self.by_snapshot.lock().entry(snapshot.to_string()).or_default().insert(index.to_string(), Arc::new(shards));
    }

    fn get(&self, snapshot: &str, index: &str) -> Option<Arc<Vec<search_index::Searcher>>> {
        self.by_snapshot.lock().get(snapshot).and_then(|m| m.get(index)).cloned()
    }

    fn forget(&self, snapshot: &str) {
        self.by_snapshot.lock().remove(snapshot);
    }

    fn taking(&self, uuid: &str) -> Taking<'_> {
        self.taking.lock().insert(uuid.to_string());
        Taking { data: self, uuid: uuid.to_string() }
    }

    /// Shows `planned` (state `IN_PROGRESS`) as running in repository `repo` until the guard
    /// drops; `None` while a deletion or cleanup runs there (wait for it with
    /// [`SnapshotData::no_deletion`], then plan again). Fails when a snapshot of that name is
    /// already running there (`SnapshotsServiceUtils.ensureSnapshotNameNotRunning`).
    fn start_running(&self, repo: &str, planned: &Snapshot, st: &ClusterState) -> EsResult<Option<RunningGuard<'_>>> {
        let mut g = self.running.lock();
        if self.deleting.lock().iter().any(|r| r == repo) {
            return Ok(None);
        }
        if g.iter().any(|r| r.repo == repo && r.snapshot.name == planned.name) {
            let snap = &planned.name;
            return Err(EsError::new(400, "snapshot_name_already_in_use_exception", format!(
                "[{repo}:{snap}] Invalid snapshot name [{snap}], snapshot with the same name is already in-progress"
            )));
        }
        let shards = planned
            .indices
            .iter()
            .filter_map(|n| st.metadata.indices.get(n).map(|i| (n.clone(), i.uuid.clone(), vec![ShardRun::Queued; i.number_of_shards() as usize])))
            .collect();
        let snapshot = Snapshot { state: "IN_PROGRESS".into(), end_ms: 0, successful_shards: 0, shard_files: Default::default(), ..planned.clone() };
        let entry = Arc::new(Running { repo: repo.to_string(), snapshot, shards: parking_lot::Mutex::new(shards) });
        g.push(entry.clone());
        Ok(Some(RunningGuard { data: self, entry }))
    }

    /// Waits until no snapshot runs in repository `repo` here, then shows a deletion running
    /// there until the guard drops: snapshots starting meanwhile wait for it.
    async fn begin_deletion(&self, repo: &str) -> DeletionGuard<'_> {
        loop {
            // Asked for before looking, so an end between the two isn't missed.
            let ended = self.running_ended.notified();
            {
                let g = self.running.lock();
                if !g.iter().any(|r| r.repo == repo) {
                    self.deleting.lock().push(repo.to_string());
                    return DeletionGuard { data: self, repo: repo.to_string() };
                }
            }
            ended.await;
        }
    }

    /// `_cleanup`: refused while a snapshot runs in repository `repo` (as Elasticsearch
    /// refuses it), else shown as running there until the guard drops.
    fn begin_cleanup(&self, repo: &str) -> EsResult<DeletionGuard<'_>> {
        let g = self.running.lock();
        if g.iter().any(|r| r.repo == repo) {
            return Err(EsError::illegal_state(format!("Cannot cleanup [{repo}] - a snapshot is currently running")));
        }
        self.deleting.lock().push(repo.to_string());
        Ok(DeletionGuard { data: self, repo: repo.to_string() })
    }

    /// Waits until no deletion or cleanup runs in repository `repo` here.
    async fn no_deletion(&self, repo: &str) {
        loop {
            let ended = self.deletion_ended.notified();
            if !self.deleting.lock().iter().any(|r| r == repo) {
                return;
            }
            ended.await;
        }
    }

    /// The snapshots running in repository `repo` that it hasn't recorded yet.
    fn running_in(&self, repo: &str, recorded: Option<&RepositoryData>) -> Vec<Arc<Running>> {
        self.running
            .lock()
            .iter()
            .filter(|r| r.repo == repo && !recorded.is_some_and(|d| d.snapshots.iter().any(|s| s.uuid == r.snapshot.uuid)))
            .cloned()
            .collect()
    }

    fn restoring(&self, repo: &str, snapshot: &str) -> RestoreGuard<'_> {
        let id = random_uuid();
        self.restoring.lock().push((id.clone(), repo.to_string(), snapshot.to_string()));
        RestoreGuard { data: self, id }
    }

    /// `concurrent_snapshot_execution_exception` when one of the `deleting` snapshots
    /// (`(name, uuid)`, of repository `repo`) is being restored.
    fn check_not_restoring(&self, repo: &str, deleting: &[(String, String)]) -> EsResult<()> {
        let running = self.restoring.lock();
        let Some((name, uuid)) = deleting.iter().find(|(name, _)| running.iter().any(|(_, r, s)| r == repo && s == name)) else { return Ok(()) };
        let (first, first_uuid) = &deleting[0];
        let entries: Vec<String> = running.iter().filter(|(_, r, s)| r == repo && s == name).map(|(id, _, _)| format!("{{{id}}}{{default:{repo}:{name}/{uuid}}}")).collect();
        Err(EsError::new(503, "concurrent_snapshot_execution_exception", format!(
            "[default:{repo}:{first}/{first_uuid}] cannot delete snapshot during a restore in progress in [RestoreInProgress[{}]]",
            entries.join(",")
        )))
    }

    /// `_clone`: the target shares the source's shard contents for the indices it keeps.
    fn clone_into(&self, source: &str, target: &str, indices: &[String]) {
        let mut g = self.by_snapshot.lock();
        let Some(src) = g.get(source) else { return };
        let kept: SnapshotIndices = src.iter().filter(|(k, _)| indices.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        g.insert(target.to_string(), kept);
    }
}

/// The files of each captured shard, by index uuid: what a snapshot records
/// ([`Snapshot::shard_files`]) once it is.
type CapturedFiles = parking_lot::Mutex<std::collections::HashMap<String, Vec<ShardFiles>>>;

/// The size of a shard snapshot's commit point when the shard has no durable one (in-memory
/// snapshots): what an empty shard's `segments_N` takes in Elasticsearch 9.5.5.
const COMMIT_BYTES: u64 = 227;

/// `LiveDocs::encode`'s size: a 44-byte header and checksum around one bit per document.
fn live_docs_bytes(max_doc: u32) -> u64 {
    44 + u64::from(max_doc).div_ceil(64) * 8
}

/// The latest snapshot recorded at `location` that holds index `index_uuid`, as `(snapshot
/// uuid, index name in it)`: the files a new snapshot of the index shares with it are not
/// incremental.
fn previous_snapshot(st: &ClusterState, location: &str, index_uuid: &str) -> Option<(String, String)> {
    let data = st.metadata.repository_data.get(location)?;
    data.snapshots.iter().rev().find_map(|s| {
        s.index_meta.iter().find(|(_, m)| stored_index(m).is_some_and(|(u, _)| u == index_uuid)).map(|(name, _)| (s.uuid.clone(), name.clone()))
    })
}

/// An in-memory shard snapshot's files: its segments, their live docs and a commit point,
/// those `previous` (the same shard in the previous snapshot) shares not being incremental.
fn searcher_files(s: &search_index::Searcher, previous: Option<&search_index::Searcher>) -> ShardFiles {
    let mut f = ShardFiles { segments: s.segments().len() as u32, ..ShardFiles::default() };
    let mut changed = previous.is_none_or(|p| p.segments().len() != s.segments().len());
    for seg in s.segments() {
        let old = previous.and_then(|p| p.segments().iter().find(|o| o.reader.id() == seg.reader.id()));
        let bytes = seg.reader.size_in_bytes();
        f.file_count += 1;
        f.size_in_bytes += bytes;
        if old.is_none() {
            changed = true;
            f.incremental_file_count += 1;
            f.incremental_size_in_bytes += bytes;
        }
        if seg.live.is_some() {
            let live = live_docs_bytes(seg.max_doc());
            f.file_count += 1;
            f.size_in_bytes += live;
            if old.is_none_or(|o| o.num_docs != seg.num_docs) {
                changed = true;
                f.incremental_file_count += 1;
                f.incremental_size_in_bytes += live;
            }
        }
    }
    f.file_count += 1;
    f.size_in_bytes += COMMIT_BYTES;
    if changed {
        f.incremental_file_count += 1;
        f.incremental_size_in_bytes += COMMIT_BYTES;
    }
    f
}

/// In-memory snapshots: captures the shards of `indices` (names; refreshed, so every
/// acknowledged write is in) as snapshot `snapshot`'s, noting their files in `files`.
fn capture_shards(ctx: &Ctx, snapshot: &str, location: &str, indices: &[String], running: Option<&Running>, files: &CapturedFiles) -> EsResult<()> {
    let st = ctx.state();
    for name in indices {
        let Some(idx) = st.metadata.indices.get(name) else { continue };
        let Some(e) = ctx.cluster.engine.loaded(&idx.uuid) else { continue };
        let previous = previous_snapshot(&st, location, &idx.uuid).and_then(|(u, n)| ctx.cluster.snapshot_data.get(&u, &n));
        let mut shards = Vec::with_capacity(e.shards.len());
        let mut out = Vec::with_capacity(e.shards.len());
        for (n, s) in e.shards.iter().enumerate() {
            let start_ms = crate::time::now_millis();
            if let Some(r) = running {
                r.set(&idx.uuid, n as u32, ShardRun::Started { start_ms });
            }
            s.publish()?;
            let searcher = s.searcher();
            let mut f = searcher_files(&searcher, previous.as_ref().and_then(|p| p.get(n)));
            f.start_ms = start_ms;
            f.time_ms = (crate::time::now_millis() - start_ms).max(0);
            if let Some(r) = running {
                r.set(&idx.uuid, n as u32, ShardRun::Done(f));
            }
            shards.push(searcher);
            out.push(f);
        }
        ctx.cluster.snapshot_data.put(snapshot, name, shards);
        files.lock().insert(idx.uuid.clone(), out);
    }
    Ok(())
}

/// The uuid and shard count of an index as a snapshot stored it.
fn stored_index(meta: &Value) -> Option<(String, u32)> {
    let settings = meta.get("settings")?;
    let uuid = settings.get("index.uuid")?.as_str()?.to_string();
    let shards = settings.get("index.number_of_shards").and_then(|v| v.as_str()).and_then(|v| v.parse().ok()).unwrap_or(1);
    Some((uuid, shards))
}

/// The shard count of an index as a snapshot stored it.
fn stored_shards(meta: &Value) -> usize {
    meta.get("settings").and_then(|s| s.get("index.number_of_shards")).and_then(|v| v.as_str()).and_then(|v| v.parse().ok()).unwrap_or(1)
}

/// The indices a snapshot records, as `(index uuid, shards)`: what its durable copies are
/// keyed by and what a restore loads.
fn recorded_indices(s: &Snapshot) -> Vec<(String, u32)> {
    s.index_meta.values().filter_map(stored_index).collect()
}

/// Durable snapshots: pins the current contents of `indices` (`(index uuid, shards)`) as
/// snapshot `uuid`'s copies, noting their files in `files`.
async fn capture_durable(
    ctx: &Ctx<'_>,
    store: &dyn crate::engine::SnapshotStorage,
    uuid: &str,
    location: &str,
    indices: &[(String, u32)],
    running: Option<&Running>,
    files: &CapturedFiles,
) -> EsResult<()> {
    for (index_uuid, shards) in indices {
        let engine = ctx.cluster.engine.loaded(index_uuid);
        let previous = previous_snapshot(&ctx.state(), location, index_uuid).map(|(u, _)| u);
        let mut out = Vec::with_capacity(*shards as usize);
        for n in 0..*shards {
            let start_ms = crate::time::now_millis();
            if let Some(r) = running {
                r.set(index_uuid, n, ShardRun::Started { start_ms });
            }
            let mut f = store.capture(uuid, index_uuid, n, engine.as_ref(), previous.as_deref()).await?;
            f.start_ms = start_ms;
            f.time_ms = (crate::time::now_millis() - start_ms).max(0);
            if let Some(r) = running {
                r.set(index_uuid, n, ShardRun::Done(f));
            }
            out.push(f);
        }
        files.lock().insert(index_uuid.clone(), out);
    }
    Ok(())
}

/// How old a durable copy no recorded snapshot uses must be before a sweep drops it: a
/// snapshot's copies are written before it is recorded, and only this process knows which
/// snapshots it is taking. The grace covers another instance of the cluster (one being
/// unloaded or deposed) that is still between the two.
pub const LEFTOVER_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Durable snapshots: drops the shard copies that no recorded snapshot uses. Those `now`
/// selects (snapshots that can never be recorded: deleted ones, or ones that failed before
/// they were) go at once; any other unused one (a crash between capture and record, an index
/// deleted while it was being captured) once it is `grace` old, unless its snapshot is being
/// taken here. A copy that stays is dropped by a later sweep, so failures are only reported.
async fn drop_unused_copies(
    cluster: &crate::Cluster,
    store: &dyn crate::engine::SnapshotStorage,
    now: impl Fn(&crate::engine::SnapshotCopy) -> bool,
    grace: std::time::Duration,
) -> EsResult<()> {
    let copies = store.copies().await?;
    if copies.is_empty() {
        return Ok(());
    }
    let st = cluster.state();
    let mut used: std::collections::HashSet<(&str, String)> = std::collections::HashSet::new();
    // Snapshots in a tenant's bucket keep no copies here (a closed index's pin lasts only while
    // it is uploaded).
    for (_, d) in st.metadata.repository_data.iter().filter(|(k, _)| !crate::meta::snapshots::bucket_location(k)) {
        for s in &d.snapshots {
            used.extend(recorded_indices(s).into_iter().map(|(u, _)| (s.uuid.as_str(), u)));
        }
    }
    let taking = cluster.snapshot_data.taking.lock().clone();
    let (mut at_once, mut later) = (Vec::new(), Vec::new());
    for c in copies {
        if now(&c) {
            at_once.push(c);
        } else if !used.contains(&(c.snapshot.as_str(), c.index_uuid.clone())) && !taking.contains(&c.snapshot) {
            later.push(c);
        }
    }
    store.drop_copies(&at_once, None).await?;
    if !later.is_empty() {
        store.drop_copies(&later, Some(grace)).await?;
    }
    Ok(())
}

/// Durable snapshots: drops the shard copies no recorded snapshot uses that are at least
/// `grace` old (leftovers of a crash between capturing and recording a snapshot). The server
/// runs it in the background after a cluster wakes; snapshot operations sweep too. A cluster
/// that never had a repository of its own and never recorded a snapshot isn't listed: waking
/// a cluster that only has roll's default repository costs no listing (a first snapshot there
/// cut short by a crash is swept by the next snapshot operation).
pub async fn sweep_leftover_copies(cluster: &crate::Cluster, grace: std::time::Duration) -> EsResult<()> {
    let Some(store) = cluster.engine.snapshot_storage() else { return Ok(()) };
    {
        let st = cluster.state();
        if st.metadata.repositories.values().all(|r| r.roll_managed()) && st.metadata.repository_data.is_empty() {
            return Ok(());
        }
    }
    drop_unused_copies(cluster, &*store, |_| false, grace).await
}

/// Durable `PUT _snapshot/{repository}/{snapshot}`: a recorded snapshot's copies are complete.
/// Plans the snapshot against the current state, captures what it includes, then records it,
/// unless it would now include an index without a copy (created, or deleted and created again,
/// since the plan): that one is captured and recording is tried again. An error carries whether
/// the snapshot may have been recorded anyway (saving the cluster state failed).
#[allow(clippy::too_many_arguments)]
async fn create_durable<B>(
    ctx: &Ctx<'_>,
    store: &dyn crate::engine::SnapshotStorage,
    uuid: &str,
    repo: &str,
    snap: &str,
    planned: &Snapshot,
    running: &Running,
    files: &CapturedFiles,
    build: B,
) -> Result<Arc<Snapshot>, (EsError, bool)>
where
    B: FnOnce(&mut ClusterState) -> EsResult<Arc<Snapshot>> + Clone + Send,
{
    use std::sync::atomic::{AtomicBool, Ordering};
    const ROUNDS: usize = 8;
    let location = ctx.state().metadata.repositories.get(repo).map(|r| r.location_key()).unwrap_or_default();
    let mut captured: std::collections::HashSet<String> = std::collections::HashSet::new();
    for round in 0..ROUNDS {
        let planned = match round {
            0 => planned.clone(),
            _ => (*build.clone()(&mut (*ctx.state()).clone()).map_err(|e| (e, false))?).clone(),
        };
        let missing: Vec<(String, u32)> = recorded_indices(&planned).into_iter().filter(|(u, _)| !captured.contains(u)).collect();
        capture_durable(ctx, store, uuid, &location, &missing, Some(running), files).await.map_err(|e| (e, false))?;
        captured.extend(missing.into_iter().map(|(u, _)| u));
        let (late, saving) = (AtomicBool::new(false), AtomicBool::new(false));
        let attempt = build.clone();
        let recorded = ctx
            .cluster
            .update(|st| {
                let s = attempt(st)?;
                if recorded_indices(&s).iter().any(|(u, _)| !captured.contains(u)) {
                    late.store(true, Ordering::Relaxed);
                    return Err(EsError::internal("an index appeared while the snapshot was being taken"));
                }
                saving.store(true, Ordering::Relaxed);
                Ok(s)
            })
            .await;
        match recorded {
            Ok(s) => return Ok(s),
            Err(_) if late.load(Ordering::Relaxed) => continue,
            Err(e) => return Err((e, saving.load(Ordering::Relaxed))),
        }
    }
    Err((EsError::new(500, "snapshot_exception", format!("[{repo}:{snap}] indices kept being created while the snapshot was being taken")), false))
}

/// `Strings.INVALID_FILENAME_CHARS` in the order Elasticsearch prints the set.
pub(crate) const INVALID_CHARS: &[char] = &[' ', '"', '*', '\\', '<', '|', ',', '>', '/', '?'];
pub(crate) const INVALID_CHARS_TEXT: &str = "[ , \", *, \\, <, |, ,, >, /, ?]";

fn repository_exception(name: &str, msg: impl std::fmt::Display) -> EsError {
    EsError::new(500, "repository_exception", format!("[{name}] {msg}"))
}

/// The generation after `g`: none past [`s3::GENERATION_MAX`], so readers and writers never
/// overflow.
fn next_generation(g: i64) -> EsResult<i64> {
    g.checked_add(1).filter(|n| *n <= s3::GENERATION_MAX).ok_or_else(|| EsError::illegal_state(format!("the repository is at generation [{g}], the last there is")))
}

fn repository_missing(name: &str) -> EsError {
    EsError::new(404, "repository_missing_exception", format!("[{name}] missing"))
}

fn snapshot_missing(repo: &str, snap: &str) -> EsError {
    EsError::new(404, "snapshot_missing_exception", format!("[{repo}:{snap}] is missing"))
}

/// Registered repositories, for the health report.
pub fn repository_count(st: &ClusterState) -> usize {
    st.metadata.repositories.len()
}

/// `RepositoriesService.validateRepositoryName`.
fn validate_repository_name(name: &str) -> EsResult<()> {
    if name.is_empty() {
        return Err(repository_exception(name, "cannot be empty"));
    }
    if name.contains('#') {
        return Err(repository_exception(name, "must not contain '#'"));
    }
    if name.contains(INVALID_CHARS) {
        return Err(repository_exception(name, format!("must not contain the following characters {INVALID_CHARS_TEXT}")));
    }
    Ok(())
}

/// `path.repo` of the node.
fn repo_paths(ctx: &Ctx) -> Vec<String> {
    cluster_repo_paths(ctx.cluster)
}

fn cluster_repo_paths(cluster: &crate::Cluster) -> Vec<String> {
    cluster.config.node_setting("path.repo").map(|v| v.split(',').map(|p| p.trim().trim_end_matches('/').to_string()).filter(|p| !p.is_empty()).collect()).unwrap_or_default()
}

/// `Environment.resolveRepoDir`: a relative location resolves under the first `path.repo`; an
/// absolute one must lie under one of them.
fn resolve_location(paths: &[String], location: &str) -> Option<String> {
    let first = paths.first()?;
    let full = if location.starts_with('/') { location.to_string() } else { format!("{first}/{location}") };
    let normalized = normalize_path(&full);
    paths.iter().any(|p| normalized == *p || normalized.starts_with(&format!("{p}/"))).then_some(normalized)
}

fn normalize_path(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Validates a repository definition the way creating the repository instance does.
fn validate_repository(ctx: &Ctx, name: &str, ty: &str, settings: &Settings) -> EsResult<()> {
    let paths = repo_paths(ctx);
    let fs_location = |settings: &Settings| -> EsResult<()> {
        let location = settings.get("location").unwrap_or_default();
        if location.is_empty() {
            return Err(repository_exception(name, "missing location"));
        }
        if resolve_location(&paths, location).is_none() {
            let reason = if paths.is_empty() {
                format!("location [{location}] doesn't match any of the locations specified by path.repo because this setting is empty")
            } else {
                format!("location [{location}] doesn't match any of the locations specified by path.repo")
            };
            return Err(repository_exception(name, reason));
        }
        Ok(())
    };
    let failed = |e: EsError| repository_exception(name, "failed to create repository").caused_by(e);
    cloud::secret_shapes(ty, settings).map_err(failed)?;
    if ty == "gcs" {
        cloud::gcs_bucket(name, settings).map_err(failed)?;
    }
    // `BlobStoreRepository`'s constructor reads `compress` and the throttles before the type's
    // own settings, and `readonly` after them.
    let blob_store = matches!(ty, "fs" | "url" | "source" | "s3" | "gcs" | "azure");
    if blob_store {
        if let Some(v) = settings.get("compress") {
            crate::units::parse_bool(v).map_err(failed)?;
        }
        transfer::validate_rates(settings).map_err(failed)?;
    }
    let own = match ty {
        "fs" => fs_location(settings).map_err(failed),
        "source" => {
            let Some(delegate) = settings.get("delegate_type").filter(|d| !d.is_empty()) else {
                return Err(failed(EsError::illegal_argument("Repository [source] requires a [delegate_type] setting")));
            };
            match delegate {
                "fs" => fs_location(settings).map_err(failed),
                "url" => validate_url(ctx, name, settings, &paths),
                other => Err(repository_exception(name, format!("repository type [{other}] does not exist for project [default]"))),
            }
        }
        "url" => validate_url(ctx, name, settings, &paths),
        "s3" => s3::validate(ctx.cluster, name, settings),
        "gcs" => cloud::validate_gcs(ctx.cluster, name, settings),
        "azure" => cloud::validate_azure(name, settings),
        other => Err(repository_exception(name, format!("repository type [{other}] does not exist for project [default]"))),
    };
    own?;
    if blob_store && let Some(v) = settings.get("readonly") {
        crate::units::parse_bool(v).map_err(failed)?;
    }
    Ok(())
}

/// `URLRepository`: `file:` URLs within `path.repo`, others within
/// `repositories.url.allowed_urls`; a mismatch fails the repository's verification.
fn validate_url(ctx: &Ctx, name: &str, settings: &Settings, paths: &[String]) -> EsResult<()> {
    let url = settings.get("url").unwrap_or_default();
    if url.is_empty() {
        return Err(repository_exception(name, "failed to create repository").caused_by(EsError::illegal_argument("[url] must be set")));
    }
    let allowed: Vec<String> = ctx
        .cluster
        .config
        .node_setting("repositories.url.allowed_urls")
        .map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
        .unwrap_or_default();
    let ok = match url.strip_prefix("file:") {
        Some(path) => resolve_location(paths, path.trim_start_matches("//")).is_some(),
        None => allowed.iter().any(|a| glob_match(a, url)),
    };
    if ok {
        return Ok(());
    }
    Err(EsError::new(500, "repository_verification_exception", format!("[{name}] path  is not accessible on master node")).caused_by(repository_exception(
        name,
        format!("file url [{url}] doesn't match any of the locations specified by path.repo or repositories.url.allowed_urls"),
    )))
}

fn repo_value(st: &ClusterState, name: &str, r: &Repository) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), r.ty.clone().into());
    if let Some(d) = st.metadata.repository_data.get(&r.location_key()) {
        m.insert("uuid".into(), d.uuid.clone().into());
    }
    m.insert("settings".into(), r.settings.to_json(false));
    let _ = name;
    Value::Obj(m)
}

/// The default repository (`repositories.default_repository`), if set.
fn default_repository(md: &Metadata) -> Option<&str> {
    md.cluster_setting("repositories.default_repository").filter(|s| !s.is_empty())
}

/// Validates a new value of `repositories.default_repository` (from the cluster settings API).
pub fn validate_default_repository(md: &Metadata, value: &str) -> EsResult<()> {
    if value.is_empty() {
        return Ok(());
    }
    validate_repository_name(value)?;
    let Some(r) = md.repositories.get(value) else {
        return Err(EsError::illegal_argument(format!(
            "Repository [{value}] is not registered. Cannot set as default repository. Please register the repository prior to setting as default using PUT /_snapshot/{value}"
        )));
    };
    if r.read_only() && r.ty != "url" {
        return Err(EsError::illegal_argument(format!(
            "Repository [{value}] is marked as read-only. Cannot set a read-only repository as the default repository."
        )));
    }
    Ok(())
}

/// `PUT/POST _snapshot/{repository}`.
pub async fn put_repository(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let name = ctx.path_param("repository").unwrap_or_default().to_string();
    let registered_name = name.clone();
    // Registered again, maybe elsewhere: what was kept of its Elasticsearch data goes.
    elastic::forget(ctx.cluster, &name);
    let verify = ctx.bool_param("verify", true)?;
    let body = ctx.body_map()?.unwrap_or_default();
    let ty = body.get("type").map(Value::to_es_string);
    let settings = match body.get("settings") {
        None | Some(Value::Null) => Settings::default(),
        Some(v @ Value::Obj(_)) => Settings::from_json(v)?,
        Some(_) => return Err(EsError::new(400, "settings_exception", "Malformed settings section, should include an inner object")),
    };
    let Some(ty) = ty else { return Err(EsError::action_request_validation(&["type is missing".into()])) };
    validate_repository_name(&name)?;
    if let Some(r) = managed(&ctx.state().metadata, &name) {
        // Registering it again as it is changes nothing.
        if r.ty == ty && r.settings == settings {
            return Reply::acknowledged();
        }
        return Err(managed_error(&name));
    }
    let mut settings = settings;
    validate_repository(ctx, &name, &ty, &settings)?;
    let maker = refs::check(ctx, &name, &ty, &settings).await?;
    let secrets = cloud::take_secrets(ctx.cluster, &ty, &mut settings)?;
    let mut repo = Repository { ty, settings, secrets, refs_by: maker };
    // A branch registers its parent's bucket read-only unless told otherwise.
    if repo.settings.get("readonly").is_none() && crate::branch::inherited_location(ctx.cluster, &ctx.state(), &repo) {
        repo.settings.set("readonly", "true");
    }
    // A location where someone else keeps a repository under roll's prefix isn't registered.
    if repo.in_bucket() && verify {
        s3::refuse_foreign(ctx.cluster, &name, &repo, false).await?;
    }
    // A bucket is checked once registered (a write, a read and a delete); a repository that
    // fails stays registered, as on Elasticsearch, and the error is the answer.
    let registered = (repo.in_bucket() && verify).then(|| (name.clone(), repo.clone()));
    ctx.cluster
        .update(move |st| {
            let default = default_repository(&st.metadata).map(str::to_string);
            if let Some(existing) = st.metadata.repositories.get(&name) {
                // A change that points it elsewhere can't happen under mounted indices.
                if existing.ty != repo.ty || existing.location_key() != repo.location_key() {
                    ensure_no_mounted_indices(st, &name)?;
                }
                if repo.read_only() && !existing.read_only() && default.as_deref() == Some(name.as_str()) {
                    return Err(EsError::illegal_argument(format!(
                        "Repository [{name}] is the default repository. Cannot mark the default repository as read-only. Please change the default repository setting before marking this repository as read-only."
                    )));
                }
            } else if repo.read_only() && default.as_deref() == Some(name.as_str()) {
                return Err(EsError::illegal_argument(format!(
                    "Repository [{name}] is the default repository. Cannot create the default repository as read-only. Please change the default repository setting before creating this repository as read-only."
                )));
            }
            st.metadata.repositories.insert(name, Arc::new(repo));
            Ok(())
        })
        .await?;
    // Without `verify`, nothing is read or written at registration, as on Elasticsearch.
    if !verify {
        return Reply::acknowledged();
    }
    // A repository Elasticsearch wrote is read only: its snapshots list from its own data, and
    // no test object goes into it. Reading the bucket is the verification's first step, so a
    // bucket it can't read (a refused token, a client it can't make) fails as the verification
    // does.
    match elastic_repository(ctx, &registered_name).await {
        Ok(true) => return Reply::acknowledged(),
        Ok(false) => {}
        Err(e) => {
            return Err(match &registered {
                Some((n, r)) if e.kind != "repository_verification_exception" => s3::unreachable(n, &s3::prefix(r), e),
                _ => e,
            });
        }
    }
    // The snapshots already in the bucket show from now on.
    if let Some((name, repo)) = registered {
        s3::verify(ctx.cluster, &name, &repo).await?;
        s3::refresh(ctx.cluster, &name, &repo).await?;
    }
    Reply::acknowledged()
}

/// Whether repository `name` holds a repository Elasticsearch wrote ([`elastic`]), reading its
/// data into the cluster's copy first.
async fn elastic_repository(ctx: &Ctx<'_>, name: &str) -> EsResult<bool> {
    let Some(r) = ctx.state().metadata.repositories.get(name).cloned() else { return Ok(false) };
    Ok(elastic::sync(ctx.cluster, name, &r).await?.is_some())
}

/// What writing to a repository Elasticsearch wrote answers.
fn elastic_read_only(name: &str, what: &str) -> EsError {
    repository_exception(name, format!("cannot {what} in a readonly repository: Elasticsearch wrote this repository, and roll never writes where Elasticsearch keeps its snapshots"))
}

/// Repository `name` when it is roll's default repository.
fn managed<'a>(md: &'a Metadata, name: &str) -> Option<&'a Arc<Repository>> {
    md.repositories.get(name).filter(|r| r.roll_managed())
}

fn managed_error(name: &str) -> EsError {
    EsError::illegal_argument(format!("[{name}] is the cluster's default repository, managed by roll: it can't be changed or unregistered"))
}

/// Registers roll's default repository as `name` (the cluster's configured default; `None`:
/// none), replacing a default registered under another name. Like the stack templates it is
/// put back on open and on every state change rather than stored once, so every cluster has it
/// without a write and a branch keeps seeing its parent's snapshots there (the location is the
/// same in every cluster).
pub fn install_default_repository(md: &mut Metadata, name: Option<&str>) {
    let Some(name) = name.filter(|n| !n.is_empty()) else { return };
    if md.repositories.get(name).is_some_and(|r| r.roll_managed()) && md.repositories.values().filter(|r| r.roll_managed()).count() == 1 {
        return;
    }
    md.repositories.retain(|_, r| !r.roll_managed());
    md.repositories.insert(name.to_string(), Arc::new(Repository::roll_default()));
}

/// Repository names matching the `{repository}` expressions (`_all`, `*`, wildcards,
/// exclusions); explicit names must exist.
fn match_repositories(md: &Metadata, exprs: &[String]) -> EsResult<Vec<String>> {
    if exprs.is_empty() || exprs.iter().any(|e| e == "_all") {
        return Ok(md.repositories.keys().cloned().collect());
    }
    let mut out: Vec<String> = Vec::new();
    for e in exprs {
        if let Some(ex) = e.strip_prefix('-')
            && !out.is_empty()
        {
            out.retain(|n| !glob_match(ex, n));
            continue;
        }
        if e.contains('*') {
            out.extend(md.repositories.keys().filter(|n| glob_match(e, n) && !out.contains(n)).cloned().collect::<Vec<_>>());
        } else if md.repositories.contains_key(e) {
            if !out.contains(e) {
                out.push(e.clone());
            }
        } else {
            return Err(repository_missing(e));
        }
    }
    Ok(out)
}

/// `GET _snapshot[/{repository}]`.
pub fn get_repository(ctx: &Ctx) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let st = ctx.state();
    let exprs = ctx.list_param("repository").unwrap_or_default();
    let names = match_repositories(&st.metadata, &exprs)?;
    let mut out = Map::new();
    for n in names {
        out.insert(n.clone(), repo_value(&st, &n, &st.metadata.repositories[&n]));
    }
    Reply::ok(Value::Obj(out))
}

/// `DELETE _snapshot/{repository}`.
pub async fn delete_repository(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let exprs = ctx.list_param("repository").unwrap_or_default();
    ctx.cluster
        .update(move |st| {
            let mut names = match_repositories(&st.metadata, &exprs)?;
            // Named, roll's default repository can't go; wildcards pass over it.
            if let Some(n) = exprs.iter().find(|e| managed(&st.metadata, e).is_some()) {
                return Err(managed_error(n));
            }
            names.retain(|n| managed(&st.metadata, n).is_none());
            if names.is_empty() && !exprs.is_empty() && exprs.iter().all(|e| !e.contains('*') && e != "_all") {
                return Err(repository_missing(&exprs[0]));
            }
            if let Some(d) = default_repository(&st.metadata)
                && names.iter().any(|n| n == d)
            {
                return Err(EsError::illegal_argument(
                    "cannot delete the default repository. Please change the default repository cluster setting repositories.default_repository before deleting this repository.",
                ));
            }
            for n in &names {
                ensure_no_mounted_indices(st, n)?;
            }
            for n in names {
                st.metadata.repositories.remove(&n);
            }
            Ok(())
        })
        .await?;
    refs::forget_unregistered(ctx.cluster, &ctx.state());
    // What is kept of the data of Elasticsearch repositories no longer registered.
    let st = ctx.state();
    ctx.cluster.snapshot_data.elastic_data.lock().retain(|_, c| st.metadata.repositories.contains_key(c.repo()));
    Reply::acknowledged()
}

/// `RepositoriesService.ensureNoSearchableSnapshotsIndicesInUse`: a repository that mounted
/// indices read from can't be unregistered or moved.
fn ensure_no_mounted_indices(st: &ClusterState, repo: &str) -> EsResult<()> {
    let using: Vec<&Arc<IndexMeta>> = st
        .metadata
        .indices
        .values()
        .filter(|i| i.settings.get("index.store.type") == Some("snapshot") && i.settings.get("index.store.snapshot.repository_name") == Some(repo))
        .collect();
    if using.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = using.iter().take(5).map(|i| format!("[{}/{}]", i.name, i.uuid)).collect();
    let more = if using.len() > shown.len() { ",..." } else { "" };
    Err(EsError::new(
        409,
        "repository_conflict_exception",
        format!("[{repo}] trying to modify or unregister repository that is currently used (found {} searchable snapshots indices that use the repository: {}{more})", using.len(), shown.join(",")),
    ))
}

/// `POST _snapshot/{repository}/_verify`: every (the one) node can access it (a bucket: a
/// write, a read and a delete there).
pub async fn verify_repository(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let name = ctx.path_param("repository").unwrap_or_default();
    let st = ctx.state();
    if !st.metadata.repositories.contains_key(name) {
        return Err(repository_missing(name));
    }
    if elastic_repository(ctx, name).await? {
        // Read: its data is there; nothing is written to check it.
    } else if let Some(r) = s3::bucket_repository(&st, name) {
        s3::verify(ctx.cluster, name, &r).await?;
    }
    let node = &ctx.cluster.node;
    let mut nodes = Map::new();
    nodes.insert(node.id.clone(), obj! { "name" => node.name.clone() });
    Reply::ok(obj! { "nodes" => Value::Obj(nodes) })
}

/// `POST _snapshot/{repository}/_cleanup`: nothing unreferenced is ever left behind in the
/// cluster's own storage; in a bucket, what a failed or interrupted operation left there goes.
pub async fn cleanup_repository(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let name = ctx.path_param("repository").unwrap_or_default();
    {
        let st = ctx.state();
        let Some(r) = st.metadata.repositories.get(name) else { return Err(repository_missing(name)) };
        if r.read_only() {
            return Err(repository_exception(name, "cannot run cleanup on readonly repository"));
        }
    }
    if elastic_repository(ctx, name).await? {
        return Err(elastic_read_only(name, "run cleanup"));
    }
    let r = {
        let st = ctx.state();
        let Some(r) = st.metadata.repositories.get(name) else { return Err(repository_missing(name)) };
        r.clone()
    };
    let (bytes, blobs) = match r.in_bucket() {
        true => s3::cleanup(ctx, name, &r).await?,
        false => (0, 0),
    };
    Reply::ok(obj! { "results" => obj! { "deleted_bytes" => bytes, "deleted_blobs" => blobs } })
}

/// `SnapshotsService.validate`: snapshot name rules.
fn validate_snapshot_name(repo: &str, snap: &str) -> EsResult<()> {
    let invalid = |why: &str| EsError::new(400, "invalid_snapshot_name_exception", format!("[{repo}:{snap}] Invalid snapshot name [{snap}], {why}"));
    if snap.is_empty() {
        return Err(invalid("cannot be empty"));
    }
    if snap.contains('#') {
        return Err(invalid("must not contain '#'"));
    }
    if snap.starts_with('_') {
        return Err(invalid("must not start with '_'"));
    }
    if snap.to_lowercase() != snap {
        return Err(invalid("must be lowercase"));
    }
    if snap.contains(INVALID_CHARS) {
        return Err(invalid(&format!("must not contain the following characters {INVALID_CHARS_TEXT}")));
    }
    Ok(())
}

fn str_list(v: &Value) -> Vec<String> {
    match v {
        Value::Arr(a) => a.iter().map(Value::to_es_string).collect(),
        Value::Null => Vec::new(),
        other => other.to_es_string().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
    }
}

/// The global state a snapshot keeps.
fn global_state(md: &Metadata) -> Value {
    obj! {
        "index_templates" => Value::Obj(md.index_templates.iter().map(|(k, t)| (k.clone(), t.to_value())).collect()),
        "component_templates" => Value::Obj(md.component_templates.iter().map(|(k, t)| (k.clone(), t.to_value())).collect()),
        "templates" => Value::Obj(md.templates.iter().map(|(k, t)| (k.clone(), t.to_value(true))).collect()),
        "pipelines" => Value::Obj(md.pipelines.iter().map(|(k, p)| (k.clone(), p.clone())).collect()),
        "scripts" => Value::Obj(md.scripts.iter().map(|(k, s)| (k.clone(), s.to_value())).collect()),
        "persistent" => md.persistent.to_flat_json(),
    }
}

fn date(ms: i64) -> String {
    crate::time::DateFormatter::new("strict_date_optional_time").map(|f| f.format_millis(ms)).unwrap_or_default()
}

/// `SnapshotInfo.toXContentExternal`.
fn snapshot_info(ctx: &Ctx, repo: Option<&str>, s: &Snapshot, verbose: bool, index_names: bool, index_details: bool) -> Value {
    // OpenSearch's `SnapshotInfo` has no repository or feature states, and tells whether the
    // snapshot is a remote store shallow copy.
    let os = crate::opensearch::active();
    let mut m = Map::new();
    m.insert("snapshot".into(), s.name.clone().into());
    m.insert("uuid".into(), s.uuid.clone().into());
    if let Some(r) = repo
        && !os
    {
        m.insert("repository".into(), r.into());
    }
    if verbose && os {
        m.insert("version_id".into(), crate::version::OPENSEARCH_INDEX_VERSION_ID.parse::<i64>().unwrap_or(0).into());
        m.insert("version".into(), crate::version::OPENSEARCH_VERSION.into());
        m.insert("remote_store_index_shallow_copy".into(), false.into());
    } else if verbose {
        m.insert("version_id".into(), crate::version::INDEX_VERSION_ID.parse::<i64>().unwrap_or(0).into());
        m.insert("version".into(), crate::version::INDEX_VERSION_STRING.into());
    }
    if index_names {
        m.insert("indices".into(), Value::from(s.indices.clone()));
    }
    if index_details && verbose && !s.index_meta.is_empty() {
        let mut d = Map::new();
        for (name, meta) in &s.index_meta {
            let shards = stored_shards(meta);
            let files = s.files(name, shards);
            let size = files.iter().map(|f| f.size_in_bytes as i64).sum::<i64>();
            let mut e = Map::new();
            e.insert("shard_count".into(), shards.into());
            if ctx.human {
                e.insert("size".into(), crate::units::ByteSize(size).human().into());
            }
            e.insert("size_in_bytes".into(), size.into());
            e.insert("max_segments_per_shard".into(), files.iter().map(|f| f.segments).max().unwrap_or(0).into());
            d.insert(name.clone(), Value::Obj(e));
        }
        m.insert("index_details".into(), Value::Obj(d));
    }
    m.insert("data_streams".into(), Value::from(s.data_streams.clone()));
    if verbose {
        m.insert("include_global_state".into(), s.include_global_state.into());
        if let Some(meta) = &s.metadata {
            m.insert("metadata".into(), Value::Obj(meta.clone()));
        }
    }
    m.insert("state".into(), s.state.clone().into());
    if verbose {
        m.insert("start_time".into(), date(s.start_ms).into());
        m.insert("start_time_in_millis".into(), s.start_ms.into());
        m.insert("end_time".into(), date(s.end_ms).into());
        m.insert("end_time_in_millis".into(), s.end_ms.into());
        let dur = (s.end_ms - s.start_ms).max(0);
        if ctx.human {
            m.insert("duration".into(), crate::units::TimeValue::millis(dur).human().into());
        }
        m.insert("duration_in_millis".into(), dur.into());
        m.insert("failures".into(), Value::Arr(Vec::new()));
        // A running snapshot's shards that aren't done yet haven't failed.
        let failed = if s.state == "IN_PROGRESS" { 0 } else { s.total_shards - s.successful_shards };
        m.insert("shards".into(), obj! { "total" => s.total_shards, "failed" => failed, "successful" => s.successful_shards });
        if !os {
            m.insert("feature_states".into(), Value::Arr(s.feature_states.clone()));
        }
    }
    Value::Obj(m)
}

/// The system features a snapshot can include (`feature_states`) and their indices.
fn features(md: &Metadata) -> Vec<(&'static str, Vec<String>)> {
    let synonyms: Vec<String> = md.indices.keys().filter(|n| n.as_str() == super::synonyms::SYSTEM_INDEX).cloned().collect();
    vec![("synonyms", synonyms)]
}

/// `PUT/POST _snapshot/{repository}/{snapshot}`.
pub async fn create(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let repo = ctx.path_param("repository").unwrap_or_default().to_string();
    let snap = ctx.path_param("snapshot").unwrap_or_default().to_string();
    let wait = ctx.bool_param("wait_for_completion", false)?;
    let body = ctx.body_map()?.unwrap_or_default();
    let mut indices_expr: Vec<String> = Vec::new();
    let mut ignore_unavailable = false;
    let mut include_global_state = true;
    let mut feature_states: Option<Vec<String>> = None;
    let mut metadata: Option<Map> = None;
    let mut expand: Option<String> = None;
    for (k, v) in &body {
        match k.as_str() {
            "indices" => indices_expr = str_list(v),
            "ignore_unavailable" => ignore_unavailable = crate::units::parse_bool(&v.to_es_string())?,
            "include_global_state" => include_global_state = crate::units::parse_bool(&v.to_es_string())?,
            "feature_states" => feature_states = Some(str_list(v)),
            "metadata" => match v {
                Value::Obj(m) => metadata = Some(m.clone()),
                Value::Null => {}
                _ => return Err(EsError::illegal_argument("malformed metadata, should be an object")),
            },
            "expand_wildcards" => expand = Some(str_list(v).join(",")),
            "partial" | "allow_no_indices" | "index_settings" => {}
            other => return Err(EsError::illegal_argument(format!("Unknown parameter {other}"))),
        }
    }
    let _ = expand;
    validate_snapshot_name(&repo, &snap)?;
    if elastic_repository(ctx, &repo).await? {
        return Err(elastic_read_only(&repo, "create snapshot"));
    }
    let now = ctx.now_ms;
    let r2 = repo.clone();
    let uuid = random_uuid();
    let (snap_name, snap_uuid) = (snap.clone(), uuid.clone());
    let files: Arc<CapturedFiles> = Arc::default();
    let files_in = files.clone();
    let build = move |st: &mut ClusterState| {
            let Some(r) = st.metadata.repositories.get(&r2).cloned() else { return Err(repository_missing(&r2)) };
            if r.read_only() {
                return Err(repository_exception(&r2, "cannot create snapshot in a readonly repository"));
            }
            let key = r.location_key();
            // A copy of Elasticsearch's that arrived after the check above: roll's snapshot never
            // joins it.
            if st.metadata.repository_data.get(&key).is_some_and(|d| d.elastic) {
                return Err(elastic_read_only(&r2, "create snapshot"));
            }
            if st.metadata.repository_data.get(&key).is_some_and(|d| d.find(&snap).is_some()) {
                return Err(EsError::new(400, "snapshot_name_already_in_use_exception", format!(
                    "[{r2}:{snap}] Invalid snapshot name [{snap}], snapshot with the same name already exists"
                )));
            }
            // Indices (hidden ones too; system indices only through feature states).
            let opts = IndicesOptions { ignore_unavailable, allow_no_indices: true, expand_hidden: true, expand_closed: true, include_data_streams: true, ..IndicesOptions::STRICT_EXPAND_OPEN };
            let exprs = if indices_expr.is_empty() { vec!["_all".to_string()] } else { indices_expr.clone() };
            let mut names = resolve::resolve(st, &exprs, &opts, now)?;
            names.retain(|n| !st.metadata.indices[n].system);
            let wanted_features: Vec<&str> = match &feature_states {
                Some(f) if f.iter().any(|x| x == "none") => Vec::new(),
                Some(f) => f.iter().map(String::as_str).collect(),
                None if include_global_state => vec!["synonyms"],
                None => Vec::new(),
            };
            let mut feature_out = Vec::new();
            for (feature, idx) in features(&st.metadata) {
                if wanted_features.contains(&feature) && !idx.is_empty() {
                    names.extend(idx.iter().cloned());
                    feature_out.push(obj! { "feature_name" => feature, "indices" => Value::from(idx) });
                }
            }
            let mut data_streams: Vec<String> = Vec::new();
            for n in &names {
                if let Some(ds) = st.metadata.data_stream_of(n)
                    && !data_streams.contains(&ds.name)
                {
                    data_streams.push(ds.name.clone());
                }
            }
            names.sort();
            names.dedup();
            let shards: i64 = names.iter().map(|n| st.metadata.indices[n].number_of_shards() as i64).sum();
            let shard_files = {
                let captured = files_in.lock();
                names
                    .iter()
                    .filter_map(|n| {
                        let idx = &st.metadata.indices[n];
                        captured.get(&idx.uuid).filter(|f| f.len() == idx.number_of_shards() as usize).map(|f| (n.clone(), f.clone()))
                    })
                    .collect()
            };
            let snapshot = Snapshot {
                name: snap.clone(),
                uuid: uuid.clone(),
                indices: names.clone(),
                data_streams: data_streams.clone(),
                include_global_state,
                metadata: metadata.clone(),
                state: "SUCCESS".into(),
                start_ms: now,
                end_ms: crate::time::now_millis().max(now),
                total_shards: shards,
                successful_shards: shards,
                feature_states: feature_out,
                index_meta: names.iter().map(|n| (n.clone(), st.metadata.indices[n].to_json())).collect(),
                data_stream_meta: data_streams.iter().filter_map(|d| st.metadata.data_streams.get(d).map(|ds| (d.clone(), ds.to_stored()))).collect(),
                global: include_global_state.then(|| global_state(&st.metadata)),
                shard_files,
            };
            let mut data = st.metadata.repository_data.get(&key).map(|d| (**d).clone()).unwrap_or_else(|| RepositoryData { uuid: random_uuid(), ..Default::default() });
            data.generation = next_generation(data.generation)?;
            let snapshot = Arc::new(snapshot);
            data.snapshots.push(snapshot.clone());
            st.metadata.repository_data.insert(key, Arc::new(data));
            Ok(snapshot)
        };
    if let Some(r) = s3::bucket_repository(&ctx.state(), &repo) {
        let snapshot = s3::create(ctx, &repo, &r, &snap_uuid, &files, build).await?;
        if !wait {
            return Reply::ok(obj! { "accepted" => true });
        }
        return Reply::ok(obj! { "snapshot" => snapshot_info(ctx, Some(&repo), &snapshot, true, true, false) });
    }
    // Planned against the current state, the snapshot shows as running until it is recorded;
    // it starts once no deletion runs in the repository (planned again after one).
    let (planned, running) = loop {
        ctx.cluster.snapshot_data.no_deletion(&repo).await;
        let st = ctx.state();
        let planned = build.clone()(&mut (*st).clone())?;
        if let Some(running) = ctx.cluster.snapshot_data.start_running(&repo, &planned, &st)? {
            break (planned, running);
        }
    };
    let snapshot = match ctx.cluster.engine.snapshot_storage() {
        Some(store) => {
            let _taking = ctx.cluster.snapshot_data.taking(&snap_uuid);
            match create_durable(ctx, &*store, &snap_uuid, &repo, &snap_name, &planned, &running.entry, &files, build).await {
                Ok(snapshot) => {
                    // Copies of indices deleted while they were being captured go now; the sweep
                    // also catches what a crash left behind.
                    let kept: std::collections::HashSet<String> = recorded_indices(&snapshot).into_iter().map(|(u, _)| u).collect();
                    let stray = |c: &crate::engine::SnapshotCopy| c.snapshot == snapshot.uuid && !kept.contains(&c.index_uuid);
                    let _ = drop_unused_copies(ctx.cluster, &*store, stray, LEFTOVER_GRACE).await;
                    snapshot
                }
                Err((e, recorded_maybe)) => {
                    // Copies of a snapshot that can't have been recorded go now. When saving the
                    // state failed, it may have been saved after all: leave them to the sweep.
                    let doomed = |c: &crate::engine::SnapshotCopy| !recorded_maybe && c.snapshot == snap_uuid;
                    let _ = drop_unused_copies(ctx.cluster, &*store, doomed, LEFTOVER_GRACE).await;
                    return Err(e);
                }
            }
        }
        None => {
            let location = ctx.state().metadata.repositories.get(&repo).map(|r| r.location_key()).unwrap_or_default();
            let recorded = match capture_shards(ctx, &snap_uuid, &location, &planned.indices, Some(&running.entry), &files) {
                Ok(()) => ctx.cluster.update(build).await,
                Err(e) => Err(e),
            };
            let snapshot = match recorded {
                Ok(s) => s,
                Err(e) => {
                    ctx.cluster.snapshot_data.forget(&snap_uuid);
                    return Err(e);
                }
            };
            // Indices created since the plan: captured late (their files aren't recorded).
            let late: Vec<String> = snapshot.indices.iter().filter(|n| !planned.indices.contains(n)).cloned().collect();
            capture_shards(ctx, &snap_uuid, &location, &late, None, &files)?;
            snapshot
        }
    };
    drop(running);
    if !wait {
        return Reply::ok(obj! { "accepted" => true });
    }
    Reply::ok(obj! { "snapshot" => snapshot_info(ctx, Some(&repo), &snapshot, true, true, false) })
}

/// `SnapshotState` names (`state=` filter).
const STATES: &[&str] = &["IN_PROGRESS", "SUCCESS", "FAILED", "PARTIAL", "INCOMPATIBLE"];

/// `GET _snapshot/{repository}/{snapshot}`.
pub async fn get(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    // OpenSearch's `GetSnapshotsRequest` names one repository, taken literally (checked on
    // OpenSearch 3.9.0: `_all`, `a,b` and `*` are each `[...] missing`).
    let repos = if ctx.cluster.dialect == crate::Dialect::OpenSearch {
        let name = ctx.path_param("repository").unwrap_or_default();
        if !ctx.state().metadata.repositories.contains_key(name) {
            return Err(repository_missing(name));
        }
        vec![name.to_string()]
    } else {
        match_repositories(&ctx.state().metadata, &ctx.list_param("repository").unwrap_or_default())?
    };
    // A bucket's snapshots may come from other clusters: its data is read first. One that can't
    // be read fails the request, as on Elasticsearch 9.5.5 (whose response has no per-repository
    // failures).
    for name in &repos {
        if elastic_repository(ctx, name).await? {
            continue;
        }
        if let Some(r) = s3::bucket_repository(&ctx.state(), name) {
            s3::refresh(ctx.cluster, name, &r).await?;
        }
    }
    let st = ctx.state();
    let snaps = ctx.list_param("snapshot").unwrap_or_default();
    let verbose = ctx.bool_param("verbose", true)?;
    let ignore_unavailable = ctx.bool_param("ignore_unavailable", false)?;
    let index_names = ctx.bool_param("index_names", true)?;
    let index_details = ctx.bool_param("index_details", false)?;
    let include_repository = ctx.bool_param("include_repository", true)?;
    let states: Option<Vec<String>> = match ctx.list_param("state") {
        None => None,
        Some(list) => {
            let mut out = Vec::new();
            for s in list {
                let up = s.to_uppercase();
                if !STATES.contains(&up.as_str()) {
                    return Err(EsError::illegal_argument(format!("No enum constant org.elasticsearch.snapshots.SnapshotState.{up}")));
                }
                out.push(up);
            }
            Some(out)
        }
    };
    let sort = ctx.query("sort").unwrap_or("start_time");
    if !matches!(sort, "start_time" | "name" | "duration" | "index_count" | "shard_count" | "failed_shard_count" | "repository") {
        return Err(EsError::illegal_argument(format!("unknown snapshot sort key [{sort}]")));
    }
    let order_desc = match ctx.query("order") {
        None | Some("asc") => false,
        Some("desc") => true,
        Some(o) => return Err(EsError::illegal_argument(format!("unknown order [{o}]"))),
    };
    let size = ctx.int_param("size", -1)?;
    let offset = ctx.int_param("offset", 0)?;
    let mut found: Vec<(String, Arc<Snapshot>)> = Vec::new();
    let current = snaps.iter().any(|s| s == "_current");
    for r in &repos {
        let data = st.metadata.repository_data.get(&st.metadata.repositories[r].location_key()).cloned().unwrap_or_default();
        let all = snaps.is_empty() || snaps.iter().any(|s| s == "_all" || s == "*");
        let selected = |name: &str| {
            all || snaps.iter().any(|p| (p.contains('*') && glob_match(p, name)) || p == name)
                && !snaps.iter().any(|p| p.strip_prefix('-').is_some_and(|x| glob_match(x, name)))
        };
        for s in &data.snapshots {
            if selected(&s.name) {
                found.push((r.clone(), s.clone()));
            }
        }
        // Running snapshots: by name like the others, and every one with `_current`.
        let running = ctx.cluster.snapshot_data.running_in(r, Some(&data));
        for run in &running {
            if current || selected(&run.snapshot.name) {
                found.push((r.clone(), Arc::new(run.info())));
            }
        }
        if !all && !ignore_unavailable {
            for p in snaps.iter().filter(|p| !p.contains('*') && !p.starts_with('-') && *p != "_current") {
                if data.find(p).is_none() && !running.iter().any(|run| run.snapshot.name == *p) {
                    return Err(snapshot_missing(r, p));
                }
            }
        }
    }
    if let Some(states) = &states {
        found.retain(|(_, s)| states.contains(&s.state));
    }
    found.sort_by(|(ra, a), (rb, b)| {
        let k = match sort {
            "name" => a.name.cmp(&b.name),
            "duration" => (a.end_ms - a.start_ms).cmp(&(b.end_ms - b.start_ms)),
            "index_count" => a.indices.len().cmp(&b.indices.len()),
            "shard_count" => a.total_shards.cmp(&b.total_shards),
            "failed_shard_count" => (a.total_shards - a.successful_shards).cmp(&(b.total_shards - b.successful_shards)),
            "repository" => ra.cmp(rb),
            _ => a.start_ms.cmp(&b.start_ms),
        };
        k.then_with(|| a.name.cmp(&b.name)).then_with(|| ra.cmp(rb))
    });
    if order_desc {
        found.reverse();
    }
    let total = found.len();
    let skip = (offset.max(0) as usize).min(total);
    let take = if size < 0 { total - skip } else { (size as usize).min(total - skip) };
    let page: Vec<Value> = found[skip..skip + take]
        .iter()
        .map(|(r, s)| snapshot_info(ctx, include_repository.then_some(r.as_str()), s, verbose, index_names, index_details))
        .collect();
    // OpenSearch's `GetSnapshotsResponse` has no paging counts.
    if crate::opensearch::active() {
        return Reply::ok(obj! { "snapshots" => Value::Arr(page) });
    }
    Reply::ok(obj! { "snapshots" => Value::Arr(page), "total" => total, "remaining" => total - skip - take })
}

/// `DELETE _snapshot/{repository}/{snapshot}`.
pub async fn delete(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    ctx.bool_param("wait_for_completion", true)?;
    let repo = ctx.path_param("repository").unwrap_or_default().to_string();
    let snaps = ctx.list_param("snapshot").unwrap_or_default();
    if elastic_repository(ctx, &repo).await? {
        return Err(elastic_read_only(&repo, "delete snapshots"));
    }
    // As Elasticsearch's: a deletion waits for the snapshots running in the repository, which
    // may reuse what it would delete, and shows as running until it's done (chunks included),
    // so a snapshot starting meanwhile waits for it rather than take a removed one as its base.
    let snapshot_data = &ctx.cluster.snapshot_data;
    let _deleting = snapshot_data.begin_deletion(&repo).await;
    let deleted = {
        let bucket = s3::bucket_repository(&ctx.state(), &repo);
        let repo_name = repo.clone();
        let apply = move |st: &mut ClusterState| {
            let Some(r) = st.metadata.repositories.get(&repo).cloned() else { return Err(repository_missing(&repo)) };
            let key = r.location_key();
            if st.metadata.repository_data.get(&key).is_some_and(|d| d.elastic) {
                return Err(elastic_read_only(&repo, "delete snapshots"));
            }
            let mut data = st.metadata.repository_data.get(&key).map(|d| (**d).clone()).unwrap_or_default();
            for p in snaps.iter().filter(|p| !p.contains('*') && *p != "_all") {
                if data.find(p).is_none() {
                    return Err(snapshot_missing(&repo, p));
                }
            }
            // Nothing to delete is done before the repository is even written to.
            if !data.snapshots.iter().any(|s| snaps.iter().any(|p| p == "_all" || glob_match(p, &s.name))) {
                return Ok(Vec::new());
            }
            if r.read_only() {
                return Err(repository_exception(&repo, "repository is readonly"));
            }
            let gone: Vec<(String, String)> = data.snapshots.iter().filter(|s| snaps.iter().any(|p| p == "_all" || glob_match(p, &s.name))).map(|s| (s.name.clone(), s.uuid.clone())).collect();
            snapshot_data.check_not_restoring(&repo, &gone)?;
            let gone: Vec<String> = gone.into_iter().map(|(_, u)| u).collect();
            data.snapshots.retain(|s| !snaps.iter().any(|p| p == "_all" || glob_match(p, &s.name)));
            data.generation = next_generation(data.generation)?;
            if !data.uuid.is_empty() {
                st.metadata.repository_data.insert(key, Arc::new(data));
            }
            Ok(gone)
        };
        match &bucket {
            Some(r) => s3::delete(ctx, &repo_name, r, apply).await?,
            None => ctx.cluster.update(apply).await?,
        }
    };
    for uuid in &deleted {
        ctx.cluster.snapshot_data.forget(uuid);
    }
    if !deleted.is_empty()
        && let Some(store) = ctx.cluster.engine.snapshot_storage()
    {
        // Their copies go now (a failure leaves them to a later sweep: the snapshots are gone).
        let _ = drop_unused_copies(ctx.cluster, &*store, |c| deleted.contains(&c.snapshot), LEFTOVER_GRACE).await;
    }
    Reply::acknowledged()
}

/// `SnapshotStats`: file counts and sizes summed over shards, and a time span.
#[derive(Clone, Copy, Debug, Default)]
struct StatusStats {
    incremental: (u64, u64),
    processed: (u64, u64),
    total: (u64, u64),
    start_ms: i64,
    time_ms: i64,
}

impl StatusStats {
    /// A shard's stats. A finished shard processed everything it added.
    fn of(f: &ShardFiles) -> StatusStats {
        let incremental = (f.incremental_file_count, f.incremental_size_in_bytes);
        StatusStats { incremental, processed: incremental, total: (f.file_count, f.size_in_bytes), start_ms: f.start_ms, time_ms: f.time_ms }
    }

    /// `SnapshotStats.add`: sums the files; with `timestamps`, widens the span to cover `o`'s.
    fn add(&mut self, o: &StatusStats, timestamps: bool) {
        let sum = |a: &mut (u64, u64), b: (u64, u64)| {
            a.0 += b.0;
            a.1 += b.1;
        };
        sum(&mut self.incremental, o.incremental);
        sum(&mut self.processed, o.processed);
        sum(&mut self.total, o.total);
        if self.start_ms == 0 {
            (self.start_ms, self.time_ms) = (o.start_ms, o.time_ms);
        } else if timestamps {
            let end = (self.start_ms + self.time_ms).max(o.start_ms + o.time_ms);
            self.start_ms = self.start_ms.min(o.start_ms);
            self.time_ms = end - self.start_ms;
        }
    }

    /// `SnapshotStats.toXContent`: `processed` only while it differs from `incremental`.
    fn to_value(self) -> Value {
        let files = |(count, bytes): (u64, u64)| obj! { "file_count" => count as i64, "size_in_bytes" => bytes as i64 };
        let mut m = Map::new();
        m.insert("incremental".into(), files(self.incremental));
        if self.processed.0 != self.incremental.0 {
            m.insert("processed".into(), files(self.processed));
        }
        m.insert("total".into(), files(self.total));
        m.insert("start_time_in_millis".into(), self.start_ms.into());
        m.insert("time_in_millis".into(), self.time_ms.into());
        Value::Obj(m)
    }
}

/// One shard in `_status` (`SnapshotIndexShardStatus`): its stage, stats and, while its
/// snapshot runs, the node taking it.
struct ShardStatus {
    stage: &'static str,
    stats: StatusStats,
    on_node: bool,
}

/// `SnapshotShardsStats`: shards by stage.
fn shards_stats<'a>(shards: impl Iterator<Item = &'a ShardStatus>) -> Value {
    let mut n = [0i64; 5];
    for s in shards {
        let i = match s.stage {
            "INIT" => 0,
            "STARTED" => 1,
            "FINALIZE" => 2,
            "DONE" => 3,
            _ => 4,
        };
        n[i] += 1;
    }
    obj! { "initializing" => n[0], "started" => n[1], "finalizing" => n[2], "done" => n[3], "failed" => n[4], "total" => n.iter().sum::<i64>() }
}

/// `SnapshotStatus.toXContentChunked` over `(index, shards)`: the snapshot's stats span
/// `start_ms` for `time_ms`, each index's the span of its shards.
#[allow(clippy::too_many_arguments)]
fn snapshot_status(ctx: &Ctx, repo: &str, s: &Snapshot, state: &str, indices: &[(String, Vec<ShardStatus>)], start_ms: i64, time_ms: i64) -> Value {
    let mut total = StatusStats { start_ms, time_ms, ..StatusStats::default() };
    let mut out = Map::new();
    for (name, shards) in indices {
        let mut stats = StatusStats::default();
        let mut by_shard = Map::new();
        for (n, sh) in shards.iter().enumerate() {
            total.add(&sh.stats, start_ms == 0);
            stats.add(&sh.stats, true);
            let mut e = Map::new();
            e.insert("stage".into(), sh.stage.into());
            e.insert("stats".into(), sh.stats.to_value());
            if sh.on_node {
                e.insert("node".into(), ctx.cluster.node.id.clone().into());
            }
            by_shard.insert(n.to_string(), Value::Obj(e));
        }
        out.insert(name.clone(), obj! { "shards_stats" => shards_stats(shards.iter()), "stats" => stats.to_value(), "shards" => Value::Obj(by_shard) });
    }
    let mut v = obj! {
        "snapshot" => s.name.clone(), "repository" => repo, "uuid" => s.uuid.clone(), "state" => state,
        "include_global_state" => s.include_global_state,
        "shards_stats" => shards_stats(indices.iter().flat_map(|(_, v)| v.iter())),
        "stats" => total.to_value(),
        "indices" => Value::Obj(crate::json::java_hash_map_expected(out)),
    };
    if ctx.human {
        crate::units::humanize(&mut v);
    }
    v
}

/// A running snapshot's status (state `STARTED`, timed up to now).
fn running_status(ctx: &Ctx, r: &Running) -> Value {
    let indices: Vec<(String, Vec<ShardStatus>)> = r
        .shards
        .lock()
        .iter()
        .map(|(name, _, runs)| {
            let shards = runs
                .iter()
                .map(|run| match *run {
                    ShardRun::Queued => ShardStatus { stage: "INIT", stats: StatusStats::default(), on_node: true },
                    ShardRun::Started { start_ms } => ShardStatus { stage: "STARTED", stats: StatusStats { start_ms, ..StatusStats::default() }, on_node: true },
                    ShardRun::Done(f) => ShardStatus { stage: "DONE", stats: StatusStats::of(&f), on_node: true },
                })
                .collect();
            (name.clone(), shards)
        })
        .collect();
    let start = r.snapshot.start_ms;
    snapshot_status(ctx, &r.repo, &r.snapshot, "STARTED", &indices, start, (crate::time::now_millis() - start).max(0))
}

/// A recorded snapshot's status, from the files it recorded.
fn recorded_status(ctx: &Ctx, repo: &str, s: &Snapshot) -> Value {
    let indices: Vec<(String, Vec<ShardStatus>)> = s
        .index_meta
        .iter()
        .map(|(name, meta)| (name.clone(), s.files(name, stored_shards(meta)).iter().map(|f| ShardStatus { stage: "DONE", stats: StatusStats::of(f), on_node: false }).collect()))
        .collect();
    let state = if s.state == "FAILED" { "FAILED" } else { "SUCCESS" };
    snapshot_status(ctx, repo, s, state, &indices, s.start_ms, (s.end_ms - s.start_ms).max(0))
}

/// `GET _snapshot[/{repository}[/{snapshot}]]/_status`: without snapshot names, the running
/// snapshots (of the repository, or all); with names, those running and then the recorded
/// ones.
pub fn status(ctx: &Ctx) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let st = ctx.state();
    let data_of = |repo: &str| st.metadata.repositories.get(repo).and_then(|r| st.metadata.repository_data.get(&r.location_key()));
    let snaps = ctx.list_param("snapshot").unwrap_or_default();
    let Some(repo) = ctx.path_param("repository").filter(|r| *r != "_all") else {
        let running: Vec<Arc<Running>> = ctx.cluster.snapshot_data.running.lock().clone();
        let out = running.iter().filter(|r| !data_of(&r.repo).is_some_and(|d| d.snapshots.iter().any(|s| s.uuid == r.snapshot.uuid))).map(|r| running_status(ctx, r)).collect();
        return Reply::ok(obj! { "snapshots" => Value::Arr(out) });
    };
    let data = data_of(repo).cloned().unwrap_or_default();
    let running = ctx.cluster.snapshot_data.running_in(repo, Some(&data));
    if snaps.is_empty() {
        return Reply::ok(obj! { "snapshots" => Value::Arr(running.iter().map(|r| running_status(ctx, r)).collect()) });
    }
    let current: Vec<&Arc<Running>> = running.iter().filter(|r| snaps.contains(&r.snapshot.name)).collect();
    let mut out: Vec<Value> = current.iter().map(|r| running_status(ctx, r)).collect();
    if !st.metadata.repositories.contains_key(repo) {
        return Err(repository_missing(repo));
    }
    let ignore_unavailable = ctx.bool_param("ignore_unavailable", false)?;
    for name in &snaps {
        if current.iter().any(|r| r.snapshot.name == *name) {
            continue;
        }
        let Some(s) = data.find(name) else {
            if ignore_unavailable {
                continue;
            }
            return Err(snapshot_missing(repo, name));
        };
        out.push(recorded_status(ctx, repo, s));
    }
    Reply::ok(obj! { "snapshots" => Value::Arr(out) })
}

/// `PUT _snapshot/{repository}/{snapshot}/_clone/{target_snapshot}`.
pub async fn clone(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let repo = ctx.path_param("repository").unwrap_or_default().to_string();
    let source = ctx.path_param("snapshot").unwrap_or_default().to_string();
    let target = ctx.path_param("target_snapshot").unwrap_or_default().to_string();
    let body = ctx.body_map()?.unwrap_or_default();
    let patterns = body.get("indices").map(str_list).unwrap_or_default();
    if patterns.is_empty() {
        return Err(EsError::action_request_validation(&["indices patterns are empty".into()]));
    }
    validate_snapshot_name(&repo, &target)?;
    let now = ctx.now_ms;
    let target_uuid = random_uuid();
    if ctx.state().metadata.repositories.get(&repo).is_some_and(|r| r.read_only()) {
        return Err(repository_exception(&repo, "cannot create snapshot in a readonly repository"));
    }
    if elastic_repository(ctx, &repo).await? {
        return Err(elastic_read_only(&repo, "create snapshot"));
    }
    let bucket = s3::bucket_repository(&ctx.state(), &repo);
    let durable = ctx.cluster.engine.snapshot_storage().filter(|_| bucket.is_none());
    let _taking = durable.as_ref().map(|_| ctx.cluster.snapshot_data.taking(&target_uuid));
    let saving = std::sync::atomic::AtomicBool::new(false);
    // In a bucket the clone's shard snapshots are written before it is recorded.
    let written = match &bucket {
        Some(r) => s3::clone_shards(ctx, &repo, r, &source, &target_uuid, &patterns).await?,
        None => Vec::new(),
    };
    let repo_name = repo.clone();
    if let Some(store) = &durable {
        // The clone's contents are durable before it is recorded.
        let st = ctx.state();
        let src = st.metadata.repositories.get(&repo).and_then(|r| st.metadata.repository_data.get(&r.location_key())).and_then(|d| d.find(&source).cloned());
        if let Some(src) = src {
            let uuids: Vec<String> = src.index_meta.iter().filter(|(i, _)| patterns.iter().any(|p| glob_match(p, i))).filter_map(|(_, m)| stored_index(m).map(|(u, _)| u)).collect();
            if let Err(e) = store.clone_snapshot(&src.uuid, &target_uuid, &uuids).await {
                let _ = drop_unused_copies(ctx.cluster, &**store, |c| c.snapshot == target_uuid, LEFTOVER_GRACE).await;
                return Err(e);
            }
        }
    }
    let doomed_uuid = target_uuid.clone();
    let saving_ref = &saving;
    let snapshot_data = &ctx.cluster.snapshot_data;
    let apply = move |st: &mut ClusterState| {
            let Some(r) = st.metadata.repositories.get(&repo).cloned() else { return Err(repository_missing(&repo)) };
            let key = r.location_key();
            if st.metadata.repository_data.get(&key).is_some_and(|d| d.elastic) {
                return Err(elastic_read_only(&repo, "create snapshot"));
            }
            let mut data = st.metadata.repository_data.get(&key).map(|d| (**d).clone()).unwrap_or_default();
            let Some(src) = data.find(&source).cloned() else { return Err(snapshot_missing(&repo, &source)) };
            if data.find(&target).is_some() {
                return Err(EsError::new(400, "snapshot_name_already_in_use_exception", format!(
                    "[{repo}:{target}] Invalid snapshot name [{target}], snapshot with the same name already exists"
                )));
            }
            if !snapshot_data.running_in(&repo, None).iter().all(|r| r.snapshot.name != target) {
                return Err(EsError::new(400, "snapshot_name_already_in_use_exception", format!(
                    "[{repo}:{target}] Invalid snapshot name [{target}], snapshot with the same name is already in-progress"
                )));
            }
            let indices: Vec<String> = src.indices.iter().filter(|i| patterns.iter().any(|p| glob_match(p, i))).cloned().collect();
            let shards: i64 = indices
                .iter()
                .filter_map(|i| src.index_meta.get(i))
                .map(|m| m.get("settings").and_then(|s| s.get("index.number_of_shards")).and_then(|v| v.as_str()).and_then(|v| v.parse::<i64>().ok()).unwrap_or(1))
                .sum();
            // A clone references its source's files and adds none, all at once.
            let shard_files = indices
                .iter()
                .filter_map(|i| src.shard_files.get(i).map(|f| (i, f)))
                .map(|(i, f)| {
                    let reused = |f: &ShardFiles| ShardFiles { incremental_file_count: 0, incremental_size_in_bytes: 0, start_ms: now, time_ms: 0, ..*f };
                    (i.clone(), f.iter().map(reused).collect())
                })
                .collect();
            let cloned = Snapshot {
                name: target.clone(),
                uuid: target_uuid,
                shard_files,
                end_ms: crate::time::now_millis().max(now),
                index_meta: src.index_meta.iter().filter(|(k, _)| indices.contains(k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
                indices,
                start_ms: now,
                total_shards: shards,
                successful_shards: shards,
                ..(*src).clone()
            };
            let ids = (src.uuid.clone(), cloned.uuid.clone(), cloned.indices.clone());
            data.snapshots.push(Arc::new(cloned));
            data.generation = next_generation(data.generation)?;
            st.metadata.repository_data.insert(key, Arc::new(data));
            saving_ref.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(ids)
        };
    let cloned = match &bucket {
        Some(r) => {
            let out = s3::commit_with(ctx, &repo_name, r, apply).await;
            if out.is_err() && !s3::recorded(ctx, &repo_name, r, &doomed_uuid).await {
                s3::forget_keys(ctx, &repo_name, r, &written).await;
            }
            out
        }
        None => ctx.cluster.update(apply).await,
    };
    match cloned {
        Ok((src, dst, indices)) => {
            ctx.cluster.snapshot_data.clone_into(&src, &dst, &indices);
            if let Some(store) = &durable {
                let _ = drop_unused_copies(ctx.cluster, &**store, |_| false, LEFTOVER_GRACE).await;
            }
        }
        Err(e) => {
            if let Some(store) = &durable {
                // Copies of a clone that can't have been recorded go now. When saving the state
                // failed, it may have been saved after all: leave them to the sweep.
                let recorded_maybe = saving.load(std::sync::atomic::Ordering::Relaxed);
                let _ = drop_unused_copies(ctx.cluster, &**store, |c| !recorded_maybe && c.snapshot == doomed_uuid, LEFTOVER_GRACE).await;
            }
            return Err(e);
        }
    }
    Reply::acknowledged()
}

/// `POST _snapshot/{repository}/{snapshot}/_restore`.
pub async fn restore(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let repo = ctx.path_param("repository").unwrap_or_default().to_string();
    let snap = ctx.path_param("snapshot").unwrap_or_default().to_string();
    let wait = ctx.bool_param("wait_for_completion", false)?;
    let body = ctx.body_map()?.unwrap_or_default();
    let patterns = body.get("indices").map(str_list).unwrap_or_default();
    let ignore_unavailable = body.get("ignore_unavailable").map(|v| crate::units::parse_bool(&v.to_es_string())).transpose()?.unwrap_or(false);
    let include_global_state = body.get("include_global_state").map(|v| crate::units::parse_bool(&v.to_es_string())).transpose()?.unwrap_or(false);
    let include_aliases = body.get("include_aliases").map(|v| crate::units::parse_bool(&v.to_es_string())).transpose()?.unwrap_or(true);
    let rename_pattern = body.get("rename_pattern").map(Value::to_es_string);
    let rename_replacement = body.get("rename_replacement").map(Value::to_es_string);
    let mut index_settings = match body.get("index_settings") {
        Some(v @ Value::Obj(_)) => {
            let mut s = Settings::from_json(v)?;
            s.normalize_prefix("index.");
            s
        }
        _ => Settings::default(),
    };
    // A null pattern removes nothing on restore, as in Elasticsearch (it keeps the key as an
    // archived setting): never the unmodifiable settings below, nor any other.
    let null_globs: Vec<String> = index_settings.keys().filter(|k| k.contains('*') && index_settings.get_value(k).is_some_and(|v| *v == crate::meta::settings::SettingValue::Null)).cloned().collect();
    for k in &null_globs {
        index_settings.remove(k);
    }
    let ignore_settings: Vec<String> = body
        .get("ignore_index_settings")
        .map(str_list)
        .unwrap_or_default()
        .into_iter()
        .map(|k| if k.starts_with("index.") { k } else { format!("index.{k}") })
        .collect();
    // `RestoreService`'s unmodifiable settings, and its unremovable ones (those and the replicas).
    const UNMODIFIABLE: [&str; 5] = ["index.number_of_shards", "index.version.created", "index.uuid", "index.creation_date", "index.history.uuid"];
    if let Some(k) = index_settings.keys().find(|k| UNMODIFIABLE.contains(&k.as_str())) {
        return Err(EsError::new(500, "snapshot_restore_exception", format!("[{repo}:{snap}] cannot modify setting [{k}] on restore")));
    }
    if let Some(k) = ignore_settings.iter().find(|k| UNMODIFIABLE.contains(&k.as_str()) || *k == "index.number_of_replicas") {
        return Err(EsError::new(500, "snapshot_restore_exception", format!("[{repo}:{snap}] cannot remove setting [{k}] on restore")));
    }
    // Elasticsearch takes its own private settings here (only creation refuses them); roll's own
    // (`index.roll.*`) no request sets or takes away.
    let mut named = Settings::default();
    for k in index_settings.keys().chain(ignore_settings.iter()).filter(|k| k.starts_with("index.roll.")) {
        named.set(k.clone(), "");
    }
    crate::meta::index_settings::reject_private(ctx.state().metadata.dialect, &named)?;
    let rename = match (&rename_pattern, &rename_replacement) {
        (Some(p), r) => Some((regex::Regex::new(p).map_err(|e| EsError::illegal_argument(e.to_string()))?, r.clone().unwrap_or_default())),
        _ => None,
    };
    let partial = body.get("partial").map(|v| crate::units::parse_bool(&v.to_es_string())).transpose()?.unwrap_or(false);
    // A snapshot Elasticsearch wrote restores from its own files.
    if let Some(r) = ctx.state().metadata.repositories.get(&repo).cloned()
        && elastic::open(ctx.cluster, &repo, &r).await?.is_some()
    {
        let req = elastic_restore::Request {
            repo,
            snap,
            wait,
            patterns,
            ignore_unavailable,
            include_global_state,
            include_aliases,
            partial,
            rename,
            index_settings,
            ignore_settings,
        };
        return elastic_restore::restore(ctx, req, r).await;
    }
    let now = ctx.now_ms;
    // A bucket's snapshot may come from another cluster: its data is read first.
    let bucket = match s3::bucket_repository(&ctx.state(), &repo) {
        Some(r) => Some(s3::refresh(ctx.cluster, &repo, &r).await?),
        None => None,
    };
    // A snapshot's global state may come from a bucket someone else writes: it's checked as
    // the APIs that set it check it.
    if include_global_state {
        let st = ctx.state();
        let global = st.metadata.repositories.get(&repo).and_then(|r| st.metadata.repository_data.get(&r.location_key())).and_then(|d| d.find(&snap)).and_then(|s| s.global.clone());
        if let Some(g) = global {
            validate_global(ctx.cluster, st.dialect, &g)?;
        }
    }
    // Until the documents are copied, the snapshot can't be deleted.
    let _restoring = ctx.cluster.snapshot_data.restoring(&repo, &snap);
    let cluster = ctx.cluster;
    let plan = move |st: &mut ClusterState| {
        let Some(r) = st.metadata.repositories.get(&repo).cloned() else { return Err(repository_missing(&repo)) };
        let data = st.metadata.repository_data.get(&r.location_key()).cloned().unwrap_or_default();
        let Some(s) = data.find(&snap).cloned() else { return Err(snapshot_missing(&repo, &snap)) };
        // Which indices: patterns over the snapshot's (data streams restore their backing indices).
        let mut selected: Vec<String> = Vec::new();
        if patterns.is_empty() || patterns.iter().any(|p| p == "_all" || p == "*") {
            selected = s.indices.iter().filter(|i| s.index_meta.get(*i).and_then(|m| m.get("system")).and_then(Value::as_bool) != Some(true)).cloned().collect();
        } else {
            for p in &patterns {
                if let Some(ex) = p.strip_prefix('-') {
                    selected.retain(|i| !glob_match(ex, i));
                    continue;
                }
                let ds_backing: Vec<String> = s
                    .data_stream_meta
                    .get(p)
                    .and_then(|d| d.get("indices"))
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(Value::to_es_string).collect())
                    .unwrap_or_default();
                let hits: Vec<String> = s.indices.iter().filter(|i| glob_match(p, i) || ds_backing.contains(i)).cloned().collect();
                if hits.is_empty() && !p.contains('*') && !ignore_unavailable {
                    return Err(EsError::new(500, "snapshot_restore_exception", format!(
                        "[{repo}:{snap}/{}] index [{p}] not found",
                        s.uuid
                    )));
                }
                for h in hits {
                    if !selected.contains(&h) {
                        selected.push(h);
                    }
                }
            }
        }
        let mut restored = Vec::new();
        // (restored index, its name and uuid in the snapshot): whose documents it gets back.
        let mut copies: Vec<(String, String, String)> = Vec::new();
        let mut total_shards = 0i64;
        for name in &selected {
            let Some(stored) = s.index_meta.get(name) else { continue };
            let target = match &rename {
                Some((re, rep)) => re.replace_all(name, rep.as_str()).into_owned(),
                None => name.clone(),
            };
            crate::meta::names::validate_index_name(&target)?;
            let mut idx = IndexMeta::from_json_in(&target, stored, st.dialect)?;
            // A bucket's snapshot is whatever its keys' holders wrote: roll's own private settings
            // (a Workbench store's marker, a suggestions index's source) come back only from the
            // cluster's own repository or a node's file system, never from a bucket.
            if !(r.roll_managed() || r.ty == "fs") {
                let roll: Vec<String> = idx.settings.keys().filter(|k| k.starts_with("index.roll.") && crate::meta::index_settings::is_private(st.dialect, k)).cloned().collect();
                for k in roll {
                    idx.settings.remove(&k);
                }
            }
            if let Some(existing) = st.metadata.indices.get(&target) {
                if !existing.is_closed() {
                    return Err(EsError::new(500, "snapshot_restore_exception", format!(
                        "[{repo}:{snap}/{}] cannot restore index [{target}] because an open index with same name already exists in the cluster. Either close or delete the existing index or restore the index under a different name by providing a rename pattern and replacement name",
                        s.uuid
                    )));
                }
                if existing.number_of_shards() != idx.number_of_shards() {
                    return Err(EsError::new(500, "snapshot_restore_exception", format!(
                        "[{repo}:{snap}/{}] cannot restore index [{target}] with [{}] shards from a snapshot of index [{name}] with [{}] shards",
                        s.uuid,
                        existing.number_of_shards(),
                        idx.number_of_shards()
                    )));
                }
            }
            // A Workbench store is one only restored as itself, under its own name (a snapshot's
            // settings may come from a bucket anyone with its keys can edit): renamed, it's a
            // plain index. Restored as itself, no pipeline runs on it, whatever the snapshot
            // says, and no setting of a request's goes on it.
            if idx.settings.get(crate::opensearch::srw::STORE).is_some() {
                if target != *name || !crate::opensearch::srw::is_store_name(&target) {
                    idx.settings.remove(crate::opensearch::srw::STORE);
                } else {
                    idx.settings.set("index.default_pipeline", "_none");
                    idx.settings.set("index.final_pipeline", "_none");
                    if st.dialect == crate::cluster::Dialect::OpenSearch {
                        idx.settings.set("index.search.default_pipeline", "_none");
                    }
                }
            }
            if idx.settings.get(crate::opensearch::srw::STORE).is_some() && (index_settings.keys().next().is_some() || !ignore_settings.is_empty()) {
                return Err(EsError::illegal_argument(format!("[{target}] is a Search Relevance Workbench store: it restores with the settings it was snapshotted with, so [index_settings] and [ignore_index_settings] can't name it")));
            }
            let source_uuid = std::mem::take(&mut idx.uuid);
            let uuid = random_uuid();
            idx.name = target.clone();
            idx.uuid = uuid.clone();
            idx.state = IndexState::Open;
            idx.settings.set("index.uuid", uuid);
            idx.settings.remove("index.verified_before_close");
            for k in &ignore_settings {
                idx.settings.remove(k);
            }
            idx.settings.merge(&index_settings);
            if !include_aliases {
                idx.aliases.clear();
            }
            for a in idx.aliases.keys() {
                crate::meta::names::validate_alias_name(a)?;
            }
            idx.version += 1;
            let mut rs = Map::new();
            rs.insert("repository".into(), repo.clone().into());
            rs.insert("snapshot".into(), snap.clone().into());
            rs.insert("version".into(), crate::version::ES_VERSION.into());
            rs.insert("index".into(), name.clone().into());
            rs.insert("restoreUUID".into(), random_uuid().into());
            idx.recovery_source = Some(Arc::new(rs));
            total_shards += idx.number_of_shards() as i64;
            crate::meta::shard_limit::check_putting(st, &target, &idx.settings)?;
            st.metadata.indices.insert(target.clone(), Arc::new(idx));
            copies.push((target.clone(), name.clone(), source_uuid));
            restored.push(target);
        }
        // Data streams whose backing indices all came back (under their own names).
        for (ds_name, stored) in &s.data_stream_meta {
            crate::meta::data_streams::validate_name(ds_name)?;
            if rename.is_none()
                && let Ok(ds) = crate::meta::data_streams::DataStream::from_stored(ds_name, stored)
                && !ds.indices.is_empty()
                && ds.indices.iter().all(|i| restored.contains(i))
            {
                st.metadata.data_streams.insert(ds_name.clone(), Arc::new(ds));
            }
        }
        if include_global_state && let Some(g) = &s.global {
            restore_global(&mut st.metadata, g)?;
        }
        st.check_unique_names()?;
        // An index from a snapshot older than the cluster's seed of fields the keyword
        // exception may have typed comes back without its marks: seeded here, once.
        for (index_uuid, field) in crate::xpack::security::invariant::seed_restored(cluster, st, &copies.iter().map(|(now, was, _)| (now.clone(), was.clone())).collect::<Vec<_>>(), s.start_ms) {
            tracing::info!(cluster = %cluster.name, index_uuid = %index_uuid, field = %field, "a document restriction that names this field of a restored index reads nothing until the field's mapping is put again: a writer under a restriction may have given it its type");
        }
        Ok((restored, total_shards, (s.uuid.clone(), copies)))
    };
    let _ = now;
    // Durable shard contents are read before any index is created: a snapshot whose contents
    // are missing fails without leaving empty indices behind.
    let durable = ctx.cluster.engine.snapshot_storage().filter(|_| bucket.is_none());
    let mut loaded = std::collections::HashMap::new();
    let mut from_bucket = std::collections::HashMap::new();
    if let Some(b) = &bucket {
        let (_, _, (snapshot_uuid, copies)) = plan.clone()(&mut (*ctx.state()).clone())?;
        from_bucket = s3::read_restore(ctx, b, &snapshot_uuid, &copies).await?;
    }
    if let Some(store) = &durable {
        let (_, _, (snapshot_uuid, copies)) = plan.clone()(&mut (*ctx.state()).clone())?;
        for (_, source, source_uuid) in &copies {
            if ctx.cluster.snapshot_data.get(&snapshot_uuid, source).is_some() || loaded.contains_key(source_uuid) {
                continue;
            }
            let Some(shards) = shards_in_snapshot(ctx, &snapshot_uuid, source) else { continue };
            loaded.insert(source_uuid.clone(), store.load(&snapshot_uuid, source_uuid, shards).await?);
        }
    }
    let (restored, shards, copies) = ctx.cluster.update(plan).await?;
    // The shard contents (when this process took the snapshot).
    let (snapshot_uuid, copies) = copies;
    let st = ctx.state();
    for (target, source, source_uuid) in &copies {
        let Some(idx) = st.metadata.indices.get(target) else { continue };
        if let Some(b) = &bucket {
            if let Some(shards) = from_bucket.get(source_uuid) {
                s3::restore_index(ctx, b, idx, source_uuid, shards).await?;
            }
        } else if let Some(data) = ctx.cluster.snapshot_data.get(&snapshot_uuid, source) {
            crate::write::copy_docs(ctx.cluster, &data, idx)?;
        } else if let Some(store) = &durable {
            let shards = match loaded.remove(source_uuid) {
                Some(shards) => shards,
                None => store.load(&snapshot_uuid, source_uuid, idx.number_of_shards()).await?,
            };
            let searchers = ctx.cluster.engine.snapshot_searchers(ctx.cluster, &st, idx, shards)?;
            crate::write::copy_docs(ctx.cluster, &searchers, idx)?;
        }
    }
    if !wait {
        return Reply::ok(obj! { "accepted" => true });
    }
    let snap = ctx.path_param("snapshot").unwrap_or_default().to_string();
    Reply::ok(obj! {
        "snapshot" => obj! {
            "snapshot" => snap,
            "indices" => Value::from(restored),
            "shards" => obj! { "total" => shards, "failed" => 0, "successful" => shards },
        }
    })
}

/// The shard count snapshot `uuid` stored for index `name`.
fn shards_in_snapshot(ctx: &Ctx, uuid: &str, name: &str) -> Option<u32> {
    let st = ctx.state();
    st.metadata.repository_data.values().flat_map(|d| d.snapshots.iter()).find(|s| s.uuid == uuid).and_then(|s| s.index_meta.get(name)).map(|m| stored_shards(m) as u32)
}

/// Checks a snapshot's global state as `PUT _cluster/settings` and the template, pipeline and
/// stored script APIs check what they're given. Templates are checked among the snapshot's
/// own, as they stood together where the snapshot was taken.
fn validate_global(cluster: &crate::Cluster, dialect: crate::Dialect, g: &Value) -> EsResult<()> {
    use crate::meta::templates::{self, ComponentTemplate, ComposableTemplate, LegacyTemplate};
    let entries = |key: &str| g.get(key).and_then(Value::as_object).into_iter().flat_map(|m| m.iter());
    let mut md = Metadata { dialect, ..Metadata::default() };
    for (k, v) in entries("component_templates") {
        md.component_templates.insert(k.clone(), Arc::new(ComponentTemplate::from_stored(v)?));
    }
    for (k, v) in entries("index_templates") {
        md.index_templates.insert(k.clone(), Arc::new(ComposableTemplate::from_stored(v)?));
    }
    for (k, v) in entries("templates") {
        md.templates.insert(k.clone(), Arc::new(LegacyTemplate::from_stored(v)?));
    }
    for (k, t) in &md.component_templates {
        templates::validate_component(&md, k, t, false)?;
    }
    for (k, t) in &md.index_templates {
        templates::validate_composable(&md, k, t, false)?;
    }
    for (k, t) in &md.templates {
        templates::validate_legacy(&md, k, t, false)?;
    }
    for (id, v) in entries("pipelines") {
        let mut body = v.as_object().cloned().ok_or_else(|| EsError::new(400, "parse_exception", format!("pipeline [{id}] isn't an object")))?;
        // Kept by the cluster, never given.
        body.shift_remove("created_date_millis");
        body.shift_remove("modified_date_millis");
        crate::api::ingest::validate_pipeline(id, &body)?;
        crate::xpack::enrich::validate_pipeline_refs(cluster, &body)?;
        crate::ingest::pipeline::compile(cluster, id, &Value::Obj(body))?;
    }
    for (id, v) in entries("scripts") {
        let lang = v.get("lang").and_then(Value::as_str).unwrap_or("painless");
        if !crate::api::scripts::LANGS.contains(&lang) {
            return Err(EsError::illegal_argument(format!("unable to put stored script with unsupported lang [{lang}]")));
        }
        if !v.get("source").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
            return Err(EsError::illegal_argument(format!("stored script [{id}]: source cannot be empty")));
        }
        if let Some(o) = v.get("options") {
            let Some(o) = o.as_object() else { return Err(EsError::illegal_argument(format!("stored script [{id}]: illegal compiler options"))) };
            if lang != "mustache" && o.keys().any(|k| k != "content_type") {
                return Err(EsError::illegal_argument(format!("illegal compiler options [{}] specified", crate::json::java_map_string(o))));
            }
        }
    }
    if let Some(p) = g.get("persistent") {
        crate::meta::cluster_settings::validate_update_in(dialect, "persistent", &Settings::from_json(p)?)?;
    }
    Ok(())
}

/// Restores the global state of a snapshot over the cluster's.
fn restore_global(md: &mut Metadata, g: &Value) -> EsResult<()> {
    use crate::meta::templates::{ComponentTemplate, ComposableTemplate, LegacyTemplate};
    if let Some(Value::Obj(m)) = g.get("component_templates") {
        for (k, v) in m {
            md.component_templates.insert(k.clone(), Arc::new(ComponentTemplate::from_stored(v)?));
        }
    }
    if let Some(Value::Obj(m)) = g.get("index_templates") {
        for (k, v) in m {
            md.index_templates.insert(k.clone(), Arc::new(ComposableTemplate::from_stored(v)?));
        }
    }
    if let Some(Value::Obj(m)) = g.get("templates") {
        for (k, v) in m {
            md.templates.insert(k.clone(), Arc::new(LegacyTemplate::from_stored(v)?));
        }
    }
    if let Some(Value::Obj(m)) = g.get("pipelines") {
        for (k, v) in m {
            md.pipelines.insert(k.clone(), v.clone());
        }
    }
    if let Some(Value::Obj(m)) = g.get("scripts") {
        for (k, v) in m {
            md.scripts.insert(
                k.clone(),
                crate::meta::StoredScript {
                    lang: v.get("lang").map(Value::to_es_string).unwrap_or_else(|| "painless".into()),
                    source: v.get("source").cloned().unwrap_or(Value::Null),
                    options: v.get("options").and_then(Value::as_object).cloned(),
                },
            );
        }
    }
    if let Some(p) = g.get("persistent") {
        md.persistent.merge(&Settings::from_json(p)?);
    }
    Ok(())
}

/// Rows of `_cat/repositories`: (name, type), sorted by name.
pub fn repository_rows(st: &ClusterState) -> Vec<(String, String)> {
    st.metadata.repositories.iter().map(|(k, r)| (k.clone(), r.ty.clone())).collect()
}

/// Snapshots of the `_cat/snapshots` repositories, oldest first.
pub fn snapshot_rows(st: &ClusterState, running: &SnapshotData, repos: &[String]) -> EsResult<Vec<(String, Arc<Snapshot>)>> {
    let names = match_repositories(&st.metadata, repos)?;
    let mut out = Vec::new();
    for r in names {
        let data = st.metadata.repository_data.get(&st.metadata.repositories[&r].location_key());
        if let Some(d) = data {
            out.extend(d.snapshots.iter().map(|s| (r.clone(), s.clone())));
        }
        out.extend(running.running_in(&r, data.map(|d| &**d)).iter().map(|run| (r.clone(), Arc::new(run.info()))));
    }
    out.sort_by(|(ra, a), (rb, b)| a.start_ms.cmp(&b.start_ms).then_with(|| a.name.cmp(&b.name)).then_with(|| ra.cmp(rb)));
    Ok(out)
}

/// `_cluster/stats` `snapshots.repositories`: the snapshots running in each repository, their
/// shards by `SnapshotsInProgress.ShardState` (a shard being or waiting to be captured is
/// `INIT`, a captured one `SUCCESS`) and when the oldest started (now when none runs).
pub fn stats_repositories(st: &ClusterState, data: &SnapshotData, now_ms: i64) -> Value {
    let mut out = Map::new();
    for (name, r) in &st.metadata.repositories {
        let running = data.running_in(name, st.metadata.repository_data.get(&r.location_key()).map(|d| &**d));
        let (mut init, mut done) = (0i64, 0i64);
        for run in &running {
            for (_, _, shards) in run.shards.lock().iter() {
                for s in shards {
                    match s {
                        ShardRun::Done(_) => done += 1,
                        _ => init += 1,
                    }
                }
            }
        }
        let states: Map = ["INIT", "SUCCESS", "FAILED", "ABORTED", "MISSING", "WAITING", "QUEUED", "PAUSED_FOR_NODE_REMOVAL"]
            .iter()
            .map(|s| {
                let n = match *s {
                    "INIT" => init,
                    "SUCCESS" => done,
                    _ => 0,
                };
                (s.to_string(), Value::from(n))
            })
            .collect();
        let oldest = running.iter().map(|r| r.snapshot.start_ms).min().unwrap_or(now_ms);
        out.insert(
            name.clone(),
            obj! {
                "type" => r.ty.clone(),
                "current_counts" => obj! {
                    "snapshots" => running.len() as i64, "clones" => 0, "finalizations" => 0, "deletions" => 0, "snapshot_deletions" => 0, "active_deletions" => 0,
                    "shards" => obj! { "total" => init + done, "complete" => done, "incomplete" => init, "states" => Value::Obj(states) },
                },
                "oldest_start_time" => date(oldest),
                "oldest_start_time_millis" => oldest,
            },
        );
    }
    Value::Obj(out)
}

/// `_cluster/stats` `snapshots.current_counts` (`ClusterSnapshotStats`): running snapshots and
/// their shards not captured yet.
pub fn current_counts(st: &ClusterState, data: &SnapshotData) -> Value {
    let running: Vec<Arc<Running>> = data.running.lock().clone();
    let recorded = |r: &Running| {
        st.metadata.repositories.get(&r.repo).and_then(|repo| st.metadata.repository_data.get(&repo.location_key())).is_some_and(|d| d.snapshots.iter().any(|s| s.uuid == r.snapshot.uuid))
    };
    let running: Vec<&Arc<Running>> = running.iter().filter(|r| !recorded(r)).collect();
    let incomplete: usize = running.iter().map(|r| r.shards.lock().iter().flat_map(|(_, _, v)| v.iter()).filter(|s| !matches!(s, ShardRun::Done(_))).count()).sum();
    obj! { "snapshots" => running.len(), "shard_snapshots" => incomplete, "snapshot_deletions" => 0, "concurrent_operations" => running.len(), "cleanups" => 0 }
}

/// `_cluster/stats` `repositories`: counts by type.
pub fn repository_usage(st: &ClusterState) -> Value {
    let mut by_type: std::collections::BTreeMap<&str, (i64, i64)> = Default::default();
    for r in st.metadata.repositories.values() {
        let e = by_type.entry(r.ty.as_str()).or_default();
        if r.read_only() {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
    }
    let mut out = Map::new();
    for (ty, (ro, rw)) in by_type {
        let mut m = Map::new();
        m.insert("count".into(), (ro + rw).into());
        if ro > 0 {
            m.insert("read_only".into(), ro.into());
        }
        if rw > 0 {
            m.insert("read_write".into(), rw.into());
        }
        out.insert(ty.to_string(), Value::Obj(m));
    }
    Value::Obj(out)
}

/// Repository metadata for the cluster state (`metadata.repositories`).
pub fn state_repositories(st: &ClusterState) -> Value {
    let mut out = Map::new();
    for (name, r) in &st.metadata.repositories {
        let data = st.metadata.repository_data.get(&r.location_key());
        let mut m = Map::new();
        m.insert("type".into(), r.ty.clone().into());
        m.insert("uuid".into(), data.map(|d| d.uuid.clone()).unwrap_or_else(|| "_na_".into()).into());
        m.insert("settings".into(), r.settings.to_json(false));
        let generation = data.map(|d| d.generation).unwrap_or(-1);
        m.insert("generation".into(), generation.into());
        m.insert("pending_generation".into(), generation.into());
        out.insert(name.clone(), Value::Obj(m));
    }
    Value::Obj(out)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn repository_paths() {
        let paths = vec!["/repo".to_string()];
        assert_eq!(resolve_location(&paths, "loc").as_deref(), Some("/repo/loc"));
        assert_eq!(resolve_location(&paths, "/repo/x/../y").as_deref(), Some("/repo/y"));
        assert_eq!(resolve_location(&paths, "/other"), None);
        assert_eq!(resolve_location(&paths, "../escape"), None);
        assert_eq!(resolve_location(&[], "loc"), None);
    }

    #[test]
    fn names() {
        assert!(validate_repository_name("ok").is_ok());
        assert_eq!(validate_repository_name("a#b").unwrap_err().reason(), "[a#b] must not contain '#'");
        assert!(validate_repository_name("a b").is_err());
        assert!(validate_snapshot_name("r", "Upper").is_err());
        assert!(validate_snapshot_name("r", "_x").is_err());
        assert!(validate_snapshot_name("r", "fine-1").is_ok());
    }

    /// `SnapshotsService` refuses to delete a snapshot a restore is reading
    /// (`ConcurrentSnapshotExecutionException`, 503, naming the first snapshot asked for and the
    /// `RestoreInProgress` entries).
    #[test]
    fn a_snapshot_being_restored_cannot_be_deleted() {
        let data = SnapshotData::default();
        let deleting = vec![("a".to_string(), "ua".to_string()), ("b".to_string(), "ub".to_string())];
        assert!(data.check_not_restoring("r", &deleting).is_ok());
        let guard = data.restoring("r", "b");
        assert!(data.check_not_restoring("other", &deleting).is_ok());
        let e = data.check_not_restoring("r", &deleting).unwrap_err();
        assert_eq!((e.status, &*e.kind), (503, "concurrent_snapshot_execution_exception"));
        let id = data.restoring.lock()[0].0.clone();
        assert_eq!(e.reason(), format!("[default:r:a/ua] cannot delete snapshot during a restore in progress in [RestoreInProgress[{{{id}}}{{default:r:b/ub}}]]"));
        drop(guard);
        assert!(data.check_not_restoring("r", &deleting).is_ok());
        // Taking a snapshot is tracked the same way, for the leftover sweep.
        let t = data.taking("u1");
        assert!(data.taking.lock().contains("u1"));
        drop(t);
        assert!(data.taking.lock().is_empty());
    }
}

/// `POST _snapshot/{repository}/_verify_integrity` (`RepositoryVerifyIntegrityTask`): checks
/// that every shard of every index each snapshot of the repository records still has its
/// contents. The `log` lists each verified snapshot, each missing shard as an anomaly, and
/// each index with how many of its snapshots are restorable. With durable snapshots that is
/// the shard's copy in object storage; in-memory snapshots keep their contents with the
/// cluster, so they always verify.
pub async fn verify_integrity(ctx: &Ctx<'_>) -> EsResult<Reply> {
    ctx.validate_timeouts()?;
    let name = ctx.path_param("repository").unwrap_or_default().to_string();
    for p in ["meta_thread_pool_concurrency", "blob_thread_pool_concurrency", "snapshot_verification_concurrency", "index_verification_concurrency", "index_snapshot_verification_concurrency", "max_failed_shard_snapshots"] {
        let v = ctx.int_param(p, 1)?;
        if v < 0 {
            return Err(EsError::illegal_argument(format!("argument [{p}] must be at least [0]")));
        }
    }
    let _ = ctx.bool_param("verify_blob_contents", false)?;
    if !ctx.state().metadata.repositories.contains_key(&name) {
        return Err(repository_missing(&name));
    }
    if elastic_repository(ctx, &name).await? {
        return Err(EsError::illegal_argument(format!("[{name}] holds a repository Elasticsearch wrote: check its integrity on Elasticsearch")));
    }
    let now = crate::time::now_millis();
    let bucket = s3::bucket_repository(&ctx.state(), &name);
    let copies: Option<std::collections::HashSet<(String, String, u32)>> = match (&bucket, ctx.cluster.engine.snapshot_storage()) {
        (Some(r), _) => Some(s3::present_shards(ctx, &name, r).await?),
        (None, Some(store)) => Some(store.copies().await?.into_iter().map(|c| (c.snapshot, c.index_uuid, c.shard)).collect()),
        (None, None) => None,
    };
    let data = {
        let st = ctx.state();
        let Some(r) = st.metadata.repositories.get(&name) else { return Err(repository_missing(&name)) };
        st.metadata.repository_data.get(&r.location_key()).cloned().unwrap_or_default()
    };
    let mut log = Vec::new();
    let (mut snaps_ok, mut index_snaps, mut index_snaps_ok, mut blobs) = (0i64, 0i64, 0i64, 0i64);
    // Index uuid → (name, snapshots, restorable snapshots).
    let mut indices: std::collections::BTreeMap<String, (String, i64, i64)> = std::collections::BTreeMap::new();
    for s in &data.snapshots {
        let mut snap_ok = true;
        for (index, meta) in &s.index_meta {
            let Some((uuid, shards)) = stored_index(meta) else { continue };
            index_snaps += 1;
            let mut ok = true;
            for shard in 0..shards {
                if copies.as_ref().is_some_and(|c| !c.contains(&(s.uuid.clone(), uuid.clone(), shard))) {
                    ok = false;
                    log.push(obj! {
                        "timestamp_in_millis" => now,
                        "anomaly" => "failed to load shard snapshot",
                        "snapshot" => obj! { "snapshot" => s.name.clone(), "uuid" => s.uuid.clone() },
                        "index" => obj! { "name" => index.clone(), "uuid" => uuid.clone() },
                        "shard_id" => shard,
                    });
                }
            }
            if ok {
                index_snaps_ok += 1;
                blobs += s.files(index, shards as usize).iter().map(|f| f.file_count as i64).sum::<i64>();
            }
            snap_ok &= ok;
            let e = indices.entry(uuid).or_insert_with(|| (index.clone(), 0, 0));
            e.1 += 1;
            e.2 += i64::from(ok);
        }
        snaps_ok += i64::from(snap_ok);
        log.push(obj! { "timestamp_in_millis" => now, "snapshot" => snapshot_info(ctx, Some(&name), s, true, true, false) });
    }
    for (uuid, (index, total, restorable)) in &indices {
        log.push(obj! {
            "timestamp_in_millis" => now,
            "index" => obj! { "name" => index.clone(), "uuid" => uuid.clone() },
            "snapshot_restorability" => obj! { "total_snapshot_count" => *total, "restorable_snapshot_count" => *restorable },
        });
    }
    let status = obj! {
        "repository" => obj! { "name" => name.clone(), "uuid" => data.uuid.clone(), "generation" => data.generation },
        "snapshots" => obj! { "verified" => snaps_ok, "total" => data.snapshots.len() },
        "indices" => obj! { "verified" => indices.values().filter(|(_, t, r)| t == r).count(), "total" => indices.len() },
        "index_snapshots" => obj! { "verified" => index_snaps_ok, "total" => index_snaps },
        "blobs" => obj! { "verified" => blobs },
    };
    let anomalies = log.iter().filter(|e| e.get("anomaly").is_some()).count();
    Reply::ok(obj! {
        "log" => Value::Arr(log),
        "results" => obj! {
            "status" => status,
            "final_repository_generation" => data.generation,
            "total_anomalies" => anomalies,
            "result" => if anomalies == 0 { "pass" } else { "fail" },
        },
    })
}
