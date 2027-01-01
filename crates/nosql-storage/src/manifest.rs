//! Manifests: where a database's state lives in object storage.
//!
//! ```text
//! nosql/log/<node>/<seq>.zst                    commit log segments (all databases on a node)
//! nosql/db/<db>/manifest.json                   the current manifest
//! nosql/db/<db>/manifests/<version>.json        older versions, kept for point-in-time restore
//! nosql/db/<db>/snapshots/<name>.json           named snapshots (manifest copies)
//! nosql/db/<db>/sst/<table-id>/<sst-id>.data    SSTable data, read by range
//! nosql/db/<db>/sst/<table-id>/<sst-id>.index   SSTable index, filter and statistics
//! ```
//!
//! A manifest lists, per table, its SSTables by full object key (so a branch references its
//! parent's objects) and how far the commit log is already in them (`flushed_lsn`), the
//! segments holding the database's frames, and the *base logs*: other databases' frames a
//! branch or an in-place restore replays before its own. The current manifest is rewritten
//! lazily as segments ship; every structural change (flush, compaction, truncate, drop,
//! branch, restore) also writes a numbered version under `manifests/`.
//!
//! **Fencing.** `manifest.json` is only ever replaced with a compare-and-swap on the version
//! its writer last read or wrote ([`swap_manifest`]; S3 `If-Match`), and created only where
//! there is none (`If-None-Match: *`). Opening a database is such a swap (it bumps
//! [`Manifest::fence`] and marks it with a random [`Manifest::opening`]), so once a node has opened a database, every manifest write of a node
//! that opened it before fails with [`Fenced`]: two nodes that both believe they own a database
//! can't both commit to it, whatever their leases say.

use anyhow::{Context, Result};
use bytes::Bytes;
use pg_storage::{ObjectVersion, Objects};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A table id (Cassandra's table UUID), printed as a UUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct TableId(pub u128);

impl std::fmt::Display for TableId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let b = self.0.to_be_bytes();
        let h = |r: std::ops::Range<usize>| b[r].iter().map(|x| format!("{x:02x}")).collect::<String>();
        write!(f, "{}-{}-{}-{}-{}", h(0..4), h(4..6), h(6..8), h(8..10), h(10..16))
    }
}

impl std::str::FromStr for TableId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let hex: String = s.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 {
            anyhow::bail!("bad table id {s:?}");
        }
        Ok(TableId(u128::from_str_radix(&hex, 16).with_context(|| format!("bad table id {s:?}"))?))
    }
}

impl From<TableId> for String {
    fn from(t: TableId) -> String {
        t.to_string()
    }
}

impl TryFrom<String> for TableId {
    type Error = anyhow::Error;
    fn try_from(s: String) -> Result<Self> {
        s.parse()
    }
}

/// A new SSTable id: a version-1 UUID (timestamp, so ids sort by creation) whose clock sequence
/// and node fields are random. Never reused.
pub fn new_sstable_id() -> String {
    use rand::RngCore;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    // 100 ns intervals since 1582-10-15.
    let t = (now.as_nanos() / 100) as u64 + 0x01B2_1DD2_1381_4000;
    let mut r = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut r);
    let time_low = t as u32;
    let time_mid = (t >> 32) as u16;
    let time_hi = ((t >> 48) as u16 & 0x0fff) | 0x1000;
    let clock = (u16::from_be_bytes([r[0], r[1]]) & 0x3fff) | 0x8000;
    format!("{time_low:08x}-{time_mid:04x}-{time_hi:04x}-{clock:04x}-{}", r[2..8].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

pub fn manifest_key(db: &str) -> String {
    format!("nosql/db/{db}/manifest.json")
}

pub fn versions_prefix(db: &str) -> String {
    format!("nosql/db/{db}/manifests/")
}

pub fn version_key(db: &str, version: u64) -> String {
    format!("nosql/db/{db}/manifests/{version:020}.json")
}

pub fn snapshot_key(db: &str, name: &str) -> String {
    format!("nosql/db/{db}/snapshots/{name}.json")
}

/// A snapshot's description ([`crate::db::Database::put_snapshot_info`]); not a manifest.
pub fn snapshot_info_key(db: &str, name: &str) -> String {
    format!("nosql/db/{db}/snapshot-info/{name}.json")
}

pub fn log_prefix(node: &str) -> String {
    format!("nosql/log/{node}/")
}

pub fn segment_key(node: &str, seq: u64) -> String {
    format!("nosql/log/{node}/{seq:016}.zst")
}

pub fn segment_seq(key: &str) -> Option<u64> {
    key.rsplit('/').next()?.strip_suffix(".zst")?.parse().ok()
}

/// The object key prefix of a new SSTable (`.data` / `.index` are appended).
pub fn sstable_key(db: &str, table: TableId, id: &str) -> String {
    format!("nosql/db/{db}/sst/{table}/{id}")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SstRef {
    /// Object key prefix (`nosql/db/<owner>/sst/<table>/<id>`).
    pub key: String,
    #[serde(default)]
    pub level: u32,
    #[serde(default)]
    pub run: u64,
    pub data_size: u64,
    pub index_size: u64,
    pub created_ms: i64,
    #[serde(default)]
    pub partitions: u64,
    #[serde(default)]
    pub min_timestamp: i64,
    #[serde(default)]
    pub max_timestamp: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TableEntry {
    pub sstables: Vec<SstRef>,
    /// Own-stream frames up to this position are in the SSTables.
    #[serde(default)]
    pub flushed_lsn: u64,
    /// The base logs' frames for this table are in the SSTables.
    #[serde(default)]
    pub base_done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_ms: Option<i64>,
}

/// Where frames for a database are: one segment, and the database's positions in it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SegRef {
    pub node: String,
    pub seq: u64,
    pub first_lsn: u64,
    pub last_lsn: u64,
    #[serde(default)]
    pub last_ms: i64,
}

/// Segments of a database's log that couldn't be read when it was put back, and may have had frames of
/// its: no state after them is whole.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    /// Kept as long as this is.
    pub segments: Vec<SegRef>,
    /// The last position that's there before them, and the first after (`u64::MAX`: none is).
    pub after_lsn: u64,
    pub until_lsn: u64,
    /// Up to here a state needs nothing of what's between.
    pub whole_ms: i64,
    /// When they were found. What's written since is another timeline.
    pub found_ms: i64,
}

/// Frames of another stream to replay first (a branch's parent, or the history an in-place
/// restore rewound).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BaseLog {
    pub stream: String,
    pub segments: Vec<SegRef>,
    /// Frames from this position on (the stream's `replay_from` at the time).
    #[serde(default)]
    pub min_lsn: u64,
    pub until_lsn: u64,
    pub until_ms: i64,
    /// Per table: frames up to here are already in the referenced SSTables.
    #[serde(default)]
    pub flushed: BTreeMap<TableId, u64>,
    /// Tables whose frames of this stream are all in the referenced SSTables.
    #[serde(default)]
    pub skip: BTreeSet<TableId>,
    /// The only tables whose frames count (a structure-only branch): the stream's frames of any
    /// other belong to rows left out, also of a table the manifest doesn't list yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<BTreeSet<TableId>>,
}

impl BaseLog {
    /// Whether this stream may hold frames of `table` to replay.
    pub fn replays(&self, table: &TableId) -> bool {
        !self.skip.contains(table) && self.only.as_ref().is_none_or(|o| o.contains(table))
    }
}

/// Where a database came from (informational).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    pub parent: String,
    pub at_ms: i64,
    #[serde(default)]
    pub restore: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u64,
    /// When this was written, whatever for: a new login, say. States are found by it.
    pub written_ms: i64,
    /// The moment `next_lsn`, `segments` and `after_seq` are from: what was logged by then has a position
    /// below `next_lsn`. Only who takes those from a running database or makes a new state sets it; every
    /// other writer carries it along. 0: written by a server from before this.
    #[serde(default)]
    pub logged_ms: i64,
    /// The id this database's own frames are written under.
    pub stream: String,
    /// Own frames before this were written by a timeline an in-place restore replaced.
    #[serde(default)]
    pub replay_from: u64,
    pub next_lsn: u64,
    #[serde(default)]
    pub tables: BTreeMap<TableId, TableEntry>,
    #[serde(default)]
    pub dropped: BTreeSet<TableId>,
    #[serde(default)]
    pub bases: Vec<BaseLog>,
    #[serde(default)]
    pub segments: Vec<SegRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Gap>,
    /// The node that owned the database when this was written: its segments after
    /// `after_seq` may hold newer frames (crash recovery).
    #[serde(default)]
    pub node: Option<String>,
    #[serde(default)]
    pub after_seq: u64,
    /// Own frames up to here may be needed by retained history; segments beyond it are kept.
    #[serde(default)]
    pub history_floor: u64,
    #[serde(default)]
    pub origin: Option<Origin>,
    /// How many times the database was opened (each open is a compare-and-swap that bumps it).
    #[serde(default)]
    pub fence: u64,
    /// Since when a structure-only branch is known to be without its parent's rows: when it was
    /// made without them, or for one from before this mark, when a server that didn't know it
    /// last wrote. An older state of it may have the rows, so it never goes back to one. Every
    /// later manifest carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure: Option<i64>,
    /// The login a role still has to be given: this state was made from an earlier one, whose
    /// roles may have a password that was changed since. It's written with the state itself, so
    /// whoever opens it next, on any node, stores it in the roles before anybody gets in, and only
    /// then is it gone from here ([`Database::login_stored`](crate::db::Database::login_stored)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Login>,
    /// The opening that wrote this: random, so two that claim a database at the same moment never
    /// write the same bytes, and a writer whose answer was lost knows its own. `None` in one
    /// nobody has opened yet, and from versions of roll before this.
    #[serde(default)]
    pub opening: Option<String>,
}

/// A role and the hash of the password it signs in with.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub role: String,
    pub hash: String,
    /// The others' go: no role but this one keeps the password this state gives it. It's a copy that
    /// doesn't share its original's logins.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login").field("role", &self.role).field("own", &self.own).finish_non_exhaustive()
    }
}

/// Another node (or process) opened the database after this writer did: its manifest moved on,
/// and nothing was written. The writer must stop serving the database.
#[derive(Debug)]
pub struct Fenced {
    pub db: String,
}

impl std::fmt::Display for Fenced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "database {} was opened elsewhere since this node opened it; this node no longer writes it", self.db)
    }
}

impl std::error::Error for Fenced {}

/// Whether an error is (or wraps) [`Fenced`].
pub fn is_fenced(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Fenced>())
}

impl Manifest {
    pub fn new(db: &str) -> Self {
        Self { stream: db.to_string(), next_lsn: 1, replay_from: 1, ..Default::default() }
    }

    /// Smallest `flushed_lsn` over tables (own frames above it may still be needed).
    pub fn min_flushed(&self) -> u64 {
        self.tables.values().map(|t| t.flushed_lsn).min().unwrap_or(self.next_lsn.saturating_sub(1))
    }

    /// Drop segments no replay or retained history needs.
    pub fn prune_segments(&mut self, retain_from_ms: i64) {
        let floor = self.min_flushed().min(self.history_floor);
        self.segments.retain(|s| s.last_lsn > floor || s.last_ms >= retain_from_ms);
        self.gaps.retain(|g| g.found_ms >= retain_from_ms);
    }

    /// Every object key this manifest references (SSTables' data and index, segments).
    pub fn referenced(&self, keep: &mut BTreeSet<String>) {
        for t in self.tables.values() {
            for s in &t.sstables {
                keep.insert(format!("{}.data", s.key));
                keep.insert(format!("{}.index", s.key));
            }
        }
        for s in self.segments.iter().chain(self.gaps.iter().flat_map(|g| &g.segments)) {
            keep.insert(segment_key(&s.node, s.seq));
        }
        for b in &self.bases {
            for s in &b.segments {
                keep.insert(segment_key(&s.node, s.seq));
            }
        }
    }
}

pub async fn read_json(objects: &Objects, key: &str) -> Result<Option<Manifest>> {
    match objects.get(key).await? {
        Some(raw) => Ok(Some(serde_json::from_slice(&raw).with_context(|| format!("corrupt manifest {key}"))?)),
        None => Ok(None),
    }
}

pub async fn read_manifest(objects: &Objects, db: &str) -> Result<Option<Manifest>> {
    read_json(objects, &manifest_key(db)).await
}

/// The current manifest and its object version (what [`swap_manifest`] expects).
pub async fn read_manifest_versioned(objects: &Objects, db: &str) -> Result<Option<(Manifest, ObjectVersion)>> {
    let key = manifest_key(db);
    match objects.get_versioned(&key).await? {
        Some((raw, v)) => Ok(Some((serde_json::from_slice(&raw).with_context(|| format!("corrupt manifest {key}"))?, v))),
        None => Ok(None),
    }
}

/// Write the current manifest as a compare-and-swap: over `expected` (the version this writer
/// last read or wrote), or, with `None`, only where there is no manifest yet. Then, with
/// `history`, its numbered version too (after the swap, so a fenced writer leaves no history
/// behind). The new version, or a [`Fenced`] error when the manifest moved on.
pub async fn swap_manifest(objects: &Objects, db: &str, m: &Manifest, history: bool, expected: Option<&ObjectVersion>) -> Result<ObjectVersion> {
    let raw = Bytes::from(serde_json::to_vec(m)?);
    #[cfg(test)]
    crate::failpoint::check(&manifest_key(db))?;
    let key = manifest_key(db);
    #[cfg(test)]
    crate::failpoint::turn(&key).await;
    let Some(v) = objects.put_if(&key, raw, expected).await? else { return Err(Fenced { db: db.to_string() }.into()) };
    #[cfg(test)]
    crate::failpoint::check(&format!("answer:{key}"))?;
    if history {
        put_version(objects, db, m).await?;
    }
    Ok(v)
}

/// Keep `m`, stored as the current manifest, as a numbered version too.
pub(crate) async fn put_version(objects: &Objects, db: &str, m: &Manifest) -> Result<()> {
    let key = version_key(db, m.version);
    #[cfg(test)]
    crate::failpoint::check(&key)?;
    objects.put(&key, Bytes::from(serde_json::to_vec(m)?)).await
}

/// Numbered versions of a database's manifest, ascending.
pub async fn list_versions(objects: &Objects, db: &str) -> Result<Vec<(u64, String)>> {
    let mut v: Vec<(u64, String)> = objects
        .list(&versions_prefix(db))
        .await?
        .into_iter()
        .filter_map(|(k, _)| Some((k.rsplit('/').next()?.strip_suffix(".json")?.parse().ok()?, k)))
        .collect();
    v.sort();
    Ok(v)
}

/// The newest state of `db` written at or before `at_ms`: the current manifest if it is that
/// old, else the newest numbered version that is (binary search, `O(log n)` reads). Of a database
/// with a [`Manifest::structure`] none with another, or without one: a delete that was cut off
/// leaves versions of an earlier life beside it, with higher numbers, and they may have the rows.
pub async fn manifest_at(objects: &Objects, db: &str, current: &Manifest, at_ms: i64) -> Result<Option<Manifest>> {
    if current.written_ms <= at_ms {
        return Ok(Some(current.clone()));
    }
    let versions = list_versions(objects, db).await?;
    let (mut lo, mut hi) = (0usize, versions.len());
    let mut best: Option<Manifest> = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        match read_json(objects, &versions[mid].1).await? {
            Some(m) if m.written_ms <= at_ms => {
                best = Some(m);
                lo = mid + 1;
            }
            Some(_) => hi = mid,
            None => {
                // Expired between list and read: treat as too old.
                lo = mid + 1;
            }
        }
    }
    // Between a database's creation and its first stored state (a moment later) it was empty, and
    // that state is still empty. Never for a branch: what its first state holds is its parent's.
    if best.is_none()
        && let Some((1, first)) = versions.first()
        && let Some(m) = read_json(objects, first).await?
        && m.origin.is_none()
    {
        return Ok(Some(m));
    }
    Ok(best.filter(|m| current.structure.is_none() || m.structure == current.structure))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        let t = TableId(0x0123_4567_89ab_cdef_0011_2233_4455_6677);
        assert_eq!(t.to_string(), "01234567-89ab-cdef-0011-223344556677");
        assert_eq!(t.to_string().parse::<TableId>().unwrap(), t);
        assert!("xyz".parse::<TableId>().is_err());
        let a = new_sstable_id();
        let b = new_sstable_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "1", "version 1");
        let j = serde_json::to_string(&t).unwrap();
        assert_eq!(serde_json::from_str::<TableId>(&j).unwrap(), t);
    }

    #[test]
    fn segment_pruning_respects_flushed_and_history() {
        let mut m = Manifest::new("d");
        m.next_lsn = 100;
        m.tables.insert(TableId(1), TableEntry { flushed_lsn: 50, ..Default::default() });
        m.history_floor = 30;
        m.segments = vec![
            SegRef { node: "n".into(), seq: 1, first_lsn: 1, last_lsn: 20, last_ms: 10 },
            SegRef { node: "n".into(), seq: 2, first_lsn: 21, last_lsn: 40, last_ms: 20 },
            SegRef { node: "n".into(), seq: 3, first_lsn: 41, last_lsn: 99, last_ms: 30 },
        ];
        m.prune_segments(1000);
        assert_eq!(m.segments.iter().map(|s| s.seq).collect::<Vec<_>>(), vec![2, 3]);
        let mut keep = BTreeSet::new();
        m.referenced(&mut keep);
        assert!(keep.contains("nosql/log/n/0000000000000002.zst"));
        assert_eq!(segment_seq("nosql/log/n/0000000000000002.zst"), Some(2));
    }
}
