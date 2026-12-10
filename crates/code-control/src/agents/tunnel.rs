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

use super::store::{self as machines, MachineRow};
use crate::Code;
use agent_proto::{TunnelFrame, TunnelOpen, TunnelTarget, tunnel_limits};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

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
    /// The pool's or the gateway's machine (kept awake by traffic).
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
}

/// Frames to send once the lock is let go.
type Out = Vec<(String, TunnelFrame)>;

impl Tunnels {
    /// Streams open now (tests).
    pub fn open_streams(&self) -> usize {
        self.legs.lock().len() / 2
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

/// Sends what was decided; an end whose link is gone or full has its stream closed.
fn flush(code: &Code, out: Out) {
    for (machine, f) in out {
        if !code.agents.send_stream(&machine, &f) && !matches!(f, TunnelFrame::Close { .. }) {
            let end = (machine, f.stream());
            let mut more = Out::new();
            Tunnels::cut(&mut code.agents.tunnels.legs.lock(), &end, "the link is too busy", &mut more, Some(&end));
            for (m, f) in more {
                code.agents.send_stream(&m, &f);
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
    let mut out = Out::new();
    let mut touch = None;
    match f {
        TunnelFrame::Open { stream, open } => {
            {
                let mut legs = t.legs.lock();
                let busy = legs.iter().filter(|(k, l)| k.0 == me && l.opener).count() >= tunnel_limits::PER_MACHINE;
                if legs.contains_key(&end) || busy {
                    drop(legs);
                    let why = if busy { "this machine has as many streams open as it may" } else { "that stream is open already" };
                    return flush(code, vec![(me, TunnelFrame::close(stream, why))]);
                }
                let target = open.target;
                legs.insert(end, Leg { owner: machine.owner_id.clone(), conn, peer: None, opener: true, target, host: String::new(), opened: false, ended: false, unacked: 0 });
            }
            let (code, machine) = (code.clone(), machine.clone());
            let target = open.target;
            tokio::spawn(async move { splice(code, machine, stream, target).await });
            return;
        }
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
                    touch = Some(l.host.clone());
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
    if !p.member(&agent_proto::MachineId(opener.id.clone())).is_some_and(|m| m.client.is_some() && m.relay) {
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
