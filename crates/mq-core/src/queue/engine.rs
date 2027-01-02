//! The classic/quorum queue actor.
//!
//! Commands are processed in batches: everything that is waiting in the mailbox is applied,
//! the resulting log records are appended in one write (group commit), and only then are
//! publisher confirms settled and messages delivered — so a delivered or confirmed persistent
//! message is always durable.
//!
//! A dead-lettered message leaves its queue once the next one has it ([`super::letters`]).

use super::config::DeadLetterStrategy;
use super::letters::{Arrived, Handed, Letters, OUT, OUT_BYTES};
use super::passed::{Known, Numbers};
use super::*;
use crate::deadletter::{self, Reason};
use crate::error::{ACCESS_REFUSED, AmqpError};
use crate::gate::{Gate, Pass};
use crate::log::{Durable, Log};
use crate::message::Message;
use crate::pace::{OVER_LENGTH, Pace};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Weak;
use std::time::Duration;
use tokio::time::Instant;
use tracing::warn;

/// What a queue needs from its vhost.
pub trait QueueHost: Send + Sync + 'static {
    /// Pass dead letters on through `exchange` (asynchronously), in this order, keeping `pass`
    /// until each of them has told how far it came.
    fn hand_over(&self, exchange: String, letters: Vec<Handed>, from_queue: String, pass: Pass);
    /// A dead letter was given up: `from_queue` has no room to keep it.
    fn letter_dropped(&self, _exchange: &str, _from_queue: &str, _why: &str) {}
    /// When messages may be passed on.
    fn gate(&self) -> Gate {
        Gate::default()
    }
    /// Whether it's still this node that runs it.
    fn owns(&self) -> bool {
        true
    }
    /// How far this node's clients may know the metadata, as a version, and whether what runs here goes by at
    /// least that.
    fn seen(&self) -> u64 {
        0
    }
    fn knows(&self, _seen: u64) -> bool {
        true
    }
    /// How fast they may be.
    fn pace(&self) -> Arc<Pace> {
        Arc::default()
    }
    /// The queue deleted itself (auto-delete, `x-expires`) or was deleted.
    fn queue_removed(&self, name: &str);
}

const MAILBOX: usize = 4096;
const BATCH: usize = 512;
const CONSUMER_TIMEOUT_CHECK: Duration = Duration::from_secs(5);
/// How long acks with nothing else to write wait for company before their log write, and how
/// many make the write worth it at once. A consumer acking one message at a time would
/// otherwise cost a log write per ack.
const SETTLE_DELAY: Duration = Duration::from_millis(10);
const SETTLE_GROUP: usize = 512;
/// How often a queue with letters on their way brings its numbers up to date.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

// ── log records ──

pub(crate) enum Record {
    /// `passed`, if another node passed it on, is behind the message.
    Enqueue { seq: u64, delivery_count: u32, msg: MessageRef, passed: Option<Number> },
    /// `unstored`: those of them whose write failed, though it may have landed. They're behind the others.
    Settle { seqs: Vec<u64>, unstored: Vec<u64> },
    /// Back in the queue, or `leaving` it for good (`at-least-once`). That's an extra byte at the
    /// end: a version that doesn't know it hands the message out again.
    Returned { seq: u64, delivery_count: u32, leaving: Option<Reason> },
    /// A requeued message changed by AMQP 1.0's `modified` outcome: replaces the logged one.
    Modified { seq: u64, delivery_count: u32, msg: MessageRef },
}

impl Record {
    pub(crate) fn encode(&self) -> Bytes {
        let mut b = BytesMut::new();
        match self {
            Record::Enqueue { seq, delivery_count, msg, passed } => {
                b.reserve(38 + msg.encoded_len());
                b.put_u8(1);
                b.put_u64(*seq);
                b.put_u32(*delivery_count);
                msg.encode(&mut b);
                if let Some(number) = passed {
                    number.encode(&mut b);
                }
            }
            Record::Settle { seqs, unstored } => {
                b.put_u8(2);
                let mut put = |list: &[u64]| {
                    b.put_u32(list.len() as u32);
                    list.iter().for_each(|s| b.put_u64(*s));
                };
                put(seqs);
                if !unstored.is_empty() {
                    put(unstored);
                }
            }
            Record::Returned { seq, delivery_count, leaving } => {
                b.put_u8(3);
                b.put_u64(*seq);
                b.put_u32(*delivery_count);
                if let Some(reason) = leaving {
                    b.put_u8(reason.code());
                }
            }
            Record::Modified { seq, delivery_count, msg } => {
                b.reserve(13 + msg.encoded_len());
                b.put_u8(4);
                b.put_u64(*seq);
                b.put_u32(*delivery_count);
                msg.encode(&mut b);
            }
        }
        b.freeze()
    }

    pub(crate) fn decode(mut b: Bytes) -> anyhow::Result<Self> {
        use crate::value::{get_u8, get_u32, get_u64};
        Ok(match get_u8(&mut b)? {
            1 => {
                let seq = get_u64(&mut b)?;
                let delivery_count = get_u32(&mut b)?;
                let msg = Arc::new(Message::decode(&mut b)?);
                Record::Enqueue { seq, delivery_count, msg, passed: Number::decode(&mut b) }
            }
            2 => {
                let mut list = || -> anyhow::Result<Vec<u64>> {
                    let n = get_u32(&mut b)? as usize;
                    anyhow::ensure!(b.remaining() / 8 >= n, "truncated settle record");
                    Ok((0..n).map(|_| b.get_u64()).collect())
                };
                Record::Settle { seqs: list()?, unstored: list().unwrap_or_default() }
            }
            3 => {
                let seq = get_u64(&mut b)?;
                let delivery_count = get_u32(&mut b)?;
                Record::Returned { seq, delivery_count, leaving: get_u8(&mut b).ok().and_then(Reason::from_code) }
            }
            4 => {
                let seq = get_u64(&mut b)?;
                let delivery_count = get_u32(&mut b)?;
                Record::Modified { seq, delivery_count, msg: Arc::new(Message::decode(&mut b)?) }
            }
            t => anyhow::bail!("unknown log record type {t}"),
        })
    }
}

// ── state ──

#[derive(Clone)]
pub(super) struct Entry {
    pub(super) seq: u64,
    msg: MessageRef,
    prio: u8,
    expires_ms: Option<u64>,
    delivery_count: u32,
    redelivered: bool,
    pub(super) size: u64,
}

#[derive(Clone, Debug, PartialEq)]
enum Holder {
    Consumer { channel: ChannelId, tag: Arc<str> },
    Get { channel: ChannelId },
    Lease { deadline_ms: u64 },
}

impl Holder {
    fn channel(&self) -> Option<ChannelId> {
        match self {
            Holder::Consumer { channel, .. } | Holder::Get { channel } => Some(*channel),
            Holder::Lease { .. } => None,
        }
    }
}

struct Unacked {
    entry: Entry,
    holder: Holder,
    delivered_ms: u64,
}

struct Consumer {
    spec: ConsumerSpec,
    active: bool,
}

pub(crate) struct Engine {
    meta: QueueMeta,
    config: QueueConfig,
    shared: Arc<QueueShared>,
    me: Weak<QueueHandle>,
    host: Arc<dyn QueueHost>,
    gate: Gate,
    pace: Arc<Pace>,
    /// The gate was shut when last asked: look again when it opens.
    shut: bool,
    /// Dead letters that haven't arrived yet. Only a queue that has some pays for this.
    letters: Option<Box<Letters>>,
    /// Ready messages by (inverted priority, seq): the first entry is the head.
    ready: BTreeMap<(u8, u64), Entry>,
    unacked: HashMap<u64, Unacked>,
    leases: BTreeSet<(u64, u64)>,
    consumers: Vec<Consumer>,
    rr: usize,
    next_seq: u64,
    ready_bytes: u64,
    unacked_bytes: u64,
    log: Option<Arc<dyn Log>>,
    /// seq → log index of its enqueue record, and the reverse (for compaction). A message copied
    /// forward keeps its old index here until the copy is durable: the log is cut by these.
    persisted: HashMap<u64, u64>,
    live_idx: BTreeMap<u64, u64>,
    /// Copies forward that failed since the last that worked, and when to try again.
    copy_failures: u32,
    copy_after: Option<Instant>,
    pending_records: Vec<Record>,
    pending_seqs: Vec<Option<u64>>,
    /// Seqs whose enqueue record is in `pending_records`, and those of them that already left
    /// the queue (classic queues deliver before the flush): they get a settle once written.
    pending_enq: HashSet<u64>,
    pending_new: Vec<New>,
    forgotten: Vec<u64>,
    pending_settles: Vec<u64>,
    /// Those of them that were taken back.
    pending_unstored: Vec<u64>,
    /// When the oldest of `pending_settles` gets written even without other records.
    settles_due: Option<Instant>,
    pending_confirms: Vec<(ConfirmTicket, bool)>,
    pending_replies: Vec<(oneshot::Sender<PublishResult>, PublishResult)>,
    /// Classic queues' writes waiting for their fsync, oldest first, with the confirms and
    /// replies that wait for them. The queue keeps working meanwhile.
    inflight: VecDeque<Inflight>,
    /// What other nodes passed on.
    numbers: Numbers,
    dedup: HashMap<String, u64>,
    dedup_order: VecDeque<String>,
    last_used: Instant,
    had_consumer: bool,
    timed_out_channels: HashSet<ChannelId>,
    next_timeout_check: Instant,
    deleted: bool,
    /// Who asked it to stop: told once the log isn't touched any more.
    stopped: Option<oneshot::Sender<()>>,
    /// Ready keys of messages published with a TTL of 0 in this batch: unless a consumer takes
    /// them right away they expire (RabbitMQ semantics).
    zero_ttl: Vec<(u8, u64)>,
}

/// A message written for the first time.
struct New {
    prio: u8,
    seq: u64,
    /// Its sender hears whether it was stored.
    told: bool,
    /// It has a number.
    passed: bool,
}

/// A write on its way to disk and what waits for it.
struct Inflight {
    durable: Durable,
    confirms: Vec<(ConfirmTicket, bool)>,
    replies: Vec<(oneshot::Sender<PublishResult>, PublishResult)>,
    new: Vec<New>,
    /// Messages this write copies forward: their seqs and the copies' log indices.
    copies: Vec<(u64, u64)>,
}

/// What a message's annotations may take after an outcome has changed them.
const ANNOTATIONS: usize = 64 << 10;
/// Writes a classic queue may have waiting for fsync before it waits for the oldest.
const MAX_INFLIGHT: usize = 64;

/// How long a queue leaves its log alone after a copy forward failed. Doubles with each failure
/// in a row, to about an hour: on a full disk every try takes more of it.
#[cfg(not(test))]
const COPY_AGAIN: Duration = Duration::from_secs(30);
#[cfg(test)]
const COPY_AGAIN: Duration = Duration::from_millis(500);

/// Start a queue actor, replaying its log first.
pub async fn spawn(meta: QueueMeta, config: QueueConfig, log: Option<Arc<dyn Log>>, host: Arc<dyn QueueHost>) -> anyhow::Result<QueueRef> {
    let (tx, rx) = mpsc::channel(MAILBOX);
    let shared = Arc::new(QueueShared::default());
    let handle = Arc::new(QueueHandle::new(meta.clone(), config.kind, shared.clone(), tx).with_settle_lane());
    let (gate, pace) = (host.gate(), host.pace());
    let mut engine = Engine {
        shut: gate.pass().is_none(),
        gate,
        pace,
        letters: None,
        meta,
        config,
        shared,
        me: Arc::downgrade(&handle),
        host,
        ready: BTreeMap::new(),
        unacked: HashMap::new(),
        leases: BTreeSet::new(),
        consumers: Vec::new(),
        rr: 0,
        next_seq: 0,
        ready_bytes: 0,
        unacked_bytes: 0,
        log,
        persisted: HashMap::new(),
        live_idx: BTreeMap::new(),
        copy_failures: 0,
        copy_after: None,
        pending_records: Vec::new(),
        pending_seqs: Vec::new(),
        pending_enq: HashSet::new(),
        pending_new: Vec::new(),
        forgotten: Vec::new(),
        pending_settles: Vec::new(),
        pending_unstored: Vec::new(),
        settles_due: None,
        pending_confirms: Vec::new(),
        pending_replies: Vec::new(),
        inflight: VecDeque::new(),
        numbers: Numbers::new(),
        dedup: HashMap::new(),
        dedup_order: VecDeque::new(),
        last_used: Instant::now(),
        had_consumer: false,
        timed_out_channels: HashSet::new(),
        next_timeout_check: Instant::now() + CONSUMER_TIMEOUT_CHECK,
        deleted: false,
        stopped: None,
        zero_ttl: Vec::new(),
    };
    engine.recover().await?;
    engine.publish_stats();
    tokio::spawn(engine.run(rx));
    Ok(handle)
}

impl Engine {
    async fn recover(&mut self) -> anyhow::Result<()> {
        let Some(log) = self.log.clone() else { return Ok(()) };
        let (first, next) = log.bounds();
        let mut live: BTreeMap<u64, (Entry, u64)> = BTreeMap::new();
        let mut leaving: HashMap<u64, Reason> = HashMap::new();
        let mut at = first;
        while at < next {
            let batch = log.read(at, 4096, 32 << 20).await?;
            if batch.is_empty() {
                break;
            }
            for (idx, data) in batch {
                at = idx + 1;
                match Record::decode(data)? {
                    Record::Enqueue { seq, delivery_count, msg, passed } => {
                        if let Some(number) = passed {
                            self.numbers.store(number, seq);
                        }
                        let e = self.entry(seq, msg, delivery_count);
                        live.insert(seq, (e, idx));
                    }
                    Record::Settle { seqs, unstored } => {
                        if !unstored.is_empty() {
                            self.numbers.take_back(&unstored.into_iter().collect());
                        }
                        for s in seqs {
                            live.remove(&s);
                            leaving.remove(&s);
                        }
                    }
                    Record::Returned { seq, delivery_count, leaving: why } => {
                        if let Some((e, _)) = live.get_mut(&seq) {
                            e.delivery_count = delivery_count;
                            match why {
                                Some(why) => leaving.insert(seq, why),
                                None => leaving.remove(&seq),
                            };
                        }
                    }
                    Record::Modified { seq, delivery_count, msg } => {
                        if let Some((e, _)) = live.get_mut(&seq) {
                            *e = self.entry(seq, msg, delivery_count);
                        }
                    }
                }
            }
        }
        tracing::debug!(queue = %self.meta.name, first, next, live = live.len(), lowest = ?live.keys().next(), highest = ?live.keys().next_back(), "recovered queue");
        for (seq, (mut e, idx)) in live {
            // We don't log deliveries, so anything recovered may have been seen before.
            e.redelivered = true;
            self.next_seq = self.next_seq.max(seq + 1);
            self.persisted.insert(seq, idx);
            self.live_idx.insert(idx, seq);
            if let Some(&reason) = leaving.get(&seq) {
                self.letters.get_or_insert_with(Letters::new).push(e, reason);
                continue;
            }
            self.track_dedup(&e.msg, seq);
            self.ready_bytes += e.size;
            self.ready.insert((e.prio, seq), e);
        }
        Ok(())
    }

    fn entry(&self, seq: u64, msg: MessageRef, delivery_count: u32) -> Entry {
        let prio = match (self.config.max_priority, self.config.kind) {
            (Some(max), _) => 255 - msg.props.priority.unwrap_or(0).min(max),
            // Quorum queues have two priorities without configuration: >4 is high.
            (None, QueueType::Quorum) if msg.props.priority.unwrap_or(0) > 4 => 254,
            _ => 255,
        };
        let ttl = match (self.config.message_ttl, msg.props.ttl_ms()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let expires_ms = ttl.map(|t| msg.received_ms.max(crate::now_ms().saturating_sub(1)).saturating_add(t));
        Entry { seq, size: msg.size() as u64, msg, prio, expires_ms, delivery_count, redelivered: delivery_count > 0 }
    }

    async fn run(mut self, mut rx: mpsc::Receiver<QueueCmd>) {
        // Lives on the stack for one turn of the loop; boxing the command would cost an
        // allocation per message.
        #[allow(clippy::large_enum_variant)]
        enum Woke {
            Cmd(Option<QueueCmd>),
            Durable(anyhow::Result<()>),
            Letter((u64, Arrived)),
            Settles,
            Timer,
            Opened,
        }
        let (shared, gate) = (self.shared.clone(), self.gate.clone());
        loop {
            let deadline = self.next_deadline();
            let shut = self.shut;
            let woke = {
                let (inflight, letters) = (&mut self.inflight, &mut self.letters);
                let oldest = async {
                    match inflight.front_mut() {
                        Some(f) => (&mut f.durable).await,
                        None => std::future::pending().await,
                    }
                };
                let answer = async {
                    match letters {
                        Some(l) => l.answer().await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    biased;
                    _ = shared.settles.wake.notified() => Woke::Settles,
                    c = rx.recv() => Woke::Cmd(c),
                    r = oldest => Woke::Durable(r),
                    a = answer => Woke::Letter(a),
                    _ = gate.opened(), if shut => Woke::Opened,
                    _ = tokio::time::sleep_until(deadline) => Woke::Timer,
                }
            };
            let cmd = match woke {
                Woke::Cmd(c) => c,
                Woke::Durable(r) => {
                    let failed = r.is_err();
                    if self.settle_oldest(r) {
                        self.cut_front().await;
                    }
                    if failed {
                        self.publish_stats();
                    }
                    continue;
                }
                Woke::Settles => {
                    self.take_settles().await;
                    self.after_batch().await;
                    if self.deleted || self.stopped.is_some() {
                        break;
                    }
                    continue;
                }
                Woke::Letter((seq, a)) => {
                    self.letter_arrived(seq, a);
                    self.after_batch().await;
                    if self.deleted || self.stopped.is_some() {
                        break;
                    }
                    continue;
                }
                Woke::Timer | Woke::Opened => {
                    self.on_timer();
                    self.after_batch().await;
                    if self.deleted || self.stopped.is_some() {
                        break;
                    }
                    continue;
                }
            };
            let Some(cmd) = cmd else { break };
            self.take_settles().await;
            self.handle(cmd).await;
            let mut n = 0;
            while n < BATCH && !self.deleted && self.stopped.is_none() {
                match rx.try_recv() {
                    Ok(cmd) => {
                        self.take_settles().await;
                        self.handle(cmd).await
                    }
                    Err(_) => break,
                }
                n += 1;
            }
            if self.stopped.is_some() {
                break;
            }
            self.take_settles().await;
            self.after_batch().await;
            if self.deleted || self.stopped.is_some() {
                break;
            }
        }
        if !self.deleted {
            // A stopping queue keeps the acks it was sent, and forgets the letters that arrived.
            self.take_settles().await;
            self.take_answers();
            self.flush_all().await;
        }
        self.drain_inflight().await;
        if self.deleted {
            // Tell anyone still waiting that the queue is gone.
            rx.close();
            while let Ok(cmd) = rx.try_recv() {
                self.reject_after_delete(cmd);
            }
        }
        if let Some(asked) = self.stopped.take() {
            let _ = asked.send(());
        }
    }

    /// Settles from the lane in [`QueueShared::settles`], handled as if from the mailbox.
    async fn take_settles(&mut self) {
        for (channel, seqs, outcome) in self.shared.settles.take() {
            if self.deleted {
                return;
            }
            self.handle(QueueCmd::Settle { channel, seqs, outcome }).await;
        }
    }

    async fn after_batch(&mut self) {
        if self.shut && self.gate.pass().is_some() {
            self.shut = false;
        }
        self.take_answers();
        // Classic queues hand messages to consumers before they are on disk, like RabbitMQ's:
        // publishers are still confirmed only once they are, so a crash can redeliver (the
        // publisher retries) but never loses a confirmed message. Quorum queues deliver only
        // what is durable.
        if self.config.kind != QueueType::Quorum && !self.deleted {
            self.deliver();
        }
        self.flush().await;
        if self.deleted {
            return;
        }
        self.deliver();
        self.expire_zero_ttl();
        self.enforce_limits();
        self.flush().await;
        self.send_letters();
        self.maybe_compact().await;
        self.publish_stats();
    }

    fn reject_after_delete(&self, cmd: QueueCmd) {
        match cmd {
            QueueCmd::Publish { confirm, reply, .. } => {
                // Like RabbitMQ: a publish racing a delete is simply dropped (and confirmed).
                if let Some(c) = confirm {
                    c.settle(true);
                }
                if let Some(r) = reply {
                    let _ = r.send(PublishResult::Accepted);
                }
            }
            QueueCmd::Consume { reply, .. } => {
                let _ = reply.send(Err(gone(&self.meta)));
            }
            QueueCmd::Get { reply, .. } => {
                let _ = reply.send(Err(gone(&self.meta)));
            }
            QueueCmd::Delete { reply, .. } => {
                let _ = reply.send(Ok(0));
            }
            _ => {}
        }
    }

    fn next_deadline(&self) -> Instant {
        let now_ms = crate::now_ms();
        let now = Instant::now();
        let at_ms = |ms: u64| now + Duration::from_millis(ms.saturating_sub(now_ms));
        let mut d = now + Duration::from_secs(3600);
        if let Some((_, e)) = self.ready.first_key_value()
            && let Some(exp) = e.expires_ms
        {
            d = d.min(at_ms(exp.saturating_add(1)));
        }
        if let Some((deadline, _)) = self.leases.first() {
            d = d.min(at_ms(*deadline));
        }
        if !self.unacked.is_empty() {
            d = d.min(self.next_timeout_check);
        }
        if let Some(due) = self.settles_due {
            d = d.min(due);
        }
        if !self.shut
            && let Some(due) = self.letters.as_ref().and_then(|l| l.due(self.pace.why() != 0))
        {
            d = d.min(due);
        }
        // Whoever looks at the queue sees why they wait.
        if self.letters.as_ref().is_some_and(|l| l.len() > l.stuck()) {
            d = d.min(now + LOOK_AGAIN);
        }
        if let Some(exp) = self.config.expires
            && self.consumers.is_empty()
            && !self.shut
            && self.leaving() == 0
        {
            d = d.min(self.last_used + Duration::from_millis(exp));
        }
        d
    }

    fn on_timer(&mut self) {
        let now_ms = crate::now_ms();
        self.expire_head(now_ms);
        // Leases past their visibility timeout go back to the queue.
        while let Some(&(deadline, seq)) = self.leases.first() {
            if deadline > now_ms {
                break;
            }
            self.leases.pop_first();
            if self.unacked.get(&seq).is_some_and(|u| matches!(u.holder, Holder::Lease { deadline_ms } if deadline_ms == deadline)) {
                self.requeue(seq);
            }
        }
        if Instant::now() >= self.next_timeout_check {
            self.next_timeout_check = Instant::now() + CONSUMER_TIMEOUT_CHECK;
            self.check_consumer_timeouts(now_ms);
        }
        if let Some(exp) = self.config.expires
            && self.consumers.is_empty()
            && self.last_used.elapsed() >= Duration::from_millis(exp)
        {
            // Not before the vhost knows the queue (it would keep one that's gone), nor before
            // its letters have arrived.
            if self.gate.pass().is_none() {
                self.shut = true;
            } else if self.leaving() == 0 {
                self.delete_self();
            }
        }
    }

    fn check_consumer_timeouts(&mut self, now_ms: u64) {
        let timeout = self.config.consumer_timeout.unwrap_or(super::config::DEFAULT_CONSUMER_TIMEOUT_MS);
        let mut late: Vec<ChannelId> = self
            .unacked
            .values()
            .filter(|u| now_ms.saturating_sub(u.delivered_ms) > timeout)
            .filter_map(|u| u.holder.channel())
            .collect();
        late.sort_unstable();
        late.dedup();
        for ch in late {
            if !self.timed_out_channels.insert(ch) {
                continue;
            }
            if let Some(c) = self.consumers.iter().find(|c| c.spec.channel == ch) {
                warn!(queue = %self.meta.name, channel = ch, "consumer delivery acknowledgement timed out");
                c.spec.sink.timed_out(&c.spec.tag, timeout);
            }
        }
    }

    async fn handle(&mut self, cmd: QueueCmd) {
        match cmd {
            QueueCmd::Publish { msg, confirm, reply, passed } => self.publish(msg, confirm, reply, passed.map(|p| p.number)),
            QueueCmd::Consume { spec, reply } => {
                let _ = reply.send(self.add_consumer(*spec));
            }
            QueueCmd::Cancel { channel, tag, reply } => {
                let found = self.remove_consumer(channel, &tag);
                if let Some(r) = reply {
                    let _ = r.send(found);
                }
                self.maybe_auto_delete();
            }
            QueueCmd::Get { channel, no_ack, reply } => {
                self.flush().await;
                // Like RabbitMQ, earlier publishes reach waiting consumers (and expire/overflow)
                // before a basic.get in the same batch sees them.
                self.deliver();
                self.expire_zero_ttl();
                self.enforce_limits();
                self.last_used = Instant::now();
                let _ = reply.send(Ok(self.get(channel, no_ack)));
            }
            QueueCmd::Settle { channel, seqs, outcome } => {
                for seq in seqs {
                    if self.unacked.get(&seq).is_some_and(|u| u.holder.channel() == Some(channel)) {
                        self.settle(seq, outcome);
                    }
                }
            }
            QueueCmd::ChannelClosed { channel } => {
                let unseen: Vec<u64> = self.consumers.iter().filter(|c| c.spec.channel == channel).flat_map(|c| c.spec.sink.unseen()).collect();
                self.consumers.retain(|c| c.spec.channel != channel);
                for seq in unseen {
                    if self.unacked.get(&seq).is_some_and(|u| u.holder.channel() == Some(channel)) {
                        self.release(seq);
                    }
                }
                self.fix_active();
                self.timed_out_channels.remove(&channel);
                let held: Vec<u64> = self.held_by(channel);
                // Requeue in original order.
                for seq in held {
                    self.requeue(seq);
                }
                self.maybe_auto_delete();
            }
            QueueCmd::Release { channel, seqs } => {
                for seq in seqs {
                    if self.unacked.get(&seq).is_some_and(|u| u.holder.channel() == Some(channel)) {
                        self.release(seq);
                    }
                }
            }
            QueueCmd::Modify { channel, seqs, modification } => {
                for seq in seqs {
                    if self.unacked.get(&seq).is_some_and(|u| u.holder.channel() == Some(channel)) {
                        self.modify(seq, &modification);
                    }
                }
                self.maybe_auto_delete();
            }
            QueueCmd::Recover { channel } => {
                for seq in self.held_by(channel) {
                    self.requeue(seq);
                }
            }
            QueueCmd::Wake => {
                if let Some(me) = self.me.upgrade() {
                    me.woke();
                }
            }
            QueueCmd::Purge { reply } => {
                self.flush_all().await;
                let _ = reply.send(self.purge());
            }
            QueueCmd::Delete { if_unused, if_empty, reply } => {
                self.flush_all().await;
                self.drain_inflight().await;
                let r = if if_unused && !self.consumers.is_empty() {
                    Err(AmqpError::precondition(format!("queue '{}' in vhost '{}' in use", self.meta.name, self.meta.vhost)))
                } else if if_empty && !(self.ready.is_empty() && self.unacked.is_empty() && (self.leaving() == 0 || !self.keeps_letters())) {
                    Err(AmqpError::precondition(format!("queue '{}' in vhost '{}' is not empty", self.meta.name, self.meta.vhost)))
                } else {
                    let n = self.ready.len() as u64;
                    self.delete_self();
                    Ok(n)
                };
                let _ = reply.send(r);
            }
            QueueCmd::Reconfigure { config } => {
                self.config = *config;
            }
            QueueCmd::Lease { max, visibility_ms, reply } => {
                self.flush().await;
                self.last_used = Instant::now();
                let _ = reply.send(self.lease(max, visibility_ms));
            }
            QueueCmd::SettleLease { seq, delivery_count, outcome, reply } => {
                let ok = self.unacked.get(&seq).is_some_and(|u| matches!(u.holder, Holder::Lease { .. }) && u.entry.delivery_count == delivery_count);
                if ok {
                    self.settle(seq, outcome);
                }
                let _ = reply.send(ok);
            }
            QueueCmd::ExtendLease { seq, delivery_count, visibility_ms, reply } => {
                let mut ok = false;
                if let Some(u) = self.unacked.get_mut(&seq)
                    && let Holder::Lease { deadline_ms } = &mut u.holder
                    && u.entry.delivery_count == delivery_count
                {
                    self.leases.remove(&(*deadline_ms, seq));
                    *deadline_ms = crate::now_ms() + visibility_ms;
                    self.leases.insert((*deadline_ms, seq));
                    ok = true;
                }
                let _ = reply.send(ok);
            }
            QueueCmd::Peek { offset, count, reply } => {
                let v = self
                    .ready
                    .values()
                    .skip(offset)
                    .take(count)
                    .map(|e| Peeked { seq: e.seq, msg: e.msg.clone(), redelivered: e.redelivered, delivery_count: e.delivery_count })
                    .collect();
                let _ = reply.send(v);
            }
            QueueCmd::Touch => self.last_used = Instant::now(),
            QueueCmd::Consumers { reply } => {
                // Callers read the shared counters next (declare-ok); make them current.
                self.publish_stats();
                let v = self
                    .consumers
                    .iter()
                    .map(|c| ConsumerInfo {
                        consumer_tag: c.spec.tag.to_string(),
                        channel: c.spec.channel,
                        connection: c.spec.conn,
                        ack_required: !c.spec.no_ack,
                        exclusive: c.spec.exclusive,
                        priority: c.spec.priority,
                        active: c.active,
                        arguments: c.spec.args.clone(),
                    })
                    .collect();
                let _ = reply.send(v);
            }
            QueueCmd::Stop { reply } => {
                self.take_answers();
                self.flush_all().await;
                self.drain_inflight().await;
                for c in self.consumers.drain(..) {
                    c.spec.sink.cancelled(&c.spec.tag);
                }
                self.stopped = Some(reply);
            }
        }
    }

    fn held_by(&self, channel: ChannelId) -> Vec<u64> {
        let mut v: Vec<u64> = self.unacked.iter().filter(|(_, u)| u.holder.channel() == Some(channel)).map(|(s, _)| *s).collect();
        v.sort_unstable();
        v
    }

    // ── publish ──

    fn dedup_key(&self, msg: &Message) -> Option<String> {
        if !self.config.dedup {
            return None;
        }
        let v = msg.props.header("x-deduplication-header")?;
        Some(v.as_str().map(String::from).unwrap_or_else(|| v.to_json().to_string()))
    }

    fn track_dedup(&mut self, msg: &Message, seq: u64) {
        if let Some(k) = self.dedup_key(msg) {
            self.dedup.insert(k.clone(), seq);
            self.dedup_order.push_back(k);
            if let Some(max) = self.config.dedup_cache_size {
                while self.dedup_order.len() as u64 > max {
                    if let Some(old) = self.dedup_order.pop_front() {
                        self.dedup.remove(&old);
                    }
                }
            }
        }
    }

    /// A message that's here already is confirmed once the first one is stored: with that one's write,
    /// if it's under way.
    fn same_as(&mut self, first: u64, confirm: Option<ConfirmTicket>, reply: Option<oneshot::Sender<PublishResult>>, r: PublishResult) {
        if let Some(f) = self.inflight.iter_mut().find(|f| f.new.last().is_some_and(|n| n.seq >= first) && f.new.iter().any(|n| n.seq == first)) {
            f.confirms.extend(confirm.map(|c| (c, true)));
            f.replies.extend(reply.map(|tell| (tell, r)));
            return;
        }
        self.finish_publish(confirm, reply, r, true);
    }

    fn publish(&mut self, msg: MessageRef, confirm: Option<ConfirmTicket>, reply: Option<oneshot::Sender<PublishResult>>, passed: Option<Number>) {
        self.shared.last_activity_ms.store(crate::now_ms() as i64, Ordering::Relaxed);
        // Before anything else: the first one may be what filled the queue, or have its key.
        match passed.map(|number| self.numbers.look(number)) {
            Some(Known::Stored(first)) => return self.same_as(first, confirm, reply, PublishResult::Accepted),
            Some(Known::Answered) => return self.finish_publish(confirm, reply, PublishResult::Accepted, true),
            Some(Known::New) | None => {}
        }
        if let Some(k) = self.dedup_key(&msg)
            && let Some(&first) = self.dedup.get(&k)
        {
            return self.same_as(first, confirm, reply, PublishResult::Duplicate);
        }
        // reject-publish decides at publish time from the ready count.
        if matches!(self.config.overflow, Overflow::RejectPublish | Overflow::RejectPublishDlx) && self.over_limit(1, msg.size() as u64) {
            let refused = if self.full_for_now(msg.size() as u64) { PublishResult::Failed } else { PublishResult::Rejected };
            if self.config.overflow == Overflow::RejectPublishDlx {
                let e = self.entry(self.next_seq, msg, 0);
                self.next_seq += 1;
                self.bury(e, Reason::MaxLen);
            }
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            self.finish_publish(confirm, reply, refused, false);
            return;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let e = self.entry(seq, msg.clone(), 0);
        self.track_dedup(&msg, seq);
        if let Some(number) = passed {
            self.numbers.store(number, seq);
        }
        let durable = self.log.is_some() && (msg.props.persistent() || self.config.kind == QueueType::Quorum);
        if durable {
            self.pending_records.push(Record::Enqueue { seq, delivery_count: 0, msg, passed });
            self.pending_seqs.push(Some(seq));
            self.pending_enq.insert(seq);
            self.pending_new.push(New { prio: e.prio, seq, told: confirm.is_some() || reply.is_some(), passed: passed.is_some() });
        }
        if self.is_zero_ttl(&e.msg) {
            self.zero_ttl.push((e.prio, seq));
        }
        self.ready_bytes += e.size;
        self.ready.insert((e.prio, seq), e);
        self.shared.published.fetch_add(1, Ordering::Relaxed);
        self.finish_publish(confirm, reply, PublishResult::Accepted, true);
    }

    fn finish_publish(&mut self, confirm: Option<ConfirmTicket>, reply: Option<oneshot::Sender<PublishResult>>, r: PublishResult, ok: bool) {
        if let Some(c) = confirm {
            self.pending_confirms.push((c, ok));
        }
        if let Some(reply) = reply {
            self.pending_replies.push((reply, r));
        }
    }

    fn over_limit(&self, extra: u64, extra_bytes: u64) -> bool {
        // Letters that can't leave count too, or they'd pile up without an end. (Where the queue
        // refuses nothing, `trim_letters` sees to it.)
        let kept = self.letters.as_ref().filter(|l| self.config.overflow == Overflow::RejectPublish && (l.stuck() > 0 || self.keeps_letters()));
        let n = self.ready.len() as u64 + kept.map_or(0, |l| l.len()) + extra;
        let b = self.ready_bytes + kept.map_or(0, |l| l.bytes()) + extra_bytes;
        self.config.max_length.is_some_and(|m| n > m) || self.config.max_length_bytes.is_some_and(|m| b > m)
    }

    /// Whether only letters that can still leave are in the way: there's room once they've left, so
    /// a letter that comes back is sent again and not dropped.
    fn full_for_now(&self, size: u64) -> bool {
        let about_to_leave = self.letters.as_ref().is_some_and(|l| l.moving());
        let over = |n: u64, limit: Option<u64>| limit.is_some_and(|m| n > m);
        about_to_leave && !over(self.ready.len() as u64 + 1, self.config.max_length) && !over(self.ready_bytes + size, self.config.max_length_bytes)
    }

    /// While letters have been tried in vain for a while, no more of them stay than the queue itself
    /// may hold. The oldest go first, as over its length.
    fn trim_letters(&mut self) {
        if self.config.overflow == Overflow::RejectPublish || self.letters.as_ref().is_none_or(|l| l.stuck() == 0) {
            return;
        }
        let (length, bytes) = (self.config.max_length, self.config.max_length_bytes);
        while let Some(e) = self.letters.as_deref_mut().and_then(|l| l.over(length, bytes)) {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            self.host.letter_dropped(self.config.dead_letter_exchange.as_deref().unwrap_or(""), &self.meta.name, "nobody takes them, and the queue is full of them");
            self.forget(e.seq, &e.msg);
        }
    }

    fn enforce_limits(&mut self) {
        self.trim_letters();
        if self.config.overflow != Overflow::DropHead {
            return;
        }
        while !self.ready.is_empty() && self.over_limit(0, 0) {
            let (_, e) = self.ready.pop_first().unwrap();
            self.ready_bytes -= e.size;
            self.bury(e, Reason::MaxLen);
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Persist pending records, then settle confirms and publish replies.
    async fn flush(&mut self) {
        if !self.pending_settles.is_empty() {
            let now = Instant::now();
            let due = *self.settles_due.get_or_insert(now + SETTLE_DELAY);
            if !self.pending_records.is_empty() || self.pending_settles.len() >= SETTLE_GROUP || now >= due {
                self.settles_due = None;
                let seqs = std::mem::take(&mut self.pending_settles);
                let unstored = std::mem::take(&mut self.pending_unstored);
                self.pending_records.push(Record::Settle { seqs, unstored });
                self.pending_seqs.push(None);
            }
        }
        let mut ok = true;
        self.pending_enq.clear();
        let mut new = std::mem::take(&mut self.pending_new);
        if !self.pending_records.is_empty() {
            let records = std::mem::take(&mut self.pending_records);
            let seqs = std::mem::take(&mut self.pending_seqs);
            let log = self.log.clone().expect("records without a log");
            let data: Vec<Bytes> = records.iter().map(Record::encode).collect();
            // Acks alone needn't wait for fsync: losing one only means a redelivery, and the
            // next durable append (or segment close) persists it in order.
            let relaxed = seqs.iter().all(Option::is_none) && self.pending_confirms.is_empty() && self.pending_replies.is_empty();
            // Classic queues don't wait for the fsync: the records get their place in the log
            // now, and confirms go out when it lands. Quorum queues deliver only what is
            // durable, so they wait.
            let pipelined = !relaxed && self.config.kind != QueueType::Quorum;
            let started = std::time::Instant::now();
            let appended = if relaxed {
                log.append_relaxed(data).await
            } else if pipelined {
                if self.inflight.len() >= MAX_INFLIGHT
                    && let Some(f) = self.inflight.front_mut()
                {
                    let r = (&mut f.durable).await;
                    self.settle_oldest(r);
                }
                match log.append_pipelined(data).await {
                    Ok((first, durable)) => {
                        let confirms = std::mem::take(&mut self.pending_confirms);
                        let replies = std::mem::take(&mut self.pending_replies);
                        self.inflight.push_back(Inflight { durable, confirms, replies, new: std::mem::take(&mut new), copies: Vec::new() });
                        Ok(first)
                    }
                    Err(e) => Err(e),
                }
            } else {
                log.append(data).await
            };
            if started.elapsed() > std::time::Duration::from_millis(100) {
                warn!(queue = %self.meta.name, ms = started.elapsed().as_millis() as u64, records = seqs.len(), relaxed, "slow log append");
            }
            match appended {
                Ok(first) => {
                    for (i, seq) in seqs.into_iter().enumerate() {
                        if let Some(seq) = seq {
                            let idx = first + i as u64;
                            self.persisted.insert(seq, idx);
                            self.live_idx.insert(idx, seq);
                        }
                    }
                    // Consumed before their enqueue was written: settle them in the next write.
                    for seq in self.forgotten.drain(..) {
                        if let Some(idx) = self.persisted.remove(&seq) {
                            self.live_idx.remove(&idx);
                            self.pending_settles.push(seq);
                        }
                    }
                    self.shared.log_bytes.store(log.bytes(), Ordering::Relaxed);
                }
                Err(e) => {
                    // Without durability we can't confirm; publishers get nacks and retry.
                    warn!(queue = %self.meta.name, error = %e, "log append failed");
                    self.forgotten.clear();
                    self.take_back(new);
                    ok = false;
                }
            }
        }
        for (c, success) in self.pending_confirms.drain(..) {
            c.settle(success && ok);
        }
        for (r, res) in self.pending_replies.drain(..) {
            let _ = r.send(if ok { res } else { PublishResult::Failed });
        }
    }

    /// These couldn't be stored. One whose sender is told so isn't kept, it's sent again; and none
    /// makes a duplicate of what comes next.
    fn take_back(&mut self, new: Vec<New>) {
        if self.config.dedup {
            let seqs: HashSet<u64> = new.iter().map(|n| n.seq).collect();
            self.dedup.retain(|_, seq| !seqs.contains(seq));
            self.dedup_order.retain(|k| self.dedup.contains_key(k));
        }
        let told: Vec<New> = new.into_iter().filter(|n| n.told).collect();
        let numbered: HashSet<u64> = told.iter().filter(|n| n.passed).map(|n| n.seq).collect();
        if !numbered.is_empty() {
            self.numbers.take_back(&numbered);
        }
        for n in told {
            let Some(e) = self.ready.remove(&(n.prio, n.seq)) else { continue };
            self.ready_bytes -= e.size;
            // The write may land after all: then this undoes it.
            self.pending_settles.push(n.seq);
            if n.passed {
                self.pending_unstored.push(n.seq);
            }
            if let Some(idx) = self.persisted.remove(&n.seq) {
                self.live_idx.remove(&idx);
            }
        }
    }

    /// [`Engine::flush`], acks included (stopping, deleting, purging).
    async fn flush_all(&mut self) {
        if !self.pending_settles.is_empty() {
            self.settles_due = Some(Instant::now());
        }
        self.flush().await;
    }

    /// The oldest in-flight write finished: settle what waited for it. True if messages were
    /// copied forward by it, so the log may have a front to cut.
    fn settle_oldest(&mut self, r: anyhow::Result<()>) -> bool {
        let Some(f) = self.inflight.pop_front() else { return false };
        if !f.copies.is_empty() {
            // A write of its own: nobody waits for it.
            return match r {
                Ok(()) => {
                    self.copied(f.copies);
                    true
                }
                Err(e) => {
                    self.copy_failed(&e);
                    false
                }
            };
        }
        if let Err(e) = &r {
            // Without durability we can't confirm; publishers get nacks and retry.
            warn!(queue = %self.meta.name, error = %e, "log append failed");
        }
        let ok = r.is_ok();
        if !ok {
            self.take_back(f.new);
        }
        for (c, success) in f.confirms {
            c.settle(success && ok);
        }
        for (reply, res) in f.replies {
            let _ = reply.send(if ok { res } else { PublishResult::Failed });
        }
        false
    }

    /// Settle the writes that have finished already, without waiting for the others.
    async fn settle_finished(&mut self) {
        while let Some(f) = self.inflight.front_mut() {
            let done = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(match f.durable.as_mut().poll(cx) {
                    std::task::Poll::Ready(r) => Some(r),
                    std::task::Poll::Pending => None,
                })
            })
            .await;
            let Some(r) = done else { break };
            self.settle_oldest(r);
        }
    }

    /// Wait for every in-flight write (before stopping, deleting or handing the queue off).
    async fn drain_inflight(&mut self) {
        while let Some(f) = self.inflight.front_mut() {
            let r = (&mut f.durable).await;
            self.settle_oldest(r);
        }
    }

    /// Drop the log segments before the oldest live message. False if that message is the log's
    /// first entry, so there's nothing to drop.
    async fn cut_front(&mut self) -> bool {
        let Some(log) = self.log.clone() else { return true };
        let (first, next) = log.bounds();
        let oldest_live = self.live_idx.first_key_value().map(|(i, _)| *i).unwrap_or(next);
        if oldest_live <= first {
            return false;
        }
        if let Some(Ok(f)) = super::cut(log.as_ref(), &self.shared, oldest_live).await
            && f != first
        {
            self.shared.log_bytes.store(log.bytes(), Ordering::Relaxed);
        }
        true
    }

    /// Drop log segments nobody needs, copying long-lived messages forward when they pin old
    /// segments. The copies are one more write in flight: the queue carries on, and what they
    /// free is cut when they're durable ([`Engine::settle_oldest`]).
    async fn maybe_compact(&mut self) {
        self.settle_finished().await;
        if self.cut_front().await {
            return;
        }
        let Some(log) = self.log.clone() else { return };
        // Pinned: if the log is mostly garbage, rewrite the oldest live messages at the tail.
        let live_bytes = self.ready_bytes + self.unacked_bytes + self.letters.as_ref().map_or(0, |l| l.bytes());
        if log.bytes() < (64 << 20).max(live_bytes * 4) {
            return;
        }
        let copying = self.inflight.iter().any(|f| !f.copies.is_empty());
        if copying || self.copy_after.is_some_and(|t| Instant::now() < t) {
            return;
        }
        let (first, next) = log.bounds();
        let horizon = first + (next - first) / 2;
        // Oldest first, and no further than the first that can't be copied: past it nothing
        // would be freed.
        let mut marks = Vec::new();
        let (seqs, mut data): (Vec<u64>, Vec<Bytes>) = self
            .live_idx
            .range(..horizon)
            .map_while(|(_, &seq)| {
                let letter = self.letters.as_ref().and_then(|l| l.get(seq));
                if let Some((e, reason)) = letter.filter(|_| self.keeps_letters()) {
                    marks.push(Record::Returned { seq, delivery_count: e.delivery_count, leaving: Some(reason) }.encode());
                }
                let e = letter.map(|(e, _)| e).or_else(|| self.ready.values().find(|e| e.seq == seq)).or_else(|| self.unacked.get(&seq).map(|u| &u.entry))?;
                Some((seq, Record::Enqueue { seq, delivery_count: e.delivery_count, msg: e.msg.clone(), passed: None }.encode()))
            })
            .unzip();
        if seqs.is_empty() {
            return;
        }
        // A copy starts afresh when the log is read again: say once more which are on their way out.
        data.extend(marks);
        match log.append_pipelined(data).await {
            Ok((at, durable)) => {
                let copies = seqs.into_iter().zip(at..).collect();
                self.inflight.push_back(Inflight { durable, confirms: Vec::new(), replies: Vec::new(), new: Vec::new(), copies });
                self.shared.log_bytes.store(log.bytes(), Ordering::Relaxed);
            }
            Err(e) => self.copy_failed(&e),
        }
    }

    /// Copies are durable: from now on their messages are where the copies are.
    fn copied(&mut self, copies: Vec<(u64, u64)>) {
        for (seq, at) in copies {
            // One that left the queue meanwhile has its settle behind the copy.
            if let Some(idx) = self.persisted.get_mut(&seq) {
                let old = std::mem::replace(idx, at);
                self.live_idx.remove(&old);
                self.live_idx.insert(at, seq);
            }
        }
        self.copy_failures = 0;
        self.copy_after = None;
    }

    /// Copies didn't become durable, as far as anyone knows. Their messages stay where they were
    /// and nothing is cut. If the copies land after all, a replay takes the last of each.
    fn copy_failed(&mut self, e: &anyhow::Error) {
        let wait = COPY_AGAIN * (1 << self.copy_failures.min(7));
        self.copy_failures += 1;
        self.copy_after = Some(Instant::now() + wait);
        warn!(queue = %self.meta.name, vhost = %self.meta.vhost, error = %format!("{e:#}"), again_in_s = wait.as_secs(), "copying old messages forward failed; the log keeps its old end");
    }

    // ── delivery ──

    fn add_consumer(&mut self, spec: ConsumerSpec) -> Result<()> {
        if self.consumers.iter().any(|c| c.spec.exclusive) {
            return Err(AmqpError::new(ACCESS_REFUSED, format!("queue '{}' in vhost '{}' in exclusive use", self.meta.name, self.meta.vhost)));
        }
        if spec.exclusive && !self.consumers.is_empty() {
            return Err(AmqpError::new(ACCESS_REFUSED, format!("queue '{}' in vhost '{}' in exclusive use", self.meta.name, self.meta.vhost)));
        }
        let active = !self.config.single_active_consumer || self.consumers.is_empty();
        if self.config.single_active_consumer {
            spec.sink.activated(&spec.tag, active);
        }
        // Keep consumers ordered by priority (stable within a priority).
        let pos = self.consumers.iter().position(|c| c.spec.priority < spec.priority).unwrap_or(self.consumers.len());
        self.consumers.insert(pos, Consumer { spec, active });
        self.had_consumer = true;
        self.last_used = Instant::now();
        Ok(())
    }

    fn remove_consumer(&mut self, channel: ChannelId, tag: &str) -> bool {
        let before = self.consumers.len();
        self.consumers.retain(|c| !(c.spec.channel == channel && &*c.spec.tag == tag));
        let found = self.consumers.len() != before;
        if found {
            self.fix_active();
            self.last_used = Instant::now();
        }
        found
    }

    /// Single active consumer: promote the next consumer when the active one leaves.
    fn fix_active(&mut self) {
        if !self.config.single_active_consumer || self.consumers.iter().any(|c| c.active) {
            return;
        }
        // RabbitMQ picks the highest-priority consumer, earliest registered first.
        if let Some(c) = self.consumers.first_mut() {
            c.active = true;
            c.spec.sink.activated(&c.spec.tag, true);
        }
    }

    fn maybe_auto_delete(&mut self) {
        if self.meta.auto_delete && self.had_consumer && self.consumers.is_empty() {
            self.delete_self();
        }
    }

    /// Pick the next consumer with credit: highest priority first, round-robin within it.
    fn pick(&mut self) -> Option<usize> {
        let n = self.consumers.len();
        if n == 0 {
            return None;
        }
        let mut best: Option<usize> = None;
        for k in 0..n {
            let i = (self.rr + k) % n;
            let c = &self.consumers[i];
            if !c.active || !c.spec.sink.has_credit() {
                continue;
            }
            match best {
                Some(b) if self.consumers[b].spec.priority >= c.spec.priority => {}
                _ => best = Some(i),
            }
            if c.spec.priority == self.consumers[0].spec.priority {
                break; // nothing can beat the top priority
            }
        }
        if let Some(i) = best {
            self.rr = (i + 1) % n;
        }
        best
    }

    fn pop_ready(&mut self, now_ms: u64) -> Option<Entry> {
        loop {
            let (_, e) = self.ready.pop_first()?;
            self.ready_bytes -= e.size;
            if e.expires_ms.is_some_and(|x| x < now_ms) {
                self.bury(e, Reason::Expired);
                continue;
            }
            return Some(e);
        }
    }

    fn deliver(&mut self) {
        if self.consumers.is_empty() || self.ready.is_empty() {
            self.expire_head(crate::now_ms());
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        let now_ms = crate::now_ms();
        let mut delivered = 0u64;
        while !self.ready.is_empty() {
            let Some(i) = self.pick() else { break };
            let Some(e) = self.pop_ready(now_ms) else { break };
            let c = &self.consumers[i];
            let d = Delivery {
                queue: me.clone(),
                consumer_tag: c.spec.tag.clone(),
                seq: e.seq,
                msg: e.msg.clone(),
                redelivered: e.redelivered,
                delivery_count: e.delivery_count,
                remaining: 0,
            };
            let sink = c.spec.sink.clone();
            if c.spec.no_ack {
                self.forget(e.seq, &e.msg);
            } else {
                let holder = Holder::Consumer { channel: c.spec.channel, tag: c.spec.tag.clone() };
                self.unacked_bytes += e.size;
                self.unacked.insert(e.seq, Unacked { entry: e, holder, delivered_ms: now_ms });
            }
            sink.deliver(d);
            delivered += 1;
        }
        if delivered > 0 {
            self.shared.delivered.fetch_add(delivered, Ordering::Relaxed);
            self.shared.last_activity_ms.store(now_ms as i64, Ordering::Relaxed);
        }
        self.expire_head(now_ms);
    }

    fn expire_head(&mut self, now_ms: u64) {
        while let Some((_, e)) = self.ready.first_key_value() {
            if !e.expires_ms.is_some_and(|x| x < now_ms) {
                break;
            }
            let (_, e) = self.ready.pop_first().unwrap();
            self.ready_bytes -= e.size;
            self.bury(e, Reason::Expired);
        }
    }

    fn is_zero_ttl(&self, msg: &Message) -> bool {
        self.config.message_ttl == Some(0) || msg.props.ttl_ms() == Some(0)
    }

    /// Zero-TTL messages no consumer took at once expire.
    fn expire_zero_ttl(&mut self) {
        for key in std::mem::take(&mut self.zero_ttl) {
            if let Some(e) = self.ready.remove(&key) {
                self.ready_bytes -= e.size;
                self.bury(e, Reason::Expired);
            }
        }
    }

    fn get(&mut self, channel: ChannelId, no_ack: bool) -> Option<Delivery> {
        let me = self.me.upgrade()?;
        let now_ms = crate::now_ms();
        let e = self.pop_ready(now_ms)?;
        self.shared.got.fetch_add(1, Ordering::Relaxed);
        let d = Delivery {
            queue: me,
            consumer_tag: Arc::from(""),
            seq: e.seq,
            msg: e.msg.clone(),
            redelivered: e.redelivered,
            delivery_count: e.delivery_count,
            remaining: self.ready.len() as u32,
        };
        if no_ack {
            self.forget(e.seq, &e.msg);
        } else {
            self.unacked_bytes += e.size;
            self.unacked.insert(e.seq, Unacked { entry: e, holder: Holder::Get { channel }, delivered_ms: now_ms });
        }
        Some(d)
    }

    fn lease(&mut self, max: usize, visibility_ms: u64) -> Vec<Leased> {
        let now_ms = crate::now_ms();
        let deadline_ms = now_ms + visibility_ms;
        let mut out = Vec::new();
        while out.len() < max {
            let Some(e) = self.pop_ready(now_ms) else { break };
            out.push(Leased { seq: e.seq, msg: e.msg.clone(), delivery_count: e.delivery_count, redelivered: e.redelivered, deadline_ms });
            self.leases.insert((deadline_ms, e.seq));
            self.unacked_bytes += e.size;
            self.unacked.insert(e.seq, Unacked { entry: e, holder: Holder::Lease { deadline_ms }, delivered_ms: now_ms });
        }
        self.shared.got.fetch_add(out.len() as u64, Ordering::Relaxed);
        out
    }

    // ── settlement ──

    fn take_unacked(&mut self, seq: u64) -> Option<Unacked> {
        let u = self.unacked.remove(&seq)?;
        self.unacked_bytes -= u.entry.size;
        if let Holder::Lease { deadline_ms } = u.holder {
            self.leases.remove(&(deadline_ms, seq));
        }
        Some(u)
    }

    fn settle(&mut self, seq: u64, outcome: Outcome) {
        match outcome {
            Outcome::Ack => {
                if let Some(u) = self.take_unacked(seq) {
                    self.shared.acked.fetch_add(1, Ordering::Relaxed);
                    self.forget(seq, &u.entry.msg);
                }
            }
            Outcome::Requeue => self.requeue(seq),
            Outcome::Reject => {
                if let Some(u) = self.take_unacked(seq) {
                    self.bury(u.entry, Reason::Rejected);
                }
            }
        }
    }

    /// Back to the queue without counting a failed delivery.
    fn release(&mut self, seq: u64) {
        let Some(u) = self.take_unacked(seq) else { return };
        let mut e = u.entry;
        e.redelivered = true;
        self.shared.redelivered.fetch_add(1, Ordering::Relaxed);
        self.ready_bytes += e.size;
        self.ready.insert((e.prio, seq), e);
    }

    /// AMQP 1.0 `modified`: merge the annotations, then dead-letter, requeue (counting a failed
    /// delivery if asked) or release. The changed message is logged so it survives a restart.
    fn modify(&mut self, seq: u64, m: &Modification) {
        let Some(u) = self.unacked.get_mut(&seq) else { return };
        let prio = u.entry.prio;
        if !m.annotations.is_empty() {
            let msg = &u.entry.msg;
            let mut props = msg.props.clone();
            let headers = props.headers.get_or_insert_with(FieldTable::new);
            headers.insert_all(m.annotations.iter().map(|(k, v)| (k, v.clone())));
            // (However often it's given back with others, it doesn't get longer and longer: then it stays as it is.)
            if headers.weighs(|k| k.starts_with("x-opt-")) <= ANNOTATIONS {
                u.entry.msg = Arc::new(msg.with_props(&msg.exchange, &msg.routing_key, props));
            }
        }
        if m.undeliverable_here {
            if !m.annotations.is_empty() && self.persisted.contains_key(&seq) {
                // It stays in the log until it has arrived: as it's sent.
                self.pending_records.push(Record::Modified { seq, delivery_count: u.entry.delivery_count, msg: u.entry.msg.clone() });
                self.pending_seqs.push(None);
            }
            return self.settle(seq, Outcome::Reject);
        }
        if m.delivery_failed {
            self.requeue(seq);
        } else {
            self.release(seq);
        }
        if !m.annotations.is_empty()
            && self.persisted.contains_key(&seq)
            && let Some(e) = self.ready.get(&(prio, seq))
        {
            self.pending_records.push(Record::Modified { seq, delivery_count: e.delivery_count, msg: e.msg.clone() });
            self.pending_seqs.push(None);
        }
    }

    fn requeue(&mut self, seq: u64) {
        let Some(u) = self.take_unacked(seq) else { return };
        let mut e = u.entry;
        if self.is_zero_ttl(&e.msg) {
            // Its TTL ran out while it was out: requeued messages expire (RabbitMQ).
            self.bury(e, Reason::Expired);
            return;
        }
        e.delivery_count += 1;
        e.redelivered = true;
        if self.config.delivery_limit.is_some_and(|limit| e.delivery_count as u64 > limit) {
            self.bury(e, Reason::DeliveryLimit);
            return;
        }
        if self.config.kind == QueueType::Quorum && self.persisted.contains_key(&seq) {
            self.pending_records.push(Record::Returned { seq, delivery_count: e.delivery_count, leaving: None });
            self.pending_seqs.push(None);
        }
        self.shared.redelivered.fetch_add(1, Ordering::Relaxed);
        self.ready_bytes += e.size;
        self.ready.insert((e.prio, seq), e);
    }

    /// A message left the queue for good.
    fn forget(&mut self, seq: u64, msg: &Message) {
        self.shared.gone.fetch_add(1, Ordering::Relaxed);
        self.shared.gone_bytes.fetch_add(msg.size() as u64, Ordering::Relaxed);
        self.let_go(seq, msg);
    }

    /// A message isn't here any more. Dead letters on their first step are only counted by those who
    /// published them.
    fn let_go(&mut self, seq: u64, msg: &Message) {
        if let Some(idx) = self.persisted.remove(&seq) {
            self.live_idx.remove(&idx);
            self.pending_settles.push(seq);
        } else if self.pending_enq.remove(&seq) {
            self.forgotten.push(seq);
        }
        self.forget_dedup(seq, msg);
    }

    fn forget_dedup(&mut self, seq: u64, msg: &Message) {
        if let Some(k) = self.dedup_key(msg)
            && self.dedup.get(&k) == Some(&seq)
            && self.config.dedup_cache_size.is_none()
        {
            self.dedup.remove(&k);
        }
    }

    /// Let go of a message that's no longer ready or unacked: to the dead-letter exchange, if
    /// there is one, or for good.
    fn bury(&mut self, e: Entry, reason: Reason) {
        if self.config.dead_letter_exchange.is_none() {
            return self.forget(e.seq, &e.msg);
        }
        // It may lead back here, and it's no duplicate of itself.
        self.forget_dedup(e.seq, &e.msg);
        if self.keeps_letters() && (self.persisted.contains_key(&e.seq) || self.pending_enq.contains(&e.seq)) {
            self.pending_records.push(Record::Returned { seq: e.seq, delivery_count: e.delivery_count, leaving: Some(reason) });
            self.pending_seqs.push(None);
        }
        self.letters.get_or_insert_with(Letters::new).push(e, reason);
    }

    /// Dead letters stay until every queue took them. (`resolve` allows it only with an exchange.)
    fn keeps_letters(&self) -> bool {
        self.config.dead_letter_strategy == DeadLetterStrategy::AtLeastOnce
    }

    fn leaving(&self) -> u64 {
        self.letters.as_ref().map_or(0, |l| l.len())
    }

    /// Send the letters whose turn it is.
    fn send_letters(&mut self) {
        let keep = self.keeps_letters();
        let held = self.pace.why() != 0;
        let Some(letters) = self.letters.as_deref_mut() else { return };
        if letters.due(held).is_none_or(|at| at > Instant::now()) {
            return;
        }
        let Some(dlx) = self.config.dead_letter_exchange.clone() else {
            // A policy took the exchange away: they go like any other message that's dropped.
            for (e, ..) in letters.give_up() {
                self.forget(e.seq, &e.msg);
            }
            return;
        };
        let Some(pass) = self.gate.pass() else {
            self.shut = true;
            return;
        };
        let rk = self.config.dead_letter_routing_key.as_deref();
        let mut out = Vec::new();
        while letters.due(false).is_some_and(|at| at <= Instant::now())
            && let Some(l) = letters.send()
        {
            let msg = Arc::new(deadletter::dead_letter(&l.entry.msg, &self.meta.name, l.reason, &dlx, rk));
            out.push(Handed { msg, at: l.at, tries: l.tries, keep, tell: l.tell });
        }
        if !out.is_empty() {
            self.host.hand_over(dlx, out, self.meta.name.clone(), pass);
        }
    }

    /// Send all that aren't on their way yet, and ask nothing about them.
    fn send_the_rest(&mut self) {
        let (Some(letters), Some(dlx)) = (self.letters.as_deref_mut(), self.config.dead_letter_exchange.clone()) else { return };
        let Some(pass) = self.gate.pass() else { return };
        let rk = self.config.dead_letter_routing_key.as_deref();
        let out: Vec<Handed> = letters
            .give_up()
            .into_iter()
            .map(|(e, reason, at)| {
                let msg = Arc::new(deadletter::dead_letter(&e.msg, &self.meta.name, reason, &dlx, rk));
                Handed { msg, at, tries: 1, keep: false, tell: letters.tell(e.seq) }
            })
            .collect();
        if !out.is_empty() {
            self.host.hand_over(dlx, out, self.meta.name.clone(), pass);
        }
    }

    fn letter_arrived(&mut self, seq: u64, a: Arrived) {
        let (taken, gone) = (!a.at.is_empty(), a.gone);
        self.shared.made.fetch_add(a.made, Ordering::Relaxed);
        self.shared.made_bytes.fetch_add(a.made_bytes, Ordering::Relaxed);
        if let Some(e) = self.letters.as_deref_mut().and_then(|l| l.arrived(seq, a)) {
            if taken {
                self.shared.dead_lettered.fetch_add(1, Ordering::Relaxed);
            }
            if gone {
                self.forget(seq, &e.msg);
            } else {
                self.let_go(seq, &e.msg);
            }
        }
    }

    /// The answers that are there already.
    fn take_answers(&mut self) {
        while let Some((seq, a)) = self.letters.as_deref_mut().and_then(Letters::next_answer) {
            self.letter_arrived(seq, a);
        }
    }

    fn purge(&mut self) -> u64 {
        let n = self.ready.len() as u64;
        let ready = std::mem::take(&mut self.ready);
        self.ready_bytes = 0;
        for (_, e) in ready {
            self.forget(e.seq, &e.msg);
        }
        n
    }

    fn delete_self(&mut self) {
        if self.deleted {
            return;
        }
        self.deleted = true;
        self.shared.deleted.store(true, Ordering::Release);
        for c in self.consumers.drain(..) {
            c.spec.sink.cancelled(&c.spec.tag);
        }
        // Its last letters leave now: there's no queue any more for them to stay in.
        if let Some(l) = &self.letters {
            l.delete();
        }
        self.send_the_rest();
        self.letters = None;
        self.ready.clear();
        self.unacked.clear();
        self.pending_records.clear();
        self.pending_new.clear();
        self.pending_settles.clear();
        self.settles_due = None;
        self.ready_bytes = 0;
        self.unacked_bytes = 0;
        if let Some(log) = self.log.take() {
            tokio::spawn(async move {
                let _ = log.destroy().await;
            });
        }
        self.publish_stats();
        self.host.queue_removed(&self.meta.name);
        self.shared.available.notify_waiters();
    }

    /// What its letters wait for, if not for the queues they go to ([`QueueShared::waits`]).
    fn waits(&self) -> u64 {
        let Some(l) = self.letters.as_ref().filter(|l| l.len() > l.stuck()) else { return 0 };
        let why = self.pace.why();
        let over = |n: u64, limit: Option<u64>, out: u64| limit.is_some_and(|m| n > m.max(out));
        let long = over(l.len(), self.config.max_length, OUT as u64) || over(l.bytes(), self.config.max_length_bytes, OUT_BYTES);
        if why != 0 && long { why | OVER_LENGTH } else { why }
    }

    fn publish_stats(&self) {
        let s = &self.shared;
        s.ready.store(self.ready.len() as u64, Ordering::Relaxed);
        s.ready_bytes.store(self.ready_bytes, Ordering::Relaxed);
        s.unacked_bytes.store(self.unacked_bytes, Ordering::Relaxed);
        s.leaving.store(self.leaving(), Ordering::Relaxed);
        s.stuck.store(self.letters.as_ref().map_or(0, |l| l.stuck()), Ordering::Relaxed);
        // After those: a message that's refused is always in one of them.
        s.unacked.store(self.unacked.len() as u64, Ordering::Release);
        s.leaving_bytes.store(self.letters.as_ref().map_or(0, |l| l.bytes()), Ordering::Relaxed);
        s.waits.store(self.waits(), Ordering::Relaxed);
        s.consumers.store(self.consumers.len() as u64, Ordering::Relaxed);
        if !self.ready.is_empty() {
            s.available.notify_waiters();
        }
    }
}

fn gone(q: &QueueMeta) -> AmqpError {
    AmqpError::not_found(format!("queue '{}' in vhost '{}'", q.name, q.vhost))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::MemLog;
    use crate::message::Properties;
    use async_trait::async_trait;
    use tokio::sync::watch;

    /// A log whose writes become durable only when the test says so.
    struct GatedLog {
        mem: MemLog,
        open: watch::Sender<u32>,
        fail: std::sync::atomic::AtomicBool,
        /// Pipelined writes fail before they have a place in the log.
        refuse: std::sync::atomic::AtomicBool,
        /// Claim to be large enough to compact.
        heavy: std::sync::atomic::AtomicBool,
        started: std::sync::atomic::AtomicU32,
    }

    fn gated(segment_entries: u64) -> Arc<GatedLog> {
        Arc::new(GatedLog { mem: MemLog::new(segment_entries), open: watch::channel(0).0, fail: false.into(), refuse: false.into(), heavy: false.into(), started: 0.into() })
    }

    #[async_trait]
    impl Log for GatedLog {
        async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
            self.mem.append(entries).await
        }
        async fn append_pipelined(&self, entries: Vec<Bytes>) -> anyhow::Result<(u64, Durable)> {
            if self.refuse.load(Ordering::Relaxed) {
                self.started.fetch_add(1, Ordering::SeqCst);
                anyhow::bail!("no room");
            }
            let at = self.mem.append(entries).await?;
            let mut open = self.open.subscribe();
            let want = *open.borrow() + 1;
            let fail = self.fail.load(Ordering::Relaxed);
            self.started.fetch_add(1, Ordering::SeqCst);
            Ok((
                at,
                Box::pin(async move {
                    open.wait_for(|n| *n >= want).await?;
                    if fail { anyhow::bail!("disk on fire") } else { Ok(()) }
                }),
            ))
        }
        async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
            self.mem.read(from, max, max_bytes).await
        }
        fn bounds(&self) -> (u64, u64) {
            self.mem.bounds()
        }
        async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
            self.mem.truncate_prefix(before).await
        }
        fn bytes(&self) -> u64 {
            if self.heavy.load(Ordering::Relaxed) { 1 << 30 } else { self.mem.bytes() }
        }
        async fn destroy(&self) -> anyhow::Result<()> {
            self.mem.destroy().await
        }
    }

    struct NoHost;
    impl QueueHost for NoHost {
        fn hand_over(&self, _: String, _: Vec<Handed>, _: String, _: Pass) {}
        fn queue_removed(&self, _: &str) {}
    }

    fn persistent(body: &'static str) -> MessageRef {
        let props = Properties { delivery_mode: Some(2), ..Default::default() };
        Arc::new(Message::new("", "q", props, Bytes::from_static(body.as_bytes())))
    }

    fn ticket() -> (ConfirmTicket, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (ConfirmTicket::new(move |ok| {
            let _ = tx.send(ok);
        }), rx)
    }

    #[tokio::test(start_paused = true)]
    async fn letters_wait_behind_others_only_while_those_can_still_leave() {
        let mut l = Letters::new();
        for seq in 0..OUT as u64 + 1 {
            l.push(Entry { seq, msg: persistent("letter"), prio: 0, expires_ms: None, delivery_count: 0, redelivered: false, size: 1 }, Reason::Expired);
        }
        for _ in 0..20 {
            if l.stuck() == OUT as u64 {
                break;
            }
            assert!(l.moving());
            // Each comes back at once: nobody took it.
            while l.send().is_some() {}
            while let Some((seq, a)) = l.next_answer() {
                assert!(l.arrived(seq, a).is_none());
            }
            tokio::time::advance(Duration::from_secs(60)).await;
        }
        assert!(l.stuck() == OUT as u64 && !l.moving(), "the last one has no turn");
        assert!(l.arrived(0, Arrived { done: true, ..Arrived::default() }).is_some());
        assert!(l.moving(), "it has now");
    }

    #[tokio::test]
    async fn classic_queues_keep_serving_while_a_write_is_in_flight() {
        let log = gated(1000);
        let meta = QueueMeta { name: "q".into(), vhost: "/".into(), durable: true, auto_delete: false, exclusive_owner: None, arguments: FieldTable::new(), created_at: 0, generation: String::new() };
        let q = spawn(meta, QueueConfig::default(), Some(log.clone() as Arc<dyn Log>), Arc::new(NoHost)).await.unwrap();

        let (t, mut confirmed) = ticket();
        q.publish(persistent("one"), Some(t)).await.unwrap();
        // The fsync hasn't landed: no confirm yet, but the queue still hands the message out.
        let got = tokio::time::timeout(Duration::from_secs(2), q.get(1, true)).await.expect("get timed out").unwrap().expect("delivered before it is durable");
        assert_eq!(&got.msg.body[..], b"one");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(confirmed.try_recv().is_err(), "no confirm before the write is durable");

        // A second publish queues behind the first; both confirm in order once durable.
        let (t2, confirmed2) = ticket();
        q.publish(persistent("two"), Some(t2)).await.unwrap();
        while log.started.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        log.open.send_modify(|n| *n += 2);
        let wait = |rx| tokio::time::timeout(Duration::from_secs(2), rx);
        assert!(wait(confirmed).await.expect("first confirm").unwrap());
        assert!(wait(confirmed2).await.expect("second confirm").unwrap());

        // A failed fsync nacks.
        log.fail.store(true, Ordering::Relaxed);
        let (t3, confirmed3) = ticket();
        q.publish(persistent("three"), Some(t3)).await.unwrap();
        while log.started.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        log.open.send_modify(|n| *n += 1);
        assert!(!wait(confirmed3).await.expect("third confirm").unwrap(), "a write that never became durable is nacked");
    }

    #[tokio::test]
    async fn acks_skip_the_mailbox_but_stay_ahead_of_what_their_channel_sent_next() {
        let meta = QueueMeta { name: "q".into(), vhost: "/".into(), durable: false, auto_delete: false, exclusive_owner: None, arguments: FieldTable::new(), created_at: 0, generation: String::new() };
        let q = spawn(meta, QueueConfig::default(), None, Arc::new(NoHost)).await.unwrap();
        let transient = |body: &'static str| Arc::new(Message::new("", "q", Properties::default(), Bytes::from_static(body.as_bytes())));
        q.publish(transient("one"), None).await.unwrap();
        q.publish(transient("two"), None).await.unwrap();
        let one = q.get(1, false).await.unwrap().unwrap();
        let two = q.get(1, false).await.unwrap().unwrap();

        // The ack takes the lane, the release the mailbox: the acked message must not come back.
        q.settle(1, vec![one.seq], Outcome::Ack).await;
        q.release(1, vec![one.seq, two.seq]).await;
        let back = q.get(2, true).await.unwrap().expect("the released message is back");
        assert_eq!(&back.msg.body[..], b"two");
        assert!(q.get(2, true).await.unwrap().is_none(), "the acked message stays gone");
        assert_eq!(q.shared.acked.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_lone_ack_waits_a_moment_for_company_then_reaches_the_log() {
        let log = Arc::new(MemLog::new(1000));
        let meta = QueueMeta { name: "q".into(), vhost: "/".into(), durable: true, auto_delete: false, exclusive_owner: None, arguments: FieldTable::new(), created_at: 0, generation: String::new() };
        let q = spawn(meta, QueueConfig::default(), Some(log.clone() as Arc<dyn Log>), Arc::new(NoHost)).await.unwrap();
        let (t, confirmed) = ticket();
        q.publish(persistent("one"), Some(t)).await.unwrap();
        assert!(confirmed.await.unwrap());
        let got = q.get(1, false).await.unwrap().unwrap();
        assert_eq!(log.bounds().1, 1, "the enqueue");

        q.settle(1, vec![got.seq], Outcome::Ack).await;
        let deadline = Instant::now() + Duration::from_secs(2);
        while log.bounds().1 < 2 {
            assert!(Instant::now() < deadline, "the ack never reached the log");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    const BODIES: [&str; 6] = ["zero", "one", "two", "three", "four", "five"];

    async fn open_on(kind: QueueType, log: Arc<dyn Log>) -> QueueRef {
        let meta = QueueMeta { name: "q".into(), vhost: "/".into(), durable: true, auto_delete: false, exclusive_owner: None, arguments: FieldTable::new(), created_at: 0, generation: String::new() };
        spawn(meta, QueueConfig { kind, ..Default::default() }, Some(log), Arc::new(NoHost)).await.unwrap()
    }

    /// A queue with [`BODIES`] confirmed long ago, whose log has to copy the older half forward.
    async fn pinned(kind: QueueType) -> (Arc<GatedLog>, QueueRef) {
        let log = gated(1);
        let written = BODIES.iter().zip(0..).map(|(&b, seq)| Record::Enqueue { seq, delivery_count: 0, msg: persistent(b), passed: None }.encode()).collect();
        log.mem.append(written).await.unwrap();
        log.heavy.store(true, Ordering::Relaxed);
        let q = open_on(kind, log.clone()).await;
        (log, q)
    }

    /// Everything a queue hands out that starts on what `log` holds before index `upto`.
    async fn after_a_restart(kind: QueueType, log: &GatedLog, upto: u64) -> Vec<String> {
        let left = log.mem.read(0, usize::MAX, usize::MAX).await.unwrap().into_iter().filter(|(i, _)| *i < upto).map(|(_, e)| e).collect();
        let again = MemLog::new(1);
        again.append(left).await.unwrap();
        let q = open_on(kind, Arc::new(again)).await;
        let mut out = Vec::new();
        while let Some(d) = q.get(1, true).await.unwrap() {
            out.push(String::from_utf8(d.msg.body.to_vec()).unwrap());
        }
        out
    }

    /// Give the queue something to do until `done`.
    async fn busy_until(q: &QueueRef, what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            q.peek(0, 1).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn number(n: u64, open: u64) -> Option<Box<Passed>> {
        Some(Box::new(Passed { number: Number { from: 9, n, open }, held: None, seen: 0, generation: String::new() }))
    }

    async fn passed_on(q: &QueueRef, msg: MessageRef, passed: Option<Box<Passed>>) -> PublishResult {
        let (reply, said) = oneshot::channel();
        q.send(QueueCmd::Publish { msg, confirm: None, reply: Some(reply), passed }).await.unwrap();
        said.await.unwrap()
    }

    async fn bodies(q: &QueueRef) -> Vec<String> {
        q.peek(0, 100).await.unwrap().iter().map(|p| String::from_utf8(p.msg.body.to_vec()).unwrap()).collect()
    }

    /// What another node passes on twice is stored once, by the owner that has it and by the next, though
    /// the queue is full of it by now or knows its key. The same message published twice is stored twice.
    #[tokio::test]
    async fn what_is_passed_on_twice_is_stored_once() {
        for kind in [QueueType::Classic, QueueType::Quorum] {
            let log = Arc::new(MemLog::new(100));
            let meta = QueueMeta { name: "q".into(), vhost: "/".into(), durable: true, auto_delete: false, exclusive_owner: None, arguments: FieldTable::new(), created_at: 0, generation: String::new() };
            let open = async || {
                let config = QueueConfig { kind, max_length: Some(3), overflow: Overflow::RejectPublish, dedup: true, ..Default::default() };
                spawn(meta.clone(), config, Some(log.clone()), Arc::new(NoHost)).await.unwrap()
            };
            let mut keyed = FieldTable::new();
            keyed.insert("x-deduplication-header", crate::value::FieldValue::LongStr(Bytes::from_static(b"k")));
            let props = Properties { delivery_mode: Some(2), headers: Some(keyed), ..Default::default() };
            let keyed = Arc::new(Message::new("", "q", props, Bytes::from_static(b"keyed")));
            let mut q = open().await;
            for (msg, n) in [(persistent("same"), 0), (persistent("same"), 1), (keyed.clone(), 2)] {
                assert_eq!(passed_on(&q, msg, number(n, 0)).await, PublishResult::Accepted);
            }
            for next_owner in [false, true] {
                if next_owner {
                    q.stop().await;
                    q = open().await;
                }
                for (msg, n) in [(persistent("same"), 1), (keyed.clone(), 2), (persistent("same"), 0)] {
                    assert_eq!(passed_on(&q, msg, number(n, 0)).await, PublishResult::Accepted, "{kind:?}, {next_owner}: {n}");
                }
                assert_eq!(bodies(&q).await, ["same", "same", "keyed"]);
                assert_eq!(passed_on(&q, keyed.clone(), number(3, 0)).await, PublishResult::Duplicate);
                assert_eq!(passed_on(&q, persistent("more"), number(4, 0)).await, PublishResult::Rejected);
            }
            // One that was refused isn't here: there's room for it now.
            q.get(1, true).await.unwrap().unwrap();
            assert_eq!(passed_on(&q, persistent("more"), number(4, 0)).await, PublishResult::Accepted);
            assert_eq!(bodies(&q).await, ["same", "keyed", "more"]);
        }
    }

    /// A write fails and lands all the same. The sender never heard of it, and passes the message on again:
    /// to the same owner or to the next one, which stores it.
    #[tokio::test]
    async fn what_was_taken_back_is_stored_when_it_comes_again() {
        for next_owner in [false, true] {
            let log = gated(100);
            let mut q = open_on(QueueType::Classic, log.clone()).await;
            log.fail.store(true, Ordering::Relaxed);
            let first = tokio::spawn({
                let q = q.clone();
                async move { passed_on(&q, persistent("job"), number(0, 0)).await }
            });
            busy_until(&q, "the write", || log.started.load(Ordering::SeqCst) == 1).await;
            log.open.send_modify(|n| *n += 1);
            assert_eq!(first.await.unwrap(), PublishResult::Failed);
            log.fail.store(false, Ordering::Relaxed);
            let opens = tokio::spawn({
                let log = log.clone();
                async move {
                    loop {
                        log.open.send_modify(|n| *n += 1);
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                }
            });
            if next_owner {
                q.stop().await;
                q = open_on(QueueType::Classic, log.clone()).await;
            }
            assert!(bodies(&q).await.is_empty());
            assert_eq!(passed_on(&q, persistent("job"), number(0, 0)).await, PublishResult::Accepted);
            assert_eq!(bodies(&q).await, ["job"], "next owner: {next_owner}");
            opens.abort();
        }
    }

    /// Whoever doesn't know what's behind a record reads it as before, and the other way round.
    #[test]
    fn records_are_read_with_and_without_what_is_behind_them() {
        let msg = persistent("job");
        let enqueue = |passed| Record::Enqueue { seq: 1, delivery_count: 0, msg: msg.clone(), passed }.encode();
        let settle = |unstored| Record::Settle { seqs: vec![1, 2], unstored }.encode();
        let number = Number { from: 1, n: 2, open: 3 };
        for (old, new) in [(enqueue(None), enqueue(Some(number))), (settle(vec![]), settle(vec![2]))] {
            assert!(new.starts_with(&old) && new.len() > old.len());
        }
        assert!(matches!(Record::decode(enqueue(None)).unwrap(), Record::Enqueue { passed: None, .. }));
        assert!(matches!(Record::decode(enqueue(Some(number))).unwrap(), Record::Enqueue { passed: Some(n), .. } if n == number));
        assert!(matches!(Record::decode(settle(vec![])).unwrap(), Record::Settle { seqs, unstored } if seqs == [1, 2] && unstored.is_empty()));
        assert!(matches!(Record::decode(settle(vec![2])).unwrap(), Record::Settle { seqs, unstored } if seqs == [1, 2] && unstored == [2]));
    }

    #[tokio::test]
    async fn a_failed_copy_forward_cuts_nothing_and_is_tried_again_later() {
        for kind in [QueueType::Classic, QueueType::Quorum] {
            for refused in [true, false] {
                let (log, q) = pinned(kind).await;
                log.refuse.store(refused, Ordering::Relaxed);
                log.fail.store(!refused, Ordering::Relaxed);
                let tries = || log.started.load(Ordering::SeqCst);
                busy_until(&q, "the copy", || tries() == 1).await;
                log.open.send_modify(|n| *n += 1);

                // Busy as it is, the queue doesn't try again at once, and all of it is still there:
                // on disk without the copies, and with them if they landed after all.
                for _ in 0..10 {
                    q.peek(0, 1).await.unwrap();
                }
                assert_eq!((tries(), log.bounds().0), (1, 0), "{kind:?}");
                assert_eq!(q.shared.ready.load(Ordering::Relaxed), 6);
                assert_eq!(after_a_restart(kind, &log, 6).await, BODIES, "{kind:?}");
                assert_eq!(after_a_restart(kind, &log, u64::MAX).await, BODIES, "{kind:?}");

                // Later it works. A message acked in between stays gone.
                log.refuse.store(false, Ordering::Relaxed);
                log.fail.store(false, Ordering::Relaxed);
                let d = q.get(1, false).await.unwrap().unwrap();
                assert_eq!(&d.msg.body[..], b"zero");
                q.settle(1, vec![d.seq], Outcome::Ack).await;
                busy_until(&q, "the second try", || tries() == 2).await;
                log.heavy.store(false, Ordering::Relaxed);
                log.open.send_modify(|n| *n += 1);
                busy_until(&q, "the cut", || log.bounds().0 >= 3).await;
                assert_eq!(after_a_restart(kind, &log, u64::MAX).await, BODIES[1..], "{kind:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_stop_between_a_copy_forward_and_its_answer_loses_nothing() {
        for kind in [QueueType::Classic, QueueType::Quorum] {
            let (log, q) = pinned(kind).await;
            busy_until(&q, "the copy", || log.started.load(Ordering::SeqCst) == 1).await;
            assert_eq!(log.bounds().1, 9, "three copies");

            // The queue doesn't wait for them, and until they're durable nothing is cut.
            let d = tokio::time::timeout(Duration::from_secs(2), q.get(1, false)).await.expect("the queue stands still").unwrap().unwrap();
            assert_eq!(&d.msg.body[..], b"zero");
            for _ in 0..10 {
                q.peek(0, 1).await.unwrap();
            }
            assert_eq!(log.bounds().0, 0, "{kind:?}");
            assert_eq!(after_a_restart(kind, &log, 6).await, BODIES, "{kind:?}");
            assert_eq!(after_a_restart(kind, &log, u64::MAX).await, BODIES, "{kind:?}");

            // Acked with its copy on the way, a message is gone from both places.
            q.settle(1, vec![d.seq], Outcome::Ack).await;
            busy_until(&q, "the ack in the log", || log.bounds().1 == 10).await;
            log.heavy.store(false, Ordering::Relaxed);
            log.open.send_modify(|n| *n += 1);
            // With nothing else to do: the answer alone is enough.
            let deadline = Instant::now() + Duration::from_secs(10);
            while log.bounds().0 < 3 {
                assert!(Instant::now() < deadline, "the front was never cut");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(after_a_restart(kind, &log, u64::MAX).await, BODIES[1..], "{kind:?}");
        }
    }
}
