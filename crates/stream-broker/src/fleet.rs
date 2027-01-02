//! roll streams on the fleet (docs/cloud/README.md; the broker README, "On the fleet"): many
//! nodes, one owner per stream.
//!
//! - **Ownership.** A stream (a tenant's whole Kafka cluster: what SASL tenancy maps a key to)
//!   has one owner node, held through the roll-cluster lease `stream:cluster:<stream id>`. Its
//!   connections, HTTP requests, partitions, coordinators and background work all run there.
//! - **Connections** are accepted by any node. The first request that needs the stream (after
//!   SASL) picks where the connection runs: here if this node owns the stream, else the rest of
//!   the connection is spliced to the owner ([`Splicer`]), with the bytes already read first. An owner that
//!   died is asked after again until there is another; a connection that is there already ends with its node.
//!   While the stream moves, the connection waits (riding out the move) instead of failing.
//! - **Acknowledgements** come from object storage, not the local disk ([`stream_log::LogConfig::remote`]):
//!   the owner writes what its partitions appended to a write-ahead log object every
//!   [`Fleet::linger`] (one object per stream, whatever the number of partitions), records it in
//!   the catalog, and only then moves the high watermarks. `acks=all` (and the HTTP API's
//!   default) waits for that; a consumer never sees a record that isn't in object storage.
//!   Chunks are uploaded as on one node, and the log objects they cover are deleted.
//! - **Fencing.** A new owner bumps the stream's generation in the catalog ([`Store::claim`]);
//!   every catalog write of the stream checks it in the same transaction, and object keys carry
//!   it, so an owner that lost its lease can't acknowledge, index or delete anything.
//! - **Takeover.** The new owner drops whatever it has locally of the stream (its disk is a cache
//!   and may be stale), reads the catalog, replays the write-ahead log after what the chunks
//!   hold (which also rebuilds idempotent-producer and transaction state), recovers the
//!   transaction coordinator, and serves.
//! - **Handoff** (drain, rebalancing): connections close over a moment (clients reconnect to the
//!   same hostname and reach the new owner), requests in flight finish, the write-ahead log is
//!   flushed and partitions uploaded, and only then is the lease released.
//!
//! [`Store::claim`]: crate::store::Store::claim

use crate::broker::{Broker, Partition, Stream, Topic};
use crate::store::{Store, TopicRow, WalRow, is_fenced};
use crate::wal;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use roll_cluster::{Cluster, Guard, Node, Ownership, Route};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tracing::{debug, error, info, warn};

const KEY_PREFIX: &str = "stream:cluster:";
/// How long a connection or request waits for its stream to get an owner that serves it.
pub const RIDE_OUT: Duration = Duration::from_secs(15);
/// Write-ahead log objects are kept this long after chunks cover them: a producer retrying a
/// batch whose acknowledgement a move cut off is still recognised as a duplicate by the next
/// owner, which rebuilds producer state from them.
const WAL_RETAIN: Duration = Duration::from_secs(60);
/// Rows looked at in one go when they're deleted, and how often in a row for a stream.
const GC_ROWS: usize = 500;
const GC_TURNS: usize = 10;
const GC_DELETES: usize = 16;
/// Write-ahead log objects read at a time in a takeover, and how many megabytes of them.
const READS: usize = 32;
const READ_MB: usize = 64;
/// Rows of the catalog read at a time then.
const READ_ROWS: usize = 1000;
/// Unacknowledged bytes a stream may hold before produce is refused (object storage is down).
const MAX_PENDING: usize = 256 << 20;

/// The ownership key of a stream.
pub fn key(stream: &str) -> String {
    format!("{KEY_PREFIX}{stream}")
}

/// The stream an ownership key names.
pub fn stream_of(key: &str) -> Option<&str> {
    key.strip_prefix(KEY_PREFIX)
}

/// A byte stream a connection runs on.
pub trait Io: AsyncRead + AsyncWrite + Send + Unpin + 'static {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin + 'static> Io for T {}

/// What the owner needs to carry on a connection another node accepted.
#[derive(Clone)]
pub struct Hop {
    /// The stream the connection authenticated as.
    pub stream: String,
    /// The key it signed in with, so deleting the key ends the connection on the owner.
    pub key: Option<String>,
    /// The client.
    pub peer: SocketAddr,
    /// The broker address the client was told (the tenant hostname it connected with).
    pub advertised: Option<(String, u16)>,
}

/// Opens a connection to another node for a client's (rolld: `roll_edge::splice`; tests: in process), or fails within some
/// seconds. The owner serves it with [`crate::server::serve_spliced`], and reads there first what the accepting node already
/// read from the client.
pub trait Splicer: Send + Sync + 'static {
    fn connect(&self, to: &Node, hop: Hop) -> BoxFuture<'static, std::io::Result<Box<dyn Io>>>;
}

/// The broker's part in the fleet.
pub struct Fleet {
    pub cluster: Arc<Cluster>,
    pub splicer: Arc<dyn Splicer>,
    /// How long the write-ahead log gathers appends before writing an object: `acks=all`
    /// latency against object-storage requests (one PUT per busy stream per round).
    pub linger: Duration,
    /// How long write-ahead log objects are kept once chunks cover them.
    pub retain: Duration,
    /// Ownership changes, in order, per stream.
    workers: Mutex<HashMap<String, mpsc::UnboundedSender<Ownership>>>,
}

impl Fleet {
    pub fn new(cluster: Arc<Cluster>, splicer: Arc<dyn Splicer>) -> Self {
        Self { cluster, splicer, linger: Duration::from_millis(50), retain: WAL_RETAIN, workers: Mutex::default() }
    }
}

/// Whether this node serves a stream, and under which tenure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Serving {
    No,
    /// Taking it over: partitions may open (to replay), nothing is served yet.
    Recovering { lease: i64 },
    Yes { lease: i64, generation: i64 },
}

/// A stream's tenure on this node (unused on one node).
pub struct Tenure {
    serving: watch::Sender<Serving>,
    /// Partitions with appends the write-ahead log hasn't taken yet.
    dirty: Mutex<Vec<Arc<Partition>>>,
    wake: Notify,
    /// The next write-ahead log sequence number; held while an object is written.
    seq: tokio::sync::Mutex<i64>,
    /// Bytes appended and not yet in the write-ahead log.
    pending: AtomicUsize,
    /// Connections and requests serving the stream.
    active: AtomicUsize,
}

impl Default for Tenure {
    fn default() -> Self {
        Self {
            serving: watch::channel(Serving::No).0,
            dirty: Mutex::default(),
            wake: Notify::new(),
            seq: tokio::sync::Mutex::new(1),
            pending: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
        }
    }
}

impl Tenure {
    pub fn serving(&self) -> Serving {
        *self.serving.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<Serving> {
        self.serving.subscribe()
    }

    pub(crate) fn set(&self, s: Serving) {
        self.serving.send_replace(s);
        self.wake.notify_one();
    }

    /// The stream was deleted here.
    pub(crate) fn set_gone(&self) {
        self.set(Serving::No);
    }

    fn is(&self, generation: i64) -> bool {
        self.generation() == Some(generation)
    }

    /// Under which the stream is served here, everything replayed.
    pub(crate) fn generation(&self) -> Option<i64> {
        match self.serving() {
            Serving::Yes { generation, .. } => Some(generation),
            _ => None,
        }
    }

    /// A partition appended: queue it for the next write-ahead log object.
    pub(crate) fn appended(&self, p: &Arc<Partition>, bytes: usize) {
        self.pending.fetch_add(bytes, Ordering::Relaxed);
        if !p.wal_dirty.swap(true, Ordering::AcqRel) {
            self.dirty.lock().unwrap().push(p.clone());
        }
        self.wake.notify_one();
    }

    /// Whether more appends can be held until object storage takes them.
    pub(crate) fn has_room(&self) -> bool {
        self.pending.load(Ordering::Relaxed) < MAX_PENDING
    }

    fn take_dirty(&self) -> Vec<Arc<Partition>> {
        let ps = std::mem::take(&mut *self.dirty.lock().unwrap());
        for p in &ps {
            p.wal_dirty.store(false, Ordering::Release);
        }
        ps
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
}

/// A connection or request serving a stream on its owner: holds the lease's guard (a handoff
/// waits for it) and counts as active.
pub struct Lease {
    pub guard: Guard,
    stream: Arc<Stream>,
}

impl Lease {
    pub(crate) fn new(guard: Guard, stream: Arc<Stream>) -> Self {
        stream.tenure.active.fetch_add(1, Ordering::AcqRel);
        Self { guard, stream }
    }

    /// Resolves when this node stops serving the stream under the tenure it serves it under
    /// now (it was fenced, or gave the stream up), even if the lease didn't say so.
    pub(crate) fn tenure_ended(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        let mut rx = self.stream.tenure.subscribe();
        async move {
            let now = *rx.borrow();
            let _ = rx.wait_for(|s| *s != now).await;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.stream.tenure.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A stream taken over: its tenure's generation, and its transactions to finish.
type TakenOver = (Arc<Stream>, i64, Vec<(String, String)>);

/// Where a connection or request for a stream runs.
pub enum Routed {
    Local(Lease),
    Forward(Node),
    /// No owner could serve it within [`RIDE_OUT`].
    Unavailable,
}

/// Where a client's connection for a stream goes on.
pub enum Reached {
    Here(Lease),
    /// At its owner, this node: the open connection there, on which nothing was sent yet.
    Owner(Node, Box<dyn Io>),
    /// No owner took it within [`RIDE_OUT`].
    Nowhere,
}

/// Who couldn't reach a stream's owner asks again after so long who that is.
const ASK_AGAIN: Duration = Duration::from_millis(200);

impl Broker {
    pub(crate) fn fleet(&self) -> &Fleet {
        self.fleet.as_ref().expect("on the fleet")
    }

    /// Whether this node may serve (or open partitions of) `stream`: always on one node.
    pub fn serves(&self, stream: &Stream) -> bool {
        self.fleet.is_none() || !matches!(stream.tenure.serving(), Serving::No)
    }

    /// The streams this node serves (every stream on one node): background work runs for these.
    pub fn served_streams(&self) -> Vec<Arc<Stream>> {
        self.streams().into_iter().filter(|s| self.serves(s)).collect()
    }

    /// The owner of `stream` for a client's connection, riding out a move for up to [`RIDE_OUT`]. When the owner died its lease
    /// names it for some seconds more, and it doesn't answer: then this asks again until there is another.
    pub async fn reach_owner(self: &Arc<Self>, stream: &Arc<Stream>, hop: Hop) -> Reached {
        let cluster = &self.fleet().cluster;
        let deadline = Instant::now() + RIDE_OUT;
        loop {
            let node = match self.route_stream_until(stream, deadline).await {
                Routed::Local(lease) => return Reached::Here(lease),
                Routed::Forward(node) => node,
                Routed::Unavailable => return Reached::Nowhere,
            };
            match self.fleet().splicer.connect(&node, hop.clone()).await {
                Ok(owner) => {
                    let owner = cluster.attach(&node.url, owner);
                    return Reached::Owner(node, Box::new(owner));
                }
                Err(e) => debug!(stream = %stream.id, to = %node.id, error = %e, "the stream's owner didn't take a connection; asking again who it is"),
            }
            cluster.forget(&key(&stream.id));
            if Instant::now() + ASK_AGAIN >= deadline {
                return Reached::Nowhere;
            }
            tokio::time::sleep(ASK_AGAIN).await;
        }
    }

    /// Route `stream` to its owner, riding out a move for up to [`RIDE_OUT`].
    pub async fn route_stream(self: &Arc<Self>, stream: &Arc<Stream>) -> Routed {
        self.route_stream_until(stream, Instant::now() + RIDE_OUT).await
    }

    async fn route_stream_until(self: &Arc<Self>, stream: &Arc<Stream>, deadline: Instant) -> Routed {
        let fleet = self.fleet();
        let key = key(&stream.id);
        loop {
            let wait = match fleet.cluster.route_async(&key).await {
                Ok(Route::Local(guard)) => match self.wait_serving(stream, &guard, deadline).await {
                    true => return Routed::Local(Lease::new(guard, stream.clone())),
                    false => Duration::from_millis(50),
                },
                Ok(Route::Forward(node)) => return Routed::Forward(node),
                Ok(Route::Unavailable { retry_after }) => retry_after,
                Err(e) => {
                    debug!(stream = %stream.id, error = %e, "routing a stream failed");
                    Duration::from_millis(250)
                }
            };
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Routed::Unavailable;
            }
            tokio::time::sleep(wait.min(left).min(Duration::from_secs(1))).await;
        }
    }

    /// Wait until this node serves `stream` under the lease of `guard` (its takeover is done).
    /// False if the tenure is another one, `deadline` passes, or the lease is to go: whoever waits
    /// here holds it, and its next owner waits for that.
    pub async fn wait_serving(&self, stream: &Stream, guard: &Guard, deadline: Instant) -> bool {
        let epoch = guard.epoch();
        let mut rx = stream.tenure.subscribe();
        let ok = |s: &Serving| matches!(s, Serving::Yes { lease, .. } if *lease == epoch);
        let done = |s: &Serving| ok(s) || matches!(s, Serving::Yes { lease, .. } | Serving::Recovering { lease } if *lease > epoch);
        tokio::select! {
            biased;
            s = tokio::time::timeout_at(deadline.into(), rx.wait_for(done)) => matches!(s, Ok(Ok(s)) if ok(&s)),
            () = guard.ending() => false,
        }
    }

    /// Follow this node's ownership changes: take streams over and give them up, in order per
    /// stream. Runs for the broker's life.
    pub(crate) async fn follow_ownership(self: Arc<Self>) {
        let mut rx = self.fleet().cluster.subscribe_ownership();
        while let Some(ev) = rx.recv().await {
            let key = match &ev {
                Ownership::Acquired { key, .. } | Ownership::Lost { key } => key,
            };
            let Some(id) = stream_of(key).map(str::to_string) else { continue };
            let mut workers = self.fleet().workers.lock().unwrap();
            let tx = workers.entry(id.clone()).or_insert_with(|| {
                let (tx, rx) = mpsc::unbounded_channel();
                tokio::spawn(self.clone().stream_worker(id.clone(), rx));
                tx
            });
            let _ = tx.send(ev);
        }
    }

    async fn stream_worker(self: Arc<Self>, id: String, mut rx: mpsc::UnboundedReceiver<Ownership>) {
        while let Some(ev) = rx.recv().await {
            match ev {
                Ownership::Acquired { epoch, .. } => self.take_over(&id, epoch).await,
                Ownership::Lost { .. } => self.give_up(&id).await,
            }
        }
    }

    /// Take `id` over under the lease `lease`, retrying while the lease lasts.
    pub async fn take_over(self: &Arc<Self>, id: &str, lease: i64) {
        let k = key(id);
        let mut backoff = Duration::from_millis(100);
        loop {
            if self.fleet().cluster.epoch(&k) != Some(lease) {
                return;
            }
            match self.try_take_over(id, lease).await {
                Ok(Some((s, generation, unfinished))) => {
                    info!(stream = id, generation, "serving the stream here");
                    tokio::spawn(self.clone().wal_writer(s.clone(), generation));
                    if let Some(guard) = self.fleet().cluster.guard(&k) {
                        tokio::spawn(self.clone().hold(s, guard, generation));
                    }
                    // Their markers go through the write-ahead log, which runs now.
                    let b = self.clone();
                    tokio::spawn(async move { b.txns.finish(&b, unfinished).await });
                    return;
                }
                Ok(None) => return,
                Err(e) => {
                    warn!(stream = id, error = %e, "taking the stream over failed; retrying");
                    if let Some(s) = self.stream_cached(id) {
                        s.tenure.set(Serving::No);
                        self.store.end_tenure(id);
                    }
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            }
        }
    }

    async fn try_take_over(self: &Arc<Self>, id: &str, lease: i64) -> anyhow::Result<Option<TakenOver>> {
        let k = key(id);
        let (me, sid) = (self.clone(), id.to_string());
        let (row, topics, generation, rows, remote) = blocking(move || {
            let gone = || Ok((None, vec![], 0, vec![], vec![]));
            let Some(row) = me.store.stream(&sid)? else { return gone() };
            let generation = me.store.claim(&row.id, me.fleet().cluster.node_id())?;
            // From here on nobody else changes what's read.
            let Some(row) = me.store.stream(&row.id)? else { return gone() };
            let topics = me.store.topics_of(&row.id)?;
            let rows = needed_wal(&me.store, &row.id, &topics, me.fleet().retain)?;
            let remote = me.store.partitions_with_chunks(&row.id)?;
            Ok((Some(row), topics, generation, rows, remote))
        })
        .await?;
        let Some(row) = row else {
            // Deleted: nothing to serve, and nobody should take it again.
            self.forget_stream(id);
            self.fleet().cluster.retire(&k);
            return Ok(None);
        };
        let s = self.adopt(row, topics, lease);
        self.wipe_local(&s).await;
        // What the previous owner acknowledged after its last chunks.
        let mut replayed = 0usize;
        let (objects, next) = (rows.len(), rows.last().map_or(1, |r| r.seq + 1));
        let room = Arc::new(Semaphore::new(READ_MB));
        let reads = futures::stream::iter(rows).map(|r| {
            let (b, room) = (self.clone(), room.clone());
            async move {
                // Given back once it's replayed. (Whoever is first in order is first here.)
                let held = room.acquire_many_owned(((r.bytes >> 20) + 1).clamp(1, READ_MB as i64) as u32).await?;
                let data = b.objects.get(&r.key).await?.ok_or_else(|| anyhow::anyhow!("write-ahead log object {} is missing", r.key))?;
                anyhow::Ok((data, held))
            }
        });
        let mut reads = std::pin::pin!(reads.buffered(READS));
        while let Some((data, _held)) = reads.try_next().await? {
            for (topic, index, batch) in wal::decode(&data)? {
                let Some(t) = s.topic_by_id(&topic) else { continue };
                let Some(p) = t.partition(index) else { continue };
                let log = self.log(&t, &p).map_err(|e| anyhow::anyhow!(e.message()))?;
                self.bridge(&t, &p, &log, &batch).await?;
                if log.replay(batch, crate::ids::now_ms())? {
                    replayed += 1;
                }
            }
        }
        // All of it is read, and nobody writes yet: no aborted range goes past the end of its log.
        let (me, st) = (self.clone(), s.clone());
        blocking(move || {
            for (topic, index) in me.store.aborted_past_end(&st.id)? {
                if let Some(t) = st.topic_by_id(&topic)
                    && let Some(p) = t.partition(index)
                {
                    me.log(&t, &p).map_err(|e| anyhow::anyhow!(e.message()))?;
                }
            }
            for t in st.topics() {
                for p in t.partitions() {
                    if let Some(log) = p.loaded() {
                        me.settle_aborted(&t, &p, &log)?;
                    }
                }
            }
            Ok(())
        })
        .await?;
        for (topic, index) in remote {
            if let Some(p) = s.topic_by_id(&topic).and_then(|t| t.partition(index)) {
                p.remote_data.store(true, Ordering::Relaxed);
            }
        }
        let (me, sid) = (self.clone(), s.id.clone());
        let unfinished = blocking(move || me.txns.recover_stream(&me, &sid)).await?;
        *s.tenure.seq.lock().await = next;
        if self.fleet().cluster.epoch(&k) != Some(lease) {
            anyhow::bail!("the lease moved during the takeover");
        }
        // (Requests from before may have asked for some meanwhile.)
        self.groups.drop_stream(&s.id);
        s.tenure.set(Serving::Yes { lease, generation });
        debug!(stream = %s.id, objects, batches = replayed, "replayed the write-ahead log");
        Ok(Some((s, generation, unfinished)))
    }

    /// Stop serving `id`: its lease is gone. Partitions close (waiting requests get
    /// NOT_LEADER_OR_FOLLOWER), coordinator state goes, the local copies are dropped.
    pub async fn give_up(self: &Arc<Self>, id: &str) {
        let Some(s) = self.stream_cached(id) else { return };
        if matches!(s.tenure.serving(), Serving::No) {
            return;
        }
        s.tenure.set(Serving::No);
        self.store.end_tenure(id);
        s.tenure.take_dirty();
        s.tenure.pending.store(0, Ordering::Relaxed);
        self.groups.drop_stream(id);
        self.txns.drop_stream(id);
        self.wipe_local(&s).await;
        info!(stream = id, "no longer serving the stream here");
    }

    /// Another node claimed `s` while this one still holds its lease: stop, and hand the lease
    /// on so whoever should own the stream takes it over properly (with a claim of its own).
    async fn fenced(self: &Arc<Self>, s: &Stream) {
        warn!(stream = %s.id, "another node claimed the stream; stopping and handing the lease on");
        self.give_up(&s.id).await;
        self.fleet().cluster.handoff(&key(&s.id));
    }

    /// Test hook: stop as a killed process would, as far as this broker goes: no stream is
    /// served from now on, and whatever wasn't in the write-ahead log yet is gone.
    #[doc(hidden)]
    pub async fn halt(self: &Arc<Self>) {
        for s in self.served_streams() {
            self.give_up(&s.id).await;
        }
    }

    /// Close every partition of `s` and delete its local files.
    async fn wipe_local(&self, s: &Stream) {
        let mut dirs = vec![];
        for t in s.topics() {
            for p in t.partitions() {
                p.close();
            }
            dirs.push(self.config.topic_dir(&t.id));
        }
        let _ = tokio::task::spawn_blocking(move || {
            for d in dirs {
                let _ = std::fs::remove_dir_all(d);
            }
        })
        .await;
    }

    /// Write what `s`'s partitions appended to the write-ahead log, every [`Fleet::linger`]
    /// while there is any, for as long as this tenure lasts.
    async fn wal_writer(self: Arc<Self>, s: Arc<Stream>, generation: i64) {
        let linger = self.fleet().linger;
        while s.tenure.is(generation) {
            let _ = tokio::time::timeout(Duration::from_secs(1), s.tenure.wake.notified()).await;
            if !s.tenure.is(generation) {
                break;
            }
            // Whatever was refused in the catalog, it's lost: there needn't be anything to write here.
            if self.store.tenure(&s.id) != Some(generation) {
                self.fenced(&s).await;
                break;
            }
            if s.tenure.dirty.lock().unwrap().is_empty() {
                continue;
            }
            tokio::time::sleep(linger).await;
            if let Err(e) = self.flush_wal(&s, generation).await {
                if is_fenced(&e) && s.tenure.is(generation) {
                    self.fenced(&s).await;
                    break;
                }
                warn!(stream = %s.id, error = %e, "writing the write-ahead log failed");
            }
        }
    }

    /// Write one write-ahead log object with everything appended so far, record it, and make it
    /// visible. Returns the batches written. Retries object storage and the catalog while the
    /// tenure lasts; a fenced catalog write ends it.
    pub async fn flush_wal(self: &Arc<Self>, s: &Arc<Stream>, generation: i64) -> anyhow::Result<usize> {
        let mut seq = s.tenure.seq.lock().await;
        let mut takes = vec![];
        for p in s.tenure.take_dirty() {
            if let Some(log) = p.loaded()
                && let Some(t) = log.take_wal()
            {
                s.tenure.pending.fetch_sub(t.bytes.min(s.tenure.pending.load(Ordering::Relaxed)), Ordering::Relaxed);
                takes.push((p, log, t));
            }
        }
        if takes.is_empty() {
            return Ok(0);
        }
        let body = wal::encode(takes.iter().map(|(p, _, t)| (p.topic_id, p.index, &t.batches[..])));
        let row = WalRow {
            seq: *seq,
            key: wal::key(&s.id, generation, *seq),
            ends: takes.iter().map(|(p, _, t)| (p.topic_id, p.index, t.first, t.end)).collect(),
            bytes: body.len() as i64,
            created_at: crate::ids::now_ms(),
        };
        let mut backoff = Duration::from_millis(50);
        while let Err(e) = self.objects.put(&row.key, body.clone()).await {
            if !s.tenure.is(generation) {
                return Err(e);
            }
            warn!(stream = %s.id, error = %e, "writing a write-ahead log object failed; retrying");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(2));
        }
        s.usage.puts.fetch_add(1, Ordering::Relaxed);
        loop {
            let (b, sid, r) = (self.clone(), s.id.clone(), row.clone());
            match blocking(move || b.store.insert_wal(&sid, &r)).await {
                Ok(()) => break,
                Err(e) if is_fenced(&e) || !s.tenure.is(generation) => return Err(e),
                Err(e) => {
                    warn!(stream = %s.id, error = %e, "recording a write-ahead log object failed; retrying");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(2));
                }
            }
        }
        debug!(stream = %s.id, seq = *seq, partitions = takes.len(), bytes = row.bytes, "wrote a write-ahead log object");
        *seq += 1;
        let n = takes.iter().map(|(_, _, t)| t.batches.len()).sum();
        for (_, log, t) in takes {
            log.set_durable(t.end);
        }
        Ok(n)
    }

    /// Hold the tenure's guard: when a handoff starts, wait for the stream's connections and
    /// requests to finish, flush the write-ahead log and upload the partitions, then let go.
    async fn hold(self: Arc<Self>, s: Arc<Stream>, guard: Guard, generation: i64) {
        guard.ending().await;
        let k = key(&s.id);
        if self.fleet().cluster.owns(&k) && s.tenure.is(generation) {
            let started = Instant::now();
            debug!(stream = %s.id, active = s.tenure.active(), "a handoff started; waiting for the stream's connections");
            let deadline = started + self.fleet().cluster.config().handoff_timeout.mul_f32(0.6);
            while s.tenure.active() > 0 && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            loop {
                match self.flush_wal(&s, generation).await {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) => {
                        warn!(stream = %s.id, error = %e, "flushing the write-ahead log before a handoff failed");
                        break;
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
            let _ = tokio::time::timeout(left, self.upload_stream(&s)).await;
            info!(stream = %s.id, took_ms = started.elapsed().as_millis() as u64, "handing the stream off");
        }
        drop(guard);
    }

    /// Compacted chunks may end before the first batch replayed, or within it: what came after them is
    /// gone, and an empty batch has its offsets. The log's own start may be within it as well, then the
    /// log begins with the whole batch ([`stream_log::Log::replay`]). Any other gap means that something
    /// is missing, and is an error.
    async fn bridge(self: &Arc<Self>, t: &Topic, p: &Partition, log: &stream_log::Log, batch: &Bytes) -> anyhow::Result<()> {
        let (from, h) = (log.log_end(), stream_log::batch::parse_header(batch)?);
        let straddles = h.base_offset < from;
        let to = if straddles { h.next_offset() } else { h.base_offset };
        if to <= from {
            return Ok(());
        }
        // (README, "When a takeover fails".)
        let refused = |what: String| Err(anyhow::anyhow!("topic {} ({}), partition {}: {what}", t.name, t.id, p.index));
        if from != log.uploaded_end() {
            return if straddles { Ok(()) } else { refused(format!("offsets {from} to {} are missing within the write-ahead log", to - 1)) };
        }
        let (b, id, index, start) = (self.clone(), t.id, p.index, log.log_start());
        // (Those below the start are gone, though their rows may still be there.)
        let last = blocking(move || b.store.chunks(&id, index)).await?.into_iter().max_by_key(|c| c.last).filter(|c| c.last >= start);
        match last {
            Some(c) if crate::config::is_compacted_key(&c.key) => {}
            Some(_) => return refused(format!("offsets {from} to {} are neither in chunks nor in the write-ahead log", to - 1)),
            None if straddles => return Ok(()),
            // Retention took them, whatever the topic's policy is by now: only that moves the start of a log. Or
            // compaction left nothing at all. (A write-ahead log object goes once chunks have what's in it.)
            None if from > 0 || t.effective().compact => {}
            None => return refused(format!("no chunk is left and the write-ahead log begins at offset {to}")),
        }
        error!(topic = %t.name, partition = p.index, from, to, "compacted chunks end before the write-ahead log goes on; an empty batch fills the gap");
        log.fill(to, crate::ids::now_ms())?;
        Ok(())
    }

    /// Delete write-ahead log objects whose records are all in chunks, or before their log's start
    /// (after [`Fleet::retain`], and never one an open transaction still needs), oldest first.
    pub(crate) async fn gc_wal(self: &Arc<Self>, s: &Arc<Stream>) -> anyhow::Result<usize> {
        let mut all = 0;
        for _ in 0..GC_TURNS {
            let n = self.gc_wal_turn(s).await?;
            all += n;
            if n < GC_ROWS {
                break;
            }
        }
        Ok(all)
    }

    async fn gc_wal_turn(self: &Arc<Self>, s: &Arc<Stream>) -> anyhow::Result<usize> {
        // Only its owner knows what's open, and only once it has taken over.
        let tenure = s.tenure.serving();
        if !matches!(tenure, Serving::Yes { .. }) {
            return Ok(0);
        }
        let (b, id) = (self.clone(), s.id.clone());
        let rows = blocking(move || b.store.wal_after(&id, -1, GC_ROWS)).await?;
        let now = crate::ids::now_ms();
        let mut done = vec![];
        // As the catalog has it, read when it's needed. (The next owner starts from that.)
        let mut ends = None;
        for r in rows {
            if now - r.created_at < self.fleet().retain.as_millis() as i64 {
                break;
            }
            let mut covered = true;
            for (topic, index, _, end) in &r.ends {
                let Some(p) = s.topic_by_id(topic).and_then(|t| t.partition(*index)) else { continue };
                let (stored, open) = match p.loaded() {
                    Some(log) => (log.uploaded_end() >= *end, log.open_txns().iter().any(|(_, first)| first < end)),
                    // Closed partitions are fully uploaded and have no open transactions.
                    None => (false, false),
                };
                if !stored && !open && ends.is_none() {
                    let (b, id) = (self.clone(), s.id.clone());
                    ends = Some(blocking(move || b.store.stored_ends(&id)).await?);
                }
                let recorded = || ends.as_ref().and_then(|e| e.get(&(*topic, *index))).is_some_and(|e| e >= end);
                covered = !open && (stored || recorded());
                if !covered {
                    break;
                }
            }
            if !covered {
                break;
            }
            done.push(r);
        }
        if done.is_empty() || s.tenure.serving() != tenure {
            return Ok(0);
        }
        let (b, id, last) = (self.clone(), s.id.clone(), done[done.len() - 1].seq);
        blocking(move || b.store.delete_wal(&id, last)).await?;
        let n = done.len();
        let deletes = futures::stream::iter(done).map(|r| {
            let b = self.clone();
            async move {
                if let Err(e) = b.objects.delete(&r.key).await {
                    debug!(key = %r.key, error = %e, "deleting a write-ahead log object");
                }
            }
        });
        deletes.buffer_unordered(GC_DELETES).collect::<()>().await;
        Ok(n)
    }
}

/// The write-ahead log a new owner has to read: all of it from the first object on that
/// [`Broker::gc_wal`] would have left. The time counts back from the newest one, however long ago
/// that was: whoever got no answer then sends its batch again now.
fn needed_wal(store: &Store, stream: &str, topics: &[TopicRow], retain: Duration) -> anyhow::Result<Vec<WalRow>> {
    let Some(newest) = store.newest_wal(stream)? else { return Ok(vec![]) };
    let open = store.txns_of(stream)?.into_iter().filter(|t| crate::txn::is_open(&t.state)).map(|t| t.started_at).min();
    let before = open.unwrap_or(i64::MAX).min(newest).saturating_sub(retain.as_millis() as i64);
    let ends = store.stored_ends(stream)?;
    let (mut rows, mut seq) = (vec![], -1);
    loop {
        let page = store.wal_after(stream, seq, READ_ROWS)?;
        let Some(last) = page.last() else { return Ok(rows) };
        seq = last.seq;
        let stored = |r: &WalRow| r.created_at < before && r.ends.iter().all(|(t, p, _, end)| ends.get(&(*t, *p)).is_some_and(|e| e >= end) || topics.iter().all(|x| x.id != *t));
        let skip = if rows.is_empty() { page.iter().take_while(|r| stored(r)).count() } else { 0 };
        rows.extend(page.into_iter().skip(skip));
    }
}

/// Run catalog work off the async workers (it may wait on Postgres).
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| anyhow::anyhow!("catalog task: {e}"))?
}
