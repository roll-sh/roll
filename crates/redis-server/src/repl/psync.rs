//! Redis' own replication protocol, both ways. Redis replicas, and tools speaking SYNC/PSYNC
//! (`redis-cli --replica`, `--rdb`, migration tools), follow a roll database; a roll database
//! follows a Redis primary with REPLICAOF (migrating into roll without downtime).
//!
//! The write stream is the database's own feed, so offsets, the backlog and partial
//! resynchronization are shared with roll's internal replicas; Redis replicas additionally get
//! the PINGs and `REPLCONF GETACK *` Redis puts in the stream.

use super::{Backlog, Follower};
use crate::copies::Turn;
use crate::database::{Database, EngineGuard, Upstream, new_replid};
use crate::follows::{Entry, Position, Whom};
use crate::persist::SnapshotCodec;
use crate::snapshot::RdbCodec;
use bytes::{Bytes, BytesMut};
use redis_engine::commands::eq;
use redis_engine::rdb::{self, LoadItem, RdbError, RdbWriter};
use redis_proto::Reply;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

pub use redis_engine::commands::replication::{ReplicaConf, replconf};

/// The port a primary lists for a database that follows it from something other than a connection, which
/// would say on which one this server listens.
pub(crate) const DEFAULT_PORT: u16 = 6379;

/// The most a database keeps as backlog for replicas attached with Redis' protocol, whatever its
/// `repl-backlog-size` (that's its default): databases share the node's memory.
const BACKLOG_MAX: usize = 10 << 20;

fn backlog_size(db: &Database) -> usize {
    let size = db.engine(0).cfg.get(b"repl-backlog-size").first().and_then(|(_, v)| v.parse().ok());
    size.map_or(BACKLOG_MAX, |n: usize| n.min(BACKLOG_MAX))
}

/// Seconds between the PINGs a primary puts in the stream (`repl-ping-replica-period`).
pub const PING_PERIOD_S: u64 = 10;

fn not_int() -> Reply {
    Reply::error("ERR value is not an integer or out of range")
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn parse_i64(b: &[u8]) -> Option<i64> {
    redis_engine::util::parse_i64(b)
}

/// A replica accepted by SYNC/PSYNC: what to send first, and where the stream continues.
pub struct Start {
    pub preamble: Vec<u8>,
    pub offset: u64,
    pub backlog: Arc<Backlog>,
    pub rdb_only: bool,
}

/// The database's backlog, attached on first use (a replica's, as `readSyncBulkPayload`
/// creates it: under the primary's replication id).
pub fn ensure_backlog(db: &Database) -> Arc<Backlog> {
    let size = backlog_size(db);
    let _one = db.attaching.lock();
    if let Some(b) = db.backlog.lock().clone() {
        return b;
    }
    Backlog::attach(db, size)
}

/// A primary's backlog for its first replica (`createReplicationBacklogIfNeeded`): created from
/// scratch, it starts a new replication history (a new id, no id2).
pub fn ensure_primary_backlog(db: &Database) -> Arc<Backlog> {
    let size = backlog_size(db);
    let _one = db.attaching.lock();
    if let Some(b) = db.backlog.lock().clone() {
        return b;
    }
    if db.upstream.lock().is_none() {
        *db.replid.lock() = new_replid();
        *db.replid2.lock() = None;
    }
    let b = Backlog::attach(db, size);
    b.for_redis.store(true, Ordering::Relaxed);
    b
}

/// `replicationCron`'s backlog TTL: a primary's Redis backlog without replicas for
/// `repl-backlog-ttl` seconds (0: never) is freed, under a new replication history.
pub fn backlog_ttl_cron(db: &Database, ttl_s: i64, now: i64) {
    if ttl_s <= 0 || db.upstream.lock().is_some() {
        return;
    }
    let Some(b) = db.backlog.lock().clone() else { return };
    if !b.for_redis.load(Ordering::Relaxed) || !b.peers.lock().is_empty() {
        return;
    }
    if now - b.idle_since.load(Ordering::Relaxed) > ttl_s * 1000 {
        *db.replid.lock() = new_replid();
        *db.replid2.lock() = None;
        Backlog::detach(db);
    }
}

fn managed(primary: &str) -> Reply {
    Reply::error(format!("ERR this is a read replica of the database {primary}: follow that one"))
}

/// PSYNC ... FAILOVER: the primary this database follows hands over to it. It's a primary itself before the
/// PSYNC is answered ([`start`]).
pub async fn accept_failover(db: &Arc<Database>, args: &[Bytes]) -> Result<(), Reply> {
    if !(eq(&args[0], "psync") && args.len() > 3 && eq(&args[3], "failover")) {
        return Ok(());
    }
    match db.upstream.lock().as_ref() {
        None => return Err(Reply::error("ERR PSYNC FAILOVER can't be sent to a master.")),
        Some(u) if !u.user => return Err(managed(&u.host)),
        Some(_) => {}
    }
    if !lossy(&args[1]).eq_ignore_ascii_case(&db.replid.lock()) {
        return Err(Reply::error("ERR PSYNC FAILOVER replid must match my replid."));
    }
    tracing::info!("MASTER MODE enabled (failover request)");
    switch(db, None, 0).await
}

/// SYNC / PSYNC replid offset: a partial resynchronization from the backlog when it holds the
/// replica's offset under our replication id (or the previous one, up to where it is valid),
/// else a full one from a snapshot taken at a stream offset.
pub async fn start(db: &Arc<Database>, args: &[Bytes], conf: &ReplicaConf) -> Result<Start, Reply> {
    if db.engine_unless_busy_async(0).await.is_none() {
        return Err(redis_engine::commands::scripting::while_busy(&db.shard(0).scripts, args));
    }
    // (The snapshot is the whole keyspace.)
    let (db, args, conf) = (db.clone(), args.to_vec(), conf.clone());
    tokio::task::spawn_blocking(move || start_now(&db, &args, &conf)).await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

fn start_now(db: &Arc<Database>, args: &[Bytes], conf: &ReplicaConf) -> Result<Start, Reply> {
    let psync = eq(&args[0], "psync");
    if db.failover.lock().is_some() {
        return Err(Reply::error("NOMASTERLINK Can't SYNC while failing over"));
    }
    let upstream = db.upstream.lock().clone();
    // It reads its primary's log, and hands nothing on.
    if let Some(u) = upstream.as_ref().filter(|u| !u.user && u.port == 0) {
        return Err(managed(&u.host));
    }
    if let Some(u) = upstream
        && u.follower.upgrade().is_some_and(|f| !f.connected.load(Ordering::SeqCst))
    {
        return Err(Reply::error("NOMASTERLINK Can't SYNC while not connected with my master"));
    }
    if conf.filter.is_some() && !conf.eof {
        return Err(Reply::error("ERR Filtered replica requires EOF capability"));
    }
    let backlog = ensure_primary_backlog(db);
    if psync {
        let Some(off) = parse_i64(&args[2]) else { return Err(not_int()) };
        let asked = lossy(&args[1]);
        let mine = db.replid.lock().clone();
        let id2 = db.replid2.lock().clone();
        let same = asked.eq_ignore_ascii_case(&mine) || id2.is_some_and(|(id, upto)| asked.eq_ignore_ascii_case(&id) && off <= upto as i64);
        // The replica's offset is a replication offset; the backlog holds stream positions.
        let at = (off >= 1).then(|| db.repl_to_stream(off as u64 - 1));
        if same && let Some(at) = at && backlog.read_from(at).is_some() {
            db.io.sync_partial_ok.fetch_add(1, Ordering::Relaxed);
            let preamble = if conf.psync2 { format!("+CONTINUE {mine}\r\n") } else { "+CONTINUE\r\n".to_string() };
            return Ok(Start { preamble: preamble.into_bytes(), offset: at, backlog, rdb_only: conf.rdb_only });
        }
        if !asked.starts_with('?') {
            db.io.sync_partial_err.fetch_add(1, Ordering::Relaxed);
        }
    }
    db.io.sync_full.fetch_add(1, Ordering::Relaxed);
    let (offset, payload) = {
        let Some(eng) = db.engine_unless_busy(0) else {
            return Err(redis_engine::commands::scripting::while_busy(&db.shard(0).scripts, args));
        };
        let offset = db.snapshot_point();
        let mut out = Vec::new();
        let r = match conf.filter {
            None => RdbCodec.save(&eng, &mut out),
            Some(functions) => save_filtered(&eng, functions, &mut out),
        };
        r.map_err(|e| Reply::error(format!("ERR {e}")))?;
        (offset, out)
    };
    let mut preamble = Vec::with_capacity(payload.len() + 64);
    if psync {
        preamble.extend_from_slice(format!("+FULLRESYNC {} {}\r\n", db.replid.lock(), db.stream_to_repl(offset)).as_bytes());
    }
    preamble.extend_from_slice(format!("${}\r\n", payload.len()).as_bytes());
    preamble.extend_from_slice(&payload);
    Ok(Start { preamble, offset, backlog, rdb_only: conf.rdb_only })
}

/// A snapshot without the keyspace: just the function libraries, or nothing.
fn save_filtered(eng: &redis_engine::Engine, functions: bool, out: &mut Vec<u8>) -> anyhow::Result<()> {
    let now = redis_engine::util::now_ms();
    let ctime = (now / 1000).to_string();
    let used = eng.used_memory().to_string();
    let aux = [
        ("valkey-ver", redis_engine::commands::server::VALKEY_VERSION),
        ("redis-bits", "64"),
        ("ctime", &ctime),
        ("used-mem", &used),
        ("aof-base", "0"),
    ];
    let mut w = RdbWriter::new(out, &aux)?;
    if functions {
        for code in eng.scripting.library_codes() {
            w.function(&code)?;
        }
    }
    w.finish()?;
    Ok(())
}

/// `REPLCONF ACK <offset> [FACK <offset>]` from a replica: its acknowledged offset.
pub fn parse_ack(args: &[Bytes]) -> Option<u64> {
    if args.len() >= 3 && eq(&args[0], "replconf") && eq(&args[1], "ack") {
        return parse_i64(&args[2]).and_then(|o| u64::try_from(o).ok());
    }
    None
}

/// Make a replica database a primary (REPLICAOF NO ONE): the old replication id stays valid up
/// to the current offset, so the former primary's other replicas can continue partially.
pub fn shift_replid(db: &Database) {
    let offset = db.repl_offset();
    let mut id = db.replid.lock();
    *db.replid2.lock() = Some((std::mem::replace(&mut *id, new_replid()), offset + 1));
}

// ---- following a Redis primary ----

/// Where REPLICAOF points and how to authenticate (`masteruser`, `masterauth`).
#[derive(Clone, Debug)]
pub struct MasterConf {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub pass: Option<String>,
    /// Ours, for `REPLCONF listening-port` (the primary lists it in INFO and ROLE).
    pub listening_port: u16,
    /// Addresses the link may not reach ([`redis_engine::Config::refused_addr`]).
    pub refused_addr: Option<fn(IpAddr) -> bool>,
}

/// A primary none of whose addresses the link may reach. It names no address: what a name
/// resolves to here is nobody's to read.
#[derive(Debug)]
struct NotPublic;

impl std::fmt::Display for NotPublic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the primary's host has to be a public address")
    }
}

impl std::error::Error for NotPublic {}

impl MasterConf {
    /// With the login that's configured now.
    fn of(db: &Database, host: String, port: u16, listening_port: u16) -> MasterConf {
        let eng = db.engine(0);
        let c = &eng.cfg;
        let given = |s: &String| Some(s.clone()).filter(|s| !s.is_empty());
        MasterConf { host, port, user: given(&c.masteruser), pass: given(&c.masterauth), listening_port, refused_addr: c.refused_addr }
    }

    fn whom(&self, history: Option<String>) -> Whom {
        Whom { host: self.host.clone(), port: self.port, user: self.user.clone(), pass: self.pass.clone(), history }
    }

    /// Connect to the primary, on every connect and reconnect: its name is looked up once, and
    /// only the addresses that were checked are tried.
    async fn connect(&self) -> anyhow::Result<TcpStream> {
        let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((self.host.as_str(), self.port)).await?.collect();
        if let Some(refused) = self.refused_addr {
            addrs.retain(|a| !refused(a.ip()));
            if addrs.is_empty() {
                return Err(NotPublic.into());
            }
        }
        Ok(TcpStream::connect(&addrs[..]).await?)
    }
}

/// Follow a Redis primary (REPLICAOF host port, or FAILOVER handing over to `host`): the
/// database becomes a read-only replica whose link reconnects until promoted or stopped.
pub fn follow(db: &Arc<Database>, host: String, port: u16, listening_port: u16) -> Arc<Follower> {
    follow_conf(db, MasterConf::of(db, host, port, listening_port))
}

fn follow_conf(db: &Arc<Database>, conf: MasterConf) -> Arc<Follower> {
    let f = Follower::new(db.clone());
    f.clone().begin(conf);
    f
}

/// How soon after another change of whom the same database follows the next one is stored.
const BETWEEN_CHANGES: Duration = Duration::from_secs(1);

/// Follow `to`, or nobody: REPLICAOF. When it returns that's stored with the database
/// ([`crate::persist::Shipper::follow`]). Somebody who's no longer followed is taken out before the first
/// write is let in here: following them again after a crash would replace it. An error, for the client:
/// it isn't done.
pub async fn switch(db: &Arc<Database>, to: Option<(String, u16)>, listening_port: u16) -> Result<(), Reply> {
    let me = db.clone();
    // (Not left halfway by a client that hangs up.)
    let done = crate::persist::to_its_end("a change of whom a redis database follows", async move {
        let mut last = me.following.lock().await;
        // (REPLICAOF asked before its turn.)
        if me.failover.lock().is_some() {
            return Ok(Err(Reply::error("ERR REPLICAOF not allowed while failing over.")));
        }
        let shipper = me.durability.lock().as_ref().map(|d| d.shipper.clone());
        // (Being unloaded, it may have let go of who stores it already.)
        anyhow::ensure!(!me.closed.load(Ordering::SeqCst), "the database is leaving this server");
        // (A script may hold the engine for long: nothing that waits for it is on a thread others need.)
        let db = me.clone();
        let conf = match to {
            Some((host, port)) => Some(tokio::task::spawn_blocking(move || MasterConf::of(&db, host, port, listening_port)).await?),
            None => None,
        };
        if let Some(s) = &shipper {
            // (Nobody else's writes on this server are stored while this is.)
            if let Some(last) = *last {
                tokio::time::sleep_until(last + BETWEEN_CHANGES).await;
            }
            *last = Some(tokio::time::Instant::now());
            let s = s.upgrade().ok_or_else(|| anyhow::anyhow!("this server is stopping"))?;
            s.follow(&me, conf.as_ref().map(|c| c.whom(None)).as_ref(), None).await?;
        }
        let me = me.clone();
        tokio::task::spawn_blocking(move || {
            let Some(conf) = conf else { return unset_master(&me) };
            // (Another server of the same history, or the same one: what comes after what's here is all it's
            // asked for. It says if that's not so.)
            let before = me.upstream.lock().as_ref().and_then(|u| u.follower.upgrade());
            let goes_on = before.is_some_and(|f| f.goes_on.load(Ordering::SeqCst));
            stop_following(&me);
            let f = Follower::new(me.clone());
            f.goes_on.store(goes_on, Ordering::SeqCst);
            f.begin(conf);
            // (Unloaded meanwhile, it isn't stopped by that any more. Whom it follows is stored.)
            if shipper.is_some_and(|s| s.upgrade().is_none_or(|s| !s.ships(&me))) {
                stop_following(&me);
            }
            me.replicas_reset.notify_waiters();
        })
        .await?;
        Ok(Ok(()))
    });
    done.await.unwrap_or_else(|e| {
        tracing::warn!(db = db.id, error = %e, "whom a redis database follows couldn't be changed");
        Err(Reply::error("ERR this can't be stored just now, so it isn't done: try again"))
    })
}

/// What a loaded database has of its primary: where that ends in the primary's stream (if that can be told),
/// the logical database the stream is in there, and when it was (Unix ms).
pub(crate) struct From {
    pub position: Option<Position>,
    pub selected: u16,
    pub last_ms: i64,
}

/// After a load: go on following whom the database followed.
pub(crate) fn go_on_following(db: &Arc<Database>, entry: Entry, from: From) {
    // (Whoever it follows, if that can be read or not: its snapshots say from here on where they are.)
    if let Some(at) = &from.position {
        db.go_on_from(at, from.selected);
        ensure_backlog(db);
    }
    match entry {
        Entry::Nobody => {}
        Entry::Primary(w) => {
            {
                let mut eng = db.engine(0);
                eng.cfg.masteruser = w.user.unwrap_or_default();
                eng.cfg.masterauth = w.pass.unwrap_or_default();
            }
            let conf = MasterConf::of(db, w.host, w.port, DEFAULT_PORT);
            let f = Follower::new(db.clone());
            if w.history.is_some() {
                // (The day it stays awake without a primary goes on, too.)
                f.last_contact.store(from.last_ms.max(0) as u64, Ordering::Relaxed);
                f.link_changed.store(from.last_ms.max(0) as u64, Ordering::Relaxed);
            }
            f.goes_on.store(from.position.is_some(), Ordering::SeqCst);
            *f.history.lock() = w.history;
            f.begin(conf);
        }
        Entry::Unreadable => {
            // It isn't a primary by itself, whoever it was.
            tracing::error!(db = db.id, "whom a redis database follows can't be read with this server's keys");
            let f = Follower::new(db.clone());
            f.goes_on.store(from.position.is_some(), Ordering::SeqCst);
            *f.refused.lock() = Some("whom this database follows can't be read here: say it again with REPLICAOF, or REPLICAOF NO ONE".into());
            f.set_state("connect");
            f.is_the_one("unknown", 0);
            // (Until somebody does, or the database leaves.)
            tokio::spawn(async move { f.stop.notified().await });
        }
    }
}

/// Stop following and become a primary again (`replicationUnsetMaster`): the old history stays
/// valid up to here.
pub fn unset_master(db: &Database) {
    let upstream = db.upstream.lock().take();
    match upstream.and_then(|u| u.follower.upgrade()) {
        Some(f) => f.promote(),
        None => db.as_primary(),
    }
    shift_replid(db);
    db.replicas_reset.notify_waiters();
}

/// `abortFailover`: a failover that reached its target goes back to being a primary.
pub async fn abort_failover(db: &Arc<Database>, why: &'static str) {
    let db = db.clone();
    // (To its end: the link that asks for it is stopped by it.)
    let done = crate::persist::to_its_end("aborting a failover of a redis database", async move {
        let me = db.clone();
        let _turn = db.following.lock().await;
        let Some(f) = me.failover.lock().clone() else { return Ok(()) };
        tracing::info!(reason = why, "FAILOVER aborted");
        tokio::task::spawn_blocking(move || {
            if f.in_progress {
                unset_master(&me);
            }
            me.clear_failover();
        })
        .await?;
        Ok(())
    });
    let _ = done.await;
}

/// The Redis-protocol replicas attached to the backlog: (id, address, acknowledged offset).
fn redis_replicas(b: &Backlog) -> Vec<(u64, SocketAddr, u64)> {
    let acks = b.acks.lock().clone();
    let redis = b.redis_peers.lock().clone();
    let mut v: Vec<_> = b.peers.lock().iter().filter(|(id, _)| redis.contains(id)).map(|(id, (a, _))| (*id, *a, acks.get(id).copied().unwrap_or(0))).collect();
    v.sort_by_key(|(id, ..)| *id);
    v
}

/// `findReplica`: a connected replica by its announced address and listening port.
pub fn find_replica(db: &Database, host: &str, port: i64) -> Option<(u64, SocketAddr, u64)> {
    let b = db.backlog.lock().clone()?;
    redis_replicas(&b).into_iter().find(|(_, a, _)| a.ip().to_string().eq_ignore_ascii_case(host) && a.port() as i64 == port)
}

/// How many Redis-protocol replicas are connected (`listLength(server.slaves)`).
pub fn redis_replica_count(db: &Database) -> usize {
    db.backlog.lock().clone().map_or(0, |b| redis_replicas(&b).len())
}

/// `updateFailoverStatus`: once a replica (the target, or any) acknowledged everything, hand
/// over to it; on timeout, hand over anyway with FORCE, else give up.
pub async fn failover_cron(db: &Arc<Database>, now: i64) {
    let Some(f) = db.failover.lock().clone() else { return };
    if f.in_progress {
        return;
    }
    if f.end_ms != 0 && f.end_ms <= now {
        match (&f.target, f.force) {
            (Some((h, p)), true) => hand_over(db, h.clone(), *p, f.listening_port),
            _ => abort_failover(db, "Replica never caught up before timeout").await,
        }
        return;
    }
    let offset = db.repl_offset();
    let caught_up = match &f.target {
        Some((h, p)) => find_replica(db, h, *p as i64).filter(|(.., ack)| *ack == offset).map(|_| (h.clone(), *p)),
        None => db
            .backlog
            .lock()
            .clone()
            .and_then(|b| redis_replicas(&b).into_iter().find(|(.., ack)| *ack == offset))
            .map(|(_, a, _)| (a.ip().to_string(), a.port())),
    };
    if let Some((h, p)) = caught_up {
        hand_over(db, h, p, f.listening_port);
    }
}

/// `replicationSetMaster` during a failover: follow the target, whose first PSYNC carries
/// FAILOVER so it promotes itself.
fn hand_over(db: &Arc<Database>, host: String, port: u16, listening_port: u16) {
    if let Some(f) = db.failover.lock().as_mut() {
        f.in_progress = true;
        f.target = Some((host.clone(), port));
    }
    tracing::info!(host, port, "FAILOVER target is synced, failing over");
    let db = db.clone();
    tokio::spawn(async move {
        let me = db.clone();
        // (As any change of whom it follows, so an abort comes before it or after it.)
        let _turn = db.following.lock().await;
        let done = tokio::task::spawn_blocking(move || {
            me.engine(0).unblock_all_for_role_change();
            if me.closed.load(Ordering::SeqCst) || !me.failover.lock().as_ref().is_some_and(|f| f.in_progress) {
                return;
            }
            follow(&me, host, port, listening_port);
            // (Unloaded meanwhile, it isn't stopped by that any more.)
            let shipper = me.durability.lock().as_ref().map(|d| d.shipper.clone());
            if shipper.is_some_and(|s| s.upgrade().is_none_or(|s| !s.ships(&me))) {
                stop_following(&me);
            }
            me.replicas_reset.notify_waiters();
        });
        let _ = done.await;
    });
}

impl Follower {
    fn begin(self: Arc<Self>, conf: MasterConf) {
        self.is_the_one(&conf.host, conf.port);
        tokio::spawn(self.follow_redis(conf));
    }

    /// The database follows `host` from now on, with this link. (Whose it is comes first: whoever ends it before
    /// it began has to know that the stream's position is ours, and not where this one is.)
    fn is_the_one(self: &Arc<Self>, host: &str, port: u16) {
        self.redis.store(true, Ordering::SeqCst);
        *self.db.upstream.lock() = Some(Upstream { host: host.into(), port, follower: Arc::downgrade(self), user: true });
    }

    /// Follow a Redis primary until [`Follower::promote`] / [`Follower::stop`], reconnecting
    /// every second like Redis' replication cron, with partial resynchronization when the
    /// primary's backlog still has our offset.
    async fn follow_redis(self: Arc<Self>, conf: MasterConf) {
        // Who was followed before applies what it has under the engine's lock, and nothing once somebody else
        // is ([`Follower::apply_redis`]): with it, this is where that ended.
        let me = self.clone();
        let taken = tokio::task::spawn_blocking(move || {
            let _engine = me.db.engine(0);
            // A primary turned replica continues its own history (`replicationCacheMasterUsingMyself`).
            me.applied.store(me.db.repl_offset(), Ordering::SeqCst);
            // Another replica of the same primary goes on with the stream where this one was in it.
            me.selected.store(me.db.followed_db(), Ordering::SeqCst);
        });
        if taken.await.is_err() {
            return;
        }
        self.set_state("connect");
        let mut refusals = 0;
        loop {
            let stopped = self.stop.notified();
            tokio::select! {
                _ = stopped => return,
                r = self.redis_link(&conf) => {
                    if self.connected.swap(false, Ordering::SeqCst) {
                        let now = redis_engine::util::now_ms() as u64;
                        // (A primary that hovers around what fits is up again after each copy, for a while.)
                        if now.saturating_sub(self.link_changed.swap(now, Ordering::Relaxed)) >= STEADY_MS {
                            refusals = 0;
                        }
                    }
                    self.syncing.store(false, Ordering::Relaxed);
                    self.set_state("connect");
                    let refused = r.as_ref().err().and_then(|e| e.downcast_ref::<Refused>()).map(|r| r.0.clone());
                    if let Err(e) = r {
                        tracing::debug!(host = conf.host, port = conf.port, error = %e, "redis primary link lost");
                    }
                    *self.refused.lock() = refused;
                }
            }
            // (What was refused will likely be again, and the primary makes a copy each time.)
            let wait = if self.refused.lock().is_some() {
                refusals += 1;
                asks_again(refusals)
            } else {
                Duration::from_secs(1)
            };
            let stopped = self.stop.notified();
            tokio::select! {
                _ = stopped => return,
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn redis_link(self: &Arc<Self>, conf: &MasterConf) -> anyhow::Result<()> {
        self.links.fetch_add(1, Ordering::SeqCst);
        let failing_over = self.db.failover.lock().as_ref().is_some_and(|f| f.in_progress);
        // What's here is too much already: going on from it can only be refused again. All of the primary's
        // data, as it is by now, may fit.
        let whole = !failing_over && self.room().await?.is_full();
        self.set_state("connecting");
        let sock = match tokio::time::timeout(Duration::from_secs(60), conf.connect()).await? {
            Ok(s) => s,
            // It would never take over: go back to being the primary.
            Err(e) if e.is::<NotPublic>() && self.db.failover.lock().as_ref().is_some_and(|f| f.in_progress) => {
                abort_failover(&self.db, "Failover target isn't at a public address").await;
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        sock.set_nodelay(true)?;
        let (mut rd, mut wr) = sock.into_split();
        let mut buf = BytesMut::with_capacity(64 << 10);
        self.set_state("handshake");
        // PING first: an authentication error is fine at this point.
        send(&mut wr, &[b"PING"]).await?;
        let pong = read_line(&mut rd, &mut buf).await?;
        if pong.starts_with('-') && !(pong.starts_with("-NOAUTH") || pong.starts_with("-NOPERM") || pong.starts_with("-ERR operation not permitted")) {
            anyhow::bail!("error reply to PING from master: '{pong}'");
        }
        if let Some(pass) = &conf.pass {
            match &conf.user {
                Some(u) => send(&mut wr, &[b"AUTH", u.as_bytes(), pass.as_bytes()]).await?,
                None => send(&mut wr, &[b"AUTH", pass.as_bytes()]).await?,
            }
            let r = read_line(&mut rd, &mut buf).await?;
            if r.starts_with('-') {
                anyhow::bail!("unable to AUTH to MASTER: {r}");
            }
        }
        let port = conf.listening_port.to_string();
        send(&mut wr, &[b"REPLCONF", b"listening-port", port.as_bytes()]).await?;
        read_line(&mut rd, &mut buf).await?;
        send(&mut wr, &[b"REPLCONF", b"capa", b"eof", b"capa", b"psync2"]).await?;
        read_line(&mut rd, &mut buf).await?;
        // Continue our own history: after REPLICAOF NO ONE elsewhere, or a reconnect.
        let (replid, offset) = {
            // (Together, as a copy sets them.)
            let replid = self.db.replid.lock();
            (replid.clone(), self.applied() + 1)
        };
        // Its turn first, if it's to be all of it: the primary would make a copy for nothing. (Only of one that
        // is there: who can't be reached takes nobody's turn.)
        let mut turn = None;
        if (whole || !failing_over && !self.goes_on.load(Ordering::SeqCst)) && self.db.copies.get().is_some() {
            let waiting = self.turn();
            tokio::pin!(waiting);
            let mut tick = tokio::time::interval(STILL_THERE);
            tick.tick().await;
            turn = loop {
                tokio::select! {
                    t = &mut waiting => break t?,
                    _ = tick.tick() => {
                        send(&mut wr, &[b"PING"]).await?;
                        // (Its turn may have come meanwhile, and nobody else has it then.)
                        tokio::time::timeout(STILL_THERE, read_line(&mut rd, &mut buf)).await??;
                    }
                }
            };
        }
        let (replid, off) = if whole { ("?".to_string(), "-1".to_string()) } else { (replid, offset.to_string()) };
        if failing_over {
            send(&mut wr, &[b"PSYNC", replid.as_bytes(), off.as_bytes(), b"FAILOVER"]).await?;
        } else {
            send(&mut wr, &[b"PSYNC", replid.as_bytes(), off.as_bytes()]).await?;
        }
        let reply = in_turn(turn.as_ref(), &self.gave_way, read_reply(&mut rd, &mut buf)).await?;
        if !reply.starts_with("+FULLRESYNC ") {
            // There's no copy, so it's somebody else's turn, for as long as this link is up.
            turn = None;
        }
        if let Some(rest) = reply.strip_prefix("+FULLRESYNC ") {
            let mut it = rest.split(' ');
            let (Some(id), Some(off)) = (it.next(), it.next().and_then(|o| o.trim().parse::<u64>().ok())) else {
                anyhow::bail!("bad FULLRESYNC reply: {reply}");
            };
            if off > i64::MAX as u64 / 2 {
                return Err(Refused("the primary's replication offset is out of range".into()).into());
            }
            // The same history: the same server, with whatever it has now.
            let another = self.history.lock().as_ref().is_some_and(|h| !h.eq_ignore_ascii_case(id));
            let without = (redis_engine::util::now_ms() as u64).saturating_sub(self.last_contact.load(Ordering::Relaxed));
            if another && without > WAITS_FOR_PRIMARY_MS {
                return Err(unasked("the primary was out of reach for over a day"));
            }
            if turn.is_none()
                && let Some(copies) = self.db.copies.get()
            {
                // (The primary no longer has what comes after. Next time it's known.)
                self.goes_on.store(false, Ordering::SeqCst);
                turn = copies.at_once(&self.db.id, self.copy_takes().await?, self.gave_way.load(Ordering::Relaxed)).await;
                anyhow::ensure!(turn.is_some(), "its copy has to wait for its turn");
            }
            self.set_state("sync");
            self.syncing.store(true, Ordering::Relaxed);
            // (Asked for again: a `REPLICAOF` in between leaves this one to it.)
            *self.refused.lock() = None;
            // (A script may hold the engine.)
            let db = self.db.clone();
            let cfg = tokio::task::spawn_blocking(move || db.engine(0).cfg.clone()).await?;
            let limit = copy_limit(&cfg);
            let payload = in_turn(turn.as_ref(), &self.gave_way, read_payload(&mut rd, &mut buf, limit, turn.as_ref())).await?;
            self.db.io.repl_in.fetch_add(payload.len() as u64, Ordering::Relaxed);
            // (The primary takes a replica that says nothing for `repl-timeout` for a dead one.)
            let taken = {
                let fresh = Database::new(self.db.id.clone(), cfg, 1);
                let taking = self.clone().take_over(id.to_string(), off, fresh, payload, limit, another, turn.take());
                tokio::pin!(taking);
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        r = &mut taking => break r?,
                        _ = tick.tick() => wr.write_all(b"\n").await?,
                    }
                }
            };
            anyhow::ensure!(taken, "the copy isn't wanted any more: this server is no replica now, or the database left it");
            self.syncing.store(false, Ordering::Relaxed);
        } else if let Some(rest) = reply.strip_prefix("+CONTINUE") {
            let id = rest.trim();
            if !id.is_empty() && !id.eq_ignore_ascii_case(&replid) {
                // The primary's history continues under a new id (it was promoted).
                let _turn = self.db.following.lock().await;
                anyhow::ensure!(self.is_followed(), "this server follows somebody else, or nobody, by now");
                let offset = self.applied();
                let mut cur = self.db.replid.lock();
                *self.db.replid2.lock() = Some((std::mem::replace(&mut *cur, id.to_string()), offset + 1));
            }
        } else {
            if failing_over {
                abort_failover(&self.db, "Failover target rejected psync request").await;
                return Ok(());
            }
            anyhow::bail!("unexpected reply to PSYNC from master: {reply}");
        }
        // (A copy whose link broke before all of it was stored.)
        if let Some(shipper) = self.shipper() {
            anyhow::ensure!(shipper.settled(&self.db).await?, "the database left this server");
            // After a FAILOVER, it's only from here on that the target is followed.
            let _turn = self.db.following.lock().await;
            anyhow::ensure!(self.is_followed(), "this server follows somebody else, or nobody, by now");
            let history = self.db.replid.lock().clone();
            let (whom, at) = (conf.whom(Some(history)), self.db.position());
            if shipper.keeps_follows()
                && (shipper.follows(&self.db) != Entry::Primary(whom.clone()) || shipper.position(&self.db) != at)
                && let Err(e) = shipper.follow(&self.db, Some(&whom), at).await
            {
                // (The target is a primary by now, and wouldn't accept it again.)
                anyhow::ensure!(failing_over, e);
                tracing::warn!(db = self.db.id, error = %e, "whom a redis database follows since a failover isn't stored yet");
            }
        }
        if failing_over {
            // The target took over: the failover is complete.
            self.db.clear_failover();
        }
        *self.refused.lock() = None;
        *self.history.lock() = Some(self.db.replid.lock().clone());
        self.goes_on.store(true, Ordering::SeqCst);
        self.gave_way.store(0, Ordering::Relaxed);
        self.up.store(true, Ordering::SeqCst);
        self.connected.store(true, Ordering::SeqCst);
        self.set_state("connected");
        let now = redis_engine::util::now_ms() as u64;
        self.link_changed.store(now, Ordering::Relaxed);
        self.last_contact.store(now, Ordering::Relaxed);
        let ack = |off: u64| {
            let s = off.to_string();
            let mut out = BytesMut::new();
            redis_proto::encode_command([b"REPLCONF".as_slice(), b"ACK", s.as_bytes()], &mut out);
            out
        };
        wr.write_all(&ack(self.applied())).await?;
        let mut held = Held::new(self.selected.load(Ordering::SeqCst));
        // (With the copy, if there was one.)
        let mut room = self.room().await?;
        let n = buf.len();
        for o in self.apply_redis(&mut buf, n, &mut held, &mut room).await? {
            wr.write_all(&ack(o)).await?;
        }
        room.check(buf.len())?;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                r = rd.read_buf(&mut buf) => {
                    let n = r?;
                    if n == 0 {
                        anyhow::bail!("master closed the link");
                    }
                    self.db.io.repl_in.fetch_add(n as u64, Ordering::Relaxed);
                    self.last_contact.store(redis_engine::util::now_ms() as u64, Ordering::Relaxed);
                    for o in self.apply_redis(&mut buf, n, &mut held, &mut room).await? {
                        wr.write_all(&ack(o)).await?;
                    }
                    room.check(buf.len())?;
                }
                _ = tick.tick() => {
                    if let Some(eng) = self.db.try_engine(0) {
                        room.look(&eng);
                    }
                    room.check(buf.len())?;
                    wr.write_all(&ack(self.applied())).await?;
                    let idle = redis_engine::util::now_ms() as u64 - self.last_contact.load(Ordering::Relaxed);
                    if idle > 60_000 {
                        anyhow::bail!("MASTER timeout: no data nor PING received");
                    }
                }
            }
        }
    }

    /// Its turn to take a copy ([`crate::copies`]), as soon as that comes. `None`: they don't take turns here.
    async fn turn(&self) -> anyhow::Result<Option<Turn>> {
        let Some(copies) = self.db.copies.get() else { return Ok(None) };
        let takes = self.copy_takes().await?;
        // (Until it's here, or the link is stopped.)
        let _waits = WaitsHere { of: self, since: redis_engine::util::now_ms() as u64 };
        self.waits.store(true, Ordering::Relaxed);
        Ok(Some(copies.turn(&self.db.id, takes, self.gave_way.load(Ordering::Relaxed)).await))
    }

    /// What a copy may take while it's made: how much comes isn't known before.
    async fn copy_takes(&self) -> anyhow::Result<usize> {
        let room = self.room().await?;
        Ok(room.max.map_or(usize::MAX, |max| TIMES.saturating_mul(max as usize)))
    }

    /// Whether it's still this link that the database follows somebody with.
    fn is_followed(&self) -> bool {
        self.db.upstream.lock().as_ref().is_some_and(|u| std::ptr::eq(u.follower.as_ptr(), self))
    }

    /// (A script may hold the engine.)
    async fn room(&self) -> anyhow::Result<Room> {
        let db = self.db.clone();
        Ok(tokio::task::spawn_blocking(move || Room::of(&db.engine(0))).await?)
    }

    /// Who stores this database, if anybody does.
    fn shipper(&self) -> Option<Arc<crate::persist::Shipper>> {
        self.db.durability.lock().as_ref()?.shipper.upgrade()
    }

    /// The database becomes what `payload` holds, a full copy of the primary's at its offset `off` of
    /// history `replid`, read into `fresh`: stored first, where it's stored at all
    /// ([`crate::persist::Shipper::replace`]). False: it stays as it is, following somebody else or
    /// nobody by now, or being unloaded. `another`: it's of another history than what's here.
    #[allow(clippy::too_many_arguments)]
    async fn take_over(self: Arc<Self>, replid: String, off: u64, fresh: Arc<Database>, payload: Bytes, limit: Option<u64>, another: bool, turn: Option<Turn>) -> anyhow::Result<bool> {
        let link = self.links.load(Ordering::SeqCst);
        let (into, me) = (fresh.clone(), self.clone());
        // (Its turn is over once it's stored.)
        let (backlog, _turn) = tokio::task::spawn_blocking(move || {
            load_full(&into, &payload, limit)?;
            if let Some(t) = &turn {
                t.takes(TIMES.saturating_mul(into.used_memory()));
            }
            if another
                && let Some(why) = crate::follows::strange(&me.db.engine(0), &into.engine(0))
            {
                return Err(unasked(why));
            }
            // Like Redis replicas, keep a backlog: our replicas, and a failover, continue from it.
            anyhow::Ok((ensure_backlog(&me.db), turn))
        })
        .await??;
        let me = self.clone();
        let wanted = move |engine: &redis_engine::Engine| {
            let followed = me.is_followed();
            // (What runs on a blocking thread goes on when the link that began it has ended.)
            engine.replica && followed && me.links.load(Ordering::SeqCst) == link
        };
        let me = self.clone();
        let commit = move || {
            let at = me.db.copied(off);
            backlog.reset(at);
            {
                let mut id = me.db.replid.lock();
                *id = replid;
                me.applied.store(off, Ordering::SeqCst);
            }
            *me.db.replid2.lock() = None;
            me.selected.store(0, Ordering::SeqCst);
            // Our replicas have the data from before.
            me.db.replicas_reset.notify_waiters();
            at
        };
        if let Some(shipper) = self.shipper() {
            return shipper.replace(&self.db, fresh, wanted, commit).await;
        }
        tokio::task::spawn_blocking(move || {
            {
                let (mut dst, mut src) = (self.db.engine(0), fresh.engine(0));
                if !wanted(&dst) {
                    return Ok(false);
                }
                super::move_in(&mut dst, &mut src)?;
                dst.take_effects();
                commit();
            }
            drop(fresh);
            Ok(true)
        })
        .await?
    }

    /// Apply what's whole of what came, the last `n` bytes of it now: commands, and transactions once their
    /// `EXEC` is there. Every byte counts in the offset, PINGs and `REPLCONF GETACK` included; returns the
    /// offsets GETACKs asked to acknowledge. `room` learns what the database takes with them.
    async fn apply_redis(self: &Arc<Self>, buf: &mut BytesMut, n: usize, held: &mut Held, room: &mut Room) -> anyhow::Result<Vec<u64>> {
        held.raw.extend_from_slice(&buf[buf.len() - n..]);
        let mut acks = Vec::new();
        let limits = redis_proto::Limits { authenticated: true, ..Default::default() };
        loop {
            let before = buf.len();
            let Some(args) = redis_proto::parse_request(buf, limits).map_err(|e| anyhow::anyhow!("corrupt stream: {e}"))? else { break };
            // (What's held isn't acknowledged.)
            if let [c, what, ..] = &args[..]
                && eq(c, "replconf")
                && eq(what, "getack")
                && !held.open
            {
                acks.push(self.applied() + held.parsed as u64);
            }
            held.take(args, before - buf.len())?;
        }
        if let Some(whole) = held.whole() {
            // (A large one takes a while, and others need this thread. Nobody asks from `applied` meanwhile: only
            // a stop ends this wait, there's no next link of this follower's then, and another's waits for the
            // engine first, see [`Follower::follow_redis`].)
            let here = if whole.raw.len() > LARGE || whole.may_last() { Err(whole) } else { self.apply_here(whole) };
            let looked = match here {
                Ok(done) => done?,
                Err(whole) => {
                    let me = self.clone();
                    tokio::task::spawn_blocking(move || {
                        // (Before any of it is applied: it isn't in our log either then.)
                        let (cfg, room) = {
                            let eng = me.db.engine(0);
                            (eng.cfg.clone(), eng.scripting.functions_room(&eng.cfg, |_| false))
                        };
                        redis_engine::commands::scripting::loads_end(&whole.effects, &cfg, room, super::LIBRARY_MS, super::LIBRARIES_MS)
                            .map_err(|e| Refused(format!("the primary's function libraries can't be loaded here: {e}")))?;
                        me.apply_whole(me.db.engine(0), whole)
                    })
                    .await??
                }
            };
            (room.used, room.max) = (looked.used, looked.max);
        }
        Ok(acks)
    }

    /// [`Follower::apply_whole`] if nobody has the engine; else here it is again.
    fn apply_here(&self, whole: Whole) -> Result<anyhow::Result<Room>, Whole> {
        match self.db.try_engine(0) {
            Some(eng) => Ok(self.apply_whole(eng, whole)),
            None => Err(whole),
        }
    }

    /// In one go, for who reads here, for our log and for our replicas.
    fn apply_whole(&self, mut eng: EngineGuard<'_>, whole: Whole) -> anyhow::Result<Room> {
        // (Nobody waits for this link when somebody else is followed from now on, or nobody.)
        anyhow::ensure!(eng.replica && self.is_followed(), "this server follows somebody else, or nobody, by now");
        if !whole.effects.is_empty() {
            eng.apply_all(&whole.effects);
        }
        // Our stream is the primary's, byte for byte (not the effects re-encoded), so our
        // replicas and backlog continue it, also after a failover.
        eng.take_effects();
        let bytes = whole.raw.len() as u64;
        self.db.publish_bytes(whole.raw, whole.db);
        self.selected.store(whole.db, Ordering::SeqCst);
        self.applied.fetch_add(bytes, Ordering::SeqCst);
        Ok(Room::of(&eng))
    }
}

/// More than this is applied on a thread that nobody else waits for.
const LARGE: usize = 1 << 20;

/// What came of a primary's stream and isn't applied: a command that isn't all there, and a transaction until
/// its `EXEC` is. (A script's writes come as one, too.) So nobody sees half of one here, and neither our log
/// nor our position ends in the middle of it. It's the link's: when that ends, the primary sends all of it
/// again.
struct Held {
    /// Byte for byte, from where the database is on.
    raw: BytesMut,
    /// Of `raw`, what's parsed, and what that comes to.
    parsed: usize,
    effects: Vec<redis_engine::Effect>,
    db: u16,
    /// Between a `MULTI` and its `EXEC`.
    open: bool,
    /// That one is too large to be held: it's applied as it comes.
    through: bool,
    /// What's held of it takes so much.
    takes: usize,
    /// Up to here it's whole: bytes, effects, and the logical database it's in then.
    whole: usize,
    whole_effects: usize,
    whole_db: u16,
}

/// What's applied in one go.
struct Whole {
    raw: Bytes,
    effects: Vec<redis_engine::Effect>,
    db: u16,
}

impl Whole {
    /// What leaves its core's thread for a client too, and libraries of functions.
    fn may_last(&self) -> bool {
        self.effects.iter().any(|e| crate::conn::may_last(&e.args) || e.args.first().is_some_and(|n| eq(n, "function")))
    }
}

impl Held {
    /// A transaction that takes more isn't held.
    const MOST: usize = 32 << 20;
    /// What an effect and an argument take beside their bytes.
    const EACH: usize = 64;

    fn new(db: u16) -> Held {
        Held { raw: BytesMut::new(), parsed: 0, effects: Vec::new(), db, open: false, through: false, takes: 0, whole: 0, whole_effects: 0, whole_db: db }
    }

    /// The next command, `len` bytes of the stream.
    fn take(&mut self, args: Vec<Bytes>, len: usize) -> anyhow::Result<()> {
        self.parsed += len;
        // (The bytes are there twice, as they came and in the effects.)
        self.takes += 2 * len + (args.len() + 1) * Self::EACH;
        anyhow::ensure!(!redis_engine::commands::bitmaps::beyond_any(&args), "the primary has a string longer than 512 MB");
        match &args[..] {
            [] => {}
            [c, ..] if eq(c, "replconf") || eq(c, "ping") => {}
            [c, db] if eq(c, "select") => self.db = std::str::from_utf8(db)?.parse()?,
            [c] if eq(c, "multi") => self.open = true,
            // (No primary sends a `DISCARD`. The log and our replicas have the bytes, and don't know one either.)
            [c] if eq(c, "exec") || eq(c, "discard") => (self.open, self.through) = (false, false),
            _ => self.effects.push(redis_engine::Effect { db: self.db, args }),
        }
        self.through |= self.open && self.takes > Self::MOST;
        if !self.open || self.through {
            (self.whole, self.whole_effects, self.whole_db, self.takes) = (self.parsed, self.effects.len(), self.db, 0);
        }
        Ok(())
    }

    /// What's whole by now, to be applied.
    fn whole(&mut self) -> Option<Whole> {
        if self.whole == 0 {
            return None;
        }
        let held = self.effects.split_off(self.whole_effects);
        let whole = Whole { raw: self.raw.split_to(self.whole).freeze(), effects: std::mem::replace(&mut self.effects, held), db: self.whole_db };
        self.parsed -= self.whole;
        (self.whole, self.whole_effects) = (0, 0);
        Some(whole)
    }
}

/// The primary's data isn't taken, and why: asking again soon is no use.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Whoever waits for its turn asks its primary so often whether it's still there.
const STILL_THERE: Duration = Duration::from_secs(10);

/// What a copy takes while it's made, in times of its data: what came, the keys, and the snapshot of them.
/// (Measured of a Valkey: 3.3 times for large values that compress to a bit more than half, 1.4 for a million
/// small keys.)
const TIMES: usize = 4;

/// Until it's dropped, a link waits for its turn. That's no time without its primary.
struct WaitsHere<'a> {
    of: &'a Follower,
    since: u64,
}

impl Drop for WaitsHere<'_> {
    fn drop(&mut self) {
        let waited = (redis_engine::util::now_ms() as u64).saturating_sub(self.since);
        self.of.waits.store(false, Ordering::Relaxed);
        for t in [&self.of.link_changed, &self.of.last_contact] {
            // (0: never.)
            let _ = t.try_update(Ordering::Relaxed, Ordering::Relaxed, |at| (at > 0).then(|| at + waited));
        }
    }
}

/// A copy that would begin by itself, and shouldn't.
fn unasked(why: &str) -> anyhow::Error {
    Refused(format!("{why}: the same REPLICAOF once more takes its data all the same")).into()
}

/// How long until the primary is asked again, after its data was refused `refusals` times without
/// [`STEADY_MS`] of a link in between: a minute, then twice as long each time, up to an hour.
fn asks_again(refusals: u32) -> Duration {
    Duration::from_secs((60 << (refusals - 1).min(6)).min(3600))
}

/// The most a copy of a primary may take here: the memory the database may have.
fn copy_limit(cfg: &redis_engine::Config) -> Option<u64> {
    Some(if cfg.maxmemory_cap > 0 { cfg.maxmemory_cap } else { cfg.maxmemory }).filter(|n| *n > 0)
}

/// What a copy may take of `max`: a primary whose own maximum is the same can count a little more here.
fn with_room(max: u64) -> u64 {
    max + max / 8
}

/// Whether what a primary goes on sending still fits. The link ends as refused when it hasn't for a while
/// ([`Room::WHILE`]), or by far. What's here stays, and can be read.
struct Room {
    /// The memory the database takes, and may take (`None`: any).
    used: u64,
    max: Option<u64>,
    over: Option<Instant>,
}

impl Room {
    /// (Much can be written and removed again in one go.)
    const WHILE: Duration = Duration::from_secs(5);

    fn of(eng: &redis_engine::Engine) -> Room {
        Room { used: eng.used_memory() as u64, max: copy_limit(&eng.cfg), over: None }
    }

    fn look(&mut self, eng: &redis_engine::Engine) {
        (self.used, self.max) = (eng.used_memory() as u64, copy_limit(&eng.cfg));
    }

    fn fits(&self, bytes: u64) -> bool {
        self.max.is_none_or(|max| bytes <= with_room(max))
    }

    fn is_full(&self) -> bool {
        !self.fits(self.used)
    }

    /// `waiting`: bytes of a command that isn't all there yet. None that fits is longer than the database
    /// may be.
    fn check(&mut self, waiting: usize) -> anyhow::Result<()> {
        let Some(max) = self.max else { return Ok(()) };
        if !self.fits(waiting as u64) {
            return Err(too_large(max));
        }
        if !self.is_full() {
            self.over = None;
            return Ok(());
        }
        let since = *self.over.get_or_insert_with(Instant::now);
        if self.used > max + max / 4 || since.elapsed() >= Self::WHILE {
            return Err(too_large(max));
        }
        Ok(())
    }
}

/// A link that was up for so long starts counting refusals anew.
const STEADY_MS: u64 = 3_600_000;

fn too_large(limit: u64) -> anyhow::Error {
    Refused(format!("the primary's data takes more than the {} MB of memory this database may have", limit >> 20)).into()
}

/// So long a database that follows a primary outside waits for one it can't reach before it may sleep.
const WAITS_FOR_PRIMARY_MS: u64 = 86_400_000;

/// Whether the database follows a primary outside: it's in use then, whether or not anybody is connected.
/// Not one that has been without its primary for a day (since it began to follow, if it never reached it):
/// nobody seems to be moving anything.
pub fn follows(db: &Database) -> bool {
    let Some(f) = db.upstream.lock().as_ref().filter(|u| u.user).and_then(|u| u.follower.upgrade()) else { return false };
    let without = (redis_engine::util::now_ms() as u64).saturating_sub(f.link_changed.load(Ordering::Relaxed));
    f.connected.load(Ordering::SeqCst) || f.syncing.load(Ordering::Relaxed) || f.waits.load(Ordering::Relaxed) || without < WAITS_FOR_PRIMARY_MS
}

/// When a primary outside that the database follows was last heard (Unix ms), if it ever was.
pub fn heard_ms(db: &Database) -> Option<u64> {
    let f = db.upstream.lock().as_ref().filter(|u| u.user).and_then(|u| u.follower.upgrade())?;
    Some(f.last_contact.load(Ordering::Relaxed)).filter(|ms| *ms > 0)
}

/// Whether following somebody went well in this stay: the link was up, or what the primary has was refused.
/// (What it takes to load all of it is behind us.)
pub fn went_well(db: &Database) -> bool {
    let f = db.upstream.lock().as_ref().filter(|u| u.user).and_then(|u| u.follower.upgrade());
    f.is_some_and(|f| f.up.load(Ordering::SeqCst) || f.refused.lock().is_some())
}

/// Whether the database waits for its turn to take a copy of its primary's data.
pub fn waits(db: &Database) -> bool {
    let f = db.upstream.lock().as_ref().filter(|u| u.user).and_then(|u| u.follower.upgrade());
    f.is_some_and(|f| f.waits.load(Ordering::Relaxed))
}

/// The link to a primary outside ends with the database's stay on this server: it holds all of its data.
pub fn stop_following(db: &Database) {
    if let Some(f) = db.upstream.lock().as_ref().and_then(|u| u.follower.upgrade()) {
        f.stop();
    }
}

async fn send(wr: &mut (impl AsyncWrite + Unpin), args: &[&[u8]]) -> anyhow::Result<()> {
    let mut out = BytesMut::new();
    redis_proto::encode_command(args, &mut out);
    wr.write_all(&out).await?;
    Ok(())
}

/// No answer in the handshake comes near it.
const MAX_LINE: usize = 64 << 10;

/// `reads`, for as long as its turn is: a primary that lets the others wait too long loses it, whatever it's
/// at (`gave_way` counts that).
async fn in_turn<T>(turn: Option<&Turn>, gave_way: &AtomicU32, reads: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    let Some(turn) = turn else { return reads.await };
    tokio::select! {
        r = reads => r,
        () = turn.gives_way() => {
            let times = gave_way.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::info!(db = turn.db(), times, "the copy of a redis primary that comes too slowly gives way to others that wait");
            anyhow::bail!("others wait to take their copies, and this one came too slowly")
        }
    }
}

/// The next line that isn't a keepalive.
async fn read_reply(rd: &mut (impl AsyncRead + Unpin), buf: &mut BytesMut) -> anyhow::Result<String> {
    loop {
        let l = read_line(rd, buf).await?;
        if !l.is_empty() {
            return Ok(l);
        }
    }
}

/// One reply line without its CRLF (a bare `\n` keepalive reads as an empty line).
async fn read_line(rd: &mut (impl AsyncRead + Unpin), buf: &mut BytesMut) -> anyhow::Result<String> {
    loop {
        if let Some(p) = buf.iter().position(|&c| c == b'\n') {
            let l = buf.split_to(p + 1);
            let l = l.strip_suffix(b"\n").unwrap_or(&l);
            let l = l.strip_suffix(b"\r").unwrap_or(l);
            return Ok(String::from_utf8_lossy(l).into_owned());
        }
        anyhow::ensure!(buf.len() <= MAX_LINE, "bad protocol from MASTER, a line without an end");
        let r = tokio::time::timeout(Duration::from_secs(60), rd.read_buf(buf)).await??;
        if r == 0 {
            anyhow::bail!("master closed the link");
        }
    }
}

/// The snapshot after FULLRESYNC: `$<len>\r\n<bytes>` (disk-based) or `$EOF:<mark>\r\n<bytes><mark>`
/// (diskless), after any `\n` keepalives sent while the primary prepares it. One larger than `limit` (and
/// some room) is refused, as soon as that shows.
async fn read_payload(rd: &mut (impl AsyncRead + Unpin), buf: &mut BytesMut, limit: Option<u64>, turn: Option<&Turn>) -> anyhow::Result<Bytes> {
    let came = |n: usize| {
        if let Some(t) = turn {
            t.read(n);
        }
    };
    let all_came = || {
        if let Some(t) = turn {
            t.is_here();
        }
    };
    let header = loop {
        let l = read_line(rd, buf).await?;
        if !l.is_empty() {
            break l;
        }
    };
    let within = |n: u64| limit.filter(|max| n > with_room(*max)).map_or(Ok(()), |max| Err(too_large(max)));
    let Some(spec) = header.strip_prefix('$') else { anyhow::bail!("bad protocol from MASTER, the first byte is not '$': {header}") };
    if let Some(mark) = spec.strip_prefix("EOF:") {
        let mark = mark.as_bytes().to_vec();
        if mark.len() != 40 {
            anyhow::bail!("bad EOF mark from MASTER");
        }
        loop {
            if buf.len() >= mark.len() && buf.ends_with(&mark) {
                let mut data = buf.split();
                data.truncate(data.len() - mark.len());
                all_came();
                return Ok(data.freeze());
            }
            within((buf.len() as u64).saturating_sub(mark.len() as u64))?;
            came(buf.len());
            if tokio::time::timeout(Duration::from_secs(60), rd.read_buf(buf)).await?? == 0 {
                anyhow::bail!("master closed the link during the transfer");
            }
        }
    }
    let len: usize = spec.trim().parse()?;
    within(len as u64)?;
    while buf.len() < len {
        came(buf.len());
        if tokio::time::timeout(Duration::from_secs(60), rd.read_buf(buf)).await?? == 0 {
            anyhow::bail!("master closed the link during the transfer");
        }
    }
    all_came();
    Ok(buf.split_to(len).freeze())
}

/// Read a full resynchronization's RDB into `db`, an empty database: keys and function libraries. It's
/// refused as soon as it takes more memory than `limit`.
fn load_full(db: &Database, data: &[u8], limit: Option<u64>) -> anyhow::Result<()> {
    let now = redis_engine::util::now_ms();
    let mut eng = db.engine(0);
    let cfg = eng.cfg.clone();
    let mut functions = Vec::new();
    let (mut over, mut beyond) = (false, None);
    let loaded = rdb::load(data, &cfg, |it| {
        match it {
            LoadItem::Function(code) => functions.push(code),
            LoadItem::Entry { db, key, entry } if !entry.expired(now) => {
                let Some(d) = eng.dbs.get_mut(db) else {
                    beyond = Some(db);
                    return Err(RdbError::Corrupt("a logical database there is none of"));
                };
                if !d.keys.contains_key(&key[..]) {
                    d.insert_new(&key, entry);
                }
                over = limit.is_some_and(|max| eng.used_memory() as u64 > with_room(max));
                if over {
                    return Err(RdbError::Corrupt("more than fits"));
                }
            }
            _ => {}
        }
        Ok::<(), RdbError>(())
    });
    if let Some(max) = limit.filter(|max| over || eng.used_memory() as u64 > with_room(*max)) {
        return Err(too_large(max));
    }
    if let Some(i) = beyond {
        return Err(Refused(format!("the primary has data in logical database {i}, and there are {} here", eng.dbs.len())).into());
    }
    loaded.map_err(|e| Refused(format!("the primary's data can't be read here: {e}")))?;
    let room = eng.scripting.functions_room(&cfg, |_| true);
    eng.scripting
        .restore_libraries_within(&functions, redis_engine::commands::scripting::RestorePolicy::Flush, super::LIBRARY_MS, super::LIBRARIES_MS, room)
        .map_err(|e| Refused(format!("the primary's function libraries can't be loaded here: {e}")))?;
    eng.take_effects();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<Bytes> {
        s.iter().map(|a| Bytes::copy_from_slice(a.as_bytes())).collect()
    }

    #[test]
    fn acks() {
        assert_eq!(parse_ack(&args(&["REPLCONF", "ACK", "42"])), Some(42));
        assert_eq!(parse_ack(&args(&["REPLCONF", "ACK", "42", "FACK", "40"])), Some(42));
        assert_eq!(parse_ack(&args(&["PING"])), None);
    }

    /// A primary that only sends keepalives, before its copy or instead of an answer, has its turn for five
    /// minutes while others wait, and not for good.
    #[tokio::test(start_paused = true)]
    async fn keepalives_dont_keep_a_turn() {
        let copies = crate::copies::Copies::new(0);
        let turn = copies.turn("a", usize::MAX, 0).await;
        let next = tokio::spawn({
            let copies = copies.clone();
            async move { copies.turn("b", usize::MAX, 0).await }
        });
        let (mut far, near) = tokio::io::duplex(64);
        tokio::spawn(async move {
            while far.write_all(b"\n").await.is_ok() {
                tokio::time::sleep(Duration::from_secs(50)).await;
            }
        });
        let (mut rd, _wr) = tokio::io::split(near);
        let (mut buf, gave_way, began) = (BytesMut::new(), AtomicU32::new(0), tokio::time::Instant::now());
        let answer = in_turn(Some(&turn), &gave_way, read_reply(&mut rd, &mut buf));
        assert!(tokio::time::timeout(Duration::from_secs(3600), answer).await.expect("its turn ends").is_err());
        assert_eq!((gave_way.load(Ordering::Relaxed), began.elapsed().as_secs() / 60), (1, 5));
        drop(turn);
        next.await.unwrap();
    }

    fn incr() -> BytesMut {
        let mut b = BytesMut::new();
        redis_proto::encode_command([b"INCR".as_slice(), b"count"], &mut b);
        b
    }

    /// `db` follows somebody from now on, and no link begins.
    fn followed(db: &Arc<Database>) -> Arc<Follower> {
        let f = Follower::new(db.clone());
        f.is_the_one("h", 1);
        f
    }

    /// What a link has read and waits to apply is applied while it's the one that's followed, and not later.
    #[tokio::test]
    async fn only_the_link_thats_followed_applies() {
        for nobody in [false, true] {
            let db = Database::new("a", Default::default(), 1);
            ensure_backlog(&db);
            let old = followed(&db);
            let (mut room, mut held) = (old.room().await.unwrap(), Held::new(0));
            let n = incr().len();
            old.apply_redis(&mut incr(), n, &mut held, &mut room).await.unwrap();
            let there = (db.total_keys(), db.repl_offset());
            let _new = match nobody {
                true => {
                    unset_master(&db);
                    None
                }
                false => Some(followed(&db)),
            };
            assert!(old.apply_redis(&mut incr(), n, &mut held, &mut room).await.is_err());
            assert_eq!((db.total_keys(), db.repl_offset()), there, "nobody: {nobody}");
            let args = [Bytes::from_static(b"GET"), Bytes::from_static(b"count")];
            assert_eq!(db.engine(0).call(&mut redis_engine::Client::new(1), &args).unwrap_reply(), Reply::bulk(b"1"), "nobody: {nobody}");
        }
    }

    /// The next link goes on from where the last one ended, also when that still had something to apply.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_next_link_goes_on_where_the_last_one_ended() {
        let db = Database::new("a", Default::default(), 1);
        ensure_backlog(&db);
        let next = followed(&db);
        let conf = MasterConf::of(&db, "127.0.0.1".into(), 1, 0);
        let (held, holds) = std::sync::mpsc::channel();
        let last = std::thread::spawn({
            let db = db.clone();
            move || {
                let _engine = db.engine(0);
                held.send(()).unwrap();
                // (The next one has begun by then.)
                std::thread::sleep(Duration::from_millis(300));
                db.publish_bytes(incr().freeze(), 3);
            }
        });
        holds.recv().unwrap();
        tokio::spawn(next.clone().follow_redis(conf));
        tokio::task::spawn_blocking(move || last.join().unwrap()).await.unwrap();
        for _ in 0..100 {
            if next.applied() == db.repl_offset() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!((next.applied(), next.selected.load(Ordering::SeqCst)), (db.repl_offset(), 3));
        next.stop();
    }

    /// A transaction is whole with its `EXEC`. One that's too large goes on as it comes, and the next one is
    /// held again.
    #[test]
    fn a_transaction_is_held_until_its_exec() {
        let value = "x".repeat(1 << 20);
        let mut held = Held::new(0);
        let take = |held: &mut Held, a: &[&str]| {
            held.raw.extend_from_slice(&[b'.'; 10]);
            held.take(args(a), 10).unwrap();
            held.whole().map(|w| (w.raw.len(), w.effects.len(), w.db))
        };
        assert_eq!(take(&mut held, &["SET", "a", "v"]), Some((10, 1, 0)));
        for _ in 0..2 {
            assert_eq!((take(&mut held, &["MULTI"]), take(&mut held, &["SELECT", "2"]), take(&mut held, &["SET", "b", "v"])), (None, None, None));
            assert_eq!((held.whole_db, take(&mut held, &["EXEC"])), (0, Some((40, 1, 2))));
            assert_eq!(take(&mut held, &["SELECT", "0"]), Some((10, 0, 0)));
            // What the log would make of a `DISCARD`: the same as of an `EXEC`.
            assert_eq!((take(&mut held, &["MULTI"]), take(&mut held, &["SELECT", "5"]), take(&mut held, &["SET", "c", "v"])), (None, None, None));
            assert_eq!(take(&mut held, &["DISCARD"]), Some((40, 1, 5)));
            assert_eq!(take(&mut held, &["SELECT", "0"]), Some((10, 0, 0)));
            // (An `EXEC` alone: the log ended inside one before.)
            assert_eq!(take(&mut held, &["EXEC"]), Some((10, 0, 0)));
            // Too large. (What it takes is counted by its length here.)
            assert_eq!(take(&mut held, &["MULTI"]), None);
            held.take(args(&["SET", "d", &value]), Held::MOST).unwrap();
            assert_eq!((held.whole_effects, held.open), (1, true));
            held.raw.resize(held.parsed, b'.');
            assert!(held.whole().is_some());
            assert_eq!((take(&mut held, &["SET", "e", "v"]), take(&mut held, &["EXEC"])), (Some((10, 1, 0)), Some((10, 0, 0))));
        }
    }

    /// Who ends a link before it began (a script holds the engine) finds the positions as they were: the log's
    /// goes on, and so does the one that replicas ask by.
    #[tokio::test]
    async fn a_link_that_never_began_moves_nothing() {
        let db = Database::new("a", Default::default(), 1);
        ensure_backlog(&db);
        db.copied(1_000);
        let _next = followed(&db);
        // (The last one still applied what it had.)
        db.publish_bytes(incr().freeze(), 0);
        let was = (db.stream_offset(), db.repl_offset());
        unset_master(&db);
        assert_eq!((db.stream_offset(), db.repl_offset()), was);
        assert_eq!(db.replid2.lock().as_ref().map(|(_, upto)| *upto), Some(was.1 + 1));
    }
}
