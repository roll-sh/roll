//! A machine's link (`GET /v1/code/ci/machines/{machine}/connect`) and the trees of its jobs
//! (`…/trees/{changeset}`), both opened by its own token (`rlcm_…`), looked up every time, on the
//! node that owns its repo.
//!
//! The link carries everything the machine's jobs say ([`agent_proto::ci::Piece`]). A link that
//! drops is replaced by the machine's next one: what roll has of each job is said first, so
//! nothing is lost or taken twice. What a machine says is untrusted (a job may have broken out of
//! its container there): it's only ever about jobs placed on it, in order, and within
//! [`COMING`] bytes a job.

use super::store::{self, Machine, State};
use super::{COMING, Down, JobEvent, Live};
use crate::{Code, Error, Result, hash_token};
use agent_proto::ci::{CI_PROTOCOL, LinkFrame, MAX_USED, Piece, RunnerFrame, RunnerHello};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State as Ax};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::{Router, routing::get};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const HELLO_WAIT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(10);
/// A machine that says nothing this long has dropped its link.
const SILENCE: Duration = Duration::from_secs(25);

const CLOSE_REVOKED: u16 = 4401;
const CLOSE_PROTOCOL: u16 = 4400;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/ci/machines/{machine}/connect", get(connect))
        .route("/v1/code/ci/machines/{machine}/trees/{changeset}", get(tree))
}

/// The machine named, when the token is its own.
fn machine_of(code: &Code, id: &str, headers: &HeaderMap) -> Result<Machine> {
    let token = crate::ci_runners::api::bearer(headers).filter(|t| t.starts_with("rlcm_")).ok_or(Error::Unauthorized)?;
    let m = store::get(code.db.sql(), id)?.ok_or(Error::Unauthorized)?;
    if m.token_hash == hash_token(token) && m.state != State::Going { Ok(m) } else { Err(Error::Unauthorized) }
}

async fn connect(Ax(code): Ax<Arc<Code>>, Path(id): Path<String>, headers: HeaderMap, ws: std::result::Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>) -> Result<Response> {
    let m = machine_of(&code, &id, &headers)?;
    let ws = ws.map_err(|e| Error::Invalid(e.to_string()))?;
    // Told to rest: it's taken again once it was woken.
    if m.state == State::Asleep {
        return Err(Error::Conflict("this machine is going to sleep".into()));
    }
    Ok(ws.max_message_size(MAX_USED + 1024).on_upgrade(move |socket| serve(code, m, socket)))
}

async fn tree(Ax(code): Ax<Arc<Code>>, Path((id, changeset)): Path<(String, String)>, crate::api::Q(q): crate::api::Q<crate::ci_runners::api::Have>, headers: HeaderMap) -> Result<Response> {
    let m = machine_of(&code, &id, &headers)?;
    if !code.ci_hosted.runs_on(&m.repo_id, &m.id, &changeset) {
        return Err(Error::NotFound("a tree of this machine's jobs".into()));
    }
    crate::ci_runners::api::send_tree(&code, &m.owner_id, &m.repo_id, &changeset, q.have, || Ok(())).await
}

fn text(f: &LinkFrame) -> Message {
    Message::Text(Utf8Bytes::from(serde_json::to_string(f).unwrap_or_default()))
}

async fn close(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket.send(Message::Close(Some(CloseFrame { code, reason: Utf8Bytes::from(reason) }))).await;
}

async fn serve(code: Arc<Code>, m: Machine, mut socket: WebSocket) {
    let hello = match tokio::time::timeout(HELLO_WAIT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str(t.as_str()) {
            Ok(RunnerFrame::Hello(h)) if h.protocol == CI_PROTOCOL && h.seal_key.is_some() => h,
            _ => return close(socket, CLOSE_PROTOCOL, "the first frame must be a machine's hello").await,
        },
        _ => return,
    };
    if let Some(why) = &hello.docker_error {
        tracing::warn!(machine = %m.id, why, "a CI machine has no Docker");
        let _ = store::turn(code.db.sql(), &m.id, &[State::Making, State::Waking, State::Up], State::Going);
        code.tend_ci(&m.repo_id);
        return close(socket, CLOSE_REVOKED, "it has no Docker").await;
    }
    // Up from here on, unless it was put to sleep or let go meanwhile.
    match store::turn(code.db.sql(), &m.id, &[State::Making, State::Waking, State::Up], State::Up) {
        Ok(true) => {}
        Ok(false) => return close(socket, 4410, "this machine isn't wanted now").await,
        Err(_) => return close(socket, 1011, "roll couldn't record the machine").await,
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let n = code.ci_hosted.next_link.fetch_add(1, Ordering::Relaxed);
    let first = LinkFrame::Welcome { runner: m.id.clone(), name: m.id.clone(), owner: String::new(), lease_ms: code.config.ci_runners.lease.as_millis() as u64 };
    if socket.send(text(&first)).await.is_err() {
        return;
    }
    code.ci_hosted.linked(&m, &hello, n, tx);
    code.tend_ci(&m.repo_id);
    let mut heard = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    let end = loop {
        tokio::select! {
            f = socket.recv() => {
                heard = Instant::now();
                match f {
                    None | Some(Err(_) | Ok(Message::Close(_))) => break None,
                    Some(Ok(Message::Binary(b))) => match Piece::decode(&b) {
                        Some(p) => if let Err(why) = code.ci_hosted.came(&m, n, p) {
                            break Some((CLOSE_PROTOCOL, why));
                        },
                        None => break Some((CLOSE_PROTOCOL, "a frame that can't be read")),
                    },
                    Some(Ok(_)) => {}
                }
            }
            d = rx.recv() => match d {
                Some(Down::Frame(f)) => if socket.send(text(&f)).await.is_err() { break None },
                Some(Down::Close(code, why)) => break Some((code, why)),
                // A newer link of the machine's took over.
                None => break Some((4409, "another link of this machine replaced this one")),
            },
            _ = ping.tick() => {
                if heard.elapsed() > SILENCE {
                    break None;
                }
                // Let go of (its repo moved or went) on any node: its token opens nothing more.
                if store::get(code.db.sql(), &m.id).is_ok_and(|r| r.is_none_or(|r| r.state == State::Going)) {
                    break Some((CLOSE_REVOKED, "this machine was let go"));
                }
                if socket.send(text(&LinkFrame::Ping)).await.is_err() {
                    break None;
                }
            }
        }
    };
    code.ci_hosted.unlinked(&m, n);
    code.tend_ci(&m.repo_id);
    if let Some((code, why)) = end {
        close(socket, code, why).await;
    }
}

impl super::Hosted {
    /// A machine's new link: its jobs go on where roll left off with them.
    fn linked(&self, m: &Machine, hello: &RunnerHello, n: u64, tx: mpsc::UnboundedSender<Down>) {
        let mut pools = self.pools.lock();
        let pool = pools.entry(m.repo_id.clone()).or_default();
        let live = pool.machines.entry(m.id.clone()).or_insert_with(|| Live {
            environment: m.environment.clone(),
            vcpus: f64::from(m.vcpus),
            memory_mb: m.memory_mb,
            seal_key: String::new(),
            link: None,
            dropped: Instant::now(),
            jobs: HashMap::new(),
            ran: 0,
            idle: Instant::now(),
            closing: false,
            resting: false,
            yields: false,
        });
        live.seal_key = hello.seal_key.clone().unwrap_or_default();
        live.link = Some((n, tx));
        live.resting = false;
        for job in &hello.jobs {
            let f = match live.jobs.get(job) {
                Some(j) => LinkFrame::Took { job: job.clone(), seq: j.took },
                // Given up, or of a node that owned the repo before this one.
                None => LinkFrame::Forget { job: job.clone() },
            };
            live.say(f);
        }
        let mut starts = Vec::new();
        for (id, j) in &mut live.jobs {
            match j.start.take() {
                Some(s) => starts.push(s),
                None if !hello.jobs.contains(id) => {
                    let _ = j.events.send(JobEvent::Lost("its machine started over while it ran"));
                }
                // Pieces on the way to its run when the link dropped are sent again otherwise.
                None => {}
            }
        }
        for s in starts {
            live.say(LinkFrame::Start(s));
        }
        pool.fill();
    }

    fn unlinked(&self, m: &Machine, n: u64) {
        if let Some(live) = self.pools.lock().get_mut(&m.repo_id).and_then(|p| p.machines.get_mut(&m.id))
            && live.link.as_ref().is_some_and(|(l, _)| *l == n)
        {
            live.link = None;
            live.dropped = Instant::now();
        }
    }

    /// A piece of a job's: handed to its run, once and in order. `Err`: the machine doesn't keep to
    /// the protocol.
    fn came(&self, m: &Machine, n: u64, p: Piece) -> std::result::Result<(), &'static str> {
        let mut pools = self.pools.lock();
        let Some(live) = pools.get_mut(&m.repo_id).and_then(|p| p.machines.get_mut(&m.id)).filter(|l| l.link.as_ref().is_some_and(|(l, _)| *l == n)) else { return Err("this link was replaced") };
        let Some(j) = live.jobs.get_mut(&p.job) else {
            // Its run is over (given up, dropped): the machine lets go of it too.
            live.say(LinkFrame::Forget { job: p.job });
            return Ok(());
        };
        if p.seq <= j.came {
            return Ok(());
        }
        if p.seq != j.came + 1 {
            return Err("a job's pieces came out of order");
        }
        if j.coming > 0 && j.coming + p.data.len() > COMING {
            return Err("a job sent more than roll had taken");
        }
        (j.came, j.coming) = (p.seq, j.coming + p.data.len());
        let _ = j.events.send(JobEvent::Piece(p));
        Ok(())
    }
}
