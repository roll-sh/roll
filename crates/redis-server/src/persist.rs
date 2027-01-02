//! Bottomless durability: object storage (S3) is the source of truth, memory is a cache.
//!
//! Every database's write stream (see [`crate::database::Feed`]) is buffered by the node's
//! [`Shipper`] and flushed, for **all databases on the node together**, as one compressed
//! segment per interval (1s by default). PUT requests therefore scale with nodes, not tenants:
//! ten thousand mostly idle databases cost the same as one, and an idle database costs nothing.
//!
//! ```text
//! redis/seg/<log>/<seq>.zst                 segments: frames of (db, start offset, RESP commands)
//! redis/db/<db>/manifest.json               where a database's state lives: snapshot + segments
//! redis/db/<db>/snap/<offset>-<log>.<random>.rdb.zst snapshots
//! ```
//!
//! A log (`<node>.<random>`) has one writer: the process that started it. Manifests are
//! rewritten lazily (every 30s for busy databases, and when a database unloads). While a database
//! is served, its manifest names the log its owner writes and the last segment it had flushed;
//! after a crash, the loader also scans that log's later segments, so nothing acknowledged as
//! durable is lost to the lazy manifest. A manifest written on a clean unload names no log.
//!
//! Every write that decides what a database's history is happens once: segments are created,
//! never overwritten; manifests are compare-and-swapped on the version their writer last saw; a
//! node taking a database over fences the previous owner's log first (see [`Shipper`]). Two nodes
//! that both believe they own a database (a lease that just moved) can't both commit.
//!
//! Snapshots ([`Shipper::snapshot`]) bound how much log a load replays. The log before one stays
//! as long as the restore window reaches back there ([`Manifest::whole`], [`trim`]). Branches and
//! in-place restores embed a frozen copy of the history they start from ([`history`]), so a database's
//! own retention never breaks them, and [`collect_garbage`] can delete whatever no manifest
//! references.

use crate::database::{Database, FeedSink};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use futures::StreamExt;
use parking_lot::Mutex;
use redis_engine::{Effect, Engine};
use redis_engine::commands::eq;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, OwnedMutexGuard, watch};

pub use pg_storage::{ObjectVersion, Objects, StorageConfig};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SnapRef {
    pub key: String,
    /// Stream offset the snapshot is consistent with.
    pub offset: u64,
    /// When it was taken (Unix ms).
    pub at_ms: i64,
    /// The logical database that the log after it is in, where the log itself doesn't say so first (a
    /// followed Redis primary's).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub selected: u16,
}

fn is_zero(n: &u16) -> bool {
    *n == 0
}

/// A branch starts from its parent's state at `offset`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Base {
    pub db: String,
    pub offset: u64,
    pub at_ms: i64,
    /// The part of the parent's history leading to `offset`, frozen when the branch was made
    /// (without it, the parent's current manifest is read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<Box<Manifest>>,
    /// An in-place restore: when it was made (Unix ms). What the database held between `at_ms`
    /// and then is in `db`, the restore's archive ([`undone_at`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SegRef {
    pub node: String,
    pub seq: u64,
    /// The database's stream offset at the end of its frames in this segment.
    pub end: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Retained snapshots, oldest first (point-in-time restore starts from one of them).
    #[serde(default)]
    pub snapshots: Vec<SnapRef>,
    /// Without snapshots, or while the log still leads back to it (`whole`): the parent state
    /// this database was branched from.
    #[serde(default)]
    pub base: Option<Base>,
    /// The log before the oldest snapshot is kept too, from where the database began (empty, or
    /// its `base`): every moment since then can be gone back to. Never set by servers from before
    /// it, which drop that log at the first snapshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
    /// The id the log frames are written under, when it isn't the manifest's own (archived
    /// histories keep the original database's frames).
    #[serde(default)]
    pub stream: Option<String>,
    /// Segments holding the database's frames after the oldest snapshot (all of them while
    /// `whole`), in order.
    pub segments: Vec<SegRef>,
    /// Stream offset covered by the snapshot and segments.
    pub end: u64,
    /// The node that owned the database when this was written: its segments after `after_seq`
    /// may hold newer frames.
    pub node: Option<String>,
    pub after_seq: u64,
    /// When the database last became another state than its log leads to (Unix ms): restored in place,
    /// or a copy of a Redis primary's ([`Shipper::replace`]). Who follows it starts over then
    /// ([`Manifest::restored_at`]). Kept when `base` goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_ms: Option<i64>,
    /// The primary outside that the database follows, sealed ([`crate::follows::Whom`]). Only the
    /// database's own manifest has it: no branch, archive or restored state follows anybody. A server from
    /// before it leaves it out of the manifests it writes, and following ends there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<String>,
    /// Where in its primary's stream the log is, while it's made of that one's ([`crate::follows::Position`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<crate::follows::Position>,
    /// The stored object's version when it was read (what replacing it compares against).
    #[serde(skip)]
    pub version: Option<ObjectVersion>,
    /// The logical database that the log was in at `end` when it was read ([`restore_at`]): it names
    /// one only when that changes, so whoever reads on from there goes on in this one.
    #[serde(skip)]
    pub selected: u16,
    /// When the last of what was read was written (Unix ms).
    #[serde(skip)]
    pub last_ms: i64,
}

impl Manifest {
    /// The oldest moment this history leads back to (Unix ms). `None`: to where the database began.
    pub fn oldest_ms(&self) -> Option<i64> {
        match self.snapshots.first() {
            Some(s) if !self.whole => Some(s.at_ms),
            _ => self.base.as_ref()?.history.as_ref()?.oldest_ms(),
        }
    }

    /// The last restore in place this history goes on from, if there was one. (A server from before
    /// `restored_ms` leaves it out of the manifests it writes; `base` says it for a while.)
    pub fn restored_at(&self) -> Option<i64> {
        self.restored_ms.or_else(|| self.base.as_ref()?.restored_ms)
    }

    /// How many histories are nested in this one.
    fn depth(&self) -> usize {
        self.base.as_ref().and_then(|b| b.history.as_ref()).map_or(0, |h| 1 + h.depth())
    }
}

/// In-place restores within one restore window whose earlier histories are kept nested, so a
/// manifest stays small, and readable. Beyond it the oldest go ([`shorten`]).
const MAX_DEPTH: usize = 16;

/// Nest at most `keep` histories in this one: the deepest of those that has a snapshot starts at
/// its newest. Without one there's nothing else to start at, and it stays as it is.
fn shorten(m: &mut Manifest, keep: usize) {
    fn cut(m: &mut Manifest, keep: usize) -> bool {
        let nested = m.base.as_mut().and_then(|b| b.history.as_mut());
        if keep > 0 && nested.is_some_and(|h| cut(h, keep - 1)) {
            return true;
        }
        let here = !m.snapshots.is_empty();
        if here {
            trim(m, i64::MAX);
        }
        here
    }
    if m.depth() > keep {
        cut(m, keep);
    }
}

/// Drop what no moment from `since_ms` on needs: snapshots before the newest one that old, and the
/// log only they (or, while `whole`, the beginning) needed.
fn trim(m: &mut Manifest, since_ms: i64) {
    let Some(first) = m.snapshots.iter().rposition(|s| s.at_ms <= since_ms) else {
        if let Some(h) = m.base.as_mut().and_then(|b| b.history.as_mut()) {
            trim(h, since_ms);
        }
        return;
    };
    m.snapshots.drain(..first);
    m.whole = false;
    drop_before_snapshots(m);
}

fn drop_before_snapshots(m: &mut Manifest) {
    let oldest = m.snapshots[0].offset;
    m.segments.retain(|s| s.end > oldest);
    m.base = None;
}

/// The in-place restore that took `t` out of this history: the database went back to before `t`,
/// and was still past it when it did. Its archive holds what the database was at `t`.
fn undone_at(m: &Manifest, t: i64) -> Option<&Base> {
    if m.snapshots.first().is_some_and(|s| !m.whole || s.at_ms <= t) {
        return None;
    }
    let b = m.base.as_ref()?;
    if b.at_ms < t && b.restored_ms.is_some_and(|r| t < r) {
        return Some(b);
    }
    undone_at(b.history.as_deref()?, t)
}

/// Object storage for tests: S3 under a unique prefix when `ROLL_E2E_S3_BUCKET` is set (with
/// `ROLL_E2E_S3_ENDPOINT` and the usual AWS credentials), otherwise a fresh temp directory.
pub fn test_objects(name: &str) -> Objects {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let unique = format!("{name}-{}-{n}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let cfg = match std::env::var("ROLL_E2E_S3_BUCKET") {
        Ok(bucket) => StorageConfig::S3 {
            bucket,
            region: std::env::var("AWS_REGION").ok(),
            endpoint: std::env::var("ROLL_E2E_S3_ENDPOINT").ok(),
            prefix: Some(format!("redis-tests/{unique}")),
        },
        Err(_) => StorageConfig::Local(std::env::temp_dir().join(format!("roll-redis-{unique}"))),
    };
    Objects::new(&cfg).expect("test object storage")
}

pub fn manifest_key(db: &str) -> String {
    format!("redis/db/{db}/manifest.json")
}

pub fn segment_key(node: &str, seq: u64) -> String {
    format!("redis/seg/{node}/{seq:016}.zst")
}

/// A new key each time. An offset comes again: after an in-place restore the log goes on from the
/// point restored to, so what's written then ends where something the restore undid ended, and
/// that one's snapshot is still needed. `log`, the writer's, only says who wrote it; what
/// [`new_log`] adds to it makes the key new.
fn snapshot_key(db: &str, offset: u64, log: &str) -> String {
    format!("redis/db/{db}/snap/{offset:020}-{}.rdb.zst", new_log(log))
}

/// Serializes a keyspace for snapshots (the RDB format in production).
pub trait SnapshotCodec: Send + Sync {
    /// Called with the engine locked (writes wait), so it should only encode.
    fn save(&self, engine: &Engine, out: &mut Vec<u8>) -> anyhow::Result<()>;
    /// Load a decoded snapshot into an empty database.
    fn load(&self, db: &Arc<Database>, data: &[u8]) -> anyhow::Result<()>;
}

/// A frozen copy of the part of `source`'s history (as returned by [`restore_at`]) that leads
/// to `upto`, and to every moment before it from `since_ms` on (`i64::MAX`: to `upto` only): the
/// snapshots at or before it, the segments after them, and the base chain when they don't reach.
pub fn history(m: &Manifest, source: &str, upto: u64, since_ms: i64) -> Manifest {
    let mut h = Manifest {
        snapshots: m.snapshots.iter().filter(|s| s.offset <= upto).cloned().collect(),
        base: m.base.clone(),
        whole: m.whole,
        stream: Some(m.stream.clone().unwrap_or_else(|| source.to_string())),
        segments: m.segments.clone(),
        end: upto,
        ..Default::default()
    };
    h.whole &= !h.snapshots.is_empty();
    trim(&mut h, since_ms);
    // With the manifest it goes into, at most `MAX_DEPTH`.
    shorten(&mut h, MAX_DEPTH - 1);
    let from = match h.snapshots.first() {
        Some(s) if !h.whole => s.offset,
        _ => h.base.as_ref().map_or(0, |b| b.offset),
    };
    let needed = if from < upto { h.segments.iter().position(|s| s.end >= upto).map_or(h.segments.len(), |i| i + 1) } else { 0 };
    h.segments.truncate(needed);
    h
}

/// One frame per write batch: `u16 id length, id, u64 start offset, i64 unix ms, u32 length,
/// RESP commands`.
fn put_frame(out: &mut Vec<u8>, db: &str, start: u64, at_ms: i64, data: &[u8]) {
    out.put_u16(db.len() as u16);
    out.put_slice(db.as_bytes());
    out.put_u64(start);
    out.put_i64(at_ms);
    out.put_u32(data.len() as u32);
    out.put_slice(data);
}

pub struct Frame<'a> {
    pub db: &'a str,
    pub start: u64,
    /// When the batch was executed (point-in-time restore granularity).
    pub at_ms: i64,
    pub data: &'a [u8],
}

impl Frame<'_> {
    pub fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }
}

/// Iterate the frames of a decompressed segment.
pub fn frames(mut seg: &[u8]) -> impl Iterator<Item = Frame<'_>> {
    std::iter::from_fn(move || {
        if seg.len() < 2 {
            return None;
        }
        let n = seg.get_u16() as usize;
        let db = std::str::from_utf8(seg.get(..n)?).ok()?;
        seg.advance(n);
        if seg.len() < 20 {
            return None;
        }
        let start = seg.get_u64();
        let at_ms = seg.get_i64();
        let len = seg.get_u32() as usize;
        let data = seg.get(..len)?;
        seg.advance(len);
        Some(Frame { db, start, at_ms, data })
    })
}

/// Parse a RESP command stream into effects, following `SELECT`. MULTI/EXEC markers are kept
/// (`Engine::apply_all` skips them).
pub fn parse_stream(data: &[u8], db: &mut u16, out: &mut Vec<Effect>) -> anyhow::Result<()> {
    let mut buf = BytesMut::from(data);
    let limits = redis_proto::Limits::default();
    while let Some(args) = redis_proto::parse_request(&mut buf, limits).map_err(|e| anyhow::anyhow!("corrupt log: {e}"))? {
        if args.is_empty() {
            continue;
        }
        if args.len() == 2 && eq(&args[0], "select") {
            *db = std::str::from_utf8(&args[1]).ok().and_then(|s| s.parse().ok()).ok_or_else(|| anyhow::anyhow!("corrupt log: bad SELECT"))?;
            continue;
        }
        out.push(Effect { db: *db, args });
    }
    if !buf.is_empty() {
        anyhow::bail!("corrupt log: truncated command");
    }
    Ok(())
}

#[derive(Default)]
struct Pending {
    data: Vec<u8>,
    /// Stream end offset per database in `data`.
    ends: HashMap<String, u64>,
}

/// Frames a flush took out of the buffer. Unless they're stored they go back in front of what was
/// buffered since, however the flush ends (an error, a panic): they're every database's.
struct Taken<'a> {
    shipper: &'a Shipper,
    p: Pending,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if !self.p.data.is_empty() {
            self.shipper.requeue(std::mem::take(&mut self.p));
        }
    }
}

struct DbLog {
    manifest: Manifest,
    durable: watch::Sender<u64>,
    dirty: bool,
    feed_id: u64,
    /// Held while the database is shipped: its [`ShipSink`] buffers nothing afterwards.
    stay: Arc<()>,
    /// The log the stored manifest names (`manifest.node` as last written): frames go into a
    /// segment of the current log only once this is it.
    named: Option<String>,
    /// How often the database's state was replaced: a manifest that was on its way meanwhile doesn't
    /// have the new one, and names no log for it ([`Shipper::replace`]).
    replaced: u64,
}

pub struct ShipperConfig {
    /// Group-commit interval: the most acknowledged writes a node crash can lose.
    pub flush_interval: Duration,
    /// Flush early when this much is buffered.
    pub flush_bytes: usize,
    pub manifest_interval: Duration,
    pub zstd_level: i32,
    /// Without one, databases never snapshot and loads replay their whole log.
    pub codec: Option<Arc<dyn SnapshotCodec>>,
    /// Without one, whom a database follows isn't kept: following ends with its stay on this server.
    pub seal: Option<Arc<dyn crate::follows::Seal>>,
}

impl Default for ShipperConfig {
    fn default() -> Self {
        Self {
            flush_interval: Duration::from_secs(1),
            flush_bytes: 8 << 20,
            manifest_interval: Duration::from_secs(30),
            zstd_level: 1,
            codec: None,
            seal: None,
        }
    }
}

/// Log a database has accumulated since its newest snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogStats {
    pub bytes: u64,
    pub segments: usize,
    /// It still reads history from another database (an unsnapshotted branch or restore).
    pub based: bool,
}

/// Rewrite unchanged manifests once their `after_seq` lags this many segments: a stale one keeps
/// all of the node's later segments from garbage collection.
const MANIFEST_LAG: u64 = 600;

/// A log of this process: `<node>.<random>`. Each process writes its own, and a node whose log
/// was fenced moves to a new one, so a log only ever has one writer (were two to pick the same
/// name, create-only segments would fence one of them).
fn new_log(node: &str) -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: AtomicU64 = AtomicU64::new(0);
    // Seeded by the OS per process.
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(redis_engine::util::now_us() as u64);
    h.write_u64(N.fetch_add(1, Ordering::Relaxed));
    format!("{node}.{:012x}", h.finish() & 0xffff_ffff_ffff)
}

/// Runs `work` on a task of its own and waits for it, so a caller that goes away (a request whose
/// client hung up) doesn't stop it halfway. An error nobody waits for any more is logged.
pub(crate) async fn to_its_end<T: Send + 'static>(what: impl std::fmt::Display, work: impl Future<Output = anyhow::Result<T>> + Send + 'static) -> anyhow::Result<T> {
    let (tell, told) = tokio::sync::oneshot::channel();
    let what = what.to_string();
    let name = what.clone();
    tokio::spawn(async move {
        if let Err(Err(e)) = tell.send(work.await) {
            tracing::warn!(error = %e, "{name} failed after its caller went away");
        }
    });
    told.await.map_err(|_| anyhow::anyhow!("{what} stopped halfway"))?
}

/// What a [`Shipper`] calls with a database another node took over.
type FencedHook = Box<dyn Fn(&str) + Send + Sync>;

/// The node's durability pipeline (one per node).
///
/// **Fencing.** Correctness doesn't rest on who believes it owns a database: segments are written
/// create-only, and a node taking a database over first puts an empty object at the next
/// segment number of the log its manifest names ([`restore`]). The old owner's next segment
/// write then fails; it moves to a new log, and before any frame of a database goes into a
/// segment of it, that database's manifest is rewritten (compare-and-swap on the version it last
/// wrote) to name the new log. A database whose manifest someone else wrote meanwhile was taken
/// over: it is dropped here ([`Shipper::on_fenced`]) and its frames with it. So everything the
/// old owner made durable before the fence is in what the new owner replayed, and nothing it
/// writes after it can be acknowledged as durable.
pub struct Shipper {
    /// The node's name; its logs are `<node>.<random>`.
    pub node: String,
    pub objects: Objects,
    cfg: ShipperConfig,
    log: Mutex<String>,
    /// The logs this process wrote before (each was fenced).
    former_logs: Mutex<Vec<String>>,
    pending: Mutex<Pending>,
    kick: Notify,
    dbs: Mutex<HashMap<String, DbLog>>,
    /// The number the current log's next segment gets. It moves on only once that segment is
    /// stored: a takeover's fence takes the next number, and a log that skipped one would go on
    /// behind the fence.
    next_seq: AtomicU64,
    flush_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes manifest writes (each compares against the version the last one left).
    manifest_lock: Arc<tokio::sync::Mutex<()>>,
    fenced: std::sync::OnceLock<FencedHook>,
    /// Bytes and objects written (metering / tests).
    pub bytes_put: AtomicU64,
    pub objects_put: AtomicU64,
}

struct ShipSink {
    shipper: Arc<Shipper>,
    db: String,
    stay: Weak<()>,
}

impl FeedSink for ShipSink {
    fn write(&self, chunk: &Bytes, end: u64) {
        if self.stay.strong_count() == 0 {
            // Another node has it: a last command here is nobody's any more, and the database may
            // be back already, loaded anew.
            return;
        }
        let big = {
            let mut p = self.shipper.pending.lock();
            put_frame(&mut p.data, &self.db, end - chunk.len() as u64, redis_engine::util::now_ms(), chunk);
            p.ends.insert(self.db.clone(), end);
            p.data.len() >= self.shipper.cfg.flush_bytes
        };
        if big {
            self.shipper.kick.notify_one();
        }
    }
}

/// `data` without the frames of databases `keep` refuses.
fn filter_frames(data: &[u8], keep: impl Fn(&str) -> bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for f in frames(data) {
        if keep(f.db) {
            put_frame(&mut out, f.db, f.start, f.at_ms, f.data);
        }
    }
    out
}

impl Shipper {
    pub async fn start(node: impl Into<String>, objects: Objects, cfg: ShipperConfig) -> anyhow::Result<Arc<Self>> {
        let node = node.into();
        let me = Arc::new(Self {
            log: Mutex::new(new_log(&node)),
            former_logs: Default::default(),
            node,
            objects,
            cfg,
            pending: Mutex::new(Pending::default()),
            kick: Notify::new(),
            dbs: Mutex::new(HashMap::new()),
            next_seq: AtomicU64::new(1),
            flush_lock: Default::default(),
            manifest_lock: Default::default(),
            fenced: std::sync::OnceLock::new(),
            bytes_put: AtomicU64::new(0),
            objects_put: AtomicU64::new(0),
        });
        let s = me.clone();
        tokio::spawn(async move {
            let mut last_manifests = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(s.cfg.flush_interval) => {}
                    _ = s.kick.notified() => {}
                }
                if let Err(e) = s.flush().await {
                    tracing::warn!(error = %e, "redis log flush failed, retrying");
                    continue;
                }
                if last_manifests.elapsed() >= s.cfg.manifest_interval {
                    last_manifests = tokio::time::Instant::now();
                    if let Err(e) = s.write_manifests(false).await {
                        tracing::warn!(error = %e, "redis manifest write failed");
                    }
                }
            }
        });
        Ok(me)
    }

    /// The log this node writes segments to now (`<node>.<random>`).
    pub fn log(&self) -> String {
        self.log.lock().clone()
    }

    /// Last flushed segment number of the current log.
    pub fn last_seq(&self) -> u64 {
        self.next_seq.load(Ordering::SeqCst) - 1
    }

    /// Called with a database's id when another node took it over (its manifest changed under
    /// this one): it is no longer shipped, and must stop serving at once.
    pub fn on_fenced(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        let _ = self.fenced.set(Box::new(f));
    }

    fn fence_db(&self, id: &str) {
        if self.dbs.lock().remove(id).is_some() {
            tracing::warn!(db = id, "another node took this database over; dropping it here");
            if let Some(f) = self.fenced.get() {
                f(id);
            }
        }
    }

    /// Start shipping `db`'s writes. `manifest` is what it was restored from ([`restore`]): it's
    /// rewritten to name this node's log only if nobody else wrote it since.
    pub async fn attach(self: &Arc<Self>, db: &Arc<Database>, mut manifest: Manifest) -> anyhow::Result<()> {
        // No flush in between: every frame of the database lands in a segment it records.
        let _serial = self.flush_lock.lock().await;
        let _one = self.manifest_lock.lock().await;
        // Frames of an earlier stay here, which another node ended: not part of what it left.
        {
            let mut p = self.pending.lock();
            if p.ends.remove(&db.id).is_some() {
                p.data = filter_frames(&p.data, |id| id != db.id);
            }
        }
        let stay = Arc::new(());
        let sink = Arc::new(ShipSink { shipper: self.clone(), db: db.id.clone(), stay: Arc::downgrade(&stay) });
        let own = Arc::downgrade(&stay);
        let (feed_id, offset) = db.subscribe(sink);
        let log = self.log();
        // Sealed with the key of now.
        if let (crate::follows::Entry::Primary(whom), Some(seal)) = (self.followed(&db.id, &manifest), &self.cfg.seal) {
            manifest.follows = Some(seal.seal(&db.id, &serde_json::to_vec(&whom)?));
        }
        manifest.end = offset;
        manifest.node = Some(log.clone());
        manifest.after_seq = self.last_seq();
        // Record ownership right away so a crash before the first lazy manifest is recoverable.
        let version = match self.cas_manifest(&db.id, &manifest).await {
            Ok(Some(v)) => v,
            Ok(None) => {
                db.unsubscribe(feed_id);
                anyhow::bail!("database {} was taken over by another node while it loaded", db.id);
            }
            Err(e) => {
                db.unsubscribe(feed_id);
                return Err(e);
            }
        };
        manifest.version = Some(version);
        let (durable, rx) = watch::channel(offset);
        let me = Arc::downgrade(self);
        *db.durability.lock() = Some(crate::database::Durability {
            durable: rx,
            kick: Arc::new(move || {
                if let Some(s) = me.upgrade() {
                    s.kick();
                }
            }),
            shipper: Arc::downgrade(self),
            stay: own,
        });
        self.dbs.lock().insert(db.id.clone(), DbLog { manifest, durable, dirty: false, feed_id, stay, named: Some(log), replaced: 0 });
        Ok(())
    }

    /// Stop shipping: flush, write the final manifest. Call after the database stopped serving.
    /// The final manifest names no log: everything is in the segments it lists, so the next
    /// owner has nothing to fence. An error leaves it shipped or not ([`Shipper::log_stats`]): one
    /// that isn't any more must not serve again. Runs on the caller's task: one that isn't dropped.
    pub async fn detach(self: &Arc<Self>, db: &Database) -> anyhow::Result<Manifest> {
        self.flush().await?;
        let _one = self.manifest_lock.lock().await;
        let log = self.dbs.lock().remove(&db.id);
        let Some(log) = log else { anyhow::bail!("database {} is not attached", db.id) };
        db.unsubscribe(log.feed_id);
        *db.durability.lock() = None;
        let mut m = log.manifest;
        m.node = None;
        m.after_seq = 0;
        match self.cas_manifest(&db.id, &m).await {
            Ok(Some(v)) => m.version = Some(v),
            Ok(None) => tracing::warn!(db = db.id, "another node took this database over while it unloaded"),
            // Still named by its manifest: the next owner fences this log and replays it.
            Err(e) => tracing::warn!(db = db.id, error = %e, "the final manifest write failed; the next owner recovers from the log"),
        }
        Ok(m)
    }

    /// Stop shipping a database without a final manifest (it couldn't be unloaded cleanly): its
    /// manifest still names this node's log, so whoever loads it next fences the log and replays
    /// what was flushed.
    pub fn abandon(&self, db: &Database) {
        if let Some(log) = self.dbs.lock().remove(&db.id) {
            db.unsubscribe(log.feed_id);
        }
        *db.durability.lock() = None;
    }

    /// Watch the durable (flushed to object storage) stream offset of a database.
    pub fn durable(&self, db: &str) -> Option<watch::Receiver<u64>> {
        self.dbs.lock().get(db).map(|l| l.durable.subscribe())
    }

    /// Ask for an early flush (a client waits for durability).
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    pub fn manifest(&self, db: &str) -> Option<Manifest> {
        self.dbs.lock().get(db).map(|l| l.manifest.clone())
    }

    /// Flush everything buffered as one segment. It's every database's, so it's written to its end
    /// whatever becomes of the caller.
    pub async fn flush(self: &Arc<Self>) -> anyhow::Result<()> {
        let turn = self.flush_lock.clone().lock_owned().await;
        to_its_end("a redis log flush", self.clone().flush_now(turn)).await
    }

    async fn flush_now(self: Arc<Self>, _turn: OwnedMutexGuard<()>) -> anyhow::Result<()> {
        loop {
            let mut taken = Taken { shipper: &self, p: std::mem::take(&mut *self.pending.lock()) };
            let p = &mut taken.p;
            if p.data.is_empty() {
                return Ok(());
            }
            let log = self.log();
            // Databases about to write into this log for the first time get manifests naming it.
            let stale: Vec<String> = {
                let dbs = self.dbs.lock();
                p.ends.keys().filter(|id| dbs.get(*id).is_some_and(|l| l.named.as_ref() != Some(&log))).cloned().collect()
            };
            for id in &stale {
                self.store_manifest(id).await?;
            }
            // Frames of databases taken over (now, or while they waited) stay out of the log.
            let gone = {
                let dbs = self.dbs.lock();
                p.ends.keys().any(|id| !dbs.contains_key(id))
            };
            if gone {
                let dbs = self.dbs.lock();
                p.data = filter_frames(&p.data, |db| dbs.contains_key(db));
                p.ends.retain(|id, _| dbs.contains_key(id));
                if p.data.is_empty() {
                    continue;
                }
            }
            let seq = self.next_seq.load(Ordering::SeqCst);
            let level = self.cfg.zstd_level;
            let raw = p.data.clone();
            let data = if raw.len() > 64 << 10 {
                tokio::task::spawn_blocking(move || zstd::encode_all(&raw[..], level)).await??
            } else {
                zstd::encode_all(&raw[..], level)?
            };
            let key = segment_key(&log, seq);
            let data = Bytes::from(data);
            if !self.put_segment(&key, &data).await {
                // Another node took a database of this log over and fenced it: on to a new log.
                // These frames go there, behind manifests that name it.
                let next = new_log(&self.node);
                tracing::warn!(log, seq, next, "this node's redis log was fenced by a takeover; continuing on a new log");
                // Name and number at once: a manifest with the new name and the old number would
                // hide the new log's segments.
                let _dbs = self.dbs.lock();
                self.former_logs.lock().push(std::mem::replace(&mut *self.log.lock(), next));
                self.next_seq.store(1, Ordering::SeqCst);
                continue;
            }
            self.bytes_put.fetch_add(data.len() as u64, Ordering::Relaxed);
            self.objects_put.fetch_add(1, Ordering::Relaxed);
            let mut dbs = self.dbs.lock();
            // With the databases' manifests held: none says it covers this segment without listing it.
            self.next_seq.store(seq + 1, Ordering::SeqCst);
            for (db, end) in std::mem::take(p).ends {
                let Some(l) = dbs.get_mut(&db) else { continue };
                match l.manifest.segments.last_mut() {
                    Some(last) if last.node == log && last.seq == seq => last.end = end,
                    _ => l.manifest.segments.push(SegRef { node: log.clone(), seq, end }),
                }
                l.manifest.end = end;
                l.dirty = true;
                l.durable.send_replace(end);
            }
            return Ok(());
        }
    }

    /// Put frames back in front of whatever was buffered since.
    fn requeue(&self, p: Pending) {
        let mut cur = self.pending.lock();
        let mut data = p.data;
        data.extend_from_slice(&cur.data);
        cur.data = data;
        for (db, end) in p.ends {
            cur.ends.entry(db).or_insert(end);
        }
    }

    /// Write a segment create-only, retrying until storage answers. False: the key is taken by
    /// something else (a fence).
    async fn put_segment(&self, key: &str, data: &Bytes) -> bool {
        let mut backoff = Duration::from_millis(50);
        loop {
            // Ours too if an earlier attempt's answer was lost (`put_new` checks the bytes).
            let r = self.objects.put_new(key, data.clone()).await.map(|v| v.is_some());
            match r {
                Ok(ours) => return ours,
                Err(e) => {
                    tracing::warn!(error = %e, key, "segment upload failed, retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            }
        }
    }

    /// Compare-and-swap `id`'s manifest from the version in `m`. `None`: someone else wrote it.
    async fn cas_manifest(&self, id: &str, m: &Manifest) -> anyhow::Result<Option<ObjectVersion>> {
        let raw = Bytes::from(serde_json::to_vec(m)?);
        let key = manifest_key(id);
        // This very write counts too, if an earlier attempt's answer was lost (`put_if` checks).
        self.objects.put_if(&key, raw, m.version.as_ref()).await
    }

    /// The version of `id`'s stored manifest if this process wrote it. Storage can keep a write whose
    /// answer is lost (a timeout, a broken connection); the next one then finds a version this
    /// node doesn't know. A manifest that names a log of this process is its own: whoever takes a
    /// database over, or restores it, writes another name or none.
    async fn own_version(&self, id: &str) -> anyhow::Result<Option<ObjectVersion>> {
        let Some(m) = read_manifest(&self.objects, id).await? else { return Ok(None) };
        let own = m.node.is_some_and(|n| n == *self.log.lock() || self.former_logs.lock().contains(&n));
        Ok(m.version.filter(|_| own))
    }

    /// Store `id`'s manifest as this node knows it, naming the current log. False if the database
    /// isn't attached, or was taken over (it's dropped). Written to its end whatever becomes of
    /// the caller: a version stored but not noted here would look like another node's.
    async fn store_manifest(self: &Arc<Self>, id: &str) -> anyhow::Result<bool> {
        let one = self.manifest_lock.clone().lock_owned().await;
        to_its_end("a redis manifest write", self.clone().store_manifest_now(id.to_string(), one)).await
    }

    async fn store_manifest_now(self: Arc<Self>, id: String, _one: OwnedMutexGuard<()>) -> anyhow::Result<bool> {
        self.write_manifest(&id).await
    }

    /// With `manifest_lock` held.
    async fn write_manifest(self: &Arc<Self>, id: &str) -> anyhow::Result<bool> {
        let (log, mut m, replaced) = {
            let mut dbs = self.dbs.lock();
            let Some(l) = dbs.get_mut(id) else { return Ok(false) };
            // Name and number of one log ([`Shipper::flush_now`] changes both under `dbs`).
            let log = self.log();
            l.manifest.node = Some(log.clone());
            l.manifest.after_seq = self.last_seq();
            l.dirty = false;
            (log, l.manifest.clone(), l.replaced)
        };
        let stored = async {
            let stored = self.cas_manifest(id, &m).await?;
            if stored.is_some() {
                return Ok(stored);
            }
            let Some(own) = self.own_version(id).await? else { return Ok(None) };
            tracing::info!(db = id, "a manifest write whose answer was lost had gone through");
            m.version = Some(own);
            self.cas_manifest(id, &m).await
        };
        match stored.await {
            Ok(Some(v)) => {
                if let Some(l) = self.dbs.lock().get_mut(id) {
                    l.manifest.version = Some(v);
                    if l.replaced == replaced {
                        l.named = Some(log);
                    }
                }
                Ok(true)
            }
            Ok(None) => {
                self.fence_db(id);
                Ok(false)
            }
            Err(e) => {
                if let Some(l) = self.dbs.lock().get_mut(id) {
                    l.dirty = true;
                }
                Err(e)
            }
        }
    }

    /// Rewrite manifests of databases that changed (all of them with `force`).
    pub async fn write_manifests(self: &Arc<Self>, force: bool) -> anyhow::Result<()> {
        let after = self.last_seq();
        let todo: Vec<String> = {
            let dbs = self.dbs.lock();
            dbs.iter()
                // An idle database's stale `after_seq` would keep this node's segments alive.
                .filter(|(_, l)| force || l.dirty || after.saturating_sub(l.manifest.after_seq) >= MANIFEST_LAG)
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in todo {
            self.store_manifest(&id).await?;
        }
        Ok(())
    }

    pub fn codec(&self) -> Option<Arc<dyn SnapshotCodec>> {
        self.cfg.codec.clone()
    }

    pub fn log_stats(&self, db: &str) -> Option<LogStats> {
        let dbs = self.dbs.lock();
        let m = &dbs.get(db)?.manifest;
        let from = m.snapshots.last().map_or(0, |s| s.offset);
        Some(LogStats {
            bytes: m.end.saturating_sub(from),
            segments: m.segments.iter().filter(|s| s.end > from).count(),
            based: m.snapshots.is_empty() && m.base.is_some(),
        })
    }

    /// Snapshot an attached database at its current offset, and record it in the manifest
    /// (see [`Shipper::snapshotted`] for `retain_ms`). Writes wait while the keyspace is
    /// encoded; compression and upload don't. `None` without a codec, when nothing changed
    /// since the last snapshot, or when a script had the database for all of a second: the next round's then.
    pub async fn snapshot(self: &Arc<Self>, db: &Arc<Database>, retain_ms: i64) -> anyhow::Result<Option<SnapRef>> {
        let Some(codec) = self.cfg.codec.clone() else { return Ok(None) };
        let attached = self.dbs.lock().get(&db.id).map(|l| (l.manifest.clone(), Arc::downgrade(&l.stay)));
        let Some((m, stay)) = attached else { anyhow::bail!("database {} is not attached", db.id) };
        let (me, own, last) = (self.clone(), db.clone(), m.snapshots.last().map(|s| s.offset));
        let encoded = db.aside(0, Some(Duration::from_secs(1)), move |eng| {
            let (offset, selected) = (own.snapshot_point(), own.followed_db());
            let replaced = me.dbs.lock().get(&own.id).map_or(0, |l| l.replaced);
            if last == Some(offset) {
                return Ok(None);
            }
            let mut raw = Vec::new();
            codec.save(eng, &mut raw)?;
            anyhow::Ok(Some((offset, selected, replaced, raw)))
        });
        let Some(encoded) = encoded.await else {
            tracing::info!(db = db.id, "a redis database was busy all the while: its snapshot is made later");
            return Ok(None);
        };
        let Some((offset, selected, replaced, raw)) = encoded? else { return Ok(None) };
        let at_ms = redis_engine::util::now_ms();
        let key = self.put_snapshot(&db.id, offset, raw).await?;
        // The log up to the snapshot is in storage too, so the manifest stays consistent.
        self.flush().await?;
        let snap = SnapRef { key, offset, at_ms, selected };
        // An unload ended this stay: the database that has the name now may be another state of it.
        // Nor is this one of the state that a copy of a primary's took the place of meanwhile.
        if !self.snapshotted(&db.id, &stay, replaced, snap.clone(), retain_ms) {
            return Ok(None);
        }
        self.store_manifest(&db.id).await?;
        Ok(Some(snap))
    }

    /// Stores the encoded keyspace `raw` as a snapshot of `db`, under a key of its own: were there
    /// one with that key already, it stays and this fails.
    async fn put_snapshot(&self, db: &str, offset: u64, raw: Vec<u8>) -> anyhow::Result<String> {
        let level = self.cfg.zstd_level.max(3);
        let data = Bytes::from(tokio::task::spawn_blocking(move || zstd::encode_all(&raw[..], level)).await??);
        let (key, size) = (snapshot_key(db, offset, &self.log()), data.len() as u64);
        if self.objects.put_new(&key, data).await?.is_none() {
            anyhow::bail!("there is a snapshot {key} already");
        }
        self.bytes_put.fetch_add(size, Ordering::Relaxed);
        self.objects_put.fetch_add(1, Ordering::Relaxed);
        Ok(key)
    }

    /// What a branch or a restore in place starts from: the [`history`] of `source` up to the end
    /// of `m`, which `state` holds. Restored or branched over and over without being used in
    /// between, a database has no snapshot to shorten its history at: it gets one here.
    pub(crate) async fn start_from(&self, m: &Manifest, source: &str, state: &Database, since_ms: i64) -> anyhow::Result<Box<Manifest>> {
        let mut h = history(m, source, m.end, since_ms);
        if h.depth() >= MAX_DEPTH
            && let Some(codec) = &self.cfg.codec
        {
            let mut raw = Vec::new();
            codec.save(&state.engine(0), &mut raw)?;
            let at_ms = redis_engine::util::now_ms();
            let key = self.put_snapshot(source, m.end, raw).await?;
            h = Manifest { snapshots: vec![SnapRef { key, offset: m.end, at_ms, selected: m.selected }], stream: h.stream, end: m.end, ..Default::default() };
        }
        Ok(Box::new(h))
    }

    /// Record a snapshot. What no moment of the last `retain_ms` needs is dropped from the
    /// manifest ([`trim`]): the log from before the first snapshot stays until a snapshot is that
    /// old. False: `stay` is over, or the state it was taken of (`replaced`: [`DbLog::replaced`] then).
    fn snapshotted(&self, db: &str, stay: &Weak<()>, replaced: u64, snap: SnapRef, retain_ms: i64) -> bool {
        let mut dbs = self.dbs.lock();
        let Some(l) = dbs.get_mut(db).filter(|l| Arc::downgrade(&l.stay).ptr_eq(stay) && l.replaced == replaced) else { return false };
        // The newest is the last: a load starts from it.
        if l.manifest.snapshots.last().is_some_and(|s| s.offset > snap.offset) {
            return false;
        }
        let horizon = snap.at_ms - retain_ms;
        // Two snapshots of the same point (a periodic one racing the one on unload).
        if l.manifest.snapshots.last().is_some_and(|s| s.offset == snap.offset) {
            return true;
        }
        l.add_snapshot(db, snap, horizon);
        true
    }

    /// The keyspace of `db` becomes `fresh`'s, a copy of a Redis primary's: all of it is stored first,
    /// then it's swapped in, and it's a state of `db` once this is true. Until then a database that's
    /// loaded again has its state from before, and nothing written after the swap counts as durable.
    /// With `db`'s engine locked, `wanted` says whether it still is (nothing changed so far), and
    /// `commit` moves the stream on and answers the position after the copy ([`Database::copied`]).
    /// False: it isn't wanted, or `db` isn't shipped any more.
    pub async fn replace(self: &Arc<Self>, db: &Arc<Database>, fresh: Arc<Database>, wanted: impl FnOnce(&Engine) -> bool + Send + 'static, commit: impl FnOnce() -> u64 + Send + 'static) -> anyhow::Result<bool> {
        let Some(codec) = self.cfg.codec.clone() else { anyhow::bail!("a copy of another server needs snapshots to be stored") };
        if !self.ships(db) {
            return Ok(false);
        }
        let (at, copy) = (db.stream_offset(), fresh.clone());
        let raw = tokio::task::spawn_blocking(move || {
            let mut raw = Vec::new();
            codec.save(&copy.engine(0), &mut raw).map(|()| raw)
        })
        .await??;
        let key = self.put_snapshot(&db.id, at, raw).await?;
        // A script can hold the engine for as long as it likes: nothing that other databases need is
        // held meanwhile, nor while the data changes places.
        let (me, own) = (self.clone(), db.clone());
        let swapped = tokio::task::spawn_blocking(move || {
            let swapped = {
                let (mut dst, mut src) = (own.engine(0), fresh.engine(0));
                if !wanted(&dst) {
                    return Ok(false);
                }
                crate::repl::move_in(&mut dst, &mut src)?;
                // (The data is the snapshot's, not the log's.)
                dst.take_effects();
                let stay = own.stay();
                let mut dbs = me.dbs.lock();
                match dbs.get_mut(&own.id).filter(|l| Arc::downgrade(&l.stay).ptr_eq(&stay)) {
                    // Nobody serves it any more, whatever it holds.
                    None => false,
                    Some(l) => {
                        let at_ms = redis_engine::util::now_ms();
                        let offset = commit();
                        // (No moment is given up here: the next snapshot looks which ones are too old.)
                        l.add_snapshot(&own.id, SnapRef { key, offset, at_ms, selected: 0 }, i64::MIN);
                        l.manifest.restored_ms = Some(at_ms);
                        l.manifest.position = own.position().filter(|_| me.cfg.seal.is_some());
                        // Nothing written from here on is stored before the manifest that has the copy.
                        l.named = None;
                        l.replaced += 1;
                        true
                    }
                }
            };
            // What was here before goes with it, now that nobody waits.
            drop(fresh);
            anyhow::Ok(swapped)
        })
        .await??;
        Ok(swapped && self.store_manifest(&db.id).await?)
    }

    /// Whether this very `db` is shipped, and not another stay of the database it is.
    pub(crate) fn ships(&self, db: &Database) -> bool {
        self.dbs.lock().get(&db.id).is_some_and(|l| Arc::downgrade(&l.stay).ptr_eq(&db.stay()))
    }

    /// What `m`, the manifest of database `id`, says about following.
    pub fn followed(&self, id: &str, m: &Manifest) -> crate::follows::Entry {
        crate::follows::open(self.cfg.seal.as_deref(), id, m.follows.as_deref())
    }

    /// Store whom `db` follows from now on (`None`: nobody), and where it is in that one's stream (`None`: as
    /// it was; nowhere, if it follows nobody). When this returns it's in storage. An error: it's
    /// as before here, and nothing is written to the log until storage says so too, since the new entry may
    /// have got there all the same (an answer can be lost), and a load that follows it would replace what
    /// was written. Nothing is stored, and nothing is wrong, where that isn't kept at all.
    pub async fn follow(self: &Arc<Self>, db: &Arc<Database>, whom: Option<&crate::follows::Whom>, position: Option<crate::follows::Position>) -> anyhow::Result<()> {
        let sealed = match (whom, &self.cfg.seal) {
            (Some(w), Some(seal)) => Some(seal.seal(&db.id, &serde_json::to_vec(w)?)),
            _ => None,
        };
        let (me, id, stay, nobody) = (self.clone(), db.id.clone(), db.stay(), whom.is_none());
        to_its_end("storing whom a redis database follows", async move {
            // (No segment is on its way that goes by the entry from before.)
            let _serial = me.flush_lock.lock().await;
            let _one = me.manifest_lock.lock().await;
            let enter = |entry: Option<String>, position: Option<crate::follows::Position>| {
                let mut dbs = me.dbs.lock();
                let l = dbs.get_mut(&id).filter(|l| Arc::downgrade(&l.stay).ptr_eq(&stay))?;
                l.named = None;
                l.dirty = true;
                Some((std::mem::replace(&mut l.manifest.follows, entry), std::mem::replace(&mut l.manifest.position, position)))
            };
            let known = me.dbs.lock().get(&id).and_then(|l| l.manifest.position.clone());
            let position = if nobody { None } else { position.or(known.clone()) };
            if sealed.is_none() && known == position && me.dbs.lock().get(&id).is_some_and(|l| Arc::downgrade(&l.stay).ptr_eq(&stay) && l.manifest.follows.is_none()) {
                return Ok(());
            }
            let Some((was, at)) = enter(sealed, position) else { anyhow::bail!("the database left this server") };
            let stored = me.write_manifest(&id).await;
            if matches!(stored, Ok(true)) {
                return Ok(());
            }
            if enter(was, at).is_some() {
                // (If this fails as well, whatever is written next sees to it.)
                let _ = me.write_manifest(&id).await;
            }
            stored.and_then(|_| anyhow::bail!("the database left this server"))
        })
        .await
    }

    /// Whom `db` follows, as it's kept.
    pub fn follows(&self, db: &Database) -> crate::follows::Entry {
        let m = self.dbs.lock().get(&db.id).and_then(|l| l.manifest.follows.clone());
        crate::follows::open(self.cfg.seal.as_deref(), &db.id, m.as_deref())
    }

    /// Where `db` is in its primary's stream, as it's kept.
    pub fn position(&self, db: &Database) -> Option<crate::follows::Position> {
        self.dbs.lock().get(&db.id).and_then(|l| l.manifest.position.clone())
    }

    /// Whether whom a database follows is kept here.
    pub fn keeps_follows(&self) -> bool {
        self.cfg.seal.is_some()
    }

    /// Whether what `db` is made of is stored, but for its log ([`Shipper::replace`]): stored now, if
    /// that was cut off. False if it isn't shipped any more.
    pub async fn settled(self: &Arc<Self>, db: &Database) -> anyhow::Result<bool> {
        if !self.ships(db) {
            return Ok(false);
        }
        let named = self.dbs.lock().get(&db.id).is_some_and(|l| l.named.is_some());
        Ok(named || self.store_manifest(&db.id).await?)
    }
}

impl DbLog {
    /// See [`Shipper::snapshotted`].
    fn add_snapshot(&mut self, db: &str, snap: SnapRef, horizon: i64) {
        let m = &mut self.manifest;
        if m.snapshots.is_empty() {
            // An in-place restore from before `restored_ms` can't tell which moments it undid.
            let leads_back = |b: &Base| b.history.is_some() && (b.restored_ms.is_some() || !b.db.starts_with(&format!("{db}.")));
            m.whole = m.base.as_ref().is_none_or(leads_back);
        }
        m.snapshots.push(snap);
        trim(m, horizon);
        if !m.whole {
            drop_before_snapshots(m);
        }
        shorten(m, MAX_DEPTH);
        self.dirty = true;
    }
}

fn seq_of(key: &str) -> Option<u64> {
    key.rsplit('/').next()?.strip_suffix(".zst")?.parse().ok()
}

/// How far to restore.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Until {
    /// Stop before frames ending after this stream offset.
    pub offset: Option<u64>,
    /// Stop before frames executed after this Unix ms.
    pub time_ms: Option<i64>,
}

impl Until {
    pub const LATEST: Until = Until { offset: None, time_ms: None };

    pub fn time(ms: i64) -> Self {
        Self { offset: None, time_ms: Some(ms) }
    }

    fn allows(&self, f: &Frame) -> bool {
        self.offset.is_none_or(|o| f.end() <= o) && self.time_ms.is_none_or(|t| f.at_ms <= t)
    }

    fn allows_snap(&self, s: &SnapRef) -> bool {
        self.offset.is_none_or(|o| s.offset <= o) && self.time_ms.is_none_or(|t| s.at_ms <= t)
    }
}

/// A database's manifest, with the version a compare-and-swap of it needs.
pub async fn read_manifest(objects: &Objects, id: &str) -> anyhow::Result<Option<Manifest>> {
    match objects.get_versioned(&manifest_key(id)).await? {
        Some((raw, v)) => Ok(Some(Manifest { version: Some(v), ..serde_json::from_slice(&raw)? })),
        None => Ok(None),
    }
}

/// Write a manifest that must not exist yet (a new branch, an archive). False: it does.
pub async fn create_manifest(objects: &Objects, id: &str, m: &Manifest) -> anyhow::Result<bool> {
    Ok(objects.put_if(&manifest_key(id), Bytes::from(serde_json::to_vec(m)?), None).await?.is_some())
}

/// Replace a manifest read as `m.version` (`None`: one that doesn't exist yet). False: it
/// changed meanwhile.
pub async fn replace_manifest(objects: &Objects, id: &str, m: &Manifest) -> anyhow::Result<bool> {
    Ok(objects.put_if(&manifest_key(id), Bytes::from(serde_json::to_vec(m)?), m.version.as_ref()).await?.is_some())
}

/// Segments of `log` after `after_seq` (and before `fence`), in order, without fences.
pub async fn later_segments(objects: &Objects, log: &str, after_seq: u64, fence: Option<u64>) -> anyhow::Result<Vec<u64>> {
    let mut later: Vec<u64> = objects
        .list(&format!("redis/seg/{log}/"))
        .await?
        .iter()
        .filter(|(_, size)| *size > 0)
        .filter_map(|(k, _)| seq_of(k))
        .filter(|s| *s > after_seq && fence.is_none_or(|f| *s < f))
        .collect();
    later.sort_unstable();
    Ok(later)
}

/// Fence `log` (a database's last owner's): put an empty object at its next segment number, so
/// its writer can't add to it any more. Returns that number: every segment of the log below it
/// is all there will ever be. A log fenced already keeps its fence.
pub async fn fence_log(objects: &Objects, log: &str, after_seq: u64) -> anyhow::Result<u64> {
    loop {
        let listed: Vec<(u64, u64)> = objects.list(&format!("redis/seg/{log}/")).await?.iter().filter_map(|(k, size)| Some((seq_of(k)?, *size))).collect();
        if let Some(fence) = listed.iter().filter(|(_, size)| *size == 0).map(|(s, _)| *s).min() {
            return Ok(fence);
        }
        let next = listed.iter().map(|(s, _)| *s).max().unwrap_or(0).max(after_seq) + 1;
        if objects.put_new(&segment_key(log, next), Bytes::new()).await?.is_some() {
            return Ok(next);
        }
        // The writer got there first (or this very fence, its answer lost): look again.
    }
}

/// Load a database's latest state from object storage to serve it (the node is taking it on).
/// The log its manifest names (its last owner's, which may still be running) is fenced first
/// ([`fence_log`]), so the state loaded holds every write that owner ever made durable. Returns
/// its manifest, with `end` set to the restored offset and the version [`Shipper::attach`]
/// compares against (a database without a manifest starts empty).
///
/// A log with a gap is loaded up to it, and the database goes on from there. What comes after the gap
/// stays in an archive of its own, as after a restore in place, for as long as those do.
pub async fn restore(objects: &Objects, db: &Arc<Database>, codec: Option<&dyn SnapshotCodec>) -> anyhow::Result<Manifest> {
    let id = db.id.clone();
    let mut st = Replay { to_a_gap: true, ..Default::default() };
    let mut m = match read_manifest(objects, &id).await? {
        Some(m) => {
            if m.follows.is_some() {
                // Its primary says what goes, and when: nothing expires by itself, from the first key on.
                db.as_replica();
            }
            let fence = match &m.node {
                Some(log) => Some(fence_log(objects, log, m.after_seq).await?),
                None => None,
            };
            let version = m.version.clone();
            let whole = m.clone();
            let mut m = replay(objects, &id, m, db, Until::LATEST, codec, &mut st, fence).await?;
            m.version = version;
            if st.gap.is_some() || st.jumped {
                let at_ms = redis_engine::util::now_ms();
                let archive = format!("{id}.{at_ms}");
                match st.gap {
                    Some(gap) => tracing::error!(db = id, loaded_to = st.applied, goes_on_at = gap, archive, "a redis log has a gap: the database is loaded up to it, the rest is kept in an archive"),
                    None => tracing::warn!(db = id, archive, "a redis log's positions had jumped: the database is loaded from its last snapshot, what was before is kept in an archive"),
                }
                let kept = Manifest { stream: Some(whole.stream.clone().unwrap_or_else(|| id.clone())), version: None, follows: None, position: None, ..whole };
                anyhow::ensure!(create_manifest(objects, &archive, &kept).await?, "the archive {archive} exists already; try again");
                m.restored_ms = Some(at_ms);
                m.position = None;
            }
            if m.follows.is_none() {
                // It's a primary from here on, and writes what's nobody else's.
                m.position = None;
            }
            m
        }
        None => Manifest::default(),
    };
    db.set_offset(st.applied);
    m.end = st.applied;
    m.selected = st.dbsel;
    m.last_ms = st.last_ms;
    Ok(m)
}

/// Load the state of database `source` as of `until` into `db` (point-in-time restore when
/// `source` is `db`'s own id, branching when it's another database), reading only: the newest
/// snapshot the target allows, then log frames up to the target. Branches restore their parent's
/// history up to the branch point first. Also reads the segments that the last owning node wrote
/// after the manifest (crash recovery, or a primary that is running).
///
/// A moment an in-place restore undid is read from that restore's archive: the database as it was
/// then, not as the restore left it.
pub async fn restore_at(objects: &Objects, source: &str, db: &Arc<Database>, until: Until, codec: Option<&dyn SnapshotCodec>) -> anyhow::Result<Manifest> {
    let mut st = Replay::default();
    let mut source = source.to_string();
    let (mut from, mut upto) = read_with_log(objects, &source).await?;
    while let Some(archive) = until.time_ms.zip(from.as_ref()).and_then(|(t, m)| undone_at(m, t)).map(|b| b.db.clone()) {
        (from, upto) = read_with_log(objects, &archive).await?;
        if from.is_none() {
            anyhow::bail!("{source}: the requested point was undone by a restore, whose archive {archive} is gone");
        }
        source = archive;
    }
    let mut m = match from {
        Some(m) => replay(objects, &source, m, db, until, codec, &mut st, upto).await?,
        None => Manifest::default(),
    };
    db.set_offset(st.applied);
    m.end = st.applied;
    m.selected = st.dbsel;
    Ok(m)
}

/// A manifest, and the number up to which (without it) the log it names was written then. A database that
/// becomes another state (a restore in place, a copy of a primary's) has a manifest that says so before
/// anything of that state is in a log: what a reader finds in the log later may follow data that this
/// manifest doesn't have.
async fn read_with_log(objects: &Objects, id: &str) -> anyhow::Result<(Option<Manifest>, Option<u64>)> {
    let mut from = read_manifest(objects, id).await?;
    loop {
        let Some(m) = &from else { return Ok((None, None)) };
        let Some(log) = &m.node else { return Ok((from, None)) };
        let upto = later_segments(objects, log, m.after_seq, None).await?.last().map_or(m.after_seq, |s| *s) + 1;
        let Some(now) = read_manifest(objects, id).await? else { anyhow::bail!("{id} was deleted while it was read") };
        if now.restored_at() == m.restored_at() {
            return Ok((from, Some(upto)));
        }
        from = Some(now);
    }
}

#[derive(Default)]
struct Replay {
    applied: u64,
    dbsel: u16,
    last_ms: i64,
    /// Load up to a gap in the log rather than not at all ([`restore`]).
    to_a_gap: bool,
    /// Where the log goes on after one that was found.
    gap: Option<u64>,
    /// The log's positions had jumped down before the snapshot it was loaded from ([`renumbered`]).
    jumped: bool,
}

/// Segments fetched ahead while replaying (cold-start latency is mostly GET round trips).
const PREFETCH: usize = 8;

/// The log's positions only go up. Where a segment ends below the one before it, and `snap` was taken
/// after that, the segments before come after the snapshot by number only: how many of the first ones
/// that is. They're no part of what follows it. By time, but only of one clock: the snapshot has to be of
/// the very process that wrote the first frame after the step down.
async fn renumbered(objects: &Objects, id: &str, m: &Manifest, snap: &SnapRef) -> anyhow::Result<usize> {
    let Some(jump) = m.segments.windows(2).rposition(|w| w[1].end < w[0].end).map(|i| i + 1) else { return Ok(0) };
    if m.segments[..jump].iter().all(|s| s.end <= snap.offset) || !snap.key.contains(&format!("-{}.", m.segments[jump].node)) {
        return Ok(0);
    }
    let first = &m.segments[jump];
    let key = segment_key(&first.node, first.seq);
    let Some(data) = objects.get(&key).await? else { anyhow::bail!("segment {key} is missing") };
    let raw = tokio::task::spawn_blocking(move || zstd::decode_all(&data[..])).await??;
    let later = frames(&raw).find(|f| f.db == id).is_some_and(|f| f.at_ms <= snap.at_ms);
    if later {
        tracing::warn!(db = id, segments = jump, snapshot = snap.offset, "segments from before a jump of the log's positions are left out: the snapshot is later");
    }
    Ok(if later { jump } else { 0 })
}

#[allow(clippy::too_many_arguments)]
fn replay<'a>(
    objects: &'a Objects,
    id: &'a str,
    mut m: Manifest,
    db: &'a Arc<Database>,
    until: Until,
    codec: Option<&'a dyn SnapshotCodec>,
    st: &'a mut Replay,
    fence: Option<u64>,
) -> futures::future::BoxFuture<'a, anyhow::Result<Manifest>> {
    Box::pin(async move {
        let stream = m.stream.clone().unwrap_or_else(|| id.to_string());
        let id = stream.as_str();
        let mut before = 0;
        if let Some(snap) = m.snapshots.iter().rev().find(|s| until.allows_snap(s)).cloned() {
            before = renumbered(objects, id, &m, &snap).await?;
            if before > 0 && st.to_a_gap {
                // Out of the manifest as well ([`restore`] keeps it as it was): what led to the copy isn't
                // this history's.
                m.segments.drain(..std::mem::take(&mut before));
                let at = m.snapshots.iter().position(|s| s.key == snap.key).unwrap_or(0);
                m.snapshots.drain(..at);
                m.whole = false;
                drop_before_snapshots(&mut m);
                st.jumped = true;
            }
            let codec = codec.ok_or_else(|| anyhow::anyhow!("snapshot {} needs a snapshot codec", snap.key))?;
            let data = objects.get(&snap.key).await?.ok_or_else(|| anyhow::anyhow!("snapshot {} is missing", snap.key))?;
            let data = tokio::task::spawn_blocking(move || zstd::decode_all(&data[..])).await??;
            // (Much at once, on a thread that others need.)
            steps::aside(|| codec.load(db, &data))?;
            st.applied = snap.offset;
            st.last_ms = snap.at_ms;
            st.dbsel = snap.selected;
        } else if !m.snapshots.is_empty() && !m.whole {
            anyhow::bail!("{id}: the requested point is older than the retained history");
        } else if let Some(base) = m.base.clone() {
            let lim = Until { offset: Some(until.offset.map_or(base.offset, |o| o.min(base.offset))), time_ms: until.time_ms };
            let parent = match base.history {
                Some(h) => *h,
                None => read_manifest(objects, &base.db).await?.unwrap_or_default(),
            };
            let to_a_gap = std::mem::take(&mut st.to_a_gap);
            replay(objects, &base.db, parent, db, lim, codec, st, None).await?;
            st.to_a_gap = to_a_gap;
            if st.applied < base.offset && until.offset.is_none_or(|o| o >= base.offset) && until.time_ms.is_none() {
                anyhow::bail!("{id}: parent {} history ends at {} before the branch point {}", base.db, st.applied, base.offset);
            }
        }
        let mut segs = m.segments[before..].to_vec();
        if let Some(node) = &m.node {
            let later = later_segments(objects, node, m.after_seq, fence).await?;
            segs.extend(later.into_iter().map(|seq| SegRef { node: node.clone(), seq, end: 0 }));
        }
        let mut seen = HashSet::new();
        // Listed segments that end before what's already applied are skipped without fetching.
        let applied = st.applied;
        segs.retain(|s| seen.insert((s.node.clone(), s.seq)) && (s.end == 0 || s.end > applied));
        let mut fetched = futures::stream::iter(segs)
            .map(|seg| async move {
                let key = segment_key(&seg.node, seg.seq);
                let Some(data) = objects.get(&key).await? else {
                    anyhow::bail!("segment {key} is missing");
                };
                let raw = tokio::task::spawn_blocking(move || zstd::decode_all(&data[..])).await??;
                anyhow::Ok((seg, key, raw))
            })
            .buffered(PREFETCH);
        while let Some(r) = fetched.next().await {
            let (seg, key, raw) = r?;
            let at = (seg.node.clone(), seg.seq);
            let mut effects = Vec::new();
            let mut found = None;
            let mut stop = false;
            for f in frames(&raw) {
                if f.db != id || f.end() <= st.applied {
                    continue;
                }
                // Past what this history has of the segment: it was cut at a gap.
                if seg.end != 0 && f.start >= seg.end {
                    break;
                }
                if !until.allows(&f) {
                    stop = true;
                    break;
                }
                if f.start > st.applied && st.to_a_gap {
                    st.gap = Some(f.start);
                    stop = true;
                    break;
                }
                if f.start != st.applied {
                    anyhow::bail!("log gap for {id}: have {}, segment {key} continues at {}", st.applied, f.start);
                }
                parse_stream(f.data, &mut st.dbsel, &mut effects)?;
                st.applied = f.end();
                st.last_ms = f.at_ms;
                found = Some(f.end());
            }
            if let Some(end) = found
                && !m.segments.iter().any(|s| s.node == seg.node && s.seq == seg.seq)
            {
                m.segments.push(SegRef { end, ..seg });
            }
            if !effects.is_empty() {
                steps::aside(|| db.engine(0).apply_all(&effects));
            }
            if st.gap.is_some() {
                // This segment up to the gap, if it has anything before it, and none after it.
                let at = m.segments.iter().position(|s| s.node == at.0 && s.seq == at.1).unwrap_or(m.segments.len());
                if let (Some(end), Some(s)) = (found, m.segments.get_mut(at)) {
                    s.end = end;
                }
                m.segments.truncate(at + usize::from(found.is_some()));
            }
            if stop {
                break;
            }
        }
        Ok(m)
    })
}

/// What a garbage collection pass did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GcStats {
    pub manifests: usize,
    /// Unreferenced objects found this pass (deleted once they've stayed so for `min_age`).
    pub unreferenced: usize,
    pub deleted: usize,
    pub deleted_bytes: u64,
}

const GC_STATE: &str = "redis/gc/pending.json";

fn mark(m: &Manifest, keep: &mut HashSet<String>, after: &mut HashMap<String, u64>) {
    keep.extend(m.snapshots.iter().map(|s| s.key.clone()));
    keep.extend(m.segments.iter().map(|s| segment_key(&s.node, s.seq)));
    if let Some(node) = &m.node {
        let a = after.entry(node.clone()).or_insert(u64::MAX);
        *a = (*a).min(m.after_seq);
    }
    if let Some(h) = m.base.as_ref().and_then(|b| b.history.as_deref()) {
        mark(h, keep, after);
    }
}

/// Delete segments and snapshots that no manifest references. Deletion is two-phase: an object
/// must be found unreferenced by passes at least `min_age` apart, so references that appear
/// while a pass runs (a branch being made, a manifest not yet rewritten) keep it. Run from one
/// place per bucket, every `min_age` or so.
///
/// `retain_ms`: a database's restore window (`None`: not a database). Databases drop what's older
/// at each snapshot; one that nobody is serving takes none, so it's done here.
pub async fn collect_garbage(objects: &Objects, min_age: Duration, retain_ms: impl Fn(&str) -> Option<i64>) -> anyhow::Result<GcStats> {
    let now = redis_engine::util::now_ms();
    // List candidates before reading manifests: whatever a manifest written after this refers
    // to is either already listed and marked below, or new and not a candidate.
    let mut candidates = objects.list("redis/seg/").await?;
    candidates.extend(objects.list("redis/db/").await?.into_iter().filter(|(k, _)| k.contains("/snap/")));
    let mut pending: HashMap<String, i64> = match objects.get(GC_STATE).await? {
        Some(raw) => serde_json::from_slice(&raw).unwrap_or_default(),
        None => HashMap::new(),
    };
    let mut st = GcStats::default();
    let (mut keep, mut after) = (HashSet::new(), HashMap::new());
    for (key, _) in objects.list("redis/db/").await? {
        let Some(id) = key.strip_prefix("redis/db/").and_then(|k| k.strip_suffix("/manifest.json")) else { continue };
        let Some(m) = read_manifest(objects, id).await.map_err(|e| anyhow::anyhow!("{key}: {e}"))? else { continue };
        mark(&m, &mut keep, &mut after);
        // What this drops is marked above: the next pass finds it unreferenced.
        if m.node.is_none()
            && (m.whole || m.snapshots.len() > 1)
            && let Some(retain_ms) = retain_ms(id)
        {
            let mut less = m.clone();
            trim(&mut less, now - retain_ms);
            // A node loading it just now goes first: it loads again if this went first.
            if less != m && let Err(e) = replace_manifest(objects, id, &less).await {
                tracing::warn!(db = id, error = %e, "dropping redis history past its window failed");
            }
        }
        st.manifests += 1;
    }
    // What a manifest let go of while this pass read them counts from here, not from its start: the wait
    // is whole however long a pass takes.
    let read = redis_engine::util::now_ms();
    let live = |key: &str| {
        keep.contains(key)
            || key.strip_prefix("redis/seg/").and_then(|k| k.split_once('/')).is_some_and(|(node, _)| {
                // Possibly newer frames of a database whose manifest is lazy (or crash recovery).
                after.get(node).is_some_and(|a| seq_of(key).is_some_and(|s| s > *a))
            })
    };
    let cutoff = if min_age.is_zero() { read } else { now - min_age.as_millis() as i64 };
    let mut next = HashMap::new();
    let mut doomed = Vec::new();
    for (key, size) in candidates {
        if live(&key) {
            continue;
        }
        st.unreferenced += 1;
        let since = pending.remove(&key).unwrap_or(read);
        if since <= cutoff {
            doomed.push((key, size));
        } else {
            next.insert(key, since);
        }
    }
    let results = futures::stream::iter(doomed.into_iter().map(|(key, size)| async move { objects.delete(&key).await.map(|()| size) }))
        .buffer_unordered(16)
        .collect::<Vec<_>>()
        .await;
    for r in results {
        let size = r?;
        st.deleted += 1;
        st.deleted_bytes += size;
    }
    objects.put(GC_STATE, Bytes::from(serde_json::to_vec(&next)?)).await?;
    Ok(st)
}
