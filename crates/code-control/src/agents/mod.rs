//! roll code agents: the relay (docs/code/agents.md). Daemons (`roll agent up`) connect out over
//! one WebSocket each (`link`), and their records are mirrored into control.db (`store`) under an
//! owner-wide cursor, so browsers load a snapshot and stream what changes (`api`). Commands go
//! to the daemon over its link and wait for its reply. The relay never decides anything about a
//! thread: the daemon owns the truth.
//!
//! Everything live (links, the per-owner event channels, commands waiting for a reply) is on the
//! node that serves the owner: in a cluster every `/v1/code/agents/{owner}/…` request and every
//! link of the owner's machines is routed by the lease `agents:<owner id>` (docs/code/cluster.md).

pub mod api;
pub mod automations;
pub mod linear;
pub mod lookup;
pub mod docs;
pub mod endpoints;
pub mod gateway;
mod gateway_alerts;
mod gateway_handover;
pub(crate) mod gateway_links;
pub mod gateway_me;
pub(crate) mod gateway_people;
pub(crate) mod gateway_share;
pub mod public;
mod code;
pub mod endpoint_refs;
mod link;
pub(crate) mod policy;
mod pull;
mod reads;
pub mod sandbox;
pub mod roles;
pub mod share;
pub mod store;
pub mod tunnel;

pub use code::ApiRouter;
pub(crate) use code::{GRANT_PREFIX, check_project_home, grant, grant_for};

use crate::Code;
use agent_proto::{CodeGrant, Command, ErrorCode, Machine, MachineId, RelayFrame, Reply, ReplyError, StreamEvent};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

pub use store::SCHEMA;

/// How long a command waits for the daemon's reply.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long after this node took an owner over a command waits for a machine to reconnect to it.
const MOVED_WAIT: Duration = Duration::from_secs(10);
/// Commands waiting to go out on one link.
const LINK_QUEUE: usize = 1024;
/// Stream frames waiting to go out on one link. Credit keeps what waits within the streams'
/// windows; a stream whose frame finds it full closes.
const STREAM_QUEUE: usize = 4096;
/// Frames of the public address's streams (`public.rs`) waiting to go out on the gateway's
/// machine's link: a queue of their own, so they never fill the one other streams use.
const PUBLIC_QUEUE: usize = 512;
/// Events an owner's channel buffers for slow streams (past it they catch up from the table).
const OWNER_EVENTS: usize = 4096;

/// The relay's live state on this node.
#[derive(Default)]
pub struct Agents {
    links: Mutex<HashMap<String, LinkHandle>>,
    /// Sandboxes' previews: connections, and who was let in lately (`sandbox/ports.rs`).
    pub(crate) previews: sandbox::ports::Previews,
    owners: Mutex<HashMap<String, Arc<OwnerHub>>>,
    /// When this node took each owner's lease: its machines are reconnecting just after.
    taken: Mutex<HashMap<String, tokio::time::Instant>>,
    /// Commands sent and waiting for their reply, by (machine, command id).
    pending: Mutex<HashMap<(String, String), Pending>>,
    next_conn: AtomicU64,
    /// How long a command waits for its reply, in ms (0: [`COMMAND_TIMEOUT`]).
    timeout_ms: AtomicU64,
    /// The task that follows published changes onto their threads runs (`code.rs`).
    following: std::sync::atomic::AtomicBool,
    /// How often it looks, in ms (0: [`code::FOLLOW_EVERY`]).
    follow_ms: AtomicU64,
    follow_wake: Arc<Notify>,
    /// How often an open stream asks again who reads it, in ms (0: [`api::ASK_AGAIN`]).
    ask_again_ms: AtomicU64,
    /// When each thread whose claim is kept alive was last seen working, by (machine, thread):
    /// this node's clock, never the daemon's.
    working: Mutex<HashMap<(String, String), std::time::Instant>>,
    /// How long an idle thread's claim is still kept alive, in ms (0: [`code::WORK_IDLE`]).
    work_idle_ms: AtomicU64,
    /// The mirror's quota, when not [`store::QUOTA`] (tests).
    quota: Mutex<Option<store::Quota>>,
    /// When each machine last did something the relay saw go by (a command for it, terminal
    /// output from it), in ms by machine: the sandbox reconciler folds it into the durable
    /// `last_active_at` at each look.
    touched: Mutex<HashMap<String, i64>>,
    /// When each machine last showed signs of work, in ms: its records, its output, its CPU
    /// (`sandbox/wake.rs`, a thread that's stuck).
    worked: Mutex<HashMap<String, i64>>,
    /// What's known of the work on machines past their end.
    pub(crate) unpushed: sandbox::unpushed::Looks,
    /// Woken whenever a link attaches (a woken sandbox's command waits for its daemon).
    linked: Notify,
    /// The task that asks roll code projects to pull runs (`pull.rs`).
    pulling: std::sync::atomic::AtomicBool,
    /// How often it looks, in ms (0: [`pull::PULL_EVERY`]).
    pull_ms: AtomicU64,
    /// The temporary machines' expiry sweep runs on this node (`roles.rs`).
    expiring: std::sync::atomic::AtomicBool,
    /// How often it looks, in ms (0: [`roles::EXPIRY_EVERY`]).
    expiry_ms: AtomicU64,
    /// Each project's last ask to pull, by (machine, project).
    pulls: Mutex<HashMap<(String, String), pull::Asked>>,
    /// Integration lookups served lately and sources cooling off a rate limit (`lookup.rs`).
    pub(crate) lookups: lookup::Cache,
    /// Relay-forwarded streams (`tunnel.rs`).
    pub tunnels: tunnel::Tunnels,
    /// Sources slowed down at the gateways' public addresses after failed keys (`public.rs`).
    pub(crate) public_failures: public::Failures,
}

struct LinkHandle {
    conn: u64,
    owner_id: String,
    tx: mpsc::Sender<RelayFrame>,
    /// Forwarded streams' frames (binary messages), in order.
    streams: mpsc::Sender<bytes::Bytes>,
    /// The public address's streams' frames ([`PUBLIC_QUEUE`]).
    public: mpsc::Sender<bytes::Bytes>,
    close: Arc<Closer>,
}

/// Why a link was closed from outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kick {
    /// A newer link of the same machine took over.
    Replaced,
    /// The machine was revoked: its token no longer works.
    Revoked,
    /// The owner's agents moved to another node (cluster): reconnect.
    Moved,
}

/// Closes a link from outside, saying why.
#[derive(Default)]
pub(crate) struct Closer {
    notify: Notify,
    reason: Mutex<Option<Kick>>,
}

impl Closer {
    fn kick(&self, why: Kick) {
        self.reason.lock().get_or_insert(why);
        self.notify.notify_one();
    }

    pub(crate) async fn kicked(&self) -> Kick {
        self.notify.notified().await;
        self.reason()
    }

    pub(crate) fn reason(&self) -> Kick {
        self.reason.lock().unwrap_or(Kick::Moved)
    }
}

/// One owner's live events, and the lock that keeps their cursors in order: a change is written
/// and published under it, so streams see cursors ascending.
pub(crate) struct OwnerHub {
    pub(crate) events: broadcast::Sender<Arc<StreamEvent>>,
    pub(crate) order: tokio::sync::Mutex<()>,
}

struct Pending {
    frame: RelayFrame,
    waiters: Vec<oneshot::Sender<Reply>>,
    /// Not the machine's activity (a page reading it): a sandbox isn't kept up for it.
    quiet: bool,
}

/// A link as its task sees it.
pub(crate) struct Attached {
    pub(crate) conn: u64,
    pub(crate) rx: mpsc::Receiver<RelayFrame>,
    pub(crate) streams: mpsc::Receiver<bytes::Bytes>,
    pub(crate) public: mpsc::Receiver<bytes::Bytes>,
    pub(crate) close: Arc<Closer>,
}

/// Machine `id`'s time in `times` is now.
fn note(times: &Mutex<HashMap<String, i64>>, id: &str) {
    let now = code_sql::now_ms();
    let mut times = times.lock();
    if times.len() > 4096 {
        // Older than any window anyone sets.
        times.retain(|_, t| now - *t < 24 * 3_600_000);
    }
    times.insert(id.to_string(), now);
}

impl Agents {
    pub(crate) fn hub(&self, owner_id: &str) -> Arc<OwnerHub> {
        let mut owners = self.owners.lock();
        if owners.len() > 1024 {
            // Owners nobody listens to and no machine of theirs is connected to.
            let links = self.links.lock();
            owners.retain(|o, h| h.events.receiver_count() > 0 || Arc::strong_count(h) > 1 || links.values().any(|l| &l.owner_id == o));
        }
        owners
            .entry(owner_id.to_string())
            .or_insert_with(|| Arc::new(OwnerHub { events: broadcast::channel(OWNER_EVENTS).0, order: tokio::sync::Mutex::new(()) }))
            .clone()
    }

    pub fn online(&self, machine_id: &str) -> bool {
        self.links.lock().contains_key(machine_id)
    }

    /// The machine's link, if it has one: a number no later link has.
    pub(crate) fn link_conn(&self, machine_id: &str) -> Option<u64> {
        self.links.lock().get(machine_id).map(|l| l.conn)
    }

    /// Wait until the machine has a link other than `stale`, until `deadline`: whether it has.
    pub(crate) async fn linked(&self, machine_id: &str, stale: Option<u64>, deadline: tokio::time::Instant) -> bool {
        loop {
            let attached = self.linked.notified();
            tokio::pin!(attached);
            attached.as_mut().enable();
            if self.link_conn(machine_id).is_some_and(|c| Some(c) != stale) {
                return true;
            }
            if tokio::time::timeout_at(deadline, attached).await.is_err() {
                return false;
            }
        }
    }

    /// The machine did something just now (the relay saw it).
    pub(crate) fn touch(&self, machine_id: &str) {
        note(&self.touched, machine_id);
    }

    /// When the relay last saw something done on the machine (this node only).
    pub(crate) fn touched(&self, machine_id: &str) -> Option<i64> {
        self.touched.lock().get(machine_id).copied()
    }

    /// The machine shows signs of work now.
    pub(crate) fn work_seen(&self, machine_id: &str) {
        note(&self.worked, machine_id);
    }

    /// When it last did (this node only).
    pub(crate) fn worked(&self, machine_id: &str) -> Option<i64> {
        self.worked.lock().get(machine_id).copied()
    }

    /// How long commands wait for a daemon's reply (tests shorten it).
    pub fn set_command_timeout(&self, d: Duration) {
        self.timeout_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub(crate) fn command_timeout(&self) -> Duration {
        match self.timeout_ms.load(Ordering::Relaxed) {
            0 => COMMAND_TIMEOUT,
            ms => Duration::from_millis(ms),
        }
    }

    /// How often published changes are looked at again (tests shorten it).
    pub fn set_follow_every(&self, d: Duration) {
        self.follow_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub(crate) fn follow_every(&self) -> Duration {
        match self.follow_ms.load(Ordering::Relaxed) {
            0 => code::FOLLOW_EVERY,
            ms => Duration::from_millis(ms),
        }
    }

    /// How often an open event stream asks again who reads it (tests shorten it).
    pub fn set_ask_again(&self, d: Duration) {
        self.ask_again_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub(crate) fn ask_again(&self) -> Duration {
        match self.ask_again_ms.load(Ordering::Relaxed) {
            0 => api::ASK_AGAIN,
            ms => Duration::from_millis(ms),
        }
    }

    /// How often roll code projects with auto-pull are looked at when nothing lands (tests
    /// shorten it).
    pub fn set_pull_every(&self, d: Duration) {
        self.pull_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub(crate) fn pull_every(&self) -> Duration {
        match self.pull_ms.load(Ordering::Relaxed) {
            0 => pull::PULL_EVERY,
            ms => Duration::from_millis(ms),
        }
    }

    /// How long a thread may sit idle and still have its work item's claim kept alive (tests
    /// shorten it).
    pub fn set_work_idle(&self, d: Duration) {
        self.work_idle_ms.store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    pub(crate) fn work_idle(&self) -> Duration {
        match self.work_idle_ms.load(Ordering::Relaxed) {
            0 => code::WORK_IDLE,
            ms => Duration::from_millis(ms),
        }
    }

    /// How much of each machine's records the relay keeps (tests shrink it).
    pub fn set_quota(&self, q: store::Quota) {
        *self.quota.lock() = Some(q);
    }

    pub(crate) fn quota(&self) -> store::Quota {
        self.quota.lock().unwrap_or(store::QUOTA)
    }

    /// Owners whose hub lives on this node (their streams or links are here).
    pub(crate) fn hub_owners(&self) -> Vec<String> {
        self.owners.lock().keys().cloned().collect()
    }

    /// Owners with a machine connected here (the cluster keeps their leases).
    pub fn connected_owners(&self) -> Vec<String> {
        let mut v: Vec<String> = self.links.lock().values().map(|l| l.owner_id.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// Make this the machine's link; an older one closes. Commands waiting for a reply go out
    /// again on the new link (the daemon runs each id once).
    pub(crate) fn attach(&self, machine_id: &str, owner_id: &str) -> Attached {
        let conn = self.next_conn.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel(LINK_QUEUE);
        let (stx, streams) = mpsc::channel(STREAM_QUEUE);
        let (ptx, public) = mpsc::channel(PUBLIC_QUEUE);
        let close = Arc::new(Closer::default());
        let old = self.links.lock().insert(machine_id.to_string(), LinkHandle { conn, owner_id: owner_id.into(), tx: tx.clone(), streams: stx, public: ptx, close: close.clone() });
        if let Some(old) = old {
            old.close.kick(Kick::Replaced);
        }
        for ((m, _), p) in self.pending.lock().iter() {
            if m == machine_id {
                let _ = tx.try_send(p.frame.clone());
            }
        }
        self.linked.notify_waiters();
        self.follow_wake.notify_one();
        Attached { conn, rx, streams, public, close }
    }

    /// A stream frame to a machine's link, if it has one with room.
    pub(crate) fn send_stream(&self, machine_id: &str, f: &agent_proto::TunnelFrame) -> bool {
        match self.links.lock().get(machine_id) {
            Some(l) => l.streams.try_send(bytes::Bytes::from(f.encode())).is_ok(),
            None => false,
        }
    }

    /// [`Self::send_stream`] for a frame of one of the public address's streams.
    pub(crate) fn send_public_stream(&self, machine_id: &str, f: &agent_proto::TunnelFrame) -> bool {
        match self.links.lock().get(machine_id) {
            Some(l) => l.public.try_send(bytes::Bytes::from(f.encode())).is_ok(),
            None => false,
        }
    }

    /// Waits until the public streams' queue to `machine_id` has room for `n` frames (at once
    /// when it's gone: the send fails then).
    pub(crate) async fn public_room(&self, machine_id: &str, n: usize) {
        let Some(public) = self.links.lock().get(machine_id).map(|l| l.public.clone()) else { return };
        drop(public.reserve_many(n.min(PUBLIC_QUEUE)).await);
    }

    /// The link `conn` ended. True if it was still the machine's link (it's offline now).
    pub(crate) fn detach(&self, machine_id: &str, conn: u64) -> bool {
        let mut links = self.links.lock();
        if links.get(machine_id).is_some_and(|l| l.conn == conn) {
            links.remove(machine_id);
            true
        } else {
            false
        }
    }

    /// Ask just this daemon to reconnect. Pending commands follow the new link.
    pub(crate) fn reconnect(&self, machine_id: &str) {
        if let Some(l) = self.links.lock().get(machine_id) {
            l.close.kick(Kick::Moved);
        }
    }

    /// Close a machine's link at once (revoked); commands waiting on it fail.
    pub(crate) fn kick(&self, machine_id: &str) {
        if let Some(l) = self.links.lock().remove(machine_id) {
            l.close.kick(Kick::Revoked);
        }
        let gone: Vec<Pending> = {
            let mut pending = self.pending.lock();
            let keys: Vec<_> = pending.keys().filter(|(m, _)| m == machine_id).cloned().collect();
            keys.into_iter().filter_map(|k| pending.remove(&k)).collect()
        };
        for p in gone {
            for w in p.waiters {
                let _ = w.send(error(ErrorCode::MachineOffline, "the machine was removed"));
            }
        }
    }

    /// This node holds the owner's lease now.
    pub(crate) fn took(&self, owner_id: &str) {
        self.taken.lock().insert(owner_id.to_string(), tokio::time::Instant::now());
    }

    /// Give a machine that isn't connected until [`MOVED_WAIT`] after its owner moved here: it's
    /// likely on its way from the node that held it.
    pub(crate) async fn reconnected(&self, machine_id: &str, owner_id: &str) {
        let taken = self.taken.lock().get(owner_id).copied();
        if let Some(until) = taken.map(|t| t + MOVED_WAIT).filter(|t| *t > tokio::time::Instant::now())
            && !self.online(machine_id)
        {
            self.linked(machine_id, None, until).await;
        }
    }

    /// Close every link of an owner (its lease moved to another node; daemons reconnect there).
    /// Commands nobody waits for here any more go: they're the next holder's to send.
    pub fn kick_owner(&self, owner_id: &str) {
        self.taken.lock().remove(owner_id);
        self.links.lock().retain(|_, l| {
            if l.owner_id == owner_id {
                l.close.kick(Kick::Moved);
                false
            } else {
                true
            }
        });
        self.pending.lock().retain(|_, p| p.waiters.iter().any(|w| !w.is_closed()));
    }

    /// A daemon's reply: to everyone waiting for that command.
    pub(crate) fn replied(&self, machine_id: &str, id: &str, reply: Reply) {
        let p = self.pending.lock().remove(&(machine_id.to_string(), id.to_string()));
        // A command's reply is activity too (a sandbox stays up a window after it).
        if !p.as_ref().is_some_and(|p| p.quiet) {
            self.touch(machine_id);
        }
        for w in p.into_iter().flat_map(|p| p.waiters) {
            let _ = w.send(reply.clone());
        }
    }

    /// Send a command to a connected machine and wait for its reply. A second request from the
    /// same sender with the same id while the first waits shares its reply rather than sending
    /// it again (another sender's is a conflict); a link that
    /// drops and comes back within the wait gets the command again (the daemon runs an id once).
    pub(crate) async fn command(&self, machine_id: &str, id: String, by: String, command: Command, grant: Option<CodeGrant>, timeout: Duration) -> Reply {
        self.command_as(machine_id, id, by, command, grant, None, timeout, false).await
    }

    /// [`Self::command`] with the relay's ceiling for an agent sender's command
    /// (`RelayFrame::Command`'s `ceiling`; the link checks it again against the daemon's hello).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn command_capped(&self, machine_id: &str, id: String, by: String, command: Command, grant: Option<CodeGrant>, ceiling: Option<agent_proto::RuntimeMode>, timeout: Duration) -> Reply {
        self.command_as(machine_id, id, by, command, grant, ceiling, timeout, false).await
    }

    /// [`Self::command`] that isn't the machine's activity: a sandbox's idle window goes on (a
    /// page that polls never keeps it up).
    pub(crate) async fn command_quiet(&self, machine_id: &str, id: String, by: String, command: Command) -> Reply {
        self.command_as(machine_id, id, by, command, None, None, self.command_timeout(), true).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn command_as(&self, machine_id: &str, id: String, by: String, command: Command, grant: Option<CodeGrant>, ceiling: Option<agent_proto::RuntimeMode>, timeout: Duration, quiet: bool) -> Reply {
        let tx = match self.links.lock().get(machine_id) {
            Some(l) => l.tx.clone(),
            None => return error(ErrorCode::MachineOffline, "the machine isn't connected"),
        };
        let (wtx, wrx) = oneshot::channel();
        let key = (machine_id.to_string(), id.clone());
        let send = {
            let mut pending = self.pending.lock();
            match pending.get_mut(&key) {
                // Ids are per sender (the daemon keeps a receipt per sender and id), but a reply
                // names only its id: one sender's id at a time per machine.
                Some(Pending { frame: RelayFrame::Command { by: first, .. }, .. }) if *first != by => {
                    return error(ErrorCode::Conflict, "another sender's command with this id is waiting for its reply; use another id");
                }
                Some(p) => {
                    p.waiters.push(wtx);
                    None
                }
                None => {
                    let frame = RelayFrame::Command { id, by, command: Box::new(command), grant: grant.map(Box::new), ceiling };
                    pending.insert(key.clone(), Pending { frame: frame.clone(), waiters: vec![wtx], quiet });
                    Some(frame)
                }
            }
        };
        if let Some(frame) = send
            && tx.try_send(frame).is_err()
        {
            self.pending.lock().remove(&key);
            return error(ErrorCode::MachineOffline, "the machine's link is closed or too busy");
        }
        // Activity when it goes out, not only when it was asked for: a woken sandbox's command
        // waited for its daemon.
        if !quiet {
            self.touch(machine_id);
        }
        match tokio::time::timeout(timeout, wrx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => error(ErrorCode::MachineOffline, "the machine went away"),
            Err(_) => {
                let mut pending = self.pending.lock();
                if let Some(p) = pending.get_mut(&key) {
                    p.waiters.retain(|w| !w.is_closed());
                    if p.waiters.is_empty() {
                        pending.remove(&key);
                    }
                }
                error(ErrorCode::Timeout, &format!("the machine didn't answer within {} s", timeout.as_secs()))
            }
        }
    }
}

pub(crate) fn error(code: ErrorCode, message: &str) -> Reply {
    Reply::Error(ReplyError { code, message: message.into() })
}

impl Code {
    /// A machine as browsers see it.
    pub(crate) fn machine_json(&self, m: &store::MachineRow) -> Machine {
        Machine {
            id: MachineId(m.id.clone()),
            name: m.name.clone(),
            online: self.agents.online(&m.id),
            info: m.info.clone(),
            sandbox: m.sandbox.clone().map(|s| agent_proto::SandboxInfo { preview: self.preview_address(&m.id), ..s }),
            appearance: m.appearance.clone(),
            temporary: m.temporary.as_ref().map(|t| agent_proto::Temporary { lifetime: t.lifetime, expires_at: t.ends().max(0) as u64, waiting: t.waiting.clone() }),
            created_at: m.created_at.max(0) as u64,
            last_seen: m.last_seen.map(|t| t.max(0) as u64),
        }
    }

    /// Publish a machine's change. Callers hold the owner's order lock across the write that
    /// took its cursor and this.
    pub(crate) fn publish_machine(&self, m: &store::MachineRow) {
        let ev = StreamEvent::Machine { cursor: m.cursor, machine: Box::new(self.machine_json(m)) };
        let _ = self.agents.hub(&m.owner_id).events.send(Arc::new(ev));
    }
}
