//! Running commands on a sandbox, and sending it folders (docs/code/agents.md, "Running
//! commands"): `…/sandboxes/{id}/runs` and `…/files`. The sandbox's daemon does the work
//! (`agent-host/src/runs.rs`); the relay checks who asks, wakes the sandbox, and carries the
//! request over a stream of its own ([`tunnel::open_local`]). It never reads a file or an output,
//! and logs neither those nor a command.

use super::super::store::{self as machines, MachineRow};
use super::super::tunnel::{self, Local, OpenError};
use crate::agents::api::{manageable, used};
use crate::{Caller, Code, Error, Result};
use agent_proto::tunnel::UNKNOWN_TARGET;
use agent_proto::{RunAsk, RunRead, SandboxRun, SandboxRunStatus, TunnelTarget, run_id, run_limits as limits};
use axum::body::Body;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use std::sync::Arc;

type S = State<Arc<Code>>;

/// Requests one owner and one sandbox may have open at once (a read that waits is one).
const PER_OWNER: usize = 96;
const PER_SANDBOX: usize = 24;
/// The largest `POST …/runs` body: a command, its variables and their JSON.
const MAX_ASK: usize = 512 << 10;

/// The machine of the owner's sandbox `id`, for someone who manages the owner. Never a bot: what
/// one runs goes through its turns.
fn machine(code: &Code, caller: &Caller, owner: &str, id: &str) -> Result<MachineRow> {
    let o = manageable(code, caller, owner)?;
    let s = super::api::find(code, &o.id, id)?;
    machines::machine(code.db.sql(), &s.machine_id)?.filter(|m| !m.revoked).ok_or_else(|| Error::NotFound(format!("sandbox {id}")))
}

/// Asks the sandbox's daemon, waking it first, and answers as it does.
async fn ask(code: &Arc<Code>, m: &MachineRow, method: Method, path: &str, body: Body) -> Result<Response> {
    awake(code, m).await?;
    asked(code, m, method, path, body).await
}

/// Up, for someone who uses it.
async fn awake(code: &Arc<Code>, m: &MachineRow) -> Result<()> {
    code.wake_for_request(m).await.map_err(|why| Error::Unavailable(format!("{why}. Try again in a moment.")))?;
    code.agents.reconnected(&m.id, &m.owner_id).await;
    used(code, m).await;
    Ok(())
}

/// Its daemon's answer: the sandbox is up.
async fn asked(code: &Arc<Code>, m: &MachineRow, method: Method, path: &str, body: Body) -> Result<Response> {
    let to = Local { target: TunnelTarget::Runs, owner_id: &m.owner_id, key: &m.id, per_owner: PER_OWNER, per_key: PER_SANDBOX };
    let stream = tunnel::open_local(code, &to, m).await.map_err(|e| match e {
        OpenError::Busy(_) => Error::Unavailable("This sandbox is answering as many requests as it takes. Try again in a moment.".into()),
        // An older daemon doesn't know the target.
        OpenError::Unavailable(why) if why == UNKNOWN_TARGET => {
            Error::Conflict("This sandbox runs a version of roll from before commands could be run on it from outside. Update it (roll sandbox update, or the agents_update_sandbox tool), then try again: its files stay, what runs on it ends.".into())
        }
        OpenError::Unavailable(why) => Error::Unavailable(why),
    })?;
    let gone = |e: hyper::Error| {
        tracing::debug!(error = %e, "asking a sandbox to run something");
        Error::Unavailable("The sandbox closed the connection before it answered. Try again.".into())
    };
    let (mut sender, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await.map_err(gone)?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "a connection to a sandbox's runs");
        }
    });
    let req = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, limits::HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .map_err(|_| Error::Invalid("the request couldn't be read".into()))?;
    let (parts, body) = sender.send_request(req).await.map_err(gone)?.into_parts();
    let mut out = Response::new(Body::new(body));
    *out.status_mut() = parts.status;
    if let Some(t) = parts.headers.get(header::CONTENT_TYPE) {
        out.headers_mut().insert(header::CONTENT_TYPE, t.clone());
    }
    out.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(out)
}

/// Run `command` there for roll itself (`unpushed.rs`), waking it: how it ended and its output.
/// Nobody's use of the sandbox: its lifetime goes on. [`Error::Conflict`]: its daemon is too old.
pub(super) async fn ours(code: &Arc<Code>, m: &MachineRow, command: &str, timeout_s: u32) -> Result<RunRead> {
    code.wake_for_stream(m).await.map_err(Error::Unavailable)?;
    code.agents.reconnected(&m.id, &m.owner_id).await;
    async fn read<T: serde::de::DeserializeOwned>(r: Response) -> Result<T> {
        let ok = r.status().is_success();
        let body = axum::body::to_bytes(r.into_body(), 4 * limits::READ).await.map_err(|_| Error::Unavailable("the sandbox's answer broke off".into()))?;
        serde_json::from_slice(&body).ok().filter(|_| ok).ok_or_else(|| Error::Unavailable("the sandbox's answer couldn't be read".into()))
    }
    let run = serde_json::json!({ "command": command, "timeout_s": timeout_s });
    let run: SandboxRun = read(asked(code, m, Method::POST, "/runs", Body::from(run.to_string())).await?).await?;
    let path = format!("/runs/{}?until=end&wait_s={}", known(&run.id)?, limits::WAIT_S);
    // Its time limit, and a read more for how it ended.
    for _ in 0..=timeout_s / limits::WAIT_S + 1 {
        let r: RunRead = read(asked(code, m, Method::GET, &path, Body::empty()).await?).await?;
        if r.run.status != SandboxRunStatus::Running {
            return Ok(r);
        }
    }
    Err(Error::Unavailable("the command didn't end".into()))
}

/// `GET …/sandboxes/{id}/runs`: its runs, newest first.
pub(super) async fn list(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    ask(&code, &m, Method::GET, "/runs", Body::empty()).await
}

/// `POST …/sandboxes/{id}/runs {command, cwd?, env?, timeout_s?, id?}`: starts it and answers at
/// once; the run goes on whether or not anyone reads it.
pub(super) async fn start(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, req: Request) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    let answered = req.extensions().get::<crate::cluster::Answered>().cloned();
    let body = axum::body::to_bytes(req.into_body(), MAX_ASK).await.map_err(|_| Error::Invalid(format!("a run's body is at most {} KiB", MAX_ASK >> 10)))?;
    let run: RunAsk = serde_json::from_slice(&body).map_err(|e| Error::Invalid(format!("a run is {{command, cwd?, env?, timeout_s?, id?}}: {e}")))?;
    run.check().map_err(Error::Invalid)?;
    awake(&code, &m).await?;
    // Asked once: from here it may have started.
    if let Some(a) = answered {
        a.set();
    }
    asked(&code, &m, Method::POST, "/runs", Body::from(body)).await
}

fn known(run: &str) -> Result<&str> {
    if run_id(run) { Ok(run) } else { Err(Error::NotFound(format!("run {run}"))) }
}

/// `GET …/sandboxes/{id}/runs/{run}?after&tail&max&wait_s&until&base64`: how it's going and its output.
pub(super) async fn read(State(code): S, caller: Caller, Path((owner, id, run)): Path<(String, String, String)>, RawQuery(q): RawQuery) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    let path = format!("/runs/{}?{}", known(&run)?, q.unwrap_or_default());
    ask(&code, &m, Method::GET, &path, Body::empty()).await
}

/// `POST …/sandboxes/{id}/runs/{run}/stop`: the command and what it started end; answers the run
/// once it did.
pub(super) async fn stop(State(code): S, caller: Caller, Path((owner, id, run)): Path<(String, String, String)>) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    ask(&code, &m, Method::POST, &format!("/runs/{}/stop", known(&run)?), Body::empty()).await
}

/// `PUT …/sandboxes/{id}/files?path=…`: the body (a gzipped tar) unpacked in that folder.
pub(super) async fn send(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, RawQuery(q): RawQuery, req: Request) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    ask(&code, &m, Method::PUT, &format!("/files?{}", q.unwrap_or_default()), req.into_body()).await
}

/// `GET …/sandboxes/{id}/files?path=…`: that file or folder as a gzipped tar.
pub(super) async fn fetch(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, RawQuery(q): RawQuery) -> Result<Response> {
    let m = machine(&code, &caller, &owner, &id)?;
    let mut r = ask(&code, &m, Method::GET, &format!("/files?{}", q.unwrap_or_default()), Body::empty()).await?;
    if r.status() == StatusCode::OK {
        // Never opened by a browser as a page of roll's.
        r.headers_mut().insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment; filename=\"files.tar.gz\""));
    }
    Ok(r)
}
