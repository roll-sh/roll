//! A router is what channels on every node hold for a clustered queue. It forwards commands to
//! the queue's actor, wherever it runs: in this process (the node holds the queue's lease) or on
//! another node over RPC. When ownership moves (rebalance, drain, failover) the router retargets
//! and re-registers its consumers, so client connections never notice.
//!
//! Stream queues take the stream protocol's commands too (publishes with deduplication, chunk
//! subscriptions by offset): a subscription moves with the stream from the offset after the last
//! chunk its client was handed, so it sees every entry once, in order, whichever node serves it.

use crate::naming::log_key;
use crate::rpc::{self, Offset, Peer, Push, PushHandler, Reply, Req};
use crate::{Cluster, Decision, OwnedQueue, outcome_code};
use bytes::{Bytes, BytesMut};
use mq_core::cluster::QueueStart;
use mq_core::gate::{Gate, Pass};
use mq_core::pace::Pace;
use mq_core::queue::engine::QueueHost;
use mq_core::queue::letters::Handed;
use mq_core::queue::stream::{Chunk, ChunkSink, ChunkSubscription, Entry, StreamCmd, StreamStats};
use mq_core::queue::*;
use mq_core::{AmqpError, FieldTable, Message};
use parking_lot::Mutex;
use roll_cluster::Guard;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::time::Instant;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

/// Who has a queue, as far as others know. (Without the lease's guard: a handoff would wait for it while
/// this lies in a mailbox.)
pub(crate) enum Found {
    Here,
    There(Arc<Peer>),
    Unknown,
}

pub(crate) enum Ctl {
    /// Ownership may have changed: find the owner again.
    Retarget,
    /// What came of that, for a queue that was served meanwhile.
    Found(Found),
    /// The lease of the tenure `epoch` is moving (a handoff, a drain) or was lost: stop the
    /// actor, then let go of it.
    Release { epoch: i64 },
    /// The router is no longer needed: the queue was deleted cluster-wide (`deleted`, so its
    /// lease goes too), or a new router replaced it.
    Forget { deleted: bool },
    /// The connection to the owner that was found as the `n`th dropped, or the queue has moved on
    /// from there: re-subscribe consumers.
    Resubscribe(u64),
    /// The queue's log has this generation, should it move here.
    Renamed(String),
}

#[derive(Clone)]
pub(crate) enum Target {
    None,
    Local(Arc<OwnedQueue>),
    Remote(Arc<Peer>),
}

/// The router's own view, shared with the cluster (stats, retargeting).
pub(crate) struct RouterRef {
    pub key: String,
    pub handle: Weak<QueueHandle>,
    pub shared: Arc<QueueShared>,
    pub ctl: mpsc::UnboundedSender<Ctl>,
    /// The owner's node, while the queue runs elsewhere.
    pub remote: Mutex<Option<Arc<Peer>>>,
    /// How often in a row that node had no numbers for it.
    pub missing: AtomicU32,
    /// The router has stopped, and its actor too if it ran here.
    pub ended: watch::Sender<bool>,
}

/// Says that a router has ended, also one that was given up while it started.
struct Ended(Arc<RouterRef>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.ended.send_replace(true);
    }
}

impl RouterRef {
    /// That node has no numbers for the queue: it may have moved, and as long as nothing is sent
    /// there, nothing else says so. It may also only not run there yet, so this is looked up less and
    /// less often.
    pub(crate) fn not_there(&self) {
        if (self.missing.fetch_add(1, Ordering::Relaxed) + 1).is_power_of_two() {
            let _ = self.ctl.send(Ctl::Retarget);
        }
    }
}

/// This node's tenure as the queue's owner: the lease's guard (a handoff waits for it), and the
/// task that tells the router when the lease starts moving.
struct Tenure {
    guard: Guard,
    watcher: tokio::task::JoinHandle<()>,
}

impl Drop for Tenure {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

/// One consumer registered through this router.
struct Reg {
    spec: ConsumerSpec,
    me: Weak<QueueHandle>,
    /// Remote subscriptions: deliveries waiting for channel credit, and where to grant more.
    buf: Mutex<VecDeque<Delivery>>,
    sub: Mutex<Option<(u64, Weak<Peer>)>>,
    /// Which owner it's registered with ([`Router::owners`]).
    at: AtomicU64,
    /// The client doesn't want any more: what still comes stays in `buf`, and goes back.
    cancelled: AtomicBool,
    ctl: mpsc::UnboundedSender<Ctl>,
}

const REMOTE_CREDIT: u32 = 64;
/// How long a node may say that a delayed exchange isn't there before another one takes it.
const OLDER_AFTER: Duration = Duration::from_secs(3);
/// Or how often in a row it may have no numbers for it, asked twice a second.
const OLDER_MISSING: u32 = 8;

impl Reg {
    /// Hand buffered deliveries to the channel while it has credit; grant the owner as many.
    fn drain(&self) {
        let mut n = 0;
        loop {
            if self.cancelled.load(Ordering::Acquire) || !self.spec.sink.has_credit() {
                break;
            }
            let Some(d) = self.buf.lock().pop_front() else { break };
            self.spec.sink.deliver(d);
            n += 1;
        }
        if n > 0
            && let Some((sub, peer)) = self.sub.lock().clone()
            && let Some(p) = peer.upgrade()
        {
            p.send(&Req::Credit { sub, n });
        }
    }
}

impl PushHandler for Reg {
    fn push(&self, ev: Push, blobs: Vec<Bytes>) {
        match ev {
            Push::Deliver { seq, redelivered, delivery_count, remaining, .. } => {
                let Some(me) = self.me.upgrade() else { return };
                let Some(mut b) = blobs.into_iter().next() else { return };
                let Ok(msg) = Message::decode(&mut b) else { return };
                let d = Delivery { queue: me, consumer_tag: self.spec.tag.clone(), seq, msg: Arc::new(msg), redelivered, delivery_count, remaining };
                self.buf.lock().push_back(d);
                self.drain();
            }
            Push::Cancelled { .. } => self.spec.sink.cancelled(&self.spec.tag),
            Push::Activated { active, .. } => self.spec.sink.activated(&self.spec.tag, active),
            Push::TimedOut { timeout_ms, .. } => self.spec.sink.timed_out(&self.spec.tag, timeout_ms),
            Push::Moved { .. } => {
                let _ = self.ctl.send(Ctl::Resubscribe(self.at.load(Ordering::Acquire)));
            }
            Push::Chunk { .. } => {}
        }
    }

    fn disconnected(&self) {
        let _ = self.ctl.send(Ctl::Resubscribe(self.at.load(Ordering::Acquire)));
    }
}

/// Sink for consumers of a locally owned queue: names the router in deliveries and stops
/// delivering while the queue is being handed off.
pub(crate) struct LocalSink {
    pub inner: Arc<dyn ConsumerSink>,
    pub me: Weak<QueueHandle>,
    pub paused: Arc<AtomicBool>,
}

impl ConsumerSink for LocalSink {
    fn has_credit(&self) -> bool {
        !self.paused.load(Ordering::Acquire) && self.inner.has_credit()
    }
    fn deliver(&self, mut d: Delivery) {
        if let Some(me) = self.me.upgrade() {
            d.queue = me;
        }
        self.inner.deliver(d);
    }
    fn cancelled(&self, tag: &str) {
        // Paused means the queue is moving: the router re-registers the consumer elsewhere.
        if !self.paused.load(Ordering::Acquire) {
            self.inner.cancelled(tag);
        }
    }
    fn activated(&self, tag: &str, active: bool) {
        self.inner.activated(tag, active);
    }
    fn timed_out(&self, tag: &str, ms: u64) {
        self.inner.timed_out(tag, ms);
    }
}

/// Chunks a stream subscription on another node may have in flight.
const REMOTE_CHUNK_CREDIT: u32 = 8;

/// One stream-protocol subscription registered through this router.
struct ChunkReg {
    /// The client's subscription id (unique in this broker): the actor here knows it by it.
    id: ChannelId,
    conn: ConnId,
    tag: Arc<str>,
    /// Where the client asked to start.
    start: StreamOffset,
    filters: Option<Vec<Bytes>>,
    match_unfiltered: bool,
    properties: FieldTable,
    /// The client's sink.
    sink: Arc<dyn ChunkSink>,
    /// Where reading goes on from after a move: past the last chunk handed to `sink`.
    next: Mutex<Option<u64>>,
    /// Remote subscriptions: chunks waiting for the client's credit, and where to grant more.
    buf: Mutex<VecDeque<Chunk>>,
    sub: Mutex<Option<(u64, Weak<Peer>)>>,
    at: AtomicU64,
    ctl: mpsc::UnboundedSender<Ctl>,
}

impl ChunkReg {
    fn new(s: ChunkSubscription, ctl: mpsc::UnboundedSender<Ctl>) -> Arc<ChunkReg> {
        Arc::new(ChunkReg {
            id: s.id,
            conn: s.conn,
            tag: s.tag,
            start: s.offset,
            filters: s.filters,
            match_unfiltered: s.match_unfiltered,
            properties: s.properties,
            sink: s.sink,
            next: Mutex::new(None),
            buf: Mutex::default(),
            sub: Mutex::default(),
            at: AtomicU64::new(0),
            ctl,
        })
    }

    /// The offset to read from at a (new) owner.
    fn offset(&self) -> StreamOffset {
        self.next.lock().map_or_else(|| self.start.clone(), StreamOffset::Offset)
    }

    /// An owner accepted the subscription, reading from `next`.
    fn started(&self, next: u64) {
        self.next.lock().get_or_insert(next);
    }

    fn hand(&self, chunk: Chunk) {
        *self.next.lock() = Some(chunk.next);
        self.sink.deliver(chunk);
    }

    /// Hand buffered chunks to the client while it has credit; grant the owner as many.
    fn drain(&self) {
        let mut n = 0;
        while self.sink.has_credit() {
            let Some(c) = self.buf.lock().pop_front() else { break };
            self.hand(c);
            n += 1;
        }
        if n > 0
            && let Some((sub, peer)) = self.sub.lock().clone()
            && let Some(p) = peer.upgrade()
        {
            p.send(&Req::Credit { sub, n });
        }
    }
}

impl PushHandler for ChunkReg {
    fn push(&self, ev: Push, blobs: Vec<Bytes>) {
        match ev {
            Push::Chunk { sub, first, next, committed } => {
                // A chunk from a subscription this router has since replaced is read again there.
                if self.sub.lock().as_ref().is_none_or(|(s, _)| *s != sub) {
                    return;
                }
                let Ok(entries) = blobs.into_iter().map(Entry::decode).collect::<Result<Vec<_>, _>>() else { return };
                self.buf.lock().push_back(Chunk { first, entries, committed, next });
                self.drain();
            }
            Push::Cancelled { .. } => self.sink.cancelled(),
            Push::Moved { .. } => {
                let _ = self.ctl.send(Ctl::Resubscribe(self.at.load(Ordering::Acquire)));
            }
            Push::Deliver { .. } | Push::Activated { .. } | Push::TimedOut { .. } => {}
        }
    }

    fn disconnected(&self) {
        let _ = self.ctl.send(Ctl::Resubscribe(self.at.load(Ordering::Acquire)));
    }
}

/// Sink for a stream subscription to a locally owned stream: records how far the client got, and
/// stops delivering while the stream is being handed off.
struct LocalChunkSink {
    reg: Arc<ChunkReg>,
    paused: Arc<AtomicBool>,
}

impl ChunkSink for LocalChunkSink {
    fn has_credit(&self) -> bool {
        !self.paused.load(Ordering::Acquire) && self.reg.sink.has_credit()
    }
    fn max_bytes(&self) -> usize {
        self.reg.sink.max_bytes()
    }
    fn deliver(&self, chunk: Chunk) {
        self.reg.hand(chunk);
    }
    fn cancelled(&self) {
        // Paused means the stream is moving: the router subscribes again where it goes.
        if !self.paused.load(Ordering::Acquire) {
            self.reg.sink.cancelled();
        }
    }
}

/// Numbers for the publishes this router passes on. One keeps its number until it's answered, by which time
/// it's stored or refused, and nobody sends it again.
struct Sent {
    from: u64,
    next: u64,
    open: Arc<Mutex<BTreeSet<u64>>>,
}

struct Open(u64, Arc<Mutex<BTreeSet<u64>>>);

impl Drop for Open {
    fn drop(&mut self) {
        self.1.lock().remove(&self.0);
    }
}

impl Sent {
    fn new() -> Self {
        Sent { from: mq_core::rand_u64(), next: 0, open: Default::default() }
    }

    /// The number of a publish of `len` messages: the one it has, or a new one.
    fn number(&mut self, passed: Option<Box<Passed>>, len: usize, goes_by: impl FnOnce() -> (u64, String)) -> Box<Passed> {
        let mut open = self.open.lock();
        let mut p = passed.unwrap_or_else(|| {
            let n = self.next;
            // (An empty batch has one, too.)
            self.next += len.max(1) as u64;
            open.insert(n);
            let (seen, generation) = goes_by();
            Box::new(Passed { number: Number { from: self.from, n, open: n }, held: Some(Arc::new(Open(n, self.open.clone()))), seen, generation })
        });
        p.number.open = open.first().copied().unwrap_or(p.number.n);
        p
    }
}

/// Host for the local actor: marks the router deleted before the vhost forgets it.
struct RouterHost {
    inner: Arc<dyn QueueHost>,
    shared: Arc<QueueShared>,
    cluster: Weak<Cluster>,
    key: String,
    vhost: String,
}

impl QueueHost for RouterHost {
    fn letter_dropped(&self, exchange: &str, from_queue: &str, why: &str) {
        self.inner.letter_dropped(exchange, from_queue, why);
    }
    fn hand_over(&self, exchange: String, letters: Vec<Handed>, from_queue: String, pass: Pass) {
        self.inner.hand_over(exchange, letters, from_queue, pass);
    }
    fn gate(&self) -> Gate {
        self.inner.gate()
    }
    fn pace(&self) -> Arc<Pace> {
        self.inner.pace()
    }
    fn owns(&self) -> bool {
        self.cluster.upgrade().is_some_and(|c| c.nodes.guard(&self.key).is_some())
    }
    fn seen(&self) -> u64 {
        self.cluster.upgrade().map_or(0, |c| c.seen())
    }
    fn knows(&self, seen: u64) -> bool {
        self.cluster.upgrade().is_some_and(|c| c.knows(&self.vhost, seen))
    }
    fn queue_removed(&self, name: &str) {
        self.shared.deleted.store(true, Ordering::Release);
        self.inner.queue_removed(name);
    }
}

pub(crate) struct Router {
    pub key: String,
    start: QueueStart,
    host: Arc<dyn QueueHost>,
    cluster: Weak<Cluster>,
    me: Weak<QueueHandle>,
    shared: Arc<QueueShared>,
    target: Target,
    sent: Sent,
    /// How many owners on other nodes were found so far, and which node last said it isn't it any more.
    owners: u64,
    left: Option<String>,
    /// A delayed exchange's: since when that node keeps saying so, and when it last did.
    nowhere: Option<(Instant, Instant)>,
    tenure: Option<Tenure>,
    /// A command waits for the queue to be found.
    asked: bool,
    /// The owner is being asked for while the one it had goes on ([`Ctl::Found`]).
    looking: bool,
    regs: HashMap<(ChannelId, Arc<str>), Arc<Reg>>,
    chunk_regs: HashMap<ChannelId, Arc<ChunkReg>>,
    ctl_tx: mpsc::UnboundedSender<Ctl>,
    /// Stream queues: where stream-protocol commands come in (retries go back in here).
    stream_tx: Option<mpsc::Sender<StreamCmd>>,
    rref: Arc<RouterRef>,
    /// The last to go: after the actor.
    _ended: Ended,
}

fn encode_msg(m: &Message) -> Bytes {
    let mut b = BytesMut::with_capacity(m.encoded_len());
    m.encode(&mut b);
    b.freeze()
}

fn table_bytes(t: &FieldTable) -> Bytes {
    let mut b = BytesMut::new();
    t.encode(&mut b);
    b.freeze()
}

impl Router {
    /// Create the router and find (or claim) the owner before returning.
    pub(crate) async fn spawn(cluster: &Arc<Cluster>, key: String, start: QueueStart) -> mq_core::Result<QueueRef> {
        let (tx, rx) = mpsc::channel(4096);
        let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(QueueShared::default());
        let mut handle = QueueHandle::new(start.meta.clone(), start.kind, shared.clone(), tx);
        let (stream_tx, srx) = match start.kind {
            QueueType::Stream => {
                let (stx, srx) = mpsc::channel(4096);
                handle = handle.with_stream(stx.clone());
                (Some(stx), Some(srx))
            }
            _ => (None, None),
        };
        let handle = Arc::new(handle);
        let rref = Arc::new(RouterRef { key: key.clone(), handle: Arc::downgrade(&handle), shared: shared.clone(), ctl: ctl_tx.clone(), remote: Mutex::new(None), missing: AtomicU32::new(0), ended: watch::channel(false).0 });
        let host = start.host.clone();
        let mut r = Router {
            key,
            start,
            host,
            cluster: Arc::downgrade(cluster),
            me: Arc::downgrade(&handle),
            shared,
            target: Target::None,
            sent: Sent::new(),
            owners: 0,
            left: None,
            nowhere: None,
            tenure: None,
            asked: false,
            looking: false,
            regs: HashMap::new(),
            chunk_regs: HashMap::new(),
            ctl_tx,
            stream_tx,
            rref: rref.clone(),
            _ended: Ended(rref.clone()),
        };
        // Registered before it routes: taking the lease announces it (`Acquired`), and the
        // cluster must find the router starting rather than a queue it doesn't know.
        cluster.routers.write().insert(r.key.clone(), rref.clone());
        if let Err(e) = r.resolve(true).await {
            let mut routers = cluster.routers.write();
            if routers.get(&r.key).is_some_and(|x| Arc::ptr_eq(x, &rref)) {
                routers.remove(&r.key);
            }
            return Err(e);
        }
        tokio::spawn(r.run(rx, ctl_rx, srx));
        Ok(handle)
    }

    fn cluster(&self) -> Option<Arc<Cluster>> {
        self.cluster.upgrade()
    }

    /// Find the owner, taking the queue's lease if placement gives it to this node. With
    /// `first`, errors from starting the actor are returned (declare fails like it would on one
    /// node).
    async fn resolve(&mut self, first: bool) -> mq_core::Result<()> {
        let Some(c) = self.cluster() else { return Err(AmqpError::internal("cluster stopped")) };
        let (mut wait, mut due) = (crate::LOOK_AGAIN, Instant::now());
        loop {
            // It looks here every time, and asks the others less and less often.
            let d = match c.nodes.guard(&self.key) {
                Some(g) => Decision::Local(g),
                None if Instant::now() < due => Decision::Wait(crate::LOOK_AGAIN),
                None => {
                    let d = c.decide(&self.key, &self.shared, &|| first || self.used()).await;
                    let nothing_new = if let Decision::Wait(d) = &d { *d } else { Duration::ZERO };
                    due = Instant::now() + wait.max(nothing_new).min(crate::ASK_AGAIN);
                    wait = (wait * 2).min(crate::ASK_AGAIN);
                    d
                }
            };
            match d {
                Decision::Local(guard) => match self.start_local(&c, guard).await {
                    Ok(()) => {
                        self.resubscribe().await;
                        return Ok(());
                    }
                    // The lease stays held (the guard is gone): routing finds it here again.
                    Err(e) if first => return Err(e),
                    Err(e) => warn!(queue = %self.key, error = %e, "failed to start queue; retrying"),
                },
                Decision::Remote(peer) => {
                    self.runs_on(peer);
                    self.resubscribe().await;
                    return Ok(());
                }
                Decision::Wait(_) => {}
            }
            // Whoever asks it to stop waits for the router's answer.
            if c.stopped() || self.shared.is_stopping() {
                return Err(AmqpError::internal("cluster stopped"));
            }
            tokio::time::sleep(crate::LOOK_AGAIN).await;
        }
    }

    /// The node that should have a delayed exchange may be an older one, which knows of queues only and leaves
    /// it alone. Then this one takes it.
    async fn take_from_older(&mut self) {
        if self.start.delayed.is_none() {
            return;
        }
        let now = Instant::now();
        let (since, _) = *self.nowhere.insert(self.nowhere.filter(|(_, last)| now - *last < Duration::from_secs(2)).map_or((now, now), |(since, _)| (since, now)));
        if now - since >= OLDER_AFTER
            && let Some(c) = self.cluster()
        {
            self.take_free(&c).await;
        }
    }

    /// Take the lease here if nobody has it. Whether this node has it now.
    async fn take_free(&self, c: &Arc<Cluster>) -> bool {
        match c.nodes.lease(&self.key).await {
            Ok(guard) => guard.is_some(),
            Err(e) => {
                debug!(queue = %self.key, error = %e, "can't take the lease");
                false
            }
        }
    }

    fn runs_on(&mut self, peer: Arc<Peer>) {
        *self.rref.remote.lock() = Some(peer.clone());
        self.left.take_if(|n| *n != peer.node);
        self.target = Target::Remote(peer);
        self.owners += 1;
    }

    /// Somebody waits for the queue, or listens to it.
    fn used(&self) -> bool {
        self.asked || !self.regs.is_empty() || !self.chunk_regs.is_empty() || self.me.upgrade().is_some_and(|q| q.has_mail())
    }

    /// Run the actor here under `guard`, opening the log with the lease's epoch: that fences
    /// every earlier owner out of the log store.
    async fn start_local(&mut self, c: &Arc<Cluster>, guard: Guard) -> mq_core::Result<()> {
        let epoch = guard.epoch();
        if self.start.delayed.is_none() {
            c.find_log(&mut self.start).await?;
        }
        let mut s = self.start.clone();
        s.host = Arc::new(RouterHost { inner: self.host.clone(), shared: self.shared.clone(), cluster: self.cluster.clone(), key: self.key.clone(), vhost: self.start.meta.vhost.clone() });
        let inner = s.spawn_local(c.broker_logs().as_ref(), epoch.max(0) as u64).await?;
        if !guard.is_valid() {
            inner.stop().await;
            drop(inner);
            // The lease goes with the guard: the next owner finds the log closed.
            if self.start.durable {
                let _ = tokio::time::timeout(Duration::from_secs(10), c.broker_logs().released(&self.start.log_key)).await;
            }
            return Err(AmqpError::internal(format!("queue '{}' moved while it started", self.start.meta.name)));
        }
        let owned = Arc::new(OwnedQueue { inner, paused: Arc::new(AtomicBool::new(false)), generation: s.log_key.split('/').rev().find(|p| !p.starts_with('p')).unwrap_or_default().into() });
        c.owned.write().insert(self.key.clone(), owned.clone());
        *self.rref.remote.lock() = None;
        let (ending, ctl) = (guard.ending(), self.ctl_tx.clone());
        let watcher = tokio::spawn(async move {
            ending.await;
            let _ = ctl.send(Ctl::Release { epoch });
        });
        self.tenure = Some(Tenure { guard, watcher });
        self.target = Target::Local(owned);
        debug!(queue = %self.key, epoch, "queue owned here");
        Ok(())
    }

    /// Register every consumer with the current target (after a move or failover).
    async fn resubscribe(&mut self) {
        let regs: Vec<Arc<Reg>> = self.regs.values().cloned().collect();
        let ns = self.cluster().map(|c| c.ns(0)).unwrap_or(0);
        // Cancel at the old owners first and wait for their answers (together, bounded).
        // Deliveries sent before a cancel arrive first on the same connection and land in the
        // buffer, to be released below; unsubscribing first would drop them, leaving them
        // unacked at the old owner for good.
        let channel_of = |reg: &Reg| ns | (reg.spec.channel & ((1 << 48) - 1));
        let cancels: Vec<_> = regs
            .iter()
            .filter_map(|reg| {
                let (sub, peer) = reg.sub.lock().clone()?;
                let p = peer.upgrade().filter(|p| !p.is_closed())?;
                let req = Req::Cancel { q: self.key.clone(), sub, channel: channel_of(reg), tag: reg.spec.tag.to_string() };
                Some(async move { p.call(&req, vec![]).await })
            })
            .collect();
        if !cancels.is_empty() {
            let _ = tokio::time::timeout(Duration::from_secs(2), futures_util::future::join_all(cancels)).await;
        }
        for reg in regs {
            let channel = channel_of(&reg);
            let held: Vec<u64> = reg.buf.lock().drain(..).map(|d| d.seq).collect();
            if let Some((sub, peer)) = reg.sub.lock().take()
                && let Some(p) = peer.upgrade()
            {
                p.unsubscribe(sub);
                // Deliveries the channel never saw go back to the old owner (if it still has
                // the queue; otherwise its log replay already made them ready again).
                if !held.is_empty() {
                    p.send(&Req::Release { q: self.key.clone(), channel, seqs: held });
                }
            }
            if let Err(e) = self.register(&reg).await {
                warn!(queue = %self.key, tag = %reg.spec.tag, error = %e, "consumer lost on failover");
                reg.spec.sink.cancelled(&reg.spec.tag);
                self.regs.remove(&(reg.spec.channel, reg.spec.tag.clone()));
            }
        }
        // Stream subscriptions read on from where their clients got: chunks buffered but never
        // handed over are read again at the new owner.
        let chunk_regs: Vec<Arc<ChunkReg>> = self.chunk_regs.values().cloned().collect();
        for reg in chunk_regs {
            self.unsubscribe_remote(&reg);
            if let Err(e) = self.register_chunks(&reg).await {
                warn!(queue = %self.key, tag = %reg.tag, error = %e, "stream subscription lost on failover");
                reg.sink.cancelled();
                self.chunk_regs.remove(&reg.id);
            }
        }
    }

    /// Stop a stream subscription at the owner it's registered with on another node.
    fn unsubscribe_remote(&self, reg: &ChunkReg) {
        reg.buf.lock().clear();
        if let Some((sub, peer)) = reg.sub.lock().take()
            && let Some(p) = peer.upgrade()
        {
            p.unsubscribe(sub);
            p.send(&Req::StreamUnsubscribe { q: self.key.clone(), sub });
        }
    }

    /// Register a stream subscription with the current target, from where its client got to.
    async fn register_chunks(&self, reg: &Arc<ChunkReg>) -> mq_core::Result<()> {
        match &self.target {
            Target::Local(o) => {
                let sink = Arc::new(LocalChunkSink { reg: reg.clone(), paused: o.paused.clone() });
                let cs = ChunkSubscription {
                    id: reg.id,
                    conn: reg.conn,
                    tag: reg.tag.clone(),
                    offset: reg.offset(),
                    filters: reg.filters.clone(),
                    match_unfiltered: reg.match_unfiltered,
                    properties: reg.properties.clone(),
                    sink,
                };
                reg.started(o.inner.stream_subscribe(cs).await?);
                o.inner.wake();
                Ok(())
            }
            Target::Remote(peer) => {
                let Some(c) = self.cluster() else { return Err(AmqpError::internal("cluster stopped")) };
                let sub = c.next_sub();
                *reg.sub.lock() = Some((sub, Arc::downgrade(peer)));
                reg.at.store(self.owners, Ordering::Release);
                peer.subscribe(sub, reg.clone());
                let req = Req::StreamSubscribe {
                    q: self.key.clone(),
                    sub,
                    conn: c.ns(reg.conn),
                    tag: reg.tag.to_string(),
                    offset: Offset::from(&reg.offset()),
                    filtered: reg.filters.is_some(),
                    match_unfiltered: reg.match_unfiltered,
                    credit: REMOTE_CHUNK_CREDIT,
                    max_bytes: reg.sink.max_bytes(),
                };
                let mut blobs = vec![table_bytes(&reg.properties)];
                blobs.extend(reg.filters.iter().flatten().cloned());
                match peer.call(&req, blobs).await {
                    Reply::Ok(v, _) => {
                        reg.started(v["next"].as_u64().unwrap_or(0));
                        Ok(())
                    }
                    Reply::Err(e) => {
                        peer.unsubscribe(sub);
                        *reg.sub.lock() = None;
                        Err(e)
                    }
                    Reply::Moved => {
                        peer.unsubscribe(sub);
                        *reg.sub.lock() = None;
                        let _ = self.ctl_tx.send(Ctl::Resubscribe(self.owners));
                        Ok(())
                    }
                }
            }
            Target::None => Ok(()),
        }
    }

    async fn register(&self, reg: &Arc<Reg>) -> mq_core::Result<()> {
        let s = &reg.spec;
        match &self.target {
            Target::Local(o) => {
                let mut spec = s.clone();
                spec.sink = Arc::new(LocalSink { inner: s.sink.clone(), me: self.me.clone(), paused: o.paused.clone() });
                o.inner.consume(spec).await?;
                o.inner.wake();
                Ok(())
            }
            Target::Remote(peer) => {
                let Some(c) = self.cluster() else { return Err(AmqpError::internal("cluster stopped")) };
                let sub = c.next_sub();
                *reg.sub.lock() = Some((sub, Arc::downgrade(peer)));
                reg.at.store(self.owners, Ordering::Release);
                peer.subscribe(sub, reg.clone());
                let req = Req::Consume {
                    q: self.key.clone(),
                    sub,
                    channel: c.ns(s.channel),
                    conn: c.ns(s.conn),
                    tag: s.tag.to_string(),
                    no_ack: s.no_ack,
                    exclusive: s.exclusive,
                    priority: s.priority,
                    credit: REMOTE_CREDIT,
                };
                match peer.call(&req, vec![table_bytes(&s.args)]).await {
                    Reply::Ok(..) => Ok(()),
                    Reply::Err(e) => {
                        peer.unsubscribe(sub);
                        Err(e)
                    }
                    Reply::Moved => {
                        peer.unsubscribe(sub);
                        let _ = self.ctl_tx.send(Ctl::Resubscribe(self.owners));
                        Ok(())
                    }
                }
            }
            Target::None => Ok(()),
        }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<QueueCmd>, mut ctl: mpsc::UnboundedReceiver<Ctl>, mut srx: Option<mpsc::Receiver<StreamCmd>>) {
        loop {
            let stream_cmd = async {
                match srx.as_mut() {
                    Some(r) => r.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                c = ctl.recv() => match c {
                    Some(Ctl::Forget { deleted }) => {
                        self.shutdown(deleted).await;
                        return;
                    }
                    None => break,
                    Some(Ctl::Renamed(generation)) => {
                        // Running here it has its log, and the row will say so.
                        if !matches!(self.target, Target::Local(_)) {
                            self.start.log_key = log_key(&self.start, &generation);
                        }
                    }
                    Some(Ctl::Retarget) => self.retarget().await,
                    Some(Ctl::Found(d)) => self.found(d).await,
                    Some(Ctl::Resubscribe(at)) => {
                        // The owner we talked to is gone or no longer has the queue: ask the
                        // store again (the move may still be committing). Everything that was on its
                        // way there says so: the first one counts.
                        if let Target::Remote(p) = &self.target
                            && at == self.owners
                        {
                            // The store may name it for a while yet.
                            let again = self.left.replace(p.node.clone()).is_some_and(|n| n == p.node);
                            self.target = Target::None;
                            self.take_from_older().await;
                            tokio::time::sleep(if again { crate::LOOK_AGAIN } else { Duration::from_millis(10) }).await;
                            let _ = self.resolve(false).await;
                        }
                    }
                    Some(Ctl::Release { epoch }) => {
                        if self.tenure.as_ref().is_some_and(|t| t.guard.epoch() == epoch) && self.release(&mut rx).await {
                            break;
                        }
                    }
                },
                cmd = rx.recv() => match cmd {
                    Some(cmd) => {
                        if self.handle(cmd).await {
                            break;
                        }
                    }
                    None => break,
                },
                Some(cmd) = stream_cmd => self.handle_stream(cmd).await,
            }
        }
        self.shutdown(false).await;
    }

    async fn shutdown(&mut self, deleted: bool) {
        for reg in self.regs.values() {
            if let Some((sub, peer)) = reg.sub.lock().take()
                && let Some(p) = peer.upgrade()
            {
                p.unsubscribe(sub);
            }
            reg.spec.sink.cancelled(&reg.spec.tag);
        }
        self.regs.clear();
        for reg in std::mem::take(&mut self.chunk_regs).into_values() {
            self.unsubscribe_remote(&reg);
            reg.sink.cancelled();
        }
        if let Some(c) = self.cluster() {
            let mine = c.routers.read().get(&self.key).is_some_and(|r| Arc::ptr_eq(r, &self.rref));
            if mine {
                c.routers.write().remove(&self.key);
            }
            if let Target::Local(o) = &self.target {
                c.owned.write().remove(&self.key);
                let (reply, emptied) = tokio::sync::oneshot::channel();
                // (It may have been deleted during a handover, which ends here then.)
                let deleted = deleted || self.shared.deleted.load(Ordering::Acquire);
                if deleted && self.start.delayed.is_some() && o.inner.send(QueueCmd::Delete { if_unused: false, if_empty: false, reply }).await.is_ok() {
                    let _ = emptied.await;
                } else {
                    o.inner.stop().await;
                }
            }
            // Only a deleted queue gives its lease up for good: the log of a queue that still
            // exists refuses lease epochs older than its last owner's, and without the record the next
            // one goes by the time alone, which two nodes may see a second apart. (A new queue of the
            // same name has a new log.)
            if deleted || self.shared.deleted.load(Ordering::Acquire) {
                // For as long as the queue's row is there, another node would take the lease and open it.
                if self.tenure.is_some() {
                    self.shared.row_settled(Duration::from_secs(1)).await;
                }
                // Said before it lets go: the lease may be on its way to another node already. (Whoever has only
                // just got it has no tenure yet.) If the queue has been declared anew, the lease is that one's.
                let routers = c.routers.read();
                if !routers.contains_key(&self.key) {
                    c.nodes.retire(&self.key);
                }
            }
            self.tenure = None;
        }
        self.target = Target::None;
        self.shared.deleted.store(true, Ordering::Release);
    }

    /// Route again; switch target if the owner changed.
    async fn retarget(&mut self) {
        let Some(c) = self.cluster() else { return };
        match &self.target {
            // Still ours (a handoff ends the guard and comes as `Release`).
            Target::Local(_) if self.tenure.as_ref().is_some_and(|t| t.guard.is_valid()) => return,
            Target::Local(o) => {
                // Lost without a handoff (fenced: the backend was out of reach for too long):
                // stop serving at once. The log store fences whatever this actor still writes.
                warn!(queue = %self.key, "lost the queue's lease; stopping its actor");
                o.paused.store(true, Ordering::Release);
                c.owned.write().remove(&self.key);
                c.notify_moved(&self.key);
                o.inner.stop().await;
                self.tenure = None;
            }
            Target::Remote(p) if !p.is_closed() => {
                if c.nodes.guard(&self.key).is_some() {
                    return self.found(Found::Here).await;
                }
                // Nobody may have sent anything since that node let go of a delayed exchange.
                if self.start.delayed.is_some() && self.rref.missing.load(Ordering::Relaxed) >= OLDER_MISSING && self.take_free(&c).await {
                    return self.found(Found::Here).await;
                }
                // Its owner is there, so it's served while the others are asked.
                if !std::mem::replace(&mut self.looking, true) {
                    let (key, shared, ctl, used) = (self.key.clone(), self.shared.clone(), self.ctl_tx.clone(), self.used());
                    tokio::spawn(async move {
                        let _ = ctl.send(Ctl::Found(match c.decide(&key, &shared, &|| used).await {
                            Decision::Local(_) => Found::Here,
                            Decision::Remote(p) => Found::There(p),
                            Decision::Wait(_) => Found::Unknown,
                        }));
                    });
                }
                return;
            }
            Target::Remote(_) | Target::None => {}
        }
        self.look_for_it().await;
    }

    /// Whoever was asked for the owner of a queue that has one says who it is now.
    async fn found(&mut self, who: Found) {
        self.looking = false;
        let Some(c) = self.cluster() else { return };
        let Target::Remote(p) = &self.target else { return };
        let there = !p.is_closed();
        match who {
            Found::There(q) if !q.is_closed() => {
                if there && p.node == q.node {
                    return;
                }
                self.runs_on(q);
                return self.resubscribe().await;
            }
            Found::Here => match c.nodes.guard(&self.key) {
                Some(g) => {
                    if self.start_local(&c, g).await.is_ok() {
                        return self.resubscribe().await;
                    }
                }
                None if there => return,
                None => {}
            },
            // If it doesn't have the queue any more, it says so itself.
            _ if there => return,
            _ => {}
        }
        self.look_for_it().await;
    }

    async fn look_for_it(&mut self) {
        *self.rref.remote.lock() = None;
        self.target = Target::None;
        let _ = self.resolve(false).await;
    }

    /// The lease is moving: pause deliveries, let in-flight acks and dead letters land, stop the actor (its log
    /// flushed and closed), then let go of the lease, so the next owner starts from everything
    /// this one confirmed. Consumers on other nodes are told to subscribe again. True when the router
    /// should stop.
    async fn release(&mut self, rx: &mut mpsc::Receiver<QueueCmd>) -> bool {
        let Some(c) = self.cluster() else { return false };
        let Target::Local(o) = self.target.clone() else {
            self.tenure = None;
            return false;
        };
        o.paused.store(true, Ordering::Release);
        let shared = o.inner.shared.clone();
        let letters = || shared.leaving.load(Ordering::Relaxed) > shared.stuck.load(Ordering::Relaxed);
        let mut held = Vec::new();
        let ends = self.serve_while(rx, &mut held, Duration::from_millis(1200), || shared.unacked.load(Ordering::Acquire) > 0 || letters()).await;
        // A deleted queue has no next owner. (Its clients may hold on to it for long, so this doesn't wait for
        // them to let go.)
        if ends || self.shared.deleted.load(Ordering::Acquire) {
            return true;
        }
        c.owned.write().remove(&self.key);
        c.notify_moved(&self.key);
        // Nothing comes from other nodes any more: the last letters arrive.
        let ends = self.serve_while(rx, &mut held, Duration::from_millis(300), letters).await;
        if ends || self.shared.deleted.load(Ordering::Acquire) {
            return true;
        }
        o.inner.stop().await;
        // A deletion that was under way is done now.
        if self.shared.deleted.load(Ordering::Acquire) {
            return true;
        }
        if self.start.durable {
            let _ = tokio::time::timeout(Duration::from_secs(10), c.broker_logs().released(&self.start.log_key)).await;
        }
        self.tenure = None;
        info!(queue = %self.key, "queue handed off");
        self.target = Target::None;
        let _ = self.resolve(false).await;
        for cmd in held {
            if self.handle(cmd).await {
                return true;
            }
        }
        false
    }

    /// Go on with the queue here for as long as it's `busy`, but no longer than that: what it waits for may
    /// come through this router, as acks of this node's clients do, and letters that go back to the queue.
    /// Whoever wants a message gets it from the next owner (`held`), or its ack would come too late. (What a
    /// client sends without waiting for that answer can overtake it.) True when the router should stop.
    async fn serve_while(&mut self, rx: &mut mpsc::Receiver<QueueCmd>, held: &mut Vec<QueueCmd>, most: Duration, busy: impl Fn() -> bool) -> bool {
        let until = Instant::now() + most;
        while busy() && !self.shared.deleted.load(Ordering::Acquire) && Instant::now() < until {
            let cmd = match tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
                Ok(Some(cmd)) => cmd,
                Ok(None) => return true,
                Err(_) => continue,
            };
            match &cmd {
                QueueCmd::Get { .. } | QueueCmd::Lease { .. } => {
                    held.push(cmd);
                    continue;
                }
                QueueCmd::ChannelClosed { channel: closed } => held.retain(|c| !matches!(c, QueueCmd::Get { channel, .. } if channel == closed)),
                _ => {}
            }
            if self.handle(cmd).await {
                return true;
            }
        }
        false
    }

    /// Ask the owner, retrying through the router mailbox if the queue moved.
    fn remote(&self, peer: &Arc<Peer>, req: Req, blobs: Vec<Bytes>, done: impl FnOnce(Reply) -> Option<QueueCmd> + Send + 'static) -> impl std::future::Future<Output = ()> + Send + 'static {
        let peer = peer.clone();
        let me = self.me.clone();
        let (ctl, at) = (self.ctl_tx.clone(), self.owners);
        async move {
            let rx = peer.start(&req, blobs).await;
            tokio::spawn(async move {
                let reply = Peer::finish(rx).await;
                let moved = matches!(reply, Reply::Moved);
                if let Some(retry) = done(reply)
                    && moved
                    && let Some(me) = me.upgrade()
                {
                    let _ = ctl.send(Ctl::Resubscribe(at));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let _ = me.send(retry).await;
                }
            });
        }
    }

    /// Returns true when the router should stop.
    async fn handle(&mut self, cmd: QueueCmd) -> bool {
        if matches!(self.target, Target::None) {
            match cmd {
                QueueCmd::Wake => {
                    if let Some(me) = self.me.upgrade() {
                        me.woke();
                    }
                    return false;
                }
                // Nothing runs here, and it doesn't matter where it does. (A node's queues stop one
                // after the other: with a lease store that doesn't answer, each would wait for that.)
                QueueCmd::Stop { reply } => {
                    let _ = reply.send(());
                    return true;
                }
                _ => {}
            }
            self.asked = true;
            let _ = self.resolve(false).await;
            self.asked = false;
        }
        let Some(c) = self.cluster() else { return true };
        let target = self.target.clone();
        match (target, cmd) {
            (_, QueueCmd::Wake) => {
                if let Some(me) = self.me.upgrade() {
                    me.woke();
                }
                match &self.target {
                    Target::Local(o) => o.inner.wake(),
                    _ => {
                        self.regs.values().for_each(|r| r.drain());
                        self.chunk_regs.values().for_each(|r| r.drain());
                    }
                }
            }
            (_, QueueCmd::Consume { spec, reply }) => {
                let reg = Arc::new(Reg { spec: (*spec).clone(), me: self.me.clone(), buf: Mutex::default(), sub: Mutex::default(), at: AtomicU64::new(0), cancelled: AtomicBool::new(false), ctl: self.ctl_tx.clone() });
                let r = self.register(&reg).await;
                if r.is_ok() {
                    self.regs.insert((spec.channel, spec.tag.clone()), reg);
                }
                let _ = reply.send(r);
            }
            (target, QueueCmd::Cancel { channel, tag, reply }) => {
                let reg = self.regs.remove(&(channel, tag.clone()));
                match target {
                    Target::Local(o) => {
                        let r = o.inner.cancel(channel, tag).await;
                        if let Some(reply) = reply {
                            let _ = reply.send(r || reg.is_some());
                        }
                    }
                    Target::Remote(peer) => {
                        let sub = reg.as_ref().and_then(|r| r.sub.lock().take()).map(|s| s.0).unwrap_or(0);
                        if let Some(r) = &reg {
                            r.cancelled.store(true, Ordering::Release);
                        }
                        let (q, channel, owner) = (self.key.clone(), c.ns(channel), peer.clone());
                        let req = Req::Cancel { q: q.clone(), sub, channel, tag: tag.to_string() };
                        let fut = self.remote(&peer, req, vec![], move |rep| {
                            // What the owner had sent before it heard of this is here now. It counts as
                            // handed out there, and the client's channel doesn't know of it: this
                            // node gives it back.
                            owner.unsubscribe(sub);
                            let seqs: Vec<u64> = reg.map(|r| r.buf.lock().drain(..).map(|d| d.seq).collect()).unwrap_or_default();
                            if !seqs.is_empty() {
                                owner.send(&Req::Release { q, channel, seqs });
                            }
                            if let Some(reply) = reply {
                                let _ = reply.send(matches!(rep, Reply::Ok(..)));
                            }
                            None
                        });
                        fut.await;
                    }
                    Target::None => {}
                }
            }
            (Target::Local(o), QueueCmd::Get { channel, no_ack, reply }) => {
                let me = self.me.clone();
                let inner = o.inner.clone();
                tokio::spawn(async move {
                    let r = inner.get(channel, no_ack).await.map(|d| {
                        d.map(|mut d| {
                            if let Some(me) = me.upgrade() {
                                d.queue = me;
                            }
                            d
                        })
                    });
                    let _ = reply.send(r);
                });
            }
            (Target::Local(o), QueueCmd::Delete { if_unused, if_empty, reply }) => {
                let _ = o.inner.send(QueueCmd::Delete { if_unused, if_empty, reply }).await;
            }
            (Target::Local(o), QueueCmd::Stop { reply }) => {
                c.owned.write().remove(&self.key);
                o.inner.stop().await;
                self.tenure = None;
                let _ = reply.send(());
                return true;
            }
            (_, QueueCmd::Stop { reply }) => {
                let _ = reply.send(());
                return true;
            }
            (_, QueueCmd::Reconfigure { config }) => {
                self.start.config = (*config).clone();
                if let Target::Local(o) = &self.target {
                    let _ = o.inner.send(QueueCmd::Reconfigure { config }).await;
                }
            }
            (Target::Local(o), QueueCmd::ChannelClosed { channel }) => {
                self.regs.retain(|(ch, _), _| *ch != channel);
                o.inner.channel_closed(channel).await;
            }
            (Target::Local(o), cmd) => {
                let settle = matches!(cmd, QueueCmd::Settle { .. } | QueueCmd::Release { .. } | QueueCmd::Modify { .. });
                let _ = o.inner.send(cmd).await;
                if settle {
                    o.inner.wake();
                }
            }
            (Target::Remote(peer), cmd) => self.forward(&c, &peer, cmd).await,
            (Target::None, cmd) => drop_cmd(cmd, &self.start.meta),
        }
        false
    }

    async fn forward(&mut self, c: &Arc<Cluster>, peer: &Arc<Peer>, cmd: QueueCmd) {
        let q = self.key.clone();
        match cmd {
            QueueCmd::Publish { msg, confirm, reply, passed } => {
                // One that nobody waits for is answered before it's stored: a number would say too much.
                let passed = (confirm.is_some() || reply.is_some()).then(|| {
                    self.sent.number(passed, 1, || match self.start.delayed {
                        Some(_) => (c.seen(), self.start.meta.generation.clone()),
                        None => Default::default(),
                    })
                });
                let of = passed.as_deref().filter(|_| self.start.delayed.is_some());
                let req = Req::Publish {
                    q,
                    wait: reply.is_some(),
                    confirm: confirm.is_some(),
                    passed: passed.as_deref().map(rpc::number_out),
                    seen: of.map(|p| p.seen),
                    generation: of.map(|p| p.generation.clone()).unwrap_or_default(),
                };
                let blob = encode_msg(&msg);
                let fut = self.remote(peer, req, vec![blob], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        if let Some(t) = confirm {
                            t.settle(v["confirmed"].as_bool().unwrap_or(true));
                        }
                        if let Some(r) = reply {
                            let res = match v["result"].as_str() {
                                Some("rejected") => PublishResult::Rejected,
                                Some("duplicate") => PublishResult::Duplicate,
                                Some("failed") => PublishResult::Failed,
                                _ => PublishResult::Accepted,
                            };
                            let _ = r.send(res);
                        }
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Publish { msg, confirm, reply, passed }),
                    Reply::Err(_) => None,
                });
                fut.await;
            }
            QueueCmd::Get { channel, no_ack, reply } => {
                let me = self.me.clone();
                let req = Req::Get { q, channel: c.ns(channel), no_ack };
                let fut = self.remote(peer, req, vec![], move |rep| match rep {
                    Reply::Ok(v, blobs) => {
                        let d = match (v.is_object(), blobs.into_iter().next(), me.upgrade()) {
                            (true, Some(mut b), Some(me)) => Message::decode(&mut b).ok().map(|m| Delivery {
                                queue: me,
                                consumer_tag: Arc::from(""),
                                seq: v["seq"].as_u64().unwrap_or(0),
                                msg: Arc::new(m),
                                redelivered: v["redelivered"].as_bool().unwrap_or(false),
                                delivery_count: v["delivery_count"].as_u64().unwrap_or(0) as u32,
                                remaining: v["remaining"].as_u64().unwrap_or(0) as u32,
                            }),
                            _ => None,
                        };
                        let _ = reply.send(Ok(d));
                        None
                    }
                    Reply::Err(e) => {
                        let _ = reply.send(Err(e));
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Get { channel, no_ack, reply }),
                });
                fut.await;
            }
            QueueCmd::Settle { channel, seqs, outcome } => {
                let req = Req::Settle { q, channel: c.ns(channel), seqs, outcome: outcome_code(outcome) };
                self.remote(peer, req, vec![], |_| None).await;
                self.regs.values().for_each(|r| r.drain());
            }
            QueueCmd::Release { channel, seqs } => {
                let req = Req::Release { q, channel: c.ns(channel), seqs };
                self.remote(peer, req, vec![], |_| None).await;
                self.regs.values().for_each(|r| r.drain());
            }
            QueueCmd::Modify { channel, seqs, modification: m } => {
                let req = Req::Modify { q, channel: c.ns(channel), seqs, failed: m.delivery_failed, undeliverable: m.undeliverable_here };
                self.remote(peer, req, vec![table_bytes(&m.annotations)], |_| None).await;
                self.regs.values().for_each(|r| r.drain());
            }
            QueueCmd::ChannelClosed { channel } => {
                for ((ch, _), reg) in self.regs.iter() {
                    if *ch == channel
                        && let Some((sub, _)) = reg.sub.lock().take()
                    {
                        peer.unsubscribe(sub);
                    }
                }
                self.regs.retain(|(ch, _), _| *ch != channel);
                self.remote(peer, Req::ChannelClosed { q, channel: c.ns(channel) }, vec![], |_| None).await;
            }
            QueueCmd::Recover { channel } => self.remote(peer, Req::Recover { q, channel: c.ns(channel) }, vec![], |_| None).await,
            QueueCmd::Touch => self.remote(peer, Req::Touch { q }, vec![], |_| None).await,
            QueueCmd::Purge { reply } => {
                let fut = self.remote(peer, Req::Purge { q }, vec![], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        let _ = reply.send(v.as_u64().unwrap_or(0));
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Purge { reply }),
                    Reply::Err(_) => {
                        let _ = reply.send(0);
                        None
                    }
                });
                fut.await;
            }
            QueueCmd::Delete { if_unused, if_empty, reply } => {
                let shared = self.shared.clone();
                let host = self.host.clone();
                let name = self.start.meta.name.clone();
                let fut = self.remote(peer, Req::Delete { q, if_unused, if_empty }, vec![], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        shared.gone();
                        host.queue_removed(&name);
                        let _ = reply.send(Ok(v.as_u64().unwrap_or(0)));
                        None
                    }
                    Reply::Err(e) => {
                        let _ = reply.send(Err(e));
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Delete { if_unused, if_empty, reply }),
                });
                fut.await;
            }
            QueueCmd::Lease { max, visibility_ms, reply } => {
                let fut = self.remote(peer, Req::Lease { q, max, visibility_ms }, vec![], move |rep| match rep {
                    Reply::Ok(v, blobs) => {
                        let mut out = Vec::new();
                        for (meta, mut b) in v.as_array().cloned().unwrap_or_default().into_iter().zip(blobs) {
                            if let Ok(m) = Message::decode(&mut b) {
                                out.push(Leased {
                                    seq: meta["seq"].as_u64().unwrap_or(0),
                                    msg: Arc::new(m),
                                    delivery_count: meta["delivery_count"].as_u64().unwrap_or(0) as u32,
                                    redelivered: meta["redelivered"].as_bool().unwrap_or(false),
                                    deadline_ms: meta["deadline_ms"].as_u64().unwrap_or(0),
                                });
                            }
                        }
                        let _ = reply.send(out);
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Lease { max, visibility_ms, reply }),
                    Reply::Err(_) => {
                        let _ = reply.send(vec![]);
                        None
                    }
                });
                fut.await;
            }
            QueueCmd::SettleLease { seq, delivery_count, outcome, reply } => {
                let req = Req::SettleLease { q, seq, delivery_count, outcome: outcome_code(outcome) };
                let fut = self.remote(peer, req, vec![], move |rep| {
                    let _ = reply.send(matches!(&rep, Reply::Ok(v, _) if v.as_bool() == Some(true)));
                    None
                });
                fut.await;
            }
            QueueCmd::ExtendLease { seq, delivery_count, visibility_ms, reply } => {
                let req = Req::ExtendLease { q, seq, delivery_count, visibility_ms };
                let fut = self.remote(peer, req, vec![], move |rep| {
                    let _ = reply.send(matches!(&rep, Reply::Ok(v, _) if v.as_bool() == Some(true)));
                    None
                });
                fut.await;
            }
            QueueCmd::Peek { offset, count, reply } => {
                let fut = self.remote(peer, Req::Peek { q, offset, count }, vec![], move |rep| match rep {
                    Reply::Ok(v, blobs) => {
                        let mut out = Vec::new();
                        for (meta, mut b) in v.as_array().cloned().unwrap_or_default().into_iter().zip(blobs) {
                            if let Ok(m) = Message::decode(&mut b) {
                                out.push(Peeked {
                                    seq: meta["seq"].as_u64().unwrap_or(0),
                                    msg: Arc::new(m),
                                    redelivered: meta["redelivered"].as_bool().unwrap_or(false),
                                    delivery_count: meta["delivery_count"].as_u64().unwrap_or(0) as u32,
                                });
                            }
                        }
                        let _ = reply.send(out);
                        None
                    }
                    Reply::Moved => Some(QueueCmd::Peek { offset, count, reply }),
                    Reply::Err(_) => {
                        let _ = reply.send(vec![]);
                        None
                    }
                });
                fut.await;
            }
            QueueCmd::Consumers { reply } => {
                let fut = self.remote(peer, Req::Consumers { q }, vec![], move |rep| {
                    let v = match rep {
                        Reply::Ok(v, _) => serde_json::from_value::<Vec<Value>>(v).unwrap_or_default(),
                        _ => vec![],
                    };
                    let out = v
                        .iter()
                        .map(|c| ConsumerInfo {
                            consumer_tag: c["consumer_tag"].as_str().unwrap_or_default().into(),
                            channel: c["channel"].as_u64().unwrap_or(0),
                            connection: c["connection"].as_u64().unwrap_or(0),
                            ack_required: c["ack_required"].as_bool().unwrap_or(true),
                            exclusive: c["exclusive"].as_bool().unwrap_or(false),
                            priority: c["priority"].as_i64().unwrap_or(0) as i32,
                            active: c["active"].as_bool().unwrap_or(true),
                            arguments: FieldTable::from_json(&c["arguments"]),
                        })
                        .collect();
                    let _ = reply.send(out);
                    None
                });
                fut.await;
            }
            cmd => drop_cmd(cmd, &self.start.meta),
        }
    }
}

impl Router {
    /// A stream-protocol command: to the actor here, or to the owner over RPC.
    async fn handle_stream(&mut self, cmd: StreamCmd) {
        if matches!(self.target, Target::None) {
            self.asked = true;
            let _ = self.resolve(false).await;
            self.asked = false;
        }
        let q = self.key.clone();
        match (self.target.clone(), cmd) {
            (_, StreamCmd::Subscribe { sub, reply }) => {
                let reg = ChunkReg::new(sub, self.ctl_tx.clone());
                if self.register_chunks(&reg).await.is_ok() {
                    let next = reg.next.lock().unwrap_or(0);
                    self.chunk_regs.insert(reg.id, reg);
                    let _ = reply.send(next);
                }
            }
            (target, StreamCmd::Unsubscribe { id }) => {
                if let Some(reg) = self.chunk_regs.remove(&id) {
                    self.unsubscribe_remote(&reg);
                }
                if let Target::Local(o) = target {
                    o.inner.stream_unsubscribe(id).await;
                }
            }
            (Target::Local(o), StreamCmd::Publish(p)) => {
                let _ = o.inner.stream_publish(p).await;
            }
            (Target::Local(o), cmd) => {
                // Answered by the actor (it may flush first): keep the router free meanwhile.
                tokio::spawn(async move {
                    match cmd {
                        StreamCmd::Resolve { offset, reply } => {
                            if let Ok(n) = o.inner.stream_resolve(offset).await {
                                let _ = reply.send(n);
                            }
                        }
                        StreamCmd::WriterSequence { writer, seed, reply } => {
                            if let Ok(n) = o.inner.stream_writer_sequence(&writer, seed).await {
                                let _ = reply.send(n);
                            }
                        }
                        StreamCmd::Stats { reply } => {
                            if let Ok(s) = o.inner.stream_stats().await {
                                let _ = reply.send(s);
                            }
                        }
                        StreamCmd::Publish(_) | StreamCmd::Subscribe { .. } | StreamCmd::Unsubscribe { .. } => {}
                    }
                });
            }
            (Target::Remote(peer), StreamCmd::Publish(mut p)) => {
                // (With a publisher's name the stream knows by itself what it has.)
                if p.writer.is_none() {
                    p.passed = Some(self.sent.number(p.passed, p.entries.len(), Default::default));
                }
                let ids: Vec<u64> = p.entries.iter().map(|(id, _)| *id).collect();
                let blobs: Vec<Bytes> = p.entries.iter().map(|(_, e)| e.clone()).collect();
                let req = Req::StreamPublish { q, writer: p.writer.as_deref().map(str::to_string), ids, passed: p.passed.as_deref().map(rpc::number_out) };
                let fut = self.remote_stream(&peer, req, blobs, move |rep| match rep {
                    Reply::Ok(v, _) => {
                        p.confirm.settle(v["confirmed"].as_bool().unwrap_or(false));
                        None
                    }
                    // Not taken there, or nobody knows: publish again wherever it is now (deduplicated by
                    // publishing id, or by its number).
                    Reply::Moved => Some(StreamCmd::Publish(p)),
                    Reply::Err(_) => None,
                });
                fut.await;
            }
            (Target::Remote(peer), StreamCmd::Resolve { offset, reply }) => {
                let req = Req::StreamResolve { q, offset: Offset::from(&offset) };
                let fut = self.remote_stream(&peer, req, vec![], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        let _ = reply.send(v.as_u64().unwrap_or(0));
                        None
                    }
                    Reply::Moved => Some(StreamCmd::Resolve { offset, reply }),
                    Reply::Err(_) => None,
                });
                fut.await;
            }
            (Target::Remote(peer), StreamCmd::WriterSequence { writer, seed, reply }) => {
                let req = Req::StreamWriterSequence { q, writer: writer.clone(), seed };
                let fut = self.remote_stream(&peer, req, vec![], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        let _ = reply.send(v.as_u64().unwrap_or(seed));
                        None
                    }
                    Reply::Moved => Some(StreamCmd::WriterSequence { writer, seed, reply }),
                    Reply::Err(_) => None,
                });
                fut.await;
            }
            (Target::Remote(peer), StreamCmd::Stats { reply }) => {
                let fut = self.remote_stream(&peer, Req::StreamStats { q }, vec![], move |rep| match rep {
                    Reply::Ok(v, _) => {
                        let _ = reply.send(StreamStats { first: v["first"].as_u64().unwrap_or(0), next: v["next"].as_u64().unwrap_or(0) });
                        None
                    }
                    Reply::Moved => Some(StreamCmd::Stats { reply }),
                    Reply::Err(_) => None,
                });
                fut.await;
            }
            // No owner reachable: dropping the command answers it (a publish's ticket reports
            // the failure, a reply channel closes).
            (Target::None, _) => {}
        }
    }

    /// [`Router::remote`] for stream commands: a retry goes back into the stream mailbox.
    fn remote_stream(&self, peer: &Arc<Peer>, req: Req, blobs: Vec<Bytes>, done: impl FnOnce(Reply) -> Option<StreamCmd> + Send + 'static) -> impl std::future::Future<Output = ()> + Send + 'static {
        let peer = peer.clone();
        let stx = self.stream_tx.clone();
        let (ctl, at) = (self.ctl_tx.clone(), self.owners);
        async move {
            let rx = peer.start(&req, blobs).await;
            tokio::spawn(async move {
                if let Some(retry) = done(Peer::finish(rx).await)
                    && let Some(stx) = stx
                {
                    let _ = ctl.send(Ctl::Resubscribe(at));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    let _ = stx.send(retry).await;
                }
            });
        }
    }
}

/// Answer a command that can't be served (no owner reachable).
fn drop_cmd(cmd: QueueCmd, meta: &QueueMeta) {
    let gone = || AmqpError::internal(format!("queue '{}' in vhost '{}' is unavailable (owner unreachable)", meta.name, meta.vhost));
    match cmd {
        QueueCmd::Publish { reply: Some(r), .. } => {
            let _ = r.send(PublishResult::Failed);
        }
        QueueCmd::Consume { reply, .. } => {
            let _ = reply.send(Err(gone()));
        }
        QueueCmd::Get { reply, .. } => {
            let _ = reply.send(Err(gone()));
        }
        QueueCmd::Delete { reply, .. } => {
            let _ = reply.send(Err(gone()));
        }
        QueueCmd::Purge { reply } => {
            let _ = reply.send(0);
        }
        QueueCmd::Lease { reply, .. } => {
            let _ = reply.send(vec![]);
        }
        QueueCmd::Peek { reply, .. } => {
            let _ = reply.send(vec![]);
        }
        QueueCmd::Consumers { reply } => {
            let _ = reply.send(vec![]);
        }
        QueueCmd::Stop { reply } => {
            let _ = reply.send(());
        }
        _ => {}
    }
}

/// Counters a stats reply carries, in order.
pub(crate) const STATS: usize = 19;
/// Those every version sends. The others came later.
const FIRST_STATS: usize = 11;

pub(crate) fn stats_of(s: &QueueShared) -> [u64; STATS] {
    [
        s.ready.load(Ordering::Relaxed),
        s.unacked.load(Ordering::Relaxed),
        s.consumers.load(Ordering::Relaxed),
        s.published.load(Ordering::Relaxed),
        s.delivered.load(Ordering::Relaxed),
        s.acked.load(Ordering::Relaxed),
        s.redelivered.load(Ordering::Relaxed),
        s.ready_bytes.load(Ordering::Relaxed),
        s.unacked_bytes.load(Ordering::Relaxed),
        s.log_bytes.load(Ordering::Relaxed),
        s.dead_lettered.load(Ordering::Relaxed),
        s.leaving.load(Ordering::Relaxed),
        s.stuck.load(Ordering::Relaxed),
        s.leaving_bytes.load(Ordering::Relaxed),
        s.waits.load(Ordering::Relaxed),
        s.gone.load(Ordering::Relaxed),
        s.gone_bytes.load(Ordering::Relaxed),
        s.made.load(Ordering::Relaxed),
        s.made_bytes.load(Ordering::Relaxed),
    ]
}

pub(crate) fn apply_stats(s: &QueueShared, v: &[u64]) {
    if v.len() < FIRST_STATS {
        return;
    }
    let was_empty = s.ready.load(Ordering::Relaxed) == 0;
    s.ready.store(v[0], Ordering::Relaxed);
    s.unacked.store(v[1], Ordering::Relaxed);
    s.consumers.store(v[2], Ordering::Relaxed);
    s.published.store(v[3], Ordering::Relaxed);
    s.delivered.store(v[4], Ordering::Relaxed);
    s.acked.store(v[5], Ordering::Relaxed);
    s.redelivered.store(v[6], Ordering::Relaxed);
    s.ready_bytes.store(v[7], Ordering::Relaxed);
    s.unacked_bytes.store(v[8], Ordering::Relaxed);
    s.log_bytes.store(v[9], Ordering::Relaxed);
    s.dead_lettered.store(v[10], Ordering::Relaxed);
    s.leaving.store(v.get(11).copied().unwrap_or(0), Ordering::Relaxed);
    s.stuck.store(v.get(12).copied().unwrap_or(0), Ordering::Relaxed);
    s.leaving_bytes.store(v.get(13).copied().unwrap_or(0), Ordering::Relaxed);
    s.waits.store(v.get(14).copied().unwrap_or(0), Ordering::Relaxed);
    s.gone.store(v.get(15).copied().unwrap_or(0), Ordering::Relaxed);
    s.gone_bytes.store(v.get(16).copied().unwrap_or(0), Ordering::Relaxed);
    s.made.store(v.get(17).copied().unwrap_or(0), Ordering::Relaxed);
    s.made_bytes.store(v.get(18).copied().unwrap_or(0), Ordering::Relaxed);
    if was_empty && v[0] > 0 {
        s.available.notify_waiters();
    }
}

/// Sink the owner registers for a stream subscription on another node: sends whole chunks over
/// RPC within the credit (in chunks) that node grants.
pub(crate) struct RemoteChunkSink {
    pub sub: u64,
    pub tx: mpsc::Sender<crate::rpc::Frame>,
    pub credit: AtomicU32,
    pub max_bytes: usize,
    pub paused: Arc<AtomicBool>,
}

impl ChunkSink for RemoteChunkSink {
    fn has_credit(&self) -> bool {
        !self.paused.load(Ordering::Acquire) && self.credit.load(Ordering::Acquire) > 0 && self.tx.capacity() > 64
    }
    fn max_bytes(&self) -> usize {
        self.max_bytes
    }
    fn deliver(&self, c: Chunk) {
        let _ = self.credit.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
        let head = serde_json::to_value(Push::Chunk { sub: self.sub, first: c.first, next: c.next, committed: c.committed }).unwrap_or(Value::Null);
        let blobs = c.entries.iter().map(Entry::stored).collect();
        let _ = self.tx.try_send(crate::rpc::Frame { kind: crate::rpc::PUSH, id: 0, head, blobs });
    }
    fn cancelled(&self) {
        // Paused: the stream is moving, and the subscriber is told `Moved` instead.
        if !self.paused.load(Ordering::Acquire) {
            let head = serde_json::to_value(Push::Cancelled { sub: self.sub }).unwrap_or(Value::Null);
            let _ = self.tx.try_send(crate::rpc::Frame { kind: crate::rpc::PUSH, id: 0, head, blobs: vec![] });
        }
    }
}

/// Sink the owner registers for a consumer on another node: sends deliveries over RPC within
/// the credit that node grants.
pub(crate) struct RemoteSink {
    pub sub: u64,
    pub tx: mpsc::Sender<crate::rpc::Frame>,
    pub credit: AtomicU32,
    pub paused: Arc<AtomicBool>,
    /// Sent, and not granted anew yet: waiting at that node, or on the way there. The client has the ones before.
    pub sent: Mutex<VecDeque<u64>>,
}

impl RemoteSink {
    /// The client has got `n` more.
    pub(crate) fn grant(&self, n: u32) {
        let mut sent = self.sent.lock();
        let n = (n as usize).min(sent.len());
        sent.drain(..n);
    }

    fn push(&self, ev: Push, blobs: Vec<Bytes>) {
        let head = serde_json::to_value(ev).unwrap_or(Value::Null);
        let _ = self.tx.try_send(crate::rpc::Frame { kind: crate::rpc::PUSH, id: 0, head, blobs });
    }
}

impl ConsumerSink for RemoteSink {
    fn has_credit(&self) -> bool {
        !self.paused.load(Ordering::Acquire) && self.credit.load(Ordering::Acquire) > 0 && self.tx.capacity() > 16
    }
    fn deliver(&self, d: Delivery) {
        let _ = self.credit.try_update(Ordering::AcqRel, Ordering::Acquire, |c| c.checked_sub(1));
        self.sent.lock().push_back(d.seq);
        let ev = Push::Deliver { sub: self.sub, seq: d.seq, redelivered: d.redelivered, delivery_count: d.delivery_count, remaining: d.remaining };
        self.push(ev, vec![encode_msg(&d.msg)]);
    }
    fn cancelled(&self, _tag: &str) {
        if !self.paused.load(Ordering::Acquire) {
            self.push(Push::Cancelled { sub: self.sub }, vec![]);
        }
    }
    fn unseen(&self) -> Vec<u64> {
        self.sent.lock().iter().copied().collect()
    }
    fn activated(&self, _tag: &str, active: bool) {
        self.push(Push::Activated { sub: self.sub, active }, vec![]);
    }
    fn timed_out(&self, _tag: &str, timeout_ms: u64) {
        self.push(Push::TimedOut { sub: self.sub, timeout_ms }, vec![]);
    }
}
