//! One shard's engine: writes, realtime reads, refresh, flush and merges.
//!
//! # Concurrency
//!
//! Index and delete operations run concurrently. Each holds, for its whole duration, a shared
//! lock on the writer state (segments and buffers can't change under it) and the lock of the
//! version-map stripe of its `_id` (serializing operations on one id, as Elasticsearch's
//! per-uid lock does). It borrows a free indexing buffer from a pool, so threads write to
//! different buffers. Refresh, merge installation and buffer conversion take the state lock
//! exclusively only to swap lists; writing segments happens outside every lock, and a buffer
//! being written is only read (an `RwLock`), so gets and updates of its docs don't wait.
//!
//! # Versions and locations
//!
//! The live version map holds, per recently written id, its seq no / term / version and, for
//! docs still in an indexing buffer, where they are; deletes keep a tombstone (in a map of
//! their own) for `index.gc_deletes`, pruned by later deletes and refreshes. Both count in
//! the shard's memory figures; entries of buffered docs also count toward the buffer budget.
//! Ids not in the map are looked up in the segments (`_id` terms,
//! Bloom-filtered) with their `_seq_no`, `_version` and `_primary_term` doc values. When a
//! buffer becomes a segment its map entries are dropped (the segment answers from then on),
//! so the map only ever points into buffers.
//!
//! # Visibility and durability
//!
//! A refresh turns every buffer into an in-memory segment and publishes a new point-in-time
//! [`Searcher`]. Converting buffers because of memory pressure does not publish (Elasticsearch's
//! internal refresh). A flush writes segments as files into the shard directory (when one is
//! configured) and returns the commit for `search-store` to upload: segment files, live docs and
//! the local checkpoint covered, all captured in one critical section with no write in flight,
//! so a commit holds every operation whole or not at all. The commit also says what the
//! published searcher showed of it ([`PublishedView`]: segments written since the last refresh,
//! docs deleted since), so a shard reopened on it ([`Shard::open_published`]) searches what it
//! searched before and the next refresh publishes the rest, as if it had never closed. Callers apply operations here first
//! and then append them to the WAL with the returned sequence numbers (a write that fails
//! after getting one returns [`Error::Rejected`] with it, for a no-op record); replay uses
//! [`Origin::Replay`], which tolerates any order and duplicates.
//!
//! # Limits
//!
//! A shard holds at most [`ShardConfig::max_docs`] docs (Lucene's `IndexWriter.MAX_DOCS`,
//! deleted docs included until merged away), so global doc ids always fit a `u32`.
//!
//! # Cold segments
//!
//! A segment still downloading opens through [`gate`]: only what readers parse must be in;
//! postings and stored documents are awaited per field on first use, merges wait for the whole
//! file, and writes never wait.
//!
//! # Idle cost
//!
//! No thread or timer exists unless a merge is running: merge threads are spawned when the
//! policy finds work and exit when there is none.

pub mod checkpoint;
pub mod gate;
pub mod ops;

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use parking_lot::{Condvar, Mutex, RwLock};
use search_codec::stored::{OwnedStoredValue, StoredOptions, decode_doc};
use search_codec::{
    BpOptions, LiveDocs, MergeInput, MergeSource, PostingsFlags, RemappedSource, SegmentReader, Slice, SpillOptions,
    WriteOptions, bp_reorder, write_segment_with,
};

use crate::buffer::source::BufferSource;
use crate::buffer::{Buffer, DocMeta};
use crate::error::{Error, Result};
use crate::merge::budget::MergePlan;
use crate::merge::policy::{MergePolicyConfig, SegInfo};
use crate::merge::sort::block_sort_map;
use crate::schema::{ID_FIELD, PRIMARY_TERM_FIELD, SEQ_NO_FIELD, Schema, VERSION_FIELD};
use crate::search::{SegmentCore, Searcher};
use crate::util::bitset::FixedBitSet;
use checkpoint::Tracker;
pub use gate::SegmentGate;
pub use ops::{
    ConflictKind, DeleteOp, IndexOp, MATCH_ANY, NOT_FOUND, OpResult, OpType, Origin, VersionConflict, VersionType,
};

const STRIPES: usize = 64;

/// Segments a forced merge (`_forcemerge` to a segment count, expunge deletes) produces with
/// fewer docs than this keep their merge order instead of being BP-reordered: under twice the
/// smallest partition BP has nothing to gain, and the reorder would only reshuffle small
/// indices.
const BP_MIN_MERGE_DOCS: u32 = 1 << 16;
/// The same for natural merges: the size Lucene's `BPReorderingMergePolicy` suggests for
/// `minNaturalMergeNumDocs` (2^18), so that only the large segments that matter for search
/// speed are reordered. With 2^16, BP and writing the reordered segment were about half of all
/// merge CPU while indexing (http_logs, 8 clients): every mid-size merge reordered docs that the
/// next level reorders again.
const BP_MIN_NATURAL_MERGE_DOCS: u32 = 1 << 18;

/// Merges in flight beyond a shard's merge threads before indexing is throttled: Elasticsearch's
/// `index.merge.scheduler.max_merge_count` default (`max_thread_count + 5`).
const MAX_MERGE_COUNT_EXTRA: usize = 5;
/// Segment attribute marking segments that contain nested blocks.
pub const NESTED_ATTR: &str = "roll.nested";

/// How long indexing has been throttled ([`Shard::indexing_throttle`]): since when the
/// throttle is on (`None`: it's off), and the milliseconds of its earlier periods.
#[derive(Default)]
struct ThrottleClock {
    since: Option<Instant>,
    millis: u64,
}

/// Shard settings.
#[derive(Clone, Debug)]
pub struct ShardConfig {
    /// The primary term operations get (`_primary_term`).
    pub primary_term: i64,
    /// Where segment files (`<id hex>.seg`) are written by flushes and merges, and where
    /// writing spills; `None` keeps everything in memory.
    pub dir: Option<PathBuf>,
    /// Indexing buffer budget: past it, the largest buffer becomes a segment (unpublished).
    pub max_buffer_bytes: usize,
    pub merge_policy: MergePolicyConfig,
    /// Concurrent background merges (`index.merge.scheduler.max_thread_count`); 0 runs
    /// merges, and the buffer conversions memory pressure starts, in the thread that triggers
    /// them.
    pub merge_threads: usize,
    /// The node's merge budget ([`crate::merge::budget`]): with one, the shard's first running
    /// merge takes an own thread from it, every merge beside that one a pool thread and its
    /// memory, and merges' fan-out (BP, HNSW) is borrowed from its pool; without, the shard runs
    /// up to `merge_threads` merges on its own, each fanning out as configured.
    pub merge_share: Option<crate::merge::budget::MergeShare>,
    /// `index.gc_deletes`: how long delete tombstones stay in the version map.
    pub gc_deletes: Duration,
    /// Checkpoint of the segments opened (from the manifest); default: their max seq no.
    pub local_checkpoint: Option<i64>,
    /// Reorder merged segments with BP when the index is not sorted.
    pub bp_reorder: bool,
    /// Train the stored-fields zstd dictionary of refreshed segments (merges always do);
    /// otherwise refreshes finalize sampled documents into one, which costs a few ms.
    pub refresh_stored_dictionary: bool,
    /// Threads building HNSW graphs while writing a segment.
    pub vector_threads: usize,
    /// Cache doc sets of recurring costly filters (`index.queries.cache.enabled`).
    pub query_cache: bool,
    /// Most docs (nested children and deleted docs not yet merged away included) the shard
    /// holds: Lucene's `IndexWriter.MAX_DOCS` ([`MAX_DOCS`]), which keeps every global doc id
    /// in a `u32`. Lower only in tests.
    pub max_docs: u64,
    /// Most memory one document's inversion may add to the buffer
    /// ([`crate::buffer::MAX_DOC_ANALYSIS_BYTES`]); past it the analysis stops and the document is
    /// refused.
    pub max_doc_analysis_bytes: usize,
    /// The node's budget for documents being inverted, shared by its shards
    /// ([`crate::buffer::AnalysisBudget`]; `None`: none).
    pub analysis_budget: Option<Arc<crate::buffer::AnalysisBudget>>,
}

/// Lucene's `IndexWriter.MAX_DOCS`: the most docs one shard holds.
pub const MAX_DOCS: u64 = search_codec::MAX_DOCS as u64;

/// `ReferenceDocs.LUCENE_MAX_DOCS_LIMIT` as Elasticsearch 9.5 renders it.
const MAX_DOCS_LIMIT_DOCS: &str = "https://www.elastic.co/docs/deploy-manage/production-guidance/optimize-performance/size-shards?version=9.5#troubleshooting-max-docs-limit";

impl Default for ShardConfig {
    fn default() -> Self {
        let cores = crate::search::pool::cores();
        ShardConfig {
            primary_term: 1,
            dir: None,
            max_buffer_bytes: 64 << 20,
            merge_policy: MergePolicyConfig::default(),
            merge_threads: (cores / 2).clamp(1, 4),
            merge_share: None,
            gc_deletes: Duration::from_secs(60),
            local_checkpoint: None,
            bp_reorder: true,
            refresh_stored_dictionary: false,
            vector_threads: cores.min(8),
            query_cache: true,
            max_docs: MAX_DOCS,
            max_doc_analysis_bytes: crate::buffer::MAX_DOC_ANALYSIS_BYTES,
            analysis_budget: None,
        }
    }
}

/// An existing segment to open the shard with.
#[derive(Clone)]
pub struct SegmentHandle {
    pub data: Slice,
    /// Live docs (`None`: no deletions).
    pub live: Option<LiveDocs>,
    /// The file backing `data`, if any.
    pub path: Option<PathBuf>,
    /// Set when `data` is still downloading ([`SegmentHandle::fetching`]).
    pub gate: Option<Arc<dyn gate::SegmentGate>>,
}

impl SegmentHandle {
    /// A segment over bytes already in memory or mapped.
    pub fn new(data: Slice) -> SegmentHandle {
        SegmentHandle { data, live: None, path: None, gate: None }
    }

    /// A memory-mapped segment file.
    pub fn from_file(path: impl Into<PathBuf>) -> Result<SegmentHandle> {
        let path = path.into();
        Ok(SegmentHandle { path: Some(path.clone()), ..SegmentHandle::new(Slice::map_file(&path)?) })
    }

    /// A segment whose file is still downloading: `data` maps the whole file (bytes not yet
    /// arrived read as zeros, as search-store's `SegmentFetch::map_partial` gives it) and
    /// `gate` tells which ranges are in. The shard opens once the parts a reader parses are
    /// in and waits for the rest per field as queries need it ([`gate`]). Such a segment is
    /// the store's already: flushes report it as not new and never copy its bytes.
    pub fn fetching(data: Slice, gate: Arc<dyn gate::SegmentGate>) -> SegmentHandle {
        SegmentHandle { gate: Some(gate), ..SegmentHandle::new(data) }
    }

    /// Adds encoded live docs (as returned in a [`FlushOutcome`]).
    pub fn with_live_bytes(mut self, bytes: &[u8]) -> Result<SegmentHandle> {
        if let Some(g) = &self.gate {
            g.wait_ready(std::slice::from_ref(&(0..search_codec::container::HEADER_LEN as u64)))?;
        }
        let id = segment_id_of(&self.data)?;
        self.live = Some(LiveDocs::decode(bytes, id)?.0);
        Ok(self)
    }
}

/// The segment id in a segment file's header.
fn segment_id_of(data: &[u8]) -> Result<[u8; 16]> {
    use search_codec::container::{HEADER_LEN, MAGIC};
    if data.len() < HEADER_LEN || data[..4] != MAGIC {
        return Err(search_codec::Error::Corrupt("bad segment header magic".into()).into());
    }
    Ok(data[8..24].try_into().unwrap())
}

/// A segment of a commit.
#[derive(Clone, Debug)]
pub struct FlushedSegment {
    pub id: [u8; 16],
    /// The segment file (`<id hex>.seg` in the shard directory), when one is configured.
    pub path: Option<PathBuf>,
    /// The segment bytes (zero-copy: a memory map or the in-memory buffer).
    pub data: Slice,
    pub max_doc: u32,
    pub del_count: u32,
    /// Live docs encoded with [`LiveDocs::encode`], when the segment has deletions.
    pub live_docs: Option<Vec<u8>>,
    /// Whether the live docs changed since the previous flush.
    pub live_changed: bool,
    /// Whether this flush is the first to report the segment.
    pub new: bool,
}

/// A commit point for the store.
#[derive(Clone, Debug)]
pub struct FlushOutcome {
    /// Every segment of the shard, in order.
    pub segments: Vec<FlushedSegment>,
    pub max_seq_no: i64,
    /// Every operation with a seq no up to this is in `segments`.
    pub local_checkpoint: i64,
    pub primary_term: i64,
    /// What the published searcher showed of the commit, when that is less than all of it.
    /// `None`: everything (or something a view over the commit can't express, such as a doc
    /// the searcher showed that a merge since dropped; reopening then shows everything, as
    /// Elasticsearch does after a restart).
    pub published: Option<PublishedView>,
}

/// The searcher published when a commit was taken, relative to that commit: what a refresh
/// had not published yet ([`FlushOutcome::published`], [`Shard::open_published`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PublishedView {
    /// Positions (in the commit's segment list) of segments written since the last refresh,
    /// ascending.
    pub hidden: Vec<u32>,
    /// Per position (ascending), the docs deleted since the last refresh: live in the searcher,
    /// deleted in the commit's live docs. Ascending, never empty.
    pub deleted: Vec<(u32, Vec<u32>)>,
    /// Per position (ascending), segments merged since the last refresh from segments the
    /// searcher showed: the docs it did not show (written since the refresh), ascending. The
    /// view shows every other doc, deleted in the commit or not.
    pub merged: Vec<(u32, Vec<u32>)>,
}

/// Most deletes a [`PublishedView`] lists; past it the commit counts as all published.
pub const MAX_VIEW_DELETES: usize = 100_000;

/// A document read by id.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredDoc {
    pub seq_no: i64,
    pub primary_term: i64,
    pub version: i64,
    /// Stored fields (`_id` is field 0).
    pub fields: Vec<(u32, OwnedStoredValue)>,
    /// The raw vectors of the fields [`Shard::get_with_vectors`] asked for that the doc has.
    pub vectors: Vec<(u32, Vec<u8>)>,
}

/// Memory and size figures of a shard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShardStats {
    pub num_docs: u64,
    pub deleted_docs: u64,
    pub segments: usize,
    pub segment_bytes: u64,
    /// Segment bytes held in heap (refreshed but not yet flushed to files).
    pub segment_memory_bytes: u64,
    pub segment_heap_bytes: u64,
    pub buffer_bytes: u64,
    pub buffered_docs: u64,
    pub version_map_entries: u64,
    /// Estimated heap of the version map, delete tombstones included (Elasticsearch's
    /// `segments.version_map_memory_in_bytes`). Entries of buffered docs count toward the
    /// indexing buffer budget (a conversion frees them); tombstones live `gc_deletes`.
    pub version_map_bytes: u64,
    /// Merges running now (background and forced).
    pub merges_running: usize,
    /// Pool threads the shard's background merges hold now ([`crate::merge::budget`]).
    pub merges_extra_threads: usize,
    /// Memory the running merges reserved ([`crate::merge::budget::merge_bytes`]; with a node
    /// budget only): count it with the shard's resident memory.
    pub merges_memory_bytes: u64,
    /// Background merges that failed (not counting those an unload stopped), and the last
    /// failure. A failed merge's segments wait before the next try: 1 s, doubling to 17 min.
    pub merges_failed: u64,
    pub merges_last_failure: Option<String>,
    /// Merges written in their merge order because BP's forward index wouldn't fit its budget.
    pub merges_bp_skipped: u64,
    /// Docs (`max_doc` sum) and bytes of the segments being merged now.
    pub merges_current_docs: u64,
    pub merges_current_bytes: u64,
    /// Finished merges, with the docs and bytes of their input segments and their run time
    /// (Elasticsearch's `merges.total`, `total_docs`, `total_size_in_bytes`, `total_time`).
    pub merges_total: u64,
    pub merges_total_docs: u64,
    pub merges_total_bytes: u64,
    pub merges_total_time: Duration,
    /// Refreshes that published a new searcher.
    pub refreshes_total: u64,
    /// [`Shard::refresh`] calls, changed or not, and the time spent in them (Elasticsearch
    /// counts every refresh in `refresh.total` / `total_time_in_millis`).
    pub refresh_calls: u64,
    pub refresh_time: Duration,
    pub flushes_total: u64,
    pub flush_time: Duration,
    pub max_seq_no: i64,
    pub local_checkpoint: i64,
}

/// Info about one segment.
#[derive(Clone, Debug)]
pub struct SegmentStatus {
    pub id: [u8; 16],
    pub max_doc: u32,
    pub del_count: u32,
    pub size_bytes: u64,
    pub in_memory: bool,
    pub searchable: bool,
}

struct BufferSlot {
    uid: u64,
    /// Written only while checked out to one writer; a frozen buffer (being written as a
    /// segment) is only read, so realtime gets and deletes of its docs never wait for the
    /// segment write.
    buf: RwLock<Buffer>,
    deletes: Mutex<Vec<u32>>,
}

struct LiveState {
    live: Option<Arc<LiveDocs>>,
    lgen: u64,
    flushed_gen: u64,
}

struct SegEntry {
    uid: u64,
    id: [u8; 16],
    max_doc: u32,
    size: u64,
    core: RwLock<Arc<SegmentCore>>,
    path: Mutex<Option<PathBuf>>,
    /// A file we wrote that no flush has handed to the caller yet (removed when dropped).
    owned_file: Mutex<Option<PathBuf>>,
    live: Mutex<LiveState>,
    merging: AtomicBool,
    reported: AtomicBool,
    nested: bool,
    /// Opened while its file was downloading: the store's already (never persisted here).
    fetching: bool,
    /// Retained deletes as last counted: (live-docs generation, retained from, count).
    retained: Mutex<Option<(u64, i64, u32)>>,
    /// For a segment merged since the last refresh: what it was merged from, so a commit can
    /// still describe the searcher, which shows the sources ([`PublishedView::merged`]).
    origin: Mutex<Option<Arc<MergeOrigin>>>,
}

/// Where a merged segment's docs came from, kept until a refresh publishes it.
struct MergeOrigin {
    /// The merged segments, in merge order.
    sources: Vec<OriginSource>,
    /// The reorder of their concatenation (index sort, BP), if any.
    map: Option<search_codec::DocMap>,
}

struct OriginSource {
    uid: u64,
    max_doc: u32,
    /// Its live docs when the merge started (`None`: all): the docs the merge kept.
    live: Option<Arc<LiveDocs>>,
    /// Where its kept docs start in the concatenation.
    base: u32,
    /// Its own origin, when it was itself merged since the last refresh.
    origin: Option<Arc<MergeOrigin>>,
}

/// Merges past this many docs keep no [`MergeOrigin`] (its doc map would stay in memory until
/// the next refresh): a commit before that refresh shows everything on reopen.
const MAX_ORIGIN_DOCS: u32 = 2 << 20;

impl MergeOrigin {
    fn reorder(&self, concat: u32) -> Option<u32> {
        match &self.map {
            Some(m) => m.old_to_new(concat),
            None => Some(concat),
        }
    }

    /// Calls `emit` with the doc of the merged segment of every doc the searcher showed
    /// (`shown`: the live docs it showed, by segment uid), adding the shown segments reached
    /// to `reached`. False when a shown doc is not in the merged segment (deleted after the
    /// refresh, before the merge: no view over the commit can show it) or `emit` refuses.
    fn shown_docs(&self, shown: &HashMap<u64, Option<&LiveDocs>>, reached: &mut HashSet<u64>, emit: &mut dyn FnMut(u32) -> bool) -> bool {
        for s in &self.sources {
            let kept = |d: u32| s.live.as_ref().is_none_or(|l| l.is_live(d));
            if let Some(&shown_live) = shown.get(&s.uid) {
                reached.insert(s.uid);
                let mut rank = 0u32;
                for d in 0..s.max_doc {
                    let k = kept(d);
                    if shown_live.is_none_or(|l| l.is_live(d)) {
                        let Some(nd) = k.then(|| self.reorder(s.base + rank)).flatten() else { return false };
                        if !emit(nd) {
                            return false;
                        }
                    }
                    rank += k as u32;
                }
            } else if let Some(inner) = &s.origin {
                let mut ranks = Vec::with_capacity(s.max_doc as usize);
                let mut rank = 0u32;
                for d in 0..s.max_doc {
                    ranks.push(rank);
                    rank += kept(d) as u32;
                }
                let ok = inner.shown_docs(shown, reached, &mut |d| {
                    if !kept(d) {
                        return false;
                    }
                    match self.reorder(s.base + ranks[d as usize]) {
                        Some(nd) => emit(nd),
                        None => false,
                    }
                });
                if !ok {
                    return false;
                }
            }
        }
        true
    }
}

impl Drop for SegEntry {
    fn drop(&mut self) {
        if let Some(p) = self.owned_file.get_mut().take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl SegEntry {
    fn new(uid: u64, reader: SegmentReader, live: Option<LiveDocs>, path: Option<PathBuf>, owned: bool) -> SegEntry {
        SegEntry::with_gate(uid, reader, live, path, owned, None, false)
    }

    fn with_gate(
        uid: u64,
        reader: SegmentReader,
        live: Option<LiveDocs>,
        path: Option<PathBuf>,
        owned: bool,
        gate: Option<Arc<gate::Gate>>,
        fetching: bool,
    ) -> SegEntry {
        let live = live.filter(|l| l.num_deleted() > 0).map(Arc::new);
        let nested = reader.info().attributes.get(NESTED_ATTR).is_some_and(|v| v == "true");
        SegEntry {
            uid,
            id: reader.id(),
            max_doc: reader.max_doc(),
            size: reader.size_in_bytes(),
            fetching,
            core: RwLock::new(Arc::new(SegmentCore::with_gate(uid, reader, gate))),
            owned_file: Mutex::new(if owned { path.clone() } else { None }),
            path: Mutex::new(path),
            live: Mutex::new(LiveState { live, lgen: 0, flushed_gen: 0 }),
            merging: AtomicBool::new(false),
            reported: AtomicBool::new(false),
            nested,
            retained: Mutex::new(None),
            origin: Mutex::new(None),
        }
    }

    fn reader(&self) -> SegmentReader {
        self.core.read().reader.clone()
    }

    /// Whether every byte of the file is readable (merges read all of it).
    fn is_complete(&self) -> bool {
        self.core.read().is_complete()
    }

    /// Blocks until every byte of the file is readable.
    fn wait_complete(&self) -> Result<()> {
        let g = self.core.read().gate.clone();
        match g {
            Some(g) => g.wait_complete(),
            None => Ok(()),
        }
    }

    fn del_count(&self) -> u32 {
        self.live.lock().live.as_ref().map_or(0, |l| l.num_deleted())
    }

    /// Deleted docs the soft-deletes retention keeps: those of operations with seq no at least
    /// `from` (a nested child goes with its root). Counted once per live-docs generation.
    fn retained_deletes(&self, from: i64) -> u32 {
        let (live, lgen) = {
            let st = self.live.lock();
            match &st.live {
                Some(l) => (l.clone(), st.lgen),
                None => return 0,
            }
        };
        if let Some((g, f, n)) = *self.retained.lock()
            && g == lgen
            && f == from
        {
            return n;
        }
        let n = if from <= 0 || (self.fetching && !self.is_complete()) {
            // Every operation is retained (or the doc values aren't here yet: count them all).
            live.num_deleted()
        } else {
            let r = self.reader();
            match r.numeric(SEQ_NO_FIELD) {
                None => 0,
                Some(seq) => {
                    let mut n = 0u32;
                    for (wi, w) in live.words().iter().enumerate() {
                        let mut dead = !w;
                        while dead != 0 {
                            let d = (wi * 64) as u32 + dead.trailing_zeros();
                            dead &= dead - 1;
                            if d >= self.max_doc {
                                break;
                            }
                            // Children of a nested block carry no seq no: their root (the
                            // block's last doc) does.
                            let mut root = d;
                            let s = loop {
                                match seq.get(root) {
                                    Some(v) => break v,
                                    None if root + 1 < self.max_doc => root += 1,
                                    None => break i64::MAX,
                                }
                            };
                            n += u32::from(s >= from);
                        }
                    }
                    n
                }
            }
        };
        *self.retained.lock() = Some((lgen, from, n));
        n
    }


    /// Deletes docs; returns how many were live.
    fn delete(&self, docs: impl IntoIterator<Item = u32>) -> u32 {
        let mut st = self.live.lock();
        let max_doc = self.max_doc;
        let l = st.live.get_or_insert_with(|| Arc::new(LiveDocs::all_live(max_doc)));
        let l = Arc::make_mut(l);
        let mut n = 0;
        for d in docs {
            if d < max_doc && l.delete(d) {
                n += 1;
            }
        }
        if n > 0 {
            st.lgen += 1;
        }
        n
    }

    /// The doc range of the block whose root is `root`.
    fn block(&self, root: u32) -> std::ops::Range<u32> {
        if !self.nested {
            return root..root + 1;
        }
        let r = self.reader();
        let Some(pt) = r.numeric(PRIMARY_TERM_FIELD) else { return root..root + 1 };
        let docs = pt.docs();
        let start = match docs.rank(root) {
            Some(0) | None => 0,
            Some(k) => docs.select(k - 1).map_or(0, |p| p + 1),
        };
        start..root + 1
    }

    /// The live root doc with `_id == id` and its seq no, version and term.
    fn lookup(&self, id: &[u8], hash: u64) -> Option<(u32, i64, i64, i64)> {
        let core = self.core.read();
        let r = &core.reader;
        let terms = r.terms(ID_FIELD)?;
        let st = terms.seek_exact_hashed(id, hash)?;
        let mut pc = terms.postings(&st, PostingsFlags::DOCS);
        let live = self.live.lock();
        let mut found = None;
        loop {
            let d = pc.next();
            if d == search_codec::NO_MORE_DOCS {
                break;
            }
            if live.live.as_ref().is_none_or(|l| l.is_live(d)) {
                found = Some(d);
            }
        }
        drop(live);
        let d = found?;
        let get = |f: u32| r.numeric(f).and_then(|v| v.get(d)).unwrap_or(0);
        Some((d, get(SEQ_NO_FIELD), get(VERSION_FIELD), get(PRIMARY_TERM_FIELD)))
    }
}

/// A buffered (not yet in a segment) doc of an id.
struct VersionValue {
    seq_no: i64,
    term: i64,
    version: i64,
    slot: Arc<BufferSlot>,
    doc: u32,
}

/// Elasticsearch's peer-recovery retention lease of the primary: operations from `from` on are
/// retained (their deleted docs stay in segments, and merges don't count them as deletes); the
/// lease moves to the checkpoint once per [`RETENTION_SYNC`], as
/// `index.soft_deletes.retention_lease.sync_interval` renews it.
struct Retention {
    from: i64,
    /// The checkpoint seen at `next_at`: the lease's next position.
    next: i64,
    next_at: Instant,
}

/// `index.soft_deletes.retention_lease.sync_interval` (30 s).
pub const RETENTION_SYNC: Duration = Duration::from_secs(30);

/// A delete, remembered for `index.gc_deletes` (and until the checkpoint passes it).
struct Tombstone {
    seq_no: i64,
    version: i64,
    at: Instant,
}

/// Version-map memory per entry: key and value inline in the table, its control byte and
/// load-factor slack, the key's own allocation (the id is copied: a key must never keep a
/// whole request body alive). An estimate, as Elasticsearch's `RamUsageEstimator` figures are.
const fn entry_bytes<V>(id_len: usize) -> usize {
    (std::mem::size_of::<(Bytes, V)>() + 1) * 8 / 7 + id_len + 16
}

/// Live entries (buffered docs, dropped when their buffer becomes a segment) and tombstones
/// are separate maps: pruning tombstones walks only tombstones, and an id is in at most one.
/// One stripe of the version map. Ids hash with foldhash (randomly seeded per map): SipHash
/// was about 1% of bulk indexing CPU.
#[derive(Default)]
struct Stripe {
    map: HashMap<Bytes, VersionValue, foldhash::fast::RandomState>,
    tombstones: HashMap<Bytes, Tombstone, foldhash::fast::RandomState>,
}

/// Where the current live doc of an id is.
enum Current {
    NotFound,
    Deleted { seq_no: i64, version: i64 },
    Live { seq_no: i64, term: i64, version: i64, loc: Loc },
}

enum Loc {
    Buffer(Arc<BufferSlot>, u32),
    Segment(Arc<SegEntry>, u32),
}

struct State {
    schema: Arc<Schema>,
    segments: Vec<Arc<SegEntry>>,
    buffers: Mutex<Vec<Arc<BufferSlot>>>,
    frozen: Vec<Arc<BufferSlot>>,
    query_cache: Option<Arc<crate::search::cache::QueryCachePolicy>>,
    /// [`Shard::set_leaf_sort`]: searchers list segments by this point field's max value,
    /// descending.
    leaf_sort: Option<u32>,
}

#[derive(Default)]
struct MergeState {
    /// Worker threads alive.
    running: usize,
    /// Background merges running now (a worker between jobs isn't counted).
    active: usize,
    /// Pool threads those merges hold: always `active - 1` while any runs (the first is the
    /// shard's own thread).
    extras: usize,
    /// Refused an own thread by the node budget: a worker starts when it wakes the shard.
    waiting: bool,
    /// Bytes the running merges (forced ones included) reserved from the node budget.
    reserved: usize,
    /// Merges running on their caller's thread (forced ones, and all with `merge_threads == 0`).
    inline: usize,
    /// Claimed merges waiting for a worker, in arrival order.
    queue: Vec<Job>,
    total: u64,
    current_docs: u64,
    current_bytes: u64,
    total_docs: u64,
    total_bytes: u64,
    total_time: Duration,
    failed: u64,
    last_failure: Option<String>,
    /// Merges written unordered because BP's forward index wouldn't fit its budget.
    bp_skipped: u64,
}

/// A claimed merge and what it needs ([`Shard::plan`]).
struct Job {
    group: Vec<Arc<SegEntry>>,
    /// Its inputs' size: pool threads take the smallest first.
    size: u64,
    /// Its memory reservation, BP's budget and spill streams ([`crate::merge::budget::fit_merge`]).
    plan: MergePlan,
}

/// Segments of merges that failed, by uid ([`Shard::note_failure`]): each its own count and
/// deadline, and the set of its last failure (the group's members). Which members of a set come
/// back once past their deadlines is a bisection, so the healthy ones merge without a bad one:
/// those failed fewer times than the set's most-failed first; with no difference, the lower half
/// (by uid). A bad segment keeps failing, alone or with fresh segments, and waits longer each
/// time; the others come back after 1 s.
#[derive(Default)]
struct Failures {
    by_segment: HashMap<u64, Failure>,
    next_set: u64,
}

#[derive(Clone, Copy)]
struct Failure {
    count: u32,
    /// When it failed, and the end of its wait.
    at: Instant,
    until: Instant,
    set: u64,
}

/// The longest a failed merge's segments wait before the next try (1 s doubling: 17 min).
const MAX_BACKOFF_STEP: u32 = 10;

/// [`Inner::locations_from`] before a realtime get asked for translog locations.
const NOT_TRACKED: i64 = i64::MAX;

struct Inner {
    cfg: ShardConfig,
    state: RwLock<State>,
    stripes: Box<[Mutex<Stripe>]>,
    free: Mutex<Vec<Arc<BufferSlot>>>,
    tracker: Mutex<Tracker>,
    next_seq: AtomicI64,
    max_seq: AtomicI64,
    refresh_lock: Mutex<()>,
    /// A memory-driven buffer conversion is running in the background ([`Shard::after_write`]).
    converting: AtomicBool,
    /// Elasticsearch's `InternalEngine.IndexThrottle`: while `throttled` (merges can't keep up,
    /// [`Shard::update_throttle`]), index and delete ops take `throttle` one at a time.
    /// `throttle_clock` is the state (since when, and for how long before); `throttled` mirrors
    /// it for the write path, which never takes the clock's lock.
    throttle: Mutex<()>,
    throttled: AtomicBool,
    throttle_clock: Mutex<ThrottleClock>,
    published: RwLock<Searcher>,
    dirty: AtomicBool,
    ram: AtomicUsize,
    uids: AtomicU64,
    generation: AtomicU64,
    merges: Mutex<MergeState>,
    merge_done: Condvar,
    /// The first sequence number Elasticsearch's version map would hold a translog location
    /// for ([`Shard::note_realtime_get`]); [`NOT_TRACKED`] until a realtime get asks.
    locations_from: AtomicI64,
    closed: AtomicBool,
    /// Set by [`Shard::stop_merges`] (under the merges lock): no merge starts, and running ones
    /// abort at their next write or BP check.
    merges_stopped: Arc<AtomicBool>,
    failures: Mutex<Failures>,
    refreshes: AtomicU64,
    refresh_calls: AtomicU64,
    refresh_nanos: AtomicU64,
    flushes: AtomicU64,
    flush_nanos: AtomicU64,
    /// Serializes flushes (each commit's live-docs generations build on the previous one's).
    flush_lock: Mutex<()>,
    /// Docs held: segments' `max_doc` plus buffered docs (Lucene's `pendingNumDocs`).
    pending_docs: AtomicU64,
    /// Version-map bytes of buffered docs' entries and of tombstones.
    vm_live_bytes: AtomicUsize,
    vm_tombstone_bytes: AtomicUsize,
    /// When tombstones were last pruned (ms since `epoch`).
    last_prune_ms: AtomicU64,
    /// `index.gc_deletes` in ms (dynamic: [`Shard::set_gc_deletes`]).
    gc_deletes_ms: AtomicU64,
    /// Segments written from now on use [`StoredOptions::best_compression`]
    /// ([`Shard::set_best_compression`]).
    best_compression: AtomicBool,
    /// The soft-deletes retention lease ([`Shard::retained_from`]).
    retention: Mutex<Retention>,
    epoch: Instant,
    forced: Mutex<Forced>,
    weak: Mutex<Weak<Inner>>,
}

/// The segments running force merges are to merge (Lucene's `segmentsToMerge`): those
/// present when a force merge started and whatever merges of them produce. Segments refreshed
/// later are not, so a force merge ends even under steady indexing.
#[derive(Default)]
struct Forced {
    active: usize,
    segs: HashMap<u64, Lineage>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lineage {
    /// Present when the force merge started (Lucene's `isOriginal`).
    Original,
    /// Present and already in a merge then: that merge's result counts as original too.
    OriginalMerging,
    /// Produced by a merge of tracked segments.
    Merged,
}

/// What a flush commits, captured in one critical section with no write in flight: every
/// segment with its live docs then, and the buffers being converted with how many of their
/// deletes were in. Writes after it (their deletes land in these segments' live docs before
/// the flush returns) are left out whole, so a commit never holds half of an update.
struct CommitView {
    segments: Vec<(Arc<SegEntry>, Option<Arc<LiveDocs>>, u64)>,
    buffers: HashMap<u64, usize>,
    converted: Vec<(Arc<SegEntry>, Option<Arc<LiveDocs>>, u64)>,
    checkpoint: i64,
    max_seq_no: i64,
    /// The searcher published at the view.
    published: Searcher,
}

/// One shard: the writer and its reader manager. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct Shard {
    /// Shared by the handles [`Shard::open`] gave out (not by the shard's own merge and flush
    /// threads): when the last of them drops, the shard's merges stop ([`Shard::stop_merges`]).
    /// Declared first, so it drops while `inner` is still alive.
    _handle: Option<Arc<Handle>>,
    inner: Arc<Inner>,
}

struct Handle(Weak<Inner>);

impl Drop for Inner {
    fn drop(&mut self) {
        // However the shard went, it no longer waits for the node budget.
        if let Some(s) = &self.cfg.merge_share {
            s.forget();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            Shard { inner, _handle: None }.stop_merges();
        }
    }
}

/// How long a document waits for a lock before it says so ([`Shard::state_for_doc`]).
const PATIENCE: Duration = Duration::from_millis(3);

fn lock_for_doc<T>(m: &Mutex<T>) -> parking_lot::MutexGuard<'_, T> {
    m.try_lock_for(PATIENCE).unwrap_or_else(|| {
        thread_time::takes_long();
        m.lock()
    })
}

/// The version-map stripe of an id and the id's term hash (the codec's Bloom hash, so segment
/// lookups don't hash again).
fn stripe_of(id: &[u8]) -> (usize, u64) {
    let h = search_codec::bloom::hash64(id);
    (((h >> 32) as usize) % STRIPES, h)
}

/// A new random segment id.
pub fn new_segment_id() -> [u8; 16] {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let s = foldhash::fast::RandomState::default();
    let a = s.hash_one((t, c, std::process::id()));
    let b = s.hash_one((c, t ^ 0x9e37_79b9, a));
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&a.to_le_bytes());
    id[8..].copy_from_slice(&b.to_le_bytes());
    id
}

/// Hex of a segment id (file names).
pub fn hex_id(id: &[u8; 16]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

impl Shard {
    /// Opens a shard over existing segments (empty for a new shard).
    pub fn open(cfg: ShardConfig, schema: Schema, segments: Vec<SegmentHandle>) -> Result<Shard> {
        Shard::open_published(cfg, schema, segments, None)
    }

    /// Opens on a commit whose searcher showed only part of it (`published`, from the
    /// commit's [`FlushOutcome::published`]): searches see what they saw when it was taken, and
    /// the next refresh publishes the rest ([`Shard::has_pending_changes`] says so meanwhile).
    /// Realtime reads see everything.
    pub fn open_published(cfg: ShardConfig, schema: Schema, segments: Vec<SegmentHandle>, published: Option<PublishedView>) -> Result<Shard> {
        let schema = Arc::new(schema);
        let mut entries = Vec::with_capacity(segments.len());
        let mut max_seq = -1i64;
        let mut uid = 1u64;
        for h in segments {
            let fetching = h.gate.is_some();
            let gate = match h.gate {
                Some(g) => gate::Gate::open(&h.data, g)?,
                None => None,
            };
            let reader = SegmentReader::open(h.data)?;
            if let Some(l) = &h.live
                && l.max_doc() != reader.max_doc()
            {
                return Err(Error::illegal_state("live docs do not match the segment"));
            }
            if let Some(p) = reader.points(SEQ_NO_FIELD) {
                let m = p.max_packed_value();
                if m.len() == 8 {
                    max_seq = max_seq.max(search_codec::points::encode::i64_from(m));
                }
            }
            entries.push(Arc::new(SegEntry::with_gate(uid, reader, h.live, h.path, false, gate, fetching)));
            entries.last().unwrap().reported.store(true, Ordering::Relaxed);
            uid += 1;
        }
        let checkpoint = cfg.local_checkpoint.unwrap_or(max_seq);
        let cfg_gc_ms = cfg.gc_deletes.as_millis() as u64;
        let docs: u64 = entries.iter().map(|e| e.max_doc as u64).sum();
        if docs > cfg.max_docs {
            return Err(Error::illegal_state(format!(
                "Too many documents: an index cannot exceed {} but readers have total maxDoc={docs}",
                cfg.max_docs
            )));
        }
        let mut stripes = Vec::with_capacity(STRIPES);
        stripes.resize_with(STRIPES, || Mutex::new(Stripe::default()));
        let state = State {
            schema: schema.clone(),
            segments: entries,
            buffers: Mutex::new(Vec::new()),
            frozen: Vec::new(),
            query_cache: cfg.query_cache.then(|| Arc::new(crate::search::cache::QueryCachePolicy::default())),
            leaf_sort: None,
        };
        let searcher = match &published {
            None => Self::make_searcher(&state, 0),
            Some(v) => Self::view_searcher(&state, v)?,
        };
        let inner = Arc::new(Inner {
            cfg,
            state: RwLock::new(state),
            stripes: stripes.into_boxed_slice(),
            free: Mutex::new(Vec::new()),
            tracker: Mutex::new(Tracker::new(checkpoint)),
            next_seq: AtomicI64::new(max_seq.max(checkpoint) + 1),
            max_seq: AtomicI64::new(max_seq.max(checkpoint)),
            refresh_lock: Mutex::new(()),
            published: RwLock::new(searcher),
            dirty: AtomicBool::new(published.is_some()),
            ram: AtomicUsize::new(0),
            uids: AtomicU64::new(uid),
            generation: AtomicU64::new(1),
            merges: Mutex::new(MergeState::default()),
            merge_done: Condvar::new(),
            closed: AtomicBool::new(false),
            merges_stopped: Arc::new(AtomicBool::new(false)),
            failures: Mutex::new(Failures::default()),
            locations_from: AtomicI64::new(NOT_TRACKED),
            refreshes: AtomicU64::new(0),
            refresh_calls: AtomicU64::new(0),
            refresh_nanos: AtomicU64::new(0),
            flushes: AtomicU64::new(0),
            flush_nanos: AtomicU64::new(0),
            flush_lock: Mutex::new(()),
            pending_docs: AtomicU64::new(docs),
            vm_live_bytes: AtomicUsize::new(0),
            vm_tombstone_bytes: AtomicUsize::new(0),
            last_prune_ms: AtomicU64::new(0),
            gc_deletes_ms: AtomicU64::new(cfg_gc_ms),
            best_compression: AtomicBool::new(false),
            retention: Mutex::new(Retention { from: checkpoint + 1, next: checkpoint, next_at: Instant::now() }),
            epoch: Instant::now(),
            forced: Mutex::new(Forced::default()),
            weak: Mutex::new(Weak::new()),
            converting: AtomicBool::new(false),
            throttle: Mutex::new(()),
            throttled: AtomicBool::new(false),
            throttle_clock: Mutex::new(ThrottleClock::default()),
        });
        *inner.weak.lock() = Arc::downgrade(&inner);
        let handle = Some(Arc::new(Handle(Arc::downgrade(&inner))));
        Ok(Shard { inner, _handle: handle })
    }

    /// A new empty in-memory shard.
    pub fn in_memory(schema: Schema) -> Shard {
        Shard::open(ShardConfig { merge_threads: 0, ..Default::default() }, schema, Vec::new()).expect("empty shard")
    }

    pub fn config(&self) -> &ShardConfig {
        &self.inner.cfg
    }

    /// Orders the segments of every searcher from now on by the maximum value of the
    /// one-dimensional point field `field`, descending (segments without it last), so that
    /// searches over time-based data visit the newest segments first (Elasticsearch sorts the
    /// leaves of an index whose mapping has a `@timestamp` date field when the shard opens).
    /// `None` restores segment order. Publishes a new searcher.
    pub fn set_leaf_sort(&self, field: Option<u32>) {
        let inner = &self.inner;
        let mut st = inner.state.write();
        if st.leaf_sort == field {
            return;
        }
        st.leaf_sort = field;
        let g = inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
        // The same segments and live docs, only reordered: what isn't refreshed stays hidden.
        let pos: HashMap<u64, usize> = st.segments.iter().enumerate().map(|(i, e)| (e.uid, i)).collect();
        let mut published = inner.published.write();
        let mut segs: Vec<(Arc<SegmentCore>, Option<Arc<LiveDocs>>)> =
            published.segments().iter().map(|c| (c.core.clone(), c.live.clone())).collect();
        segs.sort_by_key(|(c, _)| pos.get(&c.uid).copied().unwrap_or(usize::MAX));
        *published = Self::searcher_over(&st, segs, g);
    }

    /// The field [`Shard::set_leaf_sort`] last set.
    pub fn leaf_sort(&self) -> Option<u32> {
        self.inner.state.read().leaf_sort
    }

    fn make_searcher(st: &State, generation: u64) -> Searcher {
        let segs: Vec<(Arc<SegmentCore>, Option<Arc<LiveDocs>>)> = st
            .segments
            .iter()
            .map(|e| (e.core.read().clone(), e.live.lock().live.clone()))
            .collect();
        Self::searcher_over(st, segs, generation)
    }

    /// The searcher a [`PublishedView`] describes over the segments a shard opened with.
    fn view_searcher(st: &State, v: &PublishedView) -> Result<Searcher> {
        let n = st.segments.len() as u32;
        let mismatch = || Error::illegal_state("the published view does not match the commit's segments");
        if v.hidden.iter().chain(v.deleted.iter().map(|(p, _)| p)).chain(v.merged.iter().map(|(p, _)| p)).any(|&p| p >= n) {
            return Err(mismatch());
        }
        let hidden: HashSet<u32> = v.hidden.iter().copied().collect();
        let deleted: HashMap<u32, &[u32]> = v.deleted.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        let merged: HashMap<u32, &[u32]> = v.merged.iter().map(|(p, d)| (*p, d.as_slice())).collect();
        if merged.keys().any(|p| hidden.contains(p) || deleted.contains_key(p)) {
            return Err(mismatch());
        }
        let mut segs = Vec::with_capacity(st.segments.len());
        for (pos, e) in st.segments.iter().enumerate() {
            let pos = pos as u32;
            if hidden.contains(&pos) {
                continue;
            }
            if let Some(unshown) = merged.get(&pos) {
                if unshown.iter().any(|&d| d >= e.max_doc) {
                    return Err(mismatch());
                }
                let live = (!unshown.is_empty()).then(|| {
                    let mut l = LiveDocs::all_live(e.max_doc);
                    for &d in *unshown {
                        l.delete(d);
                    }
                    Arc::new(l)
                });
                segs.push((e.core.read().clone(), live));
                continue;
            }
            let live = e.live.lock().live.clone();
            let live = match deleted.get(&pos) {
                None => live,
                Some(since) => {
                    let Some(l) = live else { return Err(mismatch()) };
                    if since.iter().any(|&d| l.is_live(d)) {
                        return Err(mismatch());
                    }
                    Some(Arc::new(undeleted(&l, since)))
                }
            };
            segs.push((e.core.read().clone(), live));
        }
        Ok(Self::searcher_over(st, segs, 0))
    }

    fn searcher_over(st: &State, mut segs: Vec<(Arc<SegmentCore>, Option<Arc<LiveDocs>>)>, generation: u64) -> Searcher {
        if let Some(field) = st.leaf_sort {
            // Elasticsearch's `DataStream.TIMESERIES_LEAF_READERS_SORTER`: newest data first,
            // segments without the field last, ties in segment order (a stable sort).
            segs.sort_by_cached_key(|(core, _)| std::cmp::Reverse(core.reader.points(field).map(|p| p.max_packed_value().to_vec())));
        }
        let s = Searcher::new(segs, st.schema.clone(), generation);
        if st.query_cache.is_some() { s.with_query_cache(st.query_cache.clone()) } else { s }
    }

    /// The schema in use.
    pub fn schema(&self) -> Arc<Schema> {
        self.inner.state.read().schema.clone()
    }

    /// Replaces the schema (new fields from mapping updates). Existing field numbers must keep
    /// their indexing options.
    pub fn update_schema(&self, schema: Schema) -> Result<()> {
        let mut st = self.inner.state.write();
        for f in st.schema.fields() {
            if let Some(n) = schema.field(f.number)
                && (n.index != f.index || n.doc_values != f.doc_values || n.points != f.points || n.vectors != f.vectors)
            {
                return Err(Error::illegal(format!("cannot change how field [{}] is indexed", f.name)));
            }
        }
        st.schema = Arc::new(schema);
        let s = st.schema.clone();
        let mut p = self.inner.published.write();
        *p = p.with_schema(s);
        Ok(())
    }

    /// The last published point-in-time searcher.
    pub fn searcher(&self) -> Searcher {
        self.inner.published.read().clone()
    }

    fn check_open(&self) -> Result<()> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        Ok(())
    }

    /// The current state of `id`. With `gc_cutoff`, a tombstone from before it no longer
    /// counts (Elasticsearch ignores deletes older than `index.gc_deletes` when a primary
    /// checks versions, pruned or not); replayed operations see every tombstone.
    fn resolve(st: &State, stripe: &Stripe, id: &[u8], hash: u64, gc_cutoff: Option<Instant>) -> Current {
        if let Some(v) = stripe.map.get(id) {
            return Current::Live {
                seq_no: v.seq_no,
                term: v.term,
                version: v.version,
                loc: Loc::Buffer(v.slot.clone(), v.doc),
            };
        }
        if let Some(t) = stripe.tombstones.get(id) {
            if gc_cutoff.is_some_and(|c| t.at < c) {
                return Current::NotFound;
            }
            return Current::Deleted { seq_no: t.seq_no, version: t.version };
        }
        for e in st.segments.iter().rev() {
            if let Some((d, seq, ver, term)) = e.lookup(id, hash) {
                return Current::Live { seq_no: seq, term, version: ver, loc: Loc::Segment(e.clone(), d) };
            }
        }
        Current::NotFound
    }

    fn delete_loc(loc: &Loc) {
        match loc {
            Loc::Buffer(slot, root) => {
                let start = {
                    let b = slot.buf.read();
                    if b.has_nested {
                        b.roots.prev_set_bit(root.saturating_sub(1)).filter(|_| *root > 0).map_or(0, |p| p + 1)
                    } else {
                        *root
                    }
                };
                let mut d = slot.deletes.lock();
                d.extend(start..=*root);
            }
            Loc::Segment(e, root) => {
                e.delete(e.block(*root));
            }
        }
    }

    fn checkout(&self, st: &State) -> Arc<BufferSlot> {
        if let Some(s) = self.inner.free.lock().pop() {
            return s;
        }
        let uid = self.inner.uids.fetch_add(1, Ordering::Relaxed);
        let mut buf = Buffer::new(uid, st.schema.clone());
        buf.max_doc_analysis_bytes = self.inner.cfg.max_doc_analysis_bytes;
        buf.analysis = self.inner.cfg.analysis_budget.clone();
        let slot = Arc::new(BufferSlot {
            uid,
            buf: RwLock::new(buf),
            deletes: Mutex::new(Vec::new()),
        });
        st.buffers.lock().push(slot.clone());
        slot
    }

    /// Adds a block whose docs were reserved ([`Shard::reserve_docs`]) and releases what the
    /// block did not use (docs of a failed block that were started stay, deleted, until a
    /// merge drops them).
    fn add_to_buffer(&self, st: &State, doc: &crate::doc::IndexableDoc, meta: DocMeta) -> Result<(Arc<BufferSlot>, u32)> {
        let slot = self.checkout(st);
        let r = {
            let mut b = slot.buf.write();
            if !Arc::ptr_eq(&b.schema, &st.schema) {
                b.set_schema(st.schema.clone());
            }
            let before = b.ram_bytes();
            let docs_before = b.max_doc();
            let r = b.add_block(doc, meta);
            let after = b.ram_bytes();
            if after >= before {
                self.inner.ram.fetch_add(after - before, Ordering::Relaxed);
            } else {
                self.inner.ram.fetch_sub(before - after, Ordering::Relaxed);
            }
            let unused = (doc.doc_count() as u64).saturating_sub((b.max_doc() - docs_before) as u64);
            if unused > 0 {
                self.inner.pending_docs.fetch_sub(unused, Ordering::AcqRel);
            }
            r
        };
        self.inner.free.lock().push(slot.clone());
        r.map(|d| (slot, d))
    }

    /// Reserves room for `n` more docs, or fails as Elasticsearch's `tryAcquireInFlightDocs`
    /// (before a sequence number is given, so the failure uses none).
    fn reserve_docs(&self, n: u64) -> Result<()> {
        let max = self.inner.cfg.max_docs;
        let total = self.inner.pending_docs.fetch_add(n, Ordering::AcqRel) + n;
        if total > max {
            self.inner.pending_docs.fetch_sub(n, Ordering::AcqRel);
            return Err(too_many_docs(max));
        }
        Ok(())
    }

    /// Records a version-map entry for a buffered doc, replacing whatever the id had.
    fn put_live(&self, stripe: &mut Stripe, id: &Bytes, v: VersionValue) {
        if !stripe.tombstones.is_empty() && stripe.tombstones.remove(&id[..]).is_some() {
            self.inner.vm_tombstone_bytes.fetch_sub(entry_bytes::<Tombstone>(id.len()), Ordering::Relaxed);
        }
        match stripe.map.get_mut(&id[..]) {
            Some(old) => *old = v,
            None => {
                stripe.map.insert(Bytes::copy_from_slice(id), v);
                self.inner.vm_live_bytes.fetch_add(entry_bytes::<VersionValue>(id.len()), Ordering::Relaxed);
            }
        }
    }

    /// Records a delete tombstone, replacing whatever the id had.
    fn put_tombstone(&self, stripe: &mut Stripe, id: &Bytes, t: Tombstone) {
        if !stripe.map.is_empty() && stripe.map.remove(&id[..]).is_some() {
            self.inner.vm_live_bytes.fetch_sub(entry_bytes::<VersionValue>(id.len()), Ordering::Relaxed);
        }
        match stripe.tombstones.get_mut(&id[..]) {
            Some(old) => *old = t,
            None => {
                stripe.tombstones.insert(Bytes::copy_from_slice(id), t);
                self.inner.vm_tombstone_bytes.fetch_add(entry_bytes::<Tombstone>(id.len()), Ordering::Relaxed);
            }
        }
    }

    /// Drops tombstones older than `gc_deletes` whose op the local checkpoint covers
    /// (Elasticsearch's `pruneDeletedTombstones`), and with `converted` the entries of buffers
    /// that became segments. Locks one stripe at a time.
    fn prune_version_map(&self, converted: Option<&HashSet<u64>>) {
        let inner = &self.inner;
        let now = Instant::now();
        let gc = self.gc_deletes();
        let checkpoint = inner.tracker.lock().checkpoint();
        let (mut live, mut dead) = (0usize, 0usize);
        for s in inner.stripes.iter() {
            let mut s = s.lock();
            if let Some(c) = converted {
                s.map.retain(|id, v| {
                    let keep = !c.contains(&v.slot.uid);
                    if !keep {
                        live += entry_bytes::<VersionValue>(id.len());
                    }
                    keep
                });
            }
            s.tombstones.retain(|id, t| {
                let keep = now.duration_since(t.at) < gc || t.seq_no > checkpoint;
                if !keep {
                    dead += entry_bytes::<Tombstone>(id.len());
                }
                keep
            });
        }
        inner.vm_live_bytes.fetch_sub(live, Ordering::Relaxed);
        inner.vm_tombstone_bytes.fetch_sub(dead, Ordering::Relaxed);
        inner.last_prune_ms.store(now.duration_since(inner.epoch).as_millis() as u64, Ordering::Relaxed);
    }

    /// Prunes tombstones at most every quarter of `gc_deletes` (Elasticsearch's
    /// `maybePruneDeletes`, run after deletes) and never more often than every 100 ms (its
    /// clock's resolution is 200 ms): a delete-heavy shard that never refreshes keeps only
    /// `gc_deletes` worth of tombstones.
    fn maybe_prune_deletes(&self) {
        let inner = &self.inner;
        let every = (self.gc_deletes() / 4).max(Duration::from_millis(100)).as_millis() as u64;
        let now = inner.epoch.elapsed().as_millis() as u64;
        let last = inner.last_prune_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) > every
            && inner.last_prune_ms.compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed).is_ok()
        {
            self.prune_version_map(None);
        }
    }

    fn mark_processed(&self, seq: i64) {
        self.inner.tracker.lock().mark(seq);
        self.inner.max_seq.fetch_max(seq, Ordering::AcqRel);
    }

    /// The writer state, for one document: another document that takes long may hold it, when a refresh waits behind that one. Who
    /// has to wait says so ([`thread_time::takes_long`]), as it may stand on a thread that others need.
    fn state_for_doc(&self) -> parking_lot::RwLockReadGuard<'_, State> {
        self.inner.state.try_read_for(PATIENCE).unwrap_or_else(|| {
            thread_time::takes_long();
            self.inner.state.read()
        })
    }

    /// The stripe of a document's id, likewise.
    fn stripe_for_doc(&self, si: usize) -> parking_lot::MutexGuard<'_, Stripe> {
        lock_for_doc(&self.inner.stripes[si])
    }

    /// Indexes (creates or replaces) a document.
    pub fn index(&self, op: IndexOp) -> Result<OpResult> {
        self.check_open()?;
        let _throttle = self.throttle(&op.origin);
        let id = op.doc.id.clone();
        if id.is_empty() {
            return Err(Error::illegal("if _id is specified it must not be empty"));
        }
        let (si, hash) = stripe_of(&id);
        let docs = op.doc.doc_count() as u64;
        let result = {
            let st = self.state_for_doc();
            crate::buffer::precheck(&st.schema, &op.doc)?;
            let mut stripe = self.stripe_for_doc(si);
            let skip_lookup = op.auto_generated_id && matches!(op.origin, Origin::Primary);
            let cutoff = matches!(op.origin, Origin::Primary).then(|| self.gc_cutoff()).flatten();
            let cur = if skip_lookup { Current::NotFound } else { Self::resolve(&st, &stripe, &id, hash, cutoff) };
            let (cur_seq, cur_version, deleted) = match &cur {
                Current::NotFound => (ops::UNASSIGNED_SEQ_NO, NOT_FOUND, true),
                Current::Deleted { seq_no, version } => (*seq_no, *version, true),
                Current::Live { seq_no, version, .. } => (*seq_no, *version, false),
            };
            let (seq_no, term, version) = match op.origin {
                Origin::Primary => {
                    if op.if_seq_no.is_some() || op.if_primary_term.is_some() {
                        let s = op.if_seq_no.unwrap_or(ops::UNASSIGNED_SEQ_NO);
                        let t = op.if_primary_term.unwrap_or(0);
                        match &cur {
                            Current::Live { seq_no, term, .. } if *seq_no == s && *term == t => {}
                            Current::Live { seq_no, term, .. } => {
                                return Ok(OpResult::Conflict(VersionConflict {
                                    id,
                                    kind: ConflictKind::SeqNo { if_seq_no: s, if_primary_term: t, current: Some((*seq_no, *term)) },
                                }));
                            }
                            _ => {
                                return Ok(OpResult::Conflict(VersionConflict {
                                    id,
                                    kind: ConflictKind::SeqNo { if_seq_no: s, if_primary_term: t, current: None },
                                }));
                            }
                        }
                    }
                    if op.op_type == OpType::Create && !deleted {
                        return Ok(OpResult::Conflict(VersionConflict {
                            id,
                            kind: ConflictKind::Exists { current: cur_version },
                        }));
                    }
                    let expected = op.version.unwrap_or(MATCH_ANY);
                    if ops::is_conflict(op.version_type, cur_version, expected, deleted) {
                        return Ok(OpResult::Conflict(VersionConflict {
                            id,
                            kind: ConflictKind::Version { version_type: op.version_type, current: cur_version, expected, deleted },
                        }));
                    }
                    let version = ops::update_version(op.version_type, cur_version, expected);
                    // Too many docs fails before a seq no is given, as in Elasticsearch.
                    self.reserve_docs(docs)?;
                    let seq = self.inner.next_seq.fetch_add(1, Ordering::AcqRel);
                    (seq, self.inner.cfg.primary_term, version)
                }
                Origin::Replay { seq_no, primary_term, version } => {
                    self.inner.next_seq.fetch_max(seq_no + 1, Ordering::AcqRel);
                    if cur_seq >= seq_no {
                        drop(stripe);
                        drop(st);
                        self.mark_processed(seq_no);
                        return Ok(OpResult::Stale { seq_no });
                    }
                    (seq_no, primary_term, version)
                }
            };
            let reserved = match op.origin {
                Origin::Primary => Ok(()),
                Origin::Replay { .. } => self.reserve_docs(docs),
            };
            let meta = DocMeta { seq_no, version, primary_term: term };
            match reserved.and_then(|()| self.add_to_buffer(&st, &op.doc, meta)) {
                Ok((slot, d)) => {
                    let created = !matches!(cur, Current::Live { .. });
                    if let Current::Live { loc, .. } = &cur {
                        Self::delete_loc(loc);
                    }
                    self.put_live(&mut stripe, &id, VersionValue { seq_no, term, version, slot, doc: d });
                    Ok(OpResult::Indexed { seq_no, primary_term: term, version, created })
                }
                Err(e) => Err((seq_no, term, e)),
            }
        };
        self.inner.dirty.store(true, Ordering::Release);
        match result {
            Ok(r) => {
                if let OpResult::Indexed { seq_no, .. } = r {
                    self.mark_processed(seq_no);
                }
                // The op is applied whatever happens here: a conversion that fails leaves its
                // buffers in place and fails the next refresh or flush instead.
                let _ = self.after_write();
                Ok(r)
            }
            Err((seq_no, primary_term, e)) => {
                // The seq no was used: processed here, and the caller logs a no-op for it.
                self.mark_processed(seq_no);
                Err(Error::Rejected { seq_no, primary_term, source: Box::new(e) })
            }
        }
    }

    /// Deletes a document by id.
    pub fn delete(&self, op: DeleteOp) -> Result<OpResult> {
        self.check_open()?;
        let _throttle = self.throttle(&op.origin);
        let id = op.id.clone();
        let (si, hash) = stripe_of(&id);
        let r = {
            let st = self.state_for_doc();
            let mut stripe = self.stripe_for_doc(si);
            let cutoff = matches!(op.origin, Origin::Primary).then(|| self.gc_cutoff()).flatten();
            let cur = Self::resolve(&st, &stripe, &id, hash, cutoff);
            let (cur_seq, cur_version, deleted) = match &cur {
                Current::NotFound => (ops::UNASSIGNED_SEQ_NO, NOT_FOUND, true),
                Current::Deleted { seq_no, version } => (*seq_no, *version, true),
                Current::Live { seq_no, version, .. } => (*seq_no, *version, false),
            };
            let (seq_no, term, version) = match op.origin {
                Origin::Primary => {
                    if op.if_seq_no.is_some() || op.if_primary_term.is_some() {
                        let s = op.if_seq_no.unwrap_or(ops::UNASSIGNED_SEQ_NO);
                        let t = op.if_primary_term.unwrap_or(0);
                        match &cur {
                            Current::Live { seq_no, term, .. } if *seq_no == s && *term == t => {}
                            Current::Live { seq_no, term, .. } => {
                                return Ok(OpResult::Conflict(VersionConflict {
                                    id,
                                    kind: ConflictKind::SeqNo { if_seq_no: s, if_primary_term: t, current: Some((*seq_no, *term)) },
                                }));
                            }
                            _ => {
                                return Ok(OpResult::Conflict(VersionConflict {
                                    id,
                                    kind: ConflictKind::SeqNo { if_seq_no: s, if_primary_term: t, current: None },
                                }));
                            }
                        }
                    }
                    let expected = op.version.unwrap_or(MATCH_ANY);
                    if ops::is_conflict(op.version_type, cur_version, expected, deleted) {
                        return Ok(OpResult::Conflict(VersionConflict {
                            id,
                            kind: ConflictKind::Version { version_type: op.version_type, current: cur_version, expected, deleted },
                        }));
                    }
                    let version = ops::update_version(op.version_type, cur_version, expected);
                    // Elasticsearch reserves a doc for the delete's tombstone; ours is no doc,
                    // but a full shard rejects deletes alike.
                    if self.inner.pending_docs.load(Ordering::Acquire) + 1 > self.inner.cfg.max_docs {
                        return Err(too_many_docs(self.inner.cfg.max_docs));
                    }
                    (self.inner.next_seq.fetch_add(1, Ordering::AcqRel), self.inner.cfg.primary_term, version)
                }
                Origin::Replay { seq_no, primary_term, version } => {
                    self.inner.next_seq.fetch_max(seq_no + 1, Ordering::AcqRel);
                    if cur_seq >= seq_no {
                        drop(stripe);
                        drop(st);
                        self.mark_processed(seq_no);
                        return Ok(OpResult::Stale { seq_no });
                    }
                    (seq_no, primary_term, version)
                }
            };
            let found = matches!(cur, Current::Live { .. });
            if let Current::Live { loc, .. } = &cur {
                Self::delete_loc(loc);
            }
            self.put_tombstone(&mut stripe, &id, Tombstone { seq_no, version, at: Instant::now() });
            OpResult::Deleted { seq_no, primary_term: term, version, found }
        };
        if let OpResult::Deleted { seq_no, .. } = r {
            self.mark_processed(seq_no);
        }
        self.inner.dirty.store(true, Ordering::Release);
        self.maybe_prune_deletes();
        Ok(r)
    }

    /// Marks a sequence number processed without an operation (a no-op from the WAL).
    pub fn mark_seq_no_processed(&self, seq_no: i64) {
        self.inner.next_seq.fetch_max(seq_no + 1, Ordering::AcqRel);
        self.mark_processed(seq_no);
    }

    /// `index.gc_deletes`: how long a delete is remembered for version checks (negative values
    /// of the setting mean 0).
    pub fn set_gc_deletes(&self, gc: Duration) {
        self.inner.gc_deletes_ms.store(gc.as_millis() as u64, Ordering::Relaxed);
    }

    /// `index.codec: best_compression`: segments written from now on store their fields in
    /// [`StoredOptions::best_compression`]'s larger, slower chunks (written from the buffer:
    /// [`StoredOptions::best_compression_buffer`]'s faster level); existing segments change
    /// when merged.
    pub fn set_best_compression(&self, on: bool) {
        self.inner.best_compression.store(on, Ordering::Relaxed);
    }

    fn gc_deletes(&self) -> Duration {
        Duration::from_millis(self.inner.gc_deletes_ms.load(Ordering::Relaxed))
    }

    /// Tombstones from before this no longer count for a primary's version checks.
    fn gc_cutoff(&self) -> Option<Instant> {
        Instant::now().checked_sub(self.gc_deletes())
    }

    /// Marks every sequence number up to the max seq no processed (Elasticsearch's
    /// `fillSeqNoGaps` when a primary is promoted or recovered): numbers handed to writes that
    /// never reached the log become no-ops, so the local checkpoint catches up. Returns how
    /// many gaps were filled.
    pub fn fill_seq_no_gaps(&self) -> u64 {
        let max = self.inner.max_seq.load(Ordering::Acquire);
        let mut t = self.inner.tracker.lock();
        let mut filled = 0;
        while t.checkpoint() < max {
            let next = t.checkpoint() + 1;
            t.mark(next);
            filled += 1;
        }
        filled
    }

    /// Delete tombstones of the version map with seq no at most `up_to`: `(id, seq_no, version,
    /// age)`. A commit point keeps them so that a reopened shard still knows recent deletes
    /// (external versions, `op_type=create` after a delete) for the rest of `index.gc_deletes`.
    pub fn tombstones(&self, up_to: i64) -> Vec<(Bytes, i64, i64, Duration)> {
        let now = Instant::now();
        let gc = self.gc_deletes();
        let mut out = Vec::new();
        for s in self.inner.stripes.iter() {
            let s = s.lock();
            for (id, t) in &s.tombstones {
                let age = now.saturating_duration_since(t.at);
                if t.seq_no <= up_to && age < gc {
                    out.push((id.clone(), t.seq_no, t.version, age));
                }
            }
        }
        out
    }

    /// Restores tombstones of a commit point ([`Shard::tombstones`]) when the shard opens: each
    /// lives for what remained of its `gc_deletes`. An id the shard already knows from a later
    /// operation (a buffered doc, a newer tombstone) keeps that.
    pub fn seed_tombstones(&self, tombstones: impl IntoIterator<Item = (Bytes, i64, i64, Duration)>) {
        let now = Instant::now();
        let gc = self.gc_deletes();
        for (id, seq_no, version, age) in tombstones {
            if age >= gc {
                continue;
            }
            let (si, _) = stripe_of(&id);
            let mut stripe = self.inner.stripes[si].lock();
            if stripe.map.contains_key(&id[..]) || stripe.tombstones.get(&id[..]).is_some_and(|t| t.seq_no >= seq_no) {
                continue;
            }
            let at = now.checked_sub(age).unwrap_or(now);
            self.put_tombstone(&mut stripe, &id, Tombstone { seq_no, version, at });
        }
    }

    /// Reads a document by id: realtime (latest written state, buffers included) or from
    /// the last published searcher.
    pub fn get(&self, id: &[u8], realtime: bool) -> Result<Option<StoredDoc>> {
        self.get_with_vectors(id, realtime, &[])
    }

    /// [`get`](Self::get), also reading the doc's vectors of the fields `vectors` (from the
    /// same version of the doc).
    pub fn get_with_vectors(&self, id: &[u8], realtime: bool, vectors: &[u32]) -> Result<Option<StoredDoc>> {
        if !realtime {
            return get_from_searcher_with_vectors(&self.searcher(), id, vectors);
        }
        let (si, hash) = stripe_of(id);
        let st = self.state_for_doc();
        let stripe = self.stripe_for_doc(si);
        match Self::resolve(&st, &stripe, id, hash, None) {
            Current::NotFound | Current::Deleted { .. } => Ok(None),
            Current::Live { seq_no, term, version, loc } => {
                drop(stripe);
                // A segment still downloading may block on its documents: not under the lock.
                drop(st);
                let (fields, vectors) = match loc {
                    Loc::Buffer(slot, d) => {
                        let mut bytes = Vec::new();
                        let buf = slot.buf.try_read_for(PATIENCE).unwrap_or_else(|| {
                            thread_time::takes_long();
                            slot.buf.read()
                        });
                        buf.stored(d, &mut bytes);
                        let mut v: Vec<(u32, OwnedStoredValue)> = Vec::new();
                        decode_doc(&bytes, &mut v)?;
                        (v, vectors.iter().filter_map(|&f| buf.vector(f, d).map(|b| (f, b.to_vec()))).collect())
                    }
                    Loc::Segment(e, d) => {
                        let core = e.core.read().clone();
                        core.ensure_stored()?;
                        (core.reader.stored().document(d)?, segment_vectors(&core.reader, d, vectors))
                    }
                };
                Ok(Some(StoredDoc { seq_no, primary_term: term, version, fields, vectors }))
            }
        }
    }

    /// The seq no / term / version of the current doc of `id` (realtime), without reading it.
    pub fn version_of(&self, id: &[u8]) -> Option<(i64, i64, i64)> {
        let (si, hash) = stripe_of(id);
        let st = self.state_for_doc();
        let stripe = self.stripe_for_doc(si);
        match Self::resolve(&st, &stripe, id, hash, None) {
            Current::Live { seq_no, term, version, .. } => Some((seq_no, term, version)),
            _ => None,
        }
    }

    /// Indexing memory a conversion frees: the buffers and their docs' version-map entries
    /// (Elasticsearch's `getIndexBufferRAMBytesUsed`; tombstones outlive conversions).
    fn indexing_bytes(&self) -> usize {
        self.inner.ram.load(Ordering::Relaxed) + self.inner.vm_live_bytes.load(Ordering::Relaxed)
    }

    /// The throttle an index or delete op takes: one op at a time while merges can't keep up,
    /// none otherwise. No `Origin::Replay` op is throttled: WAL recovery (Elasticsearch exempts
    /// recovery too, `InternalEngine.index`'s `doThrottle`), but also index copies (clone,
    /// shrink, split, restore: `search_es::write`) and replicated ops, which Elasticsearch would
    /// throttle. That's harmless: a copy is bounded by its source, and a replicated op follows a
    /// primary that is throttled itself.
    fn throttle(&self, origin: &Origin) -> Option<parking_lot::MutexGuard<'_, ()>> {
        if matches!(origin, Origin::Replay { .. }) || !self.inner.throttled.load(Ordering::Acquire) {
            return None;
        }
        Some(lock_for_doc(&self.inner.throttle))
    }

    /// Whether indexing is throttled now (Elasticsearch's `is_throttled`).
    pub fn is_throttled(&self) -> bool {
        self.inner.throttled.load(Ordering::Acquire)
    }

    /// Whether indexing is throttled now, and how long it has been in all: Elasticsearch's
    /// `indexing.is_throttled` and `throttle_time_in_millis`, read together. The time is the
    /// wall-clock time the throttle was on, the period running now included, whether or not a
    /// write waited in it (on Elasticsearch 9.5.5 it grows on a throttled shard nobody writes
    /// to, and stays when the throttle ends). It starts over with the shard.
    pub fn indexing_throttle(&self) -> (bool, Duration) {
        let c = self.inner.throttle_clock.lock();
        let running = c.since.map_or(0, |t| t.elapsed().as_millis() as u64);
        (c.since.is_some(), Duration::from_millis(c.millis + running))
    }

    /// Elasticsearch's `InternalEngine.EngineThreadPoolMergeScheduler`: with more merges in
    /// flight (queued or running) than `index.merge.scheduler.max_merge_count`
    /// (`max_thread_count + 5`), indexing drops to one op at a time ([`Shard::throttle`]) until
    /// no more than that are left (9.5.5 logs "stop throttling indexing" with exactly
    /// `max_merge_count` in flight), so a shard written faster than it merges stops piling up
    /// segments. Called under the merges lock wherever their count changes. Inline merges
    /// (`merge_threads == 0`) run on the writers themselves and need none.
    fn update_throttle(&self, m: &MergeState) {
        let threads = self.inner.cfg.merge_threads;
        if threads == 0 {
            return;
        }
        let max = threads + MAX_MERGE_COUNT_EXTRA;
        let in_flight = m.queue.len() + m.active;
        let mut clock = self.inner.throttle_clock.lock();
        if in_flight > max {
            if clock.since.is_none() {
                clock.since = Some(Instant::now());
                self.inner.throttled.store(true, Ordering::Release);
                tracing::debug!(in_flight, max, "now throttling indexing");
            }
        } else if let Some(since) = clock.since.take() {
            // Whole milliseconds a period, as Elasticsearch's counter adds them.
            clock.millis += since.elapsed().as_millis() as u64;
            self.inner.throttled.store(false, Ordering::Release);
            tracing::debug!(in_flight, max, "stop throttling indexing");
        }
    }

    fn after_write(&self) -> Result<()> {
        if self.indexing_bytes() > self.inner.cfg.max_buffer_bytes {
            // Convert the largest buffer; if another conversion is running, writers continue
            // unless memory is far over budget (then they wait for it: stall control).
            let far = self.indexing_bytes() > self.inner.cfg.max_buffer_bytes.saturating_mul(2);
            if far {
                thread_time::takes_long();
                self.convert(false, false)?;
            } else if self.inner.cfg.merge_threads > 0 {
                // With background threads, a thread of its own writes it: the write that crossed
                // the budget (and the bulk request waiting on it) doesn't pay a whole segment
                // write (a 64 MiB buffer took ~300 ms, the p99 of one-client bulks).
                if !self.inner.converting.swap(true, Ordering::AcqRel) {
                    let weak = self.inner.weak.lock().clone();
                    let spawned = std::thread::Builder::new().name("search-flush".into()).spawn(move || {
                        crate::cpu::background_priority();
                        if let Some(inner) = weak.upgrade() {
                            let shard = Shard { inner, _handle: None };
                            let _ = shard.convert(false, false);
                            shard.inner.converting.store(false, Ordering::Release);
                        }
                    });
                    if spawned.is_err() {
                        self.inner.converting.store(false, Ordering::Release);
                    }
                }
            } else if let Some(g) = self.inner.refresh_lock.try_lock() {
                self.convert_locked(g, false, false, None)?;
            }
        }
        Ok(())
    }

    /// Makes every write so far searchable: buffers become segments and a new searcher is
    /// published. Returns whether anything changed.
    pub fn refresh(&self) -> Result<bool> {
        self.check_open()?;
        let t = Instant::now();
        let r = self.convert(true, true);
        self.inner.refresh_calls.fetch_add(1, Ordering::Relaxed);
        self.inner.refresh_nanos.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        r
    }

    /// Converts buffers to segments without publishing them (Elasticsearch's internal
    /// refresh, e.g. to free indexing memory).
    pub fn write_buffers(&self) -> Result<()> {
        self.convert(true, false).map(|_| ())
    }

    /// The searcher a realtime get of `id` reads through: Elasticsearch's internal reader,
    /// which holds every segment written so far, published or not, and which the get refreshes
    /// (converting the buffers, unpublished) when `id`'s latest version is still buffered.
    /// Term vectors take their statistics from it.
    pub fn realtime_searcher(&self, id: &[u8]) -> Result<Searcher> {
        self.check_open()?;
        let buffered = {
            let (si, hash) = stripe_of(id);
            let st = self.state_for_doc();
            let stripe = self.stripe_for_doc(si);
            matches!(Self::resolve(&st, &stripe, id, hash, None), Current::Live { loc: Loc::Buffer(..), .. })
        };
        if buffered {
            thread_time::takes_long();
            self.write_buffers()?;
        }
        let st = self.state_for_doc();
        Ok(Self::make_searcher(&st, 0))
    }

    /// The internal refresh a realtime get of `id` makes Elasticsearch do (the get, mget and
    /// source APIs), before it reads: its live version map holds the translog location of a
    /// buffered document only once a get asked for locations (`trackTranslogLocation`), so the
    /// first get of a buffered document, and later gets of documents written before that one,
    /// refresh the internal reader (`refreshIfNeeded`, "realtime_get") instead of reading the
    /// translog. Here that converts the buffers into unpublished segments: term vector
    /// statistics ([`realtime_searcher`](Self::realtime_searcher)) count those documents, a
    /// search does not see them.
    pub fn note_realtime_get(&self, id: &[u8]) -> Result<()> {
        let buffered_seq = {
            let (si, hash) = stripe_of(id);
            let st = self.state_for_doc();
            let stripe = self.stripe_for_doc(si);
            match Self::resolve(&st, &stripe, id, hash, None) {
                Current::Live { loc: Loc::Buffer(..), seq_no, .. } => Some(seq_no),
                _ => None,
            }
        };
        let Some(seq_no) = buffered_seq else { return Ok(()) };
        let from = self.inner.locations_from.load(Ordering::Acquire);
        if from == NOT_TRACKED {
            // Documents written from now on carry their location.
            let next = self.inner.next_seq.load(Ordering::Acquire);
            let _ = self.inner.locations_from.compare_exchange(NOT_TRACKED, next, Ordering::AcqRel, Ordering::Acquire);
        } else if seq_no >= from {
            return Ok(());
        }
        thread_time::takes_long();
        self.write_buffers()
    }

    fn convert(&self, all: bool, publish: bool) -> Result<bool> {
        let g = self.inner.refresh_lock.lock();
        self.convert_locked(g, all, publish, None)
    }

    /// Turns buffers (all, or the largest) into segments, installs them and, with `publish`,
    /// a new searcher. With `commit`, also captures the [`CommitView`] of a flush (`all` only).
    fn convert_locked(
        &self,
        guard: parking_lot::MutexGuard<'_, ()>,
        all: bool,
        publish: bool,
        mut commit: Option<&mut Option<CommitView>>,
    ) -> Result<bool> {
        let inner = &self.inner;
        let (selected, schema) = {
            let mut st = inner.state.write();
            let selected: Vec<Arc<BufferSlot>> = {
                let mut bufs = st.buffers.lock();
                let mut free = inner.free.lock();
                let mut chosen: Vec<Arc<BufferSlot>> = Vec::new();
                if all {
                    chosen = bufs.iter().filter(|b| b.buf.read().max_doc() > 0).cloned().collect();
                } else if let Some(b) = bufs.iter().max_by_key(|b| b.buf.read().ram_bytes())
                    && b.buf.read().max_doc() > 0
                {
                    chosen.push(b.clone());
                }
                let uids: HashSet<u64> = chosen.iter().map(|b| b.uid).collect();
                bufs.retain(|b| !uids.contains(&b.uid));
                free.retain(|b| !uids.contains(&b.uid));
                chosen
            };
            st.frozen.extend(selected.iter().cloned());
            if let Some(c) = commit.as_deref_mut() {
                // No write is in flight under the exclusive lock: every op applied so far is
                // whole in a segment or a selected buffer, and the tracker's checkpoint covers
                // only ops applied (they are marked after they apply).
                let segments = st
                    .segments
                    .iter()
                    .map(|e| {
                        let l = e.live.lock();
                        (e.clone(), l.live.clone(), l.lgen)
                    })
                    .collect();
                let buffers = selected.iter().map(|b| (b.uid, b.deletes.lock().len())).collect();
                *c = Some(CommitView {
                    segments,
                    buffers,
                    converted: Vec::new(),
                    checkpoint: inner.tracker.lock().checkpoint(),
                    // Every seq no given or replayed so far; ops that applied but are not yet
                    // marked processed are in the commit too.
                    max_seq_no: inner.next_seq.load(Ordering::Acquire) - 1,
                    published: inner.published.read().clone(),
                });
            }
            (selected, st.schema.clone())
        };
        let written: Vec<Result<(SegmentReader, Option<search_codec::source::DocMap>)>> = if selected.len() > 1 {
            std::thread::scope(|s| {
                let hs: Vec<_> = selected
                    .iter()
                    .map(|slot| {
                        let schema = schema.clone();
                        // Charged to the request that refreshes, if one does.
                        let sink = crate::cpu::current();
                        s.spawn(move || crate::cpu::charge(sink, || self.write_buffer(&slot.buf.read(), &schema)))
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(Error::illegal_state("refresh panicked")))).collect()
            })
        } else {
            // A panic is an error here too, as on the scoped threads above: the buffers go back
            // to the writers below rather than stay frozen, unsearchable, for good.
            selected
                .iter()
                .map(|slot| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.write_buffer(&slot.buf.read(), &schema)))
                        .unwrap_or_else(|_| Err(Error::illegal_state("refresh panicked")))
                })
                .collect()
        };
        if let Some(i) = written.iter().position(|r| r.is_err()) {
            // Back to the writers: the docs stay buffered (and realtime-readable) and the next
            // conversion tries again.
            let mut st = inner.state.write();
            let uids: HashSet<u64> = selected.iter().map(|b| b.uid).collect();
            st.frozen.retain(|s| !uids.contains(&s.uid));
            st.buffers.lock().extend(selected.iter().cloned());
            inner.free.lock().extend(selected.iter().cloned());
            drop(st);
            drop(guard);
            if let Some(c) = commit {
                *c = None;
            }
            return Err(written.into_iter().nth(i).unwrap().unwrap_err());
        }
        // Install. Unwinding out of it leaves the shard marked dirty, so the next refresh
        // publishes whatever it installed.
        struct Redirty<'a>(&'a AtomicBool, bool);
        impl Drop for Redirty<'_> {
            fn drop(&mut self) {
                if self.1 {
                    self.0.store(true, Ordering::Release);
                }
            }
        }
        let mut redirty = Redirty(&inner.dirty, true);
        let changed = {
            let mut st = inner.state.write();
            let mut freed = 0usize;
            let mut converted = HashSet::new();
            for (slot, r) in selected.iter().zip(written) {
                let (reader, map) = r.expect("checked above");
                let b = slot.buf.read();
                freed += b.ram_bytes();
                let dels = slot.deletes.lock().clone();
                let in_commit = commit.as_deref().and_then(|c| c.as_ref()).and_then(|c| c.buffers.get(&slot.uid).copied());
                let to_live = |dels: &[u32]| {
                    if dels.is_empty() && b.aborted.is_empty() {
                        return None;
                    }
                    let mut l = LiveDocs::all_live(reader.max_doc());
                    for &d in dels.iter().chain(b.aborted.iter()) {
                        let nd = match &map {
                            Some(m) => m.old_to_new(d),
                            None => Some(d),
                        };
                        if let Some(nd) = nd {
                            l.delete(nd);
                        }
                    }
                    Some(l)
                };
                // Deletes since the commit view (by ops it leaves out) are not in the commit.
                let commit_live = in_commit.filter(|&n| n < dels.len()).map(|n| to_live(&dels[..n]).map(Arc::new));
                let live = to_live(&dels);
                let delta = reader.max_doc() as i64 - b.max_doc() as i64;
                drop(b);
                if delta != 0 {
                    inner.pending_docs.fetch_add(delta as u64, Ordering::AcqRel);
                }
                let uid = inner.uids.fetch_add(1, Ordering::Relaxed);
                let entry = Arc::new(SegEntry::new(uid, reader, live, None, false));
                if let Some(c) = commit.as_deref_mut().and_then(|c| c.as_mut()) {
                    match commit_live {
                        // The live docs differ from the committed ones: a later flush reports them.
                        Some(cl) => {
                            entry.live.lock().lgen = 1;
                            c.converted.push((entry.clone(), cl, 0));
                        }
                        None => {
                            let l = entry.live.lock().live.clone();
                            c.converted.push((entry.clone(), l, 0));
                        }
                    }
                }
                st.segments.push(entry);
                converted.insert(slot.uid);
            }
            st.frozen.retain(|s| !converted.contains(&s.uid));
            inner.ram.fetch_sub(freed.min(inner.ram.load(Ordering::Relaxed)), Ordering::Relaxed);
            self.prune_version_map(Some(&converted));
            let dirty = inner.dirty.swap(false, Ordering::AcqRel) || !converted.is_empty();
            if publish {
                if dirty {
                    let g = inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
                    *inner.published.write() = Self::make_searcher(&st, g);
                    inner.refreshes.fetch_add(1, Ordering::Relaxed);
                    // The searcher shows them now: nothing needs their sources any more.
                    for e in &st.segments {
                        e.origin.lock().take();
                    }
                }
                dirty
            } else {
                if dirty {
                    inner.dirty.store(true, Ordering::Release);
                }
                !converted.is_empty()
            }
        };
        redirty.1 = false;
        drop(guard);
        self.maybe_merge()?;
        Ok(changed)
    }

    fn write_options(&self, refresh: bool) -> WriteOptions {
        let mut stored = match (self.inner.best_compression.load(Ordering::Relaxed), refresh) {
            (true, true) => StoredOptions::best_compression_buffer(),
            (true, false) => StoredOptions::best_compression(),
            (false, _) => StoredOptions::default(),
        };
        if refresh {
            stored.train = self.inner.cfg.refresh_stored_dictionary;
        }
        WriteOptions {
            stored,
            vector_threads: self.inner.cfg.vector_threads.max(1),
            spill: SpillOptions { dir: self.inner.cfg.dir.clone(), ..SpillOptions::default() },
        }
    }

    fn write_buffer(&self, buf: &Buffer, schema: &Schema) -> Result<(SegmentReader, Option<search_codec::source::DocMap>)> {
        #[cfg(test)]
        if tests::PANIC_IN_REFRESH.load(Ordering::Relaxed) == Arc::as_ptr(&self.inner) as usize {
            panic!("a refresh panicked (shard tests)");
        }
        let mut attributes = std::collections::BTreeMap::new();
        if buf.has_nested {
            attributes.insert(NESTED_ATTR.to_string(), "true".to_string());
        }
        let src = BufferSource { buf, id: new_segment_id(), attributes };
        let opts = self.write_options(true);
        let mut out = Vec::with_capacity((buf.ram_bytes() / 3).max(4096));
        let map = if let Some(sort) = &schema.index_sort {
            let roots = buf.has_nested.then_some(&buf.roots);
            let map = block_sort_map(&src, sort, roots)?;
            if map.is_identity() {
                let r = RemappedSource::new(&src, map, Some(sort.clone()))?;
                write_segment_with(&r, &mut out, &opts)?;
                None
            } else {
                let r = RemappedSource::new(&src, map.clone(), Some(sort.clone()))?;
                write_segment_with(&r, &mut out, &opts)?;
                Some(map)
            }
        } else {
            write_segment_with(&src, &mut out, &opts)?;
            None
        };
        let reader = SegmentReader::open(Slice::from(out))?;
        Ok((reader, map))
    }

    /// Writes refreshed segments to files (when a directory is configured) and returns the
    /// commit point: segments, live docs and the checkpoint they cover.
    pub fn flush(&self) -> Result<FlushOutcome> {
        self.check_open()?;
        let t = Instant::now();
        let r = self.flush_inner();
        self.inner.flush_nanos.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        r
    }

    fn flush_inner(&self) -> Result<FlushOutcome> {
        let _serial = self.inner.flush_lock.lock();
        let mut view = None;
        {
            let g = self.inner.refresh_lock.lock();
            self.convert_locked(g, true, false, Some(&mut view))?;
        }
        let view = view.expect("captured by the conversion");
        let published = published_view(&view);
        let mut out = Vec::with_capacity(view.segments.len() + view.converted.len());
        // Segments merged away since the view are still the commit's (the caller keeps their
        // files until a later commit drops them).
        for (e, live, lgen) in view.segments.iter().chain(view.converted.iter()) {
            self.persist(e)?;
            let changed = {
                let mut l = e.live.lock();
                let changed = *lgen != l.flushed_gen;
                l.flushed_gen = *lgen;
                changed
            };
            let new = !e.reported.swap(true, Ordering::AcqRel);
            e.owned_file.lock().take();
            out.push(FlushedSegment {
                id: e.id,
                path: e.path.lock().clone(),
                data: e.reader().data().clone(),
                max_doc: e.max_doc,
                del_count: live.as_ref().map_or(0, |l| l.num_deleted()),
                live_docs: live.as_ref().map(|l| l.encode(e.id, *lgen)),
                live_changed: changed,
                new,
            });
        }
        self.inner.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(FlushOutcome {
            segments: out,
            max_seq_no: view.max_seq_no,
            local_checkpoint: view.checkpoint,
            primary_term: self.inner.cfg.primary_term,
            published,
        })
    }

    /// Writes an in-memory segment to `<dir>/<id>.seg` and maps it back (freeing heap).
    fn persist(&self, e: &SegEntry) -> Result<()> {
        let Some(dir) = &self.inner.cfg.dir else { return Ok(()) };
        if e.fetching || e.path.lock().is_some() {
            return Ok(());
        }
        let data = e.reader().data().clone();
        let path = write_file(dir, &e.id, &data)?;
        let mapped = Slice::map_file(&path)?;
        let reader = SegmentReader::open(mapped)?;
        *e.core.write() = Arc::new(SegmentCore::new(e.uid, reader));
        *e.path.lock() = Some(path.clone());
        *e.owned_file.lock() = Some(path);
        self.inner.dirty.store(true, Ordering::Release);
        Ok(())
    }

    // ---------------------------------------------------------------- merges

    fn seg_infos(st: &State) -> Vec<SegInfo> {
        st.segments
            .iter()
            .enumerate()
            .map(|(i, e)| SegInfo {
                id: i,
                size_bytes: e.size,
                max_doc: e.max_doc,
                del_count: e.del_count(),
                // A segment still downloading can't be merged yet (a merge reads every byte).
                merging: e.merging.load(Ordering::Acquire) || (e.fetching && !e.is_complete()),
                order: e.uid,
                original: true,
            })
            .collect()
    }

    /// The first seq no whose deleted docs the soft-deletes retention keeps. The lease
    /// follows the local checkpoint with a delay of one [`RETENTION_SYNC`] (Elasticsearch
    /// renews it when it syncs retention leases), checked lazily: no timer runs.
    pub fn retained_from(&self) -> i64 {
        let mut r = self.inner.retention.lock();
        let now = Instant::now();
        if now.duration_since(r.next_at) >= RETENTION_SYNC {
            r.from = r.from.max(r.next + 1);
            r.next = self.inner.tracker.lock().checkpoint();
            r.next_at = now;
        }
        r.from
    }

    /// The soft-deletes retention lease, to keep with a commit (Elasticsearch persists its
    /// retention leases in the commit's user data): the first retained seq no, the position the
    /// lease moves to at its next sync, and how long ago that position was taken.
    pub fn retention_lease(&self) -> (i64, i64, Duration) {
        let r = self.inner.retention.lock();
        (r.from, r.next, r.next_at.elapsed())
    }

    /// Restores a lease [`Shard::retention_lease`] reported, when the shard opens (it would
    /// start at the commit's checkpoint, which releases deletes a running Elasticsearch shard
    /// still retains, and lets merges reclaim them at once). Never moves the lease backwards
    /// past what the shard retains already.
    pub fn seed_retention_lease(&self, from: i64, next: i64, age: Duration) {
        let mut r = self.inner.retention.lock();
        let now = Instant::now();
        if from < r.from {
            r.from = from;
            r.next = next.max(from - 1);
            r.next_at = now.checked_sub(age).unwrap_or(now);
        }
    }

    /// Segments as natural merges see them: deletes the retention keeps don't count
    /// (Lucene's `SoftDeletesRetentionMergePolicy`), so a small segment with fresh deletes is
    /// not rewritten right after a refresh, and a fully deleted one is kept while retained.
    fn natural_infos(&self, st: &State) -> Vec<SegInfo> {
        let from = self.retained_from();
        let mut infos = Self::seg_infos(st);
        for i in infos.iter_mut().filter(|i| i.del_count > 0) {
            i.del_count -= st.segments[i.id].retained_deletes(from).min(i.del_count);
        }
        // Segments of a merge that failed sit out until its backoff ends; records of groups
        // whose segments are gone (merged another way, or deleted) go.
        let mut f = self.inner.failures.lock();
        if !f.by_segment.is_empty() {
            let now = Instant::now();
            let at: HashMap<u64, usize> = st.segments.iter().enumerate().map(|(i, e)| (e.uid, i)).collect();
            f.by_segment.retain(|u, _| at.contains_key(u));
            let back = returning(&f.by_segment, now);
            for u in f.by_segment.keys() {
                if !back.contains(u) {
                    infos[at[u]].merging = true;
                }
            }
        }
        infos
    }

    /// A natural merge of `group` failed with `e`: its segments sit out for 1 s, doubling at each
    /// failure of a merge with any of them up to 17 min, and the failure shows in the shard's
    /// stats. One log line per failure, so per backoff step.
    fn note_failure(&self, group: &[Arc<SegEntry>], e: &Error) {
        let step = {
            let mut f = self.inner.failures.lock();
            let set = f.next_set;
            f.next_set += 1;
            let now = Instant::now();
            let mut most = 0;
            for g in group {
                let count = f.by_segment.get(&g.uid).map_or(0, |r| r.count);
                most = most.max(count);
                let until = now + Duration::from_secs(1 << count.min(MAX_BACKOFF_STEP));
                f.by_segment.insert(g.uid, Failure { count: count + 1, at: now, until, set });
            }
            most.min(MAX_BACKOFF_STEP)
        };
        let mut m = self.inner.merges.lock();
        m.failed += 1;
        m.last_failure = Some(e.to_string());
        drop(m);
        tracing::warn!(segments = group.len(), retry_in_s = 1u64 << step, error = %e, "a merge failed; its segments wait before the next try");
    }

    /// Asks the merge policy for work and starts it (background threads, or inline with
    /// `merge_threads == 0`).
    pub fn maybe_merge(&self) -> Result<usize> {
        if self.merges_stopped() {
            return Ok(0);
        }
        let groups = {
            let st = self.inner.state.read();
            let infos = self.natural_infos(&st);
            let picks = self.inner.cfg.merge_policy.find_merges(&infos);
            let mut groups = Vec::new();
            for g in picks {
                let segs: Vec<Arc<SegEntry>> = g.iter().map(|&i| st.segments[i].clone()).collect();
                if !claim(&segs) {
                    continue;
                }
                groups.push(segs);
            }
            groups
        };
        let n = groups.len();
        if n == 0 {
            return Ok(0);
        }
        if self.inner.cfg.merge_threads == 0 {
            self.run_counted(groups, false)?;
            return Ok(n);
        }
        let jobs: Vec<Job> = groups.into_iter().map(|g| self.plan(g, false)).collect();
        let mut m = self.inner.merges.lock();
        m.queue.extend(jobs);
        self.update_throttle(&m);
        self.start_workers(&mut m)?;
        Ok(n)
    }

    /// What a merge of `group` needs: its memory reservation, its size, BP's RAM
    /// budget when it reorders (BP holds no more than reserved), and its spill streams. A natural
    /// merge is fitted to the node budget's [`MergeBudget::largest`](crate::merge::budget::MergeBudget::largest),
    /// so it leaves room for small merges. Reads the inputs' term dictionaries: never under the
    /// merges lock.
    fn plan(&self, group: Vec<Arc<SegEntry>>, forced: bool) -> Job {
        let docs = docs_of(&group);
        let size: u64 = group.iter().map(|e| e.size).sum();
        let deletes = group.iter().any(|e| e.del_count() > 0);
        let bp = self.reorders(docs, forced).then(|| crate::merge::budget::bp_budget(bp_postings(&group), deletes));
        let spill = SpillOptions::default().memory_bytes;
        let plan = match &self.inner.cfg.merge_share {
            // No node budget: only BP's own cap leaves it out.
            None => {
                let dropped = bp.is_some_and(|ram| ram > crate::merge::budget::BP_MAX_BYTES);
                MergePlan { bytes: 0, bp: bp.filter(|_| !dropped), bp_dropped: dropped, spill }
            }
            Some(share) => {
                let mut hnsw = 0usize;
                for e in &group {
                    let r = e.reader();
                    for f in &r.info().fields {
                        if let Some(h) = f.vectors.as_ref().and_then(|v| v.hnsw) {
                            hnsw = hnsw.saturating_add(crate::merge::budget::hnsw_bytes(u64::from(r.max_doc()), h.m));
                        }
                    }
                }
                // Forced merges start whatever the limit (their slots bound them): fitted to none.
                let cap = if forced { usize::MAX } else { share.budget().largest() };
                crate::merge::budget::fit_merge(docs, size, bp, spill, hnsw, cap)
            }
        };
        Job { group, size, plan }
    }

    /// Runs claimed groups on this thread (inline and forced merges), each reserving its memory;
    /// on an error the groups not run yet are released.
    fn run_counted(&self, groups: Vec<Vec<Arc<SegEntry>>>, forced: bool) -> Result<()> {
        let mut groups = groups.into_iter();
        while let Some(g) = groups.next() {
            let job = self.plan(g, forced);
            self.count_inline(job.plan.bytes, true);
            let r = self.run_merge(job.group, forced, false, job.plan);
            self.count_inline(job.plan.bytes, false);
            if let Err(e) = r {
                groups.for_each(|g| unclaim(&g));
                return Err(e);
            }
        }
        Ok(())
    }

    /// Starts workers for queued merges, up to `merge_threads`. A worker past the first starts
    /// only while the node budget would lend it a pool thread, and none while the shard waits
    /// for an own thread (each worker checks again before every merge, [`merge_worker`]).
    fn start_workers(&self, m: &mut MergeState) -> Result<()> {
        if self.merges_stopped() || m.waiting {
            return Ok(());
        }
        while m.running < self.inner.cfg.merge_threads && m.queue.len() > m.running - m.active {
            // A worker beside the running one would take the smallest job on a pool thread:
            // don't start one the budget would refuse.
            let smallest = m.queue.iter().map(|j| j.plan.bytes).min().unwrap_or(0);
            if m.running > 0 && self.inner.cfg.merge_share.as_ref().is_some_and(|s| !s.would_lend(smallest)) {
                break;
            }
            m.running += 1;
            let weak = self.inner.weak.lock().clone();
            if let Err(e) = std::thread::Builder::new().name("search-merge".into()).spawn(move || merge_worker(weak)) {
                m.running -= 1;
                if m.running == 0 {
                    // No worker to run what's queued: give it up (a later pick claims it again).
                    m.queue.drain(..).for_each(|j| unclaim(&j.group));
                    self.update_throttle(m);
                    self.inner.merge_done.notify_all();
                    return Err(Error::Io(e));
                }
                break;
            }
        }
        Ok(())
    }

    /// Whether a merge of `docs` docs is BP-reordered.
    fn reorders(&self, docs: u64, forced: bool) -> bool {
        self.inner.cfg.bp_reorder
            && self.inner.state.read().schema.index_sort.is_none()
            && docs >= u64::from(if forced { BP_MIN_MERGE_DOCS } else { BP_MIN_NATURAL_MERGE_DOCS })
    }

    /// Counts a merge on the caller's thread in (`start`) or out, with its `bytes`, reserved in
    /// the node budget whatever its limit.
    fn count_inline(&self, bytes: usize, start: bool) {
        let mut m = self.inner.merges.lock();
        if let Some(s) = &self.inner.cfg.merge_share {
            if start { s.reserve_unlimited(bytes) } else { s.release_unlimited(bytes) }
        }
        if start {
            m.reserved += bytes;
            m.inline += 1;
        } else {
            m.reserved -= bytes;
            m.inline -= 1;
        }
        drop(m);
        if !start && let Some(s) = &self.inner.cfg.merge_share {
            s.budget().wake_waiters();
        }
    }

    fn merges_stopped(&self) -> bool {
        self.inner.merges_stopped.load(Ordering::Acquire)
    }

    /// Stops the shard's merges without waiting: queued ones are dropped, none starts, and
    /// running ones abort at their next write (a merge in BP's reordering stops when that ends).
    /// What they'd have produced is never installed. For an unload: the shard's segments stay as
    /// they are, its node-budget threads and memory are given back as its merges end, and the
    /// staging directory isn't written again. The shard stays usable otherwise (a commit after
    /// this one still works).
    pub fn stop_merges(&self) {
        let mut m = self.inner.merges.lock();
        // Under the merges lock: a merge creates its file under it after checking the flag, so
        // none writes into the shard's directory once this returns.
        self.inner.merges_stopped.store(true, Ordering::Release);
        m.queue.drain(..).for_each(|j| unclaim(&j.group));
        m.waiting = false;
        self.update_throttle(&m);
        if let Some(s) = &self.inner.cfg.merge_share {
            s.forget();
        }
        drop(m);
        self.inner.merge_done.notify_all();
    }

    /// Waits until no merge is running or queued.
    pub fn wait_for_merges(&self) {
        let mut m = self.inner.merges.lock();
        while m.running > 0 || !m.queue.is_empty() {
            self.inner.merge_done.wait(&mut m);
        }
    }

    /// [`Shard::wait_for_merges`] for at most `timeout`; false if merges were still running or
    /// queued then (tests: a merge that never settles fails fast).
    pub fn wait_for_merges_for(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut m = self.inner.merges.lock();
        while m.running > 0 || !m.queue.is_empty() {
            if self.inner.merge_done.wait_until(&mut m, deadline).timed_out() {
                return m.running == 0 && m.queue.is_empty();
            }
        }
        true
    }

    /// `_forcemerge`: merges down to `max_num_segments` (or only segments with deletions with
    /// `only_expunge_deletes`, or natural merges with neither), then flushes if asked.
    /// Down to `max_num_segments` covers the segments present at the call and what merging
    /// them produces, as Lucene's `forceMerge`: segments refreshed meanwhile are left to
    /// natural merges, so the call returns under steady indexing.
    pub fn force_merge(&self, max_num_segments: Option<usize>, only_expunge_deletes: bool) -> Result<()> {
        self.check_open()?;
        if self.merges_stopped() {
            return Err(Error::Closed);
        }
        self.convert(true, false)?;
        // Nothing to merge: answered at once, without a forced-merge slot.
        if !self.forced_work(max_num_segments, only_expunge_deletes) {
            return Ok(());
        }
        // At most the node's `forced` at once (Elasticsearch's `force_merge` pool), fairly by
        // payer. Taken before claiming anything: a merge waiting for a slot holds no segment.
        let _permit = self.inner.cfg.merge_share.as_ref().map(|s| s.forced_permit());
        let mut merged = false;
        let r = self.force_merge_loop(max_num_segments, only_expunge_deletes, &mut merged);
        // Elasticsearch's force merge flushes and refreshes: searchers see the result.
        if merged {
            self.convert(true, true)?;
        }
        r
    }

    /// Whether a `_forcemerge` with these arguments has anything to merge or wait for now.
    fn forced_work(&self, max_num_segments: Option<usize>, only_expunge_deletes: bool) -> bool {
        let st = self.inner.state.read();
        let infos = Self::seg_infos(&st);
        let policy = &self.inner.cfg.merge_policy;
        if infos.iter().any(|i| i.merging) {
            return true;
        }
        match max_num_segments {
            Some(n) if !only_expunge_deletes => !policy.find_forced_merges(&infos, n.max(1)).is_empty(),
            _ if only_expunge_deletes => !policy.find_forced_deletes_merges(&infos).is_empty(),
            _ => !policy.find_merges(&infos).is_empty(),
        }
    }

    fn force_merge_loop(&self, max_num_segments: Option<usize>, only_expunge_deletes: bool, merged: &mut bool) -> Result<()> {
        let fetching: Vec<Arc<SegEntry>> = self.inner.state.read().segments.iter().filter(|e| e.fetching).cloned().collect();
        for e in fetching {
            e.wait_complete()?;
        }
        let policy = &self.inner.cfg.merge_policy;
        let target = match max_num_segments {
            Some(n) if !only_expunge_deletes => n.max(1),
            _ => {
                // One round over every segment; merges already running are left alone (Lucene's
                // `forceMergeDeletes` waits only for its own).
                let groups = self.claim_groups(|infos| {
                    if only_expunge_deletes { policy.find_forced_deletes_merges(infos) } else { policy.find_merges(infos) }
                });
                *merged |= !groups.is_empty();
                return self.run_counted(groups, only_expunge_deletes);
            }
        };
        let _tracking = ForcedGuard::begin(self);
        loop {
            self.wait_forced_merges();
            let groups = {
                let st = self.inner.state.read();
                let f = self.inner.forced.lock();
                let infos: Vec<SegInfo> = Self::seg_infos(&st)
                    .into_iter()
                    .filter_map(|mut i| {
                        let l = *f.segs.get(&st.segments[i.id].uid)?;
                        i.original = l != Lineage::Merged;
                        Some(i)
                    })
                    .collect();
                drop(f);
                let mut groups = Vec::new();
                for g in policy.find_forced_merges(&infos, target) {
                    let segs: Vec<Arc<SegEntry>> = g.iter().map(|&i| st.segments[i].clone()).collect();
                    if claim(&segs) {
                        groups.push(segs);
                    }
                }
                groups
            };
            if groups.is_empty() {
                // Nothing picked: done, unless a tracked segment just got claimed elsewhere.
                if !self.forced_merge_running() {
                    return Ok(());
                }
                continue;
            }
            *merged = true;
            self.run_counted(groups, true)?;
        }
    }

    /// Claims the groups `pick` chooses among the segments (those it can't claim are skipped).
    fn claim_groups(&self, pick: impl FnOnce(&[SegInfo]) -> Vec<Vec<usize>>) -> Vec<Vec<Arc<SegEntry>>> {
        let st = self.inner.state.read();
        let infos = Self::seg_infos(&st);
        let mut groups = Vec::new();
        for g in pick(&infos) {
            let segs: Vec<Arc<SegEntry>> = g.iter().map(|&i| st.segments[i].clone()).collect();
            if claim(&segs) {
                groups.push(segs);
            }
        }
        groups
    }

    /// Whether a segment a force merge tracks is in a merge (running or queued).
    fn forced_merge_running(&self) -> bool {
        let st = self.inner.state.read();
        let f = self.inner.forced.lock();
        st.segments.iter().any(|e| e.merging.load(Ordering::Acquire) && f.segs.contains_key(&e.uid))
    }

    /// Waits until no tracked segment is in a merge (Lucene's `maxNumSegmentsMergesPending`).
    /// Merges of other segments may go on: under steady indexing they always do.
    fn wait_forced_merges(&self) {
        while self.forced_merge_running() {
            // Background merges signal; inline ones (another thread's refresh) don't, hence
            // the timeout. Never wait holding the state lock (stats() takes both).
            let mut m = self.inner.merges.lock();
            self.inner.merge_done.wait_for(&mut m, Duration::from_millis(5));
        }
    }

    /// `forced`: a forced merge (to a segment count, or expunging deletes), which BP-reorders
    /// smaller results than natural merges do.
    /// `extra`: a background merge on a pool thread, which fans out to no more threads.
    /// `plan.bp`: BP's RAM budget when it reorders ([`Shard::plan`]).
    fn run_merge(&self, group: Vec<Arc<SegEntry>>, forced: bool, extra: bool, plan: MergePlan) -> Result<()> {
        let docs: u64 = group.iter().map(|e| e.max_doc as u64).sum();
        let bytes: u64 = group.iter().map(|e| e.size).sum();
        {
            let mut m = self.inner.merges.lock();
            m.current_docs += docs;
            m.current_bytes += bytes;
        }
        let t = Instant::now();
        // A panic fails this merge only: its segments, counts and budget come back as for an
        // error, and the shard keeps merging.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.do_merge(&group, forced, extra, plan))).unwrap_or_else(|p| {
            let why = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            Err(Error::Io(std::io::Error::other(format!("merge panicked: {why}"))))
        });
        let took = t.elapsed();
        for s in &group {
            s.merging.store(false, Ordering::Release);
        }
        let mut m = self.inner.merges.lock();
        m.current_docs -= docs;
        m.current_bytes -= bytes;
        m.total_time += took;
        if r.is_ok() {
            m.total_docs += docs;
            m.total_bytes += bytes;
        }
        m.total += 1;
        drop(m);
        // A forced merge's failure is its caller's answer; a background one's backs off.
        if let Err(e) = &r
            && !forced
            && !self.merges_stopped()
        {
            self.note_failure(&group, e);
        }
        r
    }

    fn do_merge(&self, group: &[Arc<SegEntry>], forced: bool, extra: bool, plan: MergePlan) -> Result<()> {
        let inner = &self.inner;
        if self.merges_stopped() {
            return Err(Error::Closed);
        }
        let share = inner.cfg.merge_share.as_ref();
        let snapshots: Vec<Option<Arc<LiveDocs>>> = group.iter().map(|e| e.live.lock().live.clone()).collect();
        let readers: Vec<SegmentReader> = group.iter().map(|e| e.reader()).collect();
        let inputs: Vec<MergeInput> = readers
            .iter()
            .zip(&snapshots)
            .map(|(r, l)| MergeInput { reader: r.clone(), live: l.clone() })
            .collect();
        let id = new_segment_id();
        let nested = group.iter().any(|e| e.nested);
        let schema = inner.state.read().schema.clone();
        let mut ms = MergeSource::new(inputs, id)?;
        let spill = SpillOptions { dir: inner.cfg.dir.clone(), memory_bytes: plan.spill };
        ms.set_spill(spill.clone());
        if nested {
            let mut a = std::collections::BTreeMap::new();
            a.insert(NESTED_ATTR.to_string(), "true".to_string());
            ms.set_attributes(a);
        }
        let parents = if nested { Some(merged_roots(&ms, &readers, &snapshots)) } else { None };
        let mut opts = self.write_options(false);
        // Fan-out beyond this thread is borrowed from the node's pool (none on a pool thread);
        // without a budget, BP and HNSW take their configured threads.
        let docs = search_codec::SegmentSource::max_doc(&ms) as u64;
        let vectors = search_codec::SegmentSource::field_infos(&ms).iter().any(|f| f.vectors.is_some());
        let fan = |want: usize| match share {
            Some(s) if !extra => Lent::new(s, want.saturating_sub(1)),
            Some(s) => Lent::new(s, 0),
            None => Lent::none(want),
        };
        let write_threads = if vectors { fan(opts.vector_threads) } else { fan(1) };
        opts.vector_threads = write_threads.threads();
        let (path, data, map) = {
            // Created under the merges lock after checking the stop flag, which `stop_merges`
            // sets under it: no merge recreates a directory an unload removed.
            let mut sink = {
                let _m = inner.merges.lock();
                if self.merges_stopped() {
                    return Err(Error::Closed);
                }
                SegmentSink::new(inner.cfg.dir.as_deref(), &id)?
            };
            sink.abort = Some(inner.merges_stopped.clone());
            let map = if let Some(sort) = &schema.index_sort {
                if nested {
                    let m = block_sort_map(&ms, sort, parents.as_ref())?;
                    let r = RemappedSource::new(&ms, m.clone(), Some(sort.clone()))?;
                    write_segment_with(&r, &mut sink, &opts)?;
                    Some(m)
                } else {
                    ms.set_index_sort(Some(sort.clone()));
                    // The writer sorts by itself; compute the same map to carry deletes over.
                    let m = search_codec::sort_doc_map(&ms, sort)?;
                    let r = RemappedSource::new(&ms, m.clone(), Some(sort.clone()))?;
                    write_segment_with(&r, &mut sink, &opts)?;
                    Some(m)
                }
            } else if self.reorders(docs, forced) {
                // Left out by the plan to fit the node budget: as if over BP's budget.
                let over_budget = Arc::new(AtomicBool::new(plan.bp_dropped));
                let reordered = if plan.bp_dropped {
                    None
                } else {
                    let threads = fan(BpOptions::default().threads);
                    let bp = BpOptions {
                        parents: parents.as_ref().map(|p| p.words().to_vec()),
                        threads: threads.threads(),
                        ram_budget_bytes: plan.bp.unwrap_or(BpOptions::default().ram_budget_bytes),
                        abort: Some(inner.merges_stopped.clone()),
                        over_budget: Some(over_budget.clone()),
                        ..Default::default()
                    };
                    bp_reorder(&ms, &bp)?
                };
                if over_budget.load(Ordering::Relaxed) {
                    inner.merges.lock().bp_skipped += 1;
                    tracing::warn!(docs, "a merge's BP reordering didn't fit its memory budget; written in merge order");
                }
                if self.merges_stopped() {
                    return Err(Error::Closed);
                }
                match reordered {
                    Some(m) => {
                        let mut r = RemappedSource::new(&ms, m.clone(), None)?;
                        r.set_spill(spill.clone());
                        write_segment_with(&r, &mut sink, &opts)?;
                        Some(m)
                    }
                    None => {
                        write_segment_with(&ms, &mut sink, &opts)?;
                        None
                    }
                }
            } else {
                write_segment_with(&ms, &mut sink, &opts)?;
                None
            };
            #[cfg(test)]
            if tests::PANIC_IN_MERGE.load(Ordering::Relaxed) == Arc::as_ptr(&self.inner) as usize {
                panic!("test merge panic");
            }
            #[cfg(test)]
            if tests::FAIL_IN_MERGE.load(Ordering::Relaxed) == Arc::as_ptr(&self.inner) as usize {
                return Err(Error::Io(std::io::Error::other("test merge failure")));
            }
            #[cfg(test)]
            if tests::BAD_SHARD.load(Ordering::Relaxed) == Arc::as_ptr(&self.inner) as usize
                && group.iter().any(|e| e.uid == tests::BAD_SEGMENT.load(Ordering::Relaxed))
            {
                return Err(Error::Io(std::io::Error::other("test bad segment")));
            }
            let (path, data) = sink.finish()?;
            (path, data, map)
        };
        drop(write_threads);
        if self.merges_stopped() {
            // Never installed: an unload is committing the shard as it is.
            if let Some(p) = &path {
                let _ = std::fs::remove_file(p);
            }
            return Err(Error::Closed);
        }
        let reader = SegmentReader::open(data)?;
        // Install, carrying over deletions made while merging.
        let mut st = inner.state.write();
        let mut live: Option<LiveDocs> = None;
        for (i, e) in group.iter().enumerate() {
            let now = e.live.lock().live.clone();
            let Some(now) = now else { continue };
            let before = &snapshots[i];
            for d in 0..e.max_doc {
                if !now.is_live(d) && before.as_ref().is_none_or(|b| b.is_live(d)) {
                    let Some(nd) = ms.map_doc(i, d) else { continue };
                    let nd = match &map {
                        Some(m) => m.old_to_new(nd),
                        None => Some(nd),
                    };
                    if let Some(nd) = nd {
                        live.get_or_insert_with(|| LiveDocs::all_live(reader.max_doc())).delete(nd);
                    }
                }
            }
        }
        let uid = inner.uids.fetch_add(1, Ordering::Relaxed);
        let owned = path.is_some();
        // Deleted docs merged away free room under `max_docs`.
        let dropped = docs_of(group) - reader.max_doc() as u64;
        inner.pending_docs.fetch_sub(dropped, Ordering::AcqRel);
        let origin = (reader.max_doc() <= MAX_ORIGIN_DOCS).then(|| {
            let mut base = 0u32;
            let sources = group
                .iter()
                .zip(&snapshots)
                .map(|(e, l)| {
                    let s = OriginSource { uid: e.uid, max_doc: e.max_doc, live: l.clone(), base, origin: e.origin.lock().clone() };
                    base += e.max_doc - l.as_ref().map_or(0, |l| l.num_deleted());
                    s
                })
                .collect();
            Arc::new(MergeOrigin { sources, map })
        });
        let entry = Arc::new(SegEntry::new(uid, reader, live, path, owned));
        *entry.origin.lock() = origin;
        {
            // Cascade a running force merge (Lucene's `segmentsToMerge` update in commitMerge):
            // any merge of a tracked segment yields a tracked segment.
            let mut f = inner.forced.lock();
            if f.active > 0 {
                let mut lineage = None;
                for e in group {
                    if let Some(l) = f.segs.remove(&e.uid) {
                        lineage = Some(match (lineage, l) {
                            (Some(Lineage::Original), _) | (_, Lineage::OriginalMerging) => Lineage::Original,
                            _ => Lineage::Merged,
                        });
                    }
                }
                if let Some(l) = lineage {
                    f.segs.insert(uid, l);
                }
            }
        }
        let uids: HashSet<u64> = group.iter().map(|e| e.uid).collect();
        let pos = st.segments.iter().position(|e| uids.contains(&e.uid)).unwrap_or(st.segments.len());
        st.segments.retain(|e| !uids.contains(&e.uid));
        let at = pos.min(st.segments.len());
        st.segments.insert(at, entry);
        inner.dirty.store(true, Ordering::Release);
        Ok(())
    }

    /// Stops accepting writes, stops merges ([`Shard::stop_merges`]) and waits for the running
    /// ones to end.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.stop_merges();
        self.wait_for_merges();
    }

    /// Size and memory figures.
    pub fn stats(&self) -> ShardStats {
        let st = self.inner.state.read();
        let mut s = ShardStats { segments: st.segments.len(), ..Default::default() };
        for e in &st.segments {
            let del = e.del_count() as u64;
            s.num_docs += e.max_doc as u64 - del;
            s.deleted_docs += del;
            s.segment_bytes += e.size;
            if e.path.lock().is_none() {
                s.segment_memory_bytes += e.size;
            }
            let c = e.core.read();
            s.segment_heap_bytes += (c.reader.heap_bytes() + c.cache_bytes()) as u64;
        }
        for b in st.buffers.lock().iter().chain(st.frozen.iter()) {
            let b = b.buf.read();
            s.buffered_docs += b.max_doc() as u64;
        }
        s.buffer_bytes = self.inner.ram.load(Ordering::Relaxed) as u64;
        s.version_map_entries =
            self.inner.stripes.iter().map(|m| m.lock()).map(|m| (m.map.len() + m.tombstones.len()) as u64).sum();
        s.version_map_bytes = self.version_map_bytes() as u64;
        let m = self.inner.merges.lock();
        s.merges_running = m.active + m.inline;
        s.merges_extra_threads = m.extras;
        s.merges_memory_bytes = m.reserved as u64;
        s.merges_failed = m.failed;
        s.merges_last_failure = m.last_failure.clone();
        s.merges_bp_skipped = m.bp_skipped;
        s.merges_current_docs = m.current_docs;
        s.merges_current_bytes = m.current_bytes;
        s.merges_total = m.total;
        s.merges_total_docs = m.total_docs;
        s.merges_total_bytes = m.total_bytes;
        s.merges_total_time = m.total_time;
        s.refresh_calls = self.inner.refresh_calls.load(Ordering::Relaxed);
        s.refresh_time = Duration::from_nanos(self.inner.refresh_nanos.load(Ordering::Relaxed));
        s.flush_time = Duration::from_nanos(self.inner.flush_nanos.load(Ordering::Relaxed));
        s.refreshes_total = self.inner.refreshes.load(Ordering::Relaxed);
        s.flushes_total = self.inner.flushes.load(Ordering::Relaxed);
        s.max_seq_no = self.inner.max_seq.load(Ordering::Acquire);
        s.local_checkpoint = self.inner.tracker.lock().checkpoint();
        s
    }

    /// The segments of the shard (internal view, published or not).
    pub fn segments(&self) -> Vec<SegmentStatus> {
        let st = self.inner.state.read();
        let published: HashSet<u64> = self.searcher().segments().iter().map(|s| s.core.uid).collect();
        st.segments
            .iter()
            .map(|e| SegmentStatus {
                id: e.id,
                max_doc: e.max_doc,
                del_count: e.del_count(),
                size_bytes: e.size,
                in_memory: e.path.lock().is_none(),
                searchable: published.contains(&e.uid),
            })
            .collect()
    }

    /// Highest seq no assigned or replayed.
    pub fn max_seq_no(&self) -> i64 {
        self.inner.max_seq.load(Ordering::Acquire)
    }

    pub fn local_checkpoint(&self) -> i64 {
        self.inner.tracker.lock().checkpoint()
    }

    /// Bytes held by indexing buffers.
    pub fn buffer_bytes(&self) -> usize {
        self.inner.ram.load(Ordering::Relaxed)
    }

    /// Estimated bytes of the version map, tombstones included ([`ShardStats::version_map_bytes`]).
    pub fn version_map_bytes(&self) -> usize {
        self.inner.vm_live_bytes.load(Ordering::Relaxed) + self.inner.vm_tombstone_bytes.load(Ordering::Relaxed)
    }

    /// Docs the shard holds against [`ShardConfig::max_docs`]: segments' `max_doc` (deleted
    /// docs included until merged away) plus buffered docs.
    pub fn pending_docs(&self) -> u64 {
        self.inner.pending_docs.load(Ordering::Acquire)
    }

    /// Whether writes happened since the last published refresh.
    pub fn has_pending_changes(&self) -> bool {
        self.inner.dirty.load(Ordering::Acquire) || self.inner.ram.load(Ordering::Relaxed) > 0
    }
}

/// The commit's [`PublishedView`] (see [`FlushOutcome::published`]).
fn published_view(view: &CommitView) -> Option<PublishedView> {
    let shown: HashMap<u64, Option<&LiveDocs>> = view.published.segments().iter().map(|c| (c.core.uid, c.live.as_deref())).collect();
    let mut out = PublishedView::default();
    let mut listed = 0usize;
    // The searcher's segments the commit's segments account for.
    let mut reached: HashSet<u64> = HashSet::with_capacity(shown.len());
    for (pos, (e, live, _)) in view.segments.iter().chain(view.converted.iter()).enumerate() {
        let Some(&shown_live) = shown.get(&e.uid) else {
            // Merged since the refresh: the docs it took from what the searcher showed.
            let origin = e.origin.lock().clone();
            if let Some(o) = origin {
                let before = reached.len();
                let mut vis = vec![false; e.max_doc as usize];
                let ok = o.shown_docs(&shown, &mut reached, &mut |d| match vis.get_mut(d as usize) {
                    Some(v) if !*v => {
                        *v = true;
                        true
                    }
                    _ => false,
                });
                if !ok {
                    return None;
                }
                if reached.len() > before {
                    let unshown: Vec<u32> = (0..e.max_doc).filter(|&d| !vis[d as usize]).collect();
                    // Everything shown and nothing deleted since: as good as shown.
                    if unshown.is_empty() && live.as_ref().is_none_or(|l| l.num_deleted() == 0) {
                        continue;
                    }
                    listed += unshown.len();
                    if listed > MAX_VIEW_DELETES {
                        return None;
                    }
                    out.merged.push((pos as u32, unshown));
                    continue;
                }
            }
            out.hidden.push(pos as u32);
            continue;
        };
        reached.insert(e.uid);
        let since = deleted_since(shown_live, live.as_deref(), e.max_doc)?;
        if !since.is_empty() {
            listed += since.len();
            if listed > MAX_VIEW_DELETES {
                return None;
            }
            out.deleted.push((pos as u32, since));
        }
    }
    // The searcher still shows segments merged away since the refresh into nothing the commit
    // can trace back to them.
    if reached.len() != shown.len() {
        return None;
    }
    (!out.hidden.is_empty() || !out.deleted.is_empty() || !out.merged.is_empty()).then_some(out)
}

/// Docs live in `shown` (the searcher's live docs of a segment; `None`: all) and deleted in
/// `committed`, ascending; `None` when `committed` isn't a later state of `shown` (a doc
/// deleted there is live in the commit).
fn deleted_since(shown: Option<&LiveDocs>, committed: Option<&LiveDocs>, max_doc: u32) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    let Some(c) = committed else {
        return shown.is_none_or(|s| s.num_deleted() == 0).then_some(out);
    };
    if shown.is_some_and(|s| s.max_doc() != c.max_doc()) {
        return None;
    }
    let words = c.words();
    for (i, &w) in words.iter().enumerate() {
        let s = shown.map_or(u64::MAX, |s| s.words()[i]);
        if w & !s != 0 {
            return None;
        }
        let mut since = s & !w;
        while since != 0 {
            let d = i as u32 * 64 + since.trailing_zeros();
            if d >= max_doc {
                break;
            }
            out.push(d);
            since &= since - 1;
        }
    }
    Some(out)
}

/// `live` with the (deleted, ascending) docs `since` live again.
fn undeleted(live: &LiveDocs, since: &[u32]) -> LiveDocs {
    let mut out = LiveDocs::all_live(live.max_doc());
    for (i, &w) in live.words().iter().enumerate() {
        let mut dead = !w;
        while dead != 0 {
            let d = i as u32 * 64 + dead.trailing_zeros();
            if d >= live.max_doc() {
                break;
            }
            if since.binary_search(&d).is_err() {
                out.delete(d);
            }
            dead &= dead - 1;
        }
    }
    out
}

fn docs_of(group: &[Arc<SegEntry>]) -> u64 {
    group.iter().map(|e| e.max_doc as u64).sum()
}

/// Elasticsearch's `tryAcquireInFlightDocs` failure.
fn too_many_docs(max: u64) -> Error {
    Error::illegal(format!(
        "Number of documents in the shard cannot exceed [{max}]; for more information, see [{}]",
        MAX_DOCS_LIMIT_DOCS
    ))
}

/// Registers a force merge's segments for its whole run.
struct ForcedGuard<'a>(&'a Shard);

impl<'a> ForcedGuard<'a> {
    fn begin(shard: &'a Shard) -> ForcedGuard<'a> {
        let st = shard.inner.state.read();
        let mut f = shard.inner.forced.lock();
        f.active += 1;
        for e in &st.segments {
            let l = if e.merging.load(Ordering::Acquire) { Lineage::OriginalMerging } else { Lineage::Original };
            f.segs.insert(e.uid, l);
        }
        ForcedGuard(shard)
    }
}

impl Drop for ForcedGuard<'_> {
    fn drop(&mut self) {
        let mut f = self.0.inner.forced.lock();
        f.active -= 1;
        if f.active == 0 {
            f.segs.clear();
        }
    }
}

/// Marks every segment of a merge as merging; false (and nothing marked) when one already is.
fn claim(segs: &[Arc<SegEntry>]) -> bool {
    for (i, s) in segs.iter().enumerate() {
        if s.merging.swap(true, Ordering::AcqRel) {
            for t in &segs[..i] {
                t.merging.store(false, Ordering::Release);
            }
            return false;
        }
    }
    true
}

/// A background merge thread: runs queued merges until none is left or the node budget refuses
/// its next one. With a budget ([`ShardConfig::merge_share`]), whether a merge runs on the
/// shard's own thread or on a pool thread is decided at each pick: own while no other merge of
/// the shard runs (the shard takes an own thread from the node first, or waits to be woken),
/// pool otherwise ([`RunningMerge`] hands the own role over when the own merge ends first). A
/// worker refused a pool thread ends, leaving the job to the worker whose merge is running.
fn merge_worker(weak: Weak<Inner>) {
    crate::cpu::background_priority();
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let shard = Shard { inner, _handle: None };
        let share = shard.inner.cfg.merge_share.as_ref();
        let job = {
            let mut m = shard.inner.merges.lock();
            let stop = |m: &mut MergeState| {
                m.running -= 1;
                shard.inner.merge_done.notify_all();
            };
            if m.queue.is_empty() || shard.merges_stopped() {
                return stop(&mut m);
            }
            // Own while no other merge of the shard runs (`extras` is always `active - 1` then):
            // the oldest job. On a pool thread: the smallest, so the pool turns over quickly.
            let extra = share.is_some() && m.active > m.extras;
            let at = if extra { (0..m.queue.len()).min_by_key(|&i| (m.queue[i].size, i)).expect("not empty") } else { 0 };
            let bytes = m.queue[at].plan.bytes;
            if let Some(s) = share {
                if extra {
                    if !s.try_take(bytes) {
                        return stop(&mut m);
                    }
                } else {
                    let w = weak.clone();
                    if !s.try_enter(bytes, move || wake_merges(w)) {
                        m.waiting = true;
                        return stop(&mut m);
                    }
                }
            }
            let job = m.queue.remove(at);
            m.active += 1;
            m.extras += usize::from(extra);
            m.reserved += bytes;
            RunningMerge { shard: shard.clone(), plan: job.plan, group: Some(job.group), extra }
        };
        // `run_merge` turns a merge's panic into its error; this covers the bookkeeping around it,
        // so the worker lives on (the guard gives everything back during the unwind).
        let merged = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run())).unwrap_or(false);
        // More work may have appeared (the merged segment can join a new tier). Not after a
        // failure: its segments back off, and the next refresh's pick goes on without them.
        if merged {
            let _ = shard.queue_more_merges();
        }
        shard.inner.merge_done.notify_all();
    }
}

/// A shard the node budget refused an own thread or memory: some freed up. False when the shard
/// is gone.
fn wake_merges(weak: Weak<Inner>) -> bool {
    let Some(inner) = weak.upgrade() else { return false };
    let shard = Shard { inner, _handle: None };
    let mut m = shard.inner.merges.lock();
    m.waiting = false;
    let _ = shard.start_workers(&mut m);
    true
}

/// A background merge being run: whatever way it ends (a panic too), its count, memory and
/// threads come back, and when the shard's own merge ends first a pool merge becomes the own one
/// (its pool thread goes back at once).
struct RunningMerge {
    shard: Shard,
    plan: MergePlan,
    group: Option<Vec<Arc<SegEntry>>>,
    extra: bool,
}

impl RunningMerge {
    /// Whether the merge succeeded.
    fn run(mut self) -> bool {
        let group = self.group.take().expect("a job");
        self.shard.run_merge(group, false, self.extra, self.plan).is_ok()
    }
}

impl Drop for RunningMerge {
    fn drop(&mut self) {
        if let Some(g) = self.group.take() {
            unclaim(&g);
        }
        let inner = &self.shard.inner;
        {
            let mut m = inner.merges.lock();
            m.active -= 1;
            self.shard.update_throttle(&m);
            m.reserved -= self.plan.bytes;
            if let Some(s) = inner.cfg.merge_share.as_ref() {
                s.release(self.plan.bytes);
                // One of the merges left runs on the own thread: hold one pool thread fewer.
                if m.extras > m.active.saturating_sub(1) {
                    m.extras -= 1;
                    s.give(1);
                }
                if m.active == 0 {
                    s.leave();
                }
            }
        }
        // An own thread or memory freed: wake a waiting shard (with no lock held).
        if let Some(s) = inner.cfg.merge_share.as_ref() {
            s.budget().wake_waiters();
        }
        inner.merge_done.notify_all();
    }
}

/// Pool threads a merge borrowed for its fan-out, given back on drop.
struct Lent<'a> {
    share: Option<&'a crate::merge::budget::MergeShare>,
    n: usize,
    threads: usize,
}

impl<'a> Lent<'a> {
    /// Up to `more` threads beside this one.
    fn new(share: &'a crate::merge::budget::MergeShare, more: usize) -> Lent<'a> {
        let n = if more == 0 { 0 } else { share.borrow(more) };
        Lent { share: Some(share), n, threads: 1 + n }
    }

    /// No budget: `threads` as configured.
    fn none(threads: usize) -> Lent<'a> {
        Lent { share: None, n: 0, threads: threads.max(1) }
    }

    fn threads(&self) -> usize {
        self.threads
    }
}

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.share {
            s.give(self.n);
        }
    }
}

impl Shard {
    fn queue_more_merges(&self) -> Result<()> {
        if self.merges_stopped() {
            return Ok(());
        }
        let groups = {
            let st = self.inner.state.read();
            let infos = self.natural_infos(&st);
            let mut groups = Vec::new();
            for g in self.inner.cfg.merge_policy.find_merges(&infos) {
                let segs: Vec<Arc<SegEntry>> = g.iter().map(|&i| st.segments[i].clone()).collect();
                if !claim(&segs) {
                    continue;
                }
                groups.push(segs);
            }
            groups
        };
        let jobs: Vec<Job> = groups.into_iter().map(|g| self.plan(g, false)).collect();
        let mut m = self.inner.merges.lock();
        m.queue.extend(jobs);
        self.update_throttle(&m);
        self.start_workers(&mut m)
    }
}

/// The postings BP will keep merging `group`: those of terms in at least
/// `BpOptions::min_doc_freq` of its docs. Read from the inputs' term dictionaries merged term by
/// term (doc freqs only, no postings), as BP's own term iterator does; deleted docs count, so it
/// is never below what BP keeps.
fn bp_postings(group: &[Arc<SegEntry>]) -> u64 {
    let min = u64::from(BpOptions::default().min_doc_freq);
    let readers: Vec<SegmentReader> = group.iter().map(|e| e.reader()).collect();
    let fields: std::collections::BTreeSet<u32> =
        readers.iter().flat_map(|r| r.info().fields.iter().filter(|f| f.index.is_indexed()).map(|f| f.number)).collect();
    fn next(it: &mut search_codec::TermsIter<'_>) -> Option<(Vec<u8>, u64)> {
        let term = it.next()?.to_vec();
        Some((term, u64::from(it.doc_freq())))
    }
    let mut n = 0u64;
    for field in fields {
        let mut iters: Vec<_> = readers.iter().filter_map(|r| r.terms(field)).map(|t| t.iter()).collect();
        let mut heads: Vec<Option<(Vec<u8>, u64)>> = iters.iter_mut().map(next).collect();
        while let Some(term) = heads.iter().flatten().map(|(t, _)| t).min().cloned() {
            let mut df = 0;
            for (k, head) in heads.iter_mut().enumerate() {
                if head.as_ref().is_some_and(|(t, _)| *t == term) {
                    df += head.as_ref().map_or(0, |(_, d)| *d);
                    *head = next(&mut iters[k]);
                }
            }
            if df >= min {
                n += df;
            }
        }
    }
    n
}

/// The failed segments that may join natural merges now ([`Failures`]): of each set's members
/// past their deadlines, those failed fewer times than the most-failed, or with no difference,
/// the lower half by uid; and any member a whole wait past its deadline (once merges stop
/// failing, a set's last half comes back too, though nothing fails to tell it apart).
fn returning(by_segment: &HashMap<u64, Failure>, now: Instant) -> HashSet<u64> {
    let mut back = HashSet::new();
    let mut sets: HashMap<u64, Vec<(u64, u32)>> = HashMap::new();
    for (&u, r) in by_segment {
        if r.until + (r.until - r.at) <= now {
            back.insert(u);
        } else if r.until <= now {
            sets.entry(r.set).or_default().push((u, r.count));
        }
    }
    for mut due in sets.into_values() {
        let most = due.iter().map(|&(_, c)| c).max().unwrap_or(0);
        if due.iter().any(|&(_, c)| c < most) {
            back.extend(due.iter().filter(|&&(_, c)| c < most).map(|&(u, _)| u));
        } else {
            due.sort_unstable();
            back.extend(due.iter().take(due.len().div_ceil(2)).map(|&(u, _)| u));
        }
    }
    back
}

/// Gives up a claimed group that won't be merged.
fn unclaim(group: &[Arc<SegEntry>]) {
    for e in group {
        e.merging.store(false, Ordering::Release);
    }
}

/// Root docs of a merge in its output numbering.
fn merged_roots(ms: &MergeSource, readers: &[SegmentReader], lives: &[Option<Arc<LiveDocs>>]) -> FixedBitSet {
    let mut b = FixedBitSet::new(search_codec::SegmentSource::max_doc(ms));
    for (i, r) in readers.iter().enumerate() {
        let Some(pt) = r.numeric(PRIMARY_TERM_FIELD) else { continue };
        let docs = pt.docs();
        let mut c = docs.cursor();
        loop {
            let d = c.next();
            if d == search_codec::NO_MORE_DOCS {
                break;
            }
            if lives[i].as_ref().is_some_and(|l| !l.is_live(d)) {
                continue;
            }
            if let Some(nd) = ms.map_doc(i, d) {
                b.set(nd);
            }
        }
    }
    b
}

/// Writes a segment to a file in the shard directory (atomically, fsynced) or to memory.
struct SegmentSink {
    file: Option<(std::io::BufWriter<std::fs::File>, PathBuf, PathBuf)>,
    mem: Vec<u8>,
    /// A merge's stop flag ([`Shard::stop_merges`]): set, the next write fails.
    abort: Option<Arc<AtomicBool>>,
}

impl SegmentSink {
    fn new(dir: Option<&std::path::Path>, id: &[u8; 16]) -> Result<SegmentSink> {
        match dir {
            Some(d) => {
                std::fs::create_dir_all(d)?;
                let fin = d.join(format!("{}.seg", hex_id(id)));
                let tmp = d.join(format!("{}.seg.tmp", hex_id(id)));
                let f = std::fs::File::create(&tmp)?;
                Ok(SegmentSink { file: Some((std::io::BufWriter::with_capacity(1 << 20, f), tmp, fin)), mem: Vec::new(), abort: None })
            }
            None => Ok(SegmentSink { file: None, mem: Vec::new(), abort: None }),
        }
    }

    fn finish(mut self) -> Result<(Option<PathBuf>, Slice)> {
        match self.file.take() {
            Some((w, tmp, fin)) => {
                let done = (|| -> Result<()> {
                    let f = w.into_inner().map_err(|e| Error::Io(e.into_error()))?;
                    f.sync_all()?;
                    drop(f);
                    std::fs::rename(&tmp, &fin)?;
                    Ok(())
                })();
                if let Err(e) = done {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
                if let Some(p) = fin.parent()
                    && let Ok(d) = std::fs::File::open(p)
                {
                    let _ = d.sync_all();
                }
                let data = Slice::map_file(&fin)?;
                Ok((Some(fin), data))
            }
            None => Ok((None, Slice::from(std::mem::take(&mut self.mem)))),
        }
    }
}

impl Drop for SegmentSink {
    /// A sink dropped before [`SegmentSink::finish`] (a failed or stopped write) removes its
    /// temporary file.
    fn drop(&mut self) {
        if let Some((_, tmp, _)) = self.file.take() {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

impl std::io::Write for SegmentSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.abort.as_ref().is_some_and(|a| a.load(Ordering::Relaxed)) {
            return Err(std::io::Error::other("merge stopped"));
        }
        match &mut self.file {
            Some((w, _, _)) => w.write(buf),
            None => {
                self.mem.extend_from_slice(buf);
                Ok(buf.len())
            }
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.file {
            Some((w, _, _)) => w.flush(),
            None => Ok(()),
        }
    }
}

fn write_file(dir: &std::path::Path, id: &[u8; 16], data: &[u8]) -> Result<PathBuf> {
    let mut s = SegmentSink::new(Some(dir), id)?;
    std::io::Write::write_all(&mut s, data)?;
    Ok(s.finish()?.0.unwrap())
}

/// Reads a doc by id from a searcher (non-realtime get).
pub fn get_from_searcher(s: &Searcher, id: &[u8]) -> Result<Option<StoredDoc>> {
    get_from_searcher_with_vectors(s, id, &[])
}

/// The raw vectors of doc `d` in the fields `fields` that it has.
fn segment_vectors(r: &search_codec::SegmentReader, d: u32, fields: &[u32]) -> Vec<(u32, Vec<u8>)> {
    fields.iter().filter_map(|&f| r.vectors(f).and_then(|v| v.ord(d).map(|o| (f, v.vector(o).to_vec())))).collect()
}

/// [`get_from_searcher`], also reading the doc's vectors of the fields `vectors`.
pub fn get_from_searcher_with_vectors(s: &Searcher, id: &[u8], vectors: &[u32]) -> Result<Option<StoredDoc>> {
    let h = search_codec::bloom::hash64(id);
    for seg in s.segments().iter().rev() {
        let Some(terms) = seg.reader.terms(ID_FIELD) else { continue };
        let Some(st) = terms.seek_exact_hashed(id, h) else { continue };
        let mut pc = terms.postings(&st, PostingsFlags::DOCS);
        let mut found = None;
        loop {
            let d = pc.next();
            if d == search_codec::NO_MORE_DOCS {
                break;
            }
            if seg.is_live(d) {
                found = Some(d);
            }
        }
        if let Some(d) = found {
            seg.ensure_stored()?;
            let r = &seg.reader;
            let get = |f: u32| r.numeric(f).and_then(|v| v.get(d)).unwrap_or(0);
            return Ok(Some(StoredDoc {
                seq_no: get(SEQ_NO_FIELD),
                primary_term: get(PRIMARY_TERM_FIELD),
                version: get(VERSION_FIELD),
                fields: r.stored().document(d)?,
                vectors: segment_vectors(r, d, vectors),
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shard (its `Inner`'s address) whose merges panic, or fail, once their output is
    /// written.
    pub(super) static PANIC_IN_MERGE: AtomicUsize = AtomicUsize::new(0);
    pub(super) static FAIL_IN_MERGE: AtomicUsize = AtomicUsize::new(0);
    /// The shard whose buffer conversions panic.
    pub(super) static PANIC_IN_REFRESH: AtomicUsize = AtomicUsize::new(0);

    /// A refresh that panics while writing its one buffer leaves the buffer where the next
    /// refresh finds it (search-es's refresh threads catch a failed refresh and retry). #1888
    /// review probe.
    #[test]
    fn a_refresh_that_panics_mid_conversion_keeps_its_writes() {
        let s = Shard::open(ShardConfig { merge_threads: 0, ..Default::default() }, body_schema(), Vec::new()).unwrap();
        s.index(crate::IndexOp::new(doc(1))).unwrap();
        PANIC_IN_REFRESH.store(Arc::as_ptr(&s.inner) as usize, Ordering::Relaxed);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.refresh()));
        PANIC_IN_REFRESH.store(0, Ordering::Relaxed);
        assert!(matches!(r, Err(_) | Ok(Err(_))), "the refresh didn't fail");
        s.refresh().unwrap();
        assert_eq!(s.searcher().num_docs(), 1, "the write was lost from search after a panicked refresh");
        assert_eq!(s.stats().buffered_docs, 0, "the buffer is still held as frozen");
    }
    /// The shard, and its segment, whose merges with that segment fail.
    pub(super) static BAD_SHARD: AtomicUsize = AtomicUsize::new(0);
    pub(super) static BAD_SEGMENT: AtomicU64 = AtomicU64::new(u64::MAX);

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("roll-shard-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn tmp_files(d: &std::path::Path) -> usize {
        std::fs::read_dir(d).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".seg.tmp")).count()
    }

    fn body_schema() -> Schema {
        Schema::new().with_field(crate::FieldSchema::new(10, "body").indexed(search_codec::IndexOptions::DocsAndFreqs, false)).unwrap()
    }

    /// Elasticsearch's indexing throttle: with more merges in flight than `max_merge_count`, an
    /// index op waits for the one before it; once no more than that are left, writers run at once
    /// again. The time it was on is counted, and kept.
    #[test]
    fn indexing_is_throttled_while_merges_fall_behind() {
        let s = &Shard::open(ShardConfig { merge_threads: 1, ..Default::default() }, body_schema(), Vec::new()).unwrap();
        let max = 1 + MAX_MERGE_COUNT_EXTRA;
        let in_flight = |n: usize| s.update_throttle(&MergeState { active: n, ..Default::default() });
        in_flight(max);
        assert_eq!(s.indexing_throttle(), (false, Duration::ZERO));
        in_flight(max + 1);
        assert!(s.is_throttled());
        in_flight(max + 2);
        std::thread::sleep(Duration::from_millis(20));
        let (on, time) = s.indexing_throttle();
        assert!(on && time >= Duration::from_millis(20), "the time counts while the throttle is on: {time:?}");
        // One op at a time: while another holds the throttle, an index op waits for it.
        let held = s.inner.throttle.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|sc| {
            sc.spawn(move || tx.send(s.index(crate::IndexOp::new(doc(1)))).unwrap());
            assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "an index op ran beside another while throttled");
            drop(held);
            rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        });
        in_flight(max);
        assert!(!s.is_throttled(), "throttled until no more than max_merge_count are in flight");
        // Off: the time stays, and counts on from there when merges fall behind again.
        let (on, stopped) = s.indexing_throttle();
        assert!(!on && stopped >= time);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(s.indexing_throttle(), (false, stopped));
        in_flight(max + 1);
        std::thread::sleep(Duration::from_millis(5));
        in_flight(0);
        assert!(s.indexing_throttle().1 >= stopped + Duration::from_millis(5));
        // Off again: an index op doesn't wait for the throttle (a timeout, not a hang, if it did).
        let held = s.inner.throttle.lock();
        let (tx, rx) = std::sync::mpsc::channel();
        let shard = s.clone();
        std::thread::spawn(move || tx.send(shard.index(crate::IndexOp::new(doc(2)))));
        rx.recv_timeout(Duration::from_secs(10)).expect("an index op waited for the throttle after it was switched off").unwrap();
        drop(held);
    }

    /// A merge that fails once its output is written leaves no `.seg.tmp`, shows in the stats,
    /// and its segments sit out for a while, refreshes or not; once merges work again they merge.
    #[test]
    fn a_failing_merge_backs_off_and_cleans_up() {
        use crate::merge::budget::{MergeBudget, MergeLimits};
        let budget = MergeBudget::new(MergeLimits { pool: 2, own: 2, per_shard: 3, memory: usize::MAX, forced: 1 });
        let dir = temp_dir("backoff");
        let cfg = ShardConfig { dir: Some(dir.clone()), merge_threads: 3, merge_share: Some(budget.share(["p", "t", "c", "0"])), ..Default::default() };
        let s = Shard::open(cfg, body_schema(), Vec::new()).unwrap();
        FAIL_IN_MERGE.store(Arc::as_ptr(&s.inner) as usize, Ordering::Relaxed);
        for i in 0..100 {
            s.index(crate::IndexOp::new(doc(i))).unwrap();
            if i % 10 == 9 {
                s.refresh().unwrap();
            }
        }
        assert!(s.wait_for_merges_for(Duration::from_secs(20)), "merges never settled");
        let first = s.stats();
        assert!(first.merges_failed >= 1, "the merge ran and failed");
        assert_eq!(first.merges_last_failure.as_deref(), Some("test merge failure"));
        assert_eq!(tmp_files(&dir), 0, "a failed merge left its temporary file");
        // Within the backoff, refreshes don't run it again.
        for _ in 0..20 {
            s.refresh().unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(s.wait_for_merges_for(Duration::from_secs(20)));
        assert_eq!(s.stats().merges_failed, first.merges_failed, "retried within its backoff");
        // Fixed: the segments come back and merge.
        FAIL_IN_MERGE.store(0, Ordering::Relaxed);
        let t = Instant::now();
        while s.stats().segments >= 10 {
            assert!(t.elapsed() < Duration::from_secs(30), "never merged after the failures ended");
            s.refresh().unwrap();
            assert!(s.wait_for_merges_for(Duration::from_secs(20)));
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(tmp_files(&dir), 0);
        assert_eq!((budget.lent(), budget.merging(), budget.reserved()), (0, 0, 0));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One segment whose merges always fail doesn't keep the healthy segments that failed with
    /// it from merging: they come back first and merge without it, while it waits longer each
    /// time.
    #[test]
    fn a_healthy_segment_beside_a_failing_one_merges() {
        use crate::merge::budget::{MergeBudget, MergeLimits};
        let budget = MergeBudget::new(MergeLimits { pool: 2, own: 2, per_shard: 3, memory: usize::MAX, forced: 1 });
        let cfg = ShardConfig { merge_threads: 3, merge_share: Some(budget.share(["p", "t", "c", "0"])), ..Default::default() };
        let s = Shard::open(cfg, body_schema(), Vec::new()).unwrap();
        let mut n = 0;
        let mut batch = |s: &Shard| {
            for _ in 0..10 {
                s.index(crate::IndexOp::new(doc(n))).unwrap();
                n += 1;
            }
            s.refresh().unwrap();
        };
        batch(&s);
        let bad = s.inner.state.read().segments[0].uid;
        BAD_SEGMENT.store(bad, Ordering::Relaxed);
        BAD_SHARD.store(Arc::as_ptr(&s.inner) as usize, Ordering::Relaxed);
        let t = Instant::now();
        let mut first: Option<Vec<u64>> = None;
        loop {
            assert!(t.elapsed() < Duration::from_secs(40), "the healthy segments failed with the bad one never merged: {first:?}");
            batch(&s);
            std::thread::sleep(Duration::from_millis(50));
            if first.is_none() {
                let f = s.inner.failures.lock();
                if let Some(set) = f.by_segment.get(&bad).map(|r| r.set) {
                    first = Some(f.by_segment.iter().filter(|(u, r)| r.set == set && **u != bad).map(|(u, _)| *u).collect());
                }
            }
            if let Some(healthy) = &first {
                let live: HashSet<u64> = s.inner.state.read().segments.iter().map(|e| e.uid).collect();
                if !healthy.is_empty() && healthy.iter().all(|u| !live.contains(u)) {
                    break;
                }
            }
        }
        assert!(s.wait_for_merges_for(Duration::from_secs(20)));
        BAD_SHARD.store(0, Ordering::Relaxed);
        assert!(s.inner.state.read().segments.iter().any(|e| e.uid == bad), "the bad segment merged");
        let count = s.inner.failures.lock().by_segment.get(&bad).map_or(0, |r| r.count);
        assert!(count >= 2, "the bad segment failed {count} times: its wait should grow");
    }

    /// A shard waiting for an own thread that is closed (its last handle drops, no worker alive)
    /// leaves no waiter behind, and the shard opened again at its path (`_close` then `_open`)
    /// merges once a thread frees.
    #[test]
    fn a_reopened_shard_merges_after_its_waiting_predecessor_dropped() {
        use crate::merge::budget::{MergeBudget, MergeLimits};
        let budget = MergeBudget::new(MergeLimits { pool: 0, own: 1, per_shard: 1, memory: usize::MAX, forced: 1 });
        let holder = budget.share(["x", "x", "c", "0"]);
        assert!(holder.try_enter(0, || true));
        let open = || Shard::open(ShardConfig { merge_threads: 1, merge_share: Some(budget.share(["p", "t", "c", "1"])), ..Default::default() }, body_schema(), Vec::new()).unwrap();
        let fill = |s: &Shard| {
            for i in 0..200 {
                s.index(crate::IndexOp::new(doc(i))).unwrap();
                if i % 10 == 9 {
                    s.refresh().unwrap();
                }
            }
        };
        let until = |what: &dyn Fn() -> bool| {
            let t = Instant::now();
            while !what() {
                assert!(t.elapsed() < Duration::from_secs(10), "timed out");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let a = open();
        fill(&a);
        until(&|| budget.waiting() == 1);
        until(&|| a.inner.merges.lock().running == 0);
        drop(a);
        assert_eq!(budget.waiting(), 0, "a closed shard still waits");
        let b = open();
        fill(&b);
        until(&|| budget.waiting() == 1);
        holder.leave();
        budget.wake_waiters();
        until(&|| b.inner.merges.lock().active > 0 || b.stats().merges_total > 0);
        assert!(b.wait_for_merges_for(Duration::from_secs(20)), "the reopened shard's merges never settled");
        assert!(b.stats().merges_total > 0, "the reopened shard never merged");
    }

    fn doc(i: usize) -> crate::IndexableDoc {
        let mut d = crate::IndexableDoc::new(format!("d{i}").into_bytes());
        let t = format!("w{}", i % 7);
        d.fields.push(crate::IndexableField::Tokens { field: 10, tokens: vec![crate::PreToken::new(t.into_bytes(), 1, 0, 2)] });
        d
    }

    /// A merge that panics gives back its count, its threads and memory, and its segments; the
    /// shard keeps working and `_forcemerge` still finishes.
    #[test]
    fn a_panicking_merge_gives_everything_back() {
        use crate::merge::budget::{MergeBudget, MergeLimits};
        let budget = MergeBudget::new(MergeLimits { pool: 2, own: 2, per_shard: 3, memory: usize::MAX, forced: 1 });
        let cfg = ShardConfig { merge_threads: 3, merge_share: Some(budget.share(["p", "t", "c", "0"])), ..Default::default() };
        let schema = Schema::new().with_field(crate::FieldSchema::new(10, "body").indexed(search_codec::IndexOptions::DocsAndFreqs, false)).unwrap();
        let s = Shard::open(cfg, schema, Vec::new()).unwrap();
        PANIC_IN_MERGE.store(Arc::as_ptr(&s.inner) as usize, Ordering::Relaxed);
        for i in 0..400 {
            s.index(crate::IndexOp::new(doc(i))).unwrap();
            if i % 10 == 9 {
                s.refresh().unwrap();
            }
        }
        assert!(s.wait_for_merges_for(Duration::from_secs(20)), "failing merges never settled");
        let st = s.stats();
        PANIC_IN_MERGE.store(0, Ordering::Relaxed);
        assert!(st.merges_total > 0, "merges ran and failed");
        assert_eq!((st.merges_running, st.merges_extra_threads, st.merges_memory_bytes), (0, 0, 0));
        assert_eq!((budget.lent(), budget.merging(), budget.reserved()), (0, 0, 0));
        assert!(s.inner.state.read().segments.iter().all(|e| !e.merging.load(Ordering::Acquire)), "segments released");
        let (tx, rx) = std::sync::mpsc::channel();
        let f = s.clone();
        std::thread::spawn(move || tx.send(f.force_merge(Some(1), false)).unwrap());
        rx.recv_timeout(Duration::from_secs(20)).expect("_forcemerge finishes").unwrap();
        assert_eq!(s.stats().segments, 1);
        assert_eq!(s.searcher().num_docs(), 400);
    }
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    fn src(uid: u64, max_doc: u32, deleted: &[u32], base: u32, origin: Option<Arc<MergeOrigin>>) -> OriginSource {
        let live = (!deleted.is_empty()).then(|| {
            let mut l = LiveDocs::all_live(max_doc);
            for &d in deleted {
                l.delete(d);
            }
            Arc::new(l)
        });
        OriginSource { uid, max_doc, live, base, origin }
    }

    fn collect(o: &MergeOrigin, shown: &HashMap<u64, Option<&LiveDocs>>) -> Option<(Vec<u32>, Vec<u64>)> {
        let mut docs = Vec::new();
        let mut reached = HashSet::new();
        o.shown_docs(shown, &mut reached, &mut |d| {
            docs.push(d);
            true
        })
        .then(|| {
            let mut r: Vec<u64> = reached.into_iter().collect();
            r.sort_unstable();
            docs.sort_unstable();
            (docs, r)
        })
    }

    #[test]
    fn merges_of_merges_trace_back_to_the_shown_segments() {
        // M1 = merge(1: 2 docs, 2: 3 docs with doc 0 deleted before the merge); M2 = merge(M1, 3: 1 doc).
        let m1 = Arc::new(MergeOrigin { sources: vec![src(1, 2, &[], 0, None), src(2, 3, &[0], 2, None)], map: None });
        let m2 = MergeOrigin { sources: vec![src(10, 4, &[], 0, Some(m1.clone())), src(3, 1, &[], 4, None)], map: None };
        let mut gone = LiveDocs::all_live(3);
        gone.delete(0);
        // The searcher showed 1, 2 (doc 0 deleted already) and 3.
        let shown: HashMap<u64, Option<&LiveDocs>> = [(1, None), (2, Some(&gone)), (3, None)].into_iter().collect();
        assert_eq!(collect(&m2, &shown), Some(((0..5).collect(), vec![1, 2, 3])));
        // Only 3 shown (1 and 2 were written since the refresh): M2's docs 0..4 stay hidden.
        let only3: HashMap<u64, Option<&LiveDocs>> = [(3, None)].into_iter().collect();
        assert_eq!(collect(&m2, &only3), Some((vec![4], vec![3])));
        // The searcher showed doc 0 of segment 2, which the merge dropped: no view.
        let all: HashMap<u64, Option<&LiveDocs>> = [(1, None), (2, None)].into_iter().collect();
        assert_eq!(collect(&m1, &all), None);
        // A reorder of the concatenation (index sort) maps every doc.
        let sorted = MergeOrigin { sources: vec![src(1, 2, &[], 0, None), src(3, 1, &[], 2, None)], map: Some(search_codec::DocMap::from_new_to_old(vec![2, 0, 1], 3).unwrap()) };
        let both: HashMap<u64, Option<&LiveDocs>> = [(1, None), (3, None)].into_iter().collect();
        assert_eq!(collect(&sorted, &both), Some((vec![0, 1, 2], vec![1, 3])));
        let mut d = Vec::new();
        assert!(sorted.shown_docs(&[(3, None)].into_iter().collect(), &mut HashSet::new(), &mut |x| {
            d.push(x);
            true
        }));
        assert_eq!(d, vec![0], "old doc 2 (segment 3's) is new doc 0");
    }
}
