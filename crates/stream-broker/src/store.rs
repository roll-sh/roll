//! The stream catalog: streams, API keys, topics, the object-storage chunk index, committed
//! offsets, group and transaction coordinator state, the write-ahead log's index, owners and
//! usage. Partition data itself is in the logs and object storage.
//!
//! It goes through `code-sql`: SQLite (`stream.db`) on one node, the system database
//! (Postgres, schema `streams`) on the fleet, with SQL written once in SQLite's dialect. On the
//! fleet every write that belongs to a stream is **fenced**: it runs in one transaction with a
//! check that this node's tenure (`stream_owners.generation`, bumped by every new owner in
//! [`Store::claim`]) is still the stream's, so an owner that lost its lease can't change
//! anything once another node took over (docs/cloud/README.md, "Correctness never depends on
//! leases").
//!
//! **Shared chunks.** A branch ([`Store::branch_stream`]) copies its parent's chunk rows, object
//! keys included, so one object can back rows of several streams. A chunk row's key is its
//! reference: whatever deletes rows (retention, compaction, deleting a topic or a stream) gets
//! back, from the same transaction, only the keys no row references any more, and only those
//! objects may go. Keys are never reused and references are only ever copied from an existing
//! row, so a key nobody references stays that way.

use code_sql::{Conn, Db, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;
use stream_log::{AbortedTxn, Chunk};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Create topics on first use (Metadata requests that allow it, and produce).
    pub auto_create_topics: bool,
    /// Partitions for auto-created topics and CreateTopics with `-1`.
    pub default_partitions: i32,
    /// Upper bound on partitions across all topics.
    pub max_partitions: i32,
    /// Byte-rate limits, 0 = unlimited. Exceeding them throttles clients (KIP-219).
    pub ingress_bytes_per_s: u64,
    pub egress_bytes_per_s: u64,
    /// Default `retention.ms` for new topics (-1 = forever; `None` = broker default).
    pub retention_ms: Option<i64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_create_topics: true,
            default_partitions: 1,
            max_partitions: 10_000,
            ingress_bytes_per_s: 0,
            egress_bytes_per_s: 0,
            retention_ms: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct StreamRow {
    pub id: String,
    pub name: String,
    pub region: String,
    pub created_at: i64,
    pub settings: Settings,
}

/// SCRAM credentials (PLAIN is verified against the same salted password).
#[derive(Clone, Debug, Serialize)]
pub struct Credential {
    /// The SASL username (an API key id).
    pub username: String,
    pub stream_id: String,
    pub label: String,
    pub created_at: i64,
    #[serde(skip)]
    pub salt: Vec<u8>,
    #[serde(skip)]
    pub iterations: u32,
    #[serde(skip)]
    pub keys: ScramKeys,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScramKeys {
    pub stored_256: Vec<u8>,
    pub server_256: Vec<u8>,
    pub stored_512: Vec<u8>,
    pub server_512: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct TopicRow {
    pub id: Uuid,
    pub stream_id: String,
    pub name: String,
    pub partitions: i32,
    pub configs: BTreeMap<String, String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffsetRow {
    pub topic: String,
    pub partition: i32,
    pub offset: i64,
    pub leader_epoch: i32,
    pub metadata: Option<String>,
    pub committed_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxnRow {
    pub stream_id: String,
    pub txn_id: String,
    pub producer_id: i64,
    pub epoch: i16,
    pub state: String,
    pub timeout_ms: i32,
    /// `topic name → partitions`.
    pub partitions: BTreeMap<String, Vec<i32>>,
    pub groups: Vec<String>,
    pub started_at: i64,
    pub updated_at: i64,
    /// Read from the catalog as a server without `txn_offsets` left it: the offsets committed in
    /// it were in that server's memory only.
    #[serde(skip)]
    pub offsets_missing: bool,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct UsageRow {
    pub hour: i64,
    pub bytes_in: i64,
    pub bytes_out: i64,
    pub records_in: i64,
    pub requests: i64,
    pub puts: i64,
    pub gets: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StorageSample {
    pub at: i64,
    pub local_bytes: i64,
    pub remote_bytes: i64,
}

/// One write-ahead log object of a stream: which partitions it holds, and which offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalRow {
    pub seq: i64,
    pub key: String,
    /// `(topic, partition, first offset, end offset)` of each partition in the object.
    pub ends: Vec<(Uuid, i32, i64, i64)>,
    pub bytes: i64,
    pub created_at: i64,
}

/// A write for a stream this node doesn't own any more (or never claimed): another node took
/// it over, and nothing was written.
#[derive(Debug, thiserror::Error)]
#[error("stream {0} is owned by another node")]
pub struct Fenced(pub String);

/// Whether a catalog error is [`Fenced`].
pub fn is_fenced(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Fenced>().is_some()
}

/// A unique constraint failed (a stream name taken by a concurrent create).
pub fn is_duplicate(e: &anyhow::Error) -> bool {
    e.downcast_ref::<code_sql::Error>().is_some_and(|e| e.is_unique_violation())
}

enum WriteError {
    Db(code_sql::Error),
    Fenced,
}

impl From<code_sql::Error> for WriteError {
    fn from(e: code_sql::Error) -> Self {
        WriteError::Db(e)
    }
}

pub struct Store {
    db: Db,
    /// The fleet: writes for a stream are fenced on this node's tenure.
    fencing: bool,
    /// `stream id → generation` of the streams this node has claimed.
    tenures: Mutex<HashMap<String, i64>>,
}

/// Every table, in SQLite's dialect (`code-sql` translates it for Postgres). Created if missing,
/// so a `stream.db` from before keeps its data. Rows that belong together are deleted together
/// in one write (no foreign keys: the same code on both backends).
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS streams (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, region TEXT NOT NULL, created_at INTEGER NOT NULL,
  settings TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS credentials (
  username TEXT PRIMARY KEY, stream_id TEXT NOT NULL,
  label TEXT NOT NULL, created_at INTEGER NOT NULL, salt BLOB NOT NULL, iterations INTEGER NOT NULL,
  stored_256 BLOB NOT NULL, server_256 BLOB NOT NULL, stored_512 BLOB NOT NULL, server_512 BLOB NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS topics (
  id TEXT PRIMARY KEY, stream_id TEXT NOT NULL,
  name TEXT NOT NULL, partitions INTEGER NOT NULL, configs TEXT NOT NULL, created_at INTEGER NOT NULL,
  UNIQUE (stream_id, name)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS partitions (
  topic_id TEXT NOT NULL, partition INTEGER NOT NULL,
  log_start INTEGER NOT NULL, PRIMARY KEY (topic_id, partition)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS chunks (
  topic_id TEXT NOT NULL, partition INTEGER NOT NULL,
  first INTEGER NOT NULL, last INTEGER NOT NULL, max_ts INTEGER NOT NULL, bytes INTEGER NOT NULL,
  key TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (topic_id, partition, first)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS chunks_key ON chunks (key);
CREATE TABLE IF NOT EXISTS aborted_txns (
  topic_id TEXT NOT NULL, partition INTEGER NOT NULL,
  producer_id INTEGER NOT NULL, first INTEGER NOT NULL, last INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS aborted_txns_partition ON aborted_txns (topic_id, partition, last);
CREATE TABLE IF NOT EXISTS offsets (
  stream_id TEXT NOT NULL, group_id TEXT NOT NULL,
  topic TEXT NOT NULL, partition INTEGER NOT NULL, "offset" INTEGER NOT NULL, leader_epoch INTEGER NOT NULL,
  metadata TEXT, committed_at INTEGER NOT NULL, PRIMARY KEY (stream_id, group_id, topic, partition)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS groups (
  stream_id TEXT NOT NULL, group_id TEXT NOT NULL,
  protocol_type TEXT NOT NULL, generation INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY (stream_id, group_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS txns (
  stream_id TEXT NOT NULL, txn_id TEXT NOT NULL,
  producer_id INTEGER NOT NULL, epoch INTEGER NOT NULL, state TEXT NOT NULL, timeout_ms INTEGER NOT NULL,
  partitions TEXT NOT NULL, groups TEXT NOT NULL, started_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY (stream_id, txn_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS txn_offsets (
  stream_id TEXT NOT NULL, txn_id TEXT NOT NULL, group_id TEXT NOT NULL,
  topic TEXT NOT NULL, partition INTEGER NOT NULL, "offset" INTEGER NOT NULL, leader_epoch INTEGER NOT NULL,
  metadata TEXT, committed_at INTEGER NOT NULL, started_at INTEGER NOT NULL,
  PRIMARY KEY (stream_id, txn_id, group_id, topic, partition)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS txn_offsets_group ON txn_offsets (stream_id, group_id);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS usage (
  stream_id TEXT NOT NULL, hour INTEGER NOT NULL,
  bytes_in INTEGER NOT NULL, bytes_out INTEGER NOT NULL, records_in INTEGER NOT NULL,
  requests INTEGER NOT NULL, puts INTEGER NOT NULL, gets INTEGER NOT NULL, PRIMARY KEY (stream_id, hour)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS storage_samples (
  stream_id TEXT NOT NULL, at INTEGER NOT NULL,
  local_bytes INTEGER NOT NULL, remote_bytes INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS storage_samples_stream ON storage_samples (stream_id, at);
CREATE TABLE IF NOT EXISTS stream_owners (
  stream_id TEXT PRIMARY KEY, generation INTEGER NOT NULL, node TEXT NOT NULL, claimed_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS branches (
  stream_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, created_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS wal (
  stream_id TEXT NOT NULL, seq INTEGER NOT NULL, key TEXT NOT NULL, ends TEXT NOT NULL,
  bytes INTEGER NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (stream_id, seq)
) WITHOUT ROWID;
"#;

/// The tables keyed by `stream_id` that a stream's deletion empties.
const STREAM_TABLES: &[&str] = &["topics", "credentials", "offsets", "groups", "txns", "txn_offsets", "usage", "storage_samples", "wal", "stream_owners", "branches"];
/// The tables keyed by `topic_id`.
const TOPIC_TABLES: &[&str] = &["partitions", "chunks", "aborted_txns"];

type Res<T> = code_sql::Result<T>;

fn stream_row(r: &Row) -> Res<StreamRow> {
    let settings: String = r.get(4)?;
    Ok(StreamRow { id: r.get(0)?, name: r.get(1)?, region: r.get(2)?, created_at: r.get(3)?, settings: serde_json::from_str(&settings).unwrap_or_default() })
}

fn credential_row(r: &Row) -> Res<Credential> {
    Ok(Credential {
        username: r.get(0)?,
        stream_id: r.get(1)?,
        label: r.get(2)?,
        created_at: r.get(3)?,
        salt: r.get(4)?,
        iterations: r.get(5)?,
        keys: ScramKeys { stored_256: r.get(6)?, server_256: r.get(7)?, stored_512: r.get(8)?, server_512: r.get(9)? },
    })
}

fn uuid_col(r: &Row, i: usize) -> Res<Uuid> {
    let s: String = r.get(i)?;
    Uuid::parse_str(&s).map_err(|e| code_sql::Error::Conversion(format!("column {i}: {e}")))
}

fn topic_row(r: &Row) -> Res<TopicRow> {
    let configs: String = r.get(4)?;
    Ok(TopicRow {
        id: uuid_col(r, 0)?,
        stream_id: r.get(1)?,
        name: r.get(2)?,
        partitions: r.get(3)?,
        configs: serde_json::from_str(&configs).unwrap_or_default(),
        created_at: r.get(5)?,
    })
}

fn txn_row(r: &Row) -> Res<TxnRow> {
    let partitions: String = r.get(6)?;
    let groups: String = r.get(7)?;
    let (updated_at, kept_at): (i64, Option<i64>) = (r.get(9)?, r.get(10)?);
    Ok(TxnRow {
        stream_id: r.get(0)?,
        txn_id: r.get(1)?,
        producer_id: r.get(2)?,
        epoch: r.get(3)?,
        state: r.get(4)?,
        timeout_ms: r.get(5)?,
        partitions: serde_json::from_str(&partitions).unwrap_or_default(),
        groups: serde_json::from_str(&groups).unwrap_or_default(),
        started_at: r.get(8)?,
        updated_at,
        offsets_missing: kept_at != Some(updated_at),
    })
}

fn offset_row(r: &Row, at: usize) -> Res<OffsetRow> {
    Ok(OffsetRow {
        topic: r.get(at)?,
        partition: r.get(at + 1)?,
        offset: r.get(at + 2)?,
        leader_epoch: r.get(at + 3)?,
        metadata: r.get(at + 4)?,
        committed_at: r.get(at + 5)?,
    })
}

type WalEnds = Vec<(String, i32, i64, i64)>;

fn wal_row(r: &Row) -> Res<WalRow> {
    let ends: String = r.get(2)?;
    let ends: WalEnds = serde_json::from_str(&ends).map_err(|e| code_sql::Error::Conversion(format!("wal ends: {e}")))?;
    let ends = ends
        .into_iter()
        .map(|(t, p, f, e)| Uuid::parse_str(&t).map(|t| (t, p, f, e)).map_err(|e| code_sql::Error::Conversion(format!("wal topic: {e}"))))
        .collect::<Res<_>>()?;
    Ok(WalRow { seq: r.get(0)?, key: r.get(1)?, ends, bytes: r.get(3)?, created_at: r.get(4)? })
}

fn chunk_of(r: &Row) -> Res<Chunk> {
    Ok(Chunk { first: r.get(0)?, last: r.get(1)?, max_timestamp: r.get(2)?, bytes: r.get::<_, i64>(3)? as u64, key: r.get(4)? })
}

const STREAM_COLS: &str = "id, name, region, created_at, settings";
const CREDENTIAL_COLS: &str = "username, stream_id, label, created_at, salt, iterations, stored_256, server_256, stored_512, server_512";
const TOPIC_COLS: &str = "id, stream_id, name, partitions, configs, created_at";
/// `kept_at` is `updated_at` again, written only by servers that keep a transaction's offsets in
/// `txn_offsets`: where the two differ, a server from before wrote the row last.
const TXN_COLS: &str = "stream_id, txn_id, producer_id, epoch, state, timeout_ms, partitions, groups, started_at, updated_at, kept_at";
const OFFSET_COLS: &str = r#"topic, partition, "offset", leader_epoch, metadata, committed_at"#;
const LAST_OFFSET_WINS: &str = r#"ON CONFLICT (stream_id, group_id, topic, partition) DO UPDATE SET
       "offset" = excluded."offset", leader_epoch = excluded.leader_epoch,
       metadata = excluded.metadata, committed_at = excluded.committed_at"#;
/// What one transaction may have waiting in `txn_offsets`: offsets, and characters of metadata.
const MAX_TXN_OFFSETS: (i64, i64) = (100_000, 16 << 20);
const UPSERT_CHUNK: &str = "INSERT INTO chunks (topic_id, partition, first, last, max_ts, bytes, key, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
     ON CONFLICT (topic_id, partition, first) DO UPDATE SET last = excluded.last, max_ts = excluded.max_ts,
       bytes = excluded.bytes, key = excluded.key, created_at = excluded.created_at";
const DELETE_CHUNK: &str = "DELETE FROM chunks WHERE topic_id = ?1 AND partition = ?2 AND first = ?3 AND key = ?4";

/// Delete the rows of these chunks of a partition; returns the keys of those there were.
fn delete_chunk_rows(c: &Conn<'_>, topic: &str, partition: i32, chunks: &[Chunk]) -> Res<Vec<String>> {
    let mut keys = Vec::with_capacity(chunks.len());
    for ch in chunks {
        if c.execute(DELETE_CHUNK, params![topic, partition, ch.first, ch.key])? > 0 {
            keys.push(ch.key.clone());
        }
    }
    Ok(keys)
}

/// Of `keys` (of rows just deleted), those no chunk row references: their objects may go.
fn unreferenced(c: &Conn<'_>, keys: Vec<String>) -> Res<Vec<String>> {
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let used: Option<i64> = c.query_row("SELECT 1 FROM chunks WHERE key = ?1 LIMIT 1", [&k], |r| r.get(0)).optional()?;
        if used.is_none() {
            out.push(k);
        }
    }
    Ok(out)
}

/// Delete everything of a topic's partitions; returns the keys of its chunk rows.
fn delete_topic_rows(c: &Conn<'_>, topic: &str) -> Res<Vec<String>> {
    let keys = c.query("SELECT key FROM chunks WHERE topic_id = ?1", [topic], |r| r.get(0))?;
    for table in TOPIC_TABLES {
        c.execute(&format!("DELETE FROM {table} WHERE topic_id = ?1"), [topic])?;
    }
    Ok(keys)
}

/// Where a branch cuts one of the parent's partitions ([`stream_log::BranchPoint`]).
#[derive(Clone, Debug)]
pub struct Cut {
    pub log_start: i64,
    /// One past the last offset the branch gets.
    pub end: i64,
    /// `(producer id, first offset)` of the transactions open at the cut: aborted in the branch.
    pub open_txns: Vec<(i64, i64)>,
}

/// A stream's bytes in object storage: everything it reads, and what's its own (it wrote it,
/// or no other stream references it any more). The rest is shared with a parent or branch.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
pub struct RemoteBytes {
    pub remote_bytes: i64,
    pub own_bytes: i64,
    pub shared_bytes: i64,
}

fn insert_credential(c: &Conn<'_>, k: &Credential) -> Res<()> {
    c.execute(
        &format!("INSERT INTO credentials ({CREDENTIAL_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"),
        params![k.username, k.stream_id, k.label, k.created_at, k.salt, k.iterations, k.keys.stored_256, k.keys.server_256, k.keys.stored_512, k.keys.server_512],
    )
    .map(drop)
}

fn save_txn(c: &Conn<'_>, t: &TxnRow) -> Res<()> {
    c.execute(
        &format!(
            "INSERT INTO txns ({TXN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
             ON CONFLICT (stream_id, txn_id) DO UPDATE SET producer_id = excluded.producer_id, epoch = excluded.epoch,
               state = excluded.state, timeout_ms = excluded.timeout_ms, partitions = excluded.partitions,
               groups = excluded.groups, started_at = excluded.started_at, updated_at = excluded.updated_at, kept_at = excluded.kept_at"
        ),
        params![t.stream_id, t.txn_id, t.producer_id, t.epoch, t.state, t.timeout_ms, json(&t.partitions), json(&t.groups), t.started_at, t.updated_at],
    )
    .map(drop)
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("serialisable")
}

impl Store {
    /// The catalog of one node: SQLite at `path` (a `stream.db` from before keeps its data). In
    /// tests with `ROLL_CODE_TEST_DATABASE` set, a fresh Postgres schema instead.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        let db = Db::open_or_test(&code_sql::Target::Sqlite(path.to_path_buf()), "streams")?;
        Self::on(db, false)
    }

    /// The catalog on `db`. `fencing`: the fleet, where writes for a stream check this node's
    /// tenure ([`Store::claim`]).
    pub fn on(db: Db, fencing: bool) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        db.add_column("txns", "kept_at", "INTEGER")?;
        Ok(Self { db, fencing, tenures: Mutex::new(HashMap::new()) })
    }

    /// Unfenced write.
    fn write<T>(&self, mut f: impl FnMut(&Conn<'_>) -> Res<T>) -> anyhow::Result<T> {
        Ok(self.db.write(|c| f(c))?)
    }

    /// A write that belongs to `stream`: on the fleet, one transaction that first checks this
    /// node's tenure is still the stream's ([`Fenced`] otherwise, and the tenure ends).
    fn fenced<T>(&self, stream: &str, f: impl FnMut(&Conn<'_>) -> Res<T>) -> anyhow::Result<T> {
        self.fenced_by(stream, self.tenure(stream), f)
    }

    /// The same for work that takes a while: `tenure` is the one it began under. This node may have
    /// lost the stream since, and have it again.
    fn fenced_by<T>(&self, stream: &str, tenure: Option<i64>, mut f: impl FnMut(&Conn<'_>) -> Res<T>) -> anyhow::Result<T> {
        let tenure = match self.fencing {
            true => Some(tenure.ok_or_else(|| Fenced(stream.to_string()))?),
            false => None,
        };
        let r = self.db.write(|c| -> Result<T, WriteError> {
            if let Some(g) = tenure {
                let current: Option<i64> = c.query_row("SELECT generation FROM stream_owners WHERE stream_id = ?1", [stream], |r| r.get(0)).optional()?;
                if current != Some(g) {
                    return Err(WriteError::Fenced);
                }
            }
            Ok(f(c)?)
        });
        match r {
            Ok(v) => Ok(v),
            Err(WriteError::Fenced) => {
                let mut tenures = self.tenures.lock().unwrap();
                if tenures.get(stream).copied() == tenure {
                    tenures.remove(stream);
                }
                Err(Fenced(stream.to_string()).into())
            }
            Err(WriteError::Db(e)) => Err(e.into()),
        }
    }

    fn read<T>(&self, mut f: impl FnMut(&Conn<'_>) -> Res<T>) -> anyhow::Result<T> {
        Ok(self.db.read(|c| f(c))?)
    }

    // ── owners ──

    /// Become `stream`'s owner: bump its generation, which fences every write of the previous
    /// owner from now on. Returns this tenure's generation.
    ///
    /// Whatever that owner writes at the same moment is there when this returns, or never will be:
    /// this reads what [`Store::fenced`] writes there, and that reads what this writes, so only one
    /// of them can commit as it is.
    pub fn claim(&self, stream: &str, node: &str) -> anyhow::Result<i64> {
        let g: i64 = self.write(|c| {
            for newest in ["MAX(seq) FROM wal", "MAX(created_at) FROM topics", "MAX(updated_at) FROM txns"] {
                c.query_row(&format!("SELECT {newest} WHERE stream_id = ?1"), [stream], |r| r.get::<_, Option<i64>>(0))?;
            }
            c.query_row(
                "INSERT INTO stream_owners (stream_id, generation, node, claimed_at) VALUES (?1, 1, ?2, ?3)
                 ON CONFLICT (stream_id) DO UPDATE SET generation = stream_owners.generation + 1, node = excluded.node,
                   claimed_at = excluded.claimed_at
                 RETURNING generation",
                params![stream, node, code_sql::now_ms()],
                |r| r.get(0),
            )
        })?;
        self.tenures.lock().unwrap().insert(stream.to_string(), g);
        Ok(g)
    }

    /// This node's tenure of `stream`, if it holds one.
    pub fn tenure(&self, stream: &str) -> Option<i64> {
        self.tenures.lock().unwrap().get(stream).copied()
    }

    /// Stop writing for `stream` (its lease is gone).
    pub fn end_tenure(&self, stream: &str) {
        self.tenures.lock().unwrap().remove(stream);
    }

    // ── streams ──

    pub fn insert_stream(&self, s: &StreamRow) -> anyhow::Result<()> {
        self.write(|c| {
            c.execute(&format!("INSERT INTO streams ({STREAM_COLS}) VALUES (?1, ?2, ?3, ?4, ?5)"), params![s.id, s.name, s.region, s.created_at, json(&s.settings)])
                .map(drop)
        })
    }

    pub fn streams(&self) -> anyhow::Result<Vec<StreamRow>> {
        self.read(|c| c.query(&format!("SELECT {STREAM_COLS} FROM streams ORDER BY created_at"), (), stream_row))
    }

    /// A stream by id or name.
    pub fn stream(&self, key: &str) -> anyhow::Result<Option<StreamRow>> {
        self.read(|c| c.query_row(&format!("SELECT {STREAM_COLS} FROM streams WHERE id = ?1 OR name = ?1"), [key], stream_row).optional())
    }

    pub fn update_settings(&self, id: &str, settings: &Settings) -> anyhow::Result<()> {
        self.fenced(id, |c| c.execute("UPDATE streams SET settings = ?2 WHERE id = ?1", params![id, json(settings)]).map(drop))
    }

    /// Delete a stream and everything that belongs to it. Returns the keys of its chunks no
    /// other stream references (the objects to delete).
    pub fn delete_stream(&self, id: &str) -> anyhow::Result<Vec<String>> {
        let free = self.fenced(id, |c| {
            let mut keys = vec![];
            for t in c.query("SELECT id FROM topics WHERE stream_id = ?1", [id], |r| r.get::<_, String>(0))? {
                keys.extend(delete_topic_rows(c, &t)?);
            }
            for table in STREAM_TABLES {
                c.execute(&format!("DELETE FROM {table} WHERE stream_id = ?1"), [id])?;
            }
            c.execute("DELETE FROM streams WHERE id = ?1", [id])?;
            unreferenced(c, keys)
        })?;
        self.end_tenure(id);
        Ok(free)
    }

    /// Copy `parent` into a new stream `child` (with its first key `cred`), sharing its chunks:
    /// topics (new ids, same names, partitions and configs), each partition's log start, chunk
    /// rows below its [`Cut`] (the parent's object keys), aborted transactions (and the ones
    /// open at the cut, as aborted), and committed group offsets (never past the branch's end).
    /// One transaction, fenced on the parent. `None` if the parent is gone.
    pub fn branch_stream(&self, parent: &str, child: &StreamRow, cred: &Credential, cuts: &HashMap<(Uuid, i32), Cut>, now: i64) -> anyhow::Result<Option<Vec<TopicRow>>> {
        self.fenced(parent, |c| {
            if c.query_row("SELECT 1 FROM streams WHERE id = ?1", [parent], |r| r.get::<_, i64>(0)).optional()?.is_none() {
                return Ok(None);
            }
            c.execute(&format!("INSERT INTO streams ({STREAM_COLS}) VALUES (?1, ?2, ?3, ?4, ?5)"), params![child.id, child.name, child.region, child.created_at, json(&child.settings)])?;
            insert_credential(c, cred)?;
            c.execute("INSERT INTO branches (stream_id, parent_id, created_at) VALUES (?1, ?2, ?3)", params![child.id, parent, now])?;
            let mut topics = vec![];
            // `(topic name, partition) → (log start, end)` in the branch.
            let mut ranges: HashMap<(String, i32), (i64, i64)> = HashMap::new();
            for t in c.query(&format!("SELECT {TOPIC_COLS} FROM topics WHERE stream_id = ?1 ORDER BY created_at, name"), [parent], topic_row)? {
                let row = TopicRow { id: crate::ids::new_uuid(), stream_id: child.id.clone(), name: t.name.clone(), partitions: t.partitions, configs: t.configs.clone(), created_at: now };
                c.execute(
                    &format!("INSERT INTO topics ({TOPIC_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"),
                    params![row.id.to_string(), row.stream_id, row.name, row.partitions, json(&row.configs), row.created_at],
                )?;
                let (from, to) = (t.id.to_string(), row.id.to_string());
                for p in 0..t.partitions {
                    // A partition the cut doesn't know (added since) starts empty.
                    let Some(cut) = cuts.get(&(t.id, p)) else { continue };
                    let catalog_start: i64 =
                        c.query_row("SELECT log_start FROM partitions WHERE topic_id = ?1 AND partition = ?2", params![from, p], |r| r.get(0)).optional()?.unwrap_or(0);
                    let start = cut.log_start.max(catalog_start).min(cut.end);
                    c.execute("INSERT INTO partitions (topic_id, partition, log_start) VALUES (?1, ?2, ?3)", params![to, p, start])?;
                    c.execute(
                        "INSERT INTO chunks (topic_id, partition, first, last, max_ts, bytes, key, created_at)
                         SELECT ?1, partition, first, last, max_ts, bytes, key, ?2 FROM chunks
                         WHERE topic_id = ?3 AND partition = ?4 AND last < ?5 AND last >= ?6",
                        params![to, now, from, p, cut.end, start],
                    )?;
                    c.execute(
                        "INSERT INTO aborted_txns (topic_id, partition, producer_id, first, last)
                         SELECT ?1, partition, producer_id, first, CASE WHEN last > ?4 THEN ?4 ELSE last END FROM aborted_txns
                         WHERE topic_id = ?2 AND partition = ?3 AND first < ?4 AND last >= ?5",
                        params![to, from, p, cut.end, start],
                    )?;
                    // `last` is where the abort marker would be: the branch's end. (Above, too, if it's after the cut.)
                    for &(producer, first) in &cut.open_txns {
                        if first < cut.end {
                            c.execute(
                                "INSERT INTO aborted_txns (topic_id, partition, producer_id, first, last) VALUES (?1, ?2, ?3, ?4, ?5)",
                                params![to, p, producer, first.max(start), cut.end],
                            )?;
                        }
                    }
                    ranges.insert((t.name.clone(), p), (start, cut.end));
                }
                topics.push(row);
            }
            let offsets = c.query(&format!("SELECT group_id, {OFFSET_COLS} FROM offsets WHERE stream_id = ?1"), [parent], |r| Ok((r.get::<_, String>(0)?, offset_row(r, 1)?)))?;
            for (group, o) in offsets {
                let Some(&(_, end)) = ranges.get(&(o.topic.clone(), o.partition)) else { continue };
                c.execute(
                    &format!(r#"INSERT INTO offsets (stream_id, group_id, {OFFSET_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"#),
                    params![child.id, group, o.topic, o.partition, o.offset.min(end), o.leader_epoch, o.metadata, o.committed_at],
                )?;
            }
            c.execute(
                "INSERT INTO groups (stream_id, group_id, protocol_type, generation, updated_at)
                 SELECT ?1, group_id, protocol_type, generation, updated_at FROM groups WHERE stream_id = ?2",
                params![child.id, parent],
            )?;
            Ok(Some(topics))
        })
    }

    /// The stream `stream` was branched from, and when: `(parent id, created at)`.
    pub fn branch_of(&self, stream: &str) -> anyhow::Result<Option<(String, i64)>> {
        self.read(|c| c.query_row("SELECT parent_id, created_at FROM branches WHERE stream_id = ?1", [stream], |r| Ok((r.get(0)?, r.get(1)?))).optional())
    }

    /// Every stream that is a branch.
    pub fn branches(&self) -> anyhow::Result<Vec<String>> {
        self.read(|c| c.query("SELECT stream_id FROM branches", (), |r| r.get(0)))
    }

    // ── credentials ──

    pub fn insert_credential(&self, k: &Credential) -> anyhow::Result<()> {
        self.write(|c| insert_credential(c, k))
    }

    pub fn credential(&self, username: &str) -> anyhow::Result<Option<Credential>> {
        self.read(|c| c.query_row(&format!("SELECT {CREDENTIAL_COLS} FROM credentials WHERE username = ?1"), [username], credential_row).optional())
    }

    pub fn credentials(&self, stream_id: &str) -> anyhow::Result<Vec<Credential>> {
        self.read(|c| c.query(&format!("SELECT {CREDENTIAL_COLS} FROM credentials WHERE stream_id = ?1 ORDER BY created_at"), [stream_id], credential_row))
    }

    pub fn delete_credential(&self, stream_id: &str, username: &str) -> anyhow::Result<bool> {
        self.write(|c| c.execute("DELETE FROM credentials WHERE stream_id = ?1 AND username = ?2", [stream_id, username]).map(|n| n > 0))
    }

    // ── topics ──

    pub fn insert_topic(&self, t: &TopicRow) -> anyhow::Result<()> {
        self.fenced(&t.stream_id, |c| {
            c.execute(
                &format!("INSERT INTO topics ({TOPIC_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6)"),
                params![t.id.to_string(), t.stream_id, t.name, t.partitions, json(&t.configs), t.created_at],
            )
            .map(drop)
        })
    }

    pub fn topics(&self) -> anyhow::Result<Vec<TopicRow>> {
        self.read(|c| c.query(&format!("SELECT {TOPIC_COLS} FROM topics ORDER BY created_at, name"), (), topic_row))
    }

    pub fn topics_of(&self, stream: &str) -> anyhow::Result<Vec<TopicRow>> {
        self.read(|c| c.query(&format!("SELECT {TOPIC_COLS} FROM topics WHERE stream_id = ?1 ORDER BY created_at, name"), [stream], topic_row))
    }

    pub fn set_partitions(&self, stream: &str, topic: &Uuid, partitions: i32) -> anyhow::Result<()> {
        self.fenced(stream, |c| c.execute("UPDATE topics SET partitions = ?2 WHERE id = ?1", params![topic.to_string(), partitions]).map(drop))
    }

    pub fn set_configs(&self, stream: &str, topic: &Uuid, configs: &BTreeMap<String, String>) -> anyhow::Result<()> {
        self.fenced(stream, |c| c.execute("UPDATE topics SET configs = ?2 WHERE id = ?1", params![topic.to_string(), json(configs)]).map(drop))
    }

    /// Delete a topic, its partitions' state and its committed offsets. Returns the keys of its
    /// chunks no other stream references (the objects to delete).
    pub fn delete_topic(&self, stream: &str, topic: &Uuid, name: &str) -> anyhow::Result<Vec<String>> {
        let id = topic.to_string();
        self.fenced(stream, |c| {
            let keys = delete_topic_rows(c, &id)?;
            c.execute("DELETE FROM offsets WHERE stream_id = ?1 AND topic = ?2", [stream, name])?;
            c.execute("DELETE FROM txn_offsets WHERE stream_id = ?1 AND topic = ?2", [stream, name])?;
            c.execute("DELETE FROM topics WHERE id = ?1", [&id])?;
            unreferenced(c, keys)
        })
    }

    // ── partition state ──

    pub fn log_start(&self, topic: &Uuid, partition: i32) -> anyhow::Result<i64> {
        self.read(|c| {
            c.query_row("SELECT log_start FROM partitions WHERE topic_id = ?1 AND partition = ?2", params![topic.to_string(), partition], |r| r.get(0))
                .optional()
                .map(|v| v.unwrap_or(0))
        })
    }

    pub fn set_log_start(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, log_start: i64) -> anyhow::Result<()> {
        let id = topic.to_string();
        self.fenced_by(stream, tenure, |c| {
            c.execute(
                "INSERT INTO partitions (topic_id, partition, log_start) VALUES (?1, ?2, ?3)
                 ON CONFLICT (topic_id, partition) DO UPDATE SET log_start =
                   CASE WHEN excluded.log_start > partitions.log_start THEN excluded.log_start ELSE partitions.log_start END",
                params![id, partition, log_start],
            )?;
            c.execute("DELETE FROM aborted_txns WHERE topic_id = ?1 AND partition = ?2 AND last < ?3", params![id, partition, log_start]).map(drop)
        })
    }

    pub fn chunks(&self, topic: &Uuid, partition: i32) -> anyhow::Result<Vec<Chunk>> {
        self.read(|c| c.query("SELECT first, last, max_ts, bytes, key FROM chunks WHERE topic_id = ?1 AND partition = ?2 ORDER BY first", params![topic.to_string(), partition], chunk_of))
    }

    /// One past the last offset object storage has of a partition, if it has any.
    pub fn uploaded_end(&self, topic: &Uuid, partition: i32) -> anyhow::Result<Option<i64>> {
        let last: Option<i64> =
            self.read(|c| c.query_row("SELECT MAX(last) FROM chunks WHERE topic_id = ?1 AND partition = ?2", params![topic.to_string(), partition], |r| r.get(0)))?;
        Ok(last.map(|l| l + 1))
    }

    /// The partitions of `stream` that have data in object storage.
    pub fn partitions_with_chunks(&self, stream: &str) -> anyhow::Result<Vec<(Uuid, i32)>> {
        self.read(|c| {
            c.query("SELECT DISTINCT c.topic_id, c.partition FROM chunks c JOIN topics t ON t.id = c.topic_id WHERE t.stream_id = ?1", [stream], |r| {
                Ok((uuid_col(r, 0)?, r.get(1)?))
            })
        })
    }

    /// Record a chunk uploaded under `tenure`. `false`: there is no such topic any more, and nothing is
    /// stored.
    pub fn insert_chunk(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, ch: &Chunk, now: i64) -> anyhow::Result<bool> {
        let id = topic.to_string();
        self.fenced_by(stream, tenure, |c| {
            if c.query_row("SELECT 1 FROM topics WHERE id = ?1", [&id], |_| Ok(())).optional()?.is_none() {
                return Ok(false);
            }
            c.execute(UPSERT_CHUNK, params![id, partition, ch.first, ch.last, ch.max_timestamp, ch.bytes as i64, ch.key, now]).map(|_| true)
        })
    }

    /// Replace `old`, neighbours in order, with `added`, atomically (compaction, begun under `tenure`).
    /// Returns the replaced keys no other stream references (the objects to delete). `None`, and
    /// nothing is written, if these aren't the chunks there are from the first of them to the last.
    #[allow(clippy::too_many_arguments)]
    pub fn replace_chunks(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, old: &[Chunk], added: &[Chunk], now: i64) -> anyhow::Result<Option<Vec<String>>> {
        let id = topic.to_string();
        let (Some(from), Some(to)) = (old.first(), old.last()) else { return Ok(None) };
        self.fenced_by(stream, tenure, |c| {
            let there: Vec<String> =
                c.query("SELECT key FROM chunks WHERE topic_id = ?1 AND partition = ?2 AND first >= ?3 AND first <= ?4 ORDER BY first", params![id, partition, from.first, to.last], |r| r.get(0))?;
            if !there.iter().eq(old.iter().map(|ch| &ch.key)) {
                return Ok(None);
            }
            let keys = delete_chunk_rows(c, &id, partition, old)?;
            for ch in added {
                c.execute(UPSERT_CHUNK, params![id, partition, ch.first, ch.last, ch.max_timestamp, ch.bytes as i64, ch.key, now])?;
            }
            unreferenced(c, keys).map(Some)
        })
    }

    /// Delete `chunks` (retention). Returns the keys no other stream references (the objects to delete).
    pub fn delete_chunks(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, chunks: &[Chunk]) -> anyhow::Result<Vec<String>> {
        let id = topic.to_string();
        self.fenced_by(stream, tenure, |c| {
            let keys = delete_chunk_rows(c, &id, partition, chunks)?;
            unreferenced(c, keys)
        })
    }

    /// Of `keys`, the ones some chunk row references.
    pub fn referenced(&self, keys: &[String]) -> anyhow::Result<std::collections::HashSet<String>> {
        self.read(|c| {
            let mut out = std::collections::HashSet::new();
            for k in keys {
                if c.query_row("SELECT 1 FROM chunks WHERE key = ?1 LIMIT 1", [k], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                    out.insert(k.clone());
                }
            }
            Ok(out)
        })
    }

    /// `stream`'s bytes in object storage, split into its own and shared ([`RemoteBytes`]).
    pub fn remote_bytes_of(&self, stream: &str) -> anyhow::Result<RemoteBytes> {
        let prefix = crate::config::stream_prefix(stream);
        let rows: Vec<(String, i64, i64)> = self.read(|c| {
            c.query(
                "SELECT c.key, c.bytes, (SELECT COUNT(*) FROM chunks o WHERE o.key = c.key) FROM chunks c JOIN topics t ON t.id = c.topic_id WHERE t.stream_id = ?1",
                [stream],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })?;
        let mut b = RemoteBytes::default();
        for (key, bytes, refs) in rows {
            b.remote_bytes += bytes;
            if key.starts_with(&prefix) || refs <= 1 {
                b.own_bytes += bytes;
            }
        }
        b.shared_bytes = b.remote_bytes - b.own_bytes;
        Ok(b)
    }

    /// Bytes in object storage per stream.
    pub fn remote_bytes(&self) -> anyhow::Result<BTreeMap<String, i64>> {
        let rows: Vec<(String, i64)> = self.read(|c| {
            c.query(
                "SELECT t.stream_id, CAST(COALESCE(SUM(c.bytes), 0) AS BIGINT) FROM chunks c JOIN topics t ON t.id = c.topic_id GROUP BY t.stream_id",
                (),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })?;
        Ok(rows.into_iter().collect())
    }

    pub fn aborted(&self, topic: &Uuid, partition: i32) -> anyhow::Result<Vec<AbortedTxn>> {
        self.read(|c| {
            c.query(
                "SELECT producer_id, first, last FROM aborted_txns WHERE topic_id = ?1 AND partition = ?2 ORDER BY first",
                params![topic.to_string(), partition],
                |r| Ok(AbortedTxn { producer_id: r.get(0)?, first_offset: r.get(1)?, last_offset: r.get(2)? }),
            )
        })
    }

    /// `ended`: its marker was written just now, so no other range that begins there is right.
    pub fn insert_aborted(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, a: &AbortedTxn, ended: bool) -> anyhow::Result<()> {
        let id = topic.to_string();
        self.fenced_by(stream, tenure, |c| {
            if ended {
                c.execute(
                    "DELETE FROM aborted_txns WHERE topic_id = ?1 AND partition = ?2 AND producer_id = ?3 AND first = ?4 AND last <> ?5",
                    params![id, partition, a.producer_id, a.first_offset, a.last_offset],
                )?;
            }
            let there = "SELECT 1 FROM aborted_txns WHERE topic_id = ?1 AND partition = ?2 AND last = ?3 AND producer_id = ?4";
            if c.query_row(there, params![id, partition, a.last_offset, a.producer_id], |_| Ok(())).optional()?.is_some() {
                return Ok(());
            }
            c.execute("INSERT INTO aborted_txns (topic_id, partition, producer_id, first, last) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, partition, a.producer_id, a.first_offset, a.last_offset])
                .map(drop)
        })
    }

    /// What a log that was just read has in place of some of its rows ([`stream_log::Log::settle_aborted`]).
    pub fn change_aborted(&self, stream: &str, tenure: Option<i64>, topic: &Uuid, partition: i32, gone: &[AbortedTxn], new: &[AbortedTxn]) -> anyhow::Result<()> {
        let id = topic.to_string();
        self.fenced_by(stream, tenure, |c| {
            for a in gone {
                c.execute(
                    "DELETE FROM aborted_txns WHERE topic_id = ?1 AND partition = ?2 AND producer_id = ?3 AND first = ?4 AND last = ?5",
                    params![id, partition, a.producer_id, a.first_offset, a.last_offset],
                )?;
            }
            for a in new {
                c.execute("INSERT INTO aborted_txns (topic_id, partition, producer_id, first, last) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, partition, a.producer_id, a.first_offset, a.last_offset])?;
            }
            Ok(())
        })
    }

    /// The partitions of a stream with an aborted range that goes past what's stored of them
    /// ([`Store::stored_ends`]).
    pub fn aborted_past_end(&self, stream: &str) -> anyhow::Result<Vec<(Uuid, i32)>> {
        let rows: Vec<(Uuid, i32, i64)> = self.read(|c| {
            c.query(
                "SELECT a.topic_id, a.partition, MAX(a.last) FROM aborted_txns a JOIN topics t ON t.id = a.topic_id WHERE t.stream_id = ?1 GROUP BY a.topic_id, a.partition",
                [stream],
                |r| Ok((uuid_col(r, 0)?, r.get(1)?, r.get(2)?)),
            )
        })?;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        let ends = self.stored_ends(stream)?;
        Ok(rows.into_iter().filter(|(t, p, last)| ends.get(&(*t, *p)).is_none_or(|end| last > end)).map(|(t, p, _)| (t, p)).collect())
    }

    // ── offsets ──

    /// Under the tenure the request began in: an earlier one's positions may be behind by now.
    pub fn commit_offsets(&self, stream: &str, tenure: Option<i64>, group: &str, rows: &[OffsetRow]) -> anyhow::Result<()> {
        self.fenced_by(stream, tenure, |c| {
            for r in rows {
                c.execute(
                    &format!("INSERT INTO offsets (stream_id, group_id, {OFFSET_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) {LAST_OFFSET_WINS}"),
                    params![stream, group, r.topic, r.partition, r.offset, r.leader_epoch, r.metadata, r.committed_at],
                )?;
            }
            Ok(())
        })
    }

    pub fn offsets(&self, stream: &str, group: &str) -> anyhow::Result<Vec<OffsetRow>> {
        self.read(|c| c.query(&format!("SELECT {OFFSET_COLS} FROM offsets WHERE stream_id = ?1 AND group_id = ?2 ORDER BY topic, partition"), [stream, group], |r| offset_row(r, 0)))
    }

    /// All offsets of a stream as `(group, row)`.
    pub fn all_offsets(&self, stream: &str) -> anyhow::Result<Vec<(String, OffsetRow)>> {
        self.read(|c| {
            c.query(&format!("SELECT group_id, {OFFSET_COLS} FROM offsets WHERE stream_id = ?1 ORDER BY group_id, topic, partition"), [stream], |r| Ok((r.get(0)?, offset_row(r, 1)?)))
        })
    }

    pub fn offset_groups(&self, stream: &str) -> anyhow::Result<Vec<String>> {
        self.read(|c| c.query("SELECT group_id FROM offsets WHERE stream_id = ?1 UNION SELECT group_id FROM groups WHERE stream_id = ?1 ORDER BY 1", [stream], |r| r.get(0)))
    }

    /// Delete a group's offsets: all of them, or only the given partitions.
    pub fn delete_offsets(&self, stream: &str, group: &str, partitions: Option<&[(String, i32)]>) -> anyhow::Result<()> {
        self.fenced(stream, |c| {
            match partitions {
                None => {
                    c.execute("DELETE FROM offsets WHERE stream_id = ?1 AND group_id = ?2", [stream, group])?;
                    c.execute("DELETE FROM groups WHERE stream_id = ?1 AND group_id = ?2", [stream, group])?;
                }
                Some(ps) => {
                    for (t, p) in ps {
                        c.execute("DELETE FROM offsets WHERE stream_id = ?1 AND group_id = ?2 AND topic = ?3 AND partition = ?4", params![stream, group, t, p])?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Delete offsets committed before `cutoff` for the given (empty) groups, unless the group was in
    /// use since.
    pub fn expire_offsets(&self, stream: &str, tenure: Option<i64>, groups: &[String], cutoff: i64) -> anyhow::Result<usize> {
        self.fenced_by(stream, tenure, |c| {
            let mut n = 0;
            for g in groups {
                n += c.execute(
                    "DELETE FROM offsets WHERE stream_id = ?1 AND group_id = ?2 AND committed_at < ?3
                       AND NOT EXISTS (SELECT 1 FROM groups WHERE stream_id = ?1 AND group_id = ?2 AND updated_at >= ?3)",
                    params![stream, g, cutoff],
                )?;
                c.execute(
                    "DELETE FROM groups WHERE stream_id = ?1 AND group_id = ?2 AND updated_at < ?3
                       AND NOT EXISTS (SELECT 1 FROM offsets WHERE stream_id = ?1 AND group_id = ?2)",
                    params![stream, g, cutoff],
                )?;
            }
            Ok(n)
        })
    }

    /// Record that `groups` are in use, for those last recorded before `before`.
    pub fn groups_in_use(&self, stream: &str, tenure: Option<i64>, groups: &[String], before: i64, now: i64) -> anyhow::Result<()> {
        let recent: std::collections::HashSet<String> =
            self.read(|c| c.query("SELECT group_id FROM groups WHERE stream_id = ?1 AND updated_at >= ?2", params![stream, before], |r| r.get(0)))?.into_iter().collect();
        let due: Vec<&String> = groups.iter().filter(|g| !recent.contains(*g)).collect();
        if due.is_empty() {
            return Ok(());
        }
        self.fenced_by(stream, tenure, |c| {
            for g in &due {
                c.execute(
                    "INSERT INTO groups (stream_id, group_id, protocol_type, generation, updated_at) VALUES (?1, ?2, '', 0, ?3)
                     ON CONFLICT (stream_id, group_id) DO UPDATE SET updated_at = excluded.updated_at WHERE groups.updated_at < ?4",
                    params![stream, g, now, before],
                )?;
            }
            Ok(())
        })
    }

    pub fn save_group(&self, stream: &str, tenure: Option<i64>, group: &str, protocol_type: &str, generation: i32, now: i64) -> anyhow::Result<()> {
        self.fenced_by(stream, tenure, |c| {
            c.execute(
                "INSERT INTO groups (stream_id, group_id, protocol_type, generation, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (stream_id, group_id) DO UPDATE SET protocol_type = excluded.protocol_type,
                   generation = excluded.generation, updated_at = excluded.updated_at",
                params![stream, group, protocol_type, generation, now],
            )
            .map(drop)
        })
    }

    /// `(protocol type, generation)` of a persisted group.
    pub fn group(&self, stream: &str, group: &str) -> anyhow::Result<Option<(String, i32)>> {
        self.read(|c| c.query_row("SELECT protocol_type, generation FROM groups WHERE stream_id = ?1 AND group_id = ?2", [stream, group], |r| Ok((r.get(0)?, r.get(1)?))).optional())
    }

    // ── transactions ──

    pub fn save_txn(&self, t: &TxnRow, tenure: Option<i64>) -> anyhow::Result<()> {
        self.fenced_by(&t.stream_id, tenure, |c| save_txn(c, t))
    }

    /// Keep offsets committed inside the open transaction `t` until it ends
    /// ([`Store::complete_txn`]). False, and nothing is written, if it has too many already.
    pub fn stage_offsets(&self, t: &TxnRow, tenure: Option<i64>, group: &str, rows: &[OffsetRow]) -> anyhow::Result<bool> {
        self.fenced_by(&t.stream_id, tenure, |c| {
            // Left by an earlier transaction of this id that a server without this table ended.
            c.execute("DELETE FROM txn_offsets WHERE stream_id = ?1 AND txn_id = ?2 AND started_at <> ?3", params![t.stream_id, t.txn_id, t.started_at])?;
            let (n, metadata): (i64, i64) = c.query_row(
                "SELECT COUNT(*), CAST(COALESCE(SUM(LENGTH(metadata)), 0) AS BIGINT) FROM txn_offsets WHERE stream_id = ?1 AND txn_id = ?2",
                params![t.stream_id, t.txn_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let more: usize = rows.iter().filter_map(|r| r.metadata.as_ref()).map(String::len).sum();
            if n + rows.len() as i64 > MAX_TXN_OFFSETS.0 || metadata + more as i64 > MAX_TXN_OFFSETS.1 {
                return Ok(false);
            }
            for r in rows {
                c.execute(
                    &format!(
                        r#"INSERT INTO txn_offsets (stream_id, txn_id, group_id, {OFFSET_COLS}, started_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                           ON CONFLICT (stream_id, txn_id, group_id, topic, partition) DO UPDATE SET "offset" = excluded."offset",
                             leader_epoch = excluded.leader_epoch, metadata = excluded.metadata, committed_at = excluded.committed_at"#
                    ),
                    params![t.stream_id, t.txn_id, group, r.topic, r.partition, r.offset, r.leader_epoch, r.metadata, r.committed_at, t.started_at],
                )?;
            }
            Ok(true)
        })
    }

    /// The end of transaction `t` in one write: a commit's offsets become its groups', whatever
    /// was staged goes, and `t` is saved as complete. Returns the groups that got offsets.
    pub fn complete_txn(&self, t: &TxnRow, tenure: Option<i64>, commit: bool) -> anyhow::Result<Vec<String>> {
        self.fenced_by(&t.stream_id, tenure, |c| {
            let mut groups = vec![];
            if commit {
                groups = c.query(
                    "SELECT DISTINCT group_id FROM txn_offsets WHERE stream_id = ?1 AND txn_id = ?2 AND started_at = ?3",
                    params![t.stream_id, t.txn_id, t.started_at],
                    |r| r.get(0),
                )?;
                c.execute(
                    &format!(
                        "INSERT INTO offsets (stream_id, group_id, {OFFSET_COLS}) SELECT stream_id, group_id, {OFFSET_COLS} FROM txn_offsets
                         WHERE stream_id = ?1 AND txn_id = ?2 AND started_at = ?3 {LAST_OFFSET_WINS}"
                    ),
                    params![t.stream_id, t.txn_id, t.started_at],
                )?;
            }
            c.execute("DELETE FROM txn_offsets WHERE stream_id = ?1 AND txn_id = ?2", params![t.stream_id, t.txn_id])?;
            save_txn(c, t)?;
            Ok(groups)
        })
    }

    /// Partitions `group` has offsets for in a transaction that hasn't ended.
    pub fn unstable_offsets(&self, stream: &str, group: &str) -> anyhow::Result<Vec<(String, i32)>> {
        self.read(|c| {
            c.query(
                "SELECT o.topic, o.partition FROM txn_offsets o JOIN txns t ON t.stream_id = o.stream_id AND t.txn_id = o.txn_id AND t.started_at = o.started_at
                 WHERE o.stream_id = ?1 AND o.group_id = ?2 AND t.state IN ('Ongoing', 'PrepareCommit', 'PrepareAbort')",
                [stream, group],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
    }

    pub fn txns(&self) -> anyhow::Result<Vec<TxnRow>> {
        self.read(|c| c.query(&format!("SELECT {TXN_COLS} FROM txns"), (), txn_row))
    }

    pub fn txns_of(&self, stream: &str) -> anyhow::Result<Vec<TxnRow>> {
        self.read(|c| c.query(&format!("SELECT {TXN_COLS} FROM txns WHERE stream_id = ?1"), [stream], txn_row))
    }

    pub fn delete_txn(&self, stream: &str, tenure: Option<i64>, txn_id: &str) -> anyhow::Result<()> {
        self.fenced_by(stream, tenure, |c| {
            c.execute("DELETE FROM txn_offsets WHERE stream_id = ?1 AND txn_id = ?2", [stream, txn_id])?;
            c.execute("DELETE FROM txns WHERE stream_id = ?1 AND txn_id = ?2", [stream, txn_id]).map(drop)
        })
    }

    /// Reserve `n` producer ids; returns the first. Unique across every node on the catalog.
    pub fn allocate_producer_ids(&self, n: i64) -> anyhow::Result<i64> {
        self.write(|c| {
            let next: i64 = c.query_row("SELECT value FROM meta WHERE key = 'next_producer_id'", (), |r| r.get(0)).optional()?.unwrap_or(1000);
            c.execute("INSERT INTO meta (key, value) VALUES ('next_producer_id', ?1) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [next + n])?;
            Ok(next)
        })
    }

    // ── write-ahead log ──

    /// Record a write-ahead log object: from here on the records in it are acknowledged. Again if
    /// it's not known whether that worked: its key is its owner's alone. Another owner's in its place
    /// ends the tenure, as a fenced write does.
    pub fn insert_wal(&self, stream: &str, w: &WalRow) -> anyhow::Result<()> {
        let ends: WalEnds = w.ends.iter().map(|(t, p, f, e)| (t.to_string(), *p, *f, *e)).collect();
        let ends = json(&ends);
        let key: String = self.fenced(stream, |c| {
            c.execute(
                "INSERT INTO wal (stream_id, seq, key, ends, bytes, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (stream_id, seq) DO NOTHING",
                params![stream, w.seq, w.key, ends, w.bytes, w.created_at],
            )?;
            c.query_row("SELECT key FROM wal WHERE stream_id = ?1 AND seq = ?2", params![stream, w.seq], |r| r.get(0))
        })?;
        if key != w.key {
            self.end_tenure(stream);
            return Err(Fenced(stream.to_string()).into());
        }
        Ok(())
    }

    /// A stream's write-ahead log, oldest first.
    pub fn wal(&self, stream: &str) -> anyhow::Result<Vec<WalRow>> {
        self.read(|c| c.query("SELECT seq, key, ends, bytes, created_at FROM wal WHERE stream_id = ?1 ORDER BY seq", [stream], wal_row))
    }

    /// Up to `limit` of its rows after `seq`, oldest first.
    pub fn wal_after(&self, stream: &str, seq: i64, limit: usize) -> anyhow::Result<Vec<WalRow>> {
        self.read(|c| c.query("SELECT seq, key, ends, bytes, created_at FROM wal WHERE stream_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3", params![stream, seq, limit as i64], wal_row))
    }

    /// When the newest object was recorded.
    pub fn newest_wal(&self, stream: &str) -> anyhow::Result<Option<i64>> {
        self.read(|c| c.query_row("SELECT created_at FROM wal WHERE stream_id = ?1 ORDER BY seq DESC LIMIT 1", [stream], |r| r.get(0)).optional())
    }

    /// Up to where each partition of a stream needs no write-ahead log: its chunks go there, or it
    /// starts there.
    pub fn stored_ends(&self, stream: &str) -> anyhow::Result<HashMap<(Uuid, i32), i64>> {
        let rows: Vec<(Uuid, i32, i64)> = self.read(|c| {
            c.query(
                "SELECT c.topic_id, c.partition, MAX(c.last) + 1 FROM chunks c JOIN topics t ON t.id = c.topic_id WHERE t.stream_id = ?1 GROUP BY c.topic_id, c.partition
                 UNION ALL SELECT p.topic_id, p.partition, p.log_start FROM partitions p JOIN topics t ON t.id = p.topic_id WHERE t.stream_id = ?1",
                [stream],
                |r| Ok((uuid_col(r, 0)?, r.get(1)?, r.get(2)?)),
            )
        })?;
        let mut ends = HashMap::new();
        for (topic, partition, end) in rows {
            let e = ends.entry((topic, partition)).or_insert(end);
            *e = end.max(*e);
        }
        Ok(ends)
    }

    /// Delete its rows up to `seq`.
    pub fn delete_wal(&self, stream: &str, seq: i64) -> anyhow::Result<()> {
        self.fenced(stream, |c| c.execute("DELETE FROM wal WHERE stream_id = ?1 AND seq <= ?2", params![stream, seq]).map(drop))
    }

    // ── usage ──

    pub fn add_usage(&self, stream: &str, u: &UsageRow) -> anyhow::Result<()> {
        // Metering: no fsync of its own (the next durable write carries it).
        Ok(self.db.write_unsynced(|c| {
            c.execute(
                "INSERT INTO usage (stream_id, hour, bytes_in, bytes_out, records_in, requests, puts, gets)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (stream_id, hour) DO UPDATE SET bytes_in = usage.bytes_in + excluded.bytes_in,
                   bytes_out = usage.bytes_out + excluded.bytes_out, records_in = usage.records_in + excluded.records_in,
                   requests = usage.requests + excluded.requests, puts = usage.puts + excluded.puts, gets = usage.gets + excluded.gets",
                params![stream, u.hour, u.bytes_in, u.bytes_out, u.records_in, u.requests, u.puts, u.gets],
            )
            .map(drop)
        })?)
    }

    pub fn usage_since(&self, stream: &str, since: i64) -> anyhow::Result<Vec<UsageRow>> {
        self.read(|c| {
            c.query(
                "SELECT hour, bytes_in, bytes_out, records_in, requests, puts, gets FROM usage WHERE stream_id = ?1 AND hour >= ?2 ORDER BY hour",
                params![stream, since],
                |r| Ok(UsageRow { hour: r.get(0)?, bytes_in: r.get(1)?, bytes_out: r.get(2)?, records_in: r.get(3)?, requests: r.get(4)?, puts: r.get(5)?, gets: r.get(6)? }),
            )
        })
    }

    pub fn add_storage_sample(&self, stream: &str, s: &StorageSample) -> anyhow::Result<()> {
        Ok(self.db.write_unsynced(|c| {
            c.execute("INSERT INTO storage_samples (stream_id, at, local_bytes, remote_bytes) VALUES (?1, ?2, ?3, ?4)", params![stream, s.at, s.local_bytes, s.remote_bytes])
                .map(drop)
        })?)
    }

    pub fn storage_since(&self, stream: &str, since: i64) -> anyhow::Result<Vec<StorageSample>> {
        self.read(|c| {
            c.query("SELECT at, local_bytes, remote_bytes FROM storage_samples WHERE stream_id = ?1 AND at >= ?2 ORDER BY at", params![stream, since], |r| {
                Ok(StorageSample { at: r.get(0)?, local_bytes: r.get(1)?, remote_bytes: r.get(2)? })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(&dir.path().join("stream.db")).unwrap(), dir)
    }

    fn stream(s: &Store, id: &str) {
        s.insert_stream(&StreamRow { id: id.into(), name: id.into(), region: "local".into(), created_at: 0, settings: Settings::default() }).unwrap();
    }

    #[test]
    fn streams_topics_and_deletes() {
        let (s, _d) = store();
        stream(&s, "st_a");
        let id = Uuid::from_u128(7);
        let mut configs = BTreeMap::new();
        configs.insert("retention.ms".to_string(), "1000".to_string());
        s.insert_topic(&TopicRow { id, stream_id: "st_a".into(), name: "orders".into(), partitions: 3, configs, created_at: 1 }).unwrap();
        s.set_partitions("st_a", &id, 6).unwrap();
        let t = &s.topics().unwrap()[0];
        assert_eq!((t.partitions, t.configs["retention.ms"].as_str()), (6, "1000"));
        let ch = Chunk { first: 0, last: 9, max_timestamp: 5, bytes: 100, key: "k".into() };
        s.insert_chunk("st_a", None, &id, 0, &ch, 0).unwrap();
        assert_eq!(s.chunks(&id, 0).unwrap(), vec![ch]);
        assert_eq!(s.uploaded_end(&id, 0).unwrap(), Some(10));
        assert_eq!(s.remote_bytes().unwrap()["st_a"], 100);
        s.set_log_start("st_a", None, &id, 0, 5).unwrap();
        s.set_log_start("st_a", None, &id, 0, 3).unwrap(); // never moves back
        assert_eq!(s.log_start(&id, 0).unwrap(), 5);
        s.delete_stream("st_a").unwrap();
        assert!(s.topics().unwrap().is_empty());
        assert!(s.chunks(&id, 0).unwrap().is_empty());
        assert!(s.stream("st_a").unwrap().is_none());
    }

    #[test]
    fn offsets_roundtrip_and_expiry() {
        let (s, _d) = store();
        stream(&s, "st_a");
        let row = |p, o, at| OffsetRow { topic: "t".into(), partition: p, offset: o, leader_epoch: 0, metadata: Some("m".into()), committed_at: at };
        s.commit_offsets("st_a", None, "g", &[row(0, 10, 100), row(1, 20, 200)]).unwrap();
        s.commit_offsets("st_a", None, "g", &[row(0, 11, 300)]).unwrap();
        assert_eq!(s.offsets("st_a", "g").unwrap(), vec![row(0, 11, 300), row(1, 20, 200)]);
        assert_eq!(s.offset_groups("st_a").unwrap(), vec!["g".to_string()]);
        assert_eq!(s.expire_offsets("st_a", None, &["g".into()], 250).unwrap(), 1);
        s.delete_offsets("st_a", "g", Some(&[("t".into(), 0)])).unwrap();
        assert!(s.offsets("st_a", "g").unwrap().is_empty());
    }

    #[test]
    fn a_transactions_offsets_wait_for_its_end() {
        let (s, _d) = store();
        stream(&s, "st_a");
        let row = |p, o| OffsetRow { topic: "t".into(), partition: p, offset: o, leader_epoch: 0, metadata: Some("m".into()), committed_at: 1 };
        let at = |state: &str, started_at| TxnRow {
            stream_id: "st_a".into(),
            txn_id: "x".into(),
            producer_id: 1,
            epoch: 0,
            state: state.into(),
            timeout_ms: 1,
            partitions: BTreeMap::new(),
            groups: vec!["g".into(), "h".into()],
            started_at,
            updated_at: started_at,
            offsets_missing: false,
        };
        let open = |started_at| {
            let t = at("Ongoing", started_at);
            s.save_txn(&t, None).unwrap();
            t
        };
        let left = || s.read(|c| c.query_row("SELECT COUNT(*) FROM txn_offsets", (), |r| r.get::<_, i64>(0))).unwrap();

        // A commit's go to their groups, the last of each partition.
        let t = open(10);
        assert!(s.stage_offsets(&t, None, "g", &[row(0, 1), row(1, 5)]).unwrap() && s.stage_offsets(&t, None, "g", &[row(0, 2)]).unwrap() && s.stage_offsets(&t, None, "h", &[row(0, 7)]).unwrap());
        assert_eq!(s.unstable_offsets("st_a", "g").unwrap().len(), 2);
        assert!(s.offsets("st_a", "g").unwrap().is_empty());
        assert_eq!(s.complete_txn(&at("CompleteCommit", 10), None, true).unwrap().len(), 2);
        assert_eq!((s.offsets("st_a", "g").unwrap(), s.offsets("st_a", "h").unwrap()), (vec![row(0, 2), row(1, 5)], vec![row(0, 7)]));
        assert!(left() == 0 && s.unstable_offsets("st_a", "g").unwrap().is_empty());

        // An abort's go nowhere.
        assert!(s.stage_offsets(&open(20), None, "g", &[row(0, 9)]).unwrap());
        assert!(s.complete_txn(&at("CompleteAbort", 20), None, false).unwrap().is_empty());
        assert_eq!((s.offsets("st_a", "g").unwrap()[0].offset, left()), (2, 0));

        // A server from before ended one and left its rows: nobody waits for them, and the next one doesn't commit them.
        assert!(s.stage_offsets(&open(30), None, "g", &[row(0, 1), row(1, 1)]).unwrap());
        s.write(|c| c.execute("UPDATE txns SET state = 'CompleteCommit', updated_at = 31", ()).map(drop)).unwrap();
        assert!(s.unstable_offsets("st_a", "g").unwrap().is_empty());
        assert!(s.txns_of("st_a").unwrap()[0].offsets_missing);
        assert!(s.stage_offsets(&open(40), None, "g", &[row(0, 3)]).unwrap());
        s.complete_txn(&at("CompleteCommit", 40), None, true).unwrap();
        assert_eq!(s.offsets("st_a", "g").unwrap(), vec![row(0, 3), row(1, 5)]);
        assert!(!s.txns_of("st_a").unwrap()[0].offsets_missing);

        // One transaction has room for so many, and a refused commit changes nothing.
        let (t, long) = (open(50), |p| OffsetRow { metadata: Some("m".repeat(4096)), ..row(p, 1) });
        assert!(s.stage_offsets(&t, None, "g", &(0..4000).map(long).collect::<Vec<_>>()).unwrap());
        assert!(!s.stage_offsets(&t, None, "g", &(4000..4200).map(long).collect::<Vec<_>>()).unwrap());
        assert_eq!(left(), 4000);
        s.delete_txn("st_a", None, "x").unwrap();
        assert_eq!(left(), 0);
    }

    #[test]
    fn producer_ids_are_unique() {
        let (s, _d) = store();
        let a = s.allocate_producer_ids(100).unwrap();
        let b = s.allocate_producer_ids(100).unwrap();
        assert_eq!(b, a + 100);
    }

    /// Two nodes on one catalog: the later claim fences every write of the earlier owner.
    #[test]
    fn a_new_owner_fences_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("stream.db")), "streams").unwrap();
        let (a, b) = (Store::on(db.clone(), true).unwrap(), Store::on(db, true).unwrap());
        stream(&a, "st_a");
        let id = Uuid::from_u128(1);
        let ch = |first| Chunk { first, last: first, max_timestamp: 0, bytes: 1, key: format!("k{first}") };
        let topic = |s: &Store| s.insert_topic(&TopicRow { id, stream_id: "st_a".into(), name: "t".into(), partitions: 1, configs: BTreeMap::new(), created_at: 1 });
        assert!(is_fenced(&a.insert_chunk("st_a", None, &id, 0, &ch(0), 0).unwrap_err()), "nothing is written before a claim");
        let ga = a.claim("st_a", "a").unwrap();
        topic(&a).unwrap();
        a.insert_chunk("st_a", Some(ga), &id, 0, &ch(0), 0).unwrap();
        let gb = b.claim("st_a", "b").unwrap();
        assert!(gb > ga);
        assert!(is_fenced(&a.insert_chunk("st_a", Some(ga), &id, 0, &ch(1), 0).unwrap_err()));
        assert!(a.tenure("st_a").is_none(), "a fenced write ends the tenure");
        b.insert_chunk("st_a", Some(gb), &id, 0, &ch(1), 0).unwrap();
        assert_eq!(b.chunks(&id, 0).unwrap().len(), 2);
        // The first one has it again: what it began before still doesn't count, what it does now does.
        let again = a.claim("st_a", "a").unwrap();
        assert!(is_fenced(&a.insert_chunk("st_a", Some(ga), &id, 0, &ch(2), 0).unwrap_err()));
        assert!(is_fenced(&a.replace_chunks("st_a", Some(ga), &id, 0, &[ch(0), ch(1)], &[ch(0)], 0).unwrap_err()));
        assert_eq!((a.tenure("st_a"), a.chunks(&id, 0).unwrap().len()), (Some(again), 2));
        a.insert_chunk("st_a", Some(again), &id, 0, &ch(2), 0).unwrap();
    }

    #[test]
    fn a_write_ahead_log_row_is_recorded_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::on(Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("stream.db")), "streams").unwrap(), true).unwrap();
        stream(&s, "st_a");
        s.claim("st_a", "a").unwrap();
        let row = |seq, key: &str| WalRow { seq, key: key.into(), ends: vec![(Uuid::from_u128(1), 0, 0, 3)], bytes: 10, created_at: 5 };
        s.insert_wal("st_a", &row(1, "a1")).unwrap();
        s.insert_wal("st_a", &row(1, "a1")).unwrap();
        s.insert_wal("st_a", &row(2, "a2")).unwrap();
        assert_eq!(s.wal("st_a").unwrap().iter().map(|r| (r.seq, r.key.as_str())).collect::<Vec<_>>(), [(1, "a1"), (2, "a2")]);
        assert!(is_fenced(&s.insert_wal("st_a", &row(2, "b2")).unwrap_err()));
        assert!(s.tenure("st_a").is_none(), "whoever takes the stream next starts from what's there");
        assert_eq!(s.wal("st_a").unwrap().len(), 2);
    }
    /// What an owner writes while the next one claims is read by that one, or never there.
    /// (Postgres only: SQLite has one writer at a time.)
    #[test]
    fn a_claim_sees_every_write_that_stands() {
        if std::env::var_os(code_sql::TEST_DATABASE_ENV).is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("stream.db")), "streams").unwrap();
        let (a, b) = (Store::on(db.clone(), true).unwrap(), Store::on(db, true).unwrap());
        for (table, insert) in [
            ("wal", "INSERT INTO wal (stream_id, seq, key, ends, bytes, created_at) VALUES (?1, 1, 'k', '[]', 1, 1)"),
            ("topics", "INSERT INTO topics (id, stream_id, name, partitions, configs, created_at) VALUES ('00000000-0000-0000-0000-000000000009', ?1, 'late', 1, '{}', 1)"),
            ("txns", "INSERT INTO txns (stream_id, txn_id, producer_id, epoch, state, timeout_ms, partitions, groups, started_at, updated_at) VALUES (?1, 't', 1, 0, 'Ongoing', 1, '{}', '[]', 1, 1)"),
        ] {
            let id = format!("st_{table}");
            stream(&a, &id);
            a.claim(&id, "a").unwrap();
            let count = || b.read(|c| c.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE stream_id = ?1"), params![id], |r| r.get::<_, i64>(0))).unwrap();
            let (wrote, has_written) = std::sync::mpsc::channel();
            let (go_on, goes_on) = std::sync::mpsc::channel();
            std::thread::scope(|sc| {
                let (a, id) = (&a, &id);
                let old = sc.spawn(move || {
                    let mut first = true;
                    a.fenced(id, |c| {
                        c.execute(insert, params![id])?;
                        if std::mem::take(&mut first) {
                            wrote.send(()).unwrap();
                            // (Not for ever: a claim may as well wait for this write.)
                            let _ = goes_on.recv_timeout(std::time::Duration::from_secs(5));
                        }
                        Ok(())
                    })
                });
                has_written.recv().unwrap();
                b.claim(id, "b").unwrap();
                let seen = count();
                let _ = go_on.send(());
                let stands = old.join().unwrap().is_ok() as i64;
                assert_eq!((seen, count()), (stands, stands), "{table}: what the next owner saw, and what's there");
            });
        }
    }
}
