//! Shard manifests (commit points) and cluster state objects.
//!
//! Both are generational: each write goes to a new key (`<epoch>-<gen>-<token>.json` /
//! `<epoch>-<gen>-<token>.json.zst`, see [`crate::Version`]) one generation past the highest that exists, and
//! "latest" is resolved by listing the prefix and taking the highest `(epoch, generation)`, so a
//! write is atomic (a reader sees the old or the new generation, never a mix) and nothing is
//! overwritten. The epoch is the writer's ownership epoch: a write under an epoch lower than one
//! already present is refused ([`crate::Fenced`]), and is never the latest even if it races in.
//! The last few generations are retained so a reader holding an older one (another node) still
//! finds the objects it references, and with a point-in-time window (`manifest_retain_ms`) so is
//! every generation that was current at some moment inside the window (cluster states too);
//! garbage collection treats every retained manifest as live. Reading "the latest" reads exactly
//! the newest generation; if that one can't be read it is an error, never an older generation.
//! A deleted shard's history ends with a tombstone generation (`<version>.deleted.json`) while
//! the point-in-time window still needs it.
//!
//! A manifest is small JSON: the segment list with live-docs generations, the sequence-number
//! checkpoint, mapping version, free-form user data, and the WAL ranges that may still hold
//! operations past the checkpoint ([`WalSource`], maintained by the store).

use crate::keys::{LiveGen, SegmentId, ShardId, Version};
use crate::wal::WalSource;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;


/// Prefix of [`ShardManifest::user_data`] keys a branch starts without: the parent's running
/// history (such as its statistics), not its contents.
pub const INSTANCE_DATA_PREFIX: &str = "roll.instance.";

/// Elasticsearch's `SequenceNumbers.NO_OPS_PERFORMED`.
pub const NO_OPS_PERFORMED: i64 = -1;

/// One segment of a commit point.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentRef {
    pub id: SegmentId,
    /// Size of the segment object.
    pub bytes: u64,
    /// Documents in the segment, deleted ones included.
    #[serde(default)]
    pub max_doc: u32,
    /// Deleted documents according to `live`.
    #[serde(default)]
    pub del_count: u32,
    /// The live-docs object, once the segment has deletions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveGen>,
}

/// Where a branch's shard came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchBase {
    pub cluster: String,
    /// The parent manifest generation the branch started from.
    pub generation: u64,
    /// The requested point in time, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    pub branched_ms: u64,
}

/// A shard's commit point.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShardManifest {
    /// Assigned by the store when written.
    #[serde(default)]
    pub generation: u64,
    /// The ownership epoch it was written under (set by the store, see [`crate::Store::set_epoch`]).
    #[serde(default)]
    pub epoch: u64,
    /// Unix ms the store wrote it at (point-in-time branches pick by it).
    #[serde(default)]
    pub written_ms: u64,
    pub segments: Vec<SegmentRef>,
    /// Highest seq_no in the segments.
    pub max_seq_no: i64,
    /// Every operation up to here is in the segments; replay starts after it.
    pub local_checkpoint: i64,
    #[serde(default)]
    pub primary_term: u64,
    #[serde(default)]
    pub mapping_version: u64,
    /// Free-form commit data (history uuid, sync ids, …). Keys starting with
    /// [`INSTANCE_DATA_PREFIX`] describe this cluster's own history (statistics) and are not
    /// inherited by branches.
    #[serde(default)]
    pub user_data: BTreeMap<String, String>,
    /// WAL ranges that may hold operations past the checkpoint. Maintained by the store:
    /// whatever a caller puts here is replaced when the store tracks the shard.
    #[serde(default)]
    pub wal: Vec<WalSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<BranchBase>,
    /// The WAL file the writing node was appending to when this was written (set by the store).
    /// Once a newer manifest exists, this one's open-ended range on that node never needs files
    /// past it, which lets garbage collection cap the ranges of retained older manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal_head: Option<WalHead>,
    /// The history of its cluster it belongs to (set by the store, see
    /// [`crate::Store::history`]): random, set when the cluster first needs one, new after
    /// every restore and every reset, copied by a branch. `None`: written before the cluster
    /// had one. A follower tells a restored or reset leader from a newer write by it (epochs
    /// start over after a delete and restore).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
    /// A follower index's shard: where its state comes from ([`Follow`]). While it follows,
    /// `segments` are the leader manifest's and `wal` its ranges, unchanged (records there are
    /// the leader's: its cluster name, its index uuid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
}

/// How a follower shard's commit point relates to its leader's WAL ranges (`ShardManifest::wal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowState {
    /// Following: `wal` is the leader manifest's ranges, open ones included, and garbage
    /// collection keeps them only while [`Follow::held_at`] is recent.
    Following,
    /// Stopping (a pause, a failure, an unfollow's close): `wal` is the leader's ranges closed
    /// at the cursor, exactly what the follower applied. The next step replays them (a reload)
    /// or flushes what is in memory, then writes a commit point without them.
    Stopping,
    /// Stopped: the applied tail is in segments of the follower's own and `wal` names nothing
    /// of the leader. An ordinary shard.
    Stopped,
}

/// A follower shard's place in its leader (docs/search/cross-cluster-replication.md, "The
/// invariant"): its state is always the leader manifest `base` plus the replay of that
/// manifest's own WAL ranges up to `cursor`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    /// The leader cluster's name when this was written. Objects are keyed by name, and a name
    /// can be freed and taken again: the index's follow record holds the leader's identity.
    pub leader: String,
    /// The leader shard (the follower index has a uuid of its own).
    pub shard: ShardId,
    /// The leader's history id `base` belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<String>,
    /// The leader manifest the state comes from: its full version, token included (two puts
    /// can share an epoch and a generation).
    pub base: Version,
    /// Per range of `wal`, in its order: the highest file with everything at or below it
    /// applied or known skipped (`None`: nothing of the range yet). A prefix, never "the last
    /// file seen": uploads complete out of order.
    #[serde(default)]
    pub cursor: Vec<Option<u64>>,
    /// Unix ms (the follower owner's clock) the cursor or `base` last moved: progress, not a
    /// heartbeat. Garbage collection honours a following commit point's ranges only while
    /// this is younger than [`FOLLOW_HOLD_MS`].
    pub held_at: u64,
    pub state: FollowState,
    /// A stopped shard: how far it had applied its leader's WAL when it stopped, by node and
    /// tenure (its commit point no longer names the ranges). A shard that follows again
    /// continues from there: what it served before is the least it serves after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reached: Vec<Reached>,
}

/// A point in one node's WAL up to which a follower shard applied one tenure's records of its
/// leader: every file of that node up to `file`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reached {
    pub node: String,
    /// The cluster name the records were written under (the leader's).
    pub cluster: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    pub file: u64,
}

impl Reached {
    /// What a cursor over ranges `wal` stands for.
    pub fn of(wal: &[WalSource], cursor: &[Option<u64>]) -> Vec<Reached> {
        wal.iter()
            .zip(cursor.iter().chain(std::iter::repeat(&None)))
            .filter_map(|(s, c)| c.map(|file| Reached { node: s.node.clone(), cluster: s.cluster.clone(), epoch: s.epoch, file }))
            .collect()
    }

    /// Where a follower that reached `reached` stands in the ranges `wal` of another commit
    /// point of the same leader history: per range, the newest file of it the follower had
    /// applied (`None`: nothing of it, or everything it applied is before the range, in the
    /// commit point's segments). File numbers are a node's own, and one tenure writes a shard
    /// from one place at a time, so the node and the epoch name the range.
    pub fn carry(reached: &[Reached], wal: &[WalSource]) -> Vec<Option<u64>> {
        wal.iter()
            .map(|s| {
                reached
                    .iter()
                    .filter(|r| r.node == s.node && r.cluster == s.cluster && r.epoch == s.epoch && r.file >= s.from)
                    .map(|r| s.to.map_or(r.file, |to| r.file.min(to)))
                    .max()
            })
            .collect()
    }
}

impl Follow {
    /// Whether `wal` still names leader ranges (a load's replay).
    pub fn holds_wal(&self) -> bool {
        self.state != FollowState::Stopped
    }

    /// Whether its ranges are a hold that lapses ([`FOLLOW_HOLD_MS`]): the open-ended ranges of
    /// a shard that follows. A stopping shard's are closed at its cursor, a fixed set of files
    /// its flush is about to let go of: they stay until then, however long its cluster takes to
    /// be loaded again (what it applied lives only there).
    pub fn hold_lapses(&self) -> bool {
        self.state == FollowState::Following
    }
}

/// How long garbage collection honours a following commit point's leader ranges past
/// [`Follow::held_at`]: a follower that stopped making progress (its owner gone, a wedged
/// cursor) holds a node's WAL for this long at most, then rebases when it runs again.
///
/// `held_at` is the follower owner's clock and the collector compares it with its own, as it
/// does `written_ms`. The follower never counts on the hold: every look at its leader checks
/// the leader's newest commit point before it reads a file, so a file the collector let go is
/// found through a rebase (the leader's own commit point holds every file it still names), and
/// clock skew costs nothing but an earlier or later release.
pub const FOLLOW_HOLD_MS: u64 = 3_600_000;

/// The last WAL file of `node` that an older commit point's open-ended range on that node can
/// still need, given the commit point written after it (its WAL ranges and head): operations
/// appended before the successor are in files up to the successor's head when the same node
/// wrote it, or up to the range the successor froze when the shard had moved away. `None` when
/// the successor says nothing about `node` (keep the range open).
pub(crate) fn successor_cap(wal: &[WalSource], head: Option<&WalHead>, node: &str) -> Option<u64> {
    if let Some(to) = wal.iter().filter(|s| s.node == node).filter_map(|s| s.to).max() {
        return Some(to);
    }
    head.filter(|h| h.node == node).map(|h| h.file)
}

/// A node's current WAL file at some moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalHead {
    pub node: String,
    pub file: u64,
}

impl Default for ShardManifest {
    fn default() -> Self {
        Self {
            generation: 0,
            epoch: 0,
            written_ms: 0,
            segments: Vec::new(),
            max_seq_no: NO_OPS_PERFORMED,
            local_checkpoint: NO_OPS_PERFORMED,
            primary_term: 1,
            mapping_version: 0,
            user_data: BTreeMap::new(),
            wal: Vec::new(),
            base: None,
            wal_head: None,
            history: None,
            follow: None,
        }
    }
}

impl ShardManifest {
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("manifest serializes")
    }

    pub fn from_json(data: &[u8]) -> anyhow::Result<Self> {
        Ok(serde_json::from_slice(data)?)
    }

    /// Object keys this manifest keeps alive: its segments and live-docs objects.
    pub fn referenced_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.segments.iter().flat_map(|s| std::iter::once(s.id.key()).chain(s.live.map(|g| s.id.live_key(g))))
    }

    /// Bytes of segments referenced.
    pub fn segment_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.bytes).sum()
    }
}

/// Largest cluster state accepted when reading one back (decompressed). Elasticsearch's own
/// cluster states for tens of thousands of fields stay in the tens of MB.
const MAX_STATE: u64 = 512 << 20;

/// A cluster's metadata (indices, mappings, settings, aliases, templates, pipelines) as opaque
/// JSON owned by search-es.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterState {
    /// Assigned by the store when written.
    pub generation: u64,
    /// The ownership epoch it was written under (set by the store).
    pub epoch: u64,
    pub written_ms: u64,
    /// The cluster's history id ([`ShardManifest::history`]); the store fills it in when it
    /// knows the cluster's ([`crate::Store::history`]).
    pub history: Option<String>,
    pub json: Bytes,
}

impl ClusterState {
    pub fn new(json: impl Into<Bytes>) -> Self {
        Self { generation: 0, epoch: 0, written_ms: 0, history: None, json: json.into() }
    }

    /// [`ClusterState::new`] of history `history`.
    pub fn of_history(json: impl Into<Bytes>, history: Option<String>) -> Self {
        Self { history, ..Self::new(json) }
    }

    pub fn from_value<T: Serialize>(v: &T) -> anyhow::Result<Self> {
        Ok(Self::new(serde_json::to_vec(v)?))
    }

    pub fn parse<T: serde::de::DeserializeOwned>(&self) -> anyhow::Result<T> {
        Ok(serde_json::from_slice(&self.json)?)
    }

    /// The stored form: zstd of
    /// `{"generation":…,"epoch":…,"written_ms":…,["history":"…",]"state":<json>}`.
    pub(crate) fn encode(&self, level: i32) -> anyhow::Result<Vec<u8>> {
        // Never write what `decode` would refuse.
        anyhow::ensure!((self.json.len() as u64) < MAX_STATE - 256, "cluster state of {} bytes is over the {MAX_STATE} byte limit", self.json.len());
        // Fails on anything that isn't one JSON value, so the wrapper is always valid JSON.
        let raw: &serde_json::value::RawValue = serde_json::from_slice(&self.json)?;
        let mut out = Vec::with_capacity(self.json.len() + 64);
        out.extend_from_slice(format!("{{\"generation\":{},\"epoch\":{},\"written_ms\":{},", self.generation, self.epoch, self.written_ms).as_bytes());
        if let Some(h) = &self.history {
            out.extend_from_slice(format!("\"history\":{},", serde_json::to_string(h)?).as_bytes());
        }
        out.extend_from_slice(b"\"state\":");
        out.extend_from_slice(raw.get().as_bytes());
        out.push(b'}');
        Ok(zstd::bulk::compress(&out, level)?)
    }

    pub(crate) fn decode(data: &[u8]) -> anyhow::Result<Self> {
        #[derive(Deserialize)]
        struct Wrapper<'a> {
            generation: u64,
            #[serde(default)]
            epoch: u64,
            written_ms: u64,
            #[serde(default)]
            history: Option<String>,
            #[serde(borrow)]
            state: &'a serde_json::value::RawValue,
        }
        let raw = inflate_bounded(data, MAX_STATE)?;
        let w: Wrapper = serde_json::from_slice(&raw)?;
        Ok(Self { generation: w.generation, epoch: w.epoch, written_ms: w.written_ms, history: w.history, json: Bytes::copy_from_slice(w.state.get().as_bytes()) })
    }
}

/// Decompress a zstd frame, growing the output with what actually decompresses (never to a
/// size the frame claims) and refusing more than `limit` bytes.
pub(crate) fn inflate_bounded(data: &[u8], limit: u64) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let mut raw = Vec::new();
    let n = zstd::stream::read::Decoder::new(data)?.take(limit + 1).read_to_end(&mut raw)?;
    anyhow::ensure!(n as u64 <= limit, "the object decompresses past {limit} bytes");
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_json_round_trip_and_defaults() {
        let m = ShardManifest {
            generation: 3,
            epoch: 2,
            written_ms: 99,
            segments: vec![
                SegmentRef { id: SegmentId([1; 16]), bytes: 10, max_doc: 5, del_count: 0, live: None },
                SegmentRef { id: SegmentId([2; 16]), bytes: 20, max_doc: 7, del_count: 2, live: Some(LiveGen(5)) },
            ],
            max_seq_no: 11,
            local_checkpoint: 11,
            primary_term: 1,
            mapping_version: 4,
            user_data: [("history_uuid".to_string(), "h".to_string())].into(),
            wal: vec![WalSource { skip: vec![[4, 5]], ..WalSource::open("n", "c", 2) }],
            base: None,
            wal_head: Some(WalHead { node: "n".into(), file: 9 }),
            history: Some("h1".into()),
            follow: Some(Follow {
                leader: "lead".into(),
                shard: ShardId::new("leader-uuid", 0),
                history: Some("h0".into()),
                base: Version::new(4, 7, 0xfeed),
                cursor: vec![Some(6)],
                held_at: 1234,
                state: FollowState::Following,
                reached: Vec::new(),
            }),
        };
        let back = ShardManifest::from_json(&m.to_json()).unwrap();
        assert_eq!(back, m);
        let keys: Vec<String> = m.referenced_keys().collect();
        assert_eq!(keys.len(), 3);
        assert!(keys[2].ends_with(".liv"));
        assert_eq!(m.segment_bytes(), 30);
        let minimal = ShardManifest::from_json(br#"{"segments":[],"max_seq_no":-1,"local_checkpoint":-1}"#).unwrap();
        assert_eq!(minimal.wal, vec![]);
        assert_eq!(minimal.generation, 0);
        // A commit point from before followers and history ids existed reads as neither.
        assert_eq!((minimal.history, minimal.follow), (None, None));
        let f = m.follow.unwrap();
        assert!(f.holds_wal() && f.hold_lapses());
        let stopping = Follow { state: FollowState::Stopping, ..f.clone() };
        assert!(stopping.holds_wal() && !stopping.hold_lapses(), "closed at the cursor: kept until its flush");
        assert!(!Follow { state: FollowState::Stopped, ..f }.holds_wal());
        // A cursor carried onto another commit point's ranges: the same node and tenure, never
        // past a range's end, and nothing of a range the cursor is before or of another tenure.
        let open = WalSource { epoch: Some(3), ..WalSource::open("n1", "lead", 10) };
        let reached = Reached::of(std::slice::from_ref(&open), &[Some(14)]);
        assert_eq!(reached, vec![Reached { node: "n1".into(), cluster: "lead".into(), epoch: Some(3), file: 14 }]);
        let frozen = WalSource { to: Some(12), ..open.clone() };
        let later = WalSource { from: 15, ..open.clone() };
        let next_tenure = WalSource { epoch: Some(4), ..WalSource::open("n2", "lead", 1) };
        assert_eq!(Reached::carry(&reached, &[frozen, later, next_tenure, open]), vec![Some(12), None, None, Some(14)]);
    }

    #[test]
    fn cluster_state_round_trip() {
        let s = ClusterState { generation: 7, epoch: 3, written_ms: 123, history: None, json: Bytes::from_static(b"{\"indices\":{\"a\":{\"x\":[1,2,\"\\u00e9\"]}}}") };
        let back = ClusterState::decode(&s.encode(3).unwrap()).unwrap();
        assert_eq!(back, s);
        let h = ClusterState { history: Some("h\"1".into()), ..s.clone() };
        assert_eq!(ClusterState::decode(&h.encode(3).unwrap()).unwrap(), h);
        assert!(ClusterState::new("not json").encode(1).is_err());
        assert!(ClusterState::new("{} {}").encode(1).is_err());
        // A frame that inflates past the limit is refused without inflating it all.
        let bomb = zstd::bulk::compress(&[b' '; 1 << 20], 1).unwrap();
        assert!(bomb.len() < 1 << 10);
        let err = inflate_bounded(&bomb, 1000).unwrap_err();
        assert!(err.to_string().contains("decompresses past 1000 bytes"), "{err}");
        assert_eq!(inflate_bounded(&bomb, 1 << 20).unwrap().len(), 1 << 20);
        let v: serde_json::Value = back.parse().unwrap();
        assert_eq!(v["indices"]["a"]["x"][2], "é");
    }
}
