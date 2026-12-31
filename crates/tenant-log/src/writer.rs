//! The node's log: what it holds of its open tenants, and the uploads.

use crate::manifest::{Kept, Manifest, Piece, Place, now_ms, put_json};
use crate::reader::LogReader;
use crate::segment::{self, Batch, Entry, Fence, Index, Note};
use crate::tenant::Shared;
use crate::tuning::{HashMap, Moment, tuning};
use crate::{Error, LogConfig, Lsn, MAX_FRAME, Result, Stats, count};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use parking_lot::Mutex;
use pg_storage::Objects;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::time::Instant;

/// Stored frames kept in memory for all tenants, so that a flush or a close, which moves them to objects of the tenant's own, doesn't
/// read them back.
const KEEP: usize = 64 << 20;
/// Of pieces up to this size only: each spares a request, and one of megabytes would take the room of hundreds.
const KEEP_EACH: usize = 64 << 10;

/// The node's log. One a process, shared by the products. Does nothing while nothing is appended.
pub struct Log {
    /// The first part of the names of this process's logs.
    node: String,
    objects: Objects,
    counters: Arc<count::Counters>,
    pub(crate) sizes: Arc<count::Sizes>,
    cfg: LogConfig,
    runtime: tokio::runtime::Handle,
    inner: Mutex<Inner>,
    /// The uploader needn't wait for the gap to be over.
    kick: Notify,
    /// Something was resolved.
    room: Notify,
    window: Arc<Semaphore>,
    kept: Arc<AtomicUsize>,
    readers: Mutex<HashMap<String, Weak<LogReader>>>,
    opening: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// No two logs have the same name, so no number in one is ever used twice.
fn new_name(node: &str) -> Arc<str> {
    format!("{node}.{:016x}", (tuning().random)()).into()
}

#[derive(Default)]
struct Inner {
    /// The log that is written to now ([`Inner::turn_over`]).
    name: Arc<str>,
    tenants: HashMap<Arc<str>, Local>,
    /// Opens so far.
    handles: u64,
    /// Frames that wait for an upload, by tenant, in batches of a quarter of a segment at most.
    pending: HashMap<Arc<str>, VecDeque<Batch<Vec<u8>>>>,
    /// The tenants of `pending`, whose turn is first first.
    turns: VecDeque<Arc<str>>,
    pending_bytes: usize,
    /// Entries without frames for the next segment there is ([`Log::naming`]), by tenant. Gone with
    /// a manifest that names no log: that segment may be long in coming.
    naming: HashMap<Arc<str>, Vec<Batch>>,
    notes: Vec<Note>,
    /// Who waits for `notes`.
    noting: Vec<oneshot::Sender<()>>,
    /// Bytes of frames not stored: waiting, pending, and in slots.
    unstored: usize,
    /// Segments being uploaded, in order.
    slots: VecDeque<Slot>,
    /// The number of the last segment started, in this log and of all.
    seq: u64,
    started: u64,
    uploading: bool,
    urgent: bool,
    last_start: Option<Instant>,
    /// When the last upload began that was stored, or since when all who write here named the log. No
    /// fence after it can have come and gone yet ([`Inner::wake`]).
    proved: Option<Moment>,
    budget: Option<Budget>,
    /// Which upload was the last with frames ([`Slot::nth`]), and how many of its tenants haven't come back with
    /// more. Whoever waits for each commit does so at once.
    round: u64,
    away: usize,
    /// What the segments since the last index hold.
    block: HashMap<Arc<str>, Vec<(u64, Entry)>>,
    block_fences: Vec<(u64, Fence)>,
    block_notes: Vec<Note>,
    indexes: VecDeque<(Arc<str>, u64, Index)>,
    indexing: bool,
}

/// An open tenant.
struct Local {
    handle: u64,
    /// Its owner's number as far as this process knows: this one's, once it has written.
    epoch: u64,
    /// The stored manifest names this log: frames go there. Otherwise they go into the manifest.
    logged: bool,
    /// Frames for the manifest.
    waiting: VecDeque<Batch<Vec<u8>>>,
    /// [`Shared::commit`] is at work.
    committing: bool,
    /// The stored manifest names no log and has every frame.
    clean: bool,
    /// The segment it names it from, and whom to ask for a later one.
    after: Option<u64>,
    shared: Weak<Shared>,
    /// The last frame on its way into the manifest, and since when.
    trying: Lsn,
    asked: Option<Moment>,
    budget: Option<Budget>,
    /// The upload it was in last, until it comes back.
    round: u64,
    next: Lsn,
    /// When its last frame was appended, for the frame and for [`Log::leave`].
    ms: i64,
    appended: Option<Instant>,
    status: watch::Sender<Status>,
    /// Stored since the manifest was written, in order.
    fresh: Vec<Piece>,
    /// Stored, but not a frame before them (that one's segment met a fence, it goes up again).
    early: BTreeMap<Lsn, Piece>,
    /// The last frame and the size of every piece the state doesn't cover.
    backlog: VecDeque<(Lsn, u64)>,
}

/// Uploads that may go before `min_gap` is over. It fills up by one every `min_gap`, and every
/// upload takes one, so over any time there are no more than one every `min_gap` and what it holds.
/// It's None while full: whoever is quiet has nothing to remember.
#[derive(Clone, Copy)]
struct Budget {
    left: f64,
    at: Instant,
}

impl Budget {
    fn left(of: Option<Self>, most: f64, gap: Duration, now: Instant) -> f64 {
        of.map_or(most, |b| (b.left + now.duration_since(b.at).as_secs_f64() / gap.as_secs_f64().max(1e-9)).min(most))
    }

    fn take(of: &mut Option<Self>, most: f64, gap: Duration, now: Instant) {
        *of = Some(Self { left: (Self::left(*of, most, gap, now) - 1.0).max(0.0), at: now });
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Status {
    pub durable: Lsn,
    pub gone: bool,
    /// Once it's gone: the last frame that may be stored without this process knowing.
    pub maybe: Lsn,
}

/// What goes into one segment.
pub(crate) struct Load {
    batches: Vec<Batch>,
    notes: Vec<Note>,
}

struct Slot {
    log: Arc<str>,
    seq: u64,
    /// Its place among all this process started.
    nth: u64,
    outcome: Option<Outcome>,
    began: Moment,
    ended: Option<Moment>,
    load: Arc<Load>,
    noting: Vec<oneshot::Sender<()>>,
    permit: OwnedSemaphorePermit,
}

/// A segment to be uploaded.
struct Job {
    log: Arc<str>,
    seq: u64,
    load: Arc<Load>,
}

enum Outcome {
    Stored(Vec<Entry>),
    /// Other nodes took these tenants over.
    Fenced(Vec<Fence>),
    /// Another writer has a log of this name, which can't happen, or storage hasn't answered for so
    /// long that garbage collection may have given up on what the segment says.
    Lost,
}

impl Log {
    /// `node` names this node's logs; each process writes a new one (`<node>.<random>`).
    pub async fn start(node: &str, objects: Objects, cfg: LogConfig) -> Result<Arc<Log>> {
        if node.is_empty() || node.len() > 128 || !node.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return Err(Error::Storage(anyhow::anyhow!("{node:?} can't name a node's log")));
        }
        let counters = Arc::new(count::Counters::default());
        let layer = counters.clone();
        let sizes = Arc::<count::Sizes>::default();
        let seen = sizes.clone();
        Ok(Arc::new(Log {
            node: node.into(),
            objects: objects.wrap(|inner| Arc::new(count::Counted { inner, counters: layer, sizes: seen })),
            counters,
            sizes,
            cfg,
            runtime: tokio::runtime::Handle::current(),
            inner: Mutex::new(Inner { name: new_name(node), proved: Some(Moment::now()), ..Default::default() }),
            kick: Notify::new(),
            room: Notify::new(),
            window: Arc::new(Semaphore::new(tuning().window)),
            kept: Default::default(),
            readers: Default::default(),
            opening: Default::default(),
        }))
    }

    /// Object storage. What the products ask of it here is in [`Log::stats`] too.
    pub fn objects(&self) -> &Objects {
        &self.objects
    }

    pub fn stats(&self) -> Stats {
        self.counters.stats()
    }

    /// How long the oldest write that waits for object storage has been waiting. Some milliseconds are
    /// ordinary; from about ten seconds on this node can't store commits. For health checks and alarms.
    pub fn waiting_for(&self) -> Option<Duration> {
        let i = self.inner.lock();
        let commits = i.tenants.values().filter_map(|l| l.asked);
        i.slots.front().map(|s| s.began).into_iter().chain(commits).map(Moment::elapsed).max()
    }

    /// Everything appended so far is stored when this returns (shutdown).
    pub async fn flush(&self) -> Result<()> {
        let waiting: Vec<_> = {
            let mut i = self.inner.lock();
            i.urgent = i.waits();
            i.tenants.values().filter(|l| l.status.borrow().durable + 1 < l.next).map(|l| (l.next - 1, l.status.subscribe())).collect()
        };
        self.kick.notify_one();
        for (lsn, mut status) in waiting {
            // One that was taken over has nothing left to store.
            let _ = status.wait_for(|s| s.durable >= lsn || s.gone).await;
        }
        self.when(|i| i.notes.is_empty()).await;
        let last = self.started();
        self.resolved(last).await;
        Ok(())
    }

    /// The log that is written to now.
    pub(crate) fn name(&self) -> Arc<str> {
        self.inner.lock().name.clone()
    }

    pub(crate) fn config(&self) -> &LogConfig {
        &self.cfg
    }

    pub(crate) fn reader(&self, log: &str) -> Arc<LogReader> {
        let mut readers = self.readers.lock();
        if let Some(r) = readers.get(log).and_then(Weak::upgrade) {
            return r;
        }
        readers.retain(|_, r| r.strong_count() > 0);
        let r = Arc::new(LogReader::new(self.objects.clone(), log));
        readers.insert(log.into(), Arc::downgrade(&r));
        r
    }

    pub(crate) fn turn(self: &Arc<Self>, id: &str) -> Turn {
        let lock = self.opening.lock().entry(id.into()).or_default().clone();
        Turn { log: self.clone(), id: id.into(), lock }
    }

    /// An open of `id` begins, with the manifest `m`: its handle.
    pub(crate) fn opened(&self, id: &Arc<str>, m: &Manifest) -> (u64, watch::Receiver<Status>) {
        let (status, rx) = watch::channel(Status { durable: m.end(), gone: false, maybe: 0 });
        let mut i = self.inner.lock();
        i.gone(id, false);
        i.handles += 1;
        let local = Local {
            handle: i.handles,
            epoch: m.epoch,
            logged: false,
            waiting: VecDeque::new(),
            committing: false,
            clean: m.run.is_none(),
            after: None,
            shared: Weak::new(),
            trying: 0,
            asked: None,
            budget: None,
            round: 0,
            next: m.end() + 1,
            ms: m.end_ms(),
            appended: None,
            status,
            fresh: Vec::new(),
            early: BTreeMap::new(),
            backlog: m.pieces.iter().filter(|p| p.last > m.state.covered).map(|p| (p.last, p.bytes)).collect(),
        };
        i.tenants.insert(id.clone(), local);
        (i.handles, rx)
    }

    /// How many segments were started.
    pub(crate) fn started(&self) -> u64 {
        self.inner.lock().started
    }

    /// The open of a tenant that [`Log::opened`] was for.
    pub(crate) fn known_as(&self, shared: &Arc<Shared>) {
        if let Ok(l) = self.inner.lock().local(&shared.id, shared.handle) {
            l.shared = Arc::downgrade(shared);
        }
    }

    pub(crate) fn has(&self, id: &str, handle: u64) -> bool {
        self.inner.lock().local(id, handle).is_ok()
    }

    /// Forget the tenant, or only that open of it.
    pub(crate) fn evict(&self, id: &str, handle: Option<u64>) {
        let mut i = self.inner.lock();
        if handle.is_none_or(|h| i.local(id, h).is_ok()) {
            i.gone(id, false);
        }
        drop(i);
        self.room.notify_waiters();
    }

    /// This log and the last segment started. The tenant's manifest is about to name it from there on: the
    /// next segment, if there ever is one, says so, for garbage collection to know the tenant
    /// before it judges any segment after that number.
    pub(crate) fn naming(&self, id: &str, handle: u64, epoch: u64) -> Result<(Arc<str>, u64)> {
        let mut i = self.inner.lock();
        i.wake(&self.node, self.cfg.quarantine);
        i.local(id, handle)?;
        let of: Arc<str> = id.into();
        i.naming.entry(of.clone()).or_default().push(Batch { id: of, handle, epoch, first: 1, last: 0, ms: 0, raw: Bytes::new() });
        Ok((i.name.clone(), i.seq))
    }

    /// Stop writing the tenant's frames to the log, unless some are on their way there or the last came less than `quiet` ago: the
    /// next would wait until the manifest is stored that this is for.
    pub(crate) fn leave(&self, id: &str, handle: u64, quiet: Duration) -> Result<bool> {
        let mut i = self.inner.lock();
        let l = i.local(id, handle)?;
        l.logged &= l.status.borrow().durable + 1 < l.next || l.appended.is_some_and(|t| t.elapsed() < quiet);
        Ok(!l.logged)
    }

    /// The pieces stored in the log since the manifest was written, and whether there are more after
    /// a frame that isn't stored.
    pub(crate) fn fresh(&self, id: &str, handle: u64) -> Result<(Vec<Piece>, bool)> {
        let mut i = self.inner.lock();
        let l = i.local(id, handle)?;
        Ok((l.fresh.clone(), !l.early.is_empty()))
    }

    /// The same of whichever open of the tenant writes to the log as its owner number `epoch`.
    pub(crate) fn fresh_of(&self, id: &str, epoch: u64) -> Option<Vec<Piece>> {
        let i = self.inner.lock();
        i.tenants.get(id).filter(|l| l.logged && l.epoch == epoch).map(|l| l.fresh.clone())
    }

    /// The tenant's manifest is `m` now.
    pub(crate) fn wrote(&self, id: &str, handle: u64, m: &Manifest) {
        let mut i = self.inner.lock();
        let name = i.name.clone();
        let Ok(l) = i.local(id, handle) else { return };
        l.epoch = m.epoch;
        l.clean = m.run.is_none();
        l.after = m.run.as_ref().filter(|r| *r.log == *name).map(|r| r.after);
        l.fresh.retain(|p| p.last > m.end());
        while l.backlog.front().is_some_and(|(last, _)| *last <= m.state.covered) {
            l.backlog.pop_front();
        }
        if l.clean {
            // The log needn't lead anyone to its frames any more.
            i.block.remove(id);
            i.naming.remove(id);
            shrink(&mut i.block);
            shrink(&mut i.naming);
        }
    }

    /// Frames for the manifest. None: there are no more for now.
    pub(crate) fn waiting(&self, id: &str, handle: u64) -> Option<Vec<Batch>> {
        let mut i = self.inner.lock();
        let l = i.local(id, handle).ok()?;
        let batches: Vec<Batch> = std::mem::take(&mut l.waiting).into_iter().map(Batch::freeze).collect();
        l.committing = !batches.is_empty();
        l.trying = batches.last().map_or(0, |b| b.last);
        l.asked = (!batches.is_empty()).then(Moment::now);
        i.unstored -= batches.iter().map(|b| b.raw.len()).sum::<usize>();
        (!batches.is_empty()).then_some(batches)
    }

    /// The manifest is `m` now: `batches` are in it, or can go to the log it names.
    pub(crate) fn committed(self: &Arc<Self>, id: &Arc<str>, handle: u64, batches: Vec<Batch>, m: &Manifest) {
        let mut guard = self.inner.lock();
        let i = &mut *guard;
        let name = i.name.clone();
        let Ok(l) = i.local(id, handle) else { return };
        // (If the log was given up meanwhile, the next commit names the new one.)
        l.logged = m.run.as_ref().is_some_and(|r| *r.log == *name);
        (l.trying, l.asked) = (0, None);
        let mut queue = VecDeque::new();
        let last = batches.last().map_or(0, |b| b.last);
        if m.end() >= last {
            l.backlog.push_back((last, batches.iter().map(|b| b.raw.len() as u64).sum()));
            l.status.send_modify(|s| s.durable = last);
        } else {
            queue.extend(batches.into_iter().map(|b| Batch { id: b.id, handle, epoch: m.epoch, first: b.first, last: b.last, ms: b.ms, raw: Vec::from(b.raw) }));
        }
        let added = queue.iter().map(|b| b.raw.len()).sum::<usize>();
        if !l.logged {
            // Neither here nor there: once more.
            for b in std::mem::take(&mut queue).into_iter().rev() {
                l.waiting.push_front(b);
            }
        } else {
            queue.extend(std::mem::take(&mut l.waiting).into_iter().map(|b| Batch { epoch: m.epoch, ..b }));
        }
        i.unstored += added;
        i.pending_bytes += queue.iter().map(|b| b.raw.len()).sum::<usize>();
        if !queue.is_empty() {
            i.queue(id).append(&mut queue);
        }
        self.stir(i);
        drop(guard);
        self.room.notify_waiters();
    }

    /// The tenant is lost, but what became of its last commit is known: the next owner has all frames
    /// up to `had`, or none of those that were on their way into the manifest.
    pub(crate) fn known(&self, id: &str, handle: u64, had: Option<Lsn>) {
        if let Ok(l) = self.inner.lock().local(id, handle) {
            l.trying = 0;
            l.status.send_modify(|s| s.durable = s.durable.max(had.unwrap_or(0)));
        }
    }

    /// Tell garbage collection, in the next segment. The answer comes when that is stored.
    pub(crate) fn note(self: &Arc<Self>, note: Note) -> oneshot::Receiver<()> {
        let (heard, rx) = oneshot::channel();
        let mut i = self.inner.lock();
        i.notes.push(note);
        i.noting.push(heard);
        self.stir(&mut i);
        rx
    }

    /// See that what waits is uploaded.
    fn stir(self: &Arc<Self>, i: &mut Inner) {
        if !i.waits() {
            return;
        }
        i.wake(&self.node, self.cfg.quarantine);
        if !std::mem::replace(&mut i.uploading, true) {
            self.runtime.spawn(self.clone().upload_pending());
        } else if i.pending_bytes >= self.cfg.flush_bytes || i.all_back(self.cfg.min_gap) {
            self.kick.notify_one();
        }
    }

    pub(crate) fn append(shared: &Arc<Shared>, parts: &[&[u8]]) -> Result<Lsn> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        if len > MAX_FRAME {
            return Err(Error::Storage(anyhow::anyhow!("a frame of {len} bytes: the most is {MAX_FRAME}")));
        }
        let log = &shared.log;
        let mut guard = log.inner.lock();
        let i = &mut *guard;
        i.wake(&log.node, log.cfg.quarantine);
        let l = i.local(&shared.id, shared.handle)?;
        let lsn = l.next;
        l.next += 1;
        l.ms = l.ms.max(now_ms());
        l.appended = Some(Instant::now());
        let (ms, epoch, logged) = (l.ms, l.epoch, l.logged);
        let of = if logged {
            i.queue(&shared.id)
        } else {
            if !std::mem::replace(&mut l.committing, true) {
                log.runtime.spawn(shared.clone().commit());
            }
            &mut l.waiting
        };
        if of.back().is_none_or(|b| b.raw.len() >= log.cfg.flush_bytes / 4) {
            of.push_back(Batch { id: shared.id.clone(), handle: shared.handle, epoch, first: lsn, last: lsn, ms, raw: Vec::new() });
        }
        let b = of.back_mut().expect("just added");
        segment::put_frame(&mut b.raw, ms, len, parts);
        (b.last, b.ms) = (lsn, ms);
        i.unstored += 12 + len;
        if logged {
            i.pending_bytes += 12 + len;
            log.stir(i);
        }
        Ok(lsn)
    }

    pub(crate) async fn ready(&self) {
        self.when(|i| i.unstored <= self.cfg.max_pending_bytes).await
    }

    /// The last frame appended.
    pub(crate) fn appended(&self, id: &str, handle: u64) -> Result<Lsn> {
        Ok(self.inner.lock().local(id, handle)?.next - 1)
    }

    pub(crate) fn backlog(&self, id: &str, handle: u64) -> (u64, usize) {
        self.inner.lock().local(id, handle).map_or((0, 0), |l| (l.backlog.iter().map(|b| b.1).sum(), l.backlog.len()))
    }

    /// Whether the stored manifest has everything, and nothing leads from it into a log.
    pub(crate) fn clean(&self, id: &str, handle: u64) -> bool {
        self.inner.lock().local(id, handle).is_ok_and(|l| l.clean && l.status.borrow().durable + 1 == l.next)
    }

    /// Wait until every segment up to the `nth` started is stored, or was refused.
    pub(crate) async fn resolved(&self, nth: u64) {
        self.when(|i| i.slots.front().is_none_or(|s| s.nth > nth)).await
    }

    async fn when(&self, done: impl Fn(&Inner) -> bool) {
        loop {
            let room = self.room.notified();
            tokio::pin!(room);
            room.as_mut().enable();
            if done(&self.inner.lock()) {
                return;
            }
            room.await;
        }
    }

    /// Runs while frames wait: one segment for all there are, `min_gap` after the last at the
    /// earliest, or as soon as nobody else is to be expected ([`Inner::all_back`]). If there are many the next doesn't wait, and the tenants take turns: who loads much
    /// holds nobody else up by more than what is on its way.
    async fn upload_pending(self: Arc<Self>) {
        loop {
            // Those who append at this very moment come along.
            tokio::task::yield_now().await;
            let wait = {
                let mut i = self.inner.lock();
                if !i.waits() {
                    i.uploading = false;
                    i.urgent = false;
                    return;
                }
                let due = i.last_start.map(|t| t + self.cfg.min_gap).filter(|t| *t > Instant::now());
                due.filter(|_| !i.urgent && i.pending_bytes < self.cfg.flush_bytes && !i.all_back(self.cfg.min_gap))
            };
            if let Some(due) = wait {
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(due) => {}
                    _ = self.kick.notified() => {}
                }
                continue;
            }
            let permit = self.window.clone().acquire_owned().await.expect("never closed");
            let job = {
                let mut i = self.inner.lock();
                let load = i.take(self.cfg.flush_bytes);
                if load.batches.is_empty() && load.notes.is_empty() {
                    continue;
                }
                i.urgent &= !i.pending.is_empty();
                i.last_start = Some(Instant::now());
                let noting = std::mem::take(&mut i.noting);
                let launched = i.launch(load, noting, permit);
                i.pay(&launched.load, self.cfg.min_gap);
                launched
            };
            tokio::spawn(self.clone().upload(job));
        }
    }

    /// Send a request to write `len` bytes. If it takes long it gets company: writes here are
    /// conditional and of the same bytes, so it doesn't matter which one arrives first, or that both do.
    pub(crate) async fn twice<T, F: Future<Output = anyhow::Result<T>>>(&self, len: usize, send: impl Fn() -> F) -> anyhow::Result<T> {
        let patience = tuning().patience + Duration::from_micros(len as u64 / 20);
        let mut sent = FuturesUnordered::from_iter([send()]);
        loop {
            let answer = match tokio::time::timeout(patience, sent.next()).await {
                Ok(a) => a.expect("one is on its way"),
                Err(_) if sent.len() == 1 => {
                    sent.push(send());
                    continue;
                }
                Err(_) => sent.next().await.expect("two are on their way"),
            };
            if answer.is_ok() || sent.is_empty() {
                return answer;
            }
        }
    }

    /// Store a segment. It has its number until storage says what's there: the same bytes are sent
    /// again after an error, which may have been one of the answer only.
    async fn upload(self: Arc<Self>, Job { log, seq, load }: Job) {
        let bytes: usize = load.batches.iter().map(|b| b.raw.len()).sum();
        let of = load.clone();
        let encoded = if bytes > 256 << 10 { tokio::task::spawn_blocking(move || segment::encode(&of.batches, &of.notes)).await.expect("encoding a segment") } else { segment::encode(&of.batches, &of.notes) };
        let (data, entries) = encoded.expect("compressing into memory");
        let key = segment::segment_key(&log, seq);
        let (mut wait, began) = (Duration::from_millis(50), Moment::now());
        let outcome = loop {
            let failed = match self.twice(data.len(), || self.objects.put_new(&key, data.clone())).await {
                Ok(Some(_)) => break Outcome::Stored(entries),
                Ok(None) => match self.objects.get(&key).await {
                    // Its own: it was sent twice.
                    Ok(Some(there)) if there == data => break Outcome::Stored(entries),
                    Ok(Some(there)) => match segment::decode_header(&there) {
                        Ok(Ok(h)) if h.entries.is_empty() && !h.fences.is_empty() => break Outcome::Fenced(h.fences),
                        _ => {
                            tracing::error!(key, "another writer has this log");
                            break Outcome::Lost;
                        }
                    },
                    Ok(None) => anyhow::anyhow!("the object there went away"),
                    Err(e) => e,
                },
                Err(e) => e,
            };
            if !self.cfg.quarantine.is_zero() && began.elapsed() > self.cfg.quarantine / 2 {
                tracing::error!(error = %failed, key, "gave up storing a log segment, and with it all open tenants");
                break Outcome::Lost;
            }
            tracing::warn!(error = %failed, key, "storing a log segment failed, trying again");
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(5));
        };
        let (again, index, old) = {
            let mut i = self.inner.lock();
            if let Some(slot) = i.slots.iter_mut().find(|s| s.seq == seq && s.log == log) {
                (slot.outcome, slot.ended) = (Some(outcome), Some(Moment::now()));
            }
            let again = i.resolve(&self.node, &self.kept, self.cfg.quarantine);
            self.stir(&mut i);
            let old = if i.indexes.is_empty() { Vec::new() } else { i.named_long_ago() };
            let index = !i.indexes.is_empty() && !std::mem::replace(&mut i.indexing, true);
            (again, index, old)
        };
        self.room.notify_waiters();
        for job in again {
            self.clone().spawn_upload(job);
        }
        if index {
            tokio::spawn(self.clone().write_indexes());
        }
        if !old.is_empty() {
            tokio::spawn(async move { futures::stream::iter(old).for_each_concurrent(8, Shared::renew).await });
        }
    }

    /// Outside of `upload` for the compiler's sake: a future can't hold itself.
    fn spawn_upload(self: Arc<Self>, job: Job) {
        let runtime = self.runtime.clone();
        runtime.spawn(self.upload(job));
    }

    /// One after the other: whoever reads a log takes the last index there is for the end of all.
    async fn write_indexes(self: Arc<Self>) {
        let mut wait = Duration::from_millis(50);
        loop {
            let Some((log, end, index)) = ({
                let mut i = self.inner.lock();
                let next = i.indexes.front().cloned();
                i.indexing = next.is_some();
                next
            }) else {
                return;
            };
            match put_json(&self.objects, &segment::index_key(&log, end), &index).await {
                Ok(()) => {
                    wait = Duration::from_millis(50);
                    self.inner.lock().indexes.pop_front();
                }
                Err(e) => {
                    tracing::warn!(error = %e, log = &*log, end, "storing a log index failed, trying again");
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(60));
                }
            }
        }
    }
}

impl Batch<Vec<u8>> {
    fn freeze(self) -> Batch {
        Batch { id: self.id, handle: self.handle, epoch: self.epoch, first: self.first, last: self.last, ms: self.ms, raw: Bytes::from(self.raw) }
    }
}

/// Many that were there at a time leave no room behind that nobody needs.
fn shrink<V>(map: &mut HashMap<Arc<str>, V>) {
    if map.capacity() > 32 && map.len() < map.capacity() / 8 {
        map.shrink_to(map.len() * 2);
    }
}

impl Inner {
    fn local(&mut self, id: &str, handle: u64) -> Result<&mut Local> {
        self.tenants.get_mut(id).filter(|l| l.handle == handle).ok_or_else(|| Error::Fenced(id.into()))
    }

    /// A log that stored nothing for long may have been fenced, and the fence be gone by now (the
    /// crate's documentation, "A fence goes some time").
    fn wake(&mut self, node: &str, quarantine: Duration) {
        let quiet = self.proved.is_none_or(|p| p.elapsed() > quarantine / 4) && self.slots.is_empty() && self.pending.is_empty();
        if quiet && !quarantine.is_zero() {
            self.turn_over(node);
        }
    }

    /// Go on in a new log. The old one is as if its writer had died: nobody ever stores anything there
    /// again, but for fences. Who wrote to it names the new one with its next commit.
    fn turn_over(&mut self, node: &str) {
        (self.name, self.seq, self.proved) = (new_name(node), 0, Some(Moment::now()));
        for l in self.tenants.values_mut() {
            (l.logged, l.after) = (false, None);
        }
        // (What isn't in an index is read from the segments.)
        self.naming = HashMap::default();
        self.block = HashMap::default();
        (self.block_fences, self.block_notes) = Default::default();
    }

    /// Whose manifests name the log from too far back.
    fn named_long_ago(&self) -> Vec<Arc<Shared>> {
        let logged = self.tenants.values().filter(|l| l.after.is_some()).count() as u64;
        let reach = tuning().reach.max(logged / 25) * tuning().block;
        let seq = self.seq;
        let old = self.tenants.values().filter(|l| l.after.is_some_and(|a| a + reach < seq));
        old.filter_map(|l| l.shared.upgrade()).collect()
    }

    /// Something is to be uploaded.
    fn waits(&self) -> bool {
        !self.pending.is_empty() || !self.notes.is_empty()
    }

    /// The tenant's frames that wait for an upload, for one more.
    fn queue(&mut self, id: &Arc<str>) -> &mut VecDeque<Batch<Vec<u8>>> {
        let of = self.pending.entry(id.clone()).or_default();
        if of.is_empty() {
            self.turns.push_back(id.clone());
        }
        if let Some(l) = self.tenants.get_mut(id) {
            self.away -= l.back(self.round);
        }
        of
    }

    /// Whether to go on before `min_gap` is over: everyone who was in the last upload has its answer
    /// and waits with more, so that waiting for others would gather nobody, and the node and one of
    /// those who wait still have uploads to spare. Someone who writes alone goes at the speed of
    /// storage then, and many who write in step do. Those who commit now and then are gathered.
    fn all_back(&self, gap: Duration) -> bool {
        let ((node, tenant), now) = (tuning().burst, Instant::now());
        self.away == 0
            && self.slots.is_empty()
            && Budget::left(self.budget, node, gap, now) >= 1.0
            && self.pending.keys().any(|id| self.tenants.get(id).is_some_and(|l| Budget::left(l.budget, tenant, gap, now) >= 1.0))
    }

    /// An upload starts: it counts for the node and for everyone who is in it.
    fn pay(&mut self, load: &Load, gap: Duration) {
        let ((node, tenant), now) = (tuning().burst, Instant::now());
        Budget::take(&mut self.budget, node, gap, now);
        if load.batches.iter().all(|b| b.last < b.first) {
            return;
        }
        (self.round, self.away) = (self.started, 0);
        for b in &load.batches {
            // Who sends a lot pays more often. It isn't away if it has more waiting already.
            let Some(l) = self.tenants.get_mut(&b.id).filter(|l| b.last >= b.first && l.round != self.round) else { continue };
            Budget::take(&mut l.budget, tenant, gap, now);
            if !self.pending.contains_key(&b.id) {
                l.round = self.round;
                self.away += 1;
            }
        }
    }

    /// The tenant isn't this process's any more. What of it isn't on its way yet stays out of storage.
    /// `fenced`: nothing of it that is on its way to the log counts. (On its way into the manifest it may.)
    fn gone(&mut self, id: &str, fenced: bool) {
        let Some(mut l) = self.tenants.remove(id) else { return };
        self.away -= l.back(self.round);
        let sent = self.slots.iter().flat_map(|s| &s.load.batches).filter(|b| b.handle == l.handle && b.last >= b.first).map(|b| b.last).max();
        // Also what is stored behind a frame that is on its way again.
        let stored = l.early.values().next_back().map(|p| p.last);
        let maybe = l.trying.max(sent.max(stored).filter(|_| !fenced).unwrap_or(0));
        l.status.send_modify(|s| (s.gone, s.maybe) = (true, maybe));
        self.unstored -= l.waiting.iter().map(|b| b.raw.len()).sum::<usize>();
        for b in self.pending.remove(id).into_iter().flatten() {
            self.pending_bytes -= b.raw.len();
            self.unstored -= b.raw.len();
        }
        shrink(&mut self.tenants);
    }

    /// What goes into the next segment: `limit` bytes of frames, or a batch more.
    fn take(&mut self, limit: usize) -> Load {
        let (mut batches, mut bytes) = (Vec::new(), 0);
        while bytes < limit
            && let Some(id) = self.turns.pop_front()
        {
            // Not there: the tenant is gone, or came back and has a later turn.
            let Some(of) = self.pending.get_mut(&id) else { continue };
            batches.extend(of.pop_front().map(Batch::freeze).inspect(|b| bytes += b.raw.len()));
            if of.is_empty() {
                self.pending.remove(&id);
            } else {
                self.turns.push_back(id);
            }
        }
        self.pending_bytes -= bytes;
        if self.pending.is_empty() {
            self.pending = HashMap::default();
            self.turns = VecDeque::new();
        }
        let notes = std::mem::take(&mut self.notes);
        if !batches.is_empty() || !notes.is_empty() {
            batches.extend(std::mem::take(&mut self.naming).into_values().flatten());
        }
        Load { batches, notes }
    }

    fn launch(&mut self, load: Load, noting: Vec<oneshot::Sender<()>>, permit: OwnedSemaphorePermit) -> Job {
        self.seq += 1;
        self.started += 1;
        let load = Arc::new(load);
        self.slots.push_back(Slot { log: self.name.clone(), seq: self.seq, nth: self.started, outcome: None, began: Moment::now(), ended: None, load: load.clone(), noting, permit });
        Job { log: self.name.clone(), seq: self.seq, load }
    }

    /// Take note of the uploads that ended, in order. Returns those to start in their place.
    fn resolve(&mut self, node: &str, kept: &Arc<AtomicUsize>, quarantine: Duration) -> Vec<Job> {
        let mut again = Vec::new();
        while self.slots.front().is_some_and(|s| s.outcome.is_some()) {
            let Slot { log, seq, nth: _, outcome, began, ended, load, noting, permit } = self.slots.pop_front().expect("just seen");
            let mut outcome = outcome.expect("just seen");
            // Started before the log was given up: all who had something in it are gone.
            let current = log == self.name;
            if current && matches!(outcome, Outcome::Stored(_)) {
                if !quarantine.is_zero() && self.proved.zip(ended).is_some_and(|(p, e)| p.until(e) > quarantine / 2) {
                    tracing::error!(log = &*log, seq, "a segment was stored too late to count, and all open tenants are given up");
                    outcome = Outcome::Lost;
                }
                self.proved = Some(began);
            }
            match outcome {
                Outcome::Stored(entries) => {
                    for heard in noting {
                        // Whoever it was may have gone.
                        let _ = heard.send(());
                    }
                    if current {
                        self.block_notes.extend(load.notes.iter().cloned());
                    }
                    for (b, e) in load.batches.iter().zip(entries) {
                        self.unstored -= b.raw.len();
                        if b.last >= b.first
                            && let Ok(l) = self.local(&b.id, b.handle)
                        {
                            let place = Place::Segment { log: log.to_string(), seq, at: e.at };
                            l.stored(Piece { first: b.first, last: b.last, ms: b.ms, bytes: b.raw.len() as u64, place, kept: (b.raw.len() <= KEEP_EACH).then(|| Kept::new(&b.raw, kept, KEEP)).flatten() });
                        }
                        if current {
                            self.block.entry(b.id.clone()).or_default().push((seq, e));
                        }
                    }
                }
                Outcome::Fenced(fences) => {
                    for f in fences {
                        if self.tenants.get(&*f.tenant).is_some_and(|l| l.epoch < f.epoch) {
                            // What it had on its way is behind the fence, for good.
                            self.gone(&f.tenant, true);
                        }
                        if current {
                            self.block_fences.push((seq, f));
                        }
                    }
                    // That a tenant's manifest names this log has to be said even if the tenant is gone.
                    let (mut rest, lost): (Vec<Batch>, Vec<Batch>) = load.batches.iter().cloned().partition(|b| current && b.last < b.first || self.tenants.get(&b.id).is_some_and(|l| l.handle == b.handle));
                    self.unstored -= lost.iter().map(|b| b.raw.len()).sum::<usize>();
                    if !rest.is_empty() || !load.notes.is_empty() {
                        rest.extend(std::mem::take(&mut self.naming).into_values().flatten());
                        again.push(self.launch(Load { batches: rest, notes: load.notes.clone() }, noting, permit));
                    }
                }
                Outcome::Lost => {
                    // What it told garbage collection is as true in a later one.
                    self.notes.extend(load.notes.iter().cloned());
                    self.noting.extend(noting);
                    for b in &load.batches {
                        if let Ok(l) = self.local(&b.id, b.handle) {
                            l.trying = l.trying.max(b.last);
                        }
                    }
                    self.unstored -= load.batches.iter().map(|b| b.raw.len()).sum::<usize>();
                    for id in self.tenants.keys().cloned().collect::<Vec<_>>() {
                        self.gone(&id, false);
                    }
                    // Its number may be free, now or later.
                    if current {
                        self.turn_over(node);
                    }
                }
            }
            if log == self.name && seq % tuning().block == 0 {
                let entries = std::mem::take(&mut self.block).into_values().flatten().collect();
                self.indexes.push_back((log, seq, Index { v: None, entries, fences: std::mem::take(&mut self.block_fences), notes: std::mem::take(&mut self.block_notes) }));
            }
        }
        again
    }
}

impl Local {
    /// It has more, or is gone: 1 if the upload `round` was still waiting for that.
    fn back(&mut self, round: u64) -> usize {
        (std::mem::take(&mut self.round) == round && round > 0) as usize
    }

    fn stored(&mut self, p: Piece) {
        self.early.insert(p.first, p);
        let mut durable = self.status.borrow().durable;
        let before = durable;
        while let Some(p) = self.early.remove(&(durable + 1)) {
            durable = p.last;
            self.backlog.push_back((p.last, p.bytes));
            self.fresh.push(p);
        }
        if durable > before {
            self.status.send_modify(|s| s.durable = durable);
        }
    }
}

/// One open of a tenant at a time in this process.
pub(crate) struct Turn {
    log: Arc<Log>,
    id: String,
    pub lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut opening = self.log.opening.lock();
        // The map's and this one.
        if Arc::strong_count(&self.lock) == 2 {
            opening.remove(&self.id);
            if opening.is_empty() {
                opening.shrink_to_fit();
            }
        }
    }
}
