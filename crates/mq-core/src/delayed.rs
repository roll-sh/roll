//! `x-delayed-message` exchanges: messages with an `x-delay` header wait here, durably when
//! persistent, then route like the exchange's `x-delayed-type`. One leaves the log once the queues
//! it goes to have it.
//!
//! What holds them takes a queue's commands, as far as they apply. So in a cluster one node runs it,
//! as it does a queue, and the others pass on to it.
//!
//! The log is named after the exchange, and one that's declared again has the same. Its name is written
//! there (`generation`): what's before another one's name belonged to an exchange that was deleted. That
//! holds for what this version wrote, which has something behind the message. A node of an older version
//! writes no name, so nobody can tell which exchange its messages were for: they're kept.

use crate::cluster::QueueStart;
use crate::error::Result;
use crate::gate::{Gate, Pass};
use crate::log::Log;
use crate::message::{Message, MessageRef};
use crate::meta::{self, kind};
use crate::queue::engine::QueueHost;
use crate::queue::letters::{Arrived, Handed, Tell, wait_after};
use crate::queue::passed::{Known, Number, Numbers};
use crate::queue::{ConfirmTicket, Passed, PublishResult, QueueCmd, QueueConfig, QueueHandle, QueueMeta, QueueRef, QueueShared, QueueType};
use crate::value::{FieldTable, get_u8, get_u32, get_u64};
use crate::vhost::VHost;
use anyhow::{Context, ensure};
use bytes::{BufMut, Bytes, BytesMut};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::warn;

const MAILBOX: usize = 1024;
/// The most messages on their way at a time: a vhost that stops waits for them.
const FIRE: usize = 1024;
/// And the most bytes that go at once, all copies together.
const FIRE_BYTES: usize = 16 << 20;
/// How long it goes on finding out where they go before others get the thread; the rest comes right after.
const FIRES_FOR: std::time::Duration = std::time::Duration::from_millis(20);
/// How long it waits for those on their way when it's asked to stop.
const LAST_ONES: Duration = Duration::from_secs(1);
/// How long a message waits for somebody to hold it.
const ANSWERS_WITHIN: Duration = Duration::from_secs(10);
/// How long opening the log may take. What's sent to the exchange waits meanwhile.
const OPENS_WITHIN: Duration = Duration::from_secs(10);
/// How often it looks whether this node knows enough to send a message on.
const LOOK_AGAIN: u64 = 20;
/// After it couldn't start, or its log couldn't be opened.
const AGAIN: Duration = Duration::from_secs(1);
/// Behind a message that has no number ([`Number::encode`] begins with another byte).
const NO_NUMBER: u8 = 2;
/// Messages are told apart by where they are in the log. Those that aren't in it are counted from here.
const LOOSE: u64 = 1 << 63;

/// How a vhost reaches what holds its exchange's messages, which starts in the background.
pub(crate) struct Delayed {
    /// The exchange's row's.
    pub generation: String,
    vhost: Weak<VHost>,
    exchange: String,
    queue: watch::Receiver<Option<QueueRef>>,
    /// The last message found nobody to take it.
    refuses: Arc<AtomicBool>,
    starting: tokio::task::JoinHandle<()>,
}

impl Drop for Delayed {
    fn drop(&mut self) {
        self.starting.abort();
    }
}

impl Delayed {
    pub fn start(vh: &Arc<VHost>, exchange: &str, durable: bool, generation: &str) -> Delayed {
        let (tell, queue) = watch::channel(None);
        let (me, name, named) = (Arc::downgrade(vh), exchange.to_string(), generation.to_string());
        let starting = tokio::spawn(async move {
            let mut told = false;
            while let Some(vh) = me.upgrade() {
                match start(&vh, &name, durable, &named).await {
                    Ok(q) => {
                        tell.send_replace(Some(q));
                        return;
                    }
                    Err(e) if !std::mem::replace(&mut told, true) => warn!(vhost = %vh.name, exchange = %name, error = %e, "a delayed exchange can't start; trying again"),
                    Err(_) => {}
                }
                drop(vh);
                tokio::time::sleep(AGAIN).await;
            }
        });
        Delayed { generation: generation.into(), vhost: Arc::downgrade(vh), exchange: exchange.into(), queue, refuses: Arc::default(), starting }
    }

    fn queue(&self) -> Option<QueueRef> {
        self.queue.borrow().clone()
    }

    /// Hold a message. If nobody takes it for too long its sender hears no, and for as long as that lasts the
    /// next ones do at once: they'd hold up whatever else comes from there.
    pub async fn schedule(&self, msg: Message, confirm: Option<ConfirmTicket>) {
        let until = Instant::now() + if self.refuses.load(Ordering::Relaxed) { AGAIN / 10 } else { ANSWERS_WITHIN };
        // One that nobody waits for is numbered all the same, and says what its node knows.
        let (tell, stored) = oneshot::channel();
        let ticket = ConfirmTicket::new(move |ok| {
            let _ = tell.send(ok);
        });
        let mut queue = self.queue.clone();
        let sent = tokio::time::timeout_at(until, async move {
            match queue.wait_for(Option::is_some).await.ok().and_then(|q| q.clone()) {
                Some(q) => q.publish(Arc::new(msg), Some(ticket)).await.is_ok(),
                None => false,
            }
        });
        if sent.await != Ok(true) {
            self.refuses.store(true, Ordering::Relaxed);
            return;
        }
        let refuses = self.refuses.clone();
        tokio::spawn(async move {
            let stored = tokio::time::timeout_at(until.max(Instant::now() + AGAIN), stored).await;
            refuses.store(stored.is_err(), Ordering::Relaxed);
            if let Some(c) = confirm {
                c.settle(matches!(stored, Ok(Ok(true))));
            }
        });
    }

    /// Stop, for now. What waits stays in the log.
    pub async fn stop(&self) {
        self.starting.abort();
        if let Some(q) = self.queue() {
            q.stop().await;
        }
    }

    /// The exchange is deleted, and so is its row.
    pub fn delete(&self) {
        self.starting.abort();
        let placement = self.vhost.upgrade().and_then(|vh| vh.broker().placement());
        match (placement, self.queue()) {
            (Some(p), Some(q)) if q.meta.durable => p.forget_delayed(&q.meta.vhost, &q.meta.name),
            (Some(p), None) => p.forget_delayed(&self.vhost_name(), &self.exchange),
            (_, Some(q)) => drop(tokio::spawn(async move {
                let (reply, _) = oneshot::channel();
                let _ = q.send(QueueCmd::Delete { if_unused: false, if_empty: false, reply }).await;
            })),
            (None, None) => {}
        }
    }

    fn vhost_name(&self) -> String {
        self.vhost.upgrade().map(|vh| vh.name.clone()).unwrap_or_default()
    }

    /// Nothing waits here for its time. (What another node holds is that one's.)
    pub fn is_idle(&self) -> bool {
        let Some(q) = self.queue() else { return false };
        q.shared.ready.load(Ordering::Relaxed) == 0 || self.vhost.upgrade().and_then(|vh| vh.broker().placement()).is_some_and(|p| q.meta.durable && !p.runs_delayed(&q.meta.vhost, &q.meta.name))
    }

    pub fn bytes(&self) -> u64 {
        self.queue().map_or(0, |q| q.shared.log_bytes.load(Ordering::Relaxed))
    }
}

struct Host(Weak<VHost>);

impl QueueHost for Host {
    fn hand_over(&self, _: String, _: Vec<Handed>, _: String, _: Pass) {}
    fn gate(&self) -> Gate {
        self.0.upgrade().map(|vh| vh.gate.clone()).unwrap_or_default()
    }
    fn queue_removed(&self, _: &str) {}
}

/// Start what holds the exchange's messages, here or wherever the cluster has it.
async fn start(vh: &Arc<VHost>, exchange: &str, durable: bool, generation: &str) -> Result<QueueRef> {
    let meta = QueueMeta {
        name: exchange.into(),
        vhost: vh.name.clone(),
        durable,
        auto_delete: false,
        exclusive_owner: None,
        arguments: FieldTable::new(),
        created_at: 0,
        generation: generation.into(),
    };
    let start = QueueStart {
        meta,
        kind: QueueType::Classic,
        config: QueueConfig::default(),
        log_key: format!("d/{}/{}", vh.name, exchange),
        durable,
        host: Arc::new(Host(Arc::downgrade(vh))),
        partition: 0,
        delayed: Some(Arc::downgrade(vh)),
    };
    let broker = vh.broker();
    match broker.placement() {
        Some(p) if start.placeable() => p.start(start).await,
        _ => start.spawn_local(broker.logs.as_ref(), 0).await,
    }
}

/// Run it on this node.
pub(crate) async fn spawn(s: &QueueStart, vhost: Weak<VHost>) -> anyhow::Result<QueueRef> {
    let vh = vhost.upgrade().ok_or_else(|| anyhow::anyhow!("vhost gone"))?;
    // One at a time: they'd share the log.
    let turn = vh.broker().delayed_turn(&s.log_key).lock_owned().await;
    let shared = Arc::new(QueueShared::default());
    let (tell, told) = mpsc::unbounded_channel();
    let mut actor = Actor {
        vhost,
        exchange: s.meta.name.clone(),
        generation: s.meta.generation.clone(),
        log_key: s.durable.then(|| s.log_key.clone()),
        host: s.host.clone(),
        shared: shared.clone(),
        log: None,
        pending: BTreeMap::new(),
        ahead: BTreeMap::new(),
        look_at: 0,
        out: HashMap::new(),
        tell,
        persisted: BTreeMap::new(),
        sent: Vec::new(),
        numbers: Numbers::new(),
        next_seq: 0,
        next_loose: LOOSE,
        held_until: 0,
        open_after: Instant::now(),
        in_vain: 0,
        _turn: turn,
    };
    actor.open().await?;
    actor.settle().await;
    actor.count();
    let (tx, rx) = mpsc::channel(MAILBOX);
    tokio::spawn(actor.run(rx, told));
    Ok(Arc::new(QueueHandle::new(s.meta.clone(), QueueType::Classic, shared, tx)))
}

/// Whether an exchange's row is a delayed one's.
pub(crate) fn is_delayed(row: &Value) -> bool {
    row["type"] == "x-delayed-message"
}

/// For how long a message is to wait.
pub(crate) fn delay_ms(msg: &Message) -> Option<u64> {
    let ms = msg.props.header("x-delay")?.as_i64()?;
    u64::try_from(ms).ok().filter(|ms| *ms > 0)
}

struct Held {
    msg: MessageRef,
    /// Queues that have it already, and how often it was sent.
    at: Vec<String>,
    tries: u32,
    /// While it's on its way: a vhost that stops waits until it's off the log too.
    pass: Option<Arc<Pass>>,
    /// What its sender knew of the metadata: with less it could miss a queue.
    needs: u64,
}

impl Held {
    fn new(msg: MessageRef, needs: u64) -> Self {
        Held { msg, at: Vec::new(), tries: 0, pass: None, needs }
    }
}

/// A message in the log.
struct Stored {
    idx: u64,
    due: u64,
    msg: Message,
    /// An older version wrote it.
    older: bool,
}

struct Publish {
    msg: MessageRef,
    confirm: Option<ConfirmTicket>,
    reply: Option<oneshot::Sender<PublishResult>>,
    passed: Option<Box<Passed>>,
}

struct Actor {
    vhost: Weak<VHost>,
    exchange: String,
    generation: String,
    log_key: Option<String>,
    host: Arc<dyn QueueHost>,
    shared: Arc<QueueShared>,
    log: Option<Arc<dyn Log>>,
    /// By when they're due.
    pending: BTreeMap<(u64, u64), Held>,
    /// Those that are due and whose sender knew more of the metadata than this node does, by how much that was, and when it looks
    /// again. Nobody waits behind them.
    ahead: BTreeMap<(u64, u64, u64), Held>,
    look_at: u64,
    /// Those sent on that haven't arrived yet, and who tells.
    out: HashMap<u64, Held>,
    tell: mpsc::UnboundedSender<(u64, Arrived)>,
    /// Those in the log, with the seq that a record of their removal names.
    persisted: BTreeMap<u64, u64>,
    /// Those in the log that have arrived, which it doesn't say yet.
    sent: Vec<u64>,
    numbers: Numbers,
    next_seq: u64,
    next_loose: u64,
    /// Until then the vhost has to wait ([`crate::pace`]).
    held_until: u64,
    /// When a log that couldn't be opened is tried again.
    open_after: Instant,
    in_vain: u32,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

fn encode_add(seq: u64, due: u64, msg: &Message, passed: Option<Number>) -> Bytes {
    let mut b = BytesMut::with_capacity(42 + msg.encoded_len());
    b.put_u8(1);
    b.put_u64(seq);
    b.put_u64(due);
    msg.encode(&mut b);
    match passed {
        Some(number) => number.encode(&mut b),
        None => b.put_u8(NO_NUMBER),
    }
    b.freeze()
}

fn encode_remove(seqs: &[u64]) -> Bytes {
    let mut b = BytesMut::with_capacity(5 + seqs.len() * 8);
    b.put_u8(2);
    b.put_u32(seqs.len() as u32);
    for s in seqs {
        b.put_u64(*s);
    }
    b.freeze()
}

fn encode_name(generation: &str) -> Bytes {
    let mut b = BytesMut::with_capacity(1 + generation.len());
    b.put_u8(3);
    b.put_slice(generation.as_bytes());
    b.freeze()
}

impl Actor {
    /// Open the log and go by what's in it. Those on their way stay on their way.
    async fn open(&mut self) -> anyhow::Result<()> {
        let Some(key) = self.log_key.clone() else { return Ok(()) };
        self.log = None;
        let vh = self.vhost.upgrade().ok_or_else(|| anyhow::anyhow!("vhost gone"))?;
        let broker = vh.broker();
        self.still_there(&vh).await?;
        let log = tokio::time::timeout(OPENS_WITHIN, broker.logs.open(&key, 0)).await.context("the log doesn't open")??;
        let (first, next) = log.bounds();
        // By seq, as records of their removal name them.
        let mut live: HashMap<u64, Stored> = HashMap::new();
        let mut numbers = Vec::new();
        let mut name = None;
        let mut at = first;
        while at < next {
            let batch = log.read(at, 4096, 32 << 20).await?;
            if batch.is_empty() {
                break;
            }
            for (idx, mut data) in batch {
                at = idx + 1;
                match get_u8(&mut data)? {
                    1 => {
                        let seq = get_u64(&mut data)?;
                        let due = get_u64(&mut data)?;
                        let msg = Message::decode(&mut data)?;
                        live.insert(seq, Stored { idx, due, msg, older: data.is_empty() });
                        self.next_seq = self.next_seq.max(seq + 1);
                        numbers.extend(Number::decode(&mut data).map(|n| (n, idx)));
                    }
                    2 => {
                        for _ in 0..get_u32(&mut data)? {
                            live.remove(&get_u64(&mut data)?);
                        }
                    }
                    3 => {
                        if is_other(&name, &data) {
                            live.retain(|_, m| m.older);
                            numbers.clear();
                        }
                        name = Some(data);
                    }
                    _ => {}
                }
            }
        }
        // Again, now that the log is this one's: opening may have taken long, and the exchange there is now may
        // have had the log before. Whoever opens it from here on keeps this one from writing there.
        self.still_there(&vh).await?;
        ensure!(self.host.owns(), "the exchange is moving to another node");
        // Older versions give neither an exchange's row nor its log a name. In doubt what's in the log is kept.
        if self.has_name() && name.as_deref() != Some(self.generation.as_bytes()) {
            let mut records = Vec::new();
            if is_other(&name, self.generation.as_bytes()) {
                let dropped: Vec<u64> = live.extract_if(|_, m| !m.older).map(|(seq, _)| seq).collect();
                numbers.clear();
                // Written down, too: they may stay in the log behind one that's kept, without the name they were under.
                records.push(encode_remove(&dropped));
            }
            records.push(encode_name(&self.generation));
            let first = log.append(records).await?;
            if is_other(&name, self.generation.as_bytes()) {
                let _ = log.truncate_prefix(live.values().map(|m| m.idx).min().unwrap_or(first)).await;
            }
        }
        // Nobody here knows what their senders knew: no more than there was by now.
        let needs = if live.is_empty() { 0 } else { broker.meta.changes_since(i64::MAX).await?.1.max(0) as u64 };
        let mut had = HashMap::new();
        self.pending.extend(std::mem::take(&mut self.ahead).into_iter().map(|((_, due, id), h)| ((due, id), h)));
        for ((due, id), h) in std::mem::take(&mut self.pending) {
            if id < LOOSE {
                had.insert(id, (due, h));
            } else {
                self.pending.insert((due, id), h);
            }
        }
        self.persisted.clear();
        for (seq, Stored { idx, due, msg, .. }) in live {
            self.persisted.insert(idx, seq);
            if !self.out.contains_key(&idx) && !self.sent.contains(&idx) {
                let (due, h) = had.remove(&idx).unwrap_or_else(|| (due, Held::new(Arc::new(msg), needs)));
                self.pending.insert((due, idx), h);
            }
        }
        self.sent.retain(|idx| self.persisted.contains_key(idx));
        numbers.into_iter().for_each(|(n, idx)| self.numbers.store(n, idx));
        self.log = Some(log);
        Ok(())
    }

    /// Whether the exchange there is now is this one.
    async fn still_there(&self, vh: &VHost) -> anyhow::Result<()> {
        let there = self.named_by_row(vh).await?.is_some_and(|g| meta::same_exchange(&g, &self.generation));
        ensure!(there, "exchange '{}' has been deleted or declared again", self.exchange);
        Ok(())
    }

    /// The generation of the delayed exchange there is.
    async fn named_by_row(&self, vh: &VHost) -> anyhow::Result<Option<String>> {
        let row = vh.broker().meta.get(kind::EXCHANGE, &meta::key(&[&vh.name, &self.exchange])).await?;
        Ok(row.filter(is_delayed).map(|r| meta::generation_of(&r).to_string()))
    }

    fn has_name(&self) -> bool {
        self.generation != meta::NO_GENERATION
    }

    /// Append to the log. After a failure it's opened again: another node may have taken it, and whether
    /// the records are there is up to the log.
    async fn store(&mut self, records: Vec<Bytes>) -> Option<u64> {
        if self.log.is_none() {
            self.open_again().await;
        }
        let e = match self.log.as_ref()?.append(records).await {
            Ok(first) => return Some(first),
            Err(e) => e,
        };
        warn!(exchange = %self.exchange, error = %e, "a delayed exchange couldn't write to its log");
        self.log = None;
        self.open_again().await;
        None
    }

    async fn open_again(&mut self) {
        if Instant::now() < self.open_after {
            return;
        }
        // Without the lease it's another node's.
        let opened = if self.host.owns() { self.open().await } else { Err(anyhow::anyhow!("it's moving to another node")) };
        if let Err(e) = opened {
            warn!(exchange = %self.exchange, error = format!("{e:#}"), "a delayed exchange can't open its log");
            self.open_after = Instant::now() + AGAIN * 2u32.pow(self.in_vain.min(4));
            self.in_vain += 1;
        } else {
            self.in_vain = 0;
        }
    }

    fn count(&self) {
        self.shared.ready.store((self.pending.len() + self.ahead.len() + self.out.len()) as u64, Ordering::Relaxed);
        self.shared.leaving.store(self.out.len() as u64, Ordering::Relaxed);
        self.shared.log_bytes.store(self.log.as_ref().map(|l| l.bytes()).unwrap_or(0), Ordering::Relaxed);
    }

    async fn run(mut self, mut rx: mpsc::Receiver<QueueCmd>, mut told: mpsc::UnboundedReceiver<(u64, Arrived)>) {
        let gate = self.host.gate();
        let mut next = None;
        loop {
            // The gate is for what fell due while the vhost was down: it waits until its queues are there.
            let now = crate::now_ms();
            let next_due = self.pending.first_key_value().map(|((d, _), _)| *d).into_iter().chain((!self.ahead.is_empty()).then_some(self.look_at));
            let next_due = next_due.min().map(|d| d.max(self.held_until));
            let sleep = Duration::from_millis(next_due.map_or(3_600_000, |d| d.saturating_sub(now)));
            let room = self.out.len() < FIRE;
            let due = async {
                tokio::time::sleep(sleep).await;
                gate.opened().await
            };
            let unsettled = !self.sent.is_empty() || self.log_key.is_some() && self.log.is_none();
            let open_after = self.open_after;
            if next.is_none() {
                tokio::select! {
                    cmd = rx.recv() => match cmd {
                        Some(cmd) => next = Some(cmd),
                        None => return,
                    },
                    Some(a) = told.recv() => self.arrived(Some(a), &mut told).await,
                    pass = due, if room => self.fire(pass).await,
                    _ = tokio::time::sleep_until(open_after), if unsettled => self.settle().await,
                }
            }
            match next.take() {
                Some(QueueCmd::Publish { msg, confirm, reply, passed }) => {
                    let mut batch = vec![Publish { msg, confirm, reply, passed }];
                    while batch.len() < MAILBOX && let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            QueueCmd::Publish { msg, confirm, reply, passed } => batch.push(Publish { msg, confirm, reply, passed }),
                            other => {
                                next = Some(other);
                                break;
                            }
                        }
                    }
                    self.add(batch).await;
                }
                Some(QueueCmd::Stop { reply }) => {
                    let until = Instant::now() + LAST_ONES;
                    while !self.out.is_empty() && let Ok(Some(a)) = tokio::time::timeout_at(until, told.recv()).await {
                        self.arrived(Some(a), &mut told).await;
                    }
                    drop(self);
                    let _ = reply.send(());
                    return;
                }
                Some(QueueCmd::Delete { reply, .. }) => {
                    if let Err(e) = self.empty().await {
                        warn!(exchange = %self.exchange, error = format!("{e:#}"), "a deleted exchange's messages are still stored");
                    }
                    drop(self);
                    let _ = reply.send(Ok(0));
                    return;
                }
                // Whoever waits for an answer hears that there is none.
                Some(_) | None => {}
            }
            self.count();
        }
    }

    /// The exchange is deleted. In a cluster another node may have the log by now, for the next exchange of
    /// this name: only what's written as the log's owner is safe there.
    async fn empty(&mut self) -> anyhow::Result<()> {
        let (Some(vh), Some(log)) = (self.vhost.upgrade(), self.log.take()) else { return Ok(()) };
        // Whoever said so may be behind.
        if self.named_by_row(&vh).await?.is_some_and(|g| meta::same_exchange(&g, &self.generation)) {
            return Ok(());
        }
        if vh.broker().placement().is_none() {
            return log.destroy().await;
        }
        let seqs: Vec<u64> = self.persisted.values().copied().collect();
        let at = log.append(vec![encode_remove(&seqs), encode_name("")]).await?;
        log.truncate_prefix(at + 1).await?;
        Ok(())
    }

    /// Whoever sent this knows another exchange of this name than the one this is. If there is that one now, this
    /// goes on as that: what's been held so far was the deleted one's.
    async fn become_other(&mut self, generation: &str) -> anyhow::Result<()> {
        let vh = self.vhost.upgrade().ok_or_else(|| anyhow::anyhow!("vhost gone"))?;
        let there = self.named_by_row(&vh).await?;
        if there.as_ref().is_some_and(|g| meta::same_exchange(g, &self.generation)) {
            return Ok(());
        }
        ensure!(there.is_some_and(|g| g == generation), "exchange '{}' has been deleted", self.exchange);
        self.generation = generation.into();
        self.pending.clear();
        self.ahead.clear();
        self.out.clear();
        self.open().await
    }

    async fn add(&mut self, batch: Vec<Publish>) {
        let now = crate::now_ms();
        let other = batch.iter().rev().filter_map(|p| p.passed.as_ref()).map(|p| &p.generation).find(|g| !g.is_empty() && *g != meta::NO_GENERATION && **g != self.generation).cloned();
        if let Some(other) = other
            && let Err(e) = self.become_other(&other).await
        {
            // Their senders hear no.
            warn!(exchange = %self.exchange, error = format!("{e:#}"), "messages for a delayed exchange are refused");
            return;
        }
        let (mut records, mut stored, mut loose, mut told) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut numbers = HashSet::new();
        for Publish { msg, confirm, reply, passed } in batch {
            let number = passed.as_ref().map(|p| p.number);
            let known = number.is_some_and(|n| self.numbers.look(n) != Known::New);
            told.push((confirm, reply, known));
            if known || number.is_some_and(|n| !numbers.insert((n.from, n.n))) {
                continue;
            }
            let due = now + delay_ms(&msg).unwrap_or(0);
            let needs = passed.map_or_else(|| self.host.seen(), |p| p.seen);
            if self.log_key.is_some() && msg.props.persistent() {
                records.push(encode_add(self.next_seq, due, &msg, number));
                stored.push((due, self.next_seq, number, Held::new(msg, needs)));
                self.next_seq += 1;
            } else {
                loose.push((due, number, Held::new(msg, needs)));
            }
        }
        let first = if records.is_empty() { Some(0) } else { self.store(records).await };
        if let Some(first) = first {
            for (idx, (due, seq, number, held)) in (first..).zip(stored) {
                self.persisted.insert(idx, seq);
                self.pending.insert((due, idx), held);
                number.into_iter().for_each(|n| self.numbers.store(n, idx));
            }
            for (due, number, held) in loose {
                self.pending.insert((due, self.next_loose), held);
                number.into_iter().for_each(|n| self.numbers.store(n, self.next_loose));
                self.next_loose += 1;
            }
        }
        for (confirm, reply, known) in told {
            let ok = known || first.is_some();
            if let Some(c) = confirm {
                c.settle(ok);
            }
            if let Some(reply) = reply {
                let _ = reply.send(if ok { PublishResult::Accepted } else { PublishResult::Failed });
            }
        }
    }

    /// Send on what is due. (While a queue's mailbox is full this waits for it, and nothing else is heard here,
    /// no `Stop` either. At most [`FIRE`] are on their way, so that hardly happens.)
    async fn fire(&mut self, pass: Pass) {
        let Some(vh) = self.vhost.upgrade() else { return };
        let now = crate::now_ms();
        let ready = self.host.owns() && (self.log.is_some() || self.log_key.is_none());
        let Some(ex) = vh.exchange(&self.exchange).filter(|_| ready) else {
            self.held_until = now + LOOK_AGAIN;
            return;
        };
        if let Some(wait) = vh.pace.wait() {
            self.held_until = now + wait.as_millis() as u64;
            return;
        }
        // (Whoever knows as much as one needs knows what's needed by those that need less. To ask takes a while: once for all of them, if
        // it can be.)
        let (mut known, mut unknown) = (self.ahead.last_key_value().map(|(k, _)| k.0).filter(|most| self.host.knows(*most)), u64::MAX);
        while let Some(first) = self.ahead.first_entry() {
            let needs = first.key().0;
            if known.is_none_or(|k| needs > k) {
                if !self.host.knows(needs) {
                    unknown = needs;
                    break;
                }
                known = Some(needs);
            }
            let ((_, due, id), h) = first.remove_entry();
            self.pending.insert((due, id), h);
        }
        let pass = Arc::new(pass);
        let mut due = Vec::new();
        let (mut copies, mut bytes) = (0, 0);
        let began = std::time::Instant::now();
        while self.out.len() < FIRE
            && (due.is_empty() || began.elapsed() < FIRES_FOR)
            && copies < FIRE
            && bytes < FIRE_BYTES
            && let Some(first) = self.pending.first_entry()
            && first.key().0 <= now
        {
            let ((at, id), mut h) = first.remove_entry();
            if known.is_none_or(|k| h.needs > k) && h.needs < unknown {
                if self.host.knows(h.needs) { known = Some(h.needs) } else { unknown = h.needs }
            }
            if h.needs >= unknown {
                self.ahead.insert((h.needs, at, id), h);
                continue;
            }
            h.tries += 1;
            h.pass = Some(pass.clone());
            let to = vh.route(&ex, &h.msg).unwrap_or_default().iter().filter(|q| !h.at.contains(q)).count();
            copies += to;
            bytes += to.max(1) * h.msg.size();
            due.push(Handed { msg: h.msg.clone(), at: h.at.clone(), tries: h.tries, keep: false, tell: Tell::new(id, &self.tell) });
            self.out.insert(id, h);
        }
        self.look_at = now + LOOK_AGAIN;
        vh.send_due(&ex, due).await;
    }

    /// Forget what has arrived, and try the rest again later.
    async fn arrived(&mut self, first: Option<(u64, Arrived)>, told: &mut mpsc::UnboundedReceiver<(u64, Arrived)>) {
        // Let go of below, once the log has it.
        let mut passes = Vec::new();
        let mut next = first;
        while let Some((id, a)) = next.take().or_else(|| told.try_recv().ok()) {
            let Some(mut h) = self.out.remove(&id) else { continue };
            passes.extend(h.pass.take());
            // (One that's gone from the log was sent on by another node, too, which had it meanwhile.)
            let gone = id < LOOSE && !self.persisted.contains_key(&id);
            if a.done || gone {
                if id < LOOSE && !gone {
                    self.sent.push(id);
                }
                continue;
            }
            for q in a.at {
                if !h.at.contains(&q) {
                    h.at.push(q);
                }
            }
            self.pending.insert((crate::now_ms() + wait_after(h.tries).as_millis() as u64, id), h);
        }
        self.settle().await;
        drop(passes);
    }

    /// Write down which ones have arrived.
    async fn settle(&mut self) {
        if self.log_key.is_some() && self.log.is_none() {
            self.open_again().await;
        }
        if self.sent.is_empty() || self.log.is_none() {
            return;
        }
        let seqs: Vec<u64> = self.sent.iter().filter_map(|idx| self.persisted.get(idx).copied()).collect();
        let mut records = vec![encode_remove(&seqs)];
        // At the end again, or it would keep everything after it in the log.
        if self.has_name() {
            records.push(encode_name(&self.generation));
        }
        let end = records.len() as u64;
        let Some(first) = self.store(records).await else { return };
        for idx in self.sent.drain(..) {
            self.persisted.remove(&idx);
        }
        let named = self.has_name().then_some(first + 1);
        let oldest = self.persisted.first_key_value().map_or(first + end, |(idx, _)| *idx);
        if let Some(log) = &self.log {
            let _ = log.truncate_prefix(named.map_or(oldest, |n| oldest.min(n))).await;
        }
    }
}

/// Whether the log was named after another exchange than `name` says.
fn is_other(was: &Option<Bytes>, name: &[u8]) -> bool {
    was.as_ref().is_some_and(|w| !w.is_empty() && w[..] != *name)
}
