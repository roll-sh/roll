//! The node's log: what it holds of its open tenants, and the uploads.

use crate::manifest::{Kept, Manifest, Piece, Place, now_ms, put_json};
use crate::reader::LogReader;
use crate::segment::{self, Batch, Entry, Fence, Index};
use crate::tuning::tuning;
use crate::{Error, LogConfig, Lsn, MAX_FRAME, Result, Stats, count};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use parking_lot::Mutex;
use pg_storage::Objects;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

/// Stored frames kept in memory for all tenants, so that closing one doesn't read them back.
const KEEP: usize = 16 << 20;

/// The node's log. One a process, shared by the products. Does nothing while nothing is appended.
pub struct Log {
    name: String,
    objects: Objects,
    counters: Arc<count::Counters>,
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

#[derive(Default)]
struct Inner {
    tenants: HashMap<Arc<str>, Local>,
    /// Frames that wait for an upload, by tenant, in batches of a quarter of a segment at most.
    pending: HashMap<Arc<str>, VecDeque<Batch<Vec<u8>>>>,
    /// The tenants of `pending`, whose turn is first first.
    turns: VecDeque<Arc<str>>,
    pending_bytes: usize,
    /// Bytes of frames not stored: pending, and in slots.
    unstored: usize,
    /// Segments being uploaded, in order.
    slots: VecDeque<Slot>,
    /// The number of the last segment started.
    seq: u64,
    uploading: bool,
    urgent: bool,
    last_start: Option<Instant>,
    /// What the segments since the last index hold.
    block: HashMap<Arc<str>, Vec<(u64, Entry)>>,
    block_fences: Vec<(u64, Fence)>,
    indexes: VecDeque<(u64, Index)>,
    indexing: bool,
}

/// An open tenant.
struct Local {
    epoch: u64,
    next: Lsn,
    /// When its last frame was appended.
    ms: i64,
    status: watch::Sender<Status>,
    /// Stored since the manifest was written, in order.
    fresh: Vec<Piece>,
    /// Stored, but not a frame before them (that one's segment met a fence, it goes up again).
    early: BTreeMap<Lsn, Piece>,
    /// The last frame and the size of every piece the state doesn't cover.
    backlog: VecDeque<(Lsn, u64)>,
}

#[derive(Clone, Copy, Default)]
struct Status {
    durable: Lsn,
    gone: bool,
}

struct Slot {
    seq: u64,
    outcome: Option<Outcome>,
    batches: Arc<Vec<Batch>>,
    permit: OwnedSemaphorePermit,
}

enum Outcome {
    Stored(Vec<Entry>),
    /// Other nodes took these tenants over.
    Fenced(Vec<Fence>),
    /// Another writer has a log of this name. It can't happen.
    Taken,
}

impl Log {
    /// `node` names this node's logs; each process writes a new one (`<node>.<random>`).
    pub async fn start(node: &str, objects: Objects, cfg: LogConfig) -> Result<Arc<Log>> {
        if node.is_empty() || node.len() > 128 || !node.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return Err(Error::Storage(anyhow::anyhow!("{node:?} can't name a node's log")));
        }
        let counters = Arc::new(count::Counters::default());
        let layer = counters.clone();
        Ok(Arc::new(Log {
            name: format!("{node}.{:016x}", rand::random::<u64>()),
            objects: objects.wrap(|inner| Arc::new(count::Counted { inner, counters: layer })),
            counters,
            cfg,
            runtime: tokio::runtime::Handle::current(),
            inner: Default::default(),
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

    /// Everything appended so far is stored when this returns (shutdown).
    pub async fn flush(&self) -> Result<()> {
        let waiting: Vec<_> = {
            let mut i = self.inner.lock();
            i.urgent = i.pending_bytes > 0;
            i.tenants.values().filter(|l| l.status.borrow().durable + 1 < l.next).map(|l| (l.next - 1, l.status.subscribe())).collect()
        };
        self.kick.notify_one();
        for (lsn, mut status) in waiting {
            // One that was taken over has nothing left to store.
            let _ = status.wait_for(|s| s.durable >= lsn || s.gone).await;
        }
        Ok(())
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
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

    /// From now on this process has `id` as its owner number `epoch`, and no other handle to it.
    /// Also the last segment that can hold frames of an earlier one.
    pub(crate) fn claim(self: &Arc<Self>, id: &str, epoch: u64) -> (Claim, u64) {
        let id: Arc<str> = id.into();
        let (status, rx) = watch::channel(Status::default());
        let mut i = self.inner.lock();
        i.gone(&id, u64::MAX);
        let local = Local { epoch, next: 1, ms: 0, status, fresh: Vec::new(), early: BTreeMap::new(), backlog: VecDeque::new() };
        i.tenants.insert(id.clone(), local);
        (Claim { log: self.clone(), id, epoch, status: rx }, i.seq)
    }

    /// The claim's tenant can append, after the frames of `m`.
    pub(crate) fn opened(&self, claim: &Claim, m: &Manifest) -> Result<()> {
        let mut i = self.inner.lock();
        let l = i.local(&claim.id, claim.epoch)?;
        l.next = m.end() + 1;
        l.ms = m.end_ms();
        l.backlog = m.pieces.iter().filter(|p| p.last > m.state.covered).map(|p| (p.last, p.bytes)).collect();
        l.status.send_modify(|s| s.durable = m.end());
        Ok(())
    }

    /// What the tenant's owner number `epoch`, if it's open here, stored since its manifest.
    pub(crate) fn fresh(&self, id: &str, epoch: u64) -> Option<Vec<Piece>> {
        self.inner.lock().local(id, epoch).ok().map(|l| l.fresh.clone())
    }

    /// Forget the tenant if its epoch is before `epoch`.
    pub(crate) fn evict(&self, id: &str, epoch: u64) {
        self.inner.lock().gone(id, epoch);
        self.room.notify_waiters();
    }

    /// Wait until every segment up to `seq` is stored, or was refused.
    pub(crate) async fn resolved(&self, seq: u64) {
        self.when(|i| i.slots.front().is_none_or(|s| s.seq > seq)).await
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
    /// earliest. If there are many the next doesn't wait, and the tenants take turns: who loads much
    /// holds nobody else up by more than what is on its way.
    async fn upload_pending(self: Arc<Self>) {
        loop {
            // Those who append at this very moment come along.
            tokio::task::yield_now().await;
            let wait = {
                let mut i = self.inner.lock();
                if i.pending.is_empty() {
                    i.uploading = false;
                    i.urgent = false;
                    return;
                }
                let due = i.last_start.map(|t| t + self.cfg.min_gap).filter(|t| *t > Instant::now());
                due.filter(|_| !i.urgent && i.pending_bytes < self.cfg.flush_bytes)
            };
            if let Some(due) = wait {
                tokio::select! {
                    _ = tokio::time::sleep_until(due) => {}
                    _ = self.kick.notified() => {}
                }
                continue;
            }
            let permit = self.window.clone().acquire_owned().await.expect("never closed");
            let (seq, batches) = {
                let mut i = self.inner.lock();
                let batches = i.take(self.cfg.flush_bytes);
                if batches.is_empty() {
                    continue;
                }
                i.urgent &= !i.pending.is_empty();
                i.last_start = Some(Instant::now());
                i.start(batches, permit)
            };
            tokio::spawn(self.clone().upload(seq, batches));
        }
    }

    /// Create `key`, or find what is there instead: `None`. A request that takes long gets company:
    /// the bytes are the same, so it doesn't matter which one arrives first, or that both do.
    async fn put_segment(&self, key: &str, data: &Bytes) -> anyhow::Result<Option<()>> {
        let patience = tuning().patience + Duration::from_micros(data.len() as u64 / 20);
        let mut sent = FuturesUnordered::from_iter([self.objects.put_new(key, data.clone())]);
        loop {
            let answer = match tokio::time::timeout(patience, sent.next()).await {
                Ok(a) => a.expect("one is on its way"),
                Err(_) if sent.len() == 1 => {
                    sent.push(self.objects.put_new(key, data.clone()));
                    continue;
                }
                Err(_) => sent.next().await.expect("two are on their way"),
            };
            if answer.is_ok() || sent.is_empty() {
                return Ok(answer?.map(|_| ()));
            }
        }
    }

    /// Store a segment. It has its number until storage says what's there: the same bytes are sent
    /// again after an error, which may have been one of the answer only.
    async fn upload(self: Arc<Self>, seq: u64, batches: Arc<Vec<Batch>>) {
        let bytes: usize = batches.iter().map(|b| b.raw.len()).sum();
        let of = batches.clone();
        let encoded = if bytes > 256 << 10 { tokio::task::spawn_blocking(move || segment::encode(&of)).await.expect("encoding a segment") } else { segment::encode(&of) };
        let (data, entries) = encoded.expect("compressing into memory");
        let key = segment::segment_key(&self.name, seq);
        let mut wait = Duration::from_millis(50);
        let outcome = loop {
            let failed = match self.put_segment(&key, &data).await {
                Ok(Some(())) => break Outcome::Stored(entries),
                Ok(None) => match self.objects.get(&key).await {
                    Ok(Some(there)) => match segment::decode_header(&there) {
                        Ok(Ok(h)) if h.entries.is_empty() && !h.fences.is_empty() => break Outcome::Fenced(h.fences),
                        _ => {
                            tracing::error!(key, "another writer has this log");
                            break Outcome::Taken;
                        }
                    },
                    Ok(None) => anyhow::anyhow!("the object there went away"),
                    Err(e) => e,
                },
                Err(e) => e,
            };
            tracing::warn!(error = %failed, key, "storing a log segment failed, trying again");
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(Duration::from_secs(5));
        };
        let (again, index) = {
            let mut i = self.inner.lock();
            if let Some(slot) = i.slots.iter_mut().find(|s| s.seq == seq) {
                slot.outcome = Some(outcome);
            }
            let again = i.resolve(&self.name, &self.kept);
            let index = !i.indexes.is_empty() && !std::mem::replace(&mut i.indexing, true);
            (again, index)
        };
        self.room.notify_waiters();
        for (seq, batches) in again {
            self.clone().spawn_upload(seq, batches);
        }
        if index {
            tokio::spawn(self.clone().write_indexes());
        }
    }

    /// Outside of `upload` for the compiler's sake: a future can't hold itself.
    fn spawn_upload(self: Arc<Self>, seq: u64, batches: Arc<Vec<Batch>>) {
        let runtime = self.runtime.clone();
        runtime.spawn(self.upload(seq, batches));
    }

    /// One after the other: whoever reads a log takes the last index there is for the end of all.
    async fn write_indexes(self: Arc<Self>) {
        let mut wait = Duration::from_millis(50);
        loop {
            let Some((end, index)) = ({
                let mut i = self.inner.lock();
                let next = i.indexes.front().cloned();
                i.indexing = next.is_some();
                next
            }) else {
                return;
            };
            match put_json(&self.objects, &segment::index_key(&self.name, end), &index).await {
                Ok(()) => {
                    wait = Duration::from_millis(50);
                    self.inner.lock().indexes.pop_front();
                }
                Err(e) => {
                    tracing::warn!(error = %e, log = self.name, end, "storing a log index failed, trying again");
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(Duration::from_secs(60));
                }
            }
        }
    }
}

impl Batch<Vec<u8>> {
    fn freeze(self) -> Batch {
        Batch { id: self.id, epoch: self.epoch, first: self.first, last: self.last, ms: self.ms, raw: Bytes::from(self.raw) }
    }
}

impl Inner {
    fn local(&mut self, id: &str, epoch: u64) -> Result<&mut Local> {
        self.tenants.get_mut(id).filter(|l| l.epoch == epoch).ok_or_else(|| Error::Fenced(id.into()))
    }

    /// The tenant isn't this process's any more, if its epoch is before `epoch`. What of it isn't
    /// on its way yet stays out of the log.
    fn gone(&mut self, id: &str, epoch: u64) {
        if self.tenants.get(id).is_none_or(|l| l.epoch >= epoch) {
            return;
        }
        let l = self.tenants.remove(id).expect("just seen");
        l.status.send_modify(|s| s.gone = true);
        for b in self.pending.remove(id).into_iter().flatten() {
            self.pending_bytes -= b.raw.len();
            self.unstored -= b.raw.len();
        }
        if self.tenants.capacity() > 1024 && self.tenants.len() < self.tenants.capacity() / 8 {
            self.tenants.shrink_to_fit();
        }
    }

    /// What goes into the next segment: `limit` bytes, or a batch more.
    fn take(&mut self, limit: usize) -> Vec<Batch> {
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
            self.pending = HashMap::new();
            self.turns = VecDeque::new();
        }
        batches
    }

    fn start(&mut self, batches: Vec<Batch>, permit: OwnedSemaphorePermit) -> (u64, Arc<Vec<Batch>>) {
        self.seq += 1;
        let batches = Arc::new(batches);
        self.slots.push_back(Slot { seq: self.seq, outcome: None, batches: batches.clone(), permit });
        (self.seq, batches)
    }

    /// Take note of the uploads that ended, in order. Returns those to start in their place.
    fn resolve(&mut self, log: &str, kept: &Arc<AtomicUsize>) -> Vec<(u64, Arc<Vec<Batch>>)> {
        let mut again = Vec::new();
        while self.slots.front().is_some_and(|s| s.outcome.is_some()) {
            let Slot { seq, outcome, batches, permit } = self.slots.pop_front().expect("just seen");
            match outcome.expect("just seen") {
                Outcome::Stored(entries) => {
                    for (b, e) in batches.iter().zip(entries) {
                        self.unstored -= b.raw.len();
                        if let Ok(l) = self.local(&b.id, b.epoch) {
                            let place = Place::Segment { log: log.into(), seq, at: e.at };
                            l.stored(Piece { first: b.first, last: b.last, ms: b.ms, bytes: b.raw.len() as u64, place, kept: Kept::new(&b.raw, kept, KEEP) });
                        }
                        self.block.entry(b.id.clone()).or_default().push((seq, e));
                    }
                }
                Outcome::Fenced(fences) => {
                    for f in fences {
                        self.gone(&f.tenant, f.epoch);
                        self.block_fences.push((seq, f));
                    }
                    let (rest, lost): (Vec<Batch>, Vec<Batch>) = batches.iter().cloned().partition(|b| self.tenants.get(&b.id).is_some_and(|l| l.epoch == b.epoch));
                    self.unstored -= lost.iter().map(|b| b.raw.len()).sum::<usize>();
                    if !rest.is_empty() {
                        again.push(self.start(rest, permit));
                    }
                }
                Outcome::Taken => {
                    self.unstored -= batches.iter().map(|b| b.raw.len()).sum::<usize>();
                    for id in self.tenants.keys().cloned().collect::<Vec<_>>() {
                        self.gone(&id, u64::MAX);
                    }
                }
            }
            if seq % tuning().block == 0 {
                let entries = std::mem::take(&mut self.block).into_values().flatten().collect();
                self.indexes.push_back((seq, Index { entries, fences: std::mem::take(&mut self.block_fences) }));
            }
        }
        again
    }
}

impl Local {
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

/// This process's hold on a tenant. Dropped, the process forgets the tenant.
pub(crate) struct Claim {
    log: Arc<Log>,
    id: Arc<str>,
    epoch: u64,
    status: watch::Receiver<Status>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.log.evict(&self.id, self.epoch + 1);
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

impl Claim {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn log(&self) -> &Arc<Log> {
        &self.log
    }

    pub fn append(&self, parts: &[&[u8]]) -> Result<Lsn> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        if len > MAX_FRAME {
            return Err(Error::Storage(anyhow::anyhow!("a frame of {len} bytes: the most is {MAX_FRAME}")));
        }
        let mut guard = self.log.inner.lock();
        let i = &mut *guard;
        let l = i.tenants.get_mut(&self.id).filter(|l| l.epoch == self.epoch).ok_or_else(|| Error::Fenced(self.id.to_string()))?;
        let lsn = l.next;
        l.next += 1;
        l.ms = l.ms.max(now_ms());
        let of = i.pending.entry(self.id.clone()).or_default();
        if of.is_empty() {
            i.turns.push_back(self.id.clone());
        }
        if of.back().is_none_or(|b| b.raw.len() >= self.log.cfg.flush_bytes / 4) {
            of.push_back(Batch { id: self.id.clone(), epoch: self.epoch, first: lsn, last: lsn, ms: l.ms, raw: Vec::new() });
        }
        let b = of.back_mut().expect("just added");
        segment::put_frame(&mut b.raw, l.ms, len, parts);
        (b.last, b.ms) = (lsn, l.ms);
        i.pending_bytes += 12 + len;
        i.unstored += 12 + len;
        if !std::mem::replace(&mut i.uploading, true) {
            self.log.runtime.spawn(self.log.clone().upload_pending());
        } else if i.pending_bytes >= self.log.cfg.flush_bytes {
            self.log.kick.notify_one();
        }
        Ok(lsn)
    }

    pub async fn durable(&self, lsn: Lsn) -> Result<()> {
        let mut status = self.status.clone();
        let _ = status.wait_for(|s| s.durable >= lsn || s.gone).await;
        // Stored before the takeover: the new owner has it.
        if status.borrow().durable >= lsn { Ok(()) } else { Err(Error::Fenced(self.id.to_string())) }
    }

    pub async fn ready(&self) -> Result<()> {
        self.log.when(|i| i.unstored <= self.log.cfg.max_pending_bytes).await;
        self.appended().map(|_| ())
    }

    pub async fn fenced(&self) {
        let _ = self.status.clone().wait_for(|s| s.gone).await;
    }

    /// The last frame appended.
    pub fn appended(&self) -> Result<Lsn> {
        Ok(self.log.inner.lock().local(&self.id, self.epoch)?.next - 1)
    }

    /// The pieces stored since the manifest was written, and the segment up to which these are all.
    pub fn fresh(&self) -> Result<(Vec<Piece>, u64)> {
        let mut i = self.log.inner.lock();
        let resolved = i.slots.front().map_or(i.seq, |s| s.seq - 1);
        let l = i.local(&self.id, self.epoch)?;
        let early = l.early.values().filter_map(|p| if let Place::Segment { seq, .. } = p.place { Some(seq - 1) } else { None }).min();
        Ok((l.fresh.clone(), early.map_or(resolved, |e| e.min(resolved))))
    }

    /// The first `fresh` of them are in the manifest now, whose state covers `covered`.
    pub fn written(&self, fresh: usize, covered: Lsn) {
        if let Ok(l) = self.log.inner.lock().local(&self.id, self.epoch) {
            l.fresh.drain(..fresh);
            while l.backlog.front().is_some_and(|(last, _)| *last <= covered) {
                l.backlog.pop_front();
            }
        }
    }

    pub fn backlog(&self) -> (u64, usize) {
        self.log.inner.lock().local(&self.id, self.epoch).map_or((0, 0), |l| (l.backlog.iter().map(|b| b.1).sum(), l.backlog.len()))
    }

    /// Another node owns it.
    pub fn lost(&self) {
        self.log.evict(&self.id, self.epoch + 1);
    }

    /// Its manifest has everything: the log needn't lead anyone to its frames.
    pub fn closed(&self) {
        let mut i = self.log.inner.lock();
        if i.local(&self.id, self.epoch).is_ok() {
            i.gone(&self.id, u64::MAX);
            i.block.remove(&self.id);
            if i.block.is_empty() {
                i.block.shrink_to_fit();
            }
        }
    }
}
