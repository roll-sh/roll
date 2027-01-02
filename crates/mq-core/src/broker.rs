//! The broker: vhosts, users, permissions, policies, parameters and the connection registry,
//! persisted to the metadata store and recovered on start.

use crate::auth::{Access, DEFAULT_EXCHANGE, Permission, RegexCache, TopicPermission, User, expand_vars};
use crate::error::{ACCESS_REFUSED, AmqpError, INTERNAL_ERROR, NOT_ALLOWED, NOT_FOUND, RESOURCE_LOCKED, Result};
use crate::exchange::{Binding, Dest, DestKind, Exchange, ExchangeKind};
use crate::inflow::{Bounds, Inflow};
use crate::log::LogStore;
use crate::meta::{self, Change, MetaStore, Of, Wrote, kind};
use crate::picture::Picture;
use crate::policy::{self, Policy};
use crate::queue::{ChannelId, ConnId, unopened};
use crate::value::FieldTable;
use crate::vhost::{self, VHost, VHostInfo};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::{Notify, broadcast};
use tracing::{error, info, warn};

/// The RabbitMQ version we present (clients and tools gate features on it).
pub const RABBITMQ_VERSION: &str = "4.1.0";
pub const PRODUCT: &str = "RabbitMQ";

#[derive(Clone, Debug)]
pub struct BrokerConfig {
    pub node_name: String,
    pub cluster_name: String,
    pub default_user: String,
    pub default_pass: String,
    pub default_vhost: String,
    pub default_queue_type: String,
    pub frame_max: u32,
    pub channel_max: u16,
    pub heartbeat: u16,
    /// Largest message body accepted (RabbitMQ 4 defaults to 16 MiB).
    pub max_message_size: u64,
    /// The memory of this node, in bytes: what connections send and no queue has yet takes a part of it ([`crate::inflow`]).
    pub memory: u64,
    /// Users that may only connect from loopback (RabbitMQ restricts `guest`).
    pub loopback_users: Vec<String>,
    /// Availability zone of this node (AZ-aware placement and routing).
    pub az: Option<String>,
    /// Unload vhosts idle for this long (0 = never). Scale-to-zero.
    pub vhost_idle_suspend_ms: u64,
    /// Publish budget of each vhost without its own `max-publish-rate` limit, in messages per
    /// second (0 = unlimited). Keeps one tenant from taking a shared broker from the others.
    pub vhost_publish_rate: u64,
    /// The same in message bytes per second (`max-publish-bytes-rate`).
    pub vhost_publish_bytes_rate: u64,
    /// What each vhost's messages may do by themselves.
    pub vhost_own: crate::pace::Limits,
}

impl Default for BrokerConfig {
    fn default() -> Self {
        let host = std::env::var("HOSTNAME").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "localhost".into());
        BrokerConfig {
            node_name: format!("rabbit@{host}"),
            cluster_name: "roll".into(),
            default_user: "guest".into(),
            default_pass: "guest".into(),
            default_vhost: "/".into(),
            default_queue_type: "classic".into(),
            frame_max: 131_072,
            channel_max: 2047,
            heartbeat: 60,
            max_message_size: 16 << 20,
            memory: 4 << 30,
            loopback_users: vec![],
            az: None,
            vhost_idle_suspend_ms: 0,
            vhost_publish_rate: 0,
            vhost_publish_bytes_rate: 0,
            vhost_own: crate::pace::Limits::default(),
        }
    }
}

/// Queues of a waking vhost that open their logs at once.
const RECOVER_PARALLEL: usize = 32;
/// A vhost's row that is marked as unfinished, being made or deleted, and hasn't changed for this long: whoever was at it is gone.
const FINISHED_WITHIN: std::time::Duration = std::time::Duration::from_secs(300);
/// How often whoever deletes a vhost says that it's still at it.
const STILL_AT_IT: std::time::Duration = std::time::Duration::from_secs(60);
/// How long whoever asks for a vhost waits until it's made, or until this node has caught up with it: it may have to go through the end
/// of the last one of that name first.
const IN_LINE_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);
/// The keys of [`kind::VHOST_IDS`]: `{ "at": ms }` each.
const GIVEN: &str = "given";
const OPENED: &str = "opened";

/// After that long in vain the other changes are left for the next time.
const IN_VAIN: std::time::Duration = std::time::Duration::from_secs(10);
/// After so many tries nobody waits any more for a row that can't be applied.
const UNFIT_AFTER: u32 = 3;
/// Whoever wakes a vhost waits that long for the changes that came in meanwhile.
const APPLIED_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// A vhost that is waking up, for as long as this is held.
struct Waking<'a>(&'a Broker, &'a str);

impl<'a> Waking<'a> {
    fn new(b: &'a Broker, name: &'a str) -> Self {
        b.waking.lock().insert(name.into(), Vec::new());
        Waking(b, name)
    }

    /// It's awake. From now on changes are applied to it, after those that came in meanwhile:
    /// they're kept as missed until then. Returns whether there are any.
    fn awake(self, vh: Arc<VHost>) -> bool {
        let mut waking = self.0.waking.lock();
        let changes = waking.remove(self.1).unwrap_or_default();
        for (kind, key) in &changes {
            self.0.picture.miss(kind, key, false);
        }
        self.0.vhosts.write().insert(self.1.into(), vh);
        !changes.is_empty()
    }
}

impl Drop for Waking<'_> {
    fn drop(&mut self) {
        self.0.waking.lock().remove(self.1);
    }
}

/// Applies the changes of one vhost, or those that belong to none. There's one for each that has some, and each asks the
/// metadata one thing at a time, which answers in turn: so none can keep the others waiting, however long its own take.
struct Work {
    b: Arc<Broker>,
    of: Option<String>,
    /// What it's at. (Left there if that panics.)
    at: Option<(String, String)>,
    ended: bool,
}

impl Work {
    async fn run(mut self) {
        // With the store gone each try may take as long as it lets one wait.
        let mut in_vain = std::time::Duration::ZERO;
        while in_vain < IN_VAIN {
            let Some(due) = self.b.picture.due(&self.of) else {
                self.ended = true;
                break;
            };
            let mut bindings = Bindings(HashMap::new(), true);
            for (change, last) in due {
                let began = tokio::time::Instant::now();
                self.at = Some(change.clone());
                let applied = self.apply(&change, last, &mut bindings).await;
                self.at = None;
                if !applied {
                    in_vain += began.elapsed();
                }
                if self.b.picture.is_closed() {
                    return;
                }
                // The others are left for the next time.
                if in_vain >= IN_VAIN {
                    break;
                }
            }
            self.b.picture.passed();
        }
    }

    async fn apply(&self, change: &(String, String), last: u64, bindings: &mut Bindings) -> bool {
        let ((kind, key), picture) = (change, &self.b.picture);
        if let Err(e) = self.b.apply(kind, key, bindings).await {
            let tries = picture.miss(kind, key, true);
            if tries == 1 {
                warn!(%kind, %key, error = %e, "a metadata change can't be applied yet; trying again");
            }
            // The row was read, and this version can't do anything with it.
            if tries >= UNFIT_AFTER && e.is::<AmqpError>() && picture.is_unfit(kind, key) {
                error!(%kind, %key, error = %e, "a metadata row can't be applied; messages go on without it");
            }
            return false;
        }
        picture.applied(change, last);
        if kind == kind::QUEUE
            && let Some(p) = self.b.placement()
        {
            p.row_changed(key).await;
        }
        true
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Some((kind, key)) = self.at.take() {
            error!(%kind, %key, "applying a metadata change ended before its time; it's tried again after the others");
            self.b.picture.miss(&kind, &key, true);
        }
        // (If it ended by itself that's been said, and somebody else may be at work already.)
        if !self.ended {
            self.b.picture.done_with(&self.of);
        }
    }
}

/// Broker-wide events for the control plane (shovels, federation, cluster sync, dashboards).
#[derive(Clone, Debug)]
pub enum Event {
    PoliciesChanged { vhost: String },
    ParameterChanged { component: String, vhost: String, name: String },
    QueueDeleted { vhost: String, name: String },
    VHostDeleted { vhost: String },
    VHostCreated { vhost: String },
    /// Another node changed a key of a kind the broker doesn't own (webhooks); its owner
    /// reconciles against the store.
    MetaChanged { kind: String, key: String },
}

/// A live client connection, for the management API and limits.
pub struct ConnectionInfo {
    pub id: ConnId,
    pub name: String,
    pub protocol: String,
    pub vhost: String,
    pub user: String,
    pub peer: SocketAddr,
    pub local: SocketAddr,
    pub client_properties: Value,
    pub connected_at_ms: u64,
    pub tls: bool,
    pub auth_mechanism: String,
    pub frame_max: AtomicU32,
    pub channel_max: AtomicU32,
    pub heartbeat: AtomicU32,
    pub recv_oct: AtomicU64,
    pub send_oct: AtomicU64,
    pub recv_cnt: AtomicU64,
    pub send_cnt: AtomicU64,
    pub channels: AtomicU64,
    pub blocked: AtomicBool,
    /// Set to ask the connection to close itself (management API, draining).
    pub close_reason: Mutex<Option<String>>,
    pub close: Notify,
}

/// See [`Broker::at_work`].
pub struct AtWork(Arc<AtomicUsize>);

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How far apart a node that drains asks its clients to close, where the time allows it.
const ASKS_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// How long it waits for them to be gone after the last was asked. (An AMQP client has 3 s to answer.)
const GONE_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

impl ConnectionInfo {
    pub fn request_close(&self, reason: impl Into<String>) {
        *self.close_reason.lock() = Some(reason.into());
        self.close.notify_waiters();
        self.close.notify_one();
    }

    pub fn to_json(&self, node: &str) -> Value {
        let props = &self.client_properties;
        json!({
            "name": self.name,
            "node": node,
            "type": "network",
            "protocol": self.protocol,
            "vhost": self.vhost,
            "user": self.user,
            "user_who_performed_action": self.user,
            "host": self.local.ip().to_string(),
            "port": self.local.port(),
            "peer_host": self.peer.ip().to_string(),
            "peer_port": self.peer.port(),
            "ssl": self.tls,
            "auth_mechanism": self.auth_mechanism,
            "state": if self.blocked.load(Ordering::Relaxed) { "blocked" } else { "running" },
            "channels": self.channels.load(Ordering::Relaxed),
            "channel_max": self.channel_max.load(Ordering::Relaxed),
            "frame_max": self.frame_max.load(Ordering::Relaxed),
            "timeout": self.heartbeat.load(Ordering::Relaxed),
            "recv_oct": self.recv_oct.load(Ordering::Relaxed),
            "send_oct": self.send_oct.load(Ordering::Relaxed),
            "recv_cnt": self.recv_cnt.load(Ordering::Relaxed),
            "send_cnt": self.send_cnt.load(Ordering::Relaxed),
            "connected_at": self.connected_at_ms,
            "client_properties": props,
            "id": self.id,
        })
    }
}

/// A live channel (AMQP channel, MQTT/STOMP session, …).
pub struct ChannelInfo {
    pub id: ChannelId,
    pub conn: ConnId,
    pub number: u16,
    pub conn_name: String,
    pub vhost: String,
    pub user: String,
    pub prefetch_count: AtomicU32,
    pub global_prefetch_count: AtomicU32,
    pub unacked: AtomicU64,
    pub consumers: AtomicU64,
    pub confirm: AtomicBool,
    pub transactional: AtomicBool,
    pub published: AtomicU64,
    pub delivered: AtomicU64,
    pub acked: AtomicU64,
    pub confirmed: AtomicU64,
    pub returned: AtomicU64,
    pub redelivered: AtomicU64,
}

impl ChannelInfo {
    pub fn to_json(&self, node: &str) -> Value {
        json!({
            "name": format!("{} ({})", self.conn_name, self.number),
            "node": node,
            "number": self.number,
            "vhost": self.vhost,
            "user": self.user,
            "connection_details": {"name": self.conn_name},
            "prefetch_count": self.prefetch_count.load(Ordering::Relaxed),
            "global_prefetch_count": self.global_prefetch_count.load(Ordering::Relaxed),
            "messages_unacknowledged": self.unacked.load(Ordering::Relaxed),
            "messages_unconfirmed": 0,
            "messages_uncommitted": 0,
            "acks_uncommitted": 0,
            "consumer_count": self.consumers.load(Ordering::Relaxed),
            "confirm": self.confirm.load(Ordering::Relaxed),
            "transactional": self.transactional.load(Ordering::Relaxed),
            "state": "running",
            "message_stats": {
                "publish": self.published.load(Ordering::Relaxed),
                "deliver_get": self.delivered.load(Ordering::Relaxed),
                "ack": self.acked.load(Ordering::Relaxed),
                "confirm": self.confirmed.load(Ordering::Relaxed),
                "return_unroutable": self.returned.load(Ordering::Relaxed),
                "redeliver": self.redelivered.load(Ordering::Relaxed),
            },
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Listener {
    pub protocol: String,
    pub port: u16,
    pub ip_address: String,
}

pub struct Broker {
    me: Weak<Broker>,
    pub config: BrokerConfig,
    pub meta: Arc<dyn MetaStore>,
    pub logs: Arc<dyn LogStore>,
    vhosts: RwLock<HashMap<String, Arc<VHost>>>,
    /// Known vhosts that are currently unloaded (scaled to zero); loaded on first use.
    asleep: RwLock<HashMap<String, VHostInfo>>,
    /// Since when, in ms, others than the operator make vhosts. 0: they don't yet.
    opened: AtomicU64,
    /// Vhosts that are waking up, with the changes that came in meanwhile (kind, key).
    waking: Mutex<HashMap<String, Vec<(String, String)>>>,
    /// What this node knows of the changes other nodes make.
    pub picture: Arc<Picture>,
    /// One lock per vhost name: waking (or suspending) one vhost never waits for another's.
    wake_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    users: RwLock<HashMap<String, User>>,
    permissions: RwLock<HashMap<(String, String), Permission>>,
    topic_permissions: RwLock<HashMap<(String, String), Vec<TopicPermission>>>,
    pub policies: RwLock<Vec<Policy>>,
    pub operator_policies: RwLock<Vec<Policy>>,
    parameters: RwLock<BTreeMap<(String, String, String), Value>>,
    global_parameters: RwLock<BTreeMap<String, Value>>,
    pub regex: RegexCache,
    connections: RwLock<HashMap<ConnId, Arc<ConnectionInfo>>>,
    channels: RwLock<HashMap<ChannelId, Arc<ChannelInfo>>>,
    next_id: AtomicU64,
    pub started_ms: u64,
    pub listeners: RwLock<Vec<Listener>>,
    pub events: broadcast::Sender<Event>,
    /// Memory/disk alarm: publishers are blocked while set (either of the two below, or set
    /// directly).
    pub alarm: AtomicBool,
    /// What the connections have sent and no queue has yet.
    pub inflow: Arc<Inflow>,
    pub alarm_cleared: Notify,
    pub mem_alarm: AtomicBool,
    pub disk_alarm: AtomicBool,
    /// Dead letters no queue took, in every vhost since the broker started.
    pub dead_letters_dropped: AtomicU64,
    /// Draining for shutdown or a rolling upgrade: refuse new connections.
    pub draining: AtomicBool,
    /// Signalled when draining starts.
    pub drain_started: Notify,
    /// See [`Broker::at_work`].
    at_work: Arc<AtomicUsize>,
    /// What delayed exchanges hold is run one at a time per log.
    delayed_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Where queues run in a cluster (`None`: all local).
    placement: RwLock<Option<Arc<dyn crate::cluster::Placement>>>,
    /// Background loops park on this while the broker is quiet (see [`Broker::is_quiet`]).
    activity: Arc<Notify>,
    /// Live [`AwakeGuard`]s.
    awake: AtomicU64,
    /// Unix ms of the last request that holds no connection (HTTP APIs).
    last_request_ms: AtomicU64,
}

/// Requests (the HTTP APIs) keep the broker out of quiet mode for this long.
pub const QUIET_AFTER_MS: u64 = 10_000;

/// Keeps the broker out of quiet mode while held: for work that moves messages without a
/// client connection, such as shovels, federation links and webhooks.
pub struct AwakeGuard {
    broker: Weak<Broker>,
}

impl Drop for AwakeGuard {
    fn drop(&mut self) {
        if let Some(b) = self.broker.upgrade() {
            b.awake.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        // Parked loops see the broker gone and exit.
        self.activity.notify_waiters();
    }
}

impl std::fmt::Debug for Broker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Broker").field("node", &self.config.node_name).finish()
    }
}

fn perm_key(vhost: &str, user: &str) -> String {
    meta::key(&[vhost, user])
}

impl Broker {
    /// Open the broker: load definitions from the metadata store and recover every queue.
    pub async fn start(config: BrokerConfig, meta: Arc<dyn MetaStore>, logs: Arc<dyn LogStore>) -> anyhow::Result<Arc<Self>> {
        Self::start_with_placement(config, meta, logs, None).await
    }

    /// Start as a cluster member: queues (including recovered ones) go through `placement`.
    pub async fn start_with_placement(
        config: BrokerConfig,
        meta: Arc<dyn MetaStore>,
        logs: Arc<dyn LogStore>,
        placement: Option<Arc<dyn crate::cluster::Placement>>,
    ) -> anyhow::Result<Arc<Self>> {
        let inflow = Inflow::new(Bounds::new(config.memory, config.max_message_size));
        let broker = Arc::new_cyclic(|me| Broker {
            me: me.clone(),
            config,
            meta,
            logs,
            vhosts: RwLock::default(),
            asleep: RwLock::default(),
            opened: AtomicU64::default(),
            waking: Mutex::default(),
            picture: Arc::default(),
            delayed_turns: Mutex::default(),
            wake_locks: Mutex::default(),
            users: RwLock::default(),
            permissions: RwLock::default(),
            topic_permissions: RwLock::default(),
            policies: RwLock::default(),
            operator_policies: RwLock::default(),
            parameters: RwLock::default(),
            global_parameters: RwLock::default(),
            regex: RegexCache::default(),
            connections: RwLock::default(),
            channels: RwLock::default(),
            next_id: AtomicU64::new(1),
            started_ms: crate::now_ms(),
            listeners: RwLock::default(),
            events: broadcast::channel(1024).0,
            alarm: AtomicBool::new(false),
            inflow,
            alarm_cleared: Notify::new(),
            mem_alarm: AtomicBool::new(false),
            disk_alarm: AtomicBool::new(false),
            dead_letters_dropped: AtomicU64::new(0),
            draining: AtomicBool::new(false),
            drain_started: Notify::new(),
            at_work: Arc::default(),
            placement: RwLock::new(placement),
            activity: Arc::new(Notify::new()),
            awake: AtomicU64::new(0),
            last_request_ms: AtomicU64::new(0),
        });
        broker.load().await?;
        Ok(broker)
    }

    /// Quiet: no client connections, no request in the last [`QUIET_AFTER_MS`] and no
    /// [`AwakeGuard`]. Nothing can publish or consume then, so background loops (samplers,
    /// metering, alarms) stop until [`Broker::wait_while_quiet`] returns: an idle broker uses no
    /// CPU at all.
    pub fn is_quiet(&self) -> bool {
        self.awake.load(Ordering::Acquire) == 0
            && self.connections.read().is_empty()
            && crate::now_ms().saturating_sub(self.last_request_ms.load(Ordering::Relaxed)) >= QUIET_AFTER_MS
    }

    /// Note a request that holds no connection (HTTP API, dashboard, management API).
    pub fn note_request(&self) {
        let now = crate::now_ms();
        if now.saturating_sub(self.last_request_ms.swap(now, Ordering::Relaxed)) >= QUIET_AFTER_MS {
            self.activity.notify_waiters();
        }
    }

    /// Hold the broker out of quiet mode until the guard drops.
    pub fn awake_guard(self: &Arc<Self>) -> AwakeGuard {
        if self.awake.fetch_add(1, Ordering::AcqRel) == 0 {
            self.activity.notify_waiters();
        }
        AwakeGuard { broker: Arc::downgrade(self) }
    }

    /// Return once the broker is not quiet (at once if it isn't). False when the broker is
    /// gone. Holds no reference to the broker while waiting.
    pub async fn wait_while_quiet(broker: &Weak<Broker>) -> bool {
        loop {
            let Some(b) = broker.upgrade() else { return false };
            let activity = b.activity.clone();
            let woken = activity.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if !b.is_quiet() {
                return true;
            }
            drop(b);
            woken.await;
        }
    }

    /// Raise or clear the memory or disk alarm. Publishers block while either is raised.
    pub fn set_alarm(&self, disk: bool, on: bool) {
        let flag = if disk { &self.disk_alarm } else { &self.mem_alarm };
        if flag.swap(on, Ordering::AcqRel) == on {
            return;
        }
        let any = self.mem_alarm.load(Ordering::Acquire) || self.disk_alarm.load(Ordering::Acquire);
        self.alarm.store(any, Ordering::Release);
        self.inflow.alarm(any, self.mem_alarm.load(Ordering::Acquire));
        if !any {
            self.alarm_cleared.notify_waiters();
        }
    }

    async fn load(self: &Arc<Self>) -> anyhow::Result<()> {
        let m = &self.meta;
        for (_, v) in m.list(kind::USER).await? {
            let u: User = serde_json::from_value(v)?;
            self.users.write().insert(u.name.clone(), u);
        }
        for (k, v) in m.list(kind::PERMISSION).await? {
            let parts = meta::split_key(&k);
            if parts.len() == 2 {
                self.permissions.write().insert((parts[0].to_string(), parts[1].to_string()), serde_json::from_value(v)?);
            }
        }
        for (k, v) in m.list(kind::TOPIC_PERMISSION).await? {
            let parts = meta::split_key(&k);
            if parts.len() == 2 {
                self.topic_permissions.write().insert((parts[0].to_string(), parts[1].to_string()), serde_json::from_value(v)?);
            }
        }
        for (_, v) in m.list(kind::POLICY).await? {
            self.policies.write().push(serde_json::from_value(v)?);
        }
        for (_, v) in m.list(kind::OPERATOR_POLICY).await? {
            self.operator_policies.write().push(serde_json::from_value(v)?);
        }
        for (k, v) in m.list(kind::PARAMETER).await? {
            let p = meta::split_key(&k);
            if p.len() == 3 {
                self.parameters.write().insert((p[0].to_string(), p[1].to_string(), p[2].to_string()), v);
            }
        }
        for (k, v) in m.list(kind::GLOBAL_PARAMETER).await? {
            self.global_parameters.write().insert(k, v);
        }
        if let Err(e) = self.give_ids().await {
            warn!(error = %format!("{e:#}"), "not every vhost has been given an id yet: it's tried again");
        }
        let vhosts = m.list(kind::VHOST).await?;
        // (After that: it's older than any vhost it's about.)
        self.learn_opened().await?;
        if vhosts.is_empty() && self.users.read().is_empty() {
            info!(user = %self.config.default_user, vhost = %self.config.default_vhost, "first start: creating default vhost and user");
            let vh = self.config.default_vhost.clone();
            let (made, _) = self.make_vhost(VHostInfo { name: vh.clone(), description: "Default virtual host".into(), ..Default::default() }, Some(vhost::OPERATOR)).await?;
            let (u, p) = (self.config.default_user.clone(), self.config.default_pass.clone());
            self.put_user(User::new(&u, &p, vec!["administrator".into()])).await?;
            self.set_permission(&made.of(), &u, Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() }).await?;
        } else {
            for (_, v) in vhosts {
                let info: VHostInfo = serde_json::from_value(v)?;
                if info.id.is_none() {
                    self.learn_again(kind::VHOST, info.name.clone());
                }
                if let Some(since) = info.deleting {
                    self.finish_deleting(&info.name, since);
                    if info.is_being_made() {
                        continue;
                    }
                }
                if self.config.vhost_idle_suspend_ms > 0 {
                    // Scale-to-zero: vhosts load on first use.
                    self.asleep.write().insert(info.name.clone(), info);
                } else {
                    let name = info.name.clone();
                    let vh = VHost::new(Arc::downgrade(self), info);
                    self.recover_vhost(&vh).await?;
                    self.vhosts.write().insert(name, vh);
                }
            }
        }
        Ok(())
    }

    /// Recreate a vhost's exchanges, queues (replaying their logs) and bindings. Until all of
    /// them are there no message moves from one to another by itself.
    async fn recover_vhost(&self, vh: &Arc<VHost>) -> anyhow::Result<()> {
        vh.gate.shut();
        let m = &self.meta;
        let mut delayed = Vec::new();
        for (_, v) in m.list_vhost(kind::EXCHANGE, &vh.name).await? {
            let args = FieldTable::from_json(&v["arguments"]);
            let name = v["name"].as_str().unwrap_or_default();
            let kind_name = v["type"].as_str().unwrap_or("direct");
            let Ok(kind) = ExchangeKind::parse(kind_name, &args) else { continue };
            if matches!(kind, ExchangeKind::Delayed(_)) {
                delayed.push((name.to_string(), meta::generation_of(&v).to_string()));
            }
            vh.restore_exchange(Exchange::new(
                name,
                kind,
                true,
                v["auto_delete"].as_bool().unwrap_or(false),
                v["internal"].as_bool().unwrap_or(false),
                args,
            ));
        }
        for (name, generation) in delayed {
            vh.start_delayed(&name, true, &generation);
        }
        // Queues open their logs in parallel: waking a vhost costs about one log open, not one
        // per queue.
        let mut starting = tokio::task::JoinSet::new();
        for (_, v) in m.list_vhost(kind::QUEUE, &vh.name).await? {
            let meta = vhost::meta_of(&vh.name, &v);
            if starting.len() >= RECOVER_PARALLEL {
                starting.join_next().await;
            }
            let vh = vh.clone();
            // One that can't be opened yet is there all the same.
            starting.spawn(async move { unopened::open(&vh, meta, unopened::OPENS_WITHIN).await });
        }
        while starting.join_next().await.is_some() {}
        for (_, v) in m.list_vhost(kind::BINDING, &vh.name).await? {
            let dest_name = v["destination"].as_str().unwrap_or_default();
            let dest = match v["destination_type"].as_str() {
                Some("exchange") => Dest::exchange(dest_name),
                // Every declared queue is there by now, open or not.
                _ if vh.queue(dest_name).is_none() => {
                    warn!(vhost = %vh.name, queue = dest_name, "a binding to a queue that doesn't exist is left out");
                    continue;
                }
                _ => Dest::queue(dest_name),
            };
            vh.restore_binding(Binding {
                source: v["source"].as_str().unwrap_or_default().into(),
                dest,
                routing_key: v["routing_key"].as_str().unwrap_or_default().into(),
                args: FieldTable::from_json(&v["arguments"]),
            });
        }
        vh.gate.open();
        let (queues, unopened) = vh.queues().iter().fold((0, 0), |(n, u), q| (n + 1, u + q.shared.unopened.load(Ordering::Relaxed) as usize));
        info!(vhost = %vh.name, queues, unopened, "vhost recovered");
        Ok(())
    }

    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    // ── vhosts ──

    /// A loaded vhost (doesn't wake sleeping ones).
    pub fn vhost(&self, name: &str) -> Option<Arc<VHost>> {
        self.vhosts.read().get(name).cloned()
    }

    async fn wake_lock(&self, name: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.wake_locks.lock().entry(name.to_string()).or_default().clone();
        lock.lock_owned().await
    }

    /// A vhost, waking it if it was scaled to zero.
    pub async fn open_vhost(self: &Arc<Self>, name: &str) -> Option<Arc<VHost>> {
        if let Some(v) = self.vhost(name) {
            return Some(v);
        }
        let g = self.wake_lock(name).await;
        if let Some(v) = self.vhost(name) {
            return Some(v);
        }
        let info = self.asleep.read().get(name).cloned()?;
        let t = std::time::Instant::now();
        let vh = VHost::new(Arc::downgrade(self), info);
        let waking = Waking::new(self, name);
        if let Err(e) = self.recover_vhost(&vh).await {
            warn!(vhost = name, error = %e, "failed to wake vhost");
            return None;
        }
        vh.touch();
        self.asleep.write().remove(name);
        let missed = waking.awake(vh.clone());
        // Applying a change may take it, for this vhost too.
        drop(g);
        if missed {
            // In a task of its own, which goes on without whoever woke the vhost.
            let b = self.clone();
            let of = Some(name.to_string());
            let applied = tokio::spawn(async move {
                b.take_changes(Vec::new());
                b.picture.at_rest(|w| !w.contains(&of)).await
            });
            let _ = tokio::time::timeout(APPLIED_WITHIN, applied).await;
        }
        info!(vhost = name, took_ms = t.elapsed().as_millis() as u64, "vhost woke up");
        Some(vh)
    }

    /// Unload a vhost (scale to zero). Its queues flush and stop; state stays in the log.
    pub async fn suspend_vhost(&self, name: &str) -> bool {
        let Some(vh) = self.vhost(name) else { return false };
        if vh.stats.connections.load(Ordering::Relaxed) > 0 || !vh.can_sleep() {
            return false;
        }
        let _g = self.wake_lock(name).await;
        // (While this waited it may have been deleted, or be another one.)
        let still = self.vhost(name).is_some_and(|now| Arc::ptr_eq(&now, &vh)) && vh.info.read().deleting.is_none();
        if !still || vh.stats.connections.load(Ordering::Relaxed) > 0 {
            return false;
        }
        self.vhosts.write().remove(name);
        vh.stop().await;
        self.asleep.write().insert(name.to_string(), vh.info.read().clone());
        info!(vhost = name, "vhost scaled to zero");
        true
    }

    pub fn is_asleep(&self, name: &str) -> bool {
        self.asleep.read().contains_key(name)
    }

    /// Every vhost, loaded or not.
    pub fn vhost_infos(&self) -> Vec<(VHostInfo, Option<Arc<VHost>>)> {
        let mut v: Vec<_> = self.vhosts.read().values().map(|vh| (vh.info.read().clone(), Some(vh.clone()))).collect();
        v.extend(self.asleep.read().values().map(|i| (i.clone(), None)));
        v.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        v
    }

    pub fn vhosts(&self) -> Vec<Arc<VHost>> {
        let mut v: Vec<_> = self.vhosts.read().values().cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn vhost_exists(&self, name: &str) -> bool {
        self.vhosts.read().contains_key(name) || self.asleep.read().contains_key(name)
    }

    /// Write a row. Fields that are in the one that's there and that this version doesn't write stay as they are: a node of a later
    /// version may have put them there. So what's stored like this always writes all its fields (no `skip_serializing_if`): one that
    /// was left out would keep its old value. And whoever adds a field that hangs on another (on a password, say) stores what it was
    /// made from as well, as a node that doesn't know it changes only the other.
    async fn put_row(&self, of: Option<&Of>, kind: &str, key: &str, row: &impl Serialize) -> Result<()> {
        let new = serde_json::to_value(row).map_err(AmqpError::internal)?;
        for _ in 0..20 {
            let there = self.meta.get_versioned(kind, key).await?;
            let (mut row, version) = (new.clone(), there.as_ref().map(|(_, version)| *version));
            if let (Some(row), Some((Value::Object(there), _))) = (row.as_object_mut(), there) {
                for (field, value) in there {
                    row.entry(field).or_insert(value);
                }
            }
            let written = match of {
                Some(of) => self.write_of(of, kind, key, Some(&row), Some(version)).await?,
                None => self.meta.cas(kind, key, version, &row).await?.is_some(),
            };
            if written {
                return Ok(());
            }
        }
        Err(AmqpError::internal(format!("other nodes keep changing the same {kind}: try again")))
    }

    /// The vhost that has this name now, for what's written into it later ([`MetaStore::write_of`]). Whoever acts for somebody takes
    /// it before looking at what they may do: looked up again at the write, it could be the next one of the name.
    pub fn of(&self, vhost: &str) -> Result<Of> {
        let info = self.vhost_info(vhost).ok_or_else(|| AmqpError::not_found(format!("vhost '{vhost}'")))?;
        Ok(Of { vhost: info.name, id: info.id })
    }

    /// That vhost, if it's still the one that has the name here.
    async fn open_the(self: &Arc<Self>, of: Option<&Of>) -> Option<Arc<VHost>> {
        self.open_vhost(&of?.vhost).await.filter(|vh| Some(&vh.of()) == of)
    }

    /// [`MetaStore::write_of`]: whether it's written. If the vhost isn't there any more, that's an error, and this node looks at what
    /// has its name.
    pub async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> Result<bool> {
        match self.meta.write_of(of, kind, key, value, expected).await? {
            Wrote::At(_) => Ok(true),
            Wrote::Not => Ok(false),
            Wrote::Another => {
                if let Some(me) = self.me.upgrade() {
                    me.catch_up_with(&of.vhost).await;
                }
                Err(AmqpError::not_found(format!("vhost '{}'", of.vhost)))
            }
        }
    }

    /// This node has put a row's value into its memory, from what it wrote. By then the row may be another, or gone with its vhost,
    /// and that applied here already: it's read once more, as other nodes' changes are. Nobody waits for that.
    fn look_again(&self, kind: &str, key: &str) {
        if let Some(me) = self.me.upgrade() {
            me.picture.miss(kind, key, false);
            me.take_changes(Vec::new());
        }
    }

    /// Make a vhost like this, or give the one that's there these settings. (Its limits stay.)
    pub async fn create_vhost(self: &Arc<Self>, info: VHostInfo) -> Result<Arc<VHost>> {
        let (vh, new) = self.make_vhost(info.clone(), None).await?;
        if new {
            return Ok(vh);
        }
        self.change_vhost(&vh.of(), |there| *there = VHostInfo { limits: std::mem::take(&mut there.limits), ..info.clone() }).await
    }

    /// Make a vhost, unless there's one of this name: then that one, as it is. Whether it's new: of two who make it at the same
    /// moment, on whichever nodes, one hears yes. `by`: who makes it ([`VHostInfo::made_by`]), none for [`vhost::OTHER`].
    pub async fn make_vhost(self: &Arc<Self>, info: VHostInfo, by: Option<&str>) -> Result<(Arc<VHost>, bool)> {
        let (b, by) = (self.clone(), by.map(String::from));
        // (It goes on if whoever asked for it doesn't wait.)
        tokio::spawn(async move { b.make(info, by).await }).await.map_err(AmqpError::internal)?
    }

    async fn make(self: Arc<Self>, info: VHostInfo, by: Option<String>) -> Result<(Arc<VHost>, bool)> {
        let name = &*info.name.clone();
        let until = tokio::time::Instant::now() + IN_LINE_WITHIN;
        loop {
            if let Some((row, _)) = self.meta.get_versioned(kind::VHOST, name).await? {
                let there: VHostInfo = serde_json::from_value(row).map_err(AmqpError::internal)?;
                if there.deleting.is_none() {
                    return Ok((self.in_line(name, there.id).await?, false));
                }
                if !there.is_being_made() || tokio::time::Instant::now() > until {
                    return Err(being_deleted(name));
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
            if vhost::reads_like_an_id(name) {
                return Err(AmqpError::precondition(format!("vhost name '{name}' begins with 'vh_', as the ids of vhosts do")));
            }
            // Until all that the last one of this name has left behind is gone it's marked, and no node has it. If this one doesn't
            // come so far, what there is of it is deleted again.
            let now = crate::now_ms();
            let mut new = VHostInfo { id: Some(vhost::new_id()), made_by: Some(by.clone().unwrap_or_else(|| vhost::OTHER.into())), made_at: Some(now), deleting: Some(now), ..info.clone() };
            let Some(version) = self.write_new(&new, None).await? else { continue };
            let cleared = self.clear_rows(name, version).await;
            new.deleting = None;
            let made = match cleared {
                Ok(()) => self.write_new(&new, Some(version)).await,
                Err(e) => Err(e),
            };
            if !matches!(made, Ok(Some(_))) {
                self.finish_deleting(name, now);
                made?;
                return Err(being_deleted(name));
            }
            return Ok((self.in_line(name, new.id).await?, true));
        }
    }

    /// Write the row of a vhost that's being made, if it's at `version`. The version it has then; none if somebody else was there.
    async fn write_new(&self, new: &VHostInfo, version: Option<i64>) -> anyhow::Result<Option<i64>> {
        let row = serde_json::to_value(new)?;
        let written = self.meta.cas(kind::VHOST, &new.name, version, &row).await;
        if !matches!(written, Err(_) | Ok(None)) {
            return written;
        }
        // It may be written all the same, and the answer got lost.
        match self.meta.get_versioned(kind::VHOST, &new.name).await? {
            Some((there, version)) if there["id"] == row["id"] && there["deleting"] == row["deleting"] => Ok(Some(version)),
            _ => written,
        }
    }

    /// The vhost with this id, once this node has it. It hears of it, as of all that's about a vhost, by the one who goes through that
    /// vhost's changes, and by nobody beside.
    async fn in_line(self: &Arc<Self>, name: &str, id: Option<String>) -> Result<Arc<VHost>> {
        let until = tokio::time::Instant::now() + IN_LINE_WITHIN;
        loop {
            let has = |vh: &VHostInfo| vh.id.is_some() && (id.is_none() || vh.id == id);
            if self.vhost_info(name).is_some_and(|vh| has(&vh))
                && let Some(vh) = self.open_vhost(name).await
                && has(&vh.info.read())
            {
                return Ok(vh);
            }
            if tokio::time::Instant::now() > until {
                return Err(AmqpError::internal(format!("vhost '{name}' is there, but this node hasn't caught up with it yet")));
            }
            if !self.catch_up_with(name).await {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }

    /// Bring this node in line with a vhost's row. Whether that was done in time.
    async fn catch_up_with(self: &Arc<Self>, name: &str) -> bool {
        let (key, of) = ((kind::VHOST.to_string(), name.to_string()), Some(name.to_string()));
        self.picture.miss(&key.0, &key.1, false);
        self.take_changes(Vec::new());
        let done = tokio::time::timeout(APPLIED_WITHIN, self.picture.at_rest(|w| !w.contains(&of))).await;
        let done = done.is_ok() && !self.picture.waits_for(&key);
        if !done {
            self.learn_again(kind::VHOST, key.1);
        }
        done
    }

    /// A vhost as this node has it, loaded or not.
    pub fn vhost_info(&self, name: &str) -> Option<VHostInfo> {
        self.vhost(name).map(|vh| vh.info.read().clone()).or_else(|| self.asleep.read().get(name).cloned())
    }

    /// The vhost that `given` names now: by its id, or by its name. For what somebody asks for; what was written down earlier
    /// goes by [`Broker::kept_vhost`].
    pub fn find_vhost(&self, given: &str) -> Option<VHostInfo> {
        let is = |i: &VHostInfo| i.id.as_deref() == Some(given);
        let by_id = || {
            let awake = self.vhosts.read().values().find_map(|vh| Some(vh.info.read()).filter(|i| is(i)).map(|i| i.clone()));
            awake.or_else(|| self.asleep.read().values().find(|i| is(i)).cloned())
        };
        vhost::reads_like_an_id(given).then(by_id).flatten().or_else(|| self.vhost_info(given))
    }

    /// The vhost that `kept` stands for in a rule, on a canvas, in a link or a bucket's notifications.
    pub fn kept_vhost(&self, kept: &str) -> Option<VHostInfo> {
        self.find_vhost(kept).filter(|i| i.id.as_deref() == Some(kept) || self.goes_by_name(i))
    }

    /// Whether what was kept under this vhost's name is meant for it. Not if somebody else could have had the name before: only the
    /// operator's is sure to be that, and one from before others could make any. (Times are only compared where nothing says who made
    /// it, which is so for none that's made since: nodes' clocks can be wrong.)
    pub fn goes_by_name(&self, vhost: &VHostInfo) -> bool {
        let opened = self.opened.load(Ordering::Acquire);
        opened == 0
            || match vhost.made_by.as_deref() {
                Some(by) => by == vhost::OPERATOR,
                None => vhost.made_at.is_some_and(|at| at < opened),
            }
    }

    async fn learn_opened(&self) -> anyhow::Result<()> {
        let at = self.meta.get(kind::VHOST_IDS, OPENED).await?.map_or(0, |row| row["at"].as_u64().unwrap_or(1));
        self.opened.store(at, Ordering::Release);
        Ok(())
    }

    /// Change a vhost that's there, from what its row says now. It never makes one, and never changes the next one of its name.
    pub async fn change_vhost(self: &Arc<Self>, of: &Of, change: impl Fn(&mut VHostInfo) + Send + Sync) -> Result<Arc<VHost>> {
        let name = &*of.vhost;
        for _ in 0..20 {
            let there = self.meta.get_versioned(kind::VHOST, name).await?;
            let Some((mut row, version)) = there.filter(|(row, _)| row["id"].as_str() == of.id.as_deref()) else {
                self.catch_up_with(name).await;
                return Err(AmqpError::not_found(format!("vhost '{name}'")));
            };
            let there: VHostInfo = serde_json::from_value(row.clone()).map_err(AmqpError::internal)?;
            if there.deleting.is_some() {
                return Err(being_deleted(name));
            }
            let mut info = there.clone();
            change(&mut info);
            let info = VHostInfo { name: there.name, id: there.id, made_by: there.made_by, made_at: there.made_at, deleting: None, ..info };
            // (Fields that this version doesn't know stay.)
            if let (Some(row), Value::Object(new)) = (row.as_object_mut(), serde_json::to_value(&info).map_err(AmqpError::internal)?) {
                row.extend(new);
            }
            let written = self.meta.cas(kind::VHOST, name, Some(version), &row).await;
            if matches!(written, Ok(None)) {
                continue;
            }
            // (Also after an error: it may be written.)
            self.catch_up_with(name).await;
            written?;
            return self.in_line(name, info.id).await;
        }
        Err(AmqpError::internal(format!("other nodes keep changing the vhost '{name}': try again")))
    }

    /// Delete a vhost and all that's in it.
    pub async fn delete_vhost(self: &Arc<Self>, name: &str) -> Result<()> {
        self.delete_the_vhost(name, None).await
    }

    /// [`Broker::delete_vhost`], if the one that has the name by then is the one with this id.
    pub async fn delete_the_vhost(self: &Arc<Self>, name: &str, id: Option<&str>) -> Result<()> {
        let (b, name, id) = (self.clone(), name.to_string(), id.map(String::from));
        // (It goes on if whoever asked for it doesn't wait.)
        tokio::spawn(async move { b.delete_marked(&name, id.as_deref(), None).await }).await.map_err(AmqpError::internal)?
    }

    /// Delete a vhost: mark its row, so that nobody else begins to and nobody makes one of this name, and delete the row last. `began`:
    /// go on with one that has been marked since then.
    async fn delete_marked(self: &Arc<Self>, name: &str, id: Option<&str>, began: Option<u64>) -> Result<()> {
        let mut since = crate::now_ms();
        let (info, version) = self.mark_deleted(name, id, began, since).await?;
        let done = self.delete_all_of(name, info, version, &mut since).await;
        if done.is_err() {
            self.finish_deleting(name, since);
        }
        done
    }

    /// Mark a vhost as being deleted `since` then, if it's the one with that id and marked as `began` says. Its row as it is now, and that one's version.
    async fn mark_deleted(self: &Arc<Self>, name: &str, id: Option<&str>, began: Option<u64>, since: u64) -> Result<(VHostInfo, i64)> {
        for _ in 0..20 {
            let Some((mut row, version)) = self.meta.get_versioned(kind::VHOST, name).await? else {
                self.catch_up_with(name).await;
                return Err(AmqpError::not_found(format!("vhost '{name}'")));
            };
            if let Some(id) = id.filter(|id| row["id"] != **id) {
                return Err(AmqpError::not_found(format!("vhost '{id}'")));
            }
            if row["deleting"].as_u64() != began {
                return Err(being_deleted(name));
            }
            row["deleting"] = since.into();
            match self.meta.cas(kind::VHOST, name, Some(version), &row).await {
                Ok(Some(version)) => {
                    let info: VHostInfo = serde_json::from_value(row).map_err(AmqpError::internal)?;
                    if let Some(vh) = self.vhost(name).filter(|vh| vh.info.read().id == info.id) {
                        vh.info.write().deleting = info.deleting;
                    }
                    return Ok((info, version));
                }
                Ok(None) => {}
                Err(e) => {
                    // If it's marked all the same, that's how this node hears of it and goes on.
                    self.learn_again(kind::VHOST, name.into());
                    return Err(e.into());
                }
            }
        }
        Err(AmqpError::internal(format!("other nodes keep changing the vhost '{name}': try again")))
    }

    /// `since`: the mark as it is now. It's renewed for as long as this takes, and if somebody else has taken over, this ends.
    async fn delete_all_of(self: &Arc<Self>, name: &str, info: VHostInfo, version: i64, since: &mut u64) -> Result<()> {
        if !self.vhost_exists(name) {
            // This node has never had it, or not any more.
            self.asleep.write().insert(name.to_string(), info.clone());
        }
        let vh = self.open_vhost(name).await.filter(|vh| vh.info.read().id == info.id);
        let vh = vh.ok_or_else(|| AmqpError::internal(format!("vhost '{name}' can't be opened to delete it")))?;
        vh.info.write().deleting = Some(*since);
        for c in self.connections().into_iter().filter(|c| c.vhost == name) {
            c.request_close("vhost deleted");
        }
        {
            let all = vh.destroy(version);
            tokio::pin!(all);
            while tokio::time::timeout(STILL_AT_IT, &mut all).await.is_err() {
                let now = crate::now_ms();
                self.mark_deleted(name, None, Some(*since), now).await?;
                *since = now;
            }
        }
        loop {
            // Written again: what clients have declared until now goes as well.
            let now = crate::now_ms();
            let (_, version) = self.mark_deleted(name, None, Some(*since), now).await?;
            *since = now;
            self.clear_rows(name, version).await?;
            if self.meta.delete_at(kind::VHOST, name, version).await? {
                break;
            }
        }
        // This node lets go of it as every other does.
        self.catch_up_with(name).await;
        Ok(())
    }

    /// Go on with a vhost that has been unfinished `since`, if nobody does by [`FINISHED_WITHIN`] from now: delete it.
    fn finish_deleting(&self, name: &str, since: u64) {
        let (me, name) = (self.me.clone(), name.to_string());
        tokio::spawn(async move {
            // (By this node's clock alone: another's may be wrong.)
            tokio::time::sleep(FINISHED_WITHIN).await;
            let Some(b) = me.upgrade().filter(|b| !b.picture.is_closed()) else { return };
            match b.delete_marked(&name, None, Some(since)).await {
                Ok(()) => info!(vhost = %name, "a vhost that was left half deleted, or half made, is deleted"),
                // (It's done, or another node is at it.)
                Err(e) if matches!(e.code, NOT_FOUND | RESOURCE_LOCKED) => {}
                Err(e) => warn!(vhost = %name, error = %e, "a vhost that was left half deleted, or half made, can't be deleted yet"),
            }
        });
    }

    /// Delete a vhost's rows, but its own, that were written before `version`. (One of the same name that has been made since has
    /// written its own after that.)
    async fn clear_rows(&self, vhost: &str, version: i64) -> anyhow::Result<()> {
        let m = &self.meta;
        let mut rows = Vec::new();
        let topology = [kind::EXCHANGE, kind::QUEUE, kind::BINDING, kind::PERMISSION, kind::TOPIC_PERMISSION, kind::POLICY, kind::OPERATOR_POLICY];
        for k in topology.into_iter().chain([kind::WEBHOOK, kind::STREAM_OFFSET, kind::STREAM_PUBLISHER, kind::MQTT_RETAINED]) {
            rows.extend(m.list_vhost(k, vhost).await?.into_iter().map(|(key, _)| (k, key)));
        }
        rows.extend(m.list(kind::PARAMETER).await?.into_iter().filter(|(key, _)| meta::split_key(key).get(1).is_some_and(|v| v == vhost)).map(|(key, _)| (kind::PARAMETER, key)));
        rows.extend(m.list(kind::TOKEN).await?.into_iter().filter(|(_, t)| t["vhost"] == vhost).map(|(key, _)| (kind::TOKEN, key)));
        for (k, key) in rows {
            while let Some((_, at)) = m.get_versioned(k, &key).await?.filter(|(_, at)| *at < version) {
                if m.delete_at(k, &key, at).await? {
                    break;
                }
            }
            if k == kind::WEBHOOK {
                self.emit(Event::MetaChanged { kind: k.into(), key });
            }
        }
        Ok(())
    }

    /// Give every vhost from before there were ids one, once: they're all the operator's. One that comes without an id after that (a
    /// node of an earlier version made it) gets one too, but nobody knows whose it is.
    async fn give_ids(&self) -> anyhow::Result<()> {
        if self.meta.get(kind::VHOST_IDS, GIVEN).await?.is_some() {
            return Ok(());
        }
        for (name, row) in self.meta.list(kind::VHOST).await? {
            if vhost::reads_like_an_id(&name) {
                warn!(vhost = %name, "this vhost's name begins as ids do: it can be taken for one");
            }
            if row["id"].is_null() {
                self.identified(&name).await?;
            }
        }
        // (Several nodes may do this at once. Each row and this one are written once.)
        self.meta.cas(kind::VHOST_IDS, GIVEN, None, &json!({ "at": crate::now_ms() })).await?;
        Ok(())
    }

    /// A vhost's row, with an id: it's given one if it has none.
    async fn identified(&self, name: &str) -> anyhow::Result<Option<Value>> {
        for _ in 0..20 {
            let Some((mut row, version)) = self.meta.get_versioned(kind::VHOST, name).await? else { return Ok(None) };
            if !row["id"].is_null() {
                return Ok(Some(row));
            }
            // (Asked after the row was read: one that was there before everybody had an id is the operator's.)
            let from_before = self.meta.get(kind::VHOST_IDS, GIVEN).await?.is_none();
            row["id"] = vhost::new_id().into();
            row["made_by"] = from_before.then_some(vhost::OPERATOR).into();
            if self.meta.cas(kind::VHOST, name, Some(version), &row).await?.is_some() {
                return Ok(Some(row));
            }
        }
        anyhow::bail!("other nodes keep changing the vhost '{name}'")
    }

    pub async fn change_vhost_limits(self: &Arc<Self>, of: &Of, change: impl Fn(&mut HashMap<String, i64>) + Send + Sync) -> Result<()> {
        self.change_vhost(of, |vh| change(&mut vh.limits)).await.map(|_| ())
    }

    // ── users & permissions ──

    pub fn user(&self, name: &str) -> Option<User> {
        self.users.read().get(name).cloned()
    }

    pub fn users(&self) -> Vec<User> {
        let mut v: Vec<_> = self.users.read().values().cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub async fn put_user(&self, user: User) -> anyhow::Result<()> {
        self.put_row(None, kind::USER, &user.name, &user).await?;
        self.users.write().insert(user.name.clone(), user);
        Ok(())
    }

    pub async fn delete_user(&self, name: &str) -> anyhow::Result<bool> {
        let existed = self.users.write().remove(name).is_some();
        if existed {
            self.meta.delete(kind::USER, name).await?;
            let perms: Vec<(String, String)> = self.permissions.read().keys().filter(|(_, u)| u == name).cloned().collect();
            for (vh, u) in perms {
                self.permissions.write().remove(&(vh.clone(), u.clone()));
                self.meta.delete(kind::PERMISSION, &perm_key(&vh, &u)).await?;
            }
            let tps: Vec<(String, String)> = self.topic_permissions.read().keys().filter(|(_, u)| u == name).cloned().collect();
            for (vh, u) in tps {
                self.topic_permissions.write().remove(&(vh.clone(), u.clone()));
                self.meta.delete(kind::TOPIC_PERMISSION, &perm_key(&vh, &u)).await?;
            }
            self.close_deleted_user(name);
        }
        Ok(existed)
    }

    /// Delete a user if it's still this one, whose vhost was the only one it had rights in and is deleted: not one of that name
    /// that somebody made since, for the next vhost say. (Its rights went with the vhost.)
    pub async fn delete_user_of_gone_vhost(&self, was: &User) -> anyhow::Result<bool> {
        let Some((row, version)) = self.meta.get_versioned(kind::USER, &was.name).await? else { return Ok(false) };
        if row["password_hash"] != serde_json::to_value(was)?["password_hash"] || !self.meta.delete_at(kind::USER, &was.name, version).await? {
            return Ok(false);
        }
        self.users.write().remove(&was.name);
        self.look_again(kind::USER, &was.name);
        self.close_deleted_user(&was.name);
        Ok(true)
    }

    /// Closes what `name` still has open on this node, as RabbitMQ does when a user is deleted.
    fn close_deleted_user(&self, name: &str) {
        for c in self.connections().into_iter().filter(|c| c.user == name) {
            c.request_close("user deleted");
        }
    }

    /// Check credentials (PLAIN/AMQPLAIN). Errors are ACCESS_REFUSED, like RabbitMQ.
    pub fn authenticate(&self, username: &str, password: &str, peer: Option<SocketAddr>) -> Result<User> {
        let refuse = || AmqpError::new(ACCESS_REFUSED, "Login was refused using authentication mechanism PLAIN. For details see the broker logfile.");
        let user = self.user(username).ok_or_else(refuse)?;
        if user.password_hash.is_empty() || !user.check_password(password) {
            return Err(refuse());
        }
        if let Some(p) = peer
            && !p.ip().is_loopback()
            && self.config.loopback_users.iter().any(|u| u == username)
        {
            return Err(AmqpError::new(ACCESS_REFUSED, format!("user '{username}' can only connect via localhost")));
        }
        Ok(user)
    }

    pub fn permission(&self, vhost: &str, user: &str) -> Option<Permission> {
        self.permissions.read().get(&(vhost.to_string(), user.to_string())).cloned()
    }

    pub fn permissions(&self) -> Vec<(String, String, Permission)> {
        let mut v: Vec<_> = self.permissions.read().iter().map(|((vh, u), p)| (vh.clone(), u.clone(), p.clone())).collect();
        v.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        v
    }

    pub async fn set_permission(&self, of: &Of, user: &str, p: Permission) -> Result<()> {
        let key = perm_key(&of.vhost, user);
        self.put_row(Some(of), kind::PERMISSION, &key, &p).await?;
        self.permissions.write().insert((of.vhost.clone(), user.into()), p);
        self.look_again(kind::PERMISSION, &key);
        Ok(())
    }

    pub async fn clear_permission(&self, of: &Of, user: &str) -> Result<()> {
        let key = perm_key(&of.vhost, user);
        self.write_of(of, kind::PERMISSION, &key, None, None).await?;
        self.permissions.write().remove(&(of.vhost.clone(), user.to_string()));
        self.look_again(kind::PERMISSION, &key);
        Ok(())
    }

    pub fn topic_permissions(&self) -> Vec<(String, String, TopicPermission)> {
        let mut v = Vec::new();
        for ((vh, u), list) in self.topic_permissions.read().iter() {
            for p in list {
                v.push((vh.clone(), u.clone(), p.clone()));
            }
        }
        v.sort_by(|a, b| (&a.0, &a.1, &a.2.exchange).cmp(&(&b.0, &b.1, &b.2.exchange)));
        v
    }

    pub async fn set_topic_permission(&self, of: &Of, user: &str, p: TopicPermission) -> Result<()> {
        self.change_topic_permissions(of, user, |list| {
            list.retain(|x| x.exchange != p.exchange);
            list.push(p.clone());
        })
        .await
    }

    pub async fn clear_topic_permission(&self, of: &Of, user: &str, exchange: Option<&str>) -> Result<()> {
        self.change_topic_permissions(of, user, |list| list.retain(|p| exchange.is_some_and(|x| p.exchange != x))).await
    }

    /// Change a user's topic permissions in a vhost, from what their row says now.
    async fn change_topic_permissions(&self, of: &Of, user: &str, change: impl Fn(&mut Vec<TopicPermission>)) -> Result<()> {
        let key = perm_key(&of.vhost, user);
        for _ in 0..20 {
            let there = self.meta.get_versioned(kind::TOPIC_PERMISSION, &key).await?;
            let version = there.as_ref().map(|(_, version)| *version);
            let mut list: Vec<TopicPermission> = there.map_or(Ok(Vec::new()), |(row, _)| serde_json::from_value(row)).map_err(AmqpError::internal)?;
            change(&mut list);
            let row = if list.is_empty() { None } else { Some(serde_json::to_value(&list).map_err(AmqpError::internal)?) };
            let nothing = row.is_none() && version.is_none();
            if nothing || self.write_of(of, kind::TOPIC_PERMISSION, &key, row.as_ref(), Some(version)).await? {
                {
                    let (mut all, who) = (self.topic_permissions.write(), (of.vhost.clone(), user.to_string()));
                    match list.is_empty() {
                        true => _ = all.remove(&who),
                        false => _ = all.insert(who, list),
                    }
                }
                self.look_again(kind::TOPIC_PERMISSION, &key);
                return Ok(());
            }
        }
        Err(AmqpError::internal(format!("other nodes keep changing the topic permissions of '{user}': try again")))
    }

    /// Connection-level vhost access check (NOT_ALLOWED on failure, like `connection.open`).
    pub fn check_vhost_access(&self, user: &User, vhost: &str) -> Result<()> {
        if !self.vhost_exists(vhost) || self.permission(vhost, &user.name).is_none() {
            return Err(AmqpError::new(NOT_ALLOWED, format!("access to vhost '{vhost}' refused for user '{}'", user.name)));
        }
        Ok(())
    }

    /// Resource permission check (`configure`/`write`/`read` regexes). The default exchange is
    /// checked as `amq.default`, whichever protocol asks.
    pub fn check(&self, user: &User, vhost: &str, access: Access, kind: &str, name: &str) -> Result<()> {
        let name = if kind == "exchange" && name.is_empty() { DEFAULT_EXCHANGE } else { name };
        let ok = self.permission(vhost, &user.name).is_some_and(|p| {
            let pattern = match access {
                Access::Configure => &p.configure,
                Access::Write => &p.write,
                Access::Read => &p.read,
            };
            self.regex.matches(pattern, name)
        });
        if ok {
            Ok(())
        } else {
            Err(AmqpError::access_refused(format!(
                "{} access to {kind} '{name}' in vhost '{vhost}' refused for user '{}'",
                access.as_str(),
                user.name
            )))
        }
    }

    /// Topic permission check for topic exchanges (no topic permissions = allowed).
    pub fn check_topic(&self, user: &User, vhost: &str, exchange: &str, routing_key: &str, access: Access, client_id: Option<&str>) -> Result<()> {
        let tp = self.topic_permissions.read();
        let Some(list) = tp.get(&(vhost.to_string(), user.name.clone())) else { return Ok(()) };
        let Some(p) = list.iter().find(|p| p.exchange == exchange) else { return Ok(()) };
        let pattern = match access {
            Access::Write => &p.write,
            _ => &p.read,
        };
        let pattern = expand_vars(pattern, &user.name, vhost, client_id);
        if self.regex.matches(&pattern, routing_key) {
            Ok(())
        } else {
            Err(AmqpError::access_refused(format!(
                "{} access to topic '{routing_key}' in exchange '{exchange}' in vhost '{vhost}' refused for user '{}'",
                access.as_str(),
                user.name
            )))
        }
    }

    // ── policies & parameters ──

    pub async fn put_policy(&self, of: &Of, p: Policy, operator: bool) -> Result<()> {
        policy::validate_definition(&p.definition, operator).map_err(AmqpError::precondition)?;
        crate::auth::check_pattern(&p.pattern).map_err(|e| AmqpError::precondition(format!("invalid pattern: {e}")))?;
        let p = Policy { vhost: of.vhost.clone(), ..p };
        let k = if operator { kind::OPERATOR_POLICY } else { kind::POLICY };
        let key = meta::key(&[&p.vhost, &p.name]);
        self.put_row(Some(of), k, &key, &p).await?;
        {
            let list = if operator { &self.operator_policies } else { &self.policies };
            let mut l = list.write();
            l.retain(|x| !(x.vhost == p.vhost && x.name == p.name));
            l.push(p);
        }
        self.look_again(k, &key);
        self.policies_changed(&of.vhost).await;
        Ok(())
    }

    /// Whether there was one.
    pub async fn delete_policy(&self, of: &Of, name: &str, operator: bool) -> Result<bool> {
        let k = if operator { kind::OPERATOR_POLICY } else { kind::POLICY };
        let key = meta::key(&[&of.vhost, name]);
        let gone = self.write_of(of, k, &key, None, None).await?;
        let known = {
            let mut l = if operator { self.operator_policies.write() } else { self.policies.write() };
            let before = l.len();
            l.retain(|x| !(x.vhost == of.vhost && x.name == name));
            before != l.len()
        };
        self.look_again(k, &key);
        if known {
            self.policies_changed(&of.vhost).await;
        }
        Ok(gone)
    }

    async fn policies_changed(&self, vhost: &str) {
        if let Some(vh) = self.vhost(vhost) {
            vh.apply_policies().await;
        }
        self.emit(Event::PoliciesChanged { vhost: vhost.into() });
    }

    pub fn parameter(&self, component: &str, vhost: &str, name: &str) -> Option<Value> {
        self.parameters.read().get(&(component.into(), vhost.into(), name.into())).cloned()
    }

    pub fn parameters(&self, component: Option<&str>, vhost: Option<&str>) -> Vec<(String, String, String, Value)> {
        self.parameters
            .read()
            .iter()
            .filter(|((c, v, _), _)| component.is_none_or(|x| x == c) && vhost.is_none_or(|x| x == v))
            .map(|((c, v, n), val)| (c.clone(), v.clone(), n.clone(), val.clone()))
            .collect()
    }

    pub async fn put_parameter(&self, component: &str, of: &Of, name: &str, value: Value) -> Result<()> {
        let key = meta::key(&[component, &of.vhost, name]);
        self.write_of(of, kind::PARAMETER, &key, Some(&value), None).await?;
        self.parameters.write().insert((component.into(), of.vhost.clone(), name.into()), value);
        self.look_again(kind::PARAMETER, &key);
        self.emit(Event::ParameterChanged { component: component.into(), vhost: of.vhost.clone(), name: name.into() });
        Ok(())
    }

    /// Whether there was one.
    pub async fn delete_parameter(&self, component: &str, of: &Of, name: &str) -> Result<bool> {
        let key = meta::key(&[component, &of.vhost, name]);
        let gone = self.write_of(of, kind::PARAMETER, &key, None, None).await?;
        let known = self.parameters.write().remove(&(component.into(), of.vhost.clone(), name.into())).is_some();
        self.look_again(kind::PARAMETER, &key);
        if known {
            self.emit(Event::ParameterChanged { component: component.into(), vhost: of.vhost.clone(), name: name.into() });
        }
        Ok(gone)
    }

    pub fn global_parameters(&self) -> Vec<(String, Value)> {
        self.global_parameters.read().iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub async fn put_global_parameter(&self, name: &str, value: Value) -> anyhow::Result<()> {
        self.meta.put(kind::GLOBAL_PARAMETER, name, &value).await?;
        self.global_parameters.write().insert(name.into(), value);
        Ok(())
    }

    pub async fn delete_global_parameter(&self, name: &str) -> anyhow::Result<bool> {
        let existed = self.global_parameters.write().remove(name).is_some();
        if existed {
            self.meta.delete(kind::GLOBAL_PARAMETER, name).await?;
        }
        Ok(existed)
    }

    pub(crate) async fn on_queue_deleted(&self, vhost: &str, name: &str) {
        self.emit(Event::QueueDeleted { vhost: vhost.into(), name: name.into() });
    }

    // ── connections ──

    pub fn register_connection(&self, info: Arc<ConnectionInfo>) {
        if let Some(vh) = self.vhost(&info.vhost) {
            vh.stats.connections.fetch_add(1, Ordering::Relaxed);
            vh.touch();
        }
        let first = {
            let mut c = self.connections.write();
            c.insert(info.id, info);
            c.len() == 1
        };
        if first {
            self.activity.notify_waiters();
        }
    }

    /// Drop a connection: its exclusive queues go with it.
    pub async fn connection_closed(&self, id: ConnId) {
        // (Until they are, a node that drains waits.)
        let _at_work = self.at_work();
        let Some(info) = self.connections.write().remove(&id) else { return };
        self.channels.write().retain(|_, c| c.conn != id);
        if let Some(vh) = self.vhost(&info.vhost) {
            vh.stats.connections.fetch_sub(1, Ordering::Relaxed);
            vh.stats.connection_ms_closed.fetch_add(crate::now_ms().saturating_sub(info.connected_at_ms), Ordering::Relaxed);
            vh.touch();
            vh.connection_closed(id).await;
        }
    }

    pub fn connections(&self) -> Vec<Arc<ConnectionInfo>> {
        let mut v: Vec<_> = self.connections.read().values().cloned().collect();
        v.sort_by_key(|c| c.id);
        v
    }

    pub fn connection(&self, id: ConnId) -> Option<Arc<ConnectionInfo>> {
        self.connections.read().get(&id).cloned()
    }

    pub fn connection_by_name(&self, name: &str) -> Option<Arc<ConnectionInfo>> {
        self.connections.read().values().find(|c| c.name == name).cloned()
    }

    pub fn user_connections(&self, user: &str) -> usize {
        self.connections.read().values().filter(|c| c.user == user).count()
    }

    /// Whose vhost `name` is: what is shared out between customers goes by it. It's asked once for each connection.
    pub fn whose(&self, _name: &str) -> crate::Whose {
        crate::Whose::Operators
    }

    pub fn vhost_connections(&self, vhost: &str) -> usize {
        self.connections.read().values().filter(|c| c.vhost == vhost).count()
    }

    /// Connection limits for `user` on `vhost` (`max-connections`).
    pub fn check_connection_limits(&self, user: &User, vhost: &str) -> Result<()> {
        if let Some(vh) = self.vhost(vhost)
            && let Some(max) = vh.info.read().limits.get("max-connections").copied().filter(|v| *v >= 0)
            && self.vhost_connections(vhost) as i64 >= max
        {
            return Err(AmqpError::new(NOT_ALLOWED, format!("access to vhost '{vhost}' refused for user '{}': connection limit ({max}) is reached", user.name)));
        }
        if let Some(max) = user.limit("max-connections")
            && self.user_connections(&user.name) as i64 >= max
        {
            return Err(AmqpError::new(NOT_ALLOWED, format!("Connection refused for user '{}'. User connection limit ({max}) is reached", user.name)));
        }
        Ok(())
    }

    pub fn register_channel(&self, info: Arc<ChannelInfo>) {
        if let Some(vh) = self.vhost(&info.vhost) {
            vh.stats.channels.fetch_add(1, Ordering::Relaxed);
        }
        self.channels.write().insert(info.id, info);
    }

    pub fn channel_closed(&self, id: ChannelId) {
        if let Some(info) = self.channels.write().remove(&id)
            && let Some(vh) = self.vhost(&info.vhost)
        {
            vh.stats.channels.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub fn channels(&self) -> Vec<Arc<ChannelInfo>> {
        let mut v: Vec<_> = self.channels.read().values().cloned().collect();
        v.sort_by_key(|c| (c.conn, c.number));
        v
    }

    pub fn user_channels(&self, user: &str) -> usize {
        self.channels.read().values().filter(|c| c.user == user).count()
    }

    /// To be held by a task that still passes on what a client sent, where its connection doesn't wait
    /// for it: a node that drains does.
    pub fn at_work(&self) -> AtWork {
        self.at_work.fetch_add(1, Ordering::SeqCst);
        AtWork(self.at_work.clone())
    }

    /// Stop accepting connections and ask existing ones to close, one after the other so clients
    /// don't reconnect all at once (rolling upgrades). It's over once they're gone and what they left
    /// to do is done ([`Broker::at_work`]), and within `window` in any case: many are asked faster, and
    /// who doesn't answer is waited for [`GONE_WITHIN`] at most.
    pub async fn drain(&self, window: std::time::Duration) {
        self.draining.store(true, Ordering::SeqCst);
        self.drain_started.notify_waiters();
        let mut asked = self.connections();
        let began = tokio::time::Instant::now();
        // (A part of the window is left for the last ones to answer.)
        let step = ASKS_EVERY.min((window - GONE_WITHIN.min(window / 5)) / asked.len().max(1) as u32);
        for (i, c) in asked.iter().enumerate() {
            tokio::time::sleep_until(began + step * i as u32).await;
            c.request_close("broker is shutting down for an upgrade; reconnect");
        }
        let until = (tokio::time::Instant::now() + GONE_WITHIN).min(began + window);
        loop {
            {
                let here = self.connections.read();
                asked.retain(|c| here.contains_key(&c.id));
            }
            let done = asked.is_empty() && self.at_work.load(Ordering::SeqCst) == 0;
            if done || tokio::time::Instant::now() >= until {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Before anything stops: no vhost moves messages on by itself any more. All of them at
    /// once, so one that's stuck doesn't make the others wait.
    pub async fn settle(&self) {
        let closing: Vec<_> = self.vhosts().into_iter().map(|vh| tokio::spawn(async move { vh.close_gate().await })).collect();
        for c in closing {
            let _ = c.await;
        }
    }

    /// Flush and stop every queue (shutdown).
    pub async fn stop(&self) {
        self.settle().await;
        // A queue that another node declared just now would be opened, and nobody would stop it.
        self.picture.close(APPLIED_WITHIN).await;
        for vh in self.vhosts() {
            vh.stop().await;
        }
    }

    // ── definitions (RabbitMQ JSON format) ──

    pub async fn export_definitions(self: &Arc<Self>, only_vhost: Option<&str>) -> anyhow::Result<Value> {
        let in_scope = |vh: &str| only_vhost.is_none_or(|x| x == vh);
        let m = &self.meta;
        let mut exchanges = Vec::new();
        for (_, mut v) in m.list(kind::EXCHANGE).await? {
            if in_scope(v["vhost"].as_str().unwrap_or("")) {
                if let Some(o) = v.as_object_mut() {
                    o.remove("generation");
                }
                exchanges.push(v);
            }
        }
        let mut queues = Vec::new();
        for (_, mut v) in m.list(kind::QUEUE).await? {
            if in_scope(v["vhost"].as_str().unwrap_or("")) {
                if let Some(o) = v.as_object_mut() {
                    o.remove("generation");
                    o.remove("type");
                    o.remove("created_at");
                }
                queues.push(v);
            }
        }
        let mut bindings = Vec::new();
        for (_, v) in m.list(kind::BINDING).await? {
            if in_scope(v["vhost"].as_str().unwrap_or("")) {
                bindings.push(v);
            }
        }
        let policies: Vec<Value> = self.policies.read().iter().filter(|p| in_scope(&p.vhost)).map(|p| serde_json::to_value(p).unwrap()).collect();
        let parameters: Vec<Value> = self
            .parameters(None, None)
            .into_iter()
            .filter(|(_, v, _, _)| in_scope(v))
            .map(|(c, v, n, val)| json!({"component": c, "vhost": v, "name": n, "value": val}))
            .collect();
        let mut out = json!({
            "rabbit_version": RABBITMQ_VERSION,
            "rabbitmq_version": RABBITMQ_VERSION,
            "product_name": PRODUCT,
            "product_version": RABBITMQ_VERSION,
            "policies": policies,
            "queues": queues,
            "exchanges": exchanges,
            "bindings": bindings,
            "parameters": parameters,
        });
        if only_vhost.is_none() {
            out["users"] = Value::Array(
                self.users()
                    .into_iter()
                    .map(|u| json!({"name": u.name, "password_hash": u.password_hash, "hashing_algorithm": u.hashing_algorithm, "tags": u.tags, "limits": u.limits}))
                    .collect(),
            );
            out["vhosts"] = Value::Array(
                self.vhost_infos()
                    .into_iter()
                    .map(|(i, _)| json!({"name": i.name, "description": i.description, "tags": i.tags, "default_queue_type": i.default_queue_type, "metadata": {"description": i.description, "tags": i.tags, "default_queue_type": i.default_queue_type}, "limits": i.limits}))
                    .collect(),
            );
            out["permissions"] = Value::Array(
                self.permissions().into_iter().map(|(vh, u, p)| json!({"user": u, "vhost": vh, "configure": p.configure, "write": p.write, "read": p.read})).collect(),
            );
            out["topic_permissions"] = Value::Array(
                self.topic_permissions()
                    .into_iter()
                    .map(|(vh, u, p)| json!({"user": u, "vhost": vh, "exchange": p.exchange, "write": p.write, "read": p.read}))
                    .collect(),
            );
            out["global_parameters"] = Value::Array(self.global_parameters().into_iter().map(|(n, v)| json!({"name": n, "value": v})).collect());
        }
        Ok(out)
    }

    /// Import definitions exported from RabbitMQ (or roll). Existing objects are kept;
    /// equivalent redeclarations are no-ops. See [`Broker::import_definitions_with`].
    pub async fn import_definitions(self: &Arc<Self>, defs: &Value, only_vhost: Option<&str>) -> Result<ImportReport> {
        self.import_definitions_with(defs, only_vhost, &ImportOptions::default()).await
    }

    /// Import definitions, skipping what roll can't take instead of stopping partway: invalid
    /// or unknown policy settings, patterns the `regex` crate can't compile, objects the broker
    /// rejects (and bindings to them). Classic-mirroring keys (`ha-*`) and
    /// `queue-master-locator` are dropped from policies, which RabbitMQ 4 no longer has. Every
    /// skipped or changed item is in the report. Only metadata-store failures abort.
    pub async fn import_definitions_with(self: &Arc<Self>, defs: &Value, only_vhost: Option<&str>, opts: &ImportOptions) -> Result<ImportReport> {
        // (Nothing is put into a vhost that can't be made.)
        let refused = |name: &str| vhost::reads_like_an_id(name) && !self.vhost_exists(name);
        if let Some(vh) = only_vhost.filter(|vh| refused(vh)) {
            return Err(AmqpError::precondition(format!("vhost name '{vh}' begins with 'vh_', as the ids of vhosts do")));
        }
        // (What's in a vhost may name it by its id.)
        let of_refused = |v: &Value| only_vhost.is_none() && v["vhost"].as_str().is_some_and(|name| refused(name) && self.find_vhost(name).is_none());
        let arr = |k: &str| -> Vec<Value> { defs.get(k).and_then(|v| v.as_array()).into_iter().flatten().filter(|v| !of_refused(v)).cloned().collect() };
        let vh_of = |v: &Value| only_vhost.map(String::from).unwrap_or_else(|| v["vhost"].as_str().unwrap_or("/").to_string());
        let ie = |e: anyhow::Error| AmqpError::internal(format!("{e:#}"));
        let mut report = ImportReport::default();
        let invalid_re = |re: &str| crate::auth::check_pattern(re).err().map(|e| format!("pattern '{}' isn't supported: {}", crate::auth::shown(re), last_line(&e.to_string())));
        for u in arr("users") {
            let name = u["name"].as_str().unwrap_or_default().to_string();
            if name.is_empty() {
                report.skip("user", None, "", "the user has no name");
                continue;
            }
            let tags = match &u["tags"] {
                Value::Array(a) => a.iter().filter_map(|t| t.as_str().map(String::from)).collect(),
                Value::String(s) => s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
                _ => vec![],
            };
            let user = match u.get("password") {
                Some(Value::String(p)) => User::new(&name, p, tags),
                _ => User {
                    name: name.clone(),
                    password_hash: u["password_hash"].as_str().unwrap_or_default().into(),
                    hashing_algorithm: u["hashing_algorithm"].as_str().unwrap_or("rabbit_password_hashing_sha256").into(),
                    tags,
                    limits: serde_json::from_value(u["limits"].clone()).unwrap_or_default(),
                },
            };
            self.put_user(user).await.map_err(ie)?;
        }
        // What's in the file goes into the vhosts that were there when it came, or that it makes, and not into the next ones of their names.
        let mut vhosts: HashMap<String, Of> = self.vhost_infos().into_iter().map(|(i, _)| (i.name.clone(), Of { vhost: i.name, id: i.id })).collect();
        let by_id: Vec<_> = vhosts.values().filter_map(|of| Some((of.id.clone()?, of.clone()))).collect();
        vhosts.extend(by_id);
        for v in arr("vhosts") {
            let name = v["name"].as_str().unwrap_or("/").to_string();
            if refused(&name) {
                report.skip("vhost", None, &name, "a vhost's name can't begin with 'vh_', as the ids of vhosts do; what's in it is left out too");
                continue;
            }
            let md = v.get("metadata").cloned().unwrap_or(Value::Null);
            let info = VHostInfo {
                name: name.clone(),
                description: v["description"].as_str().or(md["description"].as_str()).unwrap_or("").into(),
                tags: serde_json::from_value(v.get("tags").cloned().or(md.get("tags").cloned()).unwrap_or(Value::Null)).unwrap_or_default(),
                default_queue_type: v["default_queue_type"].as_str().or(md["default_queue_type"].as_str()).map(String::from),
                tracing: false,
                limits: v.get("limits").and_then(|l| serde_json::from_value(l.clone()).ok()).unwrap_or_default(),
                ..Default::default()
            };
            let made = self.create_vhost(info).await?;
            vhosts.insert(name, made.of());
        }
        if let Some(vh) = only_vhost
            && !self.vhost_exists(vh)
        {
            let made = self.create_vhost(VHostInfo { name: vh.into(), ..Default::default() }).await?;
            vhosts.insert(vh.into(), made.of());
        }
        let no_vhost = |vhost: &str| format!("no vhost '{vhost}'");
        let whose = |vhost: &str| vhosts.get(vhost).ok_or_else(|| AmqpError::not_found(format!("vhost '{vhost}'")));
        for p in arr("permissions") {
            let (vhost, user) = (vh_of(&p), p["user"].as_str().unwrap_or_default().to_string());
            let perm = Permission {
                configure: p["configure"].as_str().unwrap_or("").into(),
                write: p["write"].as_str().unwrap_or("").into(),
                read: p["read"].as_str().unwrap_or("").into(),
            };
            let bad = [&perm.configure, &perm.write, &perm.read].into_iter().find_map(|re| invalid_re(re));
            let reason = if self.user(&user).is_none() { Some(format!("no user '{user}'")) } else { bad };
            if let Some(reason) = reason {
                report.skip("permission", Some(&vhost), &user, reason);
                continue;
            }
            let r = async { self.set_permission(whose(&vhost)?, &user, perm).await }.await;
            report.took("permission", &vhost, &user, r)?;
        }
        for p in arr("topic_permissions") {
            let (vhost, user) = (vh_of(&p), p["user"].as_str().unwrap_or_default().to_string());
            let tp = TopicPermission {
                exchange: p["exchange"].as_str().unwrap_or_default().into(),
                write: p["write"].as_str().unwrap_or("").into(),
                read: p["read"].as_str().unwrap_or("").into(),
            };
            let bad = [&tp.write, &tp.read].into_iter().find_map(|re| invalid_re(re));
            let reason = if self.user(&user).is_none() { Some(format!("no user '{user}'")) } else { bad };
            if let Some(reason) = reason {
                report.skip("topic_permission", Some(&vhost), &format!("{user} on {}", tp.exchange), reason);
                continue;
            }
            let what = format!("{user} on {}", tp.exchange);
            let r = async { self.set_topic_permission(whose(&vhost)?, &user, tp).await }.await;
            report.took("topic_permission", &vhost, &what, r)?;
        }
        for p in arr("global_parameters") {
            self.put_global_parameter(p["name"].as_str().unwrap_or_default(), p["value"].clone()).await.map_err(ie)?;
        }
        for p in arr("parameters") {
            let (component, vhost, name) = (p["component"].as_str().unwrap_or_default(), vh_of(&p), p["name"].as_str().unwrap_or_default());
            if component.is_empty() || name.is_empty() {
                report.skip("parameter", Some(&vhost), &format!("{component}/{name}"), "a parameter needs a component and a name");
                continue;
            }
            if let Some(validate) = opts.validate_parameter
                && let Err(e) = validate(component, &p["value"])
            {
                report.skip("parameter", Some(&vhost), &format!("{component}/{name}"), e);
                continue;
            }
            let r = async { self.put_parameter(component, whose(&vhost)?, name, p["value"].clone()).await }.await;
            report.took("parameter", &vhost, &format!("{component}/{name}"), r)?;
        }
        for p in arr("policies") {
            let mut pol = Policy {
                vhost: vh_of(&p),
                name: p["name"].as_str().unwrap_or_default().into(),
                pattern: p["pattern"].as_str().unwrap_or_default().into(),
                apply_to: p["apply-to"].as_str().unwrap_or("all").into(),
                definition: p["definition"].clone(),
                priority: p["priority"].as_i64().unwrap_or(0),
            };
            let dropped = policy::strip_obsolete(&mut pol.definition);
            let why_dropped = || {
                format!(
                    "{} {} obsolete in RabbitMQ 4 (classic queue mirroring was removed; replicate with quorum queues)",
                    dropped.join(", "),
                    if dropped.len() == 1 { "is" } else { "are" }
                )
            };
            if !dropped.is_empty() && pol.definition.as_object().is_some_and(|o| o.is_empty()) {
                report.skip("policy", Some(&pol.vhost), &pol.name, format!("nothing left to import: {}", why_dropped()));
                continue;
            }
            let invalid = if pol.name.is_empty() {
                Some("the policy has no name".to_string())
            } else {
                policy::validate_definition(&pol.definition, false).err().map(|e| e.replace("Validation failed", "").trim().to_string()).or_else(|| invalid_re(&pol.pattern))
            };
            if let Some(reason) = invalid {
                report.skip("policy", Some(&pol.vhost), &pol.name, reason);
                continue;
            }
            let (vhost, name) = (pol.vhost.clone(), pol.name.clone());
            let r = async { self.put_policy(whose(&vhost)?, pol, false).await }.await;
            if r.is_ok() && !dropped.is_empty() {
                report.partial("policy", Some(&vhost), &name, format!("dropped {}", why_dropped()));
            }
            report.took("policy", &vhost, &name, r)?;
        }
        for x in arr("exchanges") {
            let name = x["name"].as_str().unwrap_or_default();
            if name.is_empty() || name.starts_with("amq.") {
                continue;
            }
            let vhost = vh_of(&x);
            let Some(vh) = self.open_the(vhosts.get(&vhost)).await else {
                report.skip("exchange", Some(&vhost), name, no_vhost(&vhost));
                continue;
            };
            let r = vh
                .declare_exchange(
                    name,
                    x["type"].as_str().unwrap_or("direct"),
                    x["durable"].as_bool().unwrap_or(true),
                    x["auto_delete"].as_bool().unwrap_or(false),
                    x["internal"].as_bool().unwrap_or(false),
                    FieldTable::from_json(&x["arguments"]),
                    false,
                )
                .await;
            match r {
                Ok(_) => {}
                Err(e) if e.code == INTERNAL_ERROR => return Err(e),
                Err(e) => report.skip("exchange", Some(&vhost), name, e.reply_text()),
            }
        }
        for q in arr("queues") {
            let name = q["name"].as_str().unwrap_or_default().to_string();
            let vhost = vh_of(&q);
            let Some(vh) = self.open_the(vhosts.get(&vhost)).await else {
                report.skip("queue", Some(&vhost), &name, no_vhost(&vhost));
                continue;
            };
            let r = vh
                .declare_queue(crate::vhost::DeclareQueue {
                    name: name.clone(),
                    durable: q["durable"].as_bool().unwrap_or(true),
                    exclusive_owner: None,
                    auto_delete: q["auto_delete"].as_bool().unwrap_or(false),
                    args: FieldTable::from_json(&q["arguments"]),
                    passive: false,
                })
                .await;
            match r {
                Ok(_) => {}
                Err(e) if e.code == INTERNAL_ERROR => return Err(e),
                Err(e) => report.skip("queue", Some(&vhost), &name, e.reply_text()),
            }
        }
        for b in arr("bindings") {
            let source = b["source"].as_str().unwrap_or_default();
            if source.is_empty() {
                continue;
            }
            let dname = b["destination"].as_str().unwrap_or_default();
            let rk = b["routing_key"].as_str().unwrap_or_default();
            let what = format!("{source} -> {dname} [{rk}]");
            let vhost = vh_of(&b);
            let Some(vh) = self.open_the(vhosts.get(&vhost)).await else {
                report.skip("binding", Some(&vhost), &what, no_vhost(&vhost));
                continue;
            };
            let dest = match b["destination_type"].as_str() {
                Some("exchange") => Dest { kind: DestKind::Exchange, name: dname.into() },
                _ => Dest { kind: DestKind::Queue, name: dname.into() },
            };
            match vh.bind(source, dest, rk, FieldTable::from_json(&b["arguments"]), None).await {
                Ok(()) => {}
                Err(e) if e.code == INTERNAL_ERROR => return Err(e),
                Err(e) => report.skip("binding", Some(&vhost), &what, e.reply_text()),
            }
        }
        if !report.skipped.is_empty() {
            warn!(skipped = report.skipped.len(), "definitions imported with items skipped or changed");
        }
        report.vhosts = vhosts;
        Ok(report)
    }
}

fn last_line(s: &str) -> &str {
    s.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or(s)
}

/// Something [`Broker::import_definitions`] left out or changed, and why.
#[derive(Clone, Debug, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Skipped {
    /// `user`, `vhost`, `permission`, `topic_permission`, `parameter`, `policy`, `exchange`, `queue`,
    /// `binding` (or, from migration, `shovel`).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vhost: Option<String>,
    pub name: String,
    pub reason: String,
    /// The item was imported, without what `reason` describes (e.g. obsolete policy keys).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// What an import skipped or changed.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ImportReport {
    /// The vhosts it found or made, by their names and by their ids.
    #[serde(skip)]
    pub vhosts: HashMap<String, Of>,
    pub skipped: Vec<Skipped>,
}

impl ImportReport {
    pub fn skip(&mut self, kind: &str, vhost: Option<&str>, name: &str, reason: impl Into<String>) {
        self.skipped.push(Skipped { kind: kind.into(), vhost: vhost.map(String::from), name: name.into(), reason: reason.into(), partial: false });
    }

    /// An item of a vhost was written, or refused and so left out. If the store failed, that's an error.
    fn took(&mut self, kind: &str, vhost: &str, name: &str, written: Result<()>) -> Result<()> {
        match written {
            Err(e) if e.code != INTERNAL_ERROR => self.skip(kind, Some(vhost), name, e.reply_text()),
            other => return other,
        }
        Ok(())
    }

    pub fn partial(&mut self, kind: &str, vhost: Option<&str>, name: &str, reason: impl Into<String>) {
        self.skipped.push(Skipped { kind: kind.into(), vhost: vhost.map(String::from), name: name.into(), reason: reason.into(), partial: true });
    }

    /// Items of `kind` left out entirely.
    pub fn count(&self, kind: &str) -> usize {
        self.skipped.iter().filter(|s| s.kind == kind && !s.partial).count()
    }
}

/// Checks a runtime parameter value (`component`, `value`).
pub type ParameterValidator = fn(&str, &Value) -> std::result::Result<(), String>;

/// Options for [`Broker::import_definitions_with`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ImportOptions {
    /// Checks runtime parameter values (`component`, `value`); invalid ones are skipped.
    pub validate_parameter: Option<ParameterValidator>,
}

// ── cluster ──

impl Broker {
    /// Run queues through a cluster placement (see [`crate::cluster`]). Set before serving.
    pub fn set_placement(&self, p: Arc<dyn crate::cluster::Placement>) {
        *self.placement.write() = Some(p);
    }

    pub fn placement(&self) -> Option<Arc<dyn crate::cluster::Placement>> {
        self.placement.read().clone()
    }

    /// Apply what other nodes changed (oldest first; the rows are read when it's done), and try again what failed
    /// earlier. Each vhost's changes are gone through by themselves: none waits for another's. This doesn't wait for any.
    pub fn take_changes(self: &Arc<Self>, new: Vec<Change>) {
        // Kept until it's applied: whoever does that here may be gone before it's through.
        for c in &new {
            self.picture.note(&c.kind, &c.key, c.version.max(0) as u64, false);
        }
        for of in self.picture.start_on() {
            tokio::spawn(Work { b: self.clone(), of, at: None, ended: false }.run());
        }
        self.picture.passed();
    }

    pub(crate) fn delayed_turn(&self, log: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.delayed_turns.lock();
        turns.retain(|_, t| Arc::strong_count(t) > 1);
        turns.entry(log.into()).or_default().clone()
    }

    /// [`Broker::take_changes`], and wait until each was tried.
    pub async fn apply_changes(self: &Arc<Self>, new: Vec<Change>) {
        self.take_changes(new);
        self.picture.at_rest(|w| w.is_empty()).await;
    }

    /// This node isn't in line with the metadata for this key: bring it there, for as long as it takes.
    pub(crate) fn learn_again(&self, kind: &str, key: String) {
        self.picture.miss(kind, &key, false);
        // In a cluster whoever follows the changes does.
        if self.placement().is_some() {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let Some(b) = me.upgrade().filter(|b| b.picture.has_missed()) else { return };
                b.apply_changes(Vec::new()).await;
            }
        });
    }

    /// Bring this node's in-memory state in line with the metadata store for one key, after
    /// another node changed it (the cluster change feed). Idempotent and order-insensitive:
    /// it reconciles against the store's current value, not the change itself. What it needs from
    /// the store it reads before it changes anything, so that it can fail and be repeated.
    pub async fn apply_change(self: &Arc<Self>, kind_name: &str, key: &str) -> anyhow::Result<()> {
        self.apply(kind_name, key, &mut Bindings::default()).await
    }

    async fn apply(self: &Arc<Self>, kind_name: &str, key: &str, bindings: &mut Bindings) -> anyhow::Result<()> {
        let parts = meta::split_key(key);
        let parts: Vec<&str> = parts.iter().map(|p| &**p).collect();
        let in_vhost = matches!(kind_name, kind::EXCHANGE | kind::QUEUE | kind::BINDING);
        if in_vhost
            && self.vhost(parts[0]).is_none()
            && let Some(changes) = self.waking.lock().get_mut(parts[0])
        {
            // It may have read this already, or not.
            changes.push((kind_name.into(), key.into()));
            return Ok(());
        }
        // Read under the lock its own declarations take: what's read is not older than they are.
        let vh = self.vhost(parts[0]).filter(|_| in_vhost);
        let _topo = match &vh {
            Some(vh) if kind_name == kind::QUEUE && parts.len() == 2 => Some(vh.topo_for(parts[1]).await),
            Some(vh) => Some(vh.topo.lock().await),
            None => None,
        };
        // (Whoever makes, wakes or suspends a vhost has it too: what's read here is not older than what they did.)
        let _waking = if kind_name == kind::VHOST { Some(self.wake_lock(key).await) } else { None };
        let mut current = self.picture.asks(self.meta.get(kind_name, key)).await?;
        if kind_name == kind::VHOST && current.as_ref().is_some_and(|v| v["id"].is_null()) {
            current = self.picture.asks(self.identified(key)).await?;
        }
        match kind_name {
            kind::VHOST => match current {
                Some(v) => {
                    let info: VHostInfo = serde_json::from_value(v)?;
                    let had = self.vhost_info(key);
                    if let Some(since) = info.deleting {
                        self.finish_deleting(key, since);
                    }
                    // (From none to an id it's still the same one.)
                    if had.as_ref().is_some_and(|had| had.id.is_none() || had.id == info.id) {
                        match self.vhost(key) {
                            Some(vh) => {
                                *vh.info.write() = info;
                                vh.refresh_limits();
                            }
                            None => _ = self.asleep.write().insert(key.into(), info),
                        }
                        return Ok(());
                    }
                    // One that's unfinished is nobody's yet, or not any more.
                    let unfinished = info.deleting.is_some();
                    let sleeps = unfinished || self.config.vhost_idle_suspend_ms > 0;
                    if had.is_some() {
                        self.replaced(key, sleeps).await?;
                    }
                    if unfinished {
                        return Ok(());
                    }
                    self.learn_rights(key).await?;
                    // This node may hear of the opening later than of what was made since: until it does the vhost would get what was
                    // kept under its name.
                    if self.opened.load(Ordering::Acquire) == 0 && info.made_by.as_deref() != Some(vhost::OPERATOR) {
                        self.learn_opened().await?;
                    }
                    if sleeps {
                        self.asleep.write().insert(key.into(), info);
                    } else {
                        let vh = VHost::new(Arc::downgrade(self), info);
                        self.recover_vhost(&vh).await?;
                        self.vhosts.write().insert(key.into(), vh);
                    }
                    self.emit(Event::VHostCreated { vhost: key.into() });
                }
                None => {
                    self.asleep.write().remove(key);
                    let removed = self.vhosts.write().remove(key);
                    if let Some(vh) = removed {
                        for c in self.connections().into_iter().filter(|c| c.vhost == key) {
                            c.request_close("vhost deleted");
                        }
                        let placement = self.placement();
                        for q in vh.queues() {
                            if let Some(p) = &placement {
                                p.forget(key, &q.meta.name);
                            }
                        }
                        vh.forget_delayed();
                        self.permissions.write().retain(|(v, _), _| v != key);
                        self.topic_permissions.write().retain(|(v, _), _| v != key);
                        self.policies.write().retain(|p| p.vhost != key);
                        self.operator_policies.write().retain(|p| p.vhost != key);
                        self.parameters.write().retain(|(_, v, _), _| v != key);
                        self.emit(Event::VHostDeleted { vhost: key.into() });
                    }
                }
            },
            kind::USER => match current {
                Some(v) => {
                    let u: User = serde_json::from_value(v)?;
                    self.users.write().insert(u.name.clone(), u);
                }
                None => {
                    self.users.write().remove(key);
                    self.close_deleted_user(key);
                }
            },
            kind::PERMISSION if parts.len() == 2 => {
                let k = (parts[0].to_string(), parts[1].to_string());
                match current {
                    Some(v) => {
                        self.permissions.write().insert(k, serde_json::from_value(v)?);
                    }
                    None => {
                        self.permissions.write().remove(&k);
                    }
                }
            }
            kind::TOPIC_PERMISSION if parts.len() == 2 => {
                let k = (parts[0].to_string(), parts[1].to_string());
                match current {
                    Some(v) => {
                        self.topic_permissions.write().insert(k, serde_json::from_value(v)?);
                    }
                    None => {
                        self.topic_permissions.write().remove(&k);
                    }
                }
            }
            kind::POLICY | kind::OPERATOR_POLICY if parts.len() == 2 => {
                let list = if kind_name == kind::POLICY { &self.policies } else { &self.operator_policies };
                {
                    let mut l = list.write();
                    l.retain(|p| !(p.vhost == parts[0] && p.name == parts[1]));
                    if let Some(v) = current {
                        l.push(serde_json::from_value(v)?);
                    }
                }
                if let Some(vh) = self.vhost(parts[0]) {
                    vh.apply_policies().await;
                }
                self.emit(Event::PoliciesChanged { vhost: parts[0].into() });
            }
            kind::PARAMETER if parts.len() == 3 => {
                let k = (parts[0].to_string(), parts[1].to_string(), parts[2].to_string());
                match current {
                    Some(v) => {
                        self.parameters.write().insert(k, v);
                    }
                    None => {
                        self.parameters.write().remove(&k);
                    }
                }
                self.emit(Event::ParameterChanged { component: parts[0].into(), vhost: parts[1].into(), name: parts[2].into() });
            }
            kind::GLOBAL_PARAMETER => match current {
                Some(v) => {
                    self.global_parameters.write().insert(key.into(), v);
                }
                None => {
                    self.global_parameters.write().remove(key);
                }
            },
            kind::EXCHANGE if parts.len() == 2 => {
                let Some(vh) = self.vhost(parts[0]) else { return Ok(()) };
                let name = parts[1];
                match current {
                    Some(v) => {
                        let args = FieldTable::from_json(&v["arguments"]);
                        let kind = ExchangeKind::parse(v["type"].as_str().unwrap_or("direct"), &args)?;
                        let delayed = matches!(kind, ExchangeKind::Delayed(_));
                        let generation = meta::generation_of(&v);
                        let bindings = bindings.of(self, &vh, |b| b.source == name).await?;
                        let other = vh.is_other_exchange(name, &kind, generation);
                        if vh.exchange(name).is_none() || other {
                            let auto_delete = v["auto_delete"].as_bool().unwrap_or(false);
                            let internal = v["internal"].as_bool().unwrap_or(false);
                            vh.restore_exchange(Exchange::new(name, kind, true, auto_delete, internal, args));
                        }
                        // Those that came while the exchange wasn't here had nothing to hold on to.
                        bindings.into_iter().for_each(|b| vh.restore_binding(b));
                        if delayed {
                            vh.start_delayed(name, true, generation);
                        } else if other {
                            vh.end_delayed(name);
                        }
                    }
                    None => vh.forget_exchange(name),
                }
            }
            kind::QUEUE if parts.len() == 2 => {
                let Some(vh) = self.vhost(parts[0]) else { return Ok(()) };
                let name = parts[1];
                match current {
                    Some(v) => {
                        // Bindings declared before the queue reached us.
                        let bindings = bindings.of(self, &vh, |b| b.dest == Dest::queue(name)).await?;
                        if let Some(q) = vh.queue(name).filter(|q| !q.is_deleted()) {
                            let named = meta::generation_of(&v);
                            let same = q.meta.generation == named || meta::same_queue(&self.picture.asks(self.meta.history(kind::QUEUE, key)).await?, &q.meta.generation);
                            if same {
                                bindings.into_iter().for_each(|b| vh.restore_binding(b));
                                // It keeps its handle, whoever runs it its log.
                                if q.meta.generation != named
                                    && let Some(p) = self.placement()
                                {
                                    p.renamed(parts[0], name, named);
                                }
                                return Ok(());
                            }
                            // Deleted and declared again elsewhere: replace our handle.
                            vh.forget_queue(name);
                        }
                        // One whose owner can't be reached yet holds nothing else up.
                        unopened::open(&vh, vhost::meta_of(&vh.name, &v), std::time::Duration::from_secs(1)).await;
                        bindings.into_iter().for_each(|b| vh.restore_binding(b));
                    }
                    None => {
                        if vh.forget_queue(name).is_some() {
                            if let Some(p) = self.placement() {
                                p.forget(parts[0], name);
                            }
                            self.emit(Event::QueueDeleted { vhost: parts[0].into(), name: name.into() });
                        }
                    }
                }
            }
            kind::BINDING if parts.len() == 6 => {
                let Some(vh) = self.vhost(parts[0]) else { return Ok(()) };
                let b = Binding {
                    source: parts[1].into(),
                    dest: if parts[2] == "e" { Dest::exchange(parts[3]) } else { Dest::queue(parts[3]) },
                    routing_key: parts[4].into(),
                    args: serde_json::from_str::<Value>(parts[5]).map(|v| FieldTable::from_json(&v)).unwrap_or_default(),
                };
                match current {
                    Some(_) => vh.restore_binding(b),
                    None => vh.forget_binding_local(&b),
                }
            }
            kind::VHOST_IDS => self.learn_opened().await?,
            _ => self.emit(Event::MetaChanged { kind: kind_name.to_string(), key: key.to_string() }),
        }
        Ok(())
    }
}

impl Broker {
    /// The vhost of this name isn't the one any more that this node has: let go of all there is of that one. `sleeps`: the next one won't
    /// be loaded now.
    async fn replaced(&self, name: &str, sleeps: bool) -> anyhow::Result<()> {
        // A queue that the new one has too takes over from the old one's as it's opened.
        let rows = if sleeps { Vec::new() } else { self.picture.asks(self.meta.list_vhost(kind::QUEUE, name)).await? };
        let stays = |queue: &str| rows.iter().any(|(key, _)| meta::split_key(key).get(1).is_some_and(|q| q == queue));
        self.asleep.write().remove(name);
        let had = self.vhosts.write().remove(name);
        let Some(vh) = had else { return Ok(()) };
        for c in self.connections().into_iter().filter(|c| c.vhost == name) {
            c.request_close("vhost deleted");
        }
        for q in vh.queues() {
            vh.forget_queue(&q.meta.name);
            if !stays(&q.meta.name)
                && let Some(p) = self.placement()
            {
                p.forget(name, &q.meta.name);
            }
        }
        vh.forget_delayed();
        self.emit(Event::VHostDeleted { vhost: name.into() });
        Ok(())
    }

    /// Who may do what in a vhost, and its policies and parameters, as they're stored now, in place of what this node had for one of that
    /// name. (Each row's change comes too, but maybe only after others: until then the last one's users could use this one.)
    async fn learn_rights(&self, vhost: &str) -> anyhow::Result<()> {
        let m = &self.meta;
        let rows = async |k: &'static str| self.picture.asks(m.list_vhost(k, vhost)).await;
        let of_user = |key: &str| meta::split_key(key).get(1).map(|u| (vhost.to_string(), u.to_string()));
        let mut permissions = Vec::new();
        for (key, v) in rows(kind::PERMISSION).await? {
            permissions.extend(of_user(&key).map(|of| anyhow::Ok((of, serde_json::from_value(v)?))).transpose()?);
        }
        let mut topics = Vec::new();
        for (key, v) in rows(kind::TOPIC_PERMISSION).await? {
            topics.extend(of_user(&key).map(|of| anyhow::Ok((of, serde_json::from_value(v)?))).transpose()?);
        }
        let policies = async |k| rows(k).await?.into_iter().map(|(_, v)| Ok(serde_json::from_value(v)?)).collect::<anyhow::Result<Vec<Policy>>>();
        let (users, operators) = (policies(kind::POLICY).await?, policies(kind::OPERATOR_POLICY).await?);
        let all = self.picture.asks(m.list(kind::PARAMETER)).await?;
        let parameters = all.into_iter().filter_map(|(key, v)| match &meta::split_key(&key)[..] {
            [component, of, name] if of == vhost => Some(((component.to_string(), of.to_string(), name.to_string()), v)),
            _ => None,
        });
        {
            let mut all = self.permissions.write();
            all.retain(|(v, _), _| v != vhost);
            all.extend(permissions);
        }
        {
            let mut all = self.topic_permissions.write();
            all.retain(|(v, _), _| v != vhost);
            all.extend(topics);
        }
        {
            let mut all = self.parameters.write();
            all.retain(|(_, v, _), _| v != vhost);
            all.extend(parameters);
        }
        for (all, new) in [(&self.policies, users), (&self.operator_policies, operators)] {
            let mut all = all.write();
            all.retain(|p| p.vhost != vhost);
            all.extend(new);
        }
        Ok(())
    }
}

fn being_deleted(vhost: &str) -> AmqpError {
    AmqpError::locked(format!("vhost '{vhost}' is being deleted"))
}

/// The bindings of vhosts, each vhost's read once: a node that hears of many queues would read them
/// all for every one otherwise. A binding made since comes with its own change.
#[derive(Default)]
pub(crate) struct Bindings(HashMap<String, Vec<Binding>>, bool);

impl Bindings {
    pub(crate) async fn of(&mut self, b: &Broker, vh: &VHost, which: impl Fn(&Binding) -> bool) -> anyhow::Result<Vec<Binding>> {
        if !self.0.contains_key(&vh.name) {
            let rows = b.meta.list_vhost(kind::BINDING, &vh.name);
            let rows = if self.1 { b.picture.asks(rows).await? } else { rows.await? };
            self.0.insert(vh.name.clone(), rows.iter().map(|(_, b)| binding_from_json(b)).collect());
        }
        Ok(self.0[&vh.name].iter().filter(|b| which(b)).cloned().collect())
    }
}

fn binding_from_json(v: &Value) -> Binding {
    let dest_name = v["destination"].as_str().unwrap_or_default();
    Binding {
        source: v["source"].as_str().unwrap_or_default().into(),
        dest: if v["destination_type"] == "exchange" { Dest::exchange(dest_name) } else { Dest::queue(dest_name) },
        routing_key: v["routing_key"].as_str().unwrap_or_default().into(),
        args: FieldTable::from_json(&v["arguments"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::MemStore;
    use crate::meta::MemMeta;

    #[tokio::test]
    async fn quiet_brokers_park_background_loops_until_a_client_comes() {
        let b = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
        assert!(b.is_quiet(), "no clients, no requests");
        let weak = Arc::downgrade(&b);
        let parked = tokio::spawn(async move { Broker::wait_while_quiet(&weak).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!parked.is_finished(), "parked while quiet");

        let guard = b.awake_guard();
        assert!(tokio::time::timeout(std::time::Duration::from_secs(1), parked).await.unwrap().unwrap(), "a guard wakes it");
        assert!(!b.is_quiet());
        drop(guard);
        assert!(b.is_quiet());

        b.note_request();
        assert!(!b.is_quiet(), "requests keep it awake for a while");
        b.last_request_ms.store(0, Ordering::Relaxed);
        assert!(b.is_quiet());

        // The broker going away releases parked loops.
        let weak = Arc::downgrade(&b);
        let parked = tokio::spawn(async move { Broker::wait_while_quiet(&weak).await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(b);
        assert!(!tokio::time::timeout(std::time::Duration::from_secs(1), parked).await.unwrap().unwrap());
    }

    #[tokio::test]
    async fn a_vhost_over_its_publish_budget_waits_and_its_neighbours_do_not() {
        let config = BrokerConfig { vhost_publish_rate: 100, ..BrokerConfig::default() };
        let b = Broker::start(config, MemMeta::new(), MemStore::new()).await.unwrap();
        let busy = b.create_vhost(VHostInfo { name: "busy".into(), ..Default::default() }).await.unwrap();
        let quiet = b.create_vhost(VHostInfo { name: "quiet".into(), ..Default::default() }).await.unwrap();
        let free = b.create_vhost(VHostInfo { name: "free".into(), ..Default::default() }).await.unwrap();
        b.change_vhost_limits(&free.of(), |l| _ = l.insert("max-publish-rate".to_string(), -1)).await.unwrap();
        let publish = |vh: Arc<VHost>, n: usize| async move {
            let t = std::time::Instant::now();
            for _ in 0..n {
                vh.publish("amq.direct", crate::message::Message::new("amq.direct", "k", Default::default(), bytes::Bytes::from_static(b"x")), None).await.unwrap();
            }
            t.elapsed()
        };
        // A second's worth goes straight through, then the bucket pays out 100/s.
        let (busy_took, quiet_took) = tokio::join!(publish(busy.clone(), 150), publish(quiet.clone(), 50));
        assert!(busy_took >= std::time::Duration::from_millis(400), "{busy_took:?}");
        assert!(quiet_took < std::time::Duration::from_millis(100), "{quiet_took:?}");
        assert!(busy.stats.throttled_ms.load(Ordering::Relaxed) > 0);
        assert!(publish(free, 1000).await < std::time::Duration::from_millis(500), "a negative limit lifts the default");
    }

    /// Every log open takes a storage round trip.
    struct SlowLogs(Arc<MemStore>);

    #[async_trait::async_trait]
    impl LogStore for SlowLogs {
        async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn crate::log::Log>> {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            self.0.open(key, epoch).await
        }
        fn describe(&self) -> String {
            "slow".into()
        }
    }

    #[tokio::test]
    async fn sleeping_vhosts_wake_in_about_one_log_open_and_independently() {
        let config = BrokerConfig { vhost_idle_suspend_ms: 1, ..BrokerConfig::default() };
        let b = Broker::start(config, MemMeta::new(), Arc::new(SlowLogs(MemStore::new()))).await.unwrap();
        for (t, n) in [("a", 64), ("b", 64), ("c", 1)] {
            let vh = b.create_vhost(VHostInfo { name: t.into(), ..Default::default() }).await.unwrap();
            for i in 0..n {
                let d = crate::vhost::DeclareQueue { name: format!("q{i}"), durable: true, exclusive_owner: None, auto_delete: false, args: FieldTable::new(), passive: false };
                vh.declare_queue(d).await.unwrap();
            }
            assert!(b.suspend_vhost(t).await);
        }
        let t = std::time::Instant::now();
        let (a, bb) = tokio::join!(b.open_vhost("a"), b.open_vhost("b"));
        let took = t.elapsed();
        assert_eq!(a.unwrap().queue_count(), 64);
        assert_eq!(bb.unwrap().queue_count(), 64);
        // One queue at a time, one vhost at a time: 2 × 64 × 20 ms.
        assert!(took < std::time::Duration::from_millis(800), "{took:?}");
        assert!(b.is_asleep("c"));
    }

    #[tokio::test]
    async fn import_skips_what_it_cannot_take_and_keeps_going() {
        let b = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
        let defs = json!({
            "users": [{"name": "app", "password_hash": "", "tags": ""}],
            "vhosts": [{"name": "/"}],
            "permissions": [
                {"user": "app", "vhost": "/", "configure": "(?!amq\\.).*", "write": ".*", "read": ".*"},
                {"user": "ghost", "vhost": "/", "configure": ".*", "write": ".*", "read": ".*"},
                {"user": "app", "vhost": "/", "configure": "", "write": ".*", "read": ".*"},
            ],
            "policies": [
                {"vhost": "/", "name": "ha-all", "pattern": ".*", "apply-to": "queues", "definition": {"ha-mode": "all", "ha-sync-mode": "automatic"}, "priority": 0},
                {"vhost": "/", "name": "mirrored-ttl", "pattern": "^orders", "apply-to": "queues", "definition": {"ha-mode": "exactly", "ha-params": 2, "ha-sync-batch-size": 5, "queue-master-locator": "min-masters", "message-ttl": 60000}, "priority": 1},
                {"vhost": "/", "name": "lookahead", "pattern": "^(?!amq\\.).*", "apply-to": "all", "definition": {"max-length": 10}, "priority": 0},
                {"vhost": "/", "name": "plugin", "pattern": ".*", "apply-to": "all", "definition": {"some-plugin-key": 1}, "priority": 0},
                {"vhost": "/", "name": "tries-on", "pattern": "^jobs", "apply-to": "quorum_queues", "definition": {"delivery-limit": -1, "dead-letter-exchange": "dlx"}, "priority": 0},
            ],
            "exchanges": [
                {"vhost": "/", "name": "orders.x", "type": "topic", "durable": true, "auto_delete": false, "internal": false, "arguments": {}},
                {"vhost": "/", "name": "weird.x", "type": "x-no-such-type", "durable": true, "auto_delete": false, "internal": false, "arguments": {}},
            ],
            "queues": [{"vhost": "/", "name": "orders", "durable": true, "auto_delete": false, "arguments": {}}],
            "bindings": [
                {"vhost": "/", "source": "weird.x", "destination": "orders", "destination_type": "queue", "routing_key": "k", "arguments": {}},
                {"vhost": "/", "source": "orders.x", "destination": "orders", "destination_type": "queue", "routing_key": "order.#", "arguments": {}},
            ],
        });
        let report = b.import_definitions(&defs, None).await.expect("import keeps going");
        let find = |kind: &str, name: &str| report.skipped.iter().find(|s| s.kind == kind && s.name == name).cloned();

        // Obsolete keys are dropped; a policy with nothing else is skipped, others are kept.
        let ha = find("policy", "ha-all").expect("mirroring-only policy skipped");
        assert!(!ha.partial && ha.reason.contains("ha-mode") && ha.reason.contains("RabbitMQ 4"), "{ha:?}");
        let ttl = find("policy", "mirrored-ttl").expect("noted");
        assert!(ttl.partial && ttl.reason.contains("ha-sync-batch-size") && ttl.reason.contains("queue-master-locator"), "{ttl:?}");
        let kept = b.policies.read().iter().find(|p| p.name == "mirrored-ttl").cloned().expect("imported");
        assert_eq!(kept.definition, json!({"message-ttl": 60000}));
        assert!(find("policy", "lookahead").unwrap().reason.contains("look-around"));
        assert!(find("policy", "plugin").unwrap().reason.contains("some-plugin-key"));

        // Bad permissions are skipped; the valid one for the same user lands.
        assert_eq!(report.count("permission"), 2, "{:?}", report.skipped);
        assert_eq!(b.permissions().iter().find(|(v, u, _)| v == "/" && u == "app").map(|p| p.2.write.clone()), Some(".*".into()));

        // The bad exchange and its binding are skipped; everything else is in.
        assert!(find("exchange", "weird.x").is_some());
        assert!(find("binding", "weird.x -> orders [k]").is_some());
        let vh = b.vhost("/").unwrap();
        assert!(vh.exchange("orders.x").is_some() && vh.queue("orders").is_some());
        assert!(vh.exchange("orders.x").unwrap().bindings().iter().any(|x| x.routing_key == "order.#"));
        assert_eq!(report.skipped.len(), 8, "{:#?}", report.skipped);
        assert!(b.policies.read().iter().any(|p| p.name == "tries-on" && p.definition == json!({"delivery-limit": -1, "dead-letter-exchange": "dlx"})));

        // Parameters can be validated by the caller.
        let defs = json!({"parameters": [
            {"component": "shovel", "vhost": "/", "name": "bad", "value": {}},
            {"component": "shovel", "vhost": "/", "name": "good", "value": {"ok": true}},
        ]});
        let opts = ImportOptions { validate_parameter: Some(|_, v| if v["ok"] == true { Ok(()) } else { Err("not ok".into()) }) };
        let report = b.import_definitions_with(&defs, None, &opts).await.unwrap();
        assert_eq!(report.skipped.len(), 1);
        assert_eq!((report.skipped[0].name.as_str(), report.skipped[0].reason.as_str()), ("shovel/bad", "not ok"));
        assert!(b.parameter("shovel", "/", "good").is_some() && b.parameter("shovel", "/", "bad").is_none());
    }
}
