//! Relay-forwarded streams (docs/code/bots.md §6.3, "the relay-forwarded port"; docs/code/gateway.md,
//! "Reachability"): a stream from a machine's forwarded port to its org's pool or its owner's
//! model gateway, spliced between two links of one owner (one node holds both: the owner's
//! `agents:` lease). The relay reads each binary frame's kind and stream id and rewrites the id;
//! it never parses, keeps or logs a payload (prompts, answers and client keys go through it).
//!
//! - **Open**: checked against what's stored now ([`allowed`]), the host woken when it's an asleep
//!   sandbox, then spliced: the host's side gets an id of the relay's.
//! - **Credit**: each side may have [`tunnel_limits::WINDOW`] bytes on their way per stream; the
//!   relay counts them and closes a stream that goes past it, so a link's queue never holds more
//!   than its streams' windows.
//! - **Ends**: a link that ends closes its streams on the other side; leaving the pool or the
//!   gateway, or either going, closes the machine's or the owner's streams to it.
//! - **The relay's own end** ([`open_local`]): the gateway's public address (`public.rs`) and
//!   sandboxes' previews (`sandbox/ports.rs`) open a stream to the machine itself, as a machine's forwarded port would; its frames go to
//!   a task here instead of a link ([`LOCAL`]), under the same credit and limits, and more of
//!   their own: for the gateway, at most [`PUBLIC_PER_OWNER`] at once per owner and
//!   [`PUBLIC_PER_KEY`] per key (well under [`tunnel_limits::TO_HOST`]), a queue of their own on the host's link (they wait
//!   for room there; they never fill the one other streams use), and closed when nothing moves
//!   for [`PUBLIC_IDLE`] or the client doesn't read for [`PUBLIC_STALL`].

use super::store::{self as machines, MachineRow};
use crate::Code;
use agent_proto::tunnel::UNKNOWN_TARGET;
use agent_proto::{TunnelFrame, TunnelOpen, TunnelTarget, tunnel_limits};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// The machine id of the relay's own ends ([`open_local`]): no machine is named so.
pub(crate) const LOCAL: &str = "@relay";
/// The public address's streams open at once, per owner and per key.
pub const PUBLIC_PER_OWNER: usize = 32;
pub const PUBLIC_PER_KEY: usize = 8;
/// A public stream that moves nothing either way for this long closes (just past the gateway's own
/// wait for an upstream's first byte).
pub const PUBLIC_IDLE: Duration = Duration::from_secs(16 * 60);
/// A public stream whose client doesn't take what the gateway answers for this long closes.
pub const PUBLIC_STALL: Duration = Duration::from_secs(60);
/// Frames of room a public stream waits for on the host's link before it sends one.
const PUBLIC_ROOM: usize = 4;

/// A stream's end on one machine's link: `(machine, stream id on that link)`.
type End = (String, u32);

struct Leg {
    owner: String,
    /// The link it's on (a newer link of the machine has streams of its own).
    conn: u64,
    /// The other end, once spliced.
    peer: Option<End>,
    /// This end opened it (the forwarded port's side).
    opener: bool,
    /// What it reaches.
    target: TunnelTarget,
    /// The machine it reaches (a pool's or a gateway's is kept awake by traffic).
    host: String,
    opened: bool,
    /// This end said `end`.
    ended: bool,
    /// Bytes this end sent that the other hasn't given credit for.
    unacked: u32,
}

#[derive(Default)]
pub struct Tunnels {
    legs: Mutex<HashMap<End, Leg>>,
    next: AtomicU32,
    /// The relay's own ends: frames for each go to its task.
    local: Mutex<HashMap<u32, LocalEnd>>,
    next_local: AtomicU32,
    /// The host's ends of the relay's own streams: their frames take the link's public queue.
    public_hosts: Mutex<HashSet<End>>,
}

/// One of the relay's own ends.
struct LocalEnd {
    tx: mpsc::UnboundedSender<TunnelFrame>,
    target: TunnelTarget,
    owner: String,
    /// Who it's for (a client key's hash, or the sandbox's machine).
    key: String,
    /// The host's end.
    host: End,
}

/// Why [`open_local`] opened nothing.
#[derive(Debug)]
pub(crate) enum OpenError {
    /// As many streams as may be are open (the owner's, the key's or the host's): try again soon.
    Busy(String),
    /// The host can't be reached.
    Unavailable(String),
}

/// Frames to send once the lock is let go.
type Out = Vec<(String, TunnelFrame)>;

impl Tunnels {
    /// Streams open now (tests).
    pub fn open_streams(&self) -> usize {
        self.legs.lock().len() / 2
    }

    /// The relay's own end `id` is gone.
    fn forget_local(&self, id: u32) {
        if let Some(e) = self.local.lock().remove(&id) {
            self.public_hosts.lock().remove(&e.host);
        }
    }

    /// Takes both ends of `end`'s stream away; `tell` gets a close on each end but `except`.
    fn cut(legs: &mut HashMap<End, Leg>, end: &End, reason: &str, out: &mut Out, except: Option<&End>) {
        let Some(leg) = legs.remove(end) else { return };
        if except != Some(end) {
            out.push((end.0.clone(), TunnelFrame::close(end.1, reason)));
        }
        if let Some(peer) = leg.peer
            && legs.remove(&peer).is_some()
            && except != Some(&peer)
        {
            out.push((peer.0.clone(), TunnelFrame::close(peer.1, reason)));
        }
    }

    /// `end` broke the rules: its stream closes, or it's told when it has none.
    fn refuse(legs: &mut HashMap<End, Leg>, end: &End, reason: &str, out: &mut Out) {
        if legs.contains_key(end) {
            Self::cut(legs, end, reason, out, None);
        } else {
            out.push((end.0.clone(), TunnelFrame::close(end.1, reason)));
        }
    }

    /// Every stream with an end on `machine`'s link `conn` (any link: `None`) closes, the other
    /// ends told.
    pub(crate) fn dropped(&self, code: &Code, machine: &str, conn: Option<u64>, reason: &str) {
        let mut out = Out::new();
        {
            let mut legs = self.legs.lock();
            let mine: Vec<End> = legs.iter().filter(|(k, l)| k.0 == machine && conn.is_none_or(|c| c == l.conn)).map(|(k, _)| k.clone()).collect();
            for k in mine {
                Self::cut(&mut legs, &k, reason, &mut out, Some(&k));
            }
        }
        flush(code, out);
    }

    /// Every stream of `owner`'s to `target` that `machine` opened (every one of the owner's:
    /// `None`) closes, both ends told.
    pub(crate) fn close_owner(&self, code: &Code, owner: &str, target: TunnelTarget, machine: Option<&str>, reason: &str) {
        let mut out = Out::new();
        {
            let mut legs = self.legs.lock();
            let theirs: Vec<End> =
                legs.iter().filter(|(k, l)| l.owner == owner && l.opener && l.target == target && machine.is_none_or(|m| k.0 == m)).map(|(k, _)| k.clone()).collect();
            for k in theirs {
                Self::cut(&mut legs, &k, reason, &mut out, None);
            }
        }
        flush(code, out);
    }
}

/// Sends `f` to `machine`'s end: a link's queue (the public one for the host's end of the relay's
/// own stream), or the relay's own end's task.
fn send(code: &Code, machine: &str, f: &TunnelFrame) -> bool {
    let t = &code.agents.tunnels;
    if machine == LOCAL {
        let id = f.stream();
        let sent = t.local.lock().get(&id).is_some_and(|e| e.tx.send(f.clone()).is_ok());
        if matches!(f, TunnelFrame::Close { .. }) {
            t.forget_local(id);
        }
        return sent;
    }
    if t.public_hosts.lock().contains(&(machine.to_string(), f.stream())) {
        code.agents.send_public_stream(machine, f)
    } else {
        code.agents.send_stream(machine, f)
    }
}

/// Sends what was decided; an end whose link is gone or full has its stream closed.
fn flush(code: &Code, out: Out) {
    for (machine, f) in out {
        if !send(code, &machine, &f) && !matches!(f, TunnelFrame::Close { .. }) {
            let end = (machine, f.stream());
            let mut more = Out::new();
            Tunnels::cut(&mut code.agents.tunnels.legs.lock(), &end, "the link is too busy", &mut more, Some(&end));
            for (m, f) in more {
                send(code, &m, &f);
            }
        }
    }
}

/// A binary frame from `machine`'s link `conn`.
pub(crate) fn from_daemon(code: &Arc<Code>, machine: &MachineRow, conn: u64, bytes: &[u8]) {
    let t = &code.agents.tunnels;
    let me = machine.id.clone();
    let f = match TunnelFrame::decode(bytes) {
        Ok(f) => f,
        Err(bad) => {
            if let Some(s) = bad.stream {
                let mut out = Out::new();
                Tunnels::cut(&mut t.legs.lock(), &(me.clone(), s), &bad.why, &mut out, None);
                // Not one of its streams: it's told all the same.
                if out.is_empty() {
                    out.push((me, TunnelFrame::close(s, &bad.why)));
                }
                flush(code, out);
            }
            return;
        }
    };
    let end: End = (me.clone(), f.stream());
    let TunnelFrame::Open { stream, open } = f else { return on_frame(code, end, f) };
    {
        let mut legs = t.legs.lock();
        let busy = legs.iter().filter(|(k, l)| k.0 == me && l.opener).count() >= tunnel_limits::PER_MACHINE;
        if legs.contains_key(&end) || busy {
            drop(legs);
            let why = if busy { "this machine has as many streams open as it may" } else { "that stream is open already" };
            return flush(code, vec![(me, TunnelFrame::close(stream, why))]);
        }
        legs.insert(end, Leg { owner: machine.owner_id.clone(), conn, peer: None, opener: true, target: open.target, host: String::new(), opened: false, ended: false, unacked: 0 });
    }
    let (code, machine) = (code.clone(), machine.clone());
    tokio::spawn(async move { splice(code, machine, stream, open.target).await });
}

/// A frame from an end that's open (or opening): credit, data, ends and closes, the same for a
/// machine's link and the relay's own end.
fn on_frame(code: &Code, end: End, f: TunnelFrame) {
    let t = &code.agents.tunnels;
    let mut out = Out::new();
    let mut touch = None;
    match f {
        TunnelFrame::Open { stream, .. } => out.push((end.0.clone(), TunnelFrame::close(stream, "that stream is open already"))),
        TunnelFrame::Opened { stream: _ } => {
            let mut legs = t.legs.lock();
            match legs.get(&end).filter(|l| !l.opener && !l.opened).and_then(|l| l.peer.clone()) {
                Some(peer) => {
                    for k in [&end, &peer] {
                        if let Some(l) = legs.get_mut(k) {
                            l.opened = true;
                        }
                    }
                    out.push((peer.0.clone(), TunnelFrame::Opened { stream: peer.1 }));
                }
                None => Tunnels::refuse(&mut legs, &end, "no stream is waiting to open", &mut out),
            }
        }
        TunnelFrame::Data { stream: _, bytes } => {
            let mut legs = t.legs.lock();
            match legs.get_mut(&end).filter(|l| l.opened && !l.ended) {
                Some(l) => {
                    l.unacked = l.unacked.saturating_add(bytes.len() as u32);
                    // A preview decides itself what counts as use (`sandbox/ports.rs`): an open
                    // tab's live reload would keep its sandbox up forever.
                    touch = (!matches!(l.target, TunnelTarget::Port(_))).then(|| l.host.clone());
                    if l.unacked > tunnel_limits::WINDOW {
                        Tunnels::cut(&mut legs, &end, "data past the stream's window", &mut out, None);
                    } else if let Some(peer) = l.peer.clone() {
                        out.push((peer.0, TunnelFrame::Data { stream: peer.1, bytes }));
                    }
                }
                None => Tunnels::refuse(&mut legs, &end, "the stream isn't open", &mut out),
            }
        }
        TunnelFrame::Window { stream: _, bytes } => {
            let mut legs = t.legs.lock();
            match legs.get(&end).and_then(|l| l.peer.clone()) {
                Some(peer) => {
                    if let Some(p) = legs.get_mut(&peer) {
                        p.unacked = p.unacked.saturating_sub(bytes);
                    }
                    out.push((peer.0, TunnelFrame::Window { stream: peer.1, bytes }));
                }
                // Before it's spliced there's nothing to give credit to.
                None => {
                    if !legs.contains_key(&end) {
                        Tunnels::refuse(&mut legs, &end, "the stream isn't open", &mut out);
                    }
                }
            }
        }
        TunnelFrame::End { stream: _ } => {
            let mut legs = t.legs.lock();
            let peer = legs.get_mut(&end).filter(|l| l.opened).map(|l| {
                l.ended = true;
                l.peer.clone()
            });
            match peer.flatten() {
                Some(peer) => {
                    let both = legs.get(&peer).is_some_and(|p| p.ended);
                    out.push((peer.0.clone(), TunnelFrame::End { stream: peer.1 }));
                    if both {
                        legs.remove(&end);
                        legs.remove(&peer);
                    }
                }
                None => Tunnels::refuse(&mut legs, &end, "the stream isn't open", &mut out),
            }
        }
        TunnelFrame::Close { stream: _, reason } => {
            Tunnels::cut(&mut t.legs.lock(), &end, &reason, &mut out, Some(&end));
        }
    }
    if let Some(host) = touch.filter(|h| !h.is_empty()) {
        code.agents.touch(&host);
    }
    flush(code, out);
}

/// Whether `opener` may open a stream to `target` now: the target's machine if so, else why not.
/// Read from what's stored, every time.
pub(crate) fn allowed(code: &Code, opener: &MachineRow, target: TunnelTarget) -> Result<MachineRow, String> {
    match target {
        TunnelTarget::Pool => pool_allowed(code, opener),
        TunnelTarget::Gateway => gateway_allowed(code, opener),
        TunnelTarget::Port(_) | TunnelTarget::Runs => Err("only roll itself opens a sandbox's ports".into()),
    }
}

fn internal(target: TunnelTarget) -> impl Fn(code_sql::Error) -> String {
    move |e| {
        tracing::warn!(error = %e, target = target.label(), "checking a forwarded stream");
        format!("roll couldn't check this machine's access to {}; try again", target.label())
    }
}

/// The owner's gateway: its host, for a machine the plan has as a member holding a client key now.
fn gateway_allowed(code: &Code, opener: &MachineRow) -> Result<MachineRow, String> {
    let db = code.db.sql();
    let internal = internal(TunnelTarget::Gateway);
    let p = super::gateway::plan(db, &opener.owner_id).map_err(&internal)?.ok_or_else(|| format!("{} has no gateway", code.owner_name_of(&opener.owner_id)))?;
    let host = match machines::machine(db, &p.host.0).map_err(&internal)? {
        Some(h) if h.owner_id == opener.owner_id && !h.revoked => h,
        _ => return Err("the gateway's machine was removed".into()),
    };
    if host.id == opener.id {
        return Err("the gateway's own machine reaches it on loopback".into());
    }
    // A member through roll, or a bot's home holding its key on the gateway (docs/code/bots.md §6.1).
    if !p.member(&agent_proto::MachineId(opener.id.clone())).is_some_and(|m| m.client.is_some() && m.relay) && !crate::bots::gateway::holds_key(db, &opener.owner_id, &opener.id).map_err(&internal)? {
        return Err(format!("{} doesn't use the gateway through roll: join it to the gateway first", opener.name));
    }
    Ok(host)
}

fn pool_allowed(code: &Code, opener: &MachineRow) -> Result<MachineRow, String> {
    let db = code.db.sql();
    let internal = internal(TunnelTarget::Pool);
    let p = crate::bots::pool::pool_of(db, &opener.owner_id).map_err(&internal)?.ok_or_else(|| format!("{} has no pool", code.owner_name_of(&opener.owner_id)))?;
    if p.state == "removing" {
        return Err("the org's pool is being removed".into());
    }
    let host = match machines::machine(db, p.host["id"].as_str().unwrap_or_default()).map_err(&internal)? {
        Some(h) if h.owner_id == opener.owner_id && !h.revoked => h,
        _ => return Err("the pool's machine was removed".into()),
    };
    if host.id == opener.id {
        return Err("the pool's own machine reaches it on loopback".into());
    }
    if !crate::bots::pool::holds_client(code, &p, &opener.id).map_err(&internal)? {
        return Err(format!("{} isn't on the org's pool: an admin connects it on the canvas", opener.name));
    }
    Ok(host)
}

/// An `open` from `opener`: checked, the host woken, then spliced.
async fn splice(code: Arc<Code>, opener: MachineRow, stream: u32, target: TunnelTarget) {
    let end: End = (opener.id.clone(), stream);
    let refuse = |code: &Code, why: &str| {
        let mut out = Out::new();
        Tunnels::cut(&mut code.agents.tunnels.legs.lock(), &end, why, &mut out, None);
        flush(code, out);
    };
    let host = match allowed(&code, &opener, target) {
        Ok(h) => h,
        Err(why) => return refuse(&code, &why),
    };
    if !code.agents.online(&host.id) {
        if host.sandbox.is_some()
            && let Err(why) = code.wake_for_stream(&host).await
        {
            return refuse(&code, &why);
        }
        if !code.agents.online(&host.id) {
            return refuse(&code, &format!("{}'s machine, {}, is offline", target.label(), host.name));
        }
    }
    let Some(host_conn) = code.agents.link_conn(&host.id) else { return refuse(&code, &format!("{}'s machine, {}, is offline", target.label(), host.name)) };
    let t = &code.agents.tunnels;
    let spliced = {
        let mut legs = t.legs.lock();
        let to_host = legs.iter().filter(|(k, l)| k.0 == host.id && !l.opener).count();
        match legs.get(&end) {
            // Closed while it waited.
            None => None,
            Some(_) if to_host >= tunnel_limits::TO_HOST => Some(Err(())),
            Some(_) => {
                let mut id = t.next.fetch_add(1, Ordering::Relaxed);
                while id == 0 || legs.contains_key(&(host.id.clone(), id)) {
                    id = t.next.fetch_add(1, Ordering::Relaxed);
                }
                let peer: End = (host.id.clone(), id);
                if let Some(l) = legs.get_mut(&end) {
                    l.peer = Some(peer.clone());
                    l.host = host.id.clone();
                }
                legs.insert(peer.clone(), Leg { owner: opener.owner_id.clone(), conn: host_conn, peer: Some(end.clone()), opener: false, target, host: host.id.clone(), opened: false, ended: false, unacked: 0 });
                Some(Ok(id))
            }
        }
    };
    match spliced {
        None => {}
        Some(Err(())) => refuse(&code, &format!("{}'s machine has as many streams as it takes", target.label())),
        Some(Ok(id)) => {
            code.agents.touch(&host.id);
            flush(&code, vec![(host.id.clone(), TunnelFrame::Open { stream: id, open: TunnelOpen { target, from: Some(agent_proto::MachineId(opener.id.clone())) } })]);
        }
    }
}

/// Gives `n` bytes of credit back to the waiting reader.
struct Credit(tokio::sync::Semaphore);

/// How long the host may take to open a stream of the relay's own: with a wake before it
/// (`Code::wake_for_request`), less than the proxy in front of roll waits for an answer.
const LOCAL_OPEN: Duration = Duration::from_secs(30);
/// The same for a daemon that may be too old to know the target, which it then never answers.
const OLD_OPEN: Duration = Duration::from_secs(15);

/// A stream the relay opens itself ([`open_local`]).
pub(crate) struct Local<'a> {
    pub target: TunnelTarget,
    pub owner_id: &'a str,
    /// Who it's for: at most `per_key` at once.
    pub key: &'a str,
    pub per_owner: usize,
    pub per_key: usize,
}

/// A stream from the relay itself to a port on `host` (the gateway's public address, `public.rs`,
/// or a sandbox's preview, `sandbox/ports.rs`): the host's loopback listener at the other end, as
/// for a member's forwarded port. Checked against what's stored by the caller; here the host is
/// woken when it's an asleep sandbox, and the stream waits for the host to say it's open. The
/// returned end reads and writes the listener's bytes.
pub(crate) async fn open_local(code: &Arc<Code>, ask: &Local<'_>, host: &MachineRow) -> Result<tokio::io::DuplexStream, OpenError> {
    let Local { target, owner_id, key, per_owner, per_key } = *ask;
    let what = target.label();
    if !code.agents.online(&host.id) && host.sandbox.is_some() {
        code.wake_for_request(host).await.map_err(OpenError::Unavailable)?;
    }
    let Some(host_conn) = code.agents.link_conn(&host.id) else { return Err(OpenError::Unavailable(format!("{what}'s machine, {}, is offline", host.name))) };
    let t = &code.agents.tunnels;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mine, peer) = {
        let mut legs = t.legs.lock();
        if legs.iter().filter(|(k, l)| k.0 == host.id && !l.opener).count() >= tunnel_limits::TO_HOST {
            return Err(OpenError::Busy(format!("{what}'s machine has as many streams as it takes")));
        }
        let mut local = t.local.lock();
        if local.values().filter(|e| e.target == target && e.owner == owner_id).count() >= per_owner {
            return Err(OpenError::Busy(format!("{what} is answering as many requests from its public address as it takes")));
        }
        if local.values().filter(|e| std::mem::discriminant(&e.target) == std::mem::discriminant(&target) && e.key == key).count() >= per_key {
            return Err(OpenError::Busy(format!("this key has {per_key} requests open, as many as it may")));
        }
        let mut mine = t.next_local.fetch_add(1, Ordering::Relaxed);
        while mine == 0 || local.contains_key(&mine) {
            mine = t.next_local.fetch_add(1, Ordering::Relaxed);
        }
        let mut id = t.next.fetch_add(1, Ordering::Relaxed);
        while id == 0 || legs.contains_key(&(host.id.clone(), id)) {
            id = t.next.fetch_add(1, Ordering::Relaxed);
        }
        let (me, peer): (End, End) = ((LOCAL.to_string(), mine), (host.id.clone(), id));
        let leg = |conn, peer: &End, opener| Leg { owner: owner_id.to_string(), conn, peer: Some(peer.clone()), opener, target, host: host.id.clone(), opened: false, ended: false, unacked: 0 };
        legs.insert(me.clone(), leg(0, &peer, true));
        legs.insert(peer.clone(), leg(host_conn, &me, false));
        local.insert(mine, LocalEnd { tx, target, owner: owner_id.to_string(), key: key.to_string(), host: peer.clone() });
        t.public_hosts.lock().insert(peer.clone());
        (me, peer)
    };
    if !matches!(target, TunnelTarget::Port(_)) {
        code.agents.touch(&host.id);
    }
    flush(code, vec![(peer.0.clone(), TunnelFrame::Open { stream: peer.1, open: TunnelOpen { target, from: None } })]);
    // One that may be too old to know the target may leave it unanswered: what answers does at once.
    let sure = matches!(target, TunnelTarget::Pool | TunnelTarget::Gateway) || host.info.as_ref().is_some_and(|i| i.has(agent_proto::feature::RUNS));
    let wait = if sure { LOCAL_OPEN } else { OLD_OPEN.min(code.config.sandboxes.wake_timeout) };
    match tokio::time::timeout(wait, rx.recv()).await {
        Ok(Some(TunnelFrame::Opened { .. })) => {}
        Ok(Some(TunnelFrame::Close { reason, .. })) => return Err(OpenError::Unavailable(reason)),
        other => {
            let mut out = Out::new();
            Tunnels::cut(&mut t.legs.lock(), &mine, &format!("{what} didn't open the stream"), &mut out, Some(&mine));
            flush(code, out);
            t.forget_local(mine.1);
            return Err(OpenError::Unavailable(match other {
                Err(_) if !sure => UNKNOWN_TARGET.into(),
                Err(_) => format!("{what}'s machine didn't answer in time"),
                _ => format!("{what}'s machine closed the stream"),
            }));
        }
    }
    let (app, pump) = tokio::io::duplex(tunnel_limits::WINDOW as usize);
    let (mut rd, mut wr) = tokio::io::split(pump);
    let credit = Arc::new(Credit(tokio::sync::Semaphore::new(tunnel_limits::WINDOW as usize)));
    // When a byte last moved, either way.
    let moved = Arc::new(Mutex::new(tokio::time::Instant::now()));
    let host_id = peer.0;
    let reader = {
        let (code, mine, credit, moved, host_id) = (code.clone(), mine.clone(), credit.clone(), moved.clone(), host_id.clone());
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut buf = vec![0u8; tunnel_limits::DATA];
            loop {
                // At least a byte of credit, then as much more as there is (up to a frame).
                let Ok(first) = credit.0.acquire().await else { return };
                first.forget();
                let more = credit.0.available_permits().min(tunnel_limits::DATA - 1);
                if let Ok(p) = credit.0.try_acquire_many(more as u32) {
                    p.forget();
                }
                let allowed = 1 + more;
                let n = rd.read(&mut buf[..allowed]).await.unwrap_or(0);
                credit.0.add_permits(allowed - n);
                code.agents.public_room(&host_id, PUBLIC_ROOM).await;
                if n == 0 {
                    on_frame(&code, mine.clone(), TunnelFrame::End { stream: mine.1 });
                    return;
                }
                *moved.lock() = tokio::time::Instant::now();
                on_frame(&code, mine.clone(), TunnelFrame::Data { stream: mine.1, bytes: buf[..n].to_vec() });
            }
        })
    };
    let (code, me) = (code.clone(), mine);
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let mut reader = reader;
        let (mut read_done, mut host_done) = (false, false);
        let mut why = "the stream was closed";
        loop {
            let idle_at = *moved.lock() + PUBLIC_IDLE;
            tokio::select! {
                f = rx.recv() => match f {
                    Some(TunnelFrame::Data { bytes, .. }) => {
                        *moved.lock() = tokio::time::Instant::now();
                        let n = bytes.len() as u32;
                        match tokio::time::timeout(PUBLIC_STALL, wr.write_all(&bytes)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => break,
                            Err(_) => {
                                why = "the client stopped reading";
                                break;
                            }
                        }
                        code.agents.public_room(&host_id, PUBLIC_ROOM).await;
                        on_frame(&code, me.clone(), TunnelFrame::Window { stream: me.1, bytes: n });
                    }
                    Some(TunnelFrame::Window { bytes, .. }) => credit.0.add_permits(bytes as usize),
                    Some(TunnelFrame::End { .. }) => {
                        let _ = wr.shutdown().await;
                        host_done = true;
                        if read_done {
                            break;
                        }
                    }
                    Some(TunnelFrame::Close { .. }) | None => break,
                    Some(TunnelFrame::Opened { .. } | TunnelFrame::Open { .. }) => {}
                },
                _ = &mut reader, if !read_done => {
                    read_done = true;
                    if host_done {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(idle_at) => {
                    if moved.lock().elapsed() >= PUBLIC_IDLE {
                        why = "nothing moved for too long";
                        break;
                    }
                }
            }
        }
        // Done with it (or one side broke): both ends go.
        reader.abort();
        let mut out = Out::new();
        Tunnels::cut(&mut code.agents.tunnels.legs.lock(), &me, why, &mut out, Some(&me));
        // The host's close goes on its stream's own queue, after what's waiting there.
        flush(&code, out);
        code.agents.tunnels.forget_local(me.1);
    });
    Ok(app)
}
