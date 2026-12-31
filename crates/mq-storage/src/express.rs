//! Logs stored directly in S3 Express One Zone (a directory bucket): the "no keepers"
//! deployment, where single-digit-millisecond object writes replace the keeper quorum.
//!
//! Layout under `{prefix}/{log}/` (`{log}` encoded as in [`crate::tier`]):
//!
//! - `{index:020}`: one object per append batch, written with put-if-absent
//!   (`PutMode::Create`). Two writers can never both write the same index, which is what fences
//!   a deposed owner: its next put collides with an object the new owner already wrote.
//! - `seg/{first:020}-{end:020}`: batches merged by background compaction (segment format of
//!   [`crate::tier`]).
//! - `epoch`: JSON `{epoch, first}` marker: the last owner's epoch and the truncation point.
//!
//! On open the new owner finds the tail `T` and claims it with a *fence marker*, an empty batch
//! at index `T` (it occupies one index, so offsets skip one value per ownership change). The old
//! owner's next put lands on `T` and fails, so it learns it is fenced before acknowledging
//! anything. Fence markers are never deleted (they are 24 bytes), so a paused old owner can't
//! slip a write into an index after compaction.
//!
//! With [`ExpressConfig::group`], appends of every log go to one shared stream first and reach
//! the log's own directory later in large batches (see [`crate::group`]); the log's directory
//! then also holds *links* (a marker plus the stream they point to) and, after a clean close, a
//! closing marker. Opening a log whose last link isn't followed by a marker first copies what that
//! stream holds for it.

use crate::group::{self, Group, GroupConfig, GroupErr, Record, Requests};
use crate::quorum::FencedError;
use crate::stats::{Metrics, StorageStats};
use crate::tier::{self, Cache, SegmentData};
use anyhow::{Context, bail};
use async_trait::async_trait;
use bytes::{Buf, BufMut, Bytes, BytesMut};
use futures_util::{StreamExt, TryStreamExt};
use mq_core::log::{LastUse, Log, LogStore, crc32};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, UpdateVersion};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

const BATCH_MAGIC: u32 = 0x5251_4231; // "RQB1"
const HEADER_LEN: usize = 24;
/// A link: a marker followed by `[stream u64][from seq u64]`.
const LINK_LEN: usize = HEADER_LEN + 16;

/// Configuration of an [`S3ExpressStore`].
#[derive(Clone, Debug)]
pub struct ExpressConfig {
    /// A directory bucket ([`S3ExpressStore::directory_bucket`]); `InMemory` or
    /// `LocalFileSystem` in tests (both support put-if-absent).
    pub store: Arc<dyn ObjectStore>,
    pub prefix: String,
    /// Target size of compacted segments.
    pub segment_bytes: u64,
    /// Batches younger than this are not compacted.
    pub compact_after: Duration,
    /// Compact once this many old batches are waiting (or `segment_bytes` of them).
    pub compact_min_batches: usize,
    /// Bytes of decoded objects cached for reads.
    pub cache_bytes: u64,
    /// Recently appended bytes per log kept in memory for tail reads.
    pub tail_bytes: usize,
    /// Group appends of all logs into one stream per store (`None`: one object per append).
    pub group: Option<GroupConfig>,
}

impl ExpressConfig {
    pub fn new(store: Arc<dyn ObjectStore>, prefix: impl Into<String>) -> Self {
        ExpressConfig {
            store,
            prefix: prefix.into(),
            segment_bytes: 8 << 20,
            compact_after: Duration::from_secs(60),
            compact_min_batches: 64,
            cache_bytes: 128 << 20,
            tail_bytes: 4 << 20,
            group: None,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct Marker {
    epoch: u64,
    first: u64,
}

struct Ctx {
    cfg: ExpressConfig,
    cache: Cache,
    metrics: Metrics,
    requests: Arc<Requests>,
    group: Option<Arc<Group>>,
    /// `{prefix}/_streams`.
    streams: Path,
    /// Streams of other writers that logs opened here still need.
    drains: Mutex<HashMap<u64, Arc<Drain>>>,
    /// Bytes of their entries in memory, at most half of what the logs may stage.
    held: Arc<AtomicUsize>,
    again: tokio::sync::Semaphore,
    /// Records copied at a time, of all logs.
    copies: tokio::sync::Semaphore,
    /// Turns to read heads: a restart opens hundreds of logs at once, and none waits for copies.
    looks: tokio::sync::Semaphore,
    /// Room for what logs are reading ahead, in quarters of a megabyte.
    ahead: tokio::sync::Semaphore,
    sweeps: std::sync::Once,
}

/// [`LogStore`] on S3 Express One Zone with fencing by index.
pub struct S3ExpressStore {
    ctx: Arc<Ctx>,
    open: Mutex<HashMap<String, Weak<ExpressLog>>>,
    /// Logs of this store, including closed ones still materializing what they staged.
    shared: Mutex<HashMap<String, Weak<Shared>>>,
}

impl S3ExpressStore {
    pub fn new(cfg: ExpressConfig) -> Arc<Self> {
        let cache = Cache::new(cfg.cache_bytes);
        let streams = streams_root(&cfg.prefix);
        let requests = Arc::new(Requests::default());
        let group = cfg.group.clone().map(|g| Group::new(g, cfg.store.clone(), streams.clone(), requests.clone()));
        let ctx = Arc::new(Ctx { cfg, cache, metrics: Metrics::default(), requests, group, streams, drains: Mutex::default(), held: Arc::default(), again: tokio::sync::Semaphore::new(AGAIN_PARALLEL), copies: tokio::sync::Semaphore::new(COPIES), looks: tokio::sync::Semaphore::new(HEADS), ahead: tokio::sync::Semaphore::new(AHEAD_ROOM), sweeps: std::sync::Once::new() });
        Arc::new(S3ExpressStore { ctx, open: Mutex::new(HashMap::new()), shared: Mutex::new(HashMap::new()) })
    }

    /// Requests made so far, by kind.
    pub fn requests(&self) -> &Requests {
        &self.ctx.requests
    }

    /// An S3 Express One Zone directory bucket (`name--usw2-az1--x-s3`), with credentials from
    /// the environment. Conditional puts (`If-None-Match`) are on by default. Logs also need
    /// `If-Match`, which nobody has tried on one yet: do that before relying on it.
    pub fn directory_bucket(bucket: &str, region: &str) -> anyhow::Result<Arc<dyn ObjectStore>> {
        let s3 = object_store::aws::AmazonS3Builder::from_env().with_bucket_name(bucket).with_region(region).with_s3_express(true).build()?;
        Ok(Arc::new(s3))
    }

    pub async fn open_log(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<ExpressLog>> {
        {
            let mut open = self.open.lock();
            open.retain(|_, w| w.strong_count() > 0);
            if let Some(l) = open.get(key).and_then(Weak::upgrade)
                && (epoch == 0 || epoch == l.lease)
                && l.usable()
            {
                return Ok(l);
            }
        }
        // A closed handle of this log may still be materializing what it staged: let it finish,
        // so what it wrote is what we find.
        let closing = self.shared.lock().get(key).and_then(Weak::upgrade);
        if let Some(old) = closing {
            let closed = tokio::time::timeout(Duration::from_secs(30), old.released()).await.is_ok();
            // Whatever is written now could be deleted with the rest.
            anyhow::ensure!(closed || !old.dying.load(Ordering::Acquire), "log {key} is still being deleted");
        }
        let sh = open_shared(self.ctx.clone(), key, epoch).await?;
        self.shared.lock().insert(key.to_string(), Arc::downgrade(&sh));
        tokio::spawn(compactor(sh.clone()));
        let log = Arc::new(ExpressLog { sh, lease: epoch });
        self.open.lock().insert(key.to_string(), Arc::downgrade(&log));
        Ok(log)
    }

    pub fn stats(&self) -> StorageStats {
        let mut s = StorageStats { backend: self.describe(), ..Default::default() };
        for l in self.open.lock().values().filter_map(Weak::upgrade) {
            s.logs += 1;
            s.bytes_hot += l.sh.st.lock().bytes;
        }
        s.cache_bytes = self.ctx.cache.bytes();
        self.ctx.metrics.fill(&mut s);
        s
    }
}

#[async_trait]
impl LogStore for S3ExpressStore {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        Ok(self.open_log(key, epoch).await?)
    }

    fn describe(&self) -> String {
        format!("object log ({}/{})", self.ctx.cfg.store, self.ctx.cfg.prefix)
    }

    async fn last_use(&self, key: &str) -> anyhow::Result<Option<LastUse>> {
        let dir = tier::log_dir(&self.ctx.cfg.prefix, key)?;
        self.ctx.requests.list();
        let objects: Vec<_> = self.ctx.cfg.store.list(Some(&dir)).try_collect().await.with_context(|| format!("list {dir}"))?;
        // Only its owner writes markers, links and `epoch`. Entries are also copied here by whoever
        // drains a dead node's stream, however long after.
        let owners = objects.iter().filter(|m| m.location.filename() == Some("epoch") || matches!(m.size as usize, HEADER_LEN | LINK_LEN));
        let written = || owners.clone().map(|m| m.last_modified);
        let (Some(since), Some(at)) = (written().min(), written().max()) else { return Ok(None) };
        // An opening leaves a fence marker each, at the next index. With nothing else beside them, and
        // no index left out, no entry was ever there (what's cut is gone, but had its indices).
        let fences: Vec<u64> = objects.iter().filter(|m| m.size as usize == HEADER_LEN).filter_map(|m| m.location.filename()?.parse().ok()).collect();
        let held = objects.iter().filter(|m| m.location.filename() != Some("epoch")).count() > fences.len() || fences.iter().any(|&i| i >= fences.len() as u64);
        Ok(Some(LastUse { since: since.into(), at: at.into(), held, bytes: objects.iter().map(|m| m.size).sum() }))
    }

    async fn released(&self, key: &str) {
        let closing = self.shared.lock().get(key).and_then(Weak::upgrade);
        if let Some(sh) = closing {
            sh.released().await;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Batch,
    Marker,
    Seg,
}

#[derive(Clone)]
struct Obj {
    end: u64,
    size: u64,
    kind: Kind,
    path: Path,
    /// When we wrote it (`None`: found on open, so old enough to compact).
    born: Option<Instant>,
}

struct St {
    first: u64,
    next: u64,
    objs: BTreeMap<u64, Obj>,
    tail: VecDeque<(u64, Bytes)>,
    tail_bytes: usize,
    /// A batch whose put failed ambiguously; retried (unchanged) before anything else.
    uncertain: Option<(u64, Bytes)>,
    fenced: Option<u64>,
    destroyed: bool,
    bytes: u64,
    /// Grouped appends: entries from here to `next` are only in the stream (and in `tail`).
    staged_from: u64,
    staged_bytes: usize,
    /// Stream objects holding staged entries, with the index each one's record ends at.
    staged_objs: Vec<(u64, u64, u64)>,
    staged_since: Option<Instant>,
    /// The stream this log has a link to, if any.
    linked: Option<u64>,
    /// `first` moved without the epoch marker saying so yet (written at the next flush).
    first_dirty: bool,
    /// Objects before `first`. They're deleted once `epoch` says so: whoever opens the log before
    /// that starts earlier, and has to find what was settled together with its settles.
    cut: Vec<Obj>,
}

struct Shared {
    key: String,
    dir: Path,
    epoch: u64,
    writer: u64,
    ctx: Arc<Ctx>,
    st: Mutex<St>,
    write: tokio::sync::Mutex<()>,
    maint: tokio::sync::Mutex<()>,
    /// The version of `epoch` this owner wrote last.
    marker: tokio::sync::Mutex<Option<UpdateVersion>>,
    wake: Notify,
    closed: AtomicBool,
    /// Its objects are being deleted: whoever opens it waits for that.
    dying: AtomicBool,
    /// Set once a closed log has materialized what it staged (or given up).
    done: tokio::sync::watch::Sender<bool>,
}

/// One log on S3 Express. Dropping the last handle stops compaction.
pub struct ExpressLog {
    sh: Arc<Shared>,
    lease: u64,
}

impl ExpressLog {
    pub fn epoch(&self) -> u64 {
        self.sh.epoch
    }

    fn usable(&self) -> bool {
        let st = self.sh.st.lock();
        st.fenced.is_none() && !st.destroyed && !self.sh.dying.load(Ordering::Acquire)
    }

    /// Run one compaction pass now (normally done in the background).
    pub async fn compact(&self) -> anyhow::Result<bool> {
        self.sh.compact_once(true).await
    }

    /// Number of objects backing the log (batches, markers and segments).
    pub fn objects(&self) -> usize {
        self.sh.st.lock().objs.len()
    }
}

impl Drop for ExpressLog {
    fn drop(&mut self) {
        self.sh.closed.store(true, Ordering::Release);
        self.sh.wake.notify_one();
    }
}

fn encode_batch(epoch: u64, writer: u64, entries: &[Bytes]) -> Bytes {
    let mut b = BytesMut::with_capacity(HEADER_LEN + entries.iter().map(|e| 8 + e.len()).sum::<usize>());
    b.put_u32(BATCH_MAGIC);
    b.put_u64(epoch);
    b.put_u64(writer);
    b.put_u32(entries.len() as u32);
    for e in entries {
        b.put_u32(e.len() as u32);
        b.put_u32(crc32(e));
        b.put_slice(e);
    }
    b.freeze()
}

/// `(epoch, writer, count)`.
fn decode_header(mut h: &[u8]) -> anyhow::Result<(u64, u64, u32)> {
    if h.len() < HEADER_LEN || h.get_u32() != BATCH_MAGIC {
        bail!("not a batch object");
    }
    Ok((h.get_u64(), h.get_u64(), h.get_u32()))
}

fn decode_batch(index: u64, data: Bytes) -> anyhow::Result<SegmentData> {
    let (_, _, count) = decode_header(&data)?;
    let size = data.len() as u64;
    let mut pos = HEADER_LEN;
    let mut entries = Vec::with_capacity(count as usize);
    for i in 0..count as u64 {
        if pos + 8 > data.len() {
            bail!("truncated batch object");
        }
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let crc = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        if pos + 8 + len > data.len() {
            bail!("truncated batch object");
        }
        let e = data.slice(pos + 8..pos + 8 + len);
        if crc32(&e) != crc {
            bail!("batch entry {} failed its checksum", index + i);
        }
        entries.push((index + i, e));
        pos += 8 + len;
    }
    Ok(SegmentData { end: index + (count as u64).max(1), entries, size })
}

/// Drop the oldest tail entries past `max` bytes, never ones only the stream holds.
fn trim_tail(st: &mut St, max: usize) {
    while st.tail_bytes > max && st.tail.len() > 1 && st.tail.front().is_some_and(|(i, _)| *i < st.staged_from) {
        if let Some((_, e)) = st.tail.pop_front() {
            st.tail_bytes -= e.len();
        }
    }
}

fn encode_link(epoch: u64, writer: u64, stream: u64, from: u64) -> Bytes {
    let mut b = BytesMut::from(&encode_batch(epoch, writer, &[])[..]);
    b.put_u64(stream);
    b.put_u64(from);
    b.freeze()
}

fn streams_root(prefix: &str) -> Path {
    let p = prefix.trim_matches('/');
    Path::from(if p.is_empty() { "_streams".to_string() } else { format!("{p}/_streams") })
}

fn is_already_exists(e: &object_store::Error) -> bool {
    matches!(e, object_store::Error::AlreadyExists { .. })
}

async fn read_header(store: &dyn ObjectStore, path: &Path) -> anyhow::Result<(u64, u64, u32)> {
    let h = store.get_range(path, 0..HEADER_LEN as u64).await.with_context(|| format!("read {path}"))?;
    decode_header(&h)
}

/// What a listing of the log directory contains.
#[derive(Default)]
struct Listing {
    batches: BTreeMap<u64, (Path, u64)>,
    segs: BTreeMap<u64, (u64, Path, u64)>,
}

impl Listing {
    /// Up to where the segments go that `at` is in, or that end before it. They can overlap.
    fn merged_to(&self, at: u64) -> u64 {
        self.segs.range(..=at).map(|(_, (b, _, _))| *b).max().unwrap_or(0)
    }
}

async fn list(store: &dyn ObjectStore, dir: &Path) -> anyhow::Result<Listing> {
    let depth = dir.parts().count();
    let metas: Vec<_> = store.list(Some(dir)).try_collect().await.with_context(|| format!("list {dir}"))?;
    let mut l = Listing::default();
    for m in metas {
        let parts: Vec<String> = m.location.parts().skip(depth).map(|p| p.as_ref().to_string()).collect();
        match parts.as_slice() {
            [name] if name.len() == 20 => {
                if let Ok(i) = name.parse() {
                    l.batches.insert(i, (m.location, m.size));
                }
            }
            [seg, name] if seg == "seg" => {
                if let Some((a, b)) = name.split_once('-')
                    && let (Ok(a), Ok(b)) = (a.parse(), b.parse())
                {
                    l.segs.insert(a, (b, m.location, m.size));
                }
            }
            _ => {}
        }
    }
    Ok(l)
}

/// How often opening a log looks again while its last writer still runs. Then the open fails, and
/// its caller tries again later.
const LOOKS: usize = 50;

/// A log's `epoch` object, and which version of it that is.
async fn read_marker(ctx: &Ctx, dir: &Path) -> anyhow::Result<(Marker, Option<UpdateVersion>)> {
    ctx.requests.get();
    match ctx.cfg.store.get(&dir.clone().join("epoch")).await {
        Ok(r) => {
            let version = UpdateVersion { e_tag: r.meta.e_tag.clone(), version: r.meta.version.clone() };
            Ok((serde_json::from_slice(&r.bytes().await?).context("bad epoch marker")?, Some(version)))
        }
        Err(object_store::Error::NotFound { .. }) => Ok((Marker::default(), None)),
        Err(e) => Err(e).context("read epoch marker"),
    }
}

/// Replace the marker last seen as `known`. If somebody else wrote it since, a later owner's stands:
/// `Ok(Err(epoch))`. Of an earlier one's the start is kept, since what's before it may be deleted.
async fn write_marker(ctx: &Ctx, dir: &Path, known: &mut Option<UpdateVersion>, mut marker: Marker) -> anyhow::Result<Result<Marker, u64>> {
    let path = dir.clone().join("epoch");
    for _ in 0..10 {
        let body = Bytes::from(serde_json::to_vec(&marker)?);
        let put = async |mode| {
            ctx.requests.put();
            ctx.cfg.store.put_opts(&path, body.clone().into(), PutOptions { mode, ..Default::default() }).await
        };
        let mut r = put(known.clone().map_or(PutMode::Create, PutMode::Update)).await;
        if matches!(r, Err(object_store::Error::NotImplemented { .. })) {
            // A local directory (tests) can't compare.
            r = put(PutMode::Overwrite).await;
        }
        match r {
            Ok(r) => {
                *known = Some(r.into());
                return Ok(Ok(marker));
            }
            Err(object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. }) => {
                let (found, version) = read_marker(ctx, dir).await?;
                *known = version;
                if found.epoch > marker.epoch {
                    return Ok(Err(found.epoch));
                }
                if found.epoch == marker.epoch && found.first >= marker.first {
                    // Ours: it landed and the answer got lost.
                    return Ok(Ok(found));
                }
                // The last word of the owner before us: what it cut is cut.
                marker.first = marker.first.max(found.first);
            }
            Err(e) => return Err(e).context("write epoch marker"),
        }
    }
    bail!("the epoch marker {path} kept changing")
}

/// What a batch object says of itself: its epoch, its writer and how many entries it has.
type Head = (u64, u64, u32);
/// The heads of a log's batches, by their first index. An object never changes.
type Heads = Mutex<BTreeMap<u64, Head>>;

/// A log's objects as its next owner has to see them.
struct Seen {
    listing: Listing,
    /// Objects that lie within another one: a batch within a segment or a larger batch of the same
    /// writer, a segment within another.
    hidden: Vec<Path>,
    /// Up to where the log goes, and its latest epoch.
    end: u64,
    epoch: u64,
    /// Where nothing says what's in between: from the end of one object to the start of the next.
    gap: Option<(u64, u64)>,
}

/// List a log, leaving only objects of which each starts and ends later than the one before. Reading
/// goes by where they start: the last one that starts before an entry has to have it. More can be
/// there: a writer that still runs writes down in one object what somebody else copies record by record
/// from its stream, or has merged by then.
async fn look_at(ctx: &Ctx, dir: &Path, heads: &Heads) -> anyhow::Result<Seen> {
    let store = ctx.cfg.store.as_ref();
    'look: for _ in 0..LOOKS {
        ctx.requests.list();
        let mut listing = list(store, dir).await?;
        let merged = listing.segs.values().map(|(b, _, _)| *b).max().unwrap_or(0);
        let last = listing.batches.keys().next_back().copied();
        // (Without a stream only the owner writes, one object after the other.)
        let mut wanted: Vec<(u64, Path)> = listing
            .batches
            .range(if ctx.group.is_some() { 0 } else { merged }..)
            .filter(|(i, (_, size))| Some(**i) == last || ctx.group.is_some() && ![HEADER_LEN, LINK_LEN].contains(&(*size as usize)))
            .map(|(i, (path, _))| (*i, path.clone()))
            .collect();
        while !wanted.is_empty() {
            wanted.retain(|(i, _)| !heads.lock().contains_key(i));
            let mut gets = futures_util::stream::iter(wanted.drain(..).map(|(i, path)| async move {
                let _turn = ctx.looks.acquire().await;
                ctx.requests.get();
                (i, read_header(store, &path).await)
            }))
            .buffer_unordered(COPIES);
            while let Some((i, head)) = gets.next().await {
                match head {
                    Ok(head) => heads.lock().insert(i, head),
                    // Its last owner still runs, and has just merged it.
                    Err(e) if is_gone(&e) => continue 'look,
                    Err(e) => return Err(e),
                };
            }
            drop(gets);
            // What's as long as a link is one, or has one short entry. It goes to the next index either way,
            // and which of the two it is matters only within another object.
            let (heads, mut to) = (heads.lock(), 0);
            for (i, (path, size)) in &listing.batches {
                match heads.get(i) {
                    Some((_, _, n)) => to = to.max(i + (*n as u64).max(1)),
                    None if ctx.group.is_some() && *size as usize == LINK_LEN && *i < to.max(listing.merged_to(*i)) => wanted.push((*i, path.clone())),
                    None => {}
                }
            }
        }
        let (mut end, mut epoch, mut hidden) = (merged, 0, Vec::new());
        let mut to = 0;
        listing.segs.retain(|_, (b, path, _)| {
            let further = *b > to;
            match further {
                true => to = *b,
                false => hidden.push(path.clone()),
            }
            further
        });
        // The batch that goes furthest so far.
        let mut widest: Option<(u64, u64, u64)> = None;
        let heads = heads.lock();
        let Listing { segs, batches, .. } = &mut listing;
        // What each object is read for.
        let mut read: Vec<(u64, u64)> = segs.iter().map(|(a, (b, _, _))| (*a, *b)).collect();
        batches.retain(|&i, (path, _)| {
            let (e, writer, n) = heads.get(&i).copied().unwrap_or_default();
            let to = i + (n as u64).max(1);
            epoch = epoch.max(e);
            end = end.max(to);
            // From the next segment on that one is read.
            let to = segs.range(i + 1..).next().map_or(to, |(a, _)| to.min(*a));
            let within = |start: u64, end: u64| start <= i && to <= end;
            let merged = segs.range(..=i).next_back().is_some_and(|(a, (b, _, _))| within(*a, *b));
            if n > 0 && (merged || widest.is_some_and(|w| (w.0, w.1) == (e, writer) && to <= w.2)) {
                hidden.push(path.clone());
                return false;
            }
            if n > 0 {
                widest = Some((e, writer, to));
            }
            if !merged {
                read.push((i, to));
            }
            true
        });
        read.sort();
        let gap = read.windows(2).map(|w| (w[0].1, w[1].0)).rfind(|(end, next)| ctx.group.is_some() && end < next);
        return Ok(Seen { listing, hidden, end, epoch, gap });
    }
    bail!("the objects of {dir} go while they're looked at")
}

fn is_gone(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref(), Some(object_store::Error::NotFound { .. }))
}

async fn open_shared(ctx: Arc<Ctx>, key: &str, lease: u64) -> anyhow::Result<Arc<Shared>> {
    if ctx.group.is_some() {
        ctx.sweeps.call_once(|| drop(tokio::spawn(sweep(Arc::downgrade(&ctx)))));
    }
    let store = ctx.cfg.store.clone();
    let dir = tier::log_dir(&ctx.cfg.prefix, key)?;
    if lease >= 1 << 47 {
        bail!("lease epoch {lease} is too large");
    }
    let heads = Heads::default();
    // Side by side. An object that goes meanwhile has the log looked at again.
    let ((marker, mut version), seen) = tokio::try_join!(read_marker(&ctx, &dir), look_at(&ctx, &dir, &heads))?;
    // A start behind the end of the list means that the list is the older one: somebody wrote since.
    let mut seen = Some(seen).filter(|s| s.end >= marker.first);
    let writer = mq_core::rand_u64();
    let mut last_epoch = marker.epoch;
    let mut claimed = None;
    let mut copied = None;
    // The last writer may still run: look again as long as it goes on.
    'look: for _ in 0..LOOKS {
        let Seen { listing, end, epoch, .. } = match seen.take() {
            Some(seen) => seen,
            None => look_at(&ctx, &dir, &heads).await?,
        };
        // Entries may be waiting in the stream the last writer linked: drain it first. Not a later
        // owner's: then it's this open that comes too late.
        if let Some(link) = last_link(&ctx, &listing).await?
            && copied != Some(link.stream)
            && !is_drained(&ctx, link.stream).await?
        {
            let (stream, by) = (link.stream, link.by);
            if lease > 0 && by >> 16 > lease {
                return Err(FencedError { log: key.to_string(), epoch: lease << 16, current: by }.into());
            }
            match drain_log(&ctx, &link, key, &heads).await {
                Ok(()) => copied = Some(stream),
                // The last writer has just merged or cut what was to be looked at.
                Err(e) if is_gone(&e) => {}
                Err(e) => return Err(e.context(format!("drain stream {stream:016x} for {key}"))),
            }
            continue;
        }
        let mut tail = end.max(marker.first);
        last_epoch = last_epoch.max(epoch);
        // Claim the tail with a fence marker; anyone who wrote there first pushes us further.
        for _ in 0..10_000 {
            if lease > 0 && last_epoch >> 16 > lease {
                return Err(FencedError { log: key.to_string(), epoch: lease << 16, current: last_epoch }.into());
            }
            let epoch = (last_epoch + 1).max(lease << 16);
            let path = dir.clone().join(format!("{tail:020}"));
            let opts = PutOptions { mode: PutMode::Create, ..Default::default() };
            match store.put_opts(&path, encode_batch(epoch, writer, &[]).into(), opts).await {
                Ok(_) => {
                    heads.lock().insert(tail, (epoch, writer, 0));
                    claimed = Some((tail, epoch));
                    break 'look;
                }
                Err(e) if is_already_exists(&e) => {
                    let h = store.get_range(&path, 0..LINK_LEN as u64).await.with_context(|| format!("read {path}"))?;
                    let (e, _, count) = decode_header(&h)?;
                    last_epoch = last_epoch.max(e);
                    if count == 0 && h.len() == LINK_LEN {
                        continue 'look;
                    }
                    tail += (count as u64).max(1);
                }
                Err(e) => return Err(e).context("write fence marker"),
            }
        }
    }
    let Some((tail, epoch)) = claimed else { bail!("could not claim the tail of {key}") };
    // Everything up to our claim is final now, so it's listed again while the start is written down.
    let (marker, seen) = tokio::try_join!(write_marker(&ctx, &dir, &mut version, Marker { epoch, first: marker.first }), look_at(&ctx, &dir, &heads))?;
    let marker = match marker {
        Ok(m) => m,
        Err(current) => return Err(FencedError { log: key.to_string(), epoch, current }.into()),
    };
    if marker.first > tail {
        bail!("{key} was cut at {} while it was opened at {tail}", marker.first);
    }
    // Behind our claim only a later owner writes, and nothing of theirs is ours to tidy up.
    if seen.end > tail + 1 {
        bail!("{key} was taken over while it was opened at {tail}");
    }
    let Seen { listing, hidden: mut stale, gap, .. } = seen;
    if let Some((from, to)) = gap.filter(|(_, to)| *to > marker.first) {
        error!(log = key, from, to, "entries of a log are missing");
    }
    let mut objs: BTreeMap<u64, Obj> = BTreeMap::new();
    for (&a, (b, path, size)) in &listing.segs {
        if *b <= marker.first {
            stale.push(path.clone());
        } else {
            objs.insert(a, Obj { end: *b, size: *size, kind: Kind::Seg, path: path.clone(), born: None });
        }
    }
    // Grouped logs truncate between entries of one batch: the batch holding `first` stays.
    let straddling = listing.batches.range(..marker.first).next_back().filter(|(_, (_, size))| *size as usize != HEADER_LEN).map(|(&i, _)| i).filter(|&i| {
        let next = listing.batches.range(i + 1..).next().map(|(&k, _)| k).unwrap_or(u64::MAX);
        let seg = listing.segs.range(i..).next().map(|(&a, _)| a).unwrap_or(u64::MAX);
        next.min(seg) > marker.first
    });
    for (&i, (path, size)) in &listing.batches {
        let marker_obj = *size as usize == HEADER_LEN;
        // (Of batches only those are left that go further. Markers and links are, too, where they are.)
        let only_starts = ctx.group.is_none() || heads.lock().get(&i).is_none_or(|(_, _, n)| *n == 0);
        let covered = only_starts && i < listing.merged_to(i);
        if covered || (i < marker.first && Some(i) != straddling) {
            // Leftovers of compaction or truncation (fence markers stay forever).
            if !marker_obj {
                stale.push(path.clone());
            }
            continue;
        }
        let kind = if marker_obj { Kind::Marker } else { Kind::Batch };
        objs.insert(i, Obj { end: 0, size: *size, kind, path: path.clone(), born: None });
    }
    // Batch ends: the next object's start; the last one is our marker at the tail.
    let keys: Vec<u64> = objs.keys().copied().collect();
    for (k, i) in keys.iter().enumerate() {
        let end = keys.get(k + 1).copied().unwrap_or(tail + 1);
        if let Some(o) = objs.get_mut(i)
            && o.kind != Kind::Seg
        {
            o.end = end;
        }
    }
    for p in stale {
        let _ = store.delete(&p).await;
    }
    let first = objs.keys().next().copied().unwrap_or(tail).max(marker.first);
    let bytes = objs.values().map(|o| o.size).sum();
    info!(log = key, epoch, first, next = tail + 1, "opened S3 Express log");
    let st = St {
        first,
        next: tail + 1,
        objs,
        tail: VecDeque::new(),
        tail_bytes: 0,
        uncertain: None,
        fenced: None,
        destroyed: false,
        bytes,
        staged_from: tail + 1,
        staged_bytes: 0,
        staged_objs: Vec::new(),
        staged_since: None,
        linked: None,
        first_dirty: false,
        cut: Vec::new(),
    };
    Ok(Arc::new(Shared {
        key: key.to_string(),
        dir,
        epoch,
        writer,
        ctx,
        st: Mutex::new(st),
        write: tokio::sync::Mutex::new(()),
        maint: tokio::sync::Mutex::new(()),
        marker: tokio::sync::Mutex::new(version),
        wake: Notify::new(),
        closed: AtomicBool::new(false),
        dying: AtomicBool::new(false),
        done: tokio::sync::watch::channel(false).0,
    }))
}

/// A log's word that a stream may hold entries for it.
struct Link {
    /// The epoch of who put it.
    by: u64,
    stream: u64,
    /// No object of the stream before this one has any.
    from: u64,
}

/// The log's last link, unless something after it (a clean close, the next owner's claim) says
/// that its stream holds nothing more for this log.
async fn last_link(ctx: &Ctx, listing: &Listing) -> anyhow::Result<Option<Link>> {
    for (_, (path, size)) in listing.batches.iter().rev() {
        match *size as usize {
            HEADER_LEN => return Ok(None),
            LINK_LEN => {
                ctx.requests.get();
                let b = ctx.cfg.store.get(path).await.with_context(|| format!("read {path}"))?.bytes().await?;
                anyhow::ensure!(b.len() == LINK_LEN, "bad link {path}");
                let (by, _, count) = decode_header(&b)?;
                if count != 0 {
                    // A batch of one 8-byte entry is as long as a link.
                    continue;
                }
                let word = |at: usize| u64::from_be_bytes(b[at..at + 8].try_into().unwrap());
                return Ok(Some(Link { by, stream: word(HEADER_LEN), from: word(HEADER_LEN + 8) }));
            }
            _ => {}
        }
    }
    Ok(None)
}

async fn is_drained(ctx: &Ctx, stream: u64) -> anyhow::Result<bool> {
    ctx.requests.get();
    match ctx.cfg.store.head(&group::stream_dir(&ctx.streams, stream).join("drained")).await {
        Ok(_) => Ok(true),
        Err(object_store::Error::NotFound { .. }) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// A stream another writer left, read once for all of its logs that are opened here. A dead node's
/// queues move together: each takes its own records out and goes on, whatever the others do.
#[derive(Default)]
struct Drain {
    left: tokio::sync::OnceCell<Option<Left>>,
    used: Mutex<Option<Instant>>,
}

struct Left {
    /// What the stream has for each log. Taken out once it's in the log's own objects.
    logs: Mutex<BTreeMap<String, Arc<Share>>>,
    objects: Vec<(u64, Path)>,
    /// Those that couldn't be read. Whose entries they hold nobody can say.
    unread: Vec<u64>,
    since: Instant,
    held: Mutex<Held>,
}

/// Bytes of entries in memory: this stream's, and [`Ctx::held`].
struct Held {
    own: usize,
    all: Arc<AtomicUsize>,
}

impl Held {
    fn add(&mut self, bytes: usize) {
        self.own += bytes;
        self.all.fetch_add(bytes, Ordering::Relaxed);
    }

    fn sub(&mut self, bytes: usize) {
        self.own -= bytes;
        self.all.fetch_sub(bytes, Ordering::Relaxed);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.all.fetch_sub(self.own, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Share {
    /// `None`: too much to keep for all at once. It's read again when its turn comes.
    recs: Option<Vec<Record>>,
    bytes: usize,
    /// Where its records are: the object (in [`Left::objects`]), the first index and how many.
    at: Vec<(u32, u64, u32)>,
    /// Whoever copies it.
    turn: tokio::sync::Mutex<()>,
}

impl Left {
    fn done(&self, key: &str) {
        if let Some(share) = self.logs.lock().remove(key) {
            self.held.lock().sub(share.bytes);
        }
    }
}

/// Copy what the stream of `link` holds for `key` into the log's own objects. After that whoever
/// claims the log's tail has all of it, and later owners see from the claim that nothing is left to
/// copy.
async fn drain_log(ctx: &Arc<Ctx>, link: &Link, key: &str, heads: &Heads) -> anyhow::Result<()> {
    let stream = link.stream;
    loop {
        let drain = shared_read(ctx, stream).await?;
        // Otherwise it was drained meanwhile.
        let Some(Some(left)) = drain.left.get() else { return Ok(()) };
        if let Some(seq) = left.unread.iter().find(|seq| **seq >= link.from) {
            if left.since.elapsed() > READ_AGAIN {
                forget_drain(ctx, stream, &drain);
                continue;
            }
            bail!("object {seq} can't be read, and may hold entries of this log");
        }
        copy_share(ctx, left, key, None, heads).await?;
        *drain.used.lock() = Some(Instant::now());
        return Ok(());
    }
}

/// Read `stream` for all who need it, and see to it that somebody finishes it.
async fn shared_read(ctx: &Arc<Ctx>, stream: u64) -> anyhow::Result<Arc<Drain>> {
    let drain = ctx.drains.lock().entry(stream).or_default().clone();
    *drain.used.lock() = Some(Instant::now());
    let read = async {
        let left = read_stream(ctx, stream).await?;
        if left.is_some() {
            tokio::spawn(finish_drain(Arc::downgrade(ctx), stream, drain.clone()));
        }
        anyhow::Ok(left)
    };
    if drain.left.get_or_try_init(|| read).await?.is_none() {
        forget_drain(ctx, stream, &drain);
    }
    Ok(drain)
}

/// The next log that needs the stream reads it again.
fn forget_drain(ctx: &Ctx, stream: u64, drain: &Arc<Drain>) {
    let mut drains = ctx.drains.lock();
    if drains.get(&stream).is_some_and(|d| Arc::ptr_eq(d, drain)) {
        drains.remove(&stream);
    }
}

/// Fence `stream` so its writer can't confirm anything more, and read what it holds. `None`: it's
/// drained already.
async fn read_stream(ctx: &Ctx, stream: u64) -> anyhow::Result<Option<Left>> {
    let Some((objects, fence)) = fence_stream(ctx, stream).await? else { return Ok(None) };
    let objects: Vec<(u64, u64)> = objects.range(..fence).filter(|(_, size)| **size as usize != group::STREAM_HEADER).map(|(seq, size)| (*seq, *size)).collect();
    // A busy stream holds an object per group commit since its logs last flushed (thousands):
    // the new owner waits for this, so the requests go DRAIN_PARALLEL at a time.
    let room = tokio::sync::Semaphore::new(READING_MB);
    let numbered: Vec<(usize, (u64, u64))> = objects.iter().copied().enumerate().collect();
    let mut gets = futures_util::stream::iter(numbered.into_iter().map(|(i, (seq, size))| {
        let room = &room;
        async move {
            let _room = room.acquire_many(((size >> 20) as u32 + 1).min(READING_MB as u32)).await;
            let path = group::object_path(&ctx.streams, stream, seq);
            let recs = match get_stream_object(ctx, path).await {
                Ok(Some(data)) => group::decode_object(data).map(|(_, recs)| recs),
                Ok(None) => Ok(Vec::new()),
                Err(e) => Err(e),
            };
            (i, recs.map(|recs| recs.into_iter().map(owned).collect::<Vec<_>>()))
        }
    }))
    .buffer_unordered(DRAIN_PARALLEL);
    let most = ctx.group.as_ref().map_or(GroupConfig::default().max_staged_bytes, |g| g.cfg.max_staged_bytes) / 2;
    let (mut shares, mut unread, mut held) = (BTreeMap::<String, Share>::new(), Vec::new(), Held { own: 0, all: ctx.held.clone() });
    while let Some((i, recs)) = gets.next().await {
        let recs = match recs {
            Ok(recs) => recs,
            Err(e) => {
                warn!(stream = format!("{stream:016x}"), object = objects[i].0, error = %format!("{e:#}"), "an object of a stream can't be read; logs that may have entries there have to wait");
                unread.push(objects[i].0);
                continue;
            }
        };
        for rec in recs {
            let share = shares.entry(rec.key.clone()).or_insert_with(|| Share { recs: Some(Vec::new()), ..Share::default() });
            share.at.push((i as u32, rec.first, rec.entries.len() as u32));
            if let Some(kept) = &mut share.recs {
                let bytes = rec.entries.iter().map(|e| e.len() + ENTRY).sum::<usize>();
                share.bytes += bytes;
                held.add(bytes);
                kept.push(rec);
            }
        }
        // The largest go first: that lets the most logs open at once.
        while held.all.load(Ordering::Relaxed) > most
            && let Some(share) = shares.values_mut().filter(|s| s.bytes > 0).max_by_key(|s| s.bytes)
        {
            held.sub(std::mem::take(&mut share.bytes));
            share.recs = None;
        }
    }
    drop(gets);
    for share in shares.values_mut() {
        share.at.sort_by_key(|(_, first, _)| *first);
    }
    let again = shares.values().filter(|s| s.recs.is_none()).count();
    info!(stream = format!("{stream:016x}"), fence, objects = objects.len(), unread = unread.len(), logs = shares.len(), again, "read a stream its writer left");
    let objects = objects.into_iter().map(|(seq, _)| (seq, group::object_path(&ctx.streams, stream, seq))).collect();
    let logs = shares.into_iter().map(|(key, share)| (key, Arc::new(share))).collect();
    Ok(Some(Left { logs: Mutex::new(logs), objects, unread, since: Instant::now(), held: Mutex::new(held) }))
}

/// With bytes of its own, or an entry would keep the whole object it came in in memory.
fn owned(mut rec: Record) -> Record {
    rec.entries.iter_mut().for_each(|e| *e = Bytes::copy_from_slice(e));
    rec
}

/// Megabytes of stream objects being read at a time.
const READING_MB: usize = 64;
/// How many objects of its own a log reads at a time, and how many bytes of them.
const AHEAD: usize = 32;
const AHEAD_BYTES: u64 = 8 << 20;
/// What all logs may be reading ahead: 64 MB, or 256 small objects.
const AHEAD_ROOM: usize = 256;
/// What an entry takes in memory besides its bytes, about.
const ENTRY: usize = 64;
/// How many logs that had too much to keep are read again at a time.
const AGAIN_PARALLEL: usize = 2;
/// Every put has a connection of its own, and a dead node's logs have tens of thousands of records.
const COPIES: usize = 64;
/// Reads of 24 bytes at a time.
const HEADS: usize = 256;

/// Copy a log's share of a stream into its own objects, unless that's done. `linked`: only if this
/// stream is still the one its last link names. If not, it has another owner by now, and that one
/// alone writes to it.
async fn copy_share(ctx: &Ctx, left: &Left, key: &str, linked: Option<u64>, heads: &Heads) -> anyhow::Result<()> {
    let Some(share) = left.logs.lock().get(key).cloned() else { return Ok(()) };
    // Not beside an open of the log here: that one goes on to write, and to cut.
    let _turn = share.turn.lock().await;
    if !left.logs.lock().contains_key(key) {
        return Ok(());
    }
    let dir = tier::log_dir(&ctx.cfg.prefix, key)?;
    if let Some(stream) = linked {
        ctx.requests.list();
        let link = last_link(ctx, &list(ctx.cfg.store.as_ref(), &dir).await?).await?;
        if link.is_none_or(|l| l.stream != stream) {
            left.done(key);
            return Ok(());
        }
    }
    match &share.recs {
        Some(recs) => materialize(ctx, &dir, recs, heads).await?,
        None => copy_again(ctx, left, key, &share, &dir, heads).await?,
    }
    left.done(key);
    Ok(())
}

/// [`copy_share`] for a log that had too much to keep.
async fn copy_again(ctx: &Ctx, left: &Left, key: &str, share: &Share, dir: &Path, heads: &Heads) -> anyhow::Result<()> {
    let _turn = ctx.again.acquire().await;
    // Only what the log hasn't got: a busy one has long since written the most of it.
    ctx.requests.list();
    let listing = list(ctx.cfg.store.as_ref(), dir).await?;
    let (mut objects, mut to) = (Vec::new(), 0);
    for &(object, first, n) in &share.at {
        if !is_covered(ctx, &listing, &mut to, first, first + n as u64).await? && objects.last() != Some(&object) {
            objects.push(object);
        }
    }
    // All of it before the first is copied: if its writer writes the log meanwhile and deletes some of
    // these, then what's copied and what isn't would lie across each other.
    let mut recs = Vec::new();
    let mut gets = futures_util::stream::iter(objects.into_iter().map(|o| get_stream_object(ctx, left.objects[o as usize].1.clone()))).buffered(4);
    while let Some(data) = gets.try_next().await? {
        let Some(data) = data else { continue };
        recs.extend(group::decode_object(data)?.1.into_iter().filter(|r| r.key == key).map(owned));
    }
    materialize(ctx, dir, &recs, heads).await
}

/// Whether the log's own objects have all entries from `at` to `end`. `to`: up to where the last
/// one looked at goes.
async fn is_covered(ctx: &Ctx, listing: &Listing, to: &mut u64, mut at: u64, end: u64) -> anyhow::Result<bool> {
    while at < end {
        if at >= *to {
            *to = match (listing.merged_to(at), listing.batches.range(..=at).next_back()) {
                (b, _) if b > at => b,
                (_, Some((start, (path, _)))) => {
                    ctx.requests.get();
                    start + (read_header(ctx.cfg.store.as_ref(), path).await?.2 as u64).max(1)
                }
                (_, None) => return Ok(false),
            };
            if *to <= at {
                return Ok(false);
            }
        }
        at = *to;
    }
    Ok(true)
}

/// Once no log here has needed the stream for a while: copy what's left in it, for logs nobody has
/// opened, mark it drained and delete it. Until then an open that needs it reads it again.
async fn finish_drain(ctx: Weak<Ctx>, stream: u64, drain: Arc<Drain>) {
    loop {
        tokio::time::sleep(DRAIN_QUIET / 4).await;
        let Some(ctx) = ctx.upgrade() else { return };
        if drain.used.lock().is_some_and(|u| u.elapsed() < DRAIN_QUIET) {
            continue;
        }
        if let Some(Some(left)) = drain.left.get()
            && let Err(e) = drain_rest(&ctx, stream, left).await
        {
            // An object that can't be read may be readable later. ([`sweep`] comes by, too.)
            warn!(stream = format!("{stream:016x}"), error = %format!("{e:#}"), "could not finish draining a stream");
        }
        return forget_drain(&ctx, stream, &drain);
    }
}

/// By then the logs' owners, on this node and others, have opened them. Copying one here that its
/// owner opens on another node at that moment is best avoided.
const DRAIN_QUIET: Duration = Duration::from_secs(120);
/// A stream of which something couldn't be read is read again after that.
const READ_AGAIN: Duration = Duration::from_secs(10);

async fn drain_rest(ctx: &Ctx, stream: u64, left: &Left) -> anyhow::Result<()> {
    anyhow::ensure!(left.unread.is_empty(), "{} of its objects can't be read", left.unread.len());
    let rest: Vec<String> = left.logs.lock().keys().cloned().collect();
    let logs = rest.len();
    let copies = rest.into_iter().map(|key| async move { copy_share(ctx, left, &key, Some(stream), &Heads::default()).await.with_context(|| format!("materialize {key}")) });
    futures_util::stream::iter(copies).buffer_unordered(DRAIN_PARALLEL).try_collect::<()>().await?;
    ctx.requests.put();
    ctx.cfg.store.put(&group::stream_dir(&ctx.streams, stream).join("drained"), Bytes::new().into()).await.context("mark stream drained")?;
    delete_stream_objects(ctx, left.objects.iter().map(|(_, path)| path.clone()).collect()).await;
    info!(stream = format!("{stream:016x}"), logs, "drained stream");
    Ok(())
}

/// A node that drains a stream can die before it's done, when all the logs that needed it are open
/// already: nobody would come back to it. So every node looks for such streams once in a while.
async fn sweep(ctx: Weak<Ctx>) {
    let mut seen = HashSet::new();
    loop {
        tokio::time::sleep(SWEEP_EVERY).await;
        let Some(ctx) = ctx.upgrade() else { return };
        match sweep_once(&ctx, &seen).await {
            Ok(left) => seen = left,
            Err(e) => warn!(error = %format!("{e:#}"), "could not look for streams that are left"),
        }
    }
}

const SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// Finish the streams that were left the last time, too (`seen`). Returns those to look at again.
async fn sweep_once(ctx: &Arc<Ctx>, seen: &HashSet<u64>) -> anyhow::Result<HashSet<u64>> {
    #[derive(Default)]
    struct Found {
        drained: bool,
        fence: Option<u64>,
        objects: Vec<(u64, Path)>,
    }
    let depth = ctx.streams.parts().count();
    let mut streams: HashMap<u64, Found> = HashMap::new();
    ctx.requests.list();
    let mut metas = ctx.cfg.store.list(Some(&ctx.streams));
    while let Some(m) = metas.try_next().await? {
        let name: Vec<String> = m.location.parts().skip(depth).map(|p| p.as_ref().to_string()).collect();
        let [id, name] = name.as_slice() else { continue };
        let Ok(id) = u64::from_str_radix(id, 16) else { continue };
        let found = streams.entry(id).or_default();
        match name.parse::<u64>() {
            Ok(seq) if m.size as usize == group::STREAM_HEADER => found.fence = Some(found.fence.map_or(seq, |f| f.min(seq))),
            Ok(seq) => found.objects.push((seq, m.location)),
            Err(_) => found.drained |= name == "drained",
        }
    }
    let mut left = HashSet::new();
    for (id, mut found) in streams {
        // Without a fence it's in use.
        let Some(fence) = found.fence else { continue };
        found.objects.retain(|(seq, _)| *seq < fence);
        if found.drained && found.objects.is_empty() || ctx.drains.lock().contains_key(&id) {
            continue;
        }
        left.insert(id);
        if !seen.contains(&id) {
            continue;
        }
        if found.drained {
            delete_stream_objects(ctx, found.objects.into_iter().map(|(_, path)| path).collect()).await;
        } else {
            // Finished as if a log here had needed it.
            shared_read(ctx, id).await?;
        }
    }
    Ok(left)
}

/// Fence `stream`: returns its objects (sequence number and size) and the fence, before which is
/// all its writer ever confirmed there. `None`: it's drained already.
///
/// A fence counts once a listing shows it right behind the writer's newest object, which is
/// always there while the writer uses the stream (`Group::release`). This takes a listing in key
/// order, as S3's is (a directory bucket's has none).
async fn fence_stream(ctx: &Ctx, stream: u64) -> anyhow::Result<Option<(BTreeMap<u64, u64>, u64)>> {
    let store = ctx.cfg.store.as_ref();
    let dir = group::stream_dir(&ctx.streams, stream);
    let depth = dir.parts().count();
    let nonce = mq_core::rand_u64();
    for look in 0..LOOKS as u32 {
        ctx.requests.list();
        let metas: Vec<_> = store.list(Some(&dir)).try_collect().await.with_context(|| format!("list {dir}"))?;
        let mut objects: BTreeMap<u64, u64> = BTreeMap::new();
        for m in metas {
            let name: Vec<String> = m.location.parts().skip(depth).map(|p| p.as_ref().to_string()).collect();
            match name.as_slice() {
                [n] if n == "drained" => return Ok(None),
                [n] => {
                    if let Ok(seq) = n.parse() {
                        objects.insert(seq, m.size);
                    }
                }
                _ => {}
            }
        }
        let is_fence = |size: &u64| *size as usize == group::STREAM_HEADER;
        let next = objects.iter().rev().find(|(_, size)| !is_fence(size)).map_or(0, |(seq, _)| seq + 1);
        if objects.get(&next).is_some_and(is_fence) {
            return Ok(Some((objects, next)));
        }
        // A writer that runs goes on meanwhile: get more and more ahead of it.
        let puts = (next..next + (1 << (2 * look).min(5))).map(|seq| {
            ctx.requests.put();
            let opts = PutOptions { mode: PutMode::Create, ..Default::default() };
            let path = group::object_path(&ctx.streams, stream, seq);
            async move { store.put_opts(&path, group::encode_fence(stream, nonce).into(), opts).await }
        });
        for r in futures_util::future::join_all(puts).await {
            match r {
                Err(e) if !is_already_exists(&e) => return Err(e).context("fence stream"),
                _ => {}
            }
        }
    }
    bail!("the writer of stream {stream:016x} is always further on")
}

/// A stream object's bytes, `None` if its writer already materialized and deleted it.
async fn get_stream_object(ctx: &Ctx, path: Path) -> anyhow::Result<Option<Bytes>> {
    ctx.requests.get();
    match ctx.cfg.store.get(&path).await {
        Ok(r) => Ok(Some(r.bytes().await?)),
        Err(object_store::Error::NotFound { .. }) => Ok(None),
        Err(e) => Err(anyhow::Error::from(e).context(format!("get {path}"))),
    }
}

async fn delete_stream_objects(ctx: &Ctx, paths: Vec<Path>) {
    let deletes = paths.into_iter().map(|path| async move {
        ctx.requests.delete();
        let _ = ctx.cfg.store.delete(&path).await;
    });
    futures_util::stream::iter(deletes).buffer_unordered(DRAIN_PARALLEL).collect::<()>().await;
}

/// Copy records of one log from a stream into the log's own objects, as their writer would
/// have: put-if-absent at the end of what's there, skipping whatever an object already holds.
///
/// Each record gets an object of its own, never several one: another node may be doing the same,
/// and then all the objects of one are the other's, too. The log is listed here, after the records
/// were read: if its writer still runs, stream objects that were gone by then are in what it wrote to
/// the log before. `heads` learns of the objects that are there afterwards.
async fn materialize(ctx: &Ctx, dir: &Path, recs: &[Record], heads: &Heads) -> anyhow::Result<()> {
    let store = ctx.cfg.store.as_ref();
    ctx.requests.list();
    let listing = list(store, dir).await?;
    if listing.batches.is_empty() && listing.segs.is_empty() {
        // Destroyed (or never opened): nothing to bring back.
        return Ok(());
    }
    // Up to where the objects go that records start behind: most start behind the same one.
    let mut ends = BTreeMap::new();
    for rec in recs {
        if let Some((&start, (path, _))) = listing.batches.range(..rec.first).next_back()
            && !ends.contains_key(&start)
        {
            ctx.requests.get();
            ends.insert(start, start + (read_header(store, path).await?.2 as u64).max(1));
        }
    }
    // Each record goes to its own index, whatever the others do: put them DRAIN_PARALLEL at a time.
    let puts: Vec<futures_util::future::BoxFuture<'_, anyhow::Result<()>>> = recs.iter().map(|rec| Box::pin(materialize_record(ctx, store, dir, &listing, &ends, rec, heads)) as _).collect();
    futures_util::stream::iter(puts).buffer_unordered(DRAIN_PARALLEL).try_collect::<()>().await
}

/// How many requests draining a stream keeps in flight.
const DRAIN_PARALLEL: usize = 32;

/// One record of [`materialize`]: put-if-absent at its index, past whatever an object there (or
/// one starting before it) already holds.
async fn materialize_record(ctx: &Ctx, store: &dyn ObjectStore, dir: &Path, listing: &Listing, ends: &BTreeMap<u64, u64>, rec: &Record, heads: &Heads) -> anyhow::Result<()> {
    let _turn = ctx.copies.acquire().await;
    {
        let mut at = rec.first;
        let mut rest = &rec.entries[..];
        // An object starting before the record may already cover its beginning.
        let before = listing.batches.range(..at).next_back().map_or(at, |(start, _)| ends[start]);
        while !rest.is_empty() {
            // What's in a segment is there, whatever else starts behind it.
            let to = before.max(listing.merged_to(at));
            if to > at {
                rest = &rest[((to - at) as usize).min(rest.len())..];
                at = to;
                continue;
            }
            let n = listing.segs.range(at + 1..).next().map_or(rest.len(), |(a, _)| rest.len().min((a - at) as usize));
            ctx.requests.put();
            let opts = PutOptions { mode: PutMode::Create, ..Default::default() };
            let path = dir.clone().join(format!("{at:020}"));
            match store.put_opts(&path, encode_batch(rec.epoch, rec.writer, &rest[..n]).into(), opts).await {
                Ok(_) => {
                    heads.lock().insert(at, (rec.epoch, rec.writer, n as u32));
                    rest = &rest[n..];
                    at += n as u64;
                }
                Err(e) if is_already_exists(&e) => {
                    ctx.requests.get();
                    let head @ (_, writer, n) = read_header(store, &path).await?;
                    heads.lock().insert(at, head);
                    if writer != rec.writer {
                        // Someone else's object: the log moved on before this point, so nothing
                        // from here was ever confirmed.
                        break;
                    }
                    let k = (n as usize).max(1);
                    rest = &rest[k.min(rest.len())..];
                    at += k as u64;
                }
                Err(e) => return Err(e).with_context(|| format!("put {path}")),
            }
        }
    }
    Ok(())
}

async fn compactor(sh: Arc<Shared>) {
    compact_loop(&sh).await;
    if let Some(g) = &sh.ctx.group {
        sh.close_grouped(g).await;
    }
    // (`send` keeps nothing when nobody waits yet.)
    sh.done.send_replace(true);
}

async fn compact_loop(sh: &Arc<Shared>) {
    let mut every = (sh.ctx.cfg.compact_after / 2).max(Duration::from_millis(500));
    if let Some(g) = &sh.ctx.group {
        every = every.min((g.cfg.flush_after / 2).max(Duration::from_millis(100)));
    }
    while !sh.closed.load(Ordering::Acquire) {
        tokio::select! {
            _ = sh.wake.notified() => {}
            _ = tokio::time::sleep(every) => {}
        }
        if sh.closed.load(Ordering::Acquire) {
            return;
        }
        if let Some(g) = &sh.ctx.group
            && sh.flush_due(g)
        {
            let _w = sh.write.lock().await;
            if let Err(e) = sh.flush_locked(g).await {
                warn!(log = %sh.key, error = %format!("{e:#}"), "materializing staged entries failed");
            }
        }
        loop {
            match sh.compact_once(false).await {
                Ok(true) => continue,
                Ok(false) => break,
                Err(e) => {
                    warn!(log = %sh.key, error = %format!("{e:#}"), "compaction failed");
                    break;
                }
            }
        }
    }
}

enum PutErr {
    Fenced(u64),
    Other(anyhow::Error),
}

impl Shared {
    fn fenced_err(&self, current: u64) -> anyhow::Error {
        FencedError { log: self.key.clone(), epoch: self.epoch, current }.into()
    }

    async fn put_batch(&self, index: u64, body: Bytes) -> Result<(), PutErr> {
        self.put_or_existing(index, body).await.map(|_| ())
    }

    /// Put-if-absent at `index`. `Ok(Some(n))`: an object of ours was already there, holding `n`
    /// entries (an earlier attempt, or a copy a drainer made from our stream).
    async fn put_or_existing(&self, index: u64, body: Bytes) -> Result<Option<u32>, PutErr> {
        let path = self.dir.clone().join(format!("{index:020}"));
        let opts = PutOptions { mode: PutMode::Create, ..Default::default() };
        self.ctx.requests.put();
        match self.ctx.cfg.store.put_opts(&path, body.into(), opts).await {
            Ok(_) => Ok(None),
            Err(e) if is_already_exists(&e) => {
                self.ctx.requests.get();
                match read_header(self.ctx.cfg.store.as_ref(), &path).await {
                    Ok((_, w, n)) if w == self.writer => Ok(Some(n)),
                    Ok((e, _, _)) => Err(PutErr::Fenced(e)),
                    Err(e) => Err(PutErr::Other(e)),
                }
            }
            Err(e) => Err(PutErr::Other(e.into())),
        }
    }

    async fn released(&self) {
        let mut rx = self.done.subscribe();
        let _ = rx.wait_for(|d| *d).await;
    }

    fn insert_obj(&self, index: u64, end: u64, size: u64, kind: Kind) {
        let mut st = self.st.lock();
        let path = self.dir.clone().join(format!("{index:020}"));
        st.objs.insert(index, Obj { end, size, kind, path, born: Some(Instant::now()) });
        st.bytes += size;
    }

    /// Put a marker (or, with `link`, a link to that stream position) at the next index.
    async fn put_marker(&self, link: Option<(u64, u64)>) -> anyhow::Result<()> {
        let body = match link {
            Some((stream, from)) => encode_link(self.epoch, self.writer, stream, from),
            None => encode_batch(self.epoch, self.writer, &[]),
        };
        loop {
            let idx = self.st.lock().next;
            let there = match self.put_or_existing(idx, body.clone()).await {
                Ok(there) => there.is_some(),
                Err(PutErr::Fenced(cur)) => {
                    self.st.lock().fenced = Some(cur);
                    return Err(self.fenced_err(cur));
                }
                Err(PutErr::Other(e)) => return Err(e.context(format!("log {}: put marker", self.key))),
            };
            // An earlier one of ours can be there whose answer got lost, and the stream has changed
            // since: this one has to follow, or the next owner looks for entries in the wrong stream.
            let stored = match there {
                true => self.ctx.cfg.store.get(&self.dir.clone().join(format!("{idx:020}"))).await?.bytes().await?,
                false => body.clone(),
            };
            self.insert_obj(idx, idx + 1, stored.len() as u64, Kind::Marker);
            let mut st = self.st.lock();
            st.next = st.next.max(idx + 1);
            st.staged_from = st.staged_from.max(st.next);
            let stream = |b: &Bytes| b.get(HEADER_LEN..HEADER_LEN + 8).map(<[u8]>::to_vec);
            if stream(&stored) == stream(&body) {
                st.linked = link.map(|l| l.0);
                return Ok(());
            }
        }
    }

    /// Keep entries `[idx, idx + n)` that went into stream object `obj` (if known).
    fn stage(&self, g: &Group, idx: u64, entries: &[Bytes], obj: Option<(u64, u64)>) {
        let n = entries.len() as u64;
        let bytes: usize = entries.iter().map(|e| e.len()).sum();
        let mut st = self.st.lock();
        if st.staged_from >= st.next {
            st.staged_from = idx;
        }
        st.next = st.next.max(idx + n);
        st.staged_bytes += bytes;
        st.staged_since.get_or_insert_with(Instant::now);
        if let Some((stream, seq)) = obj {
            st.staged_objs.push((stream, seq, idx + n));
        }
        for (k, e) in entries.iter().enumerate() {
            st.tail_bytes += e.len();
            st.tail.push_back((idx + k as u64, e.clone()));
        }
        g.staged.fetch_add(bytes, Ordering::Relaxed);
    }

    fn flush_due(&self, g: &Group) -> bool {
        let st = self.st.lock();
        st.staged_from < st.next
            && (st.staged_bytes >= g.cfg.flush_bytes
                || st.staged_since.is_some_and(|t| t.elapsed() >= g.cfg.flush_after)
                || g.staged.load(Ordering::Relaxed) > g.cfg.max_staged_bytes)
    }

    /// Write staged entries into the log's own objects (the caller holds `write`), and the
    /// epoch marker if truncation moved `first`.
    async fn flush_locked(&self, g: &Arc<Group>) -> anyhow::Result<()> {
        let (mut at, staged): (u64, Vec<(u64, Bytes)>) = {
            let st = self.st.lock();
            (st.staged_from, st.tail.iter().filter(|(i, _)| *i >= st.staged_from).cloned().collect())
        };
        let mut rest = &staged[..];
        while !rest.is_empty() {
            // Chunks of about a segment each.
            let mut size = 0u64;
            let n = rest.iter().take_while(|(_, e)| {
                size += e.len() as u64 + 8;
                size <= self.ctx.cfg.segment_bytes
            });
            let n = n.count().max(1);
            let chunk: Vec<Bytes> = rest[..n].iter().map(|(_, e)| e.clone()).collect();
            let body = encode_batch(self.epoch, self.writer, &chunk);
            let len = body.len() as u64;
            match self.put_or_existing(at, body).await {
                Ok(None) => {
                    self.insert_obj(at, at + n as u64, len, Kind::Batch);
                    at += n as u64;
                    rest = &rest[n..];
                }
                // Already there (a drainer copied it from our stream): skip what it holds.
                Ok(Some(k)) => {
                    let k = (k as u64).max(1);
                    self.insert_obj(at, at + k, 0, Kind::Batch);
                    at += k;
                    rest = &rest[(k as usize).min(rest.len())..];
                }
                Err(PutErr::Fenced(cur)) => {
                    self.st.lock().fenced = Some(cur);
                    return Err(self.fenced_err(cur));
                }
                Err(PutErr::Other(e)) => return Err(e.context(format!("log {}: materialize staged entries", self.key))),
            }
            // If the next one fails, the flush goes on from here. This one may be merged by then.
            let mut st = self.st.lock();
            st.staged_from = st.staged_from.max(at);
        }
        let (released, bytes) = {
            let mut st = self.st.lock();
            st.staged_from = st.staged_from.max(at);
            let upto = st.staged_from;
            let (done, keep): (Vec<_>, Vec<_>) = st.staged_objs.drain(..).partition(|(_, _, end)| *end <= upto);
            st.staged_objs = keep;
            let bytes = std::mem::take(&mut st.staged_bytes);
            st.staged_since = None;
            trim_tail(&mut st, self.ctx.cfg.tail_bytes);
            (done, bytes)
        };
        g.staged.fetch_sub(bytes, Ordering::Relaxed);
        for (stream, seq, _) in released {
            g.release(stream, seq);
        }
        self.write_first().await
    }

    /// Say where the log starts, now that all of it is in its own objects, and delete what's before.
    async fn write_first(&self) -> anyhow::Result<()> {
        let (first, cut) = {
            let mut st = self.st.lock();
            if !std::mem::take(&mut st.first_dirty) {
                return Ok(());
            }
            (st.first, std::mem::take(&mut st.cut))
        };
        if let Err(e) = self.put_first(first).await {
            let mut st = self.st.lock();
            st.first_dirty = true;
            st.cut.extend(cut);
            return Err(e);
        }
        self.delete(cut).await;
        Ok(())
    }

    async fn put_first(&self, first: u64) -> anyhow::Result<()> {
        let mut known = self.marker.lock().await;
        match write_marker(&self.ctx, &self.dir, &mut known, Marker { epoch: self.epoch, first }).await? {
            Ok(_) => Ok(()),
            Err(current) => {
                // The next owner reads what this one would delete.
                self.st.lock().fenced = Some(current);
                Err(self.fenced_err(current))
            }
        }
    }

    async fn delete(&self, objs: Vec<Obj>) {
        for o in objs {
            self.ctx.requests.delete();
            if let Err(e) = self.ctx.cfg.store.delete(&o.path).await
                && !matches!(e, object_store::Error::NotFound { .. })
            {
                warn!(path = %o.path, error = %e, "could not delete truncated object");
            }
        }
    }

    /// Grouped append (the caller holds `write`).
    async fn append_grouped(&self, g: &Arc<Group>, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        let mut last = None;
        for _ in 0..5 {
            let (stream, from) = g.current();
            if self.st.lock().linked != Some(stream) {
                // What's staged elsewhere goes to our own objects before we point at a new
                // stream: only the last link is ever drained.
                self.flush_locked(g).await?;
                self.put_marker(Some((stream, from))).await?;
            }
            let idx = self.st.lock().next;
            let rec = Record { key: self.key.clone(), epoch: self.epoch, writer: self.writer, first: idx, entries: entries.clone() };
            match g.submit(stream, rec).await {
                Ok(obj) => {
                    self.stage(g, idx, &entries, Some(obj));
                    if self.flush_due(g) {
                        self.wake.notify_one();
                    }
                    return Ok(idx);
                }
                Err(GroupErr::Changed | GroupErr::Fenced) => continue,
                Err(GroupErr::Failed(e, obj)) => {
                    // It may have landed: keep the indices; the entries reach our own objects at
                    // the next flush either way.
                    self.stage(g, idx, &entries, obj);
                    self.wake.notify_one();
                    last = Some(anyhow::anyhow!("log {}: append failed: {e}", self.key));
                    break;
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("log {}: the stream kept changing", self.key)))
    }

    /// A closed log: materialize what it staged and mark the clean close, so whoever opens it
    /// next needn't drain our stream.
    async fn close_grouped(&self, g: &Arc<Group>) {
        let _w = self.write.lock().await;
        let linked = {
            let st = self.st.lock();
            if st.fenced.is_some() || st.destroyed {
                return;
            }
            st.linked.is_some()
        };
        if !linked {
            // It has only been cut.
            if let Err(e) = self.write_first().await {
                debug!(log = %self.key, error = %format!("{e:#}"), "could not say where the log starts on close");
            }
            return;
        }
        if let Err(e) = self.flush_locked(g).await {
            warn!(log = %self.key, error = %format!("{e:#}"), "could not materialize staged entries on close; the next owner drains the stream");
            return;
        }
        if let Err(e) = self.put_marker(None).await {
            warn!(log = %self.key, error = %format!("{e:#}"), "could not mark a clean close");
        }
    }

    fn record(&self, index: u64, entries: &[Bytes], size: u64) {
        let mut st = self.st.lock();
        let n = (entries.len() as u64).max(1);
        let path = self.dir.clone().join(format!("{index:020}"));
        st.objs.insert(index, Obj { end: index + n, size, kind: Kind::Batch, path, born: Some(Instant::now()) });
        st.bytes += size;
        st.next = st.next.max(index + n);
        for (k, e) in entries.iter().enumerate() {
            st.tail_bytes += e.len();
            st.tail.push_back((index + k as u64, e.clone()));
        }
        st.staged_from = st.next;
        trim_tail(&mut st, self.ctx.cfg.tail_bytes);
    }

    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        let started = Instant::now();
        let _w = self.write.lock().await;
        {
            let st = self.st.lock();
            if let Some(cur) = st.fenced {
                return Err(self.fenced_err(cur));
            }
            if st.destroyed {
                bail!("log {} was destroyed", self.key);
            }
            if entries.is_empty() {
                return Ok(st.next);
            }
        }
        if let Some(g) = &self.ctx.group {
            let bytes: u64 = entries.iter().map(|e| e.len() as u64).sum();
            let res = self.append_grouped(g, entries).await;
            self.ctx.metrics.record(started.elapsed(), bytes, res.is_ok());
            return res;
        }
        let pending = self.st.lock().uncertain.clone();
        if let Some((idx, body)) = pending {
            match self.put_batch(idx, body).await {
                Ok(()) => self.st.lock().uncertain = None,
                Err(PutErr::Fenced(cur)) => {
                    self.st.lock().fenced = Some(cur);
                    return Err(self.fenced_err(cur));
                }
                Err(PutErr::Other(e)) => {
                    self.ctx.metrics.record(started.elapsed(), 0, false);
                    return Err(e.context(format!("log {}: retrying an earlier batch", self.key)));
                }
            }
        }
        let idx = self.st.lock().next;
        let body = encode_batch(self.epoch, self.writer, &entries);
        let size = body.len() as u64;
        let bytes: u64 = entries.iter().map(|e| e.len() as u64).sum();
        let res = match self.put_batch(idx, body.clone()).await {
            Ok(()) => {
                self.record(idx, &entries, size);
                Ok(idx)
            }
            Err(PutErr::Fenced(cur)) => {
                self.st.lock().fenced = Some(cur);
                Err(self.fenced_err(cur))
            }
            Err(PutErr::Other(e)) => {
                // It may have landed: keep the indices and resend the same batch first next time.
                self.record(idx, &entries, size);
                self.st.lock().uncertain = Some((idx, body));
                Err(e.context(format!("log {}: append failed", self.key)))
            }
        };
        self.ctx.metrics.record(started.elapsed(), bytes, res.is_ok());
        if res.is_ok() && self.st.lock().objs.len() >= self.ctx.cfg.compact_min_batches {
            self.wake.notify_one();
        }
        res
    }

    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
        let mut out = Vec::new();
        let mut bytes = 0usize;
        let mut at = from;
        let mut ahead = HashMap::new();
        while out.len() < max && (out.is_empty() || bytes < max_bytes) {
            let obj = {
                let st = self.st.lock();
                at = at.max(st.first);
                if at >= st.next {
                    break;
                }
                if st.tail.front().is_some_and(|(i, _)| *i <= at) {
                    for (i, e) in st.tail.iter().skip_while(|(i, _)| *i < at) {
                        if out.len() >= max || (bytes > 0 && bytes + e.len() > max_bytes) {
                            break;
                        }
                        bytes += e.len();
                        out.push((*i, e.clone()));
                    }
                    break;
                }
                match st.objs.range(..=at).next_back().filter(|(_, o)| at < o.end) {
                    Some((i, o)) if o.kind == Kind::Marker => {
                        at = o.end.max(*i + 1);
                        continue;
                    }
                    Some((i, o)) => (*i, o.clone()),
                    None => match st.objs.range(at..).next() {
                        Some((i, _)) => {
                            at = *i;
                            continue;
                        }
                        None => break,
                    },
                }
            };
            let seg = match ahead.remove(&obj.1.path).or_else(|| self.ctx.cache.get(obj.1.path.as_ref())) {
                Some(seg) => seg,
                None => {
                    ahead = self.fetch_ahead(obj.0, max - out.len(), max_bytes.saturating_sub(bytes)).await;
                    match ahead.remove(&obj.1.path) {
                        Some(seg) => seg,
                        None => self.fetch(obj.0, &obj.1).await?,
                    }
                }
            };
            let next_at = seg.read_into(at, max, max_bytes, &mut out, &mut bytes);
            // Up to where the next one starts. What this one has beyond that may be another owner's
            // place: older builds could claim a log in the middle of what was never confirmed.
            let end = obj.1.end;
            for (_, e) in out.drain(out.partition_point(|(i, _)| *i < end)..) {
                bytes -= e.len();
            }
            if out.len() >= max || next_at < seg.end.min(end) {
                break;
            }
            at = end;
        }
        Ok(out)
    }

    /// The object at `index`, and with it those behind it that a reader of so much needs next: a log whose
    /// appends were never merged has one for each group of them. They come along if there's room just now,
    /// nobody waits for that: requests that hang hold up no other log. What can't be read isn't here, the
    /// reader comes to it in its turn and finds out why.
    async fn fetch_ahead(&self, index: u64, max: usize, max_bytes: usize) -> HashMap<Path, Arc<SegmentData>> {
        let mut next: Vec<(u64, Obj, Option<tokio::sync::SemaphorePermit>)> = Vec::new();
        let (mut entries, mut bytes) = (0, 0);
        for (i, o) in self.st.lock().objs.range(index..).filter(|(_, o)| o.kind != Kind::Marker).take(AHEAD) {
            let mut room = None;
            if !next.is_empty() {
                if entries >= max as u64 || bytes + o.size > AHEAD_BYTES.min(max_bytes as u64) {
                    break;
                }
                let Ok(r) = self.ctx.ahead.try_acquire_many((o.size >> 18) as u32 + 1) else { break };
                room = Some(r);
            }
            entries += o.end - i;
            bytes += o.size;
            next.push((*i, o.clone(), room));
        }
        let gets = next.into_iter().map(|(i, o, room)| async move {
            let seg = self.fetch(i, &o).await;
            drop(room);
            Some((o.path, seg.ok()?))
        });
        futures_util::future::join_all(gets).await.into_iter().flatten().collect()
    }

    async fn fetch(&self, index: u64, o: &Obj) -> anyhow::Result<Arc<SegmentData>> {
        let store = self.ctx.cfg.store.as_ref();
        match o.kind {
            Kind::Seg => tier::fetch_segment(store, &self.ctx.cache, &o.path).await,
            _ => {
                let key = o.path.to_string();
                if let Some(s) = self.ctx.cache.get(&key) {
                    return Ok(s);
                }
                let data = store.get(&o.path).await.with_context(|| format!("get {}", o.path))?.bytes().await?;
                let seg = Arc::new(decode_batch(index, data)?);
                self.ctx.cache.insert(&key, seg.clone());
                Ok(seg)
            }
        }
    }

    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        let _m = self.maint.lock().await;
        let (cut, first) = {
            let st = self.st.lock();
            if let Some(cur) = st.fenced {
                return Err(self.fenced_err(cur));
            }
            let in_objs = st.objs.iter().find(|(_, o)| o.end > before).map(|(i, _)| *i);
            let cut = match in_objs {
                // Staged entries are addressable one by one (they're in memory).
                _ if before >= st.staged_from => before.min(st.next),
                Some(i) => i,
                None => st.next,
            };
            let limit = st.uncertain.as_ref().map(|(i, _)| *i).unwrap_or(st.next);
            (cut.min(limit).max(st.first), st.first)
        };
        if cut <= first {
            return Ok(first);
        }
        let grouped = self.ctx.group.is_some();
        if !grouped {
            self.put_first(cut).await?;
        }
        let gone: Vec<Obj> = {
            let mut st = self.st.lock();
            st.first = cut;
            let keep = st.objs.split_off(&cut);
            let mut gone: Vec<Obj> = std::mem::replace(&mut st.objs, keep).into_values().collect();
            st.bytes -= gone.iter().map(|o| o.size).sum::<u64>();
            gone.retain(|o| o.kind != Kind::Marker);
            gone.iter().for_each(|o| self.ctx.cache.remove(o.path.as_ref()));
            // Staged entries stay until they're materialized, so a log's objects never have gaps.
            while st.tail.front().is_some_and(|(i, _)| *i < cut && *i < st.staged_from) {
                if let Some((_, e)) = st.tail.pop_front() {
                    st.tail_bytes -= e.len();
                }
            }
            if grouped {
                // Written with the next flush, and only then deleted: until then a reader starts
                // earlier and replays records that cancel out, which costs time, not correctness.
                st.first_dirty = true;
                st.cut.append(&mut gone);
            }
            gone
        };
        self.delete(gone).await;
        Ok(cut)
    }

    /// Merge the oldest run of batch objects into one segment. Returns whether it did.
    async fn compact_once(&self, force: bool) -> anyhow::Result<bool> {
        let _m = self.maint.lock().await;
        let cfg = &self.ctx.cfg;
        let run: Vec<(u64, Obj)> = {
            let st = self.st.lock();
            if st.fenced.is_some() || st.destroyed {
                return Ok(false);
            }
            let limit = st.uncertain.as_ref().map(|(i, _)| *i).unwrap_or(u64::MAX);
            let mut run = Vec::new();
            let mut size = 0;
            // What's behind the last segment.
            let from = st.objs.iter().rev().find(|(_, o)| o.kind == Kind::Seg).map_or(0, |(i, _)| *i + 1);
            for (i, o) in st.objs.range(from..) {
                let old = force || o.born.is_none_or(|b| b.elapsed() >= cfg.compact_after);
                if !old || *i >= limit || size >= cfg.segment_bytes {
                    break;
                }
                size += o.size;
                run.push((*i, o.clone()));
            }
            // Never fold the newest object away: it holds the writer's tail.
            if run.last().is_some_and(|(_, o)| o.end >= st.next) {
                run.pop();
            }
            let batches = run.iter().filter(|(_, o)| o.kind == Kind::Batch).count();
            if run.len() < 2 || batches == 0 || (!force && run.len() < cfg.compact_min_batches && size < cfg.segment_bytes) {
                return Ok(false);
            }
            run
        };
        let mut entries = Vec::new();
        for (i, o) in &run {
            if o.kind == Kind::Batch {
                // Up to where the next one starts: the two may lie across each other ([`look_at`]).
                entries.extend(self.fetch(*i, o).await?.entries.iter().filter(|(at, _)| *at < o.end).cloned());
            }
        }
        let (a, b) = (run[0].0, run[run.len() - 1].1.end);
        let data = tier::encode_segment(&entries, a, b);
        let size = data.len() as u64;
        let path = self.dir.clone().join("seg").join(format!("{a:020}-{b:020}"));
        cfg.store.put(&path, data.into()).await.with_context(|| format!("put {path}"))?;
        let ok = {
            let mut st = self.st.lock();
            if run.iter().all(|(i, _)| st.objs.contains_key(i)) {
                for (i, o) in &run {
                    st.objs.remove(i);
                    st.bytes -= o.size;
                }
                st.objs.insert(a, Obj { end: b, size, kind: Kind::Seg, path: path.clone(), born: None });
                st.bytes += size;
                true
            } else {
                false
            }
        };
        if !ok {
            let _ = cfg.store.delete(&path).await;
            return Ok(false);
        }
        for (_, o) in run.into_iter().filter(|(_, o)| o.kind == Kind::Batch) {
            self.ctx.cache.remove(o.path.as_ref());
            let _ = cfg.store.delete(&o.path).await;
        }
        debug!(log = %self.key, first = a, end = b, bytes = size, "compacted batches");
        Ok(true)
    }

    async fn destroy(&self) -> anyhow::Result<()> {
        self.dying.store(true, Ordering::Release);
        let _m = self.maint.lock().await;
        let _w = self.write.lock().await;
        let store = &self.ctx.cfg.store;
        let metas: Vec<_> = store.list(Some(&self.dir)).try_collect().await?;
        for m in metas {
            self.ctx.cache.remove(m.location.as_ref());
            let _ = store.delete(&m.location).await;
        }
        let released = {
            let mut st = self.st.lock();
            st.destroyed = true;
            st.first_dirty = false;
            st.cut.clear();
            st.first = st.next;
            st.objs.clear();
            st.tail.clear();
            st.tail_bytes = 0;
            st.bytes = 0;
            st.uncertain = None;
            st.staged_from = st.next;
            st.staged_since = None;
            (std::mem::take(&mut st.staged_bytes), std::mem::take(&mut st.staged_objs))
        };
        if let Some(g) = &self.ctx.group {
            g.staged.fetch_sub(released.0, Ordering::Relaxed);
            for (stream, seq, _) in released.1 {
                g.release(stream, seq);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Log for ExpressLog {
    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        self.sh.append(entries).await
    }

    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
        self.sh.read(from, max, max_bytes).await
    }

    fn bounds(&self) -> (u64, u64) {
        let st = self.sh.st.lock();
        (st.first, st.next)
    }

    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        self.sh.truncate_prefix(before).await
    }

    fn bytes(&self) -> u64 {
        self.sh.st.lock().bytes
    }

    async fn destroy(&self) -> anyhow::Result<()> {
        self.sh.destroy().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_roundtrip() {
        let b = encode_batch(5, 9, &[Bytes::from_static(b"a"), Bytes::from_static(b"bc")]);
        assert_eq!(decode_header(&b).unwrap(), (5, 9, 2));
        let s = decode_batch(40, b).unwrap();
        assert_eq!(s.end, 42);
        assert_eq!(s.entries[1], (41, Bytes::from_static(b"bc")));
        let m = decode_batch(7, encode_batch(1, 1, &[])).unwrap();
        assert_eq!((m.end, m.entries.len()), (8, 0));
    }

    #[tokio::test]
    async fn who_asks_after_a_log_has_closed_hears_it() {
        let store = S3ExpressStore::new(ExpressConfig::new(Arc::new(object_store::memory::InMemory::new()), "logs"));
        let log = store.open_log("q", 1).await.unwrap();
        let sh = log.sh.clone();
        drop(log);
        // Its task has ended when nobody else has it any more.
        while Arc::strong_count(&sh) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::timeout(Duration::from_secs(5), store.released("q")).await.expect("it has closed");
    }
}
