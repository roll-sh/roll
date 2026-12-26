//! The runner on one of roll's own machines (docs/code/ci-hosted.md): its link ends on the node
//! that owns its repo, which gives it jobs outright, and everything they send goes back up the
//! same link ([`crate::wire`]).
//!
//! The link is the jobs' lease: roll gives them up when it's been down for `lease`, and so does
//! the machine. A machine told to rest lets go of its link and tries again, quickly, until
//! roll takes it: asleep in between, it's back within moments of being woken.

use crate::{Event, In, LinkEnd, SILENCE, Shared, Stop, WELCOME_WAIT, Ws, closed, connect, hello, jitter, job, next, text};
use agent_proto::ci::{LinkFrame, RunnerFrame};
use futures_util::SinkExt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio_tungstenite::tungstenite::Message;

/// Between two tries of a machine that was told to rest, or whose link just dropped.
const QUICK: Duration = Duration::from_millis(300);
const SLOW: Duration = Duration::from_secs(5);
/// The largest frame taken from roll: a job with its commands and environment.
const MAX_START: usize = 8 << 20;

/// Returns when this machine slept: its clock jumped past what it waited.
async fn woke() {
    loop {
        let before = SystemTime::now();
        tokio::time::sleep(Duration::from_millis(200)).await;
        if before.elapsed().is_ok_and(|gap| gap >= Duration::from_secs(3)) {
            return;
        }
    }
}

pub(crate) async fn links(shared: Arc<Shared>, machine: String) -> Result<(), Stop> {
    // What a previous process of this machine left (it was stopped, or its server went away).
    let _ = shared.runner.set(machine.clone());
    if shared.cfg.engine == crate::Engine::Docker {
        crate::container::remove_leftovers(&machine).await;
    }
    let _ = std::fs::remove_dir_all(shared.jobs());
    let mut wait = QUICK;
    let mut lease = Duration::from_secs(30);
    loop {
        (shared.on)(Event::Connecting);
        let end = tokio::select! {
            r = link(&shared, &machine, &mut lease) => r,
            // Its peer is long gone: a new link, at once.
            _ = woke() => {
                wait = QUICK;
                continue;
            }
        };
        let error = match end {
            Ok(why) => {
                wait = QUICK;
                why.to_string()
            }
            Err(LinkEnd::Stop(s)) => return Err(s),
            Err(LinkEnd::Retry(e)) => e,
        };
        let retry = jitter(wait);
        (shared.on)(Event::Disconnected { error, retry });
        // roll gave its jobs up by then, and runs them elsewhere.
        if shared.linked.lock().unwrap().elapsed() >= lease {
            for job in shared.wire.held() {
                shared.wire.forget(&job);
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(retry) => wait = (wait * 2).min(SLOW),
            _ = woke() => wait = QUICK,
        }
    }
}

/// One link, until it ends: why, once roll had taken it.
async fn link(shared: &Arc<Shared>, machine: &str, lease: &mut Duration) -> Result<&'static str, LinkEnd> {
    let url = format!("{}/v1/code/ci/machines/{machine}/connect", shared.cfg.api.trim_end_matches('/'));
    let mut ws: Ws = connect(&shared.cfg, &url, MAX_START).await?;
    let mut h = hello(&shared.cfg).await;
    h.seal_key = Some(shared.seal.1.clone());
    h.jobs = shared.wire.held();
    ws.send(text(&RunnerFrame::Hello(h))).await.map_err(|e| LinkEnd::Retry(e.to_string()))?;
    let welcome = tokio::time::timeout(WELCOME_WAIT, next(&mut ws)).await.map_err(|_| LinkEnd::Retry("no welcome".into()))?;
    match welcome {
        In::Frame(Ok(LinkFrame::Welcome { runner, name, owner, lease_ms })) => {
            *lease = Duration::from_millis(lease_ms);
            (shared.on)(Event::Connected { runner, name, owner });
        }
        In::Frame(Ok(_)) => return Err(LinkEnd::Stop(Stop::Protocol("the first frame wasn't welcome".into()))),
        In::Frame(Err(why)) => return Err(LinkEnd::Retry(why)),
        In::Closed(code) => return Err(closed(code)),
    }
    shared.wire.relink();
    let failed = |e: tokio_tungstenite::tungstenite::Error| LinkEnd::Retry(e.to_string());
    let mut heard = Instant::now();
    loop {
        *shared.linked.lock().unwrap() = Instant::now();
        let more = shared.wire.more.notified();
        // Reading comes between any two pieces: roll's word on what it took, or a stop, isn't
        // held up behind a job's output.
        let frame = tokio::select! {
            biased;
            f = next(&mut ws) => f,
            piece = std::future::ready(shared.wire.next()), if shared.wire.ready() => {
                if let Some(p) = piece {
                    ws.send(Message::Binary(p.into())).await.map_err(failed)?;
                }
                continue;
            }
            _ = more => continue,
            _ = tokio::time::sleep(SILENCE.saturating_sub(heard.elapsed())) => return Err(LinkEnd::Retry("nothing from roll for a minute".into())),
        };
        heard = Instant::now();
        match frame {
            In::Closed(None) => return Ok("the link closed"),
            In::Closed(code) => return Err(closed(code)),
            In::Frame(Err(_)) => {}
            In::Frame(Ok(f)) => match f {
                LinkFrame::Ping => ws.send(text(&RunnerFrame::Pong)).await.map_err(failed)?,
                LinkFrame::Notice { message } => (shared.on)(Event::Notice { message }),
                LinkFrame::Start(start) => {
                    // Said again on a new link: it runs already.
                    if !shared.wire.holds(&start.job) {
                        job::start(shared, *start);
                    }
                }
                LinkFrame::Stop { job } => shared.wire.stop(&job),
                LinkFrame::Took { job, seq } => shared.wire.took(&job, seq),
                LinkFrame::Forget { job } => shared.wire.forget(&job),
                LinkFrame::Rest => return Ok("nothing to run: resting"),
                LinkFrame::Welcome { .. } | LinkFrame::Offer(_) => {}
            },
        }
    }
}
