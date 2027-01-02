//! A virtual host: its exchanges, queues and bindings, routing and publishing.

use crate::broker::{Bindings, Broker};
use crate::deadletter;
use crate::delayed::Delayed;
use crate::error::{ACCESS_REFUSED, AmqpError, NOT_FOUND, PRECONDITION_FAILED, Result};
use crate::exchange::{Binding, Dest, DestKind, Exchange, ExchangeKind, ExchangeRef, TooMany, Work};
use crate::gate::{Gate, Pass};
use crate::message::{Message, MessageRef};
use crate::meta::{self, kind};
use crate::pace::{self, Goes, Hold, Pace};
use crate::policy::{self, Target};
use crate::queue::config::{Overflow, QueueConfig, QueueType, declared_type};
use crate::queue::engine::QueueHost;
use crate::queue::unopened;
use crate::queue::letters::{Arrived, Handed};
use crate::queue::{ConfirmTicket, ConnId, PublishResult, QueueCmd, QueueMeta, QueueRef};
use crate::value::{FieldTable, FieldValue};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::oneshot;
use tracing::warn;

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct VHostInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub default_queue_type: Option<String>,
    #[serde(default)]
    pub tracing: bool,
    /// `max-connections`, `max-queues`, and roll's `max-publish-rate` (messages/s) and
    /// `max-publish-bytes-rate` (negative or absent: unlimited, or the broker's default budget).
    #[serde(default)]
    pub limits: HashMap<String, i64>,
    /// `vh_` and 20 hex digits. This and the next two are written once and never change: whoever makes a vhost of the same name
    /// later makes another one. (None: from before there were any, for as long as it takes to give it one.)
    #[serde(default)]
    pub id: Option<String>,
    /// Who made it: [`OPERATOR`], [`PROJECT`] or [`OTHER`]. (None: a version before this one made it, and nobody knows.)
    #[serde(default)]
    pub made_by: Option<String>,
    /// In ms since 1970, if that's known.
    #[serde(default)]
    pub made_at: Option<u64>,
    /// Since when it's being deleted. One that's being made has this too until it's done, the same as `made_at`: it's nobody's yet, and if
    /// whoever makes it doesn't come so far it's deleted again.
    #[serde(default)]
    pub deleting: Option<u64>,
}

impl VHostInfo {
    pub(crate) fn is_being_made(&self) -> bool {
        self.deleting.is_some() && self.deleting == self.made_at
    }
}

/// [`VHostInfo::made_by`]: a request with roll's own operator token.
pub const OPERATOR: &str = "operator";
/// One for a workspace project.
pub const PROJECT: &str = "project";
/// roll previews, with roll's own operator token: a copy for a change.
pub const PREVIEW: &str = "preview";
/// Any other: a narrower token, a client of the management API, a file with definitions.
pub const OTHER: &str = "other";

pub(crate) fn new_id() -> String {
    format!("vh_{:016x}{:04x}", crate::rand_u64(), crate::rand_u64() as u16)
}

/// Whether a name could be taken for an id. No vhost gets such a name.
pub fn reads_like_an_id(name: &str) -> bool {
    name.starts_with("vh_")
}

#[derive(Default, Debug)]
pub struct VHostStats {
    pub published: AtomicU64,
    pub published_bytes: AtomicU64,
    pub routed: AtomicU64,
    pub unroutable: AtomicU64,
    /// Dead letters no queue took: the message is gone.
    pub dead_letters_dropped: AtomicU64,
    /// Unix ms of the last warning about them.
    dead_letters_warned_ms: AtomicU64,
    /// And about those a queue keeps because they can't leave.
    dead_letters_kept_warned_ms: AtomicU64,
    pub returned: AtomicU64,
    pub confirmed: AtomicU64,
    pub delivered: AtomicU64,
    pub delivered_bytes: AtomicU64,
    pub acked: AtomicU64,
    pub connections: AtomicU64,
    pub channels: AtomicU64,
    /// Connection-seconds accumulated by closed connections (live ones are added on read).
    pub connection_ms_closed: AtomicU64,
    /// Unix ms of the last client activity (connect, publish, deliver). Drives scale-to-zero.
    pub last_active_ms: AtomicU64,
    /// Time publishers spent waiting for the vhost's publish budget, in ms.
    pub throttled_ms: AtomicU64,
}

/// A vhost's publish budget: a token bucket per rate (one second's worth deep) that publishers
/// may overdraw, then wait off. Waiting holds up the publisher's channel and, through TCP, the
/// client, like RabbitMQ's flow control, so a busy tenant slows itself down, not its neighbours.
#[derive(Default)]
struct Budget {
    msgs: AtomicU64,
    bytes: AtomicU64,
    bucket: Mutex<Bucket>,
}

#[derive(Default)]
struct Bucket {
    at: Option<std::time::Instant>,
    msgs: f64,
    bytes: f64,
}

/// The longest a publisher waits off one overdraft (a huge message against a small budget).
const MAX_THROTTLE_S: f64 = 5.0;

/// How a message was sent on, and how many more the vhost holds by it.
#[derive(Clone, Copy, Default)]
struct Beyond {
    goes: Goes,
    more: usize,
}

/// A message somebody publishes goes to so many queues at once. For more of them, its copies count as
/// the vhost's own ([`Pace`]).
const COPIES: usize = 100;

/// How often a message that waits looks whether its vhost or its queue stops.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(500);

/// How long a vhost that stops waits for messages already on their way between its queues.
const LAST_MESSAGES: std::time::Duration = std::time::Duration::from_secs(5);

/// A queue whose dead letters lead nowhere can drop thousands a second: one line says how many.
const WARN_EVERY_MS: u64 = 60_000;

/// Whether to warn about it again, when it was last done at `warned`.
fn now_and_then(warned: &AtomicU64) -> bool {
    let (now, last) = (crate::now_ms(), warned.load(Ordering::Relaxed));
    now.saturating_sub(last) >= WARN_EVERY_MS && warned.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
}

/// Why a message isn't routed that's beyond [`Work::MAX`].
const TOO_MANY: &str = "too many bindings to go through for this routing key";

/// Finding a message's queues took long from here on: others get the thread after it.
const ROUTES_LONG: std::time::Duration = std::time::Duration::from_millis(5);

/// How long a queue has to store a message that waits elsewhere for that. Later it counts as not
/// taken, and is sent again (RabbitMQ waits as long).
const ARRIVES_WITHIN: std::time::Duration = std::time::Duration::from_secs(180);

/// After so many tries (15 seconds) a queue that's bound but can't be found is gone.
const UNKNOWN_TRIES: u32 = 5;

/// A message sent on, and the queues that haven't said yet whether they have it.
struct SentOn {
    msg: MessageRef,
    at: Vec<String>,
    asked: Vec<(String, QueueRef, oneshot::Receiver<bool>, oneshot::Receiver<PublishResult>)>,
    /// Queues it's bound for that aren't here.
    unknown: usize,
    /// Those that were full.
    refused: usize,
    /// How it went, if the vhost holds a lot already.
    beyond: Beyond,
}

/// BCC recipients must not see the header.
fn without_bcc(msg: MessageRef) -> MessageRef {
    if msg.props.header("BCC").is_none() {
        return msg;
    }
    let mut p = msg.props.clone();
    if let Some(h) = p.headers.as_mut() {
        h.remove("BCC");
    }
    Arc::new(msg.with_props(&msg.exchange, &msg.routing_key, p))
}

impl Bucket {
    /// Take `n` from a bucket refilled at `rate`/s since `dt`; the wait it now owes, in seconds.
    fn take(level: &mut f64, rate: u64, dt: f64, n: u64) -> f64 {
        if rate == 0 {
            return 0.0;
        }
        let r = rate as f64;
        *level = ((*level + dt * r).min(r) - n as f64).max(-MAX_THROTTLE_S * r);
        (-*level / r).max(0.0)
    }
}

pub struct DeclareQueue {
    pub name: String,
    pub durable: bool,
    pub exclusive_owner: Option<ConnId>,
    pub auto_delete: bool,
    pub args: FieldTable,
    pub passive: bool,
}

#[derive(Debug)]
pub struct DeclareOk {
    pub queue: QueueRef,
    pub name: String,
    pub messages: u32,
    pub consumers: u32,
}

/// Result of routing one message.
pub struct PublishOutcome {
    /// Queues the message went to (0 = unroutable).
    pub routed: usize,
    /// The caller's ticket, handed back so a `basic.return` can go out before the ack.
    pub confirm: Option<ConfirmTicket>,
}

pub struct VHost {
    pub name: String,
    broker: Weak<Broker>,
    me: Weak<VHost>,
    pub info: RwLock<VHostInfo>,
    exchanges: RwLock<HashMap<String, ExchangeRef>>,
    queues: RwLock<HashMap<String, QueueRef>>,
    /// destination → sources bound to it (for cleanup when the destination goes away).
    reverse: Mutex<HashMap<Dest, HashSet<String>>>,
    /// Serialises topology changes (declares, deletes, binds) within the vhost.
    pub(crate) topo: tokio::sync::Mutex<()>,
    /// Queues that were deleted here and whose rows are still there ([`VHost::topo_for`]).
    deleting: tokio::sync::watch::Sender<HashSet<String>>,
    delayed: Mutex<HashMap<String, Arc<Delayed>>>,
    /// Exchange-level dedup caches (`x-message-deduplication` exchanges).
    dedup: Arc<Mutex<HashMap<String, DedupCache>>>,
    budget: Budget,
    /// How fast its messages move by themselves.
    pub(crate) pace: Arc<Pace>,
    /// Shut while it's put together, closed when it stops.
    pub(crate) gate: Gate,
    pub stats: VHostStats,
}

/// The duplicates that came while the first message was being stored. None once it is.
type Waiting = Arc<Mutex<Option<Vec<ConfirmTicket>>>>;

/// What an exchange has had, each with when it's forgotten.
#[derive(Default)]
struct DedupCache {
    seen: HashMap<String, (u64, Waiting)>,
    order: VecDeque<(String, Waiting)>,
}

impl DedupCache {
    fn add(&mut self, key: String, expires: u64, first: Waiting, size: usize) {
        self.seen.insert(key.clone(), (expires, first.clone()));
        self.order.push_back((key, first));
        while self.order.len() > size {
            if let Some((key, first)) = self.order.pop_front() {
                self.unsee(&key, &first);
            }
        }
    }

    fn forget(&mut self, key: &str, first: &Waiting) {
        self.unsee(key, first);
        // It came not long ago.
        if let Some(at) = self.order.iter().rposition(|(_, f)| Arc::ptr_eq(f, first)) {
            self.order.remove(at);
        }
    }

    /// Unless the same key has come again since.
    fn unsee(&mut self, key: &str, first: &Waiting) {
        if self.seen.get(key).is_some_and(|(_, f)| Arc::ptr_eq(f, first)) {
            self.seen.remove(key);
        }
    }
}

impl std::fmt::Debug for VHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VHost").field("name", &self.name).finish()
    }
}

struct Host(Weak<VHost>);

impl QueueHost for Host {
    fn letter_dropped(&self, exchange: &str, from_queue: &str, why: &str) {
        if let Some(vh) = self.0.upgrade() {
            vh.dead_letter_dropped(exchange, from_queue, why);
        }
    }
    fn hand_over(&self, exchange: String, letters: Vec<Handed>, from_queue: String, pass: Pass) {
        let Some(vh) = self.0.upgrade() else { return };
        tokio::spawn(async move {
            vh.pass_on(&exchange, letters, &from_queue).await;
            drop(pass);
        });
    }

    fn gate(&self) -> Gate {
        self.0.upgrade().map_or_else(Gate::closed, |vh| vh.gate.clone())
    }

    fn pace(&self) -> Arc<Pace> {
        self.0.upgrade().map(|vh| vh.pace.clone()).unwrap_or_default()
    }

    fn queue_removed(&self, name: &str) {
        let Some(vh) = self.0.upgrade() else { return };
        let name = name.to_string();
        // Only drop the map entry if it's still the queue that deleted itself.
        let removed = {
            let mut qs = vh.queues.write();
            match qs.get(&name) {
                Some(q) if q.is_deleted() => {
                    vh.deleting.send_modify(|d| {
                        d.insert(name.clone());
                    });
                    qs.remove(&name)
                }
                _ => None,
            }
        };
        if let Some(q) = removed {
            let done = Deleted(vh.clone(), name);
            tokio::spawn(async move {
                vh.after_queue_removed(&q).await;
                drop(done);
            });
        }
    }
}

/// Dropped once a deleted queue's row is settled.
struct Deleted(Arc<VHost>, String);

impl Drop for Deleted {
    fn drop(&mut self) {
        self.0.deleting.send_modify(|d| {
            d.remove(&self.1);
        });
    }
}

pub const SYSTEM_EXCHANGES: &[(&str, &str)] =
    &[("amq.direct", "direct"), ("amq.fanout", "fanout"), ("amq.topic", "topic"), ("amq.headers", "headers"), ("amq.match", "headers")];

pub fn generate_queue_name() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut b = [0u8; 22];
    roll_crypto::random(&mut b);
    let s: String = b.iter().map(|x| ALPHABET[(*x & 63) as usize] as char).collect();
    format!("amq.gen-{s}")
}

fn inequivalent(arg: &str, what: &str, name: &str, vhost: &str, received: impl std::fmt::Display, current: impl std::fmt::Display) -> AmqpError {
    AmqpError::new(
        PRECONDITION_FAILED,
        format!("inequivalent arg '{arg}' for {what} '{name}' in vhost '{vhost}': received '{received}' but current is '{current}'"),
    )
}

/// Queue arguments RabbitMQ compares on redeclaration.
const CHECKED_QUEUE_ARGS: &[&str] = &[
    "x-expires",
    "x-message-ttl",
    "x-dead-letter-exchange",
    "x-dead-letter-routing-key",
    "x-max-length",
    "x-max-length-bytes",
    "x-max-priority",
    "x-overflow",
    "x-queue-mode",
    "x-single-active-consumer",
    "x-delivery-limit",
    "x-max-age",
];

fn describe_arg(v: Option<&FieldValue>) -> String {
    match v {
        None => "none".into(),
        Some(v) => format!("the value '{}'", v.to_json().to_string().trim_matches('"')),
    }
}

/// The queue a row declares.
pub(crate) fn meta_of(vhost: &str, row: &Value) -> QueueMeta {
    QueueMeta {
        name: row["name"].as_str().unwrap_or_default().into(),
        vhost: vhost.into(),
        durable: true,
        auto_delete: row["auto_delete"].as_bool().unwrap_or(false),
        exclusive_owner: None,
        arguments: FieldTable::from_json(&row["arguments"]),
        created_at: row["created_at"].as_i64().unwrap_or(0),
        generation: meta::generation_of(row).into(),
    }
}

/// How long deleting a queue's row is tried.
const ROW_TRIED_FOR: std::time::Duration = std::time::Duration::from_secs(3);
/// How long whoever deletes a queue waits for that.
const ROW_GONE_WITHIN: std::time::Duration = std::time::Duration::from_secs(45);

impl VHost {
    /// This one, for what's written into it ([`meta::MetaStore::write_of`]).
    pub fn of(&self) -> meta::Of {
        meta::Of { vhost: self.name.clone(), id: self.info.read().id.clone() }
    }

    pub(crate) fn new(broker: Weak<Broker>, info: VHostInfo) -> Arc<Self> {
        let own = broker.upgrade().map(|b| b.config.vhost_own).unwrap_or_default();
        let vh = Arc::new_cyclic(|me| {
            let mut exchanges = HashMap::new();
            exchanges.insert(String::new(), Arc::new(Exchange::new("", ExchangeKind::Direct, true, false, false, FieldTable::new())));
            for (n, k) in SYSTEM_EXCHANGES {
                let kind = ExchangeKind::parse(k, &FieldTable::new()).unwrap();
                exchanges.insert(n.to_string(), Arc::new(Exchange::new(*n, kind, true, false, false, FieldTable::new())));
            }
            exchanges.insert(
                "amq.rabbitmq.trace".into(),
                Arc::new(Exchange::new("amq.rabbitmq.trace", ExchangeKind::Topic, true, false, true, FieldTable::new())),
            );
            VHost {
                name: info.name.clone(),
                broker,
                me: me.clone(),
                info: RwLock::new(info),
                exchanges: RwLock::new(exchanges),
                queues: RwLock::default(),
                reverse: Mutex::default(),
                topo: tokio::sync::Mutex::new(()),
                deleting: Default::default(),
                delayed: Mutex::default(),
                dedup: Arc::default(),
                // Idle since it loaded: a vhost woken by a connecting client must not look idle
                // to the reaper before that client has registered.
                budget: Budget::default(),
                pace: Arc::new(Pace::new(own)),
                gate: Gate::default(),
                stats: VHostStats { last_active_ms: AtomicU64::new(crate::now_ms()), ..Default::default() },
            }
        });
        vh.refresh_limits();
        vh
    }

    /// Re-read the publish budget after the vhost's limits changed.
    pub(crate) fn refresh_limits(&self) {
        let (rate, bytes) = self.broker.upgrade().map(|b| (b.config.vhost_publish_rate, b.config.vhost_publish_bytes_rate)).unwrap_or_default();
        let limits = &self.info.read().limits;
        let get = |k: &str, default: u64| limits.get(k).map(|v| (*v).max(0) as u64).unwrap_or(default);
        let (msgs, bytes) = (get("max-publish-rate", rate), get("max-publish-bytes-rate", bytes));
        self.budget.msgs.store(msgs, Ordering::Relaxed);
        self.budget.bytes.store(bytes, Ordering::Relaxed);
        self.pace.publish_limits(msgs, bytes);
    }

    /// Wait until the vhost's publish budget covers `msgs` messages of `bytes` bytes (see
    /// [`Budget`]). Free without a budget. Every publish path goes through here.
    pub async fn throttle(&self, msgs: u64, bytes: u64) {
        let wait = self.spend(msgs, bytes);
        if wait > 0.0 {
            self.stats.throttled_ms.fetch_add((wait * 1000.0) as u64, Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_secs_f64(wait)).await;
        }
    }

    /// Take this from the publish budget, and say how long to wait then, in seconds.
    fn spend(&self, msgs: u64, bytes: u64) -> f64 {
        let (mr, br) = (self.budget.msgs.load(Ordering::Relaxed), self.budget.bytes.load(Ordering::Relaxed));
        if mr == 0 && br == 0 {
            return 0.0;
        }
        let mut b = self.budget.bucket.lock();
        let now = std::time::Instant::now();
        // A fresh bucket starts full.
        let dt = b.at.map_or(1.0, |t| now.duration_since(t).as_secs_f64());
        b.at = Some(now);
        let b = &mut *b;
        Bucket::take(&mut b.msgs, mr, dt, msgs).max(Bucket::take(&mut b.bytes, br, dt, bytes))
    }

    /// Why `l` can't go to these queues yet. If it can, its copies are counted, before they're made.
    /// `more`: so many more messages the vhost holds then.
    fn held_back(&self, l: &Handed, names: &[String]) -> Result<Beyond, Hold> {
        let (size, again) = (l.msg.size(), deadletter::steps(&l.msg) > 1);
        let last = l.tell.is_last();
        let to: Vec<&String> = names.iter().filter(|n| !l.at.contains(n)).collect();
        let copies = to.len();
        if copies == 0 {
            return Ok(Beyond::default());
        }
        let more = to.iter().filter(|n| self.keeps(n)).count().saturating_sub(1);
        if last && self.gate.pass().is_none() {
            // Its queue is gone and the vhost stops: it goes now, or never.
            self.pace.count(copies, more, size, again);
            return Ok(Beyond::default());
        }
        let mut goes = Goes::Freely;
        let room = more == 0 || last || self.has_room(again);
        let hold = self.pace.take(copies, more, size, again, || {
            room || self.pace.beyond(more, size, || self.counts()).inspect(|g| goes = *g).is_some()
        });
        if let Some(hold) = hold {
            return Err(hold);
        }
        // Whoever publishes waits for it, where that has a limit.
        self.spend(copies as u64, (copies * size) as u64);
        Ok(Beyond { goes, more })
    }

    /// Whether what this queue gets stays in the vhost's memory. A stream's is in its log.
    fn keeps(&self, name: &str) -> bool {
        self.queue(name).is_none_or(|q| q.kind != QueueType::Stream)
    }

    /// Whether a dead letter that has left its queue counts as one less there: not on its first
    /// step, unless no queue has it.
    fn is_gone(&self, msg: &Message, at: &[String]) -> bool {
        deadletter::steps(msg) > 1 || !at.iter().any(|n| self.keeps(n))
    }

    /// What each queue has counted since it started.
    fn counts(&self) -> Vec<(String, pace::Counts)> {
        let of = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let queues = self.queues.read();
        let kept = queues.iter().filter(|(_, q)| q.kind != QueueType::Stream);
        kept.map(|(name, q)| (name.clone(), [of(&q.shared.gone), of(&q.shared.gone_bytes), of(&q.shared.made), of(&q.shared.made_bytes)])).collect()
    }

    /// Whether there's room for one message to become several: not while the server is short of
    /// memory or disk, and for one that has moved before not while the vhost holds a lot already.
    fn has_room(&self, again: bool) -> bool {
        if self.broker.upgrade().is_some_and(|b| b.alarm.load(Ordering::Relaxed)) {
            return false;
        }
        if !again {
            return true;
        }
        let room = self.pace.has_room(|| self.holds_now());
        if room {
            self.pace.within();
        }
        room
    }

    /// The messages in all its queues, those on their way out included, and their bytes.
    pub(crate) fn holds_now(&self) -> (u64, u64) {
        let of = |n: &AtomicU64| n.load(Ordering::Relaxed);
        // A stream's messages are in its log, not in memory.
        self.queues.read().values().filter(|q| q.kind != QueueType::Stream).map(|q| &q.shared).fold((0, 0), |(n, bytes), s| {
            (n + s.messages() + of(&s.leaving), bytes + of(&s.ready_bytes) + of(&s.unacked_bytes) + of(&s.leaving_bytes))
        })
    }

    /// Wait that long. False if passing it on is no longer up to this server: the vhost stops, or
    /// the queue it's in has.
    async fn wait_out(&self, hold: Hold, l: &Handed) -> bool {
        let until = tokio::time::Instant::now() + hold.wait;
        loop {
            tokio::time::sleep_until(until.min(tokio::time::Instant::now() + LOOK_AGAIN)).await;
            if self.gate.pass().is_none() || !l.tell.heard() {
                return l.tell.is_last();
            }
            if tokio::time::Instant::now() >= until {
                return true;
            }
        }
    }

    /// For a publisher whose message goes to a lot of queues, or to one with more letters waiting
    /// than it may hold itself: wait while `held` says so, but no longer than for its own limit.
    async fn hold_publisher(&self, until: tokio::time::Instant, mut held: impl FnMut() -> Option<std::time::Duration>) {
        let began = tokio::time::Instant::now();
        while tokio::time::Instant::now() < until
            && let Some(wait) = held()
        {
            tokio::time::sleep_until(until.min(tokio::time::Instant::now() + wait)).await;
        }
        let ms = began.elapsed().as_millis() as u64;
        if ms > 0 {
            self.stats.throttled_ms.fetch_add(ms, Ordering::Relaxed);
        }
    }

    /// A message somebody publishes waits no longer than that, whatever queues it goes to.
    fn holds_until(&self) -> tokio::time::Instant {
        tokio::time::Instant::now() + std::time::Duration::from_secs_f64(MAX_THROTTLE_S)
    }

    /// Its letters wait, and are more than it may hold.
    async fn letters_first(&self, q: &QueueRef, until: tokio::time::Instant) {
        let over = || q.shared.waits.load(Ordering::Relaxed) & pace::OVER_LENGTH != 0;
        if over() {
            self.hold_publisher(until, || over().then_some(std::time::Duration::from_millis(50))).await;
        }
    }

    pub fn broker(&self) -> Arc<Broker> {
        self.broker.upgrade().expect("broker dropped")
    }

    fn host(&self) -> Arc<dyn QueueHost> {
        Arc::new(Host(self.me.clone()))
    }

    fn me(&self) -> Arc<VHost> {
        self.me.upgrade().expect("in use")
    }

    pub fn touch(&self) {
        self.stats.last_active_ms.store(crate::now_ms(), Ordering::Relaxed);
    }

    pub fn default_queue_type(&self) -> QueueType {
        let dqt = self.info.read().default_queue_type.clone();
        dqt.as_deref().and_then(QueueType::parse).or_else(|| QueueType::parse(&self.broker().config.default_queue_type)).unwrap_or_default()
    }

    // ── lookups ──

    pub fn exchange(&self, name: &str) -> Option<ExchangeRef> {
        self.exchanges.read().get(name).cloned()
    }

    pub fn exchanges(&self) -> Vec<ExchangeRef> {
        let mut v: Vec<_> = self.exchanges.read().values().cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn queue(&self, name: &str) -> Option<QueueRef> {
        self.queues.read().get(name).cloned()
    }

    pub fn queues(&self) -> Vec<QueueRef> {
        let mut v: Vec<_> = self.queues.read().values().cloned().collect();
        v.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
        v
    }

    /// Visit every queue without collecting or sorting them (samplers walk them all often).
    pub fn for_each_queue(&self, mut f: impl FnMut(&QueueRef)) {
        for q in self.queues.read().values() {
            f(q);
        }
    }

    /// Visit every exchange without collecting or sorting them.
    pub fn for_each_exchange(&self, mut f: impl FnMut(&ExchangeRef)) {
        for x in self.exchanges.read().values() {
            f(x);
        }
    }

    pub fn queue_count(&self) -> usize {
        self.queues.read().len()
    }

    pub fn exchange_or_404(&self, name: &str) -> Result<ExchangeRef> {
        self.exchange(name).ok_or_else(|| AmqpError::not_found(format!("exchange '{name}' in vhost '{}'", self.name)))
    }

    /// A queue the connection may use (exclusive queues belong to their connection).
    pub fn queue_for(&self, name: &str, conn: Option<ConnId>) -> Result<QueueRef> {
        let q = self.queue(name).ok_or_else(|| AmqpError::not_found(format!("queue '{name}' in vhost '{}'", self.name)))?;
        self.check_exclusive(&q, conn)?;
        Ok(q)
    }

    fn check_exclusive(&self, q: &QueueRef, conn: Option<ConnId>) -> Result<()> {
        if let Some(owner) = q.meta.exclusive_owner
            && Some(owner) != conn
            && conn.is_some()
        {
            return Err(AmqpError::locked(format!(
                "cannot obtain exclusive access to locked queue '{}' in vhost '{}'. It could be originally declared on another connection or the exclusive property value does not match that of the original declaration.",
                q.meta.name, self.name
            )));
        }
        Ok(())
    }

    pub fn bindings(&self) -> Vec<Binding> {
        let mut out = Vec::new();
        // The default exchange's implicit bindings, as the management API lists them.
        for q in self.queues() {
            out.push(Binding { source: String::new(), dest: Dest::queue(&q.meta.name), routing_key: q.meta.name.clone(), args: FieldTable::new() });
        }
        for ex in self.exchanges() {
            if !ex.is_default() {
                out.extend(ex.bindings());
            }
        }
        out
    }

    // ── exchanges ──

    #[allow(clippy::too_many_arguments)]
    pub async fn declare_exchange(
        &self,
        name: &str,
        kind_name: &str,
        durable: bool,
        auto_delete: bool,
        internal: bool,
        args: FieldTable,
        passive: bool,
    ) -> Result<ExchangeRef> {
        if passive {
            return self.exchange_or_404(name);
        }
        if name.is_empty() {
            return Err(AmqpError::access_refused("operation not permitted on the default exchange"));
        }
        let kind = ExchangeKind::parse(kind_name, &args)?;
        // One that's there needs neither the lock nor the metadata.
        if let Some(ex) = self.exchange(name) {
            return self.same_exchange(ex, &kind, durable, auto_delete, internal, &args);
        }
        let _g = self.topo.lock().await;
        if let Some(ex) = self.exchange(name) {
            return self.same_exchange(ex, &kind, durable, auto_delete, internal, &args);
        }
        if name.starts_with("amq.") {
            return Err(AmqpError::access_refused(format!("exchange name '{name}' contains reserved prefix 'amq.*'")));
        }
        let delayed = matches!(kind, ExchangeKind::Delayed(_));
        let ex = Arc::new(Exchange::new(name, kind, durable, auto_delete, internal, args.clone()));
        let mut generation = String::new();
        if durable {
            let mut v = json!({
                "name": name, "vhost": self.name, "type": kind_name, "durable": durable,
                "auto_delete": auto_delete, "internal": internal, "arguments": args.to_json(),
            });
            if delayed {
                v["generation"] = format!("{:016x}", crate::rand_u64()).into();
                generation = self.claim_delayed(name, &v).await?;
            } else {
                self.broker().meta.put(kind::EXCHANGE, &meta::key(&[&self.name, name]), &v).await?;
            }
        }
        self.exchanges.write().insert(name.to_string(), ex.clone());
        if delayed {
            self.start_delayed(name, durable, &generation);
        }
        Ok(ex)
    }

    /// `ex` declared again: it must be what's wanted.
    fn same_exchange(&self, ex: ExchangeRef, kind: &ExchangeKind, durable: bool, auto_delete: bool, internal: bool, args: &FieldTable) -> Result<ExchangeRef> {
        let (vh, what, name) = (&self.name, "exchange", ex.name.as_str());
        if ex.kind.name() != kind.name() {
            return Err(inequivalent("type", what, name, vh, kind.name(), ex.kind.name()));
        }
        if ex.durable != durable {
            return Err(inequivalent("durable", what, name, vh, durable, ex.durable));
        }
        if ex.auto_delete != auto_delete {
            return Err(inequivalent("auto_delete", what, name, vh, auto_delete, ex.auto_delete));
        }
        if ex.internal != internal {
            return Err(inequivalent("internal", what, name, vh, internal, ex.internal));
        }
        let (a, b) = (args.get("alternate-exchange"), ex.args.get("alternate-exchange"));
        if a.map(|v| v.as_str()) != b.map(|v| v.as_str()) {
            return Err(AmqpError::precondition(format!(
                "inequivalent arg 'alternate-exchange' for exchange '{name}' in vhost '{vh}': received {} but current is {}",
                describe_arg(a),
                describe_arg(b)
            )));
        }
        Ok(ex)
    }

    pub async fn delete_exchange(&self, name: &str, if_unused: bool) -> Result<()> {
        if name.is_empty() {
            return Err(AmqpError::access_refused("operation not permitted on the default exchange"));
        }
        if name.starts_with("amq.") {
            return Err(AmqpError::access_refused(format!("deletion of system exchange '{name}' in vhost '{}' is not allowed", self.name)));
        }
        let _g = self.topo.lock().await;
        self.delete_exchange_locked(name, if_unused).await
    }

    async fn delete_exchange_locked(&self, name: &str, if_unused: bool) -> Result<()> {
        let ex = self.exchange_or_404(name)?;
        let dest = Dest::exchange(name);
        let has_dest_bindings = self.reverse.lock().get(&dest).is_some_and(|s| !s.is_empty());
        if if_unused && (ex.binding_count() > 0 || has_dest_bindings) {
            return Err(AmqpError::precondition(format!("exchange '{name}' in vhost '{}' in use", self.name)));
        }
        // The metadata first: if that fails, nothing has changed.
        if ex.durable {
            self.broker().meta.delete(kind::EXCHANGE, &meta::key(&[&self.name, name])).await?;
        }
        self.exchanges.write().remove(name);
        // Bindings from this exchange.
        for b in ex.bindings() {
            self.forget_binding(&b).await;
        }
        // Bindings to this exchange.
        let sources = self.reverse.lock().remove(&dest).unwrap_or_default();
        for s in sources {
            if let Some(src) = self.exchange(&s) {
                for b in src.bindings().into_iter().filter(|b| b.dest == dest) {
                    src.unbind(&b.dest, &b.routing_key, &b.args);
                    self.delete_binding_meta(&b).await;
                }
                self.maybe_auto_delete_exchange(&src).await;
            }
        }
        self.end_delayed(name);
        self.dedup.lock().remove(name);
        Ok(())
    }

    async fn maybe_auto_delete_exchange(&self, ex: &ExchangeRef) {
        if ex.auto_delete && ex.binding_count() == 0 && !ex.is_default() && self.exchange(&ex.name).is_some() {
            let _ = Box::pin(self.delete_exchange_locked(&ex.name, false)).await;
        }
    }

    // ── queues ──

    pub async fn declare_queue(&self, d: DeclareQueue) -> Result<DeclareOk> {
        let name = if d.name.is_empty() { generate_queue_name() } else { d.name.clone() };
        if let Some(q) = self.queue(&name) {
            return self.redeclare(q, &d, d.exclusive_owner).await;
        }
        if d.passive {
            return Err(AmqpError::new(NOT_FOUND, format!("no queue '{name}' in vhost '{}'", self.name)));
        }
        if name.starts_with("amq.") && !d.name.is_empty() {
            return Err(AmqpError::new(ACCESS_REFUSED, format!("queue name '{name}' contains reserved prefix 'amq.*'")));
        }
        let _g = self.topo_for(&name).await;
        if let Some(q) = self.queue(&name) {
            return self.redeclare(q, &d, d.exclusive_owner).await;
        }
        if let Some(max) = self.info.read().limits.get("max-queues").copied().filter(|v| *v >= 0)
            && self.queue_count() as i64 >= max
        {
            return Err(AmqpError::precondition(format!("cannot declare queue '{name}': queue limit in vhost '{}' ({max}) is reached", self.name)));
        }
        let meta = QueueMeta {
            name: name.clone(),
            vhost: self.name.clone(),
            durable: d.durable,
            auto_delete: d.auto_delete,
            exclusive_owner: d.exclusive_owner,
            arguments: d.args.clone(),
            created_at: crate::now_ms() as i64 / 1000,
            generation: format!("{:016x}", crate::rand_u64()),
        };
        let (kind, _) = self.declared(&meta)?;
        if d.durable && d.exclusive_owner.is_none() {
            let v = json!({
                "name": name, "vhost": self.name, "durable": true, "auto_delete": d.auto_delete,
                "arguments": d.args.to_json(), "type": kind.name(), "generation": meta.generation,
                "created_at": meta.created_at,
            });
            // First its row, then its log: a queue has one of each, whichever node declares it.
            let row = self.claim_queue(&name, &v).await?;
            // One that's new here has none yet.
            let mine = meta::generation_of(&row) == meta.generation;
            let bindings = if mine { Vec::new() } else { Bindings::default().of(&self.broker(), self, |b| b.dest == Dest::queue(&name)).await? };
            unopened::open(&self.me(), meta_of(&self.name, &row), unopened::OPENS_WITHIN).await;
            bindings.into_iter().for_each(|b| self.restore_binding(b));
            let q = self.queue(&name).ok_or_else(|| AmqpError::internal(format!("queue '{name}' is gone")))?;
            return self.redeclare(q, &d, None).await;
        }
        let q = self.start_queue(meta).await?;
        self.queues.write().insert(name.clone(), q.clone());
        Ok(DeclareOk { queue: q, name, messages: 0, consumers: 0 })
    }

    /// Write a new queue's row, unless it has one already. Returns the one it has.
    async fn claim_queue(&self, name: &str, row: &Value) -> Result<Value> {
        let (meta, key) = (&self.broker().meta, meta::key(&[&self.name, name]));
        for _ in 0..10 {
            let claimed = meta.cas(kind::QUEUE, &key, None, row).await;
            if let Ok(Some(_)) = claimed {
                return Ok(row.clone());
            }
            // It has one. Or it's written, and the answer got lost.
            if let Some(there) = meta.get(kind::QUEUE, &key).await? {
                return Ok(there);
            }
            claimed?;
        }
        Err(AmqpError::internal(format!("queue '{name}' in vhost '{}' is declared and deleted all the time", self.name)))
    }

    /// What kind of queue `meta` declares.
    pub(crate) fn kind_of(&self, meta: &QueueMeta) -> Result<QueueType> {
        declared_type(&meta.arguments, &meta.name, &self.name, self.default_queue_type())
    }

    /// `new` takes the place of the queue `old`, if that still has it, after `first`: whoever looks
    /// the name up meanwhile waits. Whether it did.
    pub(crate) fn replace_queue(&self, old: &Weak<crate::queue::QueueHandle>, new: &QueueRef, first: impl FnOnce()) -> bool {
        let mut queues = self.queues.write();
        let there = queues.get(&new.meta.name).is_some_and(|q| std::ptr::eq(Arc::as_ptr(q), old.as_ptr()));
        if there {
            first();
            queues.insert(new.meta.name.clone(), new.clone());
        }
        there
    }

    /// `name` was started, and is gone: a cluster lets go of it too.
    pub(crate) fn forget_placed(&self, name: &str) {
        if self.queue(name).is_none()
            && let Some(p) = self.broker().placement()
        {
            p.forget(&self.name, name);
        }
    }

    /// The queue is gone, by its own doing.
    pub(crate) fn removed(&self, name: &str) {
        self.host().queue_removed(name);
    }

    /// What `meta` declares, if that can be.
    fn declared(&self, meta: &QueueMeta) -> Result<(QueueType, QueueConfig)> {
        let (name, vh) = (&meta.name, &self.name);
        let kind = self.kind_of(meta)?;
        if kind != QueueType::Classic {
            let bad = if !meta.durable {
                Some("non-durable")
            } else if meta.exclusive() {
                Some("exclusive")
            } else if meta.auto_delete {
                Some("auto-delete")
            } else {
                None
            };
            if let Some(b) = bad {
                return Err(AmqpError::precondition(format!("invalid property '{b}' for queue '{name}' in vhost '{vh}'")));
            }
        }
        let config = self.queue_config(kind, &meta.arguments, name)?;
        let durable = meta.durable && meta.exclusive_owner.is_none();
        if kind != QueueType::Stream && config.partitions > 1 && (!durable || meta.auto_delete || config.expires.is_some()) {
            return Err(AmqpError::precondition(format!("invalid property 'x-partitions' for queue '{name}' in vhost '{vh}': partitioned queues must be durable, not exclusive, not auto-delete and without x-expires")));
        }
        Ok((kind, config))
    }

    /// Start a queue actor (new, or recovered from the metadata store).
    pub(crate) async fn start_queue(&self, meta: QueueMeta) -> Result<QueueRef> {
        let name = meta.name.clone();
        let (kind, config) = self.declared(&meta)?;
        let broker = self.broker();
        let durable = meta.durable && meta.exclusive_owner.is_none();
        let log_key = format!("q/{}/{}/{}", self.name, name, meta.generation);
        let partitions = if kind == QueueType::Stream { 1 } else { config.partitions.max(1) };
        let start = crate::cluster::QueueStart { meta, kind, config, log_key, durable, host: self.host(), partition: 0, delayed: None };
        let placement = broker.placement();
        let place = async |s: crate::cluster::QueueStart| match &placement {
            Some(p) if s.placeable() => p.start(s).await,
            _ => s.spawn_local(broker.logs.as_ref(), 0).await,
        };
        if partitions == 1 {
            return place(start).await;
        }
        let mut parts = Vec::with_capacity(partitions as usize);
        for i in 0..partitions {
            let mut s = start.clone();
            s.partition = i;
            s.log_key = format!("{}/p{i}", start.log_key);
            parts.push(place(s).await?);
        }
        Ok(crate::queue::partitioned::spawn(start.meta, kind, parts, start.host))
    }

    pub(crate) fn queue_config(&self, kind: QueueType, args: &FieldTable, name: &str) -> Result<QueueConfig> {
        let broker = self.broker();
        let policies = broker.policies.read();
        let ops = broker.operator_policies.read();
        let re = &broker.regex;
        let p = policy::pick(&policies, &self.name, Target::Queue(kind), name, re).map(|p| (p.name.as_str(), &p.definition));
        let o = policy::pick(&ops, &self.name, Target::Queue(kind), name, re).map(|p| (p.name.as_str(), &p.definition));
        QueueConfig::resolve(kind, args, name, &self.name, p, o)
    }

    async fn redeclare(&self, q: QueueRef, d: &DeclareQueue, conn: Option<ConnId>) -> Result<DeclareOk> {
        self.check_exclusive(&q, conn)?;
        let name = q.meta.name.clone();
        let vh = &self.name;
        if !d.passive {
            if q.meta.durable != d.durable {
                return Err(inequivalent("durable", "queue", &name, vh, d.durable, q.meta.durable));
            }
            if q.meta.auto_delete != d.auto_delete {
                return Err(inequivalent("auto_delete", "queue", &name, vh, d.auto_delete, q.meta.auto_delete));
            }
            if q.meta.exclusive() != d.exclusive_owner.is_some() {
                return Err(inequivalent("exclusive", "queue", &name, vh, d.exclusive_owner.is_some(), q.meta.exclusive()));
            }
            if let Some(t) = d.args.get_str("x-queue-type")
                && t != q.kind.name()
            {
                return Err(AmqpError::precondition(format!(
                    "inequivalent arg 'x-queue-type' for queue '{name}' in vhost '{vh}': received the value '{t}' of type 'longstr' but current is the value '{}' of type 'longstr'",
                    q.kind.name()
                )));
            }
            for a in CHECKED_QUEUE_ARGS {
                let (new, cur) = (d.args.get(a), q.meta.arguments.get(a));
                let same = match (new, cur) {
                    (None, None) => true,
                    (Some(x), Some(y)) => x.equivalent(y),
                    _ => false,
                };
                if !same {
                    return Err(AmqpError::precondition(format!(
                        "inequivalent arg '{a}' for queue '{name}' in vhost '{vh}': received {} but current is {}",
                        describe_arg(new),
                        describe_arg(cur)
                    )));
                }
            }
        }
        let _ = q.send(QueueCmd::Touch).await;
        // A round trip through the actor, so the counts include everything this connection
        // published before the declare (RabbitMQ answers declare-ok from the queue process).
        q.consumers().await;
        let s = &q.shared;
        Ok(DeclareOk {
            messages: s.ready.load(Ordering::Relaxed) as u32,
            consumers: s.consumers.load(Ordering::Relaxed) as u32,
            name,
            queue: q,
        })
    }

    pub async fn delete_queue(&self, name: &str, if_unused: bool, if_empty: bool, conn: Option<ConnId>) -> Result<u64> {
        let q = self.queue_for(name, conn)?;
        let (reply, rx) = oneshot::channel();
        q.send(QueueCmd::Delete { if_unused, if_empty, reply }).await?;
        let n = rx.await.map_err(|_| AmqpError::not_found(format!("queue '{name}' in vhost '{}'", self.name)))??;
        self.row_gone(&q).await?;
        Ok(n)
    }

    /// The topology's lock, for whoever declares or opens the queue `name`. One that was deleted here just now
    /// still has its row for a moment: it isn't to be taken for a queue that's there.
    pub(crate) async fn topo_for(&self, name: &str) -> tokio::sync::MutexGuard<'_, ()> {
        loop {
            let _ = self.deleting.subscribe().wait_for(|d| !d.contains(name)).await;
            let topo = self.topo.lock().await;
            if !self.deleting.borrow().contains(name) {
                return topo;
            }
        }
    }

    /// A queue was deleted here: wait until its row is, too.
    pub async fn row_gone(&self, q: &QueueRef) -> Result<()> {
        if !q.meta.durable || q.meta.exclusive() {
            return Ok(());
        }
        let mut gone = q.shared.row_gone.subscribe();
        match tokio::time::timeout(ROW_GONE_WITHIN, gone.wait_for(|g| g.is_some())).await {
            Ok(Ok(g)) if *g == Some(true) => Ok(()),
            Ok(_) => Err(AmqpError::internal(format!("queue '{}' in vhost '{}' is empty now, but still there: the metadata can't be written", q.meta.name, self.name))),
            Err(_) => Err(AmqpError::internal(format!("queue '{}' in vhost '{}' is empty now, and may still be there: the metadata doesn't answer", q.meta.name, self.name))),
        }
    }

    /// Cleanup after a queue is gone: metadata, bindings, auto-delete exchanges.
    async fn after_queue_removed(&self, q: &QueueRef) {
        let _g = self.topo.lock().await;
        let broker = self.broker();
        let durable = q.meta.durable && !q.meta.exclusive();
        // While the row is there so is the queue, for every other node: then it is here again, too,
        // with its bindings. Deleting the row much later could take a queue that's in use again.
        // (Its owner on another node has seen to it already.)
        let gone = !durable || *q.shared.row_gone.borrow() == Some(true) || self.try_delete_row(&q.meta).await;
        if !gone {
            broker.learn_again(kind::QUEUE, meta::key(&[&self.name, &q.meta.name]));
        }
        let dest = Dest::queue(&q.meta.name);
        let sources = self.reverse.lock().remove(&dest).unwrap_or_default();
        for s in sources {
            if let Some(src) = self.exchange(&s) {
                // (Their rows went with the queue's.)
                src.unbind_dest(&dest);
                if gone {
                    self.maybe_auto_delete_exchange(&src).await;
                }
            }
        }
        if durable && gone {
            broker.on_queue_deleted(&self.name, &q.meta.name).await;
        }
        q.shared.row_gone.send_replace(Some(gone));
    }

    /// Whether a queue's row is gone, after a few tries.
    async fn try_delete_row(&self, q: &QueueMeta) -> bool {
        let began = tokio::time::Instant::now();
        loop {
            match self.delete_row(q).await {
                Ok(()) => return true,
                Err(e) if began.elapsed() >= ROW_TRIED_FOR => {
                    warn!(vhost = %self.name, queue = %q.name, error = %format!("{e:#}"), "a queue was emptied, but can't be deleted: its metadata can't be written");
                    return false;
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            }
        }
    }

    /// Delete a queue's row, but not that of another queue declared under its name since.
    async fn delete_row(&self, q: &QueueMeta) -> anyhow::Result<()> {
        let (meta, key) = (&self.broker().meta, meta::key(&[&self.name, &q.name]));
        while let Some((row, version)) = meta.get_versioned(kind::QUEUE, &key).await? {
            if meta::generation_of(&row) != q.generation && !meta::same_queue(&meta.history(kind::QUEUE, &key).await?, &q.generation) {
                break;
            }
            if meta.delete_queue(&self.name, &q.name, version).await? {
                break;
            }
        }
        Ok(())
    }

    /// Delete the exclusive queues of a closed connection.
    pub async fn connection_closed(&self, conn: ConnId) {
        let owned: Vec<QueueRef> = self.queues.read().values().filter(|q| q.meta.exclusive_owner == Some(conn)).cloned().collect();
        for q in owned {
            let _ = self.delete_queue(&q.meta.name.clone(), false, false, Some(conn)).await;
        }
    }

    // ── bindings ──

    fn binding_key(b: &Binding, vhost: &str) -> String {
        let kind = match b.dest.kind {
            DestKind::Queue => "q",
            DestKind::Exchange => "e",
        };
        meta::key(&[vhost, &b.source, kind, &b.dest.name, &b.routing_key, &b.args.to_json().to_string()])
    }

    fn dest_durable(&self, dest: &Dest) -> bool {
        match dest.kind {
            DestKind::Queue => self.queue(&dest.name).is_some_and(|q| q.meta.durable && q.meta.exclusive_owner.is_none()),
            DestKind::Exchange => self.exchange(&dest.name).is_some_and(|e| e.durable),
        }
    }

    pub async fn bind(&self, source: &str, dest: Dest, routing_key: &str, args: FieldTable, conn: Option<ConnId>) -> Result<()> {
        if source.is_empty() || (dest.kind == DestKind::Exchange && dest.name.is_empty()) {
            return Err(AmqpError::access_refused("operation not permitted on the default exchange"));
        }
        // One that's there needs neither the lock nor the metadata.
        let bound = self.exchange(source).is_some_and(|src| src.has_binding(&dest, routing_key, &args));
        let _g = if bound { None } else { Some(self.topo.lock().await) };
        let src = self.exchange_or_404(source)?;
        match dest.kind {
            DestKind::Queue => {
                self.queue_for(&dest.name, conn)?;
            }
            DestKind::Exchange => {
                self.exchange_or_404(&dest.name)?;
            }
        }
        if src.kind == ExchangeKind::Headers {
            // RabbitMQ validates x-match.
            if let Some(m) = args.get("x-match")
                && !matches!(m.as_str(), Some("all" | "any" | "all-with-x" | "any-with-x"))
            {
                return Err(AmqpError::precondition(format!("Invalid x-match field value {}; expected all, any, all-with-x, or any-with-x", m.to_json())));
            }
        }
        if src.has_binding(&dest, routing_key, &args) {
            return Ok(());
        }
        // The metadata first: what's bound here is bound everywhere, or soon will be.
        if src.durable && self.dest_durable(&dest) {
            let b = Binding { source: source.into(), dest: dest.clone(), routing_key: routing_key.into(), args: args.clone() };
            let v = json!({
                "source": source, "vhost": self.name, "destination": dest.name,
                "destination_type": match dest.kind { DestKind::Queue => "queue", DestKind::Exchange => "exchange" },
                "routing_key": routing_key, "arguments": args.to_json(),
            });
            let version = self.broker().meta.put(kind::BINDING, &Self::binding_key(&b, &self.name), &v).await?;
            self.broker().picture.wrote(version);
        }
        self.restore_binding(Binding { source: source.into(), dest, routing_key: routing_key.into(), args });
        Ok(())
    }

    pub async fn unbind(&self, source: &str, dest: Dest, routing_key: &str, args: FieldTable, conn: Option<ConnId>) -> Result<()> {
        if source.is_empty() {
            return Err(AmqpError::access_refused("operation not permitted on the default exchange"));
        }
        let _g = self.topo.lock().await;
        let src = self.exchange_or_404(source)?;
        if dest.kind == DestKind::Queue {
            self.queue_for(&dest.name, conn)?;
        } else {
            self.exchange_or_404(&dest.name)?;
        }
        if src.has_binding(&dest, routing_key, &args) {
            let b = Binding { source: source.into(), dest: dest.clone(), routing_key: routing_key.into(), args };
            if src.durable && self.dest_durable(&b.dest) {
                self.broker().meta.delete(kind::BINDING, &Self::binding_key(&b, &self.name)).await?;
            }
            src.unbind(&b.dest, &b.routing_key, &b.args);
            self.after_unbind(&src, &b).await;
        }
        // Unbinding something that doesn't exist is fine (like RabbitMQ).
        Ok(())
    }

    async fn after_unbind(&self, src: &ExchangeRef, b: &Binding) {
        if !src.bindings().iter().any(|x| x.dest == b.dest)
            && let Some(set) = self.reverse.lock().get_mut(&b.dest)
        {
            set.remove(&src.name);
        }
        self.maybe_auto_delete_exchange(src).await;
    }

    async fn forget_binding(&self, b: &Binding) {
        if let Some(set) = self.reverse.lock().get_mut(&b.dest) {
            set.remove(&b.source);
        }
        self.delete_binding_meta(b).await;
    }

    async fn delete_binding_meta(&self, b: &Binding) {
        if let Err(e) = self.broker().meta.delete(kind::BINDING, &Self::binding_key(b, &self.name)).await {
            warn!(vhost = %self.name, exchange = %b.source, to = %b.dest.name, error = %format!("{e:#}"), "a binding's row can't be deleted; it's bound again if both are declared anew");
        }
    }

    /// Restore a binding at startup without touching the metadata store.
    pub(crate) fn restore_binding(&self, b: Binding) {
        if let Some(src) = self.exchange(&b.source)
            && src.bind(b.dest.clone(), &b.routing_key, b.args)
        {
            self.reverse.lock().entry(b.dest).or_default().insert(b.source);
        }
    }

    pub(crate) fn restore_exchange(&self, ex: Exchange) {
        self.exchanges.write().insert(ex.name.clone(), Arc::new(ex));
    }

    /// Have what `name` holds held, by the exchange of this generation. (One that has it already goes on.)
    pub(crate) fn start_delayed(&self, name: &str, durable: bool, generation: &str) {
        let mut delayed = self.delayed.lock();
        if delayed.get(name).is_none_or(|d| !meta::same_exchange(generation, &d.generation)) {
            delayed.insert(name.to_string(), Arc::new(Delayed::start(&self.me(), name, durable, generation)));
        }
    }

    /// Whether the exchange here isn't the one that the row is about: it was deleted meanwhile, and another
    /// one declared, and one of them is a delayed one.
    pub(crate) fn is_other_exchange(&self, name: &str, kind: &ExchangeKind, generation: &str) -> bool {
        let Some(ex) = self.exchange(name) else { return false };
        match (&ex.kind, kind) {
            (ExchangeKind::Delayed(_), ExchangeKind::Delayed(_)) => self.delayed.lock().get(name).is_some_and(|d| !meta::same_exchange(generation, &d.generation)),
            (ExchangeKind::Delayed(_), _) | (_, ExchangeKind::Delayed(_)) => true,
            _ => false,
        }
    }

    /// Write a new delayed exchange's row, unless it has one already. Returns the generation it has.
    async fn claim_delayed(&self, name: &str, row: &Value) -> Result<String> {
        let (meta, key) = (&self.broker().meta, meta::key(&[&self.name, name]));
        let claimed = meta.cas(kind::EXCHANGE, &key, None, row).await;
        let there = match &claimed {
            Ok(Some(_)) => None,
            // It has one. Or it's written, and the answer got lost.
            _ => meta.get(kind::EXCHANGE, &key).await?.filter(crate::delayed::is_delayed),
        };
        if there.is_none() && !matches!(claimed, Ok(Some(_))) {
            claimed?;
            meta.put(kind::EXCHANGE, &key, row).await?;
        }
        Ok(meta::generation_of(there.as_ref().unwrap_or(row)).into())
    }

    /// There's another exchange of this name now, which holds nothing.
    pub(crate) fn end_delayed(&self, name: &str) {
        if let Some(d) = self.delayed.lock().remove(name) {
            d.delete();
        }
    }

    pub(crate) fn forget_delayed(&self) {
        self.delayed.lock().drain().for_each(|(_, d)| d.delete());
    }

    pub(crate) fn restore_queue(&self, q: QueueRef) {
        self.queues.write().insert(q.meta.name.clone(), q);
    }

    /// Re-resolve queue settings after a policy change.
    pub async fn apply_policies(&self) {
        for q in self.queues() {
            if let Ok(config) = self.queue_config(q.kind, &q.meta.arguments, &q.meta.name) {
                let _ = q.send(QueueCmd::Reconfigure { config: Box::new(config) }).await;
            }
        }
    }

    // ── routing & publishing ──

    fn alternate_exchange(&self, ex: &Exchange) -> Option<String> {
        if let Some(ae) = ex.args.get_str("alternate-exchange") {
            return Some(ae.to_string());
        }
        let broker = self.broker();
        let policies = broker.policies.read();
        policy::pick(&policies, &self.name, Target::Exchange, &ex.name, &broker.regex)
            .and_then(|p| p.definition.get("alternate-exchange"))
            .and_then(|v| v.as_str())
            .map(String::from)
    }

    /// Queues a message published to `ex` reaches (exchange-to-exchange bindings, CC/BCC and
    /// alternate exchanges included), or that it has too much to go through for that.
    pub fn route(&self, ex: &ExchangeRef, msg: &Message) -> std::result::Result<Vec<String>, TooMany> {
        self.find_queues(ex, msg, &mut Work::new()).inspect_err(|_| {
            if now_and_then(&ex.stats.too_many_warned_ms) {
                warn!(vhost = %self.name, exchange = %ex.name, "a message wasn't routed: it has too many bindings to go through");
            }
        })
    }

    /// [`VHost::route`], and others get the thread after one that took long.
    async fn route_in_turn(&self, ex: &ExchangeRef, msg: &Message) -> std::result::Result<Vec<String>, TooMany> {
        let began = std::time::Instant::now();
        let found = self.route(ex, msg);
        if began.elapsed() > ROUTES_LONG {
            tokio::task::yield_now().await;
        }
        found
    }

    fn find_queues(&self, ex: &ExchangeRef, msg: &Message, work: &mut Work) -> std::result::Result<Vec<String>, TooMany> {
        let mut keys: Vec<&str> = vec![&msg.routing_key];
        for h in ["CC", "BCC"] {
            if let Some(a) = msg.props.header(h).and_then(|v| v.as_array()) {
                work.take(a.len())?;
                keys.extend(a.iter().filter_map(|v| v.as_str()));
            }
        }
        if keys.len() > 1 {
            let mut seen = HashSet::new();
            keys.retain(|k| seen.insert(*k));
        }
        let mut queues: Vec<String> = Vec::new();
        let mut seen_q: HashSet<String> = HashSet::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut current = Some(ex.clone());
        while let Some(start) = current.take() {
            let mut stack = vec![start.clone()];
            visited.insert(start.name.clone());
            let mut dests = Vec::new();
            while let Some(x) = stack.pop() {
                // (As in RabbitMQ, an exchange that doesn't go by names is asked once for the message.)
                for &k in if x.goes_by_names() { &keys[..] } else { &keys[..1] } {
                    dests.clear();
                    if x.is_default() {
                        if self.queues.read().contains_key(k) {
                            dests.push(Dest::queue(k));
                        }
                    } else {
                        x.route(msg, k, &mut dests, work)?;
                    }
                    for d in dests.drain(..) {
                        match d.kind {
                            DestKind::Queue => {
                                if seen_q.insert(d.name.clone()) {
                                    queues.push(d.name);
                                } else {
                                    work.take(1)?;
                                }
                            }
                            DestKind::Exchange => {
                                work.take(1)?;
                                if visited.insert(d.name.clone())
                                    && let Some(next) = self.exchange(&d.name)
                                {
                                    stack.push(next);
                                }
                            }
                        }
                    }
                }
            }
            if queues.is_empty() {
                work.take(1 + self.broker().policies.read().len())?;
            }
            if queues.is_empty()
                && let Some(ae) = self.alternate_exchange(&start)
                && !visited.contains(&ae)
            {
                current = self.exchange(&ae);
            }
        }
        Ok(queues)
    }

    /// Publish to an exchange. Routing failures that RabbitMQ reports as errors (missing or
    /// internal exchange) come back as `Err`; unroutable messages come back with `routed == 0`.
    pub async fn publish(&self, exchange: &str, msg: Message, mut confirm: Option<ConfirmTicket>) -> Result<PublishOutcome> {
        let msg = msg.as_sent();
        let ex = self.exchange_or_404(exchange)?;
        if ex.internal {
            return Err(AmqpError::access_refused(format!("cannot publish to internal exchange '{exchange}' in vhost '{}'", self.name)));
        }
        self.touch();
        self.throttle(1, msg.size() as u64).await;
        self.stats.published.fetch_add(1, Ordering::Relaxed);
        self.stats.published_bytes.fetch_add(msg.size() as u64, Ordering::Relaxed);
        ex.stats.publish_in.fetch_add(1, Ordering::Relaxed);

        if let ExchangeKind::Delayed(_) = ex.kind
            && crate::delayed::delay_ms(&msg).is_some()
        {
            let d = self.delayed.lock().get(exchange).cloned();
            // (Letting go of the ticket says no.)
            if let Some(d) = d {
                d.schedule(msg, confirm).await;
            }
            return Ok(PublishOutcome { routed: 1, confirm: None });
        }
        if ex.kind == ExchangeKind::Dedup && self.exchange_duplicate(&ex, &msg, &mut confirm) {
            return Ok(PublishOutcome { routed: 1, confirm });
        }
        self.publish_routed(&ex, msg, confirm).await
    }

    /// Whether this exchange has had the message before. A duplicate of one that's still being
    /// stored is answered with it; one that couldn't be stored is forgotten.
    fn exchange_duplicate(&self, ex: &Exchange, msg: &Message, confirm: &mut Option<ConfirmTicket>) -> bool {
        let Some(v) = msg.props.header("x-deduplication-header") else { return false };
        let key = v.as_str().map(String::from).unwrap_or_else(|| v.to_json().to_string());
        let now = crate::now_ms();
        let ttl = msg.props.header("x-cache-ttl").and_then(|v| v.as_i64()).or_else(|| ex.args.get_i64("x-cache-ttl")).map(|v| v as u64);
        let size = ex.args.get_i64("x-cache-size").unwrap_or(100_000).max(1) as usize;
        // Without a confirm nobody would send it again: it counts as had from the start.
        let first = Waiting::new(Mutex::new(confirm.is_some().then(Vec::new)));
        {
            let mut caches = self.dedup.lock();
            let c = caches.entry(ex.name.clone()).or_default();
            if let Some((expires, first)) = c.seen.get(&key)
                && *expires > now
            {
                if let Some(waiting) = first.lock().as_mut() {
                    waiting.extend(confirm.take());
                }
                return true;
            }
            c.add(key.clone(), ttl.map(|t| now + t).unwrap_or(u64::MAX), first.clone(), size);
        }
        if let Some(ticket) = confirm {
            let (caches, exchange) = (self.dedup.clone(), ex.name.clone());
            ticket.also(move |stored| {
                if !stored && let Some(c) = caches.lock().get_mut(&exchange) {
                    c.forget(&key, &first);
                }
                let waiting = first.lock().take();
                for t in waiting.into_iter().flatten() {
                    t.settle(stored);
                }
            });
        }
        false
    }

    /// Route and enqueue.
    async fn publish_routed(&self, ex: &ExchangeRef, msg: Message, confirm: Option<ConfirmTicket>) -> Result<PublishOutcome> {
        // (Refused, so that nobody takes it for delivered.)
        let names = self.route_in_turn(ex, &msg).await.map_err(|_| AmqpError::precondition(TOO_MANY))?;
        if names.is_empty() {
            ex.stats.unroutable.fetch_add(1, Ordering::Relaxed);
            self.stats.unroutable.fetch_add(1, Ordering::Relaxed);
            return Ok(PublishOutcome { routed: 0, confirm });
        }
        let until = self.holds_until();
        if names.len() > COPIES {
            self.hold_publisher(until, || self.pace.wait()).await;
            self.pace.count(names.len(), names.len(), msg.size(), false);
            self.spend(names.len() as u64 - 1, (names.len() - 1) as u64 * msg.size() as u64);
        }
        let msg = without_bcc(Arc::new(msg));
        let mut routed = 0;
        for name in names {
            let Some(q) = self.queue(&name) else {
                // Gone since it was routed: a share of the ticket let go says no.
                drop(confirm.as_ref().map(|c| c.share()));
                continue;
            };
            self.letters_first(&q, until).await;
            let ticket = confirm.as_ref().map(|c| c.share());
            if q.publish(msg.clone(), ticket).await.is_ok() {
                routed += 1;
            }
        }
        ex.stats.publish_out.fetch_add(routed as u64, Ordering::Relaxed);
        self.stats.routed.fetch_add(1, Ordering::Relaxed);
        Ok(PublishOutcome { routed, confirm })
    }

    /// Send a message on to `names`, but not to those in `at`, which have it already. One whose
    /// mailbox stays full counts as not having taken it.
    async fn send_on(&self, names: Vec<String>, msg: MessageRef, at: Vec<String>, until: tokio::time::Instant) -> SentOn {
        let mut s = SentOn { msg, at, asked: Vec::new(), unknown: 0, refused: 0, beyond: Beyond::default() };
        let mut to = Vec::with_capacity(names.len());
        for name in names {
            if s.at.contains(&name) {
                continue;
            }
            let Some(q) = self.queue(&name) else {
                s.unknown += 1;
                continue;
            };
            to.push((name, q));
        }
        // One that hangs doesn't keep the others from getting it.
        to.sort_by_key(|(_, q)| !q.has_room());
        for (name, q) in to {
            let (tx, stored) = oneshot::channel();
            let ticket = ConfirmTicket::new(move |ok| {
                let _ = tx.send(ok);
            });
            // One that's gone, or takes too long, lets go of its ticket, and that says no.
            let (reply, says) = oneshot::channel();
            let publish = QueueCmd::Publish { msg: s.msg.clone(), confirm: Some(ticket), reply: Some(reply), passed: None };
            // After that nobody would hear that it has arrived.
            if tokio::time::Instant::now() < until {
                let _ = tokio::time::timeout_at(until, q.send(publish)).await;
            }
            s.asked.push((name, q, stored, says));
        }
        s
    }

    /// Wait until every queue it went to has it. `keep`: one that's full has to take it too.
    /// Otherwise it's dropped there, as RabbitMQ does.
    async fn stored(&self, s: &mut SentOn, keep: bool, until: tokio::time::Instant) -> bool {
        let mut all = true;
        for (name, q, stored, says) in std::mem::take(&mut s.asked) {
            if matches!(tokio::time::timeout_at(until, stored).await, Ok(Ok(true))) {
                s.at.push(name);
                continue;
            }
            let refused = matches!(tokio::time::timeout_at(until, says).await, Ok(Ok(PublishResult::Rejected)));
            if refused && !keep && self.may_refuse(&q) {
                s.refused += 1;
            } else {
                all = false;
            }
        }
        all
    }

    /// Whether this queue can refuse a message for want of room. (An older node also says
    /// "rejected" for one it couldn't store.)
    fn may_refuse(&self, q: &QueueRef) -> bool {
        self.queue_config(q.kind, &q.meta.arguments, &q.meta.name).is_ok_and(|c| c.overflow != Overflow::DropHead)
    }

    /// Pass on dead letters that stay in `from_queue` until they've arrived.
    async fn pass_on(&self, exchange: &str, letters: Vec<Handed>, from_queue: &str) {
        let Some(ex) = self.exchange(exchange) else {
            for l in letters {
                self.leads_nowhere(exchange, from_queue, "the exchange doesn't exist", l);
            }
            return;
        };
        let mut until = tokio::time::Instant::now() + ARRIVES_WITHIN;
        let mut sent = Vec::with_capacity(letters.len());
        // While one of them waits for the vhost's pace.
        let mut _waits = None;
        for l in letters {
            // The rest came nowhere this time: they're tried again.
            if tokio::time::Instant::now() >= until {
                break;
            }
            let Ok(found) = self.route_in_turn(&ex, &l.msg).await else {
                self.leads_nowhere(exchange, from_queue, TOO_MANY, l);
                continue;
            };
            let matched = !found.is_empty();
            // `from_queue` is in the history already, so cycles back to it are caught here too.
            let names: Vec<String> = found.into_iter().filter(|q| !deadletter::is_cycle(&l.msg, q)).collect();
            if names.is_empty() {
                let why = if matched { "it would only go round in a circle" } else { "no queue is bound for it" };
                self.leads_nowhere(exchange, from_queue, why, l);
                continue;
            }
            let mut waited = false;
            let beyond = loop {
                let hold = match self.held_back(&l, &names) {
                    Ok(beyond) => break beyond,
                    Err(hold) => hold,
                };
                waited = true;
                _waits = Some(self.pace.waits(hold.why));
                // Those before it have left meanwhile.
                self.have_arrived(exchange, from_queue, std::mem::take(&mut sent), until).await;
                if !self.wait_out(hold, &l).await {
                    return;
                }
                until = tokio::time::Instant::now() + ARRIVES_WITHIN;
            };
            if !waited {
                _waits = None;
            }
            let mut s = self.send_on(names, l.msg.clone(), l.at.clone(), until).await;
            s.beyond = beyond;
            sent.push((l, s));
        }
        _waits = None;
        self.have_arrived(exchange, from_queue, sent, until).await;
    }

    /// Tell how far each of these came.
    async fn have_arrived(&self, exchange: &str, from_queue: &str, sent: Vec<(Handed, SentOn)>, until: tokio::time::Instant) {
        for (l, mut s) in sent {
            let stored = self.stored(&mut s, l.keep, until).await;
            // A queue that's bound but isn't here: on another node it may only just have been made.
            let gone = s.unknown > 0 && !l.keep && l.tries >= UNKNOWN_TRIES;
            let done = stored && (s.unknown == 0 || gone);
            if !done && l.keep {
                self.dead_letter_kept(exchange, from_queue, "a queue it goes to didn't take it");
            }
            if done && s.at.is_empty() {
                self.dead_letter_dropped(exchange, from_queue, if s.refused > 0 { "its queue is full" } else { "its queue is gone" });
            }
            let Beyond { goes, more } = s.beyond;
            if goes == Goes::Counted {
                self.pace.answered(more, l.msg.size());
            }
            let new = s.at.iter().filter(|n| !l.at.contains(n) && self.keeps(n)).count() as u64;
            let made = match goes {
                Goes::EvenSo => new.min(1),
                Goes::Counted => new,
                Goes::Freely if deadletter::steps(&l.msg) > 1 => new,
                Goes::Freely => 0,
            };
            let left = goes != Goes::Freely || self.is_gone(&l.msg, &s.at);
            l.tell.arrived(Arrived { at: s.at, done, made, made_bytes: made * l.msg.size() as u64, gone: left });
        }
    }

    fn leads_nowhere(&self, exchange: &str, from_queue: &str, why: &str, l: Handed) {
        if l.keep {
            self.dead_letter_kept(exchange, from_queue, why);
        } else if l.at.is_empty() {
            self.dead_letter_dropped(exchange, from_queue, why);
        }
        let gone = self.is_gone(&l.msg, &l.at);
        l.tell.arrived(Arrived { at: l.at, done: !l.keep, gone, ..Arrived::default() });
    }

    /// Send on what a delayed exchange held, in this order. The waiting is for the caller: it
    /// goes on while the queues store it.
    pub(crate) async fn send_due(self: &Arc<Self>, ex: &ExchangeRef, due: Vec<Handed>) {
        let until = tokio::time::Instant::now() + ARRIVES_WITHIN;
        let mut sent = Vec::with_capacity(due.len());
        for l in due {
            if tokio::time::Instant::now() >= until {
                break;
            }
            // (There's nobody to tell any more: one with too much to go through leads nowhere.)
            let names = self.route_in_turn(ex, &l.msg).await.unwrap_or_default();
            if names.is_empty() {
                ex.stats.unroutable.fetch_add(1, Ordering::Relaxed);
                self.stats.unroutable.fetch_add(1, Ordering::Relaxed);
            }
            // They don't wait here: the exchange does, before it sends the next.
            let copies = names.iter().filter(|n| !l.at.contains(n)).count();
            self.pace.count(copies, copies, l.msg.size(), false);
            self.spend(copies as u64, (copies * l.msg.size()) as u64);
            let s = self.send_on(names, without_bcc(l.msg.clone()), l.at.clone(), until).await;
            sent.push((l, s));
        }
        let (vh, ex) = (self.clone(), ex.clone());
        tokio::spawn(async move {
            for (l, mut s) in sent {
                let before = s.at.len();
                let stored = vh.stored(&mut s, false, until).await;
                let new = s.at.len() - before;
                ex.stats.publish_out.fetch_add(new as u64, Ordering::Relaxed);
                if new > 0 && l.tries == 1 {
                    vh.stats.routed.fetch_add(1, Ordering::Relaxed);
                }
                l.tell.arrived(Arrived { done: stored && (s.unknown == 0 || l.tries >= UNKNOWN_TRIES), at: s.at, ..Arrived::default() });
            }
        });
    }

    fn dead_letter_kept(&self, exchange: &str, from_queue: &str, why: &str) {
        if now_and_then(&self.stats.dead_letters_kept_warned_ms) {
            warn!(vhost = %self.name, queue = %from_queue, %exchange, why, "a dead letter can't leave its queue; it's tried again");
        }
    }

    fn dead_letter_dropped(&self, exchange: &str, from_queue: &str, why: &str) {
        let dropped = self.stats.dead_letters_dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(b) = self.broker.upgrade() {
            b.dead_letters_dropped.fetch_add(1, Ordering::Relaxed);
        }
        if now_and_then(&self.stats.dead_letters_warned_ms) {
            warn!(vhost = %self.name, queue = %from_queue, %exchange, why, dropped, "dead letter dropped");
        }
    }

    /// Publish straight to a queue by name (HTTP API, shovels, replay) via the default exchange.
    pub async fn publish_to_queue(&self, queue: &str, msg: MessageRef, confirm: Option<ConfirmTicket>) -> Result<()> {
        let q = self.queue(queue).ok_or_else(|| AmqpError::not_found(format!("queue '{queue}' in vhost '{}'", self.name)))?;
        self.throttle(1, msg.size() as u64).await;
        self.letters_first(&q, self.holds_until()).await;
        q.publish(msg, confirm).await
    }

    pub async fn stop(&self) {
        // Queues stop one after another: none may pass a message to one that has already.
        self.close_gate().await;
        for q in self.queues() {
            q.stop().await;
        }
        let delayed: Vec<_> = self.delayed.lock().drain().map(|(_, d)| d).collect();
        let mut stopping: tokio::task::JoinSet<()> = delayed.into_iter().map(|d| async move { d.stop().await }).collect();
        while stopping.join_next().await.is_some() {}
    }

    /// No message moves on by itself any more, and those on their way have had time to arrive.
    pub(crate) async fn close_gate(&self) {
        self.gate.close(LAST_MESSAGES).await;
    }

    /// Delete everything (the vhost is being deleted).
    /// Delete all queues, and what delayed exchanges hold that were declared before `version`.
    pub(crate) async fn destroy(&self, version: i64) {
        for q in self.queues() {
            let _ = self.delete_queue(&q.meta.name.clone(), false, false, None).await;
        }
        // Their rows first: they look whether they're really deleted.
        let delayed: Vec<String> = self.delayed.lock().keys().cloned().collect();
        for name in delayed {
            let (meta, key) = (&self.broker().meta, meta::key(&[&self.name, &name]));
            if let Ok(Some((_, at))) = meta.get_versioned(kind::EXCHANGE, &key).await
                && at < version
            {
                let _ = meta.delete_at(kind::EXCHANGE, &key, at).await;
            }
        }
        self.forget_delayed();
    }

    /// Nothing is waiting on a timer (delayed messages, TTLs, expiring queues), so the vhost can
    /// be unloaded without changing behaviour.
    pub fn can_sleep(&self) -> bool {
        self.delayed.lock().values().all(|d| d.is_idle())
            && self.queues.read().values().all(|q| {
                let s = &q.shared;
                let has_msgs = s.messages() > 0;
                let timed = q.meta.arguments.get("x-message-ttl").is_some() || q.meta.arguments.get("x-expires").is_some();
                // A dead letter that hasn't arrived is tried again. One that has been tried in vain for
                // a while waits in the log until the vhost is used again.
                // And so do those that wait for somebody to take messages out.
                let moving = s.leaving.load(Ordering::Relaxed) > s.stuck.load(Ordering::Relaxed) && s.waits.load(Ordering::Relaxed) & pace::ROOM == 0;
                s.consumers.load(Ordering::Relaxed) == 0 && !moving && !(timed && (has_msgs || q.meta.arguments.get("x-expires").is_some()))
                    && q.meta.exclusive_owner.is_none()
            })
    }

    pub fn messages(&self) -> (u64, u64) {
        self.queues.read().values().fold((0, 0), |(r, u), q| (r + q.shared.ready.load(Ordering::Relaxed), u + q.shared.unacked.load(Ordering::Relaxed)))
    }

    pub fn bytes_stored(&self) -> u64 {
        self.queues.read().values().map(|q| q.shared.log_bytes.load(Ordering::Relaxed)).sum::<u64>()
            + self.delayed.lock().values().map(|d| d.bytes()).sum::<u64>()
    }

    pub fn info_json(&self) -> Value {
        serde_json::to_value(&*self.info.read()).unwrap_or(Value::Null)
    }
}

// ── cluster: apply changes made on other nodes (in memory only) ──

impl VHost {
    /// Drop an exchange another node deleted.
    pub(crate) fn forget_exchange(&self, name: &str) {
        let Some(ex) = self.exchanges.write().remove(name) else { return };
        let dest = Dest::exchange(name);
        let sources = self.reverse.lock().remove(&dest).unwrap_or_default();
        for s in sources {
            if let Some(src) = self.exchange(&s) {
                src.unbind_dest(&dest);
            }
        }
        for b in ex.bindings() {
            if let Some(set) = self.reverse.lock().get_mut(&b.dest) {
                set.remove(name);
            }
        }
        self.end_delayed(name);
        self.dedup.lock().remove(name);
    }

    /// Drop a queue another node deleted; returns the local handle (a cluster router).
    pub(crate) fn forget_queue(&self, name: &str) -> Option<QueueRef> {
        let q = self.queues.write().remove(name)?;
        q.shared.row_gone.send_replace(Some(true));
        let dest = Dest::queue(name);
        let sources = self.reverse.lock().remove(&dest).unwrap_or_default();
        for s in sources {
            if let Some(src) = self.exchange(&s) {
                src.unbind_dest(&dest);
            }
        }
        Some(q)
    }

    /// Remove a binding another node deleted.
    pub(crate) fn forget_binding_local(&self, b: &Binding) {
        if let Some(src) = self.exchange(&b.source)
            && src.unbind(&b.dest, &b.routing_key, &b.args)
            && !src.bindings().iter().any(|x| x.dest == b.dest)
            && let Some(set) = self.reverse.lock().get_mut(&b.dest)
        {
            set.remove(&src.name);
        }
    }
}

impl VHost {
    /// Where a queue's actor runs: here (the actor itself) or on another cluster node.
    pub fn locate_queue(&self, name: &str) -> Option<crate::cluster::Located> {
        let q = self.queue(name)?;
        let placed = self.broker().placement().and_then(|p| p.locate(&self.name, name));
        Some(placed.unwrap_or(crate::cluster::Located::Local(q)))
    }
}
