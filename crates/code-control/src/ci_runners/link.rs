//! One runner's link (`GET /v1/code/ci/connect`): `hello` → `welcome`, then offers of the
//! owner's waiting jobs this runner may take, pings both ways. 60 s without a frame from the
//! runner drops it; a newer link of the same runner replaces it (4409); a revoked runner's link
//! closes (4401). Offers say what a job needs, never what it holds: no tree, no values.

use super::store::{self, RunnerRow};
use crate::Code;
use agent_proto::ci::{CI_PROTOCOL, LinkFrame, Offer, RunnerFrame};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const HELLO_WAIT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(60);
/// How often a link looks for waiting jobs (a job made on this node wakes it at once).
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How long a runner counts as online after it was last heard.
const ONLINE: i64 = 60_000;

pub const CLOSE_REVOKED: u16 = 4401;
const CLOSE_PROTOCOL: u16 = 4400;
const CLOSE_REPLACED: u16 = 4409;

async fn close(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: Utf8Bytes::from(reason) }))).await;
}

fn text(f: &LinkFrame) -> Message {
    Message::Text(Utf8Bytes::from(serde_json::to_string(f).unwrap_or_default()))
}

/// The next frame: `None` when the socket ended; a frame that doesn't parse is skipped.
async fn recv(socket: &mut WebSocket) -> Option<Option<RunnerFrame>> {
    match socket.recv().await? {
        Ok(Message::Text(t)) => Some(serde_json::from_str(t.as_str()).ok()),
        Ok(Message::Ping(_) | Message::Pong(_)) => Some(Some(RunnerFrame::Pong)),
        Ok(Message::Binary(_)) => Some(None),
        Ok(Message::Close(_)) | Err(_) => None,
    }
}

pub(crate) async fn serve(code: Arc<Code>, runner: RunnerRow, mut socket: WebSocket) {
    let hello = match tokio::time::timeout(HELLO_WAIT, recv(&mut socket)).await {
        Ok(Some(Some(RunnerFrame::Hello(h)))) if h.protocol == CI_PROTOCOL => h,
        Ok(Some(Some(RunnerFrame::Hello(h)))) => {
            return close(socket, CLOSE_PROTOCOL, &format!("protocol {} isn't supported; roll speaks {CI_PROTOCOL}: update roll", h.protocol)).await;
        }
        Ok(None) => return,
        _ => return close(socket, CLOSE_PROTOCOL, "the first frame must be hello").await,
    };
    let slots = i64::from(hello.slots).clamp(1, store::MAX_LEASES);
    let info = serde_json::to_value(&hello).unwrap_or_default();
    if store::seen(code.db.sql(), &runner.id, Some((&info, slots)), code_sql::now_ms() + ONLINE).is_err() {
        return close(socket, 1011, "roll couldn't record the runner").await;
    }
    let owner = crate::agents::store::owner_name(code.db.sql(), &runner.owner_id).ok().flatten().unwrap_or_default();
    // One link per runner: a newer one replaces this one.
    let n = code.ci_runners.next_link.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (stop_tx, mut stop) = tokio::sync::watch::channel(None::<u16>);
    if let Some((_, old)) = code.ci_runners.links.lock().insert(runner.id.clone(), (n, stop_tx)) {
        let _ = old.send(Some(CLOSE_REPLACED));
    }
    let welcome = LinkFrame::Welcome { runner: runner.id.clone(), name: runner.name.clone(), owner, lease_ms: code.config.ci_runners.lease.as_millis() as u64 };
    if socket.send(text(&welcome)).await.is_err() {
        return end(&code, &runner, n);
    }
    let mut offered: HashSet<(String, i64)> = HashSet::new();
    let mut free = slots;
    let mut heard = tokio::time::Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut look = tokio::time::interval(LOOK_EVERY);
    loop {
        let wake = code.ci_runners.wake.notified();
        tokio::select! {
            f = recv(&mut socket) => match f {
                None => break,
                Some(None) => {}
                Some(Some(f)) => {
                    heard = tokio::time::Instant::now();
                    match f {
                        RunnerFrame::Pong => {
                            let _ = store::seen(code.db.sql(), &runner.id, None, code_sql::now_ms() + ONLINE);
                        }
                        // It has room again: what it passed over is offered again.
                        RunnerFrame::Room { free: f } => {
                            free = i64::from(f).min(slots);
                            offered.clear();
                        }
                        RunnerFrame::Hello(_) => {}
                    }
                }
            },
            _ = stop.changed() => {
                let c = (*stop.borrow()).unwrap_or(CLOSE_REPLACED);
                let why = if c == CLOSE_REVOKED { "this runner was revoked" } else { "another link of this runner replaced this one" };
                return close(socket, c, why).await;
            }
            _ = ping.tick() => {
                if heard.elapsed() > SILENCE {
                    break;
                }
                // Revoked on another node: its token finds nothing any more.
                if !matches!(store::runner(code.db.sql(), &runner.owner_id, &runner.id), Ok(Some(_))) {
                    end(&code, &runner, n);
                    return close(socket, CLOSE_REVOKED, "this runner was revoked").await;
                }
                if socket.send(text(&LinkFrame::Ping)).await.is_err() {
                    break;
                }
            }
            _ = look.tick() => if !offer(&code, &runner, &mut socket, &mut offered, free).await { break },
            _ = wake => if !offer(&code, &runner, &mut socket, &mut offered, free).await { break },
        }
    }
    end(&code, &runner, n);
}

/// Offer the runner the jobs waiting for it it hasn't been offered: false when the socket failed.
async fn offer(code: &Code, runner: &RunnerRow, socket: &mut WebSocket, offered: &mut HashSet<(String, i64)>, free: i64) -> bool {
    if free <= 0 {
        return true;
    }
    let Ok(jobs) = store::waiting_for(code.db.sql(), &runner.owner_id, &runner.id) else { return true };
    let mut sent = 0;
    for j in jobs {
        // Offers are a few beyond its room: another runner may take some first.
        if sent >= free * 2 {
            break;
        }
        let key = (j.id.clone(), j.attempt + 1);
        if offered.contains(&key) {
            continue;
        }
        let repo = code.repo_by_id(&j.repo_id).map(|r| r.full_name()).unwrap_or_default();
        let o = Offer { job: j.id.clone(), attempt: (j.attempt + 1) as u32, repo, check: j.check.clone(), image: j.image.clone(), cpus: j.cpus, memory_mb: j.memory_mb as u32 };
        if socket.send(text(&LinkFrame::Offer(o))).await.is_err() {
            return false;
        }
        offered.insert(key);
        sent += 1;
    }
    // Forget offers of jobs long gone.
    if offered.len() > 10_000 {
        offered.clear();
    }
    true
}

fn end(code: &Code, runner: &RunnerRow, n: u64) {
    let mut links = code.ci_runners.links.lock();
    if links.get(&runner.id).is_some_and(|(m, _)| *m == n) {
        links.remove(&runner.id);
        let _ = store::seen(code.db.sql(), &runner.id, None, 0);
    }
}
