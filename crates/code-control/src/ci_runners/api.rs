//! `/v1/code/…/ci/runners` and the runner's own calls (docs/code/http-api.md, "CI runners").
//!
//! - An owner's runners: registered, listed and revoked by those who manage the owner (never an
//!   agent's token). Registering answers the runner's token once.
//! - A repo's runners: enabled (with the secrets environments each may receive), disabled, and
//!   whether its checks fall back to roll's own runner, by the repo's managers. Its writers may
//!   read them. These are repo settings: `roll.toml` can't name a runner.
//! - The runner's link (`/v1/code/ci/connect`) and its jobs' calls
//!   (`/v1/code/ci/jobs/{job}/{attempt}/…`) take only the runner's token (`rlci_…`), looked up on
//!   every call; a job's tree takes only its attempt's grant (`rlg_…`). A job that isn't the
//!   runner's is a 404 like one that doesn't exist.

use super::store::{self, Claimed, Ending, Renewal, RunnerRow};
use super::{Event, START_WAIT};
use crate::api::Body;
use crate::model::RepoRow;
use crate::{Caller, Code, Error, Result, hash_token};
use agent_proto::ci::{Ended, Renewed, RunnerLogin};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Code>>;

/// The most one output call carries.
const MAX_OUTPUT_CALL: usize = 1 << 20;
/// The most an `ended` (or a claim's, a renewal's) body may be.
const MAX_SMALL_CALL: usize = 16 << 10;
/// Secrets environments one runner may be allowed per repo.
const MAX_ENVIRONMENTS: usize = 20;

pub fn routes() -> Router<Arc<Code>> {
    Router::new()
        .route("/v1/code/ci/connect", get(connect))
        .route("/v1/code/ci/jobs/{job}/{attempt}/claim", post(claim))
        .route("/v1/code/ci/jobs/{job}/{attempt}/renew", post(renew))
        .route("/v1/code/ci/jobs/{job}/{attempt}/output", post(output))
        .route("/v1/code/ci/jobs/{job}/{attempt}/ended", post(ended))
        .route("/v1/code/ci/jobs/{job}/{attempt}/tree", get(tree))
        .route("/v1/code/owners/{owner}/ci/runners", get(list).post(register))
        .route("/v1/code/owners/{owner}/ci/runners/{runner}", delete(revoke))
        .route("/v1/code/repos/{owner}/{repo}/ci/runners", get(repo_runners).patch(repo_settings))
        .route("/v1/code/repos/{owner}/{repo}/ci/runners/{runner}", put(enable).delete(disable))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
}

/// The live runner whose token the request carries, looked up every time.
fn runner_of(code: &Code, headers: &HeaderMap) -> Result<RunnerRow> {
    match bearer(headers) {
        Some(t) if t.starts_with("rlci_") => store::runner_by_token(code.db.sql(), &hash_token(t))?.ok_or(Error::Unauthorized),
        _ => Err(Error::Unauthorized),
    }
}

/// A runner's token: `rlci_` and 48 hex characters.
fn new_runner_token() -> String {
    format!("rlci_{}", crate::chatops::random_hex(24))
}

fn runner_name(v: Option<&Value>) -> Result<String> {
    let name = v.and_then(Value::as_str).map(str::trim).unwrap_or_default();
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
        return Err(Error::Invalid("name is 1 to 64 letters, digits, dots, dashes or underscores".into()));
    }
    Ok(name.to_string())
}

fn view(code: &Code, r: &RunnerRow, owner: &str) -> Value {
    let repos: Vec<String> = code
        .db
        .sql()
        .query("SELECT repo_id FROM ci_runner_repos WHERE runner_id = ?", [&r.id], |row| row.get::<_, String>(0))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|id| code.repo_by_id(&id).ok().map(|r| r.full_name()))
        .collect();
    json!({
        "id": r.id,
        "name": r.name,
        "owner": owner,
        "registered_by": r.registered_by,
        "created_at": r.created_at / 1000,
        "online": r.seen_until > code_sql::now_ms(),
        "machine": r.info,
        "repos": repos,
    })
}

// ── an owner's runners ──

async fn list(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    if !Code::manages(&caller, &o.id) {
        return Err(Error::NotFound(format!("owner {owner}")));
    }
    let runners: Vec<Value> = store::runners(code.db.sql(), &o.id)?.iter().map(|r| view(&code, r, &o.name)).collect();
    Ok(Json(json!({ "runners": runners })))
}

/// Register a runner: its token is answered once (a credential), never again.
async fn register(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "register CI runners for")?;
    let name = runner_name(b.get("name"))?;
    let token = new_runner_token();
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    let r = match store::insert_runner(code.db.sql(), &crate::new_id("run"), &o.id, &name, &hash_token(&token), &by)? {
        Ok(r) => r,
        Err("taken") => return Err(Error::Conflict(format!("{} already has a runner called {name}", o.name))),
        Err(_) => return Err(Error::Conflict(format!("{} has {} runners: revoke one first", o.name, store::MAX_RUNNERS))),
    };
    Ok((StatusCode::CREATED, Json(json!({ "runner": view(&code, &r, &o.name), "token": token }))))
}

/// Revoke a runner: its token, link and grants stop at once, its passes are void, and the jobs
/// it held are roll's to retry.
async fn revoke(State(code): S, caller: Caller, Path((owner, runner)): Path<(String, String)>) -> Result<StatusCode> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "revoke CI runners of")?;
    let r = store::runner(code.db.sql(), &o.id, &runner)?.ok_or_else(|| Error::NotFound(format!("runner {runner}")))?;
    let repos = store::revoke_runner(code.db.sql(), &o.id, &r.id)?.ok_or_else(|| Error::NotFound(format!("runner {runner}")))?;
    code.ci_runners.kick(&r.id, super::link::CLOSE_REVOKED);
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    for repo in repos {
        code.db.audit(&repo, &by, "ci_runner_revoked", &json!({ "runner": r.id, "name": r.name }))?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ── a repo's runners ──

fn repo_view(code: &Code, r: &RepoRow) -> Result<Value> {
    let now = code_sql::now_ms();
    let runners: Vec<Value> = store::enabled(code.db.sql(), &r.id)?
        .into_iter()
        .map(|e| {
            json!({
                "id": e.runner.id,
                "name": e.runner.name,
                "online": e.runner.seen_until > now,
                "environments": e.environments,
                "enabled_by": e.enabled_by,
                "enabled_at": e.enabled_at / 1000,
            })
        })
        .collect();
    Ok(json!({ "repo": r.full_name(), "fallback": store::fallback(code.db.sql(), &r.id)?, "runners": runners }))
}

async fn repo_runners(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    Ok(Json(repo_view(&code, &r)?))
}

/// `{"fallback": true}`: the repo's checks run on roll's own runner when none of its runners
/// takes them (off: they wait for one).
async fn repo_settings(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let fallback = b.get("fallback").and_then(Value::as_bool).ok_or_else(|| Error::Invalid("fallback (true or false) is required".into()))?;
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    store::set_fallback(code.db.sql(), &r.id, fallback, &by)?;
    code.db.audit(&r.id, &by, "ci_runner_fallback", &json!({ "fallback": fallback }))?;
    Ok(Json(repo_view(&code, &r)?))
}

/// Enable one of the owner's runners for the repo, with the secrets environments it may receive
/// (`environments`, default none).
async fn enable(State(code): S, caller: Caller, Path((owner, repo, runner)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let found = store::runner(code.db.sql(), &r.owner_id, &runner)?.ok_or_else(|| Error::NotFound(format!("runner {runner} of {}", r.owner)))?;
    let environments: Vec<String> = match b.get("environments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a.iter().map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty() && s.len() <= 128).map(str::to_string).ok_or_else(|| Error::Invalid("environments are names".into()))).collect::<Result<_>>()?,
        Some(_) => return Err(Error::Invalid("environments is a list of secrets environments' names".into())),
    };
    if environments.len() > MAX_ENVIRONMENTS {
        return Err(Error::Invalid(format!("at most {MAX_ENVIRONMENTS} environments")));
    }
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    store::enable(code.db.sql(), &r.id, &found.id, &environments, &by)?;
    code.db.audit(&r.id, &by, "ci_runner_enabled", &json!({ "runner": found.id, "name": found.name, "environments": environments }))?;
    Ok(Json(repo_view(&code, &r)?))
}

/// Disable a runner for the repo: its passes there stop counting, and what it runs there now is
/// given up (roll's to retry).
async fn disable(State(code): S, caller: Caller, Path((owner, repo, runner)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.readable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let found = store::runner(code.db.sql(), &r.owner_id, &runner)?.ok_or_else(|| Error::NotFound(format!("runner {runner} of {}", r.owner)))?;
    if !store::disable(code.db.sql(), &r.id, &found.id)? {
        return Err(Error::NotFound(format!("runner {runner} isn't enabled for {}", r.full_name())));
    }
    let by = caller.identity().unwrap_or_else(|| "someone".into());
    code.db.audit(&r.id, &by, "ci_runner_disabled", &json!({ "runner": found.id, "name": found.name }))?;
    Ok(StatusCode::NO_CONTENT)
}

// ── the runner's own calls ──

/// `GET /v1/code/ci/connect`: the runner's WebSocket. Without an upgrade it says which runner
/// the token is (`roll ci runner status`). A runner opening links faster than
/// [`super::RECONNECT_EVERY`] here is answered 429.
async fn connect(State(code): S, headers: HeaderMap, ws: std::result::Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>) -> Result<Response> {
    let runner = runner_of(&code, &headers)?;
    let Ok(ws) = ws else {
        if let Err(r) = budget(&code, &runner.id, 1.0, 0.0) {
            return Ok(*r);
        }
        let owner = crate::agents::store::owner_name(code.db.sql(), &runner.owner_id)?.unwrap_or_default();
        return Ok(Json(RunnerLogin { runner: runner.id, name: runner.name, owner }).into_response());
    };
    if !code.ci_runners.may_connect(&runner.id) {
        return Ok(slow_down(super::RECONNECT_EVERY, "this runner reconnects too often: wait"));
    }
    Ok(ws.max_message_size(64 << 10).max_frame_size(64 << 10).on_upgrade(move |socket| super::link::serve(code, runner, socket)).into_response())
}

/// A 429 that says how long to wait.
fn slow_down(wait: std::time::Duration, why: &str) -> Response {
    let mut r = (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": why }))).into_response();
    if let Ok(v) = axum::http::HeaderValue::from_str(&wait.as_secs().max(1).to_string()) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

/// `calls` job calls and `bytes` of output from `runner`'s budget on this node, or the 429 to
/// answer: one runner can't make a node do more than its budget allows, whatever it sends.
fn budget(code: &Code, runner: &str, calls: f64, bytes: f64) -> std::result::Result<(), Box<Response>> {
    code.ci_runners.spend(&code.config.ci_runners, runner, calls, bytes).map_err(|wait| Box::new(slow_down(wait, "this runner calls roll too often: wait")))
}

/// The runner's job: its row, only when it's one of the runner's own owner's jobs that may go to
/// it (otherwise it doesn't exist, as far as the runner knows).
fn job_of(code: &Code, runner: &RunnerRow, job: &str, attempt: &str) -> Result<(store::JobRow, i64)> {
    let attempt: i64 = attempt.parse().ok().filter(|a| *a > 0).ok_or_else(|| Error::NotFound(format!("job {job}")))?;
    let j = store::job(code.db.sql(), job)?.filter(|j| j.owner_id == runner.owner_id && j.runners.contains(&runner.id)).ok_or_else(|| Error::NotFound(format!("job {job}")))?;
    Ok((j, attempt))
}

async fn small_body<T: serde::de::DeserializeOwned>(req: Request) -> Result<T> {
    let bytes = axum::body::to_bytes(req.into_body(), MAX_SMALL_CALL).await.map_err(|_| Error::Invalid(format!("the body is larger than {} KiB", MAX_SMALL_CALL >> 10)))?;
    let bytes = if bytes.iter().all(u8::is_ascii_whitespace) { axum::body::Bytes::from_static(b"{}") } else { bytes };
    serde_json::from_slice(&bytes).map_err(|e| Error::Invalid(format!("invalid JSON: {e}")))
}

/// Claim an attempt: answered with everything to run it (its values sealed to the runner's key,
/// for this attempt only, and its grant), or 409 when another runner took it or it isn't waiting.
async fn claim(State(code): S, Path((job, attempt)): Path<(String, String)>, headers: HeaderMap, req: Request) -> Result<Response> {
    let runner = runner_of(&code, &headers)?;
    if let Err(r) = budget(&code, &runner.id, 1.0, 0.0) {
        return Ok(*r);
    }
    let (j, attempt) = job_of(&code, &runner, &job, &attempt)?;
    let _: Value = small_body(req).await?;
    // The run waits on this node (on a cluster, the repo's owner): without it, nobody will read
    // what the runner sends, so the job is given up.
    let Some(waiter) = code.ci_runners.waiter(&j.id) else {
        store::cancel(code.db.sql(), &j.id)?;
        return Err(Error::Conflict("this job isn't waiting any more".into()));
    };
    let until = code_sql::now_ms() + code.config.ci_runners.lease.as_millis() as i64;
    match store::claim(code.db.sql(), &j.id, attempt, &runner, until)? {
        Claimed::Claimed => {}
        Claimed::Declined(why) => return Err(Error::Conflict(why.into())),
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    if waiter.send(Event::Claimed { runner: runner.clone(), attempt, reply: tx }).await.is_err() {
        let _ = store::unclaim(code.db.sql(), &j.id, attempt, &runner.id);
        return Err(Error::Conflict("this job isn't waiting any more".into()));
    }
    match tokio::time::timeout(START_WAIT, rx).await {
        Ok(Ok(Ok(start))) => Ok(Json(start).into_response()),
        Ok(Ok(Err(e))) => Err(e),
        _ => {
            let _ = store::unclaim(code.db.sql(), &j.id, attempt, &runner.id);
            Err(Error::Unavailable("the job couldn't start in time; it waits for another claim".into()))
        }
    }
}

fn renewed(code: &Code, cancel: bool) -> Response {
    Json(Renewed { cancel, lease_ms: code.config.ci_runners.lease.as_millis() as u64 }).into_response()
}

/// Keep an attempt's lease. `cancel` says to stop it.
async fn renew(State(code): S, Path((job, attempt)): Path<(String, String)>, headers: HeaderMap) -> Result<Response> {
    let runner = runner_of(&code, &headers)?;
    if let Err(r) = budget(&code, &runner.id, 1.0, 0.0) {
        return Ok(*r);
    }
    let (j, attempt) = job_of(&code, &runner, &job, &attempt)?;
    let until = code_sql::now_ms() + code.config.ci_runners.lease.as_millis() as i64;
    match store::renew(code.db.sql(), &j.id, attempt, &runner.id, until)? {
        Renewal::Renewed => {
            if let Some(w) = code.ci_runners.waiter(&j.id) {
                let _ = w.try_send(Event::Renewed { attempt });
            }
            Ok(renewed(&code, false))
        }
        Renewal::Cancelled => Ok(renewed(&code, true)),
        Renewal::Gone => Err(Error::Conflict("this attempt isn't live (it was lost, or it ended)".into())),
    }
}

#[derive(serde::Deserialize)]
struct Seq {
    seq: u64,
}

/// Output of a started attempt, numbered from 1: taken in order, once (a number sent again is
/// answered and not taken twice), within the runner's budget of bytes. Before the attempt
/// started, nothing is taken.
async fn output(State(code): S, Path((job, attempt)): Path<(String, String)>, crate::api::Q(q): crate::api::Q<Seq>, headers: HeaderMap, req: Request) -> Result<Response> {
    let runner = runner_of(&code, &headers)?;
    if let Err(r) = budget(&code, &runner.id, 1.0, 0.0) {
        return Ok(*r);
    }
    let (j, attempt) = job_of(&code, &runner, &job, &attempt)?;
    if j.attempt != attempt || j.runner_id.as_deref() != Some(runner.id.as_str()) {
        return Err(Error::Conflict("this attempt isn't live".into()));
    }
    // Stopped by a person, the job's output up to the stop is still taken (and the runner told).
    let stopping = j.state == "stopping";
    match j.state.as_str() {
        "running" | "stopping" => {}
        "cancelled" => return Ok(renewed(&code, true)),
        "claimed" => return Err(Error::Conflict("the job hasn't started".into())),
        _ => return Err(Error::Conflict("this attempt isn't live (it was lost, or it ended)".into())),
    }
    let data = axum::body::to_bytes(req.into_body(), MAX_OUTPUT_CALL).await.map_err(|_| Error::Invalid(format!("one output call carries at most {} KiB", MAX_OUTPUT_CALL >> 10)))?;
    // Bytes, as well as calls: the runner sends the same piece again after a 429.
    if let Err(r) = budget(&code, &runner.id, 0.0, data.len() as f64) {
        return Ok(*r);
    }
    let waiter = code.ci_runners.waiter(&j.id).ok_or_else(|| Error::Conflict("this job isn't waiting any more".into()))?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    waiter.send(Event::Output { attempt, seq: q.seq, data, reply: tx }).await.map_err(|_| Error::Conflict("this job isn't waiting any more".into()))?;
    rx.await.map_err(|_| Error::Conflict("this job isn't waiting any more".into()))??;
    Ok(renewed(&code, stopping))
}

/// An attempt's end: taken once (fenced on the live attempt and its holder); the same end again
/// is answered, a late or foreign one refused. The runner's words about why a job couldn't run
/// go only to the run, where they're masked with the attempt's values: the job's row keeps how
/// it ended, never what the runner said.
async fn ended(State(code): S, Path((job, attempt)): Path<(String, String)>, headers: HeaderMap, req: Request) -> Result<Response> {
    let runner = runner_of(&code, &headers)?;
    if let Err(r) = budget(&code, &runner.id, 1.0, 0.0) {
        return Ok(*r);
    }
    let (j, attempt) = job_of(&code, &runner, &job, &attempt)?;
    let end: Ended = small_body(req).await?;
    let mut kept = end.clone();
    if let agent_proto::ci::End::Couldnt { why, .. } = &mut kept.end {
        why.clear();
    }
    kept.short = kept.short.map(|_| String::new());
    let text = serde_json::to_string(&kept).unwrap_or_default();
    match store::end(code.db.sql(), &j.id, attempt, &runner.id, &text)? {
        Ending::Ended => {
            if let Some(w) = code.ci_runners.waiter(&j.id) {
                let _ = w.send(Event::Ended { attempt, ended: end }).await;
            }
            Ok(Json(json!({ "taken": true })).into_response())
        }
        Ending::Already => Ok(Json(json!({ "taken": false, "already": true })).into_response()),
        Ending::Refused => Err(Error::Conflict("this attempt isn't live (it was lost to its lease, or cancelled): its end isn't taken".into())),
    }
}

/// The attempt's tree, as `roll_fetch` packs it: only with the attempt's own grant, while it
/// runs, before its deadline, and at most [`store::MAX_TREE_FETCHES`] times (taken in the same
/// write that checks the grant). At most [`super::RunnerConfig::tree_builds`] are packed on a node
/// at once (503 past it, before anything is taken). The work tree is leased only while it's
/// packed, into a file of its own; the answer is streamed from that file, so memory stays
/// bounded whatever the tree's size, and a slow reader holds no lease.
async fn tree(State(code): S, Path((job, attempt)): Path<(String, String)>, headers: HeaderMap) -> Result<Response> {
    let grant = bearer(&headers).filter(|t| t.starts_with("rlg_")).ok_or(Error::Unauthorized)?;
    let attempt: i64 = attempt.parse().map_err(|_| Error::Unauthorized)?;
    let Ok(permit) = code.ci_runners.trees(&code.config.ci_runners).try_acquire_owned() else {
        return Ok(slow_down_503());
    };
    // The holder's budget first: a fetch refused for it isn't one of the attempt's.
    if let Some(r) = store::job(code.db.sql(), &job)?.and_then(|j| j.runner_id)
        && let Err(resp) = budget(&code, &r, 1.0, 0.0)
    {
        return Ok(*resp);
    }
    let j = store::take_tree(code.db.sql(), &job, attempt, &hash_token(grant))?.ok_or(Error::Unauthorized)?;
    let cs = code.store.resolve_or_404(&j.repo_id, &j.changeset)?;
    let dir = code.config.home.join("code").join("ci-trees");
    // What a previous process left mid-answer goes, once per process, before anything is made.
    static CLEARED: std::sync::Once = std::sync::Once::new();
    CLEARED.call_once(|| {
        let _ = std::fs::remove_dir_all(&dir);
    });
    tokio::fs::create_dir_all(&dir).await.map_err(|e| Error::Internal(e.into()))?;
    let checkout = code.checkout(&j.repo_id, &cs).await.map_err(Error::Internal)?;
    let file = tokio::task::spawn_blocking(move || -> anyhow::Result<tempfile::NamedTempFile> {
        let mut f = tempfile::Builder::new().prefix("tree-").tempfile_in(&dir)?;
        roll_fetch::pack(std::io::BufWriter::new(f.as_file_mut()), &Default::default(), Some(checkout.path()), roll_fetch::Limits::default())?;
        drop(checkout);
        Ok(f)
    })
    .await
    .map_err(|e| Error::Internal(e.into()))?
    .map_err(Error::Internal)?;
    let reader = tokio::fs::File::open(file.path()).await.map_err(|e| Error::Internal(e.into()))?;
    // The file (removed when dropped) and the permit live as long as the answer's stream.
    let body = futures::stream::unfold((reader, file, permit), |(mut r, f, p)| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 64 << 10];
        match r.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), (r, f, p)))
            }
            Err(e) => Some((Err(e), (r, f, p))),
        }
    });
    Ok(([(header::CONTENT_TYPE, "application/gzip")], axum::body::Body::from_stream(body)).into_response())
}

fn slow_down_503() -> Response {
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": "roll is packing as many trees as it may: try again shortly" }))).into_response();
    r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from_static("2"));
    r
}
