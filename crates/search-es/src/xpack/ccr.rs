//! Cross-cluster replication, Elasticsearch's follower indices: `PUT /<index>/_ccr/follow`,
//! `POST /<index>/_ccr/pause_follow`, `GET /<index>/_ccr/info` and `POST /<index>/_ccr/unfollow`
//! (docs/search/cross-cluster-replication.md; slice 1a: a follower in the same object store).
//! Answers and errors are Elasticsearch 9.5.5's as observed on a pair of nodes; nothing here was
//! taken from its source.
//!
//! A follower index is an ordinary index with a **follow record** ([`FollowRecord`], kept in the
//! cluster state under [`FOLLOWS`] by the index's uuid): who it follows (the leader cluster's id,
//! the leader index's uuid, the link's alias, the leader's history id), its parameters and its
//! status. The record is what makes the index read-only, not a block a tenant could clear: only
//! unfollow removes it. The index's data is the storage's ([`FollowStorage`], search-server): its
//! shards name the leader's segments and replay its WAL tail, and nothing is copied.
//!
//! **Authorization** happens on the leader, in its own security state: the follow call goes to
//! the leader's owner as a link request ([`AUTHORIZE_HEADER`] on `GET _cluster/state`, which a
//! `cross_cluster` key with `replication` access may call), which checks that the key replicates
//! the index and records a **grant** ([`FollowGrants`]). The follower reads objects with the
//! node's own bucket credentials, so the grant is what a revoked key takes away: every state
//! change of the leader re-evaluates its grants before the change is saved ([`drop_dead_grants`]),
//! and so does every load ([`reevaluate_grants`]); the follower checks its grant before it
//! reads ([`crate::remote::links::Links::follow_check`]).
//!
//! The tuning parameters (`max_read_request_operation_count` and the like) are validated and
//! echoed by `_ccr/info` with Elasticsearch's defaults. They change nothing: roll reads objects,
//! not batches of operations from a primary.

use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::meta::resolve::{IndicesOptions, resolve};
use crate::meta::{ClusterState, IndexMeta, names};
use crate::obj;
use crate::remote::links::{self, Links};
use crate::rest::{Ctx, EsRequest, Reply};
use crate::units::{ByteSize, TimeValue};
use crate::xcontent::filter::glob_match;
use crate::xpack::store;
use async_trait::async_trait;
use bytes::Bytes;
use std::sync::Arc;

/// The x-pack family of follow records: one per follower index, by the index's uuid.
pub const FOLLOWS: &str = "ccr.follow";

/// The marker setting a follower index shows while it follows or is paused.
pub const FOLLOWING_SETTING: &str = "index.xpack.ccr.following_index";

/// On a link's `GET _cluster/state`: the follower asks the leader to authorize a follow
/// (`{"follower": <its id>, "index": <leader index>}`). Honoured only on a link's own request.
pub const AUTHORIZE_HEADER: &str = "x-roll-ccr-authorize";

/// What following a leader index takes on the leader: granted by the index privilege
/// `cross_cluster_replication` (and by `all`), which the link's cross-cluster key carries for
/// the names of its `replication` access and the follower cluster's user must carry for the
/// leader index in its `remote_indices`. roll's own action name: no Elasticsearch action.
pub const FOLLOW_ACTION: &str = "indices:internal/roll/ccr/follow_leader";

/// The most of [`AUTHORIZE_HEADER`] a leader reads.
const MAX_AUTHORIZE: usize = 4 << 10;

/// The parser name Elasticsearch's unknown-field error carries.
const PUT_FOLLOW: &str = "indices:admin/xpack/ccr/put_follow";

/// The tuning fields, with the defaults `_ccr/info` shows, in the order it shows them.
const PARAMETERS: &[(&str, Kind, &str)] = &[
    ("max_read_request_operation_count", Kind::Count, "5120"),
    ("max_write_request_operation_count", Kind::Count, "5120"),
    ("max_outstanding_read_requests", Kind::Count, "12"),
    ("max_outstanding_write_requests", Kind::Count, "9"),
    ("max_read_request_size", Kind::Bytes, "32mb"),
    ("max_write_request_size", Kind::Bytes, "9223372036854775807b"),
    ("max_write_buffer_count", Kind::Count, "2147483647"),
    ("max_write_buffer_size", Kind::Bytes, "512mb"),
    ("max_retry_delay", Kind::Time, "500ms"),
    ("read_poll_timeout", Kind::Time, "1m"),
];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Count,
    Bytes,
    Time,
}

/// `max_retry_delay`'s ceiling (observed: `[max_retry_delay] must be less than [5m] but was [10m]`).
const MAX_RETRY_DELAY_MS: i64 = 300_000;

/// A follower index's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowStatus {
    Following,
    /// Paused (`_ccr/pause_follow`, or roll paused it: its grant is gone, a branch inherited it).
    Paused,
    /// Its leader cluster or index is gone. It keeps what it applied, readable and read-only.
    Failed,
}

impl FollowStatus {
    fn as_str(self) -> &'static str {
        match self {
            FollowStatus::Following => "following",
            FollowStatus::Paused => "paused",
            FollowStatus::Failed => "failed",
        }
    }
}

/// A follower index's follow record.
#[derive(Clone, Debug, PartialEq)]
pub struct FollowRecord {
    /// The link's alias (`remote_cluster`).
    pub remote_cluster: String,
    /// The leader index's name when the follow was made (what `_ccr/info` shows).
    pub leader_index: String,
    /// The leader cluster's identity: its catalog id (its name where roll gave it none). Objects
    /// are keyed by name and a deleted cluster's name is freed, so the name is resolved from this
    /// at every check, never kept.
    pub leader_cluster: String,
    pub leader_index_uuid: String,
    /// The leader's history id the follower is on.
    pub leader_history: Option<String>,
    pub status: FollowStatus,
    /// Why roll paused or failed it.
    pub reason: Option<String>,
    /// The tuning fields as given.
    pub parameters: Map,
    /// The version of the leader index's mapping the follower's mapping was last copied from.
    pub leader_mapping_version: u64,
    /// The leader index's settings version the follower's replicated settings were last
    /// copied from ([`replicated_setting`]).
    pub leader_settings_version: u64,
    /// The leader index's aliases version the follower's aliases were last copied from (0: none
    /// copied yet: a new follower takes them at its first look).
    pub leader_aliases_version: u64,
}

impl FollowRecord {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("remote_cluster".into(), self.remote_cluster.clone().into());
        m.insert("leader_index".into(), self.leader_index.clone().into());
        m.insert("leader_cluster".into(), self.leader_cluster.clone().into());
        m.insert("leader_index_uuid".into(), self.leader_index_uuid.clone().into());
        if let Some(h) = &self.leader_history {
            m.insert("leader_history".into(), h.clone().into());
        }
        m.insert("status".into(), self.status.as_str().into());
        if let Some(r) = &self.reason {
            m.insert("reason".into(), r.clone().into());
        }
        m.insert("parameters".into(), Value::Obj(self.parameters.clone()));
        m.insert("leader_mapping_version".into(), self.leader_mapping_version.into());
        m.insert("leader_settings_version".into(), self.leader_settings_version.into());
        m.insert("leader_aliases_version".into(), self.leader_aliases_version.into());
        Value::Obj(m)
    }

    pub fn from_value(v: &Value) -> Option<FollowRecord> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(FollowRecord {
            remote_cluster: s("remote_cluster")?,
            leader_index: s("leader_index")?,
            leader_cluster: s("leader_cluster")?,
            leader_index_uuid: s("leader_index_uuid")?,
            leader_history: s("leader_history"),
            status: match v.get("status").and_then(Value::as_str)? {
                "following" => FollowStatus::Following,
                "paused" => FollowStatus::Paused,
                // Anything else is read as stopped for good: never as following.
                _ => FollowStatus::Failed,
            },
            reason: s("reason"),
            parameters: v.get("parameters").and_then(Value::as_object).cloned().unwrap_or_default(),
            leader_mapping_version: v.get("leader_mapping_version").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
            leader_settings_version: v.get("leader_settings_version").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
            leader_aliases_version: v.get("leader_aliases_version").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
        })
    }
}

/// The follow record of the index with this uuid.
pub fn record(st: &ClusterState, index_uuid: &str) -> Option<FollowRecord> {
    st.metadata.xpack.get(FOLLOWS, index_uuid).and_then(FollowRecord::from_value)
}

/// Whether `idx` is a follower index (following, paused or failed): read-only.
pub fn is_follower(st: &ClusterState, idx: &IndexMeta) -> bool {
    st.metadata.xpack.len(FOLLOWS) > 0 && st.metadata.xpack.get(FOLLOWS, &idx.uuid).is_some()
}

/// Every follower index of the state with its record.
pub fn followers(st: &ClusterState) -> Vec<(Arc<IndexMeta>, FollowRecord)> {
    if st.metadata.xpack.len(FOLLOWS) == 0 {
        return Vec::new();
    }
    st.metadata.indices.values().filter_map(|i| record(st, &i.uuid).map(|r| (i.clone(), r))).collect()
}

/// Rewrites the follow record of `index_uuid` (nothing when it has none).
pub fn set_record(st: &mut ClusterState, index_uuid: &str, f: impl FnOnce(&mut FollowRecord)) -> EsResult<()> {
    let Some(mut r) = record(st, index_uuid) else { return Ok(()) };
    f(&mut r);
    store::put(st, FOLLOWS, index_uuid, r.to_value(), crate::time::now_millis()).map(|_| ())
}

/// Records of indices that are gone go with them (a deleted follower index).
pub fn drop_orphans(st: &mut ClusterState) {
    if st.metadata.xpack.len(FOLLOWS) == 0 {
        return;
    }
    let live: std::collections::HashSet<&str> = st.metadata.indices.values().map(|i| i.uuid.as_str()).collect();
    let gone: Vec<String> = st.metadata.xpack.iter(FOLLOWS).map(|(k, _)| k.clone()).filter(|k| !live.contains(k.as_str())).collect();
    for k in gone {
        store::remove(st, FOLLOWS, &k);
    }
}

// ------------------------------------------------------------------ read-only

/// Elasticsearch's refusal of a client's operation on a follower index.
pub fn read_only() -> EsError {
    EsError::new(403, "status_exception", "a following engine does not accept operations without an assigned sequence number")
}

/// A write to a follower index (index, create, update, bulk items), refused before the document
/// is parsed. Deletes and by-query requests are refused per document at the shard's write
/// entry (`crate::engine::ShardEngine::check_write`), where every path passes.
pub fn refuse_write(st: &ClusterState, idx: &IndexMeta) -> EsResult<()> {
    if is_follower(st, idx) {
        return Err(read_only());
    }
    Ok(())
}

/// `PUT _mapping` naming follower indices.
pub fn refuse_mapping<'a>(st: &ClusterState, indices: impl Iterator<Item = &'a IndexMeta>) -> EsResult<()> {
    let names: Vec<&str> = indices.filter(|i| is_follower(st, i)).map(|i| i.name.as_str()).collect();
    if names.is_empty() {
        return Ok(());
    }
    Err(EsError::new(
        403,
        "status_exception",
        format!("can't put mapping to the following indices [{}]; the mapping of the following indices are self-replicated from its leader indices", names.join(", ")),
    ))
}

/// An alias action on follower indices.
pub fn refuse_aliases<'a>(st: &ClusterState, indices: impl Iterator<Item = &'a IndexMeta>) -> EsResult<()> {
    let names: Vec<&str> = indices.filter(|i| is_follower(st, i)).map(|i| i.name.as_str()).collect();
    if names.is_empty() {
        return Ok(());
    }
    Err(EsError::new(
        403,
        "status_exception",
        format!("can't modify aliases on indices [{}]; aliases of following indices are self-replicated from their leader indices", names.join(", ")),
    ))
}

// ------------------------------------------------------------------ storage and grants

/// A leader cluster's state as a follower may trust it now.
pub struct LeaderState {
    /// The state document (`ClusterState::to_json`).
    pub json: Bytes,
    pub history: Option<String>,
}

/// What the storage does for follower indices (search-server over search-store). Without one
/// (shards in memory) a cluster can neither follow nor be followed.
#[async_trait]
pub trait FollowStorage: Send + Sync {
    /// The leader's side: this cluster gets followers. It gives itself a history id when it has
    /// none, says what its tenure adopted, and freezes the WAL ranges its shards replayed, so a
    /// follower can trust what it reads without waiting for the next flush. Returns the history
    /// id (`None`: the storage has no ownership epochs and needs none).
    async fn make_followable(&self, cluster: &Cluster) -> EsResult<Option<String>>;

    /// Cluster `leader`'s stored state as a follower of its index `index_uuid` may trust it.
    async fn leader_state(&self, leader: &str, index_uuid: &str) -> EsResult<LeaderState>;

    /// Brings the cluster's follower indices (or the one named) to what their records say, once,
    /// now: a following one reads its leader (its first commit points when it has none, a rebase
    /// when the leader's moved, then the tail); a paused, failed or closed one flushes what it
    /// applied into segments of its own and lets go of the leader's WAL. Returns once that is
    /// durable.
    async fn settle(&self, cluster: &Cluster, index_uuid: Option<&str>) -> EsResult<()>;

    /// The leader's side: fails when this node no longer owns the cluster (another node claimed
    /// it), asked of the storage now, not of what this node remembers.
    async fn still_owner(&self, cluster: &Cluster) -> EsResult<()>;

    /// The leader's side: its grants changed (one was recorded). Its next write to a newly
    /// followed index already tells the followers.
    fn grants_changed(&self, _cluster: &Cluster) {}

    /// What holds follower index `index_uuid`, if anything: an operation of its leader's it read
    /// and can't apply ([`follow_info`] shows the follower paused, with the reason).
    fn stuck(&self, index_uuid: &str) -> Option<String>;

    /// Finishes the stop of a follower index that is held ([`FollowStorage::stuck`]) by dropping
    /// every operation of its leader's it can't apply, for this call only. Only an unfollow
    /// that chose to asks it (`drop_held_operations`).
    async fn drop_held(&self, cluster: &Cluster, index_uuid: &str) -> EsResult<()>;

    /// What [`FollowStorage::drop_held`] dropped since this was last asked (a call that failed
    /// partway included: what it dropped stays dropped).
    fn take_dropped(&self, index_uuid: &str) -> Dropping;

    /// Follower index `index_uuid` follows again (a follow or a resume): its stats start at 0,
    /// as a new Elasticsearch follow task's do.
    fn restarted(&self, _index_uuid: &str) {}

    /// What `_ccr/stats` shows of each shard of follower index `index_uuid` (`shards` of them),
    /// since it last began following.
    fn shard_stats(&self, cluster: &Cluster, index_uuid: &str, shards: u32) -> Vec<FollowShardStats>;

    /// The most follower indices the cluster may have (each one costs object-store requests
    /// for as long as it follows).
    fn max_followers(&self) -> usize;

    /// Whether no shard of the follower index names any of its leader's WAL any more: what
    /// unfollow needs before it removes the record (whoever would finish a stop goes with it).
    async fn released(&self, cluster: &Cluster, index_uuid: &str, shards: u32) -> EsResult<bool>;
}

/// What `_ccr/stats` shows of one follower shard ([`FollowStorage::shard_stats`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FollowShardStats {
    /// The highest `seq_no` the follower knows its leader has: its commit point's checkpoint,
    /// or the last operation read past it.
    pub leader_checkpoint: i64,
    /// What the follower has applied: its processed checkpoint and highest `seq_no`.
    pub follower_checkpoint: i64,
    pub follower_max_seq_no: i64,
    pub total_read_time_millis: u64,
    pub successful_read_requests: u64,
    pub failed_read_requests: u64,
    pub operations_read: u64,
    pub bytes_read: u64,
    pub total_write_time_millis: u64,
    pub successful_write_requests: u64,
    pub operations_written: u64,
    /// The read that last failed and is tried again: from which `seq_no`, how many times in a
    /// row, and the error's type and reason.
    pub read_exception: Option<(i64, u64, String, String)>,
    pub time_since_last_read_millis: u64,
}

/// An operation of a leader's an unfollow dropped ([`FollowStorage::drop_held`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    pub shard: u32,
    pub seq_no: i64,
    /// The document's id (`None`: a no-op).
    pub id: Option<String>,
    /// Why the follower couldn't apply it.
    pub reason: String,
}

/// What unfollows dropped: every one counted, the first [`DROPPED_NAMED`] named (memory stays
/// bounded however far the follower lagged).
#[derive(Clone, Debug, Default)]
pub struct Dropping {
    pub count: u64,
    pub named: Vec<Dropped>,
}

impl Dropping {
    /// Counts one; names it while fewer than [`DROPPED_NAMED`] are (`reason` is made only then).
    pub fn add(&mut self, shard: u32, seq_no: i64, id: Option<&str>, reason: impl FnOnce() -> String) {
        self.count += 1;
        if self.named.len() < DROPPED_NAMED {
            self.named.push(Dropped { shard, seq_no, id: id.map(str::to_string), reason: reason() });
        }
    }
}

const STUCK: &str = "roll_follower_held";

/// What a request a held follower can't do answers: 409, with what holds it (as `_ccr/info`
/// shows it).
pub fn stuck_error(why: &str) -> EsError {
    EsError::new(409, "illegal_state_exception", why.to_string()).with_hidden(STUCK, Value::Bool(true))
}

/// Whether `e` is [`stuck_error`]'s.
pub fn is_stuck(e: &EsError) -> bool {
    e.hidden(STUCK).is_some()
}

/// The most dropped operations an unfollow's answer names (it counts them all).
pub const DROPPED_NAMED: usize = 100;

/// A leader's yes to one follower: follower cluster `follower` may read the leader index
/// `index_uuid`, for as long as key `key_id` replicates it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub follower: String,
    pub index_uuid: String,
    pub key_id: String,
    /// The key's expiry (Unix ms), which passes while the leader sleeps: the follower checks it.
    pub expires_ms: Option<i64>,
}

/// Where a leader's grants are kept (roll search's control plane: the catalog).
#[async_trait]
pub trait FollowGrants: Send + Sync {
    /// Records `grant` of leader `leader` ([`links::local_ref`]).
    async fn grant(&self, leader: &str, grant: Grant) -> EsResult<()>;
    /// Reads `leader`'s grants from where they are kept (a load).
    async fn load(&self, leader: &str) -> EsResult<()>;
    /// `leader`'s grants as this node knows them (after [`FollowGrants::load`], kept current by
    /// `grant` and `revoke`): its owner is where grants are made and revoked.
    fn held(&self, leader: &str) -> Vec<Grant>;
    /// Deletes grants. A failure fails the caller's change: revocation fails closed.
    async fn revoke(&self, leader: &str, grants: &[Grant]) -> EsResult<()>;
    /// Tells follower cluster `follower` (a grant's) that leader `leader` shipped operations of
    /// its index `index_uuid` to object storage: its owner's follower indices of it look now.
    /// Best effort: a message lost is a look that comes with the fallback poll.
    async fn notify(&self, _follower: &str, _leader: &str, _index_uuid: &str) {}
}

impl std::fmt::Debug for dyn FollowGrants {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FollowGrants")
    }
}

/// Whether cross-cluster key `key_id` replicates index `index` in state `st` at `now_ms`: it
/// exists, isn't invalidated or expired, and its `replication` access names the index. (A key
/// with `replication` can't carry document or field level security: Elasticsearch refuses to
/// create one, and so does roll.)
pub fn key_replicates(st: &ClusterState, key_id: &str, index: &str, now_ms: i64) -> bool {
    let Some(k) = st.metadata.xpack.get(crate::xpack::security::api_keys::KEYS, key_id) else { return false };
    if k.get("invalidated").and_then(Value::as_bool) == Some(true) || k.get("expiration").and_then(Value::as_i64).is_some_and(|e| e <= now_ms) {
        return false;
    }
    let Some(Value::Obj(descriptors)) = k.get("role_descriptors") else { return false };
    descriptors.values().any(|d| {
        let Some(Value::Arr(entries)) = d.get("indices") else { return false };
        entries.iter().any(|e| {
            let has = |k: &str, want: &str| matches!(e.get(k), Some(Value::Arr(a)) if a.iter().any(|v| v.as_str() == Some(want)));
            let dls = e.get("query").is_some() || e.get("field_security").is_some();
            let names = match e.get("names") {
                Some(Value::Arr(a)) => a.iter().filter_map(Value::as_str).any(|p| glob_match(p, index)),
                Some(Value::Str(p)) => glob_match(p, index),
                _ => false,
            };
            has("privileges", "cross_cluster_replication") && names && !dls
        })
    })
}

/// A leader index nobody may follow: hidden, system or dot-prefixed (the link's ceiling).
fn unfollowable(idx: &IndexMeta) -> bool {
    idx.is_hidden() || idx.system || idx.name.starts_with('.')
}

/// Whether `grant` still holds in state `st`: its index is followable and its key still
/// replicates it. A grant whose index was deleted stands while its key does: nothing more is
/// written to a deleted index, and what its follower has left to read is what the key replicated
/// while the index existed. The follower then finishes its leader's last range and fails
/// (`index_not_found_exception`) instead of being cut off short of acknowledged operations.
pub fn grant_holds(st: &ClusterState, grant: &Grant, now_ms: i64) -> bool {
    match st.metadata.indices.values().find(|i| i.uuid == grant.index_uuid) {
        Some(idx) => !unfollowable(idx) && key_replicates(st, &grant.key_id, &idx.name, now_ms),
        None => st.metadata.xpack.get(crate::xpack::security::api_keys::KEYS, &grant.key_id).is_some_and(|k| {
            k.get("invalidated").and_then(Value::as_bool) != Some(true) && k.get("expiration").and_then(Value::as_i64).is_none_or(|e| e > now_ms)
        }),
    }
}

/// Before a state change of a leader is saved: the grants it ends are deleted first, so a
/// change that revokes a follower is never acknowledged with the grant still standing. Every
/// change is checked, whatever made it (the security API, a restore, a reset's merged state):
/// there is no list of paths to forget one from.
pub async fn drop_dead_grants(cluster: &Cluster, next: &ClusterState) -> EsResult<()> {
    let Some(grants) = cluster.config.follow_grants.as_ref() else { return Ok(()) };
    let leader = links::local_ref(cluster);
    let held = grants.held(leader);
    if held.is_empty() {
        return Ok(());
    }
    let now = crate::time::now_millis();
    let dead: Vec<Grant> = held.into_iter().filter(|g| !grant_holds(next, g, now)).collect();
    if dead.is_empty() {
        return Ok(());
    }
    grants.revoke(leader, &dead).await
}

/// At a leader's load: its grants are read and every one is evaluated again against the state
/// it loaded (a load reads the security state anyway). That closes whatever changed without this
/// node seeing it: a reset, a restore, a switch of flavor, revocations queued while it slept.
pub async fn reevaluate_grants(cluster: &Cluster) -> EsResult<()> {
    let Some(grants) = cluster.config.follow_grants.as_ref() else { return Ok(()) };
    grants.load(links::local_ref(cluster)).await?;
    drop_dead_grants(cluster, &cluster.state()).await
}

// ------------------------------------------------------------------ the leader's side

/// A link's `GET _cluster/state` with [`AUTHORIZE_HEADER`]: authorize a follow of one of this
/// cluster's indices by the calling cross-cluster key, make the cluster followable, and record
/// the grant. `None`: not such a request.
pub async fn authorize_leader(ctx: &Ctx<'_>) -> Option<EsResult<Reply>> {
    let raw = ctx.request.header(AUTHORIZE_HEADER)?;
    if !links::is_link_call(ctx) {
        return None;
    }
    Some(authorize(ctx, raw).await)
}

async fn authorize(ctx: &Ctx<'_>, raw: &str) -> EsResult<Reply> {
    if raw.len() > MAX_AUTHORIZE {
        return Err(EsError::illegal_argument("the follow request is too large"));
    }
    let asked = crate::json::parse(raw.as_bytes()).ok().flatten().unwrap_or(Value::Null);
    let Some(follower) = asked.get("follower").and_then(Value::as_str) else {
        return Err(EsError::illegal_argument("a follow request names its follower and the leader index"));
    };
    let st = ctx.state();
    if asked.get("refresh").and_then(Value::as_bool) == Some(true) {
        return refresh(ctx, follower, asked.get("index_uuid").and_then(Value::as_str).unwrap_or_default()).await;
    }
    if asked.get("release").and_then(Value::as_bool) == Some(true) {
        return release(ctx, follower, asked.get("index_uuid").and_then(Value::as_str).unwrap_or_default()).await;
    }
    let Some(name) = asked.get("index").and_then(Value::as_str) else {
        return Err(EsError::illegal_argument("a follow request names its follower and the leader index"));
    };
    // Who asks, first: the link's key, limited by the follower cluster's user (its
    // `remote_indices` for this cluster, sent with the request). Both must carry replication
    // of the name, and the answer for a name they don't is the same whether or not an index
    // has it. Replication of the whole index: a follower is every document and every field,
    // so an entry under document or field level security authorizes no follow (a search
    // through the link honours those limits; a copy can't).
    let p = crate::xpack::security::principal(ctx);
    let key_id = match &p.kind {
        crate::xpack::security::AuthKind::ApiKey(a) if a.cross_cluster => a.id.clone(),
        _ => return Err(EsError::security(403, format!("following [{name}] needs a cross-cluster API key with [replication] access to it"))),
    };
    let unauthorized = || {
        EsError::security(
            403,
            format!("action [indices:admin/xpack/ccr/put_follow] towards remote cluster is unauthorized for API key id [{key_id}] of {}: it has no [cross_cluster_replication] privilege on index [{name}]", who(p)),
        )
    };
    let may = |st: &ClusterState| key_replicates(st, &key_id, name, ctx.now_ms) && crate::xpack::security::effective(&crate::xpack::security::file_roles(ctx.cluster), st, p).allows_whole_index(FOLLOW_ACTION, name);
    if !may(&st) {
        return Err(unauthorized());
    }
    let Some(idx) = st.metadata.indices.get(name) else {
        // Observed: an alias is refused by name, anything else missing is a 404.
        if st.metadata.indices.values().any(|i| i.aliases.contains_key(name)) {
            return Err(EsError::illegal_argument(format!("cannot follow [{name}], because it is a ALIAS")));
        }
        return Err(EsError::index_not_found_bare(name));
    };
    // Hidden, system and dot-prefixed indices answer as missing: the link's ceiling.
    if unfollowable(idx) {
        return Err(EsError::index_not_found_bare(name));
    }
    if idx.is_closed() {
        return Err(EsError::closed_index(&idx.name, &idx.uuid));
    }
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    let history = storage.make_followable(ctx.cluster).await?;
    let grants = ctx.cluster.config.follow_grants.as_ref().ok_or_else(no_storage)?;
    {
        // The grant is recorded while no change of this cluster's state can run, checked
        // against the state as it is then: a change that revokes the key (or narrows it, or
        // removes the index) either came before, and the follow is refused, or comes after,
        // and deletes the grant before it is saved (`drop_dead_grants`).
        let _unchanged = ctx.cluster.hold_changes().await;
        let now = ctx.cluster.state();
        if !may(&now) {
            return Err(unauthorized());
        }
        if !now.metadata.indices.get(name).is_some_and(|i| i.uuid == idx.uuid && !i.is_closed() && !unfollowable(i)) {
            return Err(EsError::index_not_found_bare(name));
        }
        let expires_ms = now.metadata.xpack.get(crate::xpack::security::api_keys::KEYS, &key_id).and_then(|k| k.get("expiration")).and_then(Value::as_i64);
        let grant = Grant { follower: follower.to_string(), index_uuid: idx.uuid.clone(), key_id: key_id.clone(), expires_ms };
        let leader = links::local_ref(ctx.cluster);
        grants.grant(leader, grant.clone()).await?;
        // Written, then this node asks whether it still owns the cluster. A new owner claims
        // the cluster before it reads the grants: if this node is still the owner now, whoever
        // comes next reads this grant and revokes it when its key goes. If it isn't, the new
        // owner may have read the grants without it and would never revoke it: it is given
        // back (with any grant of the same follower and index: that follower asks again).
        if let Err(e) = storage.still_owner(ctx.cluster).await {
            grants.revoke(leader, &[grant]).await?;
            return Err(e);
        }
        storage.grants_changed(ctx.cluster);
    }
    Reply::ok(obj! {
        "cluster" => ctx.cluster.name.clone(),
        "cluster_id" => links::local_ref(ctx.cluster),
        "index" => idx.name.clone(),
        "index_uuid" => idx.uuid.clone(),
        "history" => history.map(Value::from).unwrap_or(Value::Null),
    })
}

/// How an error names the follower cluster's user a link request was sent for.
fn who(p: &crate::xpack::security::Principal) -> String {
    match &p.kind {
        crate::xpack::security::AuthKind::ApiKey(a) => a.remote.as_ref().map_or_else(|| "the remote cluster".to_string(), |r| r.who.clone()),
        _ => "the remote cluster".to_string(),
    }
}

/// A follower gives a grant back: its follow failed after the leader said yes, or it
/// unfollowed. Only the key the grant was made for may.
async fn release(ctx: &Ctx<'_>, follower: &str, index_uuid: &str) -> EsResult<Reply> {
    let key_id = match &crate::xpack::security::principal(ctx).kind {
        crate::xpack::security::AuthKind::ApiKey(a) if a.cross_cluster => a.id.clone(),
        _ => return Err(EsError::security(403, "not a cross-cluster API key")),
    };
    let grants = ctx.cluster.config.follow_grants.as_ref().ok_or_else(no_storage)?;
    let leader = links::local_ref(ctx.cluster);
    let _unchanged = ctx.cluster.hold_changes().await;
    let mine: Vec<Grant> = grants.held(leader).into_iter().filter(|g| g.follower == follower && g.index_uuid == index_uuid && g.key_id == key_id).collect();
    if !mine.is_empty() {
        grants.revoke(leader, &mine).await?;
    }
    Reply::ok(obj! { "released" => !mine.is_empty() })
}

/// A follower it already granted asks this cluster's tenure to say what it adopted (a tenure
/// that loaded before it knew it was followed, or whose record a follower can't find): nothing
/// is granted here, the grant must stand.
async fn refresh(ctx: &Ctx<'_>, follower: &str, index_uuid: &str) -> EsResult<Reply> {
    let key_id = match &crate::xpack::security::principal(ctx).kind {
        crate::xpack::security::AuthKind::ApiKey(a) if a.cross_cluster => a.id.clone(),
        _ => return Err(EsError::security(403, "not a cross-cluster API key")),
    };
    let grants = ctx.cluster.config.follow_grants.as_ref().ok_or_else(no_storage)?;
    let st = ctx.state();
    let granted = grants
        .held(links::local_ref(ctx.cluster))
        .into_iter()
        .any(|g| g.follower == follower && g.index_uuid == index_uuid && g.key_id == key_id && grant_holds(&st, &g, ctx.now_ms));
    if !granted {
        return Err(EsError::security(403, format!("no cross-cluster replication grant for [{follower}] on this index")));
    }
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    let history = storage.make_followable(ctx.cluster).await?;
    Reply::ok(obj! { "cluster" => ctx.cluster.name.clone(), "history" => history.map(Value::from).unwrap_or(Value::Null) })
}

fn no_storage() -> EsError {
    EsError::new(400, "illegal_argument_exception", "cross-cluster replication needs clusters kept in roll's object storage")
}

// ------------------------------------------------------------------ PUT /<index>/_ccr/follow

struct FollowRequest {
    remote_cluster: String,
    leader_index: String,
    settings: crate::meta::settings::Settings,
    parameters: Map,
}

/// The tuning fields of a body, validated as Elasticsearch validates them (the two rules
/// observed: counts larger than 0, `max_retry_delay` under 5 minutes; sizes and times must
/// parse).
fn parse_parameters(body: &Map, errors: &mut Vec<String>) -> EsResult<Map> {
    let mut out = Map::new();
    for (name, kind, _) in PARAMETERS {
        let Some(v) = body.get(*name) else { continue };
        match kind {
            Kind::Count => match v.as_i64() {
                Some(n) if n > 0 => {}
                Some(_) => errors.push(format!("{name} must be larger than 0")),
                None => return Err(EsError::illegal_argument(format!("[{name}] must be a number"))),
            },
            Kind::Bytes => {
                ByteSize::parse(&v.to_es_string(), name)?;
            }
            Kind::Time => {
                let t = TimeValue::parse(&v.to_es_string(), name)?;
                if *name == "max_retry_delay" && t.as_millis() > MAX_RETRY_DELAY_MS {
                    errors.push(format!("[{name}] must be less than [5m] but was [{}]", v.to_es_string()));
                }
            }
        }
        out.insert((*name).into(), v.clone());
    }
    Ok(out)
}

fn parse_follow(ctx: &Ctx, body: &Map) -> EsResult<FollowRequest> {
    for k in body.keys() {
        let known = matches!(k.as_str(), "remote_cluster" | "leader_index" | "settings" | "data_stream_name") || PARAMETERS.iter().any(|(n, _, _)| n == k);
        if !known {
            return Err(crate::xpack::unknown_field(ctx, PUT_FOLLOW, k));
        }
    }
    let mut errors = Vec::new();
    let text = |k: &str| body.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let (remote_cluster, leader_index) = (text("remote_cluster"), text("leader_index"));
    if remote_cluster.is_none() {
        errors.push("remote_cluster is missing".to_string());
    }
    if leader_index.is_none() {
        errors.push("leader_index is missing".to_string());
    }
    let parameters = parse_parameters(body, &mut errors)?;
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    let mut settings = crate::meta::settings::Settings::from_json(body.get("settings").unwrap_or(&Value::Null))?;
    settings.normalize_prefix("index.");
    Ok(FollowRequest { remote_cluster: remote_cluster.unwrap_or_default(), leader_index: leader_index.unwrap_or_default(), settings, parameters })
}

/// A follower may set its own value of a setting unless the leader's is what makes its
/// operations parse and apply the same way: the shard count, analysis, and the mapping limits
/// Elasticsearch replicates (observed: `index.number_of_shards`, `index.analysis.*` and
/// `index.mapping.total_fields.limit` are refused; replicas, the refresh interval and the
/// priority are taken).
fn overrides_leader(key: &str) -> bool {
    matches!(key, "index.number_of_shards" | "index.number_of_routing_shards" | "index.routing_partition_size" | "index.max_ngram_diff" | "index.max_shingle_diff")
        || key.starts_with("index.analysis.")
        || key.starts_with("index.mapping.")
        || key.starts_with("index.sort.")
        || key.starts_with("index.similarity.")
        || key == "index.mode"
        || key == "index.codec"
}

fn check_overrides(settings: &crate::meta::settings::Settings) -> EsResult<()> {
    // Observed: this one answers as a failed restore, and a 500.
    if settings.get("index.soft_deletes.enabled") == Some("false") {
        return Err(EsError::new(500, "snapshot_restore_exception", "[default:_ccr_leader:_latest_/_latest_] cannot disable setting [index.soft_deletes.enabled] on restore"));
    }
    let mut bad = Map::new();
    for (k, v) in settings.iter() {
        if overrides_leader(k) {
            bad.insert(k.clone(), v.display().into());
        }
    }
    if bad.is_empty() {
        return Ok(());
    }
    Err(EsError::illegal_argument(format!("can not put follower index that could override leader settings {}", Value::Obj(bad).to_json())))
}

/// The index with uuid `uuid` in a stored cluster state document (`ClusterState::to_json`).
pub fn index_in_state(json: &[u8], uuid: &str, dialect: crate::cluster::Dialect) -> EsResult<Option<IndexMeta>> {
    let v = crate::json::parse(json).ok().flatten().ok_or_else(|| EsError::illegal_state("the leader's cluster state can't be read"))?;
    let Some(Value::Obj(indices)) = v.get("indices") else { return Ok(None) };
    for (name, i) in indices {
        if i.get("uuid").and_then(Value::as_str) == Some(uuid) {
            return IndexMeta::from_json_in(name, i, dialect).map(Some);
        }
    }
    Ok(None)
}

/// The follower index made from its leader's metadata: the leader's mapping and settings (a new
/// follower starts from a full copy of them), a uuid and name of its own, the follower's own
/// overrides, and the marker setting. No aliases: they arrive with the metadata sync.
fn follower_index(st: &ClusterState, name: &str, leader: &IndexMeta, overrides: &crate::meta::settings::Settings, now_ms: i64) -> IndexMeta {
    let mut settings = leader.settings.clone();
    for k in ["index.blocks.write", "index.blocks.read_only", "index.blocks.read_only_allow_delete", "index.blocks.read", "index.blocks.metadata", "index.verified_before_close"] {
        settings.remove(k);
    }
    // What roll keeps about the leader index's own relations (its suggestions source, its
    // relevance store) isn't the follower's.
    let own: Vec<String> = settings.keys().filter(|k| k.starts_with("index.roll.")).cloned().collect();
    for k in own {
        settings.remove(&k);
    }
    settings.merge(overrides);
    let uuid = names::random_uuid();
    settings.set("index.uuid", uuid.clone());
    settings.set("index.provided_name", name);
    settings.set("index.creation_date", now_ms.to_string());
    settings.set(FOLLOWING_SETTING, "true");
    IndexMeta {
        name: name.to_string(),
        uuid,
        state: crate::meta::IndexState::Open,
        settings,
        mapping: leader.mapping.clone(),
        aliases: Default::default(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: leader.routing_num_shards,
        primary_terms: leader.primary_terms.clone(),
        system: false,
        recovery_source: None,
        rollover_info: Default::default(),
        // The leader's mapping, with what a restricted writer typed of it.
        typed_by_restricted: leader.typed_by_restricted.clone(),
        dialect: st.dialect,
    }
}

fn name_taken(name: &str) -> EsError {
    EsError::new(
        500,
        "snapshot_restore_exception",
        format!(
            "[default:_ccr_leader:_latest_/_latest_] cannot restore index [{name}] because an open index with same name already exists in the cluster. Either close or delete the existing index or restore the index under a different name by providing a rename pattern and replacement name"
        ),
    )
}

/// Asks the leader's owner to authorize the follow ([`authorize_leader`]): its answer, or its
/// error as it gave it.
async fn ask_leader(ctx: &Ctx<'_>, links: &Arc<dyn Links>, alias: &str, target: &str, leader_index: &str) -> EsResult<Value> {
    let mut req: EsRequest = links::request(ctx, alias, "GET", "/_cluster/state/version", None);
    req.headers.push((AUTHORIZE_HEADER.into(), obj! { "follower" => links::local_ref(ctx.cluster), "index" => leader_index }.to_json()));
    // On a task of its own, as every link request is: the leader's part runs in this process
    // when this node owns it too, and a request inside a request needs a stack of its own.
    let (l, local, to, at, wait) = (links.clone(), links::local_ref(ctx.cluster).to_string(), alias.to_string(), target.to_string(), links::wait(ctx.cluster));
    let sent = tokio::spawn(async move { tokio::time::timeout(wait, l.send(&local, &to, &at, req)).await });
    let resp = match sent.await {
        Ok(Ok(r)) => r?,
        Ok(Err(_)) => return Err(EsError::new(500, "connect_transport_exception", format!("Unable to connect to [{alias}]"))),
        Err(e) => return Err(EsError::internal(format!("asking remote cluster [{alias}] failed: {e}"))),
    };
    let v = crate::json::parse(&resp.body).ok().flatten().unwrap_or(Value::Null);
    if resp.status >= 300 {
        return Err(links::error_of(resp.status, &v));
    }
    Ok(v)
}

/// `PUT /<index>/_ccr/follow`.
pub async fn follow(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("index").unwrap_or_default().to_string();
    let body = ctx.body_map()?.ok_or_else(|| EsError::parse("request body or source parameter is required"))?;
    let req = parse_follow(ctx, &body)?;
    names::validate_index_name(&name)?;
    let st = ctx.state();
    let remote = crate::remote::remotes_in(ctx.cluster.dialect, &st)
        .into_iter()
        .find(|r| r.alias == req.remote_cluster)
        .ok_or_else(|| EsError::new(404, "no_such_remote_cluster_exception", format!("no such remote cluster: [{}]", req.remote_cluster)))?;
    // roll reaches only links: a remote of seed addresses outside roll can't be followed.
    let links = ctx.cluster.config.links.clone();
    let target = links.as_deref().and_then(|l| remote.link(l));
    let (Some(links), Some(target)) = (links, target) else {
        return Err(EsError::illegal_argument(format!(
            "remote cluster [{}] is not a linked roll search cluster: cross-cluster replication follows links only",
            req.remote_cluster
        )));
    };
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    check_overrides(&req.settings)?;
    // The follower's own settings pass what index creation asks of a request's settings.
    crate::meta::index_settings::validate_keys_and_values(st.dialect, &req.settings)?;
    crate::meta::index_settings::reject_private(st.dialect, &req.settings)?;
    // Everything this cluster can refuse by itself, before the leader is asked (and grants).
    if st.metadata.indices.contains_key(&name) || st.metadata.indices.values().any(|i| i.aliases.contains_key(&name)) || st.metadata.data_streams.contains_key(&name) {
        return Err(name_taken(&name));
    }
    let max = storage.max_followers();
    let too_many = move |st: &ClusterState| match followers(st).len() >= max {
        true => Err(EsError::illegal_argument(format!("this cluster has [{max}] follower indices already, the most a roll search cluster may have: unfollow or delete one first"))),
        false => Ok(()),
    };
    too_many(&st)?;
    // The leader decides, in its own security state, and gets ready to be followed.
    let answer = ask_leader(ctx, &links, &remote.alias, &target, &req.leader_index).await?;
    let text = |k: &str| answer.get(k).and_then(Value::as_str).map(str::to_string);
    let (Some(leader_name), Some(leader_id), Some(leader_uuid)) = (text("cluster"), text("cluster_id"), text("index_uuid")) else {
        return Err(EsError::illegal_state(format!("remote cluster [{}] didn't answer the follow request", remote.alias)));
    };
    // From here on the leader holds a grant: a follow that fails gives it back.
    let made = follow_granted(ctx, &storage, &name, req, &remote.alias, leader_name, leader_id, leader_uuid.clone(), text("history"), too_many).await;
    let uuid = match made {
        Ok(uuid) => uuid,
        Err(e) => {
            if !follows_leader_index(&ctx.state(), &leader_uuid) {
                release_grant(ctx.cluster, links, &remote.alias, &target, &leader_uuid);
            }
            return Err(e);
        }
    };
    // With `wait_for_active_shards` the answer waits for the follower's first read of its
    // leader; without, the index follows all the same (the storage's own schedule), and the
    // answer says so as Elasticsearch's does.
    let wait = ctx.query("wait_for_active_shards").is_some_and(|w| w != "0");
    if wait {
        storage.settle(ctx.cluster, Some(&uuid)).await?;
    }
    Reply::ok(obj! { "follow_index_created" => true, "follow_index_shards_acked" => wait, "index_following_started" => wait })
}

/// Whether a follower index of this cluster follows the leader index with this uuid.
fn follows_leader_index(st: &ClusterState, leader_index_uuid: &str) -> bool {
    st.metadata.xpack.iter(FOLLOWS).filter_map(|(_, v)| FollowRecord::from_value(v)).any(|r| r.leader_index_uuid == leader_index_uuid)
}

/// Gives the leader's grant for `leader_index_uuid` back (best effort, on a task of its own:
/// a grant nobody uses is deleted with its key or its link at the latest).
fn release_grant(cluster: &Cluster, links: Arc<dyn Links>, alias: &str, target: &str, leader_index_uuid: &str) {
    let mut req = links::system_request(cluster, "GET", "/_cluster/state/version");
    req.headers.push((AUTHORIZE_HEADER.into(), obj! { "follower" => links::local_ref(cluster), "index_uuid" => leader_index_uuid, "release" => true }.to_json()));
    let (local, alias, target, wait) = (links::local_ref(cluster).to_string(), alias.to_string(), target.to_string(), links::wait(cluster));
    tokio::spawn(async move {
        let _ = tokio::time::timeout(wait, links.send(&local, &alias, &target, req)).await;
    });
}

/// The follow, once the leader said yes: its trusted state read, the follower index made.
#[allow(clippy::too_many_arguments)]
async fn follow_granted(
    ctx: &Ctx<'_>,
    storage: &Arc<dyn FollowStorage>,
    name: &str,
    req: FollowRequest,
    alias: &str,
    leader_name: String,
    leader_id: String,
    leader_uuid: String,
    history: Option<String>,
    too_many: impl Fn(&ClusterState) -> EsResult<()> + Send + 'static,
) -> EsResult<String> {
    let leader_state = storage.leader_state(&leader_name, &leader_uuid).await?;
    let leader = index_in_state(&leader_state.json, &leader_uuid, ctx.cluster.dialect)?.ok_or_else(|| EsError::index_not_found_bare(&req.leader_index))?;
    let now = ctx.now_ms;
    let record = FollowRecord {
        remote_cluster: alias.to_string(),
        leader_index: req.leader_index.clone(),
        leader_cluster: leader_id,
        leader_index_uuid: leader_uuid,
        leader_history: leader_state.history.or(history),
        status: FollowStatus::Following,
        reason: None,
        parameters: req.parameters,
        leader_mapping_version: leader.mapping_version,
        // The follower starts from a full copy of the leader's settings; its aliases come with
        // the first look.
        leader_settings_version: leader.settings_version,
        leader_aliases_version: 0,
    };
    let (overrides, index_name) = (req.settings, name.to_string());
    ctx.cluster
        .update(move |st| {
            if st.metadata.indices.contains_key(&index_name) {
                return Err(name_taken(&index_name));
            }
            too_many(st)?;
            let idx = follower_index(st, &index_name, &leader, &overrides, now);
            // `cluster.max_shards_per_node`, as for any index made.
            crate::meta::shard_limit::check_adding(st, crate::meta::shard_limit::shards_of(&idx.settings))?;
            let uuid = idx.uuid.clone();
            st.metadata.indices.insert(index_name.clone(), Arc::new(idx));
            st.check_unique_names()?;
            store::put(st, FOLLOWS, &uuid, record.to_value(), now)?;
            Ok(uuid)
        })
        .await
}

// ------------------------------------------------------------------ pause, info, unfollow

fn not_a_follower(name: &str) -> EsError {
    EsError::illegal_argument(format!("index [{name}] is not a follower index"))
}

/// The one index a pause or an unfollow names, and its record.
fn target(ctx: &Ctx) -> EsResult<(Arc<IndexMeta>, FollowRecord)> {
    let name = ctx.path_param("index").unwrap_or_default();
    let st = ctx.state();
    let idx = st.metadata.indices.get(name).cloned().ok_or_else(|| EsError::index_not_found_bare(name))?;
    let rec = record(&st, &idx.uuid).ok_or_else(|| not_a_follower(name))?;
    Ok((idx, rec))
}

/// `POST /<index>/_ccr/pause_follow`.
pub async fn pause_follow(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let (idx, rec) = target(ctx)?;
    if rec.status == FollowStatus::Paused {
        return Err(EsError::illegal_argument(format!("no shard follow tasks for [{}]", idx.name)));
    }
    // The record first, as the intent: a crash from here on finishes the pause at the next
    // load, and never follows again on its own.
    let uuid = idx.uuid.clone();
    ctx.cluster.update(move |st| set_record(st, &uuid, |r| (r.status, r.reason) = (FollowStatus::Paused, None))).await?;
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    // Answered once what it applied is in segments of its own. A follower held by an operation
    // it can't apply is paused all the same: its stop stays where it is (`_ccr/info` says
    // why), and an unfollow can drop what holds it.
    match storage.settle(ctx.cluster, Some(&idx.uuid)).await {
        Err(e) if is_stuck(&e) => {}
        r => r?,
    }
    Reply::ok(obj! { "acknowledged" => true })
}

/// `GET /<index>/_ccr/info`.
pub fn follow_info(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let exprs: Vec<String> = ctx.path_param("index").unwrap_or("_all").split(',').map(str::to_string).collect();
    let names = resolve(&st, &exprs, &IndicesOptions::STRICT_EXPAND, ctx.now_ms)?;
    let mut out = Vec::new();
    for n in names {
        let Some(idx) = st.metadata.indices.get(&n) else { continue };
        let Some(rec) = record(&st, &idx.uuid) else { continue };
        let mut e = Map::new();
        e.insert("follower_index".into(), idx.name.clone().into());
        e.insert("remote_cluster".into(), rec.remote_cluster.clone().into());
        e.insert("leader_index".into(), rec.leader_index.clone().into());
        // A follower whose leader is gone stays `active`, as Elasticsearch's does (its stats
        // say why it reads nothing). One held by an operation it can't apply is `paused`, with
        // the reason as `fatal_exception` (Elasticsearch's field of `_ccr/stats`, which slice
        // 1b brings); so is one roll paused itself (a person's own pause has no reason).
        let stuck = ctx.cluster.engine.follow_storage().and_then(|s| s.stuck(&idx.uuid)).map(|why| ("illegal_state_exception".to_string(), why));
        let paused = rec.status == FollowStatus::Paused || stuck.is_some();
        e.insert("status".into(), if paused { "paused" } else { "active" }.into());
        if let Some((ty, why)) = stuck.or_else(|| rec.reason.clone().filter(|_| paused).map(typed)) {
            e.insert("fatal_exception".into(), obj! { "type" => ty, "reason" => why });
        }
        if !paused {
            let mut p = Map::new();
            for (name, kind, default) in PARAMETERS {
                let v = match (rec.parameters.get(*name), kind) {
                    (Some(v), _) => v.clone(),
                    (None, Kind::Count) => Value::from(default.parse::<i64>().unwrap_or(0)),
                    (None, _) => Value::from(*default),
                };
                p.insert((*name).into(), v);
            }
            e.insert("parameters".into(), Value::Obj(p));
        }
        out.push(Value::Obj(e));
    }
    Reply::ok(obj! { "follower_indices" => Value::Arr(out) })
}

/// The parser name Elasticsearch's unknown-field error carries for a resume.
const RESUME_FOLLOW: &str = "cluster:admin/xpack/ccr/resume_follow";

/// `POST /<index>/_ccr/resume_follow`: a paused or failed follower follows again, with the
/// tuning fields of the body (their defaults without one). Its leader index must still be the
/// one it followed; the storage then rebases it on the leader's newest trusted commit points,
/// as it does a reopened follower, and the answer waits for that first look.
pub async fn resume_follow(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let name = ctx.path_param("index").unwrap_or_default();
    // The body first, as Elasticsearch parses it before it looks at the index.
    let body = ctx.body_map()?.unwrap_or_default();
    for k in body.keys() {
        if !PARAMETERS.iter().any(|(n, _, _)| n == k) {
            return Err(crate::xpack::unknown_field(ctx, RESUME_FOLLOW, k));
        }
    }
    let mut errors = Vec::new();
    let parameters = parse_parameters(&body, &mut errors)?;
    if !errors.is_empty() {
        return Err(EsError::action_request_validation(&errors));
    }
    let st = ctx.state();
    let idx = st.metadata.indices.get(name).cloned().ok_or_else(|| EsError::index_not_found_bare(name))?;
    let Some(rec) = record(&st, &idx.uuid) else {
        return Err(EsError::illegal_argument(format!("follow index [{name}] does not have ccr metadata")));
    };
    if rec.status == FollowStatus::Following {
        // Elasticsearch's: one persistent task per shard, the first named, the others suppressed.
        let task = |n: u32| EsError::new(400, "resource_already_exists_exception", format!("task with id {{{}-{n}}} already exist", idx.uuid));
        return Err(task(0).with_suppressed((1..idx.number_of_shards()).map(task).collect()));
    }
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    // The leader decides again, as at the follow: the link's key and this caller's
    // `remote_indices` must still carry replication of the index, and a yes records the grant
    // again (a follower paused because its grant went resumes once access is back).
    let remote = crate::remote::remotes_in(ctx.cluster.dialect, &st)
        .into_iter()
        .find(|r| r.alias == rec.remote_cluster)
        .ok_or_else(|| EsError::new(404, "no_such_remote_cluster_exception", format!("no such remote cluster: [{}]", rec.remote_cluster)))?;
    let links = ctx.cluster.config.links.clone();
    let target = links.as_deref().and_then(|l| remote.link(l));
    let (Some(links), Some(target)) = (links, target) else {
        return Err(EsError::illegal_argument(format!(
            "remote cluster [{}] is not a linked roll search cluster: cross-cluster replication follows links only",
            rec.remote_cluster
        )));
    };
    let answer = ask_leader(ctx, &links, &remote.alias, &target, &rec.leader_index).await?;
    let text = |k: &str| answer.get(k).and_then(Value::as_str).map(str::to_string);
    let (Some(leader_name), Some(leader_id), Some(leader_uuid)) = (text("cluster"), text("cluster_id"), text("index_uuid")) else {
        return Err(EsError::illegal_state(format!("remote cluster [{}] didn't answer the resume request", remote.alias)));
    };
    if leader_id != rec.leader_cluster || leader_uuid != rec.leader_index_uuid {
        // Another cluster behind the alias, or the index created again under its name: not the
        // leader followed. The grant just made for it goes back.
        if !follows_leader_index(&ctx.state(), &leader_uuid) {
            release_grant(ctx.cluster, links, &remote.alias, &target, &leader_uuid);
        }
        return Err(EsError::illegal_argument(format!(
            "follow index [{name}] should reference [{leader_uuid}] as leader index but instead reference [{}] as leader index",
            rec.leader_index_uuid
        )));
    }
    // A paused follower copies nothing of its leader, and Elasticsearch resumes one only while
    // the settings both must share still match (observed: a leader that changed one while the
    // follower was paused gets 400 "… must be identical"; unfollow and follow again then).
    let state = storage.leader_state(&leader_name, &rec.leader_index_uuid).await?;
    if let Some(leader) = index_in_state(&state.json, &rec.leader_index_uuid, ctx.cluster.dialect)? {
        let (l, f) = (shared_settings(&leader), shared_settings(&idx));
        if l != f {
            return Err(EsError::illegal_argument(format!(
                "the leader index settings [{}] and follower index settings [{}] must be identical",
                Value::Obj(l).to_json(),
                Value::Obj(f).to_json()
            )));
        }
    }
    // A new follow task, as Elasticsearch's resume starts one: its counters begin at 0 (before
    // the record says following, so no look of the new task is counted away).
    storage.restarted(&idx.uuid);
    let uuid = idx.uuid.clone();
    ctx.cluster
        .update(move |st| {
            set_record(st, &uuid, |r| {
                (r.status, r.reason) = (FollowStatus::Following, None);
                r.parameters = parameters;
            })
        })
        .await?;
    // Following from here: the first look's failure (a read, a stuck operation) is the stats'
    // and `_ccr/info`'s to show, and a retry of the resume would only meet "already following".
    let _ = storage.settle(ctx.cluster, Some(&idx.uuid)).await;
    // Unless that look stopped it again (its grant went between the leader's yes and the look):
    // the answer says so rather than acknowledging a follower that isn't following.
    if let Some(r) = record(&ctx.state(), &idx.uuid).filter(|r| r.status != FollowStatus::Following) {
        let why = r.reason.unwrap_or_default();
        return Err(match why.strip_prefix("security_exception: ") {
            Some(why) => EsError::security(403, why.to_string()),
            None => EsError::new(409, "illegal_state_exception", format!("follower index [{name}] stopped following at once: {why}")),
        });
    }
    Reply::ok(obj! { "acknowledged" => true })
}

/// The settings a follower and its leader must share for a resume (Elasticsearch's check, as
/// observed: the replicated ones, the analysis and the shard count), as `{key: value}` in key
/// order, the form its 400 prints.
fn shared_settings(idx: &IndexMeta) -> Map {
    let mut keys: Vec<&String> = idx.settings.keys().filter(|k| replicated_setting(k) || k.as_str() == "index.number_of_shards" || k.starts_with("index.analysis.")).collect();
    keys.sort();
    keys.into_iter().filter_map(|k| idx.settings.get_value(k).map(|v| (k.clone(), Value::from(v.display())))).collect()
}

/// The follower indices `_ccr/stats` shows: those with a follow task (following, closed or
/// not, and failed ones, which keep theirs with a `fatal_exception`), in name order. A paused
/// one has none.
fn with_tasks(st: &ClusterState) -> Vec<(Arc<IndexMeta>, FollowRecord)> {
    let mut v: Vec<_> = followers(st).into_iter().filter(|(_, r)| r.status != FollowStatus::Paused).collect();
    v.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    v
}

/// A follow record's reason as an exception: its type (`type: reason`) and the rest.
fn typed(reason: String) -> (String, String) {
    match reason.split_once(": ") {
        Some((ty, why)) if !ty.contains(' ') => (ty.to_string(), why.to_string()),
        _ => ("illegal_state_exception".to_string(), reason),
    }
}

/// One follower index's `_ccr/stats` entry.
fn index_stats(ctx: &Ctx, storage: Option<&Arc<dyn FollowStorage>>, idx: &IndexMeta, rec: &FollowRecord) -> Value {
    let shards = idx.number_of_shards();
    let stats = storage.map(|s| s.shard_stats(ctx.cluster, &idx.uuid, shards)).unwrap_or_default();
    // What stops it for good: an operation it can't apply, or its leader gone.
    let fatal = storage.and_then(|s| s.stuck(&idx.uuid)).map(|why| ("illegal_state_exception".to_string(), why)).or_else(|| {
        (rec.status == FollowStatus::Failed).then(|| typed(rec.reason.clone().unwrap_or_default()))
    });
    let mut lag = 0i64;
    let mut out = Vec::new();
    for n in 0..shards {
        let s = stats.get(n as usize).cloned().unwrap_or(FollowShardStats { leader_checkpoint: -1, follower_checkpoint: -1, follower_max_seq_no: -1, ..Default::default() });
        let leader = s.leader_checkpoint.max(s.follower_checkpoint);
        lag += leader - s.follower_checkpoint;
        let mut m = Map::new();
        m.insert("remote_cluster".into(), rec.remote_cluster.clone().into());
        m.insert("leader_index".into(), rec.leader_index.clone().into());
        m.insert("follower_index".into(), idx.name.clone().into());
        m.insert("shard_id".into(), (n as i64).into());
        m.insert("leader_global_checkpoint".into(), leader.into());
        m.insert("leader_max_seq_no".into(), leader.into());
        m.insert("follower_global_checkpoint".into(), s.follower_checkpoint.into());
        m.insert("follower_max_seq_no".into(), s.follower_max_seq_no.into());
        m.insert("last_requested_seq_no".into(), s.follower_max_seq_no.into());
        m.insert("outstanding_read_requests".into(), 1i64.into());
        m.insert("outstanding_write_requests".into(), 0i64.into());
        m.insert("write_buffer_operation_count".into(), 0i64.into());
        m.insert("write_buffer_size_in_bytes".into(), 0i64.into());
        m.insert("follower_mapping_version".into(), idx.mapping_version.into());
        m.insert("follower_settings_version".into(), idx.settings_version.into());
        m.insert("follower_aliases_version".into(), idx.aliases_version.into());
        m.insert("total_read_time_millis".into(), s.total_read_time_millis.into());
        m.insert("total_read_remote_exec_time_millis".into(), s.total_read_time_millis.into());
        m.insert("successful_read_requests".into(), s.successful_read_requests.into());
        m.insert("failed_read_requests".into(), s.failed_read_requests.into());
        m.insert("operations_read".into(), s.operations_read.into());
        m.insert("bytes_read".into(), s.bytes_read.into());
        m.insert("total_write_time_millis".into(), s.total_write_time_millis.into());
        m.insert("successful_write_requests".into(), s.successful_write_requests.into());
        m.insert("failed_write_requests".into(), 0i64.into());
        m.insert("operations_written".into(), s.operations_written.into());
        let read_exceptions: Vec<Value> = s
            .read_exception
            .iter()
            .map(|(from, retries, ty, reason)| obj! { "from_seq_no" => *from, "retries" => *retries as i64, "exception" => obj! { "type" => ty.clone(), "reason" => reason.clone() } })
            .collect();
        m.insert("read_exceptions".into(), Value::Arr(read_exceptions));
        m.insert("time_since_last_read_millis".into(), s.time_since_last_read_millis.into());
        if let Some((ty, reason)) = &fatal {
            m.insert("fatal_exception".into(), obj! { "type" => ty.clone(), "reason" => reason.clone() });
        }
        out.push(Value::Obj(m));
    }
    obj! { "index" => idx.name.clone(), "total_global_checkpoint_lag" => lag.max(0), "shards" => Value::Arr(out) }
}

/// `GET /<index>/_ccr/stats`: the named follower indices (comma-separated, no wildcards, as
/// Elasticsearch: a name without a follow task, a pattern included, answers 404 for them all).
pub fn follow_stats(ctx: &Ctx) -> EsResult<Reply> {
    let expr = ctx.path_param("index").unwrap_or("_all");
    let st = ctx.state();
    let tasks = with_tasks(&st);
    let mut picked = Vec::new();
    for name in expr.split(',') {
        if name == "_all" {
            picked.extend(tasks.iter().cloned());
            continue;
        }
        match tasks.iter().find(|(i, _)| i.name == name) {
            Some(t) => picked.push(t.clone()),
            None => return Err(EsError::new(404, "resource_not_found_exception", format!("No shard follow tasks for follower indices [{expr}]"))),
        }
    }
    let storage = ctx.cluster.engine.follow_storage();
    let indices: Vec<Value> = picked.iter().map(|(i, r)| index_stats(ctx, storage.as_ref(), i, r)).collect();
    Reply::ok(obj! { "indices" => Value::Arr(indices) })
}

/// `GET /_ccr/stats`: every follower index with a follow task, and auto-follow's counters
/// (none: auto-follow isn't here yet).
pub fn stats(ctx: &Ctx) -> EsResult<Reply> {
    let st = ctx.state();
    let storage = ctx.cluster.engine.follow_storage();
    let indices: Vec<Value> = with_tasks(&st).iter().map(|(i, r)| index_stats(ctx, storage.as_ref(), i, r)).collect();
    Reply::ok(obj! {
        "auto_follow_stats" => obj! {
            "number_of_failed_follow_indices" => 0i64,
            "number_of_failed_remote_cluster_state_requests" => 0i64,
            "number_of_successful_follow_indices" => 0i64,
            "recent_auto_follow_errors" => Value::Arr(Vec::new()),
            "auto_followed_clusters" => Value::Arr(Vec::new()),
        },
        "follow_stats" => obj! { "indices" => Value::Arr(indices) },
    })
}

/// `POST /<index>/_ccr/unfollow`: the follower becomes an ordinary index. Elasticsearch asks
/// for it paused, then closed; a paused follower has already put what it applied into segments
/// of its own and holds nothing of its leader, so this only removes the record and the marker.
pub async fn unfollow(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let (idx, rec) = target(ctx)?;
    if !idx.is_closed() {
        return Err(EsError::illegal_argument(format!("cannot convert the follower index [{}] to a non-follower, because it has not been closed", idx.name)));
    }
    if rec.status != FollowStatus::Paused {
        return Err(EsError::illegal_argument(format!("cannot convert the follower index [{}] to a non-follower, because it has not been paused", idx.name)));
    }
    let storage = ctx.cluster.engine.follow_storage().ok_or_else(no_storage)?;
    // A pause whose flush a crash cut short is finished first; nothing of the tail may live
    // only in the leader's WAL once the record is gone. A follower held by an operation it
    // can't apply (its leader index is gone with the mapping the operation needs) finishes
    // only if the caller chose to drop what holds it; otherwise the answer says what that is.
    let drop = ctx.bool_param("drop_held_operations", false)?;
    match storage.settle(ctx.cluster, Some(&idx.uuid)).await {
        Err(e) if is_stuck(&e) && !drop => {
            return Err(stuck_error(&format!("{}; unfollow with [drop_held_operations=true] to drop what the follower can't apply", e.reason())));
        }
        Err(e) if is_stuck(&e) => storage.drop_held(ctx.cluster, &idx.uuid).await?,
        r => r?,
    }
    if !storage.released(ctx.cluster, &idx.uuid, idx.number_of_shards()).await? {
        return Err(EsError::new(503, "status_exception", format!("follower index [{}] hasn't finished pausing yet", idx.name)));
    }
    let (uuid, name) = (idx.uuid.clone(), idx.name.clone());
    ctx.cluster
        .update(move |st| {
            store::remove(st, FOLLOWS, &uuid);
            if let Some(i) = st.metadata.indices.get_mut(&name)
                && i.uuid == uuid
            {
                let i = Arc::make_mut(i);
                i.settings.remove(FOLLOWING_SETTING);
                i.settings_version += 1;
                i.version += 1;
            }
            Ok(())
        })
        .await?;
    // The leader's grant goes with the last follower index that needed it.
    let st = ctx.state();
    if !follows_leader_index(&st, &rec.leader_index_uuid)
        && let Some(links) = ctx.cluster.config.links.clone()
        && let Some(target) = crate::remote::remotes_in(ctx.cluster.dialect, &st).into_iter().find(|r| r.alias == rec.remote_cluster).and_then(|r| r.link(&*links))
    {
        release_grant(ctx.cluster, links, &rec.remote_cluster, &target, &rec.leader_index_uuid);
    }
    // What was dropped, by this call or by one that failed partway before it.
    let dropped = storage.take_dropped(&idx.uuid);
    if dropped.count == 0 {
        return Reply::ok(obj! { "acknowledged" => true });
    }
    let named: Vec<Value> = dropped
        .named
        .iter()
        .map(|d| obj! { "shard" => d.shard as i64, "seq_no" => d.seq_no, "id" => d.id.clone().map(Value::from).unwrap_or(Value::Null), "reason" => d.reason.clone() })
        .collect();
    Reply::ok(obj! { "acknowledged" => true, "dropped_operations" => dropped.count as i64, "dropped" => Value::Arr(named) })
}

// ------------------------------------------------------------------ for the storage

/// The leader index settings a follower copies as they change (Elasticsearch's flavor: the ones
/// read when a document is parsed and mapped: every `index.mapping.*` setting (the limits,
/// `ignore_malformed`, `coerce`, `ignore_above`, the `ignore_dynamic_beyond_limit`s; observed on
/// 9.5.5, `search-server/tests/fixtures/ccr-settings-9.5.5.json`), `index.max_ngram_diff` and
/// `index.max_shingle_diff`. A follower can't set its own value of any of them
/// ([`overrides_leader`]). The rest are the follower's own.
pub fn replicated_setting(key: &str) -> bool {
    key.starts_with("index.mapping.") || matches!(key, "index.max_ngram_diff" | "index.max_shingle_diff")
}

/// The follower's metadata follows its leader's: `leader` is the leader index as its trusted
/// state has it. Copied when the leader's version moved past what the record says was copied:
/// - the mapping, whole;
/// - the aliases, each as `is_write_index: false` (a follower takes no writes), filters and
///   routing kept; an alias whose name is an index or a data stream of the follower cluster,
///   or that its own indices use with another `is_hidden`, is left out;
/// - the replicated settings ([`replicated_setting`]): set to the leader's, or removed.
///
/// The follower's own versions move only for what changed. Returns whether anything did.
pub async fn sync_metadata(cluster: &Cluster, index_uuid: &str, leader: &IndexMeta) -> EsResult<bool> {
    let st = cluster.state();
    let Some(rec) = record(&st, index_uuid) else { return Ok(false) };
    let mapping = rec.leader_mapping_version < leader.mapping_version;
    let settings = rec.leader_settings_version < leader.settings_version;
    let aliases = rec.leader_aliases_version < leader.aliases_version;
    if !mapping && !settings && !aliases {
        return Ok(false);
    }
    let (uuid, leader) = (index_uuid.to_string(), leader.clone());
    cluster
        .update(move |st| {
            let Some(name) = st.metadata.indices.values().find(|i| i.uuid == uuid).map(|i| i.name.clone()) else { return Ok(false) };
            // Names the follower cluster uses otherwise: its indices and data streams, and its own
            // indices' aliases with their hidden flag (an alias is hidden on all its indices or
            // none).
            let mut taken: std::collections::HashSet<String> = st.metadata.indices.keys().cloned().collect();
            taken.extend(st.metadata.data_streams.keys().cloned());
            let others: std::collections::HashMap<String, bool> = st
                .metadata
                .indices
                .values()
                .filter(|i| i.uuid != uuid)
                .flat_map(|i| i.aliases.iter().map(|(a, m)| (a.clone(), m.is_hidden.unwrap_or(false))))
                .collect();
            if let Some(i) = st.metadata.indices.get_mut(&name) {
                let i = Arc::make_mut(i);
                let mut changed = false;
                if mapping {
                    i.mapping = leader.mapping.clone();
                    i.typed_by_restricted = leader.typed_by_restricted.clone();
                    i.mapping_version += 1;
                    changed = true;
                }
                if settings {
                    let mut next = i.settings.clone();
                    let mine: Vec<String> = next.keys().filter(|k| replicated_setting(k)).cloned().collect();
                    for k in mine {
                        if !leader.settings.contains(&k) {
                            next.remove(&k);
                        }
                    }
                    for (k, v) in leader.settings.iter().filter(|(k, _)| replicated_setting(k)) {
                        next.insert(k.clone(), v.clone());
                    }
                    if next != i.settings {
                        i.settings = next;
                        i.settings_version += 1;
                        changed = true;
                    }
                }
                if aliases {
                    let next: std::collections::BTreeMap<String, crate::meta::AliasMeta> = leader
                        .aliases
                        .iter()
                        .filter(|(a, m)| !taken.contains(*a) && others.get(*a).is_none_or(|h| *h == m.is_hidden.unwrap_or(false)))
                        .map(|(a, m)| (a.clone(), crate::meta::AliasMeta { is_write_index: Some(false), ..m.clone() }))
                        .collect();
                    if next != i.aliases {
                        i.aliases = next;
                        i.aliases_version += 1;
                        changed = true;
                    }
                }
                if changed {
                    i.version += 1;
                }
            }
            set_record(st, &uuid, |r| {
                r.leader_mapping_version = r.leader_mapping_version.max(leader.mapping_version);
                r.leader_settings_version = r.leader_settings_version.max(leader.settings_version);
                r.leader_aliases_version = r.leader_aliases_version.max(leader.aliases_version);
            })?;
            Ok(true)
        })
        .await
}

/// Roll stops a follower itself: its grant is gone (`Paused`), or its leader is (`Failed`).
/// Nothing when it isn't following.
pub async fn stop(cluster: &Cluster, index_uuid: &str, status: FollowStatus, reason: &str) -> EsResult<()> {
    if record(&cluster.state(), index_uuid).is_none_or(|r| r.status != FollowStatus::Following) {
        return Ok(());
    }
    let (uuid, reason) = (index_uuid.to_string(), reason.to_string());
    cluster
        .update(move |st| {
            set_record(st, &uuid, |r| {
                if r.status == FollowStatus::Following {
                    (r.status, r.reason) = (status, Some(reason));
                }
            })
        })
        .await
}

/// The follower moved to another history of its leader (a restore, a reset).
pub async fn set_history(cluster: &Cluster, index_uuid: &str, history: Option<String>) -> EsResult<()> {
    let uuid = index_uuid.to_string();
    cluster
        .update(move |st| {
            set_record(st, &uuid, |r| {
                // Another history's versions start again lower: what was copied says nothing
                // about it, and the next sync copies its mapping, settings and aliases whole.
                if r.leader_history != history {
                    (r.leader_mapping_version, r.leader_settings_version, r.leader_aliases_version) = (0, 0, 0);
                }
                r.leader_history = history;
            })
        })
        .await
}

/// A branch inherits its parent's follow records with the cluster state. It doesn't follow:
/// its follower indices open paused (a preview's branch must not read the leader on its own).
pub fn pause_inherited(st: &mut ClusterState, now_ms: i64) -> EsResult<()> {
    let ids: Vec<String> = st.metadata.xpack.iter(FOLLOWS).map(|(k, _)| k.clone()).collect();
    for id in ids {
        let Some(mut r) = record(st, &id) else { continue };
        if r.status == FollowStatus::Following {
            (r.status, r.reason) = (FollowStatus::Paused, Some("inherited by a branch: a branch doesn't follow".to_string()));
            store::put(st, FOLLOWS, &id, r.to_value(), now_ms)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_round_trips_and_an_unknown_status_never_follows() {
        let mut parameters = Map::new();
        parameters.insert("max_retry_delay".into(), "1s".into());
        let r = FollowRecord {
            remote_cluster: "leader".into(),
            leader_index: "logs".into(),
            leader_cluster: "sc_1".into(),
            leader_index_uuid: "u".into(),
            leader_history: Some("h".into()),
            status: FollowStatus::Following,
            reason: None,
            parameters,
            leader_mapping_version: 3,
            leader_settings_version: 4,
            leader_aliases_version: 5,
        };
        assert_eq!(FollowRecord::from_value(&r.to_value()), Some(r.clone()));
        let mut v = r.to_value();
        if let Value::Obj(m) = &mut v {
            m.insert("status".into(), "resuming".into());
        }
        assert_eq!(FollowRecord::from_value(&v).map(|r| r.status), Some(FollowStatus::Failed));
    }

    #[test]
    fn overrides_of_what_the_leader_decides_are_refused() {
        let mut s = crate::meta::settings::Settings::new();
        s.set("index.number_of_replicas", "0");
        s.set("index.refresh_interval", "2s");
        s.set("index.priority", "3");
        assert!(check_overrides(&s).is_ok());
        s.set("index.mapping.total_fields.limit", "5000");
        let e = check_overrides(&s).unwrap_err();
        assert_eq!(e.reason(), "can not put follower index that could override leader settings {\"index.mapping.total_fields.limit\":\"5000\"}");
        let mut s = crate::meta::settings::Settings::new();
        s.set("index.soft_deletes.enabled", "false");
        assert_eq!(check_overrides(&s).unwrap_err().status, 500);
    }
}
