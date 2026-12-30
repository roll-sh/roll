//! One daemon's WebSocket (docs/code/agents.md, "The relay protocol"): `hello` → `welcome`, then
//! entity batches (persisted, then acked and published), deltas (published only), replies to
//! commands, and pings both ways. 60 s without a frame from the daemon drops the link. After
//! `hello`, a frame that doesn't parse is skipped (what can be read of it is kept), never the end
//! of the link. Binary frames are forwarded streams' (`tunnel.rs`), and end with the link.

use super::store::{self, MachineRow};
use super::{Closer, Kick};
use crate::Code;
use agent_proto::{DaemonFrame, MachineId, PROTOCOL, RelayFrame, StreamEvent};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use std::sync::Arc;
use std::time::Duration;

const HELLO_WAIT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(60);
/// How often a daemon says what its machine is using, in seconds.
const USAGE_EVERY: u32 = 3;
/// How often a command that goes on starts a temporary machine's idle clock again.
const USED_EVERY: Duration = Duration::from_secs(600);
/// Percent of all its CPUs from which a machine counts as working: an idle one's daemon uses 1 or 2.
const WORKING_CPU: u8 = 5;
/// How often a link tells its daemon that records are over the quota.
const NOTICE_EVERY: Duration = Duration::from_secs(60);

/// Close codes the daemon acts on: 4401 means the token no longer works (stop, don't retry).
pub const CLOSE_REVOKED: u16 = 4401;
const CLOSE_PROTOCOL: u16 = 4400;
const CLOSE_REPLACED: u16 = 4409;

async fn close(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: Utf8Bytes::from(reason) }))).await;
}

fn text(f: &RelayFrame) -> Message {
    Message::Text(Utf8Bytes::from(serde_json::to_string(f).unwrap_or_default()))
}

/// A frame that isn't a [`DaemonFrame`] this relay reads: why, and its text if it was text.
struct Bad {
    why: String,
    text: Option<Utf8Bytes>,
}

/// What came from the daemon (one at a time, moved straight into its handler: not worth a box).
#[allow(clippy::large_enum_variant)]
enum Got {
    Frame(DaemonFrame),
    /// A forwarded stream's frame (`tunnel.rs`).
    Stream(axum::body::Bytes),
}

/// Receive the next daemon frame. A transport ping or pong counts as a `pong` (the daemon is
/// alive). `None`: the socket ended.
async fn recv(socket: &mut WebSocket) -> Option<Result<Got, Bad>> {
    match socket.recv().await? {
        Ok(Message::Text(t)) => Some(serde_json::from_str(t.as_str()).map(Got::Frame).map_err(|e| Bad { why: format!("bad frame: {e}"), text: Some(t) })),
        Ok(Message::Binary(b)) => Some(Ok(Got::Stream(b))),
        Ok(Message::Close(_)) | Err(_) => None,
        Ok(Message::Ping(_) | Message::Pong(_)) => Some(Ok(Got::Frame(DaemonFrame::Pong))),
    }
}

/// What can still be read of a frame that didn't parse, so one bad frame (a newer daemon's, a
/// record of a kind this relay doesn't know) costs only itself, never the link: a reply's id
/// (its waiters get an error instead of waiting out the timeout), or an entities batch's
/// records that do parse. Anything else is skipped.
fn salvage(bad: Bad) -> Option<DaemonFrame> {
    let v: serde_json::Value = bad.text.as_ref().and_then(|t| serde_json::from_str(t.as_str()).ok())?;
    match v.get("type").and_then(|t| t.as_str()) {
        Some("reply") => {
            let id = v.get("id").and_then(|i| i.as_str())?.to_string();
            Some(DaemonFrame::Reply { id, result: super::error(agent_proto::ErrorCode::Internal, &format!("the daemon's reply couldn't be read ({})", bad.why)) })
        }
        Some("entities") => {
            let items = v.get("items").and_then(|i| i.as_array())?;
            Some(DaemonFrame::Entities { items: items.iter().filter_map(|i| serde_json::from_value(i.clone()).ok()).collect() })
        }
        _ => None,
    }
}

pub(crate) async fn serve(code: Arc<Code>, machine: MachineRow, mut socket: WebSocket) {
    let info = match tokio::time::timeout(HELLO_WAIT, recv(&mut socket)).await {
        Ok(Some(Ok(Got::Frame(DaemonFrame::Hello { protocol, info })))) if protocol == PROTOCOL => info,
        Ok(Some(Ok(Got::Frame(DaemonFrame::Hello { protocol, .. })))) => {
            return close(socket, CLOSE_PROTOCOL, &format!("protocol {protocol} isn't supported; this relay speaks {PROTOCOL}: update roll")).await;
        }
        Ok(Some(Ok(_))) => return close(socket, CLOSE_PROTOCOL, "the first frame must be hello").await,
        Ok(Some(Err(e))) => return close(socket, CLOSE_PROTOCOL, &e.why).await,
        Ok(None) => return,
        Err(_) => return close(socket, CLOSE_PROTOCOL, "no hello").await,
    };
    let owner = match code.db.owner_by_id(&machine.owner_id) {
        Ok(Some(o)) => o,
        Ok(None) => return close(socket, CLOSE_REVOKED, "the machine's owner is gone").await,
        Err(e) => {
            tracing::warn!(error = %e, "agent link: reading the owner");
            return close(socket, 1011, "try again").await;
        }
    };
    let hub = code.agents.hub(&machine.owner_id);
    super::pull::start(&code);
    let (attached, resume_from) = {
        let _order = hub.order.lock().await;
        // The hello's info is stored before the machine reads online: nobody sees it online
        // without its providers (a bot's home checked against them, the dashboard's pickers).
        match store::touch_machine(code.db.sql(), &machine.id, Some(&info)) {
            Ok(Some(m)) => {
                let attached = code.agents.attach(&machine.id, &machine.owner_id);
                code.publish_machine(&m);
                (attached, m.seq)
            }
            Ok(None) => return close(socket, CLOSE_REVOKED, "the machine was revoked").await,
            Err(e) => {
                tracing::warn!(error = %e, "agent link: saving hello");
                return close(socket, 1011, "try again").await;
            }
        }
    };
    if let Some(sandbox) = &machine.sandbox {
        tracing::info!(machine = %machine.id, tier = sandbox.tier.as_str(), "sandbox relay hello");
        if matches!(sandbox.status, agent_proto::SandboxStatus::Creating | agent_proto::SandboxStatus::Starting) {
            // The daemon can beat the next look by a full reconcile interval.
            code.kick_sandboxes(&machine.owner_id);
        }
    }
    let welcome = RelayFrame::Welcome { machine: MachineId(machine.id.clone()), owner: owner.name.clone(), resume_from, usage_every: Some(USAGE_EVERY) };
    // The owner's gateway: a new sandbox joins when the owner said so, a member a move left
    // without a key joins again, an old gateway is forgotten (in the background).
    super::gateway::member_hello(&code, &machine);
    // Endpoints with a `roll://` key get it sealed after each hello, while this link is up.
    let (hellos, heard_hello) = tokio::sync::watch::channel(Some(info));
    let ended = if socket.send(text(&welcome)).await.is_ok() {
        super::endpoint_refs::follow(code.clone(), machine.clone(), heard_hello);
        run(&code, &machine, &mut socket, attached.rx, (attached.streams, attached.public), attached.conn, &attached.close, &hellos).await
    } else {
        End::Gone
    };
    drop(hellos);
    // Its streams end with it; the other ends are told.
    code.agents.tunnels.dropped(&code, &machine.id, Some(attached.conn), "the machine's link to roll dropped");
    match ended {
        End::Revoked => close(socket, CLOSE_REVOKED, "the machine was revoked").await,
        End::Replaced => close(socket, CLOSE_REPLACED, "replaced by a newer connection").await,
        End::Moved => close(socket, 1012, "reconnect").await,
        End::Protocol(e) => close(socket, CLOSE_PROTOCOL, &e).await,
        End::Silent => close(socket, 1001, "no frames for 60 s").await,
        End::Failed => close(socket, 1011, "try again").await,
        End::Gone => {}
    }
    if code.agents.detach(&machine.id, attached.conn) {
        let _order = hub.order.lock().await;
        if let Ok(Some(m)) = store::touch_machine(code.db.sql(), &machine.id, None) {
            code.publish_machine(&m);
        }
    }
}

enum End {
    /// The daemon closed or the socket broke.
    Gone,
    Silent,
    Revoked,
    Replaced,
    Moved,
    Protocol(String),
    Failed,
}

// One link's whole state, passed in once.
#[allow(clippy::too_many_arguments)]
async fn run(
    code: &Arc<Code>,
    machine: &MachineRow,
    socket: &mut WebSocket,
    mut rx: tokio::sync::mpsc::Receiver<RelayFrame>,
    (mut streams, mut public): (tokio::sync::mpsc::Receiver<axum::body::Bytes>, tokio::sync::mpsc::Receiver<axum::body::Bytes>),
    conn: u64,
    close: &Closer,
    hellos: &tokio::sync::watch::Sender<Option<agent_proto::MachineInfo>>,
) -> End {
    let hub = code.agents.hub(&machine.owner_id);
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    let mut heard = tokio::time::Instant::now();
    let mut noticed: Option<tokio::time::Instant> = None;
    let mut ran: Option<tokio::time::Instant> = None;
    code.agents.work_seen(&machine.id);
    loop {
        tokio::select! {
            frame = recv(socket) => {
                heard = tokio::time::Instant::now();
                let frame = match frame {
                    None => return End::Gone,
                    Some(Err(bad)) => {
                        tracing::warn!(machine = %machine.id, error = %bad.why, "agent link: a frame that doesn't parse");
                        match salvage(bad) {
                            Some(f) => f,
                            None => continue,
                        }
                    }
                    Some(Ok(Got::Frame(f))) => f,
                    Some(Ok(Got::Stream(b))) => {
                        super::tunnel::from_daemon(code, machine, conn, &b);
                        continue;
                    }
                };
                match frame {
                    DaemonFrame::Entities { items } => {
                        if items.is_empty() {
                            continue;
                        }
                        code.agents.work_seen(&machine.id);
                        let _order = hub.order.lock().await;
                        let quota = code.agents.quota();
                        match store::mirror(code.db.sql(), &machine.owner_id, &machine.id, &items, quota, crate::bots::lower::active(code)) {
                            Ok(Some(m)) => {
                                if m.automated {
                                    code.wake_automations(&machine.owner_id);
                                }
                                for e in m.changed {
                                    let _ = hub.events.send(Arc::new(StreamEvent::Entity(Box::new(e))));
                                }
                                drop(_order);
                                if socket.send(text(&RelayFrame::Ack { seq: m.ack })).await.is_err() {
                                    return End::Gone;
                                }
                                // Over the quota: say so (once a minute at most), and go on.
                                if m.refused > 0 && noticed.is_none_or(|t: tokio::time::Instant| t.elapsed() >= NOTICE_EVERY) {
                                    noticed = Some(tokio::time::Instant::now());
                                    tracing::warn!(machine = %machine.id, refused = m.refused, "agent link: records over the quota");
                                    let message = format!(
                                        "roll didn't keep {} of this machine's records: it keeps {} records and {} MB per machine and {} MB per owner; delete threads you don't need",
                                        m.refused,
                                        quota.records,
                                        quota.size >> 20,
                                        quota.owner_size >> 20
                                    );
                                    if socket.send(text(&RelayFrame::Notice { message })).await.is_err() {
                                        return End::Gone;
                                    }
                                }
                            }
                            Ok(None) => return End::Revoked,
                            Err(e) => {
                                tracing::warn!(machine = %machine.id, error = %e, "agent link: mirroring records");
                                return End::Failed;
                            }
                        }
                    }
                    DaemonFrame::Delta { delta } => {
                        code.agents.work_seen(&machine.id);
                        // Terminal traffic keeps a sandbox awake (provider logins happen there).
                        if matches!(delta, agent_proto::Delta::Terminal { .. }) {
                            code.agents.touch(&machine.id);
                        }
                        let _ = hub.events.send(Arc::new(StreamEvent::Delta { machine: MachineId(machine.id.clone()), delta }));
                    }
                    // Never activity by itself: it comes from an idle sandbox too, which has to
                    // fall asleep. A command that goes on there is, unless it's roll's own look at it.
                    DaemonFrame::Usage { usage } => {
                        if usage.cpu >= WORKING_CPU {
                            code.agents.work_seen(&machine.id);
                        }
                        if usage.runs > u32::from(code.agents.unpushed.going(&machine.id)) {
                            code.agents.work_seen(&machine.id);
                            code.agents.touch(&machine.id);
                            if ran.is_none_or(|t: tokio::time::Instant| t.elapsed() >= USED_EVERY) {
                                ran = Some(tokio::time::Instant::now());
                                if let Ok(Some(m)) = store::machine(code.db.sql(), &machine.id) {
                                    super::api::used(code, &m).await;
                                }
                            }
                        }
                        let _ = hub.events.send(Arc::new(StreamEvent::Usage { machine: MachineId(machine.id.clone()), usage: usage.bounded() }));
                    }
                    DaemonFrame::Reply { id, result } => code.agents.replied(&machine.id, &id, result),
                    DaemonFrame::Hello { protocol, info } => {
                        if protocol != PROTOCOL {
                            return End::Protocol(format!("protocol {protocol} isn't supported"));
                        }
                        let _order = hub.order.lock().await;
                        match store::touch_machine(code.db.sql(), &machine.id, Some(&info)) {
                            Ok(Some(m)) => {
                                code.publish_machine(&m);
                                if m.info.as_ref().and_then(|i| i.settings.as_ref()).is_some_and(|s| s.gateway.is_some()) {
                                    code.gateway_looked_at(&machine.owner_id);
                                }
                            }
                            Ok(None) => return End::Revoked,
                            Err(e) => tracing::warn!(machine = %machine.id, error = %e, "agent link: saving hello"),
                        }
                        hellos.send_replace(Some(info));
                    }
                    DaemonFrame::Pong => {}
                }
            }
            out = rx.recv() => {
                // The channel only closes once the registry dropped this link.
                let Some(f) = out else { return kicked(close.reason()) };
                // Decided on this link's own hello, as the ceiling is: the row's may be another
                // daemon's (a frame sent again after the link dropped).
                if let RelayFrame::Command { id, by, command, .. } = &f {
                    let why = crate::bots::checkout::refused(code, &machine.id, by, command, hellos.borrow().as_ref());
                    if let Some(why) = why {
                        code.agents.replied(&machine.id, id, super::error(agent_proto::ErrorCode::Conflict, &why));
                        continue;
                    }
                }
                let f = within_hello(f, &hellos.borrow());
                if socket.send(text(&f)).await.is_err() {
                    return End::Gone;
                }
            }
            Some(b) = streams.recv() => {
                if socket.send(Message::Binary(b)).await.is_err() {
                    return End::Gone;
                }
            }
            Some(b) = public.recv() => {
                if socket.send(Message::Binary(b)).await.is_err() {
                    return End::Gone;
                }
            }
            _ = ping.tick() => {
                if socket.send(text(&RelayFrame::Ping)).await.is_err() {
                    return End::Gone;
                }
            }
            _ = tokio::time::sleep_until(heard + SILENCE) => return End::Silent,
            why = close.kicked() => return kicked(why),
        }
    }
}

fn kicked(why: Kick) -> End {
    match why {
        Kick::Replaced => End::Replaced,
        Kick::Revoked => End::Revoked,
        Kick::Moved => End::Moved,
    }
}

/// A command's `full_access` ceiling goes out only to a daemon whose newest hello on this link
/// names [`agent_proto::feature::ISOLATED`]: the relay decided it from the machine's row, and a
/// frame waiting for its reply goes out again on the next link, whose daemon may be another
/// (an older home, one that couldn't switch users). Anything else gets `auto_edit`.
fn within_hello(mut f: RelayFrame, hello: &Option<agent_proto::MachineInfo>) -> RelayFrame {
    if let RelayFrame::Command { ceiling, .. } = &mut f
        && *ceiling == Some(agent_proto::RuntimeMode::FullAccess)
        && !hello.as_ref().is_some_and(|i| i.has(agent_proto::feature::ISOLATED))
    {
        *ceiling = Some(agent_proto::RuntimeMode::AutoEdit);
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_proto::{Command, MachineInfo, RuntimeMode, ThreadId};

    /// A `full_access` ceiling the relay decided from the machine's row reaches only a daemon whose
    /// hello on this link names `isolated`; a frame sent again on a newer link of another daemon
    /// (an older home, one that couldn't switch users) carries `auto_edit`.
    #[test]
    fn full_access_goes_out_only_to_an_isolated_hello() {
        let frame = |ceiling| RelayFrame::Command {
            id: "c".into(),
            by: "agent:rev".into(),
            command: Box::new(Command::ThreadFork { thread: ThreadId("thr_1".into()), at: None, worktree: false, runtime_mode: None, bot_turn: Some("turn_1".into()) }),
            grant: None,
            ceiling,
        };
        let ceiling = |f: RelayFrame| match f {
            RelayFrame::Command { ceiling, .. } => ceiling,
            _ => unreachable!(),
        };
        let mut isolated: MachineInfo = serde_json::from_value(serde_json::json!({ "hostname": "h", "os": "linux", "arch": "x86_64", "version": "1", "home": "/h", "providers": [] })).unwrap();
        let single = isolated.clone();
        isolated.features.push(agent_proto::feature::ISOLATED.into());
        let full = Some(RuntimeMode::FullAccess);
        assert_eq!(ceiling(within_hello(frame(full), &Some(isolated.clone()))), full);
        assert_eq!(ceiling(within_hello(frame(full), &Some(single))), Some(RuntimeMode::AutoEdit));
        assert_eq!(ceiling(within_hello(frame(full), &None)), Some(RuntimeMode::AutoEdit));
        assert_eq!(ceiling(within_hello(frame(None), &Some(isolated))), None);
    }
}
