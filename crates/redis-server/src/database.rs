//! A database: one tenant's keyspace, split into shards that each run their own engine.
//!
//! Shards give a database multi-core parallelism (keys are routed by hash slot, like Redis
//! Cluster) and are the unit that moves between nodes when a database scales out.
//!
//! Every engine access goes through [`Database::engine`]. When the guard drops, the effects the
//! commands produced are encoded as a RESP command stream (with `SELECT` when the logical db
//! changes, like Redis' replication stream) and handed to the [`Feed`]'s subscribers: the
//! durable log and replicas. Holding the engine lock while publishing keeps the stream in
//! execution order.

use crate::repl::Backlog;
use bytes::{Bytes, BytesMut};
use parking_lot::{Mutex, MutexGuard, RwLock};
use redis_engine::acl::Acl;
use redis_engine::commands::scripting::ScriptCtl;
use redis_engine::{Client, Config, Effect, Engine, Hub, Reply};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;

/// How long a connection waits for a busy engine by yielding before it parks.
const YIELD_FOR: Duration = Duration::from_millis(5);

pub struct Shard {
    pub engine: Mutex<Engine>,
    /// The engine's running-script state, readable while a script holds the engine.
    pub scripts: Arc<ScriptCtl>,
    /// A CLIENT PAUSE (or failover's) may hold commands back: set by the guard that leaves one
    /// set, so a command can skip locking the engine to check when nothing is paused.
    pub paused: AtomicBool,
    /// Signalled as the engine lock is released, for connections waiting on it without
    /// blocking their thread.
    pub released: tokio::sync::Notify,
    /// What whoever has the engine next does first, for others ([`Database::when_free`]).
    later: Mutex<Vec<Later>>,
    any_later: AtomicBool,
    /// What's asked of it beside commands, as of the last time anybody let go or looked.
    maxclients: AtomicU64,
    memory: std::sync::atomic::AtomicUsize,
    keys: std::sync::atomic::AtomicUsize,
    /// Signalled when a script runs past `busy-reply-threshold`, or is debugged.
    pub told_busy: Arc<tokio::sync::Notify>,
}

impl Shard {
    /// A script runs past `busy-reply-threshold`, or somebody debugs one: who wants the engine isn't to wait for it.
    pub(crate) fn is_busy(&self) -> bool {
        self.scripts.busy.load(Ordering::SeqCst) || self.scripts.debugging.load(Ordering::SeqCst)
    }
}

/// So long SCRIPT KILL waits for the script's end at most.
const ENDS: Duration = Duration::from_millis(500);

type Later = Box<dyn FnOnce(&mut Engine) + Send>;

/// Receives the database's write stream.
pub trait FeedSink: Send + Sync {
    /// `chunk` is RESP-encoded commands; `end` is the replication offset after it.
    fn write(&self, chunk: &Bytes, end: u64);
}

#[derive(Default)]
pub struct Feed {
    /// Logical db of the last command in the stream (`u16::MAX`: none yet, emit `SELECT`).
    last_db: u16,
    /// Bytes of write stream produced since the database was created: the position durability,
    /// snapshots and the backlog's chunks use.
    pub offset: u64,
    /// Redis' `master_repl_offset`: it only follows the stream while a replication backlog
    /// exists (one past `offset - delta`); without one it stays put, but for one per propagated
    /// command while the write log is durable (the AOF's fsync tracking).
    pub repl: u64,
    /// A backlog is attached: `repl` follows `offset`, `delta` apart (below 0 after a copy of a
    /// primary that has written more than this stream has).
    pub attached: bool,
    pub delta: i64,
    /// The logical database a followed Redis primary's stream is in ([`Database::publish_bytes`]).
    followed_db: u16,
    /// The stream is a primary's, byte for byte: nothing of this server's own goes in, or its positions
    /// and data would no longer be that one's. Only [`Database::publish_bytes`] and
    /// [`Database::copied`] move it on.
    primarys: bool,
    sinks: Vec<(u64, Arc<dyn FeedSink>)>,
    next_sink: u64,
}

pub struct Database {
    pub id: String,
    /// How many logical databases it has.
    pub databases: usize,
    /// The core its connections and cron run on ([`crate::cores`]).
    pub home: usize,
    /// While its home core is saturated, its connections spread over this many more cores for
    /// their I/O (0: all on the home core).
    pub spread: std::sync::atomic::AtomicUsize,
    spreading: Mutex<Spreading>,
    pub shards: Vec<Shard>,
    pub hub: Arc<Hub>,
    pub feed: Mutex<Feed>,
    /// ACL users and log, shared by every shard's engine.
    pub acl: Arc<RwLock<Acl>>,
    /// Connections currently attached (for scale-to-zero decisions and metering).
    pub connections: AtomicU64,
    /// Unix ms of the last command (idle detection).
    pub last_active: AtomicU64,
    pub commands: AtomicU64,
    /// Bytes read from / written to clients (metering).
    pub net_in: AtomicU64,
    pub net_out: AtomicU64,
    /// Set when the database is being unloaded or moved: new commands get `LOADING`/`TRYAGAIN`.
    pub closed: AtomicBool,
    /// Durable (in object storage) stream offset, when the database is persisted.
    pub durability: Mutex<Option<Durability>>,
    /// Replies to writes wait until they are durable (zero acknowledged-write loss).
    pub sync_writes: AtomicBool,
    /// Replication backlog, when this database is a primary with replicas.
    pub backlog: Mutex<Option<Arc<Backlog>>>,
    /// Signalled to disconnect every client (delete, restore, move to another node).
    pub kicked: tokio::sync::Notify,
    pub evicting: AtomicBool,
    /// A gradual disconnect ([`Database::kick_gradually`]): when it started and how long it
    /// spreads over (0: everyone at once).
    pub kick_from_ms: AtomicU64,
    pub kick_spread_ms: AtomicU64,
    /// Connection-level counters for INFO.
    pub io: IoStats,
    /// Replication id of this database's write stream (INFO `master_replid`), and the previous
    /// one with the offset it is valid up to (`master_replid2`, `second_repl_offset`).
    pub replid: Mutex<String>,
    pub replid2: Mutex<Option<(String, u64)>>,
    /// The primary this database follows, when it is a replica.
    pub upstream: Mutex<Option<Upstream>>,
    /// Held while a backlog is attached: there's one.
    pub(crate) attaching: Mutex<()>,
    /// Held while whom it follows changes, and is stored ([`crate::repl::psync::switch`]): when that was
    /// last asked for.
    pub following: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    /// Who waits with a command that leaves the core's thread.
    pub long: crate::long::Line,
    /// The node's room for copies of primaries, if they take turns there.
    pub copies: std::sync::OnceLock<Arc<crate::copies::Copies>>,
    /// A FAILOVER under way (`server.failover_state`).
    pub failover: Mutex<Option<Failover>>,
    /// Signalled when the replication history changes (REPLICAOF): Redis replicas reconnect.
    pub replicas_reset: tokio::sync::Notify,
    /// A SHUTDOWN waiting for replicas to catch up: SHUTDOWN ABORT signals it.
    pub shutdown: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The cron sleeps while nothing can observe the database (no clients, replicas or timed
    /// work); a connection or any use of the engine wakes it.
    pub cron_parked: AtomicBool,
    /// Unix ms of the last connection.
    pub last_connect: AtomicU64,
    pub cron_wake: Arc<tokio::sync::Notify>,
}

/// FAILOVER's state: waiting for a replica to catch up, or handing over to `target`.
#[derive(Clone, Debug, Default)]
pub struct Failover {
    pub in_progress: bool,
    pub target: Option<(String, u16)>,
    /// Unix ms when it times out (0: never).
    pub end_ms: i64,
    pub force: bool,
    /// The port we announce to the target once we follow it (`REPLCONF listening-port`).
    pub listening_port: u16,
}

/// The primary a replica database follows.
#[derive(Clone)]
pub struct Upstream {
    pub host: String,
    pub port: u16,
    pub follower: std::sync::Weak<crate::repl::Follower>,
    /// Set up with REPLICAOF (Redis' protocol) rather than by the platform.
    pub user: bool,
}

/// A random 40-character replication id.
pub fn new_replid() -> String {
    let mut rng = redis_engine::util::Rng::new();
    (0..40).map(|_| char::from_digit((rng.next_u64() % 16) as u32, 16).unwrap()).collect()
}

/// Connection-level counters (INFO stats and threads).
#[derive(Default)]
pub struct IoStats {
    /// Connections that attached to the database (`total_connections_received`).
    pub accepted: AtomicU64,
    /// Connections attached right now, and the ones turned away by `maxclients`.
    pub clients: AtomicU64,
    pub rejected: AtomicU64,
    pub reads: AtomicU64,
    pub writes: AtomicU64,
    /// Reads that parsed commands.
    pub events: AtomicU64,
    /// Replication stream bytes received (replica) and sent (primary).
    pub repl_in: AtomicU64,
    pub repl_out: AtomicU64,
    /// Full and partial resynchronizations served (INFO `sync_*`).
    pub sync_full: AtomicU64,
    pub sync_partial_ok: AtomicU64,
    pub sync_partial_err: AtomicU64,
    /// Replicas attached with Redis' protocol (they get PINGs in the stream).
    pub redis_replicas: AtomicU64,
}

/// INFO's view of the server around an engine.
struct DbHost(std::sync::Weak<Database>);

impl redis_engine::commands::info::Host for DbHost {
    fn counters(&self) -> redis_engine::commands::info::Counters {
        let Some(db) = self.0.upgrade() else { return Default::default() };
        let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
        redis_engine::commands::info::Counters {
            connections: l(&db.io.accepted),
            net_in: l(&db.net_in),
            net_out: l(&db.net_out),
            net_repl_in: l(&db.io.repl_in),
            net_repl_out: l(&db.io.repl_out),
            reads: l(&db.io.reads),
            writes: l(&db.io.writes),
            processing_events: l(&db.io.events),
            rejected_connections: l(&db.io.rejected),
            sync_full: l(&db.io.sync_full),
            sync_partial_ok: l(&db.io.sync_partial_ok),
            sync_partial_err: l(&db.io.sync_partial_err),
        }
    }

    fn replication(&self) -> redis_engine::commands::info::Replication {
        use redis_engine::commands::info::{MasterInfo, ReplicaInfo, Replication};
        let Some(db) = self.0.upgrade() else { return Default::default() };
        let mut r = Replication { replid: db.replid.lock().clone(), offset: db.repl_offset(), ..Default::default() };
        r.failover_state = match &*db.failover.lock() {
            None => "no-failover",
            Some(f) if f.in_progress => "failover-in-progress",
            Some(_) => "waiting-for-sync",
        };
        r.replid2 = db.replid2.lock().clone();
        let backlog = db.backlog.lock().clone();
        if let Some(b) = backlog {
            let (start, end) = b.range();
            r.backlog = Some((b.cap as u64, db.stream_to_repl(start) + 1, end - start));
            let now = redis_engine::util::now_ms();
            let acks = b.acks.lock().clone();
            for (id, (addr, at)) in b.peers.lock().iter() {
                r.replicas.push(ReplicaInfo {
                    ip: addr.ip().to_string(),
                    port: addr.port(),
                    offset: acks.get(id).copied().unwrap_or(0),
                    lag: (now - *at).max(0) / 1000,
                });
            }
        }
        if let Some(u) = db.upstream.lock().clone()
            && let Some(f) = u.follower.upgrade()
        {
            let now = redis_engine::util::now_ms();
            let last = f.last_contact.load(Ordering::Relaxed) as i64;
            let changed = (f.link_changed.load(Ordering::Relaxed) / 1000) as i64;
            let up = f.connected.load(Ordering::Relaxed);
            r.master = Some(MasterInfo {
                host: u.host.clone(),
                port: u.port,
                state: f.state(),
                sync_in_progress: f.syncing.load(Ordering::Relaxed),
                managed: !u.user,
                link_up: up,
                last_io: if last > 0 { (now - last) / 1000 } else { -1 },
                offset: f.applied(),
                down_since: if up { 0 } else { changed },
                up_since: if up { changed } else { 0 },
                refused: f.refused.lock().clone(),
                waits: f.waits.load(Ordering::Relaxed),
            });
        }
        r
    }

    fn aof_enabled(&self) -> bool {
        self.0.upgrade().is_some_and(|db| db.durability.lock().is_some())
    }
}

#[derive(Clone)]
pub struct Durability {
    pub durable: watch::Receiver<u64>,
    /// Ask for an early flush.
    pub kick: Arc<dyn Fn() + Send + Sync>,
    /// Who stores it, for as long as it does ([`crate::persist::Shipper::replace`]).
    pub shipper: std::sync::Weak<crate::persist::Shipper>,
    pub(crate) stay: std::sync::Weak<()>,
}

impl Durability {
    /// Wait until `offset` is durable, up to `timeout` (`None`: forever). Returns whether it is.
    pub async fn wait(&self, offset: u64, timeout: Option<Duration>) -> bool {
        let mut rx = self.durable.clone();
        if *rx.borrow() >= offset {
            return true;
        }
        (self.kick)();
        let fut = rx.wait_for(|d| *d >= offset);
        match timeout {
            Some(t) => matches!(tokio::time::timeout(t, fut).await, Ok(Ok(_))),
            None => fut.await.is_ok(),
        }
    }
}

impl Database {
    /// After a write: wait until the stream is stored up to `until`, if the database keeps its writes before they're answered
    /// (`sync_writes`). False: it never will be as far as this node knows, and nothing of it may be told as done.
    ///
    /// A database that closes here has nobody any more who stores it: what was written by then may have got there or not. (Where nobody ever
    /// does, on a node without storage, there's nothing to wait for.)
    pub async fn kept(&self, until: u64) -> bool {
        if !self.sync_writes.load(Ordering::Relaxed) {
            return true;
        }
        let durability = self.durability.lock().clone();
        match durability {
            Some(d) => d.wait(until, None).await,
            None => !self.closed.load(Ordering::SeqCst),
        }
    }
}

/// Exclusive access to a shard's engine. Publishes the effects of whatever ran when dropped.
pub struct EngineGuard<'a> {
    db: &'a Database,
    shard: usize,
    eng: std::mem::ManuallyDrop<MutexGuard<'a, Engine>>,
    /// When the lock was taken and the command count then (INFO's event-loop cycles).
    since: u64,
    commands: u64,
}

impl<'a> EngineGuard<'a> {
    fn new(db: &'a Database, shard: usize, mut eng: MutexGuard<'a, Engine>) -> Self {
        let own = &db.shards[shard];
        if own.any_later.load(Ordering::SeqCst) && own.any_later.swap(false, Ordering::SeqCst) {
            let work = std::mem::take(&mut *own.later.lock());
            work.into_iter().for_each(|f| f(&mut eng));
        }
        let commands = eng.stats.commands;
        Self { db, shard, eng: std::mem::ManuallyDrop::new(eng), since: redis_engine::util::mono_us(), commands }
    }

    /// Whether anything was written with it.
    pub fn wrote(&self) -> bool {
        !self.eng.effects.is_empty()
    }
}

impl Deref for EngineGuard<'_> {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        &self.eng
    }
}

impl DerefMut for EngineGuard<'_> {
    fn deref_mut(&mut self) -> &mut Engine {
        &mut self.eng
    }
}

impl Drop for EngineGuard<'_> {
    fn drop(&mut self) {
        self.eng.before_sleep();
        let paused = self.eng.clients.pause.is_some() || self.eng.clients.failover_pause;
        self.db.shards[self.shard].paused.store(paused, Ordering::SeqCst);
        let cmds = self.eng.stats.commands.saturating_sub(self.commands);
        self.eng.cycle_done(cmds, redis_engine::util::mono_us().saturating_sub(self.since));
        if !self.eng.effects.is_empty() {
            // Published in place: the list keeps its allocation for the next batch.
            self.db.publish(&self.eng.effects);
            self.eng.recycle_effects();
        }
        let shard = &self.db.shards[self.shard];
        shard.maxclients.store(self.eng.cfg.maxclients, Ordering::Relaxed);
        let most = self.eng.scripting.most_to_log();
        // Unlock first, then wake whoever waits for the engine.
        // SAFETY: `eng` is not used again; the field's own drop is skipped (ManuallyDrop).
        unsafe { std::mem::ManuallyDrop::drop(&mut self.eng) };
        // (After that: whoever adds something and finds the engine taken counts on this look.)
        self.db.do_later(self.shard);
        shard.released.notify_waiters();
        self.db.wake_cron();
        if let Some(bytes) = most {
            tracing::info!(db = self.db.id, mb = bytes >> 20, "a script had much memory in Lua");
        }
    }
}

impl Database {
    pub fn new(id: impl Into<String>, config: Config, shards: usize) -> Arc<Self> {
        redis_engine::util::set_memory_purge(crate::release_memory);
        let hub = Hub::new();
        let acl = Arc::new(RwLock::new(Acl::new()));
        let shards = (0..shards.max(1))
            .map(|i| {
                let mut e = Engine::new(config.clone(), hub.clone());
                e.shard = i as u16;
                e.acl = acl.clone();
                let scripts = e.scripting.ctl.clone();
                let told_busy = Arc::new(tokio::sync::Notify::new());
                let tell = told_busy.clone();
                let _ = scripts.on_busy.set(Box::new(move || tell.notify_waiters()));
                Shard {
                    engine: Mutex::new(e),
                    scripts,
                    paused: AtomicBool::new(false),
                    released: tokio::sync::Notify::new(),
                    later: Mutex::default(),
                    any_later: AtomicBool::new(false),
                    maxclients: AtomicU64::new(config.maxclients),
                    memory: Default::default(),
                    keys: Default::default(),
                    told_busy,
                }
            })
            .collect();
        let replid = new_replid();
        let db = Arc::new(Self {
            id: id.into(),
            databases: config.databases,
            home: crate::cores::pool().assign(),
            spread: std::sync::atomic::AtomicUsize::new(0),
            spreading: Mutex::new(Spreading::default()),
            shards,
            hub,
            feed: Mutex::new(Feed { last_db: u16::MAX, ..Feed::default() }),
            acl,
            connections: AtomicU64::new(0),
            last_active: AtomicU64::new(redis_engine::util::now_ms() as u64),
            commands: AtomicU64::new(0),
            net_in: AtomicU64::new(0),
            net_out: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            durability: Mutex::new(None),
            sync_writes: AtomicBool::new(false),
            backlog: Mutex::new(None),
            kicked: tokio::sync::Notify::new(),
            evicting: AtomicBool::new(false),
            kick_from_ms: AtomicU64::new(0),
            kick_spread_ms: AtomicU64::new(0),
            io: IoStats::default(),
            replid: Mutex::new(replid),
            replid2: Mutex::new(None),
            upstream: Mutex::new(None),
            following: Default::default(),
            attaching: Mutex::new(()),
            long: Default::default(),
            copies: Default::default(),
            failover: Mutex::new(None),
            replicas_reset: tokio::sync::Notify::new(),
            shutdown: Mutex::new(None),
            cron_parked: AtomicBool::new(false),
            last_connect: AtomicU64::new(0),
            cron_wake: Arc::new(tokio::sync::Notify::new()),
        });
        let host: Arc<dyn redis_engine::commands::info::Host> = Arc::new(DbHost(Arc::downgrade(&db)));
        for s in &db.shards {
            s.engine.lock().host = Some(host.clone());
        }
        db
    }

    /// Close the database to new sessions and disconnect current clients. They reconnect and
    /// find the database wherever it is next (reloaded, restored, or on another node).
    pub fn close_and_kick(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.kick_spread_ms.store(0, Ordering::SeqCst);
        self.evicting.store(true, Ordering::SeqCst);
        self.kicked.notify_waiters();
    }

    /// Disconnect every client over `spread`, each at its own moment (by its id), so they don't
    /// all reconnect at once. Commands in flight finish and are answered first.
    pub fn kick_gradually(&self, spread: Duration) {
        self.kick_from_ms.store(redis_engine::util::now_ms() as u64, Ordering::SeqCst);
        self.kick_spread_ms.store(spread.as_millis() as u64, Ordering::SeqCst);
        self.evicting.store(true, Ordering::SeqCst);
        self.kicked.notify_waiters();
    }

    /// When (Unix ms) client `id` is to go, once clients are being disconnected: at once, or its
    /// moment of a gradual disconnect.
    pub fn kick_turn(&self, id: u64) -> i64 {
        let spread = self.kick_spread_ms.load(Ordering::SeqCst);
        if spread == 0 {
            return 0;
        }
        let at = (id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) % spread;
        (self.kick_from_ms.load(Ordering::SeqCst) + at) as i64
    }

    /// Until client `id` is to go because the database leaves ([`Database::kick_turn`]).
    pub async fn leaves(&self, id: u64) {
        // Register before checking the flag so a kick in between isn't missed.
        let kicked = self.kicked.notified();
        if !self.evicting.load(Ordering::SeqCst) {
            kicked.await;
        }
        // A gradual disconnect: this connection's moment.
        let wait = self.kick_turn(id) - redis_engine::util::now_ms();
        if wait > 0 {
            tokio::time::sleep(Duration::from_millis(wait as u64)).await;
        }
    }

    pub fn shard(&self, i: usize) -> &Shard {
        &self.shards[i]
    }

    /// Lock shard `i`'s engine, whatever that takes: a script may have it for as long as it likes. Not for a thread that others
    /// need, which is a core's and the process's: there it's [`Database::engine_async`], [`Database::aside`] or
    /// [`Database::when_free`].
    pub fn engine(&self, i: usize) -> EngineGuard<'_> {
        EngineGuard::new(self, i, self.locked(i))
    }

    fn locked(&self, i: usize) -> MutexGuard<'_, Engine> {
        self.shards[i].engine.try_lock().unwrap_or_else(|| {
            debug_assert!(crate::cores::current().is_none(), "a core's thread waits for a database");
            self.shards[i].engine.lock()
        })
    }

    /// `work` with shard `i`'s engine: now if nobody has it, else before anybody else does anything with it.
    pub fn when_free(&self, i: usize, work: impl FnOnce(&mut Engine) + Send + 'static) {
        if let Some(mut eng) = self.try_engine(i) {
            return work(&mut eng);
        }
        let shard = &self.shards[i];
        shard.later.lock().push(Box::new(work));
        shard.any_later.store(true, Ordering::SeqCst);
        // (What's read from here on is read after everybody can see that.)
        std::sync::atomic::fence(Ordering::SeqCst);
        // (It may have been let go of just before that.)
        self.do_later(i);
        // And should all else fail, the cron looks: it doesn't rest before that's done.
        self.wake_cron();
    }

    fn do_later(&self, i: usize) {
        while self.shards[i].any_later.load(Ordering::SeqCst) {
            // (Taking it does it. Whoever has it now looks as it lets go.)
            if self.try_engine(i).is_none() {
                return;
            }
        }
    }

    /// Client `id` left: nothing waits for its answers or watches keys for it any more.
    pub(crate) fn client_left(&self, id: u64) {
        for i in 0..self.shards.len() {
            self.when_free(i, move |eng| eng.remove_client(id));
        }
    }

    /// `maxclients`, without asking the engine.
    pub(crate) fn max_clients(&self) -> u64 {
        self.shards[0].maxclients.load(Ordering::Relaxed)
    }

    /// Lock shard `i`'s engine, unless a script holding it runs past `busy-reply-threshold`:
    /// then `None`, and the caller answers with [`Database::while_busy`].
    pub fn engine_unless_busy(&self, i: usize) -> Option<EngineGuard<'_>> {
        let shard = &self.shards[i];
        loop {
            if let Some(eng) = shard.engine.try_lock_for(std::time::Duration::from_millis(10)) {
                return Some(EngineGuard::new(self, i, eng));
            }
            if shard.scripts.busy.load(Ordering::SeqCst) || shard.scripts.debugging.load(Ordering::SeqCst) {
                return None;
            }
        }
    }

    /// [`Database::engine_unless_busy`] for a connection's task, without blocking its thread:
    /// while another holds the engine, a core thread's connection waits for its release (other
    /// connections and databases on the core go on meanwhile); on the multi-thread runtime it
    /// first yields to the worker's other connections for a moment (a batch elsewhere ends soon).
    pub async fn engine_unless_busy_async(&self, i: usize) -> Option<EngineGuard<'_>> {
        let shard = &self.shards[i];
        if let Some(eng) = shard.engine.try_lock() {
            return Some(EngineGuard::new(self, i, eng));
        }
        if crate::cores::current().is_none() {
            let start = redis_engine::util::mono_us();
            while redis_engine::util::mono_us().saturating_sub(start) < YIELD_FOR.as_micros() as u64 && !shard.is_busy() {
                tokio::task::yield_now().await;
                if let Some(eng) = shard.engine.try_lock() {
                    return Some(EngineGuard::new(self, i, eng));
                }
            }
        }
        // (Somebody may have had the lock itself for a moment, and told nobody. Many wait here for one script: not all of them every 10 ms.)
        let mut look = Duration::from_millis(10);
        loop {
            let (released, told) = (shard.released.notified(), shard.told_busy.notified());
            tokio::pin!(released, told);
            released.as_mut().enable();
            told.as_mut().enable();
            if let Some(eng) = shard.engine.try_lock() {
                return Some(EngineGuard::new(self, i, eng));
            }
            if shard.is_busy() {
                return None;
            }
            tokio::select! {
                () = released => {}
                () = told => {}
                () = tokio::time::sleep(look) => look = (look * 2).min(Duration::from_millis(320)),
            }
        }
    }

    /// Resolves while a script on shard `i` is busy, or debugged.
    pub async fn busy(&self, i: usize) {
        self.told(i, Shard::is_busy).await;
    }

    async fn told(&self, i: usize, what: impl Fn(&Shard) -> bool) {
        let shard = &self.shards[i];
        loop {
            let told = shard.told_busy.notified();
            tokio::pin!(told);
            told.as_mut().enable();
            if what(shard) {
                return;
            }
            told.await;
        }
    }

    /// What a command hears while a script is busy, or what ends it. Who isn't allowed to ask for it hears that first.
    pub fn while_busy(&self, client: &Client, args: &[Bytes]) -> Reply {
        match redis_engine::acl::check_command(&self.acl, client, args, self.databases) {
            Ok(()) => redis_engine::commands::scripting::while_busy(&self.shards[0].scripts, args),
            Err(r) => r,
        }
    }

    /// For who wants to end a script: whether one runs that can be ended, as soon as that's known. (It may run for long before it's busy.)
    pub async fn can_end(&self, i: usize) -> bool {
        if !self.shards[i].engine.is_locked() {
            return false;
        }
        tokio::select! {
            biased;
            () = self.told(i, |s| s.scripts.busy.load(Ordering::SeqCst) || s.scripts.long.load(Ordering::SeqCst)) => true,
            eng = self.engine_unless_busy_async(i) => eng.is_none(),
        }
    }

    /// [`Database::while_busy`] for a command that may be SCRIPT KILL or FUNCTION KILL. The script hears of it at its next look, so OK is
    /// said once it has ended: whoever hears it sends their next command, and that one isn't to be told BUSY. (One that is in the middle of a
    /// long command ends after that. Nobody waits for it beyond [`ENDS`].)
    pub async fn kill(&self, client: &Client, args: &[Bytes]) -> Reply {
        let r = self.while_busy(client, args);
        if matches!(r, Reply::Ok) {
            let shard = &self.shards[0];
            let ended = async {
                loop {
                    let released = shard.released.notified();
                    tokio::pin!(released);
                    released.as_mut().enable();
                    if !shard.scripts.busy.load(Ordering::SeqCst) && !shard.scripts.long.load(Ordering::SeqCst) {
                        return;
                    }
                    let _ = tokio::time::timeout(Duration::from_millis(10), released).await;
                }
            };
            let _ = tokio::time::timeout(ENDS, ended).await;
        }
        r
    }

    /// [`Database::engine_unless_busy_async`] that goes on waiting while a script runs.
    pub async fn engine_async(&self, i: usize) -> EngineGuard<'_> {
        loop {
            if let Some(eng) = self.engine_unless_busy_async(i).await {
                return eng;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// `work` with shard `i`'s engine on a thread of its own, as it takes long (the whole keyspace is read, say). The wait for the engine takes
    /// no thread. `None` if somebody had it for all of `wait`: it isn't done then.
    pub async fn aside<R: Send + 'static>(self: &Arc<Self>, i: usize, wait: Option<Duration>, work: impl FnOnce(&mut EngineGuard) -> R + Send + 'static) -> Option<R> {
        let until = wait.map(|w| tokio::time::Instant::now() + w);
        let mut work = Some(work);
        while let Some(f) = work.take() {
            drop(match until {
                Some(until) => tokio::time::timeout_at(until, self.engine_async(i)).await.ok()?,
                None => self.engine_async(i).await,
            });
            let db = self.clone();
            // (Somebody else may be faster.)
            let done = tokio::task::spawn_blocking(move || match db.shards[i].engine.try_lock_for(Duration::from_millis(10)) {
                Some(eng) => Ok(f(&mut EngineGuard::new(&db, i, eng))),
                None => Err(f),
            });
            match done.await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic())) {
                Ok(r) => return Some(r),
                Err(f) => work = Some(f),
            }
        }
        None
    }

    /// The engine if nobody holds it now (the cron's ticks skip a busy engine).
    pub fn try_engine(&self, i: usize) -> Option<EngineGuard<'_>> {
        self.shards[i].engine.try_lock().map(|eng| EngineGuard::new(self, i, eng))
    }

    /// Whether a pause may hold commands back on shard `i` (else none does).
    pub fn may_be_paused(&self, i: usize) -> bool {
        self.shards[i].paused.load(Ordering::SeqCst)
    }

    /// The core a connection should run on: the home core, or while that is saturated and
    /// spreading pays, one of up to four others ([`Spreading`]).
    pub fn core_for(&self, client: u64) -> usize {
        let pool = crate::cores::pool();
        if let Some(mut st) = self.spreading.try_lock() {
            let now = redis_engine::util::mono_us();
            if now.saturating_sub(st.checked) >= 100_000 {
                st.checked = now;
                let load = pool.load(self.home);
                let before = st.spread;
                let spread = st.step(now, self.commands.load(Ordering::Relaxed), load, self.io.clients.load(Ordering::Relaxed), pool.len());
                if spread != before {
                    tracing::debug!(db = self.id, load, spread, base_rate = st.base_rate, why = st.why, "connections spread");
                    if std::env::var_os("ROLL_SPREAD_LOG").is_some() {
                        eprintln!("spread {before}->{spread} load {load} base_rate {} ({})", st.base_rate, st.why);
                    }
                }
                self.spread.store(spread, Ordering::Relaxed);
            }
        }
        pool.place_for(self.home, self.spread.load(Ordering::Relaxed), client)
    }

    /// Let a sleeping cron go on (the database is in use again).
    #[inline]
    pub fn wake_cron(&self) {
        if self.cron_parked.load(Ordering::Relaxed) && self.cron_parked.swap(false, Ordering::SeqCst) {
            self.cron_wake.notify_one();
        }
    }

    /// Nothing can see the cron's work now: no clients or replicas, no command for 2 seconds
    /// (so the instantaneous metrics have settled at zero, as idle Redis shows them), and no
    /// timed work on any shard.
    ///
    /// With clients connected it also waits until their buffers and the metrics have settled
    /// (10 seconds after the last command or connection) and nothing time-based is pending.
    fn cron_may_sleep(&self) -> bool {
        let clients = self.io.clients.load(Ordering::Relaxed) > 0;
        let quiet_ms = if clients { 10_000 } else { 2000 };
        let since_connect = (redis_engine::util::now_ms() as u64).saturating_sub(self.last_connect.load(Ordering::Relaxed));
        self.io.redis_replicas.load(Ordering::Relaxed) == 0
            && self.idle_ms() >= quiet_ms
            && (!clients || since_connect >= quiet_ms)
            && self.upstream.lock().as_ref().is_none_or(|u| !u.user)
            && self.failover.lock().is_none()
            && self.backlog.lock().is_none()
            && !self.shards.iter().any(|s| s.any_later.load(Ordering::SeqCst))
            && self.shards.iter().all(|s| s.engine.try_lock().is_some_and(|e| if clients { !e.cron_needed_with_clients() } else { !e.cron_busy() }))
    }

    pub fn touch(&self, n: u64) {
        self.last_active.store(redis_engine::util::now_ms() as u64, Ordering::Relaxed);
        self.commands.fetch_add(n, Ordering::Relaxed);
    }

    /// Unix ms since the last command.
    pub fn idle_ms(&self) -> u64 {
        (redis_engine::util::now_ms() as u64).saturating_sub(self.last_active.load(Ordering::Relaxed))
    }

    /// While a script runs it's what was last seen (and so are the keys): whoever adds up all databases waits for none.
    pub fn used_memory(&self) -> usize {
        self.look();
        self.shards.iter().map(|s| s.memory.load(Ordering::Relaxed)).sum()
    }

    pub fn total_keys(&self) -> usize {
        self.look();
        self.shards.iter().map(|s| s.keys.load(Ordering::Relaxed)).sum()
    }

    fn look(&self) {
        for (i, s) in self.shards.iter().enumerate() {
            // (A moment: another command's end.)
            if let Some(eng) = s.engine.try_lock_for(Duration::from_millis(1)) {
                s.memory.store(eng.used_memory(), Ordering::Relaxed);
                s.keys.store(eng.total_keys(), Ordering::Relaxed);
            }
            self.do_later(i);
        }
    }

    /// Subscribe to the write stream. Returns the id (for [`Database::unsubscribe`]) and the
    /// current offset; everything after that offset reaches `sink`.
    pub fn subscribe(&self, sink: Arc<dyn FeedSink>) -> (u64, u64) {
        let mut f = self.feed.lock();
        let id = f.next_sink;
        f.next_sink += 1;
        f.sinks.push((id, sink));
        // The next chunk starts with SELECT so a subscriber can join mid-stream.
        f.last_db = u16::MAX;
        (id, f.offset)
    }

    pub fn unsubscribe(&self, id: u64) {
        self.feed.lock().sinks.retain(|(i, _)| *i != id);
    }

    /// Redis' `master_repl_offset` (what ROLE, INFO, PSYNC and WAIT speak).
    pub fn repl_offset(&self) -> u64 {
        self.feed.lock().repl
    }

    /// The write stream's position (durability, snapshots, the backlog's chunks).
    pub fn stream_offset(&self) -> u64 {
        self.feed.lock().offset
    }

    /// A replication offset as a stream position, while a backlog is attached.
    pub fn repl_to_stream(&self, repl: u64) -> u64 {
        repl.saturating_add_signed(self.feed.lock().delta)
    }

    /// A stream position as a replication offset, while a backlog is attached.
    pub fn stream_to_repl(&self, offset: u64) -> u64 {
        offset.saturating_add_signed(-self.feed.lock().delta)
    }

    /// Continue the stream at `offset` (after restoring state up to it, or a primary's stream
    /// as a replica): the replication offset is the same.
    pub fn set_offset(&self, offset: u64) {
        let mut f = self.feed.lock();
        f.offset = offset;
        f.repl = offset;
        f.delta = 0;
        f.last_db = u16::MAX;
    }

    /// Subscribe a replication backlog (`createReplicationBacklog`): from now on the replication
    /// offset follows the stream. Returns the sink id and the stream offset it starts at.
    pub fn attach_backlog(&self, sink: Arc<dyn FeedSink>) -> (u64, u64) {
        let (id, offset) = self.subscribe(sink);
        let mut f = self.feed.lock();
        f.attached = true;
        f.delta = f.offset as i64 - f.repl as i64;
        (id, offset)
    }

    /// FAILOVER begins, with a write pause on every shard (`PAUSE_DURING_FAILOVER`): first that, as somebody may be writing now and the
    /// cron hands over as soon as it's known. Or why not, as of its turn.
    pub async fn begin_failover(&self, f: Failover) -> Result<(), &'static str> {
        // (As any change of whom it follows. An abort before this is through with it.)
        let _turn = self.following.lock().await;
        if self.failover.lock().is_some() {
            return Err("ERR FAILOVER already in progress.");
        }
        if self.upstream.lock().is_some() {
            return Err("ERR FAILOVER is not valid when server is a replica.");
        }
        // (Twice: what ended the one before may have lifted its pause in between.)
        let mut f = Some(f);
        for _ in 0..2 {
            for i in 0..self.shards.len() {
                self.engine_async(i).await.clients.failover_pause = true;
            }
            if let Some(f) = f.take() {
                *self.failover.lock() = Some(f);
            }
        }
        Ok(())
    }

    /// `clearFailoverState`: no failover, writes resume.
    pub fn clear_failover(self: &Arc<Self>) {
        *self.failover.lock() = None;
        for i in 0..self.shards.len() {
            let me = Arc::downgrade(self);
            self.when_free(i, move |eng| {
                // (Unless the next one has begun by then.)
                if me.upgrade().is_none_or(|db| db.failover.lock().is_none()) {
                    eng.clients.failover_pause = false;
                }
            });
        }
    }

    /// From now on the replication offset follows the stream (a promoted replica).
    pub fn follow_stream(&self) {
        let mut f = self.feed.lock();
        f.attached = true;
        f.delta = f.offset as i64 - f.repl as i64;
    }

    /// The keyspace became a copy of a primary's, at that one's replication offset `repl`. This stream
    /// goes on from where it is: a `SELECT` gives what comes from here on a position of its own, which
    /// is returned. Call with the engine locked, and a backlog attached: that one isn't told of the
    /// `SELECT`, or who reads it would go on from there with the data from before.
    pub fn copied(&self, repl: u64) -> u64 {
        let backlog = self.backlog.lock().as_ref().map(|b| b.sink_id());
        let mut out = BytesMut::new();
        redis_proto::encode_command(&[b"SELECT".as_slice(), b"0"], &mut out);
        let chunk = out.freeze();
        let mut f = self.feed.lock();
        f.offset += chunk.len() as u64;
        for (_, s) in f.sinks.iter().filter(|(id, _)| Some(*id) != backlog) {
            s.write(&chunk, f.offset);
        }
        f.repl = repl;
        f.delta = f.offset as i64 - repl as i64;
        f.last_db = u16::MAX;
        f.followed_db = 0;
        f.offset
    }

    /// The backlog is gone (`freeReplicationBacklog`): the replication offset stops following
    /// the stream.
    pub fn detach_backlog(&self, id: u64) {
        self.unsubscribe(id);
        self.feed.lock().attached = false;
    }

    /// Call with the engine locked when capturing a snapshot: returns the offset the snapshot is
    /// consistent with, and makes the stream after it self-contained (starts with `SELECT`).
    pub fn snapshot_point(&self) -> u64 {
        let mut f = self.feed.lock();
        f.last_db = u16::MAX;
        f.offset
    }

    /// It holds what somebody else's database holds from now on: read-only, and nothing goes or comes but
    /// with that one's stream.
    pub(crate) fn as_replica(&self) {
        for i in 0..self.shards.len() {
            self.locked(i).replica = true;
            self.do_later(i);
        }
        self.follow_only(true);
    }

    /// It's its own again, and takes writes.
    pub(crate) fn as_primary(&self) {
        // (Before the first write is let in.)
        self.follow_only(false);
        for i in 0..self.shards.len() {
            self.locked(i).replica = false;
            self.do_later(i);
        }
    }

    /// From now on the stream is a primary's, or this server's own again.
    fn follow_only(&self, primarys: bool) {
        self.feed.lock().primarys = primarys;
    }

    /// Where it is in the stream of the primary that it has the data of.
    pub(crate) fn position(&self) -> Option<crate::follows::Position> {
        let history = self.replid.lock().clone();
        let f = self.feed.lock();
        f.attached.then_some(crate::follows::Position { history, distance: f.delta })
    }

    /// Loaded, the database is at `at` in its primary's stream, which is in logical database `selected`
    /// there. Before a backlog is attached, which goes on from that.
    pub(crate) fn go_on_from(&self, at: &crate::follows::Position, selected: u16) {
        *self.replid.lock() = at.history.clone();
        let mut f = self.feed.lock();
        f.repl = f.offset.saturating_add_signed(-at.distance);
        f.followed_db = selected;
    }

    /// The logical database the stream is in, if it's a followed primary's: that one doesn't name it
    /// again for a snapshot taken here.
    pub fn followed_db(&self) -> u16 {
        self.feed.lock().followed_db
    }

    /// Put a command outside any database into the stream (PING, REPLCONF GETACK), as Redis'
    /// replication cron does: replicas count it in their offset.
    pub fn publish_raw(&self, args: &[&[u8]]) {
        let mut f = self.feed.lock();
        if f.primarys {
            return;
        }
        let mut out = BytesMut::new();
        redis_proto::encode_command(args, &mut out);
        f.offset += out.len() as u64;
        if f.attached {
            f.repl += out.len() as u64;
        }
        let chunk = out.freeze();
        for (_, s) in &f.sinks {
            s.write(&chunk, f.offset);
        }
    }

    /// The stay in which it's shipped, if it is.
    pub(crate) fn stay(&self) -> std::sync::Weak<()> {
        self.durability.lock().as_ref().map(|d| d.stay.clone()).unwrap_or_default()
    }

    /// Append a primary's stream verbatim (a replica's own stream, for its replicas and backlog); it's
    /// in logical database `db` afterwards. What this server writes itself later names its own.
    pub fn publish_bytes(&self, chunk: Bytes, db: u16) {
        let mut f = self.feed.lock();
        f.followed_db = db;
        f.last_db = u16::MAX;
        f.offset += chunk.len() as u64;
        if f.attached {
            f.repl += chunk.len() as u64;
        }
        for (_, s) in &f.sinks {
            s.write(&chunk, f.offset);
        }
    }

    fn publish(&self, effects: &[Effect]) {
        let mut f = self.feed.lock();
        if f.primarys {
            // (A message published here is for the clients here. Anything else changed the data.)
            if let Some(e) = effects.iter().find(|e| !e.args[0].eq_ignore_ascii_case(b"publish") && !e.args[0].eq_ignore_ascii_case(b"spublish")) {
                tracing::error!(db = self.id, command = %String::from_utf8_lossy(&e.args[0]), "a replica changed its own data");
            }
            return;
        }
        // The stream's length first: without subscribers that is all that's needed, else it
        // sizes the chunk.
        let mut len = 0;
        let mut last_db = f.last_db;
        for e in effects {
            if e.db != last_db {
                len += redis_proto::command_len(&[b"SELECT".as_slice(), e.db.to_string().as_bytes()]);
                last_db = e.db;
            }
            len += redis_proto::command_len(&e.args);
        }
        let mut out = BytesMut::new();
        if !f.sinks.is_empty() {
            out.reserve(len);
            for e in effects {
                if e.db != f.last_db {
                    redis_proto::encode_command([b"SELECT".as_slice(), e.db.to_string().as_bytes()], &mut out);
                    f.last_db = e.db;
                }
                redis_proto::encode_command(&e.args, &mut out);
            }
            debug_assert_eq!(out.len(), len);
        }
        f.last_db = last_db;
        f.offset += len as u64;
        if f.attached {
            f.repl += len as u64;
        } else if self.durability.lock().is_some() {
            // `replicationFeedSlaves` without a backlog: one per propagated command.
            f.repl += effects.len() as u64;
        }
        if f.sinks.is_empty() {
            return;
        }
        let chunk = out.freeze();
        for (_, s) in &f.sinks {
            s.write(&chunk, f.offset);
        }
    }

    /// Background maintenance (Redis' serverCron): active expiry and incremental rehashing,
    /// `hz` times a second. Rests while the database is closed (an unload that fails opens it again)
    /// and stops when it's dropped.
    pub fn start_cron(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        crate::cores::pool().spawn(crate::cores::Place::Core(self.home), async move {
            let mut tick = tokio::time::interval(Duration::from_millis(100));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut ticks = 0u64;
            let mut purged = false;
            loop {
                tick.tick().await;
                ticks += 1;
                let Some(db) = weak.upgrade() else { return };
                if db.closed.load(Ordering::Relaxed) {
                    continue;
                }
                if db.cron_may_sleep() {
                    // Sleep without holding the database (it may be unloaded meanwhile): woken by
                    // a connection or any use of the engine, and every minute to look.
                    let wake = db.cron_wake.clone();
                    let woken = wake.notified();
                    tokio::pin!(woken);
                    woken.as_mut().enable();
                    db.cron_parked.store(true, Ordering::SeqCst);
                    let still = db.cron_may_sleep();
                    drop(db);
                    if still && !purged {
                        // Going idle: what the cores' allocators hold free goes back to the
                        // system (once per idle period; its connections may have spread).
                        crate::cores::pool().purge_started();
                        purged = true;
                    }
                    if still {
                        let _ = tokio::time::timeout(Duration::from_secs(60), woken).await;
                    }
                    if let Some(db) = weak.upgrade() {
                        db.cron_parked.store(false, Ordering::SeqCst);
                    }
                    tick.reset();
                    continue;
                }
                purged = false;
                // Redis' replication cron: a PING in the stream every repl-ping-replica-period.
                if ticks.is_multiple_of(crate::repl::psync::PING_PERIOD_S * 10) && db.io.redis_replicas.load(Ordering::Relaxed) > 0 {
                    db.publish_raw(&[b"PING"]);
                }
                crate::repl::psync::failover_cron(&db, redis_engine::util::now_ms()).await;
                if ticks.is_multiple_of(10) {
                    let ttl = db.try_engine(0).and_then(|e| e.cfg.get(b"repl-backlog-ttl").first().and_then(|(_, v)| v.parse().ok()));
                    if let Some(ttl) = ttl {
                        crate::repl::psync::backlog_ttl_cron(&db, ttl, redis_engine::util::now_ms());
                    }
                }
                for i in 0..db.shards.len() {
                    // Held (a script, a long command): skip the tick, as Redis' cron doesn't run
                    // during one, rather than stall the core's other databases.
                    let Some(mut eng) = db.try_engine(i) else { continue };
                    // DEBUG PAUSE-CRON.
                    if eng.debug.pause_cron {
                        continue;
                    }
                    let hz = eng.cfg.hz.max(1) as u64;
                    // Redis' slow cycle: 25% of each tick's CPU time at most.
                    let started = std::time::Instant::now();
                    eng.active_expire(250_000 / hz);
                    eng.rehash(100);
                    eng.cron_metrics();
                    eng.persist_cron(redis_engine::util::now_ms());
                    if i == 0 {
                        eng.clients_cron(redis_engine::util::now_ms());
                        eng.evict_clients(true);
                    }
                    eng.metrics.cron_us += started.elapsed().as_micros() as u64;
                }
            }
        });
    }
}

/// A feed sink that collects the stream (tests).
#[derive(Default)]
pub struct VecFeed(pub Mutex<Vec<u8>>);

impl FeedSink for VecFeed {
    fn write(&self, chunk: &Bytes, _end: u64) {
        self.0.lock().extend_from_slice(chunk);
    }
}

/// Whether a database's connections spread over more cores: once its home core is saturated
/// (over 90% busy) it tries, and keeps that only if commands then go through at least 15% faster
/// (else the clients, not the core, were the limit: back home, not trying again for 10 seconds).
/// Spread, it goes home once demand falls well below what the home core managed alone (under 60%
/// of that rate for a third of a second).
#[derive(Default)]
struct Spreading {
    /// When the state was last looked at (monotonic µs).
    checked: u64,
    /// The command counter and time at the start of the current measurement.
    mark: (u64, u64),
    /// Commands per second on the home core alone before spreading.
    base_rate: u64,
    /// Trying since (0: not trying).
    trying: u64,
    spread: usize,
    /// No new try until then.
    backoff_until: u64,
    /// Consecutive looks with demand low enough to go home.
    low: u32,
    /// Why the last change happened (for the log).
    pub why: &'static str,
}

impl Spreading {
    fn rate(&self, now: u64, commands: u64) -> u64 {
        let dt = now.saturating_sub(self.mark.1).max(1);
        commands.saturating_sub(self.mark.0) * 1_000_000 / dt
    }

    fn step(&mut self, now: u64, commands: u64, load: u32, clients: u64, cores: usize) -> usize {
        let rate = self.rate(now, commands);
        if self.spread == 0 {
            if load > 90 && clients > 1 && now >= self.backoff_until && cores > 1 {
                self.base_rate = rate;
                self.trying = now;
                self.spread = 4.min(cores - 1);
                self.low = 0;
                self.why = "home core saturated";
            }
            self.mark = (commands, now);
        } else if self.trying > 0 {
            // Give connections half a second to move, then measure for half a second.
            let since = now.saturating_sub(self.trying);
            if since >= 500_000 && self.mark.1 < self.trying + 500_000 {
                self.mark = (commands, now);
            } else if since >= 1_000_000 {
                if rate * 100 < self.base_rate * 115 {
                    self.spread = 0;
                    self.backoff_until = now + 10_000_000;
                    self.why = "no faster spread";
                }
                self.trying = 0;
                self.mark = (commands, now);
            }
        } else {
            self.low = if rate * 100 < self.base_rate * 60 { self.low + 1 } else { 0 };
            if self.low >= 3 {
                self.spread = 0;
                self.why = "demand fell";
            }
            self.mark = (commands, now);
        }
        self.spread
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write isn't told as done by a database that closed here meanwhile, as nobody stores it any more. One that never had storage has nothing
    /// to wait for.
    #[tokio::test]
    async fn a_closed_database_keeps_nothing() {
        let db = Database::new("closes", Config::default(), 1);
        db.sync_writes.store(true, Ordering::Relaxed);
        assert!(db.kept(1).await);
        db.closed.store(true, Ordering::SeqCst);
        assert!(!db.kept(1).await);
        db.sync_writes.store(false, Ordering::Relaxed);
        assert!(db.kept(1).await);
    }
}
